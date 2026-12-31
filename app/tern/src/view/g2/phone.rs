//! Android call & Even G2 HUD controller.
//!
//! Full-duplex 48 kHz mono 20 ms Opus audio streams directly over the active
//! host's `OmpSession` (`voice_start`/`voice_mute`/`voice_stop`/`voice_interrupt`
//! + `send_voice_opus`/`take_voice_opus`/`take_voice_event`). No GigaAM HTTP
//! STT and no offline Android TTS.

use std::{
	collections::VecDeque,
	time::{Duration, Instant},
};

use super::{
	Action, Capability, Driver, Message, Model, OmpSession, Snapshot, Tern,
	audio::OpusCodec,
	bridge::{Bridge, Frame, HudData, HudVoice, WidgetSummary},
	carly,
	display::{
		self,
		hud::{GestureCtx, Hud, HudCmd, HudView, recording_status},
	},
	now_ms, scrub_telegram_projection,
};
use crate::{
	daemon::omp::VoiceBridgeEvent,
	session::hosts::HostId,
	view::{g2_audio as audio, g2_dashboard, phone_voice},
};

struct Call {
	host:          (HostId, u64),
	claiming:      Option<Instant>,
	epoch:         u64,
	voice_started: bool,
	codec:         OpusCodec,
	phase:         String,
}

const TG_ENABLED_TTL: Duration = Duration::from_secs(30);
const FULL_CALL_SYNC: Duration = Duration::from_millis(200);
const WIDGET_CACHE_TTL: Duration = Duration::from_secs(5);
const BRIDGE_KEEPALIVE: Duration = Duration::from_secs(1);
const RECENT_REV_CAP: usize = 3;

struct PendingCloudDraft {
	ticket:    u64,
	notice_id: String,
	chat:      String,
	text:      String,
}

#[derive(Default)]
pub(super) struct Phone {
	bridge:            Option<Bridge>,
	fault:             Option<String>,
	last:              Option<Instant>,
	last_full:         Option<Instant>,
	call:              Option<Call>,
	audio:             audio::Status,
	last_level:        Option<(u64, u64, Instant)>,
	last_draft:        Option<(u64, String, Instant)>,
	hud:               Hud,
	previous:          Option<Model>,
	revision:          u64,
	interaction_epoch: u64,
	interaction_key:   Option<(String, bool, bool, bool, usize, u64, u8, usize, usize, bool)>,
	recent_revs:       VecDeque<u64>,
	queue_rev:         u64,
	quiet:             bool,
	last_sent:         Option<Instant>,
	last_tg_poll:      Option<Instant>,
	tg_enabled:        bool,
	tg_epoch:          Option<u64>,
	tg_active:         bool,
	limits_pages:      usize,
	dash:              g2_dashboard::Dashboard,
	dash_at:           Option<Instant>,
	dash_key:          (usize, Option<u64>, Option<u8>, bool, u64),
	widget_summary:    WidgetSummary,
	last_bridge:       Option<(Frame, usize, Option<String>, WidgetSummary)>,
	last_bridge_at:    Option<Instant>,
	next_draft_ticket: u64,
	pending_drafts:    Vec<PendingCloudDraft>,
}

impl Phone {
	pub(super) fn draft(&mut self, capture: u64, target: String) {
		self.last_draft = Some((capture, target, Instant::now()));
		self.last = None;
		self.last_full = None;
	}

	pub(super) fn due(&self, app: &Tern, live: bool) -> bool {
		(live || self.bridge.is_some() || self.last_draft.is_some() || phone_voice::active(app))
			&& self.last.is_none_or(|when| {
				when.elapsed() >= Duration::from_millis(if live { 20 } else { 450 })
			})
	}

	pub(super) fn enable_lens(&mut self, enabled: bool) {
		self.fault = None;
		if enabled {
			self.last_tg_poll = None;
		} else {
			audio::telegram_active(false);
			self.tg_active = false;
			audio::clear_telegram();
			self.hud.clear_telegram();
			self.tg_epoch = None;
			self.bridge = None;
			self.last_draft = None;
			self.last_bridge = None;
			self.last_bridge_at = None;
			self.recent_revs.clear();
		}
	}

