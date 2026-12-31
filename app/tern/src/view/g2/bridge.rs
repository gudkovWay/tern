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
const STORE_ERROR: &str = "G2 credential storage unavailable";
const FRESH: Duration = Duration::from_secs(3);
const PIN_LIFE: Duration = Duration::from_secs(120);
const ALERT_LIFE: Duration = Duration::from_secs(300);
const MAX_GESTURES: usize = 16;
const SENT_RING_CAP: usize = 3;

type Hash = [u8; 32];

fn ct_eq(a: &Hash, b: &Hash) -> bool {
	let mut diff = 0u8;
	for i in 0..32 {
		diff |= a[i] ^ b[i];
	}
	diff == 0
}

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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudData {
	/// "dashboard" | "tree" | "thread" | "voice_dictate" | "voice_review" | "call" | "queue"
	pub kind:          String,
	pub date:          String,
	pub time:          String,
	pub battery:       Option<u8>,
	pub unread_total:  usize,
	pub week_pct:      Option<u8>,
	pub limits_sub:    String,
	pub usdt_rub:      String,
	pub omp_count:     usize,
	pub agy_count:     usize,
	pub waiting_count: usize,
	pub rtt:           String,
	pub online:        bool,
	pub sessions:      Vec<HudSession>,
	pub chats:         Vec<HudChat>,
	pub selected_chat: usize,
	pub delivery:      Option<HudDelivery>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub tree:          Option<HudTree>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub thread:        Option<HudThread>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub voice:         Option<HudVoice>,
}

