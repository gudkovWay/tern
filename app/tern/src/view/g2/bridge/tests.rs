use std::{
	io::{Read, Write},
	net::{SocketAddr, TcpStream},
};

use serde_json::Value;

use super::*;

struct Server {
	bridge: Bridge,
	addr:   SocketAddr,
	wake:   flume::Receiver<()>,
}

fn memory() -> Secrets {
	stencil_secrets::boot(stencil_window::Mode::Headless);
	stencil_secrets::secrets()
}

fn server(store: Secrets) -> Server {
	let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
	let addr = listener.local_addr().unwrap();
	let (tx, wake) = flume::bounded(1);
	let bridge = Bridge::start(Wake::Channel(tx), store, listener).unwrap();
	Server { bridge, addr, wake }
}

fn socket(addr: SocketAddr) -> TcpStream {
	let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).unwrap();
	stream
		.set_read_timeout(Some(Duration::from_secs(2)))
		.unwrap();
	stream
		.set_write_timeout(Some(Duration::from_secs(2)))
		.unwrap();
	stream
}

fn response(mut stream: TcpStream, status: u16) -> String {
	let mut data = String::new();
	stream.read_to_string(&mut data).unwrap();
	assert!(
		data.starts_with(&format!("HTTP/1.1 {status} ")),
		"{}",
		data.lines().next().unwrap_or_default()
	);
	assert!(data.contains("Cache-Control: no-store\r\n"));
	assert!(!data.contains("Set-Cookie:") && !data.contains("Location:"));
	data
}

impl Server {
	fn raw(&self, request: &str, status: u16) -> String {
		let mut stream = socket(self.addr);
		stream.write_all(request.as_bytes()).unwrap();
		response(stream, status)
	}

	fn post(&self, path: &str, body: Value, bearer: &str, recipient: &str, status: u16) -> Value {
		let mut headers = String::new();
		if !bearer.is_empty() {
			headers.push_str(&format!("Authorization: Bearer {bearer}\r\n"));
		}
		if !recipient.is_empty() {
			headers.push_str(&format!("X-EvenHub-Recipient-Id: {recipient}\r\n"));
		}
		let body = body.to_string();
		let request = format!(
			"POST {path} HTTP/1.1\r\nHost: {}\r\n{headers}Content-Type: application/json; \
			 charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
			self.addr,
			body.len()
		);
		let data = self.raw(&request, status);
		let (_, payload) = data.split_once("\r\n\r\n").unwrap();
		if status == 200 {
			serde_json::from_str(payload).unwrap()
		} else {
			Value::Null
		}
	}

	fn pair(&self) -> (String, String) {
		let code = self.bridge.pair().unwrap();
		assert_eq!(code.len(), 6);
		assert!(code.bytes().all(|b| b.is_ascii_digit()));
		assert_eq!(self.bridge.status().pin, code);
		let data = self.post("/pair", json!({"code":code}), "", "", 200);
		let token = data["token"].as_str().unwrap().to_owned();
		let widget = data["widget"].as_str().unwrap().to_owned();
		assert_ne!(token, widget);
		assert_eq!((token.len(), widget.len()), (64, 64));
		assert!(self.bridge.status().paired && self.bridge.status().pin.is_empty());
		self.post("/pair", json!({"code":code}), "", "", 401);
		self.wake.recv_timeout(Duration::from_secs(1)).unwrap();
		(token, widget)
	}

	fn poll(&self, token: &str, seen: u64) -> Value {
		self.post(
			"/frame",
			json!({"wear":"worn","ready":true,"seen":seen,"battery":84,"ring":true}),
			token,
			"",
			200,
		)
	}

	fn gesture(&self, token: &str, revision: u64, status: u16) {
		let reply = self.post(
			"/gesture",
			json!({"revision":revision,"gesture":"select","source":"glasses_r","index":null}),
			token,
			"",
			status,
		);
		if status == 200 {
			assert_eq!(reply, json!({"ok":true}));
		}
	}

	fn present(&self, revision: u64, alert: Option<&str>) {
		self.present_epoch(revision, revision, "dashboard", "TERN · LIVE", false, alert);
	}

