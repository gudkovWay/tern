//! Tern Personal HUD & Astra v3 data layer for Even G2:
//! - Unified `PaneOrigin` classification (`owner | agent_spawned | unknown`,
//!   strictly without the false `--session-id` heuristic) shared across
//!   `notices.rs`, `push.rs`, `g2_queue.rs`, and `g2_dashboard.rs`.
//! - Authoritative `HudSession` (`ЖДЁТ → БЛОК → РАБОТА`) with `strip_tofu()`.
//! - Separate CDX / AGY weekly quotas (zero USDT/RUB).
//! - Dev/preview `/widget` summary matching all 14 Astra v3 `manifest.json` keys.

use std::collections::{HashMap, HashSet};

use jiff::{Timestamp, tz::TimeZone};
use stencil_term::{ProgressState, status::State};
use tern_plugins::widget::{HostWidget, WidgetAction, WidgetView};

use super::{
	Tern,
	g2::{
		audio::TelegramNotice,
		bridge::{HudChat, HudData, HudDelivery, HudSession, WidgetSummary},
	},
	inbox,
	notices::{PaneOrigin, is_peer_agent_pane, pane_origin},
};
use crate::{
	daemon::{agent_kind_from_command, normalize_agent_kind},
	needs::Key,
	program::Program,
	session::{
		Pane,
		hosts::{HostId, HostState},
		shell_events::SessionHandle,
	},
};

/// Rows shown per page in the left column of the G2 Dashboard.
pub(super) const LIMITS_PER_PAGE: usize = 6;
const LEFT_WIDTH: usize = 20;
const RIGHT_WIDTH: usize = 28;
const LIMIT_ROW_WIDTH: usize = 22;

/// Preserves `turnStartedAt` across `Working <-> Blocked` transitions while
/// updating `stateSince` whenever a pane's authoritative status changes.
#[derive(Clone, Debug, Default)]
pub(super) struct SessionTracker {
	entries: HashMap<u64, (String, u64, u64)>,
}

impl SessionTracker {
	pub(super) fn observe(&mut self, pane_id: u64, status: &str, now_ms: u64) -> (u64, u64) {
		match self.entries.get_mut(&pane_id) {
			Some((prev_status, turn_started_at, state_since)) => {
				if prev_status != status {
					*prev_status = status.to_owned();
					*state_since = now_ms;
				}
				(*turn_started_at, *state_since)
			},
			None => {
				self.entries
					.insert(pane_id, (status.to_owned(), now_ms, now_ms));
				(now_ms, now_ms)
			},
		}
	}

	pub(super) fn retain_active(&mut self, active_ids: &HashSet<u64>) {
		self.entries.retain(|id, _| active_ids.contains(id));
	}
}

/// Parsed live metrics from the host `ai-limits/limits` widget (no USDT/RUB).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LimitsSnapshot {
	/// Compact individual limit/balance rows (`CLAUDE 72% 5h`, `CODEX 36% 7d`, ...).
	pub rows:     Vec<String>,
	/// Primary weekly usage % (`*:7d` / `Неделя` / `week`, falling back to worst limit).
	pub week_pct: Option<u16>,
	/// Claude % (prefers weekly `7d`, falls back to `5h`/any).
	pub cld_pct:  Option<u16>,
	/// Codex % (prefers weekly `7d`, falls back to `5h`/any).
	pub cdx_pct:  Option<u16>,
	/// Antigravity % (prefers weekly `7d`, falls back to `5h`/any).
	pub agy_pct:  Option<u16>,
}

/// One snapshot of the HUD ready for Even G2 Astra v3 and dev `/widget`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Dashboard {
	/// Left column pages (Page 1: compact summary; Page 2+: detailed AI Limits).
	pub left_pages:   Vec<Vec<String>>,
	/// All compact AI Limits rows (unpaginated).
	pub limits:       Vec<String>,
	/// Compact right-column rows (active Tern sessions, top 3 AyuGram chats, delivery).
	pub right_lines:  Vec<String>,
	/// Structured `/widget` title (`Tern · Wk 64%`).
	pub widget_title: String,
	/// Structured `/widget` summary line 1 (`OMP 2 · AGY 3 · 1 ждёт`).
	pub summary:      String,
	/// Structured `/widget` summary line 2 (top AyuGram chats + courier tag).
	pub detail:       String,
	/// Complete 14-key Astra v3 dev `/widget` summary.
	pub widget:       WidgetSummary,
	/// Structured HUD payload for the 576×288 Even G2 plugin.
	pub hud:          HudData,
}

impl Dashboard {
	pub(super) fn pages(&self) -> usize {
		if !self.left_pages.is_empty() {
			return self.left_pages.len();
		}
		self.limits.len().div_ceil(LIMITS_PER_PAGE).max(1)
	}

	pub(super) fn page_lines(&self, page: usize) -> (Vec<String>, usize, usize) {
		let pages = self.pages();
		let clamped = page.min(pages - 1);
		if let Some(lines) = self.left_pages.get(clamped) {
			return (lines.clone(), clamped + 1, pages);
		}
		let slice: Vec<String> = self
			.limits
			.iter()
			.skip(clamped * LIMITS_PER_PAGE)
			.take(LIMITS_PER_PAGE)
			.cloned()
			.collect();
		(slice, clamped + 1, pages)
	}
}

/// Finds the active `ai-limits/limits` widget, preferring the active host and
/// falling back to any connected host that publishes it, without cloning.
fn find_limits_widget(app: &Tern) -> Option<(HostId, &HostWidget)> {
	let current = app.session.current_host();
	if let Some(widget) = app
		.session
		.host(current)
		.and_then(|h| {
			h.plugins
				.widgets
				.iter()
				.find(|w| w.plugin == "ai-limits" && w.id == "limits")
		})
	{
		return Some((current, widget));
	}
	for host in app.session.hosts() {
		if !matches!(host.link.state, HostState::Connected) {
			continue;
		}
		if let Some(widget) = host
			.plugins
			.widgets
			.iter()
			.find(|w| w.plugin == "ai-limits" && w.id == "limits")
		{
			return Some((host.id, widget));
		}
	}
	None
}

/// Triggers a live refresh of the `ai-limits` host widget when available.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn refresh_limits(app: &Tern) -> bool {
	let Some((host, widget)) = find_limits_widget(app) else {
		return false;
	};
	let action = widget
		.view
		.as_ref()
		.and_then(|view| {
			view.card.iter().find_map(|row| {
				row.actions.iter().find_map(|btn| {
					let id_l = btn.id.to_ascii_lowercase();
					let lbl_l = btn.label.to_lowercase();
					if id_l.contains("refresh")
						|| id_l.contains("reload")
						|| id_l.contains("sync")
						|| lbl_l.contains("обнов")
						|| lbl_l.contains("refresh")
					{
						Some(WidgetAction {
							widget: widget.id.clone(),
							row:    row.id.clone().unwrap_or_default(),
							act:    btn.id.clone(),
						})
					} else {
						None
					}
				})
			})
		})
		.unwrap_or_else(|| WidgetAction {
			widget: widget.id.clone(),
			row:    String::new(),
			act:    String::from("refresh"),
		});
	app.session.widget_action(host, "ai-limits", action);
	true
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AgentKind {
	Omp,
	Agy,
	Other,
}

