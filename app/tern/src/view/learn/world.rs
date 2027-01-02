//! `learn …` world commands: drive native Tern Learn blocks in `tern shot`
//! scenarios and goldens cleanly against an isolated scratch store.

use stencil_harness::{CommandError, Settle};
use stencil_window::grammar::{Grammar, OnOff};

use super::Tern;

/// Settle time after a Learn world command (ms).
const SETTLE_MS: f64 = 250.0;

/// A `learn` world command for scenarios and goldens.
#[derive(Clone, Debug, PartialEq, Eq, Grammar)]
pub enum Script {
	/// Opens a Tern Learn block (optionally focusing a specific curriculum node slug).
	#[op("learn open [{node}]")]
	Open(Option<String>),
	/// Switches the focused Learn block's mode (`razbor | predict | practice | review`).
	#[op("learn mode {mode}")]
	Mode(String),
	/// Switches the focused Learn block to curriculum node `{node}`.
	#[op("learn node {node}")]
	Node(String),
	/// Opens or closes the inline `Уровни (L0–L8)` list.
	#[op("learn levels [{on}]")]
	Levels(Option<OnOff>),
	/// Reveals the next rung (`R0`–`R5`) of the progressive Hint Ladder.
	#[op("learn hint")]
	Hint,
	/// Toggles the inline Answer-Redacted Side Question dock.
	#[op("learn side")]
	Side,
	/// Opens the inline Answer-Redacted Side Question dock and asks `{question}`.
	#[op("learn ask {question...}")]
	Ask(String),
	/// Picks a choice (`a | b | c | d | idk`) in `Предикт` or `Тренировка`.
	#[op("learn choice {id}")]
	Choice(String),
	/// Submits and grades the selected choice in `Предикт` or `Тренировка`.
	#[op("learn submit")]
	Submit,
	/// Reveals the active FSRS-6 card answer in `Повтор`.
	#[op("learn reveal")]
	Reveal,
	/// Sets thinking trace draft text in `Предикт` / `Тренировка`.
	#[op("learn trace {text...}")]
	Trace(String),
	/// Scrolls the Learn block's reading column to `{y}` CSS px.
	#[op("learn scroll {y}")]
	Scroll(u32),
}

impl Script {
	/// Executes the Learn world command against `app`.
	pub fn run(&self, app: &mut Tern) -> Result<Settle<Tern>, CommandError> {
		match self {
			Self::Open(node) => {
				if let Some(node_id) = node {
					super::open_node(app, node_id, "razbor");
				} else {
					super::open(app);
				}
			},
			Self::Mode(mode) => {
				let id = focused_learn_id(app)?;
				super::world_set_mode(app, id, mode);
			},
			Self::Node(node_id) => {
				let id = focused_learn_id(app)?;
				super::world_select_node(app, id, node_id);
			},
			Self::Levels(on) => {
				let id = focused_learn_id(app)?;
				super::world_set_levels(app, id, on.map(OnOff::on));
			},
			Self::Hint => {
				let id = focused_learn_id(app)?;
				super::world_next_hint(app, id);
			},
			Self::Side => {
				let id = focused_learn_id(app)?;
				super::world_side_question(app, id, None);
			},
			Self::Ask(question) => {
				let id = focused_learn_id(app)?;
				super::world_side_question(app, id, Some(question.as_str()));
			},
			Self::Choice(choice_id) => {
				let id = focused_learn_id(app)?;
				super::world_pick_choice(app, id, choice_id);
			},
			Self::Submit => {
				let id = focused_learn_id(app)?;
				super::world_submit(app, id);
			},
			Self::Reveal => {
				let id = focused_learn_id(app)?;
				super::world_reveal_review(app, id);
			},
			Self::Trace(text) => {
				let id = focused_learn_id(app)?;
				super::world_set_trace(app, id, text);
			},
			Self::Scroll(y) => {
				let id = focused_learn_id(app)?;
				super::world_scroll(app, id, *y as f32);
			},
		}
		app.render();
		Ok(Settle::After(SETTLE_MS))
	}
}

fn focused_learn_id(app: &Tern) -> Result<u64, CommandError> {
	app.session
		.focus_id()
		.filter(|&id| app.session.pane(id).is_some_and(crate::session::Pane::is_learn))
		.ok_or_else(|| CommandError::Failed(String::from("focused pane is not a Learn block")))
}
