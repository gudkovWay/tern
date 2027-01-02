//! Monotonic derived learning plan, cross-agent session resume (`OMP <-> AGY`),
//! and Even G2 card / idle-summary builders.
//!
//! Progress is NEVER stored as manual checkboxes: [`compute_plan`] derives
//! `Upcoming` -> `Current` -> `Visited` monotonically from immutable append-only
//! evidence (`sessions/events.jsonl`) and review history (`reviews/events.jsonl`).

use serde::{Deserialize, Serialize};

use crate::{
	DEFAULT_DAILY_GOAL, LearnMode, LearnResult, PACK_VERSION,
	curriculum::{find_node, levels, nodes},
	fsrs::{ActivationStatus, CardState},
	g2::{
		G2_CARD_MAX_LINES, G2_PROMPT_MAX_LINES, G2GradeChoice, G2IdleSummary, G2LearnCard,
		G2LearnPhase, clamp_36ch, wrap_36ch,
	},
	store::{CueDraftStatus, DueCard, LearnStore, NodeEvidence},
};

/// Monotonic derived progress state of a proposition (`Upcoming -> Current -> Visited`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeProgressStatus {
	/// Not started yet (no visits, attempts, labs, or reviews).
	Upcoming,
	/// Active frontier or in-progress topic (visited or attempted, not yet completed).
	Current,
	/// Substantively engaged (visited + check/practice/lab, or reviewed via FSRS).
	Visited,
}

impl NodeProgressStatus {
	/// Russian display label.
	pub const fn label_ru(self) -> &'static str {
		match self {
			Self::Upcoming => "Впереди",
			Self::Current => "В работе",
			Self::Visited => "Пройдено",
		}
	}
}

/// Derived progress record for one curriculum node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanNodeEntry {
	/// Curriculum node slug.
	pub node_id:           String,
	/// Level index `0..=8`.
	pub level:             u8,
	/// Russian proposition title.
	pub title:             String,
	/// Monotonic derived progress status.
	pub status:            NodeProgressStatus,
	/// Queue activation status (`Available` vs `Due`).
	pub activation:        ActivationStatus,
	/// Current `FSRS-6` lifecycle state.
	pub card_state:        CardState,
	/// Next due timestamp in Unix milliseconds (if activated).
	pub due_at_ms:         Option<i64>,
	/// Whether this node is overdue right now (`is_due_at(now_ms)`).
	pub is_due:            bool,
	/// Total lesson visits.
	pub visits:            u32,
	/// Total practice/predict/check attempts.
	pub practice_attempts: u32,
	/// Total interactive/Python lab runs.
	pub lab_runs:          u32,
	/// Total graded `FSRS-6` repetitions.
	pub reps:              u32,
	/// Direct prerequisite node IDs.
	pub prerequisites:     Vec<String>,
}

/// Aggregated derived progress for one level (`L0..L8`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelProgress {
	/// Level index `0..=8`.
	pub level:    u8,
	/// Short code (`"L0"`..`"L8"`).
	pub code:     String,
	/// Russian level title.
	pub title:    String,
	/// Nodes in [`NodeProgressStatus::Visited`].
	pub visited:  usize,
	/// Nodes in [`NodeProgressStatus::Current`].
	pub current:  usize,
	/// Nodes in [`NodeProgressStatus::Upcoming`].
	pub upcoming: usize,
	/// Nodes currently overdue in this level.
	pub due:      usize,
	/// Total nodes in this level.
	pub total:    usize,
	/// Ordered per-node entries for this level.
	pub nodes:    Vec<PlanNodeEntry>,
}

/// Full 9-level derived learning plan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningPlan {
	/// Curriculum pack version.
	pub pack_version:     String,
	/// Total nodes (`27`).
	pub total_nodes:      usize,
	/// Nodes in [`NodeProgressStatus::Visited`].
	pub visited_count:    usize,
	/// Nodes in [`NodeProgressStatus::Current`].
	pub current_count:    usize,
	/// Nodes in [`NodeProgressStatus::Upcoming`].
	pub upcoming_count:   usize,
	/// Nodes currently overdue across all levels.
	pub due_count:        usize,
	/// Soft daily review target (`6`).
	pub daily_goal:       usize,
	/// Graded reviews completed in the last 24h.
	pub reviewed_today:   usize,
	/// Recommended next node slug to open or review.
	pub recommended_next: Option<String>,
	/// Per-level breakdown (`L0..L8`).
	pub levels:           Vec<LevelProgress>,
}

/// Cross-agent handoff snapshot (`tern learn resume --json`) shared between OMP and AGY.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeSnapshot {
	/// Active or recommended node slug to continue.
	pub last_node_id:          String,
	/// Russian title of `last_node_id`.
	pub last_node_title:       String,
	/// Curriculum level `0..=8` of `last_node_id`.
	pub last_level:            u8,
	/// Mode to open next (`Razbor` by default, or `Review` / last active mode).
	pub recommended_mode:      LearnMode,
	/// Whether the learner already viewed `Разбор` for `last_node_id`.
	pub viewed_worked_example: bool,
	/// Number of currently overdue cards.
	pub due_count:             usize,
	/// Soft daily review target (`6`).
	pub daily_goal:            usize,
	/// Graded reviews completed in the last 24h.
	pub reviewed_today:        usize,
	/// Number of pending cue drafts awaiting 1-click approval.
	pub pending_drafts:        usize,
	/// Top overdue card's node slug (if any).
	pub next_due_node_id:      Option<String>,
}

