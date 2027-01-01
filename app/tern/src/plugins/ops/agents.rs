//! Agent blocks as Carly's `inspect agents` and `cx.agents:list()` see them.
//!
//! Also the prompts Carly and plugins give them: an agent started with
//! its first prompt (`cx.agents:start`, Carly's `agents` tool), a prompt for
//! one running (`cx.agents:ask`), each delivered once the program is ready
//! for it.

use std::path::{Path, PathBuf};
#[cfg(native)]
use std::{fs::File, io::Read as _};

use serde_json::{Value as Json, json};
#[cfg(native)]
use stencil_filetype::clipboard::{PICTURE_HEAD, sniff_picture};
use stencil_term::surface::{Document, Kind, Node, Surface, part};

use crate::{
	session::{AgentOrigin, Pane, Session, hosts, shell_events::SessionHandle},
	settings::AgentPlacement,
	view::{Tern, read::Caps},
};

/// A surface node's `role` prop (`omp.tool.edit`, …), empty without one.
pub fn role(node: &Node) -> &str {
	node
		.props()
		.get("role")
		.and_then(Json::as_str)
		.unwrap_or("")
}

/// Plain message content, excluding UI chrome, finished thoughts, omp's turn
/// extras (`omp.user.tool…`, `omp.user.time`) and tool output.
pub fn text(doc: &Document, node: &Node, out: &mut String) {
	let r = role(node);
	if (part::chat(node) == Some(part::Chat::Thought) && !part::live(node))
		|| r.starts_with("omp.user.tool")
		|| r == "omp.user.time"
		|| node.kind() == Kind::Tool
	{
		return;
	}
	if let Some(value) = node.props().get("text").and_then(Json::as_str) {
		out.push_str(value);
		out.push('\n');
	} else if let Some(spans) = node.props().get("spans").and_then(Json::as_array) {
		for span in spans {
			if let Some(value) = span.get("t").and_then(Json::as_str) {
				out.push_str(value);
			}
		}
		out.push('\n');
	}
	for child in doc.children(node) {
		text(doc, child, out);
	}
}

/// The plain text of `node`'s subtree, without UI chrome, finished thoughts
/// and tool output.
pub fn content(doc: &Document, node: &Node) -> String {
	let mut value = String::new();
	text(doc, node, &mut value);
	value.truncate(value.trim_end().len());
	value
}

/// The first shown node at or below `node` (depth first) that passes `test`.
pub fn find<'a>(
	doc: &'a Document,
	node: &'a Node,
	test: &impl Fn(&Node) -> bool,
) -> Option<&'a Node> {
	if node.props().get("hidden").and_then(Json::as_bool) == Some(true) {
		return None;
	}
	if test(node) {
		return Some(node);
	}
	doc.children(node).find_map(|child| find(doc, child, test))
}

/// The chat surface ([`Surface::chat`]) of agent `pane`, live or ended.
pub fn chat(pane: &Pane) -> Option<&Surface> {
	pane
		.term
		.as_ref()
		.or(pane.ended.as_ref())?
		.screen()
		.surfaces()
		.iter()
		.rev()
		.find(|surface| surface.chat())
}

/// Whether the agent's program is gone: its state's `exited`, without the
/// walk of the chat for open prompts.
pub const fn exited(pane: &Pane) -> bool {
	pane.exited.is_some() || pane.error.is_some() || pane.ended.is_some()
}

/// Where a new agent block opens, by name (`split`/`beside`, `tab`/
/// `new_tab`, `replace_if_alone`).
///
/// # Errors
///
/// Another name.
pub fn placement(how: &str) -> Result<AgentPlacement, String> {
	match how {
		"split" | "beside" => Ok(AgentPlacement::Split),
		"tab" | "new_tab" => Ok(AgentPlacement::NewTab),
		"replace_if_alone" => Ok(AgentPlacement::ReplaceIfAlone),
		_ => Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.how_must_be_split_tab_or_replace").into_owned(),
		),
	}
}

/// Whether `dir` resolves to the current user's `$HOME` (`~`).
pub fn is_home_dir(dir: &Path) -> bool {
	let home = crate::session::home_dir();
	if dir == home {
		return true;
	}
	match (std::fs::canonicalize(dir), std::fs::canonicalize(&home)) {
		(Ok(a), Ok(b)) => a == b,
		_ => false,
	}
}

/// Ensures `omp` launched in `$HOME` (`~`) receives `--allow-home` so it stays
/// in `~` instead of switching to a temporary directory.
pub fn normalize_omp_home_command(command: &str, cwd: &Path) -> String {
	let trimmed = command.trim();
	if crate::program::Program::of_line(trimmed) == crate::program::Program::Omp
		&& is_home_dir(cwd)
		&& !trimmed.split_whitespace().any(|tok| tok == "--allow-home")
	{
		format!("{trimmed} --allow-home")
	} else {
		trimmed.to_owned()
	}
}

