use display::alerts::{
	Alerts, Route, accepts_turn, gesture_command, recording_status, voice_preview,
};

use super::*;

#[test]
fn a_tap_without_a_call_only_opens_a_content_free_glance() {
	let mut m = Model {
		lens: true,
		wearing: true,
		online: true,
		waiting: 2,
		route: "Ответ текстом".into(),
		pin: "623441".into(),
		transcript: "Не показывать".into(),
		..Model::default()
	};
	let mut g = display::alerts::Glance::default();
	assert!(!g.render(&mut m, false));
	g.gesture("select");
	assert!(g.render(&mut m, false));
	assert!(m.lines[0].contains('2'));
	assert!(!m.live && !m.recording && !m.sensitive);
	assert!(!m.lines.join(" ").contains(&m.pin));
	assert!(!m.lines.join(" ").contains(&m.transcript));
	g.gesture("back");
	assert!(!g.render(&mut m, false));
	g.gesture("select");
	assert!(!g.render(&mut m, true));
	assert!(!g.render(&mut m, false));
	g.gesture("select");
	m.wearing = false;
	assert!(!g.render(&mut m, false));
	m.wearing = true;
	assert!(!g.render(&mut m, false));
}

#[test]
fn one_signal_per_wait_lens_then_headset_then_card() {
	let mut m = Model { signals: true, lens: true, wearing: true, ..Model::default() };
	let mut cues = Alerts::default();
	let route = Route::select(&m, false, true);
	assert_eq!(route, Route::Lens);
	assert_eq!(cues.update(Some("one"), route, 8, false), Some(route));
	assert!(cues.widget().is_none());
	assert!(cues.active(9));
	cues.presented(70);
	cues.acknowledge(70);
	assert!(!cues.active(4008));
	m.wearing = false;
	let route = Route::select(&m, false, true);
	assert_eq!(route, Route::Headset);
	assert_eq!(cues.update(Some("one"), route, 5000, false), None);
	assert_eq!(cues.update(Some("two"), route, 5001, false), Some(route));
	assert_eq!(cues.update(Some("two"), Route::Card, 5002, false), None);
	assert!(cues.widget().is_none());
	let route = Route::select(&m, false, false);
	assert_eq!(route, Route::Card);
	assert_eq!(cues.update(Some("three"), route, 5003, false), Some(route));
	assert_eq!(cues.widget(), Some("5003-three"));
	assert_eq!(cues.update(None, route, 5004, false), None);
	assert!(cues.widget().is_none());
	assert!(!route.label().is_empty());
}

#[test]
fn unacknowledged_lens_delivery_falls_back_once_but_a_withdrawn_one_never_does() {
	let mut cues = Alerts::default();
	let key = Some("turn-4");
	assert_eq!(cues.update(key, Route::Lens, 10, false), Some(Route::Lens));
	cues.presented(40);
	cues.acknowledge(39);
	assert_eq!(cues.update(key, Route::Lens, 11, false), None);
	assert_eq!(cues.update(key, Route::Headset, 12, false), Some(Route::Headset));
	assert!(!cues.active(13));
	assert_eq!(cues.update(key, Route::Headset, 13, false), None);
	assert_eq!(cues.update(Some("wait-5"), Route::Lens, 15, false), Some(Route::Lens));
	cues.presented(42);
	assert_eq!(cues.update(None, Route::Headset, 16, false), None);
	assert!(!cues.active(17));
	assert!(cues.widget().is_none());
}

#[test]
fn dictation_or_speech_defer_one_active_signal_never_a_cancelled_one() {
	let mut m = Model { signals: true, ..Model::default() };
	let mut cues = Alerts::default();
	assert_eq!(Route::select(&m, true, true), Route::Wait);
	assert_eq!(cues.update(Some("one"), Route::Wait, 0, false), None);
	assert_eq!(cues.update(None, Route::Wait, 5, false), None);
	assert_eq!(cues.update(None, Route::Headset, 6, false), None);
	m.speaking = true;
	assert_eq!(Route::select(&m, false, true), Route::Wait);
	assert_eq!(cues.update(Some("two"), Route::Wait, 7, false), None);
	assert_eq!(cues.update(Some("three"), Route::Wait, 8, false), None);
	assert_eq!(cues.update(Some("three"), Route::Headset, 9, false), Some(Route::Headset));
	assert_eq!(cues.update(Some("three"), Route::Headset, 10, false), None);
	m.dnd = true;
	assert_eq!(Route::select(&m, false, true), Route::Silent);
	assert_eq!(cues.update(Some("four"), Route::Silent, 11, true), None);
	assert_eq!(cues.update(Some("four"), Route::Headset, 12, false), None);
	assert_eq!(cues.update(Some("four"), Route::Headset, 13, true), Some(Route::Headset));
	m.dnd = false;
	m.muted = true;
	assert_eq!(Route::select(&m, false, true), Route::Silent);
	m.muted = false;
	m.signals = false;
	assert_eq!(Route::select(&m, false, true), Route::Silent);
}

