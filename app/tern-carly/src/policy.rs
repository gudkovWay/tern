//! Fail-closed work-vs-personal repository classification, control-plane path
//! guards, and exact unrounded `QuotaSaver` evaluation.
//!
//! Carly never maintains a separate manual allowlist of personal repositories:
//! she inherits `~/.config/agents/work-repos.yaml` and the `~/dev/work/*`
//! backstop. Any I/O error, YAML syntax error, malformed entry, unresolvable
//! path, or git probe failure fails closed into [`ScopeTier::Tier0WorkReadOnly`].

use std::{
	collections::BTreeMap,
	fs,
	path::{Component, Path, PathBuf},
	process::Command,
};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default local HTTP endpoint returning raw unrounded quota protection data.
pub const DEFAULT_QUOTA_DASHBOARD_URL: &str = "http://127.0.0.1:9897/dashboard/data";

/// Autonomy tier assigned to a repository or filesystem path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeTier {
	/// Work repository, `~/dev/work/*`, or unknown/unresolvable target.
	/// Strictly read-only observation and proposals; no autonomous mutations.
	Tier0WorkReadOnly,
	/// Personal repository strictly outside work-repos registry and work prefix.
	/// Eligible for typed personal autopilot verbs (still subject to provenance,
	/// cleanliness, collision, and control-plane guards).
	Tier1PersonalAuto,
}

impl ScopeTier {
	/// Whether autonomous mutations are strictly forbidden for this scope.
	pub const fn is_work_read_only(self) -> bool {
		matches!(self, Self::Tier0WorkReadOnly)
	}

	/// Whether typed personal autopilot verbs are permitted in principle.
	pub const fn allows_personal_autopilot(self) -> bool {
		matches!(self, Self::Tier1PersonalAuto)
	}
}

/// Why [`WorkRepoClassifier::classify_repo`] assigned a [`ScopeTier`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassificationReason {
	/// Failed closed because `work-repos.yaml` could not be read or parsed.
	RegistryError(String),
	/// Failed closed because the target path could not be canonicalized.
	UnresolvablePath(String),
	/// Matched the `~/dev/work/*` directory prefix backstop.
	WorkPrefixBackstop,
	/// Matched `repos[].path` in `work-repos.yaml`.
	WorkRepoPathMatch {
		/// Matched registry repository id.
		repo_id: String,
	},
	/// Matched `git rev-parse --git-common-dir` of a work repository (catches
	/// linked worktrees located outside `~/dev/work/*`).
	WorkGitCommonDirMatch {
		/// Matched registry repository id.
		repo_id: String,
	},
	/// Matched a normalized remote URL in `work-repos.yaml`.
	WorkRemoteMatch {
		/// Matched registry repository id.
		repo_id: String,
		/// Normalized remote identifier that matched.
		remote:  String,
	},
	/// Failed closed because `git` could not be executed to verify repo metadata.
	GitProbeError(String),
	/// Strictly outside all work repositories, work remotes, and work prefix.
	PersonalOutsideWork,
}

/// Result of classifying a path against `work-repos.yaml` and git metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classification {
	/// Effective scope tier.
	pub tier:            ScopeTier,
	/// Auditable reason for this classification.
	pub reason:          ClassificationReason,
	/// Canonicalized target path when resolvable.
	pub canonical_path:  Option<PathBuf>,
	/// Canonicalized `git-common-dir` when inside a git repository.
	pub git_common_dir:  Option<PathBuf>,
	/// Matched work repository id from `work-repos.yaml`, if any.
	pub matched_repo_id: Option<String>,
}

/// One parsed entry from `~/.config/agents/work-repos.yaml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkRepoEntry {
	/// Stable repository id (`repos[].id`).
	pub id:                    String,
	/// Configured repository path (`repos[].path`, with `~` expanded).
	pub path:                  PathBuf,
	/// Canonicalized repository path when it currently exists on disk.
	pub canonical_path:        Option<PathBuf>,
	/// Canonicalized `git-common-dir` for the repository when accessible.
	pub git_common_dir:        Option<PathBuf>,
	/// Raw configured remote URL (`repos[].remote`), if any.
	pub remote:                Option<String>,
	/// Normalized remote identifier (`host/org/repo`), if any.
	pub normalized_remote:     Option<String>,
	/// Configured default branch, if any.
	pub default_branch:        Option<String>,
	/// Whether primary root checkout mutations are protected.
	pub protect_root_checkout: bool,
}

/// Fail-closed classifier backed by `work-repos.yaml` and the `~/dev/work`
/// backstop.
#[derive(Clone, Debug)]
pub struct WorkRepoClassifier {
	repos:             Vec<WorkRepoEntry>,
	work_prefix:       Option<PathBuf>,
	work_prefix_canon: Option<PathBuf>,
	registry_error:    Option<String>,
}

impl WorkRepoClassifier {
	/// Loads the default owner registry at `~/.config/agents/work-repos.yaml`
	/// with the `~/dev/work` prefix backstop. Fails closed if `$HOME` is unset
	/// or the registry cannot be parsed.
	pub fn from_default_path() -> Self {
		let Some(home) = stencil_sys::user::home() else {
			return Self::failed("home directory unavailable for work-repos.yaml".into(), None);
		};
		let registry = home.join(".config/agents/work-repos.yaml");
		let work_prefix = home.join("dev/work");
		Self::from_path_with_work_prefix(&registry, work_prefix)
	}

	/// Loads a registry from `registry_path`, using `$HOME/dev/work` as the
	/// work-prefix backstop.
	pub fn from_path(registry_path: &Path) -> Self {
		let work_prefix = stencil_sys::user::home().map(|home| home.join("dev/work"));
		Self::from_path_with_optional_prefix(registry_path, work_prefix)
	}

	/// Loads a registry from `registry_path` with an explicit work-prefix
	/// backstop (primarily for deterministic isolated tests).
	pub fn from_path_with_work_prefix(registry_path: &Path, work_prefix: PathBuf) -> Self {
		Self::from_path_with_optional_prefix(registry_path, Some(work_prefix))
	}

	fn from_path_with_optional_prefix(registry_path: &Path, work_prefix: Option<PathBuf>) -> Self {
		match fs::read_to_string(registry_path) {
			Ok(raw) => Self::from_yaml_str_inner(&raw, work_prefix),
			Err(error) => Self::failed(
				format!("cannot read work-repos registry {}: {error}", registry_path.display()),
				work_prefix,
			),
		}
	}

	/// Parses YAML content directly with an explicit work-prefix backstop.
	pub fn from_yaml_str(yaml: &str, work_prefix: PathBuf) -> Self {
		Self::from_yaml_str_inner(yaml, Some(work_prefix))
	}

