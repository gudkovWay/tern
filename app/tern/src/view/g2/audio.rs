//! Wire snapshots from the Android call service, the separate dictation
//! recorder, the RAM-only AyuGram/Telegram notification listener, and the
//! 48 kHz mono 20 ms pure-Rust Opus codec.

use opus_rs::{Application, OpusDecoder, OpusEncoder};
use serde::Deserialize;

/// 48 kHz mono 20 ms Opus frame constants matching `CarlyCallAudio.java`.
pub const SAMPLE_RATE: i32 = 48_000;
pub const CHANNELS: usize = 1;
pub const FRAME_SAMPLES: usize = 960;
pub const FRAME_BYTES: usize = FRAME_SAMPLES * 2;
const MAX_OPUS_BYTES: usize = 1_275;
// RFC 6716: one RTP payload may contain several frames, up to 120 ms.
const MAX_DECODED_SAMPLES: usize = FRAME_SAMPLES * 6;
/// Keep at most 120 ms of unencoded PCM if capture bursts ahead.
const MAX_PENDING_BYTES: usize = FRAME_BYTES * 6;

/// One atomic snapshot from `CarlyCallService.statusJson()`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
	pub active:              bool,
	pub epoch:               u64,
	pub muted:               bool,
	pub silenced:            bool,
	pub headset:             bool,
	pub speaking:            bool,
	pub level:               f32,
	pub captured_ms:         u64,
	pub error:               Option<String>,
	#[serde(default)]
	pub private_audio_ready: Option<bool>,
	#[serde(default)]
	pub speaker_override:    bool,
	#[serde(default)]
	pub headset_dropped:     bool,
}

impl Status {
	/// Strict private playback gate (M0.4): playback is permitted ONLY when a
	/// private headset route is active (or explicit user speaker override is
	/// set) and the headset has not dropped. Never leak Carly speech into the
	/// phone's built-in speaker!
	pub fn playback_allowed(&self) -> bool {
		if self.headset_dropped {
			return false;
		}
		match self.private_audio_ready {
			Some(ready) => ready || self.speaker_override,
			None => self.headset || self.speaker_override,
		}
	}
}

/// Dictation only, excluding overlay and call audio.
#[derive(Clone, Copy, Debug, Deserialize)]
pub struct Recording {
	pub capture_id:  u64,
	pub captured_ms: u64,
	pub level:       f32,
	pub paused:      bool,
	pub silenced:    bool,
}

/// One individual message inside a `MessagingStyle` notification thread.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramMessage {
	#[serde(default)]
	pub sender:  String,
	#[serde(default)]
	pub text:    String,
	#[serde(default)]
	pub time_ms: u64,
}

fn default_notice_app() -> String {
	String::from("ayugram")
}

/// One RAM-only notification snapshot from `TelegramNoticeService.noticesJson()`.
///
/// Tolerates both the full 3-level notification schema (`app`, `chat`, `count`,
/// `canReply`, `messages`) and minimal older payloads cleanly.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TelegramNotice {
	pub id:        String,
	#[serde(default = "default_notice_app")]
	pub app:       String,
	#[serde(default)]
	pub chat:      String,
	#[serde(default)]
	pub sender:    String,
	#[serde(default)]
	pub preview:   String,
	#[serde(default)]
	pub time_ms:   u64,
	#[serde(default)]
	pub count:     usize,
	#[serde(default)]
	pub can_reply: bool,
	#[serde(default)]
	pub messages:  Vec<TelegramMessage>,
}

impl TelegramNotice {
	/// Normalized app key: `"ayugram"`, `"ozon"`, or `"yandex"`.
	pub fn normalized_app(&self) -> &str {
		match self.app.trim() {
			s if s.eq_ignore_ascii_case("ozon") => "ozon",
			s if s.eq_ignore_ascii_case("yandex")
				|| s.eq_ignore_ascii_case("yandex_go")
				|| s.eq_ignore_ascii_case("yandexgo") =>
			{
				"yandex"
			},
			_ => "ayugram",
		}
	}

