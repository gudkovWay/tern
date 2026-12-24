//! Native PC Control & Live System Telemetry on the phone.
//!
//! Surfaces host-side `tern-companion` `/v1/system/*` telemetry and power
//! controls inside Tern's native phone UI using the `BentoCardStack` dark-glass
//! hierarchy and `KineticSwipeConfirm` (`ConfirmGate`) for irreversible power
//! actions:
//! - Layered Bento host control card (`#tn-dw-hostctl`) inside the left drawer
//!   right above `#tn-dw-widgets` (`AI Limits`), hidden gracefully when
//!   disconnected or when `tern-companion` is unreachable.
//! - Translucent **System Detail Sheet** (`Detent::Medium`) with a hero host
//!   status card, optional multi-host deck switcher, 4 circular tactile quick
//!   actions (Screen Off/Wake, Sync, Reboot, Off), a 2-column Bento telemetry
//!   grid (CPU/RAM, GPU/Temp, NVMe/Cooling, Running Agents), `it8689` fan tiles,
//!   and Screen Off noise profiles.
//! - Biometric P-256 power confirmation sheet gated by [`phone_swipe::mount_confirm_gate`].
//! - Strict zero-background-polling lifecycle: refreshes every 4 s only while
//!   the left drawer is open, every 3 s only while the Detail Sheet is open,
//!   and stops all timers immediately on close or app backgrounding.

use std::{borrow::Cow, rc::Rc};

use stencil_kit::{ToastLevel, toast_level};
use stencil_ui::{Document, NodeId, Sheet, Tag, TimerId, sheet, ui};
use tern_icons::Icon;

use super::{
	Tern,
	companion::{
		self, AgentGlance, AgentGlanceTakeoverReq, Credentials, Endpoint, FanInfo, NoiseMode,
		SYSTEM_ZERO_SHA, SystemNoiseResp, SystemPowerAction, SystemScreenResp, SystemShutdownResp,
		SystemStats,
	},
	phone, phone_cockpit,
	phone_sheet::{self, Detent, Dismiss, Spec},
	phone_swipe::{self, ConfirmPhase, ConfirmSpec, ConfirmTone},
	phone_voice,
	touch::{self, Haptic},
};
use crate::session::hosts::{HostId, LOCAL};

/// Stylesheet loaded into the phone drawer and System Detail Sheet.
pub(in crate::view) const SHEET: Sheet = sheet!("../../styles/phone-hostctl.css", effects);

const DRAWER_REFRESH_MS: f64 = 4000.0;
const DETAIL_REFRESH_MS: f64 = 3000.0;
const REPLY_POLL_MS: f64 = 100.0;
const RESOLVED_CLOSE_DELAY_MS: f64 = 900.0;

