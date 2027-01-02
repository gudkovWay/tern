//! Native Rust `stencil_ui` Tern Learn block (`Body::Learn`):
//! interactive probability, statistics, and selective-classification study
//! surface with:
//! - Mode 1 (`Разбор`, default): intuition prose, worked example, live
//!   interactive parametric lab (`LabModel` sliders + steppers), collapsible
//!   Python lab with copy button, and voluntary `"Проверить себя (новый вариант)"`
//!   CTA (auto-bumping seed after viewing the worked example).
//! - Mode 2 & 3 (`Предикт` & `Тренировка`): deterministic parametric variants,
//!   4 symmetric choices + first-class `"Не знаю"` (`idk`), `Уверенность`
//!   slider (`0..100%`), thinking trace `FieldHandle` wired on Mobile to
//!   `phone_voice::toggle_for_input` / `release_input`, inline 6-rung Hint
//!   Ladder (`R0–R5`), inline Answer-Redacted Side Question dock
//!   (`"Ключ решения скрыт"`), and gap-triggered FSRS draft cue 1-click
//!   approve/dismiss.
//! - Mode 4 (`Повтор`): 100% zero-LLM offline canonical FSRS-6 review queue
//!   with soft daily goal (`N / 6 сегодня`), `Снова / Трудно / Помню / Легко`
//!   ratings, and non-scheduling `Неясно` (`FlagUnclear`).
//! - Dual EN+RU keyboard shortcuts (NEVER claiming `Tab`), `.terncanvas` +
//!   `.stx` map export into a sibling Canvas block, `#widgetbar` `learn` pill
//!   summary, and mobile `#tn-drawer` badge.

pub mod keymap;
pub mod state;
#[cfg(native)]
pub mod world;

use std::sync::{
	Mutex,
	atomic::{AtomicU64, Ordering},
};

use serde_json::{Value, json};
use stencil_kit::{
	FieldAction, FieldHandle, Segmented, SegmentedAction, Slider, SliderAction, TextField,
	ToastLevel, toast, toast_level,
};
use stencil_ui::{Document, Event, EventKind, NodeId, RetainedComponent, Sheet, Tag, sheet, ui};
use tern_icons::Icon;

use self::{
	keymap::{LearnKeyAction, map_key},
	state::LearnBadgeSummary,
};
#[cfg(native)]
use self::state::{
	LabSliderModel, LearnState, format_redacted_side_prompt, learn_mode_key, next_learn_mode,
	parse_learn_mode,
};
use super::{ShellMode, Tern};
use crate::session::{LearnBlock, file::Where};

const LEARN_SHEET: Sheet = sheet!("../../../styles/learn.css");
const LEARN_PHONE_SHEET: Sheet = sheet!("../../../styles/learn-phone.css");

/// Monotonic revision bumped whenever Learn store state mutates so
/// `#widgetbar`, `#tn-drawer`, and open Learn panes refresh immediately.
static LEARN_REVISION: AtomicU64 = AtomicU64::new(1);

/// Cached badge summary for `#widgetbar` and `#tn-drawer` so 60fps renders
/// never hit SQLite on every frame.
static BADGE_CACHE: Mutex<Option<(u64, web_time::Instant, LearnBadgeSummary)>> = Mutex::new(None);

/// Current Learn revision counter (used by `#widgetbar` `Drawn` cache).
#[must_use]
pub fn revision() -> u64 {
	LEARN_REVISION.load(Ordering::Relaxed)
}

/// Invalidates cached badge summary and bumps [`revision`].
pub fn bump_revision() {
	LEARN_REVISION.fetch_add(1, Ordering::Relaxed);
	if let Ok(mut guard) = BADGE_CACHE.lock() {
		*guard = None;
	}
}

/// Updates the cached badge summary directly from a live [`LearnState`].
#[cfg(native)]
fn cache_summary_from(state: &LearnState) {
	let rev = LEARN_REVISION.fetch_add(1, Ordering::Relaxed) + 1;
	let summary = state.badge_summary();
	if let Ok(mut guard) = BADGE_CACHE.lock() {
		*guard = Some((rev, web_time::Instant::now(), summary));
	}
}

/// Returns the current badge summary for `#widgetbar` `learn` pill and mobile
/// `#tn-drawer`, refreshing from disk at most once per 5s or after a mutation.
#[must_use]
pub fn widget_summary() -> LearnBadgeSummary {
	let rev = revision();
	if let Ok(guard) = BADGE_CACHE.lock()
		&& let Some((cached_rev, at, ref summary)) = *guard
		&& cached_rev == rev
		&& at.elapsed() < std::time::Duration::from_secs(5)
	{
		return summary.clone();
	}
	let fresh = state::read_default_badge_summary();
	if let Ok(mut guard) = BADGE_CACHE.lock() {
		*guard = Some((rev, web_time::Instant::now(), fresh.clone()));
	}
	fresh
}

/// Compact badge text shown beside `Учёба` in mobile `#tn-drawer`.
#[must_use]
pub fn drawer_badge_text() -> String {
	let s = widget_summary();
	if !s.ready {
		return String::new();
	}
	if s.due_count > 0 {
		format!("{} к повтору", s.due_count)
	} else if s.reviewed_today > 0 {
		format!("{}/{}", s.reviewed_today, s.daily_goal)
	} else {
		String::new()
	}
}

/// Opens (or focuses an existing) Tern Learn block on the current host.
pub fn open(app: &mut Tern) {
	if app.session.open_or_focus_learn(Where::Default).is_some() {
		app.render();
	}
}

/// Opens a Tern Learn block on `node_id` and `mode` (or updates the focused
/// existing Learn block).
pub fn open_node(app: &mut Tern, node_id: &str, mode: &str) {
	let host = app.session.current_host();
	let block = LearnBlock::for_node(node_id, mode);
	if let Some(existing) = app
		.session
		.panes
		.iter()
		.find(|p| crate::session::hosts::host_of(p.id) == host && p.is_learn())
		.map(|p| p.id)
	{
		app.session.focus(existing);
		app.session.update_learn(existing, |b| {
			b.node_id = block.node_id.clone();
			b.mode = block.mode.clone();
		});
		#[cfg(native)]
		if let Some(view) = app.stage.registered_mut::<LearnView>(existing)
			&& let Some(st) = view.state.as_mut()
		{
			let now = tern_learn::now_ms();
			st.select_node(node_id, now);
			st.set_mode(parse_learn_mode(mode), now);
			cache_summary_from(st);
		}
		app.render();
		return;
	}
	if app.session.open_learn(host, block, Where::Default).is_some() {
		app.render();
	}
}

/// Stage provider hook (registered in `view/block.rs`).
pub(in crate::view) fn sync_provider(_app: &mut Tern) {}

/// Stage block factory registration (`Body::Learn`).
pub(in crate::view) static FACTORY: super::block::Factory = super::block::Factory {
	accepts: |_, pane| pane.is_learn(),
	prepare: Some(|app, _| {
		#[cfg(native)]
		let paths = resolve_paths_for_app(app);
		#[cfg(not(native))]
		let paths: Option<()> = {
			let _ = app;
			None
		};
		let device = if super::phone::on(app) {
			String::from("mobile")
		} else {
			String::from("desktop")
		};
		Box::new((paths, device)) as Box<dyn std::any::Any>
	}),
	mount:   |mut cx| {
		cx.chrome(Icon::Brain, "learn");
		#[cfg(native)]
		let (paths, device): (Option<tern_learn::LearnPaths>, String) = cx.prepared();
		#[cfg(not(native))]
		let (_paths, device): (Option<()>, String) = cx.prepared();
		let block = cx.pane.learn().cloned().unwrap_or_default();
		Box::new(mount(
			cx.ui,
			cx.slots.body,
			cx.pane.id,
			&block,
			#[cfg(native)]
			paths,
			device,
		))
	},
	sync:    Some(sync),
	detach:  Some(detach),
	focus:   Some(|app, id| {
		super::block::take_keys(app, id, LearnView::holds_focus, LearnView::focus);
	}),
	fit:     None,
	head:    None,
	phone:   Some((phone_crumbs, phone_pop)),
};

#[cfg(native)]
fn resolve_paths_for_app(app: &Tern) -> Option<tern_learn::LearnPaths> {
	// Explicit env override always wins (CLI tests / custom user data dir).
	if std::env::var_os(tern_learn::LEARN_DIR_ENV).is_some() {
		return None;
	}
	// Ephemeral headless runs (`tern shot` goldens, unit tests) use an isolated
	// scratch directory so they NEVER mutate the owner's real store and stay
	// 100% deterministic across runs.
	if app.session.ephemeral() {
		let base = std::env::temp_dir().join(format!("tern-learn-ephemeral-{}", std::process::id()));
		return Some(tern_learn::LearnPaths::from_roots(
			base.join("data"),
			base.join("exports"),
		));
	}
	None
}

