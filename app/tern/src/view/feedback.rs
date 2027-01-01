//! Selected chat passages belong to one pane and one live surface, not the
//! clipboard.
use stencil_term::{SurfaceId, surface::part::Chat};
use stencil_ui::{Document, Event, EventKind, Key, Modifiers, NodeId, ScrollBlock, Tag};
use tern_surface::notes::{Note, TextRange};

use super::{Tern, composer, defer};
use crate::session::Pane;

pub(crate) mod anchors;

pub(super) const OWNER: &str = "tern:chat-feedback";
const ROW: &str = "[data-role='omp.composer.chips'],[data-composer-part='attachments']";
const BAR: &str = "[data-role='omp.composer.bar']";

/// Local utility / UI slash commands across `tern-acpchat` and OMP that do not
/// send a prompt turn; submitting them must not attach quotes or clear pending
/// review items.
const LOCAL_SLASH_COMMANDS: &[&str] = &[
	"model", "mode", "help", "new", "sessions", "log", "copy", "quit", "exit", "fork", "rewind",
	"agents", "config", "logout", "clear", "settings", "theme", "status", "usage", "export",
	"jobs", "switch", "effort", "login", "mcp", "history", "reload", "hotkeys", "tools",
];

#[derive(Clone)]
pub(super) struct Source {
	key:     SurfaceId,
	surface: String,
	ranges:  Vec<TextRange>,
	text:    String,
}

