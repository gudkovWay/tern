//! Pulling a picture away closes the lightbox, on the desktop and the phone
//! alike.
//!
//! A press on the picture (a finger, the mouse, a pen) or two fingers
//! scrolling on the trackpad over it, going up or down more than sideways
//! past [`SLOP`], pull it 1:1: it shrinks a little, the backdrop fades
//! (`--lb-dim`) and the chrome steps aside (`.tn-lb.pulling`); the image
//! view sees no more of the gesture. Let go past [`DISMISS_PX`] or flicked
//! on faster than [`DISMISS_SPEED`], the picture slides out the way it went
//! as the overlay fades (`.leaving`) and the lightbox closes [`LEAVE_MS`]
//! later; short of that it settles back. A picture larger than the view (zoomed
//! in) pans instead, a gesture that starts sideways stays the view's, and
//! neither the phone's Source nor its 3D viewer takes a pull.
//!
//! The trackpad goes on with a thrown gesture's momentum: the overlay stays
//! to swallow it (else it would scroll what the lightbox covered) until it
//! ends, a new gesture begins or [`COAST_MS`] pass.

use stencil_editor::ImageHandle;
use stencil_kit::motion::fling::VelocityTracker;
use stencil_ui::{
	Document, Event, EventKind, NodeId, PointerButton, ScrollPhase, TimerId,
	css::{Property as P, Transform},
	gfx::Vec2,
};

use super::Action;

/// How far a gesture moves before a pull is told from a pan (px).
const SLOP: f32 = 10.0;
/// How far a pulled picture goes before letting go closes the lightbox (px).
const DISMISS_PX: f32 = 110.0;
/// A flick on at least this fast closes it at any distance; one back this
/// fast keeps it open (px/s).
const DISMISS_SPEED: f64 = 700.0;
/// How far a sideways swipe goes before letting go steps to the next/previous image (px).
const SWIPE_PX: f32 = 64.0;
/// A sideways flick at least this fast steps at any distance (px/s).
const SWIPE_SPEED: f64 = 450.0;
/// How long the picture slides out before the lightbox closes (ms), as
/// `.tn-lb.leaving` fades it.
const LEAVE_MS: f64 = 200.0;
/// How long, once it slid out, the overlay waits at most for the trackpad's
/// momentum to end (ms).
const COAST_MS: f64 = 1000.0;

/// Pull gesture state stored on `.tn-lb`.
struct PullState {
	frame: NodeId,
	pull:  Pull,
}

/// Where the lightbox's pull stands.
#[derive(Default)]
enum Pull {
	/// No gesture on the picture.
	#[default]
	Idle,
	/// A gesture on the picture, being judged or pulling.
	Held(Box<Grip>),
	/// Let go far enough: the picture slides out.
	Leaving {
		/// Closes the lightbox: once the slide played, or the coast's
		/// deadline.
		timer:    TimerId,
		/// The trackpad's momentum still coasts.
		coasting: bool,
		/// The slide played.
		out:      bool,
	},
}

/// Locked axis of a held gesture once it crosses [`SLOP`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
	Undecided,
	Vertical,
	Horizontal,
}

/// A gesture holding the picture.
struct Grip {
	/// What holds it.
	by:       By,
	/// Travel since it began (px, positive right and down).
	travel:   Vec2,
	/// Locked gesture direction.
	axis:     Axis,
	/// Samples of its travel, for a flick.
	velocity: VelocityTracker,
}

/// What holds the picture.
#[derive(Clone, Copy)]
enum By {
	/// A pointer pressed at this viewport point.
	Press(Vec2),
	/// Two fingers scrolling on the trackpad.
	Trackpad,
}

impl Grip {
	/// A gesture by `by` beginning at `time` (ms), boxed for [`Pull::Held`].
	fn new(by: By, time: f64) -> Box<Self> {
		let mut velocity = VelocityTracker::default();
		velocity.add(time, 0.0, 0.0);
		Box::new(Self { by, travel: Vec2::ZERO, axis: Axis::Undecided, velocity })
	}
}

/// Listens on overlay `root` for pulls, in the capture phase: a pull takes
/// the gesture before the image view sees it.
pub(super) fn wire(ui: &mut Document, root: NodeId, frame: NodeId) {
	ui.set_state(root, PullState { frame, pull: Pull::Idle });
	ui.on_capture_event(root, EventKind::PointerDown, press);
	ui.on_capture_event(root, EventKind::PointerMove, moved);
	ui.on_capture_event(root, EventKind::PointerUp, lifted);
	ui.on_capture_event(root, EventKind::PointerCancel, canceled);
	ui.on_capture_event(root, EventKind::Wheel, wheel);
}

/// Lets go of a held gesture, settling a pulled picture back (another image
/// shows, another gesture begins); a picture sliding out goes on.
pub(super) fn reset(ui: &mut Document, root: NodeId) {
	let Some(mut state) = ui.take_state::<PullState>(root) else {
		return;
	};
	if let Pull::Held(grip) = &state.pull {
		if grip.axis != Axis::Undecided {
			settle(ui, root, state.frame);
		}
		state.pull = Pull::Idle;
	}
	ui.set_state(root, state);
}

