//! Text paging, 5-view Even G2 HUD state machine (with Even R1 ring support),
//! incoming AyuGram toast management, and dictation status formatting.

use super::Model;

pub(super) fn level(amplitude: f32) -> u8 {
	(amplitude.clamp(0.0, 1.0) * 100.0).round() as u8
}

pub(super) fn phase(phase: &str) -> &'static str {
	match phase {
		"speaking" => "Carly отвечает",
		"working" | "thinking" => "В работе",
		"muted" => "Микрофон выключен",
		"listening" => "Слушаю",
		"error" => "Ошибка связи",
		_ => "Подключение…",
	}
}

pub(super) struct Reading {
	lines: Vec<String>,
	page:  usize,
}

impl Reading {
	pub(super) fn new(text: &str) -> Self {
		Self { lines: wrap_lines(text, 36), page: 0 }
	}

	pub(super) fn step(&mut self, down: bool) {
		if down && (self.page + 1) * 4 < self.lines.len() {
			self.page += 1;
		}
		if !down {
			self.page = self.page.saturating_sub(1);
		}
	}

	pub(super) fn fill(&self, model: &mut Model) {
		model.lines = self
			.lines
			.iter()
			.skip(self.page * 4)
			.take(4)
			.cloned()
			.collect();
		model.page = self.page + 1;
		model.pages = self.lines.len().div_ceil(4).max(1);
		model.sensitive = true;
	}
}

pub(super) fn wrap_lines(text: &str, width: usize) -> Vec<String> {
	let mut lines = Vec::new();
	let mut line = String::new();
	let mut length = 0;
	for word in text.split_whitespace() {
		if !line.is_empty() {
			if length + 1 + word.chars().take(width + 1).count() > width {
				lines.push(std::mem::take(&mut line));
				length = 0;
			} else {
				line.push(' ');
				length += 1;
			}
		}
		for ch in word.chars() {
			if length == width {
				lines.push(std::mem::take(&mut line));
				length = 0;
			}
			line.push(ch);
			length += 1;
		}
	}
	if !line.is_empty() {
		lines.push(line);
	}
	lines
}

#[cfg(any(test, target_os = "android"))]
pub(super) mod hud {
	use std::collections::VecDeque;

	use super::{Model, wrap_lines};
	use crate::view::g2::audio::TelegramNotice;

	const TOAST_MS: u64 = 4_500;
	const TG_LINES: usize = 4;
	const SEEN_CAP: usize = 64;

	#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
	pub(crate) enum HudView {
		#[default]
		Dashboard,
		Queue,
		Call,
		Telegram,
	}

	impl HudView {
		pub(crate) const fn next(self) -> Self {
			match self {
				Self::Dashboard => Self::Queue,
				Self::Queue => Self::Call,
				Self::Call => Self::Telegram,
				Self::Telegram => Self::Dashboard,
			}
		}
	}

	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	pub(crate) enum HudCmd {
		None,
		StartCall,
		EndCall,
		Mute(bool),
		Interrupt,
		RefreshLimits,
		QueueList,
		QueueOpenSelected,
		QueueConfirm,
		QueueBack,
		QueueStep(bool),
		StepReading(bool),
		ClearReading,
	}

	#[derive(Clone, Debug)]
	struct Toast {
		sender:   String,
		preview:  String,
		until_ms: u64,
	}

	#[derive(Clone, Copy, Debug)]
	pub(crate) struct GestureCtx {
		pub live:         bool,
		pub muted:        bool,
		pub speaking:     bool,
		pub waiting:      usize,
		pub list:         bool,
		pub review:       bool,
		pub reading:      bool,
		pub limits_pages: usize,
		pub now_ms:       u64,
	}

	/// Stateful 5-view Even G2 + Even R1 Ring HUD controller.
	#[derive(Default)]
	pub(crate) struct Hud {
		pub view:           HudView,
		pub ptt_active:     bool,
		pub limits_page:    usize,
		pub call_scroll:    usize,
		pub tg_notices:     Vec<TelegramNotice>,
		pub tg_cursor:      usize,
		pub tg_detail:      bool,
		pub tg_detail_page: usize,
		tg_seeded:          bool,
		tg_seen:            VecDeque<String>,
		toast:              Option<Toast>,
	}

	impl Hud {
		pub(crate) fn clear_telegram(&mut self) {
			self.tg_notices.clear();
			self.tg_cursor = 0;
			self.tg_detail = false;
			self.tg_detail_page = 0;
			self.tg_seeded = false;
			self.tg_seen.clear();
			self.toast = None;
		}

		pub(crate) fn sync_telegram(&mut self, notices: Vec<TelegramNotice>, now_ms: u64) {
			if !self.tg_seeded {
				for n in &notices {
					self.remember_tg(&n.id);
				}
				self.tg_seeded = true;
			} else if let Some(newest) = notices.first()
				&& !self.tg_seen.contains(&newest.id)
			{
				for n in &notices {
					self.remember_tg(&n.id);
				}
				self.toast = Some(Toast {
					sender:   newest.sender.clone(),
					preview:  newest.preview.clone(),
					until_ms: now_ms.saturating_add(TOAST_MS),
				});
			}
			self.tg_notices = notices;
			if self.tg_notices.is_empty() {
				self.tg_cursor = 0;
				self.tg_detail = false;
				self.tg_detail_page = 0;
			} else if self.tg_cursor >= self.tg_notices.len() {
				self.tg_cursor = self.tg_notices.len() - 1;
			}
		}

