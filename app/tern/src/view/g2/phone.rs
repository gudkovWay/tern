//! Android call & Even G2 HUD controller.
//!
//! Full-duplex 48 kHz mono 20 ms Opus audio streams directly over the active
//! host's `OmpSession` (`voice_start`/`voice_mute`/`voice_stop`/`voice_interrupt`
//! + `send_voice_opus`/`take_voice_opus`/`take_voice_event`). Separate 16 kHz
//! mono PCM16LE G2 PTT audio (`POST /audio`) feeds host GigaAM STT strictly
//! serialized against an active 48 kHz Carly call.

use std::{
	collections::VecDeque,
	time::{Duration, Instant},
};

use stencil_platform::android_bridge::{self, VoiceCallStartError};
use tern_carly::coordinator::{ProposalStatus, VoicePurpose};

use super::{
	Action, Capability, Driver, Message, Model, OmpSession, Snapshot, Tern,
	audio::OpusCodec,
	bridge::{
		AudioPolicy, Bridge, Frame, G2AudioEvent, HudData, HudVoice, LedgerStatus, ListItem,
		WidgetSummary,
	},
	carly,
	display::{
		self,
		hud::{GestureCtx, Hud, HudCmd, HudView, NoticeLevel, ReplyPhase, menu_items, recording_status},
	},
	now_ms, scrub_telegram_projection,
	runtime::{self, AndroidDetach, AudioOwner, Destination, GestureEnv, HoldState, InputEffects},
};
use crate::{
	daemon::omp::VoiceBridgeEvent,
	session::hosts::HostId,
	view::{g2_audio as audio, g2_dashboard, phone_voice},
};

use super::replay::{self, Clip, Target, record::Request as Capture};

struct Call {
	host:              (HostId, u64),
	claiming:          Option<Instant>,
	epoch:             u64,
	voice_started:     bool,
	voice_started_at:  Option<Instant>,
	phase_received:    bool,
	playback_flushed:  bool,
	private_audio_was: bool,
	codec:             OpusCodec,
	playback:          Vec<u8>,
	received:          u64,
	blocked:           u64,
	decode_errors:     u64,
	phase:             String,
	briefing_purpose:  Option<VoicePurpose>,
}

const TG_ENABLED_TTL: Duration = Duration::from_secs(30);
const FULL_CALL_SYNC: Duration = Duration::from_millis(200);
const WIDGET_CACHE_TTL: Duration = Duration::from_secs(5);
const BRIDGE_KEEPALIVE: Duration = Duration::from_secs(2);
const CALL_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const RECENT_REV_CAP: usize = 6;

struct PendingCloudDraft {
	ticket:    u64,
	notice_id: String,
	chat:      String,
	text:      String,
}

#[derive(Default)]
pub(super) struct Phone {
	pub(super) viewer_open: bool,
	transfer: Option<(u64, Instant)>,
	last_capture: Option<(String, Instant)>,
	viewer_status: String,
	bridge:            Option<Bridge>,
	recovery:          bool,
	last_release_ack:  Option<Instant>,
	fault:             Option<String>,
	last_full:         Option<Instant>,
	call:              Option<Call>,
	audio:             audio::Status,
	last_level:        Option<(u64, u64, Instant)>,
	last_draft:        Option<(u64, String, Instant)>,
	hud:               Hud,
	previous:          Option<Model>,
	desktop_revision:  u64,
	revision:          u64,
	interaction_epoch: u64,
	presented_call:    Option<u64>,
	presented_learn:   Option<(u64, u8, usize, usize)>,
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
	session_tracker:   g2_dashboard::SessionTracker,
	dash:              g2_dashboard::Dashboard,
	dash_at:           Option<Instant>,
	dash_key:          (usize, Option<u64>, Option<u8>, bool, u64),
	widget_summary:    WidgetSummary,
	session:           HoldState,
	hold_since:        Option<Instant>,
	call_link:         Option<OmpSession>,
	last_bridge:        Option<(Frame, usize, Option<String>, WidgetSummary)>,
	last_bridge_at:    Option<Instant>,
	next_draft_ticket: u64,
	pending_drafts:    Vec<PendingCloudDraft>,
	offered_briefings: Vec<(String, u64)>,
}

fn format_call_start_error(raw: &str) -> String {
	match android_bridge::parse_voice_call_start(raw) {
		Ok(()) => String::new(),
		Err(VoiceCallStartError::BackgroundLocked) => {
			String::from("Android заблокировал старт микрофона из фона — откройте Tern")
		},
		Err(VoiceCallStartError::NoMicPermission) => {
			String::from("Нет доступа к микрофону — разрешите в настройках Android")
		},
		Err(VoiceCallStartError::AlreadyActive) => String::from("Звонок Carly уже активен"),
		Err(VoiceCallStartError::AudioUnavailable(detail)) => {
			if detail.is_empty() || detail == "audio_unavailable" {
				String::from("Аудиоустройство недоступно")
			} else {
				detail
			}
		},
	}
}

impl Phone {
	pub(super) fn audio_busy(&self) -> bool {
		!matches!(self.session.owner, AudioOwner::Idle | AudioOwner::Dictation(_))
	}

	pub(super) fn active_briefing_offer(&self) -> Option<display::BriefingOffer> {
		self.hud.briefing_offer.clone()
	}

	pub(super) fn mark_briefing_offered(&mut self, proposal_id: String, revision: u64) {
		if !self
			.offered_briefings
			.iter()
			.any(|(id, rev)| id == &proposal_id && *rev == revision)
		{
			if self.offered_briefings.len() >= 64 {
				self.offered_briefings.remove(0);
			}
			self.offered_briefings.push((proposal_id, revision));
		}
	}

	pub(super) fn dismiss_briefing_offer(&mut self) {
		if let Some(offer) = self.hud.briefing_offer.clone() {
			self.mark_briefing_offered(offer.proposal_id, offer.revision);
		}
		self.hud.clear_briefing_offer();
		self.last_full = None;
	}

	/// Programmatically opens the dedicated Even G2 Learn review session.
	#[allow(dead_code)]
	pub(super) fn open_learn_session(&mut self) {
		self.hud.open_learn_session_default(now_ms() as i64);
		self.last_full = None;
	}

