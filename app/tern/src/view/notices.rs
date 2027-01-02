//! System notifications for what calls for you while Tern is in the
//! background.
//!
//! A program in a pane starting to wait on you (an agent blocked or asking;
//! Settings › Agents › Notifications › Needs attention,
//! `agents.notify_needs_attention`, on by default) and, when asked for, one
//! saying its turn ended (Turn finished, `agents.notify_turn_finished`).
//!
//! They follow the needs-attention inbox ([`crate::inbox`]): an entry
//! recorded while none of Tern's windows is the key window posts one through
//! [`stencil_system::System::notify`] (Notification Center, a freedesktop
//! notification, a Windows toast, the web Notification API), titled with the
//! pane's label, under its session when that is another one, and saying
//! what happened. Its id names the pane (`pane:12`); approval buttons
//! additionally name one particular posting. Clicking it brings Tern forward,
//! this window in front, on that pane (switching tab and session). While Tern
//! is the active app nothing posts: the banners ([`super::banners`]) say it.
//! Entries already in the inbox when the window opens never post.
//!
//! **On a phone** (iOS, Android) the one window's focus does not say the app
//! left the screen, so "Tern is active" is the app's last phase
//! ([`AppPhase`], [`phase`]) instead. An exception is the phone's G2
//! relay: Even mirrors the system notification, not Tern's foreground
//! banner, whether or not the plugin is open. Coming back removes delivered
//! notifications of the panes now in sight, as the inbox clears their
//! entries. A phone asks for permission to notify ahead, once, when the
//! first remote host is connected with Needs attention or Turn finished on
//! ([`asks_ahead`]): its first notification is due while it is in the
//! background, where the system would not ask. From the same moment its
//! hosts can notify it while Tern is closed (`super::push`), and each
//! attached host hears whether the app is in front. These notifications
//! only cover the moments the app still runs: iOS suspends it a fraction of
//! a second after it leaves the screen, a little later while a program on
//! a host is under way and the app asks for the system's grace
//! (`super::push`'s `grace`); past that, only a host's push reaches the
//! user. So what a pane's host pushes to this phone by itself is not
//! posted here as well ([`posts_here`], [`Pushes`]): the push arrives
//! whatever state the app is in, and the two would show side by side. A
//! host that takes no grant, or has not acknowledged it on the connection
//! it is on, is posted for as on a desktop. A waiting pane's
//! notification is filed under the Needs you channel (urgent), a finished
//! or failed turn's under Turn finished (Android's channels).
//!
//! **Approvals answer from the notification** (the lock screen's long press):
//! a program waiting on you with a structured approval (an omp tool asking,
//! `status:"ask"`) posts Allow once, Allow for this session (when it offers
//! scopes), Deny and Open in Tern. An answer goes to the program as the
//! approval's own buttons send it, without bringing Tern forward, and the
//! notification is replaced by the outcome ("Allowed once · omp
//! continues"). Only a notification posted here answers ([`clicked`]): one
//! a host pushed is whatever the push gateway sent, and a click on it, on
//! any button, only opens its pane ([`bring_forward`]). A phone holds that by
//! more than the id, which a push can choose: a button answers only for a pane
//! this process posted a notification about and has not shown since
//! ([`own`]).
//!
//! **Plugins post their own** (`cx:notify`, [`post_for_plugin`]), under
//! Tern's name and only while Tern is not the active app, whatever the
//! agent settings say. Their id names the plugin and the plugin's own id
//! (`plugin:simul:agent-3`), so the plugin's next one with that id replaces
//! it and it can take one back ([`remove_for_plugin`]). A click brings Tern
//! forward, on the block the plugin named when it is still open, and tells
//! the plugin (`notification_action`, [`plugin_clicked`]).

use std::collections::HashMap;

use stencil_i18n::tr;
use stencil_system::{AppPhase, Notification, NotificationAction, NotificationChannel};

use super::{
	Tern,
	inbox::Row,
	reactive::{self, Change, Phase, Reaction},
};
use crate::{
	attention::{self, Answer, Prompt},
	daemon::{omp::prompt, wire},
	inbox::{Entry, notice_body},
	needs::{Answered, Key},
	session::{
		Alert, Pane, Session,
		hosts::{self, Host, HostId, HostState, host_of},
	},
	settings::agents::AgentSettings,
};

/// Explicit pane origin shared by `notices.rs`, `push.rs`, `g2_queue.rs`, and
/// `g2_dashboard.rs` across all targets (desktop, Android, wasm, test/non-test).
/// Agent-spawned peer panes (`tern-peer` / `omp-agy-peer`) are excluded
/// uniformly before any counters, queues, or pushes — strictly WITHOUT the
/// brittle `--session-id` heuristic.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PaneOrigin {
	Owner,
	AgentSpawned,
	#[default]
	Unknown,
}

impl PaneOrigin {
	#[allow(dead_code)]
	pub(crate) const fn as_str(self) -> &'static str {
		match self {
			Self::Owner => "owner",
			Self::AgentSpawned => "agent_spawned",
			Self::Unknown => "unknown",
		}
	}
}

/// Explicit peer markers ONLY — NEVER treats `--session-id` as a peer marker,
/// because owner-launched manual sessions commonly pass `--session-id`.
pub(crate) fn is_peer_origin_marker(cmd: &str) -> bool {
	cmd.contains("TERN_PEER_SESSION=1")
		|| cmd.contains("TERN_PEER_SESSION=true")
		|| cmd.contains("OMP_TEST_PEER=")
		|| cmd.contains("TERN_PANE_ORIGIN=agent_spawned")
}

#[cfg(unix)]
fn in_local_peer_registry(pane_id: u64) -> bool {
	if host_of(pane_id) != hosts::LOCAL {
		return false;
	}
	let native_id = hosts::native(pane_id);
	let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") else {
		return false;
	};
	let peer_dir = std::path::Path::new(&runtime_dir).join("omp-agy-peer");
	let Ok(entries) = std::fs::read_dir(peer_dir) else {
		return false;
	};
	let needle_block = format!("\"block\":{native_id}");
	let needle_block_sp = format!("\"block\": {native_id}");
	let needle_ref = format!("\"ref\":\"{native_id}-");
	for entry in entries.flatten() {
		let path = entry.path();
		if path.is_file()
			&& let Ok(raw) = std::fs::read_to_string(&path)
			&& (raw.contains(&needle_block)
				|| raw.contains(&needle_block_sp)
				|| raw.contains(&needle_ref))
		{
			return true;
		}
	}
	false
}

