//! Media input sources shared by audio and video decoders and players.

use std::{
	collections::VecDeque,
	fmt,
	io::{self, Read, Seek, SeekFrom},
	path::PathBuf,
	sync::Arc,
};

use parking_lot::Mutex;
use symphonia::core::io::MediaSource as SymphoniaMediaSource;

/// Default aligned chunk size for [`StreamSource`] caching (512 KiB).
pub const DEFAULT_STREAM_CHUNK_SIZE: usize = 512 * 1024;
/// Default maximum number of cached chunks per [`StreamSource`] (32 × 512 KiB = 16 MiB).
pub const DEFAULT_STREAM_MAX_CHUNKS: usize = 32;

/// Guard that cancels any in-flight reads tied to its paired [`CancelToken`]
/// when dropped.
#[derive(Debug)]
pub struct CancelGuard {
	_tx: flume::Sender<()>,
}

/// Cooperative cancellation token observed by [`RangeReader::read_at`].
#[derive(Clone, Debug)]
pub struct CancelToken {
	rx: Option<flume::Receiver<()>>,
}

impl CancelToken {
	/// A token that never cancels.
	#[must_use]
	pub const fn never() -> Self {
		Self { rx: None }
	}

	/// Creates a paired `(CancelGuard, CancelToken)`. Dropping the guard cancels
	/// the token and wakes any reader waiting on [`Self::receiver`].
	#[must_use]
	pub fn pair() -> (CancelGuard, Self) {
		let (tx, rx) = flume::bounded(0);
		(CancelGuard { _tx: tx }, Self { rx: Some(rx) })
	}

	/// Returns `true` once the paired [`CancelGuard`] has been dropped.
	#[must_use]
	pub fn is_cancelled(&self) -> bool {
		self.rx.as_ref().is_some_and(flume::Receiver::is_disconnected)
	}

	/// Underlying disconnect-notifying channel for use with `flume::Selector`.
	#[must_use]
	pub const fn receiver(&self) -> Option<&flume::Receiver<()>> {
		self.rx.as_ref()
	}
}

/// Random-access byte source for streaming remote or virtual media without
/// materializing the entire file locally.
pub trait RangeReader: Send + Sync + 'static {
	/// Total byte length of the media stream.
	fn len(&self) -> u64;

	/// Whether the media stream is empty.
	fn is_empty(&self) -> bool {
		self.len() == 0
	}

	/// Optional lowercase file extension hint without a leading dot (e.g.
	/// `"mp4"`, `"webm"`, `"mkv"`, `"mp3"`).
	fn extension(&self) -> Option<&str> {
		None
	}

	/// Reads up to `buf.len()` bytes starting at `offset`, returning `0` at EOF.
	///
	/// Implementations should observe `cancel` and promptly return
	/// [`io::ErrorKind::Interrupted`] if the stream is cancelled while waiting.
	fn read_at(&self, offset: u64, buf: &mut [u8], cancel: &CancelToken) -> io::Result<usize>;
}

/// Bounded LRU chunk cache shared across all open cursors of a [`StreamSource`].
struct ChunkLru {
	entries: VecDeque<(u64, Arc<[u8]>)>,
	cap:     usize,
}

impl ChunkLru {
	fn new(cap: usize) -> Self {
		Self { entries: VecDeque::with_capacity(cap), cap: cap.max(1) }
	}

	fn get(&mut self, chunk_idx: u64) -> Option<Arc<[u8]>> {
		let pos = self.entries.iter().position(|(idx, _)| *idx == chunk_idx)?;
		let entry = self.entries.remove(pos)?;
		let data = Arc::clone(&entry.1);
		self.entries.push_back(entry);
		Some(data)
	}

	fn insert(&mut self, chunk_idx: u64, data: Arc<[u8]>) {
		if let Some(pos) = self.entries.iter().position(|(idx, _)| *idx == chunk_idx) {
			self.entries.remove(pos);
		} else if self.entries.len() >= self.cap {
			self.entries.pop_front();
		}
		self.entries.push_back((chunk_idx, data));
	}
}

struct CachedRangeSource {
	reader:     Arc<dyn RangeReader>,
	len:        u64,
	ext:        Option<String>,
	head:       Arc<[u8]>,
	chunk_size: usize,
	cache:      Mutex<ChunkLru>,
}

