//! A chat's composer on a phone: a finger held on it lists the session's
//! agents on a menu rising out of it (Paste without agents), and folded to
//! its pill it carries what omp is doing in place of the session's name.

use serde_json::{Value, json};
use stencil_ui::NodeId;
use tern_surface::Output;

use crate::support::Pane;

/// A phone pane whose dock holds `extra` (omp's activity line, its pill, its
/// tray) before the composer, whose bar holds the usage.
fn phone(extra: Vec<Value>) -> Pane {
	let mut p = Pane::new();
	p.phone = true;
	let mut dock = extra;
	dock.push(json!({"id": "g", "k": "col", "c": [
		{"id": "n", "k": "col", "p": {"role": "omp.editor"}, "c": [
			{"id": "n.input", "k": "editor", "p": {"text": ""}},
			{"id": "n.bar", "k": "row", "p": {"role": "omp.composer.bar"}, "c": [
				{"id": "n.usage", "k": "text", "p": {"role": "omp.composer.usage", "text": "$0.37"}},
			]},
		]},
	]}));
	p.frame(json!([
		["add", "main", "s1", null, {"id": "main", "k": "col"}],
		["add", "dock", "s1", null, {"id": "dock", "k": "col", "c": dock}],
		["focus", "n.input"],
	]));
	p.sync();
	p.sync();
	p
}

/// omp's tray with a card per agent in `agents` (id, status), which opens the
/// hub on `agents.open` (`hub`).
fn tray(agents: &[(&str, &str)]) -> Value {
	let mut node = old_tray(agents);
	node["p"]["hub"] = json!(true);
	node
}

/// [`tray`] as an omp from before its tray opened the hub sends it.
fn old_tray(agents: &[(&str, &str)]) -> Value {
	let cards: Vec<Value> = agents
		.iter()
		.map(|(id, status)| {
			json!({"id": id, "k": "col", "p": {"role": "omp.tray.card", "item": "agent", "ref": id,
				"status": status}, "c": [
				{"id": format!("{id}.name"), "k": "text", "p": {"role": "omp.tray.name", "text": id}},
			]})
		})
		.collect();
	json!({"id": "tray", "k": "col", "p": {"role": "omp.tray"}, "c": cards})
}

/// omp's running-work pill, its agents segment opening the hub.
fn pill() -> Value {
	json!({"id": "hud", "k": "row", "p": {"role": "omp.hud"}, "c": [
		{"id": "hud.pill", "k": "row", "p": {"role": "omp.hud.pill"}, "c": [
			{"id": "seg", "k": "row", "p": {"role": "omp.hud.seg", "actions": {"click": "agents.open"}}, "c": [
				{"id": "seg.icon", "k": "icon", "p": {"name": "users"}},
				{"id": "seg.count", "k": "text", "p": {"text": "2"}},
			]},
		]},
	]})
}

/// omp's activity line while a turn runs: its status column holding the
/// working row (the turn's time, what it does).
fn activity() -> Value {
	json!({"id": "act", "k": "row", "p": {"role": "omp.hud.activity"}, "c": [
		{"id": "act.status", "k": "col", "p": {"role": "omp.hud.status"}, "c": [
			{"id": "w", "k": "row", "p": {"role": "omp.working"}, "c": [
				{"id": "w.age", "k": "elapsed", "p": {"age": 2400}},
				{"id": "w.label", "k": "shimmer", "p": {"role": "omp.working.label", "text": "Waiting on agents"}},
			]},
		]},
	]})
}

/// A menu a hold raised: the node it is for, its rows' actions, and what it
/// rises out of.
struct Held {
	node: String,
	acts: Vec<String>,
	from: Option<NodeId>,
}

/// Holds the composer's bar and lifts; the menu that raised, if one did, and
/// whether the field's menu (Paste) was asked for.
fn hold(p: &mut Pane) -> (Option<Held>, bool) {
	let at = p.middle(p.el("n.usage").expect("usage drawn"));
	p.view.take();
	p.hold_at(at);
	p.lift(at);
	let out = p.view.take();
	let paste = out.iter().any(|o| matches!(o, Output::FieldMenu { .. }));
	let held = out.into_iter().find_map(|o| match o {
		Output::Menu { node, items, from, .. } => {
			Some(Held { node, acts: items.into_iter().map(|i| i.act).collect(), from })
		},
		_ => None,
	});
	(held, paste)
}

