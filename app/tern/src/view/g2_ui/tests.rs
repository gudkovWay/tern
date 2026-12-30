use super::*;
use crate::{session::Session, settings::Settings, view::attention};

fn application() -> Tern {
	let settings =
		Settings { widgets: vec![crate::widgets::Placed::new("clock")], ..Settings::default() };
	let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	app.render();
	app
}

fn tap(app: &mut Tern, selector: &str) {
	let nodes = app.ui.query_all(selector).expect("selector");
	assert_eq!(nodes.len(), 1, "{selector}");
	assert!(app.ui.click(nodes[0]), "{selector} handles activation");
	app.drain_deferred();
}

#[test]
fn bar_opens_a_single_card_and_background_updates_leave_focus_alone() {
	let mut app = application();
	let before = app.ui.focused();
	sync(&mut app);
	assert_eq!(app.ui.focused(), before);
	tap(&mut app, "#widgetbar .g2-badge");
	let root = app.g2_ui.popup.expect("settings").root;
	assert_eq!(app.ui.query_all(".g2-pop .g2-switch").unwrap().len(), 5);
	assert!(app.ui.query_all(".g2-pair").unwrap().is_empty());
	let offline = app.ui.query_all(".g2-switch").unwrap()[0];
	assert!(app.ui.attr(offline, "disabled").is_some());
	app.g2.model.online = true;
	sync(&mut app);
	let switch = app.ui.query_all(".g2-switch").unwrap()[0];
	app.ui.focus(switch);
	sync(&mut app);
	assert_eq!(app.ui.focused(), Some(switch));
	tap(&mut app, "#widgetbar .g2-line");
	assert_eq!(app.g2_ui.popup.expect("same card").root, root);
	assert!(!app.g2_ui.settings);
	tap(&mut app, ".g2-close");
	assert!(app.g2_ui.popup.is_none());
}

#[test]
fn desktop_voice_outside_the_popup_updates_the_bar_and_includes_the_first_turn() {
	use crate::view::carly::world::{Phase, Script};
	let mut app = application();
	Script::Voice(Phase::Listening, Some(0.24))
		.run(&mut app)
		.unwrap();
	assert!(app.g2.model.live);
	assert_eq!(app.g2.model.level, 24);
	assert_eq!(app.ui.query_all("#widgetbar .g2-end").unwrap().len(), 1);
	Script::Heard("Кто ждёт?".into()).run(&mut app).unwrap();
	Script::Voice(Phase::Speaking, Some(0.35))
		.run(&mut app)
		.unwrap();
	Script::Said("Астра ждёт.".into()).run(&mut app).unwrap();
	tap(&mut app, "#widgetbar .g2-line");
	let popup = app.g2_ui.popup.unwrap().root;
	assert!(app.ui.text_content(popup).contains("Кто ждёт?"));
	assert!(app.ui.text_content(popup).contains("Астра ждёт."));
	Script::VoiceOff.run(&mut app).unwrap();
	assert!(!app.g2.model.live);
	assert!(app.ui.query_all("#widgetbar .g2-end").unwrap().is_empty());
	assert!(!app.ui.text_content(popup).contains("Астра ждёт."));
}

#[test]
fn attention_opens_call_and_back_removes_the_pairing_page_before_the_sheet() {
	let mut app = application();
	app.ui.set_viewport(390.0, 844.0, 1.0);
	phone::Script::Phone(None)
		.run(&mut app)
		.expect("phone shell");
	app.render();
	attention::open(&mut app, false);
	tap(&mut app, ".g2-ring");
	assert!(app.g2_ui.entry.is_none());
	assert!(app.g2_ui.call.is_some());
	assert_eq!(phone_sheet::depth(&app), 1);
	tap(&mut app, ".g2-gear");
	let page = app.g2_ui.preferences.expect("settings page");
	assert_eq!(phone_sheet::depth(&app), 2);
	let (_, _, foot) = app.g2_ui.call.unwrap();
	assert!(app.ui.attr(foot, "hidden").is_some());
	app.g2.model.live = true;
	sync(&mut app);
	assert!(app.ui.attr(foot, "hidden").is_none());
	assert_eq!(app.ui.query_all(".ps-foot .g2-end").unwrap().len(), 1);
	app.g2.model.live = false;
	sync(&mut app);
	assert!(app.ui.attr(foot, "hidden").is_some());
	let m = Model { pin: "057604".into(), ..Model::default() };
	panel::settings(&mut app.ui, page, &m, true);
	assert!(app.ui.text_content(page).contains(&m.pin));
	assert!(phone_sheet::escape(&mut app));
	assert!(app.g2_ui.preferences.is_none());
	assert!(!app.ui.contains(page));
	assert!(app.g2_ui.call.is_some());
	assert!(app.ui.attr(foot, "hidden").is_none());
	assert_eq!(app.ui.query_all(".ps-foot .g2-start").unwrap().len(), 1);
	assert!(phone_sheet::escape(&mut app));
	assert!(app.g2_ui.call.is_none());
}

