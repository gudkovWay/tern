//! Device-side state transitions. No Android handles, UI nodes or wall-clock identity.
use std::collections::VecDeque;

use super::{
	Snapshot,
	bridge::{Frame, GestureInput, LedgerStatus},
	display::hud::{GestureCtx, Hud, HudCmd, HudView, NoticeLevel, ReplyPhase},
};

/// Process lifetime. Only the current Activity may drive a turn. No lock is
/// held during JNI, view callbacks or host operations; nested wakes see None.
#[derive(Default)]
pub(super) struct DeviceRuntime {
	generation: u64,
	driver: Option<Box<super::Driver>>,
	pub wake: stencil_thread::Later,
	#[cfg(target_os = "android")]
	clock: Option<(std::time::Duration, tokio::task::JoinHandle<()>)>,
}

/// Pure side-effects planned by `HoldState::reset_input`, executed by `phone.rs`
/// and directly verified by desktop unit tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct InputEffects {
	pub restore_mute:      bool,
	pub cancel_hold_audio: Option<String>,
}

/// Pure side-effects planned by `HoldState::detach`, executed outside the
/// `DEVICE` mutex on Android Activity destruction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct DetachEffects {
	pub input:               InputEffects,
	pub end_call:            bool,
	pub stop_voice_link:     bool,
	pub clear_quiet_notices: bool,
}

#[cfg(target_os = "android")]
pub(super) struct AndroidDetach {
	pub effects:   DetachEffects,
	pub call_link: Option<super::OmpSession>,
}

#[cfg(target_os = "android")]
impl AndroidDetach {
	pub fn run(self) {
		if self.effects.input.restore_mute {
			super::super::g2_audio::mute(true);
			if let Some(link) = &self.call_link {
				link.voice_mute(true);
			}
		}
		if self.effects.end_call {
			super::super::g2_audio::end();
		}
		if let Some(link) = &self.call_link {
			link.voice_stop();
		}
		if self.effects.clear_quiet_notices {
			super::super::g2_audio::quiet_notices(false);
		}
	}
}

impl DeviceRuntime {
	pub fn attach(&mut self, wake: stencil_thread::Wake) -> u64 {
		self.generation = self.generation.wrapping_add(1).max(1);
		self.driver.get_or_insert_with(Box::default);
		self.wake.set(wake);
		self.generation
	}

	pub fn take(&mut self, generation: u64) -> Option<Box<super::Driver>> {
		if generation == 0 || generation != self.generation { return None; }
		self.driver.take()
	}

	pub fn put(&mut self, generation: u64, driver: Box<super::Driver>) {
		if generation != self.generation { return; }
		#[cfg(target_os = "android")]
		self.schedule(driver.phone.cadence(driver.started.is_some()));
		self.driver = Some(driver);
	}

	/// A service wake, not vsync or an Activity refresh, drives the voice
	/// watchdog, host receipts and lens leases. No timer while entirely idle.
	#[cfg(target_os = "android")]
	fn schedule(&mut self, interval: Option<std::time::Duration>) {
		if self.clock.as_ref().map(|(period, _)| *period) == interval { return; }
		if let Some((_, clock)) = self.clock.take() { clock.abort(); }
		let Some(period) = interval else { return };
		let wake = stencil_thread::Wake::Later(self.wake.clone());
		let clock = stencil_os::io(stencil_thread::Qos::User).spawn(async move {
			let mut timer = tokio::time::interval(period);
			timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
			loop {
				timer.tick().await;
				wake.wake();
			}
		});
		self.clock = Some((period, clock));
	}

	#[cfg(target_os = "android")]
	pub fn detach(&mut self, generation: u64) -> Option<AndroidDetach> {
		if generation == 0 || self.generation != generation { return None; }
		self.schedule(None);
		self.wake.set(stencil_thread::Wake::Noop);
		self.generation = self.generation.wrapping_add(1);
		let d = self.driver.as_mut()?;
		// Invalidate UI-bound controls and tear down any active call without
		// losing the listener or replay history.
		d.last_queue = None;
		d.turn = None;
		d.reading = None;
		d.queue = Default::default();
		if d.started.take().is_some() {
			d.transcript.clear();
			d.reply.clear();
			d.notice = "Звонок завершён".into();
		}
		Some(d.phone.detach())
	}

	#[cfg(not(target_os = "android"))]
	pub fn detach(&mut self, generation: u64) {
		if generation == 0 || self.generation != generation { return; }
		self.wake.set(stencil_thread::Wake::Noop);
		self.generation = self.generation.wrapping_add(1);
		if let Some(d) = &mut self.driver {
			// Invalidate UI-bound controls and tear down any active call without
			// losing the listener or replay history.
			d.last_queue = None;
			d.turn = None;
			d.reading = None;
			d.queue = Default::default();
			if d.started.take().is_some() {
				d.transcript.clear();
				d.reply.clear();
				d.notice = "Звонок завершён".into();
			}
		}
	}
}

