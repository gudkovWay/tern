//! One call, independent of which pane, sheet or Android surface is visible.
//! The phone owns the microphone and the glasses. Desktop only projects the
//! page; its standalone voice uses the local Carly session as before.

#[cfg(any(test, target_os = "android"))]
pub(super) mod audio;
#[cfg(any(test, target_os = "android"))]
pub(super) mod bridge;
mod display;
pub(super) mod replay;
#[cfg(target_os = "android")]
mod phone;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use display::Reading;

use super::{
	Tern, carly,
	g2_queue::{Effect, Queue, Snapshot},
	g2_ui,
	services::Capability,
};
pub(super) use crate::daemon::omp::lens::{Action, Model};
use crate::{
	daemon::{client::OmpSession, omp::lens::Message},
	session::hosts::{self, HostId},
};

/// Taking the driver during a turn lets it use Tern's existing controllers
/// without holding a second borrow of the window. A nested wake can't run it.
#[derive(Default)]
pub(super) struct State {
	pub(super) model: Model,
	#[cfg(desktop)]
	pub(super) received: Option<(u64, replay::Target)>,
	driver:           Option<Box<Driver>>,
}

#[derive(Default)]
struct Driver {
	link:         Option<OmpSession>,
	host:         Option<(HostId, u64)>,
	queue:        Queue,
	last_queue:   Option<Instant>,
	started:      Option<Instant>,
	turn:         Option<u64>,
	reading:      Option<Reading>,
	transcript:   String,
	reply:        String,
	notice:       String,
	#[cfg(desktop)]
	remote:       Option<(u64, u64, Box<Model>)>,
	#[cfg(desktop)]
	clock_armed:  bool,
	#[cfg(desktop)]
	first_spoken: u64,
	#[cfg(desktop)]
	last_phase:   String,
	#[cfg(target_os = "android")]
	phone:        phone::Phone,
}

#[cfg(any(test, target_os = "android"))]
pub(super) fn scrub_telegram_projection(
	page: &mut Model,
	hud_mode: &str,
	non_toast_title: Option<&str>,
) {
	if hud_mode == "telegram" {
		page.title = format!("TELEGRAM · {}", page.telegram_unread);
		page.lines = vec![String::from("Скрыто на ПК")];
		page.right_lines.clear();
		page.review = false;
	} else {
		if let Some(title) = non_toast_title {
			page.title = title.to_owned();
		}
		if hud_mode == "dashboard" {
			// Never send private AyuGram chat names or delivery previews over QUIC.
			page.right_lines.retain(|line| {
				line.starts_with("● ")
					|| line.starts_with("TERN:")
					|| line.starts_with("RUN ")
					|| line.starts_with("IDLE")
					|| line.starts_with("OK")
					|| line.starts_with("WAIT")
					|| line.starts_with("OFFLINE")
					|| line.starts_with("TG:")
			});
		}
	}
}

/// Strips private notification/delivery/voice fields from a structured
/// [`bridge::HudData`] snapshot before any non-local projection.
#[cfg(any(test, target_os = "android"))]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn scrub_hud_projection(hud: &mut bridge::HudData) {
	hud.scrub_private();
}

#[cfg(desktop)]
fn desktop_levels_only(app: &Tern, d: &Driver) -> bool {
	if d.started.is_none() || d.turn.is_some() || d.queue.has_pending_post() {
		return false;
	}
	let (active, phase, _, error) = carly::live_state(app);
	if !active || error.is_some() || d.last_phase != phase {
		return false;
	}
	let m = &app.g2.model;
	if !m.live || m.speaking != (phase == "speaking") || m.muted != (phase == "muted") {
		return false;
	}
	if let Some((heard, spoken)) = carly::spoken_turn(app, d.first_spoken)
		&& (heard != m.transcript || (d.reply.is_empty() && spoken != m.answer))
	{
		return false;
	}
	true
}

#[cfg(not(desktop))]
fn desktop_levels_only(_app: &Tern, _d: &Driver) -> bool {
	false
}

pub(super) fn now_ms() -> u64 {
	stencil_time::clock::now().as_millisecond().max(0) as u64
}

pub(super) fn model(app: &Tern) -> &Model {
	&app.g2.model
}

