//! Exact canonical `FSRS-6` spaced-repetition scheduler.
//!
//! Implements the open-spaced-repetition `FSRS-6` model with all 21 weights
//! (`w[0..21]`):
//! - trainable power-law forgetting curve:
//!   `R(t, S) = (1 + factor * t / S)^(-w20)` with `factor = 0.9^(-1/w20) - 1`;
//! - initial stability `S0(G) = w[G - 1]` and initial difficulty
//!   `D0(G) = clamp(w[4] - exp(w[5] * (G - 1)) + 1, 1, 10)`;
//! - linear-damped difficulty update with mean reversion toward `D0(Easy)`;
//! - same-day (short-term) review stability with `w[17..=19]`;
//! - recall stability increase with `w[8..=10, 15, 16]` and lapse stability with
//!   `w[11..=14]`;
//! - non-scheduling `FlagUnclear` outcome that records a cue quality defect
//!   without mutating stability, difficulty, state, or due timestamp;
//! - weighted multi-cue selection (`Again: 4, Hard: 3, Untried: 3, Good: 2,
//!   Easy: 1`) with strict cue pinning during `Learning` and `Relearning`.

use serde::{Deserialize, Serialize};

/// Milliseconds in one day (`86_400_000`).
pub const MS_PER_DAY: i64 = 86_400_000;

/// Milliseconds in one minute (`60_000`).
pub const MS_PER_MINUTE: i64 = 60_000;

/// Minimum stability floor in days.
pub const STABILITY_MIN: f64 = 0.001;

/// Minimum difficulty bound.
pub const DIFFICULTY_MIN: f64 = 1.0;

/// Maximum difficulty bound.
pub const DIFFICULTY_MAX: f64 = 10.0;

/// Default target retention probability (`0.90`).
pub const DEFAULT_DESIRED_RETENTION: f64 = 0.90;

/// Default maximum scheduled review interval in days (100 years).
pub const DEFAULT_MAX_INTERVAL_DAYS: f64 = 36_500.0;

/// Canonical open-spaced-repetition `FSRS-6` default 21 parameters (`w[0..21]`).
pub const DEFAULT_WEIGHTS: [f64; 21] = [
	0.212, 1.2931, 2.3065, 8.2956, // w0..w3: initial stability S0(1..4)
	6.4133, 0.8334, // w4..w5: initial difficulty D0(G)
	3.0194, 0.001, // w6..w7: difficulty delta & mean reversion weight
	1.8722, 0.1666, 0.796, // w8..w10: recall stability growth
	1.4835, 0.0614, 0.2629, 1.6483, // w11..w14: post-lapse stability
	0.6014, 1.8729, // w15..w16: hard penalty & easy bonus
	0.5425, 0.0912, 0.0658, // w17..w19: same-day short-term stability
	0.1542, // w20: trainable power-law decay exponent
];

/// Learning/relearning intraday step durations in minutes.
const LEARNING_AGAIN_MINS: i64 = 1;
const LEARNING_HARD_MINS: i64 = 5;
const RELEARNING_AGAIN_MINS: i64 = 5;
const RELEARNING_HARD_MINS: i64 = 10;

/// `FSRS-6` scheduling rating (`1..=4`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rating {
	/// Complete recall failure (`G = 1`).
	Again = 1,
	/// Recalled with significant difficulty (`G = 2`).
	Hard  = 2,
	/// Recalled correctly (`G = 3`).
	Good  = 3,
	/// Recalled effortlessly (`G = 4`).
	Easy  = 4,
}

impl Rating {
	/// Numeric FSRS grade `1..=4`.
	pub const fn as_u8(self) -> u8 {
		self as u8
	}

	/// Floating-point FSRS grade `1.0..=4.0`.
	pub const fn as_f64(self) -> f64 {
		self as u8 as f64
	}

