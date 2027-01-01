use stencil_ui::{Document, NodeId, css::Transform, ui};
use tern_icons::Icon;

use super::{Action, Click, Model, clock, flag, hw_pill_text, mute_label};

fn desktop_wear_note(m: &Model) -> String {
	let state = status(m);
	let mut parts = Vec::new();
	if !m.wear.is_empty() && m.wear != "Выключены" {
		parts.push(m.wear.clone());
	} else {
		parts.push(String::from("Очки сняты"));
	}
	if let Some(pct) = m.battery {
		parts.push(format!("{pct}%"));
	}
	if m.ring {
		parts.push(String::from("R1"));
	}
	if !state.is_empty() {
		parts.push(state.to_owned());
	}
	parts.join(" · ")
}

/// Streamlined single-view desktop popover (384px, no tab bar, no desktop switches).
pub(super) fn desktop(doc: &mut Document, root: NodeId, m: &Model) {
	#[cfg(desktop)]
	let delivery = doc.state::<Option<super::g2::replay::desktop::Delivery>>(root)
		.cloned().flatten().map(|d| (d.label.clone(), Click::Deliver(d)));
	#[cfg(not(desktop))]
	let delivery: Option<(String, Click)> = None;
	let pill = hw_pill_text(m);
	ui!(retain doc, root =>
		<div class="g2-content">
			<div class="g2-pop-head">
				<span class="g2-title">
					if m.live { "Carly" } else { "Even G2" }
				</span>
				if let Some(pill) = pill {
					<span class="g2-hw-pill" class:on={m.wearing}>{pill}</span>
				}
				<button class="g2-close" type="button" aria-label="Закрыть" on:click={Click::Close}><i:x/></button>
			</div>
			if m.wearing {
				{|doc, parent| projection(doc, parent, m)}
			}
			if m.live {
				{|doc, parent| call(doc, parent, m, false)}
				{|doc, parent| controls(doc, parent, m, false)}
			} else if !m.wearing {
				<p class="g2-idle-copy">{desktop_wear_note(m)}</p>
			}
			<button type="button" class="g2-key g2-history" on:click={Click::History}>"G2 Replay · История"</button>
			<button type="button" class="g2-key voice-history" on:click={Click::VoiceReplay}>"Carly Voice Replay"</button>
			if let Some((label, action)) = &delivery {
				<button type="button" class="g2-key" on:click={action.clone()}>{label}</button>
			}
		</div>
	);
}

/// Bottom dock: single Start CTA when idle, or exactly 3 buttons when live
/// (Микрофон, Перебить, Отбой).
pub(super) fn controls(doc: &mut Document, parent: NodeId, m: &Model, phone: bool) -> NodeId {
	ui!(retain doc, parent =>
		<div class="g2-controls">
			if m.live {
				<button class="g2-key g2-mic tp-press" class:off={m.muted} type="button"
					aria-label={mute_label(m.muted)} title={mute_label(m.muted)} aria-pressed={flag(m.muted)}
					on:click={Click::Act(Action::Mute(!m.muted))}><i:mic/>"Микрофон"</button>
				<button class="g2-key g2-interrupt tp-press" type="button" disabled={!m.speaking}
					on:click={Click::Act(Action::Silence)}>"Перебить"</button>
				<button class="g2-key g2-end tp-press" type="button" aria-label="Завершить звонок"
					on:click={Click::Act(Action::End)}>"Отбой"</button>
			} else {
				<button class="g2-key g2-start tp-press" type="button" on:click={Click::Act(Action::Start)}>
					<i:mic/>{if phone { "Начать звонок" } else { "Начать звонок на ПК" }}
				</button>
			}
		</div>
	)
}

fn status(m: &Model) -> &str {
	// Never echo a pairing code into the call surface or desktop popover.
	if !m.pin.is_empty() && m.status.contains(m.pin.as_str()) {
		"Код доступен в настройках на телефоне"
	} else {
		&m.status
	}
}

fn bar_scale(level: u8, slot: usize) -> Transform {
	// 5-bar symmetric envelope: center bar tallest, edges softer.
	let weight = match slot {
		0 | 4 => 0.55_f32,
		1 | 3 => 0.82_f32,
		_ => 1.0_f32,
	};
	let scale = (f32::from(level.min(100)) * weight / 100.0).clamp(0.18, 1.0);
	Transform::scale3d(1.0, scale, 1.0)
}

