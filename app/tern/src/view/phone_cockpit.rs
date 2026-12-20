//! Personal Mobile Cockpit inside the single Tern Android APK:
//!
//! - Quick mode launcher (`tern://cockpit`, `tern://voice`, or drawer button):
//!   1. **Новая сессия** — pick project/worktree from `tern-companion`, choose
//!      `omp` or `agy`, dictate via GigaAM (`POST /v1/stt`) or type a prompt,
//!      and start the agent on the connected PC.
//!   2. **Внимание** — jump straight to waiting agent questions/approvals.
//!   3. **GitLab Релиз** — browse open MRs & worktree branches, inspect diffs,
//!      jump into Tern's native Git Review or LSP-backed file editor, and run
//!      hardware-biometric signed `push-mr` → `merge` (to `dev`) → `create_tag`
//!      → `pipeline` → `play_job`.
//!
//! All host requests travel over Tern's authenticated QUIC [`PageProxy`] to
//! `127.0.0.1:7390` (`tern-companion`), with Bearer credentials kept in
//! `stencil_secrets` and per-action ECDSA P-256 signatures generated in Android
//! Keystore via `BiometricPrompt`.

use std::path::PathBuf;

use stencil_git::repos::Place;
use stencil_kit::{ToastLevel, toast_level};
use stencil_ui::{NodeId, TimerId, ui};
use tern_icons::Icon;

use super::{
	Tern,
	companion::{
		self, Credentials, Endpoint, HealthResp, MergeResp, MrDiffResp, MrSummary,
		PipelineDetailResp, ProjectInfo, TagResp,
	},
	file::{FileRef, Open, Where},
	phone,
	phone_sheet::{self, Detent, Row, Spec, Tile},
	touch::{self, Haptic},
};
use crate::{
	session::hosts::HostId,
	settings::{AgentPlacement, RemoteLocalhost},
};

/// Stylesheet loaded alongside `phone.css`.
pub(super) const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/phone-cockpit.css");

/// Async reply from a background companion / STT / biometric task.
enum Reply {
	Health(Result<HealthResp, String>),
	Projects(Result<Vec<ProjectInfo>, String>),
	Stt(Result<companion::SttResp, String>),
	Registered(Result<String, String>),
	PairClaimed(Result<companion::PairClaimResp, String>),
	BiometricTest(Result<usize, String>),
	Mrs { repo: String, res: Result<Vec<MrSummary>, String> },
	Diff(Result<MrDiffResp, String>),
	Pushed(Result<companion::PushMrResp, String>),
	Merged { repo: String, iid: u64, res: Result<MergeResp, String> },
	Tagged(Result<TagResp, String>),
	Pipeline(Result<PipelineDetailResp, String>),
	Played { repo: String, pipeline_id: u64, res: Result<companion::PlayJobResp, String> },
}

/// Which agent CLI to spawn for a new session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AgentKind {
	#[default]
	Omp,
	Agy,
}

impl AgentKind {
	const fn command(self) -> &'static str {
		match self {
			Self::Omp => "omp",
			Self::Agy => "agy",
		}
	}

	const fn label(self) -> &'static str {
		match self {
			Self::Omp => "omp",
			Self::Agy => "agy",
		}
	}
}

/// Cockpit state held on [`super::PhoneUi`].
#[derive(Default)]
pub struct Cockpit {
	open:               bool,
	host:               Option<HostId>,
	health:             Option<Result<HealthResp, String>>,
	projects:           Vec<ProjectInfo>,
	projects_err:       Option<String>,
	selected_project:   usize,
	selected_worktree:  usize,
	agent:              AgentKind,
	prompt_draft:       String,
	prompt_node:        Option<NodeId>,
	recording:          bool,
	transcribing:       bool,
	status_line:        Option<String>,
	// Setup form nodes
	pair_code_node:     Option<NodeId>,
	bearer_node:        Option<NodeId>,
	pairing_node:       Option<NodeId>,
	device_node:        Option<NodeId>,
	// GitLab state
	gitlab_repo:        Option<String>,
	mrs:                Vec<MrSummary>,
	mrs_err:            Option<String>,
	active_mr:          Option<MrSummary>,
	active_diff:        Option<MrDiffResp>,
	last_merge:         Option<MergeResp>,
	tag_input_node:     Option<NodeId>,
	tag_draft:          String,
	active_pipeline:    Option<PipelineDetailResp>,
	// Live page slots for in-place refresh
	home_page:          Option<NodeId>,
	session_page:       Option<NodeId>,
	gitlab_page:        Option<NodeId>,
	mr_page:            Option<NodeId>,
	pipeline_page:      Option<NodeId>,
	// Background task channel + UI poll timer
	rx:                 Option<flume::Receiver<Reply>>,
	tx:                 Option<flume::Sender<Reply>>,
	poll_timer:         Option<TimerId>,
}

/// Handles `tern://cockpit`, `tern://voice`, and `tern://cockpit-pair?code=…`
/// deep links (including Quick Settings Tile launches and one-shot pairing).
pub fn open_url(app: &mut Tern, url: &str) -> bool {
	let trimmed = url.trim();
	let (raw_base, raw_query) = trimmed.split_once('?').unwrap_or((trimmed, ""));
	let base = raw_base.to_ascii_lowercase();
	let base = base.trim_end_matches('/');
	if base == "tern://cockpit" {
		open(app, false);
		return true;
	}
	if base == "tern://voice" {
		open(app, true);
		return true;
	}
	if base == "tern://cockpit-pair" {
		let mut code = String::new();
		let mut device = None;
		for pair in raw_query.split('&') {
			if let Some((k, v)) = pair.split_once('=') {
				match k {
					"code" => code = v.trim().to_owned(),
					"device" if !v.trim().is_empty() => device = Some(v.trim().to_owned()),
					_ => {},
				}
			}
		}
		open(app, false);
		if !code.is_empty() {
			claim_pairing_code_direct(app, code, device);
		} else {
			push_setup(app);
		}
		return true;
	}
	false
}

/// Opens the personal Mobile Cockpit bottom sheet. When `start_voice` is true,
/// jumps straight to the New Session composer and starts GigaAM dictation.
pub fn open(app: &mut Tern, start_voice: bool) {
	if !phone::on(app) {
		return;
	}
	phone::close(app);
	ensure_channel(app);
	app.phone_ui.cockpit.open = true;
	app.phone_ui.cockpit.host = Some(app.session.current_host());
	app.phone_ui.cockpit.status_line = None;
	touch::haptic(app, Haptic::Light);

	refresh_health_and_projects(app);

	let host_label = current_host_label(app);
	phone_sheet::open(
		app,
		Spec::new("Кокпит")
			.sub(host_label)
			.class("ck-sheet")
			.skins(&[SHEET])
			.at(Detent::Large),
		|app, parts| {
			app.phone_ui.cockpit.home_page = Some(parts.page);
			render_home(app, parts.page);
			phone_sheet::on_leave(app, |app| {
				on_sheet_closed(app);
			});
		},
	);

	if start_voice {
		push_new_session(app, true);
	}
}

fn on_sheet_closed(app: &mut Tern) {
	let ck = &mut app.phone_ui.cockpit;
	ck.open = false;
	ck.home_page = None;
	ck.session_page = None;
	ck.gitlab_page = None;
	ck.mr_page = None;
	ck.pipeline_page = None;
	ck.prompt_node = None;
	ck.pair_code_node = None;
	ck.bearer_node = None;
	ck.pairing_node = None;
	ck.device_node = None;
	ck.tag_input_node = None;
	if ck.recording {
		ck.recording = false;
		let _ = platform_voice_stop();
	}
}

fn current_host_label(app: &Tern) -> String {
	let id = app.session.current_host();
	app.session
		.host(id)
		.map_or_else(|| String::from("localhost"), |h| h.name.clone())
}