	/// Parses from integer grade `1..=4`.
	pub const fn from_u8(code: u8) -> Option<Self> {
		match code {
			1 => Some(Self::Again),
			2 => Some(Self::Hard),
			3 => Some(Self::Good),
			4 => Some(Self::Easy),
			_ => None,
		}
	}

	/// Parses from CLI / wire string (`again|hard|good|easy` or `1|2|3|4`).
	pub fn parse_str(value: &str) -> Option<Self> {
		match value.trim().to_ascii_lowercase().as_str() {
			"1" | "again" | "снова" => Some(Self::Again),
			"2" | "hard" | "трудно" => Some(Self::Hard),
			"3" | "good" | "помню" | "хорошо" => Some(Self::Good),
			"4" | "easy" | "легко" => Some(Self::Easy),
			_ => None,
		}
	}
}

/// Complete outcome of a review interaction, including non-scheduling `FlagUnclear`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "rating", rename_all = "snake_case")]
pub enum ReviewOutcome {
	/// Normal `FSRS-6` graded recall.
	Graded(Rating),
	/// Cue quality defect flagged (`Неясно`): MUST NOT mutate FSRS schedule!
	FlagUnclear,
}

/// `FSRS-6` card lifecycle state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardState {
	/// Never reviewed yet.
	#[default]
	New,
	/// Initial learning phase (same-day steps; cue pinned).
	Learning,
	/// Graduated long-term review phase.
	Review,
	/// Post-lapse relearning phase (cue pinned until resolved).
	Relearning,
}

impl CardState {
	/// Whether the exact same cue must stay pinned until resolved.
	pub const fn pins_cue(self) -> bool {
		matches!(self, Self::Learning | Self::Relearning)
	}

	/// Stable string encoding for `SQLite`.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::New => "new",
			Self::Learning => "learning",
			Self::Review => "review",
			Self::Relearning => "relearning",
		}
	}

	/// Decodes from `SQLite` string.
	pub fn parse_str(s: &str) -> Option<Self> {
		match s {
			"new" => Some(Self::New),
			"learning" => Some(Self::Learning),
			"review" => Some(Self::Review),
			"relearning" => Some(Self::Relearning),
			_ => None,
		}
	}
}

/// Proposition activation state separating curriculum catalog from active due queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivationStatus {
	/// Present in the curriculum, not yet activated into the review queue.
	#[default]
	Available,
	/// Activated & scheduled in the review queue (`due_at_ms` governs overdue check).
	Due,
}

impl ActivationStatus {
	/// Stable string encoding for `SQLite`.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Available => "available",
			Self::Due => "due",
		}
	}

	/// Decodes from `SQLite` string.
	pub fn parse_str(s: &str) -> Option<Self> {
		match s {
			"available" => Some(Self::Available),
			"due" => Some(Self::Due),
			_ => None,
		}
	}
}

/// Configured `FSRS-6` scheduler parameters.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fsrs6Params {
	/// 21 `FSRS-6` model weights (`w[0..21]`).
	pub weights:            [f64; 21],
	/// Desired recall probability `r` in `(0, 1)` (default `0.90`).
	pub desired_retention:  f64,
	/// Upper bound on scheduled review intervals in days.
	pub max_interval_days:  f64,
}

impl Default for Fsrs6Params {
	fn default() -> Self {
		Self {
			weights:           DEFAULT_WEIGHTS,
			desired_retention: DEFAULT_DESIRED_RETENTION,
			max_interval_days: DEFAULT_MAX_INTERVAL_DAYS,
		}
	}
}

impl Fsrs6Params {
	/// Power-law forgetting curve factor `factor = 0.9^(-1 / w20) - 1`.
	pub fn factor(&self) -> f64 {
		let decay = self.weights[20].max(1e-6);
		0.9_f64.powf(-1.0 / decay) - 1.0
	}

	/// Power-law retrievability `R(t, S) = (1 + factor * t / S)^(-w20)` for `t >= 0` days.
	pub fn retrievability(&self, elapsed_days: f64, stability: f64) -> f64 {
		let t = elapsed_days.max(0.0);
		let s = stability.max(STABILITY_MIN);
		let decay = self.weights[20].max(1e-6);
		let factor = self.factor();
		(1.0 + factor * t / s).powf(-decay).clamp(0.0, 1.0)
	}

