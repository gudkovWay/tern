//! Typed personal autopilot Git verbs for [`ScopeTier::Tier1PersonalAuto`].
//!
//! Background L1 Helium NEVER receives arbitrary `bash` or `write` tools.
//! Every personal repository mutation flows through one of these narrow,
//! policy-gated, mutex-serialized Rust verbs:
//!
//! - [`verify_worktree`]: read-only diagnostic snapshot + collision checks
//! - [`archive_ref`]: writes `refs/carly-archive/<ts>-<branch>` safety backup
//! - [`gc_archive_refs`]: prunes `refs/carly-archive/*` older than 30 days
//! - [`integrate_to_main`]: provenance-verified, temp-worktree-checked fast-forward
//! - [`apply_profile`]: bounded declarative profile refresh (no shell)
//! - [`prune_worktree`]: deferred cleanup (default 6h retention, never dirty)

use std::{
	collections::BTreeMap,
	fs, io,
	path::{Path, PathBuf},
	process::{Command, Stdio},
	sync::{Arc, OnceLock},
	thread,
	time::{Duration, Instant, SystemTime},
};

use jiff::{SignedDuration, Timestamp};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::policy::{
	Classification, ControlPlaneReason, ScopeTier, WorkRepoClassifier, control_plane_hit,
};

/// Default retention before an integrated, clean, inactive linked worktree may
/// be pruned (6 hours).
pub const DEFAULT_PRUNE_MIN_AGE: Duration = Duration::from_secs(6 * 3600);

/// Default retention for `refs/carly-archive/*` backup refs (30 days).
pub const DEFAULT_ARCHIVE_RETENTION: Duration = Duration::from_secs(30 * 86400);

/// Default recent-file-modification veto window (5 minutes) to avoid colliding
/// with a user or agent actively touching the repository.
pub const DEFAULT_RECENT_MTIME_VETO: Duration = Duration::from_secs(5 * 60);

/// Global per-repository mutex map keyed by canonical `git-common-dir`.
static REPO_LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();

fn repo_mutex(git_common_dir: &Path) -> Arc<Mutex<()>> {
	let map = REPO_LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
	let mut guard = map.lock();
	Arc::clone(
		guard
			.entry(git_common_dir.to_path_buf())
			.or_insert_with(|| Arc::new(Mutex::new(()))),
	)
}

/// Errors returned by typed autopilot verbs.
#[derive(Debug, thiserror::Error)]
pub enum AutopilotError {
	/// Filesystem I/O failure.
	#[error(transparent)]
	Io(#[from] io::Error),
	/// A git subprocess failed unexpectedly.
	#[error("git {args} failed: {stderr}")]
	Git {
		/// Arguments passed to `git`.
		args:   String,
		/// Trimmed stderr output.
		stderr: String,
	},
	/// Target path is not a valid git repository or worktree.
	#[error("not a git repository: {0}")]
	NotAGitRepo(PathBuf),
	/// Invalid argument supplied to a typed verb.
	#[error("{0}")]
	InvalidInput(String),
	/// Bounded command timed out.
	#[error("command `{program}` timed out after {timeout:?}")]
	TimedOut {
		/// Program name.
		program: String,
		/// Elapsed timeout limit.
		timeout: Duration,
	},
}

/// Live terminal pane metadata used for active-session collision detection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivePaneInfo {
	/// Tern pane identifier.
	pub pane_id: u64,
	/// Pane working directory.
	pub cwd:     PathBuf,
	/// Whether the pane currently holds focus.
	pub focused: bool,
	/// Whether a foreground command or agent is running in the pane.
	pub busy:    bool,
}

/// Options controlling [`verify_worktree`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyOptions {
	/// Target branch used for ahead/behind calculations (default `"main"`).
	pub target_branch:     String,
	/// Veto mutations when worktree files or git index were modified within
	/// this duration (default [`DEFAULT_RECENT_MTIME_VETO`], 5 minutes).
	pub recent_mtime_veto: Duration,
}

impl Default for VerifyOptions {
	fn default() -> Self {
		Self {
			target_branch:     String::from("main"),
			recent_mtime_veto: DEFAULT_RECENT_MTIME_VETO,
		}
	}
}

/// One entry parsed from `git worktree list --porcelain`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeEntry {
	/// Worktree filesystem path.
	pub path:     PathBuf,
	/// Current checked-out HEAD SHA, if present.
	pub head_sha: Option<String>,
	/// Short branch name (`refs/heads/<name>` stripped), if on a branch.
	pub branch:   Option<String>,
	/// Whether this entry is bare.
	pub bare:     bool,
	/// Whether HEAD is detached.
	pub detached: bool,
	/// Whether the worktree is locked by git.
	pub locked:   bool,
	/// Whether git considers this worktree prunable.
	pub prunable: bool,
}

/// Structured read-only diagnostic report returned by [`verify_worktree`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeReport {
	/// Canonical root of the inspected worktree.
	pub repo_root:           PathBuf,
	/// Canonical shared `git-common-dir`.
	pub git_common_dir:      PathBuf,
	/// Current branch name (or `"HEAD"` when detached).
	pub branch:              String,
	/// Current `HEAD` commit SHA.
	pub head_sha:            String,
	/// Target integration branch name (e.g. `"main"`).
	pub target_branch:       String,
	/// Resolved SHA of `target_branch`, if the branch exists.
	pub target_sha:          Option<String>,
	/// All worktrees attached to this repository.
	pub worktrees:           Vec<WorktreeEntry>,
	/// Modified/staged/deleted tracked paths relative to `repo_root`.
	pub dirty_paths:         Vec<PathBuf>,
	/// Untracked paths relative to `repo_root`.
	pub untracked_paths:     Vec<PathBuf>,
	/// Unmerged/conflicted paths relative to `repo_root`.
	pub conflicted_paths:    Vec<PathBuf>,
	/// Number of git stash entries.
	pub stash_count:         usize,
	/// Commits in `HEAD` ahead of `target_branch`.
	pub ahead:               u32,
	/// Commits in `target_branch` ahead of `HEAD`.
	pub behind:              u32,
	/// Whether `.git/index.lock` currently exists.
	pub index_lock_present:  bool,
	/// Live Tern pane IDs colliding with this repository's `git_common_dir`.
	pub colliding_panes:     Vec<u64>,
	/// Whether recent filesystem activity (`mtime < recent_mtime_veto`) vetoed
	/// autonomous action.
	pub recent_activity_veto: bool,
	/// Any dirty/untracked/branch paths hitting the control-plane guard.
	pub control_plane_hits:  Vec<(PathBuf, ControlPlaneReason)>,
}

impl WorktreeReport {
	/// Whether the worktree has zero dirty, untracked, conflicted, or stashed
	/// state.
	pub const fn is_clean(&self) -> bool {
		self.dirty_paths.is_empty()
			&& self.untracked_paths.is_empty()
			&& self.conflicted_paths.is_empty()
			&& self.stash_count == 0
	}

