//! Crash-safe single-writer epistemic store for Tern Learn.
//!
//! Enforces strict 3-way epistemic separation on disk:
//! 1. `graph/nodes.jsonl` & `graph/chains.jsonl` — objective propositions and
//!    joint-premise hyperedges (`premises -> conclusion`), with ZERO stored
//!    mastery percentages.
//! 2. `sessions/events.jsonl` — immutable append-only learner evidence
//!    (`VisitLesson`, `PredictAttempt`, `CheckAttempt`, `PracticeAttempt`,
//!    `HintUsed`, `IDontKnow`, `ThinkingTrace`, `SideQuestionAsked`, `LabRun`,
//!    `NodeActivated`).
//! 3. `reviews/events.jsonl` — immutable append-only review events with
//!    deterministic `event_id` for idempotent cross-device merge.
//! 4. `cues/custom.jsonl` & `cues/drafts.jsonl` — approved custom cues and
//!    deduplicated draft proposals awaiting 1-click approval.
//! 5. `fsrs.sqlite` — rebuildable `SQLite` WAL index + `checkpoint` table.
//! 6. `writer.lock` — exclusive `libc::flock` mutation lock.
//!
//! Crash safety invariant: every mutation acquires `writer.lock`, appends a
//! validated `JSONL` record + `fsync`, then folds unapplied events into
//! `fsrs.sqlite` inside a `BEGIN IMMEDIATE` transaction. Deleting `fsrs.sqlite`
//! loses zero history and [`LearnStore::rebuild_index`] restores the exact
//! schedule and evidence state deterministically.

use std::{
	collections::{BTreeMap, BTreeSet},
	fs::{File, OpenOptions},
	io::{BufRead as _, BufReader, Write as _},
	path::{Path, PathBuf},
};

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};

use crate::{
	DEFAULT_DAILY_GOAL, DOMAIN_TWIN_TITLE, LearnError, LearnMode, LearnPaths, LearnResult,
	PACK_VERSION,
	curriculum::{
		CueTemplate, chains, find_node, nodes, nodes_in_level,
	},
	fsrs::{
		ActivationStatus, CardSchedule, CardState, CueWeightInput, Fsrs6Params, MS_PER_DAY, Rating,
		ReviewOutcome, ReviewScheduleOutput, select_cue,
	},
	g2::validate_g2_cue,
	now_ms, sha256_hex,
	variant::{CueDraftInput, GradeOutcome, PracticeMode, grade_variant, CommittedSolution},
};

const SQLITE_SCHEMA_VERSION: u32 = 1;

/// Process-local lock complementing `libc::flock` when multiple `LearnStore`
/// handles live inside the same process.
static IN_PROCESS_WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Objective proposition record written to `graph/nodes.jsonl` (ZERO mastery %).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRecord {
	/// Curriculum node slug.
	pub id:           String,
	/// Level index `0..=8`.
	pub level:        u8,
	/// Russian proposition title.
	pub title:        String,
	/// Sanitized domain twin name.
	pub domain_twin:  String,
	/// Curriculum pack version that seeded this node.
	pub pack_version: String,
	/// Whether this node activates as `Due` on Day 1.
	pub starter_due:  bool,
}

/// Immutable learner evidence event kind written to `sessions/events.jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEventKind {
	/// Opened a lesson in `Разбор` (or other mode).
	VisitLesson {
		/// Mode in which the lesson was opened.
		mode:                 LearnMode,
		/// Whether the learner viewed the worked example (`Разбор`).
		viewed_worked_example: bool,
	},
	/// Submitted a `Предикт` attempt before reveal.
	PredictAttempt {
		/// Variant identifier.
		variant_id:     String,
		/// Seed used for this variant.
		seed:           u64,
		/// Selected choice ID.
		choice_id:      String,
		/// Whether the choice matched the pre-committed answer.
		is_correct:     bool,
		/// Highest hint rung revealed prior to answer.
		hint_rung_used: Option<u8>,
	},
	/// Submitted an optional check inside `Разбор`.
	CheckAttempt {
		/// Variant identifier.
		variant_id:     String,
		/// Seed used.
		seed:           u64,
		/// Selected choice ID.
		choice_id:      String,
		/// Whether correct.
		is_correct:     bool,
		/// Highest hint rung revealed.
		hint_rung_used: Option<u8>,
	},
	/// Submitted a `Тренировка` active-recall attempt.
	PracticeAttempt {
		/// Variant identifier.
		variant_id:     String,
		/// Practice mode.
		mode:           PracticeMode,
		/// Seed used.
		seed:           u64,
		/// Selected choice ID.
		choice_id:      String,
		/// Whether correct.
		is_correct:     bool,
		/// Highest hint rung revealed.
		hint_rung_used: Option<u8>,
	},
	/// Unlocked one rung (`0..=5`) of the progressive hint ladder.
	HintUsed {
		/// Variant identifier.
		variant_id: String,
		/// Hint rung `0..=5`.
		rung:       u8,
	},
	/// Learner explicitly selected first-class «Не знаю».
	IDontKnow {
		/// Variant identifier (if inside a variant).
		variant_id: Option<String>,
	},
	/// Recorded a brief thinking trace / reasoning note.
	ThinkingTrace {
		/// Optional variant identifier.
		variant_id: Option<String>,
		/// Learner's reasoning text.
		text:       String,
	},
	/// Asked a Side Question (strictly redacted from `model_solution`).
	SideQuestionAsked {
		/// Optional variant identifier.
		variant_id: Option<String>,
		/// Learner question text.
		question:   String,
	},
	/// Evaluated an interactive parametric lab or ran its Python lab script.
	LabRun {
		/// Concrete parameter map evaluated.
		params:        BTreeMap<String, f64>,
		/// Headline computed metric value.
		primary_value: f64,
	},
	/// Explicitly activated a catalog node into the `Due` review queue.
	NodeActivated {
		/// Activation source (`"visit"` | `"manual"` | `"level_unlock"`).
		reason: String,
	},
}

/// One append-only learner session evidence line in `sessions/events.jsonl`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionEvent {
	/// Deterministic unique event identifier.
	pub event_id:     String,
	/// Target curriculum node slug.
	pub node_id:      String,
	/// Unix milliseconds when the event occurred.
	pub timestamp_ms: i64,
	/// Originating device/client identifier (`"desktop"`, `"mobile"`, `"cli"`, `"omp"`, `"agy"`).
	pub device_id:    String,
	/// Structured evidence payload.
	pub kind:         SessionEventKind,
}

/// One append-only spaced-repetition review line in `reviews/events.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewEvent {
	/// Deterministic unique identifier for idempotent deduplication and merge.
	pub event_id:       String,
	/// Target curriculum node slug.
	pub node_id:        String,
	/// Exact cue shown to the learner.
	pub cue_id:         String,
	/// `FSRS-6` grade (`None` when `unclear_flag == true`).
	pub rating:         Option<Rating>,
	/// `true` when the learner flagged the cue as unclear (`FlagUnclear`, no FSRS change).
	pub unclear_flag:   bool,
	/// Unix milliseconds when the review occurred.
	pub reviewed_at_ms: i64,
	/// Originating device identifier (`"g2"`, `"mobile"`, `"desktop"`, `"cli"`).
	pub device_id:      String,
	/// Recall latency in milliseconds.
	pub elapsed_ms:     u64,
}

impl ReviewEvent {
	/// Builds a graded review event with a deterministic `event_id`.
	pub fn graded(
		node_id: impl Into<String>,
		cue_id: impl Into<String>,
		rating: Rating,
		reviewed_at_ms: i64,
		device_id: impl Into<String>,
		elapsed_ms: u64,
	) -> Self {
		let node_id = node_id.into();
		let cue_id = cue_id.into();
		let device_id = device_id.into();
		let event_id = deterministic_review_event_id(
			&device_id,
			&node_id,
			&cue_id,
			reviewed_at_ms,
			Some(rating),
			false,
			elapsed_ms,
		);
		Self {
			event_id,
			node_id,
			cue_id,
			rating: Some(rating),
			unclear_flag: false,
			reviewed_at_ms,
			device_id,
			elapsed_ms,
		}
	}

	/// Builds a non-scheduling `FlagUnclear` review event with deterministic `event_id`.
	pub fn flag_unclear(
		node_id: impl Into<String>,
		cue_id: impl Into<String>,
		reviewed_at_ms: i64,
		device_id: impl Into<String>,
		elapsed_ms: u64,
	) -> Self {
		let node_id = node_id.into();
		let cue_id = cue_id.into();
		let device_id = device_id.into();
		let event_id = deterministic_review_event_id(
			&device_id,
			&node_id,
			&cue_id,
			reviewed_at_ms,
			None,
			true,
			elapsed_ms,
		);
		Self {
			event_id,
			node_id,
			cue_id,
			rating: None,
			unclear_flag: true,
			reviewed_at_ms,
			device_id,
			elapsed_ms,
		}
	}

	/// Converts this stored event into a [`ReviewOutcome`].
	pub fn outcome(&self) -> LearnResult<ReviewOutcome> {
		if self.unclear_flag {
			Ok(ReviewOutcome::FlagUnclear)
		} else if let Some(rating) = self.rating {
			Ok(ReviewOutcome::Graded(rating))
		} else {
			Err(LearnError::Validation(format!(
				"review event {} has neither rating nor unclear_flag",
				self.event_id
			)))
		}
	}
}

/// Approved custom cue persisted in `cues/custom.jsonl`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueRecord {
	/// Unique cue identifier.
	pub cue_id:        String,
	/// Parent curriculum node slug.
	pub node_id:       String,
	/// G2-safe situational prompt (`<= 2×36ch`).
	pub prompt:        String,
	/// G2-safe answer lines (`1..=4 × <= 36ch`).
	pub answer_lines:  Vec<String>,
	/// Provenance (`"approved_draft"` | `"custom"`).
	pub source:        String,
	/// Unix milliseconds when approved/created.
	pub created_at_ms: i64,
}

/// Lifecycle state of a gap-triggered cue draft.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CueDraftStatus {
	/// Awaiting learner 1-click approval.
	Pending,
	/// Approved and promoted to `cues/custom.jsonl`.
	Approved,
	/// Dismissed by the learner.
	Dismissed,
}