struct Item {
	id:      usize,
	source:  Source,
	/// None is agreement; Some is a reply (empty string = plain quotation).
	comment: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
	/// Unified slot shows the live program editor (`omp.composer.line`).
	Main,
	/// Unified slot shows the borderless reply input for reply item `id`;
	/// `omp.composer.line` is hidden; composer wears the Ember mode ring.
	Reply(usize),
	/// Main prompt input remains active & visible; compact read-only Quote
	/// Peek header shows the full `👍` passage + quick convert-to-reply.
	Peek(usize),
	/// Inline read-only Preview of the exact `compose_submission()` output.
	Preview,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SubmitKey {
	Enter,
	CtrlEnter,
	CtrlQ,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SubmissionEdit {
	/// UTF-16 offset in `draft` where `inserted` is spliced (`from == to`).
	pub insert_at_utf16: usize,
	/// Text inserted without replacing any existing draft chars (preserves OMP
	/// rich media/paste atoms).
	pub inserted:        String,
	/// Full resulting prompt string (shared byte-for-byte with `Mode::Preview`).
	pub preview:         String,
	/// True when `draft` is a local utility slash command that should execute
	/// without attaching feedback or clearing pending review items.
	pub bypass_local:    bool,
}

struct Mounted {
	row:          NodeId,
	col:          NodeId,
	chips:        NodeId,
	slot:         NodeId,
	input:        Option<NodeId>,
	preview_btn:  Option<NodeId>,
	preview_body: Option<NodeId>,
	preview_note: Option<NodeId>,
	preview_text: Option<String>,
}

pub(crate) struct Review {
	key:            SurfaceId,
	next:           usize,
	items:          Vec<Item>,
	mode:           Mode,
	expanded_quote: bool,
	mounted:        Option<Mounted>,
	dirty:          bool,
	reveal:         Option<usize>,
}

impl Review {
	fn new(key: SurfaceId) -> Self {
		Self {
			key,
			next: 1,
			items: Vec::new(),
			mode: Mode::Main,
			expanded_quote: false,
			mounted: None,
			dirty: true,
			reveal: None,
		}
	}

	fn reset(&mut self, key: SurfaceId) {
		self.key = key;
		self.next = 1;
		self.items.clear();
		self.mode = Mode::Main;
		self.expanded_quote = false;
		self.dirty = true;
		self.reveal = None;
	}

	/// 1-based sequential ordinal among reply items (`comment.is_some()`),
	/// keeping `↩ 1..N` independent of `👍` agreements.
	fn reply_ordinal(&self, id: usize) -> Option<usize> {
		self.items
			.iter()
			.filter(|i| i.comment.is_some())
			.position(|i| i.id == id)
			.map(|idx| idx + 1)
	}

	fn feedback_body(&self) -> String {
		let mut text = String::new();
		if self.items.iter().any(|i| i.comment.is_none()) {
			text.push_str(
				"Согласен с отмеченными тезисами для текущей задачи. Сохрани это направление, но \
				 укажи на новые противоречия. Отсутствие отметки не означает несогласия. Это не \
				 разрешение на действия.\n\n",
			);
			for item in self.items.iter().filter(|i| i.comment.is_none()) {
				text.push_str(&composer::quote(&item.source.text));
			}
		}
		for item in &self.items {
			if let Some(comment) = &item.comment {
				text.push_str(if comment.trim().is_empty() {
					"Цитата:\n"
				} else {
					"К фрагменту:\n"
				});
				text.push_str(&composer::quote(&item.source.text));
				if !comment.trim().is_empty() {
					text.push_str(comment.trim_end());
					text.push_str("\n\n");
				}
			}
		}
		text.trim_end().to_owned()
	}

	/// Synchronously copies the live `.tn-review-input` textarea value back
	/// into the active reply item so no keystroke queued in `defer_tracked` is
	/// lost across mode switches, rebuilds, or submit.
	fn sync_live_input(&mut self, ui: &mut Document, commit_ime: bool) {
		let Mode::Reply(active_id) = self.mode else {
			return;
		};
		let Some(field) = self
			.mounted
			.as_ref()
			.and_then(|m| m.input)
			.filter(|&el| ui.contains(el))
		else {
			return;
		};
		if commit_ime {
			ui.commit_composition(field);
		}
		let val = ui.input_value(field).to_owned();
		if let Some(item) = self.items.iter_mut().find(|i| i.id == active_id) {
			item.comment = Some(val);
		}
	}
}

/// Returns the leading slash-command token if `draft` starts with a slash
/// command (`/swarm`, `/plan`, `/review:strict`), excluding filesystem paths
/// (`/home/q/file.rs`), comments (`// note`), and bare `/ `.
pub(super) fn leading_slash_command(draft: &str) -> Option<&str> {
	let trimmed = draft.trim_start_matches([' ', '\t']);
	let rest = trimmed.strip_prefix('/')?;
	let token = rest
		.split(|c: char| c.is_whitespace())
		.next()
		.unwrap_or_default();
	let first = token.chars().next()?;
	if !first.is_ascii_alphanumeric() {
		return None;
	}
	if !token
		.chars()
		.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
	{
		return None;
	}
	Some(token)
}

/// Whether `draft` begins with a local utility slash command that should pass
/// through without attaching feedback or clearing pending review items.
pub(super) fn is_local_slash_command(draft: &str) -> bool {
	leading_slash_command(draft)
		.is_some_and(|cmd| LOCAL_SLASH_COMMANDS.iter().any(|c| c.eq_ignore_ascii_case(cmd)))
}

/// Pure serialization function shared by `submit()` and `Mode::Preview`.
pub(super) fn compose_submission(draft: &str, review: &Review) -> SubmissionEdit {
	if is_local_slash_command(draft) {
		return SubmissionEdit {
			insert_at_utf16: 0,
			inserted:        String::new(),
			preview:         draft.to_owned(),
			bypass_local:    true,
		};
	}
	let feedback = review.feedback_body();
	if feedback.is_empty() {
		return SubmissionEdit {
			insert_at_utf16: 0,
			inserted:        String::new(),
			preview:         draft.to_owned(),
			bypass_local:    false,
		};
	}
	if leading_slash_command(draft).is_some() {
		let first_line = draft.split('\n').next().unwrap_or(draft);
		let first_trimmed = first_line.trim_start_matches([' ', '\t']);
		let first_line_has_space = first_trimmed.contains([' ', '\t']);
		let sep = if !draft.contains('\n') && !first_line_has_space {
			// Bare `/cmd`: include a trailing space before `\n\n` so OMP's
			// `indexOf(" ")` file-command parser and tern-acpchat's whitespace
			// splitter both parse `(cmd, feedback)` identically.
			" \n\n"
		} else if draft.ends_with("\n\n") {
			""
		} else if draft.ends_with('\n') {
			"\n"
		} else {
			"\n\n"
		};
		let inserted = format!("{sep}{feedback}");
		let preview = format!("{draft}{inserted}");
		SubmissionEdit {
			insert_at_utf16: draft.encode_utf16().count(),
			inserted,
			preview,
			bypass_local: false,
		}
	} else {
		let inserted = if draft.is_empty() {
			feedback
		} else {
			format!("{feedback}\n\n")
		};
		let preview = format!("{inserted}{draft}");
		SubmissionEdit {
			insert_at_utf16: 0,
			inserted,
			preview,
			bypass_local: false,
		}
	}
}

/// Cleans captured quote text from stray leading list-marker punctuation
/// (e.g. `". "` or `") "` from partial ordered-list drags) while preserving
/// genuine text like `.env` and multi-line structure.
pub(super) fn clean_quote_source(text: &str) -> String {
	let trimmed = text.trim();
	let mut s = trimmed;
	loop {
		if let Some(rest) = s.strip_prefix(". ").or_else(|| s.strip_prefix(") ")) {
			s = rest.trim_start();
			continue;
		}
		if let Some(rest) = s.strip_prefix(".\t").or_else(|| s.strip_prefix(")\t")) {
			s = rest.trim_start();
			continue;
		}
		break;
	}
	s.to_owned()
}

/// Strips leading Markdown block markers (`1. `, `3) `, `- `, `> `, `# `, `. `)
/// and inline Markdown syntax (backticks, `**`/`__`/`~~`, `[label](url)`) for
/// compact chip labels, then truncates cleanly on a char boundary.
pub(super) fn chip_snippet(text: &str) -> String {
	let first_line = text
		.lines()
		.map(str::trim)
		.find(|l| !l.is_empty())
		.unwrap_or_default();
	let stripped = strip_leading_block_markers(first_line);
	let inline = strip_inline_markdown(stripped);
	let mut collapsed = inline.split_whitespace().collect::<Vec<_>>().join(" ");
	if collapsed.is_empty() {
		collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
	}
	if let Some((end, _)) = collapsed.char_indices().nth(22) {
		let trimmed = collapsed[..end].trim_end().len();
		collapsed.truncate(trimmed);
		collapsed.push('…');
	}
	collapsed
}

fn strip_leading_block_markers(mut s: &str) -> &str {
	loop {
		s = s.trim_start();
		// Ordered list prefix: digits + `.` or `)` + whitespace.
		let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
		if digits > 0 {
			let after = &s[digits..];
			if let Some(rest) = after
				.strip_prefix('.')
				.or_else(|| after.strip_prefix(')'))
				.filter(|r| r.starts_with(char::is_whitespace))
			{
				s = rest;
				continue;
			}
		}
		// Stray list-marker debris: `. ` or `) `.
		if let Some(rest) = s
			.strip_prefix('.')
			.or_else(|| s.strip_prefix(')'))
			.filter(|r| r.starts_with(char::is_whitespace))
		{
			s = rest;
			continue;
		}
		// Unordered list bullet: `-`, `*`, `+`, `•`, `–`, `—` + whitespace.
		if let Some(first) = s.chars().next()
			&& matches!(first, '-' | '*' | '+' | '•' | '–' | '—')
		{
			let rest = &s[first.len_utf8()..];
			if rest.starts_with(char::is_whitespace) {
				s = rest;
				continue;
			}
		}
		// Blockquote prefix: `>` + optional whitespace.
		if let Some(rest) = s.strip_prefix('>') {
			s = rest;
			continue;
		}
		// Heading prefix: one or more `#` + whitespace.
		let hashes = s.bytes().take_while(|&b| b == b'#').count();
		if hashes > 0 && s[hashes..].starts_with(char::is_whitespace) {
			s = &s[hashes..];
			continue;
		}
		return s;
	}
}

fn strip_inline_markdown(s: &str) -> String {
	// First unwrap `[label](url)` and `![alt](url)` to `label` / `alt`.
	let mut unwrapped = String::with_capacity(s.len());
	let bytes = s.as_bytes();
	let mut i = 0;
	while i < bytes.len() {
		let is_img = bytes[i] == b'!' && i + 1 < bytes.len() && bytes[i + 1] == b'[';
		let bracket = if is_img { i + 1 } else { i };
		if bytes[bracket] == b'['
			&& let Some(close_rel) = s[bracket + 1..].find(']')
		{
			let close = bracket + 1 + close_rel;
			if close + 1 < bytes.len()
				&& bytes[close + 1] == b'('
				&& let Some(paren_rel) = s[close + 2..].find(')')
			{
				unwrapped.push_str(&s[bracket + 1..close]);
				i = close + 2 + paren_rel + 1;
				continue;
			}
		}
		let ch = s[i..].chars().next().unwrap();
		unwrapped.push(ch);
		i += ch.len_utf8();
	}

	// Next strip backticks, `**`, `__`, `~~`, and boundary emphasis `*` / `_`
	// while keeping internal underscores in identifiers like `foo_bar`.
	let chars: Vec<char> = unwrapped.chars().collect();
	let mut out = String::with_capacity(unwrapped.len());
	let mut idx = 0;
	while idx < chars.len() {
		let c = chars[idx];
		if c == '`' {
			idx += 1;
			continue;
		}
		if matches!(c, '*' | '_' | '~') && idx + 1 < chars.len() && chars[idx + 1] == c {
			idx += 2;
			continue;
		}
		if c == '*' || c == '_' {
			let prev_word = idx > 0 && chars[idx - 1].is_alphanumeric();
			let next_word = idx + 1 < chars.len() && chars[idx + 1].is_alphanumeric();
			if !(prev_word && next_word) {
				idx += 1;
				continue;
			}
		}
		out.push(c);
		idx += 1;
	}
	out
}

/// Keeps `pane.notes` 1:1 synchronized with `pane.feedback` items so `👍`
/// agreements and sequential `↩ 1..N` replies always match the chip strip.
fn sync_notes(pane: &mut Pane) {
	pane.notes.remove(OWNER, None);
	let Some(r) = pane.feedback.as_ref() else {
		return;
	};
	let mut reply_n = 0usize;
	for item in &r.items {
		let agree = item.comment.is_none();
		let badge = if agree {
			"👍".to_owned()
		} else {
			reply_n += 1;
			format!("↩ {reply_n}")
		};
		pane.notes.set(Note {
			owner: OWNER.into(),
			id: item.id.to_string(),
			surface: Some(item.source.surface.clone()),
			ranges: item.source.ranges.clone(),
			badge: Some(badge),
			title: Some(
				if agree {
					"Согласен"
				} else {
					"Ответ на фрагмент"
				}
				.into(),
			),
			..Note::default()
		});
	}
}

pub(super) fn selection(app: &Tern, id: u64) -> Option<Source> {
	let pane = app.session.pane(id)?;
	let term = pane.term.as_ref()?;
	let views = app.stage.surfaces(id)?;
	let (surface, parts) = views.selection(&app.ui, term)?;
	if !surface.chat()
		|| term.screen().surfaces().live()?.key() != surface.key()
		|| parts.is_empty()
		|| parts.len() > tern_surface::notes::RANGES_MAX
		|| parts
			.iter()
			.any(|p| p.part != Some(Chat::Reply) || p.thought)
		|| !views.live(term)?.wants_phone_newline(&app.ui)
	{
		return None;
	}
	// Build Source::text from `parts` returned by `views.selection()` rather
	// than `read::selection()`, eliminating `PseudoElement::Marker` (`. `)
	// debris at the source.
	let joined = parts
		.iter()
		.map(|p| p.text.trim())
		.filter(|t| !t.is_empty())
		.collect::<Vec<_>>()
		.join("\n");
	let text = clean_quote_source(&joined);
	(!text.is_empty()).then(|| Source {
		key: surface.key(),
		surface: surface.id().to_owned(),
		text,
		ranges: parts.into_iter().map(|p| p.range).collect(),
	})
}

pub(super) fn add(app: &mut Tern, id: u64, source: Source, agree: bool) {
	let Some(pane) = app.session.pane_mut(id) else {
		return;
	};
	if pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().live())
		.map(|s| s.key())
		!= Some(source.key)
	{
		return;
	}
	let review = pane
		.feedback
		.get_or_insert_with(|| Box::new(Review::new(source.key)));
	if review.key != source.key {
		// Surface changed (e.g. after `/new` or agent restart): reset cleanly
		// instead of deadlocking future selections.
		review.reset(source.key);
	} else {
		review.sync_live_input(&mut app.ui, false);
	}
	app.ui.clear_selection();
	review.dirty = true;
	if let Some(index) = review
		.items
		.iter()
		.position(|i| i.source.ranges == source.ranges && i.comment.is_none() == agree)
	{
		let n = review.items[index].id;
		if agree {
			review.items.remove(index);
			if review.mode == Mode::Peek(n) || review.items.is_empty() {
				review.mode = Mode::Main;
			}
			sync_notes(pane);
		} else {
			review.mode = Mode::Reply(n);
			review.expanded_quote = false;
			review.reveal = Some(n);
		}
		return;
	}
	let n = review.next;
	review.next += 1;
	review
		.items
		.push(Item { id: n, source, comment: (!agree).then(String::new) });
	review.reveal = Some(n);
	if !agree {
		review.mode = Mode::Reply(n);
		review.expanded_quote = false;
	}
	sync_notes(pane);
}

pub(super) fn open(app: &mut Tern, pane_id: u64, id: &str) {
	let Ok(n) = id.parse::<usize>() else {
		return;
	};
	let Some(pane) = app.session.pane(pane_id) else {
		return;
	};
	let Some(item) = pane
		.feedback
		.as_ref()
		.and_then(|r| r.items.iter().find(|i| i.id == n))
	else {
		return;
	};
	let target = if item.comment.is_none() {
		Mode::Peek(n)
	} else {
		Mode::Reply(n)
	};
	action(app, pane_id, Action::Select(target));
}

/// True when the focused pane has an open feedback overlay (`Reply`, `Peek`, or
/// `Preview`) and no IME preedit is active — so `Escape` is kept from the PTY.
pub(super) fn has_open_overlay(app: &Tern) -> bool {
	if app
		.ui
		.focused()
		.is_some_and(|f| app.ui.node(f).input().preedit().is_some())
	{
		return false;
	}
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Some(pane) = app.session.pane(id) else {
		return false;
	};
	let Some(r) = pane.feedback.as_ref() else {
		return false;
	};
	r.mode != Mode::Main
		&& !r.items.is_empty()
		&& pane
			.term
			.as_ref()
			.and_then(|t| t.screen().surfaces().live())
			.is_some_and(|s| s.key() == r.key)
}

/// Closes `Reply` / `Peek` / `Preview` back to `Mode::Main` and restores focus
/// to the terminal grid without deleting any collected chips. Returns `false`
/// while an IME composition preedit is active.
pub(super) fn handle_escape(app: &mut Tern) -> bool {
	if app
		.ui
		.focused()
		.is_some_and(|f| app.ui.node(f).input().preedit().is_some())
	{
		return false;
	}
	let Some(id) = app.session.focus_id() else {
		return false;
	};
	let Some(pane) = app.session.pane_mut(id) else {
		return false;
	};
	let Some(r) = pane.feedback.as_mut() else {
		return false;
	};
	if r.mode == Mode::Main {
		return false;
	}
	r.sync_live_input(&mut app.ui, false);
	r.mode = Mode::Main;
	r.expanded_quote = false;
	r.dirty = true;
	if let Some(handle) = app.stage.grid_handle(id) {
		handle.focus(&mut app.ui);
	}
	app.render();
	true
}

/// Closes `Mode::Preview` back to `Mode::Main` (for bare `Enter` in Preview).
pub(super) fn close_preview(app: &mut Tern, id: u64) -> bool {
	let Some(pane) = app.session.pane_mut(id) else {
		return false;
	};
	let Some(r) = pane.feedback.as_mut() else {
		return false;
	};
	if r.mode != Mode::Preview {
		return false;
	}
	r.mode = Mode::Main;
	r.dirty = true;
	if let Some(handle) = app.stage.grid_handle(id) {
		handle.focus(&mut app.ui);
	}
	app.render();
	true
}

#[derive(Clone, Copy)]
enum Action {
	Select(Mode),
	Close,
	Remove(usize),
	ConvertToReply(usize),
	ToggleQuoteExpand,
	ClearAll,
}

fn action(app: &mut Tern, id: u64, act: Action) {
	let Some(pane) = app.session.pane_mut(id) else {
		return;
	};
	let Some(r) = pane.feedback.as_mut() else {
		return;
	};
	r.sync_live_input(&mut app.ui, false);
	let mut focus_grid = false;
	match act {
		Action::Select(mode) => match mode {
			Mode::Reply(n) | Mode::Peek(n) if !r.items.iter().any(|i| i.id == n) => return,
			Mode::Preview if r.items.is_empty() => return,
			mode => {
				if r.mode == mode {
					r.mode = Mode::Main;
					r.expanded_quote = false;
					focus_grid = true;
				} else {
					let was_reply = matches!(r.mode, Mode::Reply(_));
					r.mode = mode;
					r.expanded_quote = false;
					if let Mode::Reply(n) | Mode::Peek(n) = mode {
						r.reveal = Some(n);
					}
					if was_reply && !matches!(mode, Mode::Reply(_)) {
						focus_grid = true;
					}
				}
			},
		},
		Action::Close => {
			if r.mode == Mode::Main {
				return;
			}
			r.mode = Mode::Main;
			r.expanded_quote = false;
			focus_grid = true;
		},
		Action::Remove(n) => {
			let was_active = matches!(r.mode, Mode::Reply(cur) | Mode::Peek(cur) if cur == n);
			r.items.retain(|i| i.id != n);
			if was_active || r.items.is_empty() {
				r.mode = Mode::Main;
				r.expanded_quote = false;
				if was_active {
					focus_grid = true;
				}
			}
			sync_notes(pane);
		},
		Action::ConvertToReply(n) => {
			if let Some(item) = r.items.iter_mut().find(|i| i.id == n) {
				if item.comment.is_none() {
					item.comment = Some(String::new());
				}
				r.mode = Mode::Reply(n);
				r.expanded_quote = false;
				r.reveal = Some(n);
				sync_notes(pane);
			} else {
				return;
			}
		},
		Action::ToggleQuoteExpand => {
			r.expanded_quote = !r.expanded_quote;
		},
		Action::ClearAll => {
			r.items.clear();
			r.mode = Mode::Main;
			r.expanded_quote = false;
			focus_grid = true;
			sync_notes(pane);
		},
	}
	if let Some(r) = pane.feedback.as_mut() {
		r.dirty = true;
	}
	if focus_grid && let Some(handle) = app.stage.grid_handle(id) {
		handle.focus(&mut app.ui);
	}
	app.render();
}

fn first(ui: &Document, root: NodeId, selector: &str) -> Option<NodeId> {
	ui.query_all_in(root, selector).ok()?.first().copied()
}

fn live_draft_text(pane: &Pane) -> String {
	pane.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().live())
		.and_then(|s| s.doc().focus().and_then(|k| s.doc().get(k)))
		.and_then(|field| field.props().get("text").and_then(|v| v.as_str()))
		.unwrap_or_default()
		.to_owned()
}

