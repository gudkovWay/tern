use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::json;
use stencil_term::{Inbox, Screen, Terminal};

use super::*;
use crate::{session::Session, settings::Settings};

#[derive(Clone, Default)]
struct Sent(Arc<Mutex<Vec<u8>>>);

impl stencil_term::Link for Sent {
	fn write(&mut self, bytes: &[u8]) {
		self.0.lock().extend_from_slice(bytes);
	}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {
		panic!("a voice answer must never paste into a PTY");
	}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

pub(in crate::view) struct Program {
	pane: u64,
	feed: Inbox,
	sent: Sent,
}

const WAITING: &[u8] = b"\x1b]7501;state=blocked:kind=question:app=omp:msg=V2hpY2ggb25lPw==\x07";
const WORKING: &[u8] = b"\x1b]7501;state=working:app=omp\x07";

pub(in crate::view) fn fixture(names: &[&str]) -> (Tern, Vec<Program>) {
	programs(Session::new(Settings::default(), std::env::temp_dir(), true), names)
}

fn programs(mut session: Session, names: &[&str]) -> (Tern, Vec<Program>) {
	session.set_wake(stencil_thread::Wake::Noop);
	let mut programs = Vec::new();
	for (i, name) in names.iter().enumerate() {
		if i != 0 {
			session.new_tab();
		}
		let pane = session.focus_id().unwrap();
		session.tabs[i].name = Some((*name).to_owned());
		let feed = Inbox::new();
		let sent = Sent::default();
		let screen =
			Screen::with_config(80, 24, stencil_term::Config { surfaces: true, ..Default::default() });
		let block = session.pane_mut(pane).unwrap();
		block.agent.command = Some("omp".to_owned());
		block.term = Some(Terminal::remote(screen, sent.clone(), &feed));
		programs.push(Program { pane, feed, sent });
	}
	(Tern::new(session), programs)
}

impl Program {
	fn feed(&self, app: &mut Tern, bytes: &[u8]) {
		app.stage.reclaim_terms(&mut app.session);
		self.feed.push(bytes);
		app.session.poll();
	}

	pub(in crate::view) fn question<const N: usize>(&self, app: &mut Tern, text: &str, options: [&str; N]) {
		let choices = options.iter().enumerate().map(|(index, label)| {
			let id = match index {
				0 => "choice.red".to_owned(),
				1 => "choice.blue".to_owned(),
				_ => format!("choice.{index}"),
			};
			json!({"id":id, "k":"item", "p":{"role":"omp.ask.option", "spans":[{"t":label}]}})
		}).collect::<Vec<_>>();
		let hello = json!({"q":"hello", "v":[1], "app":"omp", "features":[]});
		let open = json!({"id":"s1", "mode":"inline", "role":"omp.session"});
		let frame = json!({"sf":"s1", "s":1, "ops":[["add", "layer", "s1", null,
			{"id":"layer", "k":"col", "c":[
				{"id":"ask", "k":"overlay", "p":{"role":"omp.overlay.ask"}, "c":[
					{"id":"ask.q", "k":"md", "p":{"role":"omp.ask.question", "md":text}},
					{"id":"ask.opts", "k":"list", "p":{"role":"omp.ask.options"}, "c":choices},
					{"id":"ask.actions", "k":"row", "p":{"role":"omp.actions"}, "c":[
						{"id":"ask.actions.submit", "k":"row", "p":{"role":"omp.btn"}}
					]}
				]}
			]}
		]]});
		for (verb, body) in [("q", hello), ("o", open), ("f", frame)] {
			self.feed(app, format!("\x1b_tsp;{verb};{body}\x1b\\").as_bytes());
		}
		self.feed(app, WAITING);
		self.sent.0.lock().clear();
	}

