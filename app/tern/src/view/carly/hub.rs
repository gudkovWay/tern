//! Unified Carly Hub (`CarlyView`) for Desktop (expandable right panel) and
//! Mobile (full-screen sheet from Drawer & deep-link from Attention).
//!
//! Calm 4-part layout backed by a single daemon-authoritative
//! [`tern_carly::coordinator::SwarmSnapshot`]:
//! 1. Header (`Carly` + daemon-confirmed Kill-Switch + model & `QuotaSaver` subtitle)
//! 2. `Требует решения` (active `Proposal` cards + `Promote` when a hidden worker is attached)
//! 3. `Сейчас` (single calm summary line: `N мониторов · M исполнителей`)
//! 4. `Сегодня` (chronological `AuditEntry` timeline with inline trace on Desktop / detail page on Mobile)

use std::time::Duration;

use jiff::{Timestamp, civil::Weekday, tz::TimeZone};
use stencil_hash::HashSet;
use stencil_kit::{Popover, PopoverDismiss, PopoverFocus, PopoverHandle, ToastLevel};
use stencil_ui::{EventKind, Key, NodeId, Sheet, sheet, ui};
use tern_carly::{
	coordinator::{AuditEntry, Proposal, ProposalSeverity, SwarmSnapshot},
	policy::QuotaStatus,
};
use tern_icons::Icon;
use web_time::Instant;

use super::super::{
	Tern, inbox, menus, palette, phone,
	phone_sheet::{self, Detent, Spec},
	picker,
	services::Capability,
	touch::{self, Haptic},
};
use crate::daemon::client::Client;

pub(in crate::view) const SHEET: Sheet = sheet!("hub.css");

/// Minimum interval between automatic background snapshot refresh requests.
const REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(3);

/// Retained state for Desktop & Mobile `CarlyView`, stored on [`super::Carly`].
#[derive(Default)]
pub struct Hub {
	/// Desktop right-panel popover handle.
	popover:          Option<PopoverHandle>,
	/// Desktop panel root node.
	root:             NodeId,
	/// Whether Desktop `CarlyView` is currently open.
	open:             bool,
	/// Mobile `phone_sheet` root node & main page node while open.
	mobile:           Option<(NodeId, NodeId)>,
	/// Proposal id highlighted via deep-link (Inbox / Attention).
	focused_proposal: Option<String>,
	/// Latest daemon-confirmed snapshot.
	snapshot:         Option<SwarmSnapshot>,
	/// Audit entry ids currently expanded inline on Desktop.
	expanded_audit:   HashSet<String>,
	/// Kill-switch state awaiting daemon confirmation (`Some(want_paused)`).
	pending_pause:    Option<bool>,
	/// Proposal id currently awaiting daemon decision confirmation.
	pending_decision: Option<String>,
	/// Hidden worker pane id awaiting daemon promotion.
	pending_promote:  Option<u64>,
	/// Transient error banner if daemon RPC could not be dispatched.
	error:            Option<String>,
	/// Timestamp of the last explicit refresh request.
	last_refresh:     Option<Instant>,
}

#[derive(Clone)]
enum HubAction {
	TogglePause,
	Close,
	Decide { proposal_id: String, revision: u64, action_id: String },
	Promote(u64),
	ToggleAudit(String),
	OpenAuditDetail(String),
}

/// Subscribes `CarlyView` to daemon session updates so pushed `SwarmSnapshot`s
/// refresh open views and Inbox/Attention badges with zero blocking.
pub(in crate::view) fn install(app: &mut Tern) {
	let owner = app.carly.root;
	app.subscribe(owner, &[Capability::Session], |app| {
		if sync_from_daemon(app) {
			refresh_open_views(app);
		}
	});
	// Seed from cached snapshot if the daemon already welcomed this window.
	let _ = sync_from_daemon(app);
}

/// Latest daemon-confirmed [`SwarmSnapshot`], if available.
pub fn snapshot(app: &Tern) -> Option<&SwarmSnapshot> {
	app.carly.hub.snapshot.as_ref()
}

/// Pending daemon [`Proposal`]s, sorted by severity then recency.
pub fn pending_proposals(app: &Tern) -> &[Proposal] {
	app.carly
		.hub
		.snapshot
		.as_ref()
		.map_or(&[], |s| s.pending_proposals.as_slice())
}

/// Whether Desktop or Mobile `CarlyView` is currently open.
pub fn is_open(app: &Tern) -> bool {
	app.carly.hub.open || app.carly.hub.mobile.is_some()
}

/// Injects a snapshot directly for deterministic UI & G2 unit tests.
#[cfg(test)]
pub(in crate::view) fn set_snapshot_for_tests(app: &mut Tern, snap: SwarmSnapshot) {
	app.carly.hub.snapshot = Some(snap);
	app.carly.hub.pending_pause = None;
	app.carly.hub.pending_decision = None;
	app.carly.hub.pending_promote = None;
	app.carly.hub.error = None;
	refresh_open_views(app);
}

/// Resolves the active daemon [`Client`] owning Carly's Swarm Board.
fn board_client(app: &Tern) -> Option<&Client> {
	let host = super::home(app).unwrap_or_else(|| app.session.current_host());
	app.session
		.screen_client(host)
		.or_else(|| app.session.screen_client(app.session.current_host()))
}

/// Requests a non-blocking snapshot refresh from the daemon.
pub fn request_refresh(app: &mut Tern) {
	let now = Instant::now();
	if app
		.carly
		.hub
		.last_refresh
		.is_some_and(|at| now.duration_since(at) < REFRESH_MIN_INTERVAL)
	{
		return;
	}
	if let Some(client) = board_client(app) {
		client.request_carly_board_snapshot();
		app.carly.hub.last_refresh = Some(now);
	}
}

