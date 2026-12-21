//! Retained text motion without a DOM node per character: the
//! `-stencil-text-*` longhands and the element extension that animates
//! shaped glyph clusters.
//!
//! CSS is the primary authoring surface:
//! ```css
//! .answer {
//!   -stencil-text-effect: reveal;
//!   -stencil-text-offset: 0 8px;
//!   -stencil-text-scale: .96 .96;
//!   -stencil-text-blur: 4px;
//!   -stencil-text-stagger: .025;
//!   animation: resolve 500ms ease-out both;
//! }
//! @keyframes resolve { from { -stencil-progress: 0 } to { -stencil-progress: 1 } }
//! .count { -stencil-text-effect: numeric; -stencil-text-duration: 300ms; }
//! ```
//! `morph` and `numeric` automatically capture the previous glyphs on ordinary
//! `set_text`. Their duration clock is overridden by an authored/animated
//! `-stencil-progress`; explicit progress is sampled directly, preserving CSS
//! easing. Stagger is a fraction of the complete run and is compressed for long
//! text so progress 1 always finishes every cluster. Removing the effect class
//! releases old runs immediately. Reduced motion shows the committed final
//! text, as does text changed on a node the last layout did not render (a
//! `display: none` ancestor, skipped `content-visibility` contents): nothing
//! of it was on screen to move from, so no styles resolve and nothing lays
//! out early for it.
//!
//! The APIs of [`DocumentGlyphEffects`] work on a [`Document`] and on a `Ui`
//! (through its document). Indices follow shaped glyph paint order
//! ([`stencil_ui::glyphs`]): a ligature, combining sequence or emoji cluster
//! moves together; the first glyph's explicit effect controls that cluster.
//! Ordinary `set_text` cancels programmatic slot maps; CSS-selected
//! morph/numeric owners replace them automatically with a transition to the
//! newly shaped text. Use [`Document::glyph_info`] to associate slots with
//! source UTF-8 ranges. Effects inherit to descendant text; a nearer effect
//! owner overrides an ancestor.
//!
//! CSS state is published by layout and scene preparation, not only by
//! advancing the document clock. Inline owners need no padding or box of
//! their own: their descendants' shaped clusters remain the effect slots.
//! Motion uses document milliseconds, including freeze and `seek_animations`.
//! Only replacing text changes layout. Sampling, setting and clearing effects
//! invalidate paint alone and leave the normal cached glyph path untouched.
//! ```ignore
//! ui.reveal_glyphs(label, GlyphReveal::default());
//! ui.morph_text(label, "Shared letters move", GlyphTransition::default());
//! ui.roll_number(counter, 1042, GlyphTransition::default());
//! ui.clear_glyph_effects(label); // show the committed text immediately
//! ```
//!
//! Removing the owner releases all captured old glyphs; clearing a transition
//! immediately displays its already-committed final text. Reduced motion
//! commits the final state without travel, scale or blur.

use std::{
	cell::{Ref, RefCell},
	collections::VecDeque,
	hash::{Hash, Hasher},
	rc::Rc,
	sync::OnceLock,
};

use smallvec::SmallVec;
use stencil_hash::{HashMap, HashSet};
use stencil_math::{Affine2, Mat4, Size, Vec2, Vec4};
use stencil_ui::{
	ComputedStyle, Document, ElementExtension, ExtensionDesc, ExtensionId, InlinePaintCx, Interest,
	NodeId, SpanMemo,
	css::{self, Invalidation, PResult, Parser, Property, PropertyDesc, Syntax, Value},
	gfx,
	glyphs::{GlyphCluster, GlyphSnapshot},
	layout, register_extension, text,
};

use crate::{grammar, props};

/// Shaped-cluster effect selected by `-stencil-text-effect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextEffect {
	/// No glyph effects.
	None,
	/// Explicit progress-driven reveal.
	Reveal,
	/// Automatic text replacement morph.
	Morph,
	/// Automatic numeric text replacement.
	Numeric,
	/// Left-to-right scramble-to-resolve glyph decode wave.
	Decode,
}

/// The `-stencil-text-effect` keywords, in [`TextEffect`] order.
const EFFECTS: &[&str] = &["none", "reveal", "morph", "numeric", "decode"];

/// The longhands glyph effects own.
#[derive(Clone, Copy)]
struct Properties {
	/// `-stencil-text-effect`.
	effect:   Property,
	/// `-stencil-text-stagger`.
	stagger:  Property,
	/// `-stencil-text-offset`.
	offset:   Property,
	/// `-stencil-text-scale`.
	scale:    Property,
	/// `-stencil-text-blur`.
	blur:     Property,
	/// `-stencil-text-duration`.
	duration: Property,
}

/// The glyph-effect longhands, registered by [`crate::Effects`].
static PROPERTIES: OnceLock<Properties> = OnceLock::new();
/// The glyph-effects extension, registered by [`crate::Effects`].
static EXTENSION: OnceLock<ExtensionId> = OnceLock::new();

/// The glyph-effect longhands.
fn properties() -> Properties {
	*PROPERTIES
		.get()
		.expect("`stencil_effects::Effects` registers `-stencil-text-effect`")
}

/// `-stencil-text-effect` (registered by [`crate::Effects`]).
pub fn effect_property() -> Property {
	properties().effect
}

/// `-stencil-text-stagger` (registered by [`crate::Effects`]).
pub fn stagger_property() -> Property {
	properties().stagger
}

/// `-stencil-text-offset` (registered by [`crate::Effects`]).
pub fn offset_property() -> Property {
	properties().offset
}

/// `-stencil-text-scale` (registered by [`crate::Effects`]).
pub fn scale_property() -> Property {
	properties().scale
}

/// `-stencil-text-blur` (registered by [`crate::Effects`]).
pub fn blur_property() -> Property {
	properties().blur
}

/// `-stencil-text-duration` (registered by [`crate::Effects`]).
pub fn duration_property() -> Property {
	properties().duration
}

/// The text effect `style` selects.
pub fn text_effect(style: &ComputedStyle) -> TextEffect {
	match style.get(properties().effect) {
		Value::Ident("reveal") => TextEffect::Reveal,
		Value::Ident("morph") => TextEffect::Morph,
		Value::Ident("numeric") => TextEffect::Numeric,
		Value::Ident("decode") => TextEffect::Decode,
		_ => TextEffect::None,
	}
}

/// Parses `-stencil-text-stagger`: a nonnegative number.
fn parse_stagger(input: &mut Parser<'_>) -> PResult<Value> {
	Ok(Value::Number(grammar::nonnegative(input)?))
}

/// Parses `-stencil-text-offset`: two finite lengths.
fn parse_offset(input: &mut Parser<'_>) -> PResult<Value> {
	Ok(Value::LengthPair(grammar::pair(input)?))
}

/// Parses `-stencil-text-blur`: a finite nonnegative length.
fn parse_blur(input: &mut Parser<'_>) -> PResult<Value> {
	Ok(Value::Length(grammar::positive_length(input, false)?))
}

/// Parses `-stencil-text-duration`: finite nonnegative seconds.
fn parse_duration(input: &mut Parser<'_>) -> PResult<Value> {
	Ok(Value::Time(grammar::time(input, false)?))
}

/// Registers a reset, paint-only glyph-effect longhand.
fn longhand(
	name: &'static str,
	syntax: Syntax,
	initial: &'static str,
	animatable: bool,
) -> Property {
	css::register_property(PropertyDesc {
		name,
		syntax,
		initial,
		inherited: false,
		animatable,
		invalidation: Invalidation::Paint,
	})
}