pub(super) fn install(app: &mut Tern) {
	if app.is_quick() || app.is_embed() {
		return;
	}
	app.g2.driver = Some(Box::default());
	let owner = app.ui.body();
	// Session changes cover a question arriving without the user ever opening
	// Attention; Carly wakes cover OmpSession replies and local desktop voice.
	super::services::after_views(app, owner, &[Capability::Session], |app| {
		// Apply the session poll first. A final change (including the only
		// question) needn't be followed by any more frames or output.
		if let Some(d) = &mut app.g2.driver {
			d.last_queue = None;
		}
		update(app, None);
	});
	super::services::after_views(app, owner, &[Capability::Carly], |app| {
		let reset_queue = app
			.g2
			.driver
			.as_ref()
			.is_some_and(|d| !desktop_levels_only(app, d));
		if reset_queue
			&& let Some(d) = &mut app.g2.driver
		{
			d.last_queue = None;
		}
		update(app, None);
	});
	#[cfg(target_os = "android")]
	app.subscribe_tracked(owner, &[Capability::Call], phone_tick);
	g2_ui::mount(app);
	update(app, None);
}

/// Bound at click time, before the deferred effect can receive a newer
/// revision. Two unrelated phones can both be showing their first page.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Selection {
	owner:    u64,
	revision: u64,
	started:  Option<Instant>,
}

#[cfg(target_os = "android")]
pub(super) fn save_replay(app: &mut Tern) {
	if let Some(driver) = &mut app.g2.driver {
		let status = driver.capture_replay(replay::record::Request::default());
		stencil_kit::toast(&mut app.ui, "G2 Replay", &status);
	}
}

pub(super) fn act(app: &mut Tern, seen: Selection, action: Action) {
	update(app, Some((seen, action)));
}

/// A local voice transition can happen synchronously, without a bus wake.
/// Observe it before the first spoken turn advances the history cursor.
#[cfg(desktop)]
pub(super) fn sync_voice(app: &mut Tern, live: bool) {
	if app
		.g2
		.driver
		.as_ref()
		.is_some_and(|d| live || d.started.is_some())
	{
		update(app, None);
	}
}

#[cfg(target_os = "android")]
pub(super) fn late_reply(app: &mut Tern, result: &str) {
	if app.session.settings.carly.g2_lens
		&& let Some(driver) = &mut app.g2.driver
		&& driver.started.is_none()
	{
		driver.reading = Some(Reading::new(result));
		driver.reply = result.to_owned();
		driver.notice = "Carly · ответ после звонка".into();
	}
}

#[cfg(target_os = "android")]
pub(super) fn draft_ready(app: &mut Tern, capture: u64) {
	if let Some((id, target, _)) = super::phone_voice::lens_status(app)
		&& id == capture
		&& let Some(driver) = &mut app.g2.driver
	{
		driver.phone.draft(id, target);
	}
}

#[cfg(target_os = "android")]
pub(super) fn on_reply_stt(app: &mut Tern, result: Result<String, String>) {
	let Some(mut driver) = app.g2.driver.take() else {
		return;
	};
	driver.on_tg_reply_stt(app, result);
	app.g2.driver = Some(driver);
	update(app, None);
}

#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
pub(super) fn on_reply_stt(_app: &mut Tern, _result: Result<String, String>) {}

#[cfg(target_os = "android")]
fn phone_tick(app: &mut Tern) {
	let Some(mut driver) = app.g2.driver.take() else {
		return;
	};
	let need_full = driver.started.is_none() || driver.pump_voice_fast(app);
	app.g2.driver = Some(driver);
	if need_full {
		update(app, None);
	}
}

#[cfg(target_os = "android")]
pub(super) fn phone_poll(app: &mut Tern) {
	if app
		.g2
		.driver
		.as_ref()
		.is_some_and(|d| d.phone.due(app, d.started.is_some()))
	{
		phone_tick(app);
	}
}

fn update(app: &mut Tern, action: Option<(Selection, Action)>) {
	let Some(mut driver) = app.g2.driver.take() else {
		return;
	};
	let before = driver.started;
	driver.connect(app);
	#[cfg(target_os = "android")]
	driver.advance_phone(app);
	#[cfg(desktop)]
	driver.advance_desktop(app);
	if let Some((seen, action)) = action
		&& driver.selection() == seen
	{
		driver.act(app, action);
	}
	if before != driver.started {
		driver.last_queue = None;
	}
	let live = driver.started.is_some();
	if live || (cfg!(target_os = "android") && app.session.settings.carly.g2_lens) {
		if driver
			.last_queue
			.is_none_or(|at| at.elapsed() >= Duration::from_millis(200))
		{
			driver.queue.refresh(app, now_ms());
			driver.last_queue = Some(Instant::now());
		}
		driver.results(app);
	}
	let next = driver.compose(app);
	let selection = driver.selection();
	if app.ui.state::<Selection>(app.ui.body()) != Some(&selection) {
		app.ui.set_state(app.ui.body(), selection);
	}
	app.g2.driver = Some(driver);
	if app.g2.model != next {
		app.g2.model = next;
		g2_ui::sync(app);
	}
}

