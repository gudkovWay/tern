//! Real interactive parametric mathematical evaluators for all 27 curriculum nodes.
//!
//! Every [`LabKind`] exposes slider specifications ([`ParamSpec`]) and a
//! deterministic, boundary-safe [`LabModel::evaluate`] returning labeled
//! numerical metrics plus a Russian domain interpretation over the sanitized
//! `Триаж заявок · синтетический двойник` setting.
//!
//! All evaluators guard degenerate boundary inputs (`n = 0`, `fp = 0`,
//! `reject = 0`, `reject = 0.95..1.0`, `p = 0`, `p = 1`) and never produce
//! `NaN` or `Inf`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Interactive parameter slider specification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
	/// Machine parameter key (e.g. `"reject_rate"`).
	pub key:     String,
	/// Russian display label.
	pub label:   String,
	/// Optional unit suffix (`"%"`, `"заявок"`, `""`).
	pub unit:    String,
	/// Minimum slider value.
	pub min:     f64,
	/// Maximum slider value.
	pub max:     f64,
	/// Recommended step increment.
	pub step:    f64,
	/// Default worked-example value.
	pub default: f64,
}

impl ParamSpec {
	/// Constructs a new parameter specification.
	pub fn new(
		key: &str,
		label: &str,
		unit: &str,
		min: f64,
		max: f64,
		step: f64,
		default: f64,
	) -> Self {
		Self {
			key: key.to_owned(),
			label: label.to_owned(),
			unit: unit.to_owned(),
			min,
			max,
			step,
			default,
		}
	}

	/// Clamps a raw numeric input into `[min, max]`, falling back to `default` on non-finite values.
	pub const fn clamp(&self, value: f64) -> f64 {
		if value.is_finite() {
			value.clamp(self.min, self.max)
		} else {
			self.default
		}
	}
}

/// Concrete parameter binding shown in labs and generated variants.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LabParamValue {
	/// Parameter key matching [`ParamSpec::key`].
	pub key:   String,
	/// Russian display label.
	pub label: String,
	/// Numeric value.
	pub value: f64,
	/// Display unit.
	pub unit:  String,
}

/// One computed output metric from a lab evaluation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LabMetric {
	/// Stable machine key.
	pub key:       String,
	/// Russian display label.
	pub label:     String,
	/// Exact finite numeric result.
	pub value:     f64,
	/// Pre-formatted human-readable value string.
	pub formatted: String,
}

impl LabMetric {
	fn pct(key: &str, label: &str, prob: f64) -> Self {
		let v = safe_finite(prob);
		Self {
			key:       key.to_owned(),
			label:     label.to_owned(),
			value:     v,
			formatted: format!("{:.2}%", v * 100.0),
		}
	}

	fn num(key: &str, label: &str, val: f64, decimals: usize) -> Self {
		let v = safe_finite(val);
		Self {
			key:       key.to_owned(),
			label:     label.to_owned(),
			value:     v,
			formatted: format!("{v:.decimals$}"),
		}
	}

	fn text_num(key: &str, label: &str, val: f64, formatted: String) -> Self {
		Self {
			key: key.to_owned(),
			label: label.to_owned(),
			value: safe_finite(val),
			formatted,
		}
	}
}

/// Full output of evaluating a [`LabModel`] on concrete parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LabEvaluation {
	/// Primary headline metric value (used for variant grading and summaries).
	pub primary_value:  f64,
	/// Human-readable label for `primary_value`.
	pub primary_label:  String,
	/// Human-readable formatted `primary_value`.
	pub primary_format: String,
	/// Effective clamped parameter map actually evaluated.
	pub params:         BTreeMap<String, f64>,
	/// Ordered list of computed metrics.
	pub metrics:        Vec<LabMetric>,
	/// Dynamic Russian domain interpretation.
	pub interpretation: String,
}

/// Identifies the exact mathematical model backing one of the 27 curriculum nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabKind {
	/// L0: `l0-log-odds` — logarithms, odds, and additive log-odds updates.
	LogOdds,
	/// L0: `l0-exp-sigmoid` — exponential, sigmoid, and temperature scaling.
	ExpSigmoid,
	/// L0: `l0-deriv-vectors` — dot product and logistic sensitivity gradient.
	DerivVectors,
	/// L1: `l1-cond-prob` — inverse conditional probability asymmetry `P(A|B) != P(B|A)`.
	CondProb,
	/// L1: `l1-base-rate` — law of total probability and Base Rate Fallacy.
	BaseRate,
	/// L1: `l1-three-denoms` — three-denominator trap (`FP/N_neg`, `FP/N_elig`, `FP/N_pred+`).
	ThreeDenoms,
	/// L2: `l2-bernoulli-binom` — Bernoulli, Binomial PMF, and conjugate Beta mean.
	BernoulliBinom,
	/// L2: `l2-expect-var` — expectation, variance, and heavy-tail incident share.
	ExpectVar,
	/// L2: `l2-lln-clt-mc` — LLN, CLT standard error, and Monte Carlo sample sizing.
	LlnCltMc,
	/// L3: `l3-sampling-bias` — selection / survivorship distortion of observed rates.
	SamplingBias,
	/// L3: `l3-wilson-ci` — Wilson score CI vs Clopper-Pearson upper bound vs naive Wald.
	WilsonCi,
	/// L3: `l3-rule-of-three-boot` — Rule of Three `3/n` at zero errors and exact `1-alpha^(1/n)`.
	RuleOfThreeBoot,
	/// L4: `l4-conf-matrix` — confusion matrix, Precision, Recall, FPR, FDR, F1.
	ConfMatrix,
	/// L4: `l4-reject-option` — selective classification Risk-Coverage tradeoff.
	RejectOption,
	/// L4: `l4-denom-shift` — denominator shift comparison across two Reject rates.
	DenomShift,
	/// L5: `l5-logloss` — strictly proper Log Loss vs Brier penalty.
	LogLoss,
	/// L5: `l5-calibration-ece` — bin calibration gap, Brier score, and ECE contribution.
	CalibrationEce,
	/// L5: `l5-platt-isotonic` — Platt logistic recalibration `sigma(a*z + b)`.
	PlattIsotonic,
	/// L6: `l6-beta-binomial` — conjugate Beta-Binomial posterior update.
	BetaBinomial,
	/// L6: `l6-shrinkage` — empirical Bayes shrinkage toward global prior.
	Shrinkage,
	/// L6: `l6-hierarchical` — partial pooling factor across segments.
	Hierarchical,
	/// L7: `l7-leakage-splits` — group leakage optimism gap vs Group K-Fold.
	LeakageSplits,
	/// L7: `l7-paired-mcnemar` — paired model comparison via exact `McNemar` test.
	PairedMcNemar,
	/// L7: `l7-ab-power` — two-proportion A/B power and sample-size calculator.
	AbPower,
	/// L8: `l8-cost-threshold` — cost matrix, optimal threshold, and Chow reject band.
	CostThreshold,
	/// L8: `l8-conformal` — finite-sample split conformal quantile and coverage band.
	Conformal,
	/// L8: `l8-drift` — prior shift odds adjustment and two-bin PSI drift detector.
	Drift,
}

/// Interactive mathematical lab attached to a curriculum node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LabModel {
	/// Mathematical engine selector.
	pub kind:        LabKind,
	/// Concise Russian title of the calculator.
	pub title:       String,
	/// Short formula summary shown above sliders.
	pub formula:     String,
	/// Ordered interactive slider specifications.
	pub param_specs: Vec<ParamSpec>,
}

impl LabModel {
	/// Builds the default parameter map from [`Self::param_specs`].
	pub fn default_params(&self) -> BTreeMap<String, f64> {
		self.param_specs.iter().map(|s| (s.key.clone(), s.default)).collect()
	}

	/// Evaluates this lab with `overrides` merged onto [`Self::default_params`].
	pub fn evaluate(&self, overrides: &BTreeMap<String, f64>) -> LabEvaluation {
		let mut params = BTreeMap::new();
		for spec in &self.param_specs {
			let raw = overrides.get(&spec.key).copied().unwrap_or(spec.default);
			params.insert(spec.key.clone(), spec.clamp(raw));
		}
		evaluate_kind(self.kind, params)
	}

	/// Formats a parameter map into ordered [`LabParamValue`] entries for display.
	pub fn describe_params(&self, values: &BTreeMap<String, f64>) -> Vec<LabParamValue> {
		self.param_specs
			.iter()
			.map(|spec| {
				let v = values.get(&spec.key).copied().unwrap_or(spec.default);
				LabParamValue {
					key:   spec.key.clone(),
					label: spec.label.clone(),
					value: spec.clamp(v),
					unit:  spec.unit.clone(),
				}
			})
			.collect()
	}
}