	/// Whether an active session, index lock, or recent write collision was
	/// detected.
	pub const fn has_collision(&self) -> bool {
		self.index_lock_present
			|| !self.colliding_panes.is_empty()
			|| self.recent_activity_veto
	}
}

/// Inspects a git worktree read-only: enumerates worktrees, porcelain status,
/// ahead/behind, stashes, `.git/index.lock`, active-pane collisions, recent
/// `mtime` veto, and control-plane path hits.
pub fn verify_worktree(
	repo_path: &Path,
	active_panes: &[ActivePaneInfo],
	options: &VerifyOptions,
) -> Result<WorktreeReport, AutopilotError> {
	let canonical_in = fs::canonicalize(repo_path)?;
	let repo_root_raw = git_stdout(&canonical_in, &["rev-parse", "--show-toplevel"])
		.map_err(|_| AutopilotError::NotAGitRepo(canonical_in.clone()))?;
	let repo_root = fs::canonicalize(repo_root_raw.trim())?;
	let common_dir = resolve_git_common_dir(&repo_root)?;
	let head_sha = git_stdout(&repo_root, &["rev-parse", "HEAD"])?.trim().to_owned();
	let branch = git_stdout(&repo_root, &["rev-parse", "--abbrev-ref", "HEAD"])?
		.trim()
		.to_owned();

	let target_ref = format!("refs/heads/{}", options.target_branch);
	let target_sha = git_stdout(&repo_root, &["rev-parse", "--verify", &target_ref])
		.ok()
		.map(|s| s.trim().to_owned())
		.filter(|s| !s.is_empty());

	let (ahead, behind) = if let Some(ref target) = target_sha {
		let range = format!("{target}...{head_sha}");
		let counts = git_stdout(&repo_root, &["rev-list", "--left-right", "--count", &range])
			.unwrap_or_default();
		parse_left_right_counts(&counts)
	} else {
		(0, 0)
	};

	let wt_raw = git_stdout(&repo_root, &["worktree", "list", "--porcelain"])?;
	let worktrees = parse_worktree_porcelain(&wt_raw);

	let status_raw = git_stdout(&repo_root, &["status", "--porcelain=v1", "-uall"])?;
	let (dirty_paths, untracked_paths, conflicted_paths) = parse_status_porcelain(&status_raw);

	let stash_raw = git_stdout(&repo_root, &["stash", "list"]).unwrap_or_default();
	let stash_count = stash_raw.lines().filter(|l| !l.trim().is_empty()).count();

	// Check `.git/index.lock` in both shared git_common_dir and worktree git_dir.
	let git_dir = resolve_git_dir(&repo_root)?;
	let index_lock_present =
		common_dir.join("index.lock").exists() || git_dir.join("index.lock").exists();

	let mut colliding_panes = Vec::new();
	for pane in active_panes {
		if pane_collides_with_repo(pane, &common_dir, &repo_root) {
			colliding_panes.push(pane.pane_id);
		}
	}

	let recent_activity_veto = if options.recent_mtime_veto.is_zero() {
		false
	} else {
		has_recent_activity(&repo_root, &git_dir, options.recent_mtime_veto)
	};

	let mut control_plane_hits = Vec::new();
	for path in dirty_paths
		.iter()
		.chain(untracked_paths.iter())
		.chain(conflicted_paths.iter())
	{
		if let Some(hit) = control_plane_hit(path, Some(&repo_root)) {
			control_plane_hits.push((path.clone(), hit));
		}
	}
	if let Some(ref target) = target_sha
		&& target != &head_sha
		&& let Ok(diff_out) =
			git_stdout(&repo_root, &["diff", "--name-only", &format!("{target}..{head_sha}")])
	{
		for line in diff_out.lines().filter(|l| !l.trim().is_empty()) {
			let rel = PathBuf::from(line.trim());
			if let Some(hit) = control_plane_hit(&rel, Some(&repo_root))
				&& !control_plane_hits.iter().any(|(p, _)| p == &rel)
			{
				control_plane_hits.push((rel, hit));
			}
		}
	}

	Ok(WorktreeReport {
		repo_root,
		git_common_dir: common_dir,
		branch,
		head_sha,
		target_branch: options.target_branch.clone(),
		target_sha,
		worktrees,
		dirty_paths,
		untracked_paths,
		conflicted_paths,
		stash_count,
		ahead,
		behind,
		index_lock_present,
		colliding_panes,
		recent_activity_veto,
		control_plane_hits,
	})
}

/// Verified result of writing a backup ref under `refs/carly-archive/*`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveRefResult {
	/// Full ref name (`refs/carly-archive/<YYYYMMDDTHHMMSSZ>-<branch>`).
	pub ref_name: String,
	/// Verified target commit SHA.
	pub sha:      String,
}

/// Writes and verifies a safety archive ref `refs/carly-archive/<ts>-<branch>`
/// pointing to `sha` before any integration cleanup or worktree pruning.
pub fn archive_ref(
	repo_root: &Path,
	branch: &str,
	sha: &str,
	now: Timestamp,
) -> Result<ArchiveRefResult, AutopilotError> {
	let sha = sha.trim();
	if sha.is_empty() {
		return Err(AutopilotError::InvalidInput(String::from("archive_ref requires non-empty sha")));
	}
	let resolved_sha = git_stdout(repo_root, &["rev-parse", "--verify", &format!("{sha}^{{commit}}")])?
		.trim()
		.to_owned();
	let ts_prefix = format_archive_timestamp(now);
	let safe_branch = sanitize_ref_segment(branch);
	let ref_name = format!("refs/carly-archive/{ts_prefix}-{safe_branch}");

	git_run(repo_root, &["update-ref", &ref_name, &resolved_sha])?;
	let verified = git_stdout(repo_root, &["rev-parse", "--verify", &ref_name])?
		.trim()
		.to_owned();
	if verified != resolved_sha {
		return Err(AutopilotError::Git {
			args:   format!("rev-parse --verify {ref_name}"),
			stderr: format!("expected {resolved_sha}, verified {verified}"),
		});
	}
	Ok(ArchiveRefResult { ref_name, sha: resolved_sha })
}

