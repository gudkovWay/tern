//! omp sessions' payloads ([`super::wire::Request::Omp`],
//! [`super::wire::Reply::Omp`]): JSON, as git sessions' are.
//!
//! A window that cannot run omp itself (a browser tab, iOS) or wants its
//! host's (a remote host's git AI help) holds a session with that host's
//! daemon: it posts inference requests to the daemon's shared
//! `omp auth-gateway stdio` ([`OmpRequest::Post`]), any number in flight,
//! each answered under its ticket ([`OmpReply::Posted`]) in whatever order
//! they finish. From [`super::wire::CARLY_LEVEL`] the daemon also hosts the
//! window's Carly ([`OmpRequest::Agent`], [`OmpReply::Agent`]): one per user
//! and window key, parked when her holder goes. Built on every target: the
//! window side runs everywhere.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub mod lens;
pub(crate) mod prompt;

/// Base64 serde adapter for compact raw Opus packets inside JSON wire frames.
mod opus_b64 {
	use serde::{Deserialize, Deserializer, Serializer};
	use stencil_encoding::base64::{Engine as _, STANDARD};

	const MAX_OPUS_B64_BYTES: usize = 2_048;
	const MAX_OPUS_BYTES: usize = 1_275;

	pub(super) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
		serializer.serialize_str(&STANDARD.encode(bytes))
	}

	pub(super) fn deserialize<'de, D: Deserializer<'de>>(
		deserializer: D,
	) -> Result<Vec<u8>, D::Error> {
		let encoded = String::deserialize(deserializer)?;
		if encoded.len() > MAX_OPUS_B64_BYTES {
			return Err(serde::de::Error::custom("encoded opus frame exceeds 2048 bytes"));
		}
		let bytes = STANDARD
			.decode(encoded.as_bytes())
			.map_err(serde::de::Error::custom)?;
		if bytes.len() > MAX_OPUS_BYTES {
			return Err(serde::de::Error::custom("decoded opus frame exceeds 1275 bytes"));
		}
		Ok(bytes)
	}
}

/// Live voice bridge requests carried on an [`OmpRequest::Voice`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceRequest {
	/// Start a host-bridged headless WebRTC or Gemini Live voice call (`voice`:
	/// empty for host/omp default; optional `purpose` for proactive proposal
	/// briefings).
	Start {
		/// Requested realtime voice name, or empty for default.
		voice:   String,
		/// Optional voice purpose (`Interactive` by default; `ProposalBriefing`
		/// for accepted proactive briefing calls).
		#[serde(default, skip_serializing_if = "Option::is_none")]
		purpose: Option<tern_carly::coordinator::VoicePurpose>,
	},
	/// Mute or unmute upstream microphone audio.
	Mute(bool),
	/// Stop the active live voice call and tear down the WebRTC peer.
	Stop,
	/// Interrupt Carly's current spoken reply (barge-in).
	Interrupt,
	/// One upstream 20 ms raw Opus frame from the client microphone.
	Audio {
		/// Monotonic frame sequence number.
		seq:  u32,
		/// Raw Opus payload bytes (base64 on the wire).
		#[serde(with = "opus_b64")]
		opus: Vec<u8>,
	},
}

/// Live voice bridge replies carried on an [`OmpReply::Voice`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum VoiceReply {
	/// One downstream 20 ms raw Opus frame from the remote Realtime WebRTC track.
	Audio {
		/// Monotonic frame sequence number.
		seq:  u32,
		/// Raw Opus payload bytes (base64 on the wire).
		#[serde(with = "opus_b64")]
		opus: Vec<u8>,
	},
	/// A lifecycle, phase, transcript, or error event from the voice bridge.
	Event(VoiceBridgeEvent),
}

/// Events emitted by the host daemon's live voice bridge for the calling client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum VoiceBridgeEvent {
	/// Phase update: `"connecting"`, `"listening"`, `"speaking"`, `"working"`,
	/// `"muted"`, or `"error"`.
	Phase(String),
	/// User speech transcript (`(text, is_final)`).
	Heard(String, bool),
	/// Carly's spoken transcript (`(text, is_final)`).
	Said(String, bool),
	/// The live voice call ended (`Some(error)` when it failed or was rejected).
	Ended(Option<String>),
}

/// JSON payload carried on [`super::wire::Request::CarlyBoard`] (level
/// [`super::wire::CARLY_SWARM_LEVEL`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CarlyBoardRequest {
	/// Fetch the current [`tern_carly::coordinator::SwarmSnapshot`].
	Snapshot,
	/// Idempotently decide a pending daemon Proposal (with live `ShaLock` check).
	DecideProposal {
		/// Proposal identifier.
		proposal_id: String,
		/// Proposal revision seen by the caller.
		revision:    u64,
		/// Selected option action id.
		action_id:   String,
		/// Approving actor id (e.g. `"owner"`).
		actor:       String,
		/// Originating UI surface (`"desktop"`, `"phone"`, `"g2"`, `"voice"`, `"cli"`).
		surface:     String,
	},
	/// Toggle the daemon-confirmed global background Kill-Switch.
	SetPaused {
		/// `true` to pause all background L1/L2 and Tier 1 autopilot work.
		paused: bool,
		/// Optional human-readable pause reason.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		reason: Option<String>,
	},
	/// Promote an existing hidden Carly worker PTY into a visible tab and
	/// immediately revoke Carly's automatic send rights.
	PromoteWorker {
		/// Live hidden worker pane id.
		pane_id:       u64,
		/// Target visible window key (`""` for primary/focused window).
		target_window: String,
	},
}

