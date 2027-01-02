//! Host-daemon headless WebRTC↔Opus bridge for remote Carly live voice calls.
//!
//! Opens **no host microphone and no host speaker**: creates a headless WebRTC
//! peer (48 kHz Opus track + `oai-events` DataChannel), signals it through the
//! host's Carly `omp --mode rpc` worker (`live_connect`), and bridges raw 20 ms
//! Opus RTP payloads directly to and from the calling client's `OmpSession`
//! with zero host transcoding.

use std::{
	collections::HashMap,
	hash::{BuildHasher, RandomState},
	sync::{
		Arc, OnceLock, Weak,
		atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
	},
	time::{Duration, Instant},
};

use bytes::Bytes;
use parking_lot::Mutex;
use rtc::{
	media::Sample,
	peer_connection::configuration::media_engine::MIME_TYPE_OPUS,
	rtp_transceiver::{
		PayloadType, SSRC,
		rtp_sender::{
			RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
			RtpCodecKind,
		},
	},
};
use stencil_thread::Qos;
use tokio::{sync::watch, task::JoinHandle};
use webrtc::{
	data_channel::{DataChannel, DataChannelEvent},
	media_stream::{
		MediaStreamTrack,
		track_local::{TrackLocal, static_sample::TrackLocalStaticSample},
		track_remote::{TrackRemote, TrackRemoteEvent},
	},
	peer_connection::{
		MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
		RTCPeerConnectionState, RTCSessionDescription, Registry, register_default_interceptors,
	},
	rtp_transceiver::RtpSender,
};

use super::{CarlyKey, Daemon, Note, Notes, Outbox, send_omp};
use crate::daemon::omp::{OmpReply, VoiceBridgeEvent, VoiceReply, VoiceRequest};

/// Minimum client daemon protocol level required for host-bridged Carly live voice.
pub(super) const MIN_VOICE_PROTOCOL_LEVEL: u32 = crate::daemon::wire::LENS_LEVEL;

const DATA_CHANNEL_LABEL: &str = "oai-events";
const OPUS_FRAME_DURATION: Duration = Duration::from_millis(20);
const OPUS_SAMPLE_RATE: u32 = 48_000;
const OPUS_PAYLOAD_TYPE: PayloadType = 111;
/// RFC 7587 mandates `opus/48000/2` in SDP even for mono Opus streams.
const OPUS_CHANNELS: u16 = 2;
const MAX_ENCODED_OPUS_BYTES: usize = 1_275;
/// Bound upstream Opus backlog (~480 ms) so cellular bursts never add multi-second lag.
const MAX_UPSTREAM_QUEUED: usize = 24;
const DISCONNECT_GRACE: Duration = Duration::from_secs(2);
const CLOSE_TASK_TIMEOUT: Duration = Duration::from_secs(1);
const INTERRUPT_MUTE_GATE: Duration = Duration::from_millis(250);
const OFFER_TIMEOUT: Duration = Duration::from_secs(10);
const SDP_ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
const PEER_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const UDP_BIND_ADDRS: [&str; 2] = ["0.0.0.0:0", "[::]:0"];
const TRACK_STREAM_ID: &str = "tern-carly-live";
const TRACK_ID: &str = "audio";
const INTERRUPT_EVENT: &str = r#"{"type":"response.cancel"}"#;

/// Verifies that the calling client speaks a compatible daemon protocol level
/// for host-bridged Carly live voice so stale client/daemon mismatches fail
/// immediately with an actionable diagnostic instead of hanging on `Подключение...`.
pub(super) fn check_voice_protocol_version(client_version: u32) -> Result<(), String> {
	if client_version < MIN_VOICE_PROTOCOL_LEVEL {
		return Err(format!(
			"[protocol_mismatch] Live voice requires protocol v{MIN_VOICE_PROTOCOL_LEVEL}+ \
			 (client v{client_version}, daemon v{}). Restart or update Tern on both devices.",
			crate::daemon::wire::VERSION,
		));
	}
	Ok(())
}

/// Explicit startup phase for the headless WebRTC voice bridge so timeouts and
/// connection failures report the exact stalled phase instead of hanging forever.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HandshakePhase {
	CreatingOffer,
	AwaitingSdpAnswer,
	ConnectingPeer,
	Open,
}

impl HandshakePhase {
	const fn label(self) -> &'static str {
		match self {
			Self::CreatingOffer => "creating_offer",
			Self::AwaitingSdpAnswer => "awaiting_sdp_answer",
			Self::ConnectingPeer => "connecting_peer",
			Self::Open => "open",
		}
	}

	const fn timeout(self) -> Duration {
		match self {
			Self::CreatingOffer => OFFER_TIMEOUT,
			Self::AwaitingSdpAnswer => SDP_ANSWER_TIMEOUT,
			Self::ConnectingPeer => PEER_CONNECT_TIMEOUT,
			Self::Open => Duration::ZERO,
		}
	}

	fn timeout_error(self, elapsed: Duration) -> String {
		let secs = elapsed.as_secs().max(1);
		match self {
			Self::CreatingOffer => format!(
				"[creating_offer] Timed out after {secs}s creating local WebRTC SDP offer on host daemon"
			),
			Self::AwaitingSdpAnswer => format!(
				"[awaiting_sdp_answer] Timed out after {secs}s waiting for Carly omp `live_connect` SDP answer (check host daemon / omp worker)"
			),
			Self::ConnectingPeer => format!(
				"[connecting_peer] Timed out after {secs}s completing WebRTC ICE / `oai-events` DataChannel handshake"
			),
			Self::Open => String::from("[open] Unexpected timeout on open voice bridge"),
		}
	}
}