enum Reply {
	Stats { host: HostId, epoch: u64, res: Result<SystemStats, String> },
	Glance { host: HostId, epoch: u64, res: Result<AgentGlance, String> },
	GlanceTakeover { host: HostId, res: Result<AgentGlance, String> },
	Screen { host: HostId, res: Result<SystemScreenResp, String> },
	Noise { host: HostId, res: Result<SystemNoiseResp, String> },
	Shutdown {
		host:     HostId,
		action:   SystemPowerAction,
		hostname: String,
		res:      Result<SystemShutdownResp, String>,
	},
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DrawerStamp {
	visible:        bool,
	host_name:      String,
	host_count:     usize,
	hero_num:       String,
	metrics:        String,
	dot_tone:       &'static str,
	fan_pill:       String,
	screen_on:      bool,
	noise:          String,
	action_pending: bool,
	sync_pending:   bool,
	glance_active:  bool,
	glance_step:    String,
	glance_title:   String,
	glance_control: String,
}

/// Live mobile host-control state mounted on [`super::PhoneUi`].
#[derive(Default)]
pub struct HostCtl {
	host:                 Option<HostId>,
	epoch:                u64,
	stats:                Option<SystemStats>,
	glance:               Option<AgentGlance>,
	drawer_open:          bool,
	detail_page:          Option<NodeId>,
	confirm_page:         Option<NodeId>,
	confirm_gate:         Option<NodeId>,
	confirm_action:       Option<SystemPowerAction>,
	confirm_phase:        ConfirmPhase,
	confirm_resolved_msg: Option<String>,
	confirm_error:        Option<String>,
	confirm_needs_setup:  bool,
	in_flight_stats:      bool,
	in_flight_glance:     bool,
	in_flight_action:     bool,
	optimistic_screen_on: Option<bool>,
	optimistic_noise:     Option<String>,
	consecutive_errors:   u8,
	drawer_stamp:         Option<DrawerStamp>,
	rx:                   Option<flume::Receiver<Reply>>,
	tx:                   Option<flume::Sender<Reply>>,
	reply_timer:          Option<TimerId>,
	refresh_timer:        Option<TimerId>,
}

/// Called by [`phone`] whenever the left drawer opens or closes.
pub(crate) fn on_drawer_open(app: &mut Tern, open: bool) {
	app.phone_ui.hostctl.drawer_open = open;
	if open {
		reconcile_host(app);
		app.phone_ui.hostctl.consecutive_errors = 0;
		sync_drawer(app);
		fetch_stats(app);
		reschedule_refresh(app);
	} else {
		reschedule_refresh(app);
	}
}

/// Called by [`phone::sync_drawer`] to keep `#tn-dw-hostctl` up to date.
pub(crate) fn sync_drawer(app: &mut Tern) {
	reconcile_host(app);
	render_drawer(app);
	if app.phone_ui.hostctl.drawer_open
		&& app.phone_ui.hostctl.stats.is_none()
		&& !app.phone_ui.hostctl.in_flight_stats
		&& app.phone_ui.hostctl.consecutive_errors == 0
	{
		fetch_stats(app);
		reschedule_refresh(app);
	}
}

/// Stops all periodic polling immediately when the app moves to background or locks.
pub fn on_background(app: &mut Tern) {
	cancel_refresh_timer(app);
	cancel_reply_timer(app);
}

/// Opens the translucent **System Detail Sheet** (`Detent::Medium`).
pub fn open_detail(app: &mut Tern) {
	if !phone::on(app) {
		return;
	}
	reconcile_host(app);
	touch::haptic(app, Haptic::Light);
	let (title, sub) = detail_header(app);
	phone_sheet::open(
		app,
		Spec::new(title)
			.sub(sub)
			.class("hc-sheet")
			.skins(&[SHEET])
			.at(Detent::Medium)
			.on_close(|app| {
				app.phone_ui.hostctl.detail_page = None;
				reschedule_refresh(app);
			}),
		|app, parts| {
			app.phone_ui.hostctl.detail_page = Some(parts.page);
			render_detail(app, parts.page);
			fetch_stats(app);
			reschedule_refresh(app);
		},
	);
}

fn open_power_confirm(app: &mut Tern, action: SystemPowerAction) {
	if !phone::on(app) {
		return;
	}
	reconcile_host(app);
	touch::haptic(app, Haptic::Light);
	app.phone_ui.hostctl.confirm_action = Some(action);
	app.phone_ui.hostctl.confirm_phase = ConfirmPhase::Armed;
	app.phone_ui.hostctl.confirm_resolved_msg = None;
	app.phone_ui.hostctl.confirm_error = None;
	app.phone_ui.hostctl.confirm_needs_setup = false;
	app.phone_ui.hostctl.confirm_gate = None;

	let hostname = host_display_name(app);
	let title = match action {
		SystemPowerAction::Poweroff => "Выключить ПК?",
		SystemPowerAction::Reboot => "Перезагрузить ПК?",
	};
	let sub = format!("{hostname} · Биометрия P-256");

	phone_sheet::open(
		app,
		Spec::new(title)
			.sub(sub)
			.dismiss(Dismiss::Cancel)
			.class("hc-sheet")
			.skins(&[SHEET, phone_swipe::CONFIRM_SHEET])
			.at(Detent::Medium)
			.on_close(|app| {
				app.phone_ui.hostctl.confirm_page = None;
				app.phone_ui.hostctl.confirm_gate = None;
				app.phone_ui.hostctl.confirm_action = None;
				app.phone_ui.hostctl.confirm_phase = ConfirmPhase::Armed;
				app.phone_ui.hostctl.confirm_resolved_msg = None;
				app.phone_ui.hostctl.confirm_error = None;
				app.phone_ui.hostctl.confirm_needs_setup = false;
				reschedule_refresh(app);
			}),
		|app, parts| {
			app.phone_ui.hostctl.confirm_page = Some(parts.page);
			render_confirm(app, parts.page);
		},
	);
}

// ── Host, endpoint & timer lifecycle ─────────────────────────────────────────

fn reconcile_host(app: &mut Tern) {
	let current = app.session.current_host();
	if app.phone_ui.hostctl.host != Some(current) {
		let hc = &mut app.phone_ui.hostctl;
		hc.host = Some(current);
		hc.epoch = hc.epoch.wrapping_add(1);
		hc.stats = None;
		hc.glance = None;
		hc.optimistic_screen_on = None;
		hc.optimistic_noise = None;
		hc.consecutive_errors = 0;
		hc.in_flight_stats = false;
		hc.in_flight_glance = false;
		hc.drawer_stamp = None;
	}
}

fn switch_detail_host(app: &mut Tern, id: HostId) {
	if app.session.current_host() == id {
		return;
	}
	touch::haptic(app, Haptic::Selection);
	app.session.switch_host(id);
	reconcile_host(app);
	redraw_all(app);
	fetch_stats(app);
}

fn active_host(app: &Tern) -> HostId {
	app.phone_ui
		.hostctl
		.host
		.unwrap_or_else(|| app.session.current_host())
}

fn host_display_name(app: &Tern) -> String {
	if let Some(stats) = &app.phone_ui.hostctl.stats
		&& !stats.hostname.trim().is_empty()
	{
		return stats.hostname.clone();
	}
	let id = active_host(app);
	app.session
		.host(id)
		.map_or_else(|| String::from("PC"), |h| h.name.clone())
}

fn creds_for_active_host(app: &Tern) -> Credentials {
	let host = active_host(app);
	let key = phone_voice::host_identity_key(app, host);
	Credentials::load_for(&key)
}

fn resolve_endpoint(app: &Tern) -> Result<Endpoint, String> {
	phone_voice::resolve_endpoint(app, active_host(app))
}

fn is_detail_open(app: &Tern) -> bool {
	app.phone_ui
		.hostctl
		.detail_page
		.is_some_and(|p| phone_sheet::is_open(app) && app.ui.contains(p))
}

fn is_confirm_open(app: &Tern) -> bool {
	app.phone_ui
		.hostctl
		.confirm_page
		.is_some_and(|p| phone_sheet::is_open(app) && app.ui.contains(p))
}

fn ensure_channel(app: &mut Tern) {
	if app.phone_ui.hostctl.tx.is_none() {
		let (tx, rx) = flume::unbounded();
		app.phone_ui.hostctl.tx = Some(tx);
		app.phone_ui.hostctl.rx = Some(rx);
	}
	schedule_reply_poll(app);
}

fn schedule_reply_poll(app: &mut Tern) {
	if app.phone_ui.hostctl.reply_timer.is_some() {
		return;
	}
	let body = app.ui.body();
	let timer = app.ui.after_for(body, REPLY_POLL_MS, |doc| {
		super::defer(doc, |app| {
			app.phone_ui.hostctl.reply_timer = None;
			drain_replies(app);
			if app.phone_ui.hostctl.in_flight_stats
				|| app.phone_ui.hostctl.in_flight_glance
				|| app.phone_ui.hostctl.in_flight_action
			{
				schedule_reply_poll(app);
			}
		});
	});
	app.phone_ui.hostctl.reply_timer = Some(timer);
}

fn cancel_reply_timer(app: &mut Tern) {
	if let Some(timer) = app.phone_ui.hostctl.reply_timer.take() {
		let body = app.ui.body();
		app.ui.cancel_timer_for(body, timer);
	}
}

fn cancel_refresh_timer(app: &mut Tern) {
	if let Some(timer) = app.phone_ui.hostctl.refresh_timer.take() {
		let body = app.ui.body();
		app.ui.cancel_timer_for(body, timer);
	}
}

fn reschedule_refresh(app: &mut Tern) {
	cancel_refresh_timer(app);
	if !phone::on(app) {
		return;
	}
	let interval = if is_detail_open(app) {
		DETAIL_REFRESH_MS
	} else if app.phone_ui.hostctl.drawer_open {
		DRAWER_REFRESH_MS
	} else {
		return;
	};
	let body = app.ui.body();
	let timer = app.ui.after_for(body, interval, |doc| {
		super::defer(doc, |app| {
			app.phone_ui.hostctl.refresh_timer = None;
			if is_detail_open(app) || app.phone_ui.hostctl.drawer_open {
				fetch_stats(app);
				reschedule_refresh(app);
			}
		});
	});
	app.phone_ui.hostctl.refresh_timer = Some(timer);
}

fn spawn_job<F>(app: &mut Tern, name: &str, f: F)
where
	F: FnOnce() -> Reply + Send + 'static,
{
	ensure_channel(app);
	let Some(tx) = app.phone_ui.hostctl.tx.clone() else {
		return;
	};
	let _ = stencil_thread::Builder::new(name, stencil_thread::Qos::User).spawn(move || {
		let reply = f();
		let _ = tx.send(reply);
	});
}

// ── Network operations ───────────────────────────────────────────────────────

fn manual_refresh(app: &mut Tern) {
	touch::haptic(app, Haptic::Light);
	app.phone_ui.hostctl.consecutive_errors = 0;
	fetch_stats(app);
	redraw_all(app);
}

fn fetch_stats(app: &mut Tern) {
	if app.phone_ui.hostctl.in_flight_stats {
		return;
	}
	let Ok(ep) = resolve_endpoint(app) else {
		app.phone_ui.hostctl.stats = None;
		app.phone_ui.hostctl.consecutive_errors = 2;
		render_drawer(app);
		return;
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		app.phone_ui.hostctl.stats = None;
		app.phone_ui.hostctl.consecutive_errors = 2;
		render_drawer(app);
		return;
	}
	let host = active_host(app);
	let epoch = app.phone_ui.hostctl.epoch;
	let bearer = creds.bearer.clone();
	let ep_stats = ep.clone();
	app.phone_ui.hostctl.in_flight_stats = true;
	spawn_job(app, "tern-hc-stats", move || Reply::Stats {
		host,
		epoch,
		res: companion::system_stats(&ep_stats, &bearer),
	});
	if !app.phone_ui.hostctl.in_flight_glance {
		app.phone_ui.hostctl.in_flight_glance = true;
		let bearer_g = creds.bearer;
		spawn_job(app, "tern-hc-glance", move || Reply::Glance {
			host,
			epoch,
			res: companion::agent_glance_get(&ep, &bearer_g).map(|r| r.glance),
		});
	}
}

fn toggle_glance_takeover(app: &mut Tern) {
	if app.phone_ui.hostctl.in_flight_action {
		return;
	}
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет подключения", "Хост недоступен");
		return;
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		return;
	}
	let cur_human = app
		.phone_ui
		.hostctl
		.glance
		.as_ref()
		.is_some_and(|g| g.control == "human");
	let next_control = if cur_human { "agent" } else { "human" };
	let host = active_host(app);
	app.phone_ui.hostctl.in_flight_action = true;
	touch::haptic(app, Haptic::Light);
	redraw_all(app);

