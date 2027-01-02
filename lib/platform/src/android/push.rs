//! Push notifications through Firebase Cloud Messaging.
//!
//! The Java side does the work (`StencilMessagingService`, in the APKs
//! `tools/android/build.sh` builds with a Firebase project). It asks
//! Firebase for the registration token, which comes back as
//! [`Event::PushToken`](crate::Event::PushToken) through one queue Java
//! fills and the native loop drains, as does every token Firebase replaces
//! it with while the app runs. An APK built without Firebase answers that
//! it has no push service.
//!
//! A pushed message reaches that service whether or not the app runs, often
//! in a process the system started for the message alone, with no activity
//! and no native library in it: nothing here runs then. The service ignores
//! a message whose id is not `<grant>.pane-<number>` for its grant, opens
//! the message with the key [`set_keys`] left in a private file
//! (`PushStore`, in the directory the system keeps out of backups), drops
//! one whose `seq` is not above the last it showed for the same grant and
//! id, and posts the text as a notification under the message's id (kind
//! `needs-you` to the urgent channel `needs-you`, the rest to `turns`), or
//! takes that notification away for the kind `clear`, which is sealed and
//! numbered like the rest. A message it cannot open shows and removes
//! nothing. A tap starts the activity, which reports the click
//! like one on a notification the app posted itself. A message of the kind
//! `activity` is the exception: its id must be `<grant>.activity`, it
//! carries a content state, and that becomes the grant's live update and
//! reaches no other notification (`live`). A token Firebase replaces while
//! no native code runs is not reported: the app asks again when it next
//! starts.

use std::ffi::c_void;

use android_activity::{AndroidApp, AndroidAppWaker};
use jni::{
	EnvUnowned, JavaVM, NativeMethod,
	errors::ThrowRuntimeExAndDefault,
	jni_sig, jni_str,
	objects::{JClass, JObject, JString, JValue},
};

use super::storage::with_activity;
use crate::{PushKey, PushService, PushToken};

/// The push service's answer: the registration token, or why there is none.
pub(super) type Answer = Result<PushToken, String>;

/// Java callbacks only enqueue answers; the native loop delivers them.
struct Bridge {
	answers: flume::Sender<Answer>,
	wake:    AndroidAppWaker,
}

static BRIDGE: super::Binding<Bridge> = super::Binding::new();

pub(super) fn detach() { BRIDGE.clear(); }

/// The push service's answers, in the order they came.
pub(super) struct Tokens {
	receiver: flume::Receiver<Answer>,
}

impl Tokens {
	/// Registers the native callback on the activity subclass loaded by the
	/// APK. Java calls it only once [`register`] asked.
	pub fn new(activity: &AndroidApp) -> jni::errors::Result<Self> {
		let (answers, receiver) = flume::unbounded();
		// SAFETY: the activity owns the VM for the process's lifetime.
		let vm = unsafe { JavaVM::from_raw(activity.vm_as_ptr().cast()) };
		vm.attach_current_thread(|env| -> jni::errors::Result<()> {
			// SAFETY: the activity glue owns this global reference; this
			// borrow neither deletes it nor escapes the attachment.
			let object = unsafe { JObject::from_raw(env, activity.activity_as_ptr().cast()) };
			let class = env.get_object_class(&object)?;
			// SAFETY: nativePushToken is a static method of that class, and
			// its Java signature exactly matches native_push_token's JNI
			// arguments and void return.
			unsafe {
				env.register_native_methods(class, &[NativeMethod::from_raw_parts(
					jni_str!("nativePushToken"),
					jni_str!("(Ljava/lang/String;Ljava/lang/String;)V"),
					native_push_token as *mut c_void,
				)])?;
			}
			Ok(())
		})?;
		BRIDGE.bind(Bridge { answers, wake: activity.create_waker() });
		Ok(Self { receiver })
	}

	/// The next answer.
	pub fn next(&self) -> Option<Answer> {
		self.receiver.try_recv().ok()
	}
}

/// Asks the push service for the registration token
/// (`StencilActivity.registerPush`): the answer, and every token that
/// replaces it, arrives through [`Tokens`].
pub(super) fn register() {
	let asked = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("registerPush"), jni_sig!("()V"), &[])?;
		Ok(())
	});
	if let Err(error) = asked {
		tracing::warn!(%error, "cannot ask for the push token");
		answer(Err(error));
	}
}

/// Replaces the keys the messaging service opens pushed notifications with
/// (`StencilActivity.setPushKeys`).
pub(super) fn set_keys(keys: &[PushKey]) {
	let stored = with_activity(|env, activity| {
		let length = i32::try_from(keys.len()).unwrap_or(i32::MAX);
		let grants = env.new_object_array(length, jni_str!("java/lang/String"), JObject::null())?;
		let hosts = env.new_object_array(length, jni_str!("java/lang/String"), JObject::null())?;
		// `PushStore.KEY_BYTES` each, in the grants' order.
		let mut flat = Vec::with_capacity(keys.len() * 32);
		for (index, key) in keys.iter().enumerate() {
			let grant = env.new_string(&key.grant)?;
			grants.set_element(env, index, &grant)?;
			let host = env.new_string(&key.host)?;
			hosts.set_element(env, index, &host)?;
			flat.extend_from_slice(&key.key);
		}
		let bytes = env.byte_array_from_slice(&flat)?;
		env.call_method(
			activity,
			jni_str!("setPushKeys"),
			jni_sig!("([Ljava/lang/String;[B[Ljava/lang/String;)Z"),
			&[JValue::Object(&grants), JValue::Object(&bytes), JValue::Object(&hosts)],
		)?
		.z()
	});
	match stored {
		Ok(true) => {},
		Ok(false) => tracing::warn!("the push keys were not stored"),
		Err(error) => tracing::warn!(%error, "cannot store the push keys"),
	}
}

/// Queues `answered` for the native loop and wakes it.
fn answer(answered: Answer) {
	let Some(bridge) = BRIDGE.get() else {
		return;
	};
	if bridge.answers.send(answered).is_ok() {
		bridge.wake.wake();
	}
}

/// Called only by StencilActivity.nativePushToken, on the UI thread or the
/// messaging service's: the registration `token`, or null and the `error`
/// that kept the push service from giving one. `EnvUnowned` catches Rust
/// panics before they could unwind through the JVM.
extern "system" fn native_push_token<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	token: JString<'local>,
	error: JString<'local>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let answered = if token.is_null() {
			Err(if error.is_null() {
				stencil_i18n::tr!("notification.android_push_missing_token").into_owned()
			} else {
				error.mutf8_chars(env)?.to_str().into_owned()
			})
		} else {
			let token = token.mutf8_chars(env)?.to_str().into_owned();
			Ok(PushToken { service: PushService::Fcm, token })
		};
		answer(answered);
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}