/// Garbage-collects `refs/carly-archive/*` backup refs older than `max_age`
/// (default [`DEFAULT_ARCHIVE_RETENTION`], 30 days). Returns deleted ref names.
pub fn gc_archive_refs(
	repo_root: &Path,
	max_age: Duration,
	now: Timestamp,
) -> Result<Vec<String>, AutopilotError> {
	let max_age_signed = SignedDuration::try_from(max_age)
		.map_err(|e| AutopilotError::InvalidInput(format!("invalid max_age duration: {e}")))?;
	let raw = git_stdout(
		repo_root,
		&["for-each-ref", "--format=%(refname) %(committerdate:unix)", "refs/carly-archive"],
	)?;
	let mut deleted = Vec::new();
	for line in raw.lines() {
		let mut parts = line.split_whitespace();
		let Some(ref_name) = parts.next() else {
			continue;
		};
		let fallback_unix = parts.next().and_then(|s| s.parse::<i64>().ok());
		let ref_ts = parse_archive_ref_timestamp(ref_name)
			.or_else(|| fallback_unix.and_then(|sec| Timestamp::from_second(sec).ok()));
		let Some(created_at) = ref_ts else {
			continue;
		};
		if now.duration_since(created_at) >= max_age_signed {
			git_run(repo_root, &["update-ref", "-d", ref_name])?;
			deleted.push(ref_name.to_owned());
		}
	}
	Ok(deleted)
}

/// Provenance proof verifying that a clean branch belongs to a completed task
/// (`clean != ready`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchProvenance {
	/// Completed task id that produced this branch.
	pub task_id:             String,
	/// Expected HEAD commit SHA produced by the task.
	pub expected_source_sha: String,
	/// Optional expected base SHA of `target_branch`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub expected_base_sha:   Option<String>,
	/// Explicitly confirmed origin (must be `true` for auto-integration).
	pub verified_origin:     bool,
}

/// Request parameters for [`integrate_to_main`].
#[derive(Clone, Debug)]
pub struct IntegrateRequest {
	/// Path to the personal worktree to integrate.
	pub worktree_path:     PathBuf,
	/// Target branch to fast-forward (default `"main"`).
	pub target_branch:     String,
	/// Verified provenance tying this branch to a completed task.
	pub provenance:        Option<BranchProvenance>,
	/// Optional verification command executed inside a clean temporary worktree
	/// (explicit argv, NEVER a shell string).
	pub verify_cmd:        Option<Vec<String>>,
	/// Optional remote name to push after safe fast-forward (e.g. `"origin"`).
	pub push_remote:       Option<String>,
	/// Live Tern panes for active-session collision detection.
	pub active_panes:      Vec<ActivePaneInfo>,
	/// Recent file modification veto window (default 5 minutes).
	pub recent_mtime_veto: Duration,
	/// Current timestamp for archive ref naming.
	pub now:               Timestamp,
}

/// Structured outcome of [`integrate_to_main`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationOutcome {
	/// Branch was verified in a clean temporary worktree, fast-forwarded onto
	/// `target_branch`, backed up to `refs/carly-archive/*`, and optionally
	/// pushed.
	Integrated {
		/// Updated target branch name.
		target_branch:  String,
		/// Previous target branch SHA.
		old_target_sha: String,
		/// New target branch SHA.
		new_target_sha: String,
		/// Verified backup ref under `refs/carly-archive/*`.
		archive_ref:    String,
		/// Whether `git push` succeeded to the requested remote.
		pushed:         bool,
	},
	/// Branch was already merged into `target_branch` (no-op).
	AlreadyUpToDate {
		/// Target branch name.
		target_branch: String,
		/// Current SHA.
		sha:           String,
	},
	/// Refused because the repository classified as Tier 0 work/unknown.
	RejectedWorkRepo(Classification),
	/// Deferred because an active pane, `.git/index.lock`, or recent edit
	/// collided with this repository.
	DeferredCollision {
		/// Concise collision explanation.
		reason: String,
	},
	/// Stopped safely without mutating `main`; caller should open an
	/// owner-confirmed `Proposal`.
	NeedsProposal {
		/// Machine reason code (e.g. `"dirty_worktree"`, `"unverified_provenance"`,
		/// `"control_plane_path"`, `"non_fast_forward"`, `"dirty_root_checkout"`,
		/// `"verification_failed"`).
		code:   String,
		/// Human-readable diagnostic detail.
		reason: String,
	},
}

/// RAII guard for Carly's temporary integration worktree: ALWAYS removes the
/// temporary worktree immediately when dropped (even on verification failure).
struct TempWorktree {
	repo_root: PathBuf,
	path:      PathBuf,
}

impl TempWorktree {
	fn create(repo_root: &Path, sha: &str) -> Result<Self, AutopilotError> {
		let base = std::env::temp_dir().join("tern-carly-integrate");
		fs::create_dir_all(&base)?;
		let unique = format!(
			"wt-{}-{}-{}",
			std::process::id(),
			Timestamp::now().as_nanosecond(),
			&sha[..sha.len().min(8)]
		);
		let path = base.join(unique);
		git_run(
			repo_root,
			&["worktree", "add", "--detach", path.to_string_lossy().as_ref(), sha],
		)?;
		Ok(Self { repo_root: repo_root.to_path_buf(), path })
	}
}

impl Drop for TempWorktree {
	fn drop(&mut self) {
		let _ = git_run(
			&self.repo_root,
			&["worktree", "remove", "--force", self.path.to_string_lossy().as_ref()],
		);
		let _ = fs::remove_dir_all(&self.path);
		let _ = git_run(&self.repo_root, &["worktree", "prune"]);
	}
}

