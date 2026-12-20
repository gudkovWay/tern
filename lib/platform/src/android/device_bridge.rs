//! Hardware biometric ECDSA P-256 signing and 16 kHz mono PCM16LE voice
//! recording on Android (`BiometricSigner` and `VoiceRecorder`).

use std::{
	ffi::c_void,
	sync::{
		OnceLock,
		atomic::{AtomicI64, Ordering},
	},
};

use android_activity::AndroidAppWaker;
use jni::{
	EnvUnowned, NativeMethod, jni_sig, jni_str,
	objects::{JByteArray, JClass, JString, JValue},
};
use parking_lot::Mutex;
use stencil_hash::HashMap;

use super::storage::with_activity;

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

fn ensure_registered() -> Result<&'static PendingBiometrics, String> {
	if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
		return Ok(bridge);
	}
	let app = super::activity().ok_or("no activity")?;
	with_activity(|env, activity| {
		let class = env.get_object_class(activity)?;
		// SAFETY: `nativeBiometricSigned` is declared static on `StencilActivity`
		// with matching JNI signature `(JLjava/lang/String;Ljava/lang/String;)V`.
		unsafe {
			env.register_native_methods(class, &[NativeMethod::from_raw_parts(
				jni_str!("nativeBiometricSigned"),
				jni_str!("(JLjava/lang/String;Ljava/lang/String;)V"),
				native_biometric_signed as *mut c_void,
			)])?;
		}
		Ok(())
	})?;
	Ok(BIOMETRIC_BRIDGE.get_or_init(|| PendingBiometrics {
		pending: Mutex::new(HashMap::default()),
		waker:   app.create_waker(),
	}))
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
