//! The lightbox on the phone: a full-screen viewer over the chat, on the
//! always-dark page (`.tn-lb.phone`, `styles/overlays.css`).
//!
//! - The top bar: `‹ Chat` (closes it, as Esc and Android's Back do), the title
//!   (a diagram's kind, a figure's label, the image's name, a model's `obj ·
//!   <its first comment>`) over a sub-line (`1 of 2 · vector`, `PNG · 1170 ×
//!   2532`, `24 triangles · 18 vertices`) and, for a figure, a two-glyph
//!   Diagram | Source switch: Source cross-fades to the fence's highlighted
//!   source (a mermaid source that does not draw opens there).
//! - A picture keeps the image view's gestures (pinch, pan with a fling,
//!   double-tap between fit and 100%) and gets their visible twins in a glass
//!   bar at the foot: Fit and 100% glyphs (pressed while they hold), the zoom
//!   in words, Copy (the image, or the source while it shows) and Share… (the
//!   system share sheet with the picture as a file, or the source as text).
//!   Several images step with round ‹ › buttons at the sides. A picture not
//!   zoomed in pulled up or down closes it ([`super::pull`]).
//! - A 3D model turns under a drag, with inertia, and zooms with a pinch (the
//!   model view's stage, which only here takes a finger: the chat's figure
//!   leaves drags to the transcript); its bar holds Reset (the camera flies
//!   home), Spin (a turntable), Source and Copy (the source). A hint chip
//!   (`Drag to turn · pinch to zoom`) shows the first [`HINTS`] times.
//!
//! Haptics: a selection tick on Diagram | Source, Fit, 100%, Spin and the
//! model's Source; a light impact when a pinch reaches the end of the zoom
//! range; a rigid one on Reset.

use std::{path::PathBuf, sync::Arc};

use serde_json::{Value, json};
use stencil_code::work::{self, Budget, Handle, Task};
use stencil_editor::{ImageView, MediaFacts, Zoom, media::copy_image};
use stencil_highlight::Grammar;
use stencil_kit::{Segmented, SegmentedAction};
use stencil_ui::{Document, NodeId, RetainedComponent, Tag, gfx::Rect, ui};
use stencil_window::ShareData;
use tern_icons::Icon;

use super::{
	super::{
		Tern, file,
		touch::{self, Haptic},
	},
	Action, Caption, Fence, Gallery, key,
};

/// How many times the 3D viewer shows its hint chip.
pub const HINTS: u8 = 2;
/// How long Copy reads "Copied" (ms).
const COPIED_MS: f64 = 1200.0;

/// Source highlighter destination and an outstanding native share, if any.
pub(super) struct Viewer {
	code:    NodeId,
	sharing: Option<Sharing>,
}

#[derive(Clone, Copy, PartialEq)]
enum Source {
	Unavailable,
	Drawing,
	Code,
}

#[derive(PartialEq)]
struct Subtitle(String);

#[derive(Clone, Copy, PartialEq)]
struct Readout {
	fitted:  bool,
	hundred: bool,
	percent: i32,
}

#[derive(PartialEq)]
struct Spinning(bool);

#[derive(PartialEq)]
struct Copied(bool);

#[derive(Clone, Copy)]
enum Control {
	Zoom(Zoom),
	Spin,
	Reset,
	Source(bool),
	Copy,
	Annotate,
	Canvas,
	Share(Rect),
}

/// The model and picture toolbars have different controls but the same
/// lifetime and action route. Only changing readouts invalidate a toolbar.
struct Controls;

impl RetainedComponent for Controls {
	type Action = Control;
	type Props<'a> = bool;
	type State = bool;

