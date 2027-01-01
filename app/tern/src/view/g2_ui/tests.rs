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

fn tap_in(app: &mut Tern, scope: NodeId, selector: &str) {
	let nodes = app.ui.query_all_in(scope, selector).expect("selector");
	assert_eq!(nodes.len(), 1, "{selector}");
	assert!(app.ui.click(nodes[0]), "{selector} handles activation");
	app.drain_deferred();
}

#[test]
fn desktop_bar_is_hidden_when_idle_and_shows_streamlined_popover_when_glasses_connected() {
	let mut app = application();
	let bar = app.g2_ui.bar.expect("bar mounted");
	assert!(app.ui.attr(bar, "hidden").is_some());
	assert!(!app.ui.text_content(bar).contains("Нет телефона"));

	app.g2.model.online = true;
	app.g2.model.lens = true;
	app.g2.model.paired = true;
	app.g2.model.wearing = true;
	app.g2.model.battery = Some(82);
	app.g2.model.ring = true;
	app.g2.model.title = "TERN · LIVE".into();
	app.g2.model.lines = vec!["CLAUDE   72% 5h".into()];
	app.g2.model.right_lines = vec!["RUN 2 · TAB 4".into()];
	app.g2.model.footer = "Tap: Обновить".into();
	sync(&mut app);
	assert!(app.ui.attr(bar, "hidden").is_none());
	assert!(app.ui.text_content(bar).contains("G2 82% · R1"));

	tap(&mut app, "#widgetbar .g2-badge");
	let pop = app.g2_ui.popup.expect("popover").root;
	// Streamlined single-view popover: no 2-tab bar, no desktop switches, auto 2-col lens preview!
	assert!(app.ui.query_all(".g2-pop .g2-tab").unwrap().is_empty());
	assert!(app.ui.query_all(".g2-pop [role='switch']").unwrap().is_empty());
	assert_eq!(app.ui.query_all(".g2-pop .g2-lens").unwrap().len(), 1);
	let text = app.ui.text_content(pop);
	assert!(text.contains("CLAUDE   72% 5h"));
	assert!(text.contains("RUN 2 · TAB 4"));
	assert!(text.contains("Tap: Обновить"));
	assert!(text.contains("G2 Replay · История"));
	assert!(!text.contains("Отправить эпизод"), "no live chat is selected");

	tap(&mut app, ".g2-close");
	assert!(app.g2_ui.popup.is_none());

	// Paired but not worn (in case): bar stays visible with pill, popover shows wear status.
	app.g2.model.wearing = false;
	app.g2.model.wear = "В футляре".into();
	sync(&mut app);
	assert!(app.ui.attr(bar, "hidden").is_none());
	tap(&mut app, "#widgetbar .g2-badge");
	let pop = app.g2_ui.popup.expect("popover").root;
	assert!(app.ui.text_content(pop).contains("В футляре"));
	assert!(app.ui.query_all_in(pop, ".g2-lens").unwrap().is_empty());
	tap_in(&mut app, pop, ".g2-close");

	// Paired with no usable pill ("Нет связи") must hide bar so .g2-strip is never empty.
	app.g2.model.wear = "Нет связи".into();
	sync(&mut app);
	assert!(app.ui.attr(bar, "hidden").is_some());

	// Disconnecting hides the bar again.
	app.g2.model.online = false;
	sync(&mut app);
	assert!(app.ui.attr(bar, "hidden").is_some());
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
	assert_eq!(app.ui.query_all(".g2-pop .g2-controls .g2-key").unwrap().len(), 3);
	Script::VoiceOff.run(&mut app).unwrap();
	assert!(!app.g2.model.live);
	assert!(app.g2_ui.popup.is_none());
}

#[test]
fn attention_opens_call_with_header_gear_and_single_master_settings_page() {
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
	// Gear lives inside phone_sheet's native .ps-end header slot!
	assert_eq!(app.ui.query_all(".ps-end .g2-gear").unwrap().len(), 1);

	tap(&mut app, ".ps-end .g2-gear");
	let page = app.g2_ui.preferences.expect("settings page");
	assert_eq!(phone_sheet::depth(&app), 2);
	let (_, _, foot, gear) = app.g2_ui.call.unwrap();
	assert!(app.ui.attr(gear, "hidden").is_some());
	assert!(app.ui.attr(foot, "hidden").is_some());

	// 1 master toggle ONLY when lens is off; no Unpair when unpaired.
	assert_eq!(app.ui.query_all(".g2-settings [role='switch']").unwrap().len(), 1);
	assert!(app.ui.query_all(".g2-settings .g2-unpair").unwrap().is_empty());

	let connected = Model {
		lens: true,
		paired: true,
		plugin_version: Some("0.1.6".into()),
		..Model::default()
	};
	panel::settings(&mut app.ui, page, &connected);
	let text = app.ui.text_content(page);
	assert!(text.contains("0.1.6") && text.contains("Even Realities"));
	assert!(!text.contains("127.0.0.1") && !text.contains("QR") && !text.contains("Получить код"));
	assert!(app.ui.query_all(".g2-settings .g2-unpair").unwrap().is_empty());

	// Enable lens with PIN + paired + Telegram access -> 6-slot PIN, Unpair, AyuGram row.
	let m = Model {
		lens: true,
		paired: true,
		pin: "057604".into(),
		telegram_enabled: true,
		..Model::default()
	};
	panel::settings(&mut app.ui, page, &m);
	assert_eq!(app.ui.query_all(".g2-settings [role='switch']").unwrap().len(), 1);
	assert_eq!(app.ui.query_all(".g2-pin-slot").unwrap().len(), 6);
	assert_eq!(app.ui.query_all(".g2-settings .g2-unpair").unwrap().len(), 1);
	assert!(app.ui.text_content(page).contains("AyuGram + Доставка"));
	assert!(app.ui.text_content(page).contains("Подключено"));

	// Live call shows foot dock with 3 buttons even on settings subpage.
	app.g2.model.live = true;
	sync(&mut app);
	assert!(app.ui.attr(foot, "hidden").is_none());
	assert_eq!(app.ui.query_all(".ps-foot .g2-controls .g2-key").unwrap().len(), 3);
	app.g2.model.live = false;
	sync(&mut app);
	assert!(app.ui.attr(foot, "hidden").is_some());

	// Back clears PIN immediately and restores header gear & idle Start CTA.
	assert!(phone_sheet::escape(&mut app));
	assert!(app.g2_ui.preferences.is_none());
	assert!(!app.ui.contains(page));
	assert!(app.ui.attr(gear, "hidden").is_none());
	assert!(app.ui.attr(foot, "hidden").is_none());
	assert_eq!(app.ui.query_all(".ps-foot .g2-start").unwrap().len(), 1);
	assert!(phone_sheet::escape(&mut app));
	assert!(app.g2_ui.call.is_none());
}

