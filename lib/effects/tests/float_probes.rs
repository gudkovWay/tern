//! Targeted `Format::Rgba32F` float-readback probes verifying real WGSL shader
//! math functions (`shape_math.wgsl`, `glass.wgsl`, `filter.wgsl`,
//! `intro.wgsl`, `dissolve.wgsl`) against independent Rust CPU reference
//! oracles on `GpuChoice::Cpu` (Lavapipe).
//!
//! Unlike 8-bit `Rgba8` pixel tests, `Rgba32F` readback preserves signed
//! distances, negative outward normals, values outside `[0, 1]`, and sub-1/255
//! floating-point precision without quantization or brittle golden PNGs.

use stencil_color::PremulRgba;
use stencil_ui::gfx::{
	Gpu, GpuChoice, GpuOptions,
	gpu::{
		self, Bind, BufferDesc, BufferUses, Cull, Entry, EntryKind, Format, LayoutDesc, Load,
		PassDesc, PipelineDesc, Stages, TextureDesc, Topology, Uses,
	},
};

const VS_PROBE: &str = r"
@vertex
fn vs_probe(@builtin(vertex_index) v: u32) -> @builtin(position) vec4f {
	let x = f32((v << 1u) & 2u);
	let y = f32(v & 2u);
	return vec4f(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}
";

const CAPS_PREAMBLE: &str = "\
const MAX_SHAPES: u32 = 32u;\nconst MAX_CLIP_DEPTH: u32 = 16u;\nconst MAX_BIN_EDGES: u32 = \
                             64u;\nconst MAX_BIN_SPLITS: u32 = 3u;\nconst MAX_PAINT_BIN_DEPTH: \
                             u32 = 4u;\nconst MAX_MESH_TRIANGLES: u32 = 128u;\n";

fn cpu_gpu() -> Gpu {
	Gpu::with_options(GpuOptions { choice: GpuChoice::Cpu, ..GpuOptions::default() })
		.expect("open CPU/Lavapipe GPU device for Rgba32F probes")
}

/// Decodes a `Format::Rgba32F` texture's raw little-endian IEEE 754 float
/// lanes.
fn read_rgba32f(
	device: &gpu::Device,
	texture: &gpu::Texture,
	width: u32,
	height: u32,
) -> Vec<[f32; 4]> {
	let bytes = device.read_texture(texture, [0, 0, width, height]);
	assert_eq!(bytes.len(), width as usize * height as usize * 16);
	bytes
		.as_chunks::<16>()
		.0
		.iter()
		.map(|px| {
			[
				f32::from_le_bytes([px[0], px[1], px[2], px[3]]),
				f32::from_le_bytes([px[4], px[5], px[6], px[7]]),
				f32::from_le_bytes([px[8], px[9], px[10], px[11]]),
				f32::from_le_bytes([px[12], px[13], px[14], px[15]]),
			]
		})
		.collect()
}

/// Evaluates a probe fragment shader over `count` horizontal texels (`[count,
/// 1]`) into a `Format::Rgba32F` target, binding `rows` as a `var<storage,
/// read> data: array<vec4f>` at `@group(0) @binding(data_binding)`.
fn run_float_probe(
	label: &str,
	wgsl: &str,
	data_binding: u32,
	rows: &[[f32; 4]],
	count: u32,
) -> Vec<[f32; 4]> {
	assert!(count > 0 && !rows.is_empty());
	let gpu = cpu_gpu();
	let device = &gpu.device;
	let fault_mark = device.faults().mark();

	let mut bytes = Vec::with_capacity(rows.len() * 16);
	for row in rows {
		for lane in row {
			bytes.extend_from_slice(&lane.to_le_bytes());
		}
	}
	let buffer = device.buffer(
		&BufferDesc { label: "probe inputs", size: bytes.len() as u64, uses: BufferUses::STORAGE },
		Some(&bytes),
	);
	let shader = device.shader(label, wgsl);
	let layout = device.layout(&LayoutDesc {
		label,
		groups: &[&[Entry {
			binding: data_binding,
			stages:  Stages::Fragment,
			kind:    EntryKind::Storage,
		}]],
	});
	let bindings = device.bindings(&layout, 0, &[Bind::buffer(&buffer, 0, bytes.len() as u64)]);
	let pipeline = device.pipeline(&PipelineDesc {
		label,
		layout: &layout,
		shader: &shader,
		vertex: "vs_probe",
		fragment: "fs_probe",
		constants: &[],
		buffers: &[],
		topology: Topology::Triangles,
		cull: Cull::None,
		format: Format::Rgba32F,
		blend: None,
		depth: None,
		samples: 1,
		alpha_to_coverage: false,
	});
	assert!(!pipeline.is_void(), "{label}: Rgba32F probe pipeline failed to compile");

	let target = device.texture(&TextureDesc::new(
		label,
		Format::Rgba32F,
		[count, 1],
		Uses::TARGET | Uses::COPY_SRC,
	));
	let mut commands = device.commands();
	{
		let mut pass =
			commands.pass(&PassDesc::new(label, &target, Load::Clear(PremulRgba::default())));
		pass.pipeline(&pipeline);
		pass.bind(0, &bindings, &[]);
		pass.draw(0..3, 0..1);
	}
	device.submit([commands], None);
	let out = read_rgba32f(device, &target, count, 1);
	assert_eq!(device.faults().take_since(fault_mark), None, "{label}: GPU faults raised");
	assert_eq!(out.len(), count as usize);
	out
}

fn assert_vec4_near(label: &str, actual: [f32; 4], expected: [f32; 4], eps: f32) {
	for c in 0..4 {
		let diff = (actual[c] - expected[c]).abs();
		assert!(
			diff <= eps && actual[c].is_finite(),
			"{label} lane {c}: actual={actual:?} expected={expected:?} (diff={diff}, eps={eps})"
		);
	}
}

#[test]
fn rgba32f_readback_preserves_negative_and_high_precision_floats() {
	let gpu = cpu_gpu();
	if gpu.info.cpu {
		assert!(gpu.info.software, "expected software CPU renderer, got {}", gpu.info);
	}
	let wgsl = format!(
		"
		@group(0) @binding(0) var<storage, read> data: array<vec4f>;
		{VS_PROBE}
		@fragment
		fn fs_probe(@builtin(position) pos: vec4f) -> @location(0) vec4f {{
			return data[u32(pos.x)];
		}}
		"
	);
	let cases = [
		[-123.45679, 0.00012345679, 42.5, -0.0009765625],
		[0.0, -0.0, 1.0 + f32::EPSILON * 4.0, -9876.543],
		[1e-6, -1e-6, 1e6, -1e6],
	];
	let out = run_float_probe("rgba32f roundtrip", &wgsl, 0, &cases, cases.len() as u32);
	for (i, (&actual, &expected)) in out.iter().zip(&cases).enumerate() {
		assert_vec4_near(&format!("roundtrip[{i}]"), actual, expected, 0.0);
	}
}

// ---------------------------------------------------------------------------
// 1. shape_math.wgsl probes
// ---------------------------------------------------------------------------

fn ref_shape_unit(v: [f32; 2]) -> [f32; 2] {
	let size = (v[0] * v[0] + v[1] * v[1]).sqrt();
	if size <= 1e-6 {
		[0.0, 0.0]
	} else {
		[v[0] / size, v[1] / size]
	}
}

fn ref_superellipse_corner(d: [f32; 2], r: [f32; 2], e: f32) -> [f32; 3] {
	let u = [d[0] / r[0], d[1] / r[1]];
	let largest = u[0].max(u[1]);
	let ratio = u[0].min(u[1]) / largest;
	let minor = ((e - 1.0) * ratio.log2()).exp2();
	let sum = 1.0 + minor * ratio;
	let root = (sum.log2() / e).exp2();
	let norm = largest * root;
	let lead = if u[0] >= u[1] {
		[1.0, minor]
	} else {
		[minor, 1.0]
	};
	let grad = [lead[0] * (root / sum) / r[0], lead[1] * (root / sum) / r[1]];
	let slope = (grad[0] * grad[0] + grad[1] * grad[1]).sqrt().max(1e-6);
	[grad[0] / slope, grad[1] / slope, (norm - 1.0) / slope]
}

fn ref_apex_scale(e: f32) -> f32 {
	if e <= 2.0 {
		1.0
	} else {
		0.29289322 / (1.0 - (-1.0 / e).exp2())
	}
}

fn ref_superellipse_arc(t: [f32; 4], e: f32) -> [f32; 4] {
	t.map(|x| {
		let c = x.clamp(0.0, 1.0);
		if e <= 2.0 {
			(1.0 - c * c).max(0.0).sqrt()
		} else {
			let rest = 1.0 - (e * c.max(1e-20).log2()).exp2();
			if rest <= 0.0 {
				0.0
			} else {
				(rest.max(1e-20).log2() / e).exp2()
			}
		}
	})
}

fn ref_shape_rrect_sample(
	p: [f32; 2],
	rect: [f32; 4],
	r0: [f32; 4],
	r1: [f32; 4],
	exponent: f32,
) -> [f32; 3] {
	let half = [rect[2] * 0.5, rect[3] * 0.5];
	let q = [p[0] - rect[0] - half[0], p[1] - rect[1] - half[1]];
	let side = [if q[0] >= 0.0 { 1.0 } else { -1.0 }, if q[1] >= 0.0 { 1.0 } else { -1.0 }];
	let mut r = if q[0] < 0.0 {
		if q[1] < 0.0 {
			[r0[0], r0[1]]
		} else {
			[r1[2], r1[3]]
		}
	} else if q[1] < 0.0 {
		[r0[2], r0[3]]
	} else {
		[r1[0], r1[1]]
	};
	r = [r[0].max(0.0), r[1].max(0.0)];
	let edge = [q[0].abs() - half[0], q[1].abs() - half[1]];
	let d = [edge[0] + r[0], edge[1] + r[1]];
	if d[0] > 0.0 && d[1] > 0.0 && r[0] > 1e-6 && r[1] > 1e-6 {
		let corner = ref_superellipse_corner(d, r, exponent);
		return [side[0] * corner[0], side[1] * corner[1], corner[2]];
	}
	let outside = [edge[0].max(0.0), edge[1].max(0.0)];
	let size = (outside[0] * outside[0] + outside[1] * outside[1]).sqrt();
	if size > 1e-6 {
		return [side[0] * outside[0] / size, side[1] * outside[1] / size, size];
	}
	if edge[0] > edge[1] {
		[side[0], 0.0, edge[0]]
	} else {
		[0.0, side[1], edge[1]]
	}
}

fn ref_shape_outline(sample: [f32; 3], width: f32) -> [f32; 3] {
	if width == 0.0 {
		return sample;
	}
	let slope = (sample[0] * sample[0] + sample[1] * sample[1])
		.sqrt()
		.max(0.1);
	let d = sample[2] / slope;
	if width < 0.0 {
		let outer = d + width;
		if -d > outer {
			[-sample[0], -sample[1], -d]
		} else {
			[sample[0], sample[1], outer]
		}
	} else {
		let inner = -(d + width);
		if inner > d {
			[-sample[0], -sample[1], inner]
		} else {
			[sample[0], sample[1], d]
		}
	}
}

fn ref_shape_smooth_union(a: [f32; 3], b: [f32; 3], smoothness: f32) -> [f32; 3] {
	const SHAPE_MIN_BLEND: f32 = 2.0;
	let mut k = smoothness;
	if k < SHAPE_MIN_BLEND {
		let ua = ref_shape_unit([a[0], a[1]]);
		let ub = ref_shape_unit([b[0], b[1]]);
		let c = ua[0] * ub[0] + ua[1] * ub[1];
		let crossing = ((1.0 - c) * 16.0).clamp(0.0, 1.0) * ((c + 1.0) * 4.0).clamp(0.0, 1.0);
		k = k.max(SHAPE_MIN_BLEND * crossing);
	}
	if k <= 1e-6 {
		return if a[2] <= b[2] { a } else { b };
	}
	let h = (0.5 + 0.5 * (b[2] - a[2]) / k).clamp(0.0, 1.0);
	let mix = |x: f32, y: f32| x + (y - x) * h;
	[mix(b[0], a[0]), mix(b[1], a[1]), mix(b[2], a[2]) - k * h * (1.0 - h)]
}

#[test]
fn shape_math_superellipse_and_apex_scale_match_cpu_oracle() {
	let wgsl = format!(
		"
		@group(0) @binding(0) var<storage, read> data: array<vec4f>;
		{}
		{VS_PROBE}
		@fragment
		fn fs_probe(@builtin(position) pos: vec4f) -> @location(0) vec4f {{
			let i = u32(pos.x) * 2u;
			let dr = data[i];
			let e = data[i + 1u].x;
			let c = superellipse_corner(dr.xy, dr.zw, e);
			return vec4f(c, apex_scale(e));
		}}
		",
		include_str!("../../gfx/src/shaders/shape_math.wgsl"),
	);

	// Exact contour point for e = 4, r = (20, 12) at u.x = 0.8 => u.y = (1 -
	// 0.8^4)^(1/4).
	let on_contour_y = (1.0_f32 - 0.8_f32.powi(4)).powf(0.25) * 12.0;
	let cases: &[([f32; 2], [f32; 2], f32)] = &[
		// Circular corner: inside (negative SD), exact boundary, outside
		// (positive SD).
		([3.0, 4.0], [10.0, 10.0], 2.0),
		([6.0, 8.0], [10.0, 10.0], 2.0),
		([9.0, 12.0], [10.0, 10.0], 2.0),
		// Elliptical corner (u.x > u.y and u.y > u.x).
		([14.0, 4.0], [20.0, 10.0], 2.0),
		([4.0, 14.0], [20.0, 10.0], 2.0),
		// Squircle / superellipse corners across exponents, including exact
		// contour zero.
		([16.0, on_contour_y], [20.0, 12.0], 4.0),
		([10.0, 6.0], [20.0, 12.0], 4.0),
		([25.0, 18.0], [20.0, 12.0], 5.0),
		([5.0, 14.0], [16.0, 16.0], 2.5),
		([15.5, 15.5], [16.0, 16.0], 8.0),
		([18.0, 9.0], [16.0, 16.0], 1.5),
	];

	let mut rows = Vec::with_capacity(cases.len() * 2);
	for &(d, r, e) in cases {
		rows.push([d[0], d[1], r[0], r[1]]);
		rows.push([e, 0.0, 0.0, 0.0]);
	}
	let actual = run_float_probe("shape_math superellipse", &wgsl, 0, &rows, cases.len() as u32);
	for (i, (&got, &(d, r, e))) in actual.iter().zip(cases).enumerate() {
		let c = ref_superellipse_corner(d, r, e);
		let expected = [c[0], c[1], c[2], ref_apex_scale(e)];
		assert_vec4_near(&format!("superellipse_corner[{i}]"), got, expected, 2e-5);
		// Analytical checks: unit normal, negative inside circle, zero on
		// contour.
		let norm_len = (got[0] * got[0] + got[1] * got[1]).sqrt();
		assert!((norm_len - 1.0).abs() <= 2e-5, "case {i} normal length {norm_len}");
	}
	// Case 0: circular (3,4) with r=10 => exact distance -5.0.
	assert!((actual[0][2] - (-5.0)).abs() <= 1e-5, "inside circle SD: {}", actual[0][2]);
	// Case 1: circular (6,8) with r=10 => exact distance 0.0.
	assert!(actual[1][2].abs() <= 1e-5, "on circle SD: {}", actual[1][2]);
	// Case 5: exact e=4 superellipse contour => SD == 0.0.
	assert!(actual[5][2].abs() <= 2e-5, "on e=4 contour SD: {}", actual[5][2]);
}

#[test]
fn shape_math_superellipse_arc_matches_cpu_oracle() {
	let wgsl = format!(
		"
		@group(0) @binding(0) var<storage, read> data: array<vec4f>;
		{}
		{VS_PROBE}
		@fragment
		fn fs_probe(@builtin(position) pos: vec4f) -> @location(0) vec4f {{
			let i = u32(pos.x) * 2u;
			return superellipse_arc(data[i], data[i + 1u].x);
		}}
		",
		include_str!("../../gfx/src/shaders/shape_math.wgsl"),
	);
	let cases: &[([f32; 4], f32)] = &[
		([0.0, 0.25, 0.6, 1.0], 2.0),
		([-0.5, 0.1, 0.9, 1.5], 2.0),
		([0.0, 0.25, 0.5, 0.85], 4.0),
		([-0.2, 0.3, 0.7, 1.2], 6.0),
		([0.05, 0.5, 0.95, 1.0], 8.0),
	];
	let mut rows = Vec::with_capacity(cases.len() * 2);
	for &(t, e) in cases {
		rows.push(t);
		rows.push([e, 0.0, 0.0, 0.0]);
	}
	let actual = run_float_probe("shape_math arc", &wgsl, 0, &rows, cases.len() as u32);
	for (i, (&got, &(t, e))) in actual.iter().zip(cases).enumerate() {
		assert_vec4_near(&format!("superellipse_arc[{i}]"), got, ref_superellipse_arc(t, e), 2e-5);
	}
}

#[test]
fn shape_math_rrect_outline_and_smooth_union_match_cpu_oracle() {
	let wgsl = format!(
		"
		@group(0) @binding(0) var<storage, read> data: array<vec4f>;
		{}
		{VS_PROBE}
		@fragment
		fn fs_probe(@builtin(position) pos: vec4f) -> @location(0) vec4f {{
			let i = u32(pos.x) * 5u;
			let mode = u32(data[i].w);
			if mode == 0u {{
				let s = shape_rrect_sample(data[i].xy, data[i + 1u], data[i + 2u], data[i + 3u], data[i].z);
				return vec4f(s, 0.0);
			}}
			if mode == 1u {{
				let s = shape_outline(data[i].xyz, data[i + 1u].x);
				return vec4f(s, 0.0);
			}}
			let s = shape_smooth_union(data[i].xyz, data[i + 1u].xyz, data[i + 2u].x);
			return vec4f(s, 0.0);
		}}
		",
		include_str!("../../gfx/src/shaders/shape_math.wgsl"),
	);

	let rect = [10.0, 20.0, 80.0, 40.0];
	let r0 = [12.0, 8.0, 10.0, 10.0]; // TL=(12,8), TR=(10,10)
	let r1 = [6.0, 14.0, 0.0, 0.0]; // BR=(6,14), BL=(0,0) square

	let mut rows = Vec::new();
	let mut expected = Vec::new();

	// Mode 0: shape_rrect_sample across interior, edges, and all four corners.
	for (p, exp) in [
		([50.0, 40.0], 2.0), // deep interior => negative SD
		([15.0, 40.0], 2.0), // left interior edge
		([50.0, 15.0], 2.0), // outside top edge
		([11.0, 21.0], 2.0), // TL elliptical corner
		([89.0, 21.0], 5.0), // TR squircle corner
		([89.0, 59.0], 4.0), // BR elliptical superellipse corner
		([5.0, 65.0], 2.0),  // BL square outside diagonal
	] {
		rows.extend_from_slice(&[[p[0], p[1], exp, 0.0], rect, r0, r1, [0.0; 4]]);
		let s = ref_shape_rrect_sample(p, rect, r0, r1, exp);
		expected.push([s[0], s[1], s[2], 0.0]);
	}

	// Mode 1: shape_outline (width=0, inner width>0, outer width<0, non-unit
	// normal).
	for (sample, width) in [
		([1.0, 0.0, -3.5], 0.0),
		([0.0, -1.0, -1.0], 4.0), // inside inner band, closer to contour
		([0.0, -1.0, -3.5], 4.0), // inside inner band, closer to inner edge (flipped normal)
		([0.5, 0.0, -2.0], 6.0),  // sloped neck normal (len 0.5 => d = -4.0)
		([0.02, 0.0, -0.5], 4.0), // tiny normal clamped to 0.1 floor => d = -5.0
		([1.0, 0.0, 2.0], -5.0),  // outer band, closer to contour
		([1.0, 0.0, 4.0], -5.0),  // outer band, closer to outer edge
	] {
		rows.extend_from_slice(&[
			[sample[0], sample[1], sample[2], 1.0],
			[width, 0.0, 0.0, 0.0],
			[0.0; 4],
			[0.0; 4],
			[0.0; 4],
		]);
		let s = ref_shape_outline(sample, width);
		expected.push([s[0], s[1], s[2], 0.0]);
	}

	// Mode 2: shape_smooth_union (smooth, hard tangent, hard opposed, adaptive
	// crossing).
	for (a, b, smoothness) in [
		([1.0, 0.0, -1.5], [0.0, 1.0, 0.5], 8.0), // smooth polynomial min
		([1.0, 0.0, -2.0], [1.0, 0.0, -0.5], 0.0), // tangent (dot=1): stays exact hard min
		([1.0, 0.0, 1.0], [-1.0, 0.0, 1.5], 0.0), // opposed (dot=-1): no gap bridging
		([1.0, 0.0, 0.25], [0.0, 1.0, 0.25], 0.0), // perpendicular crossing: SHAPE_MIN_BLEND=2.0
		([0.6, 0.8, -0.4], [-0.8, 0.6, 0.6], 0.5), // crossing below SHAPE_MIN_BLEND
	] {
		rows.extend_from_slice(&[
			[a[0], a[1], a[2], 2.0],
			[b[0], b[1], b[2], 0.0],
			[smoothness, 0.0, 0.0, 0.0],
			[0.0; 4],
			[0.0; 4],
		]);
		let s = ref_shape_smooth_union(a, b, smoothness);
		expected.push([s[0], s[1], s[2], 0.0]);
	}

	let actual = run_float_probe("shape_math composite", &wgsl, 0, &rows, expected.len() as u32);
	for (i, (&got, &want)) in actual.iter().zip(&expected).enumerate() {
		assert_vec4_near(&format!("shape_math[{i}]"), got, want, 2e-5);
	}
	// Verify signed-distance sign semantics & adaptive crease rounding
	// explicitly.
	assert!(actual[0][2] < -19.0, "deep interior SD must be strongly negative: {}", actual[0][2]);
	// Mode 2 case 3 (index 7 + 7 + 3 = 17): perpendicular crossing at
	// a.z=b.z=0.25 gets rounded to 0.25 - 2*0.25 = -0.25!
	assert!(
		(actual[17][2] - (-0.25)).abs() <= 1e-5,
		"perpendicular crossing crease: {}",
		actual[17][2]
	);
	// Mode 2 case 2 (index 16): opposed normals at a.z=1.0, b.z=1.5 keep exact
	// hard min 1.0.
	assert!(
		(actual[16][2] - 1.0).abs() <= 1e-5,
		"opposed normals must not bridge: {}",
		actual[16][2]
	);
}

// ---------------------------------------------------------------------------
// 2. glass.wgsl probes
// ---------------------------------------------------------------------------

fn ref_smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
	let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
	t * t * (3.0 - 2.0 * t)
}