pub(super) fn call(doc: &mut Document, parent: NodeId, m: &Model, phone: bool) -> NodeId {
	let state = status(m);
	let pill = phone.then(|| hw_pill_text(m)).flatten();
	#[cfg(target_os = "android")]
	let capture = Some(Click::SaveReplay);
	#[cfg(not(target_os = "android"))]
	let capture: Option<Click> = None;
	let phase_label = if !state.is_empty() {
		state
	} else if !m.live {
		"Готова"
	} else if m.muted {
		"Микрофон выключен"
	} else if m.speaking {
		"Carly отвечает"
	} else {
		"Слушаю"
	};
	let show_card = m.live
		&& (m.waiting > 0 || (!m.list && (!m.title.is_empty() || !m.lines.is_empty())));
	let spoken_page = phone
		&& show_card
		&& !m.answer.is_empty()
		&& (m.answer == m.title
			|| m.answer.lines().eq(m.lines.iter().map(String::as_str))
			|| (m.choices > 0
				&& !m.review
				&& m
					.answer
					.strip_prefix(m.title.as_str())
					.and_then(|s| s.strip_prefix(" · "))
					.is_some_and(|said| {
						said.split(" · ").eq(
							m.lines
								.iter()
								.filter_map(|line| line.split_once(" · ").map(|(_, label)| label)),
						)
					})));

	ui!(retain doc, parent =>
		<div class="g2-panel" class:idle={!m.live}>
			<div class="g2-hero" class:idle={!m.live}>
				<span class="g2-orb"
					class:listening={m.live && !m.muted && !m.speaking}
					class:speaking={m.live && m.speaking}
					class:muted={m.live && m.muted}
					aria-hidden="true">
					<i:sparkle/>
				</span>
				<div class="g2-hero-meta">
					<span class="g2-phase" role="status">{phase_label}</span>
					if m.live {
						<div class="g2-hero-sub">
							<span class="g2-clock">{clock(m.elapsed_sec)}</span>
							if !m.muted {
								<div class="g2-bars" aria-hidden="true">
									for slot in 0..5usize, key = slot {
										<i style:transform={bar_scale(m.level, slot)}/>
									}
								</div>
							}
						</div>
					}
				</div>
				if let Some(pill) = pill {
					<span class="g2-hw-pill" class:on={m.wearing}>{pill}</span>
				}
			</div>

			if phone {
				if let Some(action) = capture.as_ref().filter(|_| m.lens) {
					<div class="g2-controls g2-replay">
						<button type="button" class="g2-key" on:click={action.clone()}>"Сохранить 30 с"</button>
					</div>
				}
				<div class="g2-controls g2-replay">
					<button type="button" class="g2-key g2-history" on:click={Click::History}>"G2 Replay"</button>
					<button type="button" class="g2-key voice-history" on:click={Click::VoiceReplay}>"Voice Replay"</button>
				</div>
			}
			if !m.live {
				<p class="g2-idle-copy">
					{if m.online || !phone {
						"Нажмите, чтобы поговорить с Carly"
					} else {
						"Подключите компьютер в Tern"
					}}
				</p>
			} else {
				if !m.transcript.is_empty() {
					<p class="g2-said">{&m.transcript}</p>
				}
				if !m.answer.is_empty() && !spoken_page {
					<p class="g2-reply">{&m.answer}</p>
				}
				if show_card {
					<div class="g2-card">
						if !m.list {
							<button type="button" class="g2-crumb tp-press" on:click={Click::Act(Action::Queue)}>
								"← Очередь"
							</button>
						}
						if !m.title.is_empty() {
							<span class="g2-card-title">{&m.title}</span>
						}
						for (i, line) in m.lines.iter().enumerate(), key = i {
							<div class="g2-row" class:cursor={line.starts_with('›')}>
								if let Some(click) = row_click(m, i) {
									<button type="button" class="g2-pick tp-press" on:click={click}>
										{clean_row_text(line)}
									</button>
								} else {
									<span>{clean_row_text(line)}</span>
								}
							</div>
						}
						if m.review {
							<button type="button" class="g2-key g2-start g2-confirm tp-press"
								on:click={Click::Act(Action::Confirm)}>"Подтвердить"</button>
						}
					</div>
				}
			}
		</div>
	)
}

