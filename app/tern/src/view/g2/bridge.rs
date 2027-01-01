//! Phone end of the Even Hub loopback link. Only capability digests and the
//! widget recipient binding survive the listener; no HUD or event content does.

mod assets;
mod http;
#[cfg(test)]
mod tests;

use std::{
	collections::{HashMap, VecDeque},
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

use self::http::{Action, AudioPhase, Reply, Request};
use super::replay::{Clip, Event, record::{Recorder, Request as Capture}};

const ACCOUNT: &str = "tern-g2-v1";
const STORE_ERROR: &str = "G2 credential storage unavailable";
/// Device / client poll liveness window: if the Even Hub WebView stops polling
/// for longer than this, mark glasses disconnected and wipe private state.
const DEVICE_FRESH: Duration = Duration::from_secs(10);
/// Business data lease: steady `/frame` polls keep the frame alive up to this
/// bound, while waking the UI producer proactively at `DATA_RENEW` so valid
/// frames never silently expire into `rev=0 / idle` + `HTTP 409`.
const DATA_FRESH: Duration = Duration::from_secs(15);
const DATA_RENEW: Duration = Duration::from_secs(5);
const PIN_LIFE: Duration = Duration::from_secs(120);
const ALERT_LIFE: Duration = Duration::from_secs(300);
const LEDGER_TTL: Duration = Duration::from_secs(120);
const LEDGER_CAP: usize = 1024;
const MAX_GESTURES: usize = 16;
const SENT_RING_CAP: usize = 6;
/// 30 seconds of 16 kHz mono PCM16LE (`30 * 16_000 * 2`).
const MAX_PTT_AUDIO_BYTES: usize = 960_000;
/// Minimum 0.2 seconds of 16 kHz mono PCM16LE (`0.2 * 16_000 * 2`).
const MIN_PTT_AUDIO_BYTES: usize = 6_400;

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
	/// "dashboard" | "tree" | "thread" | "voice_dictate" | "voice_review" | "call" | "queue" | "sessions"
	pub kind:          String,
	pub date:          String,
	pub time:          String,
	pub battery:       Option<u8>,
	pub unread_total:  usize,
	pub week_pct:      Option<u8>,
	pub limits_sub:    String,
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

/// Authoritative agent session contract shared across Rust, PC collector, and
/// Astra v3 Plugin (`ЖДЁТ → БЛОК → РАБОТА`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HudSession {
	pub id:              String,
	pub harness:         String,
	pub title:           String,
	/// Backward-compatible alias for `title`.
	pub name:            String,
	/// Authoritative status: `"waiting" | "blocked" | "working"`.
	pub status:          String,
	/// Display badge (`"ЖДЁТ" | "БЛОК" | "РАБОТА"` or `"<pct>%"`).
	pub state:           String,
	/// Safe sanitized activity stage label (never raw terminal output).
	pub activity:        String,
	/// Turn start epoch ms (preserved across Working <-> Blocked).
	pub turn_started_at: u64,
	/// Current state entry epoch ms.
	pub state_since:     u64,
	/// `"owner" | "agent_spawned" | "unknown"`.
	pub origin:          String,
	pub urgent:          bool,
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
	/// "dictating" | "review" | "confirm"
	pub stage:       String,
	pub elapsed_sec: u32,
	pub text:        String,
}

/// Non-zero Even OS contextual menu entry (`1..=7`; `0` is forbidden by SDK).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MenuItem {
	pub id:   u8,
	pub name: String,
}

/// Native `ListContainer` item in Astra v3 §5 screens (Home `Входящие`, Queue,
/// Sessions, Question options, AyuGram).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ListItem {
	pub id:        String,
	pub label:     String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub sub:       Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub target_id: Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub badge:     Option<String>,
	#[serde(default)]
	pub selected:  bool,
}

/// Left-column single-focus card on Astra v3 §5 Home / AyuGram.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FocusCard {
	pub status:     String,
	pub header:     String,
	pub detail:     String,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub hint:       Option<String>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub session_id: Option<String>,
}

/// Latest command receipt echoed on `/frame` and `/gesture`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Receipt {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub command_id: Option<String>,
	pub status:     LedgerStatus,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub text:       Option<String>,
}

