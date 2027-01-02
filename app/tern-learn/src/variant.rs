//! Deterministic parametric variant engine with strict redaction boundary,
//! 6-rung hint ladder (`R0..R5`), post-`Разбор` seed bump, and gap-triggered
//! cue draft proposals.
//!
//! Security / pedagogy invariant:
//! [`LearnerPrompt`] and [`SideQuestionContext`] are physically separate types
//! from [`CommittedSolution`]. Neither contains `correct_choice_id` or
//! `model_solution`, so Side Questions sent to an AI tutor cannot accidentally
//! leak the answer key.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
	LearnError, LearnResult,
	curriculum::{CurriculumNode, find_node},
	fsrs::splitmix64,
	g2::{G2_CARD_MAX_LINES, G2_MAX_CHARS_PER_LINE, clamp_36ch, validate_g2_cue, wrap_36ch},
	labs::{LabEvaluation, LabKind, LabParamValue},
	sha256_hex,
};

/// Choice identifier representing first-class, non-punitive «Не знаю».
pub const IDK_CHOICE_ID: &str = "idk";

/// Russian label for the first-class «Не знаю» option.
pub const IDK_CHOICE_LABEL: &str = "Не знаю";

/// Practice framing mode for parametric variants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PracticeMode {
	/// Direct calculation / recall of the headline quantity.
	#[default]
	Recall,
	/// Discriminate between easily confused quantities (e.g. denominators, FPR vs FDR).
	Discrimination,
	/// Compose two premises/effects together under changed parameters.
	Composition,
	/// Reverse reasoning: diagnose what parameter change drives the observed outcome.
	Reverse,
}

impl PracticeMode {
	/// Parses CLI / wire mode string (`recall|discrimination|composition|reverse`).
	pub fn parse_str(value: &str) -> Option<Self> {
		match value.trim().to_ascii_lowercase().as_str() {
			"recall" => Some(Self::Recall),
			"discrimination" => Some(Self::Discrimination),
			"composition" => Some(Self::Composition),
			"reverse" => Some(Self::Reverse),
			_ => None,
		}
	}

	/// Stable lowercase identifier.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Recall => "recall",
			Self::Discrimination => "discrimination",
			Self::Composition => "composition",
			Self::Reverse => "reverse",
		}
	}

	/// Russian display title.
	pub const fn label_ru(self) -> &'static str {
		match self {
			Self::Recall => "Расчёт",
			Self::Discrimination => "Различение",
			Self::Composition => "Композиция",
			Self::Reverse => "Обратная задача",
		}
	}

	const fn seed_salt(self) -> u64 {
		match self {
			Self::Recall => 0x1111_2222_3333_4444,
			Self::Discrimination => 0x5555_6666_7777_8888,
			Self::Composition => 0x9999_aaaa_bbbb_cccc,
			Self::Reverse => 0xdddd_eeee_ffff_1234,
		}
	}
}

/// One selectable answer option presented to the learner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VariantChoice {
	/// Stable option identifier (`"a"`, `"b"`, `"c"`, `"d"`, or `"idk"`).
	pub id:    String,
	/// Symmetric, non-giveaway Russian display text.
	pub label: String,
}

/// One rung (`0..=5`) of the 6-step progressive Hint Ladder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HintRung {
	/// Rung index `0..=5`.
	pub rung:  u8,
	/// Short Russian heading (`R0`..`R5`).
	pub title: String,
	/// Progressive scaffolding text for this rung.
	pub text:  String,
}

/// Learner-visible problem prompt. Physically excludes `correct_choice_id` and
/// `model_solution`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LearnerPrompt {
	/// Deterministic variant identifier derived from `(node_id, seed, mode)`.
	pub variant_id:      String,
	/// Curriculum node slug.
	pub node_id:         String,
	/// Human-readable Russian topic title.
	pub node_title:      String,
	/// Effective deterministic seed actually used.
	pub seed:            u64,
	/// Practice framing mode.
	pub mode:            PracticeMode,
	/// Russian problem statement with concrete mutated numbers.
	pub stem:            String,
	/// Concrete parameters bound for this variant.
	pub parameters:      Vec<LabParamValue>,
	/// 4 symmetric options + `"Не знаю"` (`IDK_CHOICE_ID`).
	pub choices:         Vec<VariantChoice>,
	/// Total number of hint rungs available (`6`, indexed `0..=5`).
	pub hints_available: u8,
}