fn clean_row_text(line: &str) -> &str {
	line.trim_start_matches(['›', ' '])
}

/// Only cursor-bearing list and option pages have tappable rows.
/// Never auto-confirms an answer on row tap.
fn row_click(m: &Model, i: usize) -> Option<Click> {
	if m.waiting == 0 || !m.lines.iter().any(|line| line.starts_with('›')) {
		return None;
	}
	let line = clean_row_text(m.lines.get(i)?);
	let index = m.page.checked_sub(1)?.checked_mul(4)?.checked_add(i)?;
	if m.list && line.starts_with('A') {
		return Some(Click::Act(Action::Question(index)));
	}
	if m.review || index >= m.choices {
		return None;
	}
	let (number, _) = line.split_once(" · ")?;
	(number.parse::<usize>() == Ok(index + 1)).then_some(Click::Act(Action::Option(index)))
}

/// Auto 576×288 green-monochrome Even G2 lens preview SVG (renders both left
/// and right columns when Dashboard is active, plus footer).
fn projection(doc: &mut Document, parent: NodeId, m: &Model) -> NodeId {
	let two_col = !m.right_lines.is_empty();
	ui!(retain doc, parent =>
		<div class="g2-projection">
			<svg class="g2-lens" viewBox="0 0 576 288" role="img" aria-label="Проекция Even G2">
				<text class="g2-caption" x="16" y="34">{&m.title}</text>
				for (i, line) in m.lines.iter().take(6).enumerate(), key = i {
					<text class="g2-pixel" x="16" y={(76 + 34 * i).to_string()}>{line}</text>
				}
				if two_col {
					<line class="g2-div" x1="248" y1="48" x2="248" y2="244"/>
					for (i, line) in m.right_lines.iter().take(6).enumerate(), key = i {
						<text class="g2-pixel" x="256" y={(76 + 34 * i).to_string()}>{line}</text>
					}
				}
				if !m.footer.is_empty() {
					<text class="g2-foot-px" x="16" y="274">{&m.footer}</text>
				}
			</svg>
		</div>
	)
}

fn master_note(m: &Model) -> String {
	if !m.lens {
		return String::from("Локальный мост и проекция выключены");
	}
	let mut parts = Vec::new();
	if m.wearing {
		parts.push(String::from("Очки подключены"));
	} else if !m.wear.is_empty() && m.wear != "Выключены" {
		parts.push(m.wear.clone());
	} else if m.paired {
		parts.push(String::from("Очки сопряжены"));
	}
	if let Some(pct) = m.battery {
		parts.push(format!("{pct}%"));
	}
	if m.ring {
		parts.push(String::from("R1"));
	}
	if parts.is_empty() {
		parts.push(String::from("Откройте Tern в Even Realities"));
	}
	parts.join(" · ")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct AndroidHealth {
	pub autostart_denied: bool,
	pub dnd_missing:      bool,
	pub battery_missing:  bool,
	pub relay_configured: bool,
	pub relay_success_ms: u64,
}

impl AndroidHealth {
	pub(super) fn has_issues(&self) -> bool {
		self.autostart_denied || self.dnd_missing || self.battery_missing
	}
}

/// Parses `StencilActivity.androidHealthJson()` (`autostartStatus`,
/// `dndPolicyGranted`, `channelsBypassDndReady`, `batteryWhitelisted`).
pub(super) fn parse_android_health(raw: &str) -> AndroidHealth {
	let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
		return AndroidHealth::default();
	};
	let autostart_denied = v
		.get("autostartStatus")
		.and_then(serde_json::Value::as_str)
		.is_some_and(|s| s.eq_ignore_ascii_case("denied"));
	let dnd_missing = v
		.get("dndPolicyGranted")
		.and_then(serde_json::Value::as_bool)
		== Some(false)
		|| v
			.get("channelsBypassDndReady")
			.and_then(serde_json::Value::as_bool)
			== Some(false);
	let battery_missing = v
		.get("batteryWhitelisted")
		.and_then(serde_json::Value::as_bool)
		== Some(false);
	AndroidHealth {
		autostart_denied, dnd_missing, battery_missing,
		relay_configured: v["relayConfigured"].as_bool().unwrap_or(false),
		relay_success_ms: v["relaySuccessMs"].as_u64().unwrap_or(0),
	}
}

