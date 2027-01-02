//! Pure interactive learning state machine backing `app/tern/src/view/learn`.
//!
//! On native targets (`cfg(native)`: Desktop Linux/macOS/Windows AND Android
//! APK), this module binds directly to `tern_learn` (`LearnStore`, FSRS-6,
//! 9-level curriculum, 27 parametric labs, deterministic variant generator,
//! answer-redacted Side Questions, and `.terncanvas`/`.stx` exporters).
//! On `wasm32`, a tiny fallback model renders a clear unsupported-target notice.

#[cfg(native)]
use std::{
	collections::BTreeMap,
	path::PathBuf,
};
use web_time::Instant;

#[cfg(native)]
use tern_learn::{
	DEFAULT_DAILY_GOAL, LearnMode, LearnPaths,
	canvas::{CanvasExportReport, export_stx_snapshot, export_terncanvas},
	curriculum::{CurriculumNode, find_level, find_node, nodes},
	fsrs::Rating,
	labs::{LabEvaluation, ParamSpec},
	plan::{LearningPlan, ResumeSnapshot, compute_plan, compute_resume},
	store::{
		CueDraftRecord, CueDraftStatus, DueCard, LearnStore, ReviewEvent, SessionEventKind,
	},
	variant::{
		GeneratedVariant, GradeOutcome, IDK_CHOICE_ID, PracticeMode, SideQuestionContext,
		generate_variant_for_learner,
	},
};

/// Compact snapshot surfaced in the `#widgetbar` `learn` pill and mobile
/// `#tn-drawer` row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LearnBadgeSummary {
	/// Cards currently overdue for FSRS-6 review.
	pub due_count:       usize,
	/// Graded reviews completed in the last 24h.
	pub reviewed_today:  usize,
	/// Soft daily review goal (`6`).
	pub daily_goal:      usize,
	/// Active or recommended node title.
	pub next_topic:      String,
	/// Active level code (`"L1"` etc.).
	pub next_level_code: String,
	/// Pending gap-triggered cue drafts awaiting approval.
	pub pending_drafts:  usize,
	/// Whether live store data was read successfully.
	pub ready:           bool,
}

/// One discrete slider row for the live interactive parametric lab in `Разбор`.
#[derive(Clone, Debug, PartialEq)]
pub struct LabSliderModel {
	/// Machine parameter key.
	pub key:        String,
	/// Russian display label.
	pub label:      String,
	/// Display unit suffix.
	pub unit:       String,
	/// Minimum parameter bound.
	pub min:        f64,
	/// Maximum parameter bound.
	pub max:        f64,
	/// Base parameter step size.
	pub step:       f64,
	/// Current clamped numeric value.
	pub value:      f64,
	/// Pre-formatted discrete slider step labels.
	pub steps:      Vec<String>,
	/// Numeric values aligned with `steps`.
	pub raw_values: Vec<f64>,
	/// Active index inside `steps` / `raw_values`.
	pub step_index: usize,
	/// Formatted display text for the active value.
	pub formatted:  String,
}

#[cfg(native)]
impl LabSliderModel {
	/// Builds discrete steps for `spec` with current `value` (at most 100 steps
	/// so slider dragging stays smooth and responsive on both Desktop and Mobile).
	pub fn from_spec(spec: &ParamSpec, value: f64) -> Self {
		let clamped = spec.clamp(value);
		let span = (spec.max - spec.min).max(0.0);
		let base_step = if spec.step > 0.0 && spec.step.is_finite() {
			spec.step
		} else {
			(span / 20.0).max(0.01)
		};
		let raw_count = if span > 0.0 {
			(span / base_step).floor() as usize
		} else {
			0
		};
		let decimals = step_decimals(base_step);

		let mut raw_values = Vec::new();
		if raw_count == 0 {
			raw_values.push(spec.min);
			if (spec.max - spec.min).abs() > 1e-9 {
				raw_values.push(spec.max);
			}
		} else if raw_count <= 100 {
			for i in 0..=raw_count {
				let v = round_decimals((spec.min + (i as f64) * base_step).min(spec.max), decimals);
				if raw_values.last().is_none_or(|prev| (*prev - v).abs() > 1e-9) {
					raw_values.push(v);
				}
			}
			if raw_values.last().is_none_or(|prev| (spec.max - *prev).abs() > 1e-9) {
				raw_values.push(round_decimals(spec.max, decimals));
			}
		} else {
			let eff_step = span / 100.0;
			for i in 0..=100 {
				let v = if i == 100 {
					round_decimals(spec.max, decimals)
				} else {
					round_decimals(spec.min + (i as f64) * eff_step, decimals)
				};
				raw_values.push(v);
			}
		}
		// Guarantee the exact worked-example default is always selectable cleanly.
		if !raw_values.iter().any(|v| (*v - spec.default).abs() <= 1e-9) {
			raw_values.push(round_decimals(spec.default, decimals));
			raw_values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
		}

		let steps: Vec<String> = raw_values
			.iter()
			.map(|&v| format_param_value(v, &spec.unit, decimals))
			.collect();

		let step_index = raw_values
			.iter()
			.enumerate()
			.min_by(|(_, a), (_, b)| {
				((*a - clamped).abs())
					.partial_cmp(&((*b - clamped).abs()))
					.unwrap_or(std::cmp::Ordering::Equal)
			})
			.map_or(0, |(idx, _)| idx);

		let formatted = steps
			.get(step_index)
			.cloned()
			.unwrap_or_else(|| format_param_value(clamped, &spec.unit, decimals));

		Self {
			key: spec.key.clone(),
			label: spec.label.clone(),
			unit: spec.unit.clone(),
			min: spec.min,
			max: spec.max,
			step: base_step,
			value: clamped,
			steps,
			raw_values,
			step_index,
			formatted,
		}
	}
}

