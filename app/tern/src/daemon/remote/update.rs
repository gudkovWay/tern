//! `tern remote update`: brings this machine's system service (`tern remote
//! install`), or as its user a user's own service (`tern remote install
//! --user`), to the newest build.stencil.so build of its target.
//!
//! Run from the installation the service runs: as root for the system
//! service (`sudo tern remote update`), as the user for theirs, root's own
//! included (`tern remote update`, restarting it through their systemd
//! manager or launchd's per-user domain). The build service serves anyone,
//! so it asks without a sign-in. It installs the build as an update does
//! ([`update::install_newest`]: checked, unpacked, swapped in, the programs
//! still running the old build keeping it) and restarts the
//! service if it runs, which tells connected windows: they reconnect at
//! once, and each user's session daemon becomes the new build in place as
//! their first window does ([`super::login`]), every program running on.
//!
//! A Windows host has the user's own service alone: `tern remote update`
//! updates the installation its sign-in entry runs (`HKCU` `Run` value
//! `so.stencil.tern.remote`), wherever this Tern runs from, and restarts it
//! through its pipe (`control`): asked to stop, then started again
//! detached, as `tern remote install` starts it.
//!
//! Either service also updates over the link, and starts itself again as
//! the new build (`serve`). A user's own service verifies the build a window
//! asked for against the build service itself ([`over_link`],
//! `ClientMsg::Update`), refusing downgrades or mismatches and downloading
//! only from the build service's own resolved link. The system
//! service, root, installs no build a client names: the window asks it to
//! (`ClientMsg::Fetch`, which carries nothing else) and it installs the
//! newest build the build service names, as `sudo tern remote update` does
//! ([`fetched`]). Whoever may log in may so bring it to the newest build,
//! and to nothing else. Neither knows of Stencil accounts: the build
//! service answers anyone.

#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(windows)]
use std::time::Duration;
use std::{path::Path, process::ExitCode};

#[cfg(unix)]
use stencil_os::user::Account;

#[cfg(windows)]
use super::install;
#[cfg(unix)]
use super::install::{SYSTEMD_UNIT, launchd_service, user_service_path};
use super::proto::Build;
use crate::{
	service,
	update::{self, Install},
};

/// How long a Windows service asked to stop gets to close its connections
/// and exit.
#[cfg(windows)]
const STOP_WAIT: Duration = Duration::from_secs(10);
/// What `tern remote update` says once it restarted the service.
fn restarted() -> std::borrow::Cow<'static, str> {
	if cfg!(windows) {
		stencil_i18n::tr!("daemon.remote_update.restarted_1_1")
	} else {
		stencil_i18n::tr!("daemon.remote_update.restarted_1_2")
	}
}
/// What `tern remote update` says when the service it updated is stopped.
fn stopped() -> std::borrow::Cow<'static, str> {
	if cfg!(windows) {
		stencil_i18n::tr!("daemon.remote_update.stopped_1_1")
	} else {
		stencil_i18n::tr!("daemon.remote_update.stopped_1_2")
	}
}

/// The installation a service running `exe` updates over the link: a
/// packaged build in a folder it may write ([`over_link`] for a user's own
/// service, [`fetched`] for the system service).
pub(super) fn updatable(exe: &Path) -> Option<Install> {
	match update::installation(exe) {
		Ok(install) => Some(install),
		Err(why) => {
			tracing::info!(why = %why, "this service takes no updates over the link");
			None
		},
	}
}

/// Installs `build`, which a window requested for this service's target,
/// over `install`, reporting bytes downloaded and the build's size:
/// `Ok(true)` once it is in place (the caller starts it in this one's
/// stead), with nothing downloaded when this user's Tern already installed
/// it there; `Ok(false)` when `running` — the commit this service runs — is
/// already that build.
///
/// The service never downloads the peer-supplied URL or trusts peer-supplied
/// hashes: it validates the requested metadata, rejects downgrades below
/// [`crate::VERSION`], and resolves and vouches the newest signed stable
/// release for this target directly from `base` before downloading.
///
/// # Errors
/// The build or archive name is invalid, the requested version is older than
/// this Tern, the build service has no matching signed release on `base`, the
/// download failed its checks, the package isn't signed like this Tern
/// (macOS), or the swap failed and was rolled back.
pub(super) fn over_link(
	base: &str,
	build: Build,
	install: &Install,
	running: Option<&str>,
	progress: &mut dyn FnMut(u64, u64),
) -> Result<bool, String> {
	let _span = tracing::debug_span!("remote_update_over_link").entered();
	if !update::is_plain_name(&build.id) || !update::is_plain_name(&build.name) {
		return Err(
			stencil_i18n::tr!("core.update.the_build_service_named_a_build_or_file_tern").into_owned(),
		);
	}
	if crate::managed::compare_versions(&build.version, crate::VERSION).is_lt() {
		return Err(format!(
			"Refusing remote update to older Tern {} (running {}).",
			build.version,
			crate::VERSION
		));
	}
	let sha256 = build.sha256.to_ascii_lowercase();
	if !update::is_sha256(&sha256) {
		return Err(
			stencil_i18n::tr!("core.update.the_build_service_sent_no_sha_256_for_the").into_owned(),
		);
	}
	if running == Some(build.commit.as_str()) {
		return Ok(false);
	}
	if update::awaits_restart(install, &build.commit) {
		tracing::info!(commit = %build.commit, "the build asked for is installed already");
		return Ok(true);
	}
	let target = service::target();
	let offer = update::latest(base, target, None)?.ok_or_else(|| {
		stencil_i18n::tr!(
			"core.update.the_build_service_has_no_target_build_of_tern",
			target = stencil_i18n::Arg::display(&target)
		)
	})?;
	if offer.release.version != build.version || offer.name != build.name || offer.sha256 != sha256 {
		return Err(String::from(
			"The requested build does not match the latest signed release from the build service.",
		));
	}
	tracing::info!(build = %offer.release.label(), bytes = offer.size, "update over the link started");
	update::install_offer(&offer, install, progress)?;
	Ok(true)
}