	fn mount(doc: &mut Document, parent: NodeId, model: bool) -> (NodeId, bool) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, model)
	}

	fn patch(_: &mut Document, _: NodeId, state: &mut bool, model: bool) {
		*state = model;
	}

	fn render(doc: &mut Document, root: NodeId, model: &mut bool) {
		let copied = doc.use_context::<Copied>(root).is_some_and(|c| c.0);
		let label = if copied {
			stencil_i18n::tr!("files_carly.lightbox_phone.copied")
		} else {
			stencil_i18n::tr!("files_carly.lightbox_phone.copy")
		};
		let pressed = |on| if on { "true" } else { "false" };
		if *model {
			let spin = doc.use_context::<Spinning>(root).is_some_and(|s| s.0);
			let source = doc.use_context::<Source>(root) == Some(&Source::Code);
			ui!(patch doc, root =>
				<div class="tn-lb-foot tools">
					<button class="tn-lb-fb tp-press tp-btn" aria-label={stencil_i18n::tr!("files_carly.lightbox_phone.reset_view")}
						on:click={Control::Reset}><i:home/><span>{stencil_i18n::tr!("files_carly.lightbox_phone.reset")}</span></button>
					<button class="tn-lb-fb tp-press tp-btn" aria-pressed={pressed(spin)}
						on:click={Control::Spin}><i:refresh/><span>{stencil_i18n::tr!("files_carly.lightbox_phone.spin")}</span></button>
					<button class="tn-lb-fb tp-press tp-btn" aria-pressed={pressed(source)}
						on:click={Control::Source(!source)}><i:code/><span>{stencil_i18n::tr!("files_carly.lightbox_phone.source")}</span></button>
					<button class="tn-lb-fb tp-press tp-btn"
						on:click={Control::Copy}><i:copy/><span>{label}</span></button>
				</div>
			);
		} else {
			let zoom = doc.use_context::<Option<Readout>>(root).copied().flatten();
			let pct = zoom.map(|z| format!("{}%", z.percent));
			let has_canvas = doc.use_context::<Source>(root).is_some_and(|s| *s != Source::Unavailable);
			ui!(patch doc, root =>
				<div class="tn-lb-foot">
					<button class="tn-lb-fb tp-press tp-btn" aria-pressed={pressed(zoom.is_some_and(|z| z.fitted))}
						aria-label={stencil_i18n::tr!("files_carly.lightbox_phone.fit")} title={stencil_i18n::tr!("files_carly.lightbox_phone.fit")}
						on:click={Control::Zoom(Zoom::Fit)}><i:fit/></button>
					<button class="tn-lb-fb tp-press tp-btn" aria-pressed={pressed(zoom.is_some_and(|z| z.hundred))}
						aria-label="100%" title="100%" on:click={Control::Zoom(Zoom::Hundred)}><i:zoom-in/></button>
					<span class="tn-lb-pct" aria-live="polite">{pct.as_deref()}</span>
					if has_canvas {
						<button class="tn-lb-fb tp-press tp-btn"
							aria-label="В Canvas" title="В Canvas"
							on:click={Control::Canvas}><i:sketch/></button>
					}
					<button class="tn-lb-fb tp-press tp-btn"
						aria-label="Редактировать" title="Редактировать"
						on:click={Control::Annotate}><i:pen/></button>
					<button class="tn-lb-fb tp-press tp-btn" class:copied={copied}
						aria-label={label} title={stencil_i18n::tr!("files_carly.lightbox_phone.copy")}
						on:click={Control::Copy}><i:copy/><i:check/></button>
					<button class="tn-lb-fb primary" on:click={|doc, ev| {
						let anchor = doc.rect(ev.current).raw();
						doc.emit(ev.current, Control::Share(anchor));
					}}>{stencil_i18n::tr!("files_carly.lightbox_phone.share")}</button>
				</div>
			);
		}
	}
}

/// A picture being written for the share sheet: the write, its name and
/// where the sheet points.
type Sharing = (Handle<Result<PathBuf, String>>, String, Rect);