fn resolve_endpoint(app: &Tern) -> Result<Endpoint, String> {
	let host = app.phone_ui.cockpit.host.unwrap_or_else(|| app.session.current_host());
	if let Some(client) = app.session.files_client(host) {
		if let Some(proxy) = client.page_proxy(RemoteLocalhost::Host) {
			return Ok(Endpoint::Proxy(proxy));
		}
		return Err(String::from(
			"Хост не разрешает port forwarding (проверь forward в access.toml)",
		));
	}
	if cfg!(desktop) {
		return Ok(Endpoint::Direct);
	}
	Err(String::from("Нет активного подключения к ПК (подключи хост в Tern)"))
}

fn ensure_channel(app: &mut Tern) {
	if app.phone_ui.cockpit.tx.is_none() {
		let (tx, rx) = flume::unbounded();
		app.phone_ui.cockpit.tx = Some(tx);
		app.phone_ui.cockpit.rx = Some(rx);
	}
	schedule_poll(app);
}

fn schedule_poll(app: &mut Tern) {
	if app.phone_ui.cockpit.poll_timer.is_some() {
		return;
	}
	let body = app.ui.body();
	let timer = app.ui.after_for(body, 120.0, |doc| {
		super::defer(doc, |app| {
			app.phone_ui.cockpit.poll_timer = None;
			drain_replies(app);
			if app.phone_ui.cockpit.open {
				schedule_poll(app);
			}
		});
	});
	app.phone_ui.cockpit.poll_timer = Some(timer);
}

fn spawn_job<F>(app: &mut Tern, name: &str, f: F)
where
	F: FnOnce() -> Reply + Send + 'static,
{
	ensure_channel(app);
	let Some(tx) = app.phone_ui.cockpit.tx.clone() else {
		return;
	};
	let _ = stencil_thread::Builder::new(name, stencil_thread::Qos::User).spawn(move || {
		let reply = f();
		let _ = tx.send(reply);
	});
}

fn refresh_health_and_projects(app: &mut Tern) {
	let endpoint = match resolve_endpoint(app) {
		Ok(ep) => ep,
		Err(err) => {
			app.phone_ui.cockpit.health = Some(Err(err.clone()));
			app.phone_ui.cockpit.projects_err = Some(err);
			redraw_active(app);
			return;
		},
	};
	let ep_h = endpoint.clone();
	spawn_job(app, "tern-ck-health", move || Reply::Health(companion::health(&ep_h)));

	let creds = Credentials::load();
	if creds.bearer.is_empty() {
		app.phone_ui.cockpit.projects_err =
			Some(String::from("Нужен Bearer токен (открой Настройка / Биометрия)"));
		return;
	}
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-projects", move || {
		Reply::Projects(companion::projects(&endpoint, &bearer))
	});
}

fn drain_replies(app: &mut Tern) {
	let mut received = Vec::new();
	if let Some(rx) = &app.phone_ui.cockpit.rx {
		while let Ok(msg) = rx.try_recv() {
			received.push(msg);
		}
	}
	if received.is_empty() {
		return;
	}
	for msg in received {
		handle_reply(app, msg);
	}
	redraw_active(app);
}

fn handle_reply(app: &mut Tern, msg: Reply) {
	match msg {
		Reply::Health(res) => {
			app.phone_ui.cockpit.health = Some(res);
		},
		Reply::Projects(Ok(list)) => {
			app.phone_ui.cockpit.projects = list;
			app.phone_ui.cockpit.projects_err = None;
			if app.phone_ui.cockpit.selected_project >= app.phone_ui.cockpit.projects.len() {
				app.phone_ui.cockpit.selected_project = 0;
				app.phone_ui.cockpit.selected_worktree = 0;
			}
		},
		Reply::Projects(Err(err)) => {
			app.phone_ui.cockpit.projects_err = Some(err);
		},
		Reply::Stt(Ok(stt)) => {
			app.phone_ui.cockpit.transcribing = false;
			let text = stt.text.trim();
			if !text.is_empty() {
				if !app.phone_ui.cockpit.prompt_draft.trim().is_empty() {
					app.phone_ui.cockpit.prompt_draft.push(' ');
				}
				app.phone_ui.cockpit.prompt_draft.push_str(text);
				if let Some(node) = app.phone_ui.cockpit.prompt_node {
					app.ui
						.set_input_value(node, &app.phone_ui.cockpit.prompt_draft);
				}
				touch::haptic(app, Haptic::Success);
				toast_level(
					&mut app.ui,
					ToastLevel::Info,
					"GigaAM",
					&format!("{} мс · {} симв.", stt.inference_ms, text.chars().count()),
				);
			} else {
				toast_level(&mut app.ui, ToastLevel::Info, "GigaAM", "Речь не распознана");
			}
		},
		Reply::Stt(Err(err)) => {
			app.phone_ui.cockpit.transcribing = false;
			touch::haptic(app, Haptic::Error);
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка GigaAM", &err);
		},
		Reply::Registered(Ok(device_id)) => {
			touch::haptic(app, Haptic::Success);
			app.phone_ui.cockpit.status_line =
				Some(format!("Ключ устройства '{device_id}' зарегистрирован"));
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				"Биометрия подключена",
				&format!("Устройство {device_id} готово к подписи GitLab"),
			);
			refresh_health_and_projects(app);
		},
		Reply::Registered(Err(err)) => {
			touch::haptic(app, Haptic::Error);
			app.phone_ui.cockpit.status_line = Some(err.clone());
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка регистрации", &err);
		},
		Reply::PairClaimed(Ok(resp)) => {
			let creds = Credentials {
				bearer:    resp.bearer_token,
				device_id: resp.device_id.clone(),
			};
			match creds.save() {
				Ok(()) => {
					touch::haptic(app, Haptic::Success);
					app.phone_ui.cockpit.status_line = Some(format!(
						"Устройство '{}' привязано (Bearer + ключ P-256)",
						resp.device_id
					));
					app.phone_ui.cockpit.projects_err = None;
					toast_level(
						&mut app.ui,
						ToastLevel::Info,
						"Привязано!",
						&format!("{} · Bearer и ключ P-256 сохранены", resp.device_id),
					);
					refresh_health_and_projects(app);
				},
				Err(err) => {
					touch::haptic(app, Haptic::Error);
					toast_level(&mut app.ui, ToastLevel::Error, "Ошибка Keystore", &err);
				},
			}
		},
		Reply::PairClaimed(Err(err)) => {
			touch::haptic(app, Haptic::Error);
			app.phone_ui.cockpit.status_line = Some(err.clone());
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка привязки по коду", &err);
		},
		Reply::BiometricTest(Ok(sig_len)) => {
			touch::haptic(app, Haptic::Success);
			app.phone_ui.cockpit.status_line =
				Some(format!("Отпечаток работает (подпись ECDSA P-256 · {sig_len} байт)"));
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				"Отпечаток подтверждён",
				&format!("Аппаратная подпись P-256 OK ({sig_len} B)"),
			);
		},
		Reply::BiometricTest(Err(err)) => {
			touch::haptic(app, Haptic::Error);
			app.phone_ui.cockpit.status_line = Some(err.clone());
			toast_level(&mut app.ui, ToastLevel::Error, "Тест биометрии", &err);
		},
		Reply::Mrs { repo, res } => match res {
			Ok(list) => {
				app.phone_ui.cockpit.gitlab_repo = Some(repo);
				app.phone_ui.cockpit.mrs = list;
				app.phone_ui.cockpit.mrs_err = None;
			},
			Err(err) => {
				app.phone_ui.cockpit.mrs_err = Some(err);
			},
		},
		Reply::Diff(Ok(diff)) => {
			app.phone_ui.cockpit.active_diff = Some(diff);
		},
		Reply::Diff(Err(err)) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка diff", &err);
		},
		Reply::Pushed(Ok(pushed)) => {
			touch::haptic(app, Haptic::Success);
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				if pushed.created { "MR создан" } else { "Ветка запушена" },
				&format!("!{} · {}", pushed.mr.iid, pushed.branch),
			);
			let mr = pushed.mr;
			push_mr_detail(app, mr);
		},
		Reply::Pushed(Err(err)) => {
			touch::haptic(app, Haptic::Error);
			toast_level(&mut app.ui, ToastLevel::Error, "Push / MR отклонён", &err);
		},
		Reply::Merged { repo, iid, res } => match res {
			Ok(merged) => {
				touch::haptic(app, Haptic::Success);
				let tag = merged
					.suggested_next_tag
					.clone()
					.unwrap_or_else(|| String::from("release-0.0.1"));
				app.phone_ui.cockpit.tag_draft = tag;
				app.phone_ui.cockpit.last_merge = Some(merged);
				toast_level(
					&mut app.ui,
					ToastLevel::Info,
					"MR смержен в dev",
					&format!("{repo}!{iid} · проверь dev HEAD и создай релиз-тег"),
				);
			},
			Err(err) => {
				touch::haptic(app, Haptic::Error);
				toast_level(&mut app.ui, ToastLevel::Error, "Merge отклонён", &err);
			},
		},
		Reply::Tagged(Ok(tag)) => {
			touch::haptic(app, Haptic::Success);
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				"Релиз-тег создан",
				&format!("{} @ {}", tag.tag_name, short_sha(&tag.commit_sha)),
			);
			if let Some(p) = tag.pipeline {
				push_pipeline(app, tag.repo, p.id);
			}
		},
		Reply::Tagged(Err(err)) => {
			touch::haptic(app, Haptic::Error);
			toast_level(&mut app.ui, ToastLevel::Error, "Создание тега отклонено", &err);
		},
		Reply::Pipeline(Ok(detail)) => {
			app.phone_ui.cockpit.active_pipeline = Some(detail);
		},
		Reply::Pipeline(Err(err)) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка пайплайна", &err);
		},
		Reply::Played { repo, pipeline_id, res } => match res {
			Ok(played) => {
				touch::haptic(app, Haptic::Success);
				toast_level(
					&mut app.ui,
					ToastLevel::Info,
					"Job запущен",
					&format!("{} → {}", played.name, played.status),
				);
				fetch_pipeline(app, repo, pipeline_id);
			},
			Err(err) => {
				touch::haptic(app, Haptic::Error);
				toast_level(&mut app.ui, ToastLevel::Error, "Play job отклонён", &err);
			},
		},
	}
}