#[test]
fn action_requires_a_live_worn_typed_review_not_similar_looking_agent_text() {
	let mut m = Model {
		live: true,
		wearing: true,
		lens: true,
		lines: vec!["Выбрано · не отправлено".into(), "да".into(), "Подтвердить?".into()],
		..Model::default()
	};
	assert_eq!(gesture_command(&m, "select"), Some("открыть"));
	m.review = true;
	assert_eq!(gesture_command(&m, "select"), Some("подтвердить"));
	assert_eq!(gesture_command(&m, "exit"), None);
	assert_eq!(gesture_command(&m, "voice"), None);
	m.wearing = false;
	assert_eq!(gesture_command(&m, "select"), None);
	m.wearing = true;
	m.live = false;
	assert_eq!(gesture_command(&m, "select"), None);
}

#[test]
fn turn_is_discarded_after_hangup_muting_restart_or_mismatched_echo() {
	let captured = (7, 2);
	assert!(accepts_turn(captured, captured, true, 8, Some(8)));
	assert!(accepts_turn(captured, captured, true, 8, None));
	assert!(!accepts_turn(captured, captured, true, 8, Some(7)));
	assert!(!accepts_turn(captured, captured, false, 8, Some(8)));
	assert!(!accepts_turn(captured, (8, 2), true, 8, Some(8)));
	assert!(!accepts_turn(captured, (7, 4), true, 8, Some(8)));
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
fn short_spoken_intro_does_not_truncate_the_paged_russian_explanation() {
	let text = format!(
		"**Только в фоне** — после сворачивания.\n{} {}",
		"абвгдеёжз".repeat(42),
		"несколько слов. ".repeat(25)
	);
	assert_eq!(voice_preview(&text), "Только в фоне — после сворачивания.");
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
fn the_mirror_projects_one_page_not_pairing_or_unabridged_speech() {
	let mut m = Model {
		live: true,
		mirror: true,
		review: true,
		choices: 2,
		target: "A1".into(),
		pin: "112233".into(),
		transcript: "private input".into(),
		answer: "private reply".into(),
		lines: vec!["one page".into()],
		..Model::default()
	};
	let page = m.projection();
	assert!(page.pin.is_empty() && page.transcript.is_empty() && page.answer.is_empty());
	assert_eq!(page.lines, m.lines);
	assert!(page.review);
	assert!(!Action::Start.from_desktop(&page) && !Action::Pair.from_desktop(&page));
	assert!(!Action::Command("запусти процесс".into()).from_desktop(&page));
	assert!(Action::Command("подтвердить".into()).from_desktop(&page));
	m.mirror = false;
	let page = m.projection();
	assert!(page.lines.is_empty() && page.target.is_empty() && !page.review && page.choices == 0);
	assert!(!Action::Command("подтвердить".into()).from_desktop(&page));
	assert!(Action::End.from_desktop(&page));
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
				model: Box::new(Model { live: true, mirror: true, review: true, ..Model::default() }),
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
	let confirm = Action::Command("подтвердить".into());
	act(&mut app, earlier, confirm.clone());
	assert!(controls().is_empty());
	let current = app.g2.driver.as_ref().unwrap().selection();
	assert_eq!(current.revision, 42);
	act(&mut app, current, confirm.clone());
	assert_eq!(controls(), [(17, 42, confirm)]);
}

#[cfg(desktop)]
#[test]
fn returning_to_options_preserves_the_queue_and_hangup_clears_the_reader() {
	use crate::{session::Session, settings::Settings};
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let mut d = Driver { started: Some(Instant::now()), ..Driver::default() };
	d.command(&mut app, "Кто ждёт ответа?");
	assert!(d.queue.current().list);
	assert_eq!(d.reply, "Сейчас никто не ждёт.");
	d.command(&mut app, "Статус ответа");
	assert!(d.reply.contains("ещё нет ответа"));
	let feedback = d.compose(&app);
	assert!(feedback.lines.join(" ").contains("ещё нет ответа"));
	assert!(!feedback.review);
	d.command(&mut app, "Подтверждаю");
	assert!(d.compose(&app).list && d.reply.is_empty());
	d.reading = Some(Reading::new(&"Очень длинная заметка. ".repeat(50)));
	d.command(&mut app, "дальше");
	assert_eq!(d.compose(&app).page, 2);
	d.command(&mut app, "к вариантам");
	assert!(d.compose(&app).list);
	d.transcript = "не публиковать".into();
	d.finish("Отбой");
	let idle = d.compose(&app);
	assert!(
		!idle.live && idle.lines.is_empty() && idle.transcript.is_empty() && idle.answer.is_empty()
	);
}