#[cfg(target_os = "android")]
pub(super) static DEVICE: std::sync::LazyLock<parking_lot::Mutex<DeviceRuntime>> =
	std::sync::LazyLock::new(Default::default);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Destination {
	Carly,
	Reply(String),
	Confirm(String),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum AudioOwner {
	#[default]
	Idle,
	Call(u64),
	Dictation(u64),
	Hold { id: String, destination: Destination },
	Transcribing { id: String, destination: Destination },
}

impl AudioOwner {
	pub fn start(&mut self, id: &str, hud: &Hud) -> bool {
		if !matches!(self, Self::Idle) { return false; }
		let destination = if hud.view == HudView::Telegram {
			if let Some(reply) = &hud.tg_reply {
				if !matches!(reply.phase, ReplyPhase::Review { .. }) { return false; }
				Destination::Confirm(reply.notice_id.clone())
			} else if let NoticeLevel::Thread { app, notice_id } = &hud.tg_level && app == "ayugram" {
				Destination::Reply(notice_id.clone())
			} else { return false; }
		} else { Destination::Carly };
		*self = Self::Hold { id: id.into(), destination };
		true
	}

	pub fn finish(&mut self, hold: &str) -> bool {
		if !matches!(self, Self::Hold { id, .. } if id == hold) { return false; }
		let Self::Hold { id, destination } = std::mem::take(self) else { unreachable!() };
		*self = Self::Transcribing { id, destination };
		true
	}

	pub fn result(&mut self, hud: &Hud) -> Option<Destination> {
		if !matches!(self, Self::Transcribing { .. }) { return None; }
		let Self::Transcribing { destination, .. } = std::mem::take(self) else { unreachable!() };
		match &destination {
			Destination::Carly => Some(destination),
			Destination::Reply(id) | Destination::Confirm(id) => {
				if hud.view != HudView::Telegram { return None; }
				let reply = hud.tg_reply.as_ref()?;
				let confirming = matches!(reply.phase, ReplyPhase::ConfirmDictating { .. }
					| ReplyPhase::ConfirmTranscribing { .. });
				(reply.notice_id == *id && confirming == matches!(destination, Destination::Confirm(_))).then_some(destination)
			},
		}
	}
}

/// Android-independent hold, audio-owner, and gesture coordination shared by
/// `phone.rs` and desktop unit tests.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct HoldState {
	pub owner:       AudioOwner,
	pub hold:        Option<String>,
	/// `(revision, interaction_epoch)` on which `hold_start` began, so a
	/// `back`/`double` arriving while glasses defer the dictation frame still
	/// cancels an active Telegram PTT hold cleanly.
	pub hold_origin: Option<(u64, u64)>,
}

/// Snapshot of non-Android execution context needed to validate and resolve
/// one gesture against [`HoldState`] and [`Hud`].
pub(super) struct GestureEnv<'a> {
	pub frame:              &'a Frame,
	pub snap:               &'a Snapshot,
	pub ctx:                GestureCtx,
	pub recent_revs:        &'a VecDeque<u64>,
	pub live:               bool,
	pub call_epoch:         Option<u64>,
	pub presented_call:     Option<u64>,
	pub phone_voice_active: bool,
}

/// Result of [`HoldState::resolve_gesture`].
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ResolvedGesture {
	pub cmd:          HudCmd,
	pub hold_started: bool,
	pub clear_timer:  bool,
}

impl HoldState {
	pub fn is_tg_ptt_cancel(
		&self,
		input: &GestureInput,
		frame: Option<&Frame>,
		recent_revs: &VecDeque<u64>,
	) -> bool {
		if !matches!(input.gesture.as_str(), "back" | "double") {
			return false;
		}
		if !matches!(
			self.owner,
			AudioOwner::Hold { destination: Destination::Reply(_) | Destination::Confirm(_), .. }
		) {
			return false;
		}
		if input.cancels_ptt || recent_revs.contains(&input.revision) {
			return true;
		}
		if self.hold_origin.is_some_and(|(rev, epoch)| {
			rev == input.revision
				&& (input.interaction_epoch.is_none() || input.interaction_epoch == Some(epoch))
		}) {
			return true;
		}
		frame.is_some_and(|f| {
			f.revision == input.revision
				&& input.interaction_epoch.is_none_or(|e| e == f.interaction_epoch)
		})
	}

	pub fn accepts_revision(
		&self,
		input: &GestureInput,
		frame: Option<&Frame>,
		recent_revs: &VecDeque<u64>,
	) -> bool {
		input.gesture == "hold_end"
			|| recent_revs.contains(&input.revision)
			|| self.is_tg_ptt_cancel(input, frame, recent_revs)
	}

	pub fn reset_input(&mut self, hud: &mut Hud, clear_tg_reply: bool) -> InputEffects {
		let restore_mute = hud.release_ptt();
		let cancel_hold_audio = match &self.owner {
			AudioOwner::Hold { id, .. } => Some(id.clone()),
			_ => None,
		};
		self.hold = None;
		self.hold_origin = None;
		if clear_tg_reply {
			hud.tg_reply = None;
		}
		if !matches!(self.owner, AudioOwner::Call(_)) {
			self.owner = AudioOwner::Idle;
		}
		InputEffects { restore_mute, cancel_hold_audio }
	}

	pub fn detach(
		&mut self,
		hud: &mut Hud,
		has_call: bool,
		has_call_link: bool,
		quiet: &mut bool,
	) -> DetachEffects {
		let input = self.reset_input(hud, true);
		let active_call = has_call || has_call_link || matches!(self.owner, AudioOwner::Call(_));
		if active_call {
			self.owner = AudioOwner::Idle;
			hud.ptt_active = false;
		}
		let clear_quiet_notices = std::mem::take(quiet);
		DetachEffects {
			input,
			end_call: active_call,
			stop_voice_link: has_call_link,
			clear_quiet_notices,
		}
	}

