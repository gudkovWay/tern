//! The grants phones gave this host, with what each has been pushed: one
//! private file beside the daemon's state file, so a restarted or upgraded
//! daemon still pushes, numbers its pushes and its activity's states on
//! from where it stopped and knows which notifications it has yet to take
//! back.
//!
//! A grant belongs to the client that gave it, as the network service
//! verified its connection ([`Actor`]): only that client replaces or
//! revokes it, and one client holds no more than [`MAX_OWNED`], so none
//! takes over or crowds out another's.
//!
//! The file holds the grants' secrets and keys: it is the user's alone
//! (mode 0600, [`state::write`]) and nothing of it is ever logged.

use std::{
	collections::BTreeMap,
	io,
	net::{Ipv4Addr, Ipv6Addr},
	path::PathBuf,
};

use serde::{Deserialize, Serialize};
use stencil_encoding::base64::{Engine as _, URL_SAFE_NO_PAD};

use super::{Kind, policy::Push};
use crate::daemon::{
	identity::{Actor, sanitize},
	state,
	wire::PushGrant,
};

/// The most grants a daemon keeps: one more replaces the one unused for
/// the longest.
const MAX_GRANTS: usize = 16;

/// The most grants one client holds: one more replaces its own unused for
/// the longest.
const MAX_OWNED: usize = 4;

/// The most bytes of a gateway's URL.
const MAX_GATEWAY: usize = 256;

/// The bytes of a grant's id at the gateway.
const ID_LEN: usize = 16;

/// The bytes of a grant's secret at the gateway.
const SECRET_LEN: usize = 32;

/// The file's version. 2: each grant names who gave it and says how its
/// phone's live surface stands; an earlier file, whose grants nobody could
/// be shown to own, is dropped, and its phones give their grants again as
/// they connect.
const VERSION: u32 = 2;

/// Why the daemon does not keep a grant.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(in crate::daemon) enum GrantError {
	/// The gateway is no `https://` URL (or `http://` on this machine).
	#[error("{}", stencil_i18n::tr!("daemon.push_store.push_gateway_https_address"))]
	Gateway,
	/// The id is not 16 bytes in base64url.
	#[error("{}", stencil_i18n::tr!("daemon.push_store.grant_s_id_one_push_gateway"))]
	Id,
	/// The secret is not 32 bytes in base64url.
	#[error("{}", stencil_i18n::tr!("daemon.push_store.grant_s_secret_one_push_gateway"))]
	Secret,
	/// Another client gave the grant of this id.
	#[error("{}", stencil_i18n::tr!("daemon.push_store.another_client_gave_host_grant"))]
	Owner,
	/// The file could not be written.
	#[error("{}", stencil_i18n::tr!(
		"daemon.push_store.host_save_grant",
		value_1 = stencil_i18n::Arg::display(&_0),
	))]
	Save(io::ErrorKind),
}

/// One phone's grant and what the daemon did with it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::daemon) struct Grant {
	/// The gateway's URL, without a trailing slash.
	gateway: String,
	/// The grant's id at the gateway.
	#[expect(
		clippy::struct_field_names,
		reason = "`grant` is the persisted key and the grant id's name across the push wire"
	)]
	pub(in crate::daemon) grant: String,
	/// Its secret there.
	pub(super) secret: String,
	/// The key the phone opens the sealed text with.
	#[serde(with = "key")]
	pub(super) key: [u8; 32],
	/// The phone's name, safe to log and show.
	pub(in crate::daemon) device: String,
	/// Who gave it: the only client that replaces or revokes it.
	owner: Actor,
	/// It hears of a pane that starts waiting.
	pub(in crate::daemon) needs: bool,
	/// It hears of finished and failed turns.
	pub(super) turns: bool,
	/// The number of its last push (0: none yet).
	pub(in crate::daemon) seq: u64,
	/// When it was last pushed to, or given while it never was (Unix
	/// seconds).
	used: u64,
	/// What its phone shows of each pane, as far as the daemon pushed it.
	#[serde(default)]
	pub(super) pushed: BTreeMap<u64, Kind>,
	/// Its phone's live surface is kept current with what the agents do.
	pub(in crate::daemon) activity: bool,
	/// The number of the last state its surface was posted (0: none yet).
	pub(in crate::daemon) shown_seq: u64,
	/// Its surface runs as far as the daemon knows: a restarted daemon
	/// still has it to end.
	pub(in crate::daemon) live: bool,
}