fn redraw_active(app: &mut Tern) {
	if let Some(p) = app.phone_ui.cockpit.home_page {
		render_home(app, p);
	}
	if let Some(p) = app.phone_ui.cockpit.session_page {
		render_new_session(app, p);
	}
	if let Some(p) = app.phone_ui.cockpit.gitlab_page {
		render_gitlab(app, p);
	}
	if let Some(p) = app.phone_ui.cockpit.mr_page {
		render_mr_detail(app, p);
	}
	if let Some(p) = app.phone_ui.cockpit.pipeline_page {
		render_pipeline(app, p);
	}
}

fn clear_children(app: &mut Tern, parent: NodeId) {
	let kids: Vec<NodeId> = app.ui.children(parent).to_vec();
	for kid in kids {
		app.ui.remove(kid);
	}
}

fn render_home(app: &mut Tern, page: NodeId) {
	clear_children(app, page);
	let (tone, health_text) = match &app.phone_ui.cockpit.health {
		None => ("wait", String::from("Проверка tern-companion на ПК…")),
		Some(Ok(h)) if h.ok && h.stt.ok => (
			"ok",
			format!(
				"Companion OK · {} ({})",
				if h.stt.model.is_empty() { "GigaAM" } else { &h.stt.model },
				if h.stt.loaded { "прогрет" } else { "lazy" }
			),
		),
		Some(Ok(h)) if h.ok => ("wait", String::from("Companion OK · GigaAM воркер выключен")),
		Some(Ok(_)) => ("bad", String::from("Companion вернул ok=false")),
		Some(Err(e)) => ("bad", format!("Нет связи с companion: {e}")),
	};
	let proj_count = app.phone_ui.cockpit.projects.len();
	let creds_ok = !Credentials::load().bearer.is_empty();
	let tui_file = active_tui_file_candidate(app);

	let ui = &mut app.ui;
	ui!(retain ui, page =>
		<div class="ck-pad">
			<div class="ck-status" data-tone={tone}>
				<span>{health_text}</span>
			</div>
		</div>
	);

	let tiles = phone_sheet::tiles(ui, page);
	Tile::new("Новая сессия", Icon::TileAgent)
		.meta(if proj_count > 0 {
			format!("{proj_count} реп · omp / agy")
		} else {
			String::from("omp / agy на ПК")
		})
		.key("ck-new-agent")
		.on_click(|doc| {
			super::defer(doc, |app| push_new_session(app, false));
		})
		.mount(ui, tiles);

	Tile::new("Голос (GigaAM)", Icon::Sparkle)
		.meta("Продиктовать промпт")
		.key("ck-voice")
		.on_click(|doc| {
			super::defer(doc, |app| push_new_session(app, true));
		})
		.mount(ui, tiles);

	Tile::new("GitLab Релиз", Icon::TileGit)
		.meta("MR · Diff · dev · тег")
		.key("ck-gitlab")
		.on_click(|doc| {
			super::defer(doc, push_gitlab);
		})
		.mount(ui, tiles);

	Tile::new("Внимание", Icon::Bell)
		.meta("Ожидающие агенты")
		.key("ck-attention")
		.on_click(|doc| {
			super::defer(doc, |app| {
				phone_sheet::close(app);
				super::attention::open(app, false);
			});
		})
		.mount(ui, tiles);

	phone_sheet::section(ui, page, "Файлы и отчёты (нативно, без лагов TUI)");
	let files_group = phone_sheet::group(ui, page, "Файлы и отчёты");

	if let Some((name, host, full_path)) = tui_file {
		let label = format!("Открыть {name}");
		let p = full_path;
		Row::new(label)
			.icon(Icon::File)
			.value("Markdown / LSP")
			.chevron()
			.on_click(move |doc| {
				let path = p.clone();
				super::defer(doc, move |app| {
					phone_sheet::close(app);
					let _ = super::file::open(
						app,
						Open {
							file: FileRef { host, path },
							line: None,
							col:  None,
							how:  Where::Tab,
						},
					);
					app.render();
				});
			})
			.mount(ui, files_group);
	}

	Row::new("Файлы текущей папки")
		.icon(Icon::Folder)
		.value("Нативный просмотр")
		.chevron()
		.on_click(|doc| {
			super::defer(doc, |app| {
				phone_sheet::close(app);
				super::files::phone::open_here(app);
			});
		})
		.mount(ui, files_group);

	phone_sheet::section(ui, page, "Управление и доступ");
	let group = phone_sheet::group(ui, page, "Управление и доступ");

	Row::new("Подключение и биометрия")
		.icon(Icon::Shield)
		.value(if creds_ok { "Токен задан" } else { "Настроить" })
		.chevron()
		.on_click(|doc| {
			super::defer(doc, push_setup);
		})
		.mount(ui, group);

	Row::new("Обновить проекты и статус")
		.icon(Icon::Refresh)
		.value(if proj_count > 0 { format!("{proj_count}") } else { String::new() })
		.on_click(|doc| {
			super::defer(doc, |app| {
				touch::haptic(app, Haptic::Selection);
				refresh_health_and_projects(app);
			});
		})
		.mount(ui, group);

	if let Some(err) = &app.phone_ui.cockpit.projects_err {
		let err_text = err.clone();
		ui!(retain &mut app.ui, page => <div class="ck-note err">{err_text}</div>);
	}
}

