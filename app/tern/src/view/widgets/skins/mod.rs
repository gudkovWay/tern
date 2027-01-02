//! Tern's own widgets in the bar, one module each: the styles a widget
//! offers (`STYLES`, [`StyleDef`]s, its default first) and what it shows in
//! each (`face`, from the same [`Cx`] the cards read).
//!
//! A skin draws through the generic faces ([`Face::Meter`] and the pane
//! faces, [`generic`]) or through its own elements ([`Face::Tree`],
//! [`super::tree::El`]), which its sheet styles: `styles/skins/<widget>.css`,
//! scoped to `.wg[data-widget='<id>']` (and `[data-style='<word>']`), its
//! classes prefixed `wg-<widget>-`. The bar, the editor's previews, the copy a
//! drag lifts and the widget menu's style previews all draw what `face` says.
//! A meter showing a remote host names it in its tooltip ([`on_host`]).
//! A figure that changes with each sample keeps the room of its widest
//! ([`reading`]), so the bar holds still as it changes.

mod agents;
mod clock;
mod cpu;
mod cwd;
mod disk;
mod git;
mod gpu;
mod learn;
mod lines;
mod load;
mod memory;
mod network;
mod run;
mod size;
mod status;
mod usage;
mod version;

use stencil_i18n::tr;
use stencil_ui::InlineStyle;

use super::tree::El;
pub use super::{draw::Face, face::Cx};
use crate::widgets::{Builtin, Kind, Placed, Style, StyleDef};