/// A grammar of `parse`, interpolating by value kind.
const fn native(parse: fn(&mut Parser<'_>) -> PResult<Value>) -> Syntax {
	Syntax::Native { parse, interpolate: None }
}

/// Registers the glyph-effect longhands and their element extension.
pub(crate) fn register() {
	let effect = longhand("-stencil-text-effect", Syntax::Ident(EFFECTS), "none", false);
	let stagger = longhand("-stencil-text-stagger", native(parse_stagger), "0", true);
	let offset = longhand("-stencil-text-offset", native(parse_offset), "0 0", true);
	let scale = longhand("-stencil-text-scale", Syntax::Pair(&Syntax::Number), "1 1", true);
	let blur = longhand("-stencil-text-blur", native(parse_blur), "0", true);
	let duration = longhand("-stencil-text-duration", native(parse_duration), "300ms", true);
	let set = Properties { effect, stagger, offset, scale, blur, duration };
	if PROPERTIES.set(set).is_err() {
		unreachable!("`Effects` registers once");
	}
	let id = register_extension(ExtensionDesc {
		name:       "glyph-effects",
		properties: vec![effect],
		paints:     None,
		transforms: None,
		prepare:    None,
		finish:     None,
		create:     |id| -> Box<dyn ElementExtension> { Box::new(Glyphs::new(id)) },
	});
	if EXTENSION.set(id).is_err() {
		unreachable!("`Effects` registers once");
	}
}

/// A staggered resolve from `from` to the identity glyph effect.
#[derive(Clone, Copy, Debug)]
pub struct GlyphReveal {
	/// Duration of each cluster, in document milliseconds.
	pub duration_ms: f64,
	/// Delay between visual clusters, in milliseconds.
	pub stagger_ms:  f64,
	/// Initial offset, scale, alpha and local-pixel blur.
	pub from:        gfx::GlyphEffect,
}

impl Default for GlyphReveal {
	fn default() -> Self {
		Self {
			duration_ms: 300.0,
			stagger_ms:  18.0,
			from:        gfx::GlyphEffect {
				offset:  Vec2::ZERO,
				scale:   Vec2::splat(0.96),
				opacity: 0.0,
				blur:    4.0,
			},
		}
	}
}

/// Timing and arrival/exit geometry for a text morph or numeric roll.
#[derive(Clone, Copy, Debug)]
pub struct GlyphTransition {
	/// Per-cluster duration in document milliseconds.
	pub duration_ms: f64,
	/// Delay between changed clusters in milliseconds.
	pub stagger_ms:  f64,
	/// Arrival travel in CSS pixels; exits travel in the opposite direction.
	/// Numeric rolls use its vertical magnitude (or one font em when zero).
	pub offset:      Vec2,
	/// Maximum arrival/exit Gaussian sigma in local CSS pixels.
	pub blur:        f32,
}

impl Default for GlyphTransition {
	fn default() -> Self {
		Self {
			duration_ms: 350.0,
			stagger_ms:  12.0,
			offset:      Vec2::new(0.0, 8.0),
			blur:        3.0,
		}
	}
}

/// A left-to-right scramble-to-resolve glyph decode wave.
#[derive(Clone, Copy, Debug)]
pub struct GlyphDecode {
	/// Duration of the decode sweep per cluster, in document milliseconds.
	pub duration_ms: f64,
	/// Delay between visual clusters, in milliseconds.
	pub stagger_ms:  f64,
	/// Initial offset, scale, alpha and local-pixel blur as glyphs snap in.
	pub from:        gfx::GlyphEffect,
}

impl Default for GlyphDecode {
	fn default() -> Self {
		Self {
			duration_ms: 320.0,
			stagger_ms:  16.0,
			from:        gfx::GlyphEffect {
				offset:  Vec2::new(0.0, 2.0),
				scale:   Vec2::splat(0.98),
				opacity: 0.0,
				blur:    1.25,
			},
		}
	}
}

/// An explicit effect whose owner has not published its shaped text yet.
enum PendingCapture {
	Values(Vec<gfx::GlyphEffect>),
	Reveal(GlyphReveal),
	Decode(GlyphDecode),
	TailReveal {
		floor:     usize,
		options:   GlyphReveal,
		prev_born: Vec<f64>,
	},
}

/// A document's glyph effects: the extension instance holds every owner's
/// entry, detached-subtree records and CSS owners, and tracks each node it
/// holds state for, so removal releases it.
struct Glyphs {
	/// Its extension id.
	id:                 ExtensionId,
	/// Effect owners and what they apply.
	entries:            HashMap<NodeId, Entry>,
	/// Bumped whenever a node without an entry gains one or a live subtree
	/// lands under another parent than it left ([`Self::attached`]): a
	/// [`SpanMemo`] resolved under another value may name the wrong owner.
	/// Dropped entries need no bump: a memo whose owner lost its entry
	/// resolves again, and no other memo's owner changes.
	owners:             u64,
	/// Live detached subtrees and the parent each left.
	left:               HashMap<NodeId, NodeId>,
	/// How many entries are timed ([`Entry::timed`]).
	active:             usize,
	/// Tick scratch is retained rather than allocating every frame.
	dirty:              Vec<NodeId>,
	/// Explicit effects waiting for the owner's next layout.
	captures:           HashMap<NodeId, PendingCapture>,
	/// Replacements waiting for the next layout to publish their new glyphs.
	morphs:             HashMap<NodeId, PendingMorph>,
	/// Sparse CSS owners registered by style finalization.
	css_nodes:          HashSet<NodeId>,
	/// CSS owners selecting reveal, which starts on flush.
	css_reveals:        HashSet<NodeId>,
	/// CSS owners selecting decode, which starts on flush and on text change.
	css_decodes:        HashSet<NodeId>,
	/// CSS decode owners whose initial one-shot decode has already started.
	css_decoded:        HashSet<NodeId>,
	/// CSS owners dirty since publication; `true` if the latest style cleared
	/// the effect.
	css_dirty:          HashMap<NodeId, bool>,
	/// Published document geometry and text at the last CSS publication.
	css_layout:         [u64; 2],
	/// Reduced motion at the last CSS publication.
	css_reduced:        bool,
	/// Where owners sit for paint's queries, rebuilt lazily (see [`Reach`]).
	reach:              RefCell<Reach>,
	/// Text replacements that requested pending style resolution.
	#[cfg(test)]
	forced_resolutions: std::cell::Cell<usize>,
	/// Glyph layout fingerprints computed, even if they matched the old one.
	#[cfg(test)]
	fingerprints:       std::cell::Cell<usize>,
}

impl Glyphs {
	/// No owners yet.
	fn new(id: ExtensionId) -> Self {
		Self {
			id,
			entries: HashMap::default(),
			owners: 0,
			left: HashMap::default(),
			active: 0,
			dirty: Vec::new(),
			captures: HashMap::default(),
			morphs: HashMap::default(),
			css_nodes: HashSet::default(),
			css_reveals: HashSet::default(),
			css_decodes: HashSet::default(),
			css_decoded: HashSet::default(),
			css_dirty: HashMap::default(),
			css_layout: [0; 2],
			css_reduced: false,
			reach: RefCell::default(),
			#[cfg(test)]
			forced_resolutions: std::cell::Cell::new(0),
			#[cfg(test)]
			fingerprints: std::cell::Cell::new(0),
		}
	}

	/// Sets `node`'s entry, replacing the one it had.
	fn insert(&mut self, node: NodeId, entry: Entry) {
		let timed = entry.timed();
		let reach = (entry.snapshot.anchor, entry.enabled());
		if let Some(old) = self.entries.insert(node, entry) {
			self.active -= usize::from(old.timed());
			if reach != (old.snapshot.anchor, old.enabled()) {
				self.unreach();
			}
		} else {
			self.reowned();
			self.unreach();
		}
		self.active += usize::from(timed);
	}

	/// Sets `node`'s entry and tracks `node` while it holds state for it.
	fn hold(&mut self, doc: &mut Document, node: NodeId, entry: Entry) {
		self.insert(node, entry);
		doc.track_extension(self.id, node);
	}

	/// Drops `node`'s pending or published effect; whether there was one.
	fn remove(&mut self, node: NodeId) -> bool {
		let queued = self.morphs.remove(&node).is_some() || self.captures.remove(&node).is_some();
		let Some(entry) = self.entries.remove(&node) else {
			return queued;
		};
		self.active -= usize::from(entry.timed());
		self.unreach();
		true
	}

	/// Notes `node` linked under `parent`. Text in it may have another owner
	/// only when it left another parent: moving is the only way a span's
	/// ancestors change, a subtree linked for the first time has never been
	/// painted, and a removed node's id is never reused.
	fn attached(&mut self, node: NodeId, parent: NodeId) {
		if self.left.remove(&node).is_some_and(|left| left != parent) {
			self.reowned();
		}
	}

	/// Invalidates every [`SpanMemo`].
	const fn reowned(&mut self) {
		self.owners = self.owners.wrapping_add(1);
	}

	/// Releases everything held for removed `node`.
	fn freed(&mut self, node: NodeId) {
		self.remove(node);
		self.left.remove(&node);
		self.css_nodes.remove(&node);
		self.css_reveals.remove(&node);
		self.css_decodes.remove(&node);
		self.css_decoded.remove(&node);
		self.css_dirty.remove(&node);
	}

	/// Drops [`Reach`]: owners or the tree changed.
	fn unreach(&mut self) {
		self.reach.get_mut().built = false;
	}

	/// The current [`Reach`], rebuilt first when stale; `None` without owners.
	fn reach(&self, doc: &Document) -> Option<Ref<'_, Reach>> {
		if self.entries.is_empty() {
			return None;
		}
		let cached = self.reach.borrow();
		if cached.built {
			return Some(cached);
		}
		drop(cached);
		self.reach.borrow_mut().build(doc, &self.entries);
		Some(self.reach.borrow())
	}

	/// The nearest inclusive ancestor of `span` with an entry: its entry alone
	/// applies to the span's glyphs, enabled or not.
	fn owner_of(&self, doc: &Document, span: NodeId) -> Option<NodeId> {
		if self.entries.is_empty() {
			return None;
		}
		doc.inclusive_ancestors(span)
			.find(|node| self.entries.contains_key(node))
	}

	/// The entry applying to `span`'s glyphs.
	#[cfg(test)]
	fn owner(&self, doc: &Document, span: NodeId) -> Option<&Entry> {
		self.entries.get(&self.owner_of(doc, span)?)
	}

	/// The entry applying to `span`'s glyphs, resolving its owner again only
	/// when the span or the owners changed or the owner lost its entry since
	/// `memo` was taken.
	fn memo_owner<'a>(
		&'a self,
		doc: &Document,
		span: NodeId,
		memo: &mut SpanMemo,
	) -> Option<&'a Entry> {
		if self.entries.is_empty() {
			return None;
		}
		let key = Some((self.id, span, self.owners));
		if memo.key == key {
			let owner = memo.node?;
			if let Some(entry) = self.entries.get(&owner) {
				return Some(entry);
			}
		}
		*memo = SpanMemo { key, node: self.owner_of(doc, span) };
		self.entries.get(&memo.node?)
	}

	/// Advances timed motion to the document clock.
	fn advance(&mut self, doc: &mut Document, exact: bool) {
		if self.active == 0 {
			return;
		}
		let mut dirty = std::mem::take(&mut self.dirty);
		let reduced = doc.reduced_motion;
		let mut completed = 0;
		self.entries.retain(|&node, entry| {
			if !entry.timed() {
				return true;
			}
			let Some(motion) = &mut entry.motion else {
				return true;
			};
			let capped = if exact {
				None
			} else {
				doc.capped_extension_time(node, motion.start)
			};
			let now = capped.unwrap_or(doc.now);
			if capped.is_some() && now <= motion.last && !reduced {
				return true;
			}
			let finished = reduced || now - motion.start >= motion.end(&entry.snapshot);
			if motion.last != now || finished {
				dirty.push(node);
				motion.last = now;
			}
			if finished {
				completed += 1;
			}
			!finished
		});
		self.active -= completed;
		if completed > 0 {
			self.unreach();
		}
		for &node in &dirty {
			invalidate(doc, node);
		}
		dirty.clear();
		self.dirty = dirty;
	}

	/// An unlaid-out owner cannot map slots yet. Track it just like a
	/// morph, so replacement, cancellation and removal release the request.
	fn queue(&mut self, doc: &mut Document, node: NodeId, capture: PendingCapture) {
		self.remove(node);
		self.captures.insert(node, capture);
		doc.track_extension(self.id, node);
	}

	fn publish_captures(&mut self, doc: &mut Document) {
		if self.captures.is_empty() {
			return;
		}
		let mut captures = std::mem::take(&mut self.captures);
		for (node, capture) in captures.drain() {
			match capture {
				PendingCapture::Values(values) => self.apply_values(doc, node, &values),
				PendingCapture::Reveal(options) => self.reveal(doc, node, options),
				PendingCapture::Decode(options) => self.decode(doc, node, options),
				PendingCapture::TailReveal { floor, options, prev_born } => {
					self.reveal_tail(doc, node, floor, options, prev_born);
				},
			}
		}
		self.captures = captures;
	}

	fn apply_values(&mut self, doc: &mut Document, node: NodeId, effects: &[gfx::GlyphEffect]) {
		let snapshot = doc.capture_glyphs(node);
		let values = snapshot
			.clusters
			.iter()
			.map(|c| effects.get(c.first).copied().unwrap_or_default())
			.collect();
		self.hold(doc, node, Entry {
			snapshot,
			values,
			motion: None,
			margin_cache: std::cell::Cell::new(None),
		});
		invalidate(doc, node);
	}

	fn reveal(&mut self, doc: &mut Document, node: NodeId, options: GlyphReveal) {
		if doc.reduced_motion {
			return;
		}
		let snapshot = doc.capture_glyphs(node);
		let motion = Motion {
			start:    doc.now,
			duration: millis(options.duration_ms),
			stagger:  millis(options.stagger_ms),
			last:     doc.now,
			kind:     MotionKind::Reveal(options.from),
			ghosts:   RefCell::default(),
			css:      None,
		};
		if motion.count(&snapshot) == 0 || motion.end(&snapshot) == 0.0 {
			return;
		}
		self.hold(doc, node, Entry {
			snapshot,
			values: Vec::new(),
			motion: Some(motion),
			margin_cache: std::cell::Cell::new(None),
		});
		invalidate(doc, node);
	}

	fn decode(&mut self, doc: &mut Document, node: NodeId, options: GlyphDecode) {
		if doc.reduced_motion {
			return;
		}
		let snapshot = doc.capture_glyphs(node);
		let motion = Motion {
			start:    doc.now,
			duration: millis(options.duration_ms),
			stagger:  millis(options.stagger_ms),
			last:     doc.now,
			kind:     MotionKind::Decode {
				from:           options.from,
				settled_prefix: 0,
				pool:           RefCell::default(),
			},
			ghosts:   RefCell::default(),
			css:      None,
		};
		if motion.count(&snapshot) == 0 || motion.end(&snapshot) == 0.0 {
			return;
		}
		self.hold(doc, node, Entry {
			snapshot,
			values: Vec::new(),
			motion: Some(motion),
			margin_cache: std::cell::Cell::new(None),
		});
		invalidate(doc, node);
	}

	/// Reveals clusters past `floor` while preserving any in-flight birth times
	/// from `prev_born` so streaming appends smoothly blur-resolve only the tail.
	fn reveal_tail(
		&mut self,
		doc: &mut Document,
		node: NodeId,
		floor: usize,
		options: GlyphReveal,
		prev_born: Vec<f64>,
	) {
		if doc.reduced_motion {
			return;
		}
		let duration = millis(options.duration_ms);
		let stagger = millis(options.stagger_ms);
		if duration <= 0.0 {
			return;
		}
		let snapshot = doc.capture_glyphs(node);
		let total = snapshot.clusters.len();
		if total == 0 {
			return;
		}
		let cutoff = floor.min(total);
		let mut born = Vec::with_capacity(total);
		let mut max_end = doc.now;
		for i in 0..total {
			let b = if i < cutoff {
				prev_born.get(i).copied().unwrap_or(f64::NEG_INFINITY)
			} else if let Some(&existing) = prev_born.get(i) {
				existing
			} else {
				doc.now + stagger * (i - cutoff) as f64
			};
			if b.is_finite() {
				max_end = max_end.max(b + duration);
			}
			born.push(b);
		}
		let end_ms = max_end - doc.now;
		if end_ms <= 0.0 {
			return;
		}
		let motion = Motion {
			start:    doc.now,
			duration,
			stagger,
			last:     doc.now,
			kind:     MotionKind::TailReveal { from: options.from, born, end_ms },
			ghosts:   RefCell::default(),
			css:      None,
		};
		self.hold(doc, node, Entry {
			snapshot,
			values: Vec::new(),
			motion: Some(motion),
			margin_cache: std::cell::Cell::new(None),
		});
		invalidate(doc, node);
	}

	/// Captures queued replacements against the layout just published.
	fn publish_morphs(&mut self, doc: &mut Document) {
		if self.morphs.is_empty() {
			return;
		}
		let mut morphs = std::mem::take(&mut self.morphs);
		for (target, morph) in morphs.drain() {
			if !doc.reduced_motion
				&& doc.contains(target)
				&& let Some(entry) = morph.publish(self, doc, target)
			{
				self.hold(doc, target, entry);
				invalidate(doc, target);
			}
		}
		self.morphs = morphs;
	}

	/// Records what a CSS capture reads, after its cheap revision key changed.
	#[cfg_attr(not(test), expect(clippy::unused_self, reason = "counts work in tests"))]
	fn fingerprint(&self, doc: &Document, target: NodeId) -> u64 {
		#[cfg(test)]
		self.fingerprints.set(self.fingerprints.get() + 1);
		text_layout(doc, target)
	}

	/// Publishes CSS-driven glyph state after layout: new reveals, dirty CSS
	/// registrations and retained effect entries.
	fn css_tick(&mut self, doc: &mut Document) {
		if self.css_nodes.is_empty() {
			return;
		}
		let reduced = doc.reduced_motion;
		let layout = revisions(doc, doc.root());
		let layout_changed = self.css_layout != layout;
		let preference_changed = self.css_reduced != reduced;
		if self.css_dirty.is_empty() && !layout_changed && !preference_changed {
			return;
		}
		self.css_layout = layout;
		self.css_reduced = reduced;
		let mut pending = std::mem::take(&mut self.css_dirty);
		let mut entries = std::mem::take(&mut self.entries);
		let mut dirty = std::mem::take(&mut self.dirty);
		let held = entries.len();
		let can_start = |entries: &HashMap<NodeId, Entry>, node| {
			!entries.contains_key(&node)
				&& (layout_changed || preference_changed || pending.contains_key(&node))
		};
		if !reduced
			&& (self
				.css_reveals
				.iter()
				.any(|&node| can_start(&entries, node))
				|| self.css_decodes.iter().any(|&node| {
					can_start(&entries, node) && !self.css_decoded.contains(&node)
				}))
		{
			// Keep the registration scan's insertion order when starting reveals
			// and decodes: the entry table is also the paint order of retained
			// exits and scramble overlays.
			for &node in &self.css_nodes {
				let is_reveal = self.css_reveals.contains(&node);
				let is_decode =
					self.css_decodes.contains(&node) && !self.css_decoded.contains(&node);
				if (!is_reveal && !is_decode) || !can_start(&entries, node) {
					continue;
				}
				let mut config = css_config(doc, node, false, 1.0);
				config.stamp = TextStamp::of(doc, node, layout[0]);
				config.fingerprint = self.fingerprint(doc, node);
				let snapshot = doc.capture_glyphs(node);
				if is_decode {
					self.css_decoded.insert(node);
					if config.progress.is_none() && config.duration <= 0.0 {
						continue;
					}
					entries.insert(node, Entry {
						snapshot,
						values: Vec::new(),
						margin_cache: std::cell::Cell::new(None),
						motion: Some(Motion {
							start:    doc.now,
							duration: config.duration,
							stagger:  0.0,
							last:     doc.now,
							kind:     MotionKind::Decode {
								from:           config.from,
								settled_prefix: 0,
								pool:           RefCell::default(),
							},
							ghosts:   RefCell::default(),
							css:      Some(config),
						}),
					});
				} else {
					entries.insert(node, Entry {
						snapshot,
						values: Vec::new(),
						margin_cache: std::cell::Cell::new(None),
						motion: Some(Motion {
							start:    doc.now,
							duration: config.duration,
							stagger:  0.0,
							last:     doc.now,
							kind:     MotionKind::Reveal(config.from),
							ghosts:   RefCell::default(),
							css:      Some(config),
						}),
					});
				}
				dirty.push(node);
			}
		}
		for (&node, &cleared) in &pending {
			if cleared {
				self.css_nodes.remove(&node);
			}
		}
		let mut reach_changed = entries.len() != held;
		if reach_changed {
			self.reowned();
		}
		let mut active = 0;
		entries.retain(|&target, entry| {
			let Some(previous) = entry.motion.as_ref().and_then(|motion| motion.css.as_ref()) else {
				active += usize::from(entry.timed());
				return true;
			};
			let owner = previous.owner;
			if reduced || !doc.contains(target) || !doc.contains(owner) {
				reach_changed = true;
				dirty.push(target);
				return false;
			}
			let size = owner_size(doc, owner);
			let styled = pending.contains_key(&owner) || size != previous.size;
			let stamp = if layout_changed {
				TextStamp::of(doc, target, layout[0])
			} else {
				previous.stamp
			};
			if !styled && stamp == previous.stamp {
				active += usize::from(entry.timed());
				return true;
			}
			let mut config = if styled {
				css_config(doc, owner, previous.progress.is_some(), previous.direction)
			} else {
				*previous
			};
			if config.mode != previous.mode
				|| (!matches!(config.mode, TextEffect::Reveal | TextEffect::Decode)
					&& config.progress == Some(1.0))
			{
				reach_changed = true;
				dirty.push(target);
				return false;
			}
			config.stamp = previous.stamp;
			config.fingerprint = previous.fingerprint;
			let changed = config != (CssMotion { size, ..*previous });
			config.stamp = stamp;
			if stamp != previous.stamp {
				config.fingerprint = self.fingerprint(doc, target);
			}
			let recapture = config.fingerprint != previous.fingerprint;
			let updated = config != *previous;
			let reach = (entry.snapshot.anchor, entry.enabled());
			if recapture {
				entry.snapshot = doc.capture_glyphs(target);
				if let Some(Motion {
					kind: MotionKind::Morph { old, live, matched, used, .. }, ..
				}) = &mut entry.motion
				{
					(*matched, *used) =
						match_morph(old, *live, &entry.snapshot, config.mode == TextEffect::Numeric);
				}
			}
			if changed || recapture {
				apply_css(entry, config);
				dirty.push(target);
				reach_changed |= reach != (entry.snapshot.anchor, entry.enabled());
			} else if updated && let Some(motion) = &mut entry.motion {
				motion.css = Some(config);
			}
			active += usize::from(entry.timed());
			true
		});
		self.active = active;
		self.entries = entries;
		if reach_changed {
			self.unreach();
		}
		for &node in &dirty {
			invalidate(doc, node);
		}
		dirty.clear();
		pending.clear();
		self.dirty = dirty;
		self.css_dirty = pending;
	}
}

impl ElementExtension for Glyphs {
	/// Registers CSS owners without scanning the document or allocating on
	/// the default path. Tracks every node the state holds.
	fn style_changed(
		&mut self,
		_doc: &mut Document,
		node: NodeId,
		style: &ComputedStyle,
	) -> Interest {
		let mode = text_effect(style);
		if mode != TextEffect::None || self.css_nodes.contains(&node) {
			self.css_nodes.insert(node);
			if mode == TextEffect::Reveal {
				self.css_reveals.insert(node);
			} else {
				self.css_reveals.remove(&node);
			}
			if mode == TextEffect::Decode {
				self.css_decodes.insert(node);
			} else {
				self.css_decodes.remove(&node);
				self.css_decoded.remove(&node);
			}
			self.css_dirty.insert(node, mode == TextEffect::None);
			return Interest::Track;
		}
		if self.entries.contains_key(&node) || self.left.contains_key(&node) {
			Interest::Track
		} else {
			Interest::Ignore
		}
	}