	fn from_yaml_str_inner(yaml: &str, work_prefix: Option<PathBuf>) -> Self {
		let parsed_entries = match parse_work_repos_yaml(yaml) {
			Ok(entries) => entries,
			Err(error) => return Self::failed(error, work_prefix),
		};
		let mut repos = Vec::with_capacity(parsed_entries.len());
		for (idx, entry_map) in parsed_entries.iter().enumerate() {
			let Some(id) = entry_map.get("id").map(String::as_str).filter(|s| !s.trim().is_empty())
			else {
				return Self::failed(
					format!("work-repos.yaml repos[{idx}] missing non-empty `id`"),
					work_prefix,
				);
			};
			let Some(raw_path) =
				entry_map.get("path").map(String::as_str).filter(|s| !s.trim().is_empty())
			else {
				return Self::failed(
					format!("work-repos.yaml repos[{idx}] (`{id}`) missing non-empty `path`"),
					work_prefix,
				);
			};
			let expanded = expand_tilde(raw_path);
			let canonical_path = fs::canonicalize(&expanded).ok();
			let git_common_dir = canonical_path
				.as_deref()
				.and_then(|p| probe_git_common_dir(p).ok().flatten());
			let remote = entry_map
				.get("remote")
				.map(|s| s.trim())
				.filter(|s| !s.is_empty())
				.map(str::to_owned);
			let normalized_remote = match &remote {
				Some(url) => match normalize_git_remote(url) {
					Some(norm) => Some(norm),
					None => {
						return Self::failed(
							format!("work-repos.yaml repos[{idx}] (`{id}`) has invalid remote `{url}`"),
							work_prefix,
						);
					},
				},
				None => None,
			};
			let default_branch = entry_map.get("default_branch").cloned();
			let protect_root_checkout = match entry_map.get("protect_root_checkout").map(String::as_str) {
				Some("true") | None => true,
				Some("false") => false,
				Some(other) => {
					return Self::failed(
						format!(
							"work-repos.yaml repos[{idx}] (`{id}`) invalid protect_root_checkout `{other}`"
						),
						work_prefix,
					);
				},
			};
			repos.push(WorkRepoEntry {
				id: id.to_owned(),
				path: expanded,
				canonical_path,
				git_common_dir,
				remote,
				normalized_remote,
				default_branch,
				protect_root_checkout,
			});
		}
		let work_prefix_canon = work_prefix.as_deref().and_then(|p| fs::canonicalize(p).ok());
		Self { repos, work_prefix, work_prefix_canon, registry_error: None }
	}

	fn failed(error: String, work_prefix: Option<PathBuf>) -> Self {
		let work_prefix_canon = work_prefix.as_deref().and_then(|p| fs::canonicalize(p).ok());
		Self {
			repos: Vec::new(),
			work_prefix,
			work_prefix_canon,
			registry_error: Some(error),
		}
	}

	/// Error encountered while loading or parsing `work-repos.yaml`, if any.
	/// When `Some`, every classification fails closed into
	/// [`ScopeTier::Tier0WorkReadOnly`].
	pub fn registry_error(&self) -> Option<&str> {
		self.registry_error.as_deref()
	}

	/// Parsed work repository entries.
	pub fn repos(&self) -> &[WorkRepoEntry] {
		&self.repos
	}

	/// Classifies `path` strictly fail-closed using canonicalized paths,
	/// `git rev-parse --git-common-dir`, normalized `git remote -v` URLs,
	/// `work-repos.yaml`, and the `~/dev/work/*` prefix backstop.
	pub fn classify_repo(&self, path: &Path) -> Classification {
		if let Some(error) = &self.registry_error {
			return Classification {
				tier:            ScopeTier::Tier0WorkReadOnly,
				reason:          ClassificationReason::RegistryError(error.clone()),
				canonical_path:  None,
				git_common_dir:  None,
				matched_repo_id: None,
			};
		}

		let canonical = match fs::canonicalize(path) {
			Ok(p) => p,
			Err(error) => {
				return Classification {
					tier:            ScopeTier::Tier0WorkReadOnly,
					reason:          ClassificationReason::UnresolvablePath(format!(
						"{}: {error}",
						path.display()
					)),
					canonical_path:  None,
					git_common_dir:  None,
					matched_repo_id: None,
				};
			},
		};

		let probe_dir = if canonical.is_file() {
			canonical.parent().unwrap_or(&canonical)
		} else {
			canonical.as_path()
		};

		// 1. Check direct path against work-repos.yaml entries first so we surface
		// the exact `repo_id` when available, then the `~/dev/work/*` backstop.
		if let Some(repo) = self.match_path(&canonical) {
			return Classification {
				tier:            ScopeTier::Tier0WorkReadOnly,
				reason:          ClassificationReason::WorkRepoPathMatch {
					repo_id: repo.id.clone(),
				},
				canonical_path:  Some(canonical),
				git_common_dir:  repo.git_common_dir.clone(),
				matched_repo_id: Some(repo.id.clone()),
			};
		}

		if self.matches_work_prefix(&canonical) {
			return Classification {
				tier:            ScopeTier::Tier0WorkReadOnly,
				reason:          ClassificationReason::WorkPrefixBackstop,
				canonical_path:  Some(canonical),
				git_common_dir:  None,
				matched_repo_id: None,
			};
		}

		// 2. Probe git common dir (catches linked worktrees outside ~/dev/work).
		let git_common_dir = match probe_git_common_dir(probe_dir) {
			Ok(dir) => dir,
			Err(error) => {
				return Classification {
					tier:            ScopeTier::Tier0WorkReadOnly,
					reason:          ClassificationReason::GitProbeError(error),
					canonical_path:  Some(canonical),
					git_common_dir:  None,
					matched_repo_id: None,
				};
			},
		};

		if let Some(common_dir) = &git_common_dir {
			if let Some(repo) = self.match_git_common_dir(common_dir) {
				return Classification {
					tier:            ScopeTier::Tier0WorkReadOnly,
					reason:          ClassificationReason::WorkGitCommonDirMatch {
						repo_id: repo.id.clone(),
					},
					canonical_path:  Some(canonical),
					git_common_dir:  Some(common_dir.clone()),
					matched_repo_id: Some(repo.id.clone()),
				};
			}
			let common_parent = common_dir
				.file_name()
				.is_some_and(|n| n == ".git")
				.then(|| common_dir.parent())
				.flatten();
			if self.matches_work_prefix(common_dir)
				|| common_parent.is_some_and(|p| self.matches_work_prefix(p))
			{
				return Classification {
					tier:            ScopeTier::Tier0WorkReadOnly,
					reason:          ClassificationReason::WorkPrefixBackstop,
					canonical_path:  Some(canonical),
					git_common_dir:  Some(common_dir.clone()),
					matched_repo_id: None,
				};
			}
			if let Some(parent) = common_parent
				&& let Some(repo) = self.match_path(parent)
			{
				return Classification {
					tier:            ScopeTier::Tier0WorkReadOnly,
					reason:          ClassificationReason::WorkGitCommonDirMatch {
						repo_id: repo.id.clone(),
					},
					canonical_path:  Some(canonical),
					git_common_dir:  Some(common_dir.clone()),
					matched_repo_id: Some(repo.id.clone()),
				};
			}

			// 3. Probe git remotes (catches clones of work remotes anywhere on disk).
			let remotes = match probe_git_remotes(probe_dir) {
				Ok(r) => r,
				Err(error) => {
					return Classification {
						tier:            ScopeTier::Tier0WorkReadOnly,
						reason:          ClassificationReason::GitProbeError(error),
						canonical_path:  Some(canonical),
						git_common_dir:  Some(common_dir.clone()),
						matched_repo_id: None,
					};
				},
			};
			for remote in remotes {
				if let Some(repo) = self
					.repos
					.iter()
					.find(|entry| entry.normalized_remote.as_deref() == Some(remote.as_str()))
				{
					return Classification {
						tier:            ScopeTier::Tier0WorkReadOnly,
						reason:          ClassificationReason::WorkRemoteMatch {
							repo_id: repo.id.clone(),
							remote,
						},
						canonical_path:  Some(canonical),
						git_common_dir:  Some(common_dir.clone()),
						matched_repo_id: Some(repo.id.clone()),
					};
				}
			}
		}

		Classification {
			tier:            ScopeTier::Tier1PersonalAuto,
			reason:          ClassificationReason::PersonalOutsideWork,
			canonical_path:  Some(canonical),
			git_common_dir,
			matched_repo_id: None,
		}
	}

	fn match_path(&self, candidate: &Path) -> Option<&WorkRepoEntry> {
		self.repos.iter().find(|entry| {
			candidate.starts_with(&entry.path)
				|| entry
					.canonical_path
					.as_deref()
					.is_some_and(|canon| candidate.starts_with(canon))
		})
	}

