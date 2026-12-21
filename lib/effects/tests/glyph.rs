//! Glyph effects through the extension registry: the `-stencil-text-*`
//! grammar, CSS-selected text replacement in generated content, and what
//! retained text paint shows under effect owners.

use std::path::Path;

use stencil_effects::glyph::{self, DocumentGlyphEffects};
use stencil_ui::{
	Document, NodeId, NodeKind, Tag,
	color::{Rgba, Rgba8},
	css::{Property, PseudoElement, Value, parse_value},
	gfx,
};

#[path = "../../gfx/tests/support/device.rs"]
mod test_gpu;

test_gpu::batch!(shared_device_regressions:
	css_reveal_scene_preserves_pixels_without_relayout,
	css_decode_wave_scrambles_then_resolves_without_relayout,
	retained_text_paint_follows_its_current_glyph_effect_owner,
);

fn value(property: Property, css: &str) -> Value {
	parse_value(property, css)
		.unwrap_or_else(|error| panic!("{}: {css}: {error:?}", property.name()))
}

fn doc_with(css: &str) -> Document {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	stencil_theme_geist::GEIST
		.register_fonts(&mut doc.fonts)
		.expect("the Geist faces parse");
	let errors = doc.add_sheet("test.css", css);
	assert!(errors.is_empty(), "{errors:?}");
	doc
}

fn el(doc: &mut Document, parent: NodeId, tag: Tag, classes: &str) -> NodeId {
	let node = doc.create(tag);
	for class in classes.split_whitespace() {
		doc.add_class(node, class);
	}
	doc.append(parent, node);
	node
}

fn generated(doc: &Document, host: NodeId, kind: PseudoElement) -> Option<NodeId> {
	doc.children(host)
		.iter()
		.copied()
		.find(|&c| doc.node(c).pseudo == Some(kind))
}

fn first_text(doc: &Document, node: NodeId) -> Option<String> {
	let &child = doc.children(node).first()?;
	match &doc.node(child).kind {
		NodeKind::Text(t) => Some(t.clone()),
		NodeKind::Element(_) => None,
	}
}

/// The red channel of `node`'s computed color.
fn red(doc: &Document, node: NodeId) -> u8 {
	doc.node(node)
		.style()
		.computed
		.color(Property::Color)
		.to_rgba8()
		.rgb()
		.0[0]
}

/// A document with Geist loaded and a `width` × `height` viewport.
fn geist(width: f32, height: f32) -> Document {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let mut doc = Document::new();
	doc.fonts
		.add_face(
			"Geist",
			Path::new("../text/tests/fixtures/GeistVariable.ttf"),
			(100.0, 900.0),
			false,
		)
		.unwrap();
	doc.set_viewport(width, height, 1.0);
	doc
}

#[test]
fn grammar_parses_serializes_and_rejects() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	for (property, css) in [
		(glyph::effect_property(), "morph"),
		(glyph::stagger_property(), ".02"),
		(glyph::offset_property(), "calc(10% - 2px) 12px"),
		(glyph::scale_property(), ".8 1.2"),
		(glyph::blur_property(), "4px"),
		(glyph::duration_property(), "calc(2 * 150ms)"),
	] {
		value(property, css);
	}
	for (property, css) in [
		(glyph::effect_property(), "wobble"),
		(glyph::offset_property(), "2 3px"),
		(glyph::offset_property(), "2px"),
		(glyph::offset_property(), "calc(2px * 3px) 0"),
		(glyph::offset_property(), "calc(2px + 1) 0"),
		(glyph::offset_property(), "calc(2px / 0) 0"),
		(glyph::offset_property(), "1e99px 0"),
		(glyph::scale_property(), "1 2 3"),
		(glyph::stagger_property(), "-.1"),
		(glyph::blur_property(), "-1px"),
		(glyph::duration_property(), "10px"),
		(glyph::duration_property(), "-1ms"),
	] {
		assert!(parse_value(property, css).is_err(), "{}: {css} parsed", property.name());
	}
	for (property, list) in [
		(glyph::effect_property(), &["none", "reveal", "morph", "numeric", "decode"][..]),
		(glyph::stagger_property(), &["0.04"]),
		(glyph::duration_property(), &["200ms"]),
		(glyph::offset_property(), &["10px 20%"]),
		(glyph::scale_property(), &["1 1.5"]),
		(glyph::blur_property(), &["2px"]),
	] {
		for css in list {
			let parsed = value(property, css);
			let text = parsed.css(property).to_string();
			assert_eq!(value(property, &text), parsed, "{css} → {text}");
		}
	}
}

