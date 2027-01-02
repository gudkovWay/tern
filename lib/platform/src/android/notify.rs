//! System notifications through `NotificationManager`.
//!
//! The activity's Java side builds and posts them (`StencilNotifications`):
//! each is tagged with its id, so a later one with the same id replaces it,
//! and goes to the channel it names (created when new) or to a default one
//! named after the app. Its status bar icon is the app's drawable
//! `ic_notification`, else the app's own icon. Android 13 asks the user
//! before the first one shows: what is posted while that dialog is open
//! waits for the answer, and posting fails once the app's notifications are
//! off.
//!
//! A tap on a notification brings the activity forward; when the system had
//! ended the process, the launch intent carries the id and the click is
//! delivered once the app is attached. A button's broadcast reaches
//! `NotificationReceiver` and leaves the activity where it is. Both arrive
//! as [`Event::NotificationClicked`](crate::Event::NotificationClicked),
//! through one queue Java fills and the native loop drains. A button
//! pressed after the system ended the process starts no native code: the
//! press is dropped and the notification stays in the shade.
//!
//! The answer buttons of a host's live update (`live`) start the activity
//! instead, as a tap does, and arrive through the same queue as
//! [`Event::LiveActivityAnswer`](crate::Event::LiveActivityAnswer), also
//! when the system had ended the process.
//!
//! What a remote host pushes is posted through the same Java class by the
//! messaging service (`push`), under the pushed id and without buttons,
//! also in a process the system started only for the message: no activity
//! is there to ask for the permission, so it shows only once the user
//! allowed notifications, and nothing native runs until a tap starts the
//! activity, which reports the click as above. An existing channel keeps
//! the name the app gave it; one the service creates gets that name when
//! the app first posts to it.

use std::ffi::c_void;

use android_activity::{AndroidApp, AndroidAppWaker};
use jni::{
	Env, EnvUnowned, JavaVM, NativeMethod,
	errors::ThrowRuntimeExAndDefault,
	jni_sig, jni_str,
	objects::{JBooleanArray, JClass, JObject, JString, JValue},
};

use super::{ime::on_ui_thread, storage::with_activity};
use crate::{Event, HostError, Notification};

/// A click as Java reports it.
pub(super) enum Click {
	/// A tap on the notification `id`, or a press of its button `action`.
	Notification { id: String, action: Option<String> },
	/// A press of the button `answer` on the live update of the grant
	/// `id`, for its approval `ask`.
	Answer { id: String, ask: String, answer: String },
}

impl Click {
	/// The event that tells the app of it.
	pub fn event(self) -> Event {
		match self {
			Self::Notification { id, action } => Event::NotificationClicked { id, action },
			Self::Answer { id, ask, answer } => Event::LiveActivityAnswer { id, ask, answer },
		}
	}
}

/// Java callbacks only enqueue clicks; the native loop delivers them.
struct Bridge {
	clicks: flume::Sender<Click>,
	wake:   AndroidAppWaker,
}

static BRIDGE: super::Binding<Bridge> = super::Binding::new();

pub(super) fn detach() { BRIDGE.clear(); }

/// The clicks on the app's notifications, in the order they happened.
pub(super) struct Clicks {
	receiver: flume::Receiver<Click>,
}

impl Clicks {
	/// Registers the native callbacks on the activity subclass loaded by
	/// the APK and tells it so: the tap or answer that launched the
	/// activity waits in Java until then.
	pub fn new(activity: &AndroidApp) -> jni::errors::Result<Self> {
		let (clicks, receiver) = flume::unbounded();
		// SAFETY: the activity owns the VM for the process's lifetime.
		let vm = unsafe { JavaVM::from_raw(activity.vm_as_ptr().cast()) };
		vm.attach_current_thread(|env| -> jni::errors::Result<()> {
			// SAFETY: the activity glue owns this global reference; this
			// borrow neither deletes it nor escapes the attachment.
			let object = unsafe { JObject::from_raw(env, activity.activity_as_ptr().cast()) };
			let class = env.get_object_class(&object)?;
			// SAFETY: all methods are static on this class, and each Java
			// signature matches its native function's arguments and result.
			unsafe {
				env.register_native_methods(class, &[
					NativeMethod::from_raw_parts(
						jni_str!("nativeNotificationClicked"),
						jni_str!("(Ljava/lang/String;Ljava/lang/String;)V"),
						native_notification_clicked as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeLiveUpdateAnswer"),
						jni_str!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"),
						native_live_update_answer as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeLiveText"),
						jni_str!("(Ljava/lang/String;J)Ljava/lang/String;"),
						super::live::native_live_text as *mut c_void,
					),
				])?;
			}
			Ok(())
		})?;
		BRIDGE.bind(Bridge { clicks, wake: activity.create_waker() });
		on_ui_thread(activity, "take Android's notification clicks", |env, activity| {
			env.call_method(activity, jni_str!("notificationClicksReady"), jni_sig!("()V"), &[])?;
			Ok(())
		});
		Ok(Self { receiver })
	}

	/// The next click.
	pub fn next(&self) -> Option<Click> {
		self.receiver.try_recv().ok()
	}
}

