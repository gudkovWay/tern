//! Call-local view of Needs. Ordinals name entries in the presented list;
//! neither a new notification nor desktop focus can retarget an answer.

mod source;
#[cfg(all(test, native))]
mod tests;
mod voice;

use std::{
	collections::{HashMap, VecDeque},
	rc::Rc,
};

use source::{Message, OptionRow, Target, Version};

use super::{Tern, inbox};
use crate::{
	attention::{AttentionState, Prompt},
	daemon::{
		client::OmpSession,
		omp::prompt::{self, Reply},
	},
	needs::{Group, Key},
	session::hosts::{self, HostState},
};

const LINES: usize = 4;
const WIDTH: usize = 36;
const MAX_HOLES: usize = 64;
const SNOOZE: u64 = 600_000;
const STALE: &str = "Вопрос уже закрыт или изменился. Обнови список.";
const ACCEPTED: &str = "ПК принял ответ.";
const PENDING: &str = "Жду квитанцию от ПК.";
const OPEN: &str = "Вопрос ещё открыт. Повторно не отправляю.";
const NO_RECEIPT: &str = "Нет квитанции от ПК. Статус неизвестен. Повторно не отправляю.";

/// `page` is one-based. `alert` is an opaque, content-free deduplication key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
	pub waiting:      usize,
	pub list:         bool,
	/// True only while a live, bound choice awaits confirmation.
	pub review:       bool,
	pub target:       String,
	pub title:        String,
	pub lines:        Vec<String>,
	pub page:         usize,
	pub pages:        usize,
	pub choices:      usize,
	/// Zero-based highlighted option, never a confirmation.
	pub selected:     Option<usize>,
	pub revision:     u64,
	pub alert:        Option<String>,
	/// Latest eligible transition (never a pane title or the agent's text).
	pub signal:       Option<String>,
	pub signal_label: Option<&'static str>,
	pub sensitive:    bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
	Say(String),
	Ask { text: String, context: String, pane: Option<u64> },
	None,
}

#[derive(Clone, PartialEq, Eq)]
struct Agent {
	target: Target,
	name:   String,
	label:  usize,
	state:  AttentionState,
}

impl Agent {
	fn title(&self) -> String {
		format!("A{} · {}", self.label, self.name)
	}
}

struct Wait {
	serial:      u64,
	target:      Target,
	title:       String,
	prompt:      Option<Prompt>,
	version:     Option<Version>,
	watch:       Option<prompt::Key>,
	choices:     Vec<OptionRow>,
	minutes:     u64,
	quiet_until: Option<u64>,
	critical:    bool,
	muted:       bool,
	audible:     bool,
}

/// Retain the original addressee even after a row goes stale. A later wait
/// from the same pane must never be selected by that old ordinal or name.
#[derive(Clone)]
struct Row {
	serial: u64,
	label:  usize,
	name:   String,
}

#[derive(Clone, Default)]
enum Mode {
	#[default]
	List,
	Agent,
	Question,
	Review {
		lines: Rc<Vec<String>>,
		page:  usize,
	},
	Read {
		message: Rc<Message>,
		quote:   bool,
	},
	Report {
		title: &'static str,
		lines: Rc<Vec<String>>,
	},
}

#[derive(Clone, Default)]
struct Position {
	mode:     Mode,
	target:   Option<Target>,
	question: Option<u64>,
	// List/choice index, report page, or byte offset in a versioned message.
	cursor:   usize,
}

/// A one-shot answer or an explicit read-only lookup. Dropping the
/// session on expiry also drops all late replies to that ticket.
struct Post {
	pane:    u64,
	key:     prompt::Key,
	ticket:  u64,
	pending: Option<(OmpSession, u64)>,
	result:  &'static str,
}

impl Post {
	fn poll(&mut self, app: &Tern, now: u64) -> Option<&'static str> {
		let (session, started) = self.pending.as_ref()?;
		let connected = app
			.session
			.host(hosts::host_of(self.pane))
			.is_some_and(|host| {
				matches!(host.link.state, HostState::Connected)
					&& host
						.link
						.client()
						.is_some_and(|c| session.prompt_current(c))
			});
		self.result = if !connected || now.saturating_sub(*started) >= prompt::TIMEOUT_MS {
			NO_RECEIPT
		} else {
			match session.take_prompt()? {
				Reply::Accepted => ACCEPTED,
				Reply::Closed => STALE,
				Reply::Open => OPEN,
				_ => NO_RECEIPT,
			}
		};
		self.pending = None;
		Some(self.result)
	}
}

