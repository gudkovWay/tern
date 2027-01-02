//! One pane's program as the daemon runs it ([`Pane`]).

use serde::{Deserialize, Serialize};

use super::*;

/// How long keys typed into a pane wait for the command its shell is typed
/// ([`Typed`]): a shell that shows no marked prompt by then gets them.
pub(super) const HOLD_TYPING: Duration = Duration::from_secs(10);

/// What a pane's shell is typed at its first prompt ([`Pane::typed`]) and
/// the keys typed into the pane before that command starts, which go to it
/// once it runs instead of reaching the shell's prompt before the line.
pub(super) struct Typed {
	/// The line, until it is typed.
	pub(super) line:  Option<String>,
	/// When the pane began waiting for it.
	pub(super) since: Instant,
	/// The keys typed meanwhile.
	pub(super) held:  Vec<u8>,
}

impl Typed {
	/// Waiting to type `line`.
	pub(super) fn new(line: String) -> Self {
		Self { line: Some(line), since: Instant::now(), held: Vec::new() }
	}
}

/// Explicit daemon-owned pane ownership metadata (replaces command-string
/// heuristics for background Carly L2 workers and survives `Handoff`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "owner", rename_all = "snake_case")]
pub(super) enum PaneOwner {
	/// Ordinary owner-created terminal/agent pane.
	#[default]
	User,
	/// Background L2 worker spawned and tracked by Proactive Carly.
	Carly {
		/// Swarm Board task id.
		task_id:  String,
		/// Swarm Board durable run id.
		run_id:   String,
		/// `true` once promoted into a visible tab or manually taken over
		/// (immediately revoking Carly's automatic send rights).
		promoted: bool,
	},
}

impl PaneOwner {
	pub(super) fn from_wire(owner: Option<wire::CarlyPaneOwner>) -> Self {
		match owner {
			Some(wire::CarlyPaneOwner { task_id, run_id, promoted }) => {
				Self::Carly { task_id, run_id, promoted }
			},
			None => Self::User,
		}
	}

	pub(super) fn to_wire(&self) -> Option<wire::CarlyPaneOwner> {
		match self {
			Self::User => None,
			Self::Carly { task_id, run_id, promoted } => Some(wire::CarlyPaneOwner {
				task_id:  task_id.clone(),
				run_id:   run_id.clone(),
				promoted: *promoted,
			}),
		}
	}
}

/// Explicit origin classification for a daemon pane so agent-spawned peer panes
/// (`tern-peer` / `omp-agy-peer`) are excluded uniformly from owner pushes and
/// dashboards without relying on brittle CLI flags like `--session-id`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PaneOrigin {
	Owner,
	AgentSpawned,
	#[default]
	Unknown,
}

impl PaneOrigin {
	#[allow(dead_code)]
	pub(crate) const fn as_str(self) -> &'static str {
		match self {
			Self::Owner => "owner",
			Self::AgentSpawned => "agent_spawned",
			Self::Unknown => "unknown",
		}
	}
}

fn has_explicit_peer_marker(text: &str) -> bool {
	text.contains("TERN_PEER_SESSION=1")
		|| text.contains("TERN_PEER_SESSION=true")
		|| text.contains("OMP_TEST_PEER=")
		|| text.contains("TERN_PANE_ORIGIN=agent_spawned")
}

/// Read the registry once per feed sample, not once per agent. Parse exact
/// identifiers: a record for block 123 must never classify block 12.
pub(super) fn peer_blocks() -> std::collections::HashSet<u64> {
	let mut blocks = std::collections::HashSet::new();
	let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else { return blocks };
	let Ok(entries) = std::fs::read_dir(Path::new(&dir).join("omp-agy-peer")) else { return blocks };
	for entry in entries.flatten() {
		if !entry.file_type().is_ok_and(|ty| ty.is_file()) { continue; }
		let Ok(raw) = std::fs::read(entry.path()) else { continue };
		let Ok(record) = serde_json::from_slice::<serde_json::Value>(&raw) else { continue };
		if let Some(id) = record["block"].as_u64().or_else(|| record["block"].as_str()?.parse().ok()) {
			blocks.insert(id);
		}
		if let Some(id) = record["ref"].as_str().and_then(|s| s.split_once('-')?.0.parse().ok()) {
			blocks.insert(id);
		}
	}
	blocks
}

