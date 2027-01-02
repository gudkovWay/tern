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
			assert_eq!(reply["ok"], true);
			assert_eq!(reply["status"], "applied");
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
				screen: mode.into(),
				focus_id: "home".into(),
				primary_action: "open".into(),
				menu_items: vec![
					MenuItem { id: 1, name: "Домой".into() },
					MenuItem { id: 2, name: "Запросы".into() },
				],
				..Frame::default()
			},
			7,
			alert,
			WidgetSummary {
				title: "Tern".into(),
				summary: "CLAUDE 72% · Ждут: 7".into(),
				detail: "RUN 2 · TAB 5 · TG: 3".into(),
				..WidgetSummary::default()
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
	assert!(preflight.contains(
		"Access-Control-Allow-Headers: Content-Type, Authorization, X-Hold-Id, X-Sample-Rate, X-Phase\r\n"
	));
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
fn replacement_is_pending_until_the_installed_plugin_confirms_storage() {
	let store = memory();
	let s = server(store.clone());
	let (old, _) = s.pair();
	let original = store.get(ACCOUNT).unwrap().unwrap();
	let code = s.bridge.pair().unwrap();
	assert!(s.bridge.status().paired);
	s.poll(&old, 0);
	let next = s.post("/pair", json!({"code":code,"protocol":1}), "", "", 200);
	let token = next["token"].as_str().unwrap();
	s.poll(&old, 0);
	let mut body = json!({"wear":"worn","ready":true,"seen":0,"ring":false,
		"pluginVersion":"0.1.6","protocol":2});
	s.post("/frame", body.clone(), token, "", 426);
	assert_eq!(store.get(ACCOUNT).unwrap().unwrap(), original);
	body["protocol"] = json!(1);
	s.post("/frame", body.clone(), token, "", 200);
	assert_eq!(s.bridge.status().plugin_version.as_deref(), Some("0.1.6"));
	s.post("/frame", body.clone(), &old, "", 401);
	drop(s);
	let s = server(store);
	s.post("/frame", body.clone(), token, "", 200);
	let pin = s.bridge.pair().unwrap();
	let pending = s.post("/pair", json!({"code":pin,"protocol":1}), "", "", 200);
	s.bridge.unpair().unwrap();
	s.post("/frame", body, pending["token"].as_str().unwrap(), "", 401);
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
fn replay_only_captures_acknowledged_pages_and_revocation_erases_the_buffer() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);
	let frame = Frame { revision: 8, mode: "dashboard".into(), screen: "home".into(), ..Frame::default() };
	s.bridge.candidate(&frame, &super::super::Model::default());
	s.present(8, None);
	s.poll(&token, 0);
	assert!(s.bridge.capture(Capture::default()).is_none());
	s.poll(&token, 8);
	s.gesture(&token, 8, 200);
	let clip = s.bridge.capture(Capture::default()).unwrap().encode().unwrap();
	let value: Value = serde_json::from_str(&clip).unwrap();
	assert_eq!(value["frames"][0]["rev"], 8);
	assert_eq!(value["events"][0]["kind"], "select");
	assert!(!clip.contains(&token));
	s.bridge.unpair().unwrap();
	assert!(s.bridge.capture(Capture::default()).is_none());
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
	let g1 = s.bridge.take_gesture().expect("hold_start");
	assert_eq!((g1.revision, g1.gesture.as_str(), g1.source.as_str(), g1.index), (3, "hold_start", "ring", None));
	let g2 = s.bridge.take_gesture().expect("menu");
	assert_eq!((g2.revision, g2.gesture.as_str(), g2.source.as_str(), g2.index), (3, "menu", "glasses_l", Some(2)));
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

	let connected = s.post(
		"/frame",
		json!({"wear":"off","ready":true,"seen":4,"battery":100,"ring":false}),
		&token,
		"",
		200,
	);
	assert_eq!(connected["mode"], "dashboard");
	assert_eq!(connected["revision"], 4);
	let status = s.bridge.status();
	assert!(status.ready);
	assert_eq!(status.seen, 4);
	assert_eq!(status.wear, "off");

	for wear in ["off", "case", "charging", "disconnected", "unknown", "background", "worn"] {
		let data = s.post(
			"/frame",
			json!({"wear":wear,"ready":!matches!(wear, "worn" | "off"),"seen":4,"battery":null,"ring":false}),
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
	s.bridge.shared.state.lock().lens.frame.as_mut().unwrap().0 -= DATA_FRESH;
	let expired = s.poll(&token, 4);
	assert_eq!(expired["mode"], "idle");
	assert_eq!(expired["recoveryHint"], "Восстанавливаю связь");
	// Still paired — recovers cleanly when producer presents fresh frame without re-pairing!
	assert!(s.bridge.status().paired);
	s.present(5, None);
	let recovered = s.poll(&token, 0);
	assert_eq!(recovered["mode"], "dashboard");
	assert_eq!(recovered["revision"], 5);

	s.bridge.shared.state.lock().lens.last_poll = Some(Instant::now() - DEVICE_FRESH);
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
	let taken = s.bridge.take_gesture().expect("clock tick gesture");
	assert_eq!(
		(taken.revision, taken.gesture.as_str(), taken.source.as_str(), taken.index),
		(100, "select", "glasses_r", None)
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
		limits_sub:    "CDX 37% · AGY 12%".into(),
		omp_count:     2,
		agy_count:     1,
		waiting_count: 1,
		rtt:           "OK <50ms".into(),
		online:        true,
		sessions:      vec![HudSession {
			id:              "42".into(),
			harness:         "AGY".into(),
			title:           "tern-g2".into(),
			name:            "tern-g2".into(),
			status:          "waiting".into(),
			state:           "ЖДЁТ".into(),
			activity:        "2 или 3 ряда?".into(),
			turn_started_at: 1_700_000_000_000,
			state_since:     1_700_000_060_000,
			origin:          "owner".into(),
			urgent:          true,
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
			footer:            "Свайп: выбор".into(),
			review:            false,
			page:              1,
			pages:             2,
			hud:               Some(hud),
			screen:            "home".into(),
			focus_id:          "inbox:ayugram".into(),
			primary_action:    "open".into(),
			menu_items:        vec![
				MenuItem { id: 1, name: "Домой".into() },
				MenuItem { id: 2, name: "Запросы".into() },
			],
			focus_card:        Some(FocusCard {
				status:     "ЖДЁТ".into(),
				header:     "AGY · tern-g2 · 1м".into(),
				detail:     "2 или 3 ряда?".into(),
				hint:       Some("Свайп: выбор".into()),
				session_id: Some("42".into()),
			}),
			..Frame::default()
		},
		1,
		None,
		WidgetSummary::default(),
	);

	// Also verify /frame accepts optional TS v2 `launchSource` & `osOverlayOpen` fields.
	let shown = s.post(
		"/frame",
		json!({
			"wear": "worn",
			"ready": true,
			"seen": 10,
			"battery": 100,
			"ring": true,
			"launchSource": "glassesMenu",
			"osOverlayOpen": false
		}),
		&token,
		"",
		200,
	);
	assert_eq!(shown["interactionEpoch"], 11);
	assert_eq!(shown["screen"], "home");
	assert_eq!(shown["focusId"], "inbox:ayugram");
	assert_eq!(shown["primaryAction"], "open");
	assert_eq!(shown["menuItems"][0]["id"], 1);
	assert_eq!(shown["menuItems"][0]["name"], "Домой");
	assert_eq!(shown["focusCard"]["status"], "ЖДЁТ");
	assert_eq!(shown["focusCard"]["header"], "AGY · tern-g2 · 1м");
	assert_eq!(shown["focusCard"]["detail"], "2 или 3 ряда?");
	let h = &shown["hud"];
	assert_eq!(h["kind"], "dashboard");
	assert_eq!(h["date"], "ЧТ 31 ДЕК");
	assert_eq!(h["time"], "20:27");
	assert_eq!(h["battery"], 100);
	assert_eq!(h["unreadTotal"], 5);
	assert_eq!(h["weekPct"], 64);
	assert_eq!(h["limitsSub"], "CDX 37% · AGY 12%");
	assert!(h.get("usdtRub").is_none(), "USDT must be absent from HudData");
	assert_eq!(h["ompCount"], 2);
	assert_eq!(h["agyCount"], 1);
	assert_eq!(h["waitingCount"], 1);
	assert_eq!(h["rtt"], "OK <50ms");
	assert_eq!(h["online"], true);
	assert_eq!(h["selectedChat"], 0);
	assert_eq!(h["sessions"][0]["id"], "42");
	assert_eq!(h["sessions"][0]["harness"], "AGY");
	assert_eq!(h["sessions"][0]["title"], "tern-g2");
	assert_eq!(h["sessions"][0]["status"], "waiting");
	assert_eq!(h["sessions"][0]["origin"], "owner");
	assert_eq!(h["sessions"][0]["urgent"], true);
	assert_eq!(h["chats"][0]["id"], "c1");
	assert_eq!(h["chats"][0]["preview"], "Жду у входа");
	assert_eq!(h["delivery"]["app"], "OZON ДОСТАВКА");
	assert!(h.get("tree").is_none());
	assert!(h.get("thread").is_none());
	assert!(h.get("voice").is_none());
}

#[test]
fn command_contract_matches_the_companion_including_legacy_pending_outcomes() {
	let fixture: Value = serde_json::from_str(include_str!(
		"../../../../../tern-g2/tests/command-v2.json"
	)).unwrap();
	let protocol = server(memory()).bridge.protocol();
	assert_eq!(fixture["version"], protocol.version);
	assert_eq!(fixture["session"].as_str().unwrap().len(), protocol.session.len());
	use LedgerStatus::*;
	let pending = [Received, Executing];
	let terminal = [Applied, Stale, Rejected, Unknown];
	assert_eq!(fixture["pending"], json!(pending));
	assert_eq!(fixture["terminal"], json!(terminal));
	for status in pending {
		assert_eq!(status.compatible(false), Applied);
		assert_eq!(status.compatible(true), status);
	}
}

#[test]
fn request_ledger_deduplicates_retries_enforces_menu_bounds_and_preserves_hold_end() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);
	s.present_epoch(20, 5, "dashboard", "Home", false, None);
	assert_eq!(s.poll(&token, 0)["revision"], 20);

	// Queue acceptance is not execution. Duplicate requests and status reads are side-effect free.
	let session = s.bridge.protocol().session;
	let query = json!({"commandId":"cmd-001", "session":session});
	let body = json!({
		"session": session,
		"commandId": "cmd-001",
		"revision": 20,
		"interactionEpoch": 5,
		"gesture": "select",
		"source": "ring",
		"index": null,
		"targetId": "inbox:ayugram",
		"listIndex": 0
	});
	let r1 = s.post("/gesture", body.clone(), &token, "", 200);
	assert_eq!(r1["ok"], false);
	assert_eq!(r1["status"], "received");
	let r2 = s.post("/gesture", body.clone(), &token, "", 200);
	assert_eq!(r2, r1);
	// Exactly ONE gesture queued despite two POSTs!
	let g = s.bridge.take_gesture().expect("single queued gesture");
	assert_eq!(g.command_id.as_deref(), Some("cmd-001"));
	assert_eq!(g.target_id.as_deref(), Some("inbox:ayugram"));
	assert_eq!(g.list_index, Some(0));
	assert!(s.bridge.take_gesture().is_none());
	assert_eq!(s.post("/receipt", query.clone(), &token, "", 200)["status"], "executing");
	s.bridge.record_command_status("cmd-001", LedgerStatus::Applied, 21, None);
	assert_eq!(s.post("/receipt", query, &token, "", 200)["status"], "applied");
	assert_eq!(s.post("/gesture", body, &token, "", 200)["status"], "applied");
	assert!(s.bridge.take_gesture().is_none());

	// 2. Menu ID 0 is forbidden by Even SDK -> rejected (400).
	s.post(
		"/gesture",
		json!({"commandId":"cmd-bad-menu","revision":20,"gesture":"menu","source":"ring","menuItemId":0}),
		&token,
		"",
		400,
	);
	// Valid menu ID 1..=7 succeeds.
	let m_ok = s.post(
		"/gesture",
		json!({"commandId":"cmd-menu-3","revision":20,"gesture":"menu","source":"ring","menuItemId":3}),
		&token,
		"",
		200,
	);
	assert_eq!(m_ok["ok"], true);
	assert_eq!(m_ok["status"], "applied");
	assert_eq!(s.bridge.take_gesture().unwrap().menu_item_id, Some(3));

	// 3. `hold_end` with `holdId` survives `interaction_epoch` transition!
	s.post(
		"/gesture",
		json!({"commandId":"cmd-hold-end","revision":20,"interactionEpoch":5,"gesture":"hold_end","source":"ring","holdId":"hold-42"}),
		&token,
		"",
		200,
	);
	// Advance interaction_epoch BEFORE take_gesture(): hold_end MUST NOT be wiped!
	s.present_epoch(21, 6, "telegram", "Thread", false, None);
	let he = s.bridge.take_gesture().expect("hold_end preserved across epoch change");
	assert_eq!(he.gesture, "hold_end");
	assert_eq!(he.hold_id.as_deref(), Some("hold-42"));

	// Even a late `hold_end` referencing an old revision/epoch is STILL accepted!
	let late = s.post(
		"/gesture",
		json!({"commandId":"cmd-hold-late","revision":20,"interactionEpoch":5,"gesture":"hold_end","source":"ring","holdId":"hold-43"}),
		&token,
		"",
		200,
	);
	assert_eq!(late["ok"], true);
	assert_eq!(late["status"], "applied");
	assert_eq!(s.bridge.take_gesture().unwrap().hold_id.as_deref(), Some("hold-43"));

	// 4. Direct RequestLedger capacity & TTL invariants (120s TTL, max 1024 entries).
	let mut ledger = RequestLedger::default();
	let t0 = Instant::now();
	for i in 0..(LEDGER_CAP + 25) {
		ledger.record(format!("c-{i}"), LedgerStatus::Applied, i as u64, None, t0);
	}
	assert_eq!(ledger.len(), LEDGER_CAP);
	assert!(ledger.lookup("c-0", t0).is_none(), "oldest evicted beyond 1024");
	assert!(ledger.lookup(&format!("c-{}", LEDGER_CAP + 24), t0).is_some());
	assert!(
		ledger
			.lookup(&format!("c-{}", LEDGER_CAP + 24), t0 + LEDGER_TTL)
			.is_none(),
		"expired after 120s TTL"
	);
}

#[test]
fn reattaching_keeps_pairing_but_never_replays_queued_or_inflight_input() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);
	s.present(7, None);
	s.poll(&token, 0);
	let session = s.bridge.protocol().session;
	for id in ["executing", "queued"] {
		s.post("/gesture", json!({"commandId":id, "session":session, "gesture":"select",
			"source":"ring","interactionEpoch":7,"revision":7}), &token, "", 200);
	}
	assert_eq!(s.bridge.take_gesture().unwrap().command_id.as_deref(), Some("executing"));
	s.bridge.detach();
	assert!(s.bridge.status().paired);
	assert!(s.bridge.take_gesture().is_none());
	assert_eq!(s.poll(&token, 7)["revision"], 0);
	assert_eq!(s.post("/receipt", json!({"commandId":"executing","session":session}), &token, "", 200)["status"], "unknown");
	s.post("/receipt", json!({"commandId":"queued","session":session}), &token, "", 409);
	s.gesture(&token, 7, 409);
}

