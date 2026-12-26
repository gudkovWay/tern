//! `tern open` from the programs this window runs itself (a headless session, a
//! window without its daemon), and from its daemons' panes, relayed by the
//! daemon; see [`crate::daemon::open`].
//!
//! The window opens the files as its own open would, plugins' routes first
//! ([`file::open_from`]) and, for
//! `--wait`, answers again once every block closed, telling the command about
//! unsaved changes on the way (so a window closing mid-wait still says whether
//! they were discarded).
//!
//! `tern download` and `tern upload` in a remote host's pane come the same
//! way and go to [`super::transfer`], which answers once the files are in
//! place; the files of this machine's own panes are here already.

use stencil_i18n::tr;
use stencil_ui::NodeId;

use super::{
	Tern, file,
	reactive::{self, Change, Phase, Reaction},
	services::Capability,
};
use crate::{
	daemon::open::{Incoming, Place, Replier, Reply, Request, Transfer, Watch},
	plugins::Origin,
	session::{
		Pane,
		file::{FileRef, Open, Where},
		hosts::{self, HostId},
	},
};

/// The `tern open --wait` commands waiting on this window.
#[derive(Default)]
pub struct Opens {
	/// Each command's blocks.
	waits: Vec<Wait>,
}

/// One `tern open --wait`.
struct Wait {
	/// Its connection.
	reply:     Replier,
	/// The blocks still open.
	watches:   Vec<Watch>,
	/// One had unsaved changes, as last told.
	dirty:     bool,
	/// One closed with its changes discarded.
	discarded: bool,
}

/// The installer the shell calls once, after the mounts and before the
/// first frame: the reaction that follows the blocks `tern open --wait`
/// waits on, and the subscription that opens what an Open wake asks for.
pub(in crate::view) fn install(app: &mut Tern) {
	let owner = app.ui.body();
	reactive::install::<OpenView>(&mut app.ui, owner, ());
	app.subscribe(owner, &[Capability::Open], poll);
}

/// The body's render-phase view ([`sync`]): it mounts nothing itself, and
/// the commands it answers hang off the panes.
struct OpenView;

impl Reaction for OpenView {
	type Props = ();

	const PHASE: Phase = Phase::Dialogs;

	fn react(app: &mut Tern, _owner: NodeId, _props: &(), _change: Change) {
		sync(app);
	}
}

/// Opens what `tern open` asked since the last call (on the window's
/// wake): through this window's socket, then relayed by its daemons.
pub fn poll(app: &mut Tern) {
	let own = app
		.session
		.take_opens()
		.into_iter()
		.map(|i| (hosts::LOCAL, i));
	let relayed = app.session.out.take_relayed_opens();
	for (host, incoming) in own.chain(relayed).collect::<Vec<_>>() {
		answer(app, host, incoming);
	}
}

/// Answers one `tern open` from a pane of host `host`: the blocks it
/// opened (none for files a plugin's route handled), then with `--wait`
/// their closing; or why nothing opened.
fn answer(app: &mut Tern, host: HostId, Incoming { request, mut reply }: Incoming) {
	if let Some(transfer) = request.transfer {
		start_transfer(app, host, transfer, reply);
		return;
	}
	let watches = match open(app, &request, host) {
		Ok(watches) => watches,
		Err(error) => {
			tracing::warn!(error = %error, "cannot open requested files");
			reply.send(&Reply::Failed { error });
			return;
		},
	};
	let blocks = watches.iter().map(|w| w.block).collect();
	if !reply.send(&Reply::Opened { blocks }) || !request.wait {
		return;
	}
	// Routes took every file: no block to wait on.
	if watches.is_empty() {
		reply.send(&Reply::Closed { discarded: false });
		return;
	}
	app.opens
		.waits
		.push(Wait { reply, watches, dirty: false, discarded: false });
}

/// Starts `tern download` or `tern upload` from a pane of host `host`;
/// `reply` hears where the files went, or why not.
fn start_transfer(app: &mut Tern, host: HostId, transfer: Transfer, mut reply: Replier) {
	if hosts::on_this_machine(host) {
		let error = tr!(
			"stage.open.the_pane_s_files_are_on_already",
			hosts_this_machine = hosts::this_machine().as_ref(),
		);
		reply.send(&Reply::Failed { error });
		return;
	}
	#[cfg(hosts)]
	match transfer {
		Transfer::Download { files } => super::transfer::download(app, host, files, Some(reply)),
		Transfer::Upload { dir } => super::transfer::pick_upload(app, host, dir, Some(reply)),
	}
	#[cfg(not(hosts))]
	{
		let _ = (app, transfer);
		let error = tr!("stage.open.tern_on_a_phone_or_tablet_can").into_owned();
		reply.send(&Reply::Failed { error });
	}
}

