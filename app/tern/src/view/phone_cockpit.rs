//! Native mobile Agent launcher, GitLab Release Gate, and Companion setup
//! sheets (dissolved directly into Tern's `+ → Agent`, `Git`, and `Settings`).
//!
//! - **`open_new_agent`** (`+ → Agent`, `tern://voice`, `tern://cockpit`):
//!   pick project & worktree by stable `(host, repo_id, canonical_path)`,
//!   choose `omp`, `agy`, or `Carly`, dictate via the unified
//!   [`super::phone_voice`] GigaAM bar or type a prompt, and launch on PC.
//! - **`open_gitlab`** (`+ → GitLab · MR и релиз` and native Git actions):
//!   auto-refreshes worktrees & open MRs, guards `dirty` worktrees BEFORE
//!   biometrics (routing straight to native Git to commit), opens changed files
//!   natively with LSP highlighting, and signs `push-mr` → `merge` (to `dev`)
//!   → `create_tag` → `play_job` with hardware Android Keystore ECDSA P-256.
//! - **`open_setup`** (`Settings → Connections → Companion и биометрия` and
//!   `tern://cockpit-pair?code=…`): host-scoped Bearer + one-shot 6-digit
//!   pairing claim + biometric self-test.

use std::path::PathBuf;

use stencil_git::repos::Place;
use stencil_kit::{ToastLevel, toast_level};
use stencil_ui::{
	NodeId, TimerId,
	css::{Property as P, Transform},
	ui,
};
use tern_icons::Icon;

use super::{
	Tern,
	companion::{
		self, Credentials, Endpoint, HealthResp, MergeResp, MrDiffResp, MrSummary,
		PipelineDetailResp, ProjectInfo, TagResp, WorktreeInfo,
	},
	file::{FileRef, Open, Where},
	phone,
	phone_sheet::{self, Detent, Row, Spec},
	phone_voice,
	touch::{self, Haptic},
};
use crate::{
	session::hosts::HostId,
	settings::AgentPlacement,
};

/// Stylesheet loaded into our native phone sheets via `Spec::skins(&[SHEET])`.
pub(super) const SHEET: stencil_ui::Sheet =
	stencil_ui::sheet!("../../styles/phone-cockpit.css", effects);

enum Reply {
	Health {
		host: HostId,
		res:  Result<HealthResp, String>,
	},
	Projects {
		host: HostId,
		seq:  u64,
		res:  Result<Vec<ProjectInfo>, String>,
	},
	WorkspaceTargets {
		host: HostId,
		seq:  u64,
		res:  Result<companion::WorkspaceTargets, String>,
	},
	Registered {
		host: HostId,
		res:  Result<String, String>,
	},
	PairClaimed {
		host: HostId,
		res:  Result<companion::PairClaimResp, String>,
	},
	SignatureChecked {
		host: HostId,
		seq:  u64,
		res:  Result<(), String>,
	},
	Mrs {
		host: HostId,
		repo: String,
		res:  Result<Vec<MrSummary>, String>,
	},
	Diff {
		repo: String,
		iid:  u64,
		res:  Result<MrDiffResp, String>,
	},
	Pushed(Result<companion::PushMrResp, String>),
	Merged {
		repo: String,
		iid:  u64,
		res:  Result<MergeResp, String>,
	},
	Tagged(Result<TagResp, String>),
	Pipeline(Result<PipelineDetailResp, String>),
	Played {
		repo:        String,
		pipeline_id: u64,
		res:         Result<companion::PlayJobResp, String>,
	},
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AgentKind {
	Omp,
	#[default]
	Agy,
	Carly,
}

/// One quick-launch directory chip (`~`, Fish MRU, or discovered primary repo; never `.worktrees/*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QuickDirOption {
	pub path:  String,
	pub label: String,
	pub kind:  String,
}

/// One 1-tap mobile steering preset (`> A/B/C` quote-replies and short steers; never `Always Allow`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SteerChip {
	label:   &'static str,
	payload: &'static str,
	primary: bool,
}

const QUOTE_STEER_CHIPS: &[SteerChip] = &[
	SteerChip { label: "> A", payload: "> A", primary: false },
	SteerChip { label: "> B", payload: "> B", primary: false },
	SteerChip { label: "> C", payload: "> C", primary: false },
	SteerChip { label: "> C · этот делай", payload: "> C\nэтот делай", primary: true },
];

const SHORT_STEER_CHIPS: &[SteerChip] = &[
	SteerChip { label: "Финализируй", payload: "финализируй", primary: false },
	SteerChip { label: "Ребейз", payload: "сделай ребейз на актуальную базу", primary: false },
	SteerChip { label: "Тесты", payload: "прогони тесты и проверь результат", primary: false },
	SteerChip { label: "Смержил", payload: "смержил", primary: false },
];

/// The command a mobile chat block runs for ACP agent `id`.
///
/// The desktop catalog (`crate::agents`) is `cfg(desktop)`, while phones and
/// the web build this view: keep the same `tern acp <id>` command here.
pub(super) fn acp_command(id: &str) -> String {
	stencil_i18n::tr!("cli.agents.tern_acp", id = stencil_i18n::Arg::display(&id))
}

/// Returns whether `path` refers to the user's home directory (`~`, `known_home`,
/// or a standard two-segment Linux/macOS home `/home/<user>` / `/Users/<user>`).
pub(super) fn is_home_dir(path: &std::path::Path, known_home: Option<&str>) -> bool {
	let raw = path.to_string_lossy();
	let norm = raw.trim_end_matches('/');
	if norm == "~" {
		return true;
	}
	if let Some(home) = known_home
		&& !home.is_empty()
		&& norm == home.trim_end_matches('/')
	{
		return true;
	}
	for prefix in ["/home/", "/Users/"] {
		if let Some(rest) = norm.strip_prefix(prefix)
			&& !rest.is_empty()
			&& !rest.contains('/')
		{
			return true;
		}
	}
	false
}

/// Returns whether `path` points inside a `.worktrees` directory that should be
/// hidden from primary launch chips.
pub(super) fn is_worktree_path(path: &str) -> bool {
	path.contains("/.worktrees/") || path.ends_with("/.worktrees")
}

/// Best-effort remote Desktop `$HOME` inference from cached workspace targets,
/// live session panes on the active host, or local `$HOME` on desktop.
pub(super) fn infer_host_home(app: &Tern) -> Option<PathBuf> {
	if let Some(home) = app
		.phone_ui
		.cockpit
		.quick_dirs
		.iter()
		.find(|d| d.kind == "home" || d.label == "~")
	{
		return Some(PathBuf::from(&home.path));
	}
	for pane in &app.session.panes {
		let s = pane.dir.path.to_string_lossy();
		for prefix in ["/home/", "/Users/"] {
			if let Some(rest) = s.strip_prefix(prefix)
				&& let Some(user) = rest.split('/').next()
				&& !user.is_empty()
			{
				return Some(PathBuf::from(format!("{prefix}{user}")));
			}
		}
	}
	#[cfg(not(target_os = "android"))]
	if let Some(home) = std::env::var_os("HOME") {
		return Some(PathBuf::from(home));
	}
	None
}

pub(super) fn short_dir_label(path: &str, known_home: Option<&str>) -> String {
	if is_home_dir(std::path::Path::new(path), known_home) {
		return String::from("~");
	}
	let norm = path.trim_end_matches('/');
	norm.rsplit('/')
		.next()
		.filter(|s| !s.is_empty())
		.unwrap_or("~")
		.to_owned()
}

/// Builds the exact shell/agent command for `agent` in `cwd`, passing
/// `--allow-home` for `omp` when launched in `~` so `omp` never jumps to `/tmp`.
pub(super) fn agent_command_for_dir(
	agent_id: &str,
	cwd: &std::path::Path,
	known_home: Option<&str>,
) -> String {
	match agent_id {
		"omp" => {
			if is_home_dir(cwd, known_home) {
				String::from("omp --allow-home")
			} else {
				String::from("omp")
			}
		},
		"carly" => String::from("carly"),
		_ => acp_command("agy"),
	}
}

impl AgentKind {
	#[cfg(test)]
	fn command(self) -> String {
		self.command_for_dir(std::path::Path::new("/tmp/project"), None)
	}

	fn command_for_dir(self, cwd: &std::path::Path, known_home: Option<&str>) -> String {
		match self {
			Self::Omp => agent_command_for_dir("omp", cwd, known_home),
			Self::Agy => agent_command_for_dir("agy", cwd, known_home),
			Self::Carly => String::from("carly"),
		}
	}

	const fn label(self) -> &'static str {
		match self {
			Self::Omp => "omp",
			Self::Agy => "agy",
			Self::Carly => "Carly",
		}
	}
}

/// Companion-backed mobile sheet state held on [`super::PhoneUi`].
#[derive(Default)]
pub struct Cockpit {
	open:                   bool,
	host:                   Option<HostId>,
	projects_gen:           u64,
	targets_gen:            u64,
	signature_gen:          u64,
	health:                 Option<Result<HealthResp, String>>,
	projects:               Vec<ProjectInfo>,
	projects_err:           Option<String>,
	quick_dirs:             Vec<QuickDirOption>,
	remote_open_tabs:       Vec<companion::OpenTabTarget>,
	// Stable selection by identity (never fragile usize indices)
	selected_repo_id:       Option<String>,
	selected_worktree_path: Option<String>,
	selected_cwd:           Option<String>,
	selected_target_pane:   Option<u64>,
	placement_in_tab:       bool,
	agent:                  AgentKind,
	prompt_draft:           String,
	prompt_node:            Option<NodeId>,
	steer_draft:            String,
	steer_input_node:       Option<NodeId>,
	status_line:            Option<String>,
	// Setup form nodes
	pair_stage_node:        Option<NodeId>,
	pair_dial_node:         Option<NodeId>,
	pair_slots:             [Option<NodeId>; 6],
	pair_code_node:         Option<NodeId>,
	bearer_node:            Option<NodeId>,
	pairing_node:           Option<NodeId>,
	device_node:            Option<NodeId>,
	// GitLab state
	gitlab_repo:            Option<String>,
	mrs:                    Vec<MrSummary>,
	mrs_err:                Option<String>,
	active_mr:              Option<MrSummary>,
	active_diff:            Option<MrDiffResp>,
	last_merge:             Option<MergeResp>,
	tag_input_node:         Option<NodeId>,
	tag_draft:              String,
	active_pipeline:        Option<PipelineDetailResp>,
	// Live page slots for safe in-place refresh (setup page is never wiped mid-edit)
	session_page:           Option<NodeId>,
	steer_page:             Option<NodeId>,
	gitlab_page:            Option<NodeId>,
	mr_page:                Option<NodeId>,
	pipeline_page:          Option<NodeId>,
	// Setup toggle rows updated in place so typing into the vault form is never wiped
	#[cfg(target_os = "android")]
	setup_lock_row:         Option<NodeId>,
	#[cfg(target_os = "android")]
	setup_overlay_row:      Option<NodeId>,
	#[cfg(target_os = "android")]
	setup_toggle_stamp:     Option<(bool, bool, bool)>,
	// Background channel + UI poll timer
	rx:                     Option<flume::Receiver<Reply>>,
	tx:                     Option<flume::Sender<Reply>>,
	poll_timer:             Option<TimerId>,
}

impl Cockpit {
	fn invalidate_signature(&mut self) {
		self.signature_gen = self.signature_gen.wrapping_add(1);
		self.status_line = None;
	}

	pub(super) fn repo_id_for_path(&self, path: &std::path::Path) -> Option<String> {
		let norm = path.to_string_lossy();
		let norm = norm.trim_end_matches('/');
		self.projects.iter().find_map(|p| {
			let root = p.path.trim_end_matches('/');
			let hit = (!root.is_empty() && (norm == root || norm.starts_with(&format!("{root}/"))))
				|| p.worktrees.iter().any(|w| {
					let wp = w.path.trim_end_matches('/');
					!wp.is_empty() && (norm == wp || norm.starts_with(&format!("{wp}/")))
				});
			hit.then(|| p.id.clone())
		})
	}

	#[cfg(target_os = "android")]
	pub(super) fn cached_quick_dirs(&self) -> &[QuickDirOption] {
		&self.quick_dirs
	}

	pub(super) fn is_prompt(&self, node: NodeId) -> bool {
		self.prompt_node == Some(node)
	}

	pub(super) fn voice_context(&self, node: NodeId) -> Option<companion::RewriteContext> {
		if !self.is_prompt(node) {
			return None;
		}
		Some(companion::RewriteContext {
			repo:             self.selected_repo_id.clone(),
			cwd:              self
				.selected_cwd
				.clone()
				.or_else(|| self.selected_worktree_path.clone()),
			branch:           None,
			harness:          Some(self.agent.label().to_lowercase()),
			pane_title:       None,
			recent_summary:   None,
			mode:             None,
			vanished_context: None,
		})
	}
}

/// Handles `tern://cockpit`, `tern://voice`, and `tern://cockpit-pair?code=…`
/// deep links (including Android Quick Settings Tile launches).
pub fn open_url(app: &mut Tern, url: &str) -> bool {
	let trimmed = url.trim();
	let (raw_base, raw_query) = trimmed.split_once('?').unwrap_or((trimmed, ""));
	let base = raw_base.to_ascii_lowercase();
	let base = base.trim_end_matches('/');
	if base == "tern://cockpit" {
		open_new_agent(app, false);
		return true;
	}
	if base == "tern://voice" {
		open_new_agent(app, true);
		return true;
	}
	if base == "tern://steer" {
		open_steer(app);
		return true;
	}
	if base == "tern://gitlab" {
		let mut repo = None;
		for pair in raw_query.split('&') {
			if let Some((k, v)) = pair.split_once('=')
				&& k == "repo"
				&& !v.trim().is_empty()
			{
				repo = Some(v.trim().to_owned());
			}
		}
		open_gitlab(app, repo);
		return true;
	}
	if base == "tern://cockpit-pair" {
		let mut code = String::new();
		let mut device = None;
		for pair in raw_query.split('&') {
			if let Some((k, v)) = pair.split_once('=') {
				match k {
					"code" => code = v.trim().to_owned(),
					"device" if !v.trim().is_empty() => device = Some(v.trim().to_owned()),
					_ => {},
				}
			}
		}
		open_setup(app);
		if !code.is_empty() {
			claim_pairing_code_direct(app, code, device);
		}
		return true;
	}
	false
}