/// Mounted Learn block state stored in `Stage`.
pub struct LearnView {
	/// Pane identifier in the session.
	pub id:    u64,
	/// Root DOM node of the mounted `LearnPane`.
	pub root:  NodeId,
	/// Native interactive learning engine state.
	#[cfg(native)]
	pub state: Option<LearnState>,
	/// Store initialization error, if any.
	pub error: Option<String>,
}

impl LearnView {
	/// Whether keyboard focus is currently inside this Learn block.
	pub fn holds_focus(&self, ui: &Document) -> bool {
		ui.focused()
			.is_some_and(|f| f == self.root || ui.ancestors(f).any(|a| a == self.root))
	}

	/// Focuses the Learn block's root keyboard surface.
	pub fn focus(&self, ui: &mut Document) {
		ui.focus(self.root);
	}

	/// Returns the thinking trace `<input>` node if currently mounted.
	pub fn thinking_input(&self, ui: &Document) -> Option<NodeId> {
		ui.component_state::<LearnPane>(self.root)
			.and_then(|s| s.thinking_field)
			.map(|f| f.input)
	}
}

fn mount(
	ui: &mut Document,
	body: NodeId,
	id: u64,
	block: &LearnBlock,
	#[cfg(native)] paths: Option<tern_learn::LearnPaths>,
	device_id: String,
) -> LearnView {
	#[cfg(native)]
	let (state, error) = match LearnState::open(
		paths,
		(!block.node_id.is_empty()).then_some(block.node_id.as_str()),
		(!block.mode.is_empty()).then_some(block.mode.as_str()),
		(!block.practice_mode.is_empty()).then_some(block.practice_mode.as_str()),
		block.seed,
		device_id,
	) {
		Ok(st) => {
			cache_summary_from(&st);
			(Some(st), None)
		},
		Err(err) => (None, Some(err.to_string())),
	};
	#[cfg(not(native))]
	let error: Option<String> = {
		let _ = (block, device_id);
		None
	};

	let props = build_props(
		id,
		#[cfg(native)]
		state.as_ref(),
		error.as_deref(),
	);
	let root = ui.mount_component::<LearnPane>(body, props);
	ui.on(root, EventKind::KeyDown, move |doc, ev| on_key_doc(doc, root, id, ev));

	LearnView {
		id,
		root,
		#[cfg(native)]
		state,
		error,
	}
}

fn sync(app: &mut Tern, id: u64) {
	let Some(view) = app.stage.registered::<LearnView>(id) else {
		return;
	};
	let root = view.root;
	let props = build_props(
		id,
		#[cfg(native)]
		view.state.as_ref(),
		view.error.as_deref(),
	);
	app.ui.patch_component::<LearnPane>(root, props);
}

fn detach(app: &mut Tern, id: u64) {
	let input = app
		.stage
		.registered::<LearnView>(id)
		.and_then(|v| v.thinking_input(&app.ui));
	if let Some(node) = input {
		#[cfg(native)]
		super::phone_voice::release_input(app, node);
	}
}

/// Phone back/breadcrumbs: when the inline `Уровни (L0–L8)` list is open,
/// the phone top bar Back button closes it cleanly.
fn phone_crumbs(app: &Tern, id: u64) -> Vec<super::phone_nav::Crumb> {
	#[cfg(native)]
	{
		if app
			.stage
			.registered::<LearnView>(id)
			.and_then(|v| v.state.as_ref())
			.is_some_and(|s| s.levels_open)
		{
			return vec![super::phone_nav::Crumb { label: String::from("Учёба") }];
		}
	}
	#[cfg(not(native))]
	let _ = (app, id);
	Vec::new()
}

fn phone_pop(app: &mut Tern, id: u64, _levels: usize) {
	#[cfg(native)]
	if let Some(view) = app.stage.registered_mut::<LearnView>(id)
		&& let Some(st) = view.state.as_mut()
		&& st.levels_open
	{
		st.levels_open = false;
		app.render();
	}
	#[cfg(not(native))]
	let _ = (app, id);
}

/// Machine-readable snapshot for `tern read` and automation tests.
pub fn read(app: &Tern, id: u64) -> Value {
	#[cfg(native)]
	if let Some(view) = app.stage.registered::<LearnView>(id)
		&& let Some(st) = view.state.as_ref()
	{
		return json!({
			"node_id": st.node_id,
			"title": st.current_node().title,
			"breadcrumb": st.breadcrumb(),
			"mode": learn_mode_key(st.mode),
			"practice_mode": st.practice_mode.as_str(),
			"seed": st.seed,
			"due_count": st.due_count,
			"reviewed_today": st.reviewed_today,
			"daily_goal": tern_learn::DEFAULT_DAILY_GOAL,
			"levels_open": st.levels_open,
			"side_question_open": st.side_q_open,
			"revealed_rung": st.revealed_rung,
			"review_revealed": st.review_revealed,
			"lab_primary": st.lab_eval.primary_format,
		});
	}
	let _ = (app, id);
	json!({ "title": crate::session::learn::TITLE, "native": cfg!(native) })
}

// ============================================================================
// RetainedComponent View Model (`LearnProps` & `LearnAction`)
// ============================================================================

#[derive(Clone, Debug, PartialEq)]
struct LevelRowProp {
	level:         u8,
	code:          String,
	title:         String,
	visited:       usize,
	total:         usize,
	has_available: bool,
	nodes:         Vec<LevelNodeProp>,
}

#[derive(Clone, Debug, PartialEq)]
struct LevelNodeProp {
	id:           String,
	title:        String,
	status_label: &'static str,
	status_key:   &'static str,
	is_active:    bool,
	is_due:       bool,
}

#[derive(Clone, Debug, PartialEq)]
struct LabMetricProp {
	key:       String,
	label:     String,
	formatted: String,
	primary:   bool,
}

#[derive(Clone, Debug, PartialEq)]
struct ChoiceProp {
	id:           String,
	key_cap:      String,
	label:        String,
	is_idk:       bool,
	selected:     bool,
	correct_mark: bool,
	wrong_mark:   bool,
}

#[derive(Clone, Debug, PartialEq)]
struct HintRowProp {
	rung:  u8,
	title: String,
	text:  String,
}

