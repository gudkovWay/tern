//! Reply links live in the pane, never in the wire text sent to the agent.
use std::collections::{HashMap, VecDeque};

use stencil_term::{
	Document as Doc, Kind, Node, SurfaceId,
	surface::{
		EpochId,
		part::{self, Chat},
	},
};
use stencil_termview::{Align, Grid, Target};
use stencil_ui::Document;
use tern_surface::notes::{Look, Note, Of, TextRange};

use super::{Item, Source, Tern, composer};
use crate::{
	session::{Pane, PaneNotes},
	view::surface::Views,
};

pub(in crate::view) const OWNER: &str = "tern:reply-anchor";
const BACK: &str = "back";

struct Link {
	quote:  TextRange,
	source: Vec<TextRange>,
}

#[derive(Default)]
pub(crate) struct Anchors {
	key:     Option<SurfaceId>,
	main:    Option<EpochId>,
	pending: VecDeque<(String, Vec<Source>)>,
	prompts: HashMap<String, EpochId>,
	links:   HashMap<String, Link>,
	back:    Option<String>,
	seek:    Option<(String, u8)>,
}

impl Anchors {
	pub(super) fn sent(
		&mut self,
		key: SurfaceId,
		prompt: String,
		items: impl Iterator<Item = Item>,
	) {
		if self.key != Some(key) {
			*self = Self { key: Some(key), ..Self::default() };
		}
		let sources: Vec<_> = items
			.filter(|i| i.comment.is_some())
			.map(|i| i.source)
			.collect();
		if !sources.is_empty() {
			// An interrupted send may never be echoed.
			if self.pending.len() == 32 {
				self.pending.pop_front();
			}
			self.pending.push_back((prompt, sources));
		}
	}

	fn index(&mut self, doc: &Doc, main: &Node, surface: &str, notes: &mut PaneNotes) {
		let epoch = doc.node_epoch(main);
		if self.main == Some(epoch) {
			return;
		}
		self.main = Some(epoch);
		self
			.prompts
			.retain(|id, old| doc.get(id).is_some_and(|n| doc.subtree_epoch(n) == *old));
		self.links.retain(|id, link| {
			let keep = self.prompts.contains_key(&link.quote.node)
				&& link.source.iter().all(|r| doc.get(&r.node).is_some());
			if !keep {
				notes.remove(OWNER, Some(id));
			}
			keep
		});
		if self
			.back
			.as_ref()
			.is_some_and(|id| !self.links.contains_key(id))
		{
			self.back = None;
			notes.remove(OWNER, Some(BACK));
		}
		for (i, block) in doc.children(main).enumerate() {
			if part::chat(block) != Some(Chat::Prompt) {
				continue;
			}
			for body in std::iter::once(block).chain(doc.children(block)) {
				if body.kind() != Kind::Md || self.prompts.contains_key(body.id()) {
					continue;
				}
				self
					.prompts
					.insert(body.id().into(), doc.subtree_epoch(body));
				let text = body.text();
				let mut sent = self
					.pending
					.iter()
					.position(|(p, _)| p.trim() == text.trim())
					.and_then(|at| self.pending.remove(at))
					.map(|(_, s)| s)
					.unwrap_or_default();
				for (from, to, quote) in quotes(text) {
					let exact = sent
						.iter()
						.position(|s| composer::quote(&s.text).trim_end() == &text[from..to]);
					let source = if let Some(n) = exact {
						sent.remove(n).ranges
					} else if let Some(range) = unique_source(doc, main, i, &quote) {
						vec![range]
					} else {
						continue;
					};
					let id = format!("{}:{from}", body.id());
					let quote = TextRange { node: body.id().into(), from, to, of: Of::Source };
					notes.set(Note {
						owner: OWNER.into(),
						id: id.clone(),
						surface: Some(surface.into()),
						ranges: vec![quote.clone()],
						look: Look::Underline,
						muted: true,
						badge: Some("↩".into()),
						title: Some("К исходному фрагменту".into()),
						..Note::default()
					});
					self.links.insert(id, Link { quote, source });
				}
			}
		}
	}
}