/// Strictly redacted context for Side Questions.
///
/// Contains ONLY the learner-visible prompt, hints already revealed up to
/// `max_revealed_rung`, and the learner's question — NEVER `correct_choice_id`
/// or `model_solution`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SideQuestionContext {
	/// Variant identifier being discussed.
	pub variant_id:       String,
	/// Curriculum node slug.
	pub node_id:          String,
	/// Node title.
	pub node_title:       String,
	/// Practice mode.
	pub mode:             PracticeMode,
	/// Problem statement visible to the learner.
	pub stem:             String,
	/// Concrete variant parameters.
	pub parameters:       Vec<LabParamValue>,
	/// Only the hint rungs the learner has already unlocked (`rung <= max_revealed_rung`).
	pub revealed_hints:   Vec<HintRung>,
	/// The learner's side question text.
	pub learner_question: String,
}

/// Strictly redacted context for a conversational / `Разбор` Side Question asked
/// against a curriculum node without an active practice variant (`--seed` omitted).
///
/// Physically contains zero variant solution keys (`correct_choice_id`,
/// `model_solution`, or `exact_value`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeSideQuestionContext {
	/// Always `None` for seedless conversational questions (matches
	/// [`crate::store::SessionEventKind::SideQuestionAsked`]).
	pub variant_id:       Option<String>,
	/// Curriculum node slug.
	pub node_id:          String,
	/// Russian node title.
	pub node_title:       String,
	/// Curriculum level `0..=8`.
	pub level:            u8,
	/// Short node summary.
	pub summary:          String,
	/// Bottom-up Russian intuition paragraphs.
	pub intuition:        Vec<String>,
	/// Symbolic formula for the node's lab model.
	pub formula:          String,
	/// The learner's trimmed side question text.
	pub learner_question: String,
}

/// Builds a strictly redacted [`NodeSideQuestionContext`] for a conversational /
/// `Разбор` question asked against `node_id` without a seeded variant.
pub fn node_side_question_context(
	node_id: &str,
	learner_question: &str,
) -> LearnResult<NodeSideQuestionContext> {
	let node = find_node(node_id).ok_or_else(|| LearnError::UnknownNode(node_id.to_owned()))?;
	let trimmed = learner_question.trim();
	if trimmed.is_empty() {
		return Err(LearnError::InvalidInput("side question must be non-empty".to_owned()));
	}
	Ok(NodeSideQuestionContext {
		variant_id:       None,
		node_id:          node.id.clone(),
		node_title:       node.title.clone(),
		level:            node.level,
		summary:          node.summary.clone(),
		intuition:        node.intuition.clone(),
		formula:          node.lab_model.formula.clone(),
		learner_question: trimmed.to_owned(),
	})
}

/// Pre-committed authoritative solution computed in Rust BEFORE displaying the prompt.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommittedSolution {
	/// Matches [`LearnerPrompt::variant_id`].
	pub variant_id:             String,
	/// Curriculum node slug.
	pub node_id:                String,
	/// Effective seed used to generate the variant.
	pub seed:                   u64,
	/// Practice framing mode.
	pub mode:                   PracticeMode,
	/// Authoritative choice ID (`"a".."d"`).
	pub correct_choice_id:      String,
	/// Formatted text of the authoritative choice.
	pub correct_choice_label:   String,
	/// Exact finite numeric headline answer.
	pub exact_value:            f64,
	/// Full worked mathematical explanation shown ONLY after grading.
	pub model_solution:         String,
	/// Complete 6-rung hint ladder (`R0..R5`).
	pub hints:                  [HintRung; 6],
	/// Gap-triggered G2-safe draft cue prompt ready for 1-click approval.
	pub draft_cue_prompt:       String,
	/// Gap-triggered G2-safe draft cue answer lines (`<= 4×36ch`).
	pub draft_cue_answer_lines: Vec<String>,
}

/// Pair of learner-visible prompt and pre-committed Rust solution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GeneratedVariant {
	/// Safe learner-facing view (zero answer key).
	pub prompt:    LearnerPrompt,
	/// Pre-committed authoritative solution and hint ladder.
	pub committed: CommittedSolution,
}

impl GeneratedVariant {
	/// Returns a single hint rung (`0..=5`) if in range.
	pub fn hint(&self, rung: u8) -> Option<&HintRung> {
		self.committed.hints.get(usize::from(rung))
	}