/// One pane's program.
pub(super) struct Pane {
	/// The program and its authoritative screen.
	pub(super) term:          Terminal,
	/// Its pseudoterminal is still open: its program runs, or its output
	/// has not ended yet ([`Terminal::output_closed`]).
	pub(super) open:          bool,
	/// Its exit status once it ended.
	pub(super) exited:        Option<i32>,
	/// Who started it (`tern whoami`).
	pub(super) identity:      Identity,
	/// Where it started.
	pub(super) cwd:           PathBuf,
	/// The program started (a login shell resolved to its path).
	pub(super) program:       String,
	/// The pixel size of its grid, as the window last said (0: unknown).
	pub(super) pixels:        (u16, u16),
	/// The program's arguments.
	pub(super) args:          Vec<String>,
	/// It stays after its program exits, until killed.
	pub(super) keep_open:     bool,
	/// The native prompt style its shell started with.
	pub(super) prompt:        Option<PromptStyle>,
	/// When its program last wrote (or started).
	pub(super) wrote_at:      Instant,
	/// When the pane last accepted user, script, or plugin input (separate from
	/// [`Self::wrote_at`] so script idle waits are unaffected).
	pub(super) last_input_at: Instant,
	/// The window key whose windows show it.
	pub(super) window:        String,
	/// Chat session handle tracked from OSC 1337 user variables across OSC 133
	/// command boundaries (`shell_events`).
	pub(super) handles:       HandleTracker,
	/// Accepted OSC 7577 program resume records for this pane, newest last.
	pub(super) resume:        Vec<ResumeRecord>,
	/// One-time `TERN_RESUME_FILE` created for this restored pane, removed on
	/// pane drop if the shell did not consume it.
	pub(super) resume_file:   Option<PathBuf>,
	/// What its shell is typed at its first prompt to open a chat session
	/// ([`state::typed_reopen`]) or run a program again
	/// ([`state::typed_rerun`]): a restored shell's, the chat or program it
	/// ran, or a fork's, the chat it forks; `None` once the command it
	/// typed (or one the shell ran first) starts. Keys typed into the pane
	/// meanwhile wait for that command ([`Pane::input`]).
	pub(super) typed:         Option<Typed>,
	/// The plugin block it runs in place of a program, with the state the
	/// block saved last.
	pub(super) plugin:        Option<PluginLaunch>,
	/// Where a plugin block's output goes (its terminal reads it).
	pub(super) inbox:         Option<Inbox>,
	/// The shell command it runs and when that began (hooks hear how long
	/// it took).
	pub(super) running:       Option<(String, Instant)>,
	/// The shell command that ended without its user quitting it
	/// ([`state::quit`]: a shutdown's SIGTERM, a crash), with the chat it
	/// reported; `None` once another starts. Saves keep both as though it
	/// still ran, so a restore brings it back.
	pub(super) cut_off:       Option<(String, Option<Handle>)>,
	/// Where its program works, as the system last said
	/// ([`Daemon::follow_dir`]; `None` until read): a pane running a
	/// command, whose shell reports no directory, follows its program
	/// (an agent resuming a session elsewhere moves there).
	pub(super) moved_to:      Option<PathBuf>,
	/// The tmux client in front of its shell ([`Daemon::follow_tmux`]).
	pub(super) tmux:          FollowedTmux,
	/// Whether its windows were last told its program waits for a password
	/// ([`Reply::PasswordInput`]); `None` until they were told at all.
	pub(super) password:      Option<bool>,
	/// The tmux pane it mirrors ([`watch`]): no user's pane, so no
	/// structure, state file, plugin or event names it, and only windows
	/// at [`wire::TMUX_LEVEL`] get it.
	pub(super) shadow:        Option<watch::Shadow>,
	/// The tmux pane of a `tmux -CC` client's session it shows ([`cc`]):
	/// a user's pane like any other, but for the state file, which leaves
	/// it out (tmux keeps the pane).
	pub(super) cc:            Option<cc::CcPane>,
	/// Its tab's resource ceilings, whose sandbox its program runs in
	/// ([`Spawn::limits`]).
	pub(super) limits:        Option<TabLimits>,
	/// Its outputs teed so far ([`Reply::Output`]'s `seq`).
	pub(super) seq:           u64,
	/// What windows that pull their screens got of it, for one resuming
	/// ([`Daemon::sync`]).
	pub(super) sent:          Replay,
	/// What its program asks of its user, for the clients following it
	/// ([`Request::Attention`]).
	pub(super) attention:     Attention,
	/// Whether any field serialized into [`PaneState`] changed since this pane
	/// was last snapshotted for incremental autosave.
	pub(super) state_dirty:   bool,
	/// Whether this pane has been sent to [`Store`] at least once.
	pub(super) persisted:     bool,
	/// Whether it sleeps ([`hibernate`](super::hibernate)): asleep, its
	/// terminal is a one-cell stand-in and its output reaches nobody.
	pub(super) sleep:         Sleep,
	/// It is pinned awake: idling never puts it to sleep
	/// ([`Request::SetKeepAwake`]).
	pub(super) keep_awake:    bool,
	/// Monotonic per-pane lifecycle instance (starts at 1; incremented on
	/// restarts, hibernation completion, wake completion, and sleep cancel).
	pub(super) instance:      u64,
	/// Per-process `(pid, started, cpu_ns)` samples at the last idle scan and
	/// when they were read, to tell a quiet program from a busy one.
	pub(super) last_cpu:      Option<(Vec<(u32, u64, u64)>, Instant)>,
	/// Explicit daemon-owned pane owner (`User` vs `Carly { task_id, run_id, promoted }`).
	pub(super) owner:         PaneOwner,
}

