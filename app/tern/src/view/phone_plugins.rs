//! Host plugins & live widget cards on the phone.
//!
//! Desktop Tern renders host-side `tern.chrome.widget` widgets in the bottom
//! widget bar and exposes host plugin blocks through the command palette.
//! Phones have no desktop widget bar, so this module surfaces the active host's
//! live widgets and plugin blocks natively:
//! - Live widget rows right inside the left drawer (`#tn-dw-widgets`, same
//!   left-edge gesture as Quickshell's `LimitsPanel`), plus a `Плагины` row.
//! - A touch-native widget card sheet (`open_widget`) that renders every
//!   `CardRow` (provider headings, plan badges, quota meters, countdowns,
//!   balances, and interactive `widget_action` buttons) and updates live in
//!   place whenever the host pushes fresh data over QUIC.
//! - A Plugins hub sheet (`open_hub`) and `+` quick-create rows for opening
//!   any host plugin block (`ai-limits.panel`, `incy-us.egress`, etc.).

use stencil_ui::{Document, NodeId, Sheet, Tag, sheet, ui};
use tern_icons::Icon;
use tern_plugins::{
	catalog::Status as PluginStatus,
	widget::{CardRow, HostWidget, WidgetAction, WidgetView},
};

use super::{
	Tern,
	phone_sheet::{self, Detent, Row, Spec},
	touch::{self, Haptic},
};
use crate::session::file::Where;

pub(in crate::view) const SHEET: Sheet = sheet!("../../styles/phone-plugins.css");

/// Live mobile plugin UI state stored on [`super::PhoneUi`].
#[derive(Default)]
pub struct PhonePlugins {
	/// Last host widget snapshot rendered into `#tn-dw-widgets`.
	drawer_stamp: Vec<(String, String, String, Option<String>, Option<String>)>,
	/// Currently open widget card sheet, kept live as host data arrives.
	open_widget:  Option<OpenWidget>,
}

struct OpenWidget {
	plugin: String,
	id:     String,
	page:   NodeId,
	last:   Option<WidgetView>,
}

/// Active host's live plugin widgets.
pub(crate) fn host_widgets(app: &Tern) -> Vec<HostWidget> {
	let host_id = app.session.current_host();
	app.session
		.host(host_id)
		.map(|h| h.plugins.widgets.clone())
		.unwrap_or_default()
}

/// Convenience lookup for the primary AI limits widget (`ai-limits/limits`), if
/// loaded on the active host.
pub(crate) fn ai_limits_widget(app: &Tern) -> Option<HostWidget> {
	host_widgets(app)
		.into_iter()
		.find(|w| w.plugin == "ai-limits" && w.id == "limits")
}

/// Total number of ready host plugins on the active host.
pub(crate) fn ready_plugin_count(app: &Tern) -> usize {
	let host_id = app.session.current_host();
	app.session
		.host(host_id)
		.map_or(0, |h| h.plugins.catalog.ready().count())
}

/// Whether `plugin_id.block_id` is ready on the active host.
pub(crate) fn has_block(app: &Tern, plugin_id: &str, block_id: &str) -> bool {
	let host_id = app.session.current_host();
	app.session.host(host_id).is_some_and(|h| {
		h.plugins.catalog.ready().any(|entry| {
			entry.id == plugin_id && entry.blocks.iter().any(|b| b.id == block_id)
		})
	})
}

/// Opens `wt-flow.flow` on the active host targeting `dir_override` (or the
/// focused pane's directory) and passing the focused pane id so "Send to
/// finalize" pre-selects this exact session.
pub(crate) fn open_wt_flow(app: &mut Tern, dir_override: Option<std::path::PathBuf>) {
	let host = app.session.current_host();
	let dir = dir_override.unwrap_or_else(|| app.session.start_dir());
	let cwd_str = dir.to_string_lossy().into_owned();
	let pane_str = app
		.session
		.focus_id()
		.map(|id| id.to_string())
		.unwrap_or_default();
	let args = vec![cwd_str, pane_str, String::from("branch")];
	touch::haptic(app, Haptic::Light);
	app.session
		.new_plugin_block(host, "wt-flow.flow", args, Some(dir), Where::Default);
	app.render();
}

fn widget_icon(icon: Option<&str>) -> Icon {
	icon.and_then(tern_surface::icons::named)
		.unwrap_or(Icon::Puzzle)
}

fn clear_children(ui: &mut Document, parent: NodeId) {
	let kids: Vec<NodeId> = ui.children(parent).to_vec();
	for child in kids {
		ui.remove(child);
	}
}

