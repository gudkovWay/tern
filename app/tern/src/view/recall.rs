//! Instant Recall (`Alt+R` — "Что мелькнуло?") & Unified Non-Modal Morphing
//! Handoff Widget (`#tn-handoff` + universal `Alt+I` / `Alt+Shift+I`).
//!
//! - Ephemeral 60-second RAM-only memory backed by `tern-companion` `/v1/ring/*`.
//! - Calm dark-ember glass overlay with tactile dot-ribbon (`← / →` scrub),
//!   snippet preview, single Ember CTA `"Разобрать"` (inserts editable draft
//!   into the focused chat composer or Carly), and `Esc` dismiss.
//! - Automatic non-private ring pushing on desktop command/banner notifications
//!   (fail-closed privacy filter + short deduplication window).
//! - Unified non-modal `#tn-handoff` queue (`VecDeque` + lazy ACK only once
//!   actually staged or explicitly dismissed):
//!   - Never steals bare `Enter` or keyboard focus from busy panes.
//!   - Floats in the corner with smart busy-safe targets + clickable chips
//!     (`Новый таб: <repo>`, `~`, `Сплит`, open idle tab, quiet `omp` toggle,
//!     default `agy`).
//!   - Morphs inline above the composer when the user reflexively opens a
//!     fresh empty tab/split (`Ctrl+A C` / `Ctrl+A \`) within 60 s of an
//!     incoming handoff, disappearing automatically on the first manually typed
//!     character.
//!   - Universal collision-free hotkeys: `Alt+I` (stage editable draft + all
//!     binary attachments) and `Alt+Shift+I` (stage & run immediately).

#[cfg(desktop)]
use std::{
	collections::{HashMap, HashSet},
	path::{Path, PathBuf},
};
use std::{
	collections::VecDeque,
	time::{Duration, Instant},
};

#[cfg(desktop)]
use stencil_ui::{InlineStyle, css::Property};
use stencil_ui::{
	EventKind, Key, NodeId, Sheet, Tag, TimerId, sheet,
	top_layer::{InputTrap, LayerTier},
	ui,
};

use super::Tern;
#[cfg(native)]
use super::companion::{self, Credentials, Endpoint, RingEntry, RingPushReq};
#[cfg(desktop)]
use super::companion::{HandoffItem, WorkspaceTargets};
#[cfg(desktop)]
use super::reactive::{self, Change, Phase, Reaction};
#[cfg(desktop)]
use crate::plugins::ops::agents::{self, StartOptions};
#[cfg(native)]
use crate::session::hosts::LOCAL;
#[cfg(desktop)]
use crate::{
	session::{AgentOrigin, Pane},
	settings::AgentPlacement,
};

const SHEET: Sheet = sheet!("../../styles/recall.css");

const DEDUP_WINDOW: Duration = Duration::from_secs(10);
const RIBBON_SLOTS: usize = 15;
#[cfg(desktop)]
const HANDOFF_POLL_MS: f64 = 3_500.0;
#[cfg(native)]
const REPLY_POLL_MS: f64 = 80.0;
#[cfg(desktop)]
const SEEN_HANDOFF_CAP: usize = 64;
#[cfg(desktop)]
const MAX_QUEUED_HANDOFFS: usize = 32;
#[cfg(desktop)]
const INLINE_MORPH_WINDOW: Duration = Duration::from_secs(60);

#[cfg(desktop)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HandoffAgent {
	#[default]
	Agy,
	Omp,
}

#[cfg(desktop)]
impl HandoffAgent {
	const fn as_str(self) -> &'static str {
		match self {
			Self::Agy => "agy",
			Self::Omp => "omp",
		}
	}

	fn from_opt(raw: Option<&str>) -> Self {
		match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
			Some("omp") => Self::Omp,
			_ => Self::Agy,
		}
	}

	const fn toggle(self) -> Self {
		match self {
			Self::Agy => Self::Omp,
			Self::Omp => Self::Agy,
		}
	}
}

#[cfg(desktop)]
#[derive(Clone, Debug, PartialEq, Eq)]
enum HandoffTarget {
	/// Attach directly into an open, verified-idle, empty agent pane.
	Pane(u64),
	/// Spawn a fresh tab (`Ctrl+A C` equivalent) in the chosen directory.
	NewTab(PathBuf),
	/// Spawn a right split (`Ctrl+A \` equivalent) in the chosen directory.
	Split(PathBuf),
	/// Replace a freshly opened lone idle shell tab in-place with an agent.
	ReplaceFreshShell(PathBuf),
}

#[cfg(desktop)]
#[derive(Clone, Debug)]
struct QueuedHandoff {
	item:            HandoffItem,
	received_at:     Instant,
	override_target: Option<HandoffTarget>,
	agent:           HandoffAgent,
}

#[cfg(desktop)]
struct StagedPayload {
	item_id:    String,
	draft_only: bool,
	target:     HandoffTarget,
	agent:      HandoffAgent,
	files:      Result<Vec<PathBuf>, String>,
}

#[cfg(native)]
enum Reply {
	Recent {
		epoch: u64,
		res:   Result<Vec<RingEntry>, String>,
	},
	#[cfg(desktop)]
	Handoff {
		items:   Vec<HandoffItem>,
		targets: Option<WorkspaceTargets>,
	},
	#[cfg(desktop)]
	AttachmentsReady(StagedPayload),
}

/// Instant Recall & Unified Morphing Handoff Receiver state mounted on [`Tern`].
#[derive(Default)]
pub struct Recall {
	root:                NodeId,
	card:                NodeId,
	handoff_root:        NodeId,
	open:                bool,
	loading:             bool,
	error:               Option<String>,
	#[cfg(native)]
	entries:             Vec<RingEntry>,
	selected:            usize,
	fetch_epoch:         u64,
	restore:             Option<NodeId>,
	last_push:           Option<(String, Instant)>,
	#[cfg(desktop)]
	pending_handoffs:    VecDeque<QueuedHandoff>,
	#[cfg(desktop)]
	seen_handoffs:       VecDeque<String>,
	#[cfg(desktop)]
	workspace_targets:   Option<WorkspaceTargets>,
	#[cfg(desktop)]
	known_panes:         HashMap<u64, Instant>,
	#[cfg(desktop)]
	suppressed_inline:   HashSet<(u64, Option<stencil_term::SurfaceId>)>,
	#[cfg(desktop)]
	inline_active_key:   Option<(u64, Option<stencil_term::SurfaceId>)>,
	#[cfg(desktop)]
	staging_in_flight:   bool,
	#[cfg(desktop)]
	handoff_in_flight:   bool,
	#[cfg(desktop)]
	handoff_timer:       Option<TimerId>,
	#[cfg(desktop)]
	last_handoff_render: String,
	#[cfg(native)]
	reply_timer:         Option<TimerId>,
	#[cfg(native)]
	rx:                  Option<flume::Receiver<Reply>>,
	#[cfg(native)]
	tx:                  Option<flume::Sender<Reply>>,
}

/// Mounts the hidden `#tn-recall` overlay and `#tn-handoff` unified morphing widget.
pub fn mount(app: &mut Tern) {
	stencil_kit::add_sheets(&mut app.ui, &[SHEET]);
	let body = app.ui.body();
	let mut root = NodeId::default();
	let mut card = NodeId::default();
	ui!(retain &mut app.ui, body =>
		<div ref={&mut root} id="tn-recall" role="dialog" aria-label="Что мелькнуло?" hidden
			on:pointerdown={|doc, ev| {
				if ev.target == ev.current {
					super::defer(doc, close);
				}
			}}>
			<div ref={&mut card} class="rc-card" tabindex="-1"
				on:keydown={|doc, ev| {
					match ev.key {
						Some(Key::Escape) => {
							ev.stop();
							ev.prevent();
							super::defer(doc, close);
						},
						Some(Key::Left) => {
							ev.stop();
							ev.prevent();
							super::defer(doc, |app| step(app, -1));
						},
						Some(Key::Right) => {
							ev.stop();
							ev.prevent();
							super::defer(doc, |app| step(app, 1));
						},
						Some(Key::Enter) => {
							ev.stop();
							ev.prevent();
							super::defer(doc, analyze_selected);
						},
						_ => {},
					}
				}}/>
		</div>
	);
	let mut handoff_root = NodeId::default();
	ui!(retain &mut app.ui, body =>
		<div ref={&mut handoff_root} id="tn-handoff" role="status" aria-live="polite" hidden/>
	);
	app.recall.root = root;
	app.recall.card = card;
	app.recall.handoff_root = handoff_root;

	#[cfg(desktop)]
	{
		// Pre-existing panes at mount time are stamped older than the 60s
		// fresh-pane window so only newly opened Ctrl+A C / Ctrl+A \ panes
		// trigger inline morphing.
		let old = Instant::now()
			.checked_sub(INLINE_MORPH_WINDOW + Duration::from_secs(60))
			.unwrap_or_else(Instant::now);
		for pane in &app.session.panes {
			app.recall.known_panes.insert(pane.id, old);
		}
		if app.session.window_focused && !app.session.ephemeral() {
			schedule_handoff_poll(app);
		}
	}
}

