use audio::{Status, TelegramMessage, TelegramNotice};
use display::hud::{
	GestureCtx, Hud, HudCmd, HudView, NoticeLevel, ReviewVoiceDecision, classify_review_voice,
	menu_items, recording_status,
};

use super::*;

fn ctx(live: bool, muted: bool, speaking: bool, waiting: usize, now_ms: u64) -> GestureCtx {
	GestureCtx {
		live,
		muted,
		speaking,
		waiting,
		list: true,
		review: false,
		reading: false,
		limits_pages: 3,
		now_ms,
	}
}

#[test]
fn hud_cycles_views_on_hold_uses_non_zero_menu_1_to_7_and_back_never_hangs_up() {
	let mut hud = Hud::default();
	assert_eq!(hud.view, HudView::Dashboard);

	// Menu items strictly use non-zero IDs 1..=7 (0 is forbidden by Even SDK).
	let idle_menu = menu_items(false);
	let idle_ids: Vec<u8> = idle_menu.iter().map(|m| m.id).collect();
	assert_eq!(idle_ids, vec![1, 2, 3, 4, 5, 6]);
	assert_eq!(idle_menu[5].name, "Учёба");
	let live_menu = menu_items(true);
	let live_ids: Vec<u8> = live_menu.iter().map(|m| m.id).collect();
	assert_eq!(live_ids, vec![1, 2, 3, 4, 5, 6, 7]);

	// Menu ID 0 MUST be ignored cleanly.
	assert_eq!(
		hud.on_gesture("menu", "ring", Some(0), ctx(false, false, false, 0, 50)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Dashboard);

	// Hold on Home (`Dashboard`) MUST NOT cycle views (reserved for G2 PTT → Carly).
	assert_eq!(
		hud.on_gesture_v2("hold_start", "glasses_r", None, None, None, None, Some("ptt-1"), 0, ctx(false, false, false, 0, 100)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Dashboard);
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, 110)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Dashboard);

	// FocusCard emits bare status ("ЖДЁТ" / "тихо"), never double-prefixed "Tern · ...".
	let idle_card = hud.focus_card(&[], true, 120);
	assert_eq!(idle_card.status, "тихо");
	assert!(!idle_card.status.starts_with("Tern"));
	let busy_card = hud.focus_card(
		&[bridge::HudSession {
			id: "1".into(),
			harness: "AGY".into(),
			title: "G2".into(),
			name: "G2".into(),
			status: "waiting".into(),
			state: "ЖДЁТ".into(),
			activity: "2 или 3 ряда?".into(),
			turn_started_at: 100,
			state_since: 100,
			origin: "owner".into(),
			urgent: true,
		}],
		true,
		120,
	);
	assert_eq!(busy_card.status, "ЖДЁТ");

	// Non-Home hold_start cycles non-PTT views, while `ptt-*` hold never cycles views.
	hud.view = HudView::Queue;
	assert_eq!(
		hud.on_gesture_v2("hold_start", "glasses_r", None, None, None, None, Some("ptt-2"), 0, ctx(false, false, false, 0, 130)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Queue);
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, 150)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Sessions);
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, 200)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Call);
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, 300)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Telegram);
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, 400)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Dashboard);

	// Select on Dashboard without listIndex refreshes limits when waiting == 0, jumps to Queue when waiting > 0.
	assert_eq!(
		hud.on_gesture("select", "glasses_r", None, ctx(false, false, false, 0, 500)),
		HudCmd::RefreshLimits
	);
	assert_eq!(
		hud.on_gesture("select", "glasses_r", None, ctx(false, false, false, 2, 600)),
		HudCmd::QueueList
	);
	assert_eq!(hud.view, HudView::Queue);

	// Non-zero Menu direct jumps: 1=Home, 2=Queue, 3=Sessions, 4=Notices, 5=Carly, 6=Mute, 7=EndCall.
	assert_eq!(
		hud.on_gesture("menu", "ring", Some(3), ctx(true, false, false, 0, 650)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Sessions);
	assert_eq!(
		hud.on_gesture("menu", "ring", Some(4), ctx(true, false, false, 0, 675)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Telegram);
	assert_eq!(
		hud.on_gesture("menu", "ring", Some(5), ctx(true, false, false, 0, 700)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Call);
	// Back from Call returns to Dashboard and NEVER ends the active call.
	assert_eq!(
		hud.on_gesture("back", "glasses_r", None, ctx(true, false, false, 0, 800)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Dashboard);
	assert_eq!(
		hud.on_gesture("menu", "ring", Some(6), ctx(true, false, false, 0, 850)),
		HudCmd::Mute(true)
	);
	assert_eq!(
		hud.on_gesture("menu", "ring", Some(7), ctx(true, false, false, 0, 900)),
		HudCmd::EndCall
	);
}

#[test]
fn live_call_hold_mutes_or_runs_push_to_talk_on_release() {
	let mut hud = Hud::default();
	hud.view = HudView::Call;
	// Unmuted -> hold_start mutes.
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(true, false, false, 0, 100)),
		HudCmd::Mute(true)
	);
	assert!(!hud.ptt_active);
	// Hold end after a mute-toggle does not emit redundant mute.
	assert_eq!(
		hud.on_gesture("hold_end", "ring", None, ctx(true, true, false, 0, 200)),
		HudCmd::None
	);
	// Muted -> hold_start starts PTT (unmutes), hold_end re-mutes immediately.
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(true, true, false, 0, 300)),
		HudCmd::Mute(false)
	);
	assert!(hud.ptt_active);
	assert_eq!(
		hud.on_gesture("hold_end", "ring", None, ctx(true, false, false, 0, 400)),
		HudCmd::Mute(true)
	);
	assert!(!hud.ptt_active);
	assert_eq!(hud.on_gesture("hold_start", "ring", None, ctx(true, true, false, 0, 410)), HudCmd::Mute(false));
	assert!(hud.release_ptt(), "detach must send mute");
	assert!(!hud.release_ptt(), "delayed hold_end cannot toggle the call again");
	// Tap while speaking interrupts (barge-in).
	assert_eq!(
		hud.on_gesture("select", "glasses_r", None, ctx(true, false, true, 0, 500)),
		HudCmd::Interrupt
	);
}