/// Audio routing & G2 PTT permission snapshot for the Even Hub Plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioPolicy {
	pub ptt_allowed:         bool,
	pub carly_call_active:   bool,
	pub private_audio_ready: bool,
	pub text_fallback:       bool,
	pub sample_rate:         u32,
	pub max_duration_ms:     u32,
	pub silence_timeout_ms:  u32,
}

/// Explicit idempotent command status returned by [`RequestLedger`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LedgerStatus {
	Applied,
	Stale,
	Rejected,
	#[default]
	Unknown,
}

#[derive(Clone, Debug)]
struct LedgerEntry {
	status:     LedgerStatus,
	revision:   u64,
	receipt:    Option<String>,
	created_at: Instant,
}

/// Bounded TTL idempotency ledger (`120s`, max `1024` entries) keyed by
/// `commandId` so retries/reconnects never duplicate sends or answers.
#[derive(Default)]
pub(crate) struct RequestLedger {
	order:   VecDeque<String>,
	entries: HashMap<String, LedgerEntry>,
}

impl RequestLedger {
	fn prune(&mut self, now: Instant) {
		while let Some(front) = self.order.front() {
			let expired = self
				.entries
				.get(front)
				.is_none_or(|e| now.saturating_duration_since(e.created_at) >= LEDGER_TTL);
			if expired {
				if let Some(key) = self.order.pop_front() {
					self.entries.remove(&key);
				}
			} else {
				break;
			}
		}
		while self.entries.len() > LEDGER_CAP {
			if let Some(key) = self.order.pop_front() {
				self.entries.remove(&key);
			} else {
				break;
			}
		}
	}

	pub(crate) fn lookup(
		&mut self,
		command_id: &str,
		now: Instant,
	) -> Option<(LedgerStatus, u64, Option<String>)> {
		self.prune(now);
		self.entries
			.get(command_id)
			.map(|e| (e.status, e.revision, e.receipt.clone()))
	}

	pub(crate) fn record(
		&mut self,
		command_id: String,
		status: LedgerStatus,
		revision: u64,
		receipt: Option<String>,
		now: Instant,
	) {
		self.prune(now);
		if self.entries.contains_key(&command_id) {
			if let Some(entry) = self.entries.get_mut(&command_id) {
				entry.status = status;
				entry.revision = revision;
				entry.receipt = receipt;
				entry.created_at = now;
			}
			return;
		}
		while self.entries.len() >= LEDGER_CAP {
			if let Some(oldest) = self.order.pop_front() {
				self.entries.remove(&oldest);
			} else {
				break;
			}
		}
		self.order.push_back(command_id.clone());
		self.entries.insert(command_id, LedgerEntry {
			status,
			revision,
			receipt,
			created_at: now,
		});
	}

	#[cfg(test)]
	pub(crate) fn len(&self) -> usize {
		self.entries.len()
	}
}

/// One queued gesture received over `/gesture`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GestureInput {
	pub revision:          u64,
	pub gesture:           String,
	pub source:            String,
	pub index:             Option<usize>,
	pub command_id:        Option<String>,
	pub interaction_epoch: Option<u64>,
	pub target_id:         Option<String>,
	pub list_index:        Option<usize>,
	pub menu_item_id:      Option<u8>,
	pub hold_id:           Option<String>,
}

/// One completed or cancelled 16 kHz mono PCM16LE G2 PTT audio stream from
/// `POST /audio`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum G2AudioEvent {
	Finished { hold_id: String, pcm: Vec<u8> },
	Cancelled { hold_id: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Frame {
	#[serde(skip_serializing_if = "Option::is_none")]
	pub protocol: Option<u8>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub section_title: Option<&'static str>,
	pub revision:          u64,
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
	#[serde(skip_serializing_if = "String::is_empty")]
	pub screen:            String,
	#[serde(skip_serializing_if = "String::is_empty")]
	pub focus_id:          String,
	#[serde(skip_serializing_if = "String::is_empty")]
	pub primary_action:    String,
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub menu_items:        Vec<MenuItem>,
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub list_items:        Vec<ListItem>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub focus_card:        Option<FocusCard>,
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub sessions:          Vec<HudSession>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub receipt:           Option<Receipt>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub audio_policy:      Option<AudioPolicy>,
	#[serde(skip_serializing_if = "Option::is_none")]
	pub recovery_hint:     Option<String>,
}

/// Dev/preview `/widget` payload carrying BOTH the 14 Astra v3 `manifest.json`
/// keys and the legacy `title` / `summary` / `detail` fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WidgetSummary {
	pub title:        String,
	pub summary:      String,
	pub detail:       String,
	pub terminal:     String,
	pub message:      String,
	pub week:         String,
	pub bars:         String,
	pub focus:        String,
	pub notice:       String,
	pub quota:        String,
	pub tern_header:  String,
	pub agent1:       String,
	pub agent2:       String,
	pub phone_header: String,
	pub notice1:      String,
	pub notice2:      String,
	pub notice3:      String,
}

