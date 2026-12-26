//! End-to-end tests for `tern open --no-focus` and `OpenRequest` (`pane`,
//! `no_focus`) delivered to `tern.route.open` window plugins.
#![cfg(unix)]

use std::{
	path::{Path, PathBuf},
	process::{Child, Command, Output},
	thread,
	time::{Duration, Instant},
};

use serde_json::{Value, json};
use tern::{
	daemon::{
		client::{Client, Welcome},
		open::{Place, Request, Target},
	},
	plugins,
	session::Session,
	settings::Settings,
	view::{Tern, open as view_open},
};

use crate::{checkout, daemon::clear_socket};

/// A real `tern daemon` on a temporary socket, cleaned up on drop.
struct Daemon {
	child:  Child,
	socket: PathBuf,
}

impl Drop for Daemon {
	fn drop(&mut self) {
		let _ = self.child.kill();
		let _ = self.child.wait();
		clear_socket(&self.socket);
	}
}

fn start_daemon(name: &str) -> Daemon {
	let socket = std::env::temp_dir().join(format!(
		"tern-open-no-focus-{name}-{}.sock",
		std::process::id()
	));
	let _ = std::fs::remove_file(&socket);
	let _ = std::fs::remove_file(socket.with_added_extension("state"));
	let child = Command::new(checkout::tern())
		.args(["daemon", "--socket"])
		.arg(&socket)
		.env("SHELL", "/bin/sh")
		.spawn()
		.expect("daemon starts");
	Daemon { child, socket }
}

fn connect(socket: &Path) -> (Client, Welcome) {
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		match Client::connect_to(socket) {
			Ok(attached) => return attached,
			Err(error) if Instant::now() >= deadline => {
				panic!("no daemon on {}: {error}", socket.display())
			},
			Err(_) => thread::sleep(Duration::from_millis(20)),
		}
	}
}

fn cli_cmd(socket: &Path, args: &[&str], pane: Option<u64>) -> Command {
	let mut cmd = Command::new(checkout::tern());
	cmd.args(args)
		.env("TERN_DAEMON_SOCKET", socket)
		.env_remove("TERN_PANE_SOCKET")
		.env_remove("TERN_WINDOW_SOCKET")
		.env_remove("TERN_WINDOW_KEY");
	if let Some(pane) = pane {
		cmd.env("TERN_PANE", pane.to_string())
			.env("TERN_PANE_SOCKET", socket);
	} else {
		cmd.env_remove("TERN_PANE").env_remove("TERN_PANE_SOCKET");
	}
	cmd
}

fn run_cli_while_polling(
	app: &mut Tern,
	socket: &Path,
	args: &[&str],
	pane: Option<u64>,
) -> Output {
	let mut cmd = cli_cmd(socket, args, pane);
	let handle = thread::spawn(move || cmd.output().expect("tern runs"));
	let deadline = Instant::now() + Duration::from_secs(15);
	while !handle.is_finished() {
		assert!(Instant::now() < deadline, "timed out waiting for `tern {args:?}`");
		let _ = app.session.poll();
		app.session.publish();
		view_open::poll(app);
		thread::sleep(Duration::from_millis(10));
	}
	let output = handle.join().expect("cli thread");
	let _ = app.session.poll();
	app.session.publish();
	view_open::poll(app);
	output
}

fn run_open_ok(app: &mut Tern, socket: &Path, args: &[&str], pane: Option<u64>) -> Value {
	let out = run_cli_while_polling(app, socket, args, pane);
	assert!(
		out.status.success(),
		"tern {args:?} failed ({}): {}",
		out.status,
		String::from_utf8_lossy(&out.stderr)
	);
	serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
		panic!(
			"invalid JSON ({e}): {}",
			String::from_utf8_lossy(&out.stdout)
		)
	})
}

#[test]
fn open_request_no_focus_serde_round_trip_and_cli_help_and_completion() {
	// Backwards-compatible serde default (`false` when omitted) and explicit `true`.
	let legacy = json!({"files": []});
	let decoded: Request = serde_json::from_value(legacy).expect("legacy request decodes");
	assert!(!decoded.no_focus);

	let req = Request {
		files:    vec![Target { path: String::from("/tmp/post.html"), line: None, col: None }],
		place:    Place::Right,
		pane:     Some(9),
		wait:     false,
		no_focus: true,
		database: None,
		crash:    None,
		transfer: None,
	};
	let encoded = serde_json::to_value(&req).expect("encode");
	assert_eq!(encoded["no_focus"], json!(true));
	assert_eq!(serde_json::from_value::<Request>(encoded).expect("decode"), req);

	// CLI `--help` documents `--no-focus`.
	let help = Command::new(checkout::tern())
		.args(["open", "--help"])
		.output()
		.expect("tern open --help");
	assert!(help.status.success());
	let help_text = String::from_utf8_lossy(&help.stdout);
	assert!(
		help_text.contains("--no-focus"),
		"help must mention --no-focus:\n{help_text}"
	);

	// Shell completion offers `--no-focus` for `tern open`.
	let comp = Command::new(checkout::tern())
		.args(["__complete", "open", "--"])
		.output()
		.expect("tern __complete open --");
	assert!(comp.status.success());
	let comp_text = String::from_utf8_lossy(&comp.stdout);
	assert!(
		comp_text.contains("--no-focus"),
		"completions must include --no-focus:\n{comp_text}"
	);
}

