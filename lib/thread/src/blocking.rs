//! Recycled threads for blocking work.
//!
//! [`run`] hands a job to the process's blocking pool: a name lookup, a sync
//! library's file or socket call, waiting on a child, anything a task or a
//! caller with a deadline must not block on itself. An idle pool thread takes
//! the job, and a new thread starts only while every pool thread is busy, up
//! to 64. Pool threads stay for the life of the process and run
//! each job in that job's [`Qos`], so once the pool has grown, work runs
//! without starting a thread: when the OS refuses a new one (out of memory or
//! thread slots), the job waits for a busy thread instead. Only a pool that
//! has no thread at all fails a job.
//!
//! A job that may block for long (a download, waiting on a child) goes to
//! [`run_long`], which gives it a thread of its own and falls back to the pool
//! only when the OS refuses that thread. Work that blocks for the life of
//! something (a reader loop, a watcher) takes a dedicated [`Builder`] thread:
//! it would hold a pool thread for good. Short CPU-bound jobs go to
//! [`pool`](crate::pool). Async code awaits pool work through
//! `stencil_os::unblock` and `stencil_os::unblock_long`.
//!
//! # Example
//!
//! ```ignore
//! let (sender, read) = flume::bounded(1);
//! blocking::run(Qos::User, move || {
//! 	let _ = sender.send(std::fs::read(&path));
//! })?;
//! let bytes = read.recv_timeout(DEADLINE)??;
//! ```

use std::{
	collections::VecDeque,
	io,
	panic::{self, AssertUnwindSafe},
	sync::{Arc, LazyLock},
	time::Duration,
};

use parking_lot::{Condvar, Mutex, MutexGuard};

use crate::{Builder, Qos, set};

/// Queues `job` to run in `qos` on a thread of the blocking pool.
///
/// A panic ends only its job: the panic hook has reported it, and the thread
/// goes on to the next one.
///
/// # Errors
///
/// The pool has no thread yet and the OS refused to start one.
pub fn run(qos: Qos, job: impl FnOnce() + Send + 'static) -> io::Result<()> {
	static POOL: LazyLock<Arc<Pool>> = LazyLock::new(|| Pool::new(LIMIT, Box::new(start)));
	POOL.submit(qos, Box::new(job))
}

/// Runs `job`, which may block for long, on a thread of its own.
///
/// For a download or a wait on a child: on its thread, named `name` and in
/// `qos`, the job holds no pool thread meanwhile. When the OS refuses that
/// thread, the job queues on the pool as with [`run`] instead.
///
/// # Errors
///
/// The OS refused the thread, and [`run`]'s.
pub fn run_long(name: &str, qos: Qos, job: impl FnOnce() + Send + 'static) -> io::Result<()> {
	// Shared so that a refused thread's closure leaves the job for the pool.
	let slot = Arc::new(Mutex::new(Some(job)));
	let handed = Arc::clone(&slot);
	let started = Builder::new(name, qos).spawn(move || {
		let job = handed.lock().take();
		if let Some(job) = job {
			job();
		}
	});
	let Err(error) = started else {
		return Ok(());
	};
	tracing::debug!(thread = name, %error, "the OS refused a thread; its job queues on the blocking pool");
	let job = slot
		.lock()
		.take()
		.expect("a thread the OS refused never took its job");
	run(qos, job)
}

/// How many threads the pool grows to. Its jobs wait rather than compute, so
/// the cores do not bound it: dozens of slow lookups or sync requests at once
/// still leave threads for the rest.
const LIMIT: usize = 64;
/// Warm threads retained indefinitely even when idle; burst threads beyond
/// this exit after [`IDLE_TIMEOUT`] so stacks and thread-local allocator heaps
/// return to the OS.
const IDLE_KEEP: usize = 2;
/// How long a burst blocking thread waits for work before retiring.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Starts pool thread `index` in `qos`, serving `pool` from then on.
fn start(pool: Arc<Pool>, index: usize, qos: Qos) -> io::Result<()> {
	Builder::new(format!("stencil-blocking-{index}"), qos)
		.spawn(move || pool.serve(qos))
		.map(drop)
}

/// Work queued for a pool thread.
type Job = Box<dyn FnOnce() + Send>;