fn ref_glass_depth(u: f32) -> f32 {
	if u < 0.38 {
		let rim = (1.0 - u / 0.14).max(0.0);
		0.55 + 0.1 * rim * rim
	} else {
		u + (0.55 - u) * (1.0 - ref_smoothstep(0.38, 0.76, u))
	}
}

fn ref_glass_bead(d: f32) -> f32 {
	let x = (d - 0.9) / 0.85;
	0.14 * (-x * x).exp() + 0.03 * (-(d - 2.0).max(0.0) / 1.2).exp()
}

#[test]
fn glass_depth_and_bead_match_cpu_oracle() {
	let wgsl = format!(
		"{CAPS_PREAMBLE}\n{}\n{}\n{}\n{}\n{}\n{VS_PROBE}
		@fragment
		fn fs_probe(@builtin(position) pos: vec4f) -> @location(0) vec4f {{
			let row = data[u32(pos.x)];
			let gd = glass_depth(row.x);
			let gb = glass_bead(row.y);
			return vec4f(gd, gb, gd - row.x, 0.0);
		}}
		",
		include_str!("../../gfx/src/shaders/shape_math.wgsl"),
		include_str!("../../gfx/src/shaders/shape_data.wgsl"),
		include_str!("../../gfx/src/shaders/filter_common.wgsl"),
		include_str!("../../gfx/src/shaders/filter_spatial.wgsl"),
		include_str!("../../gfx/src/shaders/glass.wgsl"),
	);
	let cases = [
		[0.0, 0.0, 0.0, 0.0],
		[0.07, 0.45, 0.0, 0.0],
		[0.14, 0.9, 0.0, 0.0],
		[0.25, 1.5, 0.0, 0.0],
		[0.379, 2.0, 0.0, 0.0],
		[0.38, 2.8, 0.0, 0.0],
		[0.57, 4.0, 0.0, 0.0],
		[0.76, 6.0, 0.0, 0.0],
		[0.95, 10.0, 0.0, 0.0],
	];
	// filter_common.wgsl declares `data` at @group(0) @binding(5).
	let actual = run_float_probe("glass math", &wgsl, 5, &cases, cases.len() as u32);
	for (i, (&got, &row)) in actual.iter().zip(&cases).enumerate() {
		let gd = ref_glass_depth(row[0]);
		let gb = ref_glass_bead(row[1]);
		assert_vec4_near(&format!("glass[{i}]"), got, [gd, gb, gd - row[0], 0.0], 1e-5);
	}
	// At u = 0.0 rim reads from 0.65; at u = 0.76+ shift vanishes (gd - u == 0).
	assert!((actual[0][0] - 0.65).abs() <= 1e-5);
	assert!(actual[7][2].abs() <= 1e-5);
	// Negative shift (gd - u < 0) when u is in (0.55, 0.76).
	assert!(actual[6][2] < 0.0, "expected negative depth shift at u=0.57, got {}", actual[6][2]);
}

