//! Instant Recall (`Alt+R` — "Что мелькнуло?") & Phone → Desktop Handoff receiver.
//!
//! - Ephemeral 60-second RAM-only memory backed by `tern-companion` `/v1/ring/*`.
//! - Calm dark-ember glass overlay with tactile dot-ribbon (`← / →` scrub),
//!   snippet preview, single Ember CTA `"Разобрать"` (inserts editable draft
//!   into the focused chat composer or Carly), and `Esc` dismiss. Zero telemetry clutter.
//! - Automatic non-private ring pushing on desktop command/banner notifications
//!   (fail-closed privacy filter + short deduplication window).
//! - Lightweight Phone → Desktop Handoff polling strictly while Tern Desktop is
//!   focused (zero idle background drain on mobile or unfocused windows).

use std::{
	collections::VecDeque,
	time::{Duration, Instant},
};

use stencil_ui::{
	EventKind, Key, NodeId, Sheet, Tag, TimerId, sheet,
	top_layer::{InputTrap, LayerTier},
	ui,
};

use super::Tern;
#[cfg(native)]
use super::companion::{self, Credentials, Endpoint, HandoffItem, RingEntry, RingPushReq};
#[cfg(native)]
use crate::session::hosts::LOCAL;

const SHEET: Sheet = sheet!("../../styles/recall.css");

const DEDUP_WINDOW: Duration = Duration::from_secs(10);
const RIBBON_SLOTS: usize = 15;
#[cfg(desktop)]
const HANDOFF_POLL_MS: f64 = 3_500.0;
#[cfg(native)]
const REPLY_POLL_MS: f64 = 80.0;
const SEEN_HANDOFF_CAP: usize = 64;

#[cfg(native)]
enum Reply {
	Recent { epoch: u64, res: Result<Vec<RingEntry>, String> },
	#[cfg(desktop)]
	Handoff(Vec<HandoffItem>),
}

/// Instant Recall & Handoff Receiver state mounted on [`Tern`].
#[derive(Default)]
pub struct Recall {
	root:             NodeId,
	card:             NodeId,
	handoff_root:     NodeId,
	open:             bool,
	loading:          bool,
	error:            Option<String>,
	#[cfg(native)]
	entries:          Vec<RingEntry>,
	selected:         usize,
	fetch_epoch:      u64,
	restore:          Option<NodeId>,
	last_push:        Option<(String, Instant)>,
	#[cfg(native)]
	pending_handoff:  Option<HandoffItem>,
	seen_handoffs:    VecDeque<String>,
	#[cfg(desktop)]
	handoff_in_flight: bool,
	#[cfg(desktop)]
	handoff_timer:    Option<TimerId>,
	#[cfg(native)]
	reply_timer:      Option<TimerId>,
	#[cfg(native)]
	rx:               Option<flume::Receiver<Reply>>,
	#[cfg(native)]
	tx:               Option<flume::Sender<Reply>>,
}

/// Mounts the hidden `#tn-recall` overlay and `#tn-handoff` floating pill.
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
	if app.session.window_focused && !app.session.ephemeral() {
		schedule_handoff_poll(app);
	}
}

/// Whether the Instant Recall overlay is currently open.
pub const fn is_open(app: &Tern) -> bool {
	app.recall.open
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
/// Phone → Desktop handoff polling runs ONLY while the window is active.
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

		// Populate minimalist tactile dot-ribbon (RIBBON_SLOTS dots, newest near center-right).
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
					app.recall.handoff_in_flight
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
	let wake = app.session.waker();
	let bearer = creds.bearer;
	let _ = stencil_thread::Builder::new("tern-handoff-poll", stencil_thread::Qos::Background)
		.spawn(move || {
			let items = match companion::handoff_pending(&Endpoint::Direct, &bearer, "desktop") {
				Ok(resp) => {
					for item in &resp.items {
						let _ = companion::handoff_ack(&Endpoint::Direct, &bearer, &item.id);
					}
					resp.items
				},
				Err(_) => Vec::new(),
			};
			let _ = tx.send(Reply::Handoff(items));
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
			Reply::Handoff(items) => {
				app.recall.handoff_in_flight = false;
				for item in items {
					if app.recall.seen_handoffs.iter().any(|seen| seen == &item.id) {
						continue;
					}
					if app.recall.seen_handoffs.len() >= SEEN_HANDOFF_CAP {
						app.recall.seen_handoffs.pop_front();
					}
					app.recall.seen_handoffs.push_back(item.id.clone());
					app.recall.pending_handoff = Some(item);
					render_handoff(app);
				}
			},
		}
	}
}

#[cfg(native)]
fn dismiss_handoff(app: &mut Tern) {
	app.recall.pending_handoff = None;
	render_handoff(app);
}

#[cfg(native)]
fn open_handoff(app: &mut Tern) {
	let Some(item) = app.recall.pending_handoff.take() else {
		return;
	};
	render_handoff(app);
	if let Some(url) = item.url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
		super::browser::open(app, url);
	}
	let mut draft = String::new();
	if let Some(prompt) = item.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
		draft.push_str(prompt);
	}
	let body = item.text.trim();
	if !body.is_empty() {
		if !draft.is_empty() {
			draft.push_str("\n\n");
		}
		if !item.title.trim().is_empty() {
			draft.push_str(item.title.trim());
			draft.push('\n');
		}
		draft.push_str(body);
	} else if draft.is_empty() && !item.title.trim().is_empty() {
		draft.push_str(item.title.trim());
	}
	if !draft.is_empty() {
		insert_into_composer_or_carly(app, &draft);
	}
}

#[cfg(native)]
fn render_handoff(app: &mut Tern) {
	let root = app.recall.handoff_root;
	if !app.ui.contains(root) {
		return;
	}
	let kids: Vec<NodeId> = app.ui.children(root).to_vec();
	for kid in kids {
		app.ui.remove(kid);
	}
	let Some(item) = app.recall.pending_handoff.clone() else {
		app.ui.set_attr(root, "hidden", true);
		return;
	};
	app.ui.remove_attr(root, "hidden");
	let title = if item.title.trim().is_empty() {
		String::from("Передано с телефона")
	} else {
		item.title.clone()
	};
	let preview = item
		.prompt
		.as_deref()
		.filter(|s| !s.trim().is_empty())
		.unwrap_or(&item.text)
		.trim()
		.to_owned();
	ui!(retain &mut app.ui, root =>
		<div class="ho-card">
			<div class="ho-head">
				<span class="rc-orb" aria-hidden="true"/>
				<span class="ho-eyebrow">"С телефона"</span>
				<button class="ho-close" type="button" aria-label="Закрыть"
					on:click={|doc, _| super::defer(doc, dismiss_handoff)}>"×"</button>
			</div>
			<div class="ho-title">{title}</div>
			if !preview.is_empty() {
				<div class="ho-body">{preview}</div>
			}
			<div class="ho-foot">
				<button class="rc-cta" type="button"
					on:click={|doc, _| super::defer(doc, open_handoff)}>
					"Открыть"
				</button>
			</div>
		</div>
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
}