		fn remember_tg(&mut self, id: &str) {
			if id.is_empty() || self.tg_seen.iter().any(|x| x == id) {
				return;
			}
			if self.tg_seen.len() >= SEEN_CAP {
				self.tg_seen.pop_front();
			}
			self.tg_seen.push_back(id.to_owned());
		}

		pub(crate) fn toast_banner(&self, now_ms: u64, review: bool, speaking: bool) -> Option<String> {
			if review || speaking || !matches!(self.view, HudView::Dashboard | HudView::Queue) {
				return None;
			}
			let toast = self.toast.as_ref()?;
			if now_ms >= toast.until_ms {
				return None;
			}
			let sender = if toast.sender.is_empty() {
				"Telegram"
			} else {
				toast.sender.as_str()
			};
			let text = if toast.preview.is_empty() {
				format!("TG · {sender}")
			} else {
				format!("TG · {sender}: {}", toast.preview)
			};
			Some(clamp(&text, 36))
		}

		fn toast_active(&self, now_ms: u64) -> bool {
			self.toast.as_ref().is_some_and(|t| now_ms < t.until_ms)
		}

		/// Handles one validated G2 / Even R1 Ring gesture and returns any
		/// side-effect command the phone driver should execute.
		pub(crate) fn on_gesture(
			&mut self,
			gesture: &str,
			_source: &str,
			index: Option<usize>,
			ctx: GestureCtx,
		) -> HudCmd {
			match gesture {
				"hold_start" => {
					if ctx.live {
						if !ctx.muted {
							self.ptt_active = false;
							return HudCmd::Mute(true);
						}
						self.ptt_active = true;
						return HudCmd::Mute(false);
					}
					if !ctx.review {
						self.view = self.view.next();
						self.tg_detail = false;
						if self.view == HudView::Queue {
							return HudCmd::QueueList;
						}
					}
					HudCmd::None
				},
				"hold_end" => {
					if self.ptt_active {
						self.ptt_active = false;
						return HudCmd::Mute(true);
					}
					HudCmd::None
				},
				"menu" => match index {
					Some(0) => {
						self.view = HudView::Dashboard;
						HudCmd::None
					},
					Some(1) => {
						self.view = HudView::Queue;
						HudCmd::QueueList
					},
					Some(2) => {
						self.view = HudView::Call;
						HudCmd::None
					},
					Some(3) => {
						self.view = HudView::Telegram;
						self.tg_detail = false;
						HudCmd::None
					},
					Some(4) => {
						if ctx.live {
							self.ptt_active = false;
							HudCmd::Mute(!ctx.muted)
						} else {
							HudCmd::RefreshLimits
						}
					},
					Some(5) => {
						if ctx.live {
							HudCmd::Interrupt
						} else {
							HudCmd::None
						}
					},
					Some(6) => {
						if ctx.live {
							self.ptt_active = false;
							HudCmd::EndCall
						} else {
							HudCmd::None
						}
					},
					_ => HudCmd::None,
				},
				"select" => match self.view {
					HudView::Dashboard => {
						if self.toast_active(ctx.now_ms) && !self.tg_notices.is_empty() {
							self.toast = None;
							self.view = HudView::Telegram;
							self.tg_cursor = 0;
							self.tg_detail = true;
							self.tg_detail_page = 0;
							HudCmd::None
						} else if ctx.waiting > 0 {
							self.view = HudView::Queue;
							HudCmd::QueueList
						} else {
							HudCmd::RefreshLimits
						}
					},
					HudView::Queue => {
						if ctx.review {
							HudCmd::QueueConfirm
						} else {
							HudCmd::QueueOpenSelected
						}
					},
					HudView::Call => {
						if !ctx.live {
							HudCmd::StartCall
						} else if ctx.speaking {
							HudCmd::Interrupt
						} else if ctx.review {
							HudCmd::QueueConfirm
						} else if ctx.waiting > 0 {
							self.view = HudView::Queue;
							HudCmd::QueueList
						} else {
							HudCmd::None
						}
					},
					HudView::Telegram => {
						if self.tg_detail {
							self.tg_detail = false;
							self.tg_detail_page = 0;
						} else if !self.tg_notices.is_empty() {
							self.tg_detail = true;
							self.tg_detail_page = 0;
						}
						HudCmd::None
					},
				},
				"back" => match self.view {
					HudView::Dashboard => HudCmd::None,
					HudView::Queue => {
						if !ctx.list {
							HudCmd::QueueBack
						} else {
							self.view = HudView::Dashboard;
							HudCmd::None
						}
					},
					HudView::Telegram => {
						if self.tg_detail {
							self.tg_detail = false;
							self.tg_detail_page = 0;
						} else {
							self.view = HudView::Dashboard;
						}
						HudCmd::None
					},
					HudView::Call => {
						// Back NEVER hangs up an active call.
						if ctx.reading {
							HudCmd::ClearReading
						} else {
							self.view = HudView::Dashboard;
							HudCmd::None
						}
					},
				},
				"up" | "down" => {
					let down = gesture == "down";
					match self.view {
						HudView::Dashboard => {
							let max_page = ctx.limits_pages.saturating_sub(1);
							if down {
								self.limits_page = (self.limits_page + 1).min(max_page);
							} else {
								self.limits_page = self.limits_page.saturating_sub(1);
							}
							HudCmd::None
						},
						HudView::Queue => HudCmd::QueueStep(down),
						HudView::Call => {
							if ctx.reading {
								HudCmd::StepReading(down)
							} else if ctx.review || !ctx.list {
								HudCmd::QueueStep(down)
							} else {
								if down {
									self.call_scroll = self.call_scroll.saturating_add(1);
								} else {
									self.call_scroll = self.call_scroll.saturating_sub(1);
								}
								HudCmd::None
							}
						},
						HudView::Telegram => {
							if self.tg_detail {
								if down {
									self.tg_detail_page = self.tg_detail_page.saturating_add(1);
								} else {
									self.tg_detail_page = self.tg_detail_page.saturating_sub(1);
								}
							} else if down {
								let max_idx = self.tg_notices.len().saturating_sub(1);
								self.tg_cursor = (self.tg_cursor + 1).min(max_idx);
							} else {
								self.tg_cursor = self.tg_cursor.saturating_sub(1);
							}
							HudCmd::None
						},
					}
				},
				_ => HudCmd::None,
			}
		}