/// What the daemon knows of a tmux client in front of a pane's shell,
/// which keeps the directories its own shells report (OSC 7) to itself.
#[derive(Debug, Default)]
pub(super) struct FollowedTmux {
	/// Where the tmux pane it shows works, as its server last said; `None`
	/// while no tmux client is in front, or before its server answered.
	pub(super) dir:    Option<PathBuf>,
	/// A question to its server is on its way ([`Note::Tmux`]).
	pub(super) asking: bool,
}

impl Pane {
	/// Has its shell type `line` ([`Typed`]): at its first marked prompt, or
	/// right away when the shell has no integration to mark one (`sh`,
	/// `dash`): it reads the line once it reads input, where waiting would
	/// leave the pane at a bare prompt.
	pub(super) fn type_line(&mut self, line: String) {
		if self.term.integrated() {
			self.typed = Some(Typed::new(line));
		} else {
			self.term.write(format!("{line}\r").as_bytes());
		}
	}

	/// Writes the keys a window typed to its program, holding them while
	/// its shell is yet to run the line it is typed ([`Typed`]), at most
	/// [`HOLD_TYPING`]: past that the line is given up and the keys held
	/// go first.
	pub(super) fn input(&mut self, bytes: &[u8]) {
		self.last_input_at = Instant::now();
		if let Some(typed) = &mut self.typed {
			if typed.since.elapsed() < HOLD_TYPING {
				typed.held.extend_from_slice(bytes);
				return;
			}
			if let Some(typed) = self.typed.take()
				&& !typed.held.is_empty()
			{
				self.term.write(&typed.held);
			}
		}
		self.term.write(bytes);
	}
}

impl Pane {
	/// Its directory: where the tmux pane a tmux client in front of its
	/// shell shows works ([`Pane::tmux`]), else as its shell last reported
	/// it (OSC 7), else where its program works ([`Pane::moved_to`]), else
	/// where it started.
	pub(super) fn dir(&self) -> &Path {
		if let Some(h) = self.frozen() {
			return Path::new(&h.meta.cwd);
		}
		self
			.tmux
			.dir
			.as_deref()
			.or_else(|| self.term.screen().cwd())
			.or(self.moved_to.as_deref())
			.unwrap_or(self.cwd.as_path())
	}

