//! Shared host/Android Even G2 helpers for Tern Learn:
//! - non-blocking cached idle summary for [`crate::view::g2_dashboard`],
//! - dedicated generation-fenced [`LearnHudSession`] strictly separate from
//!   agent approval `Snapshot`s,
//! - offline-resilient review queue with idempotent `merge_review_events` flush.

use std::{
	collections::BTreeSet,
	path::PathBuf,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use tern_learn::{
	LearnPaths,
	fsrs::Rating,
	g2::{
		G2_CARD_MAX_LINES, G2_PROMPT_MAX_LINES, G2GradeChoice, G2IdleSummary, G2LearnPhase,
		clamp_36ch, strip_tofu, wrap_36ch,
	},
	plan::{build_g2_card, build_g2_idle_summary},
	store::{DueCard, LearnStore, ReviewEvent},
};

const IDLE_CACHE_TTL: Duration = Duration::from_secs(15);

struct CachedIdle {
	fetched_at: Instant,
	data_root:  PathBuf,
	summary:    G2IdleSummary,
}

static IDLE_CACHE: Mutex<Option<CachedIdle>> = Mutex::new(None);

/// Clears the cached Even G2 dashboard idle summary so the next poll reflects
/// recent review mutations immediately.
pub fn invalidate_idle_summary_cache() {
	*IDLE_CACHE.lock() = None;
}

/// Best-effort, cached idle-only Learn summary for `g2_dashboard.rs`.
///
/// Never panics, never creates a missing directory on disk, and falls back
/// cleanly to `None` if the store directory does not exist or cannot be opened.
pub fn cached_idle_summary(now_ms: i64) -> Option<G2IdleSummary> {
	let paths = LearnPaths::resolve().ok()?;
	if !paths.data_root.exists() {
		return None;
	}
	{
		let guard = IDLE_CACHE.lock();
		if let Some(entry) = guard.as_ref()
			&& entry.data_root == paths.data_root
			&& entry.fetched_at.elapsed() < IDLE_CACHE_TTL
		{
			return Some(entry.summary.clone());
		}
	}
	let summary = match LearnStore::open_default() {
		Ok(store) => build_g2_idle_summary(&store, now_ms),
		Err(_) => G2IdleSummary { due_count: 0, next_topic: None, fresh: false },
	};
	*IDLE_CACHE.lock() = Some(CachedIdle {
		fetched_at: Instant::now(),
		data_root:  paths.data_root,
		summary:    summary.clone(),
	});
	Some(summary)
}

/// Wire-ready list item emitted by [`LearnHudSession::frame_view`] during Grade phase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearnListItem {
	/// Stable item identifier echoed by Even G2 `ListContainer`.
	pub id:        String,
	/// Sanitized Russian label (`<= 36ch`, tofu-free).
	pub label:     String,
	/// Generation-bound gesture target identifier encoding `(node, cue, rating, rev)`.
	pub target_id: String,
	/// Whether this row is currently highlighted.
	pub selected:  bool,
}

/// Wire-ready projection of the current Even G2 Learn frame matching `app/tern-g2`'s
/// `screen: "learn"` contract (`Prompt` / `Reveal` / `Grade` / `Done`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearnFrameView {
	/// Header title (`<= 36ch`, tofu-free).
	pub title:          String,
	/// Body lines (`<= 4 × 36ch` on Prompt/Reveal/Done; `<= 2 × 36ch` on Grade).
	pub lines:          Vec<String>,
	/// Gesture hint footer (`<= 36ch`, tofu-free).
	pub footer:         String,
	/// `true` strictly in `Reveal` phase (bordered answer card).
	pub review:         bool,
	/// 1-based current page number.
	pub page:           usize,
	/// Total pages (`>= 1`).
	pub pages:          usize,
	/// Generation-bound focus identifier (`learn:<phase>:<node>:<cue>:<rev>`).
	pub focus_id:       String,
	/// Primary action token (`reveal` | `grade` | `apply_grade` | `back`).
	pub primary_action: &'static str,
	/// Non-empty ONLY in `Grade` phase (`Помню / Трудно / Снова / Неясно`).
	pub list_items:     Vec<LearnListItem>,
	/// Number of due cards remaining including the active card.
	pub due_remaining:  usize,
}