/// Installs the reactive presenter that morphs `#tn-handoff` cleanly between
/// corner mode and inline empty-composer mode as focus/panes/surfaces change.
pub(in crate::view) fn install(app: &mut Tern) {
	#[cfg(desktop)]
	reactive::install::<Recall>(&mut app.ui, app.recall.handoff_root, ());
	#[cfg(not(desktop))]
	let _ = app;
}

#[cfg(desktop)]
impl Reaction for Recall {
	type Props = ();

	const PHASE: Phase = Phase::Overlays;
	const SCREENS: bool = true;

	fn react(app: &mut Tern, _: NodeId, _: &(), _: Change) {
		sync_known_panes(app);
		if !app.recall.pending_handoffs.is_empty() {
			render_handoff(app);
		}
	}
}

/// Whether the Instant Recall overlay is currently open.
pub const fn is_open(app: &Tern) -> bool {
	app.recall.open
}

/// Whether a pending desktop handoff item is waiting for `Alt+I` / `Alt+Shift+I`.
pub fn has_pending_handoff(app: &Tern) -> bool {
	#[cfg(desktop)]
	{
		!super::phone::on(app) && !app.recall.pending_handoffs.is_empty()
	}
	#[cfg(not(desktop))]
	{
		let _ = app;
		false
	}
}

/// Called on manual typing into pane `pane_id`; hides an inline-morphed
/// `#tn-handoff` bar immediately on the very first manually typed character.
pub fn typed(app: &mut Tern, pane_id: u64) {
	#[cfg(desktop)]
	{
		if app.recall.pending_handoffs.is_empty() {
			return;
		}
		let surface_id = app.session.pane(pane_id).and_then(live_surface_id);
		let key = (pane_id, surface_id);
		if app.recall.inline_active_key == Some(key)
			|| app.recall.suppressed_inline.insert(key)
		{
			app.recall.suppressed_inline.insert(key);
			app.recall.inline_active_key = None;
			render_handoff(app);
		}
	}
	#[cfg(not(desktop))]
	let _ = (app, pane_id);
}

/// Plain `Esc` while `#tn-handoff` is inline-morphed in an empty fresh pane
/// hides the inline prompt without dismissing the underlying queue item.
pub fn escape_inline_handoff(app: &mut Tern) -> bool {
	#[cfg(desktop)]
	{
		let Some(key) = app.recall.inline_active_key.take() else {
			return false;
		};
		app.recall.suppressed_inline.insert(key);
		render_handoff(app);
		true
	}
	#[cfg(not(desktop))]
	{
		let _ = app;
		false
	}
}

/// Stages the front pending handoff bundle via universal `Alt+I` (`draft_only = true`)
/// or `Alt+Shift+I` (`draft_only = false`), never hijacking busy panes.
pub fn stage_active_handoff(app: &mut Tern, draft_only: bool) {
	#[cfg(desktop)]
	{
		if app.recall.staging_in_flight || super::phone::on(app) {
			return;
		}
		let Some(front) = app.recall.pending_handoffs.front().cloned() else {
			return;
		};
		let target = resolve_handoff_target(app, &front);
		let agent = front.agent;
		if front.item.attachments.is_empty() {
			execute_handoff_staging(app, front.item.id, draft_only, target, agent, Vec::new());
			return;
		}
		// Download binary attachment handles off the UI thread (respecting 8 MiB cap).
		let creds = Credentials::load_for("local");
		if creds.bearer.is_empty() {
			execute_handoff_staging(app, front.item.id, draft_only, target, agent, Vec::new());
			return;
		}
		ensure_channel(app);
		let Some(tx) = app.recall.tx.clone() else {
			return;
		};
		app.recall.staging_in_flight = true;
		render_handoff(app);
		let wake = app.session.waker();
		let bearer = creds.bearer;
		let item_id = front.item.id.clone();
		let attachments = front.item.attachments.clone();
		let _ = stencil_thread::Builder::new("tern-handoff-stage", stencil_thread::Qos::User)
			.spawn(move || {
				let files = download_attachments_to_cache(&bearer, &item_id, &attachments);
				let _ = tx.send(Reply::AttachmentsReady(StagedPayload {
					item_id,
					draft_only,
					target,
					agent,
					files,
				}));
				wake.wake();
			});
	}
	#[cfg(not(desktop))]
	let _ = (app, draft_only);
}

/// Toggles the Instant Recall overlay (`Alt+R`).
pub fn toggle(app: &mut Tern) {
	if app.recall.open {
		close(app);
	} else {
		open(app);
	}
}

/// Opens the Instant Recall overlay and fetches recent 60s entries from Companion.
pub fn open(app: &mut Tern) {
	super::menus::close(app);
	super::palette::close(app);
	if !app.recall.open {
		app.recall.restore = app.ui.focused();
		app.recall.open = true;
		let root = app.recall.root;
		app.ui.remove_attr(root, "hidden");
		app.ui
			.show_top_layer(root, LayerTier::Popover, InputTrap::None);
		app.ui.set_layer_light_dismiss(root, None);
	}
	app.recall.loading = true;
	app.recall.error = None;
	app.recall.selected = 0;
	render(app);
	app.ui.focus(app.recall.card);
	#[cfg(native)]
	fetch_recent(app);
	#[cfg(not(native))]
	{
		app.recall.loading = false;
		render(app);
	}
}

/// Closes the Instant Recall overlay and restores keyboard focus.
pub fn close(app: &mut Tern) {
	if !app.recall.open {
		return;
	}
	app.recall.open = false;
	app.recall.loading = false;
	app.recall.fetch_epoch = app.recall.fetch_epoch.wrapping_add(1);
	let root = app.recall.root;
	app.ui.hide_top_layer(root);
	app.ui.set_attr(root, "hidden", true);
	let restore = app.recall.restore.take();
	app.ui.blur();
	super::stage::return_focus(app, restore);
}

/// Called by [`super::window`] whenever desktop window focus changes so
/// Phone/Telegram → Desktop handoff polling runs ONLY while the window is active.
pub fn window_focus(app: &mut Tern, focused: bool) {
	#[cfg(desktop)]
	{
		if app.session.ephemeral() || super::phone::on(app) {
			cancel_handoff_poll(app);
			return;
		}
		if focused {
			poll_handoff_now(app);
			schedule_handoff_poll(app);
		} else {
			cancel_handoff_poll(app);
		}
	}
	#[cfg(not(desktop))]
	{
		let _ = (app, focused);
	}
}

/// Fail-closed privacy filter: rejects entries that look like credentials,
/// `.env` secrets, password managers, banking screens, or private sessions.
pub(crate) fn is_private_text(source: &str, title: &str, text: &str) -> bool {
	let hay = format!("{source}\n{title}\n{text}").to_ascii_lowercase();
	const BLOCKED: &[&str] = &[
		".env",
		"password",
		"passwd",
		"bitwarden",
		"1password",
		"keepass",
		"gpg",
		"ssh-add",
		"flag_secure",
		"banking",
		"secret",
		"token=",
		"bearer ",
		"private key",
		"begin openssh",
		"begin rsa",
		"api_key",
		"apikey",
		"auth_token",
		"incognito",
		"private browsing",
		"seed phrase",
	];
	BLOCKED.iter().any(|needle| hay.contains(needle))
}

/// Classifies a pane's horizontal center on screen into `"left"`, `"center"`,
/// or `"right"` so spatial recall cues ("слева" / "справа") work naturally.
pub(crate) fn slot_for_ratio(center_ratio: f32) -> &'static str {
	if center_ratio < 0.36 {
		"left"
	} else if center_ratio > 0.64 {
		"right"
	} else {
		"center"
	}
}

#[cfg(desktop)]
fn slot_for_pane(app: &Tern, pane_id: u64) -> &'static str {
	let vw = app.ui.viewport.w.max(1.0);
	if let Some((_, panes)) = app.stage.laid()
		&& let Some((_, rect)) = panes.iter().find(|(id, _)| *id == pane_id)
	{
		let cx = rect.x + rect.w * 0.5;
		return slot_for_ratio(cx / vw);
	}
	"center"
}