#[test]
fn incoming_telegram_toast_shows_for_4500ms_and_suppresses_during_review_or_speech() {
	let mut hud = Hud::default();
	let first = TelegramNotice {
		id:      "n1".into(),
		app:     "ayugram".into(),
		chat:    "Alice".into(),
		sender:  "Alice".into(),
		preview: "Initial".into(),
		time_ms: 1000,
		count:   1,
		..TelegramNotice::default()
	};
	// Initial seed never fires a toast.
	hud.sync_telegram(vec![first.clone()], 1000);
	assert!(hud.toast_banner(1100, false, false).is_none());

	let second = TelegramNotice {
		id:      "n2".into(),
		app:     "ayugram".into(),
		chat:    "Bob".into(),
		sender:  "Bob".into(),
		preview: "Деплой готов".into(),
		time_ms: 2000,
		count:   1,
		..TelegramNotice::default()
	};
	hud.sync_telegram(vec![second, first], 2000);
	let banner = hud.toast_banner(2500, false, false).unwrap();
	assert!(banner.contains("Bob") && banner.contains("Деплой готов"));
	// Suppressed during review or while speaking.
	assert!(hud.toast_banner(2500, true, false).is_none());
	assert!(hud.toast_banner(2500, false, true).is_none());
	// Expires after 4.5s.
	assert!(hud.toast_banner(6500, false, false).is_none());

	// Transient toast banner MUST NOT hijack 1× tap on Dashboard!
	// Tapping with waiting == 2 opens Queue (the shown focus), NOT Bob's Telegram thread!
	assert_eq!(
		hud.on_gesture("select", "glasses_r", None, ctx(false, false, false, 2, 3000)),
		HudCmd::QueueList
	);
	assert_eq!(hud.view, HudView::Queue);

	// Explicit `listIndex = 0` on Home `Входящие` opens AyuGram cleanly!
	hud.view = HudView::Dashboard;
	assert_eq!(
		hud.on_gesture_v2(
			"select",
			"glasses_r",
			None,
			None,
			None,
			Some(0),
			None,
			1,
			ctx(false, false, false, 2, 3100),
		),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Telegram);
	assert_eq!(hud.tg_level, NoticeLevel::Chats { app: "ayugram".into() });
}

#[test]
fn three_level_notification_tree_navigates_apps_chats_thread_and_pops_on_phone_sync() {
	let mut hud = Hud::default();
	let now = 1_735_661_640_000u64;
	let n_alex = TelegramNotice {
		id:        "tg1".into(),
		app:       "ayugram".into(),
		chat:      "Алекс".into(),
		sender:    "Алекс".into(),
		preview:   "Жду у входа".into(),
		time_ms:   now - 120_000,
		count:     2,
		can_reply: true,
		messages:  vec![
			TelegramMessage { sender: "Алекс".into(), text: "Вышел из дома".into(), time_ms: now - 180_000 },
			TelegramMessage { sender: "Алекс".into(), text: "Жду у входа".into(), time_ms: now - 120_000 },
		],
	};
	let n_design = TelegramNotice {
		id:        "tg2".into(),
		app:       "ayugram".into(),
		chat:      "Дизайн".into(),
		sender:    "Оля".into(),
		preview:   "Обновила макет".into(),
		time_ms:   now - 840_000,
		count:     1,
		can_reply: true,
		messages:  vec![TelegramMessage {
			sender:  "Оля".into(),
			text:    "Обновила макет".into(),
			time_ms: now - 840_000,
		}],
	};
	let n_ozon = TelegramNotice {
		id:        "oz1".into(),
		app:       "ozon".into(),
		chat:      "Ozon".into(),
		sender:    "Ozon".into(),
		preview:   "Курьер приедет через 4 мин".into(),
		time_ms:   now - 60_000,
		count:     1,
		can_reply: false,
		messages:  vec![],
	};

	hud.sync_telegram(vec![n_alex.clone(), n_design.clone(), n_ozon.clone()], now);
	hud.view = HudView::Telegram;

	// Level 1 (Apps): lists AyuGram (2 чата) and Ozon Доставка (1).
	let mut m = Model::default();
	hud.render_telegram(&mut m, true, now);
	assert_eq!(hud.tg_level, NoticeLevel::Apps);
	assert_eq!(m.lines, vec!["›AyuGram · 2 чата", " Ozon Доставка · 1"]);

	// Swipe down -> select Ozon -> enters single-item delivery thread directly.
	hud.on_gesture("down", "ring", None, ctx(false, false, false, 0, now));
	hud.on_gesture("select", "ring", None, ctx(false, false, false, 0, now));
	assert_eq!(hud.tg_level, NoticeLevel::Thread { app: "ozon".into(), notice_id: "oz1".into() });
	hud.render_telegram(&mut m, true, now);
	assert!(m.lines.join(" ").contains("Курьер приедет"));

	// Back from single Ozon thread returns to Apps; swipe up -> select AyuGram -> Level 2 (Chats).
	hud.on_gesture("back", "ring", None, ctx(false, false, false, 0, now));
	assert_eq!(hud.tg_level, NoticeLevel::Apps);
	hud.on_gesture("up", "ring", None, ctx(false, false, false, 0, now));
	hud.on_gesture("select", "ring", None, ctx(false, false, false, 0, now));
	assert_eq!(hud.tg_level, NoticeLevel::Chats { app: "ayugram".into() });
	hud.render_telegram(&mut m, true, now);
	assert!(m.lines[0].contains("Алекс (2) · 2м"));
	assert!(m.lines[1].contains("Дизайн (1) · 14м"));

	// Select Алекс -> Level 3 (Thread) shows all unread messages with HH:MM timestamps.
	hud.on_gesture("select", "ring", None, ctx(false, false, false, 0, now));
	assert_eq!(hud.tg_level, NoticeLevel::Thread { app: "ayugram".into(), notice_id: "tg1".into() });
	hud.render_telegram(&mut m, true, now);
	let joined = m.lines.join(" ");
	assert!(joined.contains("Вышел из дома") && joined.contains("Жду у входа"));
	assert!(m.footer.contains("Hold: Ответить"));

	// Live Phone Sync (`onNotificationRemoved`): Алекс read on phone -> pops gracefully to Level 2!
	hud.sync_telegram(vec![n_design.clone(), n_ozon.clone()], now + 1000);
	assert_eq!(hud.tg_level, NoticeLevel::Chats { app: "ayugram".into() });
	assert_eq!(hud.view, HudView::Telegram);

	// A delayed tap still names Алекс; index zero now belongs to Дизайн.
	hud.on_gesture_v2("select", "ring", Some(0), None, Some("chat:tg1"), Some(0), None, 0,
		ctx(false, false, false, 0, now + 1100));
	assert_eq!(hud.tg_level, NoticeLevel::Chats { app: "ayugram".into() });

	// Дизайн read on phone -> pops to Level 1 (Apps) since Ozon still exists!
	hud.sync_telegram(vec![n_ozon], now + 2000);
	assert_eq!(hud.tg_level, NoticeLevel::Apps);
	assert_eq!(hud.view, HudView::Telegram);

	// Ozon delivered & dismissed -> empty -> pops cleanly back to Dashboard!
	hud.sync_telegram(vec![], now + 3000);
	assert_eq!(hud.tg_level, NoticeLevel::Apps);
	assert_eq!(hud.view, HudView::Dashboard);
}