	/// Exact interval in days for target retention `r` given stability `S`:
	/// `I(r, S) = (S / factor) * (r^(-1 / w20) - 1)`.
	pub fn next_interval_raw(&self, stability: f64, desired_retention: f64) -> f64 {
		let s = stability.max(STABILITY_MIN);
		let r = desired_retention.clamp(0.01, 0.999);
		let decay = self.weights[20].max(1e-6);
		let factor = self.factor();
		let interval = (s / factor) * (r.powf(-1.0 / decay) - 1.0);
		interval.clamp(1.0, self.max_interval_days)
	}

	/// Rounded whole-day interval clamped to `[1, max_interval_days]`.
	pub fn next_interval_days(&self, stability: f64) -> i64 {
		self.next_interval_raw(stability, self.desired_retention)
			.round()
			.clamp(1.0, self.max_interval_days) as i64
	}

	/// Initial stability `S0(G) = w[G - 1]`.
	pub const fn init_stability(&self, rating: Rating) -> f64 {
		self.weights[rating.as_u8() as usize - 1].max(STABILITY_MIN)
	}

	/// Initial difficulty `D0(G) = clamp(w[4] - exp(w[5] * (G - 1)) + 1, 1, 10)`.
	pub fn init_difficulty(&self, rating: Rating) -> f64 {
		let g = rating.as_f64();
		let raw = self.weights[4] - (self.weights[5] * (g - 1.0)).exp() + 1.0;
		raw.clamp(DIFFICULTY_MIN, DIFFICULTY_MAX)
	}

	/// Updates difficulty with linear damping and mean reversion toward `D0(Easy)`.
	pub fn next_difficulty(&self, difficulty: f64, rating: Rating) -> f64 {
		let d = difficulty.clamp(DIFFICULTY_MIN, DIFFICULTY_MAX);
		let g = rating.as_f64();
		let delta_d = -self.weights[6] * (g - 3.0);
		let damped = d + delta_d * (10.0 - d) / 9.0;
		let d0_easy = self.init_difficulty(Rating::Easy);
		let reverted = self.weights[7] * d0_easy + (1.0 - self.weights[7]) * damped;
		reverted.clamp(DIFFICULTY_MIN, DIFFICULTY_MAX)
	}

	/// Same-day (short-term) review stability update using `w[17..=19]`:
	/// `S' = S * exp(w17 * (G - 3 + w18)) * S^(-w19)` (floored at `S` for `G >= 3`).
	pub fn short_term_stability(&self, stability: f64, rating: Rating) -> f64 {
		let s = stability.max(STABILITY_MIN);
		let g = rating.as_f64();
		let mut inc = (self.weights[17] * (g - 3.0 + self.weights[18])).exp() * s.powf(-self.weights[19]);
		if rating.as_u8() >= Rating::Good.as_u8() {
			inc = inc.max(1.0);
		}
		(s * inc).max(STABILITY_MIN)
	}

	/// Long-term recall stability growth for `Hard`, `Good`, or `Easy`.
	pub fn next_recall_stability(
		&self,
		difficulty: f64,
		stability: f64,
		retrievability: f64,
		rating: Rating,
	) -> f64 {
		let d = difficulty.clamp(DIFFICULTY_MIN, DIFFICULTY_MAX);
		let s = stability.max(STABILITY_MIN);
		let r = retrievability.clamp(0.0, 1.0);
		let hard_penalty = if rating == Rating::Hard { self.weights[15] } else { 1.0 };
		let easy_bonus = if rating == Rating::Easy { self.weights[16] } else { 1.0 };
		let growth = self.weights[8].exp()
			* (11.0 - d)
			* s.powf(-self.weights[9])
			* ((self.weights[10] * (1.0 - r)).exp() - 1.0)
			* hard_penalty
			* easy_bonus;
		(s * (1.0 + growth)).max(STABILITY_MIN)
	}

