//! CSS second-order following on document time. Opted-in nodes alone retain
//! state; plain nodes have no allocation, polling, or solver work.
//!
//! ```css
//! .highlight {
//!   -stencil-follow: follow(3 .85 -.2);
//!   -stencil-follow-target: 0px 0px;
//!   -stencil-squash: .12;
//! }
//! .highlight.active { -stencil-follow-target: 140px 20px; }
//! ```
//! Follow translation and acceleration squash compose before the authored
//! CSS transform, so neither overwrites keyframes or the element's radii.

use std::{
	fmt::{self, Display, Formatter},
	sync::OnceLock,
};

use stencil_hash::HashMap;
use stencil_math::{DVec2, Mat4, Size, Vec2, Vec3};
use stencil_ui::{
	ComputedStyle, Document, ElementExtension, ExtensionDesc, ExtensionId, Interest, NodeId,
	css::{
		self, Invalidation, Keyword, Length, NativeValue, PResult, Parser, Property, PropertyDesc,
		Syntax, Value, grammar as css_grammar, invalid,
		physics::{FollowParams, FollowState},
	},
	register_extension,
};

use crate::grammar;

/// Second-order target following parameters: a `-stencil-follow` value
/// other than `none`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Follow {
	/// Positive natural frequency in Hz.
	pub frequency: f32,
	/// Nonnegative damping ratio.
	pub damping:   f32,
	/// Signed initial response coefficient.
	pub response:  f32,
}

/// `follow(frequency damping response)`.
impl Display for Follow {
	fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
		write!(f, "follow({} {} {})", self.frequency, self.damping, self.response)
	}
}

impl css::Native for Follow {
	/// Every parameter interpolates.
	fn interpolate(&self, other: &Self, t: f32) -> Option<Self> {
		Some(Self {
			frequency: lerp(self.frequency, other.frequency, t),
			damping:   lerp(self.damping, other.damping, t),
			response:  lerp(self.response, other.response, t),
		})
	}
}

/// `a` to `b` at `t`, as CSS interpolates numbers.
fn lerp(a: f32, b: f32, t: f32) -> f32 {
	a + (b - a) * t
}

/// Parses `none | follow(<frequency> <damping> <response>)`.
fn parse_follow(input: &mut Parser<'_>) -> PResult<Value> {
	if grammar::none(input) {
		return Ok(Value::Keyword(Keyword::None));
	}
	input.expect_function_matching("follow")?;
	let follow = input.parse_nested_block(|i| {
		let frequency = grammar::nonnegative(i)?;
		if frequency == 0.0 {
			return invalid(stencil_i18n::tr!("css.follow-frequency", function = "follow"));
		}
		Ok(Follow { frequency, damping: grammar::nonnegative(i)?, response: css_grammar::number(i)? })
	})?;
	Ok(Value::Native(NativeValue::new(follow)))
}

/// Parses `-stencil-follow-target`: two finite lengths.
fn parse_target(input: &mut Parser<'_>) -> PResult<Value> {
	Ok(Value::LengthPair(grammar::pair(input)?))
}

/// Parses `-stencil-squash`: a number in `[0, 0.15]`.
fn parse_squash(input: &mut Parser<'_>) -> PResult<Value> {
	let n = css_grammar::number(input)?;
	if !(0.0..=0.15).contains(&n) {
		return invalid(stencil_i18n::tr!("css.squash-range"));
	}
	Ok(Value::Number(n))
}

/// The longhands follow owns.
#[derive(Clone, Copy)]
struct Properties {
	/// `-stencil-follow`.
	follow: Property,
	/// `-stencil-follow-target`.
	target: Property,
	/// `-stencil-squash`.
	squash: Property,
}

/// The follow longhands, registered by [`crate::Effects`].
static PROPERTIES: OnceLock<Properties> = OnceLock::new();
/// The follow extension, registered by [`crate::Effects`].
static EXTENSION: OnceLock<ExtensionId> = OnceLock::new();

/// The follow longhands.
fn properties() -> Properties {
	*PROPERTIES
		.get()
		.expect("`stencil_effects::Effects` registers `-stencil-follow`")
}

