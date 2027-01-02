//! Strictly read-only friction detector for `tern-learn` JSONL event logs.
//!
//! Designed for zero-token `L0` watchers (such as `tern daemon` Proactive Carly
//! Scenario 2): reads ONLY `sessions/events.jsonl` and `reviews/events.jsonl`
//! directly from disk — NEVER acquires `writer.lock`, NEVER opens `fsrs.sqlite`,
//! NEVER creates directories, and NEVER mutates any file.
//!
//! Counts per-node friction signals matching the Proactive Carly contract:
//! - [`SessionEventKind::SideQuestionAsked`] (including seedless `Разбор` questions)
//! - [`SessionEventKind::IDontKnow`]
//! - [`SessionEventKind::HintUsed`] with `rung >= deep_hint_min_rung` (default `3`)
//! - [`ReviewEvent`] with `unclear_flag == true` (`FlagUnclear`)
//!
//! Also tracks `Разбор` stall turns (`>= 4` turns without any `CheckAttempt` or
//! `PracticeAttempt`).

use std::{
	collections::{BTreeMap, BTreeSet},
	fs::File,
	io::{BufRead as _, BufReader},
	path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
	LearnError, LearnMode, LearnPaths, LearnResult,
	curriculum::find_node,
	store::{ReviewEvent, SessionEvent, SessionEventKind},
};

/// Default minimum combined friction signals on one node to trigger a reflection audit.
pub const DEFAULT_FRICTION_THRESHOLD: u32 = 3;

/// Default minimum `Разбор` turns without `CheckAttempt` / `PracticeAttempt` to trigger a stall.
pub const DEFAULT_RAZBOR_STALL_TURNS: u32 = 4;

/// Default minimum hint rung (`R3+`) counted as a deep-hint friction signal.
pub const DEFAULT_DEEP_HINT_MIN_RUNG: u8 = 3;

/// Default cap on recent side-question texts retained per node.
pub const DEFAULT_MAX_RECENT_QUESTIONS: usize = 10;

/// Configuration for strictly read-only friction scanning over JSONL logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrictionConfig {
	/// Optional inclusive lower bound (Unix milliseconds) for events to include.
	/// When `None`, all events in the logs are scanned.
	pub since_ms:             Option<i64>,
	/// Minimum combined friction events on one node to fire
	/// [`FrictionTriggerReason::FrictionSignalsThreshold`]. Default: `3`.
	pub friction_threshold:   u32,
	/// Minimum `Разбор` turns without any `CheckAttempt` / `PracticeAttempt` to fire
	/// [`FrictionTriggerReason::RazborStallWithoutAttempts`]. Default: `4`.
	pub razbor_stall_turns:   u32,
	/// Minimum hint rung counted as friction (`rung >= deep_hint_min_rung`). Default: `3`.
	pub deep_hint_min_rung:   u8,
	/// Maximum recent side-question texts kept per node. Default: `10`.
	pub max_recent_questions: usize,
}

impl Default for FrictionConfig {
	fn default() -> Self {
		Self {
			since_ms:             None,
			friction_threshold:   DEFAULT_FRICTION_THRESHOLD,
			razbor_stall_turns:   DEFAULT_RAZBOR_STALL_TURNS,
			deep_hint_min_rung:   DEFAULT_DEEP_HINT_MIN_RUNG,
			max_recent_questions: DEFAULT_MAX_RECENT_QUESTIONS,
		}
	}
}

/// Reason why a curriculum node crossed an L0 friction trigger threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrictionTriggerReason {
	/// Combined friction signals (`SideQuestionAsked`, `IDontKnow`,
	/// `HintUsed(>=3)`, `FlagUnclear`) reached `friction_threshold`.
	FrictionSignalsThreshold,
	/// Learner spent `>= razbor_stall_turns` turns in `Разбор` without any
	/// `CheckAttempt` or `PracticeAttempt`.
	RazborStallWithoutAttempts,
}