/// Mounts the retained phone presentation once. The image renderer and
/// highlighter have distinct slots so changing source never remounts the
/// camera.
pub(super) fn mount(
	ui: &mut Document,
	host: NodeId,
	model: bool,
	hint: bool,
) -> (NodeId, NodeId, NodeId, NodeId, Viewer) {
	let mut name = NodeId::default();
	let mut sub = NodeId::default();
	let mut seg = NodeId::default();
	let mut frame = NodeId::default();
	let mut code = NodeId::default();
	let mut strip = NodeId::default();
	let mut tools = NodeId::default();
	let root = ui!(retain ui, host =>
		<div class="tn-lb phone" class:model={model} data-theme="dark" role="dialog"
			aria-label={stencil_i18n::tr!("files_carly.lightbox_phone.image")} tabindex="-1"
			on:keydown={|doc, ev| key(doc, ev)}>
			<div class="tn-lb-top">
				<button class="tn-lb-back tp-press tp-btn" aria-label={stencil_i18n::tr!("files_carly.lightbox_phone.back_to_the_chat")}
					on:click={Action::Close}><i:back/><span>{stencil_i18n::tr!("files_carly.lightbox_phone.chat")}</span></button>
				<div class="tn-lb-title">
					<span ref={&mut name} class="tn-lb-name"/>
					<span ref={&mut sub} class="tn-lb-sub"/>
				</div>
				<span ref={&mut seg} class="tn-lb-seg" hidden/>
			</div>
			<div class="tn-lb-body">
				<div ref={&mut frame} class="tn-lb-frame"/>
				<pre class="tn-lb-src"><code ref={&mut code}/></pre>
				<button class="icon-btn tn-lb-nav prev tp-press" aria-label={stencil_i18n::tr!("files_carly.lightbox_phone.previous_image")}
					on:click={Action::Step(false)}><i:chev-r/></button>
				<button class="icon-btn tn-lb-nav next tp-press" aria-label={stencil_i18n::tr!("files_carly.lightbox_phone.next_image")}
					on:click={Action::Step(true)}><i:chev-r/></button>
				if hint {
					<span class="tn-lb-hint" role="status"><i:cube/>{stencil_i18n::tr!("files_carly.lightbox_phone.drag_to_turn_pinch_to_zoom")}</span>
				}
			</div>
			<div ref={&mut strip} class="tn-lb-strip" role="listbox" aria-label="Изображения"
				on:pointerdown={|_, ev| ev.stop()}/>
			<span ref={&mut tools} class="tn-lb-tools" hidden/>
			<Controls props={model}/>
		</div>
	);
	ui.watch_context::<Caption>(name, |doc, node| {
		if let Some(caption) = doc.context::<Caption>(node) {
			let text = caption.name.clone();
			doc.set_text(node, &text);
		}
	});
	ui.watch_context::<Subtitle>(sub, |doc, node| {
		if let Some(sub) = doc.context::<Subtitle>(node) {
			let text = sub.0.clone();
			doc.set_text(node, &text);
		}
	});
	if !model {
		ui.watch_context::<Source>(seg, switch);
		ui.on_action::<SegmentedAction>(seg, move |doc, action| {
			let SegmentedAction::Select(v) = action;
			doc.emit(root, Control::Source(v == "source"));
			true
		});
	}
	ui.on_action::<Control>(root, move |doc, action| {
		let action = *action;
		super::super::defer(doc, move |app| {
			if app.lightbox.open.as_ref().is_none_or(|lb| lb.root != root) {
				return;
			}
			match action {
				Control::Zoom(to) => zoom(app, to),
				Control::Spin => spin(app),
				Control::Reset => reset(app),
				Control::Source(on) => set_source(app, on, true),
				Control::Copy => copy(app),
				Control::Annotate => {
					touch::haptic(app, Haptic::Selection);
					super::annotate_shot(app);
				},
				Control::Canvas => {
					touch::haptic(app, Haptic::Selection);
					super::open_in_canvas(app);
				},
				Control::Share(anchor) => share(app, anchor),
			}
		});
		true
	});
	(root, frame, tools, strip, Viewer { code, sharing: None })
}

fn switch(doc: &mut Document, slot: NodeId) {
	let source = doc
		.context::<Source>(slot)
		.copied()
		.unwrap_or(Source::Unavailable);
	let available = source != Source::Unavailable;
	ui!(patch doc, slot =>
		<span class="tn-lb-seg" hidden={!available}>
			if available {
				<Segmented props={Segmented::default()
					.icon_option("diagram", Icon::Diagram, stencil_i18n::tr!("files_carly.lightbox_phone.diagram"))
					.icon_option("source", Icon::Code, stencil_i18n::tr!("files_carly.lightbox_phone.source"))
					.value(if source == Source::Code { "source" } else { "diagram" })
					.class("mode-seg")}
					aria-label={stencil_i18n::tr!("files_carly.lightbox_phone.show_the_drawing_or_its_source")}/>
			}
		</span>
	);
}

