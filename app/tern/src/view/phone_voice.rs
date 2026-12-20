//! Unified mobile voice dictation controller (`DictationController`) backed by
//! host-side GigaAM (`POST /v1/stt` over Tern's QUIC tunnel).
//!
//! Shared across every mobile prompt surface:
//! - Live `omp` and `agy` chat composers (`Output::Voice` from `tern-surface`)
//! - New Agent sheet (`+ → Agent`)
//! - Carly editor
//!
//! Dictation NEVER auto-submits: recognized text is always inserted at the
//! target caret as an editable draft, scoped strictly to `(host, target,
//! request_id)` so switching tabs mid-transcription never corrupts another chat.

use std::time::Instant;

use stencil_kit::{ToastLevel, toast_level};
use stencil_ui::{NodeId, Tag, TimerId, css::{Length, Property}, ui};
use tern_icons::Icon;

use super::{
	Tern,
	companion::{self, Credentials, Endpoint, RewriteMode, RewriteResp, SttResp},
	phone,
	touch::{self, Haptic},
};
use crate::{
	session::hosts::{self, HostId},
	settings::RemoteLocalhost,
};

/// Stylesheet attached to the phone shell (`phone.rs`).
pub(super) const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/phone-voice.css");

const WAVE_BARS: usize = 24;
const TICK_MS: f64 = 65.0;

/// Where a dictation session should insert its recognized text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceTarget {
	/// A live `omp` or `agy` chat pane's native composer.
	Pane {
		/// Remote host owning `pane`.
		host: HostId,
		/// Target pane ID.
		pane: u64,
	},
	/// An explicit `<input>` / `<textarea>` node (New Agent sheet, Carly, etc.).
	Input {
		/// Remote host for companion STT.
		host: HostId,
		/// Target input node.
		node: NodeId,
	},
}

impl VoiceTarget {
	const fn host(self) -> HostId {
		match self {
			Self::Pane { host, .. } | Self::Input { host, .. } => host,
		}
	}
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Phase {
	#[default]
	Idle,
	Recording { paused: bool },
	Transcribing,
	SmartDraft {
		raw:           String,
		baseline_full: Option<String>,
		shown_at:      Instant,
		busy:          bool,
		suggestion:    Option<String>,
		error:         Option<String>,
	},
	Error(String),
}

enum VoiceReply {
	Stt {
		request_id: u64,
		target:     VoiceTarget,
		res:        Result<SttResp, String>,
	},
	Rewrite {
		request_id: u64,
		target:     VoiceTarget,
		res:        Result<RewriteResp, String>,
	},
}

/// Unified dictation state mounted on [`super::PhoneUi`].
pub struct DictationController {
	root:        NodeId,
	timer_node:  Option<NodeId>,
	bar_nodes:   Vec<NodeId>,
	phase:       Phase,
	target:      Option<VoiceTarget>,
	request_id:  u64,
	started_at:  Option<Instant>,
	elapsed_ms:  u64,
	wave:        [f32; WAVE_BARS],
	last_pcm:    Option<Vec<u8>>,
	rx:          Option<flume::Receiver<VoiceReply>>,
	tx:          Option<flume::Sender<VoiceReply>>,
	tick_timer:  Option<TimerId>,
}

impl Default for DictationController {
	fn default() -> Self {
		Self {
			root:       NodeId::default(),
			timer_node: None,
			bar_nodes:  Vec::new(),
			phase:      Phase::Idle,
			target:     None,
			request_id: 0,
			started_at: None,
			elapsed_ms: 0,
			wave:       [0.08; WAVE_BARS],
			last_pcm:   None,
			rx:         None,
			tx:         None,
			tick_timer: None,
		}
	}
}

/// Mounts the hidden `#tn-ph-voice` floating pill inside `#tn-ph-win`.
pub fn mount(app: &mut Tern, parent: NodeId) {
	let ui = &mut app.ui;
	let mut root = NodeId::default();
	ui!(retain ui, parent => <div ref={&mut root} id="tn-ph-voice" data-composer-part="voice" hidden/>);
	app.phone_ui.voice.root = root;
}

/// Whether the voice controller is currently active (recording, transcribing,
/// or showing an inline retry error).
pub fn active(app: &Tern) -> bool {
	!matches!(app.phone_ui.voice.phase, Phase::Idle)
}

/// Toggles inline GigaAM dictation for an `omp` / `agy` chat pane.
pub fn toggle_for_pane(app: &mut Tern, pane: u64) {
	let host = hosts::host_of(pane);
	toggle(app, VoiceTarget::Pane { host, pane });
}

/// Toggles inline GigaAM dictation targeting a `<textarea>` / `<input>` node.
pub fn toggle_for_input(app: &mut Tern, node: NodeId) {
	let host = app.session.current_host();
	toggle(app, VoiceTarget::Input { host, node });
}

/// Stops any active capture when the Android activity moves to the background.
pub fn on_background(app: &mut Tern) {
	if matches!(app.phone_ui.voice.phase, Phase::Recording { .. }) {
		cancel(app);
	}
}

fn toggle(app: &mut Tern, target: VoiceTarget) {
	if !phone::on(app) {
		return;
	}
	match app.phone_ui.voice.phase {
		Phase::Idle | Phase::Error(_) | Phase::SmartDraft { .. } => start(app, target),
		Phase::Recording { .. } => finish_and_transcribe(app),
		Phase::Transcribing => cancel(app),
	}
}

fn start(app: &mut Tern, target: VoiceTarget) {
	match platform_voice_start() {
		Ok(true) => {
			ensure_channel(app);
			let vc = &mut app.phone_ui.voice;
			vc.request_id = vc.request_id.wrapping_add(1);
			vc.target = Some(target);
			vc.phase = Phase::Recording { paused: false };
			vc.started_at = Some(Instant::now());
			vc.elapsed_ms = 0;
			vc.wave = [0.08; WAVE_BARS];
			vc.last_pcm = None;
			touch::haptic(app, Haptic::Light);
			render(app);
			schedule_tick(app);
		},
		Ok(false) => {
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				"Доступ к микрофону",
				"Разреши микрофон и нажми снова",
			);
		},
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Микрофон недоступен", &err);
		},
	}
}