impl CueDraftStatus {
	const fn as_str(self) -> &'static str {
		match self {
			Self::Pending => "pending",
			Self::Approved => "approved",
			Self::Dismissed => "dismissed",
		}
	}

	fn parse_str(s: &str) -> Option<Self> {
		match s {
			"pending" => Some(Self::Pending),
			"approved" => Some(Self::Approved),
			"dismissed" => Some(Self::Dismissed),
			_ => None,
		}
	}
}

/// Draft cue record persisted in `cues/drafts.jsonl` (deduplicated by `prompt_hash`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueDraftRecord {
	/// Stable draft identifier (`"draft-<hash12>"`).
	pub draft_id:       String,
	/// Target curriculum node slug.
	pub node_id:        String,
	/// Normalized SHA-256 deduplication key over `(node_id, prompt)`.
	pub prompt_hash:    String,
	/// G2-safe prompt text.
	pub prompt:         String,
	/// G2-safe answer lines.
	pub answer_lines:   Vec<String>,
	/// Why this draft was generated.
	pub trigger:        String,
	/// Current approval status.
	pub status:         CueDraftStatus,
	/// Creation timestamp in Unix milliseconds.
	pub created_at_ms:  i64,
	/// Approval/dismissal timestamp in Unix milliseconds.
	pub resolved_at_ms: Option<i64>,
}

/// Aggregated immutable evidence counters per node stored in `fsrs.sqlite`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeEvidence {
	/// Curriculum node slug.
	pub node_id:               String,
	/// Total lesson visits.
	pub visits:                u32,
	/// Whether the learner has viewed `Разбор` (triggers post-`Разбор` seed bump).
	pub viewed_worked_example: bool,
	/// Total `Предикт` attempts.
	pub predict_attempts:      u32,
	/// Total `Разбор` check attempts.
	pub check_attempts:        u32,
	/// Total `Тренировка` practice attempts.
	pub practice_attempts:     u32,
	/// Total correct graded attempts across modes.
	pub correct_attempts:      u32,
	/// Total first-class «Не знаю» selections.
	pub idk_count:             u32,
	/// Highest hint rung revealed on this node (`None` if zero hints used).
	pub max_hint_rung:         Option<u8>,
	/// Total interactive/Python lab runs.
	pub lab_runs:              u32,
	/// Total Side Questions asked.
	pub side_questions:        u32,
	/// Timestamp of most recent activity on this node.
	pub last_activity_ms:      Option<i64>,
}

/// Per-cue review statistics stored in `fsrs.sqlite`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueStat {
	/// Cue identifier.
	pub cue_id:         String,
	/// Parent node slug.
	pub node_id:        String,
	/// Last graded FSRS rating (`None` if untried or only unclear-flagged).
	pub last_rating:    Option<Rating>,
	/// Total graded reviews for this cue.
	pub review_count:   u32,
	/// Total `FlagUnclear` reports on this cue.
	pub unclear_count:  u32,
	/// Timestamp of last review or flag.
	pub last_review_ms: Option<i64>,
}

/// A resolved due review card ready for CLI, Desktop, Mobile, or Even G2.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DueCard {
	/// Curriculum node slug.
	pub node_id:      String,
	/// Curriculum level `0..=8`.
	pub level:        u8,
	/// Russian node title.
	pub node_title:   String,
	/// Selected cue identifier (pinned during `Learning`/`Relearning`, else weighted).
	pub cue_id:       String,
	/// G2-safe situational prompt (`<= 2×36ch`).
	pub prompt:       String,
	/// G2-safe answer lines (`1..=4 × <= 36ch`).
	pub answer_lines: Vec<String>,
	/// Current `FSRS-6` schedule for the node.
	pub schedule:     CardSchedule,
	/// Current retrievability `R(t, S)` at query time.
	pub retrievability: f64,
}

/// High-level summary returned by `LearnStore::status`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreStatus {
	/// Live epistemic store root directory.
	pub data_root:           PathBuf,
	/// User export/backup root directory.
	pub export_root:         PathBuf,
	/// Seeded curriculum pack version.
	pub pack_version:        String,
	/// Domain twin title.
	pub domain_twin:         String,
	/// Total nodes in the curriculum (`27`).
	pub total_nodes:         usize,
	/// Nodes activated into the review queue (`ActivationStatus::Due`).
	pub active_nodes:        usize,
	/// Nodes currently overdue (`is_due_at(now_ms)`).
	pub due_now:             usize,
	/// Soft daily review target (`6`).
	pub daily_goal:          usize,
	/// Graded reviews completed in the last 24h (`now_ms - 86_400_000..=now_ms`).
	pub reviewed_today:      usize,
	/// Total immutable session events recorded.
	pub session_event_count: usize,
	/// Total immutable review events recorded.
	pub review_event_count:  usize,
	/// Pending gap-triggered cue drafts awaiting 1-click approval.
	pub pending_drafts:      usize,
}

/// Result of idempotent offline review-event merge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeSummary {
	/// Number of incoming events inspected.
	pub received:           usize,
	/// Number of new unique events appended and folded.
	pub applied:            usize,
	/// Number of duplicate `event_id`s safely ignored.
	pub duplicates_ignored: usize,
	/// Whether an out-of-order timestamp triggered a clean chronological rebuild.
	pub triggered_rebuild:  bool,
}

/// Manifest written alongside a consistent backup snapshot (`VACUUM INTO` + JSONL).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
	/// Format identifier (`"tern-learn-backup"`).
	pub format:       String,
	/// Format version (`1`).
	pub version:      u32,
	/// Creation timestamp in Unix milliseconds.
	pub created_at_ms: i64,
	/// Curriculum pack version at backup time.
	pub pack_version: String,
	/// Snapshot directory path.
	pub snapshot_dir: PathBuf,
	/// Map of relative file name -> SHA-256 hex checksum.
	pub files_sha256: BTreeMap<String, String>,
}

/// Diagnostic report returned by `LearnStore::doctor`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
	/// Overall health flag (`true` when zero errors found).
	pub healthy:                    bool,
	/// `SQLite` `PRAGMA integrity_check` result (`"ok"`).
	pub sqlite_integrity:           String,
	/// Number of curriculum nodes present (`27`).
	pub curriculum_nodes:           usize,
	/// Number of session events in JSONL.
	pub jsonl_session_events:       usize,
	/// Number of review events in JSONL.
	pub jsonl_review_events:        usize,
	/// Number of applied events tracked in `SQLite` `checkpoint`.
	pub sqlite_checkpoint_events:   usize,
	/// Whether every bundled and custom cue passes Even G2 constraints.
	pub all_cues_g2_valid:          bool,
	/// Any detected warnings or errors.
	pub issues:                     Vec<String>,
}

/// Computes a deterministic SHA-256 deduplication hash for `(node_id, prompt)`.
pub fn normalize_prompt_hash(node_id: &str, prompt: &str) -> String {
	let normalized_prompt: String = prompt
		.trim()
		.to_lowercase()
		.split_whitespace()
		.collect::<Vec<_>>()
		.join(" ");
	let input = format!("{}|{}", node_id.trim().to_lowercase(), normalized_prompt);
	sha256_hex(input.as_bytes())
}

/// Computes a deterministic `event_id` for a [`ReviewEvent`].
pub fn deterministic_review_event_id(
	device_id: &str,
	node_id: &str,
	cue_id: &str,
	reviewed_at_ms: i64,
	rating: Option<Rating>,
	unclear_flag: bool,
	elapsed_ms: u64,
) -> String {
	let rating_code = rating.map_or(0_u8, Rating::as_u8);
	let raw = format!(
		"rev|{device_id}|{node_id}|{cue_id}|{reviewed_at_ms}|{rating_code}|{unclear_flag}|{elapsed_ms}"
	);
	let digest = sha256_hex(raw.as_bytes());
	format!("rev-{}", &digest[..20])
}

/// Computes a deterministic `event_id` for a [`SessionEvent`].
pub fn deterministic_session_event_id(
	device_id: &str,
	node_id: &str,
	timestamp_ms: i64,
	kind_json: &str,
) -> String {
	let raw = format!("ses|{device_id}|{node_id}|{timestamp_ms}|{kind_json}");
	let digest = sha256_hex(raw.as_bytes());
	format!("ses-{}", &digest[..20])
}

/// RAII exclusive filesystem lock over `writer.lock`.
struct WriterLockGuard {
	_in_proc: parking_lot::MutexGuard<'static, ()>,
	#[cfg(unix)]
	file:     File,
	#[cfg(not(unix))]
	_file:    File,
}

impl WriterLockGuard {
	fn acquire(lock_path: &Path) -> LearnResult<Self> {
		let in_proc = IN_PROCESS_WRITE_LOCK.lock();
		let file = OpenOptions::new()
			.create(true)
			.read(true)
			.write(true)
			.truncate(false)
			.open(lock_path)
			.map_err(|source| LearnError::Lock { path: lock_path.to_path_buf(), source })?;

		#[cfg(unix)]
		{
			use std::os::fd::AsRawFd as _;
			// SAFETY: `file.as_raw_fd()` is a valid open file descriptor owned by `file`
			// for the entire duration of the `flock` call.
			let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
			if rc != 0 {
				return Err(LearnError::Lock {
					path:   lock_path.to_path_buf(),
					source: std::io::Error::last_os_error(),
				});
			}
			Ok(Self { _in_proc: in_proc, file })
		}

		#[cfg(not(unix))]
		{
			Ok(Self { _in_proc: in_proc, _file: file })
		}
	}
}

#[cfg(unix)]
impl Drop for WriterLockGuard {
	fn drop(&mut self) {
		use std::os::fd::AsRawFd as _;
		// SAFETY: `self.file` is still open and locked exclusively by this guard.
		let _ = unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
	}
}

/// Single-writer crash-safe epistemic store for Tern Learn.
pub struct LearnStore {
	paths:  LearnPaths,
	params: Fsrs6Params,
}

impl LearnStore {
	/// Opens (and seeds/recovers if needed) the store at default resolved paths.
	pub fn open_default() -> LearnResult<Self> {
		let paths = LearnPaths::resolve()?;
		Self::open(paths)
	}

	/// Opens (and seeds/recovers if needed) the store at explicit [`LearnPaths`].
	pub fn open(paths: LearnPaths) -> LearnResult<Self> {
		paths.ensure_live_dirs()?;
		let store = Self { paths, params: Fsrs6Params::default() };
		store.initialize_or_recover()?;
		Ok(store)
	}

	/// Returns the store's resolved filesystem paths.
	pub const fn paths(&self) -> &LearnPaths {
		&self.paths
	}

	/// Returns the active `FSRS-6` parameters.
	pub const fn fsrs_params(&self) -> &Fsrs6Params {
		&self.params
	}