	/// Display chat/item title with clean fallback to `sender` or app label.
	pub fn chat_title(&self) -> &str {
		let chat = self.chat.trim();
		if !chat.is_empty() {
			return chat;
		}
		let sender = self.sender.trim();
		if !sender.is_empty() {
			return sender;
		}
		match self.normalized_app() {
			"ozon" => "Ozon Доставка",
			"yandex" => "Yandex Go",
			_ => "AyuGram",
		}
	}

	/// Unread message count for this chat/item (at least 1).
	pub fn message_count(&self) -> usize {
		self.count.max(self.messages.len()).max(1)
	}

	/// All messages in this notification thread, falling back to a single
	/// message synthesized from `(sender, preview, time_ms)`.
	pub fn thread_messages(&self) -> Vec<TelegramMessage> {
		if !self.messages.is_empty() {
			return self.messages.clone();
		}
		vec![TelegramMessage {
			sender:  self.sender.clone(),
			text:    self.preview.clone(),
			time_ms: self.time_ms,
		}]
	}
}

/// Sends a direct inline reply to an Android notification via `RemoteInput`.
#[cfg(target_os = "android")]
#[allow(dead_code)]
pub(super) fn reply_notice(id: &str, text: &str) -> bool {
	crate::view::g2_audio::reply_notice(id, text)
}

/// Non-Android stub for `StencilActivity.g2ReplyNotice`.
#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
pub(super) fn reply_notice(_id: &str, _text: &str) -> bool {
	false
}

/// Copies a draft to Android clipboard and opens the notification's target chat.
#[cfg(target_os = "android")]
#[allow(dead_code)]
pub(super) fn open_draft(id: &str, text: &str) -> bool {
	crate::view::g2_audio::open_draft(id, text)
}

/// Non-Android stub for `StencilActivity.g2OpenDraft`.
#[cfg(not(target_os = "android"))]
#[allow(dead_code)]
pub(super) fn open_draft(_id: &str, _text: &str) -> bool {
	false
}

/// Full-duplex 48 kHz mono 20 ms PCM16LE ↔ Opus codec for host-bridged calls.
pub struct OpusCodec {
	encoder: OpusEncoder,
	decoder: OpusDecoder,
	pending: Vec<u8>,
	pcm_in:  [f32; FRAME_SAMPLES],
	pcm_out: Box<[f32]>,
	packet:  [u8; MAX_OPUS_BYTES],
}

impl OpusCodec {
	pub fn new() -> Result<Self, String> {
		let mut encoder = OpusEncoder::new(SAMPLE_RATE, CHANNELS, Application::RestrictedLowDelay)
			.map_err(|e| format!("Opus encoder init failed: {e:?}"))?;
		encoder.bitrate_bps = 32_000;
		let decoder = OpusDecoder::new(SAMPLE_RATE, CHANNELS)
			.map_err(|e| format!("Opus decoder init failed: {e:?}"))?;
		Ok(Self {
			encoder,
			decoder,
			pending: Vec::with_capacity(FRAME_BYTES * 2),
			pcm_in: [0.0; FRAME_SAMPLES],
			pcm_out: vec![0.0; MAX_DECODED_SAMPLES].into_boxed_slice(),
			packet: [0u8; MAX_OPUS_BYTES],
		})
	}

	/// Drops buffered partial PCM samples (e.g. on mute or interruption).
	#[cfg_attr(not(target_os = "android"), allow(dead_code))]
	pub fn clear_capture(&mut self) {
		self.pending.fill(0);
		self.pending.clear();
	}