fn relay_label(health: &AndroidHealth, now: u64) -> String {
	if !health.relay_configured {
		return "Не настроен".into();
	}
	if health.relay_success_ms == 0 || health.relay_success_ms > now {
		return "Нет подтверждения".into();
	}
	let age = (now - health.relay_success_ms) / 1000;
	match age {
		0..=59 => format!("{age} с назад"),
		60..=179 => format!("{} мин назад", age / 60),
		_ => "Данные устарели".into(),
	}
}

fn current_android_health() -> AndroidHealth {
	if !cfg!(target_os = "android") {
		return AndroidHealth::default();
	}
	parse_android_health(&stencil_platform::android_bridge::android_health_json())
}

/// Native phone-sheet Even G2 settings: 1 master toggle, pairing section with
/// 6-slot `3 · 3` PIN tumbler, and opt-in AyuGram RAM-only notification access.
pub(super) fn settings(doc: &mut Document, parent: NodeId, m: &Model) -> NodeId {
	let state = status(m);
	let note = master_note(m);
	let health = if m.lens { current_android_health() } else { AndroidHealth::default() };
	let pin_chars: Vec<String> = m.pin.chars().take(6).map(|c| c.to_string()).collect();
	let has_pin = pin_chars.len() == 6;

	ui!(retain doc, parent =>
		<div class="g2-settings">
			<div class="ps-group">
				<button type="button" role="switch" class="ps-row lg tp-press g2-master"
					aria-checked={flag(m.lens)} on:click={Click::Act(Action::Lens(!m.lens))}>
					<span class="ps-lbl">"Even G2"</span>
					<span class="ps-sw" aria-hidden="true"><i/></span>
				</button>
			</div>
			<p class="ps-note">{note}</p>
			if health.has_issues() {
				<div class="ps-group g2-health-fixes">
					if health.autostart_denied {
						<button type="button" class="ps-row tp-press" on:click={Click::OpenAutostartSettings}>
							<i:bell/>
							<span class="ps-lbl">"HyperOS отключила автозапуск"</span>
							<span class="ps-val">"Открыть"</span>
							<span class="ps-chev" aria-hidden="true"><i:chev-r/></span>
						</button>
					}
					if health.dnd_missing {
						<button type="button" class="ps-row tp-press" on:click={Click::OpenDndPolicySettings}>
							<i:bell/>
							<span class="ps-lbl">"Разрешить пуши в режиме DND"</span>
							<span class="ps-val">"Открыть"</span>
							<span class="ps-chev" aria-hidden="true"><i:chev-r/></span>
						</button>
					}
					if health.battery_missing {
						<button type="button" class="ps-row tp-press" on:click={Click::OpenBatterySettings}>
							<i:bell/>
							<span class="ps-lbl">"Фоновая работа без ограничений"</span>
							<span class="ps-val">"Открыть"</span>
							<span class="ps-chev" aria-hidden="true"><i:chev-r/></span>
						</button>
					}
				</div>
			}
			if !state.is_empty() {
				<p class="ps-note g2-state" role="status">{state}</p>
			}

			if m.lens {
				<div class="ps-group">
					<div class="ps-row">
						<span class="ps-lbl">"Плагин Tern"</span>
						<span class="ps-val">{m.plugin_version.as_deref().unwrap_or("Нет связи")}</span>
					</div>
					<div class="ps-row">
						<span class="ps-lbl">"Отправка на Dashboard"</span>
						<span class="ps-val">{relay_label(&health, super::g2::now_ms())}</span>
					</div>
					<div class="ps-row">
						<span class="ps-lbl">"Связь с ПК"</span>
						<span class="ps-val">{if m.online { "Подключено" } else { "Нет связи" }}</span>
					</div>
					<button type="button" class="ps-row tp-press" on:click={Click::Act(Action::OpenEven)}>
						<span class="ps-lbl">"Обновления в Even Realities"</span>
						<span class="ps-chev" aria-hidden="true"><i:chev-r/></span>
					</button>
					if m.paired {
						<button type="button" class="ps-row tp-press" on:click={Click::Act(Action::Recovery)}>
							<span class="ps-lbl">{if m.recovery { "Скрыть восстановление" } else { "Восстановить подключение" }}</span>
						</button>
					}
				</div>
				if !m.paired || m.recovery || has_pin {
				<div class="ps-section">"Сопряжение"</div>
				<div class="ps-group">
					if has_pin {
						<div class="g2-pin-wrap" aria-label={format!("Код сопряжения {}", m.pin)}>
							<div class="g2-pin-slots">
								for i in 0..3usize, key = i {
									<span class="g2-pin-slot">{&pin_chars[i]}</span>
								}
								<span class="g2-pin-dot" aria-hidden="true">"·"</span>
								for i in 3..6usize, key = i {
									<span class="g2-pin-slot">{&pin_chars[i]}</span>
								}
							</div>
						</div>
					}
					<button type="button" class="ps-row tp-press" on:click={Click::Act(Action::Pair)}>
						<i:link/>
						<span class="ps-lbl">{if m.pin.is_empty() { "Получить код" } else { "Новый код" }}</span>
					</button>
					if m.paired {
						<button type="button" class="ps-row bad tp-press g2-unpair" on:click={Click::Act(Action::Unpair)}>
							<i:x/>
							<span class="ps-lbl">"Отвязать"</span>
						</button>
					}
				</div>
				<p class="ps-note">"Откройте Tern в Even Realities и введите код. Для обычного обновления код не нужен."</p>
				}

				<div class="ps-section">"Уведомления"</div>
				<div class="ps-group">
					<button type="button" class="ps-row tp-press g2-tg-row"
						on:click={Click::Act(Action::OpenTelegramSettings)}>
						<i:bell/>
						<span class="ps-lbl">"AyuGram + Доставка"</span>
						<span class="ps-val">{if m.telegram_enabled { "Подключено" } else { "Настроить" }}</span>
						<span class="ps-chev" aria-hidden="true"><i:chev-r/></span>
					</button>
				</div>
				<p class="ps-note">"AyuGram, курьеры Ozon и Yandex Go (только в RAM, без записи на диск). Отключите их в зеркале Even App, чтобы не было дублей."</p>
			}
		</div>
	)
}

