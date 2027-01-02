//! Daemon-side Proactive Carly Coordinator & L0/L1/L2 Engine.
//!
//! Owns the host-agnostic [`tern_carly::coordinator::SwarmBoard`] atomically
//! persisted in the daemon's state directory, reconciled on boot and across
//! `Handoff`.
//!
//! Architecture invariants:
//! - **Never blocks the daemon loop:** all git probes, HTTP quota polls,
//!   `tern-learn` JSONL scans, release/systemd checks, Tier 1 autopilot verbs,
//!   and L1 Helium Supervisor triage run on bounded worker threads and return
//!   results via [`Note::CarlyTask`].
//! - **Zero-LLM L0 watchers:** quiet polls cost zero tokens; L1 Helium wakes
//!   only on meaningful state deltas and strictly obeys Kill-Switch, daily
//!   budget, `QuotaSaver`, and `provenance_id` anti-self-waking dedup.
//! - **Durable intent before spawn:** L2 hidden worker PTYs in
//!   [`CARLY_HIDDEN_WINDOW`] with explicit [`PaneOwner::Carly`] always persist
//!   a `Run` record on disk BEFORE spawning any process.
//! - **Takeover safety:** promoting a hidden worker moves the existing live PTY
//!   into a visible tab (never duplicates it) and immediately revokes Carly's
//!   automatic send rights.

use std::{
	collections::{HashMap, HashSet},
	path::{Path, PathBuf},
	process::Command,
	sync::Arc,
	time::{Duration, Instant},
};

use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};
use tern_carly::{
	autopilot::{
		self, ActivePaneInfo, BranchProvenance, DEFAULT_PRUNE_MIN_AGE, DEFAULT_RECENT_MTIME_VETO,
		IntegrateRequest, IntegrationOutcome, PruneOutcome, PruneWorktreeRequest, VerifyOptions,
		WorktreeReport,
	},
	coordinator::{
		AuditEntry, CoordinatorError, DecisionOutcome, Evidence, ExecutionTarget, HostId,
		KillSwitch, Monitor, MonitorKind, Proposal, ProposalOption, ProposalSeverity,
		ProposalStatus, Run, RunOutcome, ShaCheck, ShaLock, SwarmBoard, Task, TaskState,
		VoicePurpose,
	},
	policy::{
		DEFAULT_QUOTA_DASHBOARD_URL, QuotaSnapshot, ScopeTier, WorkRepoClassifier,
		fetch_dashboard_quota, repo_identity,
	},
	supervisor::{
		OmpSupervisorBackend, OmpSupervisorConfig, SupervisorBackend, SupervisorDecision,
		SupervisorRequest, parse_supervisor_decision, validate_decision_for_request,
	},
};

use super::{
	CARLY_HIDDEN_WINDOW, ClientKind, Daemon, Note, Pane, PaneOwner, Reply, Spawn,
	attention::AttentionEventKind, framed,
};
use crate::{
	attention::AttentionState,
	daemon::{
		omp::{CarlyBoardReply, CarlyBoardRequest},
		wire,
	},
};

/// Dedicated pane ID base for daemon-spawned Carly L2 workers so they never
/// collide with window-allocated ID blocks (`1 << 32` multiples).
const CARLY_PANE_ID_BASE: u64 = 1_u64 << 62;

/// Bounded L0 polling intervals (zero LLM tokens).
const QUOTA_POLL_EVERY: Duration = Duration::from_secs(60);
const LEARN_POLL_EVERY: Duration = Duration::from_secs(60);
const RELEASE_POLL_EVERY: Duration = Duration::from_secs(300);
const WORKTREE_POLL_EVERY: Duration = Duration::from_secs(30 * 60);
const PRUNE_POLL_EVERY: Duration = Duration::from_secs(15 * 60);

/// Hold finished `Учёба` Proposals until the `Учёба` pane has been idle for
/// at least 3 minutes so proactive cards never interrupt active study.
pub(super) const LEARN_IDLE_HOLD: Duration = Duration::from_secs(3 * 60);

/// Per-node cooldown (24 hours) for `tern-learn` friction triggers.
const LEARN_NODE_COOLDOWN_SECS: i64 = 24 * 3600;

/// A `tern-learn` Proposal held until the learner's `Учёба` pane is `Idle >= 3m`.
#[derive(Clone, Debug)]
struct HeldLearnProposal {
	node_id:  String,
	proposal: Proposal,
}

/// Exact worktree path and target branch associated with a `ShaLock`-guarded
/// proposal so live `ShaCheck` probes the exact linked worktree and fails
/// closed if the target branch ref is missing.
#[derive(Clone, Debug)]
struct ShaLockTarget {
	worktree_path: PathBuf,
	target_branch: String,
}

/// An integrated personal linked worktree queued for deferred 6h pruning.
#[derive(Clone, Debug)]
struct DeferredPrune {
	repo_root:     PathBuf,
	worktree_path: PathBuf,
	target_branch: String,
	archive_ref:   String,
	integrated_at: Timestamp,
}

/// Async result posted from short-lived Carly worker threads back to the
/// single-threaded daemon event loop via [`Note::CarlyTask`].
pub(super) enum CarlyTaskNote {
	QuotaPolled(Result<Option<QuotaSnapshot>, String>),
	LearnFrictionScanned(Result<tern_learn::friction::FrictionReport, String>),
	ReleaseDriftScanned(ReleaseDriftReport),
	WorktreeProbed(WorktreeProbeResult),
	AutopilotIntegrated {
		task_id:       String,
		run_id:        String,
		repo_root:     PathBuf,
		worktree_path: PathBuf,
		outcome:       Result<IntegrationOutcome, String>,
	},
	WorktreePruned {
		worktree_path: PathBuf,
		outcome:       Result<PruneOutcome, String>,
	},
	SupervisorTriaged {
		request: SupervisorRequest,
		result:  Result<SupervisorDecision, String>,
	},
	ProposalShaChecked {
		from:        u64,
		req_id:      u64,
		proposal_id: String,
		revision:    u64,
		action_id:   String,
		actor:       String,
		surface:     String,
		result:      Result<ShaCheck, String>,
	},
}

/// Snapshot of `release.json` vs `/proc/<pid>/exe` (`gui / daemon / remote`)
/// and optional Android APK JSON feed.
#[derive(Clone, Debug, Default)]
pub(super) struct ReleaseDriftReport {
	pub(super) expected_sha:      Option<String>,
	pub(super) gui_stale:         bool,
	pub(super) daemon_stale:      bool,
	pub(super) remote_stale:      bool,
	pub(super) guarded_run_busy:  bool,
	pub(super) android_new_ver:   Option<String>,
	pub(super) android_feed_note: Option<String>,
}

/// Output of a non-blocking L0 `WorktreeDrift` probe.
#[derive(Clone, Debug)]
pub(super) struct WorktreeProbeResult {
	pub(super) path:           PathBuf,
	pub(super) trigger:        String,
	pub(super) provenance_id:  String,
	pub(super) classification: tern_carly::policy::Classification,
	pub(super) report:         Result<WorktreeReport, String>,
	pub(super) provenance:     Option<BranchProvenance>,
}

struct SupervisorJob {
	request: SupervisorRequest,
}

/// Daemon-owned Proactive Carly coordinator runtime.
pub(super) struct CarlyTasks {
	pub(super) board:          SwarmBoard,
	host_id:                   HostId,
	policy_rev:                u64,
	attention_cursors:         HashMap<u64, u64>,
	held_learn_proposals:      Vec<HeldLearnProposal>,
	deferred_prunes:           Vec<DeferredPrune>,
	tracked_provenance:        HashMap<PathBuf, BranchProvenance>,
	sha_lock_targets:          HashMap<String, ShaLockTarget>,
	next_carly_pane_id:        u64,
	next_seq:                  u64,
	last_quota_poll:           Option<Instant>,
	last_learn_poll:           Option<Instant>,
	last_release_poll:         Option<Instant>,
	last_worktree_poll:        Option<Instant>,
	last_prune_poll:           Option<Instant>,
	quota_in_flight:           bool,
	learn_in_flight:           bool,
	release_in_flight:         bool,
	worktree_in_flight:        bool,
	prune_in_flight:           bool,
	supervisor_tx:             Option<flume::Sender<SupervisorJob>>,
	last_release_proposal_key: Option<String>,
	last_android_proposal_ver: Option<String>,
	seen_swarm_panes:          HashSet<u64>,
	/// Whether background L0 polling timers are enabled (always `true` for a
	/// persistent daemon, `false` for bare in-memory test daemons unless
	/// explicitly seeded).
	background_polling:        bool,
}

impl CarlyTasks {
	/// Initializes the daemon's Proactive Carly Swarm Board.
	///
	/// When `board_path` is `Some`, loads or creates the atomic on-disk board
	/// and seeds default zero-token L0 monitors. When `None` (in-process /
	/// unit test daemon), starts with a clean in-memory board so existing
	/// daemon tests keep their exact idle behavior until a monitor or run is
	/// explicitly added.
	pub(super) fn new(board_path: Option<PathBuf>) -> Self {
		let host_id = HostId::new(crate::daemon::identity::hostname());
		let background_polling = board_path.is_some();
		let board = match board_path {
			Some(ref path) => SwarmBoard::load(path, host_id.clone()).unwrap_or_else(|error| {
				tracing::warn!(path = %path.display(), %error, "cannot load Carly SwarmBoard; starting fresh");
				SwarmBoard::in_memory(host_id.clone())
			}),
			None => SwarmBoard::in_memory(host_id.clone()),
		};
		let mut tasks = Self {
			board,
			host_id,
			policy_rev: 1,
			attention_cursors: HashMap::new(),
			held_learn_proposals: Vec::new(),
			deferred_prunes: Vec::new(),
			tracked_provenance: HashMap::new(),
			sha_lock_targets: HashMap::new(),
			next_carly_pane_id: CARLY_PANE_ID_BASE,
			next_seq: 1,
			last_quota_poll: None,
			last_learn_poll: None,
			last_release_poll: None,
			last_worktree_poll: None,
			last_prune_poll: None,
			quota_in_flight: false,
			learn_in_flight: false,
			release_in_flight: false,
			worktree_in_flight: false,
			prune_in_flight: false,
			supervisor_tx: None,
			last_release_proposal_key: None,
			last_android_proposal_ver: None,
			seen_swarm_panes: HashSet::new(),
			background_polling,
		};
		if background_polling {
			tasks.seed_default_monitors();
		}
		tasks
	}

	/// Seeds the standard zero-token L0 daemon monitors if not already present.
	pub(super) fn seed_default_monitors(&mut self) {
		let now = Timestamp::now();
		let defaults = [
			(
				"mon-attention",
				MonitorKind::AgentSession,
				"Наблюдение за сессиями и /swarm",
				ScopeTier::Tier0WorkReadOnly,
				SignedDuration::from_secs(0),
			),
			(
				"mon-worktree",
				MonitorKind::WorktreeDrift,
				"Worktree Guardian (личные и рабочие репы)",
				ScopeTier::Tier1PersonalAuto,
				SignedDuration::from_mins(15),
			),
			(
				"mon-learn",
				MonitorKind::TernLearnFriction,
				"Наблюдение за трением в Учёбе (read-only JSONL)",
				ScopeTier::Tier1PersonalAuto,
				SignedDuration::from_mins(5),
			),
			(
				"mon-release",
				MonitorKind::ReleaseDrift,
				"Контроль сборок Tern (gui / daemon / remote + Android)",
				ScopeTier::Tier1PersonalAuto,
				SignedDuration::from_mins(15),
			),
		];
		for (id, kind, title, scope_tier, cooldown) in defaults {
			if self.board.monitor(id).is_none() {
				let _ = self.board.upsert_monitor(Monitor {
					id:                   id.to_owned(),
					host_id:              self.host_id.clone(),
					execution_target:     ExecutionTarget::LocalDaemon,
					kind,
					title:                title.to_owned(),
					scope_tier,
					cooldown,
					ttl:                  None,
					created_at:           now,
					enabled:              true,
					consecutive_failures: 0,
					auto_paused:          false,
					last_fired_at:        None,
					last_success_at:      None,
					last_error:           None,
					cursor:               Value::Object(serde_json::Map::new()),
				});
			}
		}
	}

	/// Returns `true` when active daemon-owned Carly monitors or in-flight
	/// runs must keep the daemon alive even after all GUI windows close
	/// ([`Daemon::idled_out`]).
	pub(super) fn keeps_daemon_alive(&self) -> bool {
		if self.board.is_paused() {
			return false;
		}
		let snap = self.board.snapshot(Timestamp::now());
		snap.active_monitors > 0 || snap.active_workers > 0
	}

	/// Reconciles active Swarm Board `Run` records against live daemon panes
	/// on boot and after `Handoff::take_over`.
	///
	/// - A live hidden worker pane matching an active `Run` stays attached
	///   seamlessly across `Handoff` (no duplicate respawn).
	/// - A vanished or exited worker pane settles its `Run` as `Failed` and
	///   opens an owner-facing `Proposal` so hidden worker crashes never vanish.
	pub(super) fn reconcile_with_panes(&mut self, panes: &std::collections::BTreeMap<u64, Pane>) -> bool {
		let now = Timestamp::now();
		let snap = self.board.snapshot(now);
		let mut changed = false;

		// Advance next_carly_pane_id past any surviving Carly pane.
		for &pane_id in panes.keys() {
			if pane_id >= CARLY_PANE_ID_BASE {
				self.next_carly_pane_id = self.next_carly_pane_id.max(pane_id.saturating_add(1));
			}
		}

		for run in snap.active_runs {
			let Some(owner_pane) = run.owner_pane else {
				continue;
			};
			match panes.get(&owner_pane) {
				Some(pane) if pane.exited.is_none() => {
					// Still alive after boot/Handoff! Ensure explicit ownership matches.
					tracing::debug!(
						run_id = %run.run_id,
						pane = owner_pane,
						"reconciled surviving Carly worker pane across Handoff"
					);
				},
				maybe_pane => {
					let exit_detail = maybe_pane
						.and_then(|p| p.exited)
						.map_or_else(
							|| String::from("Скрытая панель воркера исчезла до завершения задачи"),
							|code| format!("Скрытый воркер завершился с кодом {code} без подтверждения"),
						);
					let _ = self.board.finish_run(
						&run.run_id,
						RunOutcome::Failed,
						Vec::new(),
						Some(exit_detail.clone()),
						now,
					);
					let prop_id = self.next_id("prop-worker-lost");
					let _ = self.board.open_proposal(Proposal {
						id:               prop_id.clone(),
						task_id:          Some(run.task_id.clone()),
						rev:              1,
						host_id:          self.host_id.clone(),
						execution_target: ExecutionTarget::LocalDaemon,
						optional_pane:    maybe_pane.map(|_| owner_pane),
						severity:         ProposalSeverity::Urgent,
						title:            format!("Скрытый воркер {} остановился", run.task_id),
						summary:          exit_detail.clone(),
						why:              String::from("Сверка Swarm Board после рестарта/Handoff"),
						what_happened:    exit_detail,
						options:          vec![
							ProposalOption {
								id:                  String::from("promote_worker"),
								label:               String::from("Открыть панель"),
								safe_for_g2_one_tap: false,
								is_destructive:      false,
							},
							ProposalOption {
								id:                  String::from("defer"),
								label:               String::from("Отложить"),
								safe_for_g2_one_tap: true,
								is_destructive:      false,
							},
						],
						sha_lock:         None,
						status:           ProposalStatus::Pending,
						decision:         None,
						created_at:       now,
						expires_at:       now.checked_add(SignedDuration::from_hours(24)).ok(),
						voice_briefing:   None,
					});
					let audit_id = self.next_id("audit-reconcile");
					let _ = self.board.append_audit(AuditEntry {
						id:             audit_id,
						timestamp:      now,
						host_id:        self.host_id.clone(),
						trigger:        String::from("handoff_reconcile"),
						facts_observed: vec![format!("run_id={}", run.run_id), format!("pane={owner_pane}")],
						decision:       String::from("open_proposal"),
						outcome:        String::from("orphaned_worker_reported"),
						provenance_id:  run.provenance_id.clone(),
						proposal_id:    Some(prop_id),
						quiet_digest:   false,
					});
					changed = true;
				},
			}
		}
		changed
	}

