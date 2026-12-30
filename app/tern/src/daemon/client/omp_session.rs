//! The daemon machine's omp: gateway posts and the hosted Carly
//! ([`Client::omp_session`]).

use stencil_hash::HashSet;

use super::*;
use crate::daemon::omp::{lens::Message as Lens, prompt};

/// What an [`OmpSession`] shares with the reader.
#[derive(Debug, Default)]
pub(super) struct OmpInbox {
	/// Everything that arrived or waits, under one lock.
	state: Mutex<OmpState>,
}

/// An [`OmpInbox`]'s state.
#[derive(Debug, Default)]
struct OmpState {
	/// Posts sent and not answered (nor cancelled), by ticket.
	posts:      HashSet<u64>,
	/// Answers not taken yet.
	answers:    VecDeque<(u64, Result<serde_json::Value, OmpFailure>)>,
	/// The hosted Carly's last
	/// [`Request::Open`](tern_carly::remote::Request::Open) sent: sent
	/// again on the next connection.
	open:       Option<tern_carly::remote::Open>,
	/// The newest hosted Carly reply number seen.
	seen:       Option<u64>,
	/// Hosted Carly replies not taken yet.
	agent:      VecDeque<tern_carly::remote::Reply>,
	/// Desktop subscriptions survive a redial; pages and controls do not.
	watching:   bool,
	lens:       VecDeque<Lens>,
	/// One observation or conditional submission per dedicated session.
	prompt:     Option<prompt::Reply>,
	generation: Option<u64>,
}

impl OmpInbox {
	/// Files a reply ([`crate::daemon::omp::OmpReply`] JSON): an answer to a
	/// post still waiting.
	pub(super) fn file(&self, id: u64, json: &str) {
		use crate::daemon::omp::OmpReply;
		match serde_json::from_str::<OmpReply>(json) {
			Ok(OmpReply::Posted { ticket, result }) => {
				let mut state = self.state.lock();
				if state.posts.remove(&ticket) {
					state.answers.push_back((ticket, result));
				}
			},
			Ok(OmpReply::Agent(reply)) => {
				use tern_carly::remote::Reply;
				let mut state = self.state.lock();
				match &reply {
					// A replay of what arrived already.
					Reply::Events { seq, .. } if state.seen.is_some_and(|seen| *seq <= seen) => return,
					Reply::Events { seq, .. } => state.seen = Some(*seq),
					// A new agent numbers from the start.
					Reply::Opened { fresh: true, .. } => state.seen = None,
					_ => {},
				}
				state.agent.push_back(reply);
			},
			Ok(OmpReply::Prompt(reply)) => {
				let mut state = self.state.lock();
				if state.generation.is_some() {
					state.prompt = Some(reply);
				}
			},
			Ok(OmpReply::Lens(message)) => {
				let mut state = self.state.lock();
				if let Lens::Page { from, .. } | Lens::Gone(from) = &message {
					state
						.lens
						.retain(|m| !matches!(m, Lens::Page { from: n, .. } if n == from));
				}
				// A stalled client must not accumulate old requests. Losing
				// a keypress is preferable to applying it to a new target.
				if state.lens.len() == 32 {
					state.lens.pop_front();
				}
				state.lens.push_back(message);
			},
			Err(error) => tracing::warn!(id, %error, "malformed omp reply"),
		}
	}

	/// Picks up on a new link as session `id` of `shared`: posts in flight
	/// fail as [`OmpFailure::Lost`] (inference is not asked again), and the
	/// kept hosted Carly open goes out again, leaving her with a window that
	/// took her meanwhile (`take: false`) and asking for the replies after
	/// the last one seen.
	pub(super) fn reconnect(&self, shared: &Shared, id: u64) {
		let (watching, open) = {
			let mut state = self.state.lock();
			if state.generation.take().is_some() {
				state.prompt = Some(prompt::Reply::Unknown);
			}
			state.lens.clear();
			state.lens.push_back(Lens::Gone(0));
			let OmpState { posts, answers, .. } = &mut *state;
			answers.extend(posts.drain().map(|ticket| (ticket, Err(OmpFailure::Lost))));
			(
				state.watching,
				state.open.clone().map(|mut open| {
					open.take = false;
					open.seen = state.seen;
					open
				}),
			)
		};
		if watching && shared.level() >= wire::LENS_LEVEL {
			send_omp(shared, id, &crate::daemon::omp::OmpRequest::Lens(Lens::Watch));
		}
		if let Some(open) = open {
			let request =
				crate::daemon::omp::OmpRequest::Agent(tern_carly::remote::Request::Open(open));
			send_omp(shared, id, &request);
		}
	}
}

/// Sends omp session `id` `request` ([`Request::Omp`]).
pub(super) fn send_omp(shared: &Shared, id: u64, request: &crate::daemon::omp::OmpRequest) {
	match serde_json::to_string(request) {
		Ok(json) => shared.send(&Request::Omp { id, json }),
		Err(error) => tracing::warn!(id, %error, "cannot encode an omp request"),
	}
}

/// The daemon machine's omp ([`Client::omp_session`]).
///
/// Posts go to the host's shared `omp auth-gateway stdio`
/// ([`OmpSession::post`]), any number in flight, and their answers arrive
/// in the background, waking the window ([`OmpSession::drain`]). A link that
/// drops fails the posts in flight as [`OmpFailure::Lost`] (inference is
/// not asked again): at a remote reconnect, or when
/// [`OmpSession::reattach`] moves the session to the next connection.
/// Dropping it drops the host's answers still in flight.
#[derive(Debug)]
pub struct OmpSession {
	/// Its id on the connection.
	id:     u64,
	/// What arrived for it.
	inbox:  Arc<OmpInbox>,
	/// The connection.
	shared: Arc<Shared>,
}