#[test]
fn stale_queued_hold_releases_only_its_reservation() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);
	let capability = s.bridge.protocol();
	let show = |rev| {
		s.bridge.present(Frame {
			commands: Some(capability.clone()), revision: rev, interaction_epoch: rev,
			mode: "dashboard".into(), focus_id: "home".into(),
			audio_policy: Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
			..Default::default()
		}, 0, None, WidgetSummary::default());
		s.poll(&token, 0);
	};
	let hold = |id: &str, rev| {
		s.post("/gesture", json!({"commandId":id,"session":capability.session,
			"revision":rev,"interactionEpoch":rev,"gesture":"hold_start","source":"ring",
			"targetId":"home","holdId":id}), &token, "", 200)
	};
	show(1);
	hold("ptt-a", 1);
	show(2);
	assert!(s.bridge.take_gesture().is_none());
	assert_eq!(hold("ptt-b", 2)["status"], "received");
	s.bridge.cancel_audio("ptt-a");
	assert_eq!(s.bridge.shared.state.lock().lens.ptt_active.as_ref().unwrap().hold_id, "ptt-b");
}

#[cfg(native)]
#[test]
fn loopback_to_terminal_requires_rendered_review_and_preserves_second_page_identity() {
	use crate::view::{
		g2::{display::hud::{GestureCtx, Hud, HudCmd, HudView}, runtime},
		g2_queue::{Queue, Snapshot, tests::fixture},
	};
	let (mut app, programs) = fixture(&["A", "B", "C", "D", "E"]);
	for (i, program) in programs.iter().enumerate() {
		program.question(&mut app, &format!("Ask {i}"), ["a", "b", "c", "d", "e", "f"]);
	}
	let mut q = Queue::default();
	q.list(&mut app, 0);
	let mut hud = Hud::default();
	hud.view = HudView::Queue;
	let server = server(memory());
	let (token, _) = server.pair();
	server.poll(&token, 0);
	let show = |s: &Snapshot| {
		let frame = Frame {
			commands: Some(server.bridge.protocol()), revision: s.revision, interaction_epoch: s.revision,
			mode: "queue".into(), review: s.review, page: s.page, pages: s.pages,
			focus_id: format!("{}:{}", if s.review { "review" } else { "queue" }, s.revision),
			list_items: runtime::queue_items(s, &s.lines), ..Default::default()
		};
		server.bridge.present(frame.clone(), s.waiting, None, WidgetSummary::default());
		assert_eq!(server.poll(&token, 0)["revision"], s.revision);
		frame
	};
	let tap = |frame: &Frame, index: Option<usize>, id: &str, code| {
		let target = index.map_or(&frame.focus_id, |i| &frame.list_items[i].id);
		server.post("/gesture", json!({"session":frame.commands.as_ref().unwrap().session,
			"commandId":id, "revision":frame.revision, "interactionEpoch":frame.interaction_epoch,
			"gesture":"select", "source":"ring", "targetId":target, "listIndex":index}), &token, "", code)
	};
	let take = |hud: &mut Hud, frame: &Frame, s: &Snapshot| {
		let ctx = GestureCtx { live:false, muted:false, speaking:false, waiting:s.waiting, list:s.list,
			review:s.review, reading:false, limits_pages:1, now_ms:1 };
		let input = server.bridge.take_gesture().unwrap();
		runtime::resolve(hud, &input, frame, s, ctx).unwrap()
	};
	for _ in 0..4 { q.step(&mut app, true, 0); }
	let frame = show(q.current());
	assert_eq!(frame.page, 2);
	tap(&frame, Some(0), "open", 200);
	let HudCmd::QueueOpenIndex(question) = take(&mut hud, &frame, q.current()) else { panic!() };
	assert_eq!(question, 4);
	q.open_index(&mut app, question, 1);
	let title = q.current().title.clone();
	for _ in 0..4 { q.step(&mut app, true, 2); }
	let frame = show(q.current());
	assert_eq!(frame.page, 2);
	tap(&frame, Some(1), "choose", 200);
	tap(&frame, Some(1), "second", 200);
	let HudCmd::QueueSelectOption(option) = take(&mut hud, &frame, q.current()) else { panic!() };
	assert_eq!(option, 5);
	q.select_option(&mut app, option, 3);
	assert!(server.bridge.take_gesture().is_none());
	let review = show(q.current());
	assert!(review.review);
	tap(&review, None, "unseen", 409);
	assert!(programs.iter().all(|p| p.output().is_empty()));
	server.poll(&token, review.revision);
	assert_eq!(tap(&review, None, "commit", 200)["status"], "received");
	assert_eq!(take(&mut hud, &review, q.current()), HudCmd::QueueConfirm);
	q.confirm(&mut app, 4);
	let outputs: Vec<_> = programs.iter().enumerate().filter(|(_, p)| !p.output().is_empty()).collect();
	assert_eq!(outputs.len(), 1);
	assert!(title.contains(&format!("Ask {}", outputs[0].0)), "{title}");
	assert!(outputs[0].1.output().contains("choice.5"));
	tap(&review, None, "commit", 200);
	assert!(server.bridge.take_gesture().is_none());
}

