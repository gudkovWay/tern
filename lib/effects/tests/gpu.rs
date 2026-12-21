//! Pixel regressions for the registered GPU effects: ripple, variable blur,
//! snapshot warp, dissolve and the welcome intro.

use stencil_color::{Rgba, Rgba8};
use stencil_effects::{gpu, intro};
use stencil_math::{Mat4, Size, Vec2, Vec3};
use stencil_ui::gfx::{self, *};

#[path = "../../gfx/tests/support/device.rs"]
mod test_gpu;

test_gpu::batch!(shared_device_regressions:
	glyph_burst_blends_the_mark_across_a_partial_cell,
	orbit_field_keeps_composer_center_quiet_and_lights_perimeter,
	transformed_shared_shape_clips_content_and_backdrop,
	variable_blur_samples_mask_and_invalidates_on_mask_update,
	variable_blur_uses_rgba_alpha_not_luminance,
	layer_glass_and_ripple_prefront_preserve_partial_alpha,
	nonzero_ripple_moves_pixels_and_damages_cached_layers,
	snapshot_warp_reaches_external_target_and_dissolve_endpoints,
);

struct NoGlyphs;
impl GlyphSource for NoGlyphs {
	fn rasterize(&mut self, _: GlyphKey) -> Option<GlyphImage> {
		None
	}
}
fn draw(gpu: &Gpu, renderer: &mut Renderer, scene: &Scene) -> Image {
	renderer.render_to_image(gpu, scene, &mut NoGlyphs, 96, 64, 1.0, Rgba::TRANSPARENT)
}
const fn shape(rect: Rect) -> Shape {
	Shape { rect, radii: Radii::all(8.0), exponent: 2.0 }
}
fn filtered(filter: Filter, color: Rgba) -> Scene {
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let bounds = Rect::new(8.0, 8.0, 48.0, 40.0);
	let mut layer = Layer::new(bounds);
	layer.filters.push(filter);
	scene.push_layer(layer);
	scene.fill(bounds, Radii::ZERO, &Paint::Solid(color));
	scene.pop_layer();
	scene
}
fn near(actual: u8, expected: u8) {
	assert!(actual.abs_diff(expected) <= 3, "{actual} != {expected}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn glyph_burst_blends_the_mark_across_a_partial_cell() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	// Halfway through landing, the right end of the bar traverses the
	// same 9×18 cell. A center-point test would show only two states.
	let light = |x| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let bounds = Rect::new(0.0, 0.0, 96.0, 180.0);
		let paint = gpu::omp_intro(&gpu::IntroPaint {
			size:    Size::new(bounds.w, bounds.h),
			pattern: intro::Pattern::Glyphs,
			layer:   intro::Layer::Burst,
			time:    1.075,
			mark:    Vec2::new(x, 32.0),
			logo:    44.0,
			clear:   0.0,
			sky:     180.0,
			ink:     Rgba::BLACK,
			colors:  [Rgba::WHITE; 4],
		});
		scene.fill(bounds, Radii::ZERO, &paint);
		let image = draw(&gpu, &mut renderer, &scene);
		let mut sum = 0;
		for y in 0..18 {
			for x in 84..93 {
				let [r, _, _, a] = image.pixel(x, y).0;
				sum += u32::from(r) * u32::from(a);
			}
		}
		sum
	};
	let [left, middle, right] = [2.0, 7.0, 12.0].map(light);
	assert!(left < middle && middle < right, "{left} {middle} {right}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn orbit_field_keeps_composer_center_quiet_and_lights_perimeter() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let bounds = Rect::new(0.0, 0.0, 96.0, 64.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let paint = gpu::omp_intro(&gpu::IntroPaint {
		size:    Size::new(bounds.w, bounds.h),
		pattern: intro::Pattern::Orbit,
		layer:   intro::Layer::Band,
		time:    4.0,
		mark:    Vec2::ZERO,
		logo:    18.0,
		clear:   18.0,
		sky:     26.0,
		ink:     Rgba::WHITE,
		colors:  [
			Rgba::new(1.0, 0.56, 0.44, 1.0),
			Rgba::new(0.66, 0.50, 0.98, 1.0),
			Rgba::new(0.29, 0.78, 0.84, 1.0),
			Rgba::new(0.31, 0.55, 1.0, 1.0),
		],
	});
	scene.fill(bounds, Radii::ZERO, &paint);
	let image = draw(&gpu, &mut renderer, &scene);
	// Center inside the composer rounded box stays completely quiet (transparent).
	assert_eq!(image.pixel(48, 32).0[3], 0);
	// Outside the composer box perimeter, lensed particles and horizon halo light up.
	let mut outer_alpha = 0u32;
	for y in 0..64 {
		for x in 0..96 {
			if (x as i32 - 48).abs() > 28 || (y as i32 - 32).abs() > 20 {
				outer_alpha += u32::from(image.pixel(x, y).0[3]);
			}
		}
	}
	assert!(outer_alpha > 100, "expected luminous orbital field around perimeter, got {outer_alpha}");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn transformed_shared_shape_clips_content_and_backdrop() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let bounds = Rect::new(0.0, 0.0, 24.0, 24.0);
	let set = ShapeSet::new(vec![shape(bounds)], 0.0);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	scene.fill(
		Rect::new(0.0, 0.0, 96.0, 64.0),
		Radii::ZERO,
		&Paint::Solid(Rgba::new(1.0, 0.0, 0.0, 1.0)),
	);
	let mut layer = Layer::new(bounds);
	layer.transform = Mat4::from_translation(Vec3::new(24.0, 16.0, 0.0))
		* Mat4::from_scale(Vec3::new(2.0, 1.0, 1.0));
	layer.shape = Some(set);
	layer.backdrop = vec![Filter::Brightness(0.25)];
	scene.push_layer(layer);
	scene.fill(Rect::new(0.0, 10.0, 24.0, 4.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	scene.pop_layer();
	let image = draw(&gpu, &mut renderer, &scene);
	assert_eq!(image.pixel(24, 16), Rgba8([255, 0, 0, 255]));
	near(image.pixel(48, 22).0[0], 64);
	assert_eq!(image.pixel(48, 28), Rgba8([255; 4]));
}

#[cfg_attr(not(target_os = "macos"), test)]
fn variable_blur_samples_mask_and_invalidates_on_mask_update() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let mask = renderer.upload_image(&gpu, &ImageData {
		width:  2,
		height: 1,
		format: ImageFormat::A8,
		bytes:  vec![0, 255],
	});
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 64.0, 48.0));
	layer.filters.push(gpu::variable_blur(mask, 4.0, None));
	scene.push_layer(layer);
	for x in [8.0, 48.0] {
		scene.fill(Rect::new(x, 20.0, 8.0, 8.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	}
	scene.pop_layer();
	let before = draw(&gpu, &mut renderer, &scene);
	assert_eq!(before.pixel(10, 18).0[3], 0);
	assert!(before.pixel(50, 18).0[3] > 5);
	renderer.update_image(&gpu, mask, ImageRegion { x: 0, y: 0, width: 2, height: 1 }, &[0, 0], 2);
	let after = draw(&gpu, &mut renderer, &scene);
	assert_eq!(after.pixel(50, 18).0[3], 0);
	assert_eq!(after.pixel(50, 22).0[3], 255);
}

#[cfg_attr(not(target_os = "macos"), test)]
fn variable_blur_uses_rgba_alpha_not_luminance() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let rgba = renderer.upload_image(&gpu, &ImageData {
		width:  1,
		height: 1,
		format: ImageFormat::Rgba8Premul,
		bytes:  vec![0, 0, 0, 255],
	});
	let a8 = renderer.upload_image(&gpu, &ImageData {
		width:  1,
		height: 1,
		format: ImageFormat::A8,
		bytes:  vec![255],
	});
	let make = |filter| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let mut layer = Layer::new(Rect::new(0.0, 0.0, 48.0, 48.0));
		layer.filters.push(filter);
		scene.push_layer(layer);
		scene.fill(Rect::new(20.0, 20.0, 8.0, 8.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
		scene.pop_layer();
		scene
	};
	// A fully covered mask must match a uniform Gaussian, both when the
	// last tap has a partner and when it stands alone.
	for sigma in [3.0, 4.0] {
		let black = draw(&gpu, &mut renderer, &make(gpu::variable_blur(rgba, sigma, None)));
		let coverage = draw(&gpu, &mut renderer, &make(gpu::variable_blur(a8, sigma, None)));
		assert_eq!(black, coverage);
		let uniform = draw(&gpu, &mut renderer, &make(Filter::Blur(sigma)));
		for (a, b) in coverage.pixels.iter().zip(&uniform.pixels) {
			near(a.0[3], b.0[3]);
		}
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn layer_glass_and_ripple_prefront_preserve_partial_alpha() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let color = Rgba::new(0.8, 0.2, 0.1, 0.5);
	// Glass applies only to a backdrop: among a layer's filters it is inert.
	let glass = Filter::Glass(Glass::new(0.5, false));
	let ripple = gpu::ripple(gpu::Ripple {
		center:    Vec2::new(32.0, 32.0),
		time:      0.0,
		amplitude: 8.0,
		frequency: 16.0,
		decay:     3.0,
		speed:     100.0,
	});
	for filter in [glass, ripple] {
		let p = draw(&gpu, &mut renderer, &filtered(filter, color))
			.pixel(32, 32)
			.0;
		near(p[0], 204);
		near(p[1], 51);
		near(p[3], 128);
	}
}

#[cfg_attr(not(target_os = "macos"), test)]
fn nonzero_ripple_moves_pixels_and_damages_cached_layers() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let bounds = Rect::new(8.0, 8.0, 64.0, 48.0);
	let make = |filter: Option<Filter>| {
		let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
		let mut layer = Layer::new(bounds);
		layer.filters.extend(filter);
		scene.push_layer(layer);
		for x in 0..16 {
			scene.fill(
				Rect::new(8.0 + x as f32 * 4.0, 8.0, 2.0, 48.0),
				Radii::ZERO,
				&Paint::Solid(Rgba::WHITE),
			);
		}
		scene.pop_layer();
		scene
	};
	let baseline = draw(&gpu, &mut renderer, &make(None));
	let scene = make(Some(gpu::ripple(gpu::Ripple {
		center:    Vec2::new(40.0, 32.0),
		time:      0.4,
		amplitude: 6.0,
		frequency: 18.0,
		decay:     0.5,
		speed:     150.0,
	})));
	let actual = draw(&gpu, &mut renderer, &scene);
	assert_ne!(actual, baseline);
	let mut fresh = Renderer::new(&gpu);
	assert_eq!(actual, draw(&gpu, &mut fresh, &scene), "cached damage agrees with complete redraw");
	assert_eq!(actual, draw(&gpu, &mut renderer, &scene), "stable frame can reuse raster");
}

#[cfg_attr(not(target_os = "macos"), test)]
fn snapshot_warp_reaches_external_target_and_dissolve_endpoints() {
	let gpu = test_gpu::device().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let target = Rect::new(72.0, 28.0, 8.0, 8.0);
	let initial =
		draw(&gpu, &mut renderer, &filtered(gpu::snapshot_warp(0.0, target, 0.35), Rgba::WHITE));
	assert_eq!(initial.pixel(20, 20).0[3], 255);
	let middle =
		draw(&gpu, &mut renderer, &filtered(gpu::snapshot_warp(0.75, target, 0.35), Rgba::WHITE));
	let straight =
		draw(&gpu, &mut renderer, &filtered(gpu::snapshot_warp(0.75, target, 0.0), Rgba::WHITE));
	assert_ne!(middle, straight, "author-selected curvature changes pixels");
	assert!(
		(56..84).any(|x| (8..48).any(|y| middle.pixel(x, y).0[3] > 128)),
		"warped output extends beyond original source bounds"
	);
	for filter in [gpu::snapshot_warp(1.0, target, 0.35), gpu::dissolve(1.0, 1)] {
		let image = draw(&gpu, &mut renderer, &filtered(filter, Rgba::WHITE));
		assert!((0..96).all(|x| (0..64).all(|y| image.pixel(x, y).0[3] == 0)));
	}
	let intact = draw(&gpu, &mut renderer, &filtered(gpu::dissolve(0.0, 1), Rgba::WHITE));
	assert_eq!(intact.pixel(20, 20).0[3], 255);
	let a = draw(&gpu, &mut renderer, &filtered(gpu::dissolve(0.5, 7), Rgba::WHITE));
	let b = draw(&gpu, &mut renderer, &filtered(gpu::dissolve(0.5, 7), Rgba::WHITE));
	assert_eq!(a, b);
	let gone = (8..56).filter(|&x| a.pixel(x, 20).0[3] == 0).count();
	assert!(gone > 0 && gone < 48);
}

#[test]
fn scene_image_revisions_track_only_sampled_resources() {
	let gpu = Gpu::new().unwrap();
	let mut renderer = Renderer::new(&gpu);
	let image = ImageData { width: 1, height: 1, format: ImageFormat::A8, bytes: vec![255] };
	let sampled = renderer.upload_image(&gpu, &image);
	let unrelated = renderer.upload_image(&gpu, &image);
	let mut scene = Scene::new(stencil_color::Rgba8::TRANSPARENT);
	let mut layer = Layer::new(Rect::new(0.0, 0.0, 16.0, 16.0));
	layer.filters.push(gpu::variable_blur(sampled, 2.0, None));
	scene.push_layer(layer);
	scene.fill(Rect::new(4.0, 4.0, 8.0, 8.0), Radii::ZERO, &Paint::Solid(Rgba::WHITE));
	scene.pop_layer();
	let versions = |renderer: &Renderer| {
		scene
			.image_dependencies()
			.map(|id| (id, renderer.image_version(id)))
			.collect::<Vec<_>>()
	};
	let before = versions(&renderer);
	let region = ImageRegion { x: 0, y: 0, width: 1, height: 1 };
	renderer.update_image(&gpu, unrelated, region, &[0], 1);
	assert_eq!(before, versions(&renderer), "unrelated upload does not invalidate capture");
	renderer.update_image(&gpu, sampled, region, &[0], 1);
	assert_ne!(before, versions(&renderer), "sampled mask update invalidates capture");
	renderer.remove_image(sampled);
	assert_eq!(renderer.image_version(sampled), None);
}