/// Per-node friction summary computed purely from append-only JSONL logs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeFrictionSummary {
	/// Curriculum node slug (e.g. `"l0-log-odds"`).
	pub node_id:                 String,
	/// Russian node title if known in the embedded curriculum.
	pub node_title:              Option<String>,
	/// Total `SideQuestionAsked` events on this node.
	pub side_questions:          u32,
	/// Subset of `side_questions` where `variant_id.is_none()` (conversational / `Разбор`).
	pub seedless_side_questions: u32,
	/// Total `IDontKnow` events on this node.
	pub idk_count:               u32,
	/// Total `HintUsed` events with `rung >= deep_hint_min_rung`.
	pub deep_hints:              u32,
	/// Total `FlagUnclear` review events on this node.
	pub flag_unclear:            u32,
	/// Combined friction signal total (`side_questions + idk_count + deep_hints + flag_unclear`).
	pub total_friction_signals:  u32,
	/// `Разбор` engagement turns (`VisitLesson(Razbor)`, seedless `SideQuestionAsked`,
	/// seedless `ThinkingTrace`, `LabRun`).
	pub razbor_turns:            u32,
	/// Total `CheckAttempt` events on this node.
	pub check_attempts:          u32,
	/// Total `PracticeAttempt` events on this node.
	pub practice_attempts:       u32,
	/// Trigger reasons satisfied for this node (empty when below thresholds).
	pub trigger_reasons:         Vec<FrictionTriggerReason>,
	/// `true` iff at least one trigger fired (`!trigger_reasons.is_empty()`).
	pub triggered:               bool,
	/// Most recent Side Question texts (chronological, capped at `max_recent_questions`).
	pub recent_questions:        Vec<String>,
	/// Earliest event timestamp (Unix ms) seen for this node in the scan window.
	pub first_event_ms:          Option<i64>,
	/// Latest event timestamp (Unix ms) seen for this node in the scan window.
	pub last_event_ms:           Option<i64>,
}

/// Complete read-only friction report returned by [`scan_friction`] and [`scan_friction_files`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrictionReport {
	/// Path to `sessions/events.jsonl` scanned.
	pub session_events_path: PathBuf,
	/// Path to `reviews/events.jsonl` scanned.
	pub review_events_path:  PathBuf,
	/// Configuration used for this scan.
	pub config:              FrictionConfig,
	/// Unique session events observed inside the time window.
	pub session_events_seen: usize,
	/// Unique review events observed inside the time window.
	pub review_events_seen:  usize,
	/// Malformed or partial JSONL lines skipped safely without failing the scan.
	pub malformed_lines:     usize,
	/// Latest activity timestamp (Unix ms) across all scanned events.
	pub last_activity_ms:    Option<i64>,
	/// Per-node friction summaries ordered by `total_friction_signals` desc, `node_id` asc.
	pub nodes:               Vec<NodeFrictionSummary>,
	/// Subset of `nodes` where `triggered == true`.
	pub triggered_nodes:     Vec<NodeFrictionSummary>,
}

/// Scans default resolved [`LearnPaths`] strictly read-only (no lock, no SQLite).
pub fn scan_friction_default(config: FrictionConfig) -> LearnResult<FrictionReport> {
	let paths = LearnPaths::resolve()?;
	scan_friction(&paths, config)
}

/// Scans `paths.session_events_jsonl()` and `paths.review_events_jsonl()` strictly
/// read-only without acquiring `writer.lock` or opening `fsrs.sqlite`.
pub fn scan_friction(paths: &LearnPaths, config: FrictionConfig) -> LearnResult<FrictionReport> {
	scan_friction_files(&paths.session_events_jsonl(), &paths.review_events_jsonl(), config)
}

