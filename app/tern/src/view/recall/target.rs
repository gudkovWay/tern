//! A handoff is addressed to a conversation, not just to a terminal or a cwd.

use std::path::{Path, PathBuf};

use stencil_term::SurfaceId;
use tern_icons::Icon;

use super::{
	HandoffAgent, HandoffItem, Pane, QueuedHandoff, Tern, agents, fresh_inline_pane,
	guess_cwd_for_item, is_pane_idle_empty_shell, live_surface_id, render_handoff, short_dir_label,
};
use crate::{
	layout::{Axis, Node},
	session::{Tab, display_path, shell_events::SessionHandle},
	view::{picker, surface},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HandoffTarget {
	Pane {
		id:         u64,
		cwd:        PathBuf,
		surface:    Option<SurfaceId>,
		generation: u64,
		session:    Option<SessionHandle>,
	},
	NewTab(PathBuf),
	Split(PathBuf),
	ReplaceFreshShell(PathBuf),
}

impl HandoffTarget {
	fn chat(pane: &Pane) -> Self {
		Self::Pane {
			id:         pane.id,
			cwd:        pane.dir.path.clone(),
			surface:    live_surface_id(pane),
			generation: pane.commands.generation,
			session:    pane.session_handle().cloned(),
		}
	}

	pub(super) fn cwd(&self) -> &Path {
		match self {
			Self::Pane { cwd, .. }
			| Self::NewTab(cwd)
			| Self::Split(cwd)
			| Self::ReplaceFreshShell(cwd) => cwd,
		}
	}

	pub(super) fn blocker(&self, app: &Tern, item: &HandoffItem) -> Option<&'static str> {
		let Self::Pane { id, cwd, surface, generation, session } = self else {
			return None;
		};
		let Some(pane) = app.session.pane(*id) else {
			return Some("Чат закрыт. Выберите другой");
		};
		if pane.dir.path != *cwd
			|| pane.commands.generation != *generation
			|| pane.session_handle() != session.as_ref()
			|| live_surface_id(pane) != *surface
		{
			return Some("Чат изменился. Выберите его заново");
		}
		chat_blocker(app, pane, item)
	}

	pub(super) fn caption(&self, app: &Tern, agent: HandoffAgent) -> (Icon, String, String) {
		let label = short_dir_label(self.cwd());
		if let Self::Pane { id, .. } = self {
			let name = if app.session.focus_id() == Some(*id) {
				"Этот чат"
			} else {
				"Открытый чат"
			};
			let detail = app
				.session
				.pane(*id)
				.map_or_else(|| display_path(self.cwd()), |pane| chat_location(app, pane));
			return (Icon::Message, format!("{name} · {label}"), detail);
		}
		let (icon, name) = match self {
			Self::NewTab(_) => (Icon::Plus, "Новая вкладка"),
			Self::Split(_) => (Icon::Split, "Новый сплит"),
			Self::ReplaceFreshShell(_) => (Icon::Terminal, "В этой панели"),
			Self::Pane { .. } => unreachable!(),
		};
		(
			icon,
			format!("{name} · {label}"),
			format!("{} · {}", agent.as_str().to_ascii_uppercase(), display_path(self.cwd())),
		)
	}
}