/// Compatibility entry point forwarding directly to [`open_new_agent`].
pub fn open(app: &mut Tern, start_voice: bool) {
	open_new_agent(app, start_voice);
}

/// Opens the native **Новый агент** sheet (`+ → Agent` or Quick Settings Tile).
pub fn open_new_agent(app: &mut Tern, auto_voice: bool) {
	open_new_agent_at(app, None, false, auto_voice);
}

/// Opens the native **Новый агент** sheet pre-configured with the folder `dir`
/// (including `~`) and `NewTab` / `Split` (`in_tab`) choice from `+ → Agent`.
pub fn open_new_agent_at(
	app: &mut Tern,
	dir: Option<PathBuf>,
	in_tab: bool,
	auto_voice: bool,
) {
	if !phone::on(app) {
		return;
	}
	begin_sheet_session(app);
	app.phone_ui.cockpit.placement_in_tab = in_tab;
	app.phone_ui.cockpit.selected_target_pane = None;
	if let Some(d) = dir.filter(|p| !p.as_os_str().is_empty()) {
		let s = d.to_string_lossy().into_owned();
		app.phone_ui.cockpit.selected_cwd = Some(s);
	} else if app.phone_ui.cockpit.selected_cwd.is_none() {
		let fallback = infer_host_home(app).unwrap_or_else(|| app.session.start_dir());
		if !fallback.as_os_str().is_empty() {
			app.phone_ui.cockpit.selected_cwd = Some(fallback.to_string_lossy().into_owned());
		}
	}
	rebuild_quick_dirs_from_session(app);
	refresh_workspace_targets(app);
	refresh_projects(app);
	let host_label = current_host_label(app);
	phone_sheet::open(
		app,
		Spec::new("Новый агент")
			.sub(host_label)
			.class("ck-sheet")
			.skins(&[SHEET])
			.at(Detent::Large),
		|app, parts| {
			app.phone_ui.cockpit.session_page = Some(parts.page);
			render_new_session(app, parts.page);
			phone_sheet::on_leave(app, |app| {
				on_sheet_closed(app);
			});
		},
	);
	if auto_voice && let Some(node) = app.phone_ui.cockpit.prompt_node {
		phone_voice::toggle_for_input(app, node);
	}
}

/// Opens the 1-tap mobile Steering sheet (`> A`, `> B`, `> C`, short steers)
/// for the focused (or chosen) Desktop agent pane. Never offers `Always Allow`.
pub fn open_steer(app: &mut Tern) {
	if !phone::on(app) {
		return;
	}
	begin_sheet_session(app);
	let host_label = current_host_label(app);
	phone_sheet::open(
		app,
		Spec::new("Быстрый ответ агенту")
			.sub(host_label)
			.class("ck-sheet")
			.skins(&[SHEET])
			.at(Detent::Medium),
		|app, parts| {
			app.phone_ui.cockpit.steer_page = Some(parts.page);
			render_steer_page(app, parts.page);
			phone_sheet::on_leave(app, |app| {
				on_sheet_closed(app);
			});
		},
	);
}

/// Opens the native **GitLab · MR и релиз** sheet directly (from `+` or Git).
pub fn open_gitlab(app: &mut Tern, repo_hint: Option<String>) {
	if !phone::on(app) {
		return;
	}
	begin_sheet_session(app);
	if let Some(hint) = repo_hint
		&& !hint.is_empty()
	{
		// Match either exact repo id or folder basename.
		let matched = app
			.phone_ui
			.cockpit
			.projects
			.iter()
			.find(|p| {
				p.forge == "gitlab"
					&& (p.id == hint
						|| PathBuf::from(&p.path)
							.file_name()
							.is_some_and(|n| n.to_string_lossy() == hint))
			})
			.map(|p| p.id.clone());
		if let Some(id) = matched {
			app.phone_ui.cockpit.gitlab_repo = Some(id);
		}
	}
	refresh_projects(app);
	if let Some(repo) = app.phone_ui.cockpit.gitlab_repo.clone() {
		fetch_mrs(app, repo);
	}
	let host_label = current_host_label(app);
	phone_sheet::open(
		app,
		Spec::new("GitLab · MR и релиз")
			.sub(host_label)
			.class("ck-sheet")
			.skins(&[SHEET])
			.at(Detent::Large),
		|app, parts| {
			app.phone_ui.cockpit.gitlab_page = Some(parts.page);
			render_gitlab(app, parts.page);
			phone_sheet::on_leave(app, |app| {
				on_sheet_closed(app);
			});
		},
	);
}

/// Opens the native **Companion и биометрия** sheet (`Settings → Connections`).
pub fn open_setup(app: &mut Tern) {
	if !phone::on(app) {
		return;
	}
	begin_sheet_session(app);
	refresh_health(app);
	let host_label = current_host_label(app);
	phone_sheet::open(
		app,
		Spec::new("Companion и биометрия")
			.sub(host_label)
			.class("ck-sheet")
			.skins(&[SHEET])
			.at(Detent::Large),
		|app, parts| {
			render_setup(app, parts.page);
			phone_sheet::on_leave(app, |app| {
				on_sheet_closed(app);
			});
		},
	);
}

fn begin_sheet_session(app: &mut Tern) {
	phone::close(app);
	ensure_channel(app);
	let host = app.session.current_host();
	if app.phone_ui.cockpit.host != Some(host) {
		// Switching hosts clears cached host-specific projects/MRs immediately.
		app.phone_ui.cockpit.invalidate_signature();
		app.phone_ui.cockpit.projects.clear();
		app.phone_ui.cockpit.quick_dirs.clear();
		app.phone_ui.cockpit.remote_open_tabs.clear();
		app.phone_ui.cockpit.prompt_draft.clear();
		app.phone_ui.cockpit.mrs.clear();
		app.phone_ui.cockpit.active_mr = None;
		app.phone_ui.cockpit.active_diff = None;
		app.phone_ui.cockpit.last_merge = None;
		app.phone_ui.cockpit.active_pipeline = None;
		app.phone_ui.cockpit.selected_repo_id = None;
		app.phone_ui.cockpit.selected_worktree_path = None;
		app.phone_ui.cockpit.selected_cwd = None;
		app.phone_ui.cockpit.selected_target_pane = None;
		app.phone_ui.cockpit.gitlab_repo = None;
	}
	app.phone_ui.cockpit.open = true;
	app.phone_ui.cockpit.host = Some(host);
	touch::haptic(app, Haptic::Light);
}

fn on_sheet_closed(app: &mut Tern) {
	if let Some(input) = app.phone_ui.cockpit.prompt_node {
		phone_voice::release_input(app, input);
		if app.ui.contains(input) {
			app.ui
				.input_value(input)
				.clone_into(&mut app.phone_ui.cockpit.prompt_draft);
		}
	}
	let ck = &mut app.phone_ui.cockpit;
	ck.open = false;
	ck.session_page = None;
	ck.steer_page = None;
	ck.gitlab_page = None;
	ck.mr_page = None;
	ck.pipeline_page = None;
	ck.prompt_node = None;
	ck.steer_input_node = None;
	ck.pair_stage_node = None;
	ck.pair_dial_node = None;
	ck.pair_slots = [None; 6];
	ck.pair_code_node = None;
	ck.bearer_node = None;
	ck.pairing_node = None;
	ck.device_node = None;
	ck.tag_input_node = None;
	#[cfg(target_os = "android")]
	{
		ck.setup_lock_row = None;
		ck.setup_overlay_row = None;
		ck.setup_toggle_stamp = None;
	}
}

fn active_host(app: &Tern) -> HostId {
	app.phone_ui
		.cockpit
		.host
		.unwrap_or_else(|| app.session.current_host())
}

fn current_host_label(app: &Tern) -> String {
	let id = active_host(app);
	app.session
		.host(id)
		.map_or_else(|| String::from("localhost"), |h| h.name.clone())
}

fn creds_for_active_host(app: &Tern) -> Credentials {
	let host = active_host(app);
	let key = phone_voice::host_identity_key(app, host);
	Credentials::load_for(&key)
}

pub(super) fn paired_credentials(app: &Tern, host: HostId) -> Credentials {
	Credentials::paired_for(&phone_voice::host_identity_key(app, host))
}

fn save_creds_for_active_host(app: &mut Tern, creds: &Credentials) -> Result<(), String> {
	let host = active_host(app);
	let key = phone_voice::host_identity_key(app, host);
	app.phone_ui.cockpit.invalidate_signature();
	set_pair_vault_state(app, "idle");
	if let Some(node) = app.ui.get_element_by_id("ck-vault-status") {
		app.ui
			.set_text(node, "Проверь подпись на ПК после сохранения.");
	}
	creds.save_for(&key)
}

fn resolve_endpoint(app: &Tern) -> Result<Endpoint, String> {
	phone_voice::resolve_endpoint(app, active_host(app))
}

fn ensure_channel(app: &mut Tern) {
	if app.phone_ui.cockpit.tx.is_none() {
		let (tx, rx) = flume::unbounded();
		app.phone_ui.cockpit.tx = Some(tx);
		app.phone_ui.cockpit.rx = Some(rx);
	}
	schedule_poll(app);
}

fn schedule_poll(app: &mut Tern) {
	if app.phone_ui.cockpit.poll_timer.is_some() {
		return;
	}
	let body = app.ui.body();
	let timer = app.ui.after_for(body, 120.0, |doc| {
		super::defer(doc, |app| {
			app.phone_ui.cockpit.poll_timer = None;
			drain_replies(app);
			sync_setup_toggles(app);
			if app.phone_ui.cockpit.open {
				schedule_poll(app);
			}
		});
	});
	app.phone_ui.cockpit.poll_timer = Some(timer);
}

fn spawn_job<F>(app: &mut Tern, name: &str, f: F)
where
	F: FnOnce() -> Reply + Send + 'static,
{
	ensure_channel(app);
	let Some(tx) = app.phone_ui.cockpit.tx.clone() else {
		return;
	};
	let _ = stencil_thread::Builder::new(name, stencil_thread::Qos::User).spawn(move || {
		let reply = f();
		let _ = tx.send(reply);
	});
}

fn refresh_health(app: &mut Tern) {
	let host = active_host(app);
	let endpoint = match resolve_endpoint(app) {
		Ok(ep) => ep,
		Err(err) => {
			app.phone_ui.cockpit.health = Some(Err(err));
			return;
		},
	};
	spawn_job(app, "tern-ck-health", move || Reply::Health {
		host,
		res: companion::health(&endpoint),
	});
}

fn refresh_projects(app: &mut Tern) {
	let host = active_host(app);
	let endpoint = match resolve_endpoint(app) {
		Ok(ep) => ep,
		Err(err) => {
			app.phone_ui.cockpit.projects_err = Some(err);
			return;
		},
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		app.phone_ui.cockpit.projects_err =
			Some(String::from("Подключи Companion в Настройках → Подключения"));
		return;
	}
	app.phone_ui.cockpit.projects_gen = app.phone_ui.cockpit.projects_gen.wrapping_add(1);
	let seq = app.phone_ui.cockpit.projects_gen;
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-projects", move || Reply::Projects {
		host,
		seq,
		res: companion::projects(&endpoint, &bearer),
	});
}

fn refresh_workspace_targets(app: &mut Tern) {
	let host = active_host(app);
	let Ok(endpoint) = resolve_endpoint(app) else {
		return;
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		return;
	}
	app.phone_ui.cockpit.targets_gen = app.phone_ui.cockpit.targets_gen.wrapping_add(1);
	let seq = app.phone_ui.cockpit.targets_gen;
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-targets", move || Reply::WorkspaceTargets {
		host,
		seq,
		res: companion::fetch_workspace_targets(&endpoint, &bearer),
	});
}

pub(super) fn apply_workspace_targets(app: &mut Tern, targets: companion::WorkspaceTargets) {
	let mut merged = Vec::new();
	for d in targets.quick_dirs {
		let norm = d.path.trim_end_matches('/').to_owned();
		if norm.is_empty() || is_worktree_path(&norm) {
			continue;
		}
		if merged.iter().any(|x: &QuickDirOption| x.path == norm) {
			continue;
		}
		let label = if d.label.trim().is_empty() {
			short_dir_label(&norm, None)
		} else {
			d.label.trim().to_owned()
		};
		merged.push(QuickDirOption { path: norm, label, kind: d.kind });
	}
	app.phone_ui.cockpit.quick_dirs = merged;
	app.phone_ui.cockpit.remote_open_tabs = targets.open_tabs;
	rebuild_quick_dirs_from_session(app);
}

fn drain_replies(app: &mut Tern) {
	let mut received = Vec::new();
	if let Some(rx) = &app.phone_ui.cockpit.rx {
		while let Ok(msg) = rx.try_recv() {
			received.push(msg);
		}
	}
	if received.is_empty() {
		return;
	}
	for msg in received {
		handle_reply(app, msg);
	}
	redraw_active(app);
}