#[test]
fn voice_reply_review_confirms_via_voice_and_2x_back_never_sends() {
	let mut hud = Hud::default();
	let now = 1_735_661_640_000u64;
	let notice = TelegramNotice {
		id:        "tg42".into(),
		app:       "ayugram".into(),
		chat:      "Алекс".into(),
		sender:    "Алекс".into(),
		preview:   "Когда будешь?".into(),
		time_ms:   now - 60_000,
		count:     1,
		can_reply: true,
		messages:  vec![],
	};
	hud.sync_telegram(vec![notice], now);
	hud.view = HudView::Telegram;
	hud.tg_level = NoticeLevel::Thread { app: "ayugram".into(), notice_id: "tg42".into() };

	for (release, gesture) in [(false, "double"), (true, "back")] {
		let context = ctx(false, false, false, 0, now);
		hud.on_gesture("hold_start", "ring", None, context);
		if release { hud.on_gesture("hold_end", "ring", None, context); }
		let frame = bridge::Frame {
			mode: "telegram".into(), screen: "dictation".into(), focus_id: "dictation:tg42".into(),
			..Default::default()
		};
		let input = bridge::GestureInput {
			gesture: gesture.into(), source: "ring".into(), revision: 1,
			..Default::default()
		};
		assert_eq!(runtime::resolve(&mut hud, &input, &frame, &Snapshot::default(), context), Ok(HudCmd::TgReplyCancel));
		assert_eq!(hud.on_reply_stt(Ok("late".into()), now), HudCmd::None);
		assert!(!hud.tg_reply_active());
	}

	// Saying "устраивает" INSIDE the dictation body MUST NOT trigger send!
	// It must enter Review displaying the literal dictated text.
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now)),
		HudCmd::TgReplyStart { notice_id: "tg42".into(), chat: "Алекс".into(), is_confirm: false }
	);
	assert_eq!(
		hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 500)),
		HudCmd::TgReplyFinish
	);
	assert_eq!(hud.on_reply_stt(Ok("Меня устраивает завтра".into()), now + 900), HudCmd::None);
	let mut m = Model::default();
	hud.render_telegram(&mut m, true, now + 1000);
	assert!(m.review);
	assert_eq!(m.title, "ОТВЕТ › Алекс");
	assert_eq!(m.lines.join(" "), "Меня устраивает завтра");
	assert!(m.footer.contains("Устраивает") && m.footer.contains("2×: Черновик"));
	assert!(!m.footer.contains("2×: Отпр"));

	// Path 1: Separate Review confirmation phase ("устраивает") -> sends via RemoteInput!
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now + 1100)),
		HudCmd::TgReplyStart { notice_id: "tg42".into(), chat: "Алекс".into(), is_confirm: true }
	);
	assert_eq!(
		hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 1500)),
		HudCmd::TgReplyFinish
	);
	assert_eq!(
		hud.on_reply_stt(Ok("Устраивает!".into()), now + 1700),
		HudCmd::TgReplySend {
			notice_id: "tg42".into(),
			chat:      "Алекс".into(),
			text:      "Меня устраивает завтра".into(),
		}
	);
	assert!(!hud.tg_reply_active());

	// Path 2: Safety invariant (D9): 2× Back (`back` or `double`) in Review ALWAYS saves draft — NEVER sends!
	for gesture in ["back", "double"] {
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now + 2000));
		hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 2200));
		hud.on_reply_stt(Ok("Ок, выхожу".into()), now + 2400);
		assert_eq!(
			hud.on_gesture(gesture, "ring", None, ctx(false, false, false, 0, now + 2500)),
			HudCmd::TgReplyDraft {
				notice_id: "tg42".into(),
				chat:      "Алекс".into(),
				text:      "Ок, выхожу".into(),
			},
			"{gesture} in Review must ALWAYS save draft and NEVER send"
		);
	}

	// Path 3: Uncertain transcript in Review confirmation safely saves draft (never sends!).
	hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now + 3000));
	hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 3200));
	hud.on_reply_stt(Ok("Перезвоню позже".into()), now + 3400);
	hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now + 3500));
	hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 3600));
	assert_eq!(
		hud.on_reply_stt(Ok("какая погода".into()), now + 3700),
		HudCmd::TgReplyDraft {
			notice_id: "tg42".into(),
			chat:      "Алекс".into(),
			text:      "Перезвоню позже".into(),
		}
	);

	// Voice confirmation classifier edge cases (negations & uncertain must NEVER trigger Send!).
	assert_eq!(classify_review_voice("устраивает"), ReviewVoiceDecision::Send);
	assert_eq!(classify_review_voice("Отправляй!"), ReviewVoiceDecision::Send);
	assert_eq!(classify_review_voice("Ок, да"), ReviewVoiceDecision::Send);
	assert_eq!(classify_review_voice("Не устраивает"), ReviewVoiceDecision::Draft);
	assert_eq!(classify_review_voice("не ок"), ReviewVoiceDecision::Draft);
	assert_eq!(classify_review_voice("не отправляй, в черновик"), ReviewVoiceDecision::Draft);
	assert_eq!(classify_review_voice("черновик"), ReviewVoiceDecision::Draft);
	assert_eq!(classify_review_voice("отмена"), ReviewVoiceDecision::Draft);
	assert_eq!(classify_review_voice("нет"), ReviewVoiceDecision::Draft);
	assert_eq!(classify_review_voice("какая погода"), ReviewVoiceDecision::Uncertain);

	// Fast hold_end before recorder starts (`finish_g2_reply == false` -> empty STT)
	// must unwind Transcribing cleanly without wedging, and in ConfirmTranscribing
	// must restore Review without losing the dictated reply text.
	hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now + 4000));
	hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 4020));
	assert_eq!(hud.on_reply_stt(Ok(String::new()), now + 4020), HudCmd::None);
	assert!(!hud.tg_reply_active());

	hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now + 4100));
	hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 4300));
	hud.on_reply_stt(Ok("Сохранённый текст".into()), now + 4500);
	hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now + 4600));
	hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 4620));
	assert_eq!(hud.on_reply_stt(Ok(String::new()), now + 4620), HudCmd::None);
	assert!(hud.tg_review_active());
	let mut m2 = Model::default();
	hud.render_telegram(&mut m2, true, now + 4650);
	assert!(m2.review);
	assert_eq!(m2.lines.join(" "), "Сохранённый текст");
}