// ---------------------------------------------------------------------------
// 3. filter.wgsl probes
// ---------------------------------------------------------------------------

fn ref_mirror(x: i32, n: i32) -> i32 {
	if n <= 1 {
		return 0;
	}
	let period = 2u32 * n as u32;
	let reflected = if x < 0 { !x } else { x } as u32;
	let m = reflected % period;
	m.min(period - 1 - m) as i32
}

fn ref_mirrored_offset(p: i32, margin: i32, extent: i32, size: i32, inside: bool) -> i32 {
	if inside {
		p - margin
	} else {
		ref_mirror(p.clamp(0, extent) - margin, size)
	}
}

fn ref_merged_offset(p: i32, margin: i32, extent: i32, size: i32, inside: bool) -> i32 {
	if inside {
		return 2 * (p - margin) + 1;
	}
	if size <= 1 {
		return 0;
	}
	let a = p.clamp(0, extent) - margin;
	let b = (p + 1).clamp(0, extent) - margin;
	let first = if a < 0 { !b } else { a }.max(0) as u32;
	let period = 2u32 * size as u32;
	let m = first % period;
	let next = (m + u32::from(a != b && b != 0)).min(period - 1);
	(m.min(period - 1 - m) + next.min(period - 1 - next)) as i32
}

#[allow(
	clippy::excessive_precision,
	reason = "mirrors exact WGSL literals in filter.wgsl::srgb_to_linear_fast"
)]
fn ref_srgb_to_linear_fast(c: [f32; 3]) -> [f32; 3] {
	c.map(|x| x * (x * (x * 0.305306011 + 0.682171111) + 0.012522878))
}