/// Safely integrates a verified personal branch onto `main` (or `target_branch`)
/// without ever clobbering a dirty root checkout or bypassing work-repo /
/// control-plane / provenance / collision invariants.
pub fn integrate_to_main(
	classifier: &WorkRepoClassifier,
	req: &IntegrateRequest,
) -> Result<IntegrationOutcome, AutopilotError> {
	// 1. Fail-closed work vs personal scope classification.
	let classification = classifier.classify_repo(&req.worktree_path);
	if classification.tier != ScopeTier::Tier1PersonalAuto {
		return Ok(IntegrationOutcome::RejectedWorkRepo(classification));
	}

	// 2. Provenance check (`clean != ready`).
	let Some(provenance) = &req.provenance else {
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("unverified_provenance"),
			reason: String::from(
				"Ветка не имеет подтверждённого происхождения задачи — требуется ручное решение",
			),
		});
	};
	if !provenance.verified_origin || provenance.task_id.trim().is_empty() {
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("unverified_provenance"),
			reason: String::from("Происхождение ветки не подтверждено завершённой задачей"),
		});
	}

	let canonical_wt = fs::canonicalize(&req.worktree_path)?;
	let common_dir = resolve_git_common_dir(&canonical_wt)?;
	let lock = repo_mutex(&common_dir);
	let _guard = lock.lock();

	// 3. Full worktree verification under per-repo mutex.
	let report = verify_worktree(&canonical_wt, &req.active_panes, &VerifyOptions {
		target_branch:     req.target_branch.clone(),
		recent_mtime_veto: req.recent_mtime_veto,
	})?;

	if report.has_collision() {
		return Ok(IntegrationOutcome::DeferredCollision {
			reason: format!(
				"Коллизия с активной сессией (panes={:?}, index_lock={}, recent_mtime={})",
				report.colliding_panes, report.index_lock_present, report.recent_activity_veto
			),
		});
	}

	if !report.is_clean() {
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("dirty_worktree"),
			reason: format!(
				"Worktree грязный: dirty={}, untracked={}, conflicted={}, stashes={}",
				report.dirty_paths.len(),
				report.untracked_paths.len(),
				report.conflicted_paths.len(),
				report.stash_count
			),
		});
	}

	if report.head_sha != provenance.expected_source_sha {
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("sha_drift"),
			reason: format!(
				"HEAD ветки изменился ({} != ожидаемого {})",
				report.head_sha, provenance.expected_source_sha
			),
		});
	}

	let Some(target_sha) = report.target_sha.clone() else {
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("missing_target_branch"),
			reason: format!("Целевая ветка `{}` не найдена", req.target_branch),
		});
	};

	if let Some(expected_base) = &provenance.expected_base_sha
		&& expected_base != &target_sha
	{
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("target_moved"),
			reason: format!(
				"Целевая ветка `{}` сдвинулась ({target_sha} != {expected_base})",
				req.target_branch
			),
		});
	}

	if !report.control_plane_hits.is_empty() {
		let files: Vec<String> = report
			.control_plane_hits
			.iter()
			.map(|(p, r)| format!("{} ({r:?})", p.display()))
			.collect();
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("control_plane_path"),
			reason: format!("Затронуты защищённые control-plane пути: {}", files.join(", ")),
		});
	}

	if target_sha == report.head_sha {
		return Ok(IntegrationOutcome::AlreadyUpToDate {
			target_branch: req.target_branch.clone(),
			sha:           target_sha,
		});
	}

	// 4. Verify fast-forwardability (`target_sha` must be an ancestor of `head_sha`).
	if !git_is_ancestor(&report.repo_root, &target_sha, &report.head_sha)? {
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("non_fast_forward"),
			reason: format!(
				"Ветка `{}` разошлась с `{}` — требуется rebase/merge вручную",
				report.branch, req.target_branch
			),
		});
	}

	// 5. Inspect any worktree currently checked out on `target_branch` BEFORE
	// touching refs so we never clobber a dirty root checkout.
	let target_checkout = find_worktree_on_branch(&report.worktrees, &req.target_branch);
	if let Some(target_wt) = &target_checkout {
		let target_status = git_stdout(&target_wt.path, &["status", "--porcelain=v1", "-uall"])?;
		if !target_status.trim().is_empty() {
			return Ok(IntegrationOutcome::NeedsProposal {
				code:   String::from("dirty_root_checkout"),
				reason: format!(
					"Основной checkout `{}` на ветке `{}` содержит незакоммиченные правки",
					target_wt.path.display(),
					req.target_branch
				),
			});
		}
	}

	// 6. Create temporary clean integration worktree (immediately cleaned up on drop).
	let temp_wt = TempWorktree::create(&report.repo_root, &report.head_sha)?;
	if let Some(argv) = &req.verify_cmd {
		let Some((program, args)) = argv.split_first() else {
			return Err(AutopilotError::InvalidInput(String::from("verify_cmd cannot be empty")));
		};
		let output = Command::new(program)
			.args(args)
			.current_dir(&temp_wt.path)
			.output()?;
		if !output.status.success() {
			let stderr = String::from_utf8_lossy(&output.stderr);
			let stdout = String::from_utf8_lossy(&output.stdout);
			let detail = if stderr.trim().is_empty() { stdout.trim() } else { stderr.trim() };
			return Ok(IntegrationOutcome::NeedsProposal {
				code:   String::from("verification_failed"),
				reason: format!(
					"Проверка `{program}` завершилась с ошибкой: {}",
					truncate_chars(detail, 240)
				),
			});
		}
	}

	// 7. Re-verify HEAD and target branch before updating refs (TOCTOU guard).
	let current_head = git_stdout(&report.repo_root, &["rev-parse", "HEAD"])?
		.trim()
		.to_owned();
	let target_ref = format!("refs/heads/{}", req.target_branch);
	let current_target = git_stdout(&report.repo_root, &["rev-parse", "--verify", &target_ref])?
		.trim()
		.to_owned();
	if current_head != report.head_sha || current_target != target_sha {
		return Ok(IntegrationOutcome::NeedsProposal {
			code:   String::from("concurrent_ref_move"),
			reason: String::from("Ветка или main изменились во время проверки — повторите позже"),
		});
	}

	// 8. Safely fast-forward target branch.
	if let Some(target_wt) = &target_checkout {
		// Re-check cleanliness right before ff-only merge in the root checkout.
		let target_status = git_stdout(&target_wt.path, &["status", "--porcelain=v1", "-uall"])?;
		if !target_status.trim().is_empty() {
			return Ok(IntegrationOutcome::NeedsProposal {
				code:   String::from("dirty_root_checkout"),
				reason: String::from("Основной checkout стал грязным до fast-forward"),
			});
		}
		git_run(&target_wt.path, &["merge", "--ff-only", &report.head_sha])?;
	} else {
		git_run(
			&report.repo_root,
			&["update-ref", &target_ref, &report.head_sha, &target_sha],
		)?;
	}

	// 9. Write safety archive ref under `refs/carly-archive/*`.
	let archived = archive_ref(&report.repo_root, &report.branch, &report.head_sha, req.now)?;

	// Explicitly drop temp integration worktree right after delivery confirmation.
	drop(temp_wt);

	// 10. Optional push.
	let pushed = if let Some(remote) = &req.push_remote {
		git_run(&report.repo_root, &["push", remote, &req.target_branch])?;
		true
	} else {
		false
	};

	Ok(IntegrationOutcome::Integrated {
		target_branch:  req.target_branch.clone(),
		old_target_sha: target_sha,
		new_target_sha: report.head_sha,
		archive_ref:    archived.ref_name,
		pushed,
	})
}

/// Result of [`apply_profile`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileApplyResult {
	/// Program executed.
	pub program:   String,
	/// Exit code returned (`0` on success).
	pub exit_code: i32,
	/// Bounded captured stdout.
	pub stdout:    String,
	/// Bounded captured stderr.
	pub stderr:    String,
}

/// Runs a bounded, declarative profile refresh command (explicit executable +
/// arguments, no shell interpolation) with timeout and exit verification.
pub fn apply_profile(
	program: &str,
	args: &[String],
	cwd: &Path,
	timeout: Duration,
) -> Result<ProfileApplyResult, AutopilotError> {
	if program.trim().is_empty() {
		return Err(AutopilotError::InvalidInput(String::from("profile program cannot be empty")));
	}
	let mut child = Command::new(program)
		.args(args)
		.current_dir(cwd)
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped())
		.spawn()?;

	let deadline = Instant::now() + timeout;
	loop {
		if child.try_wait()?.is_some() {
			break;
		}
		if Instant::now() >= deadline {
			let _ = child.kill();
			let _ = child.wait();
			return Err(AutopilotError::TimedOut { program: program.to_owned(), timeout });
		}
		thread::sleep(Duration::from_millis(15));
	}

	let output = child.wait_with_output()?;
	let exit_code = output.status.code().unwrap_or(-1);
	Ok(ProfileApplyResult {
		program:   program.to_owned(),
		exit_code,
		stdout:    truncate_chars(String::from_utf8_lossy(&output.stdout).trim(), 4096),
		stderr:    truncate_chars(String::from_utf8_lossy(&output.stderr).trim(), 4096),
	})
}