/// Installs the newest build of this service's target over `install`, as
/// the build service names it: the system service installs as root no
/// build a client names, so the client chooses only when. Reports bytes
/// downloaded and the download's size: `Ok(true)` once the build is in
/// place (the caller starts it in this one's stead), `Ok(false)` when this
/// service runs it already.
///
/// # Errors
/// The build service failed or has no build for this target, the download
/// failed its checks, the package isn't signed like this Tern (macOS), or
/// the swap failed and was rolled back.
pub(super) fn fetched(
	install: &Install,
	progress: &mut dyn FnMut(u64, u64),
) -> Result<bool, String> {
	let _span = tracing::debug_span!("remote_update_fetched").entered();
	let installed = update::install_newest(
		&service::build_url(),
		install,
		&mut |release, bytes| {
			tracing::info!(build = %release.label(), bytes, "update fetched over the link started");
		},
		progress,
	)?;
	Ok(installed.is_some())
}

/// `tern remote update`.
pub(super) fn main(args: &[String]) -> ExitCode {
	let _span = tracing::debug_span!("remote_update").entered();
	if !args.is_empty() {
		stencil_trace::errln!("{}", stencil_i18n::tr!("daemon.remote_update.usage_update"));
		return ExitCode::from(2);
	}
	let fail = |message: &str| {
		stencil_trace::errln!(
			"{}",
			stencil_i18n::tr!(
				"daemon.remote_update.update",
				message = stencil_i18n::Arg::display(&message),
			)
		);
		ExitCode::FAILURE
	};
	// This user's own service (root's too), else, as root, the system's.
	#[cfg(unix)]
	let (user, exe) = {
		let user =
			Account::current().is_some_and(|account| user_service_path(&account.home).exists());
		if !user && !stencil_os::user::is_root() {
			return fail(
				"run it as root, as the service runs: sudo tern remote update (or install your own \
				 with tern remote install --user)",
			);
		}
		let exe = std::env::current_exe()
			.and_then(|exe| exe.canonicalize())
			.map_err(|e| {
				stencil_i18n::tr!(
					"daemon.remote_update.find_itself",
					e = stencil_i18n::Arg::display(&e),
				)
			});
		(user, exe)
	};
	// The user's own service alone, from the program its sign-in entry runs.
	#[cfg(windows)]
	let (user, exe) = match install::sign_in_command().and_then(|words| words.into_iter().next()) {
		Some(exe) => (true, Ok(std::path::PathBuf::from(exe))),
		None => {
			return fail(
				"Tern's remote service isn't installed here: set it up with tern remote install",
			);
		},
	};
	let install = match exe.and_then(|exe| update::installation(&exe)) {
		Ok(install) => install,
		Err(why) => return fail(&why),
	};
	let current =
		format!("{} ({})", crate::VERSION, crate::short_commit(crate::commit().unwrap_or_default()));
	let installed = update::install_newest(
		&service::build_url(),
		&install,
		&mut |release, size| {
			#[expect(clippy::cast_precision_loss, reason = "a size in MB for people")]
			let mb = size as f64 / 1e6;
			stencil_trace::outln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_update.downloading_mb",
					label = stencil_i18n::Arg::display(&release.label()),
					mb = format!("{:.1}", mb),
				)
			);
		},
		&mut |_, _| {},
	);
	match installed {
		Ok(Some(release)) => {
			stencil_trace::outln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_update.installed",
					label = stencil_i18n::Arg::display(&release.label()),
					current = stencil_i18n::Arg::display(&current),
				)
			);
		},
		Ok(None) => {
			stencil_trace::outln!(
				"{}",
				stencil_i18n::tr!(
					"daemon.remote_update.newest_build",
					current = stencil_i18n::Arg::display(&current),
				)
			);
			return ExitCode::SUCCESS;
		},
		Err(why) => return fail(&why),
	}
	match running(user) {
		Ok(false) => stencil_trace::outln!("{}", stopped()),
		Ok(true) => match restart(user) {
			Ok(()) => stencil_trace::outln!("{}", restarted()),
			Err(why) => {
				return fail(&stencil_i18n::tr!(
					"daemon.remote_update.restart_service",
					why = stencil_i18n::Arg::display(&why),
				));
			},
		},
		Err(why) => {
			return fail(&stencil_i18n::tr!(
				"daemon.remote_update.restart_service_run_new_build",
				why = stencil_i18n::Arg::display(&why),
			));
		},
	}
	ExitCode::SUCCESS
}

