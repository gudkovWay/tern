//! The daemon's prompt engine ([`crate::session::prompt`]): it computes
//! the bars of the panes whose shells started with a native prompt, next to
//! their pseudoterminals (on a remote host, that host's files and
//! programs), and hands the values to each pane's authoritative screen and
//! to every window's mirror of it ([`Reply::PromptValues`]) — never as
//! bytes in the program's output. It also keeps each such pane's control
//! file, so its shell follows the config shown — a committed one or a
//! window's preview ([`Request::PromptPreview`](super::Request)) — from its
//! next prompt on.

use std::{path::PathBuf, sync::Arc};

use stencil_term::{PromptConfig, ShellState};

use super::{Daemon, Note, Reply};

/// Structured agent questions are unrelated to the native shell prompt.
/// Execute both the comparison and the handoff in the daemon loop.
#[cfg(hosts)]
mod questions {
	use std::time::Instant;

	use super::super::{Daemon, Pane, send_omp, wire};
	use crate::{
		attention::{self, Answer, AttentionState, PromptAction},
		daemon::omp::{
			OmpReply,
			prompt::{Key, Reply, Request, TIMEOUT_MS},
		},
	};

	impl Pane {
		fn asking(&self) -> bool {
			self.open
				&& self.exited.is_none()
				&& self.sleep.is_awake()
				&& self.shadow.is_none()
				&& !self.attention.spent
				&& self.attention.state() == AttentionState::Waiting
				&& self.attention.current_target(self.term.screen())
		}

		fn current_question(&self, key: Key) -> bool {
			self.instance == key.instance && self.attention.question() == key.question && self.asking()
		}

		/// The input is always derived from the authoritative screen, never
		/// from client-provided event JSON or text.
		pub(in crate::daemon::server) fn answer_question(
			&mut self,
			question: u64,
			answer: Answer,
		) -> bool {
			if !self.asking() || self.attention.question() != question {
				return false;
			}
			let screen = self.term.screen();
			if attention::prompt(screen, self.attention.message()).as_ref() != self.attention.prompt()
			{
				return false;
			}
			let Some(prompt) = attention::prompt_all(screen, "") else {
				return false;
			};
			let Some(events) = prompt.checked_events(screen, answer) else {
				return false;
			};
			self.attention.answered();
			self.attention.spent = true;
			self.last_input_at = Instant::now();
			self.term.respond(|screen| {
				for event in events {
					screen.surface_event(&event);
				}
			});
			true
		}
	}

	impl Daemon {
		/// Direct desktop widgets use the regular TSP input path, not a
		/// Needs card. Only a completed submit on this exact ask counts;
		/// cursor, select/change, render and arbitrary PTY input do not.
		pub(in crate::daemon::server) fn duplicate_submit(
			&mut self,
			from: u64,
			pane: u64,
			bytes: &[u8],
		) -> bool {
			let Some(body) = bytes
				.strip_prefix(b"\x1b_tsp;e;")
				.and_then(|b| b.strip_suffix(b"\x1b\\"))
			else {
				return false;
			};
			let Some(p) = self.panes.get_mut(&pane) else {
				return false;
			};
			let Some(ask) = p.attention.prompt() else {
				return false;
			};
			let Ok(event) = serde_json::from_slice::<serde_json::Value>(body) else {
				return false;
			};
			let (Some("action"), Some(sf), Some(id), Some(act)) = (
				event["ev"].as_str(),
				event["sf"].as_str(),
				event["id"].as_str(),
				event["act"].as_str(),
			) else {
				return false;
			};
			let clicked = |button: &Option<String>| act == "click" && button.as_deref() == Some(id);
			let final_event = match &ask.action {
				PromptAction::DisplayOnly => false,
				PromptAction::ToolApproval { surface, node, .. } => {
					sf == surface && id == node && matches!(act, "allow" | "deny")
				},
				PromptAction::PermissionOverlay { surface, option_ids, .. } => {
					sf == surface && act == "click" && option_ids.iter().any(|i| i == id)
				},
				PromptAction::AskOverlay { surface, submit_btn_id, cancel_btn_id, docked, .. } => {
					let (submit, cancel) = if *docked { ("submit", "cancel") } else { ("click", "click") };
					sf == surface
						&& (act == submit && id == submit_btn_id
							|| act == cancel && cancel_btn_id.as_deref() == Some(id))
				},
				PromptAction::PlanReview { surface, approve_btn_id, deny_btn_id } => {
					sf == surface && (clicked(approve_btn_id) || clicked(deny_btn_id))
				},
				PromptAction::Questions { surface, node_id, item_id, is_last, .. } => {
					sf == surface
						&& id == node_id
						&& if *is_last {
							act == "submit"
						} else {
							act == "next" && event["item"].as_str() == Some(item_id.as_str())
						}
				},
			};
			if !final_event {
				return false;
			}
			if !p.asking()
				|| !self
					.clients
					.get(&from)
					.is_some_and(|c| c.conn.kind.is_window() && !c.key.closed && c.key.sees(&p.window))
			{
				return true;
			}
			p.attention.spent = true;
			self.spend_question(pane);
			false
		}