/// Opens `request`'s files on host `host`: the first beside the pane that
/// asked (a file already open is focused instead, unless a split or tab is
/// asked for), the rest stacked after it; the first takes focus unless it
/// is a preview. A plugin route may open a plugin block instead, or handle
/// a file itself (no block shows it then). The blocks, each with its file.
fn open(app: &mut Tern, request: &Request, host: HostId) -> Result<Vec<Watch>, String> {
	let _span = tracing::debug_span!("open_request", count = request.files.len()).entered();
	if let Some(why) = &request.crash {
		let pane = request
			.pane
			.ok_or_else(|| tr!("stage.open.crash_pane_needs_a_pane").into_owned())?;
		super::stage::crash_pane(app, pane, why)?;
		// It shows no file; `tern debug crash-pane` never waits.
		return Ok(vec![Watch::new(pane, "")]);
	}
	// `tern db`: a database with its command-line startup.
	if let Some(db) = &request.database {
		if let Some(beside) = request.pane.filter(|&p| app.session.pane(p).is_some()) {
			app.session.focus(beside);
		}
		let how = match request.place {
			Place::Tab => Where::Tab,
			Place::Down => Where::Below,
			Place::Right => Where::Beside,
			Place::Default | Place::Preview => Where::Default,
		};
		return super::sqlite::open_with(
			app,
			std::path::Path::new(&db.path),
			db.read_only,
			Some(db.startup.clone()),
			how,
		)
		.map(|id| vec![Watch::new(id, &db.path)])
		.ok_or_else(|| {
			tr!(
				"stage.open.cannot_open_in_a_sqlite_block",
				db_path = stencil_i18n::Arg::display(&db.path),
			)
		});
	}
	if request.place == Place::Preview && request.files.len() > 1 {
		return Err(tr!("stage.open.a_preview_shows_one_file").into_owned());
	}
	let near = request.pane.filter(|&p| app.session.pane(p).is_some());
	let keep_focus = request.place == Place::Preview || request.no_focus;
	// A preview or `--no-focus` keeps the focus where the user has it: the
	// asking pane is focused only to place the block beside it, in its own
	// tab and session.
	let kept = keep_focus.then(|| app.session.focus_id()).flatten();
	let mut blocks: Vec<Watch> = Vec::with_capacity(request.files.len());
	for target in &request.files {
		let file = FileRef { host, path: target.path.clone().into() };
		let how = match (request.place, blocks.len()) {
			(Place::Preview, _) => Where::Preview,
			(Place::Default, _) if !app.session.blocks_showing(&file).is_empty() => Where::Default,
			(Place::Tab, 0) => Where::Tab,
			(Place::Down, 0) => Where::Below,
			(Place::Default | Place::Right, 0) | (Place::Down, _) => Where::Beside,
			_ => Where::Below,
		};
		// Beside the pane that asked, then after the block before.
		if let Some(beside) = blocks.last().map(|w| w.block).or(near) {
			app.session.focus(beside);
		}
		let open = Open { file, line: target.line, col: target.col, how };
		match file::open_from_with(app, open, Origin::Cli, near, keep_focus) {
			file::Opened::Block(id) => blocks.push(Watch::new(id, &target.path)),
			// A plugin's route took it: nothing more for Tern to open.
			file::Opened::Routed => {},
			file::Opened::Failed => {
				if let Some(kept) = kept
					&& app.session.focus_id() != Some(kept)
				{
					app.session.focus(kept);
					app.render();
				}
				return Err(tr!(
					"stage.open.cannot_open_in_a_file_block",
					target_path = stencil_i18n::Arg::display(&target.path),
				));
			},
		}
	}
	if !keep_focus
		&& let Some(first) = blocks.first()
	{
		app.session.focus(first.block);
		app.render();
	} else if let Some(kept) = kept
		&& app.session.focus_id() != Some(kept)
	{
		app.session.focus(kept);
		app.render();
	}
	Ok(blocks)
}

/// Follows the blocks waited on (each render): says when one turns dirty
/// or clean, and answers once all closed. A command that went away is
/// forgotten.
pub fn sync(app: &mut Tern) {
	let Tern { opens, session, .. } = app;
	opens.waits.retain_mut(|wait| {
		let discarded = &mut wait.discarded;
		wait.watches.retain_mut(|w| {
			let pane = session.pane(w.block);
			// A plugin block a route opened instead is waited on until it
			// closes.
			if pane.is_some_and(|p| p.plugin.is_some()) {
				return true;
			}
			let shown = pane.and_then(Pane::file).filter(|b| w.shows(&b.file.path));
			if let Some(block) = shown {
				w.saw(block.dirty);
				true
			} else {
				*discarded |= w.discarded();
				false
			}
		});
		if wait.watches.is_empty() {
			wait
				.reply
				.send(&Reply::Closed { discarded: wait.discarded });
			return false;
		}
		let dirty = wait.watches.iter().any(Watch::dirty);
		if dirty == wait.dirty {
			return true;
		}
		wait.dirty = dirty;
		wait.reply.send(&Reply::Dirty { dirty })
	});
}

