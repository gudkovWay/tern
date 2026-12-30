//! Selected chat passages belong to one pane and one live surface, not the
//! clipboard.
use stencil_term::{SurfaceId, surface::part::Chat};
use stencil_ui::{Document, EventKind, NodeId, Tag};
use tern_surface::notes::{Note, TextRange};

use super::{Tern, composer, defer};
use crate::session::Pane;

pub(super) const OWNER: &str = "tern:chat-feedback";
const ROW: &str = "[data-role='omp.composer.chips'],[data-composer-part='attachments']";

#[derive(Clone)]
pub(super) struct Source {
	key:     SurfaceId,
	surface: String,
	ranges:  Vec<TextRange>,
	text:    String,
}

struct Item {
	id:      usize,
	source:  Source,
	/// None is agreement; an empty comment is a plain quotation.
	comment: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
	Closed,
	Item(usize),
	Preview,
}

pub(crate) struct Review {
	key:     SurfaceId,
	next:    usize,
	items:   Vec<Item>,
	panel:   Panel,
	mounted: Option<(NodeId, NodeId)>,
	dirty:   bool,
}

impl Review {
	fn new(key: SurfaceId) -> Self {
		Self { key, next: 1, items: Vec::new(), panel: Panel::Closed, mounted: None, dirty: true }
	}

	fn prefix(&self) -> String {
		let mut text = String::new();
		if self.items.iter().any(|i| i.comment.is_none()) {
			text.push_str(
				"Согласен с отмеченными тезисами для текущей задачи. Сохрани это направление, но \
				 укажи на новые противоречия. Отсутствие отметки не означает несогласия. Это не \
				 разрешение на действия.\n\n",
			);
			for item in self.items.iter().filter(|i| i.comment.is_none()) {
				text.push_str(&composer::quote(&item.source.text));
			}
		}
		for item in &self.items {
			if let Some(comment) = &item.comment {
				text.push_str(if comment.trim().is_empty() {
					"Цитата:\n"
				} else {
					"К фрагменту:\n"
				});
				text.push_str(&composer::quote(&item.source.text));
				if !comment.trim().is_empty() {
					text.push_str(comment);
					text.push_str("\n\n");
				}
			}
		}
		text
	}
}

pub(super) fn selection(app: &Tern, id: u64) -> Option<Source> {
	let pane = app.session.pane(id)?;
	let term = pane.term.as_ref()?;
	let views = app.stage.surfaces(id)?;
	let (surface, parts) = views.selection(&app.ui, term)?;
	if !surface.chat()
		|| term.screen().surfaces().live()?.key() != surface.key()
		|| parts.is_empty()
		|| parts.len() > tern_surface::notes::RANGES_MAX
		|| parts
			.iter()
			.any(|p| p.part != Some(Chat::Reply) || p.thought)
		|| !views.live(term)?.wants_phone_newline(&app.ui)
		|| pane
			.feedback
			.as_ref()
			.is_some_and(|r| r.key != surface.key() && !r.items.is_empty())
	{
		return None;
	}
	let text = super::read::selection(app, id)?;
	(!text.trim().is_empty()).then(|| Source {
		key: surface.key(),
		surface: surface.id().to_owned(),
		text,
		ranges: parts.into_iter().map(|p| p.range).collect(),
	})
}

pub(super) fn add(app: &mut Tern, id: u64, source: Source, agree: bool) {
	let Some(pane) = app.session.pane_mut(id) else {
		return;
	};
	if pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().live())
		.map(|s| s.key())
		!= Some(source.key)
	{
		return;
	}
	let review = pane
		.feedback
		.get_or_insert_with(|| Box::new(Review::new(source.key)));
	if review.key != source.key {
		if !review.items.is_empty() {
			return;
		}
		review.key = source.key;
	}
	app.ui.clear_selection();
	review.dirty = true;
	if let Some(index) = review
		.items
		.iter()
		.position(|i| i.source.ranges == source.ranges && i.comment.is_none() == agree)
	{
		let n = review.items[index].id;
		if agree {
			review.items.remove(index);
			pane.notes.remove(OWNER, Some(&n.to_string()));
			review.panel = Panel::Closed;
		} else {
			review.panel = Panel::Item(n);
		}
		return;
	}
	let n = review.next;
	review.next += 1;
	pane.notes.set(Note {
		owner: OWNER.into(),
		id: n.to_string(),
		surface: Some(source.surface.clone()),
		ranges: source.ranges.clone(),
		badge: Some(if agree {
			"👍".into()
		} else {
			format!("↩ {n}")
		}),
		title: Some(
			if agree {
				"Согласен"
			} else {
				"Ответ на фрагмент"
			}
			.into(),
		),
		..Note::default()
	});
	review
		.items
		.push(Item { id: n, source, comment: (!agree).then(String::new) });
	review.panel = if agree { Panel::Closed } else { Panel::Item(n) };
}

