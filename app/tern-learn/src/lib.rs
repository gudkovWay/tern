//! Standalone core engine for Tern Learn.
//!
//! Provides:
//! - [`fsrs`]: canonical `FSRS-6` spaced-repetition scheduler (21 weights,
//!   power-law forgetting curve, same-day review formula, lapse relearning,
//!   `FlagUnclear` non-scheduling flag, and weighted multi-cue pinning).
//! - [`curriculum`] and [`labs`]: complete 9-level (`L0..L8`, 27 nodes)
//!   probability, statistics, and selective-classification curriculum over the
//!   sanitized synthetic domain twin (`Триаж заявок · синтетический двойник`).
//! - [`variant`]: deterministic parametric problem generator with a strict
//!   redaction boundary (`LearnerPrompt` vs `CommittedSolution`), 6-rung hint
//!   ladder (`R0..R5`), post-`Разбор` seed bumping, and gap-triggered cue
//!   draft proposals.
//! - [`store`]: crash-safe single-writer epistemic store separating objective
//!   graph (`graph/*.jsonl`), learner evidence (`sessions/events.jsonl`),
//!   append-only review history (`reviews/events.jsonl`), custom/draft cues
//!   (`cues/*.jsonl`), and rebuildable `SQLite` WAL index (`fsrs.sqlite`).
//! - [`plan`]: monotonic derived progress plan (`Upcoming` -> `Current` ->
//!   `Visited`), cross-agent `ResumeSnapshot`, and Even G2 card/summary
//!   builders.
//! - [`g2`]: Even G2 `strip_tofu`, `36ch` line-budget helpers, and typed card
//!   / idle-summary models.
//! - [`canvas`]: `.terncanvas` (`format = "tern-canvas"`, `version = 1`) and
//!   `.stx` knowledge-map exporters with schema validation.
//! - [`friction`]: strictly read-only JSONL friction detector (`SideQuestionAsked`,
//!   `IDontKnow`, `HintUsed(>=3)`, `FlagUnclear`, and `Разбор` stalls) for
//!   zero-token `L0` daemon watchers.

pub mod canvas;
pub mod curriculum;
pub mod friction;
pub mod fsrs;
pub mod g2;
pub mod labs;
pub mod plan;
pub mod store;
pub mod variant;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Current version of the embedded curriculum pack.
pub const PACK_VERSION: &str = "v1.0.0";

/// Soft daily review target across Desktop, Mobile, and Even G2.
pub const DEFAULT_DAILY_GOAL: usize = 6;

/// Sanitized synthetic domain twin title used across the curriculum.
pub const DOMAIN_TWIN_TITLE: &str = "Триаж заявок · синтетический двойник";

/// Environment variable overriding the live epistemic store root directory.
pub const LEARN_DIR_ENV: &str = "TERN_LEARN_DIR";

/// Environment variable overriding the user export/backup root directory.
pub const LEARN_EXPORT_DIR_ENV: &str = "TERN_LEARN_EXPORT_DIR";

/// Convenient result alias for `tern-learn` operations.
pub type LearnResult<T> = Result<T, LearnError>;