#[cfg(native)]
fn step_decimals(step: f64) -> usize {
	if !step.is_finite() || step >= 1.0 {
		return 0;
	}
	let s = format!("{step:.4}");
	let trimmed = s.trim_end_matches('0');
	trimmed
		.split_once('.')
		.map_or(0, |(_, frac)| frac.len().min(3))
}

#[cfg(native)]
fn round_decimals(v: f64, decimals: usize) -> f64 {
	let scale = 10f64.powi(decimals as i32);
	(v * scale).round() / scale
}

#[cfg(native)]
fn format_param_value(value: f64, unit: &str, decimals: usize) -> String {
	if unit == "%" && value <= 1.0 && value >= 0.0 && decimals >= 2 {
		return format!("{:.1}%", value * 100.0);
	}
	let num = format!("{value:.decimals$}");
	match unit.trim() {
		"" => num,
		"%" => format!("{num}%"),
		u => format!("{num} {u}"),
	}
}

/// Parses a persisted mode string (`"razbor" | "predict" | "practice" | "review"`).
#[cfg(native)]
#[must_use]
pub fn parse_learn_mode(raw: &str) -> LearnMode {
	match raw.trim().to_ascii_lowercase().as_str() {
		"predict" => LearnMode::Predict,
		"practice" => LearnMode::Practice,
		"review" => LearnMode::Review,
		_ => LearnMode::Razbor,
	}
}

/// Stable wire string for [`LearnMode`].
#[cfg(native)]
#[must_use]
pub const fn learn_mode_key(mode: LearnMode) -> &'static str {
	match mode {
		LearnMode::Razbor => "razbor",
		LearnMode::Predict => "predict",
		LearnMode::Practice => "practice",
		LearnMode::Review => "review",
	}
}

/// Next mode when cycling via `Alt+T` / `Alt+е`.
#[cfg(native)]
#[must_use]
pub const fn next_learn_mode(mode: LearnMode) -> LearnMode {
	match mode {
		LearnMode::Razbor => LearnMode::Predict,
		LearnMode::Predict => LearnMode::Practice,
		LearnMode::Practice => LearnMode::Review,
		LearnMode::Review => LearnMode::Razbor,
	}
}

/// Russian practice framing label matching Tern Learn UX.
#[cfg(native)]
#[must_use]
pub const fn practice_mode_chip_label(mode: PracticeMode) -> &'static str {
	match mode {
		PracticeMode::Recall => "Вспоминание",
		PracticeMode::Discrimination => "Различение",
		PracticeMode::Composition => "Композиция",
		PracticeMode::Reverse => "Обратная",
	}
}

/// Formats a strictly answer-redacted Side Question prompt safe to copy into
/// OMP or AGY without ever exposing `model_solution` or `correct_choice_id`.
#[cfg(native)]
#[must_use]
pub fn format_redacted_side_prompt(ctx: &SideQuestionContext) -> String {
	let mut out = format!(
		"Tern Learn · Вопрос по теме «{}» ({})\nКлюч решения скрыт. Объясни идею, не называя финальный ответ.\n\nУсловие:\n{}\n",
		ctx.node_title, ctx.node_id, ctx.stem
	);
	if !ctx.revealed_hints.is_empty() {
		out.push_str("\nУже открытые подсказки:\n");
		for h in &ctx.revealed_hints {
			out.push_str(&format!("- R{} ({}): {}\n", h.rung, h.title, h.text));
		}
	}
	if !ctx.learner_question.is_empty() {
		out.push_str(&format!("\nМой вопрос:\n{}\n", ctx.learner_question));
	}
	out
}