fn classify_agent_pane(pane: &Pane) -> Option<AgentKind> {
	if pane.is_carly() || is_peer_agent_pane(pane) {
		return None;
	}
	let from_kind = |kind: &str| match kind {
		"omp" => AgentKind::Omp,
		"agy" => AgentKind::Agy,
		_ => AgentKind::Other,
	};
	// 1. Live TSP surface app (`hello` app: "agy" / "omp" / ...), including
	//    `agents.auto_acp` launching `tern-acpchat` inside a login shell.
	if let Some(app) = pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().app())
		.and_then(normalize_agent_kind)
	{
		return Some(from_kind(&app));
	}
	// 2. OSC 1337 chat session handle (`omp` or `tern acp <agent>:<id>`).
	if let Some(handle) = pane.session_handle() {
		return Some(match handle {
			SessionHandle::Omp(_) => AgentKind::Omp,
			SessionHandle::Acp(session) => session
				.split_once(':')
				.and_then(|(agent, _)| normalize_agent_kind(agent))
				.map(|k| from_kind(&k))
				.unwrap_or(AgentKind::Other),
		});
	}
	// 3. OSC 7501 status report app.
	if let Some(app) = pane.status_app().and_then(normalize_agent_kind) {
		return Some(from_kind(&app));
	}
	// 4. Running command line (OSC 133;C: `agy`, `tern acp agy`, `omp`, ...).
	if let Some(kind) = pane
		.commands
		.running
		.as_ref()
		.and_then(|r| agent_kind_from_command(&r.line))
	{
		return Some(from_kind(&kind));
	}
	// 5. Explicit agent block command (`pane.agent.command`).
	if let Some(cmd) = pane.agent.command.as_deref() {
		if let Some(kind) = agent_kind_from_command(cmd) {
			return Some(from_kind(&kind));
		}
		let lower = cmd.to_ascii_lowercase();
		if lower.contains("omp") {
			return Some(AgentKind::Omp);
		}
		if lower.contains("agy") || lower.contains("antigravity") {
			return Some(AgentKind::Agy);
		}
		return Some(AgentKind::Other);
	}
	// 6. Live omp surface or hibernated/listed omp session.
	if pane.shows_omp()
		|| pane.agent.listed_omp_session.is_some()
		|| pane
			.hibernate_meta
			.as_ref()
			.is_some_and(|m| m.omp_session_file.is_some())
	{
		return Some(AgentKind::Omp);
	}
	// 7. Program catalog (catches title-based or OSC-based agents).
	match Program::of(pane) {
		Program::Omp => return Some(AgentKind::Omp),
		Program::Antigravity => return Some(AgentKind::Agy),
		Program::Claude
		| Program::Codex
		| Program::Hermes
		| Program::Gemini
		| Program::Copilot
		| Program::CursorAgent
		| Program::Opencode
		| Program::Agent => return Some(AgentKind::Other),
		_ => {},
	}
	// 8. Generic agent fallback.
	if pane.is_agent() {
		let title_l = pane.title.to_ascii_lowercase();
		if title_l.contains("omp") {
			return Some(AgentKind::Omp);
		}
		if title_l.contains("agy") || title_l.contains("antigravity") {
			return Some(AgentKind::Agy);
		}
		return Some(AgentKind::Other);
	}
	None
}

/// Formats relative elapsed time in compact Russian: `сейчас`, `2м`, `1ч`, `3д`.
pub(super) fn relative_age(time_ms: u64, now_ms: u64) -> String {
	if time_ms == 0 || time_ms >= now_ms {
		return String::from("сейчас");
	}
	let secs = (now_ms - time_ms) / 1000;
	if secs < 60 {
		String::from("сейчас")
	} else if secs < 3600 {
		format!("{}м", secs / 60)
	} else if secs < 86_400 {
		format!("{}ч", secs / 3600)
	} else {
		format!("{}д", secs / 86_400)
	}
}

/// Formats epoch milliseconds as local `HH:MM`.
pub(super) fn format_hhmm(time_ms: u64) -> String {
	let Ok(ts) = Timestamp::from_millisecond(i64::try_from(time_ms).unwrap_or(0)) else {
		return String::from("--:--");
	};
	let z = ts.to_zoned(TimeZone::system());
	format!("{:02}:{:02}", z.hour(), z.minute())
}

fn format_local_date_clock(now_ms: u64) -> (String, String) {
	let Ok(ts) = Timestamp::from_millisecond(i64::try_from(now_ms).unwrap_or(0)) else {
		return (String::from("—"), String::from("--:--"));
	};
	let z = ts.to_zoned(TimeZone::system());
	let wd = match z.weekday() {
		jiff::civil::Weekday::Monday => "ПН",
		jiff::civil::Weekday::Tuesday => "ВТ",
		jiff::civil::Weekday::Wednesday => "СР",
		jiff::civil::Weekday::Thursday => "ЧТ",
		jiff::civil::Weekday::Friday => "ПТ",
		jiff::civil::Weekday::Saturday => "СБ",
		jiff::civil::Weekday::Sunday => "ВС",
	};
	let mon = match z.month() {
		1 => "ЯНВ",
		2 => "ФЕВ",
		3 => "МАР",
		4 => "АПР",
		5 => "МАЙ",
		6 => "ИЮН",
		7 => "ИЮЛ",
		8 => "АВГ",
		9 => "СЕН",
		10 => "ОКТ",
		11 => "НОЯ",
		12 => "ДЕК",
		_ => "—",
	};
	(format!("{wd} {} {mon}", z.day()), format!("{:02}:{:02}", z.hour(), z.minute()))
}

struct GroupedChat {
	id:      String,
	title:   String,
	count:   usize,
	time_ms: u64,
	preview: String,
}

fn notice_preview(notice: &TelegramNotice) -> String {
	let direct = collapse_spaces(notice.preview.trim());
	if !direct.is_empty() {
		return direct;
	}
	notice
		.messages
		.last()
		.map(|m| collapse_spaces(m.text.trim()))
		.unwrap_or_default()
}

fn group_ayugram_chats(notices: &[TelegramNotice]) -> Vec<GroupedChat> {
	let mut grouped: Vec<GroupedChat> = Vec::new();
	for notice in notices {
		if notice.normalized_app() != "ayugram" {
			continue;
		}
		let title = notice.chat_title();
		let key = title.to_lowercase();
		let preview = notice_preview(notice);
		if let Some(existing) = grouped.iter_mut().find(|g| g.title.to_lowercase() == key) {
			existing.count = existing.count.saturating_add(notice.message_count());
			if notice.time_ms >= existing.time_ms {
				existing.time_ms = notice.time_ms;
				existing.id.clone_from(&notice.id);
				if !preview.is_empty() {
					existing.preview = preview;
				}
			} else if existing.preview.is_empty() && !preview.is_empty() {
				existing.preview = preview;
			}
		} else {
			grouped.push(GroupedChat {
				id:      notice.id.clone(),
				title:   title.to_owned(),
				count:   notice.message_count(),
				time_ms: notice.time_ms,
				preview,
			});
		}
	}
	grouped.sort_by(|a, b| b.time_ms.cmp(&a.time_ms));
	grouped
}

fn active_delivery<'a>(notices: &'a [TelegramNotice]) -> Option<&'a TelegramNotice> {
	notices
		.iter()
		.filter(|n| matches!(n.normalized_app(), "ozon" | "yandex"))
		.max_by_key(|n| n.time_ms)
}

fn format_chat_row(title: &str, count: usize, age: &str, max_chars: usize) -> String {
	let suffix = format!(" ({count}) · {age}");
	let avail = max_chars.saturating_sub(suffix.chars().count()).max(4);
	format!("{}{suffix}", clamp(title, avail))
}

fn format_delivery_row(notice: &TelegramNotice, max_chars: usize) -> String {
	let prefix = match notice.normalized_app() {
		"ozon" => "OZON: ",
		"yandex" => "YANDEX: ",
		_ => "",
	};
	let body = if !notice.preview.trim().is_empty() {
		notice.preview.trim()
	} else {
		notice.chat_title()
	};
	let avail = max_chars.saturating_sub(prefix.chars().count()).max(4);
	format!("{prefix}{}", clamp(&collapse_spaces(body), avail))
}

fn short_delivery_tag(notice: &TelegramNotice) -> &'static str {
	match notice.normalized_app() {
		"ozon" => "Ozon курьер",
		"yandex" => "Yandex курьер",
		_ => "Доставка",
	}
}

/// Collects the HUD snapshot for Even G2 and `/widget` (tracking session turn
/// timestamps across `Working <-> Blocked`).
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn collect_hud(
	app: &Tern,
	waiting: usize,
	notices: &[TelegramNotice],
	battery: Option<u8>,
	online: bool,
	now_ms: u64,
	tracker: &mut SessionTracker,
) -> Dashboard {
	let limits_snap = find_limits_widget(app)
		.and_then(|(_, w)| w.view.as_ref())
		.map(parse_limits_snapshot)
		.unwrap_or_default();
	collect_hud_with_limits(app, limits_snap, waiting, notices, battery, online, now_ms, tracker)
}

fn safe_activity_label(pane: &Pane, status: &str, pct: Option<u8>) -> String {
	if let Some(detail) = pane
		.status()
		.and_then(|r| r.msg.as_deref().or(r.title.as_deref()))
		.map(|s| clamp(&strip_tofu(s), 28))
		.filter(|s| !s.is_empty())
	{
		return detail;
	}
	match status {
		"waiting" => String::from("Ждёт ответа"),
		"blocked" => String::from("Требует внимания"),
		_ => match pct {
			Some(p) => format!("В работе · {p}%"),
			None => String::from("В работе"),
		},
	}
}