#[test]
fn rapid_taps_cannot_confirm_a_review_that_was_not_displayed() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);
	let capability = s.bridge.protocol();
	let show = |rev, review| {
		s.bridge.present(Frame {
			commands: Some(capability.clone()), revision: rev, interaction_epoch: rev,
			review, mode: "queue".into(), screen: "question".into(),
			focus_id: if review { "review:42" } else { "queue:41" }.into(),
			..Frame::default()
		}, 1, None, WidgetSummary::default());
		s.poll(&token, 0);
	};
	let select = |id: &str, rev, target: &str, status| {
		s.post("/gesture", json!({"commandId":id,"session":capability.session,
			"revision":rev,"interactionEpoch":rev,"gesture":"select","source":"ring","targetId":target}),
			&token, "", status)
	};
	show(1, false);
	select("first", 1, "queue:41", 200);
	select("second", 1, "queue:41", 200);
	assert_eq!(s.bridge.take_gesture().unwrap().command_id.as_deref(), Some("first"));
	assert!(s.bridge.take_gesture().is_none());
	select("second", 1, "queue:41", 409);
	assert_eq!(s.bridge.shared.state.lock().ledger.lookup("second", Instant::now()).unwrap().0, LedgerStatus::Stale);
	show(2, true);
	select("unseen", 2, "review:42", 409);
	s.poll(&token, 2);
	select("wrong", 2, "review:41", 409);
	select("confirm", 2, "review:42", 200);
	assert_eq!(s.bridge.take_gesture().unwrap().command_id.as_deref(), Some("confirm"));
	select("again", 2, "review:42", 409);
	assert!(s.bridge.take_gesture().is_none());
}

