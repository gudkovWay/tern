//! Tern Learn blocks: panes holding the native interactive probability,
//! statistics, and selective-classification learning surface (`Разбор`,
//! `Предикт`, `Тренировка`, offline `FSRS-6` `Повтор`) among the terminals.
//!
//! The session keeps only which curriculum node, mode, practice framing, and
//! deterministic variant seed the block is viewing ([`LearnBlock`]), which the
//! published structure restores across reloads. The epistemic store, lab
//! parameter overrides, hint progression, and retained DOM live in each
//! window's view (`crate::view::learn`).

use serde::{Deserialize, Serialize};

use super::{Body, Pane, Session, file::Where, hosts::HostId};

/// Whether this build can open Tern Learn blocks: native builds (Desktop &
/// Android) run the full `tern-learn` engine, while `wasm32` renders a crisp
/// unsupported-target fallback message.
pub const SUPPORTED: bool = true;

/// What a Learn block calls itself in pane headers and tabs.
pub const TITLE: &str = "Учёба";

/// Persisted block metadata for a Tern Learn pane.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnBlock {
	/// Active curriculum node slug (empty means resume last focus or starter node).
	#[serde(default, skip_serializing_if = "String::is_empty")]
	pub node_id:       String,
	/// Active learning mode (`"razbor" | "predict" | "practice" | "review"`).
	#[serde(default, skip_serializing_if = "String::is_empty")]
	pub mode:          String,
	/// Active practice mode (`"recall" | "discrimination" | "composition" | "reverse"`).
	#[serde(default, skip_serializing_if = "String::is_empty")]
	pub practice_mode: String,
	/// Current deterministic variant seed.
	#[serde(default, skip_serializing_if = "is_zero")]
	pub seed:          u64,
}

#[cfg_attr(native, expect(clippy::trivially_copy_pass_by_ref, reason = "serde passes a reference"))]
const fn is_zero(n: &u64) -> bool {
	*n == 0
}

impl LearnBlock {
	/// A new Learn block opening on the default/resumed topic in `Разбор`.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// A Learn block opening directly on `node_id` and `mode`.
	#[must_use]
	pub fn for_node(node_id: impl Into<String>, mode: impl Into<String>) -> Self {
		Self {
			node_id: node_id.into(),
			mode: mode.into(),
			practice_mode: String::new(),
			seed: 0,
		}
	}

	/// Short human-readable pane title.
	#[must_use]
	pub const fn name(&self) -> &'static str {
		TITLE
	}
}

impl Pane {
	/// A Tern Learn block in `cwd` (the directory of the pane it opened beside).
	pub(super) fn learn_block(id: u64, cwd: std::path::PathBuf, block: LearnBlock) -> Self {
		Self { body: Body::Learn(Box::new(block)), ..Self::new(id, cwd, None) }
	}

	/// A Learn block's persisted state.
	pub fn learn(&self) -> Option<&LearnBlock> {
		match &self.body {
			Body::Learn(block) => Some(block),
			_ => None,
		}
	}

	/// A Learn block's persisted state, mutably.
	pub fn learn_mut(&mut self) -> Option<&mut LearnBlock> {
		match &mut self.body {
			Body::Learn(block) => Some(block),
			_ => None,
		}
	}

	/// Whether this pane is a Tern Learn block.
	pub const fn is_learn(&self) -> bool {
		matches!(self.body, Body::Learn(_))
	}
}

impl Session {
	/// Opens a new Tern Learn block on the current host where `how` says; it
	/// takes focus. Returns `None` when the current host is not attached.
	pub fn new_learn(&mut self, block: LearnBlock, how: Where) -> Option<u64> {
		self.open_learn(self.current_host(), block, how)
	}

	/// Focuses an existing Learn block on the current host if one is already
	/// open, otherwise opens a fresh one where `how` says.
	pub fn open_or_focus_learn(&mut self, how: Where) -> Option<u64> {
		let host = self.current_host();
		if let Some(existing) = self
			.panes
			.iter()
			.find(|p| super::hosts::host_of(p.id) == host && p.is_learn())
			.map(|p| p.id)
		{
			self.focus(existing);
			return Some(existing);
		}
		self.open_learn(host, LearnBlock::new(), how)
	}

	/// Opens `block` on `host` where `how` says (switching the window to that
	/// host); it takes focus.
	pub fn open_learn(&mut self, host: HostId, block: LearnBlock, how: Where) -> Option<u64> {
		self.host(host)?;
		if self.current_host() != host {
			self.switch_host(host);
		}
		let cwd = self
			.focused()
			.filter(|p| super::hosts::host_of(p.id) == host)
			.map_or_else(|| self.start_dir(), |p| p.dir.path.clone());
		let focus = self.focus_id();
		let id = self.id_on(host);
		self.push_pane(Pane::learn_block(id, cwd, block));
		self.put(focus, id, how);
		Some(id)
	}

	/// Updates Learn block `id`'s persisted state; bumps session version only
	/// when the block actually changed.
	pub fn update_learn(&mut self, id: u64, f: impl FnOnce(&mut LearnBlock)) {
		let Some(block) = self.pane_mut(id).and_then(Pane::learn_mut) else {
			return;
		};
		let before = block.clone();
		f(block);
		if *block != before {
			self.touch();
		}
	}
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::LearnBlock;
	use crate::session::{Pane, Session, file::Where};

	#[test]
	fn learn_blocks_round_trip_and_focus_existing() {
		let block = LearnBlock::for_node("l1-three-denoms", "razbor");
		let json = serde_json::to_string(&block).expect("serialize");
		let back: LearnBlock = serde_json::from_str(&json).expect("deserialize");
		assert_eq!(back, block);

		let minimal: LearnBlock = serde_json::from_str("{}").expect("empty defaults");
		assert_eq!(minimal, LearnBlock::default());
		assert_eq!(serde_json::to_string(&minimal).expect("min json"), "{}");

		let mut s = Session::new(crate::settings::Settings::default(), PathBuf::from("/tmp"), true);
		let first = s.open_or_focus_learn(Where::Beside).expect("attached");
		assert!(s.pane(first).is_some_and(Pane::is_learn));
		let again = s.open_or_focus_learn(Where::Beside).expect("existing");
		assert_eq!(first, again);
	}
}