#[test]
fn generated_text_updates_with_css_glyph_effects() {
	let mut doc = doc_with(
		".content{-stencil-text-effect:morph;-stencil-text-duration:100ms}
		 .content::before{content:attr(data-label)}
		 .content::after{content:'suffix'}
		 .changed{color:rgb(7,0,0)}",
	);
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "content");
	doc.set_attr(host, "data-label", "prefix");
	doc.append_text(host, "cab!");
	doc.update(doc.now);
	let before = generated(&doc, host, PseudoElement::Before).unwrap();
	let after = generated(&doc, host, PseudoElement::After).unwrap();
	assert_eq!(first_text(&doc, before).as_deref(), Some("prefix"));

	// A changed pseudo style dirties the document while the host is still
	// being visited; the existing text already has shaped layout.
	doc.add_class(host, "changed");
	doc.update(doc.now);
	assert_eq!(first_text(&doc, before).as_deref(), Some("prefix"));
	assert_eq!(red(&doc, before), 7);
	for label in ["a longer prefix", "", "x"] {
		doc.set_attr(host, "data-label", label);
		doc.update(doc.now);
		assert_eq!(first_text(&doc, before).as_deref(), (!label.is_empty()).then_some(label));
		assert_eq!(first_text(&doc, after).as_deref(), Some("suffix"));
		assert_eq!(doc.text_content(host), "cab!");
	}

	doc.set_text(host, "abc");
	assert_eq!(doc.text_content(host), "abc");
	assert!(doc.glyph_effects_active(host), "ordinary text updates still morph");
	assert_eq!(first_text(&doc, before).as_deref(), Some("x"));
	assert_eq!(first_text(&doc, after).as_deref(), Some("suffix"));
}

