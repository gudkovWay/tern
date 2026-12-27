//! Reopening a block closed with its tab: a pane a window closes
//! ([`Request::Kill`]) while its program runs is kept, the newest [`KEPT`]
//! ([`Daemon::keep_closed`]), and a [`Spawn::reopens`] naming it starts the
//! new block as a restart would bring it back ([`Daemon::restart_plan`]):
//! the omp or `tern acp` chat it ran resumed, a program's OSC 7577 resume
//! command, or a shell typed the restartable command it was running (an
//! editor, `claude`). A block that would bring back nothing starts its
//! program afresh, as a new block does: an agent block never comes back as
//! a login shell.

use super::*;

/// How many closed panes are kept, the oldest going first: enough for the
/// blocks of every closed tab a window offers to reopen.
const KEPT: usize = 64;

impl Daemon {
	/// Keeps pane `pane`, which a window closed while its program `p` ran,
	/// for a [`Spawn::reopens`]: what it runs ([`Self::pane_state`]). A
	/// plugin block, and a pane whose program ended, have nothing to bring
	/// back.
	pub(super) fn keep_closed(&mut self, pane: u64, p: &Pane) {
		if p.exited.is_some() || p.plugin.is_some() {
			return;
		}
		if self.closed.len() == KEPT {
			self.closed.pop_front();
		}
		self
			.closed
			.push_back(Self::pane_state(pane, p, Bytes::new(), Bytes::new()));
	}

	/// Starts `spawn` for `identity` in window key `window` as
	/// [`Self::start`] does, or, when it reopens a closed pane this daemon
	/// keeps ([`Spawn::reopens`]), as a restart would bring that pane back,
	/// at `spawn`'s size with its looks and limits.
	///
	/// # Errors
	/// As [`Self::start`].
	pub(super) fn start_reopened(
		&mut self,
		spawn: &Spawn,
		identity: Identity,
		window: String,
	) -> Result<(), String> {
		let Some(mut closed) = spawn.reopens.and_then(|id| self.take_closed(id)) else {
			return self.start(spawn, identity, window);
		};
		// The plugins' `reopen` filters and its resume file name the new block.
		#[cfg(target_os = "linux")]
		crate::agent_routes::inherit(closed.pane, spawn.pane)?;
		closed.pane = spawn.pane;
		let restart = self.restart_plan(&closed, closed.command.is_some());
		let agent = closed.args.iter().any(|a| a == "-c");
		let resumes = restart.relaunched
			|| (!agent && (restart.typed.is_some() || restart.resume_file.is_some()));
		tracing::debug!(pane = spawn.pane, closed = spawn.reopens, resumes, "closed pane reopened");
		if !resumes {
			if let Some(path) = restart.resume_file {
				let _ = std::fs::remove_file(path);
			}
			return self.start(spawn, identity, window);
		}
		self.start_restart(spawn.clone(), restart, identity, window)
	}

	/// Takes kept closed pane `pane` ([`Self::keep_closed`]); `None` when
	/// it is not kept (never, gone past [`KEPT`], or reopened already).
	fn take_closed(&mut self, pane: u64) -> Option<PaneState> {
		let at = self.closed.iter().position(|p| p.pane == pane)?;
		self.closed.remove(at)
	}
}
