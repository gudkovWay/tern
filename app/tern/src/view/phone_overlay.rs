//! Android floating Carly overlay controller (`SYSTEM_ALERT_WINDOW`).
//!
//! Bridges events from `so.stencil.platform.FloatingAssistantService`,
//! `OverlayRecallCard`, `OverlaySpotlightView`, and `QuickShareActivity`
//! directly into Tern's existing QUIC transport (`PageProxy`), Carly brain
//! (`carly::ask_from_overlay`), background agent tab launcher
//! (`plugins::ops::agents::start`), and `tern-companion` v2 endpoints
//! (GigaAM STT, inline Enhance, passive feedback loop, 60s Instant Recall,
//! and 1-tap Phone → Desktop Handoff) — all without focusing the main
//! `StencilActivity` or disturbing the user's current app.

#[cfg(target_os = "android")]
use std::{path::PathBuf, time::Instant};

#[cfg(target_os = "android")]
use serde::Serialize;
#[cfg(target_os = "android")]
use stencil_encoding::base64::{Engine as _, STANDARD};
#[cfg(target_os = "android")]
use tern_carly::{Attachment, Image};

use super::Tern;
#[cfg(target_os = "android")]
use super::{
	companion::{
		self, Credentials, Endpoint, HandoffPushReq, PostHandoffReq, RewriteContext, RewriteMode,
		RewriteResp, RingEntry, SttResp, WorkspaceTargets,
	},
	phone_cockpit,
	phone_voice,
};
#[cfg(target_os = "android")]
use crate::{session::hosts::HostState, settings::AgentPlacement};

#[cfg(target_os = "android")]
struct PendingQuicAttachment {
	pane_id:     u64,
	created_at:  Instant,
	attachments: Vec<(String, Vec<u8>)>,
}

#[cfg(target_os = "android")]
enum OverlayReply {
	Stt {
		epoch: u64,
		res:   Result<SttResp, String>,
	},
	Enhance {
		req_id: i64,
		epoch:  u64,
		res:    Result<RewriteResp, String>,
	},
	Handoff {
		req_id: i64,
		res:    Result<String, String>,
	},
	Outbox {
		req_id:          i64,
		idempotency_key: String,
		res:             Result<String, String>,
	},
	Targets {
		res: Result<WorkspaceTargets, String>,
	},
	Recall {
		req_id: i64,
		res:    Result<Vec<RingEntry>, String>,
	},
}

/// State tracked on [`super::PhoneUi`] for the floating Android overlay.
#[derive(Default)]
pub struct OverlayState {
	#[cfg(target_os = "android")]
	configured_host:         String,
	#[cfg(target_os = "android")]
	last_targets_json:       String,
	#[cfg(target_os = "android")]
	last_host_connected:     bool,
	#[cfg(target_os = "android")]
	last_host_incarnation:   u64,
	#[cfg(target_os = "android")]
	last_targets_fetch:      Option<Instant>,
	#[cfg(target_os = "android")]
	pending_quic_images:     Vec<PendingQuicAttachment>,
	#[cfg(target_os = "android")]
	active_turn:             Option<u64>,
	#[cfg(target_os = "android")]
	last_reply:              String,
	#[cfg(target_os = "android")]
	last_busy:               bool,
	#[cfg(target_os = "android")]
	stt_epoch:               u64,
	#[cfg(target_os = "android")]
	enhance_epoch:           u64,
	#[cfg(target_os = "android")]
	pending_feedback_id:     Option<String>,
	#[cfg(target_os = "android")]
	pending_feedback_base:   String,
	#[cfg(target_os = "android")]
	reply_rx:                Option<flume::Receiver<OverlayReply>>,
	#[cfg(target_os = "android")]
	reply_tx:                Option<flume::Sender<OverlayReply>>,
}

/// Polls floating overlay actions, background GigaAM/Enhance/Handoff/Recall
/// replies, encrypted outbox deliveries, live Desktop targets, QUIC reconnect
/// notifications, and live Carly turn output. Called from both `Doc::refresh`
/// (works while Tern is in the background over Telegram/browser) and `Doc::tick`.
#[cfg(target_os = "android")]
pub fn poll(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	if device_bridge::is_app_locked() {
		clear_sensitive_state(app);
		// Drain and discard any stale events queued before lock.
		let _ = device_bridge::take_overlay_actions();
		let _ = device_bridge::take_overlay_voice_pcm();
		let _ = device_bridge::take_overlay_enhance_reqs();
		let _ = device_bridge::take_overlay_handoff_reqs();
		let _ = device_bridge::take_overlay_outbox_reqs();
		let _ = device_bridge::take_overlay_recall_reqs();
		return;
	}

	sync_host_labels(app);
	sync_live_targets_and_reconnect(app);
	flush_pending_quic_attachments(app);
	drain_replies(app);
	drain_voice_requests(app);
	drain_enhance_requests(app);
	drain_handoff_requests(app);
	drain_outbox_requests(app);
	drain_recall_requests(app);
	drain_actions(app);
	sync_carly_reply(app);
}

