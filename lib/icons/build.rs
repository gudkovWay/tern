//! Generates the [`Icon`] set from `svg/*.svg` (`stencil-icons-build`), which
//! publishes the base icon names via `DEP_STENCIL_ICONS_NAMES` so dependent
//! crates can extend the set without depending on this checkout's path.

use std::path::Path;

fn main() {
	stencil_icons_build::generate(&[Path::new("svg")], "Icon", "file");
}