	/// Whether its program, still running, waits for a password.
	pub(super) fn password_input(&self) -> bool {
		self.open && self.exited.is_none() && self.term.password_input()
	}

	/// Whether it follows where its program works ([`Pane::moved_to`]): it
	/// runs a command (`-c`: an agent), which still runs, and no shell
	/// reported a directory (OSC 7), which would say better.
	pub(super) fn follows_dir(&self) -> bool {
		self.sleep.is_awake()
			&& self.plugin.is_none()
			&& self.exited.is_none()
			&& self.args.iter().any(|a| a == "-c")
			&& self.term.screen().cwd().is_none()
	}

	/// Resizes its pseudoterminal to `cols`×`rows` over a `width`×`height`
	/// pixel grid (0: unknown); true when its columns or rows changed.
	pub(super) fn resize(&mut self, cols: u16, rows: u16, width: u16, height: u16) -> bool {
		let before = (self.term.screen().cols(), self.term.screen().rows());
		resize_term(&mut self.term, cols, rows, width, height);
		self.pixels = (width, height);
		before != (self.term.screen().cols(), self.term.screen().rows())
	}

	/// Whether it sleeps.
	pub(super) const fn is_hibernated(&self) -> bool {
		matches!(self.sleep, Sleep::Hibernated(_))
	}

	/// Whether it is waking.
	pub(super) const fn is_waking(&self) -> bool {
		matches!(self.sleep, Sleep::Waking(_))
	}

	/// Whether this pane is a hidden Proactive Carly worker (excluded from
	/// visible listings, tray, `every::merge`, and owner push notifications).
	pub(super) fn is_hidden_carly_worker(&self) -> bool {
		matches!(self.owner, PaneOwner::Carly { promoted: false, .. })
			|| self.window == CARLY_HIDDEN_WINDOW
	}

	/// Whether Proactive Carly currently holds automatic send rights to this
	/// pane (`false` for user panes and immediately `false` after promotion or
	/// manual takeover).
	#[allow(dead_code, reason = "used on hosts by CarlyTasks auto-send gate and tests")]
	pub(super) const fn can_carly_auto_send(&self) -> bool {
		matches!(self.owner, PaneOwner::Carly { promoted: false, .. })
	}

	/// Marks a Carly-owned pane as promoted/taken over, immediately revoking
	/// Carly's automatic send rights. Returns `true` if auto-send was revoked
	/// on this call.
	pub(super) fn revoke_carly_auto_send(&mut self) -> bool {
		if let PaneOwner::Carly { promoted, .. } = &mut self.owner
			&& !*promoted
		{
			*promoted = true;
			self.state_dirty = true;
			return true;
		}
		false
	}

	/// Wire representation of Carly ownership for state saves and Handoff.
	pub(super) fn carly_owner_wire(&self) -> Option<wire::CarlyPaneOwner> {
		self.owner.to_wire()
	}

	/// Classifies who originated this pane (`Owner | AgentSpawned | Unknown`).
	///
	/// Explicit daemon-owned hidden Carly workers are always classified as
	/// `AgentSpawned` without inspecting command strings. Also preserves
	/// `TERN_PEER_SESSION`, `OMP_TEST_PEER`, and `$XDG_RUNTIME_DIR/omp-agy-peer`
	/// registry compatibility while deliberately NOT treating `--session-id` as
	/// a peer marker (manual owner sessions frequently pass `--session-id`).
	pub(super) fn origin(&self, pane_id: u64) -> PaneOrigin {
		self.origin_with_peers(pane_id, &peer_blocks())
	}

