//! Android's full-duplex 48 kHz voice call service, dictation indicator, and
//! RAM-only AyuGram/Telegram notification listener JNI bindings.

use std::{ffi::c_void, sync::OnceLock};

use jni::{
	Env, EnvUnowned, JavaVM, NativeMethod, jni_sig, jni_str,
	objects::{JByteArray, JClass, JObject, JString, JValue},
};
use stencil_platform::android;

pub(super) use super::g2::audio::{Recording, Status, TelegramNotice};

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

/// Ensures `nativeCarlyCallWake` is registered even before a call starts
/// (e.g. so incoming AyuGram notices wake the G2 bridge promptly).
pub fn register_wake(waker: stencil_thread::Wake) {
	if WAKE.get().is_some() {
		return;
	}
	let _ = with_activity(|env, activity| {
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
		Ok(())
	});
}

/// Requests a new call from the visible unlocked activity. The service reports
/// asynchronous capture or routing failures in `status`.
pub fn start(waker: stencil_thread::Wake) -> Result<(), String> {
	register_wake(waker);
	let reply = with_activity(|env, activity| {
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

/// Instant barge-in flush of Android's streaming `AudioTrack` playback buffer.
pub fn flush() {
	control("flush", 0, "");
}

pub fn quiet_notices(quiet: bool) {
	control("quiet", i32::from(quiet), "");
}

/// Immediately wipes the RAM-only AyuGram/Telegram notification ring.
pub fn clear_telegram() {
	control("clear_telegram", 0, "");
}

/// Tells `TelegramNoticeService` whether Even G2 lens mirroring is active.
pub fn telegram_active(on: bool) {
	control("telegram_active", i32::from(on), "");
}

/// Only explicit taps on the unlocked Android setup page call this.
pub fn open_even() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("openEven"), jni_sig!("()Z"), &[])?.z()
	})
	.unwrap_or(false)
}

/// Only the manifest version, never the bearer, frame or pairing code.
pub fn report_release(version: &str, rendered: u64) {
	let _ = with_activity(|env, activity| {
		let version = env.new_string(version)?;
		env.call_method(activity, jni_str!("reportEvenRelease"), jni_sig!("(Ljava/lang/String;J)V"), &[
			JValue::Object(&version), JValue::Long(rendered as i64),
		])?.v()
	});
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

/// Drains queued 48 kHz mono 20 ms PCM16LE capture frames (concatenated).
pub fn take_frames() -> Option<Vec<u8>> {
	with_activity(|env, activity| {
		let raw = env
			.call_method(activity, jni_str!("carlyCallTakeFrames"), jni_sig!("()[B"), &[])?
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

/// Writes decoded 48 kHz mono PCM16LE frames to Android's low-latency playback
/// buffer.
pub fn write_playback(pcm: &[u8]) {
	if pcm.is_empty() {
		return;
	}
	let result = with_activity(|env, activity| {
		let arr = env.byte_array_from_slice(pcm)?;
		env.call_method(
			activity,
			jni_str!("carlyCallWritePlayback"),
			jni_sig!("([B)V"),
			&[JValue::Object(&arr)],
		)?;
		Ok(())
	});
	if let Err(error) = result {
		tracing::warn!(%error, "Android call writePlayback failed");
	}
}

/// Reads the RAM-only AyuGram/Telegram notices (newest first).
pub fn telegram_notices() -> Vec<TelegramNotice> {
	let json = with_activity(|env, activity| {
		let raw = env
			.call_method(
				activity,
				jni_str!("g2TelegramNotices"),
				jni_sig!("()Ljava/lang/String;"),
				&[],
			)?
			.l()?;
		if raw.is_null() {
			return Ok(None);
		}
		Ok(Some(env.cast_local::<JString>(raw)?.to_string()))
	})
	.ok()
	.flatten();
	json
		.and_then(|text| serde_json::from_str::<Vec<TelegramNotice>>(&text).ok())
		.unwrap_or_default()
}

pub fn telegram_enabled() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("g2TelegramEnabled"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Monotonic change counter for the RAM-only AyuGram/Telegram notice ring.
pub fn telegram_epoch() -> u64 {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("g2TelegramEpoch"), jni_sig!("()J"), &[])?
			.j()
	})
	.map(|v| v.max(0) as u64)
	.unwrap_or(0)
}

pub fn open_telegram_settings() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("g2OpenTelegramSettings"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Sends a direct inline reply to a cached Android notification via `RemoteInput`.
pub fn reply_notice(id: &str, text: &str) -> bool {
	if id.is_empty() || text.trim().is_empty() {
		return false;
	}
	with_activity(|env, activity| {
		let id = env.new_string(id)?;
		let text = env.new_string(text)?;
		env.call_method(
			activity,
			jni_str!("g2ReplyNotice"),
			jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Z"),
			&[JValue::Object(&id), JValue::Object(&text)],
		)?
		.z()
	})
	.unwrap_or(false)
}

/// Copies a draft reply to Android clipboard and opens the target notification chat.
pub fn open_draft(id: &str, text: &str) -> bool {
	if text.trim().is_empty() {
		return false;
	}
	with_activity(|env, activity| {
		let id = env.new_string(id)?;
		let text = env.new_string(text)?;
		env.call_method(
			activity,
			jni_str!("g2OpenDraft"),
			jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Z"),
			&[JValue::Object(&id), JValue::Object(&text)],
		)?
		.z()
	})
	.unwrap_or(false)
}
