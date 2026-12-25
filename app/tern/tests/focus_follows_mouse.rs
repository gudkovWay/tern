//! Desktop focus-follows-mouse across split panes, including browser panes
//! whose native web views consume pointer motion directly.
#![cfg(desktop)]

use stencil_harness::{Session, Viewport};
use stencil_window::Json;
use tern::view::Tern;

/// Runs control line `line`; panics on an error.
fn run(session: &mut Session<Tern>, line: &str) -> Option<Json> {
	let (result, _) = session.control(line);
	result.unwrap_or_else(|e| panic!("{line}: {e}"))
}

#[test]
fn hover_autofocus_switches_between_left_pane_and_right_browser_webview() {
	let dir = tempfile::tempdir().expect("shots");
	let mut session = Session::<Tern>::new(Vec::new()).expect("a GPU and a boot");
	let viewport = Viewport { width: 1200.0, height: 700.0, scale: 2.0 };
	session
		.open("hover-browser", dir.path().to_path_buf(), viewport, false, "")
		.expect("tern boots");
	for line in ["ready", "layout tiles", "browser open https://example.com/", "wait 600"] {
		run(&mut session, line);
	}

	let panes = session
		.app()
		.session
		.tab()
		.expect("active tab")
		.root
		.leaves();
	assert_eq!(panes.len(), 2, "expected left terminal pane and right browser pane");
	let left_id = panes[0];
	let right_id = panes[1];

	let pane_nodes = |session: &mut Session<Tern>| {
		let ui = &session.app().ui;
		let mut all: Vec<_> = ui
			.query_all(".tn-pane:not(.off)")
			.expect("panes")
			.into_iter()
			.map(|n| (n, ui.rect_now(n).raw()))
			.collect();
		assert_eq!(all.len(), 2);
		all.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
		(all[0], all[1])
	};
	let ((left_node, left_rect), (right_node, right_rect)) = pane_nodes(&mut session);
	let (left_c, right_c) = (left_rect.center(), right_rect.center());

	// Start focused on the left pane.
	run(&mut session, &format!("click {} {}", left_c.x, left_c.y));
	run(&mut session, "wait 50");
	assert_eq!(session.app().session.focus_id(), Some(left_id));
	assert!(session.app().ui.has_class(left_node, "on"));
	assert!(!session.app().ui.has_class(right_node, "on"));

	// Moving the mouse onto the right browser pane's native webview focuses it
	// and blurs any DOM focus left inside the left pane.
	run(
		&mut session,
		&format!(
			"webview \".tn-pane.web .kit-web-page\" pointer-move {} {}",
			right_c.x.round(),
			right_c.y.round()
		),
	);
	run(&mut session, "wait 50");
	assert_eq!(
		session.app().session.focus_id(),
		Some(right_id),
		"hovering the right browser webview must focus the right pane"
	);
	assert!(session.app().ui.has_class(right_node, "on"));
	assert!(!session.app().ui.has_class(left_node, "on"));
	assert!(
		session
			.app()
			.ui
			.focused()
			.is_none_or(|f| session.app().ui.closest(f, ".tn-pane") != Some(left_node)),
		"switching focus to the right browser pane must not leave DOM focus in the left pane"
	);

	// Keyboard focus back to the left pane while the cursor stays stationary
	// over the right webview must not steal focus back.
	run(&mut session, "focus left");
	run(&mut session, "wait 50");
	assert_eq!(session.app().session.focus_id(), Some(left_id));
	run(
		&mut session,
		&format!(
			"webview \".tn-pane.web .kit-web-page\" pointer-move {} {}",
			right_c.x.round(),
			right_c.y.round()
		),
	);
	run(&mut session, "wait 50");
	assert_eq!(
		session.app().session.focus_id(),
		Some(left_id),
		"stationary cursor over right webview must not steal keyboard focus"
	);

	// Nudging the cursor inside the right webview re-focuses the right pane.
	run(
		&mut session,
		&format!(
			"webview \".tn-pane.web .kit-web-page\" pointer-move {} {}",
			(right_c.x + 6.0).round(),
			right_c.y.round()
		),
	);
	run(&mut session, "wait 50");
	assert_eq!(session.app().session.focus_id(), Some(right_id));
	assert!(session.app().ui.has_class(right_node, "on"));

	// Moving back onto the left pane returns focus to it.
	run(&mut session, &format!("move {} {}", left_c.x, left_c.y));
	run(&mut session, "wait 50");
	assert_eq!(session.app().session.focus_id(), Some(left_id));
	assert!(session.app().ui.has_class(left_node, "on"));
	assert!(!session.app().ui.has_class(right_node, "on"));

	// Pressing in an unfocused pane and releasing outside its body must not
	// leave stale press state blocking subsequent focus-follows-mouse moves.
	run(&mut session, "focus right");
	run(&mut session, "wait 50");
	assert_eq!(session.app().session.focus_id(), Some(right_id));
	run(&mut session, &format!("down {} {}", left_c.x, left_c.y));
	run(&mut session, "move 4 4");
	run(&mut session, "up 4 4");
	run(&mut session, "wait 50");
	assert_eq!(session.app().session.focus_id(), Some(left_id));
	run(
		&mut session,
		&format!(
			"webview \".tn-pane.web .kit-web-page\" pointer-move {} {}",
			(right_c.x + 12.0).round(),
			right_c.y.round()
		),
	);
	run(&mut session, "wait 50");
	assert_eq!(
		session.app().session.focus_id(),
		Some(right_id),
		"releasing a press outside the pane must not disable hover autofocus"
	);
}
