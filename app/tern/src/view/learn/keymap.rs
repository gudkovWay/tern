//! Dual Latin (EN) + Cyrillic (RU) keyboard mapping for Tern Learn.
//!
//! Invariant: NEVER claims `Tab` (reserved strictly for focus navigation and
//! pane/palette chrome). All shortcuts ignore events when focus is inside an
//! editable `<input>` / `<textarea>` except `Escape`.

use stencil_ui::{Key, Modifiers};

/// Logical keyboard actions inside a focused Learn block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LearnKeyAction {
	/// Select choice index `0..=3` (`1`–`4`).
	PickChoice(usize),
	/// Select first-class «Не знаю» (`0`).
	PickIdk,
	/// Primary contextual action (`Space` / `Enter`): reveal answer in `Повтор`,
	/// submit selected choice in `Предикт`/`Тренировка`, or advance.
	PrimaryAction,
	/// Reveal next rung of the 6-step Hint Ladder (`r` / `к`).
	NextHint,
	/// Toggle inline Answer-Redacted Side Question dock (`j` / `о`).
	ToggleSideQuestion,
	/// Cycle learning mode `Разбор -> Предикт -> Тренировка -> Повтор` (`Alt+T` / `Alt+е`).
	CycleMode,
	/// Generate next parametric variant (`n` / `т`).
	NextVariant,
	/// Toggle inline `Уровни (L0–L8)` curriculum list (`l` / `д`).
	ToggleLevels,
	/// Close inline Side Question / Levels overlay (`Escape`).
	Escape,
}

/// Maps a `stencil_ui` key event to a [`LearnKeyAction`].
///
/// - Never claims `Key::Tab`.
/// - When `in_input` is `true`, only `Key::Escape` is handled so typing inside
///   the thinking trace or Side Question fields is never intercepted.
#[must_use]
pub fn map_key(key: &Key, mods: Modifiers, in_input: bool) -> Option<LearnKeyAction> {
	if matches!(key, Key::Tab) {
		return None;
	}
	if in_input {
		return matches!(key, Key::Escape).then_some(LearnKeyAction::Escape);
	}
	// Never intercept Cmd/Ctrl chords (⌘K, ⌘C, ⌘W, etc.).
	if mods.primary || mods.secondary {
		return None;
	}

	if mods.alt {
		return match key {
			Key::Char('t' | 'T' | 'е' | 'Е') => Some(LearnKeyAction::CycleMode),
			_ => None,
		};
	}

	match key {
		Key::Char('1') => Some(LearnKeyAction::PickChoice(0)),
		Key::Char('2') => Some(LearnKeyAction::PickChoice(1)),
		Key::Char('3') => Some(LearnKeyAction::PickChoice(2)),
		Key::Char('4') => Some(LearnKeyAction::PickChoice(3)),
		Key::Char('0') => Some(LearnKeyAction::PickIdk),
		Key::Space | Key::Enter => Some(LearnKeyAction::PrimaryAction),
		Key::Char('r' | 'R' | 'к' | 'К') => Some(LearnKeyAction::NextHint),
		Key::Char('j' | 'J' | 'о' | 'О') => Some(LearnKeyAction::ToggleSideQuestion),
		Key::Char('n' | 'N' | 'т' | 'Т') => Some(LearnKeyAction::NextVariant),
		Key::Char('l' | 'L' | 'д' | 'Д') => Some(LearnKeyAction::ToggleLevels),
		Key::Escape => Some(LearnKeyAction::Escape),
		_ => None,
	}
}

#[cfg(test)]
mod tests {
	use stencil_ui::{Key, Modifiers};

	use super::{LearnKeyAction, map_key};

	#[test]
	fn maps_latin_and_cyrillic_shortcuts_identically() {
		let plain = Modifiers::default();
		let alt = Modifiers { alt: true, ..Modifiers::default() };

		// Numeric choices + first-class IDK
		assert_eq!(map_key(&Key::Char('1'), plain, false), Some(LearnKeyAction::PickChoice(0)));
		assert_eq!(map_key(&Key::Char('2'), plain, false), Some(LearnKeyAction::PickChoice(1)));
		assert_eq!(map_key(&Key::Char('3'), plain, false), Some(LearnKeyAction::PickChoice(2)));
		assert_eq!(map_key(&Key::Char('4'), plain, false), Some(LearnKeyAction::PickChoice(3)));
		assert_eq!(map_key(&Key::Char('0'), plain, false), Some(LearnKeyAction::PickIdk));

		// Reveal / Submit
		assert_eq!(map_key(&Key::Space, plain, false), Some(LearnKeyAction::PrimaryAction));
		assert_eq!(map_key(&Key::Enter, plain, false), Some(LearnKeyAction::PrimaryAction));

		// Next hint: r / к
		for ch in ['r', 'R', 'к', 'К'] {
			assert_eq!(map_key(&Key::Char(ch), plain, false), Some(LearnKeyAction::NextHint));
		}

		// Side question: j / о
		for ch in ['j', 'J', 'о', 'О'] {
			assert_eq!(
				map_key(&Key::Char(ch), plain, false),
				Some(LearnKeyAction::ToggleSideQuestion)
			);
		}

		// Next variant: n / т
		for ch in ['n', 'N', 'т', 'Т'] {
			assert_eq!(map_key(&Key::Char(ch), plain, false), Some(LearnKeyAction::NextVariant));
		}

		// Cycle mode: Alt+T / Alt+е
		for ch in ['t', 'T', 'е', 'Е'] {
			assert_eq!(map_key(&Key::Char(ch), alt, false), Some(LearnKeyAction::CycleMode));
		}
	}

	#[test]
	fn never_claims_tab_or_intercepts_typing_in_inputs() {
		let plain = Modifiers::default();
		let alt = Modifiers { alt: true, ..Modifiers::default() };
		let cmd = Modifiers { primary: true, ..Modifiers::default() };

		assert_eq!(map_key(&Key::Tab, plain, false), None);
		assert_eq!(map_key(&Key::Tab, alt, false), None);
		assert_eq!(map_key(&Key::Tab, plain, true), None);

		// Typing inside thinking trace or side-question inputs must never fire shortcuts.
		assert_eq!(map_key(&Key::Char('r'), plain, true), None);
		assert_eq!(map_key(&Key::Char('к'), plain, true), None);
		assert_eq!(map_key(&Key::Char('1'), plain, true), None);
		assert_eq!(map_key(&Key::Space, plain, true), None);
		assert_eq!(map_key(&Key::Escape, plain, true), Some(LearnKeyAction::Escape));

		// Primary modifier chords belong to Tern chrome (⌘K, ⌘C, etc.).
		assert_eq!(map_key(&Key::Char('r'), cmd, false), None);
		assert_eq!(map_key(&Key::Char('j'), cmd, false), None);
	}
}
