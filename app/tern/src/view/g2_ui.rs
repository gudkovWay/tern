//! Carly's call is owned by g2, not the sheet or the active pane. Closing a
//! surface only releases its nodes. No call UI is mounted under a tab capture.

mod panel;
#[cfg(all(test, desktop))]
mod tests;

use stencil_kit::{Popover, PopoverAnchor, PopoverDismiss, PopoverFocus, PopoverHandle};
use stencil_ui::{Document, NodeId, Tag, placement::Side, ui};
use tern_icons::Icon;

use super::{
	Tern,
	g2::{self, Action, Model},
	phone, phone_sheet, widgets,
};

const SHEET: stencil_ui::Sheet = stencil_ui::sheet!("../../styles/g2.css");

#[derive(Default)]
pub(super) struct Ui {
	bar:         Option<NodeId>,
	entry:       Option<NodeId>,
	popup:       Option<PopoverHandle>,
	settings:    bool,
	call:        Option<(NodeId, NodeId, NodeId)>,
	preferences: Option<NodeId>,
}

#[derive(Clone)]
enum Click {
	Call,
	Settings,
	Close,
	Command(&'static str),
	Question(usize),
	Option(usize),
	Act(Action),
}

fn bind(doc: &mut Document, root: NodeId) {
	doc.on_action(root, |doc, click: &Click| {
		let click = click.clone();
		let seen = doc
			.state::<g2::Selection>(doc.body())
			.copied()
			.unwrap_or_default();
		super::defer(doc, move |app| match click {
			Click::Call if phone::on(app) => open_phone(app),
			Click::Settings if phone::on(app) => settings_phone(app),
			Click::Call => popup(app, false),
			Click::Settings => popup(app, true),
			Click::Close => close_popup(app),
			Click::Command(words) => command(app, seen, words.into()),
			Click::Question(n) => command(app, seen, format!("вопрос {n}")),
			Click::Option(n) => command(app, seen, format!("выбрать вариант {n}")),
			Click::Act(action) => {
				g2::act(app, seen, action);
				sync(app);
			},
		});
		true
	});
}

fn command(app: &mut Tern, seen: g2::Selection, words: String) {
	if g2::model(app).live {
		g2::act(app, seen, Action::Command(words));
		sync(app);
	}
}

pub(super) fn mount(app: &mut Tern) {
	if app.is_quick() || app.is_embed() || app.g2_ui.bar.is_some() {
		return;
	}
	// A sibling, not a configurable widget: reconciliation and dragging
	// widgets must not move the call or dispose its controls.
	let parent = widgets::bar(app);
	let doc = &mut app.ui;
	let bar = doc.create(Tag::Div);
	doc.add_class(bar, "g2-bar");
	doc.append(parent, bar);
	doc.attach_component_sheets(bar, "tn-g2-bar", &[SHEET]);
	bind(doc, bar);
	app.g2_ui.bar = Some(bar);
	sync(app);
}

pub(super) fn attention(app: &mut Tern, page: NodeId) {
	let doc = &mut app.ui;
	let entry = doc.create(Tag::Div);
	doc.append(page, entry);
	doc.add_class(entry, "g2-entry");
	doc.attach_component_sheets(entry, "tn-g2-entry", &[SHEET]);
	bind(doc, entry);
	app.g2_ui.entry = Some(entry);
	sync(app);
}

pub(super) fn leave_attention(app: &mut Tern) {
	app.g2_ui.entry = None;
}

fn open_phone(app: &mut Tern) {
	phone_sheet::open(
		app,
		phone_sheet::Spec::new("Звонок с Carly")
			.class("g2-sheet")
			.skins(&[SHEET])
			.on_close(|app| app.g2_ui.call = None),
		|app, parts| {
			bind(&mut app.ui, parts.root);
			app.g2_ui.call = Some((parts.root, parts.page, parts.foot));
			sync(app);
		},
	);
}

fn settings_phone(app: &mut Tern) {
	let Some((root, ..)) = app.g2_ui.call else {
		return;
	};
	if app.g2_ui.preferences.is_some() {
		return;
	}
	phone_sheet::push(app, "Even G2", |app, page| {
		app.g2_ui.preferences = Some(page);
		app.ui.focus(root);
		phone_sheet::on_leave(app, move |app| {
			app.g2_ui.preferences = None;
			if phone_sheet::is_open(app) {
				sync(app);
			}
			if phone_sheet::is_open(app) && app.ui.focused().is_none() {
				app.ui.focus(root);
			}
			// A closing sheet can still paint for its exit spring. Remove the
			// code immediately, including on Back, swipe and sheet replacement.
			if app.ui.contains(page) {
				app.ui.set_attr(page, "hidden", true);
				app.ui.set_text(page, "");
			}
		});
		sync(app);
	});
}

pub(super) fn hide_bar(app: &mut Tern) {
	if app.g2_ui.popup.is_some() {
		close_popup(app);
	}
}

fn close_popup(app: &mut Tern) {
	if let Some(handle) = app.g2_ui.popup.take() {
		handle.close(&mut app.ui);
	}
	app.g2_ui.settings = false;
	sync(app);
}

fn popup(app: &mut Tern, settings: bool) {
	let Some(bar) = app.g2_ui.bar else { return };
	if app.g2_ui.popup.is_some() {
		if app.g2_ui.settings == settings {
			close_popup(app);
			return;
		}
	} else {
		let side = if widgets::at_top(app) {
			Side::Below
		} else {
			Side::Above
		};
		let pop = Popover::new()
			.anchor(PopoverAnchor::Node(bar))
			.prefer(side)
			.dismiss(PopoverDismiss::Light { invoker: Some(bar) })
			.focus(PopoverFocus::Restore)
			.role("dialog", "Carly · Even G2")
			.open_window_with(&mut app.ui, |doc| super::defer(doc, close_popup));
		app.ui.add_class(pop.root, "g2-pop");
		app.ui
			.attach_component_sheets(pop.root, "tn-g2-pop", &[SHEET]);
		app.ui.set_focus_boundary(pop.root, true);
		bind(&mut app.ui, pop.root);
		app.g2_ui.popup = Some(pop);
	}
	app.g2_ui.settings = settings;
	sync(app);
	if let Some(pop) = app.g2_ui.popup {
		app.ui.set_scroll(pop.root, 0.0, 0.0);
		app.ui.focus(pop.root);
	}
}

fn clock(seconds: u64) -> String {
	if seconds < 3600 {
		format!("{:02}:{:02}", seconds / 60, seconds % 60)
	} else {
		format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
	}
}

fn flag(on: bool) -> &'static str {
	if on { "true" } else { "false" }
}

