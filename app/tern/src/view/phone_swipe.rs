//! Swipe a row aside on the phone (the drawer's tab and pane rows, the Hosts
//! page's hosts).
//!
//! A finger moving it left reveals its actions under it, following
//! 1:1 and rubber-banding past them. Let go past half of them (or thrown
//! left) it stays open on them, a light impact as it snaps; short of that
//! it closes. Dragged past [`FULL`] of its width, the last action (Close,
//! Disconnect) arms with a rigid impact and runs on release. A tap on the
//! open row ([`swallow`]), or a press on another, closes it; a swipe's release
//! clicks nothing. Nothing is swipe-only: a tab's and a host's actions are also
//! in the row's long-press menu, a pane's among the search pill's actions once
//! it has focus.
//!
//! Rows opt in with [`wrap`] (the clip box the row and its actions sit in)
//! and [`actions`] (the buttons under the row); [`wire`] subscribes a box
//! mounted another way. One row swipes at a time
//! (the state lives in [`Swipes`], a field of the phone shell). The engine's
//! gesture arena ([`data-gesture-drag`](stencil_ui::Document::gesture_won))
//! holds the press once the finger passes its slop sideways, so vertical
//! drags and the drawer's own drag still scroll and pan.

use std::{borrow::Cow, rc::Rc};

use stencil_math::Vec2;
use stencil_ui::{
	Document, Event, EventKind, Key, NodeId, PointerButton, Sheet, Tag, TimerId,
	css::{Property as P, Transform},
	sheet, ui,
};
use tern_icons::Icon;

use super::{
	Tern,
	touch::{self, Haptic},
};

/// Stylesheet for [`ConfirmGate`] (`KineticSwipeConfirm`).
pub(in crate::view) const CONFIRM_SHEET: Sheet = sheet!("../../styles/phone-confirm.css", effects);

/// The share of the row's width past which the last action arms.
const FULL: f32 = 0.6;
/// How fast a release moving left keeps the row open, however far (px/ms).
const FLING: f32 = 0.35;
/// How far a swipe moves past the actions for each px the finger goes on,
/// beyond them.
const RUBBER: f32 = 0.35;

/// One action under a row.
pub struct Act {
	/// Its label.
	label: Cow<'static, str>,
	/// Its tone class (`park`, `close`, …; `phone.css`).
	tone:  &'static str,
	/// What it does.
	run:   Rc<dyn Fn(&mut Tern)>,
}

impl Act {
	/// An action labelled `label`, toned `tone`, running `run`.
	pub fn new(
		label: impl Into<Cow<'static, str>>,
		tone: &'static str,
		run: impl Fn(&mut Tern) + 'static,
	) -> Self {
		Self { label: label.into(), tone, run: Rc::new(run) }
	}
}

/// The row a finger swipes, and the one left open.
#[derive(Default)]
pub struct Swipes {
	/// A press on a row that may become a swipe, or the swipe under way.
	press: Option<Press>,
	/// The row left open on its actions: its wrap.
	open:  Option<NodeId>,
}

/// A press on a row.
#[derive(Clone, Copy)]
struct Press {
	/// The row's wrap.
	wrap:   NodeId,
	/// The row.
	row:    NodeId,
	/// Where it started.
	x0:     f32,
	y0:     f32,
	/// Where the row was (px, ≤ 0: open on its actions).
	from:   f32,
	/// Where it is.
	at:     f32,
	/// Moving sideways: a swipe.
	moving: bool,
	/// Past [`FULL`]: the last action runs on release.
	armed:  bool,
	/// The last move's position and time, for the release's speed.
	last:   (f32, f64),
	/// The release's speed (px/ms, negative: left).
	v:      f32,
}

/// Mounts the clip box a swipeable row and its actions sit in, into
/// `parent`. A fresh box each call (never retained by site), so a caller
/// reconciling many rows gets one per row.
pub fn wrap(ui: &mut Document, parent: NodeId) -> NodeId {
	let node = ui.create(Tag::Div);
	ui.append(parent, node);
	ui!(patch ui, node => <div class="ph-sw"/>);
	wire(ui, node);
	node
}