/// JSON payload carried on [`super::wire::Reply::CarlyBoard`] (level
/// [`super::wire::CARLY_SWARM_LEVEL`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CarlyBoardReply {
	/// Complete read-only projection for Desktop/Mobile `CarlyView` & CLI.
	Snapshot(tern_carly::coordinator::SwarmSnapshot),
	/// Decided Proposal state returned from `DecideProposal`.
	Proposal(tern_carly::coordinator::Proposal),
	/// Updated daemon-confirmed Kill-Switch state returned from `SetPaused`.
	KillSwitch(tern_carly::coordinator::KillSwitch),
	/// Hidden worker PTY was promoted into a visible tab.
	Promoted {
		/// Promoted pane id.
		pane_id:       u64,
		/// Window key now showing the pane.
		target_window: String,
	},
	/// Structured error message when an operation was refused or failed.
	Error {
		/// Concise error explanation.
		message: String,
	},
}

/// What a window asks an omp session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OmpRequest {
	/// POST `body` to `path` (`/v1/chat/completions`) of the host's shared
	/// `omp auth-gateway stdio`, answered by [`OmpReply::Posted`] under
	/// `ticket`.
	Post {
		/// What the answer names (the window picks it).
		ticket:     u64,
		/// The gateway path.
		path:       String,
		/// The request body.
		body:       Value,
		/// How long omp may take to answer, in milliseconds.
		timeout_ms: u64,
	},
	/// Drop `ticket`'s answer (best effort: omp still finishes it).
	Cancel {
		/// The post.
		ticket: u64,
	},
	/// A message for this window's hosted Carly (level
	/// [`super::wire::CARLY_LEVEL`]).
	Agent(tern_carly::remote::Request),
	/// Companion window protocol (level [`super::wire::LENS_LEVEL`]).
	Lens(lens::Message),
	/// Conditional structured answer or read-only observation.
	Prompt(prompt::Request),
	/// Host-bridged real-time live voice control and 20 ms Opus frames.
	Voice(VoiceRequest),
	/// Save a Telegram/AyuGram cloud draft via the host's local owner-only
	/// `ayugram-mcp.sock` (`search_chats` + `create_draft`).
	AyugramDraft {
		/// Caller-chosen ticket to correlate the reply.
		ticket: u64,
		/// Target chat title to match in AyuGram.
		chat:   String,
		/// Draft message text.
		text:   String,
	},
	/// End the session: answers in flight are dropped and a held Carly
	/// parks.
	Close,
}

/// What an omp session reports.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum OmpReply {
	/// The answer to [`OmpRequest::Post`] `ticket`: the response body, or
	/// why there is none.
	Posted {
		/// The post.
		ticket: u64,
		/// The response body, or why not.
		result: Result<Value, OmpFailure>,
	},
	/// What the window's hosted Carly reports.
	Agent(tern_carly::remote::Reply),
	/// The latest page, a one-shot control or the loss of its publisher.
	Lens(lens::Message),
	/// A host observation, never an agent completion.
	Prompt(prompt::Reply),
	/// Downstream 20 ms Opus frames and voice lifecycle/transcript events.
	Voice(VoiceReply),
	/// Outcome of [`OmpRequest::AyugramDraft`]: matched chat title on success,
	/// or a brief user-facing reason when AyuGram MCP is unavailable/unmatched.
	AyugramDraft {
		/// Matches the request ticket.
		ticket: u64,
		/// `Ok(matched_chat_title)` or `Err(reason)`.
		result: Result<String, String>,
	},
}

/// Why a post has no answer (`stencil_git::omp::OmpError` on the host, plus
/// the link's own).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum OmpFailure {
	/// No omp on the host.
	#[error("{}", stencil_i18n::tr!("daemon.omp.omp_found_ai_help_runs_through"))]
	Missing,
	/// The host cannot run it.
	#[error("{}", stencil_i18n::tr!(
		"daemon.omp.run_omp",
		value_1 = stencil_i18n::Arg::display(&_0),
	))]
	Start(String),
	/// It ended before answering (why, from its stderr).
	#[error("{0}")]
	Exited(String),
	/// No answer within the post's deadline.
	#[error("{}", stencil_i18n::tr!(
		"daemon.omp.omp_did_answer_within_s",
		value_1 = stencil_i18n::Arg::display(&(ms / 1000)),
	))]
	Timeout {
		/// The deadline, in milliseconds.
		ms: u64,
	},
	/// omp answered with an error status (the provider's or gateway's).
	#[error("{}", stencil_i18n::tr!(
		"daemon.omp.omp",
		message = stencil_i18n::Arg::display(&message),
	))]
	Status {
		/// HTTP-style status.
		status:  u16,
		/// What went wrong.
		message: String,
	},
	/// The link to the host dropped with the post in flight (window-side).
	#[error("{}", stencil_i18n::tr!("daemon.omp.connection_host_dropped_before_omp_answered"))]
	Lost,
	/// Over a per-client cap, or a host that cannot run omp.
	#[error("{0}")]
	Refused(String),
}

#[cfg(desktop)]
impl From<stencil_git::omp::OmpError> for OmpFailure {
	fn from(error: stencil_git::omp::OmpError) -> Self {
		use stencil_git::omp::OmpError;
		match error {
			OmpError::Missing => Self::Missing,
			OmpError::Start(error) => Self::Start(error.to_string()),
			OmpError::Exited(why) => Self::Exited(why),
			OmpError::Timeout(after) => {
				Self::Timeout { ms: u64::try_from(after.as_millis()).unwrap_or(u64::MAX) }
			},
			OmpError::Status { status, message } => Self::Status { status, message },
		}
	}
}
