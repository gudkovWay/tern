//! Builds the page table `src/lib.rs` includes from Tern's book
//! (`docs/src`): the pages `SUMMARY.md` links, in its order, titled with
//! its link text and grouped under its parts, each with its mdBook
//! `{{#include FILE}}`s expanded. The expanded pages go to `OUT_DIR/pages`,
//! and `OUT_DIR/pages.rs` lists them as `Page`s whose text `include_str!`s
//! them.

use std::{
	env,
	fmt::Write as _,
	fs,
	path::{Component, Path, PathBuf},
};

/// The book's source, from this crate.
const BOOK: &str = "../../docs/src";

/// How deep includes nest before the build gives up (mdBook's limit).
const MAX_DEPTH: usize = 10;

/// The include directive's opening.
const INCLUDE: &str = "{{#include ";

/// A chapter `SUMMARY.md` links.
struct Entry<'a> {
	/// Its file under the book, without `.md`.
	path:  &'a str,
	/// Its link text.
	title: &'a str,
	/// The part it is listed under; empty before the first.
	part:  &'a str,
}

fn main() {
	println!("cargo::rerun-if-changed=build.rs");
	let manifest_dir =
		PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
	let book = Path::new(BOOK);
	let out = PathBuf::from(env::var_os("OUT_DIR").expect("cargo sets OUT_DIR"));
	let pages = out.join("pages");
	fs::create_dir_all(&pages).expect("creating OUT_DIR/pages");
	let summary = read(&manifest_dir, &book.join("SUMMARY.md"));
	let mut table = String::from("&[\n");
	for (index, entry) in entries(&summary).into_iter().enumerate() {
		let file = normalize_relative(&book.join(format!("{}.md", entry.path)));
		let text = expand(&manifest_dir, &file, &read(&manifest_dir, &file), 0);
		let name = format!("{index}.md");
		write_if_changed(&pages.join(&name), &text);
		writeln!(
			table,
			"\tPage {{ path: {:?}, title: {:?}, part: {:?}, text: \
			 include_str!(concat!(env!(\"OUT_DIR\"), \"/pages/{name}\")) }},",
			entry.path, entry.title, entry.part,
		)
		.expect("writing to a String");
	}
	table.push_str("]\n");
	write_if_changed(&out.join("pages.rs"), &table);
}

/// Normalize a package-relative path lexically so `rerun-if-changed` stays
/// portable across worktrees sharing `CARGO_TARGET_DIR`.
fn normalize_relative(path: &Path) -> PathBuf {
	let mut out = Vec::new();
	for component in path.components() {
		match component {
			Component::CurDir => {},
			Component::ParentDir => {
				if matches!(out.last(), Some(Component::Normal(_))) {
					out.pop();
				} else {
					out.push(Component::ParentDir);
				}
			},
			other => out.push(other),
		}
	}
	out.into_iter().collect()
}

/// Write `content` to `path` only when the existing bytes differ, preserving
/// output timestamps on unchanged rebuilds.
fn write_if_changed(path: &Path, content: &str) {
	if fs::read(path).is_ok_and(|existing| existing == content.as_bytes()) {
		return;
	}
	fs::write(path, content).unwrap_or_else(|error| panic!("writing {}: {error}", path.display()));
}

/// File `rel` (relative to `manifest_dir`), read, and watched: a change
/// rebuilds the table.
fn read(manifest_dir: &Path, rel: &Path) -> String {
	let rel = normalize_relative(rel);
	println!("cargo::rerun-if-changed={}", rel.display());
	let full = manifest_dir.join(&rel);
	fs::read_to_string(&full).unwrap_or_else(|error| panic!("reading {}: {error}", full.display()))
}

/// The chapters `summary` links, in order. The first heading before any
/// chapter is the summary's title; every other names a part. Drafts (links
/// without a file) are left out.
fn entries(summary: &str) -> Vec<Entry<'_>> {
	let mut entries = Vec::new();
	let mut part = "";
	let mut titled = false;
	for line in summary.lines().map(str::trim) {
		if let Some(heading) = line.strip_prefix('#') {
			let heading = heading.trim_start_matches('#').trim();
			if titled || !entries.is_empty() {
				part = heading;
			}
			titled = true;
			continue;
		}
		let Some(open) = line.find('[') else { continue };
		let Some(close) = line[open..].find("](").map(|at| open + at) else {
			continue;
		};
		let Some(end) = line[close..].find(')').map(|at| close + at) else {
			continue;
		};
		let target = line[close + 2..end].trim().trim_start_matches("./");
		let Some(path) = target.strip_suffix(".md") else {
			continue;
		};
		entries.push(Entry { path, title: line[open + 1..close].trim(), part });
	}
	entries
}

/// `text` of `file` with its `{{#include FILE}}`s replaced by the files
/// they name (relative to `file`), themselves expanded, without mdBook's
/// `ANCHOR:` and `ANCHOR_END:` lines. The book includes whole files only:
/// a line range or anchor fails the build rather than including the wrong
/// text.
fn expand(manifest_dir: &Path, file: &Path, text: &str, depth: usize) -> String {
	assert!(depth <= MAX_DEPTH, "{}: includes nest deeper than {MAX_DEPTH}", file.display());
	let dir = file.parent().expect("a page lives in a directory");
	let mut out = String::with_capacity(text.len());
	let mut rest = text;
	while let Some(at) = rest.find(INCLUDE) {
		let Some(end) = rest[at..].find("}}").map(|end| at + end) else {
			break;
		};
		let target = rest[at + INCLUDE.len()..end].trim();
		assert!(
			!target.contains(':'),
			"{}: `{{{{#include {target}}}}}`: only whole-file includes are supported",
			file.display()
		);
		let included = normalize_relative(&dir.join(target));
		let content = read(manifest_dir, &included);
		let content = expand(manifest_dir, &included, &content, depth + 1);
		out.push_str(&rest[..at]);
		let mut ended = false;
		for line in content.lines() {
			if !line.contains("ANCHOR:") && !line.contains("ANCHOR_END:") {
				out.push_str(line);
				out.push('\n');
				ended = true;
			}
		}
		// The directive's own line break ends the included text.
		if ended && rest[end + 2..].starts_with('\n') {
			out.pop();
		}
		rest = &rest[end + 2..];
	}
	out.push_str(rest);
	out
}