	fn initialize_or_recover(&self) -> LearnResult<()> {
		let _lock = WriterLockGuard::acquire(&self.paths.writer_lock_path())?;
		self.sync_curriculum_pack_locked()?;
		self.ensure_append_logs_exist_locked()?;

		let sqlite_path = self.paths.sqlite_path();
		let needs_rebuild = if sqlite_path.exists() {
			match self.open_sqlite() {
				Ok(conn) => !Self::sqlite_schema_healthy(&conn),
				Err(_) => true,
			}
		} else {
			true
		};

		if needs_rebuild {
			self.rebuild_index_locked()?;
		} else {
			let mut conn = self.open_sqlite()?;
			self.catch_up_unapplied_locked(&mut conn)?;
		}
		Ok(())
	}

	/// Writes/updates ONLY objective `graph/nodes.jsonl` and `graph/chains.jsonl`
	/// for `PACK_VERSION`, NEVER overwriting learner `sessions/`, `reviews/`, or `cues/`.
	fn sync_curriculum_pack_locked(&self) -> LearnResult<()> {
		let node_records: Vec<NodeRecord> = nodes()
			.iter()
			.map(|n| NodeRecord {
				id:           n.id.clone(),
				level:        n.level,
				title:        n.title.clone(),
				domain_twin:  DOMAIN_TWIN_TITLE.to_owned(),
				pack_version: PACK_VERSION.to_owned(),
				starter_due:  n.starter_due,
			})
			.collect();
		write_jsonl_atomic(&self.paths.nodes_jsonl(), &node_records)?;
		write_jsonl_atomic(&self.paths.chains_jsonl(), chains())?;
		Ok(())
	}

	fn ensure_append_logs_exist_locked(&self) -> LearnResult<()> {
		for path in [
			self.paths.session_events_jsonl(),
			self.paths.review_events_jsonl(),
			self.paths.custom_cues_jsonl(),
			self.paths.draft_cues_jsonl(),
		] {
			if !path.exists() {
				let file = OpenOptions::new()
					.create(true)
					.write(true)
					.truncate(false)
					.open(&path)
					.map_err(|err| LearnError::io(&path, err))?;
				file.sync_all().map_err(|err| LearnError::io(&path, err))?;
			}
		}
		Ok(())
	}

	fn open_sqlite(&self) -> LearnResult<Connection> {
		let conn = Connection::open(self.paths.sqlite_path())?;
		conn.busy_timeout(std::time::Duration::from_secs(5))?;
		conn.pragma_update(None, "journal_mode", "WAL")?;
		conn.pragma_update(None, "synchronous", "NORMAL")?;
		conn.pragma_update(None, "foreign_keys", "ON")?;
		Ok(conn)
	}

	fn sqlite_schema_healthy(conn: &Connection) -> bool {
		let integrity: Result<String, _> =
			conn.query_row("PRAGMA integrity_check", [], |row| row.get(0));
		if !matches!(integrity, Ok(ref s) if s == "ok") {
			return false;
		}
		let version: Result<String, _> = conn.query_row(
			"SELECT value FROM meta WHERE key = 'schema_version'",
			[],
			|row| row.get(0),
		);
		matches!(version, Ok(ref v) if v == &SQLITE_SCHEMA_VERSION.to_string())
	}

	/// Completely rebuilds `fsrs.sqlite` from the embedded curriculum pack plus
	/// all JSONL logs (`cues/`, `sessions/`, `reviews/`) in chronological order.
	pub fn rebuild_index(&self) -> LearnResult<()> {
		let _lock = WriterLockGuard::acquire(&self.paths.writer_lock_path())?;
		self.sync_curriculum_pack_locked()?;
		self.ensure_append_logs_exist_locked()?;
		self.rebuild_index_locked()
	}

	fn rebuild_index_locked(&self) -> LearnResult<()> {
		// Remove corrupt file/WAL sidecars if opening fails, then recreate cleanly.
		let sqlite_path = self.paths.sqlite_path();
		if sqlite_path.exists() && self.open_sqlite().is_err() {
			let _ = std::fs::remove_file(&sqlite_path);
			let _ = std::fs::remove_file(sqlite_path.with_extension("sqlite-wal"));
			let _ = std::fs::remove_file(sqlite_path.with_extension("sqlite-shm"));
		}

		let mut conn = self.open_sqlite()?;
		create_schema(&conn)?;

		let session_events: Vec<SessionEvent> = read_jsonl(&self.paths.session_events_jsonl())?;
		let mut review_events: Vec<ReviewEvent> = read_jsonl(&self.paths.review_events_jsonl())?;
		let custom_cues: Vec<CueRecord> = read_jsonl(&self.paths.custom_cues_jsonl())?;
		let draft_events: Vec<CueDraftRecord> = read_jsonl(&self.paths.draft_cues_jsonl())?;

		// Deduplicate and sort review events chronologically by `(reviewed_at_ms, event_id)`.
		review_events.sort_by(|a, b| {
			a.reviewed_at_ms
				.cmp(&b.reviewed_at_ms)
				.then_with(|| a.event_id.cmp(&b.event_id))
		});
		let mut seen_reviews = BTreeSet::new();
		review_events.retain(|e| seen_reviews.insert(e.event_id.clone()));

		let mut sorted_sessions = session_events;
		sorted_sessions.sort_by(|a, b| {
			a.timestamp_ms
				.cmp(&b.timestamp_ms)
				.then_with(|| a.event_id.cmp(&b.event_id))
		});
		let mut seen_sessions = BTreeSet::new();
		sorted_sessions.retain(|e| seen_sessions.insert(e.event_id.clone()));

		let tx = conn.transaction()?;
		clear_tables(&tx)?;

		let now = now_ms();
		tx.execute(
			"INSERT INTO meta (key, value) VALUES ('pack_version', ?1), ('schema_version', ?2), ('rebuilt_at_ms', ?3)",
			params![PACK_VERSION, SQLITE_SCHEMA_VERSION.to_string(), now.to_string()],
		)?;

		// Seed all 27 nodes: 6 starter nodes start Due at t=0 (immediately due),
		// remaining 21 start Available until visited or explicitly activated.
		for node in nodes() {
			let sched = CardSchedule::new(&node.id, node.starter_due, 0);
			upsert_schedule(&tx, &sched)?;
			tx.execute(
				"INSERT OR IGNORE INTO node_evidence (node_id) VALUES (?1)",
				params![node.id],
			)?;
		}

		// Fold approved custom cues.
		for cue in &custom_cues {
			upsert_custom_cue(&tx, cue)?;
		}

		// Fold cue drafts (latest status per draft_id wins; deduplicated by prompt_hash).
		for draft in &draft_events {
			upsert_cue_draft(&tx, draft)?;
		}

		// Fold session evidence events chronologically.
		for ev in &sorted_sessions {
			apply_session_event_tx(&tx, ev)?;
		}

		// Fold review events chronologically through exact FSRS-6.
		for ev in &review_events {
			apply_review_event_tx(&tx, &self.params, ev)?;
		}

		tx.commit()?;
		Ok(())
	}

	fn catch_up_unapplied_locked(&self, conn: &mut Connection) -> LearnResult<()> {
		// Ensure any new nodes from a curriculum pack upgrade exist without overwriting existing rows.
		let tx = conn.transaction()?;
		for node in nodes() {
			let exists: Option<i64> = tx
				.query_row(
					"SELECT 1 FROM node_schedule WHERE node_id = ?1",
					params![node.id],
					|row| row.get(0),
				)
				.optional()?;
			if exists.is_none() {
				let sched = CardSchedule::new(&node.id, node.starter_due, 0);
				upsert_schedule(&tx, &sched)?;
			}
			tx.execute(
				"INSERT OR IGNORE INTO node_evidence (node_id) VALUES (?1)",
				params![node.id],
			)?;
		}
		tx.execute(
			"INSERT OR REPLACE INTO meta (key, value) VALUES ('pack_version', ?1)",
			params![PACK_VERSION],
		)?;

		for cue in read_jsonl::<CueRecord>(&self.paths.custom_cues_jsonl())? {
			upsert_custom_cue(&tx, &cue)?;
		}
		for draft in read_jsonl::<CueDraftRecord>(&self.paths.draft_cues_jsonl())? {
			upsert_cue_draft(&tx, &draft)?;
		}

		let session_events: Vec<SessionEvent> = read_jsonl(&self.paths.session_events_jsonl())?;
		for ev in &session_events {
			if !checkpoint_has(&tx, "session", &ev.event_id)? {
				apply_session_event_tx(&tx, ev)?;
			}
		}

		let review_events: Vec<ReviewEvent> = read_jsonl(&self.paths.review_events_jsonl())?;
		let mut need_chronological_rebuild = false;
		for ev in &review_events {
			if checkpoint_has(&tx, "review", &ev.event_id)? {
				continue;
			}
			if let Some(sched) = load_schedule_tx(&tx, &ev.node_id)?
				&& let Some(prev_ms) = sched.last_review_ms
				&& ev.reviewed_at_ms < prev_ms
			{
				need_chronological_rebuild = true;
				break;
			}
			apply_review_event_tx(&tx, &self.params, ev)?;
		}

		tx.commit()?;

		if need_chronological_rebuild {
			self.rebuild_index_locked()?;
		}
		Ok(())
	}

	/// Appends a learner session evidence event (`fsync`) and folds it into `fsrs.sqlite`.
	pub fn record_session_event(
		&self,
		node_id: &str,
		kind: SessionEventKind,
		device_id: &str,
		timestamp_ms: i64,
	) -> LearnResult<SessionEvent> {
		if find_node(node_id).is_none() {
			return Err(LearnError::UnknownNode(node_id.to_owned()));
		}
		let kind_json = serde_json::to_string(&kind)?;
		let event_id = deterministic_session_event_id(device_id, node_id, timestamp_ms, &kind_json);
		let event = SessionEvent {
			event_id,
			node_id: node_id.to_owned(),
			timestamp_ms,
			device_id: device_id.to_owned(),
			kind,
		};

		let _lock = WriterLockGuard::acquire(&self.paths.writer_lock_path())?;
		let existing: Vec<SessionEvent> = read_jsonl(&self.paths.session_events_jsonl())?;
		if !existing.iter().any(|e| e.event_id == event.event_id) {
			append_jsonl_fsync(&self.paths.session_events_jsonl(), &event)?;
		}

		let mut conn = self.open_sqlite()?;
		let tx = conn.transaction()?;
		if !checkpoint_has(&tx, "session", &event.event_id)? {
			apply_session_event_tx(&tx, &event)?;
		}
		tx.commit()?;
		Ok(event)
	}

