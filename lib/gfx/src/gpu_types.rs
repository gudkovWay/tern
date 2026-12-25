//! `#[repr(C)]` mirrors of the WGSL structs in `shaders/`.

use bytemuck::{Pod, Zeroable};
use stencil_color::PremulRgba;
use stencil_math::{Mat4, Rect, Size, Vec2};

/// Sentinel for "no index" in `u32` fields (no gradient, no clip, no extra
/// data).
pub const NONE: u32 = u32::MAX;

/// Primitive kinds understood by `fs_prim`.
pub mod kind {
	/// Rounded rect fill, ring or border.
	pub const RRECT: u32 = 0;
	/// Outer or inset box shadow.
	pub const SHADOW: u32 = 1;
	/// A8 glyph from the mono atlas.
	pub const GLYPH: u32 = 2;
	/// Premultiplied RGBA glyph from the color atlas.
	pub const GLYPH_COLOR: u32 = 3;
	/// Image texture (group 1) in a rounded rect.
	pub const IMAGE: u32 = 4;
	/// A8 coverage texture (group 1) times paint.
	pub const MASK: u32 = 5;
	/// One tile of a polyline stroke.
	pub const STROKE: u32 = 6;
	/// Analytic smooth-union shape.
	pub const SHAPE: u32 = 7;
	pub const GLYPH_EFFECT: u32 = 8;
	pub const GLYPH_COLOR_EFFECT: u32 = 9;
	/// Binned retained path fill or expanded stroke.
	pub const PATH: u32 = 10;

	/// The bits of [`Prim::kind`](super::Prim::kind) naming the kind. The
	/// bits above carry the corner exponent of the prim's `rect`/`r0`/`r1`
	/// ([`corners`]) for the kinds that draw a rounded rect (`RRECT`,
	/// `SHADOW`, `IMAGE`); zero there is round.
	pub const BITS: u32 = 0xffff;

	/// Fixed-point steps per unit of the exponent above 2 in the high bits.
	const EXPONENT_STEPS: f32 = 8192.0;

	/// `kind` with the drawn corner exponent `n` (2..=8) in its high bits;
	/// `prim_exponent` in `prim.wgsl` reads it back.
	pub fn corners(kind: u32, n: f32) -> u32 {
		let code = ((n - 2.0).clamp(0.0, 6.0) * EXPONENT_STEPS).round() as u32;
		kind | (code << 16)
	}
}

/// Filter pass modes understood by `fs_filter`.
pub mod fmode {
	/// Texel copy (surface blit).
	pub const COPY: u32 = 0;
	/// Bilinear resample (down/upsampling).
	pub const RESAMPLE: u32 = 1;
	/// One direction of a separable Gaussian.
	pub const BLUR: u32 = 2;
	/// Color matrix on unpremultiplied values.
	pub const MATRIX: u32 = 3;
	/// Backdrop region extraction with mirrored margins.
	pub const EXTRACT: u32 = 4;
	/// Source over the tinted, offset alpha of the auxiliary texture.
	pub const SHADOW: u32 = 5;
	/// Three-channel displacement map.
	pub const DISPLACE: u32 = 7;
	/// Constant color (clearing scissored damage).
	pub const FILL: u32 = 8;
	/// Premultiplied sRGB luminance as mask alpha.
	pub const LUMINANCE_TO_ALPHA: u32 = 15;
	/// Texel copy into an inset surface; v0.xy is the target origin.
	pub const COPY_OFFSET: u32 = 18;
	/// A registered filter's pass ([`crate::Filter::Custom`]), drawn by its
	/// own pipeline; `fs_filter` has no case for it.
	pub const CUSTOM: u32 = 19;
	/// Backdrop statistics of a source region into two texels of a sense row
	/// ([`crate::sense`]).
	pub const SENSE: u32 = 20;
	/// Vibrant ink ([`crate::Vibrancy`]): the source's alpha times the
	/// biased backdrop read from the auxiliary texture.
	pub const VIBRANT: u32 = 21;
}