fn collect_hud_with_limits(
	app: &Tern,
	limits_snap: LimitsSnapshot,
	waiting: usize,
	notices: &[TelegramNotice],
	battery: Option<u8>,
	online: bool,
	now_ms: u64,
	tracker: &mut SessionTracker,
) -> Dashboard {
	let (date_str, clock_str) = format_local_date_clock(now_ms);

	let mut seen_panes = HashSet::new();
	let mut active_session_ids = HashSet::new();
	let mut omp_count = 0usize;
	let mut agy_count = 0usize;
	// (status_rank, state_since, HudSession, pct)
	let mut ranked_sessions: Vec<(u8, u64, HudSession, Option<u8>)> = Vec::new();
	for tab in &app.session.tabs {
		for id in tab.root.leaves() {
			if !seen_panes.insert(id) {
				continue;
			}
			let Some(pane) = app.session.pane(id) else {
				continue;
			};
			let origin = pane_origin(pane);
			if origin == PaneOrigin::AgentSpawned {
				continue;
			}
			if let Some(row) = &pane.agent.snapshot {
				match row.harness.as_str() {
					"OMP" => omp_count += 1,
					"AGY" => agy_count += 1,
					_ => {},
				}
				let (rank, badge) = match row.status.as_str() {
					"waiting" => (0, "ЖДЁТ"),
					"blocked" => (1, "БЛОК"),
					"working" => (2, "РАБОТА"),
					_ => continue,
				};
				let title = clamp(&strip_tofu(&row.title), 22);
				ranked_sessions.push((rank, row.state_since, HudSession {
					id: format!("{id}:{}", row.instance),
					harness: row.harness.clone(), name: title.clone(), title,
					status: row.status.clone(), state: badge.into(), activity: row.activity.clone(),
					turn_started_at: row.turn_started_at, state_since: row.state_since,
					origin: row.origin.clone(), urgent: rank <= 1,
				}, None));
				continue;
			}
			// Standalone terminals and older hosts have no session snapshot.
			let kind = classify_agent_pane(pane);
			match kind {
				Some(AgentKind::Omp) => omp_count += 1,
				Some(AgentKind::Agy) => agy_count += 1,
				_ => {},
			}
			let progress = pane.progress();
			let needs_item = app
				.needs
				.model
				.item(Key::Waits(id))
				.filter(|i| i.answered.is_none());
			let has_waiting_prompt = needs_item
				.is_some_and(|i| i.prompt.is_some())
				|| matches!(
					pane.status().and_then(|r| r.blocker),
					Some(stencil_term::status::Blocker::Question | stencil_term::status::Blocker::Permission)
				)
				|| app
					.session
					.inbox
					.entries()
					.iter()
					.any(|e| e.pane == id && e.alert == crate::session::Alert::Waiting);
			let is_blocked = pane.state() == Some(State::Blocked)
				|| matches!(progress, Some((ProgressState::Error, _)));
			let is_working = pane.state() == Some(State::Working)
				|| pane.carly_working()
				|| matches!(progress, Some((ProgressState::Set | ProgressState::Indeterminate, _)));
			let (status, rank, badge) = if has_waiting_prompt {
				("waiting", 0u8, String::from("ЖДЁТ"))
			} else if is_blocked {
				("blocked", 1u8, String::from("БЛОК"))
			} else if is_working {
				let b = match progress {
					Some((ProgressState::Set, pct)) => format!("{}%", pct.min(100)),
					_ => String::from("РАБОТА"),
				};
				("working", 2u8, b)
			} else {
				continue;
			};
			active_session_ids.insert(id);
			let (turn_started_at, state_since) = tracker.observe(id, status, now_ms);
			let harness = match kind {
				Some(AgentKind::Omp) => "OMP",
				Some(AgentKind::Agy) => "AGY",
				_ => "TERN",
			};
			let raw_title = inbox::label(&app.session, id).unwrap_or_else(|| format!("P{id}"));
			let clean_title = clamp(&strip_tofu(&raw_title), 22);
			let pct = match progress {
				Some((ProgressState::Set, pct)) => Some(pct.min(100)),
				_ => None,
			};
			let activity = needs_item
				.map(|i| clamp(&strip_tofu(&i.title), 28))
				.filter(|s| !s.is_empty())
				.unwrap_or_else(|| safe_activity_label(pane, status, pct));
			let session = HudSession {
				id: id.to_string(),
				harness: harness.to_owned(),
				title: clean_title.clone(),
				name: clean_title,
				status: status.to_owned(),
				state: badge,
				activity,
				turn_started_at,
				state_since,
				origin: origin.as_str().to_owned(),
				urgent: rank <= 1,
			};
			ranked_sessions.push((rank, state_since, session, pct));
		}
	}
	tracker.retain_active(&active_session_ids);
	// Rank strictly: ЖДЁТ (0) → БЛОК (1) → РАБОТА (2), oldest waiting first.
	ranked_sessions.sort_by_key(|(rank, state_since, ..)| (*rank, *state_since));

	let rtt_ms = app
		.session
		.host_rtt(app.session.current_host())
		.or_else(|| {
			app.session
				.hosts()
				.iter()
				.filter(|h| matches!(h.link.state, HostState::Connected))
				.find_map(|h| app.session.host_rtt(h.id))
		})
		.map(|d| d.as_millis());

	let grouped_chats = group_ayugram_chats(notices);
	let delivery = active_delivery(notices);
	let tg_unread: usize = grouped_chats.iter().map(|c| c.count).sum();
	let delivery_unread: usize = notices
		.iter()
		.filter(|n| matches!(n.normalized_app(), "ozon" | "yandex"))
		.map(TelegramNotice::message_count)
		.sum();
	let unread_total = tg_unread.saturating_add(delivery_unread);

	// ── Left column (Page 1: compact summary without USDT/RUB) ──
	let row1 = match battery {
		Some(pct) => format!("{date_str} · {pct}%"),
		None => date_str.clone(),
	};
	let week_str = limits_snap
		.week_pct
		.map(|p| format!("{p}%"))
		.unwrap_or_else(|| String::from("—"));

	let breakdown = match (limits_snap.cdx_pct, limits_snap.agy_pct, limits_snap.cld_pct) {
		(Some(x), Some(a), _) => Some(format!("CDX {x}% · AGY {a}%")),
		(Some(x), None, Some(c)) => Some(format!("CLD {c}% · CDX {x}%")),
		(None, Some(a), Some(c)) => Some(format!("CLD {c}% · AGY {a}%")),
		(Some(x), None, None) => Some(format!("CDX {x}%")),
		(None, Some(a), None) => Some(format!("AGY {a}%")),
		(None, None, Some(c)) => Some(format!("CLD {c}%")),
		(None, None, None) => None,
	};

	let (row2, row3) = match &breakdown {
		Some(compact) => (format!("{clock_str} · WEEK {week_str}"), compact.clone()),
		None => (clock_str.clone(), format!("WEEK {week_str}")),
	};

	let row4 = if waiting > 0 {
		format!("OMP {omp_count} · AGY {agy_count} · {waiting}W")
	} else {
		format!("OMP {omp_count} · AGY {agy_count}")
	};

	let conn = if !online {
		String::from("OFFLINE")
	} else if let Some(ms) = rtt_ms {
		format!("OK {}", rtt_bucket(ms))
	} else {
		String::from("OK LIVE")
	};
	let row5 = if tg_unread > 0 {
		format!("{conn} · TG: {tg_unread}")
	} else {
		conn.clone()
	};

	let page1 = vec![
		clamp(&row1, LEFT_WIDTH),
		clamp(&row2, LEFT_WIDTH),
		clamp(&row3, LEFT_WIDTH),
		clamp(&row4, LEFT_WIDTH),
		clamp(&row5, LEFT_WIDTH),
	];

	let mut left_pages = vec![page1];
	for chunk in limits_snap.rows.chunks(LIMITS_PER_PAGE) {
		if !chunk.is_empty() {
			left_pages.push(chunk.iter().map(|s| clamp(s, LEFT_WIDTH)).collect());
		}
	}

	// ── Right column (up to 6 compact rows for w=314) ───────────────────────────
	let mut right_lines = Vec::with_capacity(6);
	let delivery_slot = usize::from(delivery.is_some());
	let chat_slots = grouped_chats.len().min(3);
	let session_budget = 6usize
		.saturating_sub(delivery_slot)
		.saturating_sub(chat_slots);
	let session_slots = if chat_slots > 0 || delivery_slot > 0 {
		session_budget.min(2).max(1)
	} else {
		session_budget.min(4).max(1)
	};

	if ranked_sessions.is_empty() {
		let idle = if waiting > 0 {
			format!("● TERN · ЖДУТ {waiting}")
		} else if online {
			String::from("TERN: IDLE")
		} else {
			String::from("TERN: OFFLINE")
		};
		right_lines.push(clamp(&idle, RIGHT_WIDTH));
	} else {
		for (_, _, sess, pct) in ranked_sessions.iter().take(session_slots) {
			let row = if sess.status == "waiting" {
				let prefix = format!("● {} ", sess.harness);
				let suffix = " · ЖДЁТ";
				let avail = RIGHT_WIDTH
					.saturating_sub(prefix.chars().count() + suffix.chars().count())
					.max(4);
				format!("{prefix}{}{suffix}", clamp(&sess.title, avail))
			} else if sess.status == "blocked" {
				let prefix = format!("● {} ", sess.harness);
				let suffix = " · БЛОК";
				let avail = RIGHT_WIDTH
					.saturating_sub(prefix.chars().count() + suffix.chars().count())
					.max(4);
				format!("{prefix}{}{suffix}", clamp(&sess.title, avail))
			} else if let Some(p) = pct {
				let prefix = format!("● {} ", sess.harness);
				let suffix = format!(" {p}%");
				let avail = RIGHT_WIDTH
					.saturating_sub(prefix.chars().count() + suffix.chars().count())
					.max(4);
				format!("{prefix}{}{suffix}", clamp(&sess.title, avail))
			} else {
				let prefix = format!("● {} ", sess.harness);
				let avail = RIGHT_WIDTH.saturating_sub(prefix.chars().count()).max(4);
				format!("{prefix}{}", clamp(&sess.title, avail))
			};
			right_lines.push(clamp(&row, RIGHT_WIDTH));
		}
	}

	let max_chats = 6usize
		.saturating_sub(right_lines.len())
		.saturating_sub(delivery_slot)
		.min(3);
	for chat in grouped_chats.iter().take(max_chats) {
		let age = relative_age(chat.time_ms, now_ms);
		right_lines.push(format_chat_row(&chat.title, chat.count, &age, RIGHT_WIDTH));
	}

	if let Some(del) = delivery
		&& right_lines.len() < 6
	{
		right_lines.push(format_delivery_row(del, RIGHT_WIDTH));
	}

	// ── Even Hub Home Widget (`/widget`, 14 Astra v3 keys + legacy fields) ───────
	let mut title_parts = vec![String::from("Tern")];
	if let Some(wk) = limits_snap.week_pct {
		title_parts.push(format!("Wk {wk}%"));
	}
	if !online && title_parts.len() == 1 {
		title_parts.push(String::from("Офлайн"));
	}
	let widget_title = title_parts.join(" · ");

	let mut summary_parts = vec![format!("OMP {omp_count} · AGY {agy_count}")];
	if waiting > 0 {
		let word = if waiting == 1 { "ждёт" } else { "ждут" };
		summary_parts.push(format!("{waiting} {word}"));
	} else if let Some(del) = delivery {
		summary_parts.push(short_delivery_tag(del).to_owned());
	} else if !online {
		summary_parts.push(String::from("Офлайн"));
	}
	let summary = summary_parts.join(" · ");

	let mut detail_parts = Vec::new();
	for chat in grouped_chats.iter().take(2) {
		let age = relative_age(chat.time_ms, now_ms);
		detail_parts.push(format!("{} ({}) {age}", clamp(&chat.title, 12), chat.count));
	}
	if let Some(del) = delivery {
		detail_parts.push(short_delivery_tag(del).to_owned());
	}
	if detail_parts.is_empty() {
		if let Some(x) = limits_snap.cdx_pct {
			detail_parts.push(format!("CDX {x}%"));
		}
		if let Some(a) = limits_snap.agy_pct {
			detail_parts.push(format!("AGY {a}%"));
		}
		detail_parts.push(format!("TAB {}", app.session.tabs.len()));
		if tg_unread > 0 {
			detail_parts.push(format!("TG: {tg_unread}"));
		}
	}
	let detail = detail_parts.join(" · ");

	let hud_sessions: Vec<HudSession> = ranked_sessions
		.into_iter()
		.take(6)
		.map(|(_, _, sess, _)| sess)
		.collect();

	let cdx_label = limits_snap
		.cdx_pct
		.map(|p| format!("{p}%"))
		.unwrap_or_else(|| String::from("--"));
	let agy_label = limits_snap
		.agy_pct
		.map(|p| format!("{p}%"))
		.unwrap_or_else(|| String::from("--"));
	let widget_quota = format!("CDX {cdx_label}\nAGY {agy_label}");
	let top_session = hud_sessions.first();
	let widget_tern_header = match top_session {
		Some(s) if s.status == "waiting" => String::from("Tern · ЖДЁТ"),
		Some(s) if s.status == "blocked" => String::from("Tern · БЛОК"),
		Some(_) => String::from("Tern · РАБОТА"),
		None if online => String::from("Tern"),
		None => String::from("Tern · Офлайн"),
	};
	let format_agent_row = |s: &HudSession| -> String {
		let dur = relative_age(s.state_since, now_ms);
		clamp(&format!("{} · {} · {dur}", s.harness, s.title), 28)
	};
	let learn_idle = if top_session.is_none() && waiting == 0 {
		crate::learn::g2_session::cached_idle_summary(now_ms as i64)
	} else {
		None
	};
	let widget_focus =
		resolve_widget_focus(top_session, waiting, online, now_ms, learn_idle.as_ref());
	let widget_agent1 = top_session
		.map(format_agent_row)
		.unwrap_or_else(|| String::from("Нет активных задач"));
	let widget_agent2 = hud_sessions
		.get(1)
		.map(format_agent_row)
		.unwrap_or_default();

	let mut notice_rows: Vec<String> = Vec::with_capacity(3);
	if let Some(del) = delivery {
		notice_rows.push(format_delivery_row(del, 28));
	}
	for chat in grouped_chats.iter().take(3) {
		if notice_rows.len() >= 3 {
			break;
		}
		let age = relative_age(chat.time_ms, now_ms);
		notice_rows.push(format_chat_row(&chat.title, chat.count, &age, 28));
	}
	let widget_phone_header = if unread_total > 0 {
		format!("Телефон · {unread_total}")
	} else {
		String::from("Телефон")
	};
	let widget_notice = if let Some(first) = notice_rows.first() {
		let second = notice_rows
			.get(1)
			.cloned()
			.unwrap_or_else(|| String::from("AyuGram · Ozon · Go"));
		format!("{first}\n{second}")
	} else {
		String::from("Шторка чиста\nAyuGram · Ozon · Go")
	};
	let widget = WidgetSummary {
		title:        widget_title.clone(),
		summary:      summary.clone(),
		detail:       detail.clone(),
		terminal:     String::new(),
		message:      String::new(),
		week:         week_str,
		bars:         String::new(),
		focus:        widget_focus,
		notice:       widget_notice,
		quota:        widget_quota,
		tern_header:  widget_tern_header,
		agent1:       widget_agent1,
		agent2:       widget_agent2,
		phone_header: widget_phone_header,
		notice1:      notice_rows
			.first()
			.cloned()
			.unwrap_or_else(|| String::from("Шторка чиста")),
		notice2:      notice_rows.get(1).cloned().unwrap_or_default(),
		notice3:      notice_rows.get(2).cloned().unwrap_or_default(),
	};

	let hud_chats: Vec<HudChat> = grouped_chats
		.iter()
		.take(3)
		.map(|chat| HudChat {
			id:      chat.id.clone(),
			name:    clamp(&chat.title, 22),
			count:   chat.count,
			age:     relative_age(chat.time_ms, now_ms),
			preview: clamp(&chat.preview, 42),
		})
		.collect();

	let hud_delivery = delivery.map(|del| {
		let app = match del.normalized_app() {
			"ozon" => String::from("OZON ДОСТАВКА"),
			"yandex" => String::from("ЯНДЕКС GO"),
			other => other.to_uppercase(),
		};
		let body = notice_preview(del);
		let text = if body.is_empty() {
			del.chat_title().to_owned()
		} else {
			body
		};
		HudDelivery { app, text: clamp(&text, 40) }
	});

	let hud = HudData {
		kind:          String::from("dashboard"),
		date:          date_str,
		time:          clock_str,
		battery,
		unread_total,
		week_pct:      limits_snap.week_pct.map(|p| p.min(100) as u8),
		limits_sub:    breakdown.unwrap_or_default(),
		omp_count,
		agy_count,
		waiting_count: waiting,
		rtt:           conn,
		online,
		sessions:      hud_sessions,
		chats:         hud_chats,
		selected_chat: 0,
		delivery:      hud_delivery,
		tree:          None,
		thread:        None,
		voice:         None,
	};

	Dashboard {
		left_pages,
		limits: limits_snap.rows,
		right_lines,
		widget_title,
		summary,
		detail,
		widget,
		hud,
	}
}

