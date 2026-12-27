#![allow(dead_code, reason = "complete tern-companion v1 wire contract")]

//! HTTP/1.1 client for the host-side `tern-companion` broker (`127.0.0.1:7390`),
//! carried transparently over Tern's authenticated QUIC [`PageProxy`] tunnel
//! (or direct loopback when running on the host itself).
//!
//! Matches `tern-companion`'s `API.md` v1.

use std::{
	collections::BTreeMap,
	fmt::Write as _,
	io::{self, Read as _, Write as _},
	net::{Ipv4Addr, SocketAddr, TcpStream},
	time::Duration,
};

use serde::{Deserialize, Serialize};
use stencil_encoding::base64::{Engine as _, STANDARD};

use crate::daemon::remote::PageProxy;

/// Host-side loopback port of `tern-companion`.
pub const COMPANION_PORT: u16 = 7390;
/// Sentinel `expectedHeadSha` for device checks and host power actions.
pub const SYSTEM_ZERO_SHA: &str =
	"0000000000000000000000000000000000000000000000000000000000000000";
/// Secret store key for the companion Bearer token.
pub const SECRET_BEARER: &str = "tern-companion-token";
/// Secret store key for the enrolled device identifier.
pub const SECRET_DEVICE_ID: &str = "tern-companion-device-id";

const IO_TIMEOUT: Duration = Duration::from_secs(45);
/// Maximum allowed response payload size (8 MiB), matching `tern-companion`'s
/// per-attachment upload ceiling.
pub const MAX_RESP_BYTES: usize = 8 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 16 * 1024;

/// How the client reaches `127.0.0.1:7390` on the target host.
#[derive(Clone, Debug)]
pub enum Endpoint {
	/// Through the connected remote host's authenticated QUIC [`PageProxy`].
	Proxy(PageProxy),
	/// Direct local loopback (desktop host testing).
	Direct,
}

/// Companion credentials loaded from secure storage.
#[derive(Clone, Debug, Default)]
pub struct Credentials {
	/// Persistent Bearer token (`TERN_COMPANION_TOKEN`).
	pub bearer:    String,
	/// Stable device identifier (`poco`, etc.).
	pub device_id: String,
}

impl Credentials {
	/// Builds a sanitized per-host secret store key so credentials for one
	/// trusted host are never sent to a different host.
	fn scoped_key(base: &str, host_key: &str) -> String {
		let clean: String = host_key
			.chars()
			.map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
			.take(64)
			.collect();
		if clean.is_empty() {
			base.to_owned()
		} else {
			format!("{base}.{clean}")
		}
	}

	/// Reads stored credentials scoped to `host_key` (falling back once to the
	/// legacy global key if present for the already-paired primary host).
	pub fn load_for(host_key: &str) -> Self {
		Self::read_for(host_key, true)
	}

	/// A signature must use the enrollment of the selected PC, never a
	/// global token or the desktop's loopback credentials.
	pub(super) fn paired_for(host_key: &str) -> Self {
		if host_key.is_empty() {
			return Self::default();
		}
		Self::read_for(host_key, false)
	}

	fn read_for(host_key: &str, legacy: bool) -> Self {
		let secrets = stencil_secrets::secrets();
		let read_str = |k: &str| {
			secrets
				.get(k)
				.ok()
				.flatten()
				.and_then(|b| String::from_utf8(b).ok())
				.map(|s| s.trim().to_owned())
				.filter(|s| !s.is_empty())
		};
		let read = |base: &str| {
			let scoped = Self::scoped_key(base, host_key);
			read_str(&scoped).or_else(|| {
				if legacy && scoped != base {
					read_str(base)
				} else {
					None
				}
			})
		};
		#[allow(unused_mut)]
		let mut bearer = read(SECRET_BEARER).unwrap_or_default();
		#[cfg(desktop)]
		if legacy && bearer.is_empty()
			&& let Some(home) = std::env::var_os("HOME")
		{
			let path = std::path::PathBuf::from(home).join(".config/tern-companion/token");
			if let Ok(raw) = std::fs::read_to_string(path) {
				let trimmed = raw.trim();
				if !trimmed.is_empty() {
					bearer = trimmed.to_owned();
				}
			}
		}
		let device_id = read(SECRET_DEVICE_ID).unwrap_or_else(|| String::from("poco"));
		Self { bearer, device_id }
	}

	/// Persists credentials scoped to `host_key`.
	///
	/// # Errors
	/// Returns an error if secure storage refuses the write.
	pub fn save_for(&self, host_key: &str) -> Result<(), String> {
		let secrets = stencil_secrets::secrets();
		let scoped_bearer = Self::scoped_key(SECRET_BEARER, host_key);
		let scoped_device = Self::scoped_key(SECRET_DEVICE_ID, host_key);
		if !self.bearer.trim().is_empty() {
			secrets
				.set(&scoped_bearer, self.bearer.trim().as_bytes())
				.map_err(|e| format!("save bearer token: {e}"))?;
		}
		if !self.device_id.trim().is_empty() {
			secrets
				.set(&scoped_device, self.device_id.trim().as_bytes())
				.map_err(|e| format!("save device id: {e}"))?;
		}
		Ok(())
	}

	/// Reads stored credentials from `stencil_secrets` (legacy default key).
	pub fn load() -> Self {
		Self::load_for("")
	}

	/// Persists credentials into `stencil_secrets` (legacy default key).
	///
	/// # Errors
	/// Returns an error if secure storage refuses the write.
	pub fn save(&self) -> Result<(), String> {
		self.save_for("")
	}
}

/// `GET /v1/health` inner STT status.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SttHealth {
	/// Whether the GigaAM worker answered.
	pub ok:     bool,
	/// Model identifier when reported.
	#[serde(default)]
	pub model:  String,
	/// Whether weights are currently resident in memory.
	#[serde(default)]
	pub loaded: bool,
}

/// `GET /v1/health` response.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthResp {
	/// Companion broker readiness.
	pub ok:                bool,
	/// STT worker readiness.
	#[serde(default)]
	pub stt:               SttHealth,
	/// Active prompt-enhancer route (`"gateway"` vs `"omp"`).
	#[serde(default)]
	pub enhancer_route:    Option<String>,
	/// Whether the 60s ephemeral spatial ring API is available.
	#[serde(default)]
	pub ring_available:    bool,
	/// Whether the Phone ↔ PC handoff & glance API is available.
	#[serde(default)]
	pub handoff_available: bool,
}

/// One Git worktree entry from `GET /v1/projects`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorktreeInfo {
	/// Branch name (`None` if detached HEAD).
	pub branch:   Option<String>,
	/// Absolute path on the host.
	pub path:     String,
	/// Current commit SHA.
	pub head_sha: String,
	/// Whether the working tree has uncommitted changes.
	pub dirty:    bool,
}

/// One repository entry from `GET /v1/projects`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
	/// Registry repository ID.
	pub id:              String,
	/// Primary checkout path on host.
	pub path:            String,
	/// Forge type (`gitlab`, `github`, `local`).
	pub forge:           String,
	/// Default branch name (`dev`, `main`).
	pub default_branch:  String,
	/// Discovered worktrees.
	#[serde(default)]
	pub worktrees:       Vec<WorktreeInfo>,
	/// Non-fatal inventory error on this repository.
	#[serde(default)]
	pub inventory_error: Option<String>,
}

#[derive(Deserialize)]
struct ProjectsResp {
	projects: Vec<ProjectInfo>,
}

/// `POST /v1/stt` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SttResp {
	/// Recognized draft text.
	pub text:         String,
	/// True when the audio contained no detectable speech (silence / pure noise).
	#[serde(default)]
	pub no_speech:    bool,
	/// Audio duration in milliseconds.
	#[serde(default)]
	pub duration_ms:  u64,
	/// GigaAM inference duration in milliseconds.
	#[serde(default)]
	pub inference_ms: u64,
	/// Voice history entry identifier used for passive feedback submission.
	#[serde(default)]
	pub history_id:   Option<String>,
	/// Client turn epoch echoed back for stale-response fencing.
	#[serde(default)]
	pub epoch:        Option<u64>,
}

/// Mode for `POST /v1/rewrite` (`Smart Composer`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RewriteMode {
	/// Deterministic cleanup of speech fillers and RU/EN tech terms.
	Fix,
	/// Compact technical rephrasing of a prompt draft.
	Rephrase,
	/// LLM-backed prompt enhancement (turns raw dictated speech into a clear,
	/// structured agent prompt while preserving paths, URLs and constraints).
	Enhance,
}

impl RewriteMode {
	/// Wire string accepted by `tern-companion` `POST /v1/rewrite`.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Fix => "fix",
			Self::Rephrase => "rephrase",
			Self::Enhance => "enhance",
		}
	}
}

/// `POST /v1/rewrite` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RewriteResp {
	/// Rewritten prompt text.
	pub text:       String,
	/// Whether the text actually changed compared to input.
	#[serde(default)]
	pub changed:    bool,
	/// Rewrite latency on the host in milliseconds.
	#[serde(default)]
	pub latency_ms: u64,
	/// Execution route (`"gateway"`, `"omp"`, `"deterministic"`).
	#[serde(default)]
	pub route:      Option<String>,
	/// Voice history entry identifier used for passive feedback submission.
	#[serde(default)]
	pub history_id: Option<String>,
}

/// `POST /v1/auth/pair-claim` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairClaimResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:           bool,
	/// Enrolled device identifier.
	pub device_id:    String,
	/// Companion Bearer token delivered over Tern's encrypted QUIC tunnel.
	pub bearer_token: String,
}

/// `POST /v1/auth/challenge` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChallengeResp {
	/// Diagnostic challenge ID.
	pub challenge_id:      String,
	/// Single-use nonce.
	pub nonce:             String,
	/// Exact UTF-8 string to sign with hardware ECDSA P-256.
	pub canonical_payload: String,
	/// Expiry Unix milliseconds.
	pub expires_at:        i64,
}

/// Minimal GitLab pipeline summary embedded in MR/tag responses.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineMini {
	/// Pipeline ID.
	pub id:       u64,
	/// Pipeline status (`success`, `running`, `failed`, `manual`, ...).
	pub status:   String,
	/// Pipeline commit SHA.
	pub sha:      String,
	/// Ref name.
	pub ref_name: String,
	/// GitLab web URL.
	#[serde(default)]
	pub web_url:  String,
}

/// One GitLab Merge Request from `GET /v1/gitlab/mrs`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MrSummary {
	/// Repository registry ID.
	pub repo:          String,
	/// MR IID.
	pub iid:           u64,
	/// MR title.
	pub title:         String,
	/// MR state.
	pub state:         String,
	/// Whether marked Draft/WIP.
	pub draft:         bool,
	/// Author username.
	pub author:        String,
	/// Source branch.
	pub source_branch: String,
	/// Target branch.
	pub target_branch: String,
	/// Head commit SHA.
	pub head_sha:      String,
	/// GitLab web URL.
	#[serde(default)]
	pub web_url:       String,
	/// Last update timestamp.
	#[serde(default)]
	pub updated_at:    String,
	/// Head pipeline summary if present.
	#[serde(default)]
	pub pipeline:      Option<PipelineMini>,
}