		/// Renders the Telegram view into `m`.
		pub(crate) fn render_telegram(&mut self, m: &mut Model, enabled: bool) {
			m.right_lines.clear();
			m.review = false;
			m.list = !self.tg_detail;
			if !enabled {
				m.title = "TELEGRAM · Выкл.".into();
				m.lines = vec![
					"Включите «AyuGram на линзах»".into(),
					"в настройках Even G2 в Tern".into(),
				];
				m.footer = "2×: Дашборд".into();
				m.page = 1;
				m.pages = 1;
				m.sensitive = false;
				return;
			}
			if self.tg_notices.is_empty() {
				m.title = "TELEGRAM · Пусто".into();
				m.lines = vec!["Нет новых сообщений".into()];
				m.footer = "2×: Дашборд".into();
				m.page = 1;
				m.pages = 1;
				m.sensitive = false;
				return;
			}
			m.sensitive = true;
			if self.tg_detail {
				let notice = &self.tg_notices[self.tg_cursor.min(self.tg_notices.len() - 1)];
				let wrapped = wrap_lines(&notice.preview, 34);
				let pages = wrapped.len().div_ceil(TG_LINES).max(1);
				self.tg_detail_page = self.tg_detail_page.min(pages - 1);
				m.title = clamp(
					if notice.sender.is_empty() {
						"Telegram"
					} else {
						&notice.sender
					},
					34,
				);
				m.lines = wrapped
					.into_iter()
					.skip(self.tg_detail_page * TG_LINES)
					.take(TG_LINES)
					.collect();
				if m.lines.is_empty() {
					m.lines.push("(без текста)".into());
				}
				m.page = self.tg_detail_page + 1;
				m.pages = pages;
				m.footer = "Tap / 2×: Список".into();
			} else {
				let total = self.tg_notices.len();
				let page = self.tg_cursor / TG_LINES;
				let pages = total.div_ceil(TG_LINES).max(1);
				m.title = format!("TELEGRAM · {total}");
				m.lines = self
					.tg_notices
					.iter()
					.enumerate()
					.skip(page * TG_LINES)
					.take(TG_LINES)
					.map(|(i, n)| {
						let mark = if i == self.tg_cursor { "›" } else { " " };
						let sender = if n.sender.is_empty() { "TG" } else { &n.sender };
						clamp(&format!("{mark}{sender}: {}", n.preview), 36)
					})
					.collect();
				m.page = page + 1;
				m.pages = pages;
				m.footer = "Tap: Читать · Hold: Вид".into();
			}
		}
	}

	/// No time is derived from the last UI animation. A pause (including a
	/// paused start) freezes the counter and clears the sound level.
	pub(crate) fn recording_status(
		m: &mut Model,
		ms: u64,
		amplitude: f32,
		paused: bool,
		silenced: bool,
		stale: bool,
	) {
		let state = if paused {
			"Пауза"
		} else if silenced {
			"Микрофон заглушён"
		} else if stale {
			"Нет свежих данных"
		} else if ms == 0 {
			"Подключение…"
		} else {
			"Запись"
		};
		m.recording = !paused && !silenced && !stale && ms > 0;
		m.elapsed_sec = ms / 1000;
		m.level = if m.recording {
			super::level(amplitude)
		} else {
			0
		};
		let bars = "|".repeat(usize::from(m.level).div_ceil(20));
		m.title = format!("{state}  {:02}:{:02}  {bars}", ms / 60000, ms / 1000 % 60);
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
}