/// Per-pass uniforms for the primitive and composite pipelines (256-byte
/// slots).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Pod, Zeroable)]
pub struct Globals {
	/// Logical px at the target's top-left texel.
	pub origin:   Vec2,
	/// Target extent in device px.
	pub size:     Size,
	/// Device px per logical px.
	pub scale:    f32,
	/// Edge coverage ramp slope per device px (`edge_cov` in
	/// `common.wgsl`; [`crate::Renderer::set_options`]).
	pub edge:     f32,
	/// Device-pixel offset of the content viewport (or blend snapshot).
	pub viewport: Vec2,
}

/// One instance of the primitive uber-shader (128 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Pod, Zeroable)]
pub struct Prim {
	/// Quad to rasterize (x, y, w, h), surface logical px.
	pub quad:  Rect,
	/// Shape rect.
	pub rect:  Rect,
	/// Radii tl.xy, tr.xy.
	pub r0:    [f32; 4],
	/// Radii br.xy, bl.xy.
	pub r1:    [f32; 4],
	/// Kind-specific parameters.
	pub p0:    [f32; 4],
	/// Kind-specific parameters.
	pub p1:    [f32; 4],
	/// Solid color, or raw `(repeat_x, repeat_y, gap_x, gap_y)` lanes for a
	/// tiled image.
	pub color: PremulRgba,
	/// One of [`kind`], with the corner exponent in the high bits for the
	/// rounded-rect kinds ([`kind::corners`]).
	pub kind:  u32,
	/// Data index of a gradient, or [`NONE`] for `color`.
	pub paint: u32,
	/// Data index of the clip, or [`NONE`].
	pub clip:  u32,
	/// Kind-specific data index.
	pub extra: u32,
}

/// One layer or backdrop composite instance (192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Pod, Zeroable)]
pub struct Comp {
	/// Local px to parent logical px (column-major 4x4).
	pub m:      Mat4,
	/// Local quad to rasterize.
	pub quad:   Rect,
	/// Modes 0 and 2: local rect the texture's used extent covers (2 masks
	/// the destination). Modes 1 and 3: parent device rect of a backdrop
	/// texture (3 clears what the backdrop composite replaces).
	pub src:    Rect,
	/// Coverage shape (local); `w <= 0` means none.
	pub shape:  Rect,
	/// Shape radii tl.xy, tr.xy, round (or a shape-set sample index and
	/// clip: superellipse corners take that form). Standalone images instead
	/// store the two device-pixel steps in original image texels.
	pub sr0:    [f32; 4],
	/// Shape radii br.xy, bl.xy. For standalone images: the surface origin
	/// and the guarded tile origin, both in original image texels.
	pub sr1:    [f32; 4],
	/// Mask geometry (local): linear `x0 y0 x1 y1` or radial `cx cy rx ry`.
	pub mask:   [f32; 4],
	/// Opacity, mode, bitcast u32 clip data index (`NONE` if absent), mask kind
	/// (0 none, 1 linear, 2 radial, 3 conic) or `-1 - sampling` for standalone
	/// images, including linear sampling (0).
	pub params: [f32; 4],
	/// Used-extent / texture-size ratio (xy), mask stop data index, mask stop
	/// count.
	pub extra:  [f32; 4],
}

/// Uniforms for one filter pass (exactly one 256-byte slot).
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct FParams {
	/// One of [`fmode`].
	pub mode:  u32,
	/// Mode-specific integer (blur radius, a registered pass's index).
	pub n:     i32,
	/// Mode-specific flags.
	pub flags: u32,
	/// Data row of a registered pass's shape ([`NONE`] without one).
	pub row:   u32,
	/// Mode-specific vectors.
	pub v:     [[f32; 4]; 15],
}