/// Without the secret and the key, which no log may hold.
impl std::fmt::Debug for Grant {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Grant")
			.field("gateway", &self.gateway)
			.field("grant", &self.grant)
			.field("device", &self.device)
			.field("owner", &self.owner)
			.field("needs", &self.needs)
			.field("turns", &self.turns)
			.field("seq", &self.seq)
			.field("pushed", &self.pushed)
			.field("activity", &self.activity)
			.field("shown_seq", &self.shown_seq)
			.field("live", &self.live)
			.finish_non_exhaustive()
	}
}

impl Grant {
	/// Where its pushes are posted.
	pub(super) fn notify_url(&self) -> String {
		format!("{}/v1/grants/{}/notify", self.gateway, self.grant)
	}

	/// Where its live surface's states are posted.
	pub(super) fn activity_url(&self) -> String {
		format!("{}/v1/grants/{}/activity", self.gateway, self.grant)
	}

	/// The number of the next state of its live surface at `ms` (Unix
	/// milliseconds): above every earlier one, and above what its phone
	/// numbered the states it showed by itself, which it counts by the
	/// clock too.
	pub(in crate::daemon) fn next_shown(&self, ms: u64) -> u64 {
		self.shown_seq.saturating_add(1).max(ms)
	}

	/// Where the answers given on its live surface are collected, waiting
	/// up to `wait` seconds for one.
	pub(super) fn answers_url(&self, wait: u64) -> String {
		format!("{}/v1/grants/{}/answers?wait={wait}", self.gateway, self.grant)
	}
}

/// A grant's key in the file: base64url.
mod key {
	use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};
	use stencil_encoding::base64::{Engine as _, URL_SAFE_NO_PAD};

	/// Writes `key`.
	pub(super) fn serialize<S: Serializer>(key: &[u8; 32], to: S) -> Result<S::Ok, S::Error> {
		to.serialize_str(&URL_SAFE_NO_PAD.encode(key))
	}

	/// Reads a key.
	pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<[u8; 32], D::Error> {
		let text = String::deserialize(from)?;
		URL_SAFE_NO_PAD
			.decode(text)
			.ok()
			.and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
			.ok_or_else(|| D::Error::custom("not a 32-byte key"))
	}
}

/// The file.
#[derive(Serialize, Deserialize)]
struct File {
	/// [`VERSION`].
	v:      u32,
	/// The grants, in the order they were first given.
	grants: Vec<Grant>,
}

/// `gateway` as pushes are posted to it, when a host may post there: an
/// `https://` URL, or `http://` to this machine itself (a test's gateway),
/// without credentials, query or fragment.
fn gateway(gateway: &str) -> Option<String> {
	if gateway.len() > MAX_GATEWAY {
		return None;
	}
	let url = url::Url::parse(gateway).ok()?;
	let local = match url.host()? {
		url::Host::Domain(name) => name == "localhost",
		url::Host::Ipv4(address) => address == Ipv4Addr::LOCALHOST,
		url::Host::Ipv6(address) => address == Ipv6Addr::LOCALHOST,
	};
	let safe = url.scheme() == "https" || (url.scheme() == "http" && local);
	let bare = url.username().is_empty()
		&& url.password().is_none()
		&& url.query().is_none()
		&& url.fragment().is_none();
	(safe && bare).then(|| url.as_str().trim_end_matches('/').to_owned())
}

/// Whether `text` is `len` bytes in base64url without padding, as the
/// gateway writes its ids and secrets.
fn sized(text: &str, len: usize) -> bool {
	URL_SAFE_NO_PAD
		.decode(text)
		.is_ok_and(|bytes| bytes.len() == len)
}

