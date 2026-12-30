//! Phone end of the Even Hub loopback link. Only capability digests and the
//! widget recipient binding survive the listener; no HUD or event content does.

mod assets;
mod http;
#[cfg(test)]
mod tests;

use std::{
	collections::VecDeque,
	net::{Ipv4Addr, TcpListener},
	sync::Arc,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use stencil_encoding::hex;
use stencil_secrets::Secrets;
use stencil_thread::Wake;
use tokio::sync::oneshot;

use self::http::{Action, Reply, Request};

const ACCOUNT: &str = "tern-g2-v1";
const SUMMARY_ACCOUNT: &str = "tern-even-summary-v1";
const STORE_ERROR: &str = "G2 credential storage unavailable";
const FRESH: Duration = Duration::from_secs(3);
const PIN_LIFE: Duration = Duration::from_secs(120);
const ALERT_LIFE: Duration = Duration::from_secs(300);
const MAX_GESTURES: usize = 16;

type Hash = [u8; 32];

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Credentials {
	lens:      Hash,
	widget:    Hash,
	recipient: Option<Hash>,
}

fn hash(value: &str) -> Hash {
	Sha256::digest(value.as_bytes()).into()
}

fn random<const N: usize>() -> Result<[u8; N], String> {
	let mut bytes = [0; N];
	getrandom::fill(&mut bytes).map_err(|_| "G2 randomness unavailable".to_owned())?;
	Ok(bytes)
}

fn pin() -> Result<String, String> {
	loop {
		let n = u32::from_le_bytes(random()?);
		if n < 4_294_000_000 {
			return Ok(format!("{:06}", n % 1_000_000));
		}
	}
}

struct Pin {
	code:     String,
	issued:   Instant,
	attempts: u8,
}

#[derive(Serialize)]
pub(super) struct Frame {
	pub revision: u64,
	pub mode:     String,
	pub title:    String,
	pub lines:    Vec<String>,
	pub page:     usize,
	pub pages:    usize,
}

pub(super) struct Status {
	pub paired:          bool,
	pub summary_enabled: bool,
	pub pin:             String,
	pub ready:           bool,
	pub wear:            String,
	pub seen:            u64,
}

#[derive(Default)]
struct Lens {
	last_poll: Option<Instant>,
	wear:      Option<String>,
	ready:     bool,
	seen:      u64,
	frame:     Option<(Instant, Frame)>,
	sent:      Option<(u64, Instant)>,
	gestures:  VecDeque<(u64, String)>,
}

impl Lens {
	fn clear(&mut self) {
		self.frame = None;
		self.sent = None;
		self.seen = 0;
		self.gestures.clear();
	}

	fn expire(&mut self) {
		if self.last_poll.is_some_and(|t| t.elapsed() >= FRESH) {
			self.ready = false;
			self.wear = Some("disconnected".into());
			self.last_poll = None;
			self.clear();
		} else if self
			.frame
			.as_ref()
			.is_some_and(|(t, _)| t.elapsed() >= FRESH)
		{
			self.clear();
		}
	}

	fn present(&mut self, frame: Frame) {
		self.expire();
		if !self.ready {
			return;
		}
		if self.sent.map(|(revision, _)| revision) != Some(frame.revision) {
			self.gestures.clear();
		}
		self.frame = Some((Instant::now(), frame));
	}

	fn current(&self, revision: u64) -> bool {
		self.ready
			&& self.sent.is_some_and(|(sent, _)| sent == revision)
			&& self
				.frame
				.as_ref()
				.is_some_and(|(_, frame)| frame.revision == revision)
	}
}

struct Alert {
	id:      String,
	started: Instant,
}

#[derive(Default)]
struct Widget {
	waiting:      usize,
	last_binding: Option<Instant>,
	pending:      Option<Alert>,
	finished:     VecDeque<String>,
}

impl Widget {
	fn remember(&mut self, id: String) {
		if !self.finished.contains(&id) {
			if self.finished.len() == 256 {
				self.finished.pop_front();
			}
			self.finished.push_back(id);
		}
	}

	fn finish(&mut self) {
		if let Some(alert) = self.pending.take() {
			self.remember(alert.id);
		}
	}

	fn present(&mut self, waiting: usize, event: Option<&str>, key: Hash) {
		self.waiting = waiting;
		let Some(event) = event.filter(|id| !id.is_empty() && waiting > 0) else {
			self.pending = None;
			return;
		};
		// Stable across retries/restarts, opaque to the native notification
		// client.
		let id = hex::encode(
			&Sha256::new()
				.chain_update(key)
				.chain_update(event)
				.finalize(),
		);
		if self.pending.as_ref().is_some_and(|alert| alert.id == id) {
			return;
		}
		self.pending = None;
		if !self.finished.contains(&id) {
			self.pending = Some(Alert { id, started: Instant::now() });
		}
	}

	fn notify(&mut self, received: Vec<String>) -> Reply {
		// The App can acknowledge after cancellation or replacement. Keep
		// those IDs too, even when no digest is currently queued.
		for id in received {
			if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) {
				self.remember(id);
			}
		}
		if let Some(alert) = &self.pending {
			if alert.started.elapsed() < ALERT_LIFE && !self.finished.contains(&alert.id) {
				return Reply::json(&json!({"notification": {
					"available": true, "id": alert.id, "title": "Tern",
					"description": format!("Ожидают: {}", self.waiting)
				}}));
			}
			self.finish();
		}
		Reply::json(&json!({"notification": {"available": false}}))
	}
}

