//! Async I/O in an explicit quality-of-service class, on top of
//! `stencil-thread`'s [`Qos`]:
//!
//! - [`io`]: a shared tokio runtime per class, for I/O that would otherwise
//!   park a dedicated thread per socket, pipe or child process (a child's stdio
//!   and exit, a server's connections, timers).
//! - [`mod@crate::process`]: shared async child reaping, queued stdin and
//!   byte-line readers.
//! - [`crate::bounded`]: a helper program's output, waited for synchronously
//!   with a deadline and a size cap (late or flooding programs are killed and
//!   reaped).
//! - [`unblock`]: blocking work awaited from a task, on `stencil-thread`'s
//!   recycled blocking threads ([`unblock_long`]: on a thread of its own, for
//!   work that may block for long); [`lookup`] looks a host name up there.

use std::{
	io,
	net::{IpAddr, SocketAddr, ToSocketAddrs},
	sync::Arc,
	time::Duration,
};

use stencil_thread::{Builder, Qos, blocking, set};

/// The shared async I/O runtime of `qos`, started on first use.
///
/// One thread named `stencil-io-<class>` drives a tokio current-thread
/// runtime.
///
/// For I/O that would otherwise park a dedicated [`Builder`] thread per
/// socket, pipe or child: `io(q).spawn(async { .. })` runs a task, and
/// `tokio::process::Command::spawn`, `tokio::net` and `tokio::time` need the
/// runtime's context (inside a task, or under `io(q).enter()`). Every task
/// shares the driving thread, so a task never blocks it: blocking calls
/// (files, sync libraries, locks held across I/O, name lookups) go to
/// [`unblock`] (tokio's `spawn_blocking` panics when the OS refuses a thread),
/// CPU work to [`stencil_thread::pool`]. Results reach their owner through a
/// channel and a [`stencil_thread::Wake`].
///
/// # Panics
///
/// The OS refused to start the runtime (its I/O driver). While it refuses
/// the driving thread, the first caller waits and asks again.
pub fn io(qos: Qos) -> &'static tokio::runtime::Handle {
	use std::sync::LazyLock;

	#[cfg(target_os = "macos")]
	{
		static INTERACTIVE: LazyLock<tokio::runtime::Handle> =
			LazyLock::new(|| drive("io", Qos::Interactive));
		static USER: LazyLock<tokio::runtime::Handle> = LazyLock::new(|| drive("io", Qos::User));
		static UTILITY: LazyLock<tokio::runtime::Handle> =
			LazyLock::new(|| drive("io", Qos::Utility));
		static BACKGROUND: LazyLock<tokio::runtime::Handle> =
			LazyLock::new(|| drive("io", Qos::Background));
		match qos {
			Qos::Interactive => &INTERACTIVE,
			Qos::User => &USER,
			Qos::Utility => &UTILITY,
			Qos::Background => &BACKGROUND,
		}
	}
	// Outside macOS, `Qos` is a no-op; share one async I/O runtime instead of
	// parking up to four identical driver threads.
	#[cfg(not(target_os = "macos"))]
	{
		let _ = qos;
		static SHARED: LazyLock<tokio::runtime::Handle> = LazyLock::new(|| drive("io", Qos::User));
		&SHARED
	}
}

/// Runs an I/O future directly on the synchronous caller's thread. Only I/O
/// notifications and timers need a reactor thread; the future can borrow its
/// inputs, and no task or result channel is needed.
///
/// Use a private, shared reactor: a caller on *any* public runtime can block
/// its driver, and that must not stall this or another caller's deadlines.
/// Do not spawn tasks on the reactor from `operation`.
pub fn block_on<F: Future>(operation: F) -> F::Output {
	use std::sync::LazyLock;

	static REACTOR: LazyLock<tokio::runtime::Handle> = LazyLock::new(|| drive("sync-io", Qos::User));
	let _entered = REACTOR.enter();
	// A nested caller's Tokio task budget isn't replenished by pollster.
	pollster::block_on(tokio::task::unconstrained(operation))
}

