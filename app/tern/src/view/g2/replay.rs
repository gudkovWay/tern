//! A replay is data, never recorded commands to execute. Only an explicit save
//! persists a clip. The desktop opens the same offline viewer as the phone.
#[cfg(desktop)]
pub(in crate::view) mod desktop;
#[cfg(any(test, target_os = "android"))]
pub(super) mod record;
#[cfg(test)]
mod tests;

use std::{
	fs,
	io::{self, Write},
	path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::Tern;
use crate::daemon::omp::lens::MAX_REPLAY;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::view) enum Target {
	#[default]
	Phone,
	Desktop,
	Astra,
	Neon,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Shot {
	ms:       u32,
	rev:      u64,
	epoch:    u64,
	screen:   String,
	title:    String,
	lines:    Vec<String>,
	items:    Vec<String>,
	selected: Option<usize>,
	footer:   String,
	page:     usize,
	pages:    usize,
	review:   bool,
	masked:   bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Event {
	pub ms:     u32,
	pub rev:    u64,
	pub kind:   String,
	pub source: String,
	pub index:  Option<usize>,
	pub status: String,
	pub reason: String,
	pub ack:    Option<u32>,
	pub lens:   Option<u32>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Clip {
	pub saved:  u64,
	duration:   u32,
	plugin:     String,
	tern:       String,
	frames:     Vec<Shot>,
	events:     Vec<Event>,
	pub note:   String,
	pub target: Target,
	demo:       bool,
	pub mark:   Option<u32>,
	pub photo:  Option<String>,
}

impl Clip {
	fn valid(&self) -> bool {
		self.saved != 0
			&& self.duration <= 30_000
			&& self.note.len() <= 4096
			&& self.mark.is_none_or(|ms| ms <= self.duration)
			&& self.photo.as_ref().is_none_or(|s| {
				s.len() <= 192_000
					&& s.starts_with("data:image/jpeg;base64,")
					&& s[23..]
						.bytes()
						.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
			})
			&& (1..=256).contains(&self.frames.len())
			&& self.frames[0].ms == 0
			&& self.frames.is_sorted_by_key(|f| f.ms)
			&& self
				.frames
				.iter()
				.all(|f| f.ms <= self.duration && f.lines.len() <= 6 && f.items.len() <= 8)
			&& self.events.len() <= 512
			&& self.events.iter().all(|e| e.ms <= self.duration)
	}

	pub(super) fn encode(&self) -> Result<String, String> {
		if !self.valid() {
			return Err("Повреждённый эпизод".into());
		}
		let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
		if json.len() > MAX_REPLAY {
			return Err("Эпизод слишком большой. Сохрани более короткий отрезок".into());
		}
		Ok(json)
	}
}

fn directory() -> io::Result<PathBuf> {
	let root = stencil_sys::user::Env::current()
		.cache_dir("Tern")
		.ok_or_else(|| io::Error::other("Нет папки кэша"))?
		.join("g2-replay");
	let mut builder = fs::DirBuilder::new();
	#[cfg(unix)]
	{
		use std::os::unix::fs::DirBuilderExt;
		builder.mode(0o700);
	}
	builder.recursive(true).create(&root)?;
	Ok(root)
}

fn files(dir: &Path) -> io::Result<Vec<u64>> {
	let mut ids: Vec<u64> = fs::read_dir(dir)?
		.filter_map(|entry| {
			let entry = entry.ok()?;
			entry
				.file_name()
				.to_str()?
				.strip_suffix(".json")?
				.parse()
				.ok()
		})
		.collect();
	ids.sort_unstable_by(|a, b| b.cmp(a));
	Ok(ids)
}

pub(in crate::view) fn write_private(path: &Path, data: &str) -> io::Result<()> {
	let mut opts = fs::OpenOptions::new();
	#[cfg(unix)]
	{
		use std::os::unix::fs::OpenOptionsExt;
		opts.mode(0o600);
	}
	let temp = path.with_extension(format!("{}.tmp", std::process::id()));
	let mut out = opts.write(true).create_new(true).open(&temp)?;
	let result = out.write_all(data.as_bytes()).and_then(|()| {
		drop(out);
		fs::rename(&temp, path)
	});
	if result.is_err() {
		let _ = fs::remove_file(temp);
	}
	result
}

fn path(dir: &Path, id: u64) -> PathBuf {
	dir.join(format!("{id}.json"))
}

fn store(dir: &Path, id: u64, json: &str) -> io::Result<()> {
	write_private(&path(dir, id), json)?;
	for old in files(dir)?.into_iter().skip(8) {
		fs::remove_file(path(dir, old))?;
		let _ = fs::remove_file(path(dir, old).with_extension("html"));
	}
	// Invalidate a previously generated desktop history containing older clips.
	let _ = fs::remove_file(dir.join("G2-Replay.html"));
	Ok(())
}

pub(super) fn save(clip: &Clip) -> Result<String, String> {
	let json = clip.encode()?;
	directory()
		.and_then(|dir| store(&dir, clip.saved, &json))
		.map_err(|e| e.to_string())?;
	Ok(json)
}

fn load(dir: &Path, id: u64) -> io::Result<Clip> {
	let data = fs::read(path(dir, id))?;
	if data.len() <= MAX_REPLAY
		&& let Ok(clip) = serde_json::from_slice::<Clip>(&data)
		&& clip.valid()
		&& clip.saved == id
	{
		return Ok(clip);
	}
	Err(io::Error::other("Повреждённый эпизод"))
}

fn viewer(clips: &[Clip]) -> io::Result<String> {
	// No user bytes in executable script, attributes or HTML markup.
	let data = serde_json::to_string(clips)?.replace('<', "\\u003c");
	Ok(include_str!("replay/viewer.html")
		.replace("/*MEDIA*/", include_str!("replay/media.js"))
		.replace("/*PLAYER*/", include_str!("replay/player.js"))
		.replace("__CLIPS__", &data))
}

#[cfg(target_os = "android")]
#[derive(Deserialize)]
pub(super) struct Edit {
	pub saved:  u64,
	pub note:   String,
	pub target: Target,
	pub mark:   u32,
	pub photo:  Option<String>,
}

#[cfg(target_os = "android")]
pub(super) fn edit(json: &str) -> Result<Clip, String> {
	let patch: Edit = serde_json::from_str(json).map_err(|e| e.to_string())?;
	let mut clip = directory()
		.and_then(|dir| load(&dir, patch.saved))
		.map_err(|e| e.to_string())?;
	clip.note = patch.note;
	clip.mark = Some(patch.mark);
	clip.photo = patch.photo;
	clip.target = patch.target;
	Ok(clip)
}

pub(in crate::view) fn open(app: &mut Tern) {
	let result = (|| -> io::Result<()> {
		let dir = directory()?;
		let clips: Vec<_> = files(&dir)?
			.into_iter()
			.take(8)
			.filter_map(|id| load(&dir, id).ok())
			.collect();
		if clips.is_empty() {
			return Err(io::Error::other("Сначала сохрани эпизод на телефоне"));
		}
		let html = viewer(&clips)?;
		#[cfg(desktop)]
		{
			let file = dir.join("G2-Replay.html");
			write_private(&file, &html)?;
			app.system.open_path(&file);
		}
		#[cfg(target_os = "android")]
		if !stencil_platform::android_bridge::open_g2_replay(&html) {
			return Err(io::Error::other("Не удалось открыть просмотр"));
		}
		#[cfg(target_os = "android")]
		if let Some(mut driver) = app.g2.take() {
			driver.phone.viewer_open = true;
			app.g2.put(driver);
		}
		Ok(())
	})();
	if let Err(e) = result {
		stencil_kit::toast(&mut app.ui, "G2 Replay", &e.to_string());
	}
}