	pub(in crate::view) fn output(&self) -> String {
		String::from_utf8_lossy(&self.sent.0.lock()).into_owned()
	}
}

#[test]
fn docked_omp_question_keeps_every_detail_and_sends_the_native_tap_events() {
	let (mut app, programs) = fixture(&["Лира"]);
	let p = &programs[0];
	let recording = include_str!("../../../goldens/fixtures/omp-panel-ask.jsonl");
	let open = recording.lines().take(3).collect::<Vec<_>>().join("\n");
	p.feed(&mut app, &crate::view::surface::recorded(&open));
	p.feed(&mut app, WAITING);
	p.sent.0.lock().clear();

	let mut queue = Queue::default();
	queue.open_index(&mut app, 0, 1);
	let question = queue.current();
	assert_eq!(question.choices, 3, "Other is not a radio answer");
	assert!(question.lines[1].contains("Park in a bounded replay buffer"));
	queue.select_option(&mut app, 1, 5);
	assert!(queue.current().review && p.output().is_empty());
	queue.confirm(&mut app, 6);
	let sent = p.output();
	let events: Vec<serde_json::Value> = sent
		.split("\x1b\\")
		.filter_map(|part| part.strip_prefix("\x1b_tsp;e;"))
		.map(|data| serde_json::from_str(data).unwrap())
		.collect();
	assert_eq!(events, [
		json!({"ev":"select","id":"2.q0","item":"2.q0/option:1","sf":"s:1"}),
		json!({"ev":"action","id":"2.actions/submit","act":"submit","sf":"s:1"}),
	]);
	queue.confirm(&mut app, 7);
	assert_eq!(p.output(), sent);
}

#[test]
fn voice_addresses_the_displayed_question_not_the_active_tab() {
	let (mut app, programs) = fixture(&["Лира", "Вектор", "Комета"]);
	programs[0].question(&mut app, "Что показывать?", ["Оба режима", "Только ошибки"]);
	programs[2].question(&mut app, "Запустить?", ["Нет", "Да"]);
	let focus = app.session.focus_id();
	let mut q = Queue::default();
	q.list(&mut app, 0);
	let list = q.snapshot();
	assert_eq!(list.waiting, 2);
	assert!(list.lines[0].contains("A1") && list.lines[1].contains("A3"));
	q.open_index(&mut app, 0, 1);
	assert_eq!(q.snapshot().choices, 2);
	q.select_option(&mut app, 0, 2);
	assert!(programs[0].output().is_empty());
	assert_eq!(q.confirm(&mut app, 3), say(NO_RECEIPT));
	let sent = programs[0].output();
	assert!(sent.contains("choice.red") && sent.contains("ask.actions.submit"), "{sent}");
	assert_eq!(q.confirm(&mut app, 4), say(NO_RECEIPT));
	assert_eq!(programs[0].output(), sent);
	assert!(programs[2].output().is_empty());
	assert_eq!(app.session.focus_id(), focus);
	assert_eq!(q.snapshot().waiting, 1);
}

#[cfg(desktop)]
#[test]
fn only_the_submitted_ticket_can_acknowledge_and_an_explicit_lookup_never_repeats_it() {
	use crate::daemon::{
		client::{self, Welcome},
		identity::Identity,
		omp::{OmpReply, OmpRequest},
		wire::{self, Request},
	};

	for (remote, lost, instance) in [
		(false, false, 5),
		(false, true, 5),
		(true, false, 5),
		(true, true, 5),
		(false, false, 1),
		(true, false, 1),
	] {
		let (client, sent) = client::recording(wire::LENS_LEVEL, None);
		let mut session = Session::new(Settings::default(), std::env::temp_dir(), true);
		let welcome = Welcome {
			ids:      1,
			layout:   None,
			identity: Identity::local(),
			conn:     0,
			build:    None,
			version:  wire::LENS_LEVEL,
			plugins:  None,
			window:   Some(String::new()),
		};
		let host = if remote {
			session
				.attach_client("me@box", client.clone(), welcome)
				.unwrap()
		} else {
			session.attach(client.clone(), welcome);
			hosts::LOCAL
		};
		let (mut app, list) = programs(session, &["Первая", "Север"]);
		let p = &list[1];
		assert_eq!(hosts::host_of(p.pane), host);
		assert_eq!(p.pane != hosts::native(p.pane), remote);
		if instance == 1 {
			assert!(sent.lock().iter().any(|request| {
				matches!(request, Request::Spawn(spawn) if spawn.pane == hosts::native(p.pane))
			}));
			assert_eq!(app.session.pane(p.pane).unwrap().instance, 1, "before any snapshot");
		} else {
			app.session.pane_mut(p.pane).unwrap().instance = instance;
		}
		p.question(&mut app, "Выбор", ["Да", "Нет"]);
		let requests = || {
			sent
				.lock()
				.iter()
				.filter_map(|req| {
					let Request::Omp { id, json } = req else {
						return None;
					};
					let OmpRequest::Prompt(msg) = serde_json::from_str(json).unwrap() else {
						return None;
					};
					Some((*id, msg))
				})
				.collect::<Vec<_>>()
		};
		let reply = |id, value| {
			client.replay(wire::Reply::Omp {
				id,
				json: serde_json::to_string(&OmpReply::Prompt(value)).unwrap(),
			})
		};
		let mut q = Queue::default();
		q.refresh(&mut app, 0);
		let observed = requests();
		let [(watch, prompt::Request::Watch { pane, .. })] = observed.as_slice() else {
			panic!("watch")
		};
		assert_eq!(*pane, hosts::native(p.pane));
		let key = prompt::Key {
			run: 8,
			pane: *pane,
			instance,
			question: 10,
			conn: 0,
			watch: *watch,
		};
		reply(key.watch, Reply::Bound(key));
		q.open_index(&mut app, 0, 1);
		q.select_option(&mut app, 0, 1);
		assert_eq!(q.confirm_command(&mut app, 2, Some("answer-1")), (say(PENDING), true));
		assert_eq!(q.post.as_ref().unwrap().command.as_deref(), Some("answer-1"));
		assert_eq!(q.confirm_command(&mut app, 2, Some("other")), (say(PENDING), false));
		let messages = requests();
		let (ticket, prompt::Request::Answer { key: observed, answer, .. }) = &messages[1] else {
			panic!("answer")
		};
		assert_eq!((*observed, *answer), (key, crate::attention::Answer::Option(0)));
		assert!(q.take_receipt().is_none() && p.output().is_empty());
		assert_eq!(q.confirm(&mut app, 3), say(PENDING));
		assert_eq!(requests().len(), 2);
		if lost {
			q.refresh(&mut app, 6000);
			assert!(q.take_receipt().unwrap().contains(NO_RECEIPT));
			assert_eq!(q.take_command_result(), Some(("answer-1".into(), None)));
			reply(*ticket, Reply::Accepted);
			q.refresh(&mut app, 6001);
			assert!(q.take_receipt().is_none());
			assert_eq!(q.check_status(&mut app, 6002), say(PENDING));
			let lookup = requests();
			assert_eq!(lookup.len(), 3);
			assert_eq!(lookup[2].1, prompt::Request::Status { key, ticket: *ticket });
			reply(lookup[2].0, Reply::Accepted);
		} else {
			reply(*ticket, Reply::Accepted);
		}
		reply(key.watch, Reply::Closed);
		q.refresh(&mut app, if lost { 6003 } else { 4 });
		assert!(q.take_receipt().unwrap().contains(ACCEPTED));
		assert!(q.take_receipt().is_none());
		assert_eq!(q.take_command_result(), (!lost).then(|| ("answer-1".into(), Some(true))));
		assert_eq!(requests().iter().filter(|(_, req)| matches!(req, prompt::Request::Answer { .. })).count(), 1);
		assert_eq!(q.snapshot().lines, [ACCEPTED]);
		assert_eq!(q.snapshot().waiting, 0);
		assert!(!app.needs.model.answer(
			&mut app.session,
			Key::Waits(p.pane),
			crate::attention::Answer::Option(1),
			0.0
		));
		assert!(p.output().is_empty());
	}
}

#[test]
fn a_local_button_does_not_follow_an_identical_replacement_without_an_inbox_change() {
	use crate::{session::Alert, view::notices};

	let (mut app, programs) = fixture(&["Лира", "Север"]);
	let p = &programs[0];
	notices::mount(&mut app);
	notices::phase(&mut app, stencil_system::AppPhase::Background);
	p.feed(&mut app, b"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"screen\"}\x1b\\");
	let ask = json!(["add", "approve", "s1", null, {
		"id": "approve", "k": "text", "p": {"status":"ask", "text":"Allow edit?"}
	}]);
	let frame = |app: &mut Tern, seq, ops| {
		let body = json!({"sf":"s1", "s":seq, "ops":ops});
		p.feed(app, format!("\x1b_tsp;f;{body}\x1b\\").as_bytes());
		p.sent.0.lock().clear();
	};
	frame(&mut app, 1, json!([ask]));
	let post = |app: &mut Tern| {
		app.session
			.record(p.pane, Alert::Waiting, String::from("Allow edit?"));
		notices::sync(app);
		app.notices.approval_id(p.pane).unwrap().to_owned()
	};
	let old = post(&mut app);
	frame(&mut app, 2, json!([["del", "approve"], ask]));
	assert!(notices::clicked(&mut app, &old, Some("allow-once")));
	assert!(notices::take_raise(&mut app));
	assert!(!p.output().contains("\"act\":\"allow\""));
	app.stage.reclaim_terms(&mut app.session);
	let current = post(&mut app);
	assert_ne!(old, current);
	assert!(notices::clicked(&mut app, &current, Some("allow-session")));
	assert!(notices::take_raise(&mut app), "the tool never offered session scope");
	assert!(!p.output().contains("\"act\":\"allow\""));
	assert!(notices::clicked(&mut app, &current, Some("deny")));
	assert!(!notices::take_raise(&mut app));
	assert_eq!(p.output().matches("\"act\":\"deny\"").count(), 1);
	assert!(notices::clicked(&mut app, &current, Some("deny")));
	assert!(notices::take_raise(&mut app));
	assert_eq!(p.output().matches("\"act\":\"deny\"").count(), 1);
}

#[cfg(desktop)]
#[test]
fn a_native_action_spends_only_its_own_remote_watch_and_waits_for_the_receipt() {
	use crate::{
		attention::Answer,
		daemon::{
			client::{self, Welcome},
			identity::Identity,
			omp::{OmpReply, OmpRequest},
			wire::{self, Request},
		},
		needs::{Answered, Outcome},
		session::Alert,
		view::notices,
	};

	let (client, sent) = client::recording(wire::LENS_LEVEL, None);
	let mut session = Session::new(Settings::default(), std::env::temp_dir(), true);
	let home = session.space;
	let host = session
		.attach_client("me@box", client.clone(), Welcome {
			ids:      1 << 20,
			layout:   None,
			identity: Identity::local(),
			conn:     0,
			build:    None,
			version:  wire::LENS_LEVEL,
			plugins:  None,
			window:   Some(String::new()),
		})
		.unwrap();
	let (mut app, programs) = programs(session, &["Север"]);
	let p = &programs[0];
	let pane = p.pane;
	assert_eq!(hosts::host_of(pane), host);
	assert_ne!(pane, hosts::native(pane));
	app.session.switch_space(home);
	notices::mount(&mut app);
	notices::phase(&mut app, stencil_system::AppPhase::Background);
	p.feed(
		&mut app,
		concat!(
			"\x1b_tsp;o;{\"id\":\"s1\",\"mode\":\"screen\"}\x1b\\",
			"\x1b_tsp;f;{\"sf\":\"s1\",\"s\":1,\"ops\":[[\"add\",\"n1\",\"s1\",null,",
			"{\"id\":\"n1\",\"k\":\"text\",\"p\":{\"text\":\"Allow \
			 edit?\",\"status\":\"ask\",\"confirm\":\"scopes\"}}]]}\x1b\\",
		)
		.as_bytes(),
	);
	p.feed(&mut app, WAITING);
	p.sent.0.lock().clear();
	let requests = || {
		sent
			.lock()
			.iter()
			.filter_map(|req| {
				let Request::Omp { id, json } = req else {
					return None;
				};
				let OmpRequest::Prompt(msg) = serde_json::from_str(json).unwrap() else {
					return None;
				};
				Some((*id, msg))
			})
			.collect::<Vec<_>>()
	};
	let reply = |id, value| {
		client.replay(wire::Reply::Omp {
			id,
			json: serde_json::to_string(&OmpReply::Prompt(value)).unwrap(),
		})
	};
	let sync = |app: &mut Tern| {
		app.stage.reclaim_terms(&mut app.session);
		app.needs.model.sync(&app.session, app.ui.now);
		notices::sync(app);
	};
	let post = |app: &mut Tern, question| {
		app.session
			.record(pane, Alert::Waiting, "Allow edit?".into());
		sync(app);
		let id = app.notices.approval_id(pane).unwrap().to_owned();
		let (watch, prompt::Request::Watch { pane: native, .. }) = requests().pop().unwrap() else {
			panic!("watch")
		};
		assert_eq!(native, hosts::native(pane));
		let key = prompt::Key {
			run: 8,
			pane: native,
			instance: app.session.pane(pane).unwrap().instance,
			question,
			conn: 0,
			watch,
		};
		assert_eq!(app.needs.model.question(pane), None);
		reply(watch, Reply::Bound(key));
		sync(app);
		assert_eq!(app.needs.model.question(pane), Some(key));
		assert_eq!(app.notices.approval_id(pane), Some(id.as_str()));
		(id, key)
	};
	let (old, first) = post(&mut app, 1);
	reply(first.watch, Reply::Closed);
	let (current, second) = post(&mut app, 2);
	assert_ne!(old, current, "a cached PendingIntent cannot become the next approval");
	for stale in [old, format!("pane:{pane}")] {
		assert!(notices::clicked(&mut app, &stale, Some("allow-once")));
		assert!(notices::take_raise(&mut app));
		app.session.switch_space(home);
	}
	assert_eq!(requests().len(), 2);
	assert!(notices::clicked(&mut app, &current, Some("allow-session")));
	assert!(!notices::take_raise(&mut app));
	let (ticket, prompt::Request::Answer { key, answer, .. }) = requests().pop().unwrap() else {
		panic!("answer")
	};
	assert_eq!((key, answer), (second, Answer::Session));
	assert_ne!(ticket, key.watch);
	let state = |app: &Tern| app.needs.model.item(Key::Waits(pane)).unwrap().answered;
	assert_eq!(state(&app), Some(Answered::Gone), "not yet accepted");
	assert!(notices::clicked(&mut app, &current, Some("deny")));
	assert!(notices::take_raise(&mut app));
	reply(second.watch, Reply::Closed);
	reply(ticket, Reply::Accepted);
	sync(&mut app);
	assert!(matches!(state(&app), Some(Answered::Says(Outcome::AllowedSession, _))));
	assert!(
		!app.needs.model.sync(&app.session, app.ui.now),
		"a settled receipt must not keep rendering"
	);
	assert_eq!(requests().len(), 3, "no second submission or automatic re-watch");
	assert!(p.output().is_empty(), "no fallback to raw terminal events");
}

#[test]
fn a_desktop_answer_leaves_a_hole_until_a_new_list_is_requested() {
	let (mut app, programs) = fixture(&["Север", "Восток"]);
	for p in &programs {
		p.question(&mut app, "Выбор", ["Да", "Нет"]);
	}
	let mut q = Queue::default();
	q.list(&mut app, 0);
	let key = Key::Waits(programs[0].pane);
	assert!(app.needs.model.answer(
		&mut app.session,
		key,
		crate::attention::Answer::Option(1),
		app.ui.now
	));
	let posted = programs[0].output();
	assert_eq!(q.open_index(&mut app, 0, 1), say(STALE));
	assert_eq!(programs[0].output(), posted);
	assert!(programs[1].output().is_empty());
	q.list(&mut app, 3);
	q.open_index(&mut app, 0, 4);
	assert!(q.snapshot().target.contains("Восток"));
}

#[test]
fn review_pages_keep_the_exact_choice_and_utf8_text() {
	let (mut app, programs) = fixture(&["Лира"]);
	let label = format!("{}\nВторая часть", "я".repeat(WIDTH));
	programs[0].question(&mut app, "Выбор", ["Да", &label]);
	let mut q = Queue::default();
	q.open_index(&mut app, 0, 0);
	q.select_option(&mut app, 1, 0);
	assert_eq!(q.current().pages, 2);
	assert_eq!(q.current().lines[1], "я".repeat(WIDTH));
	q.step(&mut app, true, 1);
	assert_eq!(q.current().lines[1], "Вторая часть");
	assert_eq!(q.current().selected, Some(1));
	assert!(q.current().review && programs[0].output().is_empty());
	q.confirm(&mut app, 2);
	assert!(programs[0].output().contains("choice.blue"));
}

#[test]
fn lens_rows_bind_absolute_page_positions_and_question_identity() {
	let (mut app, programs) = fixture(&["One", "Two", "Three", "Four", "Five"]);
	for (i, program) in programs.iter().enumerate() {
		program.question(&mut app, &format!("Question {i}"), ["A", "B"]);
	}
	let mut q = Queue::default();
	q.list(&mut app, 0);
	for _ in 0..4 { q.step(&mut app, true, 0); }
	let (pos, target) = q.current().row(0).unwrap();
	assert_eq!(pos, 4);
	assert_eq!(target, format!("question:{}", q.shown[4].serial));
	q.open_index(&mut app, pos, 0);
	let question = q.current().question.unwrap();
	assert_eq!(question, q.shown[4].serial);
	let mut page = q.current().clone();
	page.page = 2;
	page.rows = vec![4, 5];
	assert_eq!(page.row(1), Some((5, format!("option:{question}:5"))));
	assert!(page.row(2).is_none());
	page.review = true;
	assert!(page.row(0).is_none());
}

#[test]
fn expired_ordinal_history_requires_an_explicit_fresh_list() {
	let (mut app, programs) = fixture(&["Лира"]);
	let p = &programs[0];
	p.question(&mut app, "Выбор", ["Да", "Нет"]);
	let mut q = Queue::default();
	for now in 0..=(MAX_HOLES + 2) {
		app.session.pane_mut(p.pane).unwrap().instance += 1;
		q.refresh(&mut app, now as u64);
	}
	assert!(q.shown.is_empty());
	q.open_index(&mut app, 0, 100);
	assert!(q.current().list && p.output().is_empty());
	q.list(&mut app, 101);
	q.open_index(&mut app, 0, 102);
	assert_eq!(q.current().choices, 2);
}

#[test]
fn gestures_are_a_draft_until_separately_confirmed() {
	let (mut app, programs) = fixture(&["Тест"]);
	let p = &programs[0];
	p.question(&mut app, "Выбор", ["Первое", "Второе"]);
	let mut q = Queue::default();
	q.open_selected(&mut app, 0);
	assert!(p.output().is_empty());
	q.step(&mut app, true, 0);
	assert!(p.output().is_empty());
	q.confirm(&mut app, 0);
	assert!(p.output().is_empty());
	q.open_selected(&mut app, 0);
	assert!(p.output().is_empty());
	q.open_selected(&mut app, 0);
	assert!(p.output().is_empty());
	assert_eq!(q.snapshot().selected, Some(1));
	q.confirm(&mut app, 1);
	assert!(p.output().contains("choice.blue"));
	let sent = p.output();
	q.confirm(&mut app, 2);
	assert_eq!(p.output(), sent);
}

#[test]
fn typed_queue_actions_stage_review_and_confirm_safely() {
	let (mut app, programs) = fixture(&["Тест"]);
	let p = &programs[0];
	p.question(&mut app, "Выбор", ["Первое", "Второе"]);
	let mut q = Queue::default();
	q.list(&mut app, 0);
	assert!(q.current().list && q.current().waiting == 1);
	q.open_index(&mut app, 0, 1);
	assert!(!q.current().list && q.current().choices == 2 && !q.current().review);
	q.step(&mut app, true, 2);
	assert_eq!(q.snapshot().selected, Some(1));
	assert!(p.output().is_empty());
	q.open_selected(&mut app, 3);
	assert!(q.current().review && p.output().is_empty());
	q.back(&mut app, 4);
	assert!(!q.current().review && p.output().is_empty());
	q.select_option(&mut app, 1, 5);
	assert!(q.current().review && p.output().is_empty());
	q.confirm(&mut app, 6);
	assert!(p.output().contains("choice.blue"));
	let sent = p.output();
	q.confirm(&mut app, 7);
	assert_eq!(p.output(), sent);
}

#[test]
fn stale_panel_or_edited_question_cannot_consume_a_draft() {
	for replace in [false, true] {
		let (mut app, programs) = fixture(&["Север"]);
		let p = &programs[0];
		p.question(&mut app, "Выбор", ["Да", "Нет"]);
		let mut q = Queue::default();
		q.open_index(&mut app, 0, 0);
		q.select_option(&mut app, 1, 0);
		if replace {
			app.session.pane_mut(p.pane).unwrap().instance += 1;
		} else {
			let frame = json!({"sf":"s1", "s":2, "ops":[["set", "ask.q", {"md":"Другой выбор"}]]});
			p.feed(&mut app, format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
		}
		assert_eq!(q.confirm(&mut app, 1), say(STALE));
		assert!(!q.current().review);
		assert!(p.output().is_empty());
	}
}

#[test]
fn unstructured_waits_never_receive_input() {
	let (mut app, programs) = fixture(&["Север"]);
	let p = &programs[0];
	p.feed(&mut app, WAITING);
	let mut q = Queue::default();
	q.refresh(&mut app, 1);
	let original = q.snapshot();
	assert!(original.alert.is_some());
	q.refresh(&mut app, 2);
	assert_eq!(q.snapshot(), original);
	q.open_index(&mut app, 0, 4);
	q.open_selected(&mut app, 4);
	q.confirm(&mut app, 4);
	assert!(p.output().is_empty());
	assert_eq!(q.snapshot().waiting, 1);
}

#[test]
fn alert_tracks_only_the_remaining_audible_questions() {
	let (mut app, programs) = fixture(&["Север", "Юг"]);
	for p in &programs {
		p.feed(&mut app, WAITING);
	}
	let mut q = Queue::default();
	q.refresh(&mut app, 0);
	let all = q.snapshot().alert.unwrap();
	programs[0].feed(&mut app, WORKING);
	q.refresh(&mut app, 2);
	let last = q.snapshot().alert.unwrap();
	assert_ne!(all, last);
	programs[1].feed(&mut app, WORKING);
	q.refresh(&mut app, 3);
	assert!(q.current().alert.is_none());
}

#[cfg(desktop)]
#[test]
fn confirm_command_handles_fast_accepted_reply_before_internal_refresh() {
	use crate::daemon::{
		client::{self, Welcome},
		identity::Identity,
		omp::{OmpReply, OmpRequest},
		wire::{self, Request},
	};

	let (client, sent) = client::recording_with_reply(wire::LENS_LEVEL, None, |client, request| {
		let Request::Omp { id, json } = request else { return };
		if let Ok(OmpRequest::Prompt(prompt::Request::Answer { .. })) = serde_json::from_str(json) {
			client.replay(wire::Reply::Omp {
				id:   *id,
				json: serde_json::to_string(&OmpReply::Prompt(Reply::Accepted)).unwrap(),
			});
		}
	});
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
	let (mut app, list) = programs(session, &["Север"]);
	let p = &list[0];
	p.question(&mut app, "Выбор", ["Да", "Нет"]);

	let mut q = Queue::default();
	q.refresh(&mut app, 0);
	let watch = sent
		.lock()
		.iter()
		.find_map(|req| {
			let Request::Omp { id, json } = req else { return None };
			match serde_json::from_str(json).ok()? {
				OmpRequest::Prompt(prompt::Request::Watch { pane, .. }) => Some((*id, pane)),
				_ => None,
			}
		})
		.expect("watch");
	let key = prompt::Key {
		run:      8,
		pane:     watch.1,
		instance: app.session.pane(p.pane).unwrap().instance,
		question: 10,
		conn:     0,
		watch:    watch.0,
	};
	client.replay(wire::Reply::Omp {
		id:   key.watch,
		json: serde_json::to_string(&OmpReply::Prompt(Reply::Bound(key))).unwrap(),
	});
	q.open_index(&mut app, 0, 1);
	q.select_option(&mut app, 0, 1);

	// The host synchronously injected `Reply::Accepted` BEFORE `confirm_command`'s
	// internal `refresh()`. `submitted` MUST still be `true` and the command result
	// MUST be recorded as `Some(true)` without losing the receipt!
	assert_eq!(q.confirm_command(&mut app, 2, Some("fast-cmd")), (say(PENDING), true));
	assert!(!q.has_pending_post(), "fast reply settled during confirm_command's refresh");
	assert_eq!(q.take_command_result(), Some(("fast-cmd".into(), Some(true))));
	assert!(q.take_receipt().unwrap().contains(ACCEPTED));
	assert_eq!(q.snapshot().lines, [ACCEPTED]);
	// Retrying after settlement must not submit a second Answer.
	assert_eq!(q.confirm_command(&mut app, 3, Some("retry-cmd")), (say(ACCEPTED), false));
	let answers = sent
		.lock()
		.iter()
		.filter(|req| {
			matches!(req, Request::Omp { json, .. }
				if matches!(serde_json::from_str(json), Ok(OmpRequest::Prompt(prompt::Request::Answer { .. }))))
		})
		.count();
	assert_eq!(answers, 1);
}
