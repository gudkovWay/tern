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

#[derive(PartialEq, Eq)]
struct BarStamp {
	show:    bool,
	live:    bool,
	muted:   bool,
	wearing: bool,
	open:    bool,
	elapsed: u64,
	target:  String,
	pill:    Option<String>,
}

#[derive(Default)]
pub(super) struct Ui {
	bar:         Option<NodeId>,
	bar_stamp:   Option<BarStamp>,
	entry:       Option<NodeId>,
	popup:       Option<PopoverHandle>,
	call:        Option<(NodeId, NodeId, NodeId, NodeId)>,
	preferences: Option<NodeId>,
}

#[derive(Clone)]
enum Click {
	History,
	VoiceReplay,
	#[cfg(target_os = "android")]
	SaveReplay,
	#[cfg(desktop)]
	Deliver(g2::replay::desktop::Delivery),
	Call,
	Settings,
	Close,
	OpenAutostartSettings,
	OpenDndPolicySettings,
	OpenBatterySettings,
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
			Click::History => g2::replay::open(app),
			Click::VoiceReplay => super::carly::replay::open(app),
			#[cfg(target_os = "android")]
			Click::SaveReplay => g2::save_replay(app),
			#[cfg(desktop)]
			Click::Deliver(target) => {
				g2::replay::desktop::send(app, target);
				sync(app);
			},
			Click::Call if phone::on(app) => open_phone(app),
			Click::Settings if phone::on(app) => settings_phone(app),
			Click::Call | Click::Settings => popup(app),
			Click::Close => close_popup(app),
			Click::OpenAutostartSettings => {
				let _ = stencil_platform::android_bridge::open_autostart_settings();
			},
			Click::OpenDndPolicySettings => {
				let _ = stencil_platform::android_bridge::open_dnd_policy_settings();
			},
			Click::OpenBatterySettings => {
				let _ = stencil_platform::android_bridge::open_battery_optimization_settings();
			},
			Click::Act(action) => {
				g2::act(app, seen, action);
			},
		});
		true
	});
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
	doc.set_attr(bar, "hidden", true);
	doc.append(parent, bar);
	doc.attach_component_sheets(bar, "tn-g2-bar", &[SHEET]);
	bind(doc, bar);
	app.g2_ui.bar = Some(bar);
	#[cfg(desktop)]
	if !app.session.ephemeral() {
		app.g2.received = g2::replay::desktop::latest();
	}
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
			let gear = ui!(retain &mut app.ui, parts.root =>
				<button class="g2-gear tp-press" type="button" aria-label="Настройки Even G2"
					title="Настройки Even G2" on:click={Click::Settings}><i:gear/></button>
			);
			app.ui.insert_before(parts.end, gear, Some(parts.done));
			app.g2_ui.call = Some((parts.root, parts.page, parts.foot, gear));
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
	sync(app);
}

fn popup(app: &mut Tern) {
	let Some(bar) = app.g2_ui.bar else { return };
	if app.g2_ui.popup.is_some() {
		close_popup(app);
		return;
	}
	#[cfg(desktop)]
	if !app.session.ephemeral() {
		app.g2.received = g2::replay::desktop::latest();
	}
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
	sync(app);
	if let Some(pop) = app.g2_ui.popup {
		app.ui.set_scroll(pop.root, 0.0, 0.0);
		app.ui.focus(pop.root);
	}
}