/// Constructs the canonical [`LabModel`] for a given [`LabKind`].
pub fn build_lab_model(kind: LabKind) -> LabModel {
	match kind {
		LabKind::LogOdds => LabModel {
			kind,
			title: "Калькулятор log-odds и байесовского сдвига".to_owned(),
			formula: "logit(p_post) = ln(p/(1-p)) + ln(LR)".to_owned(),
			param_specs: vec![
				ParamSpec::new("p", "Априорная вероятность p", "", 0.01, 0.99, 0.01, 0.05),
				ParamSpec::new("lr", "Отношение правдоподобий LR", "x", 0.1, 25.0, 0.5, 9.0),
			],
		},
		LabKind::ExpSigmoid => LabModel {
			kind,
			title: "Сигмоида и температура логитов".to_owned(),
			formula: "p = 1 / (1 + exp(-z / T)), dp/dz = p(1-p)/T".to_owned(),
			param_specs: vec![
				ParamSpec::new("z", "Сырой логит z", "", -6.0, 6.0, 0.25, 2.0),
				ParamSpec::new("temp", "Температура T", "", 0.2, 4.0, 0.1, 1.0),
			],
		},
		LabKind::DerivVectors => LabModel {
			kind,
			title: "Линейный скор w·x + b и чувствительность dp/dx".to_owned(),
			formula: "z = w1*x1 + w2*x2 + b; dp/dx_i = p(1-p)*w_i".to_owned(),
			param_specs: vec![
				ParamSpec::new("w1", "Вес признака w1", "", -3.0, 3.0, 0.1, 1.5),
				ParamSpec::new("x1", "Признак x1 (риск текста)", "", -3.0, 3.0, 0.1, 1.0),
				ParamSpec::new("w2", "Вес признака w2", "", -3.0, 3.0, 0.1, -0.8),
				ParamSpec::new("x2", "Признак x2 (история)", "", -3.0, 3.0, 0.1, 1.0),
				ParamSpec::new("b", "Смещение b", "", -4.0, 4.0, 0.1, -1.0),
			],
		},
		LabKind::CondProb => LabModel {
			kind,
			title: "Асимметрия P(A|B) и P(B|A)".to_owned(),
			formula: "P(A|B) = P(B|A)*P(A) / [P(B|A)*P(A) + P(B|!A)*(1-P(A))]".to_owned(),
			param_specs: vec![
				ParamSpec::new("p_a", "Доля нарушений P(A)", "", 0.005, 0.5, 0.005, 0.02),
				ParamSpec::new("p_b_given_a", "Сигнал при нарушении P(B|A)", "", 0.1, 0.99, 0.01, 0.90),
				ParamSpec::new(
					"p_b_given_not_a",
					"Ложный сигнал P(B|!A)",
					"",
					0.005,
					0.5,
					0.005,
					0.10,
				),
			],
		},
		LabKind::BaseRate => LabModel {
			kind,
			title: "Базовая частота и доля ложных тревог".to_owned(),
			formula: "PPV = (pi*TPR) / (pi*TPR + (1-pi)*FPR)".to_owned(),
			param_specs: vec![
				ParamSpec::new("base_rate", "Базовая частота pi", "", 0.001, 0.5, 0.005, 0.01),
				ParamSpec::new("sensitivity", "Полнота (TPR)", "", 0.5, 0.999, 0.01, 0.95),
				ParamSpec::new("fpr", "Ложноположит. доля (FPR)", "", 0.001, 0.3, 0.005, 0.05),
			],
		},
		LabKind::ThreeDenoms => LabModel {
			kind,
			title: "Ловушка трёх знаменателей триажа".to_owned(),
			formula: "FPR=FP/N_neg | EligFP=FP/N_elig | FDR=FP/(TP+FP)".to_owned(),
			param_specs: vec![
				ParamSpec::new("n_total", "Всего заявок N_total", "заявок", 0.0, 20_000.0, 100.0, 1000.0),
				ParamSpec::new("base_rate", "Доля плохих заявок", "", 0.0, 0.5, 0.01, 0.05),
				ParamSpec::new("reject_rate", "Доля Reject (ручная)", "", 0.0, 0.99, 0.05, 0.60),
				ParamSpec::new("tp_count", "Верных блоков TP", "заявок", 0.0, 2000.0, 1.0, 32.0),
				ParamSpec::new("fp_count", "Ошибочных блоков FP", "заявок", 0.0, 2000.0, 1.0, 18.0),
			],
		},
		LabKind::BernoulliBinom => LabModel {
			kind,
			title: "Биномиальное распределение и Бета-среднее".to_owned(),
			formula: "P(X=k)=C(n,k)p^k(1-p)^(n-k), Beta mean=(k+1)/(n+2)".to_owned(),
			param_specs: vec![
				ParamSpec::new("n", "Размер выборки n", "заявок", 0.0, 500.0, 1.0, 50.0),
				ParamSpec::new("k", "Наблюдено ошибок k", "ошибок", 0.0, 500.0, 1.0, 3.0),
				ParamSpec::new("p", "Гипотетическая доля p", "", 0.01, 0.99, 0.01, 0.05),
			],
		},
		LabKind::ExpectVar => LabModel {
			kind,
			title: "Матожидание, дисперсия и вклад тяжёлого хвоста".to_owned(),
			formula: "E[L] = (1-p)*c_norm + p*c_tail".to_owned(),
			param_specs: vec![
				ParamSpec::new("p_tail", "Вероятность тяжёлого сбоя", "", 0.0, 0.2, 0.005, 0.02),
				ParamSpec::new("normal_cost", "Обычная ошибка", "ед.", 1.0, 100.0, 1.0, 5.0),
				ParamSpec::new("tail_cost", "Критическая ошибка", "ед.", 10.0, 5000.0, 10.0, 500.0),
			],
		},
		LabKind::LlnCltMc => LabModel {
			kind,
			title: "Точность оценки по ЦПТ (1/sqrt(n))".to_owned(),
			formula: "SE = sqrt(p(1-p)/n), 95% half-width = 1.96*SE".to_owned(),
			param_specs: vec![
				ParamSpec::new("p", "Истинная доля p", "", 0.01, 0.99, 0.01, 0.08),
				ParamSpec::new("n", "Число наблюдений n", "заявок", 1.0, 20_000.0, 50.0, 400.0),
			],
		},
		LabKind::SamplingBias => LabModel {
			kind,
			title: "Искажение доли при смещённой выборке".to_owned(),
			formula: "p_obs = (p*q_bad) / (p*q_bad + (1-p)*q_good)".to_owned(),
			param_specs: vec![
				ParamSpec::new("true_rate", "Истинная доля сбоев", "", 0.01, 0.5, 0.01, 0.10),
				ParamSpec::new("obs_bad", "Доля увиденных сбоев", "", 0.05, 1.0, 0.05, 0.30),
				ParamSpec::new("obs_good", "Доля увиденных норм", "", 0.05, 1.0, 0.05, 0.90),
			],
		},
		LabKind::WilsonCi => LabModel {
			kind,
			title: "Интервал Уилсона против наивного Wald".to_owned(),
			formula: "(p + z^2/(2n) +- z*sqrt(p(1-p)/n + z^2/(4n^2))) / (1 + z^2/n)".to_owned(),
			param_specs: vec![
				ParamSpec::new("n", "Проверено заявок n", "заявок", 0.0, 5000.0, 5.0, 60.0),
				ParamSpec::new("k", "Найдено ошибок k", "ошибок", 0.0, 5000.0, 1.0, 2.0),
				ParamSpec::new("z", "Квантиль z (1.96 = 95%)", "", 1.645, 2.576, 0.05, 1.96),
			],
		},
		LabKind::RuleOfThreeBoot => LabModel {
			kind,
			title: "Правило трёх 3/n при нуле ошибок".to_owned(),
			formula: "p_upper_exact = 1 - alpha^(1/n) ~= 3/n (95%)".to_owned(),
			param_specs: vec![
				ParamSpec::new("n", "Проверено без ошибок n", "заявок", 0.0, 5000.0, 10.0, 100.0),
				ParamSpec::new("alpha", "Уровень alpha (0.05 = 95%)", "", 0.01, 0.10, 0.01, 0.05),
			],
		},
		LabKind::ConfMatrix => LabModel {
			kind,
			title: "Матрица ошибок: Precision, Recall, FPR, FDR".to_owned(),
			formula: "Prec=TP/(TP+FP), Rec=TP/(TP+FN), FPR=FP/(FP+TN)".to_owned(),
			param_specs: vec![
				ParamSpec::new("tp", "TP (верно заблокировано)", "шт.", 0.0, 5000.0, 1.0, 80.0),
				ParamSpec::new("fp", "FP (ложный блок)", "шт.", 0.0, 5000.0, 1.0, 20.0),
				ParamSpec::new("fn", "FN (пропуск плохой)", "шт.", 0.0, 5000.0, 1.0, 15.0),
				ParamSpec::new("tn", "TN (верно одобрено)", "шт.", 0.0, 50_000.0, 10.0, 885.0),
			],
		},
		LabKind::RejectOption => LabModel {
			kind,
			title: "Кривая Risk-Coverage при опции Reject".to_owned(),
			formula: "Coverage = 1 - r, Risk(r) = risk_0 * (1 - r)^s".to_owned(),
			param_specs: vec![
				ParamSpec::new("n_total", "Поток заявок", "заявок", 0.0, 20_000.0, 100.0, 1000.0),
				ParamSpec::new("reject_rate", "Доля Reject r", "", 0.0, 0.95, 0.05, 0.30),
				ParamSpec::new("base_error", "Базовый риск при r=0", "", 0.01, 0.30, 0.01, 0.08),
				ParamSpec::new("selectivity", "Качество ранжирования s", "", 0.0, 2.0, 0.1, 1.2),
			],
		},
		LabKind::DenomShift => LabModel {
			kind,
			title: "Сдвиг знаменателя при росте Reject (A vs B)".to_owned(),
			formula: "EligFP = FP / (N * (1 - reject))".to_owned(),
			param_specs: vec![
				ParamSpec::new("n_total", "Всего заявок N", "заявок", 0.0, 20_000.0, 100.0, 1000.0),
				ParamSpec::new("reject_a", "Reject модели A", "", 0.0, 0.95, 0.05, 0.20),
				ParamSpec::new("fp_a", "FP модели A", "шт.", 0.0, 1000.0, 1.0, 24.0),
				ParamSpec::new("reject_b", "Reject модели B", "", 0.0, 0.95, 0.05, 0.70),
				ParamSpec::new("fp_b", "FP модели B", "шт.", 0.0, 1000.0, 1.0, 12.0),
			],
		},
		LabKind::LogLoss => LabModel {
			kind,
			title: "Log Loss против Brier при самоуверенной ошибке".to_owned(),
			formula: "LogLoss = -(y*ln(p) + (1-y)*ln(1-p)), Brier = (p-y)^2".to_owned(),
			param_specs: vec![
				ParamSpec::new("y", "Истинный класс y (0 или 1)", "", 0.0, 1.0, 1.0, 1.0),
				ParamSpec::new("p_pred", "Предсказание модели p", "", 0.001, 0.999, 0.01, 0.10),
			],
		},
		LabKind::CalibrationEce => LabModel {
			kind,
			title: "Разрыв калибровки корзины и вклад в ECE".to_owned(),
			formula: "Gap = |p_mean - y_emp|, Brier_bin = (p-y)^2 + y(1-y)".to_owned(),
			param_specs: vec![
				ParamSpec::new("pred_mean", "Средний прогноз в бине", "", 0.01, 0.99, 0.01, 0.80),
				ParamSpec::new("emp_rate", "Фактическая частота", "", 0.0, 1.0, 0.01, 0.62),
				ParamSpec::new("bin_share", "Доля трафика в бине", "", 0.01, 1.0, 0.05, 0.25),
			],
		},
		LabKind::PlattIsotonic => LabModel {
			kind,
			title: "Platt Scaling: калибровка логита sigma(a*z + b)".to_owned(),
			formula: "p_cal = sigmoid(a * z + b)".to_owned(),
			param_specs: vec![
				ParamSpec::new("raw_logit", "Сырой логит z", "", -5.0, 5.0, 0.2, 2.5),
				ParamSpec::new("a", "Масштаб Platt a", "", 0.2, 3.0, 0.1, 0.6),
				ParamSpec::new("b", "Сдвиг Platt b", "", -2.0, 2.0, 0.1, -0.3),
			],
		},
		LabKind::BetaBinomial => LabModel {
			kind,
			title: "Сопряжённое обновление Beta(alpha, beta) + (k, n)".to_owned(),
			formula: "E[p|data] = (alpha0 + k) / (alpha0 + beta0 + n)".to_owned(),
			param_specs: vec![
				ParamSpec::new("alpha0", "Априор alpha0", "", 0.5, 50.0, 0.5, 2.0),
				ParamSpec::new("beta0", "Априор beta0", "", 0.5, 100.0, 0.5, 18.0),
				ParamSpec::new("n", "Новых заявок n", "заявок", 0.0, 500.0, 1.0, 20.0),
				ParamSpec::new("k", "Ошибок в новых k", "ошибок", 0.0, 500.0, 1.0, 4.0),
			],
		},
		LabKind::Shrinkage => LabModel {
			kind,
			title: "Shrinkage редкого сегмента к общему априору".to_owned(),
			formula: "p_shrunk = (k + m*mu) / (n + m)".to_owned(),
			param_specs: vec![
				ParamSpec::new("global_rate", "Глобальная доля mu", "", 0.01, 0.5, 0.01, 0.06),
				ParamSpec::new("prior_strength", "Сила априора m", "заявок", 1.0, 200.0, 5.0, 30.0),
				ParamSpec::new("seg_n", "Заявок в сегменте n", "заявок", 0.0, 500.0, 1.0, 5.0),
				ParamSpec::new("seg_k", "Ошибок в сегменте k", "ошибок", 0.0, 500.0, 1.0, 2.0),
			],
		},
		LabKind::Hierarchical => LabModel {
			kind,
			title: "Частичный пулинг: баланс шума внутри и между сегментами".to_owned(),
			formula: "B = (v_within) / (v_within + tau^2), p_pool = (1-B)*p_seg + B*mu".to_owned(),
			param_specs: vec![
				ParamSpec::new("global_rate", "Общее среднее mu", "", 0.02, 0.40, 0.01, 0.08),
				ParamSpec::new("seg_obs", "Наблюдённая доля сегмента", "", 0.0, 1.0, 0.02, 0.25),
				ParamSpec::new("seg_n", "Размер сегмента n", "заявок", 1.0, 1000.0, 5.0, 20.0),
				ParamSpec::new("tau", "Межсегментный разброс tau", "", 0.01, 0.25, 0.01, 0.04),
			],
		},
		LabKind::LeakageSplits => LabModel {
			kind,
			title: "Оптимизм утечки групп против Group K-Fold".to_owned(),
			formula: "err_leaked = err_true * (1 - 0.75 * leak_frac)".to_owned(),
			param_specs: vec![
				ParamSpec::new("n_groups", "Уникальных клиентов", "групп", 2.0, 1000.0, 10.0, 80.0),
				ParamSpec::new("items_per_group", "Заявок на клиента", "шт.", 1.0, 50.0, 1.0, 10.0),
				ParamSpec::new("leak_frac", "Доля просочившихся групп", "", 0.0, 1.0, 0.05, 0.60),
				ParamSpec::new("true_error", "Честная ошибка Group K-Fold", "", 0.01, 0.30, 0.01, 0.12),
			],
		},
		LabKind::PairedMcNemar => LabModel {
			kind,
			title: "Парное сравнение моделей B > A (тест Макнемара)".to_owned(),
			formula: "chi2 = (|n01 - n10| - 1)^2 / (n01 + n10)".to_owned(),
			param_specs: vec![
				ParamSpec::new("n01", "A ошиблась, B права (n01)", "шт.", 0.0, 500.0, 1.0, 24.0),
				ParamSpec::new("n10", "A права, B ошиблась (n10)", "шт.", 0.0, 500.0, 1.0, 9.0),
				ParamSpec::new("n_total", "Всего общих заявок", "заявок", 1.0, 50_000.0, 50.0, 1000.0),
			],
		},
		LabKind::AbPower => LabModel {
			kind,
			title: "Мощность A/B-теста и требуемый размер выборки".to_owned(),
			formula: "n/arm = ((z_a + z_b)^2 * 2*p*(1-p)) / mde^2".to_owned(),
			param_specs: vec![
				ParamSpec::new("p_base", "Базовая доля ошибок p", "", 0.01, 0.50, 0.01, 0.10),
				ParamSpec::new("mde", "Минимальный эффект MDE", "", 0.005, 0.20, 0.005, 0.02),
				ParamSpec::new("alpha", "Уровень значимости alpha", "", 0.01, 0.10, 0.01, 0.05),
				ParamSpec::new("power", "Мощность теста 1-beta", "", 0.50, 0.95, 0.05, 0.80),
			],
		},
		LabKind::CostThreshold => LabModel {
			kind,
			title: "Матрица цен ошибок и полоса отказа Chow".to_owned(),
			formula: "t* = C_fp/(C_fp+C_fn); Reject: [C_rej/C_fn, 1 - C_rej/C_fp]".to_owned(),
			param_specs: vec![
				ParamSpec::new("cost_fp", "Цена ложного блока C_fp", "ед.", 1.0, 1000.0, 5.0, 20.0),
				ParamSpec::new("cost_fn", "Цена пропуска C_fn", "ед.", 1.0, 1000.0, 5.0, 100.0),
				ParamSpec::new("cost_reject", "Цена ручной проверки C_rej", "ед.", 0.0, 500.0, 2.0, 10.0),
				ParamSpec::new("p_bad", "Калиброванный риск p(bad|x)", "", 0.0, 1.0, 0.02, 0.20),
			],
		},
		LabKind::Conformal => LabModel {
			kind,
			title: "Split Conformal: конечная выборка и гарантия покрытия".to_owned(),
			formula: "q_level = ceil((n_cal + 1)*(1 - alpha)) / n_cal".to_owned(),
			param_specs: vec![
				ParamSpec::new("n_cal", "Калибровочных заявок n_cal", "заявок", 0.0, 5000.0, 10.0, 199.0),
				ParamSpec::new("alpha", "Целевой риск alpha", "", 0.01, 0.30, 0.01, 0.05),
			],
		},
		LabKind::Drift => LabModel {
			kind,
			title: "Prior Shift и индекс стабильности PSI".to_owned(),
			formula: "delta_logit = ln(odds_prod / odds_train), PSI = sum((q-p)ln(q/p))".to_owned(),
			param_specs: vec![
				ParamSpec::new("p_train", "Доля класса на обучении", "", 0.01, 0.99, 0.01, 0.05),
				ParamSpec::new("p_prod", "Доля класса в проде", "", 0.01, 0.99, 0.01, 0.20),
				ParamSpec::new("score_shift", "Сдвиг доли верхнего бина", "", 0.0, 0.45, 0.02, 0.14),
			],
		},
	}
}