/// Async bridge completions posted back to the daemon loop.
pub(super) enum BridgeNote {
	/// `create_offer` completed or failed.
	Offered {
		key:   CarlyKey,
		id:    u64,
		offer: Result<String, String>,
	},
	/// The `oai-events` DataChannel opened and the bridge is live.
	Opened {
		key: CarlyKey,
		id:  u64,
	},
	/// A handshake phase exceeded its deadline without advancing.
	Timeout {
		key:   CarlyKey,
		id:    u64,
		phase: HandshakePhase,
	},
	/// The headless peer or its remote audio/data channel failed.
	Failed {
		key:   CarlyKey,
		id:    u64,
		error: String,
	},
}

/// Active headless Carly voice bridges, at most one per [`CarlyKey`].
#[derive(Default)]
pub(super) struct Bridges {
	next_id:           u64,
	pub(super) active: HashMap<CarlyKey, BridgeEntry>,
}

impl Drop for Bridges {
	fn drop(&mut self) {
		for (_, mut entry) in self.active.drain() {
			entry.teardown();
		}
	}
}

pub(super) struct BridgeEntry {
	pub(super) id:     u64,
	pub(super) holder: (u64, u64),
	tx:                Outbox,
	voice:             String,
	phase:             HandshakePhase,
	started_at:        Instant,
	watchdog:          Option<JoinHandle<()>>,
	media:             BridgeMedia,
}

enum BridgeMedia {
	WebRtc(Arc<HeadlessVoicePeer>),
	Gemini { mic: flume::Sender<Vec<u8>>, muted: bool },
}

impl Drop for BridgeEntry {
	fn drop(&mut self) {
		self.cancel_watchdog();
	}
}

impl BridgeEntry {
	fn send_event(&self, event: VoiceBridgeEvent) {
		send_omp(&self.tx, self.holder.1, &OmpReply::Voice(VoiceReply::Event(event)));
	}

	fn cancel_watchdog(&mut self) {
		if let Some(handle) = self.watchdog.take() {
			handle.abort();
		}
	}

	fn arm_watchdog(&mut self, key: CarlyKey, phase: HandshakePhase, timeout: Duration, notes: Arc<Notes>) {
		self.cancel_watchdog();
		self.phase = phase;
		let id = self.id;
		self.watchdog = Some(stencil_os::io(Qos::Interactive).spawn(async move {
			tokio::time::sleep(timeout).await;
			notes.send(Note::CarlyVoice(BridgeNote::Timeout { key, id, phase }));
		}));
	}

	fn teardown(&mut self) {
		self.cancel_watchdog();
		if let BridgeMedia::WebRtc(peer) = &self.media {
			let peer = Arc::clone(peer);
			stencil_os::io(Qos::Interactive).spawn(async move { peer.close().await });
		}
	}
}

#[derive(Clone, Debug)]
enum PeerSignal {
	Connecting,
	Open,
	Failed(String),
	Closed,
}

enum InputCommand {
	Connected,
	Close,
}

struct PeerResources {
	peer:              Arc<dyn PeerConnection>,
	input_tx:          flume::Sender<InputCommand>,
	input_task:        JoinHandle<()>,
	data_channel_task: JoinHandle<()>,
}

struct DownstreamSink {
	tx:            Outbox,
	session_id:    u64,
	seq:           AtomicU32,
	epoch:         Instant,
	mute_until_ms: AtomicU64,
}

impl DownstreamSink {
	fn now_ms(&self) -> u64 {
		u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
	}

	fn mute_for(&self, duration: Duration) {
		let until = self
			.now_ms()
			.saturating_add(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
		self.mute_until_ms.fetch_max(until, Ordering::Release);
	}

	fn is_muted(&self) -> bool {
		let until = self.mute_until_ms.load(Ordering::Acquire);
		until != 0 && self.now_ms() < until
	}

	fn send_opus(&self, opus: Vec<u8>) {
		if self.is_muted() {
			return;
		}
		let seq = self.seq.fetch_add(1, Ordering::Relaxed);
		if seq == 0 || seq.is_power_of_two() {
			tracing::info!(session_id = self.session_id, seq, bytes = opus.len(), "Carly downstream Opus");
		}
		send_omp(
			&self.tx,
			self.session_id,
			&OmpReply::Voice(VoiceReply::Audio { seq, opus }),
		);
	}
}

/// Headless WebRTC peer bridging raw 20 ms Opus packets between a Realtime
/// endpoint and an authenticated client `OmpSession`. Opens zero host audio
/// devices.
struct HeadlessVoicePeer {
	resources:         Mutex<Option<PeerResources>>,
	packet_tx:         OnceLock<flume::Sender<Bytes>>,
	remote_audio_task: Mutex<Option<JoinHandle<()>>>,
	data_channel:      Mutex<Option<Arc<dyn DataChannel>>>,
	downstream:        Arc<DownstreamSink>,
	on_open:           Box<dyn Fn() + Send + Sync>,
	on_failure:        Box<dyn Fn(String) + Send + Sync>,
	signal_tx:         watch::Sender<PeerSignal>,
	started:           AtomicBool,
	opened:            AtomicBool,
	closing:           AtomicBool,
	muted:             Arc<AtomicBool>,
	failure_reported:  AtomicBool,
}

impl HeadlessVoicePeer {
	fn new(
		tx: Outbox,
		session_id: u64,
		on_open: impl Fn() + Send + Sync + 'static,
		on_failure: impl Fn(String) + Send + Sync + 'static,
	) -> Self {
		let (signal_tx, _) = watch::channel(PeerSignal::Connecting);
		Self {
			resources: Mutex::new(None),
			packet_tx: OnceLock::new(),
			remote_audio_task: Mutex::new(None),
			data_channel: Mutex::new(None),
			downstream: Arc::new(DownstreamSink {
				tx,
				session_id,
				seq: AtomicU32::new(0),
				epoch: Instant::now(),
				mute_until_ms: AtomicU64::new(0),
			}),
			on_open: Box::new(on_open),
			on_failure: Box::new(on_failure),
			signal_tx,
			started: AtomicBool::new(false),
			opened: AtomicBool::new(false),
			closing: AtomicBool::new(false),
			muted: Arc::new(AtomicBool::new(false)),
			failure_reported: AtomicBool::new(false),
		}
	}