	/// Builds a strictly redacted [`SideQuestionContext`] containing ONLY hints up
	/// to `max_revealed_rung` (never `R5` unless explicitly revealed, and NEVER
	/// `correct_choice_id` or `model_solution`).
	pub fn side_question_context(
		&self,
		max_revealed_rung: Option<u8>,
		learner_question: &str,
	) -> SideQuestionContext {
		let revealed_hints = match max_revealed_rung {
			Some(max_rung) => {
				let cap = max_rung.min(4); // Never auto-include R5 full derivation in side-question context
				self.committed
					.hints
					.iter()
					.filter(|h| h.rung <= cap)
					.cloned()
					.collect()
			},
			None => Vec::new(),
		};
		SideQuestionContext {
			variant_id:       self.prompt.variant_id.clone(),
			node_id:          self.prompt.node_id.clone(),
			node_title:       self.prompt.node_title.clone(),
			mode:             self.prompt.mode,
			stem:             self.prompt.stem.clone(),
			parameters:       self.prompt.parameters.clone(),
			revealed_hints,
			learner_question: learner_question.trim().to_owned(),
		}
	}
}

/// Proposed spaced-repetition cue draft emitted when a learner misses a variant
/// or leans heavily on hints (`rung >= 3`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueDraftInput {
	/// Target curriculum node slug.
	pub node_id:      String,
	/// G2-validated prompt (`<= 2×36ch`, tofu-free).
	pub prompt:       String,
	/// G2-validated answer lines (`1..=4 × <= 36ch`, tofu-free).
	pub answer_lines: Vec<String>,
	/// Why this draft was proposed (`"incorrect_attempt"` | `"idk"` | `"deep_hint_r3+"`).
	pub trigger:      String,
}

/// Grading result for one learner attempt against a [`CommittedSolution`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GradeOutcome {
	/// Variant identifier graded.
	pub variant_id:           String,
	/// Curriculum node slug.
	pub node_id:              String,
	/// Choice selected by the learner.
	pub selected_choice_id:   String,
	/// Authoritative choice identifier.
	pub correct_choice_id:    String,
	/// Authoritative choice text.
	pub correct_choice_label: String,
	/// `true` if `selected_choice_id == correct_choice_id`.
	pub is_correct:           bool,
	/// `true` when the learner honestly chose «Не знаю» (`IDK_CHOICE_ID`).
	pub is_idk:               bool,
	/// Highest hint rung used before submitting (`None` if no hints).
	pub hint_rung_used:       Option<u8>,
	/// Exact numeric headline result.
	pub exact_value:          f64,
	/// Worked solution revealed after grading.
	pub model_solution:       String,
	/// Russian feedback message tailored to correct / incorrect / `IDK`.
	pub feedback:             String,
	/// 1–2 gap-triggered cue draft proposals awaiting 1-click approval (empty when solved cleanly).
	pub proposed_drafts:      Vec<CueDraftInput>,
}

/// Computes the effective variant seed, automatically bumping away from seed `0`
/// (default worked-example seed) after the learner has already viewed `Разбор`.
pub fn effective_seed(node_id: &str, requested_seed: u64, viewed_worked_example: bool) -> u64 {
	if !viewed_worked_example {
		return requested_seed;
	}
	if requested_seed == 0 {
		let h = hash_str_u64(node_id);
		(h % 9_999) + 1
	} else {
		requested_seed
	}
}

/// Deterministically generates a parametric variant for `node_id`, `seed`, and `mode`.
///
/// Pre-commits the exact Rust solution ([`CommittedSolution`]) before packaging
/// the learner-visible [`LearnerPrompt`].
pub fn generate_variant(
	node_id: &str,
	seed: u64,
	mode: PracticeMode,
) -> LearnResult<GeneratedVariant> {
	generate_variant_for_learner(node_id, seed, mode, false)
}