/// Whether the service (the user's own when `user`) runs (systemd) or is
/// loaded (launchd).
///
/// # Errors
/// The service manager could not be asked.
#[cfg(unix)]
fn running(user: bool) -> Result<bool, String> {
	if cfg!(target_os = "macos") {
		return launchd_service(user.then(stencil_os::user::uid))
			.map(|(_, out)| out.status.success())
			.map_err(|e| format!("launchctl print: {e}"));
	}
	status(systemctl(user, &["is-active", "--quiet"]).stderr(Stdio::null()))
}

/// Whether the user's own service runs, as its pipe says (Windows has no
/// other; `user` is always so).
///
/// # Errors
/// None: the pipe answers or nothing runs.
#[cfg(windows)]
#[expect(clippy::unnecessary_wraps, reason = "the service managers elsewhere may not answer")]
fn running(user: bool) -> Result<bool, String> {
	debug_assert!(user, "Windows has no system service");
	Ok(install::user_running())
}

/// Restarts the user's own service (Windows has no other; `user` is
/// always so): asks it through its pipe to stop, which tells connected
/// windows, which reconnect, then starts it again as its sign-in entry
/// says ([`install::start_detached`]), so it runs the program installed
/// there now. Blocks.
///
/// # Errors
/// It runs out of reach (elevated) or did not stop within [`STOP_WAIT`],
/// or did not start again.
#[cfg(windows)]
pub(super) fn restart(user: bool) -> Result<(), String> {
	debug_assert!(user, "Windows has no system service");
	super::control::stop(STOP_WAIT)?;
	install::start_detached()
}

/// Restarts the service: it tells connected windows, which reconnect.
///
/// # Errors
/// The service manager could not be asked, or failed (it said why on
/// standard error).
#[cfg(unix)]
pub(super) fn restart(user: bool) -> Result<(), String> {
	let mut command = if cfg!(target_os = "macos") {
		let (job, _) = launchd_service(user.then(stencil_os::user::uid))
			.map_err(|e| format!("launchctl print: {e}"))?;
		let mut command = Command::new("/bin/launchctl");
		command.args(["kickstart", "-k", &job]);
		command
	} else {
		systemctl(user, &["restart"])
	};
	status(&mut command)?.ok_or_else(|| {
		stencil_i18n::tr!(
			"daemon.remote_update.failed",
			value_1 = stencil_i18n::Arg::display(&(command.get_program().display())),
		)
	})
}

/// The systemd command about the service, through the user's manager for their
/// own unit.
#[cfg(unix)]
fn systemctl(user: bool, args: &[&str]) -> Command {
	let mut command = Command::new("systemctl");
	if user {
		command.arg("--user");
	}
	command.args(args).arg(SYSTEMD_UNIT);
	command
}

/// Runs `command` without input or output: whether it succeeded.
///
/// # Errors
/// It could not start.
#[cfg(unix)]
fn status(command: &mut Command) -> Result<bool, String> {
	command
		.stdin(Stdio::null())
		.stdout(Stdio::null())
		.status()
		.map(|s| s.success())
		.map_err(|e| format!("{}: {e}", command.get_program().display()))
}

#[cfg(all(test, unix))]
mod tests {
	use std::{
		fs,
		io::Write as _,
		net::TcpListener,
		sync::{
			Arc,
			atomic::{AtomicUsize, Ordering},
		},
	};

	use sha2::{Digest as _, Sha256};
	use stencil_encoding::hex;

	use super::*;