fn push_setup(app: &mut Tern) {
	let creds = Credentials::load();
	phone_sheet::push(app, "Подключение и биометрия", move |app, page| {
		let ui = &mut app.ui;
		let mut pair_code_in = NodeId::default();
		let mut bearer_in = NodeId::default();
		let mut pairing_in = NodeId::default();
		let mut device_in = NodeId::default();
		let status = app
			.phone_ui
			.cockpit
			.status_line
			.clone()
			.unwrap_or_else(|| {
				if creds.bearer.is_empty() {
					String::from(
						"Быстрая привязка: запусти start-local.sh --pair на ПК и введи 6-значный код. Bearer токен и ключ P-256 приедут сами по QUIC.",
					)
				} else {
					format!("Токен сохранён для устройства '{}'.", creds.device_id)
				}
			});

		ui!(retain ui, page =>
			<div class="ck-pad">
				<div class="ck-note">{status}</div>
				<div class="ck-field-wrap">
					<span class="ck-label">"6-значный код с ПК (start-local.sh --pair)"</span>
					<input ref={&mut pair_code_in} class="ck-input" type="text" placeholder="123-456" autocomplete="off" spellcheck="false"/>
				</div>
				<div class="ck-field-wrap">
					<span class="ck-label">"Device ID"</span>
					<input ref={&mut device_in} class="ck-input" type="text" placeholder="poco" autocomplete="off" spellcheck="false"/>
				</div>
			</div>
		);
		ui.set_input_value(device_in, &creds.device_id);
		app.phone_ui.cockpit.pair_code_node = Some(pair_code_in);
		app.phone_ui.cockpit.device_node = Some(device_in);

		let group = phone_sheet::group(ui, page, "Быстрая привязка");
		Row::new("Привязать по коду (токен + P-256)")
			.icon(Icon::Lock)
			.on_click(|doc| {
				super::defer(doc, claim_pairing_code_from_form);
			})
			.mount(ui, group);

		Row::new("Проверить отпечаток (тест P-256)")
			.icon(Icon::Shield)
			.on_click(|doc| {
				super::defer(doc, test_biometric_prompt);
			})
			.mount(ui, group);

		phone_sheet::section(ui, page, "Ручной ввод (запасной вариант)");
		ui!(retain ui, page =>
			<div class="ck-pad">
				<div class="ck-field-wrap">
					<span class="ck-label">"Bearer токен (~/.config/tern-companion/token)"</span>
					<input ref={&mut bearer_in} class="ck-input" type="password" placeholder="48 hex символов" autocomplete="off" spellcheck="false"/>
				</div>
				<div class="ck-field-wrap">
					<span class="ck-label">"Одноразовый Pairing токен"</span>
					<input ref={&mut pairing_in} class="ck-input" type="password" placeholder="~/.config/tern-companion/pairing-token" autocomplete="off" spellcheck="false"/>
				</div>
			</div>
		);
		ui.set_input_value(bearer_in, &creds.bearer);
		app.phone_ui.cockpit.bearer_node = Some(bearer_in);
		app.phone_ui.cockpit.pairing_node = Some(pairing_in);

		let manual = phone_sheet::group(ui, page, "Вручную");
		Row::new("Сохранить Bearer токен")
			.icon(Icon::Check)
			.on_click(|doc| {
				super::defer(doc, save_setup_credentials);
			})
			.mount(ui, manual);

		Row::new("Зарегистрировать ключ P-256 вручную")
			.icon(Icon::Lock)
			.on_click(|doc| {
				super::defer(doc, register_biometric_device);
			})
			.mount(ui, manual);
	});
}

fn claim_pairing_code_from_form(app: &mut Tern) {
	let code = app
		.phone_ui
		.cockpit
		.pair_code_node
		.map(|n| app.ui.input_value(n).trim().to_owned())
		.unwrap_or_default();
	let device = app
		.phone_ui
		.cockpit
		.device_node
		.map(|n| app.ui.input_value(n).trim().to_owned())
		.filter(|s| !s.is_empty());
	if code.is_empty() {
		toast_level(&mut app.ui, ToastLevel::Error, "Введи код", "Укажи 6-значный код с ПК");
		return;
	}
	claim_pairing_code_direct(app, code, device);
}

fn claim_pairing_code_direct(app: &mut Tern, code: String, device_override: Option<String>) {
	let endpoint = match resolve_endpoint(app) {
		Ok(ep) => ep,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", &err);
			return;
		},
	};
	let pub_b64 = match platform_ensure_biometric_key() {
		Ok(k) => k,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Keystore ошибка", &err);
			return;
		},
	};
	let device_id = device_override
		.filter(|s| !s.is_empty())
		.unwrap_or_else(|| Credentials::load().device_id);
	toast_level(&mut app.ui, ToastLevel::Info, "Привязка…", "Обмениваю 6-значный код по QUIC");
	spawn_job(app, "tern-ck-pair-claim", move || {
		Reply::PairClaimed(companion::pair_claim(&endpoint, &code, &device_id, &pub_b64))
	});
}

fn test_biometric_prompt(app: &mut Tern) {
	if let Err(err) = platform_ensure_biometric_key() {
		toast_level(&mut app.ui, ToastLevel::Error, "Keystore ошибка", &err);
		return;
	}
	spawn_job(app, "tern-ck-bio-test", move || {
		let res = platform_sign_blocking(
			"Проверка отпечатка Tern",
			"Тестовая аппаратная подпись ECDSA P-256",
			"tern-biometric-selftest",
		)
		.map(|b64| b64.len());
		Reply::BiometricTest(res)
	});
}

fn save_setup_credentials(app: &mut Tern) {
	let bearer = app
		.phone_ui
		.cockpit
		.bearer_node
		.map(|n| app.ui.input_value(n).to_owned())
		.unwrap_or_default();
	let device_id = app
		.phone_ui
		.cockpit
		.device_node
		.map(|n| app.ui.input_value(n).to_owned())
		.unwrap_or_else(|| String::from("poco"));
	let creds = Credentials { bearer, device_id };
	match creds.save() {
		Ok(()) => {
			touch::haptic(app, Haptic::Success);
			toast_level(&mut app.ui, ToastLevel::Info, "Сохранено", "Токен записан в Keystore");
			refresh_health_and_projects(app);
		},
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка сохранения", &err);
		},
	}
}

fn register_biometric_device(app: &mut Tern) {
	save_setup_credentials(app);
	let creds = Credentials::load();
	if creds.bearer.is_empty() {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет токена", "Сначала введи Bearer токен");
		return;
	}
	let pairing = app
		.phone_ui
		.cockpit
		.pairing_node
		.map(|n| app.ui.input_value(n).to_owned())
		.unwrap_or_default();
	if pairing.trim().is_empty() {
		toast_level(
			&mut app.ui,
			ToastLevel::Error,
			"Нужен Pairing токен",
			"Запусти start-local.sh --pair и введи pairing-token",
		);
		return;
	}
	let endpoint = match resolve_endpoint(app) {
		Ok(ep) => ep,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", &err);
			return;
		},
	};
	let pub_b64 = match platform_ensure_biometric_key() {
		Ok(k) => k,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Keystore ошибка", &err);
			return;
		},
	};
	let device_id = creds.device_id;
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-register", move || {
		let res = companion::register_device(&endpoint, &bearer, &pairing, &device_id, &pub_b64)
			.map(|()| device_id);
		Reply::Registered(res)
	});
}

fn push_new_session(app: &mut Tern, auto_voice: bool) {
	phone_sheet::push(app, "Новая сессия", move |app, page| {
		app.phone_ui.cockpit.session_page = Some(page);
		render_new_session(app, page);
		phone_sheet::on_leave(app, |app| {
			app.phone_ui.cockpit.session_page = None;
			app.phone_ui.cockpit.prompt_node = None;
			if app.phone_ui.cockpit.recording {
				app.phone_ui.cockpit.recording = false;
				let _ = platform_voice_stop();
			}
		});
	});
	if auto_voice {
		toggle_voice(app);
	}
}