impl HudData {
	/// Scrubs private notification, delivery, tree, thread, and voice fields
	/// so no private phone content ever leaves the local loopback bridge.
	#[cfg_attr(not(test), allow(dead_code))]
	pub(crate) fn scrub_private(&mut self) {
		self.chats.clear();
		self.selected_chat = 0;
		self.delivery = None;
		self.tree = None;
		self.thread = None;
		self.voice = None;
	}
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudSession {
	pub harness: String,
	pub name:    String,
	pub state:   String,
	pub urgent:  bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudChat {
	pub id:      String,
	pub name:    String,
	pub count:   usize,
	pub age:     String,
	pub preview: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudDelivery {
	pub app:  String,
	pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudTree {
	/// "apps" | "chats"
	pub level: String,
	pub apps:  Vec<HudTreeApp>,
	pub chats: Vec<HudTreeChat>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudTreeApp {
	pub id:     String,
	pub label:  String,
	pub sub:    String,
	pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudTreeChat {
	pub id:       String,
	pub name:     String,
	pub count:    usize,
	pub age:      String,
	pub preview:  String,
	pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudThread {
	pub app:       String,
	pub chat:      String,
	pub count:     usize,
	pub can_reply: bool,
	pub messages:  Vec<HudThreadMsg>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudThreadMsg {
	pub sender: String,
	pub time:   String,
	pub text:   String,
	pub latest: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudVoice {
	pub chat:        String,
	/// "dictating" | "review"
	pub stage:       String,
	pub elapsed_sec: u32,
	pub text:        String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Frame {
	pub revision:          u64,
	#[serde(skip)]
	pub interaction_epoch: u64,
	pub mode:              String,
	pub title:             String,
	pub lines:             Vec<String>,
	pub right_lines:       Vec<String>,
	pub footer:            String,
	pub review:            bool,
	pub page:              usize,
	pub pages:             usize,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub hud:               Option<HudData>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WidgetSummary {
	pub title:   String,
	pub summary: String,
	pub detail:  String,
}

impl Default for WidgetSummary {
	fn default() -> Self {
		Self {
			title:   String::from("Tern"),
			summary: String::from("Ожидают: 0"),
			detail:  String::from("Откройте Tern на телефоне"),
		}
	}
}

pub(super) struct Status {
	pub paired:  bool,
	pub pin:     String,
	pub ready:   bool,
	pub wear:    String,
	pub seen:    u64,
	pub battery: Option<u8>,
	pub ring:    bool,
}

struct SentFrame {
	revision:          u64,
	interaction_epoch: u64,
	mode:              String,
	review:            bool,
	at:                Instant,
}

#[derive(Default)]
struct Lens {
	last_poll:   Option<Instant>,
	wear:        Option<String>,
	ready:       bool,
	seen:        u64,
	battery:     Option<u8>,
	ring:        bool,
	#[cfg(target_os = "android")]
	dirty:       bool,
	frame:       Option<(Instant, Frame)>,
	sent_recent: VecDeque<SentFrame>,
	gestures:    VecDeque<(u64, String, String, Option<usize>)>,
}

impl Lens {
	fn clear(&mut self) {
		self.frame = None;
		self.sent_recent.clear();
		self.seen = 0;
		self.gestures.clear();
	}

	fn expire(&mut self) {
		if self.last_poll.is_some_and(|t| t.elapsed() >= FRESH) {
			self.ready = false;
			self.wear = Some("disconnected".into());
			self.battery = None;
			self.ring = false;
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
		let same_interaction = self.frame.as_ref().is_some_and(|(_, prev)| {
			prev.mode == frame.mode
				&& prev.review == frame.review
				&& prev.interaction_epoch == frame.interaction_epoch
		});
		if !same_interaction {
			self.gestures.clear();
			self.sent_recent.clear();
		}
		self.frame = Some((Instant::now(), frame));
	}

	fn record_sent(&mut self, revision: u64, interaction_epoch: u64, mode: String, review: bool) {
		if self
			.sent_recent
			.iter()
			.any(|s| s.revision == revision && s.interaction_epoch == interaction_epoch)
		{
			return;
		}
		if self.sent_recent.len() >= SENT_RING_CAP {
			self.sent_recent.pop_front();
		}
		self.sent_recent.push_back(SentFrame {
			revision,
			interaction_epoch,
			mode,
			review,
			at: Instant::now(),
		});
	}

	fn current(&self, revision: u64) -> bool {
		if !self.ready {
			return false;
		}
		let Some((_, frame)) = &self.frame else {
			return false;
		};
		self.sent_recent.iter().any(|s| {
			s.revision == revision
				&& s.interaction_epoch == frame.interaction_epoch
				&& s.mode == frame.mode
				&& s.review == frame.review
		})
	}

	fn can_gesture(&self, revision: u64, accepted: Instant) -> bool {
		if !self.ready {
			return false;
		}
		let Some((_, frame)) = &self.frame else {
			return false;
		};
		self.sent_recent.iter().any(|s| {
			s.revision == revision
				&& s.interaction_epoch == frame.interaction_epoch
				&& s.mode == frame.mode
				&& s.review == frame.review
				&& accepted >= s.at
		})
	}
}

struct Alert {
	id:      String,
	started: Instant,
}

#[derive(Default)]
struct Widget {
	waiting:      usize,
	summary:      WidgetSummary,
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

	fn present(&mut self, waiting: usize, alert: Option<&str>, summary: WidgetSummary, key: Hash) {
		self.waiting = waiting;
		self.summary = summary;
		let Some(event) = alert.filter(|id| !id.is_empty() && waiting > 0) else {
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
	credentials: Option<Credentials>,
	pin:         Option<Pin>,
	lens:        Lens,
	widget:      Widget,
}

impl State {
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
			if !ct_eq(&hash(code), &hash(&pin.code)) {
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
		if !ct_eq(&credentials.widget, &hash(binding)) {
			return Err(401);
		}
		if recipient.is_some() {
			if state.widget.last_binding.is_some_and(|t| accepted < t) {
				return Err(409);
			}
			state.widget.last_binding = Some(accepted);
		}
		drop(state);
		if let Some(new_recipient) = recipient
			&& credentials
				.recipient
				.as_ref()
				.is_none_or(|old| !ct_eq(old, &new_recipient))
		{
			let replaced = credentials.recipient.is_some();
			credentials.recipient = Some(new_recipient);
			save(store, credentials)?;
			let mut state = self.state.lock();
			if replaced {
				state.widget.finish();
			}
			state.credentials = Some(credentials);
		}
		let summary = self.state.lock().widget.summary.clone();
		Ok(Reply::json(&json!({
			"title": summary.title,
			"summary": summary.summary,
			"detail": summary.detail,
		})))
	}

	fn handle(&self, request: Request, stream: &tokio::net::TcpStream) {
		let Request { accepted, action, bearer, recipient, origin } = request;
		let origin = origin.as_deref();
		let mut wake = false;
		let mut sent = None;
		// The socket is writable. Commit each small response with one nonblocking
		// write before a newer poll, revocation or UI update can supersede it.
		let mut state = self.state.lock();
		let creds = state.credentials;
		let reply = match action {
			Action::Preflight => Reply::empty(204),
			// Serialize credential changes through the final write without
			// holding the UI's status/present mutex over key store I/O.
			Action::Pair { code } => {
				let active = state.pin.is_some();
				drop(state);
				let store = self.store.lock();
				self
					.redeem(&store, &code, accepted)
					.unwrap_or_else(Reply::empty)
					.send(stream, origin);
				drop(store);
				if active {
					#[cfg(target_os = "android")]
					{
						self.state.lock().lens.dirty = true;
					}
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
					.send(stream, origin);
				return;
			},
			Action::Notify { received_ids } => {
				let recipient_ok = match (recipient.as_ref(), creds.and_then(|c| c.recipient)) {
					(Some(got), Some(expected)) => ct_eq(got, &expected),
					_ => false,
				};
				if recipient_ok && !state.widget.last_binding.is_some_and(|t| accepted < t) {
					state.widget.notify(received_ids)
				} else {
					Reply::empty(401)
				}
			},
			_ if !match (creds, bearer.as_ref()) {
				(Some(c), Some(got)) => ct_eq(&c.lens, got),
				_ => false,
			} => Reply::empty(401),
			Action::Frame { wear, ready, seen, battery, ring } => {
				let lens = &mut state.lens;
				lens.expire();
				if lens.last_poll.is_some_and(|t| accepted < t) {
					Reply::empty(409)
				} else {
					let prev_ready = lens.ready;
					let prev_battery = lens.battery;
					let prev_ring = lens.ring;
					let prev_seen = lens.seen;
					let wear_changed = lens.wear.as_deref() != Some(wear.as_str());

					lens.last_poll = Some(accepted);
					lens.ready = ready && wear == "worn";
					lens.wear = Some(wear);
					lens.battery = battery;
					lens.ring = ring;
					if !lens.ready {
						lens.clear();
					}
					lens.seen = if lens
						.sent_recent
						.iter()
						.any(|s| s.revision == seen && accepted >= s.at)
					{
						seen
					} else {
						0
					};
					let state_changed = wear_changed
						|| lens.ready != prev_ready
						|| lens.battery != prev_battery
						|| lens.ring != prev_ring
						|| lens.seen != prev_seen
						|| (lens.frame.is_none() && lens.ready);
					wake = state_changed;
					#[cfg(target_os = "android")]
					if state_changed {
						lens.dirty = true;
					}
					if let Some((_, frame)) = &lens.frame {
						sent = Some((
							frame.revision,
							frame.interaction_epoch,
							frame.mode.clone(),
							frame.review,
						));
						Reply::json(frame)
					} else {
						Reply::json(&json!({
							"revision": 0,
							"mode": "idle",
							"title": "",
							"lines": [],
							"rightLines": [],
							"footer": "",
							"review": false,
							"page": 0,
							"pages": 0,
						}))
					}
				}
			},
			Action::Gesture { revision, gesture, source, index } => {
				let lens = &mut state.lens;
				lens.expire();
				if !lens.can_gesture(revision, accepted) {
					Reply::empty(409)
				} else if lens.gestures.len() == MAX_GESTURES {
					Reply::empty(429)
				} else {
					lens.gestures.push_back((revision, gesture, source, index));
					wake = true;
					#[cfg(target_os = "android")]
					{
						lens.dirty = true;
					}
					Reply::json(&json!({"ok":true}))
				}
			},
		};
		if reply.send(stream, origin)
			&& let Some((revision, interaction_epoch, mode, review)) = sent
		{
			state
				.lens
				.record_sent(revision, interaction_epoch, mode, review);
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
		let shared = Arc::new(Shared {
			state: Mutex::new(State { credentials, ..State::default() }),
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

	/// Revocation must also work after Even G2 stopped the listener,
	/// including if something else now holds its port.
	#[cfg(target_os = "android")]
	pub(super) fn forget() -> Result<(), String> {
		let store = stencil_secrets::secrets();
		store
			.delete(ACCOUNT)
			.map(|_| ())
			.map_err(|_| STORE_ERROR.to_owned())
	}

	pub(super) fn unpair(&self) -> Result<(), String> {
		let store = self.shared.store.lock();
		*self.shared.state.lock() = State::default();
		store.delete(ACCOUNT).map_err(|_| STORE_ERROR.to_owned())?;
		Ok(())
	}

	pub(super) fn status(&self) -> Status {
		let mut state = self.shared.state.lock();
		state.expire_pin();
		state.lens.expire();
		Status {
			paired:  state.credentials.is_some(),
			pin:     state
				.pin
				.as_ref()
				.map(|p| p.code.clone())
				.unwrap_or_default(),
			ready:   state.lens.ready,
			wear:    state.lens.wear.clone().unwrap_or_else(|| "unknown".into()),
			seen:    state.lens.seen,
			battery: state.lens.battery,
			ring:    state.lens.ring,
		}
	}

	pub(super) fn present(
		&self,
		frame: Frame,
		waiting: usize,
		alert: Option<&str>,
		widget: WidgetSummary,
	) {
		let mut state = self.shared.state.lock();
		if let Some(credentials) = state.credentials {
			state.lens.present(frame);
			state.widget.present(waiting, alert, widget, credentials.widget);
		}
	}

	pub(super) fn take_gesture(&self) -> Option<(u64, String, String, Option<usize>)> {
		let mut state = self.shared.state.lock();
		let lens = &mut state.lens;
		lens.expire();
		lens
			.gestures
			.pop_front()
			.filter(|(revision, ..)| lens.current(*revision))
	}

	/// Refreshes the active frame timestamp without cloning or rewriting its
	/// payload. Returns `false` if no active frame is present.
	#[cfg(target_os = "android")]
	pub(super) fn touch(&self) -> bool {
		let mut state = self.shared.state.lock();
		state.lens.expire();
		if let Some((at, _)) = &mut state.lens.frame {
			*at = Instant::now();
			true
		} else {
			false
		}
	}

	/// Returns `true` if a gesture or wear/status transition arrived since last
	/// checked.
	#[cfg(target_os = "android")]
	pub(super) fn take_dirty(&self) -> bool {
		let mut state = self.shared.state.lock();
		let dirty = std::mem::take(&mut state.lens.dirty) || !state.lens.gestures.is_empty();
		dirty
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