impl Default for WidgetSummary {
	fn default() -> Self {
		Self {
			title:        String::from("Tern"),
			summary:      String::from("Ожидают: 0"),
			detail:       String::from("Откройте Tern на телефоне"),
			terminal:     String::new(),
			message:      String::new(),
			week:         String::new(),
			bars:         String::new(),
			focus:        String::from("Нет активных задач\nTern подключён"),
			notice:       String::from("Новых сообщений нет\nAyuGram · Ozon · Go"),
			quota:        String::from("CDX --\nAGY --"),
			tern_header:  String::from("Tern"),
			agent1:       String::from("Нет активных задач"),
			agent2:       String::new(),
			phone_header: String::from("Телефон"),
			notice1:      String::from("Новых сообщений нет"),
			notice2:      String::new(),
			notice3:      String::new(),
		}
	}
}

pub(super) struct Status {
	pub plugin_version: Option<String>,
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

struct ActivePttAudio {
	hold_id: String,
	pcm:     Vec<u8>,
}

impl ActivePttAudio {
	fn clear_zero(&mut self) {
		self.pcm.fill(0);
		self.pcm.clear();
	}
}

impl Drop for ActivePttAudio {
	fn drop(&mut self) {
		self.pcm.fill(0);
	}
}

#[derive(Default)]
struct Lens {
	plugin_version: Option<String>,
	/// Last `/frame` poll timestamp (client / device liveness).
	last_poll:         Option<Instant>,
	wear:              Option<String>,
	ready:             bool,
	seen:              u64,
	battery:           Option<u8>,
	ring:              bool,
	carly_call_active: bool,
	data_expired:      bool,
	#[cfg(target_os = "android")]
	dirty:             bool,
	/// `(data_updated_at, Frame)` — business data freshness is tracked
	/// separately from `last_poll` device liveness.
	frame:             Option<(Instant, Frame)>,
	sent_recent:       VecDeque<SentFrame>,
	gestures:          VecDeque<GestureInput>,
	ptt_active:        Option<ActivePttAudio>,
	audio_events:      VecDeque<G2AudioEvent>,
	recorder:          Recorder,
}

impl Lens {
	fn zero_ptt(&mut self) {
		if let Some(mut active) = self.ptt_active.take() {
			active.clear_zero();
		}
		for ev in self.audio_events.drain(..) {
			if let G2AudioEvent::Finished { mut pcm, .. } = ev {
				pcm.fill(0);
			}
		}
	}

	fn clear_private_frame(&mut self, preserve_holds: bool) {
		self.frame = None;
		self.sent_recent.clear();
		self.seen = 0;
		self.recorder = Recorder::default();
		if preserve_holds {
			self.gestures
				.retain(|g| g.gesture == "hold_end" || g.hold_id.is_some());
		} else {
			self.gestures.clear();
			self.zero_ptt();
		}
	}

	/// Separates device liveness (`DEVICE_FRESH`) from business data freshness
	/// (`DATA_FRESH`). Returns `true` if the producer should be woken to renew
	/// an approaching lease before expiry.
	fn expire(&mut self) -> bool {
		if self.last_poll.is_some_and(|t| t.elapsed() >= DEVICE_FRESH) {
			self.ready = false;
			self.wear = Some("disconnected".into());
			self.battery = None;
			self.ring = false;
			self.last_poll = None;
			self.plugin_version = None;
			self.data_expired = false;
			self.clear_private_frame(false);
			return false;
		}
		if let Some((updated, _)) = &self.frame {
			let age = updated.elapsed();
			if age >= DATA_FRESH {
				self.data_expired = true;
				self.clear_private_frame(true);
				return true;
			}
			if age >= DATA_RENEW {
				return true;
			}
		}
		false
	}

