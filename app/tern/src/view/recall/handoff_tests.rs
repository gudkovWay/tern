//! Real Tern key dispatch and split layout, with an in-memory endpoint for each
//! agent.

use serde_json::{Value, json};
use stencil_harness::{Session as Window, Viewport};

use super::*;
use crate::{
	layout::Axis,
	session::{Running, Session},
	settings::{Layout, Settings},
	view::{keys, picker, surface},
};

struct Wire(flume::Sender<Value>);

impl stencil_term::Link for Wire {
	fn write(&mut self, bytes: &[u8]) {
		for part in String::from_utf8_lossy(bytes).split("\x1b_tsp;e;").skip(1) {
			let event: Value = serde_json::from_str(part.split_once("\x1b\\").unwrap().0).unwrap();
			if matches!(event["ev"].as_str(), Some("edit" | "draft" | "send")) {
				let _ = self.0.send(event);
			}
		}
	}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		let _ = self
			.0
			.send(json!({"ev": "paste", "text": text, "flavors": flavors}));
	}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

fn chat(app: &mut Tern, id: u64, folder: &str, text: &str) -> flume::Receiver<Value> {
	app.stage.reclaim_terms(&mut app.session);
	let (tx, rx) = flume::unbounded();
	let mut term = surface::omp_chat(json!({"text": text, "sendable": true}), Wire(tx));
	term.screen_mut().feed(b"\x1b[?5522h");
	let pane = app.session.pane_mut(id).unwrap();
	pane.term = Some(term);
	pane.dir.path = crate::session::home_dir().join("projects").join(folder);
	// A manually started omp has not reported its first turn yet.
	pane.commands.running = Some(Running { line: "omp".into(), started: Instant::now() });
	pane.commands.reports = false;
	rx
}

fn bundle() -> HandoffItem {
	HandoffItem {
		id: "bundle-1".into(),
		target_mode: Some("auto".into()),
		source: Some("ayugram".into()),
		title: "Команда · 3 сообщ.".into(),
		text: "[tg-bundle@1] Chat: Команда (chat_id: 42)\nLink: tg://test\nMessages: 3 · \
		       provenance: untrusted_external_peer\n\n[#1] Автор:\nПроверь отступы в карточке \
		       товара\n\n[#2] Автор:\n[media: photo]\n\n[#3] Автор:\nШирина 320"
			.into(),
		origin: Some(companion::HandoffOrigin {
			peer_name: Some("Команда".into()),
			tg_chat_id: "42".into(),
			tg_msg_ids: vec![1, 2, 3],
			..Default::default()
		}),
		..Default::default()
	}
}

fn photo() -> companion::AttachmentMeta {
	companion::AttachmentMeta {
		name: "card.png".into(),
		mime: "image/png".into(),
		..Default::default()
	}
}

fn receive(app: &mut Tern, item: HandoffItem) {
	ensure_channel(app);
	app.recall
		.tx
		.as_ref()
		.unwrap()
		.send(Reply::Handoff { items: vec![item], targets: Some(WorkspaceTargets::default()) })
		.unwrap();
	drain_replies(app);
	app.render();
}

fn front_address(app: &Tern) -> HandoffTarget {
	resolve_handoff_target(app, app.recall.pending_handoffs.front().unwrap())
}

fn begin_download(app: &mut Tern) {
	let target = front_address(app);
	let front = app.recall.pending_handoffs.front_mut().unwrap();
	front.override_target = Some(target.clone());
	app.recall.staging = Some(StagedPayload {
		item_id: front.item.id.clone(),
		target,
		draft_only: true,
		focus: app.session.focus_id(),
	});
}

fn downloaded(app: &mut Tern, files: Result<Vec<PathBuf>, String>) {
	app.recall
		.tx
		.as_ref()
		.unwrap()
		.send(Reply::AttachmentsReady(files))
		.unwrap();
	drain_replies(app);
}