	fn rogue_server(body: Vec<u8>) -> (String, Arc<AtomicUsize>) {
		let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
		let base = format!("http://{}", listener.local_addr().expect("addr"));
		let hits = Arc::new(AtomicUsize::new(0));
		let counter = Arc::clone(&hits);
		stencil_thread::Builder::new("fake-rogue-update", stencil_thread::Qos::User)
			.spawn(move || {
				for stream in listener.incoming().flatten() {
					counter.fetch_add(1, Ordering::SeqCst);
					let mut out = &stream;
					let _ = write!(
						out,
						"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
						body.len()
					);
					let _ = out.write_all(&body);
				}
			})
			.expect("spawn");
		(base, hits)
	}

	fn sample_build(base: &str, name: &str, size: u64, sha256: String) -> Build {
		Build {
			id: String::from("20260930-120000-abcdef0"),
			version: String::from("0.1.0"),
			commit: String::from("abcdef0123456789"),
			created_at: String::from("2026-09-30T12:00:00Z"),
			name: name.to_owned(),
			size,
			sha256,
			download: format!("{base}/files/{name}"),
		}
	}

	#[test]
	fn over_link_rejects_traversal_name_against_signed_index() {
		let tmp = tempfile::tempdir().expect("tmp");
		let (name, bytes, install) = crate::update::tests::package(tmp.path(), "new");
		let sha = hex::encode(&Sha256::digest(&bytes));
		let (base, downloads) = crate::update::tests::serve(&name, bytes.clone(), &sha);

		let traversal = sample_build(&base, "../escape.tar.gz", bytes.len() as u64, sha);
		let err = over_link(&base, traversal, &install, None, &mut |_, _| {}).unwrap_err();
		let expected =
			stencil_i18n::tr!("core.update.the_build_service_named_a_build_or_file_tern").into_owned();
		assert_eq!(err, expected);
		assert_eq!(downloads.load(Ordering::SeqCst), 0);
		assert_eq!(fs::read_to_string(install.exe()).expect("exe"), "old");
	}

	#[test]
	fn over_link_rejects_unsigned_build() {
		let tmp = tempfile::tempdir().expect("tmp");
		let (name, bytes, install) = crate::update::tests::package(tmp.path(), "forged");
		let sha = hex::encode(&Sha256::digest(&bytes));
		let (base, downloads) = crate::update::tests::serve_unsigned(&name, bytes.clone(), &sha);

		let build = sample_build(&base, &name, bytes.len() as u64, sha);
		assert!(over_link(&base, build, &install, None, &mut |_, _| {}).is_err());
		assert_eq!(downloads.load(Ordering::SeqCst), 0);
		assert_eq!(fs::read_to_string(install.exe()).expect("exe"), "old");
	}

	#[test]
	fn over_link_rejects_downgrade_forged_sha256_and_peer_download_url() {
		let tmp = tempfile::tempdir().expect("tmp");
		let (name, bytes, install) = crate::update::tests::package(tmp.path(), "new");
		let sha = hex::encode(&Sha256::digest(&bytes));
		let (base, downloads) = crate::update::tests::serve(&name, bytes.clone(), &sha);
		let (rogue_base, rogue_hits) = rogue_server(b"forged-bytes".to_vec());

		// 1. Valid signed version/name with peer-forged sha256 and rogue download
		//    URL.
		let forged_sha = hex::encode(&Sha256::digest(b"forged-bytes"));
		let forged = Build {
			download: format!("{rogue_base}/evil.tar.gz"),
			..sample_build(&base, &name, bytes.len() as u64, forged_sha)
		};
		assert!(over_link(&base, forged, &install, None, &mut |_, _| {}).is_err());
		assert_eq!(rogue_hits.load(Ordering::SeqCst), 0, "must never contact peer download URL");
		assert_eq!(downloads.load(Ordering::SeqCst), 0);
		assert_eq!(fs::read_to_string(install.exe()).expect("exe"), "old");

		// 2. Downgrade below crate::VERSION is refused before contacting the
		//    index.
		let downgrade = Build {
			version: String::from("0.0.1"),
			..sample_build(&base, &name, bytes.len() as u64, sha.clone())
		};
		assert!(over_link(&base, downgrade, &install, None, &mut |_, _| {}).is_err());
		assert_eq!(downloads.load(Ordering::SeqCst), 0);

		// 3. Valid signed metadata with a peer-supplied rogue download URL still
		// downloads only from the trusted build service, never the rogue URL.
		let ssrf_attempt = Build {
			download: format!("{rogue_base}/ssrf"),
			..sample_build(&base, &name, bytes.len() as u64, sha)
		};
		assert!(
			over_link(&base, ssrf_attempt, &install, None, &mut |_, _| {})
				.expect("trusted build installs")
		);
		assert_eq!(rogue_hits.load(Ordering::SeqCst), 0, "must ignore peer download URL");
		assert_eq!(downloads.load(Ordering::SeqCst), 1);
		assert_eq!(fs::read_to_string(install.exe()).expect("exe"), "new");
	}
}