fn ref_shadow_over(color: [f32; 4], alpha: f32, tint: [f32; 4]) -> [f32; 4] {
	let k = alpha * (1.0 - color[3]);
	[color[0] + tint[0] * k, color[1] + tint[1] * k, color[2] + tint[2] * k, color[3] + tint[3] * k]
}

#[test]
fn filter_mirror_and_srgb_math_match_cpu_oracle() {
	let wgsl = format!(
		"{CAPS_PREAMBLE}\n{}\n{}\n{VS_PROBE}
		@fragment
		fn fs_probe(@builtin(position) pos: vec4f) -> @location(0) vec4f {{
			let i = u32(pos.x) * 4u;
			let mode = u32(data[i].x);
			if mode == 0u {{
				let p = i32(data[i + 1u].x);
				let margin = i32(data[i + 1u].y);
				let extent = i32(data[i + 1u].z);
				let size = i32(data[i + 1u].w);
				let inside = data[i + 2u].x > 0.5;
				let m = mirror(p - margin, size);
				let mo = mirrored_offset(p, margin, extent, size, inside);
				let mg = merged_offset(p, margin, extent, size, inside);
				let coord = extract_coord(data[i + 2u].y, mg, data[i + 2u].z);
				return vec4f(f32(m), f32(mo), f32(mg), coord);
			}}
			if mode == 1u {{
				return vec4f(srgb_to_linear_fast(data[i + 1u].xyz), 0.0);
			}}
			return shadow_over(data[i + 1u], data[i].y, data[i + 2u]);
		}}
		",
		include_str!("../../gfx/src/shaders/filter_common.wgsl"),
		include_str!("../../gfx/src/shaders/filter.wgsl"),
	);

	let mut rows = Vec::new();
	let mut expected = Vec::new();
	for (p, margin, extent, size, inside, origin, dim) in [
		(0, 4, 15, 8, false, 10.0, 64.0),  // negative p - margin = -4
		(3, 4, 15, 8, false, 10.0, 64.0),  // straddling -1 and 0
		(4, 4, 15, 8, true, 10.0, 64.0),   // inside region
		(11, 4, 15, 8, false, 10.0, 64.0), // straddling right boundary 7..8
		(14, 4, 15, 8, false, 10.0, 64.0), // mirrored past right edge
		(16, 4, 15, 8, false, 10.0, 64.0), // clamped past slot extent
		(-2, 0, 10, 1, false, 0.0, 16.0),  // degenerate size == 1
	] {
		rows.extend_from_slice(&[
			[0.0, 0.0, 0.0, 0.0],
			[p as f32, margin as f32, extent as f32, size as f32],
			[if inside { 1.0 } else { 0.0 }, origin, dim, 0.0],
			[0.0; 4],
		]);
		let m = ref_mirror(p - margin, size);
		let mo = ref_mirrored_offset(p, margin, extent, size, inside);
		let mg = ref_merged_offset(p, margin, extent, size, inside);
		let coord = (origin + mg as f32 * 0.5 + 0.5) / dim;
		expected.push([m as f32, mo as f32, mg as f32, coord]);
	}
	for rgb in [[0.0, 0.05, 0.15], [0.25, 0.5, 0.75], [0.9, 0.99, 1.0]] {
		rows.extend_from_slice(&[
			[1.0, 0.0, 0.0, 0.0],
			[rgb[0], rgb[1], rgb[2], 0.0],
			[0.0; 4],
			[0.0; 4],
		]);
		let lin = ref_srgb_to_linear_fast(rgb);
		expected.push([lin[0], lin[1], lin[2], 0.0]);
	}
	for (color, alpha, tint) in [
		([0.4, 0.2, 0.1, 0.5], 0.8, [0.0, 0.0, 0.6, 0.6]),
		([0.0, 0.0, 0.0, 0.0], 0.75, [-0.25, 0.5, 1.25, 0.5]),
	] {
		rows.extend_from_slice(&[[2.0, alpha, 0.0, 0.0], color, tint, [0.0; 4]]);
		expected.push(ref_shadow_over(color, alpha, tint));
	}

	let actual = run_float_probe("filter math", &wgsl, 5, &rows, expected.len() as u32);
	for (i, (&got, &want)) in actual.iter().zip(&expected).enumerate() {
		assert_vec4_near(&format!("filter[{i}]"), got, want, 1e-5);
	}
}