impl OmpSession {
	/// Dedicated, connection-bound and never replayed. The subscription's
	/// own id is the receipt ticket, including for a later status lookup.
	pub(crate) fn prompt_ticket(&self) -> u64 {
		self.id
	}

	pub(crate) fn prompt_current(&self, client: &Client) -> bool {
		Arc::ptr_eq(&self.shared, &client.shared)
			&& self.inbox.state.lock().generation
				== Some(self.shared.meta.pull_gen.load(Ordering::Relaxed))
	}

	pub(crate) fn take_prompt(&self) -> Option<prompt::Reply> {
		self.inbox.state.lock().prompt.take()
	}

	/// POSTs `body` to `path` (`/v1/chat/completions`) of the host's omp
	/// gateway; [`Self::drain`] gives the answer under `ticket`.
	pub fn post(&self, ticket: u64, path: &str, body: &serde_json::Value, timeout: Duration) {
		self.inbox.state.lock().posts.insert(ticket);
		let request = crate::daemon::omp::OmpRequest::Post {
			ticket,
			path: path.to_owned(),
			body: body.clone(),
			timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
		};
		send_omp(&self.shared, self.id, &request);
	}

	/// Drops `ticket`'s answer (omp still finishes it on the host).
	pub fn cancel(&self, ticket: u64) {
		if self.inbox.state.lock().posts.remove(&ticket) {
			send_omp(&self.shared, self.id, &crate::daemon::omp::OmpRequest::Cancel { ticket });
		}
	}

	/// The answers that arrived since the last call, by ticket.
	pub fn drain(&self) -> Vec<(u64, Result<serde_json::Value, OmpFailure>)> {
		self.inbox.state.lock().answers.drain(..).collect()
	}

	/// Sends the hosted Carly `request`; an
	/// [`Open`](tern_carly::remote::Request::Open) is kept, to be sent
	/// again on the next connection.
	pub fn agent(&self, request: tern_carly::remote::Request) {
		use tern_carly::remote::Request;
		// Reattaching must replay the current configuration, not the
		// model and schedule in effect when the window first connected.
		match &request {
			Request::Open(open) => self.inbox.state.lock().open = Some(open.clone()),
			Request::SetModel(model) => {
				if let Some(open) = &mut self.inbox.state.lock().open {
					open.model.clone_from(model);
				}
			},
			Request::SetHeartbeat(every) => {
				if let Some(open) = &mut self.inbox.state.lock().open {
					open.heartbeat = *every;
				}
			},
			_ => {},
		}
		send_omp(&self.shared, self.id, &crate::daemon::omp::OmpRequest::Agent(request));
	}

	/// Subscribe, replace a live projection or send one control. Only
	/// subscriptions, never user actions, are repeated on reconnect.
	pub fn lens(&self, message: Lens) {
		if self.shared.level() < wire::LENS_LEVEL {
			return;
		}
		if message == Lens::Watch {
			self.inbox.state.lock().watching = true;
		}
		send_omp(&self.shared, self.id, &crate::daemon::omp::OmpRequest::Lens(message));
	}

	/// Takes one pending projection or user action.
	pub fn take_lens(&self) -> Option<Lens> {
		self.inbox.state.lock().lens.pop_front()
	}

	/// What the hosted Carly said since the last call, oldest first.
	pub fn take_agent(&self) -> Vec<tern_carly::remote::Reply> {
		self.inbox.state.lock().agent.drain(..).collect()
	}

	/// Moves the session to `client`, a new connection to the same daemon
	/// (after [`Update::Lost`], a redial reached it again): posts in flight
	/// fail as [`OmpFailure::Lost`], and the hosted Carly's kept open goes
	/// out again with `take: false` and the last reply seen.
	pub fn reattach(&mut self, client: &Client) {
		if Arc::ptr_eq(&self.shared, &client.shared) {
			return;
		}
		self.shared.subsystems().omps.remove(self.id);
		self.id = client
			.shared
			.subsystems()
			.omps
			.insert(Arc::clone(&self.inbox));
		self.shared = Arc::clone(&client.shared);
		self.inbox.reconnect(&self.shared, self.id);
	}
}

impl Drop for OmpSession {
	fn drop(&mut self) {
		self.shared.subsystems().omps.remove(self.id);
		send_omp(&self.shared, self.id, &crate::daemon::omp::OmpRequest::Close);
	}
}

impl Client {
	pub(crate) fn prompt_request(&self, request: prompt::Request) -> Option<OmpSession> {
		if self.level() < wire::LENS_LEVEL {
			return None;
		}
		let generation = self.shared.meta.pull_gen.load(Ordering::Relaxed);
		if let prompt::Request::Answer { key, .. } = &request
			&& key.conn != self.conn_id()
		{
			return None;
		}
		let json = serde_json::to_string(&crate::daemon::omp::OmpRequest::Prompt(request)).ok()?;
		let session = self.omp_session();
		session.inbox.state.lock().generation = Some(generation);
		self
			.shared
			.send_gen(&Request::Omp { id: session.id, json }, generation);
		Some(session)
	}

	/// A session for the daemon machine's omp: nothing runs there until a
	/// post or a hosted Carly's open; answers wake the window; dropping it
	/// sends `Close`.
	pub fn omp_session(&self) -> OmpSession {
		let inbox = Arc::new(OmpInbox::default());
		let id = self.shared.subsystems().omps.insert(Arc::clone(&inbox));
		OmpSession { id, inbox, shared: Arc::clone(&self.shared) }
	}
}