	/// Validates hold/epoch/owner preconditions and runs [`resolve`] against
	/// `hud`. On failure during `hold_start`, returns `Err((status, effects))`
	/// with any partial hold reservation cleanly unwound.
	pub fn resolve_gesture(
		&mut self,
		hud: &mut Hud,
		input: &GestureInput,
		env: &GestureEnv<'_>,
	) -> Result<ResolvedGesture, (LedgerStatus, InputEffects)> {
		use LedgerStatus::{Rejected, Stale};
		let is_end = input.gesture == "hold_end";
		let is_start = input.gesture == "hold_start";
		let hold = input.hold_id.as_deref();
		let ptt = hold.is_some_and(|id| id.starts_with("ptt-"));
		let tg_ptt_cancel = self.is_tg_ptt_cancel(input, Some(env.frame), env.recent_revs);
		let mut hold_started = false;
		let mut clear_timer = false;

		if is_end {
			if hold.is_none() || hold != self.hold.as_deref() {
				return Err((Stale, InputEffects::default()));
			}
			self.hold = None;
			self.hold_origin = None;
			if !ptt {
				clear_timer = true;
			}
		} else {
			if !tg_ptt_cancel && input.interaction_epoch != Some(env.frame.interaction_epoch) {
				return Err((Stale, InputEffects::default()));
			}
			if env.presented_call != env.call_epoch {
				return Err((Stale, InputEffects::default()));
			}
			if env
				.frame
				.audio_policy
				.as_ref()
				.is_some_and(|p| p.carly_call_active != env.live)
			{
				return Err((Stale, InputEffects::default()));
			}
			if is_start && env.frame.mode == "telegram" {
				let expected = if let Some(reply) = &hud.tg_reply {
					format!("review:{}", reply.notice_id)
				} else if let NoticeLevel::Thread { notice_id, .. } = &hud.tg_level {
					format!("thread:{notice_id}")
				} else {
					return Err((Stale, InputEffects::default()));
				};
				if env.frame.focus_id != expected {
					return Err((Stale, InputEffects::default()));
				}
			}
			if self.hold.is_some() && !matches!(input.gesture.as_str(), "back" | "double" | "exit") {
				return Err((Rejected, InputEffects::default()));
			}
			if is_start {
				let Some(id) = hold else { return Err((Rejected, InputEffects::default())) };
				if !env.live {
					if env.phone_voice_active || !self.owner.start(id, hud) {
						return Err((Rejected, InputEffects::default()));
					}
					if !ptt
						&& matches!(
							self.owner,
							AudioOwner::Hold { destination: Destination::Carly, .. }
						) {
						self.owner = AudioOwner::Idle;
						return Err((Rejected, InputEffects::default()));
					}
				}
				self.hold = Some(id.to_owned());
				self.hold_origin = Some((input.revision, env.frame.interaction_epoch));
				hold_started = true;
			}
		}

		let Ok(cmd) = resolve(hud, input, env.frame, env.snap, env.ctx) else {
			let effects = if is_start {
				self.reset_input(hud, true)
			} else {
				InputEffects::default()
			};
			return Err((Stale, effects));
		};
		Ok(ResolvedGesture { cmd, hold_started, clear_timer })
	}
}

pub(super) fn queue_items(snapshot: &Snapshot, lines: &[String]) -> Vec<super::bridge::ListItem> {
	if lines != snapshot.lines { return Vec::new(); }
	lines.iter().enumerate().filter_map(|(i, line)| {
		let (_, id) = snapshot.row(i)?;
		Some(super::bridge::ListItem {
			id: id.clone(),
			label: line.trim_start_matches(['›', ' ']).to_owned(),
			target_id: Some(id),
			selected: line.starts_with('›'),
			..Default::default()
		})
	}).collect()
}