	fn present(&mut self, frame: Frame) {
		let _ = self.expire();
		if !self.ready {
			return;
		}
		self.data_expired = false;
		self.carly_call_active = frame
			.audio_policy
			.as_ref()
			.is_some_and(|p| p.carly_call_active);
		let same_interaction = self.frame.as_ref().is_some_and(|(_, prev)| {
			prev.mode == frame.mode
				&& prev.review == frame.review
				&& prev.interaction_epoch == frame.interaction_epoch
		});
		if !same_interaction {
			// NEVER drop `hold_end` / `holdId`-bound releases across
			// interaction_epoch transitions!
			self.gestures
				.retain(|g| g.gesture == "hold_end" || g.hold_id.is_some());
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

	fn can_gesture(
		&self,
		revision: u64,
		gesture: &str,
		interaction_epoch: Option<u64>,
		hold_id: Option<&str>,
		accepted: Instant,
	) -> bool {
		// `hold_end` is decoupled from revision/interactionEpoch so a page update
		// mid-hold NEVER strands an active recording or PTT session.
		if gesture == "hold_end" && (self.ready || hold_id.is_some()) {
			return true;
		}
		if !self.ready {
			return false;
		}
		let Some((_, frame)) = &self.frame else {
			return false;
		};
		if let Some(req_epoch) = interaction_epoch
			&& req_epoch != frame.interaction_epoch
		{
			return false;
		}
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
	// Protocol 1 commits a replacement only after the SDK stored both keys
	// and authenticated a frame. Losing the pairing reply must not unpair.
	pending: Option<(Credentials, Instant)>,
	pin:         Option<Pin>,
	lens:        Lens,
	widget:      Widget,
	ledger:      RequestLedger,
}

impl State {
	fn activate(&mut self, credentials: Credentials) {
		self.lens.zero_ptt();
		self.lens = Lens::default();
		self.widget = Widget::default();
		self.ledger = RequestLedger::default();
		self.credentials = Some(credentials);
		self.pending = None;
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

fn ledger_reply(
	command_id: Option<&str>,
	status: LedgerStatus,
	revision: u64,
	text: Option<&str>,
) -> Reply {
	let ok = matches!(status, LedgerStatus::Applied);
	let http_status = match status {
		LedgerStatus::Applied | LedgerStatus::Unknown => 200,
		LedgerStatus::Stale => 409,
		LedgerStatus::Rejected => 400,
	};
	let mut payload = json!({
		"ok": ok,
		"status": status,
		"revision": revision,
	});
	if text.is_some() || command_id.is_some() {
		let receipt = Receipt {
			command_id: command_id.map(str::to_owned),
			status,
			text: text.map(str::to_owned),
		};
		if let Some(obj) = payload.as_object_mut()
			&& let Ok(val) = serde_json::to_value(receipt)
		{
			obj.insert("receipt".into(), val);
		}
	}
	Reply::json_status(http_status, &payload)
}

impl Shared {
	fn redeem(&self, store: &Secrets, code: &str, accepted: Instant, confirm: bool) -> Result<Reply, u16> {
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
		if confirm {
			self.state.lock().pending = Some((credentials, Instant::now()));
		} else {
			save(store, credentials)?;
			self.state.lock().activate(credentials);
		}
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
		let s = self.state.lock().widget.summary.clone();
		Ok(Reply::json(&json!({
			"title": s.title,
			"summary": s.summary,
			"detail": s.detail,
			"terminal": s.terminal,
			"message": s.message,
			"week": s.week,
			"bars": s.bars,
			"focus": s.focus,
			"notice": s.notice,
			"quota": s.quota,
			"ternHeader": s.tern_header,
			"agent1": s.agent1,
			"agent2": s.agent2,
			"phoneHeader": s.phone_header,
			"notice1": s.notice1,
			"notice2": s.notice2,
			"notice3": s.notice3,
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
		if matches!(&action, Action::Frame { plugin_version: Some(_), .. })
			&& let (Some((next, issued)), Some(got)) = (state.pending, bearer.as_ref())
			&& ct_eq(&next.lens, got)
		{
			drop(state);
			let store = self.store.lock();
			state = self.state.lock();
			if !state.pending.is_some_and(|(c, t)| {
				t == issued && accepted >= t && t.elapsed() < PIN_LIFE && ct_eq(&c.lens, got)
			}) {
				Reply::empty(401).send(stream, origin);
				return;
			}
			drop(state);
			if let Err(status) = save(&store, next) {
				Reply::empty(status).send(stream, origin);
				return;
			}
			state = self.state.lock();
			state.activate(next);
		}
		let creds = state.credentials;
		let reply = match action {
			Action::Preflight => Reply::empty(204),
			// Serialize credential changes through the final write without
			// holding the UI's status/present mutex over key store I/O.
			Action::Pair { code, confirm } => {
				let active = state.pin.is_some();
				drop(state);
				let store = self.store.lock();
				self
					.redeem(&store, &code, accepted, confirm)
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
			Action::Frame { wear, ready, seen, battery, ring, launch_source, os_overlay_open, plugin_version } => {
				if launch_source.is_some() || os_overlay_open.is_some() {
					tracing::trace!(?launch_source, ?os_overlay_open, "g2 frame poll metadata");
				}
				let lens = &mut state.lens;
				let renew_due = lens.expire();
				if lens.last_poll.is_some_and(|t| accepted < t) {
					Reply::empty(409)
				} else {
					let prev_ready = lens.ready;
					let prev_battery = lens.battery;
					let prev_ring = lens.ring;
					let prev_seen = lens.seen;
					let wear_changed = lens.wear.as_deref() != Some(wear.as_str());

					lens.last_poll = Some(accepted);
					let version_changed = lens.plugin_version != plugin_version;
					lens.plugin_version = plugin_version;
					// Protocol 1: both report a connected G2. Even controls display sleep.
					lens.ready = ready && matches!(wear.as_str(), "worn" | "off");
					lens.wear = Some(wear);
					lens.battery = battery;
					lens.ring = ring;
					if !lens.ready {
						lens.data_expired = false;
						lens.clear_private_frame(false);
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
					if lens.seen != 0 {
						lens.recorder.seen(lens.seen, accepted);
					}
					let state_changed = wear_changed
						|| version_changed
						|| lens.ready != prev_ready
						|| lens.battery != prev_battery
						|| lens.ring != prev_ring
						|| lens.seen != prev_seen
						|| (lens.frame.is_none() && lens.ready)
						|| (renew_due && lens.ready);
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
						let hint = if lens.ready && lens.data_expired {
							Some("Восстанавливаю связь")
						} else {
							None
						};
						let mut idle = json!({
							"protocol": 1,
							"revision": 0,
							"interactionEpoch": 0,
							"mode": "idle",
							"screen": "idle",
							"title": "",
							"lines": [],
							"rightLines": [],
							"footer": "",
							"review": false,
							"page": 0,
							"pages": 0,
						});
						if let Some(h) = hint
							&& let Some(obj) = idle.as_object_mut()
						{
							obj.insert("recoveryHint".into(), json!(h));
						}
						Reply::json(&idle)
					}
				}
			},
			Action::Gesture {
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
			} => {
				if let Some(cid) = command_id.as_deref()
					&& let Some((status, rev, receipt)) = state.ledger.lookup(cid, accepted)
				{
					ledger_reply(Some(cid), status, rev, receipt.as_deref())
				} else {
					let _ = state.lens.expire();
					let current_rev = state
						.lens
						.frame
						.as_ref()
						.map_or(0, |(_, f)| f.revision);
					state.lens.recorder.event(Event {
						kind: gesture.clone(),
						source: source.clone(),
						rev: revision,
						index: list_index.or(index).or_else(|| menu_item_id.map(usize::from)),
						status: "received".into(),
						..Event::default()
					}, accepted);
					let invalid_menu = gesture == "menu"
						&& menu_item_id.is_some_and(|id| id == 0 || id > 7);
					if invalid_menu {
						if let Some(cid) = command_id.as_deref() {
							state.ledger.record(
								cid.to_owned(),
								LedgerStatus::Rejected,
								current_rev,
								Some("invalid_menu_id".into()),
								accepted,
							);
						}
						ledger_reply(
							command_id.as_deref(),
							LedgerStatus::Rejected,
							current_rev,
							Some("invalid_menu_id"),
						)
					} else if !state.lens.can_gesture(
						revision,
						&gesture,
						interaction_epoch,
						hold_id.as_deref(),
						accepted,
					) {
						if let Some(cid) = command_id.as_deref() {
							state.ledger.record(
								cid.to_owned(),
								LedgerStatus::Stale,
								current_rev,
								None,
								accepted,
							);
						}
						ledger_reply(command_id.as_deref(), LedgerStatus::Stale, current_rev, None)
					} else if state.lens.gestures.len() == MAX_GESTURES {
						Reply::empty(429)
					} else {
						if let Some(cid) = command_id.clone() {
							state.ledger.record(
								cid,
								LedgerStatus::Applied,
								revision,
								None,
								accepted,
							);
						}
						let cid_copy = command_id.clone();
						state.lens.gestures.push_back(GestureInput {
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
						});
						wake = true;
						#[cfg(target_os = "android")]
						{
							state.lens.dirty = true;
						}
						ledger_reply(cid_copy.as_deref(), LedgerStatus::Applied, revision, None)
					}
				}
			},
			Action::Audio { hold_id, sample_rate, phase, mut pcm } => {
				let _ = state.lens.expire();
				if state.lens.carly_call_active {
					pcm.fill(0);
					Reply::json_status(
						409,
						&json!({"ok": false, "status": "rejected", "reason": "carly_call_active"}),
					)
				} else if !state.lens.ready && !matches!(phase, AudioPhase::Cancel) {
					pcm.fill(0);
					Reply::json_status(
						409,
						&json!({"ok": false, "status": "rejected", "reason": "glasses_not_ready"}),
					)
				} else {
					let lens = &mut state.lens;
					match phase {
						AudioPhase::Cancel => {
							pcm.fill(0);
							if let Some(mut active) = lens.ptt_active.take() {
								active.clear_zero();
							}
							lens.audio_events
								.push_back(G2AudioEvent::Cancelled { hold_id });
							wake = true;
							#[cfg(target_os = "android")]
							{
								lens.dirty = true;
							}
							Reply::json(&json!({"ok": true, "status": "applied", "phase": "cancel"}))
						},
						AudioPhase::Chunk => {
							let need_reset = lens
								.ptt_active
								.as_ref()
								.is_none_or(|a| a.hold_id != hold_id);
							if need_reset {
								if let Some(mut old) = lens.ptt_active.take() {
									old.clear_zero();
								}
								lens.ptt_active = Some(ActivePttAudio {
									hold_id: hold_id.clone(),
									pcm:     Vec::with_capacity(pcm.len().max(16_000)),
								});
							}
							let active = lens.ptt_active.as_mut().expect("active ptt buffer");
							if active.pcm.len().saturating_add(pcm.len()) > MAX_PTT_AUDIO_BYTES {
								pcm.fill(0);
								Reply::json_status(
									413,
									&json!({"ok": false, "status": "rejected", "reason": "audio_too_long"}),
								)
							} else {
								active.pcm.extend_from_slice(&pcm);
								pcm.fill(0);
								let total = active.pcm.len();
								Reply::json(&json!({
									"ok": true,
									"status": "applied",
									"sampleRate": sample_rate,
									"bytes": total,
								}))
							}
						},
						AudioPhase::End => {
							let mut collected = match lens.ptt_active.take() {
								Some(mut active) if active.hold_id == hold_id => {
									std::mem::take(&mut active.pcm)
								},
								Some(mut other) => {
									other.clear_zero();
									Vec::new()
								},
								None => Vec::new(),
							};
							if collected.len().saturating_add(pcm.len()) <= MAX_PTT_AUDIO_BYTES {
								collected.extend_from_slice(&pcm);
							}
							pcm.fill(0);
							let total = collected.len();
							if total < MIN_PTT_AUDIO_BYTES {
								collected.fill(0);
								lens.audio_events
									.push_back(G2AudioEvent::Cancelled { hold_id });
							} else {
								lens.audio_events.push_back(G2AudioEvent::Finished {
									hold_id,
									pcm: collected,
								});
							}
							wake = true;
							#[cfg(target_os = "android")]
							{
								lens.dirty = true;
							}
							Reply::json(&json!({
								"ok": true,
								"status": "applied",
								"phase": "end",
								"sampleRate": sample_rate,
								"bytes": total,
							}))
						},
					}
				}
			},
			Action::Trace { payload } => {
				if state.lens.ready {
					state.lens.recorder.trace(&payload, accepted);
				}
				Reply::json(&json!({"ok": true}))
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
		let _store = self.shared.store.lock();
		let mut state = self.shared.state.lock();
		state.pending = None;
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
		let mut state = self.shared.state.lock();
		state.lens.zero_ptt();
		*state = State::default();
		drop(state);
		store.delete(ACCOUNT).map_err(|_| STORE_ERROR.to_owned())?;
		Ok(())
	}

	pub(super) fn status(&self) -> Status {
		let mut state = self.shared.state.lock();
		state.expire_pin();
		let _ = state.lens.expire();
		Status {
			plugin_version: state.lens.plugin_version.clone(),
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

	pub(super) fn candidate(&self, frame: &Frame, page: &super::Model) {
		let mut state = self.shared.state.lock();
		if state.lens.ready {
			state.lens.recorder.offer(frame, page);
		}
	}

	#[cfg(target_os = "android")]
	pub(super) fn voice_marker(&self, saving: bool) {
		let mut state = self.shared.state.lock();
		let rev = state.lens.seen;
		if rev != 0 {
			state.lens.recorder.event(Event {
				kind: if saving { "save" } else { "voice" }.into(),
				source: "Carly".into(),
				rev,
				..Event::default()
			}, Instant::now());
		}
	}

	pub(super) fn capture(&self, request: Capture) -> Option<Clip> {
		let mut state = self.shared.state.lock();
		state.lens.expire();
		let lens = &state.lens;
		lens.recorder.clip(Instant::now(), lens.plugin_version.as_deref().unwrap_or("—"), request)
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

	/// Pops the next queued gesture, preserving `hold_end` (`holdId`) across
	/// revision / `interaction_epoch` transitions while filtering stale regular
	/// gestures.
	pub(super) fn take_gesture(&self) -> Option<GestureInput> {
		let mut state = self.shared.state.lock();
		let lens = &mut state.lens;
		let _ = lens.expire();
		while let Some(input) = lens.gestures.pop_front() {
			if input.gesture == "hold_end" || lens.current(input.revision) {
				return Some(input);
			}
		}
		None
	}

	/// Pops the next completed or cancelled 16 kHz G2 PTT audio event.
	#[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
	pub(super) fn take_audio_event(&self) -> Option<G2AudioEvent> {
		let mut state = self.shared.state.lock();
		state.lens.audio_events.pop_front()
	}

	/// Updates a command's ledger status (e.g. `Unknown` when host receipt is
	/// pending/lost) so retries never duplicate mutations.
	#[cfg_attr(not(target_os = "android"), allow(dead_code))]
	pub(super) fn record_command_status(
		&self,
		command_id: &str,
		status: LedgerStatus,
		revision: u64,
		receipt: Option<String>,
	) {
		let mut state = self.shared.state.lock();
		state
			.ledger
			.record(command_id.to_owned(), status, revision, receipt, Instant::now());
	}

	/// Refreshes the active frame timestamp without cloning or rewriting its
	/// payload. Returns `false` if no active frame is present.
	#[cfg(target_os = "android")]
	pub(super) fn touch(&self) -> bool {
		let mut state = self.shared.state.lock();
		let _ = state.lens.expire();
		if let Some((at, _)) = &mut state.lens.frame {
			*at = Instant::now();
			true
		} else {
			false
		}
	}

	/// Returns `true` if a gesture, audio event, or wear/status transition
	/// arrived since last checked.
	#[cfg(target_os = "android")]
	pub(super) fn take_dirty(&self) -> bool {
		let mut state = self.shared.state.lock();
		std::mem::take(&mut state.lens.dirty)
			|| !state.lens.gestures.is_empty()
			|| !state.lens.audio_events.is_empty()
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