	fn tick(&mut self, doc: &mut Document) {
		self.advance(doc, false);
	}

	fn flushed(&mut self, doc: &mut Document) {
		self.publish_captures(doc);
		self.publish_morphs(doc);
		self.css_tick(doc);
	}

	fn seek(&mut self, doc: &mut Document, ms: f64) {
		for entry in self.entries.values_mut() {
			if let Some(motion) = &mut entry.motion {
				motion.start = doc.now - millis(ms);
				motion.last = f64::NAN;
			}
		}
		self.advance(doc, true);
	}

	fn active(&self, _doc: &Document) -> bool {
		self.active != 0 || !self.morphs.is_empty() || !self.captures.is_empty()
	}

	fn motion_due(&self, doc: &Document) -> Option<f64> {
		let pending = !self.morphs.is_empty() || !self.captures.is_empty();
		let pending = pending.then(|| doc.next_extension_sample(None));
		if self.active == 0 {
			return pending;
		}
		self
			.entries
			.iter()
			.filter(|(_, entry)| entry.timed())
			.map(|(&node, entry)| {
				doc.next_extension_sample(entry.motion.as_ref().map(|m| (node, m.start)))
			})
			.chain(pending)
			.reduce(f64::min)
	}

	fn removed(&mut self, _doc: &mut Document, node: NodeId) {
		self.freed(node);
	}

	fn reaches(&self) -> bool {
		!self.entries.is_empty() || !self.morphs.is_empty()
	}

	fn visit_timed_paint(&self, visit: &mut dyn FnMut(NodeId, NodeId)) {
		if self.active != 0 {
			for (&owner, entry) in &self.entries {
				if entry.timed() {
					visit(owner, entry.snapshot.anchor);
				}
			}
		}
	}

	/// Culling must not discard ink transformed outside ordinary text
	/// bounds: whether `node` is inside, above or anchors an enabled owner.
	fn affects_subtree(&self, doc: &Document, node: NodeId) -> bool {
		self.reach(doc).is_some_and(|cached| {
			cached.affected && cached.marks.get(&node).is_some_and(|mark| mark.affected)
		})
	}

	/// Finite conservative capture ink in `node`'s local coordinates.
	/// Ordinary text bounds alone miss moved/blurred glyphs and old runs
	/// after replacement.
	fn ink_reach(&self, doc: &Document, node: NodeId, base: gfx::Rect) -> gfx::Rect {
		let Some(cached) = self.reach(doc) else {
			return base;
		};
		let Some(mark) = cached.marks.get(&node) else {
			return base;
		};
		// Owners at or above `node`, nearest first.
		let mut over: SmallVec<[NodeId; 4]> = SmallVec::new();
		let mut at = mark.inner;
		while let Some(owner) = at {
			over.push(owner);
			at = doc
				.parent(owner)
				.and_then(|parent| cached.marks.get(&parent)?.inner);
		}
		let mut bounds = base;
		let mut margin = 0.0_f32;
		let finite = |value: f32| if value.is_finite() { value } else { 0.0 };
		for (&target, entry) in &self.entries {
			let inside = cached.above.contains(&(node, target));
			if !inside && !over.contains(&target) {
				continue;
			}
			let now = entry.paint_time(doc, target);
			if inside {
				let now_bits = now.to_bits();
				let doc_gen = doc.generation();
				let cached_margin = entry
					.margin_cache
					.get()
					.filter(|&(t, g, _)| t == now_bits && g == doc_gen)
					.map(|(_, _, m)| m);
				let entry_margin = cached_margin.unwrap_or_else(|| {
					let mut m = 0.0_f32;
					for (ci, cluster) in entry.snapshot.clusters.iter().enumerate() {
						for (gi, glyph) in cluster.glyphs.iter().enumerate() {
							let effect = entry.sample(ci, gi, now, glyph.at);
							let reach = 64.0_f32.max(glyph.size * 2.0);
							let scale = finite(effect.scale[0])
								.abs()
								.max(finite(effect.scale[1]).abs());
							let travel = finite(effect.offset[0])
								.abs()
								.max(finite(effect.offset[1]).abs());
							m = m.max(
								travel
									+ reach * (scale - 1.0).max(0.0)
									+ 3.0 * finite(effect.blur).max(0.0),
							);
						}
					}
					entry.margin_cache.set(Some((now_bits, doc_gen, m)));
					m
				});
				margin = margin.max(entry_margin);
			} else {
				for (ci, cluster) in entry.snapshot.clusters.iter().enumerate() {
					// Strictly below the owner, only its clusters under `node`
					// count.
					if !doc
						.inclusive_ancestors(cluster.node)
						.take_while(|&id| id != target)
						.any(|id| id == node)
					{
						continue;
					}
					for (gi, glyph) in cluster.glyphs.iter().enumerate() {
						let effect = entry.sample(ci, gi, now, glyph.at);
						let reach = 64.0_f32.max(glyph.size * 2.0);
						let scale = finite(effect.scale[0])
							.abs()
							.max(finite(effect.scale[1]).abs());
						let travel = finite(effect.offset[0])
							.abs()
							.max(finite(effect.offset[1]).abs());
						margin = margin.max(
							travel + reach * (scale - 1.0).max(0.0) + 3.0 * finite(effect.blur).max(0.0),
						);
					}
				}
			}
			let Some(motion) = &entry.motion else {
				continue;
			};
			let MotionKind::Morph { old, used, offset, scale, blur, .. } = &motion.kind else {
				continue;
			};
			let relative = doc.relative_origin(entry.snapshot.anchor, node);
			for (ci, cluster) in old.clusters.iter().enumerate() {
				if used[ci] {
					continue;
				}
				let t = motion.progress(&entry.snapshot, ci, now);
				if t >= 1.0 {
					continue;
				}
				for glyph in &cluster.glyphs {
					let effect = exit_effect(glyph.effect, *offset, *scale, *blur, t);
					if effect.opacity <= 0.0 {
						continue;
					}
					let scale = finite(effect.scale[0])
						.abs()
						.max(finite(effect.scale[1]).abs());
					let reach =
						64.0_f32.max(glyph.size * 2.0) * scale + 3.0 * finite(effect.blur).max(0.0);
					let x = relative.x + glyph.at.x + finite(effect.offset[0]);
					let y = relative.y + glyph.at.y + finite(effect.offset[1]);
					bounds =
						bounds.union(&gfx::Rect::new(x - reach, y - reach, 2.0 * reach, 2.0 * reach));
				}
			}
		}
		bounds.union(&base.outset(margin))
	}

	/// An IFC's inline paint must run without text of its own while an
	/// enabled owner is anchored there: its old runs still exit.
	fn anchors_inline(&self, _doc: &Document, node: NodeId) -> bool {
		self
			.entries
			.values()
			.any(|entry| entry.enabled() && entry.snapshot.anchor == node)
	}

	/// Computes effects for a shaped run of `span`, whose owner `memo`
	/// retains, retaining the caller's scratch capacity. False is the
	/// unchanged static fast path.
	fn run_effects(
		&self,
		doc: &Document,
		holder: NodeId,
		span: NodeId,
		memo: &mut SpanMemo,
		run: &text::GlyphRun,
		pens: Affine2,
		out: &mut Vec<gfx::GlyphEffect>,
	) -> bool {
		let Some(entry) = self
			.memo_owner(doc, span, memo)
			.filter(|entry| entry.enabled())
		else {
			return false;
		};
		let relative = doc.relative_origin(holder, entry.snapshot.anchor);
		let now = entry.paint_time(doc, memo.node.expect("entry has an owner"));
		out.clear();
		let mut last = None;
		let mut within = 0;
		let mut first = 0;
		for glyph in &run.glyphs {
			let Some(&ci) = entry.snapshot.lookup.get(&(span, glyph.cluster)) else {
				out.push(gfx::GlyphEffect::default());
				continue;
			};
			if last != Some(glyph.cluster) {
				last = Some(glyph.cluster);
				within = 0;
				// One grapheme can span fallback font runs. Find this run's
				// portion rather than restarting at the cluster's first glyph.
				first = entry.snapshot.clusters[ci]
					.glyphs
					.iter()
					.position(|saved| saved.font == run.font && saved.glyph.glyph == glyph.glyph)
					.unwrap_or(0);
			}
			let at = relative + pens.transform_point2(Vec2::new(glyph.x, glyph.y));
			out.push(entry.sample(ci, first + within, now, at));
			within += 1;
		}
		true
	}

	/// Emits retained removed clusters in their anchor's normal scene
	/// transform, clip and opacity context. No raster/image lifetime is
	/// needed.
	fn paint_inline(&self, cx: &mut InlinePaintCx<'_>) {
		let at = cx.origin;
		for (&target, entry) in &self.entries {
			if entry.snapshot.anchor != cx.root {
				continue;
			}
			if cx
				.capture_root
				.is_some_and(|capture| !cx.doc.inclusive_ancestors(target).any(|id| id == capture))
			{
				continue;
			}
			let Some(motion) = &entry.motion else {
				continue;
			};
			match &motion.kind {
				MotionKind::Decode { settled_prefix, pool, .. } => {
					if !entry.enabled() {
						continue;
					}
					paint_decode_scramble(
						cx,
						entry,
						motion,
						target,
						*settled_prefix,
						&mut pool.borrow_mut(),
					);
				},
				MotionKind::Morph { old, used, offset, scale, blur, .. } => {
					let mut scratch = motion.ghosts.borrow_mut();
					let GhostScratch { glyphs, effects, paints } = &mut *scratch;
					glyphs.clear();
					effects.clear();
					let mut paint: Option<&Rc<gfx::Paint>> = None;
					let mut paint_at = at;
					let mut run_keys: Option<(
						(u32, u32, text::GlyphMask, text::TextSnap),
						text::RunGlyphs,
					)> = None;
					let now = entry.paint_time(cx.doc, target);
					for (ci, cluster) in old.clusters.iter().enumerate() {
						if used[ci] {
							continue;
						}
						let t = motion.progress(&entry.snapshot, ci, now);
						if t >= 1.0 {
							continue;
						}
						for captured in &cluster.glyphs {
							let next_at = at + captured.paint_offset;
							if let Some(previous) = paint
								&& (!Rc::ptr_eq(previous, &captured.paint) || paint_at != next_at)
							{
								emit_ghosts(cx.scene, glyphs, effects, previous, paint_at, paints);
								glyphs.clear();
								effects.clear();
							}
							paint = Some(&captured.paint);
							paint_at = next_at;
							let parameters = (
								captured.font,
								captured.size.to_bits(),
								captured.mask,
								captured.text_snap,
							);
							let keys = match run_keys {
								Some((held, keys)) if held == parameters => keys,
								_ => {
									let run = text::GlyphRun {
										font: captured.font,
										size: captured.size,
										..Default::default()
									};
									let keys = text::Paragraph::default().run_glyphs(
										cx.fonts,
										&run,
										captured.mask,
										captured.text_snap,
										cx.scale,
									);
									run_keys = Some((parameters, keys));
									keys
								},
							};
							let effect = exit_effect(captured.effect, *offset, *scale, *blur, t);
							if captured.sideways {
								if let Some(previous) = paint.take() {
									emit_ghosts(cx.scene, glyphs, effects, previous, paint_at, paints);
									glyphs.clear();
									effects.clear();
								}
								let (key, x) = keys.key(&captured.glyph, 0.0);
								let p = at + captured.at;
								let reach = captured.size
									* effect.scale.x.abs().max(effect.scale.y.abs()).max(1.0)
									* 2.0 + effect.blur * 3.0
									+ effect.offset.length();
								let mut layer = gfx::Layer::new(gfx::Rect::new(
									-reach,
									-reach,
									2.0 * reach,
									2.0 * reach,
								));
								layer.transform = Mat4::from_cols(
									Vec4::Y,
									-Vec4::X,
									Vec4::Z,
									p.extend(0.0).extend(1.0),
								);
								layer.raster_scale = Some(cx.scale);
								layer.raster_offset = Some(Vec2::ZERO);
								cx.scene.push_layer(layer);
								let glyph = gfx::GlyphInstance {
									key: gfx::GlyphKey(key.0),
									x:   x / cx.scale,
									y:   0.0,
								};
								let paint = captured.paint.clockwise_local(next_at - p);
								cx.scene
									.glyphs_effects(&[glyph], &[effect.clockwise_local()], &paint);
								cx.scene.pop_layer();
								continue;
							}
							let (key, x) = keys.key(
								&captured.glyph,
								(at.x + captured.at.x) * cx.scale + cx.offset[0],
							);
							glyphs.push(gfx::GlyphInstance {
								key: gfx::GlyphKey(key.0),
								x:   (x - cx.offset[0]) / cx.scale,
								y:   cx.snap_y(at.y + captured.at.y),
							});
							effects.push(effect);
						}
					}
					if let Some(paint) = paint {
						emit_ghosts(cx.scene, glyphs, effects, paint, paint_at, paints);
					}
				},
				MotionKind::Reveal(_) | MotionKind::TailReveal { .. } => {},
			}
		}
	}

	fn linked(&mut self, _doc: &mut Document, node: NodeId, parent: NodeId) {
		self.unreach();
		self.attached(node, parent);
	}

	/// Notes a live subtree leaving `parent` ([`Document::detach`],
	/// [`Document::lift`]) until it is linked again, tracking it so removal
	/// drops the note.
	fn unlinked(&mut self, doc: &mut Document, node: NodeId, parent: NodeId, live: bool) {
		self.unreach();
		if live {
			self.left.insert(node, parent);
			doc.track_extension(self.id, node);
		}
	}

	/// A normal text mutation invalidates the captured shaped-slot mappings.
	fn text_changed(&mut self, doc: &mut Document, node: NodeId) {
		let mut at = Some(node);
		while let Some(id) = at {
			at = doc.parent(id);
			if self.remove(id) {
				invalidate(doc, id);
			}
		}
	}

	fn replace_text(&self) -> Option<stencil_ui::ReplaceText> {
		Some(css_set_text::<false>)
	}

	fn replace_frame_text(&self) -> Option<stencil_ui::ReplaceText> {
		Some(css_set_text::<true>)
	}
}

/// Where owners sit relative to every node they touch, so paint's
/// `affects_subtree` (per box) and `ink_reach` (per box's ink) are probes
/// rather than ancestor walks per owner. Rebuilt on the first query after
/// owners or the tree change ([`Glyphs::unreach`]); a build visits only
/// owners' subtrees and ancestor chains.
#[derive(Default)]
struct Reach {
	/// Whether the rest still describes the owners and the tree.
	built:    bool,
	/// Whether any owner is enabled: without one no mark is affected, and
	/// culling asks about every painted box.
	affected: bool,
	/// Every node at, inside or above an owner, and enabled owners' anchors;
	/// absent nodes are untouched by effects.
	marks:    HashMap<NodeId, Mark>,
	/// `(node, owner)` for each inclusive ancestor `node` of each owner.
	above:    HashSet<(NodeId, NodeId)>,
	/// Retained traversal scratch: a node and its nearest owner.
	stack:    Vec<(NodeId, NodeId)>,
}

/// What [`Reach`] knows about a node.
#[derive(Clone, Copy, Default)]
struct Mark {
	/// The nearest inclusive ancestor owning an entry, enabled or not.
	inner:    Option<NodeId>,
	/// At, inside or above an enabled owner, or anchoring one: culling it
	/// would drop the owner's displaced ink.
	affected: bool,
}

