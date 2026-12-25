//! End-to-end integration tests for Track 4A (Closed-Loop Desktop Handoff):
//! 1. Shared `companion` HTTP client (POST/GET handoff, binary attachments <=8 MiB,
//!    lazy ACK, workspace targets & affinity) over a real loopback proxy tunnel.
//! 2. Daemon `tern inspect --json` exposing `agent_kind` (`"agy"` / `null`) even
//!    when `tern-acpchat` runs inside a login shell (`auto_acp: true`), plus
//!    accurate `split_count`.
//! 3. Focus-independent `agents::start_with_options` + `agents::poll()` staging
//!    3 PNG screenshots via per-image OSC 5522 + TSP `ev: "draft"` (`agy`) and
//!    `ev: "edit"` (`omp`), `omp --allow-home` in `$HOME`, and `attach::shared`
//!    multi-PNG OSC 5522 without path-paste fallback.
//! 4. Universal `Alt+I` / `Alt+Shift+I` keybindings without stealing bare `Enter`.
#![cfg(unix)]

use std::{
	io::{Read as _, Write as _},
	net::TcpListener,
	path::PathBuf,
	process::Command,
	sync::Arc,
	thread,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde_json::json;
use stencil_term::{Config, Inbox, Screen, Terminal};
use tern::{
	daemon::{
		remote::PageProxy,
		script::Script,
		wire::Until,
	},
	plugins::ops::agents::{self, StartOptions},
	session::Session,
	settings::{AgentPlacement, Settings},
	view::{
		Tern, attach,
		commands::Command as TernCommand,
		companion::{
			self, Endpoint, HandoffOrigin, MAX_RESP_BYTES, PostHandoffReq,
		},
		keymap::{Action, Keymap},
		recall,
	},
};

fn encode_test_png(r: u8, g: u8, b: u8) -> Vec<u8> {
	let mut png = Vec::new();
	stencil_image::encode_png(2, 2, &[stencil_color::Rgba8::new(r, g, b, 255); 4], &mut png)
		.expect("encode png");
	png
}

/// Starts a single-shot mock HTTP CONNECT proxy + companion responder on
/// `127.0.0.1:0`, returning the `Endpoint::Proxy` and a join handle carrying
/// the captured HTTP request head+body.
fn spawn_mock_companion(
	status_line: &'static str,
	content_type: &'static str,
	resp_body: Vec<u8>,
) -> (Endpoint, thread::JoinHandle<(String, Vec<u8>)>) {
	let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
	let port = listener.local_addr().unwrap().port();
	let handle = thread::spawn(move || {
		let (mut sock, _) = listener.accept().expect("accept");
		let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));

		// 1. Read CONNECT tunnel handshake.
		let mut connect_buf = Vec::new();
		let mut b = [0u8; 1];
		while !connect_buf.ends_with(b"\r\n\r\n") {
			sock.read_exact(&mut b).expect("read CONNECT");
			connect_buf.push(b[0]);
		}
		sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
			.expect("write 200 CONNECT");
		sock.flush().unwrap();

		// 2. Read tunneled HTTP request head.
		let mut req_head = Vec::new();
		while !req_head.ends_with(b"\r\n\r\n") {
			sock.read_exact(&mut b).expect("read req head");
			req_head.push(b[0]);
		}
		let head_str = String::from_utf8_lossy(&req_head).into_owned();
		let content_len: usize = head_str
			.lines()
			.find_map(|l| {
				let (k, v) = l.split_once(':')?;
				k.eq_ignore_ascii_case("content-length")
					.then(|| v.trim().parse().ok())
					.flatten()
			})
			.unwrap_or(0);
		let mut body = vec![0u8; content_len];
		if content_len > 0 {
			sock.read_exact(&mut body).expect("read req body");
		}

		// 3. Write HTTP response.
		let resp_head = format!(
			"HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
			resp_body.len()
		);
		sock.write_all(resp_head.as_bytes()).unwrap();
		sock.write_all(&resp_body).unwrap();
		sock.flush().unwrap();
		(head_str, body)
	});
	let ep = Endpoint::Proxy(PageProxy {
		port,
		user:     String::from("u"),
		password: String::from("p"),
	});
	(ep, handle)
}