/// Pushes a non-private desktop banner/error snippet into the 60s ephemeral
/// RAM ring (`POST /v1/ring/push`, zero blocking, fail-closed, deduplicated).
pub fn push_banner(
	app: &mut Tern,
	pane_id: u64,
	source: &str,
	title: &str,
	text: &str,
	vanished: bool,
) {
	#[cfg(desktop)]
	{
		if app.session.ephemeral() || super::phone::on(app) {
			return;
		}
		let title = title.trim();
		let text = text.trim();
		if title.is_empty() && text.is_empty() {
			return;
		}
		if is_private_text(source, title, text) {
			return;
		}
		let dedup_key = format!("{vanished}|{source}|{title}|{text}");
		if let Some((prev, at)) = &app.recall.last_push
			&& prev == &dedup_key
			&& at.elapsed() < DEDUP_WINDOW
		{
			return;
		}
		app.recall.last_push = Some((dedup_key, Instant::now()));

		let creds = Credentials::load_for("local");
		if creds.bearer.is_empty() {
			return;
		}
		let slot = slot_for_pane(app, pane_id).to_owned();
		let source = source.to_owned();
		let title = title.chars().take(120).collect::<String>();
		let text = text.chars().take(480).collect::<String>();
		let bearer = creds.bearer;
		let _ = stencil_thread::Builder::new("tern-ring-push", stencil_thread::Qos::Background)
			.spawn(move || {
				let req = RingPushReq {
					slot:     &slot,
					source:   &source,
					title:    &title,
					text:     &text,
					vanished: Some(vanished),
					epoch:    None,
				};
				let _ = companion::ring_push(&Endpoint::Direct, &bearer, &req);
			});
	}
	#[cfg(not(desktop))]
	{
		let _ = (app, pane_id, source, title, text, vanished);
	}
}

/// Formats relative age in calm Russian (`"только что"`, `"14 сек назад"`).
pub(crate) fn format_age_ru(age_sec: u64) -> String {
	if age_sec < 2 {
		String::from("только что")
	} else {
		format!("{age_sec} сек назад")
	}
}

fn header_for_slot(slot: &str) -> &'static str {
	match slot {
		"left" => "Что мелькнуло слева?",
		"right" => "Что мелькнуло справа?",
		"phone" => "Мелькнуло на телефоне",
		_ => "Что мелькнуло?",
	}
}

fn step(app: &mut Tern, delta: i32) {
	#[cfg(native)]
	{
		let len = app.recall.entries.len();
		if len == 0 {
			return;
		}
		let cur = app.recall.selected.min(len - 1) as i32;
		let next = (cur + delta).clamp(0, (len - 1) as i32) as usize;
		if next != app.recall.selected {
			app.recall.selected = next;
			render(app);
		}
	}
	#[cfg(not(native))]
	{
		let _ = (app, delta);
	}
}

fn select_index(app: &mut Tern, idx: usize) {
	#[cfg(native)]
	{
		if idx < app.recall.entries.len() && idx != app.recall.selected {
			app.recall.selected = idx;
			render(app);
		}
	}
	#[cfg(not(native))]
	{
		let _ = (app, idx);
	}
}

/// Builds a clean editable prompt draft from a recalled ring entry.
#[cfg(native)]
fn recall_prompt_text(entry: &RingEntry) -> String {
	let title = entry.title.trim();
	let body = entry.text.trim();
	match (title.is_empty(), body.is_empty()) {
		(false, false) => format!("Разбери это:\n{title}\n{body}"),
		(false, true) => format!("Разбери это:\n{title}"),
		(true, false) => format!("Разбери это:\n{body}"),
		(true, true) => String::new(),
	}
}

fn analyze_selected(app: &mut Tern) {
	#[cfg(native)]
	{
		let Some(entry) = app.recall.entries.get(app.recall.selected).cloned() else {
			close(app);
			return;
		};
		let draft = recall_prompt_text(&entry);
		close(app);
		if draft.is_empty() {
			return;
		}
		insert_into_composer_or_carly(app, &draft);
	}
	#[cfg(not(native))]
	close(app);
}

/// Inserts an editable draft into the currently focused chat composer, or opens
/// Carly with the draft if no composer is active. Never auto-submits.
pub(crate) fn insert_into_composer_or_carly(app: &mut Tern, draft: &str) {
	if let Some(pane) = app.session.focus_id()
		&& super::composer::insert_in_pane(app, pane, draft)
	{
		return;
	}
	super::carly::draft(app, draft);
}

fn render(app: &mut Tern) {
	let card = app.recall.card;
	if !app.ui.contains(card) {
		return;
	}
	let kids: Vec<NodeId> = app.ui.children(card).to_vec();
	for kid in kids {
		app.ui.remove(kid);
	}

	#[cfg(native)]
	{
		if app.recall.loading {
			ui!(retain &mut app.ui, card =>
				<div class="rc-body">
					<div class="rc-head">
						<span class="rc-orb" aria-hidden="true"/>
						<span class="rc-title">"Что мелькнуло?"</span>
					</div>
					<div class="rc-empty">"Проверяю последнюю минуту…"</div>
					<div class="rc-foot">
						<span class="rc-hint">"Esc"</span>
					</div>
				</div>
			);
			return;
		}
		if let Some(err) = app.recall.error.clone() {
			ui!(retain &mut app.ui, card =>
				<div class="rc-body">
					<div class="rc-head">
						<span class="rc-orb" aria-hidden="true"/>
						<span class="rc-title">"Что мелькнуло?"</span>
					</div>
					<div class="rc-empty">{err}</div>
					<div class="rc-foot">
						<span class="rc-hint">"Esc"</span>
					</div>
				</div>
			);
			return;
		}
		let entries = app.recall.entries.clone();
		if entries.is_empty() {
			ui!(retain &mut app.ui, card =>
				<div class="rc-body">
					<div class="rc-head">
						<span class="rc-orb" aria-hidden="true"/>
						<span class="rc-title">"Что мелькнуло?"</span>
					</div>
					<div class="rc-empty">"За последнюю минуту ничего не мелькнуло"</div>
					<div class="rc-foot">
						<span class="rc-hint">"Исчезнет через минуту · Esc"</span>
					</div>
				</div>
			);
			return;
		}
		let sel = app.recall.selected.min(entries.len() - 1);
		let active = &entries[sel];
		let heading = header_for_slot(&active.slot);
		let age = format_age_ru(active.age_sec);
		let snip_title = if active.title.trim().is_empty() {
			String::from("Мелькнуло")
		} else {
			active.title.clone()
		};
		let snip_body = active.text.clone();
		let mut ribbon = NodeId::default();

		ui!(retain &mut app.ui, card =>
			<div class="rc-body">
				<div class="rc-head">
					<span class="rc-orb" aria-hidden="true"/>
					<span class="rc-title">{heading}</span>
					<span class="rc-age">{age}</span>
				</div>
				<div ref={&mut ribbon} class="rc-ribbon" role="tablist" aria-label="Лента памяти"/>
				<div class="rc-snippet">
					<div class="rc-snip-head">
						<span class="rc-snip-dot" aria-hidden="true"/>
						<span class="rc-snip-title">{snip_title}</span>
					</div>
					if !snip_body.trim().is_empty() {
						<div class="rc-snip-body">{snip_body}</div>
					}
				</div>
				<div class="rc-foot">
					<button class="rc-cta" type="button"
						on:click={|doc, _| super::defer(doc, analyze_selected)}>
						"Разобрать"
					</button>
					<span class="rc-hint">"Исчезнет через минуту"</span>
				</div>
			</div>
		);

		let count = entries.len().min(RIBBON_SLOTS);
		let start_pad = (RIBBON_SLOTS.saturating_sub(count)) / 2;
		for slot_i in 0..RIBBON_SLOTS {
			let entry_idx = slot_i
				.checked_sub(start_pad)
				.filter(|&k| k < count)
				.map(|k| count - 1 - k);
			let is_active = entry_idx == Some(sel);
			let btn = app.ui.create(Tag::Button);
			app.ui.add_class(btn, "rc-dot-btn");
			app.ui.set_attr(btn, "type", "button");
			let dot = app.ui.create(Tag::Span);
			app.ui.add_class(dot, "rc-dot");
			if entry_idx.is_some() {
				app.ui.add_class(dot, "has-item");
			}
			if is_active {
				app.ui.add_class(dot, "active");
			}
			app.ui.append(btn, dot);
			if let Some(idx) = entry_idx {
				app.ui.on(btn, EventKind::Click, move |doc, _| {
					super::defer(doc, move |app| select_index(app, idx));
				});
			}
			app.ui.append(ribbon, btn);
		}
	}
	#[cfg(not(native))]
	{
		ui!(retain &mut app.ui, card =>
			<div class="rc-body">
				<div class="rc-head">
					<span class="rc-orb" aria-hidden="true"/>
					<span class="rc-title">"Что мелькнуло?"</span>
				</div>
				<div class="rc-empty">"Доступно на десктопе"</div>
			</div>
		);
	}
}

#[cfg(native)]
fn ensure_channel(app: &mut Tern) {
	if app.recall.tx.is_none() {
		let (tx, rx) = flume::unbounded();
		app.recall.tx = Some(tx);
		app.recall.rx = Some(rx);
	}
	schedule_reply_poll(app);
}