fn has_history(app: &Tern) -> bool {
	#[cfg(desktop)]
	return app.g2.received.is_some();
	#[cfg(not(desktop))]
	{
		let _ = app;
		false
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

fn hw_pill_text(m: &Model) -> Option<String> {
	let show = m.wearing
		|| (m.lens
			&& m.paired
			&& matches!(m.wear.as_str(), "Надеты" | "Подключение…" | "Сняты" | "В футляре" | "На зарядке"));
	if !show {
		return None;
	}
	let mut label = if m.wearing {
		String::from("● G2")
	} else {
		String::from("G2")
	};
	if let Some(pct) = m.battery {
		label.push_str(&format!(" {pct}%"));
	}
	if m.ring {
		label.push_str(" · R1");
	}
	Some(label)
}

pub(super) fn sync(app: &mut Tern) {
	let phone = phone::on(app);
	if phone && app.g2_ui.call.is_none() && app.g2_ui.entry.is_none() && app.g2_ui.popup.is_none() {
		return;
	}
	if let Some(bar) = app.g2_ui.bar.filter(|_| !phone) {
		let m = g2::model(app);
		let pill = hw_pill_text(m).filter(|_| m.online || m.live)
			.or_else(|| has_history(app).then(|| String::from("G2 Replay")));
		let show_bar = m.live || pill.is_some();
		let open = app.g2_ui.popup.is_some();
		let stamp = BarStamp {
			show: show_bar,
			live: m.live,
			muted: m.muted,
			wearing: m.wearing,
			open,
			elapsed: if m.live { m.elapsed_sec } else { 0 },
			target: if m.live { m.target.clone() } else { String::new() },
			pill,
		};
		if !show_bar && app.g2_ui.popup.is_some() {
			close_popup(app);
		}
		if app.g2_ui.bar_stamp.as_ref() != Some(&stamp) {
			if !stamp.show {
				app.ui.set_attr(bar, "hidden", true);
			} else {
				app.ui.set_attr(bar, "hidden", false);
				let (live, muted, wearing) = (stamp.live, stamp.muted, stamp.wearing);
				let time = live.then(|| clock(stamp.elapsed));
				let target = live.then(|| stamp.target.clone());
				let pill = stamp.pill.clone();
				let doc = &mut app.ui;
				ui!(retain doc, bar =>
					<div class="g2-strip" class:live={live} on:pointerdown={|_, ev| ev.keep_focus()}>
						if let Some(pill) = pill {
							<button class="g2-badge" class:on={wearing} type="button" aria-haspopup="dialog"
								aria-expanded={flag(open)} title="Even G2" on:click={Click::Call}>
								<span>{pill}</span>
							</button>
						}
						if live {
							<button class="g2-line" type="button" aria-haspopup="dialog" aria-expanded={flag(open)}
								title="Звонок с Carly" on:click={Click::Call}>
								<i:sparkle/><span>"Carly"</span>
								if let Some(target) = target.filter(|t| !t.is_empty()) { <span class="g2-target">{target}</span> }
								if let Some(time) = time { <span>{time}</span> }
							</button>
							<button type="button" class="g2-mic" class:off={muted} title={mute_label(muted)}
								aria-label={mute_label(muted)} aria-pressed={flag(muted)} on:click={Click::Act(Action::Mute(!muted))}><i:mic/></button>
							<button type="button" class="g2-end" title="Завершить звонок" aria-label="Завершить звонок"
								on:click={Click::Act(Action::End)}><i:stop/></button>
						}
					</div>
				);
			}
			app.g2_ui.bar_stamp = Some(stamp);
		}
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
		let m = g2::model(app);
		let visible = m.live || (m.online && hw_pill_text(m).is_some()) || has_history(app);
		if phone || !visible || widgets::hidden(app) != Some(false) || widgets::editing(app) {
			close_popup(app);
			return;
		}
		let m = g2::model(app).clone();
		let held = app.ui.focused_within(pop.root).is_some();
		#[cfg(desktop)]
		{
			let target = g2::replay::desktop::delivery(app);
			app.ui.set_state(pop.root, target);
		}
		panel::desktop(&mut app.ui, pop.root, &m);
		if held && app.ui.focused().is_none() {
			app.ui.focus(pop.root);
		}
	}
	if let Some((root, page, foot, gear)) = app.g2_ui.call {
		let held = app.ui.focused_within(root).is_some();
		let m = g2::model(app).clone();
		let in_settings = app.g2_ui.preferences.is_some();
		app.ui.set_attr(gear, "hidden", in_settings);
		panel::call(&mut app.ui, page, &m, true);
		let controls = m.live || !in_settings;
		app.ui.set_attr(foot, "hidden", !controls);
		app.ui.toggle_class(root, "has-foot", controls);
		if controls {
			panel::controls(&mut app.ui, foot, &m, true);
		}
		if let Some(settings) = app.g2_ui.preferences {
			panel::settings(&mut app.ui, settings, &m);
		}
		if held && app.ui.focused().is_none() {
			app.ui.focus(root);
		}
	}
}