#[test]
fn companion_client_roundtrips_v2_handoff_attachments_targets_and_affinity() {
	let bearer = "test-bearer-token";

	// 1. POST /v1/handoff with idempotency_key + origin.
	let (ep, h) = spawn_mock_companion(
		"200 OK",
		"application/json",
		serde_json::to_vec(&json!({
			"ok": true,
			"deduplicated": false,
			"id": "ho-77",
			"target": "desktop",
			"kind": "open_and_analyze",
			"title": "Tech Malaky",
			"text": "150 000 != 185 000",
			"source": "android",
			"idempotency_key": "idem-77",
			"origin": {
				"tg_chat_id": -100777,
				"tg_msg_ids": [10, 11],
				"peer_name": "Tech Malaky",
				"tainted": true,
				"bundle_id": "bnd-77"
			},
			"attachments": []
		}))
		.unwrap(),
	);
	let post = companion::post_handoff(&ep, bearer, &PostHandoffReq {
		target:          Some(String::from("desktop")),
		kind:            Some(String::from("open_and_analyze")),
		title:           Some(String::from("Tech Malaky")),
		text:            Some(String::from("150 000 != 185 000")),
		idempotency_key: Some(String::from("idem-77")),
		source:          Some(String::from("android")),
		origin:          Some(HandoffOrigin {
			tg_chat_id: String::from("-100777"),
			tg_msg_ids: vec![10, 11],
			peer_name:  Some(String::from("Tech Malaky")),
			tainted:    true,
			bundle_id:  Some(String::from("bnd-77")),
			..HandoffOrigin::default()
		}),
		..PostHandoffReq::default()
	})
	.expect("post_handoff");
	assert!(post.ok && !post.deduplicated);
	assert_eq!(post.item.id, "ho-77");
	assert_eq!(post.item.origin.as_ref().unwrap().tg_chat_id, "-100777");
	let (head, body) = h.join().unwrap();
	assert!(head.starts_with("POST /v1/handoff HTTP/1.1"));
	assert!(String::from_utf8_lossy(&body).contains("\"idempotency_key\":\"idem-77\""));

	// 2. POST /v1/handoff/{id}/attachments (raw binary + sanitized X-Filename).
	let png = encode_test_png(12, 34, 56);
	let (ep, h) = spawn_mock_companion(
		"201 Created",
		"application/json",
		serde_json::to_vec(&json!({
			"ok": true,
			"index": 0,
			"name": "shot.png",
			"mime": "image/png",
			"bytes": png.len(),
			"sha256": "abc123"
		}))
		.unwrap(),
	);
	let meta = companion::upload_handoff_attachment(
		&ep,
		bearer,
		"ho-77",
		"../../\u{202E}shot.png\r\n",
		"image/png",
		&png,
	)
	.expect("upload_handoff_attachment");
	assert_eq!(meta.index, 0);
	assert_eq!(meta.bytes, png.len());
	let (head, body) = h.join().unwrap();
	assert!(head.starts_with("POST /v1/handoff/ho-77/attachments HTTP/1.1"));
	assert!(head.contains("X-Filename: shot.png\r\n"));
	assert_eq!(body, png);

	// Oversized (> 8 MiB) upload is rejected client-side before network I/O.
	let oversized = vec![0u8; MAX_RESP_BYTES + 1];
	assert!(
		companion::upload_handoff_attachment(&ep, bearer, "ho-77", "big.png", "image/png", &oversized)
			.is_err()
	);

	// 3. GET /v1/handoff/pending (non-destructive peek).
	let (ep, h) = spawn_mock_companion(
		"200 OK",
		"application/json",
		serde_json::to_vec(&json!({
			"ok": true,
			"items": [{
				"id": "ho-77",
				"target": "desktop",
				"kind": "open_and_analyze",
				"title": "Tech Malaky",
				"text": "body",
				"attachments": [{"index": 0, "name": "shot.png", "mime": "image/png", "bytes": png.len(), "sha256": "abc123"}]
			}]
		}))
		.unwrap(),
	);
	let pending = companion::fetch_pending_handoffs(&ep, bearer, "desktop").expect("pending");
	assert_eq!(pending.len(), 1);
	assert_eq!(pending[0].attachments.len(), 1);
	assert!(h.join().unwrap().0.starts_with("GET /v1/handoff/pending?target=desktop HTTP/1.1"));

	// 4. GET /v1/handoff/{id}/attachments/{idx} -> exact raw bytes.
	let (ep, h) = spawn_mock_companion("200 OK", "image/png", png.clone());
	let dl = companion::download_handoff_attachment(&ep, bearer, "ho-77", 0).expect("download");
	assert_eq!(dl, png);
	assert!(h.join().unwrap().0.starts_with("GET /v1/handoff/ho-77/attachments/0 HTTP/1.1"));

	// 5. POST /v1/handoff/{id}/ack.
	let (ep, h) = spawn_mock_companion("200 OK", "application/json", br#"{"ok":true}"#.to_vec());
	companion::ack_handoff(&ep, bearer, "ho-77").expect("ack");
	assert!(h.join().unwrap().0.starts_with("POST /v1/handoff/ho-77/ack HTTP/1.1"));

	// 6. GET /v1/workspace/targets.
	let (ep, h) = spawn_mock_companion(
		"200 OK",
		"application/json",
		serde_json::to_vec(&json!({
			"ok": true,
			"open_tabs": [{"tab_id": "1", "pane_id": "2", "cwd": "/home/q", "title": "~ · 2 panes", "working": true, "is_agent": true, "agent_kind": "agy", "split_count": 2}],
			"quick_dirs": [{"path": "/home/q", "label": "~", "kind": "home", "mru_score": 100}],
			"chat_affinity": {"-100777": "/home/q/dev/work/psc/frontend/p2p-frontend"}
		}))
		.unwrap(),
	);
	let targets = companion::fetch_workspace_targets(&ep, bearer).expect("targets");
	assert_eq!(targets.open_tabs[0].agent_kind.as_deref(), Some("agy"));
	assert_eq!(targets.open_tabs[0].split_count, 2);
	assert_eq!(targets.quick_dirs[0].label, "~");
	assert_eq!(
		targets.chat_affinity.get("-100777").map(String::as_str),
		Some("/home/q/dev/work/psc/frontend/p2p-frontend")
	);
	assert!(h.join().unwrap().0.starts_with("GET /v1/workspace/targets HTTP/1.1"));

	// 7. POST /v1/workspace/affinity.
	let (ep, h) = spawn_mock_companion(
		"200 OK",
		"application/json",
		br#"{"ok":true,"tg_chat_id":"-100777","cwd":"/home/q"}"#.to_vec(),
	);
	let aff = companion::post_workspace_affinity(&ep, bearer, "-100777", "/home/q").expect("aff");
	assert!(aff.ok && aff.tg_chat_id == "-100777" && aff.cwd == "/home/q");
	assert!(h.join().unwrap().0.starts_with("POST /v1/workspace/affinity HTTP/1.1"));
}

#[derive(Default)]
struct Captured {
	writes: Vec<u8>,
	pastes: Vec<(String, Vec<(String, Vec<u8>)>)>,
}

struct CaptureLink(Arc<Mutex<Captured>>);

impl stencil_term::Link for CaptureLink {
	fn write(&mut self, bytes: &[u8]) {
		self.0.lock().writes.extend_from_slice(bytes);
	}

	fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

	fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>) {
		self.0.lock().pastes.push((text.to_owned(), flavors));
	}

	fn exit_status(&mut self) -> Option<i32> {
		None
	}

	fn clear(&mut self) {}
}