	/// Allocates a unique monotonic identifier with `prefix`.
	pub(super) fn next_id(&mut self, prefix: &str) -> String {
		let seq = self.next_seq;
		self.next_seq = self.next_seq.saturating_add(1);
		format!("{prefix}-{}-{seq}", Timestamp::now().as_second())
	}

	/// Allocates the next daemon-owned Carly hidden pane ID.
	pub(super) fn alloc_pane_id(&mut self) -> u64 {
		let id = self.next_carly_pane_id;
		self.next_carly_pane_id = self.next_carly_pane_id.saturating_add(1);
		id
	}

	/// Registers confirmed [`BranchProvenance`] for `worktree_path` so Tier 1
	/// Personal Autopilot knows a clean branch belongs to a verified completed
	/// task (`clean != ready`).
	#[allow(dead_code, reason = "used by future daemon provenance hooks and tests")]
	pub(super) fn register_branch_provenance(
		&mut self,
		worktree_path: PathBuf,
		provenance: BranchProvenance,
	) {
		if let Ok(canon) = std::fs::canonicalize(&worktree_path) {
			self.tracked_provenance.insert(canon, provenance);
		} else {
			self.tracked_provenance.insert(worktree_path, provenance);
		}
	}

	/// Resolves a [`VoicePurpose::ProposalBriefing`] for `(proposal_id, revision)`
	/// against the live Swarm Board so Gemini Live always speaks sanitized,
	/// authoritative Russian briefing text.
	pub(super) fn resolve_voice_briefing(
		&self,
		proposal_id: &str,
		revision: u64,
		fallback_script: &str,
	) -> Result<VoicePurpose, String> {
		if let Some(proposal) = self.board.proposal(proposal_id) {
			if proposal.rev != revision && revision != 0 {
				return Err(format!(
					"Proposal `{proposal_id}` revision changed (expected {}, got {revision})",
					proposal.rev
				));
			}
			return Ok(proposal.voice_purpose());
		}
		if !fallback_script.trim().is_empty() {
			return Ok(VoicePurpose::ProposalBriefing {
				proposal_id: proposal_id.to_owned(),
				revision,
				script:      fallback_script.to_owned(),
			});
		}
		Err(format!("Proposal `{proposal_id}` not found on Swarm Board"))
	}

	/// Checks whether any `Учёба` / `tern learn` pane is currently active or
	/// idle for less than [`LEARN_IDLE_HOLD`] (3 minutes).
	fn is_learn_pane_active(&self, panes: &std::collections::BTreeMap<u64, Pane>, now: Instant) -> bool {
		for pane in panes.values() {
			if pane.shadow.is_some() || pane.exited.is_some() || pane.is_hidden_carly_worker() {
				continue;
			}
			if !is_learn_pane(pane) {
				continue;
			}
			if matches!(pane.attention.state(), AttentionState::Working | AttentionState::Waiting) {
				return true;
			}
			if now.saturating_duration_since(pane.attention.since()) < LEARN_IDLE_HOLD {
				return true;
			}
			if now.saturating_duration_since(pane.last_input_at) < LEARN_IDLE_HOLD {
				return true;
			}
		}
		false
	}
}

/// Heuristic identifying an owner's active `Учёба` (`tern-learn`) pane so
/// finished `Учёба` proposals are held until `Idle >= 3m`.
fn is_learn_pane(pane: &Pane) -> bool {
	let label = pane.label().to_ascii_lowercase();
	let title_raw = pane.label();
	let program = pane.program.to_ascii_lowercase();
	let cmd = pane
		.running
		.as_ref()
		.map(|(line, _)| line.to_ascii_lowercase())
		.unwrap_or_default();
	let cwd = pane.dir().to_string_lossy().to_ascii_lowercase();
	title_raw.contains("Учёба")
		|| title_raw.contains("учёба")
		|| label.contains("tern learn")
		|| label.contains("tern-learn")
		|| program.contains("tern-learn")
		|| cmd.contains("tern learn")
		|| cwd.contains("/learn")
}

/// Heuristic identifying a pane running an active `/swarm` session.
fn is_swarm_pane(pane: &Pane) -> bool {
	let title = pane.label();
	title.contains("Swarm") || title.contains("/swarm")
}

/// Captures live daemon panes as [`ActivePaneInfo`] for active-session
/// collision detection in [`autopilot::verify_worktree`].
fn snapshot_active_panes(daemon: &Daemon) -> Vec<ActivePaneInfo> {
	let focused_client = daemon.windows.focused;
	let shown_by_focused: HashSet<u64> = focused_client
		.and_then(|id| daemon.clients.get(&id))
		.map(|c| c.view.shown.iter().copied().collect())
		.unwrap_or_default();

	daemon
		.panes
		.iter()
		.filter(|(_, p)| {
			p.shadow.is_none() && p.exited.is_none() && !p.is_hidden_carly_worker()
		})
		.map(|(&pane_id, p)| ActivePaneInfo {
			pane_id,
			cwd: p.dir().to_path_buf(),
			focused: shown_by_focused.contains(&pane_id),
			busy: p.running.is_some()
				|| matches!(p.attention.state(), AttentionState::Working | AttentionState::Waiting),
		})
		.collect()
}

/// Derives the primary repository checkout root from a [`WorktreeReport`] so
/// linked worktrees (`worktree_path != primary_repo_root`) are properly queued
/// for separate 6h deferred pruning after integration.
fn derive_primary_repo_root(report: &WorktreeReport) -> PathBuf {
	if let Some(first) = report.worktrees.first() {
		return std::fs::canonicalize(&first.path).unwrap_or_else(|_| first.path.clone());
	}
	if report.git_common_dir.file_name().is_some_and(|n| n == ".git")
		&& let Some(parent) = report.git_common_dir.parent()
	{
		return std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
	}
	report.repo_root.clone()
}

/// Computes a live [`ShaCheck`] for a [`ShaLock`]-guarded proposal right before
/// deciding an approval action so drifted branches/targets fail closed.
///
/// Runs exclusively on a background worker thread (never on the single-threaded
/// `Daemon::run` loop). Probes the exact linked `worktree_path` when known and
/// strictly fails closed if the target branch ref cannot be resolved.
fn compute_live_sha_check(
	lock: &ShaLock,
	target_info: Option<&ShaLockTarget>,
	policy_rev: u64,
) -> Result<ShaCheck, String> {
	let probe_dir = if let Some(info) = target_info {
		info.worktree_path.clone()
	} else {
		let repo_dir = Path::new(&lock.repo_identity);
		if repo_dir.file_name().is_some_and(|n| n == ".git") {
			repo_dir.parent().unwrap_or(repo_dir).to_path_buf()
		} else {
			repo_dir.to_path_buf()
		}
	};
	let identity = repo_identity(&probe_dir)
		.ok_or_else(|| format!("cannot resolve repository identity for {}", probe_dir.display()))?;
	let head = git_rev_parse(&probe_dir, "HEAD")?;
	let target = if let Some(info) = target_info {
		let target_ref = format!("refs/heads/{}", info.target_branch);
		git_rev_parse(&probe_dir, &target_ref)?
	} else {
		git_rev_parse(&probe_dir, "refs/heads/main")
			.or_else(|_| git_rev_parse(&probe_dir, "refs/heads/master"))
			.map_err(|err| format!("cannot resolve target branch SHA (fail-closed): {err}"))?
	};
	Ok(ShaCheck {
		repo_identity: identity,
		source_sha:    head,
		target_sha:    target,
		policy_rev,
	})
}

fn git_rev_parse(dir: &Path, rev: &str) -> Result<String, String> {
	let out = Command::new("git")
		.arg("-C")
		.arg(dir)
		.args(["rev-parse", "--verify", rev])
		.output()
		.map_err(|e| format!("git rev-parse {rev}: {e}"))?;
	if !out.status.success() {
		return Err(format!(
			"git rev-parse {rev} failed: {}",
			String::from_utf8_lossy(&out.stderr).trim()
		));
	}
	Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Probes `release.json` vs live `/proc/<pid>/exe` for `gui / daemon / remote`
/// and optional Android APK feed. Runs exclusively on a background worker thread.
fn probe_release_drift(gui_pids: Vec<u32>) -> ReleaseDriftReport {
	let mut report = ReleaseDriftReport::default();

	// 1. Check whether `guarded-run` is currently running a heavy build/test job.
	report.guarded_run_busy = is_guarded_run_active();

	// 2. Locate `release.json`.
	let release_path = std::env::var_os("TERN_RELEASE_JSON")
		.map(PathBuf::from)
		.filter(|p| p.is_file())
		.or_else(|| {
			let home = stencil_sys::user::home()?;
			let candidates = [
				home.join("dev/qol/workflow/tern/target/tern-release/release.json"),
				home.join(".local/share/tern/release.json"),
			];
			candidates.into_iter().find(|p| p.is_file())
		});

	if let Some(path) = release_path
		&& let Ok(raw) = std::fs::read_to_string(&path)
		&& let Ok(json) = serde_json::from_str::<Value>(&raw)
	{
		let expected_exe = json
			.get("installed_exe")
			.or_else(|| json.get("binary"))
			.or_else(|| json.get("exe"))
			.and_then(Value::as_str)
			.map(PathBuf::from);
		let expected_sha = json
			.get("sha256")
			.or_else(|| json.get("git_sha"))
			.or_else(|| json.get("commit"))
			.and_then(Value::as_str)
			.map(str::to_owned);
		report.expected_sha = expected_sha;

		#[cfg(target_os = "linux")]
		{
			let target_canon = expected_exe
				.as_deref()
				.and_then(|p| std::fs::canonicalize(p).ok());
			let exe_is_stale = |pid: u32| -> bool {
				let link = PathBuf::from(format!("/proc/{pid}/exe"));
				let Ok(raw_target) = std::fs::read_link(&link) else {
					return false;
				};
				if raw_target.to_string_lossy().ends_with(" (deleted)") {
					return true;
				}
				if let Some(ref want) = target_canon {
					return std::fs::canonicalize(&raw_target)
						.ok()
						.is_some_and(|actual| actual != *want);
				}
				false
			};

			report.daemon_stale = exe_is_stale(std::process::id());
			report.gui_stale = gui_pids.into_iter().any(exe_is_stale);

			// Check `tern-remote.service` MainPID via `systemctl --user`.
			if let Ok(out) = Command::new("systemctl")
				.args(["--user", "show", "-p", "MainPID", "--value", "tern-remote.service"])
				.output()
				&& out.status.success()
				&& let Ok(pid) = String::from_utf8_lossy(&out.stdout).trim().parse::<u32>()
				&& pid > 0
			{
				report.remote_stale = exe_is_stale(pid);
			}
		}
		#[cfg(not(target_os = "linux"))]
		let _ = (gui_pids, expected_exe);
	}

	// 3. Optional local Android APK JSON feed check (file path or env).
	if let Some(feed_path) = std::env::var_os("TERN_ANDROID_FEED_PATH")
		.map(PathBuf::from)
		.filter(|p| p.is_file())
		&& let Ok(raw) = std::fs::read_to_string(&feed_path)
		&& let Ok(json) = serde_json::from_str::<Value>(&raw)
		&& let Some(ver) = json
			.get("version")
			.or_else(|| json.get("versionName"))
			.and_then(Value::as_str)
			.filter(|v| !v.trim().is_empty())
	{
		report.android_new_ver = Some(ver.trim().to_owned());
		report.android_feed_note = json
			.get("notes")
			.or_else(|| json.get("summary"))
			.and_then(Value::as_str)
			.map(str::to_owned);
	}

	report
}

/// Checks whether a `guarded-run` heavy build/test scope is currently active so
/// Tern release restart proposals wait for a safe window.
fn is_guarded_run_active() -> bool {
	#[cfg(target_os = "linux")]
	{
		if let Ok(entries) = std::fs::read_dir("/proc") {
			for entry in entries.flatten() {
				let name = entry.file_name();
				let Some(pid_str) = name.to_str() else { continue };
				if !pid_str.bytes().all(|b| b.is_ascii_digit()) {
					continue;
				}
				if let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) {
					let text = String::from_utf8_lossy(&cmdline);
					if text.contains("guarded-run") {
						return true;
					}
				}
			}
		}
	}
	false
}

impl Daemon {
	/// Reconciles Carly's Swarm Board against live panes (called on boot and
	/// after `Handoff::take_over`).
	pub(super) fn carly_tasks_reconcile(&mut self) {
		if self.carly_tasks.reconcile_with_panes(&self.panes) {
			self.carly_board_broadcast();
		}
	}

