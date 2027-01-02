//! What each pane asks of its user and who looks at it, for the clients
//! that follow it ([`Request::Attention`]): what a tray icon or a phone's
//! notifications show while no window does (see the
//! [module docs](super::super#attention)).
//!
//! Each pane's [`Attention`] follows its terminal's events as the loop
//! parses its output ([`super::answer`]), read as a window reads them
//! ([`crate::attention`]). Followers hear a [`Summary`] as they ask and
//! after each change, found by comparing with the last one sent: no more
//! than one per [`SUMMARY_EVERY`], the changes in between told by the next.

#[cfg(hosts)]
use std::time::SystemTime;
use std::{
	collections::VecDeque,
	path::Path,
	time::{Duration, Instant},
};

use stencil_term::{Notification, Screen, status::Update};

#[cfg(doc)]
use super::Request;
use super::{
	ClientKind, Daemon, Pane, Reply, framed,
	wire::{ClientSummary, PaneSummary, Summary},
};
use crate::{
	attention::{self, AttentionState, Prompt},
	daemon::{CARLY_HIDDEN_WINDOW, QUICK_WINDOW},
};

/// The least time between two summaries to the followers: a pane whose
/// program changes state many times a second is told once per stretch, as
/// it stood at its end.
pub(super) const SUMMARY_EVERY: Duration = Duration::from_millis(250);

/// The server's own surface handle and node lifetime. A program can reuse
/// both its wire surface id and node id after closing a document.
#[cfg(hosts)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anchor {
	surface:  u32,
	birth:    stencil_term::surface::EpochId,
	revision: stencil_term::surface::EpochId,
}

#[cfg(hosts)]
impl Anchor {
	fn of(screen: &Screen, ask: &Prompt) -> Option<Self> {
		let surface = screen.surfaces().live()?;
		if !surface.listens() || surface.state() != stencil_term::SurfaceState::Live {
			return None;
		}
		let doc = surface.doc();
		let node = ask.anchor(doc)?;
		Some(Self {
			surface:  surface.key().get(),
			birth:    doc.birth_epoch(node),
			revision: doc.subtree_epoch(node),
		})
	}
}

/// Non-destructive daemon attention/lifecycle event observed by multiple
/// independent consumers (e.g. `push.rs` and `carly_tasks.rs`) via cursors
/// without stealing transitions from each other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum AttentionEventKind {
	/// Pane transitioned into a new [`AttentionState`] with its status/notice
	/// message.
	StateChanged {
		state:   AttentionState,
		message: String,
	},
	/// OSC 133 `CommandFinished` observed on this pane's shell.
	CommandFinished {
		command:     Option<String>,
		exit_status: Option<i32>,
		quit:        bool,
	},
	/// Pane's root process exited with `status`.
	PaneExited {
		status: i32,
	},
}

/// One sequence-numbered event in a pane's non-destructive fan-out ring buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AttentionEvent {
	pub(super) seq:  u64,
	pub(super) kind: AttentionEventKind,
	pub(super) at:   Instant,
}

/// Bounded fan-out event capacity per pane so multiple independent cursor
/// consumers (Carly L0 watchers, push, tests) never miss transitions or grow
/// unbounded memory.
const MAX_FANOUT_EVENTS: usize = 64;

/// What a pane's program asks of its user.
#[derive(Debug)]
pub(super) struct Attention {
	/// What it is doing.
	state:              AttentionState,
	/// What it said of that: its status report's `msg`, or the
	/// notification it waits with.
	message:            String,
	/// When it entered `state`.
	since:              Instant,
	/// The structured prompt it waits on (approval, question, or plan review).
	prompt:             Option<Prompt>,
	/// It waits with a notification, not a status report: no report will
	/// say it stopped, so the user typing into it does.
	noticed:            bool,
	/// Non-destructive fan-out ring buffer written BEFORE `entered` is ever
	/// consumed by [`Attention::take_entered`].
	fanout:             VecDeque<AttentionEvent>,
	/// Monotonic sequence number for [`Self::fanout`].
	fanout_seq:         u64,
	/// The states it entered since the push policy last looked, oldest
	/// first, each with what it said of it ([`Attention::take_entered`]):
	/// every change exactly once, however many one stretch of output made.
	#[cfg(hosts)]
	entered:            Vec<(AttentionState, String)>,
	/// Which of its questions `approval` is: it counts every change of
	/// its state and of the approval it waits on, so an answer meant for
	/// an earlier question is told from one for this
	/// ([`Attention::question`]).
	#[cfg(hosts)]
	question:           u64,
	/// Only the authoritative screen's epochs. A replacement in a single
	/// frame need not change either the status or the summarized wording.
	#[cfg(hosts)]
	anchor:             Option<Anchor>,
	#[cfg(hosts)]
	pub(super) spent:   bool,
	/// Last successful handoff, retained across the next status transition.
	#[cfg(hosts)]
	pub(super) receipt: Option<(crate::daemon::omp::prompt::Key, u64)>,
	/// When it entered `state` by the wall clock, which a phone's live
	/// surface counts from: the same at every look, and right after the
	/// machine slept.
	#[cfg(hosts)]
	began:              SystemTime,
	#[cfg(hosts)]
	turn:               Option<SystemTime>,
}