fn toggle_pause(app: &mut Tern) {
	let Phase::Recording { paused } = app.phone_ui.voice.phase else {
		return;
	};
	if paused {
		platform_voice_resume();
		app.phone_ui.voice.started_at = Some(Instant::now());
		app.phone_ui.voice.phase = Phase::Recording { paused: false };
	} else {
		platform_voice_pause();
		if let Some(t0) = app.phone_ui.voice.started_at.take() {
			app.phone_ui.voice.elapsed_ms =
				app.phone_ui.voice.elapsed_ms.saturating_add(t0.elapsed().as_millis() as u64);
		}
		app.phone_ui.voice.phase = Phase::Recording { paused: true };
	}
	touch::haptic(app, Haptic::Selection);
	render(app);
}

/// Cancels recording or ignores an in-flight transcription cleanly.
pub fn cancel(app: &mut Tern) {
	if matches!(app.phone_ui.voice.phase, Phase::Recording { .. }) {
		platform_voice_cancel();
	}
	dismiss_silent(app);
	touch::haptic(app, Haptic::Light);
}

fn dismiss_silent(app: &mut Tern) {
	let vc = &mut app.phone_ui.voice;
	vc.request_id = vc.request_id.wrapping_add(1);
	vc.phase = Phase::Idle;
	vc.target = None;
	vc.started_at = None;
	vc.elapsed_ms = 0;
	vc.last_pcm = None;
	render(app);
}

fn finish_and_transcribe(app: &mut Tern) {
	if !matches!(app.phone_ui.voice.phase, Phase::Recording { .. }) {
		return;
	}
	let pcm = match platform_voice_stop() {
		Ok(bytes) => bytes,
		Err(err) => {
			app.phone_ui.voice.phase = Phase::Error(err);
			touch::haptic(app, Haptic::Error);
			render(app);
			return;
		},
	};
	if pcm.len() < 1600 {
		// Under ~50 ms of PCM16LE: treat as accidental tap and dismiss quietly.
		cancel(app);
		return;
	}
	app.phone_ui.voice.last_pcm = Some(pcm);
	dispatch_stt(app);
}