fn handle_reply(app: &mut Tern, msg: Reply) {
	let cur_host = active_host(app);
	match msg {
		Reply::Health { host, res } if host == cur_host => {
			app.phone_ui.cockpit.health = Some(res);
		},
		Reply::Projects { host, seq, res }
			if host == cur_host && seq == app.phone_ui.cockpit.projects_gen =>
		{
			match res {
				Ok(list) => {
					app.phone_ui.cockpit.projects = list;
					app.phone_ui.cockpit.projects_err = None;
					reconcile_selection(app);
					rebuild_quick_dirs_from_session(app);
					if app.phone_ui.cockpit.gitlab_page.is_some() {
						ensure_default_gitlab_repo(app);
					}
				},
				Err(err) => {
					app.phone_ui.cockpit.projects_err = Some(err);
				},
			}
		},
		Reply::WorkspaceTargets { host, seq, res }
			if host == cur_host && seq == app.phone_ui.cockpit.targets_gen =>
		{
			if let Ok(targets) = res {
				apply_workspace_targets(app, targets);
			}
		},
		Reply::Registered { host, res } if host == cur_host => match res {
			Ok(device_id) => {
				touch::haptic(app, Haptic::Success);
				app.phone_ui.cockpit.status_line =
					Some(format!("Ключ устройства '{device_id}' зарегистрирован"));
				toast_level(
					&mut app.ui,
					ToastLevel::Info,
					"Биометрия подключена",
					&format!("Устройство {device_id} готово"),
				);
				refresh_projects(app);
			},
			Err(err) => {
				touch::haptic(app, Haptic::Error);
				app.phone_ui.cockpit.status_line = Some(err.clone());
				toast_level(&mut app.ui, ToastLevel::Error, "Ошибка регистрации", &err);
			},
		},
		Reply::PairClaimed { host, res } if host == cur_host => match res {
			Ok(resp) => {
				let creds = Credentials {
					bearer:    resp.bearer_token,
					device_id: resp.device_id.clone(),
				};
				match save_creds_for_active_host(app, &creds) {
					Ok(()) => {
						touch::haptic(app, Haptic::Success);
						set_pair_vault_state(app, "verified");
						app.phone_ui.cockpit.status_line = Some(format!(
							"Устройство '{}' привязано (Bearer + P-256)",
							resp.device_id
						));
						app.phone_ui.cockpit.projects_err = None;
						toast_level(
							&mut app.ui,
							ToastLevel::Info,
							"Привязано!",
							&format!("{} · Bearer и ключ P-256 сохранены", resp.device_id),
						);
						refresh_projects(app);
					},
					Err(err) => {
						touch::haptic(app, Haptic::Error);
						set_pair_vault_state(app, "invalid");
						toast_level(&mut app.ui, ToastLevel::Error, "Ошибка Keystore", &err);
					},
				}
			},
			Err(err) => {
				touch::haptic(app, Haptic::Error);
				set_pair_vault_state(app, "invalid");
				app.phone_ui.cockpit.status_line = Some(err.clone());
				toast_level(&mut app.ui, ToastLevel::Error, "Ошибка привязки", &err);
			},
		},
		Reply::SignatureChecked { host, seq, res }
			if host == cur_host && seq == app.phone_ui.cockpit.signature_gen =>
		{
			match res {
				Ok(()) => {
					touch::haptic(app, Haptic::Success);
					set_pair_vault_state(app, "verified");
					let msg = "ПК принял подпись P-256. Команды не выполнялись.";
					app.phone_ui.cockpit.status_line = Some(msg.to_owned());
					toast_level(&mut app.ui, ToastLevel::Info, "Подпись проверена", msg);
				},
				Err(err) => {
					touch::haptic(app, Haptic::Error);
					if pairing_hint(&err).is_some() {
						set_pair_vault_state(app, "invalid");
					}
					let msg = signature_error(&err);
					toast_level(&mut app.ui, ToastLevel::Error, "Проверка подписи", msg);
					app.phone_ui.cockpit.status_line = Some(msg.to_owned());
				},
			}
		},
		Reply::Mrs { host, repo, res } if host == cur_host => match res {
			Ok(list) => {
				app.phone_ui.cockpit.gitlab_repo = Some(repo);
				app.phone_ui.cockpit.mrs = list;
				app.phone_ui.cockpit.mrs_err = None;
			},
			Err(err) => {
				app.phone_ui.cockpit.mrs_err = Some(err);
			},
		},
		Reply::Diff { repo, iid, res } => {
			let matches_active = app
				.phone_ui
				.cockpit
				.active_mr
				.as_ref()
				.is_some_and(|m| m.repo == repo && m.iid == iid);
			if matches_active {
				match res {
					Ok(diff) => app.phone_ui.cockpit.active_diff = Some(diff),
					Err(err) => toast_level(&mut app.ui, ToastLevel::Error, "Ошибка diff", &err),
				}
			}
		},
		Reply::Pushed(Ok(pushed)) => {
			touch::haptic(app, Haptic::Success);
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				if pushed.created { "MR создан" } else { "Ветка запушена" },
				&format!("!{} · {}", pushed.mr.iid, pushed.branch),
			);
			refresh_projects(app);
			let mr = pushed.mr;
			push_mr_detail(app, mr);
		},
		Reply::Pushed(Err(err)) => {
			touch::haptic(app, Haptic::Error);
			toast_level(&mut app.ui, ToastLevel::Error, "Push / MR отклонён", &err);
		},
		Reply::Merged { repo, iid, res } => match res {
			Ok(merged) => {
				touch::haptic(app, Haptic::Success);
				let tag = merged
					.suggested_next_tag
					.clone()
					.unwrap_or_else(|| String::from("release-0.0.1"));
				app.phone_ui.cockpit.tag_draft = tag;
				app.phone_ui.cockpit.last_merge = Some(merged);
				refresh_projects(app);
				toast_level(
					&mut app.ui,
					ToastLevel::Info,
					"MR смержен в dev",
					&format!("{repo}!{iid} · проверь dev HEAD и создай релиз-тег"),
				);
			},
			Err(err) => {
				touch::haptic(app, Haptic::Error);
				toast_level(&mut app.ui, ToastLevel::Error, "Merge отклонён", &err);
			},
		},
		Reply::Tagged(Ok(tag)) => {
			touch::haptic(app, Haptic::Success);
			toast_level(
				&mut app.ui,
				ToastLevel::Info,
				"Релиз-тег создан",
				&format!("{} @ {}", tag.tag_name, short_sha(&tag.commit_sha)),
			);
			if let Some(p) = tag.pipeline {
				push_pipeline(app, tag.repo, p.id);
			}
		},
		Reply::Tagged(Err(err)) => {
			touch::haptic(app, Haptic::Error);
			toast_level(&mut app.ui, ToastLevel::Error, "Создание тега отклонено", &err);
		},
		Reply::Pipeline(Ok(detail)) => {
			app.phone_ui.cockpit.active_pipeline = Some(detail);
		},
		Reply::Pipeline(Err(err)) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка пайплайна", &err);
		},
		Reply::Played { repo, pipeline_id, res } => match res {
			Ok(played) => {
				touch::haptic(app, Haptic::Success);
				toast_level(
					&mut app.ui,
					ToastLevel::Info,
					"Job запущен",
					&format!("{} → {}", played.name, played.status),
				);
				fetch_pipeline(app, repo, pipeline_id);
			},
			Err(err) => {
				touch::haptic(app, Haptic::Error);
				toast_level(&mut app.ui, ToastLevel::Error, "Play job отклонён", &err);
			},
		},
		_ => {},
	}
}

fn reconcile_selection(app: &mut Tern) {
	let ck = &mut app.phone_ui.cockpit;
	if let Some(repo_id) = ck.selected_repo_id.clone() {
		if let Some(proj) = ck.projects.iter().find(|p| p.id == repo_id) {
			if let Some(wt_path) = &ck.selected_worktree_path
				&& !proj.worktrees.iter().any(|w| &w.path == wt_path)
			{
				// Selected worktree disappeared — force explicit re-selection.
				ck.selected_worktree_path = None;
			}
		} else {
			ck.selected_repo_id = None;
			ck.selected_worktree_path = None;
		}
	}
	if ck.selected_repo_id.is_none()
		&& let Some(first) = ck.projects.first()
	{
		ck.selected_repo_id = Some(first.id.clone());
		ck.selected_worktree_path = first.worktrees.first().map(|w| w.path.clone());
	}
}

fn ensure_default_gitlab_repo(app: &mut Tern) {
	let chosen = app.phone_ui.cockpit.gitlab_repo.clone();
	let valid = chosen.as_ref().is_some_and(|id| {
		app.phone_ui
			.cockpit
			.projects
			.iter()
			.any(|p| p.forge == "gitlab" && &p.id == id)
	});
	if !valid
		&& let Some(first) = app
			.phone_ui
			.cockpit
			.projects
			.iter()
			.find(|p| p.forge == "gitlab")
			.map(|p| p.id.clone())
	{
		app.phone_ui.cockpit.gitlab_repo = Some(first.clone());
		fetch_mrs(app, first);
	}
}

fn redraw_active(app: &mut Tern) {
	if let Some(status) = &app.phone_ui.cockpit.status_line
		&& let Some(node) = app.ui.get_element_by_id("ck-vault-status")
	{
		app.ui.set_text(node, status);
	}
	if let Some(p) = app.phone_ui.cockpit.session_page {
		render_new_session(app, p);
	}
	if let Some(p) = app.phone_ui.cockpit.steer_page {
		render_steer_page(app, p);
	}
	if let Some(p) = app.phone_ui.cockpit.gitlab_page {
		render_gitlab(app, p);
	}
	if let Some(p) = app.phone_ui.cockpit.mr_page {
		render_mr_detail(app, p);
	}
	if let Some(p) = app.phone_ui.cockpit.pipeline_page {
		render_pipeline(app, p);
	}
}

fn clear_children(app: &mut Tern, parent: NodeId) {
	let kids: Vec<NodeId> = app.ui.children(parent).to_vec();
	for kid in kids {
		app.ui.remove(kid);
	}
}

// ── Companion & Biometrics Setup (Settings → Connections) ────────────────────

#[cfg(any(target_os = "android", test))]
const fn setup_lock_label(enabled: bool) -> &'static str {
	if enabled { "Вкл" } else { "Выкл" }
}

#[cfg(any(target_os = "android", test))]
const fn setup_overlay_label(enabled: bool, can_draw: bool) -> &'static str {
	if enabled && can_draw {
		"Вкл"
	} else if enabled {
		"Нужно право"
	} else {
		"Выкл"
	}
}

#[cfg(any(target_os = "android", test))]
const fn next_overlay_enabled(enabled: bool, can_draw: bool) -> bool {
	!(enabled && can_draw)
}

#[cfg(target_os = "android")]
fn sync_setup_toggles(app: &mut Tern) {
	let lock_row = app.phone_ui.cockpit.setup_lock_row;
	let overlay_row = app.phone_ui.cockpit.setup_overlay_row;
	if lock_row.is_none() && overlay_row.is_none() {
		return;
	}
	let lock_on = stencil_platform::android::device_bridge::is_app_lock_enabled();
	let overlay_on = stencil_platform::android::device_bridge::is_overlay_enabled();
	let can_draw = stencil_platform::android::device_bridge::can_draw_overlays();
	let stamp = (lock_on, overlay_on, can_draw);
	if app.phone_ui.cockpit.setup_toggle_stamp == Some(stamp) {
		return;
	}
	app.phone_ui.cockpit.setup_toggle_stamp = Some(stamp);
	if let Some(row) = lock_row {
		phone_sheet::set_row_value(&mut app.ui, row, setup_lock_label(lock_on));
	}
	if let Some(row) = overlay_row {
		phone_sheet::set_row_value(&mut app.ui, row, setup_overlay_label(overlay_on, can_draw));
	}
}

#[cfg(not(target_os = "android"))]
fn sync_setup_toggles(_app: &mut Tern) {}