#[cfg(not(unix))]
fn in_local_peer_registry(_pane_id: u64) -> bool {
	false
}

/// Unified `PaneOrigin` classification used across `notices.rs`, `push.rs`,
/// `g2_queue.rs`, and `g2_dashboard.rs`.
pub(crate) fn pane_origin(pane: &Pane) -> PaneOrigin {
	if let Some(snapshot) = &pane.agent.snapshot {
		return match snapshot.origin.as_str() {
			"owner" => PaneOrigin::Owner,
			"agent_spawned" => PaneOrigin::AgentSpawned,
			_ => PaneOrigin::Unknown,
		};
	}
	if pane
		.commands
		.running
		.as_ref()
		.is_some_and(|r| is_peer_origin_marker(&r.line))
		|| pane
			.agent
			.command
			.as_deref()
			.is_some_and(is_peer_origin_marker)
		|| in_local_peer_registry(pane.id)
	{
		return PaneOrigin::AgentSpawned;
	}
	if pane.agent.command.is_some()
		|| pane.commands.running.is_some()
		|| pane.is_agent()
		|| pane.term.is_some()
	{
		PaneOrigin::Owner
	} else {
		PaneOrigin::Unknown
	}
}

pub(crate) fn is_peer_agent_pane(pane: &Pane) -> bool {
	pane_origin(pane) == PaneOrigin::AgentSpawned
}

/// What a pane's host pushes to this phone by itself, through the push
/// gateway.
///
/// Nothing on a desktop, for this machine's panes and for a host that has
/// not acknowledged the phone's grant (`super::push`'s `pushing`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pushes {
	/// A pane that starts waiting.
	pub needs: bool,
	/// Finished and failed turns.
	pub turns: bool,
}

impl Pushes {
	/// Whether the host pushes `alert`.
	pub const fn covers(self, alert: Alert) -> bool {
		match alert {
			Alert::Waiting => self.needs,
			Alert::Finished | Alert::Failed => self.turns,
			Alert::Bell | Alert::Done(_) | Alert::Exited(_) => false,
		}
	}
}

/// What a pane's notification id starts with (`pane:12`).
const PREFIX: &str = "pane:";
/// What a plugin's notification id starts with (`plugin:<plugin>:<id>`).
#[cfg(native)]
const PLUGIN_PREFIX: &str = "plugin:";

/// What the window posted.
#[derive(Debug, Default)]
pub struct Notices {
	/// Inbox entries numbered below it were considered already.
	next:      u64,
	/// A click on a notification asked for this window to come to the front:
	/// a desktop window shows itself on its next turn ([`take_raise`]).
	raise:     bool,
	/// The last notification posted per pane (its alert and body), while
	/// the pane has an inbox entry: a repeat of it does not post again.
	posted:    HashMap<u64, (Alert, String)>,
	/// The exact local notification that offered an approval, never a push.
	approvals: HashMap<u64, PostedApproval>,
	/// The app's last phase; `None` until the system tells one (never on a
	/// desktop, where window focus says whether Tern is active).
	phase:     Option<AppPhase>,
	/// Panes with a notification posted since the app last was active (kept
	/// only where phases are told), to remove once their pane is in sight;
	/// a phone answers an approval from a notification's button only for
	/// these ([`own`]).
	shown:     Vec<u64>,
	/// Permission to notify was asked for ahead ([`asks_ahead`]).
	#[cfg(not(hosts))]
	asked:     bool,
	/// The plugins' notifications posted from this window and not yet
	/// clicked or taken back: their id and the block a click brings
	/// forward.
	#[cfg(native)]
	plugins:   Vec<(String, Option<u64>)>,
}

/// Keep the action names stable (Apple caches categories by action set).
/// Android keys a PendingIntent by the notification id *and* the action,
/// so the fresh id also prevents an old press acquiring replacement extras.
#[derive(Debug)]
struct PostedApproval {
	id:         String,
	entry:      u64,
	connection: u64,
	revision:   stencil_term::surface::EpochId,
	watch:      Option<u64>,
	bound:      Option<prompt::Key>,
	submitted:  Option<Answer>,
}

impl Notices {
	fn forget(&mut self, pane: u64) -> String {
		self
			.approvals
			.remove(&pane)
			.map_or_else(|| id(pane), |a| a.id)
	}

	#[cfg(test)]
	pub(super) fn approval_id(&self, pane: u64) -> Option<&str> {
		self.approvals.get(&pane).map(|a| a.id.as_str())
	}
}

/// What a plugin asks to post (`cx:notify`).
#[cfg(native)]
#[derive(Debug, Default)]
pub struct PluginNotice {
	/// The plugin's own id for it: a newer one with the same id replaces it.
	pub id:     String,
	/// Its bold first line.
	pub title:  String,
	/// Its body.
	pub body:   String,
	/// Posts without a sound.
	pub silent: bool,
	/// The block a click brings Tern forward on.
	pub pane:   Option<u64>,
}

/// Posts plugin `plugin`'s `notice` unless Tern is the active app (its
/// [`active`] test, as for the agents'); true when it posted.
#[cfg(native)]
pub fn post_for_plugin(app: &mut Tern, plugin: &str, notice: PluginNotice) -> bool {
	if active(app.notices.phase, super::windows::any_focused(app)) {
		return false;
	}
	let id = plugin_notice_id(plugin, &notice.id);
	app.notices.plugins.retain(|(posted, _)| *posted != id);
	app.notices.plugins.push((id.clone(), notice.pane));
	app.system.notify(Notification {
		id,
		title: notice.title,
		body: notice.body,
		silent: notice.silent,
		..Notification::default()
	});
	true
}

/// Takes back plugin `plugin`'s notification `id`, shown or not.
#[cfg(native)]
pub fn remove_for_plugin(app: &mut Tern, plugin: &str, id: &str) {
	let id = plugin_notice_id(plugin, id);
	app.notices.plugins.retain(|(posted, _)| *posted != id);
	app.system.remove_notification(&id);
}

