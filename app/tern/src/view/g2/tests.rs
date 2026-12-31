use audio::TelegramNotice;
use display::hud::{GestureCtx, Hud, HudCmd, HudView, recording_status};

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
fn hud_cycles_views_on_hold_and_back_never_hangs_up_a_live_call() {
	let mut hud = Hud::default();
	assert_eq!(hud.view, HudView::Dashboard);

	// Idle hold_start cycles Dashboard -> Queue -> Call -> Telegram -> Dashboard.
	assert_eq!(
		hud.on_gesture("hold_start", "ring", None, ctx(false, false, false, 0, 100)),
		HudCmd::QueueList
	);
	assert_eq!(hud.view, HudView::Queue);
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

	// Select on Dashboard refreshes limits when waiting == 0, jumps to Queue when waiting > 0.
	assert_eq!(
		hud.on_gesture("select", "glasses_r", None, ctx(false, false, false, 0, 500)),
		HudCmd::RefreshLimits
	);
	assert_eq!(
		hud.on_gesture("select", "glasses_r", None, ctx(false, false, false, 2, 600)),
		HudCmd::QueueList
	);
	assert_eq!(hud.view, HudView::Queue);

	// Menu direct view jump & call controls.
	assert_eq!(
		hud.on_gesture("menu", "ring", Some(2), ctx(true, false, false, 0, 700)),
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
		hud.on_gesture("menu", "ring", Some(6), ctx(true, false, false, 0, 900)),
		HudCmd::EndCall
	);
}

#[test]
fn live_call_hold_mutes_or_runs_push_to_talk_on_release() {
	let mut hud = Hud { view: HudView::Call, ..Hud::default() };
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
		sender:  "Alice".into(),
		preview: "Initial".into(),
		time_ms: 1000,
	};
	// Initial seed never fires a toast.
	hud.sync_telegram(vec![first.clone()], 1000);
	assert!(hud.toast_banner(1100, false, false).is_none());

	let second = TelegramNotice {
		id:      "n2".into(),
		sender:  "Bob".into(),
		preview: "Деплой готов".into(),
		time_ms: 2000,
	};
	hud.sync_telegram(vec![second, first], 2000);
	let banner = hud.toast_banner(2500, false, false).unwrap();
	assert!(banner.contains("Bob") && banner.contains("Деплой готов"));
	// Suppressed during review or while speaking.
	assert!(hud.toast_banner(2500, true, false).is_none());
	assert!(hud.toast_banner(2500, false, true).is_none());
	// Expires after 4.5s.
	assert!(hud.toast_banner(6500, false, false).is_none());

	// Tapping Dashboard while toast is active opens Telegram detail directly.
	assert_eq!(
		hud.on_gesture("select", "glasses_r", None, ctx(false, false, false, 2, 3000)),
		HudCmd::None
	);
	assert_eq!(hud.view, HudView::Telegram);
	assert!(hud.tg_detail);
	let mut m = Model::default();
	hud.render_telegram(&mut m, true);
	assert_eq!(m.title, "Bob");
	assert!(m.lines.join(" ").contains("Деплой готов"));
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
	assert!(!Action::CopyBridgeUrl.from_desktop(&page));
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
		..Model::default()
	}
	.projection();
	scrub_telegram_projection(&mut dash, "dashboard", Some("TERN · LIVE"));
	assert_eq!(dash.title, "TERN · LIVE");
	assert!(!dash.title.contains("Bob") && !dash.title.contains("секретный"));

	// Opus base64 wire frame bounds: >2048 encoded or >1275 decoded rejected.
	let valid = OmpRequest::Voice(VoiceRequest::Audio { seq: 1, opus: vec![0xAA; 1_275] });
	let valid_json = serde_json::to_string(&valid).unwrap();
	assert_eq!(serde_json::from_str::<OmpRequest>(&valid_json).unwrap(), valid);

	let too_big_decoded = OmpRequest::Voice(VoiceRequest::Audio { seq: 2, opus: vec![0xBB; 1_276] });
	let too_big_json = serde_json::to_string(&too_big_decoded).unwrap();
	assert!(serde_json::from_str::<OmpRequest>(&too_big_json).is_err());

	let huge_b64 = format!(r#"{{"Voice":{{"Audio":{{"seq":3,"opus":"{}"}}}}}}"#, "A".repeat(2_052));
	assert!(serde_json::from_str::<OmpRequest>(&huge_b64).is_err());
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