// Only the two headers emitted by Review::feedback_body, never arbitrary
// Markdown quotes.
fn quotes(text: &str) -> impl Iterator<Item = (usize, usize, String)> + '_ {
	let mut lines = text.split_inclusive('\n').peekable();
	let mut at = 0;
	std::iter::from_fn(move || {
		while let Some(line) = lines.next() {
			at += line.len();
			if !matches!(line.trim_end(), "К фрагменту:" | "Цитата:") {
				continue;
			}
			let from = at;
			let mut quote = String::new();
			while let Some(line) = lines.next_if(|l| l.starts_with("> ") || l.trim_end() == ">") {
				at += line.len();
				quote.push_str(line.strip_prefix("> ").unwrap_or(&line[1..]));
			}
			if !quote.trim().is_empty() {
				quote.truncate(quote.trim_end().len());
				return Some((from, from + text[from..at].trim_end().len(), quote));
			}
		}
		None
	})
}

// Restored chats have no local selection. Never guess between repeated
// passages.
fn unique_source(doc: &Doc, main: &Node, before: usize, quote: &str) -> Option<TextRange> {
	let mut found = None;
	for reply in doc
		.children(main)
		.take(before)
		.filter(|n| part::chat(n) == Some(Chat::Reply))
	{
		for node in std::iter::once(reply).chain(doc.children(reply)) {
			if !matches!(node.kind(), Kind::Md | Kind::Text) {
				continue;
			}
			for (from, _) in node.text().match_indices(quote) {
				if found.is_some() {
					return None;
				}
				found = Some(TextRange {
					node: node.id().into(),
					from,
					to: from + quote.len(),
					of: if node.kind() == Kind::Md {
						Of::Source
					} else {
						Of::Drawn
					},
				});
			}
		}
	}
	found
}

pub(in crate::view) fn jump(app: &mut Tern, pane: u64, id: &str) {
	let Some(pane) = app.session.pane_mut(pane) else {
		return;
	};
	let Some(a) = pane.reply_anchors.as_mut() else {
		return;
	};
	let Some(surface) = pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().live())
	else {
		return;
	};
	if a.key != Some(surface.key()) {
		return;
	}
	let target = if id == BACK {
		let Some(back) = a.back.take() else { return };
		pane.notes.remove(OWNER, Some(BACK));
		back
	} else {
		let Some(link) = a.links.get(id) else { return };
		pane.notes.set(Note {
			owner: OWNER.into(),
			id: BACK.into(),
			surface: Some(surface.id().into()),
			ranges: link.source.clone(),
			badge: Some("К ответу".into()),
			title: Some("Вернуться к цитате".into()),
			..Note::default()
		});
		a.back = Some(id.into());
		BACK.into()
	};
	a.seek = Some((target, 0));
	app.ui.wake_at(app.ui.now);
}

pub(in crate::view) fn sync(pane: &mut Pane) {
	let live = pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().live())
		.filter(|s| s.chat());
	if pane
		.reply_anchors
		.as_ref()
		.is_some_and(|a| a.key != live.map(|s| s.key()))
	{
		pane.notes.remove(OWNER, None);
		pane.reply_anchors = None;
	}
	let Some(surface) = live else { return };
	let Some(main) = surface.doc().get("main") else {
		return;
	};
	let key = surface.key();
	let a = pane.reply_anchors.get_or_insert_with(Default::default);
	a.key = Some(key);
	a.index(surface.doc(), main, surface.id(), &mut pane.notes);
}

// Note clicks are delivered after fit. An idle agent need not write another
// frame, so service the jump on the pane clock, not on transcript updates.
pub(in crate::view) fn follow(
	ui: &mut Document,
	grid: &mut Grid,
	pane: &mut Pane,
	views: &mut Views,
) {
	let Some(a) = pane.reply_anchors.as_mut() else {
		return;
	};
	let Some((id, attempt)) = a.seek.take() else {
		return;
	};
	let Some(term) = pane.term.as_mut() else {
		return;
	};
	let Some(key) = a.key else { return };
	if term.screen().surfaces().live().map(|s| s.key()) != Some(key) {
		return;
	}
	views.sync_notes(ui, &pane.notes);
	let Some(link) = a.links.get(if id == BACK {
		a.back.as_deref().unwrap_or_default()
	} else {
		&id
	}) else {
		return;
	};
	let node = if id == BACK {
		&link.source[0].node
	} else {
		&link.quote.node
	};
	// First mount the estimated block, then refine to the measured line, even
	// for a long Markdown answer. Never keep pulling the reader back on scroll.
	let measured = views.live(term).and_then(|v| v.note_offset(OWNER, &id));
	if let Some((top, h)) = measured.or_else(|| views.offset(ui, term, key, node)) {
		grid.reveal(ui, term, Target::Block { key, top, h }, Align::Third);
	}
	if measured.is_none() && attempt < 4 {
		a.seek = Some((id, attempt + 1));
		ui.wake_at(ui.now);
	}
}
