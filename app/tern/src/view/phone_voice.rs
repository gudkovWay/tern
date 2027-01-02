//! Unified mobile voice dictation controller (`DictationController`) backed by
//! host-side GigaAM (`POST /v1/stt` over Tern's QUIC tunnel) and, on Android,
//! the temporary `VoiceCaptureService` microphone foreground service + draggable
//! corner mascot pill when Tern is minimized to another app (e.g. Telegram).
//!
//! Shared across every mobile prompt surface:
//! - Live `omp` and `agy` chat composers (`Output::Voice` from `tern-surface`)
//! - New Agent sheet (`+ → Agent`)
//! - Carly editor
//!
//! Dictation NEVER auto-submits: recognized text is always inserted at the
//! target caret as an editable draft, scoped strictly to `(host, target,
//! instance, capture_id, request_id)` so switching tabs or backgrounding mid-
//! transcription never corrupts another chat.

use std::time::Instant;

use stencil_kit::{ToastLevel, toast_level};
use stencil_ui::{
	NodeId, Tag, TimerId,
	css::{Length, Property, Transform},
	top_layer::{InputTrap, KeyScope, LayerTier},
	ui,
};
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
pub(super) const SHEET: stencil_ui::Sheet =
	stencil_ui::sheet!("../../styles/phone-voice.css", effects);

const WAVE_BARS: usize = 20;
const TICK_MS: f64 = 60.0;
const DECODE_TICK_MS: f64 = 24.0;
const DECODE_DURATION_MS: f32 = 540.0;
const UNDO_DECODE_DURATION_MS: f32 = 300.0;
const UNDO_WINDOW_SECS: u64 = 12;
const SCRAMBLE_GLYPHS: &[char] = &['#', '0', '3', '=', '/', '+', ':', '€', '*'];

/// Where a dictation session should insert its recognized text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceTarget {
	/// A live `omp` or `agy` chat pane's native composer, pinned to its daemon
	/// lifecycle `instance` so a restarted pane never receives a stale draft.
	Pane {
		/// Remote host owning `pane`.
		host:     HostId,
		/// Target pane ID.
		pane:     u64,
		/// Observed pane lifecycle instance at dictation start.
		instance: u64,
	},
	/// An explicit `<input>` / `<textarea>` node (New Agent sheet, Carly, etc.).
	Input {
		/// Remote host for companion STT.
		host: HostId,
		/// Target input node.
		node: NodeId,
	},
	/// Even G2 notification voice reply / review confirmation (routed back into
	/// `g2` review, never inserted into a terminal pane or input node).
	G2Reply {
		/// Remote host for companion STT.
		host: HostId,
	},
}

