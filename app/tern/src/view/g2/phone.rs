//! Android call controller. Audio never passes through a Tern pane, the
//! WebView, or Even Hub. Only a single utterance is in transit to Companion.

use std::time::{Duration, Instant};

use stencil_thread::{Builder, Qos};

use super::{
	Action, Capability, Driver, Message, Model, OmpSession, Snapshot, Tern,
	bridge::{Bridge, Frame},
	carly,
	display::{
		self,
		alerts::{
			Alerts, Glance, Route, accepts_turn, gesture_command, recording_status, voice_preview,
		},
	},
	now_ms,
};
use crate::{
	session::hosts::HostId,
	view::{
		companion::{self, Credentials, Endpoint},
		g2_audio as audio, phone_voice,
	},
};

struct Call {
	host:        (HostId, u64),
	claiming:    Option<Instant>,
	epoch:       u64,
	endpoint:    Endpoint,
	bearer:      String,
	recognizing: Option<flume::Receiver<Result<companion::SttResp, String>>>,
	number:      u64,
	selection:   u64,
}

#[derive(Default)]
pub(super) struct Phone {
	bridge:         Option<Bridge>,
	fault:          Option<String>,
	last:           Option<Instant>,
	call:           Option<Call>,
	audio:          audio::Status,
	last_route:     Option<(Instant, bool)>,
	last_level:     Option<(u64, u64, Instant)>,
	last_draft:     Option<(u64, String, Instant)>,
	alerts:         Alerts,
	glance:         Glance,
	test_signal:    bool,
	previous:       Option<Model>,
	revision:       u64,
	queue_rev:      u64,
	quiet:          bool,
	summary_notice: String,
	last_sent:      Option<Instant>,
}

impl Phone {
	pub(super) fn draft(&mut self, capture: u64, target: String) {
		self.last_draft = Some((capture, target, Instant::now()));
		self.last = None;
	}

	pub(super) fn due(&self, app: &Tern, live: bool) -> bool {
		(live || self.bridge.is_some() || self.last_draft.is_some() || phone_voice::active(app))
			&& self.last.is_none_or(|when| {
				when.elapsed() >= Duration::from_millis(if live { 120 } else { 450 })
			})
	}

	pub(super) fn enable_lens(&mut self, enabled: bool) {
		self.fault = None;
		if !enabled {
			self.bridge = None;
			self.last_draft = None;
		}
	}

	pub(super) fn configure(&mut self, app: &Tern) {
		if app.session.settings.carly.g2_lens
			&& self.bridge.is_none()
			&& self.fault.is_none()
			&& !app.session.ephemeral()
		{
			match Bridge::open(app.service_wake(Capability::Call)) {
				Ok(bridge) => self.bridge = Some(bridge),
				Err(reason) => self.fault = Some(format!("Нет связи с Even Hub: {reason}")),
			}
		}
	}

	pub(super) fn disconnect(&mut self) {
		self.previous = None;
		self.last_sent = None;
	}

	pub(super) fn finish(&mut self) {
		self.call = None;
		self.audio = audio::Status::default();
		self.last_route = None;
	}

	pub(super) fn speak(&self, text: &str) {
		if self.audio.headset && !self.audio.talking && !self.audio.silenced && !self.audio.muted {
			audio::speak(&voice_preview(text));
		}
	}

	fn private_route(&mut self) -> bool {
		if self.call.is_some() {
			return self.audio.headset;
		}
		if let Some((when, ready)) = self.last_route
			&& when.elapsed() < Duration::from_secs(2)
		{
			return ready;
		}
		let ready = audio::headset_available();
		self.last_route = Some((Instant::now(), ready));
		ready
	}

