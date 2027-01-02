//! Hardware biometric ECDSA P-256 signing and 16 kHz mono PCM16LE voice
//! recording on Android (`BiometricSigner` and `VoiceRecorder`).

use std::{
	collections::VecDeque,
	ffi::c_void,
	sync::{
		Arc,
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
pub use crate::android_bridge::{VoiceCallStartError, parse_voice_call_start};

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

/// Inline prompt-enhance request submitted from the floating overlay composer.
#[derive(Clone, Debug)]
pub struct OverlayEnhanceReq {
	/// Monotonic request identifier for stale-response fencing.
	pub req_id:         i64,
	/// Raw user draft to enhance.
	pub text:           String,
	/// Rewrite styling mode (`ru_chat` or `code_prompt`).
	pub mode:           String,
	/// Concise recent screen/share summary for enhancer context.
	pub recent_summary: String,
}

/// One-tap desktop handoff request submitted from the overlay or Quick Share.
#[derive(Clone, Debug)]
pub struct OverlayHandoffReq {
	/// Monotonic request identifier.
	pub req_id: i64,
	/// Handoff kind (`open_and_analyze`, `recall`, `note`, `url`).
	pub kind:   String,
	/// Short display title.
	pub title:  String,
	/// Body text or snippet.
	pub text:   String,
	/// Optional URL extracted from shared content.
	pub url:    String,
	/// Optional prompt instruction.
	pub prompt: String,
}

/// One binary attachment delivered in memory from the encrypted Android outbox.
#[derive(Clone, Debug)]
pub struct OverlayAttachment {
	/// Sanitized display filename.
	pub name:  String,
	/// MIME content type (`image/png`, `image/jpeg`, etc.).
	pub mime:  String,
	/// Raw attachment bytes (<= 8 MiB).
	pub bytes: Vec<u8>,
}

/// Encrypted outbox handoff / multimodal desktop-route item delivered over JNI.
#[derive(Clone, Debug)]
pub struct OverlayOutboxReq {
	/// Monotonic request identifier.
	pub req_id:          i64,
	/// UUID idempotency key for server-side deduplication and outbox ACK shredding.
	pub idempotency_key: String,
	/// Handoff kind (`open_and_analyze`, `agent_spawn`, `recall`, etc.).
	pub kind:            String,
	/// Short display title.
	pub title:           String,
	/// Body text or shared snippet.
	pub text:            String,
	/// Optional extracted URL.
	pub url:             String,
	/// Optional prompt instruction.
	pub prompt:          String,
	/// Target placement (`auto`, `pane`, `new_tab`, `split`).
	pub target_mode:     String,
	/// Target open pane id (`0` if none).
	pub target_pane_id:  u64,
	/// Target working directory (`""` if auto).
	pub target_cwd:      String,
	/// Requested agent kind (`agy`, `omp`).
	pub agent:           String,
	/// Whether to submit automatically after staging.
	pub auto_submit:     bool,
	/// Up to 4 decrypted binary image attachments.
	pub attachments:     Vec<OverlayAttachment>,
}

/// On-demand 60s recall fetch request from the overlay (zero idle polling).
#[derive(Clone, Copy, Debug)]
pub struct OverlayRecallReq {
	/// Monotonic request identifier.
	pub req_id: i64,
}

/// Outcome of starting voice capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceStart {
	/// Microphone capture is active.
	Started,
	/// System microphone permission dialog was requested; user should retry after granting.
	PermissionRequested,
}

/// Outcome of requesting foreground-service-backed background dictation capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DictationStart {
	/// Foreground service was dispatched; authoritative `Started` / `Failed` event follows.
	Starting,
	/// System microphone permission dialog was requested; user should retry after granting.
	PermissionRequested,
}

/// Event emitted by `VoiceCaptureService` over JNI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DictationEventKind {
	/// Microphone FGS started and `AudioRecord` is actively capturing.
	Started,
	/// Capture paused (from app UI, floating mascot pill, or notification).
	Paused,
	/// Capture resumed.
	Resumed,
	/// Capture finished; `pcm` contains 16 kHz mono signed PCM16LE bytes.
	Finished,
	/// Capture cancelled (user cancel, app lock, or `ACTION_SCREEN_OFF`).
	Cancelled,
	/// Capture failed to start or encountered a read error (`message` describes why).
	Failed,
}