#[derive(Deserialize)]
struct MrsResp {
	mrs: Vec<MrSummary>,
}

/// One file diff entry from `GET /v1/gitlab/mrs/:repo/:iid/diff`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffFile {
	/// Old file path.
	pub old_path:     String,
	/// New file path.
	pub new_path:     String,
	/// Created file.
	pub new_file:     bool,
	/// Deleted file.
	pub deleted_file: bool,
	/// Renamed file.
	pub renamed_file: bool,
	/// Unified patch text.
	pub diff:         String,
}

/// `GET /v1/gitlab/mrs/:repo/:iid/diff` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MrDiffResp {
	/// Repository ID.
	pub repo:      String,
	/// MR IID.
	pub iid:       u64,
	/// Head commit SHA.
	pub head_sha:  String,
	/// Base commit SHA.
	#[serde(default)]
	pub base_sha:  String,
	/// Whether diff was truncated by host limits.
	pub truncated: bool,
	/// Changed files.
	#[serde(default)]
	pub files:     Vec<DiffFile>,
}

/// `POST /v1/gitlab/push-mr` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushMrResp {
	/// Repository ID.
	pub repo:     String,
	/// Pushed branch name.
	pub branch:   String,
	/// Pushed commit SHA.
	pub head_sha: String,
	/// True if a new MR was created, false if an existing open MR was reused.
	pub created:  bool,
	/// Resulting MR summary.
	pub mr:       MrSummary,
}

/// `POST /v1/gitlab/mrs/:repo/:iid/merge` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeResp {
	/// Whether merge succeeded.
	pub merged:             bool,
	/// Merge commit SHA if returned.
	#[serde(default)]
	pub merge_commit_sha:   Option<String>,
	/// Freshly read-back HEAD SHA of the target (`dev`) branch.
	pub dev_head_sha:       String,
	/// Suggested next semver release tag if detected.
	#[serde(default)]
	pub suggested_next_tag: Option<String>,
}

/// `POST /v1/gitlab/tags` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TagResp {
	/// Repository ID.
	pub repo:       String,
	/// Created tag name.
	pub tag_name:   String,
	/// Target branch ref.
	pub ref_name:   String,
	/// Tagged commit SHA.
	pub commit_sha: String,
	/// Triggered tag pipeline if available.
	#[serde(default)]
	pub pipeline:   Option<PipelineMini>,
}

/// One job inside `GET /v1/gitlab/pipelines/:repo/:id`.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineJob {
	/// Job ID.
	pub id:       u64,
	/// Job name.
	pub name:     String,
	/// Stage name.
	pub stage:    String,
	/// Job status.
	pub status:   String,
	/// Whether job is manual.
	pub manual:   bool,
	/// Whether job is currently playable.
	pub playable: bool,
	/// GitLab web URL.
	#[serde(default)]
	pub web_url:  String,
}

/// `GET /v1/gitlab/pipelines/:repo/:id` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PipelineDetailResp {
	/// Repository ID.
	pub repo:     String,
	/// Pipeline ID.
	pub id:       u64,
	/// Pipeline commit SHA.
	pub sha:      String,
	/// Pipeline status.
	pub status:   String,
	/// Ref name.
	pub ref_name: String,
	/// GitLab web URL.
	#[serde(default)]
	pub web_url:  String,
	/// Pipeline jobs.
	#[serde(default)]
	pub jobs:     Vec<PipelineJob>,
}

/// `POST /v1/gitlab/jobs/:repo/:id/play` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayJobResp {
	/// Job ID.
	pub job_id:     u64,
	/// Job name.
	pub name:       String,
	/// New job status.
	pub status:     String,
	/// Job commit SHA.
	pub commit_sha: String,
}

/// Cooling / noise profile for host Screen Off mode (`POST /v1/system/noise-mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoiseMode {
	/// Quietest night cap (`≤35%`, `power-saver`).
	Whisper,
	/// Quiet cap (`≤55%`, `balanced`).
	Quiet,
	/// Full automatic fan curve (`100%`).
	Auto,
}

impl NoiseMode {
	/// Wire string accepted by `tern-companion`.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Whisper => "whisper",
			Self::Quiet => "quiet",
			Self::Auto => "auto",
		}
	}

	/// Parses a wire noise mode string (defaults to `Whisper` if unknown).
	pub fn from_wire(s: &str) -> Self {
		match s.trim() {
			"quiet" => Self::Quiet,
			"auto" => Self::Auto,
			_ => Self::Whisper,
		}
	}

	/// Short Russian label for mobile UI chips.
	pub const fn label(self) -> &'static str {
		match self {
			Self::Whisper => "Ночь",
			Self::Quiet => "Тихо",
			Self::Auto => "Авто",
		}
	}

	/// Compact detail hint shown in the System Detail Sheet.
	pub const fn detail(self) -> &'static str {
		match self {
			Self::Whisper => "≤35% · power-saver",
			Self::Quiet => "≤55% · balanced",
			Self::Auto => "100%",
		}
	}
}

/// Biometric-signed host power action (`POST /v1/system/shutdown`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemPowerAction {
	/// Power off the host (`systemctl poweroff`).
	Poweroff,
	/// Reboot the host (`systemctl reboot`).
	Reboot,
}

impl SystemPowerAction {
	/// Wire action string for `POST /v1/system/shutdown`.
	pub const fn as_str(self) -> &'static str {
		match self {
			Self::Poweroff => "poweroff",
			Self::Reboot => "reboot",
		}
	}

	/// Wire action string for `POST /v1/auth/challenge`.
	pub const fn challenge_action(self) -> &'static str {
		match self {
			Self::Poweroff => "system_poweroff",
			Self::Reboot => "system_reboot",
		}
	}
}

/// One hardware fan channel reported by `GET /v1/system/stats`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FanInfo {
	/// PWM channel number (`1`, `3`, `4`, `5`, …).
	pub channel: u8,
	/// Configured role (`aio`, `case`, `pump`, …).
	pub role:    String,
	/// Live tachometer reading in RPM.
	pub rpm:     u32,
	/// Current PWM duty cycle (`0..=100`).
	pub pwm_pct: u8,
	/// Hardware `pwmN_enable` mode (`1` manual, `5` smart/auto, …).
	pub enable:  u8,
}

/// Live host telemetry from `GET /v1/system/stats`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemStats {
	/// Companion status flag.
	#[serde(default)]
	pub ok:            bool,
	/// Hostname (also used as `targetId` for biometric power challenges).
	pub hostname:      String,
	/// Host uptime in seconds.
	pub uptime_secs:   u64,
	/// Aggregate CPU utilization percentage (`0.0..=100.0`).
	pub cpu_pct:       f32,
	/// CPU package/die temperature in °C (`k10temp`).
	#[serde(default)]
	pub cpu_temp_c:    Option<f32>,
	/// GPU temperature in °C.
	#[serde(default)]
	pub gpu_temp_c:    Option<f32>,
	/// GPU power draw in watts.
	#[serde(default)]
	pub gpu_power_w:   Option<f32>,
	/// GPU utilization percentage.
	#[serde(default)]
	pub gpu_util_pct:  Option<u32>,
	/// GPU fan speed percentage.
	#[serde(default)]
	pub gpu_fan_pct:   Option<u32>,
	/// Hottest NVMe sensor temperature in °C.
	#[serde(default)]
	pub nvme_temp_c:   Option<f32>,
	/// Used physical RAM in MiB.
	pub ram_used_mib:  u64,
	/// Total physical RAM in MiB.
	pub ram_total_mib: u64,
	/// RAM utilization percentage.
	pub ram_pct:       u32,
	/// Compressed zram usage in MiB.
	#[serde(default)]
	pub zram_used_mib: u64,
	/// Active `powerprofilesctl` profile (`power-saver`, `balanced`, `performance`).
	#[serde(default)]
	pub power_profile: Option<String>,
	/// Whether host monitors are currently awake.
	pub screen_on:     bool,
	/// Active Screen Off noise mode (`whisper`, `quiet`, `auto`).
	pub noise_mode:    String,
	/// Hardware fan channels (`it8689` / hwmon).
	#[serde(default)]
	pub fans:          Vec<FanInfo>,
	/// Live coding agent processes (`omp` / `agy` / `claude`).
	#[serde(default)]
	pub active_agents: u32,
}

/// `POST /v1/system/screen` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemScreenResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:         bool,
	/// Requested state (`off` | `on` | `toggle`).
	pub requested:  String,
	/// Resulting screen power state.
	pub screen_on:  bool,
	/// Resulting Screen Off noise mode.
	pub noise_mode: String,
}

/// `POST /v1/system/noise-mode` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemNoiseResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:            bool,
	/// Active Screen Off noise mode.
	pub noise_mode:    String,
	/// Active power profile if updated.
	#[serde(default)]
	pub power_profile: Option<String>,
}

/// `POST /v1/system/shutdown` response.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemShutdownResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:         bool,
	/// Scheduled action (`poweroff` | `reboot`).
	pub action:     String,
	/// Delay in seconds before systemd executes the action.
	#[serde(default)]
	pub delay_secs: u32,
}

#[derive(Deserialize)]
struct ErrorResp {
	#[serde(default)]
	error: String,
}

/// Calls `GET /v1/health` (no Bearer required).
///
/// # Errors
/// Returns an error if the tunnel or companion is unreachable.
pub fn health(endpoint: &Endpoint) -> Result<HealthResp, String> {
	let body = request(endpoint, "GET", "/v1/health", None, None, None, &[])?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid health JSON: {e}"))
}

/// Calls `GET /v1/projects`.
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn projects(endpoint: &Endpoint, bearer: &str) -> Result<Vec<ProjectInfo>, String> {
	let body = request(endpoint, "GET", "/v1/projects", Some(bearer), None, None, &[])?;
	let parsed: ProjectsResp =
		serde_json::from_slice(&body).map_err(|e| format!("invalid projects JSON: {e}"))?;
	Ok(parsed.projects)
}

/// Fetches a single project's current worktree state via `GET /v1/projects/{id}`.
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn project_one(endpoint: &Endpoint, bearer: &str, repo_id: &str) -> Result<ProjectInfo, String> {
	#[derive(Deserialize)]
	struct OneResp {
		project: ProjectInfo,
	}
	let path = format!("/v1/projects/{repo_id}");
	let body = request(endpoint, "GET", &path, Some(bearer), None, None, &[])?;
	let parsed: OneResp =
		serde_json::from_slice(&body).map_err(|e| format!("invalid project JSON: {e}"))?;
	Ok(parsed.project)
}