fn render_setup(app: &mut Tern, page: NodeId) {
	let creds = paired_credentials(app, active_host(app));
	let status = app
		.phone_ui
		.cockpit
		.status_line
		.clone()
		.unwrap_or_else(|| {
			if creds.bearer.is_empty() {
				String::from(
					"Введи шестизначный код Companion с ПК. Закрытый ключ останется на телефоне.",
				)
			} else {
				format!(
					"Сохранена привязка к ПК «{}» · устройство «{}».",
					current_host_label(app),
					creds.device_id
				)
			}
		});

	#[cfg(target_os = "android")]
	let mut setup_rows: Option<(NodeId, NodeId, (bool, bool, bool))> = None;

	let ui = &mut app.ui;

	#[cfg(target_os = "android")]
	{
		let lock_on = stencil_platform::android::device_bridge::is_app_lock_enabled();
		let sec = phone_sheet::group(ui, page, "Защита входа в Tern");
		let lock_row = Row::new("Биометрия при входе и блокировке экрана")
			.icon(Icon::Shield)
			.value(setup_lock_label(lock_on))
			.on_click(|doc| {
				super::defer(doc, |app| {
					let next = !stencil_platform::android::device_bridge::is_app_lock_enabled();
					stencil_platform::android::device_bridge::set_app_lock_enabled(next);
					touch::haptic(app, Haptic::Selection);
					if let Some(row) = app.phone_ui.cockpit.setup_lock_row {
						phone_sheet::set_row_value(&mut app.ui, row, setup_lock_label(next));
					}
					app.phone_ui.cockpit.setup_toggle_stamp = None;
					toast_level(
						&mut app.ui,
						ToastLevel::Success,
						if next { "Защита входа включена" } else { "Защита входа выключена" },
						if next {
							"Отпечаток при запуске и выключении экрана"
						} else {
							"Tern открывается без проверки отпечатка"
						},
					);
					sync_setup_toggles(app);
				});
			})
			.mount(ui, sec);
		Row::new("Заблокировать Tern сейчас")
			.icon(Icon::Lock)
			.on_click(|doc| {
				super::defer(doc, |app| {
					phone_sheet::close(app);
					touch::haptic(app, Haptic::Light);
					stencil_platform::android::device_bridge::lock_app_now();
				});
			})
			.mount(ui, sec);

		let overlay_on = stencil_platform::android::device_bridge::is_overlay_enabled();
		let can_draw = stencil_platform::android::device_bridge::can_draw_overlays();
		let ov = phone_sheet::group(ui, page, "Плавающий Carly (поверх приложений)");
		let overlay_row = Row::new("Плавающий кружок Carly")
			.icon(Icon::Sparkle)
			.value(setup_overlay_label(overlay_on, can_draw))
			.on_click(|doc| {
				super::defer(doc, |app| {
					let cur_on = stencil_platform::android::device_bridge::is_overlay_enabled();
					let cur_draw = stencil_platform::android::device_bridge::can_draw_overlays();
					let next = next_overlay_enabled(cur_on, cur_draw);
					stencil_platform::android::device_bridge::set_overlay_enabled(next);
					touch::haptic(app, Haptic::Selection);
					if let Some(row) = app.phone_ui.cockpit.setup_overlay_row {
						phone_sheet::set_row_value(
							&mut app.ui,
							row,
							setup_overlay_label(next, cur_draw),
						);
					}
					app.phone_ui.cockpit.setup_toggle_stamp = None;
					if next && !cur_draw {
						toast_level(
							&mut app.ui,
							ToastLevel::Info,
							"Разреши «Поверх приложений»",
							"Выбери Tern в системных настройках и вернись назад",
						);
					} else {
						toast_level(
							&mut app.ui,
							ToastLevel::Success,
							if next { "Плавающий Carly включён" } else { "Плавающий Carly скрыт" },
							if next {
								"Кружок доступен поверх AyuGram, Pinterest и других приложений; скрывается при блокировке экрана"
							} else {
								"Оверлей отключён"
							},
						);
					}
					sync_setup_toggles(app);
				});
			})
			.mount(ui, ov);
		setup_rows = Some((lock_row, overlay_row, (lock_on, overlay_on, can_draw)));
	}

	let mut vault_stage = NodeId::default();
	let mut vault_dial = NodeId::default();
	let mut slot0 = NodeId::default();
	let mut slot1 = NodeId::default();
	let mut slot2 = NodeId::default();
	let mut slot3 = NodeId::default();
	let mut slot4 = NodeId::default();
	let mut slot5 = NodeId::default();
	let mut pair_code_in = NodeId::default();
	let mut bearer_in = NodeId::default();
	let mut pairing_in = NodeId::default();
	let mut device_in = NodeId::default();

	ui!(retain ui, page =>
		<div ref={&mut vault_stage} class="ck-vault-stage" data-state="idle" data-ps-field-group="code">
			<div class="ck-vault-glow" aria-hidden="true"/>
			<div class="ck-vault-head">
				<div class="ck-vault-dial-wrap" aria-hidden="true">
					<div ref={&mut vault_dial} class="ck-vault-dial">
						<span class="ck-vault-notch"/>
					</div>
					<div class="ck-vault-core"><i:key-round/></div>
				</div>
				<div class="ck-vault-title">"Привязка Companion · Vault"</div>
				<div id="ck-vault-status" class="ck-vault-sub">{status}</div>
			</div>
			<div class="ck-dial">
				<div class="ck-dial-slots" aria-hidden="true">
					<span ref={&mut slot0} class="ck-dial-slot" data-active="true" data-filled="false" style="--slot-delay: 0ms">"·"</span>
					<span ref={&mut slot1} class="ck-dial-slot" data-active="false" data-filled="false" style="--slot-delay: 45ms">"·"</span>
					<span ref={&mut slot2} class="ck-dial-slot" data-active="false" data-filled="false" style="--slot-delay: 90ms">"·"</span>
					<span class="ck-dial-sep">"·"</span>
					<span ref={&mut slot3} class="ck-dial-slot" data-active="false" data-filled="false" style="--slot-delay: 135ms">"·"</span>
					<span ref={&mut slot4} class="ck-dial-slot" data-active="false" data-filled="false" style="--slot-delay: 180ms">"·"</span>
					<span ref={&mut slot5} class="ck-dial-slot" data-active="false" data-filled="false" style="--slot-delay: 225ms">"·"</span>
				</div>
				<input ref={&mut pair_code_in} class="ck-dial-input" type="text" inputmode="numeric"
					aria-label="Код привязки Companion, 6 цифр" autocomplete="off" spellcheck="false"
					on:click={|doc, ev| {
						doc.focus(ev.current);
						let end = doc.input_value(ev.current).len();
						doc.select_input_range(ev.current, end, end);
					}}
					on:keydown={|doc, ev| {
						if ev.key == Some(stencil_ui::Key::Enter) {
							ev.prevent();
							ev.stop();
							super::defer(doc, claim_pairing_code_from_form);
						}
					}}
					on:input={|doc, _| super::defer(doc, sync_pair_tumblers)}/>
			</div>
			<button class="ck-vault-cta tp-press" type="button"
				on:click={|doc, _| super::defer(doc, claim_pairing_code_from_form)}>
				<i:lock/>
				<span>"Привязать по коду (P-256)"</span>
			</button>
		</div>
	);
	ui!(retain ui, page =>
		<div class="ck-pad">
			<div class="ck-field-wrap">
				<span class="ck-label">"Device ID"</span>
				<input ref={&mut device_in} class="ck-input" type="text" placeholder="poco" autocomplete="off" spellcheck="false"/>
			</div>
		</div>
	);
	ui.set_input_value(device_in, &creds.device_id);
	app.phone_ui.cockpit.pair_stage_node = Some(vault_stage);
	app.phone_ui.cockpit.pair_dial_node = Some(vault_dial);
	app.phone_ui.cockpit.pair_slots = [
		Some(slot0),
		Some(slot1),
		Some(slot2),
		Some(slot3),
		Some(slot4),
		Some(slot5),
	];
	app.phone_ui.cockpit.pair_code_node = Some(pair_code_in);
	app.phone_ui.cockpit.device_node = Some(device_in);
	#[cfg(target_os = "android")]
	if let Some((lock_row, overlay_row, stamp)) = setup_rows {
		app.phone_ui.cockpit.setup_lock_row = Some(lock_row);
		app.phone_ui.cockpit.setup_overlay_row = Some(overlay_row);
		app.phone_ui.cockpit.setup_toggle_stamp = Some(stamp);
	}

	let group = phone_sheet::group(ui, page, "Подпись устройства");
	Row::new("Проверить подпись на ПК")
		.icon(Icon::Shield)
		.on_click(|doc| {
			super::defer(doc, check_device_signature);
		})
		.mount(ui, group);

	phone_sheet::section(ui, page, "Ручной ввод (резерв)");
	ui!(retain ui, page =>
		<div class="ck-pad">
			<div class="ck-field-wrap">
				<span class="ck-label">"Bearer токен (~/.config/tern-companion/token)"</span>
				<input ref={&mut bearer_in} class="ck-input" type="password" placeholder="48 hex символов" autocomplete="off" spellcheck="false"/>
			</div>
			<div class="ck-field-wrap">
				<span class="ck-label">"Одноразовый Pairing токен"</span>
				<input ref={&mut pairing_in} class="ck-input" type="password" placeholder="~/.config/tern-companion/pairing-token" autocomplete="off" spellcheck="false"/>
			</div>
		</div>
	);
	ui.set_input_value(bearer_in, &creds.bearer);
	app.phone_ui.cockpit.bearer_node = Some(bearer_in);
	app.phone_ui.cockpit.pairing_node = Some(pairing_in);

	let manual = phone_sheet::group(ui, page, "Вручную");
	Row::new("Сохранить Bearer токен")
		.icon(Icon::Check)
		.on_click(|doc| {
			super::defer(doc, save_setup_credentials);
		})
		.mount(ui, manual);

	Row::new("Зарегистрировать ключ P-256 вручную")
		.icon(Icon::Lock)
		.on_click(|doc| {
			super::defer(doc, register_biometric_device);
		})
		.mount(ui, manual);
}

// Normalize after paste, not with maxlength: "012-345" has seven characters.
fn pair_digits<'a>(raw: &str, buf: &'a mut [u8; 6]) -> &'a str {
	let mut len = 0;
	for digit in raw.bytes().filter(u8::is_ascii_digit).take(buf.len()) {
		buf[len] = digit;
		len += 1;
	}
	std::str::from_utf8(&buf[..len]).expect("ASCII digits")
}

const fn pair_dial_degrees(filled: usize) -> f32 {
	let clamped = if filled > 6 { 6 } else { filled };
	(clamped as f32) * 60.0
}

fn set_pair_vault_state(app: &mut Tern, state: &'static str) {
	if let Some(stage) = app.phone_ui.cockpit.pair_stage_node
		&& app.ui.contains(stage)
	{
		app.ui.set_attr(stage, "data-state", state);
	}
}

fn sync_pair_tumblers(app: &mut Tern) {
	let Some(input) = app.phone_ui.cockpit.pair_code_node else {
		return;
	};
	if !app.ui.contains(input) {
		return;
	}
	let mut buf = [0; 6];
	let raw = app.ui.input_value(input);
	let code = pair_digits(raw, &mut buf);
	if raw != code {
		app.ui.set_input_value(input, code);
	}
	let filled = code.len();
	let slots = app.phone_ui.cockpit.pair_slots;
	for (idx, maybe_slot) in slots.into_iter().enumerate() {
		let Some(slot) = maybe_slot else {
			continue;
		};
		if !app.ui.contains(slot) {
			continue;
		}
		app.ui.set_text(slot, code.get(idx..idx + 1).unwrap_or("·"));
		app.ui
			.set_attr(slot, "data-filled", if idx < filled { "true" } else { "false" });
		app.ui
			.set_attr(slot, "data-active", if idx == filled { "true" } else { "false" });
	}
	if let Some(dial) = app.phone_ui.cockpit.pair_dial_node
		&& app.ui.contains(dial)
	{
		let deg = pair_dial_degrees(filled);
		if deg == 0.0 {
			app.ui.style(dial).clear(P::Transform);
		} else {
			app.ui.style(dial).set(P::Transform, Transform::rotate(deg));
		}
	}
	let state = if filled == 0 {
		"idle"
	} else if filled < 6 {
		"typing"
	} else {
		"ready"
	};
	set_pair_vault_state(app, state);
	phone_sheet::reveal_field(&mut app.ui, input);
	touch::haptic(
		app,
		if filled == 6 {
			Haptic::Medium
		} else {
			Haptic::Selection
		},
	);
}

fn claim_pairing_code_from_form(app: &mut Tern) {
	let Some(input) = app
		.phone_ui
		.cockpit
		.pair_code_node
		.filter(|&n| app.ui.contains(n))
	else {
		return;
	};
	let code = app.ui.input_value(input);
	if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
		app.ui.focus(input);
		toast_level(&mut app.ui, ToastLevel::Error, "Введи код", "Укажи 6 цифр с ПК");
		return;
	}
	let code = code.to_owned();
	let device = app
		.phone_ui
		.cockpit
		.device_node
		.map(|n| app.ui.input_value(n).trim().to_owned())
		.filter(|s| !s.is_empty());
	claim_pairing_code_direct(app, code, device);
}

fn claim_pairing_code_direct(app: &mut Tern, code: String, device_override: Option<String>) {
	let host = active_host(app);
	let endpoint = match resolve_endpoint(app) {
		Ok(ep) => ep,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", &err);
			return;
		},
	};
	let pub_b64 = match platform_ensure_biometric_key() {
		Ok(k) => k,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Keystore ошибка", &err);
			return;
		},
	};
	let device_id = device_override
		.filter(|s| !s.is_empty())
		.unwrap_or_else(|| creds_for_active_host(app).device_id);
	toast_level(&mut app.ui, ToastLevel::Info, "Привязка…", "Обмениваю 6-значный код по QUIC");
	spawn_job(app, "tern-ck-pair-claim", move || Reply::PairClaimed {
		host,
		res: companion::pair_claim(&endpoint, &code, &device_id, &pub_b64),
	});
}

pub(super) fn pairing_hint(err: &str) -> Option<&'static str> {
	match err {
		"key_invalidated" => {
			Some("Android отозвал ключ подписи. Привяжи телефон заново по коду с ПК.")
		},
		"keystore private key missing" | "setup_failed: keystore private key missing" => {
			Some("На телефоне нет ключа подписи. Привяжи телефон заново по коду с ПК.")
		},
		"HTTP 401: invalid_signature" => {
			Some("ПК не принял подпись телефона. Повтори привязку по новому коду с ПК.")
		},
		"HTTP 401: unknown_device" | "HTTP 401: unauthorized" => {
			Some("ПК не распознал устройство. Повтори привязку Companion по коду с ПК.")
		},
		_ => None,
	}
}

pub(super) fn signature_error(err: &str) -> &str {
	match err {
		"crypto_object_missing" | "empty_signature" => {
			"Android не вернул подпись. Подтверди действие отпечатком ещё раз."
		},
		"cancelled" => "Подтверждение отменено.",
		"HTTP 410: challenge_expired" => "Время подтверждения истекло. Повтори действие.",
		_ => pairing_hint(err).unwrap_or(err),
	}
}

fn check_device_signature(app: &mut Tern) {
	let host = active_host(app);
	app.phone_ui.cockpit.invalidate_signature();
	let seq = app.phone_ui.cockpit.signature_gen;
	set_pair_vault_state(app, "idle");

	let creds = paired_credentials(app, host);
	let endpoint = if creds.bearer.is_empty() {
		Err(String::from("Телефон не привязан. Введи шестизначный код Companion с ПК."))
	} else {
		resolve_endpoint(app)
	};
	let endpoint = match endpoint {
		Ok(ep) => ep,
		Err(err) => {
			// A tall modal can defer toasts until dismissal. Show preflight
			// errors in the same place as the PC's response.
			handle_reply(app, Reply::SignatureChecked { host, seq, res: Err(err) });
			redraw_active(app);
			return;
		},
	};
	if let Some(node) = app.ui.get_element_by_id("ck-vault-status") {
		app.ui.set_text(node, "Проверяю подпись на ПК…");
	}
	let title = format!("Проверить подпись · {}", current_host_label(app));
	spawn_job(app, "tern-ck-bio-test", move || {
		let res = companion::check_device(&endpoint, &creds, |payload| {
			platform_sign_blocking(&title, "Только проверка, без выключения ПК", payload)
		});
		Reply::SignatureChecked { host, seq, res }
	});
}

fn save_setup_credentials(app: &mut Tern) {
	let bearer = app
		.phone_ui
		.cockpit
		.bearer_node
		.map(|n| app.ui.input_value(n).to_owned())
		.unwrap_or_default();
	let device_id = app
		.phone_ui
		.cockpit
		.device_node
		.map(|n| app.ui.input_value(n).to_owned())
		.filter(|s| !s.trim().is_empty())
		.unwrap_or_else(|| String::from("poco"));
	let creds = Credentials { bearer, device_id };
	match save_creds_for_active_host(app, &creds) {
		Ok(()) => {
			touch::haptic(app, Haptic::Success);
			toast_level(&mut app.ui, ToastLevel::Info, "Сохранено", "Токен записан в Keystore");
			refresh_projects(app);
		},
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Ошибка сохранения", &err);
		},
	}
}