/// Errors produced by `tern-learn`.
#[derive(Debug, thiserror::Error)]
pub enum LearnError {
	/// Filesystem I/O failure.
	#[error("I/O error at {path}: {source}")]
	Io {
		/// Path involved in the failing operation.
		path:   PathBuf,
		/// Underlying OS I/O error.
		source: std::io::Error,
	},
	/// `SQLite` database error.
	#[error("SQLite error: {0}")]
	Sqlite(#[from] rusqlite::Error),
	/// `JSON` serialization or deserialization error.
	#[error("JSON error: {0}")]
	Json(#[from] serde_json::Error),
	/// Unknown curriculum node identifier.
	#[error("unknown curriculum node: {0}")]
	UnknownNode(String),
	/// Unknown cue identifier.
	#[error("unknown cue: {0}")]
	UnknownCue(String),
	/// Unknown cue draft identifier.
	#[error("unknown cue draft: {0}")]
	UnknownDraft(String),
	/// Invalid input or invariant violation.
	#[error("invalid argument: {0}")]
	InvalidInput(String),
	/// Validation failure (corrupt JSONL line, schema check, or G2 constraint).
	#[error("validation error: {0}")]
	Validation(String),
	/// Exclusive writer lock could not be acquired.
	#[error("failed to acquire writer lock at {path}: {source}")]
	Lock {
		/// Path to `writer.lock`.
		path:   PathBuf,
		/// Underlying OS error.
		source: std::io::Error,
	},
}

impl LearnError {
	/// Wraps a `std::io::Error` with its associated path.
	pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
		Self::Io { path: path.into(), source }
	}
}

/// Active learning surface mode on Desktop / Mobile / CLI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearnMode {
	/// Default Desktop learning mode: intuition -> worked example -> sliders -> check.
	#[default]
	Razbor,
	/// Optional pre-reveal prediction mode (auto-bumps seed after `Разбор`).
	Predict,
	/// Active recall & transfer practice mode.
	Practice,
	/// Question-first spaced-repetition review mode.
	Review,
}

impl LearnMode {
	/// Russian display label for UI chrome and summaries.
	pub const fn label_ru(self) -> &'static str {
		match self {
			Self::Razbor => "Разбор",
			Self::Predict => "Предикт",
			Self::Practice => "Тренировка",
			Self::Review => "Повтор",
		}
	}
}

/// Resolved filesystem layout for live store state and user export directories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearnPaths {
	/// Live epistemic state root (`TERN_LEARN_DIR` or `$XDG_DATA_HOME/tern/learn`).
	pub data_root:   PathBuf,
	/// User-facing export root (`~/storage/learn`).
	pub export_root: PathBuf,
}

impl LearnPaths {
	/// Resolves canonical live and export directories from the current environment.
	pub fn resolve() -> LearnResult<Self> {
		Self::resolve_with(|key| std::env::var_os(key).map(PathBuf::from))
	}

	/// Resolves directories using a custom environment lookup (useful in tests).
	pub fn resolve_with<F>(mut get_env: F) -> LearnResult<Self>
	where
		F: FnMut(&str) -> Option<PathBuf>,
	{
		let home = get_env("HOME").filter(|p| !p.as_os_str().is_empty());

		let data_root = if let Some(override_dir) =
			get_env(LEARN_DIR_ENV).filter(|p| !p.as_os_str().is_empty())
		{
			override_dir
		} else if let Some(xdg) = get_env("XDG_DATA_HOME").filter(|p| !p.as_os_str().is_empty()) {
			xdg.join("tern").join("learn")
		} else if let Some(home_dir) = home.as_ref() {
			home_dir.join(".local").join("share").join("tern").join("learn")
		} else {
			return Err(LearnError::InvalidInput(
				"neither TERN_LEARN_DIR, XDG_DATA_HOME, nor HOME is set".to_owned(),
			));
		};

		let export_root = if let Some(override_export) =
			get_env(LEARN_EXPORT_DIR_ENV).filter(|p| !p.as_os_str().is_empty())
		{
			override_export
		} else if let Some(home_dir) = home {
			home_dir.join("storage").join("learn")
		} else {
			data_root.join("exports")
		};

		Ok(Self { data_root, export_root })
	}

	/// Builds paths rooted at explicit directories (ideal for tests or custom mounts).
	pub fn from_roots(data_root: impl Into<PathBuf>, export_root: impl Into<PathBuf>) -> Self {
		Self { data_root: data_root.into(), export_root: export_root.into() }
	}

	/// Directory storing objective knowledge graph JSONL files (`graph/`).
	pub fn graph_dir(&self) -> PathBuf {
		self.data_root.join("graph")
	}

