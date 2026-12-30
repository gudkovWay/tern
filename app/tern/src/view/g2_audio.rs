//! Android's foreground call and the separate dictation activity indicator.

use std::{ffi::c_void, sync::OnceLock};

use jni::{
	Env, EnvUnowned, JavaVM, NativeMethod, jni_sig, jni_str,
	objects::{JByteArray, JClass, JObject, JString, JValue},
};
use serde::Deserialize;
use stencil_platform::android;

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

fn with_activity<T>(
	f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> jni::errors::Result<T>,
) -> Result<T, String> {
	let app = android::activity().ok_or("Нет Android Activity")?;
	// SAFETY: AndroidApp owns a process-lifetime VM and a global activity
	// reference.
	let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
	vm.attach_current_thread(|env| {
		// SAFETY: the glue's global reference is borrowed only during this call.
		let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
		f(env, &activity)
	})
	.map_err(|error: jni::errors::Error| error.to_string())
}

// A raw AndroidAppWaker alone only interrupts poll_events. Wake the
// service bus as well so an occluded window drains call work without vsync.
static WAKE: OnceLock<stencil_thread::Wake> = OnceLock::new();

extern "system" fn wake(_env: EnvUnowned<'_>, _class: JClass<'_>) {
	if let Some(wake) = WAKE.get() {
		wake.wake();
	}
}

/// Requests a new call from the visible unlocked activity. The service reports
/// asynchronous capture or routing failures in `status`.
pub fn start(waker: stencil_thread::Wake) -> Result<(), String> {
	let reply = with_activity(|env, activity| {
		if WAKE.get().is_none() {
			let class = env.get_object_class(activity)?;
			// SAFETY: StencilActivity.nativeCarlyCallWake is static void, no args.
			unsafe {
				env.register_native_methods(class, &[NativeMethod::from_raw_parts(
					jni_str!("nativeCarlyCallWake"),
					jni_str!("()V"),
					wake as *mut c_void,
				)])?;
			}
			let _ = WAKE.set(waker);
		}
		let raw = env
			.call_method(activity, jni_str!("carlyCallStart"), jni_sig!("()Ljava/lang/String;"), &[])?
			.l()?;
		Ok(env.cast_local::<JString>(raw)?.to_string())
	})?;
	if reply == "ok" { Ok(()) } else { Err(reply) }
}

fn control(action: &str, value: i32, text: &str) {
	let result = with_activity(|env, activity| {
		let action = env.new_string(action)?;
		let text = env.new_string(text)?;
		env.call_method(
			activity,
			jni_str!("carlyCallControl"),
			jni_sig!("(Ljava/lang/String;ILjava/lang/String;)V"),
			&[JValue::Object(&action), JValue::Int(value), JValue::Object(&text)],
		)?;
		Ok(())
	});
	if let Err(error) = result {
		tracing::warn!(%action, %error, "Android call control failed");
	}
}

pub fn end() {
	control("end", 0, "");
}

pub fn mute(on: bool) {
	control("mute", i32::from(on), "");
}

pub fn speak(text: &str) {
	control("speak", 0, text);
}

pub fn silence() {
	control("silence", 0, "");
}

pub fn volume(delta: i32) {
	control("volume", delta, "");
}

pub fn cue() {
	control("cue", 0, "");
}

pub fn selection(revision: u64) {
	control("selection", 0, &revision.to_string());
}

pub fn quiet_notices(quiet: bool) {
	control("quiet", i32::from(quiet), "");
}

pub fn headset_available() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("carlyHeadsetAvailable"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

fn snapshot<T: serde::de::DeserializeOwned>(dictation: bool) -> Result<Option<T>, String> {
	let json = with_activity(|env, activity| {
		let method = if dictation {
			jni_str!("carlyRecordingStatus")
		} else {
			jni_str!("carlyCallStatus")
		};
		let raw = env
			.call_method(activity, method, jni_sig!("()Ljava/lang/String;"), &[])?
			.l()?;
		if raw.is_null() {
			return Ok(None);
		}
		Ok(Some(env.cast_local::<JString>(raw)?.to_string()))
	})?;
	json
		.map(|text| serde_json::from_str(&text).map_err(|e| e.to_string()))
		.transpose()
}

pub fn status() -> Status {
	match snapshot::<Status>(false) {
		Ok(value) => value.unwrap_or_default(),
		Err(error) => Status { error: Some(error), ..Status::default() },
	}
}

pub fn recording() -> Option<Recording> {
	snapshot(true).ok().flatten()
}

/// Consumes one completed 16 kHz mono signed PCM16LE utterance, oldest first.
pub fn take_pcm() -> Option<Vec<u8>> {
	with_activity(|env, activity| {
		let raw = env
			.call_method(activity, jni_str!("carlyCallTakePcm"), jni_sig!("()[B"), &[])?
			.l()?;
		if raw.is_null() {
			return Ok(None);
		}
		let arr = env.cast_local::<JByteArray>(raw)?;
		env.convert_byte_array(&arr).map(Some)
	})
	.ok()
	.flatten()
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
		let json =
			r#"{"capture_id":77,"captured_ms":150,"level":0.0,"paused":true,"silenced":false}"#;
		let recording: Recording = serde_json::from_str(json).unwrap();
		assert!(recording.paused && !recording.silenced);
		assert_eq!(recording.capture_id, 77);
		assert!(serde_json::from_str::<Status>(json).is_err());
	}
}