/// Subscribes an existing clip box `wrap` to the swipe's pointer events,
/// at most once (a reused box keeps its listening). [`wrap`] calls it as it
/// mounts one; its row and actions go in with [`actions`].
pub fn wire(ui: &mut Document, wrap: NodeId) {
	if ui.state::<Wired>(wrap).is_some() {
		return;
	}
	ui.set_state(wrap, Wired);
	ui.on_event(wrap, EventKind::PointerDown, down);
	ui.on_event(wrap, EventKind::PointerMove, moved);
	ui.on_event(wrap, EventKind::PointerUp, up);
	ui.on_event(wrap, EventKind::PointerCancel, cancel);
}

/// Marker so [`wire`] attaches a wrap's listeners at most once.
struct Wired;

/// Mounts `acts` under `row` (in `wrap`), right to left as listed; the last
/// is the full swipe's.
pub fn actions(ui: &mut Document, wrap: NodeId, row: NodeId, acts: Vec<Act>) {
	let under = ui.create(Tag::Div);
	ui.append(wrap, under);
	ui.insert_before(wrap, under, Some(row));
	ui!(patch ui, under => <div class="ph-sw-acts" aria-hidden="true"/>);
	ui.add_class(row, "ph-sw-row");
	for act in acts {
		let Act { label, tone, run } = act;
		let b = ui.create(Tag::Button);
		ui.append(under, b);
		ui!(patch ui, b =>
			<button class="ph-sw-act" data-tone={tone} tabindex="-1">{label.to_string()}</button>
		);
		ui.on_event(b, EventKind::Click, move |doc, ev| {
			ev.stop();
			let run = Rc::clone(&run);
			crate::view::defer(doc, move |app| {
				close(app);
				run(app);
			});
		});
	}
}

/// Whether a tap on a row closes the row left open instead of acting.
pub fn swallow(app: &mut Tern) -> bool {
	if app.phone_ui.bar.swipes.open.is_some() {
		close(app);
		return true;
	}
	false
}

/// Closes the open row.
pub fn close(app: &mut Tern) {
	if let Some(wrap) = app.phone_ui.bar.swipes.open.take()
		&& let Some(row) = row_of(&app.ui, wrap)
	{
		settle(app, wrap, row, 0.0);
	}
}

/// The row in `wrap`.
fn row_of(doc: &Document, wrap: NodeId) -> Option<NodeId> {
	doc.children(wrap)
		.iter()
		.copied()
		.find(|&c| doc.has_class(c, "ph-sw-row"))
}

/// How wide `wrap`'s actions are (px).
fn reach(app: &mut Tern, wrap: NodeId) -> f32 {
	let acts = app
		.ui
		.children(wrap)
		.iter()
		.copied()
		.find(|&c| app.ui.has_class(c, "ph-sw-acts"));
	acts.map_or(0.0, |a| app.ui.rect(a).raw().w)
}

/// A press on a row: may become a swipe; another row left open closes.
fn down(doc: &mut Document, ev: &mut Event) {
	if ev.button != PointerButton::Primary {
		return;
	}
	let wrap = ev.current;
	if row_of(doc, wrap).is_none() {
		return;
	}
	// The drawer's own sideways drag stays off a row a finger swipes.
	ev.stop();
	let (x, y, time) = (ev.x, ev.y, ev.time);
	crate::view::defer(doc, move |app| swipe_down(app, wrap, x, y, time));
}

/// The finger moving: once the gesture arena gave the row the press, it
/// follows it, and its release clicks nothing.
fn moved(doc: &mut Document, ev: &mut Event) {
	let wrap = ev.current;
	let won = doc.gesture_won(wrap);
	let (x, y, time) = (ev.x, ev.y, ev.time);
	crate::view::defer(doc, move |app| swipe_moved(app, wrap, x, y, time, won));
}

/// The finger lifted: an armed full swipe runs the last action; else the
/// row settles open (past half its actions, or thrown left) or closed.
fn up(doc: &mut Document, _: &mut Event) {
	crate::view::defer(doc, swipe_up);
}