	fn dictation(&mut self, app: &Tern, m: &mut Model) -> bool {
		let current = phone_voice::lens_status(app);
		if let Some((capture, target, at)) = &self.last_draft {
			if at.elapsed() < Duration::from_secs(4)
				&& current.as_ref().is_none_or(|(id, ..)| id == capture)
			{
				m.title = "Черновик готов".into();
				m.lines.push(format!("{target} · Не отправлено"));
				return true;
			}
			self.last_draft = None;
		}
		let Some((id, target, phase)) = current else {
			self.last_level = None;
			return false;
		};
		m.target.clone_from(&target);
		m.title = phase.into();
		if phase == "Запись" {
			if let Some(sample) = audio::recording().filter(|r| r.capture_id == id) {
				let t = sample.captured_ms;
				if self
					.last_level
					.is_none_or(|(old, ms, _)| old != id || t != ms || sample.paused)
				{
					self.last_level = Some((id, t, Instant::now()));
				}
				let stale = self
					.last_level
					.is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(3));
				recording_status(m, t, sample.level, sample.paused, sample.silenced, stale);
			} else {
				m.title = "Нет свежих данных".into();
			}
		}
		m.lines.push(format!("{target} · Телефон"));
		true
	}

	pub(super) fn present(
		&mut self,
		app: &Tern,
		m: &mut Model,
		snapshot: &Snapshot,
		link: Option<&OmpSession>,
		thinking: bool,
	) {
		self.last = Some(Instant::now());
		let now = now_ms();
		m.online = link.is_some() || carly::call_host(app).is_some_and(|(_, held)| held);
		let headset = self.private_route();
		m.headset = headset;
		m.route = if headset && m.voice && self.audio.error.is_none() {
			"Наушники"
		} else {
			"Ответ текстом"
		}
		.into();
		let mut mode = "idle";
		if let Some(bridge) = &self.bridge {
			let status = bridge.status();
			m.summary_enabled = status.summary_enabled;
			m.summary_notice.clone_from(&self.summary_notice);
			self.alerts.acknowledge(status.seen);
			if !status.pin.is_empty() {
				m.pin = status.pin;
			}
			m.wearing = m.lens && status.ready;
			m.wear = if !m.lens {
				"Выключены"
			} else if !status.paired {
				"Не подключены"
			} else {
				match status.wear.as_str() {
					"worn" if status.ready && status.seen != 0 => "Надеты",
					"worn" if status.ready => "Надеты · ждём линзу",
					"worn" => "Подключение…",
					"case" => "В футляре",
					"off" => "Сняты",
					"charging" => "На зарядке",
					"background" => "Пауза",
					_ => "Нет связи",
				}
			}
			.into();
		} else {
			m.wear = if m.lens {
				"Нет связи"
			} else {
				"Выключены"
			}
			.into();
		}
		let dictation = !m.live && self.dictation(app, m);
		let busy = self.audio.talking || self.call.as_ref().is_some_and(|c| c.recognizing.is_some());
		// Ordinary push and local Android notifications keep their actions,
		// but cannot emit another audible cue alongside this controller.
		let quiet = m.dnd || m.live || m.lens || dictation;
		if quiet != self.quiet {
			audio::quiet_notices(quiet);
			self.quiet = quiet;
		}
		if m.live {
			m.recording = !self.audio.muted && !self.audio.silenced && self.audio.captured_ms > 0;
			m.muted = self.audio.muted;
			m.speaking = self.audio.speaking;
			m.level = display::level(self.audio.level);
			if m.status.is_empty() {
				m.status = if m.muted {
					"Микрофон выключен"
				} else if self.call.as_ref().is_some_and(|c| c.claiming.is_some()) {
					"Подключаю Carly…"
				} else if self.audio.silenced {
					"Микрофон заглушён Android"
				} else if busy {
					"Слушаю…"
				} else if thinking {
					"Carly работает…"
				} else if m.speaking {
					"Carly отвечает"
				} else if !m.recording {
					"Подключаю микрофон…"
				} else {
					self.audio.error.as_deref().unwrap_or("Слушаю")
				}
				.into();
			}
			mode = if m.list {
				if m.waiting == 0 {
					m.title = format!("Carly  {:02}:{:02}", m.elapsed_sec / 60, m.elapsed_sec % 60);
					m.lines = vec![m.status.clone()];
					"call"
				} else {
					"list"
				}
			} else {
				"read"
			};
		} else if dictation {
			mode = "pulse";
		}
		if let Some(fault) = &self.fault
			&& m.lens
		{
			m.status.clone_from(fault);
		}
		let route = Route::select(m, dictation || busy || thinking, headset);
		m.next_signal = route.label().into();
		let test = std::mem::take(&mut self.test_signal);
		let key = if m.live || m.lens {
			snapshot.signal.as_deref()
		} else {
			None
		};
		let cue = self.alerts.update(key, route, now, test);
		if cue == Some(Route::Headset) {
			audio::cue();
		}
		if test {
			m.status = format!("Проба · {}", m.next_signal);
		}
		if self.glance.render(m, dictation) {
			mode = "read";
		} else if !dictation && self.alerts.active(now) && m.wearing {
			let label = match snapshot.signal_label {
				Some("Ждут ответа") => format!("Ждут ответа: {}", m.waiting),
				Some(label) => label.to_owned(),
				None => String::from("Пробный сигнал"),
			};
			if !m.live {
				mode = "pulse";
				m.title = "Tern".into();
				m.lines = vec![label];
			} else if mode != "list" || snapshot.signal_label != Some("Ждут ответа") {
				m.title = format!("{label} · {}", m.title);
			}
		}
		let mut page = m.projection();
		// Never send the speaker meter at the PCM callback rate. A timer or
		// volume change is not a new decision and must not lose a gesture.
		page.level = page.level / 20 * 20;
		let changed = self.queue_rev != snapshot.revision
			|| self.previous.as_ref().is_none_or(|prev| {
				prev.live != page.live
					|| prev.muted != page.muted
					|| prev.wearing != page.wearing
					|| prev.mirror != page.mirror
					|| prev.lens != page.lens
					|| prev.target != page.target
					|| prev.dnd != page.dnd
					|| prev.voice != page.voice
					|| prev.signals != page.signals
					|| prev.page != page.page
					|| prev.review != page.review
					|| prev.title != page.title
					|| prev.lines != page.lines
					|| (!page.mirror && (app.g2.model.title != m.title || app.g2.model.lines != m.lines))
			});
		if changed {
			self.revision = self.revision.saturating_add(1).max(now);
		}
		if m.live && (self.queue_rev != snapshot.revision || !app.g2.model.live) {
			audio::selection(snapshot.revision);
		}
		self.queue_rev = snapshot.revision;
		if let Some(bridge) = &self.bridge {
			let show = m.wearing && m.lens;
			if show {
				self.alerts.presented(self.revision);
			}
			bridge.present(
				Frame {
					revision: self.revision,
					mode:     if show { mode } else { "idle" }.into(),
					title:    if show { m.title.clone() } else { String::new() },
					lines:    if show { m.lines.clone() } else { Vec::new() },
					page:     m.page,
					pages:    m.pages,
				},
				m.waiting,
				if m.lens
					&& !m.wearing
					&& !dictation
					&& !m.live
					&& snapshot.signal_label == Some("Ждут ответа")
				{
					self.alerts.widget()
				} else {
					None
				},
				m.online,
			);
		}
		if self.previous.as_ref() != Some(&page)
			&& (changed
				|| self
					.last_sent
					.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)))
		{
			if let Some(link) = link {
				link.lens(Message::Page {
					from:     0,
					revision: self.revision,
					model:    Box::new(page.clone()),
				});
				self.last_sent = Some(Instant::now());
			}
			self.previous = Some(page);
		}
	}
}