fn evaluate_kind(kind: LabKind, params: BTreeMap<String, f64>) -> LabEvaluation {
	let get = |k: &str| params.get(k).copied().unwrap_or(0.0);
	match kind {
		LabKind::LogOdds => {
			let p = get("p").clamp(1e-6, 1.0 - 1e-6);
			let lr = get("lr").max(1e-6);
			let prior_odds = p / (1.0 - p);
			let prior_logit = prior_odds.ln();
			let shift = lr.ln();
			let post_logit = prior_logit + shift;
			let post_p = sigmoid(post_logit);
			LabEvaluation {
				primary_value:  post_p,
				primary_label:  "Апостериорная вероятность p_post".to_owned(),
				primary_format: format!("{:.2}%", post_p * 100.0),
				params,
				metrics: vec![
					LabMetric::num("prior_odds", "Априорные шансы (odds)", prior_odds, 4),
					LabMetric::num("prior_logit", "Априорный log-odds", prior_logit, 3),
					LabMetric::num("logit_shift", "Сдвиг ln(LR)", shift, 3),
					LabMetric::num("post_logit", "Апостериорный log-odds", post_logit, 3),
					LabMetric::pct("post_p", "Апостериорная вероятность", post_p),
				],
				interpretation: format!(
					"Сигнал с LR={lr:.2} прибавляет {shift:+.2} к log-odds: вероятность меняется с {:.1}% до {:.1}%.",
					p * 100.0,
					post_p * 100.0
				),
			}
		},
		LabKind::ExpSigmoid => {
			let z = get("z");
			let temp = get("temp").max(0.05);
			let scaled = z / temp;
			let p = sigmoid(scaled);
			let deriv = p * (1.0 - p) / temp;
			let odds = scaled.clamp(-40.0, 40.0).exp();
			LabEvaluation {
				primary_value:  p,
				primary_label:  "Вероятность sigmoid(z/T)".to_owned(),
				primary_format: format!("{:.2}%", p * 100.0),
				params,
				metrics: vec![
					LabMetric::num("scaled_z", "Масштабированный логит z/T", scaled, 3),
					LabMetric::pct("prob", "Вероятность p", p),
					LabMetric::num("deriv", "Чувствительность dp/dz", deriv, 4),
					LabMetric::num("odds", "Шансы exp(z/T)", odds, 3),
				],
				interpretation: if temp > 1.0 {
					format!(
						"Температура T={temp:.1} смягчает уверенность модели до {:.1}%, снижая риск переуверенности.",
						p * 100.0
					)
				} else if temp < 1.0 {
					format!(
						"Температура T={temp:.1} заостряет логит до {:.1}% — проверьте калибровку на валидации.",
						p * 100.0
					)
				} else {
					format!(
						"При z={z:.2} и T=1.0 вероятность равна {:.1}%, а локальный наклон dp/dz={deriv:.4}.",
						p * 100.0
					)
				},
			}
		},
		LabKind::DerivVectors => {
			let w1 = get("w1");
			let x1 = get("x1");
			let w2 = get("w2");
			let x2 = get("x2");
			let b = get("b");
			let z = w1 * x1 + w2 * x2 + b;
			let p = sigmoid(z);
			let dp_dx1 = p * (1.0 - p) * w1;
			let dp_dx2 = p * (1.0 - p) * w2;
			LabEvaluation {
				primary_value:  dp_dx1,
				primary_label:  "Чувствительность dp/dx1".to_owned(),
				primary_format: format!("{dp_dx1:.4}"),
				params,
				metrics: vec![
					LabMetric::num("dot_z", "Линейный скор z = w·x + b", z, 3),
					LabMetric::pct("prob", "Вероятность p = sigmoid(z)", p),
					LabMetric::num("dp_dx1", "Чувствительность dp/dx1", dp_dx1, 4),
					LabMetric::num("dp_dx2", "Чувствительность dp/dx2", dp_dx2, 4),
				],
				interpretation: format!(
					"При p={:.1}% множитель p(1-p)={:.3}: сдвиг x1 на +0.1 меняет риск примерно на {:+.2} п.п.",
					p * 100.0,
					p * (1.0 - p),
					dp_dx1 * 10.0
				),
			}
		},
		LabKind::CondProb => {
			let p_a = get("p_a").clamp(0.0, 1.0);
			let p_b_a = get("p_b_given_a").clamp(0.0, 1.0);
			let p_b_na = get("p_b_given_not_a").clamp(0.0, 1.0);
			let p_b = p_b_a * p_a + p_b_na * (1.0 - p_a);
			let p_a_b = safe_div(p_b_a * p_a, p_b);
			let ratio = safe_div(p_b_a, p_a_b);
			LabEvaluation {
				primary_value:  p_a_b,
				primary_label:  "Обратная вероятность P(A|B)".to_owned(),
				primary_format: format!("{:.2}%", p_a_b * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("p_b_given_a", "Прямая P(B|A)", p_b_a),
					LabMetric::pct("p_b", "Частота сигнала P(B)", p_b),
					LabMetric::pct("p_a_given_b", "Обратная P(A|B)", p_a_b),
					LabMetric::num("asymmetry", "Разрыв P(B|A) / P(A|B)", ratio, 2),
				],
				interpretation: format!(
					"Хотя сигнал срабатывает на {:.0}% нарушений, из-за P(A)={:.1}% реальный риск при сигнале всего {:.1}%.",
					p_b_a * 100.0,
					p_a * 100.0,
					p_a_b * 100.0
				),
			}
		},
		LabKind::BaseRate => {
			let pi = get("base_rate").clamp(0.0, 1.0);
			let tpr = get("sensitivity").clamp(0.0, 1.0);
			let fpr = get("fpr").clamp(0.0, 1.0);
			let tp_rate = pi * tpr;
			let fp_rate = (1.0 - pi) * fpr;
			let alert_rate = tp_rate + fp_rate;
			let ppv = safe_div(tp_rate, alert_rate);
			let fdr = if alert_rate > 0.0 { 1.0 - ppv } else { 0.0 };
			LabEvaluation {
				primary_value:  ppv,
				primary_label:  "Точность тревоги PPV = P(bad|alert)".to_owned(),
				primary_format: format!("{:.2}%", ppv * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("ppv", "PPV = P(bad|alert)", ppv),
					LabMetric::pct("fdr", "Доля ложных тревог FDR", fdr),
					LabMetric::pct("alert_rate", "Доля всех тревог", alert_rate),
					LabMetric::num("tp_per_10k", "Верных блоков на 10 000", tp_rate * 10_000.0, 1),
					LabMetric::num("fp_per_10k", "Ложных блоков на 10 000", fp_rate * 10_000.0, 1),
				],
				interpretation: format!(
					"При базовой частоте {:.2}% на 10 000 заявок приходит {:.0} истинных и {:.0} ложных тревог (PPV={:.1}%).",
					pi * 100.0,
					tp_rate * 10_000.0,
					fp_rate * 10_000.0,
					ppv * 100.0
				),
			}
		},
		LabKind::ThreeDenoms => {
			let n_total = get("n_total").max(0.0);
			let base_rate = get("base_rate").clamp(0.0, 1.0);
			let reject_rate = get("reject_rate").clamp(0.0, 1.0);
			let tp = get("tp_count").max(0.0);
			let fp = get("fp_count").max(0.0);

			let n_neg = (n_total * (1.0 - base_rate)).max(0.0);
			let n_elig = (n_total * (1.0 - reject_rate)).max(0.0);
			let n_pred_pos = tp + fp;

			let fpr_neg = safe_div(fp, n_neg).clamp(0.0, 1.0);
			let fp_elig = safe_div(fp, n_elig).clamp(0.0, 1.0);
			let fdr = safe_div(fp, n_pred_pos).clamp(0.0, 1.0);

			let interpretation = if n_total <= 0.0 {
				"Выборка пуста (N_total = 0): все три знаменателя равны 0, сначала нужны данные."
					.to_owned()
			} else if n_elig < 1.0 {
				"Почти весь поток ушёл в Reject (N_elig < 1): метрика FP/N_elig теряет смысл."
					.to_owned()
			} else if fp <= 0.0 {
				format!(
					"При FP=0 все три точечные доли равны 0%, но при N_elig={n_elig:.0} нужно проверить верхнюю границу 3/N_elig={:.2}%.",
					(3.0 / n_elig).min(1.0) * 100.0
				)
			} else {
				format!(
					"Одни и те же {fp:.0} FP дают {:.2}% по N_neg ({n_neg:.0}), {:.2}% по N_elig ({n_elig:.0}) и {:.1}% по N_pred+ ({n_pred_pos:.0}).",
					fpr_neg * 100.0,
					fp_elig * 100.0,
					fdr * 100.0
				)
			};

			LabEvaluation {
				primary_value: fp_elig,
				primary_label: "Доля FP среди авто-решений (FP/N_elig)".to_owned(),
				primary_format: format!("{:.2}%", fp_elig * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("fp_over_n_neg", "FP / N_neg (FPR)", fpr_neg),
					LabMetric::pct("fp_over_n_elig", "FP / N_elig (авто-поток)", fp_elig),
					LabMetric::pct("fp_over_n_pred_pos", "FP / N_pred+ (FDR)", fdr),
					LabMetric::num("n_neg", "Знаменатель N_neg", n_neg, 0),
					LabMetric::num("n_elig", "Знаменатель N_elig", n_elig, 0),
					LabMetric::num("n_pred_pos", "Знаменатель N_pred+", n_pred_pos, 0),
				],
				interpretation,
			}
		},
		LabKind::BernoulliBinom => {
			let n = get("n").round().max(0.0) as u64;
			let k = (get("k").round().max(0.0) as u64).min(n);
			let p = get("p").clamp(1e-6, 1.0 - 1e-6);
			let pmf = if n == 0 { 1.0 } else { binom_pmf(n, k, p) };
			let mean = (n as f64) * p;
			let std = ((n as f64) * p * (1.0 - p)).sqrt();
			let beta_mean = ((k as f64) + 1.0) / ((n as f64) + 2.0);
			LabEvaluation {
				primary_value:  pmf,
				primary_label:  "Вероятность P(X = k)".to_owned(),
				primary_format: format!("{:.2}%", pmf * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("pmf", "P(X = k)", pmf),
					LabMetric::num("expected_k", "Матожидание n*p", mean, 2),
					LabMetric::num("std_k", "Разброс sqrt(np(1-p))", std, 2),
					LabMetric::pct("beta_mean", "Бета-среднее (k+1)/(n+2)", beta_mean),
				],
				interpretation: if n == 0 {
					"При n=0 данных ещё нет: равномерный априор Beta(1,1) даёт оценку 50%."
						.to_owned()
				} else {
					format!(
						"Из {n} заявок при p={:.1}% ожидается {mean:.1}±{std:.1} ошибок; ровно {k} выпадает с шансом {:.1}%.",
						p * 100.0,
						pmf * 100.0
					)
				},
			}
		},
		LabKind::ExpectVar => {
			let p_tail = get("p_tail").clamp(0.0, 1.0);
			let normal = get("normal_cost").max(0.0);
			let tail = get("tail_cost").max(0.0);
			let expected = (1.0 - p_tail) * normal + p_tail * tail;
			let var = (1.0 - p_tail) * (normal - expected).powi(2)
				+ p_tail * (tail - expected).powi(2);
			let std = var.sqrt();
			let tail_share = safe_div(p_tail * tail, expected);
			let median = if p_tail < 0.5 { normal } else { tail };
			LabEvaluation {
				primary_value:  expected,
				primary_label:  "Матожидание потерь E[L]".to_owned(),
				primary_format: format!("{expected:.2} ед."),
				params,
				metrics: vec![
					LabMetric::num("expected", "Матожидание E[L]", expected, 2),
					LabMetric::num("median", "Медиана потерь", median, 2),
					LabMetric::num("std", "Станд. отклонение", std, 2),
					LabMetric::pct("tail_share", "Доля хвоста в E[L]", tail_share),
				],
				interpretation: format!(
					"Медиана всего {median:.0} ед., но редкий хвост ({:.1}%) формирует {:.0}% среднего ущерба ({expected:.1} ед.).",
					p_tail * 100.0,
					tail_share * 100.0
				),
			}
		},
		LabKind::LlnCltMc => {
			let p = get("p").clamp(0.0, 1.0);
			let n = get("n").max(1.0);
			let se = (p * (1.0 - p) / n).sqrt();
			let half_width = 1.96 * se;
			let n_for_half = n * 4.0;
			LabEvaluation {
				primary_value:  half_width,
				primary_label:  "Полуширина 95% интервала ЦПТ".to_owned(),
				primary_format: format!("±{:.2} п.п.", half_width * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("se", "Стандартная ошибка SE", se),
					LabMetric::pct("half_width_95", "95% полуширина (1.96*SE)", half_width),
					LabMetric::num("n_quadruple", "Нужно n для точности 2x", n_for_half, 0),
				],
				interpretation: format!(
					"На n={n:.0} погрешность ±{:.2} п.п.; чтобы сузить её вдвое, потребуется {n_for_half:.0} заявок (закон 4x).",
					half_width * 100.0
				),
			}
		},
		LabKind::SamplingBias => {
			let true_r = get("true_rate").clamp(0.0, 1.0);
			let obs_bad = get("obs_bad").clamp(1e-6, 1.0);
			let obs_good = get("obs_good").clamp(1e-6, 1.0);
			let num = true_r * obs_bad;
			let den = num + (1.0 - true_r) * obs_good;
			let obs_rate = safe_div(num, den);
			let distortion = safe_div(obs_rate, true_r);
			LabEvaluation {
				primary_value:  obs_rate,
				primary_label:  "Наблюдаемая (смещённая) доля".to_owned(),
				primary_format: format!("{:.2}%", obs_rate * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("true_rate", "Истинная доля сбоев", true_r),
					LabMetric::pct("obs_rate", "Наблюдаемая доля", obs_rate),
					LabMetric::num("distortion_ratio", "Коэффициент искажения", distortion, 2),
				],
				interpretation: format!(
					"Из-за разной видимости исходов отчёт показывает {:.1}% вместо истинных {:.1}% (искажение {distortion:.2}x).",
					obs_rate * 100.0,
					true_r * 100.0
				),
			}
		},
		LabKind::WilsonCi => {
			let n = get("n").round().max(0.0);
			let k = get("k").round().clamp(0.0, n);
			let z = get("z").max(0.5);
			if n <= 0.0 {
				return LabEvaluation {
					primary_value: 1.0,
					primary_label: "Верхняя граница Уилсона".to_owned(),
					primary_format: "100.00%".to_owned(),
					params,
					metrics: vec![
						LabMetric::pct("point", "Точечная доля k/n", 0.0),
						LabMetric::pct("wilson_lo", "Нижняя граница Уилсона", 0.0),
						LabMetric::pct("wilson_hi", "Верхняя граница Уилсона", 1.0),
						LabMetric::pct("wald_hi", "Наивный Wald (верх)", 0.0),
					],
					interpretation: "При n=0 любая доля от 0% до 100% совместима с отсутствием данных."
						.to_owned(),
				};
			}
			let p_hat = k / n;
			let (lo, hi) = wilson_interval(k, n, z);
			let wald_hi = (p_hat + z * (p_hat * (1.0 - p_hat) / n).sqrt()).clamp(0.0, 1.0);
			LabEvaluation {
				primary_value:  hi,
				primary_label:  "Верхняя граница Уилсона".to_owned(),
				primary_format: format!("{:.2}%", hi * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("point", "Точечная доля k/n", p_hat),
					LabMetric::pct("wilson_lo", "Нижняя граница Уилсона", lo),
					LabMetric::pct("wilson_hi", "Верхняя граница Уилсона", hi),
					LabMetric::pct("wald_hi", "Наивный Wald (верх)", wald_hi),
				],
				interpretation: if k <= 0.0 {
					format!(
						"При 0/{n:.0} наивный Wald ломается в 0%, тогда как Уилсон честно держит верхний потолок {:.2}%.",
						hi * 100.0
					)
				} else {
					format!(
						"При {k:.0}/{n:.0} (точка {:.2}%) интервал Уилсона [{:.2}%; {:.2}%] не схлопывается у границ.",
						p_hat * 100.0,
						lo * 100.0,
						hi * 100.0
					)
				},
			}
		},
		LabKind::RuleOfThreeBoot => {
			let n = get("n").round().max(0.0);
			let alpha = get("alpha").clamp(0.001, 0.5);
			let (exact_upper, approx_rule) = if n <= 0.0 {
				(1.0, 1.0)
			} else {
				let exact = (1.0 - alpha.powf(1.0 / n)).clamp(0.0, 1.0);
				let rule = ((-alpha.ln()) / n).clamp(0.0, 1.0);
				(exact, rule)
			};
			let n_for_1pct = ((-alpha.ln()) / 0.01).ceil();
			LabEvaluation {
				primary_value:  exact_upper,
				primary_label:  "Точная верхняя граница при k=0".to_owned(),
				primary_format: format!("{:.2}%", exact_upper * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("exact_upper", "Точная 1 - alpha^(1/n)", exact_upper),
					LabMetric::pct("rule_approx", "Приближение -ln(alpha)/n", approx_rule),
					LabMetric::num("n_for_1pct", "Нужно n для потолка <= 1%", n_for_1pct, 0),
				],
				interpretation: if n <= 0.0 {
					"При n=0 нет наблюдений — верхняя граница риска равна 100%.".to_owned()
				} else {
					format!(
						"Ноль ошибок на n={n:.0} не означает 0% риска: с доверием {:.0}% реальная доля может быть до {:.2}% (обычный bootstrap на нулях сломается).",
						(1.0 - alpha) * 100.0,
						exact_upper * 100.0
					)
				},
			}
		},
		LabKind::ConfMatrix => {
			let tp = get("tp").max(0.0);
			let fp = get("fp").max(0.0);
			let fn_c = get("fn").max(0.0);
			let tn = get("tn").max(0.0);
			let precision = safe_div(tp, tp + fp);
			let recall = safe_div(tp, tp + fn_c);
			let fpr = safe_div(fp, fp + tn);
			let fdr = safe_div(fp, tp + fp);
			let f1 = safe_div(2.0 * precision * recall, precision + recall);
			LabEvaluation {
				primary_value:  precision,
				primary_label:  "Precision = TP/(TP+FP)".to_owned(),
				primary_format: format!("{:.2}%", precision * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("precision", "Precision", precision),
					LabMetric::pct("recall", "Recall (TPR)", recall),
					LabMetric::pct("fpr", "FPR = FP/(FP+TN)", fpr),
					LabMetric::pct("fdr", "FDR = FP/(TP+FP)", fdr),
					LabMetric::pct("f1", "F1-мера", f1),
				],
				interpretation: format!(
					"Из заблокированных заявок верны {:.1}% (FDR={:.1}%), при этом FPR по хорошим заявкам равен {:.2}%.",
					precision * 100.0,
					fdr * 100.0,
					fpr * 100.0
				),
			}
		},
		LabKind::RejectOption => {
			let n_total = get("n_total").max(0.0);
			let reject = get("reject_rate").clamp(0.0, 0.99);
			let base_err = get("base_error").clamp(0.0, 1.0);
			let sel = get("selectivity").max(0.0);
			let coverage = (1.0 - reject).clamp(0.0, 1.0);
			let selective_risk = if coverage <= 0.0 {
				0.0
			} else {
				(base_err * coverage.powf(sel)).clamp(0.0, 1.0)
			};
			let auto_count = n_total * coverage;
			let manual_count = n_total * reject;
			let auto_errors = auto_count * selective_risk;
			LabEvaluation {
				primary_value:  selective_risk,
				primary_label:  "Selective Risk (ошибка на авто-потоке)".to_owned(),
				primary_format: format!("{:.2}%", selective_risk * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("coverage", "Покрытие авто-триажа (Coverage)", coverage),
					LabMetric::pct("selective_risk", "Selective Risk", selective_risk),
					LabMetric::num("auto_errors", "Ошибок в авто-потоке", auto_errors, 1),
					LabMetric::num("manual_load", "Нагрузка на модераторов", manual_count, 0),
				],
				interpretation: format!(
					"Отправляя {:.0}% сомнительных заявок в Reject ({manual_count:.0} шт.), снижаем риск авто-потока с {:.1}% до {:.2}% при покрытии {:.0}%.",
					reject * 100.0,
					base_err * 100.0,
					selective_risk * 100.0,
					coverage * 100.0
				),
			}
		},
		LabKind::DenomShift => {
			let n = get("n_total").max(0.0);
			let rej_a = get("reject_a").clamp(0.0, 0.99);
			let fp_a = get("fp_a").max(0.0);
			let rej_b = get("reject_b").clamp(0.0, 0.99);
			let fp_b = get("fp_b").max(0.0);
			let elig_a = n * (1.0 - rej_a);
			let elig_b = n * (1.0 - rej_b);
			let rate_total_a = safe_div(fp_a, n);
			let rate_total_b = safe_div(fp_b, n);
			let rate_elig_a = safe_div(fp_a, elig_a);
			let rate_elig_b = safe_div(fp_b, elig_b);
			let delta_elig = rate_elig_b - rate_elig_a;
			LabEvaluation {
				primary_value:  rate_elig_b,
				primary_label:  "FP/N_elig модели B".to_owned(),
				primary_format: format!("{:.2}%", rate_elig_b * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("fp_total_a", "A: FP / N_total", rate_total_a),
					LabMetric::pct("fp_total_b", "B: FP / N_total", rate_total_b),
					LabMetric::pct("fp_elig_a", "A: FP / N_elig", rate_elig_a),
					LabMetric::pct("fp_elig_b", "B: FP / N_elig", rate_elig_b),
					LabMetric::pct("delta_elig", "Разница B - A по N_elig", delta_elig),
				],
				interpretation: if rate_total_b < rate_total_a && rate_elig_b > rate_elig_a {
					format!(
						"Парадокс знаменателя: по N_total модель B кажется лучше ({:.2}% < {:.2}%), но на авто-потоке N_elig она ХУЖЕ ({:.2}% > {:.2}%)!",
						rate_total_b * 100.0,
						rate_total_a * 100.0,
						rate_elig_b * 100.0,
						rate_elig_a * 100.0
					)
				} else {
					format!(
						"Сравнивать модели нужно на фиксированном Coverage: A даёт {:.2}% на N_elig={elig_a:.0}, B даёт {:.2}% на N_elig={elig_b:.0}.",
						rate_elig_a * 100.0,
						rate_elig_b * 100.0
					)
				},
			}
		},
		LabKind::LogLoss => {
			let y = if get("y") >= 0.5 { 1.0 } else { 0.0 };
			let p = get("p_pred").clamp(1e-6, 1.0 - 1e-6);
			let log_loss = -(y * p.ln() + (1.0 - y) * (1.0 - p).ln());
			let brier = (p - y).powi(2);
			let ratio_vs_half = log_loss / 2.0_f64.ln();
			LabEvaluation {
				primary_value:  log_loss,
				primary_label:  "Log Loss (нат)".to_owned(),
				primary_format: format!("{log_loss:.3}"),
				params,
				metrics: vec![
					LabMetric::num("log_loss", "Log Loss", log_loss, 4),
					LabMetric::num("brier", "Brier Score", brier, 4),
					LabMetric::num("vs_coin", "Отношение к p=0.5", ratio_vs_half, 2),
				],
				interpretation: format!(
					"При y={y:.0} и прогнозе p={p:.3} Log Loss={log_loss:.3} ({ratio_vs_half:.2}x от базового ln 2): уверенная ошибка штрафуется логарифмически резко."
				),
			}
		},
		LabKind::CalibrationEce => {
			let pred = get("pred_mean").clamp(0.0, 1.0);
			let emp = get("emp_rate").clamp(0.0, 1.0);
			let share = get("bin_share").clamp(0.0, 1.0);
			let gap = (pred - emp).abs();
			let ece_part = share * gap;
			let reliability = (pred - emp).powi(2);
			let uncertainty = emp * (1.0 - emp);
			let bin_brier = reliability + uncertainty;
			LabEvaluation {
				primary_value:  gap,
				primary_label:  "Разрыв калибровки |p - y_emp|".to_owned(),
				primary_format: format!("{:.2} п.п.", gap * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("cal_gap", "Разрыв калибровки бина", gap),
					LabMetric::pct("ece_contrib", "Вклад бина в ECE", ece_part),
					LabMetric::num("reliability", "Reliability (p-y)^2", reliability, 4),
					LabMetric::num("bin_brier", "Brier внутри бина", bin_brier, 4),
				],
				interpretation: format!(
					"Прогноз {:.0}% при факте {:.0}% даёт разрыв {:.1} п.п. и вклад {:.2} п.п. в ECE (при доле трафика {:.0}%).",
					pred * 100.0,
					emp * 100.0,
					gap * 100.0,
					ece_part * 100.0,
					share * 100.0
				),
			}
		},
		LabKind::PlattIsotonic => {
			let z = get("raw_logit");
			let a = get("a");
			let b = get("b");
			let p_raw = sigmoid(z);
			let p_cal = sigmoid(a * z + b);
			let shift = p_cal - p_raw;
			LabEvaluation {
				primary_value:  p_cal,
				primary_label:  "Калиброванная вероятность Platt".to_owned(),
				primary_format: format!("{:.2}%", p_cal * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("p_raw", "Сырая sigmoid(z)", p_raw),
					LabMetric::pct("p_cal", "Platt sigmoid(a*z+b)", p_cal),
					LabMetric::pct("delta_p", "Коррекция вероятности", shift),
				],
				interpretation: format!(
					"Platt (a={a:.2}, b={b:+.2}) сдвигает прогноз с {:.1}% до {:.1}% без потери порядка (AUC не меняется).",
					p_raw * 100.0,
					p_cal * 100.0
				),
			}
		},
		LabKind::BetaBinomial => {
			let a0 = get("alpha0").max(0.01);
			let b0 = get("beta0").max(0.01);
			let n = get("n").round().max(0.0);
			let k = get("k").round().clamp(0.0, n);
			let a1 = a0 + k;
			let b1 = b0 + (n - k);
			let prior_mean = a0 / (a0 + b0);
			let post_mean = a1 / (a1 + b1);
			let post_sd = ((a1 * b1) / ((a1 + b1).powi(2) * (a1 + b1 + 1.0))).sqrt();
			let ci_lo = (post_mean - 1.96 * post_sd).clamp(0.0, 1.0);
			let ci_hi = (post_mean + 1.96 * post_sd).clamp(0.0, 1.0);
			LabEvaluation {
				primary_value:  post_mean,
				primary_label:  "Апостериорное среднее Beta".to_owned(),
				primary_format: format!("{:.2}%", post_mean * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("prior_mean", "Априорное среднее", prior_mean),
					LabMetric::pct("post_mean", "Апостериорное среднее", post_mean),
					LabMetric::pct("post_sd", "Апостериорное std", post_sd),
					LabMetric::text_num(
						"cred_approx",
						"Прибл. 95% интервал",
						ci_hi,
						format!("[{:.1}%; {:.1}%]", ci_lo * 100.0, ci_hi * 100.0),
					),
					LabMetric::num("ess", "Эффективная выборка alpha1+beta1", a1 + b1, 1),
				],
				interpretation: format!(
					"После {k:.0}/{n:.0} новых наблюдений Beta({a0:.1},{b0:.1}) переходит в Beta({a1:.1},{b1:.1}) со средним {:.2}%.",
					post_mean * 100.0
				),
			}
		},
		LabKind::Shrinkage => {
			let mu = get("global_rate").clamp(0.0, 1.0);
			let m = get("prior_strength").max(0.01);
			let n = get("seg_n").round().max(0.0);
			let k = get("seg_k").round().clamp(0.0, n);
			let mle = safe_div(k, n);
			let shrunk = (k + m * mu) / (n + m);
			let weight_prior = m / (n + m);
			LabEvaluation {
				primary_value:  shrunk,
				primary_label:  "Сглаженная оценка (Shrinkage)".to_owned(),
				primary_format: format!("{:.2}%", shrunk * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("mle", "Наивная MLE k/n", mle),
					LabMetric::pct("shrunk", "Оценка со shrinkage", shrunk),
					LabMetric::pct("prior_weight", "Вес априора m/(n+m)", weight_prior),
				],
				interpretation: format!(
					"На малом сегменте (n={n:.0}) априор держит {:.0}% веса, удерживая оценку у {:.1}% вместо шумных {:.1}%.",
					weight_prior * 100.0,
					shrunk * 100.0,
					mle * 100.0
				),
			}
		},
		LabKind::Hierarchical => {
			let mu = get("global_rate").clamp(0.01, 0.99);
			let seg_obs = get("seg_obs").clamp(0.0, 1.0);
			let n = get("seg_n").max(1.0);
			let tau = get("tau").max(1e-4);
			let v_within = mu * (1.0 - mu) / n;
			let v_between = tau * tau;
			let pooling_b = v_within / (v_within + v_between);
			let pooled = (1.0 - pooling_b) * seg_obs + pooling_b * mu;
			LabEvaluation {
				primary_value:  pooled,
				primary_label:  "Частично пулированная оценка".to_owned(),
				primary_format: format!("{:.2}%", pooled * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("pooled", "Иерархическая оценка", pooled),
					LabMetric::pct("pooling_factor", "Фактор пулинга B", pooling_b),
					LabMetric::num("v_within", "Шум выборки v_within", v_within, 5),
					LabMetric::num("v_between", "Реальный разброс tau^2", v_between, 5),
				],
				interpretation: format!(
					"При n={n:.0} и межсегментном tau={tau:.2} фактор пулинга B={:.0}%: оценка стягивается с {:.1}% к {:.1}%.",
					pooling_b * 100.0,
					seg_obs * 100.0,
					pooled * 100.0
				),
			}
		},
		LabKind::LeakageSplits => {
			let groups = get("n_groups").max(1.0);
			let per_g = get("items_per_group").max(1.0);
			let leak = get("leak_frac").clamp(0.0, 1.0);
			let true_err = get("true_error").clamp(0.0, 1.0);
			let leaked_err = (true_err * (1.0 - 0.75 * leak)).clamp(0.0, 1.0);
			let optimism_gap = (true_err - leaked_err).max(0.0);
			let total_rows = groups * per_g;
			LabEvaluation {
				primary_value:  optimism_gap,
				primary_label:  "Скрытый разрыв оптимизма".to_owned(),
				primary_format: format!("+{:.2} п.п.", optimism_gap * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("leaked_err", "Ошибка на случайном сплите", leaked_err),
					LabMetric::pct("true_err", "Честная ошибка Group K-Fold", true_err),
					LabMetric::pct("optimism_gap", "Иллюзия качества (разрыв)", optimism_gap),
					LabMetric::num("total_rows", "Строк в датасете", total_rows, 0),
				],
				interpretation: format!(
					"Когда {:.0}% клиентов попали в train и val, валидация занижает ошибку до {:.1}% вместо честных {:.1}%.",
					leak * 100.0,
					leaked_err * 100.0,
					true_err * 100.0
				),
			}
		},
		LabKind::PairedMcNemar => {
			let n01 = get("n01").round().max(0.0) as u64;
			let n10 = get("n10").round().max(0.0) as u64;
			let n_total = get("n_total").max(1.0);
			let disc = n01 + n10;
			let diff = (n01 as f64) - (n10 as f64);
			let chi2 = if disc == 0 {
				0.0
			} else {
				let adj = (diff.abs() - 1.0).max(0.0);
				adj * adj / (disc as f64)
			};
			let p_val = mcnemar_two_sided_p(n01, n10);
			let net_gain = diff / n_total;
			LabEvaluation {
				primary_value:  p_val,
				primary_label:  "Двусторонний p-value Макнемара".to_owned(),
				primary_format: format!("{p_val:.4}"),
				params,
				metrics: vec![
					LabMetric::num("discordant", "Несовпадающих пар (n01+n10)", disc as f64, 0),
					LabMetric::num("chi2_cc", "Статистика chi2 (с поправкой)", chi2, 3),
					LabMetric::num("p_value", "Точный p-value (2-sided)", p_val, 4),
					LabMetric::pct("net_gain", "Чистый выигрыш B - A", net_gain),
				],
				interpretation: if disc == 0 {
					"Модели дали идентичные ответы на всех заявках (0 несовпадающих пар).".to_owned()
				} else if p_val < 0.05 {
					format!(
						"Перевес {n01} против {n10} статистически значим (p={p_val:.4} < 0.05): различие не объясняется шумом."
					)
				} else {
					format!(
						"При {n01} против {n10} p={p_val:.4} >= 0.05: несовпадающих пар пока недостаточно для уверенного вывода B > A."
					)
				},
			}
		},
		LabKind::AbPower => {
			let p = get("p_base").clamp(0.001, 0.999);
			let mde = get("mde").max(0.001);
			let alpha = get("alpha").clamp(0.001, 0.25);
			let power = get("power").clamp(0.1, 0.995);
			let z_alpha = normal_quantile(1.0 - alpha / 2.0);
			let z_beta = normal_quantile(power);
			let p2 = (p - mde).clamp(0.001, 0.999);
			let var_sum = p * (1.0 - p) + p2 * (1.0 - p2);
			let n_per_arm = ((z_alpha + z_beta).powi(2) * var_sum / (mde * mde)).ceil();
			let total_n = 2.0 * n_per_arm;
			let days_at_500 = total_n / 500.0;
			LabEvaluation {
				primary_value:  n_per_arm,
				primary_label:  "Нужно заявок на одну ветку A/B".to_owned(),
				primary_format: format!("{n_per_arm:.0} заявок"),
				params,
				metrics: vec![
					LabMetric::num("n_per_arm", "Заявок на ветку", n_per_arm, 0),
					LabMetric::num("n_total", "Всего заявок (A+B)", total_n, 0),
					LabMetric::num("days_500", "Дней при 500 заявках/день", days_at_500, 1),
				],
				interpretation: format!(
					"Чтобы надёжно (мощность {:.0}%) поймать сдвиг {:.1} п.п. от {:.1}%, нужно {n_per_arm:.0} заявок на ветку ({days_at_500:.1} дн.).",
					power * 100.0,
					mde * 100.0,
					p * 100.0
				),
			}
		},
		LabKind::CostThreshold => {
			let c_fp = get("cost_fp").max(0.01);
			let c_fn = get("cost_fn").max(0.01);
			let c_rej = get("cost_reject").max(0.0);
			let p_bad = get("p_bad").clamp(0.0, 1.0);

			let t_star = c_fp / (c_fp + c_fn);
			let t_low = (c_rej / c_fn).clamp(0.0, 1.0);
			let t_high = (1.0 - c_rej / c_fp).clamp(0.0, 1.0);
			let has_reject_band = t_low < t_high;

			let cost_approve = p_bad * c_fn;
			let cost_block = (1.0 - p_bad) * c_fp;
			let cost_reject = c_rej;

			let action = if cost_approve <= cost_block && cost_approve <= cost_reject {
				"Авто-одобрить"
			} else if cost_reject <= cost_block {
				"Reject (ручная проверка)"
			} else {
				"Авто-блокировать"
			};
			let min_cost = cost_approve.min(cost_block).min(cost_reject);

			LabEvaluation {
				primary_value:  t_star,
				primary_label:  "Оптимальный бинарный порог t*".to_owned(),
				primary_format: format!("{:.2}%", t_star * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("t_star", "Бинарный порог C_fp/(C_fp+C_fn)", t_star),
					LabMetric::pct("t_low", "Нижняя граница Reject", if has_reject_band { t_low } else { t_star }),
					LabMetric::pct("t_high", "Верхняя граница Reject", if has_reject_band { t_high } else { t_star }),
					LabMetric::num("cost_approve", "Ожид. цена Approve", cost_approve, 2),
					LabMetric::num("cost_reject", "Цена Reject", cost_reject, 2),
					LabMetric::num("cost_block", "Ожид. цена Block", cost_block, 2),
					LabMetric::text_num("best_action", "Оптимальное решение", min_cost, action.to_owned()),
				],
				interpretation: if has_reject_band {
					format!(
						"Полоса Reject: [{:.1}%; {:.1}%]. При p={:.0}% оптимум — «{action}» (ожидаемая цена {min_cost:.1} ед.).",
						t_low * 100.0,
						t_high * 100.0,
						p_bad * 100.0
					)
				} else {
					format!(
						"Ручная проверка слишком дорога (C_rej={c_rej:.0}): полоса Reject схлопывается в один порог t*={:.1}% -> «{action}».",
						t_star * 100.0
					)
				},
			}
		},
		LabKind::Conformal => {
			let n_cal = get("n_cal").round().max(0.0);
			let alpha = get("alpha").clamp(0.001, 0.5);
			let min_n = (1.0 / alpha - 1.0).ceil().max(1.0);
			let (q_level, cov_lo, cov_hi) = if n_cal <= 0.0 {
				(1.0, 1.0 - alpha, 1.0)
			} else {
				let rank = ((n_cal + 1.0) * (1.0 - alpha)).ceil();
				let q = (rank / n_cal).clamp(0.0, 1.0);
				let lo = 1.0 - alpha;
				let hi = (lo + 1.0 / (n_cal + 1.0)).min(1.0);
				(q, lo, hi)
			};
			LabEvaluation {
				primary_value:  q_level,
				primary_label:  "Конформный уровень квантиля q_hat".to_owned(),
				primary_format: format!("{:.2}%", q_level * 100.0),
				params,
				metrics: vec![
					LabMetric::pct("q_level", "Квантиль на калибровке", q_level),
					LabMetric::pct("cov_lo", "Нижняя гарантия 1-alpha", cov_lo),
					LabMetric::pct("cov_hi", "Верхняя граница 1-alpha+1/(n+1)", cov_hi),
					LabMetric::num("min_n", "Мин. n_cal для конечного порога", min_n, 0),
				],
				interpretation: if n_cal < min_n {
					format!(
						"При n_cal={n_cal:.0} < {min_n:.0} конформный порог вырождается в бесконечность (100%): нужно больше калибровочных данных."
					)
				} else {
					format!(
						"При exchangeability и n_cal={n_cal:.0} покрытие гарантированно лежит в [{:.2}%; {:.2}%] без допущений о распределении.",
						cov_lo * 100.0,
						cov_hi * 100.0
					)
				},
			}
		},
		LabKind::Drift => {
			let p_train = get("p_train").clamp(1e-4, 1.0 - 1e-4);
			let p_prod = get("p_prod").clamp(1e-4, 1.0 - 1e-4);
			let shift = get("score_shift").clamp(0.0, 0.49);
			let odds_train = p_train / (1.0 - p_train);
			let odds_prod = p_prod / (1.0 - p_prod);
			let odds_mult = odds_prod / odds_train;
			let delta_logit = odds_mult.ln();

			// Two-bin PSI comparing base [0.5, 0.5] vs shifted [0.5 + shift, 0.5 - shift]
			let p1 = 0.5_f64;
			let q1 = (0.5 + shift).clamp(1e-4, 1.0 - 1e-4);
			let q2 = (1.0 - q1).clamp(1e-4, 1.0 - 1e-4);
			let psi = (q1 - p1) * (q1 / p1).ln() + (q2 - p1) * (q2 / p1).ln();
			let psi_band = if psi < 0.10 {
				"Стабильно (<0.10)"
			} else if psi < 0.25 {
				"Умеренный сдвиг (0.10-0.25)"
			} else {
				"Тревога дрейфа (>=0.25)"
			};
			LabEvaluation {
				primary_value:  delta_logit,
				primary_label:  "Поправка логита при Prior Shift".to_owned(),
				primary_format: format!("{delta_logit:+.3}"),
				params,
				metrics: vec![
					LabMetric::num("odds_mult", "Множитель шансов prod/train", odds_mult, 3),
					LabMetric::num("delta_logit", "Поправка логита delta", delta_logit, 3),
					LabMetric::num("psi", "Индекс стабильности PSI", psi, 3),
					LabMetric::text_num("psi_status", "Статус PSI", psi, psi_band.to_owned()),
				],
				interpretation: format!(
					"Рост базовой частоты с {:.1}% до {:.1}% требует сдвига логита на {delta_logit:+.2}; индекс PSI={psi:.3} ({psi_band}).",
					p_train * 100.0,
					p_prod * 100.0
				),
			}
		},
	}
}