/// Stops the timer of a picture sliding out (the lightbox closes).
pub(super) fn stop(ui: &mut Document, root: NodeId) {
	let timer = match ui.state::<PullState>(root) {
		Some(PullState { pull: Pull::Leaving { timer, .. }, .. }) => *timer,
		_ => return,
	};
	ui.cancel_timer_for(root, timer);
}

/// Whether a gesture at `target` may pull the shown picture: it cannot pan
/// (fitted, or settling back there), the gesture is in the frame or the
/// margin around it, off the view's own chrome over it (a GIF's controls, the
/// info card), and the phone's Source does not cover it.
fn grabbable(ui: &Document, root: NodeId, target: NodeId) -> bool {
	let image_ok = match ui.state::<ImageHandle>(root).and_then(|v| v.get(ui)) {
		Some(v) => !v.pannable(),
		None => ui.has_class(root, "gallery"),
	};
	image_ok
		&& !ui.has_class(root, "source")
		&& (target == root || ui.closest(target, ".tn-lb-frame").is_some())
		&& ui
			.closest(target, ".ed-anim, .ed-info, .tn-lb-strip, .tn-lb-bar, .tn-lb-top, .tn-lb-foot, .tn-lb-nav")
			.is_none()
}

/// A press: on a picture that cannot pan it may pull it.
fn press(ui: &mut Document, ev: &mut Event) {
	let root = ev.current;
	reset(ui, root);
	let Some(mut state) = ui.take_state::<PullState>(root) else {
		return;
	};
	if matches!(state.pull, Pull::Idle)
		&& ev.button == PointerButton::Primary
		&& grabbable(ui, root, ev.target)
	{
		state.pull = Pull::Held(Grip::new(By::Press(Vec2::new(ev.x, ev.y)), ev.time));
	}
	ui.set_state(root, state);
}

/// Where the pointer holding the picture pressed.
fn pressed_at(ui: &Document, root: NodeId) -> Option<Vec2> {
	match &ui.state::<PullState>(root)?.pull {
		Pull::Held(grip) => match grip.by {
			By::Press(at) => Some(at),
			By::Trackpad => None,
		},
		_ => None,
	}
}

/// The pointer moves: [`follow`]; a pull keeps the move from the view.
fn moved(ui: &mut Document, ev: &mut Event) {
	let root = ev.current;
	let Some(at) = pressed_at(ui, root) else {
		return;
	};
	if follow(ui, root, Vec2::new(ev.x, ev.y) - at, ev.time) {
		ev.stop();
	}
}

/// The pointer lifts: [`release`]. The view sees it, ending its drag.
fn lifted(ui: &mut Document, ev: &mut Event) {
	let root = ev.current;
	let Some(at) = pressed_at(ui, root) else {
		return;
	};
	follow(ui, root, Vec2::new(ev.x, ev.y) - at, ev.time);
	release(ui, root, ev.time);
}

/// The press ended without a release (a second finger came for a pinch):
/// the picture settles back.
fn canceled(ui: &mut Document, ev: &mut Event) {
	let root = ev.current;
	if pressed_at(ui, root).is_some() {
		reset(ui, root);
	}
}

/// Two fingers scroll on the trackpad: a phased gesture over a picture that
/// cannot pan pulls it as a press does; while the picture slides out, the
/// gesture's momentum is swallowed.
fn wheel(ui: &mut Document, ev: &mut Event) {
	let root = ev.current;
	if let Some(PullState { pull: Pull::Leaving { coasting, out, .. }, .. }) =
		ui.state_mut::<PullState>(root)
	{
		ev.prevent();
		ev.stop();
		*coasting = matches!(ev.momentum, ScrollPhase::Began | ScrollPhase::Changed);
		if *out && !*coasting {
			ui.emit(root, Action::Close);
		}
		return;
	}
	if !ev.precise || ev.momentum != ScrollPhase::None {
		return;
	}
	match ev.phase {
		ScrollPhase::Began => {
			reset(ui, root);
			let Some(mut state) = ui.take_state::<PullState>(root) else {
				return;
			};
			if grabbable(ui, root, ev.target) {
				state.pull = Pull::Held(Grip::new(By::Trackpad, ev.time));
			}
			ui.set_state(root, state);
		},
		ScrollPhase::Changed => {},
		ScrollPhase::Ended => {
			if release(ui, root, ev.time) {
				ev.prevent();
				ev.stop();
			}
			return;
		},
		ScrollPhase::Canceled => {
			reset(ui, root);
			return;
		},
		ScrollPhase::None => return,
	}
	let travel = match ui.state::<PullState>(root).map(|s| &s.pull) {
		Some(Pull::Held(grip)) if matches!(grip.by, By::Trackpad) => grip.travel,
		_ => return,
	};
	// Wheel deltas scroll content: the picture moves against them.
	if follow(ui, root, travel - ev.delta, ev.time) {
		ev.prevent();
		ev.stop();
	}
}