/// Pure monotonic derivation rule from append-only evidence and FSRS reps.
///
/// Because `visits`, `check_attempts`, `practice_attempts`, `predict_attempts`,
/// `lab_runs`, `side_questions`, and `reps` can only grow monotonically, a node
/// can only advance `Upcoming -> Current -> Visited` and never regress.
pub const fn derive_node_status(ev: &NodeEvidence, reps: u32, is_focus: bool) -> NodeProgressStatus {
	let substantive_practice =
		ev.check_attempts > 0 || ev.practice_attempts > 0 || ev.lab_runs > 0;
	if reps > 0 || (ev.visits > 0 && substantive_practice) {
		NodeProgressStatus::Visited
	} else if ev.visits > 0
		|| ev.predict_attempts > 0
		|| ev.check_attempts > 0
		|| ev.practice_attempts > 0
		|| ev.lab_runs > 0
		|| ev.side_questions > 0
		|| ev.idk_count > 0
		|| is_focus
	{
		NodeProgressStatus::Current
	} else {
		NodeProgressStatus::Upcoming
	}
}

/// Computes the complete 9-level monotonic derived [`LearningPlan`] from `store`.
pub fn compute_plan(store: &LearnStore, now_ms: i64) -> LearnResult<LearningPlan> {
	let schedules = store.all_schedules()?;
	let evidence_map = store.all_evidence()?;
	let last_focus = store.last_session_focus()?.map(|(id, _)| id);
	let reviewed_today = store.reviewed_today_count(now_ms)?;

	let mut visited_count = 0usize;
	let mut current_count = 0usize;
	let mut upcoming_count = 0usize;
	let mut due_count = 0usize;
	let mut level_entries = Vec::with_capacity(levels().len());

	for lvl in levels() {
		let mut lvl_visited = 0usize;
		let mut lvl_current = 0usize;
		let mut lvl_upcoming = 0usize;
		let mut lvl_due = 0usize;
		let mut plan_nodes = Vec::new();

		for node in nodes().iter().filter(|n| n.level == lvl.level) {
			let sched = schedules
				.get(&node.id)
				.cloned()
				.unwrap_or_else(|| crate::fsrs::CardSchedule::new(&node.id, node.starter_due, 0));
			let ev = evidence_map
				.get(&node.id)
				.cloned()
				.unwrap_or_else(|| NodeEvidence { node_id: node.id.clone(), ..NodeEvidence::default() });
			let is_focus = last_focus.as_deref() == Some(node.id.as_str());
			let status = derive_node_status(&ev, sched.reps, is_focus);
			let is_due = sched.is_due_at(now_ms);

			match status {
				NodeProgressStatus::Visited => {
					lvl_visited += 1;
					visited_count += 1;
				},
				NodeProgressStatus::Current => {
					lvl_current += 1;
					current_count += 1;
				},
				NodeProgressStatus::Upcoming => {
					lvl_upcoming += 1;
					upcoming_count += 1;
				},
			}
			if is_due {
				lvl_due += 1;
				due_count += 1;
			}

			let total_attempts = ev
				.predict_attempts
				.saturating_add(ev.check_attempts)
				.saturating_add(ev.practice_attempts);

			plan_nodes.push(PlanNodeEntry {
				node_id: node.id.clone(),
				level: node.level,
				title: node.title.clone(),
				status,
				activation: sched.activation,
				card_state: sched.state,
				due_at_ms: sched.due_at_ms,
				is_due,
				visits: ev.visits,
				practice_attempts: total_attempts,
				lab_runs: ev.lab_runs,
				reps: sched.reps,
				prerequisites: node.prerequisites.clone(),
			});
		}

		let total = plan_nodes.len();
		level_entries.push(LevelProgress {
			level: lvl.level,
			code: lvl.code.clone(),
			title: lvl.title.clone(),
			visited: lvl_visited,
			current: lvl_current,
			upcoming: lvl_upcoming,
			due: lvl_due,
			total,
			nodes: plan_nodes,
		});
	}

	// Recommend: (1) current focus if still Current, (2) first due card, (3) first Current node,
	// (4) first Upcoming node whose prerequisites are all Visited, (5) first Upcoming node.
	let due_cards = store.due_cards(now_ms)?;
	let recommended_next = last_focus
		.filter(|id| {
			level_entries.iter().any(|l| {
				l.nodes
					.iter()
					.any(|n| n.node_id == *id && n.status == NodeProgressStatus::Current)
			})
		})
		.or_else(|| due_cards.first().map(|c| c.node_id.clone()))
		.or_else(|| {
			level_entries
				.iter()
				.flat_map(|l| &l.nodes)
				.find(|n| n.status == NodeProgressStatus::Current)
				.map(|n| n.node_id.clone())
		})
		.or_else(|| {
			level_entries
				.iter()
				.flat_map(|l| &l.nodes)
				.find(|n| n.status == NodeProgressStatus::Upcoming)
				.map(|n| n.node_id.clone())
		})
		.or_else(|| nodes().first().map(|n| n.id.clone()));

	Ok(LearningPlan {
		pack_version: PACK_VERSION.to_owned(),
		total_nodes: nodes().len(),
		visited_count,
		current_count,
		upcoming_count,
		due_count,
		daily_goal: DEFAULT_DAILY_GOAL,
		reviewed_today,
		recommended_next,
		levels: level_entries,
	})
}