/// One queued dictation event from `VoiceCaptureService`.
#[derive(Clone, Debug)]
pub struct DictationEvent {
	/// Monotonic capture session ID assigned by `phone_voice.rs`.
	pub capture_id: u64,
	/// Transition kind.
	pub kind:       DictationEventKind,
	/// Optional diagnostic or marker string (`"limit"`, error reason, etc.).
	pub message:    String,
	/// Captured 16 kHz mono PCM16LE bytes (non-empty only on `Finished`).
	pub pcm:        Vec<u8>,
}

/// Post-recording delivery status pushed back to `VoiceCaptureService`'s corner pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum DictationStatus {
	/// Dismiss any post-recording status pill and stop the service.
	Clear        = 0,
	/// GigaAM STT request is in flight in the background.
	Transcribing = 1,
	/// Transcript was inserted directly into the target chat draft.
	Delivered    = 2,
	/// Transcript is ready and queued to insert upon returning to Tern.
	Queued       = 3,
	/// STT request failed; pill shows brief error before dismissing.
	Error        = 4,
}

struct PendingBiometrics {
	pending: Mutex<HashMap<i64, flume::Sender<Result<String, String>>>>,
	waker:   AndroidAppWaker,
}

static BIOMETRIC_BRIDGE: super::Binding<PendingBiometrics> = super::Binding::new();
static NEXT_REQ_ID: AtomicI64 = AtomicI64::new(1);
/// `0` = not yet queried from Java, `1` = unlocked, `2` = locked.
static APP_LOCK_STATE: AtomicU8 = AtomicU8::new(0);
static APP_LOCK_CHANGED: AtomicBool = AtomicBool::new(false);
static OVERLAY_PENDING: AtomicBool = AtomicBool::new(false);
static OVERLAY_ACTIONS: Mutex<VecDeque<OverlayAction>> = Mutex::new(VecDeque::new());
static OVERLAY_VOICE: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
static OVERLAY_ENHANCE: Mutex<VecDeque<OverlayEnhanceReq>> = Mutex::new(VecDeque::new());
static OVERLAY_HANDOFF: Mutex<VecDeque<OverlayHandoffReq>> = Mutex::new(VecDeque::new());
static OVERLAY_OUTBOX: Mutex<VecDeque<OverlayOutboxReq>> = Mutex::new(VecDeque::new());
static OVERLAY_RECALL: Mutex<VecDeque<OverlayRecallReq>> = Mutex::new(VecDeque::new());
static DICTATION_PENDING: AtomicBool = AtomicBool::new(false);
static DICTATION_EVENTS: Mutex<VecDeque<DictationEvent>> = Mutex::new(VecDeque::new());

pub(super) fn detach() {
	BIOMETRIC_BRIDGE.clear();
	APP_LOCK_STATE.store(0, Ordering::Release);
	APP_LOCK_CHANGED.store(false, Ordering::Release);
	DICTATION_EVENTS.lock().clear();
	DICTATION_PENDING.store(false, Ordering::Release);
}

fn ensure_registered() -> Result<Arc<PendingBiometrics>, String> {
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
				NativeMethod::from_raw_parts(
					jni_str!("nativeOverlayEnhance"),
					jni_str!("(JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
					native_overlay_enhance as *mut c_void,
				),
				NativeMethod::from_raw_parts(
					jni_str!("nativeOverlayHandoff"),
					jni_str!("(JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
					native_overlay_handoff as *mut c_void,
				),
				NativeMethod::from_raw_parts(
					jni_str!("nativeOverlayOutboxItem"),
					jni_str!("(JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;JLjava/lang/String;Ljava/lang/String;Z[Ljava/lang/String;[Ljava/lang/String;[[B)V"),
					native_overlay_outbox_item as *mut c_void,
				),
				NativeMethod::from_raw_parts(
					jni_str!("nativeOverlayRecallFetch"),
					jni_str!("(J)V"),
					native_overlay_recall_fetch as *mut c_void,
				),
				NativeMethod::from_raw_parts(
					jni_str!("nativeDictationEvent"),
					jni_str!("(JILjava/lang/String;[B)V"),
					native_dictation_event as *mut c_void,
				),
			])?;
		}
		Ok(())
	})?;
	let mut current = BIOMETRIC_BRIDGE.0.lock().unwrap();
	Ok(Arc::clone(current.get_or_insert_with(|| Arc::new(PendingBiometrics {
		pending: Mutex::new(HashMap::default()),
		waker: app.create_waker(),
	}))))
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

