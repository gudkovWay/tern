//! Android floating Carly overlay controller (`SYSTEM_ALERT_WINDOW`).
//!
//! Bridges events from `so.stencil.platform.FloatingAssistantService` and
//! `QuickShareActivity` directly into Tern's existing QUIC transport, Carly
//! brain (`carly::ask_from_overlay`), background agent tab launcher
//! (`plugins::ops::agents::start`), and host-side GigaAM STT — all without
//! focusing the main `StencilActivity` or disturbing the user's current app
//! (AyuGram, Pinterest, browser, etc.).

#[cfg(target_os = "android")]
use std::path::PathBuf;

#[cfg(target_os = "android")]
use stencil_encoding::base64::{Engine as _, STANDARD};
#[cfg(target_os = "android")]
use tern_carly::{Attachment, Image};

use super::Tern;
#[cfg(target_os = "android")]
use super::{
	companion::{self, Credentials, SttResp},
	phone_voice,
};
#[cfg(target_os = "android")]
use crate::settings::AgentPlacement;

/// State tracked on [`super::PhoneUi`] for the floating Android overlay.
#[derive(Default)]
pub struct OverlayState {
	#[cfg(target_os = "android")]
	configured_host: String,
	#[cfg(target_os = "android")]
	active_turn:     Option<u64>,
	#[cfg(target_os = "android")]
	last_reply:      String,
	#[cfg(target_os = "android")]
	last_busy:       bool,
	#[cfg(target_os = "android")]
	stt_rx:          Option<flume::Receiver<Result<SttResp, String>>>,
	#[cfg(target_os = "android")]
	stt_tx:          Option<flume::Sender<Result<SttResp, String>>>,
}

/// Polls floating overlay actions, background GigaAM replies, and live Carly
/// turn output. Called from both `Doc::refresh` (works while Tern is in the
/// background over AyuGram/Pinterest!) and `Doc::tick`.
#[cfg(target_os = "android")]
pub fn poll(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	if device_bridge::is_app_locked() {
		app.phone_ui.overlay.active_turn = None;
		app.phone_ui.overlay.last_reply.clear();
		app.phone_ui.overlay.last_busy = false;
		return;
	}

	sync_host_labels(app);
	drain_stt_replies(app);
	drain_voice_requests(app);
	drain_actions(app);
	sync_carly_reply(app);
}

/// No-op on non-Android targets.
#[cfg(not(target_os = "android"))]
pub fn poll(_app: &mut Tern) {}

#[cfg(target_os = "android")]
fn sync_host_labels(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let host_id = app.session.current_host();
	let host_name = app
		.session
		.host(host_id)
		.map(|h| h.name.clone())
		.unwrap_or_else(|| String::from("host"));
	if app.phone_ui.overlay.configured_host == host_name {
		return;
	}
	app.phone_ui.overlay.configured_host = host_name.clone();
	let title = format!("Carly · {host_name}");
	device_bridge::overlay_configure_labels(&title, [
		("carly", "Carly", "Быстрый ответ"),
		("omp", "OMP", "Новая вкладка"),
		("agy", "AGY", "Новая вкладка"),
	]);
}

#[cfg(target_os = "android")]
fn drain_stt_replies(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let mut replies = Vec::new();
	if let Some(rx) = &app.phone_ui.overlay.stt_rx {
		while let Ok(r) = rx.try_recv() {
			replies.push(r);
		}
	}
	for res in replies {
		match res {
			Ok(stt) => {
				let text = stt.text.trim();
				if stt.no_speech || text.is_empty() {
					device_bridge::overlay_deliver_voice_draft("", "Речь не распознана");
				} else {
					device_bridge::overlay_deliver_voice_draft(text, "");
				}
			},
			Err(err) => {
				device_bridge::overlay_deliver_voice_draft("", &err);
			},
		}
	}
}

#[cfg(target_os = "android")]
fn drain_voice_requests(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let Some(pcm) = device_bridge::take_overlay_voice_pcm() else {
		return;
	};
	let host = app.session.current_host();
	let endpoint = match phone_voice::resolve_endpoint(app, host) {
		Ok(ep) => ep,
		Err(err) => {
			device_bridge::overlay_deliver_voice_draft("", &err);
			return;
		},
	};
	let host_key = phone_voice::host_identity_key(app, host);
	let creds = Credentials::load_for(&host_key);
	if creds.bearer.is_empty() {
		device_bridge::overlay_deliver_voice_draft("", "Нет токена Companion");
		return;
	}
	if app.phone_ui.overlay.stt_tx.is_none() {
		let (tx, rx) = flume::unbounded();
		app.phone_ui.overlay.stt_tx = Some(tx);
		app.phone_ui.overlay.stt_rx = Some(rx);
	}
	let Some(tx) = app.phone_ui.overlay.stt_tx.clone() else {
		return;
	};
	let wake = app.session.waker();
	let bearer = creds.bearer;
	let _ = stencil_thread::Builder::new("tern-overlay-stt", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::transcribe_pcm16(&endpoint, &bearer, &pcm);
			let _ = tx.send(res);
			wake.wake();
		},
	);
}

#[cfg(target_os = "android")]
fn drain_actions(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let actions = device_bridge::take_overlay_actions();
	for act in actions {
		match act.mode.as_str() {
			"omp" => spawn_agent_tab(app, "omp", "OMP", &act.prompt, &act.shared_text, &act.image_paths),
			"agy" => spawn_agent_tab(app, "agy", "AGY", &act.prompt, &act.shared_text, &act.image_paths),
			_ => ask_carly(app, &act.prompt, &act.shared_text, &act.image_paths),
		}
	}
}

