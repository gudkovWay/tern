//! Host-agnostic Swarm Board, durable Proposals with SHA-locks, chronological
//! audit log, global Kill-Switch, and proactive Russian voice briefing builder.
//!
//! Designed to run identically on a local desktop `tern daemon` and a future
//! always-on Root VPS daemon: every [`Monitor`], [`Task`], [`Run`], and
//! [`Proposal`] carries a [`HostId`] and [`ExecutionTarget`].

use std::{
	collections::{BTreeMap, VecDeque},
	fmt, fs, io,
	path::{Path, PathBuf},
	sync::atomic::{AtomicU64, Ordering},
};

use jiff::{SignedDuration, Timestamp, civil::Date};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::policy::{QuotaPolicy, QuotaSaverState, QuotaSnapshot, ScopeTier};

/// Default daily cap on background L1 Helium turns.
pub const DEFAULT_DAILY_HELIUM_TURNS: u32 = 60;

/// Maximum consecutive failures before a monitor auto-pauses.
pub const MAX_CONSECUTIVE_MONITOR_FAILURES: u32 = 3;

/// Maximum delegation nesting depth allowed in MVP.
pub const MAX_DELEGATION_DEPTH: u8 = 1;

/// Maximum audit entries retained on disk.
const MAX_AUDIT_ENTRIES: usize = 500;

/// Maximum recent provenance IDs retained for anti-self-waking dedup.
const MAX_PROVENANCE_IDS: usize = 1024;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Stable identifier of the host running a `tern daemon` (local PC or future
/// Root VPS).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct HostId(pub String);

impl HostId {
	/// Default identifier for the local desktop daemon.
	pub fn local() -> Self {
		Self(String::from("local"))
	}

	/// Creates a host identifier from a string.
	pub fn new(id: impl Into<String>) -> Self {
		Self(id.into())
	}

	/// Borrows the underlying host id string.
	pub fn as_str(&self) -> &str {
		&self.0
	}
}

impl fmt::Display for HostId {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(&self.0)
	}
}

impl AsRef<str> for HostId {
	fn as_ref(&self) -> &str {
		&self.0
	}
}

/// Where a monitor, task, run, or proposal executes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionTarget {
	/// Runs on the local desktop `tern daemon`.
	#[default]
	LocalDaemon,
	/// Runs on a named remote daemon (e.g., future always-on Root VPS).
	RemoteDaemon(String),
}

/// Category of deterministic L0 monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorKind {
	/// Git worktree / dirty / unmerged drift watcher.
	WorktreeDrift,
	/// Read-only `tern-learn` JSONL friction watcher.
	TernLearnFriction,
	/// External GitHub / GitLab PR review watcher (ETag/webhook).
	ExternalPr,
	/// Local `release.json` vs `/proc/<pid>/exe` + Android APK feed drift.
	ReleaseDrift,
	/// Live agent pane/session attention transition watcher.
	AgentSession,
	/// Active `/swarm` board escalation watcher.
	SwarmBoard,
}

/// A durable, long-lived L0 observation rule (0 LLM tokens when quiet).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Monitor {
	/// Unique monitor identifier.
	pub id:                   String,
	/// Originating or owning daemon host.
	pub host_id:              HostId,
	/// Where this monitor runs.
	#[serde(default)]
	pub execution_target:     ExecutionTarget,
	/// Kind of deterministic observation.
	pub kind:                 MonitorKind,
	/// Short human-readable title.
	pub title:                String,
	/// Scope tier for the watched resource.
	pub scope_tier:           ScopeTier,
	/// Minimum interval between consecutive wakeups/fires.
	pub cooldown:             SignedDuration,
	/// Optional lifetime after which the monitor stops firing.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub ttl:                  Option<SignedDuration>,
	/// Creation timestamp used with `ttl`.
	pub created_at:           Timestamp,
	/// Whether the monitor is enabled by configuration/user.
	pub enabled:              bool,
	/// Consecutive failure streak; auto-pauses at 3.
	#[serde(default)]
	pub consecutive_failures: u32,
	/// Automatically paused after repeated failures.
	#[serde(default)]
	pub auto_paused:          bool,
	/// When the monitor last fired or triggered a wakeup.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub last_fired_at:        Option<Timestamp>,
	/// When the monitor last succeeded.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub last_success_at:      Option<Timestamp>,
	/// Last error message when failing.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub last_error:           Option<String>,
	/// Opaque deterministic cursor (e.g. JSONL byte offset, ETag, last SHA).
	#[serde(default)]
	pub cursor:               Value,
}

impl Monitor {
	/// Whether the monitor's TTL has elapsed at `now`.
	pub fn is_expired(&self, now: Timestamp) -> bool {
		self
			.ttl
			.is_some_and(|ttl| now.duration_since(self.created_at) >= ttl)
	}

	/// Whether the monitor is currently inside its cooldown window at `now`.
	pub fn is_cooling_down(&self, now: Timestamp) -> bool {
		self
			.last_fired_at
			.is_some_and(|last| now.duration_since(last) < self.cooldown)
	}

	/// Whether this monitor is active (enabled, not auto-paused, not expired).
	pub fn is_active(&self, now: Timestamp) -> bool {
		self.enabled && !self.auto_paused && !self.is_expired(now)
	}
}

/// Lifecycle state of a coordinator task on the Swarm Board.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
	/// Waiting to be picked up.
	Queued,
	/// Actively being worked on by L1 or a hidden L2 worker.
	Running,
	/// Waiting on owner approval of a Proposal.
	WaitingForApproval,
	/// Blocked on an external dependency, collision, or failure.
	Blocked,
	/// Finished with verified evidence.
	Completed,
	/// Failed after verification or worker error.
	Failed,
	/// Explicitly cancelled.
	Cancelled,
}

impl TaskState {
	/// Whether the task has reached a terminal state.
	pub const fn is_terminal(self) -> bool {
		matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
	}
}

/// Structured verification evidence required before marking work `Completed`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evidence {
	/// Tool or verb that produced the evidence (e.g. `"verify_worktree"`, `"cargo test"`).
	pub tool:        String,
	/// Concise factual summary of what was verified.
	pub summary:     String,
	/// Git commit SHA or artifact digest verified, if applicable.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sha:         Option<String>,
	/// Whether the check passed.
	pub passed:      bool,
	/// When the evidence was recorded.
	pub recorded_at: Timestamp,
}

/// A concrete goal tracked on the host-agnostic Swarm Board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
	/// Unique task identifier.
	pub id:               String,
	/// Optional parent task identifier (for delegated child work).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub parent_id:        Option<String>,
	/// Monitor that spawned this task, if any.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub monitor_id:       Option<String>,
	/// Owning daemon host.
	pub host_id:          HostId,
	/// Target daemon where execution runs.
	#[serde(default)]
	pub execution_target: ExecutionTarget,
	/// Autonomy tier for this task.
	pub scope_tier:       ScopeTier,
	/// Short human-readable title.
	pub title:            String,
	/// Explicit verification criteria required before `Completed`.
	#[serde(default)]
	pub done_criteria:    String,
	/// Current lifecycle state.
	pub state:            TaskState,
	/// Delegation nesting depth (`0` = root, `1` = child; capped at 1).
	#[serde(default)]
	pub delegation_depth: u8,
	/// Provenance token tying this task's actions back to Carly.
	pub provenance_id:    String,
	/// Creation timestamp.
	pub created_at:       Timestamp,
	/// Last modification timestamp.
	pub updated_at:       Timestamp,
	/// Structured verification evidence collected for this task.
	#[serde(default)]
	pub evidence:         Vec<Evidence>,
}

/// Result of one execution attempt ([`Run`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
	/// Run intent persisted; execution is currently in flight.
	Running,
	/// Check completed with nothing actionable to report.
	Quiet,
	/// Run opened an owner-facing Proposal.
	ProposalOpened,
	/// Run finished and satisfied verification criteria.
	Completed,
	/// Run failed with an error.
	Failed,
	/// Run was cancelled (e.g. kill-switch or manual takeover).
	Cancelled,
	/// Run hit its wall-clock TTL.
	TimedOut,
}

impl RunOutcome {
	/// Whether this run is still active/in-flight.
	pub const fn is_active(self) -> bool {
		matches!(self, Self::Running)
	}
}

/// One durable execution attempt recorded on disk BEFORE spawning a worker or
/// running a typed verb.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
	/// Unique run identifier.
	pub run_id:           String,
	/// Parent task identifier.
	pub task_id:          String,
	/// Owning daemon host.
	pub host_id:          HostId,
	/// Target daemon executing the run.
	#[serde(default)]
	pub execution_target: ExecutionTarget,
	/// Optional daemon-owned hidden PTY pane id.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub owner_pane:       Option<u64>,
	/// Provenance identifier emitted by this run to prevent self-waking loops.
	pub provenance_id:    String,
	/// Optional upstream event or run that caused this run.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub causation_id:     Option<String>,
	/// When durable intent was persisted.
	pub started_at:       Timestamp,
	/// When the run settled, if finished.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub finished_at:      Option<Timestamp>,
	/// Current or final run outcome.
	pub outcome:          RunOutcome,
	/// Structured verification evidence produced by this run.
	#[serde(default)]
	pub evidence:         Vec<Evidence>,
	/// Error detail if failed or timed out.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error:            Option<String>,
}