/// `-stencil-follow` (registered by [`crate::Effects`]).
pub fn property() -> Property {
	properties().follow
}

/// `-stencil-follow-target` (registered by [`crate::Effects`]).
pub fn target_property() -> Property {
	properties().target
}

/// `-stencil-squash` (registered by [`crate::Effects`]).
pub fn squash_property() -> Property {
	properties().squash
}

/// The parameters `style` follows with; `None` for `none`.
pub fn of(style: &ComputedStyle) -> Option<&Follow> {
	style.get(property()).native::<Follow>()
}

/// Registers the follow longhands and their element extension.
pub(crate) fn register() {
	let follow = css::register_property(PropertyDesc {
		name:         "-stencil-follow",
		syntax:       Syntax::Native { parse: parse_follow, interpolate: None },
		initial:      "none",
		inherited:    false,
		animatable:   true,
		invalidation: Invalidation::Composite,
	});
	let target = css::register_property(PropertyDesc {
		name:         "-stencil-follow-target",
		syntax:       Syntax::Native { parse: parse_target, interpolate: None },
		initial:      "0 0",
		inherited:    false,
		animatable:   true,
		invalidation: Invalidation::Composite,
	});
	let squash = css::register_property(PropertyDesc {
		name:         "-stencil-squash",
		syntax:       Syntax::Native { parse: parse_squash, interpolate: None },
		initial:      "0",
		inherited:    false,
		animatable:   true,
		invalidation: Invalidation::Composite,
	});
	if PROPERTIES
		.set(Properties { follow, target, squash })
		.is_err()
	{
		unreachable!("`Effects` registers once");
	}
	let id = register_extension(ExtensionDesc {
		name:       "follow",
		properties: vec![follow],
		paints:     None,
		transforms: Some(|style| of(style).is_some()),
		prepare:    None,
		finish:     None,
		create:     |_| -> Box<dyn ElementExtension> { Box::new(Extension::default()) },
	});
	if EXTENSION.set(id).is_err() {
		unreachable!("`Effects` registers once");
	}
}

struct Entry {
	state:           FollowState,
	last:            f64,
	/// When its current run of motion started (it last left rest): a
	/// motion cap paces it only after its grace.
	since:           f64,
	target:          DVec2,
	initialized:     bool,
	active:          bool,
	scale:           DVec2,
	segment:         FollowState,
	segment_target:  DVec2,
	animated_target: Option<u64>,
}

fn params(style: &ComputedStyle) -> Option<FollowParams> {
	let value = of(style)?;
	Some(FollowParams::new(
		f64::from(value.frequency),
		f64::from(value.damping),
		f64::from(value.response),
	))
}

fn target_value(value: &Value, style: &ComputedStyle, size: Size) -> DVec2 {
	match value {
		Value::LengthPair(lengths) => DVec2::new(
			f64::from(lengths[0].resolve(&style.length_context(size.w))),
			f64::from(lengths[1].resolve(&style.length_context(size.h))),
		),
		_ => DVec2::ZERO,
	}
}

/// CSS follow as an element extension: holds the document's followers.
/// Registration happens only on style changes; sampling does not scan every
/// node in the document.
#[derive(Default)]
struct Extension {
	entries: HashMap<NodeId, Entry>,
	dirty:   Vec<NodeId>,
	samples: Vec<(Property, Value)>,
	active:  bool,
}

impl Extension {
	/// Releases removed node state without a later timer or callback.
	fn remove(&mut self, node: NodeId) {
		if self.entries.remove(&node).is_some() {
			self.active = self.entries.values().any(|entry| entry.active);
		}
	}