	fn match_git_common_dir(&self, common_dir: &Path) -> Option<&WorkRepoEntry> {
		self.repos.iter().find(|entry| {
			entry
				.git_common_dir
				.as_deref()
				.is_some_and(|known| known == common_dir)
				|| common_dir.starts_with(&entry.path)
				|| entry
					.canonical_path
					.as_deref()
					.is_some_and(|canon| common_dir.starts_with(canon))
		})
	}

	fn matches_work_prefix(&self, candidate: &Path) -> bool {
		self
			.work_prefix
			.as_deref()
			.is_some_and(|prefix| candidate.starts_with(prefix))
			|| self
				.work_prefix_canon
				.as_deref()
				.is_some_and(|prefix| candidate.starts_with(prefix))
	}
}

/// Stable repository identity string derived from canonical `git-common-dir`
/// (preferred) or canonicalized filesystem path.
pub fn repo_identity(path: &Path) -> Option<String> {
	let canonical = fs::canonicalize(path).ok()?;
	let probe_dir = if canonical.is_file() {
		canonical.parent().unwrap_or(&canonical)
	} else {
		canonical.as_path()
	};
	if let Ok(Some(common)) = probe_git_common_dir(probe_dir) {
		return Some(common.to_string_lossy().into_owned());
	}
	Some(canonical.to_string_lossy().into_owned())
}

/// Normalizes a Git remote URL (HTTPS, HTTP, SSH, git://, or SCP-style
/// `git@host:org/repo.git`) into a canonical lowercase `host/path` form
/// without credentials, default ports, trailing slashes, or `.git` suffix.
pub fn normalize_git_remote(raw: &str) -> Option<String> {
	let trimmed = raw.trim();
	if trimmed.is_empty() {
		return None;
	}

	let (host_port, path) = if let Some(rest) = trimmed
		.strip_prefix("https://")
		.or_else(|| trimmed.strip_prefix("http://"))
		.or_else(|| trimmed.strip_prefix("ssh://"))
		.or_else(|| trimmed.strip_prefix("git://"))
	{
		let (authority, path) = rest.split_once('/')?;
		let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
		(host_port, path)
	} else if let Some((left, path)) = trimmed.split_once(':')
		&& !left.contains('/')
	{
		let host = left.rsplit_once('@').map_or(left, |(_, h)| h);
		(host, path)
	} else {
		return None;
	};

	let host = strip_default_port(host_port).trim().to_ascii_lowercase();
	if host.is_empty() || host.contains(char::is_whitespace) {
		return None;
	}
	let mut clean_path = path.trim().trim_matches('/').to_ascii_lowercase();
	if let Some(stripped) = clean_path.strip_suffix(".git") {
		clean_path = stripped.trim_end_matches('/').to_owned();
	}
	if clean_path.is_empty() || clean_path.contains(char::is_whitespace) {
		return None;
	}
	Some(format!("{host}/{clean_path}"))
}

fn strip_default_port(host_port: &str) -> &str {
	if let Some((host, port)) = host_port.rsplit_once(':')
		&& matches!(port, "22" | "80" | "443")
		&& !host.contains(':')
	{
		return host;
	}
	host_port
}

/// Strict, fail-closed parser for the canonical `~/.config/agents/work-repos.yaml`
/// schema (`version` + `repos:` list of key-value mappings). Any syntax error,
/// tab indentation, unclosed quote, stray flow bracket, or missing `repos`
/// key returns `Err` so the classifier fails closed into `Tier0WorkReadOnly`.
fn parse_work_repos_yaml(yaml: &str) -> Result<Vec<BTreeMap<String, String>>, String> {
	let mut saw_repos_key = false;
	let mut in_repos = false;
	let mut entries: Vec<BTreeMap<String, String>> = Vec::new();
	let mut current: Option<BTreeMap<String, String>> = None;

	for (line_idx, raw_line) in yaml.lines().enumerate() {
		let line_no = line_idx + 1;
		let line = strip_yaml_comment(raw_line)?;
		if line.trim().is_empty() {
			continue;
		}
		if line.starts_with('\t') {
			return Err(format!("work-repos.yaml:{line_no}: tab indentation is invalid YAML"));
		}
		let indent = line.len() - line.trim_start_matches(' ').len();
		let trimmed = line.trim();

		if indent == 0 {
			if let Some(item) = current.take() {
				entries.push(item);
			}
			in_repos = false;
			let Some((key, rest)) = trimmed.split_once(':') else {
				return Err(format!("work-repos.yaml:{line_no}: expected top-level `key: value`"));
			};
			let key = key.trim();
			let val = rest.trim();
			if key == "repos" {
				saw_repos_key = true;
				if val.is_empty() {
					in_repos = true;
				} else if val == "[]" {
					in_repos = false;
				} else {
					return Err(format!(
						"work-repos.yaml:{line_no}: unsupported inline `repos` value `{val}`"
					));
				}
			} else if val.is_empty() {
				// Top-level mapping/list other than `repos` is ignored only if valid scalar.
				let _ = key;
			} else {
				let _ = parse_yaml_scalar(val, line_no)?;
			}
			continue;
		}

		if !in_repos {
			continue;
		}

		if let Some(after_dash) = trimmed.strip_prefix('-') {
			if !after_dash.is_empty() && !after_dash.starts_with(' ') {
				return Err(format!("work-repos.yaml:{line_no}: invalid list item `{trimmed}`"));
			}
			if let Some(item) = current.take() {
				entries.push(item);
			}
			let mut map = BTreeMap::new();
			let rest = after_dash.trim();
			if !rest.is_empty() {
				let (k, v) = parse_yaml_kv(rest, line_no)?;
				map.insert(k, v);
			}
			current = Some(map);
		} else {
			let Some(map) = current.as_mut() else {
				return Err(format!(
					"work-repos.yaml:{line_no}: field outside of a `repos` list entry"
				));
			};
			let (k, v) = parse_yaml_kv(trimmed, line_no)?;
			map.insert(k, v);
		}
	}

	if let Some(item) = current.take() {
		entries.push(item);
	}
	if !saw_repos_key {
		return Err(String::from("work-repos.yaml missing required `repos` list"));
	}
	Ok(entries)
}

fn strip_yaml_comment(line: &str) -> Result<&str, String> {
	let mut in_single = false;
	let mut in_double = false;
	let mut prev_escape = false;
	for (idx, ch) in line.char_indices() {
		if in_double {
			if prev_escape {
				prev_escape = false;
			} else if ch == '\\' {
				prev_escape = true;
			} else if ch == '"' {
				in_double = false;
			}
		} else if in_single {
			if ch == '\'' {
				in_single = false;
			}
		} else {
			match ch {
				'"' => in_double = true,
				'\'' => in_single = true,
				'#' if idx == 0 || line[..idx].ends_with(char::is_whitespace) => {
					return Ok(&line[..idx]);
				},
				_ => {},
			}
		}
	}
	if in_single || in_double {
		return Err(String::from("unterminated quoted string in work-repos.yaml"));
	}
	Ok(line)
}

fn parse_yaml_kv(text: &str, line_no: usize) -> Result<(String, String), String> {
	let Some((key, rest)) = text.split_once(':') else {
		return Err(format!("work-repos.yaml:{line_no}: expected `key: value`, got `{text}`"));
	};
	let key = key.trim();
	if key.is_empty() || key.contains(char::is_whitespace) {
		return Err(format!("work-repos.yaml:{line_no}: invalid key `{key}`"));
	}
	let val = parse_yaml_scalar(rest.trim(), line_no)?;
	Ok((key.to_owned(), val))
}

