//! Text-only Gemini Live diagnostics. Never serialize an RPC frame, tool
//! arguments, PCM, headers, credentials or the host's context. This is not
//! agent memory.
use serde::{Deserialize, Serialize};

/// Bound the wire payload as well as the on-disk archive.
const LIMIT: usize = 256 * 1024;
const MAX_EVENTS: usize = 256;

/// What actually happened at each boundary, not what the model claimed
/// happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
	/// Final input transcription.
	Heard,
	/// Final output transcription, not proof of physical playback.
	Said,
	/// Unfinished speech at interruption or hangup.
	Partial,
	/// Model output before any confirmed result.
	Withheld,
	/// Gemini asked for a function call.
	Requested,
	/// The client recovered a missing call.
	Recovery,
	/// Accepted by the executor queue.
	Queued,
	/// Actual child model sent a prompt.
	Sent,
	/// Tool name and lifecycle only.
	Tool,
	/// Successful executor response.
	Result,
	/// Unconfirmed executor response.
	Error,
	/// Requested cancellation, not an assertion of undo.
	Cancel,
	/// Barge-in.
	Interrupted,
	/// Device-local command.
	Phone,
	/// Call closed.
	End,
}

/// One timestamped observation. `id` correlates a request and its eventual
/// answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
	/// Elapsed milliseconds, using a monotonic clock.
	pub ms:   u64,
	/// Origin of this observation.
	pub kind: Kind,
	/// Empty on dialogue without an executor.
	pub id:   String,
	/// Bounded plain text only.
	pub text: String,
}

/// Private transcript of one call. Not a recording of the speaker or
/// microphone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Replay {
	/// UTC microseconds at call start.
	pub started:   i64,
	/// Android microphone, rather than local desktop.
	pub phone:     bool,
	/// Actual model configured for the call.
	pub executor:  String,
	/// True if the bounds omitted any text/events.
	pub truncated: bool,
	/// Observations in receipt order.
	pub events:    Vec<Entry>,
}

#[cfg(desktop)]
pub(crate) struct Recorder {
	start: std::time::Instant,
	bytes: usize,
	heard: String,
	said:  String,
	data:  Replay,
}

#[cfg(desktop)]
impl Recorder {
	pub fn new(phone: bool, executor: &str) -> Self {
		Self {
			start: std::time::Instant::now(),
			bytes: 0,
			heard: String::new(),
			said:  String::new(),
			data:  Replay {
				started: jiff::Timestamp::now().as_microsecond(),
				phone,
				executor: executor.chars().take(128).collect(),
				truncated: false,
				events: Vec::new(),
			},
		}
	}

	pub fn record(&mut self, kind: Kind, id: &str, text: &str) {
		let data = &mut self.data;
		if data.events.len() >= MAX_EVENTS || self.bytes >= LIMIT - 32768 {
			data.truncated = true;
			return;
		}
		let text = text.trim();
		let entry = Entry {
			ms: self.start.elapsed().as_millis() as u64,
			kind,
			id: id.chars().take(128).collect(),
			text: text.chars().take(4096).collect(),
		};
		data.truncated |= entry.text.len() != text.len() || entry.id.len() != id.len();
		self.bytes += serde_json::to_vec(&entry).expect("entry").len() + 1;
		data.events.push(entry);
	}

	pub fn voice(&mut self, event: &crate::Voice) {
		use crate::Voice;
		match event {
			Voice::Heard(text, false) => self.heard.clone_from(text),
			Voice::Said(text, false) => self.said.clone_from(text),
			Voice::Heard(text, true) => {
				self.heard.clear();
				self.record(Kind::Heard, "", text);
			},
			Voice::Said(text, true) => {
				self.said.clear();
				self.record(Kind::Said, "", text);
			},
			Voice::Phase(phase) if phase == "interrupted" => {
				self.flush_partial();
				self.record(Kind::Interrupted, "", "");
			},
			_ => {},
		}
	}

	fn flush_partial(&mut self) {
		if !self.heard.is_empty() {
			let text = std::mem::take(&mut self.heard);
			self.record(Kind::Partial, "Вы", &text);
		}
		if !self.said.is_empty() {
			let text = std::mem::take(&mut self.said);
			self.record(Kind::Partial, "Carly", &text);
		}
	}