impl Reach {
	/// Describes `entries` in `doc`.
	fn build(&mut self, doc: &Document, entries: &HashMap<NodeId, Entry>) {
		self.marks.clear();
		self.above.clear();
		self.affected = false;
		for (&target, entry) in entries {
			let enabled = entry.enabled();
			self.affected |= enabled;
			if enabled {
				self
					.marks
					.entry(entry.snapshot.anchor)
					.or_default()
					.affected = true;
			}
			if !doc.contains(target) {
				continue;
			}
			for id in doc.inclusive_ancestors(target) {
				self.above.insert((id, target));
				self.marks.entry(id).or_default().affected |= enabled;
			}
			self.stack.push((target, target));
			while let Some((node, owner)) = self.stack.pop() {
				let mark = self.marks.entry(node).or_default();
				mark.inner = Some(owner);
				mark.affected |= enabled;
				for &child in doc.children(node) {
					let nearest = if entries.contains_key(&child) {
						child
					} else {
						owner
					};
					self.stack.push((child, nearest));
				}
			}
		}
		self.built = true;
	}
}

/// Layout and text revisions, independently of where the box is painted.
fn revisions(doc: &Document, node: NodeId) -> [u64; 2] {
	[doc.layout_revision(node), doc.text_revision(node)]
}

/// Cheap key for the inputs to [`text_layout`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TextStamp {
	/// Revisions of the animated DOM subtree.
	target:   [u64; 2],
	/// A boxless target's paragraph is laid out with its siblings.
	holder:   Option<(NodeId, [u64; 2])>,
	/// An out-of-flow descendant can be positioned outside this subtree.
	external: u64,
}

impl TextStamp {
	fn of(doc: &Document, target: NodeId, document_layout: u64) -> Self {
		let holder = if doc.node(target).layout().has_box {
			None
		} else {
			layout::layout_parent(doc, target)
		};
		let escaped = doc
			.node(holder.unwrap_or(target))
			.layout()
			.has_out_of_flow_descendants();
		Self {
			target:   revisions(doc, target),
			holder:   holder.map(|holder| (holder, revisions(doc, holder))),
			external: if escaped { document_layout } else { 0 },
		}
	}
}

/// The CSS configuration of an entry's motion.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CssMotion {
	/// The element selecting the effect.
	owner:       NodeId,
	/// The effect it selects.
	mode:        TextEffect,
	/// None uses the automatic text-duration clock; Some uses CSS progress.
	progress:    Option<f32>,
	/// Stagger as a fraction of the whole run.
	stagger:     f32,
	/// Where arriving clusters start from.
	from:        gfx::GlyphEffect,
	/// The automatic clock's duration in ms.
	duration:    f64,
	/// The target revisions at which the fingerprint was computed.
	stamp:       TextStamp,
	/// [`text_layout`] of the entry's target when its snapshot was captured.
	fingerprint: u64,
	/// The owner's box resolves percentage offsets and blur.
	size:        Size,
	/// Numeric roll direction: 1 rolls up, -1 down.
	direction:   f32,
}

/// The CSS owner chosen while resolving a text replacement.
#[derive(Clone, Copy)]
struct PendingCss {
	owner:      NodeId,
	mode:       TextEffect,
	controlled: bool,
}

impl PendingCss {
	fn of(doc: &Document, node: NodeId) -> Option<Self> {
		let owner = css_owner(doc, node)?;
		let mode = text_effect(&doc.node(owner).style().computed);
		if !matches!(mode, TextEffect::Morph | TextEffect::Numeric | TextEffect::Decode) {
			return None;
		}
		let controlled = css_controlled(doc, owner, css_progress(doc, owner));
		Some(Self { owner, mode, controlled })
	}
}

/// What drives a queued replacement.
#[derive(Clone, Copy)]
enum MorphDrive {
	Programmatic(GlyphTransition),
	/// `None` for a frame label whose owner is chosen after the cascade.
	Css(Option<PendingCss>),
}

/// Compare a roll's final value to what was actually displayed, not a
/// superseded write in the same frame. Keep integer comparisons exact.
#[derive(Clone, Copy)]
enum Roll {
	Integer(Option<i64>, i64),
	Css(Option<f64>, Option<f64>),
}

impl Roll {
	fn retarget(self, previous: Option<Self>) -> Self {
		match (previous, self) {
			(Some(Self::Integer(old, _)), Self::Integer(_, value)) => Self::Integer(old, value),
			(Some(Self::Css(old, _)), Self::Css(_, value)) => Self::Css(old, value),
			_ => self,
		}
	}

	fn direction(self) -> f32 {
		match self {
			Self::Integer(Some(old), new) if new < old => -1.0,
			Self::Css(Some(old), Some(new)) if new < old => -1.0,
			_ => 1.0,
		}
	}
}

/// Old presentation retained until the replacement text is shaped.
struct PendingMorph {
	old:     GlyphSnapshot,
	origin:  Vec2,
	live:    usize,
	start:   f64,
	numeric: Option<Roll>,
	drive:   MorphDrive,
}

impl PendingMorph {
	fn publish(mut self, glyphs: &Glyphs, doc: &mut Document, target: NodeId) -> Option<Entry> {
		let (mut css, duration, stagger, mut offset, scale, blur) = match self.drive {
			MorphDrive::Programmatic(options) => (
				None,
				millis(options.duration_ms),
				millis(options.stagger_ms),
				options.offset,
				Vec2::ONE,
				options.blur,
			),
			MorphDrive::Css(pending) => {
				let pending = if let Some(css) = pending {
					css
				} else {
					let css = PendingCss::of(doc, target)?;
					if css.mode != TextEffect::Numeric {
						self.numeric = None;
					}
					css
				};
				if !doc.contains(pending.owner) {
					return None;
				}
				let css = css_config(
					doc,
					pending.owner,
					pending.controlled,
					self.numeric.map_or(1.0, Roll::direction),
				);
				if css.mode != pending.mode
					|| css.progress == Some(1.0)
					|| (css.progress.is_none() && doc.now - self.start >= css.duration)
				{
					return None;
				}
				(Some(css), css.duration, 0.0, css.from.offset, css.from.scale, css.from.blur)
			},
		};
		let snapshot = doc.capture_glyphs(target);
		let count = snapshot.clusters.len().max(self.old.clusters.len());
		if count == 0
			|| (css.is_none()
				&& doc.now - self.start >= duration + stagger * count.saturating_sub(1) as f64)
		{
			return None;
		}
		let origin = doc.content_origin(snapshot.anchor);
		// Keep the old presentation in the new anchor's space (e.g. a
		// right-aligned label moves its own box when its width changes).
		let delta = self.origin - origin;
		for glyph in self
			.old
			.clusters
			.iter_mut()
			.flat_map(|cluster| &mut cluster.glyphs)
		{
			glyph.at += delta;
			glyph.paint_offset += delta;
		}
		if let Some(config) = &mut css {
			config.stamp = TextStamp::of(doc, target, doc.layout_revision(doc.root()));
			config.fingerprint = glyphs.fingerprint(doc, target);
			if config.mode == TextEffect::Decode {
				let settled_prefix = self
					.old
					.clusters
					.iter()
					.zip(&snapshot.clusters)
					.take_while(|(a, b)| a.text == b.text)
					.count();
				if settled_prefix >= snapshot.clusters.len() {
					return None;
				}
				let motion = Motion {
					start: self.start,
					duration,
					stagger,
					last: doc.now,
					kind: MotionKind::Decode {
						from: config.from,
						settled_prefix,
						pool: RefCell::default(),
					},
					ghosts: RefCell::default(),
					css,
				};
				return Some(Entry {
					snapshot,
					values: Vec::new(),
					motion: Some(motion),
					margin_cache: std::cell::Cell::new(None),
				});
			}
		}
		let (matched, used) = match_morph(&self.old, self.live, &snapshot, self.numeric.is_some());
		if let Some(roll) = self.numeric {
			offset[1] = numeric_offset(&snapshot, offset[1], roll.direction());
		}
		let motion = Motion {
			start: self.start,
			duration,
			stagger,
			last: doc.now,
			kind: MotionKind::Morph {
				old: self.old,
				live: self.live,
				matched,
				used,
				offset,
				scale,
				blur,
			},
			ghosts: RefCell::default(),
			css,
		};
		Some(Entry {
			snapshot,
			values: Vec::new(),
			motion: Some(motion),
			margin_cache: std::cell::Cell::new(None),
		})
	}
}

/// An owner's state: what its glyphs looked like and what they do.
struct Entry {
	/// Its glyphs as captured.
	snapshot:     GlyphSnapshot,
	/// Static effects per cluster ([`DocumentGlyphEffects::set_glyph_effects`]).
	values:       Vec<gfx::GlyphEffect>,
	/// Its running motion.
	motion:       Option<Motion>,
	/// Per-frame `(now_bits, doc_generation, max_margin)` cache for full-entry
	/// ancestor `ink_reach` queries.
	margin_cache: std::cell::Cell<Option<(u64, u64, f32)>>,
}

/// A running reveal or morph.
struct Motion {
	/// Document ms it started at.
	start:    f64,
	/// Per-cluster duration in ms.
	duration: f64,
	/// Delay between clusters in ms.
	stagger:  f64,
	/// Document ms of the last tick.
	last:     f64,
	/// What moves.
	kind:     MotionKind,
	/// Exit paint scratch.
	ghosts:   RefCell<GhostScratch>,
	/// The CSS driving it, if any.
	css:      Option<CssMotion>,
}

/// High-signal technical ASCII glyph pool used during `decode` scramble waves.
const DECODE_POOL: &str = "#03=:/+";

/// Cached shaped `(font_id, glyph_id)` entries for [`DECODE_POOL`], keyed by
/// `(source_font, size_bits)`, so scramble frames never re-shape per tick.
#[derive(Default)]
struct DecodePool {
	faces: HashMap<(u32, u32), Vec<(u32, u16)>>,
}

impl DecodePool {
	fn glyphs(
		&mut self,
		doc: &Document,
		fonts: &mut text::FontSystem,
		node: NodeId,
		source_font: u32,
		size: f32,
		fallback_glyph: u16,
	) -> &[(u32, u16)] {
		let key = (source_font, size.to_bits());
		self.faces.entry(key).or_insert_with(|| {
			let elem = if doc.node(node).is_text() {
				doc.parent(node).unwrap_or(node)
			} else {
				node
			};
			let mut style = stencil_ui::style::text_style(&doc.node(elem).style().computed);
			style.size = size;
			let para = text::layout(
				fonts,
				&[text::InlineItem::Text { text: DECODE_POOL.to_owned(), style, span: 0 }],
				None,
				&text::ParagraphStyle::default(),
			);
			let mut out = Vec::with_capacity(DECODE_POOL.len());
			if let Some(line) = para.lines.first() {
				for run in &line.runs {
					for g in &run.glyphs {
						if g.glyph != 0 {
							out.push((run.font, g.glyph));
						}
					}
				}
			}
			if out.is_empty() {
				out.push((source_font, fallback_glyph));
			}
			out
		})
	}
}

/// Paints deterministic technical ASCII scramble glyphs for unresolved
/// clusters of a [`MotionKind::Decode`] entry at their exact shaped positions.
fn paint_decode_scramble(
	cx: &mut InlinePaintCx<'_>,
	entry: &Entry,
	motion: &Motion,
	target: NodeId,
	settled_prefix: usize,
	pool: &mut DecodePool,
) {
	let at = cx.origin;
	let now = entry.paint_time(cx.doc, target);
	let mut scratch = motion.ghosts.borrow_mut();
	let GhostScratch { glyphs, effects, paints } = &mut *scratch;
	glyphs.clear();
	effects.clear();
	let mut paint: Option<&Rc<gfx::Paint>> = None;
	let mut paint_at = at;
	let mut run_keys: Option<((u32, u32, text::GlyphMask, text::TextSnap), text::RunGlyphs)> = None;
	for (ci, cluster) in entry.snapshot.clusters.iter().enumerate() {
		if ci < settled_prefix || cluster.text.trim().is_empty() {
			continue;
		}
		let t = motion.progress(&entry.snapshot, ci, now);
		if t >= 0.85 {
			continue;
		}
		let Some(captured) = cluster.glyphs.first() else {
			continue;
		};
		let candidates = pool.glyphs(
			cx.doc,
			cx.fonts,
			cluster.node,
			captured.font,
			captured.size,
			captured.glyph.glyph,
		);
		let step = (t * 7.0).floor() as usize;
		let pick = (ci.wrapping_mul(31) ^ step.wrapping_mul(17) ^ 13) % candidates.len();
		let (font, glyph_id) = candidates[pick];
		let next_at = at + captured.paint_offset;
		if let Some(previous) = paint
			&& (!Rc::ptr_eq(previous, &captured.paint) || paint_at != next_at)
		{
			emit_ghosts(cx.scene, glyphs, effects, previous, paint_at, paints);
			glyphs.clear();
			effects.clear();
		}
		paint = Some(&captured.paint);
		paint_at = next_at;
		let parameters = (font, captured.size.to_bits(), captured.mask, captured.text_snap);
		let keys = match run_keys {
			Some((held, keys)) if held == parameters => keys,
			_ => {
				let run = text::GlyphRun { font, size: captured.size, ..Default::default() };
				let keys = text::Paragraph::default().run_glyphs(
					cx.fonts,
					&run,
					captured.mask,
					captured.text_snap,
					cx.scale,
				);
				run_keys = Some((parameters, keys));
				keys
			},
		};
		// Subtle dim matrix look ahead of the frontier, brightening through the
		// active scramble band and fading crisply as the real glyph resolves.
		let active_lift = (t / 0.14).clamp(0.0, 1.0);
		let fade_out = 1.0 - ((t - 0.68) / 0.17).clamp(0.0, 1.0);
		let opacity = (0.48 + 0.34 * active_lift) * fade_out;
		let effect = gfx::GlyphEffect {
			offset: Vec2::new(0.0, (1.0 - t) * 1.25),
			scale: Vec2::ONE,
			opacity,
			blur: 0.0,
		};
		let (key, x) = keys.key_for(glyph_id, (at.x + captured.at.x) * cx.scale + cx.offset[0]);
		glyphs.push(gfx::GlyphInstance {
			key: gfx::GlyphKey(key.0),
			x:   (x - cx.offset[0]) / cx.scale,
			y:   cx.snap_y(at.y + captured.at.y),
		});
		effects.push(effect);
	}
	if let Some(paint) = paint {
		emit_ghosts(cx.scene, glyphs, effects, paint, paint_at, paints);
	}
}

/// What a [`Motion`] moves.
enum MotionKind {
	/// Clusters resolve from this effect.
	Reveal(gfx::GlyphEffect),
	/// Clusters scramble through technical ASCII glyphs left-to-right before
	/// snapping into the final text.
	Decode {
		from:           gfx::GlyphEffect,
		settled_prefix: usize,
		pool:           RefCell<DecodePool>,
	},
	/// Newly appended clusters resolve from `from` using per-cluster birth timestamps.
	TailReveal {
		from:   gfx::GlyphEffect,
		born:   Vec<f64>,
		end_ms: f64,
	},
	/// Old clusters move to new ones or exit.
	Morph {
		/// The text before the change.
		old:     GlyphSnapshot,
		/// Number of old clusters before appending retained exits.
		live:    usize,
		/// New cluster -> old cluster. Matching sources retain their geometry.
		matched: Vec<Option<usize>>,
		/// Matched old clusters are drawn only through the new run.
		used:    Vec<bool>,
		/// Arrival travel; exits travel the opposite way.
		offset:  Vec2,
		/// Arrival and exit scale.
		scale:   Vec2,
		/// Arrival and exit blur.
		blur:    f32,
	},
}

/// Retained buffers for exiting glyphs.
#[derive(Default)]
struct GhostScratch {
	/// Glyph instances of the current paint.
	glyphs:  Vec<gfx::GlyphInstance>,
	/// Their effects.
	effects: Vec<gfx::GlyphEffect>,
	/// Paints moved to where their glyphs now are.
	paints:  Vec<ShiftedPaint>,
}

/// A captured paint moved to another origin.
struct ShiftedPaint {
	/// The captured paint.
	source: Rc<gfx::Paint>,
	/// Where `paint` lies.
	at:     Vec2,
	/// `source` moved to `at`.
	paint:  gfx::Paint,
}