	let bearer = creds.bearer;
	spawn_job(app, "tern-hc-takeover", move || Reply::GlanceTakeover {
		host,
		res: companion::agent_glance_takeover(
			&ep,
			&bearer,
			&AgentGlanceTakeoverReq { control: Some(next_control), nudge: None },
		)
		.map(|r| r.glance),
	});
}

fn toggle_screen(app: &mut Tern) {
	if app.phone_ui.hostctl.in_flight_action {
		return;
	}
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет подключения", "Хост недоступен");
		return;
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		phone_cockpit::open_setup(app);
		return;
	}
	let current_on = effective_screen_on(&app.phone_ui.hostctl);
	let next_on = !current_on;
	let state_str = if next_on { "on" } else { "off" };
	let host = active_host(app);
	app.phone_ui.hostctl.optimistic_screen_on = Some(next_on);
	app.phone_ui.hostctl.in_flight_action = true;
	touch::haptic(app, Haptic::Light);
	redraw_all(app);

	let bearer = creds.bearer;
	spawn_job(app, "tern-hc-screen", move || Reply::Screen {
		host,
		res: companion::system_screen(&ep, &bearer, state_str, None),
	});
}

fn set_noise_mode(app: &mut Tern, mode: NoiseMode) {
	if app.phone_ui.hostctl.in_flight_action {
		return;
	}
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет подключения", "Хост недоступен");
		return;
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		phone_cockpit::open_setup(app);
		return;
	}
	let host = active_host(app);
	app.phone_ui.hostctl.optimistic_noise = Some(mode.as_str().to_owned());
	app.phone_ui.hostctl.in_flight_action = true;
	touch::haptic(app, Haptic::Selection);
	redraw_all(app);

	let bearer = creds.bearer;
	spawn_job(app, "tern-hc-noise", move || Reply::Noise {
		host,
		res: companion::system_noise_mode(&ep, &bearer, mode),
	});
}

fn start_biometric_power(app: &mut Tern, action: SystemPowerAction) {
	if app.phone_ui.hostctl.in_flight_action {
		return;
	}
	let Ok(ep) = resolve_endpoint(app) else {
		app.phone_ui.hostctl.confirm_phase = ConfirmPhase::Error;
		app.phone_ui.hostctl.confirm_error = Some(String::from("Нет подключения к хосту"));
		redraw_confirm(app);
		return;
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		app.phone_ui.hostctl.confirm_phase = ConfirmPhase::Error;
		app.phone_ui.hostctl.confirm_needs_setup = true;
		app.phone_ui.hostctl.confirm_error =
			Some(String::from("Companion не привязан. Настрой ключ P-256 в «Companion и биометрия»."));
		redraw_confirm(app);
		return;
	}
	let host = active_host(app);
	let hostname = host_display_name(app);
	let title = match action {
		SystemPowerAction::Poweroff => format!("Выключить {hostname}"),
		SystemPowerAction::Reboot => format!("Перезагрузить {hostname}"),
	};
	let subtitle = format!("Подпись P-256 · {}", creds.device_id);
	app.phone_ui.hostctl.in_flight_action = true;
	app.phone_ui.hostctl.confirm_phase = ConfirmPhase::InFlight;
	app.phone_ui.hostctl.confirm_error = None;
	app.phone_ui.hostctl.confirm_needs_setup = false;
	if let Some(gate) = app.phone_ui.hostctl.confirm_gate {
		phone_swipe::set_confirm_phase(app, gate, ConfirmPhase::InFlight, None);
	} else {
		redraw_confirm(app);
	}

	let target_hostname = hostname.clone();
	spawn_job(app, "tern-hc-power", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				action.challenge_action(),
				&target_hostname,
				SYSTEM_ZERO_SHA,
			)?;
			let sig = phone_cockpit::platform_sign_blocking(
				&title,
				&subtitle,
				&ch.canonical_payload,
			)?;
			companion::system_shutdown(
				&ep,
				&creds.bearer,
				action,
				&creds.device_id,
				&ch.nonce,
				SYSTEM_ZERO_SHA,
				&sig,
			)
		})();
		Reply::Shutdown { host, action, hostname, res }
	});
}