#[test]
fn taps_follow_displayed_page_without_ascii_cursor_leak_or_auto_confirm() {
	use std::{cell::Cell, rc::Rc};

	let mut doc = Document::new();
	let parent = doc.body();
	let seen = Rc::new(Cell::new(None));
	let actions = Rc::clone(&seen);
	doc.on_action(parent, move |_, click: &Click| {
		actions.set(Some(match click {
			Click::Act(Action::Question(n)) => ("question", *n),
			Click::Act(Action::Option(n)) => ("option", *n),
			_ => panic!("a row must never confirm an answer"),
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
	// No raw '›' ASCII cursor leaked into rendered UI text!
	assert!(!doc.text_content(parent).contains('›'));
	assert!(doc.query_all(".g2-nav").unwrap().is_empty());
	let row = doc.query_all(".g2-pick").unwrap()[1];
	assert!(doc.click(row));
	assert_eq!(seen.take(), Some(("question", 5)));

	m.title = "Куда отправить?".into();
	m.list = false;
	m.choices = 2;
	m.page = 1;
	m.pages = 1;
	m.lines = vec!["›1 · На телефон".into(), " 2 · На ПК".into()];
	panel::call(&mut doc, parent, &m, true);
	assert!(!doc.text_content(parent).contains('›'));
	assert_eq!(doc.query_all(".g2-crumb").unwrap().len(), 1);
	let row = doc.query_all(".g2-pick").unwrap()[1];
	assert!(doc.click(row));
	assert_eq!(seen.take(), Some(("option", 1)));

	m.lines = vec!["Скопированный текст".into(), " 2 · На ПК".into()];
	panel::call(&mut doc, parent, &m, true);
	assert!(doc.query_all(".g2-pick").unwrap().is_empty());
}

#[test]
fn replay_history_remains_reachable_offline_without_live_controls() {
	let mut app = application();
	app.g2.received = Some((123, g2::replay::Target::Desktop));
	sync(&mut app);
	tap(&mut app, "#widgetbar .g2-badge");
	assert_eq!(app.ui.query_all(".g2-pop .g2-history").unwrap().len(), 1);
	assert_eq!(app.ui.query_all(".g2-pop .voice-history").unwrap().len(), 1);
	let mut doc = Document::new();
	let parent = doc.body();
	panel::call(&mut doc, parent, &Model::default(), true);
	assert_eq!(doc.query_all(".g2-history").unwrap().len(), 1);
	assert_eq!(doc.query_all(".voice-history").unwrap().len(), 1);
	assert!(doc.query_all(".g2-start").unwrap().is_empty());
}

#[test]
fn desktop_never_starts_connected_phone_mic_and_confirmation_requires_review() {
	let mut doc = Document::new();
	let parent = doc.body();
	let mut m = Model { online: true, lens: true, wearing: true, ..Model::default() };
	panel::desktop(&mut doc, parent, &m);
	assert!(doc.query_all(".g2-start").unwrap().is_empty());

	m.live = true;
	m.waiting = 2;
	m.list = false;
	m.elapsed_sec = 3599;
	m.lines = vec!["Выбрано · не отправлено".into(), "Вариант".into(), "Подтвердить?".into()];
	panel::desktop(&mut doc, parent, &m);
	assert!(doc.text_content(parent).contains("59:59"));
	assert!(
		doc.query_all(".g2-confirm").unwrap().is_empty(),
		"a copied quote is never a review"
	);

	m.elapsed_sec = 3600;
	m.muted = true;
	m.review = true;
	panel::desktop(&mut doc, parent, &m);
	assert!(doc.text_content(parent).contains("1:00:00"));
	assert_eq!(doc.query_all(".g2-mic.off").unwrap().len(), 1);
	assert_eq!(doc.query_all(".g2-confirm").unwrap().len(), 1);
	assert_eq!(doc.query_all(".g2-controls .g2-key").unwrap().len(), 3);
}

#[test]
fn pin_never_leaks_into_call_or_desktop_status() {
	let mut doc = Document::new();
	let parent = doc.body();
	let m = Model {
		live: true,
		lens: true,
		wearing: true,
		title: "Запрос".into(),
		lines: vec!["Строка".into()],
		pin: "014578".into(),
		status: "Код: 014578".into(),
		..Model::default()
	};
	panel::desktop(&mut doc, parent, &m);
	assert!(!doc.text_content(parent).contains("014578"));
}