	/// Records a lesson visit, activating the node into `Due` automatically.
	pub fn visit_lesson(
		&self,
		node_id: &str,
		mode: LearnMode,
		viewed_worked_example: bool,
		device_id: &str,
		timestamp_ms: i64,
	) -> LearnResult<SessionEvent> {
		self.record_session_event(
			node_id,
			SessionEventKind::VisitLesson { mode, viewed_worked_example },
			device_id,
			timestamp_ms,
		)
	}

	/// Records a learner Side Question (`SessionEventKind::SideQuestionAsked`)
	/// for `node_id`.
	///
	/// Pass `variant_id: None` for conversational / `Разбор` questions asked
	/// without a seeded practice variant (e.g. notation questions during
	/// `l0-log-odds`), or `Some(variant_id)` when attached to a specific variant.
	pub fn record_side_question(
		&self,
		node_id: &str,
		variant_id: Option<String>,
		question: &str,
		device_id: &str,
		timestamp_ms: i64,
	) -> LearnResult<SessionEvent> {
		let trimmed = question.trim();
		if trimmed.is_empty() {
			return Err(LearnError::InvalidInput("side question must be non-empty".to_owned()));
		}
		let normalized_variant = variant_id
			.map(|v| v.trim().to_owned())
			.filter(|v| !v.is_empty());
		self.record_session_event(
			node_id,
			SessionEventKind::SideQuestionAsked {
				variant_id: normalized_variant,
				question:   trimmed.to_owned(),
			},
			device_id,
			timestamp_ms,
		)
	}

	/// Explicitly activates a catalog (`Available`) node into the `Due` review queue.
	pub fn activate_node(
		&self,
		node_id: &str,
		reason: &str,
		device_id: &str,
		timestamp_ms: i64,
	) -> LearnResult<CardSchedule> {
		self.record_session_event(
			node_id,
			SessionEventKind::NodeActivated { reason: reason.to_owned() },
			device_id,
			timestamp_ms,
		)?;
		self.schedule(node_id)
	}

	/// Explicitly activates every node in `level` (`0..=8`) into the `Due` queue.
	pub fn activate_level(
		&self,
		level: u8,
		device_id: &str,
		timestamp_ms: i64,
	) -> LearnResult<Vec<String>> {
		let level_nodes = nodes_in_level(level);
		if level_nodes.is_empty() {
			return Err(LearnError::InvalidInput(format!("unknown level: {level}")));
		}
		let mut activated = Vec::with_capacity(level_nodes.len());
		for (idx, node) in level_nodes.into_iter().enumerate() {
			self.activate_node(
				&node.id,
				"level_unlock",
				device_id,
				timestamp_ms.saturating_add(idx as i64),
			)?;
			activated.push(node.id.clone());
		}
		Ok(activated)
	}

	/// Grades a learner attempt against `committed`, appends the corresponding
	/// evidence event (`PredictAttempt` / `CheckAttempt` / `PracticeAttempt` /
	/// `IDontKnow`), and persists any gap-triggered deduplicated cue drafts.
	pub fn grade_variant_and_record(
		&self,
		committed: &CommittedSolution,
		selected_choice_id: &str,
		hint_rung_used: Option<u8>,
		learn_mode: LearnMode,
		device_id: &str,
		timestamp_ms: i64,
	) -> LearnResult<(GradeOutcome, Vec<CueDraftRecord>)> {
		let outcome = grade_variant(committed, selected_choice_id, hint_rung_used);

		let kind = if outcome.is_idk {
			SessionEventKind::IDontKnow { variant_id: Some(committed.variant_id.clone()) }
		} else {
			match learn_mode {
				LearnMode::Predict => SessionEventKind::PredictAttempt {
					variant_id: committed.variant_id.clone(),
					seed: committed.seed,
					choice_id: outcome.selected_choice_id.clone(),
					is_correct: outcome.is_correct,
					hint_rung_used,
				},
				LearnMode::Razbor => SessionEventKind::CheckAttempt {
					variant_id: committed.variant_id.clone(),
					seed: committed.seed,
					choice_id: outcome.selected_choice_id.clone(),
					is_correct: outcome.is_correct,
					hint_rung_used,
				},
				LearnMode::Practice | LearnMode::Review => SessionEventKind::PracticeAttempt {
					variant_id: committed.variant_id.clone(),
					mode: committed.mode,
					seed: committed.seed,
					choice_id: outcome.selected_choice_id.clone(),
					is_correct: outcome.is_correct,
					hint_rung_used,
				},
			}
		};

		self.record_session_event(&committed.node_id, kind, device_id, timestamp_ms)?;

		let mut drafts = Vec::new();
		for (idx, draft_input) in outcome.proposed_drafts.iter().enumerate() {
			if let Ok(rec) =
				self.propose_cue_draft(draft_input, timestamp_ms.saturating_add(idx as i64))
			{
				drafts.push(rec);
			}
		}

		Ok((outcome, drafts))
	}

	/// Appends one review event (`Graded` or `FlagUnclear`) with `fsync` and folds
	/// it through canonical `FSRS-6`.
	pub fn record_review(&self, event: ReviewEvent) -> LearnResult<ReviewScheduleOutput> {
		self.validate_review_event(&event)?;
		let summary = self.merge_review_events(std::slice::from_ref(&event))?;
		let schedule = self.schedule(&event.node_id)?;
		let retrievability = schedule.current_retrievability(&self.params, event.reviewed_at_ms);
		Ok(ReviewScheduleOutput {
			schedule,
			elapsed_days: 0.0,
			retrievability,
			scheduled_days: 0.0,
			mutated: summary.applied > 0 && !event.unclear_flag,
		})
	}

	/// Strictly idempotent merge of review events (e.g. offline mobile / Even G2 sync).
	///
	/// - Duplicate `event_id`s are ignored.
	/// - Out-of-order timestamps trigger a clean chronological rebuild of `fsrs.sqlite`
	///   so schedule state is identical regardless of event arrival order.
	pub fn merge_review_events(&self, incoming: &[ReviewEvent]) -> LearnResult<MergeSummary> {
		for ev in incoming {
			self.validate_review_event(ev)?;
		}

		let _lock = WriterLockGuard::acquire(&self.paths.writer_lock_path())?;
		let existing: Vec<ReviewEvent> = read_jsonl(&self.paths.review_events_jsonl())?;
		let mut seen: BTreeSet<String> = existing.iter().map(|e| e.event_id.clone()).collect();

		let mut unique_new: Vec<ReviewEvent> = Vec::new();
		let mut duplicates_ignored = 0usize;
		for ev in incoming {
			if seen.insert(ev.event_id.clone()) {
				unique_new.push(ev.clone());
			} else {
				duplicates_ignored += 1;
			}
		}

		if unique_new.is_empty() {
			return Ok(MergeSummary {
				received: incoming.len(),
				applied: 0,
				duplicates_ignored,
				triggered_rebuild: false,
			});
		}

		// Sort new batch chronologically before persisting.
		unique_new.sort_by(|a, b| {
			a.reviewed_at_ms
				.cmp(&b.reviewed_at_ms)
				.then_with(|| a.event_id.cmp(&b.event_id))
		});

		append_jsonl_batch_fsync(&self.paths.review_events_jsonl(), &unique_new)?;

		// Detect whether any new event precedes an already-folded review timestamp.
		let mut conn = self.open_sqlite()?;
		let mut out_of_order = false;
		for ev in &unique_new {
			if let Some(sched) = load_schedule_conn(&conn, &ev.node_id)?
				&& let Some(last_ms) = sched.last_review_ms
				&& ev.reviewed_at_ms < last_ms
			{
				out_of_order = true;
				break;
			}
		}

		if out_of_order {
			drop(conn);
			self.rebuild_index_locked()?;
		} else {
			let tx = conn.transaction()?;
			for ev in &unique_new {
				if !checkpoint_has(&tx, "review", &ev.event_id)? {
					apply_review_event_tx(&tx, &self.params, ev)?;
				}
			}
			tx.commit()?;
		}

		Ok(MergeSummary {
			received: incoming.len(),
			applied: unique_new.len(),
			duplicates_ignored,
			triggered_rebuild: out_of_order,
		})
	}

	/// Proposes a new gap-triggered cue draft, deduplicated by normalized SHA-256
	/// prompt hash. Returns the existing draft if an identical prompt already exists.
	pub fn propose_cue_draft(
		&self,
		input: &CueDraftInput,
		created_at_ms: i64,
	) -> LearnResult<CueDraftRecord> {
		if find_node(&input.node_id).is_none() {
			return Err(LearnError::UnknownNode(input.node_id.clone()));
		}
		validate_g2_cue(&input.prompt, &input.answer_lines).map_err(LearnError::Validation)?;
		let prompt_hash = normalize_prompt_hash(&input.node_id, &input.prompt);

		let _lock = WriterLockGuard::acquire(&self.paths.writer_lock_path())?;
		let mut conn = self.open_sqlite()?;
		if let Some(existing) = load_draft_by_hash_conn(&conn, &prompt_hash)? {
			return Ok(existing);
		}

		let record = CueDraftRecord {
			draft_id:       format!("draft-{}", &prompt_hash[..12]),
			node_id:        input.node_id.clone(),
			prompt_hash,
			prompt:         input.prompt.clone(),
			answer_lines:   input.answer_lines.clone(),
			trigger:        input.trigger.clone(),
			status:         CueDraftStatus::Pending,
			created_at_ms,
			resolved_at_ms: None,
		};

		append_jsonl_fsync(&self.paths.draft_cues_jsonl(), &record)?;
		let tx = conn.transaction()?;
		upsert_cue_draft(&tx, &record)?;
		tx.commit()?;
		Ok(record)
	}