	fn present_epoch(
		&self,
		revision: u64,
		interaction_epoch: u64,
		mode: &str,
		title: &str,
		review: bool,
		alert: Option<&str>,
	) {
		self.bridge.present(
			Frame {
				revision,
				interaction_epoch,
				mode: mode.into(),
				title: title.into(),
				lines: vec!["CLAUDE  72% 5h".into()],
				right_lines: vec!["RUN 2 · TAB 5".into()],
				footer: "Tap: Очередь".into(),
				review,
				page: 1,
				pages: 2,
				hud: None,
			},
			7,
			alert,
			WidgetSummary {
				title:   "Tern".into(),
				summary: "CLAUDE 72% · Ждут: 7".into(),
				detail:  "RUN 2 · TAB 5 · TG: 3".into(),
			},
		);
	}
}

#[test]
fn removed_hey_even_endpoints_return_not_found() {
	let s = server(memory());
	s.raw(&format!("GET /v1/models HTTP/1.1\r\nHost: {}\r\n\r\n", s.addr), 404);
	s.post(
		"/v1/chat/completions",
		json!({"messages":[{"role":"user","content":"status"}]}),
		"",
		"",
		404,
	);
}

#[test]
fn preview_only_serves_public_plugin_files_and_ignores_cookies() {
	let s = server(memory());
	let host = s.addr;
	let get = |path: &str| s.raw(&format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"), 200);
	assert_eq!(get("/"), get("/index.html"));
	// Browsers may attach cookies to localhost GETs; preview assets ignore them.
	let with_cookie =
		s.raw(&format!("GET /index.html HTTP/1.1\r\nHost: {host}\r\nCookie: session=abc\r\n\r\n"), 200);
	assert_eq!(with_cookie, get("/index.html"));
	for (path, mime) in [
		("/", "text/html"),
		("/main.js", "text/javascript"),
		("/settings.css", "text/css"),
		("/app.json", "application/json"),
		("/widget/manifest.json", "application/json"),
		("/widget/layout.json", "application/json"),
	] {
		let response = get(path);
		let (head, body) = response.split_once("\r\n\r\n").unwrap();
		assert!(head.contains(&format!("Content-Type: {mime}; charset=utf-8\r\n")));
		assert!(!body.is_empty() && head.contains(&format!("Content-Length: {}\r\n", body.len())));
		assert!(head.contains("X-Content-Type-Options: nosniff"));
		assert!(head.contains("Content-Security-Policy: default-src 'none'"));
		assert!(head.contains("connect-src 'self'; worker-src 'none'"));
		assert!(!head.contains("Access-Control-Allow-Origin"));
		if mime == "application/json" {
			let json: Value = serde_json::from_str(body).unwrap();
			match path {
				"/app.json" => assert_eq!(json["entrypoint"], "index.html"),
				"/widget/manifest.json" => {
					assert_eq!(json["layout"], "layout.json");
					assert_eq!(json["data"]["endpoint"], "http://127.0.0.1:47621/widget");
					assert_eq!(json["data"]["request"]["body"]["binding"]["from"], "config.binding");
				},
				_ => assert!(json["card"].is_object() && json["expanded"].is_object()),
			}
		}
	}
	assert!(s.wake.try_recv().is_err());
}

#[test]
fn preview_rejects_aliases_credentials_bodies_and_worker_scripts() {
	let s = server(memory());
	let host = s.addr;
	for path in [
		"/../index.html",
		"/widget/../main.js",
		"/%2e%2e/main.js",
		"//main.js",
		"/main.js?v=1",
		"/main.js.map",
		"/LICENSE",
		"/widget/",
		"/widget/%6cayout.json",
		"/sw.js",
	] {
		s.raw(&format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"), 404);
	}
	for header in [
		"Authorization: Bearer x",
		"X-EvenHub-Recipient-Id: x",
		"Transfer-Encoding: chunked",
		"Content-Length: 1",
		"Service-Worker: script",
		"Sec-Fetch-Dest: serviceworker",
		"Host: example.org",
	] {
		s.raw(&format!("GET /main.js HTTP/1.1\r\nHost: {host}\r\n{header}\r\n\r\n"), 400);
	}
	s.raw("GET / HTTP/1.1\r\nHost: example.org\r\n\r\n", 400);
	s.raw(&format!("POST /index.html HTTP/1.1\r\nHost: {host}\r\n\r\n"), 405);
	s.raw(
		&format!(
			"OPTIONS / HTTP/1.1\r\nHost: {host}\r\nOrigin: null\r\nAccess-Control-Request-Method: \
			 POST\r\n\r\n"
		),
		405,
	);
}

#[cfg(not(target_os = "android"))]
#[test]
fn preview_retries_short_writes_until_the_bundle_is_complete() {
	use tokio::io::AsyncReadExt;

	tokio::runtime::Builder::new_current_thread()
		.build()
		.unwrap()
		.block_on(async {
			let (mut tx, mut rx) = tokio::io::duplex(127);
			let writer = tokio::spawn(async move {
				assets::Asset::lookup("/main.js")
					.unwrap()
					.send(&mut tx)
					.await
					.unwrap();
			});
			let mut data = String::new();
			rx.read_to_string(&mut data).await.unwrap();
			writer.await.unwrap();
			let (head, body) = data.split_once("\r\n\r\n").unwrap();
			assert!(head.contains("Content-Length: 2097152\r\n"));
			assert_eq!(body.len(), 2 * 1024 * 1024);
			assert!(body.bytes().all(|b| b == b' '));
		});
}

#[test]
fn strict_loopback_json_and_preflight() {
	let s = server(memory());
	let host = s.addr;
	let preflight = s.raw(
		&format!(
			"OPTIONS /frame HTTP/1.1\r\nHost: {host}\r\nOrigin: \
			 null\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: \
			 authorization,content-type\r\n\r\n"
		),
		204,
	);
	assert!(preflight.contains("Access-Control-Allow-Origin: null\r\n"));
	assert!(!preflight.contains("Access-Control-Allow-Origin: *\r\n"));
	assert!(preflight.contains("Access-Control-Allow-Private-Network: true\r\n"));
	assert!(preflight.contains("Access-Control-Allow-Headers: Content-Type, Authorization\r\n"));
	assert!(!preflight.contains("Allow-Credentials"));
	for allowed in [
		"http://127.0.0.1:47621",
		"http://localhost",
		"https://appassets.androidplatform.net",
	] {
		let ok = s.raw(
			&format!(
				"OPTIONS /frame HTTP/1.1\r\nHost: {host}\r\nOrigin: \
				 {allowed}\r\nAccess-Control-Request-Method: POST\r\n\r\n"
			),
			204,
		);
		assert!(ok.contains(&format!("Access-Control-Allow-Origin: {allowed}\r\n")));
		assert!(ok.contains("Access-Control-Allow-Private-Network: true\r\n"));
	}
	// Reject unknown origins with 403 and omit CORS/PNA headers.
	let bad_preflight = s.raw(
		&format!(
			"OPTIONS /frame HTTP/1.1\r\nHost: {host}\r\nOrigin: \
			 https://evil.example\r\nAccess-Control-Request-Method: POST\r\n\r\n"
		),
		403,
	);
	assert!(!bad_preflight.contains("Access-Control-Allow-Origin"));
	assert!(!bad_preflight.contains("Access-Control-Allow-Private-Network"));
	let bad_post = s.raw(
		&format!(
			"POST /pair HTTP/1.1\r\nHost: {host}\r\nOrigin: https://evil.example\r\nContent-Type: \
			 application/json\r\nContent-Length: 17\r\n\r\n{{\"code\":\"123456\"}}"
		),
		403,
	);
	assert!(!bad_post.contains("Access-Control-Allow-Origin"));
	assert!(!bad_post.contains("Access-Control-Allow-Private-Network"));
	for extra in
		["Host: attacker.example", "Cookie: x=y", "Transfer-Encoding: chunked", "Content-Length: 0"]
	{
		s.raw(
			&format!("POST /pair HTTP/1.1\r\nHost: {host}\r\nContent-Length: 0\r\n{extra}\r\n\r\n"),
			400,
		);
	}
	s.raw("POST /pair HTTP/1.1\r\nHost: attacker.example\r\n\r\n", 400);
	s.raw(&format!("GET /frame HTTP/1.1\r\nHost: {host}\r\n\r\n"), 405);
	s.raw(&format!("POST /pair HTTP/1.1\r\nHost: {host}\r\nContent-Length: 9000\r\n\r\n"), 413);
	s.raw(&format!("POST /pair HTTP/1.1\r\nHost: {host}\r\nContent-Type: text/plain\r\n\r\n"), 415);
	s.post("/frame?token=fake", json!({}), "", "", 404);
	s.post("/pair", json!({"code":"123456","command":"exec"}), "", "", 400);
	s.post("/pair", json!(["123456"]), "", "", 400);
	let mut slow = socket(host);
	slow.write_all(b"POST /pair HTTP/1.1\r\n").unwrap();
	s.post("/pair", json!({"code":"123456"}), "", "", 401);
	drop(s);
	assert!(TcpStream::connect(host).is_err());
}

#[test]
fn five_attempts_expiration_rotation_and_revocation() {
	let store = memory();
	let s = server(store.clone());
	let pin = s.bridge.pair().unwrap();
	let wrong = if pin == "111111" { "000000" } else { "111111" };
	for _ in 0..4 {
		s.post("/pair", json!({"code":wrong}), "", "", 401);
	}
	assert_eq!(s.bridge.status().pin, pin);
	s.post("/pair", json!({"code":wrong}), "", "", 401);
	assert!(s.bridge.status().pin.is_empty());
	s.post("/pair", json!({"code":pin}), "", "", 401);
	let pin = s.bridge.pair().unwrap();
	s.bridge.shared.state.lock().pin.as_mut().unwrap().issued -= PIN_LIFE;
	s.post("/pair", json!({"code":pin}), "", "", 401);
	let (token, widget) = s.pair();
	s.poll(&token, 0);
	s.present(1, Some("private event"));
	s.poll(&token, 0);
	s.gesture(&token, 1, 200);
	s.post("/widget", json!({"binding":widget}), "", "abc", 200);
	let data = String::from_utf8(store.get(ACCOUNT).unwrap().unwrap()).unwrap();
	assert!(!data.contains("private") && !data.contains(&token) && !data.contains(&widget));
	drop(s);
	let s = server(store.clone());
	assert!(s.bridge.status().paired && !s.bridge.status().ready);
	assert_eq!(s.poll(&token, 1)["mode"], "idle");
	assert!(s.bridge.take_gesture().is_none());
	s.post("/notify", json!({"receivedIds":[]}), "", "abc", 200);
	let (new, _) = s.pair();
	s.gesture(&token, 1, 401);
	s.post("/widget", json!({"binding":widget}), "", "abc", 401);
	s.post("/notify", json!({"receivedIds":[]}), "", "abc", 401);
	s.bridge.unpair().unwrap();
	s.gesture(&new, 1, 401);
	assert!(!s.bridge.status().paired && store.get(ACCOUNT).unwrap().is_none());
}

#[test]
fn frame_exposes_battery_ring_columns_and_gestures_carry_source_and_index() {
	let s = server(memory());
	let (token, widget) = s.pair();
	let poll = json!({"wear":"worn","ready":true,"seen":3,"battery":84,"ring":true});
	for invalid in ["", &widget] {
		s.post("/frame", poll.clone(), invalid, "", 401);
	}
	// Reject invalid battery > 100 or unknown fields.
	s.post(
		"/frame",
		json!({"wear":"worn","ready":true,"seen":0,"battery":101,"ring":false}),
		&token,
		"",
		400,
	);
	s.present(3, None);
	let idle = s.poll(&token, 3);
	assert_eq!(idle["mode"], "idle");
	assert_eq!(idle["rightLines"], json!([]));
	assert_eq!(idle["footer"], "");
	assert_eq!(idle["review"], false);
	s.wake.recv_timeout(Duration::from_secs(1)).unwrap();
	let status = s.bridge.status();
	assert!(status.paired && status.ready && status.ring);
	assert_eq!(status.battery, Some(84));
	assert_eq!(status.seen, 0);

	s.present(3, None);
	s.gesture(&token, 3, 409);
	let shown = s.poll(&token, 0);
	assert_eq!(shown["mode"], "dashboard");
	assert_eq!(shown["lines"], json!(["CLAUDE  72% 5h"]));
	assert_eq!(shown["rightLines"], json!(["RUN 2 · TAB 5"]));
	assert_eq!(shown["footer"], "Tap: Очередь");
	assert_eq!(shown["review"], false);
	// Steady-state unchanged /frame poll must not wake the UI thread.
	assert!(s.wake.try_recv().is_err());

	// Accept R1 ring hold_start, hold_end, and menu with index.
	s.post(
		"/gesture",
		json!({"revision":3,"gesture":"hold_start","source":"ring","index":null}),
		&token,
		"",
		200,
	);
	s.wake.recv_timeout(Duration::from_secs(1)).unwrap();
	s.post(
		"/gesture",
		json!({"revision":3,"gesture":"menu","source":"glasses_l","index":2}),
		&token,
		"",
		200,
	);
	assert_eq!(
		s.bridge.take_gesture(),
		Some((3, "hold_start".into(), "ring".into(), None))
	);
	assert_eq!(
		s.bridge.take_gesture(),
		Some((3, "menu".into(), "glasses_l".into(), Some(2)))
	);
	assert!(s.bridge.take_gesture().is_none());

	s.poll(&token, 3);
	// `seen` transitioned 0 -> 3, so this poll wakes once.
	s.wake.recv_timeout(Duration::from_secs(1)).unwrap();
	assert_eq!(s.bridge.status().seen, 3);
	// Subsequent identical poll must NOT wake.
	s.poll(&token, 3);
	assert!(s.wake.try_recv().is_err());
	s.post(
		"/gesture",
		json!({"revision":3,"gesture":"exec","source":"ring","index":null}),
		&token,
		"",
		400,
	);
	s.post(
		"/gesture",
		json!({"revision":3,"gesture":"select","source":"watch","index":null}),
		&token,
		"",
		400,
	);
	for _ in 0..MAX_GESTURES {
		s.gesture(&token, 3, 200);
	}
	s.gesture(&token, 3, 429);
	s.present(4, None);
	assert!(s.bridge.take_gesture().is_none());
	s.gesture(&token, 3, 409);
	s.gesture(&token, 4, 409);
	assert_eq!(s.poll(&token, 3)["revision"], 4);
	s.gesture(&token, 4, 200);

	for wear in ["off", "case", "charging", "disconnected", "unknown", "background", "worn"] {
		let data = s.post(
			"/frame",
			json!({"wear":wear,"ready":wear != "worn","seen":4,"battery":null,"ring":false}),
			&token,
			"",
			200,
		);
		assert_eq!(data["mode"], "idle");
		assert!(!data.to_string().contains("CLAUDE"));
		assert_eq!(s.bridge.status().wear, wear);
		assert!(!s.bridge.status().ready && s.bridge.take_gesture().is_none());
		assert_eq!(s.poll(&token, 4)["mode"], "idle");
		s.gesture(&token, 4, 409);
		s.present(4, None);
		s.poll(&token, 0);
	}
	s.bridge.shared.state.lock().lens.frame.as_mut().unwrap().0 -= FRESH;
	assert_eq!(s.poll(&token, 4)["mode"], "idle");
	s.present(5, None);
	s.poll(&token, 0);
	s.bridge.shared.state.lock().lens.last_poll = Some(Instant::now() - FRESH);
	let status = s.bridge.status();
	assert_eq!(status.wear, "disconnected");
	assert_eq!(status.battery, None);
	assert!(!status.ring);
	assert_eq!(s.poll(&token, 5)["mode"], "idle");
	s.gesture(&token, 5, 409);
}

#[test]
fn delayed_poll_cannot_undo_background_or_reauthorize_after_rotation() {
	let s = server(memory());
	let (token, _) = s.pair();
	let delayed = || {
		let mut stream = socket(s.addr);
		let body = r#"{"wear":"worn","ready":true,"seen":3,"battery":90,"ring":true}"#;
		write!(
			stream,
			"POST /frame HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: \
			 application/json\r\nContent-Length: {}\r\n\r\n",
			s.addr,
			body.len()
		)
		.unwrap();
		(stream, body)
	};
	s.poll(&token, 0);
	s.present(3, None);
	s.poll(&token, 0);
	let (mut stream, body) = delayed();
	s.post(
		"/frame",
		json!({"wear":"background","ready":false,"seen":0,"battery":null,"ring":false}),
		&token,
		"",
		200,
	);
	stream.write_all(body.as_bytes()).unwrap();
	response(stream, 409);
	assert_eq!(s.bridge.status().wear, "background");
	let (mut stream, body) = delayed();
	s.pair();
	stream.write_all(body.as_bytes()).unwrap();
	response(stream, 401);
	assert!(!s.bridge.status().ready);
}

#[test]
fn widget_binding_ack_retry_expiry_and_recipient_rotation() {
	let s = server(memory());
	let (token, widget) = s.pair();
	let notify = |who: &str, ids: Value, status| {
		s.post("/notify", json!({"receivedIds":ids}), "", who, status)
	};
	let pending = || notify("abc", json!([]), 200)["notification"].clone();
	s.present(1, Some("private event"));
	s.post("/widget", json!({"binding":token}), "", "abc", 401);
	s.post("/widget", json!({"binding":widget,"config":{}}), "", "abc", 400);
	s.post("/widget", json!({"binding":widget}), "", "", 200);
	notify("abc", json!([]), 401);
	let data = s.post("/widget", json!({"binding":widget}), "", "abc", 200);
	assert_eq!(data["title"], "Tern");
	assert_eq!(data["summary"], "CLAUDE 72% · Ждут: 7");
	assert_eq!(data["detail"], "RUN 2 · TAB 5 · TG: 3");
	assert!(!data.to_string().contains("private"));
	notify("", json!([]), 401);
	notify("ABC", json!([]), 401);
	notify("abc", json!(vec!["id"; 65]), 400);
	s.post("/notify", json!({"receivedIds":[],"binding":widget}), "", "abc", 400);
	let first = pending();
	assert_eq!(first["available"], true);
	assert!(!first.to_string().contains("private"));
	assert_eq!(first, pending());
	let ack = json!([first["id"]]);
	for _ in 0..2 {
		assert_eq!(notify("abc", ack.clone(), 200)["notification"]["available"], false);
	}
	s.present(2, None);
	s.present(3, Some("private event"));
	assert_eq!(pending()["available"], false);
	s.present(4, Some("second"));
	assert_ne!(pending()["id"], first["id"]);
	s.bridge
		.shared
		.state
		.lock()
		.widget
		.pending
		.as_mut()
		.unwrap()
		.started -= ALERT_LIFE;
	assert_eq!(pending()["available"], false);
	s.present(5, Some("second"));
	assert_eq!(pending()["available"], false);
	s.present(6, Some("third"));
	let late = pending();
	s.present(7, None);
	assert_eq!(pending()["available"], false);
	notify("abc", json!([late["id"]]), 200);
	s.present(7, Some("third"));
	assert_eq!(pending()["available"], false);
	s.present(8, Some("fourth"));
	s.post("/widget", json!({"binding":widget}), "", "next", 200);
	notify("abc", json!([]), 401);
	assert_eq!(notify("next", json!([]), 200)["notification"]["available"], false);
}

#[test]
fn clock_ticks_preserve_gestures_while_mode_or_review_changes_reject_409() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);

	// Present call frame at t=00:01 (epoch 10, revision 100) and deliver to glasses.
	s.present_epoch(100, 10, "call", "CARLY · LIVE  00:01", false, None);
	assert_eq!(s.poll(&token, 0)["revision"], 100);

	// 1-second clock tick updates title/revision (101) under the SAME interaction_epoch (10).
	s.present_epoch(101, 10, "call", "CARLY · LIVE  00:02", false, None);
	// Gesture sent against the previous 1s clock frame (100) MUST succeed (no HTTP 409).
	s.gesture(&token, 100, 200);
	assert_eq!(
		s.bridge.take_gesture(),
		Some((100, "select".into(), "glasses_r".into(), None))
	);

	// Another clock tick after delivering 101 keeps both 100 and 101 valid.
	assert_eq!(s.poll(&token, 100)["revision"], 101);
	s.present_epoch(102, 10, "call", "CARLY · LIVE  00:03", false, None);
	s.gesture(&token, 101, 200);
	assert!(s.bridge.take_gesture().is_some());

	// Mode or review transition strictly rejects stale gestures with HTTP 409.
	s.present_epoch(103, 10, "call", "CARLY · LIVE  00:03", true, None);
	s.gesture(&token, 101, 409);
	assert_eq!(s.poll(&token, 101)["revision"], 103);
	s.gesture(&token, 103, 200);

	s.present_epoch(104, 11, "queue", "Ждут ответа: 1", false, None);
	s.gesture(&token, 103, 409);
}