/// Sends raw 16 kHz mono PCM16LE bytes to `POST /v1/stt`.
///
/// # Errors
/// Returns an error if STT fails or is unavailable.
pub fn transcribe_pcm16(
	endpoint: &Endpoint,
	bearer: &str,
	pcm16le: &[u8],
) -> Result<SttResp, String> {
	transcribe_pcm16_opts(endpoint, bearer, pcm16le, None, None)
}

/// Sends raw 16 kHz mono PCM16LE bytes to `POST /v1/stt` with optional repo
/// hint (for repo-scoped glossary fixes) and monotonic client turn `epoch`.
///
/// # Errors
/// Returns an error if STT fails or is unavailable.
pub fn transcribe_pcm16_opts(
	endpoint: &Endpoint,
	bearer: &str,
	pcm16le: &[u8],
	repo: Option<&str>,
	epoch: Option<u64>,
) -> Result<SttResp, String> {
	let mut path = String::from("/v1/stt");
	let mut sep = '?';
	if let Some(repo) = repo.map(str::trim).filter(|s| !s.is_empty()) {
		let _ = write!(path, "{sep}repo={}", encode_query(repo));
		sep = '&';
	}
	if let Some(epoch) = epoch {
		let _ = write!(path, "{sep}epoch={epoch}");
	}
	let body = request(
		endpoint,
		"POST",
		&path,
		Some(bearer),
		None,
		Some("audio/pcm;rate=16000;channels=1"),
		pcm16le,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid stt JSON: {e}"))
}

/// Active session context passed to `POST /v1/rewrite` so the prompt enhancer
/// resolves repo-scoped STT aliases, git branch, and active pane context.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RewriteContext {
	/// Matched repository ID (e.g. `p2p-frontend`, `ru-market`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub repo:             Option<String>,
	/// Working directory path on the host.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub cwd:              Option<String>,
	/// Active git branch, when known without spawning git.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub branch:           Option<String>,
	/// Target harness (`omp`, `agy`, `carly`, ...).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub harness:          Option<String>,
	/// Focused pane title, when non-empty.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub pane_title:       Option<String>,
	/// Concise summary of the active pane or current selection.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub recent_summary:   Option<String>,
	/// Prompt styling mode (`code_prompt`, `ru_chat`, `en_tech`, `command_note`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub mode:             Option<String>,
	/// Optional vanished error/toast context recalled from the 60s spatial ring.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub vanished_context: Option<String>,
}

/// Sends a prompt draft to `POST /v1/rewrite` (`mode: "fix" | "rephrase" | "enhance"`).
///
/// # Errors
/// Returns an error if the request fails, is rejected, or returns invalid JSON.
pub fn rewrite_prompt(
	endpoint: &Endpoint,
	bearer: &str,
	text: &str,
	mode: RewriteMode,
	context: Option<&RewriteContext>,
) -> Result<RewriteResp, String> {
	#[derive(Serialize)]
	struct Body<'a> {
		text:    &'a str,
		mode:    &'a str,
		#[serde(skip_serializing_if = "Option::is_none")]
		context: Option<&'a RewriteContext>,
	}
	let raw = serde_json::to_vec(&Body { text, mode: mode.as_str(), context })
		.map_err(|e| format!("encode rewrite body: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/rewrite",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid rewrite JSON: {e}"))
}

/// Reports the final user-submitted text for a previous voice/rewrite entry
/// (`POST /v1/voice/feedback`) so passive glossary mining learns corrections.
///
/// # Errors
/// Returns an error if the request fails.
pub fn submit_voice_feedback(
	endpoint: &Endpoint,
	bearer: &str,
	id: &str,
	user_final: &str,
) -> Result<(), String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		id:         &'a str,
		user_final: &'a str,
	}
	let raw = serde_json::to_vec(&Body { id, user_final })
		.map_err(|e| format!("encode feedback body: {e}"))?;
	let _ = request(
		endpoint,
		"POST",
		"/v1/voice/feedback",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	Ok(())
}

// ── Ephemeral 60-second spatial temporal ring (/v1/ring/*) ──────────────────

/// One recalled item from the companion's RAM-only 60s spatial ring.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RingEntry {
	/// Unique entry ID.
	pub id:       String,
	/// Spatial slot (`"left"`, `"center"`, `"right"`, `"phone"`).
	#[serde(default)]
	pub slot:     String,
	/// Source identifier (`"terminal"`, `"banner"`, `"browser"`, `"android"`, ...).
	#[serde(default)]
	pub source:   String,
	/// Short human-readable title.
	#[serde(default)]
	pub title:    String,
	/// Snippet body text.
	#[serde(default)]
	pub text:     String,
	/// Age in seconds at response time.
	#[serde(default)]
	pub age_sec:  u64,
	/// Whether the toast/error already disappeared from view.
	#[serde(default)]
	pub vanished: bool,
	/// Optional monotonic epoch.
	#[serde(default)]
	pub epoch:    Option<u64>,
}

/// Request payload for `POST /v1/ring/push`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RingPushReq<'a> {
	/// Spatial slot (`"left"`, `"center"`, `"right"`, `"phone"`).
	pub slot:     &'a str,
	/// Source label (`"terminal"`, `"banner"`, `"pane"`, ...).
	pub source:   &'a str,
	/// Short title.
	pub title:    &'a str,
	/// Snippet body text.
	pub text:     &'a str,
	/// Whether this event already disappeared (e.g. faded banner).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub vanished: Option<bool>,
	/// Optional monotonic epoch.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub epoch:    Option<u64>,
}

/// Response from `POST /v1/ring/push`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RingPushResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:      bool,
	/// Assigned entry ID when stored.
	#[serde(default)]
	pub id:      Option<String>,
	/// Current live ring entry count.
	#[serde(default)]
	pub count:   usize,
	/// Non-empty (e.g. `"privacy"`) when dropped by the fail-closed privacy filter.
	#[serde(default)]
	pub skipped: Option<String>,
}

/// Response from `GET /v1/ring/recent`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RingRecentResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:      bool,
	/// Ring TTL in seconds (typically 60).
	#[serde(default)]
	pub ttl_sec: u64,
	/// Recent non-expired entries.
	#[serde(default)]
	pub entries: Vec<RingEntry>,
}

/// Response from `POST /v1/ring/query`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RingQueryResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:      bool,
	/// Best matching entry, if any.
	#[serde(default)]
	pub best:    Option<RingEntry>,
	/// Ranked matching entries.
	#[serde(default)]
	pub matches: Vec<RingEntry>,
}

/// Response from `POST /v1/ring/purge`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RingPurgeResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:     bool,
	/// Number of entries removed from RAM.
	#[serde(default)]
	pub purged: usize,
}

/// Pushes an ephemeral entry into the companion 60s RAM ring (`POST /v1/ring/push`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn ring_push(
	endpoint: &Endpoint,
	bearer: &str,
	req: &RingPushReq<'_>,
) -> Result<RingPushResp, String> {
	let raw = serde_json::to_vec(req).map_err(|e| format!("encode ring push: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/ring/push",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid ring push JSON: {e}"))
}

/// Fetches recent entries from the companion 60s RAM ring (`GET /v1/ring/recent`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn ring_recent(
	endpoint: &Endpoint,
	bearer: &str,
	limit: usize,
) -> Result<RingRecentResp, String> {
	let path = format!("/v1/ring/recent?limit={}", limit.clamp(1, 100));
	let body = request(endpoint, "GET", &path, Some(bearer), None, None, &[])?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid ring recent JSON: {e}"))
}

/// Queries the companion 60s spatial ring (`POST /v1/ring/query`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn ring_query(
	endpoint: &Endpoint,
	bearer: &str,
	query: &str,
	slot: Option<&str>,
) -> Result<RingQueryResp, String> {
	#[derive(Serialize)]
	struct Body<'a> {
		query: &'a str,
		#[serde(skip_serializing_if = "Option::is_none")]
		slot:  Option<&'a str>,
	}
	let raw = serde_json::to_vec(&Body { query, slot })
		.map_err(|e| format!("encode ring query: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/ring/query",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid ring query JSON: {e}"))
}

/// Immediately purges all entries from the companion 60s RAM ring (`POST /v1/ring/purge`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn ring_purge(endpoint: &Endpoint, bearer: &str) -> Result<RingPurgeResp, String> {
	let body = request(
		endpoint,
		"POST",
		"/v1/ring/purge",
		Some(bearer),
		None,
		Some("application/json"),
		b"{}",
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid ring purge JSON: {e}"))
}

// ── Phone ↔ PC Handoff (/v1/handoff*) ────────────────────────────────────────

/// Deserializes a JSON string, integer, or null into a `String` so callers
/// accepting either `"12345"` or `-10012345` for Telegram chat / pane / tab IDs
/// decode uniformly.
fn de_string_or_int<'de, D>(deserializer: D) -> Result<String, D::Error>
where
	D: serde::Deserializer<'de>,
{
	#[derive(Deserialize)]
	#[serde(untagged)]
	enum StringOrInt {
		Str(String),
		Int(i64),
		Uint(u64),
	}
	match Option::<StringOrInt>::deserialize(deserializer)? {
		Some(StringOrInt::Str(s)) => Ok(s),
		Some(StringOrInt::Int(v)) => Ok(v.to_string()),
		Some(StringOrInt::Uint(v)) => Ok(v.to_string()),
		None => Ok(String::new()),
	}
}

/// Sanitizes an attachment filename for HTTP `X-Filename` headers and local
/// staging: removes path separators, control bytes, and Unicode BiDi controls.
pub fn sanitize_attachment_name(name: &str) -> String {
	let leaf = name
		.rsplit(['/', '\\'])
		.next()
		.unwrap_or_default()
		.trim();
	let cleaned: String = leaf
		.chars()
		.filter(|&c| {
			!c.is_control()
				&& !matches!(
					c,
					'/' | '\\'
						| '\u{061C}'
						| '\u{200E}'
						| '\u{200F}'
						| '\u{202A}'..='\u{202E}'
						| '\u{2066}'..='\u{2069}'
				)
		})
		.take(160)
		.collect();
	let trimmed = cleaned.trim_matches('.');
	if trimmed.is_empty() {
		String::from("attachment.bin")
	} else {
		trimmed.to_owned()
	}
}

/// Telegram / external chat origin attached to a multimodal handoff bundle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffOrigin {
	/// Originating Telegram chat / peer ID (serialized as string, accepts int/str).
	#[serde(default, alias = "tgChatId", deserialize_with = "de_string_or_int")]
	pub tg_chat_id: String,
	/// Captured Telegram message IDs in selection order.
	#[serde(default, alias = "tgMsgIds")]
	pub tg_msg_ids: Vec<i64>,
	/// Optional `tg://` deep link back to the originating chat/message.
	#[serde(default, alias = "tgLink", skip_serializing_if = "Option::is_none")]
	pub tg_link:    Option<String>,
	/// Human-readable chat or peer title (e.g. `"Tech Malaky"`).
	#[serde(default, alias = "peerName", skip_serializing_if = "Option::is_none")]
	pub peer_name:  Option<String>,
	/// Whether content arrived from an external/untrusted chat peer.
	#[serde(default)]
	pub tainted:    bool,
	/// Optional stable bundle ID linking return drafts via `tern-objects`.
	#[serde(default, alias = "bundleId", skip_serializing_if = "Option::is_none")]
	pub bundle_id:  Option<String>,
}