/// Drains any updated [`SwarmSnapshot`] or async error pushed by the daemon
/// into `app.carly.hub`. Returns `true` when the UI should re-render.
pub fn sync_from_daemon(app: &mut Tern) -> bool {
	let (next, board_err) = {
		let Some(client) = board_client(app) else {
			return false;
		};
		let snap = client
			.take_carly_board_snapshot()
			.or_else(|| app.carly.hub.snapshot.is_none().then(|| client.carly_board_cached()).flatten());
		let err = client.take_carly_board_error();
		(snap, err)
	};
	let mut changed = false;
	let had_error = board_err.is_some();
	if let Some(err) = board_err {
		apply_board_error(app, err);
		changed = true;
	}
	if let Some(snap) = next {
		let snap_changed = app.carly.hub.snapshot.as_ref() != Some(&snap);
		changed |= snap_changed;
		if let Some(want_paused) = app.carly.hub.pending_pause
			&& snap.kill_switch.paused == want_paused
		{
			app.carly.hub.pending_pause = None;
		}
		if let Some(pending_id) = &app.carly.hub.pending_decision
			&& !snap.pending_proposals.iter().any(|p| p.id == *pending_id)
		{
			app.carly.hub.pending_decision = None;
		}
		if let Some(pane_id) = app.carly.hub.pending_promote
			&& !snap.active_runs.iter().any(|r| r.owner_pane == Some(pane_id))
		{
			app.carly.hub.pending_promote = None;
		}
		if !had_error && snap_changed {
			app.carly.hub.error = None;
		}
		app.carly.hub.snapshot = Some(snap);
	}
	changed
}

/// Clears any in-flight optimistic spinners and surfaces a daemon-reported
/// async error (e.g. `ShaLockMismatch`) so buttons never stay wedged.
fn apply_board_error(app: &mut Tern, err: String) {
	app.carly.hub.pending_pause = None;
	app.carly.hub.pending_decision = None;
	app.carly.hub.pending_promote = None;
	app.carly.hub.error = Some(err);
}

/// Opens `CarlyView` on the appropriate platform surface (Desktop right panel
/// or Mobile full-screen sheet), optionally focusing `proposal_id`.
pub fn open(app: &mut Tern, focus_proposal: Option<String>) {
	if phone::on(app) {
		open_mobile(app, focus_proposal);
	} else {
		open_desktop(app, focus_proposal);
	}
}

/// Toggles `CarlyView` (Command Palette `Carly: Open Hub`).
pub fn toggle(app: &mut Tern) {
	if is_open(app) {
		close(app);
	} else {
		open(app, None);
	}
}

/// Closes Desktop or Mobile `CarlyView`.
pub fn close(app: &mut Tern) {
	if let Some(popover) = app.carly.hub.popover.take() {
		popover.close(&mut app.ui);
		desktop_closed(app);
	}
	if app.carly.hub.mobile.take().is_some() {
		phone_sheet::close(app);
	}
}

/// Toggles the daemon-confirmed Kill-Switch (`Carly: Pause background`).
pub fn toggle_pause(app: &mut Tern) {
	let currently_paused = app
		.carly
		.hub
		.snapshot
		.as_ref()
		.is_some_and(|s| s.kill_switch.paused);
	let next_paused = !currently_paused;
	let reason = next_paused.then_some("paused by owner");
	let sent = if let Some(client) = board_client(app) {
		client.carly_set_paused_async(next_paused, reason);
		true
	} else {
		false
	};
	if sent {
		app.carly.hub.pending_pause = Some(next_paused);
		app.carly.hub.error = None;
		let msg = if next_paused {
			"Останавливаю фоновую Carly…"
		} else {
			"Возобновляю фоновую Carly…"
		};
		stencil_kit::toast_level(&mut app.ui, ToastLevel::Info, "Carly", msg);
	} else {
		let err = String::from("Нет связи с tern daemon — статус фона не изменён");
		app.carly.hub.error = Some(err.clone());
		stencil_kit::toast_level(&mut app.ui, ToastLevel::Error, "Carly", &err);
	}
	refresh_open_views(app);
}

/// Submits an owner decision for `(proposal_id, revision)` to the daemon.
pub fn decide_proposal(
	app: &mut Tern,
	proposal_id: &str,
	revision: u64,
	action_id: &str,
	surface: &str,
) -> Result<(), String> {
	let sent = if let Some(client) = board_client(app) {
		client.carly_decide_proposal_async(proposal_id, revision, action_id, "owner", surface);
		true
	} else {
		false
	};
	if !sent {
		let err = String::from("Нет связи с tern daemon");
		app.carly.hub.error = Some(err.clone());
		refresh_open_views(app);
		return Err(err);
	}
	app.carly.hub.pending_decision = Some(proposal_id.to_owned());
	app.carly.hub.error = None;
	refresh_open_views(app);
	Ok(())
}

/// Promotes a hidden Carly worker PTY into a visible tab in the current window
/// (revoking Carly's automatic send rights immediately on the daemon).
/// Passes `app.session.window_key()` verbatim (`""` for primary window).
pub fn promote_worker(app: &mut Tern, pane_id: u64) -> Result<(), String> {
	let window_key = app.session.window_key().to_owned();
	let sent = if let Some(client) = board_client(app) {
		client.carly_promote_worker_async(pane_id, &window_key);
		true
	} else {
		false
	};
	if !sent {
		let err = String::from("Нет связи с tern daemon");
		app.carly.hub.error = Some(err.clone());
		refresh_open_views(app);
		return Err(err);
	}
	app.carly.hub.pending_promote = Some(pane_id);
	app.carly.hub.error = None;
	refresh_open_views(app);
	Ok(())
}