/// Builds the launch command for `agent` (`"agy"` default, `"omp"` with
/// automatic `--allow-home` when `cwd == ~`).
pub fn agent_command_for(agent: &str, cwd: &Path) -> String {
	let clean = agent.trim().to_ascii_lowercase();
	match clean.as_str() {
		"omp" => normalize_omp_home_command("omp", cwd),
		"" | "agy" | "antigravity" => acp_command_line("agy"),
		other => acp_command_line(other),
	}
}

fn acp_command_line(id: &str) -> String {
	#[cfg(desktop)]
	{
		crate::agents::acp_command(id)
	}
	#[cfg(not(desktop))]
	{
		stencil_i18n::tr!("cli.agents.tern_acp", id = stencil_i18n::Arg::display(&id))
	}
}

/// Options for [`start_with_options`]: programmatic launch with optional
/// attachments, focus-independent draft-only staging, and chat origin binding.
#[derive(Clone, Debug, Default)]
pub struct StartOptions {
	/// Directory to start the agent in.
	pub cwd:         PathBuf,
	/// Explicit command line (`None`: Settings' `agent_command`).
	pub command:     Option<String>,
	/// Optional prompt text to stage or submit once ready.
	pub prompt:      Option<String>,
	/// Optional local attachment paths (pictures sent via per-image OSC 5522).
	pub attachments: Vec<PathBuf>,
	/// True: stage editable draft without submitting or stealing focus.
	pub draft_only:  bool,
	/// Where the new block opens (`None`: Settings' `agent_placement`).
	pub placement:   Option<AgentPlacement>,
	/// Marks a Carly-owned turn.
	pub carly:       bool,
	/// Optional Telegram/handoff origin to record in `tern-objects`.
	pub origin:      Option<AgentOrigin>,
}

/// Starts an agent block running `command` in `cwd` on the current host.
///
/// `command` is Settings' agent command when `None`; the block is placed as
/// `placement` says (Settings' when `None`), its first prompt `prompt`
/// delivered once it is ready; `carly` marks Carly's turn
/// ([`Pane::carly_turn`]). Its pane id.
///
/// # Errors
///
/// A blank command, directory or prompt.
pub fn start(
	app: &mut Tern,
	cwd: PathBuf,
	command: Option<String>,
	prompt: String,
	placement: Option<AgentPlacement>,
	carly: bool,
) -> Result<u64, String> {
	let command = command.unwrap_or_else(|| app.session.settings.agent_command.clone());
	launchable(&command, &cwd, &prompt)?;
	let command = normalize_omp_home_command(&command, &cwd);
	let id = app.session.new_agent(cwd, command, placement);
	queue(app, id, prompt, carly);
	Ok(id)
}

/// Starts an agent block with optional attachments, focus-independent
/// draft-only staging (`ev: "draft"` / `"edit"`), and `origin` metadata.
///
/// # Errors
///
/// A blank command or directory, or neither prompt nor attachments supplied.
pub fn start_with_options(app: &mut Tern, opts: StartOptions) -> Result<u64, String> {
	let raw_cmd = opts
		.command
		.unwrap_or_else(|| app.session.settings.agent_command.clone());
	let command = normalize_omp_home_command(&raw_cmd, &opts.cwd);
	let prompt = opts
		.prompt
		.map(|p| p.trim().to_owned())
		.filter(|p| !p.is_empty());
	if command.is_empty() || opts.cwd.as_os_str().is_empty() {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.agent_command_cwd_and_prompt_must_not")
				.into_owned(),
		);
	}
	if prompt.is_none() && opts.attachments.is_empty() {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.agent_prompt_must_not_be_blank").into_owned(),
		);
	}
	let id = app.session.new_agent(opts.cwd, command, opts.placement);
	let pane = app.session.pane_mut(id).expect("new agent");
	pane.agent.prompt = prompt;
	pane.agent.attachments = opts.attachments;
	pane.agent.draft_only = opts.draft_only;
	pane.agent.pending = !opts.draft_only;
	pane.agent.carly_turn = opts.carly;
	pane.agent.origin = opts.origin;
	app.session.wake_pane(id);
	poll(&mut app.session);
	Ok(id)
}