	/// Path to `graph/nodes.jsonl`.
	pub fn nodes_jsonl(&self) -> PathBuf {
		self.graph_dir().join("nodes.jsonl")
	}

	/// Path to `graph/chains.jsonl`.
	pub fn chains_jsonl(&self) -> PathBuf {
		self.graph_dir().join("chains.jsonl")
	}

	/// Directory storing immutable learner session evidence (`sessions/`).
	pub fn sessions_dir(&self) -> PathBuf {
		self.data_root.join("sessions")
	}

	/// Path to `sessions/events.jsonl`.
	pub fn session_events_jsonl(&self) -> PathBuf {
		self.sessions_dir().join("events.jsonl")
	}

	/// Directory storing append-only review events (`reviews/`).
	pub fn reviews_dir(&self) -> PathBuf {
		self.data_root.join("reviews")
	}

	/// Path to `reviews/events.jsonl`.
	pub fn review_events_jsonl(&self) -> PathBuf {
		self.reviews_dir().join("events.jsonl")
	}

	/// Directory storing custom and draft cues (`cues/`).
	pub fn cues_dir(&self) -> PathBuf {
		self.data_root.join("cues")
	}

	/// Path to `cues/custom.jsonl`.
	pub fn custom_cues_jsonl(&self) -> PathBuf {
		self.cues_dir().join("custom.jsonl")
	}

	/// Path to `cues/drafts.jsonl`.
	pub fn draft_cues_jsonl(&self) -> PathBuf {
		self.cues_dir().join("drafts.jsonl")
	}

	/// Path to the rebuildable `SQLite` WAL index (`fsrs.sqlite`).
	pub fn sqlite_path(&self) -> PathBuf {
		self.data_root.join("fsrs.sqlite")
	}

	/// Path to the exclusive mutation lock (`writer.lock`).
	pub fn writer_lock_path(&self) -> PathBuf {
		self.data_root.join("writer.lock")
	}

	/// Directory for consistent `VACUUM INTO` + JSONL backup snapshots.
	pub fn backups_dir(&self) -> PathBuf {
		self.export_root.join("backups")
	}

	/// Directory for exported study notes.
	pub fn notes_dir(&self) -> PathBuf {
		self.export_root.join("notes")
	}

	/// Directory for exported `.terncanvas` knowledge maps.
	pub fn canvas_dir(&self) -> PathBuf {
		self.export_root.join("canvas")
	}

	/// Ensures live directories exist on disk.
	pub fn ensure_live_dirs(&self) -> LearnResult<()> {
		for dir in [
			&self.data_root,
			&self.graph_dir(),
			&self.sessions_dir(),
			&self.reviews_dir(),
			&self.cues_dir(),
		] {
			ensure_dir(dir)?;
		}
		Ok(())
	}

	/// Ensures user export directories exist on disk.
	pub fn ensure_export_dirs(&self) -> LearnResult<()> {
		for dir in [&self.export_root, &self.backups_dir(), &self.notes_dir(), &self.canvas_dir()] {
			ensure_dir(dir)?;
		}
		Ok(())
	}
}

fn ensure_dir(dir: &Path) -> LearnResult<()> {
	std::fs::create_dir_all(dir).map_err(|err| LearnError::io(dir, err))
}

/// Returns current wall-clock time in Unix milliseconds using `jiff::Timestamp`.
pub fn now_ms() -> i64 {
	Timestamp::now().as_millisecond()
}

/// Computes lowercase SHA-256 hex digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
	let digest = Sha256::digest(bytes);
	bytes_to_hex(&digest)
}

fn bytes_to_hex(bytes: &[u8]) -> String {
	const HEX: &[u8; 16] = b"0123456789abcdef";
	let mut out = String::with_capacity(bytes.len() * 2);
	for &b in bytes {
		out.push(HEX[(b >> 4) as usize] as char);
		out.push(HEX[(b & 0x0f) as usize] as char);
	}
	out
}