/// No-op on non-Android targets.
#[cfg(not(target_os = "android"))]
pub fn poll(_app: &mut Tern) {}

#[cfg(target_os = "android")]
fn clear_sensitive_state(app: &mut Tern) {
	let ov = &mut app.phone_ui.overlay;
	ov.active_turn = None;
	ov.last_reply.clear();
	ov.last_busy = false;
	ov.last_targets_json.clear();
	ov.pending_quic_images.clear();
	ov.stt_epoch = ov.stt_epoch.wrapping_add(1);
	ov.enhance_epoch = ov.enhance_epoch.wrapping_add(1);
	ov.pending_feedback_id = None;
	ov.pending_feedback_base.clear();
}

#[cfg(target_os = "android")]
fn ensure_channel(app: &mut Tern) -> Option<flume::Sender<OverlayReply>> {
	if app.phone_ui.overlay.reply_tx.is_none() {
		let (tx, rx) = flume::unbounded();
		app.phone_ui.overlay.reply_tx = Some(tx);
		app.phone_ui.overlay.reply_rx = Some(rx);
	}
	app.phone_ui.overlay.reply_tx.clone()
}

#[cfg(target_os = "android")]
fn resolve_companion(app: &Tern) -> Result<(Endpoint, String), String> {
	let host = app.session.current_host();
	let endpoint = phone_voice::resolve_endpoint(app, host)?;
	let host_key = phone_voice::host_identity_key(app, host);
	let creds = Credentials::load_for(&host_key);
	if creds.bearer.is_empty() {
		return Err(String::from("Нет токена Companion"));
	}
	Ok((endpoint, creds.bearer))
}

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
		("omp", "OMP", "Новый таб / сплит"),
		("agy", "AGY", "Новый таб / сплит"),
	]);
}

#[cfg(target_os = "android")]
fn current_host_link_stamp(app: &Tern) -> (bool, u64) {
	let host_id = app.session.current_host();
	app.session
		.host(host_id)
		.map_or((false, 0), |h| (matches!(h.link.state, HostState::Connected), h.link.incarnation))
}

#[cfg(target_os = "android")]
fn is_current_host_connected(app: &Tern) -> bool {
	current_host_link_stamp(app).0
}

#[cfg(target_os = "android")]
fn sync_live_targets_and_reconnect(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct WirePane {
		id:          u64,
		label:       String,
		cwd:         String,
		busy:        bool,
		attaches:    bool,
		agent:       String,
		split_count: usize,
	}
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct WireDir {
		path:  String,
		label: String,
	}
	#[derive(Serialize)]
	struct WireTargets {
		connected: bool,
		panes:     Vec<WirePane>,
		dirs:      Vec<WireDir>,
	}

	let (connected, incarnation) = current_host_link_stamp(app);
	let reconnected = connected
		&& (!app.phone_ui.overlay.last_host_connected
			|| incarnation != app.phone_ui.overlay.last_host_incarnation);
	if reconnected {
		device_bridge::outbox_notify_quic_reconnected();
	}
	app.phone_ui.overlay.last_host_connected = connected;
	app.phone_ui.overlay.last_host_incarnation = incarnation;

	// Refresh GET /v1/workspace/targets on connect or every 60s so the floating
	// overlay pill always has fresh `~` + Fish MRU dirs (zero static personal.yaml).
	let stale_targets = app
		.phone_ui
		.overlay
		.last_targets_fetch
		.is_none_or(|t| t.elapsed().as_secs() >= 60);
	if connected && (reconnected || stale_targets) {
		app.phone_ui.overlay.last_targets_fetch = Some(Instant::now());
		if let Ok((endpoint, bearer)) = resolve_companion(app)
			&& let Some(tx) = ensure_channel(app)
		{
			let wake = app.session.waker();
			let _ = stencil_thread::Builder::new("tern-overlay-targets", stencil_thread::Qos::Background)
				.spawn(move || {
					let res = companion::fetch_workspace_targets(&endpoint, &bearer);
					let _ = tx.send(OverlayReply::Targets { res });
					wake.wake();
				});
		}
	}

	let home = phone_cockpit::infer_host_home(app).map(|p| p.to_string_lossy().into_owned());
	let mut panes = Vec::new();
	let mut dirs: Vec<WireDir> = Vec::new();
	let mut push_dir = |path: String, label: String| {
		if dirs.len() >= 8 {
			return;
		}
		let norm = path.trim_end_matches('/').to_owned();
		if norm.is_empty() || phone_cockpit::is_worktree_path(&norm) {
			return;
		}
		if dirs.iter().any(|d| d.path == norm) {
			return;
		}
		dirs.push(WireDir { path: norm, label });
	};
	if let Some(h) = home.clone() {
		push_dir(h, String::from("~"));
	}
	for tab in &app.session.tabs {
		if tab.space != app.session.space {
			continue;
		}
		let leaves = tab.root.leaves();
		let split_count = leaves.len();
		for pane_id in leaves {
			let Some(p) = app.session.pane(pane_id) else {
				continue;
			};
			let cwd = p.dir.path.to_string_lossy().into_owned();
			let cwd_label = phone_cockpit::short_dir_label(&cwd, home.as_deref());
			push_dir(cwd.clone(), cwd_label);
			let agent = if p.is_agent() {
				String::from("agy")
			} else {
				String::new()
			};
			panes.push(WirePane {
				id: pane_id,
				label: p.label(),
				cwd,
				busy: p.busy() || p.working() || p.agent.pending,
				attaches: p.is_agent() || super::surface::attaches(p),
				agent,
				split_count,
			});
			if panes.len() >= 10 {
				break;
			}
		}
		if panes.len() >= 10 {
			break;
		}
	}
	for q in app.phone_ui.cockpit.cached_quick_dirs() {
		push_dir(q.path.clone(), q.label.clone());
	}
	drop(push_dir);

	let payload = WireTargets { connected, panes, dirs };
	let Ok(json) = serde_json::to_string(&payload) else {
		return;
	};
	if app.phone_ui.overlay.last_targets_json == json {
		return;
	}
	app.phone_ui.overlay.last_targets_json = json.clone();
	device_bridge::overlay_update_targets(&json);
}