/// A click on a plugin's notification `id`: Tern comes forward, on the
/// block it named when that is still open, and the plugin hears
/// `notification_action`. False for another notification.
#[cfg(native)]
pub fn plugin_clicked(app: &mut Tern, id: &str) -> bool {
	let Some((plugin, own)) = id
		.strip_prefix(PLUGIN_PREFIX)
		.and_then(|rest| rest.split_once(':'))
	else {
		return false;
	};
	let pane = app
		.notices
		.plugins
		.iter()
		.position(|(posted, _)| posted == id)
		.and_then(|at| app.notices.plugins.remove(at).1)
		.filter(|&pane| app.session.pane(pane).is_some());
	bring_forward(app, pane);
	crate::plugins::notification_action(app, plugin, own, pane);
	true
}

/// The system id of plugin `plugin`'s notification `id`.
#[cfg(native)]
fn plugin_notice_id(plugin: &str, id: &str) -> String {
	format!("{PLUGIN_PREFIX}{plugin}:{id}")
}

/// Starts after the entries the inbox holds as the window opens.
pub const fn mount(app: &mut Tern) {
	app.notices.next = app.session.inbox.next();
}

pub(in crate::view) fn install(app: &mut Tern) {
	reactive::install::<Notices>(&mut app.ui, app.stage.root(), ());
}

impl Reaction for Notices {
	type Props = ();

	const PHASE: Phase = Phase::Overlays;

	fn react(app: &mut Tern, _: stencil_ui::NodeId, _: &(), _: Change) {
		sync(app);
	}
}

/// Even reads Android's notification shade independently of the HUD, the
/// wear sensor, and the plugin's pairing/foreground state.
pub(super) fn phone_mirror(app: &Tern) -> bool {
	app.notices.phase.is_some() && app.session.settings.carly.g2_lens
}

/// Posts a notification for each inbox entry recorded since the last sync
/// that [`posts_here`] lets through, oldest first (so a pane's newest
/// stays).
pub fn sync(app: &mut Tern) {
	#[cfg(not(hosts))]
	if !app.notices.asked && asks_ahead(&app.session.settings.agents, app.session.hosts()) {
		app.notices.asked = true;
		app.system.request_notifications();
	}
	let next = app.session.inbox.next();
	let from = std::mem::replace(&mut app.notices.next, next);
	#[cfg(any(desktop, target_os = "android"))]
	let g2_relay_active = {
		let m = super::g2::model(app);
		m.lens || m.wearing || m.paired
	};
	#[cfg(not(any(desktop, target_os = "android")))]
	let g2_relay_active = false;
	let active = !phone_mirror(app)
		&& active_for_delivery(
			app.notices.phase,
			super::windows::any_focused(app),
			g2_relay_active,
		);
	// With nothing new, `due` only forgets the panes whose entries are gone,
	// and what the hosts push does not matter.
	#[cfg(native)]
	let pushed = if from < next {
		super::push::pushing(app)
	} else {
		Vec::new()
	};
	#[cfg(wasm)]
	let pushed: Vec<(HostId, Pushes)> = Vec::new();
	for mut notification in due(&app.session, from, active, &pushed, &mut app.notices.posted) {
		let Some(pane) = pane_of(&notification.id) else {
			continue;
		};
		if app.session.pane(pane).is_some_and(is_peer_agent_pane) {
			continue;
		}
		#[cfg(any(desktop, target_os = "android"))]
		{
			let m = super::g2::model(app);
			// Silence ONLY during an active live Carly call or active voice
			// dictation — NEVER merely because Even G2 (`m.lens`) is enabled,
			// so DND-priority owner pushes always wake the phone and G2!
			notification.silent |= should_silence_for_voice(
				m.live,
				cfg!(target_os = "android") && super::phone_voice::active(app),
			);
		}
		if app.notices.phase.is_some() && !app.notices.shown.contains(&pane) {
			app.notices.shown.push(pane);
		}
		let old = app.notices.forget(pane);
		if !notification.actions.is_empty() {
			if let Some(posted) = bind(app, pane) {
				notification.id.clone_from(&posted.id);
				// The initial alert must not be lost to a slow or offline host.
				// Offer buttons silently once this very observation is bound.
				if posted.watch.is_some() && posted.bound.is_none() {
					notification.actions.clear();
				}
				app.notices.approvals.insert(pane, posted);
			} else {
				notification.actions.clear();
			}
		}
		if old != notification.id {
			app.system.remove_notification(&old);
		}
		app.system.notify(notification);
	}
	sync_approvals(app, active);
	// Auto-dismiss delivered mobile notifications as soon as the host clears
	// their inbox entry (e.g. handled or read on desktop), even while the phone
	// stays in the background.
	if !app.notices.shown.is_empty() {
		let mut resolved = Vec::new();
		app.notices.shown.retain(|&pane| {
			let still_pending = app.session.inbox.entries().iter().any(|e| e.pane == pane);
			if !still_pending {
				resolved.push(pane);
			}
			still_pending
		});
		for pane in resolved {
			app.system.remove_notification(&app.notices.forget(pane));
		}
	}
}

/// Whether Tern is the active app: its last `phase` being
/// [`AppPhase::Active`] where the system tells phases (a phone, whose one
/// window keeps its focus in the background), else one of its windows
/// being `focused`.
const fn active(phase: Option<AppPhase>, focused: bool) -> bool {
	match phase {
		Some(phase) => matches!(phase, AppPhase::Active),
		None => focused,
	}
}

/// Silence system notifications ONLY during an active live Carly call or active
/// mobile voice dictation — NEVER merely because Even G2 (`m.lens`) is enabled.
#[cfg(any(desktop, target_os = "android"))]
const fn should_silence_for_voice(call_live: bool, voice_dictating: bool) -> bool {
	call_live || voice_dictating
}

/// Like [`active`], but on desktop (`phase == None`) does NOT suppress
/// notification delivery solely because a desktop window holds focus when
/// Even G2 / mobile relay is active (the owner may be away from the PC
/// wearing glasses).
const fn active_for_delivery(phase: Option<AppPhase>, focused: bool, g2_relay_active: bool) -> bool {
	match phase {
		Some(phase) => matches!(phase, AppPhase::Active),
		None => focused && !g2_relay_active,
	}
}

/// The app entered `phase`.
///
/// Back to [`AppPhase::Active`], the notifications of panes the user now
/// sees are removed: the focused pane's, and those whose inbox entries are
/// gone (seen, dismissed or closed meanwhile).
pub fn phase(app: &mut Tern, phase: AppPhase) {
	app.notices.phase = Some(phase);
	#[cfg(native)]
	super::push::presence(app, phase == AppPhase::Active);
	if phase != AppPhase::Active {
		return;
	}
	let shown = std::mem::take(&mut app.notices.shown);
	let (seen, kept) = shown
		.into_iter()
		.partition::<Vec<_>, _>(|&pane| in_sight(&app.session, pane));
	app.notices.shown = kept;
	for pane in seen {
		app.system.remove_notification(&app.notices.forget(pane));
	}
}

