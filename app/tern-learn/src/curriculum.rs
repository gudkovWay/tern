//! Complete 9-level (`L0..L8`, 27 nodes) probability, statistics, and selective
//! classification curriculum over the sanitized synthetic domain twin
//! (`Триаж заявок · синтетический двойник`).
//!
//! Every node carries:
//! - bottom-up Russian intuition (`intuition`),
//! - exact numeric `worked_example`,
//! - real interactive parametric [`LabModel`] (`lab_model`),
//! - self-contained standard-library `python_lab` script for isolated runs in
//!   `~/.local/bin/lab`,
//! - 2–3 situational cues verified against Even G2 (`<= 2×36ch` prompt,
//!   `<= 4×36ch` answer, zero tofu/emoji/PUA).
//!
//! Six high-leverage starter nodes begin [`crate::fsrs::ActivationStatus::Due`]
//! on Day 1; the remaining 21 nodes start `Available` and activate when visited
//! or unlocked by level.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use crate::labs::{LabKind, LabModel, build_lab_model};

/// Metadata for one of the 9 curriculum levels (`L0..L8`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LevelMeta {
	/// Level index `0..=8`.
	pub level:       u8,
	/// Short code (`"L0"`..`"L8"`).
	pub code:        String,
	/// Russian level title.
	pub title:       String,
	/// One-line learning outcome.
	pub description: String,
}

/// One situational spaced-repetition cue attached to a curriculum proposition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CueTemplate {
	/// Stable unique cue identifier (e.g. `"cue-l1-three-denoms-1"`).
	pub id:           String,
	/// Situational question (`<= 2×36ch`, zero emoji/PUA).
	pub prompt:       String,
	/// Concise answer lines (`1..=4` lines, each `<= 36ch`, zero emoji/PUA).
	pub answer_lines: Vec<String>,
}

/// Joint-premise inference hyperedge (`premises -> conclusion`).
///
/// Represents objective conceptual dependency (`A + B -> C`) inside the
/// knowledge graph without storing any learner mastery percentages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InferenceChain {
	/// Stable chain identifier.
	pub id:         String,
	/// Prerequisite proposition IDs (1 or more joint premises).
	pub premises:   Vec<String>,
	/// Target proposition ID enabled by `premises`.
	pub conclusion: String,
	/// Brief Russian explanation of how the premises combine.
	pub rationale:  String,
}

/// One complete curriculum proposition (`L0..L8`, 27 nodes total).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurriculumNode {
	/// Stable node slug (e.g. `"l1-three-denoms"`).
	pub id:             String,
	/// Level index `0..=8`.
	pub level:          u8,
	/// Russian proposition title.
	pub title:          String,
	/// Short subtitle/summary (`<= 90` chars).
	pub summary:        String,
	/// Direct prerequisite node IDs (derived from hyperedge premises).
	pub prerequisites:  Vec<String>,
	/// Whether this proposition starts `Due` immediately on Day 1.
	pub starter_due:    bool,
	/// Bottom-up Russian intuition (2–3 crisp paragraphs).
	pub intuition:      Vec<String>,
	/// Exact numeric worked example in the synthetic triage domain twin.
	pub worked_example: String,
	/// Interactive parametric mathematical calculator.
	pub lab_model:      LabModel,
	/// Self-contained standard-library Python verification template.
	pub python_lab:     String,
	/// 2–3 situational cues validated for Even G2 display constraints.
	pub cues:           Vec<CueTemplate>,
}

/// The 6 high-leverage starter nodes active (`Due`) on Day 1 so Mobile and
/// Even G2 are immediately useful without a 70-card initial backlog.
pub const STARTER_NODE_IDS: [&str; 6] = [
	"l1-base-rate",
	"l1-three-denoms",
	"l3-rule-of-three-boot",
	"l4-reject-option",
	"l5-calibration-ece",
	"l8-cost-threshold",
];

/// Returns `true` if `node_id` is one of the 6 Day-1 starter `Due` nodes.
pub fn is_starter_node(node_id: &str) -> bool {
	STARTER_NODE_IDS.contains(&node_id)
}

/// All 9 curriculum levels (`L0..L8`) in order.
pub fn levels() -> &'static [LevelMeta] {
	static LEVELS: LazyLock<Vec<LevelMeta>> = LazyLock::new(build_levels);
	&LEVELS
}

/// All 27 curriculum nodes across `L0..L8` in canonical study order.
pub fn nodes() -> &'static [CurriculumNode] {
	static NODES: LazyLock<Vec<CurriculumNode>> = LazyLock::new(build_nodes);
	&NODES
}

/// All joint-premise inference hyperedges connecting the 27 nodes.
pub fn chains() -> &'static [InferenceChain] {
	static CHAINS: LazyLock<Vec<InferenceChain>> = LazyLock::new(build_chains);
	&CHAINS
}

/// Looks up a curriculum node by its slug (`node_id`).
pub fn find_node(node_id: &str) -> Option<&'static CurriculumNode> {
	nodes().iter().find(|n| n.id == node_id)
}

/// Looks up a level's metadata (`0..=8`).
pub fn find_level(level: u8) -> Option<&'static LevelMeta> {
	levels().iter().find(|l| l.level == level)
}

/// Returns all nodes belonging to `level` (`0..=8`).
pub fn nodes_in_level(level: u8) -> Vec<&'static CurriculumNode> {
	nodes().iter().filter(|n| n.level == level).collect()
}

/// Looks up a bundled cue template by `(node_id, cue_id)`.
pub fn find_cue(node_id: &str, cue_id: &str) -> Option<&'static CueTemplate> {
	find_node(node_id)?.cues.iter().find(|c| c.id == cue_id)
}

fn cue(id: &str, prompt: &str, answer_lines: &[&str]) -> CueTemplate {
	CueTemplate {
		id:           id.to_owned(),
		prompt:       prompt.to_owned(),
		answer_lines: answer_lines.iter().map(|s| (*s).to_owned()).collect(),
	}
}

fn chain(id: &str, premises: &[&str], conclusion: &str, rationale: &str) -> InferenceChain {
	InferenceChain {
		id:         id.to_owned(),
		premises:   premises.iter().map(|s| (*s).to_owned()).collect(),
		conclusion: conclusion.to_owned(),
		rationale:  rationale.to_owned(),
	}
}

fn build_levels() -> Vec<LevelMeta> {
	vec![
		LevelMeta {
			level:       0,
			code:        "L0".to_owned(),
			title:       "Математическая база".to_owned(),
			description: "Логарифмы, log-odds, сигмоида и градиент как чувствительность.".to_owned(),
		},
		LevelMeta {
			level:       1,
			code:        "L1".to_owned(),
			title:       "Вероятность и правило Байеса".to_owned(),
			description: "Условная вероятность, базовая частота и ловушка трёх знаменателей."
				.to_owned(),
		},
		LevelMeta {
			level:       2,
			code:        "L2".to_owned(),
			title:       "Распределения и Монте-Карло".to_owned(),
			description: "Бернулли/Биномиальное/Бета, хвосты потерь, ЗБЧ и ЦПТ.".to_owned(),
		},
		LevelMeta {
			level:       3,
			code:        "L3".to_owned(),
			title:       "Статистика на малых выборках".to_owned(),
			description: "Смещение выборки, интервал Уилсона, правило трёх 3/n и Bootstrap."
				.to_owned(),
		},
		LevelMeta {
			level:       4,
			code:        "L4".to_owned(),
			title:       "Метрики и Selective Classification".to_owned(),
			description: "Матрица ошибок, опция отказа Reject и сдвиг знаменателя.".to_owned(),
		},
		LevelMeta {
			level:       5,
			code:        "L5".to_owned(),
			title:       "Логистическая регрессия и калибровка".to_owned(),
			description: "Log Loss, Brier Score, ECE, Platt Scaling и Isotonic Regression."
				.to_owned(),
		},
		LevelMeta {
			level:       6,
			code:        "L6".to_owned(),
			title:       "Байесовский апдейт и малые данные".to_owned(),
			description: "Beta-Binomial, shrinkage редких сегментов и частичный пулинг."
				.to_owned(),
		},
		LevelMeta {
			level:       7,
			code:        "L7".to_owned(),
			title:       "Валидация и сравнение моделей".to_owned(),
			description: "Утечка данных, Group K-Fold, тест Макнемара и мощность A/B."
				.to_owned(),
		},
		LevelMeta {
			level:       8,
			code:        "L8".to_owned(),
			title:       "Теория решений, Conformal и дрейф".to_owned(),
			description: "Матрица цен ошибок, полоса Reject, Conformal Prediction и дрейф."
				.to_owned(),
		},
	]
}