#[cfg(native)]
fn schedule_reply_poll(app: &mut Tern) {
	if app.recall.reply_timer.is_some() {
		return;
	}
	let body = app.ui.body();
	let timer = app.ui.after_for(body, REPLY_POLL_MS, |doc| {
		super::defer(doc, |app| {
			app.recall.reply_timer = None;
			drain_replies(app);
			let need_more = app.recall.loading || {
				#[cfg(desktop)]
				{
					app.recall.handoff_in_flight || app.recall.staging_in_flight
				}
				#[cfg(not(desktop))]
				{
					false
				}
			};
			if need_more {
				schedule_reply_poll(app);
			}
		});
	});
	app.recall.reply_timer = Some(timer);
}

#[cfg(native)]
fn resolve_companion(app: &Tern) -> Result<(Endpoint, String), String> {
	let host = if cfg!(desktop) && !super::phone::on(app) {
		LOCAL
	} else {
		app.session.current_host()
	};
	let ep = super::phone_voice::resolve_endpoint(app, host)?;
	let key = super::phone_voice::host_identity_key(app, host);
	let creds = Credentials::load_for(&key);
	if creds.bearer.is_empty() {
		return Err(String::from("Нет токена Companion"));
	}
	Ok((ep, creds.bearer))
}

#[cfg(native)]
fn fetch_recent(app: &mut Tern) {
	let (ep, bearer) = match resolve_companion(app) {
		Ok(v) => v,
		Err(err) => {
			app.recall.loading = false;
			app.recall.error = Some(err);
			render(app);
			return;
		},
	};
	ensure_channel(app);
	app.recall.fetch_epoch = app.recall.fetch_epoch.wrapping_add(1);
	let epoch = app.recall.fetch_epoch;
	let Some(tx) = app.recall.tx.clone() else {
		return;
	};
	let wake = app.session.waker();
	let _ = stencil_thread::Builder::new("tern-ring-recent", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::ring_recent(&ep, &bearer, 15).map(|r| r.entries);
			let _ = tx.send(Reply::Recent { epoch, res });
			wake.wake();
		},
	);
}

#[cfg(desktop)]
fn schedule_handoff_poll(app: &mut Tern) {
	if app.recall.handoff_timer.is_some()
		|| !app.session.window_focused
		|| app.session.ephemeral()
		|| super::phone::on(app)
	{
		return;
	}
	let body = app.ui.body();
	let timer = app.ui.after_for(body, HANDOFF_POLL_MS, |doc| {
		super::defer(doc, |app| {
			app.recall.handoff_timer = None;
			if app.session.window_focused && !super::phone::on(app) {
				poll_handoff_now(app);
				schedule_handoff_poll(app);
			}
		});
	});
	app.recall.handoff_timer = Some(timer);
}

#[cfg(desktop)]
fn cancel_handoff_poll(app: &mut Tern) {
	if let Some(tid) = app.recall.handoff_timer.take() {
		let body = app.ui.body();
		app.ui.cancel_timer_for(body, tid);
	}
}

/// Non-destructive poll: peeks `/v1/handoff/pending` (NEVER auto-ACKs!) and
/// refreshes `/v1/workspace/targets` when items are pending.
#[cfg(desktop)]
fn poll_handoff_now(app: &mut Tern) {
	if app.recall.handoff_in_flight || !app.session.window_focused || super::phone::on(app) {
		return;
	}
	let creds = Credentials::load_for("local");
	if creds.bearer.is_empty() {
		return;
	}
	ensure_channel(app);
	let Some(tx) = app.recall.tx.clone() else {
		return;
	};
	app.recall.handoff_in_flight = true;
	let need_targets = app.recall.workspace_targets.is_none() || !app.recall.pending_handoffs.is_empty();
	let wake = app.session.waker();
	let bearer = creds.bearer;
	let _ = stencil_thread::Builder::new("tern-handoff-poll", stencil_thread::Qos::Background)
		.spawn(move || {
			let items =
				companion::fetch_pending_handoffs(&Endpoint::Direct, &bearer, "desktop")
					.unwrap_or_default();
			let targets = if need_targets || !items.is_empty() {
				companion::fetch_workspace_targets(&Endpoint::Direct, &bearer).ok()
			} else {
				None
			};
			let _ = tx.send(Reply::Handoff { items, targets });
			wake.wake();
		});
}

#[cfg(native)]
fn drain_replies(app: &mut Tern) {
	let mut msgs = Vec::new();
	if let Some(rx) = &app.recall.rx {
		while let Ok(msg) = rx.try_recv() {
			msgs.push(msg);
		}
	}
	for msg in msgs {
		match msg {
			Reply::Recent { epoch, res } => {
				if epoch != app.recall.fetch_epoch {
					continue;
				}
				app.recall.loading = false;
				match res {
					Ok(entries) => {
						app.recall.entries = entries;
						app.recall.selected = 0;
						app.recall.error = None;
					},
					Err(err) => {
						app.recall.entries.clear();
						app.recall.error = Some(err);
					},
				}
				if app.recall.open {
					render(app);
				}
			},
			#[cfg(desktop)]
			Reply::Handoff { items, targets } => {
				app.recall.handoff_in_flight = false;
				if let Some(targets) = targets {
					app.recall.workspace_targets = Some(targets);
				}
				let was_empty = app.recall.pending_handoffs.is_empty();
				let mut enqueued = false;
				for item in items {
					if enqueue_handoff_item(app, item) {
						enqueued = true;
					}
				}
				if enqueued {
					app.recall.last_handoff_render.clear();
					render_handoff(app);
					if was_empty && !app.recall.pending_handoffs.is_empty() {
						super::keys::publish(app);
					}
				}
			},
			#[cfg(desktop)]
			Reply::AttachmentsReady(payload) => {
				app.recall.staging_in_flight = false;
				match payload.files {
					Ok(files) => {
						execute_handoff_staging(
							app,
							payload.item_id,
							payload.draft_only,
							payload.target,
							payload.agent,
							files,
						);
					},
					Err(err) => {
						tracing::warn!(%err, "handoff attachment download failed");
						stencil_kit::toast_level(
							&mut app.ui,
							stencil_kit::ToastLevel::Error,
							"Не удалось загрузить вложения",
							&err,
						);
						app.recall.last_handoff_render.clear();
						render_handoff(app);
					},
				}
			},
		}
	}
}

#[cfg(desktop)]
fn enqueue_handoff_item(app: &mut Tern, item: HandoffItem) -> bool {
	if item.id.is_empty()
		|| app.recall.seen_handoffs.iter().any(|seen| seen == &item.id)
		|| app
			.recall
			.pending_handoffs
			.iter()
			.any(|queued| queued.item.id == item.id)
	{
		return false;
	}
	if app.recall.seen_handoffs.len() >= SEEN_HANDOFF_CAP {
		app.recall.seen_handoffs.pop_front();
	}
	app.recall.seen_handoffs.push_back(item.id.clone());
	while app.recall.pending_handoffs.len() >= MAX_QUEUED_HANDOFFS {
		app.recall.pending_handoffs.pop_front();
	}
	let agent = HandoffAgent::from_opt(item.agent.as_deref());
	app.recall.pending_handoffs.push_back(QueuedHandoff {
		item,
		received_at: Instant::now(),
		override_target: None,
		agent,
	});
	true
}

#[cfg(desktop)]
fn sync_known_panes(app: &mut Tern) {
	let now = Instant::now();
	let live_ids: HashSet<u64> = app.session.panes.iter().map(|p| p.id).collect();
	for &id in &live_ids {
		app.recall.known_panes.entry(id).or_insert(now);
	}
	app.recall.known_panes.retain(|id, _| live_ids.contains(id));
	app
		.recall
		.suppressed_inline
		.retain(|(id, _)| live_ids.contains(id));
}

#[cfg(desktop)]
fn live_surface_id(pane: &Pane) -> Option<stencil_term::SurfaceId> {
	pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().live())
		.map(stencil_term::Surface::key)
}

#[cfg(desktop)]
fn pane_draft_empty(app: &Tern, pane_id: u64) -> bool {
	super::composer::draft_text(app, pane_id)
		.as_deref()
		.unwrap_or("")
		.trim()
		.is_empty()
}

/// Strict busy-safe predicate: true ONLY when `pane` is an awake, non-exited,
/// live OSC 5522 coding-agent pane that is neither working nor holding an
/// unfinished draft.
#[cfg(desktop)]
fn is_pane_idle_agent_empty(app: &Tern, pane: &Pane) -> bool {
	pane.is_agent()
		&& super::surface::attaches(pane)
		&& !pane.working()
		&& !pane.busy()
		&& !pane.agent.pending
		&& pane.exited.is_none()
		&& !pane.hibernated
		&& pane_draft_empty(app, pane.id)
}

/// Whether `pane` is a freshly opened idle empty shell (`Ctrl+A C` / `Ctrl+A \`)
/// with no running foreground command.
#[cfg(desktop)]
fn is_pane_idle_empty_shell(pane: &Pane) -> bool {
	!pane.is_agent()
		&& pane.body.is_program()
		&& pane.plugin.is_none()
		&& !pane.working()
		&& !pane.busy()
		&& pane.exited.is_none()
		&& !pane.hibernated
}