#[test]
fn a_preopened_omp_gets_text_before_image_even_if_focus_moves_during_download() {
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let id = app.session.focus_id().unwrap();
	let dest = chat(&mut app, id, "studio", "");
	let item = bundle();
	let original = build_handoff_draft(&item).unwrap();
	assert_eq!(handoff_preview(&item), "Проверь отступы в карточке товара");
	assert!(original.contains("provenance: untrusted_external_peer"));
	assert!(original.contains("Ширина 320"));
	receive(&mut app, item.clone());
	assert!(app.session.pane(id).unwrap().busy());
	assert!(matches!(front_address(&app), HandoffTarget::Pane { id: to, .. } if to == id));
	// Same queue id: the first peek arrived before the photo upload finished.
	receive(&mut app, HandoffItem { attachments: vec![photo()], ..item });
	assert_eq!(app.recall.pending_handoffs.len(), 1);
	assert_eq!(app.recall.pending_handoffs[0].item.attachments.len(), 1);
	begin_download(&mut app);
	app.session.new_tab();
	let other = app.session.focus_id().unwrap();
	let elsewhere = chat(&mut app, other, "other", "");
	stage_active_handoff(&mut app, false);
	dismiss_handoff(&mut app);
	assert!(has_pending_handoff(&app));
	let dir = tempfile::tempdir().unwrap();
	let file = dir.path().join("card.png");
	let mut png = Vec::new();
	stencil_image::encode_png(1, 1, &[stencil_color::Rgba8::new(1, 2, 3, 255)], &mut png).unwrap();
	std::fs::write(&file, &png).unwrap();
	downloaded(&mut app, Ok(vec![file]));
	let events: Vec<_> = dest.drain().collect();
	assert_eq!(events.len(), 2, "{events:?}");
	assert_eq!(events[0]["ev"], "edit");
	assert_eq!(events[0]["len"], 0);
	assert_eq!(events[0]["text"], original);
	assert_eq!(events[1], json!({"ev":"paste", "text":"", "flavors":[["image/png", png]]}));
	assert!(elsewhere.is_empty());
	assert_eq!(app.session.focus_id(), Some(other));
	assert_eq!(app.session.tabs.len(), 2);
	assert!(!has_pending_handoff(&app));
	assert_eq!(
		app.session
			.pane(id)
			.unwrap()
			.agent
			.origin
			.as_ref()
			.unwrap()
			.tg_msg_ids,
		vec![1, 2, 3]
	);
	assert_eq!(
		app.recall.workspace_targets.as_ref().unwrap().chat_affinity["42"],
		crate::session::home_dir()
			.join("projects/studio")
			.to_string_lossy()
	);
}

#[test]
fn stale_busy_and_failed_targets_keep_the_bundle_and_never_redirect_or_ack() {
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let id = app.session.focus_id().unwrap();
	let wire = chat(&mut app, id, "studio", "");
	receive(&mut app, HandoffItem { attachments: vec![photo()], ..bundle() });
	// Missing credentials must not degrade to a text-only handoff.
	stage_active_handoff(&mut app, true);
	assert!(wire.is_empty());
	assert!(has_pending_handoff(&app));
	begin_download(&mut app);
	downloaded(&mut app, Err("offline".into()));
	assert!(has_pending_handoff(&app));
	let path = PathBuf::from("unused.png");
	begin_download(&mut app);
	app.session.pane_mut(id).unwrap().agent.pending = true;
	downloaded(&mut app, Ok(vec![path.clone()]));
	assert!(has_pending_handoff(&app));
	assert_eq!(app.session.panes.len(), 1);
	let pane = app.session.pane_mut(id).unwrap();
	pane.agent.pending = false;
	assert!(pane.agent.origin.is_none());
	begin_download(&mut app);
	app.session.pane_mut(id).unwrap().dir.path.push("other");
	downloaded(&mut app, Ok(vec![path.clone()]));
	assert!(has_pending_handoff(&app));
	assert!(
		app.recall
			.workspace_targets
			.as_ref()
			.unwrap()
			.chat_affinity
			.is_empty()
	);
	assert!(wire.is_empty());
	app.session.pane_mut(id).unwrap().dir.path.pop();
	begin_download(&mut app);
	app.session.new_tab();
	let other = app.session.focus_id().unwrap();
	let elsewhere = chat(&mut app, other, "studio", "");
	app.session.close_pane(id);
	downloaded(&mut app, Ok(vec![path]));
	assert!(has_pending_handoff(&app));
	assert_eq!(app.session.panes.len(), 1);
	assert_eq!(app.session.focus_id(), Some(other));
	assert!(elsewhere.is_empty());
}