fn build_chains() -> Vec<InferenceChain> {
	vec![
		// L0 internal
		chain(
			"ch-l0-logit-sigmoid",
			&["l0-log-odds"],
			"l0-exp-sigmoid",
			"Сигмоида — точная обратная функция к log-odds (logit).",
		),
		chain(
			"ch-l0-sigmoid-deriv",
			&["l0-exp-sigmoid"],
			"l0-deriv-vectors",
			"Производная сигмоиды p(1-p) переводит веса w в чувствительность к признакам.",
		),
		// L0 -> L1
		chain(
			"ch-l1-cond-base",
			&["l0-log-odds", "l1-cond-prob"],
			"l1-base-rate",
			"Обратная вероятность через шансы и базовую частоту объясняет Base Rate Fallacy.",
		),
		chain(
			"ch-l1-three-denoms",
			&["l1-cond-prob", "l1-base-rate"],
			"l1-three-denoms",
			"Условная вероятность + базовая частота определяют, какой знаменатель стоит в FP-метрике.",
		),
		// L1 -> L2
		chain(
			"ch-l2-binom-expect",
			&["l2-bernoulli-binom"],
			"l2-expect-var",
			"Суммы испытаний Бернулли задают матожидание и разброс ошибок потока.",
		),
		chain(
			"ch-l2-expect-clt",
			&["l2-bernoulli-binom", "l2-expect-var"],
			"l2-lln-clt-mc",
			"Дисперсия единичного испытания задаёт скорость сходимости 1/sqrt(n) в ЦПТ.",
		),
		// L2 -> L3
		chain(
			"ch-l3-bias",
			&["l1-cond-prob", "l2-bernoulli-binom"],
			"l3-sampling-bias",
			"Неравная видимость исходов искажает наблюдаемую биномиальную долю.",
		),
		chain(
			"ch-l3-wilson",
			&["l2-bernoulli-binom", "l3-sampling-bias"],
			"l3-wilson-ci",
			"На малых выборках у краёв 0/1 нужен интервал Уилсона вместо наивного Wald.",
		),
		chain(
			"ch-l3-rule3",
			&["l3-wilson-ci", "l2-lln-clt-mc"],
			"l3-rule-of-three-boot",
			"При k=0 ошибок верхняя граница ~3/n спасает там, где bootstrap даёт нули.",
		),
		// L1+L3 -> L4
		chain(
			"ch-l4-conf",
			&["l1-base-rate", "l1-three-denoms"],
			"l4-conf-matrix",
			"Матрица ошибок разделяет Precision, Recall, FPR и FDR по их знаменателям.",
		),
		chain(
			"ch-l4-reject",
			&["l4-conf-matrix", "l3-wilson-ci"],
			"l4-reject-option",
			"Опция Reject отсекает сомнительные заявки и строит кривую Risk-Coverage.",
		),
		chain(
			"ch-l4-denom-shift",
			&["l1-three-denoms", "l4-reject-option"],
			"l4-denom-shift",
			"Рост Reject сжимает N_elig и способен перевернуть сравнение моделей по FP.",
		),
		// L0+L4 -> L5
		chain(
			"ch-l5-logloss",
			&["l0-log-odds", "l0-exp-sigmoid"],
			"l5-logloss",
			"Log Loss как строго собственное правило заставляет модель выдавать честные p.",
		),
		chain(
			"ch-l5-cal",
			&["l5-logloss", "l4-conf-matrix"],
			"l5-calibration-ece",
			"Разложение Brier и ECE отделяют качество ранжирования от честности вероятностей.",
		),
		chain(
			"ch-l5-platt",
			&["l5-logloss", "l5-calibration-ece"],
			"l5-platt-isotonic",
			"Platt Scaling и Isotonic правят калибровку поверх логитов без потери порядка.",
		),
		// L2+L3 -> L6
		chain(
			"ch-l6-beta-binom",
			&["l2-bernoulli-binom", "l1-base-rate"],
			"l6-beta-binomial",
			"Beta-априор сопряжён с биномиальными наблюдениями и обновляется сложением счётчиков.",
		),
		chain(
			"ch-l6-shrinkage",
			&["l6-beta-binomial", "l3-wilson-ci"],
			"l6-shrinkage",
			"Shrinkage стягивает шумный редкий сегмент к общему априору пропорционально m/(n+m).",
		),
		chain(
			"ch-l6-hier",
			&["l6-shrinkage", "l2-expect-var"],
			"l6-hierarchical",
			"Иерархический пулинг оценивает силу стягивания из баланса шума и разброса tau^2.",
		),
		// L2+L3 -> L7
		chain(
			"ch-l7-leakage",
			&["l3-sampling-bias", "l2-lln-clt-mc"],
			"l7-leakage-splits",
			"Повтор одного клиента в train и val создаёт иллюзию качества; нужен Group/Time split.",
		),
		chain(
			"ch-l7-mcnemar",
			&["l7-leakage-splits", "l3-rule-of-three-boot"],
			"l7-paired-mcnemar",
			"На одном валидационном наборе сравнение B > A опирается на несовпадающие пары n01/n10.",
		),
		chain(
			"ch-l7-ab-power",
			&["l2-expect-var", "l7-paired-mcnemar"],
			"l7-ab-power",
			"Мощность и MDE определяют, сколько заявок нужно собрать до остановки A/B-теста.",
		),
		// L4+L5+L3 -> L8
		chain(
			"ch-l8-cost",
			&["l4-reject-option", "l5-calibration-ece"],
			"l8-cost-threshold",
			"Калиброванная вероятность + цены ошибок дают точный порог t* и полосу Reject.",
		),
		chain(
			"ch-l8-conformal",
			&["l3-wilson-ci", "l4-reject-option"],
			"l8-conformal",
			"Conformal Prediction даёт конечную гарантию покрытия 1-alpha при exchangeability.",
		),
		chain(
			"ch-l8-drift",
			&["l1-base-rate", "l5-calibration-ece"],
			"l8-drift",
			"Смена базовой частоты в проде сдвигает логит на ln(odds_prod/odds_train) и ломает порог.",
		),
	]
}

