//! Call-local view of Needs. Ordinals name entries in the presented list;
//! neither a new notification nor desktop focus can retarget an answer.

mod source;
#[cfg(all(test, native))]
pub(super) mod tests;
mod voice;

use std::{
	collections::{HashMap, VecDeque},
	sync::Arc,
};

use source::{OptionRow, Target, Version};

use super::{Tern, carly, inbox};
use crate::{
	attention::Prompt,
	daemon::{
		client::OmpSession,
		omp::prompt::{self, Reply},
	},
	needs::Key,
	session::hosts::{self, HostState},
};

const LINES: usize = 4;
const WIDTH: usize = 36;
const MAX_HOLES: usize = 64;
const STALE: &str = "Вопрос уже закрыт или изменился. Обнови список.";
const ACCEPTED: &str = "ПК принял ответ.";
const PENDING: &str = "Жду квитанцию от ПК.";
const OPEN: &str = "Вопрос ещё открыт. Повторно не отправляю.";
const NO_RECEIPT: &str = "Нет квитанции от ПК. Статус неизвестен. Повторно не отправляю.";
const DESKTOP_ONLY: &str = "Открой на ПК";
const DESKTOP_ONLY_SAY: &str = "Только на ПК. Открой CarlyView на компьютере.";

/// `page` is one-based. `alert` is an opaque, content-free deduplication key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
	pub waiting:   usize,
	pub list:      bool,
	/// True only while a live, bound choice awaits confirmation.
	pub review:    bool,
	pub target:    String,
	pub title:     String,
	pub lines:     Vec<String>,
	pub page:      usize,
	pub pages:     usize,
	pub choices:   usize,
	/// Zero-based highlighted option, never a confirmation.
	pub selected:  Option<usize>,
	/// Identities for the visible slice, never inferred from abbreviated labels.
	pub rows:      Vec<u64>,
	pub question:  Option<u64>,
	pub revision:  u64,
	pub alert:     Option<String>,
	pub sensitive: bool,
}

impl Snapshot {
	pub fn row(&self, local: usize) -> Option<(usize, String)> {
		if self.review { return None; }
		let absolute = self.page.checked_sub(1)?.checked_mul(LINES)?.checked_add(local)?;
		let id = *self.rows.get(local)?;
		let target = if self.list {
			format!("question:{id}")
		} else {
			format!("option:{}:{id}", self.question?)
		};
		Some((absolute, target))
	}
}

#[derive(Debug, PartialEq, Eq)]
pub enum Effect {
	Say(String),
	#[allow(dead_code)]
	Ask { text: String, context: String, pane: Option<u64> },
	None,
}

#[derive(Clone, PartialEq, Eq)]
struct Agent {
	target: Target,
	name:   String,
	label:  usize,
}

impl Agent {
	fn title(&self) -> String {
		format!("A{} · {}", self.label, self.name)
	}
}

struct Wait {
	serial:  u64,
	target:  Target,
	title:   String,
	prompt:  Option<Prompt>,
	version: Option<Version>,
	watch:   Option<prompt::Key>,
	choices: Vec<OptionRow>,
	minutes: u64,
	muted:   bool,
	audible: bool,
}

/// A daemon Carly [`tern_carly::coordinator::Proposal`] projected into the Even
/// G2 queue. Safe routine proposals expose 1-tap actions; irreversible or
/// control-plane proposals show `Открой на ПК` only (zero blind 1-tap!).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProposalWait {
	serial:       u64,
	id:           String,
	rev:          u64,
	title:        String,
	summary:      String,
	/// `(action_id, label)` choices allowed for 1-tap execution from glasses.
	safe_options: Vec<(String, String)>,
	/// `true` when the proposal has a `ShaLock`, any destructive option, or any
	/// option marked `!safe_for_g2_one_tap` (or no options at all).
	desktop_only: bool,
}