	pub(super) fn origin_with_peers(&self, pane_id: u64, peers: &std::collections::HashSet<u64>) -> PaneOrigin {
		if self.is_hidden_carly_worker() {
			return PaneOrigin::AgentSpawned;
		}
		if peers.contains(&pane_id) { return PaneOrigin::AgentSpawned; }
		if self.args.iter().any(|a| has_explicit_peer_marker(a)) {
			return PaneOrigin::AgentSpawned;
		}
		if self
			.running
			.as_ref()
			.is_some_and(|(cmd, _)| has_explicit_peer_marker(cmd))
		{
			return PaneOrigin::AgentSpawned;
		}
		#[cfg(target_os = "linux")]
		if let Some(pid) = self.term.child_pid()
			&& let Ok(env) = std::fs::read(format!("/proc/{pid}/environ"))
		{
			let env_str = String::from_utf8_lossy(&env);
			if has_explicit_peer_marker(&env_str) {
				return PaneOrigin::AgentSpawned;
			}
		}
		if !self.identity.hops.is_empty() {
			PaneOrigin::Owner
		} else {
			PaneOrigin::Unknown
		}
	}

	/// Whether this pane was spawned by another agent (e.g. `tern-peer` / `omp-agy-peer`),
	/// so it should be excluded from owner push notifications and G2 agent dashboards.
	pub(super) fn is_peer_agent(&self, pane_id: u64) -> bool {
		self.origin(pane_id) == PaneOrigin::AgentSpawned
	}

	/// Detects the coding agent running in this pane (`"agy"`, `"omp"`, etc.),
	/// even when `agents.auto_acp: true` runs `tern-acpchat` inside a login shell.
	pub(super) fn detect_agent_kind(&self) -> Option<String> {
		if let Some(h) = self.frozen() {
			return h
				.meta
				.acp_session
				.as_deref()
				.and_then(|s| s.split_once(':'))
				.and_then(|(agent, _)| super::super::normalize_agent_kind(agent))
				.or_else(|| h.meta.omp_session_file.as_ref().map(|_| String::from("omp")))
				.or_else(|| super::super::agent_kind_from_argv(&self.program, &self.args));
		}
		let screen = self.term.screen();
		screen
			.surfaces()
			.app()
			.and_then(super::super::normalize_agent_kind)
			.or_else(|| match &self.handles.handle {
				Some(Handle::Omp(_)) => Some(String::from("omp")),
				Some(Handle::Acp(session)) => session
					.split_once(':')
					.and_then(|(agent, _)| super::super::normalize_agent_kind(agent)),
				None => None,
			})
			.or_else(|| {
				let records = screen.status();
				records
					.current()
					.and_then(|cur| records.app(cur))
					.and_then(super::super::normalize_agent_kind)
			})
			.or_else(|| {
				self
					.running
					.as_ref()
					.and_then(|(line, _)| super::super::agent_kind_from_command(line))
			})
			.or_else(|| super::super::agent_kind_from_argv(&self.program, &self.args))
	}

	/// What [`Request::Inspect`] tells about it.
	pub(super) fn info(&self, pane: u64, can_sleep: bool) -> PaneInfo {
		let hibernated = self.is_hibernated() || self.is_waking();
		let agent_kind = self.detect_agent_kind();
		if let Some(h) = self.frozen() {
			return PaneInfo {
				pane,
				program: self.program.clone(),
				args: self.args.clone(),
				cwd: h.meta.cwd.clone(),
				cols: h.meta.cols,
				rows: h.meta.rows,
				width: h.meta.pixels.0,
				height: h.meta.pixels.1,
				exited: None,
				identity: self.identity.clone(),
				keep_open: self.keep_open,
				title: h.meta.title.clone(),
				followed: false,
				omp_session_file: h.meta.omp_session_file.clone(),
				quiet_ms: u64::try_from(self.wrote_at.elapsed().as_millis()).unwrap_or(u64::MAX),
				working: false,
				hibernated,
				can_sleep,
				keep_awake: self.keep_awake,
				agent_kind,
			};
		}
		let screen = self.term.screen();
		PaneInfo {
			pane,
			program: self.program.clone(),
			args: self.args.clone(),
			cwd: self.dir().to_string_lossy().into_owned(),
			cols: screen.cols(),
			rows: screen.rows(),
			width: self.pixels.0,
			height: self.pixels.1,
			exited: self.exited,
			identity: self.identity.clone(),
			keep_open: self.keep_open,
			title: screen.title().to_owned(),
			followed: self.tmux.dir.is_some(),
			omp_session_file: match &self.handles.handle {
				Some(Handle::Omp(file)) => Some(file.clone()),
				_ => None,
			},
			quiet_ms: u64::try_from(self.wrote_at.elapsed().as_millis()).unwrap_or(u64::MAX),
			working: screen
				.status()
				.current()
				.is_some_and(|record| record.state.under_way()),
			hibernated,
			can_sleep,
			keep_awake: self.keep_awake,
			agent_kind,
		}
	}