fn attach_mock_agent_surface(
	session: &mut Session,
	pane_id: u64,
	app_name: &str,
	features: &[&str],
) -> Arc<Mutex<Captured>> {
	let captured = Arc::new(Mutex::new(Captured::default()));
	let mut screen =
		Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
	screen.feed(b"\x1b[?5522h");
	let hello = json!({"q": "hello", "v": [1], "app": app_name, "features": features});
	screen.feed(format!("\x1b_tsp;q;{hello}\x1b\\").as_bytes());
	screen.feed(
		b"\x1b_tsp;o;{\"id\":\"acp\",\"mode\":\"inline\",\"role\":\"omp.session\",\"chat\":true}\x1b\\",
	);
	let frame = json!({
		"sf": "acp",
		"s": 1,
		"ops": [
			["add", "k", "acp", null, {
				"id": "k", "k": "col", "p": {"role": "omp.editor"},
				"c": [{
					"id": "k.input", "k": "editor",
					"p": {"text": "", "sendable": true}
				}]
			}],
			["focus", "k.input"]
		]
	});
	screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
	let _ = screen.take_replies();
	let inbox = Inbox::new();
	let mut term = Terminal::remote(screen, CaptureLink(Arc::clone(&captured)), &inbox);
	term.respond(|_| {});
	captured.lock().writes.clear();
	captured.lock().pastes.clear();
	session.pane_mut(pane_id).expect("pane").term = Some(term);
	captured
}