#[test]
fn carly_audio_privacy_playback_gate_blocks_speaker_leak_on_headset_drop() {
	let connected = Status {
		active: true,
		headset: true,
		private_audio_ready: Some(true),
		headset_dropped: false,
		speaker_override: false,
		..Status::default()
	};
	assert!(connected.playback_allowed());

	let dropped = Status {
		active: true,
		headset: false,
		private_audio_ready: Some(false),
		headset_dropped: true,
		speaker_override: false,
		..Status::default()
	};
	assert!(!dropped.playback_allowed());

	// Even if speaker_override was set, an active headset_dropped event stops playback immediately.
	let dropped_override = Status { speaker_override: true, ..dropped };
	assert!(!dropped_override.playback_allowed());

	// No headset and no speaker override -> silent G2 text fallback (no speaker leak).
	let no_headset = Status {
		active: true,
		headset: false,
		private_audio_ready: Some(false),
		headset_dropped: false,
		speaker_override: false,
		..Status::default()
	};
	assert!(!no_headset.playback_allowed());

	// Yandex Go normalization accepts yandex, yandex_go, and yandexgo uniformly.
	for raw in ["yandex", "yandex_go", "YANDEX_GO", "yandexgo"] {
		let n = TelegramNotice { app: raw.into(), ..TelegramNotice::default() };
		assert_eq!(n.normalized_app(), "yandex");
	}
}

#[test]
fn clock_follows_capture_samples_and_never_claims_stale_audio() {
	let mut m = Model::default();
	recording_status(&mut m, 0, 1.0, false, false, false);
	assert!(!m.recording && m.level == 0);
	recording_status(&mut m, 61700, 0.45, false, false, false);
	assert!(m.title.contains("01:01"));
	assert!(m.recording && m.level == 45);
	for (paused, silenced, stale) in
		[(true, false, false), (false, true, false), (false, false, true)]
	{
		recording_status(&mut m, 61700, 0.9, paused, silenced, stale);
		assert_eq!(m.elapsed_sec, 61);
		assert!(!m.recording && m.level == 0);
		assert!(!m.title.contains("Запись"));
	}
}

#[test]
fn paged_russian_reading_preserves_every_word() {
	let text = format!(
		"Только в фоне — после сворачивания.\n{} {}",
		"абвгдеёжз".repeat(42),
		"несколько слов. ".repeat(25)
	);
	let mut book = Reading::new(&text);
	let mut m = Model::default();
	let mut read = String::new();
	book.step(false);
	book.fill(&mut m);
	assert!(m.pages > 1 && m.sensitive);
	for i in 1..=m.pages {
		book.fill(&mut m);
		assert_eq!(m.page, i);
		assert!(m.lines.len() <= 4 && m.lines.iter().all(|s| s.chars().count() <= 36));
		read.push_str(&m.lines.concat());
		book.step(true);
	}
	assert_eq!(
		read.split_whitespace().collect::<String>(),
		text.split_whitespace().collect::<String>()
	);
	book.fill(&mut m);
	assert_eq!(m.page, m.pages);
	book.step(false);
	book.fill(&mut m);
	assert_eq!(m.page + 1, m.pages);
}

#[test]
fn projection_never_leaks_pin_or_unabridged_speech_and_rejects_deleted_commands() {
	let m = Model {
		live: true,
		lens: true,
		wearing: true,
		paired: true,
		ring: true,
		battery: Some(82),
		review: true,
		choices: 2,
		target: "A1".into(),
		pin: "112233".into(),
		transcript: "private input".into(),
		answer: "private reply".into(),
		lines: vec!["one page".into()],
		right_lines: vec!["RUN 2 · TAB 4".into()],
		footer: "Tap: Подтвердить".into(),
		..Model::default()
	};
	let page = m.projection();
	assert!(page.pin.is_empty() && page.transcript.is_empty() && page.answer.is_empty());
	assert_eq!(page.lines, m.lines);
	assert_eq!(page.right_lines, m.right_lines);
	assert_eq!(page.footer, m.footer);
	assert_eq!(page.battery, Some(82));
	assert!(page.ring && page.paired && page.review);
	assert!(!Action::Start.from_desktop(&page) && !Action::Pair.from_desktop(&page));
	assert!(!Action::OpenTelegramSettings.from_desktop(&page));
	assert!(!Action::OpenEven.from_desktop(&page));
	assert!(!Action::Recovery.from_desktop(&page));
	assert!(!Action::Command("запусти процесс".into()).from_desktop(&page));
	assert!(!Action::Command("история".into()).from_desktop(&page));
	assert!(!Action::Command("закладка".into()).from_desktop(&page));
	assert!(!Action::Command("очередь".into()).from_desktop(&page));
	assert!(!Action::Command("вопрос 1".into()).from_desktop(&page));
	assert!(Action::Confirm.from_desktop(&page));
	assert!(Action::End.from_desktop(&page));
	assert!(Action::Queue.from_desktop(&page));
	assert!(Action::Question(0).from_desktop(&page));
	assert!(Action::Option(0).from_desktop(&page));
}