fn render_new_session(app: &mut Tern, page: NodeId) {
	// Capture live edits from textarea before clearing.
	if let Some(node) = app.phone_ui.cockpit.prompt_node {
		app.phone_ui.cockpit.prompt_draft = app.ui.input_value(node).to_owned();
	}
	clear_children(app, page);

	let (proj_label, wt_label) = selected_project_labels(&app.phone_ui.cockpit);
	let agent = app.phone_ui.cockpit.agent;
	let recording = app.phone_ui.cockpit.recording;
	let transcribing = app.phone_ui.cockpit.transcribing;
	let draft = app.phone_ui.cockpit.prompt_draft.clone();

	let ui = &mut app.ui;
	let group = phone_sheet::group(ui, page, "Куда запустить");
	Row::new("Проект")
		.icon(Icon::Folder)
		.value(proj_label)
		.chevron()
		.on_click(|doc| {
			super::defer(doc, push_project_picker);
		})
		.mount(ui, group);

	Row::new("Worktree / ветка")
		.icon(Icon::Branch)
		.value(wt_label)
		.chevron()
		.on_click(|doc| {
			super::defer(doc, push_worktree_picker);
		})
		.mount(ui, group);

	let mut prompt_in = NodeId::default();
	let omp_on = agent == AgentKind::Omp;
	let agy_on = agent == AgentKind::Agy;
	let mic_label = if recording {
		"Стоп и распознать (GigaAM)"
	} else if transcribing {
		"Распознаю (GigaAM)…"
	} else {
		"Голос (GigaAM)"
	};

	ui!(retain ui, page =>
		<div class="ck-pad">
			<div class="ck-bar">
				<button class="ck-btn tp-press" class:on={omp_on} type="button"
					on:click={|doc, _| super::defer(doc, |app| {
						app.phone_ui.cockpit.agent = AgentKind::Omp;
						touch::haptic(app, Haptic::Selection);
						redraw_active(app);
					})}>"omp"</button>
				<button class="ck-btn tp-press" class:on={agy_on} type="button"
					on:click={|doc, _| super::defer(doc, |app| {
						app.phone_ui.cockpit.agent = AgentKind::Agy;
						touch::haptic(app, Haptic::Selection);
						redraw_active(app);
					})}>"agy"</button>
			</div>
			<div class="ck-field-wrap">
				<span class="ck-label">"Промпт (можно редактировать после диктовки)"</span>
				<textarea ref={&mut prompt_in} class="ck-textarea" placeholder="Опиши задачу для агента на ПК…"/>
			</div>
			<div class="ck-bar">
				<button class="ck-btn tp-press" class:rec={recording} type="button"
					on:click={|doc, _| super::defer(doc, toggle_voice)}>
					<span>{mic_label}</span>
				</button>
			</div>
		</div>
	);
	ui.set_input_value(prompt_in, &draft);
	app.phone_ui.cockpit.prompt_node = Some(prompt_in);

	let launch_label = format!("Запустить {} на ПК", agent.label());
	phone_sheet::primary(&mut app.ui, page, &launch_label, |doc| {
		super::defer(doc, launch_agent_session);
	});
}

fn selected_project_labels(ck: &Cockpit) -> (String, String) {
	let Some(proj) = ck.projects.get(ck.selected_project) else {
		return (String::from("Текущая папка"), String::from("По умолчанию"));
	};
	let wt = proj.worktrees.get(ck.selected_worktree).map_or_else(
		|| String::from("Корень репы"),
		|w| {
			let br = w.branch.as_deref().unwrap_or("detached");
			if w.dirty {
				format!("{br} ●")
			} else {
				br.to_owned()
			}
		},
	);
	(format!("{} ({})", proj.id, proj.forge), wt)
}

fn selected_cwd(app: &Tern) -> PathBuf {
	let ck = &app.phone_ui.cockpit;
	if let Some(proj) = ck.projects.get(ck.selected_project) {
		if let Some(wt) = proj.worktrees.get(ck.selected_worktree) {
			return PathBuf::from(&wt.path);
		}
		return PathBuf::from(&proj.path);
	}
	app.session.start_dir()
}

fn push_project_picker(app: &mut Tern) {
	let projects = app.phone_ui.cockpit.projects.clone();
	let chosen = app.phone_ui.cockpit.selected_project;
	phone_sheet::push(app, "Выбери проект", move |app, page| {
		let ui = &mut app.ui;
		if projects.is_empty() {
			ui!(retain ui, page => <div class="ck-note">"Проекты ещё не загружены. Настрой Bearer токен или обнови."</div>);
			return;
		}
		let group = phone_sheet::group(ui, page, "Репозитории");
		for (idx, proj) in projects.iter().enumerate() {
			let mut row = Row::new(proj.id.clone())
				.icon(Icon::Folder)
				.value(if idx == chosen {
					format!("{} · ✓", proj.forge)
				} else {
					format!("{} · {} wt", proj.forge, proj.worktrees.len())
				});
			row = row.on_click(move |doc| {
				super::defer(doc, move |app| {
					app.phone_ui.cockpit.selected_project = idx;
					app.phone_ui.cockpit.selected_worktree = 0;
					touch::haptic(app, Haptic::Selection);
					phone_sheet::pop(app);
					redraw_active(app);
				});
			});
			row.mount(ui, group);
		}
	});
}

fn push_worktree_picker(app: &mut Tern) {
	let wts = app
		.phone_ui
		.cockpit
		.projects
		.get(app.phone_ui.cockpit.selected_project)
		.map(|p| p.worktrees.clone())
		.unwrap_or_default();
	let chosen = app.phone_ui.cockpit.selected_worktree;
	phone_sheet::push(app, "Выбери worktree", move |app, page| {
		let ui = &mut app.ui;
		if wts.is_empty() {
			ui!(retain ui, page => <div class="ck-note">"У проекта нет списка worktrees (будет использован корень)."</div>);
			return;
		}
		let group = phone_sheet::group(ui, page, "Worktrees");
		for (idx, wt) in wts.iter().enumerate() {
			let br = wt.branch.as_deref().unwrap_or("detached");
			let val = format!(
				"{}{}{}",
				short_sha(&wt.head_sha),
				if wt.dirty { " · dirty" } else { "" },
				if idx == chosen { " · ✓" } else { "" },
			);
			Row::new(br)
				.icon(Icon::Branch)
				.value(val)
				.on_click(move |doc| {
					super::defer(doc, move |app| {
						app.phone_ui.cockpit.selected_worktree = idx;
						touch::haptic(app, Haptic::Selection);
						phone_sheet::pop(app);
						redraw_active(app);
					});
				})
				.mount(ui, group);
		}
	});
}

fn toggle_voice(app: &mut Tern) {
	if app.phone_ui.cockpit.transcribing {
		return;
	}
	if !app.phone_ui.cockpit.recording {
		match platform_voice_start() {
			Ok(true) => {
				app.phone_ui.cockpit.recording = true;
				touch::haptic(app, Haptic::Light);
				redraw_active(app);
			},
			Ok(false) => {
				toast_level(
					&mut app.ui,
					ToastLevel::Info,
					"Доступ к микрофону",
					"Разреши микрофон и нажми ещё раз",
				);
			},
			Err(err) => {
				toast_level(&mut app.ui, ToastLevel::Error, "Микрофон недоступен", &err);
			},
		}
		return;
	}

	app.phone_ui.cockpit.recording = false;
	let pcm = match platform_voice_stop() {
		Ok(bytes) => bytes,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка записи", &err);
			redraw_active(app);
			return;
		},
	};
	if pcm.len() < 640 {
		toast_level(&mut app.ui, ToastLevel::Info, "Запись слишком короткая", "Попробуй ещё раз");
		redraw_active(app);
		return;
	}
	let endpoint = match resolve_endpoint(app) {
		Ok(ep) => ep,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", &err);
			redraw_active(app);
			return;
		},
	};
	let creds = Credentials::load();
	if creds.bearer.is_empty() {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет токена", "Укажи Bearer токен в настройке");
		redraw_active(app);
		return;
	}
	app.phone_ui.cockpit.transcribing = true;
	touch::haptic(app, Haptic::Selection);
	redraw_active(app);
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-stt", move || {
		Reply::Stt(companion::transcribe_pcm16(&endpoint, &bearer, &pcm))
	});
}