// Waiting is a transition, not a count. Closing one row of a previously
// announced group must not chime again for the remaining rows.
struct Signal {
	key:        String,
	wait:       Option<u64>,
	completion: Option<(Target, AttentionState)>,
	label:      &'static str,
}

#[derive(Default)]
pub struct Queue {
	labels:      HashMap<u64, usize>,
	agents:      Vec<Agent>,
	waiting:     Vec<Wait>,
	shown:       Vec<Row>,
	list_stale:  bool,
	next:        u64,
	position:    Position,
	back:        VecDeque<Position>,
	bookmark:    Option<Position>,
	history:     VecDeque<String>,
	changes:     VecDeque<String>,
	quiet_until: Option<u64>,
	alert:       Option<String>,
	alert_seq:   u64,
	signal:      Option<Signal>,
	last_post:   Option<u64>,
	post:        Option<Post>,
	receipts:    VecDeque<String>,
	// A reconnect gives the same ask a fresh watch, not a fresh right
	// to answer. Only a different server question can clear this latch.
	sent:        HashMap<u64, prompt::Key>,
	// One in-flight structured answer per pane. A fresh notification for
	// the same surface node is not a receipt and cannot authorize a retry.
	posted:      HashMap<u64, source::DeliveryId>,
	snapshot:    Snapshot,
}

impl Queue {
	pub fn take_receipt(&mut self) -> Option<String> {
		self.receipts.pop_front()
	}