/// Builds an instant local spoiler-free concept clarification for the inline
/// Side Question dock, strictly from [`SideQuestionContext`] and node intuition
/// (physically zero access to `model_solution` or `correct_choice_id`).
#[cfg(native)]
#[must_use]
pub fn build_local_side_clarification(
	node: &CurriculumNode,
	ctx: &SideQuestionContext,
) -> String {
	let lead = node
		.intuition
		.first()
		.map(String::as_str)
		.unwrap_or(&node.summary);
	let formula = &node.lab_model.formula;
	let hint_note = if let Some(last) = ctx.revealed_hints.last() {
		format!("Опора по последнему открытому шагу R{}: {}", last.rung, last.text)
	} else {
		String::from("Подсказки ещё не открыты — можно открыть R0 (ключ R/К), чтобы наметить первый шаг.")
	};
	format!(
		"Ориентир без спойлера ответа:\n• Суть: {lead}\n• Формула: {formula}\n• {hint_note}"
	)
}

/// Complete native learning state owned by a [`super::LearnView`].
#[cfg(native)]
pub struct LearnState {
	/// Underlying single-writer epistemic store.
	pub store:                 LearnStore,
	/// Device identifier attached to recorded events (`"desktop"` / `"mobile"`).
	pub device_id:             String,
	/// Active curriculum node slug.
	pub node_id:               String,
	/// Active learning surface mode (`Разбор` by default).
	pub mode:                  LearnMode,
	/// Active practice framing mode (`Тренировка`).
	pub practice_mode:         PracticeMode,
	/// Current deterministic variant seed.
	pub seed:                  u64,
	/// Whether the learner already viewed the worked example for `node_id`.
	pub viewed_worked_example: bool,
	/// Whether the inline `Уровни (L0–L8)` list is expanded.
	pub levels_open:           bool,
	/// Whether the collapsible Python lab code panel is expanded.
	pub python_open:           bool,
	/// Latest derived 9-level progress plan.
	pub plan:                  LearningPlan,
	/// Latest cross-agent resume snapshot.
	pub resume:                ResumeSnapshot,

	// Mode 1 (Разбор) live interactive parametric lab
	/// Current slider parameter overrides for the active node's lab.
	pub lab_params: BTreeMap<String, f64>,
	/// Latest live evaluation of `lab_params`.
	pub lab_eval:   LabEvaluation,

	// Mode 2 & 3 (Предикт & Тренировка)
	/// Active deterministic parametric variant, if any.
	pub variant:        Option<GeneratedVariant>,
	/// Currently selected choice id (`"a".."d"` or `"idk"`).
	pub selected_choice: Option<String>,
	/// Self-reported confidence percentage (`0..=100`).
	pub confidence:     u8,
	/// Editable local thinking trace draft (also receives mobile GigaAM dictation).
	pub thinking_trace: String,
	/// Highest revealed rung (`0..=5`) of the progressive Hint Ladder.
	pub revealed_rung:  Option<u8>,
	/// Grading result after submitting an answer.
	pub grade_outcome:  Option<GradeOutcome>,
	/// Pending gap-triggered FSRS cue drafts for the active node.
	pub pending_drafts: Vec<CueDraftRecord>,
	/// Whether the inline answer-redacted Side Question dock is open.
	pub side_q_open:    bool,
	/// Current Side Question draft text.
	pub side_q_input:   String,
	/// Latest strictly redacted Side Question context (zero answer key).
	pub side_q_ctx:     Option<SideQuestionContext>,
	/// Latest local spoiler-free clarification text.
	pub side_q_reply:   Option<String>,

	// Mode 4 (Повтор — 100% Zero-LLM offline FSRS-6)
	/// Next due FSRS-6 card in the offline review queue.
	pub due_card:        Option<DueCard>,
	/// Total number of currently due cards.
	pub due_count:       usize,
	/// Graded reviews completed in the last 24h.
	pub reviewed_today:  usize,
	/// Whether the active review card's answer is currently revealed.
	pub review_revealed: bool,
	/// Timestamp when the current due card was presented (for recall latency).
	pub card_shown_at:   Instant,
	/// Transient confirmation notice banner.
	pub status_notice:   Option<String>,
	/// Latest recoverable store or evaluation error.
	pub last_error:      Option<String>,
}

