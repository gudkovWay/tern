//! A phone owns the microphone, the visible queue and the glasses. Local
//! windows can watch that projection through an authenticated omp session;
//! the broker never executes a command or replays one after a disconnect.

use serde::{Deserialize, Serialize};

/// Most bytes in the JSON of a single projected page.
#[cfg(hosts)]
pub(crate) const MAX_PAGE: usize = 24 * 1024;

/// Display values, not an agent transcript or credentials. Also used by
/// the native phone sheet: the one-time pairing code stays on that phone.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Model {
	pub(crate) status:          String,
	pub(crate) route:           String,
	pub(crate) wear:            String,
	pub(crate) target:          String,
	pub(crate) title:           String,
	pub(crate) transcript:      String,
	pub(crate) answer:          String,
	#[serde(skip)]
	pub(crate) pin:             String,
	#[serde(skip)]
	pub(crate) summary_enabled: bool,
	#[serde(skip)]
	pub(crate) summary_notice:  String,
	pub(crate) next_signal:     String,
	pub(crate) lines:           Vec<String>,
	pub(crate) page:            usize,
	pub(crate) pages:           usize,
	pub(crate) waiting:         usize,
	pub(crate) list:            bool,
	pub(crate) review:          bool,
	pub(crate) choices:         usize,
	pub(crate) headset:         bool,
	pub(crate) elapsed_sec:     u64,
	pub(crate) level:           u8,
	pub(crate) live:            bool,
	pub(crate) muted:           bool,
	pub(crate) speaking:        bool,
	pub(crate) online:          bool,
	pub(crate) wearing:         bool,
	pub(crate) lens:            bool,
	pub(crate) dnd:             bool,
	pub(crate) signals:         bool,
	pub(crate) voice:           bool,
	pub(crate) mirror:          bool,
	pub(crate) recording:       bool,
	pub(crate) sensitive:       bool,
}

impl Model {
	/// Keep only what the active lens page would show. Captured speech,
	/// pairing codes and unabridged replies never cross this channel.
	pub(crate) fn projection(&self) -> Self {
		let mut page = Self {
			status: self.status.clone(),
			route: self.route.clone(),
			wear: self.wear.clone(),
			next_signal: self.next_signal.clone(),
			waiting: self.waiting,
			elapsed_sec: self.elapsed_sec,
			level: self.level,
			live: self.live,
			muted: self.muted,
			speaking: self.speaking,
			online: true,
			wearing: self.wearing,
			lens: self.lens,
			dnd: self.dnd,
			signals: self.signals,
			voice: self.voice,
			mirror: self.mirror,
			recording: self.recording,
			headset: self.headset,
			..Self::default()
		};
		if self.mirror {
			page.target.clone_from(&self.target);
			page.title.clone_from(&self.title);
			page.lines.clone_from(&self.lines);
			page.page = self.page;
			page.pages = self.pages;
			page.sensitive = self.sensitive;
			page.list = self.list;
			page.review = self.review;
			page.choices = self.choices;
		}
		page
	}
}

/// Native controls. Pairing, new calls and arbitrary speech are local only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Action {
	/// Start from the foreground app.
	Start,
	/// Hang up the current call.
	End,
	/// Mute or resume capture.
	Mute(bool),
	/// Interrupt playback.
	Silence,
	/// One volume step.
	Volume(i32),
	/// Allow the paired lens to collect frames.
	Lens(bool),
	/// Silence new agent alerts.
	Dnd(bool),
	/// Send neutral attention cues.
	Signals(bool),
	/// Speak answers over a private route.
	Voice(bool),
	/// Share this page with local windows.
	Mirror(bool),
	/// Show or play a single neutral cue.
	TestSignal,
	/// Pair the installed Even Hub app.
	Pair,
	/// Revoke its local credential.
	Unpair,
	/// Copy the Custom Agent address on the phone.
	#[serde(skip)]
	SummaryUrl,
	/// Issue or revoke the separate, read-only Even AI token on the phone.
	#[serde(skip)]
	SummaryKey(bool),
	/// Navigate the queue or interpret an utterance.
	Command(String),
}

impl Action {
	/// A toolbar can control an existing call, never start recording or
	/// inject dictated text. Navigation is bound to the page on display.
	pub(crate) fn from_desktop(&self, page: &Model) -> bool {
		match self {
			Self::Pair | Self::Unpair | Self::Start | Self::SummaryUrl | Self::SummaryKey(_) => false,
			Self::Volume(step) => page.live && page.headset && matches!(step, -1 | 1),
			Self::Mute(_) | Self::End | Self::Silence => page.live,
			Self::Command(action) => {
				let numbered = action
					.strip_prefix("вопрос ")
					.or_else(|| action.strip_prefix("выбрать вариант "))
					.is_some_and(|n| n.parse::<u16>().is_ok_and(|index| index > 0));
				page.live
					&& page.mirror
					&& (numbered
						|| matches!(
							action.as_str(),
							"расскажи про первый вопрос"
								| "открыть"
								| "вверх"
								| "вниз"
								| "назад"
								| "на что это повлияет"
								| "покажи цитату"
								| "весь ответ"
								| "подтвердить"
								| "отложить"
								| "что изменилось"
								| "закладка"
								| "к закладке"
								| "к списку"
								| "очередь"
								| "варианты"
								| "статус ответа"
								| "история"
								| "отложить все"
						))
			},
			Self::Lens(_)
			| Self::Dnd(_)
			| Self::Voice(_)
			| Self::Signals(_)
			| Self::Mirror(_)
			| Self::TestSignal => true,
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
	/// The publisher vanished. Zero resets the local client's entire link.
	Gone(u64),
}