/// The most state changes of a pane kept for the push policy's next look
/// (the loop looks every turn); the oldest of more are dropped.
#[cfg(hosts)]
const MAX_ENTERED: usize = 8;

impl Attention {
	/// A pane whose program said nothing yet.
	pub(super) fn new() -> Self {
		Self {
			state:                  AttentionState::Idle,
			message:                String::new(),
			since:                  Instant::now(),
			prompt:                 None,
			noticed:                false,
			fanout:                 VecDeque::new(),
			fanout_seq:             0,
			#[cfg(hosts)]
			entered:                Vec::new(),
			#[cfg(hosts)]
			question:               0,
			#[cfg(hosts)]
			anchor:                 None,
			#[cfg(hosts)]
			spent:                  false,
			#[cfg(hosts)]
			receipt:                None,
			#[cfg(hosts)]
			began:                  SystemTime::now(),
			#[cfg(hosts)]
			turn:                   None,
		}
	}

	/// When it entered its state, by the wall clock.
	#[cfg(hosts)]
	pub(super) const fn began(&self) -> SystemTime {
		self.began
	}

	/// The structured prompt it waits on.
	#[cfg(hosts)]
	pub(super) const fn prompt(&self) -> Option<&Prompt> {
		self.prompt.as_ref()
	}

	/// Revalidate at dispatch too: the live terminal, not just the last
	/// settled attention summary, must still own the target.
	#[cfg(hosts)]
	pub(super) fn current_target(&self, screen: &Screen) -> bool {
		self.anchor.is_some()
			&& self.anchor == self.prompt.as_ref().and_then(|ask| Anchor::of(screen, ask))
	}

	/// Which of its questions the approval it waits on is: never the same
	/// number for two of them, so a phone's answer names the one it saw.
	#[cfg(hosts)]
	pub(super) const fn question(&self) -> u64 {
		self.question
	}

	/// What it is doing.
	pub(super) const fn state(&self) -> AttentionState {
		self.state
	}

	/// When it entered its current state.
	#[allow(dead_code, reason = "used on hosts by CarlyTasks Idle>=3m hold gate")]
	pub(super) const fn since(&self) -> Instant {
		self.since
	}

	/// Non-destructively returns every fan-out event with `seq > cursor` in
	/// chronological order along with the updated cursor. Never interferes with
	/// [`Attention::take_entered`].
	#[allow(dead_code, reason = "used on hosts by CarlyTasks non-destructive event watcher")]
	pub(super) fn events_since(&self, cursor: u64) -> (Vec<AttentionEvent>, u64) {
		let events: Vec<AttentionEvent> = self
			.fanout
			.iter()
			.filter(|ev| ev.seq > cursor)
			.cloned()
			.collect();
		let next = events.last().map_or(cursor.max(self.fanout_seq), |ev| ev.seq);
		(events, next)
	}

	/// Appends an OSC 133 `CommandFinished` event to the non-destructive
	/// fan-out buffer.
	pub(super) fn record_command_finished(
		&mut self,
		command: Option<String>,
		exit_status: Option<i32>,
		quit: bool,
	) {
		self.push_fanout(AttentionEventKind::CommandFinished { command, exit_status, quit });
	}

	/// Appends a `PaneExited` event to the non-destructive fan-out buffer.
	pub(super) fn record_exited(&mut self, status: i32) {
		self.push_fanout(AttentionEventKind::PaneExited { status });
	}

	fn push_fanout(&mut self, kind: AttentionEventKind) {
		self.fanout_seq = self.fanout_seq.saturating_add(1);
		if self.fanout.len() >= MAX_FANOUT_EVENTS {
			self.fanout.pop_front();
		}
		self.fanout.push_back(AttentionEvent {
			seq: self.fanout_seq,
			kind,
			at: Instant::now(),
		});
	}