/// Translate the SDK's page-local index through the actual offered rows, never
/// through a freshly sorted list. Non-list gestures use the displayed focus.
pub(super) fn resolve(
	hud: &mut Hud, input: &GestureInput, frame: &Frame, queue: &Snapshot, ctx: GestureCtx,
) -> Result<HudCmd, LedgerStatus> {
	let stale = LedgerStatus::Stale;
	if input.gesture != "hold_end" {
		let expected_view = match frame.mode.as_str() {
			"learn" => HudView::Learn,
			"dashboard" if frame.screen == "learn" => HudView::Learn,
			"telegram" => HudView::Telegram,
			"queue" => HudView::Queue,
			"call" if frame.screen == "briefing_offer" => HudView::BriefingOffer,
			"call" => HudView::Call,
			"dashboard" if frame.screen == "sessions" => HudView::Sessions,
			"dashboard" => HudView::Dashboard,
			_ => return Err(stale),
		};
		if hud.view != expected_view { return Err(stale); }
		if expected_view == HudView::Learn {
			return resolve_learn(hud, input, frame);
		}
		if expected_view == HudView::BriefingOffer {
			return resolve_briefing_offer(hud, input, frame);
		}
		if frame.screen == "dictation" && !(frame.mode == "telegram"
			&& matches!(input.gesture.as_str(), "back" | "double")
			&& hud.tg_reply.as_ref().is_some_and(|reply| frame.focus_id == format!("dictation:{}", reply.notice_id))) {
			return Err(stale);
		}
	}
	let mut target = input.target_id.as_deref();
	// A stale Learn gesture MUST NEVER resolve against agent Queue/Call/Telegram!
	if target.is_some_and(|t| t.starts_with("learn:")) {
		return Err(stale);
	}
	let index = input.list_index.or(input.index);
	if input.gesture == "select" {
		if index.is_none() {
			if target != Some(frame.focus_id.as_str()) { return Err(stale); }
			if frame.mode == "telegram" && frame.screen == "ayugram" {
				target = Some(frame.list_items.iter().find(|r| r.selected).and_then(|r| r.target_id.as_deref()).ok_or(stale)?);
			}
		}
		if frame.mode == "queue" && ctx.reading { return Err(stale); }
		if frame.review && frame.mode != "telegram" {
			if !matches!(frame.mode.as_str(), "queue" | "call") || ctx.reading { return Err(stale); }
			if !queue.review || target != Some(frame.focus_id.as_str())
				|| frame.focus_id != format!("review:{}", queue.revision) { return Err(stale); }
			return Ok(HudCmd::QueueConfirm);
		}
		// Never allow hidden queue review (e.g. under an un-reviewed call or
		// queue frame) to confirm before mutating HUD state.
		if !frame.review && ctx.review
			&& (frame.mode == "queue" || (frame.mode == "call" && ctx.live && !ctx.speaking))
		{
			return Err(stale);
		}
		// Never allow a 1x tap to trigger Telegram voice-reply send (or consume
		// `hud.tg_reply` before rejecting).
		if hud.view == HudView::Telegram
			&& matches!(hud.tg_reply.as_ref().map(|r| &r.phase), Some(ReplyPhase::Review { .. }))
			&& target == Some("review_send")
		{
			return Err(stale);
		}
		if let Some(i) = index {
			let offered = frame.list_items.get(i).ok_or(stale)?;
			if target.is_none() || offered.target_id.as_deref() != target { return Err(stale); }
			if frame.mode == "queue" {
				let (absolute, id) = queue.row(i).ok_or(stale)?;
				if target != Some(&id) { return Err(stale); }
				return Ok(if queue.list { HudCmd::QueueOpenIndex(absolute) } else { HudCmd::QueueSelectOption(absolute) });
			}
		} else if frame.mode == "queue" {
			let i = frame.list_items.iter().position(|row| row.selected).ok_or(stale)?;
			let (absolute, id) = queue.row(i).ok_or(stale)?;
			if frame.list_items[i].target_id.as_deref() != Some(&id) { return Err(stale); }
			return Ok(if queue.list { HudCmd::QueueOpenIndex(absolute) } else { HudCmd::QueueSelectOption(absolute) });
		}
	}
	if input.gesture == "menu" && !frame.menu_items.iter().any(|m| Some(m.id) == input.menu_item_id) {
		return Err(stale);
	}
	if input.gesture == "hold_start" && target != Some(frame.focus_id.as_str()) { return Err(stale); }
	let cmd = hud.on_gesture_v2(&input.gesture, &input.source, input.index, input.menu_item_id, target,
		input.list_index, input.hold_id.as_deref(), frame.sessions.len(), ctx);
	debug_assert!(!matches!(cmd, HudCmd::QueueConfirm | HudCmd::TgReplySend { .. }));
	Ok(cmd)
}

/// Strictly generation-fenced gesture resolver for `HudView::BriefingOffer`.
/// Accepting starts a `VoicePurpose::ProposalBriefing` call ONLY — it NEVER
/// approves or executes the underlying `Proposal`.
fn resolve_briefing_offer(
	hud: &mut Hud,
	input: &GestureInput,
	frame: &Frame,
) -> Result<HudCmd, LedgerStatus> {
	let stale = LedgerStatus::Stale;
	if input.revision != frame.revision
		|| input.interaction_epoch != Some(frame.interaction_epoch)
	{
		return Err(stale);
	}
	let Some(offer) = hud.briefing_offer.clone() else {
		hud.view = HudView::Dashboard;
		return Err(stale);
	};
	let expected_focus = format!("briefing:{}:{}", offer.proposal_id, offer.revision);
	if frame.focus_id != expected_focus {
		return Err(stale);
	}
	let accept_id = format!("briefing:accept:{}:{}", offer.proposal_id, offer.revision);
	let later_id = format!("briefing:later:{}:{}", offer.proposal_id, offer.revision);
	match input.gesture.as_str() {
		"up" | "down" => {
			hud.briefing_cursor = usize::from(input.gesture == "down");
			Ok(HudCmd::None)
		},
		"back" | "double" => Ok(HudCmd::DismissBriefingOffer {
			proposal_id: offer.proposal_id,
			revision:    offer.revision,
		}),
		"select" => {
			let index = input.list_index.or(input.index);
			let target = input.target_id.as_deref();
			let chosen = if let Some(i) = index {
				let offered = frame.list_items.get(i).ok_or(stale)?;
				if let Some(t) = target
					&& offered.target_id.as_deref() != Some(t)
				{
					return Err(stale);
				}
				offered.target_id.as_deref().ok_or(stale)?
			} else if let Some(t) = target {
				if t == accept_id || t == later_id {
					t
				} else if t == expected_focus {
					if hud.briefing_cursor == 0 {
						accept_id.as_str()
					} else {
						later_id.as_str()
					}
				} else {
					return Err(stale);
				}
			} else {
				return Err(stale);
			};
			if chosen == accept_id {
				Ok(HudCmd::AcceptBriefingOffer {
					proposal_id: offer.proposal_id,
					revision:    offer.revision,
					script:      offer.script,
				})
			} else if chosen == later_id {
				Ok(HudCmd::DismissBriefingOffer {
					proposal_id: offer.proposal_id,
					revision:    offer.revision,
				})
			} else {
				Err(stale)
			}
		},
		_ => Err(stale),
	}
}