// ---------------------------------------------------------------------------
// 4. intro.wgsl probes
// ---------------------------------------------------------------------------

fn ref_oi_round_box_sd(p: [f32; 2], b: [f32; 2], r: f32) -> f32 {
	let rr = r.min(b[0].min(b[1]));
	let q = [p[0].abs() - b[0] + rr, p[1].abs() - b[1] + rr];
	let out = [q[0].max(0.0), q[1].max(0.0)];
	(out[0] * out[0] + out[1] * out[1]).sqrt() + q[0].max(q[1]).min(0.0) - rr
}

fn ref_oi_round_box_normal(p: [f32; 2], b: [f32; 2], r: f32) -> [f32; 2] {
	let rr = r.min(b[0].min(b[1]));
	let s = [if p[0] >= 0.0 { 1.0 } else { -1.0 }, if p[1] >= 0.0 { 1.0 } else { -1.0 }];
	let q = [p[0].abs() - b[0] + rr, p[1].abs() - b[1] + rr];
	if q[0] > 0.0 && q[1] > 0.0 {
		let len = (q[0] * q[0] + q[1] * q[1]).sqrt();
		[q[0] / len * s[0], q[1] / len * s[1]]
	} else if q[0] > q[1] {
		[s[0], 0.0]
	} else {
		[0.0, s[1]]
	}
}