	/// Non-blocking periodic tick invoked from `Daemon::run`.
	///
	/// Reads non-destructive `Attention` fan-out events (WITHOUT calling
	/// `take_entered()`!), flushes held `Учёба` proposals once `Idle >= 3m`,
	/// and dispatches bounded off-loop L0 watchers.
	pub(super) fn carly_tasks_due(&mut self, now: Instant) {
		// 1. Always drain non-destructive Attention fan-out cursors (cheap, in-memory).
		self.carly_observe_attention_fanout();

		// 2. Flush any held `Учёба` proposals once the `Учёба` pane is Idle >= 3m.
		self.carly_flush_held_learn_proposals(now);

		if !self.carly_tasks.background_polling || self.carly_tasks.board.is_paused() {
			return;
		}

		// 3. Raw unrounded QuotaSaver poll (every 60s, non-blocking worker thread).
		if !self.carly_tasks.quota_in_flight
			&& self
				.carly_tasks
				.last_quota_poll
				.is_none_or(|at| now.saturating_duration_since(at) >= QUOTA_POLL_EVERY)
		{
			self.carly_tasks.last_quota_poll = Some(now);
			self.carly_tasks.quota_in_flight = true;
			let notes = Arc::clone(&self.notes);
			let _ = stencil_thread::Builder::new("carly-quota-poll", stencil_thread::Qos::Background)
				.spawn(move || {
					let res = fetch_dashboard_quota(DEFAULT_QUOTA_DASHBOARD_URL, Timestamp::now());
					notes.send(Note::CarlyTask(CarlyTaskNote::QuotaPolled(res)));
				});
		}

		// 4. Read-only `tern-learn` JSONL friction watcher (every 60s, non-blocking).
		if !self.carly_tasks.learn_in_flight
			&& self
				.carly_tasks
				.last_learn_poll
				.is_none_or(|at| now.saturating_duration_since(at) >= LEARN_POLL_EVERY)
			&& self.carly_tasks.board.can_fire_monitor("mon-learn", Timestamp::now())
		{
			self.carly_tasks.last_learn_poll = Some(now);
			self.carly_tasks.learn_in_flight = true;
			let notes = Arc::clone(&self.notes);
			let _ = stencil_thread::Builder::new("carly-learn-scan", stencil_thread::Qos::Background)
				.spawn(move || {
					let res = tern_learn::friction::scan_friction_default(
						tern_learn::friction::FrictionConfig::default(),
					)
					.map_err(|e| e.to_string());
					notes.send(Note::CarlyTask(CarlyTaskNote::LearnFrictionScanned(res)));
				});
		}

		// 5. Release drift watcher (`gui / daemon / remote` + Android JSON feed, every 5m).
		if !self.carly_tasks.release_in_flight
			&& self
				.carly_tasks
				.last_release_poll
				.is_none_or(|at| now.saturating_duration_since(at) >= RELEASE_POLL_EVERY)
			&& self
				.carly_tasks
				.board
				.can_fire_monitor("mon-release", Timestamp::now())
		{
			self.carly_tasks.last_release_poll = Some(now);
			self.carly_tasks.release_in_flight = true;
			let gui_pids: Vec<u32> = self
				.clients
				.values()
				.filter(|c| c.conn.ready && c.conn.kind == ClientKind::Window)
				.filter_map(|c| c.conn.pid)
				.collect();
			let notes = Arc::clone(&self.notes);
			let _ = stencil_thread::Builder::new("carly-release-scan", stencil_thread::Qos::Background)
				.spawn(move || {
					let report = probe_release_drift(gui_pids);
					notes.send(Note::CarlyTask(CarlyTaskNote::ReleaseDriftScanned(report)));
				});
		}

		// 6. Periodic idle worktree drift scan (every 30m for unique git pane dirs).
		if !self.carly_tasks.worktree_in_flight
			&& self
				.carly_tasks
				.last_worktree_poll
				.is_none_or(|at| now.saturating_duration_since(at) >= WORKTREE_POLL_EVERY)
			&& self
				.carly_tasks
				.board
				.can_fire_monitor("mon-worktree", Timestamp::now())
		{
			self.carly_tasks.last_worktree_poll = Some(now);
			let candidate = self
				.panes
				.values()
				.filter(|p| p.shadow.is_none() && p.exited.is_none() && !p.is_hidden_carly_worker())
				.map(|p| p.dir().to_path_buf())
				.find(|dir| dir.is_dir());
			if let Some(dir) = candidate {
				self.spawn_worktree_probe(dir, String::from("periodic_worktree_scan"));
			}
		}

		// 7. Deferred 6h worktree pruner (every 15m).
		if !self.carly_tasks.prune_in_flight
			&& !self.carly_tasks.deferred_prunes.is_empty()
			&& self
				.carly_tasks
				.last_prune_poll
				.is_none_or(|at| now.saturating_duration_since(at) >= PRUNE_POLL_EVERY)
		{
			self.carly_tasks.last_prune_poll = Some(now);
			let now_ts = Timestamp::now();
			let min_age_signed = SignedDuration::try_from(DEFAULT_PRUNE_MIN_AGE)
				.unwrap_or_else(|_| SignedDuration::from_hours(6));
			if let Some(item) = self
				.carly_tasks
				.deferred_prunes
				.iter()
				.find(|p| now_ts.duration_since(p.integrated_at) >= min_age_signed)
				.cloned()
			{
				self.carly_tasks.prune_in_flight = true;
				let active_panes = snapshot_active_panes(self);
				let notes = Arc::clone(&self.notes);
				let _ = stencil_thread::Builder::new("carly-prune-wt", stencil_thread::Qos::Background)
					.spawn(move || {
						let classifier = WorkRepoClassifier::from_default_path();
						let worktree_path = item.worktree_path.clone();
						let res = autopilot::prune_worktree(&classifier, &PruneWorktreeRequest {
							repo_root:         item.repo_root,
							worktree_path:     item.worktree_path,
							target_branch:     item.target_branch,
							archive_ref:       Some(item.archive_ref),
							integrated_at:     item.integrated_at,
							min_age:           DEFAULT_PRUNE_MIN_AGE,
							active_panes,
							recent_mtime_veto: DEFAULT_RECENT_MTIME_VETO,
							now:               Timestamp::now(),
						})
						.map_err(|e| e.to_string());
						notes.send(Note::CarlyTask(CarlyTaskNote::WorktreePruned {
							worktree_path,
							outcome: res,
						}));
					});
			}
		}
	}

	/// Reads every pane's non-destructive `Attention` fan-out buffer since our
	/// per-pane cursor without consuming `take_entered()`.
	fn carly_observe_attention_fanout(&mut self) {
		// Drop cursors for closed panes.
		self
			.carly_tasks
			.attention_cursors
			.retain(|pane_id, _| self.panes.contains_key(pane_id));

		let mut worktree_triggers: Vec<(PathBuf, String)> = Vec::new();
		let mut worker_exits: Vec<(u64, String, String, i32)> = Vec::new();
		let mut swarm_alerts: Vec<(u64, String, String)> = Vec::new();

		let pane_ids: Vec<u64> = self.panes.keys().copied().collect();
		for pane_id in pane_ids {
			let cursor = self
				.carly_tasks
				.attention_cursors
				.get(&pane_id)
				.copied()
				.unwrap_or(0);
			let Some(pane) = self.panes.get(&pane_id) else {
				continue;
			};
			if pane.shadow.is_some() {
				continue;
			}
			let (events, next_cursor) = pane.attention.events_since(cursor);
			self.carly_tasks.attention_cursors.insert(pane_id, next_cursor);
			if events.is_empty() {
				continue;
			}

			// Handle hidden Carly worker lifecycle transitions explicitly.
			if let PaneOwner::Carly { task_id, run_id, .. } = &pane.owner {
				for ev in &events {
					match &ev.kind {
						AttentionEventKind::PaneExited { status } => {
							worker_exits.push((pane_id, task_id.clone(), run_id.clone(), *status));
						},
						AttentionEventKind::StateChanged { state: AttentionState::Failed, .. } => {
							worker_exits.push((pane_id, task_id.clone(), run_id.clone(), 1));
						},
						_ => {},
					}
				}
				continue;
			}

			// Observe owner/agent panes.
			let is_agent = pane.detect_agent_kind().is_some();
			let cwd = pane.dir().to_path_buf();
			let label = pane.label();
			let swarm = is_swarm_pane(pane);

			for ev in events {
				match ev.kind {
					AttentionEventKind::StateChanged {
						state: AttentionState::Finished | AttentionState::Failed,
						..
					} if is_agent && cwd.is_dir() => {
						worktree_triggers.push((cwd.clone(), format!("agent_turn_ended:{pane_id}")));
					},
					AttentionEventKind::StateChanged {
						state: AttentionState::Waiting | AttentionState::Failed,
						message,
					} if swarm => {
						if self.carly_tasks.seen_swarm_panes.insert(pane_id) {
							swarm_alerts.push((pane_id, label.clone(), message));
						}
					},
					AttentionEventKind::StateChanged {
						state: AttentionState::Working | AttentionState::Idle | AttentionState::Finished,
						..
					} if swarm => {
						self.carly_tasks.seen_swarm_panes.remove(&pane_id);
					},
					AttentionEventKind::CommandFinished { command, .. }
						if is_agent && cwd.is_dir() =>
					{
						let tag = command.unwrap_or_else(|| String::from("cmd"));
						worktree_triggers.push((cwd.clone(), format!("cmd_finished:{pane_id}:{tag}")));
					},
					AttentionEventKind::PaneExited { .. } if is_agent && cwd.is_dir() => {
						worktree_triggers.push((cwd.clone(), format!("pane_exited:{pane_id}")));
					},
					_ => {},
				}
			}
		}

		// Settle exited/failed hidden Carly workers (never silently drop failures!).
		let now = Timestamp::now();
		let mut board_changed = false;
		for (pane_id, task_id, run_id, status) in worker_exits {
			if self
				.carly_tasks
				.board
				.run(&run_id)
				.is_some_and(|r| r.outcome.is_active())
			{
				let outcome = if status == 0 {
					RunOutcome::ProposalOpened
				} else {
					RunOutcome::Failed
				};
				let err = (status != 0).then(|| format!("Воркер завершился с кодом {status}"));
				let _ = self
					.carly_tasks
					.board
					.finish_run(&run_id, outcome, Vec::new(), err.clone(), now);
				let prop_id = self.carly_tasks.next_id("prop-worker");
				let title = if status == 0 {
					format!("Воркер завершил задачу {task_id}")
				} else {
					format!("Сбой скрытого воркера {task_id}")
				};
				let what = err.unwrap_or_else(|| {
					String::from("Скрытый воркер завершил работу — проверь результат")
				});
				if let Ok(opened) = self.carly_tasks.board.open_proposal(Proposal {
					id:               prop_id.clone(),
					task_id:          Some(task_id.clone()),
					rev:              1,
					host_id:          self.carly_tasks.host_id.clone(),
					execution_target: ExecutionTarget::LocalDaemon,
					optional_pane:    Some(pane_id),
					severity:         if status == 0 {
						ProposalSeverity::ActionNeeded
					} else {
						ProposalSeverity::Urgent
					},
					title,
					summary:          what.clone(),
					why:              String::from("Завершение скрытого L2 воркера Carly"),
					what_happened:    what,
					options:          vec![
						ProposalOption {
							id:                  String::from("promote_worker"),
							label:               String::from("Открыть панель"),
							safe_for_g2_one_tap: false,
							is_destructive:      false,
						},
						ProposalOption {
							id:                  String::from("defer"),
							label:               String::from("Отложить"),
							safe_for_g2_one_tap: true,
							is_destructive:      false,
						},
					],
					sha_lock:         None,
					status:           ProposalStatus::Pending,
					decision:         None,
					created_at:       now,
					expires_at:       now.checked_add(SignedDuration::from_hours(24)).ok(),
					voice_briefing:   None,
				}) {
					self.push_proposal(&opened);
				}
				board_changed = true;
			}
		}

		// Record active `/swarm` attention escalations.
		for (pane_id, label, message) in swarm_alerts {
			if self.carly_tasks.board.is_paused() {
				continue;
			}
			let prop_id = self.carly_tasks.next_id("prop-swarm");
			let detail = if message.trim().is_empty() {
				format!("Активный /swarm в панели «{label}» ждёт решения")
			} else {
				message
			};
			if let Ok(opened) = self.carly_tasks.board.open_proposal(Proposal {
				id:               prop_id,
				task_id:          None,
				rev:              1,
				host_id:          self.carly_tasks.host_id.clone(),
				execution_target: ExecutionTarget::LocalDaemon,
				optional_pane:    Some(pane_id),
				severity:         ProposalSeverity::ActionNeeded,
				title:            format!("/swarm требует внимания: {label}"),
				summary:          detail.clone(),
				why:              String::from("L0-наблюдатель заметил переход активного /swarm"),
				what_happened:    detail,
				options:          vec![
					ProposalOption {
						id:                  String::from("open_diff"),
						label:               String::from("Открыть сравнение"),
						safe_for_g2_one_tap: false,
						is_destructive:      false,
					},
					ProposalOption {
						id:                  String::from("defer"),
						label:               String::from("Отложить"),
						safe_for_g2_one_tap: true,
						is_destructive:      false,
					},
				],
				sha_lock:         None,
				status:           ProposalStatus::Pending,
				decision:         None,
				created_at:       now,
				expires_at:       now.checked_add(SignedDuration::from_hours(4)).ok(),
				voice_briefing:   None,
			}) {
				self.push_proposal(&opened);
				board_changed = true;
			}
		}

		// Trigger async worktree drift probes for finished agent panes.
		if !self.carly_tasks.board.is_paused()
			&& self.carly_tasks.background_polling
			&& !self.carly_tasks.worktree_in_flight
			&& let Some((cwd, trigger)) = worktree_triggers.into_iter().next()
		{
			self.spawn_worktree_probe(cwd, trigger);
		}

		if board_changed {
			self.carly_board_broadcast();
		}
	}

	/// Releases held `Учёба` proposals once no `Учёба` pane is active/working
	/// and every `Учёба` pane has been `Idle >= 3m`.
	fn carly_flush_held_learn_proposals(&mut self, now: Instant) {
		if self.carly_tasks.held_learn_proposals.is_empty() {
			return;
		}
		if self.carly_tasks.is_learn_pane_active(&self.panes, now) {
			return;
		}
		let held = std::mem::take(&mut self.carly_tasks.held_learn_proposals);
		let mut pushed_any = false;
		for item in held {
			if let Ok(opened) = self.carly_tasks.board.open_proposal(item.proposal) {
				let audit_id = self.carly_tasks.next_id("audit-learn");
				let _ = self.carly_tasks.board.append_audit(AuditEntry {
					id:             audit_id,
					timestamp:      Timestamp::now(),
					host_id:        self.carly_tasks.host_id.clone(),
					trigger:        format!("tern_learn_friction:{}", item.node_id),
					facts_observed: vec![
						format!("node={}", item.node_id),
						String::from("learn_pane_idle>=3m"),
					],
					decision:       String::from("open_proposal"),
					outcome:        String::from("delivered_on_pause"),
					provenance_id:  format!("l0:learn:{}", item.node_id),
					proposal_id:    Some(opened.id.clone()),
					quiet_digest:   false,
				});
				self.push_proposal(&opened);
				pushed_any = true;
			}
		}
		if pushed_any {
			self.carly_board_broadcast();
		}
	}

