//! Server-issued compare-and-set for a structured question. A mirror's
//! document epochs are process-local and never travel over the wire.

use serde::{Deserialize, Serialize};

use crate::attention::{Answer, Prompt};

/// Maximum transit time of a confirmed answer. Measured from the watch's
/// round trip, not by comparing the two machines' wall clocks.
pub(crate) const TIMEOUT_MS: u64 = 5000;

/// A particular daemon, pane lifetime and question observed by one
/// connection's OmpSession. The session id is never reused on that link.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
	pub run:      u64,
	pub pane:     u64,
	pub instance: u64,
	pub question: u64,
	pub conn:     u64,
	pub watch:    u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
	/// Match the mirror against the authoritative TSP surface and frame.
	Watch { pane: u64, surface: u32, frame: u64, prompt: Box<Prompt> },
	/// `age_ms` since receiving Bound, on a *new* one-shot subscription.
	Answer { key: Key, age_ms: u64, answer: Answer },
	/// Never carries an answer. May use a new connection after link loss.
	Status { key: Key, ticket: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
	Bound(Key),
	/// The host passed every event to the listening terminal, not an agent ACK.
	Accepted,
	Closed,
	Open,
	Unknown,
}