/// Scans explicit `sessions/events.jsonl` and `reviews/events.jsonl` paths strictly
/// read-only without acquiring `writer.lock` or opening `fsrs.sqlite`.
///
/// Missing files are treated as empty logs; partial/malformed lines are counted in
/// `malformed_lines` and skipped so background L0 watchers never crash mid-append.
pub fn scan_friction_files(
	session_events_path: &Path,
	review_events_path: &Path,
	config: FrictionConfig,
) -> LearnResult<FrictionReport> {
	let (raw_sessions, bad_sessions) = read_jsonl_lenient::<SessionEvent>(session_events_path)?;
	let (raw_reviews, bad_reviews) = read_jsonl_lenient::<ReviewEvent>(review_events_path)?;

	let mut seen_sessions = BTreeSet::new();
	let mut sessions: Vec<SessionEvent> = raw_sessions
		.into_iter()
		.filter(|ev| config.since_ms.is_none_or(|since| ev.timestamp_ms >= since))
		.filter(|ev| seen_sessions.insert(ev.event_id.clone()))
		.collect();
	sessions.sort_by(|a, b| {
		a.timestamp_ms
			.cmp(&b.timestamp_ms)
			.then_with(|| a.event_id.cmp(&b.event_id))
	});

	let mut seen_reviews = BTreeSet::new();
	let mut reviews: Vec<ReviewEvent> = raw_reviews
		.into_iter()
		.filter(|ev| config.since_ms.is_none_or(|since| ev.reviewed_at_ms >= since))
		.filter(|ev| seen_reviews.insert(ev.event_id.clone()))
		.collect();
	reviews.sort_by(|a, b| {
		a.reviewed_at_ms
			.cmp(&b.reviewed_at_ms)
			.then_with(|| a.event_id.cmp(&b.event_id))
	});

	let mut acc_map: BTreeMap<String, NodeAccum> = BTreeMap::new();
	let mut last_activity_ms: Option<i64> = None;

	for ev in &sessions {
		bump_max(&mut last_activity_ms, ev.timestamp_ms);
		let acc = acc_map.entry(ev.node_id.clone()).or_default();
		acc.record_timestamp(ev.timestamp_ms);
		match &ev.kind {
			SessionEventKind::VisitLesson { mode: LearnMode::Razbor, .. } => {
				acc.razbor_turns = acc.razbor_turns.saturating_add(1);
			},
			SessionEventKind::VisitLesson { .. }
			| SessionEventKind::PredictAttempt { .. }
			| SessionEventKind::NodeActivated { .. } => {},
			SessionEventKind::CheckAttempt { .. } => {
				acc.check_attempts = acc.check_attempts.saturating_add(1);
			},
			SessionEventKind::PracticeAttempt { .. } => {
				acc.practice_attempts = acc.practice_attempts.saturating_add(1);
			},
			SessionEventKind::HintUsed { rung, .. } => {
				if *rung >= config.deep_hint_min_rung {
					acc.deep_hints = acc.deep_hints.saturating_add(1);
				}
			},
			SessionEventKind::IDontKnow { .. } => {
				acc.idk_count = acc.idk_count.saturating_add(1);
			},
			SessionEventKind::ThinkingTrace { variant_id: None, .. }
			| SessionEventKind::LabRun { .. } => {
				acc.razbor_turns = acc.razbor_turns.saturating_add(1);
			},
			SessionEventKind::ThinkingTrace { variant_id: Some(_), .. } => {},
			SessionEventKind::SideQuestionAsked { variant_id, question } => {
				acc.side_questions = acc.side_questions.saturating_add(1);
				if variant_id.is_none() {
					acc.seedless_side_questions = acc.seedless_side_questions.saturating_add(1);
					acc.razbor_turns = acc.razbor_turns.saturating_add(1);
				}
				let trimmed = question.trim();
				if !trimmed.is_empty() && config.max_recent_questions > 0 {
					acc.recent_questions.push(trimmed.to_owned());
					if acc.recent_questions.len() > config.max_recent_questions {
						let excess = acc.recent_questions.len() - config.max_recent_questions;
						acc.recent_questions.drain(0..excess);
					}
				}
			},
		}
	}

	for ev in &reviews {
		bump_max(&mut last_activity_ms, ev.reviewed_at_ms);
		let acc = acc_map.entry(ev.node_id.clone()).or_default();
		acc.record_timestamp(ev.reviewed_at_ms);
		if ev.unclear_flag {
			acc.flag_unclear = acc.flag_unclear.saturating_add(1);
		}
	}

	let mut nodes: Vec<NodeFrictionSummary> = acc_map
		.into_iter()
		.map(|(node_id, acc)| {
			let total_friction_signals = acc
				.side_questions
				.saturating_add(acc.idk_count)
				.saturating_add(acc.deep_hints)
				.saturating_add(acc.flag_unclear);

			let mut trigger_reasons = Vec::new();
			if config.friction_threshold > 0 && total_friction_signals >= config.friction_threshold
			{
				trigger_reasons.push(FrictionTriggerReason::FrictionSignalsThreshold);
			}
			if config.razbor_stall_turns > 0
				&& acc.razbor_turns >= config.razbor_stall_turns
				&& acc.check_attempts == 0
				&& acc.practice_attempts == 0
			{
				trigger_reasons.push(FrictionTriggerReason::RazborStallWithoutAttempts);
			}

			let triggered = !trigger_reasons.is_empty();
			let node_title = find_node(&node_id).map(|n| n.title.clone());
			NodeFrictionSummary {
				node_id,
				node_title,
				side_questions: acc.side_questions,
				seedless_side_questions: acc.seedless_side_questions,
				idk_count: acc.idk_count,
				deep_hints: acc.deep_hints,
				flag_unclear: acc.flag_unclear,
				total_friction_signals,
				razbor_turns: acc.razbor_turns,
				check_attempts: acc.check_attempts,
				practice_attempts: acc.practice_attempts,
				trigger_reasons,
				triggered,
				recent_questions: acc.recent_questions,
				first_event_ms: acc.first_event_ms,
				last_event_ms: acc.last_event_ms,
			}
		})
		.collect();

	nodes.sort_by(|a, b| {
		b.triggered
			.cmp(&a.triggered)
			.then_with(|| b.total_friction_signals.cmp(&a.total_friction_signals))
			.then_with(|| b.razbor_turns.cmp(&a.razbor_turns))
			.then_with(|| a.node_id.cmp(&b.node_id))
	});

	let triggered_nodes: Vec<NodeFrictionSummary> =
		nodes.iter().filter(|n| n.triggered).cloned().collect();

	Ok(FrictionReport {
		session_events_path: session_events_path.to_path_buf(),
		review_events_path: review_events_path.to_path_buf(),
		config,
		session_events_seen: sessions.len(),
		review_events_seen: reviews.len(),
		malformed_lines: bad_sessions.saturating_add(bad_reviews),
		last_activity_ms,
		nodes,
		triggered_nodes,
	})
}

