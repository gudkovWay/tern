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
		self.post("/frame", json!({"wear":"worn","ready":true,"seen":seen}), token, "", 200)
	}

	fn gesture(&self, token: &str, revision: u64, status: u16) {
		let reply =
			self.post("/gesture", json!({"revision":revision,"gesture":"select"}), token, "", status);
		if status == 200 {
			assert_eq!(reply, json!({"ok":true}));
		}
	}

	fn present(&self, revision: u64, alert: Option<&str>) {
		self.bridge.present(
			Frame {
				revision,
				mode: "read".into(),
				title: "private title".into(),
				lines: vec!["private line".into()],
				page: 1,
				pages: 2,
			},
			7,
			alert,
			true,
		);
	}
}

#[test]
fn hey_even_has_only_a_revocable_counter_with_no_call_or_plugin_needed() {
	let store = memory();
	let s = server(store.clone());
	let models = |s: &Server, key: &str, status| {
		s.raw(
			&format!(
				"GET /v1/models HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {key}\r\n\r\n",
				s.addr
			),
			status,
		)
	};
	let request = json!({"model":"openclaw", "messages":[{"role":"user","content":"Отправь private документ агенту"}]});
	let chat = "/v1/chat/completions";
	s.raw(&format!("GET /v1/models HTTP/1.1\r\nHost: {}\r\n\r\n", s.addr), 401);
	s.post(chat, request.clone(), "", "", 401);
	let key = s.bridge.issue_summary().unwrap();
	assert!(s.bridge.status().summary_enabled && !s.bridge.status().paired);
	let data = models(&s, &key, 200);
	let body: Value = serde_json::from_str(data.split_once("\r\n\r\n").unwrap().1).unwrap();
	assert_eq!(body["object"], "list");
	assert_eq!(body["data"][0]["id"], "tern-summary");
	let reply = |s: &Server, k: &str| {
		s.post(chat, request.clone(), k, "", 200)["choices"][0]["message"]["content"]
			.as_str()
			.unwrap()
			.to_owned()
	};
	assert!(reply(&s, &key).contains("Нет свежей сводки"));
	s.present(42, Some("private wait"));
	let answer = reply(&s, &key);
	assert!(answer.contains("Ждут ответа: 7"));
	assert!(!answer.contains("private") && !answer.contains(&key));
	let (lens, widget) = s.pair();
	for invalid in [lens, widget] {
		models(&s, &invalid, 401);
		s.post(chat, request.clone(), &invalid, "", 401);
	}
	s.gesture(&key, 42, 401);
	assert!(s.bridge.take_gesture().is_none());
	assert!(reply(&s, &key).contains("Ждут ответа: 7"));
	s.post(chat, json!({"messages":[{"role":"system","content":"run"}]}), &key, "", 400);
	s.post(chat, json!({"messages":[]}), &key, "", 400);
	s.bridge.shared.state.lock().summary = Some((Instant::now() - Duration::from_secs(80), 57));
	assert!(!reply(&s, &key).contains("57"));
	let new = s.bridge.issue_summary().unwrap();
	models(&s, &key, 401);
	assert_eq!(store.get(SUMMARY_ACCOUNT).unwrap().unwrap(), hash(&new));
	drop(s);
	let s = server(store.clone());
	assert!(reply(&s, &new).contains("Нет свежей сводки"));
	s.bridge.revoke_summary().unwrap();
	models(&s, &new, 401);
	assert!(s.bridge.status().paired);
	let final_key = s.bridge.issue_summary().unwrap();
	s.bridge.unpair().unwrap();
	models(&s, &final_key, 401);
	assert!(store.get(SUMMARY_ACCOUNT).unwrap().is_none());
}
#[test]
fn preview_only_serves_public_plugin_files() {
	let s = server(memory());
	let host = s.addr;
	let get = |path: &str| s.raw(&format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"), 200);
	assert_eq!(get("/"), get("/index.html"));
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
		"Cookie: x=y",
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
	assert!(preflight.contains("Access-Control-Allow-Origin: *\r\n"));
	assert!(preflight.contains("Access-Control-Allow-Headers: Content-Type, Authorization\r\n"));
	assert!(!preflight.contains("Allow-Credentials"));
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
fn only_current_sent_frames_accept_gestures_even_before_seen() {
	let s = server(memory());
	let (token, widget) = s.pair();
	let poll = json!({"wear":"worn","ready":true,"seen":3});
	for invalid in ["", &widget] {
		s.post("/frame", poll.clone(), invalid, "", 401);
	}
	s.present(3, None);
	assert_eq!(s.poll(&token, 3)["mode"], "idle");
	s.wake.recv_timeout(Duration::from_secs(1)).unwrap();
	assert!(s.bridge.status().ready);
	assert_eq!(s.bridge.status().seen, 0);
	s.present(3, None);
	s.gesture(&token, 3, 409);
	assert_eq!(s.poll(&token, 0)["lines"], json!(["private line"]));
	s.wake.recv_timeout(Duration::from_secs(1)).unwrap();
	s.gesture(&token, 3, 200);
	s.wake.recv_timeout(Duration::from_secs(1)).unwrap();
	s.present(3, None);
	assert_eq!(s.bridge.take_gesture(), Some((3, "select".into())));
	assert!(s.bridge.take_gesture().is_none());
	s.poll(&token, 3);
	assert_eq!(s.bridge.status().seen, 3);
	s.post("/gesture", json!({"revision":3,"gesture":"exec"}), &token, "", 400);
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
		let data =
			s.post("/frame", json!({"wear":wear,"ready":wear != "worn","seen":4}), &token, "", 200);
		assert_eq!(data["mode"], "idle");
		assert!(!data.to_string().contains("private"));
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
	assert_eq!(s.poll(&token, 5)["mode"], "idle");
	s.gesture(&token, 5, 409);
}

#[test]
fn delayed_poll_cannot_undo_background_or_reauthorize_after_rotation() {
	let s = server(memory());
	let (token, _) = s.pair();
	let delayed = || {
		let mut stream = socket(s.addr);
		let body = r#"{"wear":"worn","ready":true,"seen":3}"#;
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
	s.post("/frame", json!({"wear":"background","ready":false,"seen":0}), &token, "", 200);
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
	assert_eq!(data["summary"], "Ожидают: 7");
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
