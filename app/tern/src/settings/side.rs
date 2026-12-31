//! Which machine each preference belongs to.
//!
//! A remote host's panes run on it and show in a window on another machine,
//! and both machines keep a `settings.json`. Every field of [`Settings`]
//! says whose value counts (`#[side(…)]`, read by `#[settings]`):
//!
//! - [`Side::VIEWER`] (a field without the attribute): the window's, on every
//!   host its panes run on: fonts, theme, keys, chat style, how prompts and
//!   surfaces look. The window tells each host's daemon the ones its panes need
//!   (on attach and as they change, `Session::join_host`), and in each pane it
//!   starts (the native prompt goes with the spawn); a daemon's own file is
//!   only the default for what it restores before any window said.
//! - [`Side::HOST`]: the machine's that runs the programs: its shell, the agent
//!   CLIs it wraps, sharing its sessions. That machine's daemon reads them from
//!   its own file; in a remote tab the Settings screen shows and saves the
//!   host's through its daemon ([`host_part`], [`apply_host`]).
//! - [`Side::BOTH`]: each machine applies its own (checking for updates, which
//!   plugins load); in a remote tab the Settings screen edits either.

use serde_json::{Map, Value};
use stencil_settings::{Schema, Side};

use super::Settings;

/// The side of the preference at dotted `key` (`shell`, `agents.auto_acp`).
pub fn of(key: &str) -> Option<Side> {
	Settings::side(&key.split('.').collect::<Vec<_>>())
}

/// The host preferences of `settings` (those whose side includes
/// [`Side::HOST`]) as a JSON tree in `settings.json`'s shape: what a host's
/// daemon tells a window that edits them.
pub fn host_part(settings: &Settings) -> Map<String, Value> {
	let Ok(Value::Object(tree)) = serde_json::to_value(settings) else {
		return Map::new();
	};
	let mut part = Map::new();
	keep_host(tree, &mut Vec::new(), &mut part);
	part
}

/// Moves the host leaves of `tree` (at `path`) into `out`.
fn keep_host(tree: Map<String, Value>, path: &mut Vec<String>, out: &mut Map<String, Value>) {
	for (key, value) in tree {
		path.push(key);
		let keys: Vec<&str> = path.iter().map(String::as_str).collect();
		match (Settings::side(&keys), value) {
			(Some(side), value) if side.host() => {
				out.insert(path.last().cloned().unwrap_or_default(), value);
			},
			(None, Value::Object(section)) => {
				let mut inner = Map::new();
				keep_host(section, path, &mut inner);
				if !inner.is_empty() {
					out.insert(path.last().cloned().unwrap_or_default(), Value::Object(inner));
				}
			},
			_ => {},
		}
		path.pop();
	}
}

/// Applies `patch` ([`host_part`]'s shape, any subset) to `settings`,
/// clamped.
///
/// # Errors
/// A key the settings lack or that isn't the host's (a viewer preference
/// a window sent), or a value of the wrong type; `settings` is unchanged.
pub fn apply_host(settings: &mut Settings, patch: &Map<String, Value>) -> Result<(), String> {
	let mut tree = serde_json::to_value(&*settings).map_err(|error| error.to_string())?;
	merge(&mut tree, patch, &mut Vec::new())?;
	let mut next: Settings = serde_json::from_value(tree).map_err(|error| error.to_string())?;
	next.clamp();
	*settings = next;
	Ok(())
}

/// Writes `patch`'s host leaves into `tree` at `path`.
fn merge(
	tree: &mut Value,
	patch: &Map<String, Value>,
	path: &mut Vec<String>,
) -> Result<(), String> {
	for (key, value) in patch {
		path.push(key.clone());
		let keys: Vec<&str> = path.iter().map(String::as_str).collect();
		let slot = tree
			.as_object_mut()
			.ok_or_else(|| format!("`{}` is not a section", keys[..keys.len() - 1].join(".")))?
			.entry(key.clone())
			.or_insert(Value::Null);
		match (Settings::side(&keys), value) {
			(Some(side), value) if side.host() => *slot = value.clone(),
			(Some(_), _) => return Err(format!("`{}` is not a host preference", keys.join("."))),
			(None, Value::Object(section)) if slot.is_object() => merge(slot, section, path)?,
			(None, _) => return Err(format!("Unknown preference `{}`.", keys.join("."))),
		}
		path.pop();
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::*;

	#[test]
	fn host_part_carries_host_leaves_only_and_applies_back() {
		let mut there = Settings { shell: String::from("/bin/zsh"), ..Settings::default() };
		there.agents.auto_acp = Some(true);
		there.agents.notify_turn_finished = false;
		there.font_size = 20;
		let part = host_part(&there);
		assert_eq!(part["shell"], json!("/bin/zsh"));
		assert_eq!(part["agents"]["auto_acp"], json!(true));
		assert!(part.get("font_size").is_none(), "the viewer's");
		assert!(part["agents"].get("notify_turn_finished").is_none(), "the viewer's");
		assert!(part.contains_key("auto_update"), "each machine's own");

		let mut here = Settings::default();
		apply_host(&mut here, &part).expect("host keys");
		assert_eq!(here.shell, "/bin/zsh");
		assert_eq!(here.agents.auto_acp, Some(true));
		assert!(here.agents.notify_turn_finished, "viewer leaves stay");
		assert_eq!(here.font_size, Settings::default().font_size);
	}

	#[test]
	fn apply_host_refuses_viewer_and_unknown_keys_and_bad_values() {
		let before = Settings::default();
		for patch in [
			json!({"font_size": 30}),
			json!({"agents": {"notify_turn_finished": true}}),
			json!({"nonsense": 1}),
			json!({"agents": {"nonsense": 1}}),
			json!({"shell": 5}),
		] {
			let mut settings = before.clone();
			assert!(apply_host(&mut settings, patch.as_object().expect("object")).is_err(), "{patch}");
			assert_eq!(settings, before, "{patch}");
		}
	}
}