	/// Appends PCM16LE bytes and encodes every complete 20 ms (1920-byte) frame
	/// into raw Opus packets.
	pub fn encode_pcm(&mut self, pcm: &[u8]) -> Vec<Vec<u8>> {
		if pcm.is_empty() {
			return Vec::new();
		}
		self.pending.extend_from_slice(pcm);
		if self.pending.len() > MAX_PENDING_BYTES {
			let drop_bytes = (self.pending.len() - MAX_PENDING_BYTES) & !1;
			self.pending.drain(..drop_bytes);
		}
		let mut out = Vec::with_capacity(self.pending.len() / FRAME_BYTES);
		let mut offset = 0;
		while offset + FRAME_BYTES <= self.pending.len() {
			let chunk = &self.pending[offset..offset + FRAME_BYTES];
			for (slot, pair) in self.pcm_in.iter_mut().zip(chunk.chunks_exact(2)) {
				let sample = i16::from_le_bytes([pair[0], pair[1]]);
				*slot = f32::from(sample) / 32_768.0;
			}
			if let Ok(len) = self
				.encoder
				.encode(&self.pcm_in, FRAME_SAMPLES, &mut self.packet)
				&& len > 0
			{
				out.push(self.packet[..len].to_vec());
			}
			offset += FRAME_BYTES;
		}
		if offset > 0 {
			self.pending[..offset].fill(0);
			self.pending.drain(..offset);
		}
		out
	}

	/// Append only decoded samples, not the capacity of the receive buffer.
	pub fn decode_into(&mut self, packet: &[u8], pcm: &mut Vec<u8>) -> Result<usize, &'static str> {
		if packet.len() < 2 || packet.len() > MAX_OPUS_BYTES {
			return Err("invalid Opus payload size");
		}
		let samples = self.decoder.decode(packet, MAX_DECODED_SAMPLES, &mut self.pcm_out)?;
		if samples == 0 || samples > self.pcm_out.len() {
			return Err("invalid Opus duration");
		}
		pcm.reserve(samples * 2);
		for &sample in &self.pcm_out[..samples] {
			let clamped = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
			pcm.extend_from_slice(&clamped.to_le_bytes());
		}
		Ok(samples)
	}
}

#[cfg(test)]
mod tests {
	use super::{
		FRAME_BYTES, FRAME_SAMPLES, MAX_OPUS_BYTES, OpusCodec, Recording, SAMPLE_RATE, Status,
		TelegramNotice,
	};

	#[test]
	fn snapshots_parse_java_camel_case_and_telegram_notices() {
		let call: Status = serde_json::from_str(
			r#"{"active":true,"epoch":9007199254740993,"muted":false,"silenced":true,"headset":true,"speaking":true,"level":0.5,"capturedMs":301000,"error":null}"#,
		)
		.unwrap();
		assert_eq!(call.epoch, 9_007_199_254_740_993);
		assert!(call.active && call.silenced && !call.muted);
		assert_eq!(call.captured_ms, 301_000);
		assert!(call.headset && call.speaking && call.error.is_none());
		assert_eq!(call.level, 0.5);

		let notices: Vec<TelegramNotice> = serde_json::from_str(
			r#"[{"id":"0123456789abcdef","sender":"Alice","preview":"Привет","timeMs":1700000000000}]"#,
		)
		.unwrap();
		assert_eq!(notices.len(), 1);
		assert_eq!(notices[0].id, "0123456789abcdef");
		assert_eq!(notices[0].normalized_app(), "ayugram");
		assert_eq!(notices[0].chat_title(), "Alice");
		assert_eq!(notices[0].sender, "Alice");
		assert_eq!(notices[0].preview, "Привет");
		assert_eq!(notices[0].time_ms, 1_700_000_000_000);
		assert_eq!(notices[0].message_count(), 1);
		assert!(!notices[0].can_reply);
		assert_eq!(notices[0].thread_messages().len(), 1);

		let full: Vec<TelegramNotice> = serde_json::from_str(
			r#"[{"id":"fedcba9876543210","app":"ayugram","chat":"Алекс","sender":"Алекс","preview":"Жду у входа","timeMs":1735661640000,"count":2,"canReply":true,"messages":[{"sender":"Алекс","text":"Вышел","timeMs":1735661600000},{"sender":"Алекс","text":"Жду у входа","timeMs":1735661640000}]},{"id":"1111222233334444","app":"ozon","chat":"Ozon","sender":"Ozon","preview":"Курьер через 4м","timeMs":1735661650000,"count":1,"canReply":false,"messages":[]}]"#,
		)
		.unwrap();
		assert_eq!(full.len(), 2);
		assert_eq!(full[0].normalized_app(), "ayugram");
		assert_eq!(full[0].chat_title(), "Алекс");
		assert_eq!(full[0].message_count(), 2);
		assert!(full[0].can_reply);
		assert_eq!(full[0].thread_messages().len(), 2);
		assert_eq!(full[1].normalized_app(), "ozon");
		assert!(!full[1].can_reply);
		assert_eq!(full[1].thread_messages()[0].text, "Курьер через 4м");
		assert!(!super::reply_notice("fedcba9876543210", "Ок"));
		assert!(!super::open_draft("fedcba9876543210", "Ок"));

		let json =
			r#"{"capture_id":77,"captured_ms":150,"level":0.0,"paused":true,"silenced":false}"#;
		let recording: Recording = serde_json::from_str(json).unwrap();
		assert!(recording.paused && !recording.silenced);
		assert_eq!(recording.capture_id, 77);
		assert_eq!((recording.captured_ms, recording.level), (150, 0.0));
		assert!(serde_json::from_str::<Status>(json).is_err());
	}

