//! Bind a wait to the live document, not to a screen coordinate or a pane
//! title.

use serde_json::Value;
use stencil_term::surface::{
	Document, EpochId, InstanceUid, Node,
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
	pub answer: Answer,
}

pub(super) fn options(pane: &Pane, prompt: &Prompt) -> Vec<OptionRow> {
	let Some(doc) = document(pane) else {
		return Vec::new();
	};
	fn row(answer: Answer, label: &str) -> OptionRow {
		OptionRow { label: label.to_owned(), answer }
	}
	let ids = match &prompt.action {
		PromptAction::DisplayOnly => return Vec::new(),
		PromptAction::ToolApproval { scopes, .. } => {
			let mut rows = vec![row(Answer::Once, "Разрешить один раз")];
			if *scopes {
				rows.push(row(Answer::Session, "Разрешить на сеанс"));
			}
			rows.push(row(Answer::Deny, "Отклонить"));
			return rows;
		},
		PromptAction::PlanReview { approve_btn_id, deny_btn_id, .. } => {
			return approve_btn_id
				.iter()
				.map(|_| row(Answer::Once, "Одобрить план"))
				.chain(deny_btn_id.iter().map(|_| row(Answer::Deny, "Отклонить")))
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
			let label = match &prompt.action {
				PromptAction::Questions { .. } => {
					let choice = item(doc, prompt)?
						.get("choices")?
						.as_array()?
						.iter()
						.find(|v| v["value"].as_str() == Some(id.as_str()))?;
					choice["label"].as_str()?.to_owned()
				},
				_ => {
					let node = doc.get(id)?;
					if disabled(node) {
						return None;
					}
					node_text(doc, node)
				},
			};
			Some(OptionRow {
				label:  if label.is_empty() { short.clone() } else { label },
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