/// The system took the pointer: the row goes back where it was.
fn cancel(doc: &mut Document, _: &mut Event) {
	crate::view::defer(doc, swipe_cancel);
}

/// Sets up a press on `wrap`'s row: what the row was, and the ways the
/// arena may give the finger the press.
fn swipe_down(app: &mut Tern, wrap: NodeId, x: f32, y: f32, time: f64) {
	if !app.ui.contains(wrap) {
		return;
	}
	let Some(row) = row_of(&app.ui, wrap) else {
		return;
	};
	if app.phone_ui.bar.swipes.open.is_some_and(|w| w != wrap) {
		close(app);
	}
	let from = if app.phone_ui.bar.swipes.open == Some(wrap) {
		-reach(app, wrap)
	} else {
		0.0
	};
	// Toward the actions, or back to rest from an open row.
	app.ui
		.set_attr(wrap, "data-gesture-drag", if from < 0.0 { "x" } else { "left" });
	app.phone_ui.bar.swipes.press = Some(Press {
		wrap,
		row,
		x0: x,
		y0: y,
		from,
		at: from,
		moving: false,
		armed: false,
		last: (x, time),
		v: 0.0,
	});
}

/// The finger on `wrap` moving to (`x`, `y`); `won`: the arena gave it the
/// press.
fn swipe_moved(app: &mut Tern, wrap: NodeId, x: f32, y: f32, time: f64, won: bool) {
	let Some(mut p) = app.phone_ui.bar.swipes.press else {
		return;
	};
	if p.wrap != wrap {
		return;
	}
	let d = Vec2::new(x, y) - Vec2::new(p.x0, p.y0);
	if !p.moving {
		if !won {
			return;
		}
		p.moving = true;
		app.ui.add_class(p.row, "ph-sw-drag");
	}
	if !app.ui.contains(p.row) || !app.ui.contains(p.wrap) {
		return;
	}
	let reach = reach(app, p.wrap);
	let width = app.ui.rect(p.wrap).raw().w.max(1.0);
	let raw = (p.from + d.x).min(0.0);
	// Past its actions the row moves on more slowly (rubber band).
	p.at = if raw < -reach {
		-reach + (raw + reach) * RUBBER
	} else {
		raw
	};
	let armed = -raw > width * FULL;
	if armed != p.armed {
		p.armed = armed;
		app.ui.toggle_class(p.wrap, "ph-sw-full", armed);
		if armed {
			touch::haptic(app, Haptic::Rigid);
		}
	}
	let dt = (time - p.last.1).max(1.0) as f32;
	p.v = (x - p.last.0) / dt;
	p.last = (x, time);
	app.ui
		.style(p.row)
		.set(P::Transform, Transform::translate_x(p.at));
	app.phone_ui.bar.swipes.press = Some(p);
}

/// The finger lifted [`swipe_moved`] to: an armed full swipe runs the last
/// action; else the row settles open (past half its actions, or thrown
/// left) or closed.
fn swipe_up(app: &mut Tern) {
	let Some(p) = app.phone_ui.bar.swipes.press.take() else {
		return;
	};
	if !p.moving {
		return;
	}
	app.ui.remove_class(p.row, "ph-sw-drag");
	app.ui.remove_class(p.wrap, "ph-sw-full");
	if p.armed {
		settle(app, p.wrap, p.row, 0.0);
		app.phone_ui.bar.swipes.open = None;
		let last = app
			.ui
			.children(p.wrap)
			.iter()
			.copied()
			.find(|&c| app.ui.has_class(c, "ph-sw-acts"))
			.and_then(|a| app.ui.children(a).last().copied());
		if let Some(last) = last {
			app.ui.click(last);
		}
		return;
	}
	let reach = reach(app, p.wrap);
	let open = p.v < -FLING || (p.v <= FLING && -p.at > reach / 2.0);
	if open {
		settle(app, p.wrap, p.row, -reach);
		if app.phone_ui.bar.swipes.open != Some(p.wrap) {
			touch::haptic(app, Haptic::Light);
		}
		app.phone_ui.bar.swipes.open = Some(p.wrap);
	} else {
		settle(app, p.wrap, p.row, 0.0);
		app.phone_ui.bar.swipes.open = None;
	}
}