	#[test]
	fn opus_codec_round_trips_48khz_mono_20ms_pcm_frames() {
		let mut codec = OpusCodec::new().unwrap();
		let mut pcm = Vec::with_capacity(FRAME_BYTES * 2);
		for i in 0..(FRAME_SAMPLES * 2) {
			let phase = std::f32::consts::TAU * 440.0 * i as f32 / SAMPLE_RATE as f32;
			let sample = (phase.sin() * 16_000.0).round() as i16;
			pcm.extend_from_slice(&sample.to_le_bytes());
		}
		// Feed in unaligned chunks to verify internal buffering.
		let first = codec.encode_pcm(&pcm[..1000]);
		assert!(first.is_empty());
		let packets = codec.encode_pcm(&pcm[1000..]);
		assert_eq!(packets.len(), 2);
		for packet in &packets {
			let mut decoded = Vec::new();
			assert_eq!(codec.decode_into(packet, &mut decoded).unwrap(), FRAME_SAMPLES);
			assert_eq!(decoded.len(), FRAME_BYTES);
			let energy: f64 = decoded
				.chunks_exact(2)
				.map(|p| f64::from(i16::from_le_bytes([p[0], p[1]])).abs())
				.sum();
			assert!(energy > 0.0);
		}
		// Oversized packets must be rejected before touching the decoder.
		assert!(codec.decode_into(&[0u8; MAX_OPUS_BYTES + 1], &mut Vec::new()).is_err());
	}