/// Strictly generation-fenced gesture resolver for `HudView::Learn`.
///
/// Enforces exact `(revision, interaction_epoch, focus_id | target_id)` equality
/// against BOTH the offered `Frame` and the live `hud.learn` session so stale
/// taps or duplicate commands can never grade the next card or confirm an agent
/// approval.
fn resolve_learn(
	hud: &mut Hud,
	input: &GestureInput,
	frame: &Frame,
) -> Result<HudCmd, LedgerStatus> {
	let stale = LedgerStatus::Stale;
	if input.revision != frame.revision
		|| input.interaction_epoch != Some(frame.interaction_epoch)
	{
		return Err(stale);
	}
	let target = input.target_id.as_deref();
	let index = input.list_index.or(input.index);

	match input.gesture.as_str() {
		"select" => {
			if frame.list_items.is_empty() {
				// Phase 1 (Prompt) or Phase 2 (Reveal): 1× tap must match exact `focusId`.
				if index.is_some()
					|| target != Some(frame.focus_id.as_str())
					|| hud.learn.matches_advance_target(&frame.focus_id).is_none()
				{
					return Err(stale);
				}
				Ok(HudCmd::LearnAdvance { target_id: frame.focus_id.clone() })
			} else {
				// Phase 3 (Grade): 1× tap must match offered list item AND live `(node, cue, rating, rev)`.
				let matched_target = if let Some(i) = index {
					let offered = frame.list_items.get(i).ok_or(stale)?;
					if target.is_none() || offered.target_id.as_deref() != target {
						return Err(stale);
					}
					target.ok_or(stale)?
				} else {
					let t = target.ok_or(stale)?;
					if !frame
						.list_items
						.iter()
						.any(|row| row.target_id.as_deref() == Some(t))
					{
						return Err(stale);
					}
					t
				};
				if hud.learn.parse_grade_target(matched_target).is_none() {
					return Err(stale);
				}
				Ok(HudCmd::LearnGrade { target_id: matched_target.to_owned() })
			}
		},
		"back" | "double" => {
			hud.view = HudView::Dashboard;
			Ok(HudCmd::None)
		},
		"up" | "down" => {
			hud.learn.step(input.gesture == "down");
			Ok(HudCmd::None)
		},
		"menu" => {
			if !frame.menu_items.iter().any(|m| Some(m.id) == input.menu_item_id) {
				return Err(stale);
			}
			let cmd = hud.on_gesture_v2(
				"menu",
				&input.source,
				input.index,
				input.menu_item_id,
				target,
				input.list_index,
				input.hold_id.as_deref(),
				frame.sessions.len(),
				GestureCtx {
					live:         false,
					muted:        false,
					speaking:     false,
					waiting:      0,
					list:         false,
					review:       false,
					reading:      false,
					limits_pages: 1,
					now_ms:       0,
				},
			);
			Ok(cmd)
		},
		"hold_start" => {
			if target != Some(frame.focus_id.as_str()) {
				return Err(stale);
			}
			Ok(HudCmd::None)
		},
		_ => Err(stale),
	}
}

#[cfg(test)]
mod tests {
	use std::time::Instant;

	use super::*;
	use crate::view::g2::audio::TelegramNotice;

	fn sample_ctx(live: bool, review: bool) -> GestureCtx {
		GestureCtx {
			live,
			muted: false,
			speaking: false,
			waiting: 1,
			list: !review,
			review,
			reading: false,
			limits_pages: 1,
			now_ms: 1000,
		}
	}

	fn seed_tg_thread(hud: &mut Hud, notice_id: &str) {
		hud.sync_telegram(vec![TelegramNotice {
			id:        notice_id.into(),
			app:       "ayugram".into(),
			chat:      "Алекс".into(),
			sender:    "Алекс".into(),
			preview:   "Когда будешь?".into(),
			time_ms:   500,
			count:     1,
			can_reply: true,
			messages:  vec![],
		}], 1000);
		hud.view = HudView::Telegram;
		hud.tg_level = NoticeLevel::Thread { app: "ayugram".into(), notice_id: notice_id.into() };
	}

	#[test]
	fn activity_recreation_rebinds_wakes_and_preserves_the_runtime_not_stale_commands() {
		let mut runtime = DeviceRuntime::default();
		let (first, old) = flume::bounded(1);
		let (next, new) = flume::bounded(1);
		let token = runtime.attach(stencil_thread::Wake::Channel(first));
		let wake = stencil_thread::Wake::Later(runtime.wake.clone());
		let mut driver = runtime.take(token).unwrap();
		driver.notice = "retained".into();
		driver.turn = Some(7);
		assert!(runtime.take(token).is_none());
		runtime.put(token, driver);
		runtime.detach(token);
		assert!(runtime.take(token).is_none());
		let second = runtime.attach(stencil_thread::Wake::Channel(next));
		runtime.detach(token);
		wake.wake();
		assert!(old.try_recv().is_err());
		assert!(new.try_recv().is_ok());
		let driver = runtime.take(second).unwrap();
		assert_eq!(driver.notice, "retained");
		assert!(driver.turn.is_none());
	}