	async fn create_offer_with_timeout(
		self: &Arc<Self>,
		timeout: Duration,
	) -> Result<String, String> {
		match tokio::time::timeout(timeout, Box::pin(self.create_offer())).await {
			Ok(result) => result,
			Err(_) => {
				self.close().await;
				Err(HandshakePhase::CreatingOffer.timeout_error(timeout))
			},
		}
	}

	async fn create_offer(self: &Arc<Self>) -> Result<String, String> {
		if self.started.swap(true, Ordering::AcqRel) {
			return Err(String::from("Headless live voice peer has already started"));
		}
		if self.closing.load(Ordering::Acquire) {
			return Err(String::from("Headless live voice peer is closed"));
		}

		let mut media_engine = MediaEngine::default();
		let codec = opus_codec();
		media_engine
			.register_codec(
				RTCRtpCodecParameters { rtp_codec: codec.clone(), payload_type: OPUS_PAYLOAD_TYPE },
				RtpCodecKind::Audio,
			)
			.map_err(|error| format!("Failed to register the live Opus codec: {error}"))?;
		let registry = register_default_interceptors(Registry::new(), &mut media_engine)
			.map_err(|error| format!("Failed to configure live WebRTC interceptors: {error}"))?;
		let (input_tx, input_rx) = flume::unbounded();
		let events = PeerEvents {
			core:       Arc::downgrade(self),
			input_tx:   input_tx.clone(),
			downstream: Mutex::new(Some(Arc::clone(&self.downstream))),
			state:      Arc::new(Mutex::new(RTCPeerConnectionState::New)),
		};
		let build = PeerConnectionBuilder::new()
			.with_media_engine(media_engine)
			.with_interceptor_registry(registry)
			.with_handler(Arc::new(events))
			.with_udp_addrs(UDP_BIND_ADDRS.to_vec())
			.build();
		let peer: Arc<dyn PeerConnection> = Arc::new(
			Box::pin(build)
				.await
				.map_err(|error| format!("Failed to create the live WebRTC peer: {error}"))?,
		);

		let ssrc = RandomState::new().hash_one(Instant::now()) as SSRC;
		let track = match TrackLocalStaticSample::new(
			Instant::now(),
			MediaStreamTrack::new(
				TRACK_STREAM_ID.to_owned(),
				TRACK_ID.to_owned(),
				TRACK_ID.to_owned(),
				RtpCodecKind::Audio,
				vec![RTCRtpEncodingParameters {
					rtp_coding_parameters: RTCRtpCodingParameters {
						ssrc: Some(ssrc),
						..Default::default()
					},
					active: true,
					codec,
					..Default::default()
				}],
			),
		) {
			Ok(track) => Arc::new(track),
			Err(error) => {
				let _ = peer.close().await;
				return Err(format!("Failed to create the live audio track: {error}"));
			},
		};
		let sender = match peer
			.add_track(Arc::clone(&track) as Arc<dyn TrackLocal>)
			.await
		{
			Ok(sender) => sender,
			Err(error) => {
				let _ = peer.close().await;
				return Err(format!("Failed to add the live audio track: {error}"));
			},
		};
		let data_channel = match peer.create_data_channel(DATA_CHANNEL_LABEL, None).await {
			Ok(channel) => channel,
			Err(error) => {
				let _ = peer.close().await;
				return Err(format!("Failed to create the live data channel: {error}"));
			},
		};
		let offer = match peer.create_offer(None).await {
			Ok(offer) => offer,
			Err(error) => {
				let _ = peer.close().await;
				return Err(format!("Failed to create the live SDP offer: {error}"));
			},
		};
		let sdp = offer.sdp.clone();
		if let Err(error) = peer.set_local_description(offer).await {
			let _ = peer.close().await;
			return Err(format!("Failed to install the live SDP offer: {error}"));
		}

		let (packet_tx, packet_rx) = flume::bounded(MAX_UPSTREAM_QUEUED);
		let mut resources_slot = self.resources.lock();
		if self.closing.load(Ordering::Acquire) {
			drop(resources_slot);
			let _ = peer.close().await;
			return Err(String::from("Headless live voice peer was closed while starting"));
		}

		let _ = self.packet_tx.set(packet_tx);
		let input_task = tokio::spawn(run_input_audio(
			track,
			ssrc,
			sender,
			input_rx,
			packet_rx,
			Arc::clone(&self.muted),
			Arc::downgrade(self),
		));
		let data_channel_task = tokio::spawn(run_data_channel(data_channel, Arc::downgrade(self)));
		*resources_slot = Some(PeerResources {
			peer,
			input_tx,
			input_task,
			data_channel_task,
		});
		Ok(sdp)
	}

