//! [`RenderOptions`]: the user-facing rendering settings, applied by
//! [`Renderer::set_options`](crate::Renderer::set_options) (edges, MSAA)
//! and [`Surface::set_options`](crate::Surface::set_options) (presentation),
//! plus the renderer's fragment canvas cache policy.

use std::time::Duration;

/// How a [`Renderer`](crate::Renderer) rasterizes and a
/// [`Surface`](crate::Surface) presents.
///
/// Edges are anti-aliased analytically: every shape's coverage comes from
/// its signed distance, a one-device-px ramp across the edge. MSAA adds
/// hardware samples on top: shapes are shaded per sample (with a ramp
/// narrowed to the sample spacing), which resolves thin strokes, small
/// radii and dash ends more exactly; glyphs and images are read once per
/// pixel either way.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RenderOptions {
	/// Anti-aliased shape edges; off draws hard edges (smoothed only by
	/// MSAA's samples, when on). Glyph masks keep their own smoothing.
	pub antialias:             bool,
	/// MSAA samples per pixel: 1 (off), 2, 4 or 8, lowered to the largest
	/// count the GPU supports ([`crate::Renderer::samples`]).
	pub msaa:                  u32,
	/// Most frames a second the window draws (`None`: every display refresh).
	/// The window driver has the host run frames on every n-th refresh; the
	/// renderer and surface ignore it.
	pub max_fps:               Option<u32>,
	/// Presents on the display's refresh (no tearing); off presents at once,
	/// where the surface offers that.
	pub vsync:                 bool,
	/// Frames run on the display's refresh; off, the host runs the next
	/// wanted frame as soon as the last one returned, so a window draws as
	/// fast as it can (benchmarks, profiling; macOS and X11, other hosts
	/// stay paced). `max_fps` still caps it. The window driver reads it;
	/// the renderer and surface ignore it.
	pub paced:                 bool,
	/// Frames the swapchain may queue ahead of the display (1–3): fewer
	/// shortens input-to-photon latency, more smooths heavy frames.
	pub frame_latency:         u32,
	/// Most resident texel bytes the canvases of fragments the last window
	/// frame did not draw keep between them: a pane switched back to finds
	/// its canvas warm. Beyond it the least recently drawn are dropped.
	/// Every renderer (window) has its own, so it stays small: a few hidden
	/// panes of a large window (64 MiB). While the drawn canvases hold more,
	/// the hidden ones keep as much as they do, so a whole screen switched
	/// away from (another tab) stays warm; [`Self::fragment_retain_age`]
	/// still lets go of it.
	pub fragment_retain_bytes: u64,
	/// Wall time a canvas no window frame drew is kept at most, also while
	/// no frame runs
	/// ([`Renderer::trim_fragments`](crate::Renderer::trim_fragments)),
	/// so hidden tabs and fragments gone for good do not hold their targets.
	/// The tradeoff: a pane shown again after longer re-renders in full on
	/// its first frame back (a few ms), where a warm canvas would have drawn
	/// only what changed (30 s).
	pub fragment_retain_age:   Duration,
	/// Most planning threads a renderer hands a level's fragment canvases
	/// to, at most one less than the available parallelism and at least one
	/// (4). Fixed once the renderer's first parallel level starts them: a
	/// change after that takes effect on the next renderer.
	pub planner_lanes:         usize,
}

impl Default for RenderOptions {
	fn default() -> Self {
		Self {
			antialias:             true,
			msaa:                  1,
			max_fps:               None,
			vsync:                 true,
			paced:                 true,
			frame_latency:         2,
			fragment_retain_bytes: if cfg!(target_os = "linux") { 32 << 20 } else { 64 << 20 },
			fragment_retain_age:   if cfg!(target_os = "linux") {
				Duration::from_secs(15)
			} else {
				Duration::from_secs(30)
			},
			planner_lanes:         4,
		}
	}
}