	/// Post-lapse stability after `Again` on an established card (`w[11..=14]`).
	pub fn next_forget_stability(
		&self,
		difficulty: f64,
		stability: f64,
		retrievability: f64,
	) -> f64 {
		let d = difficulty.clamp(DIFFICULTY_MIN, DIFFICULTY_MAX);
		let s = stability.max(STABILITY_MIN);
		let r = retrievability.clamp(0.0, 1.0);
		let s_forget = self.weights[11]
			* d.powf(-self.weights[12])
			* ((s + 1.0).powf(self.weights[13]) - 1.0)
			* (self.weights[14] * (1.0 - r)).exp();
		let s_upper = s / (self.weights[17] * self.weights[18]).exp();
		s_forget.min(s_upper).max(STABILITY_MIN)
	}

	/// Applies a review outcome to `schedule` at timestamp `reviewed_at_ms`.
	///
	/// - `ReviewOutcome::FlagUnclear` returns an exact clone of `schedule` (only
	///   bumping `revision` is NOT done — zero schedule mutation!).
	/// - `ReviewOutcome::Graded(rating)` computes the canonical `FSRS-6` update,
	///   updates `CardState`, sets `due_at_ms`, and manages `pinned_cue_id`.
	pub fn review(
		&self,
		schedule: &CardSchedule,
		outcome: ReviewOutcome,
		cue_id: &str,
		reviewed_at_ms: i64,
	) -> ReviewScheduleOutput {
		let ReviewOutcome::Graded(rating) = outcome else {
			return ReviewScheduleOutput {
				schedule:        schedule.clone(),
				elapsed_days:    0.0,
				retrievability:  schedule.current_retrievability(self, reviewed_at_ms),
				scheduled_days:  0.0,
				mutated:         false,
			};
		};

		let mut next = schedule.clone();
		next.activation = ActivationStatus::Due;

		let elapsed_days = next
			.last_review_ms
			.map_or(0.0, |prev| ((reviewed_at_ms - prev).max(0) as f64) / (MS_PER_DAY as f64));
		let retrievability = if next.state == CardState::New || next.stability <= 0.0 {
			1.0
		} else {
			self.retrievability(elapsed_days, next.stability)
		};

		let (new_stability, new_difficulty) = if next.state == CardState::New {
			(self.init_stability(rating), self.init_difficulty(rating))
		} else if elapsed_days < 1.0 {
			let s = self.short_term_stability(next.stability, rating);
			let d = self.next_difficulty(next.difficulty, rating);
			(s, d)
		} else {
			let d = self.next_difficulty(next.difficulty, rating);
			let s = if rating == Rating::Again {
				self.next_forget_stability(next.difficulty, next.stability, retrievability)
			} else {
				self.next_recall_stability(next.difficulty, next.stability, retrievability, rating)
			};
			(s, d)
		};

		next.stability = new_stability;
		next.difficulty = new_difficulty;
		next.reps = next.reps.saturating_add(1);
		next.last_review_ms = Some(reviewed_at_ms);
		next.revision = next.revision.saturating_add(1);

		let scheduled_days = match (schedule.state, rating) {
			(CardState::New | CardState::Learning, Rating::Again) => {
				next.state = CardState::Learning;
				next.pinned_cue_id = Some(cue_id.to_owned());
				next.due_at_ms = Some(reviewed_at_ms + LEARNING_AGAIN_MINS * MS_PER_MINUTE);
				(LEARNING_AGAIN_MINS as f64) / 1440.0
			},
			(CardState::New | CardState::Learning, Rating::Hard) => {
				next.state = CardState::Learning;
				next.pinned_cue_id = Some(cue_id.to_owned());
				next.due_at_ms = Some(reviewed_at_ms + LEARNING_HARD_MINS * MS_PER_MINUTE);
				(LEARNING_HARD_MINS as f64) / 1440.0
			},
			(CardState::Review, Rating::Again) => {
				next.state = CardState::Relearning;
				next.lapses = next.lapses.saturating_add(1);
				next.pinned_cue_id = Some(cue_id.to_owned());
				next.due_at_ms = Some(reviewed_at_ms + RELEARNING_AGAIN_MINS * MS_PER_MINUTE);
				(RELEARNING_AGAIN_MINS as f64) / 1440.0
			},
			(CardState::Relearning, Rating::Again) => {
				next.state = CardState::Relearning;
				next.pinned_cue_id = Some(cue_id.to_owned());
				next.due_at_ms = Some(reviewed_at_ms + RELEARNING_AGAIN_MINS * MS_PER_MINUTE);
				(RELEARNING_AGAIN_MINS as f64) / 1440.0
			},
			(CardState::Relearning, Rating::Hard) => {
				next.state = CardState::Relearning;
				next.pinned_cue_id = Some(cue_id.to_owned());
				next.due_at_ms = Some(reviewed_at_ms + RELEARNING_HARD_MINS * MS_PER_MINUTE);
				(RELEARNING_HARD_MINS as f64) / 1440.0
			},
			(CardState::New | CardState::Learning | CardState::Relearning, Rating::Good | Rating::Easy)
			| (CardState::Review, Rating::Hard | Rating::Good | Rating::Easy) => {
				next.state = CardState::Review;
				next.pinned_cue_id = None;
				let days = self.next_interval_days(new_stability);
				next.due_at_ms = Some(reviewed_at_ms + days * MS_PER_DAY);
				days as f64
			},
		};

		ReviewScheduleOutput {
			schedule: next,
			elapsed_days,
			retrievability,
			scheduled_days,
			mutated: true,
		}
	}
}