#[test]
fn open_no_focus_preserves_focus_in_window_and_exposes_open_request_fields_to_routes() {
	let daemon = start_daemon("window-route");
	let files = tempfile::tempdir().expect("files");
	let plugins_dir = tempfile::tempdir().expect("plugins");
	let dir = files.path().canonicalize().expect("canonical");

	let probe = plugins_dir.path().join("probe");
	std::fs::create_dir_all(&probe).expect("probe dir");
	std::fs::write(
		probe.join("plugin.toml"),
		"schema = 1\nid = \"probe\"\nname = \"Probe\"\nversion = \"1\"\nwindow = \"window.luau\"\n",
	)
	.expect("manifest");
	std::fs::write(
		probe.join("window.luau"),
		r#"
local tern = require("tern")
tern.route.open(function(req)
	if string.find(req.path, "canvas%-route$") then
		return {
			block = "tern.canvas",
			args = { tostring(req.pane), tostring(req.no_focus) },
		}
	end
	if string.find(req.path, "handled%-route$") then
		if req.pane ~= nil and req.no_focus == true then
			return { handled = true }
		end
	end
	return nil
end)
"#,
	)
	.expect("window.luau");

	let (client, welcome) = connect(&daemon.socket);
	let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
	let mut session = Session::new(settings, dir.clone(), true);
	session.attach(client, welcome);
	session.set_wake(stencil_thread::Wake::Noop);
	plugins::use_dir(plugins_dir.path().to_path_buf());
	let mut app = Tern::new(session);
	app.ui.set_viewport(1280.0, 800.0, 1.0);
	plugins::reload(&mut app);
	app.render();

	let origin = app.session.focus_id().expect("initial focused pane");
	// Let the window publish its layout and take_opens registration to the daemon.
	let deadline = Instant::now() + Duration::from_secs(10);
	loop {
		let _ = app.session.poll();
		app.session.publish();
		let ls = cli_cmd(&daemon.socket, &["ls", "--json"], None)
			.output()
			.expect("tern ls");
		if ls.status.success()
			&& let Ok(v) = serde_json::from_slice::<Value>(&ls.stdout)
			&& v.to_string().contains(&origin.to_string())
		{
			break;
		}
		assert!(Instant::now() < deadline, "window registers initial pane with daemon");
		thread::sleep(Duration::from_millis(20));
	}

	let a = dir.join("a.txt");
	let b = dir.join("b.txt");
	let c = dir.join("c.txt");
	let d = dir.join("d.txt");
	let canvas = dir.join("canvas-route");
	let handled = dir.join("handled-route");
	for f in [&a, &b, &c, &d, &canvas, &handled] {
		std::fs::write(f, "hello\n").expect("write");
	}
	let p = |path: &Path| path.to_string_lossy().into_owned();

	// 1. Default beside with --no-focus
	let opened_a = run_open_ok(&mut app, &daemon.socket, &["open", "--json", "--no-focus", &p(&a)], Some(origin));
	let block_a = opened_a["blocks"][0].as_u64().expect("block a");
	assert_ne!(block_a, origin);
	assert_eq!(app.session.focus_id(), Some(origin), "default beside keeps focus");

	// 2. Reusing an already-open file block with --no-focus
	let reused_a = run_open_ok(&mut app, &daemon.socket, &["open", "--json", "--no-focus", &p(&a)], Some(origin));
	assert_eq!(reused_a["blocks"][0].as_u64(), Some(block_a));
	assert_eq!(app.session.focus_id(), Some(origin), "reusing existing block keeps focus");

	// 3. --split right with --no-focus from another pane while focus stays on origin
	let opened_b = run_open_ok(
		&mut app,
		&daemon.socket,
		&["open", "--json", "--no-focus", "--split", "right", &p(&b)],
		Some(block_a),
	);
	assert_eq!(opened_b["blocks"].as_array().map(Vec::len), Some(1));
	assert_eq!(app.session.focus_id(), Some(origin), "--split right keeps focus");

	// 4. --split down with --no-focus
	let opened_c = run_open_ok(
		&mut app,
		&daemon.socket,
		&["open", "--json", "--no-focus", "--split", "down", &p(&c)],
		Some(origin),
	);
	assert_eq!(opened_c["blocks"].as_array().map(Vec::len), Some(1));
	assert_eq!(app.session.focus_id(), Some(origin), "--split down keeps focus");

	// 5. --tab with --no-focus opens in a new tab while keeping original tab & pane focused
	let origin_tab = app.session.tab_of(origin);
	let opened_d = run_open_ok(
		&mut app,
		&daemon.socket,
		&["open", "--json", "--no-focus", "--tab", &p(&d)],
		Some(origin),
	);
	let block_d = opened_d["blocks"][0].as_u64().expect("block d");
	assert_ne!(app.session.tab_of(block_d), origin_tab);
	assert_eq!(app.session.focus_id(), Some(origin), "--tab keeps focus on origin");

	// 6. Routed to a plugin block (`tern.canvas`) with --no-focus: verifies
	// `req.pane` and `req.no_focus` delivered to `tern.route.open` and focus preserved.
	let opened_canvas = run_open_ok(
		&mut app,
		&daemon.socket,
		&["open", "--json", "--no-focus", "--split", "right", &p(&canvas)],
		Some(block_a),
	);
	let block_canvas = opened_canvas["blocks"][0].as_u64().expect("canvas block");
	let plugin_pane = app
		.session
		.pane(block_canvas)
		.and_then(|pane| pane.plugin.as_ref())
		.expect("routed plugin block opened");
	assert_eq!(plugin_pane.args, vec![block_a.to_string(), String::from("true")]);
	assert_eq!(app.session.focus_id(), Some(origin), "routed plugin block keeps focus");

	// 7. Handled by route (`{ handled = true }`) with --no-focus
	let opened_handled = run_open_ok(
		&mut app,
		&daemon.socket,
		&["open", "--json", "--no-focus", "--split", "right", &p(&handled)],
		Some(block_a),
	);
	assert_eq!(opened_handled["blocks"], json!([]));
	assert_eq!(app.session.focus_id(), Some(origin), "handled route keeps focus");
}