#[cfg(test)]
mod tests {
	use std::{
		io,
		path::PathBuf,
		time::{Duration, Instant},
	};

	use super::*;
	use crate::{
		daemon::open::{self as cli, Listener, Opened, Target},
		session::Session,
		settings::Settings,
	};

	/// The reporter's route: `tern open` of a `…route-test` file is the
	/// plugin's alone.
	const ROUTE: &str = r#"
		local tern = require("tern")
		tern.route.open(function(req)
			if req.origin == "cli" and string.find(req.path, "route%-test$") then
				return { handled = true }
			end
			return nil
		end)
	"#;

	/// A window with the route, its two files (one the route takes), and
	/// the directories holding them.
	fn window() -> (Tern, PathBuf, PathBuf, [tempfile::TempDir; 2]) {
		let files = tempfile::tempdir().expect("tmp");
		let plugin = tempfile::tempdir().expect("tmp");
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, files.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();
		crate::plugins::load_entry(&mut app, plugin.path(), "router", ROUTE);
		// Opens resolve this machine's paths to canonical ones (macOS's
		// `/var` is `/private/var`).
		let dir = files.path().canonicalize().expect("dir");
		let (routed, plain) = (dir.join("route-test"), dir.join("plain.txt"));
		std::fs::write(&routed, "hi\n").expect("write");
		std::fs::write(&plain, "plain\n").expect("write");
		(app, routed, plain, [files, plugin])
	}

	/// `tern open` of `request` through the window's own socket, as the
	/// command runs it, the window answering; what the command gets.
	fn send_request(app: &mut Tern, request: Request) -> io::Result<Opened> {
		let listener = Listener::start(stencil_thread::Wake::Noop).expect("listener");
		let socket = listener.socket().to_path_buf();
		let command = stencil_thread::Builder::new("test-tern-open", stencil_thread::Qos::User)
			.spawn(move || cli::in_window(&socket, &request))
			.expect("spawn");
		let deadline = Instant::now() + Duration::from_secs(10);
		loop {
			let taken = listener.take();
			if !taken.is_empty() {
				for incoming in taken {
					answer(app, hosts::LOCAL, incoming);
				}
				break;
			}
			assert!(Instant::now() < deadline, "the request reaches the window");
			std::thread::sleep(Duration::from_millis(5));
		}
		command.join().expect("the command")
	}

	/// `tern open` of `paths` through the window's own socket, as the
	/// command runs it, the window answering; what the command gets.
	fn tern_open(app: &mut Tern, paths: &[&PathBuf], wait: bool) -> io::Result<Opened> {
		send_request(app, Request {
			files: paths
				.iter()
				.map(|p| Target { path: p.to_string_lossy().into_owned(), line: None, col: None })
				.collect(),
			place: Place::Default,
			pane: None,
			wait,
			no_focus: false,
			database: None,
			crash: None,
			transfer: None,
		})
	}

	/// A `tern open` a plugin's route handles opens nothing more and
	/// succeeds (the command exits 0); with other files those still open,
	/// and `--wait` on routed files alone returns at once.
	#[test]
	fn a_cli_open_a_route_handled_succeeds_and_opens_nothing_more() {
		let (mut app, routed, plain, _dirs) = window();

		let opened = tern_open(&mut app, &[&routed], false).expect("a handled open succeeds");
		assert_eq!(opened, Opened { blocks: Vec::new(), discarded: false });
		assert!(
			app.session
				.blocks_showing(&FileRef::local(&routed))
				.is_empty(),
			"the built-in open did not run for the handled file"
		);

		let opened = tern_open(&mut app, &[&routed, &plain], false).expect("a mixed open succeeds");
		assert_eq!(opened.blocks.len(), 1, "only the unhandled file opened");
		assert_eq!(app.session.blocks_showing(&FileRef::local(&plain)), opened.blocks);
		assert!(
			app.session
				.blocks_showing(&FileRef::local(&routed))
				.is_empty()
		);

		let waited = tern_open(&mut app, &[&routed], true).expect("a handled --wait returns");
		assert_eq!(waited, Opened { blocks: Vec::new(), discarded: false });
	}