fn retry_transcribe(app: &mut Tern) {
	if app.phone_ui.voice.last_pcm.is_none() {
		cancel(app);
		return;
	}
	dispatch_stt(app);
}

fn dispatch_stt(app: &mut Tern) {
	let Some(target) = app.phone_ui.voice.target else {
		cancel(app);
		return;
	};
	let Some(pcm) = app.phone_ui.voice.last_pcm.clone() else {
		cancel(app);
		return;
	};
	let host = target.host();
	let endpoint = match resolve_endpoint(app, host) {
		Ok(ep) => ep,
		Err(err) => {
			app.phone_ui.voice.phase = Phase::Error(err);
			touch::haptic(app, Haptic::Error);
			render(app);
			return;
		},
	};
	let host_key = host_identity_key(app, host);
	let creds = Credentials::load_for(&host_key);
	if creds.bearer.is_empty() {
		app.phone_ui.voice.phase = Phase::Error(String::from("Нет токена Companion (Настройки)"));
		touch::haptic(app, Haptic::Error);
		render(app);
		return;
	}
	ensure_channel(app);
	let vc = &mut app.phone_ui.voice;
	vc.request_id = vc.request_id.wrapping_add(1);
	let request_id = vc.request_id;
	vc.phase = Phase::Transcribing;
	touch::haptic(app, Haptic::Selection);
	render(app);
	schedule_tick(app);

	let Some(tx) = app.phone_ui.voice.tx.clone() else {
		return;
	};
	let bearer = creds.bearer;
	let _ = stencil_thread::Builder::new("tern-voice-stt", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::transcribe_pcm16(&endpoint, &bearer, &pcm);
			let _ = tx.send(VoiceReply::Stt { request_id, target, res });
		},
	);
}

fn request_rewrite(app: &mut Tern, mode: RewriteMode) {
	let Some(target) = app.phone_ui.voice.target else {
		cancel(app);
		return;
	};
	let draft = current_target_text(app, target).or_else(|| {
		if let Phase::SmartDraft { raw, .. } = &app.phone_ui.voice.phase {
			Some(raw.clone())
		} else {
			None
		}
	});
	let Some(source_text) = draft.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()) else {
		cancel(app);
		return;
	};
	let host = target.host();
	let endpoint = match resolve_endpoint(app, host) {
		Ok(ep) => ep,
		Err(err) => {
			if let Phase::SmartDraft { error, busy, .. } = &mut app.phone_ui.voice.phase {
				*busy = false;
				*error = Some(err);
			}
			touch::haptic(app, Haptic::Error);
			render(app);
			return;
		},
	};
	let host_key = host_identity_key(app, host);
	let creds = Credentials::load_for(&host_key);
	if creds.bearer.is_empty() {
		if let Phase::SmartDraft { error, busy, .. } = &mut app.phone_ui.voice.phase {
			*busy = false;
			*error = Some(String::from("Нет токена Companion"));
		}
		touch::haptic(app, Haptic::Error);
		render(app);
		return;
	}
	ensure_channel(app);
	let vc = &mut app.phone_ui.voice;
	vc.request_id = vc.request_id.wrapping_add(1);
	let request_id = vc.request_id;
	if let Phase::SmartDraft { baseline_full, busy, suggestion, error, .. } = &mut vc.phase {
		*baseline_full = Some(source_text.clone());
		*busy = true;
		*suggestion = None;
		*error = None;
	}
	touch::haptic(app, Haptic::Light);
	render(app);
	schedule_tick(app);

	let Some(tx) = app.phone_ui.voice.tx.clone() else {
		return;
	};
	let bearer = creds.bearer;
	let _ = stencil_thread::Builder::new("tern-voice-rewrite", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::rewrite_prompt(&endpoint, &bearer, &source_text, mode);
			let _ = tx.send(VoiceReply::Rewrite { request_id, target, res });
		},
	);
}