#[test]
fn taps_follow_the_displayed_page_and_select_without_confirming() {
	use std::{cell::Cell, rc::Rc};

	let mut doc = Document::new();
	let parent = doc.body();
	let seen = Rc::new(Cell::new(None));
	let actions = Rc::clone(&seen);
	doc.on_action(parent, move |_, click: &Click| {
		actions.set(Some(match click {
			Click::Question(n) => ("question", *n),
			Click::Option(n) => ("option", *n),
			_ => panic!("a row must never send an answer"),
		}));
		true
	});
	let mut m = Model {
		live: true,
		waiting: 6,
		list: true,
		title: "Ждут ответа: 6".into(),
		page: 2,
		pages: 2,
		lines: vec!["›A9 Астра".into(), " A3 Неон".into()],
		..Model::default()
	};
	panel::call(&mut doc, parent, &m, true);
	let row = doc.query_all(".g2-pick").unwrap()[1];
	assert!(doc.click(row));
	assert_eq!(seen.take(), Some(("question", 6)));
	m.title = "Куда отправить?".into();
	m.list = false;
	m.choices = 2;
	m.page = 1;
	m.pages = 1;
	m.lines = vec!["›1 · На телефон".into(), " 2 · На ПК".into()];
	panel::call(&mut doc, parent, &m, true);
	assert!(doc.click(row));
	assert_eq!(seen.take(), Some(("option", 2)));
	m.lines = vec!["Скопированный текст".into(), " 2 · На ПК".into()];
	panel::call(&mut doc, parent, &m, true);
	assert!(doc.query_all(".g2-pick").unwrap().is_empty());
}

#[test]
fn the_desktop_does_not_offer_to_start_a_connected_phones_microphone() {
	let mut doc = Document::new();
	let parent = doc.body();
	let mut m = Model { online: true, ..Model::default() };
	panel::desktop(&mut doc, parent, &m, false);
	assert!(doc.query_all(".g2-start").unwrap().is_empty());
	m.online = false;
	panel::desktop(&mut doc, parent, &m, false);
	assert_eq!(doc.query_all(".g2-start").unwrap().len(), 1);
}

#[test]
fn phone_shows_call_state_once_and_keeps_the_reader_without_waiting_agents() {
	let mut doc = Document::new();
	let root = doc.body();
	let mut m = Model {
		live: true,
		list: true,
		elapsed_sec: 80,
		status: "Слушаю".into(),
		title: "Carly  01:20".into(),
		lines: vec!["Слушаю".into()],
		..Model::default()
	};
	panel::call(&mut doc, root, &m, true);
	let text = doc.text_content(root);
	assert_eq!(text.matches("01:20").count(), 1);
	assert_eq!(text.matches("Слушаю").count(), 1);
	m.muted = true;
	m.status = "Микрофон выключен".into();
	m.lines = vec![m.status.clone()];
	panel::call(&mut doc, root, &m, true);
	assert_eq!(doc.text_content(root).matches("Микрофон выключен").count(), 1);
	m.list = false;
	m.title = "Заметка".into();
	m.lines = vec!["Сохранённый ответ".into()];
	panel::call(&mut doc, root, &m, true);
	assert!(doc.text_content(root).contains("Сохранённый ответ"));
}

#[test]
fn phone_shows_a_spoken_question_once_and_keeps_a_distinct_explanation() {
	let mut doc = Document::new();
	let root = doc.body();
	let mut m = Model {
		live: true,
		waiting: 1,
		choices: 2,
		page: 1,
		pages: 1,
		title: "Что сравнить?".into(),
		answer: "Что сравнить? · Оба режима · Только фон".into(),
		lines: vec!["›1 · Оба режима".into(), " 2 · Только фон".into()],
		..Model::default()
	};
	panel::call(&mut doc, root, &m, true);
	assert_eq!(doc.text_content(root).matches("Что сравнить?").count(), 1);
	assert_eq!(doc.text_content(root).matches("Только фон").count(), 1);
	assert_eq!(doc.query_all(".g2-pick").unwrap().len(), 2);
	m.answer = "Изменится только отчёт.".into();
	panel::call(&mut doc, root, &m, true);
	assert!(doc.text_content(root).contains(&m.answer));
}

