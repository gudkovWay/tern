//! `omp-intro()`: omp's welcome intro as an `<image>`.
//!
//! `omp-intro(<pattern> <layer>, <ink>, <color>#{4} [, <x> <y> <width>,
//! <clear> <sky>])` draws in one of two media (`glyphs`: ASCII cells,
//! `braille`: braille dots) one of three layers:
//!
//! - `burst`: the intro over the whole pane, the horizon at the tile's middle.
//!   A wave crosses the pane in the medium (a ring of glyphs leaving clouds, a
//!   printhead printing hills) with omp's mark large in it over the composer;
//!   the mark then shrinks into the lockup and the rest dissolves.
//!   `-stencil-time` runs it: 0s to 1.75s (the mark lands at 1.3s), after which
//!   it draws nothing. The geometry places it: the lockup mark's middle (`x`
//!   right and `y` up from the horizon) and its image's width (omp's 44-unit
//!   viewBox), the room from the horizon up to the composer's top (`clear`) and
//!   to the pane's top (`sky`).
//! - `band`: the sky that stays over the horizon after it, the horizon at the
//!   tile's foot: drifting ASCII clouds, braille hills.
//! - `mark`: the lockup mark filled with the medium, the tile being omp's logo
//!   image (the mark at its middle, 36 of its 44 units wide).
//!
//! `ink` colors the cells, omp's colors (pink, violet, cyan, blue) light the
//! wave and fill the mark; the band and the mark move with `-stencil-time`
//! too. Colors and lengths interpolate within one pattern and layer.
//!
//! ```css
//! background-image: omp-intro(glyphs burst, var(--t1), #ed4abf, #9b4dff, #5ad8e6, #3b6cff,
//!     -46px 128px 52px, 69px 412px);
//! ```

use std::{
	fmt::{self, Display, Formatter},
	sync::LazyLock,
};

use stencil_color::Rgba;
use stencil_math::{Size, Vec2};
use stencil_ui::{
	ComputedStyle, ImageFnId,
	css::{
		Absolutize, CssColor, Length, Native, NativeValue, PResult, Parser, Value,
		grammar as css_grammar, invalid, lerp_color,
	},
	gfx,
};

use crate::{gpu, grammar, props};

/// The medium the intro draws in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
	/// ASCII density glyphs.
	Glyphs,
	/// Braille dots.
	Braille,
	/// Gravitational-lensing orbital particle field.
	Orbit,
}

impl Pattern {
	/// Its keyword.
	const fn name(self) -> &'static str {
		match self {
			Self::Glyphs => "glyphs",
			Self::Braille => "braille",
			Self::Orbit => "orbit",
		}
	}

	/// What `intro.wgsl` switches on.
	pub(crate) const fn index(self) -> f32 {
		match self {
			Self::Glyphs => 0.0,
			Self::Braille => 1.0,
			Self::Orbit => 2.0,
		}
	}
}

/// What part of the intro a tile draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
	/// The wave over the whole pane and the mark flying into the lockup.
	Burst,
	/// The sky left over the horizon.
	Band,
	/// The lockup mark in the medium.
	Mark,
}

impl Layer {
	/// Its keyword.
	const fn name(self) -> &'static str {
		match self {
			Self::Burst => "burst",
			Self::Band => "band",
			Self::Mark => "mark",
		}
	}

	/// What `intro.wgsl` switches on.
	pub(crate) const fn index(self) -> f32 {
		match self {
			Self::Burst => 0.0,
			Self::Band => 1.0,
			Self::Mark => 2.0,
		}
	}
}

/// `omp-intro()`'s arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct Intro {
	/// The medium.
	pub pattern: Pattern,
	/// The layer drawn.
	pub layer:   Layer,
	/// The cells' color (straight sRGB).
	pub ink:     Rgba,
	/// omp's colors: pink, violet, cyan, blue (straight sRGB).
	pub colors:  [Rgba; 4],
	/// The lockup mark's middle from the horizon (x right, y up) and its
	/// image's width; zero unless given.
	pub mark:    [Length; 3],
	/// The room from the horizon up to the composer's top, then to the
	/// pane's top; zero unless given.
	pub room:    [Length; 2],
}