fn update_scroll_fades(ui: &mut Document, row: NodeId) {
	if !ui.contains(row) {
		return;
	}
	let at = ui.node(row).scroll;
	let max = ui.max_scroll(row);
	ui.toggle_class(row, "more-start", at.x > 0.5);
	ui.toggle_class(row, "more-end", max.x - at.x > 0.5);
}

fn sideways(doc: &mut Document, ev: &mut Event) {
	let d = ev.delta;
	if d.y != 0.0 && doc.user_scrollable(ev.current)[0] {
		ev.delta = stencil_ui::gfx::Vec2::new(d.x + d.y, 0.0);
	}
}

fn stop_keep_focus(ui: &mut Document, el: NodeId) {
	ui.on_event(el, EventKind::PointerDown, |_, ev| {
		ev.keep_focus();
		ev.stop();
	});
}

fn chrome_button(
	ui: &mut Document,
	parent: NodeId,
	pane: u64,
	classes: &[&str],
	label: &str,
	title: &str,
	act: Action,
) -> NodeId {
	let el = ui.create(Tag::Button);
	ui.set_attr(el, "type", "button");
	for class in classes {
		ui.add_class(el, class);
	}
	ui.set_attr(el, "title", title.to_owned());
	ui.set_attr(el, "aria-label", title.to_owned());
	if !label.is_empty() {
		ui.set_text(el, label);
	}
	stop_keep_focus(ui, el);
	ui.on_event(el, EventKind::Click, move |doc, ev| {
		ev.stop();
		defer(doc, move |app| action(app, pane, act));
	});
	ui.append(parent, el);
	el
}

fn unmount(ui: &mut Document, mounted: Mounted) {
	if ui.contains(mounted.chips) {
		ui.remove(mounted.chips);
	}
	if ui.contains(mounted.slot) {
		ui.remove(mounted.slot);
	}
	if let Some(btn) = mounted.preview_btn
		&& ui.contains(btn)
	{
		ui.remove(btn);
	}
	if ui.contains(mounted.row) {
		ui.toggle_class(mounted.row, "tn-review-row", false);
		ui.toggle_class(mounted.row, "tn-review-has-float-preview", false);
		ui.toggle_class(mounted.row, "more-start", false);
		ui.toggle_class(mounted.row, "more-end", false);
	}
	if ui.contains(mounted.col) {
		ui.toggle_class(mounted.col, "tn-review-editing", false);
		ui.toggle_class(mounted.col, "tn-review-send-ready", false);
	}
}

struct ColCaptured;
struct RowHooked;