/// Metadata describing one binary attachment uploaded to `tern-companion` tmpfs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentMeta {
	/// Zero-based index within the handoff item's attachment list.
	#[serde(default)]
	pub index:  usize,
	/// Sanitized filename (e.g. `"screenshot-1.png"`).
	#[serde(default)]
	pub name:   String,
	/// MIME content type (e.g. `"image/png"`).
	#[serde(default)]
	pub mime:   String,
	/// Exact byte length of the stored attachment.
	#[serde(default)]
	pub bytes:  usize,
	/// Lowercase 64-char SHA-256 hex digest.
	#[serde(default)]
	pub sha256: String,
}

/// One queued Phone / AyuGram ↔ PC handoff item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct HandoffItem {
	/// Unique item ID.
	#[serde(default)]
	pub id:              String,
	/// Target device (`"desktop"` or `"phone"`).
	#[serde(default)]
	pub target:          String,
	/// Kind (`"open_and_analyze"`, `"recall"`, `"note"`, `"url"`).
	#[serde(default)]
	pub kind:            String,
	/// Short display title.
	#[serde(default)]
	pub title:           String,
	/// Body text or snippet.
	#[serde(default)]
	pub text:            String,
	/// Optional web URL to open.
	#[serde(default)]
	pub url:             Option<String>,
	/// Optional prompt draft for Carly/agent.
	#[serde(default)]
	pub prompt:          Option<String>,
	/// Optional repository hint.
	#[serde(default)]
	pub repo:            Option<String>,
	/// Optional originating device name (legacy camelCase wire field).
	#[serde(default, rename = "sourceDevice", alias = "source_device")]
	pub source_device:   Option<String>,
	/// Optional client-supplied idempotency key for retry deduplication.
	#[serde(default, alias = "idempotencyKey")]
	pub idempotency_key: Option<String>,
	/// Optional originating producer (`"ayugram" | "android" | "desktop"`).
	#[serde(default)]
	pub source:          Option<String>,
	/// Requested placement mode (`"auto" | "pane" | "new_tab" | "split"`).
	#[serde(default, alias = "targetMode")]
	pub target_mode:     Option<String>,
	/// Optional preferred open pane ID (re-checked for busy-safety on delivery).
	#[serde(default, alias = "targetPaneId")]
	pub target_pane_id:  Option<String>,
	/// Optional preferred working directory path.
	#[serde(default, alias = "targetCwd")]
	pub target_cwd:      Option<String>,
	/// Preferred coding agent (`"agy" | "omp"`, defaults to `"agy"`).
	#[serde(default)]
	pub agent:           Option<String>,
	/// Whether the sender requested auto-submit (Desktop defaults to draft-only).
	#[serde(default, alias = "autoSubmit")]
	pub auto_submit:     bool,
	/// Optional originating chat/bundle provenance for return-draft binding.
	#[serde(default)]
	pub origin:          Option<HandoffOrigin>,
	/// Numeric literals locked for integrity verification (e.g. `["184 639", "150 000"]`).
	#[serde(default, alias = "lockedNumbers")]
	pub locked_numbers:  Vec<String>,
	/// Binary attachments stored on `tern-companion` tmpfs for this item.
	#[serde(default)]
	pub attachments:     Vec<AttachmentMeta>,
	/// Creation timestamp in Unix milliseconds.
	#[serde(default, rename = "createdAtMs", alias = "created_at_ms")]
	pub created_at_ms:   u64,
	/// Server-reported age in seconds when peeked.
	#[serde(default, rename = "ageSec", alias = "age_sec")]
	pub age_sec:         u64,
}

/// Legacy request payload for `POST /v1/handoff` (kept for backwards compatibility).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffPushReq<'a> {
	/// Target device (`"desktop"` or `"phone"`).
	pub target:        &'a str,
	/// Kind (`"open_and_analyze"`, `"recall"`, `"note"`, `"url"`).
	pub kind:          &'a str,
	/// Short title.
	pub title:         &'a str,
	/// Main text body.
	pub text:          &'a str,
	/// Optional URL.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub url:           Option<&'a str>,
	/// Optional prompt text.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub prompt:        Option<&'a str>,
	/// Optional repository ID.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub repo:          Option<&'a str>,
	/// Optional originating device label.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub source_device: Option<&'a str>,
}

/// Full v2 request payload for `POST /v1/handoff` with idempotency, routing,
/// and Telegram/mobile origin metadata.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PostHandoffReq {
	/// Target device (`"desktop"` or `"phone"`, server defaults `"desktop"`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub target:          Option<String>,
	/// Kind (`"open_and_analyze"`, `"recall"`, `"note"`, `"url"`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub kind:            Option<String>,
	/// Short title.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub title:           Option<String>,
	/// Main text body.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub text:            Option<String>,
	/// Optional URL.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub url:             Option<String>,
	/// Optional prompt text.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub prompt:          Option<String>,
	/// Optional repository hint.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub repo:            Option<String>,
	/// Optional originating device label.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub source_device:   Option<String>,
	/// Client-supplied idempotency key (15-min server dedup window).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub idempotency_key: Option<String>,
	/// Producer identifier (`"ayugram" | "android" | "desktop"`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub source:          Option<String>,
	/// Placement mode (`"auto" | "pane" | "new_tab" | "split"`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub target_mode:     Option<String>,
	/// Optional target pane ID.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub target_pane_id:  Option<String>,
	/// Optional target working directory.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub target_cwd:      Option<String>,
	/// Preferred agent (`"agy" | "omp"`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub agent:           Option<String>,
	/// Whether auto-submit was requested.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub auto_submit:     Option<bool>,
	/// Optional chat/bundle origin.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub origin:          Option<HandoffOrigin>,
	/// Numeric literals locked for integrity checks.
	#[serde(skip_serializing_if = "Vec::is_empty")]
	pub locked_numbers:  Vec<String>,
}

/// Response from legacy `POST /v1/handoff` (`handoff_push`).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffPushResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:           bool,
	/// Assigned handoff ID.
	#[serde(default)]
	pub id:           String,
	/// True when an existing item was returned via `idempotency_key`.
	#[serde(default)]
	pub deduplicated: bool,
}

/// Full v2 response from `POST /v1/handoff` (`post_handoff`).
#[derive(Clone, Debug, Default, Deserialize)]
pub struct PostHandoffResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:           bool,
	/// True when `idempotency_key` matched an existing item within the TTL.
	#[serde(default)]
	pub deduplicated: bool,
	/// Flattened handoff item view returned by the companion server.
	#[serde(flatten)]
	pub item:         HandoffItem,
}

/// Response from `POST /v1/handoff/{id}/attachments`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct AttachmentUploadResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:   bool,
	/// Metadata of the stored binary attachment.
	#[serde(flatten)]
	pub meta: AttachmentMeta,
}

/// Response from `GET /v1/handoff/pending`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HandoffPendingResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:    bool,
	/// Unacknowledged pending items for the requested target.
	#[serde(default)]
	pub items: Vec<HandoffItem>,
}

/// One live open tab/pane reported by `GET /v1/workspace/targets`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTabTarget {
	/// Tab identifier.
	#[serde(default, alias = "tabId", deserialize_with = "de_string_or_int")]
	pub tab_id:      String,
	/// Pane/block identifier.
	#[serde(default, alias = "paneId", deserialize_with = "de_string_or_int")]
	pub pane_id:     String,
	/// Current working directory of the pane.
	#[serde(default)]
	pub cwd:         String,
	/// Pane/tab display title.
	#[serde(default)]
	pub title:       String,
	/// True when the pane reports active work (`working` / `blocked`).
	#[serde(default)]
	pub working:     bool,
	/// True when the pane hosts a coding agent (`agy`, `omp`, etc.).
	#[serde(default, alias = "isAgent")]
	pub is_agent:    bool,
	/// Detected agent kind (`"agy"`, `"omp"`, or `None` for non-agents).
	#[serde(default, alias = "agentKind")]
	pub agent_kind:  Option<String>,
	/// Number of split panes in this tab.
	#[serde(default, alias = "splitCount")]
	pub split_count: usize,
}

/// One quick-launch directory entry reported by `GET /v1/workspace/targets`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickDirTarget {
	/// Absolute directory path on the host.
	#[serde(default)]
	pub path:      String,
	/// Compact human-readable label (e.g. `"~"`, `"p2p-frontend"`).
	#[serde(default)]
	pub label:     String,
	/// Origin kind (`"home"`, `"fish_mru"`, `"work"`, `"personal"`, etc.).
	#[serde(default)]
	pub kind:      String,
	/// Recency/priority ranking score.
	#[serde(default, alias = "mruScore")]
	pub mru_score: i64,
}

/// Live dynamic workspace targets returned by `GET /v1/workspace/targets`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceTargets {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:            bool,
	/// Open desktop tabs/panes from `tern inspect --json`.
	#[serde(default, alias = "openTabs")]
	pub open_tabs:     Vec<OpenTabTarget>,
	/// Ranked quick-launch directories (`~`, Fish MRU, auto-discovered repos).
	#[serde(default, alias = "quickDirs")]
	pub quick_dirs:    Vec<QuickDirTarget>,
	/// Learned `tg_chat_id -> cwd` affinity map.
	#[serde(default, alias = "chatAffinity")]
	pub chat_affinity: BTreeMap<String, String>,
}

/// Response from `POST /v1/workspace/affinity`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct WorkspaceAffinityResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:         bool,
	/// Recorded Telegram chat ID.
	#[serde(default, alias = "tgChatId", deserialize_with = "de_string_or_int")]
	pub tg_chat_id: String,
	/// Recorded working directory path.
	#[serde(default)]
	pub cwd:        String,
}

