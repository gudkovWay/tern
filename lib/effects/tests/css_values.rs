//! Effect syntax and animation payload regressions: grammars, ranges,
//! serialization round trips and interpolation of the registered
//! properties and functions.

use stencil_effects::{
	field::ColorField,
	matrix::ColorMatrix,
	mesh::MeshGradient,
	perimeter::PerimeterGradient,
	props,
	ripple::Ripple,
	shape,
	shape::ShapeUnion,
	warp::{Dissolve, SnapshotWarp},
};
use stencil_math::Vec2;
use stencil_ui::css::{
	DeclValue, FilterFn, Image, Length, LengthContext, Native, Property as P, Property, Scheme,
	Value, interpolate, parse_inline, parse_stylesheet, parse_value, resolve_unresolved,
};

fn value(property: Property, css: &str) -> Value {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	parse_value(property, css)
		.unwrap_or_else(|error| panic!("{}: {css}: {error:?}", property.name()))
}

fn rejects(property: Property, css: &str) -> bool {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	parse_value(property, css).is_err()
}

/// The typed arguments of registered filter `f`.
fn filter_arg<T: Native>(f: &FilterFn) -> &T {
	let FilterFn::Registered { args, .. } = f else {
		panic!("{f:?} is not registered")
	};
	args[0].native().unwrap_or_else(|| panic!("{f:?}"))
}

/// The typed arguments of registered image `image`.
fn image_arg<T: Native>(image: &Image) -> &T {
	let Image::Registered { args, .. } = image else {
		panic!("{image:?} is not registered")
	};
	args[0].native().unwrap_or_else(|| panic!("{image:?}"))
}

#[test]
fn complete_authoring_surface_is_typed() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	for (property, css) in [
		(
			shape::property(),
			"shape-union(8px, round-rect(0 0 80% 60px / 12px / 4), round-rect(60% 20px 40% 60px / \
			 20px))",
		),
		(shape::stroke_property(), "1.5px"),
		(shape::stroke_property(), "1.5px inside"),
		(shape::stroke_property(), "1px outside"),
		(shape::stroke_property(), "none"),
		(props::progress(), "calc(1 / 2)"),
		(props::time(), "calc(1s + 250ms)"),
		(P::Filter, "ripple(50% 50%, 8px, 12, 2, 120)"),
		(P::BackdropFilter, "variable-blur(12px, linear-gradient(transparent, black))"),
		(P::Filter, "snapshot-warp(.5, 10px 20px 40px 50px, -.8) dissolve(.5, 42)"),
		(P::Filter, "color-matrix(1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 1 0)"),
		(
			P::BackgroundImage,
			"color-field(anchor(red, 20% 30%, 90px, 4px 5px, 1 2, 0 .5), anchor(blue, 80% 60%, \
			 120px))",
		),
		(
			P::BackgroundImage,
			"mesh-gradient(vertices(vertex(red, 0 0), vertex(blue, 100% 0), vertex(green, 0 100%)), \
			 triangles(triangle(0 1 2)))",
		),
		(P::BackgroundImage, "perimeter-gradient(20px, .25, red 0%, blue 50%, red 100%)"),
		(P::BackgroundImage, "omp-intro(braille band, rgb(0 0 0 / 20%), red, #9b4dff, cyan, blue)"),
		(P::BackgroundImage, "omp-intro(orbit band, rgb(220 223 228 / 90%), #ff8f71, #a87ffb, #4bc8d7, #4f8cff)"),
	] {
		value(property, css);
	}
}