/// Urgency level of a [`Proposal`], ordered from lowest to highest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalSeverity {
	/// Low-priority informational card.
	Info,
	/// Standard decision needed from the owner.
	ActionNeeded,
	/// High-priority review or blocker (e.g. `review:p1` or failed verifier).
	Urgent,
	/// Critical failure or safety intervention required.
	Critical,
}

/// Lifecycle status of a [`Proposal`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
	/// Waiting for an owner decision.
	Pending,
	/// Owner approved an action.
	Approved,
	/// Owner rejected or dismissed the proposal.
	Rejected,
	/// Owner explicitly deferred the proposal for later.
	Deferred,
	/// Proposal TTL elapsed before a decision arrived.
	Expired,
	/// Replaced by a newer proposal for the same resource.
	Superseded,
}

/// Closed Rust catalog of atomic, policy-audited action identifiers that L1
/// Helium or L0 watchers may attach to a [`Proposal`].
///
/// LLM-invented or compound action IDs (such as `defer_or_archive`,
/// `manual_rebase`, or `restart_all`) are rejected at the Rust boundary, and
/// G2 one-tap / destructiveness flags are always derived authoritatively here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalAction {
	/// Open repository diff/comparison on desktop.
	OpenDiff,
	/// Defer the proposal without mutating anything.
	Defer,
	/// Archive a personal branch under `refs/carly-archive/*` without merging.
	ArchiveBranch,
	/// Open a prepared `tern-learn` reflection note draft.
	OpenReflection,
	/// Apply a reviewed learning plan update to L0 (desktop confirmation).
	ApplyLearningPlan,
	/// Launch a hidden Astra worker to prepare a local draft fix + tests (no push).
	SpawnAstraDraft,
	/// Open the external PR on desktop for manual inspection.
	OpenPrDesktop,
	/// Restart local Tern GUI + daemon (preserving PTYs via handoff; remote untouched).
	RestartLocalUiAndDaemon,
	/// Full restart including `tern-remote.service` when remote binary is also staged.
	RestartFullIncludingRemote,
	/// Open Android's native in-app `PackageInstaller` for a staged APK.
	OpenAndroidInstaller,
	/// Promote a hidden Carly worker PTY into a visible tab and revoke auto-send.
	PromoteWorker,
}

impl CanonicalAction {
	/// All canonical action variants in deterministic order.
	pub const ALL: &'static [Self] = &[
		Self::OpenDiff,
		Self::Defer,
		Self::ArchiveBranch,
		Self::OpenReflection,
		Self::ApplyLearningPlan,
		Self::SpawnAstraDraft,
		Self::OpenPrDesktop,
		Self::RestartLocalUiAndDaemon,
		Self::RestartFullIncludingRemote,
		Self::OpenAndroidInstaller,
		Self::PromoteWorker,
	];

	/// Canonical snake_case machine identifier.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::OpenDiff => "open_diff",
			Self::Defer => "defer",
			Self::ArchiveBranch => "archive_branch",
			Self::OpenReflection => "open_reflection",
			Self::ApplyLearningPlan => "apply_learning_plan",
			Self::SpawnAstraDraft => "spawn_astra_draft",
			Self::OpenPrDesktop => "open_pr_desktop",
			Self::RestartLocalUiAndDaemon => "restart_local_ui_and_daemon",
			Self::RestartFullIncludingRemote => "restart_full_including_remote",
			Self::OpenAndroidInstaller => "open_android_installer",
			Self::PromoteWorker => "promote_worker",
		}
	}

	/// Strictly parses an exact canonical action ID (rejects compound or
	/// unknown strings).
	pub fn parse(raw: &str) -> Option<Self> {
		match raw.trim() {
			"open_diff" => Some(Self::OpenDiff),
			"defer" => Some(Self::Defer),
			"archive_branch" => Some(Self::ArchiveBranch),
			"open_reflection" => Some(Self::OpenReflection),
			"apply_learning_plan" => Some(Self::ApplyLearningPlan),
			"spawn_astra_draft" => Some(Self::SpawnAstraDraft),
			"open_pr_desktop" => Some(Self::OpenPrDesktop),
			"restart_local_ui_and_daemon" => Some(Self::RestartLocalUiAndDaemon),
			"restart_full_including_remote" => Some(Self::RestartFullIncludingRemote),
			"open_android_installer" => Some(Self::OpenAndroidInstaller),
			"promote_worker" => Some(Self::PromoteWorker),
			_ => None,
		}
	}

	/// Authoritative Rust rule for whether Even G2 may execute this action with
	/// a single tap (non-one-tap actions surface `Open on desktop` on G2).
	pub const fn safe_for_g2_one_tap(self) -> bool {
		matches!(
			self,
			Self::Defer | Self::ArchiveBranch | Self::OpenReflection | Self::SpawnAstraDraft
		)
	}

	/// Authoritative Rust rule for whether this action is destructive.
	pub const fn is_destructive(self) -> bool {
		let _ = self;
		false
	}

	/// Default allowed canonical actions for a given [`MonitorKind`].
	pub fn default_allowed_for_monitor(kind: MonitorKind) -> Vec<Self> {
		match kind {
			MonitorKind::WorktreeDrift => vec![Self::OpenDiff, Self::ArchiveBranch, Self::Defer],
			MonitorKind::TernLearnFriction => {
				vec![Self::OpenReflection, Self::ApplyLearningPlan, Self::Defer]
			},
			MonitorKind::ExternalPr => vec![Self::SpawnAstraDraft, Self::OpenPrDesktop, Self::Defer],
			MonitorKind::ReleaseDrift => vec![
				Self::RestartLocalUiAndDaemon,
				Self::RestartFullIncludingRemote,
				Self::OpenAndroidInstaller,
				Self::Defer,
			],
			MonitorKind::AgentSession | MonitorKind::SwarmBoard => {
				vec![Self::PromoteWorker, Self::OpenDiff, Self::Defer]
			},
		}
	}

	/// Constructs a [`ProposalOption`] carrying this action's authoritative
	/// canonical ID and safety flags.
	pub fn option(self, label: impl Into<String>) -> ProposalOption {
		ProposalOption {
			id:                  self.as_str().to_owned(),
			label:               label.into(),
			safe_for_g2_one_tap: self.safe_for_g2_one_tap(),
			is_destructive:      self.is_destructive(),
		}
	}
}

/// One selectable decision option on a [`Proposal`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalOption {
	/// Stable machine action id (canonical [`CanonicalAction`] id for L1/daemon proposals).
	pub id:                  String,
	/// Short user-facing button label (Russian or concise text).
	pub label:               String,
	/// Whether Even G2 may execute this option with one tap (`false` for
	/// irreversible or control-plane actions -> G2 offers `Open on desktop`).
	#[serde(default)]
	pub safe_for_g2_one_tap: bool,
	/// Whether this option mutates repository or system state destructively.
	#[serde(default)]
	pub is_destructive:      bool,
}

/// Context-bound cryptographic/state lock preventing stale approval buttons
/// from firing after a branch, target, or policy has moved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaLock {
	/// Expected approving actor identifier (e.g. `"owner"`).
	pub actor:         String,
	/// Stable repository identity (canonical `git-common-dir` or path).
	pub repo_identity: String,
	/// Expected source branch/worktree HEAD SHA.
	pub source_sha:    String,
	/// Expected target branch (e.g. `main`) SHA.
	pub target_sha:    String,
	/// Action id guarded by this lock (empty guards every non-reject action).
	pub action:        String,
	/// Policy revision number when the proposal was created.
	pub policy_rev:    u64,
	/// Absolute expiration timestamp for this approval lock.
	pub expires_at:    Timestamp,
}

/// Live repository state supplied when deciding a [`ShaLock`]-guarded proposal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShaCheck {
	/// Current stable repository identity.
	pub repo_identity: String,
	/// Current source branch/worktree HEAD SHA.
	pub source_sha:    String,
	/// Current target branch SHA.
	pub target_sha:    String,
	/// Current policy revision number.
	pub policy_rev:    u64,
}

/// Recorded decision on a [`Proposal`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalDecision {
	/// Chosen option id.
	pub action_id:  String,
	/// Actor who submitted the decision.
	pub actor:      String,
	/// Timestamp when the decision was recorded.
	pub decided_at: Timestamp,
	/// Originating UI surface (`"desktop"`, `"phone"`, `"g2"`, `"voice"`).
	pub surface:    String,
}

