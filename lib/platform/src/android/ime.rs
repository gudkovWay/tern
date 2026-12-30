//! The Java input connection's edits, delivered on the native event loop,
//! the focused field it mirrors, and the window insets the activity pushes
//! for input handling. Keyboard commits and its explicit keys share one
//! queue: Enter must not overtake the text the keyboard just committed.

use std::{
	cell::{Cell, RefCell},
	ffi::c_void,
	path::PathBuf,
	sync::{
		OnceLock,
		atomic::{AtomicBool, AtomicI32, Ordering},
	},
};

use android_activity::{
	AndroidApp, AndroidAppWaker,
	input::{Keycode, MetaState},
};
use jni::{
	Env, EnvUnowned, JavaVM, NativeMethod,
	errors::ThrowRuntimeExAndDefault,
	jni_sig, jni_str,
	objects::{JByteArray, JClass, JObject, JObjectArray, JString, JValue},
	sys::{jboolean, jint, jlong},
};

use super::{field::FieldSync, input::VirtualKey};
use crate::{EditCommand, Event, TextField, input::utf16_to_byte};

/// The most Backspace or Delete presses one [`Edit::Delete`] side replays.
const MAX_DELETE: usize = 64;

/// The generation of the activity's edit menu picks: they belong to no
/// input connection.
const MENU: i64 = -1;

/// One editing operation, in the keyboard's order.
pub(super) enum Edit {
	/// Committed text, not synthetic key presses; one line ending in a line
	/// break is that line, then the keyboard's Return, delivered as Enter.
	/// Empty text over a field's selection deletes it.
	Text(String),
	/// Composition and its UTF-8 selection.
	Preedit { text: String, cursor: (usize, usize) },
	/// Backspace (`before`) and Delete (`after`) presses for a deletion
	/// reaching past the input connection's composing buffer, as keys since
	/// terminals need them. The connection converts the input method's
	/// UTF-16 units or code points into characters over the text it
	/// committed itself, and counts one press per unit beyond that. Each side
	/// is clamped to [`MAX_DELETE`], since an input method may ask for any
	/// count up to `Integer.MAX_VALUE`.
	Delete { before: usize, after: usize },
	/// An input connection's context-menu action, or the edit menu's.
	Command(EditCommand),
	/// An explicit IME key (Backspace, Enter, arrows, or a shortcut).
	Key(VirtualKey),
	/// The connection mirroring a field moved its selection to UTF-16
	/// `anchor..focus` of the field it last got, before the text or
	/// composition that replaces it.
	Select { anchor: usize, focus: usize },
	/// Rich content (an image) committed by the input method
	/// (`InputConnection.commitContent`), with its sniffed MIME type and raw
	/// bytes.
	Content { mime: String, bytes: Vec<u8> },
}

/// An operation from one particular input connection.
struct Pending {
	generation: i64,
	/// The connection's number for it (0: an edit menu pick).
	seq:        i64,
	edit:       Edit,
}

/// Java callbacks can only enqueue work; they never enter the native UI.
/// Arrivals ride the same bridge on their own queue: they belong to no input
/// connection.
struct Bridge {
	sender:   flume::Sender<Pending>,
	arrivals: flume::Sender<Event>,
	wake:     AndroidAppWaker,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();

/// The software keyboard is visible, as the activity last pushed it.
static KEYBOARD_VISIBLE: AtomicBool = AtomicBool::new(false);

/// The activity heard the system run short of memory
/// (`onTrimMemory`) since the native loop last looked ([`Ime::memory_short`]).
static MEMORY_SHORT: AtomicBool = AtomicBool::new(false);

/// The system Back gesture's left and right insets in device pixels, as the
/// activity last pushed them (zero with button navigation).
static BACK_INSETS: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];

/// System bar and hardware rounded-corner insets in device pixels:
/// `[status_top, nav_bottom, corner_top, corner_bottom]`.
static SYSTEM_INSETS: [AtomicI32; 4] =
	[AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];

/// Actual software keyboard visibility, not a stale show request after the
/// system hid it.
pub(super) fn keyboard_visible() -> bool {
	KEYBOARD_VISIBLE.load(Ordering::Relaxed)
}

/// The system Back gesture's `[left, right]` insets in device pixels.
pub(super) fn back_insets() -> [i32; 2] {
	BACK_INSETS
		.each_ref()
		.map(|inset| inset.load(Ordering::Relaxed))
}

