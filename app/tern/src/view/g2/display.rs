//! Text paging, Even G2 HUD state machine (with Even R1 ring support),
//! 3-level Notification Tree (`Apps` → `Chats` → `Thread`), Voice Reply Review
//! (`Dictate` → `Review` → `Send` or `Draft`), incoming toast management, and
//! dictation status formatting.

use jiff::{Timestamp, tz::TimeZone};
use tern_carly::coordinator::{Proposal, ProposalSeverity, ProposalStatus, VoicePurpose};

use super::Model;

/// Compact proactive voice briefing offer surfaced on Even G2 and Phone when a
/// high-signal `Proposal` arrives while glasses are worn and personal
/// headphones are connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BriefingOffer {
	pub proposal_id: String,
	pub revision:    u64,
	pub title:       String,
	pub prompt:      String,
	pub script:      String,
}

/// Strict pre-conditions gating a proactive voice briefing offer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BriefingGateInput {
	/// Glasses are truly worn (`m.lens && status.ready && status.wear == "worn"`).
	pub glasses_worn:         bool,
	/// Personal headphones/headset connected (`android_bridge::has_personal_headset()`).
	pub has_personal_headset: bool,
	/// A voice call is already active.
	pub call_active:          bool,
	/// G2 PTT hold is active.
	pub ptt_active:           bool,
	/// Any G2 audio session is busy.
	pub audio_busy:           bool,
	/// Phone dictation is active.
	pub phone_voice_active:   bool,
	/// Local quiet hours are currently in effect.
	pub quiet_hours:          bool,
}

/// Local quiet hours window (`23:00..07:00`) during which proactive voice
/// briefing offers are suppressed.
pub(crate) fn is_quiet_hours(now: Timestamp) -> bool {
	let tz = TimeZone::try_system().unwrap_or(TimeZone::UTC);
	let hour = now.to_zoned(tz).hour();
	hour >= 23 || hour < 7
}

/// Whether `severity` qualifies for a proactive voice briefing offer
/// (`NeedsApproval | Blocked | Failed` -> `ActionNeeded | Urgent | Critical`;
/// `Info` never triggers a proactive voice offer).
pub(crate) const fn severity_qualifies_for_briefing(severity: ProposalSeverity) -> bool {
	matches!(
		severity,
		ProposalSeverity::ActionNeeded | ProposalSeverity::Urgent | ProposalSeverity::Critical
	)
}