/// Persistent `FSRS-6` schedule state for one curriculum proposition (`node_id`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CardSchedule {
	/// Curriculum node identifier.
	pub node_id:        String,
	/// Whether this node is catalog-only (`Available`) or active in the queue (`Due`).
	pub activation:     ActivationStatus,
	/// `FSRS-6` learning/review state.
	pub state:          CardState,
	/// Memory stability `S` in days (`0.0` before first review).
	pub stability:      f64,
	/// Item difficulty `D` in `[1.0, 10.0]` (`0.0` before first review).
	pub difficulty:     f64,
	/// Total graded repetitions.
	pub reps:           u32,
	/// Total lapses (`Review -> Again`).
	pub lapses:         u32,
	/// Unix milliseconds of the last graded review.
	pub last_review_ms: Option<i64>,
	/// Unix milliseconds when this proposition next becomes due.
	pub due_at_ms:      Option<i64>,
	/// Cue pinned during `Learning` / `Relearning` so missed phrasing resolves before rotating.
	pub pinned_cue_id:  Option<String>,
	/// Monotonic revision bumped on every state mutation (for Even G2 gesture fencing).
	pub revision:       u64,
}

impl CardSchedule {
	/// Creates a fresh proposition schedule (`Available` by default, or immediately `Due` for starters).
	pub fn new(node_id: impl Into<String>, starter_due: bool, initial_due_ms: i64) -> Self {
		let (activation, due_at_ms) = if starter_due {
			(ActivationStatus::Due, Some(initial_due_ms))
		} else {
			(ActivationStatus::Available, None)
		};
		Self {
			node_id: node_id.into(),
			activation,
			state: CardState::New,
			stability: 0.0,
			difficulty: 0.0,
			reps: 0,
			lapses: 0,
			last_review_ms: None,
			due_at_ms,
			pinned_cue_id: None,
			revision: 1,
		}
	}

	/// Returns `true` when this node is activated and overdue at `now_ms`.
	pub fn is_due_at(&self, now_ms: i64) -> bool {
		self.activation == ActivationStatus::Due && self.due_at_ms.is_some_and(|due| due <= now_ms)
	}