#[expect(
	clippy::literal_string_with_formatting_args,
	reason = "embedded Python f-string lab templates"
)]
fn build_nodes() -> Vec<CurriculumNode> {
	vec![
		// ======================== L0 ========================
		CurriculumNode {
			id: "l0-log-odds".to_owned(),
			level: 0,
			title: "Логарифмы и log-odds".to_owned(),
			summary: "Перевод вероятностей в шансы и аддитивное сложение улик в шкале logit."
				.to_owned(),
			prerequisites: vec![],
			starter_due: false,
			intuition: vec![
				"Вероятность зажата в отрезке [0, 1], поэтому прибавлять к ней вес признака напрямую нельзя: можно вылететь за 100% или ниже 0%. В шкале шансов (odds = p / (1 - p)) диапазон расширяется до (0, +inf), а логарифм шансов logit(p) = ln(p / (1 - p)) переводит задачу на всю числовую прямую.".to_owned(),
				"Главный практический бонус в триаже заявок: независимые сигналы риска не перемножаются в громоздких дробях, а просто складываются. Каждое новое свидетельство с отношением правдоподобий LR прибавляет к log-odds константу ln(LR).".to_owned(),
			],
			worked_example: "В триаже базовая доля спам-заявок p = 0.05 (шансы 0.05/0.95 = 0.0526, log-odds = -2.944). Новый сигнал имеет LR = 9 (ln 9 = +2.197). Итоговый log-odds = -2.944 + 2.197 = -0.747, что даёт p_post = sigmoid(-0.747) = 32.14%.".to_owned(),
			lab_model: build_lab_model(LabKind::LogOdds),
			python_lab: "import math\np = 0.05\nlr = 9.0\nprior_logit = math.log(p / (1.0 - p))\npost_logit = prior_logit + math.log(lr)\npost_p = 1.0 / (1.0 + math.exp(-post_logit))\nprint(f'prior_logit={prior_logit:.3f}, post_logit={post_logit:.3f}, post_p={post_p:.4f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l0-log-odds-1",
					"Зачем переходить от p к log-odds в скоринге заявок?",
					&[
						"logit(p) = ln(p/(1-p)) на всей R.",
						"Независимые улики складываются:",
						"logit_post = logit_prior + ln(LR).",
					],
				),
				cue(
					"cue-l0-log-odds-2",
					"Чему равен logit(p) при p = 0.5 и при p = 0.8?",
					&[
						"При p=0.5: odds=1, logit=0.",
						"При p=0.8: odds=4, logit=ln(4)~1.39.",
						"Симметрия: logit(1-p) = -logit(p).",
					],
				),
				cue(
					"cue-l0-log-odds-3",
					"Признак с LR=9 пришёл к априору p=5%. Что сложить?",
					&[
						"logit(0.05) = ln(1/19) = -2.944.",
						"Прибавляем ln(9) = +2.197 -> -0.747.",
						"sigmoid(-0.747) = 32.1%.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l0-exp-sigmoid".to_owned(),
			level: 0,
			title: "Экспонента и сигмоида".to_owned(),
			summary: "Обратное отображение сырого скора z в вероятность и роль температуры T."
				.to_owned(),
			prerequisites: vec!["l0-log-odds".to_owned()],
			starter_due: false,
			intuition: vec![
				"Сигмоида sigma(z) = 1 / (1 + exp(-z)) — обратная функция к log-odds. Она плавно сжимает любой линейный скор модели в диапазон (0, 1): около z = 0 вероятность меняется максимально быстро (наклон 0.25), а на хвостах |z| > 4 функция насыщается.".to_owned(),
				"Деление логита на температуру T (sigma(z / T)) сохраняет порядок заявок (AUC не меняется), но управляет уверенностью: T > 1 сдвигает вероятности к 0.5 и лечит переуверенность, не ломая ранжирование очереди.".to_owned(),
			],
			worked_example: "Скор заявки z = 2.0. При T = 1.0 получаем p = 1/(1+e^-2) = 88.08%, наклон dp/dz = 0.8808*0.1192 = 0.1050. При T = 2.0 логит z/T = 1.0 и вероятность смягчается до 73.11%.".to_owned(),
			lab_model: build_lab_model(LabKind::ExpSigmoid),
			python_lab: "import math\nsig = lambda z: 1.0 / (1.0 + math.exp(-z))\nfor T in (0.5, 1.0, 2.0):\n    p = sig(2.0 / T)\n    print(f'T={T}: p={p:.4f}, dp/dz={p*(1-p)/T:.4f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l0-exp-sigmoid-1",
					"Как температура T>1 меняет вероятности и AUC?",
					&[
						"sigma(z/T) тянет p ближе к 0.5.",
						"Порядок заявок не меняется,",
						"поэтому ROC-AUC остаётся прежним.",
					],
				),
				cue(
					"cue-l0-exp-sigmoid-2",
					"Где наклон сигмоиды p(1-p) максимален, а где падает?",
					&[
						"Максимум 0.25 при z=0 (p=0.5).",
						"На хвостах p->0 или 1 наклон",
						"падает почти до нуля (насыщение).",
					],
				),
			],
		},
		CurriculumNode {
			id: "l0-deriv-vectors".to_owned(),
			level: 0,
			title: "Производная как чувствительность и скалярное произведение".to_owned(),
			summary: "Вклад признаков w·x + b в логит и локальная чувствительность dp/dx_i."
				.to_owned(),
			prerequisites: vec!["l0-exp-sigmoid".to_owned()],
			starter_due: false,
			intuition: vec![
				"Линейная модель триажа сводит вектор признаков заявки x к одному числу z = w·x + b — скалярному произведению весов на значения признаков. Положительный вес w_i толкает заявку вверх по риску, отрицательный — вниз.".to_owned(),
				"Но в шкале вероятностей влияние одного и того же веса не постоянно: по цепному правилу dp/dx_i = p(1 - p) * w_i. Около границы решения (p = 0.5) признак сильно меняет вероятность, а для почти гарантированного спама (p = 0.99) тот же сдвиг почти не виден.".to_owned(),
			],
			worked_example: "При w1=1.5, x1=1.0, w2=-0.8, x2=1.0, b=-1.0 скор z = 1.5 - 0.8 - 1.0 = -0.30, p = 42.56%. Множитель p(1-p) = 0.2445, поэтому dp/dx1 = 0.2445 * 1.5 = +0.3667.".to_owned(),
			lab_model: build_lab_model(LabKind::DerivVectors),
			python_lab: "import math\nw = [1.5, -0.8]\nx = [1.0, 1.0]\nb = -1.0\nz = sum(wi*xi for wi, xi in zip(w, x)) + b\np = 1.0 / (1.0 + math.exp(-z))\nprint(f'z={z:.2f}, p={p:.4f}, dp/dx1={p*(1-p)*w[0]:.4f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l0-deriv-vectors-1",
					"Почему одинаковый вес w_i по-разному меняет p?",
					&[
						"dp/dx_i = p(1-p) * w_i.",
						"У p=0.5 эффект максимален (0.25*w).",
						"У краёв p=0.98 эффект почти 0.",
					],
				),
				cue(
					"cue-l0-deriv-vectors-2",
					"Что геометрически измеряет скалярное произведение w·x?",
					&[
						"Сонаправленность заявки x с вектором",
						"риска w (проекция x на w).",
						"Знак w·x + b задаёт сторону границы.",
					],
				),
			],
		},
		// ======================== L1 ========================
		CurriculumNode {
			id: "l1-cond-prob".to_owned(),
			level: 1,
			title: "Условная вероятность P(A|B) != P(B|A)".to_owned(),
			summary: "Различие прямой и обратной условной вероятности (ошибка прокурора)."
				.to_owned(),
			prerequisites: vec![],
			starter_due: false,
			intuition: vec![
				"Условная вероятность P(A|B) сужает мир до случаев, где событие B уже произошло. Самая дорогая ошибка в аналитике триажа — перепутать P(сигнал | нарушение) с P(нарушение | сигнал).".to_owned(),
				"Правило срабатывает на 90% нарушений — это P(B|A) = 0.90. Но оператор, глядя на тревогу, хочет знать обратное: каков шанс реального нарушения среди сработавших заявок, то есть P(A|B). Без базовой частоты P(A) эти два числа могут различаться в десятки раз.".to_owned(),
			],
			worked_example: "Нарушений P(A) = 2%, правило ловит P(B|A) = 90%, но ошибочно срабатывает на P(B|!A) = 10% хороших заявок. Тогда P(B) = 0.02*0.90 + 0.98*0.10 = 11.6%, а P(A|B) = 0.018 / 0.116 = 15.52% (в 5.8 раза ниже 90%).".to_owned(),
			lab_model: build_lab_model(LabKind::CondProb),
			python_lab: "p_a, p_b_a, p_b_na = 0.02, 0.90, 0.10\np_b = p_b_a * p_a + p_b_na * (1 - p_a)\np_a_b = p_b_a * p_a / p_b\nprint(f'P(B|A)={p_b_a:.2%}, P(A|B)={p_a_b:.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l1-cond-prob-1",
					"Правило ловит 90% спама. Значит ли это 90% точность?",
					&[
						"Нет: 90% — это P(сигнал | спам).",
						"Точность — это P(спам | сигнал).",
						"При редком спаме она намного ниже.",
					],
				),
				cue(
					"cue-l1-cond-prob-2",
					"Когда P(A|B) и P(B|A) могут сильно расходиться?",
					&[
						"Когда P(A) и P(B) сильно разные:",
						"P(A|B) = P(B|A) * P(A) / P(B).",
						"Отношение базовых частот правит.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l1-base-rate".to_owned(),
			level: 1,
			title: "Полная вероятность и Base Rate Fallacy".to_owned(),
			summary: "Почему при редком классе даже точный детектор заливает очередь ложными тревогами."
				.to_owned(),
			prerequisites: vec!["l0-log-odds".to_owned(), "l1-cond-prob".to_owned()],
			starter_due: true,
			intuition: vec![
				"Если плохих заявок в потоке всего 1%, то 99% потока — нормальные заявки. Даже небольшой процент ложных срабатываний FPR = 5% умножается на огромную базу 99% и производит лавину ложных тревог.".to_owned(),
				"Формула полной вероятности складывает все тревоги: P(alert) = pi*TPR + (1 - pi)*FPR. Чтобы оценить долю реальных нарушений среди тревог (PPV), всегда переводи проценты в натуральные частоты на 10 000 заявок.".to_owned(),
			],
			worked_example: "На 10 000 заявок при base_rate = 1% (100 плохих, 9900 хороших), TPR = 95% и FPR = 5%: модель поймает 95 плохих и ошибочно заблокирует 495 хороших. Итого PPV = 95 / (95 + 495) = 16.10% — 83.9% тревог ложные!".to_owned(),
			lab_model: build_lab_model(LabKind::BaseRate),
			python_lab: "pi, tpr, fpr = 0.01, 0.95, 0.05\ntp = 10000 * pi * tpr\nfp = 10000 * (1 - pi) * fpr\nprint(f'TP={tp:.0f}, FP={fp:.0f}, PPV={tp/(tp+fp):.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l1-base-rate-1",
					"Спам=1%, TPR=95%, FPR=5%. Сколько тревог реальны?",
					&[
						"На 10000 заявок: 95 TP и 495 FP.",
						"PPV = 95 / 590 = 16.1%.",
						"83.9% тревог — ложные (base rate).",
					],
				),
				cue(
					"cue-l1-base-rate-2",
					"Как быстро защититься от Base Rate Fallacy на ревью?",
					&[
						"Перевести % в штуки на 10000 заявок.",
						"Посчитать отдельно TP и FP.",
						"Не смотреть на TPR/FPR без pi.",
					],
				),
				cue(
					"cue-l1-base-rate-3",
					"Базовая доля класса упала вдвое. Что будет с PPV?",
					&[
						"TP упадёт вдвое, FP почти прежний.",
						"Доля ложных тревог FDR вырастет,",
						"даже если модель не менялась.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l1-three-denoms".to_owned(),
			level: 1,
			title: "Ловушка 3 знаменателей: FP/N_neg vs FP/N_elig vs FP/N_pred+".to_owned(),
			summary: "Одно и то же число FP даёт три радикально разных процента в зависимости от базы."
				.to_owned(),
			prerequisites: vec!["l1-cond-prob".to_owned(), "l1-base-rate".to_owned()],
			starter_due: true,
			intuition: vec![
				"В споре про «процент ложных блокировок» люди часто называют одно слово «FP rate», но делят одни и те же FP на три разных знаменателя: все хорошие заявки N_neg (классический FPR), все заявки без Reject N_elig (риск авто-потока) или все выданные блокировки N_pred+ = TP + FP (FDR = 1 - Precision).".to_owned(),
				"Пока знаменатель не назван вслух, число «4.5%» бесполезно: оно может описывать безобидную долю по всем заявкам или катастрофический процент ошибок среди автоматических решений.".to_owned(),
			],
			worked_example: "N_total = 1000, плохих 5% (N_neg = 950), в Reject ушло 60% (N_elig = 400). Авто-модель выдала TP = 32, FP = 18 (N_pred+ = 50). Получаем: FP/N_neg = 18/950 = 1.89%, FP/N_elig = 18/400 = 4.50%, FP/N_pred+ = 18/50 = 36.00%.".to_owned(),
			lab_model: build_lab_model(LabKind::ThreeDenoms),
			python_lab: "n_tot, pi, rej, tp, fp = 1000, 0.05, 0.60, 32, 18\nn_neg = n_tot * (1 - pi)\nn_elig = n_tot * (1 - rej)\nprint(f'FPR={fp/n_neg:.2%}, EligFP={fp/n_elig:.2%}, FDR={fp/(tp+fp):.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l1-three-denoms-1",
					"В отчёте пишут «FP = 4.5%». Какой первый вопрос задать?",
					&[
						"Какой знаменатель взят:",
						"N_neg (FPR), N_elig (авто-поток)",
						"или N_pred+ = TP+FP (FDR)?",
					],
				),
				cue(
					"cue-l1-three-denoms-2",
					"Чем отличаются FP/N_neg, FP/N_elig и FP/N_pred+?",
					&[
						"FP/N_neg: доля испорченных хороших.",
						"FP/N_elig: риск авто-решений.",
						"FP/N_pred+: доля ошибок в блоках.",
					],
				),
				cue(
					"cue-l1-three-denoms-3",
					"N=1000, Reject=60%, TP=32, FP=18. Чему равен FP/N_elig?",
					&[
						"N_elig = 1000 * (1 - 0.60) = 400.",
						"FP / N_elig = 18 / 400 = 4.50%.",
						"При этом FDR = 18/50 = 36%.",
					],
				),
			],
		},
		// ======================== L2 ========================
		CurriculumNode {
			id: "l2-bernoulli-binom".to_owned(),
			level: 2,
			title: "Бернулли, биномиальное и распределение Бета".to_owned(),
			summary: "От одной заявки (0/1) к числу ошибок в партии и неопределённости параметра p."
				.to_owned(),
			prerequisites: vec!["l1-cond-prob".to_owned()],
			starter_due: false,
			intuition: vec![
				"Одна заявка с исходом «ошибка / норма» — это испытание Бернулли(p). Если проверить n независимых заявок, число ошибок k подчиняется биномиальному распределению Binomial(n, p) со средним n*p и разбросом sqrt(n*p*(1-p)).".to_owned(),
				"Распределение Бета работает в обратную сторону: оно описывает нашу неуверенность в неизвестной вероятности p после наблюдения k ошибок из n заявок. При равномерном старте Beta(1, 1) апостериорное среднее равно (k + 1) / (n + 2) — сглаженная оценка Лапласа.".to_owned(),
			],
			worked_example: "На партии n = 50 заявок при истинной доле ошибок p = 5% ожидается E[X] = 2.5±1.54 ошибки; ровно k = 3 ошибки выпадает с вероятностью 21.99%. Сглаженное Бета-среднее (3+1)/(50+2) = 7.69%.".to_owned(),
			lab_model: build_lab_model(LabKind::BernoulliBinom),
			python_lab: "import math\nn, k, p = 50, 3, 0.05\npmf = math.comb(n, k) * (p**k) * ((1-p)**(n-k))\nprint(f'P(X={k})={pmf:.4f}, E={n*p:.2f}, beta_mean={(k+1)/(n+2):.4f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l2-bernoulli-binom-1",
					"В чём разница ролей Binomial(n,p) и Beta(a,b)?",
					&[
						"Binomial: сколько ошибок k при p.",
						"Beta: каково неизвестное p по k/n.",
						"Они двойственны (сопряжены).",
					],
				),
				cue(
					"cue-l2-bernoulli-binom-2",
					"Какова оценка (k+1)/(n+2) при 0 ошибок из 10 заявок?",
					&[
						"Beta(1,1) -> Beta(1,11).",
						"Среднее = 1/12 = 8.3%, не 0%.",
						"Правило Лапласа страхует от нуля.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l2-expect-var".to_owned(),
			level: 2,
			title: "Матожидание, дисперсия и хвосты".to_owned(),
			summary: "Почему редкие дорогие инциденты правят средним ущербом при низкой медиане."
				.to_owned(),
			prerequisites: vec!["l2-bernoulli-binom".to_owned()],
			starter_due: false,
			intuition: vec![
				"Матожидание взвешивает каждую потерю на её вероятность. Когда ошибки симметричны, медиана и среднее близки; но в триаже один пропущенный критический инцидент может стоить в 100 раз дороже обычной оплошности.".to_owned(),
				"Из-за тяжёлого правого хвоста 98% заявок выглядят «дёшево» (медиана = 5 ед.), но редкие 2% критических ошибок создают две трети суммарного ущерба. Управлять такой системой по медиане опасно.".to_owned(),
			],
			worked_example: "Обычная ошибка стоит 5 ед. (98%), критическая — 500 ед. (2%). Медиана = 5 ед., но E[L] = 0.98*5 + 0.02*500 = 14.90 ед., причём 67.1% среднего ущерба даёт редкий 2%-й хвост.".to_owned(),
			lab_model: build_lab_model(LabKind::ExpectVar),
			python_lab: "p_tail, c_norm, c_tail = 0.02, 5.0, 500.0\nexp_l = (1 - p_tail) * c_norm + p_tail * c_tail\nprint(f'E[L]={exp_l:.2f}, tail_share={(p_tail*c_tail)/exp_l:.1%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l2-expect-var-1",
					"Медиана ущерба мала, а E[L] в 3 раза выше. Почему?",
					&[
						"Правый тяжёлый хвост: редкие дорогие",
						"ошибки почти не двигают медиану,",
						"но доминируют в матожидании.",
					],
				),
				cue(
					"cue-l2-expect-var-2",
					"Какую метрику оптимизировать при асимметрии потерь?",
					&[
						"Взвешенный ожидаемый ущерб E[L]",
						"и хвостовые квантили (p95/p99),",
						"а не одну точность или медиану.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l2-lln-clt-mc".to_owned(),
			level: 2,
			title: "ЗБЧ, ЦПТ и симуляция Монте-Карло".to_owned(),
			summary: "Закон 1/sqrt(n): чтобы уменьшить погрешность вдвое, выборка нужна в 4 раза больше."
				.to_owned(),
			prerequisites: vec!["l2-bernoulli-binom".to_owned(), "l2-expect-var".to_owned()],
			starter_due: false,
			intuition: vec![
				"Закон больших чисел (ЗБЧ) обещает, что выборочная доля ошибок сходится к истинной с ростом n. Центральная предельная теорема (ЦПТ) уточняет скорость: разброс среднего падает как sigma / sqrt(n).".to_owned(),
				"Квадратный корень дорог: сузить доверительный коридор вдвое стоит в 4 раза больше размеченных заявок. Когда аналитическая формула сложна (например, каскад порогов триажа), ту же погрешность легко проверить прямой симуляцией Монте-Карло.".to_owned(),
			],
			worked_example: "При доле ошибок p = 8% на n = 400 заявках SE = sqrt(0.08*0.92/400) = 1.36%, 95%-й коридор ±2.66 п.п. Чтобы сузить его до ±1.33 п.п., потребуется n = 1600 заявок.".to_owned(),
			lab_model: build_lab_model(LabKind::LlnCltMc),
			python_lab: "import math, random\nrandom.seed(42)\np, n = 0.08, 400\nse = math.sqrt(p * (1 - p) / n)\nsims = [sum(random.random() < p for _ in range(n)) / n for _ in range(2000)]\nemp_se = (sum((x - p)**2 for x in sims) / len(sims)) ** 0.5\nprint(f'theory_SE={se:.4f}, mc_SE={emp_se:.4f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l2-lln-clt-mc-1",
					"Во сколько раз растить n, чтобы сузить CI вдвое?",
					&[
						"В 4 раза: SE падает как 1/sqrt(n).",
						"Для 10x точности нужно 100x данных.",
					],
				),
				cue(
					"cue-l2-lln-clt-mc-2",
					"Зачем Монте-Карло, если есть формула ЦПТ?",
					&[
						"Для нелинейных систем (пороги, цены,",
						"малые n) проще прогнать 10k прогонов",
						"и увидеть точное распределение.",
					],
				),
			],
		},
		// ======================== L3 ========================
		CurriculumNode {
			id: "l3-sampling-bias".to_owned(),
			level: 3,
			title: "Смещение выборки и ошибка выжившего".to_owned(),
			summary: "Почему оценка по одним только жалобам или авто-одобрениям систематически врёт."
				.to_owned(),
			prerequisites: vec!["l1-cond-prob".to_owned(), "l2-bernoulli-binom".to_owned()],
			starter_due: false,
			intuition: vec![
				"Большой размер выборки не лечит смещение: если мы размечаем только те заявки, по которым пользователь пожаловался, или только те, что прошли фильтр, наблюдаемая доля ошибок перестаёт отражать реальный поток.".to_owned(),
				"Если плохие исходы попадают в лог с вероятностью q_bad, а хорошие — с q_good, наблюдаемая доля искажается по формуле Байеса: p_obs = (p*q_bad) / (p*q_bad + (1-p)*q_good). Лечение — случайный аудит части потока без фильтрации.".to_owned(),
			],
			worked_example: "Истинная доля сбоев p = 10%. В отчёт попадают 30% сбоев (остальные тихо уходят) и 90% нормальных заявок. Отчёт покажет p_obs = (0.1*0.3)/(0.1*0.3 + 0.9*0.9) = 3.57% — в 2.8 раза ниже правды!".to_owned(),
			lab_model: build_lab_model(LabKind::SamplingBias),
			python_lab: "p, q_bad, q_good = 0.10, 0.30, 0.90\np_obs = (p * q_bad) / (p * q_bad + (1 - p) * q_good)\nprint(f'true={p:.2%}, observed={p_obs:.2%}, ratio={p_obs/p:.2f}x')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l3-sampling-bias-1",
					"Увеличили выборку в 10x, но берём только жалобы. Поможет?",
					&[
						"Нет: рост n снижает дисперсию,",
						"но не убирает смещение отбора.",
						"Нужен случайный аудит потока.",
					],
				),
				cue(
					"cue-l3-sampling-bias-2",
					"Что такое ошибка выжившего в аудите авто-триажа?",
					&[
						"Судить о качестве только по заявкам,",
						"прошедшим фильтр, игнорируя тихие",
						"пропуски и ушедших пользователей.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l3-wilson-ci".to_owned(),
			level: 3,
			title: "Интервалы Уилсона и Клоппера-Пирсона".to_owned(),
			summary: "Честные доверительные границы для малых выборок и редких ошибок около 0%."
				.to_owned(),
			prerequisites: vec!["l2-bernoulli-binom".to_owned(), "l3-sampling-bias".to_owned()],
			starter_due: false,
			intuition: vec![
				"Школьный интервал Wald p ± 1.96*sqrt(p(1-p)/n) ломается при редких событиях: если на n = 60 заявок выпало 0 ошибок, формула выдаёт [0%, 0%], создавая иллюзию абсолютной надёжности.".to_owned(),
				"Интервал Уилсона (Wilson score) сдвигает центр к 0.5 пропорционально z^2/(2n) и сохраняет честное покрытие у границ 0 и 1. Точный Клоппер-Пирсон ещё консервативнее и гарантирует покрытие не ниже 1 - alpha для любого k.".to_owned(),
			],
			worked_example: "На n = 60 заявок найдено k = 2 ошибки (точка 3.33%). Наивный Wald даёт верх 7.87% и отрицательный низ; Уилсон (95%, z=1.96) даёт аккуратный [0.92%; 11.36%]. При k = 0 из 60 Уилсон даёт верх 6.02% вместо 0%.".to_owned(),
			lab_model: build_lab_model(LabKind::WilsonCi),
			python_lab: "import math\ndef wilson(k, n, z=1.96):\n    p = k / n\n    d = 1 + z*z/n\n    c = (p + z*z/(2*n)) / d\n    m = z * math.sqrt(p*(1-p)/n + z*z/(4*n*n)) / d\n    return c - m, c + m\nprint('k=2/60:', [round(x*100, 2) for x in wilson(2, 60)])\nprint('k=0/60:', [round(x*100, 2) for x in wilson(0, 60)])\n".to_owned(),
			cues: vec![
				cue(
					"cue-l3-wilson-ci-1",
					"Почему интервал Wald нельзя брать при 0 или 2 ошибках?",
					&[
						"У края 0% Wald схлопывается в [0,0]",
						"или уходит в минус. Бери Уилсона",
						"или точный Клоппера-Пирсона.",
					],
				),
				cue(
					"cue-l3-wilson-ci-2",
					"Чем Уилсон отличается от Клоппера-Пирсона на практике?",
					&[
						"Уилсон — точный баланс ширины и 95%.",
						"Клоппер-Пирсон строже и чуть шире,",
						"гарантируя покрытие >= 95% везде.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l3-rule-of-three-boot".to_owned(),
			level: 3,
			title: "Правило трёх 3/n при 0 ошибок и Bootstrap".to_owned(),
			summary: "Быстрая верхняя оценка риска при нуле ошибок и граница применимости Bootstrap."
				.to_owned(),
			prerequisites: vec!["l3-wilson-ci".to_owned(), "l2-lln-clt-mc".to_owned()],
			starter_due: true,
			intuition: vec![
				"Если из n независимых заявок не случилось ни одной ошибки (k = 0), это не значит, что риск равен 0%. Требуя (1 - p)^n >= 0.05, получаем точный 95%-й потолок p_max = 1 - 0.05^(1/n) ~= 3 / n.".to_owned(),
				"Правило трёх особенно важно знать рядом с Bootstrap: непараметрический bootstrap перетасовывает наблюдаемые нули и снова получает [0%, 0%]. Bootstrap прекрасен для сложных метрик при k >= 5..10, но слеп при нуле событий.".to_owned(),
			],
			worked_example: "На канарейке проверили n = 100 заявок — 0 ошибок. По правилу трёх 3 / 100 = 3.00% (точно 1 - 0.05^(1/100) = 2.95%). Чтобы доказать риск <= 1% при 0 ошибок, нужно минимум n = 300 проверок.".to_owned(),
			lab_model: build_lab_model(LabKind::RuleOfThreeBoot),
			python_lab: "for n in (30, 100, 300):\n    exact = 1 - 0.05**(1/n)\n    print(f'n={n}: exact={exact:.2%}, 3/n={3/n:.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l3-rule-of-three-boot-1",
					"0 ошибок на 100 заявках. Какой 95%-й потолок риска?",
					&[
						"Правило трёх: 3/n = 3/100 = 3%.",
						"Точно: 1 - 0.05^(1/100) = 2.95%.",
						"Для потолка <= 1% нужно n >= 300.",
					],
				),
				cue(
					"cue-l3-rule-of-three-boot-2",
					"Почему обычный Bootstrap ломается при k = 0 ошибок?",
					&[
						"Ресэмплинг нулей всегда даёт 0:",
						"интервал схлопывается в [0%, 0%].",
						"При k=0 бери 3/n или Уилсона.",
					],
				),
				cue(
					"cue-l3-rule-of-three-boot-3",
					"Откуда берётся число 3 в правиле трёх 3/n?",
					&[
						"Из условия (1 - p)^n = 0.05:",
						"p ~= -ln(0.05)/n = 2.996 / n.",
						"Для 99%: -ln(0.01)/n ~= 4.6 / n.",
					],
				),
			],
		},
		// ======================== L4 ========================
		CurriculumNode {
			id: "l4-conf-matrix".to_owned(),
			level: 4,
			title: "Confusion matrix, Precision, Recall, FPR и FDR".to_owned(),
			summary: "Четыре клетки решений и правильная пара метрик под бизнес-цель триажа."
				.to_owned(),
			prerequisites: vec!["l1-base-rate".to_owned(), "l1-three-denoms".to_owned()],
			starter_due: false,
			intuition: vec![
				"Любой бинарный классификатор раскладывает заявки в таблицу 2×2: TP (верно заблокировали плохое), FP (зря заблокировали хорошее), FN (пропустили плохое), TN (верно одобрили хорошее).".to_owned(),
				"Precision = TP/(TP+FP) и FDR = 1 - Precision смотрят на столбец предсказанных блокировок; Recall = TP/(TP+FN) смотрит на строку реальных нарушений; FPR = FP/(FP+TN) — на строку хороших заявок. Одного Accuracy при дисбалансе недостаточно.".to_owned(),
			],
			worked_example: "TP=80, FP=20, FN=15, TN=885. Precision = 80/100 = 80.0% (FDR = 20.0%), Recall = 80/95 = 84.2%, FPR = 20/905 = 2.21%, F1 = 82.05%.".to_owned(),
			lab_model: build_lab_model(LabKind::ConfMatrix),
			python_lab: "tp, fp, fn, tn = 80, 20, 15, 885\nprec = tp / (tp + fp)\nrec = tp / (tp + fn)\nfpr = fp / (fp + tn)\nprint(f'Prec={prec:.2%}, Rec={rec:.2%}, FPR={fpr:.2%}, FDR={1-prec:.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l4-conf-matrix-1",
					"В чём разница между FPR и FDR?",
					&[
						"FPR = FP/(FP+TN): доля всех хороших.",
						"FDR = FP/(TP+FP): доля всех тревог.",
						"При редком классе FDR >> FPR.",
					],
				),
				cue(
					"cue-l4-conf-matrix-2",
					"Почему Accuracy 98% на 1% спама ничего не доказывает?",
					&[
						"Заглушка «одобрять всё» даст 99%",
						"Accuracy при Recall = 0%.",
						"Смотри Precision/Recall и цены.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l4-reject-option".to_owned(),
			level: 4,
			title: "Опция отказа Reject и кривая Risk-Coverage".to_owned(),
			summary: "Выборочная классификация: снижаем ошибку авто-потока ценой ручной очереди."
				.to_owned(),
			prerequisites: vec!["l4-conf-matrix".to_owned(), "l3-wilson-ci".to_owned()],
			starter_due: true,
			intuition: vec![
				"Вместо того чтобы гадать на пограничных заявках, селективный классификатор имеет третье действие — Reject (передать человеку). Доля заявок, обработанных автоматически, называется Coverage = 1 - Reject.".to_owned(),
				"Если скор уверенности хорошо ранжирует сложность, то при отсечении 20–30% самых сомнительных заявок ошибка на оставшемся авто-потоке (Selective Risk) падает кратно. Качество такой системы оценивают по кривой Risk-Coverage, а не в одной точке.".to_owned(),
			],
			worked_example: "Поток 1000 заявок, базовый риск 8% при Coverage=100%. Отправляя r = 30% сомнительных в Reject (300 ручных проверок), сохраняем Coverage = 70%, а при качестве ранжирования s=1.2 Selective Risk падает до 5.21% (36.5 ошибок вместо 80).".to_owned(),
			lab_model: build_lab_model(LabKind::RejectOption),
			python_lab: "n, base_err, s = 1000, 0.08, 1.2\nfor rej in (0.0, 0.2, 0.3, 0.5):\n    cov = 1 - rej\n    risk = base_err * (cov ** s)\n    print(f'rej={rej:.0%}, cov={cov:.0%}, sel_risk={risk:.2%}, errs={n*cov*risk:.1f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l4-reject-option-1",
					"Какие две оси задают кривую Risk-Coverage?",
					&[
						"X: Coverage = 1 - Reject (авто).",
						"Y: Selective Risk (ошибка на авто).",
						"Сравнивают риск при равном Coverage.",
					],
				),
				cue(
					"cue-l4-reject-option-2",
					"Когда рост Reject перестаёт оправдывать себя?",
					&[
						"Когда экономия на ошибках ниже",
						"становится меньше стоимости ручной",
						"проверки модератором (C_reject).",
					],
				),
				cue(
					"cue-l4-reject-option-3",
					"Что значит Coverage = 70% и Selective Risk = 2%?",
					&[
						"70% решает автомат, 30% — люди.",
						"Среди этих 70% авто-решений",
						"ошибочны 2% заявок.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l4-denom-shift".to_owned(),
			level: 4,
			title: "Сдвиг знаменателя при росте Reject".to_owned(),
			summary: "Как рост Reject уменьшает N_elig и переворачивает сравнение моделей A и B."
				.to_owned(),
			prerequisites: vec!["l1-three-denoms".to_owned(), "l4-reject-option".to_owned()],
			starter_due: false,
			intuition: vec![
				"Если модель B отправляет в Reject 70% заявок вместо 20% у модели A, её абсолютное число ошибок FP почти неизбежно снизится — просто потому, что она почти ничего не решает сама.".to_owned(),
				"Но при пересчёте на знаменатель авто-потока N_elig = N*(1 - Reject) картина может перевернуться: ошибка на каждую автоматически решённую заявку у B окажется выше! Честное сравнение требует фиксировать Coverage или сравнивать всю кривую Risk-Coverage.".to_owned(),
			],
			worked_example: "На N=1000 заявок: A (Reject=20%, N_elig=800) даёт 24 FP -> 2.4% от N_total и 3.0% от N_elig. B (Reject=70%, N_elig=300) даёт 12 FP -> 1.2% от N_total, но 4.0% от N_elig — на авто-потоке B хуже!".to_owned(),
			lab_model: build_lab_model(LabKind::DenomShift),
			python_lab: "n = 1000\na_tot, a_elig = 24/n, 24/(n*0.80)\nb_tot, b_elig = 12/n, 12/(n*0.30)\nprint(f'A: tot={a_tot:.2%}, elig={a_elig:.2%}')\nprint(f'B: tot={b_tot:.2%}, elig={b_elig:.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l4-denom-shift-1",
					"У модели B вдвое меньше FP, но Reject 70% vs 20%. Она лучше?",
					&[
						"Не факт: N_elig сжался с 800 до 300.",
						"24/800=3.0%, а 12/300=4.0%.",
						"Сравнивай при равном Coverage!",
					],
				),
				cue(
					"cue-l4-denom-shift-2",
					"Как честно сравнить две модели с разным Reject?",
					&[
						"Подкрутить пороги на одинаковый",
						"Coverage или сравнить площади",
						"под кривой Risk-Coverage (AURC).",
					],
				),
			],
		},
		// ======================== L5 ========================
		CurriculumNode {
			id: "l5-logloss".to_owned(),
			level: 5,
			title: "Log Loss как строго собственное правило".to_owned(),
			summary: "Почему логарифмическая потеря наказывает самоуверенные ошибки и учит честным p."
				.to_owned(),
			prerequisites: vec!["l0-log-odds".to_owned(), "l0-exp-sigmoid".to_owned()],
			starter_due: false,
			intuition: vec![
				"Строго собственное правило оценки (strictly proper scoring rule) устроено так, что минимальный ожидаемый штраф достигается ровно тогда, когда модель выдаёт истинную вероятность p = P(y=1|x).".to_owned(),
				"Log Loss = -(y*ln(p) + (1-y)*ln(1-p)) особенно суров к самоуверенным промахам: назвать проваленную заявку «безопасной на 99.9%» стоит ln(1000) = 6.91, тогда как осторожное 50% стоит лишь ln(2) = 0.69.".to_owned(),
			],
			worked_example: "Истинный класс y=1. При прогнозе p=0.10 Log Loss = -ln(0.10) = 2.3026 (3.32x хуже монетки ln 2 = 0.6931), Brier = 0.81. При p=0.01 Log Loss взлетает до 4.6052.".to_owned(),
			lab_model: build_lab_model(LabKind::LogLoss),
			python_lab: "import math\nfor p in (0.5, 0.2, 0.1, 0.01):\n    print(f'p={p:.2f}: logloss={-math.log(p):.3f}, brier={(1-p)**2:.3f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l5-logloss-1",
					"Что означает «Log Loss — строго собственное правило»?",
					&[
						"Ожидаемый штраф минимален только",
						"при истинной вероятности p=P(y=1|x).",
						"Врать вверх или вниз невыгодно.",
					],
				),
				cue(
					"cue-l5-logloss-2",
					"Как Log Loss реагирует на самоуверенную ошибку p=0.01?",
					&[
						"-ln(0.01)=4.61 против 0.69 при 0.5.",
						"Штраф растёт логарифмически к +inf,",
						"наказывая самоуверенность жёстче.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l5-calibration-ece".to_owned(),
			level: 5,
			title: "Калибровка, Brier Score и ECE".to_owned(),
			summary: "Высокий ROC-AUC не гарантирует честных вероятностей для порогов цены ошибок."
				.to_owned(),
			prerequisites: vec!["l5-logloss".to_owned(), "l4-conf-matrix".to_owned()],
			starter_due: true,
			intuition: vec![
				"Модель хорошо калибрована, если среди всех заявок с прогнозом «риск 80%» реально проблемными оказываются около 80%. ROC-AUC проверяет только порядок, поэтому он может быть 0.95 у модели, завышающей все вероятности вдвое.".to_owned(),
				"ECE (Expected Calibration Error) взвешивает разрыв |p_mean - y_emp| по корзинам (бинам), а Brier Score разлагается на Reliability (ошибка калибровки), Resolution (различимость) и Uncertainty (неустранимый шум).".to_owned(),
			],
			worked_example: "В корзине (25% трафика) средний прогноз модели 80%, а факт — 62%. Разрыв калибровки = 18 п.п., вклад в ECE = 0.25 * 18% = 4.50 п.п., ошибка Reliability = 0.18^2 = 0.0324.".to_owned(),
			lab_model: build_lab_model(LabKind::CalibrationEce),
			python_lab: "pred, emp, share = 0.80, 0.62, 0.25\ngap = abs(pred - emp)\nprint(f'gap={gap:.2%}, ece_part={share*gap:.2%}, rel={gap**2:.4f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l5-calibration-ece-1",
					"У модели ROC-AUC = 0.95. Можно ли сразу ставить порог t*?",
					&[
						"Нет: AUC проверяет только порядок.",
						"Для порога по цене ошибок нужны",
						"калиброванные p (проверь ECE/Brier).",
					],
				),
				cue(
					"cue-l5-calibration-ece-2",
					"Как читается ECE = 4% на диаграмме надёжности?",
					&[
						"В среднем по трафику прогноз p",
						"отклоняется от фактической доли",
						"на 4 процентных пункта.",
					],
				),
				cue(
					"cue-l5-calibration-ece-3",
					"Как разлагается Brier Score на три слагаемых?",
					&[
						"Reliability (ошибка калибровки),",
						"минус Resolution (разделение),",
						"плюс Uncertainty (базовый шум).",
					],
				),
			],
		},
		CurriculumNode {
			id: "l5-platt-isotonic".to_owned(),
			level: 5,
			title: "Platt Scaling и Isotonic Regression".to_owned(),
			summary: "Пост-калибровка на отдельной выборке: параметрический Platt против непараметрического Isotonic."
				.to_owned(),
			prerequisites: vec!["l5-logloss".to_owned(), "l5-calibration-ece".to_owned()],
			starter_due: false,
			intuition: vec![
				"Чтобы починить калибровку уже обученной модели (бустинга или нейросети), на отдельной калибровочной выборке подбирают монотонное отображение из сырого скора в честную вероятность.".to_owned(),
				"Platt Scaling подбирает всего два параметра (a, b) в sigma(a*z + b) — он устойчив даже на 200–500 примерах. Isotonic Regression строит произвольную ступенчатую монотонную кривую, поэтому гибок, но легко переобучается при n < 1000.".to_owned(),
			],
			worked_example: "Сырой логит z = 2.5 давал переуверенные 92.41%. После Platt Scaling (a = 0.6, b = -0.3) получаем a*z + b = 1.2 и честные 76.85% при неизменном ROC-AUC.".to_owned(),
			lab_model: build_lab_model(LabKind::PlattIsotonic),
			python_lab: "import math\nsig = lambda x: 1.0 / (1.0 + math.exp(-x))\nz, a, b = 2.5, 0.6, -0.3\nprint(f'raw={sig(z):.2%}, platt={sig(a*z+b):.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l5-platt-isotonic-1",
					"Когда брать Platt Scaling, а когда Isotonic Regression?",
					&[
						"Platt (2 параметра): малые данные",
						"и сигмоидный перекос уверенности.",
						"Isotonic: n >= 1000 и сложная форма.",
					],
				),
				cue(
					"cue-l5-platt-isotonic-2",
					"Почему калибратор нельзя обучать на train-выборке?",
					&[
						"На train модель уже переуверена",
						"в другую сторону; калибратор выучит",
						"ложный масштаб. Нужен свой split.",
					],
				),
			],
		},
		// ======================== L6 ========================
		CurriculumNode {
			id: "l6-beta-binomial".to_owned(),
			level: 6,
			title: "Сопряжённое Beta-Binomial обновление".to_owned(),
			summary: "Байесовское обновление доли ошибок простым прибавлением счётчиков к априору."
				.to_owned(),
			prerequisites: vec!["l2-bernoulli-binom".to_owned(), "l1-base-rate".to_owned()],
			starter_due: false,
			intuition: vec![
				"Если до запуска новой очереди триажа наши знания о доле ошибок описаны как Beta(alpha0, beta0), то alpha0 можно читать как число «воображаемых прошлых ошибок», а beta0 — «воображаемых успехов».".to_owned(),
				"После прихода n новых заявок с k ошибками апостериорное распределение без всяких интегралов равно Beta(alpha0 + k, beta0 + n - k). Чем больше реальных данных n, тем быстрее они перевешивают априор.".to_owned(),
			],
			worked_example: "Априор Beta(2, 18) (среднее 10%, вес 20 псевдо-заявок). Пришло n = 20 заявок с k = 4 ошибками (20%). Апостериор Beta(6, 34) даёт взвешенное среднее 6 / 40 = 15.0% вместо скачка сразу в 20%.".to_owned(),
			lab_model: build_lab_model(LabKind::BetaBinomial),
			python_lab: "a0, b0, n, k = 2.0, 18.0, 20, 4\na1, b1 = a0 + k, b0 + (n - k)\nmean = a1 / (a1 + b1)\nsd = ((a1*b1) / ((a1+b1)**2 * (a1+b1+1))) ** 0.5\nprint(f'Beta({a1:.0f},{b1:.0f}): mean={mean:.2%}, sd={sd:.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l6-beta-binomial-1",
					"Как обновляется Beta(a0, b0) после k ошибок из n?",
					&[
						"Просто сложить счётчики:",
						"Beta(a0 + k, b0 + n - k).",
						"Среднее = (a0+k)/(a0+b0+n).",
					],
				),
				cue(
					"cue-l6-beta-binomial-2",
					"Что означает сумма a0 + b0 у априора Beta?",
					&[
						"Эффективный размер априорной",
						"выборки (сколько реальных заявок",
						"нужно для веса 50/50 с априором).",
					],
				),
			],
		},
		CurriculumNode {
			id: "l6-shrinkage".to_owned(),
			level: 6,
			title: "Shrinkage к априору для редких сегментов".to_owned(),
			summary: "Почему «2 ошибки из 5» не повод объявлять сегмент на 40% сломанным."
				.to_owned(),
			prerequisites: vec!["l6-beta-binomial".to_owned(), "l3-wilson-ci".to_owned()],
			starter_due: false,
			intuition: vec![
				"Если разрезать поток заявок на 50 мелких категорий, в какой-то категории из 5 заявок обязательно случайно выпадет 2 ошибки (40%). Наивная MLE k/n заставит вас чинить шум, а не реальный баг.".to_owned(),
				"Эмпирический Bayes / Shrinkage стягивает оценку редкого сегмента к общему среднему mu: p_shrunk = (k + m*mu) / (n + m). При малом n доминирует априор; когда сегмент набирает сотни заявок, данные берут верх.".to_owned(),
			],
			worked_example: "Глобальная ошибка mu = 6%, сила априора m = 30. В новом сегменте k = 2 из n = 5 (наивно 40%). Сглаженная оценка = (2 + 30*0.06) / (5 + 30) = 3.8 / 35 = 10.86% (вес априора 85.7%).".to_owned(),
			lab_model: build_lab_model(LabKind::Shrinkage),
			python_lab: "mu, m, n, k = 0.06, 30, 5, 2\nshrunk = (k + m * mu) / (n + m)\nprint(f'MLE={k/n:.1%}, shrunk={shrunk:.2%}, prior_w={m/(n+m):.1%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l6-shrinkage-1",
					"В новом сегменте 2/5 ошибок (40%) при глобальных 6%. Что делать?",
					&[
						"Применить shrinkage (k+m*mu)/(n+m).",
						"При m=30 это даст 10.9%, а не 40%.",
						"Не крутить порог по 5 заявкам.",
					],
				),
				cue(
					"cue-l6-shrinkage-2",
					"Как меняется вес априора m/(n+m) с ростом n?",
					&[
						"При n << m вес близок к 1 (априор).",
						"При n == m ровно 50/50.",
						"При n >> m данные берут верх.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l6-hierarchical".to_owned(),
			level: 6,
			title: "Иерархические модели и частичный пулинг".to_owned(),
			summary: "Адаптивная сила стягивания из соотношения шума выборки и разброса между группами."
				.to_owned(),
			prerequisites: vec!["l6-shrinkage".to_owned(), "l2-expect-var".to_owned()],
			starter_due: false,
			intuition: vec![
				"Полный пулинг игнорирует специфику сегментов (всем одно глобальное среднее); отсутствие пулинга верит шумному k/n в каждом мелком сегменте. Иерархическая модель автоматически выбирает золотую середину.".to_owned(),
				"Фактор пулинга B = v_within / (v_within + tau^2) сравнивает выборочный шум группы v_within = mu(1-mu)/n с реальным разбросом между сегментами tau^2. Если сегменты по природе похожи (tau мало), модель пулит сильнее; если реально разные — доверяет группе быстрее.".to_owned(),
			],
			worked_example: "Глобально mu = 8%, межсегментный разброс tau = 0.04 (tau^2 = 0.0016). В сегменте n = 20, наблюдаем 25%: v_within = 0.08*0.92/20 = 0.00368, B = 69.7%, частично пулированная оценка = 13.15%.".to_owned(),
			lab_model: build_lab_model(LabKind::Hierarchical),
			python_lab: "mu, seg_obs, n, tau = 0.08, 0.25, 20, 0.04\nv_w = mu * (1 - mu) / n\nB = v_w / (v_w + tau**2)\nprint(f'B={B:.1%}, pooled={(1-B)*seg_obs + B*mu:.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l6-hierarchical-1",
					"От чего зависит сила частичного пулинга B в группе?",
					&[
						"B = v_within / (v_within + tau^2).",
						"Меньше n или меньше разброс tau ->",
						"сильнее стягивание к среднему mu.",
					],
				),
				cue(
					"cue-l6-hierarchical-2",
					"Зачем иерархический пулинг вместо ручного подбора m?",
					&[
						"tau^2 оценивается из всех сегментов,",
						"давая каждому сегменту адаптивный",
						"баланс между локальным и общим.",
					],
				),
			],
		},
		// ======================== L7 ========================
		CurriculumNode {
			id: "l7-leakage-splits".to_owned(),
			level: 7,
			title: "Утечка данных, Group K-Fold и временные сплиты".to_owned(),
			summary: "Почему случайный сплит по заявкам завышает качество при повторных клиентах и дрейфе."
				.to_owned(),
			prerequisites: vec!["l3-sampling-bias".to_owned(), "l2-lln-clt-mc".to_owned()],
			starter_due: false,
			intuition: vec![
				"Если один клиент или шаблон заявки генерирует по 10 тикетов, случайный train/val сплит разложит его тикеты по обе стороны границы. Модель запомнит почерк клиента и покажет блестящую валидацию, но провалится на новых клиентах в проде.".to_owned(),
				"Два обязательных правила валидации триажа: группировка по сущности (Group K-Fold по client_id / thread_id) и временной сплит (train строго раньше test), плюс все трансформации и калибраторы обучаются только внутри train-фолда.".to_owned(),
			],
			worked_example: "80 клиентов по 10 заявок (800 строк). При случайном сплите 60% клиентов попали в train и val: видимая ошибка падает до 6.6%, хотя честный Group K-Fold показывает 12.0% (+5.4 п.п. иллюзии).".to_owned(),
			lab_model: build_lab_model(LabKind::LeakageSplits),
			python_lab: "true_err, leak_frac = 0.12, 0.60\nleaked = true_err * (1 - 0.75 * leak_frac)\nprint(f'leaked={leaked:.2%}, honest={true_err:.2%}, gap={true_err-leaked:.2%}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l7-leakage-splits-1",
					"У клиента по 10 похожих заявок. Как резать train/val?",
					&[
						"Group K-Fold (client_id) + срез",
						"по времени (прошлое -> будущее).",
						"Случайный сплит даст утечку групп.",
					],
				),
				cue(
					"cue-l7-leakage-splits-2",
					"Калибратор или scaler обучили до split. Что сломалось?",
					&[
						"Утечка статистики теста в train.",
						"Валидация становится оптимистичной;",
						"всё обучение — строго внутри фолда.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l7-paired-mcnemar".to_owned(),
			level: 7,
			title: "Paired Bootstrap и тест Макнемара: B > A".to_owned(),
			summary: "Парное сравнение моделей на общих заявках: решают только несовпадающие пары."
				.to_owned(),
			prerequisites: vec!["l7-leakage-splits".to_owned(), "l3-rule-of-three-boot".to_owned()],
			starter_due: false,
			intuition: vec![
				"Сравнивать модель B и модель A через перекрытие их отдельных доверительных интервалов неэффективно: обе модели ошибаются на одних и тех же «сложных» заявках, и этот общий шум раздувает погрешность.".to_owned(),
				"Парный тест Макнемара смотрит только на заявки, где модели разошлись: n01 (A ошиблась, B права) против n10 (A права, B ошиблась). Если B лучше на 24 заявках и хуже на 9, точный биномиальный тест сразу проверяет гипотезу 50/50; для сложных метрик аналогично работает Paired Bootstrap.".to_owned(),
			],
			worked_example: "На 1000 общих заявок: n01 = 24 (выиграла B), n10 = 9 (выиграла A), всего 33 расхождения. Точный двусторонний p-value Макнемара = 0.0135 (< 0.05), чистый выигрыш +1.50 п.п. статистически значим.".to_owned(),
			lab_model: build_lab_model(LabKind::PairedMcNemar),
			python_lab: "import math\nn01, n10 = 24, 9\nn = n01 + n10\np_exact = 2 * sum(math.comb(n, i) * 0.5**n for i in range(min(n01, n10) + 1))\nprint(f'disc={n}, p_exact={min(1.0, p_exact):.4f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l7-paired-mcnemar-1",
					"На какие пары заявок смотрит тест Макнемара для B > A?",
					&[
						"Только на несовпадающие: n01 и n10.",
						"Где обе правы или обе ошиблись,",
						"разницу между A и B не меняет.",
					],
				),
				cue(
					"cue-l7-paired-mcnemar-2",
					"Почему парный bootstrap сильнее двух отдельных CI?",
					&[
						"Вычитает общий шум трудных заявок:",
						"дисперсия разницы (B - A) на общих",
						"примерах намного меньше.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l7-ab-power".to_owned(),
			level: 7,
			title: "A/B-тесты, p-value и статистическая мощность".to_owned(),
			summary: "Сколько заявок нужно до запуска и почему «подглядывание» ломает p-value."
				.to_owned(),
			prerequisites: vec!["l2-expect-var".to_owned(), "l7-paired-mcnemar".to_owned()],
			starter_due: false,
			intuition: vec![
				"p-value — НЕ вероятность того, что модель B хуже A. Это шанс увидеть столь же крайний перевес при условии, что реальной разницы нет. Останавливать тест в первый день, когда p < 0.05 («peeking»), завышает ложные победы с 5% до 25%+.".to_owned(),
				"До старта A/B фиксируют минимальный значимый эффект (MDE), alpha (обычно 5%) и мощность 1 - beta (обычно 80%). Если трафика хватает лишь на 10% нужного объёма, «нет значимости» говорит о слабости теста, а не об отсутствии эффекта.".to_owned(),
			],
			worked_example: "Базовая ошибка 10%, хотим поймать улучшение MDE = 2 п.п. (до 8%) с alpha = 5% и мощностью 80%. Нужно ~3208 заявок на каждую ветку (6416 всего) — около 12.8 дня при 500 заявках/день.".to_owned(),
			lab_model: build_lab_model(LabKind::AbPower),
			python_lab: "import math\np1, mde = 0.10, 0.02\np2 = p1 - mde\nz_a, z_b = 1.96, 0.8416\nn_arm = math.ceil(((z_a + z_b)**2 * (p1*(1-p1) + p2*(1-p2))) / (mde**2))\nprint(f'n_per_arm={n_arm}, total={2*n_arm}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l7-ab-power-1",
					"p-value = 0.03. Значит ли это 97% шанс, что B лучше?",
					&[
						"Нет! Это P(данные | H0: B == A).",
						"Не путай P(D|H0) с P(H0|D).",
						"Нужны априор и фиксированный n.",
					],
				),
				cue(
					"cue-l7-ab-power-2",
					"Почему нельзя останавливать A/B в момент первого p < 0.05?",
					&[
						"Многократная проверка раздувает",
						"ошибку I рода с 5% до 20-30%.",
						"Фиксируй n заранее или sequential.",
					],
				),
			],
		},
		// ======================== L8 ========================
		CurriculumNode {
			id: "l8-cost-threshold".to_owned(),
			level: 8,
			title: "Матрица цен ошибок и оптимальный порог".to_owned(),
			summary: "Порог Байеса t* = C_fp/(C_fp+C_fn) и трёхзонная полоса Reject по Чоу."
				.to_owned(),
			prerequisites: vec!["l4-reject-option".to_owned(), "l5-calibration-ece".to_owned()],
			starter_due: true,
			intuition: vec![
				"Порог 0.5 оптимален только тогда, когда ложная блокировка и пропуск нарушения стоят одинаково. В реальном триаже цены асимметричны: ожидаемая цена авто-одобрения равна p*C_fn, авто-блокировки — (1-p)*C_fp. Они равны ровно при t* = C_fp / (C_fp + C_fn).".to_owned(),
				"Добавляя ручную проверку за цену C_reject, получаем правило Чоу с двумя порогами: [t_low = C_rej/C_fn; t_high = 1 - C_rej/C_fp]. Если C_rej слишком велика и t_low >= t_high, ручная полоса схлопывается в один порог t*.".to_owned(),
			],
			worked_example: "C_fp = 20, C_fn = 100, C_reject = 10. Бинарный порог t* = 20/120 = 16.67%. Полоса Reject: t_low = 10/100 = 10%, t_high = 1 - 10/20 = 50%. При p = 20% цена Approve=20, Block=16, Reject=10 -> выгоднее Reject!".to_owned(),
			lab_model: build_lab_model(LabKind::CostThreshold),
			python_lab: "c_fp, c_fn, c_rej = 20.0, 100.0, 10.0\nt_star = c_fp / (c_fp + c_fn)\nt_lo, t_hi = c_rej / c_fn, 1.0 - c_rej / c_fp\nprint(f't*={t_star:.2%}, reject_band=[{t_lo:.1%}, {t_hi:.1%}]')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l8-cost-threshold-1",
					"C_fp=20, C_fn=100. Какой оптимальный бинарный порог t*?",
					&[
						"t* = C_fp / (C_fp + C_fn).",
						"t* = 20 / 120 = 16.7% (не 50%!).",
						"Требует калиброванной p(bad|x).",
					],
				),
				cue(
					"cue-l8-cost-threshold-2",
					"Как найти границы полосы Reject при цене проверки C_rej?",
					&[
						"t_low = C_rej / C_fn.",
						"t_high = 1 - C_rej / C_fp.",
						"Reject выгоден, если t_low < t_high.",
					],
				),
				cue(
					"cue-l8-cost-threshold-3",
					"Когда полоса Reject полностью исчезает?",
					&[
						"Когда t_low >= t_high, то есть",
						"C_rej >= C_fp*C_fn / (C_fp + C_fn).",
						"Тогда проверка дороже авто-риска.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l8-conformal".to_owned(),
			level: 8,
			title: "Conformal Prediction и гарантия при exchangeability".to_owned(),
			summary: "Конечная безраспределенческая гарантия покрытия 1-alpha поверх любой модели."
				.to_owned(),
			prerequisites: vec!["l3-wilson-ci".to_owned(), "l4-reject-option".to_owned()],
			starter_due: false,
			intuition: vec![
				"Split Conformal Prediction берёт любую обученную модель и отдельную калибровочную выборку из n_cal заявок, считает на ней оценки несоответствия (nonconformity scores) и берёт квантиль уровня ceil((n_cal + 1)*(1 - alpha)) / n_cal.".to_owned(),
				"Без каких-либо предположений о нормальности данных это даёт строгую конечную гарантию: истинная метка попадёт в предсказанное множество с вероятностью не ниже 1 - alpha (если новая заявка обмениваема с калибровкой — exchangeability). Если в множество попали оба класса — это естественный Reject!".to_owned(),
			],
			worked_example: "При n_cal = 199 и целевом риске alpha = 5% берём ранг ceil(200 * 0.95) = 190 из 199 (95.48%-й квантиль). Покрытие гарантировано в [95.00%; 95.50%]. При n_cal < 19 конечного 95%-го порога нет.".to_owned(),
			lab_model: build_lab_model(LabKind::Conformal),
			python_lab: "import math\nn_cal, alpha = 199, 0.05\nrank = math.ceil((n_cal + 1) * (1 - alpha))\nprint(f'rank={rank}/{n_cal}, q={rank/n_cal:.4f}, cov=[{1-alpha:.3f}, {1-alpha+1/(n_cal+1):.3f}]')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l8-conformal-1",
					"Какое единственное условие нужно Conformal Prediction?",
					&[
						"Exchangeability: новая заявка и",
						"калибровка из одного распределения.",
						"При дрейфе гарантия 1-alpha падает.",
					],
				),
				cue(
					"cue-l8-conformal-2",
					"Как Conformal естественно задаёт опцию Reject в триаже?",
					&[
						"Если в множество попали оба класса",
						"{Approve, Block} (или пусто),",
						"заявка уходит на ручную проверку.",
					],
				),
			],
		},
		CurriculumNode {
			id: "l8-drift".to_owned(),
			level: 8,
			title: "Covariate/Label/Prior Shift и детекция дрейфа".to_owned(),
			summary: "Три вида сдвига распределения, индекс PSI и точная поправка логита при Prior Shift."
				.to_owned(),
			prerequisites: vec!["l1-base-rate".to_owned(), "l5-calibration-ece".to_owned()],
			starter_due: false,
			intuition: vec![
				"В проде распределение данных неизбежно плывёт, причём тремя разными способами: Covariate Shift (меняется P(x), но P(y|x) прежнее), Prior/Label Shift (меняется базовая частота P(y), например всплеск спама в выходные), и Concept Drift (меняется само правило P(y|x)).".to_owned(),
				"Чистый Prior Shift лечится аналитически без переобучения: к логиту модели прибавляется точный сдвиг ln(odds_prod / odds_train). А для раннего оповещения по распределению скоров используют индекс PSI (<0.10 стабильно, 0.10–0.25 внимание, >=0.25 тревога).".to_owned(),
			],
			worked_example: "Базовая доля спама выросла с 5% на обучении до 20% в проде. Множитель шансов = (0.20/0.80)/(0.05/0.95) = 4.75x, поправка к логиту = +ln(4.75) = +1.558. Сдвиг верхнего бина на +14 п.п. даёт PSI = 0.080 (<0.10).".to_owned(),
			lab_model: build_lab_model(LabKind::Drift),
			python_lab: "import math\np_tr, p_pr = 0.05, 0.20\nmult = (p_pr/(1-p_pr)) / (p_tr/(1-p_tr))\nprint(f'odds_mult={mult:.3f}, delta_logit={math.log(mult):+.3f}')\n".to_owned(),
			cues: vec![
				cue(
					"cue-l8-drift-1",
					"Базовая доля спама выросла в 4x. Как поправить логит?",
					&[
						"Prior Shift: прибавить к логиту",
						"delta = ln(odds_prod / odds_train).",
						"Переобучать веса сразу не нужно.",
					],
				),
				cue(
					"cue-l8-drift-2",
					"Как читать пороги индекса стабильности PSI?",
					&[
						"PSI < 0.10: распределение стабильно.",
						"0.10..0.25: умеренный сдвиг.",
						"PSI >= 0.25: тревога дрейфа.",
					],
				),
				cue(
					"cue-l8-drift-3",
					"Чем Covariate Shift отличается от Concept Drift?",
					&[
						"Covariate: меняется P(x), правило",
						"P(y|x) прежнее. Concept Drift:",
						"меняется сама связь x -> y.",
					],
				),
			],
		},
	]
}