#[test]
fn focus_independent_draft_stages_three_pngs_and_omp_allow_home() {
	let home = tern::session::home_dir();
	assert_eq!(agents::agent_command_for("omp", &home), "omp --allow-home");
	assert_eq!(agents::agent_command_for("omp", &PathBuf::from("/tmp")), "omp");
	assert_eq!(agents::agent_command_for("agy", &home), "tern acp agy");

	let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
	let original_pane = app.session.focus_id().expect("initial pane");

	let dir = tempfile::tempdir().expect("tempdir");
	let imgs: Vec<(PathBuf, Vec<u8>)> = [(10, 20, 30), (40, 50, 60), (70, 80, 90)]
		.into_iter()
		.enumerate()
		.map(|(i, (r, g, b))| {
			let png = encode_test_png(r, g, b);
			let path = dir.path().join(format!("shot-{i}.png"));
			std::fs::write(&path, &png).unwrap();
			(path, png)
		})
		.collect();
	let paths: Vec<PathBuf> = imgs.iter().map(|(p, _)| p.clone()).collect();

	// 1. Cold-start AGY with draft_only=true + 3 PNGs; switch focus back before surface boots.
	let agy_id = agents::start_with_options(&mut app, StartOptions {
		cwd:         PathBuf::from("/tmp"),
		command:     Some(String::from("tern acp agy")),
		prompt:      Some(String::from("Проверь 150 000 != 185 000")),
		attachments: paths.clone(),
		draft_only:  true,
		placement:   Some(AgentPlacement::NewTab),
		carly:       false,
		origin:      None,
	})
	.expect("start_with_options");
	app.session.focus(original_pane);

	let wire = attach_mock_agent_surface(
		&mut app.session,
		agy_id,
		"agy",
		&["edit", "undo", "send", "draft"],
	);
	assert!(agents::poll(&mut app.session));
	assert_eq!(app.session.focus_id(), Some(original_pane), "must never steal focus");
	assert!(!app.session.pane(agy_id).unwrap().agent.pending);
	{
		let cap = wire.lock();
		assert_eq!(cap.pastes.len(), 3, "all 3 PNGs must paste individually via OSC 5522");
		for (idx, (text, flavors)) in cap.pastes.iter().enumerate() {
			assert!(text.is_empty());
			assert_eq!(flavors.len(), 1);
			assert_eq!(flavors[0].0, "image/png");
			assert_eq!(flavors[0].1, imgs[idx].1);
		}
		let raw = String::from_utf8_lossy(&cap.writes);
		assert!(raw.contains("\"ev\":\"draft\""), "expected TSP ev:draft: {raw:?}");
		assert!(!raw.contains("\"ev\":\"send\""), "draft_only must never send ev:send");
	}

	// 2. attach::shared with 3 PNGs also uses per-image OSC 5522 paste_into!
	wire.lock().pastes.clear();
	attach::shared(&mut app, agy_id, &paths);
	{
		let cap = wire.lock();
		assert_eq!(cap.pastes.len(), 3, "attach::shared must call paste_into per PNG");
		for (idx, (text, flavors)) in cap.pastes.iter().enumerate() {
			assert!(text.is_empty());
			assert_eq!(flavors[0].0, "image/png");
			assert_eq!(flavors[0].1, imgs[idx].1);
		}
	}

	// 3. Cold-start OMP with draft_only=true uses focus-independent TSP ev:edit.
	let omp_id = agents::start_with_options(&mut app, StartOptions {
		cwd:         PathBuf::from("/tmp"),
		command:     Some(String::from("omp")),
		prompt:      Some(String::from("Разбери баг")),
		attachments: Vec::new(),
		draft_only:  true,
		placement:   Some(AgentPlacement::NewTab),
		carly:       false,
		origin:      None,
	})
	.expect("start omp");
	let omp_wire =
		attach_mock_agent_surface(&mut app.session, omp_id, "omp", &["edit", "undo", "send"]);
	assert!(agents::poll(&mut app.session));
	let raw = String::from_utf8_lossy(&omp_wire.lock().writes).into_owned();
	assert!(raw.contains("\"ev\":\"edit\""), "omp draft_only uses ev:edit: {raw:?}");
	assert!(!raw.contains("\"ev\":\"send\""));
}

