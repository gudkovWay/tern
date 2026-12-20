//! On-demand chunked remote media streaming over Tern's file hub (`Files::bytes`).
//!
//! Decoder worker threads call [`RemoteRangeReader::read_at`], which enqueues
//! aligned range reads onto [`StreamBridge`] and wakes the window's `Files`
//! service. [`poll`] drains those requests on the UI thread into
//! `app.files.client.bytes`, respecting the hub's existing `READ_WINDOW` and
//! `READS_IN_FLIGHT` flow control. Sequential reads opportunistically prefetch
//! one chunk ahead so high-bitrate video plays without stalls, and dropping a
//! player cancels in-flight reads immediately through [`CancelToken`] so
//! `worker.join()` can never deadlock the UI thread.

use std::{io, ops::Range, sync::Arc};

use parking_lot::Mutex;
use stencil_av::{CancelToken, RangeReader, StreamSource};

use super::*;

/// Channel carrying one completed range fetch (or error) back to a decoder
/// worker thread.
pub(super) type StreamReply = flume::Sender<io::Result<Vec<u8>>>;

/// Range read requested by a background media decoder thread.
pub(super) struct StreamRequest {
	pub(super) file:  FileRef,
	pub(super) range: Range<u64>,
	pub(super) reply: StreamReply,
}

/// Window-owned queue bridging background decoder range requests to
/// `app.files.client.bytes`.
pub(super) struct StreamBridge {
	tx: flume::Sender<StreamRequest>,
	rx: flume::Receiver<StreamRequest>,
}

impl Default for StreamBridge {
	fn default() -> Self {
		let (tx, rx) = flume::unbounded();
		Self { tx, rx }
	}
}

/// Sequential lookahead state for one [`RemoteRangeReader`].
#[derive(Default)]
struct PrefetchState {
	last_end: Option<u64>,
	ahead:    Option<(u64, u64, flume::Receiver<io::Result<Vec<u8>>>)>,
}

/// [`RangeReader`] backed by a remote host's Tern file hub.
struct RemoteRangeReader {
	file:     FileRef,
	len:      u64,
	ext:      Option<String>,
	tx:       flume::Sender<StreamRequest>,
	wake:     stencil_thread::Wake,
	prefetch: Mutex<PrefetchState>,
}

impl RemoteRangeReader {
	fn enqueue(&self, range: Range<u64>) -> flume::Receiver<io::Result<Vec<u8>>> {
		let (reply_tx, reply_rx) = flume::bounded(1);
		let _ = self.tx.send(StreamRequest { file: self.file.clone(), range, reply: reply_tx });
		self.wake.wake();
		reply_rx
	}
}

impl RangeReader for RemoteRangeReader {
	fn len(&self) -> u64 {
		self.len
	}

	fn extension(&self) -> Option<&str> {
		self.ext.as_deref()
	}

	fn read_at(&self, offset: u64, buf: &mut [u8], cancel: &CancelToken) -> io::Result<usize> {
		if cancel.is_cancelled() {
			return Err(io::Error::new(io::ErrorKind::Interrupted, "media stream cancelled"));
		}
		if buf.is_empty() || offset >= self.len {
			return Ok(0);
		}
		let end = self.len.min(offset.saturating_add(buf.len() as u64));
		let chunk_len = end.saturating_sub(offset);
		if chunk_len == 0 {
			return Ok(0);
		}

		// Reuse a matching sequential prefetch if one was queued; otherwise
		// issue a fresh demand request and queue one lookahead chunk when
		// sequential playback is detected.
		let (reply_rx, next_prefetch) = {
			let mut pf = self.prefetch.lock();
			let hit = match pf.ahead.take() {
				Some((start, pend, rx)) if start == offset && pend == end => Some(rx),
				// Dropping a mismatched receiver disconnects its sender so
				// `file::events` cancels any stale in-flight prefetch ticket.
				_ => None,
			};
			let sequential = hit.is_some() || pf.last_end == Some(offset);
			pf.last_end = Some(end);
			let next = if sequential && end < self.len {
				let next_end = self.len.min(end.saturating_add(chunk_len));
				(next_end > end).then_some(end..next_end)
			} else {
				None
			};
			(hit, next)
		};

		let reply_rx = reply_rx.unwrap_or_else(|| self.enqueue(offset..end));

		if let Some(next_range) = next_prefetch {
			let next_rx = self.enqueue(next_range.clone());
			self.prefetch.lock().ahead = Some((next_range.start, next_range.end, next_rx));
		}

		let data = match cancel.receiver() {
			Some(cancel_rx) => flume::Selector::new()
				.recv(&reply_rx, |res| {
					res.map_err(|_| {
						io::Error::new(io::ErrorKind::BrokenPipe, "remote file service closed")
					})?
				})
				.recv(cancel_rx, |_| {
					Err(io::Error::new(io::ErrorKind::Interrupted, "media stream cancelled"))
				})
				.wait(),
			None => reply_rx.recv().map_err(|_| {
				io::Error::new(io::ErrorKind::BrokenPipe, "remote file service closed")
			})?,
		}?;

		let n = data.len().min(buf.len());
		buf[..n].copy_from_slice(&data[..n]);
		Ok(n)
	}
}

/// Whether a remote file of `kind` should stream on demand through
/// [`StreamSource`] instead of copying the entire file to local temporary
/// storage before opening the player.
pub(crate) const fn streams_remotely(kind: Kind) -> bool {
	match kind {
		Kind::Audio => true,
		// On Android, the portable video engine (Symphonia + MediaCodec H.264 /
		// rav1d AV1 / MJPEG / AVI) is the sole video backend and reads seekable
		// streams natively without local file materialization.
		Kind::Video => cfg!(target_os = "android"),
		_ => false,
	}
}

/// Creates a seekable, chunk-cached [`StreamSource`] for remote `file` of
/// total byte length `size`, pre-seeded with the already-fetched `head` prefix.
pub(crate) fn open_remote_stream(
	app: &Tern,
	file: &FileRef,
	head: Arc<[u8]>,
	size: u64,
) -> StreamSource {
	let ext = file
		.path
		.extension()
		.and_then(|e| e.to_str())
		.map(str::to_ascii_lowercase);
	let reader = Arc::new(RemoteRangeReader {
		file:     file.clone(),
		len:      size,
		ext,
		tx:       app.files.streams.tx.clone(),
		wake:     app.files.waker.clone(),
		prefetch: Mutex::new(PrefetchState::default()),
	});
	StreamSource::new(reader, head)
}

/// Drains queued background media range requests into `app.files.client.bytes`.
pub(super) fn poll(app: &mut Tern) {
	while let Ok(req) = app.files.streams.rx.try_recv() {
		if req.reply.is_disconnected() {
			continue;
		}
		let ticket = app.files.client.bytes(&req.file, req.range);
		app.files.fetches.push(Fetch {
			ticket,
			what: Fetching::Stream(req.reply),
			bytes: Vec::new(),
			size: 0,
		});
	}
}