// ------------------------------------------------------------------ Desktop

/// Opens the Desktop expandable right panel (`CarlyView`).
/// Does NOT add a permanent Rail icon and does NOT create a terminal tab.
pub fn open_desktop(app: &mut Tern, focus_proposal: Option<String>) {
	if phone::on(app) {
		open_mobile(app, focus_proposal);
		return;
	}
	app.carly.hub.focused_proposal = focus_proposal;
	let _ = sync_from_daemon(app);
	request_refresh(app);

	if app.carly.hub.open && app.ui.contains(app.carly.hub.root) {
		render_desktop(app);
		return;
	}

	menus::close(app);
	palette::close(app);
	if picker::is_open(app) {
		picker::cancel(app);
	}
	if inbox::is_open(app) {
		inbox::close(app);
	}
	if super::is_open(app) {
		super::close(app);
	}

	let popover = Popover::new()
		.dismiss(PopoverDismiss::Light { invoker: None })
		.focus(PopoverFocus::Restore)
		.role("dialog", "Carly")
		.open_window_with(&mut app.ui, |doc| crate::view::defer(doc, desktop_closed));
	let root = popover.root;
	{
		let ui = &mut app.ui;
		ui.attach_component_sheets(root, "tn-carly-hub", &[SHEET]);
		ui.set_attr(root, "id", "carly-hub");
		ui.add_class(root, "tn-ch");
		ui.set_attr(root, "tabindex", "-1");
		ui.set_focus_boundary(root, true);
		ui.on(root, EventKind::KeyDown, |doc, ev| {
			if ev.key == Some(Key::Escape) {
				ev.prevent();
				ev.stop();
				doc.emit(ev.current, HubAction::Close);
			}
		});
		ui.on_action::<HubAction>(root, |doc, action| {
			let action = action.clone();
			crate::view::defer(doc, move |app| handle_action(app, action, "desktop"));
			true
		});
	}
	app.carly.hub.popover = Some(popover);
	app.carly.hub.root = root;
	app.carly.hub.open = true;
	render_desktop(app);
	app.ui.focus(root);
}

fn desktop_closed(app: &mut Tern) {
	app.carly.hub.popover = None;
	app.carly.hub.open = false;
	app.carly.hub.focused_proposal = None;
	let root = app.carly.hub.root;
	if app.ui.contains(root) {
		app.ui.remove_attr(root, "id");
	}
}