#[derive(Clone, Debug, PartialEq)]
struct DraftCueProp {
	draft_id:     String,
	prompt:       String,
	answer_lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct ReviewCardProp {
	level_code:   String,
	node_title:   String,
	prompt:       String,
	answer_lines: Vec<String>,
	revealed:     bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct LearnProps {
	id:                u64,
	native:            bool,
	error:             Option<String>,
	notice:            Option<String>,
	breadcrumb:        String,
	mode_key:          String,
	mode_review_label: String,
	levels_open:       bool,
	levels:            Vec<LevelRowProp>,

	// Current topic info
	node_id:          String,
	node_title:       String,
	domain_twin:      String,
	status_label:     &'static str,
	status_key:       &'static str,
	intuition:        Vec<String>,
	worked_example:   String,

	// Mode 1: Interactive parametric lab + Python lab
	lab_title:          String,
	lab_formula:        String,
	lab_sliders:        Vec<LabSliderModel>,
	lab_metrics:        Vec<LabMetricProp>,
	lab_interpretation: String,
	python_open:        bool,
	python_code:        String,

	// Mode 2 & 3: Predict & Practice
	practice_mode_key:  String,
	variant_id:         String,
	variant_seed:       u64,
	variant_stem:       String,
	variant_params:     Vec<(String, String)>,
	choices:            Vec<ChoiceProp>,
	has_selection:      bool,
	confidence_step:    usize,
	thinking_trace:     String,
	thinking_key:       String,
	revealed_hints:     Vec<HintRowProp>,
	next_hint_rung:     Option<u8>,
	graded:             bool,
	grade_correct:      bool,
	grade_idk:          bool,
	grade_feedback:     String,
	grade_solution:     String,
	pending_drafts:     Vec<DraftCueProp>,
	side_q_open:        bool,
	side_q_input:       String,
	side_q_reply:       Option<String>,
	side_q_has_ctx:     bool,

	// Mode 4: Offline FSRS-6 Review
	due_count:        usize,
	reviewed_today:   usize,
	daily_goal:       usize,
	review_card:      Option<ReviewCardProp>,
	next_unlock_lvl:  Option<(u8, String)>,
}

#[derive(Clone, Debug)]
enum LearnAction {
	ToggleLevels,
	ExportMap,
	SelectMode(String),
	SelectNode(String),
	ActivateLevel(u8),
	LabSliderInput { key: String, step: usize },
	LabStep { key: String, delta: isize },
	LabReset,
	TogglePython,
	CopyPython,
	StartCheckFromRazbor,
	SelectPracticeMode(String),
	NextVariant,
	PickChoice(String),
	ConfidenceStep(usize),
	ThinkingInput(String),
	ThinkingVoiceToggle,
	SubmitAnswer,
	NextHint,
	ToggleSideQuestion,
	SideQuestionInput(String),
	SubmitSideQuestion,
	CopySidePrompt,
	ApproveDraft(String),
	DismissDraft(String),
	RevealReview,
	GradeReview(u8),
	FlagReviewUnclear,
	JumpToRazbor,
}

#[cfg(native)]
fn build_props(id: u64, state: Option<&LearnState>, error: Option<&str>) -> LearnProps {
	let Some(st) = state else {
		return LearnProps {
			id,
			native: true,
			error: error.map(str::to_owned),
			breadcrumb: String::from("Учёба"),
			mode_key: String::from("razbor"),
			mode_review_label: String::from("Повтор"),
			..LearnProps::default()
		};
	};

	let node = st.current_node();
	let node_plan_status = st
		.plan
		.levels
		.iter()
		.flat_map(|l| &l.nodes)
		.find(|n| n.node_id == st.node_id)
		.map(|n| n.status)
		.unwrap_or(tern_learn::plan::NodeProgressStatus::Current);
	let (status_label, status_key) = progress_badge(node_plan_status);

	let levels_prop: Vec<LevelRowProp> = st
		.plan
		.levels
		.iter()
		.map(|lvl| {
			let has_available = lvl
				.nodes
				.iter()
				.any(|n| n.activation == tern_learn::fsrs::ActivationStatus::Available);
			let nodes = lvl
				.nodes
				.iter()
				.map(|n| {
					let (lbl, key) = progress_badge(n.status);
					LevelNodeProp {
						id:           n.node_id.clone(),
						title:        n.title.clone(),
						status_label: lbl,
						status_key:   key,
						is_active:    n.node_id == st.node_id,
						is_due:       n.is_due,
					}
				})
				.collect();
			LevelRowProp {
				level: lvl.level,
				code: lvl.code.clone(),
				title: lvl.title.clone(),
				visited: lvl.visited,
				total: lvl.total,
				has_available,
				nodes,
			}
		})
		.collect();

	let lab_metrics: Vec<LabMetricProp> = st
		.lab_eval
		.metrics
		.iter()
		.enumerate()
		.map(|(i, m)| LabMetricProp {
			key:       m.key.clone(),
			label:     m.label.clone(),
			formatted: m.formatted.clone(),
			primary:   i == 0,
		})
		.collect();

	let (variant_id, variant_seed, variant_stem, variant_params, choices, revealed_hints, next_hint_rung) =
		if let Some(v) = &st.variant {
			let params: Vec<(String, String)> = v
				.prompt
				.parameters
				.iter()
				.map(|p| {
					let val = if p.unit.is_empty() {
						format!("{:.3}", p.value)
							.trim_end_matches('0')
							.trim_end_matches('.')
							.to_owned()
					} else if p.unit == "%" && p.value <= 1.0 && p.value >= 0.0 {
						format!("{:.1}%", p.value * 100.0)
					} else {
						format!("{} {}", p.value, p.unit)
					};
					(p.label.clone(), val)
				})
				.collect();

			let choices: Vec<ChoiceProp> = v
				.prompt
				.choices
				.iter()
				.enumerate()
				.map(|(idx, c)| {
					let is_idk = c.id == tern_learn::variant::IDK_CHOICE_ID;
					let key_cap = if is_idk {
						String::from("0")
					} else {
						(idx + 1).to_string()
					};
					let selected = st.selected_choice.as_deref() == Some(c.id.as_str());
					let (correct_mark, wrong_mark) = match &st.grade_outcome {
						Some(out) => (
							out.correct_choice_id == c.id,
							selected && !out.is_correct && !out.is_idk,
						),
						None => (false, false),
					};
					ChoiceProp {
						id: c.id.clone(),
						key_cap,
						label: c.label.clone(),
						is_idk,
						selected,
						correct_mark,
						wrong_mark,
					}
				})
				.collect();

			let hints: Vec<HintRowProp> = match st.revealed_rung {
				Some(max_r) => (0..=max_r.min(5))
					.filter_map(|r| v.hint(r))
					.map(|h| HintRowProp {
						rung:  h.rung,
						title: h.title.clone(),
						text:  h.text.clone(),
					})
					.collect(),
				None => Vec::new(),
			};

			let next_hint = match st.revealed_rung {
				None => Some(0),
				Some(r) if r < 5 => Some(r + 1),
				Some(_) => None,
			};

			(
				v.prompt.variant_id.clone(),
				v.prompt.seed,
				v.prompt.stem.clone(),
				params,
				choices,
				hints,
				next_hint,
			)
		} else {
			(String::new(), st.seed, String::new(), Vec::new(), Vec::new(), Vec::new(), Some(0))
		};

	let (graded, grade_correct, grade_idk, grade_feedback, grade_solution) = match &st.grade_outcome {
		Some(out) => (
			true,
			out.is_correct,
			out.is_idk,
			out.feedback.clone(),
			out.model_solution.clone(),
		),
		None => (false, false, false, String::new(), String::new()),
	};

	let pending_drafts: Vec<DraftCueProp> = st
		.pending_drafts
		.iter()
		.map(|d| DraftCueProp {
			draft_id:     d.draft_id.clone(),
			prompt:       d.prompt.clone(),
			answer_lines: d.answer_lines.clone(),
		})
		.collect();

	let review_card = st.due_card.as_ref().map(|c| {
		let code = tern_learn::curriculum::find_level(c.level)
			.map(|l| l.code.clone())
			.unwrap_or_else(|| format!("L{}", c.level));
		ReviewCardProp {
			level_code:   code,
			node_title:   c.node_title.clone(),
			prompt:       c.prompt.clone(),
			answer_lines: c.answer_lines.clone(),
			revealed:     st.review_revealed,
		}
	});

	let next_unlock_lvl = st.next_activatable_level().map(|lvl| {
		let code = tern_learn::curriculum::find_level(lvl)
			.map(|l| l.code.clone())
			.unwrap_or_else(|| format!("L{lvl}"));
		(lvl, code)
	});

	let mode_review_label = if st.due_count > 0 {
		format!("Повтор · {}", st.due_count)
	} else {
		String::from("Повтор")
	};

	LearnProps {
		id,
		native: true,
		error: st.last_error.clone().or_else(|| error.map(str::to_owned)),
		notice: st.status_notice.clone(),
		breadcrumb: st.breadcrumb(),
		mode_key: learn_mode_key(st.mode).to_owned(),
		mode_review_label,
		levels_open: st.levels_open,
		levels: levels_prop,
		node_id: st.node_id.clone(),
		node_title: node.title.clone(),
		domain_twin: tern_learn::DOMAIN_TWIN_TITLE.to_owned(),
		status_label,
		status_key,
		intuition: node.intuition.clone(),
		worked_example: node.worked_example.clone(),
		lab_title: node.lab_model.title.clone(),
		lab_formula: node.lab_model.formula.clone(),
		lab_sliders: st.lab_sliders(),
		lab_metrics,
		lab_interpretation: st.lab_eval.interpretation.clone(),
		python_open: st.python_open,
		python_code: node.python_lab.clone(),
		practice_mode_key: st.practice_mode.as_str().to_owned(),
		variant_id: variant_id.clone(),
		variant_seed,
		variant_stem,
		variant_params,
		choices,
		has_selection: st.selected_choice.is_some(),
		confidence_step: usize::from(st.confidence / 10).min(10),
		thinking_trace: st.thinking_trace.clone(),
		thinking_key: format!("{}:{}:{}", st.node_id, variant_id, st.seed),
		revealed_hints,
		next_hint_rung,
		graded,
		grade_correct,
		grade_idk,
		grade_feedback,
		grade_solution,
		pending_drafts,
		side_q_open: st.side_q_open,
		side_q_input: st.side_q_input.clone(),
		side_q_reply: st.side_q_reply.clone(),
		side_q_has_ctx: st.side_q_ctx.is_some(),
		due_count: st.due_count,
		reviewed_today: st.reviewed_today,
		daily_goal: tern_learn::DEFAULT_DAILY_GOAL,
		review_card,
		next_unlock_lvl,
	}
}

#[cfg(not(native))]
fn build_props(id: u64, error: Option<&str>) -> LearnProps {
	LearnProps {
		id,
		native: false,
		error: error.map(str::to_owned),
		breadcrumb: String::from("Учёба"),
		mode_key: String::from("razbor"),
		mode_review_label: String::from("Повтор"),
		..LearnProps::default()
	}
}

#[cfg(native)]
const fn progress_badge(
	status: tern_learn::plan::NodeProgressStatus,
) -> (&'static str, &'static str) {
	match status {
		tern_learn::plan::NodeProgressStatus::Visited => ("Пройден", "visited"),
		tern_learn::plan::NodeProgressStatus::Current => ("Текущий", "current"),
		tern_learn::plan::NodeProgressStatus::Upcoming => ("Далее", "upcoming"),
	}
}

fn confidence_steps() -> Vec<String> {
	(0..=10).map(|i| format!("{}%", i * 10)).collect()
}

struct LearnPaneState {
	props:          LearnProps,
	thinking_field: Option<FieldHandle>,
	wired_blur_for: Option<NodeId>,
}

struct LearnPane;

impl RetainedComponent for LearnPane {
	type Action = LearnAction;
	type Props<'a> = LearnProps;
	type State = LearnPaneState;

	const SHEET: Option<(&'static str, &'static Sheet)> = Some(("tn-learn", &LEARN_SHEET));
	const SKINS: &'static [Sheet] = &[LEARN_PHONE_SHEET];

	fn mount(doc: &mut Document, parent: NodeId, props: LearnProps) -> (NodeId, LearnPaneState) {
		let root = doc.create(Tag::Div);
		doc.append(parent, root);
		(root, LearnPaneState { props, thinking_field: None, wired_blur_for: None })
	}

	fn patch(_doc: &mut Document, _root: NodeId, state: &mut LearnPaneState, props: LearnProps) {
		state.props = props;
	}

	fn render(doc: &mut Document, root: NodeId, state: &mut LearnPaneState) {
		let p = &state.props;
		let is_phone = doc
			.use_context::<ShellMode>(root)
			.is_some_and(|mode| mode.phone);
		let is_razbor = p.mode_key == "razbor";
		let is_predict = p.mode_key == "predict";
		let is_practice = p.mode_key == "practice";
		let is_review = p.mode_key == "review";
		let show_variant = is_predict || is_practice;
		let mut thinking_node = None;

		let goal_pct = if p.daily_goal == 0 {
			0.0
		} else {
			((p.reviewed_today as f32) / (p.daily_goal as f32)).clamp(0.0, 1.0)
		};

		let next_hint_label = match p.next_hint_rung {
			Some(r) => format!("Подсказка R{r} ({}/6)", usize::from(r) + 1),
			None => String::from("Все подсказки (6/6)"),
		};

		ui!(patch doc, root =>
			<div class="tn-learn" tabindex="0" role="region" aria-label="Tern Learn · Учёба"
				data-mode={p.mode_key.as_str()}>
				if !p.native {
					<div class="ln-fallback">
						<div class="ln-fallback-t">"Tern Learn"</div>
						<p class="ln-fallback-s">
							"Интерактивный тренажёр, параметрические лаборатории и офлайн-очередь FSRS-6 работают в нативных сборках Tern (Desktop и Android)."
						</p>
					</div>
				} else {
					<header class="ln-head">
						<div class="ln-head-top">
							<div class="ln-crumb">
								<span class="ln-ico" aria-hidden="true"><i:brain/></span>
								<span class="ln-crumb-t">{p.breadcrumb.as_str()}</span>
							</div>
							<div class="ln-head-acts">
								<button class="ln-btn" class:on={p.levels_open} type="button"
									on:click={LearnAction::ToggleLevels}>
									<i:layers/><span>"Уровни (L0–L8)"</span>
								</button>
								<button class="ln-btn" type="button"
									on:click={LearnAction::ExportMap}>
									<i:map/><span>"Карта"</span>
								</button>
							</div>
						</div>
						<div class="ln-head-modes">
							<Segmented class="ln-modes mode-seg" aria-label="Режим обучения"
								on:action={|doc, node, act: &SegmentedAction| {
									let SegmentedAction::Select(val) = act;
									doc.emit(node, LearnAction::SelectMode(val.clone()));
									true
								}}
								props={Segmented::default()
									.option("razbor", "Разбор")
									.option("predict", "Предикт")
									.option("practice", "Тренировка")
									.option("review", p.mode_review_label.as_str())
									.value(p.mode_key.as_str())}/>
						</div>
					</header>

					<div class="ln-scroll">
						<div class="ln-col">
							if let Some(err) = &p.error {
								<div class="ln-banner ln-banner-bad" role="alert">{err.as_str()}</div>
							}
							if let Some(note) = &p.notice {
								<div class="ln-banner ln-banner-ok" role="status">{note.as_str()}</div>
							}

							if p.levels_open {
								<section class="ln-levels" aria-label="Уровни программы">
									<div class="ln-sec-head">
										<span class="ln-sec-t">"Уровни программы (L0–L8)"</span>
										<button class="ln-btn ln-btn-quiet" type="button"
											on:click={LearnAction::ToggleLevels}>"Свернуть"</button>
									</div>
									for lvl in &p.levels, key = lvl.level {
										<div class="ln-lvl-group">
											<div class="ln-lvl-head">
												<span class="ln-lvl-code">{lvl.code.as_str()}</span>
												<span class="ln-lvl-name">{lvl.title.as_str()}</span>
												<span class="ln-lvl-count">
													{format!("{}/{}", lvl.visited, lvl.total)}
												</span>
												if lvl.has_available {
													<button class="ln-btn ln-btn-sm" type="button"
														on:click={LearnAction::ActivateLevel(lvl.level)}>
														"Активировать уровень"
													</button>
												}
											</div>
											<div class="ln-lvl-nodes">
												for n in &lvl.nodes, key = n.id.clone() {
													<button class="ln-node-row"
														class:cur={n.is_active}
														type="button"
														on:click={LearnAction::SelectNode(n.id.clone())}>
														<span class="ln-node-t">{n.title.as_str()}</span>
														<span class="ln-node-meta">
															if n.is_due {
																<span class="ln-due-tag">"К повтору"</span>
															}
															<span class="ln-status" data-status={n.status_key}>
																{n.status_label}
															</span>
														</span>
													</button>
												}
											</div>
										</div>
									}
								</section>
							}

							if is_razbor {
								<section class="ln-section">
									<div class="ln-topic-head">
										<h1 class="ln-h1">{p.node_title.as_str()}</h1>
										<span class="ln-status" data-status={p.status_key}>
											{p.status_label}
										</span>
									</div>
									<div class="ln-sub">{p.domain_twin.as_str()}</div>
									<div class="ln-prose">
										for (idx, para) in p.intuition.iter().enumerate(), key = idx {
											<p class="ln-p">{para.as_str()}</p>
										}
									</div>
								</section>

								<section class="ln-section">
									<div class="ln-sec-head">
										<span class="ln-sec-t">"Разобранный пример"</span>
									</div>
									<div class="ln-worked">{p.worked_example.as_str()}</div>
								</section>

								<section class="ln-section">
									<div class="ln-sec-head">
										<div class="ln-lab-title-col">
											<span class="ln-sec-t">{p.lab_title.as_str()}</span>
											<code class="ln-formula">{p.lab_formula.as_str()}</code>
										</div>
										<button class="ln-btn ln-btn-quiet" type="button"
											on:click={LearnAction::LabReset}>"Сброс"</button>
									</div>

									<div class="ln-lab-sliders">
										for slider in &p.lab_sliders, key = format!("{}:{}", p.node_id, slider.key) {
											<div class="ln-param-row">
												<div class="ln-param-head">
													<span class="ln-param-lbl">{slider.label.as_str()}</span>
													<div class="ln-param-steppers">
														<button class="ln-step-btn" type="button"
															aria-label="Уменьшить"
															on:click={LearnAction::LabStep { key: slider.key.clone(), delta: -1 }}>"−"</button>
														<span class="ln-param-val">{slider.formatted.as_str()}</span>
														<button class="ln-step-btn" type="button"
															aria-label="Увеличить"
															on:click={LearnAction::LabStep { key: slider.key.clone(), delta: 1 }}>"+"</button>
													</div>
												</div>
												<Slider class="ln-slider"
													on:action={{
														let k = slider.key.clone();
														move |doc, node, act: &SliderAction| {
															let step = match *act {
																SliderAction::Input(i) | SliderAction::Commit(i) => i,
															};
															doc.emit(node, LearnAction::LabSliderInput { key: k.clone(), step });
															true
														}
													}}
													props={Slider::new(
														slider.label.clone(),
														vec![String::new(); slider.steps.len()],
													)
													.values(slider.steps.clone())
													.value(slider.step_index)}/>
											</div>
										}
									</div>

									<div class="ln-metrics">
										for m in &p.lab_metrics, key = m.key.clone() {
											<div class="ln-metric" class:primary={m.primary}>
												<span class="ln-metric-lbl">{m.label.as_str()}</span>
												<span class="ln-metric-val">{m.formatted.as_str()}</span>
											</div>
										}
									</div>
									<p class="ln-interp">{p.lab_interpretation.as_str()}</p>
								</section>

								<section class="ln-section">
									<div class="ln-sec-head">
										<button class="ln-btn ln-btn-quiet" type="button"
											on:click={LearnAction::TogglePython}>
											<i:code/>
											<span>{if p.python_open { "Скрыть Python-лабораторию" } else { "Python-лаборатория" }}</span>
										</button>
										<button class="ln-btn ln-btn-quiet" type="button"
											on:click={LearnAction::CopyPython}>
											<i:copy/><span>"Копировать"</span>
										</button>
									</div>
									if p.python_open {
										<pre class="ln-code">{p.python_code.as_str()}</pre>
									}
								</section>

								<div class="ln-cta-bar">
									<button class="ln-btn-primary" type="button"
										on:click={LearnAction::StartCheckFromRazbor}>
										<span>"Проверить себя (новый вариант)"</span>
									</button>
									<span class="ln-cta-note">
										"Сгенерирует свежие числа, не повторяя разобранный пример"
									</span>
								</div>
							}

							if show_variant {
								<section class="ln-section">
									<div class="ln-var-top">
										if is_practice {
											<div class="ln-pmode-row" role="group" aria-label="Формат тренировки">
												for (pm_key, pm_lbl) in [
													("recall", "Вспоминание"),
													("discrimination", "Различение"),
													("composition", "Композиция"),
													("reverse", "Обратная"),
												], key = pm_key {
													<button class="ln-mode-chip"
														class:on={p.practice_mode_key == pm_key}
														type="button"
														on:click={LearnAction::SelectPracticeMode(pm_key.to_owned())}>
														{pm_lbl}
													</button>
												}
											</div>
										} else {
											<span class="ln-sec-t">"Предикт до разбора"</span>
										}
										<div class="ln-var-meta">
											<span class="ln-seed">{format!("Вариант #{}", p.variant_seed)}</span>
											<button class="ln-btn ln-btn-quiet" type="button"
												on:click={LearnAction::NextVariant}>
												<i:refresh/><span>"Новый вариант"</span>
											</button>
										</div>
									</div>

									<p class="ln-stem">{p.variant_stem.as_str()}</p>

									if !p.variant_params.is_empty() {
										<div class="ln-param-chips">
											for (lbl, val) in &p.variant_params, key = lbl.clone() {
												<span class="ln-data-chip">
													<span class="ln-data-k">{lbl.as_str()}</span>
													<span class="ln-data-v">{val.as_str()}</span>
												</span>
											}
										</div>
									}

									<div class="ln-choices" role="radiogroup" aria-label="Варианты ответа">
										for ch in &p.choices, key = ch.id.clone() {
											<button class="ln-choice"
												class:sel={ch.selected}
												class:idk={ch.is_idk}
												class:ok={ch.correct_mark}
												class:bad={ch.wrong_mark}
												type="button"
												on:click={LearnAction::PickChoice(ch.id.clone())}>
												<span class="ln-choice-key">{ch.key_cap.as_str()}</span>
												<span class="ln-choice-lbl">{ch.label.as_str()}</span>
											</button>
										}
									</div>
								</section>

								<section class="ln-section ln-attempt-controls">
									<div class="ln-conf-row">
										<span class="ln-field-lbl">"Уверенность"</span>
										<Slider class="ln-slider ln-conf-slider"
											on:action={|doc, node, act: &SliderAction| {
												let step = match *act {
													SliderAction::Input(i) | SliderAction::Commit(i) => i,
												};
												doc.emit(node, LearnAction::ConfidenceStep(step));
												true
											}}
											props={Slider::new("Уверенность", confidence_steps())
												.value(p.confidence_step)}/>
									</div>

									<div class="ln-trace-row">
										<span class="ln-field-lbl">"Твоя мысль"</span>
										<div class="ln-trace-bar">
											<TextField ref={&mut thinking_node} class="ln-trace-fld"
												on:action={|doc, node, act: &FieldAction| {
													if let FieldAction::Input(text) = act {
														doc.emit(node, LearnAction::ThinkingInput(text.clone()));
														return true;
													}
													false
												}}
												props={TextField::default()
													.key(p.thinking_key.as_str())
													.value(p.thinking_trace.as_str())
													.placeholder("Коротко запиши ход мысли или надиктуй (необязательно)…")
													.label("Твоя мысль")
													.spellcheck(true)
													.clearable(true)}/>
											<button class="ln-mic-btn" type="button"
												aria-label="Голосовой ввод GigaAM в черновик"
												title="Голосовой ввод GigaAM"
												on:click={LearnAction::ThinkingVoiceToggle}>
												<i:mic/>
												if is_phone {
													<span>"Голос"</span>
												}
											</button>
										</div>
									</div>

									<div class="ln-act-row">
										if !p.graded {
											<button class="ln-btn-primary" type="button"
												disabled={!p.has_selection}
												on:click={LearnAction::SubmitAnswer}>
												"Проверить ответ"
											</button>
										} else {
											<button class="ln-btn-primary" type="button"
												on:click={LearnAction::NextVariant}>
												"Следующий вариант"
											</button>
										}
										<button class="ln-btn" type="button"
											disabled={p.next_hint_rung.is_none()}
											on:click={LearnAction::NextHint}>
											{next_hint_label.as_str()}
										</button>
										<button class="ln-btn" class:on={p.side_q_open} type="button"
											on:click={LearnAction::ToggleSideQuestion}>
											<i:help/><span>"Вопрос"</span>
										</button>
									</div>
								</section>

								if !p.revealed_hints.is_empty() {
									<section class="ln-section ln-hints" aria-label="Лестница подсказок">
										<div class="ln-sec-head">
											<span class="ln-sec-t">
												{format!("Подсказки · шаг {} из 6", p.revealed_hints.len())}
											</span>
										</div>
										for h in &p.revealed_hints, key = h.rung {
											<div class="ln-hint-row">
												<span class="ln-hint-tag">
													{h.title.as_str()}
												</span>
												<p class="ln-hint-tx">{h.text.as_str()}</p>
											</div>
										}
									</section>
								}

								if p.side_q_open {
									<section class="ln-section ln-side" aria-label="Вопрос без спойлера">
										<div class="ln-sec-head">
											<span class="ln-sec-t">"Вопрос по теме"</span>
											<span class="ln-redact-badge">"Ключ решения скрыт"</span>
										</div>
										<div class="ln-side-bar">
											<TextField class="ln-side-fld"
												on:action={|doc, node, act: &FieldAction| {
													match act {
														FieldAction::Input(text) => {
															doc.emit(node, LearnAction::SideQuestionInput(text.clone()));
															true
														},
														FieldAction::Submit(_) => {
															doc.emit(node, LearnAction::SubmitSideQuestion);
															true
														},
														FieldAction::Escape => false,
													}
												}}
												props={TextField::default()
													.claim_submit(true)
													.value(p.side_q_input.as_str())
													.placeholder("Что непонятно в термине или формуле?")
													.label("Вопрос по теме")
													.spellcheck(true)}/>
											<button class="ln-btn" type="button"
												on:click={LearnAction::SubmitSideQuestion}>
												"Разобрать"
											</button>
											<button class="ln-btn ln-btn-quiet" type="button"
												disabled={!p.side_q_has_ctx}
												on:click={LearnAction::CopySidePrompt}>
												<i:copy/><span>"Промпт без ответа"</span>
											</button>
										</div>
										if let Some(reply) = &p.side_q_reply {
											<div class="ln-side-reply">{reply.as_str()}</div>
										}
									</section>
								}

								if p.graded {
									<section class="ln-section ln-result" aria-live="polite">
										<div class="ln-result-head"
											class:ok={p.grade_correct}
											class:idk={p.grade_idk}
											class:bad={!p.grade_correct && !p.grade_idk}>
											{p.grade_feedback.as_str()}
										</div>
										<div class="ln-solution">{p.grade_solution.as_str()}</div>

										if !p.pending_drafts.is_empty() {
											<div class="ln-drafts">
												<div class="ln-sec-head">
													<span class="ln-sec-t">"Карточки для закрепления пробела"</span>
												</div>
												for draft in &p.pending_drafts, key = draft.draft_id.clone() {
													<div class="ln-draft-row">
														<div class="ln-draft-body">
															<div class="ln-draft-q">{draft.prompt.as_str()}</div>
															<div class="ln-draft-a">
																{draft.answer_lines.join(" · ")}
															</div>
														</div>
														<div class="ln-draft-acts">
															<button class="ln-btn ln-btn-sm" type="button"
																on:click={LearnAction::ApproveDraft(draft.draft_id.clone())}>
																"+ В пул FSRS"
															</button>
															<button class="ln-btn ln-btn-quiet ln-btn-sm" type="button"
																on:click={LearnAction::DismissDraft(draft.draft_id.clone())}>
																"Скрыть"
															</button>
														</div>
													</div>
												}
											</div>
										}
									</section>
								}
							}

							if is_review {
								<section class="ln-section ln-review-head">
									<div class="ln-goal-row">
										<span class="ln-goal-t">
											{format!("{} / {} сегодня", p.reviewed_today, p.daily_goal)}
										</span>
										<span class="ln-goal-due">
											{format!("К повтору: {}", p.due_count)}
										</span>
									</div>
									<div class="ln-goal-track" aria-hidden="true">
										<div class="ln-goal-fill" style:--v={goal_pct}/>
									</div>
								</section>

								if let Some(card) = &p.review_card {
									<section class="ln-section ln-review-card">
										<div class="ln-review-meta">
											<span class="ln-lvl-code">{card.level_code.as_str()}</span>
											<span class="ln-review-topic">{card.node_title.as_str()}</span>
										</div>
										<div class="ln-review-q">{card.prompt.as_str()}</div>

										if !card.revealed {
											<div class="ln-act-row">
												<button class="ln-btn-primary" type="button"
													on:click={LearnAction::RevealReview}>
													"Показать ответ"
												</button>
											</div>
										} else {
											<div class="ln-review-ans">
												for (i, line) in card.answer_lines.iter().enumerate(), key = i {
													<div class="ln-review-line">{line.as_str()}</div>
												}
											</div>
											<div class="ln-rate-row">
												<button class="ln-rate-btn ln-rate-bad" type="button"
													on:click={LearnAction::GradeReview(1)}>"Снова"</button>
												<button class="ln-rate-btn ln-rate-warn" type="button"
													on:click={LearnAction::GradeReview(2)}>"Трудно"</button>
												<button class="ln-rate-btn ln-rate-ok" type="button"
													on:click={LearnAction::GradeReview(3)}>"Помню"</button>
												<button class="ln-rate-btn" type="button"
													on:click={LearnAction::GradeReview(4)}>"Легко"</button>
											</div>
											<div class="ln-unclear-row">
												<button class="ln-btn ln-btn-quiet" type="button"
													on:click={LearnAction::FlagReviewUnclear}>
													"Неясно (пометить без штрафа FSRS)"
												</button>
											</div>
										}
									</section>
								} else {
									<section class="ln-section ln-empty">
										<div class="ln-empty-t">"Очередь на сегодня пуста"</div>
										<p class="ln-empty-s">
											{format!("Выполнено {} из {} мягкой цели дня. Можно перейти в Разбор или активировать следующий уровень.", p.reviewed_today, p.daily_goal)}
										</p>
										<div class="ln-act-row">
											if let Some((lvl, code)) = &p.next_unlock_lvl {
												<button class="ln-btn-primary" type="button"
													on:click={LearnAction::ActivateLevel(*lvl)}>
													{format!("Активировать {code}")}
												</button>
											}
											<button class="ln-btn" type="button"
												on:click={LearnAction::JumpToRazbor}>
												"Перейти в Разбор"
											</button>
										</div>
									</section>
								}
							}
						</div>
					</div>
				}
			</div>
		);

		state.thinking_field = thinking_node.and_then(|node| {
			doc.component_state::<TextField>(node)
				.map(stencil_kit::TextFieldState::field)
		});
		if let Some(field) = state.thinking_field
			&& state.wired_blur_for != Some(field.input)
		{
			let input = field.input;
			state.wired_blur_for = Some(input);
			doc.on(input, EventKind::Blur, move |doc, _| {
				super::defer(doc, move |app| {
					#[cfg(native)]
					super::phone_voice::release_input(app, input);
				});
			});
		}
	}

	fn action(
		doc: &mut Document,
		_root: NodeId,
		state: &mut LearnPaneState,
		action: &LearnAction,
	) -> bool {
		let id = state.props.id;
		let action = action.clone();
		super::defer(doc, move |app| dispatch_action(app, id, action));
		true
	}
}

// ============================================================================
// Action & Keyboard Dispatch
// ============================================================================

fn on_key_doc(doc: &mut Document, root: NodeId, id: u64, ev: &mut Event) {
	let Some(key) = ev.key.as_ref() else {
		return;
	};
	let in_input = doc.focused().is_some_and(|f| {
		(doc.closest(f, "input").is_some() || doc.closest(f, "textarea").is_some())
			&& doc.inclusive_ancestors(f).any(|a| a == root)
	});
	let Some(cmd) = map_key(key, ev.mods, in_input) else {
		return;
	};
	ev.prevent();
	ev.stop();
	super::defer(doc, move |app| handle_key_action(app, id, cmd));
}

#[cfg(native)]
fn handle_key_action(app: &mut Tern, id: u64, cmd: LearnKeyAction) {
	let Some(view) = app.stage.registered::<LearnView>(id) else {
		return;
	};
	let Some(st) = view.state.as_ref() else {
		return;
	};
	let mode = st.mode;
	let has_selection = st.selected_choice.is_some();
	let graded = st.grade_outcome.is_some();
	let review_revealed = st.review_revealed;
	let side_open = st.side_q_open;
	let levels_open = st.levels_open;
	let root = view.root;

	match cmd {
		LearnKeyAction::PickChoice(idx) => {
			if matches!(mode, tern_learn::LearnMode::Predict | tern_learn::LearnMode::Practice) {
				if let Some(v) = app.stage.registered_mut::<LearnView>(id)
					&& let Some(s) = v.state.as_mut()
				{
					s.select_choice_index(idx);
				}
				app.render();
			} else if mode == tern_learn::LearnMode::Review && review_revealed {
				let rating = (idx + 1) as u8;
				if (1..=4).contains(&rating) {
					dispatch_action(app, id, LearnAction::GradeReview(rating));
				}
			}
		},
		LearnKeyAction::PickIdk => {
			if matches!(mode, tern_learn::LearnMode::Predict | tern_learn::LearnMode::Practice) {
				dispatch_action(
					app,
					id,
					LearnAction::PickChoice(tern_learn::variant::IDK_CHOICE_ID.to_owned()),
				);
			}
		},
		LearnKeyAction::PrimaryAction => match mode {
			tern_learn::LearnMode::Review => {
				if !review_revealed {
					dispatch_action(app, id, LearnAction::RevealReview);
				}
			},
			tern_learn::LearnMode::Predict | tern_learn::LearnMode::Practice => {
				if graded {
					dispatch_action(app, id, LearnAction::NextVariant);
				} else if has_selection {
					dispatch_action(app, id, LearnAction::SubmitAnswer);
				}
			},
			tern_learn::LearnMode::Razbor => {
				dispatch_action(app, id, LearnAction::StartCheckFromRazbor);
			},
		},
		LearnKeyAction::NextHint => {
			if matches!(mode, tern_learn::LearnMode::Predict | tern_learn::LearnMode::Practice) {
				dispatch_action(app, id, LearnAction::NextHint);
			}
		},
		LearnKeyAction::ToggleSideQuestion => {
			if matches!(mode, tern_learn::LearnMode::Predict | tern_learn::LearnMode::Practice) {
				dispatch_action(app, id, LearnAction::ToggleSideQuestion);
			}
		},
		LearnKeyAction::CycleMode => {
			let next = next_learn_mode(mode);
			dispatch_action(app, id, LearnAction::SelectMode(learn_mode_key(next).to_owned()));
		},
		LearnKeyAction::NextVariant => {
			if matches!(mode, tern_learn::LearnMode::Predict | tern_learn::LearnMode::Practice) {
				dispatch_action(app, id, LearnAction::NextVariant);
			}
		},
		LearnKeyAction::ToggleLevels => {
			dispatch_action(app, id, LearnAction::ToggleLevels);
		},
		LearnKeyAction::Escape => {
			if side_open {
				dispatch_action(app, id, LearnAction::ToggleSideQuestion);
			} else if levels_open {
				dispatch_action(app, id, LearnAction::ToggleLevels);
			}
			app.ui.focus(root);
		},
	}
}

#[cfg(not(native))]
fn handle_key_action(_app: &mut Tern, _id: u64, _cmd: LearnKeyAction) {}

#[cfg(native)]
fn release_thinking_voice(app: &mut Tern, id: u64) {
	if let Some(node) = app
		.stage
		.registered::<LearnView>(id)
		.and_then(|v| v.thinking_input(&app.ui))
	{
		super::phone_voice::release_input(app, node);
	}
}

#[cfg(native)]
fn persist_block_meta(app: &mut Tern, id: u64) {
	let snapshot = app
		.stage
		.registered::<LearnView>(id)
		.and_then(|v| v.state.as_ref())
		.map(|s| {
			(
				s.node_id.clone(),
				learn_mode_key(s.mode).to_owned(),
				s.practice_mode.as_str().to_owned(),
				s.seed,
			)
		});
	if let Some((node_id, mode, practice_mode, seed)) = snapshot {
		app.session.update_learn(id, |b| {
			b.node_id = node_id;
			b.mode = mode;
			b.practice_mode = practice_mode;
			b.seed = seed;
		});
	}
}

#[cfg(native)]
fn dispatch_action(app: &mut Tern, id: u64, action: LearnAction) {
	let now = tern_learn::now_ms();
	match action {
		LearnAction::ToggleLevels => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.levels_open = !st.levels_open;
			}
			app.render();
		},
		LearnAction::ExportMap => {
			let res = app
				.stage
				.registered_mut::<LearnView>(id)
				.and_then(|v| v.state.as_mut())
				.map(|st| st.export_canvas_map(now));
			match res {
				Some(Ok((report, stx_bytes))) => {
					toast(
						&mut app.ui,
						"Карта экспортирована",
						&report.output_path.display().to_string(),
					);
					super::canvas::import(app, "probability-map.stx", &stx_bytes);
				},
				Some(Err(err)) => {
					toast_level(
						&mut app.ui,
						ToastLevel::Error,
						"Ошибка экспорта карты",
						&err.to_string(),
					);
				},
				None => {},
			}
		},
		LearnAction::SelectMode(mode_str) => {
			let target = parse_learn_mode(&mode_str);
			if !matches!(target, tern_learn::LearnMode::Predict | tern_learn::LearnMode::Practice) {
				release_thinking_voice(app, id);
			}
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.set_mode(target, now);
				cache_summary_from(st);
			}
			persist_block_meta(app, id);
			app.render();
		},
		LearnAction::SelectNode(node_id) => {
			release_thinking_voice(app, id);
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.select_node(&node_id, now);
				cache_summary_from(st);
			}
			persist_block_meta(app, id);
			app.render();
		},
		LearnAction::ActivateLevel(lvl) => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.activate_level(lvl, now);
				cache_summary_from(st);
			}
			app.render();
		},
		LearnAction::LabSliderInput { key, step } => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.set_lab_param_step(&key, step);
			}
			app.render();
		},
		LearnAction::LabStep { key, delta } => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.step_lab_param(&key, delta);
			}
			app.render();
		},
		LearnAction::LabReset => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.reset_lab_params();
			}
			app.render();
		},
		LearnAction::TogglePython => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.python_open = !st.python_open;
			}
			app.render();
		},
		LearnAction::CopyPython => {
			if let Some(code) = app
				.stage
				.registered::<LearnView>(id)
				.and_then(|v| v.state.as_ref())
				.map(|s| s.current_node().python_lab.clone())
			{
				app.ui.copy(code);
				toast(&mut app.ui, "Python-лаборатория скопирована", "Запускайте в ~/.local/bin/lab");
			}
		},
		LearnAction::StartCheckFromRazbor => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.start_check_from_razbor(now);
				cache_summary_from(st);
			}
			persist_block_meta(app, id);
			app.render();
		},
		LearnAction::SelectPracticeMode(pm) => {
			release_thinking_voice(app, id);
			if let Some(parsed) = tern_learn::variant::PracticeMode::parse_str(&pm)
				&& let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.set_practice_mode(parsed);
			}
			persist_block_meta(app, id);
			app.render();
		},
		LearnAction::NextVariant => {
			release_thinking_voice(app, id);
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.next_variant();
			}
			persist_block_meta(app, id);
			app.render();
		},
		LearnAction::PickChoice(choice_id) => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.select_choice(&choice_id);
			}
			app.render();
		},
		LearnAction::ConfidenceStep(step) => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.confidence = (step.min(10) as u8) * 10;
			}
			app.render();
		},
		LearnAction::ThinkingInput(text) => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.thinking_trace = text;
			}
		},
		LearnAction::ThinkingVoiceToggle => {
			if let Some(input) = app
				.stage
				.registered::<LearnView>(id)
				.and_then(|v| v.thinking_input(&app.ui))
			{
				// Local GigaAM STT writes directly into the editable draft — NEVER auto-submits!
				super::phone_voice::toggle_for_input(app, input);
			}
		},
		LearnAction::SubmitAnswer => {
			release_thinking_voice(app, id);
			// Pull latest editable text (including any GigaAM dictated text) before grading.
			let draft = app
				.stage
				.registered::<LearnView>(id)
				.and_then(|v| v.thinking_input(&app.ui))
				.map(|n| app.ui.input_value(n).to_owned());
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				if let Some(text) = draft {
					st.thinking_trace = text;
				}
				st.submit_answer(now);
				cache_summary_from(st);
			}
			app.render();
		},
		LearnAction::NextHint => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.reveal_next_hint(now);
			}
			app.render();
		},
		LearnAction::ToggleSideQuestion => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.toggle_side_question();
			}
			app.render();
		},
		LearnAction::SideQuestionInput(text) => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.side_q_input = text;
			}
		},
		LearnAction::SubmitSideQuestion => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				let q = st.side_q_input.clone();
				st.ask_side_question(&q, now);
			}
			app.render();
		},
		LearnAction::CopySidePrompt => {
			if let Some(prompt) = app
				.stage
				.registered::<LearnView>(id)
				.and_then(|v| v.state.as_ref())
				.and_then(|s| s.side_q_ctx.as_ref())
				.map(format_redacted_side_prompt)
			{
				app.ui.copy(prompt);
				toast(
					&mut app.ui,
					"Промпт без ключа решения скопирован",
					"Можно вставить в OMP или AGY",
				);
			}
		},
		LearnAction::ApproveDraft(draft_id) => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.approve_draft(&draft_id, now);
				cache_summary_from(st);
			}
			app.render();
		},
		LearnAction::DismissDraft(draft_id) => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.dismiss_draft(&draft_id, now);
				cache_summary_from(st);
			}
			app.render();
		},
		LearnAction::RevealReview => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.reveal_review();
			}
			app.render();
		},
		LearnAction::GradeReview(code) => {
			if let Some(rating) = tern_learn::fsrs::Rating::from_u8(code)
				&& let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.grade_review(rating, now);
				cache_summary_from(st);
			}
			app.render();
		},
		LearnAction::FlagReviewUnclear => {
			if let Some(view) = app.stage.registered_mut::<LearnView>(id)
				&& let Some(st) = view.state.as_mut()
			{
				st.flag_review_unclear(now);
				cache_summary_from(st);
			}
			app.render();
		},
		LearnAction::JumpToRazbor => {
			dispatch_action(app, id, LearnAction::SelectMode(String::from("razbor")));
		},
	}
}