/// Logistic sigmoid function `1 / (1 + exp(-z))`.
pub fn sigmoid(z: f64) -> f64 {
	if z >= 0.0 {
		1.0 / (1.0 + (-z).exp())
	} else {
		let ez = z.exp();
		ez / (1.0 + ez)
	}
}

/// Exact Wilson score confidence interval `(lower, upper)` for `k` successes in `n` trials.
pub fn wilson_interval(k: f64, n: f64, z: f64) -> (f64, f64) {
	if n <= 0.0 {
		return (0.0, 1.0);
	}
	let p = (k / n).clamp(0.0, 1.0);
	let z2 = z * z;
	let denom = 1.0 + z2 / n;
	let center = (p + z2 / (2.0 * n)) / denom;
	let margin = (z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt()) / denom;
	((center - margin).clamp(0.0, 1.0), (center + margin).clamp(0.0, 1.0))
}

/// Exact binomial PMF `P(X = k)` for `X ~ Binomial(n, p)` via log-factorials.
pub fn binom_pmf(n: u64, k: u64, p: f64) -> f64 {
	if k > n {
		return 0.0;
	}
	let p = p.clamp(0.0, 1.0);
	if p == 0.0 {
		return if k == 0 { 1.0 } else { 0.0 };
	}
	if p == 1.0 {
		return if k == n { 1.0 } else { 0.0 };
	}
	let log_c = log_factorial(n) - log_factorial(k) - log_factorial(n - k);
	let log_p = log_c + (k as f64) * p.ln() + ((n - k) as f64) * (1.0 - p).ln();
	log_p.exp().clamp(0.0, 1.0)
}

