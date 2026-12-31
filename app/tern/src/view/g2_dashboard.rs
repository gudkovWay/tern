//! Tern Dashboard data layer for Even G2: live AI Limits (left column),
//! active sessions & running agents (right column), and content-free `/widget`
//! summary strings.

use stencil_term::{ProgressState, status::State};
use tern_plugins::widget::{HostWidget, WidgetAction, WidgetView};

use super::{Tern, inbox};
use crate::session::hosts::{HostId, HostState};

/// Rows shown per AI Limits page in the left column of the G2 Dashboard.
pub(super) const LIMITS_PER_PAGE: usize = 4;
const COL_WIDTH: usize = 22;

/// One snapshot of the Tern Dashboard ready for Even G2's 2-column layout and
/// the Even Hub Home widget.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Dashboard {
	/// All compact AI Limits rows (unpaginated).
	pub limits:      Vec<String>,
	/// Compact right-column rows (sessions, running agents, waiting, RTT, TG badge).
	pub right_lines: Vec<String>,
	/// Structured `/widget` summary line 1 (Limits + running/waiting).
	pub summary:     String,
	/// Structured `/widget` summary line 2 (extra limits/tabs + neutral `TG: N`).
	pub detail:      String,
}

impl Dashboard {
	pub(super) fn pages(&self) -> usize {
		self.limits.len().div_ceil(LIMITS_PER_PAGE).max(1)
	}