#[cfg(not(native))]
fn dispatch_action(_app: &mut Tern, _id: u64, _action: LearnAction) {}

// ============================================================================
// World Script Helpers (`view/learn/world.rs`)
// ============================================================================

#[cfg(native)]
pub(super) fn world_set_mode(app: &mut Tern, id: u64, mode: &str) {
	dispatch_action(app, id, LearnAction::SelectMode(mode.to_owned()));
}

#[cfg(native)]
pub(super) fn world_select_node(app: &mut Tern, id: u64, node_id: &str) {
	dispatch_action(app, id, LearnAction::SelectNode(node_id.to_owned()));
}

#[cfg(native)]
pub(super) fn world_set_levels(app: &mut Tern, id: u64, on: Option<bool>) {
	if let Some(view) = app.stage.registered_mut::<LearnView>(id)
		&& let Some(st) = view.state.as_mut()
	{
		st.levels_open = on.unwrap_or(!st.levels_open);
	}
}

#[cfg(native)]
pub(super) fn world_next_hint(app: &mut Tern, id: u64) {
	dispatch_action(app, id, LearnAction::NextHint);
}

#[cfg(native)]
pub(super) fn world_side_question(app: &mut Tern, id: u64, question: Option<&str>) {
	if let Some(q) = question {
		if let Some(view) = app.stage.registered_mut::<LearnView>(id)
			&& let Some(st) = view.state.as_mut()
		{
			st.ask_side_question(q, tern_learn::now_ms());
		}
	} else {
		dispatch_action(app, id, LearnAction::ToggleSideQuestion);
	}
}

