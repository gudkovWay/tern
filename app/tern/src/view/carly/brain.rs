//! Where this window's Carly thinks ([`Brain`]).
//!
//! Each window has one Carly host: a desktop window's is this machine, a
//! browser tab's the machine serving it, an iOS window's its first remote
//! host (stable: an offline host says so rather than handing her to another
//! host with other memory). On this machine she runs in this process
//! ([`Brain::Local`]); elsewhere on her host's session daemon, reached
//! through an omp session ([`HostBrain`]). Either way the window keeps her
//! UI and runs her tools.
//!
//! A hosted Carly is the same agent with the same API: the window sends
//! what it asks ([`Request`]) and mirrors what comes back ([`Reply`]): her
//! events, her state (busy, the conversation and turn, whether this window
//! fires her key's tasks), the host's schedule, and why she can't be
//! reached ([`Notice`]). Opening her never takes her from another window
//! that holds her; summoning her does ([`HostBrain::take`]).

use tern_carly::{
	Answer, Attachment, Event, Origin,
	remote::{Open, Reply, Request, State},
	schedule::{Op, Snapshot, TaskId},
};
use web_time::Instant;

use crate::{
	daemon::client::{Client, OmpSession},
	session::{
		Session,
		hosts::{self, HostId, HostState},
	},
	view::hosts::{TooOld, too_old},
};

/// Moves her hosted session to `host`'s new connection `client` when she
/// lives there ([`crate::view::reconnect`]); an older daemon is left to
/// [`HostBrain::connect`] to report.
pub(crate) fn reattach(app: &mut crate::view::Tern, host: HostId, client: &Client) {
	if let Some(brain) = app.carly.brain.as_mut().and_then(Brain::host_mut)
		&& brain.home == Some(host)
		&& client.runs_carly()
		&& let Some(session) = &mut brain.session
	{
		session.reattach(client);
	}
}

/// Where this window's Carly thinks.
#[cfg_attr(
	desktop,
	expect(
		clippy::large_enum_variant,
		reason = "one per window: boxing the host half saves nothing"
	)
)]
pub enum Brain {
	/// The in-process engine (desktop windows).
	#[cfg(desktop)]
	Local(Box<tern_carly::Agent>),
	/// The agent hosted on the Carly host's daemon (a browser tab, iOS).
	Host(HostBrain),
}

/// Why a hosted Carly can't take questions, as the pill and Carly blocks
/// say it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
	/// No remote host to run her (iOS before one is added).
	NoHost,
	/// Her host's link or her session is on its way.
	Connecting(String),
	/// Her host is out of reach.
	Offline(String),
	/// Her host's Tern predates hosted Carlys.
	TooOld(TooOld),
	/// Another window of this session holds her (**Use here** takes her).
	Elsewhere,
	/// Her host could not run her: its name, and why.
	Failed(String, String),
}

impl Notice {
	/// The line shown.
	pub fn text(&self) -> String {
		match self {
			Self::NoHost => {
				stencil_i18n::tr!("files_carly.carly_brain.add_a_host_to_use_carly_here").into_owned()
			},
			Self::Connecting(host) => {
				stencil_i18n::tr!("files_carly.carly_brain.connecting_to_host", host = host.as_str())
			},
			Self::Offline(host) => {
				stencil_i18n::tr!("files_carly.carly_brain.host_is_offline", host = host.as_str())
			},
			Self::TooOld(old) => format!("{}. {}", old.title, old.detail),
			Self::Elsewhere => stencil_i18n::tr!(
				"files_carly.carly_brain.carly_is_open_in_another_window_of_this_session"
			)
			.into_owned(),
			Self::Failed(host, why) => stencil_i18n::tr!(
				"files_carly.carly_brain.on_host_why",
				host = host.as_str(),
				why = why.as_str()
			),
		}
	}

	/// Whether it offers **Use here**.
	pub const fn offers_take(&self) -> bool {
		matches!(self, Self::Elsewhere)
	}
}