	pub(super) fn configure(&mut self, app: &Tern) {
		if app.session.settings.carly.g2_lens
			&& self.bridge.is_none()
			&& self.fault.is_none()
			&& !app.session.ephemeral()
		{
			audio::register_wake(app.service_wake(Capability::Call));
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
		self.hud.ptt_active = false;
		self.last_full = None;
	}

	fn poll_telegram(&mut self, lens_enabled: bool, now: u64) {
		if !lens_enabled {
			self.tg_enabled = false;
			self.tg_epoch = None;
			return;
		}
		if self
			.last_tg_poll
			.is_none_or(|t| t.elapsed() >= TG_ENABLED_TTL)
		{
			self.last_tg_poll = Some(Instant::now());
			self.tg_enabled = audio::telegram_enabled();
			if !self.tg_enabled {
				self.hud.clear_telegram();
				self.tg_epoch = None;
				return;
			}
		}
		if self.tg_enabled {
			let epoch = audio::telegram_epoch();
			if self.tg_epoch != Some(epoch) {
				self.tg_epoch = Some(epoch);
				self.hud.sync_telegram(audio::telegram_notices(), now);
			}
		}
	}

	fn dictation(&mut self, app: &Tern, m: &mut Model) -> bool {
		if phone_voice::is_g2_reply_active(app) || self.hud.tg_reply_active() {
			self.last_level = None;
			return false;
		}
		let current = phone_voice::lens_status(app);
		if let Some((capture, target, at)) = &self.last_draft {
			if at.elapsed() < Duration::from_secs(4)
				&& current.as_ref().is_none_or(|(id, ..)| id == capture)
			{
				m.title = "Черновик готов".into();
				m.lines = vec![format!("{target} · Не отправлено")];
				m.right_lines.clear();
				m.footer.clear();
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
		m.lines.clear();
		m.right_lines.clear();
		m.footer.clear();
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
		let now_inst = Instant::now();
		self.last = Some(now_inst);
		self.last_full = Some(now_inst);
		let now = now_ms();
		m.online = link.is_some() || carly::call_host(app).is_some_and(|(_, held)| held);

		if let Some(bridge) = &self.bridge {
			let status = bridge.status();
			m.paired = status.paired;
			m.battery = status.battery;
			m.ring = status.ring;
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
					"worn" if status.ready => "Надеты",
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
			m.paired = false;
			m.battery = None;
			m.ring = false;
			m.wearing = false;
			m.wear = if m.lens { "Нет связи" } else { "Выключены" }.into();
		}

		let tg_active = m.lens && m.paired;
		if tg_active != self.tg_active {
			audio::telegram_active(tg_active);
			self.tg_active = tg_active;
		}
		self.poll_telegram(m.lens, now);
		m.telegram_enabled = self.tg_enabled;
		m.telegram_unread = self.hud.tg_notices.len();

		let dictation = !m.live && self.dictation(app, m);
		let quiet = m.live || m.lens || dictation;
		if quiet != self.quiet {
			audio::quiet_notices(quiet);
			self.quiet = quiet;
		}

		if m.live {
			let phase = self
				.call
				.as_ref()
				.map(|c| c.phase.as_str())
				.unwrap_or("connecting");
			m.muted = self.audio.muted;
			m.speaking = self.audio.speaking || phase == "speaking";
			m.recording = !self.audio.muted && !self.audio.silenced && self.audio.captured_ms > 0;
			m.level = display::level(self.audio.level);
			if m.status.is_empty() {
				m.status = if m.muted {
					"Микрофон выключен"
				} else if self.call.as_ref().is_some_and(|c| c.claiming.is_some()) {
					"Подключаю Carly…"
				} else if self.audio.silenced {
					"Микрофон заглушён Android"
				} else if thinking {
					"Carly работает…"
				} else if m.speaking {
					"Carly отвечает"
				} else {
					self.audio.error.as_deref().unwrap_or_else(|| display::phase(phase))
				}
				.into();
			}
		}

		if let Some(fault) = &self.fault
			&& m.lens
		{
			m.status.clone_from(fault);
		}

		let dash_key = (m.waiting, self.tg_epoch, m.battery, m.online, now / 60_000);
		let refresh_dash = self.hud.view == HudView::Dashboard
			|| self.dash_at.is_none_or(|t| t.elapsed() >= WIDGET_CACHE_TTL)
			|| self.dash_key != dash_key;
		if refresh_dash {
			self.dash = g2_dashboard::collect_hud(
				app,
				m.waiting,
				&self.hud.tg_notices,
				m.battery,
				m.online,
				now,
			);
			self.dash_at = Some(now_inst);
			self.dash_key = dash_key;
			self.widget_summary = WidgetSummary {
				title:   self.dash.widget_title.clone(),
				summary: self.dash.summary.clone(),
				detail:  self.dash.detail.clone(),
			};
		}
		self.limits_pages = self.dash.pages();
		if self.hud.limits_page >= self.limits_pages {
			self.hud.limits_page = self.limits_pages.saturating_sub(1);
		}

		let mut non_toast_title: Option<String> = None;
		let hud_mode = if dictation {
			"pulse"
		} else {
			match self.hud.view {
				HudView::Dashboard => {
					let (left, page, pages) = self.dash.page_lines(self.hud.limits_page);
					let base_title = if m.live {
						format!(
							"TERN · CALL {:02}:{:02}",
							m.elapsed_sec / 60,
							m.elapsed_sec % 60
						)
					} else if m.online {
						String::from("TERN · LIVE")
					} else {
						String::from("TERN · OFFLINE")
					};
					non_toast_title = Some(base_title.clone());
					m.title = self
						.hud
						.toast_banner(now, false, m.speaking)
						.unwrap_or(base_title);
					m.lines = left;
					m.right_lines = self.dash.right_lines.clone();
					m.page = page;
					m.pages = pages;
					m.review = false;
					m.list = true;
					m.footer = if m.live {
						if m.muted {
							"● CALL (MUTE) · Hold: PTT"
						} else {
							"● CALL · Hold: Мик"
						}
					} else if m.waiting > 0 {
						"Tap: Очередь · Hold: Вид"
					} else {
						"Tap: Обновить · Hold: Вид"
					}
					.into();
					"dashboard"
				},
				HudView::Queue => {
					// Keep queue snapshot content from Driver::compose / content()
					m.right_lines.clear();
					non_toast_title = Some(m.title.clone());
					if let Some(banner) = self.hud.toast_banner(now, m.review, m.speaking) {
						m.title = banner;
					}
					m.footer = if m.review {
						"Tap: Подтвердить · 2×: Назад"
					} else if m.list {
						"Tap: Открыть · Hold: Вид"
					} else {
						"Tap: Выбрать · 2×: Назад"
					}
					.into();
					"queue"
				},
				HudView::Call => {
					m.right_lines.clear();
					if !m.live {
						m.title = "CARLY · Звонок".into();
						let hint = if !m.status.is_empty() {
							m.status.clone()
						} else if m.online {
							"Готова к голосовому звонку".into()
						} else {
							"Подключите компьютер в Tern".into()
						};
						m.lines = display::wrap_lines(&hint, 36).into_iter().take(3).collect();
						m.lines.push("Tap: Начать звонок".into());
						m.page = 1;
						m.pages = 1;
						m.review = false;
						m.footer = "Tap: Старт · 2×: Дашборд".into();
					} else if m.review {
						m.footer = "Tap: Подтвердить · 2×: Назад".into();
					} else {
						let clock = format!("{:02}:{:02}", m.elapsed_sec / 60, m.elapsed_sec % 60);
						m.title = format!("CARLY · {}  {clock}", if m.muted { "MUTE" } else if m.speaking { "SPEAK" } else { "LIVE" });
						let mut body = Vec::new();
						if !m.transcript.is_empty() {
							body.extend(display::wrap_lines(&format!("> {}", m.transcript), 36));
						}
						if !m.answer.is_empty() {
							body.extend(display::wrap_lines(&m.answer, 36));
						}
						if body.is_empty() {
							body.push(m.status.clone());
						}
						let pages = body.len().div_ceil(4).max(1);
						self.hud.call_scroll = self.hud.call_scroll.min(pages - 1);
						m.lines = body
							.into_iter()
							.skip(self.hud.call_scroll * 4)
							.take(4)
							.collect();
						m.page = self.hud.call_scroll + 1;
						m.pages = pages;
						m.footer = if m.speaking {
							"Tap: Перебить · Hold: Мик"
						} else if m.muted {
							"Hold: PTT · 2×: Дашборд"
						} else if m.waiting > 0 {
							"Tap: Очередь · Hold: Мик"
						} else {
							"Hold: Мик · 2×: Дашборд"
						}
						.into();
					}
					"call"
				},
				HudView::Telegram => {
					self.hud.render_telegram(m, self.tg_enabled, now);
					"telegram"
				},
			}
		};

		let show = m.wearing && m.lens;
		let frame_mode = if show { hud_mode } else { "idle" };
		let hud_data: Option<HudData> = if show {
			if dictation {
				let mut h = self.dash.hud.clone();
				h.kind = String::from("voice_dictate");
				h.voice = Some(HudVoice {
					chat:        m.target.clone(),
					stage:       String::from("dictating"),
					elapsed_sec: m.elapsed_sec as u32,
					text:        m.lines.first().cloned().unwrap_or_default(),
				});
				Some(h)
			} else {
				match self.hud.view {
					HudView::Dashboard => Some(self.dash.hud.clone()),
					HudView::Queue => {
						let mut h = self.dash.hud.clone();
						h.kind = String::from("queue");
						Some(h)
					},
					HudView::Call => {
						let mut h = self.dash.hud.clone();
						h.kind = String::from("call");
						Some(h)
					},
					HudView::Telegram => Some(self.hud.build_telegram_hud(
						self.dash.hud.clone(),
						self.tg_enabled,
						now,
					)),
				}
			}
		} else {
			None
		};
		let (tg_depth, tg_cursor, tg_reply_stage, tg_review) = self.hud.tg_state_key();
		let ik = (
			frame_mode.to_owned(),
			show && m.review,
			m.list,
			m.live,
			m.page,
			snapshot.revision,
			tg_depth,
			tg_cursor,
			tg_reply_stage,
			tg_review,
		);
		let interaction_changed = self.interaction_key.as_ref() != Some(&ik);
		if interaction_changed {
			self.interaction_epoch = self.interaction_epoch.saturating_add(1).max(1);
			self.interaction_key = Some(ik);
			self.recent_revs.clear();
		}

		let mut page = m.projection();
		// Never let raw AyuGram/Telegram text leave the phone over QUIC.
		scrub_telegram_projection(&mut page, hud_mode, non_toast_title.as_deref());
		// Never flood the host link at the audio callback rate.
		page.level = page.level / 20 * 20;

		let frame_changed = self.last_bridge.as_ref().is_none_or(|(prev, ..)| {
			prev.mode != frame_mode
				|| prev.interaction_epoch != self.interaction_epoch
				|| prev.review != (show && m.review)
				|| prev.page != m.page
				|| prev.pages != m.pages
				|| (show
					&& (prev.title != m.title
						|| prev.lines != m.lines
						|| prev.right_lines != m.right_lines
						|| prev.footer != m.footer
						|| prev.hud != hud_data))
		});
		let page_changed = self.queue_rev != snapshot.revision
			|| self.previous.as_ref().is_none_or(|prev| {
				prev.live != page.live
					|| prev.muted != page.muted
					|| prev.wearing != page.wearing
					|| prev.lens != page.lens
					|| prev.paired != page.paired
					|| prev.ring != page.ring
					|| prev.battery != page.battery
					|| prev.target != page.target
					|| prev.page != page.page
					|| prev.review != page.review
					|| prev.title != page.title
					|| prev.lines != page.lines
					|| prev.right_lines != page.right_lines
					|| prev.footer != page.footer
					|| prev.telegram_unread != page.telegram_unread
			});
		let changed = interaction_changed || frame_changed || page_changed;
		if changed || self.revision == 0 {
			self.revision = self.revision.saturating_add(1).max(now);
			if !self.recent_revs.contains(&self.revision) {
				if self.recent_revs.len() >= RECENT_REV_CAP {
					self.recent_revs.pop_front();
				}
				self.recent_revs.push_back(self.revision);
			}
		}
		self.queue_rev = snapshot.revision;

		if let Some(bridge) = &self.bridge {
			let alert = if m.lens && !m.wearing && !dictation && !m.live {
				snapshot.alert.as_deref()
			} else {
				None
			};
			let needs_present = frame_changed
				|| self.last_bridge.as_ref().is_none_or(|(_, waiting, prev_alert, prev_widget)| {
					*waiting != m.waiting
						|| prev_alert.as_deref() != alert
						|| prev_widget != &self.widget_summary
				});
			if needs_present {
				let frame = Frame {
					revision:          self.revision,
					interaction_epoch: self.interaction_epoch,
					mode:              frame_mode.into(),
					title:             if show { m.title.clone() } else { String::new() },
					lines:             if show { m.lines.clone() } else { Vec::new() },
					right_lines:       if show { m.right_lines.clone() } else { Vec::new() },
					footer:            if show { m.footer.clone() } else { String::new() },
					review:            show && m.review,
					page:              m.page,
					pages:             m.pages,
					hud:               hud_data,
				};
				bridge.present(frame.clone(), m.waiting, alert, self.widget_summary.clone());
				self.last_bridge = Some((
					frame,
					m.waiting,
					alert.map(str::to_owned),
					self.widget_summary.clone(),
				));
				self.last_bridge_at = Some(now_inst);
			} else if self
				.last_bridge_at
				.is_none_or(|t| t.elapsed() >= BRIDGE_KEEPALIVE)
			{
				if !bridge.touch()
					&& let Some((frame, waiting, prev_alert, widget)) = &self.last_bridge
				{
					bridge.present(frame.clone(), *waiting, prev_alert.as_deref(), widget.clone());
				}
				self.last_bridge_at = Some(now_inst);
			}
		}

		if self.previous.as_ref() != Some(&page)
			&& (page_changed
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
				self.last_sent = Some(now_inst);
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
				if let Some(link) = &self.link {
					link.voice_stop();
				}
				self.finish("Звонок завершён");
			},
			Action::Mute(on) if self.started.is_some() => {
				audio::mute(on);
				if let Some(link) = &self.link {
					link.voice_mute(on);
				}
				if on && let Some(call) = &mut self.phone.call {
					call.codec.clear_capture();
				}
				self.phone.audio = audio::status();
			},
			Action::Silence if self.started.is_some() => {
				audio::flush();
				if let Some(link) = &self.link {
					link.voice_interrupt();
				}
			},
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
				audio::telegram_active(false);
				self.phone.tg_active = false;
				audio::clear_telegram();
				self.phone.hud.clear_telegram();
				self.phone.tg_epoch = None;
				self.phone.bridge = None;
				self.phone.last_bridge = None;
				self.phone.last_bridge_at = None;
				self.phone.recent_revs.clear();
				self.phone.fault = None;
				self.notice.clear();
				app.session.settings.carly.g2_lens = false;
				app.session.save_settings();
			},
			Action::OpenTelegramSettings => {
				self.phone.last_tg_poll = None;
				if !audio::open_telegram_settings() {
					self.notice = "Не удалось открыть настройки уведомлений".into();
				}
			},
			Action::CopyBridgeUrl => {
				self.notice = if audio::copy_even("http://127.0.0.1:47621") {
					"Адрес 127.0.0.1:47621 скопирован"
				} else {
					"Не удалось скопировать адрес"
				}
				.into();
			},
			_ => {},
		}
	}

	fn begin_phone(&mut self, app: &mut Tern) -> Result<(), String> {
		let host = self.host.ok_or("Подключи компьютер в Tern")?;
		if self.link.is_none() {
			return Err("Нет активной сессии с ПК".into());
		}
		let codec = OpusCodec::new()?;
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
		let mut voice_started = false;
		if held && let Some(link) = &self.link {
			link.voice_start(&app.session.settings.carly.voice);
			voice_started = true;
		}
		self.started = Some(Instant::now());
		self.phone.call = Some(Call {
			host,
			claiming: (!held).then(Instant::now),
			epoch: status.epoch,
			voice_started,
			codec,
			phase: String::from("connecting"),
		});
		self.phone.audio = status;
		self.phone.last_draft = None;
		self.phone.last_full = None;
		self.phone.hud.view = HudView::Call;
		self.phone.hud.call_scroll = 0;
		self.notice.clear();
		self.queue.list(app, now_ms());
		Ok(())
	}

	/// 20 ms audio fast-path: drains mic PCM → Opus → host and batches all
	/// downstream Opus → PCM → single `write_playback` JNI call without
	/// running `audio::status()`, `queue.refresh()`, `dashboard::collect()`,
	/// `bridge.present()`, or `g2_ui::sync()`. Returns `true` when a full sync
	/// is due (every 200 ms or immediately on discrete events/gestures).
	pub(super) fn pump_voice_fast(&mut self, _app: &mut Tern) -> bool {
		self.phone.last = Some(Instant::now());
		let events = self.drain_voice_events();
		self.pump_voice_audio();
		if events || self.started.is_none() {
			return true;
		}
		if self
			.phone
			.call
			.as_ref()
			.is_none_or(|c| !c.voice_started || c.claiming.is_some())
		{
			return true;
		}
		if self.link.as_ref().is_some_and(OmpSession::has_lens) {
			return true;
		}
		if self.phone.bridge.as_ref().is_some_and(Bridge::take_dirty) {
			return true;
		}
		self.phone
			.last_full
			.is_none_or(|t| t.elapsed() >= FULL_CALL_SYNC)
	}

	pub(super) fn advance_phone(&mut self, app: &mut Tern) {
		self.phone.configure(app);
		if self.started.is_some() {
			self.pump_voice(app);
		}
		self.drain_ayugram_draft_replies();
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
					self.act(app, action);
					return;
				},
				_ => {},
			}
		}
		let Some((revision, gesture, source, index)) =
			self.phone.bridge.as_ref().and_then(Bridge::take_gesture)
		else {
			return;
		};
		if !self.phone.recent_revs.contains(&revision) || !app.session.settings.carly.g2_lens {
			return;
		}
		let snap = self.queue.current();
		let ctx = GestureCtx {
			live:         self.started.is_some(),
			muted:        self.phone.audio.muted,
			speaking:     self.phone.audio.speaking
				|| self
					.phone
					.call
					.as_ref()
					.is_some_and(|c| c.phase == "speaking"),
			waiting:      snap.waiting,
			list:         snap.list,
			review:       snap.review,
			reading:      self.reading.is_some(),
			limits_pages: self.phone.limits_pages.max(1),
			now_ms:       now_ms(),
		};
		let cmd = self.phone.hud.on_gesture(&gesture, &source, index, ctx);
		self.run_hud_cmd(app, cmd);
	}

	fn run_hud_cmd(&mut self, app: &mut Tern, cmd: HudCmd) {
		match cmd {
			HudCmd::None => {},
			HudCmd::StartCall => self.act(app, Action::Start),
			HudCmd::EndCall => self.act(app, Action::End),
			HudCmd::Mute(on) => self.act(app, Action::Mute(on)),
			HudCmd::Interrupt => self.act(app, Action::Silence),
			HudCmd::RefreshLimits => {
				self.phone.dash_at = None;
				if !g2_dashboard::refresh_limits(app) {
					self.notice = "Нет плагина ai-limits".into();
				}
			},
			HudCmd::QueueList => {
				self.reading = None;
				self.queue.list(app, now_ms());
			},
			HudCmd::QueueOpenSelected => {
				self.reading = None;
				let effect = self.queue.open_selected(app, now_ms());
				self.apply_effect(app, effect);
			},
			HudCmd::QueueConfirm => {
				self.reading = None;
				let effect = self.queue.confirm(app, now_ms());
				self.apply_effect(app, effect);
			},
			HudCmd::QueueBack => {
				self.reading = None;
				self.queue.back(app, now_ms());
			},
			HudCmd::QueueStep(down) => {
				self.queue.step(app, down, now_ms());
			},
			HudCmd::StepReading(down) => {
				if let Some(reading) = &mut self.reading {
					reading.step(down);
				}
			},
			HudCmd::ClearReading => {
				self.reading = None;
			},
			HudCmd::TgReplyStart { chat, .. } => {
				let host = self
					.host
					.map(|(id, _)| id)
					.unwrap_or_else(|| app.session.current_host());
				if let Err(err) = phone_voice::start_g2_reply(app, host, &chat) {
					let cmd = self.phone.hud.on_reply_stt(Err(err), now_ms());
					self.run_hud_cmd(app, cmd);
				}
			},
			HudCmd::TgReplyFinish => {
				if !phone_voice::finish_g2_reply(app) {
					self.on_tg_reply_stt(app, Ok(String::new()));
				}
			},
			HudCmd::TgReplyCancel => {
				phone_voice::cancel_g2_reply(app);
			},
			HudCmd::TgReplySend { notice_id, chat, text } => {
				let now = now_ms();
				if audio::reply_notice(&notice_id, &text) {
					self.phone
						.hud
						.set_reply_feedback(format!("Отправлено › {chat}"), now);
					self.phone.tg_epoch = None;
				} else {
					// Notification expired or has no RemoteInput: never drop dictated text!
					self.save_tg_draft(notice_id, chat, text, now);
				}
			},
			HudCmd::TgReplyDraft { notice_id, chat, text } => {
				self.save_tg_draft(notice_id, chat, text, now_ms());
			},
		}
	}

	pub(super) fn on_tg_reply_stt(&mut self, app: &mut Tern, result: Result<String, String>) {
		let cmd = self.phone.hud.on_reply_stt(result, now_ms());
		self.run_hud_cmd(app, cmd);
	}

	fn save_tg_draft(&mut self, notice_id: String, chat: String, text: String, now: u64) {
		if let Some(link) = &self.link {
			self.phone.next_draft_ticket = self.phone.next_draft_ticket.wrapping_add(1).max(1);
			let ticket = self.phone.next_draft_ticket;
			link.save_ayugram_draft(ticket, &chat, &text);
			self.phone.pending_drafts.push(PendingCloudDraft {
				ticket,
				notice_id,
				chat: chat.clone(),
				text,
			});
			self.phone
				.hud
				.set_reply_feedback(format!("Черновик › {chat}"), now);
		} else {
			let ok = audio::open_draft(&notice_id, &text);
			let msg = if ok {
				format!("Черновик (буфер) › {chat}")
			} else {
				String::from("Не удалось сохранить черновик")
			};
			self.phone.hud.set_reply_feedback(msg, now);
		}
	}

	fn drain_ayugram_draft_replies(&mut self) {
		let Some(link) = &self.link else {
			if !self.phone.pending_drafts.is_empty() {
				let now = now_ms();
				for pending in self.phone.pending_drafts.drain(..) {
					let _ = audio::open_draft(&pending.notice_id, &pending.text);
					self.phone
						.hud
						.set_reply_feedback(format!("Черновик (буфер) › {}", pending.chat), now);
				}
			}
			return;
		};
		while let Some((ticket, res)) = link.take_ayugram_draft() {
			let Some(pos) = self
				.phone
				.pending_drafts
				.iter()
				.position(|p| p.ticket == ticket)
			else {
				continue;
			};
			let pending = self.phone.pending_drafts.remove(pos);
			let now = now_ms();
			match res {
				Ok(matched) => {
					self.phone
						.hud
						.set_reply_feedback(format!("Черновик › {matched}"), now);
				},
				Err(_) => {
					let ok = audio::open_draft(&pending.notice_id, &pending.text);
					let msg = if ok {
						format!("Черновик (буфер) › {}", pending.chat)
					} else {
						String::from("Не удалось сохранить черновик")
					};
					self.phone.hud.set_reply_feedback(msg, now);
				},
			}
		}
	}

	fn drain_voice_events(&mut self) -> bool {
		let Some(link) = &self.link else {
			return false;
		};
		let mut any = false;
		while let Some(event) = link.take_voice_event() {
			any = true;
			match event {
				VoiceBridgeEvent::Phase(phase) => {
					if let Some(call) = &mut self.phone.call {
						call.phase = phase;
					}
				},
				VoiceBridgeEvent::Heard(text, _is_final) => {
					let clean = text.trim();
					if !clean.is_empty() {
						self.transcript = clean.to_owned();
						self.phone.hud.call_scroll = 0;
					}
				},
				VoiceBridgeEvent::Said(text, _is_final) => {
					let clean = text.trim();
					if !clean.is_empty() {
						self.reply = clean.to_owned();
						self.phone.hud.call_scroll = 0;
					}
				},
				VoiceBridgeEvent::Ended(reason) => {
					audio::end();
					self.finish(reason.as_deref().unwrap_or("Звонок завершён"));
					return true;
				},
			}
		}
		any
	}

	fn pump_voice_audio(&mut self) {
		let (Some(call), Some(link)) = (&mut self.phone.call, &self.link) else {
			return;
		};
		if !call.voice_started {
			return;
		}
		// 1. Encode captured 48 kHz mono 20 ms PCM frames → Opus → host bridge.
		if !self.phone.audio.muted && !self.phone.audio.silenced {
			if let Some(mut pcm) = audio::take_frames() {
				for packet in call.codec.encode_pcm(&pcm) {
					link.send_voice_opus(packet);
				}
				pcm.fill(0);
			}
		} else {
			call.codec.clear_capture();
		}

		// 2. Decode ALL queued downstream 20 ms Opus packets into one contiguous
		//    PCM batch → ONE audio::write_playback(&batch) JNI call.
		let mut batch = Vec::new();
		while let Some(packet) = link.take_voice_opus() {
			if let Some(pcm) = call.codec.decode_opus(&packet) {
				batch.extend_from_slice(&pcm);
			}
		}
		if !batch.is_empty() {
			audio::write_playback(&batch);
		}
	}

	fn pump_voice(&mut self, app: &mut Tern) {
		let Some(call) = &mut self.phone.call else {
			return;
		};
		let status = audio::status();
		if !status.active || call.epoch != status.epoch {
			if let Some(link) = &self.link {
				link.voice_stop();
			}
			self.finish(status.error.as_deref().unwrap_or("Звонок завершён"));
			return;
		}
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
			if let Some(link) = &self.link {
				link.voice_stop();
			}
			let reason = if call.claiming.is_some() {
				"Не удалось подключить Carly · звонок завершён"
			} else {
				"Потеряна связь с ПК · звонок завершён"
			};
			self.finish(reason);
			return;
		}
		call.claiming = None;
		self.phone.audio = status;

		let Some(link) = &self.link else {
			audio::end();
			self.finish("Потеряна связь с ПК · звонок завершён");
			return;
		};

		if !call.voice_started {
			link.voice_start(&app.session.settings.carly.voice);
			call.voice_started = true;
		}

		let _ = self.drain_voice_events();
		if self.started.is_none() {
			return;
		}
		self.pump_voice_audio();
	}
}