/// Emits exiting glyphs in `source` painted from `at`.
fn emit_ghosts(
	scene: &mut gfx::Scene,
	glyphs: &[gfx::GlyphInstance],
	effects: &[gfx::GlyphEffect],
	source: &Rc<gfx::Paint>,
	at: Vec2,
	paints: &mut Vec<ShiftedPaint>,
) {
	if matches!(source.as_ref(), gfx::Paint::Solid(_)) {
		scene.glyphs_effects(glyphs, effects, source);
		return;
	}
	let index = paints
		.iter()
		.position(|paint| Rc::ptr_eq(&paint.source, source))
		.unwrap_or_else(|| {
			paints.push(ShiftedPaint {
				source: Rc::clone(source),
				at:     Vec2::ZERO,
				paint:  source.as_ref().clone(),
			});
			paints.len() - 1
		});
	let cached = &mut paints[index];
	let delta = at - cached.at;
	if delta != Vec2::ZERO {
		cached.paint.translate(delta.x, delta.y);
		cached.at = at;
	}
	scene.glyphs_effects(glyphs, effects, &cached.paint);
}

/// Nonnegative finite ms.
const fn millis(value: f64) -> f64 {
	if value.is_finite() {
		value.max(0.0)
	} else {
		0.0
	}
}

/// Smoothed progress at `now` of a span of `duration` starting `delay`
/// after `start`.
fn unit(now: f64, start: f64, duration: f64, delay: f64) -> f32 {
	if duration == 0.0 {
		return if now >= start + delay { 1.0 } else { 0.0 };
	}
	let x = ((now - start - delay) / duration).clamp(0.0, 1.0) as f32;
	// Smooth endpoints; a deterministic closed form makes seeking exact.
	x * x * (3.0 - 2.0 * x)
}

/// `from` to `to` at `t`.
fn lerp(from: gfx::GlyphEffect, to: gfx::GlyphEffect, t: f32) -> gfx::GlyphEffect {
	let mix = |a: f32, b: f32| a + (b - a) * t;
	gfx::GlyphEffect {
		offset:  from.offset.lerp(to.offset, t),
		scale:   from.scale.lerp(to.scale, t),
		opacity: mix(from.opacity, to.opacity),
		blur:    mix(from.blur, to.blur),
	}
}

/// An exiting glyph's `effect` at exit progress `t`.
fn exit_effect(
	mut effect: gfx::GlyphEffect,
	offset: Vec2,
	scale: Vec2,
	blur: f32,
	t: f32,
) -> gfx::GlyphEffect {
	effect.offset -= offset * t;
	effect.scale += (scale - effect.scale) * t;
	effect.opacity *= 1.0 - t;
	effect.blur += blur * t;
	effect
}

impl Motion {
	/// How many clusters move.
	fn count(&self, snapshot: &GlyphSnapshot) -> usize {
		match &self.kind {
			MotionKind::Reveal(_) | MotionKind::Decode { .. } | MotionKind::TailReveal { .. } => {
				snapshot.clusters.len()
			},
			MotionKind::Morph { old, .. } => snapshot.clusters.len().max(old.clusters.len()),
		}
	}

	/// When it ends, in ms after its start.
	fn end(&self, snapshot: &GlyphSnapshot) -> f64 {
		if let MotionKind::TailReveal { end_ms, .. } = &self.kind {
			return *end_ms;
		}
		if self.css.is_some() {
			self.duration
		} else {
			self.duration + self.stagger * self.count(snapshot).saturating_sub(1) as f64
		}
	}

	/// Cluster `cluster`'s progress at `now`.
	fn progress(&self, snapshot: &GlyphSnapshot, cluster: usize, now: f64) -> f32 {
		if let MotionKind::TailReveal { born, .. } = &self.kind {
			let b = born.get(cluster).copied().unwrap_or(f64::NEG_INFINITY);
			if !b.is_finite() {
				return 1.0;
			}
			return unit(now, b, self.duration, 0.0);
		}
		let Some(css) = self.css else {
			return unit(now, self.start, self.duration, self.stagger * cluster as f64);
		};
		let progress = css.progress.unwrap_or_else(|| {
			if self.duration <= 0.0 {
				1.0
			} else {
				((now - self.start) / self.duration).clamp(0.0, 1.0) as f32
			}
		});
		let gaps = self.count(snapshot).saturating_sub(1) as f32;
		// All clusters finish at progress=1, even for long strings. Excess
		// stagger is compressed to leave a nonzero per-cluster reveal window.
		let stagger = css.stagger.min(if gaps == 0.0 { 0.0 } else { 0.95 / gaps });
		let t = ((progress - stagger * cluster as f32) / (1.0 - stagger * gaps)).clamp(0.0, 1.0);
		if css.progress.is_some() {
			t
		} else {
			t * t * (3.0 - 2.0 * t)
		}
	}
}

impl Entry {
	/// Retain the last sampled pose if some other work repaints this scope
	/// between ticks.
	fn paint_time(&self, doc: &Document, owner: NodeId) -> f64 {
		if let Some(motion) = &self.motion
			&& doc.capped_extension_time(owner, motion.start).is_some()
		{
			return motion.last;
		}
		doc.now
	}

	/// Whether the document clock drives it.
	fn timed(&self) -> bool {
		self
			.motion
			.as_ref()
			.is_some_and(|motion| motion.css.is_none_or(|css| css.progress.is_none()))
	}

	/// Whether it changes what its glyphs paint: a finished CSS reveal or
	/// decode does not.
	fn enabled(&self) -> bool {
		!self
			.motion
			.as_ref()
			.and_then(|motion| motion.css)
			.is_some_and(|css| {
				matches!(css.mode, TextEffect::Reveal | TextEffect::Decode)
					&& css.progress == Some(1.0)
			})
	}

	/// The effect of glyph `glyph` of cluster `cluster`, painted at `at`, at
	/// `now`.
	fn sample(&self, cluster: usize, glyph: usize, now: f64, at: Vec2) -> gfx::GlyphEffect {
		let Some(motion) = &self.motion else {
			return self.values.get(cluster).copied().unwrap_or_default();
		};
		let t = motion.progress(&self.snapshot, cluster, now);
		match &motion.kind {
			MotionKind::Reveal(from) => lerp(*from, gfx::GlyphEffect::default(), t),
			MotionKind::Decode { from, settled_prefix, .. } => {
				if cluster < *settled_prefix
					|| t >= 1.0
					|| self
						.snapshot
						.clusters
						.get(cluster)
						.is_some_and(|c| c.text.trim().is_empty())
				{
					gfx::GlyphEffect::default()
				} else {
					let resolve = ((t - 0.72) / 0.28).clamp(0.0, 1.0);
					lerp(*from, gfx::GlyphEffect::default(), resolve)
				}
			},
			MotionKind::TailReveal { from, .. } => {
				if t >= 1.0 {
					gfx::GlyphEffect::default()
				} else {
					lerp(*from, gfx::GlyphEffect::default(), t)
				}
			},
			MotionKind::Morph { old, matched, offset, scale, blur, .. } => {
				if let Some(previous) = matched
					.get(cluster)
					.copied()
					.flatten()
					.and_then(|i| old.clusters[i].glyphs.get(glyph))
				{
					let mut from = previous.effect;
					from.offset += previous.at - at;
					lerp(from, gfx::GlyphEffect::default(), t)
				} else {
					lerp(
						gfx::GlyphEffect {
							offset:  *offset,
							scale:   *scale,
							opacity: 0.0,
							blur:    *blur,
						},
						gfx::GlyphEffect::default(),
						t,
					)
				}
			},
		}
	}
}

/// Glyph effects on a [`Document`] (and on a `Ui`, through its document).
/// Without [`crate::Effects`] they do nothing.
pub trait DocumentGlyphEffects {
	/// Whether this node owns a running glyph reveal, morph or numeric roll.
	/// Static attributes and inherited effects do not count as active motion.
	fn glyph_effects_active(&self, node: NodeId) -> bool;

	/// Sets retained glyph effects in [`Document::glyph_info`] order,
	/// canceling a running glyph motion. Missing entries are identity; excess
	/// entries are ignored. Every glyph in one shaping cluster uses its first
	/// slot's effect. An element applies this to descendant text; nearer
	/// owners override it.
	fn set_glyph_effects(&mut self, node: NodeId, effects: &[gfx::GlyphEffect]);

	/// Removes this owner's programmatic effects and retained exit glyphs.
	/// Ancestor effects and authored CSS become visible again; the node's
	/// text and layout are not changed. Remove the CSS effect class to cancel
	/// an authored reveal instead of overriding it with this API.
	fn clear_glyph_effects(&mut self, node: NodeId);

	/// Resolves each shaping cluster from `options.from` in visual order.
	/// Calling again restarts the reveal. Reduced motion shows the final
	/// text.
	fn reveal_glyphs(&mut self, node: NodeId, options: GlyphReveal);

	/// Sweeps a left-to-right technical ASCII scramble-to-resolve wave across
	/// shaping clusters without per-character DOM nodes or layout shift.
	/// Reduced motion shows the final text immediately.
	fn decode_glyphs(&mut self, node: NodeId, options: GlyphDecode);

	/// Resolves only clusters at or after `floor` from `options.from`, while
	/// preserving in-flight reveal timestamps for earlier clusters so streaming
	/// appends animate only newly arrived glyphs without flickering settled text.
	fn reveal_tail_glyphs(&mut self, node: NodeId, floor: usize, options: GlyphReveal);

	/// Commits text immediately. When layout flushes, shared shaping clusters
	/// move from their old positions and inserted/removed clusters enter/exit
	/// with alpha and blur. Old fonts, paints and glyphs are retained until
	/// completion, including replacement with empty text.
	/// Like `set_text`, this replaces children of an element, not just its
	/// label.
	fn morph_text(&mut self, node: NodeId, text: &str, options: GlyphTransition);

	/// Commits an integer and rolls only changed decimal places. Equal digits
	/// match from the right, so `99 → 100` cannot reuse the wrong place.
	/// Rising values roll up and falling values roll down; signs enter/exit
	/// normally. Use tabular numerals in CSS to keep unchanged columns
	/// horizontally still.
	fn roll_number(&mut self, node: NodeId, value: i64, options: GlyphTransition);
}

impl DocumentGlyphEffects for Document {
	fn glyph_effects_active(&self, node: NodeId) -> bool {
		state(self).is_some_and(|glyphs| {
			if matches!(
				glyphs.captures.get(&node),
				Some(
					PendingCapture::Reveal(_)
						| PendingCapture::Decode(_)
						| PendingCapture::TailReveal { .. }
				)
			) {
				return !self.reduced_motion;
			}
			glyphs.morphs.get(&node).is_some_and(|morph| {
				!self.reduced_motion
					&& match morph.drive {
						MorphDrive::Programmatic(_) | MorphDrive::Css(None) => true,
						MorphDrive::Css(Some(css)) => {
							!css.controlled
								|| (css_progress(self, css.owner) < 1.0
									&& self.anim().running().contains(&css.owner))
						},
					}
			}) || glyphs.entries.get(&node).is_some_and(|entry| {
				entry.timed()
					|| entry
						.motion
						.as_ref()
						.and_then(|motion| motion.css)
						.is_some_and(|css| {
							css.progress.is_some_and(|progress| progress < 1.0)
								&& self.anim().running().contains(&css.owner)
						})
			})
		})
	}

	fn set_glyph_effects(&mut self, node: NodeId, effects: &[gfx::GlyphEffect]) {
		if !self.contains(node) {
			return;
		}
		if effects.is_empty() {
			self.clear_glyph_effects(node);
			return;
		}
		update(self, |glyphs, doc| {
			if doc.needs_flush() && !doc.has_retained_glyph_layout(node) {
				glyphs.queue(doc, node, PendingCapture::Values(effects.to_vec()));
			} else {
				glyphs.morphs.remove(&node);
				glyphs.captures.remove(&node);
				glyphs.apply_values(doc, node, effects);
			}
		});
	}

	fn clear_glyph_effects(&mut self, node: NodeId) {
		update(self, |glyphs, doc| {
			if glyphs.remove(node) {
				if glyphs.css_nodes.contains(&node) {
					glyphs.css_dirty.entry(node).or_insert(false);
				}
				invalidate(doc, node);
			}
		});
	}

	fn reveal_glyphs(&mut self, node: NodeId, options: GlyphReveal) {
		if !self.contains(node) {
			return;
		}
		self.clear_glyph_effects(node);
		if self.reduced_motion {
			return;
		}
		update(self, |glyphs, doc| {
			if doc.needs_flush() && !doc.has_retained_glyph_layout(node) {
				glyphs.queue(doc, node, PendingCapture::Reveal(options));
			} else {
				glyphs.reveal(doc, node, options);
			}
		});
	}

	fn decode_glyphs(&mut self, node: NodeId, options: GlyphDecode) {
		if !self.contains(node) {
			return;
		}
		self.clear_glyph_effects(node);
		if self.reduced_motion {
			return;
		}
		update(self, |glyphs, doc| {
			if doc.needs_flush() && !doc.has_retained_glyph_layout(node) {
				glyphs.queue(doc, node, PendingCapture::Decode(options));
			} else {
				glyphs.decode(doc, node, options);
			}
		});
	}

	fn reveal_tail_glyphs(&mut self, node: NodeId, floor: usize, options: GlyphReveal) {
		if !self.contains(node) || self.reduced_motion {
			return;
		}
		update(self, |glyphs, doc| {
			let prev_born = if let Some(PendingCapture::TailReveal { prev_born, .. }) =
				glyphs.captures.remove(&node)
			{
				prev_born
			} else if let Some(entry) = glyphs.entries.get(&node)
				&& let Some(motion) = &entry.motion
				&& let MotionKind::TailReveal { born, .. } = &motion.kind
			{
				born.clone()
			} else {
				Vec::new()
			};
			if doc.needs_flush() {
				glyphs.queue(doc, node, PendingCapture::TailReveal { floor, options, prev_born });
			} else {
				glyphs.reveal_tail(doc, node, floor, options, prev_born);
			}
		});
	}

	fn morph_text(&mut self, node: NodeId, text: &str, options: GlyphTransition) {
		change_glyph_text(self, node, text, None, MorphDrive::Programmatic(options));
	}

	fn roll_number(&mut self, node: NodeId, value: i64, options: GlyphTransition) {
		let previous = self.text_content(node).parse::<i64>().ok();
		let mut buf = std::fmt::NumBuffer::new();
		change_glyph_text(
			self,
			node,
			value.format_into(&mut buf),
			Some(Roll::Integer(previous, value)),
			MorphDrive::Programmatic(options),
		);
	}
}

/// The document's glyph effects; `None` without [`crate::Effects`] or while
/// one of their hooks runs.
fn state(doc: &Document) -> Option<&Glyphs> {
	doc.extension::<Glyphs>(*EXTENSION.get()?)
}

/// Runs `f` on the document's glyph effects ([`Document::with_extension`]).
fn update<R>(doc: &mut Document, f: impl FnOnce(&mut Glyphs, &mut Document) -> R) -> Option<R> {
	doc.with_extension::<Glyphs, R>(*EXTENSION.get()?, f)
}