/// Result of applying a validated grade gesture on Even G2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LearnGradeOutcome {
	/// Graded curriculum node slug.
	pub node_id:     String,
	/// Graded cue identifier.
	pub cue_id:      String,
	/// Applied `FSRS-6` rating (`None` for non-scheduling `FlagUnclear`).
	pub rating:      Option<Rating>,
	/// `true` when flagged as `Неясно` without mutating `FSRS-6` intervals.
	pub unclear:     bool,
	/// `true` when written immediately to `LearnStore`.
	pub persisted:   bool,
	/// `true` when buffered into the offline queue awaiting later merge.
	pub queued_only: bool,
}

#[derive(Clone, Debug)]
struct ActiveLearnCard {
	card:          DueCard,
	phase:         G2LearnPhase,
	due_remaining: usize,
	scroll:        usize,
}

/// Dedicated Even G2 Learn HUD session state, strictly separate from agent
/// approval `Snapshot`s.
///
/// Every card open, phase transition (`Prompt -> Reveal -> Grade`), and card
/// advancement increments `card_rev`, generating fresh generation-bound
/// `focus_id` and `target_id` values so stale taps or duplicate commands can
/// never grade the wrong card or leak into agent approvals.
#[derive(Clone, Debug)]
pub struct LearnHudSession {
	active:          Option<ActiveLearnCard>,
	pending_cards:   Vec<DueCard>,
	skipped_unclear: BTreeSet<(String, String)>,
	card_rev:        u64,
	grade_cursor:    usize,
	reviewed_count:  usize,
	offline_queue:   Vec<ReviewEvent>,
	store_paths:     Option<LearnPaths>,
}

impl Default for LearnHudSession {
	fn default() -> Self {
		Self {
			active:          None,
			pending_cards:   Vec::new(),
			skipped_unclear: BTreeSet::new(),
			card_rev:        1,
			grade_cursor:    0,
			reviewed_count:  0,
			offline_queue:   Vec::new(),
			store_paths:     None,
		}
	}
}

impl LearnHudSession {
	/// Opens (or re-opens) a Learn review session backed by `store` if provided,
	/// or `LearnStore::open_default()` when `store` is `None`.
	pub fn open(&mut self, store: Option<&LearnStore>, now_ms: i64) {
		self.skipped_unclear.clear();
		self.grade_cursor = 0;
		self.reviewed_count = 0;

		let loaded = if let Some(s) = store {
			self.store_paths = Some(s.paths().clone());
			self.flush_offline_into(s);
			s.due_cards(now_ms).ok()
		} else {
			self.store_paths = None;
			LearnStore::open_default().ok().and_then(|s| {
				self.flush_offline_into(&s);
				s.due_cards(now_ms).ok()
			})
		};

		if let Some(cards) = loaded {
			self.load_cards(cards);
		} else if !self.pending_cards.is_empty() {
			let cards = std::mem::take(&mut self.pending_cards);
			self.load_cards(cards);
		} else {
			self.active = None;
			self.bump_rev();
		}
	}

	/// Opens a session from an explicit preloaded card list (useful for offline
	/// mobile snapshots and deterministic tests).
	pub fn open_with_cards(&mut self, cards: Vec<DueCard>, store_paths: Option<LearnPaths>) {
		self.store_paths = store_paths;
		self.skipped_unclear.clear();
		self.grade_cursor = 0;
		self.reviewed_count = 0;
		self.load_cards(cards);
	}

	fn load_cards(&mut self, cards: Vec<DueCard>) {
		let filtered: Vec<DueCard> = cards
			.into_iter()
			.filter(|c| !self.skipped_unclear.contains(&(c.node_id.clone(), c.cue_id.clone())))
			.collect();
		let remaining = filtered.len();
		let mut iter = filtered.into_iter();
		if let Some(first) = iter.next() {
			self.pending_cards = iter.collect();
			self.active = Some(ActiveLearnCard {
				card:          first,
				phase:         G2LearnPhase::Prompt,
				due_remaining: remaining,
				scroll:        0,
			});
		} else {
			self.pending_cards.clear();
			self.active = None;
		}
		self.grade_cursor = 0;
		self.bump_rev();
	}

	fn bump_rev(&mut self) {
		self.card_rev = self.card_rev.saturating_add(1).max(1);
	}

	/// Current monotonic Learn card/phase revision.
	pub const fn card_rev(&self) -> u64 {
		self.card_rev
	}