	/// `tern open --no-focus` leaves the currently focused pane focused across
	/// default beside, `--split right|down`, `--tab`, reusing an existing
	/// block, and routed plugin blocks, while exposing `req.pane` and
	/// `req.no_focus` to `tern.route.open`.
	#[test]
	fn no_focus_preserves_focus_and_exposes_open_request_fields_to_routes() {
		let files = tempfile::tempdir().expect("tmp");
		let plugin = tempfile::tempdir().expect("tmp");
		let settings = Settings { shell: String::from("/bin/sh"), ..Settings::default() };
		let mut app = Tern::new(Session::new(settings, files.path().to_path_buf(), true));
		app.ui.set_viewport(1280.0, 800.0, 1.0);
		app.render();

		let dir = files.path().canonicalize().expect("dir");
		let origin = app.session.focus_id().expect("initial focused pane");
		let make_req = |path: &PathBuf, place: Place, pane: Option<u64>, no_focus: bool| Request {
			files: vec![Target {
				path: path.to_string_lossy().into_owned(),
				line: None,
				col:  None,
			}],
			place,
			pane,
			wait: false,
			no_focus,
			database: None,
			crash: None,
			transfer: None,
		};

		let a = dir.join("a.txt");
		let b = dir.join("b.txt");
		let c = dir.join("c.txt");
		let d = dir.join("d.txt");
		let canvas = dir.join("canvas-route");
		let handled = dir.join("handled-route");
		for f in [&a, &b, &c, &d, &canvas, &handled] {
			std::fs::write(f, "content\n").expect("write");
		}

		let route_plugin = r#"
			local tern = require("tern")
			tern.route.open(function(req)
				if string.find(req.path, "canvas%-route$") then
					return {
						block = "tern.canvas",
						args = { tostring(req.pane), tostring(req.no_focus) },
					}
				end
				if string.find(req.path, "handled%-route$") then
					if req.pane ~= nil and req.no_focus == true then
						return { handled = true }
					end
				end
				return nil
			end)
		"#;
		crate::plugins::load_entry(&mut app, plugin.path(), "probe", route_plugin);

		// 1. Default beside with --no-focus
		let opened_a = send_request(&mut app, make_req(&a, Place::Default, Some(origin), true))
			.expect("open default");
		assert_eq!(opened_a.blocks.len(), 1);
		assert_ne!(opened_a.blocks[0], origin);
		assert_eq!(app.session.focus_id(), Some(origin), "default beside keeps focus");

		// 2. Reusing an already-open file block with --no-focus
		let reused_a = send_request(&mut app, make_req(&a, Place::Default, Some(origin), true))
			.expect("reuse default");
		assert_eq!(reused_a.blocks, opened_a.blocks);
		assert_eq!(app.session.focus_id(), Some(origin), "reusing existing block keeps focus");

		// 3. --split right with --no-focus (from another pane while focus stays on origin)
		let other_pane = opened_a.blocks[0];
		let opened_b = send_request(&mut app, make_req(&b, Place::Right, Some(other_pane), true))
			.expect("open split right");
		assert_eq!(opened_b.blocks.len(), 1);
		assert_eq!(app.session.focus_id(), Some(origin), "split right keeps focus on origin");

		// 4. --split down with --no-focus
		let opened_c = send_request(&mut app, make_req(&c, Place::Down, Some(origin), true))
			.expect("open split down");
		assert_eq!(opened_c.blocks.len(), 1);
		assert_eq!(app.session.focus_id(), Some(origin), "split down keeps focus");

		// 5. --tab with --no-focus (opens in a new tab, stays on original tab & pane)
		let origin_tab = app.session.tab_of(origin);
		let opened_d = send_request(&mut app, make_req(&d, Place::Tab, Some(origin), true))
			.expect("open tab");
		assert_eq!(opened_d.blocks.len(), 1);
		assert_ne!(app.session.tab_of(opened_d.blocks[0]), origin_tab);
		assert_eq!(app.session.focus_id(), Some(origin), "tab open keeps focus on origin");

		// 6. Routed to a plugin block (`tern.canvas`) with --no-focus; verifies
		// `req.pane` and `req.no_focus` delivered to `tern.route.open`.
		let opened_canvas =
			send_request(&mut app, make_req(&canvas, Place::Right, Some(other_pane), true))
				.expect("open routed plugin block");
		assert_eq!(opened_canvas.blocks.len(), 1);
		let plugin_pane = app
			.session
			.pane(opened_canvas.blocks[0])
			.and_then(|p| p.plugin.as_ref())
			.expect("routed plugin block opened");
		let other_lua = crate::plugins::ops::lua_id(other_pane).to_string();
		assert_eq!(plugin_pane.args, vec![other_lua, String::from("true")]);
		assert_eq!(app.session.focus_id(), Some(origin), "routed plugin block keeps focus");

		// 7. Handled by route (`{ handled = true }`) from another pane with --no-focus
		let opened_handled =
			send_request(&mut app, make_req(&handled, Place::Right, Some(other_pane), true))
				.expect("open handled route");
		assert!(opened_handled.blocks.is_empty());
		assert_eq!(app.session.focus_id(), Some(origin), "handled route keeps focus");
	}
}