#[test]
fn invalid_units_ranges_topologies_and_nonfinite_values_fail() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	for (property, css) in [
		(shape::property(), "shape-union(0px)"),
		(shape::property(), "shape-union(0px, round-rect(0 0 -2px 20px / 4px))"),
		(shape::property(), "shape-union(0px, round-rect(0 0 20px 20px / 4px / 9))"),
		(shape::stroke_property(), "-1px"),
		(shape::stroke_property(), "2"),
		(shape::stroke_property(), "outside"),
		(shape::stroke_property(), "1px outside inside"),
		(shape::stroke_property(), "-1px outside"),
		(shape::stroke_property(), "1px center"),
		(props::progress(), "1e99"),
		(props::progress(), "calc(2s)"),
		(props::progress(), "calc(1 / 0)"),
		(props::time(), "1e99s"),
		(P::Filter, "color-matrix(1 0 0)"),
		(P::Filter, "color-matrix(1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 1 0 1)"),
		(P::Filter, "variable-blur(2px, none)"),
		(P::Filter, "ripple(0 0, 2px, 1, -1, 1)"),
		(P::BackgroundImage, "color-field()"),
		(P::BackgroundImage, "color-field(anchor(red, 0 0, 2px, 1px 2px))"),
		(P::BackgroundImage, "perimeter-gradient(2px, 0, red)"),
		(P::BackgroundImage, "omp-intro(stars burst, red, red, red, red, red)"),
		(P::BackgroundImage, "omp-intro(glyphs wave, red, red, red, red, red)"),
		(P::BackgroundImage, "omp-intro(glyphs burst, red, red, red, red)"),
		(P::BackgroundImage, "omp-intro(glyphs burst, red, red, red, red, red, 0 0 -1px, 0 0)"),
		(
			P::BackgroundImage,
			"mesh-gradient(vertices(vertex(red, 0 0), vertex(blue, 100% 0), vertex(green, 0 100%)), \
			 triangles(triangle(0 1 3)))",
		),
		(
			P::BackgroundImage,
			"mesh-gradient(vertices(vertex(red, 0 0), vertex(blue, 100% 0), vertex(green, 0 100%)), \
			 triangles(triangle(0 1 1)))",
		),
	] {
		assert!(rejects(property, css), "unexpectedly accepted {}: {css}", property.name());
	}
}

#[test]
fn serialization_round_trips() {
	let round_trip = |property: Property, css: &str| {
		let parsed = value(property, css);
		let out = parsed.css(property).to_string();
		assert_eq!(value(property, &out), parsed, "{}: {css} -> {out}", property.name());
		if !matches!(
			parsed,
			Value::Keywords(_) | Value::Transforms(_) | Value::Number(_) | Value::Integer(_)
		) {
			assert_eq!(parsed.to_string(), out, "{}: {css}", property.name());
		}
	};
	for css in [
		"none",
		"shape-union(4px, round-rect(0px 0px 100px 50px / 8px), round-rect(10% 10% 20px 20px / 4px \
		 / 4))",
		"shape-union(0px, round-rect(calc(100% - 10px) 0px 10px 10px / 2px))",
	] {
		round_trip(shape::property(), css);
	}
	for css in ["1.5px", "1px outside", "calc(1px + 1em) outside", "none"] {
		round_trip(shape::stroke_property(), css);
	}
	assert_eq!(
		value(shape::stroke_property(), "2px inside"),
		value(shape::stroke_property(), "2px"),
		"inside is the default"
	);
	round_trip(props::progress(), "0.25");
	round_trip(props::time(), "1.5s");
	round_trip(props::time(), "-2s");
	for css in [
		"color-field(anchor(red, 10px 20px, 30px), anchor(#00f, 50% 50%, 40px, 5px 6px, 1 2, 0.5 \
		 0.25))",
		"mesh-gradient(vertices(vertex(red, 0px 0px), vertex(blue, 100% 0px), vertex(green, 0px \
		 100%)), triangles(triangle(0 1 2)))",
		"perimeter-gradient(12px, 0.25, red, blue 50%, red)",
		"omp-intro(glyphs burst, red, #ed4abf, #9b4dff, #5ad8e6, #3b6cff, -46px 128px 52px, 69px \
		 412px)",
		"omp-intro(braille mark, rgba(0, 0, 0, 0.2), red, red, red, red)",
		"omp-intro(orbit band, #dcdfe4, #ff8f71, #a87ffb, #4bc8d7, #4f8cff, 0px 0px 18px, 68px 368px)",
	] {
		round_trip(P::BackgroundImage, css);
	}
	for css in [
		"ripple(50% 50%, 4px, 10, 2, 300)",
		"color-matrix(1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 1 0)",
		"variable-blur(10px linear-gradient(black, transparent))",
		"variable-blur(4px url(mask.png))",
		"snapshot-warp(0.5, 10px 20px 30px 40px)",
		"snapshot-warp(0.5, 10px 20px 30px 40px, -0.2)",
		"dissolve(0.3)",
		"dissolve(0.3, 42)",
	] {
		round_trip(P::BackdropFilter, css);
	}
	assert_eq!(
		value(P::Filter, "variable-blur(10px, linear-gradient(black, transparent))"),
		value(P::Filter, "variable-blur(10px linear-gradient(black, transparent))"),
		"the comma is optional"
	);
}