#[test]
fn telegram_text_is_scrubbed_from_desktop_projection_and_opus_frames_are_bounded() {
	use crate::daemon::omp::{OmpRequest, VoiceRequest};

	let mut tg = Model {
		title: "Alice".into(),
		lines: vec!["Секретное сообщение".into()],
		telegram_unread: 3,
		..Model::default()
	}
	.projection();
	scrub_telegram_projection(&mut tg, "telegram", None);
	assert_eq!(tg.title, "TELEGRAM · 3");
	assert_eq!(tg.lines, vec!["Скрыто на ПК"]);

	let mut dash = Model {
		title: "TG · Bob: секретный тост".into(),
		lines: vec!["CLAUDE   72% 5h".into()],
		right_lines: vec![
			"● AGY tern-g2 · ЖДЁТ".into(),
			"Алекс (3) · 2м".into(),
			"OZON: Курьер 4м".into(),
		],
		..Model::default()
	}
	.projection();
	scrub_telegram_projection(&mut dash, "dashboard", Some("TERN · LIVE"));
	assert_eq!(dash.title, "TERN · LIVE");
	assert!(!dash.title.contains("Bob") && !dash.title.contains("секретный"));
	assert_eq!(dash.right_lines, vec!["● AGY tern-g2 · ЖДЁТ"]);

	// Opus base64 wire frame bounds: >2048 encoded or >1275 decoded rejected.
	let valid = OmpRequest::Voice(VoiceRequest::Audio { seq: 1, opus: vec![0xAA; 1_275] });
	let valid_json = serde_json::to_string(&valid).unwrap();
	assert_eq!(serde_json::from_str::<OmpRequest>(&valid_json).unwrap(), valid);

	let too_big_decoded = OmpRequest::Voice(VoiceRequest::Audio { seq: 2, opus: vec![0xBB; 1_276] });
	let too_big_json = serde_json::to_string(&too_big_decoded).unwrap();
	assert!(serde_json::from_str::<OmpRequest>(&too_big_json).is_err());

	let huge_b64 = format!(r#"{{"Voice":{{"Audio":{{"seq":3,"opus":"{}"}}}}}}"#, "A".repeat(2_052));
	assert!(serde_json::from_str::<OmpRequest>(&huge_b64).is_err());

	// Structured HudData scrubber must wipe all private phone fields while preserving
	// non-sensitive telemetry.
	let mut hud = bridge::HudData {
		kind:          "thread".into(),
		date:          "ЧТ 31 ДЕК".into(),
		time:          "20:27".into(),
		battery:       Some(92),
		unread_total:  3,
		week_pct:      Some(64),
		limits_sub:    "CDX 37% · AGY 12%".into(),
		omp_count:     2,
		agy_count:     1,
		waiting_count: 1,
		rtt:           "OK <50ms".into(),
		online:        true,
		sessions:      vec![bridge::HudSession {
			id:              "7".into(),
			harness:         "AGY".into(),
			title:           "tern-g2".into(),
			name:            "tern-g2".into(),
			status:          "working".into(),
			state:           "РАБОТА".into(),
			activity:        "В работе".into(),
			turn_started_at: 1000,
			state_since:     1000,
			origin:          "owner".into(),
			urgent:          false,
		}],
		chats:         vec![bridge::HudChat {
			id:      "c1".into(),
			name:    "Алекс".into(),
			count:   2,
			age:     "2м".into(),
			preview: "Приватный текст".into(),
		}],
		selected_chat: 1,
		delivery:      Some(bridge::HudDelivery {
			app:  "OZON ДОСТАВКА".into(),
			text: "Курьер у подъезда".into(),
		}),
		tree:          Some(bridge::HudTree {
			level: "apps".into(),
			apps:  vec![],
			chats: vec![],
		}),
		thread:        Some(bridge::HudThread {
			app:       "AyuGram".into(),
			chat:      "Алекс".into(),
			count:     2,
			can_reply: true,
			messages:  vec![],
		}),
		voice:         Some(bridge::HudVoice {
			chat:        "Алекс".into(),
			stage:       "review".into(),
			elapsed_sec: 0,
			text:        "Личный ответ".into(),
		}),
	};
	scrub_hud_projection(&mut hud);
	assert!(hud.chats.is_empty());
	assert_eq!(hud.selected_chat, 0);
	assert!(hud.delivery.is_none());
	assert!(hud.tree.is_none());
	assert!(hud.thread.is_none());
	assert!(hud.voice.is_none());
	assert_eq!(hud.date, "ЧТ 31 ДЕК");
	assert_eq!(hud.sessions.len(), 1);
}

#[test]
fn telegram_hud_data_populates_tree_thread_voice_dictate_and_voice_review() {
	let mut hud = Hud::default();
	let now = 1_735_661_640_000u64;
	let n_alex = TelegramNotice {
		id:        "tg1".into(),
		app:       "ayugram".into(),
		chat:      "Алекс".into(),
		sender:    "Алекс".into(),
		preview:   "Жду у входа".into(),
		time_ms:   now - 120_000,
		count:     2,
		can_reply: true,
		messages:  vec![
			TelegramMessage {
				sender:  "Алекс".into(),
				text:    "Вышел из дома".into(),
				time_ms: now - 180_000,
			},
			TelegramMessage {
				sender:  "Алекс".into(),
				text:    "Жду у входа".into(),
				time_ms: now - 120_000,
			},
		],
	};
	let n_ozon = TelegramNotice {
		id:        "oz1".into(),
		app:       "ozon".into(),
		chat:      "Ozon".into(),
		sender:    "Ozon".into(),
		preview:   "Курьер через 4 мин".into(),
		time_ms:   now - 60_000,
		count:     1,
		can_reply: false,
		messages:  vec![],
	};
	hud.sync_telegram(vec![n_alex, n_ozon], now);
	hud.view = HudView::Telegram;

	let base = bridge::HudData {
		kind: "dashboard".into(),
		date: "ЧТ 31 ДЕК".into(),
		time: "20:27".into(),
		battery: Some(100),
		unread_total: 3,
		..bridge::HudData::default()
	};

	// Level 1: Apps tree.
	let apps_hud = hud.build_telegram_hud(base.clone(), true, now);
	assert_eq!(apps_hud.kind, "tree");
	let tree = apps_hud.tree.as_ref().expect("tree present");
	assert_eq!(tree.level, "apps");
	assert_eq!(tree.apps.len(), 2);
	assert_eq!(tree.apps[0].id, "ayugram");
	assert!(tree.apps[0].active);
	assert_eq!(tree.apps[1].id, "ozon");
	assert!(!tree.apps[1].active);
	assert_eq!(tree.chats.len(), 1);
	assert_eq!(tree.chats[0].name, "Алекс");
	assert!(!tree.chats[0].selected);

	// Level 2: Chats tree.
	hud.on_gesture("select", "ring", None, ctx(false, false, false, 0, now));
	let chats_hud = hud.build_telegram_hud(base.clone(), true, now);
	assert_eq!(chats_hud.kind, "tree");
	let tree2 = chats_hud.tree.as_ref().expect("chats tree");
	assert_eq!(tree2.level, "chats");
	assert_eq!(tree2.chats.len(), 1);
	assert!(tree2.chats[0].selected);
	assert_eq!(tree2.chats[0].age, "2м");

	// Level 3: Thread.
	hud.on_gesture("select", "ring", None, ctx(false, false, false, 0, now));
	let thread_hud = hud.build_telegram_hud(base.clone(), true, now);
	assert_eq!(thread_hud.kind, "thread");
	let thread = thread_hud.thread.as_ref().expect("thread present");
	assert_eq!(thread.app, "AyuGram");
	assert_eq!(thread.chat, "Алекс");
	assert_eq!(thread.count, 2);
	assert!(thread.can_reply);
	assert_eq!(thread.messages.len(), 2);
	assert!(!thread.messages[0].latest);
	assert!(thread.messages[1].latest);
	assert_eq!(thread.messages[1].text, "Жду у входа");

	// Voice Dictate.
	hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, now));
	let dict_hud = hud.build_telegram_hud(base.clone(), true, now + 3_000);
	assert_eq!(dict_hud.kind, "voice_dictate");
	let voice = dict_hud.voice.as_ref().expect("voice dictate");
	assert_eq!(voice.chat, "Алекс");
	assert_eq!(voice.stage, "dictating");
	assert_eq!(voice.elapsed_sec, 3);

	// Voice Review.
	hud.on_gesture("hold_end", "ring", None, ctx(false, false, false, 0, now + 3_500));
	hud.on_reply_stt(Ok("Буду через 5 минут".into()), now + 4_000);
	let review_hud = hud.build_telegram_hud(base, true, now + 4_500);
	assert_eq!(review_hud.kind, "voice_review");
	let voice_rev = review_hud.voice.as_ref().expect("voice review");
	assert_eq!(voice_rev.stage, "review");
	assert_eq!(voice_rev.text, "Буду через 5 минут");

	// Verify camelCase JSON serialization of voice review & thread.
	let thread_json = serde_json::to_value(&thread_hud).unwrap();
	assert_eq!(thread_json["kind"], "thread");
	assert_eq!(thread_json["thread"]["canReply"], true);
	assert!(thread_json.get("tree").is_none());
	assert!(thread_json.get("voice").is_none());

	let review_json = serde_json::to_value(&review_hud).unwrap();
	assert_eq!(review_json["kind"], "voice_review");
	assert_eq!(review_json["voice"]["elapsedSec"], 0);
	assert_eq!(review_json["voice"]["text"], "Буду через 5 минут");
}