#[test]
fn alt_i_and_alt_shift_i_bind_handoff_without_stealing_enter() {
	let (map, errors) = Keymap::new(&Settings::default(), &[]);
	assert!(errors.is_empty(), "{errors:?}");

	let stage_keys: Vec<_> = map.keys(&Action::Run(TernCommand::StageHandoff)).collect();
	let run_keys: Vec<_> = map.keys(&Action::Run(TernCommand::RunHandoff)).collect();
	assert!(
		stage_keys.iter().any(|seq| matches!(
			seq,
			[s] if s.mods.alt && !s.mods.shift && !s.mods.primary && !s.mods.secondary
				&& s.key == stencil_ui::Key::Char('i')
		)),
		"StageHandoff must bind alt+i: {stage_keys:?}"
	);
	assert!(
		run_keys.iter().any(|seq| matches!(
			seq,
			[s] if s.mods.alt && s.mods.shift && !s.mods.primary && !s.mods.secondary
				&& s.key == stencil_ui::Key::Char('i')
		)),
		"RunHandoff must bind alt+shift+i: {run_keys:?}"
	);
	for seq in stage_keys.iter().chain(run_keys.iter()) {
		assert!(
			!matches!(seq, [s] if s.key == stencil_ui::Key::Enter),
			"handoff commands must never steal bare Enter: {seq:?}"
		);
	}

	let app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
	assert!(!recall::has_pending_handoff(&app));
	assert!(!TernCommand::StageHandoff.available(&app));
	assert!(!TernCommand::RunHandoff.available(&app));
}