/// Request parameters for deferred [`prune_worktree`].
#[derive(Clone, Debug)]
pub struct PruneWorktreeRequest {
	/// Main repository root.
	pub repo_root:         PathBuf,
	/// Linked worktree path to prune (never the primary checkout).
	pub worktree_path:     PathBuf,
	/// Target branch confirming integration (default `"main"`).
	pub target_branch:     String,
	/// Required `refs/carly-archive/*` ref name previously written by
	/// [`archive_ref`].
	pub archive_ref:       Option<String>,
	/// Timestamp when the worktree was confirmed integrated.
	pub integrated_at:     Timestamp,
	/// Minimum retention window before pruning (default [`DEFAULT_PRUNE_MIN_AGE`],
	/// 6 hours).
	pub min_age:           Duration,
	/// Live Tern panes for active-session collision check.
	pub active_panes:      Vec<ActivePaneInfo>,
	/// Recent file modification veto window (default 5 minutes).
	pub recent_mtime_veto: Duration,
	/// Current timestamp.
	pub now:               Timestamp,
}

/// Result of [`prune_worktree`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PruneOutcome {
	/// Worktree passed every safety invariant and was cleanly removed.
	Pruned {
		/// Removed worktree path.
		worktree_path: PathBuf,
		/// Verified archive ref preserved in the repo.
		archive_ref:   String,
	},
	/// Worktree is younger than `min_age` (default 6h) — kept for now.
	DeferredTooYoung {
		/// Remaining wait duration in seconds.
		remaining_secs: i64,
	},
	/// Worktree was NOT removed because a safety invariant failed.
	Refused {
		/// Machine reason code (`"work_repo"`, `"primary_worktree"`,
		/// `"missing_archive_ref"`, `"archive_ref_mismatch"`, `"not_integrated"`,
		/// `"dirty_worktree"`, `"collision"`).
		code:   String,
		/// Human-readable diagnostic explanation.
		reason: String,
	},
}

/// Separate deferred worktree pruner. REFUSES dirty/untracked worktrees,
/// missing/unverified `refs/carly-archive/*`, unmerged commits, work repos,
/// primary checkouts, active-pane collisions, or worktrees younger than 6h.
pub fn prune_worktree(
	classifier: &WorkRepoClassifier,
	req: &PruneWorktreeRequest,
) -> Result<PruneOutcome, AutopilotError> {
	let classification = classifier.classify_repo(&req.worktree_path);
	if classification.tier != ScopeTier::Tier1PersonalAuto {
		return Ok(PruneOutcome::Refused {
			code:   String::from("work_repo"),
			reason: format!("Нельзя удалять worktree рабочего/неизвестного репо ({:?})", classification.reason),
		});
	}

	let canon_repo = fs::canonicalize(&req.repo_root)?;
	let canon_wt = fs::canonicalize(&req.worktree_path)?;
	if canon_wt == canon_repo {
		return Ok(PruneOutcome::Refused {
			code:   String::from("primary_worktree"),
			reason: String::from("Запрещено удалять основной checkout репозитория"),
		});
	}

	let Some(archive_ref_name) = req
		.archive_ref
		.as_deref()
		.map(str::trim)
		.filter(|s| s.starts_with("refs/carly-archive/"))
	else {
		return Ok(PruneOutcome::Refused {
			code:   String::from("missing_archive_ref"),
			reason: String::from("Нет подтверждённого refs/carly-archive/* — удаление запрещено"),
		});
	};

	let min_age_signed = SignedDuration::try_from(req.min_age)
		.map_err(|e| AutopilotError::InvalidInput(format!("invalid min_age: {e}")))?;
	let elapsed = req.now.duration_since(req.integrated_at);
	if elapsed < min_age_signed {
		return Ok(PruneOutcome::DeferredTooYoung {
			remaining_secs: (min_age_signed - elapsed).as_secs().max(0),
		});
	}

	let common_dir = resolve_git_common_dir(&canon_wt)?;
	let lock = repo_mutex(&common_dir);
	let _guard = lock.lock();

	let report = verify_worktree(&canon_wt, &req.active_panes, &VerifyOptions {
		target_branch:     req.target_branch.clone(),
		recent_mtime_veto: req.recent_mtime_veto,
	})?;

	if report.has_collision() {
		return Ok(PruneOutcome::Refused {
			code:   String::from("collision"),
			reason: String::from("Worktree занят активной панелью или недавно изменялся"),
		});
	}

	if !report.is_clean() {
		return Ok(PruneOutcome::Refused {
			code:   String::from("dirty_worktree"),
			reason: format!(
				"Отказ: worktree содержит грязные/untracked файлы (dirty={}, untracked={}, stashes={})",
				report.dirty_paths.len(),
				report.untracked_paths.len(),
				report.stash_count
			),
		});
	}

	// Verify archive ref exists on disk and points to this worktree's HEAD SHA.
	let Ok(archived_sha) = git_stdout(&canon_repo, &["rev-parse", "--verify", archive_ref_name]) else {
		return Ok(PruneOutcome::Refused {
			code:   String::from("missing_archive_ref"),
			reason: format!("Архивная ссылка `{archive_ref_name}` отсутствует в репозитории"),
		});
	};
	if archived_sha.trim() != report.head_sha {
		return Ok(PruneOutcome::Refused {
			code:   String::from("archive_ref_mismatch"),
			reason: format!(
				"Архивная ссылка указывает на {}, а worktree HEAD на {}",
				archived_sha.trim(),
				report.head_sha
			),
		});
	}

	// Confirm HEAD is already an ancestor of target_branch.
	let Some(target_sha) = &report.target_sha else {
		return Ok(PruneOutcome::Refused {
			code:   String::from("not_integrated"),
			reason: format!("Целевая ветка `{}` не найдена", req.target_branch),
		});
	};
	if !git_is_ancestor(&canon_repo, &report.head_sha, target_sha)? {
		return Ok(PruneOutcome::Refused {
			code:   String::from("not_integrated"),
			reason: String::from("Коммит worktree не найден в истории целевой ветки"),
		});
	}

	// Remove cleanly WITHOUT `--force` so git itself double-checks cleanliness.
	git_run(&canon_repo, &["worktree", "remove", canon_wt.to_string_lossy().as_ref()])?;
	Ok(PruneOutcome::Pruned {
		worktree_path: canon_wt,
		archive_ref:   archive_ref_name.to_owned(),
	})
}