	/// Advances opted-in nodes to the document time, or replays `seek`
	/// seconds of their current segment.
	fn sample(&mut self, doc: &mut Document, seek: Option<f64>) {
		if self.entries.is_empty() {
			return;
		}
		let Properties { target: target_p, squash: squash_p, .. } = properties();
		let mut active = false;
		let mut wake: Option<f64> = None;
		let samples = &mut self.samples;
		let dirty = &mut self.dirty;
		self.entries.retain(|&node, entry| {
			let Some(n) = doc.nodes.get(node) else {
				return false;
			};
			// Motion starting from rest is new: it plays its grace uncapped.
			let since = if entry.active { entry.since } else { doc.now };
			let capped = if seek.is_none() {
				doc.capped_extension_time(node, since)
			} else {
				None
			};
			let now = capped.unwrap_or(doc.now);
			let visible = n.layout().has_box && doc.is_attached(node);
			let waiting = capped.is_some()
				&& now <= entry.last
				&& entry.initialized
				&& visible
				&& !doc.reduced_motion;
			if waiting && entry.active {
				active = true;
				let at = doc.next_extension_sample(Some((node, since)));
				wake = Some(wake.map_or(at, |wake| wake.min(at)));
				return true;
			}
			let style = &n.style().computed;
			let Some(params) = params(style) else {
				return false;
			};
			let size = Size::new(n.layout().width, n.layout().height);
			let animated_target = n.anim().running_source(target_p);
			let sample_target = |samples: &[(Property, Value)]| {
				let value = samples
					.iter()
					.find(|(p, _)| *p == target_p)
					.map_or_else(|| n.style().base.get(target_p), |(_, v)| v);
				target_value(value, style, size)
			};
			let target = if let Some(seconds) = seek.filter(|_| animated_target.is_some()) {
				n.anim()
					.sample_seek(&n.style().base, now, seconds * 1000.0, samples);
				sample_target(samples)
			} else {
				target_value(style.get(target_p), style, size)
			};
			if waiting {
				entry.active = target != entry.target;
				if entry.active {
					active = true;
					let at = doc.next_extension_sample(Some((node, since)));
					wake = Some(wake.map_or(at, |wake| wake.min(at)));
				}
				return true;
			}
			entry.state.retune(params);
			entry.segment.retune(params);
			let squash = match style.get(squash_p) {
				Value::Number(v) => f64::from(*v),
				_ => 0.0,
			};
			let before = (entry.state.position, entry.scale);
			let dt = ((now - entry.last) / 1000.0).max(0.0);
			if !entry.initialized || doc.reduced_motion || !visible {
				entry.state.snap(target);
				entry.segment = entry.state;
				entry.segment_target = target;
				entry.initialized = visible;
			} else {
				if (animated_target.is_some() && animated_target != entry.animated_target)
					|| (animated_target.is_none() && target != entry.target)
				{
					entry.segment = entry.state;
					entry.segment_target = entry.target;
				}
				if let Some(seconds) = seek {
					entry.state = entry.segment;
					if animated_target.is_some() && seconds > 0.0 {
						// Replay the actual CSS timing/keyframe curve, not a
						// fabricated linear path to the sought endpoint.
						#[expect(
							clippy::cast_possible_truncation,
							clippy::cast_sign_loss,
							reason = "bounded replay count"
						)]
						let count = (seconds * 120.0).ceil().clamp(1.0, 4096.0) as u32;
						let h = seconds / f64::from(count);
						let mut previous = entry.segment_target;
						for step in 1..=count {
							let sample_ms = f64::from(step) * h * 1000.0;
							n.anim()
								.sample_seek(&n.style().base, now, sample_ms, samples);
							let target = sample_target(samples);
							let velocity = (target - previous) / h;
							entry.state.advance(target, velocity, h);
							previous = target;
						}
					} else {
						entry.state.advance(target, DVec2::ZERO, seconds);
					}
				} else {
					let velocity =
						if (animated_target.is_some() || entry.animated_target.is_some()) && dt > 0.0 {
							(target - entry.target) / dt
						} else {
							DVec2::ZERO
						};
					entry.state.advance(target, velocity, dt);
				}
			}
			let was_active = entry.active;
			entry.active = visible && !entry.state.is_settled(target);
			if !entry.active {
				entry.state.snap(target);
			} else if !was_active {
				entry.since = doc.now;
			}
			if animated_target.is_none() && entry.animated_target.is_some() {
				// Finish the last moving-input step before retaining the physical
				// tail. A paint/flush at the same time must not rebase it again.
				entry.segment = entry.state;
				entry.segment_target = target;
			}
			entry.scale = entry.state.scale(0.00002, squash);
			entry.target = target;
			entry.animated_target = animated_target;
			entry.last = now;
			if entry.active {
				active = true;
				let at = if capped.is_some() {
					doc.next_extension_sample(Some((node, entry.since)))
				} else {
					doc.now + 1000.0 / 120.0
				};
				wake = Some(wake.map_or(at, |wake| wake.min(at)));
			}
			if before != (entry.state.position, entry.scale) {
				dirty.push(node);
			}
			true
		});
		self.active = active;
		for &node in &self.dirty {
			// Geometry/a11y/hit testing are invalidated together. No layout or
			// subtree raster work: only the transformed layer needs recompositing.
			doc.extension_transform_changed(node);
		}
		self.dirty.clear();
		if let Some(at) = wake {
			doc.wake_at(at);
		}
	}
}