	/// Spawns a non-blocking worker thread to classify `path` and run
	/// [`autopilot::verify_worktree`] with live active-pane collision data.
	fn spawn_worktree_probe(&mut self, path: PathBuf, trigger: String) {
		self.carly_tasks.worktree_in_flight = true;
		let active_panes = snapshot_active_panes(self);
		let provenance_id = self.carly_tasks.next_id("l0-wt");
		let canon_key = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
		let provenance = self.carly_tasks.tracked_provenance.get(&canon_key).cloned();
		let notes = Arc::clone(&self.notes);
		let _ = stencil_thread::Builder::new("carly-wt-probe", stencil_thread::Qos::Background)
			.spawn(move || {
				let classifier = WorkRepoClassifier::from_default_path();
				let classification = classifier.classify_repo(&path);
				let report = autopilot::verify_worktree(
					&path,
					&active_panes,
					&VerifyOptions::default(),
				)
				.map_err(|e| e.to_string());
				notes.send(Note::CarlyTask(CarlyTaskNote::WorktreeProbed(WorktreeProbeResult {
					path,
					trigger,
					provenance_id,
					classification,
					report,
					provenance,
				})));
			});
	}

	/// Handles async completions from Carly's off-loop worker threads on the
	/// main daemon loop.
	pub(super) fn carly_tasks_note(&mut self, note: CarlyTaskNote) {
		let now = Timestamp::now();
		match note {
			CarlyTaskNote::QuotaPolled(res) => {
				self.carly_tasks.quota_in_flight = false;
				let prev_status = self.carly_tasks.board.quota_state(now).status;
				let snapshot = res.ok().flatten();
				if let Ok(next) = self.carly_tasks.board.update_quota(snapshot, now)
					&& next.status != prev_status
				{
					tracing::info!(
						status = ?next.status,
						reason = %next.reason,
						"Carly QuotaSaver status changed"
					);
					self.carly_board_broadcast();
				}
			},
			CarlyTaskNote::LearnFrictionScanned(res) => {
				self.carly_tasks.learn_in_flight = false;
				match res {
					Ok(report) => {
						let _ = self.carly_tasks.board.record_monitor_success("mon-learn", now);
						self.handle_learn_friction_report(report, now);
					},
					Err(error) => {
						let _ = self
							.carly_tasks
							.board
							.record_monitor_failure("mon-learn", error, now);
					},
				}
			},
			CarlyTaskNote::ReleaseDriftScanned(report) => {
				self.carly_tasks.release_in_flight = false;
				let _ = self
					.carly_tasks
					.board
					.record_monitor_success("mon-release", now);
				self.handle_release_drift_report(report, now);
			},
			CarlyTaskNote::WorktreeProbed(result) => {
				self.carly_tasks.worktree_in_flight = false;
				self.handle_worktree_probe(result, now);
			},
			CarlyTaskNote::AutopilotIntegrated {
				task_id,
				run_id,
				repo_root,
				worktree_path,
				outcome,
			} => {
				self.handle_autopilot_integrated(
					task_id,
					run_id,
					repo_root,
					worktree_path,
					outcome,
					now,
				);
			},
			CarlyTaskNote::WorktreePruned { worktree_path, outcome } => {
				self.carly_tasks.prune_in_flight = false;
				match outcome {
					Ok(PruneOutcome::Pruned { worktree_path, archive_ref }) => {
						self
							.carly_tasks
							.deferred_prunes
							.retain(|p| p.worktree_path != worktree_path);
						let audit_id = self.carly_tasks.next_id("audit-prune");
						let prov_id = self.carly_tasks.next_id("carly-prune");
						let _ = self.carly_tasks.board.append_audit(AuditEntry {
							id:             audit_id,
							timestamp:      now,
							host_id:        self.carly_tasks.host_id.clone(),
							trigger:        String::from("deferred_prune_6h"),
							facts_observed: vec![
								format!("worktree={}", worktree_path.display()),
								format!("archive_ref={archive_ref}"),
							],
							decision:       String::from("prune_worktree"),
							outcome:        String::from("pruned_cleanly"),
							provenance_id:  prov_id,
							proposal_id:    None,
							quiet_digest:   true,
						});
						self.carly_board_broadcast();
					},
					Ok(PruneOutcome::DeferredTooYoung { .. }) => {},
					Ok(PruneOutcome::Refused { code, reason }) => {
						tracing::info!(
							path = %worktree_path.display(),
							%code,
							%reason,
							"deferred prune refused by safety invariant"
						);
						if matches!(code.as_str(), "work_repo" | "primary_worktree" | "dirty_worktree") {
							self
								.carly_tasks
								.deferred_prunes
								.retain(|p| p.worktree_path != worktree_path);
						}
					},
					Err(error) => {
						tracing::warn!(path = %worktree_path.display(), %error, "deferred prune error");
					},
				}
			},
			CarlyTaskNote::SupervisorTriaged { request, result } => {
				self.handle_supervisor_decision(request, result, now);
			},
			CarlyTaskNote::ProposalShaChecked {
				from,
				req_id,
				proposal_id,
				revision,
				action_id,
				actor,
				surface,
				result,
			} => match result {
				Ok(check) => {
					self.finish_decide_proposal(
						from,
						req_id,
						proposal_id,
						revision,
						action_id,
						actor,
						surface,
						Some(check),
						now,
					);
				},
				Err(message) => {
					self.send_carly_board_reply(from, req_id, &CarlyBoardReply::Error { message });
				},
			},
		}
	}

	fn handle_learn_friction_report(
		&mut self,
		report: tern_learn::friction::FrictionReport,
		now: Timestamp,
	) {
		if report.triggered_nodes.is_empty() {
			return;
		}
		let mut monitor = match self.carly_tasks.board.monitor("mon-learn").cloned() {
			Some(m) => m,
			None => return,
		};
		let mut cooldowns = monitor
			.cursor
			.as_object_mut()
			.and_then(|obj| {
				obj.entry("node_last_ts")
					.or_insert_with(|| Value::Object(serde_json::Map::new()))
					.as_object_mut()
			});
		let mut updated_cursor = false;

		for node in report.triggered_nodes {
			// Enforce 24h per-node cooldown.
			let last_ts = cooldowns
				.as_deref()
				.and_then(|map| map.get(&node.node_id))
				.and_then(Value::as_i64);
			if last_ts.is_some_and(|ts| now.as_second().saturating_sub(ts) < LEARN_NODE_COOLDOWN_SECS) {
				continue;
			}
			if self
				.carly_tasks
				.held_learn_proposals
				.iter()
				.any(|h| h.node_id == node.node_id)
			{
				continue;
			}
			if let Some(map) = cooldowns.as_deref_mut() {
				map.insert(node.node_id.clone(), json!(now.as_second()));
				updated_cursor = true;
			}

			let title = format!(
				"{}: {} сигналов трения — подготовлен план мягкого пререквизита",
				node.node_id, node.total_friction_signals
			);
			let summary = format!(
				"Вопросы: {}, не знаю: {}, глубокие подсказки: {}, ходов в Разборе: {}",
				node.side_questions, node.idk_count, node.deep_hints, node.razbor_turns
			);
			let proposal = Proposal {
				id:               self.carly_tasks.next_id("prop-learn"),
				task_id:          None,
				rev:              1,
				host_id:          self.carly_tasks.host_id.clone(),
				execution_target: ExecutionTarget::LocalDaemon,
				optional_pane:    None,
				severity:         ProposalSeverity::ActionNeeded,
				title,
				summary:          summary.clone(),
				why:              String::from(
					"L0 read-only сканер events.jsonl зафиксировал трение в Учёбе",
				),
				what_happened:    summary,
				options:          vec![
					ProposalOption {
						id:                  String::from("open_reflection"),
						label:               String::from("Открыть разбор"),
						safe_for_g2_one_tap: false,
						is_destructive:      false,
					},
					ProposalOption {
						id:                  String::from("apply_learning_plan"),
						label:               String::from("Применить к L0"),
						safe_for_g2_one_tap: false,
						is_destructive:      false,
					},
					ProposalOption {
						id:                  String::from("defer"),
						label:               String::from("Отложить"),
						safe_for_g2_one_tap: true,
						is_destructive:      false,
					},
				],
				sha_lock:         None,
				status:           ProposalStatus::Pending,
				decision:         None,
				created_at:       now,
				expires_at:       now.checked_add(SignedDuration::from_hours(48)).ok(),
				voice_briefing:   None,
			};

			// Hold until the `Учёба` pane is `Idle >= 3m`!
			self.carly_tasks.held_learn_proposals.push(HeldLearnProposal {
				node_id:  node.node_id,
				proposal,
			});
		}

		if updated_cursor {
			let _ = self.carly_tasks.board.upsert_monitor(monitor);
		}
		self.carly_flush_held_learn_proposals(Instant::now());
	}

	fn handle_release_drift_report(&mut self, report: ReleaseDriftReport, now: Timestamp) {
		let mut changed = false;

		// Safe window gate for Desktop restart Proposals: never during active
		// voice calls or active `guarded-run` builds!
		#[cfg(desktop)]
		let voice_active = !self.carly_voices.active.is_empty();
		#[cfg(not(desktop))]
		let voice_active = false;

		let stale_roles: Vec<&str> = [
			report.gui_stale.then_some("gui"),
			report.daemon_stale.then_some("daemon"),
			report.remote_stale.then_some("remote"),
		]
		.into_iter()
		.flatten()
		.collect();

		if !stale_roles.is_empty() && !voice_active && !report.guarded_run_busy {
			let key = format!(
				"{}:{}",
				report.expected_sha.as_deref().unwrap_or("local"),
				stale_roles.join("+")
			);
			if self.carly_tasks.last_release_proposal_key.as_deref() != Some(key.as_str()) {
				self.carly_tasks.last_release_proposal_key = Some(key);
				let roles_str = stale_roles.join(", ");
				let summary = format!("Устаревшие процессы Tern: {roles_str}");
				let mut options = Vec::new();
				if report.remote_stale {
					options.push(ProposalOption {
						id:                  String::from("restart_full_including_remote"),
						label:               String::from("Обновить всё, включая remote"),
						safe_for_g2_one_tap: false,
						is_destructive:      false,
					});
				} else {
					options.push(ProposalOption {
						id:                  String::from("restart_local_ui_and_daemon"),
						label:               String::from("Обновить интерфейс и демон"),
						safe_for_g2_one_tap: false,
						is_destructive:      false,
					});
				}
				options.push(ProposalOption {
					id:                  String::from("defer"),
					label:               String::from("Отложить"),
					safe_for_g2_one_tap: true,
					is_destructive:      false,
				});

				let prop_id = self.carly_tasks.next_id("prop-release");
				if let Ok(opened) = self.carly_tasks.board.open_proposal(Proposal {
					id:               prop_id,
					task_id:          None,
					rev:              1,
					host_id:          self.carly_tasks.host_id.clone(),
					execution_target: ExecutionTarget::LocalDaemon,
					optional_pane:    None,
					severity:         ProposalSeverity::ActionNeeded,
					title:            String::from("Доступна новая локальная сборка Tern"),
					summary:          summary.clone(),
					why:              String::from(
						"Сверка release.json с /proc/<pid>/exe (gui / daemon / remote)",
					),
					what_happened:    summary,
					options,
					sha_lock:         None,
					status:           ProposalStatus::Pending,
					decision:         None,
					created_at:       now,
					expires_at:       now.checked_add(SignedDuration::from_hours(12)).ok(),
					voice_briefing:   None,
				}) {
					self.push_proposal(&opened);
					changed = true;
				}
			}
		}

		// Android APK JSON feed update Proposal (never silent install).
		if let Some(ver) = report.android_new_ver
			&& self.carly_tasks.last_android_proposal_ver.as_deref() != Some(ver.as_str())
		{
			self.carly_tasks.last_android_proposal_ver = Some(ver.clone());
			let detail = report
				.android_feed_note
				.unwrap_or_else(|| format!("Новая сборка Tern Android APK {ver}"));
			let prop_id = self.carly_tasks.next_id("prop-android-apk");
			if let Ok(opened) = self.carly_tasks.board.open_proposal(Proposal {
				id:               prop_id,
				task_id:          None,
				rev:              1,
				host_id:          self.carly_tasks.host_id.clone(),
				execution_target: ExecutionTarget::LocalDaemon,
				optional_pane:    None,
				severity:         ProposalSeverity::ActionNeeded,
				title:            format!("Доступна сборка Tern APK {ver}"),
				summary:          detail.clone(),
				why:              String::from("Проверка приватного Android JSON feed"),
				what_happened:    detail,
				options:          vec![
					ProposalOption {
						id:                  String::from("open_android_installer"),
						label:               String::from("Установить"),
						safe_for_g2_one_tap: false,
						is_destructive:      false,
					},
					ProposalOption {
						id:                  String::from("defer"),
						label:               String::from("Отложить"),
						safe_for_g2_one_tap: true,
						is_destructive:      false,
					},
				],
				sha_lock:         None,
				status:           ProposalStatus::Pending,
				decision:         None,
				created_at:       now,
				expires_at:       now.checked_add(SignedDuration::from_hours(48)).ok(),
				voice_briefing:   None,
			}) {
				self.push_proposal(&opened);
				changed = true;
			}
		}

		if changed {
			self.carly_board_broadcast();
		}
	}