/// Stages `prompt` and/or `attachments` into an existing agent pane `id`
/// without requiring focus (focus-independent per-image OSC 5522 + TSP
/// `ev: "draft"` / `"edit"`, or `ev: "send"` when `!draft_only`).
///
/// # Errors
///
/// Pane missing, exited, failing, already carrying queued work, or not
/// ready now. A handoff to an existing chat must not outlive its editor.
pub fn stage_into_existing_pane(
	session: &mut Session,
	id: u64,
	prompt: Option<String>,
	attachments: Vec<PathBuf>,
	draft_only: bool,
	origin: Option<AgentOrigin>,
) -> Result<(), String> {
	let prompt = prompt
		.map(|p| p.trim().to_owned())
		.filter(|p| !p.is_empty());
	if prompt.is_none() && attachments.is_empty() {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.agent_prompt_must_not_be_blank").into_owned(),
		);
	}
	let pane = session
		.pane_mut(id)
		.ok_or_else(|| stencil_i18n::tr!("cli.plugins_ops_agents.agent_gone").into_owned())?;
	if exited(pane) {
		return Err(stencil_i18n::tr!("cli.plugins_ops_agents.agent_has_exited").into_owned());
	}
	if let Some(error) = &pane.agent.error {
		if pane.agent.prompt.is_some() || !pane.agent.attachments.is_empty() {
			return Err(error.clone());
		}
		pane.agent.error = None;
	}
	if pane.agent.prompt.is_some() || !pane.agent.attachments.is_empty() || pane.agent.pending {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.agent_already_has_a_pending_prompt")
				.into_owned(),
		);
	}
	let delivery = ready_for(pane, prompt.as_deref(), !attachments.is_empty(), draft_only, false)?
		.ok_or_else(|| String::from("Поле ввода пока недоступно"))?;
	if let Some(origin) = origin {
		pane.agent.origin = Some(origin);
	}
	deliver_staged(pane, prompt.as_deref(), &attachments, delivery);
	bind_origin_if_ready(pane);
	Ok(())
}

/// Dispatches an agent from Workplane `plane` and returns its pane id.
///
/// It runs Settings' agent command in the Workplane's directory, as a new
/// sheet at the free place nearest plane point `at`, and gets its first
/// prompt `prompt` once it is ready.
///
/// # Errors
///
/// A blank command or prompt, or `plane` is no Workplane in a tab.
pub fn dispatch(
	app: &mut Tern,
	plane: u64,
	at: stencil_math::Vec2,
	prompt: String,
) -> Result<u64, String> {
	let command = app.session.settings.agent_command.clone();
	let cwd = app
		.session
		.pane(plane)
		.map_or_default(|p| p.dir.path.clone());
	launchable(&command, &cwd, &prompt)?;
	let id = app
		.session
		.dispatch(plane, Some(at), cwd, Some(command))
		.ok_or_else(|| {
			stencil_i18n::tr!(
				"cli.plugins_ops_agents.block_is_no_workplane",
				id = stencil_i18n::Arg::display(&plane),
			)
		})?;
	queue(app, id, prompt, false);
	Ok(id)
}

/// Whether an agent can start as `command` in `cwd` on `prompt`: none of
/// them blank.
fn launchable(command: &str, cwd: &std::path::Path, prompt: &str) -> Result<(), String> {
	if command.trim().is_empty() || cwd.is_empty() || prompt.trim().is_empty() {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.agent_command_cwd_and_prompt_must_not")
				.into_owned(),
		);
	}
	Ok(())
}

/// Queues `prompt` as new agent block `id`'s first, delivered once its
/// program is ready ([`poll`]); `carly` marks Carly's turn.
fn queue(app: &mut Tern, id: u64, prompt: String, carly: bool) {
	let pane = app.session.pane_mut(id).expect("new agent");
	pane.agent.prompt = Some(prompt);
	pane.agent.pending = true;
	pane.agent.carly_turn = carly;
	app.session.wake_pane(id);
	poll(&mut app.session);
}

/// An atomic native submission, a focus-independent draft edit, or a PTY fallback.
enum Delivery {
	Native(Json),
	NativeDraft(Json),
	AttachmentsOnly,
	Pty,
	PtyDraft,
}

/// Builds a focus-independent draft TSP event (`ev: "draft"` when supported,
/// else `ev: "edit"` for programs like `omp`).
fn draft_event(surface: &Surface, node: &Node, features: stencil_term::surface::ProgramFeatures, text: &str) -> Option<Json> {
	if features.draft {
		return Some(json!({
			"ev": "draft",
			"sf": surface.id(),
			"id": node.id(),
			"text": text,
		}));
	}
	if features.edit {
		let cur = node
			.props()
			.get("text")
			.and_then(Json::as_str)
			.unwrap_or("");
		let cur_len = cur.encode_utf16().count();
		let merged = if cur.is_empty() {
			text.to_owned()
		} else {
			let sep = if cur.ends_with('\n') { "" } else { "\n\n" };
			format!("{cur}{sep}{text}")
		};
		let cursor = merged.encode_utf16().count();
		return Some(json!({
			"ev": "edit",
			"sf": surface.id(),
			"id": node.id(),
			"from": 0,
			"to": cur_len,
			"text": merged,
			"cursor": cursor,
			"len": cur_len,
		}));
	}
	None
}

