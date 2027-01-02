//! One bounded HTTP/1.1 request per socket. No URL resolution, forwarding,
//! transfer codings or connection reuse. Preview GETs ignore browser cookies;
//! POST API endpoints remain strict.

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
const MAX_AUDIO_BODY: usize = 64 * 1024;
const MAX_CONNECTIONS: usize = 12;
const DEADLINE: Duration = Duration::from_millis(750);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AudioPhase {
	Chunk,
	End,
	Cancel,
}

pub(super) struct Request {
	pub accepted:  Instant,
	pub action:    Action,
	pub bearer:    Option<Hash>,
	pub recipient: Option<Hash>,
	pub origin:    Option<String>,
}

pub(super) enum Action {
	Preflight,
	Pair {
		code: String,
		confirm: bool,
	},
	Frame {
		plugin_version: Option<String>,
		wear:            String,
		ready:           bool,
		seen:            u64,
		battery:         Option<u8>,
		ring:            bool,
		launch_source:   Option<String>,
		os_overlay_open: Option<bool>,
	},
	Receipt { command_id: String, session: String },
	Gesture {
		session:           Option<String>,
		revision:          u64,
		gesture:           String,
		source:            String,
		index:             Option<usize>,
		command_id:        Option<String>,
		interaction_epoch: Option<u64>,
		target_id:         Option<String>,
		list_index:        Option<usize>,
		menu_item_id:      Option<u8>,
		hold_id:           Option<String>,
	},
	Audio {
		hold_id:     String,
		sample_rate: u32,
		phase:       AudioPhase,
		pcm:         Vec<u8>,
	},
	Trace {
		payload: serde_json::Value,
	},
	Widget {
		binding: String,
	},
	Notify {
		received_ids: Vec<String>,
	},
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
		"/pair" => {
			let (code, protocol) = decode!(code: String, protocol: Option<u8>);
			if protocol.is_some_and(|v| v != 1) {
				return Err(426);
			}
			if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
				return Err(400);
			}
			Action::Pair { code, confirm: protocol.is_some() }
		},
		"/frame" => {
			#[derive(Deserialize)]
			#[serde(deny_unknown_fields, rename_all = "camelCase")]
			struct FrameBody {
				protocol: Option<u8>,
				plugin_version: Option<String>,
				wear:            String,
				ready:           bool,
				seen:            u64,
				battery:         Option<u8>,
				ring:            bool,
				#[serde(default)]
				launch_source:   Option<String>,
				#[serde(default)]
				os_overlay_open: Option<bool>,
			}
			let FrameBody {
				wear, ready, seen, battery, ring, launch_source, os_overlay_open, protocol, plugin_version,
			} = serde_json::from_slice(body).map_err(|_| 400u16)?;
			// Accept the previous installed Beta during an in-place rollout.
			if protocol.is_some_and(|v| v != 1) {
				return Err(426);
			}
			if protocol.is_some() != plugin_version.is_some()
				|| plugin_version.as_ref().is_some_and(|v| {
					v.len() > 32 || v.split('.').count() != 3
						|| v.split('.').any(|s| s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()))
				})
			{
				return Err(400);
			}
			if !matches!(
				wear.as_str(),
				"worn" | "off" | "case" | "charging" | "unknown" | "disconnected" | "background"
			) || battery.is_some_and(|pct| pct > 100)
				|| launch_source.as_deref().is_some_and(|s| s.len() > 64)
			{
				return Err(400);
			}
			Action::Frame { wear, ready, seen, battery, ring, launch_source, os_overlay_open, plugin_version }
		},
		"/receipt" => {
			let (command_id, session) = decode!(command_id: String, session: String);
			if command_id.trim().is_empty() || command_id.len() > 128 || session.len() != 32 {
				return Err(400);
			}
			Action::Receipt { command_id, session }
		},
		"/gesture" => {
			#[derive(Deserialize)]
			#[serde(deny_unknown_fields, rename_all = "camelCase")]
			struct GestureBody {
				session:           Option<String>,
				revision:          u64,
				gesture:           String,
				source:            String,
				#[serde(default)]
				index:             Option<usize>,
				#[serde(default)]
				command_id:        Option<String>,
				#[serde(default)]
				interaction_epoch: Option<u64>,
				#[serde(default)]
				target_id:         Option<String>,
				#[serde(default)]
				list_index:        Option<usize>,
				#[serde(default)]
				menu_item_id:      Option<u8>,
				#[serde(default)]
				hold_id:           Option<String>,
			}
			let GestureBody {
				session,
				revision,
				gesture,
				source,
				index,
				command_id,
				interaction_epoch,
				target_id,
				list_index,
				menu_item_id,
				hold_id,
			} = serde_json::from_slice(body).map_err(|_| 400u16)?;
			if !matches!(
				gesture.as_str(),
				"up" | "down" | "select" | "back" | "double" | "exit" | "hold_start" | "hold_end"
					| "menu"
			) || !matches!(source.as_str(), "glasses_r" | "glasses_l" | "ring" | "unknown")
				|| session.as_ref().is_some_and(|s| {
					s.len() != 32
						|| command_id.is_none()
						|| (gesture != "hold_end" && interaction_epoch.is_none())
				})
				|| command_id.as_deref().is_some_and(|s| s.trim().is_empty() || s.len() > 128)
				|| target_id.as_deref().is_some_and(|s| s.len() > 128)
				|| hold_id.as_deref().is_some_and(|s| s.trim().is_empty() || s.len() > 64)
			{
				return Err(400);
			}
			Action::Gesture {
				session,
				revision,
				gesture,
				source,
				index,
				command_id,
				interaction_epoch,
				target_id,
				list_index,
				menu_item_id,
				hold_id,
			}
		},
		"/trace" => {
			let payload: serde_json::Value = serde_json::from_slice(body).map_err(|_| 400u16)?;
			Action::Trace { payload }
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
	path:        &'a str,
	asset:       Option<Asset>,
	preflight:   bool,
	length:      usize,
	bearer:      Option<Hash>,
	recipient:   Option<Hash>,
	origin:      Option<&'a str>,
	audio_meta:  Option<(String, u32, AudioPhase)>,
}