extern "system" fn native_overlay_enhance<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	req_id: i64,
	text: JString<'local>,
	mode: JString<'local>,
	recent_summary: JString<'local>,
) {
	let parsed = env.with_env(|env| -> jni::errors::Result<OverlayEnhanceReq> {
		let text_s = if text.is_null() {
			String::new()
		} else {
			text.mutf8_chars(env)?.to_str().into_owned()
		};
		let mode_s = if mode.is_null() {
			String::new()
		} else {
			mode.mutf8_chars(env)?.to_str().into_owned()
		};
		let summary_s = if recent_summary.is_null() {
			String::new()
		} else {
			recent_summary.mutf8_chars(env)?.to_str().into_owned()
		};
		Ok(OverlayEnhanceReq {
			req_id,
			text: text_s,
			mode: mode_s,
			recent_summary: summary_s,
		})
	});
	if let jni::Outcome::Ok(req) = parsed.into_outcome() {
		OVERLAY_ENHANCE.lock().push_back(req);
		OVERLAY_PENDING.store(true, Ordering::Release);
		if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
			bridge.waker.wake();
		}
	}
}

extern "system" fn native_overlay_handoff<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	req_id: i64,
	kind: JString<'local>,
	title: JString<'local>,
	text: JString<'local>,
	url: JString<'local>,
	prompt: JString<'local>,
) {
	let parsed = env.with_env(|env| -> jni::errors::Result<OverlayHandoffReq> {
		let read = |env: &mut jni::Env<'_>, s: &JString<'_>| -> jni::errors::Result<String> {
			if s.is_null() {
				Ok(String::new())
			} else {
				Ok(s.mutf8_chars(env)?.to_str().into_owned())
			}
		};
		Ok(OverlayHandoffReq {
			req_id,
			kind: read(env, &kind)?,
			title: read(env, &title)?,
			text: read(env, &text)?,
			url: read(env, &url)?,
			prompt: read(env, &prompt)?,
		})
	});
	if let jni::Outcome::Ok(req) = parsed.into_outcome() {
		OVERLAY_HANDOFF.lock().push_back(req);
		OVERLAY_PENDING.store(true, Ordering::Release);
		if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
			bridge.waker.wake();
		}
	}
}

