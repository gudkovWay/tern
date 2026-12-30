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

struct Program {
	pane: u64,
	feed: Inbox,
	sent: Sent,
}

const WAITING: &[u8] = b"\x1b]7501;state=blocked:kind=question:app=omp:msg=V2hpY2ggb25lPw==\x07";
const WORKING: &[u8] = b"\x1b]7501;state=working:app=omp\x07";

fn fixture(names: &[&str]) -> (Tern, Vec<Program>) {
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

	fn question(&self, app: &mut Tern, text: &str, options: [&str; 2]) {
		let hello = json!({"q":"hello", "v":[1], "app":"omp", "features":[]});
		let open = json!({"id":"s1", "mode":"inline", "role":"omp.session"});
		let frame = json!({"sf":"s1", "s":1, "ops":[["add", "layer", "s1", null,
			{"id":"layer", "k":"col", "c":[
				{"id":"ask", "k":"overlay", "p":{"role":"omp.overlay.ask"}, "c":[
					{"id":"ask.q", "k":"md", "p":{"role":"omp.ask.question", "md":text}},
					{"id":"ask.opts", "k":"list", "p":{"role":"omp.ask.options"}, "c":[
						{"id":"choice.red", "k":"item", "p":{"role":"omp.ask.option", "spans":[{"t":options[0]}]}},
						{"id":"choice.blue", "k":"item", "p":{"role":"omp.ask.option", "spans":[{"t":options[1]}]}}
					]},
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

	fn output(&self) -> String {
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
	queue.act(&mut app, "Расскажи про первый вопрос", 1);
	let question = queue.current();
	assert_eq!(question.choices, 3, "Other is not a radio answer");
	assert!(question.lines[1].contains("Park in a bounded replay buffer"));
	let Effect::Ask { context, .. } = queue.act(&mut app, "На что это повлияет?", 2)
	else {
		panic!("expected an explanation");
	};
	for detail in ["Simplest;", "Keep up to 8 frames", "Apply backpressure"] {
		assert!(context.contains(detail), "{context}");
	}
	queue.act(&mut app, "весь ответ", 3);
	let Mode::Read { message, .. } = &queue.position.mode else {
		panic!("the docked question has a readable original");
	};
	assert!(
		message
			.text
			.contains("Block the connection — Apply backpressure")
	);
	assert!(!message.text.contains("Session::recv"));
	queue.act(&mut app, "к вариантам", 4);
	queue.act(&mut app, "выбери второй вариант", 5);
	assert!(queue.current().review && p.output().is_empty());
	queue.act(&mut app, "подтвердить", 6);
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
	queue.act(&mut app, "подтвердить", 7);
	assert_eq!(p.output(), sent);
}

#[test]
fn voice_addresses_the_displayed_question_not_the_active_tab() {
	let (mut app, programs) = fixture(&["Лира", "Вектор", "Комета"]);
	programs[0].question(&mut app, "Что показывать?", ["Оба режима", "Только ошибки"]);
	programs[2].question(&mut app, "Запустить?", ["Нет", "Да"]);
	let focus = app.session.focus_id();
	let mut q = Queue::default();
	q.act(&mut app, "Кто меня ждёт?", 0);
	let list = q.snapshot();
	assert_eq!(list.waiting, 2);
	assert!(list.lines[0].contains("A1") && list.lines[1].contains("A3"));
	q.act(&mut app, "Расскажи про первый вопрос.", 1);
	assert_eq!(q.snapshot().choices, 2);
	let Effect::Ask { pane, context, .. } = q.act(&mut app, "А на что это повлияет?", 2)
	else {
		panic!("Carly should explain")
	};
	assert_eq!(pane, Some(programs[0].pane));
	assert!(context.contains("Что показывать?") && context.contains("Только ошибки"));
	assert!(programs[0].output().is_empty());
	assert_eq!(q.act(&mut app, "Лире оба режима.", 3), say(NO_RECEIPT));
	let sent = programs[0].output();
	assert!(sent.contains("choice.red") && sent.contains("ask.actions.submit"), "{sent}");
	assert_eq!(q.act(&mut app, "Лире оба режима.", 4), say(NO_RECEIPT));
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
		q.act(&mut app, "вопрос 1", 1);
		assert_eq!(q.act(&mut app, "да", 2), say(PENDING));
		let messages = requests();
		let (ticket, prompt::Request::Answer { key: observed, answer, .. }) = &messages[1] else {
			panic!("answer")
		};
		assert_eq!((*observed, *answer), (key, crate::attention::Answer::Option(0)));
		assert!(q.take_receipt().is_none() && p.output().is_empty());
		assert_eq!(q.act(&mut app, "да", 3), say(PENDING));
		assert_eq!(requests().len(), 2);
		if lost {
			q.refresh(&mut app, 6000);
			assert!(q.take_receipt().unwrap().contains(NO_RECEIPT));
			reply(*ticket, Reply::Accepted);
			q.refresh(&mut app, 6001);
			assert!(q.take_receipt().is_none());
			assert_eq!(q.act(&mut app, "статус ответа", 6002), say(PENDING));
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
	q.act(&mut app, "очередь", 0);
	let key = Key::Waits(programs[0].pane);
	assert!(app.needs.model.answer(
		&mut app.session,
		key,
		crate::attention::Answer::Option(1),
		app.ui.now
	));
	let posted = programs[0].output();
	assert_eq!(q.act(&mut app, "Расскажи про первый вопрос", 1), say(STALE));
	assert_eq!(q.act(&mut app, "Северу да", 2), say(STALE));
	assert_eq!(programs[0].output(), posted);
	assert!(programs[1].output().is_empty());
	q.act(&mut app, "очередь", 3);
	q.act(&mut app, "вопрос 1", 4);
	assert!(q.snapshot().target.contains("Восток"));
}

#[test]
fn voice_navigation_and_selection_are_local_until_confirmation() {
	let (mut app, programs) = fixture(&["Лира", "Юг"]);
	let p = &programs[0];
	let question = format!("{} А если отменить, сохранится черновик?", "Контекст. ".repeat(18));
	p.question(&mut app, &question, ["Сохранить", "Удалить"]);
	let mut q = Queue::default();
	q.refresh(&mut app, 0);
	assert!(q.current().list && !q.current().review);
	let Effect::Say(brief) = q.act(&mut app, "Расскажи про первый вопрос.", 1)
	else {
		panic!()
	};
	assert!(brief.contains(&question));
	assert!(!q.current().list && !q.current().review);
	let Effect::Ask { context, pane, .. } =
		q.act(&mut app, "Так, а коротко на что это повлияет?", 2)
	else {
		panic!()
	};
	assert_eq!(pane, Some(p.pane));
	assert!(context.contains("Read only") && context.contains(&question));
	for command in ["вниз", "вверх", "закладка", "что изменилось", "к закладке", "подтвердить"]
	{
		assert!(!matches!(q.act(&mut app, command, 3), Effect::Ask { .. }));
		assert!(!q.current().review);
		assert!(p.output().is_empty());
	}
	for command in
		["выбери второй вариант", "выбрать вариант 2", "вариант два", "второй вариант", "Удалить"]
	{
		assert!(matches!(q.act(&mut app, command, 4), Effect::Say(_)));
		assert!(q.current().review && !q.current().list);
		assert_eq!(q.current().selected, Some(1));
		assert!(p.output().is_empty());
	}
	q.act(&mut app, "назад", 5);
	q.act(&mut app, "подтвердить", 6);
	assert!(!q.current().review && p.output().is_empty());
	q.act(&mut app, "Карли, выбери второй вариант!", 7);
	assert_eq!(q.act(&mut app, "подтвердить", 8), say(NO_RECEIPT));
	assert!(!q.current().review && !q.current().list);
	assert!(p.output().contains("choice.blue") && programs[1].output().is_empty());
}

#[test]
fn a_delayed_spoken_confirmation_cannot_follow_a_new_selection_or_return_to_the_old_page() {
	let (mut app, programs) = fixture(&["Лира"]);
	let p = &programs[0];
	p.question(&mut app, "Выбор", ["Первый", "Второй"]);
	let mut q = Queue::default();
	for cmd in ["вопрос 1", "выбери первый вариант"] {
		q.act(&mut app, cmd, 0);
	}
	assert!(q.current().review);
	let captured = q.current().revision;
	q.act(&mut app, "выбери второй вариант", 1);
	assert_eq!(q.current().selected, Some(1));
	let stale = say("Выбор изменился. Фраза не отправлена.");
	assert_eq!(q.act_at(&mut app, "подтверждаю", 2, Some(captured)), stale);
	q.act(&mut app, "выбери первый вариант", 3);
	assert_eq!(q.act_at(&mut app, "подтверждаю", 4, Some(captured)), stale);
	assert!(p.output().is_empty());
	let active = q.current().revision;
	q.act_at(&mut app, "подтверждаю", 5, Some(active));
	assert!(p.output().contains("choice.red"));
}

#[test]
fn review_pages_keep_the_exact_choice_and_utf8_text() {
	let (mut app, programs) = fixture(&["Лира"]);
	let label = format!("{}\nВторая часть", "я".repeat(WIDTH));
	programs[0].question(&mut app, "Выбор", ["Да", &label]);
	let mut q = Queue::default();
	for cmd in ["вопрос 1", "выбери второй вариант"] {
		q.act(&mut app, cmd, 0);
	}
	assert_eq!(q.current().pages, 2);
	assert_eq!(q.current().lines[1], "я".repeat(WIDTH));
	q.act(&mut app, "вниз", 1);
	assert_eq!(q.current().lines[1], "Вторая часть");
	assert_eq!(q.current().selected, Some(1));
	assert!(q.current().review && programs[0].output().is_empty());
	q.act(&mut app, "подтвердить", 2);
	assert!(programs[0].output().contains("choice.blue"));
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
	q.act(&mut app, "вопрос 1", 100);
	assert!(q.current().list && p.output().is_empty());
	q.act(&mut app, "обнови список", 101);
	q.act(&mut app, "вопрос 1", 102);
	assert_eq!(q.current().choices, 2);
}

#[test]
fn gestures_are_a_draft_until_separately_confirmed() {
	let (mut app, programs) = fixture(&["Тест"]);
	let p = &programs[0];
	p.question(&mut app, "Выбор", ["Первое", "Второе"]);
	let mut q = Queue::default();
	for command in ["открыть", "вниз", "подтвердить", "открыть", "открыть"]
	{
		q.act(&mut app, command, 0);
		assert!(p.output().is_empty());
	}
	assert_eq!(q.snapshot().selected, Some(1));
	q.act(&mut app, "подтвердить", 1);
	assert!(p.output().contains("choice.blue"));
	let sent = p.output();
	q.act(&mut app, "подтвердить", 2);
	assert_eq!(p.output(), sent);
}

#[test]
fn stale_panel_or_edited_question_cannot_consume_a_draft_or_bookmark() {
	for replace in [false, true] {
		let (mut app, programs) = fixture(&["Север"]);
		let p = &programs[0];
		p.question(&mut app, "Выбор", ["Да", "Нет"]);
		let mut q = Queue::default();
		for cmd in ["вопрос 1", "закладка", "выбрать вариант 2"] {
			q.act(&mut app, cmd, 0);
		}
		if replace {
			app.session.pane_mut(p.pane).unwrap().instance += 1;
		} else {
			let frame = json!({"sf":"s1", "s":2, "ops":[["set", "ask.q", {"md":"Другой выбор"}]]});
			p.feed(&mut app, format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
		}
		assert_eq!(q.act(&mut app, "подтвердить", 1), say(STALE));
		assert!(!q.current().review);
		assert_eq!(q.act(&mut app, "к закладке", 2), say(STALE));
		assert!(p.output().is_empty());
	}
}

#[test]
fn quote_and_carly_context_keep_the_original_byte_position() {
	let (mut app, programs) = fixture(&["Север"]);
	let text = format!("{}\nЗдесь описан обрыв.\nИ ещё строка.", "строка\n".repeat(7));
	programs[0].question(&mut app, &text, ["Да", "Нет"]);
	let mut q = Queue::default();
	for cmd in ["вопрос 1", "весь ответ", "вниз"] {
		q.act(&mut app, cmd, 0);
	}
	let page = q.snapshot();
	assert_eq!(page.page, 2);
	q.act(&mut app, "Только где она пишет про обрыв", 1);
	assert!(q.snapshot().lines[0].contains("Здесь описан обрыв."));
	q.act(&mut app, "покажи в контексте", 2);
	assert_eq!(q.snapshot().page, 3);
	let Effect::Ask { context, .. } = q.act(&mut app, "Объясни этот абзац проще", 3)
	else {
		panic!()
	};
	assert!(context.contains("Здесь описан обрыв."));
	q.act(&mut app, "назад", 4);
	q.act(&mut app, "назад", 5);
	assert_eq!(q.snapshot().lines, page.lines);
	assert_eq!(q.snapshot().page, page.page);
	assert!(programs[0].output().is_empty());
}

#[test]
fn unstructured_waits_never_receive_input_and_snooze_is_not_an_answer() {
	let (mut app, programs) = fixture(&["Север"]);
	let p = &programs[0];
	p.feed(&mut app, WAITING);
	let mut q = Queue::default();
	q.refresh(&mut app, 1);
	let original = q.snapshot();
	assert!(original.alert.is_some());
	q.refresh(&mut app, 2);
	assert_eq!(q.snapshot(), original);
	q.act(&mut app, "Отложи на десять минут", 3);
	assert_eq!(q.snapshot().alert, None);
	assert_eq!(q.snapshot().waiting, 1);
	q.refresh(&mut app, 3 + SNOOZE);
	assert!(q.snapshot().alert.is_some() && q.snapshot().alert != original.alert);
	for cmd in ["вопрос 1", "Северу да", "открыть", "подтвердить"] {
		q.act(&mut app, cmd, 4 + SNOOZE);
	}
	assert!(p.output().is_empty());
	assert_eq!(q.snapshot().waiting, 1);
}

#[test]
fn a_finished_or_failed_turn_reports_one_neutral_signal_only_when_enabled() {
	for (bytes, label) in [
		(b"\x1b]7501;state=done:app=omp\x07".as_slice(), "Результат готов"),
		(b"\x1b]7501;state=error:app=omp\x07".as_slice(), "Ошибка агента"),
	] {
		let (mut app, programs) = fixture(&["Скрытое имя"]);
		let p = &programs[0];
		let mut q = Queue::default();
		p.feed(&mut app, WORKING);
		q.refresh(&mut app, 1);
		p.feed(&mut app, bytes);
		q.refresh(&mut app, 2);
		assert!(q.current().signal.is_none());
		app.session.settings.agents.notify_turn_finished = true;
		p.feed(&mut app, WORKING);
		q.refresh(&mut app, 3);
		p.feed(&mut app, bytes);
		q.refresh(&mut app, 4);
		let cue = q.current().signal.clone().unwrap();
		assert_eq!(q.current().signal_label, Some(label));
		assert!(cue.starts_with("turn-") && !cue.contains("Скрытое"));
		q.refresh(&mut app, 5);
		assert_eq!(q.current().signal.as_deref(), Some(cue.as_str()));
		p.feed(&mut app, WORKING);
		q.refresh(&mut app, 6);
		assert!(q.current().signal.is_none());
	}
}

#[test]
fn alert_tracks_only_the_remaining_audible_questions_and_manual_resume() {
	let (mut app, programs) = fixture(&["Север", "Юг", "Запад"]);
	for p in &programs {
		p.feed(&mut app, WAITING);
	}
	let mut q = Queue::default();
	q.refresh(&mut app, 0);
	let all = q.snapshot().alert.unwrap();
	let first = q.current().signal.clone().unwrap();
	q.act(&mut app, "отложить", 1);
	let two = q.snapshot().alert.unwrap();
	assert_ne!(all, two);
	programs[1].feed(&mut app, WORKING);
	q.refresh(&mut app, 2);
	let last = q.snapshot().alert.unwrap();
	assert_ne!(two, last);
	assert_eq!(
		q.current().signal.as_deref(),
		Some(first.as_str()),
		"closing a row is not a new interruption"
	);
	q.refresh(&mut app, 3);
	assert_eq!(q.current().alert.as_ref(), Some(&last));
	q.act(&mut app, "отложить все", 4);
	assert!(q.current().alert.is_none());
	q.act(&mut app, "я вернулся", 5);
	let resumed = q.snapshot().alert.unwrap();
	assert_ne!(last, resumed);
	programs[2].feed(&mut app, WORKING);
	q.refresh(&mut app, 6);
	assert_eq!(q.current().waiting, 1);
	assert!(q.current().alert.is_none());
	q.refresh(&mut app, SNOOZE + 1);
	assert!(q.current().alert.is_some());
}

#[test]
fn quiet_period_coalesces_changed_waits_and_summary_has_a_checkpoint() {
	let (mut app, programs) = fixture(&["Север", "Юг"]);
	let mut q = Queue::default();
	q.act(&mut app, "Вернусь после подхода", 0);
	for p in &programs {
		p.feed(&mut app, WAITING);
	}
	q.refresh(&mut app, 1);
	assert_eq!(q.snapshot().alert, None);
	programs[0].feed(&mut app, WORKING);
	q.refresh(&mut app, SNOOZE);
	assert_eq!(q.snapshot().waiting, 1);
	let key = q.snapshot().alert.unwrap();
	q.refresh(&mut app, SNOOZE + 1);
	assert_eq!(q.snapshot().alert.as_deref(), Some(key.as_str()));
	let Effect::Say(summary) = q.act(&mut app, "Что изменилось с прошлого раза?", SNOOZE + 2)
	else {
		panic!()
	};
	assert!(summary.contains("Север") && summary.contains("Юг"));
	assert_eq!(q.act(&mut app, "Что изменилось?", SNOOZE + 3), say("Новых событий нет."));
}

#[test]
fn ambiguous_names_and_options_require_disambiguation_but_wire_ids_work() {
	let (mut app, programs) = fixture(&["Север", "Север"]);
	for p in &programs {
		p.question(&mut app, "Выбор", ["Да", "Да"]);
	}
	let mut q = Queue::default();
	q.act(&mut app, "Северу да", 0);
	q.act(&mut app, "A1 да", 1);
	assert!(programs.iter().all(|p| p.output().is_empty()));
	q.act(&mut app, "А1 choice.blue", 2);
	assert!(programs[0].output().contains("choice.blue"));
	assert!(programs[1].output().is_empty());
}

#[test]
fn switching_the_voice_target_does_not_move_desktop_focus() {
	let (mut app, programs) = fixture(&["Вектор", "Юг"]);
	let mut q = Queue::default();
	let focus = app.session.focus_id();
	for cmd in ["А что у Вектора?", "Скажи ему проверить правки"]
	{
		let Effect::Ask { pane, text, .. } = q.act(&mut app, cmd, 0) else {
			panic!()
		};
		assert_eq!(pane, Some(programs[0].pane));
		assert_eq!(text, cmd);
	}
	assert_eq!(app.session.focus_id(), focus);
	assert!(programs.iter().all(|p| p.output().is_empty()));
}