fn parse_yaml_scalar(raw: &str, line_no: usize) -> Result<String, String> {
	if raw.is_empty() || raw == "null" || raw == "~" {
		return Ok(String::new());
	}
	if let Some(inner) = raw.strip_prefix('"') {
		let Some(body) = inner.strip_suffix('"') else {
			return Err(format!("work-repos.yaml:{line_no}: unclosed double-quoted scalar"));
		};
		return Ok(body.replace("\\\"", "\"").replace("\\\\", "\\"));
	}
	if let Some(inner) = raw.strip_prefix('\'') {
		let Some(body) = inner.strip_suffix('\'') else {
			return Err(format!("work-repos.yaml:{line_no}: unclosed single-quoted scalar"));
		};
		return Ok(body.replace("''", "'"));
	}
	if raw.starts_with('[') || raw.starts_with('{') {
		return Err(format!("work-repos.yaml:{line_no}: unexpected flow collection `{raw}`"));
	}
	Ok(raw.to_owned())
}

fn expand_tilde(raw: &str) -> PathBuf {
	if let Some(rest) = raw.strip_prefix("~/")
		&& let Some(home) = stencil_sys::user::home()
	{
		return home.join(rest);
	}
	if raw == "~"
		&& let Some(home) = stencil_sys::user::home()
	{
		return home;
	}
	PathBuf::from(raw)
}

fn probe_git_common_dir(dir: &Path) -> Result<Option<PathBuf>, String> {
	let output = Command::new("git")
		.arg("-C")
		.arg(dir)
		.args(["rev-parse", "--git-common-dir"])
		.output()
		.map_err(|e| format!("failed to run git rev-parse: {e}"))?;
	if !output.status.success() {
		let stderr = String::from_utf8_lossy(&output.stderr);
		if stderr.to_ascii_lowercase().contains("not a git repository") {
			return Ok(None);
		}
		return Err(format!("git rev-parse --git-common-dir failed: {}", stderr.trim()));
	}
	let raw = String::from_utf8_lossy(&output.stdout).trim().to_owned();
	if raw.is_empty() {
		return Ok(None);
	}
	let path = PathBuf::from(&raw);
	let joined = if path.is_absolute() { path } else { dir.join(path) };
	fs::canonicalize(&joined)
		.map(Some)
		.map_err(|e| format!("cannot canonicalize git-common-dir {}: {e}", joined.display()))
}

fn probe_git_remotes(dir: &Path) -> Result<Vec<String>, String> {
	let output = Command::new("git")
		.arg("-C")
		.arg(dir)
		.args(["remote", "-v"])
		.output()
		.map_err(|e| format!("failed to run git remote -v: {e}"))?;
	if !output.status.success() {
		let stderr = String::from_utf8_lossy(&output.stderr);
		return Err(format!("git remote -v failed: {}", stderr.trim()));
	}
	let stdout = String::from_utf8_lossy(&output.stdout);
	let mut remotes = Vec::new();
	for line in stdout.lines() {
		let mut parts = line.split_whitespace();
		let Some(_name) = parts.next() else {
			continue;
		};
		let Some(url) = parts.next() else {
			continue;
		};
		if let Some(norm) = normalize_git_remote(url)
			&& !remotes.contains(&norm)
		{
			remotes.push(norm);
		}
	}
	Ok(remotes)
}

/// Specific control-plane boundary triggered by a file path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlPlaneReason {
	/// Carly's own policy, supervisor, or configuration path.
	CarlyPolicyOrConfig,
	/// Personal `~/.gemini/` control-plane directory.
	GeminiConfig,
	/// Personal `~/.omp/` control-plane directory.
	OmpConfig,
	/// Personal `~/.config/worktrunk/` control-plane directory.
	WorktrunkConfig,
	/// Shared `~/.config/agents/` registry (including `work-repos.yaml`).
	AgentsRegistry,
	/// Private dotfiles repository or path (`dotfiles-private`).
	DotfilesPrivate,
	/// Secret storage path (`.secrets/`).
	SecretsPath,
	/// A symlink along the path resolves outside `repo_root`.
	SymlinkEscapesRepo,
	/// Path traversal escapes `repo_root`.
	PathEscapesRepo,
}

/// Returns `true` when `path` touches a protected control-plane location or
/// escapes `repo_root` via traversal or symlinks, forcing `ApprovalRequired`
/// even inside [`ScopeTier::Tier1PersonalAuto`].
pub fn is_control_plane_path(path: &Path, repo_root: Option<&Path>) -> bool {
	control_plane_hit(path, repo_root).is_some()
}

/// Inspects `path` (optionally anchored at `repo_root`) and returns the first
/// control-plane rule hit, if any.
pub fn control_plane_hit(path: &Path, repo_root: Option<&Path>) -> Option<ControlPlaneReason> {
	let canonical_repo = repo_root.and_then(|root| fs::canonicalize(root).ok());
	let joined = match repo_root {
		Some(root) if path.is_relative() => root.join(path),
		_ => path.to_path_buf(),
	};

	// Check lexical path traversal escape first when repo_root is provided.
	if let Some(root) = repo_root {
		let lexical_root = lexical_normalize(root);
		let lexical_target = lexical_normalize(&joined);
		if !lexical_target.starts_with(&lexical_root) {
			return Some(ControlPlaneReason::PathEscapesRepo);
		}
	}

	// Check both the lexical path and the symlink-resolved real path against
	// protected patterns and repo boundary escapes.
	if let Some(reason) = match_control_plane_patterns(&joined) {
		return Some(reason);
	}

	if let Some(resolved) = resolve_with_ancestors(&joined) {
		if let Some(canon_repo) = &canonical_repo
			&& !resolved.starts_with(canon_repo)
		{
			return Some(ControlPlaneReason::SymlinkEscapesRepo);
		}
		if let Some(reason) = match_control_plane_patterns(&resolved) {
			return Some(reason);
		}
	} else if let Some(canon_repo) = &canonical_repo {
		// Detect dangling symlinks inside the repo pointing outside `canon_repo`.
		if symlink_escapes_repo(&joined, canon_repo) {
			return Some(ControlPlaneReason::SymlinkEscapesRepo);
		}
	}

	None
}

fn match_control_plane_patterns(path: &Path) -> Option<ControlPlaneReason> {
	let normalized = path.to_string_lossy().replace('\\', "/");
	let lower = normalized.to_ascii_lowercase();
	let components: Vec<String> = path
		.components()
		.filter_map(|c| match c {
			Component::Normal(os) => Some(os.to_string_lossy().to_ascii_lowercase()),
			_ => None,
		})
		.collect();

	if components.iter().any(|c| c == ".secrets") {
		return Some(ControlPlaneReason::SecretsPath);
	}
	if components.iter().any(|c| c == "dotfiles-private") {
		return Some(ControlPlaneReason::DotfilesPrivate);
	}
	if components.iter().any(|c| c == ".gemini") {
		return Some(ControlPlaneReason::GeminiConfig);
	}
	if components.iter().any(|c| c == ".omp") {
		return Some(ControlPlaneReason::OmpConfig);
	}
	if contains_segment_pair(&components, ".config", "worktrunk") {
		return Some(ControlPlaneReason::WorktrunkConfig);
	}
	if contains_segment_pair(&components, ".config", "agents")
		|| components.iter().any(|c| c == "work-repos.yaml")
	{
		return Some(ControlPlaneReason::AgentsRegistry);
	}
	if contains_segment_pair(&components, ".config", "carly")
		|| lower.contains("tern-carly/src/policy.rs")
		|| lower.contains("carly/policy")
		|| lower.contains("carly-policy")
	{
		return Some(ControlPlaneReason::CarlyPolicyOrConfig);
	}

	None
}

fn contains_segment_pair(components: &[String], first: &str, second: &str) -> bool {
	components
		.windows(2)
		.any(|pair| pair[0] == first && pair[1] == second)
}

fn lexical_normalize(path: &Path) -> PathBuf {
	let mut out = PathBuf::new();
	for comp in path.components() {
		match comp {
			Component::CurDir => {},
			Component::ParentDir => {
				if !out.pop() {
					out.push(Component::ParentDir);
				}
			},
			other => out.push(other),
		}
	}
	out
}