/// Whether `pane_id` was freshly created within 60 s of `front.received_at`
/// (reflexive `Ctrl+A C` or `Ctrl+A \`) and is eligible for inline morphing.
#[cfg(desktop)]
fn fresh_inline_pane(app: &Tern, front: &QueuedHandoff) -> Option<(u64, Option<stencil_term::SurfaceId>)> {
	if front.received_at.elapsed() >= INLINE_MORPH_WINDOW {
		return None;
	}
	let focus_id = app.session.focus_id()?;
	let created_at = *app.recall.known_panes.get(&focus_id)?;
	let grace_start = front
		.received_at
		.checked_sub(Duration::from_secs(2))
		.unwrap_or(front.received_at);
	if created_at < grace_start || created_at.elapsed() >= INLINE_MORPH_WINDOW {
		return None;
	}
	let pane = app.session.pane(focus_id)?;
	if !is_pane_idle_agent_empty(app, pane) && !is_pane_idle_empty_shell(pane) {
		return None;
	}
	let key = (focus_id, live_surface_id(pane));
	if app.recall.suppressed_inline.contains(&key) {
		return None;
	}
	Some(key)
}

#[cfg(desktop)]
fn is_suppressed_fresh_pane(app: &Tern, front: &QueuedHandoff) -> bool {
	if front.received_at.elapsed() >= INLINE_MORPH_WINDOW {
		return false;
	}
	let Some(focus_id) = app.session.focus_id() else {
		return false;
	};
	let Some(&created_at) = app.recall.known_panes.get(&focus_id) else {
		return false;
	};
	let grace_start = front
		.received_at
		.checked_sub(Duration::from_secs(2))
		.unwrap_or(front.received_at);
	if created_at < grace_start || created_at.elapsed() >= INLINE_MORPH_WINDOW {
		return false;
	}
	let surface_id = app.session.pane(focus_id).and_then(live_surface_id);
	app.recall.suppressed_inline.contains(&(focus_id, surface_id))
}

#[cfg(desktop)]
fn short_dir_label(path: &Path) -> String {
	if agents::is_home_dir(path) {
		return String::from("~");
	}
	path
		.file_name()
		.and_then(|s| s.to_str())
		.filter(|s| !s.is_empty())
		.map_or_else(|| path.to_string_lossy().into_owned(), str::to_owned)
}

/// Guesses the best working directory for `item` from explicit `target_cwd`,
/// learned `tg_chat_id -> cwd` affinity, `repo` hint, keyword match against
/// dynamic `quick_dirs` / open panes, or fallback `~`.
#[cfg(desktop)]
fn guess_cwd_for_item(app: &Tern, item: &HandoffItem) -> PathBuf {
	let home = crate::session::home_dir();
	if let Some(raw) = item.target_cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
		let expanded = expand_tilde(raw, &home);
		if expanded.is_dir() {
			return expanded;
		}
	}
	// Learned chat affinity from `/v1/workspace/targets`.
	if let Some(chat_id) = item
		.origin
		.as_ref()
		.map(|o| o.tg_chat_id.trim())
		.filter(|s| !s.is_empty())
		&& let Some(targets) = &app.recall.workspace_targets
		&& let Some(mapped) = targets.chat_affinity.get(chat_id)
	{
		let dir = expand_tilde(mapped, &home);
		if dir.is_dir() && (!agents::is_home_dir(&dir) || item.repo.is_none()) {
			return dir;
		}
	}
	// Match `item.repo` against open panes & dynamic `quick_dirs`.
	if let Some(repo) = item.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
		let needle = repo.to_ascii_lowercase();
		if let Some(dir) = find_dir_matching(app, &needle) {
			return dir;
		}
	}
	// Lightweight keyword match against known quick_dirs basenames.
	let hay = format!(
		"{}\n{}\n{}",
		item.title,
		item.prompt.as_deref().unwrap_or(""),
		item.text
	)
	.to_ascii_lowercase();
	if let Some(targets) = &app.recall.workspace_targets {
		for qd in &targets.quick_dirs {
			if qd.kind == "home" || qd.label.trim().len() < 3 {
				continue;
			}
			let label = qd.label.trim().to_ascii_lowercase();
			if hay.contains(&label) {
				let p = expand_tilde(&qd.path, &home);
				if p.is_dir() {
					return p;
				}
			}
		}
	}
	home
}

#[cfg(desktop)]
fn expand_tilde(raw: &str, home: &Path) -> PathBuf {
	if raw == "~" {
		home.to_path_buf()
	} else if let Some(rest) = raw.strip_prefix("~/") {
		home.join(rest)
	} else {
		PathBuf::from(raw)
	}
}

#[cfg(desktop)]
fn find_dir_matching(app: &Tern, needle_lower: &str) -> Option<PathBuf> {
	let home = crate::session::home_dir();
	if let Some(targets) = &app.recall.workspace_targets {
		for qd in &targets.quick_dirs {
			let label_l = qd.label.to_ascii_lowercase();
			let path_l = qd.path.to_ascii_lowercase();
			if label_l == needle_lower
				|| path_l.ends_with(&format!("/{needle_lower}"))
			{
				let p = expand_tilde(&qd.path, &home);
				if p.is_dir() {
					return Some(p);
				}
			}
		}
	}
	for pane in &app.session.panes {
		let name = pane
			.dir
			.path
			.file_name()
			.and_then(|s| s.to_str())
			.unwrap_or("")
			.to_ascii_lowercase();
		if name == needle_lower && pane.dir.path.is_dir() {
			return Some(pane.dir.path.clone());
		}
	}
	None
}

#[cfg(desktop)]
fn find_first_idle_agent_pane(app: &Tern, preferred_cwd: Option<&Path>) -> Option<u64> {
	if let Some(pref) = preferred_cwd
		&& let Some(pane) = app
			.session
			.panes
			.iter()
			.find(|p| p.dir.path == pref && is_pane_idle_agent_empty(app, p))
	{
		return Some(pane.id);
	}
	app
		.session
		.panes
		.iter()
		.find(|p| is_pane_idle_agent_empty(app, p))
		.map(|p| p.id)
}

/// Computes the 3-way busy-safe target for `queued`. Never returns a busy or
/// non-empty pane.
#[cfg(desktop)]
fn resolve_handoff_target(app: &Tern, queued: &QueuedHandoff) -> HandoffTarget {
	let guessed = guess_cwd_for_item(app, &queued.item);

	// 1. Explicit chip selection by user (re-validated for busy-safety!).
	if let Some(chosen) = &queued.override_target {
		return match chosen {
			HandoffTarget::Pane(id) => {
				if app
					.session
					.pane(*id)
					.is_some_and(|p| is_pane_idle_agent_empty(app, p))
				{
					HandoffTarget::Pane(*id)
				} else {
					HandoffTarget::NewTab(guessed)
				}
			},
			other => other.clone(),
		};
	}

	// 2. Inline-morphed fresh tab/split (<60s): stage right into it!
	if let Some((focus_id, _)) = fresh_inline_pane(app, queued)
		&& let Some(pane) = app.session.pane(focus_id)
	{
		if is_pane_idle_agent_empty(app, pane) {
			return HandoffTarget::Pane(focus_id);
		}
		if is_pane_idle_empty_shell(pane) {
			let dir = if !agents::is_home_dir(&pane.dir.path) {
				pane.dir.path.clone()
			} else {
				guessed
			};
			return HandoffTarget::ReplaceFreshShell(dir);
		}
	}

	// 3. Explicit preferred pane ID from sender (re-checked for busy-safety!).
	if let Some(pane_id) = queued
		.item
		.target_pane_id
		.as_deref()
		.and_then(|s| s.trim().parse::<u64>().ok())
		&& app
			.session
			.pane(pane_id)
			.is_some_and(|p| is_pane_idle_agent_empty(app, p))
	{
		return HandoffTarget::Pane(pane_id);
	}

	// 4. Explicit placement hint from sender (`"split"` / `"new_tab"`).
	match queued.item.target_mode.as_deref() {
		Some("split") => return HandoffTarget::Split(guessed),
		Some("new_tab") => return HandoffTarget::NewTab(guessed),
		_ => {},
	}

	// 5. Focused pane itself is an empty idle agent pane -> stage straight into it!
	if let Some(focus_id) = app.session.focus_id()
		&& let Some(pane) = app.session.pane(focus_id)
		&& is_pane_idle_agent_empty(app, pane)
	{
		return HandoffTarget::Pane(focus_id);
	}

	// 6. Focused pane is busy / non-empty / shell -> safe NewTab in guessed repo or `~`!
	HandoffTarget::NewTab(guessed)
}