extern "system" fn native_overlay_outbox_item<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	req_id: i64,
	idempotency_key: JString<'local>,
	kind: JString<'local>,
	title: JString<'local>,
	text: JString<'local>,
	url: JString<'local>,
	prompt: JString<'local>,
	target_mode: JString<'local>,
	target_pane_id: i64,
	target_cwd: JString<'local>,
	agent: JString<'local>,
	auto_submit: bool,
	att_names: JObjectArray<'local, JString<'local>>,
	att_mimes: JObjectArray<'local, JString<'local>>,
	att_bytes: JObjectArray<'local, JByteArray<'local>>,
) {
	let parsed = env.with_env(|env| -> jni::errors::Result<OverlayOutboxReq> {
		let read = |env: &mut jni::Env<'_>, s: &JString<'_>| -> jni::errors::Result<String> {
			if s.is_null() {
				Ok(String::new())
			} else {
				Ok(s.mutf8_chars(env)?.to_str().into_owned())
			}
		};
		let mut attachments = Vec::new();
		if !att_bytes.is_null() {
			let len = att_bytes.len(env)?.min(4);
			for idx in 0..len {
				let raw_arr = att_bytes.get_element(env, idx)?;
				if raw_arr.is_null() {
					continue;
				}
				let bytes = env.convert_byte_array(raw_arr)?;
				if bytes.is_empty() {
					continue;
				}
				let name = if !att_names.is_null() && idx < att_names.len(env)? {
					let elem = att_names.get_element(env, idx)?;
					if elem.is_null() {
						format!("image_{idx}.png")
					} else {
						elem.mutf8_chars(env)?.to_str().into_owned()
					}
				} else {
					format!("image_{idx}.png")
				};
				let mime = if !att_mimes.is_null() && idx < att_mimes.len(env)? {
					let elem = att_mimes.get_element(env, idx)?;
					if elem.is_null() {
						String::from("image/png")
					} else {
						elem.mutf8_chars(env)?.to_str().into_owned()
					}
				} else {
					String::from("image/png")
				};
				attachments.push(OverlayAttachment { name, mime, bytes });
			}
		}
		Ok(OverlayOutboxReq {
			req_id,
			idempotency_key: read(env, &idempotency_key)?,
			kind: read(env, &kind)?,
			title: read(env, &title)?,
			text: read(env, &text)?,
			url: read(env, &url)?,
			prompt: read(env, &prompt)?,
			target_mode: read(env, &target_mode)?,
			target_pane_id: target_pane_id.max(0).cast_unsigned(),
			target_cwd: read(env, &target_cwd)?,
			agent: read(env, &agent)?,
			auto_submit,
			attachments,
		})
	});
	if let jni::Outcome::Ok(req) = parsed.into_outcome() {
		OVERLAY_OUTBOX.lock().push_back(req);
		OVERLAY_PENDING.store(true, Ordering::Release);
		if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
			bridge.waker.wake();
		}
	}
}

extern "system" fn native_overlay_recall_fetch(
	_env: EnvUnowned<'_>,
	_class: JClass<'_>,
	req_id: i64,
) {
	OVERLAY_RECALL.lock().push_back(OverlayRecallReq { req_id });
	OVERLAY_PENDING.store(true, Ordering::Release);
	if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
		bridge.waker.wake();
	}
}

fn update_overlay_pending_flag() {
	let any = !OVERLAY_ACTIONS.lock().is_empty()
		|| !OVERLAY_VOICE.lock().is_empty()
		|| !OVERLAY_ENHANCE.lock().is_empty()
		|| !OVERLAY_HANDOFF.lock().is_empty()
		|| !OVERLAY_OUTBOX.lock().is_empty()
		|| !OVERLAY_RECALL.lock().is_empty();
	OVERLAY_PENDING.store(any, Ordering::Release);
}

/// Returns whether any floating overlay action or voice buffer is waiting.
#[must_use]
pub(crate) fn peek_overlay_events() -> bool {
	OVERLAY_PENDING.load(Ordering::Acquire)
}

extern "system" fn native_dictation_event<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	capture_id: i64,
	kind: i32,
	message: JString<'local>,
	pcm: JByteArray<'local>,
) {
	let parsed = env.with_env(|env| -> jni::errors::Result<Option<DictationEvent>> {
		let ev_kind = match kind {
			1 => DictationEventKind::Started,
			2 => DictationEventKind::Paused,
			3 => DictationEventKind::Resumed,
			4 => DictationEventKind::Finished,
			5 => DictationEventKind::Cancelled,
			6 => DictationEventKind::Failed,
			_ => return Ok(None),
		};
		let msg = if message.is_null() {
			String::new()
		} else {
			message.mutf8_chars(env)?.to_str().into_owned()
		};
		let bytes = if pcm.is_null() {
			Vec::new()
		} else {
			env.convert_byte_array(pcm)?
		};
		Ok(Some(DictationEvent {
			capture_id: capture_id.cast_unsigned(),
			kind:       ev_kind,
			message:    msg,
			pcm:        bytes,
		}))
	});
	if let jni::Outcome::Ok(Some(ev)) = parsed.into_outcome() {
		DICTATION_EVENTS.lock().push_back(ev);
		DICTATION_PENDING.store(true, Ordering::Release);
		if let Some(bridge) = BIOMETRIC_BRIDGE.get() {
			bridge.waker.wake();
		}
	}
}

