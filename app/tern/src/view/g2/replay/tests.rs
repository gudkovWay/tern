use std::time::{Duration, Instant};

use record::{Recorder, Request};

use super::*;
use crate::view::g2::{
	Model,
	bridge::{Frame, ListItem},
};

fn candidate(r: &mut Recorder, rev: u64, screen: &str, title: &str) {
	let page = Model {
		title: title.into(),
		lines: vec!["Какой вариант выбрать?".into()],
		..Model::default()
	};
	let frame = Frame {
		revision: rev,
		interaction_epoch: rev + 1,
		mode: "queue".into(),
		screen: screen.into(),
		footer: "1×: Выбор   2×: Назад".into(),
		title: "PRIVATE TOAST".into(),
		list_items: ["Компактный", "Подробный"]
			.iter()
			.enumerate()
			.map(|(i, label)| ListItem {
				label: (*label).into(),
				selected: i == rev as usize % 2,
				..ListItem::default()
			})
			.collect(),
		..Frame::default()
	};
	r.offer(&frame, &page);
}

#[test]
fn sliding_window_retains_the_visible_baseline_but_no_unsent_or_expired_input() {
	let mut r = Recorder::default();
	let now = Instant::now();
	candidate(&mut r, 1, "queue", "Astra");
	assert!(r.clip(now, "v", Request::default()).is_none());
	r.seen(1, now);
	r.event(Event { kind: "select".into(), ..Event::default() }, now);
	candidate(&mut r, 2, "question", "Neon");
	r.seen(2, now + Duration::from_secs(38));
	r.seen(1, now + Duration::from_secs(39));
	candidate(&mut r, 3, "home", "unsent");
	let clip = r
		.clip(now + Duration::from_secs(40), "v", Request::default())
		.unwrap();
	assert_eq!(clip.duration, 30_000);
	assert_eq!(
		clip
			.frames
			.iter()
			.map(|f| (f.ms, f.rev))
			.collect::<Vec<_>>(),
		[(0, 1), (28_000, 2)]
	);
	assert!(clip.events.is_empty());
	let short = r
		.clip(
			now + Duration::from_secs(40),
			"v",
			Request::spoken("Сохрани последние 15 секунд для демонстрации").unwrap(),
		)
		.unwrap();
	assert!(short.demo && short.note.is_empty());
	assert_eq!(short.frames[1].ms, 13_000);
}

#[test]
fn voice_never_routes_an_ambiguous_or_incidental_request() {
	let r = Request::spoken(
		"Карли, сохрани последние 30 секунд. После ответа пропал фокус. Передай Астре.",
	)
	.unwrap();
	assert_eq!(r.target, Target::Astra);
	assert!(r.note.contains("фокус"));
	assert_eq!(
		Request::spoken("Сохрани повтор, отправь Неону")
			.unwrap()
			.target,
		Target::Neon
	);
	for s in [
		"Не сохрани последние 30 секунд",
		"Сохрани последние 31 секунду",
		"Сохрани файл",
		"Сохрани последние 30 сообщений",
	] {
		assert!(Request::spoken(s).is_none());
	}
	for s in [
		"Сохрани повтор, передай Астре, передай Неону",
		"Сохрани повтор, не отправь Астре",
		"Сохрани повтор. Надпись «передай Астре»",
		"Сохрани повтор, отправь Неону и Астре",
		"Сохрани последние пятнадцать секунд для друзей, передай Астре",
	] {
		assert_eq!(Request::spoken(s).unwrap().target, Target::Phone);
	}
}

#[test]
fn suppressed_rebuild_never_appears_in_replay() {
	let mut recorder = Recorder::default();
	let now = Instant::now();
	candidate(&mut recorder, 1, "home", "One");
	recorder.seen(1, now);
	candidate(&mut recorder, 2, "question", "Two");
	recorder.trace(&serde_json::json!({"entries":[
		{"rawEnvelope":"frame","eventType":"present","resultStatus":"deferred","rev":2},
		{"rawEnvelope":"gesture","eventType":"select","resultStatus":"received","rev":2}
	]}), now);
	let clip = recorder.clip(now, "test", Request::default()).unwrap();
	assert_eq!(clip.frames.iter().map(|f| f.rev).collect::<Vec<_>>(), [1]);
}