#[cfg(native)]
impl LearnState {
	/// Opens the learn state backed by `paths` (or default XDG paths when `None`).
	pub fn open(
		paths: Option<LearnPaths>,
		initial_node: Option<&str>,
		initial_mode: Option<&str>,
		initial_practice: Option<&str>,
		initial_seed: u64,
		device_id: impl Into<String>,
	) -> tern_learn::LearnResult<Self> {
		let store = match paths {
			Some(p) => LearnStore::open(p)?,
			None => LearnStore::open_default()?,
		};
		let now = tern_learn::now_ms();
		let initial_resume = compute_resume(&store, now)?;
		let node_id = initial_node
			.filter(|s| !s.is_empty() && find_node(s).is_some())
			.map(str::to_owned)
			.unwrap_or_else(|| {
				if find_node(&initial_resume.last_node_id).is_some() {
					initial_resume.last_node_id.clone()
				} else {
					String::from("l1-three-denoms")
				}
			});
		// Desktop defaults to Разбор for new topics unless a persisted mode was explicitly requested.
		let mode = initial_mode
			.filter(|s| !s.is_empty())
			.map(parse_learn_mode)
			.unwrap_or(LearnMode::Razbor);
		let practice_mode = initial_practice
			.and_then(PracticeMode::parse_str)
			.unwrap_or(PracticeMode::Recall);

		let node = find_node(&node_id).unwrap_or_else(|| &nodes()[0]);
		let device_id = device_id.into();
		let mut ev = store.evidence(&node.id).unwrap_or_default();
		if node.starter_due && ev.visits == 0 {
			let _ = store.visit_lesson(&node.id, mode, false, &device_id, now);
			ev = store.evidence(&node.id).unwrap_or(ev);
		}
		let plan = compute_plan(&store, now)?;
		let resume = compute_resume(&store, now)?;
		let lab_params = node.lab_model.default_params();
		let lab_eval = node.lab_model.evaluate(&lab_params);
		let due_cards = store.due_cards(now).unwrap_or_default();
		let due_count = due_cards.len();
		let due_card = due_cards.into_iter().next();
		let reviewed_today = store.reviewed_today_count(now).unwrap_or(0);
		let pending_drafts = store
			.list_cue_drafts(Some(CueDraftStatus::Pending))
			.unwrap_or_default()
			.into_iter()
			.filter(|d| d.node_id == node.id)
			.collect();

		let mut state = Self {
			store,
			device_id,
			node_id: node.id.clone(),
			mode,
			practice_mode,
			seed: initial_seed,
			viewed_worked_example: ev.viewed_worked_example,
			levels_open: false,
			python_open: false,
			plan,
			resume,
			lab_params,
			lab_eval,
			variant: None,
			selected_choice: None,
			confidence: 50,
			thinking_trace: String::new(),
			revealed_rung: None,
			grade_outcome: None,
			pending_drafts,
			side_q_open: false,
			side_q_input: String::new(),
			side_q_ctx: None,
			side_q_reply: None,
			due_card,
			due_count,
			reviewed_today,
			review_revealed: false,
			card_shown_at: Instant::now(),
			status_notice: None,
			last_error: None,
		};

		if matches!(state.mode, LearnMode::Predict | LearnMode::Practice) {
			state.rebuild_variant();
		}
		Ok(state)
	}