#[cfg(test)]
mod health_tests {
	use super::{AndroidHealth, parse_android_health};

	#[test]
	fn relay_configuration_is_not_a_delivery_receipt() {
		let mut health = parse_android_health(r#"{"relayConfigured":true}"#);
		assert_eq!(super::relay_label(&health, 12000), "Нет подтверждения");
		health.relay_success_ms = 10000;
		assert_eq!(super::relay_label(&health, 12000), "2 с назад");
		assert_eq!(super::relay_label(&health, 200000), "Данные устарели");
	}

	#[test]
	fn parses_hyperos_autostart_dnd_and_battery_health_json() {
		let healthy = parse_android_health(
			r#"{"autostartStatus":"allowed","autostartAllowed":true,"dndPolicyGranted":true,"channelsBypassDndReady":true,"batteryWhitelisted":true}"#,
		);
		assert_eq!(healthy, AndroidHealth::default());
		assert!(!healthy.has_issues());

		let broken = parse_android_health(
			r#"{"autostartStatus":"denied","autostartAllowed":false,"dndPolicyGranted":false,"channelsBypassDndReady":false,"batteryWhitelisted":false}"#,
		);
		assert!(broken.autostart_denied);
		assert!(broken.dnd_missing);
		assert!(broken.battery_missing);
		assert!(broken.has_issues());

		let unknown_autostart = parse_android_health(
			r#"{"autostartStatus":"unknown","dndPolicyGranted":true,"channelsBypassDndReady":true,"batteryWhitelisted":true}"#,
		);
		assert!(!unknown_autostart.autostart_denied);
		assert!(!unknown_autostart.has_issues());
	}
}