/// Replaces `node`'s text with `value` and moves the clusters from what it
/// showed before; `numeric` supplies the old and new numbers for a roll.
fn change_glyph_text(
	doc: &mut Document,
	node: NodeId,
	value: &str,
	numeric: Option<Roll>,
	drive: MorphDrive,
) {
	if !doc.contains(node)
		|| (matches!(drive, MorphDrive::Programmatic(_)) && doc.text_content(node) == value)
	{
		return;
	}
	let instant = match drive {
		MorphDrive::Programmatic(options) => {
			millis(options.duration_ms) == 0.0 && millis(options.stagger_ms) == 0.0
		},
		MorphDrive::Css(Some(css)) => {
			!css.controlled && css_duration(&doc.node(css.owner).style().computed) <= 0.0
		},
		MorphDrive::Css(None) => false,
	};
	// A node the last layout did not render shows nothing to move from.
	if doc.reduced_motion || instant || state(doc).is_none() || !doc.rendered(node) {
		doc.clear_glyph_effects(node);
		doc.commit_text(node, value);
		return;
	}
	// Intermediate writes have never been presented. Reuse the original
	// capture rather than pairing its glyph IDs with new source offsets.
	if state(doc).is_some_and(|glyphs| glyphs.morphs.contains_key(&node))
		&& let Some(mut pending) = update(doc, |glyphs, _| glyphs.morphs.remove(&node)).flatten()
	{
		pending.drive = drive;
		pending.numeric = numeric.map(|roll| roll.retarget(pending.numeric));
		pending.start = doc.now;
		doc.commit_text(node, value);
		update(doc, |glyphs, _| {
			glyphs.morphs.insert(node, pending);
		});
		return;
	}
	if doc.needs_flush() {
		if matches!(drive, MorphDrive::Programmatic(_)) {
			// CSS either resolved the owner or will choose it at flush.
			doc.resolve_pending_styles(node);
		}
		if !doc.has_retained_glyph_layout(node) {
			doc.clear_glyph_effects(node);
			doc.commit_text(node, value);
			return;
		}
	}
	let mut old = doc.capture_glyphs(node);
	let old_origin = doc.content_origin(old.anchor);
	let live_clusters = old.clusters.len();
	if let Some(glyphs) = state(doc) {
		// Retarget from the presentation, not the previous destination.
		let anchor = old.anchor;
		for cluster in &mut old.clusters {
			if let Some(owner) = glyphs.owner_of(doc, cluster.node)
				&& let Some(entry) = glyphs.entries.get(&owner)
				&& let Some(&ci) = entry
					.snapshot
					.lookup
					.get(&(cluster.node, cluster.source.start as u32))
			{
				let delta = doc.relative_origin(anchor, entry.snapshot.anchor);
				let now = entry.paint_time(doc, owner);
				for (index, glyph) in cluster.glyphs.iter_mut().enumerate() {
					glyph.effect = entry.sample(ci, index, now, glyph.at + delta);
				}
			}
		}
		// A retarget also keeps currently visible removed glyphs. They have
		// no live DOM source, so capture their current presentation
		// explicitly.
		if let Some(entry) = glyphs.entries.get(&node)
			&& let Some(motion) = &entry.motion
			&& let MotionKind::Morph { old: previous, used, offset, scale, blur, .. } = &motion.kind
		{
			let now = entry.paint_time(doc, node);
			for (ci, cluster) in previous.clusters.iter().enumerate() {
				if used[ci] {
					continue;
				}
				let t = motion.progress(&entry.snapshot, ci, now);
				if t >= 1.0 {
					continue;
				}
				let mut retained = cluster.clone();
				retained.first = old.len;
				for glyph in &mut retained.glyphs {
					glyph.effect = exit_effect(glyph.effect, *offset, *scale, *blur, t);
				}
				old.len += retained.glyphs.len();
				old.clusters.push(retained);
			}
		}
	}
	doc.clear_glyph_effects(node);
	doc.commit_text(node, value);
	update(doc, |glyphs, doc| {
		glyphs.morphs.insert(node, PendingMorph {
			old,
			origin: old_origin,
			live: live_clusters,
			start: doc.now,
			numeric,
			drive,
		});
		doc.track_extension(glyphs.id, node);
	});
}

/// The nearest element at or above `node` selecting a text effect.
fn css_owner(doc: &Document, node: NodeId) -> Option<NodeId> {
	doc.inclusive_ancestors(node).find(|&id| {
		!doc.node(id).is_text() && text_effect(&doc.node(id).style().computed) != TextEffect::None
	})
}

/// The box that resolves percentages in an effect's CSS settings.
fn owner_size(doc: &Document, owner: NodeId) -> Size {
	let layout = doc.node(owner).layout();
	Size::new(layout.width, layout.height)
}

/// The current authored progress, before deciding who drives the motion.
fn css_progress(doc: &Document, owner: NodeId) -> f32 {
	doc.node(owner)
		.style()
		.computed
		.number(props::progress())
		.unwrap_or(1.0)
		.clamp(0.0, 1.0)
}

/// Whether CSS displaces the automatic duration clock.
fn css_controlled(doc: &Document, owner: NodeId, progress: f32) -> bool {
	progress != 1.0 || doc.node(owner).anim().animates(props::progress())
}

/// Duration of the automatic CSS clock, in document ms.
fn css_duration(style: &ComputedStyle) -> f64 {
	match style.get(properties().duration) {
		Value::Time(seconds) => f64::from(*seconds) * 1000.0,
		_ => 300.0,
	}
}

/// The CSS motion configured by `owner`; capture keys are filled separately.
fn css_config(doc: &Document, owner: NodeId, was_controlled: bool, direction: f32) -> CssMotion {
	let p = properties();
	let style = &doc.node(owner).style().computed;
	let size = owner_size(doc, owner);
	let (width, height) = (size.w, size.h);
	let mode = text_effect(style);
	let progress = css_progress(doc, owner);
	let controlled =
		was_controlled || mode == TextEffect::Reveal || css_controlled(doc, owner, progress);
	let offset = match style.get(p.offset) {
		Value::LengthPair(lengths) => Vec2::new(
			lengths[0].resolve(&style.length_context(width)),
			lengths[1].resolve(&style.length_context(height)),
		),
		_ => Vec2::ZERO,
	};
	let scale = match style.get(p.scale) {
		Value::NumberPair(values) => *values,
		_ => Vec2::ONE,
	};
	let stagger = style.number(p.stagger).unwrap_or(0.0).max(0.0);
	let stagger = if mode == TextEffect::Decode && stagger == 0.0 {
		0.035
	} else {
		stagger
	};
	let duration = css_duration(style);
	CssMotion {
		owner,
		mode,
		progress: controlled.then_some(progress),
		stagger,
		from: gfx::GlyphEffect {
			offset,
			scale,
			opacity: 0.0,
			blur: style.px(p.blur, width).max(0.0),
		},
		duration,
		stamp: TextStamp::default(),
		fingerprint: 0,
		size,
		direction,
	}
}

/// Fingerprint of what [`Document::capture_glyphs`] reads from layout for
/// `target`: its capture anchor, and each holder's box and paragraph
/// relative to that anchor. Where the anchor sits is left out, so moving an
/// ancestor (scrolling) keeps a capture valid and only an owner's own text
/// layout changing re-captures.
fn text_layout(doc: &Document, target: NodeId) -> u64 {
	let mut h = stencil_hash::hasher();
	let first = layout::inline_layout(doc, target).map(|(holder, _)| holder);
	let anchor = if doc.node(target).layout().has_box {
		target
	} else {
		first.unwrap_or_else(|| {
			doc.inclusive_ancestors(target)
				.find(|&id| doc.node(id).layout().has_box)
				.unwrap_or(target)
		})
	};
	anchor.hash(&mut h);
	if let Some(holder) = first {
		// An enclosing paragraph holds siblings too; only `target`'s runs count.
		hash_holder(doc, &mut h, holder, anchor, (holder != target).then_some(target));
	}
	hash_holders(doc, &mut h, target, anchor, first);
	h.finish()
}

/// Hashes every inline layout holder in `node`'s subtree but `skip`, in
/// [`Document::capture_glyphs`] order.
fn hash_holders(
	doc: &Document,
	h: &mut stencil_hash::ContentHasher,
	node: NodeId,
	anchor: NodeId,
	skip: Option<NodeId>,
) {
	let n = doc.node(node);
	let l = n.layout();
	if (l.inline.is_some() || !l.anonymous.is_empty()) && skip != Some(node) {
		hash_holder(doc, h, node, anchor, None);
	}
	for &child in &n.children {
		hash_holders(doc, h, child, anchor, skip);
	}
}

/// Hashes `holder`'s box relative to `anchor` and its paragraphs' runs,
/// keeping only runs inside `within` when given.
fn hash_holder(
	doc: &Document,
	h: &mut stencil_hash::ContentHasher,
	holder: NodeId,
	anchor: NodeId,
	within: Option<NodeId>,
) {
	let l = doc.node(holder).layout();
	holder.hash(h);
	let relative = doc.relative_origin(holder, anchor);
	for value in [relative.x, relative.y]
		.into_iter()
		.chain([l.width, l.height])
		.chain(l.border.to_array())
		.chain(l.padding.to_array())
	{
		h.write_u32(value.to_bits());
	}
	for inline in l.inline.as_deref().into_iter().chain(&l.anonymous) {
		h.write_u32(inline.origin[0].to_bits());
		h.write_u32(inline.origin[1].to_bits());
		for line in &inline.paragraph.lines {
			for value in [line.y, line.height, line.baseline, line.width] {
				h.write_u32(value.to_bits());
			}
			for run in &line.runs {
				let Some(&span) = inline.spans.get(run.span as usize) else {
					continue;
				};
				if within.is_some_and(|target| !doc.inclusive_ancestors(span).any(|id| id == target)) {
					continue;
				}
				span.hash(h);
				h.write_u32(run.font);
				for value in [run.size, run.x, run.width] {
					h.write_u32(value.to_bits());
				}
				h.write_usize(run.text_range.start);
				h.write_usize(run.text_range.end);
				for glyph in &run.glyphs {
					h.write_u16(glyph.glyph);
					h.write_u32(glyph.x.to_bits());
					h.write_u32(glyph.y.to_bits());
					h.write_u32(glyph.cluster);
				}
			}
		}
	}
}

/// Configures `entry`'s motion from `css`.
fn apply_css(entry: &mut Entry, css: CssMotion) {
	let Some(motion) = &mut entry.motion else {
		return;
	};
	motion.duration = css.duration;
	motion.css = Some(css);
	match &mut motion.kind {
		MotionKind::Reveal(from)
		| MotionKind::Decode { from, .. }
		| MotionKind::TailReveal { from, .. } => *from = css.from,
		MotionKind::Morph { offset, scale, blur, .. } => {
			*offset = css.from.offset;
			if css.mode == TextEffect::Numeric {
				offset[1] = numeric_offset(&entry.snapshot, offset[1], css.direction);
			}
			*scale = css.from.scale;
			*blur = css.from.blur;
		},
	}
}

/// One em of travel when no vertical distance was authored.
fn numeric_offset(snapshot: &GlyphSnapshot, offset: f32, direction: f32) -> f32 {
	direction
		* if offset == 0.0 {
			snapshot
				.clusters
				.iter()
				.flat_map(|c| &c.glyphs)
				.next()
				.map_or(16.0, |g| g.size)
		} else {
			offset.abs()
		}
}

/// Intercepts ordinary DOM text updates only for CSS-selected morph/numeric
/// owners ([`ElementExtension::replace_text`]). Only existing or candidate
/// owners resolve pending styles, leaving plain-text row fills batched even
/// when another part of the document uses CSS text effects.
fn css_set_text<const FRAME: bool>(
	doc: &mut Document,
	id: ExtensionId,
	node: NodeId,
	value: &str,
) -> bool {
	if !doc.contains(node) {
		return false;
	}
	let Some(glyphs) = doc.extension::<Glyphs>(id) else {
		return false;
	};
	// Initial DOM construction has no old presentation. Keep batched mounting
	// batched instead of restyling the tree for every newly-created label.
	let l = doc.node(node).layout();
	let has_layout = l.inline.is_some()
		|| !l.anonymous.is_empty()
		|| layout::inline_layout(doc, node).is_some()
		|| glyphs.css_nodes.contains(&node);
	if !has_layout {
		return false;
	}
	// A hidden owner (its tab's pane `display: none` last frame) showed none
	// of its old glyphs: commit at once rather than resolve its path and
	// lay the document out to capture nothing.
	if !doc.rendered(node) {
		doc.clear_glyph_effects(node);
		doc.commit_text(node, value);
		return true;
	}
	// Current styles need no resolution. Pending ones are resolved only on a
	// path that may hold an owner: the index reads live DOM features
	// (pending class changes included), and an existing owner resolves too,
	// its declaration may have gone.
	let pending = doc.styles_pending(node);
	if pending {
		let effect = properties().effect;
		if !doc.inclusive_ancestors(node).any(|ancestor| {
			glyphs.css_nodes.contains(&ancestor) || doc.may_declare_style(ancestor, effect)
		}) {
			return false;
		}
		if !FRAME {
			#[cfg(test)]
			glyphs
				.forced_resolutions
				.set(glyphs.forced_resolutions.get() + 1);
			doc.resolve_pending_styles(node);
		}
	}
	// A batch of counters may all change their effect class in this tick.
	// Keep the old glyphs now, but let the normal cascade decide whether
	// to animate them. A selector-index hit alone doesn't imply a match.
	let css = if FRAME && pending {
		None
	} else {
		let Some(css) = PendingCss::of(doc, node) else {
			return false;
		};
		Some(css)
	};
	let previous = doc.text_content(node);
	if previous == value {
		// Equal text inside other markup still has to become plain text.
		if !matches!(doc.children(node), [only] if doc.node(*only).is_text()) {
			doc.commit_text(node, value);
		}
		return true;
	}
	let numeric = css
		.is_none_or(|css| css.mode == TextEffect::Numeric)
		.then(|| Roll::Css(previous.trim().parse().ok(), value.trim().parse().ok()));
	change_glyph_text(doc, node, value, numeric, MorphDrive::Css(css));
	true
}

/// Matches the destination to old clusters, excluding retained exits when
/// aligning decimal places, but retaining those exits for painting.
fn match_morph(
	old: &GlyphSnapshot,
	live: usize,
	new: &GlyphSnapshot,
	numeric: bool,
) -> (Vec<Option<usize>>, Vec<bool>) {
	let previous = if numeric {
		&old.clusters[..live]
	} else {
		&old.clusters
	};
	let (matched, mut used) = match_clusters(previous, &new.clusters, numeric);
	used.resize(old.clusters.len(), false);
	(matched, used)
}

/// Pairs new clusters with old ones showing the same text in the same
/// glyphs: from the right for numbers, first come first served otherwise.
fn match_clusters(
	old: &[GlyphCluster],
	new: &[GlyphCluster],
	numeric: bool,
) -> (Vec<Option<usize>>, Vec<bool>) {
	let mut matched = vec![None; new.len()];
	let mut used = vec![false; old.len()];
	if numeric {
		for ((ni, n), (oi, o)) in new
			.iter()
			.enumerate()
			.rev()
			.zip(old.iter().enumerate().rev())
		{
			if n.text == o.text && compatible(o, n) {
				matched[ni] = Some(oi);
				used[oi] = true;
			}
		}
	} else {
		let mut candidates: HashMap<&str, VecDeque<usize>> = HashMap::default();
		for (i, cluster) in old.iter().enumerate() {
			if !cluster.text.is_empty() {
				candidates.entry(&cluster.text).or_default().push_back(i);
			}
		}
		for (i, cluster) in new.iter().enumerate() {
			if let Some(list) = candidates.get_mut(cluster.text.as_str())
				&& let Some(position) = list
					.iter()
					.position(|&old_index| compatible(&old[old_index], cluster))
				&& let Some(previous) = list.remove(position)
			{
				matched[i] = Some(previous);
				used[previous] = true;
			}
		}
	}
	(matched, used)
}

/// Whether `old` and `new` paint the same glyphs.
fn compatible(old: &GlyphCluster, new: &GlyphCluster) -> bool {
	old.glyphs.len() == new.glyphs.len()
		&& old
			.glyphs
			.iter()
			.zip(&new.glyphs)
			.all(|(a, b)| a.font == b.font && a.glyph.glyph == b.glyph.glyph && a.size == b.size)
}