/// Exact two-sided `McNemar` p-value (exact binomial for `n01 + n10 <= 250`, normal approx above).
pub fn mcnemar_two_sided_p(n01: u64, n10: u64) -> f64 {
	let n = n01 + n10;
	if n == 0 {
		return 1.0;
	}
	let k_min = n01.min(n10);
	if n <= 250 {
		let mut tail = 0.0;
		for i in 0..=k_min {
			tail += binom_pmf(n, i, 0.5);
		}
		(2.0 * tail).clamp(0.0, 1.0)
	} else {
		let diff = ((n01 as f64) - (n10 as f64)).abs();
		let z = ((diff - 1.0).max(0.0)) / (n as f64).sqrt();
		(erfc_approx(z / std::f64::consts::SQRT_2)).clamp(0.0, 1.0)
	}
}

/// Rational approximation to the inverse standard normal CDF `Phi^(-1)(p)` (Acklam).
pub fn normal_quantile(p: f64) -> f64 {
	let p = p.clamp(1e-12, 1.0 - 1e-12);
	const A: [f64; 6] = [
		-3.969_683_028_665_376e1,
		2.209_460_984_245_205e2,
		-2.759_285_104_469_687e2,
		1.383_577_518_672_69e2,
		-3.066_479_806_614_716e1,
		2.506_628_277_459_239,
	];
	const B: [f64; 5] = [
		-5.447_609_879_822_406e1,
		1.615_858_368_580_409e2,
		-1.556_989_798_598_866e2,
		6.680_131_188_771_972e1,
		-1.328_068_155_288_572e1,
	];
	const C: [f64; 6] = [
		-7.784_894_002_430_293e-3,
		-3.223_964_580_411_365e-1,
		-2.400_758_277_161_838,
		-2.549_732_539_343_734,
		4.374_664_141_464_968,
		2.938_163_982_698_783,
	];
	const D: [f64; 4] = [
		7.784_695_709_041_462e-3,
		3.224_671_290_700_398e-1,
		2.445_134_137_142_996,
		3.754_408_661_907_416,
	];
	const P_LOW: f64 = 0.02425;
	const P_HIGH: f64 = 1.0 - P_LOW;

	if p < P_LOW {
		let q = (-2.0 * p.ln()).sqrt();
		(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
			/ ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
	} else if p <= P_HIGH {
		let q = p - 0.5;
		let r = q * q;
		(((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
			/ (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
	} else {
		let q = (-2.0 * (1.0 - p).ln()).sqrt();
		-(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
			/ ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
	}
}

fn erfc_approx(x: f64) -> f64 {
	let z = x.abs();
	let t = 1.0 / (1.0 + 0.5 * z);
	let ans = t
		* (-z * z
			- 1.265_512_23
			+ t * (1.000_023_68
				+ t * (0.374_091_96
					+ t * (0.096_784_18
						+ t * (-0.186_288_06
							+ t * (0.278_868_07
								+ t * (-1.135_203_98
									+ t * (1.488_515_87
										+ t * (-0.822_152_23 + t * 0.170_872_77)))))))))
		.exp();
	if x >= 0.0 { ans } else { 2.0 - ans }
}

fn log_factorial(n: u64) -> f64 {
	if n <= 1 {
		return 0.0;
	}
	if n <= 200 {
		let mut s = 0.0;
		for i in 2..=n {
			s += (i as f64).ln();
		}
		return s;
	}
	// Stirling series with 1/(12n) correction (accurate to <1e-10 for n > 200).
	let nf = n as f64;
	nf * nf.ln() - nf + 0.5 * (2.0 * std::f64::consts::PI * nf).ln() + 1.0 / (12.0 * nf)
}

fn safe_div(num: f64, den: f64) -> f64 {
	if !num.is_finite() || !den.is_finite() || den.abs() <= 1e-12 {
		0.0
	} else {
		safe_finite(num / den)
	}
}

const fn safe_finite(v: f64) -> f64 {
	if v.is_finite() { v } else { 0.0 }
}