	/// Current phase (`None` when all due cards are finished / empty).
	pub fn phase(&self) -> Option<G2LearnPhase> {
		self.active.as_ref().map(|a| a.phase)
	}

	/// Active card metadata, if any.
	pub fn active_card(&self) -> Option<&DueCard> {
		self.active.as_ref().map(|a| &a.card)
	}

	/// Number of cards graded during the current Learn session.
	pub const fn reviewed_count(&self) -> usize {
		self.reviewed_count
	}

	/// Queued offline reviews awaiting flush to `LearnStore`.
	pub fn offline_queue(&self) -> &[ReviewEvent] {
		&self.offline_queue
	}

	/// Compact state key for `Phone`'s `interaction_epoch` invalidation.
	pub fn state_key(&self) -> (u64, u8, usize, usize) {
		let (phase_code, scroll) = match &self.active {
			None => (0, 0),
			Some(a) => (
				match a.phase {
					G2LearnPhase::Prompt => 1,
					G2LearnPhase::Reveal => 2,
					G2LearnPhase::Grade => 3,
				},
				a.scroll,
			),
		};
		(self.card_rev, phase_code, scroll, self.grade_cursor)
	}

	/// Exact generation-bound `focusId` for the currently rendered Learn frame.
	pub fn expected_focus_id(&self) -> String {
		match &self.active {
			Some(a) => match a.phase {
				G2LearnPhase::Prompt => {
					format!("learn:prompt:{}:{}:{}", a.card.node_id, a.card.cue_id, self.card_rev)
				},
				G2LearnPhase::Reveal => {
					format!("learn:reveal:{}:{}:{}", a.card.node_id, a.card.cue_id, self.card_rev)
				},
				G2LearnPhase::Grade => {
					format!("learn:grade:{}:{}:{}", a.card.node_id, a.card.cue_id, self.card_rev)
				},
			},
			None => format!("learn:done:{}", self.card_rev),
		}
	}

	/// Exact generation-bound `targetId` for one Grade choice (`good|hard|again|unclear`).
	pub fn grade_target_id(&self, choice_slug: &str) -> Option<String> {
		let a = self.active.as_ref()?;
		if a.phase != G2LearnPhase::Grade {
			return None;
		}
		Some(format!(
			"learn:grade:{}:{}:{}:{}",
			a.card.node_id, a.card.cue_id, choice_slug, self.card_rev
		))
	}

	/// Validates that `target_id` matches the live `Prompt` or `Reveal` `focusId`.
	pub fn matches_advance_target(&self, target_id: &str) -> Option<G2LearnPhase> {
		let a = self.active.as_ref()?;
		if !matches!(a.phase, G2LearnPhase::Prompt | G2LearnPhase::Reveal) {
			return None;
		}
		(target_id == self.expected_focus_id()).then_some(a.phase)
	}

	/// Validates that `target_id` matches one of the 4 live `Grade` choices for the
	/// exact active `(node_id, cue_id, card_rev)`.
	pub fn parse_grade_target(&self, target_id: &str) -> Option<G2GradeChoice> {
		let a = self.active.as_ref()?;
		if a.phase != G2LearnPhase::Grade {
			return None;
		}
		for choice in G2GradeChoice::standard_choices() {
			if self.grade_target_id(&choice.target_id).as_deref() == Some(target_id) {
				return Some(choice);
			}
		}
		None
	}

	/// Steps scroll (in Prompt/Reveal) or moves the Grade cursor (`up`/`down`).
	pub fn step(&mut self, down: bool) -> bool {
		let Some(a) = self.active.as_mut() else {
			return false;
		};
		match a.phase {
			G2LearnPhase::Grade => {
				let choices = G2GradeChoice::standard_choices().len();
				let prev = self.grade_cursor;
				if down {
					self.grade_cursor = (self.grade_cursor + 1).min(choices.saturating_sub(1));
				} else {
					self.grade_cursor = self.grade_cursor.saturating_sub(1);
				}
				self.grade_cursor != prev
			},
			G2LearnPhase::Prompt | G2LearnPhase::Reveal => {
				let prev = a.scroll;
				if down {
					let total_lines = match a.phase {
						G2LearnPhase::Prompt => wrap_36ch(&a.card.prompt, G2_CARD_MAX_LINES).len(),
						G2LearnPhase::Reveal => a.card.answer_lines.len(),
						G2LearnPhase::Grade => 0,
					};
					let pages = total_lines.div_ceil(G2_CARD_MAX_LINES).max(1);
					a.scroll = (a.scroll + 1).min(pages - 1);
				} else {
					a.scroll = a.scroll.saturating_sub(1);
				}
				a.scroll != prev
			},
		}
	}