#[test]
fn variables_and_calc_preserve_reference_geometry() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let raw = "shape-union(var(--blend), round-rect(calc(50% - 4px) 0 80px 40px / 8px))";
	let mut errors = Vec::new();
	let decls = parse_inline(&format!("-stencil-shape:{raw}"), Some(&mut errors));
	assert!(errors.is_empty());
	assert!(matches!(decls[0].value, DeclValue::Unresolved(_)));
	let resolved = resolve_unresolved(
		shape::property(),
		raw,
		&|name| (name == "--blend").then(|| "6px".into()),
		Scheme::Light,
	)
	.unwrap();
	let shape: &ShapeUnion = resolved[0].1.native().expect("a shape union");
	assert_eq!(
		shape.shapes[0].rect[0].resolve(&LengthContext { percent_base: 200.0, ..Default::default() }),
		96.0
	);
	assert_eq!(shape.smoothness, Length::Px(6.0));
	let shapes = std::iter::repeat_n("round-rect(0 0 20px 20px / 4px)", 12)
		.collect::<Vec<_>>()
		.join(",");
	let many = value(shape::property(), &format!("shape-union(4px,{shapes})"));
	assert_eq!(
		many
			.native::<ShapeUnion>()
			.expect("a shape union")
			.shapes
			.len(),
		12
	);
}

#[test]
fn filter_parameters_interpolate_in_list_order() {
	let a = value(
		P::Filter,
		"snapshot-warp(0, 0 0 10px 20px, -1) dissolve(0, 7) ripple(0 0, 2px, 2, 0, 10)",
	);
	let b = value(
		P::Filter,
		"snapshot-warp(1, 20px 40px 30px 40px, 1) dissolve(1, 7) ripple(100% 100%, 6px, 4, 2, 30)",
	);
	let Value::Filters(f) = interpolate(&a, &b, 0.5).unwrap() else {
		panic!()
	};
	let warp: &SnapshotWarp = filter_arg(&f[0]);
	assert!(warp.progress == 0.5 && warp.curvature == 0.0 && warp.target[0] == Length::Px(10.0));
	let dissolve: &Dissolve = filter_arg(&f[1]);
	assert!(dissolve.progress == 0.5 && dissolve.seed == 7);
	let ripple: &Ripple = filter_arg(&f[2]);
	assert!(
		ripple.amplitude == Length::Px(4.0)
			&& ripple.frequency == 3.0
			&& ripple.decay == 1.0
			&& ripple.speed == 20.0
	);
	assert!(
		interpolate(&value(P::Filter, "dissolve(0,1)"), &value(P::Filter, "dissolve(1,2)"), 0.5)
			.is_none()
	);
	// A shorter list pads with the missing functions' identities: the
	// dissolve ramps out to not begun, its seed kept.
	let Value::Filters(end) =
		interpolate(&a, &value(P::Filter, "snapshot-warp(1, 0 0 10px 10px)"), 1.0)
			.expect("ramps out")
	else {
		panic!()
	};
	assert_eq!(end.len(), 3);
	let dissolve: &Dissolve = filter_arg(&end[1]);
	assert!(dissolve.progress == 0.0 && dissolve.seed == 7);
}