impl Driver {
	pub(super) fn phone_action(&mut self, app: &mut Tern, action: Action) {
		match action {
			Action::Start if self.started.is_none() => {
				if let Err(reason) = self.begin_phone(app) {
					self.notice = reason;
				}
			},
			Action::End if self.started.is_some() => {
				audio::end();
				self.finish("Звонок завершён");
			},
			Action::Mute(on) if self.started.is_some() => {
				audio::mute(on);
				self.phone.audio = audio::status();
				if let Some(call) = &mut self.phone.call {
					call.recognizing = None;
				}
			},
			Action::Silence => audio::silence(),
			Action::Volume(step) if self.phone.audio.headset => audio::volume(step),
			Action::Pair => {
				app.session.settings.carly.g2_lens = true;
				app.session.save_settings();
				self.phone.fault = None;
				self.phone.configure(app);
				if let Some(bridge) = &self.phone.bridge {
					self.notice = bridge.pair().err().unwrap_or_default();
				}
			},
			Action::Unpair => {
				let result = self
					.phone
					.bridge
					.as_ref()
					.map_or_else(Bridge::forget, Bridge::unpair);
				if let Err(e) = result {
					self.notice = e;
					return;
				}
				self.phone.bridge = None;
				self.phone.summary_notice.clear();
				self.phone.fault = None;
				self.notice.clear();
				app.session.settings.carly.g2_lens = false;
				app.session.save_settings();
			},
			Action::SummaryUrl => {
				self.phone.summary_notice =
					if audio::copy_even("http://127.0.0.1:47621/v1/chat/completions") {
						"Адрес Even AI скопирован"
					} else {
						"Не удалось скопировать адрес"
					}
					.into();
			},
			Action::SummaryKey(enable) => {
				let Some(bridge) = &self.phone.bridge else {
					self.notice = "Включи связь с Even G2".into();
					return;
				};
				self.phone.summary_notice = if enable {
					match bridge.issue_summary() {
						Ok(key) if audio::copy_even(&key) => {
							"Новый токен скопирован. Вставь его в Even AI.".into()
						},
						Ok(_) => bridge
							.revoke_summary()
							.err()
							.unwrap_or_else(|| "Не удалось скопировать токен. Создай новый.".into()),
						Err(e) => e,
					}
				} else {
					bridge
						.revoke_summary()
						.err()
						.unwrap_or_else(|| "Доступ Even AI отозван".into())
				};
			},
			Action::TestSignal => {
				self.phone.test_signal = true;
				self.phone.last_route = None;
			},
			_ => {},
		}
	}