impl VoiceTarget {
	const fn host(self) -> HostId {
		match self {
			Self::Pane { host, .. } | Self::Input { host, .. } | Self::G2Reply { host } => host,
		}
	}
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Phase {
	#[default]
	Idle,
	Starting,
	Recording {
		paused: bool,
	},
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum EnhanceState {
	#[default]
	Idle,
	Thinking {
		pane:       u64,
		instance:   u64,
		raw:        String,
		request_id: u64,
		epoch:      u64,
	},
	Decoding {
		pane:        u64,
		instance:    u64,
		from:        String,
		to:          String,
		started_at:  Instant,
		duration_ms: u32,
		frame:       u32,
		/// When `true`, settling transitions to `UndoReady` (forward enhance);
		/// when `false`, settling returns to `Idle` (undo restore).
		enable_undo: bool,
	},
	UndoReady {
		pane:       u64,
		instance:   u64,
		raw:        String,
		enhanced:   String,
		settled_at: Instant,
	},
}

#[derive(Clone, Debug)]
struct PendingFeedback {
	host:       HostId,
	pane:       Option<u64>,
	input:      Option<NodeId>,
	history_id: String,
}

enum VoiceReply {
	Stt {
		capture_id: u64,
		request_id: u64,
		epoch:      u64,
		target:     VoiceTarget,
		res:        Result<SttResp, String>,
	},
	Rewrite {
		request_id: u64,
		epoch:      u64,
		target:     VoiceTarget,
		res:        Result<RewriteResp, String>,
	},
	InlineEnhance {
		request_id: u64,
		epoch:      u64,
		pane:       u64,
		instance:   u64,
		res:        Result<RewriteResp, String>,
	},
}

/// Unified dictation state mounted on [`super::PhoneUi`].
pub struct DictationController {
	root:              NodeId,
	timer_node:        Option<NodeId>,
	bar_nodes:         Vec<NodeId>,
	aurora_node:       Option<NodeId>,
	aurora_lobes:      [Option<NodeId>; 3],
	aurora_rim:        Option<NodeId>,
	phase:             Phase,
	enhance:           EnhanceState,
	inline_voice_pane: Option<u64>,
	target:            Option<VoiceTarget>,
	capture_id:        u64,
	request_id:        u64,
	/// Monotonic epoch bumped on Esc, cancel, or new edit/request so stale
	/// in-flight STT/Enhance responses are silently dropped without clobbering
	/// user text.
	turn_epoch:        u64,
	pending_feedback:  Option<PendingFeedback>,
	started_at:        Option<Instant>,
	elapsed_ms:        u64,
	wave:              [f32; WAVE_BARS],
	smooth_level:      f32,
	aurora_phase:      f32,
	last_pcm:          Option<Vec<u8>>,
	pending_delivery:  Option<(VoiceTarget, String)>,
	backgrounded:      bool,
	rx:                Option<flume::Receiver<VoiceReply>>,
	tx:                Option<flume::Sender<VoiceReply>>,
	tick_timer:        Option<TimerId>,
}

impl Default for DictationController {
	fn default() -> Self {
		Self {
			root:              NodeId::default(),
			timer_node:        None,
			bar_nodes:         Vec::new(),
			aurora_node:       None,
			aurora_lobes:      [None; 3],
			aurora_rim:        None,
			phase:             Phase::Idle,
			enhance:           EnhanceState::Idle,
			inline_voice_pane: None,
			target:            None,
			capture_id:        0,
			request_id:        0,
			turn_epoch:        0,
			pending_feedback:  None,
			started_at:        None,
			elapsed_ms:        0,
			wave:              [0.08; WAVE_BARS],
			smooth_level:      0.0,
			aurora_phase:      0.0,
			last_pcm:          None,
			pending_delivery:  None,
			backgrounded:      false,
			rx:                None,
			tx:                None,
			tick_timer:        None,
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

/// Whether `pane`'s inline composer is currently visible on screen (focused and
/// not covered by a pushed file page, lightbox, or image annotator).
fn inline_host_visible(app: &Tern, pane: u64) -> bool {
	app.session.focus_id() == Some(pane)
		&& !super::lightbox::is_open(app)
		&& !super::annotate::is_open(app)
}

/// Keeps inline-composer vs floating `#tn-ph-voice` presentation in sync
/// whenever focus, pushed file pages, lightbox, or annotator visibility changes.
pub fn sync_visibility(app: &mut Tern) {
	let Some(VoiceTarget::Pane { pane, .. }) = app.phone_ui.voice.target else {
		return;
	};
	if matches!(app.phone_ui.voice.phase, Phase::Idle | Phase::SmartDraft { .. }) {
		return;
	}
	let want_inline = inline_host_visible(app, pane);
	let is_inline = app.phone_ui.voice.inline_voice_pane == Some(pane);
	if want_inline != is_inline {
		render(app);
	}
}

/// Returns to the chat pane currently owning the active voice recording (closing
/// any covering file pages, lightbox, or annotator over it).
fn jump_to_target_pane(app: &mut Tern) {
	let Some(VoiceTarget::Pane { pane, .. }) = app.phone_ui.voice.target else {
		return;
	};
	if super::annotate::is_open(app) {
		super::annotate::close(app);
	}
	if super::lightbox::is_open(app) {
		super::lightbox::close(app);
	}
	// If the currently focused pane is a pushed file page covering `pane`, pop
	// back down to `pane` cleanly; otherwise focus `pane` directly.
	if let Some(cur) = app.session.focus_id()
		&& cur != pane
	{
		let mut depth = 0usize;
		let mut at = cur;
		let mut found = false;
		while let Some(under) = app.session.covered(at) {
			depth += 1;
			if under == pane {
				found = true;
				break;
			}
			at = under;
		}
		if found {
			super::file::phone::phone_pop(app, cur, depth);
		} else {
			app.session.focus(pane);
		}
	}
	touch::haptic(app, Haptic::Selection);
	render(app);
}

/// Java callbacks can outlive the Activity and its DictationController.
fn next_capture_id() -> u64 {
	use std::sync::atomic::{AtomicU64, Ordering};
	static NEXT: AtomicU64 = AtomicU64::new(1);
	NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(target_os = "android")]
pub(super) fn dictation_capture(app: &Tern) -> Option<u64> {
	let voice = &app.phone_ui.voice;
	(!matches!(voice.phase, Phase::Idle) && !is_g2_reply_active(app)).then_some(voice.capture_id)
}

/// Whether the voice or inline prompt-enhancer controller needs periodic ticks.
pub fn active(app: &Tern) -> bool {
	!matches!(app.phone_ui.voice.phase, Phase::Idle)
		|| !matches!(app.phone_ui.voice.enhance, EnhanceState::Idle)
}

/// Toggles inline GigaAM dictation for an `omp` / `agy` chat pane.
pub fn toggle_for_pane(app: &mut Tern, pane: u64) {
	clear_inline_enhance(app);
	let host = hosts::host_of(pane);
	let instance = app.session.pane(pane).map_or(0, |p| p.instance);
	toggle(app, VoiceTarget::Pane { host, pane, instance });
}

/// Clears transient inline enhance state when the user submits a prompt
/// and fires best-effort passive feedback (`POST /v1/voice/feedback`) if a
/// prior STT/Enhance `historyId` is pending for the focused pane.
pub fn on_submit(app: &mut Tern) {
	if let Some(pane) = app.session.focus_id() {
		on_submit_pane(app, pane);
	} else {
		clear_inline_enhance(app);
	}
}

/// Called right before pane `pane` submits its prompt draft: dispatches
/// non-blocking `POST /v1/voice/feedback` when a voice/enhance `historyId`
/// exists for `pane`, then clears transient enhance UI state.
pub fn on_submit_pane(app: &mut Tern, pane: u64) {
	let final_text = super::composer::draft_text(app, pane)
		.map(|s| s.trim().to_owned())
		.filter(|s| !s.is_empty());
	if let Some(text) = final_text {
		flush_pending_feedback(app, Some(pane), None, &text);
	}
	clear_inline_enhance(app);
}

/// Called when an input node (such as Carly's field or New Agent prompt)
/// submits `final_text`: sends non-blocking passive feedback if a `historyId`
/// was recorded for that input.
pub fn on_submit_input(app: &mut Tern, node: NodeId, final_text: &str) {
	let trimmed = final_text.trim();
	if !trimmed.is_empty() {
		flush_pending_feedback(app, None, Some(node), trimmed);
	}
}

fn flush_pending_feedback(
	app: &mut Tern,
	pane: Option<u64>,
	input: Option<NodeId>,
	user_final: &str,
) {
	let matches = app.phone_ui.voice.pending_feedback.as_ref().is_some_and(|fb| {
		(pane.is_some() && fb.pane == pane) || (input.is_some() && fb.input == input)
	});
	if !matches {
		return;
	}
	let Some(fb) = app.phone_ui.voice.pending_feedback.take() else {
		return;
	};
	if fb.history_id.is_empty() {
		return;
	}
	let Ok(endpoint) = resolve_endpoint(app, fb.host) else {
		return;
	};
	let host_key = host_identity_key(app, fb.host);
	let creds = Credentials::load_for(&host_key);
	if creds.bearer.is_empty() {
		return;
	}
	let id = fb.history_id;
	let final_owned = user_final.to_owned();
	let bearer = creds.bearer;
	let _ = stencil_thread::Builder::new("tern-voice-feedback", stencil_thread::Qos::Background)
		.spawn(move || {
			let _ = companion::submit_voice_feedback(&endpoint, &bearer, &id, &final_owned);
		});
}

/// Bumps `turn_epoch` and cancels any in-flight Enhance or STT request on
/// `Esc` without wiping user text. Returns `true` if an in-flight request was
/// cancelled.
pub fn cancel_in_flight_on_escape(app: &mut Tern) -> bool {
	if matches!(app.phone_ui.voice.enhance, EnhanceState::Thinking { .. }) {
		app.phone_ui.voice.turn_epoch = app.phone_ui.voice.turn_epoch.wrapping_add(1);
		clear_inline_enhance(app);
		return true;
	}
	if matches!(
		app.phone_ui.voice.phase,
		Phase::Transcribing | Phase::SmartDraft { busy: true, .. }
	) {
		app.phone_ui.voice.turn_epoch = app.phone_ui.voice.turn_epoch.wrapping_add(1);
		dismiss_silent(app);
		return true;
	}
	false
}

/// Whether keyboard `Alt+E` prompt enhancement is currently applicable
/// (focused chat composer pane or open Carly input).
pub fn enhance_shortcut_available(app: &Tern) -> bool {
	if super::carly::is_open(app) {
		return true;
	}
	let Some(pane) = super::composer::focused_grid(app) else {
		return false;
	};
	super::composer::draft_text(app, pane).is_some()
		|| app
			.session
			.pane(pane)
			.is_some_and(|p| p.is_agent() || p.is_carly())
}

/// Keyboard `Alt+E` entrypoint ("пиши грязно → Alt+E → чисто"): enhances the
/// active chat composer draft or open Carly draft.
pub fn enhance_focused(app: &mut Tern) {
	if super::carly::is_open(app) {
		let input = app.carly.input(&app.ui);
		if app.ui.contains(input) {
			enhance_input(app, input);
			return;
		}
	}
	if let Some(pane) = super::composer::focused_grid(app) {
		toggle_enhance_for_pane(app, pane);
	}
}

/// Handles an inline voice control tap emitted from `[data-role='omp.composer.bar']`.
pub fn handle_inline_voice_action(
	app: &mut Tern,
	pane: u64,
	action: tern_surface::VoiceAction,
) {
	if app.phone_ui.voice.inline_voice_pane != Some(pane)
		&& !matches!(app.phone_ui.voice.target, Some(VoiceTarget::Pane { pane: p, .. }) if p == pane)
	{
		return;
	}
	match action {
		tern_surface::VoiceAction::Cancel => cancel(app),
		tern_surface::VoiceAction::TogglePause => toggle_pause(app),
		tern_surface::VoiceAction::Finish => finish_and_transcribe(app),
		tern_surface::VoiceAction::Retry => retry_transcribe(app),
	}
}

/// Toggles inline LLM prompt enhancement directly inside pane `pane`'s composer:
/// - Idle: captures current draft (typed or dictated), lights the composer with
///   VoiceGlow aurora + GPU `perimeter-gradient`, and runs `mode: "enhance"`.
/// - Thinking: cancels the in-flight request cleanly.
/// - Decoding: immediately finishes the OpenCode-Reloaded sweep in place.
/// - UndoReady: restores the original raw draft with a crisp reverse sweep.
pub fn toggle_enhance_for_pane(app: &mut Tern, pane: u64) {
	let instance = app.session.pane(pane).map_or(0, |p| p.instance);
	match app.phone_ui.voice.enhance.clone() {
		EnhanceState::Thinking { pane: p, .. } if p == pane => {
			clear_inline_enhance(app);
			touch::haptic(app, Haptic::Light);
			return;
		},
		EnhanceState::Decoding { pane: p, instance: inst, from, to, enable_undo, .. }
			if p == pane =>
		{
			if enable_undo {
				app.phone_ui.voice.enhance = EnhanceState::UndoReady {
					pane:       p,
					instance:   inst,
					raw:        from,
					enhanced:   to,
					settled_at: Instant::now(),
				};
				push_composer_enhance_fx(app, p, tern_surface::EnhanceFx::UndoReady);
			} else {
				clear_inline_enhance(app);
			}
			app.render();
			return;
		},
		EnhanceState::UndoReady { pane: p, instance: inst, raw, enhanced, .. }
			if p == pane && inst == instance =>
		{
			if super::composer::replace_draft(app, pane, &raw) {
				touch::haptic(app, Haptic::Light);
				super::menus::retype(app);
				start_inline_decode(app, pane, instance, enhanced, raw, false);
				return;
			}
			clear_inline_enhance(app);
		},
		_ => {
			clear_inline_enhance(app);
		},
	}

	let Some(source_text) = super::composer::draft_text(app, pane)
		.map(|s| s.trim().to_owned())
		.filter(|s| !s.is_empty())
	else {
		touch::haptic(app, Haptic::Error);
		toast_level(
			&mut app.ui,
			ToastLevel::Info,
			"Нечего улучшать",
			"Введи или надиктуй текст промпта",
		);
		return;
	};

	let host = hosts::host_of(pane);
	let endpoint = match resolve_endpoint(app, host) {
		Ok(ep) => ep,
		Err(err) => {
			touch::haptic(app, Haptic::Error);
			toast_level(&mut app.ui, ToastLevel::Info, "Улучшение недоступно", &err);
			return;
		},
	};
	let host_key = host_identity_key(app, host);
	let creds = Credentials::load_for(&host_key);
	if creds.bearer.is_empty() {
		touch::haptic(app, Haptic::Error);
		toast_level(
			&mut app.ui,
			ToastLevel::Info,
			"Нет токена Companion",
			"Привяжи телефон к хосту в настройках",
		);
		return;
	}

	ensure_channel(app);
	app.phone_ui.voice.request_id = app.phone_ui.voice.request_id.wrapping_add(1);
	app.phone_ui.voice.turn_epoch = app.phone_ui.voice.turn_epoch.wrapping_add(1);
	let request_id = app.phone_ui.voice.request_id;
	let epoch = app.phone_ui.voice.turn_epoch;
	app.phone_ui.voice.enhance = EnhanceState::Thinking {
		pane,
		instance,
		raw: source_text.clone(),
		request_id,
		epoch,
	};
	push_composer_enhance_fx(app, pane, tern_surface::EnhanceFx::Thinking);
	touch::haptic(app, Haptic::Light);
	app.render();
	schedule_tick(app);

	let Some(tx) = app.phone_ui.voice.tx.clone() else {
		return;
	};
	let wake = app.session.waker();
	let bearer = creds.bearer;
	let context = context_for_pane(app, pane, Some(&source_text));
	let _ = stencil_thread::Builder::new("tern-inline-enhance", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::rewrite_prompt(
				&endpoint,
				&bearer,
				&source_text,
				RewriteMode::Enhance,
				context.as_ref(),
			);
			let _ = tx.send(VoiceReply::InlineEnhance {
				request_id,
				epoch,
				pane,
				instance,
				res,
			});
			wake.wake();
		},
	);
}

/// Toggles inline GigaAM dictation targeting a `<textarea>` / `<input>` node.
pub fn toggle_for_input(app: &mut Tern, node: NodeId) {
	let host = app.session.current_host();
	toggle(app, VoiceTarget::Input { host, node });
}

/// A closing editor must not strand an active microphone or receive a
/// transcript after its replacement has opened.
pub(super) fn release_input(app: &mut Tern, input: NodeId) {
	if matches!(app.phone_ui.voice.target, Some(VoiceTarget::Input { node, .. }) if node == input) {
		cancel(app);
	}
}

/// Whether the voice controller is currently targeting input node `input`.
#[cfg_attr(not(test), allow(dead_code, reason = "used by native view tests"))]
pub(super) fn is_targeting_input(app: &Tern, input: NodeId) -> bool {
	matches!(app.phone_ui.voice.target, Some(VoiceTarget::Input { node, .. }) if node == input)
		&& !matches!(app.phone_ui.voice.phase, Phase::Idle)
}

/// Arms a synthetic active recording targeting `input` for unit tests verifying
/// `VoiceTarget::Input` cleanup on blur/detach.
#[cfg(test)]
pub(super) fn arm_input_recording_for_test(app: &mut Tern, input: NodeId) {
	let host = app.session.current_host();
	app.phone_ui.voice.target = Some(VoiceTarget::Input { host, node: input });
	app.phone_ui.voice.phase = Phase::Recording { paused: false };
}

/// Opens the SmartDraft sheet in `Enhance` mode for the current text of a
/// `<textarea>` / `<input>` node (such as the New Agent sheet prompt box).
pub fn enhance_input(app: &mut Tern, node: NodeId) {
	if !matches!(app.phone_ui.voice.phase, Phase::Idle | Phase::SmartDraft { .. } | Phase::Error(_)) {
		touch::haptic(app, Haptic::Error);
		toast_level(
			&mut app.ui,
			ToastLevel::Info,
			"Идёт диктовка",
			"Сначала заверши или отмени запись",
		);
		return;
	}
	let source_text = app.ui.input_value(node).trim().to_owned();
	if source_text.is_empty() {
		touch::haptic(app, Haptic::Error);
		toast_level(
			&mut app.ui,
			ToastLevel::Info,
			"Нечего улучшать",
			"Введи или надиктуй текст задачи",
		);
		return;
	}
	let host = app.session.current_host();
	app.phone_ui.voice.target = Some(VoiceTarget::Input { host, node });
	app.phone_ui.voice.phase = Phase::SmartDraft {
		raw:           source_text.clone(),
		baseline_full: Some(source_text),
		shown_at:      Instant::now(),
		busy:          false,
		suggestion:    None,
		error:         None,
	};
	request_rewrite(app, RewriteMode::Enhance);
}

fn harness_for_command(cmd: Option<&str>) -> Option<String> {
	let cmd = cmd?.trim();
	if cmd.is_empty() {
		return None;
	}
	let lower = cmd.to_ascii_lowercase();
	for known in ["agy", "omp", "claude", "carly"] {
		if lower.contains(known) {
			return Some(known.to_owned());
		}
	}
	let first = cmd.split_whitespace().next()?;
	std::path::Path::new(first)
		.file_name()
		.and_then(|s| s.to_str())
		.filter(|s| !s.is_empty())
		.map(|s| s.to_ascii_lowercase())
}

fn repo_from_path(app: &Tern, path: &std::path::Path) -> Option<String> {
	if let Some(id) = app.phone_ui.cockpit.repo_id_for_path(path) {
		return Some(id);
	}
	let raw = path.to_str()?;
	if let Some((parent, _)) = raw.split_once("/.worktrees/") {
		return std::path::Path::new(parent)
			.file_name()
			.and_then(|s| s.to_str())
			.filter(|s| !s.is_empty())
			.map(str::to_owned);
	}
	path.file_name()
		.and_then(|s| s.to_str())
		.filter(|s| !s.is_empty())
		.map(str::to_owned)
}

/// Reads the active git branch for `dir` directly from `.git/HEAD` (including
/// linked worktrees where `.git` is a `gitdir: ...` file) without spawning git.
pub(super) fn git_branch_for_dir(dir: &std::path::Path) -> Option<String> {
	let mut cur = dir;
	for _ in 0..16 {
		let dot_git = cur.join(".git");
		let head_path = if dot_git.is_dir() {
			Some(dot_git.join("HEAD"))
		} else if dot_git.is_file() {
			std::fs::read_to_string(&dot_git).ok().and_then(|raw| {
				let line = raw.lines().next()?.trim();
				let rel = line.strip_prefix("gitdir:")?.trim();
				let p = std::path::PathBuf::from(rel);
				let resolved = if p.is_absolute() { p } else { cur.join(p) };
				Some(resolved.join("HEAD"))
			})
		} else {
			None
		};
		if let Some(head) = head_path
			&& let Ok(content) = std::fs::read_to_string(head)
		{
			let line = content.lines().next().unwrap_or("").trim();
			if let Some(branch) = line.strip_prefix("ref: refs/heads/") {
				let branch = branch.trim();
				if !branch.is_empty() {
					return Some(branch.to_owned());
				}
			}
			if line.len() >= 7 && line.chars().all(|c| c.is_ascii_hexdigit()) {
				return Some(line[..7].to_owned());
			}
			return None;
		}
		cur = cur.parent()?;
	}
	None
}

fn clip_summary(raw: &str, max_chars: usize) -> Option<String> {
	let collapsed = raw
		.lines()
		.map(str::trim)
		.filter(|l| !l.is_empty())
		.collect::<Vec<_>>()
		.join(" | ");
	let trimmed = collapsed.trim();
	if trimmed.is_empty() {
		return None;
	}
	if trimmed.chars().count() <= max_chars {
		Some(trimmed.to_owned())
	} else {
		let mut out: String = trimmed.chars().take(max_chars).collect();
		out.push('…');
		Some(out)
	}
}

/// Collects a concise, privacy-safe summary of the active pane or selection
/// (for Point/Selection-to-Prompt and `? ` show-prefix mode).
fn recent_summary_for_pane(app: &Tern, pane_id: u64, draft: Option<&str>) -> Option<String> {
	let show_prefix = draft.is_some_and(|d| d.trim_start().starts_with("? "));
	let mut parts: Vec<String> = Vec::new();
	if show_prefix {
		parts.push(String::from("show_mode=true"));
	}
	// Active terminal selection in focused pane, if any.
	if let Some(sel) = app
		.session
		.pane(pane_id)
		.and_then(|p| p.term.as_ref())
		.and_then(|t| t.screen().selection_text())
		&& let Some(c) = clip_summary(&sel, 220)
	{
		parts.push(format!("selection: {c}"));
	}
	// Sibling visible file/git selection on the current tab (Point-to-Prompt).
	if parts.len() <= usize::from(show_prefix)
		&& let Some(tab) = app.session.tab()
	{
		for &pid in &tab.root.leaves() {
			if pid == pane_id {
				continue;
			}
			if let Some(snip) = super::file::send::snippet(app, pid)
				&& let Some(c) = clip_summary(&snip.text, 200)
			{
				let name = snip
					.file
					.path
					.file_name()
					.and_then(|s| s.to_str())
					.unwrap_or("file");
				parts.push(format!("{name}:{}-{}: {c}", snip.first, snip.last));
				break;
			}
		}
	}
	if let Some(pane) = app.session.pane(pane_id) {
		if let Some(title) = clip_summary(&pane.title, 80) {
			parts.push(format!("pane: {title}"));
		}
	}
	if parts.is_empty() {
		None
	} else {
		clip_summary(&parts.join(" · "), 320)
	}
}

fn default_rewrite_mode() -> Option<String> {
	if cfg!(desktop) {
		Some(String::from("code_prompt"))
	} else {
		None
	}
}

fn context_for_pane(
	app: &Tern,
	pane_id: u64,
	draft: Option<&str>,
) -> Option<companion::RewriteContext> {
	let pane = app.session.pane(pane_id)?;
	let cwd = pane
		.dir
		.path
		.to_str()
		.filter(|s| !s.is_empty())
		.map(str::to_owned);
	let pane_title = (!pane.title.is_empty()).then(|| pane.title.clone());
	let harness = if pane.is_carly() {
		Some(String::from("carly"))
	} else {
		harness_for_command(pane.agent.command.as_deref())
	};
	let repo = (!pane.dir.path.as_os_str().is_empty())
		.then(|| repo_from_path(app, &pane.dir.path))
		.flatten();
	let branch = (!pane.dir.path.as_os_str().is_empty())
		.then(|| git_branch_for_dir(&pane.dir.path))
		.flatten();
	let recent_summary = recent_summary_for_pane(app, pane_id, draft);
	Some(companion::RewriteContext {
		repo,
		cwd,
		branch,
		harness,
		pane_title,
		recent_summary,
		mode: default_rewrite_mode(),
		vanished_context: None,
	})
}

fn context_for_target(
	app: &Tern,
	target: VoiceTarget,
	draft: Option<&str>,
) -> Option<companion::RewriteContext> {
	match target {
		VoiceTarget::Pane { pane, .. } => context_for_pane(app, pane, draft),
		VoiceTarget::G2Reply { .. } => None,
		VoiceTarget::Input { node, .. } => {
			if let Some(mut ctx) = app.phone_ui.cockpit.voice_context(node) {
				if ctx.branch.is_none()
					&& let Some(cwd) = ctx.cwd.as_deref()
				{
					ctx.branch = git_branch_for_dir(std::path::Path::new(cwd));
				}
				if ctx.mode.is_none() {
					ctx.mode = default_rewrite_mode();
				}
				return Some(ctx);
			}
			if super::carly::is_input(app, node) {
				let focus_id = app.session.focus_id();
				let pane = focus_id.and_then(|id| app.session.pane(id));
				let cwd = pane
					.and_then(|p| p.dir.path.to_str())
					.filter(|s| !s.is_empty())
					.map(str::to_owned);
				let branch = pane
					.filter(|p| !p.dir.path.as_os_str().is_empty())
					.and_then(|p| git_branch_for_dir(&p.dir.path));
				let repo = pane
					.filter(|p| !p.dir.path.as_os_str().is_empty())
					.and_then(|p| repo_from_path(app, &p.dir.path));
				let recent_summary =
					focus_id.and_then(|id| recent_summary_for_pane(app, id, draft));
				return Some(companion::RewriteContext {
					repo,
					cwd,
					branch,
					harness: Some(String::from("carly")),
					pane_title: pane.map(|p| p.title.clone()).filter(|t| !t.is_empty()),
					recent_summary,
					mode: default_rewrite_mode(),
					vanished_context: None,
				});
			}
			app.session
				.focus_id()
				.and_then(|id| context_for_pane(app, id, draft))
		},
	}
}

/// Called when the Android activity moves to the background. Recording
/// continues uninterrupted under `VoiceCaptureService` (microphone FGS) with
/// the floating corner mascot pill when overlay permission is granted.
pub fn on_background(app: &mut Tern) {
	app.phone_ui.voice.backgrounded = true;
}

/// Called when the Android activity returns to the foreground. Re-syncs any
/// background state, flushes a queued transcript if the user returned to the
/// original target, and resumes the in-app waveform tick when still recording.
pub fn on_foreground(app: &mut Tern) {
	app.phone_ui.voice.backgrounded = false;
	poll(app);
	try_flush_pending_delivery(app);
	if matches!(app.phone_ui.voice.phase, Phase::Recording { .. }) {
		#[cfg(target_os = "android")]
		{
			let paused = stencil_platform::android::device_bridge::dictation_is_paused();
			app.phone_ui.voice.phase = Phase::Recording { paused };
			app.phone_ui.voice.elapsed_ms =
				stencil_platform::android::device_bridge::dictation_elapsed_ms();
			app.phone_ui.voice.started_at = (!paused).then(Instant::now);
		}
		render(app);
		schedule_tick(app);
	}
}

/// Fail-closed lock handler: immediately cancels any active capture, invalidates
/// in-flight STT/rewrite requests, and clears pending PCM and draft buffers.
pub fn on_lock(app: &mut Tern) {
	let capture_id = app.phone_ui.voice.capture_id;
	if capture_id != 0 {
		platform_dictation_cancel(capture_id);
	}
	app.phone_ui.voice.pending_delivery = None;
	clear_inline_enhance(app);
	dismiss_silent(app);
}

/// Drains JNI events from `VoiceCaptureService` and completed background STT /
/// rewrite replies. Called from both `Doc::refresh()` (runs while Tern is in
/// the background over Telegram!) and `Doc::tick()`.
pub fn poll(app: &mut Tern) {
	#[cfg(target_os = "android")]
	drain_android_events(app);

	let mut replies = Vec::new();
	if let Some(rx) = &app.phone_ui.voice.rx {
		while let Ok(r) = rx.try_recv() {
			replies.push(r);
		}
	}
	for reply in replies {
		handle_reply(app, reply);
	}
}

#[cfg(target_os = "android")]
fn drain_android_events(app: &mut Tern) {
	use stencil_platform::android::device_bridge::{DictationEventKind, take_dictation_events};

	let events = take_dictation_events();
	for ev in events {
		if ev.capture_id != app.phone_ui.voice.capture_id {
			continue;
		}
		match ev.kind {
			DictationEventKind::Started => {
				if matches!(app.phone_ui.voice.phase, Phase::Starting) {
					app.phone_ui.voice.phase = Phase::Recording { paused: false };
					app.phone_ui.voice.started_at = Some(Instant::now());
					app.phone_ui.voice.elapsed_ms = 0;
					app.phone_ui.voice.wave = [0.08; WAVE_BARS];
					app.phone_ui.voice.smooth_level = 0.14;
					app.phone_ui.voice.aurora_phase = 0.0;
					touch::haptic(app, Haptic::Light);
					render(app);
					schedule_tick(app);
				}
			},
			DictationEventKind::Paused => {
				if matches!(app.phone_ui.voice.phase, Phase::Recording { .. }) {
					app.phone_ui.voice.elapsed_ms =
						stencil_platform::android::device_bridge::dictation_elapsed_ms();
					app.phone_ui.voice.started_at = None;
					app.phone_ui.voice.phase = Phase::Recording { paused: true };
					render(app);
				}
			},
			DictationEventKind::Resumed => {
				if matches!(app.phone_ui.voice.phase, Phase::Recording { .. }) {
					app.phone_ui.voice.elapsed_ms =
						stencil_platform::android::device_bridge::dictation_elapsed_ms();
					app.phone_ui.voice.started_at = Some(Instant::now());
					app.phone_ui.voice.phase = Phase::Recording { paused: false };
					render(app);
					schedule_tick(app);
				}
			},
			DictationEventKind::Finished => {
				if !matches!(app.phone_ui.voice.phase, Phase::Starting | Phase::Recording { .. }) {
					continue;
				}
				if ev.pcm.len() < 1600 {
					// Under ~50 ms of PCM16LE: treat as accidental tap and dismiss quietly.
					let was_g2 =
						matches!(app.phone_ui.voice.target, Some(VoiceTarget::G2Reply { .. }));
					platform_dictation_status(ev.capture_id, OverlayStatus::Clear, "");
					dismiss_silent(app);
					if was_g2 {
						super::g2::on_reply_stt(app, Ok(String::new()));
					}
					continue;
				}
				app.phone_ui.voice.last_pcm = Some(ev.pcm);
				dispatch_stt(app);
			},
			DictationEventKind::Cancelled => {
				if matches!(app.phone_ui.voice.phase, Phase::Starting | Phase::Recording { .. }) {
					let was_g2 =
						matches!(app.phone_ui.voice.target, Some(VoiceTarget::G2Reply { .. }));
					dismiss_silent(app);
					if was_g2 {
						super::g2::on_reply_stt(app, Err(String::from("Диктовка отменена")));
					}
				}
			},
			DictationEventKind::Failed => {
				let msg = if ev.message.is_empty() {
					String::from("Микрофон недоступен")
				} else {
					ev.message
				};
				let was_g2 =
					matches!(app.phone_ui.voice.target, Some(VoiceTarget::G2Reply { .. }));
				if was_g2 {
					dismiss_silent(app);
					super::g2::on_reply_stt(app, Err(msg));
					continue;
				}
				if matches!(app.phone_ui.voice.phase, Phase::Starting) {
					dismiss_silent(app);
					toast_level(&mut app.ui, ToastLevel::Error, "Микрофон недоступен", &msg);
				} else {
					app.phone_ui.voice.phase = Phase::Error(msg);
					touch::haptic(app, Haptic::Error);
					render(app);
				}
			},
		}
	}
}

fn toggle(app: &mut Tern, target: VoiceTarget) {
	if !phone::on(app) {
		return;
	}
	match app.phone_ui.voice.phase {
		Phase::Idle | Phase::Error(_) | Phase::SmartDraft { .. } => start(app, target),
		Phase::Starting => cancel(app),
		Phase::Recording { .. } => finish_and_transcribe(app),
		Phase::Transcribing => cancel(app),
	}
}

/// Submits raw 16 kHz mono PCM16LE audio captured from the Even G2 glasses mic
/// (`POST /audio`) directly into the host GigaAM STT pipeline, routing the
/// transcript back through `super::g2::on_reply_stt`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn transcribe_g2_pcm(
	app: &mut Tern,
	host: HostId,
	mut pcm_16k: Vec<u8>,
) -> Result<(), String> {
	if pcm_16k.len() < 1600 {
		pcm_16k.fill(0);
		return Err(String::from("Запись слишком короткая"));
	}
	if matches!(
		app.phone_ui.voice.phase,
		Phase::Starting | Phase::Recording { .. } | Phase::Transcribing
	) {
		pcm_16k.fill(0);
		return Err("Диктовка уже активна".into());
	}
	ensure_channel(app);
	let next_capture = next_capture_id();
	let vc = &mut app.phone_ui.voice;
	vc.capture_id = next_capture;
	vc.request_id = vc.request_id.wrapping_add(1);
	vc.turn_epoch = vc.turn_epoch.wrapping_add(1);
	vc.target = Some(VoiceTarget::G2Reply { host });
	vc.phase = Phase::Transcribing;
	vc.started_at = None;
	vc.elapsed_ms = 0;
	vc.last_pcm = Some(pcm_16k);
	vc.pending_delivery = None;
	dispatch_stt(app);
	Ok(())
}

/// Starts voice dictation routed back into Even G2's notification reply review.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn start_g2_reply(app: &mut Tern, host: HostId, chat: &str) -> Result<(), String> {
	if matches!(
		app.phone_ui.voice.phase,
		Phase::Starting | Phase::Recording { .. } | Phase::Transcribing
	) {
		return Err("Диктовка уже активна".into());
	}
	let next_capture = next_capture_id();
	let badge = if chat.trim().is_empty() {
		String::from("G2 Ответ")
	} else {
		format!("G2 · {}", chat.trim().chars().take(18).collect::<String>())
	};
	match platform_dictation_start(next_capture, &badge) {
		Ok(true) => {
			ensure_channel(app);
			let vc = &mut app.phone_ui.voice;
			vc.capture_id = next_capture;
			vc.request_id = vc.request_id.wrapping_add(1);
			vc.turn_epoch = vc.turn_epoch.wrapping_add(1);
			vc.target = Some(VoiceTarget::G2Reply { host });
			vc.phase = Phase::Starting;
			vc.started_at = None;
			vc.elapsed_ms = 0;
			vc.wave = [0.08; WAVE_BARS];
			vc.smooth_level = 0.0;
			vc.aurora_phase = 0.0;
			vc.last_pcm = None;
			vc.pending_delivery = None;
			schedule_tick(app);
			Ok(())
		},
		Ok(false) => Err(String::from("Нужен доступ к микрофону")),
		Err(err) => Err(err),
	}
}

/// Finishes an active Even G2 voice reply capture and triggers STT.
///
/// Returns `true` when an asynchronous STT callback will arrive later, or
/// `false` if capture was cancelled early (e.g. still `Starting`, or no active
/// `G2Reply` capture) so the caller can immediately unwind its `Transcribing`
/// state without re-entering `g2::update()`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn finish_g2_reply(app: &mut Tern) -> bool {
	if !matches!(app.phone_ui.voice.target, Some(VoiceTarget::G2Reply { .. })) {
		return false;
	}
	match app.phone_ui.voice.phase {
		Phase::Recording { .. } => {
			finish_and_transcribe(app);
			true
		},
		Phase::Transcribing => true,
		Phase::Starting => {
			cancel(app);
			false
		},
		_ => false,
	}
}

/// Cancels an active Even G2 voice reply capture or in-flight STT.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn cancel_g2_reply(app: &mut Tern) {
	if matches!(app.phone_ui.voice.target, Some(VoiceTarget::G2Reply { .. })) {
		cancel(app);
	}
}