/// Returns whether any background dictation event from `VoiceCaptureService` is waiting.
#[must_use]
pub(crate) fn peek_dictation_events() -> bool {
	DICTATION_PENDING.load(Ordering::Acquire)
}

/// Drains pending background dictation events from `VoiceCaptureService`.
pub fn take_dictation_events() -> Vec<DictationEvent> {
	let _ = ensure_registered();
	let mut q = DICTATION_EVENTS.lock();
	let out: Vec<_> = q.drain(..).collect();
	DICTATION_PENDING.store(false, Ordering::Release);
	out
}

/// Starts temporary microphone FGS dictation for `capture_id`.
///
/// # Errors
/// Returns an error if capture cannot start (locked, busy, or FGS error).
pub fn dictation_start(capture_id: u64, target_label: &str) -> Result<DictationStart, String> {
	let _ = ensure_registered();
	let status = with_activity(|env, activity| {
		let j_label = env.new_string(target_label)?;
		let raw = env
			.call_method(
				activity,
				jni_str!("dictationStart"),
				jni_sig!("(JLjava/lang/String;)Ljava/lang/String;"),
				&[JValue::Long(capture_id.cast_signed()), JValue::Object(&j_label)],
			)?
			.l()?;
		if raw.is_null() {
			return Ok(String::from("error: null response"));
		}
		let jstr = env.cast_local::<JString>(raw)?;
		Ok(jstr.to_string())
	})?;
	match status.as_str() {
		"starting" | "ok" => Ok(DictationStart::Starting),
		"permission_requested" => Ok(DictationStart::PermissionRequested),
		other => Err(other.strip_prefix("error:").unwrap_or(other).trim().to_owned()),
	}
}

/// Pauses active FGS dictation for `capture_id`.
pub fn dictation_pause(capture_id: u64) {
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("dictationPause"),
			jni_sig!("(J)V"),
			&[JValue::Long(capture_id.cast_signed())],
		)?;
		Ok(())
	});
}

/// Resumes paused FGS dictation for `capture_id`.
pub fn dictation_resume(capture_id: u64) {
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("dictationResume"),
			jni_sig!("(J)V"),
			&[JValue::Long(capture_id.cast_signed())],
		)?;
		Ok(())
	});
}

/// Finishes active FGS dictation for `capture_id` (emits `DictationEventKind::Finished`).
pub fn dictation_finish(capture_id: u64) {
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("dictationFinish"),
			jni_sig!("(J)V"),
			&[JValue::Long(capture_id.cast_signed())],
		)?;
		Ok(())
	});
}

/// Cancels active FGS dictation for `capture_id` and tears down FGS + corner pill.
pub fn dictation_cancel(capture_id: u64) {
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("dictationCancel"),
			jni_sig!("(J)V"),
			&[JValue::Long(capture_id.cast_signed())],
		)?;
		Ok(())
	});
}

/// Updates the post-recording delivery status displayed by the floating mascot pill.
pub fn dictation_update_status(capture_id: u64, status: DictationStatus, message: &str) {
	let _ = with_activity(|env, activity| {
		let j_msg = env.new_string(message)?;
		env.call_method(
			activity,
			jni_str!("dictationUpdateStatus"),
			jni_sig!("(JILjava/lang/String;)V"),
			&[
				JValue::Long(capture_id.cast_signed()),
				JValue::Int(status as i32),
				JValue::Object(&j_msg),
			],
		)?;
		Ok(())
	});
}

/// Returns the sample-accurate elapsed capture duration in milliseconds.
#[must_use]
pub fn dictation_elapsed_ms() -> u64 {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("dictationElapsedMs"), jni_sig!("()J"), &[])?
			.j()
	})
	.map_or(0, |ms| ms.max(0).cast_unsigned())
}