/// Whether the program can accept this prompt (and optional attachments).
fn ready(pane: &Pane, prompt: &str, carly: bool) -> Result<Option<Delivery>, String> {
	ready_for(pane, Some(prompt), false, false, carly)
}

/// Whether `pane` is ready for staged attachments and/or `prompt` under
/// `draft_only` (focus-independent) or auto-submit mode.
fn ready_for(
	pane: &Pane,
	prompt: Option<&str>,
	has_attachments: bool,
	draft_only: bool,
	carly: bool,
) -> Result<Option<Delivery>, String> {
	if carly {
		if pane.agent.carly_session.as_ref().is_some_and(|expected| pane.session_handle() != Some(expected)) {
			return Err("Carly: session changed before delivery".into());
		}
		if pane.working() {
			return Ok(None);
		}
	}
	if pane.hibernated || pane.waking || pane.handing_over() {
		return Ok(None);
	}
	let Some(term) = pane.term.as_ref().filter(|_| pane.alive()) else {
		return Ok(None);
	};
	let surfaces = term.screen().surfaces();
	let omp = surfaces.app() == Some("omp")
		|| pane.agent.command.as_deref().is_some_and(|command| {
			crate::program::Program::of_line(command) == crate::program::Program::Omp
		});
	if let Some(surface) = surfaces.live() {
		if surface.state() != stencil_term::SurfaceState::Live {
			return Ok(None);
		}
		if has_attachments && !term.screen().paste_events() {
			return Ok(None);
		}
		let chat = omp || surface.chat();
		let dialect = omp || surface.speaks_omp();
		let features = surfaces.features();
		if !draft_only && prompt.is_some() && chat && !features.send {
			return Err(String::from(if dialect {
				"native omp does not support prompt send; update omp to a version advertising the TSP \
				 send feature"
			} else {
				"this chat does not support prompt send: its program does not advertise the TSP send \
				 feature"
			}));
		}
		let doc = surface.doc();
		let need_sendable = !draft_only && features.send;
		let target_ready = |node: &Node| {
			matches!(node.kind(), Kind::Editor | Kind::Input)
				&& (!carly || node.props().get("text").and_then(Json::as_str).is_none_or(str::is_empty))
				&& node.props().get("readonly").and_then(Json::as_bool) != Some(true)
				&& node.props().get("disabled").and_then(Json::as_bool) != Some(true)
				&& (!need_sendable
					|| node.props().get("sendable").and_then(Json::as_bool) == Some(true))
		};
		let target = if chat {
			find(doc, doc.root(), &|node| {
				target_ready(node)
					&& (!dialect || doc.focus() == Some(node.id()))
					&& part::in_prompt_composer(doc, node)
			})
		} else {
			find(doc, doc.root(), &target_ready)
		};
		return Ok(target.and_then(|node| {
			if draft_only {
				match prompt {
					Some(text) => draft_event(surface, node, features, text)
						.map(Delivery::NativeDraft)
						.or_else(|| pane.plugin.is_none().then_some(Delivery::PtyDraft)),
					None => Some(Delivery::AttachmentsOnly),
				}
			} else if features.send {
				Some(Delivery::Native(json!({
					"ev": "send",
					"sf": surface.id(),
					"id": node.id(),
					"text": prompt.unwrap_or(""),
				})))
			} else {
				pane.plugin.is_none().then_some(Delivery::Pty)
			}
		}));
	}
	if !omp && pane.plugin.is_none() && pane.at_prompt() {
		return Ok(Some(if draft_only {
			Delivery::PtyDraft
		} else {
			Delivery::Pty
		}));
	}
	Ok(None)
}