#[cfg(desktop)]
fn build_handoff_draft(item: &HandoffItem) -> Option<String> {
	let mut draft = String::new();
	if let Some(prompt) = item.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
		draft.push_str(prompt);
	}
	let body = item.text.trim();
	if !body.is_empty() {
		if !draft.is_empty() {
			draft.push_str("\n\n");
		}
		if !item.title.trim().is_empty() && !body.starts_with(item.title.trim()) {
			draft.push_str(item.title.trim());
			draft.push('\n');
		}
		draft.push_str(body);
	} else if draft.is_empty() && !item.title.trim().is_empty() {
		draft.push_str(item.title.trim());
	}
	let trimmed = draft.trim();
	(!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(desktop)]
fn build_agent_origin(item: &HandoffItem, cwd: &Path) -> Option<AgentOrigin> {
	let origin = item.origin.as_ref()?;
	if origin.tg_chat_id.trim().is_empty() {
		return None;
	}
	Some(AgentOrigin {
		tg_chat_id:       origin.tg_chat_id.clone(),
		tg_msg_ids:       origin.tg_msg_ids.clone(),
		tg_link:          origin.tg_link.clone(),
		peer_name:        origin.peer_name.clone(),
		bundle_id:        origin.bundle_id.clone(),
		repo:             item
			.repo
			.clone()
			.or_else(|| (!agents::is_home_dir(cwd)).then(|| short_dir_label(cwd))),
		cwd:              cwd.to_path_buf(),
		recorded_session: None,
	})
}

#[cfg(desktop)]
fn download_attachments_to_cache(
	bearer: &str,
	item_id: &str,
	attachments: &[companion::AttachmentMeta],
) -> Result<Vec<PathBuf>, String> {
	let safe_id: String = item_id
		.chars()
		.filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
		.take(64)
		.collect();
	let base_dir = std::env::var_os("XDG_RUNTIME_DIR")
		.map(PathBuf::from)
		.unwrap_or_else(|| crate::session::home_dir().join(".cache"))
		.join("tern")
		.join("handoff")
		.join(if safe_id.is_empty() { "item" } else { &safe_id });
	std::fs::create_dir_all(&base_dir).map_err(|e| format!("create handoff cache dir: {e}"))?;
	#[cfg(unix)]
	{
		use std::os::unix::fs::PermissionsExt as _;
		let _ = std::fs::set_permissions(&base_dir, std::fs::Permissions::from_mode(0o700));
	}
	let mut paths = Vec::with_capacity(attachments.len());
	for att in attachments {
		let bytes = companion::download_handoff_attachment(
			&Endpoint::Direct,
			bearer,
			item_id,
			att.index,
		)?;
		let safe_name = companion::sanitize_attachment_name(&att.name);
		let filename = format!("{:02}-{safe_name}", att.index);
		let dest = base_dir.join(filename);
		std::fs::write(&dest, &bytes).map_err(|e| format!("write handoff attachment: {e}"))?;
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt as _;
			let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600));
		}
		paths.push(dest);
	}
	Ok(paths)
}

#[cfg(desktop)]
fn execute_handoff_staging(
	app: &mut Tern,
	item_id: String,
	draft_only: bool,
	requested_target: HandoffTarget,
	agent: HandoffAgent,
	files: Vec<PathBuf>,
) {
	let Some(pos) = app
		.recall
		.pending_handoffs
		.iter()
		.position(|q| q.item.id == item_id)
	else {
		return;
	};
	let queued = app
		.recall
		.pending_handoffs
		.remove(pos)
		.expect("queued handoff at pos");
	let item = queued.item;

	if let Some(url) = item.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
		super::browser::open(app, url);
	}
	let draft = build_handoff_draft(&item);

	// Re-verify busy-safety at exact delivery time (prevents race if a pane
	// became busy while binary attachments were downloading!).
	let final_target = match requested_target {
		HandoffTarget::Pane(pane_id) => {
			if app
				.session
				.pane(pane_id)
				.is_some_and(|p| is_pane_idle_agent_empty(app, p))
			{
				HandoffTarget::Pane(pane_id)
			} else {
				let fallback = app
					.session
					.pane(pane_id)
					.map(|p| p.dir.path.clone())
					.filter(|p| p.is_dir())
					.unwrap_or_else(|| guess_cwd_for_item(app, &item));
				HandoffTarget::NewTab(fallback)
			}
		},
		other => other,
	};

	let chosen_cwd = match &final_target {
		HandoffTarget::Pane(id) => app
			.session
			.pane(*id)
			.map(|p| p.dir.path.clone())
			.unwrap_or_else(crate::session::home_dir),
		HandoffTarget::NewTab(dir)
		| HandoffTarget::Split(dir)
		| HandoffTarget::ReplaceFreshShell(dir) => dir.clone(),
	};
	let origin = build_agent_origin(&item, &chosen_cwd);

	let staged_ok = match final_target {
		HandoffTarget::Pane(pane_id) => {
			if draft.is_none() && files.is_empty() {
				true
			} else {
				agents::stage_into_existing_pane(
					&mut app.session,
					pane_id,
					draft.clone(),
					files.clone(),
					draft_only,
					origin.clone(),
				)
				.is_ok()
			}
		},
		HandoffTarget::NewTab(dir) => {
			let cmd = agents::agent_command_for(agent.as_str(), &dir);
			agents::start_with_options(app, StartOptions {
				cwd:         dir,
				command:     Some(cmd),
				prompt:      draft.clone(),
				attachments: files.clone(),
				draft_only,
				placement:   Some(AgentPlacement::NewTab),
				carly:       false,
				origin:      origin.clone(),
			})
			.is_ok()
		},
		HandoffTarget::Split(dir) => {
			let cmd = agents::agent_command_for(agent.as_str(), &dir);
			agents::start_with_options(app, StartOptions {
				cwd:         dir,
				command:     Some(cmd),
				prompt:      draft.clone(),
				attachments: files.clone(),
				draft_only,
				placement:   Some(AgentPlacement::Split),
				carly:       false,
				origin:      origin.clone(),
			})
			.is_ok()
		},
		HandoffTarget::ReplaceFreshShell(dir) => {
			let cmd = agents::agent_command_for(agent.as_str(), &dir);
			agents::start_with_options(app, StartOptions {
				cwd:         dir,
				command:     Some(cmd),
				prompt:      draft.clone(),
				attachments: files.clone(),
				draft_only,
				placement:   Some(AgentPlacement::ReplaceIfAlone),
				carly:       false,
				origin:      origin.clone(),
			})
			.is_ok()
		},
	};

	if !staged_ok && let Some(text) = draft.as_deref() {
		insert_into_composer_or_carly(app, text);
	}

	// Lazy ACK now that the handoff is actually staged!
	ack_handoff_async(&item.id);

	// Record learned (tg_chat_id -> chosen_cwd) workspace affinity.
	if let Some(tg_chat_id) = item
		.origin
		.as_ref()
		.map(|o| o.tg_chat_id.trim())
		.filter(|s| !s.is_empty())
	{
		let cwd_str = chosen_cwd.to_string_lossy().into_owned();
		if let Some(targets) = app.recall.workspace_targets.as_mut() {
			targets
				.chat_affinity
				.insert(tg_chat_id.to_owned(), cwd_str.clone());
		}
		post_affinity_async(tg_chat_id.to_owned(), cwd_str);
	}

	app.recall.inline_active_key = None;
	app.recall.last_handoff_render.clear();
	render_handoff(app);
	super::keys::publish(app);
}

#[cfg(desktop)]
fn ack_handoff_async(id: &str) {
	let creds = Credentials::load_for("local");
	if creds.bearer.is_empty() || id.is_empty() {
		return;
	}
	let bearer = creds.bearer;
	let id = id.to_owned();
	let _ = stencil_thread::Builder::new("tern-handoff-ack", stencil_thread::Qos::Background)
		.spawn(move || {
			let _ = companion::ack_handoff(&Endpoint::Direct, &bearer, &id);
		});
}

#[cfg(desktop)]
fn post_affinity_async(tg_chat_id: String, cwd: String) {
	let creds = Credentials::load_for("local");
	if creds.bearer.is_empty() || tg_chat_id.is_empty() || cwd.is_empty() {
		return;
	}
	let bearer = creds.bearer;
	let _ =
		stencil_thread::Builder::new("tern-workspace-affinity", stencil_thread::Qos::Background)
			.spawn(move || {
				let _ = companion::post_workspace_affinity(&Endpoint::Direct, &bearer, &tg_chat_id, &cwd);
			});
}

#[cfg(desktop)]
fn dismiss_handoff(app: &mut Tern) {
	if let Some(removed) = app.recall.pending_handoffs.pop_front() {
		ack_handoff_async(&removed.item.id);
	}
	app.recall.inline_active_key = None;
	app.recall.last_handoff_render.clear();
	render_handoff(app);
	super::keys::publish(app);
}