#[cfg(native)]
pub(super) fn world_pick_choice(app: &mut Tern, id: u64, choice_id: &str) {
	dispatch_action(app, id, LearnAction::PickChoice(choice_id.to_owned()));
}

#[cfg(native)]
pub(super) fn world_submit(app: &mut Tern, id: u64) {
	dispatch_action(app, id, LearnAction::SubmitAnswer);
}

#[cfg(native)]
pub(super) fn world_reveal_review(app: &mut Tern, id: u64) {
	dispatch_action(app, id, LearnAction::RevealReview);
}

#[cfg(native)]
pub(super) fn world_set_trace(app: &mut Tern, id: u64, text: &str) {
	if let Some(view) = app.stage.registered_mut::<LearnView>(id)
		&& let Some(st) = view.state.as_mut()
	{
		st.thinking_trace = text.to_owned();
	}
}

#[cfg(native)]
pub(super) fn world_scroll(app: &mut Tern, id: u64, y: f32) {
	let root = app.stage.registered::<LearnView>(id).map(|v| v.root);
	if let Some(root) = root
		&& let Ok(nodes) = app.ui.query_all(".ln-scroll")
		&& let Some(&scroll) = nodes
			.iter()
			.find(|&&n| app.ui.inclusive_ancestors(n).any(|a| a == root))
	{
		app.ui.set_scroll(scroll, 0.0, y.max(0.0));
	}
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(all(test, native))]
mod tests {
	use super::*;
	use crate::{
		session::{Pane, Session},
		settings::Settings,
	};

