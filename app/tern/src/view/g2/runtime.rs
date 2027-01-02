//! Device-side state transitions. No Android handles, UI nodes or wall-clock identity.
use super::{Snapshot, bridge::{Frame, GestureInput, LedgerStatus}, display::hud::{GestureCtx, Hud, HudCmd, HudView, NoticeLevel}};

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

	pub fn detach(&mut self, generation: u64) {
		if generation == 0 || self.generation != generation { return; }
		#[cfg(target_os = "android")]
		self.schedule(None);
		self.wake.set(stencil_thread::Wake::Noop);
		self.generation = self.generation.wrapping_add(1);
		if let Some(d) = &mut self.driver {
			// Invalidate UI-bound controls without losing the listener or replay history.
			d.last_queue = None;
			d.turn = None;
			d.reading = None;
			d.queue = Default::default();
			#[cfg(target_os = "android")]
			d.phone.detach();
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
				if !matches!(reply.phase, super::display::hud::ReplyPhase::Review { .. }) { return false; }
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
				let confirming = matches!(reply.phase, super::display::hud::ReplyPhase::ConfirmDictating { .. }
					| super::display::hud::ReplyPhase::ConfirmTranscribing { .. });
				(reply.notice_id == *id && confirming == matches!(destination, Destination::Confirm(_))).then_some(destination)
			},
		}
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
			"telegram" => HudView::Telegram,
			"queue" => HudView::Queue,
			"call" => HudView::Call,
			"dashboard" if frame.screen == "sessions" => HudView::Sessions,
			"dashboard" => HudView::Dashboard,
			_ => return Err(stale),
		};
		if hud.view != expected_view { return Err(stale); }
		if frame.screen == "dictation" && !(frame.mode == "telegram"
			&& matches!(input.gesture.as_str(), "back" | "double")
			&& hud.tg_reply.as_ref().is_some_and(|reply| frame.focus_id == format!("dictation:{}", reply.notice_id))) {
			return Err(stale);
		}
	}
	let mut target = input.target_id.as_deref();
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
			if !queue.review || input.session.is_none() || target != Some(frame.focus_id.as_str())
				|| frame.focus_id != format!("review:{}", queue.revision) { return Err(stale); }
			return Ok(HudCmd::QueueConfirm);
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
	// Never allow hidden queue state (e.g. under a call or dictation) to confirm.
	if matches!(cmd, HudCmd::QueueConfirm | HudCmd::TgReplySend { .. }) { return Err(stale); }
	Ok(cmd)
}

#[cfg(test)]
mod tests {
	use super::*;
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
}