pub(super) fn sync(
	ui: &mut Document,
	dock: NodeId,
	pane: &mut Pane,
	send_ready: bool,
	focused: bool,
) {
	let id = pane.id;
	let draft = live_draft_text(pane);
	let live_key = pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().live())
		.map(|s| s.key());
	let Some(r) = pane.feedback.as_mut() else {
		return;
	};
	// If a different live surface replaced the old one (e.g. `/new` or agent
	// restart), unmount and reset cleanly so future selections never deadlock.
	if let Some(key) = live_key
		&& key != r.key
	{
		if let Some(m) = r.mounted.take() {
			unmount(ui, m);
		}
		r.reset(key);
		r.dirty = false;
		pane.notes.remove(OWNER, None);
		return;
	}
	let active = live_key.is_some_and(|key| key == r.key);
	// When the pane loses focus (folds), exit Reply edit mode cleanly while
	// preserving all collected items and any typed reply text.
	if !focused && matches!(r.mode, Mode::Reply(_)) {
		r.sync_live_input(ui, false);
		r.mode = Mode::Main;
		r.expanded_quote = false;
		r.dirty = true;
	}
	let still_mounted = r.mounted.as_ref().is_some_and(|m| {
		ui.contains(m.chips)
			&& ui.contains(m.slot)
			&& ui.ancestors(m.chips).any(|el| el == dock)
			&& m.preview_btn.is_none_or(|b| ui.contains(b))
	});
	if !r.dirty && active && still_mounted {
		let preview_plan = (r.mode == Mode::Preview).then(|| compose_submission(&draft, r));
		if let Some(m) = r.mounted.as_mut() {
			ui.toggle_class(m.col, "tn-review-send-ready", send_ready && !r.items.is_empty());
			// Keep Preview WYSIWYG live as the user edits the main prompt.
			if let Some(plan) = preview_plan
				&& let Some(body) = m.preview_body
				&& ui.contains(body)
			{
				if m.preview_text.as_deref() != Some(plan.preview.as_str()) {
					ui.set_text(body, &plan.preview);
					m.preview_text = Some(plan.preview);
				}
				if let Some(note_el) = m.preview_note
					&& ui.contains(note_el)
				{
					ui.toggle_class(note_el, "sf-hidden", !plan.bypass_local);
				}
			}
		}
		return;
	}

	// Preserve in-progress reply text before tearing down the slot DOM.
	r.sync_live_input(ui, false);
	if let Some(m) = r.mounted.take() {
		unmount(ui, m);
	}
	if !active || r.items.is_empty() {
		r.dirty = false;
		return;
	}
	let Some(row) = first(ui, dock, ROW) else {
		return;
	};
	let Some(col) = ui.parent(row) else {
		return;
	};

	// Hook `col` once to intercept Send clicks ONLY when `tn-review-send-ready`
	// is active (so autocomplete open never swallows Send clicks).
	if ui.state::<ColCaptured>(col).is_none() {
		ui.set_state(col, ColCaptured);
		ui.on_capture(col, EventKind::Click, move |doc, ev| {
			if doc
				.closest(ev.target, "[data-role='omp.composer.send']")
				.is_some()
				&& doc.has_class(col, "tn-review-send-ready")
			{
				ev.stop();
				ev.prevent();
				defer(doc, move |app| {
					let _ = submit(app, id, false);
				});
			}
		});
	}

	// Hook `row` once for desktop sideways vertical-wheel redirect and scroll
	// edge fade updates.
	if ui.state::<RowHooked>(row).is_none() {
		ui.set_state(row, RowHooked);
		ui.on_event(row, EventKind::Wheel, sideways);
		ui.on_event(row, EventKind::Scroll, |doc, ev| {
			update_scroll_fades(doc, ev.current);
		});
	}

	let is_reply_mode = matches!(r.mode, Mode::Reply(_));
	ui.add_class(row, "tn-review-row");
	ui.toggle_class(col, "tn-review-editing", is_reply_mode);
	ui.toggle_class(col, "tn-review-send-ready", send_ready);

	// Build chip strip inside `row`.
	let chips = ui.create(Tag::Div);
	ui.add_class(chips, "sf-deco");
	ui.add_class(chips, "tn-review-chips");
	stop_keep_focus(ui, chips);
	ui.append(row, chips);

	let mut reply_ord = 0usize;
	for item in &r.items {
		let agree = item.comment.is_none();
		let tag_text = if agree {
			"👍".to_owned()
		} else {
			reply_ord += 1;
			format!("↩ {reply_ord}")
		};
		let has_comment = item
			.comment
			.as_deref()
			.is_some_and(|c| !c.trim().is_empty());
		let is_active = matches!(r.mode, Mode::Reply(n) | Mode::Peek(n) if n == item.id);
		let chip = ui.create(Tag::Div);
		ui.add_class(chip, "tn-review-chip");
		ui.add_class(chip, if agree { "agree" } else { "reply" });
		ui.toggle_class(chip, "has-comment", has_comment);
		ui.toggle_class(chip, "active", is_active);
		ui.set_attr(chip, "data-review-id", item.id.to_string());
		ui.append(chips, chip);

		let tooltip = match item.comment.as_deref().map(str::trim) {
			Some(c) if !c.is_empty() => format!("{}\n— {c}", item.source.text),
			_ => item.source.text.clone(),
		};
		let main_btn = ui.create(Tag::Button);
		ui.set_attr(main_btn, "type", "button");
		ui.add_class(main_btn, "tn-review-chip-main");
		ui.set_attr(main_btn, "title", tooltip);
		ui.set_attr(main_btn, "aria-label", format!("{tag_text} {}", chip_snippet(&item.source.text)));
		stop_keep_focus(ui, main_btn);
		let item_id = item.id;
		let target_mode = if agree {
			Mode::Peek(item_id)
		} else {
			Mode::Reply(item_id)
		};
		ui.on_event(main_btn, EventKind::Click, move |doc, ev| {
			ev.stop();
			defer(doc, move |app| action(app, id, Action::Select(target_mode)));
		});
		ui.append(chip, main_btn);

		let tag_el = ui.create(Tag::Span);
		ui.add_class(tag_el, "tn-review-tag");
		ui.set_text(tag_el, &tag_text);
		ui.append(main_btn, tag_el);

		let snippet = chip_snippet(&item.source.text);
		if !snippet.is_empty() {
			let snip_el = ui.create(Tag::Span);
			ui.add_class(snip_el, "tn-review-snippet");
			ui.set_text(snip_el, &snippet);
			ui.append(main_btn, snip_el);
		}
		if has_comment {
			let dot = ui.create(Tag::Span);
			ui.add_class(dot, "tn-review-dot");
			ui.set_attr(dot, "aria-hidden", "true");
			ui.append(main_btn, dot);
		}

		// 1-click delete button (`×`): zero-shift hover overlay on desktop,
		// always-visible >=34px in-flow hit target on `html.tn-phone`.
		let del_btn = ui.create(Tag::Button);
		ui.set_attr(del_btn, "type", "button");
		ui.add_class(del_btn, "tn-review-chip-x");
		ui.set_attr(del_btn, "aria-label", "Удалить");
		ui.set_attr(del_btn, "title", "Удалить");
		ui.set_text(del_btn, "×");
		stop_keep_focus(ui, del_btn);
		ui.on_event(del_btn, EventKind::Click, move |doc, ev| {
			ev.stop();
			defer(doc, move |app| action(app, id, Action::Remove(item_id)));
		});
		ui.append(chip, del_btn);
	}

	// Mount pinned `👁` Preview toggle OUTSIDE the masked scroll track (`row`):
	// prefer `omp.composer.bar` (placed before `.sf-enhance`/`.sf-voice`/Send/Stop),
	// falling back to a direct child of `col` when no bar exists.
	let preview_btn = ui.create(Tag::Button);
	ui.set_attr(preview_btn, "type", "button");
	ui.add_class(preview_btn, "sf-deco");
	ui.add_class(preview_btn, "tn-review-preview-btn");
	ui.toggle_class(preview_btn, "active", r.mode == Mode::Preview);
	ui.set_attr(preview_btn, "aria-label", "Предпросмотр сообщения");
	ui.set_attr(preview_btn, "title", "Предпросмотр сообщения");
	let eye = ui.create(Tag::Span);
	ui.set_text(eye, "👁");
	ui.append(preview_btn, eye);
	let count = ui.create(Tag::Span);
	ui.add_class(count, "tn-review-count");
	ui.set_text(count, &r.items.len().to_string());
	ui.append(preview_btn, count);
	stop_keep_focus(ui, preview_btn);
	ui.on_event(preview_btn, EventKind::Click, move |doc, ev| {
		ev.stop();
		defer(doc, move |app| action(app, id, Action::Select(Mode::Preview)));
	});
	if let Some(bar) = first(ui, col, BAR) {
		let before = ui.children(bar).iter().copied().find(|&c| {
			ui.has_class(c, "sf-enhance")
				|| ui.has_class(c, "sf-voice")
				|| ui.has_class(c, "sf-busy-send")
				|| matches!(
					ui.attr(c, "data-role").and_then(|v| v.text()).as_deref(),
					Some("omp.composer.send" | "omp.composer.stop")
				)
		});
		ui.insert_before(bar, preview_btn, before);
	} else {
		ui.add_class(preview_btn, "tn-review-preview-float");
		ui.add_class(row, "tn-review-has-float-preview");
		ui.append(col, preview_btn);
	}

	// Build unified single-slot container right after `row` inside `col`.
	let slot = ui.create(Tag::Div);
	ui.add_class(slot, "sf-deco");
	ui.add_class(slot, "tn-review-slot");
	ui.set_attr(slot, "data-composer-part", "fold-row");
	stop_keep_focus(ui, slot);
	let after = ui
		.children(col)
		.iter()
		.skip_while(|&&n| n != row)
		.nth(1)
		.copied();
	ui.insert_before(col, slot, after);

	let phone = ui.has_class(ui.root(), "tn-phone");
	let mut input_node = None;
	let mut preview_body = None;
	let mut preview_note = None;
	let mut preview_text = None;

	match r.mode {
		Mode::Main => {
			ui.add_class(slot, "sf-hidden");
		},
		Mode::Reply(n) => {
			if let Some(item) = r.items.iter().find(|i| i.id == n) {
				let ord = r.reply_ordinal(n).unwrap_or(1);
				let header = ui.create(Tag::Div);
				ui.add_class(header, "tn-review-header");
				stop_keep_focus(ui, header);
				ui.append(slot, header);

				let badge = ui.create(Tag::Span);
				ui.add_class(badge, "tn-review-badge");
				ui.set_text(badge, &format!("↩ {ord}"));
				ui.append(header, badge);

				let snip_btn = chrome_button(
					ui,
					header,
					id,
					if r.expanded_quote {
						&["tn-review-snippet-btn", "expanded"]
					} else {
						&["tn-review-snippet-btn"]
					},
					&item.source.text,
					"Развернуть или свернуть цитату",
					Action::ToggleQuoteExpand,
				);
				let _ = snip_btn;

				let actions = ui.create(Tag::Div);
				ui.add_class(actions, "tn-review-header-actions");
				stop_keep_focus(ui, actions);
				ui.append(header, actions);

				let ret = chrome_button(
					ui,
					actions,
					id,
					&["tn-review-return"],
					"",
					"Вернуться к основному промпту (Esc)",
					Action::Close,
				);
				if !draft.trim().is_empty() {
					let dot = ui.create(Tag::Span);
					ui.add_class(dot, "tn-review-draft-dot");
					ui.set_attr(dot, "aria-hidden", "true");
					ui.append(ret, dot);
				}
				let ret_label = ui.create(Tag::Span);
				ui.set_text(ret_label, if phone { "Готово" } else { "← Промпт" });
				ui.append(ret, ret_label);
				if !phone {
					let kbd = ui.create(Tag::Span);
					ui.add_class(kbd, "tn-review-kbd");
					ui.set_text(kbd, "Esc");
					ui.append(ret, kbd);
				}

				// Borderless single-slot reply textarea.
				let field = ui.create(Tag::Textarea);
				ui.add_class(field, "tn-review-input");
				let placeholder = if phone {
					format!("Ответ к #{ord}…")
				} else {
					format!("Ответ к #{ord}…  (Enter — к промпту, Shift+Enter — перенос)")
				};
				ui.set_attr(field, "placeholder", placeholder);
				ui.set_attr(field, "aria-label", format!("Ответ к фрагменту #{ord}"));
				ui.set_input_value(field, item.comment.as_deref().unwrap_or_default());
				// Stop PointerDown WITHOUT keep_focus so clicking/dragging
				// inside `.tn-review-input` places the caret natively instead
				// of bubbling to `.tv-dock` (`Grid::on_surface`) and stealing
				// focus back to `.tv-input`.
				ui.on_event(field, EventKind::PointerDown, |_, ev| ev.stop());
				ui.on_event(field, EventKind::Input, move |doc, ev| {
					let value = doc.input_value(ev.target).to_owned();
					super::defer_tracked(doc, move |app| {
						if let Some(item) = app
							.session
							.pane_mut(id)
							.and_then(|p| p.feedback.as_mut())
							.and_then(|r| r.items.iter_mut().find(|i| i.id == n))
						{
							item.comment = Some(value);
						}
					});
				});
				ui.on_event(field, EventKind::KeyDown, move |doc, ev| {
					// Never hijack keys during active IME composition.
					if doc.node(ev.target).input().preedit().is_some() {
						return;
					}
					let Some(press) = ev.key_press() else {
						return;
					};
					let m = press.mods;
					let is_phone = doc.has_class(doc.root(), "tn-phone");
					// Ctrl/Cmd+Enter commits live reply and submits the entire
					// bundle immediately with `ctrl=false` (never FollowUp).
					if press.key == Key::Enter
						&& (m.primary || m.secondary)
						&& !m.alt
						&& !m.shift
					{
						ev.prevent();
						ev.stop();
						let value = doc.input_value(ev.target).to_owned();
						defer(doc, move |app| {
							if let Some(item) = app
								.session
								.pane_mut(id)
								.and_then(|p| p.feedback.as_mut())
								.and_then(|r| r.items.iter_mut().find(|i| i.id == n))
							{
								item.comment = Some(value);
							}
							let _ = submit(app, id, false);
						});
						return;
					}
					// Alt+Enter or Ctrl+J inserts a newline explicitly
					// (Cyrillic-layout safe via `latin_key()`).
					let is_alt_enter = press.key == Key::Enter
						&& m.alt
						&& !m.primary
						&& !m.secondary
						&& !m.shift;
					let is_ctrl_j = matches!(press.latin_key(), Key::Char('j' | 'J'))
						&& (m.primary || m.secondary)
						&& !m.alt
						&& !m.shift;
					if is_alt_enter || is_ctrl_j {
						ev.prevent();
						ev.stop();
						doc.insert_input_text(ev.target, "\n");
						return;
					}
					// Desktop bare Enter commits reply and returns to Main
					// without prematurely submitting the prompt. Phone lets
					// bare Enter insert a newline natively.
					if press.key == Key::Enter && m == Modifiers::default() && !is_phone {
						ev.prevent();
						ev.stop();
						let value = doc.input_value(ev.target).to_owned();
						defer(doc, move |app| {
							if let Some(item) = app
								.session
								.pane_mut(id)
								.and_then(|p| p.feedback.as_mut())
								.and_then(|r| r.items.iter_mut().find(|i| i.id == n))
							{
								item.comment = Some(value);
							}
							action(app, id, Action::Close);
						});
						return;
					}
					// Bare Escape saves draft and returns to Main.
					if press.key == Key::Escape && m == Modifiers::default() {
						ev.prevent();
						ev.stop();
						let value = doc.input_value(ev.target).to_owned();
						defer(doc, move |app| {
							if let Some(item) = app
								.session
								.pane_mut(id)
								.and_then(|p| p.feedback.as_mut())
								.and_then(|r| r.items.iter_mut().find(|i| i.id == n))
							{
								item.comment = Some(value);
							}
							action(app, id, Action::Close);
						});
					}
				});
				ui.append(slot, field);
				if focused {
					ui.focus(field);
				}
				input_node = Some(field);
			} else {
				ui.add_class(slot, "sf-hidden");
			}
		},
		Mode::Peek(n) => {
			if let Some(item) = r.items.iter().find(|i| i.id == n) {
				let header = ui.create(Tag::Div);
				ui.add_class(header, "tn-review-header");
				ui.add_class(header, "tn-review-peek");
				stop_keep_focus(ui, header);
				ui.append(slot, header);

				let badge = ui.create(Tag::Span);
				ui.add_class(badge, "tn-review-badge");
				ui.add_class(badge, "agree");
				ui.set_text(badge, "👍");
				ui.append(header, badge);

				let quote = ui.create(Tag::Div);
				ui.add_class(quote, "tn-review-quote-text");
				ui.set_text(quote, &item.source.text);
				ui.append(header, quote);

				let actions = ui.create(Tag::Div);
				ui.add_class(actions, "tn-review-header-actions");
				stop_keep_focus(ui, actions);
				ui.append(header, actions);

				chrome_button(
					ui,
					actions,
					id,
					&["tn-review-act"],
					"Ответить",
					"Добавить комментарий к фрагменту",
					Action::ConvertToReply(n),
				);
				chrome_button(
					ui,
					actions,
					id,
					&["tn-review-act", "danger"],
					"Убрать",
					"Снять согласие",
					Action::Remove(n),
				);
				chrome_button(
					ui,
					actions,
					id,
					&["tn-review-return"],
					if phone { "Готово" } else { "Esc" },
					"Закрыть просмотр",
					Action::Close,
				);
			} else {
				ui.add_class(slot, "sf-hidden");
			}
		},
		Mode::Preview => {
			let plan = compose_submission(&draft, r);
			let wrap = ui.create(Tag::Div);
			ui.add_class(wrap, "tn-review-preview");
			stop_keep_focus(ui, wrap);
			ui.append(slot, wrap);

			let head = ui.create(Tag::Div);
			ui.add_class(head, "tn-review-preview-head");
			stop_keep_focus(ui, head);
			ui.append(wrap, head);

			let title = ui.create(Tag::Span);
			ui.set_text(title, "Предпросмотр");
			ui.append(head, title);

			let note_el = ui.create(Tag::Span);
			ui.add_class(note_el, "tn-review-preview-note");
			ui.toggle_class(note_el, "sf-hidden", !plan.bypass_local);
			ui.set_text(note_el, "Локальная команда: цитаты сохранятся");
			ui.append(head, note_el);

			let actions = ui.create(Tag::Div);
			ui.add_class(actions, "tn-review-header-actions");
			stop_keep_focus(ui, actions);
			ui.append(head, actions);

			chrome_button(
				ui,
				actions,
				id,
				&["tn-review-act", "danger"],
				"Очистить все",
				"Удалить все отмеченные фрагменты",
				Action::ClearAll,
			);
			chrome_button(
				ui,
				actions,
				id,
				&["tn-review-return"],
				if phone { "Закрыть" } else { "Закрыть · Esc" },
				"Закрыть предпросмотр",
				Action::Close,
			);

			let body = ui.create(Tag::Div);
			ui.add_class(body, "tn-review-preview-body");
			ui.set_text(body, &plan.preview);
			ui.append(wrap, body);

			preview_body = Some(body);
			preview_note = Some(note_el);
			preview_text = Some(plan.preview);
		},
	}

	r.mounted = Some(Mounted {
		row,
		col,
		chips,
		slot,
		input: input_node,
		preview_btn: Some(preview_btn),
		preview_body,
		preview_note,
		preview_text,
	});
	r.dirty = false;
}

