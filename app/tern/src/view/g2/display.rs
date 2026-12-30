//! A page is text only. Tern, the desktop preview and the SDK agree on its
//! boundaries; all of the original reply remains addressable by swiping.

use super::Model;

pub(super) fn level(amplitude: f32) -> u8 {
	(amplitude.clamp(0.0, 1.0) * 100.0).round() as u8
}

#[cfg(desktop)]
pub(super) fn phase(phase: &str) -> &'static str {
	match phase {
		"speaking" => "Carly отвечает",
		"working" | "thinking" => "В работе",
		"muted" => "Микрофон выключен",
		"listening" => "Слушаю",
		_ => "Подключение…",
	}
}

pub(super) struct Reading {
	lines: Vec<String>,
	page:  usize,
}

impl Reading {
	pub(super) fn new(text: &str) -> Self {
		// Keep words together unless a single identifier is longer than a
		// line. Never cut through a UTF-8 scalar (including Cyrillic).
		let mut lines = Vec::new();
		let mut line = String::new();
		let mut length = 0;
		for word in text.split_whitespace() {
			if !line.is_empty() {
				if length + 1 + word.chars().take(37).count() > 36 {
					lines.push(std::mem::take(&mut line));
					length = 0;
				} else {
					line.push(' ');
					length += 1;
				}
			}
			for ch in word.chars() {
				if length == 36 {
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
		Self { lines, page: 0 }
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

#[cfg(any(test, target_os = "android"))]
pub(super) mod alerts {
	use super::Model;

	#[derive(Debug, Clone, Copy, PartialEq, Eq)]
	pub(crate) enum Route {
		Silent,
		Wait,
		Lens,
		Headset,
		Card,
	}

	impl Route {
		pub(crate) fn select(model: &Model, busy: bool, headset: bool) -> Self {
			if model.dnd || !model.signals || model.muted {
				return Self::Silent;
			}
			if busy || model.speaking {
				return Self::Wait;
			}
			if model.lens && model.wearing {
				return Self::Lens;
			}
			if headset {
				return Self::Headset;
			}
			Self::Card
		}

		pub(crate) fn label(self) -> &'static str {
			match self {
				Self::Silent => "Без сигнала",
				Self::Wait => "После реплики",
				Self::Lens => "Счётчик на линзе",
				Self::Headset => "В наушниках",
				Self::Card => "Тихая карточка в Tern",
			}
		}
	}

	/// Each activation has one owner. Replacing the route or returning from
	/// DND is not a new event; a question closed on another device cancels it.
	#[derive(Default)]
	pub(crate) struct Alerts {
		key:      Option<String>,
		pending:  bool,
		until:    u64,
		awaiting: Option<u64>,
		widget:   Option<String>,
	}

	impl Alerts {
		/// `seen` is returned only after the SDK accepted a displayed
		/// revision. Merely queuing HTTP output isn't a delivery.
		pub(crate) fn presented(&mut self, revision: u64) {
			if self.awaiting == Some(0) {
				self.awaiting = Some(revision);
			}
		}

		pub(crate) fn acknowledge(&mut self, seen: u64) {
			if self
				.awaiting
				.is_some_and(|first| first != 0 && seen >= first)
			{
				self.awaiting = None;
			}
		}

		pub(crate) fn update(
			&mut self,
			key: Option<&str>,
			route: Route,
			now: u64,
			test: bool,
		) -> Option<Route> {
			if self.key.as_deref() != key {
				self.key = key.map(str::to_owned);
				self.pending = key.is_some();
				self.awaiting = None;
				self.widget = None;
				self.until = 0;
			}
			if route == Route::Silent {
				self.pending = false;
				self.awaiting = None;
				self.until = 0;
				self.widget = None;
				return None;
			}
			if self.awaiting.is_some() {
				if route == Route::Lens && now < self.until {
					return None;
				}
				self.awaiting = None;
				self.until = 0;
				// Loss before a positive acknowledgement permits exactly one
				// fallback; never loop a failed projection on the same lens.
				self.pending = key.is_some() && route != Route::Lens;
			}
			if route == Route::Wait {
				self.until = 0;
				self.widget = None;
				return None;
			}
			if !self.pending && !test {
				return None;
			}
			self.pending = false;
			if route == Route::Lens {
				self.until = now.saturating_add(4000);
				self.awaiting = Some(0);
			}
			if route == Route::Card && !test {
				self.widget = self.key.as_ref().map(|k| format!("{now}-{k}"));
			}
			Some(route)
		}

		pub(crate) fn active(&self, now: u64) -> bool {
			self.until > now
		}

		pub(crate) fn widget(&self) -> Option<&str> {
			self.widget.as_deref()
		}
	}

	/// Available from the active plugin even without the Dashboard widget.
	/// No microphone, agent identities, prompt, transcript or pairing code.
	#[derive(Default)]
	pub(crate) struct Glance {
		expanded: bool,
	}

	impl Glance {
		pub(crate) fn gesture(&mut self, gesture: &str) {
			match gesture {
				"select" => self.expanded = !self.expanded,
				"back" | "exit" => self.expanded = false,
				_ => {},
			}
		}

		pub(crate) fn render(&mut self, m: &mut Model, dictation: bool) -> bool {
			if !m.lens || !m.wearing || m.live || dictation {
				self.expanded = false;
			}
			if !self.expanded {
				return false;
			}
			m.title = if m.online {
				"Tern · На связи"
			} else {
				"Tern · Нет связи с ПК"
			}
			.into();
			m.lines = vec![
				format!("Ждут ответа: {}", m.waiting),
				m.route.clone(),
				m.next_signal.clone(),
				"Звонок: Внимание в Tern".into(),
			];
			true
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

	/// An SDK gesture can navigate only the frame actually sent to the
	/// glasses. In particular the text of a quote is never an action.
	pub(crate) fn gesture_command(model: &Model, gesture: &str) -> Option<&'static str> {
		if !model.live || !model.lens || !model.wearing {
			return None;
		}
		match gesture {
			"up" => Some("вверх"),
			"down" => Some("вниз"),
			"back" => Some("назад"),
			"select" if model.review => Some("подтвердить"),
			"select" => Some("открыть"),
			_ => None,
		}
	}

	pub(crate) fn accepts_turn(
		call: (u64, u64),
		capture: (u64, u64),
		active_mic: bool,
		expected: u64,
		echoed: Option<u64>,
	) -> bool {
		active_mic && call == capture && echoed.is_none_or(|id| id == expected)
	}

	pub(crate) fn voice_preview(text: &str) -> String {
		// Speak the first succinct paragraph. Long text stays on the
		// lens rather than trapping the listener in an uninterruptible read.
		let mut end = 0;
		for (i, (pos, ch)) in text.char_indices().enumerate() {
			if i == 380 || (ch == '\n' && i > 24) {
				break;
			}
			end = pos + ch.len_utf8();
			if i >= 160 && matches!(ch, '.' | '!' | '?') {
				break;
			}
		}
		text[..end].trim().replace(['*', '`', '#'], "")
	}
}