#[cfg(target_os = "android")]
fn ask_carly(app: &mut Tern, prompt: &str, shared_text: &str, image_paths: &[String]) {
	use stencil_platform::android::device_bridge;

	let mut attached: Vec<(u32, Attachment)> = Vec::new();
	let mut next_id = 1u32;

	if !shared_text.trim().is_empty() {
		attached.push((next_id, Attachment::Text(shared_text.trim().to_owned())));
		next_id += 1;
	}
	for path in image_paths {
		if let Ok(bytes) = std::fs::read(path) {
			let mime = mime_for_path(path);
			let data = STANDARD.encode(&bytes);
			attached.push((next_id, Attachment::Image(Image { mime: mime.to_owned(), data })));
			next_id += 1;
		}
		let _ = std::fs::remove_file(path);
	}

	let text = if prompt.trim().is_empty() {
		if !image_paths.is_empty() {
			String::from("Посмотри приложенное изображение и помоги разобраться.")
		} else {
			String::from("Посмотри приложенный фрагмент и кратко разбери его.")
		}
	} else {
		prompt.trim().to_owned()
	};

	match super::carly::ask_from_overlay(app, text, attached) {
		Ok(turn_id) => {
			app.phone_ui.overlay.active_turn = Some(turn_id);
			app.phone_ui.overlay.last_reply.clear();
			app.phone_ui.overlay.last_busy = true;
			device_bridge::overlay_update_status("Carly думает…", "", true, false);
		},
		Err(err) => {
			app.phone_ui.overlay.active_turn = None;
			app.phone_ui.overlay.last_busy = false;
			device_bridge::overlay_update_status(&err, "", false, false);
		},
	}
}

#[cfg(target_os = "android")]
fn spawn_agent_tab(
	app: &mut Tern,
	cmd: &str,
	label: &str,
	prompt: &str,
	shared_text: &str,
	image_paths: &[String],
) {
	use stencil_platform::android::device_bridge;

	let command = if cmd == "agy" {
		super::phone_cockpit::acp_command(cmd)
	} else {
		cmd.to_owned()
	};

	let mut full_prompt = String::new();
	if !prompt.trim().is_empty() {
		full_prompt.push_str(prompt.trim());
	}
	if !shared_text.trim().is_empty() {
		if !full_prompt.is_empty() {
			full_prompt.push_str("\n\nКонтекст (Share):\n");
		}
		full_prompt.push_str(shared_text.trim());
	}
	if !image_paths.is_empty() {
		// Preserve shared image attachments instead of dropping them silently,
		// and clean up temporary overlay files after queuing the tab.
		if !full_prompt.is_empty() {
			full_prompt.push_str("\n\n");
		}
		full_prompt.push_str(&format!(
			"[Приложено {} изображений из Android Share/экрана; для визуального анализа также доступно через Carly]",
			image_paths.len()
		));
		for path in image_paths {
			let _ = std::fs::remove_file(path);
		}
	}
	if full_prompt.trim().is_empty() {
		device_bridge::overlay_update_status("Пустой промпт — введи задачу", "", false, false);
		return;
	}

	let cwd = app
		.session
		.focus_id()
		.and_then(|id| app.session.pane(id))
		.map(|p| p.dir.path.clone())
		.filter(|p| !p.as_os_str().is_empty())
		.unwrap_or_else(|| {
			std::env::var_os("HOME")
				.map(PathBuf::from)
				.unwrap_or_else(|| PathBuf::from("/"))
		});
	let prev_focus = app.session.focus_id();

	match crate::plugins::ops::agents::start(
		app,
		cwd,
		Some(command),
		full_prompt,
		Some(AgentPlacement::NewTab),
		false,
	) {
		Ok(_pane_id) => {
			if let Some(prev) = prev_focus {
				app.session.focus(prev);
			}
			let host_name = app.phone_ui.overlay.configured_host.clone();
			let msg = format!("Вкладка {label} создана на {host_name} ✓");
			app.phone_ui.overlay.active_turn = None;
			app.phone_ui.overlay.last_busy = false;
			device_bridge::overlay_update_status(&msg, "", false, true);
		},
		Err(err) => {
			app.phone_ui.overlay.last_busy = false;
			device_bridge::overlay_update_status(&format!("Ошибка {label}: {err}"), "", false, false);
		},
	}
}

#[cfg(target_os = "android")]
fn sync_carly_reply(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let Some(turn_id) = app.phone_ui.overlay.active_turn else {
		return;
	};
	let Some((reply, error, done)) = super::carly::overlay_turn_status(app, turn_id) else {
		return;
	};
	if let Some(err) = error {
		app.phone_ui.overlay.active_turn = None;
		app.phone_ui.overlay.last_busy = false;
		device_bridge::overlay_update_status(&format!("Ошибка Carly: {err}"), &reply, false, true);
		return;
	}
	let changed = reply != app.phone_ui.overlay.last_reply || (!done != app.phone_ui.overlay.last_busy);
	if !changed && !done {
		return;
	}
	app.phone_ui.overlay.last_reply = reply.clone();
	app.phone_ui.overlay.last_busy = !done;
	if done {
		app.phone_ui.overlay.active_turn = None;
		device_bridge::overlay_update_status("Carly ответила ✓", &reply, false, true);
	} else {
		let st = if reply.is_empty() { "Carly думает…" } else { "Carly отвечает…" };
		device_bridge::overlay_update_status(st, &reply, true, false);
	}
}

#[cfg(target_os = "android")]
fn mime_for_path(path: &str) -> &'static str {
	let lower = path.to_ascii_lowercase();
	if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
		"image/jpeg"
	} else if lower.ends_with(".webp") {
		"image/webp"
	} else if lower.ends_with(".gif") {
		"image/gif"
	} else {
		"image/png"
	}
}