/// Generates a variant respecting whether the learner already viewed `Разбор`.
///
/// When `viewed_worked_example == true`, guarantees that the mutated numeric
/// parameters NEVER match the node's default `worked_example` parameter set!
pub fn generate_variant_for_learner(
	node_id: &str,
	requested_seed: u64,
	mode: PracticeMode,
	viewed_worked_example: bool,
) -> LearnResult<GeneratedVariant> {
	let node =
		find_node(node_id).ok_or_else(|| LearnError::UnknownNode(node_id.to_owned()))?;
	let mut seed = effective_seed(node_id, requested_seed, viewed_worked_example);
	let defaults = node.lab_model.default_params();

	let mut params = mutate_params(node, seed, mode);
	if viewed_worked_example && params_close(&params, &defaults) {
		for bump in 1..=32_u64 {
			let candidate_seed = seed.wrapping_add(bump * 137 + 1);
			let candidate = mutate_params(node, candidate_seed, mode);
			if !params_close(&candidate, &defaults) {
				seed = candidate_seed;
				params = candidate;
				break;
			}
		}
	}

	let eval = node.lab_model.evaluate(&params);
	let param_values = node.lab_model.describe_params(&eval.params);
	let variant_id = compute_variant_id(node_id, seed, mode);

	let (correct_label, distractors, stem) = build_question_and_options(node, mode, &eval, seed);
	let (choices, correct_choice_id) = assemble_choices(seed ^ hash_str_u64(node_id), &correct_label, distractors);

	let hints = build_hint_ladder(node, mode, &eval, &correct_label);
	let model_solution = build_model_solution(node, &eval, &correct_label);
	let (draft_cue_prompt, draft_cue_answer_lines) = build_draft_cue(node, &eval, &correct_label);

	let committed = CommittedSolution {
		variant_id: variant_id.clone(),
		node_id: node.id.clone(),
		seed,
		mode,
		correct_choice_id,
		correct_choice_label: correct_label,
		exact_value: eval.primary_value,
		model_solution,
		hints,
		draft_cue_prompt,
		draft_cue_answer_lines,
	};

	let prompt = LearnerPrompt {
		variant_id,
		node_id: node.id.clone(),
		node_title: node.title.clone(),
		seed,
		mode,
		stem,
		parameters: param_values,
		choices,
		hints_available: 6,
	};

	Ok(GeneratedVariant { prompt, committed })
}

/// Grades a learner's choice against a pre-committed [`CommittedSolution`].
///
/// Emits 1–2 gap-triggered G2-safe [`CueDraftInput`] proposals whenever the
/// learner answers incorrectly, picks «Не знаю», or relied on hint rung `>= 3`.
pub fn grade_variant(
	committed: &CommittedSolution,
	selected_choice_id: &str,
	hint_rung_used: Option<u8>,
) -> GradeOutcome {
	let selected = selected_choice_id.trim().to_ascii_lowercase();
	let is_idk = selected == IDK_CHOICE_ID;
	let is_correct = !is_idk && selected == committed.correct_choice_id;
	let used_deep_hint = hint_rung_used.is_some_and(|r| r >= 3);

	let feedback = if is_idk {
		format!(
			"Честный сигнал «Не знаю» зафиксирован — без штрафа. Разбираем шаг за шагом: верный ответ — {}.",
			committed.correct_choice_label
		)
	} else if is_correct && !used_deep_hint {
		format!("Верно! {} — точный расчёт.", committed.correct_choice_label)
	} else if is_correct {
		format!(
			"Верно ({}) с опорой на подсказку R{}. Предложен черновик карточки, чтобы закрепить шаг без подсказки.",
			committed.correct_choice_label,
			hint_rung_used.unwrap_or(3)
		)
	} else {
		format!(
			"Ответ не совпал. Точный результат: {}. Сравните знаменатель и шаги вывода ниже.",
			committed.correct_choice_label
		)
	};

	let mut proposed_drafts = Vec::new();
	if !is_correct || used_deep_hint {
		let trigger = if is_idk {
			"idk"
		} else if !is_correct {
			"incorrect_attempt"
		} else {
			"deep_hint_r3+"
		};
		proposed_drafts.push(CueDraftInput {
			node_id:      committed.node_id.clone(),
			prompt:       committed.draft_cue_prompt.clone(),
			answer_lines: committed.draft_cue_answer_lines.clone(),
			trigger:      trigger.to_owned(),
		});
		if let Some(node) = find_node(&committed.node_id)
			&& let Some(secondary) = build_secondary_draft(node, trigger)
		{
			proposed_drafts.push(secondary);
		}
	}

	GradeOutcome {
		variant_id: committed.variant_id.clone(),
		node_id: committed.node_id.clone(),
		selected_choice_id: selected,
		correct_choice_id: committed.correct_choice_id.clone(),
		correct_choice_label: committed.correct_choice_label.clone(),
		is_correct,
		is_idk,
		hint_rung_used,
		exact_value: committed.exact_value,
		model_solution: committed.model_solution.clone(),
		feedback,
		proposed_drafts,
	}
}