	fn handle_worktree_probe(&mut self, result: WorktreeProbeResult, now: Timestamp) {
		if self.carly_tasks.board.should_suppress_event(Some(&result.provenance_id)) {
			return;
		}
		let report = match result.report {
			Ok(r) => {
				let _ = self
					.carly_tasks
					.board
					.record_monitor_success("mon-worktree", now);
				r
			},
			Err(error) => {
				// Not a git repo or transient probe issue — stay silent (0 tokens).
				tracing::debug!(path = %result.path.display(), %error, "worktree probe skipped");
				return;
			},
		};

		// Nothing actionable if completely clean and not ahead of main.
		if report.is_clean() && report.ahead == 0 {
			return;
		}

		// Active-session collision -> defer cleanly without touching anything.
		if report.has_collision() {
			let audit_id = self.carly_tasks.next_id("audit-wt-defer");
			let _ = self.carly_tasks.board.append_audit(AuditEntry {
				id:             audit_id,
				timestamp:      now,
				host_id:        self.carly_tasks.host_id.clone(),
				trigger:        result.trigger,
				facts_observed: vec![
					format!("repo={}", report.repo_root.display()),
					format!("colliding_panes={:?}", report.colliding_panes),
					format!("index_lock={}", report.index_lock_present),
				],
				decision:       String::from("defer_collision"),
				outcome:        String::from("deferred"),
				provenance_id:  result.provenance_id,
				proposal_id:    None,
				quiet_digest:   true,
			});
			return;
		}

		// Tier 1 Personal Auto: clean, ahead of main, no control-plane hits, AND
		// confirmed provenance -> run typed `integrate_to_main` on worker thread!
		if result.classification.tier == ScopeTier::Tier1PersonalAuto
			&& report.is_clean()
			&& report.ahead > 0
			&& report.control_plane_hits.is_empty()
			&& let Some(provenance) = result.provenance
			&& provenance.verified_origin
			&& provenance.expected_source_sha == report.head_sha
		{
			let task_id = self.carly_tasks.next_id("task-autopilot");
			let run_id = self.carly_tasks.next_id("run-autopilot");
			let prov_id = self.carly_tasks.next_id("carly-integrate");
			let _ = self.carly_tasks.board.upsert_task(Task {
				id:               task_id.clone(),
				parent_id:        None,
				monitor_id:       Some(String::from("mon-worktree")),
				host_id:          self.carly_tasks.host_id.clone(),
				execution_target: ExecutionTarget::LocalDaemon,
				scope_tier:       ScopeTier::Tier1PersonalAuto,
				title:            format!(
					"Автодоставка {} -> {}",
					report.branch, report.target_branch
				),
				done_criteria:    String::from("integrate_to_main + archive_ref verified"),
				state:            TaskState::Running,
				delegation_depth: 0,
				provenance_id:    prov_id.clone(),
				created_at:       now,
				updated_at:       now,
				evidence:         Vec::new(),
			});
			// Durable Run intent BEFORE executing typed verb!
			let _ = self.carly_tasks.board.record_run_intent(Run {
				run_id:           run_id.clone(),
				task_id:          task_id.clone(),
				host_id:          self.carly_tasks.host_id.clone(),
				execution_target: ExecutionTarget::LocalDaemon,
				owner_pane:       None,
				provenance_id:    prov_id,
				causation_id:     Some(result.provenance_id),
				started_at:       now,
				finished_at:      None,
				outcome:          RunOutcome::Running,
				evidence:         Vec::new(),
				error:            None,
			});

			let active_panes = snapshot_active_panes(self);
			let notes = Arc::clone(&self.notes);
			let repo_root = derive_primary_repo_root(&report);
			let worktree_path = report.repo_root.clone();
			let target_branch = report.target_branch.clone();
			let _ = stencil_thread::Builder::new("carly-autopilot", stencil_thread::Qos::Background)
				.spawn(move || {
					let classifier = WorkRepoClassifier::from_default_path();
					let outcome = autopilot::integrate_to_main(&classifier, &IntegrateRequest {
						worktree_path:     worktree_path.clone(),
						target_branch:     target_branch.clone(),
						provenance:        Some(provenance),
						verify_cmd:        None,
						push_remote:       None,
						active_panes,
						recent_mtime_veto: DEFAULT_RECENT_MTIME_VETO,
						now:               Timestamp::now(),
					})
					.map_err(|e| e.to_string());
					notes.send(Note::CarlyTask(CarlyTaskNote::AutopilotIntegrated {
						task_id,
						run_id,
						repo_root,
						worktree_path,
						outcome,
					}));
				});
			self.carly_board_broadcast();
			return;
		}

		// Everything else (work repo, dirty/untracked/conflicted, control-plane
		// hit, or unverified provenance) -> open SHA-locked Proposal!
		let repo_name = report
			.repo_root
			.file_name()
			.map_or_else(|| String::from("repo"), |n| n.to_string_lossy().into_owned());
		let why = match result.classification.tier {
			ScopeTier::Tier0WorkReadOnly => {
				String::from("Рабочий репозиторий (Tier 0 Read-Only): автоправки запрещены")
			},
			ScopeTier::Tier1PersonalAuto if !report.control_plane_hits.is_empty() => {
				String::from("Затронуты защищённые control-plane пути — требуется подтверждение")
			},
			ScopeTier::Tier1PersonalAuto if !report.is_clean() => {
				String::from("В личном worktree остались незакоммиченные изменения")
			},
			ScopeTier::Tier1PersonalAuto => {
				String::from("Ветка чистая, но происхождение задачи не подтверждено (clean != ready)")
			},
		};
		let what_happened = format!(
			"{repo_name} ({}): ahead={}, dirty={}, untracked={}, conflicted={}",
			report.branch,
			report.ahead,
			report.dirty_paths.len(),
			report.untracked_paths.len(),
			report.conflicted_paths.len()
		);
		let sha_lock = report.target_sha.as_ref().map(|target_sha| ShaLock {
			actor:         String::from("owner"),
			repo_identity: report.git_common_dir.to_string_lossy().into_owned(),
			source_sha:    report.head_sha.clone(),
			target_sha:    target_sha.clone(),
			action:        String::from("archive_branch"),
			policy_rev:    self.carly_tasks.policy_rev,
			expires_at:    now
				.checked_add(SignedDuration::from_hours(4))
				.unwrap_or(now),
		});
		let options = if result.classification.tier.is_work_read_only()
			|| !report.control_plane_hits.is_empty()
		{
			vec![
				ProposalOption {
					id:                  String::from("open_diff"),
					label:               String::from("Открыть сравнение"),
					safe_for_g2_one_tap: false,
					is_destructive:      false,
				},
				ProposalOption {
					id:                  String::from("defer"),
					label:               String::from("Отложить"),
					safe_for_g2_one_tap: true,
					is_destructive:      false,
				},
			]
		} else {
			vec![
				ProposalOption {
					id:                  String::from("open_diff"),
					label:               String::from("Открыть сравнение"),
					safe_for_g2_one_tap: false,
					is_destructive:      false,
				},
				ProposalOption {
					id:                  String::from("archive_branch"),
					label:               String::from("Сохранить в архив"),
					safe_for_g2_one_tap: false,
					is_destructive:      false,
				},
				ProposalOption {
					id:                  String::from("defer"),
					label:               String::from("Отложить"),
					safe_for_g2_one_tap: true,
					is_destructive:      false,
				},
			]
		};

		let prop_id = self.carly_tasks.next_id("prop-wt");
		let has_sha_lock = sha_lock.is_some();
		if let Ok(opened) = self.carly_tasks.board.open_proposal(Proposal {
			id:               prop_id,
			task_id:          None,
			rev:              1,
			host_id:          self.carly_tasks.host_id.clone(),
			execution_target: ExecutionTarget::LocalDaemon,
			optional_pane:    None,
			severity:         if !report.conflicted_paths.is_empty() {
				ProposalSeverity::Urgent
			} else {
				ProposalSeverity::ActionNeeded
			},
			title:            format!("Worktree drift: {repo_name} ({})", report.branch),
			summary:          what_happened.clone(),
			why,
			what_happened,
			options,
			sha_lock,
			status:           ProposalStatus::Pending,
			decision:         None,
			created_at:       now,
			expires_at:       now.checked_add(SignedDuration::from_hours(12)).ok(),
			voice_briefing:   None,
		}) {
			if has_sha_lock {
				self.carly_tasks.sha_lock_targets.insert(
					opened.id.clone(),
					ShaLockTarget {
						worktree_path: report.repo_root.clone(),
						target_branch: report.target_branch.clone(),
					},
				);
			}
			self.push_proposal(&opened);
			self.carly_board_broadcast();
		}
	}

	fn handle_autopilot_integrated(
		&mut self,
		task_id: String,
		run_id: String,
		repo_root: PathBuf,
		worktree_path: PathBuf,
		outcome: Result<IntegrationOutcome, String>,
		now: Timestamp,
	) {
		match outcome {
			Ok(IntegrationOutcome::Integrated {
				target_branch,
				new_target_sha,
				archive_ref,
				pushed,
				..
			}) => {
				let evidence = vec![Evidence {
					tool:        String::from("integrate_to_main"),
					summary:     format!(
						"FF -> {target_branch} ({new_target_sha}), archive={archive_ref}, pushed={pushed}"
					),
					sha:         Some(new_target_sha),
					passed:      true,
					recorded_at: now,
				}];
				let _ = self.carly_tasks.board.finish_run(
					&run_id,
					RunOutcome::Completed,
					evidence,
					None,
					now,
				);
				// Silent-digest default: routine Tier 1 completions NEVER toast or push!
				let audit_id = self.carly_tasks.next_id("audit-auto");
				let _ = self.carly_tasks.board.append_audit(AuditEntry {
					id:             audit_id,
					timestamp:      now,
					host_id:        self.carly_tasks.host_id.clone(),
					trigger:        String::from("tier1_personal_autopilot"),
					facts_observed: vec![
						format!("worktree={}", worktree_path.display()),
						format!("archive={archive_ref}"),
					],
					decision:       String::from("integrate_to_main"),
					outcome:        format!("integrated_quietly ({target_branch})"),
					provenance_id:  run_id,
					proposal_id:    None,
					quiet_digest:   true,
				});
				// Queue separate 6h deferred worktree prune if this is a linked worktree.
				if worktree_path != repo_root {
					self.carly_tasks.deferred_prunes.push(DeferredPrune {
						repo_root,
						worktree_path,
						target_branch,
						archive_ref,
						integrated_at: now,
					});
				}
			},
			Ok(IntegrationOutcome::AlreadyUpToDate { sha, .. }) => {
				let _ = self.carly_tasks.board.finish_run(
					&run_id,
					RunOutcome::Quiet,
					vec![Evidence {
						tool:        String::from("integrate_to_main"),
						summary:     String::from("already up to date"),
						sha:         Some(sha),
						passed:      true,
						recorded_at: now,
					}],
					None,
					now,
				);
			},
			Ok(IntegrationOutcome::NeedsProposal { code, reason }) => {
				let _ = self.carly_tasks.board.finish_run(
					&run_id,
					RunOutcome::ProposalOpened,
					Vec::new(),
					Some(reason.clone()),
					now,
				);
				let prop_id = self.carly_tasks.next_id("prop-autopilot");
				if let Ok(opened) = self.carly_tasks.board.open_proposal(Proposal {
					id:               prop_id,
					task_id:          Some(task_id),
					rev:              1,
					host_id:          self.carly_tasks.host_id.clone(),
					execution_target: ExecutionTarget::LocalDaemon,
					optional_pane:    None,
					severity:         ProposalSeverity::ActionNeeded,
					title:            format!("Автопилот остановился ({code})"),
					summary:          reason.clone(),
					why:              String::from("Tier 1 Personal Autopilot наткнулся на ограничение безопасности"),
					what_happened:    reason,
					options:          vec![
						ProposalOption {
							id:                  String::from("open_diff"),
							label:               String::from("Открыть сравнение"),
							safe_for_g2_one_tap: false,
							is_destructive:      false,
						},
						ProposalOption {
							id:                  String::from("defer"),
							label:               String::from("Отложить"),
							safe_for_g2_one_tap: true,
							is_destructive:      false,
						},
					],
					sha_lock:         None,
					status:           ProposalStatus::Pending,
					decision:         None,
					created_at:       now,
					expires_at:       now.checked_add(SignedDuration::from_hours(12)).ok(),
					voice_briefing:   None,
				}) {
					self.push_proposal(&opened);
				}
			},
			Ok(IntegrationOutcome::DeferredCollision { reason }) => {
				let _ = self.carly_tasks.board.finish_run(
					&run_id,
					RunOutcome::Quiet,
					Vec::new(),
					Some(reason),
					now,
				);
			},
			Ok(IntegrationOutcome::RejectedWorkRepo(class)) => {
				let _ = self.carly_tasks.board.finish_run(
					&run_id,
					RunOutcome::Cancelled,
					Vec::new(),
					Some(format!("Tier 0 work repo rejected: {:?}", class.reason)),
					now,
				);
			},
			Err(error) => {
				let _ = self.carly_tasks.board.finish_run(
					&run_id,
					RunOutcome::Failed,
					Vec::new(),
					Some(error),
					now,
				);
			},
		}
		self.carly_board_broadcast();
	}

	/// Dispatches a bounded L1 Helium Supervisor triage request onto a lazy
	/// dedicated background thread (enforcing Kill-Switch, `QuotaSaver`, daily
	/// budget, and `provenance_id` BEFORE consuming a turn or waking `omp`).
	#[allow(dead_code, reason = "entry point for L1 supervisor delta triage")]
	pub(super) fn request_l1_supervisor_triage(&mut self, request: SupervisorRequest) -> Result<(), String> {
		let now = Timestamp::now();
		if self.carly_tasks.board.is_self_provenance(&request.provenance_id) {
			return Err(format!("suppressed self-originated provenance `{}`", request.provenance_id));
		}
		self.carly_tasks
			.board
			.consume_helium_turn(now)
			.map_err(|e| e.to_string())?;

		let tx = self.ensure_supervisor_thread()?;
		tx.send(SupervisorJob { request })
			.map_err(|e| format!("supervisor worker disconnected: {e}"))
	}

	fn ensure_supervisor_thread(&mut self) -> Result<flume::Sender<SupervisorJob>, String> {
		if let Some(tx) = &self.carly_tasks.supervisor_tx
			&& !tx.is_disconnected()
		{
			return Ok(tx.clone());
		}
		let (tx, rx) = flume::bounded::<SupervisorJob>(16);
		let launcher = Arc::clone(&self.agents.carly_launcher);
		let state_dir = self
			.agents
			.carly_dirs
			.as_ref()
			.map(|d| d.cache.join("supervisor"))
			.unwrap_or_else(|| std::env::temp_dir().join("tern-carly-supervisor"));
		let cwd = crate::session::home_dir();
		let notes = Arc::clone(&self.notes);
		stencil_thread::Builder::new("carly-l1-supervisor", stencil_thread::Qos::Background)
			.spawn(move || {
				let mut backend =
					OmpSupervisorBackend::new(OmpSupervisorConfig::helium(launcher, state_dir, cwd));
				loop {
					match rx.recv_timeout(Duration::from_secs(30)) {
						Ok(job) => {
							let res = backend.triage(&job.request).map_err(|e| e.to_string());
							if !notes.send(Note::CarlyTask(CarlyTaskNote::SupervisorTriaged {
								request: job.request,
								result:  res,
							})) {
								break;
							}
						},
						Err(flume::RecvTimeoutError::Timeout) => {
							backend.reap_if_idle(Instant::now());
						},
						Err(flume::RecvTimeoutError::Disconnected) => break,
					}
				}
				backend.shutdown();
			})
			.map_err(|e| format!("cannot start supervisor thread: {e}"))?;
		self.carly_tasks.supervisor_tx = Some(tx.clone());
		Ok(tx)
	}