/// A new shot starts on its drawing, retaining the segment when both
/// pictures are figures.
pub(super) fn shown(app: &mut Tern) {
	let Some(lb) = app.lightbox.open.as_ref() else {
		return;
	};
	let figure = lb.shots.get(lb.at).is_some_and(|s| s.source.is_some());
	app.ui.remove_class(lb.root, "source");
	app.ui.provide(
		lb.root,
		if figure {
			Source::Drawing
		} else {
			Source::Unavailable
		},
	);
	app.ui
		.provide(lb.root, Subtitle(sub_line(&lb.shots, lb.at, None)));
	sync_zooms(app);
}

/// The line under a picture's title: its place among several, else its
/// fence's language; then what it is once known (`vector`, `PNG · 1170 ×
/// 2532`).
fn sub_line(shots: &[super::Shot], at: usize, view: Option<&ImageView>) -> String {
	let mut parts = Vec::new();
	if shots.len() > 1 {
		parts.push(stencil_i18n::tr!(
			"files_carly.lightbox_phone.position_of_total",
			position = at + 1,
			total = shots.len()
		));
	} else if let Some(fence) = shots.get(at).and_then(|s| s.source.as_ref()) {
		parts.push(fence.lang.clone());
	}
	if let Some(facts) = view.map(ImageView::facts) {
		if facts.format == "SVG" {
			parts.push(String::from("vector"));
		} else if facts.width > 0 {
			parts.push(format!("{} · {} × {}", facts.format, facts.width, facts.height));
		}
	}
	parts.join(" · ")
}

/// The title of mermaid diagram `source`: its kind in words (`Sequence
/// diagram`), else `Mermaid diagram`.
pub(super) fn diagram_title(source: &str) -> String {
	let kind = stencil_markdown::mermaid_kind(source);
	let title = match kind {
		"flowchart" | "graph" => stencil_i18n::tr!("files_carly.lightbox_phone.flowchart"),
		"sequenceDiagram" => stencil_i18n::tr!("files_carly.lightbox_phone.sequence_diagram"),
		"classDiagram" | "classDiagram-v2" => {
			stencil_i18n::tr!("files_carly.lightbox_phone.class_diagram")
		},
		"stateDiagram" | "stateDiagram-v2" => {
			stencil_i18n::tr!("files_carly.lightbox_phone.state_diagram")
		},
		"erDiagram" => stencil_i18n::tr!("files_carly.lightbox_phone.entity_relationships"),
		"gantt" => stencil_i18n::tr!("files_carly.lightbox_phone.gantt_chart"),
		"pie" => stencil_i18n::tr!("files_carly.lightbox_phone.pie_chart"),
		"mindmap" => stencil_i18n::tr!("files_carly.lightbox_phone.mind_map"),
		"gitGraph" => stencil_i18n::tr!("files_carly.lightbox_phone.git_graph"),
		"journey" => stencil_i18n::tr!("files_carly.lightbox_phone.user_journey"),
		"timeline" => stencil_i18n::tr!("files_carly.lightbox_phone.timeline"),
		"quadrantChart" => stencil_i18n::tr!("files_carly.lightbox_phone.quadrant_chart"),
		"xychart-beta" => stencil_i18n::tr!("files_carly.lightbox_phone.xy_chart"),
		_ => stencil_i18n::tr!("files_carly.lightbox_phone.mermaid_diagram"),
	};
	title.into_owned()
}

/// The title of model fence `source` in `lang`: the language and what its
/// first comment calls it (`obj · a small house on a grass slab`).
pub(super) fn model_title(lang: &str, source: &str) -> String {
	let named = source.lines().map(str::trim).find_map(|line| {
		let text = line
			.strip_prefix('#')
			.or_else(|| line.strip_prefix("comment "))?
			.trim();
		// VRML's and X3D's headers name the encoding, not the model.
		let header = text.starts_with("VRML") || text.starts_with("X3D");
		(!text.is_empty() && !header).then_some(text)
	});
	match named {
		Some(name) => format!("{lang} · {name}"),
		None => lang.to_owned(),
	}
}