#[derive(Default)]
struct NodeAccum {
	side_questions:          u32,
	seedless_side_questions: u32,
	idk_count:               u32,
	deep_hints:              u32,
	flag_unclear:            u32,
	razbor_turns:            u32,
	check_attempts:          u32,
	practice_attempts:       u32,
	recent_questions:        Vec<String>,
	first_event_ms:          Option<i64>,
	last_event_ms:           Option<i64>,
}

impl NodeAccum {
	fn record_timestamp(&mut self, ts: i64) {
		self.first_event_ms = Some(self.first_event_ms.map_or(ts, |prev| prev.min(ts)));
		self.last_event_ms = Some(self.last_event_ms.map_or(ts, |prev| prev.max(ts)));
	}
}

fn bump_max(slot: &mut Option<i64>, ts: i64) {
	*slot = Some(slot.map_or(ts, |prev| prev.max(ts)));
}

fn read_jsonl_lenient<T: for<'de> Deserialize<'de>>(path: &Path) -> LearnResult<(Vec<T>, usize)> {
	if !path.exists() {
		return Ok((Vec::new(), 0));
	}
	let file = File::open(path).map_err(|err| LearnError::io(path, err))?;
	let reader = BufReader::new(file);
	let mut items = Vec::new();
	let mut malformed = 0usize;
	for line_res in reader.lines() {
		let line = line_res.map_err(|err| LearnError::io(path, err))?;
		let trimmed = line.trim();
		if trimmed.is_empty() {
			continue;
		}
		match serde_json::from_str::<T>(trimmed) {
			Ok(parsed) => items.push(parsed),
			Err(_) => malformed = malformed.saturating_add(1),
		}
	}
	Ok((items, malformed))
}