/// Syncs any currently open widget card sheet in place when host data changes.
pub(crate) fn sync_live(app: &mut Tern) {
	let Some(open) = &app.phone_ui.plugins.open_widget else {
		return;
	};
	if !phone_sheet::is_open(app) || !app.ui.contains(open.page) {
		app.phone_ui.plugins.open_widget = None;
		return;
	}
	let plugin = open.plugin.clone();
	let id = open.id.clone();
	let page = open.page;
	let current = host_widgets(app)
		.into_iter()
		.find(|w| w.plugin == plugin && w.id == id)
		.and_then(|w| w.view);
	if app
		.phone_ui
		.plugins
		.open_widget
		.as_ref()
		.is_some_and(|o| o.last == current)
	{
		return;
	}
	if let Some(open) = &mut app.phone_ui.plugins.open_widget {
		open.last = current.clone();
	}
	paint_widget_card(&mut app.ui, page, &plugin, &id, current.as_ref());
}

/// Updates `#tn-dw-widgets` and `#tn-dw-plugins` inside the phone drawer.
pub(crate) fn sync_drawer(app: &mut Tern) {
	let widgets = host_widgets(app);
	let ready_count = ready_plugin_count(app);
	let stamp: Vec<_> = widgets
		.iter()
		.map(|w| {
			let text = w.view.as_ref().map(|v| v.text.clone()).unwrap_or_default();
			let tone = w.view.as_ref().and_then(|v| v.tone.clone());
			let icon = w
				.view
				.as_ref()
				.and_then(|v| v.icon.clone())
				.or_else(|| w.icon.clone());
			(w.plugin.clone(), w.id.clone(), w.name.clone(), Some(text), tone.or(icon))
		})
		.collect();

	if let Some(btn) = app.ui.get_element_by_id("tn-dw-plugins") {
		let has_any = ready_count > 0 || !widgets.is_empty();
		app.ui.set_attr(btn, "hidden", !has_any);
		if let Some(count_el) = app.ui.get_element_by_id("tn-dw-plugins-count") {
			let count_txt = if ready_count > 0 {
				ready_count.to_string()
			} else {
				String::new()
			};
			app.ui.set_text(count_el, &count_txt);
		}
	}

	if app.phone_ui.plugins.drawer_stamp == stamp {
		return;
	}
	app.phone_ui.plugins.drawer_stamp = stamp;

	let Some(container) = app.ui.get_element_by_id("tn-dw-widgets") else {
		return;
	};
	clear_children(&mut app.ui, container);
	app.ui.set_attr(container, "hidden", widgets.is_empty());

	for w in widgets {
		let plugin = w.plugin.clone();
		let id = w.id.clone();
		let icon = widget_icon(
			w.view
				.as_ref()
				.and_then(|v| v.icon.as_deref())
				.or(w.icon.as_deref()),
		);
		let badge = w
			.view
			.as_ref()
			.map(|v| v.text.clone())
			.unwrap_or_default();
		let tone = w
			.view
			.as_ref()
			.and_then(|v| v.tone.clone())
			.unwrap_or_default();

		let row = app.ui.create(Tag::Button);
		app.ui.append(container, row);
		ui!(patch &mut app.ui, row =>
			<button class="dw-row dw-wg tp-press" aria-haspopup="dialog"
				on:click={move |doc, _| {
					let plugin = plugin.clone();
					let id = id.clone();
					super::defer(doc, move |app| {
						super::phone::close(app);
						open_widget(app, &plugin, &id);
					});
				}}>
				<i:{icon}/>
				<span class="lbl">{w.name}</span>
				<span class="dw-wg-pill" data-tone={tone} hidden={badge.is_empty()}>{badge}</span>
			</button>
		);
	}
}

/// Opens a rich touch sheet for host widget `plugin/id` (e.g. `ai-limits/limits`
/// or `incy-us/us`), rendering all `CardRow`s and wiring interactive buttons.
pub fn open_widget(app: &mut Tern, plugin: &str, id: &str) {
	let Some(widget) = host_widgets(app)
		.into_iter()
		.find(|w| w.plugin == plugin && w.id == id)
	else {
		open_hub(app);
		return;
	};
	let host_name = app
		.session
		.host(app.session.current_host())
		.map(|h| h.name.clone())
		.unwrap_or_else(|| String::from("host"));
	let title = widget.name.clone();
	let sub = match widget.view.as_ref().map(|v| v.text.trim()) {
		Some(text) if !text.is_empty() => format!("{host_name} · {text}"),
		_ => host_name,
	};
	let detent = Detent::Medium;
	let plugin_owned = plugin.to_owned();
	let id_owned = id.to_owned();
	let initial_view = widget.view.clone();

	phone_sheet::open(
		app,
		Spec::new(title)
			.sub(sub)
			.class("pp-sheet")
			.skins(&[SHEET])
			.at(detent),
		move |app, parts| {
			app.phone_ui.plugins.open_widget = Some(OpenWidget {
				plugin: plugin_owned.clone(),
				id:     id_owned.clone(),
				page:   parts.page,
				last:   initial_view.clone(),
			});
			paint_widget_card(
				&mut app.ui,
				parts.page,
				&plugin_owned,
				&id_owned,
				initial_view.as_ref(),
			);
		},
	);
}