/// Enqueues a legacy Phone ↔ PC handoff item (`POST /v1/handoff`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn handoff_push(
	endpoint: &Endpoint,
	bearer: &str,
	req: &HandoffPushReq<'_>,
) -> Result<HandoffPushResp, String> {
	let raw = serde_json::to_vec(req).map_err(|e| format!("encode handoff push: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/handoff",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid handoff push JSON: {e}"))
}

/// Enqueues a multimodal v2 handoff item (`POST /v1/handoff`) with optional
/// `idempotency_key`, routing hints, and `origin`.
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn post_handoff(
	endpoint: &Endpoint,
	bearer: &str,
	req: &PostHandoffReq,
) -> Result<PostHandoffResp, String> {
	let raw = serde_json::to_vec(req).map_err(|e| format!("encode post handoff: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/handoff",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid post handoff JSON: {e}"))
}

/// Uploads one raw binary attachment to `POST /v1/handoff/{id}/attachments`.
///
/// # Errors
/// Returns an error if `bytes` exceeds [`MAX_RESP_BYTES`] (8 MiB), or on
/// transport, auth, or JSON failure.
pub fn upload_handoff_attachment(
	endpoint: &Endpoint,
	bearer: &str,
	id: &str,
	name: &str,
	mime: &str,
	bytes: &[u8],
) -> Result<AttachmentMeta, String> {
	if bytes.len() > MAX_RESP_BYTES {
		return Err(format!(
			"attachment exceeds 8 MiB limit ({} bytes)",
			bytes.len()
		));
	}
	let path = format!("/v1/handoff/{}/attachments", encode_query(id));
	let safe_name = sanitize_attachment_name(name);
	let clean_mime = mime.trim();
	let ct = if clean_mime.is_empty() || clean_mime.contains(['\r', '\n', '\0']) {
		"application/octet-stream"
	} else {
		clean_mime
	};
	let extra = [("X-Filename", safe_name.as_str())];
	let body = request_with_headers(
		endpoint,
		"POST",
		&path,
		Some(bearer),
		None,
		Some(ct),
		&extra,
		bytes,
	)?;
	let resp: AttachmentUploadResp =
		serde_json::from_slice(&body).map_err(|e| format!("invalid attachment upload JSON: {e}"))?;
	Ok(resp.meta)
}

/// Non-destructive peek of pending handoff items (`GET /v1/handoff/pending`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn fetch_pending_handoffs(
	endpoint: &Endpoint,
	bearer: &str,
	target: &str,
) -> Result<Vec<HandoffItem>, String> {
	handoff_pending(endpoint, bearer, target).map(|resp| resp.items)
}

/// Fetches unacknowledged handoff items for `target` (`"desktop"` or `"phone"`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn handoff_pending(
	endpoint: &Endpoint,
	bearer: &str,
	target: &str,
) -> Result<HandoffPendingResp, String> {
	let path = if target.trim().is_empty() {
		String::from("/v1/handoff/pending")
	} else {
		format!("/v1/handoff/pending?target={}", encode_query(target))
	};
	let body = request(endpoint, "GET", &path, Some(bearer), None, None, &[])?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid handoff pending JSON: {e}"))
}

/// Acknowledges a handoff item by ID (`POST /v1/handoff/{id}/ack`), clearing
/// its server queue slot and tmpfs attachments.
///
/// # Errors
/// Returns an error on transport or auth failure.
pub fn ack_handoff(endpoint: &Endpoint, bearer: &str, id: &str) -> Result<(), String> {
	handoff_ack(endpoint, bearer, id)
}

/// Acknowledges a handoff item by ID (`POST /v1/handoff/{id}/ack`).
///
/// # Errors
/// Returns an error on transport or auth failure.
pub fn handoff_ack(endpoint: &Endpoint, bearer: &str, id: &str) -> Result<(), String> {
	let path = format!("/v1/handoff/{}/ack", encode_query(id));
	let _ = request(
		endpoint,
		"POST",
		&path,
		Some(bearer),
		None,
		Some("application/json"),
		b"{}",
	)?;
	Ok(())
}

/// Downloads raw bytes for attachment `idx` of handoff `id`
/// (`GET /v1/handoff/{id}/attachments/{idx}`), enforcing [`MAX_RESP_BYTES`]
/// (8 MiB).
///
/// # Errors
/// Returns an error if the payload exceeds 8 MiB or on transport/auth failure.
pub fn download_handoff_attachment(
	endpoint: &Endpoint,
	bearer: &str,
	id: &str,
	idx: usize,
) -> Result<Vec<u8>, String> {
	let path = format!("/v1/handoff/{}/attachments/{idx}", encode_query(id));
	request(endpoint, "GET", &path, Some(bearer), None, None, &[])
}

/// Fetches live open tabs, quick directories (`~`, Fish MRU, discovered repos),
/// and learned chat-to-cwd affinity from `GET /v1/workspace/targets`.
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn fetch_workspace_targets(
	endpoint: &Endpoint,
	bearer: &str,
) -> Result<WorkspaceTargets, String> {
	let body = request(
		endpoint,
		"GET",
		"/v1/workspace/targets",
		Some(bearer),
		None,
		None,
		&[],
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid workspace targets JSON: {e}"))
}

/// Records learned `(tg_chat_id -> cwd)` workspace affinity via
/// `POST /v1/workspace/affinity`.
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn post_workspace_affinity(
	endpoint: &Endpoint,
	bearer: &str,
	tg_chat_id: &str,
	cwd: &str,
) -> Result<WorkspaceAffinityResp, String> {
	#[derive(Serialize)]
	struct Body<'a> {
		tg_chat_id: &'a str,
		cwd:        &'a str,
	}
	let raw = serde_json::to_vec(&Body { tg_chat_id, cwd })
		.map_err(|e| format!("encode workspace affinity: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/workspace/affinity",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid workspace affinity JSON: {e}"))
}

// ── Ghost Co-Pilot Desktop Agent Glance (/v1/agent/glance*) ──────────────────

/// Live state of an autonomous agent operating on Desktop `BrowserView`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGlance {
	/// Whether an agent browser session is currently active on Desktop.
	#[serde(default)]
	pub active:             bool,
	/// Page or task title.
	#[serde(default)]
	pub title:              String,
	/// Concise current step description (e.g. `"Проверяю оплату"`).
	#[serde(default)]
	pub step:               String,
	/// Optional target pane identifier/label.
	#[serde(default)]
	pub target_pane:        Option<String>,
	/// Optional concise preview text for the mobile check-in card.
	#[serde(default)]
	pub preview_text:       Option<String>,
	/// Active owner (`"agent"` or `"human"`).
	#[serde(default)]
	pub control:            String,
	/// True when the phone/user requested a control toggle or nudge.
	#[serde(default)]
	pub takeover_requested: bool,
	/// Optional one-shot nudge instruction from the user.
	#[serde(default)]
	pub nudge:              Option<String>,
}

/// Request payload for `POST /v1/agent/glance`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGlanceUpdate<'a> {
	/// Whether the agent session is active.
	pub active:       bool,
	/// Page or task title.
	pub title:        &'a str,
	/// Concise human-facing current step.
	pub step:         &'a str,
	/// Optional pane ID/name.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub target_pane:  Option<&'a str>,
	/// Optional preview line.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub preview_text: Option<&'a str>,
	/// Active controller (`"agent"` or `"human"`).
	pub control:      &'a str,
}

/// Response wrapper for `GET /v1/agent/glance` and `POST /v1/agent/glance`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGlanceResp {
	/// Confirmation flag.
	#[serde(default)]
	pub ok:     bool,
	/// Current glance state.
	#[serde(default)]
	pub glance: AgentGlance,
}

/// Request payload for `POST /v1/agent/glance/takeover`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGlanceTakeoverReq<'a> {
	/// Requested control state (`"human"` or `"agent"`).
	#[serde(skip_serializing_if = "Option::is_none")]
	pub control: Option<&'a str>,
	/// Optional nudge text for the active agent.
	#[serde(skip_serializing_if = "Option::is_none")]
	pub nudge:   Option<&'a str>,
}

/// Publishes Desktop Ghost Co-Pilot state (`POST /v1/agent/glance`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn agent_glance_update(
	endpoint: &Endpoint,
	bearer: &str,
	update: &AgentGlanceUpdate<'_>,
) -> Result<AgentGlanceResp, String> {
	let raw = serde_json::to_vec(update).map_err(|e| format!("encode glance update: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/agent/glance",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid glance update JSON: {e}"))
}

/// Fetches Desktop Ghost Co-Pilot state (`GET /v1/agent/glance`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn agent_glance_get(endpoint: &Endpoint, bearer: &str) -> Result<AgentGlanceResp, String> {
	let body = request(endpoint, "GET", "/v1/agent/glance", Some(bearer), None, None, &[])?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid glance JSON: {e}"))
}

/// Requests takeover/hand-back or sends a nudge (`POST /v1/agent/glance/takeover`).
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn agent_glance_takeover(
	endpoint: &Endpoint,
	bearer: &str,
	req: &AgentGlanceTakeoverReq<'_>,
) -> Result<AgentGlanceResp, String> {
	let raw = serde_json::to_vec(req).map_err(|e| format!("encode glance takeover: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/agent/glance/takeover",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid glance takeover JSON: {e}"))
}

/// Clears the one-shot takeover/nudge flag once Desktop consumes it
/// (`POST /v1/agent/glance/ack-takeover`).
///
/// # Errors
/// Returns an error on transport or auth failure.
pub fn agent_glance_ack_takeover(endpoint: &Endpoint, bearer: &str) -> Result<(), String> {
	let _ = request(
		endpoint,
		"POST",
		"/v1/agent/glance/ack-takeover",
		Some(bearer),
		None,
		Some("application/json"),
		b"{}",
	)?;
	Ok(())
}

/// Minimal percent-encoder for query parameters and path segments.
fn encode_query(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	for b in input.bytes() {
		if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
			out.push(b as char);
		} else {
			let _ = write!(out, "%{b:02X}");
		}
	}
	out
}

/// Claims a one-shot 6-digit pairing code while `tern-companion` is running
/// with `--pair`, enrolling this device's hardware ECDSA P-256 public key and
/// returning the Bearer token over Tern's encrypted QUIC tunnel.
///
/// # Errors
/// Returns an error if pairing is disabled, locked, expired, or the code is wrong.
pub fn pair_claim(
	endpoint: &Endpoint,
	code: &str,
	device_id: &str,
	public_key_spki_b64: &str,
) -> Result<PairClaimResp, String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		code:                &'a str,
		device_id:           &'a str,
		public_key_spki_b64: &'a str,
	}
	let raw = serde_json::to_vec(&Body { code, device_id, public_key_spki_b64 })
		.map_err(|e| format!("encode pair-claim body: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/auth/pair-claim",
		None,
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid pair-claim JSON: {e}"))
}

/// Registers this device's hardware ECDSA P-256 public key using the one-shot
/// pairing token.
///
/// # Errors
/// Returns an error if pairing is disabled, token is invalid, or key conflicts.
pub fn register_device(
	endpoint: &Endpoint,
	bearer: &str,
	pairing_token: &str,
	device_id: &str,
	public_key_spki_b64: &str,
) -> Result<(), String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		device_id:           &'a str,
		public_key_spki_b64: &'a str,
	}
	let raw = serde_json::to_vec(&Body { device_id, public_key_spki_b64 })
		.map_err(|e| format!("encode register body: {e}"))?;
	let _ = request(
		endpoint,
		"POST",
		"/v1/auth/register-device",
		Some(bearer),
		Some(pairing_token),
		Some("application/json"),
		&raw,
	)?;
	Ok(())
}