		pub(in crate::daemon::server) fn question_request(
			&mut self,
			from: u64,
			id: u64,
			request: Request,
		) {
			let Some(client) = self.clients.get_mut(&from) else {
				return;
			};
			if !client.conn.ready
				|| !client.conn.kind.is_window()
				|| client.key.closed
				|| client.conn.version < wire::LENS_LEVEL
			{
				return;
			}
			let pane = match &request {
				Request::Watch { pane, .. } => *pane,
				Request::Answer { key, .. } | Request::Status { key, .. } => key.pane,
			};
			let tx = client.conn.tx.clone();
			let Some(p) = self
				.panes
				.get_mut(&pane)
				.filter(|p| client.key.sees(&p.window))
			else {
				send_omp(&tx, id, &OmpReply::Prompt(Reply::Unknown));
				return;
			};
			let watches = &mut client.sessions.questions;
			let result = match request {
				Request::Watch { surface, frame, prompt, .. } => {
					let screen = p.term.screen();
					if watches.len() >= 256 || watches.contains_key(&id) {
						Reply::Unknown
					} else if p.asking()
						&& screen
							.surfaces()
							.live()
							.is_some_and(|s| s.key().get() == surface && s.seq() == frame)
						&& attention::prompt_all(screen, "").as_ref() == Some(prompt.as_ref())
					{
						let key = Key {
							run: self.epoch,
							pane,
							instance: p.instance,
							question: p.attention.question(),
							conn: from,
							watch: id,
						};
						watches.insert(id, (key, Instant::now()));
						Reply::Bound(key)
					} else {
						Reply::Closed
					}
				},
				Request::Answer { key, age_ms, answer } => {
					if key.run != self.epoch
						|| key.conn != from
						|| watches.contains_key(&id)
						|| key.watch == id
					{
						Reply::Unknown
					} else if !p.current_question(key) {
						Reply::Closed
					} else if !watches.get(&key.watch).is_some_and(|(bound, started)| {
						let elapsed = started.elapsed().as_millis();
						let age = u128::from(age_ms);
						*bound == key && age <= elapsed + 100 && elapsed < age + u128::from(TIMEOUT_MS)
					}) {
						Reply::Unknown
					} else if p.answer_question(key.question, answer) {
						p.attention.receipt = Some((key, id));
						self.spend_question(pane);
						Reply::Accepted
					} else {
						Reply::Closed
					}
				},
				Request::Status { key, ticket } => {
					if key.run != self.epoch {
						Reply::Unknown
					} else if p.attention.receipt == Some((key, ticket)) {
						Reply::Accepted
					} else if p.current_question(key) {
						Reply::Open
					} else {
						Reply::Closed
					}
				},
			};
			send_omp(&tx, id, &OmpReply::Prompt(result));
		}

		/// Withdraw other windows' cards even if the program has not yet
		/// repainted its question (or it changed twice between renders).
		pub(in crate::daemon::server) fn close_questions(&mut self) {
			for client in self.clients.values_mut() {
				client.sessions.questions.retain(|&id, (key, _)| {
					let keep = !client.key.closed
						&& client.conn.kind.is_window()
						&& self
							.panes
							.get(&key.pane)
							.is_some_and(|p| client.key.sees(&p.window) && p.current_question(*key));
					if !keep {
						send_omp(&client.conn.tx, id, &OmpReply::Prompt(Reply::Closed));
					}
					keep
				});
			}
		}
	}
}

