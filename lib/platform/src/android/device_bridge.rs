//! Hardware biometric ECDSA P-256 signing and 16 kHz mono PCM16LE voice
//! recording on Android (`BiometricSigner` and `VoiceRecorder`).

use std::{
	collections::VecDeque,
	ffi::c_void,
	sync::{
		OnceLock,
		atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering},
	},
};

use android_activity::AndroidAppWaker;
use jni::{
	EnvUnowned, NativeMethod, jni_sig, jni_str,
	objects::{JByteArray, JClass, JObjectArray, JString, JValue},
};
use parking_lot::Mutex;
use stencil_hash::HashMap;

use super::storage::with_activity;

/// Action submitted by the floating Android overlay card over another app.
#[derive(Clone, Debug)]
pub struct OverlayAction {
	/// Monotonic request identifier assigned by the overlay service.
	pub req_id:      i64,
	/// Selected mode identifier (`assistant`, etc.).
	pub mode:        String,
	/// Prompt typed or dictated by the user.
	pub prompt:      String,
	/// Optional text or URL received via Android Share Intent.
	pub shared_text: String,
	/// Private cache file paths of images received via Android Share Intent.
	pub image_paths: Vec<String>,
}

/// Outcome of starting voice capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceStart {
	/// Microphone capture is active.
	Started,
	/// System microphone permission dialog was requested; user should retry after granting.
	PermissionRequested,
}

struct PendingBiometrics {
	pending: Mutex<HashMap<i64, flume::Sender<Result<String, String>>>>,
	waker:   AndroidAppWaker,
}

static BIOMETRIC_BRIDGE: OnceLock<PendingBiometrics> = OnceLock::new();
static NEXT_REQ_ID: AtomicI64 = AtomicI64::new(1);
/// `0` = not yet queried from Java, `1` = unlocked, `2` = locked.
static APP_LOCK_STATE: AtomicU8 = AtomicU8::new(0);
static APP_LOCK_CHANGED: AtomicBool = AtomicBool::new(false);
static OVERLAY_PENDING: AtomicBool = AtomicBool::new(false);
static OVERLAY_ACTIONS: Mutex<VecDeque<OverlayAction>> = Mutex::new(VecDeque::new());
static OVERLAY_VOICE: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());

fn ensure_registered() -> Result<&'static PendingBiometrics, String> {
	if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
		return Ok(bridge);
	}
	let app = super::activity().ok_or("no activity")?;
	with_activity(|env, activity| {
		let class = env.get_object_class(activity)?;
		// SAFETY: native callbacks are declared static on `StencilActivity`
		// with matching JNI signatures.
		unsafe {
			env.register_native_methods(class, &[
				NativeMethod::from_raw_parts(
					jni_str!("nativeBiometricSigned"),
					jni_str!("(JLjava/lang/String;Ljava/lang/String;)V"),
					native_biometric_signed as *mut c_void,
				),
				NativeMethod::from_raw_parts(
					jni_str!("nativeAppLockChanged"),
					jni_str!("(Z)V"),
					native_app_lock_changed as *mut c_void,
				),
				NativeMethod::from_raw_parts(
					jni_str!("nativeOverlayAction"),
					jni_str!("(JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;)V"),
					native_overlay_action as *mut c_void,
				),
				NativeMethod::from_raw_parts(
					jni_str!("nativeOverlayVoicePcm"),
					jni_str!("([B)V"),
					native_overlay_voice_pcm as *mut c_void,
				),
			])?;
		}
		Ok(())
	})?;
	Ok(BIOMETRIC_BRIDGE.get_or_init(|| PendingBiometrics {
		pending: Mutex::new(HashMap::default()),
		waker:   app.create_waker(),
	}))
}

extern "system" fn native_overlay_action<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	req_id: i64,
	mode: JString<'local>,
	prompt: JString<'local>,
	shared_text: JString<'local>,
	image_paths: JObjectArray<'local, JString<'local>>,
) {
	let parsed = env.with_env(|env| -> jni::errors::Result<OverlayAction> {
		let mode_s = if mode.is_null() { String::new() } else { mode.mutf8_chars(env)?.to_str().into_owned() };
		let prompt_s = if prompt.is_null() { String::new() } else { prompt.mutf8_chars(env)?.to_str().into_owned() };
		let shared_s = if shared_text.is_null() { String::new() } else { shared_text.mutf8_chars(env)?.to_str().into_owned() };
		let mut paths = Vec::new();
		if !image_paths.is_null() {
			let len = image_paths.len(env)?;
			for idx in 0..len {
				let elem = image_paths.get_element(env, idx)?;
				if !elem.is_null() {
					let s = elem.mutf8_chars(env)?.to_str().into_owned();
					if !s.is_empty() {
						paths.push(s);
					}
				}
			}
		}
		Ok(OverlayAction {
			req_id,
			mode: mode_s,
			prompt: prompt_s,
			shared_text: shared_s,
			image_paths: paths,
		})
	});
	if let jni::Outcome::Ok(action) = parsed.into_outcome() {
		OVERLAY_ACTIONS.lock().push_back(action);
		OVERLAY_PENDING.store(true, Ordering::Release);
		if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
			bridge.waker.wake();
		}
	}
}