	/// Computes current retrievability at `now_ms` (`1.0` for `New` cards).
	pub fn current_retrievability(&self, params: &Fsrs6Params, now_ms: i64) -> f64 {
		if self.state == CardState::New || self.stability <= 0.0 {
			return 1.0;
		}
		let elapsed_days = self
			.last_review_ms
			.map_or(0.0, |prev| ((now_ms - prev).max(0) as f64) / (MS_PER_DAY as f64));
		params.retrievability(elapsed_days, self.stability)
	}
}

/// Output of applying one [`ReviewOutcome`] to a [`CardSchedule`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewScheduleOutput {
	/// Updated schedule (unchanged for [`ReviewOutcome::FlagUnclear`]).
	pub schedule:       CardSchedule,
	/// Days elapsed since previous graded review (`0.0` for first review).
	pub elapsed_days:   f64,
	/// Retrievability immediately before this review.
	pub retrievability: f64,
	/// Next scheduled interval in days (fractional for intraday learning steps).
	pub scheduled_days: f64,
	/// `false` for [`ReviewOutcome::FlagUnclear`], `true` for graded reviews.
	pub mutated:        bool,
}

/// Candidate cue input for weighted multi-cue selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueWeightInput<'a> {
	/// Unique cue identifier.
	pub cue_id:        &'a str,
	/// Most recent graded rating for this cue (`None` = untried).
	pub last_rating:   Option<Rating>,
	/// Number of times this cue was flagged unclear.
	pub unclear_count: u32,
}

/// Selection weight for a cue's last rating (`Again: 4, Hard: 3, Untried: 3, Good: 2, Easy: 1`).
pub const fn cue_weight(last_rating: Option<Rating>) -> u32 {
	match last_rating {
		Some(Rating::Again) => 4,
		Some(Rating::Hard) | None => 3,
		Some(Rating::Good) => 2,
		Some(Rating::Easy) => 1,
	}
}

/// Selects the next cue for a proposition according to pinning and weighted rotation.
///
/// 1. When `schedule.state.pins_cue()` (`Learning` / `Relearning`) and
///    `schedule.pinned_cue_id` is present in `candidates`, returns that exact cue.
/// 2. Otherwise weights candidates (`Again: 4, Hard: 3, Untried: 3, Good: 2,
///    Easy: 1`), excluding unclear-flagged cues whenever at least one clean cue
///    exists, and performs a deterministic weighted draw from `seed`.
pub fn select_cue<'a>(
	schedule: &CardSchedule,
	candidates: &[CueWeightInput<'a>],
	seed: u64,
) -> Option<&'a str> {
	if candidates.is_empty() {
		return None;
	}
	if schedule.state.pins_cue()
		&& let Some(pinned) = schedule.pinned_cue_id.as_deref()
		&& let Some(found) = candidates.iter().find(|c| c.cue_id == pinned)
	{
		return Some(found.cue_id);
	}

	let has_clean = candidates.iter().any(|c| c.unclear_count == 0);
	let mut total_weight: u64 = 0;
	let mut weights: Vec<u64> = Vec::with_capacity(candidates.len());
	for c in candidates {
		let w = if has_clean && c.unclear_count > 0 {
			0
		} else {
			u64::from(cue_weight(c.last_rating))
		};
		weights.push(w);
		total_weight += w;
	}

	if total_weight == 0 {
		return Some(candidates[0].cue_id);
	}

	let mixed = splitmix64(seed);
	let mut target = mixed % total_weight;
	for (candidate, w) in candidates.iter().zip(weights) {
		if w == 0 {
			continue;
		}
		if target < w {
			return Some(candidate.cue_id);
		}
		target -= w;
	}
	Some(candidates[0].cue_id)
}

/// Deterministic `SplitMix64` mixer for reproducible cue/variant sampling.
pub const fn splitmix64(mut x: u64) -> u64 {
	x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
	x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
	x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
	x ^ (x >> 31)
}