/// Delivers window-owned prompts, attachments and drafts once, independently
/// of focus or their launching VM, and records `incident-thread@1` origin
/// bindings once the spawned pane reports its session handle.
pub fn poll(session: &mut Session) -> bool {
	let mut changed = false;
	for pane in &mut session.panes {
		if exited(pane) {
			changed |= pane.agent.prompt.is_some()
				|| !pane.agent.attachments.is_empty()
				|| pane.agent.draft_only
				|| pane.agent.pending
				|| pane.agent.error.is_some()
				|| pane.agent.carly_turn
				|| pane.agent.origin.is_some();
			pane.agent.prompt = None;
			pane.agent.attachments.clear();
			pane.agent.draft_only = false;
			pane.agent.pending = false;
			pane.agent.error = None;
			pane.agent.carly_turn = false;
			pane.agent.origin = None;
			continue;
		}
		bind_origin_if_ready(pane);
		let has_work = pane.agent.prompt.is_some() || !pane.agent.attachments.is_empty();
		if !has_work || pane.agent.error.is_some() {
			continue;
		}
		let draft_only = pane.agent.draft_only;
		let has_attachments = !pane.agent.attachments.is_empty();
		match ready_for(pane, pane.agent.prompt.as_deref(), has_attachments, draft_only, pane.agent.carly_turn) {
			Ok(Some(delivery)) => {
				let prompt = pane.agent.prompt.take();
				let attachments = std::mem::take(&mut pane.agent.attachments);
				pane.agent.draft_only = false;
				deliver_staged(pane, prompt.as_deref(), &attachments, delivery);
				changed = true;
			},
			Err(error) => {
				pane.agent.error = Some(error);
				pane.agent.attachments.clear();
				pane.agent.draft_only = false;
				pane.agent.pending = false;
				pane.agent.carly_turn = false;
				changed = true;
			},
			Ok(None) => {},
		}
	}
	changed
}

/// Queues or submits exactly once; concurrent pending prompts never
/// overwrite.
///
/// # Errors
///
/// A blank prompt, an agent gone, exited or failing, or one with a prompt
/// pending.
pub fn submit(app: &mut Tern, id: u64, prompt: &str) -> Result<(), String> {
	submit_prompt(app, id, prompt, false)
}

fn submit_prompt(app: &mut Tern, id: u64, prompt: &str, carly: bool) -> Result<(), String> {
	if prompt.trim().is_empty() {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.agent_prompt_must_not_be_blank").into_owned(),
		);
	}
	let pane = app
		.session
		.pane_mut(id)
		.ok_or_else(|| stencil_i18n::tr!("cli.plugins_ops_agents.agent_gone").into_owned())?;
	if exited(pane) {
		return Err(stencil_i18n::tr!("cli.plugins_ops_agents.agent_has_exited").into_owned());
	}
	if let Some(error) = &pane.agent.error {
		if pane.agent.prompt.is_some() {
			return Err(error.clone());
		}
		// A failed wake resolved the old prompt. A new prompt is a new attempt.
		pane.agent.error = None;
	}
	if pane.agent.prompt.is_some() || pane.agent.pending {
		return Err(
			stencil_i18n::tr!("cli.plugins_ops_agents.agent_already_has_a_pending_prompt")
				.into_owned(),
		);
	}
	pane.agent.carly_session = None;
	if let Some(delivery) = ready(pane, prompt, carly)? {
		type_prompt(pane, prompt, delivery);
	} else {
		pane.agent.prompt = Some(prompt.to_owned());
		pane.agent.pending = true;
		if carly {
			pane.agent.carly_session = pane.session_handle().cloned();
		}
		app.session.wake_pane(id);
	}
	Ok(())
}

/// Prompts agent `id` ([`submit`]); `carly` marks Carly's turn
/// ([`Pane::carly_turn`]): `cx.agents:ask` and Carly's `agents` tool.
///
/// # Errors
///
/// As [`submit`].
pub fn ask(app: &mut Tern, id: u64, prompt: &str, carly: bool) -> Result<(), String> {
	submit_prompt(app, id, prompt, carly)?;
	if carly && let Some(pane) = app.session.pane_mut(id) {
		pane.agent.carly_turn = true;
	}
	Ok(())
}

/// Shared delivery path for initial prompts and subsequent conversation asks.
fn type_prompt(pane: &mut Pane, prompt: &str, delivery: Delivery) {
	deliver_staged(pane, Some(prompt), &[], delivery);
}