/// Whether the user, back in Tern, sees what pane `pane`'s notification
/// said: it has focus, or nothing in the inbox is about it any more.
fn in_sight(s: &Session, pane: u64) -> bool {
	s.focus_id() == Some(pane) || !s.inbox.entries().iter().any(|e| e.pane == pane)
}

/// Whether a phone asks for permission to notify now, and registers for
/// notifications that reach it while Tern is closed (`super::push`): Needs
/// attention or Turn finished is on and a remote host is connected, so a
/// program there may call for the user while the app is in the background.
#[cfg_attr(
	all(wasm, not(test)),
	expect(dead_code, reason = "a browser tab neither asks ahead nor registers for push")
)]
pub(super) fn asks_ahead(agents: &AgentSettings, hosts: &[Host]) -> bool {
	(agents.notify_needs_attention || agents.notify_turn_finished)
		&& hosts
			.iter()
			.any(|h| !h.is_local() && h.link.state == HostState::Connected)
}

/// The channel `alert`'s notification is filed under: Needs you (urgent)
/// for a program waiting, Turn finished for the rest.
fn channel(alert: Alert) -> NotificationChannel {
	let (id, name, urgent) = match alert {
		Alert::Waiting => ("needs-you", tr!("phone.notices.needs_you"), true),
		_ => ("turns", tr!("phone.notices.turn_finished"), false),
	};
	NotificationChannel { id: String::from(id), name: String::from(name), urgent }
}

/// The notifications session `s`'s inbox entries numbered `from` up post
/// ([`posts_here`]; Tern `active` or not, `pushed` what each host pushes to
/// this phone by itself), oldest first, skipping a repeat (an entry counted
/// more than once) equal to the last `posted` for its pane.
fn due(
	s: &Session,
	from: u64,
	active: bool,
	pushed: &[(HostId, Pushes)],
	posted: &mut HashMap<u64, (Alert, String)>,
) -> Vec<Notification> {
	let pushes = |pane: u64| {
		let host = host_of(pane);
		pushed
			.iter()
			.find(|(of, _)| *of == host)
			.map_or_default(|(_, its)| *its)
	};
	let entries = s.inbox.entries();
	posted.retain(|pane, _| entries.iter().any(|e| e.pane == *pane));
	entries
		.iter()
		.rev()
		.filter(|e| e.seq >= from && posts_here(e.alert, active, &s.settings.agents, pushes(e.pane)))
		.filter_map(|e| Some((e, notification(s, e)?)))
		.filter_map(|(e, n)| {
			let last = (e.alert, n.body.clone());
			let same = posted.insert(e.pane, last.clone()) == Some(last);
			// A second identical approval can be a new question.
			(e.count == 1 || !same || !n.actions.is_empty()).then_some(n)
		})
		.collect()
}

/// Whether `alert` about a pane posts a system notification from this
/// window.
///
/// It does when it [`posts`] at all and the pane's host does not push it to
/// this phone by itself (`pushed`), in which case the push is the one
/// notification.
pub const fn posts_here(
	alert: Alert,
	active: bool,
	agents: &AgentSettings,
	pushed: Pushes,
) -> bool {
	posts(alert, active, agents) && !pushed.covers(alert)
}

/// Whether `alert` posts a system notification.
///
/// Never while Tern is the `active` app; otherwise a program waiting on you
/// when Needs attention is on, one saying its turn finished or failed when
/// Turn finished is on. A bell, a long command finishing and a program
/// exiting never post.
pub const fn posts(alert: Alert, active: bool, agents: &AgentSettings) -> bool {
	if active {
		return false;
	}
	match alert {
		Alert::Waiting => agents.notify_needs_attention,
		Alert::Finished | Alert::Failed => agents.notify_turn_finished,
		Alert::Bell | Alert::Done(_) | Alert::Exited(_) => false,
	}
}

/// A click on notification `id` (on its `action` button, if any).
///
/// An approval's answer goes to its program and the outcome replaces the
/// notification, when the notification is this window's own ([`own`]);
/// anything else brings Tern forward, this window in front, on that pane.
/// False for another notification.
pub fn clicked(app: &mut Tern, id: &str, action: Option<&str>) -> bool {
	let Some(pane) = pane_of(id) else {
		return false;
	};
	if own(app, pane)
		&& let Some(answer) = action.and_then(Answer::of)
		&& answer_approval(app, pane, id, answer)
	{
		return true;
	}
	bring_forward(app, Some(pane));
	true
}

/// Whether a notification about pane `pane` with the local id is this
/// window's own, so that a button on it may answer the pane's approval.
///
/// On a desktop it is: nothing else posts under Tern's name there. A phone
/// also shows what a push service delivers, and a remote push chooses its
/// own identifier (APNs' collapse id), so the id proves nothing: there a
/// button answers only for a pane this process posted a notification about
/// since the app last was active ([`Notices::shown`]). Any other press acts
/// as a tap and opens Tern on the pane, where the user sees what is asked.
/// That includes an app the system ended and relaunched for the button:
/// nothing is remembered then, and nothing is lost either, since a fresh
/// launch has no session state to answer from.
fn own(app: &Tern, pane: u64) -> bool {
	let phone = app.notices.phase.is_some() || super::phone::client(app);
	!phone || app.notices.shown.contains(&pane)
}

/// Brings Tern forward, this window in front.
///
/// On pane `pane` when it names one the window holds (switching tab and
/// session): what a click on a notification about it does, posted here or
/// pushed by the pane's host (`super::push`), and the tray's Open Tern and
/// waiting panes ([`super::windows::tray_asked`]). Without one, where its
/// session is: what a tap on a host's live surface does when none of the
/// host's panes waits on the user.
///
/// It takes no button, so a pushed notification cannot answer an approval:
/// what arrives by push is whatever the push gateway sent, and only a
/// notification this window posted itself ([`clicked`]) shows buttons the
/// user was offered by the program.
pub fn bring_forward(app: &mut Tern, pane: Option<u64>) {
	app.system.activate_app();
	app.notices.raise = true;
	if let Some(pane) = pane.filter(|&pane| app.session.pane(pane).is_some()) {
		app.session.focus(pane);
	}
	app.render();
}