fn paint_widget_card(
	ui: &mut Document,
	page: NodeId,
	plugin: &str,
	widget_id: &str,
	view: Option<&WidgetView>,
) {
	clear_children(ui, page);
	let card_root = ui.create(Tag::Div);
	ui.append(page, card_root);
	ui.add_class(card_root, "pp-card");

	let Some(view) = view else {
		let note = ui.create(Tag::Div);
		ui.append(card_root, note);
		ui!(patch ui, note => <div class="pp-note">"Ожидание данных от хоста…"</div>);
		return;
	};

	if view.card.is_empty() {
		let body = view
			.title
			.as_deref()
			.filter(|s| !s.is_empty())
			.unwrap_or(view.text.as_str());
		for line in body.lines() {
			let note = ui.create(Tag::Div);
			ui.append(card_root, note);
			ui!(patch ui, note => <div class="pp-note">{line}</div>);
		}
		return;
	}

	for row in &view.card {
		mount_card_row(ui, card_root, plugin, widget_id, row);
	}
}

fn mount_card_row(
	ui: &mut Document,
	parent: NodeId,
	plugin: &str,
	widget_id: &str,
	row: &CardRow,
) {
	if row.heading {
		let sec = ui.create(Tag::Div);
		ui.append(parent, sec);
		let plan = row.label.as_deref().filter(|s| !s.is_empty());
		ui!(patch ui, sec =>
			<div class="pp-sec">
				<span class="pp-sec-title">{&row.text}</span>
				<span class="pp-sec-plan" hidden={plan.is_none()}>{plan.unwrap_or_default()}</span>
			</div>
		);
		return;
	}

	let has_meter = row.meter.is_some();
	let has_actions = !row.actions.is_empty();
	let tone = row.tone.as_deref().unwrap_or_default();

	if !has_meter && !has_actions && row.label.is_none() {
		let note = ui.create(Tag::Div);
		ui.append(parent, note);
		ui!(patch ui, note => <div class="pp-note" data-tone={tone}>{&row.text}</div>);
		return;
	}

	let item = ui.create(Tag::Div);
	ui.append(parent, item);
	ui.add_class(item, if has_actions && row.text.is_empty() { "pp-foot" } else { "pp-item" });

	if has_actions && row.text.is_empty() {
		let meta = ui.create(Tag::Span);
		ui.append(item, meta);
		ui!(patch ui, meta => <span class="pp-foot-meta" data-tone={tone}>{row.label.as_deref().unwrap_or_default()}</span>);
	} else {
		let lbl_full = row.label.as_deref().unwrap_or_default();
		let (lbl_main, lbl_reset) = match lbl_full.split_once(" · ") {
			Some((a, b)) => (a, Some(b)),
			None => (lbl_full, None),
		};
		let line = ui.create(Tag::Div);
		ui.append(item, line);
		ui!(patch ui, line =>
			<div class="pp-line">
				<span class="pp-lbl">{lbl_main}</span>
				<span class="pp-reset" hidden={lbl_reset.is_none()}>{lbl_reset.unwrap_or_default()}</span>
				<span class="pp-val" data-tone={tone}>{&row.text}</span>
			</div>
		);
	}

	if let Some(frac) = row.meter {
		let v = frac.clamp(0.0, 1.0);
		let meter = ui.create(Tag::Div);
		ui.append(item, meter);
		ui.add_class(meter, "pp-meter");
		let fill = ui.create(Tag::Div);
		ui.append(meter, fill);
		ui.add_class(fill, "pp-meter-fill");
		if !tone.is_empty() {
			ui.set_attr(fill, "data-tone", tone.to_owned());
		}
		ui.set_style(fill, format!("--v: {v:.4}"));
	}

	if has_actions {
		let acts = ui.create(Tag::Div);
		ui.append(item, acts);
		ui.add_class(acts, "pp-acts");
		let row_id = row.id.clone().unwrap_or_default();
		for btn in &row.actions {
			let plugin_c = plugin.to_owned();
			let widget_c = widget_id.to_owned();
			let row_c = row_id.clone();
			let act_c = btn.id.clone();
			let b = ui.create(Tag::Button);
			ui.append(acts, b);
			ui!(patch ui, b =>
				<button class="pp-act tp-press" type="button"
					on:click={move |doc, _| {
						let plugin_c = plugin_c.clone();
						let widget_c = widget_c.clone();
						let row_c = row_c.clone();
						let act_c = act_c.clone();
						super::defer(doc, move |app| {
							touch::haptic(app, Haptic::Light);
							if act_c == "open" {
								phone_sheet::close(app);
							}
							crate::plugins::widget_action(
								app,
								&plugin_c,
								WidgetAction { widget: widget_c, row: row_c, act: act_c },
								None,
							);
						});
					}}>
					{&btn.label}
				</button>
			);
		}
	}
}

