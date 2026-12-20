//! Hardware or system software AVC decoding on the portable video worker.
//! A YUV image reader exposes the actual row and pixel strides, unlike raw
//! codec output buffers whose chroma layout can be vendor-specific.

use std::{collections::VecDeque, time::Duration};

use ndk::media::{
	image_reader::{AcquireResult, Image, ImageFormat, ImageReader},
	media_codec::{
		DequeuedInputBufferResult as Input, DequeuedOutputBufferInfoResult as Output, MediaCodec,
		MediaCodecDirection, MediaFormat,
	},
};
use symphonia::core::codecs::video::{
	VideoCodecParameters, well_known::extra_data::VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
};

use super::{AvError, Result, RgbaFrame, admit_dimensions, avc, yuv420_8bit_to_rgba8};

const EOS: u32 = 4; // AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM
const WAIT: Duration = Duration::from_secs(2);

fn error(e: impl std::fmt::Display) -> AvError {
	AvError::Decode(format!("Android AVC: {e}"))
}

pub(super) struct Decoder {
	// Release the codec before its output surface.
	codec:       MediaCodec,
	reader:      ImageReader,
	ready:       flume::Receiver<()>,
	length_size: usize,
	bt709:       bool,
	full_range:  bool,
	finishing:   bool,
	ended:       bool,
	frames:      VecDeque<RgbaFrame>,
}

impl Decoder {
	pub fn new(params: &VideoCodecParameters) -> Result<Self> {
		let width = u32::from(params.width.unwrap_or_default());
		let height = u32::from(params.height.unwrap_or_default());
		admit_dimensions(width, height)?;
		let config = params
			.extra_data
			.iter()
			.find(|entry| entry.id == VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG)
			.and_then(|entry| avc::Config::parse(&entry.data))
			.ok_or_else(|| error("missing or malformed AVC configuration"))?;
		let mut format = MediaFormat::new();
		format.set_str("mime", "video/avc");
		format.set_i32("width", width as i32);
		format.set_i32("height", height as i32);
		if !config.sps.is_empty() {
			format.set_buffer("csd-0", &config.sps);
		}
		if !config.pps.is_empty() {
			format.set_buffer("csd-1", &config.pps);
		}
		let mut reader = ImageReader::new(width as i32, height as i32, ImageFormat::YUV_420_888, 2)
			.map_err(error)?;
		let (tx, ready) = flume::bounded(1);
		reader
			.set_image_listener(Box::new(move |_: &ImageReader| {
				let _ = tx.try_send(());
			}))
			.map_err(error)?;
		let window = reader.window().map_err(error)?;
		// Prefer Google's Codec2 software AVC decoder when rendering into a
		// CPU-readable `YUV_420_888` `AImageReader`: vendor hardware decoders
		// such as Qualcomm `c2.qti.avc.decoder` override `YUV_420_888` to an
		// opaque tiled format (`0x7fa30c06` / Venus) whose `AImage_getPlaneData`
		// returns a null/empty plane and aborts inside `ndk::Image::plane_data`.
		let codec = MediaCodec::from_codec_name("c2.android.avc.decoder")
			.or_else(|| MediaCodec::from_decoder_type("video/avc"))
			.ok_or_else(|| error("no AVC decoder installed"))?;
		codec
			.configure(&format, Some(&window), MediaCodecDirection::Decoder)
			.map_err(error)?;
		codec.start().map_err(error)?;
		Ok(Self {
			codec,
			reader,
			ready,
			length_size: config.length_size,
			bt709: height >= 720,
			full_range: false,
			finishing: false,
			ended: false,
			frames: VecDeque::new(),
		})
	}

	pub fn reset(&mut self) -> Result<()> {
		self.codec.flush().map_err(error)?;
		self.frames.clear();
		self.finishing = false;
		self.ended = false;
		Ok(())
	}

	pub fn decode_packet(&mut self, data: &[u8], pts_secs: f64) -> Result<Option<RgbaFrame>> {
		self.queue(data, (pts_secs * 1e6).round() as u64, 0)?;
		if self.frames.is_empty() {
			self.receive(Duration::ZERO)?;
		}
		Ok(self.frames.pop_front())
	}

	pub fn drain(&mut self) -> Result<Option<RgbaFrame>> {
		if !self.finishing {
			self.queue(&[], 0, EOS)?;
			self.finishing = true;
		}
		while !self.ended && self.frames.is_empty() {
			self.receive(WAIT)?;
		}
		Ok(self.frames.pop_front())
	}