/// Focus-independent staging of attachments (one OSC 5522 paste per raster
/// picture so every PNG mounts as a visual composer chip) and either an
/// unsent draft (`ev: "draft"` / `"edit"`) or a submission (`ev: "send"`).
fn deliver_staged(
	pane: &mut Pane,
	prompt: Option<&str>,
	attachments: &[PathBuf],
	delivery: Delivery,
) {
	let term = pane.term.as_mut().expect("ready agent");
	// An edit refers to the editor length we observed. Pasting even the first
	// image inserts a chip in omp's text and invalidates that length.
	if let Delivery::NativeDraft(event) = &delivery {
		term.respond(|screen| screen.surface_event(event));
	}
	#[cfg(native)]
	{
		let paste_events = term.screen().paste_events();
		for path in attachments {
			if paste_events && let Some((mime, bytes)) = read_picture(path) {
				term.paste("", vec![(String::from(mime), bytes)]);
			} else {
				let mut text = path.to_string_lossy().into_owned();
				text.push(' ');
				term.paste(&text, Vec::new());
			}
		}
	}
	#[cfg(not(native))]
	let _ = attachments;

	match delivery {
		Delivery::NativeDraft(_) | Delivery::AttachmentsOnly => {
			pane.agent.pending = false;
		},
		Delivery::PtyDraft => {
			if let Some(prompt) = prompt {
				term.paste(prompt, Vec::new());
			}
			pane.agent.pending = false;
		},
		Delivery::Native(event) => {
			term.respond(|screen| screen.surface_event(&event));
			// Mid-turn, the agent folds the prompt into the running turn: no new
			// turn starts to take it up (poll clears `pending` only on entering
			// work), so marking it pending would leave the pane "working" forever
			// and refuse every later ask.
			pane.agent.pending = !pane.working();
		},
		Delivery::Pty => {
			if let Some(prompt) = prompt {
				term.paste(prompt, Vec::new());
			}
			term.write(b"\r");
			pane.agent.pending = !pane.working();
		},
	}
}

#[cfg(native)]
fn read_picture(path: &Path) -> Option<(&'static str, Vec<u8>)> {
	let mut file = File::open(path).ok()?;
	let mut bytes = Vec::new();
	file
		.by_ref()
		.take(PICTURE_HEAD as u64)
		.read_to_end(&mut bytes)
		.ok()?;
	let kind = sniff_picture(&bytes)?;
	file.read_to_end(&mut bytes).ok()?;
	Some((kind.mime(), bytes))
}

/// Best-effort records `incident-thread@1` in `tern-objects` once a pane with
/// an attached Telegram/handoff `origin` reports its live ACP/OMP session ID.
fn bind_origin_if_ready(pane: &mut Pane) {
	let Some(session_id) = active_session_id(pane) else {
		return;
	};
	let Some(origin) = pane.agent.origin.as_mut() else {
		return;
	};
	if origin.tg_chat_id.trim().is_empty()
		|| origin.recorded_session.as_deref() == Some(session_id.as_str())
	{
		return;
	}
	origin.recorded_session = Some(session_id.clone());
	let snapshot = origin.clone();
	record_incident_thread_async(snapshot, session_id);
}

fn active_session_id(pane: &Pane) -> Option<String> {
	match pane.session_handle() {
		Some(SessionHandle::Acp(raw)) => Some(
			raw
				.split_once(':')
				.map_or(raw.as_str(), |(_, id)| id)
				.to_owned(),
		),
		Some(SessionHandle::Omp(file)) => Some(file.clone()),
		None => None,
	}
}

/// Spawns a non-blocking best-effort `tern-obj incident bind ...` call to link
/// `root_conversation_id` to the Telegram chat/thread in `tern-objects`.
pub fn record_incident_thread_async(origin: AgentOrigin, root_conversation_id: String) {
	#[cfg(desktop)]
	{
		if origin.tg_chat_id.trim().is_empty() || root_conversation_id.trim().is_empty() {
			return;
		}
		let _ = stencil_thread::Builder::new("tern-incident-bind", stencil_thread::Qos::Background)
			.spawn(move || {
				let home = crate::session::home_dir();
				let local_bin = home.join(".local/bin/tern-obj");
				let bin = if local_bin.is_file() {
					local_bin.into_os_string()
				} else {
					std::ffi::OsString::from("tern-obj")
				};
				let mut cmd = std::process::Command::new(bin);
				cmd
					.arg("incident")
					.arg("bind")
					.arg("--tg-chat-id")
					.arg(&origin.tg_chat_id)
					.arg("--root-conversation-id")
					.arg(&root_conversation_id)
					.arg("--state")
					.arg("active");
				if let Some(bundle_id) = origin
					.bundle_id
					.as_deref()
					.map(str::trim)
					.filter(|s| !s.is_empty())
				{
					cmd.arg("--bundle-id").arg(bundle_id);
				}
				if !origin.tg_msg_ids.is_empty() {
					let csv = origin
						.tg_msg_ids
						.iter()
						.map(i64::to_string)
						.collect::<Vec<_>>()
						.join(",");
					cmd.arg("--tg-msg-ids").arg(csv);
				}
				if let Some(tg_link) = origin
					.tg_link
					.as_deref()
					.map(str::trim)
					.filter(|s| !s.is_empty())
				{
					cmd.arg("--tg-link").arg(tg_link);
				}
				if let Some(peer_name) = origin
					.peer_name
					.as_deref()
					.map(str::trim)
					.filter(|s| !s.is_empty())
				{
					cmd.arg("--peer-name").arg(peer_name);
				}
				if let Some(repo) = origin
					.repo
					.as_deref()
					.map(str::trim)
					.filter(|s| !s.is_empty())
				{
					cmd.arg("--repo").arg(repo);
				}
				let _ = cmd
					.stdin(std::process::Stdio::null())
					.stdout(std::process::Stdio::null())
					.stderr(std::process::Stdio::null())
					.status();
			});
	}
	#[cfg(not(desktop))]
	let _ = (origin, root_conversation_id);
}