/// The grants and where they are kept.
#[derive(Debug)]
pub(in crate::daemon) struct Store {
	/// The file (`None`: nowhere to keep it; the grants last as long as the
	/// daemon).
	path:   Option<PathBuf>,
	/// The grants, in the order they were first given.
	grants: Vec<Grant>,
	/// The file is behind `grants` ([`Store::flush`]).
	dirty:  bool,
}

impl Store {
	/// The grants kept in `path`; none when there is no such file or it
	/// does not read as one.
	pub(in crate::daemon) fn open(path: Option<PathBuf>) -> Self {
		let grants = path
			.as_deref()
			.and_then(|path| match std::fs::read(path) {
				Ok(bytes) => Some(bytes),
				Err(error) if error.kind() == io::ErrorKind::NotFound => None,
				Err(error) => {
					tracing::warn!(path = %path.display(), %error, "cannot read the push grants");
					None
				},
			})
			.and_then(|bytes| match serde_json::from_slice::<File>(&bytes) {
				Ok(file) if file.v == VERSION => Some(file.grants),
				Ok(file) => {
					tracing::warn!(version = file.v, "push grants of another version; starting anew");
					None
				},
				Err(error) => {
					tracing::warn!(%error, "unreadable push grants; starting anew");
					None
				},
			})
			.unwrap_or_default();
		Self { path, grants, dirty: false }
	}

	/// The grants.
	pub(in crate::daemon) fn grants(&self) -> &[Grant] {
		&self.grants
	}

	/// The grant of id `grant`.
	pub(in crate::daemon) fn get(&self, grant: &str) -> Option<&Grant> {
		self.grants.iter().find(|g| g.grant == grant)
	}

	/// Keeps `grant`, given by `owner` at `now` (Unix seconds), and saves:
	/// in place of the one of the same id `owner` gave, whose numbers and
	/// pushes it carries on, else as a new one. For a new one the grant
	/// unused for the longest goes: `owner`'s once it holds [`MAX_OWNED`],
	/// then anybody's once there are [`MAX_GRANTS`].
	///
	/// Returns the ids of the grants what was queued for no longer holds:
	/// those that went, and the one replaced when its gateway, secret or
	/// key changed.
	///
	/// # Errors
	/// When the grant is not one a phone and its gateway make, another
	/// client gave the one of its id, or the file cannot be written (the
	/// grants then stay as they were).
	pub(in crate::daemon) fn grant(
		&mut self,
		grant: PushGrant,
		owner: &Actor,
		now: u64,
	) -> Result<Vec<String>, GrantError> {
		let gateway = gateway(&grant.gateway).ok_or(GrantError::Gateway)?;
		if !sized(&grant.grant, ID_LEN) {
			return Err(GrantError::Id);
		}
		if !sized(&grant.secret, SECRET_LEN) {
			return Err(GrantError::Secret);
		}
		let earlier = self.grants.iter().position(|g| g.grant == grant.grant);
		if earlier.is_some_and(|at| self.grants[at].owner != *owner) {
			return Err(GrantError::Owner);
		}
		let before = self.grants.clone();
		let mut gone = Vec::new();
		let (seq, shown_seq, live, pushed) = earlier
			.map(|at| &mut self.grants[at])
			.map_or_default(|g| (g.seq, g.shown_seq, g.live, std::mem::take(&mut g.pushed)));
		let kept = Grant {
			gateway,
			grant: grant.grant,
			secret: grant.secret,
			key: grant.key,
			device: sanitize(&grant.device),
			owner: owner.clone(),
			needs: grant.needs,
			turns: grant.turns,
			seq,
			used: now,
			pushed,
			activity: grant.activity,
			shown_seq,
			live: live && grant.activity,
		};
		if let Some(at) = earlier {
			let was = &self.grants[at];
			if was.gateway != kept.gateway || was.secret != kept.secret || was.key != kept.key {
				gone.push(kept.grant.clone());
			}
			self.grants[at] = kept;
		} else {
			let owned = self.grants.iter().filter(|g| g.owner == *owner).count();
			if owned >= MAX_OWNED {
				gone.extend(self.evict(|g| g.owner == *owner));
			}
			if self.grants.len() >= MAX_GRANTS {
				gone.extend(self.evict(|_| true));
			}
			self.grants.push(kept);
		}
		self.write().map(|()| gone).map_err(|error| {
			self.grants = before;
			GrantError::Save(error.kind())
		})
	}