	async fn accept_answer(&self, sdp: String) -> Result<(), String> {
		let peer = self
			.resources
			.lock()
			.as_ref()
			.map(|resources| Arc::clone(&resources.peer))
			.ok_or_else(|| String::from("Headless live voice peer has not started"))?;
		let answer = RTCSessionDescription::answer(sdp)
			.map_err(|error| format!("Invalid live SDP answer: {error}"))?;
		peer
			.set_remote_description(answer)
			.await
			.map_err(|error| format!("Failed to install the live SDP answer: {error}"))
	}

	fn push_upstream_opus(&self, opus: Bytes) {
		if self.closing.load(Ordering::Acquire)
			|| self.muted.load(Ordering::Acquire)
			|| opus.is_empty()
			|| opus.len() > MAX_ENCODED_OPUS_BYTES
		{
			return;
		}
		if let Some(sender) = self.packet_tx.get() {
			let _ = sender.try_send(opus);
		}
	}

	fn set_muted(&self, muted: bool) {
		self.muted.store(muted, Ordering::Release);
	}

	fn interrupt(&self) {
		if self.closing.load(Ordering::Acquire) {
			return;
		}
		self.downstream.mute_for(INTERRUPT_MUTE_GATE);
		let dc = self.data_channel.lock().clone();
		if let Some(dc) = dc {
			stencil_os::io(Qos::Interactive).spawn(async move {
				if let Err(error) = dc.send_text(INTERRUPT_EVENT).await {
					tracing::debug!(%error, "could not send response.cancel on oai-events");
				}
			});
		}
	}

	fn mark_open(&self, dc: Arc<dyn DataChannel>) {
		if !self.closing.load(Ordering::Acquire) {
			*self.data_channel.lock() = Some(dc);
			self.signal_tx.send_replace(PeerSignal::Open);
			if !self.opened.swap(true, Ordering::AcqRel) {
				(self.on_open)();
			}
		}
	}

	fn report_failure(&self, message: String) {
		if self.closing.load(Ordering::Acquire) || self.failure_reported.swap(true, Ordering::AcqRel)
		{
			return;
		}
		self
			.signal_tx
			.send_replace(PeerSignal::Failed(message.clone()));
		(self.on_failure)(message);
	}

	async fn close(&self) {
		if self.closing.swap(true, Ordering::AcqRel) {
			let mut signal_rx = self.signal_tx.subscribe();
			while !matches!(*signal_rx.borrow(), PeerSignal::Closed) {
				if signal_rx.changed().await.is_err() {
					break;
				}
			}
			return;
		}

		*self.data_channel.lock() = None;
		if let Some(task) = self.remote_audio_task.lock().take() {
			task.abort();
			let _ = task.await;
		}
		let resources = self.resources.lock().take();
		if let Some(resources) = resources {
			let _ = resources.input_tx.send(InputCommand::Close);
			let _ = resources.peer.close().await;
			let mut input_task = resources.input_task;
			if tokio::time::timeout(CLOSE_TASK_TIMEOUT, &mut input_task)
				.await
				.is_err()
			{
				input_task.abort();
				let _ = input_task.await;
			}
			resources.data_channel_task.abort();
			let _ = resources.data_channel_task.await;
		}
		self.signal_tx.send_replace(PeerSignal::Closed);
	}
}

fn opus_codec() -> RTCRtpCodec {
	RTCRtpCodec {
		mime_type:     MIME_TYPE_OPUS.to_owned(),
		clock_rate:    OPUS_SAMPLE_RATE,
		channels:      OPUS_CHANNELS,
		sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
		rtcp_feedback: Vec::new(),
	}
}

struct PeerEvents {
	core:       Weak<HeadlessVoicePeer>,
	input_tx:   flume::Sender<InputCommand>,
	downstream: Mutex<Option<Arc<DownstreamSink>>>,
	state:      Arc<Mutex<RTCPeerConnectionState>>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for PeerEvents {
	async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
		*self.state.lock() = state;
		let Some(core) = self.core.upgrade() else {
			return;
		};
		match state {
			RTCPeerConnectionState::Connected => {
				let _ = self.input_tx.send(InputCommand::Connected);
			},
			RTCPeerConnectionState::Failed => {
				core.report_failure(String::from("Live WebRTC peer connection failed"));
			},
			RTCPeerConnectionState::Closed if !core.closing.load(Ordering::Acquire) => {
				core.report_failure(String::from("Live WebRTC peer connection closed unexpectedly"));
			},
			RTCPeerConnectionState::Disconnected => {
				let state = Arc::clone(&self.state);
				let core = self.core.clone();
				tokio::spawn(async move {
					tokio::time::sleep(DISCONNECT_GRACE).await;
					if *state.lock() == RTCPeerConnectionState::Disconnected
						&& let Some(core) = core.upgrade()
					{
						core.report_failure(String::from("Live WebRTC peer connection disconnected"));
					}
				});
			},
			_ => {},
		}
	}

