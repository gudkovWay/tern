//! Live plugin lifecycle: per-plugin reload modes, SHA-256 content revisions,
//! side-effect-free validation (`check`), safe candidate application, rollback
//! snapshots and structured host + window diagnostics.

use std::collections::BTreeMap;
#[cfg(native)]
use std::{
	collections::BTreeSet,
	fs,
	path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// Per-plugin live-reload mode when files change on disk.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReloadMode {
	/// Reload automatically on file-watcher change (default).
	#[default]
	Auto,
	/// Mark the plugin as modified without reloading until `apply`.
	Manual,
	/// Never auto-reload on file-watcher change.
	Disabled,
}

impl ReloadMode {
	/// Canonical lowercase name (`"auto"`, `"manual"`, `"disabled"`).
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Auto => "auto",
			Self::Manual => "manual",
			Self::Disabled => "disabled",
		}
	}
}

/// Which half or asset of a plugin a diagnostic belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Facet {
	/// `plugin.toml` manifest or package discovery.
	Manifest,
	/// Host/service Luau entry (`host.luau` / `service.luau`).
	Host,
	/// Window Luau entry (`window.luau`).
	Window,
	/// Restricted pane/window UI entry (`[ui.<name>]`).
	Ui,
	/// Stylesheet (`styles` or `[ui.<name>] styles`).
	Style,
}

impl Facet {
	/// Canonical lowercase name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Manifest => "manifest",
			Self::Host => "host",
			Self::Window => "window",
			Self::Ui => "ui",
			Self::Style => "style",
		}
	}
}

/// Lifecycle phase in which a diagnostic was produced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
	/// Manifest or file parsing.
	Parse,
	/// Side-effect-free `check`.
	Check,
	/// Initial entry load / registration.
	Load,
	/// Runtime hook, block, lens, formatter or command execution.
	Runtime,
	/// Coordinated `apply`.
	Apply,
	/// `rollback` to previous working snapshot.
	Rollback,
}

impl Phase {
	/// Canonical lowercase name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Parse => "parse",
			Self::Check => "check",
			Self::Load => "load",
			Self::Runtime => "runtime",
			Self::Apply => "apply",
			Self::Rollback => "rollback",
		}
	}
}

/// One structured diagnostic across host or window facets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDiagnostic {
	/// Plugin id.
	pub plugin:   String,
	/// Content revision SHA-256 associated with this diagnostic (empty if unknown).
	pub revision: String,
	/// Which facet failed (`manifest`, `host`, `window`, `ui`, `style`).
	pub facet:    Facet,
	/// Lifecycle phase (`parse`, `check`, `load`, `runtime`, `apply`, `rollback`).
	pub phase:    Phase,
	/// Package-relative file path when known.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub file:     Option<String>,
	/// 1-based line number when known.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub line:     Option<u32>,
	/// Error message.
	pub message:  String,
	/// Deduplicated occurrence count (>= 1).
	pub count:    u64,
}

/// Bounded deduplicating store of [`PluginDiagnostic`] entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiagnosticLog {
	entries: Vec<PluginDiagnostic>,
}

/// Most distinct diagnostic records kept per runtime.
const MAX_DIAGNOSTICS: usize = 512;

impl DiagnosticLog {
	/// Records a diagnostic, incrementing `count` when an identical one already exists.
	pub fn record(&mut self, mut diag: PluginDiagnostic) {
		if diag.count == 0 {
			diag.count = 1;
		}
		if let Some(existing) = self.entries.iter_mut().find(|e| {
			e.plugin == diag.plugin
				&& e.revision == diag.revision
				&& e.facet == diag.facet
				&& e.phase == diag.phase
				&& e.file == diag.file
				&& e.line == diag.line
				&& e.message == diag.message
		}) {
			existing.count = existing.count.saturating_add(diag.count);
			return;
		}
		if self.entries.len() >= MAX_DIAGNOSTICS {
			self.entries.remove(0);
		}
		self.entries.push(diag);
	}

	/// Merges diagnostics from another slice (e.g. from connected windows).
	pub fn merge(&mut self, other: impl IntoIterator<Item = PluginDiagnostic>) {
		for diag in other {
			self.record(diag);
		}
	}

	/// Clears diagnostics for a plugin (optionally limited to a facet).
	pub fn clear(&mut self, plugin: &str, facet: Option<Facet>) {
		self
			.entries
			.retain(|e| e.plugin != plugin || facet.is_some_and(|f| e.facet != f));
	}

	/// Clears all diagnostics.
	pub fn clear_all(&mut self) {
		self.entries.clear();
	}

	/// Queries diagnostics optionally filtered by `plugin` and/or `revision`.
	#[must_use]
	pub fn query(&self, plugin: Option<&str>, revision: Option<&str>) -> Vec<PluginDiagnostic> {
		self
			.entries
			.iter()
			.filter(|e| {
				plugin.is_none_or(|p| e.plugin == p)
					&& revision.is_none_or(|r| e.revision == r || e.revision.starts_with(r))
			})
			.cloned()
			.collect()
	}
}

/// Content-based SHA-256 fingerprint of a plugin package on disk.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageFingerprint {
	/// Combined SHA-256 hex digest over all tracked package files.
	pub revision: String,
	/// Relative POSIX path -> SHA-256 hex digest.
	pub files:    BTreeMap<String, String>,
}

impl PackageFingerprint {
	/// Sorted relative paths that were added, removed or modified between `self` and `other`.
	#[must_use]
	pub fn diff(&self, other: &Self) -> Vec<String> {
		let mut changed = Vec::new();
		for (path, hash) in &self.files {
			if other.files.get(path) != Some(hash) {
				changed.push(path.clone());
			}
		}
		for path in other.files.keys() {
			if !self.files.contains_key(path) {
				changed.push(path.clone());
			}
		}
		changed.sort();
		changed.dedup();
		changed
	}
}

/// Change summary for one plugin (`tern plugin changes`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginChange {
	/// Plugin id.
	pub plugin:             String,
	/// Configured live-reload mode.
	pub reload_mode:        ReloadMode,
	/// Whether disk content differs from the active loaded revision.
	pub modified:           bool,
	/// Revision currently active in the host runtime (`None` if not loaded).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub active_revision:    Option<String>,
	/// Revision currently on disk (`None` if removed from disk).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub candidate_revision: Option<String>,
	/// Sorted package-relative files differing between active and disk.
	pub changed_files:      Vec<String>,
	/// Package directory on disk when present.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub dir:                Option<String>,
	/// Whether a previous working revision snapshot is available for `rollback`.
	pub has_rollback:       bool,
}

/// Output of `tern plugin changes [id]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesReport {
	/// Matching plugins.
	pub plugins: Vec<PluginChange>,
}

/// Output of `tern plugin check <id>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckReport {
	/// Plugin id.
	pub plugin:          String,
	/// Whether every validation check succeeded.
	pub ok:              bool,
	/// Candidate content revision SHA-256 on disk.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub revision:        Option<String>,
	/// Currently active revision on host, when known.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub active_revision: Option<String>,
	/// Files differing from active revision, when known.
	#[serde(default)]
	pub changed_files:   Vec<String>,
	/// Structured validation diagnostics (empty when `ok`).
	pub diagnostics:     Vec<PluginDiagnostic>,
}

