//! A candidate becomes visible only on a plugin acknowledgement. Keep the frame
//! straddling the left edge, even if the wearer spent 30 s on one static page.
use std::{
	collections::VecDeque,
	time::{Duration, Instant},
};

use super::{
	super::{Model, bridge::Frame},
	Clip, Event, Shot, Target,
};

const WINDOW: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(in crate::view::g2) struct Recorder {
	pending: VecDeque<Shot>,
	shown:   VecDeque<(Instant, Shot)>,
	events:  VecDeque<(Instant, Event)>,
}

fn bounded(text: &str) -> String {
	text.chars().take(80).collect()
}

impl Recorder {
	// Only the already scrubbed projection and display labels. No raw HUD,
	// notice identifiers, PIN, speech stream, command tokens or hidden sessions.
	pub(in crate::view::g2) fn offer(&mut self, frame: &Frame, page: &Model) {
		if frame.mode == "idle" || self.pending.back().is_some_and(|f| f.rev == frame.revision) {
			return;
		}
		let mut shot = Shot {
			rev: frame.revision,
			epoch: frame.interaction_epoch,
			screen: frame.screen.clone(),
			review: frame.review,
			page: frame.page,
			pages: frame.pages,
			selected: frame.list_items.iter().position(|i| i.selected),
			..Shot::default()
		};
		if !page.sensitive
			&& matches!(frame.screen.as_str(), "home" | "queue" | "question" | "sessions")
		{
			shot.title = bounded(&page.title);
			shot.lines = page.lines.iter().take(6).map(|l| bounded(l)).collect();
			shot.footer = bounded(&frame.footer);
			shot.items = frame
				.list_items
				.iter()
				.take(8)
				.map(|i| bounded(&i.label))
				.collect();
			if frame.screen == "home"
				&& let Some(card) = &frame.focus_card
			{
				shot.title = bounded(&card.status);
				shot.lines = vec![bounded(&card.header), bounded(&card.detail)];
			}
		} else {
			shot.masked = true;
			shot.lines = vec![String::new(); frame.lines.len().min(6)];
			shot.items = vec![String::new(); frame.list_items.len().min(8)];
		}
		if self.pending.len() == 12 {
			self.pending.pop_front();
		}
		self.pending.push_back(shot);
	}

	fn trim(&mut self, now: Instant) {
		while self
			.shown
			.get(1)
			.is_some_and(|(at, _)| now.saturating_duration_since(*at) >= WINDOW)
		{
			self.shown.pop_front();
		}
		while self
			.events
			.front()
			.is_some_and(|(at, _)| now.saturating_duration_since(*at) > WINDOW)
		{
			self.events.pop_front();
		}
	}

	pub(in crate::view::g2) fn seen(&mut self, rev: u64, now: Instant) {
		self.trim(now);
		if rev == 0 || self.shown.back().is_some_and(|(_, f)| f.rev >= rev) {
			return;
		}
		let Some(i) = self.pending.iter().position(|f| f.rev == rev) else {
			return;
		};
		let shot = self.pending.remove(i).expect("matched candidate");
		if self.shown.len() == 256 {
			self.shown.pop_front();
		}
		self.shown.push_back((now, shot));
	}

	pub(in crate::view::g2) fn event(&mut self, event: Event, now: Instant) {
		self.trim(now);
		if self.events.len() == 512 {
			self.events.pop_front();
		}
		self.events.push_back((now, event));
	}

	pub(in crate::view::g2) fn trace(&mut self, payload: &serde_json::Value, now: Instant) {
		let Some(entries) = payload["entries"].as_array() else {
			return;
		};
		for entry in entries.iter().take(32) {
			let Some(rev) = entry["rev"].as_u64() else {
				continue;
			};
			let kind = entry["rawEnvelope"].as_str();
			if kind == Some("frame")
				&& entry["eventType"] == "present"
				&& entry["resultStatus"] == "applied"
			{
				self.seen(rev, now);
			} else if kind != Some("gesture") {
				continue;
			}
			let label = |key: &str| {
				entry[key]
					.as_str()
					.filter(|s| {
						s.len() <= 40 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
					})
					.unwrap_or("")
					.to_owned()
			};
			let ms = |key: &str| {
				entry[key]
					.as_f64()
					.filter(|n| *n >= 0.)
					.map(|n| n.round() as u32)
			};
			self.event(
				Event {
					rev,
					kind: label("eventType"),
					source: label("source"),
					status: label("resultStatus"),
					reason: label("dropReason"),
					ack: ms("ackMs"),
					lens: ms("lensMs"),
					..Event::default()
				},
				now,
			);
		}
	}