	pub(super) fn page_lines(&self, page: usize) -> (Vec<String>, usize, usize) {
		let pages = self.pages();
		let clamped = page.min(pages - 1);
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

/// Collects live AI Limits, active sessions/agents, host RTT, and neutral
/// `TG: N` count into a [`Dashboard`] snapshot. Never includes raw Telegram
/// message text or prompt contents.
pub(super) fn collect(
	app: &Tern,
	waiting: usize,
	tg_unread: usize,
	online: bool,
) -> Dashboard {
	let limits = match find_limits_widget(app).and_then(|(_, w)| w.view.as_ref()) {
		Some(view) => parse_limits(view),
		None => vec![
			if online { "LIMITS  —" } else { "LIMITS  OFF" }.into(),
			if online { "Нет ai-limits" } else { "Нет связи с ПК" }.into(),
		],
	};

	let tabs = app.session.tabs.len();
	let mut working: Vec<(String, Option<u8>)> = Vec::new();
	for tab in &app.session.tabs {
		for id in tab.root.leaves() {
			let Some(pane) = app.session.pane(id) else {
				continue;
			};
			let progress = pane.progress();
			let busy = pane.state() == Some(State::Working)
				|| pane.carly_working()
				|| matches!(progress, Some((ProgressState::Set | ProgressState::Indeterminate, _)));
			if !busy {
				continue;
			}
			let name = inbox::label(&app.session, id).unwrap_or_else(|| format!("P{id}"));
			let pct = match progress {
				Some((ProgressState::Set, pct)) => Some(pct.min(100)),
				_ => None,
			};
			working.push((name, pct));
		}
	}
	let running = working.len();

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

	let mut right_lines = Vec::with_capacity(6);
	let run_head = if running > 0 {
		format!("RUN {running} · TAB {tabs}")
	} else {
		format!("IDLE · TAB {tabs}")
	};
	right_lines.push(clamp(&run_head, COL_WIDTH));

	let status_row = match (online, waiting, rtt_ms) {
		(false, 0, _) => String::from("OFFLINE"),
		(false, n, _) => format!("WAIT {n} · OFF"),
		(true, n, Some(ms)) if n > 0 => format!("WAIT {n} · {}", rtt_bucket(ms)),
		(true, n, None) if n > 0 => format!("WAIT {n}"),
		(true, 0, Some(ms)) => format!("OK · {}", rtt_bucket(ms)),
		(true, 0, None) => String::from("OK · LIVE"),
	};
	right_lines.push(clamp(&status_row, COL_WIDTH));

	let agent_slots = if tg_unread > 0 { 2 } else { 3 };
	for (name, pct) in working.iter().take(agent_slots) {
		let row = match pct {
			Some(p) => format!("• {} {p}%", clamp(name, 14)),
			None => format!("• {}", clamp(name, 19)),
		};
		right_lines.push(clamp(&row, COL_WIDTH));
	}
	if tg_unread > 0 {
		right_lines.push(format!("TG: {tg_unread}"));
	}

	let first_limit = limits
		.first()
		.filter(|s| !s.starts_with("LIMITS"))
		.map(|s| collapse_spaces(s));
	let second_limit = limits
		.get(1)
		.filter(|s| !s.starts_with("Нет "))
		.map(|s| collapse_spaces(s));

	let summary = match first_limit {
		Some(lim) if waiting > 0 => format!("{lim} · Ждут: {waiting}"),
		Some(lim) if running > 0 => format!("{lim} · RUN {running}"),
		Some(lim) => lim,
		None if waiting > 0 => format!("Ждут: {waiting} · RUN {running}"),
		None if !online => String::from("Нет связи с ПК"),
		None => format!("RUN {running} · TAB {tabs}"),
	};

	let mut detail_parts = Vec::new();
	if let Some(lim2) = second_limit {
		detail_parts.push(lim2);
	}
	detail_parts.push(format!("TAB {tabs}"));
	if waiting > 0 {
		detail_parts.push(format!("WAIT {waiting}"));
	}
	if tg_unread > 0 {
		detail_parts.push(format!("TG: {tg_unread}"));
	}
	let detail = detail_parts.join(" · ");

	Dashboard { limits, right_lines, summary, detail }
}

/// Quantizes host RTT into coarse buckets so 1 ms jitter does not churn
/// `right_lines` and bump lens revisions.
fn rtt_bucket(ms: u128) -> &'static str {
	match ms {
		0..50 => "<50ms",
		50..100 => "50ms",
		100..200 => "100ms",
		_ => "200ms+",
	}
}

/// Parses `ai-limits` [`WidgetView`] into compact single-line rows like
/// `CLAUDE  72% 5h`, `CODEX   41% 7d`, `DEEPSEEK $14.20`.
pub(super) fn parse_limits(view: &WidgetView) -> Vec<String> {
	let mut rows = Vec::new();
	let mut provider = String::new();

	for row in &view.card {
		if row.heading {
			provider = short_provider(&row.text);
			continue;
		}
		if row.tabs || (!row.actions.is_empty() && row.meter.is_none() && row.text.trim().is_empty()) {
			continue;
		}
		let metric = extract_metric(&row.text, row.meter);
		if metric.is_empty() {
			continue;
		}
		let window = row
			.label
			.as_deref()
			.map(short_window)
			.unwrap_or_default();
		let tag = if provider.is_empty() {
			short_provider(row.label.as_deref().unwrap_or("AI"))
		} else {
			provider.clone()
		};
		let line = if !window.is_empty() && window != tag {
			format!("{tag:<8} {metric} {window}")
		} else {
			format!("{tag:<8} {metric}")
		};
		let compact = clamp(line.trim(), COL_WIDTH);
		if !compact.is_empty() && !rows.contains(&compact) {
			rows.push(compact);
		}
	}

	if rows.is_empty() {
		let fallback = view.text.trim();
		if !fallback.is_empty() {
			for part in fallback.split(['·', ',', '\n']) {
				let clean = clamp(part.trim(), COL_WIDTH);
				if !clean.is_empty() {
					rows.push(clean);
				}
			}
		}
	}
	if rows.is_empty() {
		rows.push(String::from("LIMITS  —"));
	}
	rows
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
	if lower.contains("deepseek") {
		return String::from("DEEPSEEK");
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
	if lower.contains("5h") || lower.contains("5 h") || lower.contains("session") {
		return String::from("5h");
	}
	if lower.contains("7d") || lower.contains("7 d") || lower.contains("week") {
		return String::from("7d");
	}
	if lower.contains("24h") || lower.contains("day") || lower.contains("today") {
		return String::from("1d");
	}
	if lower.contains("month") || lower.contains("30d") {
		return String::from("30d");
	}
	if lower.contains("bal") || lower.contains("credit") || lower.contains("баланс") {
		return String::new();
	}
	trimmed.chars().take(4).collect()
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

fn collapse_spaces(text: &str) -> String {
	text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clamp(text: &str, max_chars: usize) -> String {
	let mut chars = text.chars();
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
	fn parses_ai_limits_card_into_compact_paginated_rows() {
		let view = WidgetView {
			text: String::from("72%"),
			card: vec![
				CardRow { heading: true, text: "Claude".into(), label: Some("Max".into()), ..CardRow::default() },
				CardRow { label: Some("5h".into()), text: "72% · resets 2h".into(), meter: Some(0.72), ..CardRow::default() },
				CardRow { label: Some("Weekly".into()), text: "41% · 4d".into(), meter: Some(0.41), ..CardRow::default() },
				CardRow { heading: true, text: "Codex".into(), ..CardRow::default() },
				CardRow { label: Some("7d".into()), text: "35%".into(), meter: Some(0.35), ..CardRow::default() },
				CardRow { heading: true, text: "DeepSeek".into(), ..CardRow::default() },
				CardRow { label: Some("Balance".into()), text: "$14.20".into(), ..CardRow::default() },
				CardRow { heading: true, text: "Gemini".into(), ..CardRow::default() },
				CardRow { label: Some("Day".into()), text: "".into(), meter: Some(0.88), ..CardRow::default() },
				CardRow {
					actions: vec![CardButton { id: "refresh".into(), label: "Refresh".into(), selected: false }],
					..CardRow::default()
				},
			],
			..WidgetView::default()
		};
		let rows = parse_limits(&view);
		assert_eq!(rows, vec![
			"CLAUDE   72% 5h",
			"CLAUDE   41% 7d",
			"CODEX    35% 7d",
			"DEEPSEEK $14.20",
			"GEMINI   88% 1d",
		]);
		let dash = Dashboard { limits: rows, ..Dashboard::default() };
		assert_eq!(dash.pages(), 2);
		let (p1, cur1, total1) = dash.page_lines(0);
		assert_eq!((cur1, total1, p1.len()), (1, 2, 4));
		let (p2, cur2, total2) = dash.page_lines(1);
		assert_eq!((cur2, total2, p2), (2, 2, vec!["GEMINI   88% 1d".to_owned()]));
	}

	#[test]
	fn dashboard_widget_summary_stays_neutral_with_tg_count() {
		let session = Session::new(Settings::default(), std::env::temp_dir(), true);
		let app = Tern::new(session);
		let dash = collect(&app, 2, 3, true);
		assert!(dash.right_lines.iter().any(|l| l.contains("WAIT 2")));
		assert!(dash.right_lines.iter().any(|l| l == "TG: 3"));
		assert!(dash.summary.contains("Ждут: 2"));
		assert!(dash.detail.contains("TG: 3"));
		assert_eq!(rtt_bucket(12), "<50ms");
		assert_eq!(rtt_bucket(49), "<50ms");
		assert_eq!(rtt_bucket(50), "50ms");
		assert_eq!(rtt_bucket(140), "100ms");
		assert_eq!(rtt_bucket(250), "200ms+");
	}
}