	/// What it said of that.
	#[cfg(hosts)]
	pub(super) fn message(&self) -> &str {
		&self.message
	}

	/// Whether its state changed since [`Attention::take_entered`].
	#[cfg(hosts)]
	pub(super) const fn turned(&self) -> bool {
		!self.entered.is_empty()
	}

	/// The states it entered since the last call, oldest first, each with
	/// what it said of it.
	#[cfg(hosts)]
	pub(super) fn take_entered(&mut self) -> Vec<(AttentionState, String)> {
		std::mem::take(&mut self.entered)
	}

	/// A pane taken over with its program running: what `screen` holds of
	/// its status reports.
	#[cfg(unix)]
	pub(super) fn of(screen: &Screen) -> Self {
		let mut taken = Self::new();
		taken.reported(Update { record: screen.status().current().cloned(), entered: true });
		taken.settle(screen);
		// How it stood before the takeover is no news to a phone.
		#[cfg(hosts)]
		taken.entered.clear();
		taken.fanout.clear();
		taken
	}

	/// Its current program status changed, including task and message edits.
	pub(super) fn reported(&mut self, update: Update) {
		let state = AttentionState::of(update.record.as_ref().map(|r| r.state));
		let message = update
			.record
			.map_or_else(String::new, attention::status_text);
		if update.entered && self.state == state {
			self.transition(state, &message);
		}
		self.enter(state, message, false);
	}

	/// Its program, whose terminal is `screen`, sent `notification`.
	pub(super) fn notified(&mut self, notification: Notification, screen: &Screen) {
		if let Some(state) = AttentionState::of_notice(screen) {
			let (text, sub) = attention::notice_text(notification);
			self.enter(state, attention::notice_line(&text, &sub), true);
		}
	}

	/// What it waited with a notification for came: the user typed into
	/// it, its program took the notification back, or the command ended.
	pub(super) fn answered(&mut self) {
		if self.noticed {
			self.enter(AttentionState::Idle, String::new(), false);
		}
	}

	/// Its program exited: it neither works nor waits any more. What it
	/// said it finished or failed at stays.
	pub(super) fn ended(&mut self) {
		if matches!(self.state, AttentionState::Working | AttentionState::Waiting) {
			self.enter(AttentionState::Idle, String::new(), false);
			self.prompt = None;
		}
	}

	/// Reads the structured prompt it waits on from `screen`, after its state
	/// or a surface changed.
	pub(super) fn settle(&mut self, screen: &Screen) {
		let prompt = (self.state == AttentionState::Waiting)
			.then(|| attention::prompt(screen, &self.message))
			.flatten();
		#[cfg(hosts)]
		{
			let anchor = prompt.as_ref().and_then(|ask| Anchor::of(screen, ask));
			if prompt != self.prompt || anchor != self.anchor {
				// A repaint invalidates a draft, but must not re-arm a
				// spent button while the program processes the answer.
				if anchor.map(|a| (a.surface, a.birth)) != self.anchor.map(|a| (a.surface, a.birth))
					|| prompt.as_ref().map(|p| &p.action) != self.prompt.as_ref().map(|p| &p.action)
				{
					self.spent = false;
				}
				self.question += 1;
				self.anchor = anchor;
			}
		}
		self.prompt = prompt;
	}

	/// It is in `state` from now on (since before, when it already was),
	/// saying `message`.
	fn enter(&mut self, state: AttentionState, message: String, noticed: bool) {
		if self.state != state {
			self.transition(state, &message);
		}
		self.message = message;
		self.noticed = noticed;
	}

	/// A different record or state is new work, even when another record
	/// was already waiting or finished.
	fn transition(&mut self, state: AttentionState, message: &str) {
		self.state = state;
		self.since = Instant::now();
		// Record into the non-destructive fan-out buffer BEFORE `entered` so
		// `push.rs::take_entered()` never steals transitions from Carly watchers.
		self.push_fanout(AttentionEventKind::StateChanged {
			state,
			message: message.to_owned(),
		});
		#[cfg(hosts)]
		{
			if self.entered.len() == MAX_ENTERED {
				self.entered.remove(0);
			}
			self.entered.push((state, message.to_owned()));
			self.spent = false;
			self.question += 1;
			self.began = SystemTime::now();
			if matches!(state, AttentionState::Working | AttentionState::Waiting) {
				self.turn.get_or_insert(self.began);
			} else {
				self.turn = None;
			}
		}
		#[cfg(not(hosts))]
		let _ = message;
	}
}