/// Shows the source in place of the drawing (`on`), or the drawing again;
/// a selection tick with `haptic` (a press, not a mermaid source opening
/// there).
pub(super) fn set_source(app: &mut Tern, on: bool, haptic: bool) {
	{
		let Tern { ui, lightbox, .. } = app;
		let Some(lb) = lightbox.open.as_mut() else {
			return;
		};
		let Some(ch) = lb.phone.as_ref() else { return };
		let Some(fence) = lb
			.fence
			.as_ref()
			.or_else(|| lb.shots.get(lb.at)?.source.as_ref())
		else {
			return;
		};
		if (ui.context::<Source>(lb.root) == Some(&Source::Code)) == on {
			return;
		}
		if on
			&& ui
				.state::<Highlighted>(ch.code)
				.is_none_or(|s| s.0 != lb.at)
		{
			fill_source(ui, ch.code, lb.at, fence);
			ui.set_state(ch.code, Highlighted(lb.at));
		}
		ui.toggle_class(lb.root, "source", on);
		ui.provide(lb.root, if on { Source::Code } else { Source::Drawing });
	}
	if haptic {
		touch::haptic(app, Haptic::Selection);
	}
	app.render();
}

/// A source's stable shot identity, scoped to its highlighter.
struct Highlighted(usize);

/// Fills `code` with `fence`'s source, one span per line, highlighted as
/// its language in the background.
fn fill_source(ui: &mut Document, code: NodeId, at: usize, fence: &Fence) {
	let text = fence.text.strip_suffix('\n').unwrap_or(&fence.text);
	let mut lines: Vec<_> = text
		.split('\n')
		.map(|s| (NodeId::default(), s.to_owned()))
		.collect();
	ui!(patch ui, code =>
		<code>
			for (row, (slot, line)) in lines.iter_mut().enumerate(), key = (at, row) {
				<span>
					if row > 0 {
						{stencil_i18n::tr!("files_carly.lightbox_phone.label")}
					}
					<span ref={slot}>{line.as_str()}</span>
				</span>
			}
		</code>
	);
	stencil_highlight::fill(ui, Grammar::Name(fence.lang.clone()), lines);
}

/// Fit or 100%, with a selection tick.
fn zoom(app: &mut Tern, to: Zoom) {
	if let Some(view) = app.lightbox.open.as_ref().and_then(|lb| lb.image(&app.ui)) {
		view.with(&mut app.ui, |ui, v| v.zoom(ui, to, None));
	}
	touch::haptic(app, Haptic::Selection);
	sync_zooms(app);
}

/// Presses Fit while the picture is fitted and 100% while it shows at
/// 100%; the readout says the zoom.
fn sync_zooms(app: &mut Tern) {
	let Some(lb) = app.lightbox.open.as_ref() else {
		return;
	};
	if lb.model.is_some() {
		return;
	}
	let readout = lb.image(&app.ui).and_then(|v| v.get(&app.ui)).map(|view| {
		let fitted = view.fitted();
		let zoom = view.facts().zoom;
		Readout {
			fitted,
			hundred: !fitted && (zoom - 100.0).abs() < 0.5,
			percent: zoom.round() as i32,
		}
	});
	app.ui.provide(lb.root, readout);
}

/// The source on show (a model's always), what Copy and Share… take as text.
fn source_text(lb: &Gallery, ui: &Document) -> Option<String> {
	if let Some(fence) = &lb.fence {
		return Some(fence.text.clone());
	}
	if ui.context::<Source>(lb.root) != Some(&Source::Code) {
		return None;
	}
	lb.shots
		.get(lb.at)
		.and_then(|s| s.source.as_ref())
		.map(|f| f.text.clone())
}

/// Copy: the source when it shows (a model's always), else the picture;
/// a moment of "Copied": a model's label says it, a picture's glyph turns
/// to a check.
fn copy(app: &mut Tern) {
	let Some(lb) = app.lightbox.open.as_ref() else {
		return;
	};
	let root = lb.root;
	match source_text(lb, &app.ui) {
		Some(text) => app.ui.copy(text),
		None => {
			if let Some(view) = lb.image(&app.ui) {
				copy_image(&mut app.ui, view.root());
			}
		},
	}
	app.ui.provide(root, Copied(true));
	app.ui
		.debounce(root, COPIED_MS, move |doc| doc.provide(root, Copied(false)));
}