/// A Carly on her host's daemon, as this window mirrors her.
pub struct HostBrain {
	/// Her host (`None` on iOS until a remote host exists).
	home:      Option<HostId>,
	/// Her host's name, for notices.
	name:      String,
	/// The omp session with her host's daemon.
	session:   Option<OmpSession>,
	/// What the window opens her with (`take` and `seen` set per open).
	open:      Open,
	/// The next open takes her from a window holding her (a summon came
	/// before the session).
	take_next: bool,
	/// She answered this window's open and no other window took her since.
	held:      bool,
	/// Her state as last reported (`busy` set at once by a request).
	state:     State,
	/// Events not polled yet.
	events:    Vec<Event>,
	/// The last reply batch seen.
	seen:      Option<u64>,
	/// Why she can't take questions now.
	notice:    Option<Notice>,
	/// Her memory folder on the host, once opened.
	workspace: Option<String>,
	/// Schedule ops sent and not yet in a host snapshot, by batch.
	journal:   Vec<(u64, Vec<Op>)>,
	/// The next schedule batch's number.
	next_seq:  u64,
	/// The host's schedule, not yet adopted by the window.
	schedule:  Option<Snapshot>,
}

impl Brain {
	/// Asks her `text` with what the user `attached`, the window's
	/// `context` ahead.
	pub fn ask(&mut self, text: &str, attached: Vec<(u32, Attachment)>, context: &str) {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.ask(text, attached, context),
			Self::Host(host) => host.ask(text, attached, context),
		}
	}

	/// Sends a user-clicked canvas action.
	pub fn act(&mut self, text: &str, context: &str) {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.act(text, context),
			Self::Host(host) => host.act(text, context),
		}
	}

	/// Runs scheduled task `id`; `false` while she is busy (or out of
	/// reach).
	pub fn run_task(&mut self, id: TaskId, title: &str, text: &str, context: &str) -> bool {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.run_task(id, title, text, context),
			Self::Host(host) => host.run_task(id, title, text, context),
		}
	}

	/// Asks for the conversation so far ([`Event::History`]).
	pub fn history(&mut self) {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.history(),
			Self::Host(host) => host.send(Request::History),
		}
	}

	/// Starts a new conversation.
	pub fn new_conversation(&mut self) {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.new_conversation(),
			Self::Host(host) => host.send(Request::NewConversation),
		}
	}

	/// Stops the running turn and the questions waiting behind it.
	pub fn abort(&mut self) {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.abort(),
			Self::Host(host) => host.send(Request::Abort),
		}
	}

	/// Answers host tool call `id`.
	pub fn answer(&mut self, id: &str, answer: Answer) {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.answer(id, answer),
			Self::Host(host) => host.send(Request::Answer { id: id.to_owned(), answer }),
		}
	}

	/// Only the machine that runs omp resolves a missing selector.
	pub fn set_model(&mut self, settings: &crate::settings::carly::CarlySettings) {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.set_model(settings.model()),
			Self::Host(host) => host.set_model(settings.model.trim()),
		}
	}

	/// Whether a job or turn is in flight or waiting.
	#[cfg_attr(
		not(desktop),
		allow(clippy::missing_const_for_fn, reason = "the in-process engine's is not const")
	)]
	pub fn busy(&self) -> bool {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.busy(),
			Self::Host(host) => host.state.busy,
		}
	}

	/// The conversation's identity.
	pub const fn conversation(&self) -> u64 {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.conversation(),
			Self::Host(host) => host.state.conversation,
		}
	}

	/// The current turn's identity.
	pub const fn turn(&self) -> u64 {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.turn(),
			Self::Host(host) => host.state.turn,
		}
	}

	/// What she said since the last call.
	pub fn poll(&mut self, now: Instant) -> Vec<Event> {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.poll(now),
			Self::Host(host) => {
				let _ = now;
				host.poll()
			},
		}
	}

	/// When she next has something to do on her own (a hosted Carly's
	/// replies wake the window themselves).
	#[cfg_attr(
		not(desktop),
		allow(clippy::missing_const_for_fn, reason = "the in-process engine's is not const")
	)]
	pub fn due(&self) -> Option<Instant> {
		match self {
			#[cfg(desktop)]
			Self::Local(agent) => agent.due(),
			Self::Host(_) => None,
		}
	}

	/// The in-process engine, which alone has the realtime voice.
	#[cfg(desktop)]
	pub fn local(&mut self) -> Option<&mut tern_carly::Agent> {
		match self {
			Self::Local(agent) => Some(&mut **agent),
			Self::Host(_) => None,
		}
	}

	/// Whether she runs in this process.
	pub const fn is_local(&self) -> bool {
		match self {
			#[cfg(desktop)]
			Self::Local(_) => true,
			Self::Host(_) => false,
		}
	}

	/// The hosted Carly.
	pub const fn host(&self) -> Option<&HostBrain> {
		match self {
			#[cfg(desktop)]
			Self::Local(_) => None,
			Self::Host(host) => Some(host),
		}
	}

	/// The hosted Carly, mutably.
	pub const fn host_mut(&mut self) -> Option<&mut HostBrain> {
		match self {
			#[cfg(desktop)]
			Self::Local(_) => None,
			Self::Host(host) => Some(host),
		}
	}
}