fn ref_oi_step(a: f32, b: f32, x: f32) -> f32 {
	let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
	t * t * (3.0 - 2.0 * t)
}

fn ref_oi_ease_out(x: f32) -> f32 {
	let y = 1.0 - x.clamp(0.0, 1.0);
	1.0 - y * y * y
}

fn ref_oi_ease_in_out(x: f32) -> f32 {
	let y = x.clamp(0.0, 1.0);
	if y < 0.5 {
		4.0 * y * y * y
	} else {
		let z = 2.0 - 2.0 * y;
		1.0 - z * z * z * 0.5
	}
}

fn ref_oi_bayer(x: i32, y: i32) -> f32 {
	let mx = x.rem_euclid(8) as u32;
	let my = y.rem_euclid(8) as u32;
	let z = mx ^ my;
	let v = ((z & 1) << 5)
		| ((mx & 1) << 4)
		| ((z & 2) << 2)
		| ((mx & 2) << 1)
		| ((z & 4) >> 1)
		| ((mx & 4) >> 2);
	(v as f32 + 0.5) / 64.0
}

fn ref_oi_seg(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
	let pa = [p[0] - a[0], p[1] - a[1]];
	let ba = [b[0] - a[0], b[1] - a[1]];
	let denom = (ba[0] * ba[0] + ba[1] * ba[1]).max(1e-6);
	let h = ((pa[0] * ba[0] + pa[1] * ba[1]) / denom).clamp(0.0, 1.0);
	let dx = pa[0] - ba[0] * h;
	let dy = pa[1] - ba[1] * h;
	(dx * dx + dy * dy).sqrt()
}