/// Returns whether the active dictation capture is currently paused.
#[must_use]
pub fn dictation_is_paused() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("dictationIsPaused"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Drains pending actions submitted from the floating overlay card.
pub fn take_overlay_actions() -> Vec<OverlayAction> {
	let _ = ensure_registered();
	let out: Vec<_> = OVERLAY_ACTIONS.lock().drain(..).collect();
	update_overlay_pending_flag();
	out
}

/// Drains one pending PCM16LE voice recording from the floating overlay card.
pub fn take_overlay_voice_pcm() -> Option<Vec<u8>> {
	let _ = ensure_registered();
	let item = OVERLAY_VOICE.lock().pop_front();
	update_overlay_pending_flag();
	item
}

/// Drains pending inline enhance requests submitted from the overlay composer.
pub fn take_overlay_enhance_reqs() -> Vec<OverlayEnhanceReq> {
	let _ = ensure_registered();
	let out: Vec<_> = OVERLAY_ENHANCE.lock().drain(..).collect();
	update_overlay_pending_flag();
	out
}

/// Drains pending desktop handoff requests submitted from the overlay or share target.
pub fn take_overlay_handoff_reqs() -> Vec<OverlayHandoffReq> {
	let _ = ensure_registered();
	let out: Vec<_> = OVERLAY_HANDOFF.lock().drain(..).collect();
	update_overlay_pending_flag();
	out
}

/// Drains pending encrypted outbox delivery requests submitted over JNI.
pub fn take_overlay_outbox_reqs() -> Vec<OverlayOutboxReq> {
	let _ = ensure_registered();
	let out: Vec<_> = OVERLAY_OUTBOX.lock().drain(..).collect();
	update_overlay_pending_flag();
	out
}

/// Drains pending on-demand recall fetch requests from the overlay.
pub fn take_overlay_recall_reqs() -> Vec<OverlayRecallReq> {
	let _ = ensure_registered();
	let out: Vec<_> = OVERLAY_RECALL.lock().drain(..).collect();
	update_overlay_pending_flag();
	out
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

/// Delivers inline prompt-enhance text (or error) back to the floating overlay.
pub fn overlay_deliver_enhance_result(req_id: i64, text: &str, error: &str) {
	let _ = with_activity(|env, activity| {
		let j_text = env.new_string(text)?;
		let j_err = env.new_string(error)?;
		env.call_method(
			activity,
			jni_str!("overlayDeliverEnhanceResult"),
			jni_sig!("(JLjava/lang/String;Ljava/lang/String;)V"),
			&[
				JValue::Long(req_id),
				JValue::Object(&j_text),
				JValue::Object(&j_err),
			],
		)?;
		Ok(())
	});
}

/// Delivers desktop handoff result back to the floating overlay or Quick Share.
pub fn overlay_deliver_handoff_result(req_id: i64, ok: bool, message: &str) {
	let _ = with_activity(|env, activity| {
		let j_msg = env.new_string(message)?;
		env.call_method(
			activity,
			jni_str!("overlayDeliverHandoffResult"),
			jni_sig!("(JZLjava/lang/String;)V"),
			&[
				JValue::Long(req_id),
				JValue::Bool(ok),
				JValue::Object(&j_msg),
			],
		)?;
		Ok(())
	});
}

/// Delivers encrypted outbox send outcome back to Android so `OutboxStore`
/// shreds the ciphertext on ACK or schedules a network-constrained retry.
pub fn overlay_deliver_outbox_result(
	req_id: i64,
	idempotency_key: &str,
	ok: bool,
	message: &str,
) {
	let _ = with_activity(|env, activity| {
		let j_key = env.new_string(idempotency_key)?;
		let j_msg = env.new_string(message)?;
		env.call_method(
			activity,
			jni_str!("overlayDeliverOutboxResult"),
			jni_sig!("(JLjava/lang/String;ZLjava/lang/String;)V"),
			&[
				JValue::Long(req_id),
				JValue::Object(&j_key),
				JValue::Bool(ok),
				JValue::Object(&j_msg),
			],
		)?;
		Ok(())
	});
}

/// Syncs live desktop open tabs (with busy/idle flags) and quick dirs to the overlay.
pub fn overlay_update_targets(targets_json: &str) {
	let _ = ensure_registered();
	let _ = with_activity(|env, activity| {
		let j_json = env.new_string(targets_json)?;
		env.call_method(
			activity,
			jni_str!("overlayUpdateTargets"),
			jni_sig!("(Ljava/lang/String;)V"),
			&[JValue::Object(&j_json)],
		)?;
		Ok(())
	});
}

/// Notifies Android's encrypted `OutboxStore` that the QUIC host link reconnected.
pub fn outbox_notify_quic_reconnected() {
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("outboxNotifyQuicReconnected"),
			jni_sig!("()V"),
			&[],
		)?;
		Ok(())
	});
}

