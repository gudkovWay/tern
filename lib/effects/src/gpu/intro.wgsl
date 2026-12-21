// `omp-intro()` paint (intro.rs): omp's welcome intro in cells, compiled into
// the primitive shader. Rows after the header: size, pattern, layer; time,
// clear, sky, device px per px; the lockup mark's middle and its logo's width;
// the ink; omp's pink, violet, cyan and blue (straight sRGB).
//
// Geometry is in px from the horizon's middle, y up (`q`). omp's mark is
// drawn in its viewBox units (`u`: 14 16 36 30, y down), placed by its middle
// (`mc`, in q) and px per unit (`ms`).

// A glyph cell and a braille cell, px. Module constants: a function-local
// constant `let` passed on through calls trips naga's override pass (the
// MSL backend rejects the function).
const OI_GLYPH: vec2f = vec2f(9.0, 18.0);
const OI_DOT: vec2f = vec2f(8.0, 16.0);

struct OiFrame {
	ink:   vec3f,
	c0:    vec3f,
	c1:    vec3f,
	c2:    vec3f,
	c3:    vec3f,
	// the clock, seconds
	t:     f32,
	// one device px, in px
	px:    f32,
	// the room from the horizon up to the composer's top and the pane's top
	clear: f32,
	sky:   f32,
	// the mark's middle and px per unit
	mc:    vec2f,
	ms:    f32,
	// how far the burst's mark has handed over to the lockup's, 0–1
	fade:  f32,
}

fn oi_sat(x: f32) -> f32 {
	return clamp(x, 0.0, 1.0);
}

// Hermite step from `a` to `b`, either way round.
fn oi_step(a: f32, b: f32, x: f32) -> f32 {
	let t = oi_sat((x - a) / (b - a));
	return t * t * (3.0 - 2.0 * t);
}

fn oi_span(x: f32, a: f32, b: f32) -> f32 {
	return oi_sat((x - a) / (b - a));
}

fn oi_ease_out(x: f32) -> f32 {
	let y = 1.0 - oi_sat(x);
	return 1.0 - y * y * y;
}

fn oi_ease_in_out(x: f32) -> f32 {
	let y = oi_sat(x);
	if y < 0.5 {
		return 4.0 * y * y * y;
	}
	let z = 2.0 - 2.0 * y;
	return 1.0 - z * z * z * 0.5;
}

fn oi_hash(p: vec2f) -> f32 {
	return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
}