extern "system" fn native_overlay_voice_pcm(
	mut env: EnvUnowned<'_>,
	_class: JClass<'_>,
	pcm: JByteArray<'_>,
) {
	let parsed = env.with_env(|env| -> jni::errors::Result<Vec<u8>> {
		if pcm.is_null() {
			return Ok(Vec::new());
		}
		env.convert_byte_array(pcm)
	});
	if let jni::Outcome::Ok(bytes) = parsed.into_outcome()
		&& !bytes.is_empty()
	{
		OVERLAY_VOICE.lock().push_back(bytes);
		OVERLAY_PENDING.store(true, Ordering::Release);
		if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
			bridge.waker.wake();
		}
	}
}

/// Returns whether any floating overlay action or voice buffer is waiting.
#[must_use]
pub(crate) fn peek_overlay_events() -> bool {
	OVERLAY_PENDING.load(Ordering::Acquire)
}

/// Drains pending actions submitted from the floating overlay card.
pub fn take_overlay_actions() -> Vec<OverlayAction> {
	let _ = ensure_registered();
	let mut q = OVERLAY_ACTIONS.lock();
	let out: Vec<_> = q.drain(..).collect();
	if OVERLAY_VOICE.lock().is_empty() {
		OVERLAY_PENDING.store(false, Ordering::Release);
	}
	out
}

/// Drains one pending PCM16LE voice recording from the floating overlay card.
pub fn take_overlay_voice_pcm() -> Option<Vec<u8>> {
	let _ = ensure_registered();
	let item = OVERLAY_VOICE.lock().pop_front();
	if OVERLAY_ACTIONS.lock().is_empty() && OVERLAY_VOICE.lock().is_empty() {
		OVERLAY_PENDING.store(false, Ordering::Release);
	}
	item
}

/// Returns whether Android `SYSTEM_ALERT_WINDOW` permission is granted.
#[must_use]
pub fn can_draw_overlays() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("canDrawOverlays"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Opens Android's "Display over other apps" permission settings screen.
pub fn request_overlay_permission() {
	let _ = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("requestOverlayPermission"), jni_sig!("()V"), &[])?;
		Ok(())
	});
}

/// Returns whether the floating assistant overlay dot is enabled.
#[must_use]
pub fn is_overlay_enabled() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("isOverlayEnabled"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Enables or disables the floating assistant overlay dot.
pub fn set_overlay_enabled(enabled: bool) {
	let _ = ensure_registered();
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("setOverlayEnabled"),
			jni_sig!("(Z)V"),
			&[JValue::Bool(enabled)],
		)?;
		Ok(())
	});
}

/// Configures the title and three mode pills displayed by the floating overlay card.
pub fn overlay_configure_labels(
	title: &str,
	modes: [(&str, &str, &str); 3],
) {
	let _ = ensure_registered();
	let _ = with_activity(|env, activity| {
		let j_title = env.new_string(title)?;
		let j_id0 = env.new_string(modes[0].0)?;
		let j_l0 = env.new_string(modes[0].1)?;
		let j_a0 = env.new_string(modes[0].2)?;
		let j_id1 = env.new_string(modes[1].0)?;
		let j_l1 = env.new_string(modes[1].1)?;
		let j_a1 = env.new_string(modes[1].2)?;
		let j_id2 = env.new_string(modes[2].0)?;
		let j_l2 = env.new_string(modes[2].1)?;
		let j_a2 = env.new_string(modes[2].2)?;
		env.call_method(
			activity,
			jni_str!("overlayConfigureLabels"),
			jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
			&[
				JValue::Object(&j_title),
				JValue::Object(&j_id0),
				JValue::Object(&j_l0),
				JValue::Object(&j_a0),
				JValue::Object(&j_id1),
				JValue::Object(&j_l1),
				JValue::Object(&j_a1),
				JValue::Object(&j_id2),
				JValue::Object(&j_l2),
				JValue::Object(&j_a2),
			],
		)?;
		Ok(())
	});
}