	pub fn finish(&mut self, reason: &str) -> Option<Box<Replay>> {
		self.flush_partial();
		if self.data.events.is_empty() {
			return None;
		}
		self.record(Kind::End, "", reason);
		let events = std::mem::take(&mut self.data.events);
		Some(Box::new(Replay { events, ..self.data.clone() }))
	}
}

#[cfg(native)]
mod archive {
	use std::{
		fs,
		io::{self, Read as _, Write as _},
		path::Path,
	};

	use super::{LIMIT, MAX_EVENTS, Replay};

	fn files(dir: &Path) -> io::Result<Vec<i64>> {
		let mut ids: Vec<_> = fs::read_dir(dir)?
			.filter_map(|entry| {
				let entry = entry.ok()?;
				if !entry.file_type().ok()?.is_file() {
					return None;
				}
				entry
					.file_name()
					.to_str()?
					.strip_suffix(".json")?
					.parse::<i64>()
					.ok()
			})
			.collect();
		ids.sort_unstable_by(|a, b| b.cmp(a));
		Ok(ids)
	}

	impl Replay {
		/// Write one complete call into the owner's cache. Never append to a
		/// previous call or redirect through a pre-existing link.
		pub fn save(&self, dir: &Path) -> io::Result<()> {
			let bytes = serde_json::to_vec(self)?;
			if bytes.len() > LIMIT
				|| self.events.is_empty()
				|| self.events.len() > MAX_EVENTS
				|| self.started <= 0
			{
				return Err(io::Error::other("Invalid voice replay"));
			}
			stencil_sys::fs::private_dirs()
				.recursive(true)
				.create(dir)?;
			if !dir.symlink_metadata()?.is_dir() {
				return Err(io::Error::other("Invalid archive"));
			}
			let path = dir.join(format!("{}.json", self.started));
			let temp = path.with_extension(format!("{}.tmp", std::process::id()));
			let mut file = stencil_sys::fs::private_files()
				.write(true)
				.create_new(true)
				.open(&temp)?;
			if let Err(e) = file.write_all(&bytes).and_then(|()| {
				drop(file);
				fs::rename(&temp, path)
			}) {
				let _ = fs::remove_file(temp);
				return Err(e);
			}
			let _ = fs::remove_file(dir.join("Carly-Voice-Replay.html"));
			for id in files(dir)?.into_iter().skip(8) {
				fs::remove_file(dir.join(format!("{id}.json")))?;
			}
			Ok(())
		}

		/// Newest first. A corrupt file never hides the other calls.
		pub fn recent(dir: &Path) -> io::Result<Vec<Self>> {
			if !dir.try_exists()? {
				return Ok(Vec::new());
			}
			if !dir.symlink_metadata()?.is_dir() {
				return Err(io::Error::other("Invalid archive"));
			}
			Ok(files(dir)?
				.into_iter()
				.take(8)
				.filter_map(|id| {
					let mut bytes = Vec::new();
					fs::File::open(dir.join(format!("{id}.json")))
						.ok()?
						.take(LIMIT as u64 + 1)
						.read_to_end(&mut bytes)
						.ok()?;
					if bytes.len() > LIMIT {
						return None;
					}
					let call: Self = serde_json::from_slice(&bytes).ok()?;
					(call.started == id && !call.events.is_empty() && call.events.len() <= MAX_EVENTS)
						.then_some(call)
				})
				.collect())
		}
	}
}

#[cfg(all(test, desktop))]
mod tests {
	use super::*;
	#[test]
	fn archive_is_private_bounded_and_survives_a_damaged_record() {
		let root = tempfile::tempdir().unwrap();
		let dir = root.path().join("voice-replay");
		let mut recorder = Recorder::new(true, crate::HELIUM_LOW);
		assert!(recorder.finish("").is_none());
		for _ in 0..400 {
			recorder.record(Kind::Heard, "", &"я".repeat(4200));
		}
		let mut call = recorder.finish("").unwrap();
		assert!(call.truncated);
		for id in 1..=10 {
			call.started = id;
			call.save(&dir).unwrap();
		}
		assert!(!dir.join("2.json").exists());
		let calls = Replay::recent(&dir).unwrap();
		assert_eq!(calls.len(), 8);
		assert_eq!(&calls[0], &*call);
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt;
			assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o077, 0);
			assert_eq!(dir.join("10.json").metadata().unwrap().permissions().mode() & 0o077, 0);
		}
		std::fs::write(dir.join("10.json"), b"invalid").unwrap();
		assert_eq!(Replay::recent(&dir).unwrap().len(), 7);
	}
}