fn register_biometric_device(app: &mut Tern) {
	save_setup_credentials(app);
	let host = active_host(app);
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет токена", "Сначала введи Bearer токен");
		return;
	}
	let pairing = app
		.phone_ui
		.cockpit
		.pairing_node
		.map(|n| app.ui.input_value(n).to_owned())
		.unwrap_or_default();
	if pairing.trim().is_empty() {
		toast_level(&mut app.ui, ToastLevel::Error, "Нужен Pairing токен", "Введи pairing-token");
		return;
	}
	let endpoint = match resolve_endpoint(app) {
		Ok(ep) => ep,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", &err);
			return;
		},
	};
	let pub_b64 = match platform_ensure_biometric_key() {
		Ok(k) => k,
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Keystore ошибка", &err);
			return;
		},
	};
	let device_id = creds.device_id;
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-register", move || Reply::Registered {
		host,
		res: companion::register_device(&endpoint, &bearer, &pairing, &device_id, &pub_b64)
			.map(|()| device_id),
	});
}

// ── Native New Agent sheet (+ → Agent) ───────────────────────────────────────

fn selected_project(ck: &Cockpit) -> Option<&ProjectInfo> {
	let id = ck.selected_repo_id.as_deref()?;
	ck.projects.iter().find(|p| p.id == id)
}

fn selected_worktree(ck: &Cockpit) -> Option<&WorktreeInfo> {
	let proj = selected_project(ck)?;
	let path = ck.selected_worktree_path.as_deref()?;
	proj.worktrees.iter().find(|w| w.path == path)
}

/// Merges `~` (home workbench), live Desktop session dirs, and companion projects
/// into deduplicated quick-launch directory chips, strictly excluding `.worktrees/*`.
fn rebuild_quick_dirs_from_session(app: &mut Tern) {
	let home = infer_host_home(app).map(|p| p.to_string_lossy().into_owned());
	let mut out: Vec<QuickDirOption> = Vec::new();
	let mut push_unique = |path: String, label: String, kind: &str| {
		let norm = path.trim_end_matches('/').to_owned();
		if norm.is_empty() || is_worktree_path(&norm) {
			return;
		}
		if out.iter().any(|d| d.path.trim_end_matches('/') == norm) {
			return;
		}
		out.push(QuickDirOption { path: norm, label, kind: kind.to_owned() });
	};

	if let Some(h) = home.clone() {
		push_unique(h, String::from("~"), "home");
	}
	// Preserve any previously fetched dynamic workspace targets first (MRU order).
	let existing: Vec<QuickDirOption> = app.phone_ui.cockpit.quick_dirs.clone();
	for d in existing {
		push_unique(d.path, d.label, &d.kind);
	}
	// Add non-worktree directories of live open Desktop panes.
	for pane in &app.session.panes {
		let p = pane.dir.path.to_string_lossy().into_owned();
		let lbl = short_dir_label(&p, home.as_deref());
		push_unique(p, lbl, "session");
	}
	// Add primary checkouts from companion projects (never `.worktrees/*`).
	let projs: Vec<(String, String)> = app
		.phone_ui
		.cockpit
		.projects
		.iter()
		.map(|p| (p.path.clone(), p.id.clone()))
		.collect();
	for (path, id) in projs {
		push_unique(path, id, "repo");
	}
	app.phone_ui.cockpit.quick_dirs = out;
}

struct LivePaneSummary {
	id:        u64,
	label:     String,
	cwd:       String,
	cwd_label: String,
	busy:      bool,
	attaches:  bool,
}

fn live_desktop_panes(app: &Tern) -> Vec<LivePaneSummary> {
	let home = infer_host_home(app).map(|p| p.to_string_lossy().into_owned());
	let s = &app.session;
	let mut out = Vec::new();
	for tab in &s.tabs {
		if tab.space != s.space {
			continue;
		}
		let leaves = tab.root.leaves();
		let split_count = leaves.len();
		for pane_id in leaves {
			let Some(p) = s.pane(pane_id) else {
				continue;
			};
			let cwd = p.dir.path.to_string_lossy().into_owned();
			let cwd_label = short_dir_label(&cwd, home.as_deref());
			let label = if split_count > 1 {
				format!("{} ({split_count} panes)", p.label())
			} else {
				p.label()
			};
			out.push(LivePaneSummary {
				id: pane_id,
				label,
				cwd,
				cwd_label,
				busy: p.busy() || p.working() || p.agent.pending,
				attaches: p.is_agent() || super::surface::attaches(p),
			});
		}
	}
	out
}

fn send_steer_to_pane(app: &mut Tern, pane_id: u64, text: &str, submit: bool) {
	let trimmed = text.trim();
	if trimmed.is_empty() {
		return;
	}
	if app.session.pane(pane_id).is_none() {
		toast_level(&mut app.ui, ToastLevel::Error, "Вкладка закрыта", "Выбери активного агента");
		return;
	}
	if app.session.focus_id() != Some(pane_id) {
		app.session.focus(pane_id);
	}
	let inserted = super::composer::insert_in_pane(app, pane_id, trimmed);
	if !inserted {
		app.paste_into(pane_id, trimmed, Vec::new());
	}
	if submit {
		let _ = super::composer::send_submit_enter(app, pane_id);
	}
	touch::haptic(app, Haptic::Success);
	app.render();
	toast_level(
		&mut app.ui,
		ToastLevel::Info,
		if submit { "Отправлено агенту ✓" } else { "Вставлено в черновик" },
		trimmed,
	);
}

fn mount_steer_card(app: &mut Tern, page: NodeId, target_pane: u64, pane_label: &str, busy: bool) {
	let draft = app.phone_ui.cockpit.steer_draft.clone();
	let mut steer_in = NodeId::default();
	let status_badge = if busy { "● работает" } else { "○ ждёт ответ" };
	let ui = &mut app.ui;
	let mut quote_box = NodeId::default();
	let mut short_box = NodeId::default();

	ui!(retain ui, page =>
		<div class="ck-steer-card">
			<div class="ck-steer-head">
				<span>{format!("Ответ в «{pane_label}»")}</span>
				<span class="ck-steer-sub">{status_badge}</span>
			</div>
			<div ref={&mut quote_box} class="ck-steer-chips"/>
			<div ref={&mut short_box} class="ck-steer-chips"/>
			<input ref={&mut steer_in} class="ck-input" type="text"
				placeholder="Короткий steer или > цитата…" autocomplete="off"/>
			<div class="ck-bar">
				<button class="ck-btn tp-press" type="button"
					on:click={move |doc, _| super::defer(doc, move |app| {
						let txt = app.phone_ui.cockpit.steer_input_node
							.filter(|&n| app.ui.contains(n))
							.map(|n| app.ui.input_value(n).to_owned())
							.unwrap_or_default();
						app.phone_ui.cockpit.steer_draft.clear();
						phone_sheet::close(app);
						send_steer_to_pane(app, target_pane, &txt, false);
					})}>"В черновик"</button>
				<button class="ck-btn tp-press" type="button"
					on:click={move |doc, _| super::defer(doc, move |app| {
						let txt = app.phone_ui.cockpit.steer_input_node
							.filter(|&n| app.ui.contains(n))
							.map(|n| app.ui.input_value(n).to_owned())
							.unwrap_or_default();
						app.phone_ui.cockpit.steer_draft.clear();
						phone_sheet::close(app);
						send_steer_to_pane(app, target_pane, &txt, true);
					})}>"Отправить"</button>
			</div>
		</div>
	);
	for chip in QUOTE_STEER_CHIPS {
		let payload = chip.payload;
		let label = chip.label;
		let is_primary = chip.primary;
		ui!(retain ui, quote_box =>
			<button class="ck-chip tp-press" class:primary={is_primary} type="button"
				on:click={move |doc, _| super::defer(doc, move |app| {
					phone_sheet::close(app);
					send_steer_to_pane(app, target_pane, payload, true);
				})}>{label}</button>
		);
	}
	for chip in SHORT_STEER_CHIPS {
		let payload = chip.payload;
		let label = chip.label;
		ui!(retain ui, short_box =>
			<button class="ck-chip tp-press" type="button"
				on:click={move |doc, _| super::defer(doc, move |app| {
					phone_sheet::close(app);
					send_steer_to_pane(app, target_pane, payload, true);
				})}>{label}</button>
		);
	}
	ui.set_input_value(steer_in, &draft);
	app.phone_ui.cockpit.steer_input_node = Some(steer_in);
}

fn render_steer_page(app: &mut Tern, page: NodeId) {
	if let Some(node) = app.phone_ui.cockpit.steer_input_node
		&& app.ui.contains(node)
	{
		app.phone_ui.cockpit.steer_draft = app.ui.input_value(node).to_owned();
	}
	clear_children(app, page);

	let panes = live_desktop_panes(app);
	let focused_id = app.session.focus_id();
	let chosen = app
		.phone_ui
		.cockpit
		.selected_target_pane
		.and_then(|id| panes.iter().find(|p| p.id == id))
		.or_else(|| focused_id.and_then(|id| panes.iter().find(|p| p.id == id && p.attaches)))
		.or_else(|| panes.iter().find(|p| p.attaches))
		.or_else(|| panes.first());

	if let Some(target) = chosen {
		let tid = target.id;
		let label = target.label.clone();
		let busy = target.busy;
		mount_steer_card(app, page, tid, &label, busy);
	} else {
		ui!(retain &mut app.ui, page => <div class="ck-note">"Нет открытых агентских вкладок на ПК."</div>);
	}

	if panes.len() > 1 {
		let ui = &mut app.ui;
		phone_sheet::section(ui, page, "Открытые вкладки на ПК");
		let group = phone_sheet::group(ui, page, "Открытые вкладки");
		let active_id = chosen.map(|p| p.id);
		for p in panes {
			let pid = p.id;
			let val = format!(
				"{} · {}{}",
				p.cwd_label,
				if p.busy { "● занят" } else { "○ свободен" },
				if active_id == Some(pid) { " · ✓" } else { "" },
			);
			Row::new(p.label)
				.icon(if p.attaches { Icon::TileAgent } else { Icon::TileShell })
				.value(val)
				.on_click(move |doc| {
					super::defer(doc, move |app| {
						app.phone_ui.cockpit.selected_target_pane = Some(pid);
						touch::haptic(app, Haptic::Selection);
						redraw_active(app);
					});
				})
				.mount(ui, group);
		}
	}
}

