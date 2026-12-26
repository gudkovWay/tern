//! Selects the font backend, exactly one of `cfg(coretext)` (macOS and iOS),
//! `cfg(dwrite)` (Windows) and `cfg(portable)` (everywhere else, and on those
//! targets too with the `portable` feature).

use std::env;

fn main() {
	println!("cargo::rerun-if-changed=build.rs");
	println!("cargo::rustc-check-cfg=cfg(coretext, dwrite, portable)");
	let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
	let backend = if env::var_os("CARGO_FEATURE_PORTABLE").is_some() {
		"portable"
	} else {
		match os.as_str() {
			"macos" | "ios" => "coretext",
			"windows" => "dwrite",
			_ => "portable",
		}
	};
	println!("cargo::rustc-cfg={backend}");
}