fn apply_suggestion(app: &mut Tern) {
	let Some(target) = app.phone_ui.voice.target else {
		cancel(app);
		return;
	};
	let (baseline, suggestion) = match &app.phone_ui.voice.phase {
		Phase::SmartDraft { baseline_full, suggestion: Some(s), .. } => {
			(baseline_full.clone(), s.clone())
		},
		_ => {
			cancel(app);
			return;
		},
	};
	// Stale-draft safety: verify target is still focused and user did not
	// manually edit the draft into something unrelated while rewrite was in flight.
	if let Some(cur) = current_target_text(app, target) {
		let cur_trim = cur.trim();
		if let Some(ref base) = baseline
			&& !cur_trim.is_empty()
			&& cur_trim != base.trim()
		{
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				"Черновик уже изменился",
				"Не перезаписываю, чтобы не потерять правки",
			);
			cancel(app);
			return;
		}
	}
	let applied = match target {
		VoiceTarget::Pane { pane, .. } => {
			super::composer::replace_draft(app, pane, &format!("{suggestion} "))
		},
		VoiceTarget::Input { node, .. } => {
			if app.ui.contains(node) {
				app.ui.set_input_value(node, &suggestion);
				true
			} else {
				false
			}
		},
	};
	if applied {
		touch::haptic(app, Haptic::Success);
		super::menus::retype(app);
	} else {
		toast_level(
			&mut app.ui,
			ToastLevel::Info,
			"Не удалось применить",
			"Вкладка или поле ввода изменились",
		);
	}
	let vc = &mut app.phone_ui.voice;
	vc.request_id = vc.request_id.wrapping_add(1);
	vc.phase = Phase::Idle;
	vc.target = None;
	render(app);
}

fn current_target_text(app: &Tern, target: VoiceTarget) -> Option<String> {
	match target {
		VoiceTarget::Pane { pane, .. } => {
			if app.session.focus_id() != Some(pane) {
				return None;
			}
			super::composer::draft_text(app, pane)
		},
		VoiceTarget::Input { node, .. } => {
			app.ui.contains(node).then(|| app.ui.input_value(node).to_owned())
		},
	}
}

fn ensure_channel(app: &mut Tern) {
	if app.phone_ui.voice.tx.is_none() {
		let (tx, rx) = flume::unbounded();
		app.phone_ui.voice.tx = Some(tx);
		app.phone_ui.voice.rx = Some(rx);
	}
}

fn schedule_tick(app: &mut Tern) {
	if app.phone_ui.voice.tick_timer.is_some() || !active(app) {
		return;
	}
	let body = app.ui.body();
	let timer = app.ui.after_for(body, TICK_MS, |doc| {
		super::defer(doc, |app| {
			app.phone_ui.voice.tick_timer = None;
			tick(app);
			if active(app) {
				schedule_tick(app);
			}
		});
	});
	app.phone_ui.voice.tick_timer = Some(timer);
}

fn tick(app: &mut Tern) {
	let mut replies = Vec::new();
	if let Some(rx) = &app.phone_ui.voice.rx {
		while let Ok(r) = rx.try_recv() {
			replies.push(r);
		}
	}
	for reply in replies {
		handle_reply(app, reply);
	}
	if let Phase::SmartDraft { shown_at, busy, suggestion, .. } = &app.phone_ui.voice.phase {
		let Some(target) = app.phone_ui.voice.target else {
			cancel(app);
			return;
		};
		let pane_switched = matches!(target, VoiceTarget::Pane { pane, .. } if app.session.focus_id() != Some(pane));
		let draft_cleared = current_target_text(app, target).is_some_and(|t| t.trim().is_empty());
		let expired = !busy && suggestion.is_none() && shown_at.elapsed().as_secs() >= 7;
		if pane_switched || draft_cleared || expired {
			dismiss_silent(app);
			return;
		}
	}
	if matches!(app.phone_ui.voice.phase, Phase::Recording { paused: false }) {
		let level = platform_voice_rms().clamp(0.05, 1.0);
		let w = &mut app.phone_ui.voice.wave;
		w.copy_within(1.., 0);
		w[WAVE_BARS - 1] = level;
		update_live_recording(app);
	}
}