/// `[status_top, nav_bottom, corner_top, corner_bottom]` in device pixels.
pub(super) fn system_insets() -> [i32; 4] {
	SYSTEM_INSETS
		.each_ref()
		.map(|inset| inset.load(Ordering::Relaxed))
}

/// Runs `f` with the activity on its Java UI thread, after what was queued
/// there before, in its own local reference frame; a failure (a Java
/// exception it caught included) is logged as `what`, the action it could
/// not do.
pub(super) fn on_ui_thread(
	activity: &AndroidApp,
	what: &'static str,
	f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> jni::errors::Result<()> + Send + 'static,
) {
	let app = activity.clone();
	activity.run_on_java_main_thread(Box::new(move || {
		// SAFETY: the activity's VM lives for the process.
		let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
		let result = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
			// SAFETY: the activity glue owns the global reference; only a
			// borrow is used for this call.
			let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
			f(env, &activity)
		});
		if let Err(error) = result {
			tracing::error!(%error, "cannot {what}");
		}
	}));
}

/// The native side of the activity's text input connection.
pub(super) struct Ime {
	receiver:      flume::Receiver<Pending>,
	/// Intents and page callbacks from the activity, in delivery order.
	arrivals:      flume::Receiver<Event>,
	generation:    Cell<i64>,
	/// The focused input's element id while text input is on.
	input:         Cell<Option<u64>>,
	shown:         Cell<bool>,
	/// The keyboard types each key at once in an input whose app owns its
	/// text ([`Ime::set_raw`]).
	raw:           Cell<bool>,
	/// Password and digit keypad hints ([`Ime::set_keyboard_hints`]).
	hints:         Cell<(bool, bool)>,
	/// A new connection is due: `raw` or `hints` changed, or the app
	/// ended the composition itself ([`Ime::restart`]).
	restart:       Cell<bool>,
	/// Whether the native document currently displays a composition.
	pub composing: Cell<bool>,
	/// The focused field and the last edit handled, as Java mirrors them.
	field:         RefCell<FieldSync>,
}

impl Ime {
	/// Registers the native callbacks on the activity subclass loaded by the
	/// APK.
	pub fn new(activity: &AndroidApp) -> jni::errors::Result<Self> {
		let (sender, receiver) = flume::unbounded();
		let (arrival_sender, arrivals) = flume::unbounded();
		// SAFETY: the activity owns the VM for the process's lifetime.
		let vm = unsafe { JavaVM::from_raw(activity.vm_as_ptr().cast()) };
		vm.attach_current_thread(|env| -> jni::errors::Result<()> {
			// SAFETY: the activity glue owns this global reference; this
			// borrow neither deletes it nor escapes the attachment.
			let object = unsafe { JObject::from_raw(env, activity.activity_as_ptr().cast()) };
			let class = env.get_object_class(&object)?;
			// SAFETY: these StencilActivity callbacks are static. Their Java
			// signatures match the JNI arguments and void returns below.
			unsafe {
				env.register_native_methods(class, &[
					NativeMethod::from_raw_parts(
						jni_str!("nativeEdit"),
						jni_str!("(JJILjava/lang/String;II)V"),
						native_edit as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeCommitContent"),
						jni_str!("(JLjava/lang/String;[B)V"),
						native_commit_content as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeInsets"),
						jni_str!("(ZIIIIII)V"),
						native_insets as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeOpenUrl"),
						jni_str!("(Ljava/lang/String;)V"),
						native_open_url as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeReceived"),
						jni_str!("([Ljava/lang/String;)V"),
						native_received as *mut c_void,
					),
					NativeMethod::from_raw_parts(
						jni_str!("nativeMemoryShort"),
						jni_str!("()V"),
						native_memory_short as *mut c_void,
					),
					#[cfg(feature = "webview")]
					NativeMethod::from_raw_parts(
						jni_str!("nativeWebEvent"),
						jni_str!("(JIILjava/lang/String;)V"),
						native_web_event as *mut c_void,
					),
				])?;
			}
			Ok(())
		})?;
		assert!(
			BRIDGE
				.set(Bridge { sender, arrivals: arrival_sender, wake: activity.create_waker() })
				.is_ok(),
			"only one NativeActivity input connection may run"
		);
		// The launch intent's link and the shares copied so far wait in Java
		// until nativeOpenUrl and nativeReceived exist.
		on_ui_thread(activity, "take Android's opened links and shares", |env, activity| {
			env.call_method(activity, jni_str!("nativeReady"), jni_sig!("()V"), &[])?;
			Ok(())
		});
		Ok(Self {
			receiver,
			arrivals,
			generation: Cell::new(0),
			input: Cell::new(None),
			shown: Cell::new(false),
			raw: Cell::new(false),
			hints: Cell::new((false, false)),
			restart: Cell::new(false),
			composing: Cell::new(false),
			field: RefCell::new(FieldSync::default()),
		})
	}