	fn temp_learn_paths(tag: &str) -> tern_learn::LearnPaths {
		let dir = std::env::temp_dir().join(format!(
			"tern-ui-learn-test-{tag}-{}-{}",
			std::process::id(),
			tern_learn::now_ms()
		));
		let _ = std::fs::remove_dir_all(&dir);
		tern_learn::LearnPaths::from_roots(dir.join("data"), dir.join("exports"))
	}

	#[test]
	fn razbor_defaults_live_lab_and_post_razbor_seed_bump() {
		let paths = temp_learn_paths("razbor");
		let mut st = LearnState::open(
			Some(paths.clone()),
			Some("l1-three-denoms"),
			None,
			None,
			0,
			"desktop",
		)
		.expect("open state");

		// Defaults to Разбор
		assert_eq!(st.mode, tern_learn::LearnMode::Razbor);
		assert_eq!(st.node_id, "l1-three-denoms");

		// Live parametric lab recomputes immediately on slider move
		let initial_val = st.lab_eval.primary_value;
		let first_key = st.current_node().lab_model.param_specs[0].key.clone();
		st.step_lab_param(&first_key, 3);
		assert_ne!(st.lab_eval.primary_value, initial_val);

		// Voluntary CTA marks viewed_worked_example and auto-bumps seed in Предикт
		let now = tern_learn::now_ms();
		st.start_check_from_razbor(now);
		assert_eq!(st.mode, tern_learn::LearnMode::Predict);
		assert!(st.viewed_worked_example);
		let variant = st.variant.as_ref().expect("variant generated");
		assert_ne!(
			variant.prompt.seed, 0,
			"post-Разбор check MUST auto-bump seed away from worked example seed 0"
		);

		let _ = std::fs::remove_dir_all(paths.data_root.parent().unwrap());
	}