/// The system took the pointer: the row goes back where it was.
fn swipe_cancel(app: &mut Tern) {
	let Some(p) = app.phone_ui.bar.swipes.press.take() else {
		return;
	};
	app.ui.remove_class(p.row, "ph-sw-drag");
	app.ui.remove_class(p.wrap, "ph-sw-full");
	settle(app, p.wrap, p.row, p.from);
}

/// Moves `row` to `at` on its spring (`phone.css`), its wrap marked open
/// while it rests on its actions.
fn settle(app: &mut Tern, wrap: NodeId, row: NodeId, at: f32) {
	if !app.ui.contains(wrap) || !app.ui.contains(row) {
		return;
	}
	app.ui.toggle_class(wrap, "ph-sw-open", at < 0.0);
	if at == 0.0 {
		app.ui.style(row).clear(P::Transform);
	} else {
		app.ui
			.style(row)
			.set(P::Transform, Transform::translate_x(at));
	}
}

// ── KineticSwipeConfirm (ConfirmGate) ────────────────────────────────────────

/// Normalized drag fraction past which the gate arms for commit on release.
pub const CONFIRM_THRESHOLD: f32 = 0.62;
/// Rubber-band damping factor past `1.0` travel.
const CONFIRM_RUBBER: f32 = 0.18;
/// Thumb width + horizontal track padding (px) subtracted from track width for travel.
const CONFIRM_THUMB_W: f32 = 66.0;
const CONFIRM_TRACK_PAD: f32 = 10.0;
/// Duration (ms) for accessible press-and-hold confirmation fallback.
const CONFIRM_HOLD_MS: f64 = 520.0;

/// Visual semantic tone for [`ConfirmSpec`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConfirmTone {
	/// Default warm ember-to-violet gradient.
	#[default]
	Ember,
	/// Amber warning gradient (e.g., host reboot).
	Warn,
	/// Crimson danger gradient (e.g., host poweroff / destructive delete).
	Danger,
}

impl ConfirmTone {
	const fn attr(self) -> &'static str {
		match self {
			Self::Ember => "ember",
			Self::Warn => "warn",
			Self::Danger => "danger",
		}
	}
}

/// Three-phase lifecycle of `KineticSwipeConfirm`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConfirmPhase {
	/// Phase 1: Waiting for drag/hold past threshold.
	#[default]
	Armed,
	/// Phase 2: Released past threshold; luminous execution bar runs while async op executes.
	InFlight,
	/// Phase 3: Action settled; full-perimeter glow + checkmark.
	Resolved,
	/// Transient error shake before snapping back to [`Self::Armed`].
	Error,
}

impl ConfirmPhase {
	const fn attr(self) -> &'static str {
		match self {
			Self::Armed => "armed",
			Self::InFlight => "inflight",
			Self::Resolved => "resolved",
			Self::Error => "error",
		}
	}
}

/// Specification for mounting a reusable [`mount_confirm_gate`] (`KineticSwipeConfirm`).
pub struct ConfirmSpec {
	/// Resting track prompt (`"Swipe to confirm"`).
	pub prompt:              Cow<'static, str>,
	/// Prompt shown once drag crosses [`CONFIRM_THRESHOLD`] (`"Release to confirm"`).
	pub release_prompt:      Cow<'static, str>,
	/// Status label shown over the Phase 2 luminous execution bar.
	pub inflight_label:      Cow<'static, str>,
	/// Outcome label shown beside the Phase 3 checkmark and perimeter glow.
	pub resolved_label:      Cow<'static, str>,
	/// Accessible label shown when `reduce_motion` switches to hold/tap confirmation.
	pub hold_fallback_label: Cow<'static, str>,
	/// Quiet left caption under the track.
	pub hint_left:           Cow<'static, str>,
	/// Quiet right caption under the track.
	pub hint_right:          Cow<'static, str>,
	/// Semantic color tone for the aura, `flux()` bar, and perimeter glow.
	pub tone:                ConfirmTone,
	/// Initial lifecycle phase.
	pub phase:               ConfirmPhase,
	/// Icon displayed inside the draggable thumb pill.
	pub icon:                Icon,
	/// Callback invoked once the user commits past threshold (or completes reduced-motion fallback).
	pub on_commit:           Rc<dyn Fn(&mut Tern)>,
}