fn is_valid_loopback_port(port: &str) -> bool {
	!port.is_empty()
		&& !port.starts_with('0')
		&& port.bytes().all(|b| b.is_ascii_digit())
		&& port.parse::<u16>().is_ok_and(|p| p > 0)
}

fn allowed_origin(origin: &str) -> bool {
	if matches!(
		origin,
		"null"
			| "http://127.0.0.1"
			| "http://localhost"
			| "https://appassets.androidplatform.net"
	) {
		return true;
	}
	origin
		.strip_prefix("http://127.0.0.1:")
		.or_else(|| origin.strip_prefix("http://localhost:"))
		.is_some_and(is_valid_loopback_port)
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
		|| get("Content-Encoding")?.is_some()
	{
		return Err(400);
	}
	let path = request.path.ok_or(400u16)?;
	let asset = Asset::lookup(path);
	if asset.is_none()
		&& !matches!(
			path,
			"/pair" | "/frame" | "/gesture" | "/receipt" | "/widget" | "/notify" | "/audio" | "/trace"
		)
	{
		return Err(404);
	}
	let length = get("Content-Length")?.unwrap_or("0");
	if !length.bytes().all(|b| b.is_ascii_digit()) {
		return Err(400);
	}
	let length = length.parse::<usize>().map_err(|_| 400u16)?;
	let max_body = if path == "/audio" { MAX_AUDIO_BODY } else { MAX_BODY };
	if length > max_body {
		return Err(413);
	}
	let mut audio_meta = None;
	let (preflight, origin) = match request.method {
		Some("GET") if asset.is_some() => {
			// Browsers/WebViews may attach cookies to localhost GETs; ignore
			// cookies on public preview assets while keeping POST API strict.
			if length != 0
				|| get("Authorization")?.is_some()
				|| get("X-EvenHub-Recipient-Id")?.is_some()
				|| get("Service-Worker")?.is_some()
				|| matches!(get("Sec-Fetch-Dest")?, Some("serviceworker" | "worker" | "sharedworker"))
			{
				return Err(400);
			}
			return Ok(Head {
				path,
				asset,
				preflight: false,
				length,
				bearer: None,
				recipient: None,
				origin: None,
				audio_meta: None,
			});
		},
		_ if asset.is_some() => return Err(405),
		Some("OPTIONS") => {
			if length != 0
				|| get("Cookie")?.is_some()
				|| get("Access-Control-Request-Method")? != Some("POST")
			{
				return Err(400);
			}
			let origin = get("Origin")?.ok_or(400u16)?;
			if !allowed_origin(origin) {
				return Err(403);
			}
			(true, Some(origin))
		},
		Some("POST") => {
			if get("Cookie")?.is_some() {
				return Err(400);
			}
			let origin = get("Origin")?;
			if let Some(origin) = origin
				&& !allowed_origin(origin)
			{
				return Err(403);
			}
			if path == "/audio" {
				let ct = get("Content-Type")?.unwrap_or_default();
				let main_ct = ct.split(';').next().unwrap_or_default().trim();
				if !main_ct.eq_ignore_ascii_case("application/octet-stream")
					&& !main_ct.eq_ignore_ascii_case("audio/pcm")
				{
					return Err(415);
				}
				let hold_id = get("X-Hold-Id")?.ok_or(400u16)?;
				if hold_id.is_empty()
					|| hold_id.len() > 64
					|| !hold_id.bytes().all(|b| b.is_ascii_graphic())
				{
					return Err(400);
				}
				let sample_rate = get("X-Sample-Rate")?
					.unwrap_or("16000")
					.parse::<u32>()
					.map_err(|_| 400u16)?;
				if sample_rate != 16_000 {
					return Err(400);
				}
				let phase = match get("X-Phase")?.unwrap_or("chunk") {
					"chunk" => AudioPhase::Chunk,
					"end" => AudioPhase::End,
					"cancel" => AudioPhase::Cancel,
					_ => return Err(400),
				};
				if length % 2 != 0 {
					return Err(400);
				}
				audio_meta = Some((hold_id.to_owned(), sample_rate, phase));
			} else {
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
			}
			(false, origin)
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
	Ok(Head {
		path,
		asset,
		preflight,
		length,
		bearer,
		recipient: recipient.map(hash),
		origin,
		audio_meta,
	})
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
	let action = if head.preflight {
		Action::Preflight
	} else if let Some((hold_id, sample_rate, phase)) = head.audio_meta {
		let pcm = if n - end == head.length {
			bytes[end..n].to_vec()
		} else {
			let mut body = vec![0; head.length];
			body[..n - end].copy_from_slice(&bytes[end..n]);
			stream
				.read_exact(&mut body[n - end..])
				.await
				.map_err(|_| 400u16)?;
			body
		};
		Action::Audio { hold_id, sample_rate, phase, pcm }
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
	Ok(Incoming::Api(Request {
		accepted,
		action,
		bearer: head.bearer,
		recipient: head.recipient,
		origin: head.origin.map(str::to_owned),
	}))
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
		Self::json_status(200, value)
	}

	pub fn json_status(status: u16, value: &impl Serialize) -> Self {
		match serde_json::to_string(value) {
			Ok(body) => Self { status, body },
			Err(_) => Self::empty(500),
		}
	}

	pub fn send(self, stream: &TcpStream, origin: Option<&str>) -> bool {
		let status = self.status;
		let body = self.body;
		let allow_origin = origin
			.map(|o| format!("Access-Control-Allow-Origin: {o}\r\nVary: Origin\r\n"))
			.unwrap_or_default();
		let extra = if status == 204 {
			let pna = if origin.is_some() {
				"Access-Control-Allow-Private-Network: true\r\n"
			} else {
				""
			};
			format!(
				"Access-Control-Allow-Methods: POST, OPTIONS\r\nAccess-Control-Allow-Headers: \
				 Content-Type, Authorization, X-Hold-Id, X-Sample-Rate, X-Phase\r\n{pna}"
			)
		} else {
			format!(
				"Content-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n",
				body.len()
			)
		};
		let response = format!(
			"HTTP/1.1 {status} \r\nConnection: close\r\nCache-Control: \
			 no-store\r\n{allow_origin}{extra}\r\n{body}"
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
	// Device expiry and privacy clearing must not require another HTTP request
	// or a visible Android window. A detached producer never renews its lease.
	#[cfg(target_os = "android")]
	let mut maintenance = tokio::time::interval(Duration::from_secs(2));
	loop {
		tokio::select! {
			biased;
			_ = &mut stopped => break,
			_ = async {
				#[cfg(target_os = "android")]
				maintenance.tick().await;
				#[cfg(not(target_os = "android"))]
				std::future::pending::<()>().await;
			} => {
				let mut state = shared.state.lock();
				let was_ready = state.lens.ready;
				let renew = state.lens.expire();
				if renew || was_ready != state.lens.ready {
					drop(state);
					shared.wake.wake();
				}
			},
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
									Reply::empty(status).send(&stream, None);
								}
							}
						}
					}).await;
				});
			}
		}
	}
}