impl CachedRangeSource {
	fn read_at(&self, offset: u64, out: &mut [u8], cancel: &CancelToken) -> io::Result<usize> {
		if cancel.is_cancelled() {
			return Err(io::Error::new(io::ErrorKind::Interrupted, "media stream cancelled"));
		}
		if out.is_empty() || offset >= self.len {
			return Ok(0);
		}
		let want = out.len().min(usize::try_from(self.len - offset).unwrap_or(usize::MAX));
		if want == 0 {
			return Ok(0);
		}

		// Fast path: serve initial prefix probes directly from the pre-seeded
		// head bytes with zero locking or network roundtrips.
		if offset < self.head.len() as u64 {
			let start = offset as usize;
			let avail = (self.head.len() - start).min(want);
			out[..avail].copy_from_slice(&self.head[start..start + avail]);
			return Ok(avail);
		}

		let chunk_size_u64 = self.chunk_size as u64;
		let chunk_idx = offset / chunk_size_u64;
		let chunk_offset = (offset % chunk_size_u64) as usize;

		let chunk = {
			let mut cache = self.cache.lock();
			cache.get(chunk_idx)
		};

		let chunk = match chunk {
			Some(hit) => hit,
			None => {
				let chunk_start = chunk_idx * chunk_size_u64;
				let chunk_len = usize::try_from((self.len - chunk_start).min(chunk_size_u64))
					.unwrap_or(self.chunk_size);
				let mut buf = vec![0u8; chunk_len];
				let mut filled = 0usize;
				while filled < chunk_len {
					if cancel.is_cancelled() {
						return Err(io::Error::new(
							io::ErrorKind::Interrupted,
							"media stream cancelled",
						));
					}
					let n = self.reader.read_at(
						chunk_start + filled as u64,
						&mut buf[filled..],
						cancel,
					)?;
					if n == 0 {
						break;
					}
					filled += n;
				}
				buf.truncate(filled);
				let arc: Arc<[u8]> = Arc::from(buf);
				if !arc.is_empty() {
					self.cache.lock().insert(chunk_idx, Arc::clone(&arc));
				}
				arc
			},
		};

		if chunk_offset >= chunk.len() {
			return Ok(0);
		}
		let avail = (chunk.len() - chunk_offset).min(want);
		out[..avail].copy_from_slice(&chunk[chunk_offset..chunk_offset + avail]);
		Ok(avail)
	}
}

/// Shared, chunk-cached random-access media stream.
///
/// Cloning is cheap (`Arc` bump) and every opened [`StreamCursor`] shares the
/// same bounded chunk cache while maintaining an independent seek position and
/// [`CancelToken`].
#[derive(Clone)]
pub struct StreamSource {
	inner: Arc<CachedRangeSource>,
}

impl fmt::Debug for StreamSource {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("StreamSource")
			.field("len", &self.inner.len)
			.field("ext", &self.inner.ext)
			.field("head_len", &self.inner.head.len())
			.field("chunk_size", &self.inner.chunk_size)
			.finish()
	}
}

impl StreamSource {
	/// Wraps `reader` with a shared chunk cache (512 KiB chunks, 16 MiB cap) and
	/// pre-seeded `head` prefix bytes starting at offset 0.
	#[must_use]
	pub fn new(reader: Arc<dyn RangeReader>, head: Arc<[u8]>) -> Self {
		Self::with_cache_config(
			reader,
			head,
			DEFAULT_STREAM_CHUNK_SIZE,
			DEFAULT_STREAM_MAX_CHUNKS,
		)
	}

	/// Wraps `reader` with custom chunk size and maximum cached chunk count.
	#[must_use]
	pub fn with_cache_config(
		reader: Arc<dyn RangeReader>,
		head: Arc<[u8]>,
		chunk_size: usize,
		max_chunks: usize,
	) -> Self {
		let len = reader.len();
		let ext = reader
			.extension()
			.map(|e| e.trim_start_matches('.').to_ascii_lowercase())
			.filter(|e| !e.is_empty());
		Self {
			inner: Arc::new(CachedRangeSource {
				reader,
				len,
				ext,
				head,
				chunk_size: chunk_size.max(4096),
				cache: Mutex::new(ChunkLru::new(max_chunks)),
			}),
		}
	}

	/// Whether two stream sources share the exact same underlying cached reader.
	#[must_use]
	pub fn ptr_eq(a: &Self, b: &Self) -> bool {
		Arc::ptr_eq(&a.inner, &b.inner)
	}