/// Delivers serialized JSON entries (or error) for the mobile recall card.
pub fn overlay_deliver_recall_entries(req_id: i64, entries_json: &str, error: &str) {
	let _ = with_activity(|env, activity| {
		let j_json = env.new_string(entries_json)?;
		let j_err = env.new_string(error)?;
		env.call_method(
			activity,
			jni_str!("overlayDeliverRecallEntries"),
			jni_sig!("(JLjava/lang/String;Ljava/lang/String;)V"),
			&[
				JValue::Long(req_id),
				JValue::Object(&j_json),
				JValue::Object(&j_err),
			],
		)?;
		Ok(())
	});
}

/// Highlights a normalized screen rectangle `[0..1]` with a click-through spotlight frame.
pub fn overlay_show_spotlight(x: f32, y: f32, w: f32, h: f32, caption: &str) {
	let _ = with_activity(|env, activity| {
		let j_cap = env.new_string(caption)?;
		env.call_method(
			activity,
			jni_str!("overlayShowSpotlight"),
			jni_sig!("(FFFFLjava/lang/String;)V"),
			&[
				JValue::Float(x),
				JValue::Float(y),
				JValue::Float(w),
				JValue::Float(h),
				JValue::Object(&j_cap),
			],
		)?;
		Ok(())
	});
}

/// Immediately dismisses any active click-through spotlight frame.
pub fn overlay_clear_spotlight() {
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("overlayClearSpotlight"),
			jni_sig!("()V"),
			&[],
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

/// Starts a full-duplex voice call and parses the structured diagnostic code.
///
/// # Errors
/// Returns a [`VoiceCallStartError`] describing why the call could not start.
pub fn voice_call_start() -> Result<(), VoiceCallStartError> {
	let raw = with_activity(|env, activity| {
		let obj = env
			.call_method(
				activity,
				jni_str!("carlyCallStart"),
				jni_sig!("()Ljava/lang/String;"),
				&[],
			)?
			.l()?;
		if obj.is_null() {
			return Ok(String::from("audio_unavailable"));
		}
		Ok(env.cast_local::<JString>(obj)?.to_string())
	})
	.map_err(VoiceCallStartError::AudioUnavailable)?;
	parse_voice_call_start(&raw)
}

/// Explicitly toggles speakerphone override during an active voice call.
pub fn voice_call_set_speaker_override(allow: bool) {
	let _ = with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("setCallSpeakerOverride"),
			jni_sig!("(Z)V"),
			&[JValue::Bool(allow)],
		)?;
		Ok(())
	});
}