// Smooth value noise, 0–1.
fn oi_noise(p: vec2f) -> f32 {
	let i = floor(p);
	let f = fract(p);
	let u = f * f * (3.0 - 2.0 * f);
	let a = oi_hash(i);
	let b = oi_hash(i + vec2f(1.0, 0.0));
	let c = oi_hash(i + vec2f(0.0, 1.0));
	let d = oi_hash(i + vec2f(1.0, 1.0));
	return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// The ordered-dither threshold of lattice point `i`, in (0, 1): 8×8 Bayer.
fn oi_bayer(i: vec2f) -> f32 {
	let m = vec2u(i - 8.0 * floor(i / 8.0));
	let z = m.x ^ m.y;
	let v = ((z & 1u) << 5u) | ((m.x & 1u) << 4u) | ((z & 2u) << 2u) | ((m.x & 2u) << 1u)
		| ((z & 4u) >> 1u) | ((m.x & 4u) >> 2u);
	return (f32(v) + 0.5) / 64.0;
}

// omp's colors around a turn.
fn oi_pal(f: OiFrame, x: f32) -> vec3f {
	let y = fract(x) * 4.0;
	if y < 1.0 {
		return mix(f.c0, f.c1, y);
	}
	if y < 2.0 {
		return mix(f.c1, f.c2, y - 1.0);
	}
	if y < 3.0 {
		return mix(f.c2, f.c3, y - 2.0);
	}
	return mix(f.c3, f.c0, y - 3.0);
}

// Disjoint rectangles of the mark in viewBox units: center and half-size.
const OI_BAR: vec4f = vec4f(32.0, 19.0, 18.0, 3.0);
const OI_LONG: vec4f = vec4f(38.0, 34.0, 3.0, 12.0);
const OI_SHORT: vec4f = vec4f(26.0, 28.0, 3.0, 6.0);
const OI_DIM: vec4f = vec4f(26.0, 37.0, 3.0, 3.0);

fn oi_box(p: vec2f, b: vec4f) -> f32 {
	let d = abs(p - b.xy) - b.zw;
	return length(max(d, vec2f(0.0))) + min(max(d.x, d.y), 0.0);
}

// q in the mark's units.
fn oi_unit(f: OiFrame, q: vec2f) -> vec2f {
	return vec2f(q.x - f.mc.x, f.mc.y - q.y) / f.ms + vec2f(32.0, 31.0);
}

// The mark's bar and stems, in units.
fn oi_stem(u: vec2f) -> f32 {
	return min(oi_box(u, OI_BAR), min(oi_box(u, OI_LONG), oi_box(u, OI_SHORT)));
}

// The mark's half-lit square under its short stem, in units.
fn oi_dim(u: vec2f) -> f32 {
	return oi_box(u, OI_DIM);
}

// Area of the intersection of a glyph cell (center u, half-size h) with b.
fn oi_overlap(u: vec2f, h: vec2f, b: vec4f) -> f32 {
	let span = clamp(h + b.zw - abs(u - b.xy), vec2f(0.0), 2.0 * min(h, b.zw));
	return span.x * span.y;
}

// Fractions of the cell occupied and lit by the mark. Integrate over the
// whole cell so even a stem narrower than a glyph moves continuously.
fn oi_mark_cell(f: OiFrame, q: vec2f) -> vec2f {
	let u = oi_unit(f, q);
	let h = OI_GLYPH * (0.5 / f.ms);
	let solid = oi_overlap(u, h, OI_BAR) + oi_overlap(u, h, OI_LONG) + oi_overlap(u, h, OI_SHORT);
	let dim = oi_overlap(u, h, OI_DIM);
	return min(vec2f(1.0), vec2f(solid + dim, solid + 0.5 * dim) / (4.0 * h.x * h.y));
}

// Signed distance (px) from q to the mark.
fn oi_mark_sd(f: OiFrame, q: vec2f) -> f32 {
	let u = oi_unit(f, q);
	return min(oi_stem(u), oi_dim(u)) * f.ms;
}

// 1 inside the mark, 0.5 in its square, else 0.
fn oi_mark_in(f: OiFrame, q: vec2f) -> f32 {
	let u = oi_unit(f, q);
	if oi_stem(u) < 0.0 {
		return 1.0;
	}
	return select(0.0, 0.5, oi_dim(u) < 0.0);
}

// The logo's gradient: pink, violet, cyan from its top left.
fn oi_mark_color(f: OiFrame, q: vec2f) -> vec3f {
	let u = oi_unit(f, q);
	let g = oi_sat(((u.x - 14.0) / 36.0 + (u.y - 16.0) / 30.0) * 0.5);
	if g < 0.5 {
		return mix(f.c0, f.c1, g * 2.0);
	}
	return mix(f.c1, f.c2, g * 2.0 - 1.0);
}

// Coverage of signed distance `d` (px), `px` being one device px.
fn oi_cover(d: f32, px: f32) -> f32 {
	return oi_sat(0.5 - d / px);
}

fn oi_seg(p: vec2f, a: vec2f, b: vec2f) -> f32 {
	let pa = p - a;
	let ba = b - a;
	let h = oi_sat(dot(pa, ba) / max(dot(ba, ba), 1e-6));
	return length(pa - ba * h);
}

// Signed distance (px) from `g`, in a cell of size `s` (y down), to the ink
// of the density ramp's glyph `id`: 1 . 2 : 3 - 4 = 5 + 6 * 7 #; any other is
// blank.
fn oi_glyph(id: u32, g: vec2f, s: vec2f) -> f32 {
	let w = max(0.55, 0.06 * s.x);
	let r = max(0.85, 0.11 * s.x);
	var d = 1e4;
	switch id {
		case 1u: {
			d = length(g - vec2f(0.5, 0.76) * s) - r;
		}
		case 2u: {
			d = min(length(g - vec2f(0.5, 0.76) * s), length(g - vec2f(0.5, 0.42) * s)) - r;
		}
		case 3u: {
			d = oi_seg(g, vec2f(0.2, 0.57) * s, vec2f(0.8, 0.57) * s) - w;
		}
		case 4u: {
			d = min(
				oi_seg(g, vec2f(0.2, 0.48) * s, vec2f(0.8, 0.48) * s),
				oi_seg(g, vec2f(0.2, 0.66) * s, vec2f(0.8, 0.66) * s),
			) - w;
		}
		case 5u: {
			let c = vec2f(0.5, 0.57) * s;
			let arm = 0.32 * s.x;
			d = min(
				oi_seg(g, c - vec2f(arm, 0.0), c + vec2f(arm, 0.0)),
				oi_seg(g, c - vec2f(0.0, arm), c + vec2f(0.0, arm)),
			) - w;
		}
		case 6u: {
			let c = vec2f(0.5, 0.46) * s;
			let arm = 0.34 * s.x;
			let up = vec2f(0.866, 0.5) * arm;
			let down = vec2f(0.866, -0.5) * arm;
			d = min(
				oi_seg(g, c - vec2f(0.0, arm), c + vec2f(0.0, arm)),
				min(oi_seg(g, c - up, c + up), oi_seg(g, c - down, c + down)),
			) - w;
		}
		case 7u: {
			d = min(
				min(
					oi_seg(g, vec2f(0.38, 0.3) * s, vec2f(0.33, 0.8) * s),
					oi_seg(g, vec2f(0.68, 0.3) * s, vec2f(0.63, 0.8) * s),
				),
				min(
					oi_seg(g, vec2f(0.14, 0.46) * s, vec2f(0.86, 0.46) * s),
					oi_seg(g, vec2f(0.14, 0.64) * s, vec2f(0.86, 0.64) * s),
				),
			) - w;
		}
		default: {}
	}
	return d;
}

// How cloudy the sky is over cell middle `c`: two layers drifting opposite
// ways.
fn oi_cloud(c: vec2f, t: f32) -> f32 {
	let n = oi_noise(vec2f(c.x / 120.0 - t * 0.35, c.y / 55.0)) * 0.65
		+ oi_noise(vec2f(c.x / 55.0 + t * 0.6, c.y / 26.0 + 5.0)) * 0.35;
	return oi_step(0.3, 0.78, n);
}

// The sky the band keeps: an ellipse over the horizon's middle.
fn oi_sky(q: vec2f) -> f32 {
	return oi_sat(1.0 - length(q / vec2f(700.0, 300.0))) * step(0.0, q.y);
}

// Glyphs: a ring of glyphs bursts from the horizon leaving cloud; the mark
// decodes in # cells; then every cell steps down the ramp, the edges first.
fn oi_burst_glyphs(f: OiFrame, q: vec2f) -> vec4f {
	let t = f.t;
	let s = OI_GLYPH;
	let ci = floor(q / s);
	let cq = (ci + 0.5) * s;
	let g = vec2f(q.x - ci.x * s.x, (ci.y + 1.0) * s.y - q.y);
	let h = oi_hash(ci + 3.1);
	let d = length(vec2f(cq.x * 0.55, cq.y));
	let r = 900.0 * pow(t, 1.2);
	let inside = oi_step(r + 10.0, r - 50.0, d);
	let z = (d - r) / 24.0;
	let front = exp(-z * z) * (1.0 - oi_step(0.5, 0.85, t));
	var dens = inside * oi_cloud(cq, t) * (0.3 + 0.7 * exp(-abs(cq.y) / 240.0)) + front;
	let sd = oi_mark_sd(f, cq);
	dens = max(dens, inside * exp(-max(sd, 0.0) / 16.0) * 0.75);
	let life = oi_sat((1.5 - 0.62 * oi_sat(d / 620.0) + 0.12 * h - t) / 0.22);
	dens *= life;
	let id = u32(clamp(floor(dens * 8.0 + (h - 0.5) * 0.8), 0.0, 7.0));
	let lit = oi_sat(front * 1.4 + exp(-abs(cq.y) / 70.0) * 0.8 * inside * life);
	let col = mix(f.ink, oi_pal(f, cq.x / 1500.0 + 0.08 * t + 0.55), lit);
	let a = mix(0.3, 0.62, oi_sat(dens));
	let cloud = vec4f(col, 1.0) * a * oi_cover(oi_glyph(id, g, s), f.px);
	if sd >= 0.5 * length(s) || f.fade >= 1.0 {
		return cloud;
	}
	let reveal = oi_cover(length(cq - f.mc) * 0.6 - r, 0.6 * length(s));
	let cell = oi_mark_cell(f, cq) * (1.0 - f.fade) * reveal;
	let code = select(7u, 1u + u32(oi_hash(ci + floor(t * 26.0)) * 6.99), t < 0.3 + 0.3 * h);
	let mark = vec4f(oi_mark_color(f, cq), 1.0) * oi_cover(oi_glyph(code, g, s), f.px);
	return cloud * (1.0 - cell.x) + mark * cell.y;
}

// The crest (px over the horizon) of hill range `k` at `x`: 0 the farthest,
// highest and slowest; 2 the nearest.
fn oi_ridge(x: f32, t: f32, k: f32) -> f32 {
	let sc = 280.0 - 60.0 * k;
	let w = exp2(k);
	let peak = 1.0 - abs(2.0 * oi_noise(vec2f(x / sc - t * 0.06 * w, 3.0 + 11.0 * k)) - 1.0);
	let rough = oi_noise(vec2f(x / (0.25 * sc) - t * 0.2 * w, 7.0 + 11.0 * k));
	let base = select(select(20.0, 95.0, k < 1.5), 190.0, k < 0.5);
	let amp = select(select(110.0, 150.0, k < 1.5), 190.0, k < 0.5);
	return base + amp * (peak * peak * 0.85 + rough * 0.15);
}

// At height `y` over `x`: (shade, 1 on a crest) of the nearest hill range
// under it, nearer ranges denser and thinning with depth; zero above all.
fn oi_hills(x: f32, y: f32, t: f32, ch: f32) -> vec2f {
	var crest = oi_ridge(x, t, 2.0);
	var dense = 0.62;
	if y >= crest {
		crest = oi_ridge(x, t, 1.0);
		dense = 0.36;
	}
	if y >= crest {
		crest = oi_ridge(x, t, 0.0);
		dense = 0.18;
	}
	if y >= crest {
		return vec2f(0.0);
	}
	let depth = crest - y;
	if depth < 0.36 * ch {
		return vec2f(1.0, 1.0);
	}
	return vec2f(dense * mix(1.0, 0.45, oi_sat(depth / 60.0)), 0.0);
}

// Braille: a printhead sweeps down the pane printing hills (mirrored under
// the horizon) and the mark; then every dot drops out, shuffled.
fn oi_burst_braille(f: OiFrame, q: vec2f) -> vec4f {
	let t = f.t;
	let s = OI_DOT;
	let ci = floor(q / s);
	let gq = q - ci * s;
	let cx = select(0.0, 1.0, gq.x > 0.5 * s.x);
	let ry = clamp(floor(gq.y / (0.25 * s.y)), 0.0, 3.0);
	let pq = ci * s + vec2f((0.3 + 0.4 * cx) * s.x, (0.17 + 0.22 * ry) * s.y);
	let lat = vec2f(2.0 * ci.x + cx, 4.0 * ci.y + ry);
	let hd = oi_hash(lat * 0.73 + 1.7);
	let head = f.sky + 30.0 - 1900.0 * t;
	let below = pq.y < 0.0;
	let hl = oi_hills(pq.x, abs(pq.y), t, s.y);
	var on = select(
		step(oi_bayer(lat), hl.x * select(1.0, 0.4, below)),
		select(1.0, step(0.5, hd), below),
		hl.y > 0.0,
	);
	var col = f.ink;
	var a = select(0.55, 0.3, below);
	if hl.y > 0.0 {
		col = mix(f.ink, oi_pal(f, pq.x / 1400.0 + 0.6), 0.55);
		a = select(0.8, 0.4, below);
	}
	let li = oi_mark_in(f, pq);
	let mark = li > 0.0 && f.fade < 1.0;
	if mark {
		on = 1.0;
		col = oi_mark_color(f, pq);
		a = li * (1.0 - f.fade);
	} else if f.fade < 1.0 && oi_mark_sd(f, pq) < 7.0 {
		on = 0.0;
	}
	let life = select(oi_sat((0.92 + 0.42 * hd - t) / 0.12), 1.0, mark);
	let cov = oi_cover(length(q - pq) - 1.2 * life, f.px) * life;
	let c = vec4f(col, 1.0) * a * on * cov * step(head, pq.y);
	let z = (head - q.y) / 2.2;
	let line = (exp(-z * z) * 0.9
		+ exp(-max(q.y - head, 0.0) / 36.0) * step(head, q.y) * 0.12) * (1.0 - oi_step(0.42, 0.52, t));
	let hc = vec4f(oi_pal(f, q.x / 1300.0 + t), 1.0) * line;
	return hc + c * (1.0 - hc.a);
}

// The glyph band: clouds in the ink over the horizon, violet near its middle.
fn oi_band_glyphs(f: OiFrame, q: vec2f) -> vec4f {
	let s = OI_GLYPH;
	let ci = floor(q / s);
	let cq = (ci + 0.5) * s;
	let g = vec2f(q.x - ci.x * s.x, (ci.y + 1.0) * s.y - q.y);
	let h = oi_hash(ci + 3.1);
	let v = oi_sky(cq) * oi_cloud(cq, f.t) * 0.85;
	let id = u32(clamp(floor(v * 8.0 + (h - 0.5) * 0.8), 0.0, 7.0));
	let glow = exp(-cq.y / 60.0) * exp(-cq.x * cq.x / 160000.0);
	let col = mix(f.ink, f.c1, oi_sat(glow * 0.8));
	return vec4f(col, 1.0) * 0.3 * oi_cover(oi_glyph(id, g, s), f.px);
}

// The braille band: low hills over the horizon, their crests half violet.
fn oi_band_braille(f: OiFrame, q: vec2f) -> vec4f {
	let s = OI_DOT;
	let ci = floor(q / s);
	let gq = q - ci * s;
	let cx = select(0.0, 1.0, gq.x > 0.5 * s.x);
	let ry = clamp(floor(gq.y / (0.25 * s.y)), 0.0, 3.0);
	let pq = ci * s + vec2f((0.3 + 0.4 * cx) * s.x, (0.17 + 0.22 * ry) * s.y);
	let lat = vec2f(2.0 * ci.x + cx, 4.0 * ci.y + ry);
	let sky = oi_sky(pq);
	if sky <= 0.0 {
		return vec4f(0.0);
	}
	let hl = oi_hills(pq.x, pq.y * 2.4, f.t, s.y * 2.4);
	let crest = hl.y > 0.0;
	let on = select(step(oi_bayer(lat), hl.x), 1.0, crest);
	let col = select(f.ink, mix(f.ink, f.c1, 0.5), crest);
	let a = select(0.4, 0.6, crest);
	return vec4f(col, 1.0) * a * sky * on * oi_cover(length(q - pq) - 1.0, f.px);
}

// Rounded-box signed distance (px) centered at origin: half-size `b`, radius `r`.
fn oi_round_box_sd(p: vec2f, b: vec2f, r: f32) -> f32 {
	let rr = min(r, min(b.x, b.y));
	let q = abs(p) - b + vec2f(rr);
	return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - rr;
}

// Analytic outward unit normal for the rounded box around `p`.
fn oi_round_box_normal(p: vec2f, b: vec2f, r: f32) -> vec2f {
	let rr = min(r, min(b.x, b.y));
	let s = vec2f(select(-1.0, 1.0, p.x >= 0.0), select(-1.0, 1.0, p.y >= 0.0));
	let q = abs(p) - b + vec2f(rr);
	if q.x > 0.0 && q.y > 0.0 {
		return normalize(q) * s;
	}
	if q.x > q.y {
		return vec2f(s.x, 0.0);
	}
	return vec2f(0.0, s.y);
}

// 2D hash returning independent (x, y) in [0, 1).
fn oi_hash2(p: vec2f) -> vec2f {
	let h1 = fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
	let h2 = fract(sin(dot(p, vec2f(269.5, 183.3))) * 43758.5453);
	return vec2f(h1, h2);
}

// Palette blend across ember (c0) -> violet (c1) -> cyan (c2) -> blue (c3)
// around the composer perimeter.
fn oi_orbit_hue(f: OiFrame, q: vec2f, t: f32) -> vec3f {
	let ang = atan2(q.y, q.x) / 6.2831853 + 0.5;
	let phase = fract(ang + t * 0.035 + 0.12);
	if phase < 0.36 {
		return mix(f.c0, f.c1, phase / 0.36);
	}
	if phase < 0.68 {
		return mix(f.c1, f.c2, (phase - 0.36) / 0.32);
	}
	if phase < 0.86 {
		return mix(f.c2, f.c3, (phase - 0.68) / 0.18);
	}
	return mix(f.c3, f.c0, (phase - 0.86) / 0.14);
}

// Single parallax layer of gravitationally lensed particles curving smoothly
// around the rounded box `box_half` with corner radius `box_r`.
fn oi_orbit_layer(
	f: OiFrame,
	q: vec2f,
	box_half: vec2f,
	box_r: f32,
	d: f32,
	n: vec2f,
	cell: f32,
	speed: f32,
	seed: f32,
	size_scale: f32,
	energy: f32,
) -> vec4f {
	let tang = vec2f(-n.y, n.x);
	let falloff = 96.0 + 36.0 * seed;
	let lens = exp(-max(d, 0.0) / falloff);
	// Radial lensing pushes stream trajectories smoothly around corners while
	// tangential drift gives calm orbital motion.
	let drift = f.t * speed * (1.0 + 0.35 * energy);
	let swirl = lens * (26.0 + 18.0 * energy);
	let warped = q - n * (lens * 28.0) + tang * (swirl + drift) + vec2f(drift * 0.32, -drift * 0.18);
	let base_cell = floor(warped / cell - vec2f(0.5));
	var acc = vec4f(0.0);
	for (var dy = 0; dy <= 1; dy++) {
		for (var dx = 0; dx <= 1; dx++) {
			let ci = base_cell + vec2f(f32(dx), f32(dy));
			let rnd = oi_hash2(ci + vec2f(seed * 19.3, seed * 37.7));
			let h3 = oi_hash(ci * 1.37 + vec2f(seed * 7.1, 13.7));
			// Sparse organic density so particles feel like crisp cosmic dust.
			if h3 < 0.34 {
				continue;
			}
			let jitter = (rnd - vec2f(0.5)) * 0.72 + vec2f(0.5);
			let center = (ci + jitter) * cell;
			let dist = length(warped - center);
			let rad = (0.55 + 0.95 * fract(h3 * 7.13)) * size_scale;
			let core = oi_cover(dist - rad, f.px * 1.15);
			let halo = exp(-dist * dist / max(rad * rad * 8.5, 2.5)) * 0.24;
			let twinkle = 0.68 + 0.32 * sin(f.t * (1.1 + 1.4 * rnd.x) + h3 * 6.2831853);
			let near_rim = exp(-max(d, 0.0) / 115.0);
			let hue = oi_orbit_hue(f, q, f.t);
			let col = mix(f.ink, hue, oi_sat(near_rim * 0.85 + 0.18 * rnd.y));
			let alpha = (core * 0.88 + halo) * twinkle * (0.48 + 0.52 * near_rim);
			acc += vec4f(col * alpha, alpha);
		}
	}
	return acc;
}

// Continuous gravitational-lensing orbital field around the floating composer.
// `f.sky` carries composer half-width (fallback 368px), `f.clear` half-height
// (fallback 66px), and `f.ms` (logo width slot) gentle reactivity energy 0..1.
fn oi_band_orbit(f: OiFrame, q: vec2f, size: vec2f) -> vec4f {
	let hx = select(368.0, f.sky, f.sky > 16.0);
	let hy = select(66.0, f.clear, f.clear > 16.0);
	let box_half = vec2f(hx, hy);
	let box_r = min(26.0, hy * 0.55);
	let energy = oi_sat(f.ms / 32.0);
	let d = oi_round_box_sd(q, box_half, box_r);
	// Keep the composer interior quiet so input text stays 100% crisp.
	let outside = oi_step(-2.0, 16.0, d);
	if outside <= 0.001 {
		return vec4f(0.0);
	}
	// Smooth outer elliptical vignette so edges never clip starkly.
	let extent = max(vec2f(hx + 340.0, hy + 260.0), vec2f(size.x * 0.48, size.y * 0.48));
	let radial = length(q / extent);
	let vig = 1.0 - oi_step(0.45, 0.98, radial);
	if vig <= 0.001 {
		return vec4f(0.0);
	}
	let n = oi_round_box_normal(q, box_half, box_r);
	let breathe = 0.88 + 0.12 * sin(f.t * 0.85);
	let p0 = oi_orbit_layer(f, q, box_half, box_r, d, n, 46.0, 11.0, 1.0, 1.15, energy);
	let p1 = oi_orbit_layer(f, q, box_half, box_r, d, n, 30.0, -7.5, 2.0, 0.82, energy);
	let p2 = oi_orbit_layer(f, q, box_half, box_r, d, n, 20.0, 4.5, 3.0, 0.58, energy);
	var stars = p0 * 0.72 + p1 * 0.46 + p2 * 0.28;
	// Subtle luminous ember -> violet -> cyan horizon hugging the outer bezel.
	let rim_glow = exp(-max(d, 0.0) / (44.0 + 14.0 * energy)) * (0.11 + 0.06 * energy) * breathe;
	let thin_arc = exp(-abs(d - 14.0) / 10.0) * (0.07 + 0.05 * energy) * breathe;
	let hue = oi_orbit_hue(f, q, f.t);
	let halo = vec4f(hue * (rim_glow + thin_arc), rim_glow + thin_arc);
	let combined = (stars * (0.72 + 0.22 * energy) + halo) * outside * vig;
	return clamp(combined, vec4f(0.0), vec4f(1.0));
}

// Launch burst for OrbitField: an expanding aperture wave awakens the lensed
// particle field around the composer while the mark gathers and lands into the
// lockup.
fn oi_burst_orbit(f: OiFrame, q: vec2f) -> vec4f {
	let t = f.t;
	let hy = max(f.clear, 64.0);
	let box_half = vec2f(368.0, hy);
	let box_r = min(26.0, hy * 0.55);
	let d = oi_round_box_sd(q, box_half, box_r);
	let outside = oi_step(-2.0, 14.0, d);
	let wave_r = 780.0 * pow(t, 1.15);
	let front_z = (d - wave_r) / 28.0;
	let front = exp(-front_z * front_z) * (1.0 - oi_step(0.45, 0.92, t)) * outside;
	let n = oi_round_box_normal(q, box_half, box_r);
	let inside_wave = oi_step(wave_r + 16.0, wave_r - 48.0, d) * outside;
	let life = 1.0 - oi_step(0.75, 1.55, t);
	let p0 = oi_orbit_layer(f, q, box_half, box_r, d, n, 36.0, 26.0, 1.0, 1.25, 1.0);
	let hue = oi_orbit_hue(f, q, t * 2.4);
	let ring = vec4f(hue * (front * 0.42), front * 0.42);
	let field = p0 * (inside_wave * life * 0.85) + ring;
	if f.fade >= 1.0 {
		return field;
	}
	let sd = oi_mark_sd(f, q);
	if sd >= 8.0 {
		return field;
	}
	let reveal = oi_cover(length(q - f.mc) * 0.55 - wave_r, 14.0);
	let mark_in = oi_mark_in(f, q);
	let cov = oi_cover(sd, f.px) * mark_in * (1.0 - f.fade) * reveal;
	let sparkle = 0.78 + 0.22 * oi_noise(q * 0.18 + vec2f(t * 4.0, -t * 2.5));
	let mark = vec4f(oi_mark_color(f, q) * sparkle, 1.0) * cov;
	return field * (1.0 - cov) + mark;
}

// The lockup mark filled with the medium, `p` px from the logo's middle (y
// down): scanning glyph rows, flickering braille dots, or orbital starlight.
fn oi_mark(f: OiFrame, p: vec2f, pattern: u32) -> vec4f {
	let q = vec2f(p.x, -p.y);
	let u = oi_unit(f, q);
	let k = f.ms / f.px;
	let cov = max(oi_sat(0.5 - oi_stem(u) * k), oi_sat(0.5 - oi_dim(u) * k) * 0.5);
	if cov <= 0.0 {
		return vec4f(0.0);
	}
	let t = f.t;
	var m = 1.0;
	switch pattern {
		case 0u: {
			let row = floor(p.y / 3.0);
			let scan = step(0.42, oi_noise(vec2f(p.x / 3.0 - t * 5.0 + row * 7.0, row * 1.3)));
			m = 0.35 + 0.65 * step(fract(p.y / 3.0), 0.55) * scan;
		}
		case 1u: {
			let c = floor(p / 2.4);
			let o = p - (c + 0.5) * 2.4;
			let lit = step(0.45, oi_noise(c * 0.6 + vec2f(t * 3.0, 0.0)));
			m = 0.3 + 0.7 * lit * oi_cover(length(o) - 0.75, f.px);
		}
		default: {
			let ang = atan2(p.y, p.x);
			let sweep = 0.68 + 0.32 * sin(ang * 2.0 - t * 2.2 + length(p) * 0.14);
			let speck = oi_noise(p * 0.35 + vec2f(t * 1.2, -t * 0.9));
			m = clamp(sweep * (0.72 + 0.35 * speck), 0.45, 1.0);
		}
	}
	return vec4f(oi_mark_color(f, q), 1.0) * m * cov;
}

fn paint_main(pr: Prim, p: vec2f, fp: vec2f) -> vec4f {
	let head = data[pr.paint];
	let a = data[pr.paint + 1u];
	let b = data[pr.paint + 2u];
	let m = data[pr.paint + 3u];
	let size = max(a.xy, vec2f(1.0));
	let pattern = u32(a.z + 0.5);
	let local = p - head.zw;
	var f: OiFrame;
	f.ink = data[pr.paint + 4u].rgb;
	f.c0 = data[pr.paint + 5u].rgb;
	f.c1 = data[pr.paint + 6u].rgb;
	f.c2 = data[pr.paint + 7u].rgb;
	f.c3 = data[pr.paint + 8u].rgb;
	f.t = max(b.x, 0.0);
	f.clear = b.y;
	f.sky = b.z;
	f.px = 1.0 / max(b.w, 1e-3);
	var c = vec4f(0.0);
	switch u32(a.w + 0.5) {
		case 0u: {
			// The horizon at the tile's middle. The mark starts large in the
			// room over the composer, then lands on the lockup's.
			let q = vec2f(local.x - 0.5 * size.x, 0.5 * size.y - local.y);
			let small = max(m.z, 1.0) / 44.0;
			let room = max(f.sky - f.clear, 30.0 * small);
			let big = clamp(0.7 * room / 30.0, small, 8.0);
			let k = oi_ease_in_out(oi_span(f.t, 0.85, 1.3));
			f.mc = mix(vec2f(0.0, f.clear + 0.45 * room), m.xy, k);
			f.ms = big * pow(small / big, k);
			f.fade = oi_ease_out(oi_span(f.t, 1.15, 1.45));
			switch pattern {
				case 0u: {
					c = oi_burst_glyphs(f, q);
				}
				case 1u: {
					c = oi_burst_braille(f, q);
				}
				default: {
					c = oi_burst_orbit(f, q);
				}
			}
		}
		case 1u: {
			switch pattern {
				case 0u: {
					// The horizon at the tile's foot.
					let q = vec2f(local.x - 0.5 * size.x, size.y - local.y);
					c = oi_band_glyphs(f, q);
				}
				case 1u: {
					let q = vec2f(local.x - 0.5 * size.x, size.y - local.y);
					c = oi_band_braille(f, q);
				}
				default: {
					// Centered around the floating composer slot; m.z carries
					// focus/typing energy (0..32px).
					let q = vec2f(local.x - 0.5 * size.x, 0.5 * size.y - local.y);
					f.ms = max(m.z, 0.0);
					c = oi_band_orbit(f, q, size);
				}
			}
		}
		default: {
			// The tile is the logo image: the mark at its middle.
			f.ms = size.x / 44.0;
			c = oi_mark(f, local - 0.5 * size, pattern);
		}
	}
	return clamp(c, vec4f(0.0), vec4f(1.0));
}