fn drain_replies(app: &mut Tern) {
	let mut received = Vec::new();
	if let Some(rx) = &app.phone_ui.hostctl.rx {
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
	redraw_all(app);
}

fn handle_reply(app: &mut Tern, msg: Reply) {
	let cur = active_host(app);
	match msg {
		Reply::Stats { host, epoch, res } => {
			app.phone_ui.hostctl.in_flight_stats = false;
			if host != cur || epoch != app.phone_ui.hostctl.epoch {
				return;
			}
			match res {
				Ok(stats) => {
					app.phone_ui.hostctl.stats = Some(stats);
					app.phone_ui.hostctl.consecutive_errors = 0;
				},
				Err(_) => {
					app.phone_ui.hostctl.consecutive_errors =
						app.phone_ui.hostctl.consecutive_errors.saturating_add(1);
					if app.phone_ui.hostctl.consecutive_errors >= 2 {
						app.phone_ui.hostctl.stats = None;
					}
				},
			}
		},
		Reply::Glance { host, epoch, res } => {
			app.phone_ui.hostctl.in_flight_glance = false;
			if host != cur || epoch != app.phone_ui.hostctl.epoch {
				return;
			}
			if let Ok(glance) = res {
				app.phone_ui.hostctl.glance = glance.active.then_some(glance);
			}
		},
		Reply::GlanceTakeover { host, res } => {
			app.phone_ui.hostctl.in_flight_action = false;
			if host != cur {
				return;
			}
			match res {
				Ok(glance) => {
					touch::haptic(app, Haptic::Success);
					app.phone_ui.hostctl.glance = glance.active.then_some(glance);
				},
				Err(err) => {
					touch::haptic(app, Haptic::Error);
					toast_level(&mut app.ui, ToastLevel::Error, "На компе", &err);
				},
			}
		},
		Reply::Screen { host, res } => {
			app.phone_ui.hostctl.in_flight_action = false;
			app.phone_ui.hostctl.optimistic_screen_on = None;
			if host != cur {
				return;
			}
			match res {
				Ok(resp) => {
					touch::haptic(app, Haptic::Success);
					if let Some(stats) = &mut app.phone_ui.hostctl.stats {
						stats.screen_on = resp.screen_on;
						stats.noise_mode = resp.noise_mode;
					}
					fetch_stats(app);
				},
				Err(err) => {
					touch::haptic(app, Haptic::Error);
					toast_level(&mut app.ui, ToastLevel::Error, "Экран ПК", &err);
				},
			}
		},
		Reply::Noise { host, res } => {
			app.phone_ui.hostctl.in_flight_action = false;
			app.phone_ui.hostctl.optimistic_noise = None;
			if host != cur {
				return;
			}
			match res {
				Ok(resp) => {
					touch::haptic(app, Haptic::Success);
					if let Some(stats) = &mut app.phone_ui.hostctl.stats {
						stats.noise_mode = resp.noise_mode;
						if resp.power_profile.is_some() {
							stats.power_profile = resp.power_profile;
						}
					}
					fetch_stats(app);
				},
				Err(err) => {
					touch::haptic(app, Haptic::Error);
					toast_level(&mut app.ui, ToastLevel::Error, "Режим шума", &err);
				},
			}
		},
		Reply::Shutdown { host, action, hostname, res } => {
			app.phone_ui.hostctl.in_flight_action = false;
			if host != cur {
				return;
			}
			match res {
				Ok(resp) => {
					touch::haptic(app, Haptic::Success);
					let (title, verb, settled) = match action {
						SystemPowerAction::Poweroff => {
							("ПК выключается", "Выключение", "Выключение подтверждено")
						},
						SystemPowerAction::Reboot => {
							("ПК перезагружается", "Перезагрузка", "Перезагрузка подтверждена")
						},
					};
					let delay = resp.delay_secs.max(1);
					let settled_label = format!("{settled} · {delay} с");
					app.phone_ui.hostctl.confirm_phase = ConfirmPhase::Resolved;
					app.phone_ui.hostctl.confirm_resolved_msg = Some(settled_label.clone());
					if let Some(gate) = app.phone_ui.hostctl.confirm_gate {
						phone_swipe::set_confirm_phase(
							app,
							gate,
							ConfirmPhase::Resolved,
							Some(&settled_label),
						);
					}
					toast_level(
						&mut app.ui,
						ToastLevel::Info,
						title,
						&format!("{verb} {hostname} через {delay} с"),
					);
					let body = app.ui.body();
					let _ = app.ui.after_for(body, RESOLVED_CLOSE_DELAY_MS, |doc| {
						super::defer(doc, |app| {
							if is_confirm_open(app)
								&& app.phone_ui.hostctl.confirm_phase == ConfirmPhase::Resolved
							{
								phone_sheet::close(app);
							}
						});
					});
				},
				Err(err) => {
					touch::haptic(app, Haptic::Error);
					let needs_setup = error_needs_biometric_setup(&err);
					app.phone_ui.hostctl.confirm_phase = ConfirmPhase::Error;
					app.phone_ui.hostctl.confirm_needs_setup = needs_setup;
					app.phone_ui.hostctl.confirm_error = Some(err.clone());
					if needs_setup {
						toast_level(
							&mut app.ui,
							ToastLevel::Error,
							"Биометрия не настроена",
							"Привяжи ключ P-256 в «Companion и биометрия»",
						);
					} else {
						toast_level(&mut app.ui, ToastLevel::Error, "Питание ПК", &err);
					}
				},
			}
		},
	}
}

fn error_needs_biometric_setup(err: &str) -> bool {
	let lower = err.to_ascii_lowercase();
	lower.contains("unknown_device")
		|| lower.contains("invalid_signature")
		|| lower.contains("unauthorized")
		|| lower.contains("http 401")
		|| lower.contains("keystore")
		|| lower.contains("biometric")
		|| lower.contains("enroll")
		|| lower.contains("not registered")
}

// ── Rendering ────────────────────────────────────────────────────────────────

fn effective_screen_on(hc: &HostCtl) -> bool {
	hc.optimistic_screen_on
		.or_else(|| hc.stats.as_ref().map(|s| s.screen_on))
		.unwrap_or(true)
}

fn effective_noise_mode(hc: &HostCtl) -> NoiseMode {
	hc.optimistic_noise
		.as_deref()
		.or_else(|| hc.stats.as_ref().map(|s| s.noise_mode.as_str()))
		.map_or(NoiseMode::Whisper, NoiseMode::from_wire)
}

fn redraw_all(app: &mut Tern) {
	render_drawer(app);
	if let Some(page) = app.phone_ui.hostctl.detail_page
		&& is_detail_open(app)
	{
		let (title, sub) = detail_header(app);
		phone_sheet::retitle(app, title, Some(sub));
		render_detail(app, page);
	}
	// Avoid tearing down the live ConfirmGate while its in-flight or resolved
	// perimeter glow animation is playing; only rebuild on Armed/Error updates.
	if matches!(
		app.phone_ui.hostctl.confirm_phase,
		ConfirmPhase::Armed | ConfirmPhase::Error
	) {
		redraw_confirm(app);
	}
}

fn redraw_confirm(app: &mut Tern) {
	if let Some(page) = app.phone_ui.hostctl.confirm_page
		&& is_confirm_open(app)
	{
		render_confirm(app, page);
	}
}

fn clear_children(ui: &mut Document, parent: NodeId) {
	let kids: Vec<NodeId> = ui.children(parent).to_vec();
	for kid in kids {
		ui.remove(kid);
	}
}

fn render_drawer(app: &mut Tern) {
	let Some(container) = app.ui.get_element_by_id("tn-dw-hostctl") else {
		return;
	};
	let host_count = app
		.session
		.hosts()
		.iter()
		.filter(|h| h.id != LOCAL)
		.count();
	let hc = &app.phone_ui.hostctl;
	let glance_opt = hc.glance.clone().filter(|g| g.active);
	let Some(stats) = hc.stats.clone() else {
		let stamp = DrawerStamp {
			visible:        false,
			host_name:      String::new(),
			host_count:     0,
			hero_num:       String::new(),
			metrics:        String::new(),
			dot_tone:       "",
			fan_pill:       String::new(),
			screen_on:      true,
			noise:          String::new(),
			action_pending: false,
			sync_pending:   false,
			glance_active:  false,
			glance_step:    String::new(),
			glance_title:   String::new(),
			glance_control: String::new(),
		};
		if hc.drawer_stamp.as_ref() == Some(&stamp) {
			return;
		}
		app.phone_ui.hostctl.drawer_stamp = Some(stamp);
		app.ui.set_attr(container, "hidden", true);
		clear_children(&mut app.ui, container);
		return;
	};

	let screen_on = effective_screen_on(hc);
	let noise = effective_noise_mode(hc);
	let action_pending = hc.in_flight_action;
	let sync_pending = hc.in_flight_stats;
	let host_name = host_display_name(app);
	let hero_num = hero_primary_figure(&stats);
	let metrics = compact_metrics_line(&stats);
	let fan_pill = primary_fan_pill(&stats.fans);
	let dot_tone = header_dot_tone(&stats, screen_on);
	let glance_active = glance_opt.is_some();
	let glance_step = glance_opt.as_ref().map(|g| g.step.clone()).unwrap_or_default();
	let glance_title = glance_opt.as_ref().map(|g| g.title.clone()).unwrap_or_default();
	let glance_control = glance_opt.as_ref().map(|g| g.control.clone()).unwrap_or_default();

	let stamp = DrawerStamp {
		visible: true,
		host_name: host_name.clone(),
		host_count,
		hero_num: hero_num.clone(),
		metrics: metrics.clone(),
		dot_tone,
		fan_pill: fan_pill.clone(),
		screen_on,
		noise: noise.as_str().to_owned(),
		action_pending,
		sync_pending,
		glance_active,
		glance_step,
		glance_title,
		glance_control,
	};
	if app.phone_ui.hostctl.drawer_stamp.as_ref() == Some(&stamp) {
		return;
	}
	app.phone_ui.hostctl.drawer_stamp = Some(stamp);

	app.ui.set_attr(container, "hidden", false);
	clear_children(&mut app.ui, container);

	// Serene single Desktop Agent Glance card when an agent is working on PC.
	if let Some(glance) = glance_opt {
		mount_glance_card(&mut app.ui, container, &glance, action_pending);
	}

	let screen_badge = if screen_on { "ON" } else { "OFF" };
	let screen_badge_tone = if screen_on { "ok" } else { "sleep" };
	let screen_label = if screen_on { "Screen Off" } else { "Wake" };
	let screen_icon = if screen_on { Icon::Moon } else { Icon::Monitor };
	let deck_pill = if host_count > 1 {
		format!("{host_count} PC")
	} else {
		String::new()
	};

	let deck = app.ui.create(Tag::Div);
	app.ui.append(container, deck);
	ui!(patch &mut app.ui, deck =>
		<div class="dw-hc-deck">
			<div class="dw-hc-peek" aria-hidden="true"/>
			<div class="dw-hc-card">
				<button class="dw-hc-head tp-press" type="button" aria-haspopup="dialog"
					on:click={|doc, _| {
						super::defer(doc, |app| {
							phone::close(app);
							open_detail(app);
						});
					}}>
					<div class="dw-hc-top">
						<span class="dw-hc-dot" data-tone={dot_tone} aria-hidden="true"/>
						<span class="dw-hc-host">{host_name}</span>
						if !deck_pill.is_empty() {
							<span class="dw-hc-pill" data-tone="deck">{deck_pill}</span>
						}
						<span class="dw-hc-pill" data-tone={screen_badge_tone}>{screen_badge}</span>
						<span class="dw-hc-chev" aria-hidden="true"><i:chev-r/></span>
					</div>
					<div class="dw-hc-hero-row">
						<span class="dw-hc-hero-num">{hero_num}</span>
						<span class="dw-hc-metrics">{metrics}</span>
					</div>
					if !fan_pill.is_empty() {
						<div class="dw-hc-sub">
							<span class="dw-hc-pill">{fan_pill}</span>
							<span class="dw-hc-pill">{format!("Agents {}", stats.active_agents)}</span>
						</div>
					}
				</button>
				<div class="dw-hc-acts">
					<button class="dw-hc-btn screen tp-press" class:off={!screen_on} type="button"
						disabled={action_pending}
						on:click={|doc, _| super::defer(doc, toggle_screen)}>
						<i:{screen_icon}/>
						<span>{screen_label}</span>
					</button>
					<button class="dw-hc-btn sync tp-press" type="button" aria-label="Обновить телеметрию"
						disabled={sync_pending}
						on:click={|doc, _| super::defer(doc, manual_refresh)}>
						<i:refresh/>
					</button>
					<button class="dw-hc-btn danger tp-press" type="button" aria-haspopup="dialog"
						disabled={action_pending}
						on:click={|doc, _| {
							super::defer(doc, |app| {
								phone::close(app);
								open_power_confirm(app, SystemPowerAction::Poweroff);
							});
						}}>
						<i:power/>
						<span>"Off"</span>
					</button>
				</div>
				<div class="dw-hc-noise" role="group" aria-label="Режим шума">
					<button class="dw-hc-chip tp-press" class:on={noise == NoiseMode::Whisper} type="button"
						disabled={action_pending}
						on:click={|doc, _| super::defer(doc, |app| set_noise_mode(app, NoiseMode::Whisper))}>
						{NoiseMode::Whisper.label()}
					</button>
					<button class="dw-hc-chip tp-press" class:on={noise == NoiseMode::Quiet} type="button"
						disabled={action_pending}
						on:click={|doc, _| super::defer(doc, |app| set_noise_mode(app, NoiseMode::Quiet))}>
						{NoiseMode::Quiet.label()}
					</button>
					<button class="dw-hc-chip tp-press" class:on={noise == NoiseMode::Auto} type="button"
						disabled={action_pending}
						on:click={|doc, _| super::defer(doc, |app| set_noise_mode(app, NoiseMode::Auto))}>
						{NoiseMode::Auto.label()}
					</button>
				</div>
			</div>
		</div>
	);
}

fn detail_header(app: &Tern) -> (String, String) {
	let hostname = host_display_name(app);
	let screen_on = effective_screen_on(&app.phone_ui.hostctl);
	let noise = effective_noise_mode(&app.phone_ui.hostctl);
	let sub = match &app.phone_ui.hostctl.stats {
		Some(s) => {
			let screen = if screen_on { "Экран ON" } else { "Экран OFF" };
			format!("{screen} · {} · up {}", noise.label(), fmt_uptime(s.uptime_secs))
		},
		None => String::from("Обновление телеметрии…"),
	};
	(hostname, sub)
}

fn mount_glance_card(
	ui: &mut Document,
	parent: NodeId,
	glance: &AgentGlance,
	action_pending: bool,
) {
	let step = if glance.step.trim().is_empty() {
		String::from("Работает на компе")
	} else {
		glance.step.clone()
	};
	let heading = format!("На компе · {step}");
	let preview = glance
		.preview_text
		.as_deref()
		.filter(|s| !s.trim().is_empty())
		.unwrap_or(&glance.title)
		.trim()
		.to_owned();
	let is_human = glance.control == "human";
	let cta_label = if is_human { "Вернуть агенту" } else { "Перехватить" };
	let gcard = ui.create(Tag::Div);
	ui.append(parent, gcard);
	ui!(patch ui, gcard =>
		<div class="dw-glance-card">
			<div class="dw-glance-head">
				<span class="dw-glance-dot" data-human={if is_human { "true" } else { "false" }} aria-hidden="true"/>
				<span class="dw-glance-title">{heading}</span>
			</div>
			if !preview.is_empty() {
				<div class="dw-glance-preview">{preview}</div>
			}
			<button class="dw-glance-cta tp-press" class:human={is_human} type="button"
				disabled={action_pending}
				on:click={|doc, _| super::defer(doc, toggle_glance_takeover)}>
				{cta_label}
			</button>
		</div>
	);
}

fn render_detail(app: &mut Tern, page: NodeId) {
	clear_children(&mut app.ui, page);
	let root = app.ui.create(Tag::Div);
	app.ui.append(page, root);
	app.ui.add_class(root, "hc-card");

	if let Some(glance) = app.phone_ui.hostctl.glance.clone().filter(|g| g.active) {
		let pending = app.phone_ui.hostctl.in_flight_action;
		mount_glance_card(&mut app.ui, root, &glance, pending);
	}

	// 0. Layered multi-host deck rail when more than one remote PC host is configured
	let hosts: Vec<(HostId, String, bool)> = {
		let cur = active_host(app);
		app.session
			.hosts()
			.iter()
			.filter(|h| h.id != LOCAL)
			.map(|h| (h.id, h.name.clone(), h.id == cur))
			.collect()
	};
	if hosts.len() > 1 {
		let rail = app.ui.create(Tag::Div);
		app.ui.append(root, rail);
		app.ui.add_class(rail, "hc-deck-rail");
		for (hid, name, is_cur) in hosts {
			let chip = app.ui.create(Tag::Button);
			app.ui.append(rail, chip);
			ui!(patch &mut app.ui, chip =>
				<button class="hc-deck-chip tp-press" class:on={is_cur} type="button"
					on:click={move |doc, _| super::defer(doc, move |app| switch_detail_host(app, hid))}>
					<i:laptop/>
					<span>{name}</span>
				</button>
			);
		}
	}

	let Some(stats) = app.phone_ui.hostctl.stats.clone() else {
		let note = app.ui.create(Tag::Div);
		app.ui.append(root, note);
		ui!(patch &mut app.ui, note => <div class="hc-footnote">"Загрузка телеметрии ПК…"</div>);
		return;
	};

	let screen_on = effective_screen_on(&app.phone_ui.hostctl);
	let noise = effective_noise_mode(&app.phone_ui.hostctl);
	let pending = app.phone_ui.hostctl.in_flight_action;
	let sync_pending = app.phone_ui.hostctl.in_flight_stats;

	// 1. Hero Host Status Card (BentoCardStack layered surface)
	let hero_fig = hero_primary_figure(&stats);
	let dot_tone = header_dot_tone(&stats, screen_on);
	let hero_tone = temp_tone(stats.cpu_temp_c, 75.0, 85.0);
	let profile = stats
		.power_profile
		.as_deref()
		.unwrap_or("companion");
	let screen_badge = if screen_on { "ЭКРАН ON" } else { "ЭКРАН OFF" };
	let screen_badge_tone = if screen_on { "ok" } else { "sleep" };
	let cpu_load_line = format!("CPU {:.0}% · RAM {}%", stats.cpu_pct, stats.ram_pct);
	let up_line = format!("up {} · {}", fmt_uptime(stats.uptime_secs), noise.label());

	let hero = app.ui.create(Tag::Div);
	app.ui.append(root, hero);
	ui!(patch &mut app.ui, hero =>
		<div class="hc-hero-stack">
			<div class="hc-hero-peek" aria-hidden="true"/>
			<div class="hc-hero">
				<div class="hc-hero-eyebrow">
					<span class="dw-hc-dot" data-tone={dot_tone} aria-hidden="true"/>
					<span class="hc-hero-cap">{format!("{} · {}", stats.hostname, profile)}</span>
					<span class="hc-hero-badge" data-tone={screen_badge_tone}>{screen_badge}</span>
				</div>
				<div class="hc-hero-main">
					<span class="hc-hero-fig" data-tone={hero_tone}>{hero_fig}</span>
					<div class="hc-hero-load">
						<span class="hc-hero-subval">{cpu_load_line}</span>
						<span class="hc-hero-up">{up_line}</span>
					</div>
				</div>
				<div class="hc-hero-trust">
					<i:shield/>
					<span>"Термозащита: CPU 90°C · GPU 82°C · NVMe 74°C"</span>
				</div>
			</div>
		</div>
	);

	// 2. 4-Column Circular Tactile Quick-Action Strip (100% real actions)
	let screen_lbl = if screen_on { "Sleep" } else { "Wake" };
	let screen_ico = if screen_on { Icon::Moon } else { Icon::Monitor };
	let quick = app.ui.create(Tag::Div);
	app.ui.append(root, quick);
	ui!(patch &mut app.ui, quick =>
		<div class="hc-quick-strip" role="group" aria-label="Быстрые действия ПК">
			<button class="hc-quick-act tp-press" class:accent={!screen_on} type="button"
				disabled={pending}
				on:click={|doc, _| super::defer(doc, toggle_screen)}>
				<span class="hc-quick-orb"><i:{screen_ico}/></span>
				<span class="hc-quick-lbl">{screen_lbl}</span>
			</button>
			<button class="hc-quick-act tp-press" type="button"
				disabled={sync_pending}
				on:click={|doc, _| super::defer(doc, manual_refresh)}>
				<span class="hc-quick-orb"><i:refresh/></span>
				<span class="hc-quick-lbl">"Sync"</span>
			</button>
			<button class="hc-quick-act warn tp-press" type="button"
				disabled={pending}
				on:click={|doc, _| super::defer(doc, |app| open_power_confirm(app, SystemPowerAction::Reboot))}>
				<span class="hc-quick-orb"><i:repeat/></span>
				<span class="hc-quick-lbl">"Reboot"</span>
			</button>
			<button class="hc-quick-act danger tp-press" type="button"
				disabled={pending}
				on:click={|doc, _| super::defer(doc, |app| open_power_confirm(app, SystemPowerAction::Poweroff))}>
				<span class="hc-quick-orb"><i:power/></span>
				<span class="hc-quick-lbl">"Off"</span>
			</button>
		</div>
	);

	// 3. 2-Column Bento Telemetry Grid (CPU/RAM, GPU/Temp, NVMe/Cooling, Running Agents)
	let bento = app.ui.create(Tag::Div);
	app.ui.append(root, bento);
	app.ui.add_class(bento, "hc-bento-grid");

	// Tile 1: CPU & RAM
	let cpu_val = format!("{:.0}%", stats.cpu_pct);
	let cpu_tag = stats
		.cpu_temp_c
		.map_or_else(String::new, |t| format!("{t:.0}°C"));
	let cpu_tone = temp_tone(stats.cpu_temp_c, 75.0, 85.0);
	let cpu_frac = (stats.cpu_pct / 100.0).clamp(0.0, 1.0);
	let used_gib = stats.ram_used_mib as f32 / 1024.0;
	let total_gib = (stats.ram_total_mib.max(1)) as f32 / 1024.0;
	let ram_sub = if stats.zram_used_mib > 0 {
		format!("{used_gib:.1}/{total_gib:.0}G · zram {}M", stats.zram_used_mib)
	} else {
		format!("{used_gib:.1}/{total_gib:.1} GiB")
	};
	let ram_tone = if stats.ram_pct >= 90 {
		"error"
	} else if stats.ram_pct >= 78 {
		"warn"
	} else {
		"accent"
	};
	let ram_frac = (stats.ram_pct as f32 / 100.0).clamp(0.0, 1.0);
	mount_bento_dual_tile(
		&mut app.ui,
		bento,
		Icon::Cpu,
		"CPU / RAM",
		&cpu_tag,
		&cpu_val,
		cpu_tone,
		cpu_frac,
		&ram_sub,
		&format!("{}%", stats.ram_pct),
		ram_tone,
		ram_frac,
	);

	// Tile 2: GPU & Temp
	let gpu_val = match (stats.gpu_temp_c, stats.gpu_util_pct) {
		(Some(t), _) => format!("{t:.0}°C"),
		(None, Some(u)) => format!("{u}%"),
		(None, None) => String::from("—"),
	};
	let gpu_tag = stats
		.gpu_util_pct
		.map_or_else(String::new, |u| format!("{u}%"));
	let mut gpu_sub_parts = Vec::new();
	if let Some(w) = stats.gpu_power_w {
		gpu_sub_parts.push(format!("{w:.0}W"));
	}
	if let Some(fan) = stats.gpu_fan_pct {
		gpu_sub_parts.push(format!("fan {fan}%"));
	}
	let gpu_sub = if gpu_sub_parts.is_empty() {
		String::from("Нет GPU датчика")
	} else {
		gpu_sub_parts.join(" · ")
	};
	let gpu_tone = temp_tone(stats.gpu_temp_c, 72.0, 80.0);
	let gpu_frac = stats
		.gpu_util_pct
		.map(|u| (u as f32 / 100.0).clamp(0.0, 1.0))
		.or_else(|| stats.gpu_temp_c.map(|t| (t / 90.0).clamp(0.0, 1.0)))
		.unwrap_or(0.0);
	mount_bento_tile(
		&mut app.ui,
		bento,
		Icon::Gauge,
		"GPU",
		&gpu_tag,
		&gpu_val,
		gpu_tone,
		Some(gpu_frac),
		&gpu_sub,
	);

	// Tile 3: NVMe & Cooling
	let fan_pill = primary_fan_pill(&stats.fans);
	let (nvme_val, nvme_tone, nvme_frac) = match stats.nvme_temp_c {
		Some(t) => (format!("{t:.0}°C"), temp_tone(Some(t), 62.0, 70.0), Some((t / 80.0).clamp(0.0, 1.0))),
		None if !fan_pill.is_empty() => (fan_pill.clone(), "accent", None),
		None => (String::from("—"), "muted", None),
	};
	let nvme_sub = if !fan_pill.is_empty() && stats.nvme_temp_c.is_some() {
		format!("{fan_pill} · {}", noise.label())
	} else {
		format!("Режим · {}", noise.label())
	};
	mount_bento_tile(
		&mut app.ui,
		bento,
		Icon::Thermometer,
		"NVMe / Охл.",
		noise.label(),
		&nvme_val,
		nvme_tone,
		nvme_frac,
		&nvme_sub,
	);

	// Tile 4: Running Agents (tappable -> opens New Agent sheet)
	let agents_val = stats.active_agents.to_string();
	let agents_tone = if stats.active_agents > 0 { "ok" } else { "muted" };
	let agents_sub = format!("up {} · Запустить", fmt_uptime(stats.uptime_secs));
	let agents_tile = app.ui.create(Tag::Button);
	app.ui.append(bento, agents_tile);
	ui!(patch &mut app.ui, agents_tile =>
		<button class="hc-tile tap tp-press" type="button"
			on:click={|doc, _| super::defer(doc, |app| {
				phone_sheet::close(app);
				phone_cockpit::open_new_agent(app, false);
			})}>
			<div class="hc-tile-head">
				<span class="hc-tile-k"><i:activity/><span>"Агенты"</span></span>
				<span class="hc-tile-tag"><i:chev-r/></span>
			</div>
			<div class="hc-tile-val" data-tone={agents_tone}>{agents_val}</div>
			<div class="hc-tile-sub">{agents_sub}</div>
		</button>
	);

	// 4. Fans (it8689)
	if !stats.fans.is_empty() {
		mount_section(&mut app.ui, root, "Вентиляторы", "it8689");
		let grid = app.ui.create(Tag::Div);
		app.ui.append(root, grid);
		app.ui.add_class(grid, "hc-fans");
		for fan in &stats.fans {
			mount_fan_tile(&mut app.ui, grid, fan);
		}
	}

	// 5. Screen Off noise mode
	mount_section(&mut app.ui, root, "Screen Off · шум", "");
	let modes = app.ui.create(Tag::Div);
	app.ui.append(root, modes);
	ui!(patch &mut app.ui, modes =>
		<div class="hc-modes" role="group" aria-label="Режим шума при выключенном экране">
			<button class="hc-mode tp-press" class:on={noise == NoiseMode::Whisper} type="button"
				disabled={pending}
				on:click={|doc, _| super::defer(doc, |app| set_noise_mode(app, NoiseMode::Whisper))}>
				<span class="hc-mode-name">{NoiseMode::Whisper.label()}</span>
				<span class="hc-mode-sub">{NoiseMode::Whisper.detail()}</span>
			</button>
			<button class="hc-mode tp-press" class:on={noise == NoiseMode::Quiet} type="button"
				disabled={pending}
				on:click={|doc, _| super::defer(doc, |app| set_noise_mode(app, NoiseMode::Quiet))}>
				<span class="hc-mode-name">{NoiseMode::Quiet.label()}</span>
				<span class="hc-mode-sub">{NoiseMode::Quiet.detail()}</span>
			</button>
			<button class="hc-mode tp-press" class:on={noise == NoiseMode::Auto} type="button"
				disabled={pending}
				on:click={|doc, _| super::defer(doc, |app| set_noise_mode(app, NoiseMode::Auto))}>
				<span class="hc-mode-name">{NoiseMode::Auto.label()}</span>
				<span class="hc-mode-sub">{NoiseMode::Auto.detail()}</span>
			</button>
		</div>
	);
}

fn render_confirm(app: &mut Tern, page: NodeId) {
	clear_children(&mut app.ui, page);
	app.phone_ui.hostctl.confirm_gate = None;
	let Some(action) = app.phone_ui.hostctl.confirm_action else {
		return;
	};
	let hostname = host_display_name(app);
	let phase = app.phone_ui.hostctl.confirm_phase;
	let resolved_msg = app.phone_ui.hostctl.confirm_resolved_msg.clone();
	let err = app.phone_ui.hostctl.confirm_error.clone();
	let needs_setup = app.phone_ui.hostctl.confirm_needs_setup;
	let creds = creds_for_active_host(app);

	let (action_label, desc, prompt, release, tone, icon, ic_tone) = match action {
		SystemPowerAction::Poweroff => (
			"Полное выключение",
			format!("После свайпа и подписи отпечатком (P-256) хост «{hostname}» выключится через 2 секунды."),
			"Свайп для выключения",
			"Отпусти для подписи P-256",
			ConfirmTone::Danger,
			Icon::Power,
			"danger",
		),
		SystemPowerAction::Reboot => (
			"Перезагрузка системы",
			format!("После свайпа и подписи отпечатком (P-256) хост «{hostname}» перезагрузится через 2 секунды."),
			"Свайп для перезагрузки",
			"Отпусти для подписи P-256",
			ConfirmTone::Warn,
			Icon::Repeat,
			"warn",
		),
	};

	let container = app.ui.create(Tag::Div);
	app.ui.append(page, container);
	let mut gate_slot = NodeId::default();
	ui!(patch &mut app.ui, container =>
		<div class="hc-confirm">
			<div class="hc-confirm-stage">
				<div class="hc-confirm-head">
					<span class="hc-confirm-ic" data-tone={ic_tone} aria-hidden="true"><i:{icon}/></span>
					<div class="hc-confirm-who">
						<span class="hc-confirm-host">{hostname.as_str()}</span>
						<span class="hc-confirm-sub">{action_label}</span>
					</div>
				</div>
				<div class="hc-confirm-rows">
					<div class="hc-confirm-row">
						<span class="hc-confirm-k">"Защита"</span>
						<span class="hc-confirm-v">{format!("ECDSA P-256 · {}", creds.device_id)}</span>
					</div>
					<div class="hc-confirm-row">
						<span class="hc-confirm-k">"Задержка"</span>
						<span class="hc-confirm-v">"2 с (systemd)"</span>
					</div>
				</div>
				<div class="hc-confirm-note">{desc}</div>
			</div>
			if let Some(err_msg) = err {
				<div class="hc-confirm-err">{err_msg}</div>
			}
			<div ref={&mut gate_slot}/>
			if needs_setup {
				<button class="hc-confirm-setup tp-press" type="button"
					on:click={|doc, _| super::defer(doc, phone_cockpit::open_setup)}>
					<i:shield/>
					<span>"Открыть Companion и биометрия"</span>
				</button>
			}
		</div>
	);

	let gate = phone_swipe::mount_confirm_gate(app, gate_slot, ConfirmSpec {
		prompt:              Cow::Borrowed(prompt),
		release_prompt:      Cow::Borrowed(release),
		inflight_label:      Cow::Borrowed("Ожидание отпечатка…"),
		resolved_label:      Cow::Owned(
			resolved_msg.unwrap_or_else(|| String::from("Команда отправлена")),
		),
		hold_fallback_label: Cow::Borrowed("Удерживай или нажми дважды"),
		hint_left:           Cow::Borrowed("Свайп → Биометрия"),
		hint_right:          Cow::Borrowed("P-256"),
		tone,
		phase,
		icon,
		on_commit:           Rc::new(move |app| start_biometric_power(app, action)),
	});
	app.phone_ui.hostctl.confirm_gate = Some(gate);
}

fn mount_section(ui: &mut Document, parent: NodeId, title: &str, meta: &str) {
	let sec = ui.create(Tag::Div);
	ui.append(parent, sec);
	ui!(patch ui, sec =>
		<div class="hc-sec">
			<span class="hc-sec-title">{title}</span>
			<span class="hc-sec-meta" hidden={meta.is_empty()}>{meta}</span>
		</div>
	);
}

#[expect(clippy::too_many_arguments, reason = "compact Bento tile builder")]
fn mount_bento_tile(
	ui: &mut Document,
	parent: NodeId,
	icon: Icon,
	title: &str,
	tag: &str,
	val: &str,
	tone: &str,
	meter: Option<f32>,
	sub: &str,
) {
	let tile = ui.create(Tag::Div);
	ui.append(parent, tile);
	ui.add_class(tile, "hc-tile");

	let head = ui.create(Tag::Div);
	ui.append(tile, head);
	ui!(patch ui, head =>
		<div class="hc-tile-head">
			<span class="hc-tile-k"><i:{icon}/><span>{title}</span></span>
			<span class="hc-tile-tag" hidden={tag.is_empty()}>{tag}</span>
		</div>
	);

	let v = ui.create(Tag::Div);
	ui.append(tile, v);
	ui!(patch ui, v => <div class="hc-tile-val" data-tone={tone}>{val}</div>);

	if let Some(frac) = meter {
		mount_meter(ui, tile, frac, tone);
	}

	let foot = ui.create(Tag::Div);
	ui.append(tile, foot);
	ui!(patch ui, foot => <div class="hc-tile-sub">{sub}</div>);
}

#[expect(clippy::too_many_arguments, reason = "compact paired CPU+RAM Bento tile builder")]
fn mount_bento_dual_tile(
	ui: &mut Document,
	parent: NodeId,
	icon: Icon,
	title: &str,
	tag: &str,
	val: &str,
	tone: &str,
	meter_a: f32,
	sub_left: &str,
	sub_right: &str,
	tone_b: &str,
	meter_b: f32,
) {
	let tile = ui.create(Tag::Div);
	ui.append(parent, tile);
	ui.add_class(tile, "hc-tile");

	let head = ui.create(Tag::Div);
	ui.append(tile, head);
	ui!(patch ui, head =>
		<div class="hc-tile-head">
			<span class="hc-tile-k"><i:{icon}/><span>{title}</span></span>
			<span class="hc-tile-tag" hidden={tag.is_empty()}>{tag}</span>
		</div>
	);

	let v = ui.create(Tag::Div);
	ui.append(tile, v);
	ui!(patch ui, v => <div class="hc-tile-val" data-tone={tone}>{val}</div>);

	mount_meter(ui, tile, meter_a, tone);

	let sub = ui.create(Tag::Div);
	ui.append(tile, sub);
	ui!(patch ui, sub =>
		<div class="hc-tile-sub">
			<span>{sub_left}</span>
			<span class="hc-tile-sub-em">{sub_right}</span>
		</div>
	);

	mount_meter(ui, tile, meter_b, tone_b);
}

fn mount_meter(ui: &mut Document, parent: NodeId, frac: f32, tone: &str) {
	let v = frac.clamp(0.0, 1.0);
	let bar = ui.create(Tag::Div);
	ui.append(parent, bar);
	ui.add_class(bar, "hc-meter");
	let fill = ui.create(Tag::Div);
	ui.append(bar, fill);
	ui.add_class(fill, "hc-meter-fill");
	if !tone.is_empty() {
		ui.set_attr(fill, "data-tone", tone.to_owned());
	}
	ui.set_style(fill, format!("--v: {v:.4}"));
}

fn mount_fan_tile(ui: &mut Document, parent: NodeId, fan: &FanInfo) {
	let (name, is_pump) = fan_display_name(fan);
	let pwm_txt = format!("{}%", fan.pwm_pct);
	let rpm_txt = format!("{} rpm", fan.rpm);
	let frac = (f32::from(fan.pwm_pct) / 100.0).clamp(0.0, 1.0);
	let tone = if is_pump { "accent" } else { "" };

	let tile = ui.create(Tag::Div);
	ui.append(parent, tile);
	ui.add_class(tile, "hc-fan");

	let head = ui.create(Tag::Div);
	ui.append(tile, head);
	ui!(patch ui, head =>
		<div class="hc-fan-head">
			<span class="hc-fan-name">{name}</span>
			<span class="hc-fan-pwm">{pwm_txt}</span>
		</div>
	);

	let rpm = ui.create(Tag::Div);
	ui.append(tile, rpm);
	ui!(patch ui, rpm => <div class="hc-fan-rpm">{rpm_txt}</div>);

	let bar = ui.create(Tag::Div);
	ui.append(tile, bar);
	ui.add_class(bar, "hc-fan-bar");
	let fill = ui.create(Tag::Div);
	ui.append(bar, fill);
	ui.add_class(fill, "hc-meter-fill");
	if !tone.is_empty() {
		ui.set_attr(fill, "data-tone", tone.to_owned());
	}
	ui.set_style(fill, format!("--v: {frac:.4}"));
}

// ── Formatting helpers ───────────────────────────────────────────────────────

fn hero_primary_figure(s: &SystemStats) -> String {
	match s.cpu_temp_c {
		Some(t) => format!("{t:.0}°C"),
		None => format!("{:.0}%", s.cpu_pct),
	}
}

fn compact_metrics_line(s: &SystemStats) -> String {
	let mut parts = Vec::with_capacity(3);
	parts.push(format!("CPU {:.0}%", s.cpu_pct));
	if let Some(t) = s.gpu_temp_c {
		parts.push(format!("GPU {t:.0}°C"));
	}
	parts.push(format!("RAM {}%", s.ram_pct));
	parts.join(" · ")
}

fn primary_fan_pill(fans: &[FanInfo]) -> String {
	let picked = fans
		.iter()
		.find(|f| f.role == "aio" || f.channel == 1)
		.or_else(|| {
			fans.iter()
				.filter(|f| f.role != "pump" && f.channel != 5)
				.max_by_key(|f| f.rpm)
		})
		.or_else(|| fans.first());
	match picked {
		Some(f) if f.rpm > 0 => format!("{} rpm", f.rpm),
		_ => String::new(),
	}
}

fn header_dot_tone(s: &SystemStats, screen_on: bool) -> &'static str {
	let hot_err = s.cpu_temp_c.is_some_and(|t| t >= 85.0)
		|| s.gpu_temp_c.is_some_and(|t| t >= 80.0)
		|| s.nvme_temp_c.is_some_and(|t| t >= 70.0);
	if hot_err {
		return "error";
	}
	let hot_warn = s.cpu_temp_c.is_some_and(|t| t >= 75.0)
		|| s.gpu_temp_c.is_some_and(|t| t >= 72.0)
		|| s.nvme_temp_c.is_some_and(|t| t >= 62.0);
	if hot_warn {
		return "warn";
	}
	if screen_on { "ok" } else { "sleep" }
}