/// Returns whether private audio playback is ready for the active voice call.
#[must_use]
pub fn voice_call_private_audio_ready() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("isCallPrivateAudioReady"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Returns whether a personal headset dropped during the current voice call.
#[must_use]
pub fn voice_call_headset_dropped() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("isCallHeadsetDropped"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Returns whether a personal headset or headphones output (Bluetooth
/// A2DP/SCO/BLE headset, wired headset/headphones, or USB headset) is
/// currently connected on Android, independent of whether a voice call is
/// active.
#[must_use]
pub fn has_personal_headset() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("hasPersonalHeadset"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Returns whether Android Notification Policy (DND bypass) access is granted.
#[must_use]
pub fn dnd_policy_granted() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("dndPolicyGranted"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Returns whether all priority notification channels have `IMPORTANCE_HIGH`
/// and `canBypassDnd() == true`.
#[must_use]
pub fn channels_bypass_dnd_ready() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("channelsBypassDndReady"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Returns whether the Android `NotificationListenerService` is enabled.
#[must_use]
pub fn notification_listener_enabled() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("listenerEnabled"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Atomically stores the HTTPS widget relay configuration (`0600`) in app-private storage.
#[must_use]
pub fn save_widget_relay_config(url: &str, token: &str) -> bool {
	with_activity(|env, activity| {
		let j_url = env.new_string(url)?;
		let j_token = env.new_string(token)?;
		env.call_method(
			activity,
			jni_str!("saveWidgetRelayConfig"),
			jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Z"),
			&[JValue::Object(&j_url), JValue::Object(&j_token)],
		)?
		.z()
	})
	.unwrap_or(false)
}

/// Deletes the provisioned widget relay configuration from app-private storage.
#[must_use]
pub fn clear_widget_relay_config() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("clearWidgetRelayConfig"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Returns whether a valid widget relay configuration is currently provisioned.
#[must_use]
pub fn has_widget_relay_config() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("hasWidgetRelayConfig"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Triggers an immediate widget relay snapshot push.
pub fn push_widget_relay_now() {
	let _ = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("pushWidgetRelayNow"), jni_sig!("()V"), &[])?;
		Ok(())
	});
}

/// Opens the bundled offline G2 replay document in the current activity.
pub fn open_g2_replay(html: &str) -> bool {
	with_activity(|env, activity| {
		let html = env.new_string(html)?;
		env.call_method(activity, jni_str!("openG2Replay"), jni_sig!("(Ljava/lang/String;)Z"), &[JValue::Object(&html)])?.z()
	}).unwrap_or(false)
}

/// Passes a receipt to the viewer and consumes at most one explicit user edit.
pub fn poll_g2_replay(status: &str) -> String {
	with_activity(|env, activity| {
		let status = env.new_string(status)?;
		let value = env.call_method(activity, jni_str!("pollG2Replay"),
			jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"), &[JValue::Object(&status)])?.l()?;
		Ok(env.cast_local::<JString>(value)?.to_string())
	}).unwrap_or_else(|_| String::from("closed"))
}

/// Returns the structured Android / HyperOS health-check JSON snapshot.
#[must_use]
pub fn android_health_json() -> String {
	with_activity(|env, activity| {
		let raw = env
			.call_method(
				activity,
				jni_str!("androidHealthJson"),
				jni_sig!("()Ljava/lang/String;"),
				&[],
			)?
			.l()?;
		if raw.is_null() {
			return Ok(String::from("{}"));
		}
		Ok(env.cast_local::<JString>(raw)?.to_string())
	})
	.unwrap_or_else(|_| String::from("{}"))
}

/// Opens the OEM / HyperOS autostart settings screen (or app details fallback).
#[must_use]
pub fn open_autostart_settings() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("openAutostartSettings"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Opens Android's Notification Listener settings screen.
#[must_use]
pub fn open_notification_listener_settings() -> bool {
	with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("openNotificationListenerSettings"),
			jni_sig!("()Z"),
			&[],
		)?
		.z()
	})
	.unwrap_or(false)
}

/// Opens Android's Notification Policy (DND override) settings screen.
#[must_use]
pub fn open_dnd_policy_settings() -> bool {
	with_activity(|env, activity| {
		env.call_method(activity, jni_str!("openDndPolicySettings"), jni_sig!("()Z"), &[])?
			.z()
	})
	.unwrap_or(false)
}

/// Opens Android's Battery Optimization settings screen.
#[must_use]
pub fn open_battery_optimization_settings() -> bool {
	with_activity(|env, activity| {
		env.call_method(
			activity,
			jni_str!("openBatteryOptimizationSettings"),
			jni_sig!("()Z"),
			&[],
		)?
		.z()
	})
	.unwrap_or(false)
}

/// Captures structured non-secret contextual metadata JSON from the floating overlay.
#[must_use]
pub fn overlay_capture_context_json() -> String {
	with_activity(|env, activity| {
		let raw = env
			.call_method(
				activity,
				jni_str!("overlayCaptureContextJson"),
				jni_sig!("()Ljava/lang/String;"),
				&[],
			)?
			.l()?;
		if raw.is_null() {
			return Ok(String::from("{}"));
		}
		Ok(env.cast_local::<JString>(raw)?.to_string())
	})
	.unwrap_or_else(|_| String::from("{}"))
}