pub(super) fn open(app: &mut Tern, pane: u64, id: &str) {
	if let Ok(n) = id.parse() {
		action(app, pane, Action::Show(Panel::Item(n)));
	}
}

#[derive(Clone, Copy)]
enum Action {
	Show(Panel),
	Remove(usize),
	Send,
}

fn action(app: &mut Tern, id: u64, act: Action) {
	if matches!(act, Action::Send) {
		submit(app, id, false);
		return;
	}
	let Some(pane) = app.session.pane_mut(id) else {
		return;
	};
	let Some(r) = pane.feedback.as_mut() else {
		return;
	};
	match act {
		Action::Show(Panel::Item(n)) if !r.items.iter().any(|i| i.id == n) => return,
		Action::Show(panel) => {
			r.panel = if r.panel == panel {
				Panel::Closed
			} else {
				panel
			}
		},
		Action::Remove(n) => {
			r.items.retain(|i| i.id != n);
			pane.notes.remove(OWNER, Some(&n.to_string()));
			r.panel = Panel::Closed;
		},
		Action::Send => unreachable!(),
	}
	r.dirty = true;
	if r.panel == Panel::Closed
		&& let Some(handle) = app.stage.grid_handle(id)
	{
		handle.focus(&mut app.ui);
	}
}

fn button(
	ui: &mut Document,
	parent: NodeId,
	pane: u64,
	label: &str,
	title: &str,
	act: Action,
) -> NodeId {
	let el = ui.create(Tag::Button);
	ui.add_class(el, "tn-review-btn");
	ui.set_attr(el, "title", title.to_owned());
	ui.set_attr(el, "aria-label", title.to_owned());
	ui.set_text(el, label);
	ui.on_event(el, EventKind::PointerDown, |_, e| e.keep_focus());
	ui.on_event(el, EventKind::Click, move |doc, e| {
		e.stop();
		defer(doc, move |app| action(app, pane, act));
	});
	ui.append(parent, el);
	el
}

fn first(ui: &Document, root: NodeId, selector: &str) -> Option<NodeId> {
	ui.query_all_in(root, selector).ok()?.first().copied()
}

struct Captured;