	pub(super) fn draft(&mut self, capture: u64, target: String) {
		self.last_draft = Some((capture, target, Instant::now()));
		self.last_full = None;
	}

	pub(super) fn cadence(&self, live: bool) -> Option<Duration> {
		if live { return Some(Duration::from_millis(20)); }
		(self.viewer_open || self.bridge.is_some() || self.last_draft.is_some() || self.transfer.is_some())
			.then_some(Duration::from_millis(450))
	}

	pub(super) fn enable_lens(&mut self, enabled: bool) {
		self.fault = None;
		self.recovery = false;
		if enabled {
			self.last_tg_poll = None;
			if android_bridge::has_widget_relay_config() {
				android_bridge::push_widget_relay_now();
			}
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
			self.reset_input();
			self.recent_revs.clear();
		}
	}

	pub(super) fn configure(&mut self, app: &Tern) {
		if app.session.settings.carly.g2_lens
			&& self.bridge.is_none()
			&& self.fault.is_none()
			&& !app.session.ephemeral()
		{
			let wake = stencil_thread::Wake::Later(runtime::DEVICE.lock().wake.clone());
			match Bridge::open(wake) {
				Ok(bridge) => self.bridge = Some(bridge),
				Err(reason) => self.fault = Some(format!("Нет связи с Even Hub: {reason}")),
			}
		}
	}

	pub(super) fn detach(&mut self) -> AndroidDetach {
		self.viewer_open = false;
		let effects = self.session.detach(
			&mut self.hud,
			self.call.is_some(),
			self.call_link.is_some(),
			&mut self.quiet,
		);
		if let Some(bridge) = &self.bridge {
			if let Some(id) = &effects.input.cancel_hold_audio {
				bridge.cancel_audio(id);
			}
			bridge.detach();
		}
		if effects.input.restore_mute
			&& let Some(call) = &mut self.call
		{
			call.codec.clear_capture();
		}
		self.hold_since = None;
		self.interaction_key = None;
		self.recent_revs.clear();
		if self.transfer.take().is_some() {
			self.viewer_status = "Связь с ПК потеряна · получение не подтверждено".into();
		}
		self.previous = None;
		self.last_sent = None;
		self.last_bridge = None;
		self.last_bridge_at = None;
		self.pending_drafts.clear();
		self.call = None;
		self.audio = audio::Status::default();
		self.presented_call = None;
		self.last_full = None;
		let call_link = self.call_link.take();
		AndroidDetach { effects, call_link }
	}

	pub(super) fn disconnect(&mut self) {
		self.reset_input();
		self.interaction_key = None;
		self.recent_revs.clear();
		if self.transfer.take().is_some() {
			self.viewer_status = "Связь с ПК потеряна · получение не подтверждено".into();
		}
		self.previous = None;
		self.last_sent = None;
	}

	pub(super) fn finish(&mut self) {
		self.call_link = None;
		self.session.owner = AudioOwner::Idle;
		self.session.hold = None;
		self.session.hold_origin = None;
		self.hold_since = None;
		self.call = None;
		self.audio = audio::Status::default();
		self.hud.ptt_active = false;
		self.last_full = None;
	}

	fn apply_input_effects(&mut self, effects: InputEffects) {
		if effects.restore_mute {
			audio::mute(true);
			if let Some(link) = &self.call_link { link.voice_mute(true); }
			if let Some(call) = &mut self.call { call.codec.clear_capture(); }
			self.audio = audio::status();
		}
		if let Some(bridge) = &self.bridge
			&& let Some(id) = &effects.cancel_hold_audio
		{
			bridge.cancel_audio(id);
		}
	}

	fn reset_input(&mut self) {
		let effects = self.session.reset_input(&mut self.hud, true);
		self.hold_since = None;
		self.apply_input_effects(effects);
	}

	fn cancel_reply_hold(&mut self) {
		let effects = self.session.reset_input(&mut self.hud, false);
		self.hold_since = None;
		self.apply_input_effects(effects);
	}