	/// Approves a pending cue draft in 1 click, promoting it into `cues/custom.jsonl`.
	pub fn approve_cue_draft(&self, draft_id: &str, approved_at_ms: i64) -> LearnResult<CueRecord> {
		let _lock = WriterLockGuard::acquire(&self.paths.writer_lock_path())?;
		let mut conn = self.open_sqlite()?;
		let mut draft = load_draft_by_id_conn(&conn, draft_id)?
			.ok_or_else(|| LearnError::UnknownDraft(draft_id.to_owned()))?;

		draft.status = CueDraftStatus::Approved;
		draft.resolved_at_ms = Some(approved_at_ms);

		let cue = CueRecord {
			cue_id:        format!("cue-custom-{}", &draft.prompt_hash[..12]),
			node_id:       draft.node_id.clone(),
			prompt:        draft.prompt.clone(),
			answer_lines:  draft.answer_lines.clone(),
			source:        "approved_draft".to_owned(),
			created_at_ms: approved_at_ms,
		};

		append_jsonl_fsync(&self.paths.draft_cues_jsonl(), &draft)?;
		append_jsonl_fsync(&self.paths.custom_cues_jsonl(), &cue)?;

		let tx = conn.transaction()?;
		upsert_cue_draft(&tx, &draft)?;
		upsert_custom_cue(&tx, &cue)?;
		tx.commit()?;
		Ok(cue)
	}

	/// Dismisses a pending cue draft.
	pub fn dismiss_cue_draft(
		&self,
		draft_id: &str,
		dismissed_at_ms: i64,
	) -> LearnResult<CueDraftRecord> {
		let _lock = WriterLockGuard::acquire(&self.paths.writer_lock_path())?;
		let mut conn = self.open_sqlite()?;
		let mut draft = load_draft_by_id_conn(&conn, draft_id)?
			.ok_or_else(|| LearnError::UnknownDraft(draft_id.to_owned()))?;
		draft.status = CueDraftStatus::Dismissed;
		draft.resolved_at_ms = Some(dismissed_at_ms);

		append_jsonl_fsync(&self.paths.draft_cues_jsonl(), &draft)?;
		let tx = conn.transaction()?;
		upsert_cue_draft(&tx, &draft)?;
		tx.commit()?;
		Ok(draft)
	}

	/// Lists cue drafts, optionally filtered by [`CueDraftStatus`].
	pub fn list_cue_drafts(
		&self,
		status_filter: Option<CueDraftStatus>,
	) -> LearnResult<Vec<CueDraftRecord>> {
		let conn = self.open_sqlite()?;
		let mut stmt = conn.prepare(
			"SELECT draft_id, node_id, prompt_hash, prompt, answer_lines_json, trigger_reason, status, created_at_ms, resolved_at_ms
			 FROM cue_drafts ORDER BY created_at_ms DESC, draft_id ASC",
		)?;
		let rows = stmt.query_map([], |row| {
			let answer_json: String = row.get(4)?;
			let status_str: String = row.get(6)?;
			Ok((
				row.get::<_, String>(0)?,
				row.get::<_, String>(1)?,
				row.get::<_, String>(2)?,
				row.get::<_, String>(3)?,
				answer_json,
				row.get::<_, String>(5)?,
				status_str,
				row.get::<_, i64>(7)?,
				row.get::<_, Option<i64>>(8)?,
			))
		})?;
		let mut out = Vec::new();
		for row in rows {
			let (
				draft_id,
				node_id,
				prompt_hash,
				prompt,
				answer_json,
				trigger,
				status_str,
				created_at_ms,
				resolved_at_ms,
			) = row?;
			let status = CueDraftStatus::parse_str(&status_str).unwrap_or(CueDraftStatus::Pending);
			if status_filter.is_some_and(|want| want != status) {
				continue;
			}
			let answer_lines: Vec<String> = serde_json::from_str(&answer_json)?;
			out.push(CueDraftRecord {
				draft_id,
				node_id,
				prompt_hash,
				prompt,
				answer_lines,
				trigger,
				status,
				created_at_ms,
				resolved_at_ms,
			});
		}
		Ok(out)
	}

	/// Returns all active cues (bundled + approved custom) for `node_id`.
	pub fn cues_for_node(&self, node_id: &str) -> LearnResult<Vec<CueTemplate>> {
		let node =
			find_node(node_id).ok_or_else(|| LearnError::UnknownNode(node_id.to_owned()))?;
		let mut all = node.cues.clone();
		let conn = self.open_sqlite()?;
		let mut stmt = conn.prepare(
			"SELECT cue_id, prompt, answer_lines_json FROM custom_cues WHERE node_id = ?1 ORDER BY created_at_ms ASC, cue_id ASC",
		)?;
		let rows = stmt.query_map(params![node_id], |row| {
			Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
		})?;
		for row in rows {
			let (id, prompt, answer_json) = row?;
			let answer_lines: Vec<String> = serde_json::from_str(&answer_json)?;
			all.push(CueTemplate { id, prompt, answer_lines });
		}
		Ok(all)
	}

	/// Returns the current [`CardSchedule`] for `node_id`.
	pub fn schedule(&self, node_id: &str) -> LearnResult<CardSchedule> {
		let conn = self.open_sqlite()?;
		load_schedule_conn(&conn, node_id)?
			.ok_or_else(|| LearnError::UnknownNode(node_id.to_owned()))
	}

	/// Returns all 27 [`CardSchedule`] rows ordered by curriculum order.
	pub fn all_schedules(&self) -> LearnResult<BTreeMap<String, CardSchedule>> {
		let conn = self.open_sqlite()?;
		let mut stmt = conn.prepare(
			"SELECT node_id, activation, state, stability, difficulty, reps, lapses, last_review_ms, due_at_ms, pinned_cue_id, revision
			 FROM node_schedule",
		)?;
		let rows = stmt.query_map([], map_schedule_row)?;
		let mut map = BTreeMap::new();
		for row in rows {
			let sched = row?;
			map.insert(sched.node_id.clone(), sched);
		}
		Ok(map)
	}

	/// Returns aggregated [`NodeEvidence`] for `node_id`.
	pub fn evidence(&self, node_id: &str) -> LearnResult<NodeEvidence> {
		if find_node(node_id).is_none() {
			return Err(LearnError::UnknownNode(node_id.to_owned()));
		}
		let conn = self.open_sqlite()?;
		load_evidence_conn(&conn, node_id)
	}

	/// Returns aggregated [`NodeEvidence`] for all 27 nodes.
	pub fn all_evidence(&self) -> LearnResult<BTreeMap<String, NodeEvidence>> {
		let conn = self.open_sqlite()?;
		let mut stmt = conn.prepare(
			"SELECT node_id, visits, viewed_worked_example, predict_attempts, check_attempts,
			        practice_attempts, correct_attempts, idk_count, max_hint_rung, lab_runs,
			        side_questions, last_activity_ms
			 FROM node_evidence",
		)?;
		let rows = stmt.query_map([], map_evidence_row)?;
		let mut map = BTreeMap::new();
		for row in rows {
			let ev = row?;
			map.insert(ev.node_id.clone(), ev);
		}
		Ok(map)
	}

	/// Returns per-cue statistics for `node_id`.
	pub fn cue_stats_for_node(&self, node_id: &str) -> LearnResult<BTreeMap<String, CueStat>> {
		let conn = self.open_sqlite()?;
		let mut stmt = conn.prepare(
			"SELECT cue_id, node_id, last_rating, review_count, unclear_count, last_review_ms
			 FROM cue_stats WHERE node_id = ?1",
		)?;
		let rows = stmt.query_map(params![node_id], |row| {
			let last_rating: Option<u8> = row.get(2)?;
			Ok(CueStat {
				cue_id:         row.get(0)?,
				node_id:        row.get(1)?,
				last_rating:    last_rating.and_then(Rating::from_u8),
				review_count:   row.get(3)?,
				unclear_count:  row.get(4)?,
				last_review_ms: row.get(5)?,
			})
		})?;
		let mut map = BTreeMap::new();
		for row in rows {
			let stat = row?;
			map.insert(stat.cue_id.clone(), stat);
		}
		Ok(map)
	}

	/// Returns all currently due cards at `now_ms`, prioritized by `Relearning`/`Learning`
	/// first, then oldest `due_at_ms`, with weighted/pinned cue selection applied.
	pub fn due_cards(&self, now_ms: i64) -> LearnResult<Vec<DueCard>> {
		let schedules = self.all_schedules()?;
		let mut due_nodes: Vec<CardSchedule> = schedules
			.into_values()
			.filter(|s| s.is_due_at(now_ms))
			.collect();

		due_nodes.sort_by(|a, b| {
			let prio = |st: CardState| match st {
				CardState::Relearning => 0_u8,
				CardState::Learning => 1,
				CardState::Review => 2,
				CardState::New => 3,
			};
			prio(a.state)
				.cmp(&prio(b.state))
				.then_with(|| a.due_at_ms.cmp(&b.due_at_ms))
				.then_with(|| a.node_id.cmp(&b.node_id))
		});

		let day_bucket = (now_ms / MS_PER_DAY).unsigned_abs();
		let mut cards = Vec::with_capacity(due_nodes.len());
		for sched in due_nodes {
			let Some(node) = find_node(&sched.node_id) else {
				continue;
			};
			let cues = self.cues_for_node(&sched.node_id)?;
			let stats = self.cue_stats_for_node(&sched.node_id)?;
			let inputs: Vec<CueWeightInput<'_>> = cues
				.iter()
				.map(|c| {
					let st = stats.get(&c.id);
					CueWeightInput {
						cue_id:        &c.id,
						last_rating:   st.and_then(|s| s.last_rating),
						unclear_count: st.map_or(0, |s| s.unclear_count),
					}
				})
				.collect();
			let seed = u64::from(sched.reps)
				.wrapping_mul(0x9e37_79b9)
				.wrapping_add(day_bucket)
				.wrapping_add(sched.revision);
			let chosen_id = select_cue(&sched, &inputs, seed)
				.unwrap_or_else(|| cues[0].id.as_str());
			let chosen = cues
				.iter()
				.find(|c| c.id == chosen_id)
				.unwrap_or(&cues[0]);
			let retrievability = sched.current_retrievability(&self.params, now_ms);
			cards.push(DueCard {
				node_id: node.id.clone(),
				level: node.level,
				node_title: node.title.clone(),
				cue_id: chosen.id.clone(),
				prompt: chosen.prompt.clone(),
				answer_lines: chosen.answer_lines.clone(),
				schedule: sched,
				retrievability,
			});
		}

		Ok(cards)
	}

	/// Returns the top due card at `now_ms`, if any.
	pub fn next_due_card(&self, now_ms: i64) -> LearnResult<Option<DueCard>> {
		Ok(self.due_cards(now_ms)?.into_iter().next())
	}