#[cfg(desktop)]
#[test]
fn a_deferred_desktop_click_is_not_resigned_for_a_newer_phone_page() {
	use crate::{
		daemon::{
			client::{self, Welcome},
			identity::Identity,
			omp::{OmpReply, OmpRequest},
			wire,
		},
		session::Session,
		settings::Settings,
	};
	let (client, sent) = client::recording(wire::LENS_LEVEL, None);
	let mut session = Session::new(Settings::default(), std::env::temp_dir(), true);
	session.attach(client.clone(), Welcome {
		ids:      1,
		layout:   None,
		identity: Identity::local(),
		conn:     0,
		build:    None,
		version:  wire::LENS_LEVEL,
		plugins:  None,
		window:   Some(String::new()),
	});
	session.set_wake(stencil_thread::Wake::Noop);
	let mut app = Tern::new(session);
	let watch = sent
		.lock()
		.iter()
		.find_map(|r| {
			let wire::Request::Omp { id, json } = r else {
				return None;
			};
			matches!(serde_json::from_str(json), Ok(OmpRequest::Lens(Message::Watch))).then_some(*id)
		})
		.expect("watch at startup");
	let publish = |revision| {
		client.replay(wire::Reply::Omp {
			id:   watch,
			json: serde_json::to_string(&OmpReply::Lens(Message::Page {
				from: 17,
				revision,
				model: Box::new(Model { live: true, review: true, ..Model::default() }),
			}))
			.unwrap(),
		})
	};
	let controls = || {
		sent
			.lock()
			.iter()
			.filter_map(|r| {
				let wire::Request::Omp { json, .. } = r else {
					return None;
				};
				let OmpRequest::Lens(Message::Control { to, revision, action }) =
					serde_json::from_str(json).ok()?
				else {
					return None;
				};
				Some((to, revision, action))
			})
			.collect::<Vec<_>>()
	};
	publish(41);
	update(&mut app, None);
	let earlier = app.g2.driver.as_ref().unwrap().selection();
	assert_eq!(earlier.revision, 41);
	publish(42);
	act(&mut app, earlier, Action::Confirm);
	assert!(controls().is_empty());
	let current = app.g2.driver.as_ref().unwrap().selection();
	assert_eq!(current.revision, 42);
	act(&mut app, current, Action::Confirm);
	assert_eq!(controls(), [(17, 42, Action::Confirm)]);
}

#[cfg(desktop)]
#[test]
fn returning_to_options_preserves_the_queue_and_hangup_clears_the_reader() {
	use crate::{session::Session, settings::Settings};
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let mut d = Driver { started: Some(Instant::now()), ..Driver::default() };
	let Effect::Say(msg) = d.queue.list(&mut app, 0) else {
		panic!("expected empty queue summary");
	};
	d.reply = msg;
	assert!(d.queue.current().list);
	assert_eq!(d.reply, "Сейчас никто не ждёт.");
	let Effect::Say(status) = d.queue.check_status(&mut app, 1) else {
		panic!("expected status reply");
	};
	d.reply = status;
	assert!(d.reply.contains("ещё нет ответа"));
	d.reading = Some(Reading::new(&"Очень длинная заметка. ".repeat(50)));
	d.reading.as_mut().unwrap().step(true);
	assert_eq!(d.compose(&app).page, 2);
	d.act(&mut app, Action::Queue);
	assert!(d.compose(&app).list && d.reading.is_none());
	d.transcript = "не публиковать".into();
	d.finish("Отбой");
	let idle = d.compose(&app);
	assert!(
		!idle.live && idle.lines.is_empty() && idle.transcript.is_empty() && idle.answer.is_empty()
	);
}