/// Resolves symlinks for `path`, or for its deepest existing ancestor plus the
/// remaining non-existent tail components.
fn resolve_with_ancestors(path: &Path) -> Option<PathBuf> {
	if let Ok(canon) = fs::canonicalize(path) {
		return Some(canon);
	}
	let mut tail = Vec::new();
	let mut cursor = path;
	while let Some(name) = cursor.file_name() {
		// If `cursor` itself is a dangling symlink, read its target directly.
		if let Ok(meta) = fs::symlink_metadata(cursor)
			&& meta.file_type().is_symlink()
			&& let Ok(target) = fs::read_link(cursor)
		{
			let base = cursor.parent().unwrap_or_else(|| Path::new("/"));
			let resolved_target = if target.is_absolute() {
				target
			} else {
				base.join(target)
			};
			let mut rebuilt = lexical_normalize(&resolved_target);
			for segment in tail.into_iter().rev() {
				rebuilt.push(segment);
			}
			return Some(rebuilt);
		}
		tail.push(name.to_os_string());
		let Some(parent) = cursor.parent() else {
			break;
		};
		cursor = parent;
		if let Ok(canon_parent) = fs::canonicalize(cursor) {
			let mut rebuilt = canon_parent;
			for segment in tail.into_iter().rev() {
				rebuilt.push(segment);
			}
			return Some(rebuilt);
		}
	}
	None
}

fn symlink_escapes_repo(path: &Path, canon_repo: &Path) -> bool {
	let mut cursor = path;
	loop {
		if let Ok(meta) = fs::symlink_metadata(cursor)
			&& meta.file_type().is_symlink()
			&& let Ok(target) = fs::read_link(cursor)
		{
			let base = cursor.parent().unwrap_or(canon_repo);
			let resolved = lexical_normalize(&if target.is_absolute() {
				target
			} else {
				base.join(target)
			});
			if !resolved.starts_with(canon_repo) {
				return true;
			}
		}
		match cursor.parent() {
			Some(parent) if parent != cursor => cursor = parent,
			_ => return false,
		}
	}
}

/// Gate verdict combining [`ScopeTier`] and control-plane path protection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionGate {
	/// Action may proceed through a typed personal autopilot verb.
	Allowed,
	/// Action must stop and open an owner-confirmed Proposal.
	ApprovalRequired {
		/// Human-readable reason approval is required.
		reason: String,
	},
	/// Action is strictly prohibited by scope policy (Tier 0 work repo).
	Denied {
		/// Human-readable reason the action is denied.
		reason: String,
	},
}

/// Evaluates whether a repository mutation touching `touched_paths` may proceed
/// autonomously, requires owner approval, or is denied outright.
pub fn evaluate_mutation_gate(
	classification: &Classification,
	touched_paths: &[PathBuf],
	repo_root: Option<&Path>,
) -> ActionGate {
	if classification.tier.is_work_read_only() {
		return ActionGate::Denied {
			reason: format!("Tier 0 read-only scope: {:?}", classification.reason),
		};
	}
	for path in touched_paths {
		if let Some(hit) = control_plane_hit(path, repo_root) {
			return ActionGate::ApprovalRequired {
				reason: format!("control-plane path protected ({hit:?}): {}", path.display()),
			};
		}
	}
	ActionGate::Allowed
}

/// Evaluated background quota status for Carly's `QuotaSaver`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStatus {
	/// Quota snapshot is missing, unreadable, or stale (never treated as zero
	/// spend).
	Unknown,
	/// Weekly AGY budget is healthy, or weekly reset is less than 48h away.
	Normal,
	/// Weekly AGY remaining `< 0.20` (`> 80%` used) with `>= 48h` until reset.
	QuotaSaver,
}

/// Raw unrounded quota snapshot parsed from
/// `http://127.0.0.1:9897/dashboard/data` (`accounts[].quotaProtection.weekly`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaSnapshot {
	/// Unrounded AGY weekly remaining fraction (`0.0..=1.0`).
	pub agy_remaining_fraction: f64,
	/// Exact timestamp when the AGY weekly quota resets.
	pub agy_reset_at:           Timestamp,
	/// Optional unrounded Codex (`Cdx`) weekly remaining fraction (`0.0..=1.0`).
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cdx_remaining_fraction: Option<f64>,
	/// Timestamp when this snapshot was captured.
	pub captured_at:            Timestamp,
	/// Optional account label from the dashboard payload.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub account_label:          Option<String>,
}

/// Policy governing automatic transition into `QuotaSaver`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaPolicy {
	/// Engage `QuotaSaver` when `agy_remaining_fraction < agy_remaining_threshold`
	/// (default: `0.20`, meaning strictly `> 80%` used).
	pub agy_remaining_threshold:      f64,
	/// Engage `QuotaSaver` only when `reset_at - now >= min_reset_horizon`
	/// (default: `48h`).
	pub min_reset_horizon:            SignedDuration,
	/// Minimum Codex weekly remaining fraction required to allow Codex/Astra
	/// fallback for background L2 audits (default: `0.20`).
	pub min_codex_remaining_fraction: f64,
	/// Maximum age before a snapshot is treated as [`QuotaStatus::Unknown`]
	/// (default: 15 minutes).
	pub max_snapshot_age:             SignedDuration,
	/// Whether background L1 Helium triage is also paused when quota status is
	/// [`QuotaStatus::Unknown`] (default: `false`; heavy AGY workers are always
	/// paused when quota is unknown).
	#[serde(default)]
	pub require_known_quota_for_l1:   bool,
}

impl Default for QuotaPolicy {
	fn default() -> Self {
		Self {
			agy_remaining_threshold:      0.20,
			min_reset_horizon:            SignedDuration::from_hours(48),
			min_codex_remaining_fraction: 0.20,
			max_snapshot_age:             SignedDuration::from_mins(15),
			require_known_quota_for_l1:   false,
		}
	}
}

/// Evaluated quota protection state exposed to the supervisor, coordinator,
/// and Carly Hub UI.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaSaverState {
	/// Current quota status (`Unknown`, `Normal`, or `QuotaSaver`).
	pub status:                       QuotaStatus,
	/// Convenience flag: `true` iff `status == QuotaStatus::QuotaSaver`.
	pub active:                       bool,
	/// Whether background L1 Helium triage is allowed.
	pub allow_background_l1:          bool,
	/// Whether spawning new background AGY/Neon workers is allowed.
	pub allow_background_agy_workers: bool,
	/// Zero-token L0 monitors and Proposal delivery always stay enabled.
	pub allow_l0_and_proposals:       bool,
	/// Whether Codex/Astra fallback is healthy for background L2 work.
	pub allow_fallback_to_codex:      bool,
	/// Unrounded AGY remaining fraction when known.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub agy_remaining_fraction:       Option<f64>,
	/// Unrounded AGY used fraction (`1.0 - remaining`) when known.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub agy_used_fraction:            Option<f64>,
	/// Time remaining until weekly AGY reset when known.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub agy_reset_in:                 Option<SignedDuration>,
	/// Unrounded Codex remaining fraction when known.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub cdx_remaining_fraction:       Option<f64>,
	/// Concise explanation for audit logs and the Carly Hub subtitle.
	pub reason:                       String,
}

impl QuotaSaverState {
	/// Unknown/unverified quota state (never assumes zero spend).
	pub fn unknown(reason: impl Into<String>, allow_l1: bool) -> Self {
		Self {
			status:                       QuotaStatus::Unknown,
			active:                       false,
			allow_background_l1:          allow_l1,
			allow_background_agy_workers: false,
			allow_l0_and_proposals:       true,
			allow_fallback_to_codex:      false,
			agy_remaining_fraction:       None,
			agy_used_fraction:            None,
			agy_reset_in:                 None,
			cdx_remaining_fraction:       None,
			reason:                       reason.into(),
		}
	}
}

