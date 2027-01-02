//! Typed queue actions for glasses, ring, phone sheet, and desktop popover
//! over the bound-prompt safety core.

use super::*;

impl Wait {
	fn question(&self, app: &Tern) -> String {
		self
			.prompt
			.as_ref()
			.and_then(|p| source::question(app.session.pane(self.target.pane)?, p))
			.unwrap_or_else(|| self.title.clone())
	}
}

impl Queue {
	/// Resets to a fresh queue list and returns a brief summary.
	pub fn list(&mut self, app: &mut Tern, now_ms: u64) -> Effect {
		self.refresh(app, now_ms);
		self.reset_list();
		self.refresh(app, now_ms);
		let brief: Vec<_> = self
			.shown
			.iter()
			.filter_map(|row| {
				if row.proposal {
					self
						.proposal(row.serial)
						.map(|p| format!("Carly: {}", p.title))
				} else {
					self
						.wait(row.serial)
						.map(|w| format!("A{} · {}: {}", row.label, row.name, w.title))
				}
			})
			.collect();
		if brief.is_empty() {
			say("Сейчас никто не ждёт.")
		} else {
			Effect::Say(brief.join(". "))
		}
	}

	/// Opens the 0-based question row in `shown`.
	pub fn open_index(&mut self, app: &mut Tern, index: usize, now_ms: u64) -> Effect {
		self.refresh(app, now_ms);
		let Some(row) = self.shown.get(index) else {
			return say("В списке нет такого вопроса.");
		};
		let serial = row.serial;
		let effect = self.open(app, serial);
		self.refresh(app, now_ms);
		effect
	}

	/// Stages a 0-based option into [`Mode::Review`] without submitting.
	pub fn select_option(&mut self, app: &mut Tern, index: usize, now_ms: u64) -> Effect {
		self.refresh(app, now_ms);
		if !self.valid(app, &self.position) {
			return say(STALE);
		}
		if self.position.question.is_none() {
			return say("Сначала выбери вопрос.");
		}
		let effect = self.review(index);
		self.refresh(app, now_ms);
		effect
	}

	/// Delivers the currently reviewed option if and only if [`Snapshot::review`]
	/// is active and the bound prompt is still live.
	pub fn confirm(&mut self, app: &mut Tern, now_ms: u64) -> Effect {
		self.confirm_command(app, now_ms, None).0
	}

	/// Bind before refresh: a fast host can already have answered the ticket.
	pub fn confirm_command(&mut self, app: &mut Tern, now_ms: u64, command: Option<&str>) -> (Effect, bool) {
		self.refresh(app, now_ms);
		if !self.valid(app, &self.position) {
			if self.position.question.is_some() && self.position.question == self.last_post {
				return (say(self.result()), false);
			}
			return (say(STALE), false);
		}
		if self.has_pending_post() { return (say(PENDING), false); }
		let effect = if self.current().review
			&& let Some(id) = self.position.question
		{
			self.deliver(app, id, self.position.cursor, now_ms, command)
		} else {
			say("Сначала выбери вариант.")
		};
		let submitted = self.has_pending_post();
		self.refresh(app, now_ms);
		(effect, submitted)
	}

	/// Steps back to the previous queue position (or resets to list).
	#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
	pub fn back(&mut self, app: &mut Tern, now_ms: u64) -> Effect {
		self.refresh(app, now_ms);
		if let Some(previous) = self.back.pop_front() {
			self.position = previous;
		} else {
			self.reset_list();
		}
		self.refresh(app, now_ms);
		Effect::None
	}

	/// Moves the active list/option/review cursor up or down.
	#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
	pub fn step(&mut self, app: &mut Tern, down: bool, now_ms: u64) {
		self.refresh(app, now_ms);
		self.step_cursor(down);
		self.refresh(app, now_ms);
	}