/// Updates only the timer text and waveform bar heights in place so the
/// buttons (`×`, `||`, `Готово`) are never torn down mid-tap.
fn update_live_recording(app: &mut Tern) {
	if let Some(t_node) = app.phone_ui.voice.timer_node
		&& app.ui.contains(t_node)
	{
		let secs = total_elapsed_secs(&app.phone_ui.voice);
		let timer = format!("{:02}:{:02}", secs / 60, secs % 60);
		app.ui.set_text(t_node, &timer);
	}
	let bars = app.phone_ui.voice.bar_nodes.clone();
	let samples = app.phone_ui.voice.wave;
	for (bar, level) in bars.into_iter().zip(samples) {
		if app.ui.contains(bar) {
			let h = (4.0 + level * 24.0).round();
			app.ui.style(bar).set(Property::Height, Length::Px(h));
		}
	}
}

fn handle_reply(app: &mut Tern, reply: VoiceReply) {
	match reply {
		VoiceReply::Stt { request_id, target, res } => {
			if request_id != app.phone_ui.voice.request_id {
				return;
			}
			match res {
				Ok(stt) => {
					let text = stt.text.trim().to_owned();
					app.phone_ui.voice.last_pcm = None;
					if stt.no_speech || text.is_empty() {
						app.phone_ui.voice.phase = Phase::Idle;
						app.phone_ui.voice.target = None;
						render(app);
						toast_level(
							&mut app.ui,
							ToastLevel::Info,
							"Речь не распознана",
							"Попробуй сказать ближе к микрофону",
						);
						return;
					}
					let delivered = deliver_text(app, target, &text);
					if delivered {
						let baseline = current_target_text(app, target);
						app.phone_ui.voice.target = Some(target);
						app.phone_ui.voice.phase = Phase::SmartDraft {
							raw:           text,
							baseline_full: baseline,
							shown_at:      Instant::now(),
							busy:          false,
							suggestion:    None,
							error:         None,
						};
						render(app);
						schedule_tick(app);
					} else {
						app.phone_ui.voice.phase = Phase::Idle;
						app.phone_ui.voice.target = None;
						render(app);
					}
				},
				Err(err) => {
					app.phone_ui.voice.phase = Phase::Error(err);
					touch::haptic(app, Haptic::Error);
					render(app);
				},
			}
		},
		VoiceReply::Rewrite { request_id, target, res } => {
			if request_id != app.phone_ui.voice.request_id || app.phone_ui.voice.target != Some(target) {
				return;
			}
			match res {
				Ok(rw) => {
					let clean = rw.text.trim().to_owned();
					if !rw.changed || clean.is_empty() {
						toast_level(&mut app.ui, ToastLevel::Info, "Текст уже чистый", "Правок не требуется");
						app.phone_ui.voice.phase = Phase::Idle;
						app.phone_ui.voice.target = None;
						render(app);
						return;
					}
					if let Phase::SmartDraft { busy, suggestion, error, .. } = &mut app.phone_ui.voice.phase {
						*busy = false;
						*suggestion = Some(clean);
						*error = None;
					}
					touch::haptic(app, Haptic::Selection);
					render(app);
				},
				Err(err) => {
					if let Phase::SmartDraft { busy, error, .. } = &mut app.phone_ui.voice.phase {
						*busy = false;
						*error = Some(err);
					}
					touch::haptic(app, Haptic::Error);
					render(app);
				},
			}
		},
	}
}

fn deliver_text(app: &mut Tern, target: VoiceTarget, text: &str) -> bool {
	match target {
		VoiceTarget::Pane { pane, .. } => {
			// Strict cross-pane guard: never drop dictation into another chat.
			if app.session.focus_id() != Some(pane) {
				toast_level(
					&mut app.ui,
					ToastLevel::Info,
					"Диктовка не вставлена",
					"Вкладка изменилась во время распознавания",
				);
				return false;
			}
			let inserted = super::composer::insert(app, &format!("{text} "));
			if inserted {
				touch::haptic(app, Haptic::Success);
				super::menus::retype(app);
			} else {
				// Fallback for non-native-edit composers: bracketed paste without Enter.
				app.paste_into(pane, &format!("{text} "), Vec::new());
				touch::haptic(app, Haptic::Success);
				super::menus::retype(app);
			}
			true
		},
		VoiceTarget::Input { node, .. } => {
			if !app.ui.contains(node) {
				return false;
			}
			let mut cur = app.ui.input_value(node).to_owned();
			if !cur.trim().is_empty() && !cur.ends_with([' ', '\n']) {
				cur.push(' ');
			}
			cur.push_str(text);
			app.ui.set_input_value(node, &cur);
			touch::haptic(app, Haptic::Success);
			true
		},
	}
}