/// Requests a single-use 60 s biometric challenge and verifies the returned
/// canonical payload matches the locally composed `(nonce, action, target_id,
/// expected_head_sha)` before any biometric prompt is shown.
///
/// # Errors
/// Returns an error if the challenge fails or mismatches the intended action.
pub fn challenge(
	endpoint: &Endpoint,
	bearer: &str,
	device_id: &str,
	action: &str,
	target_id: &str,
	expected_head_sha: &str,
) -> Result<ChallengeResp, String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		device_id:         &'a str,
		action:            &'a str,
		target_id:         &'a str,
		expected_head_sha: &'a str,
	}
	let raw = serde_json::to_vec(&Body { device_id, action, target_id, expected_head_sha })
		.map_err(|e| format!("encode challenge: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/auth/challenge",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	let resp: ChallengeResp =
		serde_json::from_slice(&body).map_err(|e| format!("invalid challenge JSON: {e}"))?;
	let expected = format!("{}|{action}|{target_id}|{expected_head_sha}", resp.nonce);
	if resp.canonical_payload != expected {
		return Err(String::from("challenge canonicalPayload mismatch"));
	}
	Ok(resp)
}

/// Verify a fresh signature against the PC's enrolled key. This action is
/// separate from every mutation, even when testing a broken power pairing.
pub(super) fn check_device(
	endpoint: &Endpoint,
	creds: &Credentials,
	sign: impl FnOnce(&str) -> Result<String, String>,
) -> Result<(), String> {
	let device = &creds.device_id;
	let ch = challenge(endpoint, &creds.bearer, device, "device_check", device, SYSTEM_ZERO_SHA)?;
	let signature = sign(&ch.canonical_payload)?;
	let raw = serde_json::to_vec(&DeviceProof {
		device_id:         device,
		nonce:             &ch.nonce,
		expected_head_sha: SYSTEM_ZERO_SHA,
		signature_der_b64: &signature,
	})
	.map_err(|e| format!("encode device check: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/auth/verify-device",
		Some(&creds.bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	check_device_reply(&body, device)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceProof<'a> {
	device_id:         &'a str,
	nonce:             &'a str,
	expected_head_sha: &'a str,
	signature_der_b64: &'a str,
}

fn check_device_reply(body: &[u8], device: &str) -> Result<(), String> {
	#[derive(Deserialize)]
	#[serde(rename_all = "camelCase")]
	struct Verified<'a> {
		ok:        bool,
		device_id: &'a str,
	}
	let reply: Verified<'_> =
		serde_json::from_slice(body).map_err(|e| format!("invalid device check JSON: {e}"))?;
	if !reply.ok || reply.device_id != device {
		return Err(String::from("device check mismatch"));
	}
	Ok(())
}

/// Lists GitLab MRs for `repo`.
///
/// # Errors
/// Returns an error on GitLab or companion failure.
pub fn list_mrs(
	endpoint: &Endpoint,
	bearer: &str,
	repo: &str,
	state: &str,
) -> Result<Vec<MrSummary>, String> {
	let path = format!("/v1/gitlab/mrs?repo={repo}&state={state}");
	let body = request(endpoint, "GET", &path, Some(bearer), None, None, &[])?;
	let parsed: MrsResp =
		serde_json::from_slice(&body).map_err(|e| format!("invalid mrs JSON: {e}"))?;
	Ok(parsed.mrs)
}

/// Fetches unified diff for a GitLab MR.
///
/// # Errors
/// Returns an error on GitLab or companion failure.
pub fn mr_diff(
	endpoint: &Endpoint,
	bearer: &str,
	repo: &str,
	iid: u64,
) -> Result<MrDiffResp, String> {
	let path = format!("/v1/gitlab/mrs/{repo}/{iid}/diff");
	let body = request(endpoint, "GET", &path, Some(bearer), None, None, &[])?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid diff JSON: {e}"))
}

/// Executes a biometric-signed `POST /v1/gitlab/push-mr`.
///
/// # Errors
/// Returns an error on signature, worktree, or GitLab failure.
pub fn push_mr(
	endpoint: &Endpoint,
	bearer: &str,
	device_id: &str,
	nonce: &str,
	expected_head_sha: &str,
	signature_der_b64: &str,
	repo: &str,
	branch: &str,
) -> Result<PushMrResp, String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		device_id:         &'a str,
		nonce:             &'a str,
		expected_head_sha: &'a str,
		signature_der_b64: &'a str,
		repo:              &'a str,
		branch:            &'a str,
	}
	let raw = serde_json::to_vec(&Body {
		device_id,
		nonce,
		expected_head_sha,
		signature_der_b64,
		repo,
		branch,
	})
	.map_err(|e| format!("encode push-mr: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/gitlab/push-mr",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid push-mr JSON: {e}"))
}

/// Executes a biometric-signed `POST /v1/gitlab/mrs/:repo/:iid/merge`.
///
/// # Errors
/// Returns an error on signature, SHA, pipeline, or GitLab failure.
pub fn merge_mr(
	endpoint: &Endpoint,
	bearer: &str,
	device_id: &str,
	nonce: &str,
	expected_head_sha: &str,
	signature_der_b64: &str,
	repo: &str,
	iid: u64,
) -> Result<MergeResp, String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		device_id:         &'a str,
		nonce:             &'a str,
		expected_head_sha: &'a str,
		signature_der_b64: &'a str,
	}
	let raw = serde_json::to_vec(&Body {
		device_id,
		nonce,
		expected_head_sha,
		signature_der_b64,
	})
	.map_err(|e| format!("encode merge: {e}"))?;
	let path = format!("/v1/gitlab/mrs/{repo}/{iid}/merge");
	let body = request(
		endpoint,
		"POST",
		&path,
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid merge JSON: {e}"))
}

/// Executes a biometric-signed `POST /v1/gitlab/tags`.
///
/// # Errors
/// Returns an error on signature, ref, SHA, or GitLab failure.
pub fn create_tag(
	endpoint: &Endpoint,
	bearer: &str,
	device_id: &str,
	nonce: &str,
	expected_head_sha: &str,
	signature_der_b64: &str,
	repo: &str,
	tag_name: &str,
	ref_name: &str,
) -> Result<TagResp, String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		device_id:         &'a str,
		nonce:             &'a str,
		expected_head_sha: &'a str,
		signature_der_b64: &'a str,
		repo:              &'a str,
		tag_name:          &'a str,
		#[serde(rename = "ref")]
		ref_name:          &'a str,
	}
	let raw = serde_json::to_vec(&Body {
		device_id,
		nonce,
		expected_head_sha,
		signature_der_b64,
		repo,
		tag_name,
		ref_name,
	})
	.map_err(|e| format!("encode tag: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/gitlab/tags",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid tag JSON: {e}"))
}

/// Polls a GitLab pipeline and its jobs (`GET /v1/gitlab/pipelines/:repo/:id`).
///
/// # Errors
/// Returns an error on GitLab or companion failure.
pub fn pipeline_detail(
	endpoint: &Endpoint,
	bearer: &str,
	repo: &str,
	pipeline_id: u64,
) -> Result<PipelineDetailResp, String> {
	let path = format!("/v1/gitlab/pipelines/{repo}/{pipeline_id}");
	let body = request(endpoint, "GET", &path, Some(bearer), None, None, &[])?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid pipeline JSON: {e}"))
}

/// Executes a biometric-signed `POST /v1/gitlab/jobs/:repo/:id/play`.
///
/// # Errors
/// Returns an error on signature, job state, or GitLab failure.
pub fn play_job(
	endpoint: &Endpoint,
	bearer: &str,
	device_id: &str,
	nonce: &str,
	expected_head_sha: &str,
	signature_der_b64: &str,
	repo: &str,
	job_id: u64,
) -> Result<PlayJobResp, String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		device_id:         &'a str,
		nonce:             &'a str,
		expected_head_sha: &'a str,
		signature_der_b64: &'a str,
	}
	let raw = serde_json::to_vec(&Body {
		device_id,
		nonce,
		expected_head_sha,
		signature_der_b64,
	})
	.map_err(|e| format!("encode play job: {e}"))?;
	let path = format!("/v1/gitlab/jobs/{repo}/{job_id}/play");
	let body = request(
		endpoint,
		"POST",
		&path,
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid play job JSON: {e}"))
}

/// Fetches live host telemetry via `GET /v1/system/stats`.
///
/// # Errors
/// Returns an error on transport, auth, or JSON failure.
pub fn system_stats(endpoint: &Endpoint, bearer: &str) -> Result<SystemStats, String> {
	let body = request(endpoint, "GET", "/v1/system/stats", Some(bearer), None, None, &[])?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid system stats JSON: {e}"))
}

/// Toggles or sets host display power via `POST /v1/system/screen`.
///
/// # Errors
/// Returns an error on transport, auth, or host script failure.
pub fn system_screen(
	endpoint: &Endpoint,
	bearer: &str,
	state: &str,
	noise_mode: Option<&str>,
) -> Result<SystemScreenResp, String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		state:      &'a str,
		#[serde(skip_serializing_if = "Option::is_none")]
		noise_mode: Option<&'a str>,
	}
	let raw = serde_json::to_vec(&Body { state, noise_mode })
		.map_err(|e| format!("encode screen body: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/system/screen",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid screen JSON: {e}"))
}

/// Switches host Screen Off cooling/noise profile via `POST /v1/system/noise-mode`.
///
/// # Errors
/// Returns an error on transport, auth, or host script failure.
pub fn system_noise_mode(
	endpoint: &Endpoint,
	bearer: &str,
	mode: NoiseMode,
) -> Result<SystemNoiseResp, String> {
	#[derive(Serialize)]
	#[serde(rename_all = "camelCase")]
	struct Body<'a> {
		mode: &'a str,
	}
	let raw = serde_json::to_vec(&Body { mode: mode.as_str() })
		.map_err(|e| format!("encode noise-mode body: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/system/noise-mode",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	serde_json::from_slice(&body).map_err(|e| format!("invalid noise-mode JSON: {e}"))
}

#[derive(Serialize)]
struct PowerRequest<'a> {
	action: &'a str,
	#[serde(flatten)]
	proof:  DeviceProof<'a>,
}

/// Executes a biometric-signed host power action via `POST /v1/system/shutdown`.
///
/// # Errors
/// Returns an error on signature, auth, or host failure.
pub fn system_shutdown(
	endpoint: &Endpoint,
	bearer: &str,
	action: SystemPowerAction,
	device_id: &str,
	nonce: &str,
	expected_head_sha: &str,
	signature_der_b64: &str,
) -> Result<SystemShutdownResp, String> {
	let raw = serde_json::to_vec(&PowerRequest {
		action: action.as_str(),
		proof:  DeviceProof { device_id, nonce, expected_head_sha, signature_der_b64 },
	})
	.map_err(|e| format!("encode shutdown body: {e}"))?;
	let body = request(
		endpoint,
		"POST",
		"/v1/system/shutdown",
		Some(bearer),
		None,
		Some("application/json"),
		&raw,
	)?;
	let reply: SystemShutdownResp =
		serde_json::from_slice(&body).map_err(|e| format!("invalid shutdown JSON: {e}"))?;
	if !reply.ok || reply.action != action.as_str() {
		return Err(String::from("ПК не подтвердил запрошенную команду"));
	}
	Ok(reply)
}

/// Minimal HTTP/1.1 request over either a `PageProxy` (`CONNECT` tunnel) or
/// direct loopback TCP.
fn request(
	endpoint: &Endpoint,
	method: &str,
	path: &str,
	bearer: Option<&str>,
	pairing_token: Option<&str>,
	content_type: Option<&str>,
	body: &[u8],
) -> Result<Vec<u8>, String> {
	request_with_headers(
		endpoint,
		method,
		path,
		bearer,
		pairing_token,
		content_type,
		&[],
		body,
	)
}

#[allow(clippy::too_many_arguments)]
fn request_with_headers(
	endpoint: &Endpoint,
	method: &str,
	path: &str,
	bearer: Option<&str>,
	pairing_token: Option<&str>,
	content_type: Option<&str>,
	extra_headers: &[(&str, &str)],
	body: &[u8],
) -> Result<Vec<u8>, String> {
	let mut stream = connect(endpoint)?;
	let mut head = String::with_capacity(256);
	let _ = write!(
		head,
		"{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{COMPANION_PORT}\r\nConnection: close\r\n"
	);
	if let Some(tok) = bearer
		&& !tok.trim().is_empty()
	{
		let _ = write!(head, "Authorization: Bearer {}\r\n", tok.trim());
	}
	if let Some(pair) = pairing_token
		&& !pair.trim().is_empty()
	{
		let _ = write!(head, "X-Pairing-Token: {}\r\n", pair.trim());
	}
	if let Some(ct) = content_type {
		let _ = write!(head, "Content-Type: {ct}\r\n");
	}
	for (k, v) in extra_headers {
		if !k.contains(['\r', '\n', ':']) && !v.contains(['\r', '\n', '\0']) {
			let _ = write!(head, "{k}: {v}\r\n");
		}
	}
	if !body.is_empty() || method == "POST" {
		let _ = write!(head, "Content-Length: {}\r\n", body.len());
	}
	head.push_str("\r\n");

	stream
		.write_all(head.as_bytes())
		.map_err(|e| format!("write request head: {e}"))?;
	if !body.is_empty() {
		stream
			.write_all(body)
			.map_err(|e| format!("write request body: {e}"))?;
	}
	stream.flush().map_err(|e| format!("flush request: {e}"))?;

	let max_wire = MAX_RESP_BYTES + MAX_HEADER_BYTES;
	let mut raw = Vec::with_capacity(4096);
	let mut buf = [0u8; 8192];
	loop {
		match stream.read(&mut buf) {
			Ok(0) => break,
			Ok(n) => {
				if raw.len() + n > max_wire {
					return Err(String::from("companion response exceeded 8 MiB limit"));
				}
				raw.extend_from_slice(&buf[..n]);
			},
			Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
			Err(e) => return Err(format!("read response: {e}")),
		}
	}
	parse_http_response(&raw)
}

fn connect(endpoint: &Endpoint) -> Result<TcpStream, String> {
	match endpoint {
		Endpoint::Direct => {
			let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, COMPANION_PORT));
			let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
				.map_err(|e| format!("companion loopback connect failed: {e}"))?;
			let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
			let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
			Ok(stream)
		},
		Endpoint::Proxy(proxy) => {
			let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, proxy.port));
			let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
				.map_err(|e| format!("proxy connect failed: {e}"))?;
			let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
			let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
			let auth = STANDARD.encode(format!("{}:{}", proxy.user, proxy.password));
			let connect_req = format!(
				"CONNECT 127.0.0.1:{COMPANION_PORT} HTTP/1.1\r\nHost: 127.0.0.1:{COMPANION_PORT}\r\nProxy-Authorization: Basic {auth}\r\n\r\n"
			);
			stream
				.write_all(connect_req.as_bytes())
				.map_err(|e| format!("proxy CONNECT write failed: {e}"))?;
			let mut head = Vec::with_capacity(256);
			let mut b = [0u8; 1];
			loop {
				stream
					.read_exact(&mut b)
					.map_err(|e| format!("proxy CONNECT read failed: {e}"))?;
				head.push(b[0]);
				if head.len() >= 4 && &head[head.len() - 4..] == b"\r\n\r\n" {
					break;
				}
				if head.len() > 8192 {
					return Err(String::from("proxy CONNECT response too large"));
				}
			}
			let line = String::from_utf8_lossy(&head);
			let first = line.lines().next().unwrap_or_default();
			if !first.contains(" 200") {
				return Err(format!("QUIC tunnel refused: {first}"));
			}
			Ok(stream)
		},
	}
}

