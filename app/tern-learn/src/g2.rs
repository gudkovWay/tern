//! Even G2 glasses text sanitization, `36ch` layout budgets, and card view models.
//!
//! Mirrors `app/tern-g2/src/lens.ts`'s `stripTofu` rules so no emoji, variation
//! selector, ZWJ, or PUA glyph ever reaches the Even G2 optical display as tofu
//! (`□`), and enforces the strict line budgets (`<= 2 × 36ch` for prompts,
//! `<= 4 × 36ch` for reveal/answer cards).

use serde::{Deserialize, Serialize};

use crate::fsrs::Rating;

/// Maximum visible characters per line on Even G2 `576×288` monochrome HUD.
pub const G2_MAX_CHARS_PER_LINE: usize = 36;

/// Maximum lines on a full-text Even G2 learn card (prompt or reveal).
pub const G2_CARD_MAX_LINES: usize = 4;

/// Maximum prompt lines when the Even G2 `question` list topology is shown.
pub const G2_PROMPT_MAX_LINES: usize = 2;

/// Maximum visible characters per row in the Even G2 Dashboard Widget `focus` block
/// (`<= 22` Cyrillic chars keeps 2 lines strictly within the `284×56` widget box).
pub const G2_WIDGET_MAX_CHARS: usize = 22;

/// Returns `true` if `ch` would render as tofu (`□`) or corrupt layout on Even G2.
pub const fn is_tofu_char(ch: char) -> bool {
	let cp = ch as u32;
	matches!(
		cp,
		0x200D // Zero-Width Joiner
		| 0x20E3 // Combining Enclosing Keycap
		| 0xFE00..=0xFE0F // Variation Selectors
		| 0xE000..=0xF8FF // BMP Private Use Area (Nerd Fonts)
		| 0xF0000..=0xFFFFD // Supplementary Private Use Area-A
		| 0x100000..=0x10FFFD // Supplementary Private Use Area-B
		| 0x231A..=0x231B // Watch / Hourglass
		| 0x23E9..=0x23F3 // Media / timer pictographs
		| 0x23F8..=0x23FA
		| 0x25AA..=0x25AB
		| 0x25B6 | 0x25C0
		| 0x25FB..=0x25FE
		| 0x2600..=0x27BF // Misc Symbols & Dingbats
		| 0x2934..=0x2935
		| 0x2B05..=0x2B07
		| 0x2B1B..=0x2B1C
		| 0x2B50 | 0x2B55
		| 0x3030 | 0x303D | 0x3297 | 0x3299
		| 0x1F000..=0x1FAFF // Emoji, flags, pictographs, symbols
	)
}

/// Strips emoji, variation selectors, ZWJ, PUA Nerd Font glyphs, and control /
/// line-separator characters, collapsing repeated spaces and trimming ends.
pub fn strip_tofu(text: &str) -> String {
	let mut buf = String::with_capacity(text.len());
	let mut last_space = true;
	for ch in text.chars() {
		if is_tofu_char(ch) {
			continue;
		}
		if ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}' {
			if !last_space {
				buf.push(' ');
				last_space = true;
			}
			continue;
		}
		if ch == ' ' {
			if !last_space {
				buf.push(' ');
				last_space = true;
			}
		} else {
			buf.push(ch);
			last_space = false;
		}
	}
	if buf.ends_with(' ') {
		buf.pop();
	}
	buf
}

/// Returns `true` when `text` contains zero tofu/PUA/emoji/control characters.
pub fn is_tofu_free(text: &str) -> bool {
	!text.chars().any(|ch| is_tofu_char(ch) || ch.is_control() || ch == '\u{2028}' || ch == '\u{2029}')
}

/// Clamps a single line to `max_chars` Unicode scalar values, adding `…` on overflow.
pub fn clamp_chars(text: &str, max_chars: usize) -> String {
	let clean = strip_tofu(text);
	if max_chars == 0 {
		return String::new();
	}
	let count = clean.chars().count();
	if count <= max_chars {
		return clean;
	}
	if max_chars == 1 {
		return "…".to_owned();
	}
	let mut out: String = clean.chars().take(max_chars - 1).collect();
	while out.ends_with(' ') {
		out.pop();
	}
	out.push('…');
	out
}

/// Clamps a single line to Even G2's [`G2_MAX_CHARS_PER_LINE`] (`36ch`) budget.
pub fn clamp_36ch(text: &str) -> String {
	clamp_chars(text, G2_MAX_CHARS_PER_LINE)
}

