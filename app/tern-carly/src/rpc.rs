//! The omp child Carly runs: `omp --mode rpc`, one JSON object per line each
//! way.
//!
//! [`Process::start`] returns at once: a blocking task resolves the command
//! (the [`Launcher`] may block on a login shell), then async tasks spawn it
//! and write every line [`Process::send`] queued, in order, to its stdin.
//! A reader task parses stdout into frames and wakes the window;
//! [`Process::take`] drains them on the window's thread. Dropping the handle
//! closes stdin (omp ends its live session and exits) and kills the child if it
//! is still there after [`GRACE`].

use std::{
	collections::VecDeque,
	path::PathBuf,
	process::{Command, Stdio},
	sync::{
		Arc,
		atomic::{AtomicBool, Ordering},
	},
	time::Duration,
};

use parking_lot::Mutex;
use serde_json::Value;
use stencil_os::{
	io,
	process::{read_lines, reap, write_queued},
};
use stencil_thread::{Qos, Wake};
use tokio::process::Child;

/// Builds the omp command: the program and its environment (Carly adds the
/// arguments, the directory and the pipes). Runs in a blocking task: it
/// may block, as finding omp on a login shell's `PATH` does.
pub type Launcher = Arc<dyn Fn() -> Result<Command, String> + Send + Sync>;

/// How long a dropped child gets to exit after its stdin closes.
pub const GRACE: Duration = Duration::from_secs(3);

/// The stderr lines kept to say why a child ended.
const STDERR_LINES: usize = 20;

/// A running (or starting) `omp --mode rpc`.
pub struct Process {
	/// Lines for its stdin, written by the writer task.
	out:    flume::Sender<String>,
	/// What the reader and starter tasks hand over.
	shared: Arc<Shared>,
}

/// Shared with the tasks.
struct Shared {
	/// Frames and the end.
	inbox:   Mutex<Inbox>,
	/// The child, once spawned (taken on drop).
	child:   Mutex<Option<Child>>,
	/// Pokes the window.
	wake:    Wake,
	/// Set when the handle drops: the writer stops, leaving queued lines
	/// unsent.
	dropped: AtomicBool,
}

/// What the child said since the last [`Process::take`].
#[derive(Default)]
struct Inbox {
	/// Parsed stdout lines, in order.
	frames: VecDeque<Value>,
	/// Why it ended; `Some` once it has (or could not start).
	ended:  Option<String>,
}

/// What [`Process::take`] drains.
#[derive(Debug, Default)]
pub struct Taken {
	/// Frames, in the order omp wrote them.
	pub frames: Vec<Value>,
	/// Why the child ended, once it has: the frames before it still count.
	pub ended:  Option<String>,
}

impl Process {
	/// Starts `omp` (from `launcher`) with `args` in `cwd`; `wake` is called
	/// whenever frames arrive or the child ends.
	pub fn start(launcher: Launcher, args: Vec<String>, cwd: PathBuf, wake: Wake) -> Self {
		let (out, lines) = flume::unbounded::<String>();
		let shared = Arc::new(Shared {
			inbox: Mutex::new(Inbox::default()),
			child: Mutex::new(None),
			wake,
			dropped: AtomicBool::new(false),
		});
		let starter = Arc::clone(&shared);
		io(Qos::User).spawn(async move {
			if let Err(why) = run(&starter, launcher, args, cwd, lines).await {
				starter.end(why);
			}
		});
		Self { out, shared }
	}

	/// Queues `frame` for omp's stdin.
	pub fn send(&self, frame: &Value) {
		let mut line = frame.to_string();
		line.push('\n');
		// The writer task is gone only once the child ended, which the
		// inbox reports.
		let _ = self.out.send(line);
	}

	/// The frames since the last call, and the end once it came.
	pub fn take(&self) -> Taken {
		let mut inbox = self.shared.inbox.lock();
		Taken { frames: inbox.frames.drain(..).collect(), ended: inbox.ended.clone() }
	}
}

impl Drop for Process {
	fn drop(&mut self) {
		// The writer ends at its next line, or once `out` goes with the
		// handle, and closes stdin; a writer stuck on a full pipe is unstuck
		// by the kill.
		self.shared.dropped.store(true, Ordering::Release);
		let child = self.shared.child.lock().take();
		if let Some(child) = child {
			io(Qos::Background).spawn(reap(child, GRACE));
		}
	}
}

impl Shared {
	/// Records the end (the first reason wins) and wakes the window.
	fn end(&self, why: String) {
		self.inbox.lock().ended.get_or_insert(why);
		self.wake.wake();
	}
}