#[test]
fn shape_blur_matrix_and_mask_components_animate() {
	let a = value(shape::property(), "shape-union(0px,round-rect(0 0 20px 40px / 4px / 2))");
	let b = value(shape::property(), "shape-union(8px,round-rect(10px 20px 40px 60px / 12px / 6))");
	let mid = interpolate(&a, &b, 0.5).unwrap();
	let shape: &ShapeUnion = mid.native().expect("a shape union");
	assert_eq!(shape.smoothness, Length::Px(4.0));
	assert_eq!(shape.shapes[0].rect[1], Length::Px(10.0));
	assert_eq!(shape.shapes[0].exponent, 4.0);
	assert!(interpolate(&a, &value(shape::property(), "none"), 0.5).is_none());

	let a =
		value(P::BackdropFilter, "variable-blur(2px,linear-gradient(black 0%,transparent 100%))");
	let b =
		value(P::BackdropFilter, "variable-blur(6px,linear-gradient(transparent 20%,black 80%))");
	let Value::Filters(filters) = interpolate(&a, &b, 0.5).unwrap() else {
		panic!()
	};
	let FilterFn::Registered { args, .. } = &filters[0] else {
		panic!()
	};
	let [Value::Length(sigma), Value::Images(mask)] = &args[..] else {
		panic!("{args:?}")
	};
	assert_eq!(*sigma, Length::Px(4.0));
	let Image::Linear(mask) = &mask[0] else {
		panic!()
	};
	assert_eq!(mask.stops[0].position, Some(Length::Percent(10.0)));

	let a = value(P::Filter, "color-matrix(1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 1 0)");
	let b = value(P::Filter, "color-matrix(0 0 0 0 1 0 0 0 0 1 0 0 0 0 1 0 0 0 0 1)");
	let Value::Filters(filters) = interpolate(&a, &b, 0.5).unwrap() else {
		panic!()
	};
	let ColorMatrix(rows) = filter_arg(&filters[0]);
	assert_eq!(rows[0][0], 0.5);
	assert_eq!(rows[3][4], 0.5);
}

#[test]
fn house_filters_ramp_from_their_identity() {
	// `none` → a material with a color matrix: every function ramps in from
	// its identity.
	let none = value(P::BackdropFilter, "none");
	let material =
		value(P::BackdropFilter, "blur(30px) color-matrix(0 0 0 0 1 0 0 0 0 1 0 0 0 0 1 0 0 0 1 0)");
	let Value::Filters(mid) = interpolate(&none, &material, 0.5).expect("ramps") else {
		panic!()
	};
	assert_eq!(mid[0], FilterFn::Blur(Length::Px(15.0)));
	let ColorMatrix(rows) = filter_arg(&mid[1]);
	assert_eq!(rows[0], [0.5, 0.0, 0.0, 0.0, 0.5]);
	assert_eq!(rows[3], [0.0, 0.0, 0.0, 1.0, 0.0]);

	// A shorter list ramps out to the identity at the far end.
	let Value::Filters(end) =
		interpolate(&material, &value(P::BackdropFilter, "blur(0)"), 1.0).expect("ramps out")
	else {
		panic!()
	};
	let ColorMatrix(rows) = filter_arg(&end[1]);
	assert_eq!(rows[1], [0.0, 1.0, 0.0, 0.0, 0.0]);

	// The variable blur keeps its mask; ripple, warp and dissolve their
	// non-scaling parameters.
	let a = value(
		P::Filter,
		"variable-blur(8px, linear-gradient(black, transparent)) ripple(10px 20px, 6px, 2, 1, 30) \
		 snapshot-warp(1, 0 0 10px 20px, -1) dissolve(1, 7)",
	);
	let Value::Filters(mid) = interpolate(&value(P::Filter, "none"), &a, 0.5).expect("ramps") else {
		panic!()
	};
	let FilterFn::Registered { args, .. } = &mid[0] else {
		panic!()
	};
	let [Value::Length(sigma), Value::Images(_)] = &args[..] else {
		panic!("{args:?}")
	};
	assert_eq!(*sigma, Length::Px(4.0));
	let ripple: &Ripple = filter_arg(&mid[1]);
	assert!(ripple.amplitude == Length::Px(3.0) && ripple.speed == 30.0);
	let warp: &SnapshotWarp = filter_arg(&mid[2]);
	assert!(warp.progress == 0.5 && warp.curvature == -1.0);
	let dissolve: &Dissolve = filter_arg(&mid[3]);
	assert!(dissolve.progress == 0.5 && dissolve.seed == 7);
}