/// Whether a click asked for this window to come to the front since the
/// last call.
pub fn take_raise(app: &mut Tern) -> bool {
	std::mem::take(&mut app.notices.raise)
}

/// The notification for entry `e`; `None` once its pane is gone.
fn notification(s: &Session, e: &Entry) -> Option<Notification> {
	let row = Row::of(s, e)?;
	let body = notice_body(row.alert, &row.label, &row.detail);
	let session = s
		.pane_tab(row.pane)
		.map(|t| t.space)
		.filter(|&space| space != s.space)
		.and_then(|space| s.space_of(space))
		.map(|sp| sp.name.clone());
	let actions = if row.alert == Alert::Waiting {
		approval(s, row.pane).map_or_default(|a| a.actions())
	} else {
		Vec::new()
	};
	Some(Notification {
		id: id(row.pane),
		title: row.label,
		subtitle: session,
		body,
		actions,
		channel: Some(channel(row.alert)),
		..Notification::default()
	})
}

impl Answer {
	/// What the notification says once answered.
	fn outcome(self) -> std::borrow::Cow<'static, str> {
		match self {
			Self::Once | Self::Option(_) => tr!("phone.notices.allowed_once"),
			Self::Session => tr!("phone.notices.allowed_for_this_session"),
			Self::Deny => tr!("phone.notices.denied"),
		}
	}
}

impl Prompt {
	/// The notification's buttons for it. The answers that let the program
	/// go on need the device unlocked; denying and opening Tern do not.
	fn actions(&self) -> Vec<NotificationAction> {
		let action = |id: &str, label: std::borrow::Cow<'static, str>, unlock| NotificationAction {
			id: String::from(id),
			label: label.into_owned(),
			unlock,
		};
		let mut out = vec![action("allow-once", tr!("phone.notices.allow_once"), true)];
		if self.scopes {
			out.push(action("allow-session", tr!("phone.notices.allow_for_this_session"), true));
		}
		out.push(action("deny", tr!("phone.notices.deny"), false));
		out.push(action("open", tr!("phone.notices.open_in_tern"), false));
		out
	}
}

/// The approval pane `pane`'s program waits on, if it asks one
/// ([`attention::prompt`]).
fn approval(s: &Session, pane: u64) -> Option<Prompt> {
	attention::prompt(s.pane(pane)?.term.as_ref()?.screen(), "").filter(Prompt::is_tool_approval)
}

fn revision(s: &Session, pane: u64, ask: &Prompt) -> Option<stencil_term::surface::EpochId> {
	let surface = s.pane(pane)?.term.as_ref()?.screen().surfaces().live()?;
	let doc = surface.doc();
	Some(doc.subtree_epoch(ask.anchor(doc)?))
}

fn bind(app: &Tern, pane: u64) -> Option<PostedApproval> {
	let s = &app.session;
	let entry = s
		.inbox
		.entries()
		.iter()
		.find(|e| e.pane == pane && e.alert == Alert::Waiting)?;
	let host = s.host(host_of(pane))?;
	let watch = if host
		.link
		.client()
		.is_some_and(|c| c.level() >= wire::LENS_LEVEL)
	{
		Some(app.needs.model.watch_id(pane)?)
	} else {
		None
	};
	Some(PostedApproval {
		id: format!("{}:{:032x}", id(pane), crate::random()?),
		entry: entry.seq,
		connection: host.link.incarnation,
		revision: revision(s, pane, &approval(s, pane)?)?,
		watch,
		bound: app.needs.model.question(pane),
		submitted: None,
	})
}

/// Promote only the observation that caused the original alert. A receipt
/// updates that same id once; a new question never inherits the outcome.
fn sync_approvals(app: &mut Tern, active: bool) {
	let model = &app.needs.model;
	let s = &app.session;
	app.notices.approvals.retain(|&pane, posted| {
		let Some(entry) = s
			.inbox
			.entries()
			.iter()
			.find(|e| e.pane == pane && e.seq == posted.entry)
			.filter(|_| {
				s.host(host_of(pane))
					.is_some_and(|host| host.link.incarnation == posted.connection)
			})
		else {
			app.system.remove_notification(&posted.id);
			return false;
		};
		if let Some(watch) = posted.watch {
			if model.watch_id(pane) != Some(watch)
				|| posted.submitted.is_none()
					&& posted.bound.is_some()
					&& model.question(pane) != posted.bound
			{
				app.system.remove_notification(&posted.id);
				return false;
			}
			if let Some(answer) = posted.submitted {
				if matches!(
					model.item(Key::Waits(pane)).and_then(|i| i.answered),
					Some(Answered::Says(..))
				) {
					app.system
						.notify(outcome(s, pane, posted.id.clone(), answer));
					posted.watch = None;
				}
			} else if !active
				&& posted.bound.is_none()
				&& let Some(key) = model.question(pane)
				&& let Some(mut notice) = notification(s, entry)
				&& approval(s, pane).and_then(|ask| revision(s, pane, &ask)) == Some(posted.revision)
			{
				posted.bound = Some(key);
				notice.id.clone_from(&posted.id);
				notice.silent = true;
				app.system.notify(notice);
			}
		}
		true
	});
}

/// A click cannot acquire a watch. Compare the id, local incarnation and
/// already-issued host key before submitting the one explicit choice.
fn answer_approval(app: &mut Tern, pane: u64, id: &str, answer: Answer) -> bool {
	let Some(posted) = app.notices.approvals.get_mut(&pane) else {
		return false;
	};
	if posted.id != id || posted.submitted.is_some() {
		return false;
	}
	app.stage.reclaim_terms(&mut app.session);
	let s = &mut app.session;
	let Some(asked) = approval(s, pane) else {
		return false;
	};
	let offered = match answer {
		Answer::Once | Answer::Deny => true,
		Answer::Session => asked.scopes,
		Answer::Option(_) => false,
	};
	if !offered
		|| !s
			.inbox
			.entries()
			.iter()
			.any(|e| e.pane == pane && e.seq == posted.entry)
		|| s
			.host(host_of(pane))
			.is_none_or(|host| host.link.incarnation != posted.connection)
		|| revision(s, pane, &asked) != Some(posted.revision)
	{
		return false;
	}
	if let Some(watch) = posted.watch {
		let model = &mut app.needs.model;
		model.sync(s, app.ui.now);
		if posted.bound.is_none()
			|| model.watch_id(pane) != Some(watch)
			|| model.question(pane) != posted.bound
			|| !model.answer(s, Key::Waits(pane), answer, app.ui.now)
		{
			return false;
		}
	} else {
		if !crate::needs::deliver(s, pane, &asked, answer) {
			return false;
		}
		app.system
			.notify(outcome(s, pane, posted.id.clone(), answer));
	}
	posted.submitted = Some(answer);
	app.render();
	true
}

