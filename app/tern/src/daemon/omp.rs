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