#[test]
fn fresh_keepalive_wakes_producer_before_expiry_without_dropping_valid_frame() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);
	s.present(30, None);
	assert_eq!(s.poll(&token, 0)["revision"], 30);
	// Drain any earlier wakes.
	while s.wake.try_recv().is_ok() {}

	// Steady poll well before DATA_RENEW: first poll acks seen 0->30 (wakes once),
	// subsequent identical steady poll keeps frame alive and does NOT wake UI.
	assert_eq!(s.poll(&token, 30)["revision"], 30);
	let _ = s.wake.recv_timeout(Duration::from_secs(1));
	assert_eq!(s.poll(&token, 30)["revision"], 30);
	assert!(s.wake.try_recv().is_err());

	// Age frame past DATA_RENEW (5s) but still under DATA_FRESH (15s):
	// frame MUST still be returned (NO idle reset / NO 409) AND UI producer wakes proactively!
	s.bridge.shared.state.lock().lens.frame.as_mut().unwrap().0 -= DATA_RENEW + Duration::from_secs(1);
	let alive = s.poll(&token, 30);
	assert_eq!(alive["mode"], "dashboard");
	assert_eq!(alive["revision"], 30);
	assert!(s.wake.recv_timeout(Duration::from_secs(1)).is_ok(), "proactive renewal wake");
	// Gestures against rev 30 STILL succeed!
	s.gesture(&token, 30, 200);
	assert!(s.bridge.take_gesture().is_some());
}

#[test]
fn widget_endpoint_exposes_all_14_astra_v3_manifest_keys() {
	let s = server(memory());
	let (_, widget) = s.pair();
	let data = s.post("/widget", json!({"binding": widget}), "", "rec-1", 200);
	for key in [
		"terminal",
		"message",
		"week",
		"bars",
		"focus",
		"notice",
		"quota",
		"ternHeader",
		"agent1",
		"agent2",
		"phoneHeader",
		"notice1",
		"notice2",
		"notice3",
	] {
		assert!(data.get(key).is_some(), "missing Astra v3 widget key: {key}");
	}
}

#[test]
fn audio_ptt_route_buffers_16khz_pcm_and_serializes_against_carly_call() {
	let s = server(memory());
	let (token, _) = s.pair();
	s.poll(&token, 0);
	s.present(40, None);
	s.poll(&token, 0);

	let post_audio = |hold_id: &str, rate: &str, phase: &str, body: &[u8], expect_status: u16| {
		let mut stream = socket(s.addr);
		let req_head = format!(
			"POST /audio HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: \
			 application/octet-stream\r\nX-Hold-Id: {hold_id}\r\nX-Sample-Rate: {rate}\r\nX-Phase: \
			 {phase}\r\nContent-Length: {}\r\n\r\n",
			s.addr,
			body.len()
		);
		stream.write_all(req_head.as_bytes()).unwrap();
		stream.write_all(body).unwrap();
		response(stream, expect_status)
	};

	// Reject non-16000 sample rate.
	post_audio("h1", "48000", "chunk", &[], 400);

	// Stream two chunks + end (>= 0.2s = 6400 bytes).
	let chunk = vec![0x2Au8; 4000];
	post_audio("h1", "16000", "chunk", &chunk, 200);
	post_audio("old", "16000", "cancel", &[], 409);
	post_audio("old", "16000", "end", &[], 409);
	post_audio("old", "16000", "chunk", &chunk, 409);
	assert!(s.bridge.take_audio_event().is_none());
	post_audio("h1", "16000", "chunk", &chunk, 200);
	post_audio("h1", "16000", "end", &[], 200);
	match s.bridge.take_audio_event().expect("finished audio event") {
		G2AudioEvent::Finished { hold_id, pcm } => {
			assert_eq!(hold_id, "h1");
			assert_eq!(pcm.len(), 8000);
		},
		other => panic!("unexpected audio event: {other:?}"),
	}

	// Cancel empties buffer and emits Cancelled.
	post_audio("h2", "16000", "chunk", &chunk, 200);
	post_audio("h2", "16000", "cancel", &[], 200);
	assert_eq!(
		s.bridge.take_audio_event(),
		Some(G2AudioEvent::Cancelled { hold_id: "h2".into() })
	);

	// Active 48 kHz Carly call strictly rejects 16 kHz G2 PTT with 409!
	s.bridge.present(
		Frame {
			revision: 41,
			interaction_epoch: 41,
			mode: "call".into(),
			audio_policy: Some(AudioPolicy {
				ptt_allowed:         false,
				carly_call_active:   true,
				private_audio_ready: true,
				text_fallback:       false,
				sample_rate:         16_000,
				max_duration_ms:     30_000,
				silence_timeout_ms:  8_000,
			}),
			..Frame::default()
		},
		0,
		None,
		WidgetSummary::default(),
	);
	post_audio("h3", "16000", "chunk", &chunk, 409);
}