/// Repaints `node` and its descendants: a parent effect changes glyphs in
/// independent child paint caches too.
fn invalidate(doc: &mut Document, node: NodeId) {
	if !doc.contains(node) {
		return;
	}
	doc.mark_repaint(node);
	for index in 0..doc.children(node).len() {
		let child = doc.children(node)[index];
		invalidate(doc, child);
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::Tag;

	use super::*;

	fn label(text: &str) -> (Document, NodeId) {
		<crate::Effects as stencil_ui::Plugin>::register();
		let mut doc = Document::new();
		stencil_theme_geist::GEIST
			.register_fonts(&mut doc.fonts)
			.expect("the Geist faces parse");
		assert!(
			doc.add_sheet(
				"glyph.css",
				"html,body{ margin:0 \
				 }div{font-size:24px;white-space:pre;font-variant-numeric:tabular-nums}"
			)
			.is_empty()
		);
		let node = doc.create(Tag::Div);
		doc.append(doc.body(), node);
		doc.set_text(node, text);
		doc.update(doc.now);
		(doc, node)
	}

	/// The document's glyph effects.
	fn glyphs(doc: &Document) -> &Glyphs {
		state(doc).expect("`Effects` registers glyph effects")
	}

	#[test]
	fn effects_keep_unicode_clusters_whole_without_layout_nodes() {
		let source = "office e\u{301} 👩‍💻 שלום\n42";
		let (mut doc, node) = label(source);
		let slots = doc.glyph_info(node);
		assert!(!slots.is_empty());
		for slot in &slots {
			assert!(source.is_char_boundary(slot.source.start));
			assert!(source.is_char_boundary(slot.source.end));
			let cluster = &source[slot.source.clone()];
			assert!(!cluster.contains('\n'));
			if cluster.contains('\u{301}') {
				assert!(cluster.starts_with('e'), "combining mark must not animate alone");
			}
			if cluster.contains('\u{200d}') {
				assert!(cluster.contains('👩') && cluster.contains('💻'), "ZWJ emoji stays whole");
			}
		}
		let nodes = doc.nodes.len();
		let generation = doc.structure_generation();
		let laid_out = doc.flush_times().laid_out;
		let values: Vec<_> = (0..slots.len())
			.map(|i| gfx::GlyphEffect {
				opacity: i as f32 / slots.len() as f32,
				offset:  Vec2::new(2.0, 3.0),
				scale:   Vec2::new(1.1, 0.9),
				blur:    2.0,
			})
			.collect();
		doc.set_glyph_effects(node, &values);
		doc.update(doc.now);
		assert_eq!(doc.nodes.len(), nodes);
		assert_eq!(doc.structure_generation(), generation);
		assert_eq!(doc.flush_times().laid_out, laid_out);
		let ordinary = gfx::Rect::new(0.0, 0.0, 100.0, 24.0);
		let captured = glyphs(&doc).ink_reach(&doc, node, ordinary);
		assert!(
			captured.w > ordinary.w && captured.h > ordinary.h,
			"snapshot cropping includes transformed and blurred ink"
		);
		assert!(!doc.needs_flush());
		let entry = &glyphs(&doc).entries[&node];
		for (i, cluster) in entry.snapshot.clusters.iter().enumerate() {
			assert_eq!(entry.values[i].opacity, values[cluster.first].opacity);
		}
	}

	#[test]
	fn reveal_seek_and_clear_preserve_layout_and_final_text() {
		let (mut doc, node) = label("A B");
		let nodes = doc.nodes.len();
		doc.reveal_glyphs(node, GlyphReveal {
			duration_ms: 100.0,
			stagger_ms: 0.0,
			..Default::default()
		});
		let sample = |doc: &Document| glyphs(doc).entries[&node].sample(0, 0, doc.now, Vec2::ZERO);
		assert_eq!(sample(&doc).opacity, 0.0);
		doc.seek_animations(50.0);
		assert!((sample(&doc).opacity - 0.5).abs() < 0.001);
		let held = sample(&doc).opacity;
		doc.update(doc.now);
		assert_eq!(sample(&doc).opacity, held, "a frozen clock holds the presentation");
		assert_eq!(doc.nodes.len(), nodes);
		doc.clear_glyph_effects(node);
		assert!(!doc.glyph_effects_active(node));
		assert_eq!(doc.text_content(node), "A B");
	}

	#[test]
	fn morph_moves_shared_glyphs_and_retains_removed_runs() {
		let (mut doc, node) = label("cab!");
		doc.morph_text(node, "abc", GlyphTransition {
			duration_ms: 100.0,
			stagger_ms: 0.0,
			..Default::default()
		});
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&node];
		let motion = entry.motion.as_ref().unwrap();
		let MotionKind::Morph { old, used, matched, .. } = &motion.kind else {
			panic!("morph expected");
		};
		assert!(matched.iter().all(Option::is_some), "shared letters survive the reorder");
		assert_eq!(
			used.iter().filter(|&&used| !used).count(),
			1,
			"removed punctuation keeps its old glyphs"
		);
		let first = &entry.snapshot.clusters[0].glyphs[0];
		let from = entry.sample(0, 0, 0.0, first.at);
		let mid = entry.sample(0, 0, 50.0, first.at);
		assert!(from.offset[0].abs() > 1.0);
		assert!((mid.offset[0] - from.offset[0] * 0.5).abs() < 0.001);
		assert_eq!(mid.opacity, 1.0, "shared glyphs move rather than merely crossfade");
		assert!(old.clusters.iter().any(|cluster| cluster.text == "!"));
		doc.morph_text(node, "", GlyphTransition { stagger_ms: 0.0, ..Default::default() });
		assert!(doc.glyph_effects_active(node));
		doc.update(doc.now);
		assert!(glyphs(&doc).anchors_inline(&doc, node), "empty final text still paints old exits");
		assert_eq!(doc.text_content(node), "");
		doc.clear_glyph_effects(node);
		assert!(!glyphs(&doc).anchors_inline(&doc, node));
	}

	#[test]
	fn numeric_roll_matches_decimal_places_and_direction() {
		let (mut doc, node) = label("109");
		doc.roll_number(node, 119, GlyphTransition { stagger_ms: 0.0, ..Default::default() });
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&node];
		let MotionKind::Morph { matched, offset, .. } = &entry.motion.as_ref().unwrap().kind else {
			panic!("roll expected");
		};
		assert_eq!(matched, &[Some(0), None, Some(2)]);
		assert!(offset[1] > 0.0);
		doc.roll_number(node, 99, GlyphTransition::default());
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&node];
		let MotionKind::Morph { offset, .. } = &entry.motion.as_ref().unwrap().kind else {
			panic!("roll expected");
		};
		assert!(offset[1] < 0.0);
		assert_eq!(doc.text_content(node), "99");
	}

	#[test]
	fn nearest_owner_inherits_and_removed_owners_release_motion() {
		let (mut doc, parent) = label("");
		let child = doc.create(Tag::Span);
		doc.append(parent, child);
		let source = "office e\u{301} 👩‍💻 שלום";
		let text = doc.append_text(child, source);
		doc.set_glyph_effects(parent, &[gfx::GlyphEffect { opacity: 0.25, ..Default::default() }]);
		doc.update(doc.now);
		let opacity = |doc: &Document| glyphs(doc).owner(doc, text).unwrap().values[0].opacity;
		assert_eq!(opacity(&doc), 0.25);
		let parent_slots = doc.glyph_info(parent);
		let child_slots = doc.glyph_info(child);
		assert_eq!(
			child_slots
				.iter()
				.map(|slot| (slot.node, slot.source.clone(), slot.cluster, slot.position))
				.collect::<Vec<_>>(),
			parent_slots
				.iter()
				.map(|slot| (slot.node, slot.source.clone(), slot.cluster, slot.position))
				.collect::<Vec<_>>(),
			"a boxless inline owner captures the same descendant clusters in the same space"
		);
		assert!(
			child_slots
				.iter()
				.any(|slot| &source[slot.source.clone()] == "e\u{301}"),
			"combining sequence stays one source cluster under an inline owner"
		);
		assert!(
			child_slots
				.iter()
				.any(|slot| &source[slot.source.clone()] == "👩‍💻"),
			"the complete ZWJ emoji belongs to the inline owner"
		);
		doc.set_glyph_effects(child, &[gfx::GlyphEffect { opacity: 0.75, ..Default::default() }]);
		assert_eq!(opacity(&doc), 0.75);
		doc.clear_glyph_effects(child);
		assert_eq!(opacity(&doc), 0.25);
		doc.reveal_glyphs(child, GlyphReveal::default());
		assert!(glyphs(&doc).active != 0);
		doc.remove(child);
		assert_eq!(glyphs(&doc).active, 0);
		assert!(!doc.glyph_effects_active(child));
	}

	#[test]
	fn ordinary_text_mutation_cancels_old_shaped_slot_maps() {
		let (mut doc, node) = label("before");
		doc.reveal_glyphs(node, GlyphReveal::default());
		doc.set_text(node, "unrelated");
		assert!(!doc.glyph_effects_active(node));
		assert!(glyphs(&doc).entries.is_empty());
		assert_eq!(doc.text_content(node), "unrelated");
	}

	#[test]
	fn css_keyframes_drive_one_text_nodes_clusters_without_relayout() {
		let (mut doc, node) = label("AB");
		assert!(
			doc.add_sheet(
				"reveal.css",
				r"
			.resolve {
				-stencil-text-effect: reveal;
				-stencil-text-offset: 4px 12px;
				-stencil-text-scale: .5 1.5;
				-stencil-text-blur: 4px;
				-stencil-text-stagger: .2;
				animation: glyph-resolve 100ms linear both;
			}
			@keyframes glyph-resolve {
				from { -stencil-progress: 0 }
				to { -stencil-progress: 1 }
			}
		"
			)
			.is_empty()
		);
		let nodes = doc.nodes.len();
		doc.add_class(node, "resolve");
		doc.update(doc.now);
		let shaped = doc.flush_times().laid_out;
		let generation = doc.structure_generation();
		let captured = glyphs(&doc).entries[&node].snapshot.clusters.as_ptr();
		let text = glyphs(&doc).entries[&node].snapshot.clusters[0].node;
		let shaped_glyphs = |doc: &Document| {
			layout::inline_layout(doc, text).unwrap().1.paragraph.lines[0].runs[0]
				.glyphs
				.as_ptr()
		};
		let original = shaped_glyphs(&doc);
		let first = |doc: &Document, cluster| {
			let entry = &glyphs(doc).entries[&node];
			entry.sample(cluster, 0, doc.now, entry.snapshot.clusters[cluster].glyphs[0].at)
		};
		assert_eq!(first(&doc, 0).opacity, 0.0);
		doc.seek_animations(50.0);
		doc.update(doc.now);
		let leading = first(&doc, 0);
		let trailing = first(&doc, 1);
		assert!(
			0.0 < trailing.opacity && trailing.opacity < leading.opacity && leading.opacity < 1.0
		);
		assert!(leading.offset[0] > 0.0 && leading.offset[1] > leading.offset[0]);
		assert!(leading.scale[0] < 1.0 && leading.scale[1] > 1.0 && leading.blur > 0.0);
		assert_eq!(doc.flush_times().laid_out, shaped);
		assert_eq!(
			glyphs(&doc).entries[&node].snapshot.clusters.as_ptr(),
			captured,
			"progress changes reuse the captured cluster map"
		);
		assert_eq!(
			shaped_glyphs(&doc),
			original,
			"progress changes retain the original shaped glyph allocation"
		);
		assert_eq!(
			doc.structure_generation(),
			generation,
			"glyph-only keyframes preserve the inline shape cache"
		);
		assert_eq!(doc.nodes.len(), nodes);
		doc.seek_animations(100.0);
		doc.update(doc.now);
		assert!(
			!glyphs(&doc).entries[&node].enabled(),
			"finished reveal returns to static glyph emission"
		);
	}

	#[test]
	fn plain_text_fill_leaves_styles_batched_with_unrelated_css_owner() {
		let (mut doc, parent) = label("");
		assert!(
			doc.add_sheet(
				"fill.css",
				r"
			.numeric { -stencil-text-effect: numeric }
			.changed { opacity: .5 }
		"
			)
			.is_empty()
		);
		let numeric = doc.create(Tag::Div);
		doc.append(parent, numeric);
		doc.add_class(numeric, "numeric");
		doc.set_text(numeric, "1");
		let rows: Vec<_> = (0..32)
			.map(|_| {
				let row = doc.create(Tag::Div);
				doc.append(parent, row);
				doc.set_text(row, "before");
				row
			})
			.collect();
		doc.update(doc.now);
		assert!(glyphs(&doc).css_nodes.contains(&numeric));
		glyphs(&doc).forced_resolutions.set(0);
		for &row in &rows {
			doc.add_class(row, "changed");
			doc.set_text(row, "after");
			assert_eq!(doc.node(row).style().computed.number(Property::Opacity), Some(1.0));
		}
		assert_eq!(glyphs(&doc).forced_resolutions.get(), 0, "32 plain rows stay batched");
		doc.update(doc.now);
		for row in rows {
			assert_eq!(doc.node(row).style().computed.number(Property::Opacity), Some(0.5));
			assert_eq!(doc.text_content(row), "after");
		}
	}

	#[test]
	fn reloaded_numeric_rule_intercepts_a_previously_plain_label() {
		let (mut doc, node) = label("19");
		doc.add_class(node, "counter");
		// Keep the bucket alive throughout the reload. The first query caches
		// a negative even though the same live class will later select numeric.
		assert!(
			doc.add_sheet("base.css", ".counter { color: red }")
				.is_empty()
		);
		let file = std::path::Path::new("counter.css");
		assert!(
			doc.load_sheet("counter.css", ".counter { opacity: .8 }", file.into())
				.is_empty()
		);
		doc.update(doc.now);
		assert!(!doc.may_declare_style(node, properties().effect));
		let _ = doc.reload_sheets(|path| {
			(path == file)
				.then(|| ".counter { -stencil-text-effect: numeric }".to_owned())
				.ok_or(())
		});
		doc.set_text(node, "20");
		assert!(doc.glyph_effects_active(node), "the reloaded rule intercepts before a flush");
	}

	#[test]
	fn frame_labels_use_the_final_effect_without_resolving_intermediate_classes() {
		let (mut doc, parent) = label("");
		assert!(
			doc.add_sheet(
				"frame-label.css",
				".rolling div { -stencil-text-effect: numeric }
				 .moving div { -stencil-text-effect: morph; -stencil-text-duration: 1s }"
			)
			.is_empty()
		);
		let node = doc.create(Tag::Div);
		doc.append(parent, node);
		doc.set_text(node, "aab");
		doc.update(doc.now);
		doc.add_class(parent, "rolling");
		doc.set_frame_text(node, "aa");
		doc.remove_class(parent, "rolling");
		doc.add_class(parent, "moving");
		doc.set_frame_text(node, "a");
		assert_eq!(glyphs(&doc).forced_resolutions.get(), 0);
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&node];
		let MotionKind::Morph { old, matched, .. } = &entry.motion.as_ref().unwrap().kind else {
			panic!("the final style selects morph");
		};
		assert_eq!(old.clusters[2].text, "b", "the original presentation is retained");
		assert_eq!(matched, &[Some(0)], "morph pairs from the left, unlike numeric");
	}

	#[test]
	fn frame_text_equal_to_nested_markup_replaces_it() {
		let (mut doc, node) = label("11");
		assert!(
			doc.add_sheet("roll.css", ".roll { -stencil-text-effect: numeric }")
				.is_empty()
		);
		doc.add_class(node, "roll");
		doc.update(doc.now);
		doc.set_text(node, "10");
		doc.update(doc.now);
		assert!(glyphs(&doc).css_nodes.contains(&node), "a CSS owner");
		let old = doc.children(node)[0];
		doc.remove(old);
		let span = doc.create(Tag::Span);
		doc.set_text(span, "12");
		doc.append(node, span);
		doc.update(doc.now);
		doc.remove_class(node, "roll");
		doc.set_frame_text(node, "12");
		assert!(
			matches!(doc.children(node), [only] if doc.node(*only).is_text()),
			"the nested span is replaced by plain text"
		);
	}

	#[test]
	fn pending_parent_class_creates_css_morph_owner() {
		let (mut doc, parent) = label("");
		assert!(
			doc.add_sheet(
				"parent-morph.css",
				r"
			.enabled > * { -stencil-text-effect: morph; -stencil-text-duration: 100ms }
		"
			)
			.is_empty()
		);
		let node = doc.create(Tag::Div);
		doc.append(parent, node);
		doc.set_text(node, "cab!");
		doc.update(doc.now);
		assert!(!glyphs(&doc).css_nodes.contains(&node));
		glyphs(&doc).forced_resolutions.set(0);
		doc.add_class(parent, "enabled");
		doc.set_text(node, "abc");
		assert_eq!(glyphs(&doc).forced_resolutions.get(), 1);
		assert!(doc.glyph_effects_active(node));
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&node];
		let MotionKind::Morph { old, used, matched, .. } = &entry.motion.as_ref().unwrap().kind
		else {
			panic!("CSS morph expected after pending parent class change");
		};
		assert_eq!(matched, &[Some(1), Some(2), Some(0)]);
		assert_eq!(used, &[true, true, true, false]);
		assert_eq!(old.clusters[3].text, "!");
	}

	#[test]
	fn css_owner_hidden_last_frame_commits_without_resolving_or_flushing() {
		let (mut doc, parent) = label("");
		assert!(
			doc.add_sheet(
				"hidden-tab.css",
				r"
			.off { display: none }
			.count { -stencil-text-effect: numeric; -stencil-text-duration: 100ms }
		"
			)
			.is_empty()
		);
		let pane = doc.create(Tag::Div);
		doc.append(parent, pane);
		let hidden = doc.create(Tag::Div);
		doc.append(pane, hidden);
		doc.add_class(hidden, "count");
		doc.set_text(hidden, "1");
		let shown = doc.create(Tag::Div);
		doc.append(parent, shown);
		doc.add_class(shown, "count");
		doc.set_text(shown, "1");
		doc.update(doc.now);
		assert!(glyphs(&doc).css_nodes.contains(&hidden));
		// Its tab hides for a frame, then shows again: the reveal is pending
		// when the hidden counter's text changes.
		doc.add_class(pane, "off");
		doc.update(doc.now);
		doc.remove_class(pane, "off");
		doc.take_flush_times();
		glyphs(&doc).forced_resolutions.set(0);

		doc.set_text(hidden, "2");
		assert_eq!(doc.text_content(hidden), "2");
		assert_eq!(doc.take_flush_times().flushes, 0, "nothing to capture: no layout");
		assert_eq!(glyphs(&doc).forced_resolutions.get(), 0, "no style resolution");
		assert!(!glyphs(&doc).morphs.contains_key(&hidden));
		assert!(!doc.glyph_effects_active(hidden));

		doc.set_text(shown, "2");
		assert!(doc.glyph_effects_active(shown), "a counter on screen still rolls");
		doc.update(doc.now);
		assert!(!doc.glyph_effects_active(hidden));
		assert!(glyphs(&doc).entries.contains_key(&shown));
	}

	#[test]
	fn css_class_and_plain_text_mutation_capture_shared_and_removed_glyphs() {
		let (mut doc, node) = label("cab!");
		assert!(doc.add_sheet("morph.css", r"
			.morph {
				-stencil-text-effect: morph;
				-stencil-text-duration: 100ms;
				-stencil-text-offset: 3px 8px;
				-stencil-text-scale: .75 1.25;
				-stencil-text-blur: 3px;
			}
			.numeric { -stencil-text-effect: numeric; -stencil-text-duration: 100ms; -stencil-text-offset: 0 20px; }
		").is_empty());
		doc.add_class(node, "morph");
		// No caller flush and no special morph API: pending CSS is resolved
		// before the ordinary DOM mutation captures the old runs.
		doc.set_text(node, "abc");
		assert!(doc.glyph_effects_active(node));
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&node];
		let MotionKind::Morph { used, matched, scale, .. } = &entry.motion.as_ref().unwrap().kind
		else {
			panic!("CSS morph expected");
		};
		assert!(matched.iter().all(Option::is_some));
		assert_eq!(used.iter().filter(|&&used| !used).count(), 1);
		assert_eq!(*scale, Vec2::new(0.75, 1.25));
		doc.update(50.0);
		let entry = &glyphs(&doc).entries[&node];
		let glyph = &entry.snapshot.clusters[0].glyphs[0];
		let effect = entry.sample(0, 0, doc.now, glyph.at);
		assert_eq!(effect.opacity, 1.0);
		assert!(effect.offset[0].abs() > 1.0, "shared characters move rather than fade");
		doc.remove_class(node, "morph");
		doc.update(doc.now);
		assert!(!glyphs(&doc).entries.contains_key(&node), "removing CSS releases old glyphs");
		doc.set_text(node, "109");
		doc.update(doc.now);
		doc.add_class(node, "numeric");
		doc.set_text(node, "119");
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&node];
		let MotionKind::Morph { matched, offset, .. } = &entry.motion.as_ref().unwrap().kind else {
			panic!("CSS numeric expected");
		};
		assert_eq!(matched, &[Some(0), None, Some(2)]);
		assert_eq!(*offset, Vec2::new(0.0, 20.0));
		doc.set_reduced_motion(true);
		doc.update(doc.now);
		assert!(!doc.glyph_effects_active(node));
		assert_eq!(doc.text_content(node), "119");
	}

	#[test]
	fn css_owner_recaptures_only_when_its_own_text_layout_changes() {
		let (mut doc, wrapper) = label("");
		let node = doc.create(Tag::Div);
		doc.append(wrapper, node);
		doc.set_text(node, "12");
		let other = doc.create(Tag::Div);
		doc.append(doc.body(), other);
		doc.set_text(other, "unrelated");
		let style = |width: u32| {
			format!(
				"-stencil-text-effect:numeric;-stencil-text-duration:10s;width:{width}px;text-align:\
				 right"
			)
		};
		doc.set_style(node, style(200));
		doc.update(doc.now);
		doc.set_text(node, "13");
		doc.update(doc.now);
		let captured = |doc: &Document| {
			let snapshot = &glyphs(doc).entries[&node].snapshot;
			(snapshot.clusters.as_ptr(), snapshot.clusters[1].glyphs[0].at)
		};
		let (clusters, at) = captured(&doc);
		assert!(glyphs(&doc).reach(&doc).is_some());
		let fingerprints = glyphs(&doc).fingerprints.get();
		let before = doc.layout_revision(doc.root());
		doc.set_style(other, "width:300px");
		doc.update(doc.now);
		assert_ne!(doc.layout_revision(doc.root()), before);
		assert_eq!(glyphs(&doc).fingerprints.get(), fingerprints);
		assert!(glyphs(&doc).reach.borrow().built, "unrelated layout leaves the reach cache built");
		assert_eq!(captured(&doc), (clusters, at));
		let before = doc.layout_origin(node);
		doc.set_style(wrapper, "padding-top:40px");
		doc.update(doc.now);
		assert_ne!(doc.layout_origin(node), before, "the owner moved");
		assert_eq!(captured(&doc), (clusters, at), "moving an ancestor keeps the capture");
		doc.set_style(node, style(300));
		doc.update(doc.now);
		let (resized, resized_at) = captured(&doc);
		assert_ne!(resized, clusters, "a resized owner re-captures");
		assert!((resized_at[0] - at[0] - 100.0).abs() < 0.01);
		doc.set_text(node, "14");
		doc.update(doc.now);
		assert_eq!(glyphs(&doc).entries[&node].snapshot.clusters[1].text, "4");
	}

	#[test]
	fn a_css_numeric_write_publishes_new_glyphs_only_at_flush() {
		let (mut doc, node) = label("12.3");
		// Replacing a digit must keep its advance on every backend.
		doc.set_style(
			node,
			concat!(
				"white-space:nowrap;font-family:'Ioskeley Mono Term';",
				"-stencil-text-effect:numeric;-stencil-text-duration:100ms",
			),
		);
		doc.update(doc.now);
		doc.take_flush_times();
		let boxes = doc.layout_revision(node);
		let fingerprints = glyphs(&doc).fingerprints.get();
		let resolutions = glyphs(&doc).forced_resolutions.get();

		doc.set_text(node, "12.4");
		assert_eq!(doc.text_content(node), "12.4");
		assert!(doc.glyph_effects_active(node));
		assert!(glyphs(&doc).entries.is_empty());
		assert_eq!(doc.take_flush_times().flushes, 0);
		assert_eq!(glyphs(&doc).fingerprints.get(), fingerprints);
		assert_eq!(glyphs(&doc).forced_resolutions.get(), resolutions);

		doc.update(doc.now);
		assert_eq!(doc.layout_revision(node), boxes);
		assert_eq!(doc.take_flush_times().laid_out, 0);
		assert_eq!(glyphs(&doc).fingerprints.get(), fingerprints + 1);
		assert_eq!(glyphs(&doc).entries[&node].snapshot.clusters[3].text, "4");
	}

	#[test]
	fn numeric_writes_share_a_frame_and_keep_the_presented_source() {
		let (mut doc, first) = label("12");
		let next = doc.create(Tag::Div);
		doc.append(doc.body(), next);
		doc.set_text(next, "34");
		for node in [first, next] {
			doc.set_style(node, "-stencil-text-effect:numeric;-stencil-text-duration:1s");
		}
		doc.update(doc.now);
		doc.take_flush_times();
		doc.set_text(first, "13");
		doc.set_text(next, "37");
		assert_eq!(doc.flush_times().flushes, 0);
		let pending = &glyphs(&doc).morphs[&next];
		assert_eq!(pending.old.clusters[1].text, "4");
		assert_eq!(pending.origin, doc.content_origin(next));

		// Its own text source is now ahead of the retained shaping. Never
		// pair the old glyph IDs with the new string's cluster ranges.
		doc.set_text(next, "36");
		assert_eq!(doc.flush_times().flushes, 0);
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&next];
		let MotionKind::Morph { old, offset, .. } = &entry.motion.as_ref().unwrap().kind else {
			panic!("numeric morph expected");
		};
		assert!(offset[1] > 0.0, "34 to 36 rolls up despite the intermediate 37");
		assert_eq!(old.clusters[1].text, "4");
		assert_eq!(entry.snapshot.clusters[1].text, "6");
	}

	#[test]
	fn pending_inline_css_morph_captures_boxless_descendants() {
		for replace_style in [false, true] {
			let (mut doc, parent) = label("");
			let child = doc.create(Tag::Span);
			doc.append(parent, child);
			doc.append_text(child, "cab!");
			doc.update(doc.now);
			if replace_style {
				doc.set_style(child, "-stencil-text-effect:morph;-stencil-text-duration:100ms");
			} else {
				doc.style(child).text(effect_property(), "morph");
				doc.style(child).text(duration_property(), "100ms");
			}
			doc.set_text(child, "abc");
			doc.update(doc.now);
			let entry = &glyphs(&doc).entries[&child];
			let MotionKind::Morph { old, matched, used, .. } = &entry.motion.as_ref().unwrap().kind
			else {
				panic!("inline CSS morph expected");
			};
			assert_eq!(entry.snapshot.anchor, parent);
			assert_eq!(matched, &[Some(1), Some(2), Some(0)]);
			assert_eq!(used, &[true, true, true, false]);
			assert_eq!(old.clusters[3].text, "!");
			assert_eq!(doc.text_content(child), "abc");
			doc.style(child).clear(effect_property());
			doc.update(doc.now);
			assert!(!glyphs(&doc).entries.contains_key(&child));
		}
	}

	#[test]
	fn css_progress_scrubs_reveal_and_releases_canceled_owner() {
		let (mut doc, node) = label("A long shaped string");
		doc.style(node).text(effect_property(), "reveal");
		doc.style(node).text(props::progress(), "0");
		doc.style(node).text(stagger_property(), ".5");
		doc.update(doc.now);
		assert!(glyphs(&doc).entries[&node].enabled());
		doc.style(node).text(props::progress(), "1");
		doc.update(doc.now);
		let entry = &glyphs(&doc).entries[&node];
		for (ci, cluster) in entry.snapshot.clusters.iter().enumerate() {
			assert_eq!(
				entry.sample(ci, 0, doc.now, cluster.glyphs[0].at).opacity,
				1.0,
				"long stagger still finishes every cluster at one"
			);
		}
		doc.remove(node);
		assert!(glyphs(&doc).css_nodes.is_empty());
		assert!(glyphs(&doc).entries.is_empty());
	}

	#[test]
	fn reduced_motion_commits_and_finishing_releases_captures() {
		let (mut doc, node) = label("before");
		doc.morph_text(node, "after", GlyphTransition {
			duration_ms: 100.0,
			stagger_ms: 0.0,
			..Default::default()
		});
		doc.update(101.0);
		assert!(!doc.glyph_effects_active(node));
		assert!(glyphs(&doc).entries.is_empty());
		doc.set_reduced_motion(true);
		doc.roll_number(node, 42, GlyphTransition::default());
		assert_eq!(doc.text_content(node), "42");
		assert_eq!(glyphs(&doc).active, 0);
		doc.reveal_glyphs(node, GlyphReveal::default());
		assert_eq!(glyphs(&doc).active, 0);
	}

	#[test]
	fn culling_reach_follows_tree_and_owner_changes() {
		let (mut doc, parent) = label("");
		let body = doc.body();
		let child = doc.create(Tag::Span);
		doc.append(parent, child);
		let text = doc.append_text(child, "ab");
		doc.set_glyph_effects(parent, &[gfx::GlyphEffect { opacity: 0.5, ..Default::default() }]);
		doc.update(doc.now);
		let affects = |doc: &Document, node| glyphs(doc).affects_subtree(doc, node);
		assert!(affects(&doc, text));
		assert!(affects(&doc, body), "an owner's ancestors keep its displaced ink");
		// Nodes joining and leaving the owner after the answers were built.
		let late = doc.append_text(child, "c");
		assert!(affects(&doc, late));
		doc.append(body, late);
		assert!(!affects(&doc, late));
		// A CSS owner finishing and restarting in place.
		doc.clear_glyph_effects(parent);
		doc.style(child).text(effect_property(), "reveal");
		doc.style(child).text(props::progress(), "0");
		doc.update(doc.now);
		assert!(affects(&doc, body));
		doc.style(child).text(props::progress(), "1");
		doc.update(doc.now);
		assert!(glyphs(&doc).entries.contains_key(&child));
		assert!(!affects(&doc, body), "a finished reveal is culled normally");
		doc.style(child).text(props::progress(), "0");
		doc.update(doc.now);
		assert!(affects(&doc, body));
	}

	#[test]
	fn capture_bounds_follow_owners_above_and_below() {
		let (mut doc, parent) = label("");
		let body = doc.body();
		let (moved, still, other) =
			(doc.create(Tag::Span), doc.create(Tag::Span), doc.create(Tag::Div));
		doc.append(parent, moved);
		doc.append(parent, still);
		doc.append(body, other);
		doc.append_text(moved, "ab");
		doc.append_text(still, "cd");
		// Only `moved`'s two clusters travel.
		let far = gfx::GlyphEffect { offset: Vec2::new(0.0, 40.0), ..Default::default() };
		doc.set_glyph_effects(parent, &[far, far]);
		doc.update(doc.now);
		let base = gfx::Rect::new(0.0, 0.0, 10.0, 10.0);
		let grows = |doc: &Document, node| glyphs(doc).ink_reach(doc, node, base) != base;
		assert!(grows(&doc, body), "an owner below widens its ancestors");
		assert!(grows(&doc, moved), "an owner above widens text that travels");
		assert!(!grows(&doc, still), "but not text whose glyphs stay");
		assert!(!grows(&doc, other));
		doc.append(other, moved);
		assert!(!grows(&doc, moved), "text moved out from under its owner");
		assert!(grows(&doc, body));
	}
}