/// Computes the seamless cross-agent [`ResumeSnapshot`] at `now_ms`.
pub fn compute_resume(store: &LearnStore, now_ms: i64) -> LearnResult<ResumeSnapshot> {
	let due_cards = store.due_cards(now_ms)?;
	let next_due_node_id = due_cards.first().map(|c| c.node_id.clone());
	let reviewed_today = store.reviewed_today_count(now_ms)?;
	let pending_drafts = store.list_cue_drafts(Some(CueDraftStatus::Pending))?.len();

	let (node_id, mode) = if let Some((last_id, last_mode)) = store.last_session_focus()? {
		(last_id, last_mode)
	} else if let Some(first_due) = next_due_node_id.clone() {
		(first_due, LearnMode::Razbor)
	} else {
		("l1-three-denoms".to_owned(), LearnMode::Razbor)
	};

	let node = find_node(&node_id).unwrap_or_else(|| &nodes()[0]);
	let ev = store.evidence(&node.id)?;

	Ok(ResumeSnapshot {
		last_node_id:          node.id.clone(),
		last_node_title:       node.title.clone(),
		last_level:            node.level,
		recommended_mode:      mode,
		viewed_worked_example: ev.viewed_worked_example,
		due_count:             due_cards.len(),
		daily_goal:            DEFAULT_DAILY_GOAL,
		reviewed_today,
		pending_drafts,
		next_due_node_id,
	})
}

/// Builds the idle-only [`G2IdleSummary`] for `app/tern/src/view/g2_dashboard.rs`.
pub fn build_g2_idle_summary(store: &LearnStore, now_ms: i64) -> G2IdleSummary {
	match store.due_cards(now_ms) {
		Ok(cards) => G2IdleSummary {
			due_count:  cards.len(),
			next_topic: cards.first().map(|c| clamp_36ch(&c.node_title)),
			fresh:      true,
		},
		Err(_) => G2IdleSummary { due_count: 0, next_topic: None, fresh: false },
	}
}

/// Converts a [`DueCard`] into an Even G2 [`G2LearnCard`] for `phase` (`Prompt | Reveal | Grade`).
///
/// Guarantees:
/// - zero tofu/emoji/PUA characters in every text field,
/// - `title` and `footer` clamped to `<= 36ch`,
/// - `prompt_lines` within `<= 2 × 36ch`,
/// - `answer_lines` within `<= 4 × 36ch`,
/// - `choices` populated ONLY in `G2LearnPhase::Grade` (so `Prompt`/`Reveal` render
///   as `topology: 'full'` and `Grade` renders as `topology: 'question'`).
pub fn build_g2_card(due_card: &DueCard, phase: G2LearnPhase, due_remaining: usize) -> G2LearnCard {
	let title = clamp_36ch(&format!("L{} · {}", due_card.level, due_card.node_title));
	let prompt_lines = wrap_36ch(&due_card.prompt, G2_PROMPT_MAX_LINES);
	let answer_lines: Vec<String> = due_card
		.answer_lines
		.iter()
		.take(G2_CARD_MAX_LINES)
		.map(|line| clamp_36ch(line))
		.filter(|line| !line.is_empty())
		.collect();

	let (choices, footer) = match phase {
		G2LearnPhase::Prompt => (Vec::new(), clamp_36ch("1×: Ответ  2×: Назад")),
		G2LearnPhase::Reveal => (Vec::new(), clamp_36ch("1×: Оценить  2×: Назад")),
		G2LearnPhase::Grade => (
			G2GradeChoice::standard_choices(),
			clamp_36ch("1×: Выбрать  2×: Назад"),
		),
	};

	G2LearnCard {
		card_id: format!(
			"{}:{}:{}",
			due_card.node_id, due_card.cue_id, due_card.schedule.revision
		),
		node_id: due_card.node_id.clone(),
		cue_id: due_card.cue_id.clone(),
		node_title: clamp_36ch(&due_card.node_title),
		level: due_card.level,
		revision: due_card.schedule.revision,
		phase,
		title,
		prompt_lines,
		answer_lines,
		choices,
		footer,
		due_remaining,
	}
}
