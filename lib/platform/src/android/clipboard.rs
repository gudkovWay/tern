//! Android's primary clipboard, accessed directly on the calling thread.
//!
//! Text and HTML use the first `ClipData.Item`; Android's `coerceToText`
//! also gives URI/intent clips their platform-defined text representation.
//! A copied picture is an item, at any place in the clip, whose `content://`
//! URI has an image type: it reads as the image, its provider's bytes
//! decoded here (a type stencil-image does not read, HEIC, re-encoded by
//! the system first), and never as text, so an item that is only a picture
//! has none. MIME enumeration reports the real `ClipDescription`. Raw reads
//! support UTF-8 `text/plain` and `text/html`, and the picture's bytes as
//! copied under its own type when that is PNG, JPEG, GIF or WebP; writes
//! support only the two text types. Other files and arbitrary
//! provider-backed formats are not transferred. No synchronous dispatch to
//! the Java UI thread is needed for `ClipboardManager` or the picture's
//! provider.

use std::sync::Arc;

use android_activity::AndroidApp;
use jni::{
	Env, JavaVM,
	errors::Result,
	jni_sig, jni_str,
	objects::{JByteArray, JObject, JString, JValue},
};
use stencil_filetype::{
	clipboard::{Text, picture_from_mime},
	mime,
};

use crate::{ClipboardData, Image};

/// An image committed by the input method (`InputConnection.commitContent`),
/// served through the clipboard methods for the duration of the synthetic
/// [`crate::EditCommand::Paste`] dispatch so every paste consumer (chats,
/// terminals, draft, Carly, canvas, Markdown) handles it through its normal
/// paste path without touching the system clipboard.
pub(super) struct CommittedImage {
	pub(super) mime:  String,
	pub(super) bytes: Vec<u8>,
}

impl CommittedImage {
	/// Decoded pixels as [`ClipboardData`], for consumers that read
	/// `Host::clipboard()`.
	pub(super) fn read(&self) -> ClipboardData {
		ClipboardData { image: decode(&self.bytes), ..ClipboardData::default() }
	}

	/// Advertised MIME type for `Host::clipboard_types()`.
	pub(super) fn types(&self) -> Vec<String> {
		vec![self.mime.clone()]
	}

	/// Raw image bytes when `requested` asks for `self.mime`, for
	/// `Host::clipboard_flavors()`.
	pub(super) fn flavors(&self, requested: &[&str]) -> Vec<(String, Vec<u8>)> {
		if requested.contains(&self.mime.as_str()) {
			vec![(self.mime.clone(), self.bytes.clone())]
		} else {
			Vec::new()
		}
	}
}

/// A picture the primary clip holds.
struct Picture {
	/// The place of its item in the clip.
	index: i32,
	/// The MIME type its provider, else the clip's description, gives it.
	mime:  String,
}