#[derive(Default)]
struct State {
	summary_key: Option<Hash>,
	summary:     Option<(Instant, usize)>,
	credentials: Option<Credentials>,
	pin:         Option<Pin>,
	lens:        Lens,
	widget:      Widget,
}

impl State {
	fn summary(&self) -> Reply {
		let text = match self.summary {
			Some((at, n)) if at.elapsed() < FRESH => {
				format!("Tern · Ждут ответа: {n}. Для управления начни звонок с Carly.")
			},
			Some((at, n)) if at.elapsed() < Duration::from_secs(60) => format!(
				"Tern · {} с назад ждали ответа: {n}. Открой Tern для обновления.",
				at.elapsed().as_secs()
			),
			_ => String::from("Нет свежей сводки. Проверь подключение Tern к компьютеру."),
		};
		Reply::json(&json!({"choices":[{"message":{"role":"assistant","content":text}}]}))
	}

	fn expire_pin(&mut self) {
		if self
			.pin
			.as_ref()
			.is_some_and(|p| p.issued.elapsed() >= PIN_LIFE)
		{
			self.pin = None;
		}
	}
}

struct Shared {
	state: Mutex<State>,
	// Serialize key rotation and recipient changes, never hold state over store
	// I/O.
	store: Mutex<Secrets>,
	wake:  Wake,
}

fn save(store: &Secrets, credentials: Credentials) -> Result<(), u16> {
	let data = serde_json::to_vec(&credentials).map_err(|_| 500u16)?;
	store.set(ACCOUNT, &data).map_err(|_| 503u16)
}

impl Shared {
	fn redeem(&self, store: &Secrets, code: &str, accepted: Instant) -> Result<Reply, u16> {
		{
			let mut state = self.state.lock();
			state.expire_pin();
			let pin = state.pin.as_mut().ok_or(401u16)?;
			if accepted < pin.issued {
				return Err(401);
			}
			if hash(code) != hash(&pin.code) {
				pin.attempts -= 1;
				if pin.attempts == 0 {
					state.pin = None;
				}
				return Err(401);
			}
			state.pin = None;
		}
		let token = hex::encode(&random::<32>().map_err(|_| 503u16)?);
		let widget = hex::encode(&random::<32>().map_err(|_| 503u16)?);
		let credentials =
			Credentials { lens: hash(&token), widget: hash(&widget), recipient: None };
		save(store, credentials)?;
		self.state.lock().credentials = Some(credentials);
		Ok(Reply::json(&json!({"token":token, "widget":widget})))
	}

	fn widget(
		&self,
		store: &Secrets,
		binding: &str,
		recipient: Option<Hash>,
		accepted: Instant,
	) -> Result<Reply, u16> {
		let mut state = self.state.lock();
		let mut credentials = state.credentials.ok_or(401u16)?;
		if credentials.widget != hash(binding) {
			return Err(401);
		}
		if recipient.is_some() {
			if state.widget.last_binding.is_some_and(|t| accepted < t) {
				return Err(409);
			}
			state.widget.last_binding = Some(accepted);
		}
		drop(state);
		if recipient.is_some() && recipient != credentials.recipient {
			let replaced = credentials.recipient.is_some();
			credentials.recipient = recipient;
			save(store, credentials)?;
			let mut state = self.state.lock();
			if replaced {
				state.widget.finish();
			}
			state.credentials = Some(credentials);
		}
		let waiting = self.state.lock().widget.waiting;
		Ok(Reply::json(&json!({"title":"Tern", "summary":format!("Ожидают: {waiting}"),
			"detail":"Откройте Tern на телефоне"})))
	}