/// Which sessions an agent inspection includes.
#[derive(Clone, Copy)]
pub struct AgentScope {
	/// Includes other sessions as well as the current one.
	pub all_sessions: bool,
}

/// Agent panes ([`Pane::is_agent`]) in the selected session scope, never
/// ordinary terminals.
pub fn agents(session: &Session, scope: AgentScope) -> impl Iterator<Item = &Pane> {
	session.panes.iter().filter(move |pane| {
		pane.is_agent()
			&& session
				.pane_space(pane.id)
				.is_some_and(|space| scope.all_sessions || space == session.space)
	})
}

/// The existing inspect pane record, shared without changing its fields.
pub fn pane_info(app: &Tern, pane: &Pane) -> Json {
	let mut value = crate::view::read::info(app, pane);
	value["host"] = json!(hosts::host_of(pane.id));
	value["session"] = json!(app.session.pane_space(pane.id));
	value["alive"] = json!(pane.alive());
	value["agent_command"] = json!(pane.agent.command);
	value["progress"] = pane.progress().as_ref().map_or(
		Json::Null,
		|(state, percent)| json!({ "state": format!("{state:?}").to_lowercase(), "percent": percent }),
	);
	value
}

/// The paged direct inspect agent result, with session scope independent of
/// kind.
pub fn inspect(app: &Tern, caps: &Caps, scope: AgentScope) -> Json {
	let mut values = agents(&app.session, scope).map(|pane| pane_info(app, pane));
	let skipped = values
		.by_ref()
		.take(caps.from.unwrap_or(1).saturating_sub(1))
		.count();
	let rows: Vec<_> = values.by_ref().take(caps.rows).collect();
	let more = values.count();
	json!({ "first": skipped + 1, "total": skipped + rows.len() + more,
		"rows": rows, "more": more })
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;

	use parking_lot::Mutex;
	use stencil_term::{Config, Inbox, Screen, Terminal};

	use super::*;
	use crate::settings::Settings;

	#[derive(Default)]
	struct Captured {
		writes: Vec<u8>,
		pastes: Vec<(String, Vec<(String, Vec<u8>)>)>,
	}

	struct CaptureLink(Arc<Mutex<Captured>>);

	impl stencil_term::Link for CaptureLink {
		fn write(&mut self, bytes: &[u8]) {
			self.0.lock().writes.extend_from_slice(bytes);
		}

		fn resize(&mut self, _: u16, _: u16, _: u16, _: u16) {}

		fn paste(&mut self, text: &str, flavors: Vec<(String, Vec<u8>)>) {
			self.0.lock().pastes.push((text.to_owned(), flavors));
		}

		fn exit_status(&mut self) -> Option<i32> {
			None
		}

		fn clear(&mut self) {}
	}

	#[test]
	fn omp_in_home_auto_passes_allow_home_without_duplicating() {
		let home = crate::session::home_dir();
		let repo = PathBuf::from("/tmp/some-repo");
		assert_eq!(agent_command_for("omp", &home), "omp --allow-home");
		assert_eq!(agent_command_for("omp", &repo), "omp");
		assert_eq!(
			normalize_omp_home_command("omp --allow-home --model foo", &home),
			"omp --allow-home --model foo"
		);
		assert_eq!(agent_command_for("agy", &home), "tern acp agy");
		assert_eq!(agent_command_for("", &home), "tern acp agy");
	}

	fn attach_mock_chat(
		session: &mut Session,
		pane_id: u64,
		app_name: &str,
		features: &[&str],
		paste_5522: bool,
	) -> Arc<Mutex<Captured>> {
		let captured = Arc::new(Mutex::new(Captured::default()));
		let mut screen =
			Screen::with_config(80, 24, Config { surfaces: true, ..Config::default() });
		if paste_5522 {
			screen.feed(b"\x1b[?5522h");
		}
		let hello = json!({"q": "hello", "v": [1], "app": app_name, "features": features});
		screen.feed(format!("\x1b_tsp;q;{hello}\x1b\\").as_bytes());
		screen.feed(
			b"\x1b_tsp;o;{\"id\":\"acp\",\"mode\":\"inline\",\"role\":\"omp.session\",\"chat\":true}\x1b\\",
		);
		let frame = json!({
			"sf": "acp",
			"s": 1,
			"ops": [
				["add", "k", "acp", null, {
					"id": "k", "k": "col", "p": {"role": "omp.editor"},
					"c": [{
						"id": "k.input", "k": "editor",
						"p": {"text": "", "sendable": true}
					}]
				}],
				["focus", "k.input"]
			]
		});
		screen.feed(format!("\x1b_tsp;f;{frame}\x1b\\").as_bytes());
		let _ = screen.take_replies();
		let inbox = Inbox::new();
		let mut term = Terminal::remote(screen, CaptureLink(Arc::clone(&captured)), &inbox);
		term.respond(|_| {});
		captured.lock().writes.clear();
		captured.lock().pastes.clear();
		session.pane_mut(pane_id).expect("pane").term = Some(term);
		captured
	}

	#[test]
	fn focus_independent_draft_stages_three_pngs_and_tsp_draft_without_focus() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		let other_pane = app.session.focus_id().expect("initial pane");

		let dir = tempfile::tempdir().expect("tempdir");
		let mut png = Vec::new();
		stencil_image::encode_png(2, 2, &[stencil_color::Rgba8::new(1, 2, 3, 255); 4], &mut png)
			.expect("png");
		let imgs: Vec<PathBuf> = (1..=3)
			.map(|i| {
				let p = dir.path().join(format!("shot-{i}.png"));
				std::fs::write(&p, &png).unwrap();
				p
			})
			.collect();

		let agent_id = start_with_options(&mut app, StartOptions {
			cwd:         PathBuf::from("/tmp"),
			command:     Some(String::from("tern acp agy")),
			prompt:      Some(String::from("Проверь 150 000 != 185 000")),
			attachments: imgs,
			draft_only:  true,
			placement:   Some(AgentPlacement::NewTab),
			carly:       false,
			origin:      None,
		})
		.expect("start_with_options");

		// User switches focus BACK to `other_pane` during the 2-3s boot!
		app.session.focus(other_pane);
		assert_eq!(app.session.focus_id(), Some(other_pane));
		assert!(!app.session.pane(agent_id).expect("agent").agent.pending);

		// Now the background agent's surface & OSC 5522 come live.
		let wire = attach_mock_chat(
			&mut app.session,
			agent_id,
			"agy",
			&["edit", "undo", "send", "draft"],
			true,
		);
		assert!(poll(&mut app.session));

		// Focus NEVER moved away from `other_pane`!
		assert_eq!(app.session.focus_id(), Some(other_pane));
		let pane = app.session.pane(agent_id).expect("agent");
		assert!(pane.agent.prompt.is_none());
		assert!(pane.agent.attachments.is_empty());
		assert!(!pane.agent.pending, "draft_only must not mark turn pending");

		let cap = wire.lock();
		assert_eq!(cap.pastes.len(), 3, "all 3 PNGs must paste individually via OSC 5522");
		for (text, flavors) in &cap.pastes {
			assert!(text.is_empty());
			assert_eq!(flavors.len(), 1);
			assert_eq!(flavors[0].0, "image/png");
			assert_eq!(flavors[0].1, png);
		}
		let raw = String::from_utf8_lossy(&cap.writes);
		assert!(raw.contains("\"ev\":\"draft\""), "expected TSP ev:draft in {raw:?}");
		assert!(!raw.contains("\"ev\":\"send\""), "draft_only must NEVER submit ev:send");
		assert!(raw.contains("Проверь 150 000 != 185 000"));
	}

	#[test]
	fn omp_draft_only_uses_focus_independent_edit_event() {
		let mut app = Tern::new(Session::new(Settings::default(), PathBuf::from("/tmp"), true));
		let agent_id = start_with_options(&mut app, StartOptions {
			cwd:         PathBuf::from("/tmp"),
			command:     Some(String::from("omp")),
			prompt:      Some(String::from("Разбери баг")),
			attachments: Vec::new(),
			draft_only:  true,
			placement:   Some(AgentPlacement::NewTab),
			carly:       false,
			origin:      None,
		})
		.expect("start omp");
		let wire = attach_mock_chat(&mut app.session, agent_id, "omp", &["edit", "undo", "send"], true);
		assert!(poll(&mut app.session));
		let cap = wire.lock();
		let raw = String::from_utf8_lossy(&cap.writes);
		assert!(raw.contains("\"ev\":\"edit\""), "omp should receive TSP ev:edit: {raw:?}");
		assert!(!raw.contains("\"ev\":\"send\""), "draft_only must never send ev:send");
	}
}