/// Runs a clipboard operation within an attached JNI frame. The attachment
/// catches a Java exception the operation left pending (a denied access) as
/// its error, so it cannot poison the next host operation; failures are
/// logged.
fn access<T>(
	app: &AndroidApp,
	operation: &'static str,
	f: impl FnOnce(&mut Env<'_>, &JObject<'_>, &JObject<'_>) -> Result<T>,
) -> Option<T> {
	// SAFETY: AndroidApp's VM pointer is valid for the process lifetime.
	let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
	let result = vm.attach_current_thread(|env| -> Result<T> {
		// SAFETY: the glue owns this global reference for the activity's
		// lifetime. JObject borrows it without deleting it.
		let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
		let service = env.new_string("clipboard")?;
		let manager = env
			.call_method(
				&activity,
				jni_str!("getSystemService"),
				jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
				&[JValue::Object(&service)],
			)?
			.l()?;
		f(env, &activity, &manager)
	});
	match result {
		Ok(value) => Some(value),
		Err(error) => {
			tracing::warn!(%error, operation, "Android clipboard access failed");
			None
		},
	}
}

/// The first item's text, including an explicitly empty string; none when
/// the item is only a picture.
pub(super) fn text(app: &AndroidApp) -> Option<String> {
	access(app, "read text", |env, activity, manager| {
		let clip = primary_clip(env, manager)?;
		let Some(item) = first_item(env, &clip)? else {
			return Ok(None);
		};
		let kind = picture_type(env, activity, &clip, &item);
		let picture = lenient(env, "tell a picture from text", kind).is_some();
		item_text(env, activity, &item, picture)
	})
	.flatten()
}

/// Replaces the primary clip with plain text, including empty text.
pub(super) fn set_text(app: &AndroidApp, text: &str) {
	access(app, "write text", |env, _, manager| put_text(env, manager, Some(text), None));
}

/// Reads the first item's coerced text and HTML, and the clip's first
/// picture as the image (one that cannot be read or decoded is logged and
/// left out). Other representations are intentionally left empty; raw
/// flavors are available through `flavors`.
pub(super) fn read(app: &AndroidApp) -> ClipboardData {
	read_inner(app, true)
}

/// Reads the first item's coerced text and HTML without decoding any copied
/// picture.
pub(super) fn read_undecoded(app: &AndroidApp) -> ClipboardData {
	read_inner(app, false)
}

fn read_inner(app: &AndroidApp, decode_image: bool) -> ClipboardData {
	access(app, "read", |env, activity, manager| {
		let clip = primary_clip(env, manager)?;
		let Some(item) = first_item(env, &clip)? else {
			return Ok(ClipboardData::default());
		};
		let picture = clip_picture(env, activity, &clip);
		let image = if decode_image {
			picture
				.as_ref()
				.and_then(|picture| picture_image(env, activity, &clip, picture))
		} else {
			None
		};
		let first = picture.is_some_and(|picture| picture.index == 0);
		Ok(ClipboardData {
			text: item_text(env, activity, &item, first)?,
			html: item_html(env, &item)?,
			image,
			..ClipboardData::default()
		})
	})
	.unwrap_or_default()
}

/// All advertised MIME types, including types this bridge cannot transfer.
pub(super) fn types(app: &AndroidApp) -> Vec<String> {
	access(app, "read MIME types", |env, _, manager| {
		let description = env
			.call_method(
				manager,
				jni_str!("getPrimaryClipDescription"),
				jni_sig!("()Landroid/content/ClipDescription;"),
				&[],
			)?
			.l()?;
		description_types(env, &description)
	})
	.unwrap_or_default()
}

/// Requested, advertised flavors, in clipboard MIME order: text and HTML
/// as UTF-8, and the clip's first picture as its provider gives it, under
/// its own type when that is a supported picture (last when the
/// description does not name that type). Unsupported types and absent
/// values are omitted rather than returned as empty bytes.
pub(super) fn flavors(app: &AndroidApp, requested: &[&str]) -> Vec<(String, Vec<u8>)> {
	if !requested
		.iter()
		.any(|kind| Text::from_mime(kind).is_some() || picture_from_mime(kind).is_some())
	{
		return Vec::new();
	}
	access(app, "read flavors", |env, activity, manager| {
		let clip = primary_clip(env, manager)?;
		let Some(item) = first_item(env, &clip)? else {
			return Ok(Vec::new());
		};
		let description = env
			.call_method(
				&clip,
				jni_str!("getDescription"),
				jni_sig!("()Landroid/content/ClipDescription;"),
				&[],
			)?
			.l()?;
		let picture = clip_picture(env, activity, &clip);
		let first = picture.as_ref().is_some_and(|picture| picture.index == 0);
		let mut copied = picture
			.filter(|picture| {
				let mime = picture.mime.as_str();
				picture_from_mime(mime).is_some() && requested.contains(&mime)
			})
			.and_then(|picture| {
				let bytes = picture_bytes(env, activity, &clip, &picture)?;
				Some((picture.mime, bytes))
			});
		let mut found = Vec::new();
		for kind in description_types(env, &description)? {
			if !requested.contains(&kind.as_str()) {
				continue;
			}
			let value = match Text::from_mime(&kind) {
				Some(Text::Plain) => item_text(env, activity, &item, first)?.map(String::into_bytes),
				Some(Text::Html) => item_html(env, &item)?.map(String::into_bytes),
				None => copied
					.take_if(|(mime, _)| *mime == kind)
					.map(|(_, bytes)| bytes),
			};
			if let Some(value) = value {
				found.push((kind, value));
			}
		}
		found.extend(copied);
		Ok(found)
	})
	.unwrap_or_default()
}

/// Writes text and HTML together as one item. Standard fields take priority
/// over equivalent UTF-8 custom flavors. Empty data clears the primary clip;
/// unsupported-only data leaves it unchanged and is logged.
pub(super) fn write(app: &AndroidApp, data: &ClipboardData) {
	if data.is_empty() {
		access(app, "clear", |env, _, manager| {
			env.call_method(manager, jni_str!("clearPrimaryClip"), jni_sig!("()V"), &[])?;
			Ok(())
		});
		return;
	}
	let text = data
		.text
		.as_deref()
		.or_else(|| custom_text(data, Text::Plain));
	let html = data
		.html
		.as_deref()
		.or_else(|| custom_text(data, Text::Html));
	if data.image.is_some()
		|| !data.files.is_empty()
		|| data.custom.iter().any(|(kind, bytes)| {
			Text::from_mime(kind).is_none() || std::str::from_utf8(bytes).is_err()
		}) {
		tracing::warn!("Android clipboard writes support only UTF-8 text/plain and text/html");
	}
	if text.is_none() && html.is_none() {
		return;
	}
	access(app, "write", |env, _, manager| put_text(env, manager, text, html));
}

/// The first readable UTF-8 custom representation of `kind`.
fn custom_text(data: &ClipboardData, kind: Text) -> Option<&str> {
	data.custom.iter().find_map(|(name, bytes)| {
		if Text::from_mime(name) == Some(kind) {
			std::str::from_utf8(bytes).ok()
		} else {
			None
		}
	})
}

/// A nullable primary clip: background/denied reads can return null.
fn primary_clip<'local>(env: &mut Env<'local>, manager: &JObject<'_>) -> Result<JObject<'local>> {
	env.call_method(
		manager,
		jni_str!("getPrimaryClip"),
		jni_sig!("()Landroid/content/ClipData;"),
		&[],
	)?
	.l()
}

/// How many items the clip holds; an absent clip holds none.
fn item_count(env: &mut Env<'_>, clip: &JObject<'_>) -> Result<i32> {
	if clip.is_null() {
		return Ok(0);
	}
	env.call_method(clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?
		.i()
}

/// The clip's item at `index`, below its item count; possibly null.
fn item_at<'local>(
	env: &mut Env<'local>,
	clip: &JObject<'_>,
	index: i32,
) -> Result<JObject<'local>> {
	env.call_method(clip, jni_str!("getItemAt"), jni_sig!("(I)Landroid/content/ClipData$Item;"), &[
		JValue::Int(index),
	])?
	.l()
}