#[test]
fn only_the_reader_offers_text_navigation_and_the_desktop_needs_a_mirror() {
	let mut doc = Document::new();
	let root = doc.body();
	let mut m = Model { live: true, list: true, online: true, ..Model::default() };
	panel::call(&mut doc, root, &m, true);
	let empty = doc.text_content(root);
	assert!(empty.contains("История") && !empty.contains("Цитата"));
	m.list = false;
	panel::call(&mut doc, root, &m, true);
	assert!(doc.text_content(root).contains("Весь текст"));

	// Phone sheet and desktop popup are separate retained component trees.
	let mut desktop = Document::new();
	let popup = desktop.body();
	m.mirror = true;
	assert!(Action::Command("история".into()).from_desktop(&m));
	panel::desktop(&mut desktop, popup, &m, false);
	assert!(desktop.text_content(popup).contains("История"));
	assert_eq!(desktop.query_all(".g2-nav").unwrap().len(), 1);
	m.mirror = false;
	panel::desktop(&mut desktop, popup, &m, false);
	assert!(desktop.query_all(".g2-nav").unwrap().is_empty());
	assert_eq!(desktop.query_all(".g2-end").unwrap().len(), 1);
	assert!(!Action::Command("история".into()).from_desktop(&m));
	assert!(doc.text_content(root).contains("Весь текст"));
}

#[test]
fn the_counter_credential_stays_off_the_desktop_and_out_of_the_control_protocol() {
	let mut doc = Document::new();
	let parent = doc.body();
	let mut m = Model { online: true, live: true, mirror: true, ..Model::default() };
	panel::settings(&mut doc, parent, &m, true);
	let token = doc.query_all(".g2-token").unwrap()[0];
	assert!(doc.attr(token, "disabled").is_some());
	m.lens = true;
	m.summary_enabled = true;
	panel::settings(&mut doc, parent, &m, true);
	assert!(doc.text_content(parent).contains("Отозвать токен"));
	assert!(!m.projection().summary_enabled);
	panel::settings(&mut doc, parent, &m, false);
	assert!(doc.query_all(".g2-token").unwrap().is_empty());
	for action in [Action::SummaryUrl, Action::SummaryKey(true), Action::SummaryKey(false)] {
		assert!(!action.from_desktop(&m));
		assert!(serde_json::to_string(&action).is_err());
	}
}
#[test]
fn active_mirror_is_opt_in_and_never_displays_a_pairing_code() {
	let mut doc = Document::new();
	let parent = doc.body();
	let mut m = Model {
		live: true,
		lens: true,
		wearing: true,
		sensitive: true,
		title: "Запрос".into(),
		lines: vec!["Закрытый документ".into()],
		pin: "014578".into(),
		status: "Код: 014578".into(),
		..Model::default()
	};
	panel::desktop(&mut doc, parent, &m, false);
	assert!(!doc.text_content(parent).contains("Закрытый документ"));
	assert!(!doc.text_content(parent).contains(&m.pin));
	m.mirror = true;
	panel::desktop(&mut doc, parent, &m, true);
	assert_eq!(doc.query_all(".g2-lens").unwrap().len(), 1);
	assert!(doc.text_content(parent).contains("Закрытый документ"));
	assert!(!doc.text_content(parent).contains(&m.pin));
	m.wearing = false;
	panel::desktop(&mut doc, parent, &m, true);
	assert!(doc.query_all(".g2-lens").unwrap().is_empty());
	assert!(!doc.text_content(parent).contains("Закрытый документ"));
}

#[test]
fn a_tick_preserves_mute_and_end_and_confirmation_requires_the_review_frame() {
	let mut doc = Document::new();
	let parent = doc.body();
	let mut m = Model { live: true, waiting: 2, elapsed_sec: 3599, ..Model::default() };
	panel::desktop(&mut doc, parent, &m, false);
	let mic = doc.query_all(".g2-mic").unwrap()[0];
	let end = doc.query_all(".g2-end").unwrap()[0];
	assert!(doc.text_content(parent).contains("59:59"));
	assert!(!doc.text_content(parent).contains("Подтвердить"));
	m.elapsed_sec = 3600;
	m.muted = true;
	m.lines = vec!["Выбрано · не отправлено".into(), "Вариант".into(), "Подтвердить?".into()];
	panel::desktop(&mut doc, parent, &m, false);
	assert!(
		doc.query_all(".g2-nav .g2-start").unwrap().is_empty(),
		"a copied quote is never a review"
	);
	m.review = true;
	panel::desktop(&mut doc, parent, &m, false);
	assert!(doc.text_content(parent).contains("1:00:00"));
	assert_eq!(doc.query_all(".g2-mic.off").unwrap(), vec![mic]);
	assert_eq!(doc.query_all(".g2-end").unwrap(), vec![end]);
	assert_eq!(doc.query_all(".g2-nav .g2-start").unwrap().len(), 1);
	m.live = false;
	panel::desktop(&mut doc, parent, &m, false);
	assert!(!doc.contains(mic) && !doc.contains(end));
	assert!(doc.query_all(".g2-nav").unwrap().is_empty());
}