fn render_new_session(app: &mut Tern, page: NodeId) {
	// Project and pane replies rebuild this page while dictation can be in
	// flight. Keep the original editor, including its selection and STT target.
	let prompt = app
		.phone_ui
		.cockpit
		.prompt_node
		.filter(|&node| app.ui.contains(node));
	if let Some(node) = prompt {
		app.ui.lift(node);
	}
	clear_children(app, page);
	rebuild_quick_dirs_from_session(app);

	let home = infer_host_home(app).map(|p| p.to_string_lossy().into_owned());
	let quick_dirs = app.phone_ui.cockpit.quick_dirs.clone();
	let live_panes = live_desktop_panes(app);
	let selected_cwd = app
		.phone_ui
		.cockpit
		.selected_cwd
		.clone()
		.or_else(|| selected_worktree(&app.phone_ui.cockpit).map(|w| w.path.clone()))
		.or_else(|| home.clone())
		.unwrap_or_else(|| app.session.start_dir().to_string_lossy().into_owned());
	let selected_cwd_label = short_dir_label(&selected_cwd, home.as_deref());
	let in_tab = app.phone_ui.cockpit.placement_in_tab;
	let selected_pane = app.phone_ui.cockpit.selected_target_pane;
	let agent = app.phone_ui.cockpit.agent;
	let projects_err = app.phone_ui.cockpit.projects_err.clone();

	let ui = &mut app.ui;
	if agent != AgentKind::Carly {
		// 1-tap dynamic chips (+ Таб в ~, + Сплит, + p2p-frontend, + appeal-decision, ...)
		let mut chip_strip = NodeId::default();
		ui!(retain ui, page => <div ref={&mut chip_strip} class="ck-chips"/>);

		if let Some(home_path) = home.clone() {
			let home_on = !in_tab && selected_pane.is_none()
				&& selected_cwd.trim_end_matches('/') == home_path.trim_end_matches('/');
			let hp = home_path;
			ui!(retain ui, chip_strip =>
				<button class="ck-chip tp-press" class:on={home_on} type="button"
					on:click={move |doc, _| {
						let hp = hp.clone();
						super::defer(doc, move |app| {
							app.phone_ui.cockpit.selected_cwd = Some(hp);
							app.phone_ui.cockpit.selected_target_pane = None;
							app.phone_ui.cockpit.placement_in_tab = false;
							touch::haptic(app, Haptic::Selection);
							redraw_active(app);
						});
					}}>"+ Таб в ~"</button>
			);
		}
		ui!(retain ui, chip_strip =>
			<button class="ck-chip tp-press" class:on={in_tab && selected_pane.is_none()} type="button"
				on:click={|doc, _| super::defer(doc, |app| {
					app.phone_ui.cockpit.placement_in_tab = true;
					app.phone_ui.cockpit.selected_target_pane = None;
					touch::haptic(app, Haptic::Selection);
					redraw_active(app);
				})}>"+ Сплит"</button>
		);
		for d in quick_dirs.iter().filter(|d| d.label != "~").take(5) {
			let path = d.path.clone();
			let label = format!("+ {}", d.label);
			let is_on = !in_tab && selected_pane.is_none()
				&& selected_cwd.trim_end_matches('/') == path.trim_end_matches('/');
			ui!(retain ui, chip_strip =>
				<button class="ck-chip tp-press" class:on={is_on} type="button"
					on:click={move |doc, _| {
						let path = path.clone();
						super::defer(doc, move |app| {
							app.phone_ui.cockpit.selected_cwd = Some(path);
							app.phone_ui.cockpit.selected_target_pane = None;
							app.phone_ui.cockpit.placement_in_tab = false;
							touch::haptic(app, Haptic::Selection);
							redraw_active(app);
						});
					}}>{label}</button>
			);
		}

		// Placement + Folder rows
		let group = phone_sheet::group(ui, page, "Куда запустить");
		Row::new("Папка на ПК")
			.icon(Icon::Folder)
			.value(selected_cwd_label.clone())
			.chevron()
			.on_click(|doc| {
				super::defer(doc, push_dir_picker);
			})
			.mount(ui, group);

		ui!(retain ui, page =>
			<div class="ck-pad">
				<div class="ck-seg" role="radiogroup" aria-label="Размещение">
					<button class="ck-seg-btn tp-press" class:on={!in_tab && selected_pane.is_none()} type="button"
						on:click={|doc, _| super::defer(doc, |app| {
							app.phone_ui.cockpit.placement_in_tab = false;
							app.phone_ui.cockpit.selected_target_pane = None;
							touch::haptic(app, Haptic::Selection);
							redraw_active(app);
						})}>"Новый таб"</button>
					<button class="ck-seg-btn tp-press" class:on={in_tab && selected_pane.is_none()} type="button"
						on:click={|doc, _| super::defer(doc, |app| {
							app.phone_ui.cockpit.placement_in_tab = true;
							app.phone_ui.cockpit.selected_target_pane = None;
							touch::haptic(app, Haptic::Selection);
							redraw_active(app);
						})}>"Сплит рядом"</button>
				</div>
			</div>
		);

		if !live_panes.is_empty() {
			phone_sheet::section(ui, page, "Открытые вкладки на ПК");
			let panes_group = phone_sheet::group(ui, page, "Открытые вкладки на ПК");
			for p in live_panes.iter().take(6) {
				let pid = p.id;
				let pcwd = p.cwd.clone();
				let pcwd_lbl = p.cwd_label.clone();
				let busy = p.busy;
				let attaches = p.attaches;
				let is_sel = selected_pane == Some(pid);
				let status = if busy {
					format!("{} · ● занят", p.cwd_label)
				} else if is_sel {
					format!("{} · ○ свободен · ✓", p.cwd_label)
				} else {
					format!("{} · ○ свободен", p.cwd_label)
				};
				Row::new(p.label.clone())
					.icon(if attaches { Icon::TileAgent } else { Icon::TileShell })
					.value(status)
					.on_click(move |doc| {
						let pcwd = pcwd.clone();
						let pcwd_lbl = pcwd_lbl.clone();
						super::defer(doc, move |app| {
							if busy || !attaches {
								// Busy-safe: never interrupt a working pane — launch fresh tab in its dir.
								app.phone_ui.cockpit.selected_cwd = Some(pcwd);
								app.phone_ui.cockpit.selected_target_pane = None;
								app.phone_ui.cockpit.placement_in_tab = false;
								toast_level(
									&mut app.ui,
									ToastLevel::Info,
									"Вкладка занята",
									&format!("Выбран безопасный новый таб в {pcwd_lbl}"),
								);
							} else {
								app.phone_ui.cockpit.selected_target_pane = Some(pid);
								app.phone_ui.cockpit.selected_cwd = Some(pcwd);
							}
							touch::haptic(app, Haptic::Selection);
							redraw_active(app);
						});
					})
					.mount(ui, panes_group);
			}
		}
	}

	let mut field = NodeId::default();
	let agy_on = agent == AgentKind::Agy;
	let omp_on = agent == AgentKind::Omp;
	let carly_on = agent == AgentKind::Carly;

	ui!(retain ui, page =>
		<div class="ck-pad">
			<div class="ck-seg" role="radiogroup" aria-label="Агент">
				<button class="ck-seg-btn tp-press" class:on={agy_on} type="button"
					on:click={|doc, _| super::defer(doc, |app| {
						app.phone_ui.cockpit.agent = AgentKind::Agy;
						touch::haptic(app, Haptic::Selection);
						redraw_active(app);
					})}>"agy"</button>
				<button class="ck-seg-btn tp-press" class:on={omp_on} type="button"
					on:click={|doc, _| super::defer(doc, |app| {
						app.phone_ui.cockpit.agent = AgentKind::Omp;
						touch::haptic(app, Haptic::Selection);
						redraw_active(app);
					})}>"omp"</button>
				<button class="ck-seg-btn tp-press" class:on={carly_on} type="button"
					on:click={|doc, _| super::defer(doc, |app| {
						app.phone_ui.cockpit.agent = AgentKind::Carly;
						touch::haptic(app, Haptic::Selection);
						redraw_active(app);
					})}>"Carly"</button>
			</div>
			<div ref={&mut field} class="ck-field-wrap">
				<span class="ck-label">"Задача (можно надиктовать через GigaAM и поправить)"</span>
			</div>
			<div class="ck-bar">
				<button class="ck-btn tp-press" type="button"
					on:click={|doc, _| super::defer(doc, |app| {
						if let Some(node) = app.phone_ui.cockpit.prompt_node {
							phone_voice::toggle_for_input(app, node);
						}
					})}>
					<i:mic/><span>"Диктовать (GigaAM)"</span>
				</button>
				<button class="ck-btn tp-press" type="button"
					on:click={|doc, _| super::defer(doc, |app| {
						if let Some(node) = app.phone_ui.cockpit.prompt_node {
							phone_voice::enhance_input(app, node);
						}
					})}>
					<i:sparkle/><span>"Улучшить"</span>
				</button>
			</div>
		</div>
	);
	if let Some(node) = prompt {
		ui.append(field, node);
	} else {
		let node = ui!(retain ui, field =>
			<textarea class="ck-textarea" placeholder="Опиши задачу для агента на ПК…"/>
		);
		ui.set_input_value(node, &app.phone_ui.cockpit.prompt_draft);
		app.phone_ui.cockpit.prompt_node = Some(node);
	}

	// 1-tap Quote-Reply steering strip for the focused agent pane (zero Always Allow).
	if let Some(focus_pane) = live_panes
		.iter()
		.find(|p| Some(p.id) == app.session.focus_id() && p.attaches)
		.or_else(|| live_panes.iter().find(|p| p.attaches))
	{
		let pid = focus_pane.id;
		let lbl = focus_pane.label.clone();
		let busy = focus_pane.busy;
		mount_steer_card(app, page, pid, &lbl, busy);
	}

	if let Some(err) = projects_err {
		ui!(retain &mut app.ui, page => <div class="ck-note err">{err}</div>);
	}

	let launch_label = if agent == AgentKind::Carly {
		String::from("Открыть в Carly (черновик)")
	} else if selected_pane.is_some() {
		format!("Отправить в выбранный чат ({selected_cwd_label})")
	} else if in_tab {
		format!("Открыть сплит {} в {selected_cwd_label}", agent.label())
	} else {
		format!("Открыть таб {} в {selected_cwd_label}", agent.label())
	};
	let launch = ui!(retain &mut app.ui, page => <div class="ck-launch"/>);
	phone_sheet::primary(&mut app.ui, launch, &launch_label, |doc| {
		super::defer(doc, launch_agent_session);
	});
}

fn push_dir_picker(app: &mut Tern) {
	rebuild_quick_dirs_from_session(app);
	let dirs = app.phone_ui.cockpit.quick_dirs.clone();
	let chosen = app.phone_ui.cockpit.selected_cwd.clone();
	phone_sheet::push(app, "Выбери папку на ПК", move |app, page| {
		let ui = &mut app.ui;
		if dirs.is_empty() {
			ui!(retain ui, page => <div class="ck-note">"Папки загружаются…"</div>);
			return;
		}
		let group = phone_sheet::group(ui, page, "Директории и репозитории");
		for d in dirs {
			let path = d.path.clone();
			let is_chosen = chosen
				.as_deref()
				.is_some_and(|c| c.trim_end_matches('/') == path.trim_end_matches('/'));
			let val = if is_chosen {
				format!("{} · ✓", d.path)
			} else {
				d.path.clone()
			};
			Row::new(d.label)
				.icon(Icon::Folder)
				.value(val)
				.on_click(move |doc| {
					let path = path.clone();
					super::defer(doc, move |app| {
						app.phone_ui.cockpit.selected_cwd = Some(path);
						app.phone_ui.cockpit.selected_target_pane = None;
						touch::haptic(app, Haptic::Selection);
						phone_sheet::pop(app);
						redraw_active(app);
					});
				})
				.mount(ui, group);
		}
	});
}

fn launch_agent_session(app: &mut Tern) {
	let ck = &app.phone_ui.cockpit;
	let prompt = ck
		.prompt_node
		.filter(|&node| app.ui.contains(node))
		.map_or(ck.prompt_draft.as_str(), |node| app.ui.input_value(node))
		.trim()
		.to_owned();
	let agent = app.phone_ui.cockpit.agent;
	if agent == AgentKind::Carly {
		phone_sheet::close(app);
		touch::haptic(app, Haptic::Success);
		app.phone_ui.cockpit.prompt_draft.clear();
		super::carly::draft(app, &prompt);
		return;
	}

	let known_home = infer_host_home(app).map(|p| p.to_string_lossy().into_owned());
	let target_pane = app.phone_ui.cockpit.selected_target_pane;
	let placement = if app.phone_ui.cockpit.placement_in_tab {
		AgentPlacement::Split
	} else {
		AgentPlacement::NewTab
	};

	// Delivery-time busy re-evaluation if targeting an existing idle pane.
	if let Some(pane_id) = target_pane
		&& let Some(pane) = app.session.pane(pane_id)
		&& !pane.busy()
		&& !pane.working()
		&& !pane.agent.pending
		&& (pane.is_agent() || super::surface::attaches(pane))
	{
		phone_sheet::close(app);
		app.phone_ui.cockpit.prompt_draft.clear();
		if prompt.is_empty() {
			app.session.focus(pane_id);
			touch::haptic(app, Haptic::Selection);
			app.render();
		} else {
			send_steer_to_pane(app, pane_id, &prompt, true);
		}
		return;
	}

	let cwd = app
		.phone_ui
		.cockpit
		.selected_cwd
		.as_deref()
		.filter(|s| !s.trim().is_empty())
		.map(PathBuf::from)
		.or_else(|| selected_worktree(&app.phone_ui.cockpit).map(|w| PathBuf::from(&w.path)))
		.or_else(|| known_home.as_deref().map(PathBuf::from))
		.unwrap_or_else(|| app.session.start_dir());

	let cmd = agent.command_for_dir(&cwd, known_home.as_deref());
	phone_sheet::close(app);
	touch::haptic(app, Haptic::Success);

	if prompt.is_empty() {
		let _ = app.session.new_agent(cwd, cmd, Some(placement));
		app.render();
		return;
	}
	match crate::plugins::ops::agents::start(
		app,
		cwd,
		Some(cmd),
		prompt,
		Some(placement),
		false,
	) {
		Ok(_) => {
			app.phone_ui.cockpit.prompt_draft.clear();
			app.render();
		},
		Err(err) => {
			toast_level(&mut app.ui, ToastLevel::Error, "Не удалось запустить агента", &err);
		},
	}
}

// ── Native GitLab MR & Release Gate ──────────────────────────────────────────

fn fetch_mrs(app: &mut Tern, repo: String) {
	let host = active_host(app);
	let Ok(endpoint) = resolve_endpoint(app) else {
		return;
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		app.phone_ui.cockpit.mrs_err =
			Some(String::from("Подключи Companion в Настройках → Подключения"));
		return;
	}
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-mrs", move || {
		let res = companion::list_mrs(&endpoint, &bearer, &repo, "opened");
		Reply::Mrs { host, repo, res }
	});
}

fn render_gitlab(app: &mut Tern, page: NodeId) {
	clear_children(app, page);
	let gitlab_repos: Vec<ProjectInfo> = app
		.phone_ui
		.cockpit
		.projects
		.iter()
		.filter(|p| p.forge == "gitlab")
		.cloned()
		.collect();
	let active_repo = app.phone_ui.cockpit.gitlab_repo.clone().unwrap_or_default();
	let mrs = app.phone_ui.cockpit.mrs.clone();
	let mrs_err = app.phone_ui.cockpit.mrs_err.clone();
	let proj_err = app.phone_ui.cockpit.projects_err.clone();
	let host = active_host(app);

	let ui = &mut app.ui;
	if gitlab_repos.is_empty() {
		let note = proj_err.unwrap_or_else(|| String::from("Загружаю репозитории GitLab…"));
		ui!(retain ui, page => <div class="ck-note">{note}</div>);
		return;
	}

	let repo_group = phone_sheet::group(ui, page, "Репозиторий GitLab");
	for proj in &gitlab_repos {
		let id = proj.id.clone();
		let selected = id == active_repo;
		Row::new(id.clone())
			.icon(Icon::TileGit)
			.value(if selected {
				format!("{} · ✓", proj.default_branch)
			} else {
				proj.default_branch.clone()
			})
			.on_click(move |doc| {
				let repo = id.clone();
				super::defer(doc, move |app| {
					app.phone_ui.cockpit.gitlab_repo = Some(repo.clone());
					app.phone_ui.cockpit.mrs.clear();
					touch::haptic(app, Haptic::Selection);
					fetch_mrs(app, repo);
					redraw_active(app);
				});
			})
			.mount(ui, repo_group);
	}

	phone_sheet::section(ui, page, "Открытые MR");
	let mr_group = phone_sheet::group(ui, page, "Открытые MR");
	if let Some(err) = mrs_err {
		ui!(retain ui, page => <div class="ck-note err">{err}</div>);
	} else if mrs.is_empty() {
		let refresh_repo = active_repo.clone();
		Row::new("Нет открытых MR")
			.icon(Icon::Refresh)
			.value("Обновить")
			.on_click(move |doc| {
				let repo = refresh_repo.clone();
				super::defer(doc, move |app| {
					refresh_projects(app);
					if !repo.is_empty() {
						fetch_mrs(app, repo);
					}
				});
			})
			.mount(ui, mr_group);
	} else {
		for mr in mrs {
			let pipe = mr
				.pipeline
				.as_ref()
				.map_or("no-ci", |p| p.status.as_str());
			let label = format!("!{} {}", mr.iid, mr.title);
			let val = format!("{} → {} · {}", mr.source_branch, mr.target_branch, pipe);
			Row::new(label)
				.icon(Icon::Branch)
				.value(val)
				.chevron()
				.on_click(move |doc| {
					let mr = mr.clone();
					super::defer(doc, move |app| push_mr_detail(app, mr));
				})
				.mount(ui, mr_group);
		}
	}

	if let Some(proj) = gitlab_repos.iter().find(|p| p.id == active_repo) {
		let candidates: Vec<_> = proj
			.worktrees
			.iter()
			.filter(|w| {
				w.branch
					.as_deref()
					.is_some_and(|b| b != proj.default_branch)
			})
			.cloned()
			.collect();
		if !candidates.is_empty() {
			phone_sheet::section(ui, page, "Ветки worktrees (Push & MR)");
			let wt_group = phone_sheet::group(ui, page, "Ветки worktrees");
			for wt in candidates {
				let branch = wt.branch.clone().unwrap_or_default();
				let repo_id = proj.id.clone();
				let sha = wt.head_sha.clone();
				let wt_path = wt.path.clone();
				let is_dirty = wt.dirty;
				let val = if is_dirty {
					format!("{} · есть правки → Git", short_sha(&sha))
				} else {
					format!("{} · Push + MR", short_sha(&sha))
				};
				Row::new(branch.clone())
					.icon(if is_dirty { Icon::TileGit } else { Icon::Push })
					.value(val)
					.chevron()
					.on_click(move |doc| {
						let repo = repo_id.clone();
						let br = branch.clone();
						let sha = sha.clone();
						let path = wt_path.clone();
						super::defer(doc, move |app| {
							if is_dirty {
								// Never ask for fingerprint on a dirty worktree:
								// open Tern's native Git review to inspect & commit.
								phone_sheet::close(app);
								app.session.new_git(
									Place { host, root: PathBuf::from(path) },
									Where::Tab,
								);
								toast_level(
									&mut app.ui,
									ToastLevel::Info,
									"Есть незакоммиченные правки",
									"Проверь diff и сделай коммит в Git",
								);
								app.render();
								return;
							}
							start_biometric_push_mr(app, repo, br, sha);
						});
					})
					.mount(ui, wt_group);
			}
		}
	}
}