	fn queue(&mut self, data: &[u8], pts: u64, flags: u32) -> Result<()> {
		// An output buffer may need releasing before another input is available.
		let start = std::time::Instant::now();
		loop {
			match self
				.codec
				.dequeue_input_buffer(Duration::from_millis(1))
				.map_err(error)?
			{
				Input::Buffer(mut buffer) => {
					let len = avc::write_sample(data, self.length_size, buffer.buffer_mut())
						.ok_or_else(|| error("invalid or oversized AVC sample"))?;
					return self
						.codec
						.queue_input_buffer(buffer, 0, len, pts, flags)
						.map_err(error);
				},
				Input::TryAgainLater => {},
			}
			if start.elapsed() >= WAIT {
				return Err(error("decoder stalled waiting for input space"));
			}
			self.receive(Duration::ZERO)?;
		}
	}

	fn receive(&mut self, timeout: Duration) -> Result<()> {
		loop {
			match self.codec.dequeue_output_buffer(timeout).map_err(error)? {
				Output::TryAgainLater if timeout.is_zero() => return Ok(()),
				Output::TryAgainLater => return Err(error("decoder stalled draining output")),
				Output::OutputBuffersChanged => {},
				Output::OutputFormatChanged => {
					let format = self.codec.output_format();
					self.full_range = format.i32("color-range") == Some(1);
					if let Some(standard) = format.i32("color-standard") {
						self.bt709 = standard == 1;
					}
				},
				Output::Buffer(buffer) => {
					let info = *buffer.info();
					self.ended = info.flags() & EOS != 0;
					let render = info.size() > 0;
					self
						.codec
						.release_output_buffer(buffer, render)
						.map_err(error)?;
					if render {
						self.ready.recv_timeout(WAIT).map_err(error)?;
						let AcquireResult::Image(image) =
							self.reader.acquire_next_image().map_err(error)?
						else {
							return Err(error("decoder output image unavailable"));
						};
						let pts = info.presentation_time_us() as f64 / 1e6;
						self
							.frames
							.push_back(frame(&image, pts, self.bt709, self.full_range)?);
					}
					return Ok(());
				},
			}
		}
	}
}

fn frame(image: &Image, pts_secs: f64, bt709: bool, full: bool) -> Result<RgbaFrame> {
	// Refuse non-linear / vendor-overridden buffer formats (e.g. Qualcomm
	// 0x7fa30c06) before touching `Image::plane_data`, which can panic in
	// `ndk` if `AImage_getPlaneData` returns a null pointer or negative length.
	let fmt = image.format().map_err(error)?;
	if fmt != ImageFormat::YUV_420_888 {
		return Err(error(format!("unsupported image format {fmt:?}")));
	}
	let planes = image.number_of_planes().map_err(error)?;
	if planes < 3 {
		return Err(error(format!("expected 3 YUV planes, got {planes}")));
	}
	let crop = image.crop_rect().map_err(error)?;
	let width = (crop.right - crop.left) as u32;
	let height = (crop.bottom - crop.top) as u32;
	admit_dimensions(width, height)?;
	let uv_pixel = image.plane_pixel_stride(1).map_err(error)? as usize;
	let origin = (crop.left as usize, crop.top as usize);
	let (y, ys) = plane(image, 0, origin, 1, 1)?;
	let (u, us) = plane(image, 1, origin, 2, uv_pixel)?;
	let (v, vs) = plane(image, 2, origin, 2, uv_pixel)?;
	let pixels = yuv420_8bit_to_rgba8(
		width as usize,
		height as usize,
		uv_pixel,
		bt709,
		full,
		y,
		ys,
		u,
		us,
		v,
		vs,
	)?;
	Ok(RgbaFrame { width, height, pixels: pixels.into(), pts_secs })
}

/// Plane `index` of `image` from the crop's `origin` (`sub`: its chroma
/// subsampling, `pixel`: bytes between its samples), and its row stride.
fn plane(
	image: &Image,
	index: i32,
	(left, top): (usize, usize),
	sub: usize,
	pixel: usize,
) -> Result<(&[u8], usize)> {
	let stride = image.plane_row_stride(index).map_err(error)? as usize;
	let start = (top / sub) * stride + (left / sub) * pixel;
	let bytes = image
		.plane_data(index)
		.map_err(error)?
		.get(start..)
		.ok_or_else(|| error("invalid crop"))?;
	Ok((bytes, stride))
}