	/// Keeps focus and keyboard visibility in step without restarting a
	/// composition each frame. `input` is the focused input's element id
	/// while text input is on: turning input on or off, or moving focus to
	/// another input, starts a new connection, so a composition never
	/// commits into a field other than its own. A tap forces another show
	/// request after the user dismissed the keyboard with Back. Raw keys
	/// turning on or off ([`Ime::set_raw`]), changes to keyboard hints
	/// ([`Ime::set_keyboard_hints`]) and [`Ime::restart`] also restart it.
	/// Returns a canceled composition.
	pub fn sync(
		&self,
		activity: &AndroidApp,
		input: Option<u64>,
		shown: bool,
		tapped: bool,
	) -> bool {
		let restart = (self.input.replace(input) != input) | self.restart.replace(false);
		let visibility = self.shown.replace(shown) != shown;
		if !restart && !visibility && !tapped {
			return false;
		}
		if restart {
			self
				.generation
				.update(|generation| generation.wrapping_add(1));
			self.field.borrow_mut().restart(self.generation.get());
		}
		// The old connection's own cancel arrives under its stale generation.
		let canceled = restart && self.composing.replace(false);
		self.post(activity, Some((input.is_some(), shown)));
		canceled
	}

	/// Whether the keyboard types each key at once where the app owns the
	/// text (the focused input takes no input method): returns whether that
	/// changed, which the next [`Ime::sync`] turns into a new connection.
	pub fn set_raw(&self, raw: bool) -> bool {
		let changed = self.raw.replace(raw) != raw;
		if changed {
			self.restart.set(true);
		}
		changed
	}

	/// Android reads the input type when creating a connection. Restart
	/// on the next [`Ime::sync`] if the current field changed its hints.
	pub fn set_keyboard_hints(&self, secret: bool, numeric: bool) {
		let hints = (secret, numeric);
		if self.hints.replace(hints) != hints {
			self.restart.set(true);
		}
	}

	/// Starts a new connection on the next [`Ime::sync`]: the old one's
	/// composition goes nowhere, and the keyboard composes afresh (the app
	/// committed the composition itself).
	pub fn restart(&self) {
		self.restart.set(true);
	}

	/// The focused input's field (`None`: the keyboard reads no text there)
	/// and whether it takes prose, which [`Ime::push_field`] sends to Java;
	/// returns whether the field, its text or its selection changed.
	pub fn set_field(&self, field: Option<&TextField>, autocorrect: bool) -> bool {
		self.field.borrow_mut().set_field(field, autocorrect)
	}

	/// Sends Java the field and the last edit handled, when either changed
	/// since it last heard.
	pub fn push_field(&self, activity: &AndroidApp) {
		self.post(activity, None);
	}

	/// The field's byte range of an [`Edit::Select`], `None` without a
	/// field.
	pub fn select(&self, anchor: usize, focus: usize) -> Option<(usize, usize)> {
		self.field.borrow().select(anchor, focus)
	}

	/// The field has a non-empty selection.
	pub fn selected(&self) -> bool {
		self.field.borrow().selected()
	}

	/// Sends Java what changed of the field (first, so a restarted
	/// connection starts from it) and, with `keyboard`, the connection's
	/// `(enabled, shown)` state.
	fn post(&self, activity: &AndroidApp, keyboard: Option<(bool, bool)>) {
		let report = self.field.borrow_mut().report();
		if report.is_none() && keyboard.is_none() {
			return;
		}
		let generation = self.generation.get();
		let raw = self.raw.get();
		let (secret, numeric) = self.hints.get();
		on_ui_thread(activity, "update Android text input", move |env, activity| {
			if let Some(report) = report {
				let (text, anchor, focus): (JObject<'_>, _, _) = match report.field {
					Some(field) => (env.new_string(&field.text)?.into(), field.anchor, field.focus),
					None => (JObject::null(), 0, 0),
				};
				let offset = |at: usize| i32::try_from(at).unwrap_or(i32::MAX);
				env.call_method(
					activity,
					jni_str!("setTextField"),
					jni_sig!("(JJLjava/lang/String;IIZ)V"),
					&[
						JValue::Long(report.generation),
						JValue::Long(report.ack),
						JValue::Object(&text),
						JValue::Int(offset(anchor)),
						JValue::Int(offset(focus)),
						JValue::Bool(report.autocorrect),
					],
				)?;
			}
			if let Some((enabled, shown)) = keyboard {
				env.call_method(activity, jni_str!("setTextInput"), jni_sig!("(JZZZZZ)V"), &[
					JValue::Long(generation),
					JValue::Bool(enabled),
					JValue::Bool(shown),
					JValue::Bool(raw),
					JValue::Bool(secret),
					JValue::Bool(numeric),
				])?;
			}
			Ok(())
		});
	}