impl HostBrain {
	/// A Carly on `home`'s daemon (`None`: the first remote host, once
	/// there is one), opened with `open`; nothing is sent before
	/// [`Self::connect`].
	pub fn new(home: Option<HostId>, open: Open) -> Self {
		Self {
			home,
			name: String::new(),
			session: None,
			open,
			take_next: false,
			held: false,
			state: State::default(),
			events: Vec::new(),
			seen: None,
			notice: None,
			workspace: None,
			journal: Vec::new(),
			next_seq: 1,
			schedule: None,
		}
	}

	/// Opens her session once her host's client exists and hosts Carly;
	/// otherwise says why she is out of reach.
	pub fn connect(&mut self, s: &Session) {
		if self.home.is_none() {
			self.home = s
				.hosts()
				.iter()
				.find(|h| h.id != hosts::LOCAL)
				.map(|h| h.id);
		}
		let Some(host) = self.home.and_then(|id| s.host(id)) else {
			self.notice = Some(Notice::NoHost);
			return;
		};
		host.name.clone_into(&mut self.name);
		match s.screen_client(host.id) {
			Some(client) if client.runs_carly() => {
				if self.session.is_none() {
					tracing::debug!(host = host.id, "hosted Carly opening");
					let session = client.omp_session();
					let open = Open { take: self.take_next, seen: self.seen, ..self.open.clone() };
					session.agent(Request::Open(open));
					self.session = Some(session);
					self.held = false;
					self.notice = Some(Notice::Connecting(self.name.clone()));
				}
			},
			Some(_) => {
				self.session = None;
				self.held = false;
				self.notice = Some(Notice::TooOld(too_old(&self.name, "use Carly here")));
			},
			// A session waits for the link to come back.
			None if self.session.is_none() => {
				self.notice = Some(match host.link.state {
					HostState::Failed(_) => Notice::Offline(self.name.clone()),
					_ => Notice::Connecting(self.name.clone()),
				});
			},
			None => {},
		}
	}

	/// Takes her from another window holding her (a summon, **Use here**);
	/// no-op while this window holds her.
	pub fn take(&mut self) {
		if self.held {
			return;
		}
		match &self.session {
			Some(session) => {
				let open = Open { take: true, seen: self.seen, ..self.open.clone() };
				session.agent(Request::Open(open));
			},
			None => self.take_next = true,
		}
	}

	/// Why she can't take questions now.
	pub const fn notice(&self) -> Option<&Notice> {
		self.notice.as_ref()
	}

	/// Whether this window holds her: she answered its open and no other
	/// window took her since.
	pub const fn held(&self) -> bool {
		self.held
	}

	/// Whether this window fires her key's tasks: it holds her and she holds
	/// the lease.
	pub const fn leased(&self) -> bool {
		self.held && self.state.lease
	}

	/// Her host (`None` on iOS until a remote host exists).
	pub const fn home(&self) -> Option<HostId> {
		self.home
	}

	/// Her memory folder on her host, once she opened.
	pub fn workspace(&self) -> Option<(HostId, &str)> {
		self.home.zip(self.workspace.as_deref())
	}

	/// Sends the schedule mirror's journaled `ops` as the next batch, kept
	/// until a host snapshot holds them.
	pub fn schedule(&mut self, ops: Vec<Op>) {
		let seq = self.next_seq;
		self.next_seq += 1;
		self.send(Request::Schedule { seq, ops: ops.clone() });
		self.journal.push((seq, ops));
	}