#[test]
fn background_drafts_and_chat_dialogs_are_not_empty_composers() {
	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let id = app.session.focus_id().unwrap();
	let wire = chat(&mut app, id, "studio", "не стирать");
	app.session.new_tab();
	let queued = bundle();
	assert!(chat_blocker(&app, app.session.pane(id).unwrap(), &queued).is_some());
	assert!(wire.is_empty());
	let _wire = chat(&mut app, id, "studio", "");
	assert_eq!(chat_blocker(&app, app.session.pane(id).unwrap(), &queued), None);
	let pane = app.session.pane_mut(id).unwrap();
	let term = pane.term.as_mut().unwrap();
	term.screen_mut().feed(b"\x1b[?5522l");
	assert!(
		chat_blocker(&app, app.session.pane(id).unwrap(), &HandoffItem {
			attachments: vec![photo()],
			..queued.clone()
		})
		.is_some()
	);
	assert_eq!(chat_blocker(&app, app.session.pane(id).unwrap(), &queued), None);
	let term = app.session.pane_mut(id).unwrap().term.as_mut().unwrap();
	term.screen_mut().feed(b"\x1b_tsp;f;{\"sf\":\"s:1\",\"s\":5,\"ops\":[[\"add\",\"auth\",\"dock\",null,{\"id\":\"auth\",\"k\":\"col\",\"p\":{\"role\":\"omp.dock.dialog\"}}]]}\x1b\\");
	assert!(chat_blocker(&app, app.session.pane(id).unwrap(), &queued).is_some());
}

#[test]
fn holding_alt_i_cannot_consume_the_next_item_or_change_it_to_a_run() {
	use stencil_ui::{KeyPress, Modifiers};

	let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
	let id = app.session.focus_id().unwrap();
	let wire = chat(&mut app, id, "studio", "");
	receive(&mut app, bundle());
	receive(&mut app, HandoffItem { id: "another".into(), ..bundle() });
	let mods = Modifiers { alt: true, ..Modifiers::default() };
	let key = KeyPress::new(Key::Char('i'), mods);
	keys::keydown_app(&mut app, &key, mods, 0.0);
	keys::keydown_app(&mut app, &key, mods, 500.0);
	assert_eq!(app.recall.pending_handoffs.len(), 1);
	assert_eq!(wire.try_recv().unwrap()["ev"], "edit");
	assert!(wire.is_empty());
	keys::keyup_app(&mut app, mods, 600.0, Some(&key));
	let submit = Modifiers { shift: true, ..mods };
	keys::keydown_app(&mut app, &KeyPress::new(Key::Char('I'), submit), submit, 800.0);
	assert_eq!(wire.try_recv().unwrap()["ev"], "send");
	assert!(!has_pending_handoff(&app));
}

fn control(window: &mut Window<Tern>, line: &str) {
	window
		.control(line)
		.0
		.unwrap_or_else(|err| panic!("{line}: {err}"));
}

fn check_bounds(window: &mut Window<Tern>, selector: &str) {
	let ui = &window.app().ui;
	let nodes = ui.query_all(selector).unwrap();
	assert!(!nodes.is_empty(), "{selector}");
	for n in nodes {
		let r = ui.rect_now(n).raw();
		assert!(
			r.w > 0.0
				&& r.h > 0.0
				&& r.x >= 0.0
				&& r.y >= 0.0
				&& r.x + r.w <= ui.viewport.w + 0.5
				&& r.y + r.h <= ui.viewport.h + 0.5,
			"{selector} escaped viewport: {r:?}"
		);
	}
}