fn mutate_params(node: &CurriculumNode, seed: u64, mode: PracticeMode) -> BTreeMap<String, f64> {
	let mut params = node.lab_model.default_params();
	if seed == 0 && mode == PracticeMode::Recall {
		return params;
	}

	let mut state = splitmix64(seed ^ hash_str_u64(&node.id) ^ mode.seed_salt());
	for spec in &node.lab_model.param_specs {
		state = splitmix64(state);
		// Keep parameters in meaningful interior ranges so generated questions stay
		// well-posed (while raw lab_model.evaluate remains safe at every extreme boundary).
		let span = (spec.max - spec.min).max(spec.step);
		let safe_lo = (spec.min + 0.08 * span).min(spec.max);
		let safe_hi = (spec.max - 0.08 * span).max(safe_lo);
		let u = ((state >> 11) as f64) / ((1_u64 << 53) as f64);
		let raw = safe_lo + u * (safe_hi - safe_lo);
		let snapped = if spec.step > 0.0 {
			((raw / spec.step).round() * spec.step).clamp(spec.min, spec.max)
		} else {
			raw.clamp(spec.min, spec.max)
		};
		// Guard integer / discrete keys cleanly.
		let value = if spec.key == "y" {
			if (state & 1) == 0 { 1.0 } else { 0.0 }
		} else if spec.key == "n" || spec.key == "n_total" || spec.key == "n_cal" || spec.key == "seg_n" {
			snapped.max(20.0).round()
		} else if spec.key == "reject_rate" || spec.key == "reject_a" || spec.key == "reject_b" {
			snapped.clamp(0.05, 0.85)
		} else {
			round_4(snapped)
		};
		params.insert(spec.key.clone(), value);
	}

	// Enforce domain consistency invariants (e.g. k <= n, tp+fp <= n_elig, reject_b != reject_a).
	enforce_param_invariants(node.lab_model.kind, &mut params, state);
	params
}

fn enforce_param_invariants(kind: LabKind, params: &mut BTreeMap<String, f64>, state: u64) {
	match kind {
		LabKind::ThreeDenoms => {
			let n_total = params.get("n_total").copied().unwrap_or(1000.0).clamp(200.0, 10_000.0).round();
			let base_rate = params.get("base_rate").copied().unwrap_or(0.05).clamp(0.02, 0.25);
			let reject_rate = params.get("reject_rate").copied().unwrap_or(0.50).clamp(0.15, 0.80);
			let n_elig = (n_total * (1.0 - reject_rate)).max(50.0);
			let tp = (n_elig * base_rate * 0.70).round().clamp(4.0, (n_elig * 0.4).max(4.0));
			let fp = ((n_elig * 0.04).round() + ((state % 9) as f64)).clamp(2.0, (n_elig * 0.3).max(2.0));
			params.insert("n_total".to_owned(), n_total);
			params.insert("base_rate".to_owned(), round_4(base_rate));
			params.insert("reject_rate".to_owned(), round_4(reject_rate));
			params.insert("tp_count".to_owned(), tp);
			params.insert("fp_count".to_owned(), fp);
		},
		LabKind::BernoulliBinom | LabKind::WilsonCi | LabKind::BetaBinomial => {
			let n = params.get("n").copied().unwrap_or(50.0).clamp(20.0, 200.0).round();
			let k_cap = (n * 0.25).round().max(3.0);
			let k = (params.get("k").copied().unwrap_or(3.0).round()).clamp(1.0, k_cap);
			params.insert("n".to_owned(), n);
			params.insert("k".to_owned(), k);
		},
		LabKind::Shrinkage => {
			let n = params.get("seg_n").copied().unwrap_or(10.0).clamp(4.0, 40.0).round();
			let k = ((n * 0.30).round()).clamp(1.0, n);
			params.insert("seg_n".to_owned(), n);
			params.insert("seg_k".to_owned(), k);
		},
		LabKind::DenomShift => {
			let n = params.get("n_total").copied().unwrap_or(1000.0).clamp(400.0, 5000.0).round();
			let rej_a = params.get("reject_a").copied().unwrap_or(0.20).clamp(0.10, 0.35);
			let rej_b = (rej_a + 0.35).clamp(0.45, 0.80);
			let fp_a = ((n * (1.0 - rej_a) * 0.03).round()).max(6.0);
			let fp_b = ((n * (1.0 - rej_b) * 0.045).round()).max(4.0);
			params.insert("n_total".to_owned(), n);
			params.insert("reject_a".to_owned(), round_4(rej_a));
			params.insert("reject_b".to_owned(), round_4(rej_b));
			params.insert("fp_a".to_owned(), fp_a);
			params.insert("fp_b".to_owned(), fp_b);
		},
		LabKind::CostThreshold => {
			let c_fp = params.get("cost_fp").copied().unwrap_or(20.0).clamp(10.0, 100.0).round();
			let c_fn = params.get("cost_fn").copied().unwrap_or(100.0).clamp(40.0, 400.0).round();
			let max_rej = (c_fp * c_fn / (c_fp + c_fn) * 0.7).max(2.0).round();
			let c_rej = params.get("cost_reject").copied().unwrap_or(8.0).clamp(2.0, max_rej).round();
			params.insert("cost_fp".to_owned(), c_fp);
			params.insert("cost_fn".to_owned(), c_fn);
			params.insert("cost_reject".to_owned(), c_rej);
		},
		LabKind::PairedMcNemar => {
			let n01 = params.get("n01").copied().unwrap_or(24.0).clamp(8.0, 60.0).round();
			let n10 = params.get("n10").copied().unwrap_or(9.0).clamp(2.0, 45.0).round();
			let n_total = params.get("n_total").copied().unwrap_or(1000.0).clamp(200.0, 5000.0).round();
			params.insert("n01".to_owned(), n01);
			params.insert("n10".to_owned(), n10);
			params.insert("n_total".to_owned(), n_total);
		},
		LabKind::AbPower => {
			let p = params.get("p_base").copied().unwrap_or(0.10).clamp(0.04, 0.35);
			let mde = params.get("mde").copied().unwrap_or(0.02).clamp(0.01, (p * 0.5).max(0.01));
			params.insert("p_base".to_owned(), round_4(p));
			params.insert("mde".to_owned(), round_4(mde));
		},
		LabKind::Conformal => {
			let alpha = params.get("alpha").copied().unwrap_or(0.05).clamp(0.02, 0.20);
			let n_cal = params.get("n_cal").copied().unwrap_or(199.0).clamp(49.0, 1000.0).round();
			params.insert("alpha".to_owned(), round_4(alpha));
			params.insert("n_cal".to_owned(), n_cal);
		},
		_ => {},
	}
}