	/// The host's schedule since the last call, with the ops it doesn't
	/// hold yet to replay over it.
	pub fn take_schedule(&mut self) -> Option<(Snapshot, Vec<Op>)> {
		let snapshot = self.schedule.take()?;
		let unacked = self
			.journal
			.iter()
			.flat_map(|(_, ops)| ops.iter().cloned())
			.collect();
		Some((snapshot, unacked))
	}

	/// Sends the heartbeat's interval.
	pub fn set_heartbeat(&mut self, every: Option<jiff::SignedDuration>) {
		if self.open.heartbeat != every {
			self.open.heartbeat = every;
			self.send(Request::SetHeartbeat(every));
		}
	}

	/// Uses `model` from the next request on.
	fn set_model(&mut self, model: &str) {
		if self.open.model != model {
			model.clone_into(&mut self.open.model);
			self.send(Request::SetModel(model.to_owned()));
		}
	}

	/// Asks her `text`; out of reach, the question is dropped at once.
	fn ask(&mut self, text: &str, attached: Vec<(u32, Attachment)>, context: &str) {
		if self.refuse(Origin::User) {
			return;
		}
		self.state.busy = true;
		self.send(Request::Ask { text: text.to_owned(), attached, context: context.to_owned() });
	}

	/// Sends a canvas action; out of reach, it is dropped at once.
	fn act(&mut self, text: &str, context: &str) {
		if self.refuse(Origin::Action) {
			return;
		}
		self.state.busy = true;
		self.send(Request::Act { text: text.to_owned(), context: context.to_owned() });
	}

	/// Runs task `id` unless she is busy or out of reach.
	fn run_task(&mut self, id: TaskId, title: &str, text: &str, context: &str) -> bool {
		if self.state.busy || !self.held {
			return false;
		}
		self.state.busy = true;
		self.send(Request::RunTask {
			id,
			title: title.to_owned(),
			text: text.to_owned(),
			context: context.to_owned(),
		});
		true
	}

	/// Ends a request from `origin` that can't reach her with the notice's
	/// reason; whether it did.
	fn refuse(&mut self, origin: Origin) -> bool {
		if self.held {
			return false;
		}
		let why = self
			.notice
			.as_ref()
			.map_or_else(|| String::from("Carly isn't connected yet"), Notice::text);
		self.events.push(Event::Dropped(origin, why));
		true
	}

	/// Sends `request` on her session (dropped without one).
	fn send(&self, request: Request) {
		if let Some(session) = &self.session {
			session.agent(request);
		}
	}

	/// Files what came from her host and hands over her events.
	fn poll(&mut self) -> Vec<Event> {
		let replies = self.session.as_ref().map_or_default(OmpSession::take_agent);
		for reply in replies {
			self.reply(reply);
		}
		std::mem::take(&mut self.events)
	}

	/// Mirrors one reply.
	fn reply(&mut self, reply: Reply) {
		match reply {
			Reply::Opened { workspace, fresh, state } => {
				// A new agent: work in flight is gone, and her schedule waits
				// for what this window journaled.
				if fresh {
					if self.state.busy {
						self
							.events
							.push(Event::Failed(String::from("Carly's host restarted her")));
					}
					self.seen = None;
				}
				for (seq, ops) in &self.journal {
					self.send(Request::Schedule { seq: *seq, ops: ops.clone() });
				}
				self.workspace = Some(workspace);
				self.state = state;
				self.held = true;
				self.take_next = false;
				self.notice = None;
			},
			Reply::Elsewhere | Reply::Taken => {
				self.held = false;
				self.state.lease = false;
				self.notice = Some(Notice::Elsewhere);
			},
			Reply::Events { seq, events, state, replays } => {
				self.seen = Some(seq);
				self.events.extend(events);
				#[cfg(target_os = "android")]
				self.events.extend(replays.into_iter().map(|r| Event::Voice(tern_carly::Voice::Replay(Box::new(r)))));
				#[cfg(not(target_os = "android"))]
				drop(replays);
				self.state = state;
			},
			Reply::Schedule { snapshot, applied } => {
				self.journal.retain(|(seq, _)| *seq > applied);
				self.schedule = Some(snapshot);
			},
			Reply::Failed(why) => {
				self.held = false;
				self.notice = Some(Notice::Failed(self.name.clone(), why));
			},
		}
	}
}