/// Crisp, zero-fluff Russian spoken report prepared for proactive voice calls
/// accepted from Even G2 / headphones / phone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceBriefing {
	/// *Что хотела сделать* — concise intended goal.
	pub wanted_to_do:    String,
	/// *Почему* — concise trigger or rationale.
	pub why:             String,
	/// *Что случилось* — concise factual observation or blocker.
	pub what_happened:   String,
	/// *Какое решение нужно (A или B)* — explicit binary/short choice.
	pub decision_needed: String,
	/// Ready-to-speak 10–20s Russian script.
	pub spoken_script:   String,
}

/// Why a Gemini Live voice call was opened.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoicePurpose {
	/// Standard user-initiated interactive voice conversation.
	#[default]
	Interactive,
	/// Proactive spoken briefing for a pending Proposal (e.g. accepted on G2
	/// with headphones).
	ProposalBriefing {
		/// Proposal identifier being briefed.
		proposal_id: String,
		/// Proposal revision at call start.
		revision:    u64,
		/// Sanitized Russian spoken briefing script.
		script:      String,
	},
}

/// Builds a tight, crisp, zero-fluff Russian [`VoiceBriefing`] directly from
/// a [`Proposal`]'s structured fields.
pub fn build_voice_briefing(proposal: &Proposal) -> VoiceBriefing {
	build_voice_briefing_parts(
		&proposal.title,
		&proposal.why,
		&proposal.what_happened,
		&proposal.options,
	)
}

/// Builds a tight, natural Russian [`VoiceBriefing`] from explicit
/// components without IVR phrasing (`"вариант А"`, `"вариант Б"`, `"как поступим"`):
/// concise context + factual observation + one natural-verb choice question.
pub fn build_voice_briefing_parts(
	wanted_to_do: &str,
	why: &str,
	what_happened: &str,
	options: &[ProposalOption],
) -> VoiceBriefing {
	let wanted = clean_sentence(wanted_to_do, 90);
	let why_clean = clean_sentence(why, 100);
	let happened = clean_sentence(what_happened, 120);
	let decision_needed = format_decision_question(options);

	let mut parts = Vec::with_capacity(4);
	if !wanted.is_empty() {
		parts.push(format!("{}.", capitalize_first(&wanted)));
	}
	if !why_clean.is_empty() {
		parts.push(format!("{}.", capitalize_first(&why_clean)));
	}
	if !happened.is_empty() {
		parts.push(format!("{}.", capitalize_first(&happened)));
	}
	parts.push(decision_needed.clone());

	let spoken_script = parts.join(" ");
	VoiceBriefing {
		wanted_to_do: wanted,
		why: why_clean,
		what_happened: happened,
		decision_needed,
		spoken_script,
	}
}

fn format_decision_question(options: &[ProposalOption]) -> String {
	match options {
		[] => String::from("Открыть подробности в Inbox или отложить?"),
		[only] => {
			let a = capitalize_first(&clean_sentence(&only.label, 48));
			format!("{a} или отложить?")
		},
		[first, second, ..] => {
			let a = capitalize_first(&clean_sentence(&first.label, 48));
			let b = lowercase_first(&clean_sentence(&second.label, 48));
			format!("{a} или {b}?")
		},
	}
}

fn capitalize_first(text: &str) -> String {
	let mut chars = text.chars();
	let Some(first) = chars.next() else {
		return String::new();
	};
	let mut out: String = first.to_uppercase().collect();
	out.push_str(chars.as_str());
	out
}

fn lowercase_first(text: &str) -> String {
	let mut chars = text.chars();
	let Some(first) = chars.next() else {
		return String::new();
	};
	let mut out: String = first.to_lowercase().collect();
	out.push_str(chars.as_str());
	out
}

fn clean_sentence(raw: &str, max_chars: usize) -> String {
	// Strip control characters and collapse whitespace so no raw logs or
	// multi-line dumps leak into spoken voice briefings.
	let collapsed: String = raw
		.chars()
		.map(|c| if c.is_control() { ' ' } else { c })
		.collect::<String>()
		.split_whitespace()
		.collect::<Vec<_>>()
		.join(" ");
	let trimmed = collapsed.trim_end_matches(['.', '!', '?', ';', ':']).trim();
	if trimmed.chars().count() <= max_chars {
		return trimmed.to_owned();
	}
	let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
	out.push('…');
	out
}

/// Unified persistent decision card projected to Desktop Inbox, Phone Push,
/// Even G2, and proactive voice briefings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
	/// Stable unique proposal identifier.
	pub id:               String,
	/// Associated Swarm Board task id, if any.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub task_id:          Option<String>,
	/// Monotonic revision number for idempotent multi-device decisions.
	pub rev:              u64,
	/// Originating host id.
	pub host_id:          HostId,
	/// Execution target where the proposed action will run.
	#[serde(default)]
	pub execution_target: ExecutionTarget,
	/// Optional Tern pane id associated with the proposal (not required!).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub optional_pane:    Option<u64>,
	/// Urgency level.
	pub severity:         ProposalSeverity,
	/// Short title (*Что хотела сделать*).
	pub title:            String,
	/// Compact summary for Inbox / Phone / G2 card body.
	pub summary:          String,
	/// Why Carly investigated or intervened.
	pub why:              String,
	/// What factual condition or blocker occurred.
	pub what_happened:    String,
	/// Action buttons available to the owner.
	pub options:          Vec<ProposalOption>,
	/// Optional context lock guarding mutating approval actions.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub sha_lock:         Option<ShaLock>,
	/// Current proposal lifecycle status.
	pub status:           ProposalStatus,
	/// Recorded owner decision once resolved.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub decision:         Option<ProposalDecision>,
	/// Creation timestamp.
	pub created_at:       Timestamp,
	/// Optional expiration timestamp.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub expires_at:       Option<Timestamp>,
	/// Pre-formatted Russian voice briefing for accepted offered calls.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub voice_briefing:   Option<VoiceBriefing>,
}

impl Proposal {
	/// Returns a [`VoicePurpose::ProposalBriefing`] ready to pass directly into
	/// `gemini::Call::start_with_purpose`.
	pub fn voice_purpose(&self) -> VoicePurpose {
		let script = self.voice_briefing.as_ref().map_or_else(
			|| build_voice_briefing(self).spoken_script,
			|b| b.spoken_script.clone(),
		);
		VoicePurpose::ProposalBriefing {
			proposal_id: self.id.clone(),
			revision:    self.rev,
			script,
		}
	}
}

/// Chronological audit entry rendered in the unified Carly Hub UI (`Сегодня`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
	/// Unique audit entry identifier.
	pub id:            String,
	/// Event timestamp.
	pub timestamp:     Timestamp,
	/// Originating host id.
	pub host_id:       HostId,
	/// Trigger explaining why Carly woke up.
	pub trigger:       String,
	/// Compact facts observed before deciding.
	#[serde(default)]
	pub facts_observed: Vec<String>,
	/// Decision taken by L0, L1, or autopilot.
	pub decision:      String,
	/// Recorded outcome.
	pub outcome:       String,
	/// Provenance id tying the entry to its originating run/event.
	pub provenance_id: String,
	/// Linked proposal id, if one was opened or decided.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub proposal_id:   Option<String>,
	/// `true` for routine silent Inbox digest entries (no toast/G2 interrupt).
	#[serde(default)]
	pub quiet_digest:  bool,
}

/// Global emergency kill-switch (`tern carly pause` / Tray / G2 toggle).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KillSwitch {
	/// When `true`, all background L1/L2 and Tier 1 autopilot actions stop
	/// immediately without affecting live interactive user panes.
	pub paused:     bool,
	/// Optional human-readable pause reason.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub reason:     Option<String>,
	/// Last time the kill-switch changed state.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub updated_at: Option<Timestamp>,
}

/// Daily turn budget for background L1 Helium calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeliumBudget {
	/// UTC civil date of the current counter.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub day:         Option<Date>,
	/// Turns consumed today.
	#[serde(default)]
	pub turns_used:  u32,
	/// Configured daily turn ceiling.
	#[serde(default = "default_daily_turns")]
	pub daily_limit: u32,
}

const fn default_daily_turns() -> u32 {
	DEFAULT_DAILY_HELIUM_TURNS
}

impl Default for HeliumBudget {
	fn default() -> Self {
		Self { day: None, turns_used: 0, daily_limit: DEFAULT_DAILY_HELIUM_TURNS }
	}
}