#[cfg(desktop)]
fn set_handoff_target(app: &mut Tern, target: HandoffTarget) {
	if let Some(front) = app.recall.pending_handoffs.front_mut() {
		front.override_target = Some(target);
		app.recall.last_handoff_render.clear();
		render_handoff(app);
	}
}

#[cfg(desktop)]
fn toggle_handoff_agent(app: &mut Tern) {
	if let Some(front) = app.recall.pending_handoffs.front_mut() {
		front.agent = front.agent.toggle();
		app.recall.last_handoff_render.clear();
		render_handoff(app);
	}
}

#[cfg(desktop)]
fn source_label_ru(item: &HandoffItem) -> String {
	if let Some(peer) = item
		.origin
		.as_ref()
		.and_then(|o| o.peer_name.as_deref())
		.map(str::trim)
		.filter(|s| !s.is_empty())
	{
		return format!("Из {peer}");
	}
	match item.source.as_deref() {
		Some("ayugram") => String::from("Из Telegram"),
		Some("android") => String::from("С телефона"),
		_ if item.source_device.is_some() => String::from("С телефона"),
		_ => String::from("Из Telegram"),
	}
}

#[cfg(desktop)]
fn attachments_badge_ru(attachments: &[companion::AttachmentMeta]) -> Option<String> {
	let n = attachments.len();
	if n == 0 {
		return None;
	}
	let all_images = attachments
		.iter()
		.all(|a| a.mime.is_empty() || a.mime.starts_with("image/"));
	if all_images {
		Some(format!("{n} фото"))
	} else if n == 1 {
		Some(String::from("1 файл"))
	} else {
		Some(format!("{n} файла"))
	}
}

#[cfg(desktop)]
fn target_summary_ru(app: &Tern, target: &HandoffTarget) -> String {
	match target {
		HandoffTarget::Pane(id) => {
			let label = app
				.session
				.pane(*id)
				.map(|p| short_dir_label(&p.dir.path))
				.unwrap_or_else(|| String::from("таб"));
			format!("В свободный таб: {label}")
		},
		HandoffTarget::NewTab(dir) | HandoffTarget::ReplaceFreshShell(dir) => {
			format!("Новый таб: {}", short_dir_label(dir))
		},
		HandoffTarget::Split(dir) => format!("Сплит: {}", short_dir_label(dir)),
	}
}