impl FParams {
	/// Zeroed parameters for `mode`.
	pub const fn new(mode: u32) -> Self {
		Self { mode, n: 0, flags: 0, row: 0, v: [[0.0; 4]; 15] }
	}
}

/// Flags of [`TurbulenceParams::flags`].
pub mod turbulence {
	/// Accumulate signed noise instead of absolute values.
	pub const FRACTAL: u32 = 1;
	/// Repeat seamlessly across a nonempty tile.
	pub const STITCH: u32 = 2;
	/// The noise is in linear RGB.
	pub const LINEAR: u32 = 4;
	/// A color matrix follows.
	pub const MATRIX: u32 = 8;
	/// The color matrix runs in linearRGB.
	pub const MATRIX_LINEAR: u32 = 16;
}

/// Uniforms of `shaders/turbulence.wgsl` for one [`crate::Turbulence`] tile.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct TurbulenceParams {
	/// Device px from the source origin to the target's top-left texel corner.
	pub offset:    Vec2,
	/// Device px per user unit.
	pub scale:     f32,
	/// Octaves to sum.
	pub octaves:   u32,
	/// Base frequency (stitch-adjusted when stitching).
	pub freq:      Vec2,
	/// Skia's stitch data: the stitch tile's lattice width and height.
	pub stitch:    Vec2,
	/// [`turbulence`] flags.
	pub flags:     u32,
	/// Padding.
	pub pad:       [u32; 3],
	/// Color matrix columns, multiplying straight RGBA.
	pub matrix:    [[f32; 4]; 4],
	/// Color matrix offsets.
	pub bias:      [f32; 4],
	/// Skia's lattice permutation, four bytes per word (little-endian).
	pub selector:  [[u32; 4]; 16],
	/// Skia's gradients, channel-major: x and y as 16-bit fixed point,
	/// x in the low half of each word.
	pub gradients: [[u32; 4]; 256],
}

const _: () = assert!(size_of::<Prim>() == 128);
const _: () = assert!(size_of::<Comp>() == 192);
const _: () = assert!(size_of::<Globals>() == 32);
const _: () = assert!(size_of::<FParams>() == 256);
const _: () = assert!(size_of::<TurbulenceParams>() == 4480);

#[cfg(all(test, not(target_arch = "wasm32")))]
mod layout_tests {
	use std::{
		collections::BTreeSet,
		mem::{offset_of, size_of},
	};

	use naga::{
		AddressSpace, ArraySize, Handle, Module, Scalar, Type, TypeInner, VectorSize,
		front::wgsl,
		valid::{Capabilities, ValidationFlags, Validator},
	};

	use super::{Comp, FParams, Globals, Prim, TurbulenceParams};
	use crate::limits;

	const F32: Scalar = Scalar::F32;
	const U32: Scalar = Scalar::U32;
	const I32: Scalar = Scalar::I32;

	#[derive(Clone, Debug, PartialEq, Eq)]
	enum WgslType {
		Scalar(Scalar),
		Vector { size: u8, scalar: Scalar },
		Matrix { columns: u8, rows: u8, scalar: Scalar },
		Array { elem: Box<Self>, len: u32, stride: u32 },
	}

	impl WgslType {
		const fn f32() -> Self {
			Self::Scalar(F32)
		}

		const fn u32() -> Self {
			Self::Scalar(U32)
		}

		const fn i32() -> Self {
			Self::Scalar(I32)
		}

		const fn vec2f() -> Self {
			Self::Vector { size: 2, scalar: F32 }
		}

		const fn vec4f() -> Self {
			Self::Vector { size: 4, scalar: F32 }
		}

		const fn vec4u() -> Self {
			Self::Vector { size: 4, scalar: U32 }
		}

		const fn mat4x4f() -> Self {
			Self::Matrix { columns: 4, rows: 4, scalar: F32 }
		}

		fn array(elem: Self, len: u32, stride: u32) -> Self {
			Self::Array { elem: Box::new(elem), len, stride }
		}
	}