impl Driver {
	fn selection(&self) -> Selection {
		#[cfg(desktop)]
		if self.started.is_none()
			&& let Some((owner, revision, _)) = &self.remote
		{
			return Selection { owner: *owner, revision: *revision, started: None };
		}
		Selection { owner: 0, revision: self.queue.current().revision, started: self.started }
	}

	fn connect(&mut self, app: &Tern) {
		#[cfg(desktop)]
		let home = Some(hosts::LOCAL);
		#[cfg(target_os = "android")]
		let home = carly::call_host(app).map(|(id, _)| id);
		let host = home
			.and_then(|id| app.session.host(id))
			.filter(|h| matches!(h.link.state, hosts::HostState::Connected));
		let current = host.map(|h| (h.id, h.link.incarnation));
		if self.host != current {
			self.link = None;
			self.host = current;
			#[cfg(desktop)]
			{
				self.remote = None;
			}
			#[cfg(target_os = "android")]
			self.phone.disconnect();
		}
		let Some(client) = host
			.and_then(|h| app.session.screen_client(h.id))
			.filter(|c| c.projects_lens())
		else {
			return;
		};
		if let Some(link) = &mut self.link {
			link.reattach(client);
		} else {
			let session = client.omp_session();
			#[cfg(desktop)]
			session.lens(Message::Watch);
			self.link = Some(session);
		}
	}

	#[cfg(desktop)]
	fn advance_desktop(&mut self, app: &mut Tern) {
		while let Some(msg) = self.link.as_ref().and_then(OmpSession::take_lens) {
			match msg {
				Message::Replay { from, ticket, json } => {
					let ok = !app.session.ephemeral() && replay::desktop::receive(app, ticket, &json);
					if let Some(link) = &self.link {
						link.lens(Message::Stored { to: from, ticket, ok });
					}
					if ok { g2_ui::sync(app); }
				},
				Message::Page { from, revision, model } => {
					// Don't let an idle second phone steal the current controls.
					if self
						.remote
						.as_ref()
						.is_none_or(|(old, _, m)| *old == from || !m.live)
					{
						self.remote = Some((from, revision, model));
					}
				},
				Message::Gone(from)
					if from == 0 || self.remote.as_ref().is_some_and(|p| p.0 == from) =>
				{
					self.remote = None
				},
				_ => {},
			}
		}
		let (active, _, _, error) = carly::live_state(app);
		if active {
			if self.started.is_none() {
				self.first_spoken = carly::next_turn(app);
			}
			self.started.get_or_insert_with(Instant::now);
			if !self.clock_armed {
				self.clock_armed = true;
				let body = app.ui.body();
				app.ui.after_for(body, 1000.0, |doc| {
					super::defer_tracked(doc, |app| {
						if let Some(d) = &mut app.g2.driver {
							d.clock_armed = false;
						}
						update(app, None);
					});
				});
			}
		} else if self.started.is_some() {
			self.finish(error.unwrap_or("Звонок завершён"));
		}
	}

	fn finish(&mut self, reason: &str) {
		self.started = None;
		self.turn = None;
		self.reading = None;
		self.transcript.clear();
		self.reply.clear();
		reason.clone_into(&mut self.notice);
		#[cfg(desktop)]
		self.last_phase.clear();
		#[cfg(target_os = "android")]
		self.phone.finish();
	}