fn mute_label(muted: bool) -> &'static str {
	if muted {
		"Включить микрофон"
	} else {
		"Выключить микрофон"
	}
}

pub(super) fn sync(app: &mut Tern) {
	let phone = phone::on(app);
	if phone && app.g2_ui.call.is_none() && app.g2_ui.entry.is_none() && app.g2_ui.popup.is_none() {
		return;
	}
	if let Some(bar) = app.g2_ui.bar.filter(|_| !phone) {
		let model = g2::model(app);
		let (live, muted, wearing) = (model.live, model.muted, model.wearing);
		let time = live.then(|| clock(model.elapsed_sec));
		let wear = model.wear.clone();
		let target = live.then(|| model.target.clone());
		let open = app.g2_ui.popup.is_some();
		let settings = app.g2_ui.settings;
		let doc = &mut app.ui;
		ui!(retain doc, bar =>
			<div class="g2-strip" class:live={live} on:pointerdown={|_, ev| ev.keep_focus()}>
				<button class="g2-badge" class:on={wearing} type="button" aria-haspopup="dialog"
					aria-expanded={flag(open && settings)} title="Even G2 · Проекция и настройки" on:click={Click::Settings}>
					<span>"G2"</span>
					if !wear.is_empty() { <span class="g2-wear">{wear}</span> }
				</button>
				<button class="g2-line" type="button" aria-haspopup="dialog" aria-expanded={flag(open && !settings)}
					title="Звонок с Carly" on:click={Click::Call}>
					<i:sparkle/><span>"Carly"</span>
					if let Some(target) = target.filter(|t| !t.is_empty()) { <span class="g2-target">{target}</span> }
					if let Some(time) = time { <span>{time}</span> }
				</button>
				if live {
					<button type="button" class="g2-mic" class:off={muted} title={mute_label(muted)}
						aria-label={mute_label(muted)} aria-pressed={flag(muted)} on:click={Click::Act(Action::Mute(!muted))}><i:mic/></button>
					<button type="button" class="g2-end" title="Завершить звонок" aria-label="Завершить звонок"
						on:click={Click::Act(Action::End)}><i:stop/></button>
				}
			</div>
		);
	}
	if let Some(entry) = app.g2_ui.entry {
		let m = g2::model(app);
		let live = m.live;
		let label = if live {
			clock(m.elapsed_sec)
		} else {
			"Carly".into()
		};
		let doc = &mut app.ui;
		ui!(retain doc, entry =>
			<button type="button" class="g2-ring tp-press" class:live={live} on:click={Click::Call}>
				<i:mic/><span>"Звонок"</span><span class="g2-when">{label}</span><i:chev-r/>
			</button>
		);
	}
	if let Some(pop) = app.g2_ui.popup {
		if phone || widgets::hidden(app) != Some(false) || widgets::editing(app) {
			close_popup(app);
			return;
		}
		let m = g2::model(app).clone();
		let held = app.ui.focused_within(pop.root).is_some();
		panel::desktop(&mut app.ui, pop.root, &m, app.g2_ui.settings);
		if held && app.ui.focused().is_none() {
			app.ui.focus(pop.root);
		}
	}
	if let Some((root, page, foot)) = app.g2_ui.call {
		let held = app.ui.focused_within(root).is_some();
		let m = g2::model(app).clone();
		panel::call(&mut app.ui, page, &m, true);
		let controls = m.live || app.g2_ui.preferences.is_none();
		app.ui.set_attr(foot, "hidden", !controls);
		app.ui.toggle_class(root, "has-foot", controls);
		if controls {
			panel::controls(&mut app.ui, foot, &m, true);
		}
		if let Some(settings) = app.g2_ui.preferences {
			panel::settings(&mut app.ui, settings, &m, true);
		}
		if held && app.ui.focused().is_none() {
			app.ui.focus(root);
		}
	}
}