	fn handle(&self, request: Request, stream: &tokio::net::TcpStream) {
		let Request { accepted, action, bearer, recipient } = request;
		let mut wake = false;
		let mut sent = None;
		// The socket is writable. Commit each small response with one nonblocking
		// write before a newer poll, revocation or UI update can supersede it.
		let mut state = self.state.lock();
		let creds = state.credentials;
		let reply = match action {
			Action::Preflight => Reply::empty(204),
			Action::Models | Action::Summary if bearer.is_none() || bearer != state.summary_key => {
				Reply::empty(401)
			},
			Action::Models => Reply::json(&json!({"object":"list", "data":[{"id":"tern-summary"}]})),
			Action::Summary => {
				wake = true;
				state.summary()
			},
			// Serialize credential changes through the final write without
			// holding the UI's status/present mutex over key store I/O.
			Action::Pair { code } => {
				let active = state.pin.is_some();
				drop(state);
				let store = self.store.lock();
				self
					.redeem(&store, &code, accepted)
					.unwrap_or_else(Reply::empty)
					.send(stream);
				drop(store);
				if active {
					self.wake.wake();
				}
				return;
			},
			Action::Widget { binding } => {
				drop(state);
				let store = self.store.lock();
				self
					.widget(&store, &binding, recipient, accepted)
					.unwrap_or_else(Reply::empty)
					.send(stream);
				return;
			},
			Action::Notify { received_ids } => {
				if recipient.is_some()
					&& recipient == creds.and_then(|c| c.recipient)
					&& !state.widget.last_binding.is_some_and(|t| accepted < t)
				{
					state.widget.notify(received_ids)
				} else {
					Reply::empty(401)
				}
			},
			_ if !creds.is_some_and(|c| Some(c.lens) == bearer) => Reply::empty(401),
			Action::Frame { wear, ready, seen } => {
				wake = true;
				let lens = &mut state.lens;
				lens.expire();
				if lens.last_poll.is_some_and(|t| accepted < t) {
					Reply::empty(409)
				} else {
					lens.last_poll = Some(accepted);
					lens.ready = ready && wear == "worn";
					lens.wear = Some(wear);
					if !lens.ready {
						lens.clear();
					}
					lens.seen = if lens
						.sent
						.is_some_and(|(revision, at)| revision == seen && accepted >= at)
					{
						seen
					} else {
						0
					};
					if let Some((_, frame)) = &lens.frame {
						sent = Some(frame.revision);
						Reply::json(frame)
					} else {
						Reply::json(
							&json!({"revision":0,"mode":"idle","title":"","lines":[],"page":0,"pages":0}),
						)
					}
				}
			},
			Action::Gesture { revision, gesture } => {
				wake = true;
				let lens = &mut state.lens;
				lens.expire();
				if !lens.current(revision) || lens.sent.is_some_and(|(_, at)| accepted < at) {
					Reply::empty(409)
				} else if lens.gestures.len() == MAX_GESTURES {
					Reply::empty(429)
				} else {
					lens.gestures.push_back((revision, gesture));
					Reply::json(&json!({"ok":true}))
				}
			},
		};
		if reply.send(stream)
			&& let Some(revision) = sent
			&& !state
				.lens
				.sent
				.is_some_and(|(previous, _)| previous == revision)
		{
			state.lens.sent = Some((revision, Instant::now()));
		}
		drop(state);
		if wake {
			self.wake.wake();
		}
	}
}

pub(super) struct Bridge {
	shared: Arc<Shared>,
	stop:   Option<oneshot::Sender<()>>,
	worker: Option<std::thread::JoinHandle<()>>,
}