fn outcome(s: &Session, pane: u64, id: String, answer: Answer) -> Notification {
	let label = s.pane(pane).map_or_default(|p| p.label());
	let body = if answer == Answer::Deny {
		String::from(answer.outcome())
	} else {
		tr!("phone.notices.approval_continues", outcome = answer.outcome(), label = &label)
	};
	Notification {
		id,
		title: label,
		body,
		silent: true,
		channel: Some(channel(Alert::Waiting)),
		..Notification::default()
	}
}

/// Pane `pane`'s notification id.
fn id(pane: u64) -> String {
	format!("{PREFIX}{pane}")
}

/// The pane notification `id` is about.
fn pane_of(id: &str) -> Option<u64> {
	let rest = id.strip_prefix(PREFIX)?;
	let pane = match rest.split_once(':') {
		Some((pane, generation))
			if generation.len() == 32 && generation.bytes().all(|b| b.is_ascii_hexdigit()) =>
		{
			pane
		},
		Some(_) => return None,
		None => rest,
	};
	pane.parse().ok()
}

#[cfg(test)]
mod tests {
	use stencil_platform::HostError;
	use stencil_system::{Call, HasSystem as _, SystemEvent};

	use super::*;

	fn agents(needs_attention: bool, turn_finished: bool) -> AgentSettings {
		AgentSettings {
			notify_needs_attention: needs_attention,
			notify_turn_finished: turn_finished,
			..AgentSettings::default()
		}
	}

	#[test]
	fn waiting_posts_only_in_the_background_with_needs_attention_on() {
		let on = agents(true, false);
		let off = agents(false, true);
		assert!(posts(Alert::Waiting, false, &on));
		assert!(!posts(Alert::Waiting, true, &on), "never while Tern is active");
		assert!(!posts(Alert::Waiting, false, &off));
		assert!(!posts(Alert::Waiting, true, &off));
	}

	#[test]
	fn a_finished_turn_posts_only_in_the_background_with_turn_finished_on() {
		let on = agents(false, true);
		let off = agents(true, false);
		for alert in [Alert::Finished, Alert::Failed] {
			assert!(posts(alert, false, &on), "{alert:?}");
			assert!(!posts(alert, true, &on), "{alert:?} never while Tern is active");
			assert!(!posts(alert, false, &off), "{alert:?}");
			assert!(!posts(alert, true, &off), "{alert:?}");
		}
	}

	#[test]
	fn defaults_post_both_waiting_and_finished_turns_for_dnd_delivery() {
		let defaults = AgentSettings::default();
		assert!(posts(Alert::Waiting, false, &defaults));
		assert!(posts(Alert::Finished, false, &defaults));
		assert!(posts(Alert::Failed, false, &defaults));
		// Explicit opt-out still suppresses finished turns.
		let off = agents(true, false);
		assert!(!posts(Alert::Finished, false, &off));
		assert!(!posts(Alert::Failed, false, &off));
	}

	#[test]
	fn bells_commands_and_exits_never_post() {
		let all = agents(true, true);
		for alert in [Alert::Bell, Alert::Done(0), Alert::Done(1), Alert::Exited(130)] {
			assert!(!posts(alert, false, &all), "{alert:?}");
		}
	}

	/// A session whose shells never start (no wake).
	fn session(agents: AgentSettings) -> Session {
		let settings = crate::settings::Settings { agents, ..Default::default() };
		Session::new(settings, std::env::temp_dir(), true)
	}

	#[test]
	fn a_pane_waiting_out_of_sight_posts_under_its_session_unless_tern_is_active() {
		let mut s = session(AgentSettings::default());
		let home = s.space;
		s.new_space(Some(String::from("api")));
		let pane = s.focus_id().expect("a pane");
		let label = s
			.pane(pane)
			.map(crate::session::Pane::label)
			.expect("its label");
		// Back in the first session: the pane's is another one.
		s.switch_space(home);
		assert_ne!(s.focus_id(), Some(pane));
		let from = s.inbox.next();
		s.record(pane, Alert::Waiting, String::from("Allow edit?"));
		assert_eq!(due(&s, from, false, &[], &mut HashMap::new()), [Notification {
			id: format!("pane:{pane}"),
			title: label,
			subtitle: Some(String::from("api")),
			body: String::from("Waiting for you: Allow edit?"),
			channel: Some(NotificationChannel {
				id:     String::from("needs-you"),
				name:   String::from("Needs you"),
				urgent: true,
			}),
			..Notification::default()
		}]);
		assert!(
			due(&s, from, true, &[], &mut HashMap::new()).is_empty(),
			"never while Tern is active"
		);
		assert!(
			due(&s, s.inbox.next(), false, &[], &mut HashMap::new()).is_empty(),
			"each entry posts once"
		);
	}

	#[test]
	fn a_repeated_alert_posts_once_until_its_entry_is_cleared() {
		let mut s = session(AgentSettings::default());
		let pane = s.focus_id().expect("a pane");
		let mut posted = HashMap::new();
		let mut record = |s: &mut Session, alert, text: &str| {
			let from = s.inbox.next();
			s.record(pane, alert, String::from(text));
			due(s, from, false, &[], &mut posted).len()
		};
		assert_eq!(record(&mut s, Alert::Waiting, "Allow edit?"), 1);
		assert_eq!(record(&mut s, Alert::Waiting, "Allow edit?"), 0, "a repeat stays quiet");
		assert_eq!(record(&mut s, Alert::Waiting, "Allow write?"), 1, "a different one posts");
		assert!(s.inbox.clear_pane(pane));
		assert_eq!(record(&mut s, Alert::Waiting, "Allow write?"), 1, "posts again once cleared");
	}