	async fn on_track(&self, track: Arc<dyn TrackRemote>) {
		if track.kind().await != RtpCodecKind::Audio {
			return;
		}
		let Some(downstream) = self.downstream.lock().take() else {
			if let Some(core) = self.core.upgrade() {
				core.report_failure(String::from(
					"Live voice returned more than one remote audio track",
				));
			}
			return;
		};
		let handle = tokio::spawn(receive_remote_opus(track, downstream, self.core.clone()));
		if let Some(core) = self.core.upgrade() {
			let mut slot = core.remote_audio_task.lock();
			if core.closing.load(Ordering::Acquire) {
				drop(slot);
				handle.abort();
			} else if let Some(prev) = slot.replace(handle) {
				drop(slot);
				prev.abort();
			}
		} else {
			handle.abort();
		}
	}
}

async fn run_data_channel(data_channel: Arc<dyn DataChannel>, core: Weak<HeadlessVoicePeer>) {
	while let Some(event) = data_channel.poll().await {
		let Some(core) = core.upgrade() else {
			return;
		};
		match event {
			DataChannelEvent::OnOpen => core.mark_open(Arc::clone(&data_channel)),
			DataChannelEvent::OnError => {
				core.report_failure(String::from("Live data channel failed"));
			},
			DataChannelEvent::OnClose => break,
			_ => {},
		}
	}
	if let Some(core) = core.upgrade() {
		core.report_failure(String::from("Live data channel closed unexpectedly"));
	}
}

async fn run_input_audio(
	track: Arc<TrackLocalStaticSample>,
	ssrc: SSRC,
	sender: Arc<dyn RtpSender>,
	commands: flume::Receiver<InputCommand>,
	packets: flume::Receiver<Bytes>,
	muted: Arc<AtomicBool>,
	core: Weak<HeadlessVoicePeer>,
) {
	let mut payload_type = None;
	loop {
		tokio::select! {
			biased;
			command = commands.recv_async() => match command {
				Ok(InputCommand::Connected) => {
					if payload_type.is_some() {
						continue;
					}
					match negotiated_payload_type(sender.as_ref()).await {
						Ok(negotiated) => payload_type = Some(negotiated),
						Err(error) => {
							if let Some(core) = core.upgrade() {
								core.report_failure(error);
							}
							return;
						},
					}
				},
				Ok(InputCommand::Close) | Err(_) => return,
			},
			packet = packets.recv_async() => {
				let Ok(packet) = packet else {
					return;
				};
				if muted.load(Ordering::Acquire) {
					continue;
				}
				let Some(payload_type) = payload_type else {
					continue;
				};
				let sample = Sample {
					data: packet,
					duration: OPUS_FRAME_DURATION,
					..Sample::new(Instant::now())
				};
				if let Err(error) = track.write_sample(ssrc, payload_type, &sample, &[]).await {
					if let Some(core) = core.upgrade() {
						core.report_failure(format!("Failed to send live microphone audio: {error}"));
					}
					return;
				}
			},
		}
	}
}

async fn negotiated_payload_type(sender: &dyn RtpSender) -> Result<PayloadType, String> {
	sender
		.get_parameters()
		.await
		.map_err(|error| format!("Failed to read the negotiated live audio codec: {error}"))?
		.rtp_parameters
		.codecs
		.iter()
		.find(|codec| {
			codec
				.rtp_codec
				.mime_type
				.eq_ignore_ascii_case(MIME_TYPE_OPUS)
		})
		.map(|codec| codec.payload_type)
		.ok_or_else(|| String::from("Live voice did not negotiate Opus for microphone audio"))
}

async fn receive_remote_opus(
	track: Arc<dyn TrackRemote>,
	downstream: Arc<DownstreamSink>,
	core: Weak<HeadlessVoicePeer>,
) {
	let ssrc = track.ssrcs().await.first().copied();
	let codec = match ssrc {
		Some(ssrc) => track.codec(ssrc).await,
		None => None,
	};
	let mime_type = codec.map_or_else(String::new, |codec| codec.mime_type);
	if !mime_type.eq_ignore_ascii_case(MIME_TYPE_OPUS) {
		if let Some(core) = core.upgrade() {
			core.report_failure(format!(
				"Live voice negotiated unsupported audio codec {mime_type}"
			));
		}
		return;
	}

	loop {
		let packet = match track.poll().await {
			Some(TrackRemoteEvent::OnRtpPacket(packet)) => packet,
			Some(TrackRemoteEvent::OnError) => {
				if let Some(core) = core.upgrade() {
					core.report_failure(String::from("Live remote audio track failed"));
				}
				return;
			},
			Some(TrackRemoteEvent::OnEnded) | None => {
				if let Some(core) = core.upgrade() {
					core.report_failure(String::from("Live remote audio track ended"));
				}
				return;
			},
			Some(_) => continue,
		};
		if packet.payload.is_empty() || packet.payload.len() > MAX_ENCODED_OPUS_BYTES {
			continue;
		}
		if core
			.upgrade()
			.is_none_or(|peer| peer.closing.load(Ordering::Acquire))
		{
			return;
		}
		downstream.send_opus(packet.payload.to_vec());
	}
}

impl Daemon {
	/// Dispatches a [`VoiceRequest`] from client `from`'s omp session `id`.
	pub(super) fn carly_voice_request(&mut self, from: u64, id: u64, request: VoiceRequest) {
		let Some(client) = self.clients.get(&from) else {
			return;
		};
		if !client.conn.ready || client.key.closed || !client.conn.kind.is_window() {
			return;
		}
		let key: CarlyKey = (client.conn.identity.actor(), client.key.window.clone());
		let tx = client.conn.tx.clone();
		let client_version = client.conn.version;
		match request {
			VoiceRequest::Start { mut voice, purpose } => {
				if let Err(error) = check_voice_protocol_version(client_version) {
					tracing::warn!(
						client = from,
						client_version,
						%error,
						"rejecting Carly live voice call due to protocol mismatch"
					);
					send_omp(
						&tx,
						id,
						&OmpReply::Voice(VoiceReply::Event(VoiceBridgeEvent::Ended(Some(error)))),
					);
					return;
				}
				if !self
					.agents
					.carlys
					.get(&key)
					.is_some_and(|hosted| hosted.holder.0 == from)
				{
					send_omp(
						&tx,
						id,
						&OmpReply::Voice(VoiceReply::Event(VoiceBridgeEvent::Ended(Some(
							String::from("[carly_not_ready] Carly is not connected on this host yet"),
						)))),
					);
					return;
				}
				// Resolve proactive ProposalBriefing against the daemon's authoritative
				// Swarm Board so Gemini Live always speaks the sanitized Russian report.
				let resolved_purpose = match purpose {
					Some(tern_carly::coordinator::VoicePurpose::ProposalBriefing {
						proposal_id,
						revision,
						script,
					}) => match self.carly_tasks.resolve_voice_briefing(&proposal_id, revision, &script) {
						Ok(resolved) => resolved,
						Err(error) => {
							send_omp(
								&tx,
								id,
								&OmpReply::Voice(VoiceReply::Event(VoiceBridgeEvent::Ended(Some(error)))),
							);
							return;
						},
					},
					Some(other) => other,
					None => tern_carly::coordinator::VoicePurpose::Interactive,
				};
				let is_proposal_briefing = matches!(
					resolved_purpose,
					tern_carly::coordinator::VoicePurpose::ProposalBriefing { .. }
				);
				if is_proposal_briefing {
					voice = String::from(tern_carly::gemini::PODCASTER);
				} else if voice.trim().is_empty()
					&& let Some(dirs) = &self.agents.carly_dirs
					&& let Some(config) = dirs.workspace.parent()
				{
					crate::settings::Settings::load_from(config)
						.carly
						.call_voice()
						.clone_into(&mut voice);
				} else if voice == "omp" {
					voice.clear();
				}
				// Tear down any prior or stale live call on this Carly before starting
				// a fresh peer so stale sessions never block subsequent calls.
				let replaced_other = self
					.carly_voices
					.active
					.get(&key)
					.is_some_and(|existing| existing.holder != (from, id));
				self.carly_voice_stop_key(
					&key,
					replaced_other.then(|| String::from("Replaced by a new live voice call")),
				);
				self.carly_voices.next_id += 1;
				let bridge_id = self.carly_voices.next_id;
				if voice == tern_carly::gemini::PODCASTER {
					let (mic, rx) = flume::bounded(MAX_UPSTREAM_QUEUED);
					let downstream = DownstreamSink {
						tx: tx.clone(), session_id: id, seq: AtomicU32::new(0),
						epoch: Instant::now(), mute_until_ms: AtomicU64::new(0),
					};
					let entry = BridgeEntry {
						id: bridge_id, holder: (from, id), tx, voice, phase: HandshakePhase::Open,
						started_at: Instant::now(), watchdog: None, media: BridgeMedia::Gemini { mic, muted: false },
					};
					entry.send_event(VoiceBridgeEvent::Phase("connecting".into()));
					tracing::info!(
						bridge_id,
						session_id = id,
						briefing = is_proposal_briefing,
						"Carly Gemini Live phone bridge"
					);
					self.carly_voices.active.insert(key.clone(), entry);
					self.agents.carlys[&key].worker.gemini_with_purpose(
						bridge_id,
						tern_carly::gemini::Phone::new(rx, move |opus| downstream.send_opus(opus)),
						resolved_purpose,
					);
					return;
				}
				let notes_open = Arc::clone(&self.notes);
				let open_key = key.clone();
				let notes_fail = Arc::clone(&self.notes);
				let fail_key = key.clone();
				let peer = Arc::new(HeadlessVoicePeer::new(
					tx.clone(),
					id,
					move || {
						notes_open.send(Note::CarlyVoice(BridgeNote::Opened {
							key: open_key.clone(),
							id:  bridge_id,
						}));
					},
					move |error| {
						notes_fail.send(Note::CarlyVoice(BridgeNote::Failed {
							key: fail_key.clone(),
							id:  bridge_id,
							error,
						}));
					},
				));
				let entry = BridgeEntry {
					id: bridge_id,
					holder: (from, id),
					tx,
					voice,
					phase: HandshakePhase::CreatingOffer,
					started_at: Instant::now(),
					watchdog: None,
					media: BridgeMedia::WebRtc(Arc::clone(&peer)),
				};
				tracing::info!(
					bridge_id,
					client = from,
					client_version,
					phase = HandshakePhase::CreatingOffer.label(),
					"starting Carly headless live voice bridge"
				);
				entry.send_event(VoiceBridgeEvent::Phase(String::from("connecting")));
				self.carly_voices.active.insert(key.clone(), entry);

				let notes = Arc::clone(&self.notes);
				stencil_os::io(Qos::Interactive).spawn(async move {
					let offer = peer.create_offer_with_timeout(OFFER_TIMEOUT).await;
					notes.send(Note::CarlyVoice(BridgeNote::Offered {
						key,
						id: bridge_id,
						offer,
					}));
				});
			},
			VoiceRequest::Mute(muted) => {
				if let Some(entry) = self
					.carly_voices
					.active
					.get_mut(&key)
					.filter(|entry| entry.holder == (from, id))
				{
					match &mut entry.media {
						BridgeMedia::WebRtc(peer) => peer.set_muted(muted),
						BridgeMedia::Gemini { muted: gate, .. } => *gate = muted,
					}
					if let Some(hosted) = self.agents.carlys.get(&key) {
						hosted
							.worker
							.send(tern_carly::remote::Request::VoiceMute(muted));
					}
				}
			},
			VoiceRequest::Interrupt => {
				if let Some(entry) = self
					.carly_voices
					.active
					.get(&key)
					.filter(|entry| entry.holder == (from, id))
				{
					match &entry.media {
						BridgeMedia::WebRtc(peer) => peer.interrupt(),
						BridgeMedia::Gemini { .. } => if let Some(hosted) = self.agents.carlys.get(&key) {
							hosted.worker.interrupt();
						},
					}
				}
			},
			VoiceRequest::Stop => {
				let matches = self
					.carly_voices
					.active
					.get(&key)
					.is_some_and(|entry| entry.holder == (from, id));
				if matches {
					if let Some(mut entry) = self.carly_voices.active.remove(&key) {
						entry.teardown();
						if let Some(hosted) = self.agents.carlys.get(&key) {
							hosted.worker.send(tern_carly::remote::Request::VoiceStop);
						}
						entry.send_event(VoiceBridgeEvent::Ended(None));
					}
				}
			},
			VoiceRequest::Audio { opus, .. } => {
				if let Some(entry) = self
					.carly_voices
					.active
					.get(&key)
					.filter(|entry| entry.holder == (from, id))
				{
					match &entry.media {
						BridgeMedia::WebRtc(peer) => peer.push_upstream_opus(Bytes::from(opus)),
						BridgeMedia::Gemini { mic, muted } => {
							if !muted && !opus.is_empty() && opus.len() <= MAX_ENCODED_OPUS_BYTES {
								let _ = mic.try_send(opus);
							}
						},
					}
				}
			},
		}
	}