fn git_stdout(dir: &Path, args: &[&str]) -> Result<String, AutopilotError> {
	let output = Command::new("git").arg("-C").arg(dir).args(args).output()?;
	if !output.status.success() {
		return Err(AutopilotError::Git {
			args:   args.join(" "),
			stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
		});
	}
	Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn git_run(dir: &Path, args: &[&str]) -> Result<(), AutopilotError> {
	git_stdout(dir, args).map(|_| ())
}

fn git_is_ancestor(dir: &Path, ancestor: &str, descendant: &str) -> Result<bool, AutopilotError> {
	let status = Command::new("git")
		.arg("-C")
		.arg(dir)
		.args(["merge-base", "--is-ancestor", ancestor, descendant])
		.status()?;
	match status.code() {
		Some(0) => Ok(true),
		Some(1) => Ok(false),
		_ => Err(AutopilotError::Git {
			args:   format!("merge-base --is-ancestor {ancestor} {descendant}"),
			stderr: format!("unexpected exit status {status}"),
		}),
	}
}

fn resolve_git_common_dir(dir: &Path) -> Result<PathBuf, AutopilotError> {
	let raw = git_stdout(dir, &["rev-parse", "--git-common-dir"])?
		.trim()
		.to_owned();
	let path = PathBuf::from(raw);
	let joined = if path.is_absolute() { path } else { dir.join(path) };
	Ok(fs::canonicalize(joined)?)
}

fn resolve_git_dir(dir: &Path) -> Result<PathBuf, AutopilotError> {
	let raw = git_stdout(dir, &["rev-parse", "--git-dir"])?
		.trim()
		.to_owned();
	let path = PathBuf::from(raw);
	let joined = if path.is_absolute() { path } else { dir.join(path) };
	Ok(fs::canonicalize(joined)?)
}

fn pane_collides_with_repo(pane: &ActivePaneInfo, common_dir: &Path, repo_root: &Path) -> bool {
	let Ok(canon_cwd) = fs::canonicalize(&pane.cwd) else {
		return false;
	};
	if canon_cwd.starts_with(repo_root) {
		return true;
	}
	resolve_git_common_dir(&canon_cwd).is_ok_and(|pane_common| pane_common == common_dir)
}

fn has_recent_activity(repo_root: &Path, git_dir: &Path, window: Duration) -> bool {
	let now = SystemTime::now();
	let is_recent = |path: &Path| -> bool {
		fs::metadata(path)
			.and_then(|m| m.modified())
			.ok()
			.and_then(|mtime| now.duration_since(mtime).ok())
			.is_some_and(|age| age < window)
	};
	if is_recent(&git_dir.join("index")) || is_recent(&git_dir.join("HEAD")) {
		return true;
	}
	// Check top-level entries inside the worktree without descending into `.git`.
	if let Ok(entries) = fs::read_dir(repo_root) {
		for entry in entries.flatten() {
			if entry.file_name() == ".git" {
				continue;
			}
			if is_recent(&entry.path()) {
				return true;
			}
		}
	}
	false
}

fn parse_left_right_counts(raw: &str) -> (u32, u32) {
	let mut parts = raw.split_whitespace();
	let behind = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
	let ahead = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
	(ahead, behind)
}

fn parse_worktree_porcelain(raw: &str) -> Vec<WorktreeEntry> {
	let mut entries = Vec::new();
	let mut current: Option<WorktreeEntry> = None;

	for line in raw.lines() {
		if line.trim().is_empty() {
			if let Some(entry) = current.take() {
				entries.push(entry);
			}
			continue;
		}
		if let Some(path) = line.strip_prefix("worktree ") {
			if let Some(entry) = current.take() {
				entries.push(entry);
			}
			current = Some(WorktreeEntry {
				path:     PathBuf::from(path.trim()),
				head_sha: None,
				branch:   None,
				bare:     false,
				detached: false,
				locked:   false,
				prunable: false,
			});
		} else if let Some(entry) = &mut current {
			if let Some(sha) = line.strip_prefix("HEAD ") {
				entry.head_sha = Some(sha.trim().to_owned());
			} else if let Some(branch) = line.strip_prefix("branch ") {
				let short = branch
					.trim()
					.strip_prefix("refs/heads/")
					.unwrap_or(branch.trim());
				entry.branch = Some(short.to_owned());
			} else if line == "bare" {
				entry.bare = true;
			} else if line == "detached" {
				entry.detached = true;
			} else if line == "locked" || line.starts_with("locked ") {
				entry.locked = true;
			} else if line == "prunable" || line.starts_with("prunable ") {
				entry.prunable = true;
			}
		}
	}
	if let Some(entry) = current {
		entries.push(entry);
	}
	entries
}

fn parse_status_porcelain(raw: &str) -> (Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>) {
	let mut dirty = Vec::new();
	let mut untracked = Vec::new();
	let mut conflicted = Vec::new();

	for line in raw.lines() {
		if line.len() < 4 || !line.is_char_boundary(2) || !line.is_char_boundary(3) {
			continue;
		}
		let xy = &line[..2];
		let path_part = line[3..].trim();
		// Handle rename lines `old -> new` by tracking the destination path.
		let path = path_part
			.rsplit_once(" -> ")
			.map_or(path_part, |(_, new)| new)
			.trim_matches('"');
		let path_buf = PathBuf::from(path);
		if xy == "??" {
			untracked.push(path_buf);
		} else if matches!(xy, "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU") {
			conflicted.push(path_buf);
		} else {
			dirty.push(path_buf);
		}
	}
	(dirty, untracked, conflicted)
}

fn find_worktree_on_branch<'a>(
	worktrees: &'a [WorktreeEntry],
	branch: &str,
) -> Option<&'a WorktreeEntry> {
	worktrees
		.iter()
		.find(|wt| !wt.bare && wt.branch.as_deref() == Some(branch))
}

fn format_archive_timestamp(now: Timestamp) -> String {
	let dt = now.to_zoned(jiff::tz::TimeZone::UTC).datetime();
	format!(
		"{:04}{:02}{:02}T{:02}{:02}{:02}Z",
		dt.year(),
		dt.month(),
		dt.day(),
		dt.hour(),
		dt.minute(),
		dt.second()
	)
}

fn parse_archive_ref_timestamp(ref_name: &str) -> Option<Timestamp> {
	let rest = ref_name.strip_prefix("refs/carly-archive/")?;
	let (prefix, _) = rest.split_once('-')?;
	if !prefix.is_ascii() || prefix.len() != 16 || !prefix.ends_with('Z') {
		return None;
	}
	let iso = format!(
		"{}-{}-{}T{}:{}:{}Z",
		&prefix[0..4],
		&prefix[4..6],
		&prefix[6..8],
		&prefix[9..11],
		&prefix[11..13],
		&prefix[13..15]
	);
	iso.parse::<Timestamp>().ok()
}