pub(super) fn sync(ui: &mut Document, dock: NodeId, pane: &mut Pane) {
	let Some(r) = pane.feedback.as_mut() else {
		return;
	};
	let id = pane.id;
	let live = pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().live());
	let active = live.is_some_and(|s| s.key() == r.key);
	if !r.dirty
		&& active
		&& r.mounted.is_some_and(|(chips, panel)| {
			ui.contains(chips) && ui.contains(panel) && ui.ancestors(chips).any(|el| el == dock)
		}) {
		return;
	}
	if let Some((chips, panel)) = r.mounted.take() {
		if ui.contains(chips) {
			if let Some(row) = ui.parent(chips) {
				ui.toggle_class(row, "tn-review-row", false);
			}
			ui.remove(chips);
		}
		if ui.contains(panel) {
			ui.remove(panel);
		}
	}
	if !active || r.items.is_empty() {
		return;
	}
	let Some(row) = first(ui, dock, ROW) else {
		return;
	};
	let Some(col) = ui.parent(row) else { return };
	if ui.state::<Captured>(col).is_none() {
		ui.set_state(col, Captured);
		ui.on_capture(col, EventKind::Click, move |doc, ev| {
			if doc
				.closest(ev.target, "[data-role='omp.composer.send']")
				.is_some()
				&& first(doc, col, ".tn-review-chips").is_some()
			{
				ev.stop();
				ev.prevent();
				defer(doc, move |app| submit(app, id, false));
			}
		});
	}
	ui.add_class(row, "tn-review-row");
	let chips = ui.create(Tag::Div);
	ui.add_class(chips, "sf-deco");
	ui.add_class(chips, "tn-review-chips");
	ui.append(row, chips);
	for item in &r.items {
		let mut chars = item
			.source
			.text
			.split_whitespace()
			.collect::<Vec<_>>()
			.join(" ");
		if let Some((end, _)) = chars.char_indices().nth(21) {
			chars.truncate(end);
			chars.push('…');
		}
		let symbol = if item.comment.is_none() {
			"👍".to_owned()
		} else {
			format!("↩ {}", item.id)
		};
		let label = format!("{symbol}  {chars}");
		let el = button(ui, chips, id, &label, &item.source.text, Action::Show(Panel::Item(item.id)));
		ui.toggle_class(el, "active", r.panel == Panel::Item(item.id));
	}
	button(ui, chips, id, "Просмотр", "Предпросмотр сообщения", Action::Show(Panel::Preview));
	button(ui, chips, id, "↵", "Отправить вместе с черновиком", Action::Send);
	let panel = ui.create(Tag::Div);
	ui.add_class(panel, "sf-deco");
	ui.add_class(panel, "tn-review-panel");
	let after = ui
		.children(col)
		.iter()
		.skip_while(|&&n| n != row)
		.nth(1)
		.copied();
	ui.insert_before(col, panel, after);
	r.mounted = Some((chips, panel));
	r.dirty = false;
	if r.panel == Panel::Closed {
		ui.add_class(panel, "sf-hidden");
		return;
	}
	let quote = ui.create(Tag::Div);
	ui.add_class(quote, "tn-review-quote");
	ui.append(panel, quote);
	let controls = ui.create(Tag::Div);
	ui.add_class(controls, "tn-review-controls");
	match r.panel {
		Panel::Item(n) => {
			let Some(item) = r.items.iter().find(|i| i.id == n) else {
				return;
			};
			ui.set_text(quote, &item.source.text);
			if let Some(comment) = &item.comment {
				let field = ui.create(Tag::Textarea);
				ui.set_attr(field, "placeholder", "Комментарий к цитате…");
				ui.set_attr(field, "aria-label", "Комментарий к цитате");
				ui.set_input_value(field, comment);
				ui.on_event(field, EventKind::Input, move |doc, ev| {
					let value = doc.input_value(ev.target).to_owned();
					super::defer_tracked(doc, move |app| {
						if let Some(item) = app
							.session
							.pane_mut(id)
							.and_then(|p| p.feedback.as_mut())
							.and_then(|r| r.items.iter_mut().find(|i| i.id == n))
						{
							item.comment = Some(value);
						}
					});
				});
				ui.append(panel, field);
				ui.focus(field);
			}
			let label = if item.comment.is_some() {
				"Удалить"
			} else {
				"Снять согласие"
			};
			button(ui, controls, id, label, label, Action::Remove(n));
		},
		Panel::Preview => {
			let mut text = r.prefix();
			if let Some(s) = live
				&& let Some(field) = s.doc().focus().and_then(|k| s.doc().get(k))
			{
				text.push_str(
					field
						.props()
						.get("text")
						.and_then(|v| v.as_str())
						.unwrap_or_default(),
				);
			}
			ui.add_class(quote, "preview");
			ui.set_text(quote, &text);
		},
		Panel::Closed => return,
	}
	button(ui, controls, id, "Свернуть", "Свернуть без отправки", Action::Show(Panel::Closed));
	ui.append(panel, controls);
}

pub(super) fn pending(app: &Tern, id: u64) -> bool {
	let Some(pane) = app.session.pane(id) else {
		return false;
	};
	let Some(r) = &pane.feedback else {
		return false;
	};
	let Some(term) = pane.term.as_ref() else {
		return false;
	};
	!r.items.is_empty()
		&& term
			.screen()
			.surfaces()
			.live()
			.is_some_and(|s| s.key() == r.key)
		&& app
			.stage
			.surfaces(id)
			.and_then(|v| v.live(term))
			.is_some_and(|v| v.wants_phone_newline(&app.ui))
}