	/// Handles async completions from a [`HeadlessVoicePeer`].
	pub(super) fn carly_voice_note(&mut self, note: BridgeNote) {
		match note {
			BridgeNote::Offered { key, id, offer } => {
				let current = self
					.carly_voices
					.active
					.get(&key)
					.is_some_and(|entry| entry.id == id);
				if !current {
					return;
				}
				match offer {
					Ok(sdp_offer) => {
						let (holder_client, voice) = {
							let Some(entry) = self.carly_voices.active.get_mut(&key) else {
								return;
							};
							entry.arm_watchdog(
								key.clone(),
								HandshakePhase::AwaitingSdpAnswer,
								SDP_ANSWER_TIMEOUT,
								Arc::clone(&self.notes),
							);
							(entry.holder.0, entry.voice.clone())
						};
						if let Some(hosted) = self
							.agents
							.carlys
							.get(&key)
							.filter(|hosted| hosted.holder.0 == holder_client)
						{
							hosted.worker.connect_voice(id, sdp_offer, voice);
						} else if let Some(mut entry) = self.carly_voices.active.remove(&key) {
							entry.teardown();
							entry.send_event(VoiceBridgeEvent::Ended(Some(String::from(
								"[awaiting_sdp_answer] Carly session closed before voice connected",
							))));
						}
					},
					Err(error) => {
						if let Some(mut entry) = self.carly_voices.active.remove(&key) {
							tracing::warn!(
								bridge_id = entry.id,
								phase = entry.phase.label(),
								elapsed_ms = entry.started_at.elapsed().as_millis(),
								%error,
								"Carly live voice offer failed"
							);
							entry.teardown();
							entry.send_event(VoiceBridgeEvent::Ended(Some(error)));
						}
					},
				}
			},
			BridgeNote::Opened { key, id } => {
				if let Some(entry) = self
					.carly_voices
					.active
					.get_mut(&key)
					.filter(|entry| entry.id == id)
				{
					entry.phase = HandshakePhase::Open;
					entry.cancel_watchdog();
					tracing::info!(
						bridge_id = entry.id,
						elapsed_ms = entry.started_at.elapsed().as_millis(),
						"Carly headless live voice bridge connected"
					);
				}
			},
			BridgeNote::Timeout { key, id, phase } => {
				let stalled = self
					.carly_voices
					.active
					.get(&key)
					.is_some_and(|entry| entry.id == id && entry.phase == phase);
				if !stalled {
					return;
				}
				if let Some(mut entry) = self.carly_voices.active.remove(&key) {
					let error = phase.timeout_error(phase.timeout());
					tracing::warn!(
						bridge_id = entry.id,
						phase = phase.label(),
						elapsed_ms = entry.started_at.elapsed().as_millis(),
						%error,
						"Carly headless live voice handshake timed out; tearing down stale session"
					);
					entry.teardown();
					if let Some(hosted) = self.agents.carlys.get(&key) {
						hosted.worker.send(tern_carly::remote::Request::VoiceStop);
					}
					entry.send_event(VoiceBridgeEvent::Ended(Some(error)));
				}
			},
			BridgeNote::Failed { key, id, error } => {
				let current = self
					.carly_voices
					.active
					.get(&key)
					.is_some_and(|entry| entry.id == id);
				if !current {
					return;
				}
				if let Some(mut entry) = self.carly_voices.active.remove(&key) {
					let diagnostic = format!("[{}] {error}", entry.phase.label());
					tracing::warn!(
						bridge_id = entry.id,
						phase = entry.phase.label(),
						elapsed_ms = entry.started_at.elapsed().as_millis(),
						%diagnostic,
						"Carly headless live voice bridge failed"
					);
					entry.teardown();
					if let Some(hosted) = self.agents.carlys.get(&key) {
						hosted.worker.send(tern_carly::remote::Request::VoiceStop);
					}
					entry.send_event(VoiceBridgeEvent::Ended(Some(diagnostic)));
				}
			},
		}
	}