fn push_mr_detail(app: &mut Tern, mr: MrSummary) {
	let repo = mr.repo.clone();
	let iid = mr.iid;
	app.phone_ui.cockpit.active_mr = Some(mr);
	app.phone_ui.cockpit.active_diff = None;
	app.phone_ui.cockpit.last_merge = None;

	if let Ok(ep) = resolve_endpoint(app) {
		let creds = creds_for_active_host(app);
		if !creds.bearer.is_empty() {
			let bearer = creds.bearer;
			let r = repo.clone();
			spawn_job(app, "tern-ck-diff", move || Reply::Diff {
				repo: r.clone(),
				iid,
				res:  companion::mr_diff(&ep, &bearer, &r, iid),
			});
		}
	}

	let title = format!("MR !{iid}");
	phone_sheet::push(app, title, |app, page| {
		app.phone_ui.cockpit.mr_page = Some(page);
		render_mr_detail(app, page);
		phone_sheet::on_leave(app, |app| {
			app.phone_ui.cockpit.mr_page = None;
			app.phone_ui.cockpit.tag_input_node = None;
		});
	});
}

fn render_mr_detail(app: &mut Tern, page: NodeId) {
	if let Some(node) = app.phone_ui.cockpit.tag_input_node
		&& app.ui.contains(node)
	{
		app.phone_ui.cockpit.tag_draft = app.ui.input_value(node).to_owned();
	}
	clear_children(app, page);

	let Some(mr) = app.phone_ui.cockpit.active_mr.clone() else {
		return;
	};
	let diff = app.phone_ui.cockpit.active_diff.clone();
	let merged = app.phone_ui.cockpit.last_merge.clone();
	let tag_draft = app.phone_ui.cockpit.tag_draft.clone();
	let local_wt = find_worktree_for_branch(&app.phone_ui.cockpit, &mr.repo, &mr.source_branch);
	let host = active_host(app);

	let ui = &mut app.ui;
	let info_group = phone_sheet::group(ui, page, "Merge Request");
	Row::new(mr.title.clone())
		.icon(Icon::Branch)
		.value(format!("{} → {}", mr.source_branch, mr.target_branch))
		.mount(ui, info_group);

	Row::new("Head SHA")
		.icon(Icon::Commit)
		.value(short_sha(&mr.head_sha))
		.mount(ui, info_group);

	if let Some(wt_path) = local_wt.clone() {
		Row::new("Нативный Git Review (ветка на ПК)")
			.icon(Icon::TileGit)
			.value("Diff · История")
			.chevron()
			.on_click(move |doc| {
				let path = wt_path.clone();
				super::defer(doc, move |app| {
					phone_sheet::close(app);
					app.session.new_git(
						Place { host, root: PathBuf::from(path) },
						Where::Tab,
					);
					app.render();
				});
			})
			.mount(ui, info_group);
	}

	if let Some(pipe) = mr.pipeline.clone() {
		let repo = mr.repo.clone();
		Row::new(format!("Pipeline #{}", pipe.id))
			.icon(Icon::Activity)
			.value(pipe.status.clone())
			.chevron()
			.on_click(move |doc| {
				let repo = repo.clone();
				super::defer(doc, move |app| push_pipeline(app, repo, pipe.id));
			})
			.mount(ui, info_group);
	}

	phone_sheet::section(ui, page, "Файлы в MR (LSP-просмотр)");
	let files_group = phone_sheet::group(ui, page, "Изменённые файлы");
	match diff {
		None => {
			ui!(retain ui, page => <div class="ck-note">"Загружаю список файлов MR…"</div>);
		},
		Some(d) => {
			for f in d.files.iter().take(40) {
				let path = f.new_path.clone();
				let badge = if f.new_file {
					"новый"
				} else if f.deleted_file {
					"удалён"
				} else if f.renamed_file {
					"переименован"
				} else {
					"LSP"
				};
				let wt_base = local_wt.clone();
				Row::new(path.clone())
					.icon(Icon::File)
					.value(badge)
					.chevron()
					.on_click(move |doc| {
						let rel = path.clone();
						let base = wt_base.clone();
						super::defer(doc, move |app| {
							if let Some(base) = base {
								let full = PathBuf::from(base).join(&rel);
								phone_sheet::close(app);
								let _ = super::file::open(
									app,
									Open {
										file: FileRef { host, path: full },
										line: None,
										col:  None,
										how:  Where::Tab,
									},
								);
								app.render();
							} else {
								toast_level(
									&mut app.ui,
									ToastLevel::Info,
									"Нет локального worktree",
									"Открой ветку на ПК для LSP-просмотра",
								);
							}
						});
					})
					.mount(ui, files_group);
			}
			if d.truncated {
				ui!(retain ui, page => <div class="ck-note">"Список файлов обрезан (большой MR)."</div>);
			}
		},
	}

	if let Some(m) = merged {
		phone_sheet::section(ui, page, "Релиз-тег от dev");
		let mut tag_in = NodeId::default();
		let dev_sha = m.dev_head_sha.clone();
		let target_branch = mr.target_branch.clone();
		let repo = mr.repo.clone();
		ui!(retain ui, page =>
			<div class="ck-pad">
				<div class="ck-note">{format!("dev HEAD: {}", short_sha(&dev_sha))}</div>
				<div class="ck-field-wrap">
					<span class="ck-label">"Имя релиз-тега"</span>
					<input ref={&mut tag_in} class="ck-input" type="text" placeholder="release-1.0.0" autocomplete="off" spellcheck="false"/>
				</div>
			</div>
		);
		ui.set_input_value(tag_in, &tag_draft);
		app.phone_ui.cockpit.tag_input_node = Some(tag_in);

		phone_sheet::primary(
			&mut app.ui,
			page,
			"Создать релиз-тег (Биометрия)",
			move |doc| {
				let repo = repo.clone();
				let target_branch = target_branch.clone();
				let dev_sha = dev_sha.clone();
				super::defer(doc, move |app| {
					let tag_name = app
						.phone_ui
						.cockpit
						.tag_input_node
						.map(|n| app.ui.input_value(n).trim().to_owned())
						.unwrap_or_default();
					start_biometric_tag(app, repo, tag_name, target_branch, dev_sha);
				});
			},
		);
	} else {
		// Quick quote-reply steering for the focused agent pane right above the
		// hardware-gated Merge CTA (Always Allow stays strictly PC-only).
		let live_panes = live_desktop_panes(app);
		if let Some(agent_pane) = live_panes
			.iter()
			.find(|p| Some(p.id) == app.session.focus_id() && p.attaches)
			.or_else(|| live_panes.iter().find(|p| p.attaches))
		{
			let pid = agent_pane.id;
			let lbl = agent_pane.label.clone();
			let busy = agent_pane.busy;
			mount_steer_card(app, page, pid, &lbl, busy);
		}
		let mr_for_merge = mr.clone();
		let merge_label = format!("Смержить !{} в {} (Биометрия)", mr.iid, mr.target_branch);
		phone_sheet::primary(&mut app.ui, page, &merge_label, move |doc| {
			let mr = mr_for_merge.clone();
			super::defer(doc, move |app| start_biometric_merge(app, mr));
		});
	}
}

fn push_pipeline(app: &mut Tern, repo: String, pipeline_id: u64) {
	app.phone_ui.cockpit.active_pipeline = None;
	fetch_pipeline(app, repo.clone(), pipeline_id);
	phone_sheet::push(app, format!("Pipeline #{pipeline_id}"), move |app, page| {
		app.phone_ui.cockpit.pipeline_page = Some(page);
		render_pipeline(app, page);
		phone_sheet::on_leave(app, |app| {
			app.phone_ui.cockpit.pipeline_page = None;
		});
	});
}

fn fetch_pipeline(app: &mut Tern, repo: String, pipeline_id: u64) {
	let Ok(ep) = resolve_endpoint(app) else {
		return;
	};
	let creds = creds_for_active_host(app);
	if creds.bearer.is_empty() {
		return;
	}
	let bearer = creds.bearer;
	spawn_job(app, "tern-ck-pipe", move || {
		Reply::Pipeline(companion::pipeline_detail(&ep, &bearer, &repo, pipeline_id))
	});
}

fn render_pipeline(app: &mut Tern, page: NodeId) {
	clear_children(app, page);
	let Some(detail) = app.phone_ui.cockpit.active_pipeline.clone() else {
		ui!(retain &mut app.ui, page => <div class="ck-note">"Загружаю pipeline и jobs…"</div>);
		return;
	};
	let ui = &mut app.ui;
	let head = phone_sheet::group(ui, page, "Статус пайплайна");
	let repo = detail.repo.clone();
	let pid = detail.id;
	Row::new(format!("{} · {}", detail.ref_name, detail.status))
		.icon(Icon::Activity)
		.value("Обновить")
		.on_click(move |doc| {
			let repo = repo.clone();
			super::defer(doc, move |app| fetch_pipeline(app, repo, pid));
		})
		.mount(ui, head);

	phone_sheet::section(ui, page, "Jobs");
	let jobs_group = phone_sheet::group(ui, page, "Jobs");
	for job in detail.jobs {
		let is_manual = job.manual && job.playable;
		let label = format!("{} ({})", job.name, job.stage);
		let val = if is_manual {
			format!("{} · Play ▶", job.status)
		} else {
			job.status.clone()
		};
		let mut row = Row::new(label)
			.icon(if is_manual { Icon::Play } else { Icon::Check })
			.value(val);
		if is_manual {
			let repo = detail.repo.clone();
			let sha = detail.sha.clone();
			let jid = job.id;
			let jname = job.name.clone();
			row = row.chevron().on_click(move |doc| {
				let repo = repo.clone();
				let sha = sha.clone();
				let jname = jname.clone();
				super::defer(doc, move |app| {
					start_biometric_play_job(app, repo, pid, jid, jname, sha);
				});
			});
		}
		row.mount(ui, jobs_group);
	}
}

// ── Biometric-signed GitLab mutations ────────────────────────────────────────

fn start_biometric_push_mr(app: &mut Tern, repo: String, branch: String, sha: String) {
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", "Подключи хост");
		return;
	};
	let creds = creds_for_active_host(app);
	let target_id = format!("{repo}:branch:{branch}");
	let title = format!("Push & MR: {branch}");
	let subtitle = format!("{repo} @ {}", short_sha(&sha));
	spawn_job(app, "tern-ck-push", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				"gitlab:push_mr",
				&target_id,
				&sha,
			)?;
			let sig = platform_sign_blocking(&title, &subtitle, &ch.canonical_payload)?;
			companion::push_mr(
				&ep,
				&creds.bearer,
				&creds.device_id,
				&ch.nonce,
				&sha,
				&sig,
				&repo,
				&branch,
			)
		})();
		Reply::Pushed(res)
	});
}

fn start_biometric_merge(app: &mut Tern, mr: MrSummary) {
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", "Подключи хост");
		return;
	};
	let creds = creds_for_active_host(app);
	let repo = mr.repo;
	let iid = mr.iid;
	let sha = mr.head_sha;
	let target_id = format!("{repo}!{iid}");
	let title = format!("Merge !{iid} → {}", mr.target_branch);
	let subtitle = format!("{repo} · SHA {}", short_sha(&sha));
	spawn_job(app, "tern-ck-merge", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				"gitlab:merge_mr",
				&target_id,
				&sha,
			)?;
			let sig = platform_sign_blocking(&title, &subtitle, &ch.canonical_payload)?;
			companion::merge_mr(&ep, &creds.bearer, &creds.device_id, &ch.nonce, &sha, &sig, &repo, iid)
		})();
		Reply::Merged { repo, iid, res }
	});
}

fn start_biometric_tag(
	app: &mut Tern,
	repo: String,
	tag_name: String,
	ref_name: String,
	dev_sha: String,
) {
	if tag_name.is_empty() {
		toast_level(&mut app.ui, ToastLevel::Error, "Пустой тег", "Введи имя релиз-тега");
		return;
	}
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", "Подключи хост");
		return;
	};
	let creds = creds_for_active_host(app);
	let target_id = format!("{repo}:{tag_name}");
	let title = format!("Релиз-тег {tag_name}");
	let subtitle = format!("{repo} ({ref_name} @ {})", short_sha(&dev_sha));
	spawn_job(app, "tern-ck-tag", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				"gitlab:create_tag",
				&target_id,
				&dev_sha,
			)?;
			let sig = platform_sign_blocking(&title, &subtitle, &ch.canonical_payload)?;
			companion::create_tag(
				&ep,
				&creds.bearer,
				&creds.device_id,
				&ch.nonce,
				&dev_sha,
				&sig,
				&repo,
				&tag_name,
				&ref_name,
			)
		})();
		Reply::Tagged(res)
	});
}

