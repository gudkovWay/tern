//! The system's share sheet on Android (`Intent.createChooser` over
//! `ACTION_SEND`, or `ACTION_SEND_MULTIPLE` for several files): text and
//! URLs go as the shared text, files as `StencilShareProvider`'s URIs, which
//! lend the target picked those files read-only. The activity answers with
//! the target's package once the sheet closes (`nativeShared`); the native
//! loop delivers it as [`Event::ShareFinished`](crate::Event::ShareFinished).

use std::ffi::c_void;

use android_activity::{AndroidApp, AndroidAppWaker};
use jni::{
	EnvUnowned, JavaVM, NativeMethod,
	errors::ThrowRuntimeExAndDefault,
	jni_sig, jni_str,
	objects::{JClass, JObject, JString, JValue},
	sys::jstring,
};

use super::ime::on_ui_thread;
use crate::ShareData;

/// Java callbacks only enqueue the outcome; the native loop delivers it.
struct Bridge {
	finished: flume::Sender<Option<String>>,
	wake:     AndroidAppWaker,
}

static BRIDGE: super::Binding<Bridge> = super::Binding::new();

pub(super) fn detach() { BRIDGE.clear(); }

/// How the share sheets shown ended.
pub(super) struct Shares {
	receiver: flume::Receiver<Option<String>>,
}

impl Shares {
	/// Registers the native callback on the activity subclass the APK loads.
	pub fn new(activity: &AndroidApp) -> jni::errors::Result<Self> {
		let (finished, receiver) = flume::unbounded();
		// SAFETY: the activity owns the VM for the process's lifetime.
		let vm = unsafe { JavaVM::from_raw(activity.vm_as_ptr().cast()) };
		vm.attach_current_thread(|env| -> jni::errors::Result<()> {
			// SAFETY: the activity glue owns this global reference; this
			// borrow neither deletes it nor escapes the attachment.
			let object = unsafe { JObject::from_raw(env, activity.activity_as_ptr().cast()) };
			let class = env.get_object_class(&object)?;
			// SAFETY: these static StencilActivity methods have the declared
			// JNI argument and return types.
			unsafe {
				env.register_native_methods(class, &[
					NativeMethod::from_raw_parts(
						jni_str!("nativeShared"),
						jni_str!("(Ljava/lang/String;)V"),
						native_shared as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeShareType"),
						jni_str!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
						native_share_type as *mut c_void,
					),
				])?;
			}
			Ok(())
		})?;
		BRIDGE.bind(Bridge { finished, wake: activity.create_waker() });
		Ok(Self { receiver })
	}

	/// The next share sheet closed: the package of the target picked in it
	/// (`None`: canceled).
	#[expect(
		clippy::option_option,
		reason = "a queue of answers, each a package or a cancel: the outer `None` is an empty queue"
	)]
	pub fn next(&self) -> Option<Option<String>> {
		self.receiver.try_recv().ok()
	}
}

/// The text `data` shares: its text, then its URLs, a line each.
fn text(data: &ShareData) -> Option<String> {
	let lines: Vec<&str> = data
		.text
		.iter()
		.chain(&data.urls)
		.map(String::as_str)
		.collect();
	(!lines.is_empty()).then(|| lines.join("\n"))
}

/// Shows the share sheet for `data`; [`Shares::next`] answers it.
pub(super) fn share(activity: &AndroidApp, data: &ShareData) {
	let title = data.title.clone();
	let text = text(data);
	let files: Vec<String> = data
		.files
		.iter()
		.map(|path| path.to_string_lossy().into_owned())
		.collect();
	on_ui_thread(activity, "show the share sheet", move |env, activity| {
		let title: JObject<'_> = match &title {
			Some(title) => env.new_string(title)?.into(),
			None => JObject::null(),
		};
		let text: JObject<'_> = match &text {
			Some(text) => env.new_string(text)?.into(),
			None => JObject::null(),
		};
		let length = i32::try_from(files.len()).unwrap_or(i32::MAX);
		let paths = env.new_object_array(length, jni_str!("java/lang/String"), JObject::null())?;
		for (index, file) in files.iter().enumerate() {
			let file = env.new_string(file)?;
			paths.set_element(env, index, &file)?;
		}
		env.call_method(
			activity,
			jni_str!("share"),
			jni_sig!("(Ljava/lang/String;Ljava/lang/String;[Ljava/lang/String;)V"),
			&[JValue::Object(&title), JValue::Object(&text), JValue::Object(&paths)],
		)?;
		Ok(())
	});
}

/// The share target for two types reported by Android's URI provider.
extern "system" fn native_share_type<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	a: JString<'local>,
	b: JString<'local>,
) -> jstring {
	env.with_env(|env| -> jni::errors::Result<jstring> {
		let a = a.mutf8_chars(env)?;
		let b = b.mutf8_chars(env)?;
		let a = a.to_str();
		let b = b.to_str();
		let result = stencil_filetype::clipboard::share_type(&a, &b);
		Ok(env.new_string(result.as_ref())?.into_raw())
	})
	.resolve::<ThrowRuntimeExAndDefault>()
}

/// Called only by StencilActivity.nativeShared on the UI thread: a share
/// sheet closed, `target` the package picked in it (null: canceled).
/// `EnvUnowned` catches Rust panics before they could unwind through the JVM.
extern "system" fn native_shared<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	target: JString<'local>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let Some(bridge) = BRIDGE.get() else {
			return Ok(());
		};
		let target = if target.is_null() {
			None
		} else {
			Some(target.mutf8_chars(env)?.to_str().into_owned())
		};
		tracing::debug!(?target, "share sheet closed");
		if bridge.finished.send(target).is_ok() {
			bridge.wake.wake();
		}
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}