	/// Returns the number of graded reviews completed in `[now_ms - 24h, now_ms]`.
	pub fn reviewed_today_count(&self, now_ms: i64) -> LearnResult<usize> {
		let cutoff = now_ms.saturating_sub(MS_PER_DAY);
		let events: Vec<ReviewEvent> = read_jsonl(&self.paths.review_events_jsonl())?;
		Ok(events
			.iter()
			.filter(|e| !e.unclear_flag && e.reviewed_at_ms >= cutoff && e.reviewed_at_ms <= now_ms)
			.count())
	}

	/// Reads the last session focus tuple `(node_id, mode)` saved in `fsrs.sqlite`.
	pub fn last_session_focus(&self) -> LearnResult<Option<(String, LearnMode)>> {
		let conn = self.open_sqlite()?;
		let node_id: Option<String> = conn
			.query_row(
				"SELECT value FROM session_state WHERE key = 'last_node_id'",
				[],
				|row| row.get(0),
			)
			.optional()?;
		let Some(node_id) = node_id else {
			return Ok(None);
		};
		let mode_raw: Option<String> = conn
			.query_row(
				"SELECT value FROM session_state WHERE key = 'last_mode'",
				[],
				|row| row.get(0),
			)
			.optional()?;
		let mode = mode_raw
			.as_deref()
			.and_then(|s| serde_json::from_str::<LearnMode>(s).ok())
			.unwrap_or(LearnMode::Razbor);
		Ok(Some((node_id, mode)))
	}

	/// Returns a high-level store status summary at `now_ms`.
	pub fn status(&self, now_ms: i64) -> LearnResult<StoreStatus> {
		let schedules = self.all_schedules()?;
		let active_nodes = schedules
			.values()
			.filter(|s| s.activation == ActivationStatus::Due)
			.count();
		let due_now = schedules.values().filter(|s| s.is_due_at(now_ms)).count();
		let session_events: Vec<SessionEvent> = read_jsonl(&self.paths.session_events_jsonl())?;
		let review_events: Vec<ReviewEvent> = read_jsonl(&self.paths.review_events_jsonl())?;
		let reviewed_today = review_events
			.iter()
			.filter(|e| {
				!e.unclear_flag
					&& e.reviewed_at_ms >= now_ms.saturating_sub(MS_PER_DAY)
					&& e.reviewed_at_ms <= now_ms
			})
			.count();
		let pending_drafts = self.list_cue_drafts(Some(CueDraftStatus::Pending))?.len();

		Ok(StoreStatus {
			data_root: self.paths.data_root.clone(),
			export_root: self.paths.export_root.clone(),
			pack_version: PACK_VERSION.to_owned(),
			domain_twin: DOMAIN_TWIN_TITLE.to_owned(),
			total_nodes: nodes().len(),
			active_nodes,
			due_now,
			daily_goal: DEFAULT_DAILY_GOAL,
			reviewed_today,
			session_event_count: session_events.len(),
			review_event_count: review_events.len(),
			pending_drafts,
		})
	}

	/// Creates a consistent backup snapshot at `dest_dir` using `SQLite` `VACUUM INTO`
	/// (never copying live WAL files blindly) plus all JSONL logs and a SHA-256 manifest.
	pub fn backup_snapshot(&self, dest_dir: &Path) -> LearnResult<BackupManifest> {
		let _lock = WriterLockGuard::acquire(&self.paths.writer_lock_path())?;
		std::fs::create_dir_all(dest_dir).map_err(|err| LearnError::io(dest_dir, err))?;

		let sqlite_dest = dest_dir.join("fsrs.sqlite");
		if sqlite_dest.exists() {
			std::fs::remove_file(&sqlite_dest).map_err(|err| LearnError::io(&sqlite_dest, err))?;
		}
		let conn = self.open_sqlite()?;
		let dest_str = sqlite_dest
			.to_str()
			.ok_or_else(|| LearnError::InvalidInput("non-UTF-8 backup destination path".to_owned()))?;
		conn.execute("VACUUM INTO ?1", params![dest_str])?;

		let copies = [
			("graph/nodes.jsonl", self.paths.nodes_jsonl()),
			("graph/chains.jsonl", self.paths.chains_jsonl()),
			("sessions/events.jsonl", self.paths.session_events_jsonl()),
			("reviews/events.jsonl", self.paths.review_events_jsonl()),
			("cues/custom.jsonl", self.paths.custom_cues_jsonl()),
			("cues/drafts.jsonl", self.paths.draft_cues_jsonl()),
		];

		let mut files_sha256 = BTreeMap::new();
		let sqlite_bytes =
			std::fs::read(&sqlite_dest).map_err(|err| LearnError::io(&sqlite_dest, err))?;
		files_sha256.insert("fsrs.sqlite".to_owned(), sha256_hex(&sqlite_bytes));

		for (rel, src) in copies {
			let dst = dest_dir.join(rel);
			if let Some(parent) = dst.parent() {
				std::fs::create_dir_all(parent).map_err(|err| LearnError::io(parent, err))?;
			}
			std::fs::copy(&src, &dst).map_err(|err| LearnError::io(&dst, err))?;
			let bytes = std::fs::read(&dst).map_err(|err| LearnError::io(&dst, err))?;
			files_sha256.insert(rel.to_owned(), sha256_hex(&bytes));
		}

		let manifest = BackupManifest {
			format:        "tern-learn-backup".to_owned(),
			version:       1,
			created_at_ms: now_ms(),
			pack_version:  PACK_VERSION.to_owned(),
			snapshot_dir:  dest_dir.to_path_buf(),
			files_sha256,
		};

		let manifest_path = dest_dir.join("manifest.json");
		let manifest_bytes = serde_json::to_vec_pretty(&manifest)?;
		write_file_atomic(&manifest_path, &manifest_bytes)?;
		Ok(manifest)
	}

	/// Runs comprehensive integrity checks over JSONL logs, `SQLite` checkpoint
	/// parity, curriculum completeness, and Even G2 cue compliance.
	pub fn doctor(&self) -> LearnResult<DoctorReport> {
		let mut issues = Vec::new();
		let conn = self.open_sqlite()?;
		let sqlite_integrity: String = conn
			.query_row("PRAGMA integrity_check", [], |row| row.get(0))
			.unwrap_or_else(|e| format!("error: {e}"));
		if sqlite_integrity != "ok" {
			issues.push(format!("SQLite integrity check failed: {sqlite_integrity}"));
		}

		let session_events: Vec<SessionEvent> = read_jsonl(&self.paths.session_events_jsonl())?;
		let review_events: Vec<ReviewEvent> = read_jsonl(&self.paths.review_events_jsonl())?;
		let unique_session_ids: BTreeSet<&str> =
			session_events.iter().map(|e| e.event_id.as_str()).collect();
		let unique_review_ids: BTreeSet<&str> =
			review_events.iter().map(|e| e.event_id.as_str()).collect();

		let sqlite_checkpoint_events: usize = conn
			.query_row("SELECT COUNT(*) FROM checkpoint", [], |row| row.get::<_, i64>(0))?
			.max(0) as usize;
		let expected_checkpoints = unique_session_ids.len() + unique_review_ids.len();
		if sqlite_checkpoint_events != expected_checkpoints {
			issues.push(format!(
				"checkpoint parity mismatch: sqlite={sqlite_checkpoint_events}, jsonl={expected_checkpoints}"
			));
		}

		let mut all_cues_g2_valid = true;
		for node in nodes() {
			for cue in self.cues_for_node(&node.id)? {
				if let Err(err) = validate_g2_cue(&cue.prompt, &cue.answer_lines) {
					all_cues_g2_valid = false;
					issues.push(format!("cue {} failed G2 validation: {err}", cue.id));
				}
			}
		}

		Ok(DoctorReport {
			healthy: issues.is_empty(),
			sqlite_integrity,
			curriculum_nodes: nodes().len(),
			jsonl_session_events: session_events.len(),
			jsonl_review_events: review_events.len(),
			sqlite_checkpoint_events,
			all_cues_g2_valid,
			issues,
		})
	}

	fn validate_review_event(&self, event: &ReviewEvent) -> LearnResult<()> {
		if event.event_id.trim().is_empty() {
			return Err(LearnError::Validation("review event_id must be non-empty".to_owned()));
		}
		if find_node(&event.node_id).is_none() {
			return Err(LearnError::UnknownNode(event.node_id.clone()));
		}
		let _ = event.outcome()?;
		let cues = self.cues_for_node(&event.node_id)?;
		if !cues.iter().any(|c| c.id == event.cue_id) {
			return Err(LearnError::UnknownCue(event.cue_id.clone()));
		}
		Ok(())
	}
}

fn create_schema(conn: &Connection) -> LearnResult<()> {
	conn.execute_batch(
		"
		CREATE TABLE IF NOT EXISTS meta (
			key   TEXT PRIMARY KEY,
			value TEXT NOT NULL
		);
		CREATE TABLE IF NOT EXISTS checkpoint (
			stream        TEXT NOT NULL,
			event_id      TEXT NOT NULL,
			applied_at_ms INTEGER NOT NULL,
			PRIMARY KEY (stream, event_id)
		);
		CREATE TABLE IF NOT EXISTS node_schedule (
			node_id        TEXT PRIMARY KEY,
			activation     TEXT NOT NULL,
			state          TEXT NOT NULL,
			stability      REAL NOT NULL,
			difficulty     REAL NOT NULL,
			reps           INTEGER NOT NULL,
			lapses         INTEGER NOT NULL,
			last_review_ms INTEGER,
			due_at_ms      INTEGER,
			pinned_cue_id  TEXT,
			revision       INTEGER NOT NULL
		);
		CREATE TABLE IF NOT EXISTS cue_stats (
			cue_id         TEXT PRIMARY KEY,
			node_id        TEXT NOT NULL,
			last_rating    INTEGER,
			review_count   INTEGER NOT NULL DEFAULT 0,
			unclear_count  INTEGER NOT NULL DEFAULT 0,
			last_review_ms INTEGER
		);
		CREATE TABLE IF NOT EXISTS node_evidence (
			node_id               TEXT PRIMARY KEY,
			visits                INTEGER NOT NULL DEFAULT 0,
			viewed_worked_example INTEGER NOT NULL DEFAULT 0,
			predict_attempts      INTEGER NOT NULL DEFAULT 0,
			check_attempts        INTEGER NOT NULL DEFAULT 0,
			practice_attempts     INTEGER NOT NULL DEFAULT 0,
			correct_attempts      INTEGER NOT NULL DEFAULT 0,
			idk_count             INTEGER NOT NULL DEFAULT 0,
			max_hint_rung         INTEGER,
			lab_runs              INTEGER NOT NULL DEFAULT 0,
			side_questions        INTEGER NOT NULL DEFAULT 0,
			last_activity_ms      INTEGER
		);
		CREATE TABLE IF NOT EXISTS custom_cues (
			cue_id            TEXT PRIMARY KEY,
			node_id           TEXT NOT NULL,
			prompt            TEXT NOT NULL,
			answer_lines_json TEXT NOT NULL,
			source            TEXT NOT NULL,
			created_at_ms     INTEGER NOT NULL
		);
		CREATE TABLE IF NOT EXISTS cue_drafts (
			draft_id          TEXT PRIMARY KEY,
			node_id           TEXT NOT NULL,
			prompt_hash       TEXT NOT NULL UNIQUE,
			prompt            TEXT NOT NULL,
			answer_lines_json TEXT NOT NULL,
			trigger_reason    TEXT NOT NULL,
			status            TEXT NOT NULL,
			created_at_ms     INTEGER NOT NULL,
			resolved_at_ms    INTEGER
		);
		CREATE TABLE IF NOT EXISTS session_state (
			key   TEXT PRIMARY KEY,
			value TEXT NOT NULL
		);
		",
	)?;
	Ok(())
}