	/// Currently active curriculum node.
	#[must_use]
	pub fn current_node(&self) -> &'static CurriculumNode {
		find_node(&self.node_id).unwrap_or_else(|| &nodes()[0])
	}

	/// Breadcrumb text (`L1 · Ловушка 3 знаменателей`).
	#[must_use]
	pub fn breadcrumb(&self) -> String {
		let node = self.current_node();
		let code = find_level(node.level)
			.map(|l| l.code.as_str())
			.unwrap_or("L0");
		format!("{code} · {}", node.title)
	}

	/// Slider models for the current node's live parametric lab.
	#[must_use]
	pub fn lab_sliders(&self) -> Vec<LabSliderModel> {
		let node = self.current_node();
		node.lab_model
			.param_specs
			.iter()
			.map(|spec| {
				let val = self
					.lab_params
					.get(&spec.key)
					.copied()
					.unwrap_or(spec.default);
				LabSliderModel::from_spec(spec, val)
			})
			.collect()
	}

	/// Recomputes plan, resume, due queue, and pending drafts for current node.
	pub fn refresh_from_store(&mut self, now_ms: i64) {
		if let Ok(plan) = compute_plan(&self.store, now_ms) {
			self.plan = plan;
		}
		if let Ok(resume) = compute_resume(&self.store, now_ms) {
			self.resume = resume;
		}
		if let Ok(ev) = self.store.evidence(&self.node_id) {
			self.viewed_worked_example = ev.viewed_worked_example;
		}
		let due_cards = self.store.due_cards(now_ms).unwrap_or_default();
		self.due_count = due_cards.len();
		let prev_card_key = self
			.due_card
			.as_ref()
			.map(|c| (c.node_id.clone(), c.cue_id.clone()));
		self.due_card = due_cards.into_iter().next();
		let next_card_key = self
			.due_card
			.as_ref()
			.map(|c| (c.node_id.clone(), c.cue_id.clone()));
		if prev_card_key != next_card_key {
			self.review_revealed = false;
			self.card_shown_at = Instant::now();
		}
		self.reviewed_today = self.store.reviewed_today_count(now_ms).unwrap_or(0);
		self.pending_drafts = self
			.store
			.list_cue_drafts(Some(CueDraftStatus::Pending))
			.unwrap_or_default()
			.into_iter()
			.filter(|d| d.node_id == self.node_id)
			.collect();
	}

	/// Selects a curriculum node, defaulting to `Разбор` and resetting lab/attempt.
	pub fn select_node(&mut self, node_id: &str, now_ms: i64) {
		let Some(node) = find_node(node_id) else {
			return;
		};
		self.node_id = node.id.clone();
		self.levels_open = false;
		self.python_open = false;
		self.mode = LearnMode::Razbor;
		self.seed = 0;
		self.lab_params = node.lab_model.default_params();
		self.lab_eval = node.lab_model.evaluate(&self.lab_params);
		self.clear_attempt_state();
		self.status_notice = None;
		self.last_error = None;
		let _ = self
			.store
			.visit_lesson(&node.id, LearnMode::Razbor, false, &self.device_id, now_ms);
		self.refresh_from_store(now_ms);
	}

	/// Switches mode (`Разбор | Предикт | Тренировка | Повтор`).
	pub fn set_mode(&mut self, mode: LearnMode, now_ms: i64) {
		if self.mode == mode {
			return;
		}
		self.mode = mode;
		self.status_notice = None;
		self.last_error = None;
		match mode {
			LearnMode::Razbor => {},
			LearnMode::Predict | LearnMode::Practice => {
				if self.variant.is_none()
					|| (mode == LearnMode::Predict
						&& self
							.variant
							.as_ref()
							.is_some_and(|v| v.prompt.mode != PracticeMode::Recall))
					|| (mode == LearnMode::Practice
						&& self
							.variant
							.as_ref()
							.is_some_and(|v| v.prompt.mode != self.practice_mode))
				{
					self.rebuild_variant();
				}
			},
			LearnMode::Review => {
				self.review_revealed = false;
				self.card_shown_at = Instant::now();
				self.refresh_from_store(now_ms);
			},
		}
	}

	/// Voluntary CTA from `Разбор`: marks `viewed_worked_example = true` and jumps
	/// to `Предикт` with an auto-bumped seed so the worked example is NEVER repeated.
	pub fn start_check_from_razbor(&mut self, now_ms: i64) {
		let _ = self.store.visit_lesson(
			&self.node_id,
			LearnMode::Razbor,
			true,
			&self.device_id,
			now_ms,
		);
		self.viewed_worked_example = true;
		self.mode = LearnMode::Predict;
		self.practice_mode = PracticeMode::Recall;
		self.seed = 0; // generate_variant_for_learner auto-bumps away from 0 when viewed_worked_example=true!
		self.rebuild_variant();
		self.refresh_from_store(now_ms);
	}

	/// Updates one interactive parametric lab parameter and evaluates LIVE.
	pub fn set_lab_param(&mut self, key: &str, value: f64) {
		let node = self.current_node();
		let Some(spec) = node.lab_model.param_specs.iter().find(|s| s.key == key) else {
			return;
		};
		self.lab_params.insert(spec.key.clone(), spec.clamp(value));
		self.lab_eval = node.lab_model.evaluate(&self.lab_params);
	}

	/// Steps one parametric lab slider by `delta` (`-1` or `+1`).
	pub fn step_lab_param(&mut self, key: &str, delta: isize) {
		let sliders = self.lab_sliders();
		let Some(slider) = sliders.into_iter().find(|s| s.key == key) else {
			return;
		};
		let next_idx = if delta < 0 {
			slider.step_index.saturating_sub(delta.unsigned_abs())
		} else {
			(slider.step_index + delta as usize).min(slider.raw_values.len().saturating_sub(1))
		};
		if let Some(&val) = slider.raw_values.get(next_idx) {
			self.set_lab_param(key, val);
		}
	}

	/// Sets a lab parameter by slider step index.
	pub fn set_lab_param_step(&mut self, key: &str, step_idx: usize) {
		let sliders = self.lab_sliders();
		let Some(slider) = sliders.into_iter().find(|s| s.key == key) else {
			return;
		};
		let clamped_idx = step_idx.min(slider.raw_values.len().saturating_sub(1));
		if let Some(&val) = slider.raw_values.get(clamped_idx) {
			self.set_lab_param(key, val);
		}
	}

	/// Resets parametric lab sliders to worked-example defaults.
	pub fn reset_lab_params(&mut self) {
		let node = self.current_node();
		self.lab_params = node.lab_model.default_params();
		self.lab_eval = node.lab_model.evaluate(&self.lab_params);
	}

	/// Sets the active practice framing mode (`Тренировка`) and generates a fresh variant.
	pub fn set_practice_mode(&mut self, practice_mode: PracticeMode) {
		self.practice_mode = practice_mode;
		self.mode = LearnMode::Practice;
		self.rebuild_variant();
	}

	/// Increments deterministic variant seed and resets attempt UI.
	pub fn next_variant(&mut self) {
		self.seed = self.seed.saturating_add(1);
		if self.mode == LearnMode::Razbor {
			self.mode = LearnMode::Practice;
		}
		self.rebuild_variant();
	}

	fn clear_attempt_state(&mut self) {
		self.selected_choice = None;
		self.confidence = 50;
		self.thinking_trace.clear();
		self.revealed_rung = None;
		self.grade_outcome = None;
		self.side_q_open = false;
		self.side_q_input.clear();
		self.side_q_ctx = None;
		self.side_q_reply = None;
	}

	fn rebuild_variant(&mut self) {
		let pmode = match self.mode {
			LearnMode::Predict => PracticeMode::Recall,
			_ => self.practice_mode,
		};
		match generate_variant_for_learner(
			&self.node_id,
			self.seed,
			pmode,
			self.viewed_worked_example,
		) {
			Ok(v) => {
				self.variant = Some(v);
				self.clear_attempt_state();
				self.last_error = None;
			},
			Err(err) => {
				self.last_error = Some(err.to_string());
			},
		}
	}

	/// Selects choice by id (`"a"`, `"b"`, `"c"`, `"d"`, or `"idk"`).
	pub fn select_choice(&mut self, choice_id: &str) {
		if self.grade_outcome.is_some() {
			return;
		}
		self.selected_choice = Some(choice_id.to_owned());
	}

	/// Selects choice by 0-based index (`0..=3` for A..D).
	pub fn select_choice_index(&mut self, index: usize) {
		let Some(variant) = &self.variant else {
			return;
		};
		if let Some(choice) = variant.prompt.choices.get(index) {
			self.select_choice(&choice.id.clone());
		}
	}

	/// Selects first-class «Не знаю» (`idk`).
	pub fn select_idk(&mut self) {
		self.select_choice(IDK_CHOICE_ID);
	}

	/// Reveals the next rung (`R0` -> `R5`) of the progressive Hint Ladder.
	pub fn reveal_next_hint(&mut self, now_ms: i64) -> Option<u8> {
		let next = match self.revealed_rung {
			None => 0,
			Some(r) if r < 5 => r + 1,
			Some(_) => return None,
		};
		let variant_id = self.variant.as_ref()?.prompt.variant_id.clone();
		self.revealed_rung = Some(next);
		let _ = self.store.record_session_event(
			&self.node_id,
			SessionEventKind::HintUsed { variant_id, rung: next },
			&self.device_id,
			now_ms,
		);
		// Refresh redacted side-question context if already open (capped at <= R4 by tern_learn!).
		if let Some(existing_q) = self.side_q_ctx.as_ref().map(|c| c.learner_question.clone())
			&& let Some(v) = &self.variant
		{
			let ctx = v.side_question_context(self.revealed_rung, &existing_q);
			self.side_q_reply = Some(build_local_side_clarification(self.current_node(), &ctx));
			self.side_q_ctx = Some(ctx);
		}
		Some(next)
	}

	/// Toggles inline Answer-Redacted Side Question dock.
	pub fn toggle_side_question(&mut self) {
		self.side_q_open = !self.side_q_open;
		if self.side_q_open && self.side_q_ctx.is_none()
			&& let Some(v) = &self.variant
		{
			let ctx = v.side_question_context(self.revealed_rung, &self.side_q_input);
			self.side_q_ctx = Some(ctx);
		}
	}

	/// Submits a Side Question strictly through [`GeneratedVariant::side_question_context`]
	/// so `model_solution` and `correct_choice_id` can NEVER leak.
	pub fn ask_side_question(&mut self, question: &str, now_ms: i64) -> Option<SideQuestionContext> {
		let q = question.trim();
		self.side_q_input = q.to_owned();
		let variant = self.variant.as_ref()?;
		let ctx = variant.side_question_context(self.revealed_rung, q);
		let reply = build_local_side_clarification(self.current_node(), &ctx);
		if !q.is_empty() {
			let _ = self.store.record_session_event(
				&self.node_id,
				SessionEventKind::SideQuestionAsked {
					variant_id: Some(variant.prompt.variant_id.clone()),
					question:   q.to_owned(),
				},
				&self.device_id,
				now_ms,
			);
		}
		self.side_q_open = true;
		self.side_q_reply = Some(reply);
		self.side_q_ctx = Some(ctx.clone());
		Some(ctx)
	}

	/// Grades the selected choice via `LearnStore::grade_variant_and_record`.
	pub fn submit_answer(&mut self, now_ms: i64) -> Option<GradeOutcome> {
		if self.grade_outcome.is_some() {
			return self.grade_outcome.clone();
		}
		let choice_id = self.selected_choice.clone()?;
		let variant = self.variant.clone()?;
		let trace = self.thinking_trace.trim().to_owned();
		if !trace.is_empty() {
			let _ = self.store.record_session_event(
				&self.node_id,
				SessionEventKind::ThinkingTrace {
					variant_id: Some(variant.prompt.variant_id.clone()),
					text:       trace,
				},
				&self.device_id,
				now_ms,
			);
		}
		match self.store.grade_variant_and_record(
			&variant.committed,
			&choice_id,
			self.revealed_rung,
			self.mode,
			&self.device_id,
			now_ms,
		) {
			Ok((outcome, drafts)) => {
				self.grade_outcome = Some(outcome.clone());
				self.last_error = None;
				self.refresh_from_store(now_ms);
				// Ensure newly generated drafts are visible immediately.
				for d in drafts {
					if d.status == CueDraftStatus::Pending
						&& !self.pending_drafts.iter().any(|p| p.draft_id == d.draft_id)
					{
						self.pending_drafts.push(d);
					}
				}
				Some(outcome)
			},
			Err(err) => {
				self.last_error = Some(err.to_string());
				None
			},
		}
	}

	/// 1-click approval of a gap-triggered cue draft into the FSRS pool.
	pub fn approve_draft(&mut self, draft_id: &str, now_ms: i64) -> bool {
		match self.store.approve_cue_draft(draft_id, now_ms) {
			Ok(_) => {
				self.status_notice = Some(String::from("Карточка добавлена в пул FSRS"));
				self.last_error = None;
				self.refresh_from_store(now_ms);
				true
			},
			Err(err) => {
				self.last_error = Some(err.to_string());
				false
			},
		}
	}

	/// 1-click dismissal of a gap-triggered cue draft.
	pub fn dismiss_draft(&mut self, draft_id: &str, now_ms: i64) -> bool {
		match self.store.dismiss_cue_draft(draft_id, now_ms) {
			Ok(_) => {
				self.status_notice = Some(String::from("Черновик скрыт"));
				self.last_error = None;
				self.refresh_from_store(now_ms);
				true
			},
			Err(err) => {
				self.last_error = Some(err.to_string());
				false
			},
		}
	}

	/// Reveals the current offline FSRS-6 due card answer in `Повтор`.
	pub fn reveal_review(&mut self) {
		if self.due_card.is_some() {
			self.review_revealed = true;
		}
	}

	/// Grades the active due card offline via canonical FSRS-6 (zero LLM!).
	pub fn grade_review(&mut self, rating: Rating, now_ms: i64) -> bool {
		let Some(card) = self.due_card.clone() else {
			return false;
		};
		let elapsed_ms = u64::try_from(self.card_shown_at.elapsed().as_millis()).unwrap_or(0);
		let event = ReviewEvent::graded(
			card.node_id,
			card.cue_id,
			rating,
			now_ms,
			self.device_id.clone(),
			elapsed_ms,
		);
		match self.store.record_review(event) {
			Ok(_) => {
				self.review_revealed = false;
				self.card_shown_at = Instant::now();
				self.status_notice = None;
				self.last_error = None;
				self.refresh_from_store(now_ms);
				true
			},
			Err(err) => {
				self.last_error = Some(err.to_string());
				false
			},
		}
	}

	/// Flags the active due card cue as `Неясно` (`FlagUnclear`) without
	/// modifying its FSRS-6 stability, difficulty, or due interval.
	pub fn flag_review_unclear(&mut self, now_ms: i64) -> bool {
		let Some(card) = self.due_card.clone() else {
			return false;
		};
		let elapsed_ms = u64::try_from(self.card_shown_at.elapsed().as_millis()).unwrap_or(0);
		let event = ReviewEvent::flag_unclear(
			card.node_id,
			card.cue_id,
			now_ms,
			self.device_id.clone(),
			elapsed_ms,
		);
		match self.store.record_review(event) {
			Ok(_) => {
				self.review_revealed = false;
				self.status_notice = Some(String::from(
					"Карточка помечена как «Неясно» — расписание FSRS не изменено",
				));
				self.last_error = None;
				self.refresh_from_store(now_ms);
				true
			},
			Err(err) => {
				self.last_error = Some(err.to_string());
				false
			},
		}
	}

	/// Activates every node in `level` (`0..=8`) into the FSRS `Due` queue.
	pub fn activate_level(&mut self, level: u8, now_ms: i64) -> bool {
		match self.store.activate_level(level, &self.device_id, now_ms) {
			Ok(ids) => {
				let code = find_level(level).map_or("L", |l| l.code.as_str());
				self.status_notice = Some(format!(
					"Уровень {code} активирован ({} тем в пуле FSRS)",
					ids.len()
				));
				self.last_error = None;
				self.refresh_from_store(now_ms);
				true
			},
			Err(err) => {
				self.last_error = Some(err.to_string());
				false
			},
		}
	}

	/// Finds the next level that still has `Available` (unactivated) nodes.
	#[must_use]
	pub fn next_activatable_level(&self) -> Option<u8> {
		self.plan.levels.iter().find_map(|lvl| {
			lvl.nodes
				.iter()
				.any(|n| n.activation == tern_learn::fsrs::ActivationStatus::Available)
				.then_some(lvl.level)
		})
	}

	/// Exports `~/storage/learn/canvas/probability-map.terncanvas` AND builds a
	/// `.stx` snapshot ready to open in a sibling native Tern Canvas block.
	pub fn export_canvas_map(
		&mut self,
		now_ms: i64,
	) -> tern_learn::LearnResult<(CanvasExportReport, Vec<u8>)> {
		let out_path: PathBuf = self
			.store
			.paths()
			.canvas_dir()
			.join("probability-map.terncanvas");
		let report = export_terncanvas(&self.store, &out_path, now_ms)?;
		let stx_val = export_stx_snapshot(&self.store, now_ms)?;
		let stx_bytes = serde_json::to_vec(&stx_val)?;
		Ok((report, stx_bytes))
	}

	/// Summarizes live Learn status for `#widgetbar` and `#tn-drawer`.
	#[must_use]
	pub fn badge_summary(&self) -> LearnBadgeSummary {
		let code = find_level(self.resume.last_level)
			.map(|l| l.code.clone())
			.unwrap_or_else(|| format!("L{}", self.resume.last_level));
		LearnBadgeSummary {
			due_count:       self.due_count,
			reviewed_today:  self.reviewed_today,
			daily_goal:      DEFAULT_DAILY_GOAL,
			next_topic:      self.resume.last_node_title.clone(),
			next_level_code: code,
			pending_drafts:  self.resume.pending_drafts,
			ready:           true,
		}
	}
}