impl QuotaPolicy {
	/// Evaluates the exact unrounded `QuotaSaver` rule:
	/// `remaining_fraction < 0.20 && reset_at - now >= 48h`.
	///
	/// Missing, non-finite, or stale snapshots produce [`QuotaStatus::Unknown`]
	/// and are never treated as zero spend.
	pub fn evaluate(&self, snapshot: Option<&QuotaSnapshot>, now: Timestamp) -> QuotaSaverState {
		let allow_l1 = !self.require_known_quota_for_l1;
		let Some(snap) = snapshot else {
			return QuotaSaverState::unknown(
				"Квота AGY неизвестна (нет снимка dashboard/data)",
				allow_l1,
			);
		};
		if !snap.agy_remaining_fraction.is_finite() {
			return QuotaSaverState::unknown(
				"Квота AGY неизвестна (некорректное значение)",
				allow_l1,
			);
		}
		let age = now.duration_since(snap.captured_at);
		if age > self.max_snapshot_age {
			return QuotaSaverState::unknown(
				format!("Снимок квоты AGY устарел ({} мин назад)", age.as_secs() / 60),
				allow_l1,
			);
		}

		let remaining = snap.agy_remaining_fraction.clamp(0.0, 1.0);
		let used = (1.0 - remaining).clamp(0.0, 1.0);
		let reset_in = snap.agy_reset_at.duration_since(now);
		let codex_healthy = snap
			.cdx_remaining_fraction
			.is_some_and(|c| c.is_finite() && c >= self.min_codex_remaining_fraction);

		if remaining < self.agy_remaining_threshold && reset_in >= self.min_reset_horizon {
			let rem_pct = remaining * 100.0;
			let reset_hours = reset_in.as_secs() / 3600;
			QuotaSaverState {
				status:                       QuotaStatus::QuotaSaver,
				active:                       true,
				allow_background_l1:          false,
				allow_background_agy_workers: false,
				allow_l0_and_proposals:       true,
				allow_fallback_to_codex:      codex_healthy,
				agy_remaining_fraction:       Some(remaining),
				agy_used_fraction:            Some(used),
				agy_reset_in:                 Some(reset_in),
				cdx_remaining_fraction:       snap.cdx_remaining_fraction,
				reason:                       format!(
					"QuotaSaver: AGY осталось {rem_pct:.1}% (<20%), до сброса {reset_hours}ч (>=48ч)"
				),
			}
		} else {
			let rem_pct = remaining * 100.0;
			let reset_hours = reset_in.as_secs().max(0) / 3600;
			QuotaSaverState {
				status:                       QuotaStatus::Normal,
				active:                       false,
				allow_background_l1:          true,
				allow_background_agy_workers: true,
				allow_l0_and_proposals:       true,
				allow_fallback_to_codex:      codex_healthy,
				agy_remaining_fraction:       Some(remaining),
				agy_used_fraction:            Some(used),
				agy_reset_in:                 Some(reset_in),
				cdx_remaining_fraction:       snap.cdx_remaining_fraction,
				reason:                       format!(
					"Квота в норме: AGY осталось {rem_pct:.1}%, до сброса {reset_hours}ч"
				),
			}
		}
	}
}

/// Parses the raw JSON payload returned by
/// `http://127.0.0.1:9897/dashboard/data` into an unrounded [`QuotaSnapshot`].
///
/// Looks for `accounts[].quotaProtection.weekly.{remainingFraction, resetTime}`
/// (preferring an account marked `active`/`isActive`/`current`, otherwise the
/// most constrained account with a valid weekly block) plus optional Codex
/// weekly remaining fraction.
pub fn parse_dashboard_quota_json(raw: &str, now: Timestamp) -> Option<QuotaSnapshot> {
	let value: Value = serde_json::from_str(raw).ok()?;
	let accounts = value.get("accounts")?.as_array()?;

	let mut chosen: Option<(bool, f64, Timestamp, Option<String>)> = None;
	for account in accounts {
		let Some(weekly) = account
			.get("quotaProtection")
			.and_then(|qp| qp.get("weekly"))
		else {
			continue;
		};
		let Some(remaining) = weekly.get("remainingFraction").and_then(Value::as_f64) else {
			continue;
		};
		if !remaining.is_finite() {
			continue;
		}
		let Some(reset_at) = weekly.get("resetTime").and_then(parse_timestamp_value) else {
			continue;
		};
		let active = account
			.get("active")
			.or_else(|| account.get("isActive"))
			.or_else(|| account.get("current"))
			.or_else(|| account.get("selected"))
			.and_then(Value::as_bool)
			.unwrap_or_else(|| {
				account
					.get("enabled")
					.and_then(Value::as_bool)
					.unwrap_or(false)
			});
		let label = account
			.get("email")
			.or_else(|| account.get("name"))
			.or_else(|| account.get("id"))
			.and_then(Value::as_str)
			.map(str::to_owned);

		let replace = match &chosen {
			None => true,
			Some((prev_active, prev_rem, _, _)) => {
				(active && !*prev_active) || (active == *prev_active && remaining < *prev_rem)
			},
		};
		if replace {
			chosen = Some((active, remaining, reset_at, label));
		}
	}

	let (_, agy_remaining_fraction, agy_reset_at, account_label) = chosen?;
	let cdx_remaining_fraction = extract_codex_remaining(&value);
	Some(QuotaSnapshot {
		agy_remaining_fraction,
		agy_reset_at,
		cdx_remaining_fraction,
		captured_at: now,
		account_label,
	})
}

fn extract_codex_remaining(root: &Value) -> Option<f64> {
	let candidates = [
		root.pointer("/codex/weekly/remainingFraction"),
		root.pointer("/codex/quotaProtection/weekly/remainingFraction"),
		root.pointer("/codex/remainingFraction"),
		root.pointer("/providers/codex/weekly/remainingFraction"),
		root.pointer("/providers/codex/remainingFraction"),
	];
	for candidate in candidates.into_iter().flatten() {
		if let Some(f) = candidate.as_f64()
			&& f.is_finite()
		{
			return Some(f.clamp(0.0, 1.0));
		}
	}
	if let Some(pct) = root
		.pointer("/codex/weekly/remainingPercent")
		.or_else(|| root.pointer("/codex/remainingPercent"))
		.and_then(Value::as_f64)
		&& pct.is_finite()
	{
		return Some((pct / 100.0).clamp(0.0, 1.0));
	}
	None
}

fn parse_timestamp_value(value: &Value) -> Option<Timestamp> {
	if let Some(text) = value.as_str() {
		return text.trim().parse::<Timestamp>().ok();
	}
	if let Some(num) = value.as_i64() {
		// Distinguish Unix milliseconds (>= 1e12) from Unix seconds.
		return if num.abs() >= 1_000_000_000_000 {
			Timestamp::from_millisecond(num).ok()
		} else {
			Timestamp::from_second(num).ok()
		};
	}
	None
}

