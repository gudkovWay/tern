//! The daemon machine's omp: gateway posts, hosted Carly, lens projection,
//! and host-bridged real-time live voice ([`Client::omp_session`]).

use stencil_hash::HashSet;

use super::*;
pub use crate::daemon::omp::VoiceBridgeEvent;
use crate::daemon::omp::{VoiceReply, VoiceRequest, lens::Message as Lens, prompt};

/// Most downstream 20 ms Opus packets kept queued for playback (~640 ms).
const MAX_VOICE_AUDIO: usize = 32;

/// Most live voice bridge events kept queued before oldest are dropped.
const MAX_VOICE_EVENTS: usize = 64;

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
	posts:        HashSet<u64>,
	/// Answers not taken yet.
	answers:      VecDeque<(u64, Result<serde_json::Value, OmpFailure>)>,
	/// The hosted Carly's last
	/// [`Request::Open`](tern_carly::remote::Request::Open) sent: sent
	/// again on the next connection.
	open:         Option<tern_carly::remote::Open>,
	/// The newest hosted Carly reply number seen.
	seen:         Option<u64>,
	/// Hosted Carly replies not taken yet.
	agent:        VecDeque<tern_carly::remote::Reply>,
	/// Desktop subscriptions survive a redial; pages and controls do not.
	watching:     bool,
	lens:         VecDeque<Lens>,
	/// One observation or conditional submission per dedicated session.
	prompt:       Option<prompt::Reply>,
	generation:   Option<u64>,
	/// Whether a host-bridged live voice call is active on this session.
	voice_active: bool,
	/// Monotonic sequence number for upstream 20 ms Opus packets.
	voice_seq:    u32,
	/// Downstream 20 ms Opus packets waiting for client playback.
	voice_audio:   VecDeque<Vec<u8>>,
	/// Downstream voice lifecycle, phase, and transcript events.
	voice_events:  VecDeque<VoiceBridgeEvent>,
	/// Pending `AyugramDraft` tickets awaiting host replies.
	draft_tickets: HashSet<u64>,
	/// Completed `AyugramDraft` replies not yet drained.
	draft_replies: VecDeque<(u64, Result<String, String>)>,
}

impl OmpInbox {
	/// Files a reply ([`crate::daemon::omp::OmpReply`] JSON): an answer to a
	/// post still waiting. Returns `true` for audio-only downstream voice
	/// packets so the 50 Hz audio path does not wake unrelated Carly/UI views.
	pub(super) fn file(&self, id: u64, json: &str) -> bool {
		use crate::daemon::omp::OmpReply;
		match serde_json::from_str::<OmpReply>(json) {
			Ok(OmpReply::Posted { ticket, result }) => {
				let mut state = self.state.lock();
				if state.posts.remove(&ticket) {
					state.answers.push_back((ticket, result));
				}
				false
			},
			Ok(OmpReply::Agent(reply)) => {
				use tern_carly::remote::Reply;
				let mut state = self.state.lock();
				match &reply {
					// A replay of what arrived already.
					Reply::Events { seq, .. } if state.seen.is_some_and(|seen| *seq <= seen) => {
						return false;
					},
					Reply::Events { seq, .. } => state.seen = Some(*seq),
					// A new agent numbers from the start.
					Reply::Opened { fresh: true, .. } => state.seen = None,
					_ => {},
				}
				state.agent.push_back(reply);
				false
			},
			Ok(OmpReply::Prompt(reply)) => {
				let mut state = self.state.lock();
				if state.generation.is_some() {
					state.prompt = Some(reply);
				}
				false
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
				false
			},
			Ok(OmpReply::Voice(reply)) => {
				let mut state = self.state.lock();
				match reply {
					VoiceReply::Audio { opus, .. } => {
						if state.voice_audio.len() >= MAX_VOICE_AUDIO {
							state.voice_audio.pop_front();
						}
						state.voice_audio.push_back(opus);
						true
					},
					VoiceReply::Event(event) => {
						if matches!(event, VoiceBridgeEvent::Ended(_)) {
							state.voice_active = false;
						}
						if state.voice_events.len() >= MAX_VOICE_EVENTS {
							state.voice_events.pop_front();
						}
						state.voice_events.push_back(event);
						false
					},
				}
			},
			Ok(OmpReply::AyugramDraft { ticket, result }) => {
				let mut state = self.state.lock();
				if state.draft_tickets.remove(&ticket) {
					state.draft_replies.push_back((ticket, result));
				}
				false
			},
			Err(error) => {
				tracing::warn!(id, %error, "malformed omp reply");
				false
			},
		}
	}