fn ref_oi_overlap(u: [f32; 2], h: [f32; 2], b: [f32; 4]) -> f32 {
	let sx = (h[0] + b[2] - (u[0] - b[0]).abs()).clamp(0.0, 2.0 * h[0].min(b[2]));
	let sy = (h[1] + b[3] - (u[1] - b[1]).abs()).clamp(0.0, 2.0 * h[1].min(b[3]));
	sx * sy
}

#[test]
fn intro_sdf_easing_and_bayer_match_cpu_oracle() {
	let wgsl = format!(
		"{CAPS_PREAMBLE}\n{}\n{}\n{}\n{}\n{}\n{VS_PROBE}
		@fragment
		fn fs_probe(@builtin(position) pos: vec4f) -> @location(0) vec4f {{
			let i = u32(pos.x) * 3u;
			let mode = u32(data[i].w);
			if mode == 0u {{
				let p = data[i].xy;
				let b = data[i + 1u].xy;
				let r = data[i + 1u].z;
				let sd = oi_round_box_sd(p, b, r);
				let n = oi_round_box_normal(p, b, r);
				return vec4f(n, sd, 0.0);
			}}
			if mode == 1u {{
				let a = data[i].x;
				let b = data[i].y;
				let x = data[i].z;
				return vec4f(oi_step(a, b, x), oi_ease_out(x), oi_ease_in_out(x), oi_bayer(data[i + 1u].xy));
			}}
			let seg = oi_seg(data[i].xy, data[i + 1u].xy, data[i + 1u].zw);
			let ov = oi_overlap(data[i].xy, data[i + 2u].xy, data[i + 2u]);
			return vec4f(seg, oi_overlap(data[i].xy, data[i + 1u].xy, data[i + 2u]), ov, 0.0);
		}}
		",
		include_str!("../../gfx/src/shaders/shape_math.wgsl"),
		include_str!("../../gfx/src/shaders/shape_data.wgsl"),
		include_str!("../../gfx/src/shaders/common.wgsl"),
		include_str!("../../gfx/src/shaders/path_inline.wgsl"),
		include_str!("../src/gpu/intro.wgsl"),
	)
	.replace("SAMPLING", "center");

	let mut rows = Vec::new();
	let mut expected = Vec::new();

	// Mode 0: oi_round_box_sd & oi_round_box_normal across interior, corners,
	// edges.
	for (p, b, r) in [
		([0.0, 0.0], [50.0, 20.0], 8.0),     // center: SD = -20.0
		([-45.0, -15.0], [50.0, 20.0], 8.0), // TL corner interior
		([50.0, 20.0], [50.0, 20.0], 8.0),   // BR corner outside
		([20.0, -25.0], [50.0, 20.0], 8.0),  // above top straight edge
		([-60.0, 5.0], [50.0, 20.0], 30.0),  // r clamped to min(b.x, b.y)
	] {
		rows.extend_from_slice(&[[p[0], p[1], 0.0, 0.0], [b[0], b[1], r, 0.0], [0.0; 4]]);
		let sd = ref_oi_round_box_sd(p, b, r);
		let n = ref_oi_round_box_normal(p, b, r);
		expected.push([n[0], n[1], sd, 0.0]);
	}

	// Mode 1: oi_step (ascending & descending), oi_ease_out, oi_ease_in_out,
	// plus full 8x8 Bayer lattice.
	let mut bayer_start = expected.len();
	let ease_cases = [
		(0.0, 1.0, -0.25),
		(0.0, 1.0, 0.25),
		(0.0, 1.0, 0.5),
		(0.0, 1.0, 0.75),
		(0.0, 1.0, 1.25),
		(10.0, 2.0, 4.0), // descending step: a > b
	];
	for &(a, b, x) in &ease_cases {
		rows.extend_from_slice(&[[a, b, x, 1.0], [3.0, 5.0, 0.0, 0.0], [0.0; 4]]);
		expected.push([
			ref_oi_step(a, b, x),
			ref_oi_ease_out(x),
			ref_oi_ease_in_out(x),
			ref_oi_bayer(3, 5),
		]);
	}
	bayer_start += ease_cases.len();
	for y in -4..4 {
		for x in -4..4 {
			rows.extend_from_slice(&[[0.0, 1.0, 0.5, 1.0], [x as f32, y as f32, 0.0, 0.0], [0.0; 4]]);
			expected.push([0.5, 0.875, 0.5, ref_oi_bayer(x, y)]);
		}
	}

	// Mode 2: oi_seg & oi_overlap.
	for (p, a, b, box_rect) in [
		([5.0, 4.0], [0.0, 0.0], [10.0, 0.0], [5.0, 4.0, 3.0, 2.0]),
		([-3.0, 4.0], [0.0, 0.0], [10.0, 0.0], [0.0, 0.0, 4.0, 4.0]),
		([2.0, 2.0], [2.0, 2.0], [2.0, 2.0], [20.0, 20.0, 2.0, 2.0]), /* degenerate segment +
		                                                               * disjoint overlap */
	] {
		rows.extend_from_slice(&[[p[0], p[1], 0.0, 2.0], [a[0], a[1], b[0], b[1]], box_rect]);
		let seg = ref_oi_seg(p, a, b);
		let ov1 = ref_oi_overlap(p, a, box_rect);
		let ov2 = ref_oi_overlap(p, [box_rect[0], box_rect[1]], box_rect);
		expected.push([seg, ov1, ov2, 0.0]);
	}

	// common.wgsl declares `data` at @group(0) @binding(3).
	let actual = run_float_probe("intro math", &wgsl, 3, &rows, expected.len() as u32);
	for (i, (&got, &want)) in actual.iter().zip(&expected).enumerate() {
		assert_vec4_near(&format!("intro[{i}]"), got, want, 1e-5);
	}
	// Verify all 64 8x8 Bayer cells form a complete permutation of (0..64 +
	// 0.5)/64.
	let mut bayer_bins: Vec<u32> = actual[bayer_start..bayer_start + 64]
		.iter()
		.map(|px| (px[3] * 64.0 - 0.5).round() as u32)
		.collect();
	bayer_bins.sort_unstable();
	assert_eq!(bayer_bins, (0..64).collect::<Vec<u32>>());
}