/// Outcome for one facet (`host` or one connected `window`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FacetStatus {
	/// Successfully applied/rolled back and active.
	Active,
	/// Failed to apply/roll back (previous live plugin kept intact when possible).
	Failed,
	/// Connected window did not answer within the coordination deadline.
	Timeout,
	/// Connected window runs an older protocol level that does not report window-apply results.
	Unsupported,
	/// This facet does not exist for this plugin (e.g. window-only plugin on host).
	NotApplicable,
}

impl FacetStatus {
	/// Canonical snake_case name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Active => "active",
			Self::Failed => "failed",
			Self::Timeout => "timeout",
			Self::Unsupported => "unsupported",
			Self::NotApplicable => "not_applicable",
		}
	}

	/// Whether this facet succeeded or did not need work.
	#[must_use]
	pub const fn is_ok(self) -> bool {
		matches!(self, Self::Active | Self::NotApplicable)
	}
}

/// Overall apply / rollback outcome — never claims false atomicity across host and windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApplyStatus {
	/// Host and every connected window are active at the target revision.
	Active,
	/// Host succeeded, but at least one connected window failed, timed out or could not confirm.
	Partial,
	/// Candidate rejected (revision mismatch, check failure, host load failure or no rollback snapshot).
	Failed,
}

impl ApplyStatus {
	/// Canonical lowercase name.
	#[must_use]
	pub const fn name(self) -> &'static str {
		match self {
			Self::Active => "active",
			Self::Partial => "partial",
			Self::Failed => "failed",
		}
	}
}

/// Host-facet outcome of `apply` or `rollback`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostApplyStatus {
	/// Status of the host facet.
	pub status:   FacetStatus,
	/// Active revision on host after the operation.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub revision: Option<String>,
	/// Error message when `status == Failed`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error:    Option<String>,
}

/// One connected window's outcome of `apply` or `rollback`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowApplyStatus {
	/// Daemon connection id.
	pub conn:     u64,
	/// Window key.
	pub window:   String,
	/// Status of this window's facet.
	pub status:   FacetStatus,
	/// Active revision in this window after the operation.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub revision: Option<String>,
	/// Error message when `status != Active && status != NotApplicable`.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error:    Option<String>,
}

/// Output of `tern plugin apply <id> [--expected-revision <rev>]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyReport {
	/// Plugin id.
	pub plugin:            String,
	/// Overall outcome (`active`, `partial`, `failed`).
	pub status:            ApplyStatus,
	/// Candidate revision on disk (or active revision).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub revision:          Option<String>,
	/// Expected revision passed via `--expected-revision`, if any.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub expected_revision: Option<String>,
	/// Previous working revision preserved for rollback, if any.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub previous_revision: Option<String>,
	/// Machine-readable error code when `status == Failed` (e.g. `revision_changed`, `check_failed`).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error:             Option<String>,
	/// Host-facet outcome.
	pub host:              HostApplyStatus,
	/// Per-window outcomes for connected local windows.
	pub windows:           Vec<WindowApplyStatus>,
	/// Diagnostics generated during check/apply.
	pub diagnostics:       Vec<PluginDiagnostic>,
}

/// Output of `tern plugin rollback <id>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackReport {
	/// Plugin id.
	pub plugin:            String,
	/// Overall outcome (`active`, `partial`, `failed`).
	pub status:            ApplyStatus,
	/// Restored working revision SHA-256.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub restored_revision: Option<String>,
	/// Revision that was active before rollback.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub previous_revision: Option<String>,
	/// Machine-readable error code when `status == Failed` (e.g. `no_rollback_snapshot`).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub error:             Option<String>,
	/// Host-facet outcome.
	pub host:              HostApplyStatus,
	/// Per-window outcomes for connected local windows.
	pub windows:           Vec<WindowApplyStatus>,
	/// Diagnostics generated during rollback.
	pub diagnostics:       Vec<PluginDiagnostic>,
}

/// Output of `tern plugin errors [id] [--revision <rev>]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorsReport {
	/// Structured diagnostics across host and window facets.
	pub errors: Vec<PluginDiagnostic>,
}

/// CLI -> Daemon live plugin request (`Request::PluginOp`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PluginOpRequest {
	/// `tern plugin changes [id]`
	Changes {
		/// Optional plugin id filter.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		plugin: Option<String>,
	},
	/// `tern plugin check <id>`
	Check {
		/// Plugin id to validate.
		plugin: String,
	},
	/// `tern plugin apply <id> [--expected-revision <rev>]`
	Apply {
		/// Plugin id to apply.
		plugin:            String,
		/// Optional expected SHA-256 revision from an earlier `check` or `changes`.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		expected_revision: Option<String>,
	},
	/// `tern plugin errors [id] [--revision <rev>]`
	Errors {
		/// Optional plugin id filter.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		plugin:   Option<String>,
		/// Optional revision SHA-256 (or prefix) filter.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		revision: Option<String>,
	},
	/// `tern plugin rollback <id>`
	Rollback {
		/// Plugin id to roll back.
		plugin: String,
	},
}

/// Daemon -> connected local window call (`Reply::PluginWindowCall`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WindowCall {
	/// Apply plugin `plugin` at `revision` (loading from `dir` when given, else from plugins dir).
	Apply {
		/// Plugin id.
		plugin:   String,
		/// Target content revision SHA-256.
		revision: String,
		/// Optional package or snapshot directory to load from.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		dir:      Option<String>,
		/// Updated host catalog JSON so the window updates its mirrored host catalog without a duplicate reload.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		catalog:  Option<String>,
	},
	/// Roll back plugin `plugin` to snapshot `dir` at `revision`.
	Rollback {
		/// Plugin id.
		plugin:   String,
		/// Restored content revision SHA-256.
		revision: String,
		/// Snapshot directory containing the restored revision's files.
		dir:      String,
		/// Updated host catalog JSON.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		catalog:  Option<String>,
	},
	/// Report structured window-facet diagnostics.
	Errors {
		/// Optional plugin id filter.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		plugin:   Option<String>,
		/// Optional revision SHA-256 (or prefix) filter.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		revision: Option<String>,
	},
}

/// Connected local window -> daemon answer (`Request::PluginWindowAnswer`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WindowReply {
	/// Answer to [`WindowCall::Apply`] or [`WindowCall::Rollback`].
	Apply {
		/// Window-facet status.
		status:      FacetStatus,
		/// Active revision in this window after the operation.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		revision:    Option<String>,
		/// Error summary when failed.
		#[serde(default, skip_serializing_if = "Option::is_none")]
		error:       Option<String>,
		/// Structured diagnostics recorded during window apply/rollback.
		#[serde(default)]
		diagnostics: Vec<PluginDiagnostic>,
	},
	/// Answer to [`WindowCall::Errors`].
	Errors {
		/// Structured window-facet diagnostics.
		errors: Vec<PluginDiagnostic>,
	},
}