impl ElementExtension for Extension {
	/// Called from style finalization; never forces layout.
	fn style_changed(
		&mut self,
		doc: &mut Document,
		node: NodeId,
		style: &ComputedStyle,
	) -> Interest {
		let Some(params) = params(style) else {
			self.remove(node);
			return Interest::Ignore;
		};
		if let Some(entry) = self.entries.get_mut(&node) {
			entry.state.retune(params);
			entry.segment.retune(params);
		} else {
			let state = FollowState::new(params, DVec2::ZERO);
			self.entries.insert(node, Entry {
				state,
				last: doc.now,
				since: doc.now,
				target: DVec2::ZERO,
				initialized: false,
				active: false,
				scale: DVec2::ONE,
				segment: state,
				segment_target: DVec2::ZERO,
				animated_target: None,
			});
		}
		Interest::Track
	}

	/// Advances followers after CSS animation sampling and layout; never
	/// installs inline styles.
	fn flushed(&mut self, doc: &mut Document) {
		self.sample(doc, None);
	}

	/// `motion-at` samples the current target segment from its retained
	/// initial state. Animated inputs replay their actual retained CSS
	/// timing/keyframe curve at 120Hz (at most 4096 steps for very long
	/// seeks); constant targets use one exact analytic step. Replay precedes
	/// animation completion so even the final input step retains its curve.
	/// Once the input finishes, seeks address the physical tail from its
	/// retained position and velocity. Repeated seeks and flushes do not
	/// accumulate error.
	fn seek(&mut self, doc: &mut Document, ms: f64) {
		if !ms.is_finite() {
			return;
		}
		self.sample(doc, Some(ms.max(0.0) / 1000.0));
	}

	fn active(&self, _doc: &Document) -> bool {
		self.active
	}

	fn motion_due(&self, doc: &Document) -> Option<f64> {
		if !self.active {
			return None;
		}
		self
			.entries
			.iter()
			.filter(|(_, entry)| entry.active)
			.map(|(&node, entry)| doc.next_extension_sample(Some((node, entry.since))))
			.reduce(f64::min)
	}

	/// Additional transform around the authored transform origin.
	fn transform(&self, _doc: &Document, node: NodeId, origin: Vec2) -> Option<Mat4> {
		let entry = self.entries.get(&node)?;
		let translation = entry.state.position.as_vec2().extend(0.0);
		#[expect(clippy::cast_possible_truncation, reason = "bounded scale factors")]
		let scale = Vec3::new(entry.scale[0] as f32, entry.scale[1] as f32, 1.0);
		let origin = Vec3::new(origin[0], origin[1], 0.0);
		Some(
			Mat4::from_translation(translation + origin)
				* Mat4::from_scale(scale)
				* Mat4::from_translation(-origin),
		)
	}

	fn removed(&mut self, _doc: &mut Document, node: NodeId) {
		self.remove(node);
	}
}

/// Computes a smoothly clamped elliptical gaze offset (CSS px) from `origin`
/// toward `pointer`, bounded inside `±max` with hyperbolic radial saturation
/// over `reach` px. Returns [`Vec2::ZERO`] for non-finite inputs or
/// non-positive radii.
pub fn gaze_offset(pointer: Vec2, origin: Vec2, max: Vec2, reach: f32) -> Vec2 {
	if !pointer.is_finite()
		|| !origin.is_finite()
		|| !max.is_finite()
		|| !reach.is_finite()
		|| max.x <= 0.0
		|| max.y <= 0.0
		|| reach <= 0.0
	{
		return Vec2::ZERO;
	}
	let delta = pointer - origin;
	let dist = delta.length();
	if dist <= 1e-4 {
		return Vec2::ZERO;
	}
	let dir = delta / dist;
	let mag = dist / (dist + reach);
	Vec2::new(dir.x * max.x * mag, dir.y * max.y * mag)
}