/// Strict fail-closed G2 1-tap safety predicate: returns `true` ONLY for safe
/// routine proposals (`sha_lock.is_none()`, non-empty options, and every option
/// is a recognized [`tern_carly::coordinator::CanonicalAction`] explicitly safe
/// for G2 1-tap and non-destructive).
pub(super) fn proposal_allows_g2_one_tap(proposal: &tern_carly::coordinator::Proposal) -> bool {
	proposal.sha_lock.is_none()
		&& !proposal.options.is_empty()
		&& proposal.options.iter().all(|opt| {
			opt.safe_for_g2_one_tap
				&& !opt.is_destructive
				&& tern_carly::coordinator::CanonicalAction::parse(&opt.id)
					.is_some_and(|a| a.safe_for_g2_one_tap() && !a.is_destructive())
		})
}

/// Retain the original addressee even after a row goes stale. A later wait
/// from the same pane must never be selected by that old ordinal or name.
#[derive(Clone)]
struct Row {
	serial:   u64,
	label:    usize,
	name:     String,
	proposal: bool,
}

#[derive(Clone, Default)]
enum Mode {
	#[default]
	List,
	Question,
	Review {
		lines: Arc<Vec<String>>,
		page:  usize,
	},
}

#[derive(Clone, Default)]
struct Position {
	mode:     Mode,
	target:   Option<Target>,
	question: Option<u64>,
	// List/choice index or byte offset in a versioned message.
	cursor:   usize,
}

/// A one-shot answer or an explicit read-only lookup. Dropping the
/// session on expiry also drops all late replies to that ticket.
struct Post {
	command: Option<String>,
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

#[derive(Default)]
pub struct Queue {
	labels:     HashMap<u64, usize>,
	agents:     Vec<Agent>,
	waiting:    Vec<Wait>,
	proposals:  Vec<ProposalWait>,
	shown:      Vec<Row>,
	list_stale: bool,
	next:       u64,
	position:   Position,
	back:       VecDeque<Position>,
	alert:      Option<String>,
	alert_seq:  u64,
	last_post:  Option<u64>,
	post:       Option<Post>,
	last_proposal_result: Option<&'static str>,
	receipts:   VecDeque<String>,
	command_results: VecDeque<(String, Option<bool>)>,
	// A reconnect gives the same ask a fresh watch, not a fresh right
	// to answer. Only a different server question can clear this latch.
	sent:       HashMap<u64, prompt::Key>,
	// One in-flight structured answer per pane. A fresh notification for
	// the same surface node is not a receipt and cannot authorize a retry.
	posted:     HashMap<u64, source::DeliveryId>,
	snapshot:   Snapshot,
}

impl Queue {
	pub fn take_receipt(&mut self) -> Option<String> {
		self.receipts.pop_front()
	}

	#[cfg(any(test, target_os = "android"))]
	pub fn take_command_result(&mut self) -> Option<(String, Option<bool>)> {
		self.command_results.pop_front()
	}

	pub fn has_pending_post(&self) -> bool {
		self.post.as_ref().is_some_and(|p| p.pending.is_some())
	}

	fn result(&self) -> &'static str {
		if let Some(res) = self.last_proposal_result {
			return res;
		}
		self.post.as_ref().map_or(NO_RECEIPT, |p| p.result)
	}