/// Extracts `(file, line)` from a Luau/CSS/manifest error string, normalizing
/// paths inside `plugin_dir` to package-relative POSIX paths when possible.
#[must_use]
pub fn parse_location(message: &str, plugin_dir: Option<&std::path::Path>) -> (Option<String>, Option<u32>) {
	let first = message.lines().next().unwrap_or(message);
	// Match `[string "@path/file.luau"]:12:` or `[string "file.luau"]:12:`
	if let Some(start) = first.find("[string \"") {
		let rest = &first[start + 9..];
		if let Some(end) = rest.find("\"]:") {
			let raw_file = rest[..end].trim_start_matches('@');
			let after = &rest[end + 3..];
			let line = after
				.split(':')
				.next()
				.and_then(|n| n.trim().parse::<u32>().ok());
			let file = normalize_file(raw_file, plugin_dir);
			return (Some(file), line);
		}
	}
	// Match `path/to/file.luau:12:` or `file.css:12:3:`
	for token in first.split_whitespace() {
		let clean = token.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | '\'' | '"'));
		let Some((before, rest)) = clean.rsplit_once(':') else {
			continue;
		};
		// Could be `file:line:` (trailing colon) or `file:line:col`
		let (candidate_file, candidate_line) = if rest.is_empty() {
			if let Some((f, l)) = before.rsplit_once(':') {
				(f, l)
			} else {
				continue;
			}
		} else if rest.parse::<u32>().is_ok() {
			(before, rest)
		} else if let Some((f, l)) = before.rsplit_once(':') {
			if l.parse::<u32>().is_ok() {
				(f, l)
			} else {
				continue;
			}
		} else {
			continue;
		};
		if let Ok(line) = candidate_line.parse::<u32>()
			&& (candidate_file.ends_with(".luau")
				|| candidate_file.ends_with(".lua")
				|| candidate_file.ends_with(".css")
				|| candidate_file.ends_with(".toml"))
		{
			return (Some(normalize_file(candidate_file.trim_start_matches('@'), plugin_dir)), Some(line));
		}
	}
	(None, None)
}

fn normalize_file(raw: &str, plugin_dir: Option<&std::path::Path>) -> String {
	if let Some(dir) = plugin_dir {
		let p = std::path::Path::new(raw);
		if let Ok(rel) = p.strip_prefix(dir) {
			return rel.to_string_lossy().replace('\\', "/");
		}
		if let (Ok(cp), Ok(cdir)) = (std::fs::canonicalize(p), std::fs::canonicalize(dir))
			&& let Ok(rel) = cp.strip_prefix(&cdir)
		{
			return rel.to_string_lossy().replace('\\', "/");
		}
	}
	raw.replace('\\', "/")
}

/// Builds a [`PluginDiagnostic`] from an error string, automatically extracting `file` and `line`.
#[must_use]
pub fn diagnostic_from_error(
	plugin: &str,
	revision: &str,
	facet: Facet,
	phase: Phase,
	message: String,
	plugin_dir: Option<&std::path::Path>,
	default_file: Option<&str>,
) -> PluginDiagnostic {
	let (parsed_file, line) = parse_location(&message, plugin_dir);
	let file = parsed_file.or_else(|| default_file.map(|s| s.replace('\\', "/")));
	PluginDiagnostic {
		plugin: plugin.to_owned(),
		revision: revision.to_owned(),
		facet,
		phase,
		file,
		line,
		message,
		count: 1,
	}
}

#[cfg(native)]
mod native {
	use std::io::Read as _;

	use mlua::{Function, Lua, MultiValue, Table, Value};
	use sha2::Digest as _;
	use stencil_i18n::tr;

	use super::*;
	use crate::{
		clock::Clock,
		manifest::{self, Manifest, Package},
		vm::{Context, Owner, Profile, Setup, Vm},
		widget,
	};