/// Fetches and parses raw quota data from a local `http://host:port/path`
/// endpoint (typically [`DEFAULT_QUOTA_DASHBOARD_URL`]) with a bounded
/// 2-second timeout and zero external HTTP client dependencies.
#[cfg(native)]
pub fn fetch_dashboard_quota(url: &str, now: Timestamp) -> Result<Option<QuotaSnapshot>, String> {
	use std::{
		io::{Read as _, Write as _},
		net::{TcpStream, ToSocketAddrs as _},
		time::Duration,
	};

	let rest = url
		.strip_prefix("http://")
		.ok_or_else(|| format!("unsupported quota dashboard URL scheme: {url}"))?;
	let (host_port, path) = match rest.split_once('/') {
		Some((hp, p)) => (hp, format!("/{p}")),
		None => (rest, String::from("/")),
	};
	let addr = host_port
		.to_socket_addrs()
		.map_err(|e| format!("cannot resolve {host_port}: {e}"))?
		.next()
		.ok_or_else(|| format!("no socket address for {host_port}"))?;
	let timeout = Duration::from_secs(2);
	let mut stream = TcpStream::connect_timeout(&addr, timeout)
		.map_err(|e| format!("failed to connect to {url}: {e}"))?;
	stream
		.set_read_timeout(Some(timeout))
		.map_err(|e| format!("set_read_timeout failed: {e}"))?;
	stream
		.set_write_timeout(Some(timeout))
		.map_err(|e| format!("set_write_timeout failed: {e}"))?;

	let request = format!(
		"GET {path} HTTP/1.1\r\nHost: {host_port}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
	);
	stream
		.write_all(request.as_bytes())
		.map_err(|e| format!("failed to send HTTP request to {url}: {e}"))?;

	let mut buf = Vec::new();
	stream
		.take(1_048_576)
		.read_to_end(&mut buf)
		.map_err(|e| format!("failed to read HTTP response from {url}: {e}"))?;
	let response = String::from_utf8(buf)
		.map_err(|e| format!("non-UTF8 quota dashboard response: {e}"))?;
	let Some((headers, body)) = response.split_once("\r\n\r\n") else {
		return Err(format!("malformed HTTP response from {url}"));
	};
	let status_line = headers.lines().next().unwrap_or_default();
	if !status_line.contains(" 200 ") {
		return Err(format!("quota dashboard HTTP error: {status_line}"));
	}
	let decoded = if headers
		.to_ascii_lowercase()
		.contains("transfer-encoding: chunked")
	{
		decode_http_chunked(body)?
	} else {
		body.to_owned()
	};
	Ok(parse_dashboard_quota_json(&decoded, now))
}