fn render_desktop(app: &mut Tern) {
	if !app.carly.hub.open || !app.ui.contains(app.carly.hub.root) {
		return;
	}
	let root = app.carly.hub.root;
	let model = hub_model_name(app);
	let snap = app.carly.hub.snapshot.clone();
	let pending_pause = app.carly.hub.pending_pause;
	let pending_decision = app.carly.hub.pending_decision.clone();
	let pending_promote = app.carly.hub.pending_promote;
	let focused = app.carly.hub.focused_proposal.clone();
	let expanded = app.carly.hub.expanded_audit.clone();
	let error = app.carly.hub.error.clone();
	let now = stencil_time::clock::now();

	let paused = snap.as_ref().is_some_and(|s| s.kill_switch.paused);
	let (subtitle, subtitle_tone) = format_subtitle(&model, snap.as_ref(), now);
	let kill_label = if pending_pause.is_some() {
		"Обновление…"
	} else if paused {
		"Возобновить фон"
	} else {
		"Остановить фон"
	};
	let now_line = match &snap {
		Some(s) => format_now_summary(s.active_monitors, s.active_workers),
		None => String::from("0 мониторов · 0 исполнителей"),
	};
	let proposals: Vec<Proposal> = snap
		.as_ref()
		.map(|s| s.pending_proposals.clone())
		.unwrap_or_default();
	let audit: Vec<AuditEntry> = snap.as_ref().map(display_audit_entries).unwrap_or_default();

	let ui = &mut app.ui;
	ui!(retain ui, root =>
		<div class="ch-frame">
			<header class="ch-hd">
				<div class="ch-hd-top">
					<h2 class="ch-title">"Carly"</h2>
					<span class="ch-sp"/>
					<button class="ch-kill" class:paused={paused} class:pending={pending_pause.is_some()}
						type="button" disabled={pending_pause.is_some()}
						on:click={HubAction::TogglePause}>
						if paused { <i:play/> } else { <i:pause/> }
						<span>{kill_label}</span>
					</button>
					<button class="ch-close" type="button" aria-label="Закрыть Carly" title="Закрыть (Esc)"
						on:click={HubAction::Close}>
						<i:x/>
					</button>
				</div>
				<p class="ch-sub" class:quota={subtitle_tone == SubtitleTone::QuotaSaver}
					class:paused={subtitle_tone == SubtitleTone::Paused}>{subtitle}</p>
				if let Some(err) = &error {
					<p class="ch-err" role="status">{err}</p>
				}
			</header>
			<div class="ch-body">
				<section class="ch-sec" aria-label="Требует решения">
					<h3 class="ch-sec-h">"Требует решения"</h3>
					if proposals.is_empty() {
						<p class="ch-empty">"Нет решений, требующих внимания"</p>
					}
					for prop in &proposals, key = prop.id.clone() {
						<div class="ch-prop"
							class:focused={focused.as_deref() == Some(prop.id.as_str())}
							data-proposal={prop.id.as_str()}>
							<div class="ch-prop-hd">
								<span class={format!("ch-dot {}", severity_class(prop.severity))} aria-hidden="true"/>
								<p class="ch-prop-t">{&prop.title}</p>
							</div>
							if !prop.why.trim().is_empty() {
								<p class="ch-prop-why">{prop.why.trim()}</p>
							}
							if !prop.what_happened.trim().is_empty() && prop.what_happened.trim() != prop.why.trim() {
								<p class="ch-prop-what">{prop.what_happened.trim()}</p>
							}
							if prop.why.trim().is_empty() && prop.what_happened.trim().is_empty() && !prop.summary.trim().is_empty() {
								<p class="ch-prop-why">{prop.summary.trim()}</p>
							}
							<div class="ch-acts">
								for (idx, opt) in prop.options.iter().take(3).enumerate(), key = opt.id.clone() {
									<button class="ch-btn"
										class:primary={idx == 0 && !opt.is_destructive}
										class:danger={opt.is_destructive}
										type="button"
										disabled={pending_decision.as_deref() == Some(prop.id.as_str())}
										on:click={HubAction::Decide {
											proposal_id: prop.id.clone(),
											revision:    prop.rev,
											action_id:   opt.id.clone(),
										}}>
										{&opt.label}
									</button>
								}
								if let Some(pane_id) = attached_worker_pane(prop, snap.as_ref()) {
									<button class="ch-btn promote" type="button"
										disabled={pending_promote == Some(pane_id)}
										on:click={HubAction::Promote(pane_id)}>
										<i:open/><span>"Открыть панель"</span>
									</button>
								}
							</div>
						</div>
					}
				</section>

				<section class="ch-sec" aria-label="Сейчас">
					<h3 class="ch-sec-h">"Сейчас"</h3>
					<p class="ch-now">{now_line}</p>
				</section>

				<section class="ch-sec" aria-label="Сегодня">
					<h3 class="ch-sec-h">"Сегодня"</h3>
					if audit.is_empty() {
						<p class="ch-empty">"Сегодня фоновых действий не было"</p>
					} else {
						<div class="ch-timeline">
							for entry in &audit, key = entry.id.clone() {
								<div class="ch-audit" data-audit={entry.id.as_str()}>
									<button class="ch-audit-row" type="button"
										aria-expanded={if expanded.contains(&entry.id) { "true" } else { "false" }}
										on:click={HubAction::ToggleAudit(entry.id.clone())}>
										<span class="ch-time">{format_hhmm(entry.timestamp)}</span>
										<span class="ch-audit-main">
											<span class="ch-audit-line">{format_audit_chain(entry)}</span>
											if !entry.outcome.trim().is_empty() {
												<span class="ch-audit-out">{entry.outcome.trim()}</span>
											}
										</span>
									</button>
									<button class="ch-trace-toggle" type="button"
										aria-expanded={if expanded.contains(&entry.id) { "true" } else { "false" }}
										on:click={HubAction::ToggleAudit(entry.id.clone())}>
										{if expanded.contains(&entry.id) { "⌄ История проверки" } else { "› История проверки" }}
									</button>
									if expanded.contains(&entry.id) {
										<div class="ch-trace">
											<div><span class="ch-trace-k">"Триггер: "</span>{&entry.trigger}</div>
											if !entry.facts_observed.is_empty() {
												<div>
													<span class="ch-trace-k">"Проверка:"</span>
													<ul class="ch-trace-facts">
														for (i, fact) in entry.facts_observed.iter().enumerate(), key = i {
															<li>{fact}</li>
														}
													</ul>
												</div>
											}
											<div><span class="ch-trace-k">"Решение: "</span>{&entry.decision}</div>
											<div><span class="ch-trace-k">"Итог: "</span>{&entry.outcome}</div>
											if !entry.provenance_id.is_empty() {
												<div class="ch-trace-prov">{format!("id: {}", entry.provenance_id)}</div>
											}
										</div>
									}
								</div>
							}
						</div>
					}
				</section>
			</div>
		</div>
	);
}

// ------------------------------------------------------------------ Mobile

/// Opens the Mobile full-screen `CarlyView` page inside `phone_sheet` (wired
/// from the existing Carly drawer row and deep-linked from `Attention`).
pub fn open_mobile(app: &mut Tern, focus_proposal: Option<String>) {
	app.carly.hub.focused_proposal = focus_proposal;
	let _ = sync_from_daemon(app);
	request_refresh(app);

	if let Some((root, page)) = app.carly.hub.mobile
		&& phone_sheet::is_open(app)
		&& app.ui.contains(root)
		&& app.ui.contains(page)
	{
		render_mobile(app);
		return;
	}

	phone_sheet::open(
		app,
		Spec::new("Carly")
			.class("ch-sheet")
			.skins(&[SHEET])
			.at(Detent::Large)
			.on_close(|app| {
				app.carly.hub.mobile = None;
				app.carly.hub.focused_proposal = None;
			}),
		|app, parts| {
			app.ui.on_action::<HubAction>(parts.root, |doc, action| {
				let action = action.clone();
				crate::view::defer(doc, move |app| handle_action(app, action, "phone"));
				true
			});
			app.carly.hub.mobile = Some((parts.root, parts.page));
			render_mobile(app);
		},
	);
	touch::haptic(app, Haptic::Light);
}