pub(super) fn submit(app: &mut Tern, id: u64, ctrl: bool) {
	if app.session.focus_id() != Some(id) || !pending(app, id) {
		return;
	}
	let Some(pane) = app.session.pane_mut(id) else {
		return;
	};
	if pane.unsendable() || pane.handing_over() {
		return;
	}
	let (Some(r), Some(term)) = (pane.feedback.as_mut(), pane.term.as_mut()) else {
		return;
	};
	let Some(views) = app.stage.surfaces_only_mut(id) else {
		return;
	};
	if views.unsent() {
		return;
	}
	let Some(view) = views.live_mut(term) else {
		return;
	};
	let Some(surface) = term.screen().surfaces().live() else {
		return;
	};
	let Some(draft) = view.draft(&app.ui, surface) else {
		return;
	};
	if surface.doc().focus() != Some(draft.node.as_str()) {
		return;
	}
	// Insert, never replace: replacing the draft would destroy OMP's rich media
	// atoms.
	let prefix = r.prefix();
	let event = serde_json::json!({"ev":"edit", "sf":surface.id(), "id":draft.node,
		"from":0, "to":0, "text":prefix, "len":draft.text.encode_utf16().count(),
		"cursor":prefix.encode_utf16().count() + draft.text.encode_utf16().count()});
	term.respond(|s| s.surface_event(&event));
	r.items.clear();
	r.panel = Panel::Closed;
	r.dirty = true;
	composer::send_review_enter(app, id, ctrl);
}

#[cfg(test)]
mod tests {
	use stencil_term::surface::part;

	use super::*;
	use crate::{session::Session, settings::Settings};