/// Writes a picture for the share sheet (off the UI thread).
struct Keep {
	/// Where.
	path:  PathBuf,
	/// Its bytes.
	bytes: Arc<[u8]>,
}

impl Task for Keep {
	type Out = Result<PathBuf, String>;

	fn run(&mut self, _budget: &Budget, out: &mut Vec<Self::Out>) -> bool {
		let written = self
			.path
			.parent()
			.map_or(Ok(()), std::fs::create_dir_all)
			.and_then(|()| std::fs::write(&self.path, &self.bytes))
			.map(|()| self.path.clone())
			.map_err(|e| e.to_string());
		out.push(written);
		true
	}
}

/// Share…: the system share sheet, pointing at the button, with the
/// source as text while it shows, else the picture as a file (written to
/// the temporary folder first).
fn share(app: &mut Tern, anchor: Rect) {
	let waker = file::editor_host::waker(app);
	let Some(lb) = app.lightbox.open.as_ref() else {
		return;
	};
	let Some(shot) = lb.shots.get(lb.at) else {
		return;
	};
	let title = shot.name.clone();
	if let Some(text) = source_text(lb, &app.ui) {
		let data =
			ShareData { title: Some(title), text: Some(text), urls: Vec::new(), files: Vec::new() };
		app.system.share(data, anchor);
		return;
	}
	let format = lb
		.image(&app.ui)
		.and_then(|v| v.get(&app.ui))
		.map_or("", |v| v.facts().format);
	let file = share_name(&title, format);
	let bytes = Arc::clone(&shot.bytes);
	let path = crate::session::scratch_dir().join("tern-share").join(file);
	let handle = work::spawn(Keep { path, bytes }, waker);
	if let Some(ch) = app.lightbox.open.as_mut().and_then(|lb| lb.phone.as_mut()) {
		ch.sharing = Some((handle, title, anchor));
	}
}

/// A file name for picture `name` in `format` (`PNG`, `SVG`): the name
/// without path separators, its extension added when it lacks one.
fn share_name(name: &str, format: &str) -> String {
	let ext = match format {
		"JPEG" => "jpg",
		"" => "png",
		other => other,
	}
	.to_ascii_lowercase();
	let base: String = name
		.chars()
		.map(|c| {
			if matches!(c, '/' | '\\' | ':') {
				'-'
			} else {
				c
			}
		})
		.collect();
	let base = base.trim();
	let base = if base.is_empty() { "Image" } else { base };
	if base
		.rsplit_once('.')
		.is_some_and(|(_, e)| e.eq_ignore_ascii_case(&ext))
	{
		base.to_owned()
	} else {
		format!("{base}.{ext}")
	}
}

/// A model's Reset: the camera flies home (the turntable stops) with a
/// rigid tap.
fn reset(app: &mut Tern) {
	{
		let Tern { ui, lightbox, .. } = app;
		let Some(lb) = lightbox.open.as_mut() else {
			return;
		};
		if let Some(model) = lb.model.and_then(|m| m.get(ui)).and_then(|m| m.model()) {
			model.with(ui, |ui, model| model.reset(ui));
		}
		ui.provide(lb.root, Spinning(false));
	}
	touch::haptic(app, Haptic::Rigid);
	app.render();
}

/// A model's Spin: the turntable on or off, with a selection tick.
fn spin(app: &mut Tern) {
	{
		let Tern { ui, lightbox, .. } = app;
		let Some(lb) = lightbox.open.as_mut() else {
			return;
		};
		let Some(model) = lb.model.and_then(|m| m.get(ui)).and_then(|m| m.model()) else {
			return;
		};
		if let Some(on) = model.with(ui, |ui, model| {
			let on = !model.spinning();
			model.set_spin(ui, on);
			on
		}) {
			ui.provide(lb.root, Spinning(on));
		}
	}
	touch::haptic(app, Haptic::Selection);
	app.render();
}