	#[test]
	fn a_phone_follows_its_phase_and_a_desktop_its_focus() {
		assert!(active(None, true), "a desktop window with focus");
		assert!(!active(None, false));
		assert!(active(Some(AppPhase::Active), false));
		for phase in [AppPhase::Inactive, AppPhase::Background] {
			assert!(!active(Some(phase), true), "{phase:?}: the one window keeps its focus");
		}
		// With G2/mobile relay active, desktop window focus MUST NOT suppress pushes.
		assert!(
			!active_for_delivery(None, true, true),
			"desktop focus must not suppress delivery when G2 relay is active"
		);
		assert!(active_for_delivery(None, true, false));
		assert!(active_for_delivery(Some(AppPhase::Active), true, true));
		assert!(!active_for_delivery(Some(AppPhase::Background), true, true));
	}

	#[test]
	fn phone_agent_mirror_posts_once_in_front_without_a_running_plugin() {
		let mut s = session(agents(true, true));
		let pane = s.focus_id().unwrap();
		s.settings.carly.g2_lens = true;
		let mut app = Tern::new(s);
		app.session.set_wake(stencil_thread::Wake::Noop);
		mount(&mut app);
		assert!(!phone_mirror(&app), "desktop focus policy stays separate");
		phase(&mut app, AppPhase::Active);
		assert!(phone_mirror(&app));
		for alert in [Alert::Waiting, Alert::Failed, Alert::Finished] {
			app.session.record(pane, alert, String::from("Owner turn"));
			sync(&mut app);
			assert_eq!(app.notices.shown, [pane]);
			assert_eq!(app.notices.posted[&pane].0, alert);
			phase(&mut app, AppPhase::Background);
			sync(&mut app);
			assert_eq!(app.notices.shown, [pane]);
			phase(&mut app, AppPhase::Active);
			assert!(app.notices.shown.is_empty());
		}
		app.session.settings.agents.notify_turn_finished = false;
		app.session.record(pane, Alert::Finished, String::from("Muted turn"));
		sync(&mut app);
		assert!(app.notices.shown.is_empty());
	}

	#[test]
	fn a_phone_posts_in_the_background_and_clears_what_is_seen_on_return() {
		let mut s = session(AgentSettings::default());
		let first = s.focus_id().expect("a pane");
		s.new_space(Some(String::from("api")));
		let mut app = Tern::new(s);
		app.session.set_wake(stencil_thread::Wake::Noop);
		mount(&mut app);
		phase(&mut app, AppPhase::Active);
		app.session
			.record(first, Alert::Waiting, String::from("Allow edit?"));
		sync(&mut app);
		assert!(app.notices.shown.is_empty(), "nothing posts while the app is active");
		phase(&mut app, AppPhase::Background);
		app.session
			.record(first, Alert::Waiting, String::from("Allow push?"));
		sync(&mut app);
		assert_eq!(app.notices.shown, [first], "the window's focus does not hold it back");
		phase(&mut app, AppPhase::Active);
		assert_eq!(app.notices.shown, [first], "its pane is still out of sight");
		phase(&mut app, AppPhase::Background);
		app.session.focus(first);
		phase(&mut app, AppPhase::Active);
		assert!(app.notices.shown.is_empty(), "seen: its notification is removed");
	}

	#[cfg(native)]
	#[test]
	fn a_phone_asks_ahead_once_a_remote_host_is_connected_with_needs_attention_on() {
		let mut s = session(AgentSettings::default());
		assert!(!asks_ahead(&s.settings.agents, s.hosts()), "this machine alone");
		let host = s.stage_host("me@devbox").expect("a host");
		assert!(!asks_ahead(&s.settings.agents, s.hosts()), "still connecting");
		s.set_host_state(host, HostState::Connected);
		assert!(asks_ahead(&s.settings.agents, s.hosts()));
		s.settings.agents.notify_needs_attention = false;
		s.settings.agents.notify_turn_finished = false;
		assert!(!asks_ahead(&s.settings.agents, s.hosts()));
		s.settings.agents.notify_turn_finished = true;
		assert!(asks_ahead(&s.settings.agents, s.hosts()), "a finished turn calls for the user too");
	}

	#[test]
	fn the_answers_that_let_a_program_go_on_need_the_device_unlocked() {
		let make = |scopes| Prompt {
			kind: attention::AskKind::Permission,
			text: String::from("Allow?"),
			short: String::from("Allow?"),
			detail: None,
			options: Vec::new(),
			scopes,
			action: attention::PromptAction::ToolApproval {
				surface: String::from("s:1"),
				node: String::from("n"),
				scopes,
			},
		};
		let asked = make(true);
		let flags: Vec<_> = asked
			.actions()
			.into_iter()
			.map(|a| (a.id, a.unlock))
			.collect();
		assert_eq!(flags, [
			(String::from("allow-once"), true),
			(String::from("allow-session"), true),
			(String::from("deny"), false),
			(String::from("open"), false),
		]);
		let plain = make(false);
		let ids: Vec<_> = plain.actions().into_iter().map(|a| a.id).collect();
		assert_eq!(ids, ["allow-once", "deny", "open"]);
	}

	#[test]
	fn a_finished_turn_posts_by_default_and_respects_opt_out() {
		let mut s = session(AgentSettings::default());
		let pane = s.focus_id().expect("a pane");
		let from = s.inbox.next();
		s.record(pane, Alert::Finished, String::from("Refactored the parser"));
		let posted = due(&s, from, false, &[], &mut HashMap::new());
		assert_eq!(posted.len(), 1, "on by default for DND owner pushes");
		assert_eq!(posted[0].body, "Finished: Refactored the parser");
		assert_eq!(posted[0].subtitle, None, "the pane is in the current session");
		s.settings.agents.notify_turn_finished = false;
		assert!(
			due(&s, from, false, &[], &mut HashMap::new()).is_empty(),
			"opt-out still suppresses finished turns"
		);
	}