	/// No sound devices. Feed a synthetic greeting through the same encoder
	/// as Android capture and decode the actual Live response on the phone path.
	#[cfg(desktop)]
	#[test]
	#[ignore = "requires a synthetic TERN_CARLY_TEST_PCM (mono 48 kHz s16le) and Gemini Live quota"]
	fn live_phone_codec_round_trip() {
		use std::{sync::Arc, time::{Duration, Instant}};
		use tern_carly::{
			Event, Voice, gemini::Phone, prompt::Host, remote::{Open, Reply, Request},
			worker::{Hosted, Worker},
		};
		let pcm = std::fs::read(std::env::var_os("TERN_CARLY_TEST_PCM").unwrap()).unwrap();
		let dir = tempfile::tempdir().unwrap();
		let path = dir.path();
		let hosted = Hosted {
			launcher: Arc::new(|| Err("No executor in audio test".into())),
			workspace: path.join("workspace"), state: path.join("state"),
			schedule: path.join("schedule"), runs: path.join("runs"), lease: path.join("lease"),
			idle: tern_carly::IDLE,
		};
		let open = Open {
			take: false, seen: None, model: tern_carly::HELIUM_LOW.into(),
			host: Host { name: "Tern".into(), guide: String::new() }, tools: vec![], heartbeat: None,
		};
		let worker = Worker::spawn(hosted, open, stencil_thread::Wake::Noop).unwrap();
		let (mic, input) = flume::bounded(24);
		let (play, frames) = flume::bounded(64);
		worker.gemini(1, Phone::new(input, move |p| { let _ = play.try_send(p); }));
		let mut codec = OpusCodec::new().unwrap();
		let mut ready = false;
		let mut heard = false;
		let mut said = false;
		let mut samples = Vec::new();
		let mut sent = 0;
		let deadline = Instant::now() + Duration::from_secs(40);
		loop {
			for reply in worker.take() {
				let Reply::Events { events, .. } = reply else { continue };
				for event in events {
					match event {
						Event::Voice(Voice::Phase(p)) if p == "listening" => ready = true,
						Event::Voice(Voice::Heard(s, _)) => heard |= !s.trim().is_empty(),
						Event::Voice(Voice::Said(s, _)) => said |= !s.trim().is_empty(),
						Event::Voice(Voice::Ended(why)) => panic!("unexpected end: {why:?}"),
						_ => {},
					}
				}
			}
			if ready && sent < 320 {
				let bytes = if sent < 200 { &pcm[sent * FRAME_BYTES..(sent + 1) * FRAME_BYTES] } else { &[0; FRAME_BYTES][..] };
				let packets = codec.encode_pcm(bytes);
				assert_eq!(packets.len(), 1);
				mic.try_send(packets.into_iter().next().unwrap()).unwrap();
				sent += 1;
			}
			while let Ok(p) = frames.try_recv() {
				assert_eq!(codec.decode_into(&p, &mut samples), Ok(FRAME_SAMPLES));
			}
			if heard && said && samples.len() >= FRAME_BYTES * 40 { break; }
			assert!(Instant::now() < deadline, "ready={ready} sent={sent} heard={heard} said={said} bytes={}", samples.len());
			std::thread::sleep(Duration::from_millis(20));
		}
		assert!(samples.chunks_exact(2).any(|s| i16::from_le_bytes([s[0],s[1]]).unsigned_abs() > 200));
		worker.send(Request::VoiceStop);
		let call = 'archive: loop {
			for reply in worker.take() {
				if let Reply::Events { mut replays, .. } = reply && let Some(call) = replays.pop() {
					break 'archive call;
				}
			}
			assert!(Instant::now() < deadline, "no call archive on hangup");
			std::thread::sleep(Duration::from_millis(20));
		};
		assert!(call.phone);
		assert!(call.events.len() >= 3);
		assert_eq!(tern_carly::replay::Replay::recent(&path.join("voice-replay")).unwrap(), [call]);
	}

	#[test]
	fn opus_accepts_variable_packet_lengths_without_padding_or_stale_pcm() {
		let mut codec = OpusCodec::new().unwrap();
		let mut pcm = Vec::new();
		// CELT silence, one 10 ms frame or N identical 20 ms frames (code 3 CBR).
		for ms in [10, 20, 40, 60, 120, 10] {
			let mut packet = if ms == 10 { vec![0xf0, 0xff, 0xfe] } else { vec![0xfb, ms / 20] };
			for _ in 0..ms / 20 {
				packet.extend_from_slice(&[0xff, 0xfe]);
			}
			let before = pcm.len();
			let samples = 48 * usize::from(ms);
			assert_eq!(codec.decode_into(&packet, &mut pcm), Ok(samples));
			assert_eq!(pcm.len() - before, samples * 2);
		}
		let before = pcm.len();
		for bad in [&[][..], &[0xfb], &[0xfb, 0], &[0xfb, 7, 0]] {
			assert!(codec.decode_into(bad, &mut pcm).is_err());
			assert_eq!(pcm.len(), before);
		}
	}
}