	#[test]
	fn detach_and_reset_input_tear_down_active_call_and_restore_ptt_mute() {
		let mut runtime = DeviceRuntime::default();
		let (tx, _rx) = flume::bounded(1);
		let token = runtime.attach(stencil_thread::Wake::Channel(tx));
		let mut driver = runtime.take(token).unwrap();
		driver.started = Some(Instant::now());
		driver.transcript = "hello".into();
		driver.reply = "world".into();
		runtime.put(token, driver);
		runtime.detach(token);
		let (tx2, _rx2) = flume::bounded(1);
		let token2 = runtime.attach(stencil_thread::Wake::Channel(tx2));
		let driver = runtime.take(token2).unwrap();
		assert!(driver.started.is_none(), "detach must tear down active call");
		assert!(driver.transcript.is_empty() && driver.reply.is_empty());

		// Active Carly call with PTT unmuted: reset_input restores mute while
		// keeping Call owner; detach restores mute AND tears down call/link/quiet.
		let mut hud = Hud::default();
		hud.view = HudView::Call;
		hud.ptt_active = true;
		let mut state = HoldState {
			owner: AudioOwner::Call(42),
			hold: Some("h-1".into()),
			hold_origin: Some((5, 3)),
		};
		let reset = state.reset_input(&mut hud, true);
		assert!(reset.restore_mute);
		assert!(reset.cancel_hold_audio.is_none());
		assert!(!hud.ptt_active);
		assert_eq!(state.owner, AudioOwner::Call(42));
		assert!(state.hold.is_none());

		// Re-arm PTT during active call, then detach on Activity destruction.
		hud.ptt_active = true;
		state.hold = Some("h-2".into());
		let mut quiet = true;
		let detached = state.detach(&mut hud, true, true, &mut quiet);
		assert!(detached.input.restore_mute);
		assert!(detached.end_call);
		assert!(detached.stop_voice_link);
		assert!(detached.clear_quiet_notices);
		assert!(!quiet);
		assert_eq!(state.owner, AudioOwner::Idle);
		assert!(!hud.ptt_active);
		assert!(state.hold.is_none());

		// Detaching during an active G2 PTT hold cancels the hold audio too.
		let mut hud2 = Hud::default();
		seed_tg_thread(&mut hud2, "tg1");
		let mut hold_state = HoldState {
			owner: AudioOwner::Hold {
				id:          "ptt-9".into(),
				destination: Destination::Reply("tg1".into()),
			},
			hold:        Some("ptt-9".into()),
			hold_origin: Some((10, 4)),
		};
		let mut quiet2 = false;
		let detached_ptt = hold_state.detach(&mut hud2, false, false, &mut quiet2);
		assert_eq!(detached_ptt.input.cancel_hold_audio.as_deref(), Some("ptt-9"));
		assert!(!detached_ptt.end_call);
		assert!(!detached_ptt.stop_voice_link);
		assert_eq!(hold_state.owner, AudioOwner::Idle);
		assert!(hud2.tg_reply.is_none());

		// Phone dictation owner is also cleared cleanly on reset_input.
		let mut dict_state = HoldState { owner: AudioOwner::Dictation(7), ..Default::default() };
		let dict_reset = dict_state.reset_input(&mut hud2, true);
		assert!(!dict_reset.restore_mute && dict_reset.cancel_hold_audio.is_none());
		assert_eq!(dict_state.owner, AudioOwner::Idle);
	}

	#[test]
	fn delayed_audio_end_cannot_take_a_new_owner_or_retarget_its_transcript() {
		let mut hud = Hud::default();
		let mut owner = AudioOwner::Idle;
		assert!(owner.start("ptt-b", &hud));
		assert!(!owner.finish("ptt-a"));
		assert!(owner.finish("ptt-b"));
		hud.view = HudView::Telegram;
		hud.tg_level = NoticeLevel::Thread { app: "ayugram".into(), notice_id: "other".into() };
		assert_eq!(owner.result(&hud), Some(Destination::Carly));
		assert!(owner.start("ptt-c", &hud));
		assert!(owner.finish("ptt-c"));
		hud.view = HudView::Dashboard;
		assert_eq!(owner.result(&hud), None);
		assert_eq!(owner, AudioOwner::Idle);
	}