/// The gesture traveled `travel` in all by `time` (ms): once it goes up or
/// down more than sideways past [`SLOP`] it pulls the picture 1:1, shrinking
/// it a little as the backdrop fades; sideways first, it lets go. Whether
/// it pulls (the gesture is then the pull's alone).
fn follow(ui: &mut Document, root: NodeId, travel: Vec2, time: f64) -> bool {
	let Some(mut state) = ui.take_state::<PullState>(root) else {
		return false;
	};
	let Pull::Held(grip) = &mut state.pull else {
		ui.set_state(root, state);
		return false;
	};
	grip.travel = travel;
	grip
		.velocity
		.add(time, f64::from(travel.x), f64::from(travel.y));
	if grip.axis == Axis::Undecided {
		if travel.y.abs() > SLOP && travel.y.abs() > travel.x.abs() {
			grip.axis = Axis::Vertical;
			ui.add_class(root, "pulling");
		} else if matches!(grip.by, By::Press(_))
			&& ui.has_class(root, "gallery")
			&& travel.x.abs() > SLOP
			&& travel.x.abs() > travel.y.abs()
		{
			grip.axis = Axis::Horizontal;
			ui.add_class(root, "swiping");
		} else {
			if travel.x.abs() > SLOP {
				state.pull = Pull::Idle;
			}
			ui.set_state(root, state);
			return false;
		}
	}
	match grip.axis {
		Axis::Vertical => {
			let pulled = pulled(ui, root, travel.y);
			ui.style(state.frame)
				.set(P::Transform, transform(travel.y, pulled));
			ui.style(root).var("--lb-alpha", 1.0 - 0.7 * pulled);
		},
		Axis::Horizontal => {
			ui.style(state.frame)
				.set(P::Transform, [Transform::translate_x(travel.x)]);
		},
		Axis::Undecided => {},
	}
	ui.set_state(root, state);
	true
}

/// The gesture let go at `time` (ms): pulled past [`DISMISS_PX`] or flicked
/// on, the picture slides out and the lightbox closes; else it settles
/// back. Whether it pulled.
fn release(ui: &mut Document, root: NodeId, time: f64) -> bool {
	let Some(mut state) = ui.take_state::<PullState>(root) else {
		return false;
	};
	let Pull::Held(grip) = &state.pull else {
		ui.set_state(root, state);
		return false;
	};
	if grip.axis == Axis::Undecided {
		state.pull = Pull::Idle;
		ui.set_state(root, state);
		return false;
	}
	if grip.axis == Axis::Horizontal {
		let dx = grip.travel.x;
		let along = grip.velocity.velocity(time).x * f64::from(dx.signum());
		settle(ui, root, state.frame);
		state.pull = Pull::Idle;
		ui.set_state(root, state);
		if (dx.abs() > SWIPE_PX && along > -SWIPE_SPEED) || along > SWIPE_SPEED {
			ui.emit(root, Action::Step(dx < 0.0));
		}
		return true;
	}
	let dy = grip.travel.y;
	// The release's speed along the pull: negative flicks back.
	let along = grip.velocity.velocity(time).y * f64::from(dy.signum());
	if (dy.abs() > DISMISS_PX && along > -DISMISS_SPEED) || along > DISMISS_SPEED {
		let out = dy.signum() * ui.box_size(root).h;
		let pulled = pulled(ui, root, dy);
		ui.remove_class(root, "pulling");
		ui.add_class(root, "leaving");
		ui.style(state.frame)
			.set(P::Transform, transform(out, pulled));
		let timer = ui.after_for(root, LEAVE_MS, move |doc| slid(doc, root));
		state.pull = Pull::Leaving { timer, coasting: false, out: false };
	} else {
		settle(ui, root, state.frame);
		state.pull = Pull::Idle;
	}
	ui.set_state(root, state);
	true
}

/// The slide played: the lightbox closes, unless the trackpad's momentum
/// still coasts (then once it ends, at the latest [`COAST_MS`] on).
fn slid(ui: &mut Document, root: NodeId) {
	let Some(mut state) = ui.take_state::<PullState>(root) else {
		return;
	};
	if let Pull::Leaving { timer, coasting: true, out } = &mut state.pull {
		*out = true;
		*timer = ui.after_for(root, COAST_MS, move |doc| {
			doc.emit(root, Action::Close);
		});
		ui.set_state(root, state);
	} else {
		ui.set_state(root, state);
		ui.emit(root, Action::Close);
	}
}

/// How far `dy` px pulls the picture, as a share of the overlay's height
/// (`0..=1`).
fn pulled(ui: &Document, root: NodeId, dy: f32) -> f32 {
	(dy.abs() / ui.box_size(root).h.max(1.0)).min(1.0)
}

/// The frame's transform `dy` px off its rest, `pulled` of the way.
fn transform(dy: f32, pulled: f32) -> [Transform; 2] {
	[Transform::translate_y(dy), Transform::scale(1.0 - 0.15 * pulled)]
}

/// Puts a pulled picture back where it rests (CSS eases it there).
fn settle(ui: &mut Document, root: NodeId, frame: NodeId) {
	ui.style(frame).clear(P::Transform);
	ui.style(root).clear_var("--lb-alpha");
	ui.remove_class(root, "pulling");
	ui.remove_class(root, "swiping");
}
