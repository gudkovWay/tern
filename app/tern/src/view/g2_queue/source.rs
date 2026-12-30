//! Bind a wait to the live document, not to a screen coordinate or a pane
//! title.

use serde_json::Value;
use stencil_term::surface::{
	Document, EpochId, InstanceUid, Kind, Node,
	part::{self, Chat},
};

use super::Tern;
use crate::{
	agent_snapshot::{find_node, node_text, role},
	attention::{Answer, Prompt, PromptAction},
	session::{
		Pane,
		hosts::{self, HostState},
		shell_events::SessionHandle,
	},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Target {
	pub pane:   u64,
	connection: u64,
	instance:   u64,
	command:    u64,
	space:      u64,
	chat:       Option<SessionHandle>,
	document:   Option<InstanceUid>,
}

impl Target {
	pub fn of(app: &Tern, pane: &Pane) -> Option<Self> {
		let host = app.session.host(hosts::host_of(pane.id))?;
		if !matches!(host.link.state, HostState::Connected)
			|| pane.hibernated
			|| pane.waking
			|| pane.handing_over()
			|| pane.restart_id.is_some()
			|| !pane.alive()
		{
			return None;
		}
		Some(Self {
			pane:       pane.id,
			connection: host.link.incarnation,
			instance:   pane.instance,
			command:    pane.commands.generation,
			space:      app.session.pane_space(pane.id)?,
			chat:       pane.session_handle().cloned(),
			document:   document(pane).map(|doc| doc.epoch().instance()),
		})
	}
}

fn document(pane: &Pane) -> Option<&Document> {
	let surface = pane.term.as_ref()?.screen().surfaces().live()?;
	(surface.state() == stencil_term::SurfaceState::Live).then(|| surface.doc())
}

/// Birth distinguishes replacement with identical ids and text. Subtree
/// revision also catches edits outside Attention's abbreviated title and choice
/// labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Version {
	pub birth: EpochId,
	revision:  EpochId,
	reply:     Option<EpochId>,
}

fn root<'a>(doc: &'a Document, prompt: &Prompt) -> Option<&'a Node> {
	match &prompt.action {
		PromptAction::DisplayOnly => {
			// No action may be inferred here. Reading is possible when the
			// document has exactly one question matching this projection.
			let node = find_node(doc, doc.root(), &|n| role(n) == "omp.ask.question")?;
			let text = crate::agent_snapshot::summarize_question(&node_text(doc, node), 96);
			return (text == prompt.text
				&& find_node(doc, doc.root(), &|n| {
					role(n) == "omp.ask.question" && n.id() != node.id()
				})
				.is_none())
			.then_some(node);
		},
		_ => prompt.anchor(doc),
	}
}

pub(super) fn version(pane: &Pane, prompt: &Prompt) -> Option<Version> {
	let doc = document(pane)?;
	let node = root(doc, prompt)?;
	let mut ancestor = node.parent().and_then(|id| doc.get(id));
	let mut reply = None;
	while let Some(parent) = ancestor {
		if part::chat(parent) == Some(Chat::Reply) {
			reply = Some(doc.subtree_epoch(parent));
			break;
		}
		ancestor = parent.parent().and_then(|id| doc.get(id));
	}
	Some(Version { birth: doc.birth_epoch(node), revision: doc.subtree_epoch(node), reply })
}

/// A frame may introduce several nodes under the same birth epoch.
#[derive(PartialEq, Eq)]
pub(super) struct DeliveryId {
	birth: EpochId,
	node:  String,
	step:  Option<String>,
}