	#[test]
	fn resolve_rejects_stale_queue_confirm_and_tg_reply_send_without_mutating_hud() {
		// 1. Stale Telegram Review tap targeting `review_send` MUST reject
		//    with Stale AND preserve `hud.tg_reply` untouched!
		let mut hud = Hud::default();
		seed_tg_thread(&mut hud, "tg42");
		let ctx = sample_ctx(false, false);
		assert!(matches!(
			hud.on_gesture("hold_start", "ring", None, ctx),
			HudCmd::TgReplyStart { .. }
		));
		hud.on_gesture("hold_end", "ring", None, ctx);
		assert_eq!(hud.on_reply_stt(Ok("Привет, скоро буду".into()), 1200), HudCmd::None);
		assert!(hud.tg_review_active());

		let frame = Frame {
			mode:     "telegram".into(),
			screen:   "review".into(),
			review:   true,
			focus_id: "review_send".into(),
			..Default::default()
		};
		let input = GestureInput {
			revision:          10,
			gesture:           "select".into(),
			source:            "ring".into(),
			target_id:         Some("review_send".into()),
			interaction_epoch: Some(1),
			..Default::default()
		};
		assert_eq!(resolve(&mut hud, &input, &frame, &Snapshot::default(), ctx), Err(LedgerStatus::Stale));
		assert!(hud.tg_review_active(), "rejected TgReplySend must NOT mutate hud.tg_reply");
		assert_eq!(hud.tg_reply.as_ref().unwrap().notice_id, "tg42");

		// 2. Hidden queue review under an un-reviewed Call frame MUST reject
		//    with Stale AND preserve `hud.view` untouched!
		let mut call_hud = Hud::default();
		call_hud.view = HudView::Call;
		let call_frame = Frame {
			mode:     "call".into(),
			screen:   "call".into(),
			review:   false,
			focus_id: "call".into(),
			..Default::default()
		};
		let call_input = GestureInput {
			revision:  12,
			gesture:   "select".into(),
			source:    "ring".into(),
			target_id: Some("call".into()),
			..Default::default()
		};
		let snap = Snapshot { revision: 9, review: true, waiting: 1, ..Default::default() };
		assert_eq!(
			resolve(&mut call_hud, &call_input, &call_frame, &snap, sample_ctx(true, true)),
			Err(LedgerStatus::Stale)
		);
		assert_eq!(call_hud.view, HudView::Call);
	}