/// What the followers were told.
#[derive(Debug, Default)]
pub(super) struct Feed {
	/// The last summary they got, its ages left out.
	last:    Option<Summary>,
	/// When the summary was last compared with it.
	checked: Option<Instant>,
	/// The loop turned since without comparing, too soon after
	/// `checked`: it compares once [`SUMMARY_EVERY`] passed.
	owed:    bool,
}

impl Pane {
	/// What to call it: the title its program set, else its program's
	/// name.
	pub(super) fn label(&self) -> String {
		let title = self.term.screen().title();
		if title.is_empty() {
			Path::new(&self.program)
				.file_name()
				.map_or_else(|| self.program.clone(), |name| name.to_string_lossy().into_owned())
		} else {
			title.to_owned()
		}
	}

	#[cfg(hosts)]
	fn session_snapshot(&self, pane: u64, peers: &std::collections::HashSet<u64>) -> Option<super::wire::SessionSnapshot> {
		if self.shadow.is_some()
			|| self.exited.is_some()
			|| self.is_hibernated()
			|| self.is_waking()
			|| self.is_hidden_carly_worker()
		{
			return None;
		}
		let harness = self.detect_agent_kind()?.to_ascii_uppercase();
		let a = &self.attention;
		let decision = (a.state == AttentionState::Waiting && !a.spent && a.prompt.is_some())
			.then_some(a.question);
		let (status, activity) = match a.state {
			AttentionState::Waiting if !a.spent && (decision.is_some() || a.noticed ||
				self.term.screen().status().current().is_some_and(|r| matches!(r.blocker,
					Some(stencil_term::status::Blocker::Permission | stencil_term::status::Blocker::Question)))) =>
				("waiting", "Ждёт ответа"),
			AttentionState::Waiting if !a.spent => ("blocked", "Блокировка"),
			AttentionState::Failed => ("blocked", "Ошибка"),
			AttentionState::Working => ("working", "Выполняет задачу"),
			_ => ("idle", ""),
		};
		let millis = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
		Some(super::wire::SessionSnapshot {
			pane, instance: self.instance, revision: a.question, decision,
			origin: self.origin_with_peers(pane, peers).as_str().into(), harness, status: status.into(),
			title: self.label().chars().filter(|c| !c.is_control()).take(44).collect(),
			activity: activity.into(), state_since: millis(a.began),
			turn_started_at: millis(a.turn.unwrap_or(a.began)),
		})
	}

	/// What a [`Summary`] tells of it as pane `pane`, `shown` or not, its
	/// age left out.
	fn summary(&self, pane: u64, shown: bool) -> PaneSummary {
		PaneSummary {
			pane,
			window: self.window.clone(),
			label: self.label(),
			program: self.program.clone(),
			cwd: self.dir().to_string_lossy().into_owned(),
			state: self.attention.state,
			message: self.attention.message.clone(),
			state_ms: 0,
			approval: self
				.attention
				.prompt
				.as_ref()
				.and_then(Prompt::tool_approval),
			shown,
		}
	}
}

impl Daemon {
	/// Client `from` follows the panes' attention from `now` on (`on`), or
	/// stops ([`Request::Attention`]): one that starts hears how they stand
	/// at once.
	pub(super) fn follow_attention(&mut self, from: u64, on: bool, now: Instant) {
		let Some(client) = self.clients.get_mut(&from).filter(|c| c.conn.ready) else {
			return;
		};
		client.attention = on;
		if !on {
			return;
		}
		let outdated = self.outdated(now);
		let summary = self.summary(outdated);
		self.send(from, &Reply::Attention(self.aged(summary.clone(), now)));
		// The first follower has heard everything: the others are still
		// owed what changed since their last.
		let alone = !self
			.clients
			.iter()
			.any(|(&id, c)| id != from && c.attention);
		if alone {
			self.feed = Feed { last: Some(summary), checked: Some(now), owed: false };
		}
	}

	/// Tells the followers how the panes stand at `now` when that changed
	/// since they were last told, comparing at most once per
	/// [`SUMMARY_EVERY`]: a turn that comes sooner leaves it to the one
	/// [`Daemon::attention_wait`] wakes the loop for.
	pub(super) fn attention_due(&mut self, now: Instant) {
		if !self.clients.values().any(|c| c.attention) {
			self.feed.owed = false;
			return;
		}
		let soon = self
			.feed
			.checked
			.is_some_and(|at| now.saturating_duration_since(at) < SUMMARY_EVERY);
		if soon {
			self.feed.owed = true;
			return;
		}
		self.feed.owed = false;
		self.feed.checked = Some(now);
		let outdated = self.outdated(now);
		let summary = self.summary(outdated);
		if self.feed.last.as_ref() == Some(&summary) {
			return;
		}
		self.feed.last = Some(summary.clone());
		let Some(frame) = framed(&Reply::Attention(self.aged(summary, now))) else {
			return;
		};
		for client in self.clients.values().filter(|c| c.attention) {
			let _ = client.conn.tx.send(frame.clone());
		}
	}