/// Quantizes host RTT into coarse buckets so 1 ms jitter does not churn
/// lens revisions.
fn rtt_bucket(ms: u128) -> &'static str {
	match ms {
		0..50 => "<50ms",
		50..100 => "50ms",
		100..200 => "100ms",
		_ => "200ms+",
	}
}

/// Parses `ai-limits` [`WidgetView`] into structured weekly/provider/Rapira
/// metrics plus compact single-line rows.
pub(super) fn parse_limits_snapshot(view: &WidgetView) -> LimitsSnapshot {
	let mut snap = LimitsSnapshot::default();
	let mut provider = String::new();
	let mut max_week: Option<u16> = None;
	let mut max_any: Option<u16> = None;
	let mut cld_week: Option<u16> = None;
	let mut cld_any: Option<u16> = None;
	let mut cdx_week: Option<u16> = None;
	let mut cdx_any: Option<u16> = None;
	let mut agy_week: Option<u16> = None;
	let mut agy_any: Option<u16> = None;

	for row in &view.card {
		if row.heading {
			provider = short_provider(&row.text);
			continue;
		}
		if row.tabs || (!row.actions.is_empty() && row.meter.is_none() && row.text.trim().is_empty()) {
			continue;
		}

		// USDT/RUB is intentionally omitted from Even G2 surfaces (owner invariant).
		let is_usdt = row.id.as_deref() == Some("usdt-rub")
			|| row
				.label
				.as_deref()
				.is_some_and(|l| l.trim().eq_ignore_ascii_case("usdt/rub"))
			|| row.text.to_ascii_lowercase().contains("usdt");
		if is_usdt {
			continue;
		}

		let metric = extract_metric(&row.text, row.meter);
		if metric.is_empty() {
			continue;
		}
		let (id_prov, id_win) = row
			.id
			.as_deref()
			.map(parse_row_id)
			.unwrap_or((None, None));
		let window = id_win.unwrap_or_else(|| {
			row.label
				.as_deref()
				.map(short_window)
				.unwrap_or_default()
		});
		let tag = id_prov.unwrap_or_else(|| {
			if provider.is_empty() {
				short_provider(row.label.as_deref().unwrap_or("AI"))
			} else {
				provider.clone()
			}
		});

		let is_balance = row
			.id
			.as_deref()
			.is_some_and(|id| id.starts_with("balance:"))
			|| matches!(tag.as_str(), "DEEPSEEK" | "VAST" | "БАЛАНСЫ");
		if !is_balance
			&& let Some(pct) = extract_pct(&row.text, row.meter)
		{
			max_any = Some(max_any.map_or(pct, |cur| cur.max(pct)));
			let is_week = window == "7d";
			if is_week {
				max_week = Some(max_week.map_or(pct, |cur| cur.max(pct)));
			}
			match tag.as_str() {
				"CLAUDE" => {
					cld_any = Some(cld_any.map_or(pct, |cur| cur.max(pct)));
					if is_week {
						cld_week = Some(cld_week.map_or(pct, |cur| cur.max(pct)));
					}
				},
				"CODEX" => {
					cdx_any = Some(cdx_any.map_or(pct, |cur| cur.max(pct)));
					if is_week {
						cdx_week = Some(cdx_week.map_or(pct, |cur| cur.max(pct)));
					}
				},
				"AGY" => {
					agy_any = Some(agy_any.map_or(pct, |cur| cur.max(pct)));
					if is_week {
						agy_week = Some(agy_week.map_or(pct, |cur| cur.max(pct)));
					}
				},
				_ => {},
			}
		}

		let line = if !window.is_empty() && window != tag {
			format!("{tag:<8} {metric} {window}")
		} else {
			format!("{tag:<8} {metric}")
		};
		let compact = clamp(line.trim(), LIMIT_ROW_WIDTH);
		if !compact.is_empty() && !snap.rows.contains(&compact) {
			snap.rows.push(compact);
		}
	}

	if snap.rows.is_empty() {
		let fallback = view.text.trim();
		if !fallback.is_empty() {
			for part in fallback.split(['·', ',', '\n']) {
				let clean = clamp(part.trim(), LIMIT_ROW_WIDTH);
				if !clean.is_empty() {
					snap.rows.push(clean);
				}
			}
		}
	}
	if snap.rows.is_empty() {
		snap.rows.push(String::from("LIMITS  —"));
	}

	snap.week_pct = max_week.or(max_any);
	snap.cld_pct = cld_week.or(cld_any);
	snap.cdx_pct = cdx_week.or(cdx_any);
	snap.agy_pct = agy_week.or(agy_any);
	snap
}