	/// Activates the currently highlighted row (opens a question from the list
	/// or stages review from a question). Never auto-submits.
	#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
	pub fn open_selected(&mut self, app: &mut Tern, now_ms: u64) -> Effect {
		self.refresh(app, now_ms);
		if !self.valid(app, &self.position) {
			if self.position.question.is_some() && self.position.question == self.last_post {
				return say(self.result());
			}
			return say(STALE);
		}
		let effect = match &self.position.mode {
			Mode::List => self
				.selected_serial()
				.map_or_else(|| say("Нет вопроса."), |id| self.open(app, id)),
			Mode::Question => {
				if let Some(prop) = self.selected_proposal() {
					if prop.desktop_only || prop.safe_options.is_empty() {
						say(DESKTOP_ONLY_SAY)
					} else {
						self.review(self.position.cursor)
					}
				} else if !self.selected().is_some_and(|w| !w.choices.is_empty()) {
					say("Только просмотр.")
				} else {
					self.review(self.position.cursor)
				}
			},
			Mode::Review { .. } => Effect::None,
		};
		self.refresh(app, now_ms);
		effect
	}

	/// Explicit read-only lookup for the receipt of the last submitted answer.
	#[cfg_attr(not(test), allow(dead_code))]
	pub fn check_status(&mut self, app: &mut Tern, now_ms: u64) -> Effect {
		self.refresh(app, now_ms);
		let effect = self.poll_status(app, now_ms);
		self.refresh(app, now_ms);
		effect
	}

	fn open(&mut self, app: &Tern, serial: u64) -> Effect {
		if let Some(prop) = self.proposal(serial).cloned() {
			let brief = if prop.desktop_only {
				format!("{} · {DESKTOP_ONLY}", prop.title)
			} else {
				let mut out = prop.title.clone();
				for (_, label) in &prop.safe_options {
					out.push_str(" · ");
					out.push_str(label);
				}
				out
			};
			self.go(Position {
				mode:     Mode::Question,
				question: Some(serial),
				target:   None,
				cursor:   0,
			});
			return Effect::Say(brief);
		}
		let Some(wait) = self.wait(serial) else {
			return say(STALE);
		};
		let mut brief = wait.question(app);
		for choice in &wait.choices {
			brief.push_str(" · ");
			brief.push_str(&choice.label);
		}
		self.go(Position {
			mode:     Mode::Question,
			question: Some(serial),
			target:   Some(wait.target.clone()),
			cursor:   0,
		});
		Effect::Say(brief)
	}

	fn review(&mut self, cursor: usize) -> Effect {
		if let Some(prop) = self.selected_proposal().cloned() {
			if prop.desktop_only {
				return say(DESKTOP_ONLY_SAY);
			}
			let Some((_, label)) = prop.safe_options.get(cursor) else {
				return say("Нет такого варианта.");
			};
			let mode = Mode::Review { lines: Arc::new(lines(label, usize::MAX)), page: 0 };
			self.go(Position {
				mode,
				question: Some(prop.serial),
				target: None,
				cursor,
			});
			return Effect::Say(format!("Выбран вариант {}. Не отправлено.", cursor + 1));
		}
		let Some(wait) = self.selected() else {
			return say("Сначала выбери вопрос.");
		};
		let Some(choice) = wait.choices.get(cursor) else {
			return say("Нет такого варианта.");
		};
		let mode = Mode::Review { lines: Arc::new(lines(&choice.label, usize::MAX)), page: 0 };
		self.go(Position {
			mode,
			question: Some(wait.serial),
			target: Some(wait.target.clone()),
			cursor,
		});
		Effect::Say(format!("Выбран вариант {}. Не отправлено.", cursor + 1))
	}

	fn step_cursor(&mut self, down: bool) {
		let step = |at: usize, len: usize| {
			if down {
				(at + 1).min(len.saturating_sub(1))
			} else {
				at.saturating_sub(1)
			}
		};
		if let Mode::Review { page, lines } = &mut self.position.mode {
			*page = step(*page, lines.len());
			return;
		}
		let at = self.position.cursor;
		self.position.cursor = match &self.position.mode {
			Mode::List => step(at, self.shown.len()),
			Mode::Question => {
				let len = self
					.selected()
					.map(|w| w.choices.len())
					.or_else(|| {
						self
							.selected_proposal()
							.map(|p| if p.desktop_only { 0 } else { p.safe_options.len() })
					})
					.unwrap_or(0);
				step(at, len)
			},
			Mode::Review { .. } => at,
		};
	}
}
