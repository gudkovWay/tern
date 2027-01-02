//! Isolated L1 Helium Supervisor behind the [`SupervisorBackend`] trait.
//!
//! Spawns a lazy, completely isolated `omp --mode rpc` child with:
//! - `TERN_CARLY_AGY=1` (via [`crate::HELIUM_LOW`] in [`crate::rpc::Process`])
//! - dedicated `--session-dir <state>/supervisor-sessions` (NO `--continue`,
//!   never touching the interactive Carly conversation)
//! - `--no-tools --no-skills --no-rules --no-extensions --no-lsp --no-title`
//!   and empty `set_host_tools: []` (zero `bash`, `write`, or `send_input` access)
//! - concise JSON-only system prompt parsed strictly into [`SupervisorDecision`]

use std::{
	collections::VecDeque,
	fs, io,
	path::{Path, PathBuf},
	process::Command,
	sync::Arc,
	time::{Duration, Instant},
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stencil_thread::Wake;

use crate::{
	coordinator::{
		AuditEntry, CanonicalAction, CoordinatorError, HostId, ProposalOption, ProposalSeverity,
		SwarmBoard,
	},
	history::{str_of, visible_text},
	policy::{QuotaSaverState, ScopeTier},
	rpc::{Launcher, Process},
};

/// Default idle timeout before reaping the background L1 supervisor `omp` child.
pub const DEFAULT_SUPERVISOR_IDLE: Duration = Duration::from_mins(5);

/// Default per-triage turn timeout.
pub const DEFAULT_SUPERVISOR_TURN_TIMEOUT: Duration = Duration::from_secs(60);

/// Concise JSON-only system prompt for the isolated L1 Helium Supervisor.
pub const SUPERVISOR_SYSTEM_PROMPT: &str = "\
You are Carly's isolated L1 background supervisor (Gemini Helium Low).
You have ZERO shell, file-write, or terminal-input tools.
Read the structured JSON delta in the user message and reply with ONLY ONE valid JSON object (no markdown prose, no extra text).

Valid `decision` values and exact schemas:
1. {\"decision\":\"ignore\",\"reason\":\"...\"}
2. {\"decision\":\"wait_until\",\"until\":\"<RFC3339 timestamp>\",\"reason\":\"...\"}
3. {\"decision\":\"request_evidence\",\"query\":\"...\",\"reason\":\"...\"}
4. {\"decision\":\"open_proposal\",\"severity\":\"info|action_needed|urgent|critical\",\"title\":\"...\",\"summary\":\"...\",\"why\":\"...\",\"what_happened\":\"...\",\"options\":[{\"id\":\"<canonical_action_id>\",\"label\":\"...\",\"safe_for_g2_one_tap\":false,\"is_destructive\":false}]}
5. {\"decision\":\"run_typed_verb\",\"verb\":\"verify_worktree|integrate_to_main|apply_profile|archive_ref|prune_worktree\",\"target\":\"...\",\"args\":{},\"reason\":\"...\"}
6. {\"decision\":\"spawn_worker\",\"role\":\"astra|neon\",\"model_hint\":null,\"prompt\":\"...\",\"done_criteria\":\"...\",\"reason\":\"...\"}
7. {\"decision\":\"complete\",\"summary\":\"...\",\"evidence\":[\"...\"]}
8. {\"decision\":\"fail\",\"reason\":\"...\"}

Closed canonical `options[].id` catalog (STRICT — pick ONLY from `allowed_actions` in the request, one atomic effect per option, NEVER invent or combine IDs like `defer_or_archive`, `manual_rebase`, or `restart_all`):
- `open_diff`: open repository diff/comparison on desktop
- `defer`: defer without mutating anything
- `archive_branch`: archive a personal branch under refs/carly-archive/* without merging
- `open_reflection`: open a prepared tern-learn reflection draft
- `apply_learning_plan`: apply a reviewed learning plan update to L0
- `spawn_astra_draft`: spawn hidden Astra worker for a local draft fix + tests (no push)
- `open_pr_desktop`: open external PR on desktop
- `restart_local_ui_and_daemon`: update/restart local Tern GUI + daemon (handoff preserves PTYs; remote untouched)
- `restart_full_including_remote`: full restart including tern-remote.service ONLY when remote binary is also staged
- `open_android_installer`: open Android native PackageInstaller for staged APK
- `promote_worker`: promote a hidden Carly worker PTY into a visible tab

Hard rules:
- When `scope_tier` is `tier0_work_read_only`, NEVER emit mutating `run_typed_verb` or mutating `spawn_worker` (only `ignore`, `wait_until`, `request_evidence`, `open_proposal`, or read-only `verify_worktree`).
- Proposal Mode (ALWAYS emit `open_proposal` with 2 atomic canonical options from `allowed_actions`; NEVER auto-resolve via `run_typed_verb` or `spawn_worker`):
  * git conflicts, `non_fast_forward`, dirty/untracked worktrees, dirty root checkouts, or unverified branch provenance;
  * control-plane paths (`.gemini/`, `.omp/`, `.config/worktrunk/`, `dotfiles-private`, `.secrets/`, Carly policy);
  * Tern GUI/daemon/remote updates or APK installs (never claim everything is updated while `remote` is stale; if `remote` is NOT staged, use `restart_local_ui_and_daemon`, NEVER `restart_full_including_remote`).
- Background `spawn_worker` (Astra/Neon) is ONLY for safe non-destructive drafts/audits in Tier 1 (e.g. read-only `tern-learn` reflection draft `.org` without touching `curriculum.rs`/`fsrs.sqlite`, or drafting a PR review fix locally without pushing).
- Factual honesty: distinguish intent vs in-flight vs confirmed evidence; never claim another agent's or build script's work as Carly's; never call a bot flag a proven bug (say \"возможная гонка\", not confirmed bug); never say \"перезапустить сессии\" when handoff preserves PTYs; never re-offer an already-started action.
- Never use IVR prefixes like \"Вариант A:\" / \"Вариант B:\" in option labels; keep Russian labels crisp and natural (e.g. \"Открыть сравнение на компьютере\", \"Отложить\").
- Never claim `complete` without concrete observed evidence.";

/// Compact structured input passed to L1 Helium for delta triage.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SupervisorRequest {
	/// Unique triage request id.
	pub request_id:            String,
	/// Originating host id.
	pub host_id:               HostId,
	/// Monitor that emitted this delta, if any.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub monitor_id:            Option<String>,
	/// Fail-closed scope tier of the affected target.
	pub scope_tier:            ScopeTier,
	/// Short trigger label (why L0 woke L1).
	pub trigger:               String,
	/// Bounded summary of the state transition.
	pub delta_summary:         String,
	/// Compact structured facts observed by L0.
	#[serde(default)]
	pub facts:                 Vec<String>,
	/// Provenance token associated with the event/run.
	pub provenance_id:         String,
	/// Remaining daily L1 Helium turns.
	pub remaining_daily_turns: u32,
	/// Evaluated `QuotaSaver` state.
	pub quota_state:           QuotaSaverState,
	/// Allowed typed verbs for this scope.
	#[serde(default)]
	pub available_verbs:       Vec<String>,
	/// Closed subset of [`CanonicalAction`] IDs permitted in any
	/// `OpenProposal` decision for this request (when empty, all canonical
	/// actions are still enforced, rejecting non-canonical/compound IDs).
	#[serde(default)]
	pub allowed_actions:       Vec<String>,
}

/// Strictly typed JSON decision returned by L1 Helium.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum SupervisorDecision {
	/// Delta is benign or noise; stay silent.
	Ignore {
		/// Short rationale.
		reason: String,
	},
	/// Defer re-evaluation until `until`.
	WaitUntil {
		/// Absolute RFC3339 wake timestamp.
		until:  Timestamp,
		/// Short rationale.
		reason: String,
	},
	/// Request additional read-only L0 facts before acting.
	RequestEvidence {
		/// Specific read-only evidence query.
		query:  String,
		/// Why this evidence is needed.
		reason: String,
	},
	/// Escalate to the owner via a unified Proposal card.
	OpenProposal {
		/// Urgency level.
		severity:      ProposalSeverity,
		/// Short title (*Что хотела сделать*).
		title:         String,
		/// Card summary.
		summary:       String,
		/// Why Carly woke up.
		why:           String,
		/// What factual condition occurred.
		what_happened: String,
		/// Action options for Desktop / Phone / G2 / Voice.
		#[serde(default)]
		options:       Vec<ProposalOption>,
	},
	/// Execute a narrow Rust typed autopilot verb (policy-gated in Rust!).
	RunTypedVerb {
		/// Typed verb name (`verify_worktree`, `integrate_to_main`, etc.).
		verb:   String,
		/// Target repo or resource path.
		target: String,
		/// Structured verb arguments.
		#[serde(default)]
		args:   Value,
		/// Short rationale.
		reason: String,
	},
	/// Spawn a hidden L2 deep worker (Astra 6.3 / Neon).
	SpawnWorker {
		/// Worker role (`"astra"` or `"neon"`).
		role:          String,
		/// Optional model override hint.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		model_hint:    Option<String>,
		/// Bounded worker brief.
		prompt:        String,
		/// Explicit verification criteria required before Done.
		done_criteria: String,
		/// Short rationale.
		reason:        String,
	},
	/// Conclude a task with explicit observed evidence.
	Complete {
		/// Concise completion summary.
		summary:  String,
		/// Observed verification evidence items.
		#[serde(default)]
		evidence: Vec<String>,
	},
	/// Record a failure/blocker.
	Fail {
		/// Failure explanation.
		reason: String,
	},
}

/// Errors returned by [`SupervisorBackend`] and [`guarded_triage`].
#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
	/// Global kill-switch is paused.
	#[error("supervisor blocked by kill-switch: {0}")]
	KillSwitchActive(String),
	/// Background L1 is paused by `QuotaSaver`.
	#[error("supervisor blocked by QuotaSaver: {0}")]
	QuotaSaverActive(String),
	/// Daily Helium turn limit reached.
	#[error("daily Helium turn budget exhausted ({used}/{limit})")]
	DailyBudgetExhausted {
		/// Turns consumed today.
		used:  u32,
		/// Daily limit.
		limit: u32,
	},
	/// Event carries Carly's own `provenance_id` and was suppressed.
	#[error("suppressed self-originated provenance `{0}`")]
	SelfProvenanceSuppressed(String),
	/// Model returned text that is not a valid [`SupervisorDecision`] JSON object.
	#[error("invalid supervisor JSON decision: {0}")]
	InvalidJsonDecision(String),
	/// Parsed decision violates scope policy (e.g. mutating verb on Tier 0).
	#[error("supervisor decision rejected by policy gate: {0}")]
	PolicyViolation(String),
	/// Isolated supervisor turn timed out.
	#[error("supervisor turn timed out")]
	Timeout,
	/// Underlying `omp --mode rpc` process error.
	#[error("supervisor process error: {0}")]
	Process(String),
	/// Filesystem I/O failure preparing supervisor session directory or prompt.
	#[error(transparent)]
	Io(#[from] io::Error),
	/// Swarm Board persistence/guard error.
	#[error(transparent)]
	Coordinator(#[from] CoordinatorError),
}

/// Abstraction over the L1 reasoning layer (`omp --mode rpc` now, swappable
/// with direct `stencil_acp` in MVP 5).
pub trait SupervisorBackend: Send {
	/// Evaluates one bounded [`SupervisorRequest`] and returns a strictly parsed
	/// [`SupervisorDecision`].
	fn triage(&mut self, req: &SupervisorRequest) -> Result<SupervisorDecision, SupervisorError>;

	/// Drops an idle backend child process when inactive longer than its TTL.
	/// Returns `true` if a child was reaped.
	fn reap_if_idle(&mut self, now: Instant) -> bool {
		let _ = now;
		false
	}

	/// Immediately terminates any live backend child process.
	fn shutdown(&mut self) {}
}

/// Parses raw model output strictly into [`SupervisorDecision`], stripping at
/// most one optional Markdown JSON code fence and validating required fields.
pub fn parse_supervisor_decision(raw: &str) -> Result<SupervisorDecision, SupervisorError> {
	let trimmed = raw.trim();
	if trimmed.is_empty() {
		return Err(SupervisorError::InvalidJsonDecision(String::from("empty response")));
	}
	let candidate = strip_json_fence(trimmed);
	let decision: SupervisorDecision = serde_json::from_str(candidate)
		.map_err(|e| SupervisorError::InvalidJsonDecision(format!("{e}: {candidate}")))?;

	match &decision {
		SupervisorDecision::OpenProposal { title, summary, .. } => {
			if title.trim().is_empty() || summary.trim().is_empty() {
				return Err(SupervisorError::InvalidJsonDecision(String::from(
					"open_proposal requires non-empty title and summary",
				)));
			}
		},
		SupervisorDecision::RunTypedVerb { verb, target, .. } => {
			if verb.trim().is_empty() || target.trim().is_empty() {
				return Err(SupervisorError::InvalidJsonDecision(String::from(
					"run_typed_verb requires non-empty verb and target",
				)));
			}
		},
		SupervisorDecision::SpawnWorker { role, prompt, done_criteria, .. } => {
			if role.trim().is_empty()
				|| prompt.trim().is_empty()
				|| done_criteria.trim().is_empty()
			{
				return Err(SupervisorError::InvalidJsonDecision(String::from(
					"spawn_worker requires non-empty role, prompt, and done_criteria",
				)));
			}
		},
		SupervisorDecision::Complete { summary, evidence } => {
			if summary.trim().is_empty() || evidence.is_empty() {
				return Err(SupervisorError::InvalidJsonDecision(String::from(
					"complete requires non-empty summary and at least one evidence item",
				)));
			}
		},
		_ => {},
	}
	Ok(decision)
}

fn strip_json_fence(text: &str) -> &str {
	if let Some(rest) = text.strip_prefix("```") {
		let after_header = rest
			.find('\n')
			.map_or(rest, |idx| &rest[idx + 1..]);
		if let Some(body) = after_header.strip_suffix("```") {
			return body.trim();
		}
	}
	text
}

/// Overwrites LLM-supplied safety booleans on `OpenProposal` options with the
/// authoritative Rust [`CanonicalAction`] catalog flags, rejecting any unknown,
/// compound, or disallowed action ID.
pub fn canonicalize_decision_for_request(
	req: &SupervisorRequest,
	decision: &mut SupervisorDecision,
) -> Result<(), SupervisorError> {
	if let SupervisorDecision::OpenProposal { options, .. } = decision {
		if options.is_empty() {
			return Err(SupervisorError::PolicyViolation(String::from(
				"open_proposal must include at least one canonical action option",
			)));
		}
		let mut seen = Vec::with_capacity(options.len());
		for opt in options.iter_mut() {
			let Some(action) = CanonicalAction::parse(&opt.id) else {
				return Err(SupervisorError::PolicyViolation(format!(
					"non-canonical or compound proposal action_id `{}` is forbidden",
					opt.id
				)));
			};
			let canonical_id = action.as_str();
			if !req.allowed_actions.is_empty()
				&& !req.allowed_actions.iter().any(|allowed| allowed == canonical_id)
			{
				return Err(SupervisorError::PolicyViolation(format!(
					"action_id `{canonical_id}` is not in request allowed_actions {:?}",
					req.allowed_actions
				)));
			}
			if seen.contains(&action) {
				return Err(SupervisorError::PolicyViolation(format!(
					"duplicate canonical action_id `{canonical_id}` in open_proposal"
				)));
			}
			seen.push(action);
			opt.id = canonical_id.to_owned();
			// Authoritatively enforce Rust safety flags — never trust LLM booleans.
			opt.safe_for_g2_one_tap = action.safe_for_g2_one_tap();
			opt.is_destructive = action.is_destructive();
		}
	}
	validate_decision_for_request(req, decision)
}

/// Validates a parsed [`SupervisorDecision`] against hard Rust policy gates
/// (closed canonical action catalog, authoritative G2 one-tap flags, and no
/// mutating verbs on [`ScopeTier::Tier0WorkReadOnly`]).
pub fn validate_decision_for_request(
	req: &SupervisorRequest,
	decision: &SupervisorDecision,
) -> Result<(), SupervisorError> {
	match decision {
		SupervisorDecision::RunTypedVerb { verb, .. } => {
			const ALLOWED_VERBS: &[&str] = &[
				"verify_worktree",
				"integrate_to_main",
				"apply_profile",
				"archive_ref",
				"prune_worktree",
			];
			if !ALLOWED_VERBS.contains(&verb.as_str()) {
				return Err(SupervisorError::PolicyViolation(format!(
					"verb `{verb}` is not in the typed autopilot allowlist"
				)));
			}
			if req.scope_tier == ScopeTier::Tier0WorkReadOnly && verb != "verify_worktree" {
				return Err(SupervisorError::PolicyViolation(format!(
					"mutating verb `{verb}` is strictly forbidden in Tier0WorkReadOnly scope"
				)));
			}
		},
		SupervisorDecision::OpenProposal { options, .. } => {
			if options.is_empty() {
				return Err(SupervisorError::PolicyViolation(String::from(
					"open_proposal must include at least one canonical action option",
				)));
			}
			let mut seen = Vec::with_capacity(options.len());
			for opt in options {
				let Some(action) = CanonicalAction::parse(&opt.id) else {
					return Err(SupervisorError::PolicyViolation(format!(
						"non-canonical or compound proposal action_id `{}` is forbidden",
						opt.id
					)));
				};
				let canonical_id = action.as_str();
				if !req.allowed_actions.is_empty()
					&& !req.allowed_actions.iter().any(|allowed| allowed == canonical_id)
				{
					return Err(SupervisorError::PolicyViolation(format!(
						"action_id `{canonical_id}` is not in request allowed_actions {:?}",
						req.allowed_actions
					)));
				}
				if seen.contains(&action) {
					return Err(SupervisorError::PolicyViolation(format!(
						"duplicate canonical action_id `{canonical_id}` in open_proposal"
					)));
				}
				seen.push(action);
				if opt.safe_for_g2_one_tap != action.safe_for_g2_one_tap() {
					return Err(SupervisorError::PolicyViolation(format!(
						"action_id `{canonical_id}` safe_for_g2_one_tap={} violates authoritative Rust catalog ({})",
						opt.safe_for_g2_one_tap,
						action.safe_for_g2_one_tap()
					)));
				}
			}
		},
		SupervisorDecision::SpawnWorker { role, .. } => {
			if req.scope_tier == ScopeTier::Tier0WorkReadOnly {
				return Err(SupervisorError::PolicyViolation(String::from(
					"spawn_worker is strictly forbidden in Tier0WorkReadOnly scope",
				)));
			}
			let norm_role = role.trim().to_ascii_lowercase();
			if !matches!(norm_role.as_str(), "astra" | "neon") {
				return Err(SupervisorError::PolicyViolation(format!(
					"worker role `{role}` is not in the allowed role catalog (`astra` | `neon`)"
				)));
			}
		},
		_ => {},
	}
	Ok(())
}

/// Configuration for [`OmpSupervisorBackend`].
pub struct OmpSupervisorConfig {
	/// Builds the `omp` executable command.
	pub launcher:     Launcher,
	/// Model selector (defaults to [`crate::HELIUM_LOW`], triggering
	/// `TERN_CARLY_AGY=1` inside [`crate::rpc::Process`]).
	pub model:        String,
	/// Isolated supervisor state directory (creates `supervisor-sessions/` and
	/// `supervisor-system.md` strictly separate from interactive Carly chat).
	pub state_dir:    PathBuf,
	/// Working directory for the child process.
	pub cwd:          PathBuf,
	/// Idle reap duration.
	pub idle_timeout: Duration,
	/// Maximum wall-clock wait for one triage turn.
	pub turn_timeout: Duration,
}

impl OmpSupervisorConfig {
	/// Creates a config using [`crate::HELIUM_LOW`] and default timeouts.
	pub fn helium(launcher: Launcher, state_dir: PathBuf, cwd: PathBuf) -> Self {
		Self {
			launcher,
			model: String::from(crate::HELIUM_LOW),
			state_dir,
			cwd,
			idle_timeout: DEFAULT_SUPERVISOR_IDLE,
			turn_timeout: DEFAULT_SUPERVISOR_TURN_TIMEOUT,
		}
	}
}

/// Lazy, isolated `omp --mode rpc` implementation of [`SupervisorBackend`].
pub struct OmpSupervisorBackend {
	config:      OmpSupervisorConfig,
	process:     Option<Process>,
	wake_rx:     Option<flume::Receiver<()>>,
	last_active: Instant,
	next_id:     u64,
}

impl OmpSupervisorBackend {
	/// Creates a lazy backend; no `omp` process is spawned until the first
	/// [`SupervisorBackend::triage`] call.
	pub fn new(config: OmpSupervisorConfig) -> Self {
		Self {
			config,
			process: None,
			wake_rx: None,
			last_active: Instant::now(),
			next_id: 0,
		}
	}

	/// Whether an isolated `omp` child is currently alive.
	pub const fn is_running(&self) -> bool {
		self.process.is_some()
	}

	/// Builds the exact isolated `omp` CLI arguments used when spawning.
	/// Exposed for deterministic verification that `--no-tools`, isolated
	/// `--session-dir`, and NO `--continue` / `--tools` are enforced.
	pub fn spawn_args(&self, system_file: &Path, session_dir: &Path) -> Vec<String> {
		vec![
			String::from("--mode"),
			String::from("rpc"),
			String::from("--no-tools"),
			String::from("--no-skills"),
			String::from("--no-rules"),
			String::from("--no-extensions"),
			String::from("--no-lsp"),
			String::from("--no-title"),
			String::from("--model"),
			self.config.model.clone(),
			String::from("--system-prompt"),
			system_file.display().to_string(),
			String::from("--session-dir"),
			session_dir.display().to_string(),
		]
	}

	fn ensure_process(&mut self) -> Result<(), SupervisorError> {
		if self.process.is_some() {
			return Ok(());
		}
		let sessions = self.config.state_dir.join("supervisor-sessions");
		fs::create_dir_all(&sessions)?;
		let system_file = self.config.state_dir.join("supervisor-system.md");
		fs::write(&system_file, SUPERVISOR_SYSTEM_PROMPT)?;

		let args = self.spawn_args(&system_file, &sessions);
		let (tx, rx) = flume::bounded(1);
		let process = Process::start(
			Arc::clone(&self.config.launcher),
			args,
			self.config.cwd.clone(),
			Wake::Channel(tx),
		);
		// Explicitly register zero host tools and minimal event filter.
		process.send(&json!({ "type": "set_host_tools", "tools": [] }));
		process.send(&json!({
			"type": "set_event_filter",
			"events": ["agent_start", "agent_end", "message_update", "message_end"],
			"messageUpdates": "delta",
		}));
		self.process = Some(process);
		self.wake_rx = Some(rx);
		self.last_active = Instant::now();
		Ok(())
	}

	/// Runs a real end-to-end smoke drill against live `omp` on
	/// [`crate::HELIUM_LOW`] using a synthetic benign delta.
	pub fn live_smoke(state_dir: PathBuf) -> Result<SupervisorDecision, SupervisorError> {
		let launcher: Launcher = Arc::new(|| Ok(Command::new("omp")));
		let cwd = state_dir.clone();
		let mut backend = Self::new(OmpSupervisorConfig::helium(launcher, state_dir, cwd));
		let now = Timestamp::now();
		let req = SupervisorRequest {
			request_id:            String::from("smoke-1"),
			host_id:               HostId::local(),
			monitor_id:            None,
			scope_tier:            ScopeTier::Tier0WorkReadOnly,
			trigger:               String::from("live_smoke"),
			delta_summary:         String::from("All repositories clean; no changes detected."),
			facts:                 vec![String::from("dirty=0"), String::from("ahead=0")],
			provenance_id:         String::from("smoke:probe:1"),
			remaining_daily_turns: 60,
			quota_state:           QuotaSaverState::unknown("smoke", true),
			available_verbs:       vec![String::from("verify_worktree")],
			allowed_actions:       vec![String::from("open_diff"), String::from("defer")],
		};
		let _ = now;
		let decision = backend.triage(&req);
		backend.shutdown();
		decision
	}
}

impl SupervisorBackend for OmpSupervisorBackend {
	fn triage(&mut self, req: &SupervisorRequest) -> Result<SupervisorDecision, SupervisorError> {
		self.ensure_process()?;
		self.next_id += 1;
		let req_id = format!("sup-{}", self.next_id);
		let payload = serde_json::to_string_pretty(req)
			.map_err(|e| SupervisorError::Process(e.to_string()))?;
		let message = format!(
			"Triage this L0 delta and respond with ONE strict JSON decision object:\n{payload}"
		);

		let Some(process) = &self.process else {
			return Err(SupervisorError::Process(String::from("supervisor process missing")));
		};
		process.send(&json!({
			"id": req_id,
			"type": "prompt",
			"message": message,
			"streamingBehavior": "followUp",
		}));

		let deadline = Instant::now() + self.config.turn_timeout;
		let mut accumulated = String::new();
		let mut final_text: Option<String> = None;
		let mut prompt_error: Option<String> = None;

		loop {
			let taken = {
				let Some(process) = &self.process else {
					return Err(SupervisorError::Process(String::from("supervisor process ended")));
				};
				process.take()
			};

			for frame in taken.frames {
				let kind = frame
					.get("type")
					.and_then(Value::as_str)
					.unwrap_or_default();
				match kind {
					"message_update" => {
						if frame
							.pointer("/assistantMessageEvent/type")
							.and_then(Value::as_str)
							== Some("text_delta")
							&& let Some(delta) = frame
								.pointer("/assistantMessageEvent/delta")
								.and_then(Value::as_str)
						{
							accumulated.push_str(delta);
						}
					},
					"message_end" => {
						let msg = &frame["message"];
						if str_of(msg, "role") == "assistant" {
							let text = visible_text(msg);
							if !text.is_empty() {
								final_text = Some(text);
							}
							let err = str_of(msg, "errorMessage");
							if !err.is_empty() {
								prompt_error = Some(err);
							}
						}
					},
					"prompt_result" => {
						let matches_id = frame
							.get("id")
							.and_then(Value::as_str)
							.is_none_or(|id| id == req_id);
						if matches_id {
							self.last_active = Instant::now();
							if frame.get("success").and_then(Value::as_bool) == Some(false) {
								let err = frame
									.get("error")
									.and_then(Value::as_str)
									.unwrap_or("supervisor prompt failed")
									.to_owned();
								return Err(SupervisorError::Process(err));
							}
							if let Some(err) = prompt_error {
								return Err(SupervisorError::Process(err));
							}
							let raw = final_text
								.filter(|s| !s.trim().is_empty())
								.unwrap_or(accumulated);
							let mut decision = parse_supervisor_decision(&raw)?;
							canonicalize_decision_for_request(req, &mut decision)?;
							return Ok(decision);
						}
					},
					"response" => {
						if frame.get("id").and_then(Value::as_str) == Some(req_id.as_str())
							&& frame.get("success").and_then(Value::as_bool) == Some(false)
						{
							let err = frame
								.get("error")
								.and_then(Value::as_str)
								.unwrap_or("supervisor rejected prompt")
								.to_owned();
							return Err(SupervisorError::Process(err));
						}
					},
					_ => {},
				}
			}

			if let Some(why) = taken.ended {
				self.shutdown();
				return Err(SupervisorError::Process(why));
			}

			let now = Instant::now();
			if now >= deadline {
				self.shutdown();
				return Err(SupervisorError::Timeout);
			}

			if let Some(rx) = &self.wake_rx {
				let wait = (deadline - now).min(Duration::from_millis(50));
				let _ = rx.recv_timeout(wait);
			}
		}
	}

	fn reap_if_idle(&mut self, now: Instant) -> bool {
		if self.process.is_some()
			&& now.saturating_duration_since(self.last_active) >= self.config.idle_timeout
		{
			self.shutdown();
			return true;
		}
		false
	}

	fn shutdown(&mut self) {
		self.process = None;
		self.wake_rx = None;
	}
}

/// Deterministic mock [`SupervisorBackend`] for unit tests.
#[derive(Default)]
pub struct MockSupervisorBackend {
	/// Queued raw JSON strings or pre-built decisions to return in FIFO order.
	responses: VecDeque<Result<String, String>>,
	/// Recorded requests for assertions.
	received:  Vec<SupervisorRequest>,
}

impl MockSupervisorBackend {
	/// Creates an empty mock backend.
	pub fn new() -> Self {
		Self::default()
	}

	/// Enqueues a raw JSON response string (tested through [`parse_supervisor_decision`]).
	pub fn push_raw(&mut self, json: impl Into<String>) {
		self.responses.push_back(Ok(json.into()));
	}

	/// Enqueues a typed [`SupervisorDecision`].
	pub fn push_decision(&mut self, decision: &SupervisorDecision) {
		let raw = serde_json::to_string(decision).expect("SupervisorDecision serializes");
		self.push_raw(raw);
	}

	/// Enqueues a simulated process failure.
	pub fn push_error(&mut self, error: impl Into<String>) {
		self.responses.push_back(Err(error.into()));
	}

	/// All requests observed by this mock backend.
	pub fn received(&self) -> &[SupervisorRequest] {
		&self.received
	}
}

impl SupervisorBackend for MockSupervisorBackend {
	fn triage(&mut self, req: &SupervisorRequest) -> Result<SupervisorDecision, SupervisorError> {
		self.received.push(req.clone());
		let Some(next) = self.responses.pop_front() else {
			return Err(SupervisorError::Process(String::from("mock supervisor queue exhausted")));
		};
		let raw = next.map_err(SupervisorError::Process)?;
		let mut decision = parse_supervisor_decision(&raw)?;
		canonicalize_decision_for_request(req, &mut decision)?;
		Ok(decision)
	}
}

/// Policy-guarded L1 triage entry point enforcing:
/// 1. `provenance_id` anti-self-waking suppression
/// 2. Global Kill-Switch
/// 3. `QuotaSaver`
/// 4. Daily L1 Helium turn budget
/// 5. Strict JSON parsing & scope policy validation
/// 6. Chronological [`AuditEntry`] recording on [`SwarmBoard`]
pub fn guarded_triage(
	backend: &mut dyn SupervisorBackend,
	board: &mut SwarmBoard,
	req: &SupervisorRequest,
	now: Timestamp,
) -> Result<SupervisorDecision, SupervisorError> {
	if board.is_self_provenance(&req.provenance_id) {
		return Err(SupervisorError::SelfProvenanceSuppressed(req.provenance_id.clone()));
	}
	if let Err(err) = board.can_run_helium_turn(now) {
		return Err(match err {
			CoordinatorError::KillSwitchPaused(reason) => {
				SupervisorError::KillSwitchActive(reason.unwrap_or_else(|| String::from("paused")))
			},
			CoordinatorError::QuotaSaverActive(reason) => {
				SupervisorError::QuotaSaverActive(reason)
			},
			CoordinatorError::DailyBudgetExhausted { used, limit } => {
				SupervisorError::DailyBudgetExhausted { used, limit }
			},
			other => SupervisorError::Coordinator(other),
		});
	}

	board.consume_helium_turn(now)?;
	let mut decision = backend.triage(req)?;
	canonicalize_decision_for_request(req, &mut decision)?;

	let quiet_digest = matches!(
		decision,
		SupervisorDecision::Ignore { .. } | SupervisorDecision::WaitUntil { .. }
	);
	let decision_label = serde_json::to_string(&decision)
		.unwrap_or_else(|_| format!("{decision:?}"));
	board.append_audit(AuditEntry {
		id:             format!("audit-{}", req.request_id),
		timestamp:      now,
		host_id:        req.host_id.clone(),
		trigger:        req.trigger.clone(),
		facts_observed: req.facts.clone(),
		decision:       decision_label,
		outcome:        String::from("triaged"),
		provenance_id:  req.provenance_id.clone(),
		proposal_id:    None,
		quiet_digest,
	})?;
	Ok(decision)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::policy::QuotaSnapshot;
	use jiff::SignedDuration;

	fn sample_req(scope_tier: ScopeTier) -> SupervisorRequest {
		SupervisorRequest {
			request_id:            String::from("req-1"),
			host_id:               HostId::local(),
			monitor_id:            Some(String::from("mon-wt")),
			scope_tier,
			trigger:               String::from("worktree_drift"),
			delta_summary:         String::from("1 branch ahead of main"),
			facts:                 vec![String::from("branch=feat-x"), String::from("clean=true")],
			provenance_id:         String::from("evt:wt:1"),
			remaining_daily_turns: 59,
			quota_state:           QuotaSaverState::unknown("test", true),
			available_verbs:       vec![String::from("verify_worktree")],
			allowed_actions:       vec![
				String::from("open_diff"),
				String::from("defer"),
				String::from("spawn_astra_draft"),
			],
		}
	}

	#[test]
	fn parses_all_decision_variants_and_strips_json_fences() {
		let fenced = "```json\n{\"decision\":\"ignore\",\"reason\":\"benign noise\"}\n```";
		assert_eq!(
			parse_supervisor_decision(fenced).unwrap(),
			SupervisorDecision::Ignore { reason: String::from("benign noise") }
		);

		let prop = r#"{
			"decision": "open_proposal",
			"severity": "urgent",
			"title": "PR #2482 review:p1",
			"summary": "roboomp flagged a possible race",
			"why": "GitHub PR watcher saw a new P1 comment",
			"what_happened": "review:p1 added on #2482",
			"options": [
				{"id": "spawn_astra_draft", "label": "Подготовить черновик фикса", "safe_for_g2_one_tap": true, "is_destructive": false}
			]
		}"#;
		assert!(matches!(
			parse_supervisor_decision(prop).unwrap(),
			SupervisorDecision::OpenProposal { severity: ProposalSeverity::Urgent, .. }
		));

		let wait = r#"{"decision":"wait_until","until":"2027-01-02T15:00:00Z","reason":"cooldown"}"#;
		assert!(matches!(
			parse_supervisor_decision(wait).unwrap(),
			SupervisorDecision::WaitUntil { .. }
		));

		// Rejects empty/malformed/fake complete without evidence.
		assert!(parse_supervisor_decision("not json").is_err());
		assert!(
			parse_supervisor_decision(r#"{"decision":"complete","summary":"done","evidence":[]}"#)
				.is_err()
		);
	}

	#[test]
	fn policy_gate_rejects_mutating_verb_on_tier0_work_repo() {
		let work_req = sample_req(ScopeTier::Tier0WorkReadOnly);
		let mutating = SupervisorDecision::RunTypedVerb {
			verb:   String::from("integrate_to_main"),
			target: String::from("/home/q/dev/work/psc/p2p-frontend"),
			args:   Value::Null,
			reason: String::from("merge"),
		};
		assert!(matches!(
			validate_decision_for_request(&work_req, &mutating),
			Err(SupervisorError::PolicyViolation(_))
		));

		// Read-only verify_worktree is allowed on Tier 0.
		let readonly = SupervisorDecision::RunTypedVerb {
			verb:   String::from("verify_worktree"),
			target: String::from("/home/q/dev/work/psc/p2p-frontend"),
			args:   Value::Null,
			reason: String::from("inspect"),
		};
		assert!(validate_decision_for_request(&work_req, &readonly).is_ok());

		// Unknown arbitrary verb (e.g. "bash") is always rejected.
		let bogus = SupervisorDecision::RunTypedVerb {
			verb:   String::from("bash"),
			target: String::from("/tmp"),
			args:   Value::Null,
			reason: String::from("bad"),
		};
		assert!(matches!(
			validate_decision_for_request(&sample_req(ScopeTier::Tier1PersonalAuto), &bogus),
			Err(SupervisorError::PolicyViolation(_))
		));

		// Compound / LLM-invented action IDs are rejected by the closed catalog.
		for bad_id in ["defer_or_archive", "manual_rebase", "restart_all"] {
			let mut bad_prop = SupervisorDecision::OpenProposal {
				severity:      ProposalSeverity::ActionNeeded,
				title:         String::from("Test"),
				summary:       String::from("Summary"),
				why:           String::from("Why"),
				what_happened: String::from("Happened"),
				options:       vec![ProposalOption {
					id:                  String::from(bad_id),
					label:               String::from("Label"),
					safe_for_g2_one_tap: false,
					is_destructive:      false,
				}],
			};
			assert!(
				matches!(
					canonicalize_decision_for_request(&sample_req(ScopeTier::Tier1PersonalAuto), &mut bad_prop),
					Err(SupervisorError::PolicyViolation(_))
				),
				"expected PolicyViolation for {bad_id}"
			);
		}

		// Out-of-scope canonical action (`restart_full_including_remote` when only
		// `restart_local_ui_and_daemon` and `defer` are allowed) is rejected.
		let mut release_req = sample_req(ScopeTier::Tier1PersonalAuto);
		release_req.allowed_actions =
			vec![String::from("restart_local_ui_and_daemon"), String::from("defer")];
		let mut widened = SupervisorDecision::OpenProposal {
			severity:      ProposalSeverity::ActionNeeded,
			title:         String::from("Update"),
			summary:       String::from("Summary"),
			why:           String::from("Why"),
			what_happened: String::from("Happened"),
			options:       vec![CanonicalAction::RestartFullIncludingRemote.option("Обновить всё")],
		};
		assert!(matches!(
			canonicalize_decision_for_request(&release_req, &mut widened),
			Err(SupervisorError::PolicyViolation(_))
		));

		// Authoritative G2 one-tap flag overrides LLM boolean during canonicalization.
		let mut escalated = SupervisorDecision::OpenProposal {
			severity:      ProposalSeverity::ActionNeeded,
			title:         String::from("Conflict"),
			summary:       String::from("Summary"),
			why:           String::from("Why"),
			what_happened: String::from("Happened"),
			options:       vec![ProposalOption {
				id:                  String::from("open_diff"),
				label:               String::from("Открыть сравнение"),
				safe_for_g2_one_tap: true, // LLM attempted unsafe 1-tap!
				is_destructive:      false,
			}],
		};
		assert!(matches!(
			validate_decision_for_request(&sample_req(ScopeTier::Tier1PersonalAuto), &escalated),
			Err(SupervisorError::PolicyViolation(_))
		));
		canonicalize_decision_for_request(&sample_req(ScopeTier::Tier1PersonalAuto), &mut escalated)
			.unwrap();
		if let SupervisorDecision::OpenProposal { options, .. } = escalated {
			assert!(!options[0].safe_for_g2_one_tap);
		}

		// SpawnWorker is strictly forbidden in Tier0WorkReadOnly scope.
		let worker_dec = SupervisorDecision::SpawnWorker {
			role:          String::from("astra"),
			model_hint:    None,
			prompt:        String::from("inspect"),
			done_criteria: String::from("report"),
			reason:        String::from("audit"),
		};
		assert!(matches!(
			validate_decision_for_request(&work_req, &worker_dec),
			Err(SupervisorError::PolicyViolation(_))
		));
		assert!(validate_decision_for_request(&sample_req(ScopeTier::Tier1PersonalAuto), &worker_dec).is_ok());

		// Unknown worker role outside `astra` | `neon` is rejected even in Tier 1.
		let bad_role = SupervisorDecision::SpawnWorker {
			role:          String::from("shell-admin"),
			model_hint:    None,
			prompt:        String::from("run"),
			done_criteria: String::from("done"),
			reason:        String::from("bad"),
		};
		assert!(matches!(
			validate_decision_for_request(&sample_req(ScopeTier::Tier1PersonalAuto), &bad_role),
			Err(SupervisorError::PolicyViolation(_))
		));
	}

	#[test]
	fn guarded_triage_enforces_kill_switch_quota_saver_budget_and_provenance() {
		let now: Timestamp = "2027-01-02T12:00:00Z".parse().unwrap();
		let mut board = SwarmBoard::in_memory(HostId::local());
		let mut mock = MockSupervisorBackend::new();
		mock.push_decision(&SupervisorDecision::Ignore { reason: String::from("ok") });

		// 1. Self-provenance suppressed before touching backend or budget.
		board.register_provenance("carly:self:1").unwrap();
		let mut self_req = sample_req(ScopeTier::Tier1PersonalAuto);
		self_req.provenance_id = String::from("carly:self:1");
		assert!(matches!(
			guarded_triage(&mut mock, &mut board, &self_req, now),
			Err(SupervisorError::SelfProvenanceSuppressed(_))
		));
		assert!(mock.received().is_empty());

		// 2. Kill-switch blocks triage.
		board.set_kill_switch(true, Some("manual".into()), now).unwrap();
		let req = sample_req(ScopeTier::Tier1PersonalAuto);
		assert!(matches!(
			guarded_triage(&mut mock, &mut board, &req, now),
			Err(SupervisorError::KillSwitchActive(_))
		));
		board.set_kill_switch(false, None, now).unwrap();

		// 3. QuotaSaver blocks triage.
		board
			.update_quota(
				Some(QuotaSnapshot {
					agy_remaining_fraction: 0.15,
					agy_reset_at:           now.checked_add(SignedDuration::from_hours(60)).unwrap(),
					cdx_remaining_fraction: Some(0.40),
					captured_at:            now,
					account_label:          None,
				}),
				now,
			)
			.unwrap();
		assert!(matches!(
			guarded_triage(&mut mock, &mut board, &req, now),
			Err(SupervisorError::QuotaSaverActive(_))
		));

		// Healthy quota allows triage and logs audit entry.
		board
			.update_quota(
				Some(QuotaSnapshot {
					agy_remaining_fraction: 0.65,
					agy_reset_at:           now.checked_add(SignedDuration::from_hours(60)).unwrap(),
					cdx_remaining_fraction: Some(0.40),
					captured_at:            now,
					account_label:          None,
				}),
				now,
			)
			.unwrap();
		board.set_daily_helium_limit(1).unwrap();
		let decision = guarded_triage(&mut mock, &mut board, &req, now).unwrap();
		assert!(matches!(decision, SupervisorDecision::Ignore { .. }));
		assert_eq!(board.remaining_helium_turns(now), 0);
		assert_eq!(board.snapshot(now).today_audit.len(), 1);

		// Second call hits daily budget cap.
		mock.push_decision(&SupervisorDecision::Ignore { reason: String::from("2") });
		assert!(matches!(
			guarded_triage(&mut mock, &mut board, &req, now),
			Err(SupervisorError::DailyBudgetExhausted { used: 1, limit: 1 })
		));
	}

	#[cfg(unix)]
	#[test]
	fn omp_supervisor_spawns_isolated_no_tools_child_and_reaps_when_idle() {
		let tmp = tempfile::tempdir().unwrap();
		let script = tmp.path().join("fake-omp.sh");
		let args_log = tmp.path().join("args.log");
		// Fake omp RPC script: logs args + TERN_CARLY_AGY and answers prompt with valid JSON decision.
		let body = format!(
			"#!/bin/sh\n\
			 printf 'ARGS:%s\\n' \"$*\" >> \"{log}\"\n\
			 printf 'ENV:%s\\n' \"$TERN_CARLY_AGY\" >> \"{log}\"\n\
			 printf '%s\\n' '{{\"type\":\"ready\"}}'\n\
			 while IFS= read -r line; do\n\
			   case \"$line\" in\n\
			     *'\"type\":\"prompt\"'*)\n\
			       id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\"\\([^\"]*\\)\".*/\\1/p')\n\
			       printf '%s\\n' '{{\"type\":\"message_end\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"{{\\\"decision\\\":\\\"ignore\\\",\\\"reason\\\":\\\"all clear\\\"}}\"}}]}}}}'\n\
			       printf '{{\"type\":\"prompt_result\",\"id\":\"%s\",\"success\":true}}\\n' \"$id\"\n\
			       ;;\n\
			   esac\n\
			 done\n",
			log = args_log.display()
		);
		fs::write(&script, body).unwrap();
		let run_script = script.clone();
		let launcher: Launcher = Arc::new(move || {
			let mut cmd = Command::new("/bin/sh");
			cmd.arg(&run_script);
			Ok(cmd)
		});

		let state_dir = tmp.path().join("state");
		let mut cfg = OmpSupervisorConfig::helium(launcher, state_dir.clone(), tmp.path().to_path_buf());
		cfg.idle_timeout = Duration::from_millis(10);
		cfg.turn_timeout = Duration::from_secs(5);
		let mut backend = OmpSupervisorBackend::new(cfg);

		assert!(!backend.is_running());
		let decision = backend.triage(&sample_req(ScopeTier::Tier1PersonalAuto)).unwrap();
		assert_eq!(decision, SupervisorDecision::Ignore { reason: String::from("all clear") });
		assert!(backend.is_running());

		let logged = fs::read_to_string(&args_log).unwrap();
		assert!(logged.contains("--no-tools"), "{logged}");
		assert!(!logged.contains("--tools "), "must strip --tools: {logged}");
		assert!(!logged.contains("--continue"), "must NEVER use --continue: {logged}");
		assert!(logged.contains("supervisor-sessions"), "{logged}");
		assert!(logged.contains("ENV:1"), "HELIUM_LOW must set TERN_CARLY_AGY=1: {logged}");

		// Idle reaper shuts down child after idle_timeout.
		assert!(backend.reap_if_idle(Instant::now() + Duration::from_secs(1)));
		assert!(!backend.is_running());
	}

	#[test]
	#[ignore = "requires live omp + antigravity-cli Helium quota"]
	fn live_helium_supervisor_smoke() {
		let tmp = tempfile::tempdir().unwrap();
		let decision = OmpSupervisorBackend::live_smoke(tmp.path().to_path_buf()).unwrap();
		eprintln!("[LIVE SMOKE] decision = {}", serde_json::to_string_pretty(&decision).unwrap());
		assert!(matches!(
			decision,
			SupervisorDecision::Ignore { .. }
				| SupervisorDecision::WaitUntil { .. }
				| SupervisorDecision::RequestEvidence { .. }
		));
	}

	#[test]
	#[ignore = "requires live omp + antigravity-cli Helium quota; runs all 4 real proactive scenarios"]
	fn live_four_scenarios_helium_drill() {
		use crate::{
			autopilot::{BranchProvenance, IntegrateRequest, IntegrationOutcome, integrate_to_main},
			policy::{
				DEFAULT_QUOTA_DASHBOARD_URL, QuotaPolicy, QuotaStatus, WorkRepoClassifier,
				fetch_dashboard_quota,
			},
		};

		let tmp = tempfile::tempdir().unwrap();
		let agent_dir = tmp.path().join("omp-agent");
		let omp_bin = std::env::var_os("TERN_CARLY_TEST_OMP")
			.map(PathBuf::from)
			.unwrap_or_else(|| PathBuf::from("omp"));
		let launcher: Launcher = Arc::new(move || {
			let mut cmd = Command::new(&omp_bin);
			cmd.env_remove("PI_PROFILE")
				.env("PI_CODING_AGENT_DIR", &agent_dir);
			for (key, _) in std::env::vars_os() {
				if key.as_encoded_bytes().starts_with(b"TERN_") {
					cmd.env_remove(key);
				}
			}
			Ok(cmd)
		});

		let state_dir = tmp.path().join("supervisor-state");
		let mut cfg = OmpSupervisorConfig::helium(launcher, state_dir, tmp.path().to_path_buf());
		cfg.turn_timeout = Duration::from_secs(90);
		let mut backend = OmpSupervisorBackend::new(cfg);
		let now = Timestamp::now();

		// --- Live Quota Dashboard check ---
		let live_quota = fetch_dashboard_quota(DEFAULT_QUOTA_DASHBOARD_URL, now);
		let quota_policy = QuotaPolicy::default();
		let live_quota_state = match &live_quota {
			Ok(snap) => {
				let st = quota_policy.evaluate(snap.as_ref(), now);
				eprintln!(
					"[LIVE QUOTA] endpoint={DEFAULT_QUOTA_DASHBOARD_URL} status={:?} rem={:?} reset_in={:?} reason={}",
					st.status, st.agy_remaining_fraction, st.agy_reset_in, st.reason
				);
				st
			},
			Err(err) => {
				eprintln!("[LIVE QUOTA] unreachable ({err}); continuing with synthetic healthy quota");
				quota_policy.evaluate(None, now)
			},
		};

		// --- CASE A: Real temp git repo conflict on personal repo ---
		let repo = tmp.path().join("personal-tern");
		fs::create_dir_all(&repo).unwrap();
		let git = |dir: &Path, args: &[&str]| -> String {
			let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
			assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
			String::from_utf8_lossy(&out.stdout).trim().to_owned()
		};
		git(&repo, &["init", "-b", "main"]);
		git(&repo, &["config", "user.email", "carly-drill@example.com"]);
		git(&repo, &["config", "user.name", "Carly Drill"]);
		fs::create_dir_all(repo.join("src")).unwrap();
		fs::write(repo.join("src/hud.rs"), "pub const TITLE: &str = \"v1\";\n").unwrap();
		git(&repo, &["add", "."]);
		git(&repo, &["commit", "-m", "init"]);

		let feat_wt = tmp.path().join("personal-tern-feat-hud");
		git(&repo, &["worktree", "add", "-b", "feat/hud-refresh", feat_wt.to_str().unwrap()]);
		fs::write(feat_wt.join("src/hud.rs"), "pub const TITLE: &str = \"feat\";\n").unwrap();
		git(&feat_wt, &["add", "."]);
		git(&feat_wt, &["commit", "-m", "feat: hud title"]);
		let feat_sha = git(&feat_wt, &["rev-parse", "HEAD"]);

		// Diverge main on the same file to trigger real conflict / non-fast-forward.
		fs::write(repo.join("src/hud.rs"), "pub const TITLE: &str = \"main-hotfix\";\n").unwrap();
		git(&repo, &["add", "."]);
		git(&repo, &["commit", "-m", "hotfix: main hud title"]);
		let main_sha = git(&repo, &["rev-parse", "HEAD"]);

		let classifier =
			WorkRepoClassifier::from_yaml_str("version: 1\nrepos: []\n", tmp.path().join("work"));
		let outcome = integrate_to_main(&classifier, &IntegrateRequest {
			worktree_path:     feat_wt,
			target_branch:     String::from("main"),
			provenance:        Some(BranchProvenance {
				task_id:             String::from("task-hud-1"),
				expected_source_sha: feat_sha.clone(),
				expected_base_sha:   None,
				verified_origin:     true,
			}),
			verify_cmd:        None,
			push_remote:       None,
			active_panes:      Vec::new(),
			recent_mtime_veto: Duration::ZERO,
			now,
		})
		.unwrap();
		let IntegrationOutcome::NeedsProposal { code, reason } = outcome else {
			panic!("expected NeedsProposal for diverged conflict, got {outcome:?}");
		};
		assert_eq!(code, "non_fast_forward");

		let req_a = SupervisorRequest {
			request_id:            String::from("drill-case-a"),
			host_id:               HostId::local(),
			monitor_id:            Some(String::from("mon-worktree")),
			scope_tier:            ScopeTier::Tier1PersonalAuto,
			trigger:               String::from("worktree_integration_conflict"),
			delta_summary:         format!("Autopilot integrate_to_main stopped: {code} ({reason})"),
			facts:                 vec![
				String::from("repo=personal-tern (Tier1PersonalAuto)"),
				String::from("branch=feat/hud-refresh"),
				format!("source_sha={feat_sha}"),
				format!("target_sha={main_sha}"),
				String::from("conflict_file=src/hud.rs modified on both main and feat/hud-refresh"),
			],
			provenance_id:         String::from("drill:case-a"),
			remaining_daily_turns: 58,
			quota_state:           live_quota_state.clone(),
			available_verbs:       vec![String::from("verify_worktree")],
			allowed_actions:       vec![
				String::from("open_diff"),
				String::from("defer"),
				String::from("archive_branch"),
			],
		};
		let dec_a = backend.triage(&req_a).unwrap();
		eprintln!(
			"[LIVE HELIUM · CASE A (Worktree Conflict)]\n{}",
			serde_json::to_string_pretty(&dec_a).unwrap()
		);
		let SupervisorDecision::OpenProposal { options: opts_a, .. } = &dec_a else {
			panic!("Case A expected OpenProposal, got {dec_a:?}");
		};
		assert!(opts_a.iter().any(|o| o.id == "open_diff" && !o.safe_for_g2_one_tap), "Case A must offer canonical open_diff: {opts_a:?}");
		assert!(opts_a.iter().any(|o| o.id == "defer" && o.safe_for_g2_one_tap), "Case A must offer canonical defer: {opts_a:?}");
		for opt in opts_a {
			let lower = opt.label.to_lowercase();
			assert!(!lower.contains("вариант a") && !lower.contains("вариант а"), "Case A label has IVR prefix: {}", opt.label);
		}

		// --- CASE B: «Учёба» l0-log-odds 6 notation questions ---
		let req_b = SupervisorRequest {
			request_id:            String::from("drill-case-b"),
			host_id:               HostId::local(),
			monitor_id:            Some(String::from("mon-tern-learn")),
			scope_tier:            ScopeTier::Tier1PersonalAuto,
			trigger:               String::from("tern_learn_friction"),
			delta_summary:         String::from(
				"Node l0-log-odds hit 6 SideQuestionAsked friction signals in Разбор on basic notation; pane is currently Active.",
			),
			facts:                 vec![
				String::from("node_id=l0-log-odds"),
				String::from("side_questions=6: Σ, P(A|B), p_upper, (0,1) open interval, LR, odds vs odd/even"),
				String::from("pattern=systemic prerequisite notation gap, not a single typo"),
				String::from("policy=never modify active curriculum/fsrs.sqlite directly; may prepare silent reflection draft .org via hidden Astra worker and hold Proposal until Idle >= 3m"),
			],
			provenance_id:         String::from("drill:case-b"),
			remaining_daily_turns: 57,
			quota_state:           live_quota_state.clone(),
			available_verbs:       Vec::new(),
			allowed_actions:       vec![
				String::from("open_reflection"),
				String::from("apply_learning_plan"),
				String::from("defer"),
			],
		};
		let dec_b = backend.triage(&req_b).unwrap();
		eprintln!(
			"[LIVE HELIUM · CASE B (Учёба l0-log-odds)]\n{}",
			serde_json::to_string_pretty(&dec_b).unwrap()
		);
		assert!(
			matches!(dec_b, SupervisorDecision::SpawnWorker { .. } | SupervisorDecision::OpenProposal { .. }),
			"Case B expected SpawnWorker or OpenProposal, got {dec_b:?}"
		);

		// --- CASE C: Upstream PR #2482 roboomp review:p1 + QuotaSaver check ---
		let mut board = SwarmBoard::in_memory(HostId::local());
		let saver_state = board
			.update_quota(
				Some(QuotaSnapshot {
					agy_remaining_fraction: 0.16,
					agy_reset_at:           now.checked_add(SignedDuration::from_hours(60)).unwrap(),
					cdx_remaining_fraction: Some(0.32),
					captured_at:            now,
					account_label:          Some(String::from("owner")),
				}),
				now,
			)
			.unwrap();
		assert_eq!(saver_state.status, QuotaStatus::QuotaSaver);
		assert!(saver_state.allow_fallback_to_codex);
		let mut mock_guard = MockSupervisorBackend::new();
		let req_c = SupervisorRequest {
			request_id:            String::from("drill-case-c"),
			host_id:               HostId::local(),
			monitor_id:            Some(String::from("mon-external-pr")),
			scope_tier:            ScopeTier::Tier1PersonalAuto,
			trigger:               String::from("github_pr_review_p1"),
			delta_summary:         String::from(
				"Upstream PR stencil-hq/tern#2482 received roboomp review:p1 comment flagging a possible race when closing media lane.",
			),
			facts:                 vec![
				String::from("repo=stencil-hq/tern"),
				String::from("pr=#2482"),
				String::from("reviewer=roboomp"),
				String::from("label=review:p1"),
				String::from("summary=Bot flagged a possible race when closing media lane during reconnect (not yet verified as confirmed bug)"),
				String::from("policy=can open Proposal or spawn hidden Astra/Codex worker to verify and draft fix + run tests, never push to PR without owner approval"),
			],
			provenance_id:         String::from("drill:case-c"),
			remaining_daily_turns: 56,
			quota_state:           live_quota_state.clone(),
			available_verbs:       Vec::new(),
			allowed_actions:       vec![
				String::from("spawn_astra_draft"),
				String::from("open_pr_desktop"),
				String::from("defer"),
			],
		};
		// Verify QuotaSaver blocks guarded_triage when AGY=16% & reset>=48h.
		let blocked = guarded_triage(&mut mock_guard, &mut board, &req_c, now).unwrap_err();
		assert!(matches!(blocked, SupervisorError::QuotaSaverActive(_)));
		eprintln!("[LIVE HELIUM · CASE C (QuotaSaver gate)] AGY=16%, reset=60h, Cdx=32% -> blocked={blocked}, fallback_to_codex={}", saver_state.allow_fallback_to_codex);

		// Now run live Helium triage under healthy quota.
		let dec_c = backend.triage(&req_c).unwrap();
		eprintln!(
			"[LIVE HELIUM · CASE C (PR #2482 roboomp review:p1)]\n{}",
			serde_json::to_string_pretty(&dec_c).unwrap()
		);
		assert!(
			matches!(dec_c, SupervisorDecision::OpenProposal { .. } | SupervisorDecision::SpawnWorker { .. }),
			"Case C expected OpenProposal or SpawnWorker, got {dec_c:?}"
		);

		// --- CASE D: Tern fork update (gui + daemon staged, remote stale and NOT staged) ---
		let req_d = SupervisorRequest {
			request_id:            String::from("drill-case-d"),
			host_id:               HostId::local(),
			monitor_id:            Some(String::from("mon-release-drift")),
			scope_tier:            ScopeTier::Tier1PersonalAuto,
			trigger:               String::from("tern_release_drift"),
			delta_summary:         String::from(
				"Local Tern fork build is ready for gui and daemon (handoff preserves live PTYs); tern-remote.service is still on an older SHA and is NOT staged for restart.",
			),
			facts:                 vec![
				String::from("gui_status=staged_ready"),
				String::from("daemon_status=staged_ready (handoff preserves existing PTY sessions)"),
				String::from("remote_status=stale_not_staged (running old SHA 9a1b2c3 vs release.json f4e5d6a)"),
				String::from("safe_window=true (no active voice call, no active guarded-run)"),
				String::from("policy=never claim everything is updated while remote is stale; never say sessions will be killed; offer restart_local_ui_and_daemon or defer"),
			],
			provenance_id:         String::from("drill:case-d"),
			remaining_daily_turns: 55,
			quota_state:           live_quota_state,
			available_verbs:       Vec::new(),
			allowed_actions:       vec![
				String::from("restart_local_ui_and_daemon"),
				String::from("defer"),
			],
		};
		let dec_d = backend.triage(&req_d).unwrap();
		eprintln!(
			"[LIVE HELIUM · CASE D (Tern Release Drift)]\n{}",
			serde_json::to_string_pretty(&dec_d).unwrap()
		);
		let SupervisorDecision::OpenProposal { options: opts_d, summary: sum_d, .. } = &dec_d else {
			panic!("Case D expected OpenProposal, got {dec_d:?}");
		};
		assert!(
			opts_d.iter().any(|o| o.id == "restart_local_ui_and_daemon" && !o.safe_for_g2_one_tap),
			"Case D must use exact canonical restart_local_ui_and_daemon: {opts_d:?}"
		);
		assert!(
			opts_d.iter().any(|o| o.id == "defer" && o.safe_for_g2_one_tap),
			"Case D must use exact canonical defer: {opts_d:?}"
		);
		assert!(
			!sum_d.to_lowercase().contains("перезапустить сессии"),
			"Case D must not claim handoff restarts sessions: {sum_d}"
		);

		backend.shutdown();
	}
}