/// How a pool starts its `index`th thread in a class: [`start`], or a test's
/// stand-in for an OS that refuses some.
type Start = Box<dyn Fn(Arc<Pool>, usize, Qos) -> io::Result<()> + Send + Sync>;

/// Threads that take queued jobs one after another.
struct Pool {
	state:        Mutex<State>,
	/// Signalled once per queued job.
	queued:       Condvar,
	limit:        usize,
	idle_keep:    usize,
	idle_timeout: Duration,
	start:        Start,
}

/// What the pool's lock guards.
#[derive(Default)]
struct State {
	jobs:       VecDeque<(Qos, Job)>,
	/// Live pool threads.
	threads:    usize,
	/// Monotonic thread index for naming newly spawned threads.
	next_index: usize,
	/// Threads waiting for a job.
	idle:       usize,
}

impl Pool {
	fn new(limit: usize, start: Start) -> Arc<Self> {
		Self::with_idle(limit, IDLE_KEEP, IDLE_TIMEOUT, start)
	}

	fn with_idle(limit: usize, idle_keep: usize, idle_timeout: Duration, start: Start) -> Arc<Self> {
		Arc::new(Self {
			state: Mutex::default(),
			queued: Condvar::new(),
			limit,
			idle_keep,
			idle_timeout,
			start,
		})
	}

	/// Queues `job`, first starting a thread when each idle one is already
	/// claimed by a queued job and the pool may grow.
	fn submit(self: &Arc<Self>, qos: Qos, job: Job) -> io::Result<()> {
		let mut state = self.state.lock();
		if state.idle <= state.jobs.len() && state.threads < self.limit {
			let index = state.next_index;
			match (self.start)(Arc::clone(self), index, qos) {
				Ok(()) => {
					state.threads += 1;
					state.next_index += 1;
				},
				Err(error) if state.threads == 0 => return Err(error),
				Err(error) => tracing::debug!(
					%error,
					threads = state.threads,
					"the OS refused a blocking thread; the job waits for a busy one"
				),
			}
		}
		state.jobs.push_back((qos, job));
		drop(state);
		self.queued.notify_one();
		Ok(())
	}

	/// A pool thread's life, started in `class`: each queued job in its own
	/// class, and a wait whenever none is queued. Excess threads above
	/// `idle_keep` retire after `idle_timeout`.
	fn serve(&self, mut class: Qos) {
		let mut state = self.state.lock();
		loop {
			let Some((qos, job)) = state.jobs.pop_front() else {
				state.idle += 1;
				if state.threads > self.idle_keep {
					let result = self.queued.wait_for(&mut state, self.idle_timeout);
					state.idle -= 1;
					if result.timed_out() && state.jobs.is_empty() && state.threads > self.idle_keep {
						state.threads -= 1;
						return;
					}
				} else {
					self.queued.wait(&mut state);
					state.idle -= 1;
				}
				continue;
			};
			MutexGuard::unlocked(&mut state, || {
				if qos != class {
					set(qos);
					class = qos;
				}
				// The panic hook reported the panic; the thread serves on.
				let _panicked = panic::catch_unwind(AssertUnwindSafe(job));
			});
		}
	}
}

#[cfg(test)]
mod tests {
	use std::{
		io,
		sync::Arc,
		thread,
		time::{Duration, Instant},
	};

	use super::{Pool, start};
	use crate::Qos;

	/// Longer than any job here takes.
	const WAIT: Duration = Duration::from_secs(10);

	/// A pool of at most `limit` threads, whose start of thread `index` the
	/// OS refuses when `refused(index)`.
	fn pool(limit: usize, refused: impl Fn(usize) -> bool + Send + Sync + 'static) -> Arc<Pool> {
		Pool::new(
			limit,
			Box::new(move |pool, index, qos| {
				if refused(index) {
					Err(io::Error::other("refused"))
				} else {
					start(pool, index, qos)
				}
			}),
		)
	}

	fn threads(pool: &Pool) -> usize {
		pool.state.lock().threads
	}

	/// Waits until `idle` threads wait for work.
	fn settle(pool: &Pool, idle: usize) {
		let deadline = Instant::now() + WAIT;
		while pool.state.lock().idle != idle {
			assert!(Instant::now() < deadline, "{idle} threads never went idle");
			thread::sleep(Duration::from_millis(1));
		}
	}