#[test]
fn learn_hud_menu_entry_three_phase_fencing_and_queue_isolation() {
	let dir = tempfile::tempdir().expect("tempdir");
	let paths = tern_learn::LearnPaths::from_roots(
		dir.path().join("data"),
		dir.path().join("export"),
	);
	let store = tern_learn::store::LearnStore::open(paths).expect("open learn store");
	let now = 1_767_212_000_000_i64;
	let mut hud = Hud::default();

	// Menu 6 (`Учёба`) when not in Carly call enters HudView::Learn via HudCmd::LearnOpen.
	assert_eq!(
		hud.on_gesture_v2(
			"menu",
			"ring",
			Some(6),
			Some(6),
			None,
			None,
			None,
			0,
			ctx(false, false, false, 0, now as u64),
		),
		HudCmd::LearnOpen
	);
	assert_eq!(hud.view, HudView::Learn);

	// Programmatic open backed by isolated LearnStore.
	hud.open_learn_session(Some(&store), now);
	let mut m = Model::default();
	let (items1, focus1, primary1) = hud.render_learn(&mut m);
	assert!(items1.is_empty());
	assert!(!m.review);
	assert!(!m.sensitive);
	assert_eq!(primary1, "reveal");
	assert!(focus1.starts_with("learn:prompt:"));
	assert_eq!(m.footer, "1×: Ответ · 2×: Назад");

	let build_frame = |rev: u64, epoch: u64, model: &Model, items: Vec<bridge::ListItem>, focus: String, primary: String| {
		bridge::Frame {
			revision: rev,
			interaction_epoch: epoch,
			mode: "learn".into(),
			screen: "learn".into(),
			title: model.title.clone(),
			lines: model.lines.clone(),
			footer: model.footer.clone(),
			review: model.review,
			page: model.page,
			pages: model.pages,
			focus_id: focus,
			primary_action: primary,
			list_items: items,
			menu_items: menu_items(false),
			..bridge::Frame::default()
		}
	};

	let frame1 = build_frame(10, 1, &m, items1, focus1.clone(), primary1);
	let active_queue = Snapshot {
		revision: 99,
		review:   true,
		waiting:  1,
		list:     false,
		..Snapshot::default()
	};
	let gctx = ctx(false, false, false, 1, now as u64);

	// Stale revision or mismatched interaction_epoch or mismatched targetId MUST fail as Stale.
	for bad in [
		bridge::GestureInput {
			revision: 9,
			interaction_epoch: Some(1),
			gesture: "select".into(),
			source: "glasses_r".into(),
			index: None,
			list_index: None,
			target_id: Some(focus1.clone()),
			command_id: Some("cmd-stale-rev".into()),
			menu_item_id: None,
			hold_id: None,
			session: Some("a".repeat(32)),
			cancels_ptt: false,
		},
		bridge::GestureInput {
			revision: 10,
			interaction_epoch: Some(2),
			gesture: "select".into(),
			source: "glasses_r".into(),
			index: None,
			list_index: None,
			target_id: Some(focus1.clone()),
			command_id: Some("cmd-stale-epoch".into()),
			menu_item_id: None,
			hold_id: None,
			session: Some("a".repeat(32)),
			cancels_ptt: false,
		},
		bridge::GestureInput {
			revision: 10,
			interaction_epoch: Some(1),
			gesture: "select".into(),
			source: "glasses_r".into(),
			index: None,
			list_index: None,
			target_id: Some("learn:prompt:wrong:cue:0".into()),
			command_id: Some("cmd-bad-target".into()),
			menu_item_id: None,
			hold_id: None,
			session: Some("a".repeat(32)),
			cancels_ptt: false,
		},
	] {
		assert_eq!(
			runtime::resolve(&mut hud, &bad, &frame1, &active_queue, gctx),
			Err(bridge::LedgerStatus::Stale)
		);
	}

	// Valid Phase 1 (Prompt) 1× tap -> LearnAdvance -> Phase 2 (Reveal, review = true).
	let ok1 = bridge::GestureInput {
		revision: 10,
		interaction_epoch: Some(1),
		gesture: "select".into(),
		source: "glasses_r".into(),
		index: None,
		list_index: None,
		target_id: Some(focus1.clone()),
		command_id: Some("cmd-p1".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	assert_eq!(
		runtime::resolve(&mut hud, &ok1, &frame1, &active_queue, gctx),
		Ok(HudCmd::LearnAdvance { target_id: focus1.clone() })
	);
	assert!(hud.learn.advance_with_target(&focus1));

	let (items2, focus2, primary2) = hud.render_learn(&mut m);
	assert!(m.review, "Reveal frame must set review=true");
	assert!(items2.is_empty());
	assert!(focus2.starts_with("learn:reveal:"));
	assert_ne!(focus1, focus2);
	let frame2 = build_frame(11, 2, &m, items2, focus2.clone(), primary2);

	// CRITICAL INVARIANT: Reveal (`review=true`) MUST NEVER resolve as HudCmd::QueueConfirm
	// even when `active_queue.review == true`!
	let ok2 = bridge::GestureInput {
		revision: 11,
		interaction_epoch: Some(2),
		gesture: "select".into(),
		source: "glasses_r".into(),
		index: None,
		list_index: None,
		target_id: Some(focus2.clone()),
		command_id: Some("cmd-p2".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	let cmd2 = runtime::resolve(&mut hud, &ok2, &frame2, &active_queue, gctx).unwrap();
	assert_eq!(cmd2, HudCmd::LearnAdvance { target_id: focus2.clone() });
	assert_ne!(cmd2, HudCmd::QueueConfirm);
	assert!(hud.learn.advance_with_target(&focus2));

	// Phase 3: Grade list (Помню / Трудно / Снова / Неясно).
	let (items3, focus3, primary3) = hud.render_learn(&mut m);
	assert!(!m.review);
	assert_eq!(items3.len(), 4);
	let good_target = items3[0].target_id.clone().unwrap();
	let frame3 = build_frame(12, 3, &m, items3, focus3, primary3);

	// Stale Reveal tap replayed against Grade MUST be rejected!
	assert_eq!(
		runtime::resolve(&mut hud, &ok2, &frame3, &active_queue, gctx),
		Err(bridge::LedgerStatus::Stale)
	);

	// Mismatched listIndex vs targetId MUST be rejected!
	let mismatch_idx = bridge::GestureInput {
		revision: 12,
		interaction_epoch: Some(3),
		gesture: "select".into(),
		source: "ring".into(),
		index: Some(1),
		list_index: Some(1),
		target_id: Some(good_target.clone()),
		command_id: Some("cmd-mismatch-idx".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	assert_eq!(
		runtime::resolve(&mut hud, &mismatch_idx, &frame3, &active_queue, gctx),
		Err(bridge::LedgerStatus::Stale)
	);

	// Valid Grade select -> LearnGrade -> persists to LearnStore!
	let ok3 = bridge::GestureInput {
		revision: 12,
		interaction_epoch: Some(3),
		gesture: "select".into(),
		source: "ring".into(),
		index: Some(0),
		list_index: Some(0),
		target_id: Some(good_target.clone()),
		command_id: Some("cmd-p3".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	assert_eq!(
		runtime::resolve(&mut hud, &ok3, &frame3, &active_queue, gctx),
		Ok(HudCmd::LearnGrade { target_id: good_target.clone() })
	);
	let graded = hud
		.learn
		.apply_grade(&good_target, now, "g2", 2100)
		.expect("grade persisted");
	assert!(graded.persisted);
	assert_eq!(store.schedule(&graded.node_id).unwrap().reps, 1);

	// Stale Learn target arriving after switching to Queue MUST NEVER confirm agent approval!
	hud.view = HudView::Queue;
	let queue_frame = bridge::Frame {
		revision: 50,
		interaction_epoch: 10,
		mode: "queue".into(),
		screen: "question".into(),
		review: true,
		focus_id: "review:99".into(),
		..bridge::Frame::default()
	};
	let stale_learn_on_queue = bridge::GestureInput {
		revision: 50,
		interaction_epoch: Some(10),
		gesture: "select".into(),
		source: "glasses_r".into(),
		index: None,
		list_index: None,
		target_id: Some(good_target),
		command_id: Some("cmd-cross-leak".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	assert_eq!(
		runtime::resolve(&mut hud, &stale_learn_on_queue, &queue_frame, &active_queue, gctx),
		Err(bridge::LedgerStatus::Stale)
	);

	// 2× Back on Learn exits cleanly back to Dashboard.
	hud.view = HudView::Learn;
	let (items4, focus4, primary4) = hud.render_learn(&mut m);
	let frame4 = build_frame(13, 4, &m, items4, focus4.clone(), primary4);
	let back = bridge::GestureInput {
		revision: 13,
		interaction_epoch: Some(4),
		gesture: "back".into(),
		source: "glasses_r".into(),
		index: None,
		list_index: None,
		target_id: Some(focus4),
		command_id: Some("cmd-back".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	assert_eq!(
		runtime::resolve(&mut hud, &back, &frame4, &active_queue, gctx),
		Ok(HudCmd::None)
	);
	assert_eq!(hud.view, HudView::Dashboard);

	// HudData for Learn has kind="learn" and zero leaked private notifications.
	let learn_hud = hud.build_learn_hud(bridge::HudData {
		kind: "dashboard".into(),
		chats: vec![bridge::HudChat {
			id: "c1".into(),
			name: "Private".into(),
			count: 1,
			age: "1м".into(),
			preview: "Secret".into(),
		}],
		..bridge::HudData::default()
	});
	assert_eq!(learn_hud.kind, "learn");
	assert!(learn_hud.chats.is_empty());
}

#[test]
fn proactive_voice_briefing_offer_enforces_strict_gating_dedup_and_never_auto_approves() {
	use tern_carly::coordinator::{
		ExecutionTarget, HostId, Proposal, ProposalOption, ProposalSeverity, ProposalStatus,
	};

	let now: jiff::Timestamp = "2027-01-04T14:00:00Z".parse().unwrap();
	let make_prop = |id: &str, rev: u64, severity: ProposalSeverity| Proposal {
		id:               id.to_owned(),
		task_id:          None,
		rev,
		host_id:          HostId::local(),
		execution_target: ExecutionTarget::LocalDaemon,
		optional_pane:    None,
		severity,
		title:            String::from("Конфликт в личной ветке feat-x"),
		summary:          String::from("Есть конфликт при интеграции"),
		why:              String::from("Ветка завершена и прошла тесты"),
		what_happened:    String::from("Обнаружен конфликт в main"),
		options:          vec![
			ProposalOption {
				id:                  String::from("open_diff"),
				label:               String::from("Открыть сравнение"),
				safe_for_g2_one_tap: false,
				is_destructive:      false,
			},
			ProposalOption {
				id:                  String::from("defer"),
				label:               String::from("Позже"),
				safe_for_g2_one_tap: true,
				is_destructive:      false,
			},
		],
		sha_lock:         None,
		status:           ProposalStatus::Pending,
		decision:         None,
		created_at:       now,
		expires_at:       None,
		voice_briefing:   None,
	};

	let open_gate = display::BriefingGateInput {
		glasses_worn:         true,
		has_personal_headset: true,
		call_active:          false,
		ptt_active:           false,
		audio_busy:           false,
		phone_voice_active:   false,
		quiet_hours:          false,
	};

	// 1. Info severity MUST NOT trigger a proactive voice offer.
	let info = vec![make_prop("p-info", 1, ProposalSeverity::Info)];
	assert_eq!(display::select_briefing_offer(&info, &[], open_gate), None);

	// 2. Urgent proposal triggers only when ALL gate preconditions hold.
	let urgent = vec![make_prop("p-urgent", 2, ProposalSeverity::Urgent)];
	let offer = display::select_briefing_offer(&urgent, &[], open_gate)
		.expect("eligible when glasses worn + personal headset + idle + day");
	assert_eq!(offer.proposal_id, "p-urgent");
	assert_eq!(offer.revision, 2);
	assert_eq!(offer.prompt, "Есть конфликт. Рассказать голосом?");
	assert!(!offer.script.is_empty());
	assert!(!offer.script.contains("вариант А"));

	// 3. Every single gate blocker suppresses the offer cleanly.
	assert_eq!(
		display::select_briefing_offer(&urgent, &[], display::BriefingGateInput { glasses_worn: false, ..open_gate }),
		None,
		"must require glasses truly worn (wear == worn)"
	);
	assert_eq!(
		display::select_briefing_offer(&urgent, &[], display::BriefingGateInput { has_personal_headset: false, ..open_gate }),
		None,
		"must require personal headset"
	);
	assert_eq!(
		display::select_briefing_offer(&urgent, &[], display::BriefingGateInput { call_active: true, ..open_gate }),
		None
	);
	assert_eq!(
		display::select_briefing_offer(&urgent, &[], display::BriefingGateInput { ptt_active: true, ..open_gate }),
		None
	);
	assert_eq!(
		display::select_briefing_offer(&urgent, &[], display::BriefingGateInput { audio_busy: true, ..open_gate }),
		None
	);
	assert_eq!(
		display::select_briefing_offer(&urgent, &[], display::BriefingGateInput { phone_voice_active: true, ..open_gate }),
		None
	);
	assert_eq!(
		display::select_briefing_offer(&urgent, &[], display::BriefingGateInput { quiet_hours: true, ..open_gate }),
		None
	);

	// 4. Deduplication per (proposal_id, rev): same rev suppressed, bumped rev offered.
	let offered = vec![(String::from("p-urgent"), 2)];
	assert_eq!(display::select_briefing_offer(&urgent, &offered, open_gate), None);
	let bumped = vec![make_prop("p-urgent", 3, ProposalSeverity::Urgent)];
	assert!(display::select_briefing_offer(&bumped, &offered, open_gate).is_some());

	// 5. G2 HUD rendering & generation-fenced Accept/Later/Back gestures.
	let mut hud = Hud::default();
	hud.present_briefing_offer(offer.clone());
	assert_eq!(hud.view, HudView::BriefingOffer);
	let mut m = Model::default();
	let (items, focus, primary) = hud.render_briefing_offer(&mut m);
	assert_eq!(primary, "briefing_offer");
	assert_eq!(items.len(), 2);
	assert_eq!(items[0].label, "Рассказать");
	assert_eq!(items[1].label, "Позже");
	assert!(m.lines.iter().any(|l| l.contains("Есть конфликт. Рассказать голосом?")));

	let frame = bridge::Frame {
		revision: 11,
		interaction_epoch: 5,
		mode: "call".into(),
		screen: "briefing_offer".into(),
		focus_id: focus.clone(),
		primary_action: primary,
		list_items: items.clone(),
		..bridge::Frame::default()
	};
	let snap = Snapshot::default();
	let gctx = ctx(false, false, false, 0, 2_000);

	// Stale revision rejected.
	let stale = bridge::GestureInput {
		revision: 10,
		interaction_epoch: Some(5),
		gesture: "select".into(),
		source: "glasses_r".into(),
		index: Some(0),
		list_index: Some(0),
		target_id: items[0].target_id.clone(),
		command_id: Some("cmd-stale".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	assert_eq!(runtime::resolve(&mut hud, &stale, &frame, &snap, gctx), Err(bridge::LedgerStatus::Stale));

	// Valid Accept emits AcceptBriefingOffer (starts voice briefing call, never approves proposal!).
	let accept = bridge::GestureInput {
		revision: 11,
		interaction_epoch: Some(5),
		gesture: "select".into(),
		source: "glasses_r".into(),
		index: Some(0),
		list_index: Some(0),
		target_id: items[0].target_id.clone(),
		command_id: Some("cmd-accept".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	assert_eq!(
		runtime::resolve(&mut hud, &accept, &frame, &snap, gctx),
		Ok(HudCmd::AcceptBriefingOffer {
			proposal_id: String::from("p-urgent"),
			revision:    2,
			script:      offer.script.clone(),
		})
	);

	// Back / 2× dismisses offer cleanly.
	let back = bridge::GestureInput {
		revision: 11,
		interaction_epoch: Some(5),
		gesture: "back".into(),
		source: "glasses_r".into(),
		index: None,
		list_index: None,
		target_id: Some(focus),
		command_id: Some("cmd-back".into()),
		menu_item_id: None,
		hold_id: None,
		session: Some("a".repeat(32)),
		cancels_ptt: false,
	};
	assert_eq!(
		runtime::resolve(&mut hud, &back, &frame, &snap, gctx),
		Ok(HudCmd::DismissBriefingOffer {
			proposal_id: String::from("p-urgent"),
			revision:    2,
		})
	);
}