fn build_question_and_options(
	node: &CurriculumNode,
	mode: PracticeMode,
	eval: &LabEvaluation,
	seed: u64,
) -> (String, [String; 3], String) {
	let param_summary = node
		.lab_model
		.describe_params(&eval.params)
		.iter()
		.map(|p| {
			if p.unit.is_empty() {
				format!("{} = {:.3}", p.key, p.value)
			} else {
				format!("{} = {:.2} {}", p.key, p.value, p.unit)
			}
		})
		.collect::<Vec<_>>()
		.join(", ");

	let mode_prefix = match mode {
		PracticeMode::Recall => format!("Рассчитайте «{}» для триажа заявок.", eval.primary_label),
		PracticeMode::Discrimination => format!(
			"Не перепутайте знаменатель/определение: чему равно «{}»?",
			eval.primary_label
		),
		PracticeMode::Composition => format!(
			"Объедините входные параметры в один шаг и найдите «{}».",
			eval.primary_label
		),
		PracticeMode::Reverse => format!(
			"Проверьте итоговый эффект параметров и выберите верное значение «{}».",
			eval.primary_label
		),
	};

	let stem = format!(
		"[{}] {} Параметры: {}.",
		node.title, mode_prefix, param_summary
	);

	let correct_label = eval.primary_format.clone();
	let distractors = generate_distractors(eval, seed);
	(correct_label, distractors, stem)
}