	struct FieldSpec {
		name:   &'static str,
		offset: usize,
		size:   usize,
		ty:     WgslType,
	}

	const fn vector_len(size: VectorSize) -> u8 {
		match size {
			VectorSize::Bi => 2,
			VectorSize::Tri => 3,
			VectorSize::Quad => 4,
		}
	}

	fn parse_and_validate(name: &str, src: &str) -> Module {
		let module = wgsl::parse_str(src)
			.unwrap_or_else(|e| panic!("{name}: WGSL parse failed:\n{}", e.emit_to_string(src)));
		Validator::new(ValidationFlags::all(), Capabilities::default())
			.validate(&module)
			.unwrap_or_else(|e| panic!("{name}: WGSL validation failed:\n{}", e.emit_to_string(src)));
		module
	}

	fn describe_type(module: &Module, handle: Handle<Type>) -> Result<(WgslType, usize), String> {
		let inner = &module.types[handle].inner;
		let byte_size = inner.size(module.to_ctx()) as usize;
		let described = match *inner {
			TypeInner::Scalar(scalar) => WgslType::Scalar(scalar),
			TypeInner::Vector { size, scalar } => WgslType::Vector { size: vector_len(size), scalar },
			TypeInner::Matrix { columns, rows, scalar } => {
				WgslType::Matrix { columns: vector_len(columns), rows: vector_len(rows), scalar }
			},
			TypeInner::Array { base, size: ArraySize::Constant(len), stride } => {
				let (elem, _) = describe_type(module, base)?;
				WgslType::Array { elem: Box::new(elem), len: len.get(), stride }
			},
			ref other => return Err(format!("unsupported WGSL field type: {other:?}")),
		};
		Ok((described, byte_size))
	}