	fn handle_supervisor_decision(
		&mut self,
		request: SupervisorRequest,
		result: Result<SupervisorDecision, String>,
		now: Timestamp,
	) {
		match result {
			Ok(decision) => {
				if let Err(err) = validate_decision_for_request(&request, &decision) {
					tracing::warn!(%err, "L1 supervisor decision blocked by Rust policy gate");
					return;
				}
				let quiet = matches!(
					decision,
					SupervisorDecision::Ignore { .. } | SupervisorDecision::WaitUntil { .. }
				);
				let mut proposal_id = None;
				let mut outcome = String::from("applied");

				match &decision {
					SupervisorDecision::OpenProposal {
						severity,
						title,
						summary,
						why,
						what_happened,
						options,
					} => {
						let id = self.carly_tasks.next_id("prop-l1");
						if let Ok(opened) = self.carly_tasks.board.open_proposal(Proposal {
							id:               id.clone(),
							task_id:          None,
							rev:              1,
							host_id:          request.host_id.clone(),
							execution_target: ExecutionTarget::LocalDaemon,
							optional_pane:    None,
							severity:         *severity,
							title:            title.clone(),
							summary:          summary.clone(),
							why:              why.clone(),
							what_happened:    what_happened.clone(),
							options:          options.clone(),
							sha_lock:         None,
							status:           ProposalStatus::Pending,
							decision:         None,
							created_at:       now,
							expires_at:       now.checked_add(SignedDuration::from_hours(12)).ok(),
							voice_briefing:   None,
						}) {
							self.push_proposal(&opened);
							proposal_id = Some(id);
							outcome = String::from("proposal_opened");
						}
					},
					SupervisorDecision::SpawnWorker {
						role,
						prompt,
						done_criteria,
						..
					} => {
						// Defense-in-depth: never spawn an interactive worker against a
						// Tier 0 work repo even if an upstream validator was bypassed.
						if request.scope_tier.is_work_read_only() {
							tracing::warn!(
								trigger = %request.trigger,
								%role,
								"blocked SpawnWorker on Tier 0 work repo (defense-in-depth)"
							);
							outcome = String::from("blocked_tier0_spawn_worker");
						} else {
							let task_id = self.carly_tasks.next_id("task-l2");
							let _ = self.carly_tasks.board.upsert_task(Task {
								id:               task_id.clone(),
								parent_id:        None,
								monitor_id:       request.monitor_id.clone(),
								host_id:          request.host_id.clone(),
								execution_target: ExecutionTarget::LocalDaemon,
								scope_tier:       request.scope_tier,
								title:            format!("L2 {role}: {}", request.trigger),
								done_criteria:    done_criteria.clone(),
								state:            TaskState::Queued,
								delegation_depth: 1,
								provenance_id:    request.provenance_id.clone(),
								created_at:       now,
								updated_at:       now,
								evidence:         Vec::new(),
							});
							match self.spawn_carly_worker(
								&task_id,
								role,
								prompt,
								crate::session::home_dir(),
							) {
								Ok((pane_id, run_id)) => {
									outcome = format!("spawned_hidden_worker pane={pane_id} run={run_id}");
								},
								Err(err) => {
									outcome = format!("worker_spawn_failed: {err}");
								},
							}
						}
					},
					SupervisorDecision::RunTypedVerb { verb, target, .. } if verb == "verify_worktree" => {
						self.spawn_worktree_probe(PathBuf::from(target), request.trigger.clone());
						outcome = String::from("verify_worktree_dispatched");
					},
					_ => {},
				}

				let audit_id = self.carly_tasks.next_id("audit-l1");
				let _ = self.carly_tasks.board.append_audit(AuditEntry {
					id:             audit_id,
					timestamp:      now,
					host_id:        request.host_id,
					trigger:        request.trigger,
					facts_observed: request.facts,
					decision:       serde_json::to_string(&decision)
						.unwrap_or_else(|_| format!("{decision:?}")),
					outcome,
					provenance_id:  request.provenance_id,
					proposal_id,
					quiet_digest:   quiet,
				});
				self.carly_board_broadcast();
			},
			Err(error) => {
				tracing::warn!(%error, "L1 supervisor triage failed");
			},
		}
	}

	/// L2 Hidden Worker Spawner:
	/// 1. Persists durable [`Run`] intent on `SwarmBoard` BEFORE spawning!
	/// 2. Spawns a hidden PTY in [`CARLY_HIDDEN_WINDOW`] with explicit
	///    [`PaneOwner::Carly { task_id, run_id, promoted: false }`].
	pub(super) fn spawn_carly_worker(
		&mut self,
		task_id: &str,
		role: &str,
		prompt: &str,
		cwd: PathBuf,
	) -> Result<(u64, String), String> {
		if self.carly_tasks.board.is_paused() {
			return Err(String::from("Carly Kill-Switch is paused"));
		}
		let now = Timestamp::now();
		let pane_id = self.carly_tasks.alloc_pane_id();
		let run_id = self.carly_tasks.next_id("run-l2");
		let provenance_id = format!("carly:worker:{run_id}");

		// Durable intent strictly BEFORE spawn!
		self.carly_tasks
			.board
			.record_run_intent(Run {
				run_id:           run_id.clone(),
				task_id:          task_id.to_owned(),
				host_id:          self.carly_tasks.host_id.clone(),
				execution_target: ExecutionTarget::LocalDaemon,
				owner_pane:       Some(pane_id),
				provenance_id:    provenance_id.clone(),
				causation_id:     None,
				started_at:       now,
				finished_at:      None,
				outcome:          RunOutcome::Running,
				evidence:         Vec::new(),
				error:            None,
			})
			.map_err(|e| e.to_string())?;

		let (program, args) = match role.to_ascii_lowercase().as_str() {
			"neon" | "agy" => (
				String::from("tern"),
				vec![String::from("acp"), String::from("agy")],
			),
			_ => (String::from("omp"), vec![String::from("--no-title")]),
		};

		let spawn = Spawn {
			pane:      pane_id,
			cwd:       cwd.to_string_lossy().into_owned(),
			program,
			args,
			cols:      120,
			rows:      40,
			theme:     None,
			keep_open: true,
			prompt:    None,
			plugin:    None,
			limits:    None,
			reopens:   None,
		};

		if let Err(error) = self.start(&spawn, self.local.clone(), CARLY_HIDDEN_WINDOW.to_owned()) {
			let _ = self.carly_tasks.board.finish_run(
				&run_id,
				RunOutcome::Failed,
				Vec::new(),
				Some(error.clone()),
				Timestamp::now(),
			);
			return Err(error);
		}

		if let Some(pane) = self.panes.get_mut(&pane_id) {
			pane.owner = PaneOwner::Carly {
				task_id:  task_id.to_owned(),
				run_id:   run_id.clone(),
				promoted: false,
			};
			pane.state_dirty = true;
			if !prompt.trim().is_empty() {
				pane.type_line(prompt.to_owned());
			}
		}
		self.saves.dirty = true;
		self.carly_board_broadcast();
		Ok((pane_id, run_id))
	}

	/// Sends automated input to a Carly-owned hidden worker pane.
	/// Strictly refuses once the pane has been promoted / manually taken over!
	#[allow(dead_code, reason = "used by hidden worker control and takeover tests")]
	pub(super) fn send_carly_worker_input(
		&mut self,
		pane_id: u64,
		bytes: &[u8],
	) -> Result<(), String> {
		let Some(pane) = self.panes.get_mut(&pane_id) else {
			return Err(format!("pane {pane_id} not found"));
		};
		if !pane.can_carly_auto_send() {
			return Err(format!(
				"Carly auto-send revoked or unauthorized on pane {pane_id}"
			));
		}
		pane.term.write(bytes);
		Ok(())
	}

	/// Promotes an existing hidden Carly worker PTY (`pane_id`) into a visible
	/// tab of `target_window` (never spawning a duplicate!) and immediately
	/// revokes Carly's automatic send rights (`promoted = true`).
	pub(super) fn promote_carly_worker(
		&mut self,
		pane_id: u64,
		target_window: &str,
	) -> Result<String, String> {
		// Normalize any non-`window_key` value (such as `"carly"`, `"quick"`, or
		// `"main"`) to the focused visible window or primary `""` so a promoted
		// PTY can never be orphaned into an unreachable layout key.
		let dest_window = if !target_window.is_empty() && super::windows::window_key(target_window) {
			target_window.to_owned()
		} else {
			self.windows
				.focused
				.and_then(|id| self.clients.get(&id))
				.filter(|c| {
					c.conn.kind.is_window()
						&& !c.key.every
						&& super::windows::window_key(&c.key.window)
				})
				.map(|c| c.key.window.clone())
				.unwrap_or_default()
		};

		let (task_id, run_id, cwd) = {
			let Some(pane) = self.panes.get_mut(&pane_id) else {
				return Err(format!("hidden worker pane {pane_id} not found"));
			};
			let (task_id, run_id) = match &mut pane.owner {
				PaneOwner::Carly { task_id, run_id, promoted } => {
					*promoted = true;
					(task_id.clone(), run_id.clone())
				},
				PaneOwner::User => {
					return Err(format!("pane {pane_id} is not owned by Carly"));
				},
			};
			pane.window = dest_window.clone();
			pane.state_dirty = true;
			(task_id, run_id, pane.dir().to_string_lossy().into_owned())
		};

		// Insert the existing live PTY into `dest_window`'s layout JSON as a
		// new visible tab (NEVER spawning a duplicate pane!).
		let updated_layout = insert_promoted_pane_into_layout(
			self.windows.layouts.get(&dest_window).map(String::as_str),
			pane_id,
			&cwd,
			&format!("Carly · {task_id}"),
		);
		let revision = self.windows.revise(&dest_window);
		self.windows.layouts.insert(dest_window.clone(), updated_layout.clone());
		self.saves.dirty = true;
		self.saves.relaid = true;

		// Re-list panes and relay the updated layout so attached windows show
		// the existing live PTY immediately.
		self.sync_panes();
		self.broadcast_at(
			&Reply::Layout { json: updated_layout, revision },
			None,
			&dest_window,
			|_| true,
		);
		self.tell_every(None);
		self.tell_sight();

		let now = Timestamp::now();
		let audit_id = self.carly_tasks.next_id("audit-promote");
		let _ = self.carly_tasks.board.append_audit(AuditEntry {
			id:             audit_id,
			timestamp:      now,
			host_id:        self.carly_tasks.host_id.clone(),
			trigger:        String::from("manual_takeover_promote"),
			facts_observed: vec![
				format!("pane_id={pane_id}"),
				format!("task_id={task_id}"),
				format!("run_id={run_id}"),
				format!("window={dest_window}"),
			],
			decision:       String::from("promote_carly_worker"),
			outcome:        String::from("promoted_auto_send_revoked"),
			provenance_id:  format!("owner:promote:{pane_id}"),
			proposal_id:    None,
			quiet_digest:   true,
		});
		self.carly_board_broadcast();
		Ok(dest_window)
	}

	/// Handles a [`crate::daemon::wire::Request::CarlyBoard`] RPC from client
	/// `from` (CLI, Desktop `CarlyView`, Mobile `CarlyView`, or G2).
	pub(super) fn carly_board_request(&mut self, from: u64, id: u64, op_json: &str) {
		let req = match serde_json::from_str::<CarlyBoardRequest>(op_json) {
			Ok(r) => r,
			Err(error) => {
				self.send_carly_board_reply(
					from,
					id,
					&CarlyBoardReply::Error {
						message: format!("invalid CarlyBoardRequest: {error}"),
					},
				);
				return;
			},
		};
		let now = Timestamp::now();
		match req {
			CarlyBoardRequest::Snapshot => {
				let snap = self.carly_tasks.board.snapshot(now);
				self.send_carly_board_reply(from, id, &CarlyBoardReply::Snapshot(snap));
			},
			CarlyBoardRequest::DecideProposal {
				proposal_id,
				revision,
				action_id,
				actor,
				surface,
			} => {
				// Compute live `ShaCheck` off the single-threaded daemon loop when the
				// proposal carries a `ShaLock` and the action is not a reject/defer.
				let lower = action_id.trim().to_ascii_lowercase();
				let is_non_mutating = matches!(
					lower.as_str(),
					"reject" | "dismiss" | "cancel" | "decline" | "ignore" | "defer" | "later" | "snooze"
				) || lower.starts_with("reject_")
					|| lower.starts_with("defer_");

				if !is_non_mutating
					&& let Some(lock) = self
						.carly_tasks
						.board
						.proposal(&proposal_id)
						.and_then(|p| p.sha_lock.clone())
				{
					let target_info = self.carly_tasks.sha_lock_targets.get(&proposal_id).cloned();
					let policy_rev = self.carly_tasks.policy_rev;
					let notes = Arc::clone(&self.notes);
					let spawned = stencil_thread::Builder::new(
						"carly-sha-check",
						stencil_thread::Qos::Background,
					)
					.spawn(move || {
						let result =
							compute_live_sha_check(&lock, target_info.as_ref(), policy_rev);
						notes.send(Note::CarlyTask(CarlyTaskNote::ProposalShaChecked {
							from,
							req_id: id,
							proposal_id,
							revision,
							action_id,
							actor,
							surface,
							result,
						}));
					});
					if let Err(err) = spawned {
						self.send_carly_board_reply(
							from,
							id,
							&CarlyBoardReply::Error {
								message: format!("failed to spawn live SHA check: {err}"),
							},
						);
					}
					return;
				}

				self.finish_decide_proposal(
					from,
					id,
					proposal_id,
					revision,
					action_id,
					actor,
					surface,
					None,
					now,
				);
			},
			CarlyBoardRequest::SetPaused { paused, reason } => {
				match self.carly_tasks.board.set_kill_switch(paused, reason.clone(), now) {
					Ok(()) => {
						let ks: KillSwitch = self.carly_tasks.board.kill_switch().clone();
						let audit_id = self.carly_tasks.next_id("audit-ks");
						let _ = self.carly_tasks.board.append_audit(AuditEntry {
							id:             audit_id,
							timestamp:      now,
							host_id:        self.carly_tasks.host_id.clone(),
							trigger:        String::from("kill_switch"),
							facts_observed: vec![format!("paused={paused}")],
							decision:       if paused {
								String::from("pause_background")
							} else {
								String::from("resume_background")
							},
							outcome:        reason.unwrap_or_else(|| String::from("confirmed")),
							provenance_id:  format!("owner:kill_switch:{paused}"),
							proposal_id:    None,
							quiet_digest:   true,
						});
						self.send_carly_board_reply(from, id, &CarlyBoardReply::KillSwitch(ks));
						self.carly_board_broadcast();
					},
					Err(err) => {
						self.send_carly_board_reply(
							from,
							id,
							&CarlyBoardReply::Error { message: err.to_string() },
						);
					},
				}
			},
			CarlyBoardRequest::PromoteWorker { pane_id, target_window } => {
				match self.promote_carly_worker(pane_id, &target_window) {
					Ok(dest) => {
						self.send_carly_board_reply(
							from,
							id,
							&CarlyBoardReply::Promoted { pane_id, target_window: dest },
						);
					},
					Err(message) => {
						self.send_carly_board_reply(from, id, &CarlyBoardReply::Error { message });
					},
				}
			},
		}
	}