#[cfg(native)]
fn decode_http_chunked(mut body: &str) -> Result<String, String> {
	let mut out = String::new();
	loop {
		let Some((size_line, rest)) = body.split_once("\r\n") else {
			return Err(String::from("truncated chunked HTTP response"));
		};
		let size_hex = size_line.split(';').next().unwrap_or_default().trim();
		let size = usize::from_str_radix(size_hex, 16)
			.map_err(|e| format!("invalid chunk size `{size_hex}`: {e}"))?;
		if size == 0 {
			break;
		}
		if rest.len() < size + 2 {
			return Err(String::from("chunked HTTP body shorter than declared chunk size"));
		}
		out.push_str(&rest[..size]);
		body = &rest[size + 2..];
	}
	Ok(out)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn run_git(dir: &Path, args: &[&str]) {
		let out = Command::new("git")
			.arg("-C")
			.arg(dir)
			.args(args)
			.output()
			.expect("git must execute");
		assert!(
			out.status.success(),
			"git {:?} in {} failed: {}",
			args,
			dir.display(),
			String::from_utf8_lossy(&out.stderr)
		);
	}

	fn init_repo(dir: &Path) {
		fs::create_dir_all(dir).unwrap();
		run_git(dir, &["init", "-b", "main"]);
		run_git(dir, &["config", "user.email", "carly-test@example.com"]);
		run_git(dir, &["config", "user.name", "Carly Test"]);
		fs::write(dir.join("README.md"), "hello\n").unwrap();
		run_git(dir, &["add", "."]);
		run_git(dir, &["commit", "-m", "init"]);
	}

	#[test]
	fn normalizes_https_ssh_scp_and_credentials_identically() {
		let expected = Some(String::from("gitlab.psclp.org/common/frontend/frontend"));
		for raw in [
			"https://gitlab.psclp.org/common/frontend/frontend.git",
			"https://gitlab.psclp.org/common/frontend/frontend/",
			"https://oauth2:secret@gitlab.psclp.org:443/common/frontend/frontend.git",
			"git@gitlab.psclp.org:common/frontend/frontend.git",
			"ssh://git@gitlab.psclp.org:22/common/frontend/frontend.git",
			"GIT@GITLAB.PSCLP.ORG:Common/Frontend/Frontend.git",
		] {
			assert_eq!(normalize_git_remote(raw), expected, "failed for {raw}");
		}
		assert_eq!(normalize_git_remote(""), None);
		assert_eq!(normalize_git_remote("not a url"), None);
	}

	#[test]
	fn fail_closed_on_missing_or_corrupt_yaml_or_unresolvable_path() {
		let tmp = tempfile::tempdir().unwrap();
		let personal = tmp.path().join("personal-repo");
		init_repo(&personal);

		// Missing YAML -> Tier0WorkReadOnly.
		let missing = WorkRepoClassifier::from_path_with_work_prefix(
			&tmp.path().join("does-not-exist.yaml"),
			tmp.path().join("work"),
		);
		assert!(missing.registry_error().is_some());
		let res = missing.classify_repo(&personal);
		assert_eq!(res.tier, ScopeTier::Tier0WorkReadOnly);
		assert!(matches!(res.reason, ClassificationReason::RegistryError(_)));

		// Corrupt YAML -> Tier0WorkReadOnly.
		let broken = WorkRepoClassifier::from_yaml_str("repos: [unterminated", tmp.path().join("work"));
		assert!(broken.registry_error().is_some());
		assert_eq!(broken.classify_repo(&personal).tier, ScopeTier::Tier0WorkReadOnly);

		// Valid YAML but unresolvable target path -> Tier0WorkReadOnly.
		let valid = WorkRepoClassifier::from_yaml_str("version: 1\nrepos: []\n", tmp.path().join("work"));
		assert!(valid.registry_error().is_none());
		let res = valid.classify_repo(&tmp.path().join("missing-dir"));
		assert_eq!(res.tier, ScopeTier::Tier0WorkReadOnly);
		assert!(matches!(res.reason, ClassificationReason::UnresolvablePath(_)));
	}

	#[test]
	fn classifies_work_repo_linked_worktree_remote_prefix_and_personal_repo() {
		let tmp = tempfile::tempdir().unwrap();
		let work_root = tmp.path().join("dev/work");
		let work_repo = work_root.join("psc/p2p-frontend");
		init_repo(&work_repo);
		run_git(
			&work_repo,
			&["remote", "add", "origin", "https://gitlab.psclp.org/common/frontend/frontend.git"],
		);

		// Linked worktree placed completely OUTSIDE ~/dev/work!
		let outside_linked_wt = tmp.path().join("outside-linked-wt");
		run_git(
			&work_repo,
			&["worktree", "add", "-b", "feat-x", outside_linked_wt.to_str().unwrap()],
		);

		// Unlisted repo inside ~/dev/work prefix backstop.
		let unlisted_work = work_root.join("unlisted-service");
		init_repo(&unlisted_work);

		// Clone of a work remote placed outside ~/dev/work.
		let remote_clone = tmp.path().join("sneaky-clone");
		init_repo(&remote_clone);
		run_git(&remote_clone, &["remote", "add", "origin", "git@gitlab.psclp.org:common/frontend/frontend.git"]);

		// Pure personal repo outside everything.
		let personal = tmp.path().join("dev/qol/tern");
		init_repo(&personal);
		run_git(&personal, &["remote", "add", "origin", "git@github.com:owner/tern.git"]);

		let yaml = format!(
			"version: 1\nrepos:\n  - id: p2p-frontend\n    path: {}\n    remote: https://gitlab.psclp.org/common/frontend/frontend.git\n",
			work_repo.display()
		);
		let classifier = WorkRepoClassifier::from_yaml_str(&yaml, work_root);
		assert!(classifier.registry_error().is_none());

		let c_work = classifier.classify_repo(&work_repo);
		assert_eq!(c_work.tier, ScopeTier::Tier0WorkReadOnly);
		assert_eq!(c_work.matched_repo_id.as_deref(), Some("p2p-frontend"));

		let c_linked = classifier.classify_repo(&outside_linked_wt);
		assert_eq!(c_linked.tier, ScopeTier::Tier0WorkReadOnly);
		assert!(matches!(c_linked.reason, ClassificationReason::WorkGitCommonDirMatch { .. }));

		let c_prefix = classifier.classify_repo(&unlisted_work);
		assert_eq!(c_prefix.tier, ScopeTier::Tier0WorkReadOnly);
		assert_eq!(c_prefix.reason, ClassificationReason::WorkPrefixBackstop);

		let c_remote = classifier.classify_repo(&remote_clone);
		assert_eq!(c_remote.tier, ScopeTier::Tier0WorkReadOnly);
		assert!(matches!(c_remote.reason, ClassificationReason::WorkRemoteMatch { .. }));

		let c_personal = classifier.classify_repo(&personal);
		assert_eq!(c_personal.tier, ScopeTier::Tier1PersonalAuto);
		assert_eq!(c_personal.reason, ClassificationReason::PersonalOutsideWork);
	}

	#[cfg(unix)]
	#[test]
	fn control_plane_guard_protects_sensitive_paths_and_escaping_symlinks() {
		use std::os::unix::fs::symlink;

		let tmp = tempfile::tempdir().unwrap();
		let repo = tmp.path().join("personal-repo");
		let outside = tmp.path().join("outside-target.txt");
		fs::create_dir_all(repo.join("src")).unwrap();
		fs::write(repo.join("src/main.rs"), "fn main() {}\n").unwrap();
		fs::write(&outside, "secret").unwrap();
		symlink(&outside, repo.join("src/escape.rs")).unwrap();

		assert!(!is_control_plane_path(Path::new("src/main.rs"), Some(&repo)));
		assert_eq!(
			control_plane_hit(Path::new("src/escape.rs"), Some(&repo)),
			Some(ControlPlaneReason::SymlinkEscapesRepo)
		);
		assert_eq!(
			control_plane_hit(Path::new("../outside-target.txt"), Some(&repo)),
			Some(ControlPlaneReason::PathEscapesRepo)
		);
		assert_eq!(
			control_plane_hit(Path::new("/home/q/.gemini/config.json"), None),
			Some(ControlPlaneReason::GeminiConfig)
		);
		assert_eq!(
			control_plane_hit(Path::new("/home/q/.omp/agent/settings.json"), None),
			Some(ControlPlaneReason::OmpConfig)
		);
		assert_eq!(
			control_plane_hit(Path::new("/home/q/.config/worktrunk/config.toml"), None),
			Some(ControlPlaneReason::WorktrunkConfig)
		);
		assert_eq!(
			control_plane_hit(Path::new("/home/q/dev/qol/linux/dotfiles-private/a"), None),
			Some(ControlPlaneReason::DotfilesPrivate)
		);
		assert_eq!(
			control_plane_hit(Path::new("/home/q/.secrets/gemini_api_key"), None),
			Some(ControlPlaneReason::SecretsPath)
		);
		assert_eq!(
			control_plane_hit(Path::new("/home/q/repo/app/tern-carly/src/policy.rs"), None),
			Some(ControlPlaneReason::CarlyPolicyOrConfig)
		);
		assert_eq!(
			control_plane_hit(Path::new("/home/q/.config/agents/work-repos.yaml"), None),
			Some(ControlPlaneReason::AgentsRegistry)
		);
	}

	#[test]
	fn quota_saver_exact_unrounded_boundaries_and_unknown_state() {
		let policy = QuotaPolicy::default();
		let now: Timestamp = "2027-01-02T12:00:00Z".parse().unwrap();

		// Missing snapshot -> Unknown, never treated as 0% spent!
		let missing = policy.evaluate(None, now);
		assert_eq!(missing.status, QuotaStatus::Unknown);
		assert!(!missing.active);
		assert!(!missing.allow_background_agy_workers);
		assert!(missing.allow_l0_and_proposals);
		assert_eq!(missing.agy_remaining_fraction, None);

		// Stale snapshot (> 15m) -> Unknown.
		let stale = QuotaSnapshot {
			agy_remaining_fraction: 0.90,
			agy_reset_at:           now.checked_add(SignedDuration::from_hours(72)).unwrap(),
			cdx_remaining_fraction: Some(0.50),
			captured_at:            now.checked_sub(SignedDuration::from_mins(20)).unwrap(),
			account_label:          None,
		};
		assert_eq!(policy.evaluate(Some(&stale), now).status, QuotaStatus::Unknown);

		// Exact 80% used (remaining == 0.20) with 72h reset -> Normal (strictly < 0.20).
		let exact_80 = QuotaSnapshot {
			agy_remaining_fraction: 0.20,
			agy_reset_at:           now.checked_add(SignedDuration::from_hours(72)).unwrap(),
			cdx_remaining_fraction: Some(0.32),
			captured_at:            now,
			account_label:          None,
		};
		let st_80 = policy.evaluate(Some(&exact_80), now);
		assert_eq!(st_80.status, QuotaStatus::Normal);
		assert!(!st_80.active);
		assert!(st_80.allow_background_l1);

		// 19.9% remaining (< 0.20) with exact 48h reset (>= 48h) -> QuotaSaver!
		let boundary_48h = QuotaSnapshot {
			agy_remaining_fraction: 0.199,
			agy_reset_at:           now.checked_add(SignedDuration::from_hours(48)).unwrap(),
			cdx_remaining_fraction: Some(0.32),
			captured_at:            now,
			account_label:          None,
		};
		let st_saver = policy.evaluate(Some(&boundary_48h), now);
		assert_eq!(st_saver.status, QuotaStatus::QuotaSaver);
		assert!(st_saver.active);
		assert!(!st_saver.allow_background_l1);
		assert!(!st_saver.allow_background_agy_workers);
		assert!(st_saver.allow_l0_and_proposals);
		assert!(st_saver.allow_fallback_to_codex);

		// 16% remaining (< 0.20) with 47h 59m reset (< 48h) -> Normal!
		let under_48h = QuotaSnapshot {
			agy_remaining_fraction: 0.16,
			agy_reset_at:           now
				.checked_add(SignedDuration::from_hours(48))
				.unwrap()
				.checked_sub(SignedDuration::from_secs(60))
				.unwrap(),
			cdx_remaining_fraction: Some(0.10),
			captured_at:            now,
			account_label:          None,
		};
		let st_under = policy.evaluate(Some(&under_48h), now);
		assert_eq!(st_under.status, QuotaStatus::Normal);
		assert!(!st_under.active);
		assert!(!st_under.allow_fallback_to_codex);
	}

	#[test]
	fn parses_raw_dashboard_data_json_without_rounding() {
		let now: Timestamp = "2027-01-02T12:00:00Z".parse().unwrap();
		let payload = r#"{
			"accounts": [
				{
					"email": "backup@example.com",
					"active": false,
					"quotaProtection": {
						"weekly": {
							"remainingFraction": 0.85,
							"resetTime": "2027-01-06T00:00:00Z"
						}
					}
				},
				{
					"email": "owner@example.com",
					"active": true,
					"quotaProtection": {
						"weekly": {
							"remainingFraction": 0.1642,
							"resetTime": "2027-01-05T12:00:00Z"
						}
					}
				}
			],
			"codex": {
				"weekly": {
					"remainingFraction": 0.32
				}
			}
		}"#;
		let snap = parse_dashboard_quota_json(payload, now).expect("valid dashboard json");
		assert_eq!(snap.account_label.as_deref(), Some("owner@example.com"));
		assert!((snap.agy_remaining_fraction - 0.1642).abs() < 1e-9);
		assert_eq!(snap.cdx_remaining_fraction, Some(0.32));

		let state = QuotaPolicy::default().evaluate(Some(&snap), now);
		assert_eq!(state.status, QuotaStatus::QuotaSaver);
		assert!(state.active);
		assert!(state.allow_fallback_to_codex);
	}
}