struct GateState {
	track:          NodeId,
	aura:           NodeId,
	fill:           NodeId,
	thumb:          NodeId,
	label:          NodeId,
	prompt:         String,
	release_prompt: String,
	inflight_label: String,
	resolved_label: String,
	hold_label:     String,
	phase:          ConfirmPhase,
	reduced:        bool,
	// Active drag state
	dragging:       bool,
	x0:             f32,
	progress:       f32,
	armed:          bool,
	// Accessible reduced-motion / keyboard hold fallback
	hold_timer:     Option<TimerId>,
	tap_armed:      bool,
	on_commit:      Rc<dyn Fn(&mut Tern)>,
}

/// Computes normalized drag progress (`0.0..=1.18`) from horizontal displacement
/// `dx` over available thumb `travel`, applying gentle rubber-band resistance
/// beyond `1.0`.
#[must_use]
pub fn confirm_progress(dx: f32, travel: f32) -> f32 {
	if travel <= 1.0 || dx <= 0.0 {
		return 0.0;
	}
	let raw = dx / travel;
	if raw <= 1.0 {
		raw
	} else {
		(1.0 + (raw - 1.0) * CONFIRM_RUBBER).min(1.18)
	}
}

/// Whether normalized drag progress `p` has crossed the commit threshold.
#[must_use]
pub fn confirm_armed(p: f32) -> bool {
	p >= CONFIRM_THRESHOLD
}

/// Maps normalized progress `0.0..=1.0` to discrete GPU `flux()` heat buckets `0..=5`.
#[must_use]
pub fn confirm_heat_step(p: f32) -> u8 {
	let clamped = p.clamp(0.0, 1.0);
	if clamped < 0.06 {
		0
	} else if clamped < 0.25 {
		1
	} else if clamped < 0.48 {
		2
	} else if clamped < 0.68 {
		3
	} else if clamped < 0.88 {
		4
	} else {
		5
	}
}