	pub(in crate::view::g2) fn clip(
		&self,
		now: Instant,
		plugin: &str,
		request: Request,
	) -> Option<Clip> {
		let first = self.shown.front()?.0;
		let duration = now
			.saturating_duration_since(first)
			.min(Duration::from_secs(request.seconds.into()));
		let start = now - duration;
		let offset = |at: Instant| at.saturating_duration_since(start).as_millis() as u32;
		let skip = self
			.shown
			.partition_point(|(at, _)| *at <= start)
			.saturating_sub(1);
		let frames = self
			.shown
			.iter()
			.skip(skip)
			.map(|(at, f)| Shot { ms: offset(*at), ..f.clone() })
			.collect();
		let events = self
			.events
			.iter()
			.filter(|(at, _)| *at >= start)
			.map(|(at, e)| Event { ms: offset(*at), ..e.clone() })
			.collect();
		Some(Clip {
			saved: super::super::now_ms(),
			duration: offset(now),
			plugin: bounded(plugin),
			tern: crate::VERSION.into(),
			frames,
			events,
			note: request.note,
			target: request.target,
			demo: request.demo,
			..Clip::default()
		})
	}
}

pub(in crate::view::g2) struct Request {
	pub seconds: u8,
	pub note:    String,
	pub target:  Target,
	pub demo:    bool,
}

impl Default for Request {
	fn default() -> Self {
		Self { seconds: 30, note: String::new(), target: Target::Phone, demo: false }
	}
}

impl Request {
	pub(in crate::view::g2) fn spoken(text: &str) -> Option<Self> {
		let normalized = text.to_lowercase();
		let words: Vec<_> = normalized
			.split(|c: char| !c.is_alphanumeric())
			.filter(|s| !s.is_empty())
			.collect();
		let words = match words.as_slice() {
			["карли" | "carly", rest @ ..] => rest,
			other => other,
		};
		let ["сохрани" | "запомни" | "save", rest @ ..] = words else {
			return None;
		};
		let mut request = Self::default();
		match rest {
			["последние" | "последних" | "last", count, unit, ..]
				if unit.starts_with("секунд") || unit.starts_with("second") =>
			{
				request.seconds = match *count {
					"десять" => 10,
					"пятнадцать" => 15,
					"двадцать" => 20,
					"тридцать" => 30,
					other => other.parse().ok()?,
				};
				if !(1..=30).contains(&request.seconds) {
					return None;
				}
			},
			["повтор" | "реплей" | "replay" | "эпизод", ..] => {},
			_ => return None,
		}
		request.demo = rest
			.iter()
			.any(|w| w.starts_with("демонстрац") || matches!(*w, "демо" | "друзей" | "demo"));
		// A quoted, negated or ambiguous mention must never move a clip off
		// the phone. Only accept one affirmative, terminal transfer clause.
		if !request.demo {
			let verb = |word: &str| matches!(word, "передай" | "отправь" | "send");
			if let [prefix @ .., action, name] = rest
				&& verb(action)
				&& !prefix.iter().any(|w| {
					verb(w)
						|| matches!(
							*w,
							"не" | "нет" | "нельзя" | "без" | "not" | "never" | "don" | "астре" | "неону"
						)
				})
				&& (matches!(
					prefix,
					["повтор" | "реплей" | "replay" | "эпизод"]
						| [_, _, "секунд" | "секунды" | "секунду" | "seconds"]
				) || normalized
					.rsplit(['.', '!', '?'])
					.find(|s| !s.trim().is_empty())
					.is_some_and(|s| s.trim_start().starts_with(action)))
			{
				request.target = match *name {
					"астре" | "astra" => Target::Astra,
					"неону" | "neon" => Target::Neon,
					_ => Target::Phone,
				};
			}
			request.note = text.chars().take(1000).collect();
		}
		Some(request)
	}
}