/// Pushes live status/reply text and indicator badges to the floating overlay.
pub fn overlay_update_status(status: &str, reply: &str, busy: bool, unread: bool) {
	let _ = with_activity(|env, activity| {
		let j_st = env.new_string(status)?;
		let j_rep = env.new_string(reply)?;
		env.call_method(
			activity,
			jni_str!("overlayUpdateStatus"),
			jni_sig!("(Ljava/lang/String;Ljava/lang/String;ZZ)V"),
			&[
				JValue::Object(&j_st),
				JValue::Object(&j_rep),
				JValue::Bool(busy),
				JValue::Bool(unread),
			],
		)?;
		Ok(())
	});
}

/// Delivers transcribed speech draft (or error) into the floating overlay's input box.
pub fn overlay_deliver_voice_draft(text: &str, error: &str) {
	let _ = with_activity(|env, activity| {
		let j_text = env.new_string(text)?;
		let j_err = env.new_string(error)?;
		env.call_method(
			activity,
			jni_str!("overlayDeliverVoiceDraft"),
			jni_sig!("(Ljava/lang/String;Ljava/lang/String;)V"),
			&[JValue::Object(&j_text), JValue::Object(&j_err)],
		)?;
		Ok(())
	});
}

extern "system" fn native_app_lock_changed(
	_env: EnvUnowned<'_>,
	_class: JClass<'_>,
	locked: bool,
) {
	APP_LOCK_STATE.store(if locked { 2 } else { 1 }, Ordering::Release);
	APP_LOCK_CHANGED.store(true, Ordering::Release);
	if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
		bridge.waker.wake();
	}
}

/// Returns whether the Android biometric app lock gate is currently active.
#[must_use]
pub fn is_app_locked() -> bool {
	let _ = ensure_registered();
	let state = APP_LOCK_STATE.load(Ordering::Acquire);
	if state != 0 {
		return state == 2;
	}
	let locked = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("isAppLocked"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false);
	APP_LOCK_STATE.store(if locked { 2 } else { 1 }, Ordering::Release);
	locked
}

/// Returns whether an unhandled lock/unlock transition is waiting for the app.
#[must_use]
pub(crate) fn peek_app_lock_changed() -> bool {
	APP_LOCK_CHANGED.load(Ordering::Acquire)
}

/// Returns `Some(locked)` once after a lock/unlock transition reported by
/// `StencilActivity`, or `None` if no transition occurred since the last poll.
#[must_use]
pub fn take_app_lock_changed() -> Option<bool> {
	let _ = ensure_registered();
	if APP_LOCK_CHANGED.swap(false, Ordering::AcqRel) {
		Some(APP_LOCK_STATE.load(Ordering::Acquire) == 2)
	} else {
		None
	}
}

/// Returns whether biometric app lock on startup and screen-off is enabled.
#[must_use]
pub fn is_app_lock_enabled() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("isAppLockEnabled"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Persists whether biometric app lock on startup and screen-off is enabled.
pub fn set_app_lock_enabled(enabled: bool) {
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("setAppLockEnabled"),
			jni_sig!("(Z)V"),
			&[JValue::Bool(enabled)],
		)?;
		Ok(())
	});
}

/// Immediately engages the biometric app lock screen.
pub fn lock_app_now() {
	let _ = ensure_registered();
	let _ = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("lockAppNow"), jni_sig!("()V"), &[])?;
		Ok(())
	});
}

extern "system" fn native_biometric_signed(
	mut env: EnvUnowned<'_>,
	_class: JClass<'_>,
	req_id: i64,
	sig_b64: JString<'_>,
	error: JString<'_>,
) {
	let outcome = env.with_env(|_env| -> jni::errors::Result<Result<String, String>> {
		if !error.is_null() {
			return Ok(Err(error.to_string()));
		}
		if sig_b64.is_null() {
			return Ok(Err(String::from("empty_signature")));
		}
		Ok(Ok(sig_b64.to_string()))
	});
	let result = match outcome.into_outcome() {
		jni::Outcome::Ok(res) => res,
		jni::Outcome::Err(e) => Err(format!("jni_error: {e}")),
		jni::Outcome::Panic(_) => Err(String::from("jni_panic")),
	};
	if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
		if let Some(tx) = bridge.pending.lock().remove(&req_id) {
			let _ = tx.send(result);
		}
		bridge.waker.wake();
	}
}