	fn poll_status(&mut self, app: &Tern, now: u64) -> Effect {
		if self.last_post.is_none() {
			return say("В этом разговоре ещё нет ответа.");
		}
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

	fn proposal(&self, serial: u64) -> Option<&ProposalWait> {
		self.proposals.iter().find(|p| p.serial == serial)
	}

	fn selected(&self) -> Option<&Wait> {
		if matches!(self.position.mode, Mode::List) {
			self.wait(self.shown.get(self.position.cursor)?.serial)
		} else {
			self.wait(self.position.question?)
		}
	}

	fn selected_proposal(&self) -> Option<&ProposalWait> {
		if matches!(self.position.mode, Mode::List) {
			self.proposal(self.shown.get(self.position.cursor)?.serial)
		} else {
			self.proposal(self.position.question?)
		}
	}

	fn selected_serial(&self) -> Option<u64> {
		if matches!(self.position.mode, Mode::List) {
			Some(self.shown.get(self.position.cursor)?.serial)
		} else {
			self.position.question
		}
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
			if let Some(id) = post.command.take() {
				let outcome = match result {
					ACCEPTED => Some(true),
					STALE => Some(false),
					_ => None,
				};
				self.command_results.push_back((id, outcome));
			}
			let record = format!("A{} · {result}", self.labels[&post.pane]);
			self.receipts.push_back(record);
		}
		let mut agents = Vec::new();
		let mut waits = Vec::new();
		let mut previous = std::mem::take(&mut self.waiting);
		for pane in &app.session.panes {
			if super::notices::is_peer_agent_pane(pane) {
				continue;
			}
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
			agents.push(Agent { target: target.clone(), name: name.clone(), label });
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
			if let Some(index) = previous.iter().position(|w| {
				w.target == target
					&& w.title == item.title
					&& w.prompt == item.prompt
					&& w.version == version
					&& w.watch == watch
			}) {
				let mut wait = previous.swap_remove(index);
				wait.minutes = minutes;
				wait.muted = muted;
				waits.push(wait);
				continue;
			}
			// Edits invalidate a draft.
			let amended = previous
				.iter()
				.position(|w| {
					w.target == target
						&& version.is_some()
						&& w.version.map(|v| v.birth) == version.map(|v| v.birth)
						&& w.prompt.as_ref().map(|p| &p.action) == item.prompt.as_ref().map(|p| &p.action)
				})
				.map(|i| previous.swap_remove(i));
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
				muted,
				audible: amended.as_ref().is_some_and(|w| w.audible),
			});
		}
		// The key describes the whole audible cohort. A pending cue for a
		// removed question must not survive merely because another is open.
		let mut changed = previous.iter().any(|w| w.audible);
		for wait in &mut waits {
			let audible = !wait.muted;
			changed |= wait.audible != audible;
			wait.audible = audible;
		}
		self.agents = agents;
		waits.sort_by_key(|w| w.serial);
		self.waiting = waits;

		// Project daemon Carly Proposals into the G2 queue alongside agent waits.
		let mut prev_proposals = std::mem::take(&mut self.proposals);
		let mut next_proposals = Vec::new();
		for prop in carly::hub::pending_proposals(app) {
			if prop.status != tern_carly::coordinator::ProposalStatus::Pending {
				continue;
			}
			let one_tap = proposal_allows_g2_one_tap(prop);
			let safe_options = if one_tap {
				prop
					.options
					.iter()
					.map(|o| (o.id.clone(), o.label.clone()))
					.collect()
			} else {
				Vec::new()
			};
			let summary = if !prop.what_happened.trim().is_empty() {
				prop.what_happened.trim().to_owned()
			} else {
				prop.summary.trim().to_owned()
			};
			if let Some(idx) = prev_proposals.iter().position(|p| {
				p.id == prop.id
					&& p.rev == prop.rev
					&& p.title == prop.title
					&& p.desktop_only == !one_tap
					&& p.safe_options == safe_options
			}) {
				next_proposals.push(prev_proposals.swap_remove(idx));
			} else {
				self.next += 1;
				changed = true;
				next_proposals.push(ProposalWait {
					serial: self.next,
					id: prop.id.clone(),
					rev: prop.rev,
					title: prop.title.clone(),
					summary,
					safe_options,
					desktop_only: !one_tap,
				});
			}
		}
		if !prev_proposals.is_empty() {
			changed = true;
		}
		next_proposals.sort_by_key(|p| p.serial);
		self.proposals = next_proposals;

		let active_total = self.waiting.len() + self.proposals.len();
		// Never recycle ordinals silently. After sustained churn, expire
		// the presentation instead of retaining every old row forever.
		if !self.list_stale {
			self.append_rows();
			if self.shown.len() > active_total + MAX_HOLES {
				self.shown.clear();
				self.list_stale = true;
			}
		}
		let any_audible = self.waiting.iter().any(|w| w.audible) || !self.proposals.is_empty();
		if !any_audible {
			self.alert = None;
		} else if changed || self.alert.is_none() {
			self.ring();
		}
		self.publish(app);
	}

	fn valid(&self, app: &Tern, pos: &Position) -> bool {
		if let Some(id) = pos.question
			&& pos.target.is_none()
		{
			return self.proposal(id).is_some();
		}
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
		true
	}

	fn publish(&mut self, app: &Tern) {
		let pos = &self.position;
		let mut out = Snapshot {
			waiting: self.waiting.len() + self.proposals.len(),
			page: 1,
			pages: 1,
			alert: self.alert.clone(),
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
			} else if self.selected_proposal().is_some() {
				out.target = String::from("Carly");
			}
			match &pos.mode {
				Mode::List => {
					out.list = true;
					out.title = format!("Ждут ответа: {}", out.waiting);
					out.sensitive = out.waiting != 0;
					if self.list_stale {
						out.lines = lines("Список устарел. Обнови список.", LINES);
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
							let line = if row.proposal {
								match self.proposal(row.serial) {
									Some(p) if p.desktop_only => {
										format!("{mark}C · {} · ПК", p.title)
									},
									Some(p) => format!("{mark}C · {}", p.title),
									None => format!("{mark}C · недоступно"),
								}
							} else {
								match self.wait(row.serial) {
									Some(w) => {
										let quiet = if w.audible { "" } else { " · тихо" };
										format!(
											"{mark}A{} {} · {} мин{quiet} · {}",
											row.label, row.name, w.minutes, w.title
										)
									},
									None => format!("{mark}A{} · недоступно", row.label),
								}
							};
							out.rows.push(row.serial);
							out.lines.push(short(&line));
						}
					}
				},
				Mode::Question | Mode::Review { .. } => {
					if let Some(wait) = self.selected() {
						out.question = Some(wait.serial);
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
								out.rows.push(i as u64);
								out.lines.push(short(&format!(
									"{mark}{} · {}",
									i + 1,
									short(&choice.label)
								)));
							}
						}
					} else if let Some(prop) = self.selected_proposal() {
						out.question = Some(prop.serial);
						out.title = short(&prop.title);
						if prop.desktop_only {
							// Irreversible / control-plane proposal: strictly Open on desktop only!
							out.choices = 0;
							out.selected = None;
							out.review = false;
							out.lines.push(String::from(DESKTOP_ONLY));
							if !prop.summary.is_empty() {
								out.lines.extend(lines(&prop.summary, LINES.saturating_sub(1)));
							}
						} else {
							out.choices = prop.safe_options.len();
							out.selected = (pos.cursor < out.choices).then_some(pos.cursor);
							if let Mode::Review { lines, page } = &pos.mode {
								out.review = out.selected.is_some();
								out.pages = lines.len();
								out.page = page + 1;
								out.lines.push("Выбрано · не отправлено".into());
								out.lines.push(lines[*page].clone());
								out.lines.push("Подтвердить?".into());
							} else {
								out.page = pos.cursor / LINES + 1;
								out.pages = prop.safe_options.len().div_ceil(LINES).max(1);
								for (i, (_, label)) in prop
									.safe_options
									.iter()
									.enumerate()
									.skip((out.page - 1) * LINES)
									.take(LINES)
								{
									let mark = if pos.cursor == i { "›" } else { " " };
									out.rows.push(i as u64);
									out.lines.push(short(&format!(
										"{mark}{} · {}",
										i + 1,
										short(label)
									)));
								}
							}
						}
					}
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
		let mut additions: Vec<Row> = Vec::new();
		for wait in self.waiting.iter().filter(|w| w.serial > last) {
			if let Some(agent) = self.agent(&wait.target) {
				additions.push(Row {
					serial:   wait.serial,
					label:    agent.label,
					name:     agent.name.clone(),
					proposal: false,
				});
			}
		}
		for prop in self.proposals.iter().filter(|p| p.serial > last) {
			additions.push(Row {
				serial:   prop.serial,
				label:    0,
				name:     String::from("Carly"),
				proposal: true,
			});
		}
		additions.sort_by_key(|r| r.serial);
		self.shown.extend(additions);
	}

	fn reset_list(&mut self) {
		self.shown.clear();
		self.list_stale = false;
		self.append_rows();
		self.back.clear();
		self.position = Position::default();
	}

	fn deliver(&mut self, app: &mut Tern, id: u64, index: usize, now: u64, command: Option<&str>) -> Effect {
		if self.post.as_ref().is_some_and(|p| p.pending.is_some()) {
			return say(PENDING);
		}
		if let Some(prop) = self.proposal(id).cloned() {
			if prop.desktop_only {
				return say(DESKTOP_ONLY_SAY);
			}
			let Some((action_id, _)) = prop.safe_options.get(index) else {
				return say("Нет связанного варианта ответа.");
			};
			if self.last_post == Some(id) {
				return say(STALE);
			}
			match carly::hub::decide_proposal(app, &prop.id, prop.rev, action_id, "g2") {
				Ok(()) => {
					self.last_post = Some(id);
					self.last_proposal_result = Some(ACCEPTED);
					if let Some(cmd) = command {
						self.command_results.push_back((cmd.to_owned(), Some(true)));
					}
					self.receipts.push_back(format!("Carly · {ACCEPTED}"));
					self.back.clear();
					self.position = Position {
						target:   None,
						question: Some(id),
						mode:     Mode::Question,
						cursor:   index,
					};
					return say(ACCEPTED);
				},
				Err(_) => {
					if let Some(cmd) = command {
						self.command_results.push_back((cmd.to_owned(), Some(false)));
					}
					return say(NO_RECEIPT);
				},
			}
		}
		self.last_proposal_result = None;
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
		if let Some((key, session)) = app.needs.model.submit(&app.session, pane_id, choice.answer) {
			self.sent.insert(pane_id, key);
			self.post = Some(Post {
				command: command.map(str::to_owned),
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

#[cfg(all(test, native))]
mod peer_exclusion_tests {
	use stencil_term::{Inbox, Screen, Terminal};

	use super::*;
	use crate::{session::Session, settings::Settings};

	struct NoopLink;
	impl stencil_term::Link for NoopLink {
		fn write(&mut self, _: &[u8]) {}
		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}
		fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}
		fn exit_status(&mut self) -> Option<i32> {
			None
		}
		fn clear(&mut self) {}
	}

	#[test]
	fn queue_excludes_peer_agent_panes_but_keeps_manual_session_id_owner_panes() {
		let mut session = Session::new(Settings::default(), std::env::temp_dir(), true);
		session.set_wake(stencil_thread::Wake::Noop);
		let waiting = b"\x1b]7501;state=blocked:kind=question:app=omp:msg=V2hpY2ggb25lPw==\x07";

		// Pane 1: explicit peer agent (TERN_PEER_SESSION=1) -> MUST be excluded from g2_queue!
		let peer_pane = session.focus_id().unwrap();
		let peer_feed = Inbox::new();
		{
			let screen =
				Screen::with_config(80, 24, stencil_term::Config { surfaces: true, ..Default::default() });
			let block = session.pane_mut(peer_pane).unwrap();
			block.agent.command = Some("TERN_PEER_SESSION=1 omp --session-id=peer-abc".into());
			block.term = Some(Terminal::remote(screen, NoopLink, &peer_feed));
		}

		// Pane 2: manual owner session using --session-id -> MUST stay in g2_queue!
		session.new_tab();
		let owner_pane = session.focus_id().unwrap();
		let owner_feed = Inbox::new();
		{
			let screen =
				Screen::with_config(80, 24, stencil_term::Config { surfaces: true, ..Default::default() });
			let block = session.pane_mut(owner_pane).unwrap();
			block.agent.command = Some("omp --session-id=manual-owner-123".into());
			block.term = Some(Terminal::remote(screen, NoopLink, &owner_feed));
		}

		let mut app = Tern::new(session);
		app.stage.reclaim_terms(&mut app.session);
		peer_feed.push(waiting);
		owner_feed.push(waiting);
		app.session.poll();

		let mut queue = Queue::default();
		queue.refresh(&mut app, 1_000);
		let snap = queue.current();
		assert_eq!(snap.waiting, 1, "only owner pane waits; peer pane excluded: {:?}", snap.lines);
		assert!(snap.lines.iter().any(|l| l.contains("Which one?")));
	}

	#[test]
	fn proposals_allow_one_tap_only_for_safe_routine_and_force_open_on_desktop_for_irreversible() {
		use tern_carly::{
			coordinator::{
				ExecutionTarget, HostId, KillSwitch, Proposal, ProposalOption, ProposalSeverity,
				ProposalStatus, ShaLock, SwarmSnapshot,
			},
			policy::QuotaSaverState,
		};

		let now: jiff::Timestamp = "2027-01-04T12:00:00Z".parse().unwrap();
		let safe_prop = Proposal {
			id:               String::from("prop-safe"),
			task_id:          None,
			rev:              1,
			host_id:          HostId::local(),
			execution_target: ExecutionTarget::LocalDaemon,
			optional_pane:    None,
			severity:         ProposalSeverity::ActionNeeded,
			title:            String::from("Обновить локальный профиль"),
			summary:          String::from("Безопасный рефреш"),
			why:              String::from("Вышло обновление"),
			what_happened:    String::from("Всё чисто"),
			options:          vec![
				ProposalOption {
					id:                  String::from("open_reflection"),
					label:               String::from("Открыть разбор"),
					safe_for_g2_one_tap: true,
					is_destructive:      false,
				},
				ProposalOption {
					id:                  String::from("defer"),
					label:               String::from("Отложить"),
					safe_for_g2_one_tap: true,
					is_destructive:      false,
				},
			],
			sha_lock:         None,
			status:           ProposalStatus::Pending,
			decision:         None,
			created_at:       now,
			expires_at:       None,
			voice_briefing:   None,
		};
		let control_plane_prop = Proposal {
			id:               String::from("prop-cp"),
			task_id:          None,
			rev:              3,
			host_id:          HostId::local(),
			execution_target: ExecutionTarget::LocalDaemon,
			optional_pane:    None,
			severity:         ProposalSeverity::Urgent,
			title:            String::from("Правка ~/.config/worktrunk"),
			summary:          String::from("Затронут control-plane"),
			why:              String::from("Изменён конфиг"),
			what_happened:    String::from("Нужно ручное подтверждение"),
			options:          vec![
				ProposalOption {
					id:                  String::from("apply"),
					label:               String::from("Применить"),
					safe_for_g2_one_tap: false,
					is_destructive:      false,
				},
				ProposalOption {
					id:                  String::from("later"),
					label:               String::from("Позже"),
					safe_for_g2_one_tap: true,
					is_destructive:      false,
				},
			],
			sha_lock:         Some(ShaLock {
				actor:         String::from("owner"),
				repo_identity: String::from("/repo/.git"),
				source_sha:    String::from("aaa"),
				target_sha:    String::from("bbb"),
				action:        String::from("apply"),
				policy_rev:    1,
				expires_at:    now,
			}),
			status:           ProposalStatus::Pending,
			decision:         None,
			created_at:       now,
			expires_at:       None,
			voice_briefing:   None,
		};

		assert!(proposal_allows_g2_one_tap(&safe_prop));
		assert!(!proposal_allows_g2_one_tap(&control_plane_prop));

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		carly::hub::set_snapshot_for_tests(&mut app, SwarmSnapshot {
			host_id:                 HostId::local(),
			kill_switch:             KillSwitch::default(),
			quota:                   QuotaSaverState::unknown("test", true),
			daily_helium_turns_used: 0,
			daily_helium_turn_limit: 60,
			pending_proposals:       vec![safe_prop, control_plane_prop],
			active_monitors:         1,
			enabled_monitors:        1,
			active_workers:          0,
			active_tasks:            0,
			monitors:                Vec::new(),
			tasks:                   Vec::new(),
			active_runs:             Vec::new(),
			today_audit:             Vec::new(),
			recent_audit:            Vec::new(),
		});

		let mut queue = Queue::default();
		queue.refresh(&mut app, 1_000);
		assert_eq!(queue.current().waiting, 2);

		// Safe routine proposal opens with 2 selectable options and enters review.
		queue.open_index(&mut app, 0, 1_100);
		assert_eq!(queue.current().choices, 2);
		assert!(!queue.current().lines.iter().any(|l| l.contains(DESKTOP_ONLY)));
		queue.select_option(&mut app, 0, 1_200);
		assert!(queue.current().review);

		// Return to list and open control-plane proposal -> strictly Open on desktop only!
		queue.list(&mut app, 1_300);
		queue.open_index(&mut app, 1, 1_400);
		assert_eq!(queue.current().choices, 0);
		assert!(!queue.current().review);
		assert!(queue.current().lines.iter().any(|l| l.contains(DESKTOP_ONLY)));
		let eff = queue.select_option(&mut app, 0, 1_500);
		assert_eq!(eff, Effect::Say(DESKTOP_ONLY_SAY.to_owned()));
		assert!(!queue.current().review);
	}
}