#[test]
fn frame_hud_serializes_exact_camel_case_contract_and_omits_optional_none_fields() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);

	// Backward-compatible frame with hud: None must omit "hud".
	s.present(10, None);
	let legacy = s.poll(&token, 0);
	assert!(legacy.get("hud").is_none());

	let hud = HudData {
		kind:          "dashboard".into(),
		date:          "ЧТ 31 ДЕК".into(),
		time:          "20:27".into(),
		battery:       Some(100),
		unread_total:  5,
		week_pct:      Some(64),
		limits_sub:    "CLD 72% · CDX 37%".into(),
		usdt_rub:      "88.1₽".into(),
		omp_count:     2,
		agy_count:     1,
		waiting_count: 1,
		rtt:           "OK <50ms".into(),
		online:        true,
		sessions:      vec![HudSession {
			harness: "AGY".into(),
			name:    "tern-g2".into(),
			state:   "ЖДЁТ".into(),
			urgent:  true,
		}],
		chats:         vec![HudChat {
			id:      "c1".into(),
			name:    "Алекс".into(),
			count:   3,
			age:     "2м".into(),
			preview: "Жду у входа".into(),
		}],
		selected_chat: 0,
		delivery:      Some(HudDelivery {
			app:  "OZON ДОСТАВКА".into(),
			text: "Курьер через 4 мин".into(),
		}),
		tree:          None,
		thread:        None,
		voice:         None,
	};

	s.bridge.present(
		Frame {
			revision:          11,
			interaction_epoch: 11,
			mode:              "dashboard".into(),
			title:             "TERN · LIVE".into(),
			lines:             vec!["ЧТ 31 ДЕК · 100%".into()],
			right_lines:       vec!["● AGY tern-g2 · ЖДЁТ".into()],
			footer:            "Tap: Очередь · Hold: Вид".into(),
			review:            false,
			page:              1,
			pages:             2,
			hud:               Some(hud),
		},
		1,
		None,
		WidgetSummary::default(),
	);

	let shown = s.poll(&token, 10);
	let h = &shown["hud"];
	assert_eq!(h["kind"], "dashboard");
	assert_eq!(h["date"], "ЧТ 31 ДЕК");
	assert_eq!(h["time"], "20:27");
	assert_eq!(h["battery"], 100);
	assert_eq!(h["unreadTotal"], 5);
	assert_eq!(h["weekPct"], 64);
	assert_eq!(h["limitsSub"], "CLD 72% · CDX 37%");
	assert_eq!(h["usdtRub"], "88.1₽");
	assert_eq!(h["ompCount"], 2);
	assert_eq!(h["agyCount"], 1);
	assert_eq!(h["waitingCount"], 1);
	assert_eq!(h["rtt"], "OK <50ms");
	assert_eq!(h["online"], true);
	assert_eq!(h["selectedChat"], 0);
	assert_eq!(h["sessions"][0]["harness"], "AGY");
	assert_eq!(h["sessions"][0]["urgent"], true);
	assert_eq!(h["chats"][0]["id"], "c1");
	assert_eq!(h["chats"][0]["preview"], "Жду у входа");
	assert_eq!(h["delivery"]["app"], "OZON ДОСТАВКА");
	assert!(h.get("tree").is_none());
	assert!(h.get("thread").is_none());
	assert!(h.get("voice").is_none());
}