/// `pattern layer, ink, colors, x y width, clear sky` (what `omp-intro(…)`
/// holds).
impl Display for Intro {
	fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
		write!(f, "{} {}, {}", self.pattern.name(), self.layer.name(), CssColor(self.ink))?;
		for color in self.colors {
			write!(f, ", {}", CssColor(color))?;
		}
		let [x, y, w] = &self.mark;
		let [clear, sky] = &self.room;
		write!(f, ", {x} {y} {w}, {clear} {sky}")
	}
}

impl Native for Intro {
	fn interpolate(&self, other: &Self, t: f32) -> Option<Self> {
		(self.pattern == other.pattern && self.layer == other.layer).then(|| Self {
			pattern: self.pattern,
			layer:   self.layer,
			ink:     lerp_color(self.ink, other.ink, t),
			colors:  std::array::from_fn(|i| lerp_color(self.colors[i], other.colors[i], t)),
			mark:    crate::lengths(&self.mark, &other.mark, t),
			room:    crate::lengths(&self.room, &other.room, t),
		})
	}

	fn absolutize(&mut self, cx: &mut dyn Absolutize) {
		self
			.mark
			.iter_mut()
			.chain(&mut self.room)
			.for_each(|l| cx.length(l));
	}
}

/// `omp-intro()`.
static ID: LazyLock<ImageFnId> =
	LazyLock::new(|| stencil_ui::register_image_fn("omp-intro", parse, to_gfx));

/// Registers `omp-intro()`.
pub(crate) fn register() {
	LazyLock::force(&ID);
}

/// Parses the pattern and layer, the ink, omp's four colors and the
/// geometry, if given.
fn parse(input: &mut Parser<'_>) -> PResult<Vec<Value>> {
	let pattern = match css_grammar::ident_lower(input)?.as_str() {
		"glyphs" => Pattern::Glyphs,
		"braille" => Pattern::Braille,
		"orbit" => Pattern::Orbit,
		_ => return invalid(stencil_i18n::tr!("css.intro-pattern", function = "omp-intro")),
	};
	let layer = match css_grammar::ident_lower(input)?.as_str() {
		"burst" => Layer::Burst,
		"band" => Layer::Band,
		"mark" => Layer::Mark,
		_ => return invalid(stencil_i18n::tr!("css.intro-layer", function = "omp-intro")),
	};
	grammar::comma(input);
	let ink = css_grammar::color(input)?;
	let mut colors = [Rgba::TRANSPARENT; 4];
	for color in &mut colors {
		grammar::comma(input);
		*color = css_grammar::color(input)?;
	}
	let (mark, room) = if grammar::comma(input) {
		let mark = [
			grammar::length(input)?,
			grammar::length(input)?,
			grammar::positive_length(input, false)?,
		];
		grammar::comma(input);
		(mark, [grammar::positive_length(input, false)?, grammar::positive_length(input, false)?])
	} else {
		([Length::ZERO; 3], [Length::ZERO; 2])
	};
	Ok(vec![Value::Native(NativeValue::new(Intro { pattern, layer, ink, colors, mark, room }))])
}

/// The intro over a `w` × `h` tile at `style`'s `-stencil-time`.
fn to_gfx(style: &ComputedStyle, args: &[Value], size: gfx::Size) -> Option<gfx::Paint> {
	let intro = args.first()?.native::<Intro>()?;
	let cx = style.length_context(size.w);
	let cy = style.length_context(size.h);
	let [x, y, w] = &intro.mark;
	let [clear, sky] = &intro.room;
	Some(gpu::omp_intro(&gpu::IntroPaint {
		size:    Size::new(size.w, size.h),
		pattern: intro.pattern,
		layer:   intro.layer,
		time:    props::seconds(style),
		mark:    Vec2::new(x.resolve(&cx), y.resolve(&cy)),
		logo:    w.resolve(&cx),
		clear:   clear.resolve(&cy),
		sky:     sky.resolve(&cy),
		ink:     intro.ink,
		colors:  intro.colors,
	}))
}