/// The styles widget `kind` offers, its default first (none for a
/// plugin's: its declaration lists them).
pub const fn styles(kind: Kind<'_>) -> &'static [StyleDef] {
	match kind {
		Kind::Builtin(b) => match b {
			Builtin::Cwd => cwd::STYLES,
			Builtin::Git => git::STYLES,
			Builtin::Lsp => const { &[Style::Text.def()] },
			Builtin::Run => run::STYLES,
			Builtin::Lines => lines::STYLES,
			Builtin::Size => size::STYLES,
			Builtin::Status => status::STYLES,
			Builtin::Cpu => cpu::STYLES,
			Builtin::Memory => memory::STYLES,
			Builtin::Gpu => gpu::STYLES,
			Builtin::Disk => disk::STYLES,
			Builtin::Network => network::STYLES,
			Builtin::Load => load::STYLES,
			Builtin::Agents => agents::STYLES,
			Builtin::Learn => learn::STYLES,
			Builtin::Clock => clock::STYLES,
			Builtin::Version => version::STYLES,
			Builtin::Spacer => &[],
		},
		Kind::Usage(_) => usage::STYLES,
		Kind::Plugin { .. } => &[],
	}
}

/// What Tern's widget `placed` shows, in its style; `None` for a plugin's
/// widget or an id this build doesn't know.
pub fn face(cx: &Cx<'_>, placed: &Placed) -> Option<Face> {
	let kind = placed.kind()?;
	let style = placed.style_in(styles(kind)).word;
	let face = match kind {
		Kind::Builtin(b) => match b {
			Builtin::Cwd => cwd::face(cx, style),
			Builtin::Git => git::face(cx, style),
			Builtin::Lsp => generic(cx, b, style),
			Builtin::Run => run::face(cx, style),
			Builtin::Lines => lines::face(cx, style),
			Builtin::Size => size::face(cx, style),
			Builtin::Status => status::face(cx, style),
			Builtin::Cpu => cpu::face(cx, style),
			Builtin::Memory => memory::face(cx, style),
			Builtin::Gpu => gpu::face(cx, style),
			Builtin::Disk => disk::face(cx, style),
			Builtin::Network => network::face(cx, style),
			Builtin::Load => load::face(cx, style),
			Builtin::Agents => agents::face(cx, style),
			Builtin::Learn => learn::face(cx, style),
			Builtin::Clock => clock::face(cx, style),
			Builtin::Version => version::face(cx, style),
			Builtin::Spacer => Face::Spacer,
		},
		Kind::Usage(provider) => usage::face(cx, provider, style),
		Kind::Plugin { .. } => return None,
	};
	Some(match (kind, super::feeds::remote(cx.app)) {
		(Kind::Builtin(b), Some(host)) if b.metered() => on_host(face, host),
		_ => face,
	})
}

/// Meter face `face` with its tooltip's headline (its first line) naming
/// remote host `host`, whose machine it measures.
fn on_host(face: Face, host: &str) -> Face {
	let name = |title: &mut String| {
		let end = title.find('\n').unwrap_or(title.len());
		title.insert_str(end, &tr!("widgets.skins.on", host = stencil_i18n::Arg::display(&host)));
	};
	match face {
		Face::Meter(mut meter, style) => {
			name(&mut meter.title);
			Face::Meter(meter, style)
		},
		Face::Tree(mut tree) => {
			name(&mut tree.title);
			Face::Tree(tree)
		},
		face => face,
	}
}

/// Builtin `b`'s generic face in style `style` (a generic [`Style`]'s
/// word, else text): its meter, or its pane face (`super::face`).
pub fn generic(cx: &Cx<'_>, b: Builtin, style: &str) -> Face {
	super::face::builtin(cx, b, generic_style(style))
}

/// The generic [`Style`] named `style`, else text.
pub fn generic_style(style: &str) -> Style {
	Style::from_word(style).unwrap_or(Style::Text)
}

/// Round a gauge to the resolution it displays so finer changes don't redraw
/// it.
#[expect(clippy::cast_possible_truncation, reason = "CSS uses f32 for the rounded value")]
fn quantize(value: impl Into<f64>, scale: f64) -> f32 {
	((value.into() * scale).round_ties_even() / scale) as f32
}

/// Disk and usage fills and ticks share a thousand-step track.
fn gauge(share: impl Into<f64>) -> f32 {
	quantize(share.into().clamp(0.0, 1.0), 1000.0)
}

/// The visible interval of a full-width segment in a split bar.
fn clip(start: impl Into<f64>, end: impl Into<f64>) -> InlineStyle {
	InlineStyle::new()
		.with_var("--a", quantize(start, 10_000.0))
		.with_var("--b", quantize(end, 10_000.0))
}

/// The widest figure [`bytes`] writes.
const BYTES_MAX: &str = "999";

/// A figure that changes with each sample, `text`, in a span of classes
/// `wg-fig` and `class` as wide as `widest` (the widest text it can show,
/// drawn unseen): right-aligned there and ellipsized past it, so the bar
/// holds still as it changes (`widgets.css`).
fn reading(class: &str, text: impl Into<String>, widest: impl Into<String>) -> El {
	El::span(format!("wg-fig {class}"))
		.attr("data-max", widest)
		.kid(El::span("wg-fig-v").text(text))
}

/// `n` bytes as a figure of at most three characters ([`BYTES_MAX`]) and its
/// binary unit: `742` `KB`, `1.2` `MB`, `0` `B`. One decimal below 10, and
/// the next unit from 1000, so a reading never outgrows its room.
#[expect(clippy::cast_precision_loss, reason = "a reading to one decimal")]
fn bytes(n: u64) -> (String, &'static str) {
	const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
	if n < 1000 {
		return (n.to_string(), UNITS[0]);
	}
	let mut value = n as f64 / 1024.0;
	let mut unit = 1;
	while value >= 999.5 && unit + 1 < UNITS.len() {
		value /= 1024.0;
		unit += 1;
	}
	let figure = if value < 9.95 {
		format!("{value:.1}")
	} else {
		format!("{value:.0}")
	};
	(figure, UNITS[unit])
}

#[cfg(test)]
mod tests {
	use super::{BYTES_MAX, bytes};

	#[test]
	fn byte_readings_step_up_before_they_outgrow_three_characters() {
		assert_eq!(bytes(0), ("0".to_owned(), "B"));
		assert_eq!(bytes(999), ("999".to_owned(), "B"));
		assert_eq!(bytes(1000), ("1.0".to_owned(), "KB"));
		assert_eq!(bytes(10_188), ("9.9".to_owned(), "KB"));
		assert_eq!(bytes(10_189), ("10".to_owned(), "KB"));
		assert_eq!(bytes(1_023_487), ("999".to_owned(), "KB"));
		assert_eq!(bytes(1_023_488), ("1.0".to_owned(), "MB"));
		for shift in 0..50 {
			let at = 1u64 << shift;
			for n in [at - 1, at, at + at / 2, at * 999 / 1000] {
				let (figure, _) = bytes(n);
				assert!(figure.len() <= BYTES_MAX.len(), "{n} reads {figure}");
			}
		}
	}
}