/// Read-only projection tailored for the unified `CarlyView` UI:
/// Header (`kill_switch` + `quota` + budget), `Требует решения` (`pending_proposals`),
/// `Сейчас` (monitors/workers counts & active entities), and `Сегодня` (expandable
/// chronological timeline).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SwarmSnapshot {
	/// Owning daemon host id.
	pub host_id:                 HostId,
	/// Current global kill-switch state.
	pub kill_switch:             KillSwitch,
	/// Current evaluated `QuotaSaver` state.
	pub quota:                   QuotaSaverState,
	/// Background L1 Helium turns used today.
	pub daily_helium_turns_used: u32,
	/// Daily L1 Helium turn cap.
	pub daily_helium_turn_limit: u32,
	/// Pending proposals sorted by severity (desc) then newest first.
	pub pending_proposals:       Vec<Proposal>,
	/// Count of currently active (enabled, not auto-paused, not expired) monitors.
	pub active_monitors:         usize,
	/// Count of enabled monitors (including auto-paused).
	pub enabled_monitors:        usize,
	/// Count of active in-flight runs/workers.
	pub active_workers:          usize,
	/// Count of non-terminal tasks.
	pub active_tasks:            usize,
	/// Full monitor list for inspection.
	pub monitors:                Vec<Monitor>,
	/// Non-terminal tasks.
	pub tasks:                   Vec<Task>,
	/// Currently running runs.
	pub active_runs:             Vec<Run>,
	/// Today's audit timeline entries, newest first.
	pub today_audit:             Vec<AuditEntry>,
	/// Recent audit entries across days, newest first.
	pub recent_audit:            Vec<AuditEntry>,
}

/// Result of [`SwarmBoard::decide_proposal`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecisionOutcome {
	/// Decision transitioned the proposal from `Pending` and persisted.
	Applied(Proposal),
	/// Duplicate identical `(id, rev, action_id)` arrived (e.g. from another
	/// device) and succeeded idempotently without re-executing.
	AlreadyApplied(Proposal),
}