#[test]
fn mesh_connectivity_is_discrete_but_vertices_animate() {
	let a = value(
		P::BackgroundImage,
		"mesh-gradient(vertices(vertex(red,0 0),vertex(blue,100% 0),vertex(green,0 \
		 100%)),triangles(triangle(0 1 2)))",
	);
	let b = value(
		P::BackgroundImage,
		"mesh-gradient(vertices(vertex(blue,20px 0),vertex(red,80% 0),vertex(green,0 \
		 80%)),triangles(triangle(0 1 2)))",
	);
	let Value::Images(images) = interpolate(&a, &b, 0.5).unwrap() else {
		panic!()
	};
	let mesh: &MeshGradient = image_arg(&images[0]);
	assert_eq!(mesh.vertices[0].position[0], Length::Px(10.0));
	let changed = value(
		P::BackgroundImage,
		"mesh-gradient(vertices(vertex(red,0 0),vertex(blue,100% 0),vertex(green,0 \
		 100%)),triangles(triangle(0 2 1)))",
	);
	assert!(interpolate(&a, &changed, 0.5).is_none());
}

#[test]
fn fill_topology_interpolates_or_switches_discretely() {
	let a = value(P::BackgroundImage, "color-field(anchor(red, 0 0, 10px, 0 0, 0 0, 0 0))");
	let b =
		value(P::BackgroundImage, "color-field(anchor(blue, 100% 100%, 30px, 4px 8px, 2 4, 1 2))");
	let Value::Images(images) = interpolate(&a, &b, 0.5).unwrap() else {
		panic!()
	};
	let field: &ColorField = image_arg(&images[0]);
	assert_eq!(field.anchors[0].radius, Length::Px(20.0));
	assert_eq!(field.anchors[0].frequency, Vec2::new(1.0, 2.0));
	assert_eq!(field.anchors[0].amplitude, [Length::Px(2.0), Length::Px(4.0)]);
	assert_ne!(Value::Color(field.anchors[0].color), value(P::Color, "red"));
	let extra =
		value(P::BackgroundImage, "color-field(anchor(red, 0 0, 10px),anchor(blue, 0 0, 10px))");
	assert!(interpolate(&a, &extra, 0.5).is_none());
	let a = value(P::BackgroundImage, "perimeter-gradient(0px, 0, red 0%, blue 100%)");
	let b = value(P::BackgroundImage, "perimeter-gradient(20px, 1, blue 20%, red 80%)");
	let Value::Images(images) = interpolate(&a, &b, 0.5).unwrap() else {
		panic!()
	};
	let p: &PerimeterGradient = image_arg(&images[0]);
	assert_eq!(p.phase, 0.5);
	assert_eq!(p.radius, Length::Px(10.0));
	assert_eq!(p.stops[0].position, Some(Length::Percent(10.0)));
}

#[test]
fn keyframe_payloads_use_the_same_interpolator_as_transitions() {
	<stencil_effects::Effects as stencil_ui::Plugin>::register();
	let (sheet, errors) = parse_stylesheet(
		"@keyframes wave { from { -stencil-time:0s; filter:ripple(0 0, 2px, 1, 0, 10) } to { \
		 -stencil-time:2s; filter:ripple(100% 100%, 6px, 3, 2, 30) } }",
		"effects.css",
	);
	assert!(errors.is_empty(), "{errors:?}");
	let frames = &sheet.keyframes[0].frames;
	for property in [props::time(), P::Filter] {
		assert!(property.animatable());
		let endpoint = |index: usize| {
			let declaration = frames[index]
				.declarations
				.iter()
				.find(|d| d.property == property)
				.unwrap();
			let DeclValue::Value(value) = &declaration.value else {
				panic!()
			};
			value
		};
		let halfway = interpolate(endpoint(0), endpoint(1), 0.5).unwrap();
		assert_ne!(&halfway, endpoint(0));
		assert_ne!(&halfway, endpoint(1));
	}
	assert_eq!(
		interpolate(&value(props::time(), "0s"), &value(props::time(), "2s"), 0.25),
		Some(Value::Time(0.5))
	);
}