	fn begin_phone(&mut self, app: &mut Tern) -> Result<(), String> {
		let host = self.host.ok_or("Подключи компьютер в Tern")?;
		let endpoint = phone_voice::resolve_endpoint(app, host.0)?;
		let key = phone_voice::host_identity_key(app, host.0);
		let credentials = Credentials::paired_for(&key);
		if credentials.bearer.is_empty() {
			return Err("Подключи Companion в настройках этого ПК".into());
		}
		audio::start(app.service_wake(Capability::Call))?;
		let status = audio::status();
		if !status.active || status.epoch == 0 {
			audio::end();
			return Err(
				status
					.error
					.unwrap_or_else(|| "Не удалось запустить микрофон".into()),
			);
		}
		let held = carly::claim_call(app).inspect_err(|_| audio::end())?;
		self.started = Some(Instant::now());
		self.phone.call = Some(Call {
			host,
			claiming: (!held).then(Instant::now),
			epoch: status.epoch,
			endpoint,
			bearer: credentials.bearer,
			recognizing: None,
			number: 0,
			selection: 0,
		});
		self.phone.audio = status;
		self.phone.last_draft = None;
		self.notice.clear();
		self.queue.act(app, "очередь", now_ms());
		Ok(())
	}

	pub(super) fn advance_phone(&mut self, app: &mut Tern) {
		self.phone.configure(app);
		if self.started.is_some() {
			self.utterances(app);
		}
		while let Some(message) = self.link.as_ref().and_then(OmpSession::take_lens) {
			match message {
				Message::Gone(0) => self.phone.disconnect(),
				Message::Control { revision, action, .. }
					if revision == self.phone.revision
						&& self
							.phone
							.previous
							.as_ref()
							.is_some_and(|p| action.from_desktop(p)) =>
				{
					if !matches!(action, Action::Command(_))
						|| self.phone.queue_rev == self.queue.current().revision
					{
						self.act(app, action);
					}
					return;
				},
				_ => {},
			}
		}
		let Some((revision, gesture)) = self.phone.bridge.as_ref().and_then(Bridge::take_gesture)
		else {
			return;
		};
		if revision != self.phone.revision || !app.session.settings.carly.g2_lens {
			return;
		}
		if self.started.is_none() {
			self.phone.glance.gesture(&gesture);
		} else if self.phone.queue_rev == self.queue.current().revision
			&& let Some(command) = gesture_command(&app.g2.model, &gesture)
		{
			self.command(app, command);
		}
	}