	/// Total byte length of the stream.
	#[must_use]
	pub fn len(&self) -> u64 {
		self.inner.len
	}

	/// Whether the stream is empty.
	#[must_use]
	pub fn is_empty(&self) -> bool {
		self.inner.len == 0
	}

	/// Lowercase extension hint, if known.
	#[must_use]
	pub fn extension(&self) -> Option<&str> {
		self.inner.ext.as_deref()
	}

	/// Opens a new seekable cursor positioned at byte 0 with its own `cancel`
	/// token.
	#[must_use]
	pub fn open_cursor(&self, cancel: CancelToken) -> StreamCursor {
		StreamCursor { source: Arc::clone(&self.inner), pos: 0, cancel }
	}
}

/// Independent seekable cursor over a [`StreamSource`], implementing
/// [`Read`], [`Seek`], and Symphonia's [`SymphoniaMediaSource`].
pub struct StreamCursor {
	source: Arc<CachedRangeSource>,
	pos:    u64,
	cancel: CancelToken,
}

impl Read for StreamCursor {
	fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
		let n = self.source.read_at(self.pos, buf, &self.cancel)?;
		self.pos = self.pos.saturating_add(n as u64);
		Ok(n)
	}
}

impl Seek for StreamCursor {
	fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
		let next = match pos {
			SeekFrom::Start(offset) => Some(offset),
			SeekFrom::End(delta) => self.source.len.checked_add_signed(delta),
			SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
		};
		let Some(next) = next else {
			return Err(io::Error::new(
				io::ErrorKind::InvalidInput,
				"invalid seek to a negative or overflowing position",
			));
		};
		self.pos = next;
		Ok(self.pos)
	}
}

impl SymphoniaMediaSource for StreamCursor {
	fn is_seekable(&self) -> bool {
		true
	}

	fn byte_len(&self) -> Option<u64> {
		Some(self.source.len)
	}
}

/// Where an audio or video stream is read from.
///
/// Local files stream straight from disk (`Path`) so multi-gigabyte videos
/// never allocate a full in-memory copy; remote files stream on-demand through
/// a seekable chunk-cached [`StreamSource`] (`Stream`); clipboard drops and
/// unit tests pass in-memory bytes (`Bytes`).
#[derive(Clone, Debug)]
pub enum MediaSource {
	/// A local file path on disk.
	Path(PathBuf),
	/// An in-memory byte buffer with an optional lowercase file extension hint
	/// (e.g. `"mp3"`, `"wav"`, `"mp4"`, `"webm"`).
	Bytes {
		/// Raw container bytes.
		data:     Arc<[u8]>,
		/// Optional extension hint without a leading dot.
		hint_ext: Option<String>,
	},
	/// A seekable, chunk-cached remote or virtual stream.
	Stream(StreamSource),
}

impl MediaSource {
	/// Constructs a source backed by a local file path.
	pub fn path(path: impl Into<PathBuf>) -> Self {
		Self::Path(path.into())
	}

	/// Constructs a source backed by an in-memory buffer and optional extension
	/// hint.
	pub fn bytes(data: impl Into<Arc<[u8]>>, hint_ext: Option<String>) -> Self {
		Self::Bytes { data: data.into(), hint_ext }
	}

	/// Constructs a source backed by a seekable [`StreamSource`].
	#[must_use]
	pub fn stream(source: StreamSource) -> Self {
		Self::Stream(source)
	}

	/// Returns the lowercase extension hint (from the path, explicit hint, or
	/// stream reader), if any.
	pub fn extension(&self) -> Option<String> {
		match self {
			Self::Path(p) => p.extension()?.to_str().map(str::to_ascii_lowercase),
			Self::Bytes { hint_ext, .. } => hint_ext.as_deref().map(str::to_ascii_lowercase),
			Self::Stream(stream) => stream.extension().map(str::to_owned),
		}
	}

	/// Returns the local path if this source is disk-backed.
	pub fn as_path(&self) -> Option<&std::path::Path> {
		match self {
			Self::Path(p) => Some(p.as_path()),
			Self::Bytes { .. } | Self::Stream(_) => None,
		}
	}

	/// Returns the underlying [`StreamSource`] if this source is stream-backed.
	#[must_use]
	pub fn as_stream(&self) -> Option<&StreamSource> {
		match self {
			Self::Stream(stream) => Some(stream),
			Self::Path(_) | Self::Bytes { .. } => None,
		}
	}
}