#[cfg(target_os = "android")]
fn flush_pending_quic_attachments(app: &mut Tern) {
	if app.phone_ui.overlay.pending_quic_images.is_empty() {
		return;
	}
	let now = Instant::now();
	let mut remaining = Vec::new();
	let pending = std::mem::take(&mut app.phone_ui.overlay.pending_quic_images);
	for item in pending {
		if now.duration_since(item.created_at).as_secs() > 30 {
			continue;
		}
		let ready = app
			.session
			.pane(item.pane_id)
			.is_some_and(super::surface::attaches);
		if ready {
			for (mime, bytes) in item.attachments {
				app.paste_into(item.pane_id, "", vec![(mime, bytes)]);
			}
		} else if app.session.pane(item.pane_id).is_some() {
			remaining.push(item);
		}
	}
	app.phone_ui.overlay.pending_quic_images = remaining;
}

#[cfg(target_os = "android")]
fn drain_replies(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let mut replies = Vec::new();
	if let Some(rx) = &app.phone_ui.overlay.reply_rx {
		while let Ok(r) = rx.try_recv() {
			replies.push(r);
		}
	}
	for msg in replies {
		match msg {
			OverlayReply::Stt { epoch, res } => {
				if epoch != app.phone_ui.overlay.stt_epoch {
					continue;
				}
				match res {
					Ok(stt) => {
						let text = stt.text.trim();
						if stt.no_speech || text.is_empty() {
							device_bridge::overlay_deliver_voice_draft("", "Речь не распознана");
						} else {
							if let Some(id) = stt.history_id.filter(|s| !s.trim().is_empty()) {
								app.phone_ui.overlay.pending_feedback_id = Some(id);
								app.phone_ui.overlay.pending_feedback_base = text.to_owned();
							}
							device_bridge::overlay_deliver_voice_draft(text, "");
						}
					},
					Err(err) => {
						device_bridge::overlay_deliver_voice_draft("", &err);
					},
				}
			},
			OverlayReply::Enhance { req_id, epoch, res } => {
				if epoch != app.phone_ui.overlay.enhance_epoch {
					continue;
				}
				match res {
					Ok(rw) => {
						let text = rw.text.trim();
						if text.is_empty() {
							device_bridge::overlay_deliver_enhance_result(
								req_id,
								"",
								"Не удалось улучшить",
							);
						} else {
							if let Some(id) = rw.history_id.filter(|s| !s.trim().is_empty()) {
								app.phone_ui.overlay.pending_feedback_id = Some(id);
								app.phone_ui.overlay.pending_feedback_base = text.to_owned();
							}
							device_bridge::overlay_deliver_enhance_result(req_id, text, "");
						}
					},
					Err(err) => {
						device_bridge::overlay_deliver_enhance_result(req_id, "", &err);
					},
				}
			},
			OverlayReply::Handoff { req_id, res } => match res {
				Ok(msg) => device_bridge::overlay_deliver_handoff_result(req_id, true, &msg),
				Err(err) => device_bridge::overlay_deliver_handoff_result(req_id, false, &err),
			},
			OverlayReply::Outbox { req_id, idempotency_key, res } => match res {
				Ok(msg) => {
					device_bridge::overlay_deliver_outbox_result(req_id, &idempotency_key, true, &msg);
					device_bridge::overlay_update_status(&msg, "", false, true);
				},
				Err(err) => {
					device_bridge::overlay_deliver_outbox_result(req_id, &idempotency_key, false, &err);
				},
			},
			OverlayReply::Targets { res } => {
				if let Ok(targets) = res {
					phone_cockpit::apply_workspace_targets(app, targets);
				}
			},
			OverlayReply::Recall { req_id, res } => match res {
				Ok(entries) => {
					let json = serialize_recall_entries(&entries);
					device_bridge::overlay_deliver_recall_entries(req_id, &json, "");
				},
				Err(err) => {
					device_bridge::overlay_deliver_recall_entries(req_id, "[]", &err);
				},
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
	let (endpoint, bearer) = match resolve_companion(app) {
		Ok(v) => v,
		Err(err) => {
			device_bridge::overlay_deliver_voice_draft("", &err);
			return;
		},
	};
	let Some(tx) = ensure_channel(app) else {
		return;
	};
	app.phone_ui.overlay.stt_epoch = app.phone_ui.overlay.stt_epoch.wrapping_add(1);
	let epoch = app.phone_ui.overlay.stt_epoch;
	let wake = app.session.waker();
	let _ = stencil_thread::Builder::new("tern-overlay-stt", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::transcribe_pcm16_opts(&endpoint, &bearer, &pcm, None, Some(epoch));
			let _ = tx.send(OverlayReply::Stt { epoch, res });
			wake.wake();
		},
	);
}

#[cfg(target_os = "android")]
fn drain_enhance_requests(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let reqs = device_bridge::take_overlay_enhance_reqs();
	let Some(req) = reqs.into_iter().last() else {
		return;
	};
	let draft = req.text.trim().to_owned();
	if draft.is_empty() {
		device_bridge::overlay_deliver_enhance_result(req.req_id, "", "Пустой черновик");
		return;
	}
	let (endpoint, bearer) = match resolve_companion(app) {
		Ok(v) => v,
		Err(err) => {
			device_bridge::overlay_deliver_enhance_result(req.req_id, "", &err);
			return;
		},
	};
	let Some(tx) = ensure_channel(app) else {
		return;
	};
	app.phone_ui.overlay.enhance_epoch = app.phone_ui.overlay.enhance_epoch.wrapping_add(1);
	let epoch = app.phone_ui.overlay.enhance_epoch;
	let mode = match req.mode.trim() {
		"code_prompt" => "code_prompt",
		_ => "ru_chat",
	};
	let recent_summary = {
		let s = req.recent_summary.trim();
		if s.is_empty() {
			None
		} else {
			Some(s.chars().take(320).collect::<String>())
		}
	};
	let ctx = RewriteContext {
		repo:             None,
		cwd:              None,
		branch:           None,
		harness:          Some(String::from("carly")),
		pane_title:       None,
		recent_summary,
		mode:             Some(String::from(mode)),
		vanished_context: None,
	};
	let req_id = req.req_id;
	let wake = app.session.waker();
	let _ = stencil_thread::Builder::new("tern-overlay-enhance", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::rewrite_prompt(
				&endpoint,
				&bearer,
				&draft,
				RewriteMode::Enhance,
				Some(&ctx),
			);
			let _ = tx.send(OverlayReply::Enhance { req_id, epoch, res });
			wake.wake();
		},
	);
}

#[cfg(target_os = "android")]
fn drain_handoff_requests(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let reqs = device_bridge::take_overlay_handoff_reqs();
	for req in reqs {
		let (endpoint, bearer) = match resolve_companion(app) {
			Ok(v) => v,
			Err(err) => {
				device_bridge::overlay_deliver_handoff_result(req.req_id, false, &err);
				continue;
			},
		};
		let Some(tx) = ensure_channel(app) else {
			continue;
		};
		let req_id = req.req_id;
		let kind = if req.kind.trim().is_empty() {
			String::from("open_and_analyze")
		} else {
			req.kind.trim().to_owned()
		};
		let title = req.title.trim().chars().take(120).collect::<String>();
		let text = req.text.trim().chars().take(4000).collect::<String>();
		let url = {
			let u = req.url.trim();
			if u.is_empty() { None } else { Some(u.to_owned()) }
		};
		let prompt = {
			let p = req.prompt.trim();
			if p.is_empty() { None } else { Some(p.to_owned()) }
		};
		let wake = app.session.waker();
		let _ = stencil_thread::Builder::new("tern-overlay-handoff", stencil_thread::Qos::User)
			.spawn(move || {
				let payload = HandoffPushReq {
					target:        "desktop",
					kind:          &kind,
					title:         &title,
					text:          &text,
					url:           url.as_deref(),
					prompt:        prompt.as_deref(),
					repo:          None,
					source_device: Some("android"),
				};
				let res = companion::handoff_push(&endpoint, &bearer, &payload)
					.map(|_| String::from("Отправлено на комп"));
				let _ = tx.send(OverlayReply::Handoff { req_id, res });
				wake.wake();
			});
	}
}

#[cfg(target_os = "android")]
fn drain_outbox_requests(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let reqs = device_bridge::take_overlay_outbox_reqs();
	for req in reqs {
		let connected = is_current_host_connected(app);

		// 1. Direct OSC 5522 delivery to an existing idle Desktop pane (delivery-time busy check!).
		if req.target_mode == "pane" && req.target_pane_id != 0 && connected {
			let pane_idle = app.session.pane(req.target_pane_id).is_some_and(|p| {
				!p.busy()
					&& !p.working()
					&& !p.agent.pending
					&& p.exited.is_none()
					&& (p.is_agent() || super::surface::attaches(p))
			});
			if pane_idle {
				let prev_focus = app.session.focus_id();
				for att in &req.attachments {
					app.paste_into(
						req.target_pane_id,
						"",
						vec![(att.mime.clone(), att.bytes.clone())],
					);
				}
				let body = compose_overlay_prompt(&req.prompt, &req.text);
				if !body.is_empty() {
					app.session.focus(req.target_pane_id);
					if !super::composer::insert_in_pane(app, req.target_pane_id, &body) {
						app.paste_into(req.target_pane_id, &body, Vec::new());
					}
					if req.auto_submit {
						let _ = super::composer::send_submit_enter(app, req.target_pane_id);
					}
					if let Some(prev) = prev_focus {
						app.session.focus(prev);
					}
				}
				app.render();
				device_bridge::overlay_deliver_outbox_result(
					req.req_id,
					&req.idempotency_key,
					true,
					"Доставлено ✓",
				);
				device_bridge::overlay_update_status("Доставлено ✓", "", false, true);
				continue;
			}
		}

		// 2. Direct QUIC agent spawn (preserves ALL images via PendingQuicAttachment OSC 5522!).
		if req.kind == "agent_spawn" && connected {
			let known_home = phone_cockpit::infer_host_home(app)
				.map(|p| p.to_string_lossy().into_owned());
			let cwd = if !req.target_cwd.trim().is_empty() {
				PathBuf::from(req.target_cwd.trim())
			} else {
				known_home
					.as_deref()
					.map(PathBuf::from)
					.unwrap_or_else(|| app.session.start_dir())
			};
			let placement = if req.target_mode == "split" {
				AgentPlacement::Split
			} else {
				AgentPlacement::NewTab
			};
			let agent_id = if req.agent.eq_ignore_ascii_case("omp") { "omp" } else { "agy" };
			let command = phone_cockpit::agent_command_for_dir(agent_id, &cwd, known_home.as_deref());
			let body = compose_overlay_prompt(&req.prompt, &req.text);
			let images: Vec<(String, Vec<u8>)> = req
				.attachments
				.iter()
				.map(|a| (a.mime.clone(), a.bytes.clone()))
				.collect();
			let prev_focus = app.session.focus_id();

			let spawned = if body.is_empty() {
				Ok(app.session.new_agent(cwd, command, Some(placement)))
			} else {
				crate::plugins::ops::agents::start(
					app,
					cwd,
					Some(command),
					body,
					Some(placement),
					false,
				)
			};
			match spawned {
				Ok(pane_id) => {
					if !images.is_empty() {
						app.phone_ui.overlay.pending_quic_images.push(PendingQuicAttachment {
							pane_id,
							created_at: Instant::now(),
							attachments: images,
						});
						flush_pending_quic_attachments(app);
					}
					if let Some(prev) = prev_focus {
						app.session.focus(prev);
					}
					app.render();
					let msg = if req.attachments.is_empty() {
						String::from("Доставлено ✓")
					} else {
						format!("Доставлено · {} фото ✓", req.attachments.len())
					};
					device_bridge::overlay_deliver_outbox_result(
						req.req_id,
						&req.idempotency_key,
						true,
						&msg,
					);
					device_bridge::overlay_update_status(&msg, "", false, true);
					continue;
				},
				Err(_) => {
					// Fall through to companion handoff below.
				},
			}
		}

		// 3. Multimodal Companion v2 handoff (POST /v1/handoff + binary attachments,
		//    idempotency-deduplicated; automatically retried via OutboxStore on failure).
		let (endpoint, bearer) = match resolve_companion(app) {
			Ok(v) => v,
			Err(err) => {
				device_bridge::overlay_deliver_outbox_result(
					req.req_id,
					&req.idempotency_key,
					false,
					&err,
				);
				continue;
			},
		};
		let Some(tx) = ensure_channel(app) else {
			continue;
		};
		let req_id = req.req_id;
		let idem = req.idempotency_key.clone();
		let kind = if req.kind.trim().is_empty() {
			String::from("open_and_analyze")
		} else {
			req.kind.trim().to_owned()
		};
		let title = req.title.trim().chars().take(120).collect::<String>();
		let text = req.text.trim().chars().take(4000).collect::<String>();
		let url = (!req.url.trim().is_empty()).then(|| req.url.trim().to_owned());
		let prompt = (!req.prompt.trim().is_empty()).then(|| req.prompt.trim().to_owned());
		let target_mode = (!req.target_mode.trim().is_empty())
			.then(|| req.target_mode.trim().to_owned());
		let target_pane_id = (req.target_pane_id != 0).then(|| req.target_pane_id.to_string());
		let target_cwd = (!req.target_cwd.trim().is_empty())
			.then(|| req.target_cwd.trim().to_owned());
		let agent = if req.agent.eq_ignore_ascii_case("omp") {
			String::from("omp")
		} else {
			String::from("agy")
		};
		let auto_submit = req.auto_submit;
		let attachments = req.attachments;
		let wake = app.session.waker();
		let _ = stencil_thread::Builder::new("tern-overlay-outbox", stencil_thread::Qos::User)
			.spawn(move || {
				let payload = PostHandoffReq {
					target:          Some(String::from("desktop")),
					kind:            Some(kind),
					title:           Some(title),
					text:            Some(text),
					url,
					prompt,
					repo:            None,
					source_device:   Some(String::from("android")),
					idempotency_key: Some(idem.clone()),
					source:          Some(String::from("android")),
					target_mode,
					target_pane_id,
					target_cwd,
					agent:           Some(agent),
					auto_submit:     Some(auto_submit),
					origin:          None,
					locked_numbers:  Vec::new(),
				};
				let res = (|| -> Result<String, String> {
					let resp = companion::post_handoff(&endpoint, &bearer, &payload)?;
					let existing_count = resp.item.attachments.len();
					let total_atts = attachments.len();
					for (idx, att) in attachments.iter().enumerate() {
						if resp.deduplicated && idx < existing_count {
							continue;
						}
						companion::upload_handoff_attachment(
							&endpoint,
							&bearer,
							&resp.item.id,
							&att.name,
							&att.mime,
							&att.bytes,
						)?;
					}
					if total_atts > 0 {
						Ok(format!("Доставлено · {total_atts} фото ✓"))
					} else {
						Ok(String::from("Доставлено ✓"))
					}
				})();
				let _ = tx.send(OverlayReply::Outbox {
					req_id,
					idempotency_key: idem,
					res,
				});
				wake.wake();
			});
	}
}

#[cfg(target_os = "android")]
fn compose_overlay_prompt(prompt: &str, shared_text: &str) -> String {
	let mut out = String::new();
	if !prompt.trim().is_empty() {
		out.push_str(prompt.trim());
	}
	if !shared_text.trim().is_empty() && shared_text.trim() != prompt.trim() {
		if !out.is_empty() {
			out.push_str("\n\nКонтекст:\n");
		}
		out.push_str(shared_text.trim());
	}
	out
}

#[cfg(target_os = "android")]
fn drain_recall_requests(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let reqs = device_bridge::take_overlay_recall_reqs();
	let Some(req) = reqs.into_iter().last() else {
		return;
	};
	let (endpoint, bearer) = match resolve_companion(app) {
		Ok(v) => v,
		Err(err) => {
			device_bridge::overlay_deliver_recall_entries(req.req_id, "[]", &err);
			return;
		},
	};
	let Some(tx) = ensure_channel(app) else {
		return;
	};
	let req_id = req.req_id;
	let wake = app.session.waker();
	let _ = stencil_thread::Builder::new("tern-overlay-recall", stencil_thread::Qos::User).spawn(
		move || {
			let res = companion::ring_recent(&endpoint, &bearer, 15).map(|r| r.entries);
			let _ = tx.send(OverlayReply::Recall { req_id, res });
			wake.wake();
		},
	);
}

#[cfg(target_os = "android")]
fn flush_overlay_feedback_if_edited(app: &mut Tern, submitted_prompt: &str) {
	let Some(history_id) = app.phone_ui.overlay.pending_feedback_id.take() else {
		return;
	};
	let base = std::mem::take(&mut app.phone_ui.overlay.pending_feedback_base);
	let final_text = submitted_prompt.trim();
	if final_text.is_empty() || final_text == base.trim() {
		return;
	}
	let Ok((endpoint, bearer)) = resolve_companion(app) else {
		return;
	};
	let user_final = final_text.to_owned();
	let _ = stencil_thread::Builder::new("tern-overlay-feedback", stencil_thread::Qos::Background)
		.spawn(move || {
			let _ = companion::submit_voice_feedback(&endpoint, &bearer, &history_id, &user_final);
		});
}

#[cfg(target_os = "android")]
fn drain_actions(app: &mut Tern) {
	use stencil_platform::android::device_bridge;

	let actions = device_bridge::take_overlay_actions();
	for act in actions {
		flush_overlay_feedback_if_edited(app, &act.prompt);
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

	let raw_ctx = stencil_platform::android_bridge::overlay_capture_context_json();
	let target = parse_overlay_context_target(&raw_ctx, Some(prompt));

	match super::carly::ask_from_overlay_with_target(app, text, attached, target) {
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

	let known_home = phone_cockpit::infer_host_home(app).map(|p| p.to_string_lossy().into_owned());
	let cwd = app
		.session
		.focus_id()
		.and_then(|id| app.session.pane(id))
		.map(|p| p.dir.path.clone())
		.filter(|p| !p.as_os_str().is_empty())
		.or_else(|| known_home.as_deref().map(PathBuf::from))
		.unwrap_or_else(|| PathBuf::from("/"));
	let command = phone_cockpit::agent_command_for_dir(cmd, &cwd, known_home.as_deref());

	// Preserve every shared/captured image as binary OSC 5522 payload — NEVER drop them!
	let mut images: Vec<(String, Vec<u8>)> = Vec::new();
	for path in image_paths {
		if let Ok(bytes) = std::fs::read(path)
			&& !bytes.is_empty()
		{
			images.push((mime_for_path(path).to_owned(), bytes));
		}
	}

	let full_prompt = compose_overlay_prompt(prompt, shared_text);
	if full_prompt.trim().is_empty() && images.is_empty() {
		device_bridge::overlay_update_status("Пустой промпт — введи задачу", "", false, false);
		return;
	}

	let prev_focus = app.session.focus_id();
	let spawned = if full_prompt.trim().is_empty() {
		Ok(app.session.new_agent(cwd, command, Some(AgentPlacement::NewTab)))
	} else {
		crate::plugins::ops::agents::start(
			app,
			cwd,
			Some(command),
			full_prompt,
			Some(AgentPlacement::NewTab),
			false,
		)
	};

	match spawned {
		Ok(pane_id) => {
			let img_count = images.len();
			if !images.is_empty() {
				app.phone_ui.overlay.pending_quic_images.push(PendingQuicAttachment {
					pane_id,
					created_at: Instant::now(),
					attachments: images,
				});
				flush_pending_quic_attachments(app);
			}
			// Only remove temp share copies AFTER the images were safely queued in RAM.
			for path in image_paths {
				let _ = std::fs::remove_file(path);
			}
			if let Some(prev) = prev_focus {
				app.session.focus(prev);
			}
			let host_name = app.phone_ui.overlay.configured_host.clone();
			let msg = if img_count > 0 {
				format!("Вкладка {label} ({img_count} фото) создана на {host_name} ✓")
			} else {
				format!("Вкладка {label} создана на {host_name} ✓")
			};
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
		let (clean, _) = split_spotlight_marker(&reply);
		device_bridge::overlay_update_status(&format!("Ошибка Carly: {err}"), &clean, false, true);
		return;
	}
	let changed = reply != app.phone_ui.overlay.last_reply || (!done != app.phone_ui.overlay.last_busy);
	if !changed && !done {
		return;
	}
	app.phone_ui.overlay.last_reply = reply.clone();
	app.phone_ui.overlay.last_busy = !done;
	let (clean_reply, spotlight) = split_spotlight_marker(&reply);
	if done {
		app.phone_ui.overlay.active_turn = None;
		if let Some(sp) = spotlight {
			// Pass the parsed marker cleanly through the reply payload so the
			// overlay card enables its Ember "Показать" chip without flashing raw tags.
			let _ = sp;
		}
		device_bridge::overlay_update_status("Carly ответила ✓", &reply, false, true);
	} else {
		let st = if clean_reply.is_empty() { "Carly думает…" } else { "Carly отвечает…" };
		device_bridge::overlay_update_status(st, &clean_reply, true, false);
	}
}

/// Parsed `[[spotlight:x,y,w,h|caption]]` highlight directive from Carly.
#[derive(Clone, Debug, PartialEq)]
#[allow(dead_code, reason = "used on android and unit tests")]
pub(crate) struct SpotlightMarker {
	pub x:       f32,
	pub y:       f32,
	pub w:       f32,
	pub h:       f32,
	pub caption: String,
}

/// Strips any complete or in-flight `[[spotlight:...]]` directive from visible
/// reply text and returns the parsed marker when complete and valid.
#[allow(dead_code, reason = "used on android and unit tests")]
pub(crate) fn split_spotlight_marker(raw: &str) -> (String, Option<SpotlightMarker>) {
	let Some(start) = raw.find("[[spotlight:") else {
		return (raw.to_owned(), None);
	};
	let before = raw[..start].trim_end();
	let rest = &raw[start + "[[spotlight:".len()..];
	let Some(end) = rest.find("]]") else {
		// Incomplete streaming tag: hide trailing partial marker cleanly.
		return (before.to_owned(), None);
	};
	let inner = &rest[..end];
	let after = rest[end + 2..].trim_start();
	let mut clean = String::from(before);
	if !after.is_empty() {
		if !clean.is_empty() {
			clean.push('\n');
		}
		clean.push_str(after);
	}
	let marker = parse_spotlight_inner(inner);
	(clean, marker)
}

#[allow(dead_code, reason = "used on android and unit tests")]
fn parse_spotlight_inner(inner: &str) -> Option<SpotlightMarker> {
	let (coords, caption) = match inner.split_once('|') {
		Some((c, cap)) => (c.trim(), cap.trim()),
		None => (inner.trim(), ""),
	};
	let mut nums = coords.split(',').filter_map(|p| p.trim().parse::<f32>().ok());
	let x = nums.next()?;
	let y = nums.next()?;
	let w = nums.next()?;
	let h = nums.next()?;
	if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
		return None;
	}
	if w <= 0.01 || h <= 0.01 {
		return None;
	}
	Some(SpotlightMarker {
		x:       x.clamp(0.0, 0.96),
		y:       y.clamp(0.0, 0.96),
		w:       w.clamp(0.04, 1.0),
		h:       h.clamp(0.03, 1.0),
		caption: caption.chars().take(64).collect(),
	})
}

#[cfg(target_os = "android")]
fn serialize_recall_entries(entries: &[RingEntry]) -> String {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct WireEntry<'a> {
		id:       &'a str,
		slot:     &'a str,
		title:    &'a str,
		text:     &'a str,
		age_sec:  u64,
		vanished: bool,
	}
	let list: Vec<WireEntry<'_>> = entries
		.iter()
		.map(|e| WireEntry {
			id:       &e.id,
			slot:     &e.slot,
			title:    &e.title,
			text:     &e.text,
			age_sec:  e.age_sec,
			vanished: e.vanished,
		})
		.collect();
	serde_json::to_string(&list).unwrap_or_else(|_| String::from("[]"))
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

/// Parses the JSON emitted by Android `OverlayActionsHelper.buildContextJson`
/// into a structured [`tern_carly::ContextTarget`]. Fails closed (`None`) when
/// the device is locked, JSON is malformed, or all contextual fields are empty.
#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
pub(super) fn parse_overlay_context_target(
	raw_json: &str,
	prompt_hint: Option<&str>,
) -> Option<tern_carly::ContextTarget> {
	let trimmed = raw_json.trim();
	if trimmed.is_empty() {
		return None;
	}
	let v: serde_json::Value = serde_json::from_str(trimmed).ok()?;
	if v.get("locked").and_then(serde_json::Value::as_bool) == Some(true) {
		return None;
	}
	let str_field = |key: &str| {
		v.get(key)
			.and_then(serde_json::Value::as_str)
			.map(str::trim)
			.unwrap_or_default()
			.to_owned()
	};
	let source_app = str_field("packageName");
	let mut window_title = str_field("windowTitle");
	let target_label = str_field("targetLabel");
	if window_title.is_empty() && !target_label.is_empty() {
		window_title = target_label;
	} else if !window_title.is_empty()
		&& !target_label.is_empty()
		&& !window_title.eq_ignore_ascii_case(&target_label)
	{
		window_title = format!("{window_title} · {target_label}");
	}
	let focused_snippet = str_field("focusedText");
	let pane_id = v
		.get("targetPaneId")
		.and_then(serde_json::Value::as_u64)
		.filter(|&id| id > 0);
	if source_app.is_empty()
		&& window_title.is_empty()
		&& focused_snippet.is_empty()
		&& pane_id.is_none()
	{
		return None;
	}
	let action_hint = prompt_hint
		.map(str::trim)
		.filter(|s| !s.is_empty() && tern_carly::prompt::canonical_action_hint(s) != "custom")
		.map(str::to_owned);
	Some(tern_carly::ContextTarget {
		source_app,
		window_title,
		focused_snippet,
		pane_id,
		action_hint,
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_and_strips_complete_spotlight_marker() {
		let raw = "В итог скрыто добавили подписку за 1 490 ₽.\n[[spotlight:0.06,0.42,0.88,0.09|Автопродление Плюс]]";
		let (clean, marker) = split_spotlight_marker(raw);
		assert_eq!(clean, "В итог скрыто добавили подписку за 1 490 ₽.");
		let m = marker.expect("parsed spotlight");
		assert!((m.x - 0.06).abs() < 1e-4);
		assert!((m.y - 0.42).abs() < 1e-4);
		assert!((m.w - 0.88).abs() < 1e-4);
		assert!((m.h - 0.09).abs() < 1e-4);
		assert_eq!(m.caption, "Автопродление Плюс");
	}

	#[test]
	fn hides_incomplete_streaming_spotlight_marker() {
		let raw = "Нашла расхождение.\n[[spotlight:0.1,0.4";
		let (clean, marker) = split_spotlight_marker(raw);
		assert_eq!(clean, "Нашла расхождение.");
		assert!(marker.is_none());
	}

	#[test]
	fn parses_android_overlay_context_json_and_fails_closed_when_locked() {
		let json = r#"{"packageName":"com.radolyn.ayugram","windowTitle":"G2 Dev","focusedText":"Проверь 2x тап","timestampMs":1700000000000,"locked":false,"hasScreenshot":true,"targetPaneId":14,"targetLabel":"Astra"}"#;
		let target = parse_overlay_context_target(json, Some("объясни")).expect("parsed target");
		assert_eq!(target.source_app, "com.radolyn.ayugram");
		assert_eq!(target.window_title, "G2 Dev · Astra");
		assert_eq!(target.focused_snippet, "Проверь 2x тап");
		assert_eq!(target.pane_id, Some(14));
		assert_eq!(target.action_hint.as_deref(), Some("объясни"));

		// Free-form prompt is not misclassified as a canonical action_hint.
		let free = parse_overlay_context_target(json, Some("Что это за ошибка?")).unwrap();
		assert_eq!(free.action_hint, None);

		// Locked phone MUST fail closed even if payload carries text.
		let locked = r#"{"packageName":"com.radolyn.ayugram","windowTitle":"Secret","focusedText":"Private","locked":true,"targetPaneId":14,"targetLabel":"Astra"}"#;
		assert_eq!(parse_overlay_context_target(locked, Some("объясни")), None);

		// Empty / malformed payloads return None.
		let empty = r#"{"packageName":"","windowTitle":"","focusedText":"","locked":false,"targetPaneId":0,"targetLabel":""}"#;
		assert_eq!(parse_overlay_context_target(empty, None), None);
		assert_eq!(parse_overlay_context_target("", None), None);
		assert_eq!(parse_overlay_context_target("{bad", None), None);
	}
}