fn launch_agent_session(app: &mut Tern) {
	if let Some(node) = app.phone_ui.cockpit.prompt_node {
		app.phone_ui.cockpit.prompt_draft = app.ui.input_value(node).to_owned();
	}
	let prompt = app.phone_ui.cockpit.prompt_draft.trim().to_owned();
	let cwd = selected_cwd(app);
	let cmd = app.phone_ui.cockpit.agent.command().to_owned();
	phone_sheet::close(app);
	touch::haptic(app, Haptic::Success);

	if prompt.is_empty() {
		let _ = app
			.session
			.new_agent(cwd, cmd, Some(AgentPlacement::NewTab));
		app.render();
		return;
	}
	match crate::plugins::ops::agents::start(
		app,
		cwd,
		Some(cmd),
		prompt,
		Some(AgentPlacement::NewTab),
		false,
	) {
		Ok(_) => {
			app.phone_ui.cockpit.prompt_draft.clear();
			app.render();
		},
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Не удалось запустить агента", &err);
		},
	}
}

// ── GitLab & Release Gate ────────────────────────────────────────────────────

fn push_gitlab(app: &mut Tern) {
	let first_gitlab = app
		.phone_ui
		.cockpit
		.projects
		.iter()
		.find(|p| p.forge == "gitlab")
		.map(|p| p.id.clone());
	if app.phone_ui.cockpit.gitlab_repo.is_none() {
		app.phone_ui.cockpit.gitlab_repo = first_gitlab;
	}
	if let Some(repo) = app.phone_ui.cockpit.gitlab_repo.clone() {
		fetch_mrs(app, repo);
	}
	phone_sheet::push(app, "GitLab Релиз", |app, page| {
		app.phone_ui.cockpit.gitlab_page = Some(page);
		render_gitlab(app, page);
		phone_sheet::on_leave(app, |app| {
			app.phone_ui.cockpit.gitlab_page = None;
		});
	});
}

fn fetch_mrs(app: &mut Tern, repo: String) {
	let Ok(endpoint) = resolve_endpoint(app) else {
		return;
	};
	let creds = Credentials::load();
	if creds.bearer.is_empty() {
		app.phone_ui.cockpit.mrs_err = Some(String::from("Задай Bearer токен"));
		return;
	}
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-mrs", move || {
		let res = companion::list_mrs(&endpoint, &bearer, &repo, "opened");
		Reply::Mrs { repo, res }
	});
}

fn render_gitlab(app: &mut Tern, page: NodeId) {
	clear_children(app, page);
	let gitlab_repos: Vec<ProjectInfo> = app
		.phone_ui
		.cockpit
		.projects
		.iter()
		.filter(|p| p.forge == "gitlab")
		.cloned()
		.collect();
	let active_repo = app.phone_ui.cockpit.gitlab_repo.clone().unwrap_or_default();
	let mrs = app.phone_ui.cockpit.mrs.clone();
	let mrs_err = app.phone_ui.cockpit.mrs_err.clone();

	let ui = &mut app.ui;
	if gitlab_repos.is_empty() {
		ui!(retain ui, page => <div class="ck-note">"Нет GitLab-репозиториев в work-repos.yaml (или не загружен /v1/projects)."</div>);
		return;
	}

	let repo_group = phone_sheet::group(ui, page, "Репозиторий GitLab");
	for proj in &gitlab_repos {
		let id = proj.id.clone();
		let selected = id == active_repo;
		Row::new(id.clone())
			.icon(Icon::TileGit)
			.value(if selected {
				format!("{} · ✓", proj.default_branch)
			} else {
				proj.default_branch.clone()
			})
			.on_click(move |doc| {
				let repo = id.clone();
				super::defer(doc, move |app| {
					app.phone_ui.cockpit.gitlab_repo = Some(repo.clone());
					app.phone_ui.cockpit.mrs.clear();
					touch::haptic(app, Haptic::Selection);
					fetch_mrs(app, repo);
					redraw_active(app);
				});
			})
			.mount(ui, repo_group);
	}

	phone_sheet::section(ui, page, "Открытые MR");
	let mr_group = phone_sheet::group(ui, page, "Открытые MR");
	if let Some(err) = mrs_err {
		ui!(retain ui, page => <div class="ck-note err">{err}</div>);
	} else if mrs.is_empty() {
		let refresh_repo = active_repo.clone();
		Row::new("Нет открытых MR")
			.icon(Icon::Refresh)
			.value("Обновить")
			.on_click(move |doc| {
				let repo = refresh_repo.clone();
				super::defer(doc, move |app| {
					if !repo.is_empty() {
						fetch_mrs(app, repo);
					}
				});
			})
			.mount(ui, mr_group);
	} else {
		for mr in mrs {
			let pipe = mr
				.pipeline
				.as_ref()
				.map_or("no-ci", |p| p.status.as_str());
			let label = format!("!{} {}", mr.iid, mr.title);
			let val = format!("{} → {} · {}", mr.source_branch, mr.target_branch, pipe);
			Row::new(label)
				.icon(Icon::Branch)
				.value(val)
				.chevron()
				.on_click(move |doc| {
					let mr = mr.clone();
					super::defer(doc, move |app| push_mr_detail(app, mr));
				})
				.mount(ui, mr_group);
		}
	}

	// Clean non-default worktree branches eligible for biometric-signed Push & Create MR
	if let Some(proj) = gitlab_repos.iter().find(|p| p.id == active_repo) {
		let candidates: Vec<_> = proj
			.worktrees
			.iter()
			.filter(|w| {
				w.branch
					.as_deref()
					.is_some_and(|b| b != proj.default_branch)
			})
			.cloned()
			.collect();
		if !candidates.is_empty() {
			phone_sheet::section(ui, page, "Ветки worktrees (Push & MR)");
			let wt_group = phone_sheet::group(ui, page, "Ветки worktrees");
			for wt in candidates {
				let branch = wt.branch.clone().unwrap_or_default();
				let repo_id = proj.id.clone();
				let sha = wt.head_sha.clone();
				let val = if wt.dirty {
					format!("{} · dirty", short_sha(&sha))
				} else {
					format!("{} · Push + MR", short_sha(&sha))
				};
				Row::new(branch.clone())
					.icon(Icon::Send)
					.value(val)
					.on_click(move |doc| {
						let (repo_id, branch, sha) = (repo_id.clone(), branch.clone(), sha.clone());
						super::defer(doc, move |app| start_biometric_push_mr(app, repo_id, branch, sha));
					})
					.mount(ui, wt_group);
			}
		}
	}
}

fn push_mr_detail(app: &mut Tern, mr: MrSummary) {
	let repo = mr.repo.clone();
	let iid = mr.iid;
	app.phone_ui.cockpit.active_mr = Some(mr);
	app.phone_ui.cockpit.active_diff = None;
	app.phone_ui.cockpit.last_merge = None;
	app.phone_ui.cockpit.tag_draft.clear();

	if let Ok(ep) = resolve_endpoint(app) {
		let bearer = Credentials::load().bearer;
		if !bearer.is_empty() {
			spawn_job(app, "tern-ck-diff", move || {
				Reply::Diff(companion::mr_diff(&ep, &bearer, &repo, iid))
			});
		}
	}

	phone_sheet::push(app, format!("MR !{iid}"), |app, page| {
		app.phone_ui.cockpit.mr_page = Some(page);
		render_mr_detail(app, page);
		phone_sheet::on_leave(app, |app| {
			app.phone_ui.cockpit.mr_page = None;
			app.phone_ui.cockpit.tag_input_node = None;
		});
	});
}