#[test]
fn daemon_inspect_json_exposes_auto_acp_agy_and_split_count() {
	let dir = tempfile::tempdir().expect("tempdir");
	let sock = dir.path().join("daemon.sock");
	let fake_acp = dir.path().join("fake-surface.sh");
	std::fs::write(
		&fake_acp,
		concat!(
			"#!/bin/sh\n",
			"printf '\\033_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"agy\",\"features\":[\"edit\",\"send\",\"draft\"]}\\033\\\\'\n",
			"printf '\\033_tsp;o;{\"id\":\"acp\",\"mode\":\"inline\",\"role\":\"omp.session\",\"chat\":true}\\033\\\\'\n",
			"sleep 30\n",
		),
	)
	.expect("write fake-surface.sh");

	let exe = env!("CARGO_BIN_EXE_tern");
	let mut child = Command::new(exe)
		.args(["daemon", "--socket"])
		.arg(&sock)
		.env("TERN_CONFIG_DIR", dir.path())
		.env("TERN_DATA_DIR", dir.path())
		.env("TERN_STATE_DIR", dir.path())
		.spawn()
		.expect("spawn temporary tern daemon");

	let deadline = Instant::now() + Duration::from_secs(10);
	let mut script = loop {
		if let Ok(s) = Script::connect_in(&sock, "") {
			break s;
		}
		assert!(Instant::now() < deadline, "temporary daemon failed to start");
		thread::sleep(Duration::from_millis(50));
	};

	// Pane 1: simulates `auto_acp: true` launching `tern-acpchat` inside a login
	// shell — argv has NO "agy" token, only live TSP `hello` reports `app: "agy"`.
	let first = script
		.new_session("test", &tern::daemon::script::Launch {
			cwd:     Some(dir.path().to_string_lossy().into_owned()),
			command: Some(format!("sh '{}'", fake_acp.display())),
			..tern::daemon::script::Launch::default()
		})
		.expect("new_session agy");
	let _ = script.wait(first.block, Until::Idle(300), Some(Duration::from_secs(3)));

	// Pane 2: split right in the SAME tab running a plain shell (non-agent).
	let second = script
		.split(
			first.block,
			tern::layout::Axis::Row,
			&tern::daemon::script::Launch {
				cwd:     Some(dir.path().to_string_lossy().into_owned()),
				command: Some(String::from("sleep 30")),
				..tern::daemon::script::Launch::default()
			},
		)
		.expect("split shell");

	// Poll briefly so the daemon screen has ingested the TSP hello escape bytes.
	let poll_deadline = Instant::now() + Duration::from_secs(3);
	let json = loop {
		script.reload().expect("reload");
		let inspection = script.inspect();
		let val = serde_json::to_value(&inspection).expect("inspect json");
		let found_agy = val["panes"]
			.as_array()
			.and_then(|arr| arr.iter().find(|p| p["pane"].as_u64() == Some(first.block)))
			.and_then(|p| p["agent_kind"].as_str())
			== Some("agy");
		if found_agy || Instant::now() >= poll_deadline {
			break val;
		}
		thread::sleep(Duration::from_millis(50));
	};

	let tab = json["sessions"]
		.as_array()
		.unwrap()
		.iter()
		.flat_map(|s| s["tabs"].as_array().unwrap())
		.find(|t| t["id"].as_u64() == Some(first.tab))
		.expect("tab found in inspect json");
	assert_eq!(tab["split_count"], 2, "2-pane split tab must report split_count=2");

	let blocks = tab["blocks"].as_array().unwrap();
	let agy_block = blocks
		.iter()
		.find(|b| b["id"].as_u64() == Some(first.block))
		.expect("agy block");
	let shell_block = blocks
		.iter()
		.find(|b| b["id"].as_u64() == Some(second.block))
		.expect("shell block");
	assert_eq!(agy_block["agent_kind"], "agy", "auto_acp shell pane must report agent_kind=agy");
	assert_eq!(agy_block["split_count"], 2);
	assert!(shell_block["agent_kind"].is_null(), "plain shell pane must report agent_kind=null");

	let agy_pane = json["panes"]
		.as_array()
		.unwrap()
		.iter()
		.find(|p| p["pane"].as_u64() == Some(first.block))
		.expect("agy pane");
	assert_eq!(agy_pane["agent_kind"], "agy");

	let _ = child.kill();
	let _ = child.wait();
}