/// The first item only; an absent clip is distinct from an empty text item.
fn first_item<'local>(
	env: &mut Env<'local>,
	clip: &JObject<'_>,
) -> Result<Option<JObject<'local>>> {
	if item_count(env, clip)? == 0 {
		return Ok(None);
	}
	let item = item_at(env, clip, 0)?;
	Ok((!item.is_null()).then_some(item))
}

/// `result`, a failure logged as none: the Java exception behind it is
/// cleared, so the rest of the clip still reads.
fn lenient<T>(env: &Env<'_>, operation: &'static str, result: Result<Option<T>>) -> Option<T> {
	result.unwrap_or_else(|error| {
		let error = env.exception_catch().err().unwrap_or(error);
		tracing::warn!(%error, operation, "Android clipboard picture unavailable");
		None
	})
}

/// The activity's content resolver, which reaches a clip's providers.
fn content_resolver<'local>(
	env: &mut Env<'local>,
	activity: &JObject<'_>,
) -> Result<JObject<'local>> {
	env.call_method(
		activity,
		jni_str!("getContentResolver"),
		jni_sig!("()Landroid/content/ContentResolver;"),
		&[],
	)?
	.l()
}

/// The item's URI; null when it holds none.
fn item_uri<'local>(env: &mut Env<'local>, item: &JObject<'_>) -> Result<JObject<'local>> {
	env.call_method(item, jni_str!("getUri"), jni_sig!("()Landroid/net/Uri;"), &[])?
		.l()
}

/// The MIME type of the picture `item` holds, when it holds one: a
/// `content://` URI its provider types `image/…`. A provider that names no
/// type leaves it to the first image type the clip's description lists.
fn picture_type(
	env: &mut Env<'_>,
	activity: &JObject<'_>,
	clip: &JObject<'_>,
	item: &JObject<'_>,
) -> Result<Option<String>> {
	let uri = item_uri(env, item)?;
	if uri.is_null() {
		return Ok(None);
	}
	let scheme = env
		.call_method(&uri, jni_str!("getScheme"), jni_sig!("()Ljava/lang/String;"), &[])?
		.l()?;
	if string(env, scheme)?.as_deref() != Some("content") {
		return Ok(None);
	}
	let resolver = content_resolver(env, activity)?;
	let kind = env
		.call_method(
			&resolver,
			jni_str!("getType"),
			jni_sig!("(Landroid/net/Uri;)Ljava/lang/String;"),
			&[JValue::Object(&uri)],
		)?
		.l()?;
	let kind = if let Some(kind) = string(env, kind)? {
		Some(kind)
	} else {
		let description = env
			.call_method(
				clip,
				jni_str!("getDescription"),
				jni_sig!("()Landroid/content/ClipDescription;"),
				&[],
			)?
			.l()?;
		description_types(env, &description)?
			.into_iter()
			.find(|kind| mime::is_family(kind, "image"))
	};
	Ok(kind.filter(|kind| mime::is_family(kind, "image")))
}