fn parse_http_response(raw: &[u8]) -> Result<Vec<u8>, String> {
	let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
		return Err(String::from("malformed HTTP response from companion"));
	};
	let head_str = String::from_utf8_lossy(&raw[..sep]);
	let status_line = head_str.lines().next().unwrap_or_default();
	let status: u16 = status_line
		.split_whitespace()
		.nth(1)
		.and_then(|s| s.parse().ok())
		.unwrap_or(0);
	let chunked = head_str.lines().any(|l| {
		l.to_ascii_lowercase().starts_with("transfer-encoding:")
			&& l.to_ascii_lowercase().contains("chunked")
	});
	let payload = &raw[sep + 4..];
	let body = if chunked {
		decode_chunked(payload)?
	} else {
		payload.to_vec()
	};
	if body.len() > MAX_RESP_BYTES {
		return Err(String::from("companion response exceeded 8 MiB limit"));
	}
	if (200..300).contains(&status) {
		Ok(body)
	} else {
		let code = serde_json::from_slice::<ErrorResp>(&body)
			.ok()
			.map(|e| e.error)
			.filter(|s| !s.is_empty())
			.unwrap_or_else(|| String::from_utf8_lossy(&body).trim().to_owned());
		Err(format!("HTTP {status}: {code}"))
	}
}

fn decode_chunked(mut src: &[u8]) -> Result<Vec<u8>, String> {
	let mut out = Vec::new();
	loop {
		let Some(crlf) = src.windows(2).position(|w| w == b"\r\n") else {
			break;
		};
		let len_str = std::str::from_utf8(&src[..crlf])
			.unwrap_or_default()
			.split(';')
			.next()
			.unwrap_or_default()
			.trim();
		let len = usize::from_str_radix(len_str, 16)
			.map_err(|e| format!("invalid chunk length '{len_str}': {e}"))?;
		src = &src[crlf + 2..];
		if len == 0 {
			break;
		}
		if src.len() < len {
			return Err(String::from("truncated chunked response"));
		}
		out.extend_from_slice(&src[..len]);
		src = &src[len..];
		if src.starts_with(b"\r\n") {
			src = &src[2..];
		}
	}
	Ok(out)
}

#[cfg(test)]
mod system_tests {
	use super::*;

	#[test]
	fn device_checks_never_borrow_a_different_hosts_legacy_token() {
		stencil_secrets::boot(stencil_window::Mode::Headless);
		let creds = Credentials { bearer: "test-token".into(), device_id: "phone-a".into() };
		creds.save().expect("legacy token");
		creds.save_for("pc-a").expect("paired host");
		assert!(Credentials::paired_for("pc-b").bearer.is_empty());
		assert!(Credentials::paired_for("").bearer.is_empty());
		assert_eq!(Credentials::paired_for("pc-a").bearer, creds.bearer);
		assert_eq!(Credentials::paired_for("pc-a").device_id, creds.device_id);
	}

	#[test]
	fn a_device_check_has_no_power_action_and_the_signed_fields_stay_flat() {
		let proof = DeviceProof {
			device_id:         "phone",
			nonce:             "once",
			expected_head_sha: SYSTEM_ZERO_SHA,
			signature_der_b64: "test",
		};
		let mut fields = serde_json::json!({
			"deviceId": "phone", "nonce": "once", "expectedHeadSha": SYSTEM_ZERO_SHA,
			"signatureDerB64": "test",
		});
		assert_eq!(serde_json::to_value(&proof).expect("check"), fields);
		fields["action"] = serde_json::json!("poweroff");
		let request = PowerRequest { action: SystemPowerAction::Poweroff.as_str(), proof };
		assert_eq!(serde_json::to_value(request).expect("shutdown"), fields);
	}

