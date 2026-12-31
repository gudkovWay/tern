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

use super::{CarlyKey, Daemon, Note, Outbox, send_omp};
use crate::daemon::omp::{OmpReply, VoiceBridgeEvent, VoiceReply, VoiceRequest};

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
const UDP_BIND_ADDRS: [&str; 2] = ["0.0.0.0:0", "[::]:0"];
const TRACK_STREAM_ID: &str = "tern-carly-live";
const TRACK_ID: &str = "audio";
const INTERRUPT_EVENT: &str = r#"{"type":"response.cancel"}"#;

/// Async bridge completions posted back to the daemon loop.
pub(super) enum BridgeNote {
	/// `create_offer` completed or failed.
	Offered {
		key:   CarlyKey,
		id:    u64,
		offer: Result<String, String>,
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
		for (_, entry) in self.active.drain() {
			entry.close_peer();
		}
	}
}

pub(super) struct BridgeEntry {
	id:                u64,
	pub(super) holder: (u64, u64),
	tx:     Outbox,
	voice:  String,
	peer:   Arc<HeadlessVoicePeer>,
}

impl BridgeEntry {
	fn send_event(&self, event: VoiceBridgeEvent) {
		send_omp(&self.tx, self.holder.1, &OmpReply::Voice(VoiceReply::Event(event)));
	}

	fn close_peer(&self) {
		let peer = Arc::clone(&self.peer);
		stencil_os::io(Qos::Interactive).spawn(async move {
			peer.close().await;
		});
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
	on_failure:        Box<dyn Fn(String) + Send + Sync>,
	signal_tx:         watch::Sender<PeerSignal>,
	started:           AtomicBool,
	closing:           AtomicBool,
	muted:             Arc<AtomicBool>,
	failure_reported:  AtomicBool,
}

impl HeadlessVoicePeer {
	fn new(
		tx: Outbox,
		session_id: u64,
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
			on_failure: Box::new(on_failure),
			signal_tx,
			started: AtomicBool::new(false),
			closing: AtomicBool::new(false),
			muted: Arc::new(AtomicBool::new(false)),
			failure_reported: AtomicBool::new(false),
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
		match request {
			VoiceRequest::Start { mut voice } => {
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
							String::from("Carly is not connected on this host yet"),
						)))),
					);
					return;
				}
				if voice.trim().is_empty()
					&& let Some(dirs) = &self.agents.carly_dirs
					&& let Some(config) = dirs.workspace.parent()
				{
					crate::settings::Settings::load_from(config)
						.carly
						.voice
						.clone_into(&mut voice);
				}
				// Tear down any prior live call on this Carly before starting a fresh peer.
				self.carly_voice_stop_key(&key, None);
				self.carly_voices.next_id += 1;
				let bridge_id = self.carly_voices.next_id;
				let notes = Arc::clone(&self.notes);
				let fail_key = key.clone();
				let peer = Arc::new(HeadlessVoicePeer::new(tx.clone(), id, move |error| {
					notes.send(Note::CarlyVoice(BridgeNote::Failed {
						key: fail_key.clone(),
						id: bridge_id,
						error,
					}));
				}));
				let entry = BridgeEntry {
					id: bridge_id,
					holder: (from, id),
					tx,
					voice,
					peer: Arc::clone(&peer),
				};
				entry.send_event(VoiceBridgeEvent::Phase(String::from("connecting")));
				self.carly_voices.active.insert(key.clone(), entry);

				let notes = Arc::clone(&self.notes);
				stencil_os::io(Qos::Interactive).spawn(async move {
					let offer = Box::pin(peer.create_offer()).await;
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
					.get(&key)
					.filter(|entry| entry.holder == (from, id))
				{
					entry.peer.set_muted(muted);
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
					entry.peer.interrupt();
				}
			},
			VoiceRequest::Stop => {
				let matches = self
					.carly_voices
					.active
					.get(&key)
					.is_some_and(|entry| entry.holder == (from, id));
				if matches {
					if let Some(entry) = self.carly_voices.active.remove(&key) {
						entry.close_peer();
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
					entry.peer.push_upstream_opus(Bytes::from(opus));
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
						let Some(entry) = self.carly_voices.active.get(&key) else {
							return;
						};
						let holder_client = entry.holder.0;
						let voice = entry.voice.clone();
						if let Some(hosted) = self
							.agents
							.carlys
							.get(&key)
							.filter(|hosted| hosted.holder.0 == holder_client)
						{
							hosted
								.worker
								.send(tern_carly::remote::Request::VoiceConnect { sdp_offer, voice });
						} else if let Some(entry) = self.carly_voices.active.remove(&key) {
							entry.close_peer();
							entry.send_event(VoiceBridgeEvent::Ended(Some(String::from(
								"Carly session closed before voice connected",
							))));
						}
					},
					Err(error) => {
						if let Some(entry) = self.carly_voices.active.remove(&key) {
							entry.close_peer();
							entry.send_event(VoiceBridgeEvent::Ended(Some(error)));
						}
					},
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
				if let Some(entry) = self.carly_voices.active.remove(&key) {
					entry.close_peer();
					if let Some(hosted) = self.agents.carlys.get(&key) {
						hosted.worker.send(tern_carly::remote::Request::VoiceStop);
					}
					entry.send_event(VoiceBridgeEvent::Ended(Some(error)));
				}
			},
		}
	}

	/// Applies the SDP answer returned by Carly's `omp` `live_connect`.
	pub(super) fn carly_voice_answer(&mut self, key: &CarlyKey, sdp: String) {
		let Some(entry) = self.carly_voices.active.get(key) else {
			return;
		};
		let peer = Arc::clone(&entry.peer);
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
			if let Some(entry) = self.carly_voices.active.remove(key) {
				entry.close_peer();
				entry.send_event(event);
			}
		} else if let Some(entry) = self.carly_voices.active.get(key) {
			entry.send_event(event);
		}
	}

	/// Stops any active voice bridge for `key`, telling Carly's worker to stop
	/// and optionally notifying the calling client.
	pub(super) fn carly_voice_stop_key(&mut self, key: &CarlyKey, notify: Option<String>) {
		if let Some(entry) = self.carly_voices.active.remove(key) {
			entry.close_peer();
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