	/// Advances `Prompt -> Reveal` or `Reveal -> Grade`, strictly validating `target_id`.
	///
	/// Returns `true` when the transition succeeded and `card_rev` was bumped, or
	/// `false` if `target_id` is stale/mismatched.
	pub fn advance_with_target(&mut self, target_id: &str) -> bool {
		let Some(phase) = self.matches_advance_target(target_id) else {
			return false;
		};
		if let Some(a) = self.active.as_mut() {
			a.phase = match phase {
				G2LearnPhase::Prompt => G2LearnPhase::Reveal,
				G2LearnPhase::Reveal => G2LearnPhase::Grade,
				G2LearnPhase::Grade => return false,
			};
			a.scroll = 0;
			self.grade_cursor = 0;
			self.bump_rev();
			return true;
		}
		false
	}

	/// Validates `target_id` against the exact active `(node_id, cue_id, card_rev)`
	/// in `Grade` phase, records the review into `LearnStore` (or offline queue on
	/// store unavailability), and advances to the next due card or completion screen.
	///
	/// Returns `None` on ANY stale or mismatched `target_id` with ZERO mutation.
	pub fn apply_grade(
		&mut self,
		target_id: &str,
		now_ms: i64,
		device_id: &str,
		elapsed_ms: u64,
	) -> Option<LearnGradeOutcome> {
		let choice = self.parse_grade_target(target_id)?;
		let active = self.active.as_ref()?;
		let node_id = active.card.node_id.clone();
		let cue_id = active.card.cue_id.clone();

		let event = if choice.flag_unclear {
			self.skipped_unclear.insert((node_id.clone(), cue_id.clone()));
			ReviewEvent::flag_unclear(&node_id, &cue_id, now_ms, device_id, elapsed_ms)
		} else {
			ReviewEvent::graded(
				&node_id,
				&cue_id,
				choice.rating?,
				now_ms,
				device_id,
				elapsed_ms,
			)
		};

		let (persisted, next_cards) = self.persist_review_and_reload(event, now_ms);
		self.reviewed_count = self.reviewed_count.saturating_add(1);

		if let Some(cards) = next_cards {
			self.load_cards(cards);
		} else {
			let remaining = std::mem::take(&mut self.pending_cards);
			self.load_cards(remaining);
		}

		Some(LearnGradeOutcome {
			node_id,
			cue_id,
			rating: choice.rating,
			unclear: choice.flag_unclear,
			persisted,
			queued_only: !persisted,
		})
	}

	fn open_store(&self) -> Option<LearnStore> {
		match &self.store_paths {
			Some(paths) => LearnStore::open(paths.clone()).ok(),
			None => LearnStore::open_default().ok(),
		}
	}

	fn flush_offline_into(&mut self, store: &LearnStore) {
		if self.offline_queue.is_empty() {
			return;
		}
		if store.merge_review_events(&self.offline_queue).is_ok() {
			self.offline_queue.clear();
			invalidate_idle_summary_cache();
		}
	}

	fn persist_review_and_reload(
		&mut self,
		event: ReviewEvent,
		now_ms: i64,
	) -> (bool, Option<Vec<DueCard>>) {
		if let Some(store) = self.open_store() {
			let mut batch = std::mem::take(&mut self.offline_queue);
			if !batch.iter().any(|e| e.event_id == event.event_id) {
				batch.push(event);
			}
			if store.merge_review_events(&batch).is_ok() {
				invalidate_idle_summary_cache();
				let next = store.due_cards(now_ms).ok();
				return (true, next);
			}
			self.offline_queue = batch;
			return (false, None);
		}
		if !self.offline_queue.iter().any(|e| e.event_id == event.event_id) {
			self.offline_queue.push(event);
		}
		(false, None)
	}