	fn finish_decide_proposal(
		&mut self,
		from: u64,
		id: u64,
		proposal_id: String,
		revision: u64,
		action_id: String,
		actor: String,
		surface: String,
		sha_check: Option<ShaCheck>,
		now: Timestamp,
	) {
		match self.carly_tasks.board.decide_proposal(
			&proposal_id,
			revision,
			&action_id,
			&actor,
			&surface,
			sha_check.as_ref(),
			now,
		) {
			Ok(DecisionOutcome::Applied(proposal)) | Ok(DecisionOutcome::AlreadyApplied(proposal)) => {
				self.carly_tasks.sha_lock_targets.remove(&proposal.id);
				// Clear any phone E2EE notification for this resolved proposal.
				self.clear_proposal_push(&proposal.id);

				// If the owner chose `promote_worker` on a worker proposal, promote
				// the attached hidden worker pane right away.
				if matches!(action_id.as_str(), "promote_worker" | "promote")
					&& let Some(pane_id) = proposal.optional_pane
				{
					let _ = self.promote_carly_worker(pane_id, "");
				}

				let audit_id = self.carly_tasks.next_id("audit-decide");
				let _ = self.carly_tasks.board.append_audit(AuditEntry {
					id:             audit_id,
					timestamp:      now,
					host_id:        self.carly_tasks.host_id.clone(),
					trigger:        format!("proposal_decision:{surface}"),
					facts_observed: vec![
						format!("proposal_id={proposal_id}"),
						format!("rev={revision}"),
						format!("actor={actor}"),
					],
					decision:       action_id,
					outcome:        format!("{:?}", proposal.status),
					provenance_id:  format!("owner:decide:{proposal_id}:{revision}"),
					proposal_id:    Some(proposal.id.clone()),
					quiet_digest:   true,
				});
				self.send_carly_board_reply(from, id, &CarlyBoardReply::Proposal(proposal));
				self.carly_board_broadcast();
			},
			Err(err) => {
				let message = match err {
					CoordinatorError::ShaLockMismatch { detail, .. } => {
						format!("SHA-lock mismatch: {detail}")
					},
					other => other.to_string(),
				};
				self.send_carly_board_reply(from, id, &CarlyBoardReply::Error { message });
			},
		}
	}

	fn send_carly_board_reply(&mut self, to: u64, id: u64, reply: &CarlyBoardReply) {
		let Ok(result) = serde_json::to_string(reply) else {
			return;
		};
		self.send(to, &Reply::CarlyBoard { id, result });
	}

	/// Broadcasts the current [`tern_carly::coordinator::SwarmSnapshot`] to
	/// every connected window at protocol level [`wire::CARLY_SWARM_LEVEL`] or
	/// newer (`id == 0`).
	pub(super) fn carly_board_broadcast(&mut self) {
		let snap = self.carly_tasks.board.snapshot(Timestamp::now());
		let Ok(result) = serde_json::to_string(&CarlyBoardReply::Snapshot(snap)) else {
			return;
		};
		let Some(frame) = framed(&Reply::CarlyBoard { id: 0, result }) else {
			return;
		};
		for client in self.clients.values().filter(|c| {
			c.conn.ready
				&& c.conn.kind.is_window()
				&& !c.key.closed
				&& c.conn.version >= wire::CARLY_SWARM_LEVEL
		}) {
			let _ = client.conn.tx.send(frame.clone());
		}
	}
}

/// Inserts an existing live `pane_id` into `layout` JSON as a new tab and marks
/// `reveal = pane_id` so connected windows focus/display the promoted PTY
/// immediately without spawning a duplicate pane.
fn insert_promoted_pane_into_layout(
	layout: Option<&str>,
	pane_id: u64,
	cwd: &str,
	tab_name: &str,
) -> String {
	let mut doc: Value = layout
		.and_then(|raw| serde_json::from_str(raw).ok())
		.filter(Value::is_object)
		.unwrap_or_else(|| {
			json!({
				"spaces": [{ "id": 1, "name": "Main" }],
				"space": 1,
				"tabs": [],
				"active": null,
				"panes": [],
				"recent": []
			})
		});

	let obj = doc.as_object_mut().expect("layout is an object");
	let space_id = obj
		.get("space")
		.and_then(Value::as_u64)
		.filter(|&id| id != 0)
		.or_else(|| {
			obj.get("spaces")
				.and_then(Value::as_array)
				.and_then(|arr| arr.first())
				.and_then(|s| s.get("id"))
				.and_then(Value::as_u64)
		})
		.unwrap_or(1);

	let spaces = obj
		.entry("spaces")
		.or_insert_with(|| json!([{ "id": space_id, "name": "Main" }]));
	if spaces.as_array().is_some_and(|a| a.is_empty()) {
		*spaces = json!([{ "id": space_id, "name": "Main" }]);
	}
	obj.insert(String::from("space"), json!(space_id));

	let tabs = obj.entry("tabs").or_insert_with(|| json!([]));
	let next_tab_id = tabs
		.as_array()
		.and_then(|arr| arr.iter().filter_map(|t| t.get("id").and_then(Value::as_u64)).max())
		.unwrap_or(100)
		.saturating_add(1);
	if let Some(arr) = tabs.as_array_mut() {
		let already_in_tab = arr
			.iter()
			.any(|t| t.get("focus").and_then(Value::as_u64) == Some(pane_id));
		if !already_in_tab {
			arr.push(json!({
				"id": next_tab_id,
				"space": space_id,
				"name": tab_name,
				"root": { "Leaf": pane_id },
				"focus": pane_id,
				"zoomed": false
			}));
			obj.insert(String::from("active"), json!(next_tab_id));
		}
	}

	let panes = obj.entry("panes").or_insert_with(|| json!([]));
	if let Some(arr) = panes.as_array_mut()
		&& !arr
			.iter()
			.any(|p| p.get("id").and_then(Value::as_u64) == Some(pane_id))
	{
		arr.push(json!({
			"id": pane_id,
			"cwd": cwd,
			"command": null
		}));
	}
	obj.insert(String::from("reveal"), json!(pane_id));
	doc.to_string()
}