	fn result(&self) -> &'static str {
		self.post.as_ref().map_or(NO_RECEIPT, |p| p.result)
	}

	fn check_status(&mut self, app: &Tern, now: u64) -> Effect {
		let Some(post) = self.post.as_mut() else {
			return say(NO_RECEIPT);
		};
		if post.pending.is_some() || matches!(post.result, ACCEPTED | STALE) {
			return say(post.result);
		}
		let Some(client) = app
			.session
			.host(hosts::host_of(post.pane))
			.filter(|h| matches!(h.link.state, HostState::Connected))
			.and_then(|h| h.link.client())
		else {
			return say(NO_RECEIPT);
		};
		let Some(session) =
			client.prompt_request(prompt::Request::Status { key: post.key, ticket: post.ticket })
		else {
			return say(NO_RECEIPT);
		};
		post.pending = Some((session, now));
		post.result = PENDING;
		say(PENDING)
	}

	pub fn current(&self) -> &Snapshot {
		&self.snapshot
	}

	#[cfg(all(test, native))]
	pub fn snapshot(&self) -> Snapshot {
		self.current().clone()
	}

	fn agent(&self, target: &Target) -> Option<&Agent> {
		self.agents.iter().find(|a| &a.target == target)
	}

	fn wait(&self, serial: u64) -> Option<&Wait> {
		self.waiting.iter().find(|w| w.serial == serial)
	}

	fn selected(&self) -> Option<&Wait> {
		if matches!(self.position.mode, Mode::List) {
			self.wait(self.shown.get(self.position.cursor)?.serial)
		} else {
			self.wait(self.position.question?)
		}
	}

	fn note(&mut self, text: String, change: bool) {
		if change {
			self.changes.push_back(text.clone());
			if self.changes.len() > 64 {
				self.changes.pop_front();
			}
		}
		self.history.push_front(text);
		self.history.truncate(64);
	}

	fn ring(&mut self) {
		self.alert_seq += 1;
		self.alert = Some(format!("wait-{}", self.alert_seq));
	}

	/// Run after Session polling, on the same UI thread as Needs::answer.
	pub fn refresh(&mut self, app: &mut Tern, now_ms: u64) {
		app.stage.reclaim_terms(&mut app.session);
		app.needs.model.sync(&app.session, app.ui.now);
		if let Some(post) = &mut self.post
			&& let Some(result) = post.poll(app, now_ms)
		{
			let record = format!("A{} · {result}", self.labels[&post.pane]);
			self.receipts.push_back(record.clone());
			self.note(record, false);
		}
		let mut agents = Vec::new();
		let mut waits = Vec::new();
		let mut completed = None;
		if self.quiet_until.is_some_and(|t| now_ms >= t) {
			self.quiet_until = None;
		}
		let mut previous = std::mem::take(&mut self.waiting);
		for pane in &app.session.panes {
			let item = app
				.needs
				.model
				.item(Key::Waits(pane.id))
				.filter(|i| i.answered.is_none());
			if item.is_none() && !pane.is_agent() {
				continue;
			}
			let Some(target) = Target::of(app, pane) else {
				continue;
			};
			let label = self.labels.len() + 1;
			let label = *self.labels.entry(pane.id).or_insert(label);
			let name = inbox::label(&app.session, pane.id).unwrap_or_else(|| format!("A{label}"));
			let state = AttentionState::of(pane.state());
			if matches!(state, AttentionState::Finished | AttentionState::Failed)
				&& self.agent(&target).is_none_or(|a| a.state != state)
			{
				let event = if state == AttentionState::Finished {
					"результат готов"
				} else {
					"ошибка"
				};
				if self.agent(&target).is_some()
					&& self.quiet_until.is_none()
					&& app.session.settings.agents.notify_turn_finished
				{
					completed = Some((target.clone(), state));
				}
				self.note(format!("A{label} · {name}: {event}"), true);
			}
			agents.push(Agent { target: target.clone(), name: name.clone(), label, state });
			let Some(item) = item else { continue };
			let watch = app.needs.model.question(pane.id);
			if app.needs.model.watch_id(pane.id).is_some() {
				// Do not show a draft until the host has bound this exact
				// observation. A late Bound must not authorize an earlier UI.
				let Some(key) = watch else { continue };
				if self.sent.get(&pane.id).is_some_and(|sent| {
					(sent.run, sent.instance, sent.question) == (key.run, key.instance, key.question)
				}) {
					continue;
				}
				self.sent.remove(&pane.id);
			}
			let version = item.prompt.as_ref().and_then(|p| source::version(pane, p));
			let minutes = (item.waited(app.ui.now) / 60_000.0) as u64;
			let muted = item.later || item.snoozed.is_some();
			let critical = matches!(item.group, Group::SignIns | Group::Approvals);
			if let Some(index) = previous.iter().position(|w| {
				w.target == target
					&& w.title == item.title
					&& w.prompt == item.prompt
					&& w.version == version
					&& w.watch == watch
			}) {
				let mut wait = previous.swap_remove(index);
				wait.critical = critical;
				wait.minutes = minutes;
				wait.muted = muted;
				waits.push(wait);
				continue;
			}
			// Edits invalidate a draft, but not the snooze on the same ask.
			let amended = previous
				.iter()
				.position(|w| {
					w.target == target
						&& version.is_some()
						&& w.version.map(|v| v.birth) == version.map(|v| v.birth)
						&& w.prompt.as_ref().map(|p| &p.action) == item.prompt.as_ref().map(|p| &p.action)
				})
				.map(|i| previous.swap_remove(i));
			let quiet_until = amended.as_ref().and_then(|w| w.quiet_until);
			self.next += 1;
			let choices = item
				.prompt
				.as_ref()
				.filter(|_| version.is_some())
				.map_or_else(Vec::new, |p| source::options(pane, p));
			waits.push(Wait {
				serial: self.next,
				target,
				title: item.title.clone(),
				prompt: item.prompt.clone(),
				version,
				watch,
				choices,
				minutes,
				quiet_until,
				critical,
				muted,
				audible: amended.as_ref().is_some_and(|w| w.audible),
			});
			if amended.is_none() {
				self.note(format!("A{label} · {name}: ждёт ответа"), true);
			}
		}
		// The key describes the whole audible cohort. A pending cue for a
		// removed question must not survive merely because another is open.
		let mut changed = previous.iter().any(|w| w.audible);
		let mut added = None;
		for wait in &mut waits {
			if wait.quiet_until.is_some_and(|t| now_ms >= t) {
				wait.quiet_until = None;
			}
			let audible = !wait.muted
				&& wait.quiet_until.is_none()
				&& (wait.critical || self.quiet_until.is_none());
			changed |= wait.audible != audible;
			if !wait.audible && audible {
				added = Some(wait.serial);
			}
			wait.audible = audible;
		}
		for old in previous {
			if let Some(agent) = self.agent(&old.target) {
				let event = if agents.iter().any(|a| a.target == old.target) {
					"больше не ждёт этот ответ"
				} else {
					"вопрос недоступен"
				};
				self.note(format!("{}: {event}", agent.title()), true);
			}
		}
		self.agents = agents;
		waits.sort_by_key(|w| w.serial);
		self.waiting = waits;
		// Never recycle ordinals silently. After sustained churn, expire
		// the presentation instead of retaining every old row forever.
		if !self.list_stale {
			self.append_rows();
			if self.shown.len() > self.waiting.len() + MAX_HOLES {
				self.shown.clear();
				self.list_stale = true;
			}
		}
		if !self.waiting.iter().any(|w| w.audible) {
			self.alert = None;
		} else if changed || self.alert.is_none() {
			self.ring();
		}
		let settings = &app.session.settings.agents;
		if let Some(wait) = added.filter(|_| settings.notify_needs_attention) {
			self.signal = Some(Signal {
				key:        format!("wait-{}", self.alert_seq),
				wait:       Some(wait),
				completion: None,
				label:      "Ждут ответа",
			});
		} else if let Some((target, state)) = completed {
			self.alert_seq += 1;
			self.signal = Some(Signal {
				key:        format!("turn-{}", self.alert_seq),
				wait:       None,
				completion: Some((target, state)),
				label:      if state == AttentionState::Failed {
					"Ошибка агента"
				} else {
					"Результат готов"
				},
			});
		} else if self.signal.as_ref().is_some_and(|event| {
			event.wait.is_some_and(|id| {
				!settings.notify_needs_attention || !self.wait(id).is_some_and(|w| w.audible)
			}) || event.completion.as_ref().is_some_and(|(target, state)| {
				!settings.notify_turn_finished
					|| self.quiet_until.is_some()
					|| self.agent(target).is_none_or(|a| a.state != *state)
			})
		}) {
			self.signal = None;
		}
		self.publish(app);
	}

	fn valid(&self, app: &Tern, pos: &Position) -> bool {
		if let Some(target) = &pos.target
			&& app
				.session
				.pane(target.pane)
				.and_then(|p| Target::of(app, p))
				.as_ref()
				!= Some(target)
		{
			return false;
		}
		if let Some(id) = pos.question
			&& self
				.wait(id)
				.is_none_or(|w| Some(&w.target) != pos.target.as_ref())
		{
			return false;
		}
		if let Mode::Read { message, .. } = &pos.mode {
			return pos
				.target
				.as_ref()
				.and_then(|t| app.session.pane(t.pane))
				.is_some_and(|pane| source::current(pane, message));
		}
		true
	}

	fn message(&self, app: &Tern, pos: &Position) -> Option<Message> {
		let pane = app.session.pane(pos.target.as_ref()?.pane)?;
		let ask = match pos.question {
			Some(id) => {
				let wait = self.wait(id)?;
				Some((wait.prompt.as_ref()?, wait.choices.as_slice()))
			},
			None => None,
		};
		source::message(pane, ask)
	}

	fn publish(&mut self, app: &Tern) {
		let pos = &self.position;
		let mut out = Snapshot {
			waiting: self.waiting.len(),
			page: 1,
			pages: 1,
			alert: self.alert.clone(),
			signal: self.signal.as_ref().map(|e| e.key.clone()),
			signal_label: self.signal.as_ref().map(|e| e.label),
			revision: self.snapshot.revision,
			sensitive: true,
			..Snapshot::default()
		};
		if pos.question.is_some() && pos.question == self.last_post {
			out.title = "Ответ".into();
			out.lines = lines(self.result(), LINES);
			out.sensitive = false;
		} else if !self.valid(app, pos) {
			out.title = "Недоступно".into();
			out.lines = lines(STALE, LINES);
			out.sensitive = false;
		} else {
			if let Some(target) = &pos.target {
				out.target = self.agent(target).map_or_else(
					|| inbox::label(&app.session, target.pane).unwrap_or_default(),
					Agent::title,
				);
			}
			match &pos.mode {
				Mode::List => {
					out.list = true;
					out.title = format!("Ждут ответа: {}", out.waiting);
					out.sensitive = out.waiting != 0;
					if self.list_stale {
						out.lines = lines("Список устарел. Скажи «обнови список».", LINES);
					} else if out.waiting != 0 {
						out.page = pos.cursor / LINES + 1;
						out.pages = self.shown.len().div_ceil(LINES);
						for (i, row) in self
							.shown
							.iter()
							.enumerate()
							.skip((out.page - 1) * LINES)
							.take(LINES)
						{
							let mark = if pos.cursor == i { "›" } else { " " };
							let line = match self.wait(row.serial) {
								Some(w) => {
									let quiet = if w.audible { "" } else { " · тихо" };
									format!(
										"{mark}A{} {} · {} мин{quiet} · {}",
										row.label, row.name, w.minutes, w.title
									)
								},
								None => format!("{mark}A{} · недоступно", row.label),
							};
							out.lines.push(short(&line));
						}
					}
				},
				Mode::Agent => {
					out.title = "Адресат".into();
					out.lines.push(out.target.clone());
				},
				Mode::Question | Mode::Review { .. } => {
					if let Some(wait) = self.selected() {
						out.title = short(&wait.title);
						out.choices = wait.choices.len();
						out.selected = (pos.cursor < out.choices).then_some(pos.cursor);
						if let Mode::Review { lines, page } = &pos.mode {
							out.review = out.selected.is_some();
							out.pages = lines.len();
							out.page = page + 1;
							out.lines.push("Выбрано · не отправлено".into());
							out.lines.push(lines[*page].clone());
							out.lines.push("Подтвердить?".into());
						} else if wait.choices.is_empty() {
							out.lines.push("Только просмотр".into());
						} else {
							out.page = pos.cursor / LINES + 1;
							out.pages = wait.choices.len().div_ceil(LINES);
							for (i, choice) in wait
								.choices
								.iter()
								.enumerate()
								.skip((out.page - 1) * LINES)
								.take(LINES)
							{
								let mark = if pos.cursor == i { "›" } else { " " };
								out.lines.push(short(&format!(
									"{mark}{} · {}",
									i + 1,
									short(&choice.label)
								)));
							}
						}
					}
				},
				Mode::Read { message, quote } => {
					out.title = if *quote {
						"Цитата"
					} else {
						"Оригинал"
					}
					.into();
					let offsets = &message.starts;
					out.pages = offsets.len().div_ceil(LINES);
					out.page = offsets
						.partition_point(|&x| x <= pos.cursor)
						.saturating_sub(1)
						/ LINES
						+ 1;
					let start = if *quote {
						offsets.partition_point(|&x| x < pos.cursor)
					} else {
						(out.page - 1) * LINES
					};
					out.lines =
						page_lines(&message.text, &offsets[start..], if *quote { 2 } else { LINES });
				},
				Mode::Report { title, lines } => {
					out.title = (*title).into();
					out.pages = lines.len().div_ceil(LINES).max(1);
					out.page = pos.cursor + 1;
					out.lines
						.extend(lines.iter().skip(pos.cursor * LINES).take(LINES).cloned());
				},
			}
		}
		if self.snapshot != out {
			out.revision += 1;
			self.snapshot = out;
		}
	}

	fn go(&mut self, next: Position) {
		let mut previous = std::mem::replace(&mut self.position, next);
		// Back must not re-arm a confirmation after navigating elsewhere.
		if matches!(previous.mode, Mode::Review { .. }) {
			previous.mode = Mode::Question;
		}
		self.back.push_front(previous);
		self.back.truncate(16);
	}

	fn append_rows(&mut self) {
		let last = self.shown.last().map_or(0, |row| row.serial);
		for wait in self.waiting.iter().filter(|w| w.serial > last) {
			if let Some(agent) = self.agent(&wait.target) {
				self.shown.push(Row {
					serial: wait.serial,
					label:  agent.label,
					name:   agent.name.clone(),
				});
			}
		}
	}

	fn list(&mut self) {
		self.shown.clear();
		self.list_stale = false;
		self.append_rows();
		self.back.clear();
		self.position = Position::default();
	}

	fn deliver(&mut self, app: &mut Tern, id: u64, index: usize, now: u64) -> Effect {
		if self.post.as_ref().is_some_and(|p| p.pending.is_some()) {
			return say(PENDING);
		}
		let Some(wait) = self.wait(id) else {
			return say(STALE);
		};
		let (Some(choice), Some(prompt), Some(version)) =
			(wait.choices.get(index), &wait.prompt, wait.version)
		else {
			return say("Нет связанного варианта ответа.");
		};
		let pane_id = wait.target.pane;
		let key = Key::Waits(pane_id);
		let Some(identity) = app
			.session
			.pane(pane_id)
			.and_then(|p| source::delivery_id(p, prompt))
		else {
			return say(STALE);
		};
		if wait.watch.is_none() && self.posted.get(&pane_id) == Some(&identity) {
			return say(NO_RECEIPT);
		}
		let current = app.session.pane(pane_id).is_some_and(|pane| {
			Target::of(app, pane).as_ref() == Some(&wait.target)
				&& source::version(pane, prompt) == Some(version)
				&& source::enabled(pane, prompt, choice.answer)
		}) && app
			.needs
			.model
			.item(key)
			.is_some_and(|item| item.answered.is_none() && item.prompt.as_ref() == Some(prompt));
		if !current || self.last_post == Some(id) || app.needs.model.question(pane_id) != wait.watch {
			return say(STALE);
		}
		let target = wait.target.clone();
		let record = format!("A{} · {} · {}", self.labels[&pane_id], index + 1, short(&choice.label));
		if let Some((key, session)) = app.needs.model.submit(&app.session, pane_id, choice.answer) {
			self.sent.insert(pane_id, key);
			self.post = Some(Post {
				pane: pane_id,
				key,
				ticket: session.prompt_ticket(),
				pending: Some((session, now)),
				result: PENDING,
			});
		} else if hosts::host_of(pane_id) == hosts::LOCAL && !app.session.attached() {
			// Standalone terminals have no daemon. Only typed surface events,
			// never a shell reply and never a claim of host acceptance.
			if !app
				.needs
				.model
				.answer(&mut app.session, key, choice.answer, app.ui.now)
			{
				return say(STALE);
			}
			self.posted.insert(pane_id, identity);
			self.post = None;
		} else {
			return say("Нет привязки к вопросу на ПК. Ответ не отправлен.");
		}
		self.last_post = Some(id);
		self.note(format!("{record} · {}", self.result()), false);
		self.back.clear();
		self.position = Position {
			target:   Some(target),
			question: Some(id),
			mode:     Mode::Question,
			cursor:   index,
		};
		say(self.result())
	}
}

fn say(text: &str) -> Effect {
	Effect::Say(text.to_owned())
}

fn short(text: &str) -> String {
	let mut chars = text.chars();
	let mut result: String = chars.by_ref().take(WIDTH).collect();
	if chars.next().is_some() {
		result.pop();
		result.push('…');
	}
	result
}

/// Byte starts at UTF-8 boundaries; pages never depend on the lens scroll
/// state.
fn offsets(text: &str) -> Vec<usize> {
	let mut offsets = vec![0];
	let mut width = 0;
	for (at, ch) in text.char_indices() {
		width += 1;
		let next = at + ch.len_utf8();
		if (ch == '\n' || width == WIDTH && !text[next..].starts_with('\n')) && next < text.len() {
			offsets.push(next);
			width = 0;
		}
	}
	offsets
}

fn lines(text: &str, count: usize) -> Vec<String> {
	page_lines(text, &offsets(text), count)
}

fn page_lines(text: &str, starts: &[usize], count: usize) -> Vec<String> {
	starts
		.iter()
		.take(count)
		.enumerate()
		.map(|(i, &start)| {
			text[start..starts.get(i + 1).copied().unwrap_or(text.len())]
				.trim_end_matches('\n')
				.to_owned()
		})
		.collect()
}