	fn utterances(&mut self, app: &mut Tern) {
		let Some(call) = &mut self.phone.call else {
			return;
		};
		let status = audio::status();
		if !status.active || call.epoch != status.epoch {
			self.finish(status.error.as_deref().unwrap_or("Звонок завершён"));
			return;
		}
		// A Start can require the host's "Use here" handoff. Keep the
		// original utterance parked until Opened, never send it to a new PC.
		let owner = carly::call_host(app);
		if self.host == Some(call.host)
			&& owner == Some((call.host.0, false))
			&& call
				.claiming
				.is_some_and(|at| at.elapsed() < Duration::from_secs(10))
		{
			self.phone.audio = status;
			return;
		}
		if self.host != Some(call.host) || owner != Some((call.host.0, true)) {
			audio::end();
			let reason = if call.claiming.is_some() {
				"Не удалось подключить Carly · звонок завершён"
			} else {
				"Потеряна связь с ПК · звонок завершён"
			};
			self.finish(reason);
			return;
		}
		call.claiming = None;
		let interrupted = status.muted || status.silenced;
		if interrupted || status.revision != self.phone.audio.revision {
			call.recognizing = None;
		}
		self.phone.audio = status;
		if interrupted {
			return;
		}
		if let Some(rx) = &call.recognizing {
			let result = match rx.try_recv() {
				Ok(result) => result,
				Err(flume::TryRecvError::Empty) => return,
				Err(flume::TryRecvError::Disconnected) => Err("Связь с распознаванием прервана".into()),
			};
			call.recognizing = None;
			match result {
				Ok(stt) if !stt.no_speech && !stt.text.trim().is_empty() => {
					// An action on the lock-screen notification can race the
					// receive. Fence it at dispatch too, not just on wakeup.
					let guard = audio::status();
					if !accepts_turn(
						(call.epoch, self.phone.audio.revision),
						(guard.epoch, guard.revision),
						guard.active && !guard.muted && !guard.silenced,
						call.number,
						stt.epoch,
					) {
						return;
					}
					let selection = call.selection;
					self.transcript.clone_from(&stt.text);
					self.command_from(app, &stt.text, Some(selection));
				},
				Err(error) => self.notice = format!("Не удалось распознать фразу: {error}"),
				_ => {},
			}
			return;
		}
		let Ok(selection) = u64::try_from(self.phone.audio.selection) else {
			return;
		};
		call.selection = selection;
		let Some(mut pcm) = audio::take_pcm() else {
			return;
		};
		call.number = call.number.wrapping_add(1);
		let number = call.number;
		let (tx, rx) = flume::bounded(1);
		let wake = app.service_wake(Capability::Call);
		let endpoint = call.endpoint.clone();
		let bearer = call.bearer.clone();
		let worker = Builder::new("tern-call-stt", Qos::User).spawn(move || {
			let reply = companion::transcribe_pcm16_opts(&endpoint, &bearer, &pcm, None, Some(number));
			pcm.fill(0);
			if tx.send(reply).is_ok() {
				wake.wake();
			}
		});
		match worker {
			Ok(_) => call.recognizing = Some(rx),
			Err(error) => self.notice = format!("Нет распознавания: {error}"),
		}
	}
}