/// Queues blocking `work` in `qos` on the blocking pool
/// ([`stencil_thread::blocking`]) at once and returns a future of what it
/// returns.
///
/// The pool reuses its threads, so unlike `tokio::task::spawn_blocking`,
/// which panics when the OS refuses a thread (out of memory or thread slots),
/// work waits for a busy thread then. Dropping the future leaves the work
/// running.
///
/// # Errors
///
/// The pool has no thread and the OS refused one, or `work` panicked.
pub fn unblock<T: Send + 'static>(
	qos: Qos,
	work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = io::Result<T>> {
	let (job, answer) = answered(work);
	awaited(blocking::run(qos, job), answer)
}

/// [`unblock`] for work that may block for long, on a thread of its own.
///
/// For a download or a wait on a child: the work starts at once on a thread
/// named `name` ([`blocking::run_long`]), holding no pool thread meanwhile,
/// and queues on the pool only when the OS refuses that thread.
///
/// # Errors
///
/// The OS refused the thread and the pool has none, or `work` panicked.
pub fn unblock_long<T: Send + 'static>(
	name: &str,
	qos: Qos,
	work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = io::Result<T>> {
	let (job, answer) = answered(work);
	awaited(blocking::run_long(name, qos, job), answer)
}

/// `work` as a job that sends what it returns to the receiver.
fn answered<T: Send + 'static>(
	work: impl FnOnce() -> T + Send + 'static,
) -> (impl FnOnce() + Send + 'static, flume::Receiver<T>) {
	let (sender, receiver) = flume::bounded(1);
	let job = move || {
		// The caller stopped waiting when the receiver is gone.
		let _ = sender.send(work());
	};
	(job, receiver)
}

/// The answer of a job, once `queued` says it was queued.
async fn awaited<T: Send>(queued: io::Result<()>, answer: flume::Receiver<T>) -> io::Result<T> {
	queued?;
	answer
		.recv_async()
		.await
		.map_err(|_| io::Error::other("blocking work panicked"))
}

/// The addresses of `host` (a name or an IP address) at `port`, a name
/// looked up on the blocking pool ([`unblock`]) rather than with
/// `tokio::net::lookup_host`, whose blocking thread panics when the OS
/// refuses it.
///
/// # Errors
///
/// The lookup's, or [`unblock`]'s.
pub async fn lookup(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
	if let Ok(ip) = host.parse::<IpAddr>() {
		return Ok(vec![SocketAddr::new(ip, port)]);
	}
	let host = host.to_owned();
	unblock(Qos::User, move || {
		(host.as_str(), port)
			.to_socket_addrs()
			.map(Iterator::collect)
	})
	.await?
}

/// Builds the runtime [`io`] returns for `qos` and starts the thread that
/// drives it for the life of the process, asking again (after a pause that
/// doubles up to a second) while the OS refuses that thread: nothing on the
/// runtime runs without it.
fn drive(service: &str, qos: Qos) -> tokio::runtime::Handle {
	let name = format!("stencil-{service}-{}", qos.name());
	let runtime = tokio::runtime::Builder::new_current_thread()
		.enable_all()
		.thread_name(format!("{name}-blocking"))
		.on_thread_start(move || set(qos))
		.build()
		.unwrap_or_else(|e| panic!("cannot start the {} I/O runtime: {e}", qos.name()));
	let handle = runtime.handle().clone();
	// Shared so that a refused thread's closure hands the runtime back.
	let runtime = Arc::new(runtime);
	const FIRST_PAUSE: Duration = Duration::from_millis(10);
	let mut pause = FIRST_PAUSE;
	loop {
		let driven = Arc::clone(&runtime);
		match Builder::new(name.as_str(), qos)
			.spawn(move || driven.block_on(std::future::pending::<()>()))
		{
			Ok(_) => return handle,
			Err(error) => {
				if pause == FIRST_PAUSE {
					tracing::error!(thread = name.as_str(), %error, "the OS refused an I/O thread; asking again");
				}
				std::thread::sleep(pause);
				pause = (pause * 2).min(Duration::from_secs(1));
			},
		}
	}
}