	fn find_struct<'a>(
		module: &'a Module,
		name: &str,
	) -> Result<(Handle<Type>, &'a [naga::StructMember], u32), String> {
		for (handle, ty) in module.types.iter() {
			if ty.name.as_deref() == Some(name)
				&& let TypeInner::Struct { members, span } = &ty.inner
			{
				return Ok((handle, members.as_slice(), *span));
			}
		}
		Err(format!("struct `{name}` not found in WGSL module"))
	}

	fn find_storage_array_stride(module: &Module, struct_handle: Handle<Type>) -> Option<u32> {
		for (_, global) in module.global_variables.iter() {
			if !matches!(global.space, AddressSpace::Storage { .. }) {
				continue;
			}
			if let TypeInner::Array { base, stride, .. } = module.types[global.ty].inner
				&& base == struct_handle
			{
				return Some(stride);
			}
		}
		None
	}

	fn check_struct_layout(
		shader: &str,
		module: &Module,
		wgsl_struct: &str,
		expected: &[FieldSpec],
		rust_size: usize,
		expected_storage_stride: Option<usize>,
	) -> Result<(), String> {
		let (struct_handle, members, span) = find_struct(module, wgsl_struct)?;
		if span as usize != rust_size {
			return Err(format!(
				"{shader} `{wgsl_struct}` size mismatch: WGSL span = {span}, Rust size = {rust_size}"
			));
		}
		if let Some(expected_stride) = expected_storage_stride {
			let actual_stride = find_storage_array_stride(module, struct_handle).ok_or_else(|| {
				format!("{shader} `{wgsl_struct}`: no `var<storage>` array binding found")
			})?;
			if actual_stride as usize != expected_stride {
				return Err(format!(
					"{shader} `{wgsl_struct}` storage array stride mismatch: WGSL = {actual_stride}, \
					 Rust = {expected_stride}"
				));
			}
		}
		if members.len() != expected.len() {
			return Err(format!(
				"{shader} `{wgsl_struct}` member count mismatch: WGSL = {}, Rust = {}",
				members.len(),
				expected.len()
			));
		}
		for (index, (member, spec)) in members.iter().zip(expected).enumerate() {
			let wgsl_name = member.name.as_deref().unwrap_or("<unnamed>");
			if wgsl_name != spec.name {
				return Err(format!(
					"{shader} `{wgsl_struct}` member #{index} name/order mismatch: WGSL = \
					 `{wgsl_name}`, Rust = `{}`",
					spec.name
				));
			}
			if member.offset as usize != spec.offset {
				return Err(format!(
					"{shader} `{wgsl_struct}.{wgsl_name}` offset mismatch: WGSL = {}, Rust = {}",
					member.offset, spec.offset
				));
			}
			let (wgsl_ty, wgsl_size) = describe_type(module, member.ty)?;
			if wgsl_size != spec.size {
				return Err(format!(
					"{shader} `{wgsl_struct}.{wgsl_name}` size mismatch: WGSL = {wgsl_size}, Rust = {}",
					spec.size
				));
			}
			if wgsl_ty != spec.ty {
				return Err(format!(
					"{shader} `{wgsl_struct}.{wgsl_name}` type mismatch: WGSL = {wgsl_ty:?}, Rust = \
					 {:?}",
					spec.ty
				));
			}
		}
		Ok(())
	}

	fn host_bound_struct_names(module: &Module) -> BTreeSet<String> {
		let mut names = BTreeSet::new();
		for (_, global) in module.global_variables.iter() {
			if !matches!(global.space, AddressSpace::Uniform | AddressSpace::Storage { .. }) {
				continue;
			}
			let mut cursor = global.ty;
			while let TypeInner::Array { base, .. } = module.types[cursor].inner {
				cursor = base;
			}
			if matches!(module.types[cursor].inner, TypeInner::Struct { .. })
				&& let Some(name) = &module.types[cursor].name
			{
				names.insert(name.clone());
			}
		}
		names
	}

	fn prim_module() -> Module {
		let caps = limits::wgsl();
		let src = format!(
			"{caps}{}\n{}\n{}\n{}\n{}\n{}",
			include_str!("shaders/shape_math.wgsl"),
			include_str!("shaders/shape_data.wgsl"),
			include_str!("shaders/common.wgsl"),
			include_str!("shaders/prim.wgsl"),
			include_str!("shaders/prim_paint.wgsl"),
			include_str!("shaders/path_stored.wgsl"),
		)
		.replace("SAMPLING", "center");
		parse_and_validate("prim", &src)
	}

	fn composite_module() -> Module {
		let caps = limits::wgsl();
		let src = format!(
			"{caps}{}\n{}\n{}\n{}\n{}\n{}",
			include_str!("shaders/shape_math.wgsl"),
			include_str!("shaders/shape_data.wgsl"),
			include_str!("shaders/common.wgsl"),
			include_str!("shaders/blend.wgsl"),
			include_str!("shaders/composite.wgsl"),
			include_str!("shaders/path_stored.wgsl"),
		)
		.replace("SAMPLING", "center");
		parse_and_validate("composite", &src)
	}

	fn filter_module() -> Module {
		let caps = limits::wgsl();
		let src = format!(
			"{caps}{}\n{}",
			include_str!("shaders/filter_common.wgsl"),
			include_str!("shaders/filter.wgsl"),
		);
		parse_and_validate("filter", &src)
	}

	fn filter_graph_module() -> Module {
		let caps = limits::wgsl();
		let src = format!(
			"{caps}{}\n{}\n{}\n{}\n{}",
			include_str!("shaders/filter_common.wgsl"),
			include_str!("shaders/blend.wgsl"),
			include_str!("shaders/turbulence_common.wgsl"),
			include_str!("shaders/filter_graph.wgsl"),
			include_str!("shaders/filter_graph_spatial.wgsl"),
		);
		parse_and_validate("filter_graph", &src)
	}

	fn turbulence_module() -> Module {
		let caps = limits::wgsl();
		let src = format!(
			"{caps}{}\n{}",
			include_str!("shaders/turbulence.wgsl"),
			include_str!("shaders/turbulence_common.wgsl"),
		);
		parse_and_validate("turbulence", &src)
	}

	fn glass_module() -> Module {
		let caps = limits::wgsl();
		let src = format!(
			"{caps}{}\n{}\n{}\n{}\n{}\n{}",
			include_str!("shaders/shape_math.wgsl"),
			include_str!("shaders/shape_data.wgsl"),
			include_str!("shaders/filter_common.wgsl"),
			include_str!("shaders/filter_spatial.wgsl"),
			include_str!("shaders/glass.wgsl"),
			include_str!("shaders/filter_custom.wgsl"),
		);
		parse_and_validate("glass", &src)
	}

	#[test]
	fn common_wgsl_layouts_match_rust() {
		let module = prim_module();

		let globals_fields = [
			FieldSpec {
				name:   "origin",
				offset: offset_of!(Globals, origin),
				size:   size_of::<stencil_math::Vec2>(),
				ty:     WgslType::vec2f(),
			},
			FieldSpec {
				name:   "size",
				offset: offset_of!(Globals, size),
				size:   size_of::<stencil_math::Size>(),
				ty:     WgslType::vec2f(),
			},
			FieldSpec {
				name:   "scale",
				offset: offset_of!(Globals, scale),
				size:   size_of::<f32>(),
				ty:     WgslType::f32(),
			},
			FieldSpec {
				name:   "edge",
				offset: offset_of!(Globals, edge),
				size:   size_of::<f32>(),
				ty:     WgslType::f32(),
			},
			FieldSpec {
				name:   "viewport",
				offset: offset_of!(Globals, viewport),
				size:   size_of::<stencil_math::Vec2>(),
				ty:     WgslType::vec2f(),
			},
		];
		check_struct_layout(
			"common.wgsl",
			&module,
			"Globals",
			&globals_fields,
			size_of::<Globals>(),
			None,
		)
		.unwrap();

		let prim_fields = [
			FieldSpec {
				name:   "quad",
				offset: offset_of!(Prim, quad),
				size:   size_of::<stencil_math::Rect>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "rect",
				offset: offset_of!(Prim, rect),
				size:   size_of::<stencil_math::Rect>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "r0",
				offset: offset_of!(Prim, r0),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "r1",
				offset: offset_of!(Prim, r1),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "p0",
				offset: offset_of!(Prim, p0),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "p1",
				offset: offset_of!(Prim, p1),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "color",
				offset: offset_of!(Prim, color),
				size:   size_of::<stencil_color::PremulRgba>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "kind",
				offset: offset_of!(Prim, kind),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "paint",
				offset: offset_of!(Prim, paint),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "clip",
				offset: offset_of!(Prim, clip),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "extra",
				offset: offset_of!(Prim, extra),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
		];
		check_struct_layout(
			"common.wgsl",
			&module,
			"Prim",
			&prim_fields,
			size_of::<Prim>(),
			Some(size_of::<Prim>()),
		)
		.unwrap();

		let comp_fields = [
			FieldSpec {
				name:   "m",
				offset: offset_of!(Comp, m),
				size:   size_of::<stencil_math::Mat4>(),
				ty:     WgslType::mat4x4f(),
			},
			FieldSpec {
				name:   "quad",
				offset: offset_of!(Comp, quad),
				size:   size_of::<stencil_math::Rect>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "src",
				offset: offset_of!(Comp, src),
				size:   size_of::<stencil_math::Rect>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "shape",
				offset: offset_of!(Comp, shape),
				size:   size_of::<stencil_math::Rect>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "sr0",
				offset: offset_of!(Comp, sr0),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "sr1",
				offset: offset_of!(Comp, sr1),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "mask",
				offset: offset_of!(Comp, mask),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "params",
				offset: offset_of!(Comp, params),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "extra",
				offset: offset_of!(Comp, extra),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
		];
		check_struct_layout(
			"common.wgsl",
			&module,
			"Comp",
			&comp_fields,
			size_of::<Comp>(),
			Some(size_of::<Comp>()),
		)
		.unwrap();
	}

	#[test]
	fn filter_common_wgsl_layout_matches_rust() {
		let module = filter_module();
		let fields = [
			FieldSpec {
				name:   "mode",
				offset: offset_of!(FParams, mode),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "n",
				offset: offset_of!(FParams, n),
				size:   size_of::<i32>(),
				ty:     WgslType::i32(),
			},
			FieldSpec {
				name:   "flags",
				offset: offset_of!(FParams, flags),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "row",
				offset: offset_of!(FParams, row),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "v",
				offset: offset_of!(FParams, v),
				size:   size_of::<[[f32; 4]; 15]>(),
				ty:     WgslType::array(WgslType::vec4f(), 15, size_of::<[f32; 4]>() as u32),
			},
		];
		check_struct_layout(
			"filter_common.wgsl",
			&module,
			"FParams",
			&fields,
			size_of::<FParams>(),
			None,
		)
		.unwrap();
	}

	#[test]
	fn turbulence_wgsl_layout_matches_rust() {
		assert_eq!(size_of::<[u32; 3]>(), 3 * size_of::<u32>());
		let module = turbulence_module();
		let pad_offset = offset_of!(TurbulenceParams, pad);
		let fields = [
			FieldSpec {
				name:   "offset",
				offset: offset_of!(TurbulenceParams, offset),
				size:   size_of::<stencil_math::Vec2>(),
				ty:     WgslType::vec2f(),
			},
			FieldSpec {
				name:   "scale",
				offset: offset_of!(TurbulenceParams, scale),
				size:   size_of::<f32>(),
				ty:     WgslType::f32(),
			},
			FieldSpec {
				name:   "octaves",
				offset: offset_of!(TurbulenceParams, octaves),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "freq",
				offset: offset_of!(TurbulenceParams, freq),
				size:   size_of::<stencil_math::Vec2>(),
				ty:     WgslType::vec2f(),
			},
			FieldSpec {
				name:   "stitch",
				offset: offset_of!(TurbulenceParams, stitch),
				size:   size_of::<stencil_math::Vec2>(),
				ty:     WgslType::vec2f(),
			},
			FieldSpec {
				name:   "flags",
				offset: offset_of!(TurbulenceParams, flags),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			// Uniform address space forbids array<u32, 3> (4-byte stride), so
			// WGSL spells out the three u32 padding lanes mirroring `pad: [u32;
			// 3]`.
			FieldSpec {
				name:   "pad0",
				offset: pad_offset,
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "pad1",
				offset: pad_offset + size_of::<u32>(),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "pad2",
				offset: pad_offset + 2 * size_of::<u32>(),
				size:   size_of::<u32>(),
				ty:     WgslType::u32(),
			},
			FieldSpec {
				name:   "matrix",
				offset: offset_of!(TurbulenceParams, matrix),
				size:   size_of::<[[f32; 4]; 4]>(),
				ty:     WgslType::mat4x4f(),
			},
			FieldSpec {
				name:   "bias",
				offset: offset_of!(TurbulenceParams, bias),
				size:   size_of::<[f32; 4]>(),
				ty:     WgslType::vec4f(),
			},
			FieldSpec {
				name:   "selector",
				offset: offset_of!(TurbulenceParams, selector),
				size:   size_of::<[[u32; 4]; 16]>(),
				ty:     WgslType::array(WgslType::vec4u(), 16, size_of::<[u32; 4]>() as u32),
			},
			FieldSpec {
				name:   "gradients",
				offset: offset_of!(TurbulenceParams, gradients),
				size:   size_of::<[[u32; 4]; 256]>(),
				ty:     WgslType::array(WgslType::vec4u(), 256, size_of::<[u32; 4]>() as u32),
			},
		];
		check_struct_layout(
			"turbulence.wgsl",
			&module,
			"Turbulence",
			&fields,
			size_of::<TurbulenceParams>(),
			None,
		)
		.unwrap();
	}

	#[test]
	fn every_host_bound_wgsl_struct_is_verified() {
		let mut discovered = BTreeSet::new();
		for module in [
			prim_module(),
			composite_module(),
			filter_module(),
			filter_graph_module(),
			turbulence_module(),
			glass_module(),
		] {
			discovered.extend(host_bound_struct_names(&module));
		}
		let verified = BTreeSet::from([
			"Comp".to_owned(),
			"FParams".to_owned(),
			"Globals".to_owned(),
			"Prim".to_owned(),
			"Turbulence".to_owned(),
		]);
		assert_eq!(
			discovered, verified,
			"new or renamed host-bound WGSL struct must be reflected in gpu_types::layout_tests"
		);
	}

	#[test]
	fn layout_reflection_catches_drift() {
		let module = parse_and_validate(
			"synthetic",
			r"
			struct Sample {
				a: u32,
				b: vec2f,
			}
			@group(0) @binding(0) var<storage, read> items: array<Sample>;
			@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4f {
				return vec4f(items[i].b, f32(items[i].a), 1.0);
			}
			",
		);
		let exact = [FieldSpec { name: "a", offset: 0, size: 4, ty: WgslType::u32() }, FieldSpec {
			name:   "b",
			offset: 8,
			size:   8,
			ty:     WgslType::vec2f(),
		}];
		check_struct_layout("synthetic", &module, "Sample", &exact, 16, Some(16)).unwrap();

		// Offset drift (missing 4-byte WGSL alignment padding before vec2f).
		let wrong_offset =
			[FieldSpec { name: "a", offset: 0, size: 4, ty: WgslType::u32() }, FieldSpec {
				name:   "b",
				offset: 4,
				size:   8,
				ty:     WgslType::vec2f(),
			}];
		let err = check_struct_layout("synthetic", &module, "Sample", &wrong_offset, 16, Some(16))
			.unwrap_err();
		assert!(err.contains("offset mismatch"), "unexpected error: {err}");

		// Scalar type drift (i32 vs u32).
		let wrong_type =
			[FieldSpec { name: "a", offset: 0, size: 4, ty: WgslType::i32() }, FieldSpec {
				name:   "b",
				offset: 8,
				size:   8,
				ty:     WgslType::vec2f(),
			}];
		let err = check_struct_layout("synthetic", &module, "Sample", &wrong_type, 16, Some(16))
			.unwrap_err();
		assert!(err.contains("type mismatch"), "unexpected error: {err}");

		// Member name / order drift.
		let wrong_name =
			[FieldSpec { name: "x", offset: 0, size: 4, ty: WgslType::u32() }, FieldSpec {
				name:   "b",
				offset: 8,
				size:   8,
				ty:     WgslType::vec2f(),
			}];
		let err = check_struct_layout("synthetic", &module, "Sample", &wrong_name, 16, Some(16))
			.unwrap_err();
		assert!(err.contains("name/order mismatch"), "unexpected error: {err}");

		// Total struct size drift.
		let err =
			check_struct_layout("synthetic", &module, "Sample", &exact, 12, Some(16)).unwrap_err();
		assert!(err.contains("size mismatch"), "unexpected error: {err}");

		// Storage array stride drift.
		let err =
			check_struct_layout("synthetic", &module, "Sample", &exact, 16, Some(24)).unwrap_err();
		assert!(err.contains("stride mismatch"), "unexpected error: {err}");

		// Member count drift.
		let err = check_struct_layout("synthetic", &module, "Sample", &exact[..1], 16, Some(16))
			.unwrap_err();
		assert!(err.contains("member count mismatch"), "unexpected error: {err}");
	}
}