/// Errors returned by [`SwarmBoard`] operations.
#[derive(Debug, thiserror::Error)]
pub enum CoordinatorError {
	/// Disk I/O failure while reading or atomically persisting the board.
	#[error(transparent)]
	Io(#[from] io::Error),
	/// Corrupt or incompatible JSON state file.
	#[error(transparent)]
	Json(#[from] serde_json::Error),
	/// Named entity does not exist on the board.
	#[error("{entity} `{id}` not found")]
	NotFound {
		/// Entity kind (`"monitor"`, `"task"`, `"run"`, `"proposal"`).
		entity: &'static str,
		/// Missing identifier.
		id:     String,
	},
	/// Delegation nesting depth exceeds [`MAX_DELEGATION_DEPTH`].
	#[error("delegation depth {depth} exceeds maximum {max}")]
	DelegationDepthExceeded {
		/// Attempted depth.
		depth: u8,
		/// Maximum allowed depth.
		max:   u8,
	},
	/// Attempted to mark a task or run `Completed` without passing evidence
	/// while `done_criteria` is non-empty.
	#[error("cannot complete task `{task_id}` without passing verification evidence")]
	MissingVerificationEvidence {
		/// Task whose completion was refused.
		task_id: String,
	},
	/// Global kill-switch is active.
	#[error("Carly kill-switch is paused{}", .0.as_deref().map(|r| format!(": {r}")).unwrap_or_default())]
	KillSwitchPaused(Option<String>),
	/// Background L1 Helium is paused by `QuotaSaver`.
	#[error("background Helium paused by QuotaSaver: {0}")]
	QuotaSaverActive(String),
	/// Daily L1 Helium turn limit reached.
	#[error("daily Helium turn budget exhausted ({used}/{limit})")]
	DailyBudgetExhausted {
		/// Turns already used today.
		used:  u32,
		/// Configured daily cap.
		limit: u32,
	},
	/// Decision carried a stale or mismatched proposal revision.
	#[error("proposal `{id}` revision mismatch: expected {expected}, got {got}")]
	RevisionMismatch {
		/// Proposal id.
		id:       String,
		/// Current stored revision.
		expected: u64,
		/// Revision sent by caller.
		got:      u64,
	},
	/// Proposal was already decided with a different action or status.
	#[error("proposal `{id}` is already {status:?}")]
	AlreadyDecided {
		/// Proposal id.
		id:     String,
		/// Existing terminal/non-pending status.
		status: ProposalStatus,
	},
	/// Proposal TTL elapsed before decision.
	#[error("proposal `{id}` expired")]
	ProposalExpired {
		/// Proposal id.
		id: String,
	},
	/// Selected option id is not listed on the proposal.
	#[error("unknown option `{action_id}` for proposal `{id}`")]
	UnknownOption {
		/// Proposal id.
		id:        String,
		/// Invalid option id.
		action_id: String,
	},
	/// Proposal options are empty, duplicated, or use a non-canonical action id.
	#[error("invalid proposal options for `{id}`: {detail}")]
	InvalidProposalOptions {
		/// Proposal id.
		id:     String,
		/// Detailed reason options were rejected.
		detail: String,
	},
	/// Proposal's `ShaLock` expired.
	#[error("proposal `{id}` sha_lock expired")]
	ShaLockExpired {
		/// Proposal id.
		id: String,
	},
	/// Proposal's `ShaLock` failed verification (missing live check, actor
	/// mismatch, SHA drift, repo mismatch, or policy revision change).
	#[error("proposal `{id}` sha_lock mismatch: {detail}")]
	ShaLockMismatch {
		/// Proposal id.
		id:     String,
		/// Detailed mismatch explanation.
		detail: String,
	},
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedBoard {
	#[serde(default = "default_schema_version")]
	schema_version: u32,
	host_id:        HostId,
	#[serde(default)]
	kill_switch:    KillSwitch,
	#[serde(default)]
	helium_budget:  HeliumBudget,
	#[serde(default)]
	quota_policy:   QuotaPolicy,
	#[serde(default, skip_serializing_if = "Option::is_none")]
	last_quota:     Option<QuotaSnapshot>,
	#[serde(default)]
	monitors:       BTreeMap<String, Monitor>,
	#[serde(default)]
	tasks:          BTreeMap<String, Task>,
	#[serde(default)]
	runs:           BTreeMap<String, Run>,
	#[serde(default)]
	proposals:      BTreeMap<String, Proposal>,
	#[serde(default)]
	audit:          VecDeque<AuditEntry>,
	#[serde(default)]
	provenance_ids: VecDeque<String>,
}

const fn default_schema_version() -> u32 {
	1
}

/// Durable, atomically persisted host-agnostic Swarm Board.
///
/// Empty `path` keeps the board purely in memory (useful for fast unit tests).
pub struct SwarmBoard {
	path:  PathBuf,
	state: PersistedBoard,
}

impl SwarmBoard {
	/// Loads the Swarm Board from `path`, or creates a fresh board owned by
	/// `host_id` when the file does not exist yet. Empty `path` runs in memory.
	pub fn load(path: &Path, host_id: HostId) -> Result<Self, CoordinatorError> {
		let state = if path.as_os_str().is_empty() {
			PersistedBoard {
				schema_version: default_schema_version(),
				host_id,
				..PersistedBoard::default()
			}
		} else {
			match fs::read(path) {
				Ok(bytes) => serde_json::from_slice(&bytes)?,
				Err(error) if error.kind() == io::ErrorKind::NotFound => PersistedBoard {
					schema_version: default_schema_version(),
					host_id,
					..PersistedBoard::default()
				},
				Err(error) => return Err(error.into()),
			}
		};
		Ok(Self { path: path.to_path_buf(), state })
	}

	/// Creates an in-memory board for `host_id` without touching disk.
	pub fn in_memory(host_id: HostId) -> Self {
		Self {
			path:  PathBuf::new(),
			state: PersistedBoard {
				schema_version: default_schema_version(),
				host_id,
				..PersistedBoard::default()
			},
		}
	}

	/// Atomically persists the entire board via temp file + rename.
	pub fn save(&self) -> Result<(), CoordinatorError> {
		if self.path.as_os_str().is_empty() {
			return Ok(());
		}
		if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
			fs::create_dir_all(parent)?;
		}
		let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
		let file_name = self
			.path
			.file_name()
			.map_or_else(|| String::from("board.json"), |n| n.to_string_lossy().into_owned());
		let temp = self
			.path
			.with_file_name(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
		let payload = serde_json::to_vec_pretty(&self.state)?;
		let write_res = (|| -> io::Result<()> {
			fs::write(&temp, &payload)?;
			fs::rename(&temp, &self.path)?;
			Ok(())
		})();
		if write_res.is_err() {
			let _ = fs::remove_file(&temp);
		}
		write_res?;
		Ok(())
	}

	/// Owning daemon host id.
	pub const fn host_id(&self) -> &HostId {
		&self.state.host_id
	}

	/// Current kill-switch state.
	pub const fn kill_switch(&self) -> &KillSwitch {
		&self.state.kill_switch
	}

	/// Whether the global kill-switch is currently paused.
	pub const fn is_paused(&self) -> bool {
		self.state.kill_switch.paused
	}

	/// Updates and persists the global kill-switch (`tern carly pause` / resume).
	pub fn set_kill_switch(
		&mut self,
		paused: bool,
		reason: Option<String>,
		now: Timestamp,
	) -> Result<(), CoordinatorError> {
		self.state.kill_switch = KillSwitch { paused, reason, updated_at: Some(now) };
		self.save()
	}

	/// Replaces the board's [`QuotaPolicy`] and persists.
	pub fn set_quota_policy(&mut self, policy: QuotaPolicy) -> Result<(), CoordinatorError> {
		self.state.quota_policy = policy;
		self.save()
	}

	/// Updates the latest unrounded [`QuotaSnapshot`], persists, and returns the
	/// evaluated [`QuotaSaverState`].
	pub fn update_quota(
		&mut self,
		snapshot: Option<QuotaSnapshot>,
		now: Timestamp,
	) -> Result<QuotaSaverState, CoordinatorError> {
		self.state.last_quota = snapshot;
		self.save()?;
		Ok(self.quota_state(now))
	}

	/// Evaluates the current [`QuotaSaverState`] at `now`.
	pub fn quota_state(&self, now: Timestamp) -> QuotaSaverState {
		self
			.state
			.quota_policy
			.evaluate(self.state.last_quota.as_ref(), now)
	}

	/// Sets the daily L1 Helium turn cap and persists.
	pub fn set_daily_helium_limit(&mut self, limit: u32) -> Result<(), CoordinatorError> {
		self.state.helium_budget.daily_limit = limit;
		self.save()
	}

	/// Remaining background L1 Helium turns for the day of `now`.
	pub fn remaining_helium_turns(&self, now: Timestamp) -> u32 {
		let today = utc_date(now);
		let used = if self.state.helium_budget.day == Some(today) {
			self.state.helium_budget.turns_used
		} else {
			0
		};
		self.state.helium_budget.daily_limit.saturating_sub(used)
	}

	/// Checks kill-switch, `QuotaSaver`, and daily turn budget for a background
	/// L1 Helium turn without consuming a turn yet.
	pub fn can_run_helium_turn(&self, now: Timestamp) -> Result<(), CoordinatorError> {
		if self.state.kill_switch.paused {
			return Err(CoordinatorError::KillSwitchPaused(
				self.state.kill_switch.reason.clone(),
			));
		}
		let quota = self.quota_state(now);
		if !quota.allow_background_l1 {
			return Err(CoordinatorError::QuotaSaverActive(quota.reason));
		}
		let today = utc_date(now);
		let used = if self.state.helium_budget.day == Some(today) {
			self.state.helium_budget.turns_used
		} else {
			0
		};
		if used >= self.state.helium_budget.daily_limit {
			return Err(CoordinatorError::DailyBudgetExhausted {
				used,
				limit: self.state.helium_budget.daily_limit,
			});
		}
		Ok(())
	}

	/// Checks all guards, consumes one daily L1 Helium turn, persists, and
	/// returns the updated turn count for today.
	pub fn consume_helium_turn(&mut self, now: Timestamp) -> Result<u32, CoordinatorError> {
		self.can_run_helium_turn(now)?;
		let today = utc_date(now);
		if self.state.helium_budget.day != Some(today) {
			self.state.helium_budget.day = Some(today);
			self.state.helium_budget.turns_used = 0;
		}
		self.state.helium_budget.turns_used = self.state.helium_budget.turns_used.saturating_add(1);
		let used = self.state.helium_budget.turns_used;
		self.save()?;
		Ok(used)
	}

	/// Records a Carly-generated `provenance_id` so subsequent L0 events carrying
	/// it never wake Carly's own monitors (anti-self-waking loop suppression).
	pub fn register_provenance(&mut self, provenance_id: &str) -> Result<(), CoordinatorError> {
		let trimmed = provenance_id.trim();
		if trimmed.is_empty() {
			return Ok(());
		}
		if !self.state.provenance_ids.iter().any(|seen| seen == trimmed) {
			if self.state.provenance_ids.len() >= MAX_PROVENANCE_IDS {
				self.state.provenance_ids.pop_front();
			}
			self.state.provenance_ids.push_back(trimmed.to_owned());
			self.save()?;
		}
		Ok(())
	}

	/// Returns `true` when `provenance_id` was emitted by Carly herself.
	pub fn is_self_provenance(&self, provenance_id: &str) -> bool {
		let trimmed = provenance_id.trim();
		!trimmed.is_empty() && self.state.provenance_ids.iter().any(|seen| seen == trimmed)
	}

	/// Convenience check for L0 watchers: returns `true` if an incoming event
	/// carries a Carly-originated `provenance_id` and must be suppressed.
	pub fn should_suppress_event(&self, provenance_id: Option<&str>) -> bool {
		provenance_id.is_some_and(|id| self.is_self_provenance(id))
	}

	/// Inserts or updates a [`Monitor`] and persists.
	pub fn upsert_monitor(&mut self, monitor: Monitor) -> Result<(), CoordinatorError> {
		self.state.monitors.insert(monitor.id.clone(), monitor);
		self.save()
	}

	/// Looks up a monitor by id.
	pub fn monitor(&self, id: &str) -> Option<&Monitor> {
		self.state.monitors.get(id)
	}

	/// Whether `monitor_id` is eligible to fire at `now` (kill-switch off,
	/// enabled, not auto-paused, not expired, cooldown elapsed).
	pub fn can_fire_monitor(&self, monitor_id: &str, now: Timestamp) -> bool {
		if self.state.kill_switch.paused {
			return false;
		}
		let Some(monitor) = self.state.monitors.get(monitor_id) else {
			return false;
		};
		monitor.is_active(now) && !monitor.is_cooling_down(now)
	}

	/// Records a successful monitor run, resetting its failure streak and
	/// arming its cooldown.
	pub fn record_monitor_success(
		&mut self,
		monitor_id: &str,
		now: Timestamp,
	) -> Result<(), CoordinatorError> {
		let Some(monitor) = self.state.monitors.get_mut(monitor_id) else {
			return Err(CoordinatorError::NotFound {
				entity: "monitor",
				id:     monitor_id.to_owned(),
			});
		};
		monitor.consecutive_failures = 0;
		monitor.last_fired_at = Some(now);
		monitor.last_success_at = Some(now);
		monitor.last_error = None;
		self.save()
	}

	/// Records a monitor failure and auto-pauses after
	/// [`MAX_CONSECUTIVE_MONITOR_FAILURES`] (3) consecutive failures. Returns
	/// `true` when the monitor is now auto-paused.
	pub fn record_monitor_failure(
		&mut self,
		monitor_id: &str,
		error: String,
		now: Timestamp,
	) -> Result<bool, CoordinatorError> {
		let Some(monitor) = self.state.monitors.get_mut(monitor_id) else {
			return Err(CoordinatorError::NotFound {
				entity: "monitor",
				id:     monitor_id.to_owned(),
			});
		};
		monitor.consecutive_failures = monitor.consecutive_failures.saturating_add(1);
		monitor.last_fired_at = Some(now);
		monitor.last_error = Some(error);
		if monitor.consecutive_failures >= MAX_CONSECUTIVE_MONITOR_FAILURES {
			monitor.auto_paused = true;
		}
		let auto_paused = monitor.auto_paused;
		self.save()?;
		Ok(auto_paused)
	}

	/// Clears `auto_paused` and resets failure streak on a monitor.
	pub fn resume_monitor(&mut self, monitor_id: &str) -> Result<(), CoordinatorError> {
		let Some(monitor) = self.state.monitors.get_mut(monitor_id) else {
			return Err(CoordinatorError::NotFound {
				entity: "monitor",
				id:     monitor_id.to_owned(),
			});
		};
		monitor.auto_paused = false;
		monitor.consecutive_failures = 0;
		monitor.last_error = None;
		self.save()
	}

	/// Inserts or updates a [`Task`], enforcing [`MAX_DELEGATION_DEPTH`] = 1.
	pub fn upsert_task(&mut self, task: Task) -> Result<(), CoordinatorError> {
		if task.delegation_depth > MAX_DELEGATION_DEPTH {
			return Err(CoordinatorError::DelegationDepthExceeded {
				depth: task.delegation_depth,
				max:   MAX_DELEGATION_DEPTH,
			});
		}
		self.state.tasks.insert(task.id.clone(), task);
		self.save()
	}

	/// Looks up a task by id.
	pub fn task(&self, id: &str) -> Option<&Task> {
		self.state.tasks.get(id)
	}

	/// Durable intent BEFORE spawn: persists a [`Run`] in [`RunOutcome::Running`]
	/// and registers its `provenance_id` on disk before any hidden worker or
	/// verb is launched.
	pub fn record_run_intent(&mut self, mut run: Run) -> Result<(), CoordinatorError> {
		if !self.state.tasks.contains_key(&run.task_id) {
			return Err(CoordinatorError::NotFound { entity: "task", id: run.task_id });
		}
		run.outcome = RunOutcome::Running;
		run.finished_at = None;
		let prov = run.provenance_id.clone();
		let task_id = run.task_id.clone();
		let started = run.started_at;
		self.state.runs.insert(run.run_id.clone(), run);
		if let Some(task) = self.state.tasks.get_mut(&task_id) {
			task.state = TaskState::Running;
			task.updated_at = started;
		}
		if !prov.trim().is_empty() && !self.state.provenance_ids.iter().any(|p| p == prov.trim()) {
			if self.state.provenance_ids.len() >= MAX_PROVENANCE_IDS {
				self.state.provenance_ids.pop_front();
			}
			self.state.provenance_ids.push_back(prov.trim().to_owned());
		}
		self.save()
	}

	/// Looks up a run by id.
	pub fn run(&self, run_id: &str) -> Option<&Run> {
		self.state.runs.get(run_id)
	}

	/// Settles a [`Run`] and updates its parent [`Task`], enforcing the
	/// no-fake-Done invariant (tasks with non-empty `done_criteria` require at
	/// least one passing [`Evidence`] item to complete).
	pub fn finish_run(
		&mut self,
		run_id: &str,
		outcome: RunOutcome,
		evidence: Vec<Evidence>,
		error: Option<String>,
		now: Timestamp,
	) -> Result<(), CoordinatorError> {
		let Some(task_id) = self.state.runs.get(run_id).map(|r| r.task_id.clone()) else {
			return Err(CoordinatorError::NotFound { entity: "run", id: run_id.to_owned() });
		};
		if outcome == RunOutcome::Completed
			&& let Some(task) = self.state.tasks.get(&task_id)
			&& !task.done_criteria.trim().is_empty()
		{
			let has_passing = evidence.iter().any(|e| e.passed)
				|| task.evidence.iter().any(|e| e.passed);
			if !has_passing {
				return Err(CoordinatorError::MissingVerificationEvidence { task_id });
			}
		}

		let run = self
			.state
			.runs
			.get_mut(run_id)
			.expect("run existence checked above");
		run.outcome = outcome;
		run.finished_at = Some(now);
		run.evidence.extend(evidence.iter().cloned());
		run.error = error;

		if let Some(task) = self.state.tasks.get_mut(&task_id) {
			task.evidence.extend(evidence);
			task.updated_at = now;
			task.state = match outcome {
				RunOutcome::Running => TaskState::Running,
				RunOutcome::Quiet => TaskState::Queued,
				RunOutcome::ProposalOpened => TaskState::WaitingForApproval,
				RunOutcome::Completed => TaskState::Completed,
				RunOutcome::Failed | RunOutcome::TimedOut => TaskState::Failed,
				RunOutcome::Cancelled => TaskState::Cancelled,
			};
		}
		self.save()
	}

	/// Opens or updates a [`Proposal`], strictly enforcing the closed
	/// [`CanonicalAction`] catalog (rejecting empty options, duplicates, or
	/// unknown/compound IDs), clamping `safe_for_g2_one_tap` and `is_destructive`
	/// to authoritative Rust values, populating [`VoiceBriefing`] when absent,
	/// and persisting atomically.
	pub fn open_proposal(&mut self, mut proposal: Proposal) -> Result<Proposal, CoordinatorError> {
		if proposal.options.is_empty() {
			return Err(CoordinatorError::InvalidProposalOptions {
				id:     proposal.id,
				detail: String::from("proposal must include at least one canonical option"),
			});
		}
		let mut seen = Vec::with_capacity(proposal.options.len());
		for opt in &mut proposal.options {
			let Some(canonical) = CanonicalAction::parse(&opt.id) else {
				return Err(CoordinatorError::InvalidProposalOptions {
					id:     proposal.id,
					detail: format!(
						"non-canonical or compound option id `{}` is forbidden",
						opt.id
					),
				});
			};
			if seen.contains(&canonical) {
				return Err(CoordinatorError::InvalidProposalOptions {
					id:     proposal.id,
					detail: format!("duplicate canonical option id `{}`", canonical.as_str()),
				});
			}
			seen.push(canonical);
			opt.id = canonical.as_str().to_owned();
			opt.safe_for_g2_one_tap = canonical.safe_for_g2_one_tap();
			opt.is_destructive = canonical.is_destructive();
		}
		if proposal.voice_briefing.is_none() {
			proposal.voice_briefing = Some(build_voice_briefing(&proposal));
		}
		if let Some(task_id) = &proposal.task_id
			&& let Some(task) = self.state.tasks.get_mut(task_id)
		{
			task.state = TaskState::WaitingForApproval;
			task.updated_at = proposal.created_at;
		}
		let stored = proposal.clone();
		self.state.proposals.insert(proposal.id.clone(), proposal);
		self.save()?;
		Ok(stored)
	}

	/// Looks up a proposal by id.
	pub fn proposal(&self, id: &str) -> Option<&Proposal> {
		self.state.proposals.get(id)
	}

	/// All currently pending proposals, ordered by severity (highest first)
	/// then creation time (newest first).
	pub fn pending_proposals(&self) -> Vec<Proposal> {
		let mut items: Vec<Proposal> = self
			.state
			.proposals
			.values()
			.filter(|p| p.status == ProposalStatus::Pending)
			.cloned()
			.collect();
		items.sort_by(|a, b| {
			b.severity
				.cmp(&a.severity)
				.then_with(|| b.created_at.cmp(&a.created_at))
				.then_with(|| a.id.cmp(&b.id))
		});
		items
	}

	/// Idempotently decides a [`Proposal`] by `(id, rev, action_id)`, verifying
	/// expiration and any attached [`ShaLock`] against `current_sha_check`.
	///
	/// - Duplicate identical `(id, rev, action_id)` returns
	///   [`DecisionOutcome::AlreadyApplied`] so multi-device confirmations
	///   (Desktop / Phone / G2 / Voice) converge cleanly.
	/// - Reject / dismiss / defer actions may proceed even if the underlying
	///   SHA has drifted; guarded mutating actions fail closed on missing,
	///   expired, or mismatched `ShaLock`.
	pub fn decide_proposal(
		&mut self,
		id: &str,
		rev: u64,
		action_id: &str,
		actor: &str,
		surface: &str,
		current_sha_check: Option<&ShaCheck>,
		now: Timestamp,
	) -> Result<DecisionOutcome, CoordinatorError> {
		let Some(proposal) = self.state.proposals.get_mut(id) else {
			return Err(CoordinatorError::NotFound { entity: "proposal", id: id.to_owned() });
		};

		// Idempotent replay of the exact same decision on the same revision.
		if proposal.status != ProposalStatus::Pending {
			if proposal.rev == rev
				&& proposal
					.decision
					.as_ref()
					.is_some_and(|d| d.action_id == action_id)
			{
				return Ok(DecisionOutcome::AlreadyApplied(proposal.clone()));
			}
			return Err(CoordinatorError::AlreadyDecided {
				id:     id.to_owned(),
				status: proposal.status,
			});
		}

		if proposal.rev != rev {
			return Err(CoordinatorError::RevisionMismatch {
				id:       id.to_owned(),
				expected: proposal.rev,
				got:      rev,
			});
		}

		if proposal.expires_at.is_some_and(|exp| now >= exp) {
			proposal.status = ProposalStatus::Expired;
			self.save()?;
			return Err(CoordinatorError::ProposalExpired { id: id.to_owned() });
		}

		if !proposal.options.iter().any(|opt| opt.id == action_id) {
			return Err(CoordinatorError::UnknownOption {
				id:        id.to_owned(),
				action_id: action_id.to_owned(),
			});
		}

		let next_status = classify_action_status(action_id);
		let needs_sha_lock = next_status == ProposalStatus::Approved;

		if needs_sha_lock && let Some(lock) = &proposal.sha_lock {
			if now >= lock.expires_at {
				return Err(CoordinatorError::ShaLockExpired { id: id.to_owned() });
			}
			if !lock.actor.is_empty() && lock.actor != actor {
				return Err(CoordinatorError::ShaLockMismatch {
					id:     id.to_owned(),
					detail: format!("actor `{actor}` != expected `{}`", lock.actor),
				});
			}
			if !lock.action.is_empty() && lock.action != action_id {
				return Err(CoordinatorError::ShaLockMismatch {
					id:     id.to_owned(),
					detail: format!("action `{action_id}` != locked `{}`", lock.action),
				});
			}
			let Some(check) = current_sha_check else {
				return Err(CoordinatorError::ShaLockMismatch {
					id:     id.to_owned(),
					detail: String::from("live ShaCheck is required to verify sha_lock"),
				});
			};
			if check.repo_identity != lock.repo_identity {
				return Err(CoordinatorError::ShaLockMismatch {
					id:     id.to_owned(),
					detail: format!(
						"repo_identity `{}` != locked `{}`",
						check.repo_identity, lock.repo_identity
					),
				});
			}
			if check.source_sha != lock.source_sha {
				return Err(CoordinatorError::ShaLockMismatch {
					id:     id.to_owned(),
					detail: format!("source_sha drifted ({} != {})", check.source_sha, lock.source_sha),
				});
			}
			if check.target_sha != lock.target_sha {
				return Err(CoordinatorError::ShaLockMismatch {
					id:     id.to_owned(),
					detail: format!("target_sha drifted ({} != {})", check.target_sha, lock.target_sha),
				});
			}
			if check.policy_rev != lock.policy_rev {
				return Err(CoordinatorError::ShaLockMismatch {
					id:     id.to_owned(),
					detail: format!(
						"policy_rev changed ({} != {})",
						check.policy_rev, lock.policy_rev
					),
				});
			}
		}

		proposal.status = next_status;
		proposal.decision = Some(ProposalDecision {
			action_id:  action_id.to_owned(),
			actor:      actor.to_owned(),
			decided_at: now,
			surface:    surface.to_owned(),
		});
		let decided = proposal.clone();
		self.save()?;
		Ok(DecisionOutcome::Applied(decided))
	}

	/// Appends a chronological [`AuditEntry`] and persists atomically.
	pub fn append_audit(&mut self, entry: AuditEntry) -> Result<(), CoordinatorError> {
		if self.state.audit.len() >= MAX_AUDIT_ENTRIES {
			self.state.audit.pop_front();
		}
		self.state.audit.push_back(entry);
		self.save()
	}

	/// Builds a complete [`SwarmSnapshot`] for the unified `CarlyView` UI.
	pub fn snapshot(&self, now: Timestamp) -> SwarmSnapshot {
		let today = utc_date(now);
		let used = if self.state.helium_budget.day == Some(today) {
			self.state.helium_budget.turns_used
		} else {
			0
		};
		let monitors: Vec<Monitor> = self.state.monitors.values().cloned().collect();
		let active_monitors = monitors.iter().filter(|m| m.is_active(now)).count();
		let enabled_monitors = monitors.iter().filter(|m| m.enabled).count();
		let tasks: Vec<Task> = self
			.state
			.tasks
			.values()
			.filter(|t| !t.state.is_terminal())
			.cloned()
			.collect();
		let active_runs: Vec<Run> = self
			.state
			.runs
			.values()
			.filter(|r| r.outcome.is_active())
			.cloned()
			.collect();
		let recent_audit: Vec<AuditEntry> = self.state.audit.iter().rev().cloned().collect();
		let today_audit: Vec<AuditEntry> = recent_audit
			.iter()
			.filter(|entry| utc_date(entry.timestamp) == today)
			.cloned()
			.collect();

		SwarmSnapshot {
			host_id:                 self.state.host_id.clone(),
			kill_switch:             self.state.kill_switch.clone(),
			quota:                   self.quota_state(now),
			daily_helium_turns_used: used,
			daily_helium_turn_limit: self.state.helium_budget.daily_limit,
			pending_proposals:       self.pending_proposals(),
			active_monitors,
			enabled_monitors,
			active_workers:          active_runs.len(),
			active_tasks:            tasks.len(),
			monitors,
			tasks,
			active_runs,
			today_audit,
			recent_audit,
		}
	}
}

fn classify_action_status(action_id: &str) -> ProposalStatus {
	let lower = action_id.trim().to_ascii_lowercase();
	if matches!(lower.as_str(), "reject" | "dismiss" | "cancel" | "decline" | "ignore")
		|| lower.starts_with("reject_")
	{
		ProposalStatus::Rejected
	} else if matches!(lower.as_str(), "defer" | "later" | "snooze") || lower.starts_with("defer_") {
		ProposalStatus::Deferred
	} else {
		ProposalStatus::Approved
	}
}

fn utc_date(ts: Timestamp) -> Date {
	ts.to_zoned(jiff::tz::TimeZone::UTC).date()
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::policy::QuotaStatus;

	fn ts(s: &str) -> Timestamp {
		s.parse().unwrap()
	}

	fn sample_proposal(now: Timestamp) -> Proposal {
		Proposal {
			id:               String::from("prop-1"),
			task_id:          None,
			rev:              1,
			host_id:          HostId::local(),
			execution_target: ExecutionTarget::LocalDaemon,
			optional_pane:    None,
			severity:         ProposalSeverity::ActionNeeded,
			title:            String::from("Интегрировать ветку feat-g2 в main"),
			summary:          String::from("Найдены 2 неслитых файла в worktree"),
			why:              String::from("Агент завершил сессию в личном репо"),
			what_happened:    String::from("В worktree есть грязный файл src/hud.rs"),
			options:          vec![
				ProposalOption {
					id:                  String::from("open_diff"),
					label:               String::from("Открыть diff на десктопе"),
					safe_for_g2_one_tap: false,
					is_destructive:      false,
				},
				ProposalOption {
					id:                  String::from("defer"),
					label:               String::from("Отложить на позже"),
					safe_for_g2_one_tap: true,
					is_destructive:      false,
				},
			],
			sha_lock:         Some(ShaLock {
				actor:         String::from("owner"),
				repo_identity: String::from("/home/q/dev/qol/tern/.git"),
				source_sha:    String::from("aaaa1111"),
				target_sha:    String::from("bbbb2222"),
				action:        String::from("open_diff"),
				policy_rev:    3,
				expires_at:    now.checked_add(SignedDuration::from_hours(1)).unwrap(),
			}),
			status:           ProposalStatus::Pending,
			decision:         None,
			created_at:       now,
			expires_at:       Some(now.checked_add(SignedDuration::from_hours(2)).unwrap()),
			voice_briefing:   None,
		}
	}

	#[test]
	fn voice_briefing_formats_crisp_zero_fluff_russian_report() {
		let now = ts("2027-01-02T12:00:00Z");
		let prop = sample_proposal(now);
		let briefing = build_voice_briefing(&prop);
		let lower = briefing.spoken_script.to_lowercase();
		assert!(briefing.spoken_script.contains("Открыть diff на десктопе или отложить на позже?"));
		assert!(!lower.contains("вариант а"), "must not use IVR phrasing: {}", briefing.spoken_script);
		assert!(!lower.contains("вариант б"), "must not use IVR phrasing: {}", briefing.spoken_script);
		assert!(!lower.contains("как поступим"), "must not use IVR phrasing: {}", briefing.spoken_script);
		assert!(!briefing.spoken_script.contains('\n'));
		let purpose = prop.voice_purpose();
		assert!(matches!(
			purpose,
			VoicePurpose::ProposalBriefing { ref proposal_id, revision: 1, .. }
			if proposal_id == "prop-1"
		));
	}

	#[test]
	fn canonical_action_catalog_rejects_compound_ids_and_enforces_g2_safety() {
		assert_eq!(CanonicalAction::parse("open_diff"), Some(CanonicalAction::OpenDiff));
		assert_eq!(CanonicalAction::parse("defer"), Some(CanonicalAction::Defer));
		assert_eq!(
			CanonicalAction::parse("restart_local_ui_and_daemon"),
			Some(CanonicalAction::RestartLocalUiAndDaemon)
		);
		assert_eq!(CanonicalAction::parse("defer_or_archive"), None);
		assert_eq!(CanonicalAction::parse("manual_rebase"), None);
		assert_eq!(CanonicalAction::parse("restart_all"), None);

		assert!(!CanonicalAction::OpenDiff.safe_for_g2_one_tap());
		assert!(!CanonicalAction::RestartLocalUiAndDaemon.safe_for_g2_one_tap());
		assert!(!CanonicalAction::RestartFullIncludingRemote.safe_for_g2_one_tap());
		assert!(CanonicalAction::Defer.safe_for_g2_one_tap());
		assert!(CanonicalAction::OpenReflection.safe_for_g2_one_tap());
		assert!(CanonicalAction::SpawnAstraDraft.safe_for_g2_one_tap());

		// SwarmBoard::open_proposal authoritatively clamps canonical safety flags
		// and strictly rejects empty, duplicate, or non-canonical/compound IDs.
		let now = ts("2027-01-02T12:00:00Z");
		let mut board = SwarmBoard::in_memory(HostId::local());
		let mut prop = sample_proposal(now);
		prop.options = vec![ProposalOption {
			id:                  String::from("open_diff"),
			label:               String::from("Открыть сравнение"),
			safe_for_g2_one_tap: true, // LLM tried to escalate!
			is_destructive:      false,
		}];
		let stored = board.open_proposal(prop).unwrap();
		assert!(!stored.options[0].safe_for_g2_one_tap);

		let mut empty_prop = sample_proposal(now);
		empty_prop.options.clear();
		assert!(matches!(
			board.open_proposal(empty_prop),
			Err(CoordinatorError::InvalidProposalOptions { .. })
		));

		let mut bad_prop = sample_proposal(now);
		bad_prop.options = vec![ProposalOption {
			id:                  String::from("defer_or_archive"),
			label:               String::from("Compound"),
			safe_for_g2_one_tap: true,
			is_destructive:      false,
		}];
		assert!(matches!(
			board.open_proposal(bad_prop),
			Err(CoordinatorError::InvalidProposalOptions { .. })
		));

		let mut dup_prop = sample_proposal(now);
		dup_prop.options = vec![
			CanonicalAction::Defer.option("Отложить"),
			CanonicalAction::Defer.option("Позже"),
		];
		assert!(matches!(
			board.open_proposal(dup_prop),
			Err(CoordinatorError::InvalidProposalOptions { .. })
		));
	}

	#[test]
	fn sha_lock_enforces_expiry_drift_and_idempotent_decisions() {
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path().join("board.json");
		let now = ts("2027-01-02T12:00:00Z");
		let mut board = SwarmBoard::load(&path, HostId::local()).unwrap();
		let opened = board.open_proposal(sample_proposal(now)).unwrap();
		assert!(opened.voice_briefing.is_some());

		let wrong_sha = ShaCheck {
			repo_identity: String::from("/home/q/dev/qol/tern/.git"),
			source_sha:    String::from("drifted999"),
			target_sha:    String::from("bbbb2222"),
			policy_rev:    3,
		};
		let err = board
			.decide_proposal("prop-1", 1, "open_diff", "owner", "g2", Some(&wrong_sha), now)
			.unwrap_err();
		assert!(matches!(err, CoordinatorError::ShaLockMismatch { .. }));

		// Expired ShaLock fails closed.
		let after_lock = now.checked_add(SignedDuration::from_mins(61)).unwrap();
		let right_sha = ShaCheck {
			repo_identity: String::from("/home/q/dev/qol/tern/.git"),
			source_sha:    String::from("aaaa1111"),
			target_sha:    String::from("bbbb2222"),
			policy_rev:    3,
		};
		let err = board
			.decide_proposal("prop-1", 1, "open_diff", "owner", "phone", Some(&right_sha), after_lock)
			.unwrap_err();
		assert!(matches!(err, CoordinatorError::ShaLockExpired { .. }));

		// Valid decision before expiry succeeds and persists.
		let outcome = board
			.decide_proposal("prop-1", 1, "open_diff", "owner", "desktop", Some(&right_sha), now)
			.unwrap();
		assert!(matches!(outcome, DecisionOutcome::Applied(ref p) if p.status == ProposalStatus::Approved));

		// Reload from disk and replay exact same (id, rev, action) -> idempotent AlreadyApplied.
		let mut reloaded = SwarmBoard::load(&path, HostId::local()).unwrap();
		let replay = reloaded
			.decide_proposal("prop-1", 1, "open_diff", "owner", "phone", Some(&right_sha), now)
			.unwrap();
		assert!(matches!(replay, DecisionOutcome::AlreadyApplied(_)));

		// Conflicting action on already-decided proposal -> AlreadyDecided error.
		let conflict = reloaded
			.decide_proposal("prop-1", 1, "defer", "owner", "g2", None, now)
			.unwrap_err();
		assert!(matches!(conflict, CoordinatorError::AlreadyDecided { .. }));
	}

	#[test]
	fn provenance_dedup_kill_switch_cooldown_and_three_failure_auto_pause() {
		let now = ts("2027-01-02T12:00:00Z");
		let mut board = SwarmBoard::in_memory(HostId::new("vps-root-1"));

		// Register monitor with 15m cooldown.
		board
			.upsert_monitor(Monitor {
				id:                   String::from("mon-wt"),
				host_id:              HostId::new("vps-root-1"),
				execution_target:     ExecutionTarget::RemoteDaemon(String::from("vps-root-1")),
				kind:                 MonitorKind::WorktreeDrift,
				title:                String::from("Worktree drift"),
				scope_tier:           ScopeTier::Tier1PersonalAuto,
				cooldown:             SignedDuration::from_mins(15),
				ttl:                  None,
				created_at:           now,
				enabled:              true,
				consecutive_failures: 0,
				auto_paused:          false,
				last_fired_at:        None,
				last_success_at:      None,
				last_error:           None,
				cursor:               Value::Null,
			})
			.unwrap();

		assert!(board.can_fire_monitor("mon-wt", now));
		board.record_monitor_success("mon-wt", now).unwrap();
		// Cooldown prevents immediate re-fire.
		assert!(!board.can_fire_monitor("mon-wt", now.checked_add(SignedDuration::from_mins(5)).unwrap()));
		assert!(board.can_fire_monitor("mon-wt", now.checked_add(SignedDuration::from_mins(15)).unwrap()));

		// 3 consecutive failures auto-pause the monitor.
		let t1 = now.checked_add(SignedDuration::from_mins(16)).unwrap();
		let t2 = now.checked_add(SignedDuration::from_mins(32)).unwrap();
		let t3 = now.checked_add(SignedDuration::from_mins(48)).unwrap();
		assert!(!board.record_monitor_failure("mon-wt", "e1".into(), t1).unwrap());
		assert!(!board.record_monitor_failure("mon-wt", "e2".into(), t2).unwrap());
		assert!(board.record_monitor_failure("mon-wt", "e3".into(), t3).unwrap());
		assert!(!board.can_fire_monitor("mon-wt", t3.checked_add(SignedDuration::from_hours(1)).unwrap()));

		// Resume clears auto-pause.
		board.resume_monitor("mon-wt").unwrap();
		assert!(board.can_fire_monitor("mon-wt", t3.checked_add(SignedDuration::from_hours(1)).unwrap()));

		// Kill-switch blocks monitors AND Helium turns immediately.
		board
			.set_kill_switch(true, Some(String::from("owner paused")), now)
			.unwrap();
		assert!(!board.can_fire_monitor("mon-wt", t3.checked_add(SignedDuration::from_hours(1)).unwrap()));
		assert!(matches!(board.can_run_helium_turn(now), Err(CoordinatorError::KillSwitchPaused(_))));
		board.set_kill_switch(false, None, now).unwrap();

		// Durable intent before spawn registers provenance_id and suppresses self-waking.
		board
			.upsert_task(Task {
				id:               String::from("task-1"),
				parent_id:        None,
				monitor_id:       Some(String::from("mon-wt")),
				host_id:          HostId::new("vps-root-1"),
				execution_target: ExecutionTarget::LocalDaemon,
				scope_tier:       ScopeTier::Tier1PersonalAuto,
				title:            String::from("Verify repo"),
				done_criteria:    String::from("tests pass"),
				state:            TaskState::Queued,
				delegation_depth: 0,
				provenance_id:    String::from("carly:run:42"),
				created_at:       now,
				updated_at:       now,
				evidence:         Vec::new(),
			})
			.unwrap();
		board
			.record_run_intent(Run {
				run_id:           String::from("run-42"),
				task_id:          String::from("task-1"),
				host_id:          HostId::new("vps-root-1"),
				execution_target: ExecutionTarget::LocalDaemon,
				owner_pane:       Some(99),
				provenance_id:    String::from("carly:run:42"),
				causation_id:     None,
				started_at:       now,
				finished_at:      None,
				outcome:          RunOutcome::Running,
				evidence:         Vec::new(),
				error:            None,
			})
			.unwrap();
		assert!(board.is_self_provenance("carly:run:42"));
		assert!(board.should_suppress_event(Some("carly:run:42")));
		assert!(!board.should_suppress_event(Some("user:pane:1")));

		// No fake Done without passing evidence.
		let fake = board
			.finish_run("run-42", RunOutcome::Completed, Vec::new(), None, now)
			.unwrap_err();
		assert!(matches!(fake, CoordinatorError::MissingVerificationEvidence { .. }));

		// Passing evidence allows completion.
		board
			.finish_run(
				"run-42",
				RunOutcome::Completed,
				vec![Evidence {
					tool:        String::from("verify_worktree"),
					summary:     String::from("clean"),
					sha:         Some(String::from("abc123")),
					passed:      true,
					recorded_at: now,
				}],
				None,
				now,
			)
			.unwrap();
		assert_eq!(board.task("task-1").unwrap().state, TaskState::Completed);

		// Snapshot reflects QuotaSaver & audit timeline.
		let snap_quota = QuotaSnapshot {
			agy_remaining_fraction: 0.16,
			agy_reset_at:           now.checked_add(SignedDuration::from_hours(60)).unwrap(),
			cdx_remaining_fraction: Some(0.32),
			captured_at:            now,
			account_label:          None,
		};
		board.update_quota(Some(snap_quota), now).unwrap();
		assert!(matches!(board.can_run_helium_turn(now), Err(CoordinatorError::QuotaSaverActive(_))));
		let view = board.snapshot(now);
		assert_eq!(view.quota.status, QuotaStatus::QuotaSaver);
		assert!(view.quota.allow_fallback_to_codex);
	}
}