/// Mounts a reusable 3-phase `KineticSwipeConfirm` (`ConfirmGate`) inside `parent`.
///
/// The caller's sheet should include [`CONFIRM_SHEET`] in `Spec::skins(...)`.
/// Returns the gate root [`NodeId`], which can be updated in place with
/// [`set_confirm_phase`].
pub fn mount_confirm_gate(app: &mut Tern, parent: NodeId, spec: ConfirmSpec) -> NodeId {
	let reduced = app.ui.reduced_motion;
	let initial_label = match spec.phase {
		ConfirmPhase::Armed | ConfirmPhase::Error => {
			if reduced {
				spec.hold_fallback_label.as_ref()
			} else {
				spec.prompt.as_ref()
			}
		},
		ConfirmPhase::InFlight => spec.inflight_label.as_ref(),
		ConfirmPhase::Resolved => spec.resolved_label.as_ref(),
	};
	let initial_heat = match spec.phase {
		ConfirmPhase::InFlight => "4",
		_ => "0",
	};

	let mut track = NodeId::default();
	let mut aura = NodeId::default();
	let mut fill = NodeId::default();
	let mut thumb = NodeId::default();
	let mut label = NodeId::default();
	let gate = app.ui.create(Tag::Div);
	app.ui.append(parent, gate);

	let icon = spec.icon;
	let tone = spec.tone.attr();
	let phase_attr = spec.phase.attr();
	let hint_left = spec.hint_left.as_ref();
	let hint_right = spec.hint_right.as_ref();
	let reduced_attr = if reduced { "true" } else { "false" };

	ui!(patch &mut app.ui, gate =>
		<div class="cg-gate" data-tone={tone} data-phase={phase_attr} data-heat={initial_heat}
			data-armed="false" data-reduced={reduced_attr}>
			<div ref={&mut aura} class="cg-aura" aria-hidden="true"/>
			<div ref={&mut track} class="cg-track" role="button" tabindex="0"
				aria-label={initial_label} data-gesture-drag="right">
				<div ref={&mut fill} class="cg-fill" aria-hidden="true"/>
				<div class="cg-rim-bloom" aria-hidden="true"/>
				<div class="cg-rim" aria-hidden="true"/>
				<div ref={&mut thumb} class="cg-thumb" aria-hidden="true">
					<i:{icon}/>
					<span class="cg-thumb-chev"><i:chev-r/></span>
				</div>
				<div class="cg-copy">
					<span class="cg-check" aria-hidden="true"><i:check/></span>
					<span ref={&mut label} class="cg-label">{initial_label}</span>
				</div>
			</div>
			if !hint_left.is_empty() || !hint_right.is_empty() {
				<div class="cg-hint">
					<span>{hint_left}</span>
					<span>{hint_right}</span>
				</div>
			}
		</div>
	);

	app.ui.set_state(gate, GateState {
		track,
		aura,
		fill,
		thumb,
		label,
		prompt: spec.prompt.into_owned(),
		release_prompt: spec.release_prompt.into_owned(),
		inflight_label: spec.inflight_label.into_owned(),
		resolved_label: spec.resolved_label.into_owned(),
		hold_label: spec.hold_fallback_label.into_owned(),
		phase: spec.phase,
		reduced,
		dragging: false,
		x0: 0.0,
		progress: 0.0,
		armed: false,
		hold_timer: None,
		tap_armed: false,
		on_commit: spec.on_commit,
	});

	app.ui.on_event(track, EventKind::PointerDown, move |doc, ev| {
		if ev.button != PointerButton::Primary {
			return;
		}
		ev.stop();
		let x = ev.x;
		crate::view::defer(doc, move |app| gate_down(app, gate, x));
	});
	app.ui.on_event(track, EventKind::PointerMove, move |doc, ev| {
		let won = doc.gesture_won(track);
		let x = ev.x;
		crate::view::defer(doc, move |app| gate_move(app, gate, x, won));
	});
	app.ui.on_event(track, EventKind::PointerUp, move |doc, _| {
		crate::view::defer(doc, move |app| gate_up(app, gate));
	});
	app.ui.on_event(track, EventKind::PointerCancel, move |doc, _| {
		crate::view::defer(doc, move |app| gate_cancel(app, gate));
	});
	app.ui.on_event(track, EventKind::KeyDown, move |doc, ev| {
		if matches!(ev.key, Some(Key::Enter | Key::Space)) {
			ev.prevent();
			ev.stop();
			crate::view::defer(doc, move |app| gate_keyboard_commit(app, gate));
		}
	});

	if spec.phase == ConfirmPhase::Error {
		schedule_error_recover(app, gate);
	}

	gate
}

/// Transitions an existing [`ConfirmGate`] node into `phase` in place,
/// preserving live CSS transitions, perimeter glow, or error snap-back.
pub fn set_confirm_phase(
	app: &mut Tern,
	gate: NodeId,
	phase: ConfirmPhase,
	status_override: Option<&str>,
) {
	if !app.ui.contains(gate) {
		return;
	}
	let Some(st) = app.ui.state_mut::<GateState>(gate) else {
		return;
	};
	let timer = st.hold_timer.take();
	st.phase = phase;
	st.dragging = false;
	st.progress = 0.0;
	st.armed = false;
	st.tap_armed = false;
	let track = st.track;
	let aura = st.aura;
	let fill = st.fill;
	let thumb = st.thumb;
	let label_node = st.label;
	let reduced = st.reduced;
	let text = status_override.map(str::to_owned).unwrap_or_else(|| match phase {
		ConfirmPhase::Armed | ConfirmPhase::Error => {
			if reduced {
				st.hold_label.clone()
			} else {
				st.prompt.clone()
			}
		},
		ConfirmPhase::InFlight => st.inflight_label.clone(),
		ConfirmPhase::Resolved => st.resolved_label.clone(),
	});

	if let Some(t) = timer {
		app.ui.cancel_timer_for(gate, t);
	}
	app.ui.remove_class(gate, "cg-dragging");
	app.ui.set_attr(gate, "data-phase", phase.attr());
	app.ui.set_attr(gate, "data-armed", "false");
	app.ui
		.set_attr(gate, "data-heat", if phase == ConfirmPhase::InFlight { "4" } else { "0" });
	app.ui.style(aura).clear(P::Opacity);
	app.ui.style(aura).clear(P::Transform);
	app.ui.set_style(fill, "");
	app.ui.style(thumb).clear(P::Transform);
	app.ui.set_text(label_node, &text);
	app.ui.set_attr(track, "aria-label", text);

	if phase == ConfirmPhase::Error {
		schedule_error_recover(app, gate);
	}
}