/// CSS follow queries and helpers on a [`Document`].
pub trait DocumentFollow {
	/// Whether this CSS follower is currently moving toward its target.
	fn follow_active(&self, node: NodeId) -> bool;

	/// Current analytic state of a CSS follower; `None` for ordinary nodes.
	/// Read after `update`/`flush` when inspecting newly changed CSS.
	fn follow_sample(&self, node: NodeId) -> Option<FollowState>;

	/// Updates `-stencil-follow-target` on `node` to `offset` (CSS px).
	/// Snaps to [`Vec2::ZERO`] when reduced motion is active or `offset` is
	/// non-finite.
	fn set_follow_target(&mut self, node: NodeId, offset: Vec2);
}

impl DocumentFollow for Document {
	fn follow_active(&self, node: NodeId) -> bool {
		entry(self, node).is_some_and(|entry| entry.active)
	}

	fn follow_sample(&self, node: NodeId) -> Option<FollowState> {
		entry(self, node).map(|entry| entry.state)
	}

	fn set_follow_target(&mut self, node: NodeId, offset: Vec2) {
		if !self.contains(node) {
			return;
		}
		let target = if self.reduced_motion || !offset.is_finite() {
			Vec2::ZERO
		} else {
			offset
		};
		self.style(node).set(
			target_property(),
			Value::LengthPair([Length::Px(target.x), Length::Px(target.y)]),
		);
	}
}

/// `node`'s follower state in `doc`.
fn entry(doc: &Document, node: NodeId) -> Option<&Entry> {
	let id = *EXTENSION.get()?;
	doc.extension::<Extension>(id)?.entries.get(&node)
}

#[cfg(test)]
mod tests {
	use stencil_ui::Tag;

	use super::*;

	#[test]
	fn gaze_offset_clamps_within_ellipse_and_handles_degenerate_inputs() {
		let max = Vec2::new(3.0, 2.0);
		assert_eq!(gaze_offset(Vec2::new(10.0, 10.0), Vec2::new(10.0, 10.0), max, 120.0), Vec2::ZERO);
		assert_eq!(gaze_offset(Vec2::NAN, Vec2::ZERO, max, 120.0), Vec2::ZERO);
		assert_eq!(gaze_offset(Vec2::new(10.0, 0.0), Vec2::ZERO, max, 0.0), Vec2::ZERO);
		let far = gaze_offset(Vec2::new(10_000.0, 0.0), Vec2::ZERO, max, 120.0);
		assert!(far.x > 2.9 && far.x <= max.x && far.y.abs() < 1e-4);
		let diag = gaze_offset(Vec2::new(400.0, 400.0), Vec2::ZERO, max, 100.0);
		let norm = (diag.x / max.x).hypot(diag.y / max.y);
		assert!(diag.x > 0.0 && diag.y > 0.0 && norm <= 1.0);
	}

	#[test]
	fn set_follow_target_respects_reduced_motion() {
		<crate::Effects as stencil_ui::Plugin>::register();
		let mut doc = Document::new();
		assert!(
			doc.add_sheet(
				"follow-test.css",
				".eyes { -stencil-follow: follow(4.5 0.82 0); width: 20px; height: 20px; }"
			)
			.is_empty()
		);
		let node = doc.create(Tag::Div);
		doc.add_class(node, "eyes");
		doc.append(doc.body(), node);
		doc.update(0.0);
		doc.set_follow_target(node, Vec2::new(2.5, -1.5));
		doc.update(16.0);
		assert!(doc.follow_active(node));
		doc.reduced_motion = true;
		doc.set_follow_target(node, Vec2::new(2.5, -1.5));
		doc.update(32.0);
		assert!(!doc.follow_active(node));
		assert_eq!(doc.follow_sample(node).unwrap().position, DVec2::ZERO);
	}
}