fn start_biometric_play_job(
	app: &mut Tern,
	repo: String,
	pipeline_id: u64,
	job_id: u64,
	job_name: String,
	sha: String,
) {
	let Ok(ep) = resolve_endpoint(app) else {
		toast_level(&mut app.ui, ToastLevel::Error, "Нет туннеля", "Подключи хост");
		return;
	};
	let creds = creds_for_active_host(app);
	let target_id = format!("{repo}#{job_id}");
	let title = format!("Запустить job: {job_name}");
	let subtitle = format!("{repo} · SHA {}", short_sha(&sha));
	spawn_job(app, "tern-ck-play", move || {
		let res = (|| {
			let ch = companion::challenge(
				&ep,
				&creds.bearer,
				&creds.device_id,
				"gitlab:play_job",
				&target_id,
				&sha,
			)?;
			let sig = platform_sign_blocking(&title, &subtitle, &ch.canonical_payload)?;
			companion::play_job(
				&ep,
				&creds.bearer,
				&creds.device_id,
				&ch.nonce,
				&sha,
				&sig,
				&repo,
				job_id,
			)
		})();
		Reply::Played { repo, pipeline_id, res }
	});
}

fn find_worktree_for_branch(ck: &Cockpit, repo: &str, branch: &str) -> Option<String> {
	let proj = ck.projects.iter().find(|p| p.id == repo)?;
	if let Some(wt) = proj
		.worktrees
		.iter()
		.find(|w| w.branch.as_deref() == Some(branch))
	{
		return Some(wt.path.clone());
	}
	Some(proj.path.clone())
}

fn short_sha(sha: &str) -> &str {
	sha.get(..8).unwrap_or(sha)
}

// ── Android / non-Android hardware bridge shims ──────────────────────────────

#[cfg(target_os = "android")]
fn platform_ensure_biometric_key() -> Result<String, String> {
	stencil_platform::android::device_bridge::ensure_biometric_public_key()
}

#[cfg(not(target_os = "android"))]
fn platform_ensure_biometric_key() -> Result<String, String> {
	Err(String::from("Аппаратная биометрия доступна только на Android"))
}

#[cfg(target_os = "android")]
pub(super) fn platform_sign_blocking(
	title: &str,
	subtitle: &str,
	payload: &str,
) -> Result<String, String> {
	let rx = stencil_platform::android::device_bridge::sign_biometric(title, subtitle, payload)?;
	rx.recv()
		.map_err(|_| String::from("канал биометрии закрыт"))?
}

#[cfg(not(target_os = "android"))]
pub(super) fn platform_sign_blocking(
	_title: &str,
	_subtitle: &str,
	_payload: &str,
) -> Result<String, String> {
	Err(String::from("Подпись отпечатком доступна только на Android"))
}

#[cfg(test)]
mod agent_command_tests {
	use std::path::Path;

	use super::*;

	#[test]
	fn project_refresh_preserves_the_dictation_target_until_the_sheet_is_closed() {
		use crate::{session::Session, settings::Settings};

		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		app.ui.set_viewport(390.0, 844.0, 1.0);
		phone::Script::Phone(None).run(&mut app).expect("phone");
		app.render();
		phone_sheet::open(&mut app, Spec::new("Новый агент"), |app, parts| {
			app.phone_ui.cockpit.session_page = Some(parts.page);
			render_new_session(app, parts.page);
			phone_sheet::on_leave(app, on_sheet_closed);
		});
		let editor = app.phone_ui.cockpit.prompt_node.unwrap();
		app.ui.set_input_value(editor, "Проверь");
		app.ui.focus(editor);
		let host = active_host(&app);
		let seq = app.phone_ui.cockpit.projects_gen;
		handle_reply(&mut app, Reply::Projects { host, seq, res: Ok(Vec::new()) });
		redraw_active(&mut app);
		assert_eq!(app.ui.query_all(".ck-textarea").unwrap(), [editor]);
		assert_eq!(app.ui.focused(), Some(editor));
		assert_eq!(app.ui.input_value(editor), "Проверь");
		phone_sheet::close(&mut app);
		assert_eq!(app.phone_ui.cockpit.prompt_node, None);
		assert_eq!(app.phone_ui.cockpit.prompt_draft, "Проверь");
	}

	#[test]
	fn agy_is_default_and_omp_uses_allow_home_in_home_dir() {
		assert_eq!(AgentKind::default(), AgentKind::Agy);
		assert_eq!(AgentKind::Agy.command(), acp_command("agy"));
		assert!(AgentKind::Agy.command().starts_with("tern acp "));
		assert_ne!(AgentKind::Agy.command(), "agy");
		assert_eq!(AgentKind::Omp.command(), "omp");
		assert_eq!(
			AgentKind::Omp.command_for_dir(Path::new("/home/q"), Some("/home/q")),
			"omp --allow-home"
		);
		assert_eq!(
			AgentKind::Omp.command_for_dir(Path::new("~"), None),
			"omp --allow-home"
		);
		assert_eq!(
			AgentKind::Omp.command_for_dir(Path::new("/home/q/dev/work/p2p-frontend"), Some("/home/q")),
			"omp"
		);
	}

	#[test]
	fn worktree_paths_are_excluded_from_quick_dirs() {
		assert!(is_worktree_path("/home/q/dev/qol/workflow/tern/.worktrees/feat-x"));
		assert!(is_worktree_path("/home/q/dev/work/p2p-frontend/.worktrees"));
		assert!(!is_worktree_path("/home/q/dev/work/p2p-frontend"));
		assert!(!is_worktree_path("/home/q"));
		assert_eq!(short_dir_label("/home/q", Some("/home/q")), "~");
		assert_eq!(short_dir_label("/home/q/dev/work/p2p-frontend", Some("/home/q")), "p2p-frontend");
	}

	#[test]
	fn steer_chips_provide_quote_replies_and_never_offer_always_allow() {
		assert!(QUOTE_STEER_CHIPS.iter().any(|c| c.label == "> A" && c.payload == "> A"));
		assert!(QUOTE_STEER_CHIPS.iter().any(|c| c.label == "> B" && c.payload == "> B"));
		assert!(QUOTE_STEER_CHIPS.iter().any(|c| c.label == "> C" && c.payload == "> C"));
		for chip in QUOTE_STEER_CHIPS.iter().chain(SHORT_STEER_CHIPS.iter()) {
			let l = chip.label.to_ascii_lowercase();
			let p = chip.payload.to_ascii_lowercase();
			assert!(!l.contains("always") && !p.contains("always"));
		}
	}
}

#[cfg(test)]
mod pair_vault_tests {
	use super::*;

	#[test]
	fn unpaired_signature_check_shows_recovery_inside_the_open_sheet() {
		use crate::{session::Session, settings::Settings};

		stencil_secrets::boot(stencil_window::Mode::Headless);
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let page = app.ui.body();
		render_setup(&mut app, page);
		let status = app.ui.get_element_by_id("ck-vault-status").expect("status");
		let initial = app.ui.text_content(status);
		check_device_signature(&mut app);
		let message = app.ui.text_content(status);
		assert_ne!(message, initial);
		assert!(message.contains("не привязан") && message.contains("код Companion"));
	}

	#[test]
	fn saving_another_device_clears_verification_and_ignores_the_previous_reply() {
		use crate::{session::Session, settings::Settings};

		stencil_secrets::boot(stencil_window::Mode::Headless);
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let host = active_host(&app);
		let page = app.ui.body();
		render_setup(&mut app, page);
		let status = app.ui.get_element_by_id("ck-vault-status").expect("status");
		let success = |seq| Reply::SignatureChecked { host, seq, res: Ok(()) };
		let seq = app.phone_ui.cockpit.signature_gen;
		handle_reply(&mut app, success(seq));
		redraw_active(&mut app);
		let verified = app.ui.text_content(status);
		assert!(verified.contains("ПК принял подпись"));

		let creds = Credentials { bearer: "test-token".into(), device_id: "other".into() };
		save_creds_for_active_host(&mut app, &creds).expect("save");
		assert_ne!(app.ui.text_content(status), verified);
		handle_reply(&mut app, success(seq));
		redraw_active(&mut app);
		assert_ne!(app.ui.text_content(status), verified);
		assert!(app.phone_ui.cockpit.status_line.is_none());
	}

	#[test]
	fn only_the_six_digits_companion_accepts_rotate_the_dial() {
		let mut buf = [0; 6];
		for (raw, digits, angle) in [
			("123-456", "123456", 360.0),
			("00 9", "009", 180.0),
			("ab 9", "9", 60.0),
			("987654321", "987654", 360.0),
			("аб-４", "", 0.0),
		] {
			let code = pair_digits(raw, &mut buf);
			assert_eq!(code, digits);
			assert_eq!(pair_dial_degrees(code.len()), angle);
		}
	}

	#[test]
	fn editing_the_pair_code_reveals_the_button_in_a_keyboard_sized_sheet() {
		use stencil_ui::{InputEvent, Tag};

		use crate::{session::Session, settings::Settings};

		stencil_secrets::boot(stencil_window::Mode::Headless);
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let page = app.ui.create(Tag::Div);
		app.ui.append(app.ui.body(), page);
		app.ui.add_class(page, "ps-body");
		app.ui.set_style(page, "height:360px;overflow:auto");
		render_setup(&mut app, page);
		let stage = app.phone_ui.cockpit.pair_stage_node.unwrap();
		app.ui.set_style(stage, "margin-top:200px;height:300px");
		let input = app.phone_ui.cockpit.pair_code_node.unwrap();
		app.ui.focus(input);
		app.ui.update(0.0);
		let clipped = |ui: &stencil_ui::Document| {
			ui.rect_now(stage).raw().bottom() > ui.rect_now(page).raw().bottom() + 0.5
		};
		assert!(clipped(&app.ui));
		assert!(app.ui.handle_input(InputEvent::Paste("012-345".into())));
		app.drain_deferred();
		app.ui.update(100.0);
		assert!(!clipped(&app.ui));
		assert_eq!(app.ui.focused(), Some(input));
	}

	#[test]
	fn pairing_has_one_numeric_editor_for_typing_pasting_and_deleting() {
		use stencil_ui::{AttrValue, EditCommand, InputEvent};

		use crate::{session::Session, settings::Settings};

		stencil_secrets::boot(stencil_window::Mode::Headless);
		let mut app = Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true));
		let page = app.ui.body();
		render_setup(&mut app, page);
		let field = app.phone_ui.cockpit.pair_code_node.unwrap();
		assert_eq!(app.ui.query_all(".ck-vault-stage input").unwrap(), [field]);
		assert_eq!(
			app.ui
				.text_content(page)
				.matches("Привязать по коду")
				.count(),
			1
		);
		assert_eq!(app.ui.query_all(".ck-dial input").unwrap(), [field]);
		assert_eq!(
			app.ui
				.attr(field, "inputmode")
				.and_then(AttrValue::text)
				.as_deref(),
			Some("numeric")
		);
		let device = app.phone_ui.cockpit.device_node.unwrap();
		app.ui.focus(device);
		assert!(app.ui.click(field));
		assert_eq!(app.ui.focused(), Some(field));
		for (event, expected) in [
			(InputEvent::Text("0".into()), "0"),
			(InputEvent::Paste("12-345".into()), "012345"),
			(InputEvent::Text("6".into()), "012345"),
			(InputEvent::Command(EditCommand::DeleteBackward), "01234"),
			(InputEvent::Text("x".into()), "01234"),
			(InputEvent::Text("9".into()), "012349"),
		] {
			assert!(app.ui.handle_input(event));
			app.drain_deferred();
			assert_eq!(app.ui.input_value(field), expected);
			for (i, slot) in app.phone_ui.cockpit.pair_slots.iter().enumerate() {
				let slot = slot.unwrap();
				assert_eq!(app.ui.text_content(slot), expected.get(i..i + 1).unwrap_or("·"));
				let active = app.ui.attr(slot, "data-active").and_then(AttrValue::text);
				assert_eq!(active.as_deref() == Some("true"), i == expected.len());
			}
		}
		app.ui.select_input(field);
		assert!(app.ui.handle_input(InputEvent::Paste("00-3".into())));
		app.drain_deferred();
		assert_eq!(app.ui.input_value(field), "003");
		app.ui.focus(device);
		claim_pairing_code_from_form(&mut app);
		assert_eq!(app.ui.focused(), Some(field), "incomplete codes stay local");
	}
}

#[cfg(test)]
mod setup_toggle_tests {
	use stencil_ui::Document;

	use super::*;

	#[test]
	fn setup_labels_reflect_live_lock_and_overlay_permission_states() {
		assert_eq!(setup_lock_label(true), "Вкл");
		assert_eq!(setup_lock_label(false), "Выкл");

		assert_eq!(setup_overlay_label(false, false), "Выкл");
		assert_eq!(setup_overlay_label(false, true), "Выкл");
		assert_eq!(setup_overlay_label(true, false), "Нужно право");
		assert_eq!(setup_overlay_label(true, true), "Вкл");

		assert!(next_overlay_enabled(false, false));
		assert!(next_overlay_enabled(false, true));
		assert!(next_overlay_enabled(true, false));
		assert!(!next_overlay_enabled(true, true));
	}

	#[test]
	fn set_row_value_updates_mounted_row_in_place() {
		let mut ui = Document::new();
		let body = ui.body();
		let group = phone_sheet::group(&mut ui, body, "Overlay");
		let row = Row::new("Плавающий кружок Carly")
			.value(setup_overlay_label(false, false))
			.mount(&mut ui, group);

		phone_sheet::set_row_value(&mut ui, row, setup_overlay_label(true, false));
		let val_node = ui
			.children(row)
			.iter()
			.copied()
			.find(|&n| ui.has_class(n, "ps-val"))
			.expect("mounted row should have .ps-val");
		assert_eq!(ui.text_content(val_node), "Нужно право");

		phone_sheet::set_row_value(&mut ui, row, setup_overlay_label(true, true));
		assert_eq!(ui.text_content(val_node), "Вкл");
	}
}
