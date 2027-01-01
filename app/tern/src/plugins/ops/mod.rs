//! The window operations behind Carly's direct tools and the `cx` Lua API:
//! plain Rust over [`Tern`](crate::view::Tern), built on every target, which
//! `cx` binds for Lua and Carly's tools call directly.

pub mod actions;
pub mod agents;
pub mod layout;
pub mod places;
pub mod procs;
pub mod settings;

use crate::session::hosts;

/// The bit that marks a packed Lua id ([`lua_id`]); below it, a Lua id is
/// this machine's daemon id itself.
const LUA_PACKED: u64 = 1 << 52;
/// Where a packed Lua id's host slot sits.
const LUA_HOST: u32 = 46;
/// Where a packed Lua id's connection block sits: a daemon id is the block
/// a connection's welcome gave it (high 32 bits) and its place in that block.
const LUA_BLOCK: u32 = 20;
/// The connection block bits a packed Lua id keeps.
const LUA_BLOCKS: u64 = (1 << (LUA_HOST - LUA_BLOCK)) - 1;
/// The place bits a packed Lua id keeps.
const LUA_PLACES: u64 = (1 << LUA_BLOCK) - 1;

/// Converts a pane or tab id to a Lua number.
///
/// Pane or tab id `id` as a Lua number below 2^53, so exact in a double.
/// This machine's ids go as its daemon (and `tern ls`) has them. A remote
/// host's are packed above [`LUA_PACKED`]: its slot (6 bits; hosts take the
/// first free slot), the low 26 bits of the connection block and the low 20
/// bits of the place in it. Every `tern` command and window that connects
/// takes a block, so a long-lived daemon's blocks outgrow 20 bits; 26 hold
/// 67 million connections, 20 a million panes per connection.
pub fn lua_id(id: u64) -> i64 {
	let (host, native) = (hosts::host_of(id), hosts::native(id));
	let id = if host == hosts::LOCAL && native < LUA_PACKED {
		native
	} else {
		let block = (native >> 32) & LUA_BLOCKS;
		LUA_PACKED | (u64::from(host) << LUA_HOST) | (block << LUA_BLOCK) | (native & LUA_PLACES)
	};
	i64::try_from(id).unwrap_or(i64::MAX)
}

/// The pane or tab id Lua number `n` names ([`lua_id`]'s inverse).
pub fn app_id(n: i64) -> u64 {
	let n = n.cast_unsigned();
	if n < LUA_PACKED {
		return hosts::tagged(hosts::LOCAL, n);
	}
	let host = hosts::HostId::try_from((n >> LUA_HOST) & 0x3f).unwrap_or(hosts::LOCAL);
	let block = (n >> LUA_BLOCK) & LUA_BLOCKS;
	hosts::tagged(host, (block << 32) | (n & LUA_PLACES))
}

/// Who a window operation acts for.
#[derive(Clone, Debug)]
pub enum Caller {
	/// A loaded plugin's window half.
	Plugin(String),
	/// Carly's window VM.
	Carly {
		/// What started the turn, for arrangement Undo grouping only.
		origin: tern_carly::Origin,
		/// The turn whose arrangement edits share an Undo snapshot.
		turn:   u64,
	},
}

impl Caller {
	/// Whether it is Carly, whose prompts light an agent's edge glow
	/// ([`Pane::carly_working`](crate::session::Pane::carly_working)); a
	/// plugin's do not.
	pub const fn is_carly(&self) -> bool {
		match self {
			Self::Plugin(_) => false,
			Self::Carly { .. } => true,
		}
	}

	/// Only an interactive spoken turn may bind the next voice handoff.
	pub const fn voice(&self) -> bool {
		matches!(self, Self::Carly { origin: tern_carly::Origin::Voice, .. })
	}

	/// Who the Carly tasks it schedules say made them.
	pub fn by(&self) -> tern_carly::By {
		match self {
			Self::Plugin(id) => tern_carly::By::Plugin(id.clone()),
			Self::Carly { .. } => tern_carly::By::Carly,
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{app_id, lua_id};
	use crate::session::hosts;

	#[test]
	fn lua_ids_round_trip_exactly_and_local_ones_match_the_daemon() {
		// Past the 4096th connection block, where ids once lost bits.
		let local = (0x10d2 << 32) | 2;
		assert_eq!(lua_id(local), 0x10d2_0000_0002);
		for id in [
			1,
			local,
			(0xf_ffff << 32) | 7,
			hosts::tagged(1, 5),
			hosts::tagged(3, (0x10d2 << 32) | 2),
			(0x7268d7 << 32) | 3,
			hosts::tagged(1, (0x7268d7 << 32) | 5),
			hosts::tagged(63, (0x3ff_ffff << 32) | 0xf_ffff),
		] {
			let n = lua_id(id);
			assert!((0..1 << 53).contains(&n), "{id:#x} → {n:#x} is not exact in a double");
			assert_eq!(app_id(n), id, "{id:#x}");
		}
		assert_ne!(lua_id(hosts::tagged(1, 5)), lua_id(hosts::tagged(2, 5)));
	}
}