fn sanitize_ref_segment(branch: &str) -> String {
	let mut out = String::with_capacity(branch.len());
	let mut prev_dash = false;
	for ch in branch.chars() {
		if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
			out.push(ch);
			prev_dash = false;
		} else if !prev_dash {
			out.push('-');
			prev_dash = true;
		}
	}
	let trimmed = out.trim_matches('-');
	if trimmed.is_empty() {
		String::from("detached")
	} else {
		trimmed.to_owned()
	}
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
	if text.chars().count() <= max_chars {
		return text.to_owned();
	}
	let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
	out.push('…');
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn run_git(dir: &Path, args: &[&str]) -> String {
		let out = Command::new("git")
			.arg("-C")
			.arg(dir)
			.args(args)
			.output()
			.expect("git must execute");
		assert!(
			out.status.success(),
			"git {:?} in {} failed: {}",
			args,
			dir.display(),
			String::from_utf8_lossy(&out.stderr)
		);
		String::from_utf8_lossy(&out.stdout).trim().to_owned()
	}

	fn init_personal_repo(dir: &Path) -> WorkRepoClassifier {
		fs::create_dir_all(dir).unwrap();
		run_git(dir, &["init", "-b", "main"]);
		run_git(dir, &["config", "user.email", "carly-test@example.com"]);
		run_git(dir, &["config", "user.name", "Carly Test"]);
		fs::write(dir.join("README.md"), "base\n").unwrap();
		run_git(dir, &["add", "."]);
		run_git(dir, &["commit", "-m", "init"]);
		WorkRepoClassifier::from_yaml_str("version: 1\nrepos: []\n", dir.parent().unwrap().join("work"))
	}

	#[test]
	fn clean_tier1_integration_writes_archive_ref_and_deferred_prune_enforces_safety() {
		let tmp = tempfile::tempdir().unwrap();
		let main_repo = tmp.path().join("personal-app");
		let classifier = init_personal_repo(&main_repo);
		let base_sha = run_git(&main_repo, &["rev-parse", "HEAD"]);

		let feat_wt = tmp.path().join("personal-app-feat");
		run_git(&main_repo, &["worktree", "add", "-b", "feat/clean", feat_wt.to_str().unwrap()]);
		fs::write(feat_wt.join("feature.txt"), "clean feature\n").unwrap();
		run_git(&feat_wt, &["add", "."]);
		run_git(&feat_wt, &["commit", "-m", "feat: clean"]);
		let feat_sha = run_git(&feat_wt, &["rev-parse", "HEAD"]);

		let now: Timestamp = "2027-01-02T12:00:00Z".parse().unwrap();

		// 1. Without provenance (`clean != ready`) -> NeedsProposal, main untouched!
		let no_prov = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     feat_wt.clone(),
			target_branch:     String::from("main"),
			provenance:        None,
			verify_cmd:        None,
			push_remote:       None,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now,
		})
		.unwrap();
		assert!(matches!(no_prov, IntegrationOutcome::NeedsProposal { ref code, .. } if code == "unverified_provenance"));
		assert_eq!(run_git(&main_repo, &["rev-parse", "main"]), base_sha);

		// 2. With active colliding pane OR default 5m recent mtime veto -> DeferredCollision!
		let colliding = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     feat_wt.clone(),
			target_branch:     String::from("main"),
			provenance:        Some(BranchProvenance {
				task_id:             String::from("t-1"),
				expected_source_sha: feat_sha.clone(),
				expected_base_sha:   Some(base_sha.clone()),
				verified_origin:     true,
			}),
			verify_cmd:        None,
			push_remote:       None,
			active_panes:      vec![ActivePaneInfo {
				pane_id: 17,
				cwd:     main_repo.clone(),
				focused: true,
				busy:    true,
			}],
			recent_mtime_veto: Duration::ZERO,
			now,
		})
		.unwrap();
		assert!(matches!(colliding, IntegrationOutcome::DeferredCollision { .. }));

		let recent_veto = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     feat_wt.clone(),
			target_branch:     String::from("main"),
			provenance:        Some(BranchProvenance {
				task_id:             String::from("t-1"),
				expected_source_sha: feat_sha.clone(),
				expected_base_sha:   Some(base_sha.clone()),
				verified_origin:     true,
			}),
			verify_cmd:        None,
			push_remote:       None,
			active_panes:      Vec::new(),
			recent_mtime_veto: DEFAULT_RECENT_MTIME_VETO,
			now,
		})
		.unwrap();
		assert!(matches!(recent_veto, IntegrationOutcome::DeferredCollision { .. }));

		// 3. Clean Tier 1 integration with provenance + temp worktree verification succeeds!
		let integrated = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     feat_wt.clone(),
			target_branch:     String::from("main"),
			provenance:        Some(BranchProvenance {
				task_id:             String::from("t-1"),
				expected_source_sha: feat_sha.clone(),
				expected_base_sha:   Some(base_sha.clone()),
				verified_origin:     true,
			}),
			verify_cmd:        Some(vec![String::from("test"), String::from("-f"), String::from("feature.txt")]),
			push_remote:       None,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now,
		})
		.unwrap();
		let IntegrationOutcome::Integrated {
			new_target_sha,
			archive_ref: archived_name,
			..
		} = integrated
		else {
			panic!("expected Integrated, got {integrated:?}");
		};
		assert_eq!(new_target_sha, feat_sha);
		assert_eq!(run_git(&main_repo, &["rev-parse", "main"]), feat_sha);
		assert!(archived_name.starts_with("refs/carly-archive/20270102T120000Z-feat-clean"));
		assert_eq!(run_git(&main_repo, &["rev-parse", "--verify", &archived_name]), feat_sha);

		// 4. Deferred prune refuses before 6h retention!
		let too_early = prune_worktree(&classifier, &PruneWorktreeRequest {
			repo_root:         main_repo.clone(),
			worktree_path:     feat_wt.clone(),
			target_branch:     String::from("main"),
			archive_ref:       Some(archived_name.clone()),
			integrated_at:     now,
			min_age:           DEFAULT_PRUNE_MIN_AGE,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now:               now.checked_add(SignedDuration::from_hours(2)).unwrap(),
		})
		.unwrap();
		assert!(matches!(too_early, PruneOutcome::DeferredTooYoung { .. }));

		// 5. Deferred prune REFUSES missing archive ref!
		let after_6h = now.checked_add(SignedDuration::from_hours(6)).unwrap();
		let no_archive = prune_worktree(&classifier, &PruneWorktreeRequest {
			repo_root:         main_repo.clone(),
			worktree_path:     feat_wt.clone(),
			target_branch:     String::from("main"),
			archive_ref:       None,
			integrated_at:     now,
			min_age:           DEFAULT_PRUNE_MIN_AGE,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now:               after_6h,
		})
		.unwrap();
		assert!(matches!(no_archive, PruneOutcome::Refused { ref code, .. } if code == "missing_archive_ref"));

		// 6. Deferred prune REFUSES dirty/untracked worktree!
		fs::write(feat_wt.join("untracked.tmp"), "keep me\n").unwrap();
		let dirty_refused = prune_worktree(&classifier, &PruneWorktreeRequest {
			repo_root:         main_repo.clone(),
			worktree_path:     feat_wt.clone(),
			target_branch:     String::from("main"),
			archive_ref:       Some(archived_name.clone()),
			integrated_at:     now,
			min_age:           DEFAULT_PRUNE_MIN_AGE,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now:               after_6h,
		})
		.unwrap();
		assert!(matches!(dirty_refused, PruneOutcome::Refused { ref code, .. } if code == "dirty_worktree"));
		assert!(feat_wt.exists());
		fs::remove_file(feat_wt.join("untracked.tmp")).unwrap();

		// 7. After 6h with verified archive ref and clean tree -> Pruned cleanly!
		let pruned = prune_worktree(&classifier, &PruneWorktreeRequest {
			repo_root:         main_repo.clone(),
			worktree_path:     feat_wt.clone(),
			target_branch:     String::from("main"),
			archive_ref:       Some(archived_name.clone()),
			integrated_at:     now,
			min_age:           DEFAULT_PRUNE_MIN_AGE,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now:               after_6h,
		})
		.unwrap();
		assert!(matches!(pruned, PruneOutcome::Pruned { .. }));
		assert!(!feat_wt.exists());

		// 8. `gc_archive_refs` keeps refs < 30 days and prunes refs >= 30 days.
		let day_29 = now.checked_add(SignedDuration::from_hours(29 * 24)).unwrap();
		assert!(gc_archive_refs(&main_repo, DEFAULT_ARCHIVE_RETENTION, day_29).unwrap().is_empty());
		let day_31 = now.checked_add(SignedDuration::from_hours(31 * 24)).unwrap();
		let deleted = gc_archive_refs(&main_repo, DEFAULT_ARCHIVE_RETENTION, day_31).unwrap();
		assert_eq!(deleted, vec![archived_name]);
	}

	#[test]
	fn rejects_dirty_worktree_dirty_root_control_plane_and_work_repo() {
		let tmp = tempfile::tempdir().unwrap();
		let main_repo = tmp.path().join("personal-app");
		let classifier = init_personal_repo(&main_repo);
		let base_sha = run_git(&main_repo, &["rev-parse", "HEAD"]);
		let now: Timestamp = "2027-01-02T12:00:00Z".parse().unwrap();

		// Dirty source worktree -> NeedsProposal.
		let dirty_wt = tmp.path().join("dirty-wt");
		run_git(&main_repo, &["worktree", "add", "-b", "feat/dirty", dirty_wt.to_str().unwrap()]);
		fs::write(dirty_wt.join("a.txt"), "1\n").unwrap();
		run_git(&dirty_wt, &["add", "."]);
		run_git(&dirty_wt, &["commit", "-m", "a"]);
		let dirty_sha = run_git(&dirty_wt, &["rev-parse", "HEAD"]);
		fs::write(dirty_wt.join("uncommitted.txt"), "wip\n").unwrap();

		let res = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     dirty_wt,
			target_branch:     String::from("main"),
			provenance:        Some(BranchProvenance {
				task_id:             String::from("t-dirty"),
				expected_source_sha: dirty_sha,
				expected_base_sha:   Some(base_sha.clone()),
				verified_origin:     true,
			}),
			verify_cmd:        None,
			push_remote:       None,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now,
		})
		.unwrap();
		assert!(matches!(res, IntegrationOutcome::NeedsProposal { ref code, .. } if code == "dirty_worktree"));

		// Control-plane path in branch diff -> NeedsProposal (never auto-merged!).
		let cp_wt = tmp.path().join("cp-wt");
		run_git(&main_repo, &["worktree", "add", "-b", "feat/cp", cp_wt.to_str().unwrap()]);
		fs::create_dir_all(cp_wt.join(".gemini")).unwrap();
		fs::write(cp_wt.join(".gemini/settings.json"), "{}\n").unwrap();
		run_git(&cp_wt, &["add", "."]);
		run_git(&cp_wt, &["commit", "-m", "touch gemini"]);
		let cp_sha = run_git(&cp_wt, &["rev-parse", "HEAD"]);

		let res = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     cp_wt,
			target_branch:     String::from("main"),
			provenance:        Some(BranchProvenance {
				task_id:             String::from("t-cp"),
				expected_source_sha: cp_sha,
				expected_base_sha:   Some(base_sha.clone()),
				verified_origin:     true,
			}),
			verify_cmd:        None,
			push_remote:       None,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now,
		})
		.unwrap();
		assert!(matches!(res, IntegrationOutcome::NeedsProposal { ref code, .. } if code == "control_plane_path"));

		// Dirty root checkout -> NeedsProposal without clobbering root!
		let clean_wt = tmp.path().join("clean-wt");
		run_git(&main_repo, &["worktree", "add", "-b", "feat/ok", clean_wt.to_str().unwrap()]);
		fs::write(clean_wt.join("ok.txt"), "ok\n").unwrap();
		run_git(&clean_wt, &["add", "."]);
		run_git(&clean_wt, &["commit", "-m", "ok"]);
		let ok_sha = run_git(&clean_wt, &["rev-parse", "HEAD"]);
		fs::write(main_repo.join("local-wip.txt"), "do not clobber\n").unwrap();

		let res = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     clean_wt,
			target_branch:     String::from("main"),
			provenance:        Some(BranchProvenance {
				task_id:             String::from("t-ok"),
				expected_source_sha: ok_sha,
				expected_base_sha:   Some(base_sha.clone()),
				verified_origin:     true,
			}),
			verify_cmd:        None,
			push_remote:       None,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now,
		})
		.unwrap();
		assert!(matches!(res, IntegrationOutcome::NeedsProposal { ref code, .. } if code == "dirty_root_checkout"));
		assert_eq!(run_git(&main_repo, &["rev-parse", "main"]), base_sha);

		// Work repo -> RejectedWorkRepo!
		let work_repo = tmp.path().join("work/corp-app");
		fs::create_dir_all(&work_repo).unwrap();
		run_git(&work_repo, &["init", "-b", "main"]);
		run_git(&work_repo, &["config", "user.email", "carly-test@example.com"]);
		run_git(&work_repo, &["config", "user.name", "Carly Test"]);
		fs::write(work_repo.join("a"), "1").unwrap();
		run_git(&work_repo, &["add", "."]);
		run_git(&work_repo, &["commit", "-m", "init"]);
		let res = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     work_repo,
			target_branch:     String::from("main"),
			provenance:        None,
			verify_cmd:        None,
			push_remote:       None,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now,
		})
		.unwrap();
		assert!(matches!(res, IntegrationOutcome::RejectedWorkRepo(_)));
	}
}