	/// The next activity event not tied to a text input connection.
	pub fn next_arrival(&self) -> Option<Event> {
		self.arrivals.try_recv().ok()
	}

	/// Whether the system ran short of memory (`onTrimMemory`) since the
	/// last call.
	pub fn memory_short(&self) -> bool {
		MEMORY_SHORT.swap(false, Ordering::Relaxed)
	}

	/// The next edit to handle, counted as handled for the reports that
	/// follow. Discards callbacks from connections invalidated by blur or
	/// suspend; edit menu picks pass.
	pub fn next(&self) -> Option<Edit> {
		while let Ok(pending) = self.receiver.try_recv() {
			if pending.generation == MENU {
				return Some(pending.edit);
			}
			if self.input.get().is_some() && pending.generation == self.generation.get() {
				self.field.borrow_mut().handling(pending.seq);
				return Some(pending.edit);
			}
		}
		None
	}
}

/// Called only by `StencilActivity.nativeEdit`. `EnvUnowned` catches Rust
/// panics before they could unwind through the JVM.
extern "system" fn native_edit<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	generation: jlong,
	seq: jlong,
	kind: jint,
	text: JString<'local>,
	start: jint,
	end: jint,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let Some(bridge) = BRIDGE.get() else {
			return Ok(());
		};
		let count = |n: jint| usize::try_from(n).unwrap_or_default();
		let edit = match kind {
			0 => Edit::Text(text.mutf8_chars(env)?.to_str().into_owned()),
			1 => {
				let text = text.mutf8_chars(env)?.to_str().into_owned();
				let cursor = (utf16_to_byte(&text, count(start)), utf16_to_byte(&text, count(end)));
				Edit::Preedit { text, cursor }
			},
			2 => Edit::Delete {
				before: count(start).min(MAX_DELETE),
				after:  count(end).min(MAX_DELETE),
			},
			3 => Edit::Command(match start {
				16908319 => EditCommand::SelectAll,
				16908320 => EditCommand::Cut,
				16908321 => EditCommand::Copy,
				16908322 => EditCommand::Paste,
				_ => return Ok(()),
			}),
			4..=6 => Edit::Key(VirtualKey {
				code:   Keycode::from(start as u32),
				meta:   MetaState(end as u32),
				typed:  text.mutf8_chars(env)?.to_str().chars().next(),
				down:   kind != 5,
				repeat: kind == 6,
			}),
			7 => Edit::Select { anchor: count(start), focus: count(end) },
			_ => return Ok(()),
		};
		if bridge
			.sender
			.send(Pending { generation, seq, edit })
			.is_ok()
		{
			bridge.wake.wake();
		}
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}

/// Called only by `StencilActivity.nativeCommitContent` from its background
/// reader thread after `InputConnection.commitContent` reads an image.
extern "system" fn native_commit_content<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	generation: jlong,
	mime: JString<'local>,
	bytes: JByteArray<'local>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let Some(bridge) = BRIDGE.get() else {
			return Ok(());
		};
		let mime = mime.mutf8_chars(env)?.to_str().into_owned();
		let bytes = env.convert_byte_array(&bytes)?;
		if bytes.is_empty() {
			return Ok(());
		}
		tracing::debug!(%mime, bytes = bytes.len(), "IME committed image");
		if bridge
			.sender
			.send(Pending { generation, seq: 0, edit: Edit::Content { mime, bytes } })
			.is_ok()
		{
			bridge.wake.wake();
		}
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}

/// Called only by StencilActivity.nativeOpenUrl on its UI thread, once per
/// VIEW intent delivery (the launch intent's or `onNewIntent`'s).
extern "system" fn native_open_url<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	url: JString<'local>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let Some(bridge) = BRIDGE.get() else {
			return Ok(());
		};
		let url = url.mutf8_chars(env)?.to_str().into_owned();
		if bridge.arrivals.send(Event::OpenUrl(url)).is_ok() {
			bridge.wake.wake();
		}
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}