fn render_mobile(app: &mut Tern) {
	let Some((root, page)) = app.carly.hub.mobile else {
		return;
	};
	if !phone_sheet::is_open(app) || !app.ui.contains(root) || !app.ui.contains(page) {
		app.carly.hub.mobile = None;
		return;
	}
	let model = hub_model_name(app);
	let snap = app.carly.hub.snapshot.clone();
	let pending_pause = app.carly.hub.pending_pause;
	let pending_decision = app.carly.hub.pending_decision.clone();
	let pending_promote = app.carly.hub.pending_promote;
	let focused = app.carly.hub.focused_proposal.clone();
	let error = app.carly.hub.error.clone();
	let now = stencil_time::clock::now();

	let paused = snap.as_ref().is_some_and(|s| s.kill_switch.paused);
	let (subtitle, subtitle_tone) = format_subtitle(&model, snap.as_ref(), now);
	let kill_label = if pending_pause.is_some() {
		"Обновление…"
	} else if paused {
		"Возобновить фон"
	} else {
		"Остановить фон"
	};
	let now_line = match &snap {
		Some(s) => format_now_summary(s.active_monitors, s.active_workers),
		None => String::from("0 мониторов · 0 исполнителей"),
	};
	let proposals: Vec<Proposal> = snap
		.as_ref()
		.map(|s| s.pending_proposals.clone())
		.unwrap_or_default();
	let audit: Vec<AuditEntry> = snap.as_ref().map(display_audit_entries).unwrap_or_default();

	if phone_sheet::depth(app) == 1 {
		phone_sheet::retitle(app, "Carly", Some(subtitle.clone()));
	}

	let ui = &mut app.ui;
	ui!(retain ui, page =>
		<div class="tn-ch-mob">
			<div class="ch-mob-head">
				<p class="ch-mob-sub" class:quota={subtitle_tone == SubtitleTone::QuotaSaver}>{subtitle}</p>
				<button class="ch-mob-kill tp-press" class:paused={paused}
					class:pending={pending_pause.is_some()}
					type="button" disabled={pending_pause.is_some()}
					on:click={HubAction::TogglePause}>
					if paused { <i:play/> } else { <i:pause/> }
					<span>{kill_label}</span>
				</button>
				if let Some(err) = &error {
					<p class="ch-mob-err" role="status">{err}</p>
				}
			</div>

			<section class="ch-mob-sec" aria-label="Требует решения">
				<h3 class="ch-mob-sh">"Требует решения"</h3>
				if proposals.is_empty() {
					<p class="ch-mob-empty">"Нет решений, требующих внимания"</p>
				}
				for prop in &proposals, key = prop.id.clone() {
					<div class="ch-mob-prop"
						class:focused={focused.as_deref() == Some(prop.id.as_str())}
						data-proposal={prop.id.as_str()}>
						<div class="ch-mob-prop-hd">
							<span class={format!("ch-mob-dot {}", severity_class(prop.severity))} aria-hidden="true"/>
							<p class="ch-mob-prop-t">{&prop.title}</p>
						</div>
						if !prop.why.trim().is_empty() {
							<p class="ch-mob-prop-why">{prop.why.trim()}</p>
						}
						if !prop.what_happened.trim().is_empty() && prop.what_happened.trim() != prop.why.trim() {
							<p class="ch-mob-prop-what">{prop.what_happened.trim()}</p>
						}
						if prop.why.trim().is_empty() && prop.what_happened.trim().is_empty() && !prop.summary.trim().is_empty() {
							<p class="ch-mob-prop-why">{prop.summary.trim()}</p>
						}
						<div class="ch-mob-acts">
							for (idx, opt) in prop.options.iter().take(3).enumerate(), key = opt.id.clone() {
								<button class="ch-mob-btn tp-press"
									class:primary={idx == 0 && !opt.is_destructive}
									class:danger={opt.is_destructive}
									type="button"
									disabled={pending_decision.as_deref() == Some(prop.id.as_str())}
									on:click={HubAction::Decide {
										proposal_id: prop.id.clone(),
										revision:    prop.rev,
										action_id:   opt.id.clone(),
									}}>
									{&opt.label}
								</button>
							}
							if let Some(pane_id) = attached_worker_pane(prop, snap.as_ref()) {
								<button class="ch-mob-btn promote tp-press" type="button"
									disabled={pending_promote == Some(pane_id)}
									on:click={HubAction::Promote(pane_id)}>
									<i:open/><span>"Открыть панель"</span>
								</button>
							}
						</div>
					</div>
				}
			</section>

			<section class="ch-mob-sec" aria-label="Сейчас">
				<h3 class="ch-mob-sh">"Сейчас"</h3>
				<p class="ch-mob-now">{now_line}</p>
			</section>

			<section class="ch-mob-sec" aria-label="Сегодня">
				<h3 class="ch-mob-sh">"Сегодня"</h3>
				if audit.is_empty() {
					<p class="ch-mob-empty">"Сегодня фоновых действий не было"</p>
				} else {
					<div class="ch-mob-timeline">
						for entry in &audit, key = entry.id.clone() {
							<button class="ch-mob-row tp-press" type="button"
								on:click={HubAction::OpenAuditDetail(entry.id.clone())}>
								<span class="ch-mob-time">{format_hhmm(entry.timestamp)}</span>
								<span class="ch-mob-tx">
									<span class="ch-mob-line">{format_audit_chain(entry)}</span>
									if !entry.outcome.trim().is_empty() {
										<span class="ch-mob-out">{entry.outcome.trim()}</span>
									}
								</span>
								<span class="ps-chev" aria-hidden="true"><i:chev-r/></span>
							</button>
						}
					</div>
				}
			</section>
		</div>
	);
}