/// Spawns omp, starts its readers, then writes `lines` to its stdin until
/// the handle drops or the pipe breaks.
async fn run(
	shared: &Arc<Shared>,
	launcher: Launcher,
	args: Vec<String>,
	cwd: PathBuf,
	lines: flume::Receiver<String>,
) -> Result<(), String> {
	let command = stencil_os::unblock(Qos::User, move || launcher())
		.await
		.map_err(|e| stencil_i18n::tr!("error.start", error = e.to_string()))??;
	let mut command = tokio::process::Command::from(command);
	// Only this RPC worker uses the terminal's native ACP profile. No
	// account exports, shared --continue, visible panes or global role changes.
	command.env_remove("TERN_CARLY_AGY");
	if args.windows(2).any(|pair| pair[0] == "--model" && pair[1] == crate::HELIUM_LOW) {
		command.env("TERN_CARLY_AGY", "1");
	}
	command
		.args(args)
		.current_dir(cwd)
		.stdin(Stdio::piped())
		.stdout(Stdio::piped())
		.stderr(Stdio::piped());
	let mut child = command
		.spawn()
		.map_err(|e| stencil_i18n::tr!("error.run", error = e.to_string()))?;
	let (Some(stdin), Some(stdout), Some(stderr)) =
		(child.stdin.take(), child.stdout.take(), child.stderr.take())
	else {
		let _ = child.start_kill();
		let _ = child.wait().await;
		return Err(String::from(stencil_i18n::tr!("error.pipes")));
	};
	tracing::debug!(pid = child.id(), "carly's omp started");
	*shared.child.lock() = Some(child);
	let (said_tx, said) = flume::bounded(1);
	io(Qos::User).spawn(async move {
		let mut kept = VecDeque::with_capacity(STDERR_LINES);
		let _ = read_lines(stderr, |line| {
			let line = std::str::from_utf8(line).map_err(std::io::Error::other)?;
			if kept.len() == STDERR_LINES {
				kept.pop_front();
			}
			kept.push_back(line.to_owned());
			Ok(())
		})
		.await;
		let _ = said_tx.send_async(kept).await;
	});
	let reader = Arc::clone(shared);
	io(Qos::User).spawn(async move {
		let mut ready = false;
		let _ = read_lines(stdout, |line| {
			let line = std::str::from_utf8(line).map_err(std::io::Error::other)?;
			let Ok(frame) = serde_json::from_str::<Value>(line) else {
				tracing::warn!(bytes = line.len(), "carly's omp printed a line that is not JSON");
				return Ok(());
			};
			ready |= frame.get("type").and_then(Value::as_str) == Some("ready");
			reader.inbox.lock().frames.push_back(frame);
			reader.wake.wake();
			Ok(())
		})
		.await;
		let said = said.recv_async().await.unwrap_or_default();
		reader.end(exit_reason(ready, &said));
	});
	// The reader reports write failures with omp's own words.
	let _ = write_queued(stdin, lines, |line| {
		(!shared.dropped.load(Ordering::Acquire)).then_some(line.as_bytes())
	})
	.await;
	// The child ended, or the handle dropped before it could take the child:
	// stdin is closed and the child is reaped either way.
	let child = shared.child.lock().take();
	if let Some(child) = child {
		io(Qos::Background).spawn(reap(child, GRACE));
	}
	Ok(())
}

/// Why a child's output ended, from the last lines of its stderr: the first
/// meaningful one, with what to do when it never got ready because it is an
/// omp without RPC mode (it rejected a flag, or said nothing).
fn exit_reason(ready: bool, said: &VecDeque<String>) -> String {
	let line = said
		.iter()
		.map(|line| line.trim())
		.find(|line| !line.is_empty())
		.map(|line| line.strip_prefix("Error: ").unwrap_or(line));
	match (ready, line) {
		(true, Some(line)) => stencil_i18n::tr!("error.stopped_detail", line = line),
		(true, None) => String::from(stencil_i18n::tr!("error.stopped")),
		(false, None) => String::from(stencil_i18n::tr!("error.start_update")),
		(false, Some(line)) if rejected_flag(line) => {
			stencil_i18n::tr!("error.start_update_detail", line = line)
		},
		// Something else stopped it (a version manager's shim that cannot
		// resolve omp, a broken install): its own words, without a hint that
		// would send the user to update an omp that may well have RPC mode.
		(false, Some(line)) => stencil_i18n::tr!("error.start_detail", line = line),
	}
}

/// Whether stderr line `line` says a command-line flag was not understood,
/// as an omp too old for Carly's flags says.
fn rejected_flag(line: &str) -> bool {
	let line = line.to_ascii_lowercase();
	line.contains("unknown")
		&& ["flag", "option", "argument"]
			.iter()
			.any(|what| line.contains(what))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn exit_reason_names_the_first_said_line_and_the_fix_before_ready() {
		let said: VecDeque<String> = ["", "Error: unknown flag --mode", "usage"]
			.into_iter()
			.map(String::from)
			.collect();
		assert_eq!(
			exit_reason(false, &said),
			"omp could not start: unknown flag --mode; Carly needs an omp with RPC mode (`omp \
			 update`)"
		);
		assert_eq!(exit_reason(true, &said), "omp stopped: unknown flag --mode");
		assert_eq!(exit_reason(true, &VecDeque::new()), "omp stopped");
		assert_eq!(
			exit_reason(false, &VecDeque::new()),
			"omp could not start; Carly needs an omp with RPC mode (`omp update`)"
		);
	}

	#[test]
	fn exit_reason_leaves_out_the_update_hint_when_omp_never_ran() {
		// An aqua shim that cannot resolve omp without its config variables.
		let shim = r#"ERR aqua failed exe_name=omp error="command is not found""#;
		let said = VecDeque::from([String::from(shim)]);
		assert_eq!(exit_reason(false, &said), format!("omp could not start: {shim}"));
	}
}