#[test]
fn trace_only_exports_presented_frames_and_bounded_diagnostics() {
	let mut r = Recorder::default();
	let now = Instant::now();
	candidate(&mut r, 1, "thread", "PRIVATE CHAT");
	r.trace(&serde_json::json!({"entries":[{"rawEnvelope":"frame","resultStatus":"applied","eventType":"present","rev":1,"lensMs":12,"ackMs":7,"focusId":"PRIVATE ID"}]}),now);
	let mut clip = r.clip(now, "0.1.8", Request::default()).unwrap();
	assert_eq!(clip.events[0].lens, Some(12));
	assert_eq!(clip.events[0].ack, Some(7));
	assert!(clip.frames[0].masked);
	assert!(!clip.encode().unwrap().contains("PRIVATE"));
	clip.photo = Some("data:text/html,bad".into());
	assert!(clip.encode().is_err());
	clip.photo = None;
	clip.mark = Some(9);
	assert!(clip.encode().is_err());
}

#[test]
fn saved_history_rotates_and_viewer_keeps_markup_inert() {
	let dir = tempfile::tempdir().unwrap();
	let mut r = Recorder::default();
	let now = Instant::now();
	candidate(&mut r, 1, "queue", "Запросы Tern");
	r.seen(1, now);
	r.event(
		Event {
			kind: "select".into(),
			source: "ring".into(),
			status: "received".into(),
			rev: 1,
			..Event::default()
		},
		now + Duration::from_millis(640),
	);
	candidate(&mut r, 2, "question", "Neon");
	r.seen(2, now + Duration::from_millis(720));
	r.event(
		Event {
			kind: "down".into(),
			source: "glasses_r".into(),
			status: "received".into(),
			rev: 2,
			..Event::default()
		},
		now + Duration::from_millis(1450),
	);
	candidate(&mut r, 3, "question", "Neon");
	r.seen(3, now + Duration::from_millis(1520));
	let mut clip = r
		.clip(now + Duration::from_secs(3), "0.1.8", Request::default())
		.unwrap();
	clip.note = "</script><script>throw 1</script>".into();
	let id = clip.saved;
	for i in 0..10 {
		clip.saved = id + i;
		store(dir.path(), clip.saved, &clip.encode().unwrap()).unwrap();
	}
	let ids = files(dir.path()).unwrap();
	assert_eq!(ids.len(), 8);
	assert_eq!(*ids.last().unwrap(), id + 2);
	let before = load(dir.path(), ids[0]).unwrap();
	let mut after = load(dir.path(), ids[1]).unwrap();
	after.frames.pop();
	let html = viewer(&[before, after]).unwrap();
	assert!(!html.contains("<script>throw 1"));
	assert!(html.contains("\\u003c/script>"));
	assert!(!html.contains("PRIVATE TOAST"));
	// Optional rendered fixture for exercising this exact offline document in a
	// browser.
	if let Some(out) = std::env::var_os("TERN_G2_REPLAY_FIXTURE") {
		write_private(Path::new(&out), &html).unwrap();
	}
}

