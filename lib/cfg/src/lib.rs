//! Target-class cfg aliases for build scripts: code writes `#[cfg(desktop)]`
//! instead of spelling `not(any(target_arch = "wasm32", target_os = "ios",
//! target_os = "android"))`.
//!
//! - `wasm`: the web (`target_arch = "wasm32"`).
//! - `native`: every target but the web.
//! - `hosts`: every target but iOS and Android, the ones where programs are
//!   spawned and sessions hosted (the web included).
//! - `desktop`: `native` and `hosts`: macOS, Windows and Linux.
//!
//! A crate using them lists `stencil-cfg` under `[build-dependencies]` and
//! calls [`emit`] from its build script:
//!
//! ```ignore
//! fn main() {
//! 	stencil_cfg::emit();
//! }
//! ```

use std::env;

/// Declares the four aliases to `check-cfg` and sets those the target has.
pub fn emit() {
	println!("cargo::rerun-if-changed=build.rs");
	println!("cargo::rustc-check-cfg=cfg(wasm, native, hosts, desktop)");
	let wasm = is_wasm();
	let hosts = is_hosts();
	for (name, on) in
		[("wasm", wasm), ("native", !wasm), ("hosts", hosts), ("desktop", !wasm && hosts)]
	{
		if on {
			println!("cargo::rustc-cfg={name}");
		}
	}
}

/// Whether the target is the web (`cfg(wasm)`).
#[must_use]
pub fn is_wasm() -> bool {
	env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|arch| arch == "wasm32")
}

/// Whether the target is neither iOS nor Android (`cfg(hosts)`).
#[must_use]
pub fn is_hosts() -> bool {
	env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os != "ios" && os != "android")
}

/// Whether the target is a desktop: neither the web, iOS nor Android
/// (`cfg(desktop)`).
#[must_use]
pub fn is_desktop() -> bool {
	!is_wasm() && is_hosts()
}