#[cfg(test)]
mod tests {
	use std::sync::atomic::{AtomicUsize, Ordering};

	use super::*;

	struct CountingReader {
		data:  Vec<u8>,
		ext:   Option<String>,
		reads: AtomicUsize,
	}

	impl RangeReader for CountingReader {
		fn len(&self) -> u64 {
			self.data.len() as u64
		}

		fn extension(&self) -> Option<&str> {
			self.ext.as_deref()
		}

		fn read_at(&self, offset: u64, buf: &mut [u8], cancel: &CancelToken) -> io::Result<usize> {
			if cancel.is_cancelled() {
				return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
			}
			self.reads.fetch_add(1, Ordering::Relaxed);
			let start = usize::try_from(offset).unwrap_or(self.data.len());
			if start >= self.data.len() {
				return Ok(0);
			}
			let n = buf.len().min(self.data.len() - start);
			buf[..n].copy_from_slice(&self.data[start..start + n]);
			Ok(n)
		}
	}

	#[test]
	fn head_fast_path_avoids_backend_reads() {
		let data: Vec<u8> = (0..16_384).map(|i| (i % 251) as u8).collect();
		let head: Arc<[u8]> = Arc::from(&data[..128]);
		let reader = Arc::new(CountingReader {
			data:  data.clone(),
			ext:   Some("mp4".to_string()),
			reads: AtomicUsize::new(0),
		});
		let stream = StreamSource::with_cache_config(reader.clone(), head, 4096, 4);
		let mut cursor = stream.open_cursor(CancelToken::never());
		let mut buf = [0u8; 64];
		cursor.read_exact(&mut buf).expect("head read");
		assert_eq!(&buf[..], &data[..64]);
		assert_eq!(reader.reads.load(Ordering::Relaxed), 0);
	}

	#[test]
	fn seek_tail_cross_chunk_and_cache_hit() {
		let data: Vec<u8> = (0..20_000).map(|i| ((i * 7) % 256) as u8).collect();
		let reader = Arc::new(CountingReader {
			data:  data.clone(),
			ext:   Some("MP4".to_string()),
			reads: AtomicUsize::new(0),
		});
		let stream = StreamSource::with_cache_config(reader.clone(), Arc::from(&[][..]), 4096, 4);
		assert_eq!(stream.extension(), Some("mp4"));

		let mut cursor = stream.open_cursor(CancelToken::never());
		// Seek to tail (e.g. moov atom at EOF).
		assert_eq!(cursor.seek(SeekFrom::End(-100)).expect("seek end"), 19_900);
		let mut tail = vec![0u8; 100];
		cursor.read_exact(&mut tail).expect("read tail");
		assert_eq!(tail, data[19_900..]);
		assert_eq!(reader.reads.load(Ordering::Relaxed), 1);

		// Cross-chunk read across boundary 4096.
		cursor.seek(SeekFrom::Start(4000)).expect("seek start");
		let mut span = vec![0u8; 256];
		cursor.read_exact(&mut span).expect("read cross-chunk");
		assert_eq!(span, data[4000..4256]);
		assert_eq!(reader.reads.load(Ordering::Relaxed), 3);

		// Second cursor hits the shared cache with zero additional backend reads.
		let mut cursor2 = stream.open_cursor(CancelToken::never());
		cursor2.seek(SeekFrom::Start(4050)).expect("seek cursor2");
		let mut span2 = vec![0u8; 128];
		cursor2.read_exact(&mut span2).expect("cached read");
		assert_eq!(span2, data[4050..4178]);
		assert_eq!(reader.reads.load(Ordering::Relaxed), 3);
	}

	#[test]
	fn cancel_guard_interrupts_cursor_reads() {
		let data = vec![42u8; 8192];
		let reader = Arc::new(CountingReader { data, ext: None, reads: AtomicUsize::new(0) });
		let stream = StreamSource::with_cache_config(reader, Arc::from(&[][..]), 4096, 2);
		let (guard, token) = CancelToken::pair();
		let mut cursor = stream.open_cursor(token);
		drop(guard);
		let mut buf = [0u8; 16];
		let err = cursor.read(&mut buf).expect_err("cancelled read must fail");
		assert_eq!(err.kind(), io::ErrorKind::Interrupted);
	}
}