fn temp_tone(temp: Option<f32>, warn: f32, err: f32) -> &'static str {
	match temp {
		Some(t) if t >= err => "error",
		Some(t) if t >= warn => "warn",
		_ => "accent",
	}
}

fn fan_display_name(fan: &FanInfo) -> (String, bool) {
	if fan.role == "pump" || fan.channel == 5 {
		return (String::from("Помпа · фикс"), true);
	}
	let name = match fan.channel {
		1 => String::from("AIO"),
		3 => String::from("Case"),
		4 => String::from("Bionix"),
		_ if !fan.role.is_empty() => fan.role.clone(),
		ch => format!("PWM{ch}"),
	};
	(name, false)
}

fn fmt_uptime(secs: u64) -> String {
	let days = secs / 86_400;
	let hours = (secs % 86_400) / 3600;
	let mins = (secs % 3600) / 60;
	if days > 0 {
		format!("{days}d {hours}h")
	} else if hours > 0 {
		format!("{hours}h {mins}m")
	} else {
		format!("{mins}m")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn sample_stats() -> SystemStats {
		SystemStats {
			ok:            true,
			hostname:      String::from("owl"),
			uptime_secs:   93_600,
			cpu_pct:       24.6,
			cpu_temp_c:    Some(54.2),
			gpu_temp_c:    Some(46.0),
			gpu_power_w:   Some(31.0),
			gpu_util_pct:  Some(15),
			gpu_fan_pct:   Some(30),
			nvme_temp_c:   Some(42.0),
			ram_used_mib:  12_288,
			ram_total_mib: 32_768,
			ram_pct:       38,
			zram_used_mib: 512,
			power_profile: Some(String::from("balanced")),
			screen_on:     true,
			noise_mode:    String::from("whisper"),
			fans:          vec![
				FanInfo { channel: 1, role: String::from("aio"), rpm: 1210, pwm_pct: 45, enable: 5 },
				FanInfo { channel: 5, role: String::from("pump"), rpm: 2650, pwm_pct: 100, enable: 5 },
			],
			active_agents: 2,
		}
	}

	#[test]
	fn formats_hero_figure_metrics_and_uptime() {
		let mut s = sample_stats();
		assert_eq!(hero_primary_figure(&s), "54°C");
		assert_eq!(compact_metrics_line(&s), "CPU 25% · GPU 46°C · RAM 38%");
		assert_eq!(primary_fan_pill(&s.fans), "1210 rpm");
		assert_eq!(fmt_uptime(s.uptime_secs), "1d 2h");
		assert_eq!(fmt_uptime(3_660), "1h 1m");
		assert_eq!(fmt_uptime(240), "4m");

		s.cpu_temp_c = None;
		assert_eq!(hero_primary_figure(&s), "25%");
	}

	#[test]
	fn thermal_dot_tones_and_biometric_error_classification() {
		let mut s = sample_stats();
		assert_eq!(header_dot_tone(&s, true), "ok");
		assert_eq!(header_dot_tone(&s, false), "sleep");
		s.cpu_temp_c = Some(76.0);
		assert_eq!(header_dot_tone(&s, true), "warn");
		s.gpu_temp_c = Some(82.0);
		assert_eq!(header_dot_tone(&s, true), "error");

		assert!(error_needs_biometric_setup("HTTP 401: unknown_device"));
		assert!(error_needs_biometric_setup("keystore private key missing"));
		assert!(!error_needs_biometric_setup("connection timed out"));
	}
}