/// The agents a menu lists to jump to, in order.
fn listed(held: &Held) -> Vec<&str> {
	held
		.acts
		.iter()
		.filter_map(|a| a.strip_prefix("agent:open:"))
		.collect()
}

/// Lets the pane have the keys (`focused`) or lose them, and the fold land.
fn focus(p: &mut Pane, focused: bool) {
	p.focused = focused;
	p.sync();
	p.now += 400.0;
	p.app.ui.update(p.now);
	p.sync();
}

/// Whether `el` shows, its middle inside `outer`'s box, top to bottom.
fn inside(p: &mut Pane, el: NodeId, outer: NodeId) -> bool {
	let (a, b) = (p.app.ui.rect(el).raw(), p.app.ui.rect(outer).raw());
	let mid = a.center().y;
	a.h > 0.0 && b.y <= mid && mid <= b.bottom()
}

#[test]
fn holding_the_composer_lists_the_agents_running_first_on_a_menu_rising_out_of_it() {
	let mut p =
		phone(vec![tray(&[("a", "running"), ("b", "failed"), ("c", "running"), ("d", "done")])]);
	let composer = p.el("n").expect("composer drawn");
	let (held, paste) = hold(&mut p);
	let held = held.expect("a menu");
	assert!(!paste, "a hold that lists the agents is no Paste");
	assert_eq!(held.from, Some(composer), "it rises out of the composer");
	assert_eq!(listed(&held), ["a", "c", "b", "d"], "running ones first");
	assert_eq!(held.node, "tray", "All agents… opens the hub through the tray");
	assert!(held.acts.iter().any(|a| a == "agents.open"));
}

#[test]
fn the_hold_lists_six_agents_and_leaves_the_rest_to_the_hub() {
	let ids = ["x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8"];
	let agents: Vec<(&str, &str)> = ids.iter().map(|id| (*id, "done")).collect();
	let mut p = phone(vec![tray(&agents)]);
	let held = hold(&mut p).0.expect("a menu");
	assert_eq!(listed(&held), ids[..6]);
	assert!(held.acts.iter().any(|a| a == "agents.open"));
}

#[test]
fn all_agents_opens_omps_hub_through_its_tray() {
	let mut p = phone(vec![tray(&[("a", "running")])]);
	p.view.take();
	assert!(p.view.open_hub(&mut p.app.ui));
	p.sync();
	let opened = p.view.take().into_iter().any(|o| match o {
		Output::Event(e) => e["id"] == "tray" && e["act"] == "agents.open",
		_ => false,
	});
	assert!(opened);
}

#[test]
fn an_older_omps_tray_opens_no_hub_so_the_hold_lists_every_agent() {
	let ids = ["x1", "x2", "x3", "x4", "x5", "x6", "x7", "x8"];
	let agents: Vec<(&str, &str)> = ids.iter().map(|id| (*id, "done")).collect();
	let mut p = phone(vec![old_tray(&agents)]);
	let held = hold(&mut p).0.expect("a menu");
	assert_eq!(listed(&held), ids);
	assert!(!held.acts.iter().any(|a| a == "agents.open"), "no All agents… that would do nothing");
}

#[test]
fn on_an_older_omps_tray_all_agents_raises_the_list_out_of_the_composer() {
	let mut p = phone(vec![old_tray(&[("a", "running"), ("b", "done")])]);
	let composer = p.el("n").expect("composer drawn");
	p.view.take();
	assert!(p.view.has_hub());
	assert!(p.view.open_hub(&mut p.app.ui));
	let menu = p.view.take().into_iter().find_map(|o| match o {
		Output::Menu { items, from, .. } => Some((items, from)),
		_ => None,
	});
	let (items, from) = menu.expect("the list, now");
	assert_eq!(from, Some(composer));
	let acts: Vec<&str> = items.iter().map(|i| i.act.as_str()).collect();
	assert!(acts.contains(&"agent:open:a") && acts.contains(&"agent:open:b"));
}