/// The directory of the control files of the daemon on `socket`: beside
/// the socket, in its private directory. A Windows named pipe
/// (`\\.\pipe\tern-<user>`) has no directory beside it, where creating one
/// fails with os error 1314: the user's temporary directory holds it.
pub(super) fn control_dir(socket: &std::path::Path) -> PathBuf {
	#[cfg(windows)]
	if let Some(name) = socket.to_str().and_then(|s| s.strip_prefix(r"\\.\pipe\")) {
		return std::env::temp_dir().join(format!("{name}.prompt"));
	}
	let socket = std::path::absolute(socket).unwrap_or_else(|_| socket.to_path_buf());
	socket.with_extension("prompt")
}

impl Daemon {
	/// How native prompts look now: a window's preview while one is shown,
	/// else the config.
	pub(super) fn shown_prompt(&self) -> &PromptConfig {
		self
			.defaults
			.looks
			.preview
			.as_ref()
			.unwrap_or(&self.defaults.looks.prompt)
	}

	/// Starts computing pane `id`'s bar when its shell started with a
	/// native prompt: its screen and its control file take the config shown,
	/// and the engine its elements. A pane already tracked (a program
	/// restarted in place) starts afresh.
	pub(super) fn prompt_open(&mut self, id: u64) {
		let shown = self.shown_prompt().clone();
		let Some(pane) = self
			.panes
			.get_mut(&id)
			.filter(|p| p.exited.is_none() && p.prompt.is_some())
		else {
			return;
		};
		pane.term.screen_mut().set_prompt_config(shown.clone());
		let notes = Arc::clone(&self.notes);
		let cwd = pane.term.screen().cwd().unwrap_or(&pane.cwd);
		self.prompts.open(
			stencil_thread::Wake::new(move || {
				notes.send(Note::Prompt);
			}),
			id,
			&shown,
			cwd,
		);
	}

	/// Pane `id`'s directory changed, or (`state`) its shell reported its
	/// state, at a new prompt (`new_prompt`) or while one is up: the engine
	/// recomputes what that makes stale.
	pub(super) fn prompt_observe(&mut self, id: u64, state: Option<ShellState>, new_prompt: bool) {
		let Some(pane) = self.panes.get(&id) else {
			return;
		};
		let cwd = pane.term.screen().cwd().unwrap_or(&pane.cwd);
		self.prompts.observe(id, cwd, state, new_prompt);
	}

	/// The engine computed fresh values: each pane's screen takes them, and
	/// so does every window's mirror of it.
	pub(super) fn prompt_values(&mut self) {
		for (id, values) in self.prompts.drain() {
			let Some(pane) = self.panes.get_mut(&id) else {
				continue;
			};
			pane
				.term
				.screen_mut()
				.set_prompt_values(Arc::clone(&values));
			self.tell_pane(id, &Reply::PromptValues { pane: id, values });
		}
	}

	/// A window's prompt config ([`Request::PromptConfig`](super::Request)),
	/// ending any preview: every native prompt and those started from now
	/// on take it ([`Daemon::show_prompt`]), and so do panes restarted
	/// later.
	pub(super) fn set_prompt_config(&mut self, config: PromptConfig) {
		if self.defaults.looks.prompt == config && self.defaults.looks.preview.is_none() {
			return;
		}
		self.defaults.looks.prompt = config;
		self.defaults.looks.preview = None;
		let style = self.defaults.looks.prompt.style;
		for pane in self.panes.values_mut().filter(|p| p.prompt.is_some()) {
			pane.prompt = Some(style);
			pane.state_dirty = true;
		}
		self.saves.dirty = true;
		self.show_prompt();
	}

	/// A window's preview ([`Request::PromptPreview`](super::Request)):
	/// every native prompt shows it, or with `None` the config again.
	pub(super) fn set_prompt_preview(&mut self, preview: Option<PromptConfig>) {
		if self.defaults.looks.preview == preview {
			return;
		}
		self.defaults.looks.preview = preview;
		self.show_prompt();
	}

	/// Every native prompt shows [`Daemon::shown_prompt`]: its screen (whose
	/// bars re-render), its control file (its shell's next prompt), the
	/// engine's elements and every window's mirror ([`Reply::PromptConfig`]).
	fn show_prompt(&mut self) {
		tracing::debug!(
			style = self.shown_prompt().style.name(),
			preview = self.defaults.looks.preview.is_some(),
			"prompt shown"
		);
		let shown = self.shown_prompt().clone();
		let ids: Vec<u64> = self.prompts.panes().collect();
		for id in ids {
			let Some(pane) = self.panes.get_mut(&id) else {
				continue;
			};
			if *pane.term.screen().prompt_config() == shown {
				continue;
			}
			pane.term.screen_mut().set_prompt_config(shown.clone());
			self.prompts.set_config(id, &shown);
			self.tell_pane(id, &Reply::PromptConfig { pane: id, config: shown.clone() });
		}
	}
}