fn generate_distractors(eval: &LabEvaluation, seed: u64) -> [String; 3] {
	let is_pct = eval.primary_format.ends_with('%');
	let is_pp = eval.primary_format.ends_with("п.п.");
	let is_tickets = eval.primary_format.ends_with("заявок");
	let is_units = eval.primary_format.ends_with("ед.");
	let v = eval.primary_value;

	let mut candidates: Vec<String> = Vec::new();

	// First try genuinely confusable other numeric metrics from the SAME evaluation
	// (e.g., FPR and FDR as realistic distractors when asking for FP/N_elig!).
	for m in &eval.metrics {
		if m.formatted == eval.primary_format {
			continue;
		}
		let same_unit = (is_pct && m.formatted.ends_with('%'))
			|| (is_pp && m.formatted.ends_with("п.п."))
			|| (is_tickets && m.formatted.ends_with("заявок"))
			|| (is_units && m.formatted.ends_with("ед."))
			|| (!is_pct && !is_pp && !is_tickets && !is_units && !m.formatted.contains('%') && !m.formatted.contains(' '));
		if same_unit && !candidates.contains(&m.formatted) {
			candidates.push(m.formatted.clone());
		}
	}

	// Fill any remaining distractors with symmetric plausible perturbations.
	let multipliers = if (seed & 1) == 0 {
		[0.55_f64, 1.45, 1.90, 0.30, 2.35, 0.78]
	} else {
		[0.62_f64, 1.38, 0.35, 1.85, 2.20, 0.82]
	};

	for mult in multipliers {
		if candidates.len() >= 3 {
			break;
		}
		let raw = if v.abs() < 1e-4 {
			(mult - 0.3) * 0.12
		} else {
			v * mult
		};
		let formatted = if is_pct {
			let clamped = raw.clamp(0.0005, 0.999);
			format!("{:.2}%", clamped * 100.0)
		} else if is_pp {
			let clamped = raw.abs().clamp(0.002, 0.95);
			let prefix = if eval.primary_format.starts_with('±') {
				"±"
			} else if eval.primary_format.starts_with('+') {
				"+"
			} else {
				""
			};
			format!("{prefix}{:.2} п.п.", clamped * 100.0)
		} else if is_tickets {
			format!("{:.0} заявок", raw.abs().max(10.0).round())
		} else if is_units {
			format!("{:.2} ед.", raw.abs().max(0.5))
		} else if eval.primary_format.starts_with('+') || eval.primary_format.starts_with('-') {
			format!("{raw:+.3}")
		} else {
			format!("{raw:.4}")
		};
		if formatted != eval.primary_format && !candidates.contains(&formatted) {
			candidates.push(formatted);
		}
	}

	while candidates.len() < 3 {
		let idx = candidates.len() + 1;
		let fallback = if is_pct {
			format!("{:.2}%", ((v * 100.0) + (idx as f64) * 11.5).rem_euclid(97.0) + 1.0)
		} else {
			format!("{:.3}", v + (idx as f64) * 0.37)
		};
		if fallback != eval.primary_format && !candidates.contains(&fallback) {
			candidates.push(fallback);
		}
	}

	[candidates[0].clone(), candidates[1].clone(), candidates[2].clone()]
}

fn assemble_choices(
	seed: u64,
	correct: &str,
	distractors: [String; 3],
) -> (Vec<VariantChoice>, String) {
	let [d0, d1, d2] = distractors;
	let mut labels = [
		(true, correct.to_owned()),
		(false, d0),
		(false, d1),
		(false, d2),
	];
	// Deterministic Fisher-Yates shuffle.
	let mut st = splitmix64(seed);
	for i in (1..labels.len()).rev() {
		st = splitmix64(st);
		let j = (st as usize) % (i + 1);
		labels.swap(i, j);
	}

	let ids = ["a", "b", "c", "d"];
	let mut choices = Vec::with_capacity(5);
	let mut correct_id = "a".to_owned();
	for (idx, (is_correct, label)) in labels.into_iter().enumerate() {
		let id = ids[idx].to_owned();
		if is_correct {
			correct_id.clone_from(&id);
		}
		choices.push(VariantChoice { id, label });
	}
	choices.push(VariantChoice {
		id:    IDK_CHOICE_ID.to_owned(),
		label: IDK_CHOICE_LABEL.to_owned(),
	});
	(choices, correct_id)
}

fn build_hint_ladder(
	node: &CurriculumNode,
	mode: PracticeMode,
	eval: &LabEvaluation,
	correct_label: &str,
) -> [HintRung; 6] {
	let first_metric = eval.metrics.first().map_or_else(
		|| "проверьте базовую величину".to_owned(),
		|m| format!("{} = {}", m.label, m.formatted),
	);
	let second_metric = eval.metrics.get(1).map_or_else(
		|| first_metric.clone(),
		|m| format!("{} = {}", m.label, m.formatted),
	);
	let param_pairs = eval
		.params
		.iter()
		.map(|(k, v)| format!("{k}={v:.3}"))
		.collect::<Vec<_>>()
		.join(", ");

	[
		HintRung {
			rung:  0,
			title: "R0 · Фокус".to_owned(),
			text:  format!(
				"Режим «{}»: сначала выпишите, какая именно величина спрашивается («{}») и на какой подпоток заявок она нормируется.",
				mode.label_ru(),
				eval.primary_label
			),
		},
		HintRung {
			rung:  1,
			title: "R1 · Формула".to_owned(),
			text:  format!("Опорная формула темы: {}.", node.lab_model.formula),
		},
		HintRung {
			rung:  2,
			title: "R2 · Проверка знаменателя и посылок".to_owned(),
			text:  format!(
				"Убедитесь, что не перепутаны база расчёта и единицы: исходные входы — {param_pairs}."
			),
		},
		HintRung {
			rung:  3,
			title: "R3 · Подстановка чисел".to_owned(),
			text:  format!("Первый промежуточный ориентир: {first_metric}."),
		},
		HintRung {
			rung:  4,
			title: "R4 · Промежуточный расчёт".to_owned(),
			text:  format!("Следующий шаг расчёта даёт {second_metric}; осталось завершить финальную дробь/преобразование."),
		},
		HintRung {
			rung:  5,
			title: "R5 · Полный вывод".to_owned(),
			text:  format!("Итог: {} = {}. {}", eval.primary_label, correct_label, eval.interpretation),
		},
	]
}