/// Ensures the hardware-backed ECDSA P-256 biometric key exists in Android
/// Keystore and returns its X.509 SPKI DER public key in standard Base64.
///
/// # Errors
/// Returns an error if the activity is unavailable or Keystore fails.
pub fn ensure_biometric_public_key() -> Result<String, String> {
	with_activity(|env, activity| {
		let raw = env
			.call_method(
				activity,
				jni_str!("ensureBiometricPublicKey"),
				jni_sig!("()Ljava/lang/String;"),
				&[],
			)?
			.l()?;
		if raw.is_null() {
			return Ok(String::new());
		}
		let jstr = env.cast_local::<JString>(raw)?;
		Ok(jstr.to_string())
	})
	.and_then(|s| {
		if let Some(err) = s.strip_prefix("error:") {
			Err(err.trim().to_owned())
		} else if s.is_empty() {
			Err(String::from("empty public key"))
		} else {
			Ok(s)
		}
	})
}

/// Prompts the user with system `BiometricPrompt` to sign `canonical_payload`
/// using the hardware-backed ECDSA P-256 key (`SHA256withECDSA`, ASN.1 DER
/// Base64).
///
/// # Errors
/// Returns an error if the activity or JNI bridge is unavailable.
pub fn sign_biometric(
	title: &str,
	subtitle: &str,
	canonical_payload: &str,
) -> Result<flume::Receiver<Result<String, String>>, String> {
	let bridge = ensure_registered()?;
	let req_id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
	let (tx, rx) = flume::bounded(1);
	bridge.pending.lock().insert(req_id, tx);

	let call = with_activity(|env, activity| {
		let j_title = env.new_string(title)?;
		let j_sub = env.new_string(subtitle)?;
		let j_payload = env.new_string(canonical_payload)?;
		env.call_method(
			activity,
			jni_str!("signBiometric"),
			jni_sig!("(JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
			&[
				JValue::Long(req_id),
				JValue::Object(&j_title),
				JValue::Object(&j_sub),
				JValue::Object(&j_payload),
			],
		)?;
		Ok(())
	});
	if let Err(err) = call {
		bridge.pending.lock().remove(&req_id);
		return Err(err);
	}
	Ok(rx)
}

/// Starts recording 16 kHz mono signed PCM16LE audio from the microphone.
///
/// # Errors
/// Returns an error if audio capture fails to initialize.
pub fn voice_start() -> Result<VoiceStart, String> {
	let status = with_activity(|env, activity| {
		let raw = env
			.call_method(
				activity,
				jni_str!("voiceStart"),
				jni_sig!("()Ljava/lang/String;"),
				&[],
			)?
			.l()?;
		if raw.is_null() {
			return Ok(String::from("error: null response"));
		}
		let jstr = env.cast_local::<JString>(raw)?;
		Ok(jstr.to_string())
	})?;
	match status.as_str() {
		"ok" => Ok(VoiceStart::Started),
		"permission_requested" => Ok(VoiceStart::PermissionRequested),
		other => Err(other.strip_prefix("error:").unwrap_or(other).trim().to_owned()),
	}
}

/// Stops active microphone recording and returns the raw 16 kHz mono PCM16LE
/// audio bytes.
///
/// # Errors
/// Returns an error if the activity or JNI call fails.
pub fn voice_stop() -> Result<Vec<u8>, String> {
	with_activity(|env, activity| {
		let raw = env
			.call_method(activity, jni_str!("voiceStop"), jni_sig!("()[B"), &[])?
			.l()?;
		if raw.is_null() {
			return Ok(Vec::new());
		}
		let arr = env.cast_local::<JByteArray>(raw)?;
		env.convert_byte_array(&arr)
	})
}

/// Cancels active microphone recording and discards captured bytes.
pub fn voice_cancel() {
	let _ = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("voiceCancel"), jni_sig!("()V"), &[])?;
		Ok(())
	});
}

/// Pauses active microphone recording (keeps the session open).
pub fn voice_pause() {
	let _ = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("voicePause"), jni_sig!("()V"), &[])?;
		Ok(())
	});
}

/// Resumes paused microphone recording.
pub fn voice_resume() {
	let _ = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("voiceResume"), jni_sig!("()V"), &[])?;
		Ok(())
	});
}

/// Returns whether voice recording is currently active.
pub fn voice_is_recording() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("voiceIsRecording"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Returns the live normalized microphone RMS level in `[0.0, 1.0]`.
pub fn voice_rms() -> f32 {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("voiceRms"), jni_sig!("()F"), &[])?
			.f()
	})
	.unwrap_or(0.0)
}