fn clear_tables(tx: &rusqlite::Transaction<'_>) -> LearnResult<()> {
	tx.execute_batch(
		"
		DELETE FROM meta;
		DELETE FROM checkpoint;
		DELETE FROM node_schedule;
		DELETE FROM cue_stats;
		DELETE FROM node_evidence;
		DELETE FROM custom_cues;
		DELETE FROM cue_drafts;
		DELETE FROM session_state;
		",
	)?;
	Ok(())
}

fn checkpoint_has(tx: &rusqlite::Transaction<'_>, stream: &str, event_id: &str) -> LearnResult<bool> {
	let found: Option<i64> = tx
		.query_row(
			"SELECT 1 FROM checkpoint WHERE stream = ?1 AND event_id = ?2",
			params![stream, event_id],
			|row| row.get(0),
		)
		.optional()?;
	Ok(found.is_some())
}

fn checkpoint_mark(
	tx: &rusqlite::Transaction<'_>,
	stream: &str,
	event_id: &str,
	applied_at_ms: i64,
) -> LearnResult<()> {
	tx.execute(
		"INSERT OR IGNORE INTO checkpoint (stream, event_id, applied_at_ms) VALUES (?1, ?2, ?3)",
		params![stream, event_id, applied_at_ms],
	)?;
	Ok(())
}

fn upsert_schedule(tx: &rusqlite::Transaction<'_>, sched: &CardSchedule) -> LearnResult<()> {
	tx.execute(
		"INSERT OR REPLACE INTO node_schedule
		 (node_id, activation, state, stability, difficulty, reps, lapses, last_review_ms, due_at_ms, pinned_cue_id, revision)
		 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
		params![
			sched.node_id,
			sched.activation.as_str(),
			sched.state.as_str(),
			sched.stability,
			sched.difficulty,
			sched.reps,
			sched.lapses,
			sched.last_review_ms,
			sched.due_at_ms,
			sched.pinned_cue_id,
			sched.revision as i64,
		],
	)?;
	Ok(())
}

fn upsert_custom_cue(tx: &rusqlite::Transaction<'_>, cue: &CueRecord) -> LearnResult<()> {
	let answer_json = serde_json::to_string(&cue.answer_lines)?;
	tx.execute(
		"INSERT OR REPLACE INTO custom_cues
		 (cue_id, node_id, prompt, answer_lines_json, source, created_at_ms)
		 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
		params![
			cue.cue_id,
			cue.node_id,
			cue.prompt,
			answer_json,
			cue.source,
			cue.created_at_ms
		],
	)?;
	Ok(())
}

fn upsert_cue_draft(tx: &rusqlite::Transaction<'_>, draft: &CueDraftRecord) -> LearnResult<()> {
	let answer_json = serde_json::to_string(&draft.answer_lines)?;
	tx.execute(
		"INSERT INTO cue_drafts
		 (draft_id, node_id, prompt_hash, prompt, answer_lines_json, trigger_reason, status, created_at_ms, resolved_at_ms)
		 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
		 ON CONFLICT(prompt_hash) DO UPDATE SET
			status = excluded.status,
			resolved_at_ms = excluded.resolved_at_ms",
		params![
			draft.draft_id,
			draft.node_id,
			draft.prompt_hash,
			draft.prompt,
			answer_json,
			draft.trigger,
			draft.status.as_str(),
			draft.created_at_ms,
			draft.resolved_at_ms,
		],
	)?;
	Ok(())
}

fn apply_session_event_tx(tx: &rusqlite::Transaction<'_>, ev: &SessionEvent) -> LearnResult<()> {
	tx.execute(
		"INSERT OR IGNORE INTO node_evidence (node_id) VALUES (?1)",
		params![ev.node_id],
	)?;

	let mut activate_if_available = false;
	let mut focus_mode: Option<LearnMode> = None;

	match &ev.kind {
		SessionEventKind::VisitLesson { mode, viewed_worked_example } => {
			activate_if_available = true;
			focus_mode = Some(*mode);
			tx.execute(
				"UPDATE node_evidence
				 SET visits = visits + 1,
				     viewed_worked_example = MAX(viewed_worked_example, ?2),
				     last_activity_ms = MAX(COALESCE(last_activity_ms, 0), ?3)
				 WHERE node_id = ?1",
				params![ev.node_id, i64::from(*viewed_worked_example), ev.timestamp_ms],
			)?;
		},
		SessionEventKind::PredictAttempt { is_correct, hint_rung_used, .. } => {
			focus_mode = Some(LearnMode::Predict);
			update_attempt_evidence(
				tx,
				&ev.node_id,
				"predict_attempts",
				*is_correct,
				*hint_rung_used,
				ev.timestamp_ms,
			)?;
		},
		SessionEventKind::CheckAttempt { is_correct, hint_rung_used, .. } => {
			focus_mode = Some(LearnMode::Razbor);
			update_attempt_evidence(
				tx,
				&ev.node_id,
				"check_attempts",
				*is_correct,
				*hint_rung_used,
				ev.timestamp_ms,
			)?;
		},
		SessionEventKind::PracticeAttempt { is_correct, hint_rung_used, .. } => {
			focus_mode = Some(LearnMode::Practice);
			update_attempt_evidence(
				tx,
				&ev.node_id,
				"practice_attempts",
				*is_correct,
				*hint_rung_used,
				ev.timestamp_ms,
			)?;
		},
		SessionEventKind::HintUsed { rung, .. } => {
			tx.execute(
				"UPDATE node_evidence
				 SET max_hint_rung = MAX(COALESCE(max_hint_rung, -1), ?2),
				     last_activity_ms = MAX(COALESCE(last_activity_ms, 0), ?3)
				 WHERE node_id = ?1",
				params![ev.node_id, i64::from(*rung), ev.timestamp_ms],
			)?;
		},
		SessionEventKind::IDontKnow { .. } => {
			tx.execute(
				"UPDATE node_evidence
				 SET idk_count = idk_count + 1,
				     last_activity_ms = MAX(COALESCE(last_activity_ms, 0), ?2)
				 WHERE node_id = ?1",
				params![ev.node_id, ev.timestamp_ms],
			)?;
		},
		SessionEventKind::ThinkingTrace { .. } => {
			tx.execute(
				"UPDATE node_evidence
				 SET last_activity_ms = MAX(COALESCE(last_activity_ms, 0), ?2)
				 WHERE node_id = ?1",
				params![ev.node_id, ev.timestamp_ms],
			)?;
		},
		SessionEventKind::SideQuestionAsked { .. } => {
			tx.execute(
				"UPDATE node_evidence
				 SET side_questions = side_questions + 1,
				     last_activity_ms = MAX(COALESCE(last_activity_ms, 0), ?2)
				 WHERE node_id = ?1",
				params![ev.node_id, ev.timestamp_ms],
			)?;
		},
		SessionEventKind::LabRun { .. } => {
			tx.execute(
				"UPDATE node_evidence
				 SET lab_runs = lab_runs + 1,
				     last_activity_ms = MAX(COALESCE(last_activity_ms, 0), ?2)
				 WHERE node_id = ?1",
				params![ev.node_id, ev.timestamp_ms],
			)?;
		},
		SessionEventKind::NodeActivated { .. } => {
			activate_if_available = true;
		},
	}

	if activate_if_available
		&& let Some(mut sched) = load_schedule_tx(tx, &ev.node_id)?
		&& sched.activation == ActivationStatus::Available
	{
		sched.activation = ActivationStatus::Due;
		if sched.due_at_ms.is_none() {
			sched.due_at_ms = Some(ev.timestamp_ms);
		}
		sched.revision = sched.revision.saturating_add(1);
		upsert_schedule(tx, &sched)?;
	}

	tx.execute(
		"INSERT OR REPLACE INTO session_state (key, value) VALUES ('last_node_id', ?1)",
		params![ev.node_id],
	)?;
	if let Some(mode) = focus_mode {
		let mode_json = serde_json::to_string(&mode)?;
		tx.execute(
			"INSERT OR REPLACE INTO session_state (key, value) VALUES ('last_mode', ?1)",
			params![mode_json],
		)?;
	}

	checkpoint_mark(tx, "session", &ev.event_id, ev.timestamp_ms)?;
	Ok(())
}

fn update_attempt_evidence(
	tx: &rusqlite::Transaction<'_>,
	node_id: &str,
	column: &str,
	is_correct: bool,
	hint_rung_used: Option<u8>,
	timestamp_ms: i64,
) -> LearnResult<()> {
	let sql = format!(
		"UPDATE node_evidence
		 SET {column} = {column} + 1,
		     correct_attempts = correct_attempts + ?2,
		     max_hint_rung = CASE
		         WHEN ?3 IS NULL THEN max_hint_rung
		         ELSE MAX(COALESCE(max_hint_rung, -1), ?3)
		     END,
		     last_activity_ms = MAX(COALESCE(last_activity_ms, 0), ?4)
		 WHERE node_id = ?1"
	);
	tx.execute(
		&sql,
		params![
			node_id,
			i64::from(is_correct),
			hint_rung_used.map(i64::from),
			timestamp_ms
		],
	)?;
	Ok(())
}

