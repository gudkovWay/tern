//! Wire snapshots from the Android call service and the separate dictation
//! recorder.

use serde::Deserialize;

/// One atomic snapshot. `epoch` identifies a call even after hangup.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Status {
	pub active:      bool,
	pub muted:       bool,
	pub headset:     bool,
	pub speaking:    bool,
	pub captured_ms: u64,
	pub level:       f32,
	pub silenced:    bool,
	pub error:       Option<String>,
	pub epoch:       u64,
	#[serde(default)]
	pub revision:    u64,
	#[serde(default)]
	pub selection:   i64,
	#[serde(default)]
	pub talking:     bool,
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

#[cfg(test)]
mod tests {
	use super::{Recording, Status};

	#[test]
	fn snapshots_keep_call_and_dictation_identifiers_distinct() {
		let call: Status = serde_json::from_str(
			r#"{"active":true,"muted":false,"headset":true,"speaking":false,"captured_ms":301000,"level":0.5,"silenced":true,"error":null,"epoch":9007199254740993}"#,
		)
		.unwrap();
		assert_eq!(call.epoch, 9_007_199_254_740_993);
		assert!(call.active && call.silenced && !call.muted);
		assert_eq!(call.captured_ms, 301_000);
		assert!(call.headset && !call.speaking && !call.talking && call.error.is_none());
		assert_eq!((call.level, call.selection, call.revision), (0.5, 0, 0));
		let json =
			r#"{"capture_id":77,"captured_ms":150,"level":0.0,"paused":true,"silenced":false}"#;
		let recording: Recording = serde_json::from_str(json).unwrap();
		assert!(recording.paused && !recording.silenced);
		assert_eq!(recording.capture_id, 77);
		assert_eq!((recording.captured_ms, recording.level), (150, 0.0));
		assert!(serde_json::from_str::<Status>(json).is_err());
	}
}