	#[test]
	fn telegram_dictation_cancel_works_during_deferred_ptt_recording_and_transcribing() {
		// Case A: Active G2 PTT recording of a new Telegram reply while glasses
		// still display the deferred pre-hold `thread` frame (rev 10, epoch 5),
		// even though phone already advanced to `dictation` (rev 11, epoch 6).
		for cancel_gesture in ["back", "double"] {
			let mut hud = Hud::default();
			seed_tg_thread(&mut hud, "tg42");
			let mut state = HoldState::default();
			let thread_frame = Frame {
				revision:          10,
				interaction_epoch: 5,
				mode:              "telegram".into(),
				screen:            "thread".into(),
				focus_id:          "thread:tg42".into(),
				..Default::default()
			};
			let recent_before = VecDeque::from([10]);
			let hold_start = GestureInput {
				revision:          10,
				interaction_epoch: Some(5),
				gesture:           "hold_start".into(),
				source:            "glasses_r".into(),
				target_id:         Some("thread:tg42".into()),
				hold_id:           Some("ptt-1".into()),
				..Default::default()
			};
			let started = state
				.resolve_gesture(
					&mut hud,
					&hold_start,
					&GestureEnv {
						frame:              &thread_frame,
						snap:               &Snapshot::default(),
						ctx:                sample_ctx(false, false),
						recent_revs:        &recent_before,
						live:               false,
						call_epoch:         None,
						presented_call:     None,
						phone_voice_active: false,
					},
				)
				.unwrap();
			assert!(matches!(started.cmd, HudCmd::TgReplyStart { is_confirm: false, .. }));
			assert!(started.hold_started);
			assert!(matches!(
				state.owner,
				AudioOwner::Hold { destination: Destination::Reply(ref id), .. } if id == "tg42"
			));

			// Phone now presents the dictation frame (rev 11, epoch 6), clearing
			// `recent_revs` to `[11]`, while glasses deferred rendering and send
			// `back`/`double` against rev 10, epoch 5!
			let dictation_frame = Frame {
				revision:          11,
				interaction_epoch: 6,
				mode:              "telegram".into(),
				screen:            "dictation".into(),
				focus_id:          "dictation:tg42".into(),
				..Default::default()
			};
			let recent_after = VecDeque::from([11]);
			let cancel = GestureInput {
				revision:          10,
				interaction_epoch: Some(5),
				gesture:           cancel_gesture.into(),
				source:            "glasses_r".into(),
				target_id:         Some("thread:tg42".into()),
				cancels_ptt:       true,
				..Default::default()
			};
			assert!(state.accepts_revision(&cancel, Some(&dictation_frame), &recent_after));
			let cancelled = state
				.resolve_gesture(
					&mut hud,
					&cancel,
					&GestureEnv {
						frame:              &dictation_frame,
						snap:               &Snapshot::default(),
						ctx:                sample_ctx(false, false),
						recent_revs:        &recent_after,
						live:               false,
						call_epoch:         None,
						presented_call:     None,
						phone_voice_active: false,
					},
				)
				.unwrap();
			assert_eq!(cancelled.cmd, HudCmd::TgReplyCancel);
			let effects = state.reset_input(&mut hud, false);
			assert_eq!(effects.cancel_hold_audio.as_deref(), Some("ptt-1"));
			assert_eq!(state.owner, AudioOwner::Idle);
			assert!(state.hold.is_none());
			assert!(!hud.tg_reply_active());
		}

		// Case B: Active PTT confirm recording (`ConfirmDictating`) cancelled
		// with `back`/`double` restores `Review` text without wiping `hud.tg_reply`!
		let mut hud = Hud::default();
		seed_tg_thread(&mut hud, "tg42");
		let ctx = sample_ctx(false, false);
		hud.on_gesture("hold_start", "ring", None, ctx);
		hud.on_gesture("hold_end", "ring", None, ctx);
		hud.on_reply_stt(Ok("Буду в 19:00".into()), 1100);
		assert!(hud.tg_review_active());

		let mut state = HoldState::default();
		let review_frame = Frame {
			revision:          20,
			interaction_epoch: 8,
			mode:              "telegram".into(),
			screen:            "review".into(),
			review:            true,
			focus_id:          "review:tg42".into(),
			..Default::default()
		};
		let confirm_hold = GestureInput {
			revision:          20,
			interaction_epoch: Some(8),
			gesture:           "hold_start".into(),
			source:            "ring".into(),
			target_id:         Some("review:tg42".into()),
			hold_id:           Some("ptt-2".into()),
			..Default::default()
		};
		let started = state
			.resolve_gesture(
				&mut hud,
				&confirm_hold,
				&GestureEnv {
					frame:              &review_frame,
					snap:               &Snapshot::default(),
					ctx,
					recent_revs:        &VecDeque::from([20]),
					live:               false,
					call_epoch:         None,
					presented_call:     None,
					phone_voice_active: false,
				},
			)
			.unwrap();
		assert!(matches!(started.cmd, HudCmd::TgReplyStart { is_confirm: true, .. }));
		let confirm_frame = Frame { revision: 21, interaction_epoch: 9, ..review_frame };
		let cancel_confirm = GestureInput {
			revision:          20,
			interaction_epoch: Some(8),
			gesture:           "double".into(),
			source:            "ring".into(),
			target_id:         Some("review:tg42".into()),
			cancels_ptt:       true,
			..Default::default()
		};
		let cancelled = state
			.resolve_gesture(
				&mut hud,
				&cancel_confirm,
				&GestureEnv {
					frame:              &confirm_frame,
					snap:               &Snapshot::default(),
					ctx,
					recent_revs:        &VecDeque::from([21]),
					live:               false,
					call_epoch:         None,
					presented_call:     None,
					phone_voice_active: false,
				},
			)
			.unwrap();
		assert_eq!(cancelled.cmd, HudCmd::TgReplyCancel);
		let effects = state.reset_input(&mut hud, false);
		assert_eq!(effects.cancel_hold_audio.as_deref(), Some("ptt-2"));
		assert_eq!(state.owner, AudioOwner::Idle);
		assert!(
			matches!(
				hud.tg_reply.as_ref().map(|r| &r.phase),
				Some(ReplyPhase::Review { text, .. }) if text == "Буду в 19:00"
			),
			"cancelling ConfirmDictating must preserve restored Review text"
		);

		// Case C: Cancelling during `Transcribing` (after `hold_end`).
		let mut hud_t = Hud::default();
		seed_tg_thread(&mut hud_t, "tg42");
		let mut state_t = HoldState::default();
		let thread_frame = Frame {
			revision:          30,
			interaction_epoch: 10,
			mode:              "telegram".into(),
			screen:            "thread".into(),
			focus_id:          "thread:tg42".into(),
			..Default::default()
		};
		state_t
			.resolve_gesture(
				&mut hud_t,
				&GestureInput {
					revision:          30,
					interaction_epoch: Some(10),
					gesture:           "hold_start".into(),
					source:            "ring".into(),
					target_id:         Some("thread:tg42".into()),
					hold_id:           Some("ptt-3".into()),
					..Default::default()
				},
				&GestureEnv {
					frame:              &thread_frame,
					snap:               &Snapshot::default(),
					ctx,
					recent_revs:        &VecDeque::from([30]),
					live:               false,
					call_epoch:         None,
					presented_call:     None,
					phone_voice_active: false,
				},
			)
			.unwrap();
		let dict_frame = Frame {
			revision:          31,
			interaction_epoch: 11,
			mode:              "telegram".into(),
			screen:            "dictation".into(),
			focus_id:          "dictation:tg42".into(),
			..Default::default()
		};
		let ended = state_t
			.resolve_gesture(
				&mut hud_t,
				&GestureInput {
					revision:          30,
					interaction_epoch: Some(10),
					gesture:           "hold_end".into(),
					source:            "ring".into(),
					hold_id:           Some("ptt-3".into()),
					..Default::default()
				},
				&GestureEnv {
					frame:              &dict_frame,
					snap:               &Snapshot::default(),
					ctx,
					recent_revs:        &VecDeque::from([31]),
					live:               false,
					call_epoch:         None,
					presented_call:     None,
					phone_voice_active: false,
				},
			)
			.unwrap();
		assert_eq!(ended.cmd, HudCmd::TgReplyFinish);
		assert!(state_t.owner.finish("ptt-3"));
		assert!(matches!(state_t.owner, AudioOwner::Transcribing { .. }));

		let cancel_transcribing = state_t
			.resolve_gesture(
				&mut hud_t,
				&GestureInput {
					revision:          31,
					interaction_epoch: Some(11),
					gesture:           "back".into(),
					source:            "ring".into(),
					..Default::default()
				},
				&GestureEnv {
					frame:              &dict_frame,
					snap:               &Snapshot::default(),
					ctx,
					recent_revs:        &VecDeque::from([31]),
					live:               false,
					call_epoch:         None,
					presented_call:     None,
					phone_voice_active: false,
				},
			)
			.unwrap();
		assert_eq!(cancel_transcribing.cmd, HudCmd::TgReplyCancel);
		state_t.reset_input(&mut hud_t, false);
		assert_eq!(state_t.owner, AudioOwner::Idle);
		assert!(!hud_t.tg_reply_active());
		assert_eq!(state_t.owner.result(&hud_t), None);
	}
}