/// The shell's running command may be the idle chat itself. Until the first
/// OSC status report `Pane::busy` treats that whole command as busy. Read the
/// live chat instead, including its off-screen editor and the local edit
/// buffer.
pub(super) fn chat_blocker(app: &Tern, pane: &Pane, item: &HandoffItem) -> Option<&'static str> {
	if agents::exited(pane) {
		return Some("Чат закрыт");
	}
	if pane.hibernated || pane.waking || pane.handing_over() {
		return Some("Чат спит или подключается");
	}
	if pane.working()
		|| pane.agent.pending
		|| pane.agent.prompt.is_some()
		|| !pane.agent.attachments.is_empty()
	{
		return Some("Агент занят");
	}
	let Some(term) = &pane.term else {
		return Some("Нет подключения");
	};
	let surfaces = term.screen().surfaces();
	let Some(chat) = surfaces
		.live()
		.filter(|s| s.chat() && s.listens() && s.state() == stencil_term::SurfaceState::Live)
	else {
		return Some("Чат не готов");
	};
	if surface::working(chat) {
		return Some("Агент занят");
	}
	if Pane::prerequisite(chat) {
		return Some("Открыт диалог");
	}
	if !item.attachments.is_empty() && !surface::attaches(pane) {
		return Some("Чат не принимает вложения");
	}
	let mounted_draft = app
		.stage
		.surfaces(pane.id)
		.and_then(|v| v.active_inline(term))
		.is_some_and(|v| {
			v.draft(&app.ui, chat)
				.is_some_and(|d| !d.text.is_empty() || !d.attachments.is_empty())
				|| v.local_draft(&app.ui).is_some_and(|d| {
					!d.text.is_empty()
						|| d.decor
							.as_ref()
							.and_then(serde_json::Value::as_array)
							.is_some_and(|a| !a.is_empty())
				})
		});
	if pane.unsent.is_some() || mounted_draft {
		return Some("Есть черновик");
	}
	if surfaces.composer_unready()
		|| app
			.stage
			.grid(&app.ui, pane.id)
			.is_some_and(|g| app.ui.node(g.input()).input().preedit().is_some())
	{
		return Some("Поле ввода занято");
	}
	let Some(draft) = chat.composer_draft().filter(|d| d.focused) else {
		return Some("Поле ввода недоступно");
	};
	if !draft.text.is_empty() || draft.has_attachments {
		return Some("Есть черновик");
	}
	None
}

/// A manual choice always wins, even if it is now unavailable. The card and
/// the final delivery use the same blocker instead of silently substituting a
/// tab.
pub(super) fn resolve_handoff_target(app: &Tern, queued: &QueuedHandoff) -> HandoffTarget {
	if let Some(chosen) = &queued.override_target {
		return chosen.clone();
	}
	let guessed = || guess_cwd_for_item(app, &queued.item);
	if let Some((id, _)) = fresh_inline_pane(app, queued)
		&& let Some(pane) = app.session.pane(id)
	{
		if is_pane_idle_empty_shell(pane) {
			return HandoffTarget::ReplaceFreshShell(if agents::is_home_dir(&pane.dir.path) {
				guessed()
			} else {
				pane.dir.path.clone()
			});
		}
		return HandoffTarget::chat(pane);
	}
	if let Some(id) = queued
		.item
		.target_pane_id
		.as_deref()
		.and_then(|s| s.trim().parse().ok())
	{
		return app
			.session
			.pane(id)
			.filter(|p| p.is_agent())
			.map_or_else(|| HandoffTarget::NewTab(guessed()), HandoffTarget::chat);
	}
	match queued.item.target_mode.as_deref() {
		Some("split") => HandoffTarget::Split(guessed()),
		Some("new_tab") => HandoffTarget::NewTab(guessed()),
		_ => app
			.session
			.focused()
			.filter(|p| p.is_agent())
			.map_or_else(|| HandoffTarget::NewTab(guessed()), HandoffTarget::chat),
	}
}

/// Use split order, not pixels: it also identifies a pane on a hidden or zoomed
/// tab.
fn location_in(tab: &Tab, id: u64, out: &mut String) {
	let mut node = &tab.root;
	if !node.contains(id) {
		if let Some(index) = tab.blocks().iter().position(|&i| i == id) {
			out.push_str(&format!(" · панель {}", index + 1));
		}
		return;
	}
	let mut separator = " · ";
	while let Node::Split(split) = node {
		let first = split.a.contains(id);
		out.push_str(separator);
		out.push_str(match (split.axis, first) {
			(Axis::Row, true) => "слева",
			(Axis::Row, false) => "справа",
			(Axis::Column, true) => "вверху",
			(Axis::Column, false) => "внизу",
		});
		separator = " ";
		node = if first { &split.a } else { &split.b };
	}
}