fn total_elapsed_secs(vc: &DictationController) -> u64 {
	let live = vc
		.started_at
		.map_or(0, |t0| t0.elapsed().as_millis() as u64);
	vc.elapsed_ms.saturating_add(live) / 1000
}

fn render(app: &mut Tern) {
	let root = app.phone_ui.voice.root;
	if !app.ui.contains(root) {
		return;
	}
	let phase = app.phone_ui.voice.phase.clone();
	let is_idle = matches!(phase, Phase::Idle);
	let is_smart = matches!(phase, Phase::SmartDraft { .. });
	app.ui.set_attr(root, "hidden", is_idle);
	app.ui.toggle_class(root, "pv-smart", is_smart);
	app.phone_ui.voice.timer_node = None;
	app.phone_ui.voice.bar_nodes.clear();
	let kids: Vec<NodeId> = app.ui.children(root).to_vec();
	for kid in kids {
		app.ui.remove(kid);
	}
	if is_idle {
		return;
	}

	match phase {
		Phase::Idle => {},
		Phase::Recording { paused } => {
			let secs = total_elapsed_secs(&app.phone_ui.voice);
			let timer = format!("{:02}:{:02}", secs / 60, secs % 60);
			let samples = app.phone_ui.voice.wave;
			let mut wave_box = NodeId::default();
			let mut timer_el = NodeId::default();
			let pause_icon = if paused { Icon::Play } else { Icon::Pause };
			ui!(retain &mut app.ui, root =>
				<div class="pv-inner">
					<button class="pv-cancel tp-press" type="button" aria-label="Отменить запись"
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, cancel)}>"×"</button>
					<span class="pv-meta">
						<span class="pv-dot" class:paused={paused}/>
						<span ref={&mut timer_el} class="pv-time">{timer}</span>
					</span>
					<div ref={&mut wave_box} class="pv-wave"/>
					<button class="pv-pause tp-press" type="button" aria-label={if paused { "Продолжить" } else { "Пауза" }}
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, toggle_pause)}>
						<i:{pause_icon}/>
					</button>
					<button class="pv-done tp-press" type="button"
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, finish_and_transcribe)}>"Готово"</button>
				</div>
			);
			app.phone_ui.voice.timer_node = Some(timer_el);
			let mut bars = Vec::with_capacity(WAVE_BARS);
			for level in samples {
				let h = (4.0 + level * 24.0).round();
				let bar = app.ui.create(Tag::Span);
				app.ui.add_class(bar, "pv-bar");
				app.ui.append(wave_box, bar);
				app.ui.style(bar).set(Property::Height, Length::Px(h));
				bars.push(bar);
			}
			app.phone_ui.voice.bar_nodes = bars;
		},
		Phase::Transcribing => {
			ui!(retain &mut app.ui, root =>
				<div class="pv-inner">
					<button class="pv-cancel tp-press" type="button" aria-label="Отменить"
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, cancel)}>"×"</button>
					<span class="pv-status">"Распознаю (GigaAM)…"</span>
				</div>
			);
		},
		Phase::SmartDraft { busy, suggestion, error, .. } => {
			if busy {
				ui!(retain &mut app.ui, root =>
					<div class="pv-inner">
						<button class="pv-cancel tp-press" type="button" aria-label="Закрыть"
							on:pointerdown={|_, ev| ev.keep_focus()}
							on:click={|doc, _| super::defer(doc, cancel)}>"×"</button>
						<span class="pv-status">"✨ Улучшаю черновик…"</span>
					</div>
				);
			} else if let Some(preview) = suggestion {
				ui!(retain &mut app.ui, root =>
					<div class="pv-smart-box">
						<div class="pv-smart-preview">{preview}</div>
						<div class="pv-smart-acts">
							<button class="pv-chip tp-press" type="button"
								on:pointerdown={|_, ev| ev.keep_focus()}
								on:click={|doc, _| super::defer(doc, cancel)}>"Отменить"</button>
							<button class="pv-done tp-press" type="button"
								on:pointerdown={|_, ev| ev.keep_focus()}
								on:click={|doc, _| super::defer(doc, apply_suggestion)}>"Применить"</button>
						</div>
					</div>
				);
			} else {
				let err_msg = error.unwrap_or_default();
				let has_err = !err_msg.is_empty();
				ui!(retain &mut app.ui, root =>
					<div class="pv-inner">
						<button class="pv-cancel tp-press" type="button" aria-label="Скрыть"
							on:pointerdown={|_, ev| ev.keep_focus()}
							on:click={|doc, _| super::defer(doc, cancel)}>"×"</button>
						if has_err {
							<span class="pv-status err">{err_msg}</span>
						}
						<button class="pv-chip tp-press" type="button"
							on:pointerdown={|_, ev| ev.keep_focus()}
							on:click={|doc, _| super::defer(doc, |app| request_rewrite(app, RewriteMode::Fix))}>"✨ Поправить"</button>
						<button class="pv-chip tp-press" type="button"
							on:pointerdown={|_, ev| ev.keep_focus()}
							on:click={|doc, _| super::defer(doc, |app| request_rewrite(app, RewriteMode::Rephrase))}>"Короче"</button>
					</div>
				);
			}
		},
		Phase::Error(err) => {
			ui!(retain &mut app.ui, root =>
				<div class="pv-inner">
					<button class="pv-cancel tp-press" type="button" aria-label="Закрыть"
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, cancel)}>"×"</button>
					<span class="pv-status err">{err}</span>
					<button class="pv-done tp-press" type="button"
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, retry_transcribe)}>"Повторить"</button>
				</div>
			);
		},
	}
}

