//! A phone owns the microphone, the visible queue and the glasses. Local
//! windows can watch that projection through an authenticated omp session;
//! the broker never executes a command or replays one after a disconnect.

use serde::{Deserialize, Serialize};

/// Most bytes in the JSON of a single projected page.
#[cfg(hosts)]
pub(crate) const MAX_PAGE: usize = 24 * 1024;

/// Explicit snapshots only. Live pages keep their original, much smaller limit.
pub(crate) const MAX_REPLAY: usize = 512 * 1024;

/// Display values, not an agent transcript or credentials. Also used by
/// the native phone sheet: the one-time pairing code stays on that phone.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Model {
	pub(crate) live:             bool,
	pub(crate) online:           bool,
	pub(crate) wearing:          bool,
	pub(crate) lens:             bool,
	pub(crate) paired:           bool,
	pub(crate) ring:             bool,
	pub(crate) battery:          Option<u8>,
	pub(crate) muted:            bool,
	pub(crate) recording:        bool,
	pub(crate) speaking:         bool,
	pub(crate) level:            u8,
	pub(crate) elapsed_sec:      u64,
	pub(crate) waiting:          usize,
	pub(crate) list:             bool,
	pub(crate) review:           bool,
	pub(crate) choices:          usize,
	pub(crate) sensitive:        bool,
	pub(crate) page:             usize,
	pub(crate) pages:            usize,
	pub(crate) wear:             String,
	pub(crate) status:           String,
	pub(crate) target:           String,
	pub(crate) transcript:       String,
	pub(crate) answer:           String,
	pub(crate) title:            String,
	pub(crate) lines:            Vec<String>,
	pub(crate) right_lines:      Vec<String>,
	pub(crate) footer:           String,
	#[serde(skip)]
	pub(crate) pin:              String,
	#[serde(skip)]
	pub(crate) plugin_version: Option<String>,
	#[serde(skip)]
	pub(crate) recovery: bool,
	pub(crate) telegram_enabled: bool,
	pub(crate) telegram_unread:  usize,
}

impl Model {
	/// Keep only what the active lens page would show. Captured speech,
	/// pairing codes and unabridged replies never cross this channel.
	pub(crate) fn projection(&self) -> Self {
		Self {
			live: self.live,
			online: true,
			wearing: self.wearing,
			lens: self.lens,
			paired: self.paired,
			ring: self.ring,
			battery: self.battery,
			muted: self.muted,
			recording: self.recording,
			speaking: self.speaking,
			level: self.level,
			elapsed_sec: self.elapsed_sec,
			waiting: self.waiting,
			list: self.list,
			review: self.review,
			choices: self.choices,
			sensitive: self.sensitive,
			page: self.page,
			pages: self.pages,
			wear: self.wear.clone(),
			status: self.status.clone(),
			target: self.target.clone(),
			title: self.title.clone(),
			lines: self.lines.clone(),
			right_lines: self.right_lines.clone(),
			footer: self.footer.clone(),
			telegram_enabled: self.telegram_enabled,
			telegram_unread: self.telegram_unread,
			..Self::default()
		}
	}
}

/// Native controls. Pairing and phone-only settings stay local to the phone.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Action {
	/// Start a live voice call.
	Start,
	/// Hang up the current call.
	End,
	/// Mute or resume capture.
	Mute(bool),
	/// Interrupt playback (barge-in).
	Silence,
	/// Enable or disable the paired Even G2 lens integration.
	Lens(bool),
	/// Pair the installed Even Hub app.
	Pair,
	/// Revoke its local credential.
	Unpair,
	/// Open Android Notification Listener settings for AyuGram/Telegram.
	OpenTelegramSettings,
	/// Open the installed Even app, never a prototype URL.
	OpenEven,
	Recovery,
	/// Confirm the currently reviewed choice.
	Confirm,
	/// Return to the waiting queue list.
	Queue,
	/// Open a waiting question by index.
	Question(usize),
	/// Select a choice option by index.
	Option(usize),
	/// Legacy text command (always rejected from desktop).
	Command(String),
}

impl Action {
	/// A desktop toolbar/popover can control the active call and queue, never
	/// change phone-only pairing/settings or inject arbitrary speech.
	pub(crate) fn from_desktop(&self, page: &Model) -> bool {
		match self {
			Self::Start => !page.live,
			Self::End | Self::Mute(_) | Self::Silence => page.live,
			Self::Confirm => page.review,
			Self::Queue | Self::Question(_) | Self::Option(_) => page.live || page.waiting > 0,
			Self::Lens(_)
			| Self::Pair
			| Self::Unpair
			| Self::OpenTelegramSettings
			| Self::OpenEven
			| Self::Recovery
			| Self::Command(_) => false,
		}
	}
}

/// The daemon assigns the source connection. A new phone (or reconnect)
/// cannot inherit an action addressed to the former holder.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Message {
	/// Subscribe from a window on the host machine.
	Watch,
	/// Replace the displayed page and invalidate commands for old content.
	Page {
		/// Daemon connection (zero before routing).
		from:     u64,
		/// Opaque per-phone content generation, not a clock tick.
		revision: u64,
		/// The currently visible text and call state.
		model:    Box<Model>,
	},
	/// One action on a known projection. Never journaled or retried.
	Control {
		/// Source phone connection.
		to:       u64,
		/// The page on which the user acted.
		revision: u64,
		/// A fixed native action.
		action:   Action,
	},
	/// A saved clip for manual review. Never a remote prompt or a control.
	Replay {
		/// Authenticated source, assigned by the daemon.
		from: u64,
		/// Correlates exactly one save with a local storage receipt.
		ticket: u64,
		/// Bounded snapshot, not executable player code.
		json: String,
	},
	/// A local viewer persisted the clip, not an agent delivery receipt.
	Stored {
		/// Publisher connection.
		to: u64,
		/// The replay request being answered.
		ticket: u64,
		/// Whether the snapshot is available locally.
		ok: bool,
	},
	/// The publisher vanished. Zero resets the local client's entire link.
	Gone(u64),
}