fn build_model_solution(
	node: &CurriculumNode,
	eval: &LabEvaluation,
	correct_label: &str,
) -> String {
	let steps = eval
		.metrics
		.iter()
		.map(|m| format!("- {}: {}", m.label, m.formatted))
		.collect::<Vec<_>>()
		.join("\n");
	format!(
		"Формула: {}\nРасчёт:\n{}\nОтвет ({}): {}\nВывод: {}",
		node.lab_model.formula, steps, eval.primary_label, correct_label, eval.interpretation
	)
}

fn build_draft_cue(
	node: &CurriculumNode,
	eval: &LabEvaluation,
	correct_label: &str,
) -> (String, Vec<String>) {
	let prompt = clamp_36ch(&format!("Как найти {}?", node.title));
	let mut lines = Vec::new();
	for line in wrap_36ch(&node.lab_model.formula, 2) {
		lines.push(line);
	}
	lines.push(clamp_36ch(&format!("Пример: {correct_label}")));
	if lines.len() < G2_CARD_MAX_LINES {
		lines.push(clamp_36ch(&eval.primary_label));
	}
	lines.truncate(G2_CARD_MAX_LINES);
	// Fallback to node's primary cue if generated strings ever violate G2 budget.
	if validate_g2_cue(&prompt, &lines).is_err()
		&& let Some(first) = node.cues.first()
	{
		return (first.prompt.clone(), first.answer_lines.clone());
	}
	(prompt, lines)
}

fn build_secondary_draft(node: &CurriculumNode, trigger: &str) -> Option<CueDraftInput> {
	let fallback = node.cues.last()?;
	let prompt = clamp_36ch(&format!("Проверь базу: {}", fallback.prompt));
	let prompt_wrapped = wrap_36ch(&prompt, 2).join(" ");
	let answer_lines: Vec<String> = fallback
		.answer_lines
		.iter()
		.take(G2_CARD_MAX_LINES)
		.map(|l| clamp_36ch(l))
		.filter(|l| !l.is_empty() && l.chars().count() <= G2_MAX_CHARS_PER_LINE)
		.collect();
	if validate_g2_cue(&prompt_wrapped, &answer_lines).is_ok() {
		Some(CueDraftInput {
			node_id: node.id.clone(),
			prompt: prompt_wrapped,
			answer_lines,
			trigger: trigger.to_owned(),
		})
	} else {
		None
	}
}

fn params_close(a: &BTreeMap<String, f64>, b: &BTreeMap<String, f64>) -> bool {
	if a.len() != b.len() {
		return false;
	}
	a.iter().all(|(k, v)| b.get(k).is_some_and(|bv| (v - bv).abs() < 1e-6))
}

fn compute_variant_id(node_id: &str, seed: u64, mode: PracticeMode) -> String {
	let raw = format!("v1|{node_id}|{seed}|{}", mode.as_str());
	let digest = sha256_hex(raw.as_bytes());
	format!("var-{}", &digest[..12])
}

fn hash_str_u64(s: &str) -> u64 {
	// FNV-1a 64-bit (deterministic across platforms, never uses std DefaultHasher).
	let mut h: u64 = 0xcbf2_9ce4_8422_2325;
	for &b in s.as_bytes() {
		h ^= u64::from(b);
		h = h.wrapping_mul(0x0100_0000_01b3);
	}
	h
}

fn round_4(v: f64) -> f64 {
	(v * 10_000.0).round() / 10_000.0
}