/// Pushes a full Mobile detail view for one chronological audit timeline entry.
fn push_mobile_audit_detail(app: &mut Tern, audit_id: &str) {
	let Some(entry) = app
		.carly
		.hub
		.snapshot
		.as_ref()
		.and_then(|s| {
			s.today_audit
				.iter()
				.chain(s.recent_audit.iter())
				.find(|e| e.id == audit_id)
				.cloned()
		})
	else {
		return;
	};
	let time = format_hhmm(entry.timestamp);
	touch::haptic(app, Haptic::Light);
	phone_sheet::push(app, format!("Проверка · {time}"), move |app, page| {
		let ui = &mut app.ui;
		ui!(retain ui, page =>
			<div class="tn-ch-mob ch-mob-detail">
				<div class="ch-mob-dl">
					<span class="ch-mob-dk">"Почему проснулась"</span>
					<p class="ch-mob-dv">{&entry.trigger}</p>
				</div>
				if !entry.facts_observed.is_empty() {
					<div class="ch-mob-dl">
						<span class="ch-mob-dk">"Что проверила"</span>
						<ul class="ch-mob-facts">
							for (i, fact) in entry.facts_observed.iter().enumerate(), key = i {
								<li>{fact}</li>
							}
						</ul>
					</div>
				}
				<div class="ch-mob-dl">
					<span class="ch-mob-dk">"Решение"</span>
					<p class="ch-mob-dv">{&entry.decision}</p>
				</div>
				<div class="ch-mob-dl">
					<span class="ch-mob-dk">"Результат"</span>
					<p class="ch-mob-dv">{&entry.outcome}</p>
				</div>
				if !entry.provenance_id.is_empty() {
					<p class="ch-mob-prov">{format!("provenance: {}", entry.provenance_id)}</p>
				}
			</div>
		);
	});
}

fn handle_action(app: &mut Tern, action: HubAction, surface: &str) {
	match action {
		HubAction::Close => close(app),
		HubAction::TogglePause => {
			if surface == "phone" {
				touch::haptic(app, Haptic::Medium);
			}
			toggle_pause(app);
		},
		HubAction::Decide { proposal_id, revision, action_id } => {
			if surface == "phone" {
				touch::haptic(app, Haptic::Light);
			}
			let _ = decide_proposal(app, &proposal_id, revision, &action_id, surface);
		},
		HubAction::Promote(pane_id) => {
			if surface == "phone" {
				touch::haptic(app, Haptic::Light);
			}
			if promote_worker(app, pane_id).is_ok() {
				close(app);
			}
		},
		HubAction::ToggleAudit(id) => {
			if !app.carly.hub.expanded_audit.remove(&id) {
				app.carly.hub.expanded_audit.insert(id);
			}
			render_desktop(app);
		},
		HubAction::OpenAuditDetail(id) => push_mobile_audit_detail(app, &id),
	}
}

fn refresh_open_views(app: &mut Tern) {
	if app.carly.hub.open {
		render_desktop(app);
	}
	if app.carly.hub.mobile.is_some() {
		render_mobile(app);
	}
	if inbox::is_open(app) || super::super::attention::is_open(app) {
		app.render();
	}
}

// ------------------------------------------------------------------ Formatting helpers

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubtitleTone {
	Normal,
	QuotaSaver,
	Paused,
}

fn hub_model_name(app: &Tern) -> String {
	let configured = app.session.settings.carly.model().trim();
	if configured.is_empty() || configured == "@smol" || configured.contains("helium") {
		String::from("Helium Low")
	} else {
		configured.to_owned()
	}
}

/// Formats the calm Header subtitle (`<model> · <status>`), e.g.:
/// - `Helium Low · Экономия квоты до пятницы`
/// - `Helium Low · Наблюдает`
/// - `Helium Low · Фон на паузе`
/// - `Helium Low · Квота неизвестна`
pub(crate) fn format_subtitle(
	model: &str,
	snap: Option<&SwarmSnapshot>,
	now: Timestamp,
) -> (String, SubtitleTone) {
	let Some(snap) = snap else {
		return (format!("{model} · Наблюдает"), SubtitleTone::Normal);
	};
	if snap.kill_switch.paused {
		return (format!("{model} · Фон на паузе"), SubtitleTone::Paused);
	}
	if snap.quota.active || snap.quota.status == QuotaStatus::QuotaSaver {
		if let Some(reset_in) = snap.quota.agy_reset_in
			&& let Ok(reset_at) = now.checked_add(reset_in)
		{
			let day = russian_weekday_genitive(reset_at);
			return (
				format!("{model} · Экономия квоты до {day}"),
				SubtitleTone::QuotaSaver,
			);
		}
		return (
			format!("{model} · Экономия квоты"),
			SubtitleTone::QuotaSaver,
		);
	}
	if snap.quota.status == QuotaStatus::Unknown {
		return (
			format!("{model} · Наблюдает · квота не подтверждена"),
			SubtitleTone::Normal,
		);
	}
	(format!("{model} · Наблюдает"), SubtitleTone::Normal)
}

/// Formats the calm `Сейчас` summary line (`N мониторов · M исполнителей`).
pub(crate) fn format_now_summary(monitors: usize, workers: usize) -> String {
	format!(
		"{monitors} {} · {workers} {}",
		ru_plural(monitors, "монитор", "монитора", "мониторов"),
		ru_plural(workers, "исполнитель", "исполнителя", "исполнителей"),
	)
}

fn ru_plural(n: usize, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
	let mod100 = n % 100;
	let mod10 = n % 10;
	if (11..=14).contains(&mod100) {
		many
	} else if mod10 == 1 {
		one
	} else if (2..=4).contains(&mod10) {
		few
	} else {
		many
	}
}