	/// Whether it meets `until`, `since` being when the wait began: `None`
	/// while it does not yet, the error when it never will.
	pub(super) fn meets(
		&self,
		until: Until,
		since: Instant,
	) -> Option<Result<Option<i32>, &'static str>> {
		match until {
			Until::Exit => self.exited.map(|status| Ok(Some(status))),
			// The nearest mark at or above the cursor: a prompt spanning
			// lines leaves the cursor on a row its `OSC 133;A` did not mark.
			Until::Prompt if state::at_prompt(self.term.screen()) => Some(Ok(None)),
			Until::Prompt => self
				.exited
				.map(|_| Err("the program exited without a prompt")),
			Until::Idle(ms) => {
				let quiet = self.wrote_at.max(since).elapsed();
				(self.exited.is_some() || quiet >= Duration::from_millis(u64::from(ms)))
					.then_some(Ok(None))
			},
		}
	}
}

/// Resizes `term`'s pseudoterminal to `cols`×`rows` over a `width`×`height`
/// pixel grid (0: unknown).
pub(super) fn resize_term(term: &mut Terminal, cols: u16, rows: u16, width: u16, height: u16) {
	if width > 0 && height > 0 {
		let cell = CellSize::new(
			u32::from(width) / u32::from(cols.max(1)),
			u32::from(height) / u32::from(rows.max(1)),
		);
		term.resize_pixels(cols, rows, cell);
	} else {
		term.resize(cols, rows);
	}
}

impl Daemon {
	/// Takes pane `pane` out of the daemon: the one exit path every removal
	/// site uses, so no window keeps a size, sync or credit for it and its
	/// prompts close. Marking the state dirty, events and syncing panes stay
	/// with the caller.
	pub(super) fn drop_pane(&mut self, pane: u64) -> Option<Pane> {
		// A gateway leaves control mode with it, its windows told while it
		// is still here.
		self.cc_end(pane);
		// Its recording ends with it, its windows told while it is still here.
		self.cast_ended(pane);
		// Its calls' media stops.
		self.live_dropped(pane);
		let mut dropped = self.panes.remove(&pane);
		self.sleep_states.remove(&pane);
		// A start in its place (a restart, a pane waiting for its folder
		// starting its program) or a close ends its wait.
		self.saves.awaiting.remove(&pane);
		if let Some(pending) = dropped.as_mut().and_then(|p| p.sleep.take_pending()) {
			self.resolve_input(pane, pending, Some("Input rejected: the pane closed or restarted"));
		}
		if let Some(path) = dropped.as_ref().and_then(|p| p.resume_file.as_deref()) {
			let _ = std::fs::remove_file(path);
		}
		if let Some(path) = dropped.as_ref().and_then(|p| p.sleep.snapshot_path()) {
			self.retire_snapshot(path.to_path_buf());
		}
		if let Some(Sleep::Waking(w)) = dropped.as_ref().map(|p| &p.sleep)
			&& let Some(path) = w.resume_file.as_deref()
		{
			let _ = std::fs::remove_file(path);
		}
		for client in self.clients.values_mut() {
			client.view.forget(pane);
		}
		self.windows.checkouts.remove(&pane);
		self.prompts.close(pane);
		dropped
	}
}

#[cfg(test)]
mod agent_kind_tests {
	use super::*;

	struct DummyLink;