/// Reads live summary directly from `LearnStore::open_default()` (best-effort;
/// never panics when store directory is missing or read-only).
#[cfg(native)]
#[must_use]
pub fn read_default_badge_summary() -> LearnBadgeSummary {
	let Ok(store) = LearnStore::open_default() else {
		return LearnBadgeSummary { daily_goal: DEFAULT_DAILY_GOAL, ..LearnBadgeSummary::default() };
	};
	let now = tern_learn::now_ms();
	let due_count = store.due_cards(now).map(|v| v.len()).unwrap_or(0);
	let reviewed_today = store.reviewed_today_count(now).unwrap_or(0);
	let resume = compute_resume(&store, now).ok();
	let (next_topic, next_level_code, pending_drafts) = match resume {
		Some(r) => {
			let code = find_level(r.last_level)
				.map(|l| l.code.clone())
				.unwrap_or_else(|| format!("L{}", r.last_level));
			(r.last_node_title, code, r.pending_drafts)
		},
		None => (String::from("Ловушка трёх знаменателей"), String::from("L1"), 0),
	};
	LearnBadgeSummary {
		due_count,
		reviewed_today,
		daily_goal: DEFAULT_DAILY_GOAL,
		next_topic,
		next_level_code,
		pending_drafts,
		ready: true,
	}
}

#[cfg(not(native))]
#[must_use]
pub fn read_default_badge_summary() -> LearnBadgeSummary {
	LearnBadgeSummary { daily_goal: 6, ..LearnBadgeSummary::default() }
}