fn chat_location(app: &Tern, pane: &Pane) -> String {
	let s = &app.session;
	let mut text = pane
		.term
		.as_ref()
		.and_then(|t| t.screen().surfaces().app())
		.map_or_else(|| pane.program_name(), str::to_ascii_uppercase);
	if let Some(index) = s.tab_of(pane.id) {
		let tab = &s.tabs[index];
		if tab.space != s.space
			&& let Some(space) = s.spaces.iter().find(|sp| sp.id == tab.space)
		{
			text.push_str(" · ");
			text.push_str(&space.name);
		}
		if let Some(n) = s.tab_number(tab.id) {
			text.push_str(&format!(" · вкладка {n}"));
		}
		location_in(tab, pane.id, &mut text);
	}
	text
}

#[derive(Clone, Debug)]
pub(in crate::view) struct Destination {
	pub(in crate::view) row: picker::Item,
	target:                  HandoffTarget,
	agent:                   HandoffAgent,
}

pub(in crate::view) fn pick_handoff_target(app: &mut Tern) {
	let Some(front) = app.recall.pending_handoffs.front() else {
		return;
	};
	if app.recall.staging.is_some() || crate::view::phone::on(app) {
		return;
	}
	let target = resolve_handoff_target(app, front);
	let s = &app.session;
	let mut choices = Vec::new();
	let mut tabs: Vec<_> = s.tabs.iter().collect();
	tabs.sort_by_key(|t| (t.space != s.space, !t.holds(s.focus_id().unwrap_or_default())));
	for tab in tabs {
		for id in tab.blocks() {
			let Some(pane) = s.pane(id).filter(|p| p.is_agent()) else {
				continue;
			};
			let chat = HandoffTarget::chat(pane);
			let mut label = chat_location(app, pane);
			if let Some(reason) = chat_blocker(app, pane, &front.item) {
				label.push_str(" · ");
				label.push_str(reason);
			} else if s.focus_id() == Some(id) {
				label.push_str(" · здесь");
			}
			let mut detail = s.place(pane).label;
			if let Some(title) = tab.name.as_deref().or_else(|| pane.title())
				&& !title.is_empty()
				&& !title.eq_ignore_ascii_case("omp")
				&& title != detail
			{
				detail.push_str(" · ");
				detail.push_str(title);
			}
			choices.push(Destination {
				row:    picker::Item {
					group: String::from("Открытые чаты"),
					label,
					detail,
					icon: pane.icon(),
					current: target == chat,
				},
				target: chat,
				agent:  front.agent,
			});
		}
	}
	let guessed = guess_cwd_for_item(app, &front.item);
	let current = s
		.focused()
		.map(|p| &p.dir.path)
		.filter(|d| d.is_dir())
		.unwrap_or(&guessed);
	let home = crate::session::home_dir();
	for agent in [front.agent, front.agent.toggle()] {
		let mut add = |dest: HandoffTarget| {
			let (icon, label, _) = dest.caption(app, agent);
			choices.push(Destination {
				row: picker::Item {
					group: format!("Новый чат · {}", agent.as_str().to_ascii_uppercase()),
					label,
					icon,
					detail: display_path(dest.cwd()),
					current: dest == target && agent == front.agent,
				},
				target: dest,
				agent,
			});
		};
		if let HandoffTarget::ReplaceFreshShell(_) = target {
			add(target.clone());
		}
		add(HandoffTarget::NewTab(current.clone()));
		add(HandoffTarget::Split(current.clone()));
		if *current != guessed && guessed != home {
			add(HandoffTarget::NewTab(guessed.clone()));
		}
		if *current != home {
			add(HandoffTarget::NewTab(home.clone()));
		}
	}
	picker::open_handoff(app, front.item.id.clone(), choices);
}

pub(in crate::view) fn select_destination(app: &mut Tern, item_id: &str, choice: &Destination) {
	if let Some(front) = app.recall.pending_handoffs.front_mut()
		&& front.item.id == item_id
		&& app.recall.staging.is_none()
	{
		front.override_target = Some(choice.target.clone());
		front.agent = choice.agent;
		render_handoff(app);
	}
}