	/// Picks up on a new link as session `id` of `shared`: posts in flight
	/// fail as [`OmpFailure::Lost`] (inference is not asked again), and the
	/// kept hosted Carly open goes out again, leaving her with a window that
	/// took her meanwhile (`take: false`) and asking for the replies after
	/// the last one seen. Any active live voice call ends cleanly.
	pub(super) fn reconnect(&self, shared: &Shared, id: u64) {
		let (watching, open) = {
			let mut state = self.state.lock();
			if state.generation.take().is_some() {
				state.prompt = Some(prompt::Reply::Unknown);
			}
			state.lens.clear();
			state.lens.push_back(Lens::Gone(0));
			if std::mem::take(&mut state.voice_active) {
				state.voice_audio.clear();
				if state.voice_events.len() >= MAX_VOICE_EVENTS {
					state.voice_events.pop_front();
				}
				state
					.voice_events
					.push_back(VoiceBridgeEvent::Ended(Some(String::from(
						"Connection to host dropped",
					))));
			}
			let OmpState { posts, answers, draft_tickets, draft_replies, .. } = &mut *state;
			answers.extend(posts.drain().map(|ticket| (ticket, Err(OmpFailure::Lost))));
			draft_replies.extend(
				draft_tickets
					.drain()
					.map(|ticket| (ticket, Err(String::from("Нет связи с ПК")))),
			);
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

	/// Whether any lens projection/control message is queued.
	#[cfg(target_os = "android")]
	pub fn has_lens(&self) -> bool {
		!self.inbox.state.lock().lens.is_empty()
	}

	/// What the hosted Carly said since the last call, oldest first.
	pub fn take_agent(&self) -> Vec<tern_carly::remote::Reply> {
		self.inbox.state.lock().agent.drain(..).collect()
	}

	/// Starts a host-bridged headless WebRTC or Gemini Live voice call
	/// (`voice`: empty to inherit the host/omp default).
	pub fn voice_start(&self, voice: &str) {
		self.voice_start_with_purpose(voice, tern_carly::coordinator::VoicePurpose::Interactive);
	}

	/// Starts a host-bridged voice call with an explicit
	/// [`tern_carly::coordinator::VoicePurpose`] (`Interactive` or proactive
	/// `ProposalBriefing`).
	pub fn voice_start_with_purpose(
		&self,
		voice: &str,
		purpose: tern_carly::coordinator::VoicePurpose,
	) {
		{
			let mut state = self.inbox.state.lock();
			state.voice_active = true;
			state.voice_seq = 0;
			state.voice_audio.clear();
			state.voice_events.clear();
		}
		let purpose = match purpose {
			tern_carly::coordinator::VoicePurpose::Interactive => None,
			other => Some(other),
		};
		send_omp(
			&self.shared,
			self.id,
			&crate::daemon::omp::OmpRequest::Voice(VoiceRequest::Start {
				voice: voice.to_owned(),
				purpose,
			}),
		);
	}

	/// Starts a proactive Gemini Live voice briefing for daemon Proposal
	/// `(proposal_id, revision)`. The daemon resolves the sanitized Russian
	/// briefing script directly from its authoritative `SwarmBoard`.
	pub fn voice_start_briefing(&self, voice: &str, proposal_id: &str, revision: u64) {
		self.voice_start_with_purpose(
			voice,
			tern_carly::coordinator::VoicePurpose::ProposalBriefing {
				proposal_id: proposal_id.to_owned(),
				revision,
				script:      String::new(),
			},
		);
	}

	/// Mutes or unmutes upstream microphone audio on the host voice bridge.
	pub fn voice_mute(&self, muted: bool) {
		send_omp(
			&self.shared,
			self.id,
			&crate::daemon::omp::OmpRequest::Voice(VoiceRequest::Mute(muted)),
		);
	}

	/// Stops the active host-bridged live voice call and drops queued playback.
	pub fn voice_stop(&self) {
		{
			let mut state = self.inbox.state.lock();
			state.voice_active = false;
			state.voice_audio.clear();
		}
		send_omp(&self.shared, self.id, &crate::daemon::omp::OmpRequest::Voice(VoiceRequest::Stop));
	}

	/// Interrupts Carly's current spoken reply and flushes queued downstream
	/// Opus frames immediately.
	pub fn voice_interrupt(&self) {
		self.inbox.state.lock().voice_audio.clear();
		send_omp(
			&self.shared,
			self.id,
			&crate::daemon::omp::OmpRequest::Voice(VoiceRequest::Interrupt),
		);
	}

	/// Sends one 20 ms raw Opus microphone frame to the host voice bridge.
	pub fn send_voice_opus(&self, opus: Vec<u8>) {
		if opus.is_empty() {
			return;
		}
		let seq = {
			let mut state = self.inbox.state.lock();
			if !state.voice_active {
				return;
			}
			let seq = state.voice_seq;
			state.voice_seq = state.voice_seq.wrapping_add(1);
			seq
		};
		send_omp(
			&self.shared,
			self.id,
			&crate::daemon::omp::OmpRequest::Voice(VoiceRequest::Audio { seq, opus }),
		);
	}

	/// Takes one downstream 20 ms raw Opus packet from the host voice bridge.
	pub fn take_voice_opus(&self) -> Option<Vec<u8>> {
		self.inbox.state.lock().voice_audio.pop_front()
	}

	/// Takes one lifecycle, phase, transcript, or error event from the host
	/// voice bridge.
	pub fn take_voice_event(&self) -> Option<VoiceBridgeEvent> {
		self.inbox.state.lock().voice_events.pop_front()
	}

	/// Requests the host daemon to save `text` as a cloud draft in AyuGram for
	/// `chat` via `$XDG_RUNTIME_DIR/ayugram-mcp.sock`.
	#[cfg_attr(not(target_os = "android"), allow(dead_code))]
	pub fn save_ayugram_draft(&self, ticket: u64, chat: &str, text: &str) {
		self.inbox.state.lock().draft_tickets.insert(ticket);
		send_omp(
			&self.shared,
			self.id,
			&crate::daemon::omp::OmpRequest::AyugramDraft {
				ticket,
				chat: chat.to_owned(),
				text: text.to_owned(),
			},
		);
	}

	/// Takes one completed [`Self::save_ayugram_draft`] reply.
	#[cfg_attr(not(target_os = "android"), allow(dead_code))]
	pub fn take_ayugram_draft(&self) -> Option<(u64, Result<String, String>)> {
		self.inbox.state.lock().draft_replies.pop_front()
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