	#[test]
	fn hint_ladder_side_question_redaction_and_draft_cue_approval() {
		let paths = temp_learn_paths("hints-side");
		let mut st = LearnState::open(
			Some(paths.clone()),
			Some("l1-base-rate"),
			Some("practice"),
			Some("recall"),
			7,
			"desktop",
		)
		.expect("open state");
		let now = tern_learn::now_ms();

		// Progressive 6-rung Hint Ladder R0..R5
		for expected in 0..=5 {
			assert_eq!(st.reveal_next_hint(now + i64::from(expected)), Some(expected));
		}
		assert_eq!(st.reveal_next_hint(now + 10), None);

		// Side Question context physically excludes model_solution and correct_choice_id,
		// and caps revealed_hints at <= R4!
		let ctx = st
			.ask_side_question("Почему база так сильно влияет?", now + 20)
			.expect("side context");
		assert!(ctx.revealed_hints.iter().all(|h| h.rung <= 4));
		let serialized = serde_json::to_string(&ctx).expect("json");
		let v = st.variant.as_ref().unwrap();
		assert!(!serialized.contains(&v.committed.model_solution));
		let prompt_txt = format_redacted_side_prompt(&ctx);
		assert!(!prompt_txt.contains(&v.committed.model_solution));
		assert!(prompt_txt.contains("Ключ решения скрыт"));

		// First-class "Не знаю" grades cleanly and proposes a gap-triggered FSRS draft cue
		st.select_idk();
		let outcome = st.submit_answer(now + 30).expect("graded");
		assert!(outcome.is_idk);
		assert!(!st.pending_drafts.is_empty());
		let draft_id = st.pending_drafts[0].draft_id.clone();
		assert!(st.approve_draft(&draft_id, now + 40));
		assert!(!st.pending_drafts.iter().any(|d| d.draft_id == draft_id));

		let _ = std::fs::remove_dir_all(paths.data_root.parent().unwrap());
	}