	/// Applies the SDP answer returned by Carly's `omp` `live_connect`.
	pub(super) fn carly_voice_answer(&mut self, key: &CarlyKey, sdp: String) {
		let Some(entry) = self.carly_voices.active.get_mut(key) else {
			return;
		};
		if entry.phase != HandshakePhase::AwaitingSdpAnswer {
			tracing::debug!(
				bridge_id = entry.id,
				phase = entry.phase.label(),
				"ignoring stale SDP answer for Carly live voice bridge"
			);
			return;
		}
		entry.arm_watchdog(
			key.clone(),
			HandshakePhase::ConnectingPeer,
			PEER_CONNECT_TIMEOUT,
			Arc::clone(&self.notes),
		);
		let BridgeMedia::WebRtc(peer) = &entry.media else { return };
		let peer = Arc::clone(peer);
		let id = entry.id;
		let key = key.clone();
		let notes = Arc::clone(&self.notes);
		stencil_os::io(Qos::Interactive).spawn(async move {
			if let Err(error) = peer.accept_answer(sdp).await {
				notes.send(Note::CarlyVoice(BridgeNote::Failed { key, id, error }));
			}
		});
	}

	/// Forwards a voice event from Carly's worker to the active voice bridge
	/// holder, tearing down the headless peer when `omp` ends the call.
	pub(super) fn carly_voice_event(&mut self, key: &CarlyKey, event: VoiceBridgeEvent) {
		if matches!(event, VoiceBridgeEvent::Ended(_)) {
			if let Some(mut entry) = self.carly_voices.active.remove(key) {
				entry.teardown();
				entry.send_event(event);
			}
		} else if let Some(entry) = self.carly_voices.active.get(key) {
			entry.send_event(event);
		}
	}