/// Post-layout follow hook: scrolls newly activated chips into view and
/// updates `.more-start` / `.more-end` smoothstep fade classes on each mounted
/// chip strip.
pub(super) fn follow(app: &mut Tern) {
	let pane_ids: Vec<u64> = app
		.session
		.panes
		.iter()
		.filter(|p| p.feedback.is_some())
		.map(|p| p.id)
		.collect();
	for id in pane_ids {
		let Some(r) = app.session.pane_mut(id).and_then(|p| p.feedback.as_mut()) else {
			continue;
		};
		let Some(m) = r.mounted.as_ref() else {
			continue;
		};
		let (row, chips) = (m.row, m.chips);
		if let Some(reveal_id) = r.reveal.take()
			&& app.ui.contains(chips)
			&& let Some(chip) = first(&app.ui, chips, &format!("[data-review-id='{reveal_id}']"))
		{
			app.ui.scroll_into_view(chip, ScrollBlock::Nearest);
		}
		update_scroll_fades(&mut app.ui, row);
	}
}

pub(super) fn pending(app: &Tern, id: u64) -> bool {
	let Some(pane) = app.session.pane(id) else {
		return false;
	};
	let Some(r) = &pane.feedback else {
		return false;
	};
	let Some(term) = pane.term.as_ref() else {
		return false;
	};
	!r.items.is_empty()
		&& term
			.screen()
			.surfaces()
			.live()
			.is_some_and(|s| s.key() == r.key)
		&& app
			.stage
			.surfaces(id)
			.and_then(|v| v.live(term))
			.is_some_and(|v| v.wants_phone_newline(&app.ui))
}

pub(super) fn submit(app: &mut Tern, id: u64, ctrl: bool) -> bool {
	submit_with(app, id, if ctrl { SubmitKey::CtrlEnter } else { SubmitKey::Enter })
}