	const MAX_DEPTH: usize = 8;
	const MAX_FILES: usize = 2048;
	const MAX_SNAPSHOT_BYTES: u64 = 16 << 20;
	const VCS_DIRS: [&str; 4] = [".git", ".hg", ".svn", ".jj"];
	const CHECK_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);

	/// Host `tern.on` hook names (mirrors `host::worker::HOOKS`).
	const HOST_HOOKS: [&str; 12] = [
		"spawn",
		"reopen",
		"command_started",
		"command_finished",
		"cwd",
		"title",
		"pane_exited",
		"process_exit",
		"widget_action",
		"message",
		"unload",
		"locale",
	];

	/// Window `tern.on` event names (mirrors `tern::plugins::window::EVENTS`).
	const WINDOW_EVENTS: [&str; 24] = [
		"window_start",
		"locale",
		"canvas_action",
		"canvas_resized",
		"widget_action",
		"annotation",
		"notification_action",
		"editor_hover",
		"budget",
		"agent_state",
		"focus",
		"pane_created",
		"pane_closed",
		"tab_created",
		"tab_closed",
		"command_started",
		"command_finished",
		"cwd",
		"title",
		"agent_finished",
		"float_moved",
		"session_ended",
		"process_exit",
		"unload",
	];

	fn is_vcs_or_hidden(name: &std::ffi::OsStr) -> bool {
		let s = name.to_string_lossy();
		s.starts_with('.') || VCS_DIRS.iter().any(|d| *d == s)
	}

	fn sha256_hex(bytes: &[u8]) -> String {
		let digest = sha2::Sha256::digest(bytes);
		stencil_encoding::hex::encode(&digest)
	}

	/// Computes the content-based SHA-256 fingerprint of a plugin package directory.
	///
	/// Hashes `plugin.toml`, all `.luau`/`.lua`/`.css` files, and any files
	/// referenced by `plugin.toml` (`styles`, `syntaxes`, `ui.*.images`, `locales`),
	/// ignoring mtimes and VCS directories.
	///
	/// # Errors
	/// When `dir` cannot be read.
	pub fn fingerprint_dir(dir: &Path) -> Result<PackageFingerprint, String> {
		if !dir.is_dir() {
			return Err(format!("plugin directory does not exist: {}", dir.display()));
		}
		let mut tracked = BTreeSet::<PathBuf>::new();
		walk_tracked(dir, dir, 0, &mut tracked);

		// Also include any extra files explicitly referenced in plugin.toml (images, syntaxes, locales).
		let manifest_path = dir.join("plugin.toml");
		if let Ok(text) = fs::read_to_string(&manifest_path)
			&& let Ok(manifest) = manifest::parse(&text)
		{
			for rel in &manifest.styles {
				add_if_inside(dir, Path::new(rel), &mut tracked);
			}
			for rel in &manifest.syntaxes {
				add_path_or_dir(dir, Path::new(rel), &mut tracked);
			}
			if let Some(loc) = &manifest.locales {
				add_path_or_dir(dir, Path::new(loc), &mut tracked);
			}
			for ui in manifest.ui.values() {
				add_if_inside(dir, Path::new(&ui.entry), &mut tracked);
				for rel in &ui.modules {
					add_if_inside(dir, Path::new(rel), &mut tracked);
				}
				for rel in &ui.styles {
					add_if_inside(dir, Path::new(rel), &mut tracked);
				}
				for rel in &ui.images {
					add_if_inside(dir, Path::new(rel), &mut tracked);
				}
				if let Some(loc) = &ui.locales {
					add_path_or_dir(dir, Path::new(loc), &mut tracked);
				}
			}
		}

		let mut files = BTreeMap::new();
		for rel in tracked {
			let full = dir.join(&rel);
			let Ok(bytes) = fs::read(&full) else {
				continue;
			};
			let key = rel.to_string_lossy().replace('\\', "/");
			files.insert(key, sha256_hex(&bytes));
		}

		let mut combined = sha2::Sha256::new();
		for (rel, digest) in &files {
			combined.update(rel.as_bytes());
			combined.update(b"\0");
			combined.update(digest.as_bytes());
			combined.update(b"\n");
		}
		let revision = stencil_encoding::hex::encode(&combined.finalize());
		Ok(PackageFingerprint { revision, files })
	}

	fn walk_tracked(root: &Path, dir: &Path, depth: usize, out: &mut BTreeSet<PathBuf>) {
		if depth > MAX_DEPTH || out.len() >= MAX_FILES {
			return;
		}
		let Ok(read) = fs::read_dir(dir) else {
			return;
		};
		let mut entries: Vec<_> = read.filter_map(Result::ok).collect();
		entries.sort_by_key(fs::DirEntry::file_name);
		for entry in entries {
			if out.len() >= MAX_FILES {
				return;
			}
			let name = entry.file_name();
			if is_vcs_or_hidden(&name) {
				continue;
			}
			let path = entry.path();
			let Ok(meta) = fs::metadata(&path) else {
				continue;
			};
			if meta.is_dir() {
				walk_tracked(root, &path, depth + 1, out);
			} else if meta.is_file() {
				let is_manifest = depth == 0 && name == "plugin.toml";
				let is_tracked_ext = path
					.extension()
					.and_then(|e| e.to_str())
					.is_some_and(|ext| matches!(ext, "luau" | "lua" | "css"));
				if (is_manifest || is_tracked_ext)
					&& let Ok(rel) = path.strip_prefix(root)
				{
					out.insert(rel.to_path_buf());
				}
			}
		}
	}

	fn add_if_inside(root: &Path, rel: &Path, out: &mut BTreeSet<PathBuf>) {
		if out.len() >= MAX_FILES {
			return;
		}
		let full = root.join(rel);
		if let (Ok(croot), Ok(cfull)) = (fs::canonicalize(root), fs::canonicalize(&full))
			&& cfull.starts_with(&croot)
			&& cfull.is_file()
			&& let Ok(clean_rel) = cfull.strip_prefix(&croot)
		{
			out.insert(clean_rel.to_path_buf());
		}
	}

	fn add_path_or_dir(root: &Path, rel: &Path, out: &mut BTreeSet<PathBuf>) {
		let full = root.join(rel);
		if full.is_file() {
			add_if_inside(root, rel, out);
		} else if full.is_dir() {
			let Ok(read) = fs::read_dir(&full) else {
				return;
			};
			for entry in read.filter_map(Result::ok) {
				if out.len() >= MAX_FILES {
					return;
				}
				let path = entry.path();
				if path.is_file()
					&& let Ok(r) = path.strip_prefix(root)
				{
					add_if_inside(root, r, out);
				}
			}
		}
	}

	/// Discovers all plugin directories in `plugins_dir`, mapping `(id, dir)`.
	///
	/// Unlike `manifest::load`, this includes packages whose `plugin.toml`
	/// currently has a parse error (falling back to the directory or `.path`
	/// stem) so `changes` and `check` can report them cleanly.
	#[must_use]
	pub fn discover_plugin_dirs(plugins_dir: &Path) -> BTreeMap<String, PathBuf> {
		let mut out = BTreeMap::new();
		let Ok(read) = fs::read_dir(plugins_dir) else {
			return out;
		};
		let mut paths: Vec<_> = read.filter_map(Result::ok).map(|e| e.path()).collect();
		paths.sort();
		for path in paths {
			let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
				continue;
			};
			if name.starts_with('.') {
				continue;
			}
			let (fallback_id, dir) = if path.extension().is_some_and(|e| e == "path") && path.is_file() {
				let stem = path
					.file_stem()
					.and_then(|s| s.to_str())
					.unwrap_or(name)
					.to_owned();
				let Ok(text) = fs::read_to_string(&path) else {
					continue;
				};
				let target = PathBuf::from(text.trim());
				if !target.is_absolute() || !target.is_dir() {
					continue;
				}
				(stem, target)
			} else if path.is_dir() {
				(name.to_owned(), path)
			} else {
				continue;
			};
			let id = read_manifest_id(&dir).unwrap_or(fallback_id);
			out.entry(id).or_insert(dir);
		}
		out
	}

	/// Reads the `id` field from `dir/plugin.toml` even if other manifest fields are invalid.
	fn read_manifest_id(dir: &Path) -> Option<String> {
		let text = fs::read_to_string(dir.join("plugin.toml")).ok()?;
		let table: toml::Table = toml::from_str(&text).ok()?;
		let id = table.get("id")?.as_str()?;
		manifest::valid_id(id).then(|| id.to_owned())
	}

	/// Locates plugin `id`'s package directory under `plugins_dir`.
	///
	/// # Errors
	/// When no directory or `.path` link for `id` exists.
	pub fn discover_plugin_dir(plugins_dir: &Path, id: &str) -> Result<PathBuf, String> {
		let all = discover_plugin_dirs(plugins_dir);
		all
			.get(id)
			.cloned()
			.ok_or_else(|| format!("no plugin {id:?} in {}", plugins_dir.display()))
	}

	/// Copies a package's regular files into `<data_root>/.snapshots/<id>/<revision>`
	/// so `rollback` can run the exact previous working revision without overwriting
	/// user files on disk.
	///
	/// # Errors
	/// When snapshot creation fails or exceeds [`MAX_SNAPSHOT_BYTES`].
	pub fn materialize_snapshot(
		data_root: &Path,
		id: &str,
		revision: &str,
		src_dir: &Path,
	) -> Result<PathBuf, String> {
		let snapshots_root = data_root.join(".snapshots").join(id);
		let dest = snapshots_root.join(revision);
		if dest.join("plugin.toml").is_file() {
			return Ok(dest);
		}
		fs::create_dir_all(&snapshots_root).map_err(|e| e.to_string())?;
		let staging = snapshots_root.join(format!(".staging-{revision}-{}", std::process::id()));
		let _ = fs::remove_dir_all(&staging);
		let mut copied_bytes = 0_u64;
		if let Err(err) = copy_package_files(src_dir, &staging, 0, &mut copied_bytes) {
			let _ = fs::remove_dir_all(&staging);
			return Err(err);
		}
		if dest.exists() {
			let _ = fs::remove_dir_all(&staging);
			return Ok(dest);
		}
		if let Err(err) = fs::rename(&staging, &dest) {
			let _ = fs::remove_dir_all(&staging);
			if dest.join("plugin.toml").is_file() {
				return Ok(dest);
			}
			return Err(err.to_string());
		}
		Ok(dest)
	}

	fn copy_package_files(
		src: &Path,
		dst: &Path,
		depth: usize,
		copied_bytes: &mut u64,
	) -> Result<(), String> {
		if depth > MAX_DEPTH {
			return Ok(());
		}
		fs::create_dir_all(dst).map_err(|e| e.to_string())?;
		let read = fs::read_dir(src).map_err(|e| e.to_string())?;
		for entry in read.filter_map(Result::ok) {
			let name = entry.file_name();
			if is_vcs_or_hidden(&name) {
				continue;
			}
			let from = entry.path();
			let to = dst.join(&name);
			let Ok(meta) = fs::metadata(&from) else {
				continue;
			};
			if meta.is_dir() {
				copy_package_files(&from, &to, depth + 1, copied_bytes)?;
			} else if meta.is_file() {
				*copied_bytes = copied_bytes.saturating_add(meta.len());
				if *copied_bytes > MAX_SNAPSHOT_BYTES {
					return Err(format!("plugin snapshot exceeds {MAX_SNAPSHOT_BYTES} bytes"));
				}
				let mut bytes = Vec::with_capacity(meta.len().min(MAX_SNAPSHOT_BYTES) as usize);
				fs::File::open(&from)
					.map_err(|e| e.to_string())?
					.take(MAX_SNAPSHOT_BYTES)
					.read_to_end(&mut bytes)
					.map_err(|e| e.to_string())?;
				fs::write(&to, &bytes).map_err(|e| e.to_string())?;
			}
		}
		Ok(())
	}

	/// Removes obsolete snapshot directories for plugin `id`, keeping only revisions in `keep`.
	pub fn prune_snapshots(data_root: &Path, id: &str, keep: &[&str]) {
		let root = data_root.join(".snapshots").join(id);
		let Ok(read) = fs::read_dir(&root) else {
			return;
		};
		for entry in read.filter_map(Result::ok) {
			let name = entry.file_name();
			let Some(s) = name.to_str() else {
				continue;
			};
			if !keep.contains(&s) {
				let _ = fs::remove_dir_all(entry.path());
			}
		}
	}

	/// Side-effect-free validation of plugin `id` under `plugins_dir`:
	///
	/// 1. Manifest parsing and file/asset checks (`manifest::package`)
	/// 2. Top-level CSS stylesheet syntax validation
	/// 3. Luau syntax/compile check of all `.luau`/`.lua` files in the package
	/// 4. Side-effect-free dry-run registration validation for `host`, `window` and `[ui.*]` entries
	///
	/// Never unloads or mutates any running plugin.
	#[must_use]
	pub fn check_plugin(
		plugins_dir: &Path,
		id: &str,
		active_fp: Option<&PackageFingerprint>,
	) -> CheckReport {
		let active_revision = active_fp.map(|f| f.revision.clone());
		let dir = match discover_plugin_dir(plugins_dir, id) {
			Ok(dir) => dir,
			Err(message) => {
				return CheckReport {
					plugin: id.to_owned(),
					ok: false,
					revision: None,
					active_revision,
					changed_files: Vec::new(),
					diagnostics: vec![PluginDiagnostic {
						plugin: id.to_owned(),
						revision: String::new(),
						facet: Facet::Manifest,
						phase: Phase::Check,
						file: None,
						line: None,
						message,
						count: 1,
					}],
				};
			},
		};
		check_plugin_dir(id, &dir, active_fp)
	}

	/// Side-effect-free validation of a plugin package directly at `dir`.
	#[must_use]
	pub fn check_plugin_dir(
		id: &str,
		dir: &Path,
		active_fp: Option<&PackageFingerprint>,
	) -> CheckReport {
		let active_revision = active_fp.map(|f| f.revision.clone());
		let fp = match fingerprint_dir(dir) {
			Ok(fp) => fp,
			Err(message) => {
				return CheckReport {
					plugin: id.to_owned(),
					ok: false,
					revision: None,
					active_revision,
					changed_files: Vec::new(),
					diagnostics: vec![PluginDiagnostic {
						plugin: id.to_owned(),
						revision: String::new(),
						facet: Facet::Manifest,
						phase: Phase::Check,
						file: None,
						line: None,
						message,
						count: 1,
					}],
				};
			},
		};
		let revision = fp.revision.clone();
		let changed_files = active_fp
			.map(|active| active.diff(&fp))
			.unwrap_or_else(|| fp.files.keys().cloned().collect());
		let mut log = DiagnosticLog::default();

		// 1. Manifest parse + package file validation.
		let package = match manifest::package(dir) {
			Ok(pkg) => pkg,
			Err(error) => {
				let facet = if error.contains(".css") || error.contains("style") {
					Facet::Style
				} else if error.contains("UI ") || error.contains("ui.") {
					Facet::Ui
				} else {
					Facet::Manifest
				};
				log.record(diagnostic_from_error(
					id,
					&revision,
					facet,
					Phase::Parse,
					error,
					Some(dir),
					Some("plugin.toml"),
				));
				// Still syntax-check any Luau files on disk so the user sees all syntax issues at once.
				syntax_check_luau_files(id, &revision, dir, &fp, None, &mut log);
				return CheckReport {
					plugin: id.to_owned(),
					ok: false,
					revision: Some(revision),
					active_revision,
					changed_files,
					diagnostics: log.query(None, None),
				};
			},
		};

		// 2. Top-level CSS stylesheet syntax check.
		for style in &package.manifest.styles {
			let path = package.path(style);
			match fs::read_to_string(&path) {
				Ok(text) => {
					let (_, errors) = stencil_ui::css::parse_stylesheet_deferred(&text, style);
					for err in errors {
						log.record(diagnostic_from_error(
							id,
							&revision,
							Facet::Style,
							Phase::Check,
							err.to_string(),
							Some(dir),
							Some(style),
						));
					}
				},
				Err(err) => {
					log.record(PluginDiagnostic {
						plugin: id.to_owned(),
						revision: revision.clone(),
						facet: Facet::Style,
						phase: Phase::Check,
						file: Some(style.replace('\\', "/")),
						line: None,
						message: err.to_string(),
						count: 1,
					});
				},
			}
		}

		// 3. Luau syntax/compile check across all .luau/.lua files in the package.
		let syntax_ok = syntax_check_luau_files(
			id,
			&revision,
			dir,
			&fp,
			Some(&package.manifest),
			&mut log,
		);

		// 4. Side-effect-free registration validation (only when syntax is clean).
		if syntax_ok {
			if let Some(host_entry) = package.manifest.host.as_deref() {
				validate_host_registrations(&package, host_entry, &revision, &mut log);
			}
			if let Some(window_entry) = package.manifest.window.as_deref() {
				validate_window_registrations(&package, window_entry, &revision, &mut log);
			}
			for bundle in &package.ui {
				validate_ui_bundle(id, &revision, dir, &package.manifest, bundle, &mut log);
			}
		}

		let diagnostics = log.query(None, None);
		CheckReport {
			plugin: id.to_owned(),
			ok: diagnostics.is_empty(),
			revision: Some(revision),
			active_revision,
			changed_files,
			diagnostics,
		}
	}

	fn facet_for_luau(rel: &str, manifest: Option<&Manifest>) -> Facet {
		let Some(m) = manifest else {
			return Facet::Host;
		};
		if m.host.as_deref().is_some_and(|h| h.replace('\\', "/") == rel) {
			return Facet::Host;
		}
		if m.window.as_deref().is_some_and(|w| w.replace('\\', "/") == rel) {
			return Facet::Window;
		}
		for ui in m.ui.values() {
			if ui.entry.replace('\\', "/") == rel
				|| ui.modules.iter().any(|mod_path| mod_path.replace('\\', "/") == rel)
			{
				return Facet::Ui;
			}
		}
		if m.window.is_some() && m.host.is_none() {
			Facet::Window
		} else {
			Facet::Host
		}
	}

	fn syntax_check_luau_files(
		id: &str,
		revision: &str,
		dir: &Path,
		fp: &PackageFingerprint,
		manifest: Option<&Manifest>,
		log: &mut DiagnosticLog,
	) -> bool {
		let lua = Lua::new();
		let _ = lua.sandbox(true);
		let mut all_ok = true;
		for rel in fp.files.keys() {
			let is_luau = rel.ends_with(".luau") || rel.ends_with(".lua");
			if !is_luau {
				continue;
			}
			let full = dir.join(rel);
			let facet = facet_for_luau(rel, manifest);
			match fs::read(&full) {
				Ok(bytes) => {
					let chunk_name = format!("@{rel}");
					if let Err(err) = lua.load(bytes).set_name(&chunk_name).into_function() {
						all_ok = false;
						log.record(diagnostic_from_error(
							id,
							revision,
							facet,
							Phase::Check,
							err.to_string(),
							Some(dir),
							Some(rel),
						));
					}
				},
				Err(err) => {
					all_ok = false;
					log.record(PluginDiagnostic {
						plugin: id.to_owned(),
						revision: revision.to_owned(),
						facet,
						phase: Phase::Check,
						file: Some(rel.clone()),
						line: None,
						message: err.to_string(),
						count: 1,
					});
				},
			}
		}
		all_ok
	}

	/// Creates a temporary dry-run VM with side-effecting APIs replaced by safe stubs.
	fn dry_run_vm(package: &Package, context: Context) -> Result<(Vm, ScratchDir), String> {
		let scratch = ScratchDir::new(&format!("tern-check-{}-{}", package.id(), context.name()))?;
		let vm = Vm::new(Setup {
			context,
			owner: Owner::from(package),
			profile: Profile::Plugin,
			data: scratch.path.clone(),
			wake: stencil_thread::Wake::Noop,
			clock: Clock::manual(),
		})?;
		install_side_effect_free_stubs(vm.lua(), &vm.api()).map_err(|e| e.to_string())?;
		Ok((vm, scratch))
	}

	fn install_side_effect_free_stubs(lua: &Lua, tern: &Table) -> mlua::Result<()> {
		// Stub timers and sleep so nothing schedules work.
		tern.set(
			"timer",
			lua.create_function(|lua, _: MultiValue| {
				let handle = lua.create_table()?;
				handle.set("cancel", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
				Ok(handle)
			})?,
		)?;
		let dummy_awaitable = |lua: &Lua, kind: &'static str| -> mlua::Result<Table> {
			let t = lua.create_table()?;
			t.set("kind", kind)?;
			t.set("id", 0)?;
			t.set("next", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
			Ok(t)
		};
		tern.set(
			"sleep",
			lua.create_function(move |lua, _: MultiValue| dummy_awaitable(lua, "sleep"))?,
		)?;
		// Stub process.run / process.spawn without launching any OS process.
		let process = lua.create_table()?;
		process.set(
			"run",
			lua.create_function(move |lua, _: MultiValue| dummy_awaitable(lua, "process"))?,
		)?;
		process.set(
			"spawn",
			lua.create_function(|lua, _: MultiValue| {
				let child = lua.create_table()?;
				child.set("pid", 0)?;
				child.set("write", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
				child.set("close_stdin", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
				child.set("kill", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
				Ok(child)
			})?,
		)?;
		tern.set("process", process)?;
		// Stub network fetch.
		tern.set(
			"fetch",
			lua.create_function(move |lua, _: MultiValue| dummy_awaitable(lua, "fetch"))?,
		)?;
		// Keep fs reads working, stub fs mutations so check never writes disk.
		if let Ok(fs_tbl) = tern.get::<Table>("fs") {
			fs_tbl.set("write", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
			fs_tbl.set("mkdir", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
			fs_tbl.set("remove", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
		}
		// Stub kv.set so check never writes kv.json.
		if let Ok(kv_tbl) = tern.get::<Table>("kv") {
			kv_tbl.set("set", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
		}
		Ok(())
	}

	fn validate_host_registrations(
		package: &Package,
		host_entry: &str,
		revision: &str,
		log: &mut DiagnosticLog,
	) {
		let (vm, _scratch) = match dry_run_vm(package, Context::Host) {
			Ok(v) => v,
			Err(err) => {
				log.record(diagnostic_from_error(
					package.id(),
					revision,
					Facet::Host,
					Phase::Check,
					err,
					Some(&package.dir),
					Some(host_entry),
				));
				return;
			},
		};
		let direct = !package.ui.is_empty();
		let declared_blocks: Vec<String> =
			package.manifest.blocks.iter().map(|b| b.id.clone()).collect();
		let declared_lenses: Vec<String> =
			package.manifest.lenses.iter().map(|l| l.id.clone()).collect();
		let defined_blocks = std::rc::Rc::new(std::cell::RefCell::new(BTreeSet::<String>::new()));
		let defined_lenses = std::rc::Rc::new(std::cell::RefCell::new(BTreeSet::<String>::new()));

		let install_res = (|| -> mlua::Result<()> {
			let lua = vm.lua();
			let tern = vm.api();

			let block = lua.create_table()?;
			let decl = declared_blocks.clone();
			let def_blocks = std::rc::Rc::clone(&defined_blocks);
			block.set(
				"define",
				lua.create_function(move |_, (id, def): (String, Table)| {
					if !decl.contains(&id) {
						return Err(mlua::Error::runtime(tr!(
							"host_api.undeclared_block",
							id = format!("{id:?}")
						)));
					}
					for req in ["init", if direct { "model" } else { "view" }] {
						if !matches!(def.get::<Value>(req)?, Value::Function(_)) {
							return Err(mlua::Error::runtime(tr!(
								"host_api.require_function",
								api = "tern.block.define",
								id = id.as_str(),
								name = req
							)));
						}
					}
					def_blocks.borrow_mut().insert(id);
					Ok(())
				})?,
			)?;
			tern.set("block", block)?;

			let lens = lua.create_table()?;
			let decl = declared_lenses.clone();
			let def_lenses = std::rc::Rc::clone(&defined_lenses);
			lens.set(
				"define",
				lua.create_function(move |_, (id, def): (String, Table)| {
					if !decl.contains(&id) {
						return Err(mlua::Error::runtime(tr!(
							"host_api.undeclared_lens",
							id = format!("{id:?}")
						)));
					}
					for req in ["open", "line", "finish", "view"] {
						if !matches!(def.get::<Value>(req)?, Value::Function(_)) {
							return Err(mlua::Error::runtime(tr!(
								"host_api.require_function",
								api = "tern.lens.define",
								id = id.as_str(),
								name = req
							)));
						}
					}
					def_lenses.borrow_mut().insert(id);
					Ok(())
				})?,
			)?;
			tern.set("lens", lens)?;

			tern.set(
				"on",
				lua.create_function(|_, (name, _f): (String, Function)| {
					if !HOST_HOOKS.contains(&name.as_str()) {
						return Err(mlua::Error::runtime(tr!(
							"host_api.unknown_event",
							name = format!("{name:?}"),
							hooks = HOST_HOOKS.join(", ")
						)));
					}
					Ok(())
				})?,
			)?;

			let pane = lua.create_table()?;
			pane.set("write", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
			pane.set("list", lua.create_function(|lua, ()| lua.create_table())?)?;
			tern.set("pane", pane)?;

			let chrome = lua.create_table()?;
			chrome.set(
				"widget",
				lua.create_function(|_, (id, spec): (String, Option<Table>)| {
					widget::check_id(&id)?;
					if let Some(spec) = spec {
						let _ = widget::spec(&id, &spec)?;
					}
					Ok(())
				})?,
			)?;
			chrome.set("refresh", lua.create_function(|_, ()| Ok(()))?)?;
			tern.set("chrome", chrome)?;
			Ok(())
		})();

		if let Err(err) = install_res {
			log.record(diagnostic_from_error(
				package.id(),
				revision,
				Facet::Host,
				Phase::Check,
				err.to_string(),
				Some(&package.dir),
				Some(host_entry),
			));
			return;
		}

		let path = package.path(host_entry);
		let source = match fs::read(&path) {
			Ok(s) => s,
			Err(err) => {
				log.record(PluginDiagnostic {
					plugin: package.id().to_owned(),
					revision: revision.to_owned(),
					facet: Facet::Host,
					phase: Phase::Check,
					file: Some(host_entry.replace('\\', "/")),
					line: None,
					message: err.to_string(),
					count: 1,
				});
				return;
			},
		};
		let chunk_name = format!("@{}", path.display());
		if let Err(failure) =
			vm.call("check", CHECK_BUDGET, |lua| lua.load(source).set_name(&chunk_name).exec())
		{
			log.record(diagnostic_from_error(
				package.id(),
				revision,
				Facet::Host,
				Phase::Check,
				failure.message,
				Some(&package.dir),
				Some(host_entry),
			));
			return;
		}
		for id in &declared_blocks {
			if !defined_blocks.borrow().contains(id) {
				log.record(PluginDiagnostic {
					plugin: package.id().to_owned(),
					revision: revision.to_owned(),
					facet: Facet::Host,
					phase: Phase::Check,
					file: Some(host_entry.replace('\\', "/")),
					line: None,
					message: tr!("host.missing_block", id = id.as_str()),
					count: 1,
				});
			}
		}
		for id in &declared_lenses {
			if !defined_lenses.borrow().contains(id) {
				log.record(PluginDiagnostic {
					plugin: package.id().to_owned(),
					revision: revision.to_owned(),
					facet: Facet::Host,
					phase: Phase::Check,
					file: Some(host_entry.replace('\\', "/")),
					line: None,
					message: tr!("host.missing_lens", id = id.as_str()),
					count: 1,
				});
			}
		}
	}

	fn valid_window_name(name: &str) -> bool {
		!name.is_empty()
			&& name.len() <= 64
			&& name
				.bytes()
				.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
	}

	fn validate_window_registrations(
		package: &Package,
		window_entry: &str,
		revision: &str,
		log: &mut DiagnosticLog,
	) {
		let (vm, _scratch) = match dry_run_vm(package, Context::Window) {
			Ok(v) => v,
			Err(err) => {
				log.record(diagnostic_from_error(
					package.id(),
					revision,
					Facet::Window,
					Phase::Check,
					err,
					Some(&package.dir),
					Some(window_entry),
				));
				return;
			},
		};
		let css_errors = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(String, String)>::new()));
		let ui_names: Vec<String> = package.ui.iter().map(|b| b.name.clone()).collect();

		let install_res = (|| -> mlua::Result<()> {
			let lua = vm.lua();
			let tern = vm.api();

			tern.set(
				"command",
				lua.create_function(|_, def: Table| {
					let id: String = def.get("id")?;
					if !valid_window_name(&id) || id == "bind" {
						return Err(mlua::Error::runtime(format!("tern.command: bad id {id:?}")));
					}
					let _: String = def.get("title")?;
					let _: Function = def.get("run")?;
					Ok(())
				})?,
			)?;
			tern.set(
				"bind",
				lua.create_function(|_, (_chord, action): (String, Value)| match action {
					Value::String(_) | Value::Function(_) => Ok(()),
					other => Err(mlua::Error::runtime(format!(
						"tern.bind: action must be a string or function, not {}",
						other.type_name()
					))),
				})?,
			)?;
			tern.set(
				"override",
				lua.create_function(|_, (_cmd, _fn): (String, Function)| Ok(()))?,
			)?;
			let route = lua.create_table()?;
			route.set("open", lua.create_function(|_, _fn: Function| Ok(()))?)?;
			route.set("link", lua.create_function(|_, _fn: Function| Ok(()))?)?;
			tern.set("route", route)?;

			let chrome = lua.create_table()?;
			chrome.set("tab_title", lua.create_function(|_, _fn: Option<Function>| Ok(()))?)?;
			chrome.set("window_title", lua.create_function(|_, _fn: Option<Function>| Ok(()))?)?;
			chrome.set("status", lua.create_function(|_, _fn: Option<Function>| Ok(()))?)?;
			chrome.set(
				"widget",
				lua.create_function(|_, (id, spec): (String, Option<Table>)| {
					widget::check_id(&id)?;
					if let Some(spec) = spec {
						let _ = widget::spec(&id, &spec)?;
					}
					Ok(())
				})?,
			)?;
			chrome.set(
				"program_icon",
				lua.create_function(|_, (_prog, icon): (String, Option<String>)| {
					if let Some(icon) = icon
						&& tern_surface::icons::named(&icon).is_none()
					{
						return Err(mlua::Error::runtime(format!(
							"tern.chrome.program_icon: unknown icon {icon:?}"
						)));
					}
					Ok(())
				})?,
			)?;
			chrome.set("refresh", lua.create_function(|_, ()| Ok(()))?)?;
			tern.set("chrome", chrome)?;

			let files = lua.create_table()?;
			files.set(
				"button",
				lua.create_function(|_, def: Table| {
					let id: String = def.get("id")?;
					if !valid_window_name(&id) {
						return Err(mlua::Error::runtime(format!("tern.files.button: bad id {id:?}")));
					}
					let _: String = def.get("title")?;
					let _: Function = def.get("run")?;
					Ok(())
				})?,
			)?;
			tern.set("files", files)?;

			let css_errs = std::rc::Rc::clone(&css_errors);
			tern.set(
				"css",
				lua.create_function(move |_, (name, source): (String, String)| {
					let (_, errors) = stencil_ui::css::parse_stylesheet_deferred(&source, &name);
					for err in errors {
						css_errs.borrow_mut().push((name.clone(), err.to_string()));
					}
					Ok(())
				})?,
			)?;

			tern.set(
				"on",
				lua.create_function(|_, (name, _f): (String, Function)| {
					if !WINDOW_EVENTS.contains(&name.as_str()) {
						return Err(mlua::Error::runtime(format!(
							"tern.on: unknown window event {name:?}"
						)));
					}
					Ok(())
				})?,
			)?;

			// Window mounts on tern.ui.
			if let Ok(ui_tbl) = tern.get::<Table>("ui") {
				let names = ui_names.clone();
				ui_tbl.set(
					"mount",
					lua.create_function(move |_, (id, spec): (String, Table)| {
						if !valid_window_name(&id) {
							return Err(mlua::Error::runtime(format!("tern.ui.mount: bad id {id:?}")));
						}
						let entry = spec
							.get::<Option<String>>("ui")?
							.unwrap_or_else(|| crate::catalog::MAIN_UI.to_owned());
						if !names.iter().any(|n| n == &entry) {
							return Err(mlua::Error::runtime(format!(
								"tern.ui.mount: package has no UI entry {entry:?}"
							)));
						}
						Ok(())
					})?,
				)?;
				ui_tbl.set("update", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
				ui_tbl.set("unmount", lua.create_function(|_, _id: String| Ok(false))?)?;
			}

			// Stubs for window-only tern.carly and tern.secrets.
			let carly = lua.create_table()?;
			carly.set(
				"export",
				lua.create_function(|_, (_name, _spec, _fn): (String, Table, Function)| Ok(()))?,
			)?;
			carly.set("context", lua.create_function(|_, _fn: Function| Ok(()))?)?;
			carly.set("schedule", lua.create_function(|_, _spec: Table| Ok(0))?)?;
			carly.set("tasks", lua.create_function(|lua, ()| lua.create_table())?)?;
			carly.set("cancel", lua.create_function(|_, _id: u64| Ok(false))?)?;
			carly.set("on_canvas", lua.create_function(|_, _fn: Function| Ok(()))?)?;
			tern.set("carly", carly)?;

			let secrets = lua.create_table()?;
			let dummy_awaitable = |lua: &Lua| -> mlua::Result<Table> {
				let t = lua.create_table()?;
				t.set("kind", "secrets")?;
				t.set("id", 0)?;
				t.set("next", lua.create_function(|_, _: MultiValue| Ok(()))?)?;
				Ok(t)
			};
			secrets.set("get", lua.create_function(move |lua, _name: String| dummy_awaitable(lua))?)?;
			secrets.set("set", lua.create_function(move |lua, _: MultiValue| dummy_awaitable(lua))?)?;
			tern.set("secrets", secrets)?;
			Ok(())
		})();

		if let Err(err) = install_res {
			log.record(diagnostic_from_error(
				package.id(),
				revision,
				Facet::Window,
				Phase::Check,
				err.to_string(),
				Some(&package.dir),
				Some(window_entry),
			));
			return;
		}

		let path = package.path(window_entry);
		let source = match fs::read(&path) {
			Ok(s) => s,
			Err(err) => {
				log.record(PluginDiagnostic {
					plugin: package.id().to_owned(),
					revision: revision.to_owned(),
					facet: Facet::Window,
					phase: Phase::Check,
					file: Some(window_entry.replace('\\', "/")),
					line: None,
					message: err.to_string(),
					count: 1,
				});
				return;
			},
		};
		let chunk_name = format!("@{}", path.display());
		if let Err(failure) =
			vm.call("check", CHECK_BUDGET, |lua| lua.load(source).set_name(&chunk_name).exec())
		{
			log.record(diagnostic_from_error(
				package.id(),
				revision,
				Facet::Window,
				Phase::Check,
				failure.message,
				Some(&package.dir),
				Some(window_entry),
			));
		}
		for (sheet, err) in css_errors.borrow().iter() {
			log.record(diagnostic_from_error(
				package.id(),
				revision,
				Facet::Style,
				Phase::Check,
				format!("tern.css({sheet:?}): {err}"),
				Some(&package.dir),
				Some(window_entry),
			));
		}
	}

	fn validate_ui_bundle(
		id: &str,
		revision: &str,
		dir: &Path,
		manifest: &Manifest,
		bundle: &crate::catalog::UiBundle,
		log: &mut DiagnosticLog,
	) {
		let entry_file = manifest
			.ui
			.get(&bundle.name)
			.map(|u| u.entry.as_str());
		if let Err(err) = crate::replica::Script::new(bundle) {
			log.record(diagnostic_from_error(
				id,
				revision,
				Facet::Ui,
				Phase::Check,
				err,
				Some(dir),
				entry_file,
			));
		}
	}

	struct ScratchDir {
		path: PathBuf,
	}

	impl ScratchDir {
		fn new(prefix: &str) -> Result<Self, String> {
			let stamp = std::time::SystemTime::now()
				.duration_since(std::time::UNIX_EPOCH)
				.map_or_default(|d| d.as_nanos());
			let path = std::env::temp_dir().join(format!("{prefix}-{}-{stamp}", std::process::id()));
			fs::create_dir_all(&path).map_err(|e| e.to_string())?;
			Ok(Self { path })
		}
	}

	impl Drop for ScratchDir {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.path);
		}
	}
}

#[cfg(native)]
pub use native::{
	check_plugin, check_plugin_dir, discover_plugin_dir, discover_plugin_dirs, fingerprint_dir,
	materialize_snapshot, prune_snapshots,
};

#[cfg(all(test, native))]
mod tests {
	use super::*;

	fn write_plugin(dir: &Path, id: &str, host: &str, css: Option<&str>) {
		fs::create_dir_all(dir).unwrap();
		let styles = css.map_or(String::new(), |c| {
			fs::write(dir.join("style.css"), c).unwrap();
			String::from("styles = [\"style.css\"]\n")
		});
		fs::write(
			dir.join("plugin.toml"),
			format!(
				"schema = 1\nid = \"{id}\"\nname = \"{id}\"\nversion = \"0.1.0\"\nhost = \"host.luau\"\n{styles}"
			),
		)
		.unwrap();
		fs::write(dir.join("host.luau"), host).unwrap();
	}

	#[test]
	fn fingerprint_uses_content_sha256_not_mtime() {
		let tmp = tempfile::tempdir().unwrap();
		let pdir = tmp.path().join("demo");
		write_plugin(&pdir, "demo", "local x = 1\n", Some(".a { color: red; }\n"));
		let first = fingerprint_dir(&pdir).unwrap();
		assert_eq!(first.revision.len(), 64);
		assert!(first.files.contains_key("plugin.toml"));
		assert!(first.files.contains_key("host.luau"));
		assert!(first.files.contains_key("style.css"));

		// Re-writing identical content changes mtime, not SHA-256 fingerprint.
		fs::write(pdir.join("host.luau"), "local x = 1\n").unwrap();
		let touched = fingerprint_dir(&pdir).unwrap();
		assert_eq!(first, touched);
		assert!(first.diff(&touched).is_empty());

		// Modifying content changes revision and reports exact changed file.
		fs::write(pdir.join("host.luau"), "local x = 2\n").unwrap();
		let edited = fingerprint_dir(&pdir).unwrap();
		assert_ne!(first.revision, edited.revision);
		assert_eq!(first.diff(&edited), vec!["host.luau"]);
	}

	#[test]
	fn check_catches_syntax_and_registration_errors_side_effect_free() {
		let tmp = tempfile::tempdir().unwrap();
		let pdir = tmp.path().join("bad");
		write_plugin(&pdir, "bad", "local x = (\n", None);
		let report = check_plugin(tmp.path(), "bad", None);
		assert!(!report.ok);
		assert!(report.revision.is_some());
		assert_eq!(report.diagnostics.len(), 1);
		assert_eq!(report.diagnostics[0].facet, Facet::Host);
		assert_eq!(report.diagnostics[0].phase, Phase::Check);
		assert_eq!(report.diagnostics[0].file.as_deref(), Some("host.luau"));
		assert!(report.diagnostics[0].line.is_some());

		// Undeclared block registration is caught without side effects.
		write_plugin(
			&pdir,
			"bad",
			"local tern = require('tern')\ntern.fs.write('should-not-exist.txt', 'x')\ntern.block.define('ghost', { init = function() end, view = function() end })\n",
			None,
		);
		let report = check_plugin(tmp.path(), "bad", None);
		assert!(!report.ok);
		assert!(!pdir.join("should-not-exist.txt").exists(), "check must be side-effect-free");
		assert!(report.diagnostics.iter().any(|d| d.facet == Facet::Host));
	}

	#[test]
	fn diagnostic_log_deduplicates_and_filters() {
		let mut log = DiagnosticLog::default();
		let d = PluginDiagnostic {
			plugin: "p".into(),
			revision: "aaa111".into(),
			facet: Facet::Host,
			phase: Phase::Runtime,
			file: Some("host.luau".into()),
			line: Some(7),
			message: "boom".into(),
			count: 1,
		};
		log.record(d.clone());
		log.record(d);
		let all = log.query(Some("p"), Some("aaa111"));
		assert_eq!(all.len(), 1);
		assert_eq!(all[0].count, 2);
		assert!(log.query(Some("p"), Some("bbb222")).is_empty());
	}
}