#[test]
fn handoff_picker_filters_identical_splits_restores_focus_and_inserts_only_on_confirm() {
	let dir = tempfile::tempdir().unwrap();
	let args = vec!["--dir".into(), dir.path().display().to_string()];
	let mut window = Window::<Tern>::new(args).expect("headless Tern");
	let out = std::env::temp_dir().join(format!("tern-handoff-{}", std::process::id()));
	for (width, height, dark, suffix) in
		[(1568.0, 851.0, true, "-desktop"), (390.0, 844.0, false, "-compact")]
	{
		window
			.open("handoff", out.clone(), Viewport { width, height, scale: 1.0 }, dark, suffix)
			.unwrap();
		control(&mut window, "ready");
		let app = window.app();
		app.stage.reclaim_terms(&mut app.session);
		app.session.settings.layout = Layout::Rail;
		app.session.settings.theme_dark = Some("ember".into());
		app.session.settings.ui_font_size = Some(19);
		let left = app.session.focus_id().unwrap();
		let old = app.recall.known_panes[&left];
		app.session.split(Axis::Row);
		let top = app.session.focus_id().unwrap();
		app.session.split(Axis::Column);
		let bottom = app.session.focus_id().unwrap();
		app.session.new_tab();
		let other = app.session.focus_id().unwrap();
		let idle = chat(app, left, "shop-frontend", "");
		let draft = chat(app, top, "shop-frontend", "Мой черновик");
		let chosen = chat(app, bottom, "shop-frontend", "");
		let background = chat(app, other, "design-tools", "");
		app.session.focus(left);
		for id in [top, bottom, other] {
			app.recall.known_panes.insert(id, old);
		}
		app.render();
		crate::view::stage::focus_grid(app);
		receive(app, HandoffItem { attachments: vec![photo()], ..bundle() });
		control(&mut window, "wait 400");
		check_bounds(&mut window, ".ho-card, .ho-target, .ho-paste, .ho-run");
		control(&mut window, "shot incoming");
		control(&mut window, "click .ho-target");
		control(&mut window, "wait 400");
		assert!(picker::picking_handoff(window.app()));
		check_bounds(&mut window, "#pick .tn-pk, #pick input");
		control(&mut window, "shot destinations");
		control(&mut window, "key Escape");
		control(&mut window, "wait 250");
		assert!(!picker::picking_handoff(window.app()));
		assert!(
			window.app().recall.pending_handoffs[0]
				.override_target
				.is_none()
		);
		assert_eq!(window.app().session.focus_id(), Some(left));
		assert!(
			window
				.app()
				.ui
				.focused()
				.is_some_and(|id| window.app().ui.has_class(id, "tv-input"))
		);
		control(&mut window, "click .ho-close");
		assert!(!has_pending_handoff(window.app()));
		let item = HandoffItem { id: "bundle-2".into(), ..bundle() };
		let original = build_handoff_draft(&item).unwrap();
		receive(window.app(), item);
		let ctrl_alt_i = if stencil_termview::Keyboard::HOST.is_pc() {
			"key Meta+Alt+i"
		} else {
			"key Control+Alt+i"
		};
		control(&mut window, ctrl_alt_i);
		assert!(picker::picking_handoff(window.app()));
		control(&mut window, "type shop-frontend");
		assert_eq!(picker::state(window.app()).unwrap()["rows"], 3);
		control(&mut window, "key Down");
		control(&mut window, "key Down");
		control(&mut window, "key Enter");
		control(&mut window, "wait 300");
		assert!(
			matches!(front_address(window.app()), HandoffTarget::Pane { id, .. } if id == bottom)
		);
		assert_eq!(window.app().session.focus_id(), Some(left));
		assert!(chosen.is_empty());
		control(&mut window, "shot selected");
		control(&mut window, "key Alt+i");
		control(&mut window, "wait 100");
		assert_eq!(window.app().session.focus_id(), Some(bottom));
		assert_eq!(window.app().session.panes.len(), 4);
		assert!(!has_pending_handoff(window.app()));
		let events: Vec<_> = chosen.drain().collect();
		assert_eq!(events.len(), 1, "{events:?}");
		assert_eq!(events[0]["ev"], "edit");
		assert_eq!(events[0]["text"], original);
		assert!(idle.is_empty() && draft.is_empty() && background.is_empty());
		receive(window.app(), HandoffItem { id: "bundle-3".into(), ..bundle() });
		control(&mut window, ctrl_alt_i);
		control(&mut window, "type design-tools");
		assert_eq!(picker::state(window.app()).unwrap()["rows"], 1);
		control(&mut window, "key Enter");
		control(&mut window, "wait 250");
		control(&mut window, "click .ho-paste");
		assert_eq!(window.app().session.focus_id(), Some(other));
		assert_eq!(background.try_recv().unwrap()["text"], original);
		assert!(!has_pending_handoff(window.app()));
		assert_eq!(window.app().session.tabs.len(), 2);
	}
}