#[test]
fn ephemeral_loopback_cors_allows_installed_plugins_and_rejects_spoofed_origins() {
	let s = server(memory());
	let host = s.addr;

	for allowed in [
		"null",
		"http://127.0.0.1",
		"http://localhost",
		"https://appassets.androidplatform.net",
		"http://127.0.0.1:25341",
		"http://localhost:5173",
		"http://127.0.0.1:1",
		"http://localhost:65535",
	] {
		let ok = s.raw(
			&format!(
				"OPTIONS /pair HTTP/1.1\r\nHost: {host}\r\nOrigin: \
				 {allowed}\r\nAccess-Control-Request-Method: POST\r\n\r\n"
			),
			204,
		);
		assert!(
			ok.contains(&format!("Access-Control-Allow-Origin: {allowed}\r\n")),
			"missing ACAO for {allowed}: {ok}"
		);
		assert!(ok.contains("Access-Control-Allow-Private-Network: true\r\n"));
	}

	for origin in ["http://127.0.0.1:25341", "http://localhost:5173"] {
		let code = s.bridge.pair().unwrap();
		let body = format!(r#"{{"code":"{code}"}}"#);
		let reply = s.raw(
			&format!(
				"POST /pair HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nContent-Type: \
				 application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n{body}",
				body.len()
			),
			200,
		);
		assert!(reply.contains(&format!("Access-Control-Allow-Origin: {origin}\r\n")));
		let (_, payload) = reply.split_once("\r\n\r\n").unwrap();
		let json: Value = serde_json::from_str(payload).unwrap();
		assert_eq!(json["token"].as_str().unwrap().len(), 64);
		assert_eq!(json["widget"].as_str().unwrap().len(), 64);
		let _ = s.wake.recv_timeout(Duration::from_secs(1));
	}

	for rejected in [
		"https://evil.com",
		"http://127.0.0.1.evil.com:25341",
		"http://localhost.evil.com:5173",
		"http://127.0.0.1:0",
		"http://127.0.0.1:080",
		"http://127.0.0.1:99999",
		"http://127.0.0.1:65536",
		"http://127.0.0.1:25341/foo",
		"http://127.0.0.1:+25341",
		"http://127.0.0.1:-1",
		"http://127.0.0.1:",
		"http://127.0.0.1@evil.com:25341",
		"http://127.0.0.1:25341@evil.com",
		"http://127.0.0.1:25341?x=1",
		"http://127.0.0.1:25341#frag",
		"https://127.0.0.1:25341",
	] {
		let bad_preflight = s.raw(
			&format!(
				"OPTIONS /pair HTTP/1.1\r\nHost: {host}\r\nOrigin: \
				 {rejected}\r\nAccess-Control-Request-Method: POST\r\n\r\n"
			),
			403,
		);
		assert!(
			!bad_preflight.contains("Access-Control-Allow-Origin"),
			"unexpected ACAO on preflight for {rejected}"
		);
		assert!(!bad_preflight.contains("Access-Control-Allow-Private-Network"));

		let bad_post = s.raw(
			&format!(
				"POST /pair HTTP/1.1\r\nHost: {host}\r\nOrigin: {rejected}\r\nContent-Type: \
				 application/json\r\nContent-Length: 17\r\n\r\n{{\"code\":\"123456\"}}"
			),
			403,
		);
		assert!(
			!bad_post.contains("Access-Control-Allow-Origin"),
			"unexpected ACAO on POST for {rejected}"
		);
		assert!(!bad_post.contains("Access-Control-Allow-Private-Network"));
	}
}

#[test]
fn legacy_018_rollout_compat_works_while_v2_019_remains_strict() {
	let s = server(memory());
	let (token, _) = s.pair();
	let capability = s.bridge.protocol();
	let post_audio = |hold_id: &str, phase: &str, body: &[u8], expect_status: u16| {
		let mut stream = socket(s.addr);
		let req_head = format!(
			"POST /audio HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: \
			 application/octet-stream\r\nX-Hold-Id: {hold_id}\r\nX-Sample-Rate: 16000\r\nX-Phase: \
			 {phase}\r\nContent-Length: {}\r\n\r\n",
			s.addr,
			body.len()
		);
		stream.write_all(req_head.as_bytes()).unwrap();
		stream.write_all(body).unwrap();
		response(stream, expect_status)
	};

	// --- 1. Legacy 0.1.8 client (`pluginVersion: "0.1.8"`, no `session`) ---
	let poll_ver = |version: &str, seen: u64| {
		s.post(
			"/frame",
			json!({
				"protocol": 1,
				"pluginVersion": version,
				"wear": "worn",
				"ready": true,
				"seen": seen,
				"battery": 88,
				"ring": true,
			}),
			&token,
			"",
			200,
		)
	};
	poll_ver("0.1.8", 0);

	// Present a review frame WITH `commands: Some(capability)` (as APK always does).
	let review_frame = Frame {
		commands:          Some(capability.clone()),
		revision:          10,
		interaction_epoch: 10,
		mode:              "queue".into(),
		screen:            "question".into(),
		review:            true,
		focus_id:          "review:42".into(),
		audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
		..Default::default()
	};
	s.bridge.present(review_frame.clone(), 1, None, WidgetSummary::default());
	assert_eq!(poll_ver("0.1.8", 0)["revision"], 10);

	// Wrong target_id is still rejected for 0.1.8.
	s.post(
		"/gesture",
		json!({
			"commandId": "legacy-wrong",
			"revision": 10,
			"interactionEpoch": 10,
			"gesture": "select",
			"source": "ring",
			"targetId": "review:41",
		}),
		&token,
		"",
		409,
	);
	// Matching target_id on 0.1.8 succeeds without `session` and returns `ok: true, status: "applied"`.
	let legacy_confirm = s.post(
		"/gesture",
		json!({
			"commandId": "legacy-confirm",
			"revision": 10,
			"interactionEpoch": 10,
			"gesture": "select",
			"source": "ring",
			"targetId": "review:42",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(legacy_confirm["ok"], true);
	assert_eq!(legacy_confirm["status"], "applied");
	let taken = s.bridge.take_gesture().expect("0.1.8 review confirm queued");
	assert_eq!(taken.command_id.as_deref(), Some("legacy-confirm"));
	assert!(taken.session.is_none());

	// `runtime::resolve` also accepts 0.1.8 review confirm without `session`.
	{
		use crate::view::{
			g2::{display::hud::{GestureCtx, Hud, HudCmd, HudView}, runtime},
			g2_queue::Snapshot,
		};
		let mut hud = Hud::default();
		hud.view = HudView::Queue;
		let snap = Snapshot { revision: 42, review: true, waiting: 1, ..Default::default() };
		let ctx = GestureCtx {
			live: false, muted: false, speaking: false, waiting: 1, list: false,
			review: true, reading: false, limits_pages: 1, now_ms: 1000,
		};
		assert_eq!(
			runtime::resolve(&mut hud, &taken, &review_frame, &snap, ctx),
			Ok(HudCmd::QueueConfirm)
		);
	}

	// Concurrent 0.1.8 PTT: `/audio` chunk arrives BEFORE `/gesture hold_start`,
	// then `/gesture hold_start` arrives for the same holdId without wiping PCM!
	let home_frame = Frame {
		commands:          Some(capability.clone()),
		revision:          11,
		interaction_epoch: 11,
		mode:              "dashboard".into(),
		screen:            "home".into(),
		focus_id:          "home".into(),
		audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
		..Default::default()
	};
	s.bridge.present(home_frame, 0, None, WidgetSummary::default());
	assert_eq!(poll_ver("0.1.8", 10)["revision"], 11);

	let chunk = vec![0x33u8; 4_000];
	post_audio("ptt-legacy-1", "chunk", &chunk, 200);
	let legacy_hold = s.post(
		"/gesture",
		json!({
			"commandId": "legacy-hold",
			"revision": 11,
			"interactionEpoch": 11,
			"gesture": "hold_start",
			"source": "glasses_r",
			"targetId": "home",
			"holdId": "ptt-legacy-1",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(legacy_hold["ok"], true);
	assert_eq!(legacy_hold["status"], "applied");
	assert!(s.bridge.take_gesture().is_some());
	post_audio("ptt-legacy-1", "chunk", &chunk, 200);
	post_audio("ptt-legacy-1", "end", &[], 200);
	match s.bridge.take_audio_event().expect("legacy finished audio") {
		G2AudioEvent::Finished { hold_id, pcm } => {
			assert_eq!(hold_id, "ptt-legacy-1");
			assert_eq!(pcm.len(), 8_000, "pre-hold_start PCM must be preserved");
		},
		other => panic!("unexpected audio event: {other:?}"),
	}

	// Legacy 0.1.8 early `/audio` chunk followed by blocked `hold_start` (wear == "off")
	// must clear the stranded `ptt_active` buffer instead of leaving it wedged.
	let home_frame_off = Frame {
		commands:          Some(capability.clone()),
		revision:          12,
		interaction_epoch: 12,
		mode:              "dashboard".into(),
		screen:            "home".into(),
		focus_id:          "home".into(),
		audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
		..Default::default()
	};
	s.bridge.present(home_frame_off, 0, None, WidgetSummary::default());
	s.post(
		"/frame",
		json!({
			"protocol": 1,
			"pluginVersion": "0.1.8",
			"wear": "off",
			"ready": true,
			"seen": 11,
			"battery": 88,
			"ring": true,
		}),
		&token,
		"",
		200,
	);
	post_audio("ptt-legacy-off", "chunk", &chunk, 200);
	s.post(
		"/gesture",
		json!({
			"commandId": "legacy-hold-off",
			"revision": 12,
			"interactionEpoch": 12,
			"gesture": "hold_start",
			"source": "glasses_r",
			"targetId": "home",
			"holdId": "ptt-legacy-off",
		}),
		&token,
		"",
		400,
	);
	assert!(
		s.bridge.shared.state.lock().lens.ptt_active.is_none(),
		"blocked legacy hold_start must clear early ptt_active buffer"
	);
	poll_ver("0.1.8", 12);

	// --- 2. Upgrade to v2 0.1.9 client (`pluginVersion: "0.1.9"`) ---
	poll_ver("0.1.9", 12);
	let review_v2 = Frame {
		commands:          Some(capability.clone()),
		revision:          13,
		interaction_epoch: 13,
		mode:              "queue".into(),
		screen:            "question".into(),
		review:            true,
		focus_id:          "review:43".into(),
		audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
		..Default::default()
	};
	s.bridge.present(review_v2, 1, None, WidgetSummary::default());
	assert_eq!(poll_ver("0.1.9", 12)["revision"], 13);

	// Unreserved `/audio` before `hold_start` is strictly rejected for 0.1.9!
	post_audio("ptt-v2-unreserved", "chunk", &chunk, 409);

	// Missing `session` on 0.1.9 review is strictly rejected!
	s.post(
		"/gesture",
		json!({
			"commandId": "v2-no-session",
			"revision": 13,
			"interactionEpoch": 13,
			"gesture": "select",
			"source": "ring",
			"targetId": "review:43",
		}),
		&token,
		"",
		409,
	);
	// Unacknowledged review (`seen != 13`) with valid session is strictly rejected!
	s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "v2-unseen",
			"revision": 13,
			"interactionEpoch": 13,
			"gesture": "select",
			"source": "ring",
			"targetId": "review:43",
		}),
		&token,
		"",
		409,
	);
	// Acknowledge `seen: 13`; wrong target still rejected, matching target returns `received`.
	poll_ver("0.1.9", 13);
	s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "v2-wrong-target",
			"revision": 13,
			"interactionEpoch": 13,
			"gesture": "select",
			"source": "ring",
			"targetId": "review:42",
		}),
		&token,
		"",
		409,
	);
	let v2_confirm = s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "v2-ok",
			"revision": 13,
			"interactionEpoch": 13,
			"gesture": "select",
			"source": "ring",
			"targetId": "review:43",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(v2_confirm["ok"], false);
	assert_eq!(v2_confirm["status"], "received");
	assert_eq!(s.bridge.take_gesture().unwrap().command_id.as_deref(), Some("v2-ok"));
}

#[test]
fn telegram_ptt_cancel_gesture_succeeds_against_deferred_frame_and_stops_audio() {
	let s = server(memory());
	let (token, _) = s.pair();
	let capability = s.bridge.protocol();
	let poll_019 = |seen: u64| {
		s.post(
			"/frame",
			json!({
				"protocol": 1,
				"pluginVersion": "0.1.9",
				"wear": "worn",
				"ready": true,
				"seen": seen,
				"battery": 90,
				"ring": true,
			}),
			&token,
			"",
			200,
		)
	};
	poll_019(0);

	// 1. Thread frame (rev 10, epoch 5) displayed on glasses.
	s.bridge.present(
		Frame {
			commands:          Some(capability.clone()),
			revision:          10,
			interaction_epoch: 5,
			mode:              "telegram".into(),
			screen:            "thread".into(),
			focus_id:          "thread:tg42".into(),
			audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
			..Default::default()
		},
		0,
		None,
		WidgetSummary::default(),
	);
	assert_eq!(poll_019(0)["revision"], 10);

	// 2. Start G2 PTT hold on rev 10, epoch 5.
	let started = s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "hold-start-1",
			"revision": 10,
			"interactionEpoch": 5,
			"gesture": "hold_start",
			"source": "glasses_r",
			"targetId": "thread:tg42",
			"holdId": "ptt-tg-1",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(started["status"], "received");
	assert!(s.bridge.take_gesture().is_some());

	// 3. Phone transitions to dictation frame (rev 11, epoch 6); glasses defer it.
	s.bridge.present(
		Frame {
			commands:          Some(capability.clone()),
			revision:          11,
			interaction_epoch: 6,
			mode:              "telegram".into(),
			screen:            "dictation".into(),
			focus_id:          "dictation:tg42".into(),
			audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
			..Default::default()
		},
		0,
		None,
		WidgetSummary::default(),
	);
	assert_eq!(poll_019(10)["revision"], 11);

	// 4. Glasses still show rev 10, epoch 5 and send `back` to cancel dictation.
	let cancelled = s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "cancel-1",
			"revision": 10,
			"interactionEpoch": 5,
			"gesture": "back",
			"source": "glasses_r",
			"targetId": "thread:tg42",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(cancelled["status"], "received");
	let g = s.bridge.take_gesture().expect("deferred-frame PTT cancel must not be dropped");
	assert_eq!(g.gesture, "back");
	assert!(g.cancels_ptt);

	// 5. Subsequent `/audio` end for the cancelled hold is rejected with 409 and emits no audio.
	let mut stream = socket(s.addr);
	let req_head = format!(
		"POST /audio HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: \
		 application/octet-stream\r\nX-Hold-Id: ptt-tg-1\r\nX-Sample-Rate: 16000\r\nX-Phase: \
		 end\r\nContent-Length: 0\r\n\r\n",
		s.addr
	);
	stream.write_all(req_head.as_bytes()).unwrap();
	response(stream, 409);
	assert!(s.bridge.take_audio_event().is_none());

	// 6. Reverse race order (Order B): `POST /audio X-Phase: cancel` arrives
	//    BEFORE `POST /gesture back` on a deferred Telegram PTT hold. `back`
	//    still succeeds and suppresses the spurious `Cancelled` audio event.
	s.bridge.present(
		Frame {
			commands:          Some(capability.clone()),
			revision:          12,
			interaction_epoch: 7,
			mode:              "telegram".into(),
			screen:            "thread".into(),
			focus_id:          "thread:tg42".into(),
			audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
			..Default::default()
		},
		0,
		None,
		WidgetSummary::default(),
	);
	assert_eq!(poll_019(11)["revision"], 12);
	let started2 = s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "hold-start-2",
			"revision": 12,
			"interactionEpoch": 7,
			"gesture": "hold_start",
			"source": "glasses_r",
			"targetId": "thread:tg42",
			"holdId": "ptt-tg-2",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(started2["status"], "received");
	assert!(s.bridge.take_gesture().is_some());
	s.bridge.present(
		Frame {
			commands:          Some(capability.clone()),
			revision:          13,
			interaction_epoch: 8,
			mode:              "telegram".into(),
			screen:            "dictation".into(),
			focus_id:          "dictation:tg42".into(),
			audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
			..Default::default()
		},
		0,
		None,
		WidgetSummary::default(),
	);
	assert_eq!(poll_019(12)["revision"], 13);

	let mut cancel_stream = socket(s.addr);
	let cancel_head = format!(
		"POST /audio HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: \
		 application/octet-stream\r\nX-Hold-Id: ptt-tg-2\r\nX-Sample-Rate: 16000\r\nX-Phase: \
		 cancel\r\nContent-Length: 0\r\n\r\n",
		s.addr
	);
	cancel_stream.write_all(cancel_head.as_bytes()).unwrap();
	response(cancel_stream, 200);

	let cancelled2 = s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "cancel-2",
			"revision": 12,
			"interactionEpoch": 7,
			"gesture": "back",
			"source": "glasses_r",
			"targetId": "thread:tg42",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(cancelled2["status"], "received");
	let g2 = s.bridge.take_gesture().expect("Order B deferred-frame PTT cancel must succeed");
	assert_eq!(g2.gesture, "back");
	assert!(g2.cancels_ptt);
	assert!(
		s.bridge.take_audio_event().is_none(),
		"paired back gesture must clear the redundant Cancelled audio event"
	);

	// 7. After leaving dictation/review via `present()`, a prior short-tap `/audio cancel`
	//    must NOT let a stale `back` on the old (rev, epoch) bypass `sent_recent`.
	s.bridge.present(
		Frame {
			commands:          Some(capability.clone()),
			revision:          14,
			interaction_epoch: 9,
			mode:              "telegram".into(),
			screen:            "thread".into(),
			focus_id:          "thread:tg42".into(),
			audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
			..Default::default()
		},
		0,
		None,
		WidgetSummary::default(),
	);
	assert_eq!(poll_019(13)["revision"], 14);
	s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "hold-start-3",
			"revision": 14,
			"interactionEpoch": 9,
			"gesture": "hold_start",
			"source": "glasses_r",
			"targetId": "thread:tg42",
			"holdId": "ptt-tg-3",
		}),
		&token,
		"",
		200,
	);
	assert!(s.bridge.take_gesture().is_some());
	let mut short_cancel = socket(s.addr);
	let short_head = format!(
		"POST /audio HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nContent-Type: \
		 application/octet-stream\r\nX-Hold-Id: ptt-tg-3\r\nX-Sample-Rate: 16000\r\nX-Phase: \
		 cancel\r\nContent-Length: 0\r\n\r\n",
		s.addr
	);
	short_cancel.write_all(short_head.as_bytes()).unwrap();
	response(short_cancel, 200);
	// Phone leaves dictation back to `thread` (new epoch 10, screen != "dictation", !review).
	s.bridge.present(
		Frame {
			commands:          Some(capability.clone()),
			revision:          15,
			interaction_epoch: 10,
			mode:              "telegram".into(),
			screen:            "thread".into(),
			focus_id:          "thread:tg42".into(),
			audio_policy:      Some(AudioPolicy { ptt_allowed: true, ..Default::default() }),
			..Default::default()
		},
		0,
		None,
		WidgetSummary::default(),
	);
	assert_eq!(poll_019(14)["revision"], 15);
	// Stale `back` referencing the old (rev 14, epoch 9) MUST be rejected with 409!
	s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "stale-back-after-leave",
			"revision": 14,
			"interactionEpoch": 9,
			"gesture": "back",
			"source": "glasses_r",
			"targetId": "thread:tg42",
		}),
		&token,
		"",
		409,
	);
	// Normal `back` on the current (rev 15, epoch 10) succeeds WITHOUT `cancels_ptt`.
	s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "normal-back-15",
			"revision": 15,
			"interactionEpoch": 10,
			"gesture": "back",
			"source": "glasses_r",
			"targetId": "thread:tg42",
		}),
		&token,
		"",
		200,
	);
	let g_normal = s.bridge.take_gesture().expect("normal back");
	assert!(!g_normal.cancels_ptt);

	// 8. Defense-in-depth: v2 `hold_end` with `session` and omitted `interactionEpoch`
	//    must still be accepted (200), while non-`hold_end` with omitted `interactionEpoch`
	//    remains 400.
	let hold_end_no_epoch = s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "hold-end-no-epoch",
			"revision": 0,
			"gesture": "hold_end",
			"source": "glasses_r",
			"holdId": "ptt-tg-3",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(hold_end_no_epoch["status"], "received");
	assert_eq!(s.bridge.take_gesture().unwrap().gesture, "hold_end");
	s.post(
		"/gesture",
		json!({
			"session": capability.session,
			"commandId": "select-no-epoch",
			"revision": 15,
			"gesture": "select",
			"source": "glasses_r",
		}),
		&token,
		"",
		400,
	);
}