pub(super) fn submit_with(app: &mut Tern, id: u64, key: SubmitKey) -> bool {
	if app.session.focus_id() != Some(id) || !pending(app, id) {
		return false;
	}
	// Commit any in-progress IME composition and sync the live `.tn-review-input`
	// value BEFORE reading/clearing so the last keystroke is never lost.
	if let Some(r) = app.session.pane_mut(id).and_then(|p| p.feedback.as_mut()) {
		r.sync_live_input(&mut app.ui, true);
	}
	// Flush pending native typeahead before reading `view.draft()` so `edit.len`
	// stays in sync with the program's composer.
	composer::send_kept(app, id);

	let Some(pane) = app.session.pane_mut(id) else {
		return false;
	};
	if pane.unsendable() || pane.handing_over() {
		return false;
	}
	let (Some(r), Some(term)) = (pane.feedback.as_mut(), pane.term.as_mut()) else {
		return false;
	};
	let Some(views) = app.stage.surfaces_only_mut(id) else {
		return false;
	};
	if views.unsent() {
		return false;
	}
	let Some(view) = views.live_mut(term) else {
		return false;
	};
	let Some(surface) = term.screen().surfaces().live() else {
		return false;
	};
	let Some(draft) = view.draft(&app.ui, surface) else {
		return false;
	};
	if surface.doc().focus() != Some(draft.node.as_str()) {
		return false;
	}

	let plan = compose_submission(&draft.text, r);
	if plan.bypass_local {
		// Local utility slash command (`/model`, `/help`, `/sessions`, etc.):
		// pass through WITHOUT attaching feedback or clearing `r.items`.
		if r.mode != Mode::Main {
			r.mode = Mode::Main;
			r.expanded_quote = false;
			r.dirty = true;
		}
		if let Some(handle) = app.stage.grid_handle(id) {
			handle.focus(&mut app.ui);
		}
		composer::send_review_key(app, id, key);
		return true;
	}

	// Pure insert (`from == to`) preserves OMP rich media/paste atoms.
	let draft_len16 = draft.text.encode_utf16().count();
	let inserted_len16 = plan.inserted.encode_utf16().count();
	let event = serde_json::json!({
		"ev": "edit",
		"sf": surface.id(),
		"id": draft.node,
		"from": plan.insert_at_utf16,
		"to": plan.insert_at_utf16,
		"text": plan.inserted,
		"len": draft_len16,
		"cursor": draft_len16 + inserted_len16
	});
	let anchors = pane.reply_anchors.get_or_insert_with(Default::default);
	anchors.sent(r.key, plan.preview, r.items.drain(..));
	term.respond(|s| s.surface_event(&event));
	r.mode = Mode::Main;
	r.expanded_quote = false;
	r.dirty = true;
	pane.notes.remove(OWNER, None);

	if let Some(handle) = app.stage.grid_handle(id) {
		handle.focus(&mut app.ui);
	}
	composer::send_review_key(app, id, key);
	true
}

#[cfg(test)]
mod tests {
	use stencil_term::surface::part;
	use stencil_ui::{InputEvent, Key, Modifiers, Pointer, PointerButton, ScrollPhase};

	use super::*;
	use crate::{session::Session, settings::Settings};