fn render_mr_detail(app: &mut Tern, page: NodeId) {
	if let Some(node) = app.phone_ui.cockpit.tag_input_node {
		app.phone_ui.cockpit.tag_draft = app.ui.input_value(node).to_owned();
	}
	clear_children(app, page);
	let Some(mr) = app.phone_ui.cockpit.active_mr.clone() else {
		return;
	};
	let diff = app.phone_ui.cockpit.active_diff.clone();
	let merged = app.phone_ui.cockpit.last_merge.clone();
	let worktree_root = find_worktree_for_branch(&app.phone_ui.cockpit, &mr.repo, &mr.source_branch);
	let pipe_str = mr
		.pipeline
		.as_ref()
		.map_or_else(|| String::from("нет pipeline"), |p| format!("CI: {} (#{})", p.status, p.id));

	let ui = &mut app.ui;
	let summary = format!(
		"{}\n{} → {} · {} · SHA {}",
		mr.title,
		mr.source_branch,
		mr.target_branch,
		pipe_str,
		short_sha(&mr.head_sha)
	);
	ui!(retain ui, page => <div class="ck-note">{summary}</div>);

	let actions = phone_sheet::group(ui, page, "Ревью и Release Gate");

	// Native Tern Git Review (with PC git + highlighting)
	if let Some(wt_path) = worktree_root.clone() {
		Row::new("Открыть нативный Git Review")
			.icon(Icon::TileGit)
			.value("Вкладка Tern")
			.chevron()
			.on_click(move |doc| {
				let path = wt_path.clone();
				super::defer(doc, move |app| {
					let host = app.phone_ui.cockpit.host.unwrap_or_else(|| app.session.current_host());
					phone_sheet::close(app);
					let _ = app
						.session
						.new_git(Place { host, root: PathBuf::from(path) }, Where::Tab);
					app.render();
				});
			})
			.mount(ui, actions);
	}

	if let Some(p) = mr.pipeline.clone() {
		let repo = mr.repo.clone();
		Row::new(format!("Pipeline #{}", p.id))
			.icon(Icon::Activity)
			.value(p.status)
			.chevron()
			.on_click(move |doc| {
				let repo = repo.clone();
				super::defer(doc, move |app| push_pipeline(app, repo, p.id));
			})
			.mount(ui, actions);
	}

	if merged.is_none() {
		let mr_for_merge = mr.clone();
		Row::new(format!("Merge !{} в {}", mr.iid, mr.target_branch))
			.icon(Icon::Lock)
			.value("Биометрия")
			.on_click(move |doc| {
				let mr = mr_for_merge.clone();
				super::defer(doc, move |app| start_biometric_merge(app, mr));
			})
			.mount(ui, actions);
	}

	// After merge (or direct release tag creation on dev HEAD)
	if let Some(m) = merged {
		let dev_sha = m.dev_head_sha.clone();
		let tag_draft = app.phone_ui.cockpit.tag_draft.clone();
		let mut tag_in = NodeId::default();
		let info = format!("Смержено! Новый dev HEAD: {}", short_sha(&dev_sha));
		ui!(retain ui, page =>
			<div class="ck-pad">
				<div class="ck-status" data-tone="ok"><span>{info}</span></div>
				<div class="ck-field-wrap">
					<span class="ck-label">"Релиз-тег от dev (SHA привязан к отпечатку)"</span>
					<input ref={&mut tag_in} class="ck-input" type="text" placeholder="release-1.0.1" autocomplete="off" spellcheck="false"/>
				</div>
			</div>
		);
		ui.set_input_value(tag_in, &tag_draft);
		app.phone_ui.cockpit.tag_input_node = Some(tag_in);

		let repo = mr.repo.clone();
		let target_ref = mr.target_branch.clone();
		phone_sheet::primary(&mut app.ui, page, "Создать тег от dev (Биометрия)", move |doc| {
			let (repo, target_ref, dev_sha) = (repo.clone(), target_ref.clone(), dev_sha.clone());
			super::defer(doc, move |app| {
				if let Some(node) = app.phone_ui.cockpit.tag_input_node {
					app.phone_ui.cockpit.tag_draft = app.ui.input_value(node).to_owned();
				}
				let tag_name = app.phone_ui.cockpit.tag_draft.trim().to_owned();
				start_biometric_tag(app, repo, tag_name, target_ref, dev_sha);
			});
		});
	}

	// Changed files list — tapping opens file natively in Tern with PC-hosted LSP!
	if let Some(d) = diff {
		let heading = if d.truncated {
			format!("Файлы MR ({} · обрезан!)", d.files.len())
		} else {
			format!("Файлы MR ({} · тап → код + LSP)", d.files.len())
		};
		phone_sheet::section(&mut app.ui, page, &heading);
		let files_group = phone_sheet::group(&mut app.ui, page, &heading);
		for f in d.files.iter().take(40) {
			let rel = f.new_path.clone();
			let root = worktree_root.clone();
			let tag = if f.new_file {
				"new"
			} else if f.deleted_file {
				"del"
			} else {
				"LSP"
			};
			Row::new(rel.clone())
				.icon(Icon::Files)
				.value(tag)
				.chevron()
				.on_click(move |doc| {
					let (rel, root) = (rel.clone(), root.clone());
					super::defer(doc, move |app| {
						if let Some(base) = root {
							let host = app
								.phone_ui
								.cockpit
								.host
								.unwrap_or_else(|| app.session.current_host());
							let full = PathBuf::from(base).join(&rel);
							phone_sheet::close(app);
							let _ = super::file::open(
								app,
								Open {
									file: FileRef { host, path: full },
									line: None,
									col:  None,
									how:  Where::Tab,
								},
							);
							app.render();
						} else {
							toast_level(
								&mut app.ui,
								ToastLevel::Info,
								"Нет локального worktree",
								"Открой ветку на ПК для LSP-просмотра",
							);
						}
					});
				})
				.mount(&mut app.ui, files_group);
		}
		if let Some(first) = d.files.first() {
			let preview: String = first.diff.chars().take(1800).collect();
			ui!(retain &mut app.ui, page => <pre class="ck-diff">{preview}</pre>);
		}
	}
}

fn push_pipeline(app: &mut Tern, repo: String, pipeline_id: u64) {
	app.phone_ui.cockpit.active_pipeline = None;
	fetch_pipeline(app, repo.clone(), pipeline_id);
	phone_sheet::push(app, format!("Pipeline #{pipeline_id}"), move |app, page| {
		app.phone_ui.cockpit.pipeline_page = Some(page);
		render_pipeline(app, page);
		phone_sheet::on_leave(app, |app| {
			app.phone_ui.cockpit.pipeline_page = None;
		});
	});
}

fn fetch_pipeline(app: &mut Tern, repo: String, pipeline_id: u64) {
	let Ok(ep) = resolve_endpoint(app) else {
		return;
	};
	let bearer = Credentials::load().bearer;
	if bearer.is_empty() {
		return;
	}
	spawn_job(app, "tern-ck-pipe", move || {
		Reply::Pipeline(companion::pipeline_detail(&ep, &bearer, &repo, pipeline_id))
	});
}