/// Parses `ai-limits` [`WidgetView`] into compact single-line rows like
/// `CLAUDE   72% 5h`, `CODEX    41% 7d`, `DEEPSEEK $14.20`.
#[allow(dead_code)]
pub(super) fn parse_limits(view: &WidgetView) -> Vec<String> {
	parse_limits_snapshot(view).rows
}

fn parse_row_id(id: &str) -> (Option<String>, Option<String>) {
	let Some((prefix, rest)) = id.split_once(':') else {
		return (None, None);
	};
	let base_prov = prefix.split('-').next().unwrap_or(prefix);
	let prov = match prefix {
		p if p.starts_with("anthropic") => Some(String::from("CLAUDE")),
		p if p.starts_with("openai-codex") || p.starts_with("codex") => Some(String::from("CODEX")),
		p if p.starts_with("antigravity") => Some(String::from("AGY")),
		p if p.starts_with("zai") => Some(String::from("Z.AI")),
		"balance" => Some(short_provider(rest)),
		_ => match base_prov {
			"deepseek" => Some(String::from("DEEPSEEK")),
			"gemini" => Some(String::from("GEMINI")),
			_ => None,
		},
	};
	if prefix == "balance" {
		return (prov, Some(String::new()));
	}
	let win_base = rest.split('-').next().unwrap_or(rest).to_ascii_lowercase();
	let win = match win_base.as_str() {
		"7d" | "week" | "weekly" => Some(String::from("7d")),
		"5h" => Some(String::from("5h")),
		"1h" => Some(String::from("1h")),
		"1d" | "24h" | "day" => Some(String::from("1d")),
		"30d" | "month" => Some(String::from("30d")),
		_ => None,
	};
	(prov, win)
}

fn short_provider(raw: &str) -> String {
	let trimmed = raw.trim();
	let lower = trimmed.to_lowercase();
	if lower.contains("claude") || lower.contains("anthropic") {
		return String::from("CLAUDE");
	}
	if lower.contains("codex") || lower.contains("openai") || lower.contains("chatgpt") {
		return String::from("CODEX");
	}
	if lower.contains("antigravity") || lower == "agy" {
		return String::from("AGY");
	}
	if lower.contains("deepseek") {
		return String::from("DEEPSEEK");
	}
	if lower.contains("vast") {
		return String::from("VAST");
	}
	if lower.contains("gemini") || lower.contains("google") {
		return String::from("GEMINI");
	}
	if lower.contains("openrouter") {
		return String::from("ROUTER");
	}
	if lower.contains("cursor") {
		return String::from("CURSOR");
	}
	if lower.contains("copilot") {
		return String::from("COPILOT");
	}
	let first = trimmed.split_whitespace().next().unwrap_or("AI");
	first.chars().take(8).collect::<String>().to_uppercase()
}

