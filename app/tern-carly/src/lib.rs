//! Carly, Tern's personal assistant, without its UI: an omp agent driven
//! over RPC, her memory and her scheduled tasks.
//!
//! Carly runs on the user's own omp (`omp --mode rpc`, on the model role the
//! host picks, `@smol` by default) with omp's file and shell tools (`read`,
//! `grep`, `bash`, `write`, starting in her workspace) and none of its other
//! coding tools: the host app hands in its own as RPC host tools ([`Tool`];
//! Tern's switch tabs and blocks, read them and type into them), answered
//! through [`Agent::answer`], and Carly brings her memory tools, which run
//! here. omp's realtime voice (`live_start`) talks to the user and delegates to
//! the same agent, so voice requests reach the same tools.
//!
//! ```text
//!  window ──ask/task/voice─▶ Carly ──JSON lines──▶ omp --mode rpc
//!     ▲                         │  ◀── frames ──────┘   (model, sign-ins)
//!     └──── Event (reply, tool calls, alerts, voice) ┘
//! ```
//!
//! - [`event`]: what crosses between Carly and her window (tools, calls,
//!   answers, [`Event`]s), on every target.
//! - [`rpc`]: the child process and its line protocol.
//! - [`agent`]: [`Agent`], the queue of work, turns and events.
//! - [`memory`]: the workspace of Markdown files (openclaw's layout).
//! - [`heartbeat`]: the periodic check's prompt and all-clear contract.
//! - [`schedule`]: persistent task definitions, triggers and run history.
//! - [`remote`]: a hosted Carly's API as data, on every target.
//! - [`worker`]: a hosted Carly on a thread of her own, for a daemon.
//! - [`prompt`]: the system prompt, the voice's instructions, requests, and
//!   their parsing back into what the host wrapped around them.
//! - [`history`]: the conversation omp keeps, read back as exchanges for the
//!   window to show.
//!
//! The engine ([`agent`], [`rpc`], [`memory`], [`worker`]) needs threads,
//! processes and a disk, so it is not built for wasm32; the window's types
//! build everywhere.

mod i18n;

/// Carly's private ACP conversation uses the login shell's `agy acp`, not
/// an OAuth export into an isolated OMP profile.
pub const HELIUM_LOW: &str = "antigravity-cli/gemini-helium:low";

#[cfg(native)]
pub mod agent;
#[cfg(native)]
pub mod autopilot;
pub mod coordinator;
pub mod event;
#[cfg(desktop)]
pub mod gemini;
pub mod heartbeat;
pub mod history;
#[cfg(native)]
pub mod memory;
pub mod policy;
pub mod prompt;
pub mod remote;
pub mod replay;
#[cfg(native)]
pub mod rpc;
pub mod schedule;
#[cfg(native)]
pub mod supervisor;
#[cfg(native)]
pub mod worker;

#[cfg(native)]
pub use agent::{Agent, Config, IDLE};
pub use coordinator::{
	AuditEntry, CanonicalAction, CoordinatorError, DecisionOutcome, Evidence, ExecutionTarget,
	HeliumBudget, HostId, KillSwitch, Monitor, MonitorKind, Proposal, ProposalDecision,
	ProposalOption, ProposalSeverity, ProposalStatus, Run as SwarmRun, RunOutcome, ShaCheck,
	ShaLock, SwarmBoard, SwarmSnapshot, Task as SwarmTask, TaskState, VoiceBriefing, VoicePurpose,
	build_voice_briefing, build_voice_briefing_parts,
};
pub use event::{
	Answer, Attachment, Call, Dictation, Event, Image, Origin, Tool, ToolState, Voice,
};
pub use history::{Exchange, Step};
pub use policy::{
	ActionGate, Classification, ClassificationReason, ControlPlaneReason, QuotaPolicy,
	QuotaSaverState, QuotaSnapshot, QuotaStatus, ScopeTier, WorkRepoClassifier, WorkRepoEntry,
	control_plane_hit, evaluate_mutation_gate, is_control_plane_path, normalize_git_remote,
	parse_dashboard_quota_json,
};
pub use prompt::{Asked, ContextTarget, Mention, MentionKind, Request};
#[cfg(native)]
pub use rpc::Launcher;
pub use schedule::{
	By, Days, DelegationContext, DelegationId, DelegationNotification, DelegationState,
	DelegationTask, ExecutionScope, Outcome, Run, Schedule, ScheduleError, Task, TaskId, When,
};
#[cfg(native)]
pub use supervisor::{
	MockSupervisorBackend, OmpSupervisorBackend, OmpSupervisorConfig, SupervisorBackend,
	SupervisorDecision, SupervisorError, SupervisorRequest, canonicalize_decision_for_request,
	guarded_triage, parse_supervisor_decision, validate_decision_for_request,
};