fn russian_weekday_genitive(ts: Timestamp) -> &'static str {
	let tz = TimeZone::try_system().unwrap_or(TimeZone::UTC);
	match ts.to_zoned(tz).weekday() {
		Weekday::Monday => "понедельника",
		Weekday::Tuesday => "вторника",
		Weekday::Wednesday => "среды",
		Weekday::Thursday => "четверга",
		Weekday::Friday => "пятницы",
		Weekday::Saturday => "субботы",
		Weekday::Sunday => "воскресенья",
	}
}

fn format_hhmm(ts: Timestamp) -> String {
	let tz = TimeZone::try_system().unwrap_or(TimeZone::UTC);
	let z = ts.to_zoned(tz);
	format!("{:02}:{:02}", z.hour(), z.minute())
}

fn format_audit_chain(entry: &AuditEntry) -> String {
	let trig = entry.trigger.trim();
	let dec = entry.decision.trim();
	match (trig.is_empty(), dec.is_empty()) {
		(false, false) => format!("{trig} → {dec}"),
		(false, true) => trig.to_owned(),
		(true, false) => dec.to_owned(),
		(true, true) => String::from("Фоновая проверка"),
	}
}

fn display_audit_entries(snap: &SwarmSnapshot) -> Vec<AuditEntry> {
	if !snap.today_audit.is_empty() {
		snap.today_audit.clone()
	} else {
		snap.recent_audit.iter().take(20).cloned().collect()
	}
}

/// Resolves an attached hidden worker pane for `proposal` (either directly via
/// `proposal.optional_pane` or via an active `Run` matching `proposal.task_id`).
pub(crate) fn attached_worker_pane(
	proposal: &Proposal,
	snap: Option<&SwarmSnapshot>,
) -> Option<u64> {
	if let Some(pane) = proposal.optional_pane {
		return Some(pane);
	}
	let task_id = proposal.task_id.as_deref()?;
	snap?
		.active_runs
		.iter()
		.find(|r| r.task_id == task_id && r.owner_pane.is_some())
		.and_then(|r| r.owner_pane)
}

const fn severity_class(severity: ProposalSeverity) -> &'static str {
	match severity {
		ProposalSeverity::Info => "info",
		ProposalSeverity::ActionNeeded => "action",
		ProposalSeverity::Urgent => "urgent",
		ProposalSeverity::Critical => "critical",
	}
}

#[cfg(all(test, native))]
mod tests {
	use jiff::SignedDuration;
	use tern_carly::{
		coordinator::{
			ExecutionTarget, HostId, KillSwitch, ProposalOption, ProposalStatus, Run, RunOutcome,
		},
		policy::QuotaSaverState,
	};

	use super::*;
	use crate::{session::Session, settings::Settings};

	fn sample_snapshot(paused: bool, quota_active: bool) -> SwarmSnapshot {
		let now: Timestamp = "2027-01-04T10:15:00Z".parse().unwrap(); // Monday
		let quota = if quota_active {
			QuotaSaverState {
				status:                       QuotaStatus::QuotaSaver,
				active:                       true,
				allow_background_l1:          false,
				allow_background_agy_workers: false,
				allow_l0_and_proposals:       true,
				allow_fallback_to_codex:      true,
				agy_remaining_fraction:       Some(0.16),
				agy_used_fraction:            Some(0.84),
				agy_reset_in:                 Some(SignedDuration::from_hours(96)), // Friday
				cdx_remaining_fraction:       Some(0.32),
				reason:                       String::from("QuotaSaver active"),
			}
		} else {
			QuotaSaverState {
				status:                       QuotaStatus::Normal,
				active:                       false,
				allow_background_l1:          true,
				allow_background_agy_workers: true,
				allow_l0_and_proposals:       true,
				allow_fallback_to_codex:      true,
				agy_remaining_fraction:       Some(0.75),
				agy_used_fraction:            Some(0.25),
				agy_reset_in:                 Some(SignedDuration::from_hours(72)),
				cdx_remaining_fraction:       Some(0.50),
				reason:                       String::from("Normal"),
			}
		};
		SwarmSnapshot {
			host_id: HostId::local(),
			kill_switch: KillSwitch { paused, reason: None, updated_at: Some(now) },
			quota,
			daily_helium_turns_used: 4,
			daily_helium_turn_limit: 60,
			pending_proposals: vec![Proposal {
				id:               String::from("prop-1"),
				task_id:          Some(String::from("task-1")),
				rev:              2,
				host_id:          HostId::local(),
				execution_target: ExecutionTarget::LocalDaemon,
				optional_pane:    None,
				severity:         ProposalSeverity::Urgent,
				title:            String::from("l0-log-odds: 6 вопросов по нотации"),
				summary:          String::from("Astra подготовила план пререквизита L0"),
				why:              String::from("6 вопросов по Σ и P(A|B) за урок"),
				what_happened:    String::from("Черновик reflection-l0-log-odds.org готов"),
				options:          vec![
					ProposalOption {
						id:                  String::from("open_reflection"),
						label:               String::from("Открыть разбор"),
						safe_for_g2_one_tap: true,
						is_destructive:      false,
					},
					ProposalOption {
						id:                  String::from("apply_learning_plan"),
						label:               String::from("Применить к L0"),
						safe_for_g2_one_tap: false,
						is_destructive:      false,
					},
					ProposalOption {
						id:                  String::from("defer"),
						label:               String::from("Отложить"),
						safe_for_g2_one_tap: true,
						is_destructive:      false,
					},
				],
				sha_lock:         None,
				status:           ProposalStatus::Pending,
				decision:         None,
				created_at:       now,
				expires_at:       None,
				voice_briefing:   None,
			}],
			active_monitors: 3,
			enabled_monitors: 4,
			active_workers: 1,
			active_tasks: 2,
			monitors: Vec::new(),
			tasks: Vec::new(),
			active_runs: vec![Run {
				run_id:           String::from("run-1"),
				task_id:          String::from("task-1"),
				host_id:          HostId::local(),
				execution_target: ExecutionTarget::LocalDaemon,
				owner_pane:       Some(42),
				provenance_id:    String::from("prov-1"),
				causation_id:     None,
				started_at:       now,
				finished_at:      None,
				outcome:          RunOutcome::Running,
				evidence:         Vec::new(),
				error:            None,
			}],
			today_audit: vec![AuditEntry {
				id:             String::from("audit-1"),
				timestamp:      now,
				host_id:        HostId::local(),
				trigger:        String::from("worktree-drift"),
				facts_observed: vec![String::from("clean personal branch"), String::from("fast-forward ok")],
				decision:       String::from("integrate_to_main"),
				outcome:        String::from("Тихо влито в main"),
				provenance_id:  String::from("prov-wt-1"),
				proposal_id:    None,
				quiet_digest:   true,
			}],
			recent_audit: Vec::new(),
		}
	}