fn short_window(raw: &str) -> String {
	let trimmed = raw.trim();
	let lower = trimmed.to_lowercase();
	if lower.contains("5h")
		|| lower.contains("5 h")
		|| lower.contains("5 час")
		|| lower.contains("session")
	{
		return String::from("5h");
	}
	if lower.contains("1h") || lower.contains("1 h") || lower.contains("1 час") {
		return String::from("1h");
	}
	if lower.contains("7d")
		|| lower.contains("7 d")
		|| lower.contains("week")
		|| lower.contains("недел")
	{
		return String::from("7d");
	}
	if lower.contains("24h")
		|| lower.contains("day")
		|| lower.contains("today")
		|| lower.contains("день")
		|| lower.contains("сут")
	{
		return String::from("1d");
	}
	if lower.contains("month") || lower.contains("30d") || lower.contains("месяц") {
		return String::from("30d");
	}
	if lower.contains("bal") || lower.contains("credit") || lower.contains("баланс") {
		return String::new();
	}
	trimmed.chars().take(4).collect()
}

fn extract_pct(text: &str, meter: Option<f32>) -> Option<u16> {
	let primary = text.split(['·', '|', '(']).next().unwrap_or("").trim();
	if let Some(before_pct) = primary.strip_suffix('%') {
		let digits = before_pct.trim().trim_start_matches('>');
		if let Ok(val) = digits.parse::<u16>() {
			return Some(val);
		}
	}
	if let Some(m) = meter
		&& m.is_finite()
	{
		return Some((m.clamp(0.0, 1.0) * 100.0).round() as u16);
	}
	None
}

fn extract_metric(text: &str, meter: Option<f32>) -> String {
	let primary = text
		.split(['·', '|', '('])
		.next()
		.unwrap_or("")
		.trim();
	if !primary.is_empty()
		&& primary
			.chars()
			.any(|c| c.is_ascii_digit() || matches!(c, '%' | '$' | '€' | '₽'))
	{
		return primary.chars().take(9).collect();
	}
	if let Some(m) = meter
		&& m.is_finite()
	{
		return format!("{}%", (m.clamp(0.0, 1.0) * 100.0).round() as u8);
	}
	String::new()
}

fn is_g2_unsupported_glyph(ch: char) -> bool {
	let cp = ch as u32;
	cp > 0xFFFF
		|| (0xE000..=0xF8FF).contains(&cp)
		|| (0x2600..=0x27BF).contains(&cp)
		|| (0xFE00..=0xFE0F).contains(&cp)
		|| matches!(cp, 0x200D | 0x20E3 | 0xFEFF)
}

/// Strips emoji (`> U+FFFF`), PUA Nerd Font glyphs (`U+E000..=U+F8FF`),
/// dingbats, variation selectors, and ZWJ before line-width measurement so
/// Even G2 never renders tofu squares (`□`).
pub(crate) fn strip_tofu(text: &str) -> String {
	text.chars()
		.filter(|&c| !is_g2_unsupported_glyph(c))
		.collect()
}