	#[test]
	fn offline_fsrs_review_works_without_llm_and_flag_unclear_preserves_schedule() {
		let paths = temp_learn_paths("offline-review");
		let now = tern_learn::now_ms();
		let mut st = LearnState::open(
			Some(paths.clone()),
			None,
			Some("review"),
			None,
			0,
			"mobile",
		)
		.expect("open state");

		// Day-1 starter queue has 6 due cards
		assert_eq!(st.due_count, 6);
		let card = st.due_card.clone().expect("starter due card");
		let before_sched = st.store.schedule(&card.node_id).expect("schedule");

		// FlagUnclear does NOT alter FSRS stability, difficulty, or due_at_ms
		st.reveal_review();
		assert!(st.review_revealed);
		assert!(st.flag_review_unclear(now + 100));
		let after_unclear = st.store.schedule(&card.node_id).expect("schedule after unclear");
		assert_eq!(before_sched.stability, after_unclear.stability);
		assert_eq!(before_sched.difficulty, after_unclear.difficulty);
		assert_eq!(before_sched.due_at_ms, after_unclear.due_at_ms);

		// Grading Good advances schedule and reduces due count by 1
		st.reveal_review();
		assert!(st.grade_review(tern_learn::fsrs::Rating::Good, now + 200));
		assert_eq!(st.due_count, 5);
		assert_eq!(st.reviewed_today, 1);

		let _ = std::fs::remove_dir_all(paths.data_root.parent().unwrap());
	}

	#[test]
	fn canvas_export_writes_terncanvas_and_parses_as_native_stx_snapshot() {
		let paths = temp_learn_paths("canvas-export");
		let now = tern_learn::now_ms();
		let mut st = LearnState::open(Some(paths.clone()), None, None, None, 0, "desktop")
			.expect("open state");
		let (report, stx_bytes) = st.export_canvas_map(now).expect("export map");
		assert!(report.output_path.exists());
		assert_eq!(report.node_count, 27);
		let mut ids = stencil_canvas::model::Ids::new(1);
		let snap = stencil_canvas::export::open(&stx_bytes, &mut ids)
			.expect("stx snapshot must open cleanly in native Tern Canvas");
		assert!(!snap.shapes.is_empty());

		let _ = std::fs::remove_dir_all(paths.data_root.parent().unwrap());
	}

	#[test]
	fn phone_voice_input_target_releases_cleanly_on_learn_pane_close() {
		let dir = std::env::temp_dir().join(format!(
			"tern-learn-voice-release-{}",
			std::process::id()
		));
		let _ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(&dir).expect("mkdir");

		let mut app = Tern::new(Session::new(Settings::default(), dir.clone(), true));
		app.ui.set_viewport(390.0, 844.0, 1.0);
		super::super::phone::Script::Phone(None)
			.run(&mut app)
			.expect("phone mode");
		app.render();

		// Open Learn block directly in Predict mode so the thinking trace FieldHandle mounts
		open_node(&mut app, "l1-three-denoms", "predict");
		app.drain_deferred();
		let pane_id = app.session.focus_id().expect("learn pane");
		assert!(app.session.pane(pane_id).is_some_and(Pane::is_learn));

		let input = app
			.stage
			.registered::<LearnView>(pane_id)
			.and_then(|v| v.thinking_input(&app.ui))
			.expect("thinking trace input mounted");

		// Simulate active GigaAM VoiceTarget::Input recording bound to the thinking field
		super::super::phone_voice::arm_input_recording_for_test(&mut app, input);
		assert!(super::super::phone_voice::is_targeting_input(&app, input));

		// Closing the Learn pane MUST trigger FACTORY.detach -> phone_voice::release_input!
		app.session.close_pane(pane_id);
		app.render();
		app.drain_deferred();
		assert!(
			!super::super::phone_voice::is_targeting_input(&app, input),
			"closing Learn pane must release VoiceTarget::Input"
		);

		let _ = std::fs::remove_dir_all(&dir);
	}
}