	/// Projects the current Learn state into wire-ready Even G2 `screen: "learn"` fields.
	pub fn frame_view(&self) -> LearnFrameView {
		let Some(active) = &self.active else {
			let mut lines = vec![String::from("Все карточки пройдены")];
			if self.reviewed_count > 0 {
				lines.push(clamp_36ch(&format!("Повторено: {}", self.reviewed_count)));
			}
			return LearnFrameView {
				title:          String::from("Учёба · Готово"),
				lines,
				footer:         String::from("2×: Домой"),
				review:         false,
				page:           1,
				pages:          1,
				focus_id:       self.expected_focus_id(),
				primary_action: "back",
				list_items:     Vec::new(),
				due_remaining:  0,
			};
		};

		let g2_card = build_g2_card(&active.card, active.phase, active.due_remaining);
		let title = clamp_36ch(&strip_tofu(&g2_card.title));
		let focus_id = self.expected_focus_id();

		match active.phase {
			G2LearnPhase::Prompt => {
				let mut lines = wrap_36ch(&active.card.prompt, G2_CARD_MAX_LINES);
				if lines.is_empty() {
					lines.push(clamp_36ch(&active.card.node_title));
				}
				LearnFrameView {
					title,
					lines,
					footer: String::from("1×: Ответ · 2×: Назад"),
					review: false,
					page: 1,
					pages: 1,
					focus_id,
					primary_action: "reveal",
					list_items: Vec::new(),
					due_remaining: active.due_remaining,
				}
			},
			G2LearnPhase::Reveal => {
				let mut lines: Vec<String> = g2_card
					.answer_lines
					.into_iter()
					.take(G2_CARD_MAX_LINES)
					.map(|l| clamp_36ch(&l))
					.filter(|l| !l.is_empty())
					.collect();
				if lines.is_empty() {
					lines.push(String::from("(нет ответа)"));
				}
				LearnFrameView {
					title,
					lines,
					footer: String::from("1×: Оценить · 2×: Назад"),
					review: true,
					page: 1,
					pages: 1,
					focus_id,
					primary_action: "grade",
					list_items: Vec::new(),
					due_remaining: active.due_remaining,
				}
			},
			G2LearnPhase::Grade => {
				let prompt_lines = wrap_36ch(&active.card.prompt, G2_PROMPT_MAX_LINES);
				let list_items: Vec<LearnListItem> = g2_card
					.choices
					.into_iter()
					.enumerate()
					.map(|(idx, choice)| {
						let target = self
							.grade_target_id(&choice.target_id)
							.unwrap_or_else(|| choice.target_id.clone());
						LearnListItem {
							id:        target.clone(),
							label:     clamp_36ch(&choice.label),
							target_id: target,
							selected:  idx == self.grade_cursor,
						}
					})
					.collect();
				LearnFrameView {
					title,
					lines: prompt_lines,
					footer: String::from("1×: Оценить · 2×: Назад"),
					review: false,
					page: 1,
					pages: 1,
					focus_id,
					primary_action: "apply_grade",
					list_items,
					due_remaining: active.due_remaining,
				}
			},
		}
	}
}

#[cfg(test)]
mod tests {
	use tern_learn::g2::is_tofu_free;

	use super::*;

	fn temp_store() -> (tempfile::TempDir, LearnStore) {
		let dir = tempfile::tempdir().expect("tempdir");
		let paths = LearnPaths::from_roots(dir.path().join("data"), dir.path().join("export"));
		let store = LearnStore::open(paths).expect("open learn store");
		(dir, store)
	}