fn schedule_error_recover(app: &mut Tern, gate: NodeId) {
	let _ = app.ui.after_for(gate, 440.0, move |doc| {
		crate::view::defer(doc, move |app| {
			if !app.ui.contains(gate) {
				return;
			}
			let is_err = app
				.ui
				.state::<GateState>(gate)
				.is_some_and(|st| st.phase == ConfirmPhase::Error);
			if is_err {
				set_confirm_phase(app, gate, ConfirmPhase::Armed, None);
			}
		});
	});
}

fn gate_down(app: &mut Tern, gate: NodeId, x: f32) {
	if !app.ui.contains(gate) {
		return;
	}
	let Some(st) = app.ui.state_mut::<GateState>(gate) else {
		return;
	};
	if st.phase != ConfirmPhase::Armed {
		return;
	}
	if st.reduced {
		// Accessible reduced-motion fallback: hold 520 ms OR tap twice cleanly.
		if st.tap_armed {
			st.tap_armed = false;
			gate_commit(app, gate);
			return;
		}
		st.tap_armed = true;
		let label_node = st.label;
		let release_prompt = st.release_prompt.clone();
		let fill = st.fill;
		let timer = app.ui.after_for(gate, CONFIRM_HOLD_MS, move |doc| {
			crate::view::defer(doc, move |app| {
				if !app.ui.contains(gate) {
					return;
				}
				let still_armed = app
					.ui
					.state::<GateState>(gate)
					.is_some_and(|s| s.phase == ConfirmPhase::Armed && s.tap_armed);
				if still_armed {
					gate_commit(app, gate);
				}
			});
		});
		if let Some(s) = app.ui.state_mut::<GateState>(gate) {
			if let Some(prev) = s.hold_timer.replace(timer) {
				app.ui.cancel_timer_for(gate, prev);
			}
		}
		app.ui.set_attr(gate, "data-armed", "true");
		app.ui.set_attr(gate, "data-heat", "3");
		app.ui.set_style(fill, "--cg-fill: 100%");
		app.ui.set_text(label_node, &release_prompt);
		touch::haptic(app, Haptic::Selection);
		return;
	}

	st.dragging = true;
	st.x0 = x;
	st.progress = 0.0;
	st.armed = false;
	app.ui.add_class(gate, "cg-dragging");
	touch::haptic(app, Haptic::Light);
}

fn gate_move(app: &mut Tern, gate: NodeId, x: f32, won: bool) {
	if !app.ui.contains(gate) {
		return;
	}
	let Some(st) = app.ui.state::<GateState>(gate) else {
		return;
	};
	if !st.dragging || st.phase != ConfirmPhase::Armed || st.reduced {
		return;
	}
	let track = st.track;
	let aura = st.aura;
	let fill = st.fill;
	let thumb = st.thumb;
	let label_node = st.label;
	let x0 = st.x0;
	let was_armed = st.armed;
	let prompt = st.prompt.clone();
	let release_prompt = st.release_prompt.clone();

	let dx = x - x0;
	if !won && dx < 6.0 {
		return;
	}
	let track_w = app.ui.rect(track).raw().w.max(CONFIRM_THUMB_W + CONFIRM_TRACK_PAD + 16.0);
	let travel = (track_w - CONFIRM_THUMB_W - CONFIRM_TRACK_PAD).max(1.0);
	let p = confirm_progress(dx, travel);
	let armed = confirm_armed(p);
	let tx = (p * travel).clamp(0.0, travel + 10.0);
	let fill_w = (CONFIRM_THUMB_W + 5.0 + tx).min(track_w);
	let heat = confirm_heat_step(p);
	let p_unit = p.clamp(0.0, 1.0);

	if let Some(st) = app.ui.state_mut::<GateState>(gate) {
		st.progress = p;
		st.armed = armed;
	}
	app.ui.style(aura).set(P::Opacity, 0.14 + p_unit * 0.74);
	app.ui
		.style(aura)
		.set(P::Transform, Transform::translate_y((1.0 - p_unit) * 5.0));
	app.ui.set_style(fill, format!("--cg-fill: {:.1}px", fill_w));
	app.ui.set_attr(gate, "data-heat", heat.to_string());
	app.ui
		.style(thumb)
		.set(P::Transform, Transform::translate_x(tx));

	if armed != was_armed {
		app.ui
			.set_attr(gate, "data-armed", if armed { "true" } else { "false" });
		app.ui
			.set_text(label_node, if armed { &release_prompt } else { &prompt });
		if armed {
			touch::haptic(app, Haptic::Rigid);
		}
	}
}