	#[test]
	fn formats_russian_plurals_and_subtitles_calmly() {
		assert_eq!(format_now_summary(0, 0), "0 мониторов · 0 исполнителей");
		assert_eq!(format_now_summary(1, 1), "1 монитор · 1 исполнитель");
		assert_eq!(format_now_summary(2, 3), "2 монитора · 3 исполнителя");
		assert_eq!(format_now_summary(5, 11), "5 мониторов · 11 исполнителей");
		assert_eq!(format_now_summary(21, 22), "21 монитор · 22 исполнителя");

		let now: Timestamp = "2027-01-04T10:15:00Z".parse().unwrap();
		let normal = sample_snapshot(false, false);
		let (sub, tone) = format_subtitle("Helium Low", Some(&normal), now);
		assert_eq!(sub, "Helium Low · Наблюдает");
		assert_eq!(tone, SubtitleTone::Normal);

		let saver = sample_snapshot(false, true);
		let (sub, tone) = format_subtitle("Helium Low", Some(&saver), now);
		assert!(sub.starts_with("Helium Low · Экономия квоты до "));
		assert_eq!(tone, SubtitleTone::QuotaSaver);

		let paused = sample_snapshot(true, true);
		let (sub, tone) = format_subtitle("Helium Low", Some(&paused), now);
		assert_eq!(sub, "Helium Low · Фон на паузе");
		assert_eq!(tone, SubtitleTone::Paused);
	}

	#[test]
	fn desktop_carly_view_renders_four_sections_promote_and_inline_trace() {
		let mut app = Tern::new(Session::new(Settings::default(), std::path::PathBuf::from("/tmp"), true));
		let snap = sample_snapshot(false, true);
		assert_eq!(attached_worker_pane(&snap.pending_proposals[0], Some(&snap)), Some(42));
		set_snapshot_for_tests(&mut app, snap);

		open_desktop(&mut app, Some(String::from("prop-1")));
		assert!(is_open(&app));
		let text = app.ui.text_content(app.carly.hub.root);
		assert!(text.contains("Carly"));
		assert!(text.contains("Остановить фон"));
		assert!(text.contains("Требует решения"));
		assert!(text.contains("Открыть разбор"));
		assert!(text.contains("Применить к L0"));
		assert!(text.contains("Отложить"));
		assert!(text.contains("Открыть панель"));
		assert!(text.contains("3 монитора · 1 исполнитель"));
		assert!(text.contains("Сегодня"));
		assert!(text.contains("worktree-drift → integrate_to_main"));
		assert!(!text.contains("clean personal branch"));

		// Async daemon error clears in-flight spinners and renders error banner.
		app.carly.hub.pending_pause = Some(true);
		app.carly.hub.pending_decision = Some(String::from("prop-1"));
		app.carly.hub.pending_promote = Some(42);
		apply_board_error(&mut app, String::from("sha_lock mismatch: source_sha drifted"));
		render_desktop(&mut app);
		assert!(app.carly.hub.pending_pause.is_none());
		assert!(app.carly.hub.pending_decision.is_none());
		assert!(app.carly.hub.pending_promote.is_none());
		assert!(app.ui.text_content(app.carly.hub.root).contains("sha_lock mismatch"));

		// Expand inline audit trace.
		handle_action(&mut app, HubAction::ToggleAudit(String::from("audit-1")), "desktop");
		let expanded = app.ui.text_content(app.carly.hub.root);
		assert!(expanded.contains("clean personal branch"));
		assert!(expanded.contains("prov-wt-1"));

		close(&mut app);
		assert!(!is_open(&app));
	}

	#[test]
	fn background_alerts_do_not_pop_floating_carly_pill() {
		let mut app = Tern::new(Session::new(Settings::default(), std::path::PathBuf::from("/tmp"), true));
		assert!(!super::super::is_open(&app));

		super::super::task_alert(
			&mut app,
			tern_carly::schedule::TaskId(7),
			"Worktree check",
			"Found drift in personal repo",
		);
		assert!(
			!super::super::is_open(&app),
			"routine background task_alert must NOT pop floating Carly pill"
		);

		let note = tern_carly::DelegationNotification {
			id:             tern_carly::DelegationId(3),
			target_label:   String::from("feat-x"),
			target_pane:    None,
			state:          tern_carly::DelegationState::Done,
			summary:        String::from("Done"),
			source_context: tern_carly::schedule::DelegationContext::default(),
		};
		super::super::delegation_alert(&mut app, &note);
		assert!(
			!super::super::is_open(&app),
			"background delegation_alert must NOT pop floating Carly pill"
		);
	}
}