fn apply_review_event_tx(
	tx: &rusqlite::Transaction<'_>,
	fsrs_params: &Fsrs6Params,
	ev: &ReviewEvent,
) -> LearnResult<()> {
	let outcome = ev.outcome()?;
	let Some(current) = load_schedule_tx(tx, &ev.node_id)? else {
		return Err(LearnError::UnknownNode(ev.node_id.clone()));
	};

	let output = fsrs_params.review(&current, outcome, &ev.cue_id, ev.reviewed_at_ms);
	if output.mutated {
		upsert_schedule(tx, &output.schedule)?;
	}

	match outcome {
		ReviewOutcome::Graded(rating) => {
			tx.execute(
				"INSERT INTO cue_stats (cue_id, node_id, last_rating, review_count, unclear_count, last_review_ms)
				 VALUES (?1, ?2, ?3, 1, 0, ?4)
				 ON CONFLICT(cue_id) DO UPDATE SET
					last_rating = excluded.last_rating,
					review_count = cue_stats.review_count + 1,
					last_review_ms = MAX(COALESCE(cue_stats.last_review_ms, 0), excluded.last_review_ms)",
				params![ev.cue_id, ev.node_id, i64::from(rating.as_u8()), ev.reviewed_at_ms],
			)?;
		},
		ReviewOutcome::FlagUnclear => {
			tx.execute(
				"INSERT INTO cue_stats (cue_id, node_id, last_rating, review_count, unclear_count, last_review_ms)
				 VALUES (?1, ?2, NULL, 0, 1, ?3)
				 ON CONFLICT(cue_id) DO UPDATE SET
					unclear_count = cue_stats.unclear_count + 1,
					last_review_ms = MAX(COALESCE(cue_stats.last_review_ms, 0), excluded.last_review_ms)",
				params![ev.cue_id, ev.node_id, ev.reviewed_at_ms],
			)?;
		},
	}

	checkpoint_mark(tx, "review", &ev.event_id, ev.reviewed_at_ms)?;
	Ok(())
}

fn load_schedule_tx(
	tx: &rusqlite::Transaction<'_>,
	node_id: &str,
) -> LearnResult<Option<CardSchedule>> {
	tx.query_row(
		"SELECT node_id, activation, state, stability, difficulty, reps, lapses, last_review_ms, due_at_ms, pinned_cue_id, revision
		 FROM node_schedule WHERE node_id = ?1",
		params![node_id],
		map_schedule_row,
	)
	.optional()
	.map_err(LearnError::from)
}

fn load_schedule_conn(conn: &Connection, node_id: &str) -> LearnResult<Option<CardSchedule>> {
	conn.query_row(
		"SELECT node_id, activation, state, stability, difficulty, reps, lapses, last_review_ms, due_at_ms, pinned_cue_id, revision
		 FROM node_schedule WHERE node_id = ?1",
		params![node_id],
		map_schedule_row,
	)
	.optional()
	.map_err(LearnError::from)
}

fn load_evidence_conn(conn: &Connection, node_id: &str) -> LearnResult<NodeEvidence> {
	let ev = conn
		.query_row(
			"SELECT node_id, visits, viewed_worked_example, predict_attempts, check_attempts,
			        practice_attempts, correct_attempts, idk_count, max_hint_rung, lab_runs,
			        side_questions, last_activity_ms
			 FROM node_evidence WHERE node_id = ?1",
			params![node_id],
			map_evidence_row,
		)
		.optional()?;
	Ok(ev.unwrap_or_else(|| NodeEvidence { node_id: node_id.to_owned(), ..NodeEvidence::default() }))
}

fn load_draft_by_hash_conn(
	conn: &Connection,
	prompt_hash: &str,
) -> LearnResult<Option<CueDraftRecord>> {
	let row = conn
		.query_row(
			"SELECT draft_id, node_id, prompt_hash, prompt, answer_lines_json, trigger_reason, status, created_at_ms, resolved_at_ms
			 FROM cue_drafts WHERE prompt_hash = ?1",
			params![prompt_hash],
			|r| {
				Ok((
					r.get::<_, String>(0)?,
					r.get::<_, String>(1)?,
					r.get::<_, String>(2)?,
					r.get::<_, String>(3)?,
					r.get::<_, String>(4)?,
					r.get::<_, String>(5)?,
					r.get::<_, String>(6)?,
					r.get::<_, i64>(7)?,
					r.get::<_, Option<i64>>(8)?,
				))
			},
		)
		.optional()?;
	match row {
		Some((
			draft_id,
			node_id,
			prompt_hash,
			prompt,
			answer_json,
			trigger,
			status_str,
			created_at_ms,
			resolved_at_ms,
		)) => Ok(Some(CueDraftRecord {
			draft_id,
			node_id,
			prompt_hash,
			prompt,
			answer_lines: serde_json::from_str(&answer_json)?,
			trigger,
			status: CueDraftStatus::parse_str(&status_str).unwrap_or(CueDraftStatus::Pending),
			created_at_ms,
			resolved_at_ms,
		})),
		None => Ok(None),
	}
}

fn load_draft_by_id_conn(conn: &Connection, draft_id: &str) -> LearnResult<Option<CueDraftRecord>> {
	let row = conn
		.query_row(
			"SELECT draft_id, node_id, prompt_hash, prompt, answer_lines_json, trigger_reason, status, created_at_ms, resolved_at_ms
			 FROM cue_drafts WHERE draft_id = ?1",
			params![draft_id],
			|r| {
				Ok((
					r.get::<_, String>(0)?,
					r.get::<_, String>(1)?,
					r.get::<_, String>(2)?,
					r.get::<_, String>(3)?,
					r.get::<_, String>(4)?,
					r.get::<_, String>(5)?,
					r.get::<_, String>(6)?,
					r.get::<_, i64>(7)?,
					r.get::<_, Option<i64>>(8)?,
				))
			},
		)
		.optional()?;
	match row {
		Some((
			draft_id,
			node_id,
			prompt_hash,
			prompt,
			answer_json,
			trigger,
			status_str,
			created_at_ms,
			resolved_at_ms,
		)) => Ok(Some(CueDraftRecord {
			draft_id,
			node_id,
			prompt_hash,
			prompt,
			answer_lines: serde_json::from_str(&answer_json)?,
			trigger,
			status: CueDraftStatus::parse_str(&status_str).unwrap_or(CueDraftStatus::Pending),
			created_at_ms,
			resolved_at_ms,
		})),
		None => Ok(None),
	}
}

fn map_schedule_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CardSchedule> {
	let act_s: String = row.get(1)?;
	let state_s: String = row.get(2)?;
	Ok(CardSchedule {
		node_id:        row.get(0)?,
		activation:     ActivationStatus::parse_str(&act_s).unwrap_or(ActivationStatus::Available),
		state:          CardState::parse_str(&state_s).unwrap_or(CardState::New),
		stability:      row.get(3)?,
		difficulty:     row.get(4)?,
		reps:           row.get(5)?,
		lapses:         row.get(6)?,
		last_review_ms: row.get(7)?,
		due_at_ms:      row.get(8)?,
		pinned_cue_id:  row.get(9)?,
		revision:       row.get::<_, i64>(10)?.max(0) as u64,
	})
}

fn map_evidence_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<NodeEvidence> {
	let viewed: i64 = row.get(2)?;
	let max_hint: Option<i64> = row.get(8)?;
	Ok(NodeEvidence {
		node_id:               row.get(0)?,
		visits:                row.get(1)?,
		viewed_worked_example: viewed != 0,
		predict_attempts:      row.get(3)?,
		check_attempts:        row.get(4)?,
		practice_attempts:     row.get(5)?,
		correct_attempts:      row.get(6)?,
		idk_count:             row.get(7)?,
		max_hint_rung:         max_hint.and_then(|v| u8::try_from(v).ok()),
		lab_runs:              row.get(9)?,
		side_questions:        row.get(10)?,
		last_activity_ms:      row.get(11)?,
	})
}

fn read_jsonl<T: for<'de> Deserialize<'de>>(path: &Path) -> LearnResult<Vec<T>> {
	if !path.exists() {
		return Ok(Vec::new());
	}
	let file = File::open(path).map_err(|err| LearnError::io(path, err))?;
	let reader = BufReader::new(file);
	let mut items = Vec::new();
	for (idx, line_res) in reader.lines().enumerate() {
		let line = line_res.map_err(|err| LearnError::io(path, err))?;
		let trimmed = line.trim();
		if trimmed.is_empty() {
			continue;
		}
		let parsed: T = serde_json::from_str(trimmed).map_err(|err| {
			LearnError::Validation(format!(
				"corrupt JSONL at {} line {}: {err}",
				path.display(),
				idx + 1
			))
		})?;
		items.push(parsed);
	}
	Ok(items)
}

fn append_jsonl_fsync<T: Serialize>(path: &Path, item: &T) -> LearnResult<()> {
	append_jsonl_batch_fsync(path, std::slice::from_ref(item))
}

fn append_jsonl_batch_fsync<T: Serialize>(path: &Path, items: &[T]) -> LearnResult<()> {
	let mut buf = String::new();
	for item in items {
		let line = serde_json::to_string(item)?;
		buf.push_str(&line);
		buf.push('\n');
	}
	let mut file = OpenOptions::new()
		.create(true)
		.append(true)
		.open(path)
		.map_err(|err| LearnError::io(path, err))?;
	file.write_all(buf.as_bytes())
		.map_err(|err| LearnError::io(path, err))?;
	file.sync_all().map_err(|err| LearnError::io(path, err))?;
	Ok(())
}

fn write_jsonl_atomic<T: Serialize>(path: &Path, items: &[T]) -> LearnResult<()> {
	let mut buf = Vec::new();
	for item in items {
		let line = serde_json::to_string(item)?;
		buf.extend_from_slice(line.as_bytes());
		buf.push(b'\n');
	}
	write_file_atomic(path, &buf)
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> LearnResult<()> {
	let parent = path
		.parent()
		.ok_or_else(|| LearnError::InvalidInput(format!("path has no parent: {}", path.display())))?;
	std::fs::create_dir_all(parent).map_err(|err| LearnError::io(parent, err))?;
	let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
	{
		let mut file = File::create(&tmp).map_err(|err| LearnError::io(&tmp, err))?;
		file.write_all(bytes).map_err(|err| LearnError::io(&tmp, err))?;
		file.sync_all().map_err(|err| LearnError::io(&tmp, err))?;
	}
	std::fs::rename(&tmp, path).map_err(|err| LearnError::io(path, err))?;
	Ok(())
}
