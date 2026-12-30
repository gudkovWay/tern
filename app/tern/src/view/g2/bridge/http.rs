//! One bounded HTTP/1.1 request per socket. No URL resolution, forwarding,
//! cookies, transfer codings or connection reuse.

use std::{
	sync::Arc,
	time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use tokio::{
	io::AsyncReadExt,
	net::{TcpListener, TcpStream},
	sync::oneshot,
	task::JoinSet,
};

use super::{Hash, Shared, assets::Asset, hash};

const MAX_HEAD: usize = 8192;
const MAX_BODY: usize = 8192;
const MAX_CONNECTIONS: usize = 12;
const DEADLINE: Duration = Duration::from_millis(750);

pub(super) struct Request {
	pub accepted:  Instant,
	pub action:    Action,
	pub bearer:    Option<Hash>,
	pub recipient: Option<Hash>,
}

pub(super) enum Action {
	Preflight,
	Models,
	Summary,
	Pair { code: String },
	Frame { wear: String, ready: bool, seen: u64 },
	Gesture { revision: u64, gesture: String },
	Widget { binding: String },
	Notify { received_ids: Vec<String> },
}

fn action(path: &str, body: &[u8]) -> Result<Action, u16> {
	// Serde also accepts positional arrays for structs. The wire protocol
	// doesn't.
	if body.trim_ascii_start().first() != Some(&b'{') {
		return Err(400);
	}
	// Deserialize directly into closed records, rejecting duplicates as well
	// as extra fields. In particular no widget defaults or plugin settings.
	macro_rules! decode {
		($($field:ident: $ty:ty),+) => {{
			#[derive(Deserialize)]
			#[serde(deny_unknown_fields, rename_all = "camelCase")]
			struct Body { $($field: $ty),+ }
			let Body { $($field),+ } = serde_json::from_slice(body).map_err(|_| 400u16)?;
			($($field),+)
		}};
	}
	Ok(match path {
		"/v1/chat/completions" => {
			// Even AI sends one user message. It is neither a call command nor
			// a request to send text to a pane. Discard it at this boundary.
			#[derive(Deserialize)]
			struct Message {
				role:    String,
				content: String,
			}
			#[derive(Deserialize)]
			struct Chat {
				messages: [Message; 1],
				#[serde(default)]
				stream:   bool,
			}
			let Chat { messages: [request], stream } =
				serde_json::from_slice(body).map_err(|_| 400u16)?;
			if request.role != "user" || request.content.trim().is_empty() || stream {
				return Err(400);
			}
			Action::Summary
		},
		"/pair" => {
			let code = decode!(code: String);
			if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
				return Err(400);
			}
			Action::Pair { code }
		},
		"/frame" => {
			let (wear, ready, seen) = decode!(wear: String, ready: bool, seen: u64);
			if !matches!(
				wear.as_str(),
				"worn" | "off" | "case" | "charging" | "unknown" | "disconnected" | "background"
			) {
				return Err(400);
			}
			Action::Frame { wear, ready, seen }
		},
		"/gesture" => {
			let (revision, gesture) = decode!(revision: u64, gesture: String);
			if !matches!(gesture.as_str(), "up" | "down" | "select" | "back" | "exit") {
				return Err(400);
			}
			Action::Gesture { revision, gesture }
		},
		"/widget" => Action::Widget { binding: decode!(binding: String) },
		"/notify" => {
			let received_ids = decode!(received_ids: Vec<String>);
			if received_ids.len() > 64
				|| received_ids
					.iter()
					.any(|s| s.trim().is_empty() || s.encode_utf16().count() > 256)
			{
				return Err(400);
			}
			Action::Notify { received_ids }
		},
		_ => return Err(404),
	})
}

enum Incoming {
	Preview(Asset),
	Api(Request),
}

struct Head<'a> {
	path:      &'a str,
	asset:     Option<Asset>,
	preflight: bool,
	length:    usize,
	bearer:    Option<Hash>,
	recipient: Option<Hash>,
}