	fn act(&mut self, app: &mut Tern, action: Action) {
		#[cfg(desktop)]
		if self.started.is_none()
			&& let Some((to, revision, page)) = &self.remote
		{
			if action.from_desktop(page)
				&& let Some(link) = &self.link
			{
				link.lens(Message::Control { to: *to, revision: *revision, action });
			}
			return;
		}
		match action {
			Action::Lens(on) => {
				app.session.settings.carly.g2_lens = on;
				#[cfg(target_os = "android")]
				self.phone.enable_lens(on);
				app.session.save_settings();
				#[cfg(target_os = "android")]
				self.phone.configure(app);
			},
			Action::Confirm => {
				self.reading = None;
				let effect = self.queue.confirm(app, now_ms());
				self.last_queue = Some(Instant::now());
				self.apply_effect(app, effect);
			},
			Action::Queue => {
				self.reading = None;
				self.queue.list(app, now_ms());
				self.last_queue = Some(Instant::now());
			},
			Action::Question(index) => {
				self.reading = None;
				let effect = self.queue.open_index(app, index, now_ms());
				self.last_queue = Some(Instant::now());
				self.apply_effect(app, effect);
			},
			Action::Option(index) => {
				self.reading = None;
				let effect = self.queue.select_option(app, index, now_ms());
				self.last_queue = Some(Instant::now());
				self.apply_effect(app, effect);
			},
			Action::Command(_) => {},
			other => {
				#[cfg(target_os = "android")]
				self.phone_action(app, other);
				#[cfg(desktop)]
				{
					match other {
						Action::Start => {
							self.notice.clear();
							carly::live_control(app, true, None);
							if !carly::live_state(app).0 {
								self.notice = "Голос Carly на ПК недоступен".into();
							}
						},
						Action::End => carly::live_control(app, false, None),
						Action::Mute(on) => carly::live_control(app, true, Some(on)),
						Action::Silence => {},
						_ => {},
					}
					self.advance_desktop(app);
				}
			},
		}
	}

	fn apply_effect(&mut self, app: &mut Tern, effect: Effect) {
		match effect {
			Effect::Say(words) => {
				self.reply = words;
			},
			Effect::Ask { text, context, pane } => match carly::call_ask(app, text, &context, pane) {
				Ok(id) => self.turn = Some(id),
				Err(reason) => self.notice = reason,
			},
			Effect::None => {},
		}
	}

	fn results(&mut self, app: &Tern) {
		while let Some(result) = self.queue.take_receipt() {
			if self.started.is_some() {
				self.reply = result;
			}
		}
		let Some(id) = self.turn else { return };
		let Some((answer, error)) = carly::call_result(app, id) else {
			return;
		};
		self.turn = None;
		let text = error.unwrap_or(answer);
		let text = text.trim();
		if text.is_empty() {
			self.notice = "Нет текста ответа".into();
		} else {
			self.reading = Some(Reading::new(text));
			self.reply = text.into();
		}
	}

	fn compose(&mut self, app: &Tern) -> Model {
		#[cfg(desktop)]
		if self.started.is_none()
			&& let Some((_, _, page)) = &self.remote
		{
			return (**page).clone();
		}
		let prefs = &app.session.settings.carly;
		let mut m = Model {
			lens: prefs.g2_lens,
			live: self.started.is_some(),
			elapsed_sec: self.started.map_or(0, |s| s.elapsed().as_secs()),
			status: self.notice.clone(),
			page: 1,
			pages: 1,
			..Model::default()
		};
		let snapshot = self.queue.current();
		m.waiting = snapshot.waiting;
		if m.live || (cfg!(target_os = "android") && m.lens) {
			m.transcript.clone_from(&self.transcript);
			m.answer.clone_from(&self.reply);
			self.content(&mut m, snapshot);
		}
		#[cfg(desktop)]
		{
			if m.live {
				let (_, phase, level, _) = carly::live_state(app);
				self.last_phase.clear();
				self.last_phase.push_str(phase);
				if let Some((heard, spoken)) = carly::spoken_turn(app, self.first_spoken) {
					heard.clone_into(&mut m.transcript);
					if m.answer.is_empty() {
						spoken.clone_into(&mut m.answer);
					}
				}
				m.speaking = phase == "speaking";
				m.muted = phase == "muted";
				m.recording = !m.muted && phase != "connecting";
				m.level = display::level(level);
				if m.status.is_empty() {
					m.status = display::phase(phase).into();
				}
			}
		}
		#[cfg(target_os = "android")]
		self
			.phone
			.present(app, &mut m, snapshot, self.link.as_ref(), self.turn.is_some());
		m
	}

	fn content(&self, m: &mut Model, s: &Snapshot) {
		m.target = if s.target.is_empty() {
			String::from("Очередь")
		} else {
			s.target.clone()
		};
		if let Some(reading) = &self.reading {
			m.title = format!("Carly · {}", m.target);
			reading.fill(m);
		} else {
			m.title.clone_from(&s.title);
			m.lines.clone_from(&s.lines);
			m.page = s.page.max(1);
			m.pages = s.pages.max(1);
			m.sensitive = s.sensitive;
			m.list = s.list;
			m.review = s.review;
			m.choices = s.choices;
		}
	}
}