/// Whether the dictation controller is currently running an Even G2 reply turn.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn is_g2_reply_active(app: &Tern) -> bool {
	matches!(app.phone_ui.voice.target, Some(VoiceTarget::G2Reply { .. }))
		&& !matches!(app.phone_ui.voice.phase, Phase::Idle)
}

/// The lens reports the owner of the current capture, never the pane
/// that happened to gain focus afterwards. PCM time comes from Android.
#[cfg(target_os = "android")]
pub(super) fn lens_status(app: &Tern) -> Option<(u64, String, &'static str)> {
	let voice = &app.phone_ui.voice;
	let status = match voice.phase {
		Phase::Starting => "Подключение…",
		Phase::Recording { .. } => "Запись",
		Phase::Transcribing => "Распознаю речь",
		Phase::SmartDraft { .. } => "Черновик готов",
		Phase::Error(_) => "Ошибка записи",
		Phase::Idle => return None,
	};
	let target = voice.target?;
	let badge = match target {
		VoiceTarget::Pane { pane, instance, .. } if pane_matches(app, pane, instance) => {
			super::inbox::label(&app.session, pane).unwrap_or_else(|| target_badge(app, target))
		},
		VoiceTarget::Input { node, .. } if super::carly::is_input(app, node) => "Carly".into(),
		_ => target_badge(app, target),
	};
	Some((voice.capture_id, badge, status))
}