	fn chat_with_draft(draft: &str, with_bar: bool) -> (Tern, u64, Source) {
		let settings = Settings { shell: "/bin/sh".into(), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, std::env::temp_dir(), true));
		app.session.set_wake(stencil_thread::Wake::Noop);
		app.ui.set_viewport(560., 780., 1.);
		let id = app.session.focus_id().unwrap();
		let screen = app
			.session
			.pane_mut(id)
			.unwrap()
			.term
			.as_mut()
			.unwrap()
			.screen_mut();
		screen.feed(
			b"\x1b_tsp;q;{\"q\":\"hello\",\"v\":[1],\"app\":\"omp\",\"features\":[\"edit\",\"send\"]}\x1b\\",
		);
		screen.feed(b"\x1b_tsp;o;{\"id\":\"review\",\"mode\":\"inline\",\"chat\":true}\x1b\\");
		let mut col_children = vec![
			serde_json::json!({"id":"chips","k":"row","p":{"composerPart":"attachments","role":"omp.composer.chips","hidden":true,"wrap":true}}),
			serde_json::json!({"id":"line","k":"row","p":{"composerPart":"fold-row","role":"omp.composer.line"},"c":[
				{"id":"ed","k":"editor","p":{"text":draft,"cursor":draft.encode_utf16().count(),"sendable":true}}
			]}),
		];
		if with_bar {
			col_children.push(serde_json::json!({
				"id":"bar","k":"row","p":{"role":"omp.composer.bar"},"c":[
					{"id":"send","k":"kbd","p":{"role":"omp.composer.send","keys":["enter"]}}
				]
			}));
		}
		let frame = serde_json::json!({"sf":"review","s":1,"ops":[
			["add","main","review",null,{"id":"main","k":"col","c":[
				{"id":"a","k":"text","p":{"chatPart":"reply","text":"Use SQLite. Other text."}},
				{"id":"list","k":"md","p":{"chatPart":"reply","text":"1. Вырезать стену из `100` строк\n2. Проверить **главный** модуль\n3. Устраивает ли тебя [дизайн](https://example.com)?"}}
			]}],
			["add","dock","review",null,{"id":"dock","k":"col","c":[
				{"id":"col","k":"col","p":{"composerPart":"composer","role":"omp.editor"},"c":col_children}
			]}],["focus","ed"]
		]});
		screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
		let surface = screen.surfaces().live().unwrap();
		assert!(part::in_prompt_composer(surface.doc(), surface.doc().get("ed").unwrap()));
		let source = Source {
			key:     surface.key(),
			surface: "review".into(),
			text:    "Use SQLite.".into(),
			ranges:  vec![TextRange { node: "a".into(), from: 0, to: 11, ..Default::default() }],
		};
		draw(&mut app);
		(app, id, source)
	}

	fn chat() -> (Tern, u64, Source) {
		chat_with_draft("Draft", true)
	}

	fn draw(app: &mut Tern) {
		app.render();
		for _ in 0..4 {
			let t = app.ui.now + 50.;
			stencil_window::Doc::tick(app, t);
			stencil_window::update(app, t);
		}
		app.stage.reclaim_terms(&mut app.session);
	}

	fn click_at(app: &mut Tern, x: f32, y: f32, clicks: u32) {
		let (button, pointer, mods) = (PointerButton::Primary, Pointer::MOUSE, Modifiers::default());
		for event in [
			InputEvent::PointerMove { x, y, pointer, mods },
			InputEvent::PointerDown { x, y, button, clicks, pointer, mods },
			InputEvent::PointerUp { x, y, button, pointer, mods },
		] {
			app.ui.handle_input(event);
			app.drain_deferred();
			app.ui.dispatch_pending();
		}
		draw(app);
	}

	fn echo_prompt(app: &mut Tern, id: u64, prompt: &str, filler: &str) {
		let frame = serde_json::json!({"sf":"review","s":2,"ops":[
			["add","other","main",null,{"id":"other","k":"col","p":{"role":"omp.assistant"},"c":[
				{"id":"long","k":"md","p":{"text":filler}}
			]}],
			["add","user","main",null,{"id":"user","k":"card","p":{"role":"omp.user"},"c":[
				{"id":"body","k":"md","p":{"text":prompt}}
			]}]
		]});
		app.session
			.pane_mut(id)
			.unwrap()
			.term
			.as_mut()
			.unwrap()
			.screen_mut()
			.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
		draw(app);
	}

	#[test]
	fn sent_quote_jumps_to_exact_selection_and_back_across_a_long_reply() {
		let (mut app, id, source) = chat();
		add(&mut app, id, source, false);
		draw(&mut app);
		let prompt =
			compose_submission("Draft", app.session.pane(id).unwrap().feedback.as_ref().unwrap())
				.preview;
		assert!(submit(&mut app, id, false));
		echo_prompt(&mut app, id, &prompt, &"Use SQLite.\n\n".repeat(90));
		let badge = |app: &mut Tern, label: &str| {
			let el = app
				.ui
				.query_all(".sf-note-badge")
				.unwrap()
				.into_iter()
				.find(|&el| {
					app.ui
						.attr(el, "aria-label")
						.and_then(|v| v.text())
						.is_some_and(|s| s.starts_with(label))
				})
				.unwrap_or_else(|| panic!("missing {label}"));
			let pt = app.ui.rect_now(el).raw().center();
			assert!((0.0..780.0).contains(&pt.y), "{label} at {pt:?}");
			let hit = app.ui.hit_test(pt.x, pt.y);
			assert_eq!(
				hit.and_then(|n| app.ui.closest(n, ".sf-note-badge")),
				Some(el),
				"{label} at {pt:?}, hit {:?}",
				hit.map(|n| app
					.ui
					.inclusive_ancestors(n)
					.map(|el| &app.ui.node(el).classes)
					.collect::<Vec<_>>())
			);
			pt
		};
		let pt = badge(&mut app, "↩");
		click_at(&mut app, pt.x, pt.y, 1);
		let pane = app.session.pane(id).unwrap();
		assert_eq!(
			pane
				.notes
				.list
				.iter()
				.find(|n| n.id == "back")
				.expect("click delivered")
				.ranges[0]
				.node,
			"a"
		);
		let back = badge(&mut app, "К ответу");
		click_at(&mut app, back.x, back.y, 1);
		badge(&mut app, "↩");
		assert!(
			!app
				.session
				.pane(id)
				.unwrap()
				.notes
				.list
				.iter()
				.any(|n| n.id == "back")
		);
	}

	#[test]
	fn restored_quotes_link_only_unique_earlier_replies() {
		let (mut app, id, _) = chat();
		echo_prompt(
			&mut app,
			id,
			"К фрагменту:\n> Use SQLite.\n\nДа\n\nЦитата:\n> Проверить **главный** модуль\n\nК \
			 фрагменту:\n> missing\n\n> Other text.",
			"Use SQLite.",
		);
		let notes = &app.session.pane(id).unwrap().notes.list;
		assert_eq!(notes.len(), 1);
		let range = &notes[0].ranges[0];
		assert_eq!(range.node, "body");
		assert_eq!(range.to - range.from, "> Проверить **главный** модуль".len());
	}

	fn send_key(app: &mut Tern, key: Key, mods: Modifiers) {
		app.ui.handle_input(InputEvent::KeyDown {
			key,
			mods,
			repeat: false,
			physical: stencil_ui::Physical::default(),
		});
		app.drain_deferred();
		app.ui.dispatch_pending();
		draw(app);
	}

	#[test]
	fn feedback_selection_menu_marks_a_single_word() {
		let (mut app, id, _) = chat();
		let reply = app.ui.query_all("[data-id='a']").unwrap()[0];
		let rect = app.ui.rect_now(reply).raw();
		click_at(&mut app, rect.x + 9., rect.center().y, 2);
		let selected = super::super::read::selection(&app, id);
		assert_eq!(selected.as_deref(), Some("Use"));
		let agree = app
			.ui
			.query_all(".mi")
			.unwrap()
			.into_iter()
			.find(|&el| app.ui.text_content(el).contains("Согласен"))
			.expect("selection action");
		let at = app.ui.rect_now(agree).raw().center();
		click_at(&mut app, at.x, at.y, 1);
		let notes = &app.session.pane(id).unwrap().notes.list;
		assert_eq!(notes.len(), 1);
		let range = &notes[0].ranges[0];
		assert_eq!((range.node.as_str(), range.from, range.to), ("a", 0, 3));
		assert!(!app.ui.query_all(".sf-note-badge").unwrap().is_empty());
		assert!(pending(&app, id));
	}

	#[test]
	fn single_input_invariant_and_pointer_focus_retention() {
		let (mut app, id, source) = chat();
		add(&mut app, id, source, false);
		draw(&mut app);

		let col = app.ui.query_all("[data-role='omp.editor']").unwrap()[0];
		assert!(app.ui.has_class(col, "tn-review-editing"));

		// Main prompt row must be hidden during Mode::Reply (strictly ONE input).
		let line = app.ui.query_all("[data-role='omp.composer.line']").unwrap()[0];
		assert_eq!(app.ui.rect_now(line).raw().h, 0.0, "omp.composer.line hidden in Mode::Reply");

		let field = app.ui.query_all(".tn-review-input").unwrap()[0];
		assert_eq!(app.ui.focused(), Some(field), "reply input owns DOM focus");

		// Clicking inside `.tn-review-input` must NOT bubble to `.tv-dock` and
		// steal focus back to `.tv-input`.
		let field_pt = app.ui.rect_now(field).raw().center();
		click_at(&mut app, field_pt.x, field_pt.y, 1);
		assert_eq!(app.ui.focused(), Some(field), "click inside reply input keeps focus");

		// Clicking on `.tn-review-header` background must ALSO keep focus on
		// `.tn-review-input` (never focus hidden `.tv-input`).
		let header = app.ui.query_all(".tn-review-header").unwrap()[0];
		let header_rect = app.ui.rect_now(header).raw();
		click_at(&mut app, header_rect.x + 2.0, header_rect.y + 2.0, 1);
		assert_eq!(app.ui.focused(), Some(field), "click on header never focuses hidden .tv-input");

		// Typing into `.tn-review-input` must leave the main prompt untouched.
		app.ui
			.handle_input(InputEvent::Text("Только локально".into()));
		app.ui.dispatch_pending();
		app.drain_deferred();
		let surface = app
			.session
			.pane(id)
			.unwrap()
			.term
			.as_ref()
			.unwrap()
			.screen()
			.surfaces()
			.live()
			.unwrap();
		assert_eq!(surface.doc().get("ed").unwrap().props()["text"], "Draft");
	}

	#[test]
	fn real_horizontal_scroll_wheel_redirect_and_unmasked_preview_button() {
		let (mut app, id, mut source) = chat();
		let screen = app
			.session
			.pane_mut(id)
			.unwrap()
			.term
			.as_mut()
			.unwrap()
			.screen_mut();
		let media = serde_json::json!({"sf":"review","s":2,"ops":[
			["set","chips",{"hidden":false}],
			["add","image","chips",null,{"id":"image","k":"card","p":{"kind":"image","role":"omp.composer.chip","title":"#1"}}]
		]});
		screen.feed(format!("\x1b_tsp;f;{media}\x1b\\").as_bytes());
		for n in 1..=7 {
			source.ranges[0].from = n;
			source.text = format!("Длинное предложение номер {n}");
			add(&mut app, id, source.clone(), true);
		}
		draw(&mut app);

		let row = app.ui.query_all(".tn-review-row").unwrap()[0];
		assert!(
			app.ui.user_scrollable(row)[0],
			"chip strip must be genuinely horizontally scrollable (not overflow: hidden)"
		);
		assert!(app.ui.scroll_size(row).w > app.ui.rect_now(row).raw().w);
		assert!(app.ui.has_class(row, "more-end"), "overflowing right edge sets .more-end");

		// Duplicate `↵` chip button must not exist.
		assert!(
			app.ui
				.query_all(".tn-review-chips button")
				.unwrap()
				.into_iter()
				.all(|b| app.ui.text_content(b).trim() != "↵"),
			"duplicate ↵ chip removed"
		);

		// Pinned `👁` Preview toggle must be mounted OUTSIDE the masked `row`.
		let preview_btn = app.ui.query_all(".tn-review-preview-btn").unwrap()[0];
		assert!(
			!app.ui.ancestors(preview_btn).any(|a| a == row),
			"pinned 👁 button must not live inside masked scroll track"
		);
		let btn_rect_before = app.ui.rect_now(preview_btn).raw();
		assert!(btn_rect_before.w > 0.0 && btn_rect_before.h > 0.0);

		// Dispatch a vertical mouse wheel over `row`; sideways handler must
		// scroll horizontally (`scroll.x > 0`).
		let row_center = app.ui.rect_now(row).raw().center();
		app.ui.handle_input(InputEvent::Wheel {
			x:        row_center.x,
			y:        row_center.y,
			dx:       0.0,
			dy:       120.0,
			precise:  false,
			phase:    ScrollPhase::None,
			momentum: ScrollPhase::None,
			mods:     Modifiers::default(),
		});
		app.ui.dispatch_pending();
		app.drain_deferred();
		draw(&mut app);

		assert!(
			app.ui.node(row).scroll.x > 0.0,
			"vertical wheel over chip strip must scroll horizontally, got {:?}",
			app.ui.node(row).scroll
		);
		assert!(app.ui.has_class(row, "more-start"), "scrolled strip sets .more-start");
		let btn_rect_after = app.ui.rect_now(preview_btn).raw();
		assert_eq!(btn_rect_before, btn_rect_after, "pinned 👁 stays stationary while strip scrolls");
	}

	#[test]
	fn one_click_delete_zero_shift_desktop_and_touch_parity_phone() {
		let (mut app, id, mut source) = chat();
		source.text = "First item".into();
		add(&mut app, id, source.clone(), true);
		source.ranges[0].from = 4;
		source.text = "Second item".into();
		add(&mut app, id, source.clone(), true);
		draw(&mut app);

		let chips = app.ui.query_all(".tn-review-chip").unwrap();
		assert_eq!(chips.len(), 2);
		let chip1_rect = app.ui.rect_now(chips[0]).raw();
		let chip2_before = app.ui.rect_now(chips[1]).raw();

		// Hover chip #1 on desktop: sibling chip #2 must shift by 0px.
		app.ui.handle_input(InputEvent::PointerMove {
			x:       chip1_rect.center().x,
			y:       chip1_rect.center().y,
			pointer: Pointer::MOUSE,
			mods:    Modifiers::default(),
		});
		draw(&mut app);
		let chip2_after = app.ui.rect_now(chips[1]).raw();
		assert!(
			(chip2_after.x - chip2_before.x).abs() < 0.01,
			"desktop hover × caused sibling shift: before={chip2_before:?} after={chip2_after:?}"
		);

		// 1-click delete on chip #1 removes chip + transcript note without
		// touching the main draft.
		let del_btn = first(&app.ui, chips[0], ".tn-review-chip-x").unwrap();
		let del_pt = app.ui.rect_now(del_btn).raw().center();
		click_at(&mut app, del_pt.x, del_pt.y, 1);
		assert_eq!(app.session.pane(id).unwrap().feedback.as_ref().unwrap().items.len(), 1);
		assert_eq!(app.session.pane(id).unwrap().notes.list.len(), 1);

		// Phone shell (`html.tn-phone`): `×` is always visible in-flow >= 32px
		// without hover, and 1-tap removes chip + transcript note cleanly.
		app.ui.set_viewport(390., 844., 1.);
		let _ = crate::view::phone::Script::Phone(None).run(&mut app);
		crate::view::softkeys::resume(&mut app, true);
		draw(&mut app);
		assert!(app.ui.has_class(app.ui.root(), "tn-phone"));
		let phone_x = app.ui.query_all(".tn-review-chip-x").unwrap()[0];
		let phone_x_rect = app.ui.rect_now(phone_x).raw();
		assert!(
			phone_x_rect.w >= 32.0 && phone_x_rect.h >= 32.0,
			"phone × hit target must be >=32px, got {phone_x_rect:?}"
		);
		click_at(&mut app, phone_x_rect.center().x, phone_x_rect.center().y, 1);
		assert!(!pending(&app, id));
		assert!(app.session.pane(id).unwrap().notes.list.is_empty());
	}

	#[test]
	fn slash_command_serialization_local_bypass_and_wysiwyg_preview() {
		let (mut app, id, source) = chat_with_draft("/swarm Проанализируй ещё раз", true);
		add(&mut app, id, source.clone(), false);
		draw(&mut app);
		let _field = app.ui.query_all(".tn-review-input").unwrap()[0];
		app.ui
			.handle_input(InputEvent::Text("Учти память".into()));
		app.ui.dispatch_pending();
		app.drain_deferred();
		action(&mut app, id, Action::Select(Mode::Preview));
		draw(&mut app);

		let r = app.session.pane(id).unwrap().feedback.as_ref().unwrap();
		let plan = compose_submission("/swarm Проанализируй ещё раз", r);
		assert!(!plan.bypass_local);
		assert!(plan.preview.starts_with("/swarm Проанализируй ещё раз\n\n"));
		assert!(plan.preview.contains("> Use SQLite.\n\nУчти память"));
		assert_eq!(plan.insert_at_utf16, "/swarm Проанализируй ещё раз".encode_utf16().count());

		// Preview DOM must match `compose_submission().preview` byte-for-byte.
		let preview_body = app.ui.query_all(".tn-review-preview-body").unwrap()[0];
		assert_eq!(app.ui.text_content(preview_body), plan.preview);

		// Bare `/swarm` uses `" \n\n"` separator for OMP + tern-acpchat parity.
		let bare = compose_submission("/swarm", r);
		assert!(bare.preview.starts_with("/swarm \n\n"));
		assert_eq!(bare.preview.find(' '), Some(6), "OMP indexOf(\" \") finds command boundary");
		assert_eq!(bare.preview.split_once(char::is_whitespace).map(|(c, _)| c), Some("/swarm"));

		// Paths and comments are NOT slash commands (feedback prepended at 0).
		for non_cmd in ["/home/q/file.rs", "// note", "/ spaced"] {
			let p = compose_submission(non_cmd, r);
			assert!(!p.bypass_local, "{non_cmd} is not local");
			assert_eq!(p.insert_at_utf16, 0, "{non_cmd} must prepend feedback");
			assert!(p.preview.ends_with(non_cmd));
		}

		// Local utility slash commands bypass feedback and preserve `r.items`.
		for local in ["/model", "/help", "/HELP", "/sessions"] {
			let p = compose_submission(local, r);
			assert!(p.bypass_local, "{local} must bypass feedback");
			assert!(p.inserted.is_empty());
			assert_eq!(p.preview, local);
		}

		// End-to-end local `/model` submit leaves `r.items` and `pane.notes` intact.
		let (mut local_app, local_id, local_src) = chat_with_draft("/model", true);
		add(&mut local_app, local_id, local_src, true);
		draw(&mut local_app);
		assert!(submit(&mut local_app, local_id, false));
		draw(&mut local_app);
		assert!(pending(&local_app, local_id), "local /model must preserve pending review items");
		assert_eq!(local_app.session.pane(local_id).unwrap().notes.list.len(), 1);
	}

	#[test]
	fn clean_typography_markdown_stripping_and_sequential_reply_ordinals() {
		assert_eq!(clean_quote_source(". Вырезать стену из 100 строк"), "Вырезать стену из 100 строк");
		assert_eq!(clean_quote_source(".env file"), ".env file");
		assert_eq!(chip_snippet("3. Устраивает ли тебя **такой** план?"), "Устраивает ли тебя так…");
		assert_eq!(chip_snippet(". Вырезать стену из `100` строк"), "Вырезать стену из 100…");
		assert_eq!(chip_snippet("## [Design Doc](https://example.com) — _ok_"), "Design Doc — ok");
		assert_eq!(chip_snippet("Use `foo_bar` now"), "Use foo_bar now");

		// Two agreements + two replies -> replies numbered ↩ 1, ↩ 2 (not ↩ 3, ↩ 4).
		let (mut app, id, mut source) = chat();
		for n in 0..2 {
			source.ranges[0].from = n;
			source.text = format!("Agree {n}");
			add(&mut app, id, source.clone(), true);
		}
		source.ranges[0].from = 2;
		source.text = "3. Первый вопрос".into();
		add(&mut app, id, source.clone(), false);
		let first_reply_id = app.session.pane(id).unwrap().feedback.as_ref().unwrap().items.last().unwrap().id;
		source.ranges[0].from = 3;
		source.text = "4. Второй вопрос".into();
		add(&mut app, id, source.clone(), false);
		draw(&mut app);

		let badges: Vec<String> = app
			.session
			.pane(id)
			.unwrap()
			.notes
			.list
			.iter()
			.filter_map(|n| n.badge.clone())
			.collect();
		assert_eq!(badges, ["👍", "👍", "↩ 1", "↩ 2"]);

		let chip_tags: Vec<String> = app
			.ui
			.query_all(".tn-review-tag")
			.unwrap()
			.into_iter()
			.map(|el| app.ui.text_content(el))
			.collect();
		assert_eq!(chip_tags, ["👍", "👍", "↩ 1", "↩ 2"]);
		let chip_snippets: Vec<String> = app
			.ui
			.query_all(".tn-review-snippet")
			.unwrap()
			.into_iter()
			.map(|el| app.ui.text_content(el))
			.collect();
		assert_eq!(chip_snippets[2], "Первый вопрос", "no doubled '↩ 1 3.'");

		// Removing reply #1 renumbers remaining reply cleanly to ↩ 1.
		action(&mut app, id, Action::Remove(first_reply_id));
		draw(&mut app);
		let badges_after: Vec<String> = app
			.session
			.pane(id)
			.unwrap()
			.notes
			.list
			.iter()
			.filter_map(|n| n.badge.clone())
			.collect();
		assert_eq!(badges_after, ["👍", "👍", "↩ 1"]);
	}

	#[test]
	fn lifecycle_enter_ctrl_enter_escape_ime_surface_reset_and_note_cleanup() {
		let (mut app, id, source) = chat();
		add(&mut app, id, source.clone(), false);
		draw(&mut app);

		let field = app.ui.query_all(".tn-review-input").unwrap()[0];
		assert_eq!(app.ui.focused(), Some(field));
		app.ui
			.handle_input(InputEvent::Text("Ответ по делу".into()));
		app.ui.dispatch_pending();
		app.drain_deferred();

		// Desktop bare Enter commits reply & returns to Main without submitting!
		send_key(&mut app, Key::Enter, Modifiers::default());
		assert!(pending(&app, id), "desktop bare Enter in Reply must NOT submit");
		assert_eq!(app.session.pane(id).unwrap().feedback.as_ref().unwrap().mode, Mode::Main);
		let grid_input = app.stage.grid(&app.ui, id).unwrap().input();
		assert_eq!(app.ui.focused(), Some(grid_input), "focus restored to grid");
		assert!(
			app.session
				.pane(id)
				.unwrap()
				.feedback
				.as_ref()
				.unwrap()
				.feedback_body()
				.contains("Ответ по делу")
		);

		// Re-open Reply and verify IME preedit guards Escape.
		let item_id = app.session.pane(id).unwrap().feedback.as_ref().unwrap().items[0].id;
		action(&mut app, id, Action::Select(Mode::Reply(item_id)));
		draw(&mut app);
		let _field = app.ui.query_all(".tn-review-input").unwrap()[0];
		app.ui.handle_input(InputEvent::Preedit {
			text:   "한".into(),
			cursor: Some((0, 3)),
		});
		assert!(!has_open_overlay(&app), "IME preedit suppresses Escape capture");
		assert!(!handle_escape(&mut app), "handle_escape ignores Escape while preedit is active");
		assert_eq!(
			app.session.pane(id).unwrap().feedback.as_ref().unwrap().mode,
			Mode::Reply(item_id)
		);
		// Clear preedit -> Escape exits Reply -> Main without deleting chips.
		app.ui
			.handle_input(InputEvent::Preedit { text: String::new(), cursor: None });
		assert!(handle_escape(&mut app));
		draw(&mut app);
		assert_eq!(app.session.pane(id).unwrap().feedback.as_ref().unwrap().mode, Mode::Main);
		assert!(pending(&app, id), "Escape never deletes collected chips");

		// Ctrl+Enter in Reply commits & submits with ctrl=false and cleans OWNER notes.
		action(&mut app, id, Action::Select(Mode::Reply(item_id)));
		draw(&mut app);
		send_key(&mut app, Key::Enter, Modifiers { primary: true, ..Modifiers::default() });
		assert!(!pending(&app, id), "Ctrl+Enter in Reply submits bundle");
		assert!(
			app.session.pane(id).unwrap().notes.list.is_empty(),
			"post-submit OWNER notes must be cleaned up"
		);

		// Surface change (e.g. `/new`) resets cleanly without deadlocking selection/add.
		add(&mut app, id, source, true);
		draw(&mut app);
		assert!(pending(&app, id));
		let screen = app
			.session
			.pane_mut(id)
			.unwrap()
			.term
			.as_mut()
			.unwrap()
			.screen_mut();
		screen.feed(b"\x1b_tsp;c;{\"id\":\"review\"}\x1b\\");
		screen.feed(b"\x1b_tsp;o;{\"id\":\"review2\",\"mode\":\"inline\",\"chat\":true}\x1b\\");
		let frame2 = serde_json::json!({"sf":"review2","s":1,"ops":[
			["add","main","review2",null,{"id":"main","k":"col","c":[
				{"id":"b","k":"text","p":{"chatPart":"reply","text":"Fresh reply text"}}
			]}],
			["add","dock","review2",null,{"id":"dock","k":"col","c":[
				{"id":"col2","k":"col","p":{"composerPart":"composer","role":"omp.editor"},"c":[
					{"id":"chips2","k":"row","p":{"composerPart":"attachments","role":"omp.composer.chips","hidden":true}},
					{"id":"ed2","k":"editor","p":{"text":"","cursor":0,"sendable":true}}
				]}
			]}],["focus","ed2"]
		]});
		screen.feed(format!("\x1b_tsp;f;{frame2}\x1b\\").as_bytes());
		draw(&mut app);
		assert!(!pending(&app, id), "stale surface items cleared on new surface");
		assert!(app.session.pane(id).unwrap().notes.list.is_empty());
		let new_key = app
			.session
			.pane(id)
			.unwrap()
			.term
			.as_ref()
			.unwrap()
			.screen()
			.surfaces()
			.live()
			.unwrap()
			.key();
		add(
			&mut app,
			id,
			Source {
				key:     new_key,
				surface: "review2".into(),
				ranges:  vec![TextRange { node: "b".into(), from: 0, to: 5, ..Default::default() }],
				text:    "Fresh".into(),
			},
			true,
		);
		draw(&mut app);
		assert!(pending(&app, id), "adding on new surface succeeds (no /new deadlock)");
	}
}