/// Stable host identity key used to isolate per-host companion credentials.
pub(super) fn host_identity_key(app: &Tern, host: HostId) -> String {
	app.session
		.host(host)
		.map(|h| h.name.clone())
		.unwrap_or_else(|| String::from("local"))
}

/// Resolves the QUIC [`Endpoint`] to `tern-companion` on `host`.
pub(super) fn resolve_endpoint(app: &Tern, host: HostId) -> Result<Endpoint, String> {
	if let Some(client) = app.session.files_client(host) {
		if let Some(proxy) = client.page_proxy(RemoteLocalhost::Host) {
			return Ok(Endpoint::Proxy(proxy));
		}
		return Err(String::from("Нет port forwarding на хосте"));
	}
	if cfg!(desktop) {
		return Ok(Endpoint::Direct);
	}
	Err(String::from("Нет подключения к ПК"))
}

// ── Android / non-Android hardware bridge shims ──────────────────────────────

#[cfg(target_os = "android")]
fn platform_voice_start() -> Result<bool, String> {
	use stencil_platform::android::device_bridge::{VoiceStart, voice_start};
	match voice_start()? {
		VoiceStart::Started => Ok(true),
		VoiceStart::PermissionRequested => Ok(false),
	}
}

#[cfg(not(target_os = "android"))]
fn platform_voice_start() -> Result<bool, String> {
	Err(String::from("Диктовка доступна только на Android"))
}

#[cfg(target_os = "android")]
fn platform_voice_stop() -> Result<Vec<u8>, String> {
	stencil_platform::android::device_bridge::voice_stop()
}

#[cfg(not(target_os = "android"))]
fn platform_voice_stop() -> Result<Vec<u8>, String> {
	Ok(Vec::new())
}

#[cfg(target_os = "android")]
fn platform_voice_cancel() {
	stencil_platform::android::device_bridge::voice_cancel();
}

#[cfg(not(target_os = "android"))]
fn platform_voice_cancel() {}

#[cfg(target_os = "android")]
fn platform_voice_pause() {
	stencil_platform::android::device_bridge::voice_pause();
}

#[cfg(not(target_os = "android"))]
fn platform_voice_pause() {}

#[cfg(target_os = "android")]
fn platform_voice_resume() {
	stencil_platform::android::device_bridge::voice_resume();
}

#[cfg(not(target_os = "android"))]
fn platform_voice_resume() {}

#[cfg(target_os = "android")]
fn platform_voice_rms() -> f32 {
	stencil_platform::android::device_bridge::voice_rms()
}

#[cfg(not(target_os = "android"))]
fn platform_voice_rms() -> f32 {
	0.0
}