/// The clip's first picture, items in order.
fn find_picture(
	env: &mut Env<'_>,
	activity: &JObject<'_>,
	clip: &JObject<'_>,
) -> Result<Option<Picture>> {
	for index in 0..item_count(env, clip)? {
		// Each item has its own frame, so a clip of many items does not
		// accumulate local references.
		let mime = env.with_local_frame(8, |env| -> Result<Option<String>> {
			let item = item_at(env, clip, index)?;
			if item.is_null() {
				return Ok(None);
			}
			picture_type(env, activity, clip, &item)
		})?;
		if let Some(mime) = mime {
			return Ok(Some(Picture { index, mime }));
		}
	}
	Ok(None)
}

/// The clip's first picture; a failure to look for one is logged as none.
fn clip_picture(env: &mut Env<'_>, activity: &JObject<'_>, clip: &JObject<'_>) -> Option<Picture> {
	let found = find_picture(env, activity, clip);
	lenient(env, "find the picture", found)
}

/// A nullable Java `byte[]` as bytes.
fn byte_array(env: &Env<'_>, array: JObject<'_>) -> Result<Option<Vec<u8>>> {
	if array.is_null() {
		return Ok(None);
	}
	let array = env.cast_local::<JByteArray>(array)?;
	env.convert_byte_array(&array).map(Some)
}

/// `picture`'s bytes as its provider gives them, read on this thread
/// (`StencilActivity.readAll`).
fn read_picture(
	env: &mut Env<'_>,
	activity: &JObject<'_>,
	clip: &JObject<'_>,
	picture: &Picture,
) -> Result<Option<Vec<u8>>> {
	let item = item_at(env, clip, picture.index)?;
	let uri = item_uri(env, &item)?;
	let resolver = content_resolver(env, activity)?;
	let class = env.get_object_class(activity)?;
	let bytes = env
		.call_static_method(
			&class,
			jni_str!("readAll"),
			jni_sig!("(Landroid/content/ContentResolver;Landroid/net/Uri;)[B"),
			&[JValue::Object(&resolver), JValue::Object(&uri)],
		)?
		.l()?;
	byte_array(env, bytes)
}

/// `picture`'s bytes as copied; a failed read is logged as none.
fn picture_bytes(
	env: &mut Env<'_>,
	activity: &JObject<'_>,
	clip: &JObject<'_>,
	picture: &Picture,
) -> Option<Vec<u8>> {
	let read = read_picture(env, activity, clip, picture);
	let bytes = lenient(env, "read the picture", read)?;
	tracing::debug!(mime = %picture.mime, bytes = bytes.len(), "clipboard picture read");
	Some(bytes)
}

/// `bytes`, a picture stencil-image does not read, as the JPEG or PNG the
/// system re-encodes it to (`StencilActivity.transcodePicture`); none when
/// the system cannot decode it either.
fn transcode(env: &mut Env<'_>, activity: &JObject<'_>, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
	let class = env.get_object_class(activity)?;
	let source = env.byte_array_from_slice(bytes)?;
	let transcoded = env
		.call_static_method(&class, jni_str!("transcodePicture"), jni_sig!("([B)[B"), &[
			JValue::Object(&source),
		])?
		.l()?;
	byte_array(env, transcoded)
}

/// `picture` as an image: decoded here, or after the system re-encoded a
/// type stencil-image does not read (HEIC). Failures are logged as none.
fn picture_image(
	env: &mut Env<'_>,
	activity: &JObject<'_>,
	clip: &JObject<'_>,
	picture: &Picture,
) -> Option<Image> {
	let bytes = picture_bytes(env, activity, clip, picture)?;
	if let Some(image) = decode(&bytes) {
		return Some(image);
	}
	let transcoded = transcode(env, activity, &bytes);
	let Some(transcoded) = lenient(env, "transcode the picture", transcoded) else {
		tracing::debug!(mime = %picture.mime, "the system cannot decode the clipboard picture");
		return None;
	};
	decode(&transcoded)
}

/// The size and straight-alpha pixels of `bytes`, in a format stencil-image
/// reads, as an image at scale 1.
fn decode(bytes: &[u8]) -> Option<Image> {
	let format = stencil_image::Format::sniff(bytes)?;
	let image = stencil_image::decode(format, bytes, stencil_image::Limits::NONE)
		.inspect_err(|error| tracing::debug!(%error, "cannot decode the clipboard picture"))
		.ok()?;
	Some(Image {
		width:    image.width,
		height:   image.height,
		scale:    1.0,
		pixels:   Arc::from(image.pixels),
		template: false,
	})
}