fn target_badge(app: &Tern, target: VoiceTarget) -> String {
	match target {
		VoiceTarget::Pane { pane, .. } => {
			if let Some(p) = app.session.pane(pane) {
				if let Some(cmd) = p.agent.command.as_deref() {
					let lower = cmd.to_ascii_lowercase();
					if lower.contains("omp") {
						return String::from("OMP");
					}
					if lower.contains("agy") || lower.contains("antigravity") {
						return String::from("AGY");
					}
					if lower.contains("claude") {
						return String::from("Claude");
					}
					if lower.contains("codex") {
						return String::from("Codex");
					}
				}
			}
			String::from("Чат")
		},
		VoiceTarget::Input { node, .. } if app.phone_ui.cockpit.is_prompt(node) => {
			String::from("Новый агент")
		},
		VoiceTarget::Input { .. } => String::from("Поле"),
		VoiceTarget::G2Reply { .. } => String::from("G2 Ответ"),
	}
}

fn start(app: &mut Tern, target: VoiceTarget) {
	#[cfg(target_os = "android")]
	if super::g2::device_audio_busy(app) {
		toast_level(&mut app.ui, ToastLevel::Info, "Микрофон занят", "Завершите звонок или запись G2");
		return;
	}
	let next_capture = next_capture_id();
	let badge = target_badge(app, target);
	match platform_dictation_start(next_capture, &badge) {
		Ok(true) => {
			ensure_channel(app);
			let vc = &mut app.phone_ui.voice;
			vc.capture_id = next_capture;
			vc.request_id = vc.request_id.wrapping_add(1);
			vc.turn_epoch = vc.turn_epoch.wrapping_add(1);
			vc.target = Some(target);
			vc.phase = Phase::Starting;
			vc.started_at = None;
			vc.elapsed_ms = 0;
			vc.wave = [0.08; WAVE_BARS];
			vc.smooth_level = 0.0;
			vc.aurora_phase = 0.0;
			vc.last_pcm = None;
			vc.pending_delivery = None;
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
	let capture_id = app.phone_ui.voice.capture_id;
	if paused {
		platform_dictation_resume(capture_id);
		app.phone_ui.voice.started_at = Some(Instant::now());
		app.phone_ui.voice.phase = Phase::Recording { paused: false };
	} else {
		platform_dictation_pause(capture_id);
		if let Some(t0) = app.phone_ui.voice.started_at.take() {
			app.phone_ui.voice.elapsed_ms = app
				.phone_ui
				.voice
				.elapsed_ms
				.saturating_add(t0.elapsed().as_millis() as u64);
		}
		app.phone_ui.voice.phase = Phase::Recording { paused: true };
	}
	touch::haptic(app, Haptic::Selection);
	render(app);
}

/// Cancels recording or ignores an in-flight transcription cleanly.
pub fn cancel(app: &mut Tern) {
	let capture_id = app.phone_ui.voice.capture_id;
	if matches!(app.phone_ui.voice.phase, Phase::Starting | Phase::Recording { .. }) {
		platform_dictation_cancel(capture_id);
	} else if capture_id != 0 {
		platform_dictation_status(capture_id, OverlayStatus::Clear, "");
	}
	app.phone_ui.voice.pending_delivery = None;
	dismiss_silent(app);
	touch::haptic(app, Haptic::Light);
}

fn dismiss_silent(app: &mut Tern) {
	let vc = &mut app.phone_ui.voice;
	vc.request_id = vc.request_id.wrapping_add(1);
	vc.turn_epoch = vc.turn_epoch.wrapping_add(1);
	vc.phase = Phase::Idle;
	vc.target = None;
	vc.started_at = None;
	vc.elapsed_ms = 0;
	if let Some(mut pcm) = vc.last_pcm.take() {
		pcm.fill(0);
	}
	render(app);
}

fn finish_and_transcribe(app: &mut Tern) {
	if !matches!(app.phone_ui.voice.phase, Phase::Recording { .. }) {
		return;
	}
	let capture_id = app.phone_ui.voice.capture_id;
	platform_dictation_finish(capture_id);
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
	let capture_id = app.phone_ui.voice.capture_id;
	let host = target.host();
	let endpoint = match resolve_endpoint(app, host) {
		Ok(ep) => ep,
		Err(err) => {
			platform_dictation_status(capture_id, OverlayStatus::Error, &err);
			if matches!(target, VoiceTarget::G2Reply { .. }) {
				dismiss_silent(app);
				super::g2::on_reply_stt(app, Err(err));
				return;
			}
			app.phone_ui.voice.phase = Phase::Error(err);
			touch::haptic(app, Haptic::Error);
			render(app);
			return;
		},
	};
	let host_key = host_identity_key(app, host);
	let creds = Credentials::load_for(&host_key);
	if creds.bearer.is_empty() {
		let msg = String::from("Нет токена Companion (Настройки)");
		platform_dictation_status(capture_id, OverlayStatus::Error, "Нет токена");
		if matches!(target, VoiceTarget::G2Reply { .. }) {
			dismiss_silent(app);
			super::g2::on_reply_stt(app, Err(msg));
			return;
		}
		app.phone_ui.voice.phase = Phase::Error(msg);
		touch::haptic(app, Haptic::Error);
		render(app);
		return;
	}
	ensure_channel(app);
	let repo_hint = context_for_target(app, target, None).and_then(|c| c.repo);
	let vc = &mut app.phone_ui.voice;
	vc.request_id = vc.request_id.wrapping_add(1);
	vc.turn_epoch = vc.turn_epoch.wrapping_add(1);
	let request_id = vc.request_id;
	let epoch = vc.turn_epoch;
	vc.phase = Phase::Transcribing;
	platform_dictation_status(capture_id, OverlayStatus::Transcribing, "Распознаю…");
	touch::haptic(app, Haptic::Selection);
	render(app);
	schedule_tick(app);

	let Some(tx) = app.phone_ui.voice.tx.clone() else {
		return;
	};
	let wake = app.session.waker();
	let bearer = creds.bearer;
	let _ = stencil_thread::Builder::new("tern-voice-stt", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::transcribe_pcm16_opts(
				&endpoint,
				&bearer,
				&pcm,
				repo_hint.as_deref(),
				Some(epoch),
			);
			let _ = tx.send(VoiceReply::Stt { capture_id, request_id, epoch, target, res });
			wake.wake();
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
	vc.turn_epoch = vc.turn_epoch.wrapping_add(1);
	let request_id = vc.request_id;
	let epoch = vc.turn_epoch;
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
	let wake = app.session.waker();
	let bearer = creds.bearer;
	let context = context_for_target(app, target, Some(&source_text));
	let _ = stencil_thread::Builder::new("tern-voice-rewrite", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::rewrite_prompt(
				&endpoint,
				&bearer,
				&source_text,
				mode,
				context.as_ref(),
			);
			let _ = tx.send(VoiceReply::Rewrite { request_id, epoch, target, res });
			wake.wake();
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
		VoiceTarget::Pane { pane, instance, .. } => {
			pane_matches(app, pane, instance)
				&& super::composer::replace_draft(app, pane, &format!("{suggestion} "))
		},
		VoiceTarget::Input { node, .. } => {
			if app.ui.contains(node) {
				app.ui.set_input_value(node, &suggestion);
				true
			} else {
				false
			}
		},
		VoiceTarget::G2Reply { .. } => false,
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

fn pane_matches(app: &Tern, pane: u64, instance: u64) -> bool {
	app.session
		.pane(pane)
		.is_some_and(|p| p.exited.is_none() && p.term.is_some() && p.instance == instance)
}

fn current_target_text(app: &Tern, target: VoiceTarget) -> Option<String> {
	match target {
		VoiceTarget::Pane { pane, instance, .. } => {
			if app.session.focus_id() != Some(pane) || !pane_matches(app, pane, instance) {
				return None;
			}
			super::composer::draft_text(app, pane)
		},
		VoiceTarget::Input { node, .. } => {
			app.ui.contains(node).then(|| app.ui.input_value(node).to_owned())
		},
		VoiceTarget::G2Reply { .. } => None,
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
	let interval = if matches!(app.phone_ui.voice.enhance, EnhanceState::Decoding { .. }) {
		DECODE_TICK_MS
	} else {
		TICK_MS
	};
	let body = app.ui.body();
	let timer = app.ui.after_for(body, interval, |doc| {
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

fn push_composer_enhance_fx(app: &mut Tern, pane: u64, fx: tern_surface::EnhanceFx<'_>) {
	let Tern { ui, session, stage, .. } = app;
	let Some(term) = session.pane(pane).and_then(|p| p.term.as_ref()) else {
		return;
	};
	if let Some(view) = stage.surfaces_only_mut(pane).and_then(|v| v.live_mut(term)) {
		view.set_enhance_fx(ui, fx);
	}
}

fn push_composer_voice_fx(app: &mut Tern, pane: u64, fx: tern_surface::VoiceFx<'_>) {
	let Tern { ui, session, stage, .. } = app;
	let Some(term) = session.pane(pane).and_then(|p| p.term.as_ref()) else {
		return;
	};
	if let Some(view) = stage.surfaces_only_mut(pane).and_then(|v| v.live_mut(term)) {
		view.set_voice_fx(ui, fx);
	}
}

fn clear_inline_enhance(app: &mut Tern) {
	let prev = std::mem::take(&mut app.phone_ui.voice.enhance);
	let pane = match prev {
		EnhanceState::Idle => None,
		EnhanceState::Thinking { pane, .. }
		| EnhanceState::Decoding { pane, .. }
		| EnhanceState::UndoReady { pane, .. } => {
			app.phone_ui.voice.turn_epoch = app.phone_ui.voice.turn_epoch.wrapping_add(1);
			Some(pane)
		},
	};
	if let Some(pane) = pane {
		push_composer_enhance_fx(app, pane, tern_surface::EnhanceFx::Idle);
		app.render();
	}
}

fn start_inline_decode(
	app: &mut Tern,
	pane: u64,
	instance: u64,
	from: String,
	to: String,
	enable_undo: bool,
) {
	let duration_ms = if enable_undo {
		DECODE_DURATION_MS as u32
	} else {
		UNDO_DECODE_DURATION_MS as u32
	};
	let (done, wave, raw) = decode_sweep_frame(&from, &to, 0.0, 0);
	push_composer_enhance_fx(
		app,
		pane,
		tern_surface::EnhanceFx::Decoding { done: &done, wave: &wave, raw: &raw },
	);
	app.phone_ui.voice.enhance = EnhanceState::Decoding {
		pane,
		instance,
		from,
		to,
		started_at: Instant::now(),
		duration_ms,
		frame: 0,
		enable_undo,
	};
	// Restart timer at fast 24ms decode cadence.
	if let Some(tid) = app.phone_ui.voice.tick_timer.take() {
		let body = app.ui.body();
		app.ui.cancel_timer_for(body, tid);
	}
	app.render();
	schedule_tick(app);
}

/// Computes one frame of the OpenCode-Reloaded character-sweep transform from
/// `from` to `to` at normalized progress `progress` (`0.0..=1.0`), preserving
/// newlines so multi-line prompts never jitter vertically.
fn decode_sweep_frame(from: &str, to: &str, progress: f32, frame: u32) -> (String, String, String) {
	let eased = 1.0 - (1.0 - progress.clamp(0.0, 1.0)).powf(2.2);
	let to_chars: Vec<char> = to.chars().collect();
	let from_chars: Vec<char> = from.chars().collect();
	let total = to_chars.len();
	let done_n = ((total as f32) * eased).round() as usize;
	let done_n = done_n.min(total);
	let wave_width = 5usize.min(total.saturating_sub(done_n));

	let done: String = to_chars[..done_n].iter().collect();
	let mut wave = String::with_capacity(wave_width * 4);
	for (i, &ch) in to_chars[done_n..done_n + wave_width].iter().enumerate() {
		if ch == '\n' || ch.is_whitespace() {
			wave.push(ch);
		} else {
			let idx = ((frame as usize).wrapping_mul(3) + done_n + i * 7) % SCRAMBLE_GLYPHS.len();
			wave.push(SCRAMBLE_GLYPHS[idx]);
		}
	}
	let raw_start = ((from_chars.len() as f32) * eased).round() as usize;
	let raw_start = raw_start.min(from_chars.len());
	let raw: String = from_chars[raw_start..].iter().collect();
	(done, wave, raw)
}

fn tick_inline_enhance(app: &mut Tern) {
	match app.phone_ui.voice.enhance.clone() {
		EnhanceState::Idle => {},
		EnhanceState::Thinking { pane, instance, .. } => {
			if app.session.focus_id() != Some(pane) || !pane_matches(app, pane, instance) {
				clear_inline_enhance(app);
			}
		},
		EnhanceState::Decoding { pane, instance, from, to, started_at, duration_ms, frame, enable_undo } => {
			if app.session.focus_id() != Some(pane) || !pane_matches(app, pane, instance) {
				clear_inline_enhance(app);
				return;
			}
			let elapsed = started_at.elapsed().as_millis() as f32;
			let progress = (elapsed / (duration_ms.max(1) as f32)).min(1.0);
			if progress >= 1.0 {
				if enable_undo {
					app.phone_ui.voice.enhance = EnhanceState::UndoReady {
						pane,
						instance,
						raw: from,
						enhanced: to,
						settled_at: Instant::now(),
					};
					push_composer_enhance_fx(app, pane, tern_surface::EnhanceFx::UndoReady);
					touch::haptic(app, Haptic::Success);
				} else {
					clear_inline_enhance(app);
				}
				app.render();
				return;
			}
			let next_frame = frame.wrapping_add(1);
			let (done, wave, raw) = decode_sweep_frame(&from, &to, progress, next_frame);
			if let EnhanceState::Decoding { frame: f, .. } = &mut app.phone_ui.voice.enhance {
				*f = next_frame;
			}
			push_composer_enhance_fx(
				app,
				pane,
				tern_surface::EnhanceFx::Decoding { done: &done, wave: &wave, raw: &raw },
			);
			app.render();
		},
		EnhanceState::UndoReady { pane, instance, enhanced, settled_at, .. } => {
			let expired = settled_at.elapsed().as_secs() >= UNDO_WINDOW_SECS;
			let pane_gone = app.session.focus_id() != Some(pane) || !pane_matches(app, pane, instance);
			let edited = super::composer::draft_text(app, pane)
				.is_some_and(|cur| cur.trim() != enhanced.trim());
			if expired || pane_gone || edited {
				clear_inline_enhance(app);
			}
		},
	}
}

fn tick(app: &mut Tern) {
	poll(app);
	sync_visibility(app);
	tick_inline_enhance(app);
	if let Phase::SmartDraft { shown_at, busy, suggestion, .. } = &app.phone_ui.voice.phase {
		let Some(target) = app.phone_ui.voice.target else {
			cancel(app);
			return;
		};
		let pane_switched = matches!(target, VoiceTarget::Pane { pane, instance, .. }
			if app.session.focus_id() != Some(pane) || !pane_matches(app, pane, instance));
		let draft_cleared = current_target_text(app, target).is_some_and(|t| t.trim().is_empty());
		let expired = !busy && suggestion.is_none() && shown_at.elapsed().as_secs() >= 20;
		if pane_switched || draft_cleared || expired {
			dismiss_silent(app);
			return;
		}
	}
	if matches!(app.phone_ui.voice.phase, Phase::Recording { paused: false }) {
		let level = platform_voice_rms().clamp(0.05, 1.0);
		let vc = &mut app.phone_ui.voice;
		let coeff = if level > vc.smooth_level { 0.46 } else { 0.22 };
		vc.smooth_level += (level - vc.smooth_level) * coeff;
		vc.aurora_phase = (vc.aurora_phase + 0.19) % std::f32::consts::TAU;
		vc.wave.copy_within(1.., 0);
		vc.wave[WAVE_BARS - 1] = level;
		update_live_recording(app);
	}
}

/// Updates only the timer text, bottom-edge `ChromaticRimAurora` lobes, and
/// fine harmonic ticks in place so buttons (`×`, `||`, `Готово`) are never
/// torn down mid-tap.
fn update_live_recording(app: &mut Tern) {
	if let Some(pane) = app.phone_ui.voice.inline_voice_pane {
		let secs = total_elapsed_secs(&app.phone_ui.voice);
		let timer = format!("{:02}:{:02}", secs / 60, secs % 60);
		let level = app.phone_ui.voice.smooth_level.clamp(0.0, 1.0);
		let samples = app.phone_ui.voice.wave;
		push_composer_voice_fx(
			app,
			pane,
			tern_surface::VoiceFx::Recording {
				paused:  false,
				timer:   &timer,
				level,
				samples: &samples,
			},
		);
		return;
	}
	if let Some(t_node) = app.phone_ui.voice.timer_node
		&& app.ui.contains(t_node)
	{
		let secs = total_elapsed_secs(&app.phone_ui.voice);
		let timer = format!("{:02}:{:02}", secs / 60, secs % 60);
		app.ui.set_text(t_node, &timer);
	}
	let level = app.phone_ui.voice.smooth_level.clamp(0.0, 1.0);
	let phase = app.phone_ui.voice.aurora_phase;
	let energy = 0.42 + level * 0.58;

	if let Some(aurora) = app.phone_ui.voice.aurora_node
		&& app.ui.contains(aurora)
	{
		app.ui.style(aurora).set(Property::Opacity, energy);
	}
	if let Some(rim) = app.phone_ui.voice.aurora_rim
		&& app.ui.contains(rim)
	{
		let rim_op = (0.52 + level * 0.48).min(1.0);
		app.ui.style(rim).set(Property::Opacity, rim_op);
	}
	let lobes = app.phone_ui.voice.aurora_lobes;
	let lobe_mods = [
		(0.92 + level * 0.34 + phase.sin() * 0.06, 0.84 + level * 0.72),
		(0.96 + level * 0.38 + (phase * 0.85).cos() * 0.07, 0.90 + level * 0.80),
		(0.92 + level * 0.34 + (phase * 1.15 + 1.3).sin() * 0.06, 0.84 + level * 0.70),
	];
	for (lobe_opt, (sx, sy)) in lobes.into_iter().zip(lobe_mods) {
		if let Some(node) = lobe_opt
			&& app.ui.contains(node)
		{
			app.ui
				.style(node)
				.set(Property::Transform, Transform::scale3d(sx, sy, 1.0));
		}
	}

	let bars = app.phone_ui.voice.bar_nodes.clone();
	let samples = app.phone_ui.voice.wave;
	for (idx, (bar, sample)) in bars.into_iter().zip(samples).enumerate() {
		if app.ui.contains(bar) {
			// Perceptual RMS boost + gentle harmonic shimmer so speech animates
			// dynamically from 5px to 26px across the ember -> violet -> cyan spectrum.
			let norm = (idx as f32 + 0.5) / WAVE_BARS as f32;
			let envelope = 0.48 + 0.52 * (norm * std::f32::consts::PI).sin();
			let boosted = sample.clamp(0.0, 1.0).powf(0.55);
			let shimmer = 0.08 * (phase * 1.4 + idx as f32 * 0.55).sin().abs();
			let h = (5.0 + ((boosted + shimmer).min(1.0)) * 21.0 * envelope).round();
			app.ui.style(bar).set(Property::Height, Length::Px(h));
			app.ui
				.style(bar)
				.set(Property::Opacity, (0.48 + boosted * 0.52).min(1.0));
		}
	}
}

fn handle_reply(app: &mut Tern, reply: VoiceReply) {
	match reply {
		VoiceReply::Stt { capture_id, request_id, epoch, target, res } => {
			if request_id != app.phone_ui.voice.request_id
				|| capture_id != app.phone_ui.voice.capture_id
				|| epoch != app.phone_ui.voice.turn_epoch
			{
				return;
			}
			if matches!(target, VoiceTarget::G2Reply { .. }) {
				platform_dictation_status(capture_id, OverlayStatus::Clear, "");
				dismiss_silent(app);
				let forwarded = match res {
					Ok(stt) => {
						let text = stt.text.trim().to_owned();
						if stt.no_speech || text.is_empty() {
							Ok(String::new())
						} else {
							Ok(text)
						}
					},
					Err(err) => Err(err),
				};
				super::g2::on_reply_stt(app, forwarded);
				return;
			}
			match res {
				Ok(stt) => {
					if let Some(hid) = stt.history_id.clone().filter(|s| !s.is_empty()) {
						let (pane, input) = match target {
							VoiceTarget::Pane { pane, .. } => (Some(pane), None),
							VoiceTarget::Input { node, .. } => (None, Some(node)),
							VoiceTarget::G2Reply { .. } => (None, None),
						};
						app.phone_ui.voice.pending_feedback = Some(PendingFeedback {
							host: target.host(),
							pane,
							input,
							history_id: hid,
						});
					}
					let text = stt.text.trim().to_owned();
					app.phone_ui.voice.last_pcm = None;
					if stt.no_speech || text.is_empty() {
						platform_dictation_status(capture_id, OverlayStatus::Error, "Речь не найдена");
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
					let allow_pty_fallback = !app.phone_ui.voice.backgrounded;
					let delivered = deliver_text(app, target, &text, allow_pty_fallback);
					if delivered {
						#[cfg(target_os = "android")]
						super::g2::draft_ready(app, capture_id);
						platform_dictation_status(capture_id, OverlayStatus::Delivered, "Вставлено ✓");
						if matches!(target, VoiceTarget::Pane { .. }) {
							// Chat composers have the inline [✨] enhancer button directly
							// inside the composer bar — no detached popup pill needed.
							app.phone_ui.voice.phase = Phase::Idle;
							app.phone_ui.voice.target = None;
							render(app);
						} else {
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
						}
					} else if app.phone_ui.voice.backgrounded {
						// Target editor was unavailable in the background (never write
						// blindly into a raw PTY): keep as pending draft until return.
						app.phone_ui.voice.pending_delivery = Some((target, text));
						app.phone_ui.voice.phase = Phase::Idle;
						app.phone_ui.voice.target = None;
						platform_dictation_status(
							capture_id,
							OverlayStatus::Queued,
							"Готово · открой Tern",
						);
						render(app);
					} else {
						platform_dictation_status(capture_id, OverlayStatus::Clear, "");
						app.phone_ui.voice.phase = Phase::Idle;
						app.phone_ui.voice.target = None;
						render(app);
					}
				},
				Err(err) => {
					platform_dictation_status(capture_id, OverlayStatus::Error, "Ошибка STT");
					app.phone_ui.voice.phase = Phase::Error(err);
					touch::haptic(app, Haptic::Error);
					render(app);
				},
			}
		},
		VoiceReply::Rewrite { request_id, epoch, target, res } => {
			if request_id != app.phone_ui.voice.request_id
				|| epoch != app.phone_ui.voice.turn_epoch
				|| app.phone_ui.voice.target != Some(target)
			{
				return;
			}
			match res {
				Ok(rw) => {
					if let Some(hid) = rw.history_id.clone().filter(|s| !s.is_empty()) {
						let (pane, input) = match target {
							VoiceTarget::Pane { pane, .. } => (Some(pane), None),
							VoiceTarget::Input { node, .. } => (None, Some(node)),
							VoiceTarget::G2Reply { .. } => (None, None),
						};
						app.phone_ui.voice.pending_feedback = Some(PendingFeedback {
							host: target.host(),
							pane,
							input,
							history_id: hid,
						});
					}
					let clean = rw.text.trim().to_owned();
					if !rw.changed || clean.is_empty() {
						toast_level(
							&mut app.ui,
							ToastLevel::Info,
							"Текст уже чистый",
							"Правок не требуется",
						);
						app.phone_ui.voice.phase = Phase::Idle;
						app.phone_ui.voice.target = None;
						render(app);
						return;
					}
					if let Phase::SmartDraft { busy, suggestion, error, .. } =
						&mut app.phone_ui.voice.phase
					{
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
		VoiceReply::InlineEnhance { request_id, epoch, pane, instance, res } => {
			if epoch != app.phone_ui.voice.turn_epoch {
				return;
			}
			let raw = match &app.phone_ui.voice.enhance {
				EnhanceState::Thinking {
					pane: p,
					instance: inst,
					request_id: rid,
					epoch: ep,
					raw,
				} if *p == pane && *inst == instance && *rid == request_id && *ep == epoch => {
					raw.clone()
				},
				_ => return,
			};
			match res {
				Ok(rw) => {
					if let Some(hid) = rw.history_id.clone().filter(|s| !s.is_empty()) {
						app.phone_ui.voice.pending_feedback = Some(PendingFeedback {
							host: hosts::host_of(pane),
							pane: Some(pane),
							input: None,
							history_id: hid,
						});
					}
					let clean = rw.text.trim().to_owned();
					if !rw.changed || clean.is_empty() {
						clear_inline_enhance(app);
						toast_level(
							&mut app.ui,
							ToastLevel::Info,
							"Промпт уже чистый",
							"Улучшения не требуются",
						);
						return;
					}
					// Stale-draft guard: don't clobber if the user rewrote the draft mid-flight.
					if let Some(cur) = super::composer::draft_text(app, pane)
						&& !cur.trim().is_empty()
						&& cur.trim() != raw.trim()
					{
						clear_inline_enhance(app);
						toast_level(
							&mut app.ui,
							ToastLevel::Info,
							"Черновик изменился",
							"Не перезаписываю, чтобы не потерять правки",
						);
						return;
					}
					if !pane_matches(app, pane, instance)
						|| !super::composer::replace_draft(app, pane, &clean)
					{
						clear_inline_enhance(app);
						toast_level(
							&mut app.ui,
							ToastLevel::Info,
							"Не удалось применить",
							"Вкладка или поле ввода изменились",
						);
						return;
					}
					super::menus::retype(app);
					touch::haptic(app, Haptic::Selection);
					start_inline_decode(app, pane, instance, raw, clean, true);
				},
				Err(err) => {
					clear_inline_enhance(app);
					touch::haptic(app, Haptic::Error);
					toast_level(&mut app.ui, ToastLevel::Info, "Ошибка улучшения", &err);
				},
			}
		},
	}
}

fn try_flush_pending_delivery(app: &mut Tern) {
	let Some((target, text)) = app.phone_ui.voice.pending_delivery.take() else {
		return;
	};
	if deliver_text(app, target, &text, true) {
		if matches!(target, VoiceTarget::Pane { .. }) {
			app.phone_ui.voice.phase = Phase::Idle;
			app.phone_ui.voice.target = None;
			render(app);
		} else {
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
		}
	}
}

fn deliver_text(app: &mut Tern, target: VoiceTarget, text: &str, allow_pty_fallback: bool) -> bool {
	match target {
		VoiceTarget::Pane { pane, instance, .. } => {
			// Strict cross-pane & lifecycle guard: never drop dictation into another
			// chat or a restarted pane.
			if app.session.focus_id() != Some(pane) || !pane_matches(app, pane, instance) {
				if allow_pty_fallback {
					toast_level(
						&mut app.ui,
						ToastLevel::Info,
						"Диктовка не вставлена",
						"Вкладка изменилась во время распознавания",
					);
				}
				return false;
			}
			let inserted = super::composer::insert_in_pane(app, pane, &format!("{text} "))
				|| super::composer::insert(app, &format!("{text} "));
			if inserted {
				touch::haptic(app, Haptic::Success);
				super::menus::retype(app);
				true
			} else if allow_pty_fallback {
				// Fallback for non-native-edit foreground composers: bracketed paste
				// without Enter. Never used while Tern is in the background.
				app.paste_into(pane, &format!("{text} "), Vec::new());
				touch::haptic(app, Haptic::Success);
				super::menus::retype(app);
				true
			} else {
				false
			}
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
		VoiceTarget::G2Reply { .. } => false,
	}
}

fn total_elapsed_secs(vc: &DictationController) -> u64 {
	#[cfg(target_os = "android")]
	if matches!(vc.phase, Phase::Recording { .. }) {
		let ms = stencil_platform::android::device_bridge::dictation_elapsed_ms();
		if ms > 0 || vc.elapsed_ms == 0 {
			return ms / 1000;
		}
	}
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
	// A fixed bar in the phone shell paints *under* a sheet. Present it
	// alongside its editor without taking Back or covering later dialogs.
	if !matches!(phase, Phase::Idle)
		&& let Some(VoiceTarget::Input { node, .. }) = app.phone_ui.voice.target
		&& app.ui.contains(node)
		&& app.ui.closest(node, ".ps-sheet").is_some()
	{
		app.ui
			.show_top_layer(root, LayerTier::Sheet, InputTrap::None);
		app.ui.set_layer_key_scope(root, KeyScope::Passive);
	} else {
		app.ui.hide_top_layer(root);
	}
	let target_pane = match app.phone_ui.voice.target {
		Some(VoiceTarget::Pane { pane, .. })
			if !matches!(phase, Phase::Idle | Phase::SmartDraft { .. }) =>
		{
			Some(pane)
		},
		_ => None,
	};
	// Only hide #tn-ph-voice and draw inside the chat composer when that chat
	// pane is actually foreground/visible. When the user opens a file/image
	// page, lightbox, or another tab while recording, fall back to the floating
	// #tn-ph-voice pill so live recording remains clearly visible & controllable.
	let inline_pane = target_pane.filter(|&pane| inline_host_visible(app, pane));

	if let Some(old_pane) = app.phone_ui.voice.inline_voice_pane
		&& Some(old_pane) != inline_pane
	{
		push_composer_voice_fx(app, old_pane, tern_surface::VoiceFx::Idle);
		app.phone_ui.voice.inline_voice_pane = None;
	}

	// Unified in-composer voice bar for chat panes: hide the detached #tn-ph-voice
	// pill completely and render directly inside `.sf-col[data-role^='omp.editor']`.
	if let Some(pane) = inline_pane {
		app.ui.set_attr(root, "hidden", true);
		let kids: Vec<NodeId> = app.ui.children(root).to_vec();
		for kid in kids {
			app.ui.remove(kid);
		}
		app.phone_ui.voice.timer_node = None;
		app.phone_ui.voice.bar_nodes.clear();
		app.phone_ui.voice.aurora_node = None;
		app.phone_ui.voice.aurora_lobes = [None; 3];
		app.phone_ui.voice.aurora_rim = None;
		app.phone_ui.voice.inline_voice_pane = Some(pane);

		let secs = total_elapsed_secs(&app.phone_ui.voice);
		let timer = format!("{:02}:{:02}", secs / 60, secs % 60);
		let level = app.phone_ui.voice.smooth_level.clamp(0.0, 1.0);
		let samples = app.phone_ui.voice.wave;
		match &phase {
			Phase::Starting => {
				push_composer_voice_fx(app, pane, tern_surface::VoiceFx::Starting);
			},
			Phase::Recording { paused } => {
				push_composer_voice_fx(
					app,
					pane,
					tern_surface::VoiceFx::Recording {
						paused:  *paused,
						timer:   &timer,
						level,
						samples: &samples,
					},
				);
			},
			Phase::Transcribing => {
				push_composer_voice_fx(app, pane, tern_surface::VoiceFx::Transcribing);
			},
			Phase::Error(err) => {
				push_composer_voice_fx(app, pane, tern_surface::VoiceFx::Error(err));
			},
			Phase::Idle | Phase::SmartDraft { .. } => {
				push_composer_voice_fx(app, pane, tern_surface::VoiceFx::Idle);
				app.phone_ui.voice.inline_voice_pane = None;
			},
		}
		app.render();
		return;
	}

	let is_idle = matches!(phase, Phase::Idle);
	let is_smart = matches!(phase, Phase::SmartDraft { .. });
	let is_enhancing = matches!(phase, Phase::SmartDraft { busy: true, .. });
	let is_smart_preview =
		matches!(phase, Phase::SmartDraft { busy: false, suggestion: Some(_), .. });
	let is_smart_ready =
		matches!(phase, Phase::SmartDraft { busy: false, suggestion: None, .. });
	let is_live = matches!(phase, Phase::Recording { paused: false });
	let is_paused = matches!(phase, Phase::Recording { paused: true });
	let is_transcribing = matches!(phase, Phase::Transcribing);
	let is_starting = matches!(phase, Phase::Starting);
	let is_error = matches!(phase, Phase::Error(_));
	app.ui.set_attr(root, "hidden", is_idle);
	app.ui.toggle_class(root, "pv-smart", is_smart);
	app.ui.toggle_class(root, "pv-enhancing", is_enhancing);
	app.ui.toggle_class(root, "pv-smart-preview-state", is_smart_preview);
	app.ui.toggle_class(root, "pv-smart-ready", is_smart_ready);
	app.ui.toggle_class(root, "pv-live", is_live);
	app.ui.toggle_class(root, "pv-paused", is_paused);
	app.ui.toggle_class(root, "pv-transcribing", is_transcribing);
	app.ui.toggle_class(root, "pv-starting", is_starting);
	app.ui.toggle_class(root, "pv-error", is_error);
	app.phone_ui.voice.timer_node = None;
	app.phone_ui.voice.bar_nodes.clear();
	app.phone_ui.voice.aurora_node = None;
	app.phone_ui.voice.aurora_lobes = [None; 3];
	app.phone_ui.voice.aurora_rim = None;
	let kids: Vec<NodeId> = app.ui.children(root).to_vec();
	for kid in kids {
		app.ui.remove(kid);
	}
	if is_idle {
		return;
	}

	// Bottom-edge ChromaticRimAurora backdrop (ember -> violet -> cyan)
	let mut aurora_el = NodeId::default();
	let mut lobe_ember = NodeId::default();
	let mut lobe_violet = NodeId::default();
	let mut lobe_cyan = NodeId::default();
	let mut rim_el = NodeId::default();
	ui!(retain &mut app.ui, root =>
		<div ref={&mut aurora_el} class="pv-aurora" aria-hidden="true">
			<span ref={&mut lobe_ember} class="pv-lobe pv-lobe-ember"/>
			<span ref={&mut lobe_violet} class="pv-lobe pv-lobe-violet"/>
			<span ref={&mut lobe_cyan} class="pv-lobe pv-lobe-cyan"/>
			<span ref={&mut rim_el} class="pv-rim"/>
		</div>
	);
	ui!(retain &mut app.ui, root =>
		<span class="pv-peri" aria-hidden="true"/>
	);
	app.phone_ui.voice.aurora_node = Some(aurora_el);
	app.phone_ui.voice.aurora_lobes = [Some(lobe_ember), Some(lobe_violet), Some(lobe_cyan)];
	app.phone_ui.voice.aurora_rim = Some(rim_el);

	match phase {
		Phase::Idle => {},
		Phase::Starting => {
			ui!(retain &mut app.ui, root =>
				<div class="pv-inner">
					<button class="pv-cancel tp-press" type="button" aria-label="Отменить"
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, cancel)}>"×"</button>
					<span class="pv-status">"Включаю микрофон…"</span>
				</div>
			);
		},
		Phase::Recording { paused } => {
			let secs = total_elapsed_secs(&app.phone_ui.voice);
			let timer = format!("{:02}:{:02}", secs / 60, secs % 60);
			let samples = app.phone_ui.voice.wave;
			let mut wave_box = NodeId::default();
			let mut timer_el = NodeId::default();
			let pause_icon = if paused { Icon::Play } else { Icon::Pause };
			let can_jump = target_pane.is_some();
			ui!(retain &mut app.ui, root =>
				<div class="pv-inner">
					<button class="pv-cancel tp-press" type="button" aria-label="Отменить запись"
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, cancel)}>"×"</button>
					if can_jump {
						<button class="pv-meta pv-jump tp-press" type="button"
							aria-label="Вернуться в чат" title="Вернуться в чат"
							on:pointerdown={|_, ev| ev.keep_focus()}
							on:click={|doc, _| super::defer(doc, jump_to_target_pane)}>
							<span class="pv-dot" class:paused={paused}/>
							<span ref={&mut timer_el} class="pv-time">{timer}</span>
						</button>
					} else {
						<span class="pv-meta">
							<span class="pv-dot" class:paused={paused}/>
							<span ref={&mut timer_el} class="pv-time">{timer}</span>
						</span>
					}
					<div ref={&mut wave_box} class="pv-wave"/>
					<button class="pv-pause tp-press" type="button" aria-label={if paused { "Продолжить" } else { "Пауза" }}
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, toggle_pause)}>
						<i:{pause_icon}/>
					</button>
					<button class="pv-done tp-press" type="button"
						on:pointerdown={|_, ev| ev.keep_focus()}
						on:click={|doc, _| super::defer(doc, finish_and_transcribe)}>
						<i:check/>
						<span>"Готово"</span>
					</button>
				</div>
			);
			app.phone_ui.voice.timer_node = Some(timer_el);
			let mut bars = Vec::with_capacity(WAVE_BARS);
			for (idx, level) in samples.into_iter().enumerate() {
				let norm = (idx as f32 + 0.5) / WAVE_BARS as f32;
				let envelope = 0.48 + 0.52 * (norm * std::f32::consts::PI).sin();
				let boosted = level.clamp(0.0, 1.0).powf(0.55);
				let h = (5.0 + boosted * 21.0 * envelope).round();
				let bar = app.ui.create(Tag::Span);
				app.ui.add_class(bar, "pv-bar");
				let band = if idx < WAVE_BARS / 3 {
					"pv-bar-ember"
				} else if idx < (WAVE_BARS * 2) / 3 {
					"pv-bar-violet"
				} else {
					"pv-bar-cyan"
				};
				app.ui.add_class(bar, band);
				app.ui.append(wave_box, bar);
				app.ui.style(bar).set(Property::Height, Length::Px(h));
				bars.push(bar);
			}
			app.phone_ui.voice.bar_nodes = bars;
			if !paused {
				update_live_recording(app);
			}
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
					<div class="pv-inner pv-enhancing-row">
						<button class="pv-cancel tp-press" type="button" aria-label="Закрыть"
							on:pointerdown={|_, ev| ev.keep_focus()}
							on:click={|doc, _| super::defer(doc, cancel)}>"×"</button>
						<span class="pv-sparkle" aria-hidden="true"/>
						<span class="pv-status pv-status-enhancing">"Улучшаю промпт…"</span>
					</div>
				);
			} else if let Some(preview) = suggestion {
				ui!(retain &mut app.ui, root =>
					<div class="pv-smart-box">
						<div class="pv-smart-head">
							<span class="pv-smart-badge">"✨ Улучшенный промпт"</span>
						</div>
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
						<button class="pv-chip pv-enhance tp-press" type="button"
							on:pointerdown={|_, ev| ev.keep_focus()}
							on:click={|doc, _| super::defer(doc, |app| request_rewrite(app, RewriteMode::Enhance))}>"✨ Улучшить промпт"</button>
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

#[derive(Clone, Copy)]
enum OverlayStatus {
	Clear,
	Transcribing,
	Delivered,
	Queued,
	Error,
}

#[cfg(target_os = "android")]
fn platform_dictation_start(capture_id: u64, badge: &str) -> Result<bool, String> {
	use stencil_platform::android::device_bridge::{DictationStart, dictation_start};
	match dictation_start(capture_id, badge)? {
		DictationStart::Starting => Ok(true),
		DictationStart::PermissionRequested => Ok(false),
	}
}

#[cfg(not(target_os = "android"))]
fn platform_dictation_start(_capture_id: u64, _badge: &str) -> Result<bool, String> {
	Err(String::from("Диктовка доступна только на Android"))
}

#[cfg(target_os = "android")]
fn platform_dictation_finish(capture_id: u64) {
	stencil_platform::android::device_bridge::dictation_finish(capture_id);
}

#[cfg(not(target_os = "android"))]
fn platform_dictation_finish(_capture_id: u64) {}

#[cfg(target_os = "android")]
fn platform_dictation_cancel(capture_id: u64) {
	stencil_platform::android::device_bridge::dictation_cancel(capture_id);
}

#[cfg(not(target_os = "android"))]
fn platform_dictation_cancel(_capture_id: u64) {}

#[cfg(target_os = "android")]
fn platform_dictation_pause(capture_id: u64) {
	stencil_platform::android::device_bridge::dictation_pause(capture_id);
}

#[cfg(not(target_os = "android"))]
fn platform_dictation_pause(_capture_id: u64) {}

#[cfg(target_os = "android")]
fn platform_dictation_resume(capture_id: u64) {
	stencil_platform::android::device_bridge::dictation_resume(capture_id);
}

#[cfg(not(target_os = "android"))]
fn platform_dictation_resume(_capture_id: u64) {}

#[cfg(target_os = "android")]
fn platform_dictation_status(capture_id: u64, status: OverlayStatus, message: &str) {
	use stencil_platform::android::device_bridge::{DictationStatus, dictation_update_status};
	let mapped = match status {
		OverlayStatus::Clear => DictationStatus::Clear,
		OverlayStatus::Transcribing => DictationStatus::Transcribing,
		OverlayStatus::Delivered => DictationStatus::Delivered,
		OverlayStatus::Queued => DictationStatus::Queued,
		OverlayStatus::Error => DictationStatus::Error,
	};
	dictation_update_status(capture_id, mapped, message);
}

#[cfg(not(target_os = "android"))]
fn platform_dictation_status(_capture_id: u64, _status: OverlayStatus, _message: &str) {}

#[cfg(target_os = "android")]
fn platform_voice_rms() -> f32 {
	stencil_platform::android::device_bridge::voice_rms()
}

#[cfg(not(target_os = "android"))]
fn platform_voice_rms() -> f32 {
	0.0
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn a_recreated_controller_never_reuses_an_old_native_capture_id() {
		let mut first = DictationController::default();
		first.capture_id = next_capture_id();
		let mut second = DictationController::default();
		second.capture_id = next_capture_id();
		assert_ne!(first.capture_id, second.capture_id);
	}

	#[test]
	fn sheet_dictation_exposes_pause_without_taking_back_or_surviving_its_editor() {
		use crate::{session::Session, settings::Settings, view::phone_sheet};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(390.0, 844.0, 1.0);
		phone::Script::Phone(None).run(&mut app).expect("phone");
		app.render();
		let field = app.ui.create(Tag::Textarea);
		let spec = phone_sheet::Spec::new("Задача").at(phone_sheet::Detent::Large);
		phone_sheet::open(&mut app, spec, |app, parts| {
			app.ui.append(parts.page, field);
			phone_sheet::on_leave(app, move |app| release_input(app, field));
		});
		let sheet = app.ui.closest(field, ".ps-sheet").unwrap();
		app.phone_ui.voice.target =
			Some(VoiceTarget::Input { host: app.session.current_host(), node: field });
		app.phone_ui.voice.phase = Phase::Recording { paused: false };
		render(&mut app);
		app.ui.update(1500.0);
		app.ui.begin_layout_batch();
		app.ui.finish_layout(|_| {});
		assert_eq!(app.ui.top_layer(), Some(sheet));
		let pause = app.ui.query_all(".pv-pause").unwrap()[0];
		let r = app.ui.rect(pause).raw();
		let hit = app.ui.hit_test(r.x + r.w * 0.5, r.y + r.h * 0.5).unwrap();
		assert_eq!(app.ui.closest(hit, ".pv-pause"), Some(pause));
		assert!(app.ui.click(pause));
		app.drain_deferred();
		assert_eq!(app.phone_ui.voice.phase, Phase::Recording { paused: true });
		release_input(&mut app, sheet);
		assert!(active(&app));
		assert!(phone_sheet::escape(&mut app));
		assert!(!active(&app));
		assert!(app.phone_ui.voice.target.is_none());
	}

	#[test]
	fn git_branch_reads_regular_and_worktree_head() {
		let dir = std::env::temp_dir().join(format!(
			"tern-voice-git-test-{}",
			std::process::id()
		));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(dir.join(".git")).expect("mkdir .git");
		std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/feat/skydive-tern\n")
			.expect("write HEAD");
		assert_eq!(
			git_branch_for_dir(&dir).as_deref(),
			Some("feat/skydive-tern")
		);

		// Linked worktree .git file pointing to gitdir
		let wt = dir.join("wt");
		let gitdir = dir.join("wt-gitdir");
		std::fs::create_dir_all(&wt).expect("mkdir wt");
		std::fs::create_dir_all(&gitdir).expect("mkdir gitdir");
		std::fs::write(gitdir.join("HEAD"), "ref: refs/heads/main\n").expect("write wt HEAD");
		std::fs::write(wt.join(".git"), format!("gitdir: {}\n", gitdir.display()))
			.expect("write .git file");
		assert_eq!(git_branch_for_dir(&wt).as_deref(), Some("main"));

		let _ = std::fs::remove_dir_all(&dir);
	}

	#[test]
	fn clip_summary_collapses_whitespace_and_truncates() {
		assert_eq!(clip_summary("  \n  ", 20), None);
		assert_eq!(
			clip_summary("line1\n  line2  \n", 40).as_deref(),
			Some("line1 | line2")
		);
		let clipped = clip_summary("abcdefghij", 5).expect("clipped");
		assert_eq!(clipped, "abcde…");
	}
}