#[test]
fn on_an_older_omps_tray_kill_goes_through_the_agents_card() {
	let mut p = phone(vec![old_tray(&[("a", "running")])]);
	p.view.take();
	assert!(p.view.kill("a"));
	let killed = p.view.take().into_iter().any(|o| match o {
		Output::Event(e) => e["id"] == "tray" && e["act"] == "tray.kill" && e["value"] == "a",
		_ => false,
	});
	assert!(killed, "omp's tray kills the agent its value names");
}

#[test]
fn on_a_tray_host_without_agents_there_is_no_way_in_and_the_hold_asks_for_paste() {
	let mut p = phone(vec![tray(&[])]);
	assert!(!p.view.has_hub());
	let (held, paste) = hold(&mut p);
	assert!(held.is_none());
	assert!(paste);
}

#[test]
fn with_omps_pill_the_hold_opens_the_hub_on_its_agents_segment() {
	let mut p = phone(vec![pill()]);
	let held = hold(&mut p).0.expect("a menu");
	assert_eq!(held.node, "seg");
	assert!(held.acts.iter().any(|a| a == "agents.open"));
}

#[test]
fn without_agents_the_hold_asks_for_paste() {
	let mut p = phone(Vec::new());
	let (held, paste) = hold(&mut p);
	assert!(held.is_none());
	assert!(paste);
}

#[test]
fn the_hud_todo_popover_fits_the_phone_and_tracks_resizes_while_open() {
	let mut line = activity();
	line["c"].as_array_mut().expect("activity children").push(json!({
		"id": "todo", "k": "checklist", "p": {"mode": "hud", "role": "omp.hud.todo",
			"phases": [{"id": "0", "title": "Plan", "items": [
				{"id": "0.0", "text": "Finish the remaining shots and review the whole cut", "status": "active"},
			]}]},
	}));
	let mut p = phone(vec![line]);
	p.app.ui.set_viewport(400.0, 870.0, 3.0);
	p.app.ui.set_style(p.host, "height:600px".to_owned());
	focus(&mut p, false);
	let todo = p.el("todo").expect("todo");
	let pill = p.child(todo, "sf-ck-pill");
	let at = p.middle(pill);
	p.tap_at(at);
	p.sync();
	let pop = p.child(todo, "sf-ck-pop");
	for width in [400.0, 320.0, 800.0] {
		p.app.ui.set_viewport(width, 870.0, 3.0);
		p.sync();
		p.pass(400.0);
		let r = p.app.ui.rect(pop).raw();
		let b = p.app.ui.rect(pill).raw();
		assert!(r.h > 0.0 && r.bottom() <= b.y, "open over its pill: {r:?} {b:?}");
		assert!(r.x >= 7.5 && r.right() <= width - 7.5, "inside {width}: {r:?}");
		assert!((r.w - (width - 16.0).min(360.0)).abs() < 0.5, "use the room: {r:?}");
		if width > 400.0 {
			assert!((r.right() - b.right()).abs() < 0.5, "back at the pill: {r:?} {b:?}");
		}
	}
}

/// Folded, omp's status shows in the pill, not over it: it stays there as
/// omp updates it, the line it left takes no room, and it goes back over
/// the composer once the composer opens again.
#[test]
fn folded_the_pill_carries_omps_status_and_open_the_composer_gives_it_back() {
	let mut p = phone(vec![activity()]);
	let (composer, line, status) = (
		p.el("n").expect("composer"),
		p.el("act").expect("activity line"),
		p.el("act.status").expect("status"),
	);
	assert!(!inside(&mut p, status, composer), "open, it stands over the composer");

	focus(&mut p, false);
	assert!(inside(&mut p, status, composer), "folded, it shows in the pill");
	assert_eq!(p.app.ui.rect(line).raw().h, 0.0, "the line it left takes no room");
	p.frame(json!([["set", "w.label", {"text": "Reading credits"}]]));
	p.sync();
	assert!(inside(&mut p, status, composer), "omp's next words stay in the pill");

	focus(&mut p, true);
	assert!(!inside(&mut p, status, composer), "open again, back over the composer");
	assert!(inside(&mut p, status, line), "in its own line");
}