	#[test]
	fn device_check_requires_explicit_confirmation_for_the_paired_device() {
		assert!(check_device_reply(br#"{"ok":true,"deviceId":"phone"}"#, "phone").is_ok());
		for reply in [
			r#"{"ok":false,"deviceId":"phone"}"#,
			r#"{"ok":true,"deviceId":"other"}"#,
			r#"{"ok":true}"#,
		] {
			assert!(check_device_reply(reply.as_bytes(), "phone").is_err(), "{reply}");
		}
	}

	#[test]
	fn parses_system_stats_contract() {
		let json = r#"{
			"ok": true,
			"hostname": "owl",
			"uptimeSecs": 123456,
			"cpuPct": 18.4,
			"cpuTempC": 52.3,
			"gpuTempC": 44.0,
			"gpuPowerW": 28.5,
			"gpuUtilPct": 12,
			"gpuFanPct": 31,
			"nvmeTempC": 43.8,
			"ramUsedMib": 12480,
			"ramTotalMib": 31200,
			"ramPct": 40,
			"zramUsedMib": 3177,
			"powerProfile": "performance",
			"screenOn": true,
			"noiseMode": "whisper",
			"fans": [
				{"channel": 1, "role": "aio", "rpm": 1210, "pwmPct": 45, "enable": 5},
				{"channel": 3, "role": "case", "rpm": 960, "pwmPct": 40, "enable": 5},
				{"channel": 4, "role": "case", "rpm": 1150, "pwmPct": 32, "enable": 5},
				{"channel": 5, "role": "pump", "rpm": 2650, "pwmPct": 100, "enable": 5}
			],
			"activeAgents": 3
		}"#;
		let s: SystemStats = serde_json::from_str(json).expect("valid SystemStats");
		assert!(s.ok);
		assert_eq!(s.hostname, "owl");
		assert_eq!(s.uptime_secs, 123_456);
		assert_eq!(s.ram_pct, 40);
		assert_eq!(s.zram_used_mib, 3177);
		assert_eq!(s.power_profile.as_deref(), Some("performance"));
		assert!(s.screen_on);
		assert_eq!(NoiseMode::from_wire(&s.noise_mode), NoiseMode::Whisper);
		assert_eq!(s.fans.len(), 4);
		assert_eq!(s.fans[3].role, "pump");
		assert_eq!(s.active_agents, 3);
	}

	#[test]
	fn parses_nullable_stats_and_control_replies() {
		let minimal = r#"{
			"ok": true,
			"hostname": "owl",
			"uptimeSecs": 60,
			"cpuPct": 0.0,
			"cpuTempC": null,
			"gpuTempC": null,
			"gpuPowerW": null,
			"gpuUtilPct": null,
			"gpuFanPct": null,
			"nvmeTempC": null,
			"ramUsedMib": 1024,
			"ramTotalMib": 16384,
			"ramPct": 6,
			"zramUsedMib": 0,
			"powerProfile": null,
			"screenOn": false,
			"noiseMode": "quiet",
			"fans": [],
			"activeAgents": 0
		}"#;
		let s: SystemStats = serde_json::from_str(minimal).expect("nullable SystemStats");
		assert!(s.cpu_temp_c.is_none());
		assert!(s.gpu_temp_c.is_none());
		assert!(!s.screen_on);
		assert_eq!(NoiseMode::from_wire(&s.noise_mode), NoiseMode::Quiet);

		let scr: SystemScreenResp = serde_json::from_str(
			r#"{"ok":true,"requested":"off","screenOn":false,"noiseMode":"whisper"}"#,
		)
		.expect("screen resp");
		assert!(!scr.screen_on);
		assert_eq!(scr.requested, "off");

		let noise: SystemNoiseResp = serde_json::from_str(
			r#"{"ok":true,"noiseMode":"whisper","powerProfile":"power-saver"}"#,
		)
		.expect("noise resp");
		assert_eq!(noise.power_profile.as_deref(), Some("power-saver"));

		let sd: SystemShutdownResp =
			serde_json::from_str(r#"{"ok":true,"action":"poweroff","delaySecs":2}"#)
				.expect("shutdown resp");
		assert_eq!(sd.action, "poweroff");
		assert_eq!(sd.delay_secs, 2);
		assert_eq!(SYSTEM_ZERO_SHA.len(), 64);
		assert_eq!(SystemPowerAction::Poweroff.challenge_action(), "system_poweroff");
		assert_eq!(SystemPowerAction::Reboot.challenge_action(), "system_reboot");
	}

	#[test]
	fn parses_skydive_v2_wire_contracts() {
		let health: HealthResp = serde_json::from_str(
			r#"{"ok":true,"stt":{"ok":true,"model":"gigaam","loaded":true},"enhancerRoute":"gateway","ringAvailable":true,"handoffAvailable":true}"#,
		)
		.expect("health v2");
		assert_eq!(health.enhancer_route.as_deref(), Some("gateway"));
		assert!(health.ring_available);
		assert!(health.handoff_available);

		let stt: SttResp = serde_json::from_str(
			r#"{"text":"поправь баг","noSpeech":false,"durationMs":900,"inferenceMs":120,"historyId":"h-1","epoch":7}"#,
		)
		.expect("stt v2");
		assert_eq!(stt.history_id.as_deref(), Some("h-1"));
		assert_eq!(stt.epoch, Some(7));

		let rw: RewriteResp = serde_json::from_str(
			r#"{"text":"Исправь ошибку","changed":true,"latencyMs":180,"route":"gateway","historyId":"h-2"}"#,
		)
		.expect("rewrite v2");
		assert_eq!(rw.route.as_deref(), Some("gateway"));
		assert_eq!(rw.history_id.as_deref(), Some("h-2"));

		let ctx = RewriteContext {
			repo: Some(String::from("tern")),
			cwd: Some(String::from("/tmp/tern")),
			branch: Some(String::from("feat/skydive-tern")),
			harness: Some(String::from("omp")),
			pane_title: Some(String::from("dev")),
			recent_summary: Some(String::from("error in webhook.ts:84")),
			mode: Some(String::from("code_prompt")),
			vanished_context: None,
		};
		let ctx_json = serde_json::to_string(&ctx).expect("serialize context");
		assert!(ctx_json.contains(r#""recentSummary":"error in webhook.ts:84""#));
		assert!(ctx_json.contains(r#""mode":"code_prompt""#));
		assert!(!ctx_json.contains("vanishedContext"));

		let ring: RingRecentResp = serde_json::from_str(
			r#"{"ok":true,"ttlSec":60,"entries":[{"id":"r1","slot":"left","source":"terminal","title":"Сборка прервана","text":"TypeError","ageSec":14,"vanished":true,"epoch":3}]}"#,
		)
		.expect("ring recent");
		assert_eq!(ring.ttl_sec, 60);
		assert_eq!(ring.entries.len(), 1);
		assert_eq!(ring.entries[0].slot, "left");
		assert!(ring.entries[0].vanished);

		let handoff: HandoffPendingResp = serde_json::from_str(
			r#"{"ok":true,"items":[{"id":"ho-1","target":"desktop","kind":"open_and_analyze","title":"PR #42","text":"check diff","url":"https://example.com","prompt":"Разбери PR","repo":"tern","sourceDevice":"poco"}]}"#,
		)
		.expect("handoff pending");
		assert_eq!(handoff.items.len(), 1);
		assert_eq!(handoff.items[0].source_device.as_deref(), Some("poco"));

		let glance: AgentGlanceResp = serde_json::from_str(
			r#"{"ok":true,"glance":{"active":true,"title":"Тестовая оплата","step":"Проверяю оплату","targetPane":"pane-2","previewText":"4 900 ₽","control":"agent","takeoverRequested":true,"nudge":"Нажми кнопку ниже"}}"#,
		)
		.expect("agent glance");
		assert!(glance.glance.active);
		assert!(glance.glance.takeover_requested);
		assert_eq!(glance.glance.nudge.as_deref(), Some("Нажми кнопку ниже"));
		assert_eq!(encode_query("feat/skydive tern"), "feat%2Fskydive%20tern");
	}

	#[test]
	fn parses_closed_loop_handoff_and_workspace_contracts() {
		let pending: HandoffPendingResp = serde_json::from_str(
			r#"{
				"ok": true,
				"items": [{
					"id": "ho-42",
					"target": "desktop",
					"kind": "open_and_analyze",
					"title": "Tech Malaky · 15 сообщ.",
					"text": "150 000 != 185 000",
					"repo": "p2p-frontend",
					"sourceDevice": "owl",
					"createdAtMs": 1798200000000,
					"ageSec": 4,
					"idempotency_key": "idem-99",
					"source": "ayugram",
					"target_mode": "auto",
					"target_cwd": "/home/q/dev/work/psc/frontend/p2p-frontend",
					"agent": "agy",
					"auto_submit": false,
					"locked_numbers": ["184 639", "150 000"],
					"origin": {
						"tg_chat_id": -1001987654321,
						"tg_msg_ids": [101, 102, 103],
						"tg_link": "tg://openmessage?chat_id=1987654321&message_id=103",
						"peer_name": "Tech Malaky",
						"tainted": true,
						"bundle_id": "bnd-123"
					},
					"attachments": [
						{"index": 0, "name": "card.png", "mime": "image/png", "bytes": 42000, "sha256": "deadbeef"}
					]
				}]
			}"#,
		)
		.expect("handoff v2");
		assert_eq!(pending.items.len(), 1);
		let item = &pending.items[0];
		assert_eq!(item.id, "ho-42");
		assert_eq!(item.source.as_deref(), Some("ayugram"));
		assert_eq!(item.idempotency_key.as_deref(), Some("idem-99"));
		assert_eq!(item.locked_numbers, vec!["184 639", "150 000"]);
		assert_eq!(item.attachments.len(), 1);
		assert_eq!(item.attachments[0].mime, "image/png");
		let origin = item.origin.as_ref().expect("origin");
		assert_eq!(origin.tg_chat_id, "-1001987654321");
		assert_eq!(origin.tg_msg_ids, vec![101, 102, 103]);
		assert!(origin.tainted);
		assert_eq!(origin.bundle_id.as_deref(), Some("bnd-123"));

		let post_resp: PostHandoffResp = serde_json::from_str(
			r#"{"ok":true,"deduplicated":true,"id":"ho-42","target":"desktop","kind":"open_and_analyze","title":"t","text":"body","attachments":[]}"#,
		)
		.expect("post resp");
		assert!(post_resp.ok);
		assert!(post_resp.deduplicated);
		assert_eq!(post_resp.item.id, "ho-42");

		let upload_resp: AttachmentUploadResp = serde_json::from_str(
			r#"{"ok":true,"index":0,"name":"shot.png","mime":"image/png","bytes":128,"sha256":"0000"}"#,
		)
		.expect("upload resp");
		assert!(upload_resp.ok);
		assert_eq!(upload_resp.meta.name, "shot.png");

		let targets: WorkspaceTargets = serde_json::from_str(
			r#"{
				"ok": true,
				"open_tabs": [
					{"tab_id":"10","pane_id":"20","cwd":"/home/q","title":"~ · 2 panes","working":true,"is_agent":true,"agent_kind":"agy","split_count":2}
				],
				"quick_dirs": [
					{"path":"/home/q","label":"~","kind":"home","mru_score":100}
				],
				"chat_affinity": {"-1001987654321":"/home/q/dev/work/psc/frontend/p2p-frontend"}
			}"#,
		)
		.expect("workspace targets");
		assert_eq!(targets.open_tabs.len(), 1);
		assert_eq!(targets.open_tabs[0].agent_kind.as_deref(), Some("agy"));
		assert_eq!(targets.open_tabs[0].split_count, 2);
		assert_eq!(targets.quick_dirs[0].label, "~");
		assert_eq!(
			targets.chat_affinity.get("-1001987654321").map(String::as_str),
			Some("/home/q/dev/work/psc/frontend/p2p-frontend")
		);

		let aff: WorkspaceAffinityResp = serde_json::from_str(
			r#"{"ok":true,"tg_chat_id":"-1001","cwd":"/home/q"}"#,
		)
		.expect("affinity resp");
		assert!(aff.ok);
		assert_eq!(aff.tg_chat_id, "-1001");

		assert_eq!(sanitize_attachment_name("../../evil/\u{202E}gpj.exe\r\n"), "gpj.exe");
		assert_eq!(sanitize_attachment_name("..."), "attachment.bin");

		// 8 MiB payload cap enforced in parse_http_response.
		let mut over = b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
		over.resize(over.len() + MAX_RESP_BYTES + 1, b'a');
		assert!(parse_http_response(&over).is_err());

		let mut exact = b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
		exact.resize(exact.len() + MAX_RESP_BYTES, b'b');
		assert_eq!(parse_http_response(&exact).expect("exact 8 MiB ok").len(), MAX_RESP_BYTES);
	}
}