#[cfg(desktop)]
fn render_handoff(app: &mut Tern) {
	let root = app.recall.handoff_root;
	if !app.ui.contains(root) {
		return;
	}
	let Some(front) = app.recall.pending_handoffs.front().cloned() else {
		app.recall.inline_active_key = None;
		app.recall.last_handoff_render.clear();
		app.ui.remove_class(root, "ho-inline");
		app.ui.set_style(root, "");
		app.ui.set_attr(root, "hidden", true);
		let kids: Vec<NodeId> = app.ui.children(root).to_vec();
		for kid in kids {
			app.ui.remove(kid);
		}
		return;
	};

	// If user manually typed in a freshly-opened pane while inline-morphed, keep
	// the widget cleanly hidden on that pane/surface until they switch panes.
	if is_suppressed_fresh_pane(app, &front) {
		app.recall.inline_active_key = None;
		app.ui.set_attr(root, "hidden", true);
		return;
	}

	let inline_key = fresh_inline_pane(app, &front);
	app.recall.inline_active_key = inline_key;
	let target = resolve_handoff_target(app, &front);
	let guessed_cwd = guess_cwd_for_item(app, &front.item);
	let idle_pane = find_first_idle_agent_pane(app, Some(&guessed_cwd));
	let queue_len = app.recall.pending_handoffs.len();
	let loading = app.recall.staging_in_flight;

	let sig = format!(
		"{}|{}|{:?}|{:?}|{:?}|{}|{}",
		front.item.id,
		queue_len,
		inline_key,
		target,
		front.agent,
		idle_pane.unwrap_or(0),
		loading,
	);
	let already_shown = app.ui.attr(root, "hidden").is_none();
	if already_shown && app.recall.last_handoff_render == sig {
		return;
	}
	app.recall.last_handoff_render = sig;

	let kids: Vec<NodeId> = app.ui.children(root).to_vec();
	for kid in kids {
		app.ui.remove(kid);
	}
	app.ui.remove_attr(root, "hidden");

	let src = source_label_ru(&front.item);
	let att_badge = attachments_badge_ru(&front.item.attachments);

	// ── State 2: Inline Morphed above fresh empty composer (<60s) ─────────
	if let Some((pane_id, _)) = inline_key {
		app.ui.add_class(root, "ho-inline");
		if let Some((_, panes)) = app.stage.laid()
			&& let Some((_, rect)) = panes.iter().find(|(id, _)| *id == pane_id)
		{
			let width = (rect.w - 32.0).clamp(260.0, 560.0);
			let left = rect.x + ((rect.w - width) * 0.5).max(16.0);
			let bottom = (app.ui.viewport.h - (rect.y + rect.h) + 84.0).max(24.0);
			app.ui.set_style(
				root,
				InlineStyle::new()
					.with(Property::Left, left)
					.with(Property::Bottom, bottom)
					.with(Property::Width, width),
			);
		} else {
			app.ui.set_style(root, "");
		}
		let inline_line = match &att_badge {
			Some(badge) => format!("{src} · {badge} · Alt+I вставить"),
			None => format!("{src} · Alt+I вставить"),
		};
		let cta_label = if loading { "Загрузка…" } else { "Alt+I" };
		ui!(retain &mut app.ui, root =>
			<div class="ho-inline-bar">
				<span class="rc-orb" aria-hidden="true"/>
				<span class="ho-inline-text">{inline_line}</span>
				<button class="rc-cta ho-cta-sm" type="button" disabled={loading}
					on:click={|doc, _| super::defer(doc, |app| stage_active_handoff(app, true))}>
					{cta_label}
				</button>
				<button class="ho-close" type="button" aria-label="Закрыть"
					on:click={|doc, _| super::defer(doc, dismiss_handoff)}>"×"</button>
			</div>
		);
		return;
	}

	// ── State 1: Compact Non-Modal Corner Pill (busy-safe targets + chips) ─
	app.ui.remove_class(root, "ho-inline");
	app.ui.set_style(root, "");

	let target_line = format!("{} · Alt+I", target_summary_ru(app, &target));
	let header_summary = match &att_badge {
		Some(badge) => format!("{src} · {badge}"),
		None => src,
	};
	let title = if front.item.title.trim().is_empty() {
		target_line.clone()
	} else {
		front.item.title.clone()
	};
	let preview = front
		.item
		.prompt
		.as_deref()
		.filter(|s| !s.trim().is_empty())
		.unwrap_or(&front.item.text)
		.trim()
		.to_owned();
	let home = crate::session::home_dir();
	let guessed_is_home = agents::is_home_dir(&guessed_cwd);
	let guessed_label = short_dir_label(&guessed_cwd);
	let split_cwd = app
		.session
		.focus_id()
		.and_then(|id| app.session.pane(id))
		.map(|p| p.dir.path.clone())
		.filter(|p| p.is_dir())
		.unwrap_or_else(|| guessed_cwd.clone());

	let repo_tab_active = matches!(&target, HandoffTarget::NewTab(d) if d == &guessed_cwd && !guessed_is_home);
	let home_tab_active = matches!(&target, HandoffTarget::NewTab(d) if agents::is_home_dir(d));
	let split_active = matches!(&target, HandoffTarget::Split(_));
	let idle_active = idle_pane.is_some_and(|id| target == HandoffTarget::Pane(id));
	let agent_label = front.agent.as_str();
	let queue_text = (queue_len > 1).then(|| format!("1/{queue_len}"));
	let cta_label = if loading { "Загрузка…" } else { "Вставить · Alt+I" };

	let mut chips = NodeId::default();
	ui!(retain &mut app.ui, root =>
		<div class="ho-card">
			<div class="ho-head">
				<span class="rc-orb" aria-hidden="true"/>
				<span class="ho-eyebrow">{header_summary}</span>
				if let Some(q) = queue_text {
					<span class="ho-queue">{q}</span>
				}
				<button class="ho-close" type="button" aria-label="Закрыть"
					on:click={|doc, _| super::defer(doc, dismiss_handoff)}>"×"</button>
			</div>
			<div class="ho-title">{title}</div>
			if !preview.is_empty() {
				<div class="ho-body">{preview}</div>
			}
			<div ref={&mut chips} class="ho-chips"/>
			<div class="ho-foot">
				<div class="ho-actions">
					<button class="rc-cta ho-cta-sm" type="button" disabled={loading}
						on:click={|doc, _| super::defer(doc, |app| stage_active_handoff(app, true))}>
						{cta_label}
					</button>
					<button class="ho-secondary" type="button" disabled={loading}
						on:click={|doc, _| super::defer(doc, |app| stage_active_handoff(app, false))}>
						"Alt+⇧I"
					</button>
				</div>
				<span class="rc-hint">{target_line}</span>
			</div>
		</div>
	);

	// Populate clickable target chips (`Новый таб: <repo>`, `~`, `Сплит`, open idle tab, quiet `agy|omp`).
	let mut add_chip = |label: String, active: bool, quiet: bool, on_click: Box<dyn Fn(&mut Tern)>| {
		let btn = app.ui.create(Tag::Button);
		app.ui.add_class(btn, "ho-chip");
		if active {
			app.ui.add_class(btn, "active");
		}
		if quiet {
			app.ui.add_class(btn, "quiet");
		}
		app.ui.set_attr(btn, "type", "button");
		let text = app.ui.create_text(&label);
		app.ui.append(btn, text);
		let cb = std::rc::Rc::new(on_click);
		app.ui.on(btn, EventKind::Click, move |doc, _| {
			let cb = cb.clone();
			super::defer(doc, move |app| cb(app));
		});
		app.ui.append(chips, btn);
	};

	if !guessed_is_home {
		let dir = guessed_cwd.clone();
		add_chip(
			format!("+ {guessed_label}"),
			repo_tab_active,
			false,
			Box::new(move |app| set_handoff_target(app, HandoffTarget::NewTab(dir.clone()))),
		);
	}
	{
		let dir = home.clone();
		add_chip(
			String::from("~"),
			home_tab_active,
			false,
			Box::new(move |app| set_handoff_target(app, HandoffTarget::NewTab(dir.clone()))),
		);
	}
	{
		let dir = split_cwd;
		add_chip(
			String::from("Сплит"),
			split_active,
			false,
			Box::new(move |app| set_handoff_target(app, HandoffTarget::Split(dir.clone()))),
		);
	}
	if let Some(idle_id) = idle_pane {
		let idle_label = app
			.session
			.pane(idle_id)
			.map(|p| short_dir_label(&p.dir.path))
			.unwrap_or_else(|| String::from("таб"));
		add_chip(
			format!("○ {idle_label}"),
			idle_active,
			false,
			Box::new(move |app| set_handoff_target(app, HandoffTarget::Pane(idle_id))),
		);
	}
	add_chip(
		agent_label.to_owned(),
		false,
		true,
		Box::new(toggle_handoff_agent),
	);
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn privacy_filter_blocks_secrets_and_allows_build_errors() {
		assert!(is_private_text("terminal", ".env", "API_KEY=123"));
		assert!(is_private_text("browser", "Bitwarden Vault", "unlock"));
		assert!(is_private_text("terminal", "auth", "Authorization: Bearer abc123"));
		assert!(is_private_text("terminal", "ssh-add", "Enter passphrase"));
		assert!(is_private_text("browser", "Online Banking", "transfer"));
		assert!(!is_private_text(
			"terminal",
			"Сборка прервана",
			"TypeError: Cannot read 'token' of undefined\npayments/webhook.ts:84"
		));
	}

	#[test]
	fn formats_russian_age_and_spatial_slots() {
		assert_eq!(format_age_ru(0), "только что");
		assert_eq!(format_age_ru(1), "только что");
		assert_eq!(format_age_ru(14), "14 сек назад");
		assert_eq!(slot_for_ratio(0.2), "left");
		assert_eq!(slot_for_ratio(0.5), "center");
		assert_eq!(slot_for_ratio(0.8), "right");
		assert_eq!(header_for_slot("left"), "Что мелькнуло слева?");
		assert_eq!(header_for_slot("right"), "Что мелькнуло справа?");
		assert_eq!(header_for_slot("center"), "Что мелькнуло?");
	}

	#[cfg(desktop)]
	#[test]
	fn handoff_labels_and_agent_toggles_are_clean_and_safe() {
		let mut item = HandoffItem {
			id:     String::from("ho-1"),
			source: Some(String::from("ayugram")),
			title:  String::from("Баг оплаты"),
			text:   String::from("150 000 != 185 000"),
			prompt: Some(String::from("Разбери несоответствие")),
			..HandoffItem::default()
		};
		assert_eq!(source_label_ru(&item), "Из Telegram");
		item.origin = Some(companion::HandoffOrigin {
			tg_chat_id: String::from("-10042"),
			peer_name:  Some(String::from("Tech Malaky")),
			..companion::HandoffOrigin::default()
		});
		assert_eq!(source_label_ru(&item), "Из Tech Malaky");

		let atts = vec![
			companion::AttachmentMeta {
				index: 0,
				name:  String::from("1.png"),
				mime:  String::from("image/png"),
				bytes: 100,
				sha256: String::new(),
			},
			companion::AttachmentMeta {
				index: 1,
				name:  String::from("2.png"),
				mime:  String::from("image/png"),
				bytes: 100,
				sha256: String::new(),
			},
			companion::AttachmentMeta {
				index: 2,
				name:  String::from("3.png"),
				mime:  String::from("image/png"),
				bytes: 100,
				sha256: String::new(),
			},
		];
		assert_eq!(attachments_badge_ru(&atts).as_deref(), Some("3 фото"));
		assert_eq!(attachments_badge_ru(&[]), None);

		let draft = build_handoff_draft(&item).expect("draft");
		assert!(draft.contains("Разбери несоответствие"));
		assert!(draft.contains("150 000 != 185 000"));

		assert_eq!(HandoffAgent::from_opt(None), HandoffAgent::Agy);
		assert_eq!(HandoffAgent::from_opt(Some("omp")), HandoffAgent::Omp);
		assert_eq!(HandoffAgent::Agy.toggle(), HandoffAgent::Omp);
		assert_eq!(HandoffAgent::Omp.toggle(), HandoffAgent::Agy);
	}

	#[cfg(desktop)]
	#[test]
	fn vecdeque_handoff_queue_dedups_and_resolves_busy_safe_targets_and_inline_morph() {
		let mut app = Tern::new(crate::session::Session::new(
			crate::settings::Settings::default(),
			PathBuf::from("/tmp"),
			true,
		));
		let repo_dir = tempfile::tempdir().expect("repo dir");
		let repo_path = repo_dir.path().to_path_buf();
		let repo_str = repo_path.to_string_lossy().into_owned();
		app.recall.workspace_targets = Some(WorkspaceTargets {
			ok:            true,
			open_tabs:     Vec::new(),
			quick_dirs:    vec![companion::QuickDirTarget {
				path:      repo_str.clone(),
				label:     short_dir_label(&repo_path),
				kind:      String::from("work"),
				mru_score: 90,
			}],
			chat_affinity: [("-10099".to_owned(), repo_str.clone())]
				.into_iter()
				.collect(),
		});

		let item1 = HandoffItem {
			id:     String::from("ho-100"),
			source: Some(String::from("ayugram")),
			title:  String::from("Tech Malaky"),
			text:   String::from("Сумма 150 000"),
			origin: Some(companion::HandoffOrigin {
				tg_chat_id: String::from("-10099"),
				peer_name:  Some(String::from("Tech Malaky")),
				..companion::HandoffOrigin::default()
			}),
			..HandoffItem::default()
		};
		let item2 = HandoffItem {
			id:     String::from("ho-101"),
			source: Some(String::from("android")),
			title:  String::from("Скрины"),
			text:   String::from("Глянь"),
			..HandoffItem::default()
		};

		// Enqueue 2 items + duplicate of item1 -> VecDeque preserves FIFO order & deduplicates.
		assert!(enqueue_handoff_item(&mut app, item1.clone()));
		assert!(!enqueue_handoff_item(&mut app, item1));
		assert!(enqueue_handoff_item(&mut app, item2));
		assert_eq!(app.recall.pending_handoffs.len(), 2);
		assert!(has_pending_handoff(&app));

		// On an existing non-fresh pane, resolves to busy-safe NewTab in learned chat_affinity dir.
		let front = app.recall.pending_handoffs.front().cloned().expect("front");
		assert_eq!(resolve_handoff_target(&app, &front), HandoffTarget::NewTab(repo_path.clone()));

		// Opening a fresh tab within 60s triggers inline morphing!
		app.session.new_tab();
		sync_known_panes(&mut app);
		let fresh_id = app.session.focus_id().expect("fresh pane");
		assert!(fresh_inline_pane(&app, &front).is_some(), "fresh empty tab should morph inline");
		render_handoff(&mut app);
		assert!(app.ui.has_class(app.recall.handoff_root, "ho-inline"));

		// First manually typed character suppresses inline widget immediately!
		typed(&mut app, fresh_id);
		assert!(fresh_inline_pane(&app, &front).is_none(), "typing must dismiss inline morph");
		assert!(app.ui.attr(app.recall.handoff_root, "hidden").is_some());

		// Lazy ACK: item is STILL queued until explicitly staged or dismissed.
		assert_eq!(app.recall.pending_handoffs.len(), 2);
		dismiss_handoff(&mut app);
		assert_eq!(app.recall.pending_handoffs.len(), 1);
		assert_eq!(app.recall.pending_handoffs.front().unwrap().item.id, "ho-101");
	}
}