	impl stencil_term::Link for DummyLink {
		fn write(&mut self, _: &[u8]) {}
		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}
		fn paste(&mut self, _: &str, _: Vec<(String, Vec<u8>)>) {}
		fn exit_status(&mut self) -> Option<i32> {
			None
		}
		fn clear(&mut self) {}
	}

	fn mock_fish_pane() -> Pane {
		let screen = stencil_term::Screen::with_config(
			80,
			24,
			stencil_term::Config { surfaces: true, ..stencil_term::Config::default() },
		);
		let inbox = Inbox::new();
		let term = Terminal::remote(screen, DummyLink, &inbox);
		Pane {
			term,
			open: true,
			exited: None,
			identity: Identity::local(),
			cwd: PathBuf::from("/home/q"),
			program: String::from("/bin/fish"),
			pixels: (0, 0),
			args: vec![String::from("-l")],
			keep_open: false,
			prompt: None,
			wrote_at: Instant::now(),
			last_input_at: Instant::now(),
			window: String::new(),
			handles: HandleTracker::new(),
			resume: Vec::new(),
			resume_file: None,
			typed: None,
			plugin: None,
			inbox: Some(inbox),
			running: None,
			cut_off: None,
			moved_to: None,
			tmux: FollowedTmux::default(),
			password: None,
			shadow: None,
			cc: None,
			limits: None,
			seq: 0,
			sent: Replay::default(),
			attention: Attention::new(),
			state_dirty: false,
			persisted: false,
			sleep: Sleep::Awake,
			keep_awake: false,
			instance: 1,
			last_cpu: None,
			owner: PaneOwner::User,
		}
	}

	#[test]
	fn auto_acp_inside_fish_reports_agy_agent_kind() {
		let mut pane = mock_fish_pane();
		assert_eq!(pane.info(1, false).agent_kind, None, "bare /bin/fish -l is null");

		// Simulate `agents.auto_acp: true` launching `tern-acpchat` for `agy` inside `/bin/fish -l`.
		pane.term.screen_mut().feed(
			b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"agy\",\"features\":[\"edit\",\"undo\",\"send\",\"draft\"]}\x1b\\",
		);
		pane.term.screen_mut().feed(
			b"\x1b_tsp;o;{\"id\":\"acp\",\"mode\":\"inline\",\"role\":\"omp.session\",\"chat\":true}\x1b\\",
		);
		assert_eq!(
			pane.info(1, false).agent_kind.as_deref(),
			Some("agy"),
			"auto_acp tern-acpchat inside /bin/fish -l must report agent_kind=\"agy\""
		);

		// Simulate omp session handle on a separate pane.
		let mut omp_pane = mock_fish_pane();
		omp_pane.handles.handle = Some(Handle::Omp(String::from("/tmp/s.jsonl")));
		assert_eq!(omp_pane.info(2, false).agent_kind.as_deref(), Some("omp"));
	}

	#[test]
	fn pane_origin_does_not_filter_manual_session_id_and_excludes_explicit_peers() {
		let mut manual = mock_fish_pane();
		manual.running = Some((
			String::from("omp --session-id=9c8ffe0e-02b5-497f-9fcc-b61f582ff5c4"),
			Instant::now(),
		));
		assert_eq!(manual.origin(10), PaneOrigin::Owner);
		assert!(!manual.is_peer_agent(10));

		let mut claude_manual = mock_fish_pane();
		claude_manual.args = vec![String::from("--session-id"), String::from("abc-123")];
		assert_eq!(claude_manual.origin(11), PaneOrigin::Owner);
		assert!(!claude_manual.is_peer_agent(11));

		let mut peer = mock_fish_pane();
		peer.running = Some((
			String::from("exec /usr/bin/env TERN_PEER_SESSION=1 omp --session-id=abc"),
			Instant::now(),
		));
		assert_eq!(peer.origin(12), PaneOrigin::AgentSpawned);
		assert!(peer.is_peer_agent(12));

		let mut test_peer = mock_fish_pane();
		test_peer.args = vec![String::from("OMP_TEST_PEER=1")];
		assert_eq!(test_peer.origin(13), PaneOrigin::AgentSpawned);
		assert!(test_peer.is_peer_agent(13));
	}
}