	fn chat() -> (Tern, u64, Source) {
		let settings = Settings { shell: "/bin/sh".into(), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(560., 780., 1.);
		let id = app.session.focus_id().unwrap();
		let screen = app
			.session
			.pane_mut(id)
			.unwrap()
			.term
			.as_mut()
			.unwrap()
			.screen_mut();
		screen.feed(b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[\"edit\",\"send\"]}\x1b\\");
		screen.feed(b"\x1b_tsp;o;{\"id\":\"review\",\"mode\":\"inline\",\"chat\":true}\x1b\\");
		let frame = serde_json::json!({"sf":"review","s":1,"ops":[
			["add","main","review",null,{"id":"main","k":"col","c":[
				{"id":"a","k":"text","p":{"chatPart":"reply","text":"Use SQLite. Other text."}}
			]}],
			["add","dock","review",null,{"id":"dock","k":"col","c":[
				{"id":"col","k":"col","p":{"composerPart":"composer","role":"omp.editor"},"c":[
					{"id":"chips","k":"row","p":{"composerPart":"attachments","role":"omp.composer.chips","hidden":true,"wrap":true}},
					{"id":"ed","k":"editor","p":{"text":"Draft","cursor":5,"sendable":true}}
				]}
			]}],["focus","ed"]
		]});
		screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
		let surface = screen.surfaces().live().unwrap();
		assert!(part::in_prompt_composer(surface.doc(), surface.doc().get("ed").unwrap()));
		let source = Source {
			key:     surface.key(),
			surface: "review".into(),
			text:    "Use SQLite.".into(),
			ranges:  vec![TextRange { node: "a".into(), from: 0, to: 11, ..Default::default() }],
		};
		draw(&mut app);
		(app, id, source)
	}

	fn draw(app: &mut Tern) {
		app.render();
		for _ in 0..4 {
			let t = app.ui.now + 50.;
			stencil_window::Doc::tick(app, t);
			stencil_window::update(app, t);
		}
		app.stage.reclaim_terms(&mut app.session);
	}

	#[test]
	fn feedback_selection_menu_marks_a_single_word() {
		use stencil_ui::{InputEvent, Modifiers, Pointer, PointerButton};

		let (mut app, id, _) = chat();
		let click = |app: &mut Tern, x, y, clicks| {
			let (button, pointer, mods) =
				(PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
			for event in [
				InputEvent::PointerMove { x, y, pointer, mods },
				InputEvent::PointerDown { x, y, button, clicks, pointer, mods },
				InputEvent::PointerUp { x, y, button, pointer, mods },
			] {
				app.ui.handle_input(event);
				app.drain_deferred();
				app.ui.dispatch_pending();
			}
			draw(app);
		};
		let reply = app.ui.query_all("[data-id='a']").unwrap()[0];
		let rect = app.ui.rect_now(reply).raw();
		click(&mut app, rect.x + 9., rect.center().y, 2);
		let selected = super::super::read::selection(&app, id);
		assert_eq!(selected.as_deref(), Some("Use"));
		let agree = app
			.ui
			.query_all(".mi")
			.unwrap()
			.into_iter()
			.find(|&el| app.ui.text_content(el).contains("Согласен"))
			.expect("selection action");
		let at = app.ui.rect_now(agree).raw().center();
		click(&mut app, at.x, at.y, 1);
		let notes = &app.session.pane(id).unwrap().notes.list;
		assert_eq!(notes.len(), 1);
		let range = &notes[0].ranges[0];
		assert_eq!((range.node.as_str(), range.from, range.to), ("a", 0, 3));
		assert!(!app.ui.query_all(".sf-note-badge").unwrap().is_empty());
		assert!(pending(&app, id));
	}

	#[test]
	fn feedback_targets_only_marked_text_and_toggles_before_submit() {
		let (mut app, id, source) = chat();
		add(&mut app, id, source.clone(), true);
		draw(&mut app);
		let pane = app.session.pane(id).unwrap();
		let prompt = pane.feedback.as_ref().unwrap().prefix();
		assert!(prompt.contains("> Use SQLite.\n"));
		assert!(!prompt.contains("Other text"));
		assert!(prompt.contains("не означает несогласия"));
		assert_eq!(pane.notes.list[0].ranges, source.ranges);
		assert!(pending(&app, id));
		let chip = app.ui.query_all(".tn-review-chips .tn-review-btn").unwrap()[0];
		assert!(app.ui.rect_now(chip).raw().w > 40.);
		add(&mut app, id, source, true);
		draw(&mut app);
		assert!(!pending(&app, id));
		assert!(app.session.pane(id).unwrap().notes.list.is_empty());
		assert!(app.ui.query_all(".tn-review-chips").unwrap().is_empty());
	}

	#[test]
	fn feedback_collapses_without_overwriting_draft_and_scrolls() {
		let (mut app, id, mut source) = chat();
		add(&mut app, id, source.clone(), false);
		draw(&mut app);
		let field = app.ui.query_all(".tn-review-panel textarea").unwrap()[0];
		assert_eq!(app.ui.focused(), Some(field));
		app.ui
			.handle_input(stencil_ui::InputEvent::Text("Только локально".into()));
		app.ui.dispatch_pending();
		app.drain_deferred();
		let screen = app
			.session
			.pane_mut(id)
			.unwrap()
			.term
			.as_mut()
			.unwrap()
			.screen_mut();
		let media = serde_json::json!({"sf":"review","s":2,"ops":[
			["set","chips",{"hidden":false}],
			["add","image","chips",null,{"id":"image","k":"card","p":{"kind":"image","role":"omp.composer.chip","title":"#1"}}]
		]});
		screen.feed(format!("\x1b_tsp;f;{media}\x1b\\").as_bytes());
		action(&mut app, id, Action::Show(Panel::Closed));
		for n in 1..7 {
			source.ranges[0].from = n;
			source.text = format!("Длинное предложение {n}");
			add(&mut app, id, source.clone(), true);
		}
		action(&mut app, id, Action::Show(Panel::Preview));
		draw(&mut app);
		let row = app.ui.query_all(".tn-review-row").unwrap()[0];
		assert!(app.ui.scroll_size(row).w > app.ui.rect_now(row).raw().w);
		let image = first(&app.ui, row, "[data-id='image']").expect("image in shared strip");
		let chip = first(&app.ui, row, ".tn-review-btn").unwrap();
		let a = app.ui.rect_now(image).raw();
		let b = app.ui.rect_now(chip).raw();
		assert!(a.w > 0. && b.w > 80. && a.y < b.bottom() && b.y < a.bottom(), "{a:?} {b:?}");
		let preview = app.ui.query_all(".tn-review-quote.preview").unwrap()[0];
		assert!(
			app.ui
				.text_content(preview)
				.ends_with("Только локально\n\nDraft")
		);
		let pane = app.session.pane(id).unwrap();
		assert!(
			pane
				.feedback
				.as_ref()
				.unwrap()
				.prefix()
				.contains("> Use SQLite.\n\nТолько локально")
		);
		let surface = pane
			.term
			.as_ref()
			.unwrap()
			.screen()
			.surfaces()
			.live()
			.unwrap();
		assert_eq!(surface.doc().get("ed").unwrap().props()["text"], "Draft");
		submit(&mut app, id, false);
		draw(&mut app);
		assert!(!pending(&app, id));
		assert_eq!(app.session.pane(id).unwrap().notes.list.len(), 7);
	}
}