fn head<'a>(bytes: &'a [u8], host: &str) -> Result<Head<'a>, u16> {
	let mut headers = [httparse::EMPTY_HEADER; 48];
	let mut request = httparse::Request::new(&mut headers);
	if !request.parse(bytes).map_err(|_| 400u16)?.is_complete() || request.version != Some(1) {
		return Err(400);
	}
	let get = |name: &str| -> Result<Option<&str>, u16> {
		let mut matches = request
			.headers
			.iter()
			.filter(|h| h.name.eq_ignore_ascii_case(name));
		let first = matches
			.next()
			.map(|h| std::str::from_utf8(h.value))
			.transpose()
			.map_err(|_| 400u16)?;
		if matches.next().is_some() {
			return Err(400);
		}
		Ok(first)
	};
	if get("Host")? != Some(host)
		|| get("Transfer-Encoding")?.is_some()
		|| get("Cookie")?.is_some()
		|| get("Content-Encoding")?.is_some()
	{
		return Err(400);
	}
	let path = request.path.ok_or(400u16)?;
	let asset = Asset::lookup(path);
	if asset.is_none()
		&& !matches!(
			path,
			"/pair"
				| "/frame"
				| "/gesture"
				| "/widget"
				| "/notify"
				| "/v1/models"
				| "/v1/chat/completions"
		) {
		return Err(404);
	}
	let length = get("Content-Length")?.unwrap_or("0");
	if !length.bytes().all(|b| b.is_ascii_digit()) {
		return Err(400);
	}
	let length = length.parse::<usize>().map_err(|_| 400u16)?;
	if length > MAX_BODY {
		return Err(413);
	}
	// These two routes are for the native Even App, not a web origin.
	if path.starts_with("/v1/") {
		if get("Origin")?.is_some() || get("X-EvenHub-Recipient-Id")?.is_some() {
			return Err(400);
		}
		if path == "/v1/models" {
			if request.method != Some("GET") || length != 0 {
				return Err(405);
			}
		} else if request.method != Some("POST") {
			return Err(405);
		}
	}
	let preflight = match request.method {
		Some("GET") if path == "/v1/models" => false,
		Some("GET") if asset.is_some() => {
			if length != 0
				|| get("Authorization")?.is_some()
				|| get("X-EvenHub-Recipient-Id")?.is_some()
				|| get("Service-Worker")?.is_some()
				|| matches!(get("Sec-Fetch-Dest")?, Some("serviceworker" | "worker" | "sharedworker"))
			{
				return Err(400);
			}
			return Ok(Head { path, asset, preflight: false, length, bearer: None, recipient: None });
		},
		_ if asset.is_some() => return Err(405),
		Some("OPTIONS") => {
			if length != 0
				|| get("Access-Control-Request-Method")? != Some("POST")
				|| get("Origin")?.is_none()
			{
				return Err(400);
			}
			true
		},
		Some("POST") => {
			let mut parts = get("Content-Type")?
				.unwrap_or_default()
				.split(';')
				.map(str::trim);
			if !parts
				.next()
				.unwrap_or_default()
				.eq_ignore_ascii_case("application/json")
				|| parts.any(|part| !part.eq_ignore_ascii_case("charset=utf-8"))
			{
				return Err(415);
			}
			false
		},
		_ => return Err(405),
	};
	let bearer = get("Authorization")?
		.and_then(|s| s.strip_prefix("Bearer "))
		.map(hash);
	let recipient = get("X-EvenHub-Recipient-Id")?;
	if recipient
		.is_some_and(|s| s.is_empty() || s.len() > 256 || !s.bytes().all(|b| b.is_ascii_graphic()))
	{
		return Err(400);
	}
	Ok(Head { path, asset, preflight, length, bearer, recipient: recipient.map(hash) })
}