fn render_pipeline(app: &mut Tern, page: NodeId) {
	clear_children(app, page);
	let Some(pipe) = app.phone_ui.cockpit.active_pipeline.clone() else {
		ui!(retain &mut app.ui, page => <div class="ck-note">"Загрузка пайплайна…"</div>);
		return;
	};
	let tone = match pipe.status.as_str() {
		"success" => "ok",
		"failed" | "canceled" => "bad",
		_ => "wait",
	};
	let summary = format!(
		"{} · {} · {} @ {}",
		pipe.repo,
		pipe.ref_name,
		pipe.status,
		short_sha(&pipe.sha)
	);
	let ui = &mut app.ui;
	ui!(retain ui, page =>
		<div class="ck-pad">
			<div class="ck-status" data-tone={tone}><span>{summary}</span></div>
		</div>
	);
	let top = phone_sheet::group(ui, page, "Управление");
	let (r_repo, r_id) = (pipe.repo.clone(), pipe.id);
	Row::new("Обновить статус")
		.icon(Icon::Refresh)
		.on_click(move |doc| {
			let repo = r_repo.clone();
			super::defer(doc, move |app| {
				touch::haptic(app, Haptic::Selection);
				fetch_pipeline(app, repo, r_id);
			});
		})
		.mount(ui, top);

	phone_sheet::section(ui, page, "Jobs");
	let jobs_group = phone_sheet::group(ui, page, "Jobs");
	for job in &pipe.jobs {
		let repo = pipe.repo.clone();
		let sha = pipe.sha.clone();
		let pid = pipe.id;
		let jid = job.id;
		let jname = job.name.clone();
		let playable = job.manual && job.playable;
		let mut row = Row::new(format!("{} · {}", job.stage, job.name))
			.icon(if playable { Icon::Lock } else { Icon::Activity })
			.value(if playable {
				format!("{} · Play", job.status)
			} else {
				job.status.clone()
			});
		if playable {
			row = row.on_click(move |doc| {
				let (repo, sha, jname) = (repo.clone(), sha.clone(), jname.clone());
				super::defer(doc, move |app| {
					start_biometric_play_job(app, repo, pid, jid, jname, sha);
				});
			});
		}
		row.mount(ui, jobs_group);
	}
}

// ── Biometric-signed GitLab mutations ────────────────────────────────────────

fn start_biometric_push_mr(app: &mut Tern, repo: String, branch: String, sha: String) {
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", "Подключи хост");
		return;
	};
	let creds = Credentials::load();
	let target_id = format!("{repo}:branch:{branch}");
	let title = format!("Push & MR: {branch}");
	let subtitle = format!("{repo} @ {}", short_sha(&sha));
	spawn_job(app, "tern-ck-push", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				"gitlab:push_mr",
				&target_id,
				&sha,
			)?;
			let sig = platform_sign_blocking(&title, &subtitle, &ch.canonical_payload)?;
			companion::push_mr(
				&ep,
				&creds.bearer,
				&creds.device_id,
				&ch.nonce,
				&sha,
				&sig,
				&repo,
				&branch,
			)
		})();
		Reply::Pushed(res)
	});
}

fn start_biometric_merge(app: &mut Tern, mr: MrSummary) {
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", "Подключи хост");
		return;
	};
	let creds = Credentials::load();
	let repo = mr.repo;
	let iid = mr.iid;
	let sha = mr.head_sha;
	let target_id = format!("{repo}!{iid}");
	let title = format!("Merge !{iid} → {}", mr.target_branch);
	let subtitle = format!("{repo} · SHA {}", short_sha(&sha));
	spawn_job(app, "tern-ck-merge", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				"gitlab:merge_mr",
				&target_id,
				&sha,
			)?;
			let sig = platform_sign_blocking(&title, &subtitle, &ch.canonical_payload)?;
			companion::merge_mr(&ep, &creds.bearer, &creds.device_id, &ch.nonce, &sha, &sig, &repo, iid)
		})();
		Reply::Merged { repo, iid, res }
	});
}

fn start_biometric_tag(
	app: &mut Tern,
	repo: String,
	tag_name: String,
	ref_name: String,
	dev_sha: String,
) {
	if tag_name.is_empty() {
		toast_level(&mut app.ui, ToastLevel::Error, "Пустой тег", "Введи имя релиз-тега");
		return;
	}
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", "Подключи хост");
		return;
	};
	let creds = Credentials::load();
	let target_id = format!("{repo}:{tag_name}");
	let title = format!("Релиз-тег {tag_name}");
	let subtitle = format!("{repo} ({ref_name} @ {})", short_sha(&dev_sha));
	spawn_job(app, "tern-ck-tag", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				"gitlab:create_tag",
				&target_id,
				&dev_sha,
			)?;
			let sig = platform_sign_blocking(&title, &subtitle, &ch.canonical_payload)?;
			companion::create_tag(
				&ep,
				&creds.bearer,
				&creds.device_id,
				&ch.nonce,
				&dev_sha,
				&sig,
				&repo,
				&tag_name,
				&ref_name,
			)
		})();
		Reply::Tagged(res)
	});
}

fn start_biometric_play_job(
	app: &mut Tern,
	repo: String,
	pipeline_id: u64,
	job_id: u64,
	job_name: String,
	sha: String,
) {
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", "Подключи хост");
		return;
	};
	let creds = Credentials::load();
	let target_id = format!("{repo}#{job_id}");
	let title = format!("Запустить job: {job_name}");
	let subtitle = format!("{repo} · SHA {}", short_sha(&sha));
	spawn_job(app, "tern-ck-play", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				"gitlab:play_job",
				&target_id,
				&sha,
			)?;
			let sig = platform_sign_blocking(&title, &subtitle, &ch.canonical_payload)?;
			companion::play_job(
				&ep,
				&creds.bearer,
				&creds.device_id,
				&ch.nonce,
				&sha,
				&sig,
				&repo,
				job_id,
			)
		})();
		Reply::Played { repo, pipeline_id, res }
	});
}

/// If the currently focused terminal pane is a TUI editor (e.g. Doom Emacs,
/// nvim, vim) whose OSC title starts with a file name like
/// `"cve_helper_master_report.md - Doom Emacs"`, returns `(name, host, path)`
/// so the user can open it in Tern's native GPU Markdown/LSP viewer in one tap.
fn active_tui_file_candidate(app: &Tern) -> Option<(String, HostId, PathBuf)> {
	let pane = app.session.focused()?;
	if pane.file().is_some() {
		return None;
	}
	let raw = pane.title.trim();
	if raw.is_empty() {
		return None;
	}
	let head = raw.split(" - ").next().unwrap_or(raw).trim();
	if head.is_empty() || head.contains('/') || head.contains('\\') || head.contains("..") {
		return None;
	}
	let dot = head.rfind('.')?;
	let ext = &head[dot + 1..];
	if ext.is_empty() || ext.len() > 8 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
		return None;
	}
	let host = crate::session::hosts::host_of(pane.id);
	Some((head.to_owned(), host, pane.dir.path.join(head)))
}

fn find_worktree_for_branch(ck: &Cockpit, repo: &str, branch: &str) -> Option<String> {
	let proj = ck.projects.iter().find(|p| p.id == repo)?;
	if let Some(wt) = proj
		.worktrees
		.iter()
		.find(|w| w.branch.as_deref() == Some(branch))
	{
		return Some(wt.path.clone());
	}
	Some(proj.path.clone())
}

fn short_sha(sha: &str) -> &str {
	sha.get(..8).unwrap_or(sha)
}

// ── Android / non-Android hardware bridge shims ──────────────────────────────

#[cfg(target_os = "android")]
fn platform_ensure_biometric_key() -> Result<String, String> {
	stencil_platform::android::device_bridge::ensure_biometric_public_key()
}

#[cfg(not(target_os = "android"))]
fn platform_ensure_biometric_key() -> Result<String, String> {
	Err(String::from("Аппаратная биометрия доступна только на Android"))
}

#[cfg(target_os = "android")]
fn platform_sign_blocking(title: &str, subtitle: &str, payload: &str) -> Result<String, String> {
	let rx = stencil_platform::android::device_bridge::sign_biometric(title, subtitle, payload)?;
	rx.recv()
		.map_err(|_| String::from("канал биометрии закрыт"))?
}

#[cfg(not(target_os = "android"))]
fn platform_sign_blocking(_title: &str, _subtitle: &str, _payload: &str) -> Result<String, String> {
	Err(String::from("Подпись отпечатком доступна только на Android"))
}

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
	Err(String::from("Запись микрофона в кокпите доступна только на Android"))
}

#[cfg(target_os = "android")]
fn platform_voice_stop() -> Result<Vec<u8>, String> {
	stencil_platform::android::device_bridge::voice_stop()
}

#[cfg(not(target_os = "android"))]
fn platform_voice_stop() -> Result<Vec<u8>, String> {
	Ok(Vec::new())
}