	pub(super) fn complete(&self, id: &str, status: LedgerStatus) {
		if let Some(bridge) = &self.bridge {
			bridge.record_command_status(id, status, self.revision, None);
		}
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
		self.last_full = Some(now_inst);
		let now = now_ms();
		m.online = link.is_some() || carly::call_host(app).is_some_and(|(_, held)| held);

		if let Some(bridge) = &self.bridge {
			let status = bridge.status();
			m.paired = status.paired;
			m.plugin_version = status.plugin_version;
			m.recovery = self.recovery;
			if status.ready
				&& let Some(version) = m.plugin_version.as_deref()
				&& self.last_release_ack.is_none_or(|t| t.elapsed() >= Duration::from_secs(6))
			{
				audio::report_release(version, status.seen);
				self.last_release_ack = Some(now_inst);
			}
			m.battery = status.battery;
			m.ring = status.ring;
			if !status.pin.is_empty() {
				m.pin = status.pin;
			}
			// Verify glasses are truly worn (not merely connected in case/off).
			m.wearing = m.lens && status.ready && status.wear == "worn";
			m.wear = if !m.lens {
				"Выключены"
			} else if !status.paired {
				"Не подключены"
			} else {
				match status.wear.as_str() {
					"worn" if status.ready => "Надеты",
					"off" if status.ready => "Подключены",
					"worn" | "off" => "Подключение…",
					"case" => "В футляре",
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

		if !m.wearing && (self.hud.ptt_active || !matches!(self.session.owner, AudioOwner::Call(_))) {
			self.reset_input();
		}
		if matches!(self.session.owner, AudioOwner::Idle | AudioOwner::Dictation(_)) {
			self.session.owner = phone_voice::dictation_capture(app).map_or(AudioOwner::Idle, AudioOwner::Dictation);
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
		// M0.3: Silence Android notices ONLY during an active live call or active
		// voice dictation — NEVER merely because Even G2 (`m.lens`) is enabled!
		let quiet = m.live || dictation || phone_voice::active(app);
		if quiet != self.quiet {
			audio::quiet_notices(quiet);
			self.quiet = quiet;
		}

		// Evaluate strict proactive voice briefing offer gate:
		// NeedsApproval|Blocked|Failed proposal + glasses truly worn + personal
		// headset connected + no active call/PTT/dictation + not quiet hours +
		// not already offered for (proposal_id, rev).
		let briefing_gate = display::BriefingGateInput {
			glasses_worn:         m.wearing,
			has_personal_headset: android_bridge::has_personal_headset(),
			call_active:          m.live,
			ptt_active:           self.hud.ptt_active,
			audio_busy:           self.audio_busy(),
			phone_voice_active:   phone_voice::active(app),
			quiet_hours:          display::is_quiet_hours(stencil_time::clock::now()),
		};
		let pending_proposals = carly::hub::pending_proposals(app);
		if let Some(active_offer) = self.hud.briefing_offer.clone() {
			let still_pending = pending_proposals.iter().any(|p| {
				p.id == active_offer.proposal_id
					&& p.rev == active_offer.revision
					&& p.status == ProposalStatus::Pending
			});
			let gate_still_ok = briefing_gate.glasses_worn
				&& briefing_gate.has_personal_headset
				&& !briefing_gate.call_active
				&& !briefing_gate.ptt_active
				&& !briefing_gate.audio_busy
				&& !briefing_gate.phone_voice_active
				&& !briefing_gate.quiet_hours;
			if !still_pending || !gate_still_ok {
				self.hud.clear_briefing_offer();
			}
		} else if let Some(offer) =
			display::select_briefing_offer(pending_proposals, &self.offered_briefings, briefing_gate)
		{
			self.mark_briefing_offered(offer.proposal_id.clone(), offer.revision);
			self.hud.present_briefing_offer(offer);
		}

		let private_audio_ok = self.audio.playback_allowed();
		if m.live {
			let phase = self
				.call
				.as_ref()
				.map(|c| c.phase.as_str())
				.unwrap_or("connecting");
			let connect_stalled = self.call.as_ref().is_some_and(|c| {
				c.voice_started
					&& !c.phase_received
					&& c.voice_started_at
						.is_some_and(|at| at.elapsed() >= CALL_CONNECT_TIMEOUT)
			});
			m.muted = self.audio.muted;
			m.speaking = private_audio_ok && (self.audio.speaking || phase == "speaking");
			m.recording = !self.audio.muted && !self.audio.silenced && self.audio.captured_ms > 0;
			m.level = display::level(self.audio.level);
			if m.status.is_empty() {
				m.status = if self.audio.headset_dropped {
					"Гарнитура отключена · текст на G2"
				} else if !private_audio_ok {
					"Только текст на G2 (нет гарнитуры)"
				} else if connect_stalled {
					"ПК не отвечает на звонок Carly (проверьте демон ПК)"
				} else if m.muted {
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
			|| self.hud.view == HudView::Sessions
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
				&mut self.session_tracker,
			);
			self.dash_at = Some(now_inst);
			self.dash_key = dash_key;
			self.widget_summary = self.dash.widget.clone();
		}
		self.limits_pages = self.dash.pages();
		if self.hud.limits_page >= self.limits_pages {
			self.hud.limits_page = self.limits_pages.saturating_sub(1);
		}

		let mut non_toast_title: Option<String> = None;
		let mut list_items: Vec<ListItem> = Vec::new();
		let screen_name;
		let mut focus_id;
		let primary_action;
		let sessions_snapshot = self.dash.hud.sessions.clone();
		let focus_card = self.hud.focus_card(&sessions_snapshot, m.online, now);

		let hud_mode = if dictation {
			screen_name = String::from("dictation");
			focus_id = String::from("dictation");
			primary_action = String::from("dictate");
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
					} else {
						"Свайп: выбор"
					}
					.into();
					list_items = self.hud.home_list_items(m.waiting, sessions_snapshot.len());
					screen_name = String::from("home");
					focus_id = list_items
						.first()
						.map(|i| i.id.clone())
						.unwrap_or_else(|| String::from("home"));
					primary_action = String::from("open");
					"dashboard"
				},
				HudView::Queue => {
					m.right_lines.clear();
					non_toast_title = Some(m.title.clone());
					if let Some(banner) = self.hud.toast_banner(now, m.review, m.speaking) {
						m.title = banner;
					}
					m.footer = if m.review {
						"1×: Подтвердить · 2×: Назад"
					} else if m.list {
						"1×: Открыть · 2×: Домой"
					} else {
						"1×: Выбрать · 2×: Назад"
					}
					.into();
					screen_name = if m.list {
						String::from("queue")
					} else {
						String::from("question")
					};
					focus_id = if m.review { format!("review:{}", snapshot.revision) } else {
						format!("queue:{}", snapshot.revision)
					};
					primary_action = if m.review {
						String::from("confirm")
					} else {
						String::from("open")
					};
					list_items = runtime::queue_items(snapshot, &m.lines);
					"queue"
				},
				HudView::Sessions => {
					list_items = self.hud.render_sessions(m, &sessions_snapshot, now);
					screen_name = String::from("sessions");
					focus_id = sessions_snapshot
						.get(self.hud.sessions_cursor)
						.map(|s| format!("session:{}", s.id))
						.unwrap_or_else(|| String::from("sessions"));
					primary_action = String::from("open");
					// Keep wire `mode` inside Protocol v1+v2 MODES (`dashboard`); `screen`
					// carries `"sessions"` for Astra v3 §5!
					"dashboard"
				},
				HudView::Call => {
					m.right_lines.clear();
					screen_name = String::from("call");
					focus_id = String::from("call");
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
						m.lines.push("1×: Начать звонок".into());
						m.page = 1;
						m.pages = 1;
						m.review = false;
						m.footer = "1×: Старт · 2×: Домой".into();
						primary_action = String::from("start_call");
					} else if m.review {
						focus_id = format!("review:{}", snapshot.revision);
						m.footer = "1×: Подтвердить · 2×: Назад".into();
						primary_action = String::from("confirm");
					} else {
						let clock = format!("{:02}:{:02}", m.elapsed_sec / 60, m.elapsed_sec % 60);
						let badge = if !private_audio_ok {
							"TEXT"
						} else if m.muted {
							"MUTE"
						} else if m.speaking {
							"SPEAK"
						} else {
							"LIVE"
						};
						m.title = format!("CARLY · {badge}  {clock}");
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
							"1×: Перебить · Hold: Мик"
						} else if m.muted {
							"Hold: PTT · 2×: Домой"
						} else {
							"Hold: Мик · 2×: Домой"
						}
						.into();
						primary_action = if m.speaking {
							String::from("interrupt")
						} else {
							String::from("mute")
						};
					}
					"call"
				},
				HudView::Telegram => {
					self.hud.render_telegram(m, self.tg_enabled, now);
					if let Some(reply) = &self.hud.tg_reply {
						match &reply.phase {
							ReplyPhase::Dictating | ReplyPhase::Transcribing => {
								screen_name = String::from("dictation");
								focus_id = format!("dictation:{}", reply.notice_id);
								primary_action = String::from("dictate");
							},
							ReplyPhase::Review { .. }
							| ReplyPhase::ConfirmDictating { .. }
							| ReplyPhase::ConfirmTranscribing { .. } => {
								screen_name = String::from("review");
								focus_id = format!("review:{}", reply.notice_id);
								primary_action = String::from("review_confirm");
							},
						}
					} else {
						match &self.hud.tg_level {
							NoticeLevel::Apps => {
								screen_name = String::from("ayugram");
								focus_id = String::from("notices:apps");
								primary_action = String::from("open");
								let groups = self.hud.active_apps();
								list_items = groups
									.iter()
									.enumerate()
									.map(|(i, (app, count))| ListItem {
										id:        format!("app:{app}"),
										label:     match *app {
											"ozon" => format!("Ozon ({count})"),
											"yandex" => format!("Яндекс Go ({count})"),
											_ => format!("AyuGram ({count})"),
										},
										sub:       None,
										target_id: Some(format!("app:{app}")),
										badge:     Some(count.to_string()),
										selected:  i == self.hud.tg_app_cursor,
									})
									.collect();
							},
							NoticeLevel::Chats { app } => {
								screen_name = String::from("ayugram");
								focus_id = format!("notices:{app}");
								primary_action = String::from("open");
								let notices = self.hud.app_notices(app);
								list_items = notices
									.iter()
									.enumerate()
									.map(|(i, n)| ListItem {
										id:        format!("chat:{}", n.id),
										label:     format!(
											"{} ({})",
											n.chat_title(),
											n.message_count()
										),
										sub:       Some(g2_dashboard::relative_age(n.time_ms, now)),
										target_id: Some(format!("chat:{}", n.id)),
										badge:     Some(n.message_count().to_string()),
										selected:  i == self.hud.tg_chat_cursor,
									})
									.collect();
							},
							NoticeLevel::Thread { app, notice_id } => {
								screen_name = if app == "ayugram" {
									String::from("thread")
								} else {
									String::from("delivery")
								};
								focus_id = format!("thread:{notice_id}");
								primary_action = if app == "ayugram" {
									String::from("reply")
								} else {
									String::from("read")
								};
							},
						}
					}
					"telegram"
				},
				HudView::Learn => {
					let (items, focus, primary) = self.hud.render_learn(m);
					list_items = items;
					screen_name = String::from("learn");
					focus_id = focus;
					primary_action = primary;
					"learn"
				},
				HudView::BriefingOffer => {
					let (items, focus, primary) = self.hud.render_briefing_offer(m);
					list_items = items;
					screen_name = String::from("briefing_offer");
					focus_id = focus;
					primary_action = primary;
					"call"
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
					HudView::Sessions => Some(self.dash.hud.clone()),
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
					HudView::Learn => Some(self.hud.build_learn_hud(self.dash.hud.clone())),
					HudView::BriefingOffer => {
						let mut h = self.dash.hud.clone();
						h.kind = String::from("call");
						Some(h)
					},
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
		let call_id = self.call.as_ref().map(|call| call.epoch);
		let learn_key = (self.hud.view == HudView::Learn).then(|| self.hud.learn_state_key());
		let interaction_changed = self.presented_call != call_id
			|| self.presented_learn != learn_key
			|| self.interaction_key.as_ref() != Some(&ik)
			|| (show && self.last_bridge.as_ref().is_some_and(|(prev, ..)| {
				prev.screen != screen_name || prev.focus_id != focus_id || prev.primary_action != primary_action
					|| prev.list_items.iter().map(|r| &r.id).ne(list_items.iter().map(|r| &r.id))
			}));
		if interaction_changed {
			self.interaction_epoch = self.interaction_epoch.saturating_add(1).max(1);
			self.interaction_key = Some(ik);
			self.presented_call = call_id;
			self.presented_learn = learn_key;
			self.recent_revs.clear();
		}

		let mut page = m.projection();
		// Never let raw AyuGram/Telegram text leave the phone over QUIC.
		scrub_telegram_projection(&mut page, hud_mode, non_toast_title.as_deref());
		// Never flood the host link at the audio callback rate.
		page.level = page.level / 20 * 20;

		let audio_policy = AudioPolicy {
			ptt_allowed:         show && !m.live && (self.session.owner == AudioOwner::Idle || matches!(self.session.owner, AudioOwner::Hold { .. })),
			carly_call_active:   m.live,
			private_audio_ready: private_audio_ok,
			text_fallback:       m.live && !private_audio_ok,
			sample_rate:         16_000,
			max_duration_ms:     30_000,
			silence_timeout_ms:  8_000,
		};

		let frame_changed = self.bridge.is_some() && self.last_bridge.as_ref().is_none_or(|(prev, ..)| {
			prev.mode != frame_mode
				|| prev.screen != (if show { screen_name.as_str() } else { "idle" })
				|| prev.interaction_epoch != self.interaction_epoch
				|| prev.review != (show && m.review)
				|| prev.page != m.page
				|| prev.pages != m.pages
				|| prev.audio_policy.as_ref() != Some(&audio_policy)
				|| (show
					&& (prev.title != m.title
						|| prev.lines != m.lines
						|| prev.right_lines != m.right_lines
						|| prev.footer != m.footer
						|| prev.list_items != list_items
						|| prev.focus_card.as_ref() != Some(&focus_card)
						|| prev.sessions != sessions_snapshot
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
					commands: Some(bridge.protocol()),
					protocol: Some(1),
					section_title: match screen_name.as_str() {
						"home" if show => Some("Входящие"),
						"ayugram" if show => Some("AyuGram"),
						_ => None,
					},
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
					screen:            if show { screen_name } else { String::from("idle") },
					focus_id:          if show { focus_id } else { String::new() },
					primary_action:    if show { primary_action } else { String::new() },
					menu_items:        if show { menu_items(m.live) } else { Vec::new() },
					list_items:        if show { list_items } else { Vec::new() },
					focus_card:        if show { Some(focus_card) } else { None },
					sessions:          if show { sessions_snapshot } else { Vec::new() },
					receipt:           None,
					audio_policy:      Some(audio_policy),
					recovery_hint:     None,
				};
				bridge.candidate(&frame, &page);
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
					bridge.candidate(frame, &page);
					bridge.present(frame.clone(), *waiting, prev_alert.as_deref(), widget.clone());
				}
				self.last_bridge_at = Some(now_inst);
			}
		}

		if (page_changed || self.previous.as_ref() != Some(&page))
			&& (page_changed
				|| self
					.last_sent
					.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)))
		{
			if let Some(link) = link {
				self.desktop_revision = self.revision;
				link.lens(Message::Page {
					from:     0,
					revision: self.desktop_revision,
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
				if let Some(link) = &self.phone.call_link {
					link.voice_stop();
				}
				self.finish("Звонок завершён");
			},
			Action::Mute(on) if self.started.is_some() => {
				audio::mute(on);
				if let Some(link) = &self.phone.call_link {
					link.voice_mute(on);
				}
				if on && let Some(call) = &mut self.phone.call {
					call.codec.clear_capture();
				}
				self.phone.audio = audio::status();
			},
			Action::Silence if self.started.is_some() => {
				audio::flush();
				if let Some(link) = &self.phone.call_link {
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
				let _ = android_bridge::clear_widget_relay_config();
				self.phone.hud.clear_telegram();
				self.phone.tg_epoch = None;
				self.phone.bridge = None;
				self.phone.last_bridge = None;
				self.phone.last_bridge_at = None;
				self.phone.reset_input();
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
			Action::Recovery => self.phone.recovery = !self.phone.recovery,
			Action::OpenEven => {
				if !audio::open_even() {
					self.notice = "Откройте Even Realities → Tern".into();
				}
			},
			_ => {},
		}
	}

	fn begin_phone(&mut self, app: &mut Tern) -> Result<(), String> {
		self.begin_phone_with_purpose(app, None)
	}

	pub(super) fn begin_phone_with_purpose(
		&mut self,
		app: &mut Tern,
		purpose: Option<VoicePurpose>,
	) -> Result<(), String> {
		let host = self.host.ok_or("Подключи компьютер в Tern")?;
		if self.phone.session.owner != AudioOwner::Idle || phone_voice::active(app) {
			return Err("Сначала завершите диктовку".into());
		}
		let link = app.session.screen_client(host.0).ok_or("Нет активной сессии с ПК")?.omp_session();
		if self.link.is_none() {
			return Err("Нет активной сессии с ПК".into());
		}
		let codec = OpusCodec::new()?;
		audio::start(app.service_wake(Capability::Call))
			.map_err(|raw| format_call_start_error(&raw))?;
		let status = audio::status();
		if !status.active || status.epoch == 0 {
			audio::end();
			let reason = status
				.error
				.as_deref()
				.map(format_call_start_error)
				.filter(|s| !s.is_empty())
				.unwrap_or_else(|| "Не удалось запустить микрофон".into());
			return Err(reason);
		}
		let held = carly::claim_call(app).inspect_err(|_| audio::end())?;
		let mut voice_started = false;
		let mut voice_started_at = None;
		if held {
			tracing::info!(epoch = status.epoch, session_id = link.prompt_ticket(), "Carly phone call");
			match &purpose {
				Some(VoicePurpose::ProposalBriefing { proposal_id, revision, .. }) => {
					link.voice_start_briefing(
						&app.session.settings.carly.voice,
						proposal_id,
						*revision,
					);
				},
				_ => link.voice_start(&app.session.settings.carly.voice),
			}
			voice_started = true;
			voice_started_at = Some(Instant::now());
		}
		let private_ok = status.playback_allowed();
		self.phone.call_link = Some(link);
		self.phone.session.owner = AudioOwner::Call(status.epoch);
		self.started = Some(Instant::now());
		self.phone.call = Some(Call {
			host,
			claiming: (!held).then(Instant::now),
			epoch: status.epoch,
			voice_started,
			voice_started_at,
			phase_received: false,
			playback_flushed: !private_ok,
			private_audio_was: private_ok,
			codec,
			playback: Vec::new(),
			received: 0,
			blocked: 0,
			decode_errors: 0,
			phase: String::from("connecting"),
			briefing_purpose: purpose,
		});
		self.phone.audio = status;
		self.phone.last_draft = None;
		self.phone.last_full = None;
		self.phone.hud.clear_briefing_offer();
		self.phone.hud.view = HudView::Call;
		self.phone.hud.call_scroll = 0;
		self.notice = if private_ok {
			String::new()
		} else {
			String::from("Нет гарнитуры · ответы текстом на G2")
		};
		self.queue.list(app, now_ms());
		Ok(())
	}

	/// 20 ms audio fast-path: drains mic PCM → Opus → host and batches all
	/// downstream Opus → PCM → single `write_playback` JNI call (strictly gated
	/// on private headset audio).
	pub(super) fn pump_voice_fast(&mut self, _app: &mut Tern) -> bool {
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

	fn save_clip(&mut self, clip: Clip) -> Result<String, String> {
		if stencil_platform::android::device_bridge::is_app_locked() {
			return Err("Разблокируй Tern для сохранения эпизода".into());
		}
		let json = replay::save(&clip)?;
		if clip.target == Target::Phone {
			return Ok("Сохранено на телефоне · G2 Replay".into());
		}
		let Some(link) = self.link.as_ref().filter(|_| self.phone.previous.is_some()) else {
			return Err("Сохранено на телефоне · нет связи с ПК".into());
		};
		if self.phone.transfer.is_some() {
			return Err("Сохранено на телефоне · дождись ответа ПК".into());
		}
		self.phone.transfer = Some((clip.saved, Instant::now()));
		link.lens(Message::Replay { from: 0, ticket: clip.saved, json });
		Ok("Сохранено · жду подтверждения ПК".into())
	}

	pub(super) fn capture_replay(&mut self, request: Capture) -> String {
		let Some(clip) = self.phone.bridge.as_ref().and_then(|bridge| bridge.capture(request)) else {
			return "Нет подтверждённых кадров G2".into();
		};
		self.save_clip(clip).unwrap_or_else(|e| e)
	}

	fn spoken_replay(&mut self, text: &str) -> bool {
		let request = Capture::spoken(text);
		if let Some(bridge) = &self.phone.bridge {
			bridge.voice_marker(request.is_some());
		}
		let Some(request) = request else { return false };
		if self.phone.last_capture.as_ref().is_some_and(|(prev, at)| prev == text && at.elapsed() < Duration::from_secs(4)) {
			return true;
		}
		self.phone.last_capture = Some((text.into(), Instant::now()));
		self.notice = self.capture_replay(request);
		self.reply.clone_from(&self.notice);
		true
	}

	fn poll_replay(&mut self) {
		if self.phone.transfer.is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(10)) {
			self.phone.transfer = None;
			self.phone.viewer_status = "Нет подтверждения ПК · эпизод сохранён на телефоне".into();
			self.notice.clone_from(&self.phone.viewer_status);
		}
		if !self.phone.viewer_open { return; }
		let msg = android_bridge::poll_g2_replay(&self.phone.viewer_status);
		self.phone.viewer_status.clear();
		match msg.as_str() {
			"" => {},
			"closed" => self.phone.viewer_open = false,
			_ => self.phone.viewer_status = replay::edit(&msg).and_then(|clip| self.save_clip(clip)).unwrap_or_else(|e| e),
		}
	}

	pub(super) fn advance_phone(&mut self, app: &mut Tern) {
		self.phone.configure(app);
		if self.phone.hold_since.is_some_and(|t| t.elapsed() > Duration::from_secs(40)) {
			self.phone.reset_input();
			phone_voice::cancel_g2_reply(app);
		}
		if self.started.is_some() {
			self.pump_voice(app);
		}
		self.drain_ayugram_draft_replies();
		self.poll_replay();
		while let Some(message) = self.link.as_ref().and_then(OmpSession::take_lens) {
			match message {
				Message::Gone(0) => self.phone.disconnect(),
				Message::Stored { ticket, ok, .. } if self.phone.transfer.is_some_and(|(id, _)| id == ticket) => {
					self.phone.transfer = None;
					self.notice = if ok { "На ПК · открой чат и подтверди отправку в G2" } else { "ПК не сохранил эпизод" }.into();
					self.phone.viewer_status.clone_from(&self.notice);
				},
				Message::Control { revision, action, .. }
					if revision == self.phone.desktop_revision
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

		// Update real resources before translating a displayed target.
		self.phone.poll_telegram(app.session.settings.carly.g2_lens, now_ms());
		// Drain ALL queued gestures cleanly (never lose `hold_end` across
		// `interaction_epoch` / revision transitions!).
		for _ in 0..16 {
			let Some(input) = self.phone.bridge.as_ref().and_then(Bridge::take_gesture) else {
				break;
			};
			if !app.session.settings.carly.g2_lens {
				if let Some(id) = &input.command_id { self.phone.complete(id, LedgerStatus::Rejected); }
				continue;
			}
			let is_hold_end = input.gesture == "hold_end";
			let last_frame = self.phone.last_bridge.as_ref().map(|(f, ..)| f);
			if !self.phone.session.accepts_revision(&input, last_frame, &self.phone.recent_revs) {
				if let Some(cid) = &input.command_id
					&& let Some(bridge) = &self.phone.bridge
				{
					bridge.record_command_status(cid, LedgerStatus::Stale, self.phone.revision, None);
				}
				continue;
			}
			if !is_hold_end {
				self.phone.interaction_key = None;
			}
			let status = self.execute_gesture(app, &input);
			if matches!(status, LedgerStatus::Stale | LedgerStatus::Rejected)
				&& input.gesture == "hold_start"
				&& let Some(id) = &input.hold_id
				&& let Some(bridge) = &self.phone.bridge
			{
				bridge.cancel_audio(id);
			}
			if let Some(id) = &input.command_id {
				self.phone.complete(id, status);
			}
		}
		// An end may have reached loopback before the UI processed hold_start.
		while let Some(event) = self.phone.bridge.as_ref().and_then(Bridge::take_audio_event) {
			self.handle_g2_audio_event(app, event);
		}
	}

	fn execute_gesture(&mut self, app: &mut Tern, input: &super::bridge::GestureInput) -> LedgerStatus {
		use LedgerStatus::{Applied, Executing, Rejected, Stale, Unknown};
		let is_end = input.gesture == "hold_end";
		let is_start = input.gesture == "hold_start";
		let hold = input.hold_id.as_deref();
		let ptt = hold.is_some_and(|id| id.starts_with("ptt-"));
		let Some((frame, ..)) = self.phone.last_bridge.as_ref() else { return Stale };
		let needs_queue_refresh = !is_end
			&& (frame.mode == "queue"
				|| (frame.review && frame.mode != "learn" && frame.mode != "telegram"));
		if needs_queue_refresh {
			self.queue.refresh(app, now_ms());
			if self.queue.current().revision != self.phone.queue_rev { return Stale; }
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
		let position = |hud: &Hud| {
			(
				hud.view,
				hud.tg_state_key(),
				hud.learn_state_key(),
				hud.limits_page,
				hud.sessions_cursor,
				hud.call_scroll,
			)
		};
		let prior = position(&self.phone.hud);
		let frame = &self.phone.last_bridge.as_ref().expect("checked").0;
		let telegram = frame.mode == "telegram";
		let env = GestureEnv {
			frame,
			snap,
			ctx,
			recent_revs:        &self.phone.recent_revs,
			live:               self.started.is_some(),
			call_epoch:         self.phone.call.as_ref().map(|call| call.epoch),
			presented_call:     self.phone.presented_call,
			phone_voice_active: phone_voice::active(app),
		};
		let resolved = match self.phone.session.resolve_gesture(&mut self.phone.hud, input, &env) {
			Ok(resolved) => resolved,
			Err((status, effects)) => {
				if effects.restore_mute || effects.cancel_hold_audio.is_some() {
					self.phone.hold_since = None;
					self.phone.apply_input_effects(effects);
				}
				return status;
			},
		};
		if resolved.hold_started {
			self.phone.hold_since = Some(Instant::now());
		} else if resolved.clear_timer {
			self.phone.hold_since = None;
		}
		let cmd = resolved.cmd;
		let before = snap.revision;
		if matches!(cmd, HudCmd::QueueConfirm) {
			let Some(id) = input.command_id.as_deref() else { return Rejected };
			self.reading = None;
			let (effect, submitted) = self.queue.confirm_command(app, now_ms(), Some(id));
			self.apply_effect(app, effect);
			return if submitted { Executing } else { Rejected };
		}
		if let HudCmd::LearnAdvance { target_id } = cmd {
			return if self.phone.hud.learn.advance_with_target(&target_id) {
				Applied
			} else {
				Stale
			};
		}
		if let HudCmd::LearnGrade { target_id } = cmd {
			return if self
				.phone
				.hud
				.learn
				.apply_grade(&target_id, now_ms() as i64, "g2", 0)
				.is_some()
			{
				self.phone.dash_at = None;
				Applied
			} else {
				Stale
			};
		}
		let selection = matches!(cmd, HudCmd::QueueOpenSelected | HudCmd::QueueOpenIndex(_) | HudCmd::QueueSelectOption(_));
		let start_call = matches!(cmd, HudCmd::StartCall | HudCmd::AcceptBriefingOffer { .. });
		let reply = matches!(cmd, HudCmd::TgReplyStart { .. });
		let mute = if let HudCmd::Mute(on) = &cmd { Some(*on) } else { None };
		let outcome = match &cmd {
			HudCmd::TgReplyDraft { .. } | HudCmd::TgReplySend { .. } | HudCmd::RefreshLimits
				| HudCmd::Interrupt | HudCmd::StartCall | HudCmd::TgReplyFinish => Unknown,
			HudCmd::None if (is_start || is_end) && ptt => Unknown,
			HudCmd::None if input.gesture == "select" && telegram
				&& matches!(self.phone.hud.tg_level, NoticeLevel::Chats { .. })
				&& input.target_id.as_deref().is_some_and(|s| s.starts_with("chat:")) => Stale,
			HudCmd::None if !is_end && position(&self.phone.hud) == prior => Rejected,
			_ => Applied,
		};
		self.run_hud_cmd(app, cmd, ptt);
		if (selection && self.queue.current().revision == before) || (start_call && self.started.is_none())
			|| (reply && self.phone.session.owner == AudioOwner::Idle) {
			Rejected
		} else if mute.is_some_and(|on| on != self.phone.audio.muted) {
			Unknown
		} else { outcome }
	}

	fn handle_g2_audio_event(&mut self, app: &mut Tern, event: G2AudioEvent) {
		match event {
			G2AudioEvent::Cancelled { hold_id } => {
				if self.phone.session.owner.finish(&hold_id) {
					self.on_tg_reply_stt(app, Ok(String::new()));
				}
			},
			G2AudioEvent::Finished { hold_id, mut pcm } => {
				if !self.phone.session.owner.finish(&hold_id) {
					pcm.fill(0);
					return;
				}
				let host = self.host.map_or_else(|| app.session.current_host(), |(id, _)| id);
				if let Err(err) = phone_voice::transcribe_g2_pcm(app, host, pcm) {
					self.on_tg_reply_stt(app, Err(err));
				}
			},
		}
	}

	fn run_hud_cmd(&mut self, app: &mut Tern, cmd: HudCmd, is_g2_ptt: bool) {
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
			HudCmd::QueueOpenIndex(idx) => {
				self.reading = None;
				let effect = self.queue.open_index(app, idx, now_ms());
				self.apply_effect(app, effect);
			},
			HudCmd::QueueSelectOption(idx) => {
				self.reading = None;
				let effect = self.queue.select_option(app, idx, now_ms());
				self.apply_effect(app, effect);
			},
			// Only execute_gesture has the required reviewed target and command id.
			HudCmd::QueueConfirm => {},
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
				if !is_g2_ptt {
					let host = self
						.host
						.map(|(id, _)| id)
						.unwrap_or_else(|| app.session.current_host());
					if let Err(err) = phone_voice::start_g2_reply(app, host, &chat) {
						self.phone.session.owner = AudioOwner::Idle;
						self.phone.session.hold = None;
						self.phone.session.hold_origin = None;
						let cmd = self.phone.hud.on_reply_stt(Err(err), now_ms());
						self.run_hud_cmd(app, cmd, false);
					}
				}
			},
			HudCmd::TgReplyFinish => {
				if !is_g2_ptt {
					if let AudioOwner::Hold { id, .. } = &self.phone.session.owner {
						let id = id.clone();
						self.phone.session.owner.finish(&id);
					}
					if !phone_voice::finish_g2_reply(app) {
						self.on_tg_reply_stt(app, Ok(String::new()));
					}
				}
			},
			HudCmd::TgReplyCancel => {
				self.phone.cancel_reply_hold();
				phone_voice::cancel_g2_reply(app);
			},
			HudCmd::TgReplySend { notice_id, chat, text } => {
				let now = now_ms();
				// Safety invariant (M2.2): ONLY send via RemoteInput if the exact
				// source Android notification still exists and supports reply —
				// NEVER send by display name!
				let source_still_exists = self
					.phone
					.hud
					.tg_notices
					.iter()
					.any(|n| n.id == notice_id && n.can_reply);
				if source_still_exists && audio::reply_notice(&notice_id, &text) {
					self.phone
						.hud
						.set_reply_feedback(format!("Передано приложению › {chat}"), now);
					self.phone.tg_epoch = None;
				} else {
					// Notification vanished or RemoteInput rejected: save draft safely!
					self.save_tg_draft(notice_id, chat, text, now);
				}
			},
			HudCmd::TgReplyDraft { notice_id, chat, text } => {
				self.save_tg_draft(notice_id, chat, text, now_ms());
			},
			HudCmd::LearnOpen => {
				self.phone.hud.open_learn_session_default(now_ms() as i64);
			},
			// Handled directly inside execute_gesture with strict Stale/Applied reporting.
			HudCmd::LearnAdvance { .. } | HudCmd::LearnGrade { .. } => {},
			HudCmd::AcceptBriefingOffer { proposal_id, revision, script } => {
				// Accepting starts a ProposalBriefing voice call ONLY — NEVER auto-approves!
				self.phone.mark_briefing_offered(proposal_id.clone(), revision);
				self.phone.hud.clear_briefing_offer();
				if let Err(reason) = self.begin_phone_with_purpose(
					app,
					Some(VoicePurpose::ProposalBriefing { proposal_id, revision, script }),
				) {
					self.notice = reason;
				}
			},
			HudCmd::DismissBriefingOffer { proposal_id, revision } => {
				self.phone.mark_briefing_offered(proposal_id, revision);
				self.phone.hud.clear_briefing_offer();
			},
		}
	}

	pub(super) fn on_tg_reply_stt(&mut self, app: &mut Tern, result: Result<String, String>) {
		let Some(destination) = self.phone.session.owner.result(&self.phone.hud) else { return };
		self.phone.hold_since = None;
		self.phone.session.hold = None;
		self.phone.session.hold_origin = None;
		if destination == Destination::Carly {
			match result {
				Ok(raw) => {
					let text = raw.trim();
					if !text.is_empty() {
						self.transcript = text.to_owned();
						if self.spoken_replay(text) { return; }
						match carly::call_ask(app, text.to_owned(), "g2-ptt", None) {
							Ok(id) => {
								self.turn = Some(id);
								self.notice = String::from("Поручение передано Carly");
							},
							Err(err) => {
								self.notice = err;
							},
						}
					}
				},
				Err(err) => {
					self.notice = err;
				},
			}
			return;
		}
		let cmd = self.phone.hud.on_reply_stt(result, now_ms());
		self.run_hud_cmd(app, cmd, false);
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
			// Never claim fake success before `ayugram_draft.rs` confirms or falls back!
			self.phone
				.hud
				.set_reply_feedback(format!("Сохраняю черновик › {chat}"), now);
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
					let ok = audio::open_draft(&pending.notice_id, &pending.text);
					let msg = if ok {
						format!("Черновик (буфер) › {}", pending.chat)
					} else {
						String::from("Не удалось сохранить черновик")
					};
					self.phone.hud.set_reply_feedback(msg, now);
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
		let mut any = false;
		while let Some(link) = &self.phone.call_link {
			let Some(event) = link.take_voice_event() else { break };
			any = true;
			match event {
				VoiceBridgeEvent::Phase(phase) => {
					if phase == "interrupted" {
						audio::flush();
						while link.take_voice_opus().is_some() {}
					}
					if let Some(call) = &mut self.phone.call {
						call.phase = phase;
						call.phase_received = true;
					}
				},
				VoiceBridgeEvent::Heard(text, is_final) => {
					let clean = text.trim();
					if !clean.is_empty() {
						self.transcript = clean.to_owned();
						if is_final { self.spoken_replay(clean); }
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
		let (Some(call), Some(link)) = (&mut self.phone.call, &self.phone.call_link) else {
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

		// 2. M0.4 strict private playback gate: NEVER write Carly speech PCM to
		//    Android playback unless a private headset route (or explicit user
		//    speaker override) is active! On drop, immediately flush and drain.
		let allow_playback = self.phone.audio.playback_allowed();
		if !allow_playback {
			while link.take_voice_opus().is_some() {
				call.blocked += 1;
				if call.blocked.is_power_of_two() {
					tracing::info!(epoch = call.epoch, blocked = call.blocked, "Carly audio: no private route");
				}
			}
			if !call.playback_flushed {
				audio::flush();
				call.playback_flushed = true;
			}
			return;
		}
		call.playback_flushed = false;

		let batch = &mut call.playback;
		while let Some(packet) = link.take_voice_opus() {
			call.received += 1;
			match call.codec.decode_into(&packet, batch) {
				Ok(samples) if call.received.is_power_of_two() => {
					tracing::info!(epoch = call.epoch, packets = call.received, samples, "Carly audio decoded");
				},
				Ok(_) => {},
				Err(reason) => {
					call.decode_errors += 1;
					if call.decode_errors.is_power_of_two() {
						tracing::warn!(epoch = call.epoch, errors = call.decode_errors, reason, "Carly Opus rejected");
					}
				},
			}
		}
		if !batch.is_empty() {
			audio::write_playback(batch);
			batch.fill(0);
			batch.clear();
		}
	}

	fn pump_voice(&mut self, app: &mut Tern) {
		let Some(call) = &mut self.phone.call else {
			return;
		};
		let status = audio::status();
		if !status.active || call.epoch != status.epoch {
			if let Some(link) = &self.phone.call_link {
				link.voice_stop();
			}
			self.finish(status.error.as_deref().unwrap_or("Звонок завершён"));
			return;
		}
		// M0.4: Detect headset drop immediately and switch to silent G2 text fallback.
		let now_private = status.playback_allowed();
		if call.private_audio_was && !now_private {
			audio::flush();
			call.playback_flushed = true;
			if let Some(link) = &self.phone.call_link {
				while link.take_voice_opus().is_some() {}
			}
			self.notice = String::from("Гарнитура отключена · текст на G2");
		}
		call.private_audio_was = now_private;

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
			if let Some(link) = &self.phone.call_link {
				link.voice_stop();
			}
			let reason = if call.claiming.is_some() {
				"Не удалось подключить Carly · проверьте демон ПК"
			} else {
				"Потеряна связь с ПК · звонок завершён"
			};
			self.finish(reason);
			return;
		}
		call.claiming = None;
		self.phone.audio = status;

		let Some(link) = &self.phone.call_link else {
			audio::end();
			self.finish("Потеряна связь с ПК · звонок завершён");
			return;
		};

		if !call.voice_started {
			tracing::info!(epoch = call.epoch, session_id = link.prompt_ticket(), "Carly phone call");
			match &call.briefing_purpose {
				Some(VoicePurpose::ProposalBriefing { proposal_id, revision, .. }) => {
					link.voice_start_briefing(
						&app.session.settings.carly.voice,
						proposal_id,
						*revision,
					);
				},
				_ => link.voice_start(&app.session.settings.carly.voice),
			}
			call.voice_started = true;
			call.voice_started_at = Some(Instant::now());
		}

		let _ = self.drain_voice_events();
		if self.started.is_none() {
			return;
		}
		self.pump_voice_audio();
	}
}
