//! Age- and size-bounded bitmap cache for custom procedural painters.

use stencil_hash::HashMap;

use crate::gfx;

/// Builds without use after which a mask is idle: released once idle masks
/// outgrow [`IDLE_BYTES`].
const MAX_AGE: u64 = 300;
/// Builds without use after which a mask is released (a minute of 120 Hz
/// builds): painters out of sight for a while (a pane in another tab, a
/// composer's other rest position) find their rasters again when they return.
const MAX_IDLE_AGE: u64 = 7200;
/// Texel bytes of idle masks kept; the least recently used go first beyond
/// this, down to three quarters of it.
const IDLE_BYTES: usize = if cfg!(target_os = "linux") { 16 << 20 } else { 32 << 20 };
/// Most masks kept; the least recently used go first beyond this. Room for
/// a dozen Spindle marks at two rest positions each and the scales a pop
/// passes through (144 frames apiece), beside terminal glyph masks.
const MAX_ENTRIES: usize = 8192;

/// One uploaded mask.
struct Entry {
	/// The renderer image.
	id:    gfx::ImageId,
	/// The build that last used it.
	used:  u64,
	/// Its texels' size in bytes.
	bytes: usize,
}

/// Uploaded masks keyed by `(painter key, pixel size, color)`.
///
/// A8 masks and premultiplied RGBA rasters share one cache and one eviction
/// policy. Masks are pure functions of their key, so eviction only bounds
/// memory.
#[derive(Default)]
pub struct MaskCache {
	entries: HashMap<(u64, [u32; 2], bool), Entry>,
	/// `(last use, bytes)` of masks, reused by eviction.
	ages:    Vec<(u64, usize)>,
	/// Premultiplied RGBA raster buffer, reused across misses.
	pixels:  Vec<u8>,
	/// Upload buffer (an A8 raster's alpha channel), reused across misses.
	alpha:   Vec<u8>,
}

impl MaskCache {
	/// The cached mask for `(key, size)`, or rasterizes it with `draw` into a
	/// cleared pixmap and uploads its alpha channel.
	pub fn get_or_insert(
		&mut self,
		key: u64,
		size: [u32; 2],
		frame: u64,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		draw: &dyn Fn(&mut tiny_skia::PixmapMut<'_>),
	) -> Option<gfx::ImageId> {
		self.raster(key, size, false, frame, gpu, renderer, draw)
	}

	/// Like [`Self::get_or_insert`] but keeps the full premultiplied RGBA
	/// pixmap instead of its alpha channel.
	pub fn get_or_insert_color(
		&mut self,
		key: u64,
		size: [u32; 2],
		frame: u64,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		draw: &dyn Fn(&mut tiny_skia::PixmapMut<'_>),
	) -> Option<gfx::ImageId> {
		self.raster(key, size, true, frame, gpu, renderer, draw)
	}

	/// Shared lookup-or-rasterize for both formats.
	fn raster(
		&mut self,
		key: u64,
		size: [u32; 2],
		color: bool,
		frame: u64,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		draw: &dyn Fn(&mut tiny_skia::PixmapMut<'_>),
	) -> Option<gfx::ImageId> {
		if let Some(entry) = self.entries.get_mut(&(key, size, color)) {
			entry.used = frame;
			return Some(entry.id);
		}
		let id = self.upload(size, color, gpu, renderer, draw)?;
		let bytes = size[0] as usize * size[1] as usize * if color { 4 } else { 1 };
		self
			.entries
			.insert((key, size, color), Entry { id, used: frame, bytes });
		Some(id)
	}

	/// Rasterizes `draw` into a cleared `size` pixmap and uploads it:
	/// premultiplied RGBA when `color`, else its alpha channel.
	fn upload(
		&mut self,
		size: [u32; 2],
		color: bool,
		gpu: &gfx::Gpu,
		renderer: &mut gfx::Renderer,
		draw: &dyn Fn(&mut tiny_skia::PixmapMut<'_>),
	) -> Option<gfx::ImageId> {
		let len = size[0] as usize * size[1] as usize * 4;
		self.pixels.clear();
		self.pixels.resize(len, 0);
		draw(&mut tiny_skia::PixmapMut::from_bytes(&mut self.pixels, size[0], size[1])?);
		let (format, bytes) = if color {
			(gfx::ImageFormat::Rgba8Premul, std::mem::take(&mut self.pixels))
		} else {
			let mut alpha = std::mem::take(&mut self.alpha);
			alpha.clear();
			alpha.extend(self.pixels.as_chunks::<4>().0.iter().map(|p| p[3]));
			(gfx::ImageFormat::A8, alpha)
		};
		let data = gfx::ImageData { width: size[0], height: size[1], format, bytes };
		let id = renderer.upload_image(gpu, &data);
		// The buffers come back for the next miss.
		if color {
			self.pixels = data.bytes;
		} else {
			self.alpha = data.bytes;
		}
		Some(id)
	}

	/// Releases masks unused for [`MAX_IDLE_AGE`] builds, then the least
	/// recently used idle ones beyond [`IDLE_BYTES`], then the least recently
	/// used beyond the count cap.
	pub fn evict(&mut self, renderer: &mut gfx::Renderer, frame: u64) {
		let mut idle = 0;
		self.entries.retain(|_, entry| {
			let keep = entry.used + MAX_IDLE_AGE >= frame;
			if !keep {
				renderer.remove_image(entry.id);
			} else if entry.used + MAX_AGE < frame {
				idle += entry.bytes;
			}
			keep
		});
		if idle > IDLE_BYTES {
			self.ages.clear();
			self.ages.extend(
				self
					.entries
					.values()
					.filter(|entry| entry.used + MAX_AGE < frame)
					.map(|entry| (entry.used, entry.bytes)),
			);
			self.ages.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
			let mut kept = 0;
			// The most recent use whose mask no longer fits: it and older go.
			let cutoff = self.ages.iter().find_map(|&(used, bytes)| {
				kept += bytes;
				(kept > IDLE_BYTES / 4 * 3).then_some(used)
			});
			if let Some(cutoff) = cutoff {
				self.release_through(renderer, cutoff);
			}
		}
		if self.entries.len() > MAX_ENTRIES {
			self.ages.clear();
			self
				.ages
				.extend(self.entries.values().map(|entry| (entry.used, entry.bytes)));
			self.ages.sort_unstable_by_key(|&(used, _)| used);
			let cutoff = self.ages[self.entries.len() - MAX_ENTRIES - 1].0;
			self.release_through(renderer, cutoff);
		}
	}

	/// Releases the masks last used at build `cutoff` or before.
	fn release_through(&mut self, renderer: &mut gfx::Renderer, cutoff: u64) {
		self.entries.retain(|_, entry| {
			let keep = entry.used > cutoff;
			if !keep {
				renderer.remove_image(entry.id);
			}
			keep
		});
	}
}