/// Ensures unused imports check stays clean if `parse_supervisor_decision` is
/// only used via tests or future direct ACP backend.
#[allow(dead_code, reason = "keeps parser import available for direct L1 backends")]
fn _keep_parser_ref(raw: &str) -> Result<SupervisorDecision, tern_carly::supervisor::SupervisorError> {
	parse_supervisor_decision(raw)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::daemon::{
		QUICK_WINDOW,
		server::{
			Store, channel,
			tests::{fed_pane, heard},
			windows::{reopens, window_key},
		},
		wire::{ClientKind, Request},
	};

	fn test_daemon() -> Daemon {
		let (_wakeup, notes) = channel().expect("channel");
		Daemon::new(Path::new("carly-test.sock"), Store::new(None), notes)
	}

	fn status_record(
		state: stencil_term::status::State,
		msg: &str,
	) -> stencil_term::status::Record {
		stencil_term::status::Record {
			id:       String::new(),
			state,
			blocker:  None,
			progress: None,
			app:      None,
			title:    None,
			msg:      Some(msg.to_owned()),
			model:    None,
			tokens:   None,
		}
	}

	#[test]
	fn attention_fanout_is_non_destructive_across_take_entered() {
		let mut daemon = test_daemon();
		fed_pane(&mut daemon, 42, "");
		let pane = daemon.panes.get_mut(&42).expect("pane");

		// Emit state transitions + OSC 133 CommandFinished + PaneExited.
		pane.attention.reported(stencil_term::status::Update {
			record:  Some(status_record(stencil_term::status::State::Working, "running tests")),
			entered: true,
		});
		pane.attention
			.record_command_finished(Some(String::from("cargo test")), Some(0), false);
		pane.attention.reported(stencil_term::status::Update {
			record:  Some(status_record(stencil_term::status::State::Done, "all green")),
			entered: true,
		});
		pane.attention.record_exited(0);

		// Simulate `push.rs` destructively consuming `take_entered()` FIRST!
		let push_entered = pane.attention.take_entered();
		assert_eq!(push_entered.len(), 2);
		assert!(pane.attention.take_entered().is_empty());

		// Carly's non-destructive cursor MUST still see every event in order!
		let (events, cursor) = pane.attention.events_since(0);
		assert_eq!(events.len(), 4, "fan-out must retain all 4 events after take_entered()");
		assert!(matches!(
			&events[0].kind,
			AttentionEventKind::StateChanged { state: AttentionState::Working, .. }
		));
		assert!(matches!(
			&events[1].kind,
			AttentionEventKind::CommandFinished { exit_status: Some(0), .. }
		));
		assert!(matches!(
			&events[2].kind,
			AttentionEventKind::StateChanged { state: AttentionState::Finished, .. }
		));
		assert!(matches!(&events[3].kind, AttentionEventKind::PaneExited { status: 0 }));

		// Subsequent read with updated cursor returns empty.
		let (more, next_cursor) = pane.attention.events_since(cursor);
		assert!(more.is_empty());
		assert_eq!(next_cursor, cursor);
	}

	#[test]
	fn carly_hidden_window_excluded_from_reopens_every_and_summary() {
		assert!(!reopens(CARLY_HIDDEN_WINDOW));
		assert!(!reopens(QUICK_WINDOW));
		assert!(reopens(""));
		assert!(reopens("2"));
		assert!(!window_key(CARLY_HIDDEN_WINDOW));

		let mut daemon = test_daemon();
		daemon.windows.layouts.insert(
			CARLY_HIDDEN_WINDOW.to_owned(),
			String::from(r#"{"spaces":[{"id":9}],"tabs":[],"panes":[{"id":900}]}"#),
		);
		daemon.windows.layouts.insert(
			String::from("2"),
			String::from(r#"{"spaces":[{"id":2}],"tabs":[],"panes":[{"id":200}]}"#),
		);

		fed_pane(&mut daemon, 900, CARLY_HIDDEN_WINDOW);
		daemon.panes.get_mut(&900).unwrap().owner = PaneOwner::Carly {
			task_id:  String::from("t-1"),
			run_id:   String::from("r-1"),
			promoted: false,
		};
		fed_pane(&mut daemon, 200, "2");

		// `detached()` and `every_layout()` must exclude `CARLY_HIDDEN_WINDOW`.
		let detached: Vec<&str> = daemon.detached().collect();
		assert!(detached.contains(&"2"));
		assert!(!detached.contains(&CARLY_HIDDEN_WINDOW));

		let every = daemon.every_layout().expect("window 2 layout present");
		assert!(every.contains("200"));
		assert!(!every.contains("900"));

		// Attention summary must exclude hidden Carly panes and `CARLY_HIDDEN_WINDOW`.
		let (tx, rx) = crate::daemon::outbox::Budget::default().channel();
		daemon.note(Note::Joined(1, tx, None));
		daemon.note(Note::Request(1, Request::Hello {
			version:  wire::VERSION,
			identity: None,
			kind:     ClientKind::Tray,
			window:   String::new(),
			fresh:    false,
			every:    false,
		}));
		daemon.note(Note::Request(1, Request::Attention { on: true }));
		let summary = heard(&rx)
			.into_iter()
			.find_map(|reply| match reply {
				Reply::Attention(summary) => Some(summary),
				_ => None,
			})
			.expect("attention summary");
		assert!(!summary.kept.iter().any(|k| k == CARLY_HIDDEN_WINDOW));
		assert!(!summary.panes.iter().any(|p| p.pane == 900));
		assert!(summary.panes.iter().any(|p| p.pane == 200));
	}

	#[test]
	fn promote_carly_worker_moves_existing_pty_and_revokes_auto_send() {
		let mut daemon = test_daemon();
		fed_pane(&mut daemon, 700, CARLY_HIDDEN_WINDOW);
		daemon.panes.get_mut(&700).unwrap().owner = PaneOwner::Carly {
			task_id:  String::from("task-audit"),
			run_id:   String::from("run-audit"),
			promoted: false,
		};

		// Before promotion: Carly can auto-send and pane is hidden.
		assert!(daemon.panes[&700].is_hidden_carly_worker());
		assert!(daemon.panes[&700].can_carly_auto_send());
		assert!(daemon.send_carly_worker_input(700, b"status\n").is_ok());
		assert_eq!(daemon.panes.len(), 1);

		// Promote into visible window "": moves existing PTY, never duplicates!
		let dest = daemon
			.promote_carly_worker(700, "")
			.expect("promote succeeds");
		assert_eq!(dest, "");
		assert_eq!(daemon.panes.len(), 1, "promotion must NOT spawn a duplicate pane");
		let pane = &daemon.panes[&700];
		assert_eq!(pane.window, "");
		assert!(!pane.is_hidden_carly_worker());
		assert!(!pane.can_carly_auto_send());
		assert_eq!(
			pane.owner,
			PaneOwner::Carly {
				task_id:  String::from("task-audit"),
				run_id:   String::from("run-audit"),
				promoted: true,
			}
		);
		assert!(
			daemon.send_carly_worker_input(700, b"auto\n").is_err(),
			"auto-send must be revoked immediately after promotion"
		);
		let layout = daemon.windows.layouts.get("").expect("layout created");
		assert!(layout.contains("700"), "promoted pane must appear in visible layout: {layout}");
		assert!(layout.contains("\"reveal\":700"), "layout must reveal promoted pane: {layout}");

		// Manual typing into another Carly-owned pane also revokes auto-send immediately.
		fed_pane(&mut daemon, 701, CARLY_HIDDEN_WINDOW);
		daemon.panes.get_mut(&701).unwrap().owner = PaneOwner::Carly {
			task_id:  String::from("task-2"),
			run_id:   String::from("run-2"),
			promoted: false,
		};
		assert!(daemon.panes[&701].can_carly_auto_send());
		let (tx, _rx) = crate::daemon::outbox::Budget::default().channel();
		daemon.note(Note::Joined(5, tx, None));
		daemon.note(Note::Request(5, Request::Hello {
			version:  wire::VERSION,
			identity: None,
			kind:     ClientKind::Window,
			window:   String::new(),
			fresh:    false,
			every:    false,
		}));
		daemon.note(Note::Request(5, Request::Input {
			pane:  701,
			bytes: bytes::Bytes::from_static(b"hi"),
		}));
		assert!(
			!daemon.panes[&701].can_carly_auto_send(),
			"manual typing must immediately revoke Carly auto-send rights"
		);
	}

	#[test]
	fn daemon_idled_out_respects_active_carly_monitors_and_runs() {
		let mut daemon = test_daemon();
		let t0 = Instant::now();
		let at = |secs: u64| t0 + Duration::from_secs(secs);

		// With an active daemon-owned Carly monitor, daemon must NOT idle out even
		// well past FIRST_CLIENT (60s) with zero windows attached!
		daemon.carly_tasks.seed_default_monitors();
		assert!(daemon.carly_tasks.keeps_daemon_alive());
		assert!(!daemon.idled_out(at(0)));
		assert!(!daemon.idled_out(at(120)));
		assert!(!daemon.idled_out(at(600)));

		// Pausing via Kill-Switch allows idle-exit cleanly after the linger window.
		daemon
			.carly_tasks
			.board
			.set_kill_switch(true, Some(String::from("paused for test")), Timestamp::now())
			.unwrap();
		assert!(!daemon.carly_tasks.keeps_daemon_alive());
		assert!(!daemon.idled_out(at(601)));
		assert!(daemon.idled_out(at(662)), "paused Carly with no windows/panes idles out");
	}

	#[test]
	fn carly_tasks_reconcile_survives_live_worker_and_reports_vanished_worker() {
		let mut daemon = test_daemon();
		let now = Timestamp::now();

		// Task 1 has a surviving live hidden pane (e.g. after Handoff).
		daemon
			.carly_tasks
			.board
			.upsert_task(Task {
				id:               String::from("task-live"),
				parent_id:        None,
				monitor_id:       None,
				host_id:          HostId::local(),
				execution_target: ExecutionTarget::LocalDaemon,
				scope_tier:       ScopeTier::Tier1PersonalAuto,
				title:            String::from("Live worker"),
				done_criteria:    String::from("verified"),
				state:            TaskState::Queued,
				delegation_depth: 1,
				provenance_id:    String::from("prov-live"),
				created_at:       now,
				updated_at:       now,
				evidence:         Vec::new(),
			})
			.unwrap();
		daemon
			.carly_tasks
			.board
			.record_run_intent(Run {
				run_id:           String::from("run-live"),
				task_id:          String::from("task-live"),
				host_id:          HostId::local(),
				execution_target: ExecutionTarget::LocalDaemon,
				owner_pane:       Some(800),
				provenance_id:    String::from("prov-live"),
				causation_id:     None,
				started_at:       now,
				finished_at:      None,
				outcome:          RunOutcome::Running,
				evidence:         Vec::new(),
				error:            None,
			})
			.unwrap();
		fed_pane(&mut daemon, 800, CARLY_HIDDEN_WINDOW);
		daemon.panes.get_mut(&800).unwrap().owner = PaneOwner::Carly {
			task_id:  String::from("task-live"),
			run_id:   String::from("run-live"),
			promoted: false,
		};

		// Task 2 has a vanished worker pane (e.g. lost across crash/restart).
		daemon
			.carly_tasks
			.board
			.upsert_task(Task {
				id:               String::from("task-lost"),
				parent_id:        None,
				monitor_id:       None,
				host_id:          HostId::local(),
				execution_target: ExecutionTarget::LocalDaemon,
				scope_tier:       ScopeTier::Tier1PersonalAuto,
				title:            String::from("Lost worker"),
				done_criteria:    String::from("verified"),
				state:            TaskState::Queued,
				delegation_depth: 1,
				provenance_id:    String::from("prov-lost"),
				created_at:       now,
				updated_at:       now,
				evidence:         Vec::new(),
			})
			.unwrap();
		daemon
			.carly_tasks
			.board
			.record_run_intent(Run {
				run_id:           String::from("run-lost"),
				task_id:          String::from("task-lost"),
				host_id:          HostId::local(),
				execution_target: ExecutionTarget::LocalDaemon,
				owner_pane:       Some(801),
				provenance_id:    String::from("prov-lost"),
				causation_id:     None,
				started_at:       now,
				finished_at:      None,
				outcome:          RunOutcome::Running,
				evidence:         Vec::new(),
				error:            None,
			})
			.unwrap();

		daemon.carly_tasks_reconcile();

		// Surviving worker stays Running; vanished worker becomes Failed + opens Proposal!
		assert_eq!(daemon.carly_tasks.board.run("run-live").unwrap().outcome, RunOutcome::Running);
		assert_eq!(daemon.carly_tasks.board.run("run-lost").unwrap().outcome, RunOutcome::Failed);
		let pending = daemon.carly_tasks.board.pending_proposals();
		assert_eq!(pending.len(), 1);
		assert_eq!(pending[0].task_id.as_deref(), Some("task-lost"));
	}

	#[test]
	fn learn_proposal_held_while_learn_pane_active_and_flushed_when_idle() {
		let mut daemon = test_daemon();
		fed_pane(&mut daemon, 55, "");
		let pane = daemon.panes.get_mut(&55).unwrap();
		pane.running = Some((String::from("tern learn razbor l0-log-odds"), Instant::now()));
		pane.attention.reported(stencil_term::status::Update {
			record:  Some(status_record(stencil_term::status::State::Working, "Учёба")),
			entered: true,
		});

		let now = Timestamp::now();
		let prop = Proposal {
			id:               String::from("prop-learn-1"),
			task_id:          None,
			rev:              1,
			host_id:          HostId::local(),
			execution_target: ExecutionTarget::LocalDaemon,
			optional_pane:    None,
			severity:         ProposalSeverity::ActionNeeded,
			title:            String::from("l0-log-odds: 6 вопросов по базовой нотации"),
			summary:          String::from("План мягкого пререквизита L0"),
			why:              String::from("L0 read-only сканер"),
			what_happened:    String::from("6 вопросов"),
			options:          vec![ProposalOption {
				id:                  String::from("open_reflection"),
				label:               String::from("Открыть разбор"),
				safe_for_g2_one_tap: false,
				is_destructive:      false,
			}],
			sha_lock:         None,
			status:           ProposalStatus::Pending,
			decision:         None,
			created_at:       now,
			expires_at:       None,
			voice_briefing:   None,
		};
		daemon.carly_tasks.held_learn_proposals.push(HeldLearnProposal {
			node_id:  String::from("l0-log-odds"),
			proposal: prop,
		});

		// While `Учёба` pane is Working, proposal MUST stay held!
		daemon.carly_flush_held_learn_proposals(Instant::now());
		assert!(daemon.carly_tasks.board.pending_proposals().is_empty());
		assert_eq!(daemon.carly_tasks.held_learn_proposals.len(), 1);

		// Once `Учёба` transitions to Idle and 3+ minutes pass, proposal flushes!
		daemon.panes.get_mut(&55).unwrap().attention.ended();
		let after_3m = Instant::now() + LEARN_IDLE_HOLD + Duration::from_secs(5);
		daemon.carly_flush_held_learn_proposals(after_3m);
		assert!(daemon.carly_tasks.held_learn_proposals.is_empty());
		assert_eq!(daemon.carly_tasks.board.pending_proposals().len(), 1);
		assert_eq!(daemon.carly_tasks.board.pending_proposals()[0].id, "prop-learn-1");
	}

	#[test]
	fn carly_board_rpc_snapshot_pause_decide_and_voice_briefing() {
		let mut daemon = test_daemon();
		let now = Timestamp::now();
		daemon
			.carly_tasks
			.board
			.open_proposal(Proposal {
				id:               String::from("prop-rpc-1"),
				task_id:          None,
				rev:              1,
				host_id:          HostId::local(),
				execution_target: ExecutionTarget::LocalDaemon,
				optional_pane:    None,
				severity:         ProposalSeverity::Urgent,
				title:            String::from("Конфликт в личной ветке"),
				summary:          String::from("main изменил тот же файл"),
				why:              String::from("Worktree Guardian проверил ветку"),
				what_happened:    String::from("Конфликт слияния в src/hud.rs"),
				options:          vec![
					ProposalOption {
						id:                  String::from("open_diff"),
						label:               String::from("Открыть сравнение"),
						safe_for_g2_one_tap: false,
						is_destructive:      false,
					},
					ProposalOption {
						id:                  String::from("defer"),
						label:               String::from("Отложить"),
						safe_for_g2_one_tap: true,
						is_destructive:      false,
					},
				],
				sha_lock:         None,
				status:           ProposalStatus::Pending,
				decision:         None,
				created_at:       now,
				expires_at:       None,
				voice_briefing:   None,
			})
			.unwrap();

		// Resolve voice briefing directly from daemon SwarmBoard.
		let purpose = daemon
			.carly_tasks
			.resolve_voice_briefing("prop-rpc-1", 1, "")
			.expect("briefing resolves");
		assert!(matches!(
			purpose,
			VoicePurpose::ProposalBriefing { ref proposal_id, revision: 1, ref script }
			if proposal_id == "prop-rpc-1" && script.contains("Конфликт")
		));

		let (tx, rx) = crate::daemon::outbox::Budget::default().channel();
		daemon.note(Note::Joined(10, tx, None));
		daemon.note(Note::Request(10, Request::Hello {
			version:  wire::VERSION,
			identity: None,
			kind:     ClientKind::Window,
			window:   String::new(),
			fresh:    false,
			every:    false,
		}));
		let hello_replies = heard(&rx);
		// Initial CarlyBoard snapshot (id == 0) is pushed immediately on Hello!
		assert!(hello_replies.iter().any(|r| matches!(
			r,
			Reply::CarlyBoard { id: 0, result }
			if matches!(
				serde_json::from_str::<CarlyBoardReply>(result),
				Ok(CarlyBoardReply::Snapshot(snap))
				if snap.pending_proposals.iter().any(|p| p.id == "prop-rpc-1")
			)
		)));

		// Pause via CarlyBoard RPC.
		let pause_op = serde_json::to_string(&CarlyBoardRequest::SetPaused {
			paused: true,
			reason: Some(String::from("testing")),
		})
		.unwrap();
		daemon.note(Note::Request(10, Request::CarlyBoard { id: 1, op: pause_op }));
		let replies = heard(&rx);
		assert!(replies.iter().any(|r| matches!(
			r,
			Reply::CarlyBoard { id: 1, result }
			if matches!(
				serde_json::from_str::<CarlyBoardReply>(result),
				Ok(CarlyBoardReply::KillSwitch(ks)) if ks.paused
			)
		)));
		// Unsolicited broadcast id == 0 also sent to connected windows.
		assert!(replies.iter().any(|r| matches!(r, Reply::CarlyBoard { id: 0, .. })));

		// Decide proposal idempotently.
		let decide_op = serde_json::to_string(&CarlyBoardRequest::DecideProposal {
			proposal_id: String::from("prop-rpc-1"),
			revision:    1,
			action_id:   String::from("defer"),
			actor:       String::from("owner"),
			surface:     String::from("g2"),
		})
		.unwrap();
		daemon.note(Note::Request(10, Request::CarlyBoard { id: 2, op: decide_op.clone() }));
		daemon.note(Note::Request(10, Request::CarlyBoard { id: 3, op: decide_op }));
		let replies = heard(&rx);
		for req_id in [2_u64, 3] {
			assert!(replies.iter().any(|r| matches!(
				r,
				Reply::CarlyBoard { id, result } if *id == req_id && matches!(
					serde_json::from_str::<CarlyBoardReply>(result),
					Ok(CarlyBoardReply::Proposal(p)) if p.status == ProposalStatus::Deferred
				)
			)));
		}
	}

	#[test]
	fn promote_normalizes_invalid_window_key_and_deferred_prune_tracks_linked_worktree() {
		let mut daemon = test_daemon();
		fed_pane(&mut daemon, 901, CARLY_HIDDEN_WINDOW);
		daemon.panes.get_mut(&901).unwrap().owner = PaneOwner::Carly {
			task_id:  String::from("task-norm"),
			run_id:   String::from("run-norm"),
			promoted: false,
		};

		// Passing non-`window_key` `"main"` must normalize to `""` (never orphan).
		let dest = daemon.promote_carly_worker(901, "main").expect("promote");
		assert_eq!(dest, "");
		assert_eq!(daemon.panes.get(&901).unwrap().window, "");
		assert!(daemon.windows.layouts.contains_key(""));
		assert!(!daemon.windows.layouts.contains_key("main"));

		// `derive_primary_repo_root` separates a linked worktree from its primary checkout.
		let report = WorktreeReport {
			repo_root:           PathBuf::from("/tmp/repo/.worktrees/feat-a"),
			git_common_dir:      PathBuf::from("/tmp/repo/.git"),
			branch:              String::from("feat/a"),
			head_sha:            String::from("aaaa"),
			target_branch:       String::from("main"),
			target_sha:          Some(String::from("bbbb")),
			worktrees:           vec![tern_carly::autopilot::WorktreeEntry {
				path:     PathBuf::from("/tmp/repo"),
				head_sha: Some(String::from("bbbb")),
				branch:   Some(String::from("main")),
				bare:     false,
				detached: false,
				locked:   false,
				prunable: false,
			}],
			dirty_paths:         Vec::new(),
			untracked_paths:     Vec::new(),
			conflicted_paths:    Vec::new(),
			stash_count:         0,
			ahead:               1,
			behind:              0,
			index_lock_present:  false,
			colliding_panes:     Vec::new(),
			recent_activity_veto: false,
			control_plane_hits:  Vec::new(),
		};
		let primary = derive_primary_repo_root(&report);
		assert_eq!(primary, PathBuf::from("/tmp/repo"));
		assert_ne!(primary, report.repo_root);

		// Integrated linked worktree populates `deferred_prunes`.
		daemon.handle_autopilot_integrated(
			String::from("task-1"),
			String::from("run-1"),
			primary,
			report.repo_root,
			Ok(IntegrationOutcome::Integrated {
				target_branch:  String::from("main"),
				old_target_sha: String::from("bbbb"),
				new_target_sha: String::from("aaaa"),
				archive_ref:    String::from("refs/carly-archive/feat-a"),
				pushed:         false,
			}),
			Timestamp::now(),
		);
		assert_eq!(daemon.carly_tasks.deferred_prunes.len(), 1);
	}

	#[test]
	fn live_sha_check_fails_closed_on_missing_target_branch_and_probes_linked_worktree() {
		let lock = ShaLock {
			actor:         String::from("owner"),
			repo_identity: String::from("/nonexistent/repo/.git"),
			source_sha:    String::from("1111"),
			target_sha:    String::from("2222"),
			action:        String::from("archive_branch"),
			policy_rev:    1,
			expires_at:    Timestamp::now(),
		};
		// Missing repo / target branch MUST fail closed (never echo `lock.target_sha`).
		assert!(compute_live_sha_check(&lock, None, 1).is_err());
		let target = ShaLockTarget {
			worktree_path: PathBuf::from("/nonexistent/worktree"),
			target_branch: String::from("nonexistent-branch"),
		};
		assert!(compute_live_sha_check(&lock, Some(&target), 1).is_err());
	}

	#[test]
	fn tier0_work_repo_blocks_spawn_worker_defense_in_depth() {
		let mut daemon = test_daemon();
		let now = Timestamp::now();
		let req = SupervisorRequest {
			request_id:            String::from("req-work-1"),
			host_id:               HostId::local(),
			monitor_id:            Some(String::from("mon-attention")),
			trigger:               String::from("work_pr_comment"),
			delta_summary:         String::from("work repo event"),
			scope_tier:            ScopeTier::Tier0WorkReadOnly,
			facts:                 vec![String::from("repo=work")],
			provenance_id:         String::from("l0:work:1"),
			remaining_daily_turns: 10,
			quota_state:           daemon.carly_tasks.board.quota_state(now),
			available_verbs:       vec![String::from("verify_worktree")],
			allowed_actions:       vec![String::from("open_diff"), String::from("defer")],
		};
		daemon.handle_supervisor_decision(
			req,
			Ok(SupervisorDecision::SpawnWorker {
				role:          String::from("astra"),
				model_hint:    None,
				prompt:        String::from("edit work repo"),
				done_criteria: String::from("done"),
				reason:        String::from("attempt on work repo"),
			}),
			now,
		);
		assert!(daemon.panes.is_empty());
	}
}