#[test]
fn learn_frames_record_prompt_reveal_grade_and_friends_sanitization_stays_safe() {
	let mut r = Recorder::default();
	let now = Instant::now();

	// Phase 1: Learn Prompt (non-sensitive -> recorded unmasked in private Разбор)
	let prompt_page = Model {
		title:     "L1 · Ловушка трёх знаменателей".into(),
		lines:     vec!["Какой знаменатель у FPR?".into()],
		sensitive: false,
		..Model::default()
	};
	let prompt_frame = Frame {
		revision:          10,
		interaction_epoch: 1,
		mode:              "learn".into(),
		screen:            "learn".into(),
		title:             prompt_page.title.clone(),
		lines:             prompt_page.lines.clone(),
		footer:            "1×: Ответ · 2×: Назад".into(),
		review:            false,
		page:              1,
		pages:             1,
		..Frame::default()
	};
	r.offer(&prompt_frame, &prompt_page);
	r.seen(10, now);

	// Phase 2: Learn Reveal (`review = true`)
	let reveal_page = Model {
		title:     "L1 · Ловушка трёх знаменателей".into(),
		lines:     vec!["FPR = FP / (FP + TN)".into(), "Знаменатель — все истинные 0".into()],
		review:    true,
		sensitive: false,
		..Model::default()
	};
	let reveal_frame = Frame {
		revision:          11,
		interaction_epoch: 2,
		mode:              "learn".into(),
		screen:            "learn".into(),
		title:             reveal_page.title.clone(),
		lines:             reveal_page.lines.clone(),
		footer:            "1×: Оценить · 2×: Назад".into(),
		review:            true,
		page:              1,
		pages:             1,
		..Frame::default()
	};
	r.offer(&reveal_frame, &reveal_page);
	r.seen(11, now + Duration::from_millis(800));

	// Phase 3: Learn Grade (`list_items` with 4 ratings)
	let grade_page = Model {
		title:     "L1 · Ловушка трёх знаменателей".into(),
		lines:     vec!["Какой знаменатель у FPR?".into()],
		list:      true,
		sensitive: false,
		..Model::default()
	};
	let grade_frame = Frame {
		revision:          12,
		interaction_epoch: 3,
		mode:              "learn".into(),
		screen:            "learn".into(),
		title:             grade_page.title.clone(),
		lines:             grade_page.lines.clone(),
		footer:            "1×: Оценить · 2×: Назад".into(),
		review:            false,
		page:              1,
		pages:             1,
		list_items:        ["Помню", "Трудно", "Снова", "Неясно"]
			.iter()
			.enumerate()
			.map(|(i, label)| ListItem {
				id:        format!("learn:grade:n:c:{i}:3"),
				label:     (*label).into(),
				target_id: Some(format!("learn:grade:n:c:{i}:3")),
				selected:  i == 0,
				..ListItem::default()
			})
			.collect(),
		..Frame::default()
	};
	r.offer(&grade_frame, &grade_page);
	r.seen(12, now + Duration::from_millis(1600));

	// Sensitive private thread frame beside Learn MUST remain masked.
	candidate(&mut r, 13, "thread", "PRIVATE WORK CHAT");
	r.seen(13, now + Duration::from_millis(2400));

	let clip = r
		.clip(
			now + Duration::from_secs(3),
			"0.1.10",
			Request::spoken("Сохрани последние 15 секунд для друзей").unwrap(),
		)
		.expect("learn replay clip");
	assert!(clip.demo, "Для друзей request sets demo=true");
	assert!(clip.note.is_empty(), "Для друзей strips spoken note");
	assert_eq!(clip.frames.len(), 4);
	assert_eq!(clip.frames[0].screen, "learn");
	assert!(!clip.frames[0].masked && !clip.frames[0].review);
	assert!(clip.frames[1].review && !clip.frames[1].masked);
	assert_eq!(clip.frames[2].items, vec!["Помню", "Трудно", "Снова", "Неясно"]);
	assert!(clip.frames[3].masked, "private thread must stay masked");

	let encoded = clip.encode().expect("valid clip JSON");
	assert!(!encoded.contains("PRIVATE WORK CHAT"));
	let html = viewer(&[clip]).expect("offline viewer HTML");
	// Player contains allowlisted Learn screen labels and redacted Для друзей literals.
	assert!(html.contains("learn:'Учёба'"));
	assert!(html.contains("Ответ на карточку"));
	assert!(html.contains("Вопрос карточки"));
	assert!(html.contains("Оцените ответ"));
}