// ---------------------------------------------------------------------------
// 5. dissolve.wgsl probes
// ---------------------------------------------------------------------------

const fn ref_pcg_hash(x: u32) -> u32 {
	let s = x.wrapping_mul(747796405).wrapping_add(2891336453);
	let w = ((s >> ((s >> 28).wrapping_add(4))) ^ s).wrapping_mul(277803737);
	(w >> 22) ^ w
}

fn ref_hash_unit(x: u32) -> f32 {
	(ref_pcg_hash(x) >> 8) as f32 / 16777216.0
}

#[test]
fn dissolve_pcg_hash_unit_is_bit_exact_with_cpu_oracle() {
	let wgsl = format!(
		"{CAPS_PREAMBLE}\n{}\n{}\n{}\n{}\n{}\n{VS_PROBE}
		@fragment
		fn fs_probe(@builtin(position) pos: vec4f) -> @location(0) vec4f {{
			let row = bitcast<vec4u>(data[u32(pos.x)]);
			return vec4f(
				hash_unit(row.x),
				hash_unit(row.y),
				hash_unit(row.z),
				hash_unit(row.w),
			);
		}}
		",
		include_str!("../../gfx/src/shaders/shape_math.wgsl"),
		include_str!("../../gfx/src/shaders/shape_data.wgsl"),
		include_str!("../../gfx/src/shaders/filter_common.wgsl"),
		include_str!("../../gfx/src/shaders/filter_spatial.wgsl"),
		include_str!("../src/gpu/dissolve.wgsl"),
	);
	let keys: &[[u32; 4]] = &[
		[0, 1, 2, 3],
		[u32::MAX, u32::MAX - 1, 0x8000_0000, 0x7fff_ffff],
		[(-1_i32) as u32, (-42_i32) as u32, 0xdead_beef, 0x1234_5678],
		[7, 42, 1337, 0xcafe_babe],
	];
	let rows: Vec<[f32; 4]> = keys.iter().map(|k| k.map(f32::from_bits)).collect();
	let actual = run_float_probe("dissolve pcg", &wgsl, 5, &rows, rows.len() as u32);
	for (i, (&got, &k)) in actual.iter().zip(keys).enumerate() {
		let want = k.map(ref_hash_unit);
		// 24-bit numerator / 2^24 is exact in IEEE 754 f32: zero ULP tolerance.
		assert_vec4_near(&format!("dissolve_pcg[{i}]"), got, want, 0.0);
	}
}