async fn receive(stream: &mut TcpStream, host: &str, accepted: Instant) -> Result<Incoming, u16> {
	let mut bytes = [0; MAX_HEAD];
	let mut n = 0;
	let end = loop {
		let read = stream.read(&mut bytes[n..]).await.map_err(|_| 400u16)?;
		if read == 0 {
			return Err(400);
		}
		let start = n.saturating_sub(3);
		n += read;
		if let Some(pos) = bytes[start..n].windows(4).position(|s| s == b"\r\n\r\n") {
			break start + pos + 4;
		}
	};
	let head = head(&bytes[..end], host)?;
	if n - end > head.length {
		return Err(400);
	}
	if let Some(asset) = head.asset {
		return Ok(Incoming::Preview(asset));
	}
	let action = if head.path == "/v1/models" {
		Action::Models
	} else if head.preflight {
		Action::Preflight
	} else if n - end == head.length {
		action(head.path, &bytes[end..n])?
	} else {
		let mut body = vec![0; head.length];
		body[..n - end].copy_from_slice(&bytes[end..n]);
		stream
			.read_exact(&mut body[n - end..])
			.await
			.map_err(|_| 400u16)?;
		action(head.path, &body)?
	};
	Ok(Incoming::Api(Request { accepted, action, bearer: head.bearer, recipient: head.recipient }))
}

pub(super) struct Reply {
	status: u16,
	body:   String,
}

impl Reply {
	pub fn empty(status: u16) -> Self {
		Self { status, body: String::new() }
	}

	pub fn json(value: &impl Serialize) -> Self {
		match serde_json::to_string(value) {
			Ok(body) => Self { status: 200, body },
			Err(_) => Self::empty(500),
		}
	}

	pub fn send(self, stream: &TcpStream) -> bool {
		let status = self.status;
		let body = self.body;
		let extra = if status == 204 {
			"Access-Control-Allow-Methods: POST, OPTIONS\r\nAccess-Control-Allow-Headers: \
			 Content-Type, Authorization\r\nAccess-Control-Allow-Private-Network: true\r\n"
				.to_owned()
		} else {
			format!(
				"Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n",
				body.len()
			)
		};
		let response = format!(
			"HTTP/1.1 {status} \r\nConnection: close\r\nCache-Control: \
			 no-store\r\nAccess-Control-Allow-Origin: *\r\n{extra}\r\n{body}"
		);
		stream
			.try_write(response.as_bytes())
			.is_ok_and(|n| n == response.len())
	}
}

pub(super) async fn serve(
	listener: TcpListener,
	shared: Arc<Shared>,
	mut stopped: oneshot::Receiver<()>,
) {
	let Ok(addr) = listener.local_addr() else {
		return;
	};
	let host: Arc<str> = addr.to_string().into();
	let mut clients = JoinSet::new();
	loop {
		tokio::select! {
			biased;
			_ = &mut stopped => break,
			_ = clients.join_next(), if !clients.is_empty() => {},
			result = listener.accept() => {
				let Ok((mut stream, peer)) = result else {
					tokio::time::sleep(Duration::from_millis(50)).await;
					continue;
				};
				if !peer.ip().is_loopback() || clients.len() == MAX_CONNECTIONS {
					continue;
				}
				let accepted = Instant::now();
				let host = host.clone();
				let shared = shared.clone();
				clients.spawn(async move {
					let _ = tokio::time::timeout(DEADLINE, async {
						let request = receive(&mut stream, &host, accepted).await;
						match request {
							Ok(Incoming::Preview(asset)) => { let _ = asset.send(&mut stream).await; }
							Ok(Incoming::Api(request)) => {
								if stream.writable().await.is_ok() && accepted.elapsed() < DEADLINE {
									shared.handle(request, &stream);
								}
							}
							Err(status) => {
								if stream.writable().await.is_ok() {
									Reply::empty(status).send(&stream);
								}
							}
						}
					}).await;
				});
			}
		}
	}
}