/// Selects the highest-priority eligible pending [`Proposal`] for a proactive
/// voice briefing offer, strictly enforcing every gate invariant:
/// - severity is `ActionNeeded | Urgent | Critical` (not `Info`)
/// - glasses truly worn (`wear == "worn"`) AND personal headset connected
/// - no active call, no active PTT/audio/dictation, not quiet hours
/// - `(proposal_id, rev)` has not already been offered
pub(crate) fn select_briefing_offer(
	proposals: &[Proposal],
	offered: &[(String, u64)],
	gate: BriefingGateInput,
) -> Option<BriefingOffer> {
	if !gate.glasses_worn
		|| !gate.has_personal_headset
		|| gate.call_active
		|| gate.ptt_active
		|| gate.audio_busy
		|| gate.phone_voice_active
		|| gate.quiet_hours
	{
		return None;
	}
	let candidate = proposals
		.iter()
		.filter(|p| {
			p.status == ProposalStatus::Pending
				&& severity_qualifies_for_briefing(p.severity)
				&& !offered.iter().any(|(id, rev)| id == &p.id && *rev == p.rev)
		})
		.max_by(|a, b| a.severity.cmp(&b.severity).then_with(|| a.created_at.cmp(&b.created_at)))?;

	let script = match candidate.voice_purpose() {
		VoicePurpose::ProposalBriefing { script, .. } => script,
		VoicePurpose::Interactive => String::new(),
	};
	Some(BriefingOffer {
		proposal_id: candidate.id.clone(),
		revision:    candidate.rev,
		title:       candidate.title.clone(),
		prompt:      String::from("Есть конфликт. Рассказать голосом?"),
		script,
	})
}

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

	use super::{BriefingOffer, Model, wrap_lines};
	use crate::{
		learn::g2_session::LearnHudSession,
		view::{
			g2::{
				audio::TelegramNotice,
				bridge::{
					FocusCard, HudData, HudSession, HudThread, HudThreadMsg, HudTree, HudTreeApp,
					HudTreeChat, HudVoice, ListItem, MenuItem,
				},
			},
			g2_dashboard::{format_hhmm, relative_age, strip_tofu},
		},
	};

	const TOAST_MS: u64 = 4_500;
	const FEEDBACK_MS: u64 = 2_800;
	const TG_LINES: usize = 5;
	const SEEN_CAP: usize = 64;
	const APP_ORDER: [&str; 3] = ["ayugram", "ozon", "yandex"];

	/// Non-zero Even OS contextual menu items (`1..=7`; `0` is forbidden by SDK).
	pub(crate) fn menu_items(live: bool) -> Vec<MenuItem> {
		let mut items = vec![
			MenuItem { id: 1, name: String::from("Домой") },
			MenuItem { id: 2, name: String::from("Запросы") },
			MenuItem { id: 3, name: String::from("Сессии") },
			MenuItem { id: 4, name: String::from("Уведомления") },
			MenuItem { id: 5, name: String::from("Carly") },
		];
		if live {
			items.push(MenuItem { id: 6, name: String::from("Микрофон") });
			items.push(MenuItem { id: 7, name: String::from("Завершить звонок") });
		} else {
			items.push(MenuItem { id: 6, name: String::from("Учёба") });
		}
		items
	}

	#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
	pub(crate) enum HudView {
		#[default]
		Dashboard,
		Queue,
		Sessions,
		Call,
		Telegram,
		Learn,
		BriefingOffer,
	}

	impl HudView {
		pub(crate) const fn next(self) -> Self {
			match self {
				Self::Dashboard => Self::Queue,
				Self::Queue => Self::Sessions,
				Self::Sessions => Self::Call,
				Self::Call => Self::Telegram,
				Self::Telegram | Self::Learn | Self::BriefingOffer => Self::Dashboard,
			}
		}
	}

	/// 3-level notification tree inside `HudView::Telegram`.
	#[derive(Clone, Debug, Default, PartialEq, Eq)]
	pub(crate) enum NoticeLevel {
		/// Level 1: Active notification app groups (`AyuGram`, `Ozon Доставка`, `Yandex Go`).
		#[default]
		Apps,
		/// Level 2: Chats / items inside a selected app.
		Chats { app: String },
		/// Level 3: Full unread message thread for a selected chat/item.
		Thread { app: String, notice_id: String },
	}

	/// Voice reply dictation & review state on an AyuGram chat thread.
	#[derive(Clone, Debug, PartialEq, Eq)]
	pub(crate) enum ReplyPhase {
		/// User is holding ring/temple to dictate the reply body.
		Dictating,
		/// Waiting for STT result for the reply body.
		Transcribing,
		/// Displaying full recognized reply in bordered `review = true` frame.
		Review { text: String, scroll: usize },
		/// User is holding ring/temple during Review to speak `"устраивает"` / `"черновик"`.
		ConfirmDictating { text: String },
		/// Waiting for STT result of the spoken review decision.
		ConfirmTranscribing { text: String },
	}

	#[derive(Clone, Debug, PartialEq, Eq)]
	pub(crate) struct ReplySession {
		pub notice_id:  String,
		pub chat:       String,
		pub can_reply:  bool,
		pub started_ms: u64,
		pub phase:      ReplyPhase,
	}

	/// Outcome of classifying a spoken confirmation command in Review mode.
	#[derive(Clone, Copy, Debug, PartialEq, Eq)]
	pub(crate) enum ReviewVoiceDecision {
		Send,
		Draft,
		Uncertain,
	}

	/// Classifies a short spoken confirmation command in Review mode.
	///
	/// Negation / draft commands are checked BEFORE affirmative words so
	/// `"не устраивает"`, `"не отправляй"`, or `"не ок"` ALWAYS saves a draft
	/// instead of sending. Any uncertain or unrecognized speech returns
	/// `Uncertain` (which also safely falls back to saving a draft).
	pub(crate) fn classify_review_voice(spoken: &str) -> ReviewVoiceDecision {
		let cleaned: String = spoken
			.to_lowercase()
			.chars()
			.map(|c| {
				if c.is_alphanumeric() || c.is_whitespace() {
					c
				} else {
					' '
				}
			})
			.collect();
		let words: Vec<&str> = cleaned.split_whitespace().collect();
		if words.is_empty() {
			return ReviewVoiceDecision::Uncertain;
		}
		let joined = words.join(" ");
		for phrase in [
			"не устраивает",
			"не отправляй",
			"не отправлять",
			"не отправь",
			"не надо",
			"в черновик",
			"не то",
		] {
			if joined.contains(phrase) {
				return ReviewVoiceDecision::Draft;
			}
		}
		for &word in &words {
			if matches!(
				word,
				"не"
					| "черновик"
					| "черновике"
					| "отмена"
					| "отменить"
					| "отмени"
					| "нет"
					| "сохрани"
					| "сохранить"
					| "исправь"
					| "ошибка"
					| "draft"
					| "cancel"
					| "no"
					| "not"
			) {
				return ReviewVoiceDecision::Draft;
			}
		}
		for &word in &words {
			if matches!(
				word,
				"устраивает"
					| "отправляй"
					| "отправить"
					| "отправь"
					| "ок"
					| "окей"
					| "да"
					| "норм"
					| "пойдет"
					| "пойдёт"
					| "хорошо"
					| "супер"
					| "send"
					| "ok"
					| "yes"
			) {
				return ReviewVoiceDecision::Send;
			}
		}
		ReviewVoiceDecision::Uncertain
	}

	#[derive(Clone, Debug, PartialEq, Eq)]
	pub(crate) enum HudCmd {
		None,
		StartCall,
		EndCall,
		Mute(bool),
		Interrupt,
		RefreshLimits,
		QueueList,
		QueueOpenSelected,
		QueueOpenIndex(usize),
		QueueSelectOption(usize),
		QueueConfirm,
		QueueBack,
		QueueStep(bool),
		StepReading(bool),
		ClearReading,
		TgReplyStart { notice_id: String, chat: String, is_confirm: bool },
		TgReplyFinish,
		TgReplyCancel,
		TgReplySend { notice_id: String, chat: String, text: String },
		TgReplyDraft { notice_id: String, chat: String, text: String },
		LearnOpen,
		LearnAdvance { target_id: String },
		LearnGrade { target_id: String },
		AcceptBriefingOffer { proposal_id: String, revision: u64, script: String },
		DismissBriefingOffer { proposal_id: String, revision: u64 },
	}

	#[derive(Clone, Debug)]
	struct Toast {
		app:      String,
		chat:     String,
		preview:  String,
		until_ms: u64,
	}

	#[derive(Clone, Debug)]
	struct Feedback {
		message:  String,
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

	/// Stateful Even G2 + Even R1 Ring HUD controller with 3-level notification
	/// tree and voice reply review.
	#[derive(Default)]
	pub(crate) struct Hud {
		pub view:            HudView,
		pub ptt_active:      bool,
		pub limits_page:     usize,
		pub sessions_cursor: usize,
		pub call_scroll:     usize,
		pub tg_notices:      Vec<TelegramNotice>,
		pub tg_level:        NoticeLevel,
		pub tg_app_cursor:   usize,
		pub tg_chat_cursor:  usize,
		pub tg_thread_page:  usize,
		pub tg_reply:        Option<ReplySession>,
		pub learn:           LearnHudSession,
		pub briefing_offer:  Option<BriefingOffer>,
		pub briefing_cursor: usize,
		tg_feedback:         Option<Feedback>,
		tg_seeded:           bool,
		tg_seen:             VecDeque<String>,
		toast:               Option<Toast>,
	}

	impl Hud {
		/// Activates a compact proactive voice briefing offer on the G2 HUD.
		pub(crate) fn present_briefing_offer(&mut self, offer: BriefingOffer) {
			self.briefing_offer = Some(offer);
			self.briefing_cursor = 0;
			self.view = HudView::BriefingOffer;
		}

		/// Clears any active proactive voice briefing offer and returns to Dashboard
		/// if the offer screen was showing.
		pub(crate) fn clear_briefing_offer(&mut self) {
			self.briefing_offer = None;
			self.briefing_cursor = 0;
			if self.view == HudView::BriefingOffer {
				self.view = HudView::Dashboard;
			}
		}

		/// Renders the compact proactive voice briefing offer (`«Есть конфликт.
		/// Рассказать голосом?»` with `[Рассказать]` / `[Позже]`) into `m`.
		pub(crate) fn render_briefing_offer(
			&self,
			m: &mut Model,
		) -> (Vec<ListItem>, String, String) {
			m.right_lines.clear();
			m.review = false;
			m.list = true;
			m.sensitive = true;
			m.page = 1;
			m.pages = 1;
			let Some(offer) = &self.briefing_offer else {
				m.title = String::from("CARLY");
				m.lines = vec![String::from("Нет активных предложений")];
				m.footer = String::from("2×: Домой");
				return (Vec::new(), String::from("briefing:none"), String::from("none"));
			};
			let accept_id = format!("briefing:accept:{}:{}", offer.proposal_id, offer.revision);
			let later_id = format!("briefing:later:{}:{}", offer.proposal_id, offer.revision);
			let focus_id = format!("briefing:{}:{}", offer.proposal_id, offer.revision);
			m.title = String::from("CARLY · ПРЕДЛОЖЕНИЕ");
			m.lines = vec![
				offer.prompt.clone(),
				clamp(&offer.title, 36),
				format!("{}Рассказать", if self.briefing_cursor == 0 { "› " } else { "  " }),
				format!("{}Позже", if self.briefing_cursor == 1 { "› " } else { "  " }),
			];
			m.footer = String::from("1×: Выбрать · 2×: Позже");
			let items = vec![
				ListItem {
					id:        accept_id.clone(),
					label:     String::from("Рассказать"),
					sub:       None,
					target_id: Some(accept_id),
					badge:     None,
					selected:  self.briefing_cursor == 0,
				},
				ListItem {
					id:        later_id.clone(),
					label:     String::from("Позже"),
					sub:       None,
					target_id: Some(later_id),
					badge:     None,
					selected:  self.briefing_cursor == 1,
				},
			];
			(items, focus_id, String::from("briefing_offer"))
		}

		/// Programmatic entry into the dedicated Even G2 Learn HUD session
		/// (strictly isolated from agent approval `Snapshot`s).
		pub(crate) fn open_learn_session(
			&mut self,
			store: Option<&tern_learn::store::LearnStore>,
			now_ms: i64,
		) {
			self.learn.open(store, now_ms);
			self.view = HudView::Learn;
		}

		/// Opens the Even G2 Learn HUD session using the default `LearnStore`.
		#[cfg_attr(not(target_os = "android"), allow(dead_code))]
		pub(crate) fn open_learn_session_default(&mut self, now_ms: i64) {
			self.open_learn_session(None, now_ms);
		}

		/// State key tuple for `Bridge` interaction-epoch invalidation on Learn frames.
		#[cfg_attr(not(target_os = "android"), allow(dead_code))]
		pub(crate) fn learn_state_key(&self) -> (u64, u8, usize, usize) {
			self.learn.state_key()
		}

		/// Renders the active Learn card (`Prompt` / `Reveal` / `Grade` / `Done`)
		/// into `m` and returns `(list_items, focus_id, primary_action)`.
		pub(crate) fn render_learn(&self, m: &mut Model) -> (Vec<ListItem>, String, String) {
			let view = self.learn.frame_view();
			m.right_lines.clear();
			m.sensitive = false;
			m.title = view.title;
			m.lines = view.lines;
			m.footer = view.footer;
			m.review = view.review;
			m.list = !view.list_items.is_empty();
			m.page = view.page;
			m.pages = view.pages;
			let list_items = view
				.list_items
				.into_iter()
				.map(|item| ListItem {
					id:        item.id,
					label:     item.label,
					sub:       None,
					target_id: Some(item.target_id),
					badge:     None,
					selected:  item.selected,
				})
				.collect();
			(list_items, view.focus_id, view.primary_action.to_owned())
		}

		/// Populates the structured [`HudData`] payload for `HudView::Learn`
		/// (`kind: "learn"`, private notification fields scrubbed).
		#[cfg_attr(not(target_os = "android"), allow(dead_code))]
		pub(crate) fn build_learn_hud(&self, mut base: HudData) -> HudData {
			base.scrub_private();
			base.kind = String::from("learn");
			base
		}

		#[cfg_attr(not(target_os = "android"), allow(dead_code))]
		pub(crate) fn clear_telegram(&mut self) {
			self.tg_notices.clear();
			self.tg_level = NoticeLevel::Apps;
			self.tg_app_cursor = 0;
			self.tg_chat_cursor = 0;
			self.tg_thread_page = 0;
			self.tg_reply = None;
			self.tg_feedback = None;
			self.tg_seeded = false;
			self.tg_seen.clear();
			self.toast = None;
		}

		pub(crate) fn tg_review_active(&self) -> bool {
			matches!(
				self.tg_reply.as_ref().map(|r| &r.phase),
				Some(
					ReplyPhase::Review { .. }
						| ReplyPhase::ConfirmDictating { .. }
						| ReplyPhase::ConfirmTranscribing { .. }
				)
			)
		}

		/// A lost release or a detached lens must restore a temporarily opened mic.
		pub(crate) fn release_ptt(&mut self) -> bool {
			std::mem::take(&mut self.ptt_active)
		}

		pub(crate) fn tg_reply_active(&self) -> bool {
			self.tg_reply.is_some()
		}

		pub(crate) fn set_reply_feedback(&mut self, message: String, now_ms: u64) {
			self.tg_feedback = Some(Feedback {
				message,
				until_ms: now_ms.saturating_add(FEEDBACK_MS),
			});
		}

		pub(crate) fn active_feedback(&self, now_ms: u64) -> Option<&str> {
			self.tg_feedback
				.as_ref()
				.filter(|f| now_ms < f.until_ms)
				.map(|f| f.message.as_str())
		}

		/// Handles an asynchronous STT result for a G2 voice reply or voice
		/// confirmation inside `Review` mode.
		pub(crate) fn on_reply_stt(
			&mut self,
			result: Result<String, String>,
			now_ms: u64,
		) -> HudCmd {
			let Some(session) = self.tg_reply.take() else {
				return HudCmd::None;
			};
			match session.phase {
				ReplyPhase::Dictating | ReplyPhase::Transcribing => match result {
					Ok(raw) => {
						let text = raw.trim().to_owned();
						if text.is_empty() {
							self.set_reply_feedback(String::from("Речь не распознана"), now_ms);
						} else {
							self.tg_reply = Some(ReplySession {
								notice_id:  session.notice_id,
								chat:       session.chat,
								can_reply:  session.can_reply,
								started_ms: now_ms,
								phase:      ReplyPhase::Review { text, scroll: 0 },
							});
						}
						HudCmd::None
					},
					Err(err) => {
						self.set_reply_feedback(clamp(&err, 32), now_ms);
						HudCmd::None
					},
				},
				ReplyPhase::ConfirmDictating { text }
				| ReplyPhase::ConfirmTranscribing { text } => match result {
					Ok(spoken) => {
						if spoken.trim().is_empty() {
							// Accidental release before mic started: restore Review without
							// losing the dictated reply text.
							self.tg_reply = Some(ReplySession {
								notice_id:  session.notice_id,
								chat:       session.chat,
								can_reply:  session.can_reply,
								started_ms: now_ms,
								phase:      ReplyPhase::Review { text, scroll: 0 },
							});
							return HudCmd::None;
						}
						match classify_review_voice(&spoken) {
							ReviewVoiceDecision::Send => HudCmd::TgReplySend {
								notice_id: session.notice_id,
								chat:      session.chat,
								text,
							},
							// Both explicit negation and uncertain non-empty speech safely
							// save a draft — NEVER send on ambiguity!
							ReviewVoiceDecision::Draft | ReviewVoiceDecision::Uncertain => {
								HudCmd::TgReplyDraft {
									notice_id: session.notice_id,
									chat:      session.chat,
									text,
								}
							},
						}
					},
					Err(_) => {
						self.tg_reply = Some(ReplySession {
							notice_id:  session.notice_id,
							chat:       session.chat,
							can_reply:  session.can_reply,
							started_ms: now_ms,
							phase:      ReplyPhase::Review { text, scroll: 0 },
						});
						HudCmd::None
					},
				},
				ReplyPhase::Review { text, scroll } => {
					self.tg_reply = Some(ReplySession {
						notice_id:  session.notice_id,
						chat:       session.chat,
						can_reply:  session.can_reply,
						started_ms: session.started_ms,
						phase:      ReplyPhase::Review { text, scroll },
					});
					HudCmd::None
				},
			}
		}

		/// Active app groups in deterministic order: `(app_key, count_of_items)`.
		pub(crate) fn active_apps(&self) -> Vec<(&'static str, usize)> {
			let mut groups = Vec::new();
			for app in APP_ORDER {
				let count = self
					.tg_notices
					.iter()
					.filter(|n| n.normalized_app() == app)
					.count();
				if count > 0 {
					groups.push((app, count));
				}
			}
			groups
		}

		/// Notices belonging to `app` in newest-first order.
		pub(crate) fn app_notices(&self, app: &str) -> Vec<&TelegramNotice> {
			self.tg_notices
				.iter()
				.filter(|n| n.normalized_app() == app)
				.collect()
		}

		/// Updates the RAM-only notification list from Android and pops back
		/// gracefully when viewed chats/items vanish (`onNotificationRemoved`).
		pub(crate) fn sync_telegram(&mut self, notices: Vec<TelegramNotice>, now_ms: u64) {
			let had_notices = !self.tg_notices.is_empty();
			if !self.tg_seeded {
				for n in &notices {
					self.remember_tg(&n.id);
				}
				self.tg_seeded = true;
			} else if let Some(newest) = notices.iter().find(|n| !self.tg_seen.contains(&n.id)) {
				let toast = Toast {
					app:      newest.normalized_app().to_owned(),
					chat:     newest.chat_title().to_owned(),
					preview:  newest.preview.clone(),
					until_ms: now_ms.saturating_add(TOAST_MS),
				};
				for n in &notices {
					self.remember_tg(&n.id);
				}
				self.toast = Some(toast);
			}
			self.tg_notices = notices;

			// Reconcile 3-level navigation tree cleanly so vanished notices
			// never leave stale cursors or panics.
			match self.tg_level.clone() {
				NoticeLevel::Thread { app, notice_id } => {
					let still_here = self.tg_notices.iter().any(|n| n.id == notice_id);
					if !still_here {
						let app_remaining = self.app_notices(&app).len();
						if app_remaining > 0 {
							self.tg_level = NoticeLevel::Chats { app };
							self.tg_chat_cursor = self.tg_chat_cursor.min(app_remaining - 1);
							self.tg_thread_page = 0;
						} else if !self.tg_notices.is_empty() {
							self.tg_level = NoticeLevel::Apps;
							self.tg_chat_cursor = 0;
							self.tg_thread_page = 0;
						} else {
							self.tg_level = NoticeLevel::Apps;
							self.tg_app_cursor = 0;
							self.tg_chat_cursor = 0;
							self.tg_thread_page = 0;
							if self.view == HudView::Telegram && self.tg_reply.is_none() {
								self.view = HudView::Dashboard;
							}
						}
					}
				},
				NoticeLevel::Chats { app } => {
					let app_remaining = self.app_notices(&app).len();
					if app_remaining == 0 {
						self.tg_chat_cursor = 0;
						self.tg_thread_page = 0;
						self.tg_level = NoticeLevel::Apps;
						if self.tg_notices.is_empty()
							&& self.view == HudView::Telegram
							&& self.tg_reply.is_none()
						{
							self.view = HudView::Dashboard;
						}
					} else {
						self.tg_chat_cursor = self.tg_chat_cursor.min(app_remaining - 1);
					}
				},
				NoticeLevel::Apps => {
					if had_notices
						&& self.tg_notices.is_empty()
						&& self.view == HudView::Telegram
						&& self.tg_reply.is_none()
					{
						self.view = HudView::Dashboard;
					}
				},
			}

			let apps_len = self.active_apps().len();
			if apps_len == 0 {
				self.tg_app_cursor = 0;
			} else {
				self.tg_app_cursor = self.tg_app_cursor.min(apps_len - 1);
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
			let prefix = match toast.app.as_str() {
				"ozon" => "OZON",
				"yandex" => "YANDEX",
				_ => "TG",
			};
			let text = if toast.preview.is_empty() {
				format!("{prefix} · {}", toast.chat)
			} else if toast.app == "ayugram" {
				format!("{prefix} · {}: {}", toast.chat, toast.preview)
			} else {
				format!("{prefix} · {}", toast.preview)
			};
			Some(clamp(&text, 36))
		}

		/// Builds the Astra v3 §5 Home `Входящие` native `ListContainer` items.
		pub(crate) fn home_list_items(&self, waiting: usize, sessions_count: usize) -> Vec<ListItem> {
			let mut items = Vec::with_capacity(5);
			let ayu_count = self.app_notices("ayugram").len();
			let ayu_label = if ayu_count > 0 {
				format!("AyuGram ({ayu_count})")
			} else {
				String::from("AyuGram")
			};
			items.push(ListItem {
				id:        String::from("inbox:ayugram"),
				label:     ayu_label,
				sub:       None,
				target_id: Some(String::from("inbox:ayugram")),
				badge:     (ayu_count > 0).then(|| ayu_count.to_string()),
				selected:  items.is_empty(),
			});
			let ozon_count = self.app_notices("ozon").len();
			if ozon_count > 0 {
				items.push(ListItem {
					id:        String::from("inbox:ozon"),
					label:     if ozon_count > 1 {
						format!("Ozon ({ozon_count})")
					} else {
						String::from("Ozon")
					},
					sub:       None,
					target_id: Some(String::from("inbox:ozon")),
					badge:     Some(ozon_count.to_string()),
					selected:  false,
				});
			}
			let yandex_count = self.app_notices("yandex").len();
			if yandex_count > 0 {
				items.push(ListItem {
					id:        String::from("inbox:yandex"),
					label:     if yandex_count > 1 {
						format!("Яндекс Go ({yandex_count})")
					} else {
						String::from("Яндекс Go")
					},
					sub:       None,
					target_id: Some(String::from("inbox:yandex")),
					badge:     Some(yandex_count.to_string()),
					selected:  false,
				});
			}
			items.push(ListItem {
				id:        String::from("inbox:queue"),
				label:     if waiting > 0 {
					format!("Запросы Tern ({waiting})")
				} else {
					String::from("Запросы Tern")
				},
				sub:       None,
				target_id: Some(String::from("inbox:queue")),
				badge:     (waiting > 0).then(|| waiting.to_string()),
				selected:  false,
			});
			if sessions_count > 0 {
				items.push(ListItem {
					id:        String::from("inbox:sessions"),
					label:     format!("Сессии ({sessions_count})"),
					sub:       None,
					target_id: Some(String::from("inbox:sessions")),
					badge:     Some(sessions_count.to_string()),
					selected:  false,
				});
			}
			items.push(ListItem {
				id:        String::from("inbox:carly"),
				label:     String::from("Carly"),
				sub:       None,
				target_id: Some(String::from("inbox:carly")),
				badge:     None,
				selected:  false,
			});
			items
		}

		/// Builds the Astra v3 §5 left-column single-focus card (`ЖДЁТ`
		/// / `БЛОК` / `РАБОТА` / `тихо`) from the highest-priority `HudSession`.
		#[cfg_attr(not(target_os = "android"), allow(dead_code))]
		pub(crate) fn focus_card(
			&self,
			sessions: &[HudSession],
			online: bool,
			now_ms: u64,
		) -> FocusCard {
			if let Some(top) = sessions.first() {
				let status_label = match top.status.as_str() {
					"waiting" => "ЖДЁТ",
					"blocked" => "БЛОК",
					_ => "РАБОТА",
				};
				let age = relative_age(top.state_since, now_ms);
				FocusCard {
					status:     status_label.to_owned(),
					header:     clamp(&format!("{} · {} · {age}", top.harness, top.title), 24),
					detail:     clamp(&strip_tofu(&top.activity), 24),
					hint:       Some(String::from("Свайп: выбор")),
					session_id: Some(top.id.clone()),
				}
			} else if online {
				FocusCard {
					status:     String::from("тихо"),
					header:     String::from("Нет активных задач"),
					detail:     String::from("ПК на связи"),
					hint:       Some(String::from("Свайп: выбор")),
					session_id: None,
				}
			} else {
				FocusCard {
					status:     String::from("тихо"),
					header:     String::from("ПК не в сети"),
					detail:     String::from("Откройте Tern"),
					hint:       Some(String::from("Свайп: выбор")),
					session_id: None,
				}
			}
		}

		/// Renders Screen 3 (`Сессии`) showing prioritized `ЖДЁТ → БЛОК → РАБОТА`
		/// agent cards and returns native `ListItem` entries.
		#[cfg_attr(not(target_os = "android"), allow(dead_code))]
		pub(crate) fn render_sessions(
			&mut self,
			m: &mut Model,
			sessions: &[HudSession],
			now_ms: u64,
		) -> Vec<ListItem> {
			m.right_lines.clear();
			m.review = false;
			m.list = true;
			m.sensitive = false;
			if sessions.is_empty() {
				self.sessions_cursor = 0;
				m.title = String::from("СЕССИИ · тихо");
				m.lines = vec![String::from("Нет активных агентов")];
				m.page = 1;
				m.pages = 1;
				m.footer = String::from("2×: Домой");
				return Vec::new();
			}
			self.sessions_cursor = self.sessions_cursor.min(sessions.len() - 1);
			let page = self.sessions_cursor / TG_LINES;
			let pages = sessions.len().div_ceil(TG_LINES).max(1);
			m.title = format!("СЕССИИ · {}", sessions.len());
			m.lines = sessions
				.iter()
				.enumerate()
				.skip(page * TG_LINES)
				.take(TG_LINES)
				.map(|(i, s)| {
					let mark = if i == self.sessions_cursor { "›" } else { " " };
					let age = relative_age(s.state_since, now_ms);
					clamp(
						&format!("{mark}{} {} · {} · {age}", s.harness, s.title, s.state),
						38,
					)
				})
				.collect();
			m.page = page + 1;
			m.pages = pages;
			m.footer = String::from("Свайп: выбор · 2×: Домой");
			sessions
				.iter()
				.enumerate()
				.map(|(i, s)| {
					let age = relative_age(s.state_since, now_ms);
					ListItem {
						id:        format!("session:{}", s.id),
						label:     clamp(&format!("{} · {} · {age}", s.harness, s.title), 28),
						sub:       Some(clamp(&s.activity, 28)),
						target_id: Some(format!("session:{}", s.id)),
						badge:     Some(s.state.clone()),
						selected:  i == self.sessions_cursor,
					}
				})
				.collect()
		}

		/// Interaction key tuple for `Bridge` interaction-epoch invalidation.
		#[cfg_attr(not(target_os = "android"), allow(dead_code))]
		pub(crate) fn tg_state_key(&self) -> (u8, usize, usize, bool) {
			let depth = match &self.tg_level {
				NoticeLevel::Apps => 0,
				NoticeLevel::Chats { .. } => 1,
				NoticeLevel::Thread { .. } => 2,
			};
			let cursor = match &self.tg_level {
				NoticeLevel::Apps => self.tg_app_cursor,
				NoticeLevel::Chats { .. } => self.tg_chat_cursor,
				NoticeLevel::Thread { .. } => self.tg_thread_page,
			};
			let reply_stage = match self.tg_reply.as_ref().map(|r| &r.phase) {
				None => 0,
				Some(ReplyPhase::Dictating) => 1,
				Some(ReplyPhase::Transcribing) => 2,
				Some(ReplyPhase::Review { .. }) => 3,
				Some(ReplyPhase::ConfirmDictating { .. }) => 4,
				Some(ReplyPhase::ConfirmTranscribing { .. }) => 5,
			};
			(depth, cursor, reply_stage, self.tg_review_active())
		}

		/// Handles one validated G2 / Even R1 Ring gesture (legacy signature).
		#[cfg_attr(not(test), allow(dead_code))]
		pub(crate) fn on_gesture(
			&mut self,
			gesture: &str,
			source: &str,
			index: Option<usize>,
			ctx: GestureCtx,
		) -> HudCmd {
			self.on_gesture_v2(gesture, source, index, None, None, None, None, 0, ctx)
		}

		/// Handles one validated G2 / Even R1 Ring gesture with full Astra v3
		/// Protocol v2 targeting (`menu_item_id: 1..=7`, `target_id`,
		/// `list_index`, `hold_id`).
		#[allow(clippy::too_many_arguments)]
		pub(crate) fn on_gesture_v2(
			&mut self,
			gesture: &str,
			_source: &str,
			index: Option<usize>,
			menu_item_id: Option<u8>,
			target_id: Option<&str>,
			list_index: Option<usize>,
			hold_id: Option<&str>,
			sessions_count: usize,
			ctx: GestureCtx,
		) -> HudCmd {
			// Active Telegram Voice Reply / Review intercepts gestures cleanly.
			if self.view == HudView::Telegram && self.tg_reply.is_some() {
				return self.on_reply_gesture(gesture, target_id, ctx);
			}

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
					// Inside an AyuGram chat thread (Level 3): hold triggers voice reply!
					if self.view == HudView::Telegram
						&& let NoticeLevel::Thread { app, notice_id } = &self.tg_level
						&& app == "ayugram"
					{
						if let Some(notice) = self.tg_notices.iter().find(|n| n.id == *notice_id) {
							let chat = notice.chat_title().to_owned();
							let id = notice.id.clone();
							self.tg_reply = Some(ReplySession {
								notice_id:  id.clone(),
								chat:       chat.clone(),
								can_reply:  notice.can_reply,
								started_ms: ctx.now_ms,
								phase:      ReplyPhase::Dictating,
							});
							return HudCmd::TgReplyStart {
								notice_id: id,
								chat,
								is_confirm: false,
							};
						}
					}
					// Hold on Home (`Dashboard`) is reserved for G2 PTT → Carly
					// delegation (never legacy view-cycling mid-PTT!). Also skip
					// view-cycling whenever `hold_id` belongs to a G2 glasses mic PTT.
					let is_g2_ptt = hold_id.is_some_and(|h| h.starts_with("ptt-"));
					if self.view == HudView::Dashboard
						|| self.view == HudView::Learn
						|| self.view == HudView::BriefingOffer
						|| is_g2_ptt
					{
						return HudCmd::None;
					}
					if !ctx.review {
						self.view = self.view.next();
						if self.view == HudView::Telegram {
							self.tg_level = NoticeLevel::Apps;
						}
						if self.view == HudView::Queue {
							return HudCmd::QueueList;
						}
					}
					HudCmd::None
				},
				"hold_end" => {
					if self.release_ptt() {
						return HudCmd::Mute(true);
					}
					HudCmd::None
				},
				// Non-zero Even OS contextual menu IDs `1..=7` (`0` is forbidden by SDK).
				"menu" => {
					let menu_id = menu_item_id.or_else(|| index.and_then(|i| u8::try_from(i).ok()));
					match menu_id {
						Some(1) => {
							self.view = HudView::Dashboard;
							HudCmd::None
						},
						Some(2) => {
							self.view = HudView::Queue;
							HudCmd::QueueList
						},
						Some(3) => {
							self.view = HudView::Sessions;
							self.sessions_cursor = 0;
							HudCmd::None
						},
						Some(4) => {
							self.view = HudView::Telegram;
							self.tg_level = NoticeLevel::Apps;
							HudCmd::None
						},
						Some(5) => {
							self.view = HudView::Call;
							HudCmd::None
						},
						Some(6) => {
							if ctx.live {
								self.ptt_active = false;
								HudCmd::Mute(!ctx.muted)
							} else {
								self.view = HudView::Learn;
								HudCmd::LearnOpen
							}
						},
						Some(7) => {
							if ctx.live {
								self.ptt_active = false;
								HudCmd::EndCall
							} else {
								HudCmd::None
							}
						},
						_ => HudCmd::None,
					}
				},
				"select" => match self.view {
					HudView::Dashboard => {
						// 1× tap NEVER gets hijacked by a transient toast banner!
						// Resolve explicit `targetId` or native `ListContainer` `listIndex`
						// (including index 0) first.
						let resolved_target: Option<String> = target_id
							.filter(|s| !s.is_empty())
							.map(str::to_owned)
							.or_else(|| {
								let idx = list_index.or(index)?;
								self.home_list_items(ctx.waiting, sessions_count)
									.get(idx)
									.map(|item| item.id.clone())
							});
						match resolved_target.as_deref() {
							Some("inbox:ayugram") => {
								self.view = HudView::Telegram;
								if self.app_notices("ayugram").is_empty() {
									self.tg_level = NoticeLevel::Apps;
								} else {
									self.tg_level = NoticeLevel::Chats { app: String::from("ayugram") };
									self.tg_chat_cursor = 0;
								}
								HudCmd::None
							},
							Some("inbox:ozon") => {
								self.view = HudView::Telegram;
								let list = self.app_notices("ozon");
								if let Some(first) = list.first() && list.len() == 1 {
									self.tg_level = NoticeLevel::Thread {
										app:       String::from("ozon"),
										notice_id: first.id.clone(),
									};
									self.tg_thread_page = 0;
								} else {
									self.tg_level = NoticeLevel::Chats { app: String::from("ozon") };
									self.tg_chat_cursor = 0;
								}
								HudCmd::None
							},
							Some("inbox:yandex") => {
								self.view = HudView::Telegram;
								let list = self.app_notices("yandex");
								if let Some(first) = list.first() && list.len() == 1 {
									self.tg_level = NoticeLevel::Thread {
										app:       String::from("yandex"),
										notice_id: first.id.clone(),
									};
									self.tg_thread_page = 0;
								} else {
									self.tg_level = NoticeLevel::Chats { app: String::from("yandex") };
									self.tg_chat_cursor = 0;
								}
								HudCmd::None
							},
							Some("inbox:queue") => {
								self.view = HudView::Queue;
								HudCmd::QueueList
							},
							Some("inbox:sessions") => {
								self.view = HudView::Sessions;
								self.sessions_cursor = 0;
								HudCmd::None
							},
							Some("inbox:carly") => {
								self.view = HudView::Call;
								HudCmd::None
							},
							_ if ctx.waiting > 0 => {
								self.view = HudView::Queue;
								HudCmd::QueueList
							},
							_ => HudCmd::RefreshLimits,
						}
					},
					HudView::Queue => {
						if ctx.review {
							HudCmd::QueueConfirm
						} else if let Some(idx) = list_index.or(index) {
							if ctx.list {
								HudCmd::QueueOpenIndex(idx)
							} else {
								HudCmd::QueueSelectOption(idx)
							}
						} else {
							HudCmd::QueueOpenSelected
						}
					},
					HudView::Sessions => {
						if let Some(idx) = list_index.or(index)
							&& sessions_count > 0
						{
							self.sessions_cursor = idx.min(sessions_count - 1);
						}
						if ctx.waiting > 0 {
							self.view = HudView::Queue;
							HudCmd::QueueList
						} else {
							HudCmd::None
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
						match self.tg_level.clone() {
							NoticeLevel::Apps => {
								let groups = self.active_apps();
								let chosen_idx = if let Some(name) = target_id.and_then(|s| s.strip_prefix("app:")) {
									let Some(i) = groups.iter().position(|(a, _)| *a == name) else {
										return HudCmd::None;
									};
									i
								} else {
									list_index.or(index).unwrap_or(self.tg_app_cursor)
								};
								if let Some(&(app, count)) = groups.get(chosen_idx) {
									let single_id = if app != "ayugram" && count == 1 {
										self.app_notices(app).first().map(|n| n.id.clone())
									} else {
										None
									};
									self.tg_app_cursor = chosen_idx;
									if let Some(notice_id) = single_id {
										self.tg_level = NoticeLevel::Thread {
											app: app.to_owned(),
											notice_id,
										};
										self.tg_thread_page = 0;
									} else {
										self.tg_level = NoticeLevel::Chats { app: app.to_owned() };
										self.tg_chat_cursor = 0;
									}
								}
							},
							NoticeLevel::Chats { app } => {
								let (chosen, chosen_id) = {
									let list = self.app_notices(&app);
									let idx = if let Some(target) = target_id {
										let id = target.strip_prefix("chat:").unwrap_or(target);
										let Some(i) = list.iter().position(|n| n.id == id) else {
											return HudCmd::None;
										};
										i
									} else {
										list_index.or(index).unwrap_or(self.tg_chat_cursor)
									};
									(idx, list.get(idx).map(|n| n.id.clone()))
								};
								if let Some(notice_id) = chosen_id {
									self.tg_chat_cursor = chosen;
									self.tg_level = NoticeLevel::Thread { app, notice_id };
									self.tg_thread_page = 0;
								}
							},
							NoticeLevel::Thread { .. } => {},
						}
						HudCmd::None
					},
					HudView::Learn => {
						let Some(target) = target_id.filter(|s| !s.is_empty()) else {
							return HudCmd::None;
						};
						if self.learn.matches_advance_target(target).is_some() {
							HudCmd::LearnAdvance { target_id: target.to_owned() }
						} else if self.learn.parse_grade_target(target).is_some() {
							HudCmd::LearnGrade { target_id: target.to_owned() }
						} else {
							HudCmd::None
						}
					},
					HudView::BriefingOffer => {
						let Some(offer) = self.briefing_offer.clone() else {
							self.view = HudView::Dashboard;
							return HudCmd::None;
						};
						let accept_id = format!("briefing:accept:{}:{}", offer.proposal_id, offer.revision);
						let later_id = format!("briefing:later:{}:{}", offer.proposal_id, offer.revision);
						let accept = match (target_id, list_index.or(index)) {
							(Some(t), _) if t == accept_id => true,
							(Some(t), _) if t == later_id => false,
							(_, Some(0)) => true,
							(_, Some(_)) => false,
							_ => self.briefing_cursor == 0,
						};
						if accept {
							HudCmd::AcceptBriefingOffer {
								proposal_id: offer.proposal_id,
								revision:    offer.revision,
								script:      offer.script,
							}
						} else {
							HudCmd::DismissBriefingOffer {
								proposal_id: offer.proposal_id,
								revision:    offer.revision,
							}
						}
					},
				},
				"back" | "double" => match self.view {
					HudView::Dashboard => HudCmd::None,
					HudView::BriefingOffer => {
						if let Some(offer) = self.briefing_offer.clone() {
							HudCmd::DismissBriefingOffer {
								proposal_id: offer.proposal_id,
								revision:    offer.revision,
							}
						} else {
							self.view = HudView::Dashboard;
							HudCmd::None
						}
					},
					HudView::Learn => {
						self.view = HudView::Dashboard;
						HudCmd::None
					},
					HudView::Queue => {
						if !ctx.list {
							HudCmd::QueueBack
						} else {
							self.view = HudView::Dashboard;
							HudCmd::None
						}
					},
					HudView::Sessions => {
						self.view = HudView::Dashboard;
						HudCmd::None
					},
					HudView::Telegram => {
						match self.tg_level.clone() {
							NoticeLevel::Thread { app, .. } => {
								self.tg_thread_page = 0;
								let app_count = self.app_notices(&app).len();
								if app != "ayugram" && app_count <= 1 {
									self.tg_level = NoticeLevel::Apps;
								} else {
									self.tg_level = NoticeLevel::Chats { app };
								}
							},
							NoticeLevel::Chats { .. } => {
								self.tg_level = NoticeLevel::Apps;
								self.tg_chat_cursor = 0;
							},
							NoticeLevel::Apps => {
								self.view = HudView::Dashboard;
							},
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
						HudView::Sessions => {
							let max_idx = sessions_count.saturating_sub(1);
							if down {
								self.sessions_cursor = (self.sessions_cursor + 1).min(max_idx);
							} else {
								self.sessions_cursor = self.sessions_cursor.saturating_sub(1);
							}
							HudCmd::None
						},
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
							match &self.tg_level {
								NoticeLevel::Apps => {
									let max_idx = self.active_apps().len().saturating_sub(1);
									if down {
										self.tg_app_cursor = (self.tg_app_cursor + 1).min(max_idx);
									} else {
										self.tg_app_cursor = self.tg_app_cursor.saturating_sub(1);
									}
								},
								NoticeLevel::Chats { app } => {
									let max_idx = self.app_notices(app).len().saturating_sub(1);
									if down {
										self.tg_chat_cursor = (self.tg_chat_cursor + 1).min(max_idx);
									} else {
										self.tg_chat_cursor = self.tg_chat_cursor.saturating_sub(1);
									}
								},
								NoticeLevel::Thread { .. } => {
									if down {
										self.tg_thread_page = self.tg_thread_page.saturating_add(1);
									} else {
										self.tg_thread_page = self.tg_thread_page.saturating_sub(1);
									}
								},
							}
							HudCmd::None
						},
						HudView::Learn => {
							self.learn.step(down);
							HudCmd::None
						},
						HudView::BriefingOffer => {
							self.briefing_cursor = usize::from(down);
							HudCmd::None
						},
					}
				},
				_ => HudCmd::None,
			}
		}

		fn on_reply_gesture(
			&mut self,
			gesture: &str,
			target_id: Option<&str>,
			ctx: GestureCtx,
		) -> HudCmd {
			let Some(session) = self.tg_reply.take() else {
				return HudCmd::None;
			};
			match session.phase {
				ReplyPhase::Dictating => match gesture {
					"hold_end" => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::Transcribing,
							..session
						});
						HudCmd::TgReplyFinish
					},
					"back" | "double" => HudCmd::TgReplyCancel,
					_ => {
						self.tg_reply = Some(session);
						HudCmd::None
					},
				},
				ReplyPhase::Transcribing => match gesture {
					"back" | "double" => HudCmd::TgReplyCancel,
					_ => {
						self.tg_reply = Some(session);
						HudCmd::None
					},
				},
				ReplyPhase::Review { text, scroll } => match gesture {
					// Safety invariant: 2× (`back` / `double`) ALWAYS saves draft & goes
					// back — NEVER sends!
					"back" | "double" => HudCmd::TgReplyDraft {
						notice_id: session.notice_id,
						chat:      session.chat,
						text,
					},
					// 1× tap only sends when explicitly targeting `review_send`; plain tap
					// defaults safely to saving a draft.
					"select" => {
						if target_id == Some("review_send") {
							HudCmd::TgReplySend {
								notice_id: session.notice_id,
								chat:      session.chat,
								text,
							}
						} else {
							HudCmd::TgReplyDraft {
								notice_id: session.notice_id,
								chat:      session.chat,
								text,
							}
						}
					},
					// Hold: enters separate Review voice-confirmation stage ("устраивает").
					"hold_start" => {
						let notice_id = session.notice_id.clone();
						let chat = session.chat.clone();
						self.tg_reply = Some(ReplySession {
							started_ms: ctx.now_ms,
							phase:      ReplyPhase::ConfirmDictating { text },
							..session
						});
						HudCmd::TgReplyStart { notice_id, chat, is_confirm: true }
					},
					"up" => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::Review { text, scroll: scroll.saturating_sub(1) },
							..session
						});
						HudCmd::None
					},
					"down" => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::Review { text, scroll: scroll.saturating_add(1) },
							..session
						});
						HudCmd::None
					},
					_ => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::Review { text, scroll },
							..session
						});
						HudCmd::None
					},
				},
				ReplyPhase::ConfirmDictating { text } => match gesture {
					"hold_end" => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::ConfirmTranscribing { text },
							..session
						});
						HudCmd::TgReplyFinish
					},
					"back" | "double" => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::Review { text, scroll: 0 },
							..session
						});
						HudCmd::TgReplyCancel
					},
					_ => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::ConfirmDictating { text },
							..session
						});
						HudCmd::None
					},
				},
				ReplyPhase::ConfirmTranscribing { text } => match gesture {
					"back" | "double" => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::Review { text, scroll: 0 },
							..session
						});
						HudCmd::TgReplyCancel
					},
					_ => {
						self.tg_reply = Some(ReplySession {
							phase: ReplyPhase::ConfirmTranscribing { text },
							..session
						});
						HudCmd::None
					},
				},
			}
		}

		/// Renders the 3-level Notification Tree or active Voice Reply Review
		/// into `m`.
		pub(crate) fn render_telegram(&mut self, m: &mut Model, enabled: bool, now_ms: u64) {
			m.right_lines.clear();

			if let Some(session) = self.tg_reply.as_mut() {
				m.sensitive = true;
				m.list = false;
				let chat = clamp(&session.chat, 24);
				match &mut session.phase {
					ReplyPhase::Dictating => {
						m.review = false;
						m.title = format!("ДИКТОВКА › {chat}");
						m.lines = vec![
							String::from("Говорите ответ…"),
							String::from("Отпустите для распознавания"),
						];
						m.page = 1;
						m.pages = 1;
						m.footer = String::from("Отпустите: Стоп · 2×: Отмена");
					},
					ReplyPhase::Transcribing => {
						m.review = false;
						m.title = format!("ДИКТОВКА › {chat}");
						m.lines = vec![String::from("Распознаю речь…")];
						m.page = 1;
						m.pages = 1;
						m.footer = String::from("2×: Отмена");
					},
					ReplyPhase::Review { text, scroll } => {
						let wrapped = wrap_lines(text, 34);
						let pages = wrapped.len().div_ceil(TG_LINES).max(1);
						*scroll = (*scroll).min(pages - 1);
						m.review = true;
						m.title = format!("ОТВЕТ › {chat}");
						m.lines = wrapped
							.into_iter()
							.skip(*scroll * TG_LINES)
							.take(TG_LINES)
							.collect();
						if m.lines.is_empty() {
							m.lines.push(String::from("(пусто)"));
						}
						m.page = *scroll + 1;
						m.pages = pages;
						m.footer = String::from("Удерж: «Устраивает» · 2×: Черновик");
					},
					ReplyPhase::ConfirmDictating { text } => {
						m.review = true;
						m.title = format!("ПОДТВЕРДИТЕ › {chat}");
						let mut lines = vec![String::from("Скажите «устраивает» или «черновик»")];
						lines.extend(wrap_lines(text, 34).into_iter().take(3));
						m.lines = lines;
						m.page = 1;
						m.pages = 1;
						m.footer = String::from("Отпустите: Применить · 2×: Назад");
					},
					ReplyPhase::ConfirmTranscribing { text } => {
						m.review = true;
						m.title = format!("ПРОВЕРКА › {chat}");
						let mut lines = vec![String::from("Распознаю команду…")];
						lines.extend(wrap_lines(text, 34).into_iter().take(3));
						m.lines = lines;
						m.page = 1;
						m.pages = 1;
						m.footer = String::from("2×: Назад");
					},
				}
				return;
			}

			m.review = false;
			if !enabled {
				m.list = true;
				m.title = "УВЕДОМЛЕНИЯ · Выкл.".into();
				m.lines = vec![
					"Включите «AyuGram + Доставка»".into(),
					"в настройках Even G2 в Tern".into(),
				];
				m.footer = "2×: Дашборд".into();
				m.page = 1;
				m.pages = 1;
				m.sensitive = false;
				return;
			}
			if self.tg_notices.is_empty() {
				m.list = true;
				m.title = self
					.active_feedback(now_ms)
					.map(str::to_owned)
					.unwrap_or_else(|| String::from("УВЕДОМЛЕНИЯ · Пусто"));
				m.lines = vec!["Нет новых уведомлений".into()];
				m.footer = "2×: Дашборд".into();
				m.page = 1;
				m.pages = 1;
				m.sensitive = false;
				return;
			}

			m.sensitive = true;
			match self.tg_level.clone() {
				NoticeLevel::Apps => {
					m.list = true;
					let groups = self.active_apps();
					let total = groups.len();
					self.tg_app_cursor = self.tg_app_cursor.min(total.saturating_sub(1));
					m.title = self
						.active_feedback(now_ms)
						.map(str::to_owned)
						.unwrap_or_else(|| format!("УВЕДОМЛЕНИЯ · {}", self.tg_notices.len()));
					m.lines = groups
						.iter()
						.enumerate()
						.map(|(i, (app, count))| {
							let mark = if i == self.tg_app_cursor { "›" } else { " " };
							let label = format_app_group_label(app, *count);
							clamp(&format!("{mark}{label}"), 36)
						})
						.collect();
					m.page = 1;
					m.pages = 1;
					m.footer = "Tap: Открыть · Hold: Вид".into();
				},
				NoticeLevel::Chats { app } => {
					m.list = true;
					let total = self.app_notices(&app).len();
					if total == 0 {
						self.tg_level = NoticeLevel::Apps;
						self.render_telegram(m, enabled, now_ms);
						return;
					}
					self.tg_chat_cursor = self.tg_chat_cursor.min(total - 1);
					let cursor = self.tg_chat_cursor;
					let page = cursor / TG_LINES;
					let pages = total.div_ceil(TG_LINES).max(1);
					let list = self.app_notices(&app);
					m.title = self
						.active_feedback(now_ms)
						.map(str::to_owned)
						.unwrap_or_else(|| format!("{} · {total}", app_display_name(&app)));
					m.lines = list
						.iter()
						.enumerate()
						.skip(page * TG_LINES)
						.take(TG_LINES)
						.map(|(i, n)| {
							let mark = if i == cursor { "›" } else { " " };
							let age = relative_age(n.time_ms, now_ms);
							let head = if app == "ayugram" {
								format!("{} ({}) · {age}", n.chat_title(), n.message_count())
							} else {
								format!("{} · {age}", n.chat_title())
							};
							let row = if n.preview.trim().is_empty() {
								format!("{mark}{head}")
							} else {
								format!("{mark}{head} — {}", n.preview.trim())
							};
							clamp(&row, 38)
						})
						.collect();
					m.page = page + 1;
					m.pages = pages;
					m.footer = "Tap: Читать · 2×: Приложения".into();
				},
				NoticeLevel::Thread { app, notice_id } => {
					m.list = false;
					let Some(notice) = self.tg_notices.iter().find(|n| n.id == notice_id) else {
						self.tg_level = NoticeLevel::Chats { app };
						self.render_telegram(m, enabled, now_ms);
						return;
					};
					let chat_title = notice.chat_title().to_owned();
					let msgs = notice.thread_messages();
					let mut body = Vec::new();
					for msg in &msgs {
						let ts = if msg.time_ms > 0 {
							format!("{} ", format_hhmm(msg.time_ms))
						} else {
							String::new()
						};
						let sender_part = if !msg.sender.trim().is_empty()
							&& !msg.sender.trim().eq_ignore_ascii_case(&chat_title)
						{
							format!("{}: ", msg.sender.trim())
						} else {
							String::new()
						};
						let content = if msg.text.trim().is_empty() {
							"(без текста)"
						} else {
							msg.text.trim()
						};
						body.extend(wrap_lines(&format!("{ts}{sender_part}{content}"), 36));
					}
					if body.is_empty() {
						body.push(String::from("(без текста)"));
					}
					let pages = body.len().div_ceil(TG_LINES).max(1);
					self.tg_thread_page = self.tg_thread_page.min(pages - 1);
					m.title = self
						.active_feedback(now_ms)
						.map(str::to_owned)
						.unwrap_or_else(|| clamp(&chat_title, 34));
					m.lines = body
						.into_iter()
						.skip(self.tg_thread_page * TG_LINES)
						.take(TG_LINES)
						.collect();
					m.page = self.tg_thread_page + 1;
					m.pages = pages;
					m.footer = if app == "ayugram" {
						"Hold: Ответить · 2×: Чаты".into()
					} else {
						"Свайп: Читать · 2×: Назад".into()
					};
				},
			}
		}

		/// Populates the structured [`HudData`] payload for `HudView::Telegram`
		/// (`tree`, `thread`, `voice_dictate`, or `voice_review`).
		pub(crate) fn build_telegram_hud(
			&self,
			mut base: HudData,
			enabled: bool,
			now_ms: u64,
		) -> HudData {
			base.tree = None;
			base.thread = None;
			base.voice = None;

			if let Some(session) = &self.tg_reply {
				let chat = clamp(&session.chat, 24);
				let elapsed_sec = ((now_ms.saturating_sub(session.started_ms)) / 1000) as u32;
				match &session.phase {
					ReplyPhase::Dictating => {
						base.kind = String::from("voice_dictate");
						base.voice = Some(HudVoice {
							chat,
							stage: String::from("dictating"),
							elapsed_sec,
							text: String::from("Говорите ответ…"),
						});
					},
					ReplyPhase::Transcribing => {
						base.kind = String::from("voice_dictate");
						base.voice = Some(HudVoice {
							chat,
							stage: String::from("dictating"),
							elapsed_sec,
							text: String::from("Распознаю речь…"),
						});
					},
					ReplyPhase::Review { text, .. } => {
						base.kind = String::from("voice_review");
						base.voice = Some(HudVoice {
							chat,
							stage: String::from("review"),
							elapsed_sec: 0,
							text: text.clone(),
						});
					},
					ReplyPhase::ConfirmDictating { text } => {
						base.kind = String::from("voice_review");
						base.voice = Some(HudVoice {
							chat,
							stage: String::from("review"),
							elapsed_sec,
							text: text.clone(),
						});
					},
					ReplyPhase::ConfirmTranscribing { text } => {
						base.kind = String::from("voice_review");
						base.voice = Some(HudVoice {
							chat,
							stage: String::from("review"),
							elapsed_sec: 0,
							text: text.clone(),
						});
					},
				}
				return base;
			}

			if !enabled || self.tg_notices.is_empty() {
				base.kind = String::from("tree");
				base.tree = Some(HudTree {
					level: String::from("apps"),
					apps:  Vec::new(),
					chats: Vec::new(),
				});
				return base;
			}

			match &self.tg_level {
				NoticeLevel::Apps => {
					let groups = self.active_apps();
					let cursor = self.tg_app_cursor.min(groups.len().saturating_sub(1));
					let apps = groups
						.iter()
						.enumerate()
						.map(|(i, (app, count))| HudTreeApp {
							id:     (*app).to_owned(),
							label:  app_display_name(app).to_owned(),
							sub:    format_app_group_sub(app, *count),
							active: i == cursor,
						})
						.collect();
					let chats = groups
						.get(cursor)
						.map(|(app, _)| {
							self
								.app_notices(app)
								.into_iter()
								.take(TG_LINES)
								.map(|n| make_tree_chat(n, now_ms, false))
								.collect()
						})
						.unwrap_or_default();
					base.kind = String::from("tree");
					base.tree = Some(HudTree { level: String::from("apps"), apps, chats });
				},
				NoticeLevel::Chats { app } => {
					let groups = self.active_apps();
					let apps = groups
						.iter()
						.map(|(key, count)| HudTreeApp {
							id:     (*key).to_owned(),
							label:  app_display_name(key).to_owned(),
							sub:    format_app_group_sub(key, *count),
							active: *key == app.as_str(),
						})
						.collect();
					let list = self.app_notices(app);
					let cursor = self.tg_chat_cursor.min(list.len().saturating_sub(1));
					let page = cursor / TG_LINES;
					let chats = list
						.iter()
						.enumerate()
						.skip(page * TG_LINES)
						.take(TG_LINES)
						.map(|(i, n)| make_tree_chat(n, now_ms, i == cursor))
						.collect();
					base.kind = String::from("tree");
					base.tree = Some(HudTree { level: String::from("chats"), apps, chats });
				},
				NoticeLevel::Thread { app, notice_id } => {
					if let Some(notice) = self.tg_notices.iter().find(|n| n.id == *notice_id) {
						let chat_title = notice.chat_title();
						let msgs = notice.thread_messages();
						let total = msgs.len();
						let messages = msgs
							.iter()
							.enumerate()
							.map(|(idx, msg)| {
								let sender = if !msg.sender.trim().is_empty() {
									msg.sender.trim().to_owned()
								} else {
									chat_title.to_owned()
								};
								let time = if msg.time_ms > 0 {
									format_hhmm(msg.time_ms)
								} else {
									String::new()
								};
								let text = if !msg.text.trim().is_empty() {
									msg.text.trim().to_owned()
								} else {
									String::from("(без текста)")
								};
								HudThreadMsg { sender, time, text, latest: idx + 1 == total }
							})
							.collect();
						base.kind = String::from("thread");
						base.thread = Some(HudThread {
							app:       app_display_name(app).to_owned(),
							chat:      clamp(chat_title, 28),
							count:     notice.message_count(),
							can_reply: notice.can_reply,
							messages,
						});
					} else {
						base.kind = String::from("tree");
						base.tree = Some(HudTree {
							level: String::from("apps"),
							apps:  Vec::new(),
							chats: Vec::new(),
						});
					}
				},
			}
			base
		}
	}

	fn make_tree_chat(n: &TelegramNotice, now_ms: u64, selected: bool) -> HudTreeChat {
		let preview = if !n.preview.trim().is_empty() {
			n.preview.split_whitespace().collect::<Vec<_>>().join(" ")
		} else {
			n.messages
				.last()
				.map(|m| m.text.split_whitespace().collect::<Vec<_>>().join(" "))
				.unwrap_or_default()
		};
		HudTreeChat {
			id: n.id.clone(),
			name: clamp(n.chat_title(), 22),
			count: n.message_count(),
			age: relative_age(n.time_ms, now_ms),
			preview: clamp(&preview, 42),
			selected,
		}
	}

	fn format_app_group_sub(app: &str, count: usize) -> String {
		match app {
			"ayugram" => {
				let word = match count % 100 {
					11..=19 => "чатов",
					n if n % 10 == 1 => "чат",
					n if matches!(n % 10, 2..=4) => "чата",
					_ => "чатов",
				};
				format!("{count} {word}")
			},
			"ozon" | "yandex" => {
				let word = match count % 100 {
					11..=19 => "заказов",
					n if n % 10 == 1 => "заказ",
					n if matches!(n % 10, 2..=4) => "заказа",
					_ => "заказов",
				};
				format!("{count} {word}")
			},
			_ => count.to_string(),
		}
	}

	fn app_display_name(app: &str) -> &'static str {
		match app {
			"ozon" => "Ozon Доставка",
			"yandex" => "Яндекс Go",
			_ => "AyuGram",
		}
	}

	fn format_app_group_label(app: &str, count: usize) -> String {
		match app {
			"ayugram" => {
				let word = match count % 100 {
					11..=19 => "чатов",
					n if n % 10 == 1 => "чат",
					n if matches!(n % 10, 2..=4) => "чата",
					_ => "чатов",
				};
				format!("AyuGram · {count} {word}")
			},
			"ozon" => format!("Ozon Доставка · {count}"),
			"yandex" => format!("Яндекс Go · {count}"),
			_ => format!("{app} · {count}"),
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