pub(super) fn delivery_id(pane: &Pane, prompt: &Prompt) -> Option<DeliveryId> {
	let doc = document(pane)?;
	let node = root(doc, prompt)?;
	let step = match &prompt.action {
		PromptAction::Questions { item_id, .. } => Some(item_id.clone()),
		_ => None,
	};
	Some(DeliveryId { birth: doc.birth_epoch(node), node: node.id().to_owned(), step })
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct OptionRow {
	pub label:  String,
	pub detail: Option<String>,
	pub id:     String,
	pub answer: Answer,
}

pub(super) fn options(pane: &Pane, prompt: &Prompt) -> Vec<OptionRow> {
	let Some(doc) = document(pane) else {
		return Vec::new();
	};
	fn row(answer: Answer, label: &str, id: &str) -> OptionRow {
		OptionRow { label: label.to_owned(), detail: None, id: id.to_owned(), answer }
	}
	let ids = match &prompt.action {
		PromptAction::DisplayOnly => return Vec::new(),
		PromptAction::ToolApproval { scopes, .. } => {
			let mut rows = vec![row(Answer::Once, "Разрешить один раз", "allow-once")];
			if *scopes {
				rows.push(row(Answer::Session, "Разрешить на сеанс", "allow-session"));
			}
			rows.push(row(Answer::Deny, "Отклонить", "deny"));
			return rows;
		},
		PromptAction::PlanReview { approve_btn_id, deny_btn_id, .. } => {
			return approve_btn_id
				.iter()
				.map(|id| row(Answer::Once, "Одобрить план", id))
				.chain(
					deny_btn_id
						.iter()
						.map(|id| row(Answer::Deny, "Отклонить", id)),
				)
				.collect();
		},
		PromptAction::Questions { choice_values, .. } => choice_values,
		PromptAction::PermissionOverlay { option_ids, .. }
		| PromptAction::AskOverlay { option_ids, .. } => option_ids,
	};
	ids.iter()
		.zip(&prompt.options)
		.enumerate()
		.filter_map(|(index, (id, short))| {
			let (label, detail) = match &prompt.action {
				PromptAction::Questions { .. } => {
					let choice = item(doc, prompt)?
						.get("choices")?
						.as_array()?
						.iter()
						.find(|v| v["value"].as_str() == Some(id.as_str()))?;
					(
						choice["label"].as_str()?.to_owned(),
						choice["description"].as_str().map(str::to_owned),
					)
				},
				_ => {
					let node = doc.get(id)?;
					if disabled(node) {
						return None;
					}
					(node_text(doc, node), crate::attention::option_detail(node))
				},
			};
			Some(OptionRow {
				label: if label.is_empty() { short.clone() } else { label },
				detail,
				id: id.clone(),
				answer: Answer::Option(u8::try_from(index).ok()?),
			})
		})
		.collect()
}

fn disabled(node: &Node) -> bool {
	["hidden", "disabled", "readonly"]
		.iter()
		.any(|key| node.props().get(*key).and_then(Value::as_bool) == Some(true))
}

/// Validate every target of multi-event answers (select/submit, change/next).
pub(super) fn enabled(pane: &Pane, prompt: &Prompt, answer: Answer) -> bool {
	pane
		.term
		.as_ref()
		.is_some_and(|term| prompt.checked_events(term.screen(), answer).is_some())
}

fn item<'a>(doc: &'a Document, prompt: &Prompt) -> Option<&'a Value> {
	let PromptAction::Questions { node_id, item_id, .. } = &prompt.action else {
		return None;
	};
	doc.get(node_id)?
		.props()
		.get("items")?
		.as_array()?
		.iter()
		.find(|v| v["id"].as_str() == Some(item_id.as_str()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Message {
	pub node:     String,
	pub revision: EpochId,
	pub text:     String,
	pub starts:   Vec<usize>,
}

impl Message {
	fn new(doc: &Document, node: &Node, text: String) -> Option<Self> {
		if text.trim().is_empty() {
			return None;
		}
		Some(Self {
			node: node.id().to_owned(),
			revision: doc.subtree_epoch(node),
			starts: super::offsets(&text),
			text,
		})
	}
}

// Attention's title is a summary. Read the actual bound question on demand,
// without collecting an unrelated reply or copying it on every UI refresh.
pub(super) fn question(pane: &Pane, prompt: &Prompt) -> Option<String> {
	let doc = document(pane)?;
	if let Some(value) = item(doc, prompt) {
		return Some(value["prompt"].as_str()?.to_owned());
	}
	let node = find_node(doc, root(doc, prompt)?, &|n| role(n) == "omp.ask.question")?;
	Some(node_text(doc, node)).filter(|s| !s.is_empty())
}

pub(super) fn current(pane: &Pane, message: &Message) -> bool {
	let Some(doc) = document(pane) else {
		return false;
	};
	doc.get(&message.node)
		.is_some_and(|node| doc.subtree_epoch(node) == message.revision)
}

fn collect(doc: &Document, node: &Node, out: &mut String) {
	if matches!(node.kind(), Kind::Tool | Kind::Questions)
		|| matches!(part::chat(node), Some(Chat::Prompt | Chat::Thought | Chat::Note))
		|| node.props().get("hidden").and_then(Value::as_bool) == Some(true)
	{
		return;
	}
	let props = node.props();
	let before = out.len();
	if let Some(text) = props
		.get("text")
		.or_else(|| props.get("md"))
		.or_else(|| props.get("content"))
		.and_then(Value::as_str)
	{
		out.push_str(text);
	} else if let Some(spans) = props.get("spans").and_then(Value::as_array) {
		for span in spans {
			if let Some(text) = span["t"].as_str() {
				out.push_str(text);
			}
		}
	}
	if out.len() > before && !out.ends_with('\n') {
		out.push('\n');
	}
	for child in doc.children(node) {
		collect(doc, child, out);
	}
}

fn latest<'a>(doc: &'a Document, node: &'a Node) -> Option<&'a Node> {
	if matches!(part::chat(node), Some(Chat::Prompt | Chat::Reply)) {
		return Some(node);
	}
	if node.kind() == Kind::Tool {
		return None;
	}
	node
		.children()
		.iter()
		.rev()
		.filter_map(|id| doc.get(id))
		.find_map(|child| latest(doc, child))
}

/// A question belongs to its enclosing assistant turn, or to the question
/// node itself. Never substitute the pane's unrelated last reply for a modal.
pub(super) fn message(pane: &Pane, ask: Option<(&Prompt, &[OptionRow])>) -> Option<Message> {
	let doc = document(pane)?;
	let mut text = String::new();
	let node = if let Some((prompt, choices)) = ask {
		let question = root(doc, prompt)?;
		let mut ancestor = Some(question);
		while let Some(node) = ancestor {
			if part::chat(node) == Some(Chat::Reply) {
				collect(doc, node, &mut text);
				if !text.trim().is_empty() {
					return Message::new(doc, node, text);
				}
				break;
			}
			ancestor = node.parent().and_then(|id| doc.get(id));
		}
		if let Some(value) = item(doc, prompt) {
			text = value["prompt"].as_str()?.to_owned();
			if let Some(detail) = value["description"].as_str() {
				text.push('\n');
				text.push_str(detail);
			}
			question
		} else {
			let node = find_node(doc, question, &|n| role(n) == "omp.ask.question")?;
			text = node_text(doc, node);
			if matches!(prompt.action, PromptAction::AskOverlay { docked: true, .. }) {
				// The dock isn't an assistant reply. Read the original options
				// and their explanations, never an unrelated last chat turn.
				for option in choices {
					text.push('\n');
					text.push_str(&option.label);
					if let Some(detail) = &option.detail {
						text.push_str(" — ");
						text.push_str(detail);
					}
				}
				question
			} else {
				node
			}
		}
	} else {
		let node = latest(doc, doc.get("main")?)?;
		if part::chat(node) != Some(Chat::Reply) {
			return None;
		}
		collect(doc, node, &mut text);
		node
	};
	Message::new(doc, node, text)
}