fn collapse_spaces(text: &str) -> String {
	let filtered: String = text
		.chars()
		.map(|c| if is_g2_unsupported_glyph(c) { ' ' } else { c })
		.collect();
	filtered.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Formats the Even G2 Dashboard Widget `focus` block, falling back to an
/// idle-only Tern Learn due summary strictly when NO waiting/blocked/working
/// agent or pending alert exists.
fn resolve_widget_focus(
	top_session: Option<&HudSession>,
	waiting: usize,
	online: bool,
	now_ms: u64,
	learn_summary: Option<&tern_learn::g2::G2IdleSummary>,
) -> String {
	match top_session {
		Some(s) => {
			let dur = relative_age(s.state_since, now_ms);
			let row = clamp(&format!("{} · {} · {dur}", s.harness, s.title), 28);
			format!("{row}\n{}", clamp(&s.activity, 28))
		},
		None => {
			if waiting == 0
				&& let Some(focus) =
					learn_summary.and_then(tern_learn::g2::G2IdleSummary::format_focus)
			{
				return focus;
			}
			if online {
				String::from("Нет активных задач\nTern подключён")
			} else {
				String::from("Нет активных задач\nПК не в сети")
			}
		},
	}
}

fn clamp(text: &str, max_chars: usize) -> String {
	let cleaned = strip_tofu(text);
	let trimmed = cleaned.trim();
	let mut chars = trimmed.chars();
	let mut out: String = chars.by_ref().take(max_chars).collect();
	if chars.next().is_some() {
		out.pop();
		out.push('…');
	}
	out
}

#[cfg(test)]
mod tests {
	use tern_plugins::widget::{CardButton, CardRow, WidgetView};

	use super::*;
	use crate::{session::Session, settings::Settings};

	#[test]
	fn parses_ai_limits_card_with_russian_windows_and_rapira_usdt_rub() {
		let view = WidgetView {
			text: String::from("Cld 72% · Cdx 36%"),
			card: vec![
				CardRow { heading: true, text: "Claude".into(), label: Some("MAX".into()), ..CardRow::default() },
				CardRow {
					id: Some("anthropic:5h".into()),
					label: Some("5 часов · 2ч 15м".into()),
					text: "42%".into(),
					meter: Some(0.42),
					..CardRow::default()
				},
				CardRow {
					id: Some("anthropic:7d".into()),
					label: Some("Неделя · 4д 2ч".into()),
					text: "72%".into(),
					meter: Some(0.72),
					..CardRow::default()
				},
				CardRow { heading: true, text: "Codex".into(), ..CardRow::default() },
				CardRow {
					id: Some("openai-codex:7d".into()),
					label: Some("Неделя · 5д 12ч".into()),
					text: "36%".into(),
					meter: Some(0.36),
					..CardRow::default()
				},
				CardRow { heading: true, text: "Antigravity".into(), ..CardRow::default() },
				CardRow {
					id: Some("antigravity:7d".into()),
					label: Some("Неделя".into()),
					text: "12%".into(),
					meter: Some(0.12),
					..CardRow::default()
				},
				CardRow { heading: true, text: "Балансы".into(), ..CardRow::default() },
				CardRow {
					id: Some("balance:deepseek".into()),
					label: Some("DeepSeek".into()),
					text: "$14.20".into(),
					..CardRow::default()
				},
				CardRow { heading: true, text: "Рынок".into(), label: Some("RAPIRA".into()), ..CardRow::default() },
				CardRow {
					id: Some("usdt-rub".into()),
					label: Some("USDT/RUB".into()),
					text: "88.1₽".into(),
					..CardRow::default()
				},
				CardRow {
					id: Some("ctrl".into()),
					actions: vec![CardButton { id: "refresh".into(), label: "Обновить".into(), selected: false }],
					..CardRow::default()
				},
			],
			..WidgetView::default()
		};

		let snap = parse_limits_snapshot(&view);
		assert_eq!(snap.week_pct, Some(72));
		assert_eq!(snap.cld_pct, Some(72));
		assert_eq!(snap.cdx_pct, Some(36));
		assert_eq!(snap.agy_pct, Some(12));
		assert!(snap.rows.contains(&String::from("CLAUDE   72% 7d")));
		assert!(snap.rows.contains(&String::from("CODEX    36% 7d")));
		assert!(snap.rows.contains(&String::from("DEEPSEEK $14.20")));
		assert!(
			!snap.rows.iter().any(|r| r.contains("USDT")),
			"USDT must be completely omitted from G2 limits: {:?}",
			snap.rows
		);
	}

	#[test]
	fn usdt_rub_rows_are_completely_stripped() {
		let view = WidgetView {
			card: vec![
				CardRow { heading: true, text: "Рынок".into(), label: Some("RAPIRA".into()), ..CardRow::default() },
				CardRow {
					id: Some("usdt-rub".into()),
					label: Some("USDT/RUB".into()),
					text: "88.1₽".into(),
					..CardRow::default()
				},
			],
			..WidgetView::default()
		};
		let snap = parse_limits_snapshot(&view);
		assert!(!snap.rows.iter().any(|r| r.contains("USDT")));
	}

	#[test]
	fn variant_a_dashboard_groups_chats_adds_relative_age_delivery_and_widget_summary() {
		let session = Session::new(Settings::default(), std::env::temp_dir(), true);
		let view = WidgetView {
			card: vec![
				CardRow {
					id: Some("anthropic:7d".into()),
					label: Some("Неделя".into()),
					text: "64%".into(),
					meter: Some(0.64),
					..CardRow::default()
				},
				CardRow {
					id: Some("openai-codex:7d".into()),
					label: Some("Неделя".into()),
					text: "41%".into(),
					meter: Some(0.41),
					..CardRow::default()
				},
				CardRow {
					id: Some("antigravity:7d".into()),
					label: Some("Неделя".into()),
					text: "18%".into(),
					meter: Some(0.18),
					..CardRow::default()
				},
				CardRow {
					id: Some("usdt-rub".into()),
					label: Some("USDT/RUB".into()),
					text: "88.1₽".into(),
					..CardRow::default()
				},
			],
			..WidgetView::default()
		};
		let limits_snap = parse_limits_snapshot(&view);

		let app = Tern::new(session);
		let now = 1_735_661_640_000u64;
		let notices = vec![
			TelegramNotice {
				id:        "a1".into(),
				app:       "ayugram".into(),
				chat:      "Алекс".into(),
				sender:    "Алекс".into(),
				preview:   "Жду".into(),
				time_ms:   now - 120_000, // 2м
				count:     2,
				can_reply: true,
				messages:  vec![],
			},
			TelegramNotice {
				id:        "a2".into(),
				app:       "ayugram".into(),
				chat:      "Алекс".into(),
				sender:    "Алекс".into(),
				preview:   "Вторая".into(),
				time_ms:   now - 180_000,
				count:     1,
				can_reply: true,
				messages:  vec![],
			},
			TelegramNotice {
				id:        "b1".into(),
				app:       "ayugram".into(),
				chat:      "Дизайн".into(),
				sender:    "Оля".into(),
				preview:   "Макет готов".into(),
				time_ms:   now - 14 * 60_000, // 14м
				count:     1,
				can_reply: true,
				messages:  vec![],
			},
			TelegramNotice {
				id:        "c1".into(),
				app:       "ayugram".into(),
				chat:      "Мама".into(),
				sender:    "Мама".into(),
				preview:   "Позвони".into(),
				time_ms:   now - 3_600_000, // 1ч
				count:     1,
				can_reply: true,
				messages:  vec![],
			},
			TelegramNotice {
				id:        "o1".into(),
				app:       "ozon".into(),
				chat:      "Ozon".into(),
				sender:    "Ozon".into(),
				preview:   "Курьер 4м".into(),
				time_ms:   now - 30_000,
				count:     1,
				can_reply: false,
				messages:  vec![],
			},
		];

		let mut tracker = SessionTracker::default();
		let dash = collect_hud_with_limits(
			&app,
			limits_snap,
			1,
			&notices,
			Some(85),
			true,
			now,
			&mut tracker,
		);
		let (left, cur, total) = dash.page_lines(0);
		assert_eq!(cur, 1);
		assert!(total >= 2);
		assert_eq!(left.len(), 5);
		assert!(left[0].contains("85%"), "row1={}", left[0]);
		assert!(left[1].contains("WEEK 64%"), "row2={}", left[1]);
		assert_eq!(left[2], "CDX 41% · AGY 18%");
		assert_eq!(left[3], "OMP 0 · AGY 0 · 1W");
		assert!(left[4].contains("TG: 5"), "row5={}", left[4]);
		assert!(!left.iter().any(|r| r.contains("USDT")), "left={left:?}");

		// Right column: grouped Алекс (3) · 2м (no duplicates!), Дизайн, Мама, and OZON courier line!
		assert!(dash.right_lines.len() <= 6);
		assert!(dash.right_lines.iter().any(|l| l == "Алекс (3) · 2м"));
		assert!(dash.right_lines.iter().any(|l| l == "Дизайн (1) · 14м"));
		assert!(dash.right_lines.iter().any(|l| l == "Мама (1) · 1ч"));
		assert_eq!(dash.right_lines.last().map(String::as_str), Some("OZON: Курьер 4м"));

		// Enriched widget summary without USDT (and with all 14 Astra v3 keys populated).
		assert_eq!(dash.widget_title, "Tern · Wk 64%");
		assert!(!dash.widget_title.contains("USDT"));
		assert_eq!(dash.summary, "OMP 0 · AGY 0 · 1 ждёт");
		assert!(dash.detail.contains("Алекс (3) 2м"));
		assert!(dash.detail.contains("Дизайн (1) 14м"));
		assert!(dash.detail.contains("Ozon курьер"));
		assert!(!dash.detail.contains("Макет готов"));
		assert_eq!(dash.widget.quota, "CDX 41%\nAGY 18%");
		assert_eq!(dash.widget.phone_header, "Телефон · 6");
		assert!(dash.widget.notice1.contains("OZON"));

		// Relative age helper edge cases.
		assert_eq!(relative_age(now, now), "сейчас");
		assert_eq!(relative_age(now - 59_000, now), "сейчас");
		assert_eq!(relative_age(now - 120_000, now), "2м");
		assert_eq!(relative_age(now - 7_200_000, now), "2ч");
		assert_eq!(relative_age(now - 2 * 86_400_000, now), "2д");
		assert_eq!(rtt_bucket(12), "<50ms");
		assert_eq!(rtt_bucket(49), "<50ms");
		assert_eq!(rtt_bucket(50), "50ms");
		assert_eq!(rtt_bucket(140), "100ms");
		assert_eq!(rtt_bucket(250), "200ms+");

		// Structured HudData payload (no USDT).
		assert_eq!(dash.hud.kind, "dashboard");
		assert_eq!(dash.hud.battery, Some(85));
		assert_eq!(dash.hud.unread_total, 6); // 5 AyuGram + 1 Ozon
		assert_eq!(dash.hud.week_pct, Some(64));
		assert_eq!(dash.hud.limits_sub, "CDX 41% · AGY 18%");
		assert_eq!(dash.hud.omp_count, 0);
		assert_eq!(dash.hud.agy_count, 0);
		assert_eq!(dash.hud.waiting_count, 1);
		assert_eq!(dash.hud.rtt, "OK LIVE");
		assert!(dash.hud.online);
		assert_eq!(dash.hud.chats.len(), 3);
		assert_eq!(dash.hud.chats[0].id, "a1");
		assert_eq!(dash.hud.chats[0].name, "Алекс");
		assert_eq!(dash.hud.chats[0].count, 3);
		assert_eq!(dash.hud.chats[0].age, "2м");
		assert_eq!(dash.hud.chats[0].preview, "Жду");
		assert_eq!(dash.hud.delivery, Some(HudDelivery {
			app:  "OZON ДОСТАВКА".into(),
			text: "Курьер 4м".into(),
		}));
		assert!(dash.hud.tree.is_none());
		assert!(dash.hud.thread.is_none());
		assert!(dash.hud.voice.is_none());
	}

	#[test]
	fn classifies_auto_acp_agy_and_omp_panes_accurately_for_counts_and_session_harness() {
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut session = Session::new(settings, std::env::temp_dir(), true);
		session.set_wake(stencil_thread::Wake::Noop);
		let now = 1_735_661_640_000u64;

		// Pane 1: auto_acp AGY running inside a regular login shell (pane.agent.command == None),
		// announcing itself via TSP `hello` `app: "agy"` + inline chat surface (`role: "omp.session"`)
		// + OSC 7501 working status.
		let agy_id = session.focus_id().expect("initial pane");
		if let Some(pane) = session.pane_mut(agy_id) {
			pane.title = String::from("Tern Build Optimization");
			let term = pane.term.as_mut().expect("agy terminal");
			term.screen_mut().feed(
				b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"agy\",\"features\":[\"edit\",\"send\"]}\x1b\\",
			);
			term.screen_mut().feed(
				b"\x1b_tsp;o;{\"id\":\"acp\",\"mode\":\"inline\",\"role\":\"omp.session\",\"chat\":true}\x1b\\",
			);
			term.screen_mut().feed(b"\x1b]7501;state=working:app=agy\x07");
		}

		// Pane 2: OMP agent pane with blocked status.
		session.new_tab();
		let omp_id = session.focus_id().expect("second pane");
		if let Some(pane) = session.pane_mut(omp_id) {
			pane.agent.command = Some(String::from("omp"));
			pane.title = String::from("astra");
			let term = pane.term.as_mut().expect("omp terminal");
			term.screen_mut().feed(b"\x1b]7501;state=blocked:app=omp\x07");
		}

		// Pane 3: Owner OMP pane explicitly waiting in inbox -> ranks above blocked & working!
		session.new_tab();
		let waiting_id = session.focus_id().expect("third pane");
		if let Some(pane) = session.pane_mut(waiting_id) {
			pane.agent.command = Some(String::from("omp --session-id=owner-manual-1"));
			pane.title = String::from("g2-ux");
			let term = pane.term.as_mut().expect("wait terminal");
			term.screen_mut().feed(b"\x1b]7501;state=blocked:app=omp\x07");
		}
		session.record(waiting_id, crate::session::Alert::Waiting, String::from("2 или 3 ряда?"));

		let app = Tern::new(session);
		let mut tracker = SessionTracker::default();
		let dash = collect_hud_with_limits(
			&app,
			LimitsSnapshot::default(),
			1,
			&[],
			Some(99),
			true,
			now,
			&mut tracker,
		);
		assert_eq!(dash.hud.agy_count, 1, "auto_acp AGY pane must increment agy_count");
		assert_eq!(
			dash.hud.omp_count, 2,
			"manual --session-id OMP pane must NOT be filtered as peer"
		);
		assert_eq!(dash.hud.sessions.len(), 3);
		// Strictly ranked: ЖДЁТ (waiting) -> БЛОК (blocked) -> РАБОТА (working).
		assert_eq!(dash.hud.sessions[0].status, "waiting");
		assert_eq!(dash.hud.sessions[0].state, "ЖДЁТ");
		assert_eq!(dash.hud.sessions[0].origin, "owner");
		assert!(dash.hud.sessions[0].urgent);
		assert_eq!(dash.hud.sessions[1].status, "blocked");
		assert_eq!(dash.hud.sessions[1].state, "БЛОК");
		assert_eq!(dash.hud.sessions[2].harness, "AGY");
		assert_eq!(dash.hud.sessions[2].status, "working");
		assert_eq!(dash.hud.sessions[2].state, "РАБОТА");
		assert!(!dash.hud.sessions[2].urgent);
		assert_eq!(dash.hud.sessions[2].turn_started_at, now);
	}

	#[test]
	fn hides_tern_peer_agent_panes_and_strips_emoji_and_pua_tofu() {
		let now = 1_767_212_000_000u64;
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut session = Session::new(settings, std::env::temp_dir(), true);
		session.set_wake(stencil_thread::Wake::Noop);

		// Pane 1: tern-peer spawned OMP pane (TERN_PEER_SESSION=1) -> MUST be excluded.
		let peer_omp_id = session.focus_id().expect("initial pane");
		if let Some(pane) = session.pane_mut(peer_omp_id) {
			pane.agent.command = Some(String::from(
				"exec /usr/bin/env TERN_PEER_SESSION=1 omp --session-id=9c8ffe0e-02b5-497f-9fcc-b61f582ff5c4 --model=openai-codex/gpt-6.3-astra",
			));
			let term = pane.term.as_mut().expect("term");
			term.screen_mut().feed(b"\x1b]7501;state=blocked:app=omp\x07");
		}

		// Pane 2: owner AGY pane with manual --session-id -> MUST be counted and shown.
		session.new_tab();
		let owner_agy_id = session.focus_id().expect("second pane");
		if let Some(pane) = session.pane_mut(owner_agy_id) {
			pane.agent.command = Some(String::from("tern acp --typed=agy --session-id=manual-42"));
			pane.title = String::from("main-work");
			let term = pane.term.as_mut().expect("term");
			term.screen_mut().feed(b"\x1b]7501;state=working:app=agy\x07");
		}

		let app = Tern::new(session);
		let mut tracker = SessionTracker::default();
		let dash = collect_hud_with_limits(
			&app,
			LimitsSnapshot::default(),
			0,
			&[],
			Some(95),
			true,
			now,
			&mut tracker,
		);
		assert_eq!(dash.hud.omp_count, 0, "peer OMP must be hidden");
		assert_eq!(dash.hud.agy_count, 1, "owner AGY with --session-id must be counted");
		assert_eq!(dash.hud.waiting_count, 0, "peer blocked state must not trigger waiting");
		assert_eq!(dash.hud.sessions.len(), 1);
		assert_eq!(dash.hud.sessions[0].harness, "AGY");
		assert_eq!(dash.hud.sessions[0].origin, "owner");

		// Emoji + variation selector + ZWJ + PUA Nerd Font tofu stripping check.
		assert_eq!(clamp("💋 Привет 🚀", 20), "Привет");
		assert_eq!(strip_tofu("\u{E0B0} \u{F015} Терн 👩\u{200D}💻\u{FE0F}").trim(), "Терн");
		assert_eq!(collapse_spaces("💋"), "");
	}

	#[test]
	fn widget_focus_learn_fallback_is_strictly_idle_only_and_clamped_to_22ch() {
		let dir = tempfile::tempdir().expect("tempdir");
		let paths = tern_learn::LearnPaths::from_roots(
			dir.path().join("data"),
			dir.path().join("export"),
		);
		let store = tern_learn::store::LearnStore::open(paths).expect("open learn store");
		let now = 1_767_212_000_000u64;
		let fresh_summary = tern_learn::plan::build_g2_idle_summary(&store, now as i64);
		assert!(fresh_summary.fresh);
		assert_eq!(fresh_summary.due_count, 6);

		// 1. Active agents (waiting / blocked / working) ALWAYS beat Learn.
		for (status, state) in [("waiting", "ЖДЁТ"), ("blocked", "БЛОК"), ("working", "РАБОТА")] {
			let agent = HudSession {
				id:              "1".into(),
				harness:         "OMP".into(),
				title:           "work".into(),
				name:            "work".into(),
				status:          status.into(),
				state:           state.into(),
				activity:        "Проверяю тесты".into(),
				turn_started_at: now,
				state_since:     now,
				origin:          "owner".into(),
				urgent:          status == "waiting",
			};
			let focus =
				resolve_widget_focus(Some(&agent), 0, true, now, Some(&fresh_summary));
			assert!(
				!focus.contains("Learn:"),
				"active {status} agent must ALWAYS beat Learn: {focus:?}"
			);
			assert!(focus.contains("OMP · work"));
		}

		// 2. Pending waiting alert (> 0) beats Learn even if sessions list is empty.
		let alert_focus = resolve_widget_focus(None, 1, true, now, Some(&fresh_summary));
		assert_eq!(alert_focus, "Нет активных задач\nTern подключён");

		// 3. Idle with due == 0 falls back cleanly to normal idle.
		let zero_due = tern_learn::g2::G2IdleSummary {
			due_count:  0,
			next_topic: None,
			fresh:      true,
		};
		assert_eq!(
			resolve_widget_focus(None, 0, true, now, Some(&zero_due)),
			"Нет активных задач\nTern подключён"
		);
		assert_eq!(
			resolve_widget_focus(None, 0, false, now, Some(&zero_due)),
			"Нет активных задач\nПК не в сети"
		);

		// 4. Idle with stale cache (fresh == false) falls back cleanly to normal idle.
		let stale = tern_learn::g2::G2IdleSummary {
			due_count:  4,
			next_topic: Some("Ловушка трёх знаменателей".into()),
			fresh:      false,
		};
		assert_eq!(
			resolve_widget_focus(None, 0, true, now, Some(&stale)),
			"Нет активных задач\nTern подключён"
		);

		// 5. Truly idle with fresh due > 0 renders 2-line Learn summary <= 22ch/line.
		let learn_focus = resolve_widget_focus(None, 0, true, now, Some(&fresh_summary));
		let lines: Vec<&str> = learn_focus.lines().collect();
		assert_eq!(lines.len(), 2, "expected 2 widget focus lines: {learn_focus:?}");
		assert!(lines[0].starts_with("Learn: 6 к повтору"), "line0={}", lines[0]);
		for line in &lines {
			assert!(
				line.chars().count() <= tern_learn::g2::G2_WIDGET_MAX_CHARS,
				"widget focus line exceeds 22 chars: {line:?}"
			);
			assert!(
				tern_learn::g2::is_tofu_free(line),
				"widget focus line must be tofu-free: {line:?}"
			);
		}
	}
}