/// Opens the Plugins hub sheet showing all live widgets, openable blocks, and
/// installed plugins on the active host.
pub fn open_hub(app: &mut Tern) {
	let host_id = app.session.current_host();
	let host_name = app
		.session
		.host(host_id)
		.map(|h| h.name.clone())
		.unwrap_or_else(|| String::from("host"));
	let widgets = host_widgets(app);
	let (blocks, installed): (Vec<(String, String, String, Icon)>, Vec<(String, String, String, Icon)>) =
		app.session.host(host_id).map_or_else(
			|| (Vec::new(), Vec::new()),
			|h| {
				let mut blocks = Vec::new();
				let mut installed = Vec::new();
				for entry in &h.plugins.catalog.plugins {
					let p_icon = tern_surface::icons::named(&entry.icon).unwrap_or(Icon::Puzzle);
					let is_ready = matches!(entry.status, PluginStatus::Ready);
					let status = if is_ready {
						format!("v{}", entry.version)
					} else {
						String::from("ошибка")
					};
					installed.push((
						entry.localized_name().to_owned(),
						status,
						entry.id.clone(),
						p_icon,
					));
					if is_ready {
						for b in &entry.blocks {
							let b_icon =
								tern_surface::icons::named(&b.icon).unwrap_or(p_icon);
							blocks.push((
								b.localized_title().to_owned(),
								entry.localized_name().to_owned(),
								format!("{}.{}", entry.id, b.id),
								b_icon,
							));
						}
					}
				}
				(blocks, installed)
			},
		);

	app.phone_ui.plugins.open_widget = None;
	phone_sheet::open(
		app,
		Spec::new("Плагины хоста")
			.sub(host_name)
			.class("pp-sheet")
			.skins(&[SHEET])
			.at(Detent::Large),
		move |app, parts| {
			let page = parts.page;
			let ui = &mut app.ui;

			if !widgets.is_empty() {
				phone_sheet::section(ui, page, "Виджеты");
				let grp = phone_sheet::group(ui, page, "Виджеты");
				for w in widgets {
					let plugin = w.plugin.clone();
					let id = w.id.clone();
					let icon = widget_icon(
						w.view
							.as_ref()
							.and_then(|v| v.icon.as_deref())
							.or(w.icon.as_deref()),
					);
					let val = w
						.view
						.as_ref()
						.map(|v| v.text.clone())
						.unwrap_or_default();
					Row::new(w.name)
						.icon(icon)
						.value(val)
						.chevron()
						.on_click(move |doc| {
							let plugin = plugin.clone();
							let id = id.clone();
							super::defer(doc, move |app| {
								open_widget(app, &plugin, &id);
							});
						})
						.mount(ui, grp);
				}
			}

			if !blocks.is_empty() {
				phone_sheet::section(ui, page, "Блоки плагинов");
				let grp = phone_sheet::group(ui, page, "Блоки плагинов");
				for (title, plugin_name, kind, icon) in blocks {
					Row::new(title)
						.icon(icon)
						.value(plugin_name)
						.on_click(move |doc| {
							let kind = kind.clone();
							super::defer(doc, move |app| {
								phone_sheet::close(app);
								if kind == "wt-flow.flow" {
									open_wt_flow(app, None);
									return;
								}
								touch::haptic(app, Haptic::Light);
								let host = app.session.current_host();
								let dir = app.session.start_dir();
								app.session.new_plugin_block(
									host,
									&kind,
									Vec::new(),
									Some(dir),
									Where::Default,
								);
								app.render();
							});
						})
						.mount(ui, grp);
				}
			}

			if !installed.is_empty() {
				phone_sheet::section(ui, page, "Установлено на ПК");
				let grp = phone_sheet::group(ui, page, "Установлено на ПК");
				for (name, ver, _id, icon) in installed {
					Row::new(name).icon(icon).value(ver).mount(ui, grp);
				}
			}
		},
	);
}