/// Posts `notification`, replacing the one with its id
/// (`StencilActivity.postNotification`); it shows now, or once the user
/// allows notifications in the dialog this opened.
pub(super) fn post(notification: &Notification) -> Result<(), HostError> {
	let accepted = with_activity(|env, activity| {
		let offset = |at: usize| i32::try_from(at).unwrap_or(i32::MAX);
		let id = env.new_string(&notification.id)?;
		let title = env.new_string(&notification.title)?;
		let subtitle = optional(env, notification.subtitle.as_deref())?;
		let body = env.new_string(&notification.body)?;
		let count = notification.actions.len();
		let length = offset(count);
		let ids = env.new_object_array(length, jni_str!("java/lang/String"), JObject::null())?;
		let labels = env.new_object_array(length, jni_str!("java/lang/String"), JObject::null())?;
		let unlock = JBooleanArray::new(env, count)?;
		for (index, action) in notification.actions.iter().enumerate() {
			let id = env.new_string(&action.id)?;
			ids.set_element(env, index, &id)?;
			let label = env.new_string(&action.label)?;
			labels.set_element(env, index, &label)?;
			unlock.set_region(env, offset(index), &[action.unlock])?;
		}
		let channel = notification.channel.as_ref();
		let channel_id = optional(env, channel.map(|channel| channel.id.as_str()))?;
		let channel_name = optional(env, channel.map(|channel| channel.name.as_str()))?;
		env.call_method(
			activity,
			jni_str!("postNotification"),
			jni_sig!(
				"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;[Ljava/lang/\
				 String;[Ljava/lang/String;[ZZLjava/lang/String;Ljava/lang/String;Z)Z"
			),
			&[
				JValue::Object(&id),
				JValue::Object(&title),
				JValue::Object(&subtitle),
				JValue::Object(&body),
				JValue::Object(&ids),
				JValue::Object(&labels),
				JValue::Object(&unlock),
				JValue::Bool(notification.silent),
				JValue::Object(&channel_id),
				JValue::Object(&channel_name),
				JValue::Bool(channel.is_some_and(|channel| channel.urgent)),
			],
		)?
		.z()
	});
	match accepted {
		Ok(true) => Ok(()),
		Ok(false) => {
			Err(HostError::Failed(stencil_i18n::tr!("notification.android_blocked").into_owned()))
		},
		Err(error) => Err(HostError::Failed(error)),
	}
}

/// `text` as a Java string, `null` for none.
pub(super) fn optional<'local>(
	env: &mut Env<'local>,
	text: Option<&str>,
) -> jni::errors::Result<JObject<'local>> {
	Ok(match text {
		Some(text) => env.new_string(text)?.into(),
		None => JObject::null(),
	})
}

/// Takes the notification `id` out of the shade, or out of those waiting
/// for the permission answer (`StencilActivity.removeNotification`).
pub(super) fn remove(id: &str) {
	let removed = with_activity(|env, activity| {
		let id = env.new_string(id)?;
		env.call_method(
			activity,
			jni_str!("removeNotification"),
			jni_sig!("(Ljava/lang/String;)V"),
			&[JValue::Object(&id)],
		)?;
		Ok(())
	});
	if let Err(error) = removed {
		tracing::warn!(%error, "cannot remove the notification");
	}
}

/// Asks the user to allow notifications unless that is answered
/// (`StencilActivity.requestNotificationPermission`).
pub(super) fn request_permission() {
	let asked = with_activity(|env, activity| {
		env.call_method(activity, jni_str!("requestNotificationPermission"), jni_sig!("()V"), &[])?;
		Ok(())
	});
	if let Err(error) = asked {
		tracing::warn!(%error, "cannot ask for the notification permission");
	}
}

/// Called only by StencilActivity.nativeNotificationClicked on its UI
/// thread: a tap on notification `id` (`action` null) or a press of its
/// button `action`. `EnvUnowned` catches Rust panics before they could unwind
/// through the JVM.
extern "system" fn native_notification_clicked<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	id: JString<'local>,
	action: JString<'local>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let Some(bridge) = BRIDGE.get() else {
			return Ok(());
		};
		let id = id.mutf8_chars(env)?.to_str().into_owned();
		let action = if action.is_null() {
			None
		} else {
			Some(action.mutf8_chars(env)?.to_str().into_owned())
		};
		if bridge
			.clicks
			.send(Click::Notification { id, action })
			.is_ok()
		{
			bridge.wake.wake();
		}
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}

/// Called only by StencilActivity.nativeLiveUpdateAnswer on its UI thread:
/// a press of the button `answer` on the live update of `grant`, for its
/// approval `ask`. `EnvUnowned` catches Rust panics before they could unwind
/// through the JVM.
extern "system" fn native_live_update_answer<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	grant: JString<'local>,
	ask: JString<'local>,
	answer: JString<'local>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let Some(bridge) = BRIDGE.get() else {
			return Ok(());
		};
		let id = grant.mutf8_chars(env)?.to_str().into_owned();
		let ask = ask.mutf8_chars(env)?.to_str().into_owned();
		let answer = answer.mutf8_chars(env)?.to_str().into_owned();
		if bridge
			.clicks
			.send(Click::Answer { id, ask, answer })
			.is_ok()
		{
			bridge.wake.wake();
		}
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}