/// Converts a nullable Java String using JNI's modified-UTF-8 decoder.
fn string(env: &Env<'_>, value: JObject<'_>) -> Result<Option<String>> {
	if value.is_null() {
		return Ok(None);
	}
	let value = env.cast_local::<JString>(value)?;
	value.try_to_string(env).map(Some)
}

/// The item's text: what it carries, else Android's conversion of its URI
/// or intent. A `picture` item that carries none has none: its URI converts
/// to the provider's address or to nothing, neither of which was copied as
/// text.
fn item_text(
	env: &mut Env<'_>,
	activity: &JObject<'_>,
	item: &JObject<'_>,
	picture: bool,
) -> Result<Option<String>> {
	if picture {
		let own = env
			.call_method(item, jni_str!("getText"), jni_sig!("()Ljava/lang/CharSequence;"), &[])?
			.l()?;
		if own.is_null() {
			return Ok(None);
		}
	}
	let text = env
		.call_method(
			item,
			jni_str!("coerceToText"),
			jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"),
			&[JValue::Object(activity)],
		)?
		.l()?;
	if text.is_null() {
		return Ok(None);
	}
	let text = env
		.call_method(&text, jni_str!("toString"), jni_sig!("()Ljava/lang/String;"), &[])?
		.l()?;
	string(env, text)
}

/// Actual stored HTML, not HTML synthesized from another representation.
fn item_html(env: &mut Env<'_>, item: &JObject<'_>) -> Result<Option<String>> {
	let html = env
		.call_method(item, jni_str!("getHtmlText"), jni_sig!("()Ljava/lang/String;"), &[])?
		.l()?;
	string(env, html)
}

/// Distinct MIME names in Android's description order.
fn description_types(env: &mut Env<'_>, description: &JObject<'_>) -> Result<Vec<String>> {
	if description.is_null() {
		return Ok(Vec::new());
	}
	let count = env
		.call_method(description, jni_str!("getMimeTypeCount"), jni_sig!("()I"), &[])?
		.i()?;
	let mut types = Vec::new();
	for index in 0..count {
		// Each iteration has its own frame even for externally supplied clips
		// with many MIME types, so local references do not accumulate.
		let kind = env.with_local_frame(4, |env| -> Result<Option<String>> {
			let kind = env
				.call_method(
					description,
					jni_str!("getMimeType"),
					jni_sig!("(I)Ljava/lang/String;"),
					&[JValue::Int(index)],
				)?
				.l()?;
			string(env, kind)
		})?;
		if let Some(kind) = kind
			&& !types.contains(&kind)
		{
			types.push(kind);
		}
	}
	Ok(types)
}

/// Builds one item without discarding plain text when HTML is also supplied.
fn put_text(
	env: &mut Env<'_>,
	manager: &JObject<'_>,
	text: Option<&str>,
	html: Option<&str>,
) -> Result<()> {
	let label = env.new_string("")?;
	let clip = if let Some(html) = html {
		let html = env.new_string(html)?;
		let text = if let Some(text) = text {
			env.new_string(text)?.into()
		} else {
			// Android requires a plain-text representation alongside HTML.
			// Use its parser rather than exposing markup as plain text.
			env.call_static_method(
				jni_str!("android/text/Html"),
				jni_str!("fromHtml"),
				jni_sig!("(Ljava/lang/String;I)Landroid/text/Spanned;"),
				&[JValue::Object(&html), JValue::Int(0)],
			)?
			.l()?
		};
		env.call_static_method(
			jni_str!("android/content/ClipData"),
			jni_str!("newHtmlText"),
			jni_sig!(
				"(Ljava/lang/CharSequence;Ljava/lang/CharSequence;Ljava/lang/String;)Landroid/content/\
				 ClipData;"
			),
			&[JValue::Object(&label), JValue::Object(&text), JValue::Object(&html)],
		)?
		.l()?
	} else {
		let text = env.new_string(text.unwrap_or_default())?;
		env.call_static_method(
			jni_str!("android/content/ClipData"),
			jni_str!("newPlainText"),
			jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),
			&[JValue::Object(&label), JValue::Object(&text)],
		)?
		.l()?
	};
	env.call_method(
		manager,
		jni_str!("setPrimaryClip"),
		jni_sig!("(Landroid/content/ClipData;)V"),
		&[JValue::Object(&clip)],
	)?;
	Ok(())
}