/// Called only by StencilActivity.nativeReceived on its UI thread, once per
/// `ACTION_SEND` or `ACTION_SEND_MULTIPLE` delivery any of whose images it
/// copied: their absolute paths, in the sender's order.
extern "system" fn native_received<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	paths: JObjectArray<'local, JString<'local>>,
) {
	env.with_env(|env| -> jni::errors::Result<()> {
		let Some(bridge) = BRIDGE.get() else {
			return Ok(());
		};
		let count = paths.len(env)?;
		let mut files = Vec::with_capacity(count);
		for at in 0..count {
			let path = paths.get_element(env, at)?;
			files.push(PathBuf::from(path.mutf8_chars(env)?.to_str().into_owned()));
		}
		tracing::debug!(files = files.len(), "share received");
		if bridge.arrivals.send(Event::Received(files)).is_ok() {
			bridge.wake.wake();
		}
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}

/// `WebPages` reports on the Java thread. The native looper owns the
/// document and ignores events for pages that have since been destroyed.
#[cfg(feature = "webview")]
extern "system" fn native_web_event<'local>(
	mut env: EnvUnowned<'local>,
	_class: JClass<'local>,
	id: jlong,
	kind: jint,
	value: jint,
	text: JString<'local>,
) {
	use crate::{WebViewEvent as Web, WebViewId};

	env.with_env(|env| -> jni::errors::Result<()> {
		let Some(bridge) = BRIDGE.get() else {
			return Ok(());
		};
		let event = match kind {
			1 => Web::Title(text.mutf8_chars(env)?.to_str().into_owned()),
			2 => Web::Url(text.mutf8_chars(env)?.to_str().into_owned()),
			3 => Web::Progress(f64::from(value.clamp(0, 100)) / 100.0),
			4 => Web::History { back: value & 1 != 0, forward: value & 2 != 0 },
			5 => Web::Painted,
			6 => Web::Failed(text.mutf8_chars(env)?.to_str().into_owned()),
			7 => Web::Gone(stencil_i18n::tr!("webview.crashed").into_owned()),
			8 => Web::Focus(value != 0),
			9 | 10 => Web::Scrolled { y: f64::from(value), down: kind == 9 },
			11 => Web::Failed(stencil_i18n::tr!("webview.unshown").into_owned()),
			12 => Web::Failed(stencil_i18n::tr!("system.unsupported").into_owned()),
			13 => {
				if bridge.arrivals.send(Event::Back).is_ok() {
					bridge.wake.wake();
				}
				return Ok(());
			},
			_ => return Ok(()),
		};
		if bridge
			.arrivals
			.send(Event::WebView { id: WebViewId(id as u64), event })
			.is_ok()
		{
			bridge.wake.wake();
		}
		Ok(())
	})
	.resolve::<ThrowRuntimeExAndDefault>();
}

/// Called only by StencilActivity.nativeMemoryShort on its UI thread, from
/// `onTrimMemory` while the system runs low on memory or keeps the app in
/// the background: the native loop wakes to let go of what it can.
extern "system" fn native_memory_short<'local>(_env: EnvUnowned<'local>, _class: JClass<'local>) {
	MEMORY_SHORT.store(true, Ordering::Relaxed);
	if let Some(bridge) = BRIDGE.get() {
		bridge.wake.wake();
	}
}

/// Called only by StencilActivity.nativeInsets on its UI thread, whenever
/// keyboard visibility, Back gesture insets, system bar insets, or hardware
/// rounded-corner radii change.
extern "system" fn native_insets<'local>(
	_env: EnvUnowned<'local>,
	_class: JClass<'local>,
	keyboard: jboolean,
	left: jint,
	right: jint,
	status_top: jint,
	nav_bottom: jint,
	corner_top: jint,
	corner_bottom: jint,
) {
	let kb_changed = KEYBOARD_VISIBLE.swap(keyboard, Ordering::Relaxed) != keyboard;
	BACK_INSETS[0].store(left, Ordering::Relaxed);
	BACK_INSETS[1].store(right, Ordering::Relaxed);
	let changed = kb_changed
		|| SYSTEM_INSETS[0].swap(status_top, Ordering::Relaxed) != status_top
		|| SYSTEM_INSETS[1].swap(nav_bottom, Ordering::Relaxed) != nav_bottom
		|| SYSTEM_INSETS[2].swap(corner_top, Ordering::Relaxed) != corner_top
		|| SYSTEM_INSETS[3].swap(corner_bottom, Ordering::Relaxed) != corner_bottom;
	if changed && let Some(bridge) = BRIDGE.get() {
		bridge.wake.wake();
	}
}