impl Bridge {
	#[cfg(target_os = "android")]
	pub(super) fn open(wake: Wake) -> Result<Self, String> {
		let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 47621)).map_err(|e| e.to_string())?;
		Self::start(wake, stencil_secrets::secrets(), listener)
	}

	fn start(wake: Wake, store: Secrets, listener: TcpListener) -> Result<Self, String> {
		listener.set_nonblocking(true).map_err(|e| e.to_string())?;
		let credentials = store
			.get(ACCOUNT)
			.map_err(|_| STORE_ERROR)?
			.map(|data| serde_json::from_slice(&data))
			.transpose()
			.map_err(|_| STORE_ERROR)?;
		let summary_key = store
			.get(SUMMARY_ACCOUNT)
			.map_err(|_| STORE_ERROR)?
			.map(|data| Hash::try_from(data).map_err(|_| STORE_ERROR))
			.transpose()?;
		let shared = Arc::new(Shared {
			state: Mutex::new(State { credentials, summary_key, ..State::default() }),
			store: Mutex::new(store),
			wake,
		});
		let (stop, stopped) = oneshot::channel();
		let runtime = tokio::runtime::Builder::new_current_thread()
			.enable_io()
			.enable_time()
			.build()
			.map_err(|e| e.to_string())?;
		let listener = {
			let _entered = runtime.enter();
			tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string())?
		};
		let server = shared.clone();
		let worker = stencil_thread::Builder::new("tern-g2", stencil_thread::Qos::User)
			.spawn(move || runtime.block_on(http::serve(listener, server, stopped)))
			.map_err(|e| e.to_string())?;
		Ok(Self { shared, stop: Some(stop), worker: Some(worker) })
	}

	/// A separate, revocable token for a content-free, read-only adapter.
	/// Neither the preview site nor a paired plugin can mint one.
	pub(super) fn issue_summary(&self) -> Result<String, String> {
		let token = hex::encode(&random::<32>()?);
		let key = hash(&token);
		let store = self.shared.store.lock();
		store.set(SUMMARY_ACCOUNT, &key).map_err(|_| STORE_ERROR)?;
		self.shared.state.lock().summary_key = Some(key);
		Ok(token)
	}

	pub(super) fn revoke_summary(&self) -> Result<(), String> {
		let store = self.shared.store.lock();
		store.delete(SUMMARY_ACCOUNT).map_err(|_| STORE_ERROR)?;
		self.shared.state.lock().summary_key = None;
		Ok(())
	}

	pub(super) fn pair(&self) -> Result<String, String> {
		let code = pin()?;
		let store = self.shared.store.lock();
		store.delete(ACCOUNT).map_err(|_| STORE_ERROR)?;
		let mut state = self.shared.state.lock();
		state.lens = Lens::default();
		state.widget = Widget::default();
		state.credentials = None;
		state.pin = Some(Pin { code: code.clone(), issued: Instant::now(), attempts: 5 });
		Ok(code)
	}

	/// Revocation must also work after "Текст на линзах" stopped the
	/// listener, including if something else now holds its port.
	#[cfg(target_os = "android")]
	pub(super) fn forget() -> Result<(), String> {
		let store = stencil_secrets::secrets();
		store.delete(SUMMARY_ACCOUNT).map_err(|_| STORE_ERROR)?;
		store
			.delete(ACCOUNT)
			.map(|_| ())
			.map_err(|_| STORE_ERROR.to_owned())
	}

	pub(super) fn unpair(&self) -> Result<(), String> {
		let store = self.shared.store.lock();
		*self.shared.state.lock() = State::default();
		store.delete(SUMMARY_ACCOUNT).map_err(|_| STORE_ERROR)?;
		store.delete(ACCOUNT).map_err(|_| STORE_ERROR.to_owned())?;
		Ok(())
	}

	pub(super) fn status(&self) -> Status {
		let mut state = self.shared.state.lock();
		state.expire_pin();
		state.lens.expire();
		Status {
			paired:          state.credentials.is_some(),
			summary_enabled: state.summary_key.is_some(),
			pin:             state
				.pin
				.as_ref()
				.map(|p| p.code.clone())
				.unwrap_or_default(),
			ready:           state.lens.ready,
			wear:            state.lens.wear.clone().unwrap_or_else(|| "unknown".into()),
			seen:            state.lens.seen,
		}
	}

	pub(super) fn present(&self, frame: Frame, waiting: usize, alert: Option<&str>, online: bool) {
		let mut state = self.shared.state.lock();
		state.summary = online.then(|| (Instant::now(), waiting));
		if let Some(credentials) = state.credentials {
			state.lens.present(frame);
			state.widget.present(waiting, alert, credentials.widget);
		}
	}

	pub(super) fn take_gesture(&self) -> Option<(u64, String)> {
		let mut state = self.shared.state.lock();
		let lens = &mut state.lens;
		lens.expire();
		lens
			.gestures
			.pop_front()
			.filter(|(revision, _)| lens.current(*revision))
	}
}

impl Drop for Bridge {
	fn drop(&mut self) {
		drop(self.stop.take());
		if let Some(worker) = self.worker.take() {
			let _ = worker.join();
		}
	}
}