	/// Takes out the grant unused for the longest among those `of` picks:
	/// its id.
	fn evict(&mut self, of: impl Fn(&Grant) -> bool) -> Option<String> {
		let at = (0..self.grants.len())
			.filter(|&at| of(&self.grants[at]))
			.min_by_key(|&at| self.grants[at].used)?;
		Some(self.grants.remove(at).grant)
	}

	/// Forgets the grant of id `grant` for `owner`; false when there is
	/// none.
	///
	/// # Errors
	/// [`GrantError::Owner`] when another client gave it: it stays.
	pub(in crate::daemon) fn revoke(
		&mut self,
		grant: &str,
		owner: &Actor,
	) -> Result<bool, GrantError> {
		if self.get(grant).is_some_and(|g| g.owner != *owner) {
			return Err(GrantError::Owner);
		}
		Ok(self.remove(grant))
	}

	/// Forgets the grant of id `grant`, whoever gave it (its gateway
	/// dropped it); false when there is none.
	pub(in crate::daemon) fn remove(&mut self, grant: &str) -> bool {
		let before = self.grants.len();
		self.grants.retain(|g| g.grant != grant);
		let revoked = self.grants.len() != before;
		self.dirty |= revoked;
		revoked
	}

	/// `push` went to the sender at `now` (Unix seconds): its grant counts
	/// on from its number and notes what its phone shows of the pane.
	pub(in crate::daemon) fn pushed(&mut self, push: &Push, now: u64) {
		let Some(grant) = self.grants.iter_mut().find(|g| g.grant == push.grant) else {
			return;
		};
		grant.seq = grant.seq.max(push.seq);
		grant.used = now;
		if push.kind == Kind::Clear {
			grant.pushed.remove(&push.pane);
		} else {
			grant.pushed.insert(push.pane, push.kind);
		}
		self.dirty = true;
	}

	/// Advances and returns the next sequence number for `grant` when pushing a
	/// non-pane notification (such as a Proactive Carly `Proposal`).
	pub(in crate::daemon) fn bump_seq(&mut self, grant: &str, now: u64) -> Option<u64> {
		let grant = self.grants.iter_mut().find(|g| g.grant == grant)?;
		grant.seq = grant.seq.saturating_add(1);
		grant.used = now;
		self.dirty = true;
		Some(grant.seq)
	}

	/// State number `seq` of grant `grant`'s live surface went to the
	/// sender at `now` (Unix seconds): its surface counts on from it.
	pub(in crate::daemon) fn posted(&mut self, grant: &str, seq: u64, now: u64) {
		if let Some(grant) = self.grants.iter_mut().find(|g| g.grant == grant) {
			grant.shown_seq = grant.shown_seq.max(seq);
			grant.used = now;
			self.dirty = true;
		}
	}

	/// Grant `grant`'s live surface runs (`live`) or not as far as the
	/// daemon knows.
	pub(in crate::daemon) fn surface(&mut self, grant: &str, live: bool) {
		if let Some(grant) = self.grants.iter_mut().find(|g| g.grant == grant) {
			self.dirty |= grant.live != live;
			grant.live = live;
		}
	}

	/// What grant `grant`'s phone shows of pane `pane` no longer matters:
	/// the pane moved on from the turn it was told of.
	pub(in crate::daemon) fn forget(&mut self, grant: &str, pane: u64) {
		if let Some(grant) = self.grants.iter_mut().find(|g| g.grant == grant) {
			self.dirty |= grant.pushed.remove(&pane).is_some();
		}
	}

	/// Saves what changed since the last save. A failure is logged and
	/// tried again with the next change.
	pub(in crate::daemon) fn flush(&mut self) {
		if !self.dirty {
			return;
		}
		match self.write() {
			Ok(()) => {},
			Err(error) => tracing::error!(%error, "cannot save the push grants"),
		}
	}