	#[test]
	fn learn_session_full_phase_cycle_fencing_and_completion() {
		let (_dir, store) = temp_store();
		let now = 1_750_000_000_000_i64;
		let mut session = LearnHudSession::default();
		session.open(Some(&store), now);

		// Phase 1: Prompt
		let f1 = session.frame_view();
		assert!(!f1.review);
		assert!(f1.list_items.is_empty());
		assert!(f1.focus_id.starts_with("learn:prompt:"));
		assert_eq!(f1.footer, "1×: Ответ · 2×: Назад");
		assert!(f1.lines.len() <= G2_CARD_MAX_LINES);
		assert!(f1.lines.iter().all(|l| is_tofu_free(l) && l.chars().count() <= 36));
		let first_node = session.active_card().unwrap().node_id.clone();

		// Stale / wrong target rejected on Prompt
		assert!(!session.advance_with_target("learn:prompt:wrong:cue:999"));
		assert!(!session.advance_with_target("review:1"));
		assert_eq!(session.phase(), Some(G2LearnPhase::Prompt));

		// Valid advance -> Phase 2: Reveal
		let rev1 = session.card_rev();
		assert!(session.advance_with_target(&f1.focus_id));
		assert!(session.card_rev() > rev1);
		let f2 = session.frame_view();
		assert!(f2.review);
		assert!(f2.list_items.is_empty());
		assert!(f2.focus_id.starts_with("learn:reveal:"));
		assert_eq!(f2.footer, "1×: Оценить · 2×: Назад");
		assert!(f2.lines.len() <= G2_CARD_MAX_LINES);
		assert!(f2.lines.iter().all(|l| is_tofu_free(l) && l.chars().count() <= 36));

		// Replaying Phase 1 focus_id MUST NOT advance Phase 2!
		assert!(!session.advance_with_target(&f1.focus_id));
		assert_eq!(session.phase(), Some(G2LearnPhase::Reveal));

		// Valid advance -> Phase 3: Grade
		let rev2 = session.card_rev();
		assert!(session.advance_with_target(&f2.focus_id));
		assert!(session.card_rev() > rev2);
		let f3 = session.frame_view();
		assert!(!f3.review);
		assert_eq!(f3.list_items.len(), 4);
		assert_eq!(
			f3.list_items.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(),
			vec!["Помню", "Трудно", "Снова", "Неясно"]
		);
		assert!(f3.lines.len() <= G2_PROMPT_MAX_LINES);
		assert!(f3.list_items.iter().all(|i| i.target_id.len() <= 128));

		// Stale target MUST be rejected and NEVER grade!
		assert!(session.apply_grade("learn:grade:wrong:cue:good:1", now, "g2", 1000).is_none());
		assert!(session.apply_grade(&f2.focus_id, now, "g2", 1000).is_none());
		assert_eq!(session.reviewed_count(), 0);

		// Valid grade ("Помню" = good) persists to LearnStore and advances to next due card!
		let good_target = f3.list_items[0].target_id.clone();
		let res = session
			.apply_grade(&good_target, now, "g2", 2400)
			.expect("valid grade applied");
		assert!(res.persisted);
		assert_eq!(res.node_id, first_node);
		assert_eq!(res.rating, Some(Rating::Good));
		assert!(!res.unclear);
		assert_eq!(session.reviewed_count(), 1);
		assert_eq!(store.schedule(&first_node).unwrap().reps, 1);

		// Replaying previous card's grade target MUST be rejected on next card!
		assert!(session.apply_grade(&good_target, now + 100, "g2", 500).is_none());

		// Flag next card as "Неясно" -> does NOT mutate FSRS schedule, advances cleanly!
		let next_node = session.active_card().unwrap().node_id.clone();
		let before_sched = store.schedule(&next_node).unwrap();
		let p = session.frame_view();
		assert!(session.advance_with_target(&p.focus_id));
		let r = session.frame_view();
		assert!(session.advance_with_target(&r.focus_id));
		let g = session.frame_view();
		let unclear_target = g.list_items[3].target_id.clone();
		let res2 = session
			.apply_grade(&unclear_target, now + 500, "g2", 1800)
			.expect("unclear applied");
		assert!(res2.unclear && res2.rating.is_none() && res2.persisted);
		let after_sched = store.schedule(&next_node).unwrap();
		assert_eq!(before_sched.reps, after_sched.reps);
		assert_eq!(before_sched.due_at_ms, after_sched.due_at_ms);

		// Drain remaining starter due cards -> clean completion frame
		while session.active_card().is_some() {
			let fp = session.frame_view();
			assert!(session.advance_with_target(&fp.focus_id));
			let fr = session.frame_view();
			assert!(session.advance_with_target(&fr.focus_id));
			let fg = session.frame_view();
			let target = fg.list_items[0].target_id.clone();
			assert!(session.apply_grade(&target, now + 1000, "g2", 1000).is_some());
		}
		let done = session.frame_view();
		assert_eq!(done.title, "Учёба · Готово");
		assert_eq!(done.lines[0], "Все карточки пройдены");
		assert_eq!(done.footer, "2×: Домой");
		assert!(done.list_items.is_empty());
		assert!(!done.review);
	}
}