/// Word-wraps `text` into at most `max_lines` lines of at most `max_chars` chars.
///
/// Any overflow beyond `max_lines` is truncated cleanly with `…` on the last
/// allowed line.
pub fn wrap_lines(text: &str, max_lines: usize, max_chars: usize) -> Vec<String> {
	if max_lines == 0 || max_chars == 0 {
		return Vec::new();
	}
	let mut result: Vec<String> = Vec::new();
	let mut overflowed = false;

	for raw_paragraph in text.split('\n') {
		let clean = strip_tofu(raw_paragraph);
		if clean.is_empty() {
			continue;
		}
		let mut current = String::new();
		let mut current_len = 0usize;

		for word in clean.split_whitespace() {
			let word_len = word.chars().count();
			if current.is_empty() {
				if word_len <= max_chars {
					current.push_str(word);
					current_len = word_len;
				} else {
					let chunks = split_long_word(word, max_chars);
					for (idx, chunk) in chunks.iter().enumerate() {
						let is_last = idx + 1 == chunks.len();
						if is_last {
							current.clone_from(chunk);
							current_len = chunk.chars().count();
						} else if result.len() + 1 < max_lines {
							result.push(chunk.clone());
						} else {
							result.push(clamp_chars(chunk, max_chars));
							overflowed = true;
							break;
						}
					}
					if overflowed {
						break;
					}
				}
			} else if current_len + 1 + word_len <= max_chars {
				current.push(' ');
				current.push_str(word);
				current_len += 1 + word_len;
			} else {
				if result.len() + 1 >= max_lines {
					overflowed = true;
					break;
				}
				result.push(std::mem::take(&mut current));
				if word_len <= max_chars {
					current.push_str(word);
					current_len = word_len;
				} else {
					current = clamp_chars(word, max_chars);
					current_len = current.chars().count();
				}
			}
		}

		if !current.is_empty() && result.len() < max_lines {
			result.push(current);
		}
		if overflowed {
			break;
		}
	}

	if overflowed
		&& let Some(last) = result.last_mut()
		&& !last.ends_with('…')
	{
		let len = last.chars().count();
		if len >= max_chars {
			let mut trimmed: String = last.chars().take(max_chars.saturating_sub(1)).collect();
			while trimmed.ends_with(' ') {
				trimmed.pop();
			}
			trimmed.push('…');
			*last = trimmed;
		} else {
			last.push('…');
		}
	}

	result
}

fn split_long_word(word: &str, max_chars: usize) -> Vec<String> {
	let mut chunks = Vec::new();
	let mut cur = String::new();
	let mut cur_len = 0;
	for ch in word.chars() {
		if cur_len == max_chars {
			chunks.push(std::mem::take(&mut cur));
			cur_len = 0;
		}
		cur.push(ch);
		cur_len += 1;
	}
	if !cur.is_empty() {
		chunks.push(cur);
	}
	chunks
}

/// Word-wraps `text` into at most `max_lines` lines of `<= 36ch`.
pub fn wrap_36ch(text: &str, max_lines: usize) -> Vec<String> {
	wrap_lines(text, max_lines, G2_MAX_CHARS_PER_LINE)
}

/// Checks whether every line is tofu-free and within `(max_lines, max_chars)`.
pub fn fits_g2_lines(lines: &[String], max_lines: usize, max_chars: usize) -> bool {
	!lines.is_empty()
		&& lines.len() <= max_lines
		&& lines.iter().all(|line| {
			!line.trim().is_empty() && is_tofu_free(line) && line.chars().count() <= max_chars
		})
}

/// Validates that a cue's prompt fits `<= 2 × 36ch` and its answer fits `<= 4 × 36ch`
/// with zero emoji / PUA / tofu characters.
pub fn validate_g2_cue(prompt: &str, answer_lines: &[String]) -> Result<(), String> {
	if prompt.trim().is_empty() {
		return Err("cue prompt must be non-empty".to_owned());
	}
	for raw_line in prompt.split('\n') {
		if !is_tofu_free(raw_line) {
			return Err(format!("cue prompt contains forbidden G2/tofu characters: {prompt:?}"));
		}
	}
	let wrapped_prompt = wrap_36ch(prompt, G2_PROMPT_MAX_LINES);
	let unwrapped_prompt = wrap_36ch(prompt, G2_PROMPT_MAX_LINES + 2);
	if wrapped_prompt.is_empty()
		|| unwrapped_prompt.len() > G2_PROMPT_MAX_LINES
		|| wrapped_prompt.iter().any(|l| l.ends_with('…') && !prompt.trim_end().ends_with('…'))
	{
		return Err(format!(
			"cue prompt exceeds G2 2x36ch budget ({} wrapped lines): {prompt:?}",
			unwrapped_prompt.len()
		));
	}
	if !fits_g2_lines(answer_lines, G2_CARD_MAX_LINES, G2_MAX_CHARS_PER_LINE) {
		return Err(format!(
			"cue answer_lines violates G2 4x36ch tofu-free budget (count={}): {answer_lines:?}",
			answer_lines.len()
		));
	}
	Ok(())
}