	/// Milliseconds from `now` until the followers' summary is compared
	/// again ([`Daemon::attention_due`]); `None` while no comparison is
	/// owed.
	pub(super) fn attention_wait(&self, now: Instant) -> Option<i32> {
		let at = self.feed.checked.filter(|_| self.feed.owed)? + SUMMARY_EVERY;
		let left = at.saturating_duration_since(now).as_millis();
		Some(i32::try_from(left).unwrap_or(i32::MAX))
	}

	/// How many panes' programs run, and how many of those are agents
	/// mid-turn: what stopping the daemon ends
	/// ([`Stop`](super::wire::Stop)).
	pub(super) fn running(&self) -> (u32, u32) {
		let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
		let running = || {
			self
				.panes
				.values()
				.filter(|p| p.shadow.is_none() && p.exited.is_none())
		};
		let working = running().filter(|p| p.attention.state == AttentionState::Working);
		(count(running().count()), count(working.count()))
	}

	/// How the panes stand and who looks at them, the panes' ages left out
	/// ([`Daemon::aged`]) so that two summaries differ only by what changed;
	/// `outdated`: a build was installed over the daemon's
	/// ([`Daemon::outdated`]).
	fn summary(&self, outdated: bool) -> Summary {
		let windows = || {
			self
				.clients
				.iter()
				.filter(|(_, c)| c.conn.ready && c.conn.kind.is_window() && !c.key.closed)
		};
		let panes: Vec<PaneSummary> = self
			.panes
			.iter()
			.filter(|(_, p)| p.shadow.is_none() && !p.is_hidden_carly_worker())
			.map(|(&pane, p)| p.summary(pane, windows().any(|(_, c)| c.view.shown.contains(&pane))))
			.collect();
		let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
		let in_state =
			|state: AttentionState| count(panes.iter().filter(|p| p.state == state).count());
		let running = self
			.panes
			.values()
			.filter(|p| p.shadow.is_none() && p.exited.is_none() && !p.is_hidden_carly_worker())
			.count();
		// A window showing every window shows no key of its own.
		let mut attached: Vec<String> = windows()
			.filter(|(_, c)| !c.key.every)
			.map(|(_, c)| c.key.window.clone())
			.collect();
		attached.sort_unstable();
		attached.dedup();
		let mut clients: Vec<ClientSummary> = windows()
			.map(|(&conn, c)| ClientSummary {
				conn,
				kind: c.conn.kind,
				window: c.key.window.clone(),
				focused: self.windows.focused == Some(conn),
				label: (c.conn.kind == ClientKind::Remote).then(|| c.conn.identity.to_string()),
			})
			.collect();
		clients.sort_unstable_by_key(|c| c.conn);
		#[cfg(hosts)]
		let peers = super::pane::peer_blocks();
		Summary {
			session_protocol: if cfg!(hosts) { 1 } else { 0 },
			#[cfg(hosts)]
			sessions: self.panes.iter().filter_map(|(&id, pane)| pane.session_snapshot(id, &peers)).collect(),
			#[cfg(not(hosts))]
			sessions: Vec::new(),
			running: count(running),
			working: in_state(AttentionState::Working),
			waiting: in_state(AttentionState::Waiting),
			panes,
			attached,
			kept: self
				.windows
				.layouts
				.keys()
				.filter(|key| {
					*key != QUICK_WINDOW && *key != CARLY_HIDDEN_WINDOW && !self.shows(key)
				})
				.cloned()
				.collect(),
			clients,
			outdated,
		}
	}

	/// `summary` with how long each pane has been in its state at `now`.
	fn aged(&self, mut summary: Summary, now: Instant) -> Summary {
		for pane in &mut summary.panes {
			if let Some(p) = self.panes.get(&pane.pane) {
				let ms = now.saturating_duration_since(p.attention.since).as_millis();
				pane.state_ms = u64::try_from(ms).unwrap_or(u64::MAX);
			}
		}
		summary
	}
}