fn gate_up(app: &mut Tern, gate: NodeId) {
	if !app.ui.contains(gate) {
		return;
	}
	let Some(st) = app.ui.state_mut::<GateState>(gate) else {
		return;
	};
	if st.reduced {
		if let Some(timer) = st.hold_timer.take() {
			app.ui.cancel_timer_for(gate, timer);
		}
		return;
	}
	if !st.dragging {
		return;
	}
	let commit = st.armed && st.phase == ConfirmPhase::Armed;
	st.dragging = false;
	app.ui.remove_class(gate, "cg-dragging");
	if commit {
		gate_commit(app, gate);
	} else {
		set_confirm_phase(app, gate, ConfirmPhase::Armed, None);
	}
}

fn gate_cancel(app: &mut Tern, gate: NodeId) {
	if !app.ui.contains(gate) {
		return;
	}
	let Some(st) = app.ui.state::<GateState>(gate) else {
		return;
	};
	if st.phase == ConfirmPhase::Armed {
		set_confirm_phase(app, gate, ConfirmPhase::Armed, None);
	}
}

fn gate_keyboard_commit(app: &mut Tern, gate: NodeId) {
	if !app.ui.contains(gate) {
		return;
	}
	let Some(st) = app.ui.state::<GateState>(gate) else {
		return;
	};
	if st.phase != ConfirmPhase::Armed {
		return;
	}
	gate_commit(app, gate);
}

fn gate_commit(app: &mut Tern, gate: NodeId) {
	let Some(on_commit) = app
		.ui
		.state::<GateState>(gate)
		.map(|st| Rc::clone(&st.on_commit))
	else {
		return;
	};
	touch::haptic(app, Haptic::Medium);
	set_confirm_phase(app, gate, ConfirmPhase::InFlight, None);
	on_commit(app);
}

#[cfg(test)]
mod confirm_tests {
	use super::*;

	#[test]
	fn progress_tracks_linearly_then_rubber_bands() {
		assert_eq!(confirm_progress(0.0, 200.0), 0.0);
		assert_eq!(confirm_progress(-20.0, 200.0), 0.0);
		assert!((confirm_progress(100.0, 200.0) - 0.5).abs() < 1e-5);
		assert!((confirm_progress(200.0, 200.0) - 1.0).abs() < 1e-5);
		let over = confirm_progress(300.0, 200.0);
		assert!(over > 1.0 && over < 1.18, "rubber bands past full travel: {over}");
		assert_eq!(confirm_progress(5000.0, 200.0), 1.18);
	}

	#[test]
	fn arming_threshold_and_flux_heat_steps_are_monotonic() {
		assert!(!confirm_armed(0.0));
		assert!(!confirm_armed(0.61));
		assert!(confirm_armed(CONFIRM_THRESHOLD));
		assert!(confirm_armed(1.0));

		let samples = [0.0, 0.1, 0.3, 0.55, 0.75, 0.95, 1.2];
		let steps: Vec<u8> = samples.into_iter().map(confirm_heat_step).collect();
		assert_eq!(steps, vec![0, 1, 2, 3, 4, 5, 5]);
	}
}
