//! The Tern Learn widget in `#widgetbar` (`learn`):
//! shows `Learn · N` (live FSRS-6 due count) behind the brain glyph; renders as
//! an outline capsule when `widget_look` is `Outline` (`html.tn-wl-outline`).
//! Clicking it opens or focuses the native Tern Learn pane immediately.

use super::{Cx, Face, StyleDef};
use crate::{
	view::{
		commands::Command,
		learn,
		widgets::draw::{Act, Glyph, Meter},
	},
	widgets::{Builtin, Style},
};

/// Styles offered by the `learn` widget.
pub const STYLES: &[StyleDef] = &[Style::Text.def()];

/// What the `learn` widget shows in `#widgetbar`.
pub fn face(_cx: &Cx<'_>, _style: &str) -> Face {
	let s = learn::widget_summary();
	let text = format!("Learn · {}", s.due_count);
	let title = if s.next_topic.is_empty() {
		format!(
			"Tern Learn · {} к повтору ({}/{} сегодня)\nКлик: открыть Учёбу",
			s.due_count, s.reviewed_today, s.daily_goal
		)
	} else {
		format!(
			"Tern Learn · {} к повтору ({}/{} сегодня)\n{} · {}\nКлик: открыть Учёбу",
			s.due_count, s.reviewed_today, s.daily_goal, s.next_level_code, s.next_topic
		)
	};
	let tone = if s.due_count > 0 {
		Some(String::from("accent"))
	} else {
		Some(String::from("muted"))
	};
	Face::Meter(
		Meter {
			icon: Some(Glyph::Icon(Builtin::Learn.icon())),
			text,
			title,
			tone,
			click: Some(Act::Command(Command::NewLearnBlock.id().to_owned())),
			..Meter::default()
		},
		Style::Text,
	)
}