	/// Stops any active voice bridge for `key`, telling Carly's worker to stop
	/// and optionally notifying the calling client.
	pub(super) fn carly_voice_stop_key(&mut self, key: &CarlyKey, notify: Option<String>) {
		if let Some(mut entry) = self.carly_voices.active.remove(key) {
			entry.teardown();
			if let Some(hosted) = self.agents.carlys.get(key) {
				hosted.worker.send(tern_carly::remote::Request::VoiceStop);
			}
			if let Some(reason) = notify {
				entry.send_event(VoiceBridgeEvent::Ended(Some(reason)));
			}
		}
	}

	/// Stops every active voice bridge whose holder matches `predicate`
	/// (session close, client disconnect, or Carly release).
	pub(super) fn carly_voice_close_holder(
		&mut self,
		predicate: impl Fn((u64, u64)) -> bool,
		notify: Option<String>,
	) {
		let keys: Vec<CarlyKey> = self
			.carly_voices
			.active
			.iter()
			.filter(|(_, entry)| predicate(entry.holder))
			.map(|(key, _)| key.clone())
			.collect();
		for key in keys {
			self.carly_voice_stop_key(&key, notify.clone());
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn voice_protocol_version_check_surfaces_mismatch_immediately() {
		let err = check_voice_protocol_version(MIN_VOICE_PROTOCOL_LEVEL.saturating_sub(1))
			.expect_err("older protocol level must fail immediately");
		assert!(err.contains("[protocol_mismatch]"), "{err}");
		assert!(err.contains(&MIN_VOICE_PROTOCOL_LEVEL.to_string()), "{err}");

		assert!(check_voice_protocol_version(MIN_VOICE_PROTOCOL_LEVEL).is_ok());
		assert!(check_voice_protocol_version(crate::daemon::wire::VERSION).is_ok());
	}

	#[test]
	fn handshake_phase_timeouts_report_explicit_diagnostics() {
		let offer = HandshakePhase::CreatingOffer.timeout_error(OFFER_TIMEOUT);
		assert!(offer.contains("[creating_offer]"), "{offer}");
		let answer = HandshakePhase::AwaitingSdpAnswer.timeout_error(SDP_ANSWER_TIMEOUT);
		assert!(answer.contains("[awaiting_sdp_answer]"), "{answer}");
		let peer = HandshakePhase::ConnectingPeer.timeout_error(PEER_CONNECT_TIMEOUT);
		assert!(peer.contains("[connecting_peer]"), "{peer}");
	}

	#[test]
	fn bridge_timeout_and_failure_cleanly_teardown_and_unblock_subsequent_calls() {
		let rt = tokio::runtime::Builder::new_current_thread()
			.enable_all()
			.build()
			.unwrap();
		rt.block_on(async {
			let budget = crate::daemon::outbox::Budget::default();
			let (outbox, _inbox) = budget.channel();
			let opened = Arc::new(AtomicBool::new(false));
			let failed = Arc::new(Mutex::new(None::<String>));
			let opened_c = Arc::clone(&opened);
			let failed_c = Arc::clone(&failed);

			let peer = Arc::new(HeadlessVoicePeer::new(
				outbox.clone(),
				1,
				move || {
					opened_c.store(true, Ordering::Release);
				},
				move |err| {
					*failed_c.lock() = Some(err);
				},
			));

			// Closing a peer cleanly transitions signal to Closed and is idempotent,
			// ensuring dropped/timed-out peers never leak tasks or block subsequent calls.
			peer.report_failure(String::from("simulated peer drop"));
			assert_eq!(failed.lock().as_deref(), Some("simulated peer drop"));
			peer.close().await;
			peer.close().await;
			assert!(matches!(*peer.signal_tx.borrow(), PeerSignal::Closed));

			// A subsequent peer starts cleanly after the prior peer was torn down.
			let peer2 = Arc::new(HeadlessVoicePeer::new(outbox, 2, || {}, |_| {}));
			let offer = peer2
				.create_offer_with_timeout(Duration::from_secs(5))
				.await
				.expect("fresh peer creates SDP offer cleanly after prior teardown");
			assert!(offer.contains("m=audio"), "{offer}");
			peer2.close().await;
			assert!(matches!(*peer2.signal_tx.borrow(), PeerSignal::Closed));
		});
	}
}