#[test]
fn ordered_list_markers_number_items_under_a_numeric_text_effect() {
	let mut doc = doc_with("li{-stencil-text-effect:numeric}li::marker{color:rgb(5,5,5)}");
	let body = doc.body();
	let ol = el(&mut doc, body, Tag::Ol, "");
	let items: Vec<NodeId> = (0..3).map(|_| el(&mut doc, ol, Tag::Li, "")).collect();
	doc.update(doc.now);
	for (i, &li) in items.iter().enumerate() {
		let marker = generated(&doc, li, PseudoElement::Marker).expect("marker node");
		assert_eq!(doc.children(li)[0], marker);
		assert_eq!(first_text(&doc, marker), Some(format!("{}. ", i + 1)));
		assert_eq!(red(&doc, marker), 5);
	}
	let first = doc.create(Tag::Li);
	doc.insert_before(ol, first, Some(items[0]));
	doc.update(doc.now);
	let marker = generated(&doc, items[2], PseudoElement::Marker).unwrap();
	assert_eq!(first_text(&doc, marker).as_deref(), Some("4. "));
	doc.remove(first);
	doc.update(doc.now);
	assert_eq!(first_text(&doc, marker).as_deref(), Some("3. "));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn css_reveal_scene_preserves_pixels_without_relayout() {
	let Ok(gpu) = test_gpu::device() else {
		return;
	};
	let mut renderer = gfx::Renderer::new(&gpu);
	let mut doc = geist(240.0, 64.0);
	assert!(
		doc.add_sheet(
			"glyph-pixels.css",
			"body{margin:0}div{font-family:Geist;font-size:24px;color:black}
			.reveal{-stencil-text-effect:reveal;
			-stencil-text-offset:0 8px;-stencil-text-scale:.75 1.25;-stencil-text-blur:2px;
			animation:resolve 100ms linear both}
			@keyframes resolve{from{-stencil-progress:0}to{-stencil-progress:1}}"
		)
		.is_empty()
	);
	let node = doc.create(Tag::Div);
	doc.append(doc.body(), node);
	doc.set_text(node, "office e\u{301} שלום");
	let frame = |doc: &mut Document, renderer: &mut gfx::Renderer| {
		doc.update(doc.now);
		let scene = doc.scene(&gpu, renderer).clone();
		renderer.render_to_image(&gpu, &scene, &mut doc.fonts, 240, 64, 1.0, Rgba::WHITE)
	};
	let plain = frame(&mut doc, &mut renderer);
	let white = Rgba8([255; 4]);
	assert!(plain.pixels.iter().any(|pixel| *pixel != white));
	doc.add_class(node, "reveal");
	let hidden = frame(&mut doc, &mut renderer);
	assert!(
		hidden.pixels.iter().all(|pixel| *pixel == white),
		"forced layout publishes zero-progress CSS reveal without advancing time"
	);
	let structure = doc.structure_generation();
	let laid_out = doc.flush_times().laid_out;
	doc.seek_animations(50.0);
	let halfway = frame(&mut doc, &mut renderer);
	assert_ne!(halfway.pixels, hidden.pixels, "intermediate glyph effects paint visible ink");
	assert_ne!(halfway.pixels, plain.pixels, "intermediate geometry is not final text");
	assert_eq!(doc.structure_generation(), structure, "progress keeps the baked glyph path");
	assert_eq!(doc.flush_times().laid_out, laid_out);
	doc.seek_animations(100.0);
	let finished = frame(&mut doc, &mut renderer);
	assert_eq!(finished.pixels, plain.pixels, "identity reveal restores exact static pixels");
	assert_eq!(doc.structure_generation(), structure);
	doc.remove_class(node, "reveal");
	let cleared = frame(&mut doc, &mut renderer);
	assert_eq!(cleared.pixels, plain.pixels, "class removal restores ordinary glyph paint");
}

#[test]
fn css_decode_runs_once_on_class_add_replays_on_set_text_and_respects_reduced_motion() {
	let mut doc = doc_with(
		".decode { -stencil-text-effect: decode; -stencil-text-duration: 320ms; }",
	);
	let body = doc.body();
	let host = el(&mut doc, body, Tag::Div, "decode");
	doc.set_text(host, "OPENCODE RELOADED");
	doc.update(0.0);
	assert!(doc.glyph_effects_active(host), "decode starts automatically on mount");
	doc.update(160.0);
	assert!(doc.glyph_effects_active(host), "decode stays active mid-wave");
	doc.update(340.0);
	assert!(!doc.glyph_effects_active(host), "decode settles once duration elapses");
	// Settled decode does not loop on subsequent updates.
	doc.update(500.0);
	assert!(!doc.glyph_effects_active(host));
	// Live text update re-triggers decode wave on the mutated range.
	doc.set_text(host, "OPENCODE UPDATED!");
	doc.update(500.0);
	assert!(doc.glyph_effects_active(host), "set_text triggers decode wave");
	doc.update(860.0);
	assert!(!doc.glyph_effects_active(host));
	// Reduced motion commits immediately with zero active decode motion.
	doc.reduced_motion = true;
	doc.set_text(host, "OPENCODE FINAL");
	doc.update(900.0);
	assert!(!doc.glyph_effects_active(host), "reduced motion suppresses decode wave");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn css_decode_wave_scrambles_then_resolves_without_relayout() {
	let Ok(gpu) = test_gpu::device() else {
		return;
	};
	let mut renderer = gfx::Renderer::new(&gpu);
	let mut doc = doc_with(
		"body{margin:0}div{font-family:Geist;font-size:24px;color:black}
		.decode{-stencil-text-effect:decode;-stencil-text-stagger:0.04;
		animation:decode-resolve 300ms linear both}
		@keyframes decode-resolve{from{-stencil-progress:0}to{-stencil-progress:1}}",
	);
	doc.set_viewport(300.0, 64.0, 1.0);
	let node = doc.create(Tag::Div);
	doc.append(doc.body(), node);
	doc.set_text(node, "OPENCODE");
	let frame = |doc: &mut Document, renderer: &mut gfx::Renderer| {
		doc.update(doc.now);
		let scene = doc.scene(&gpu, renderer).clone();
		renderer.render_to_image(&gpu, &scene, &mut doc.fonts, 300, 64, 1.0, Rgba::WHITE)
	};
	let plain = frame(&mut doc, &mut renderer);
	let white = Rgba8([255; 4]);
	assert!(plain.pixels.iter().any(|pixel| *pixel != white));
	doc.add_class(node, "decode");
	let start = frame(&mut doc, &mut renderer);
	assert!(
		start.pixels.iter().any(|pixel| *pixel != white),
		"decode wave renders scramble glyphs at start"
	);
	assert_ne!(start.pixels, plain.pixels, "scrambled start differs from final text");
	let structure = doc.structure_generation();
	let laid_out = doc.flush_times().laid_out;
	doc.seek_animations(150.0);
	let mid = frame(&mut doc, &mut renderer);
	assert_ne!(mid.pixels, start.pixels, "wave advances mid-duration");
	assert_ne!(mid.pixels, plain.pixels, "tail still decoding mid-wave");
	assert_eq!(doc.structure_generation(), structure, "zero DOM mutation");
	assert_eq!(doc.flush_times().laid_out, laid_out, "zero relayout during decode");
	doc.seek_animations(300.0);
	let settled = frame(&mut doc, &mut renderer);
	assert_eq!(settled.pixels, plain.pixels, "settled decode matches exact static pixels");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn retained_text_paint_follows_its_current_glyph_effect_owner() {
	let Ok(gpu) = test_gpu::device() else {
		return;
	};
	let mut renderer = gfx::Renderer::new(&gpu);
	let mut doc = geist(240.0, 96.0);
	assert!(
		doc.add_sheet(
			"glyph-owners.css",
			"body{margin:0}div{font-family:Geist;font-size:24px;color:black}"
		)
		.is_empty()
	);
	let (owner, other) = (doc.create(Tag::Div), doc.create(Tag::Div));
	let (wrapper, label) = (doc.create(Tag::Div), doc.create(Tag::Div));
	doc.append(doc.body(), owner);
	doc.append(doc.body(), other);
	doc.append(owner, wrapper);
	doc.append(wrapper, label);
	doc.set_text(label, "office");
	// An unrelated owner, so the first paint resolves the label's (none).
	doc.set_glyph_effects(other, &[gfx::GlyphEffect::default()]);
	let mut shows = |doc: &mut Document| {
		doc.update(doc.now);
		let scene = doc.scene(&gpu, &mut renderer).clone();
		let image = renderer.render_to_image(&gpu, &scene, &mut doc.fonts, 240, 96, 1.0, Rgba::WHITE);
		image.pixels.iter().any(|pixel| *pixel != Rgba8([255; 4]))
	};
	assert!(shows(&mut doc));
	doc.set_glyph_effects(owner, &[gfx::GlyphEffect { opacity: 0.0, ..Default::default() }; 8]);
	assert!(!shows(&mut doc), "a new owner hides text painted before it");
	// Moving an ancestor keeps the label's own retained paint.
	doc.append(other, wrapper);
	assert!(shows(&mut doc), "text moved out from under its owner shows");
	doc.append(owner, wrapper);
	assert!(!shows(&mut doc), "text moved back under its owner hides again");
	doc.set_glyph_effects(wrapper, &[gfx::GlyphEffect::default()]);
	assert!(shows(&mut doc), "a nearer owner overrides the outer one");
	// Reordering under the same parent changes no owner.
	let sibling = doc.create(Tag::Div);
	doc.insert_before(owner, sibling, Some(wrapper));
	doc.append(owner, wrapper);
	assert!(shows(&mut doc));
	doc.clear_glyph_effects(wrapper);
	assert!(!shows(&mut doc), "a removed nearer owner hands its text back to the outer one");
	doc.clear_glyph_effects(owner);
	assert!(shows(&mut doc), "a removed owner releases its text");
}