#[test]
fn learn_frame_fences_unseen_revision_stale_epoch_bad_target_and_duplicate_command_id() {
	let s = server(memory());
	let (token, _) = s.pair();
	let session = s.bridge.protocol().session;
	let _ = s.poll(&token, 0);

	// Present Learn Grade frame with generation-bound list targets.
	let good_target = "learn:grade:l1-base-rate:cue-l1-base-rate-1:good:3";
	let frame = Frame {
		commands:          Some(s.bridge.protocol()),
		protocol:          Some(1),
		revision:          101,
		interaction_epoch: 5,
		mode:              "learn".into(),
		screen:            "learn".into(),
		title:             "L1 · Базовая частота".into(),
		lines:             vec!["Что меняется при редком классе?".into()],
		footer:            "1×: Оценить · 2×: Назад".into(),
		review:            false,
		page:              1,
		pages:             1,
		focus_id:          "learn:grade:l1-base-rate:cue-l1-base-rate-1:3".into(),
		primary_action:    "apply_grade".into(),
		list_items:        vec![
			ListItem {
				id:        good_target.into(),
				label:     "Помню".into(),
				target_id: Some(good_target.into()),
				selected:  true,
				..ListItem::default()
			},
			ListItem {
				id:        "learn:grade:l1-base-rate:cue-l1-base-rate-1:again:3".into(),
				label:     "Снова".into(),
				target_id: Some("learn:grade:l1-base-rate:cue-l1-base-rate-1:again:3".into()),
				..ListItem::default()
			},
		],
		..Frame::default()
	};
	s.bridge.present(frame, 0, None, WidgetSummary::default());
	let polled = s.poll(&token, 0);
	assert_eq!(polled["mode"], "learn");
	assert_eq!(polled["screen"], "learn");

	// 1. Tap BEFORE glasses ACK `seen: 101` MUST be rejected as HTTP 409 Stale!
	s.post(
		"/gesture",
		json!({
			"session": session,
			"revision": 101,
			"interactionEpoch": 5,
			"gesture": "select",
			"source": "ring",
			"index": 0,
			"listIndex": 0,
			"targetId": good_target,
			"commandId": "learn-before-seen",
		}),
		&token,
		"",
		409,
	);
	assert!(s.bridge.take_gesture().is_none());

	// Glasses ACK `seen: 101`.
	let _ = s.poll(&token, 101);

	// 2. Mismatched targetId (old card) -> HTTP 409 Stale.
	s.post(
		"/gesture",
		json!({
			"session": session,
			"revision": 101,
			"interactionEpoch": 5,
			"gesture": "select",
			"source": "ring",
			"index": 0,
			"listIndex": 0,
			"targetId": "learn:grade:l1-base-rate:cue-l1-base-rate-1:good:2",
			"commandId": "learn-stale-target",
		}),
		&token,
		"",
		409,
	);

	// 3. Mismatched interactionEpoch -> HTTP 409 Stale.
	s.post(
		"/gesture",
		json!({
			"session": session,
			"revision": 101,
			"interactionEpoch": 4,
			"gesture": "select",
			"source": "ring",
			"index": 0,
			"listIndex": 0,
			"targetId": good_target,
			"commandId": "learn-stale-epoch",
		}),
		&token,
		"",
		409,
	);

	// 4. Valid Grade tap -> accepted once (`received`), duplicate `commandId` returns
	// ledger status without enqueueing a second gesture!
	let ok = s.post(
		"/gesture",
		json!({
			"session": session,
			"revision": 101,
			"interactionEpoch": 5,
			"gesture": "select",
			"source": "ring",
			"index": 0,
			"listIndex": 0,
			"targetId": good_target,
			"commandId": "learn-grade-1",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(ok["status"], "received");
	let dup = s.post(
		"/gesture",
		json!({
			"session": session,
			"revision": 101,
			"interactionEpoch": 5,
			"gesture": "select",
			"source": "ring",
			"index": 0,
			"listIndex": 0,
			"targetId": good_target,
			"commandId": "learn-grade-1",
		}),
		&token,
		"",
		200,
	);
	assert_eq!(dup["status"], "received");
	let taken = s.bridge.take_gesture().expect("single queued learn gesture");
	assert_eq!(taken.target_id.as_deref(), Some(good_target));
	assert!(s.bridge.take_gesture().is_none(), "duplicate commandId must never enqueue twice");
}