/// Sub-state of an Even G2 Learn review card frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum G2LearnPhase {
	/// Question-only card (`topology: 'full'`, `review: false`).
	Prompt,
	/// Revealed answer card (`topology: 'full'`, `review: true`).
	Reveal,
	/// Native `ListContainer` grade menu (`topology: 'question'`, 4 choices).
	Grade,
}

/// One selectable rating item inside Even G2's `Grade` list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct G2GradeChoice {
	/// Stable `targetId` echoed back by Even G2 gesture payloads (`good|hard|again|unclear`).
	pub target_id:     String,
	/// Optional `FSRS-6` rating (`None` for non-scheduling `FlagUnclear`).
	pub rating:        Option<Rating>,
	/// `true` when selecting this item flags the cue as unclear without changing schedule.
	pub flag_unclear:  bool,
	/// Short Russian label guaranteed tofu-free and `<= 36ch`.
	pub label:         String,
}

impl G2GradeChoice {
	/// Standard 4-choice Even G2 grading list matching `app/tern-g2`'s `learn` screen.
	pub fn standard_choices() -> Vec<Self> {
		vec![
			Self {
				target_id:    "good".to_owned(),
				rating:       Some(Rating::Good),
				flag_unclear: false,
				label:        "Помню".to_owned(),
			},
			Self {
				target_id:    "hard".to_owned(),
				rating:       Some(Rating::Hard),
				flag_unclear: false,
				label:        "Трудно".to_owned(),
			},
			Self {
				target_id:    "again".to_owned(),
				rating:       Some(Rating::Again),
				flag_unclear: false,
				label:        "Снова".to_owned(),
			},
			Self {
				target_id:    "unclear".to_owned(),
				rating:       None,
				flag_unclear: true,
				label:        "Неясно".to_owned(),
			},
		]
	}
}

/// Even G2 Learn card payload ready to be mapped 1-to-1 into `Frame { screen: "learn", ... }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct G2LearnCard {
	/// Generation-bound card identifier (`"<node_id>:<cue_id>:<revision>"`).
	pub card_id:       String,
	/// Curriculum node identifier.
	pub node_id:       String,
	/// Active cue identifier.
	pub cue_id:        String,
	/// Human-readable Russian topic title.
	pub node_title:    String,
	/// Curriculum level `0..=8`.
	pub level:         u8,
	/// Monotonic node schedule revision (guards against stale gestures).
	pub revision:      u64,
	/// Current interaction phase (`Prompt` -> `Reveal` -> `Grade`).
	pub phase:         G2LearnPhase,
	/// Header line (`<= 36ch`, tofu-free).
	pub title:         String,
	/// Prompt lines (`<= 2 × 36ch`, tofu-free).
	pub prompt_lines:  Vec<String>,
	/// Answer lines (`<= 4 × 36ch`, tofu-free).
	pub answer_lines:  Vec<String>,
	/// Grade choices populated when `phase == G2LearnPhase::Grade`.
	pub choices:       Vec<G2GradeChoice>,
	/// Footer gesture hint (`<= 36ch`, tofu-free).
	pub footer:        String,
	/// Number of due cards remaining including this card.
	pub due_remaining: usize,
}

/// Idle-only summary consumed by `app/tern/src/view/g2_dashboard.rs` in the `None` branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct G2IdleSummary {
	/// Number of currently due cards (`ActivationStatus::Due` and `due_at_ms <= now_ms`).
	pub due_count:  usize,
	/// Title of the highest-priority due topic, sanitized and clamped.
	pub next_topic: Option<String>,
	/// `true` when the store state was loaded cleanly and is fresh.
	pub fresh:      bool,
}

impl G2IdleSummary {
	/// Formats the 2-line Even G2 Dashboard Widget `focus` fallback when idle.
	///
	/// Returns `None` if `due_count == 0` or `!fresh`, so the dashboard falls back
	/// cleanly to its default idle status.
	pub fn format_focus(&self) -> Option<String> {
		if !self.fresh || self.due_count == 0 {
			return None;
		}
		let header = clamp_chars(&format!("Learn: {} к повтору", self.due_count), G2_WIDGET_MAX_CHARS);
		let topic = self.next_topic.as_deref().map_or_else(
			|| "Повтор карточек".to_owned(),
			|t| clamp_chars(t, G2_WIDGET_MAX_CHARS),
		);
		Some(format!("{header}\n{topic}"))
	}
}