/// Keeps the chrome in step with the view each frame: the sub-line once its
/// facts land, Fit and 100% pressed as they hold, a light tap when a pinch
/// meets the end of the zoom range, the share sheet once its file is
/// written. True while a share waits.
pub(super) fn tick(app: &mut Tern) -> bool {
	let Some(lb) = app.lightbox.open.as_mut() else {
		return false;
	};
	let image = lb.image(&app.ui);
	let Some(ch) = lb.phone.as_mut() else {
		return false;
	};
	let text = if lb.model.is_some() {
		match lb
			.model
			.and_then(|m| m.get(&app.ui))
			.and_then(|m| m.facts(&app.ui))
		{
			Some(MediaFacts::Model(f)) if f.vertices > 0 => {
				let drawn = f.primitives();
				if drawn.is_empty() {
					f.vertex_count()
				} else {
					format!("{drawn} · {}", f.vertex_count())
				}
			},
			_ => String::new(),
		}
	} else {
		sub_line(&lb.shots, lb.at, image.and_then(|v| v.get(&app.ui)))
	};
	app.ui.provide(lb.root, Subtitle(text));
	let limit = image
		.and_then(|v| v.with(&mut app.ui, |_, img| img.take_zoom_limit()))
		.unwrap_or(false);
	let mut shared = None;
	if let Some((handle, ..)) = &ch.sharing {
		let mut got = None;
		let done = handle.drain(|r| got = Some(r));
		if done || got.is_some() {
			let (_, title, anchor) = ch.sharing.take().expect("checked above");
			shared = got.map(|r| (r, title, anchor));
		}
	}
	let waiting = ch.sharing.is_some();
	sync_zooms(app);
	if limit {
		touch::haptic(app, Haptic::Light);
	}
	match shared {
		Some((Ok(path), title, anchor)) => {
			let data =
				ShareData { title: Some(title), text: None, urls: Vec::new(), files: vec![path] };
			app.system.share(data, anchor);
		},
		Some((Err(why), ..)) => {
			stencil_kit::toast(
				&mut app.ui,
				&stencil_i18n::tr!("files_carly.lightbox_phone.can_t_share_this_image"),
				&why,
			);
		},
		None => {},
	}
	waiting
}

/// The phone's part of the lightbox's `state`.
pub(super) fn state(lb: &Gallery, ui: &Document) -> Value {
	json!({
		"kind": if lb.model.is_some() { "model" } else { "picture" },
		"source": ui.context::<Source>(lb.root) == Some(&Source::Code),
		"sub": ui.context::<Subtitle>(lb.root).map_or("", |s| s.0.as_str()),
		"fitted": lb.image(ui).and_then(|v| v.get(ui)).map(ImageView::fitted),
		"spinning": lb
			.model
			.and_then(|m| m.get(ui))
			.and_then(|m| m.model())
			.and_then(|m| m.get(ui))
			.map(|m| m.spinning()),
		"facts": lb
			.model
			.and_then(|m| m.get(ui))
			.and_then(|m| m.facts(ui))
			.map(|f| format!("{f:?}")),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn titles_name_the_diagram_and_the_model() {
		assert_eq!(diagram_title("sequenceDiagram\n  a->>b: hi"), "Sequence diagram");
		assert_eq!(diagram_title("flowchart LR\n a-->b"), "Flowchart");
		assert_eq!(diagram_title("nonsense"), "Mermaid diagram");
		assert_eq!(
			model_title("obj", "# a small house on a grass slab\nv 0 0 0\n"),
			"obj · a small house on a grass slab"
		);
		assert_eq!(
			model_title("wrl", "#VRML V2.0 utf8\n# a little rocket\nShape {}\n"),
			"wrl · a little rocket"
		);
		assert_eq!(model_title("ply", "ply\ncomment an octahedron\n"), "ply · an octahedron");
		assert_eq!(model_title("stl", "solid x\n"), "stl");
	}

	#[test]
	fn shared_pictures_get_a_file_name() {
		assert_eq!(share_name("phone.png", "PNG"), "phone.png");
		assert_eq!(share_name("Sequence diagram", "SVG"), "Sequence diagram.svg");
		assert_eq!(share_name("a/b", "JPEG"), "a-b.jpg");
		assert_eq!(share_name("", ""), "Image.png");
	}
}