	/// Queues a job that waits for a message on `gate`, then answers `value`.
	fn gated(
		pool: &Arc<Pool>,
		gate: &flume::Receiver<()>,
		done: &flume::Sender<usize>,
		value: usize,
	) {
		let (gate, done) = (gate.clone(), done.clone());
		pool
			.submit(
				Qos::User,
				Box::new(move || {
					gate.recv().unwrap();
					done.send(value).unwrap();
				}),
			)
			.unwrap();
	}

	fn answers(done: &flume::Receiver<usize>, count: usize) -> Vec<usize> {
		let mut answers: Vec<_> = (0..count)
			.map(|_| done.recv_timeout(WAIT).unwrap())
			.collect();
		answers.sort_unstable();
		answers
	}

	#[test]
	fn jobs_one_after_another_reuse_one_thread() {
		let pool = pool(8, |_| false);
		for value in 0..5 {
			let (done, answer) = flume::bounded(1);
			pool
				.submit(Qos::User, Box::new(move || done.send(value).unwrap()))
				.unwrap();
			assert_eq!(answer.recv_timeout(WAIT), Ok(value));
			settle(&pool, 1);
		}
		assert_eq!(threads(&pool), 1);
	}

	#[test]
	fn a_busy_pool_grows_to_its_limit_and_queues_the_rest() {
		let pool = pool(2, |_| false);
		let ((release, gate), (done, finished)) = (flume::unbounded(), flume::unbounded());
		for value in 0..3 {
			gated(&pool, &gate, &done, value);
		}
		assert_eq!(threads(&pool), 2);
		for _ in 0..3 {
			release.send(()).unwrap();
		}
		assert_eq!(answers(&finished, 3), [0, 1, 2]);
	}

	#[test]
	fn a_refused_thread_leaves_the_job_to_a_busy_one() {
		let pool = pool(8, |index| index > 0);
		let ((release, gate), (done, finished)) = (flume::unbounded(), flume::unbounded());
		gated(&pool, &gate, &done, 0);
		gated(&pool, &gate, &done, 1);
		assert_eq!(threads(&pool), 1);
		release.send(()).unwrap();
		release.send(()).unwrap();
		assert_eq!(answers(&finished, 2), [0, 1]);
	}

	#[test]
	fn a_pool_the_os_gives_no_thread_fails_the_job() {
		let pool = pool(8, |_| true);
		assert!(pool.submit(Qos::User, Box::new(|| {})).is_err());
		assert_eq!(threads(&pool), 0);
	}

	#[test]
	fn a_panicking_job_leaves_its_thread_serving() {
		let pool = pool(8, |_| false);
		pool
			.submit(Qos::User, Box::new(|| panic!("a blocking job panicked")))
			.unwrap();
		settle(&pool, 1);
		let (done, answer) = flume::bounded(1);
		pool
			.submit(Qos::Background, Box::new(move || done.send(7).unwrap()))
			.unwrap();
		assert_eq!(answer.recv_timeout(WAIT), Ok(7));
		assert_eq!(threads(&pool), 1);
	}

	#[test]
	fn idle_threads_above_keep_retire_and_respawn_on_next_burst() {
		let pool = Pool::with_idle(8, 1, Duration::from_millis(25), Box::new(start));
		let ((release, gate), (done, finished)) = (flume::unbounded(), flume::unbounded());
		for value in 0..4 {
			gated(&pool, &gate, &done, value);
		}
		assert_eq!(threads(&pool), 4);
		for _ in 0..4 {
			release.send(()).unwrap();
		}
		assert_eq!(answers(&finished, 4), [0, 1, 2, 3]);

		let deadline = Instant::now() + WAIT;
		while threads(&pool) != 1 {
			assert!(Instant::now() < deadline, "excess blocking threads never retired");
			thread::sleep(Duration::from_millis(5));
		}

		for value in 10..13 {
			gated(&pool, &gate, &done, value);
		}
		assert_eq!(threads(&pool), 3);
		for _ in 0..3 {
			release.send(()).unwrap();
		}
		assert_eq!(answers(&finished, 3), [10, 11, 12]);
	}
}