	#[cfg(any(desktop, target_os = "android"))]
	#[test]
	fn g2_lens_enabled_does_not_silence_notices_and_peer_filter_respects_pane_origin() {
		let mut s = session(AgentSettings::default());
		let owner_pane = s.focus_id().expect("owner pane");
		if let Some(p) = s.pane_mut(owner_pane) {
			p.agent.command = Some(String::from("omp --session-id=owner-manual-99"));
		}
		s.new_tab();
		let peer_pane = s.focus_id().expect("peer pane");
		if let Some(p) = s.pane_mut(peer_pane) {
			p.agent.command = Some(String::from("TERN_PEER_SESSION=1 omp --session-id=peer-1"));
		}
		let mut app = Tern::new(s);
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.notices.phase = Some(AppPhase::Background);
		mount(&mut app);
		// Enable G2 lens (NOT live call): owner notice MUST NOT be silenced!
		app.g2.model.lens = true;
		app.g2.model.live = false;
		assert!(
			!should_silence_for_voice(app.g2.model.live, false),
			"m.lens alone must never silence owner notices"
		);
		assert!(
			should_silence_for_voice(true, false),
			"active live Carly call must silence notices"
		);
		app.session
			.record(owner_pane, Alert::Finished, String::from("Done"));
		app.session
			.record(peer_pane, Alert::Finished, String::from("Peer done"));
		sync(&mut app);
		// Owner pane posted; peer pane excluded!
		assert_eq!(app.notices.shown, [owner_pane]);
	}

	#[test]
	fn what_a_host_pushes_is_not_posted_again() {
		let all = agents(true, true);
		let none = Pushes::default();
		let needs = Pushes { needs: true, turns: false };
		let both = Pushes { needs: true, turns: true };
		assert!(posts_here(Alert::Waiting, false, &all, none), "a desktop, or no grant");
		assert!(!posts_here(Alert::Waiting, false, &all, needs), "the host pushes its waits");
		for alert in [Alert::Finished, Alert::Failed] {
			assert!(posts_here(alert, false, &all, needs), "{alert:?}: its grant leaves turns out");
			assert!(!posts_here(alert, false, &all, both), "{alert:?}");
			assert!(!posts_here(alert, true, &all, none), "{alert:?} never while Tern is active");
		}
		assert!(!posts_here(Alert::Waiting, false, &agents(false, true), none), "the setting is off");
	}

	#[cfg(native)]
	#[test]
	fn a_pane_posts_here_only_for_what_its_host_does_not_push() {
		let mut s = session(agents(true, true));
		let home = s.space;
		let local = s.focus_id().expect("a pane");
		let host = s.stage_host("me@devbox").expect("a host");
		s.new_space_on(host, None);
		let remote = s
			.panes
			.iter()
			.find(|pane| host_of(pane.id) == host)
			.map(|pane| pane.id)
			.expect("a pane on the host");
		// A session of its own in front: neither pane is in sight.
		s.switch_space(home);
		s.new_space(Some(String::from("api")));
		let ids = |posted: Vec<Notification>| posted.into_iter().map(|n| n.id).collect::<Vec<_>>();
		let (here, there) = (format!("pane:{local}"), format!("pane:{remote}"));

		let from = s.inbox.next();
		s.record(remote, Alert::Waiting, String::from("Allow edit?"));
		s.record(local, Alert::Waiting, String::from("Allow push?"));
		assert_eq!(
			ids(due(&s, from, false, &[], &mut HashMap::new())),
			[there.clone(), here.clone()],
			"no grant"
		);
		let needs = [(host, Pushes { needs: true, turns: false })];
		assert_eq!(
			ids(due(&s, from, false, &needs, &mut HashMap::new())),
			[here],
			"the host's wait is its push's"
		);

		let from = s.inbox.next();
		s.record(remote, Alert::Finished, String::from("Refactored the parser"));
		assert_eq!(
			ids(due(&s, from, false, &needs, &mut HashMap::new())),
			[there],
			"its grant leaves turns out"
		);
		let both = [(host, Pushes { needs: true, turns: true })];
		assert!(
			due(&s, from, false, &both, &mut HashMap::new()).is_empty(),
			"the host pushes its turns too"
		);
	}

	#[test]
	fn a_blocked_notification_does_not_raise_a_toast_but_a_failed_link_still_does() {
		let mut app = Tern::new(session(AgentSettings::default()));
		let refused = |call| SystemEvent::Failed {
			call,
			error: HostError::Failed(String::from("blocked by system settings")),
		};
		app.system_event(&refused(Call::Notify(String::from("pane:1"))));
		assert!(app.ui.query_all(".toast").expect("toasts").is_empty());
		app.system_event(&refused(Call::OpenUrl(String::from("https://example.org"))));
		assert_eq!(app.ui.query_all(".toast").expect("toasts").len(), 1);
	}

	#[test]
	fn a_click_brings_the_window_forward_on_its_pane() {
		let mut s = session(AgentSettings::default());
		let first = s.focus_id().expect("a pane");
		s.new_space(Some(String::from("api")));
		let mut app = Tern::new(s);
		app.session.set_wake(stencil_thread::Wake::Noop);
		assert_ne!(app.session.focus_id(), Some(first));
		assert!(clicked(&mut app, &id(first), None));
		assert_eq!(app.session.focus_id(), Some(first), "the pane's session and tab come back");
		assert!(take_raise(&mut app), "the window comes to the front");
		assert!(!take_raise(&mut app), "once");
		assert!(!clicked(&mut app, super::super::carly::NOTIFICATION, None), "Carly's is hers");
		assert!(!take_raise(&mut app));
	}

	#[cfg(native)]
	#[test]
	fn a_plugins_notification_replaces_its_namesake_and_a_click_opens_its_block() {
		let mut s = session(AgentSettings::default());
		let block = s.focus_id().expect("a pane");
		s.new_space(Some(String::from("api")));
		let mut app = Tern::new(s);
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.notices.phase = Some(stencil_platform::AppPhase::Background);
		let notice = |pane| PluginNotice {
			id: String::from("agent-3"),
			title: String::from("agent-3"),
			pane,
			..PluginNotice::default()
		};
		assert!(post_for_plugin(&mut app, "simul", notice(None)), "Tern is in the background");
		assert!(post_for_plugin(&mut app, "simul", notice(Some(block))));
		assert_eq!(app.notices.plugins, [(String::from("plugin:simul:agent-3"), Some(block))]);
		assert!(!plugin_clicked(&mut app, &id(block)), "an agent's is not a plugin's");
		assert!(plugin_clicked(&mut app, "plugin:simul:agent-3"));
		assert_eq!(app.session.focus_id(), Some(block), "its block's session and tab come back");
		assert!(take_raise(&mut app));
		assert!(app.notices.plugins.is_empty(), "a click uses it up");
		post_for_plugin(&mut app, "simul", notice(Some(block)));
		remove_for_plugin(&mut app, "simul", "agent-3");
		assert!(app.notices.plugins.is_empty());
	}
}