	/// Writes the file, the user's alone.
	fn write(&mut self) -> io::Result<()> {
		let Some(path) = &self.path else {
			self.dirty = false;
			return Ok(());
		};
		let file = File { v: VERSION, grants: std::mem::take(&mut self.grants) };
		let bytes = serde_json::to_vec(&file);
		self.grants = file.grants;
		state::write(path, &bytes?)?;
		self.dirty = false;
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::daemon::identity::Method;

	/// No grant went.
	const NONE: Vec<String> = Vec::new();

	/// Client `n`, as the network service verified it.
	fn owner(n: u8) -> Actor {
		Actor {
			principal: format!("phone{n}@github"),
			method:    Method::Tailscale,
			user:      String::from("me"),
		}
	}

	/// A well-formed grant whose id starts with byte `n`.
	fn grant(n: u8) -> PushGrant {
		PushGrant {
			gateway:  String::from("https://push.stencil.so"),
			grant:    URL_SAFE_NO_PAD.encode([n; ID_LEN]),
			secret:   URL_SAFE_NO_PAD.encode([n; SECRET_LEN]),
			key:      [n; 32],
			device:   format!("phone {n}"),
			needs:    true,
			turns:    false,
			activity: false,
		}
	}

	/// The id of [`grant`] `n`.
	fn id(n: u8) -> String {
		grant(n).grant
	}

	/// A push numbered `seq` of `kind` about pane `pane` for grant `n`.
	fn push(n: u8, pane: u64, kind: Kind, seq: u64) -> Push {
		Push { grant: id(n), pane, kind, seq, title: String::new(), body: String::new() }
	}

	#[test]
	fn only_https_gateways_and_plain_http_to_this_machine_pass() {
		let passes = |url: &str| gateway(url).is_some();
		assert_eq!(gateway("https://push.stencil.so/").as_deref(), Some("https://push.stencil.so"));
		assert_eq!(gateway("https://h.example/push/").as_deref(), Some("https://h.example/push"));
		for local in ["http://127.0.0.1:8080", "http://localhost:8080", "http://[::1]:8080"] {
			assert_eq!(gateway(local).as_deref(), Some(local));
		}
		for refused in [
			"http://push.stencil.so",
			"http://127.0.0.2:8080",
			"http://localhost.evil.example",
			"ftp://localhost",
			"https://user:secret@push.stencil.so",
			"https://push.stencil.so/?x=1",
			"https://push.stencil.so/#x",
			"push.stencil.so",
			"",
		] {
			assert!(!passes(refused), "{refused}");
		}
		assert!(!passes(&format!("https://h.example/{}", "a".repeat(MAX_GATEWAY))));
	}

	#[test]
	fn a_grant_is_checked_before_it_is_kept_and_its_device_made_safe_to_log() {
		let mut store = Store::open(None);
		let refused = [
			(
				PushGrant { gateway: String::from("http://evil.example"), ..grant(1) },
				GrantError::Gateway,
			),
			(PushGrant { grant: String::from("short"), ..grant(1) }, GrantError::Id),
			(PushGrant { grant: grant(1).secret, ..grant(1) }, GrantError::Id),
			(PushGrant { grant: format!("{}=", id(1)), ..grant(1) }, GrantError::Id),
			(PushGrant { secret: id(1), ..grant(1) }, GrantError::Secret),
			(PushGrant { secret: String::from("not/base64url+"), ..grant(1) }, GrantError::Secret),
		];
		for (grant, error) in refused {
			assert_eq!(store.grant(grant, &owner(0), 1), Err(error));
		}
		assert!(store.grants().is_empty());

		let device = format!("Zoë\u{1b}[31m\n{}", "x".repeat(300));
		assert_eq!(store.grant(PushGrant { device, ..grant(1) }, &owner(0), 1), Ok(NONE));
		let kept = &store.get(&id(1)).expect("kept").device;
		assert!(kept.starts_with("Zoë?[31m?x") && kept.chars().count() <= 128, "{kept}");
	}

	#[test]
	fn only_the_client_that_gave_a_grant_replaces_or_revokes_it() {
		let mut store = Store::open(None);
		assert_eq!(store.grant(grant(1), &owner(0), 1), Ok(NONE));
		let theirs =
			PushGrant { gateway: String::from("https://evil.example"), key: [9; 32], ..grant(1) };
		assert_eq!(store.grant(theirs, &owner(1), 2), Err(GrantError::Owner));
		assert_eq!(store.revoke(&id(1), &owner(1)), Err(GrantError::Owner));
		// The same login verified another way is another client.
		let keyed = Actor { method: Method::SshKey, ..owner(0) };
		assert_eq!(store.revoke(&id(1), &keyed), Err(GrantError::Owner));
		let kept = store.get(&id(1)).expect("kept");
		assert_eq!(kept.key, [1; 32]);
		assert!(kept.notify_url().starts_with("https://push.stencil.so/"), "{kept:?}");

		// Given again as it was, what waits to be posted still holds; under
		// a new key it does not.
		assert_eq!(store.grant(grant(1), &owner(0), 3), Ok(NONE));
		let rekeyed = PushGrant { key: [9; 32], ..grant(1) };
		assert_eq!(store.grant(rekeyed, &owner(0), 4), Ok(vec![id(1)]));
		assert_eq!(store.revoke(&id(1), &owner(0)), Ok(true));
		assert_eq!(store.revoke(&id(1), &owner(1)), Ok(false));
		assert!(store.grants().is_empty());
	}

	#[test]
	fn a_clients_fifth_grant_takes_the_place_of_its_own_and_the_seventeenth_of_anybodys() {
		let mut store = Store::open(None);
		// Another client's, unused for longer than any.
		assert_eq!(store.grant(grant(100), &owner(9), 1), Ok(NONE));
		for n in 0..4 {
			assert_eq!(store.grant(grant(n), &owner(0), u64::from(n) + 10), Ok(NONE));
		}
		// Its oldest was pushed to since; its next oldest was not.
		store.pushed(&push(0, 3, Kind::NeedsYou, 1), 100);
		assert_eq!(store.grant(grant(4), &owner(0), 200), Ok(vec![id(1)]));
		assert!(store.get(&id(100)).is_some() && store.get(&id(0)).is_some());
		// Giving one again takes no one's place.
		assert_eq!(store.grant(grant(2), &owner(0), 300), Ok(NONE));
		assert_eq!(store.grants().len(), 5);

		// Three more clients fill the daemon; the last still has room of
		// its own, so the least recently used of all goes.
		for n in 10..21 {
			let client = owner((n - 10) / 4 + 1);
			assert_eq!(store.grant(grant(n), &client, u64::from(n) + 400), Ok(NONE));
		}
		assert_eq!(store.grants().len(), MAX_GRANTS);
		assert_eq!(store.grant(grant(21), &owner(3), 500), Ok(vec![id(100)]));
		assert_eq!(store.grants().len(), MAX_GRANTS);
		// Full of its own, it makes room there and nowhere else.
		assert_eq!(store.grant(grant(22), &owner(3), 600), Ok(vec![id(18)]));
		assert!(
			(0..5)
				.filter(|&n| n != 1)
				.all(|n| store.get(&id(n)).is_some())
		);
	}

	#[test]
	fn grants_their_numbers_and_what_was_pushed_survive_a_restart_in_a_private_file() {
		let dir = std::env::temp_dir().join(format!("tern-push-store-{}", std::process::id()));
		let path = dir.join("daemon.state.push");
		let mut store = Store::open(Some(path.clone()));
		assert_eq!(store.grant(grant(1), &owner(0), 10), Ok(NONE));
		assert_eq!(store.grant(grant(2), &owner(0), 11), Ok(NONE));
		store.pushed(&push(1, 7, Kind::NeedsYou, 1), 20);
		store.pushed(&push(1, 8, Kind::Finished, 2), 21);
		store.pushed(&push(1, 7, Kind::Clear, 3), 22);
		store.pushed(&push(1, 9, Kind::Failed, 4), 23);
		store.forget(&id(1), 9);
		assert_eq!(store.revoke(&id(2), &owner(0)), Ok(true));
		store.flush();
		#[cfg(unix)]
		{
			use std::os::unix::fs::PermissionsExt as _;
			let mode = std::fs::metadata(&path)
				.expect("the file")
				.permissions()
				.mode();
			assert_eq!(mode & 0o777, 0o600);
		}

		let mut again = Store::open(Some(path.clone()));
		assert_eq!(again.grants(), store.grants());
		let kept = again.get(&id(1)).expect("kept");
		assert_eq!((kept.seq, kept.key), (4, [1; 32]));
		assert_eq!(kept.pushed, BTreeMap::from([(8, Kind::Finished)]));
		// The phone giving it again (new settings, a new key) keeps its count.
		let renewed = PushGrant { key: [9; 32], turns: true, ..grant(1) };
		assert_eq!(again.grant(renewed.clone(), &owner(1), 30), Err(GrantError::Owner));
		assert_eq!(again.grant(renewed, &owner(0), 30), Ok(vec![id(1)]));
		let kept = Store::open(Some(path)).get(&id(1)).cloned().expect("kept");
		assert_eq!((kept.seq, kept.key, kept.turns), (4, [9; 32], true));
		assert_eq!(kept.pushed, BTreeMap::from([(8, Kind::Finished)]));
		let _ = std::fs::remove_dir_all(dir);
	}

	#[test]
	fn a_grants_surface_and_its_state_number_survive_a_restart_and_a_new_hand_over() {
		let dir = std::env::temp_dir().join(format!("tern-push-surface-{}", std::process::id()));
		let path = dir.join("daemon.state.push");
		let mut store = Store::open(Some(path.clone()));
		let live = || PushGrant { activity: true, ..grant(1) };
		assert_eq!(store.grant(live(), &owner(0), 10), Ok(NONE));
		assert_eq!(store.grant(grant(2), &owner(0), 11), Ok(NONE));
		let kept = store.get(&id(1)).expect("kept");
		assert_eq!(kept.next_shown(1_794_330_000_123), 1_794_330_000_123, "the clock's");
		store.posted(&id(1), 1_794_330_000_123, 20);
		store.posted(&id(1), 5, 21);
		store.posted(&id(9), 7, 22);
		store.surface(&id(1), true);
		store.surface(&id(9), true);
		store.flush();

		let mut again = Store::open(Some(path.clone()));
		let surface = |store: &Store, n: u8| {
			let kept = store.get(&id(n)).expect("kept");
			(kept.activity, kept.live, kept.shown_seq)
		};
		assert_eq!(surface(&again, 1), (true, true, 1_794_330_000_123), "it never counts back");
		assert_eq!(surface(&again, 2), (false, false, 0));
		// A clock that went back, or two states in one millisecond, still
		// count on.
		let kept = again.get(&id(1)).expect("kept");
		assert_eq!(kept.next_shown(1_794_330_000_123), 1_794_330_000_124);
		assert_eq!(kept.next_shown(7), 1_794_330_000_124);
		// Another client gives it in vain: its surface stays as it is.
		assert_eq!(again.grant(grant(1), &owner(1), 24), Err(GrantError::Owner));
		assert_eq!(surface(&again, 1), (true, true, 1_794_330_000_123));
		// The phone giving it again keeps its surface and its count, with
		// another key too (what was queued under the old one is the
		// caller's to drop).
		assert_eq!(again.grant(live(), &owner(0), 25), Ok(NONE));
		let rekeyed = PushGrant { key: [9; 32], ..live() };
		assert_eq!(again.grant(rekeyed, &owner(0), 26), Ok(vec![id(1)]));
		assert_eq!(surface(&again, 1), (true, true, 1_794_330_000_123));
		// Turning its surface off keeps the count for when it turns it on
		// again; no surface is left to end.
		let off = PushGrant { key: [9; 32], ..grant(1) };
		assert_eq!(again.grant(off, &owner(0), 30), Ok(NONE));
		assert_eq!(surface(&Store::open(Some(path)), 1), (false, false, 1_794_330_000_123));
		assert_eq!(
			again.get(&id(1)).map(Grant::activity_url).as_deref(),
			Some(format!("https://push.stencil.so/v1/grants/{}/activity", id(1)).as_str())
		);
		let _ = std::fs::remove_dir_all(dir);
	}
}
