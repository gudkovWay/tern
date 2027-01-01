//! Private, read-only call history. G2 demos and agent handoff never read this
//! directory.
use std::{io, path::PathBuf};

use tern_carly::replay::Replay;

use super::Tern;

const TITLE: &str = "Carly Voice Replay";

fn directory() -> io::Result<PathBuf> {
	#[cfg(target_os = "android")]
	if stencil_platform::android::device_bridge::is_app_locked() {
		return Err(io::Error::other("Разблокируй Tern"));
	}
	stencil_sys::user::Env::current()
		.cache_dir("Tern")
		.map(|root| root.join("carly/voice-replay"))
		.ok_or_else(|| io::Error::other("Нет папки кэша"))
}

pub(super) fn save(app: &mut Tern, call: &Replay) {
	if let Err(e) = directory().and_then(|dir| call.save(&dir)) {
		stencil_kit::toast(&mut app.ui, TITLE, &format!("Звонок не сохранён: {e}"));
	}
}

fn viewer(calls: &[Replay]) -> io::Result<String> {
	let json = serde_json::to_string(calls)?.replace('<', "\\u003c");
	Ok(include_str!("replay.html").replace("__CALLS__", &json))
}

pub(in crate::view) fn open(app: &mut Tern) {
	let result = (|| -> io::Result<()> {
		let dir = directory()?;
		let calls = Replay::recent(&dir)?;
		if calls.is_empty() {
			return Err(io::Error::other(
				"Здесь появятся завершённые звонки Gemini Live. Только текст, без аудио.",
			));
		}
		let html = viewer(&calls)?;
		#[cfg(desktop)]
		{
			let file = dir.join("Carly-Voice-Replay.html");
			crate::view::g2::replay::write_private(&file, &html)?;
			app.system.open_path(&file);
		}
		#[cfg(target_os = "android")]
		if !stencil_platform::android_bridge::open_g2_replay(&html) {
			return Err(io::Error::other("Не удалось открыть историю"));
		}
		Ok(())
	})();
	if let Err(error) = result {
		stencil_kit::toast(&mut app.ui, TITLE, &error.to_string());
	}
}

#[cfg(all(test, desktop))]
mod tests {
	use tern_carly::replay::{Entry, Kind::*};

	use super::*;

	#[test]
	fn voice_history_is_inert_and_distinguishes_recovery_from_playback() {
		let event = |ms, kind, text: &str| Entry { ms, kind, text: text.into(), id: String::new() };
		let mut call = Replay {
			started:   1_798_831_981_000_000,
			phone:     true,
			executor:  tern_carly::HELIUM_LOW.into(),
			truncated: false,
			events:    vec![
				event(1210, Heard, "Мы говорим про Тёрн."),
				event(2160, Said, "Да, про Тёрн."),
				event(4420, Heard, "Открой новую вкладку."),
				event(4960, Withheld, "У меня нет доступа к браузеру."),
				event(4970, Recovery, "Нет вызова carly"),
				event(4972, Queued, "Открой новую вкладку."),
				event(4975, Sent, tern_carly::HELIUM_LOW),
				event(5700, Tool, "lua · Done"),
				event(6070, Result, "Открыта вкладка Tern."),
				event(7340, Said, "Открыла вкладку в Тёрне."),
				event(9100, End, ""),
			],
		};
		let mut earlier = call.clone();
		earlier.started -= 300_000_000;
		earlier.events.truncate(3);
		earlier
			.events
			.push(event(4620, Cancel, "</script><img src=x>"));
		for e in &mut call.events[3..9] {
			e.id = "local:1".into();
		}
		let html = viewer(&[call, earlier]).unwrap();
		assert!(!html.contains("</script><img"));
		assert!(html.contains("\\u003c/script>"));
		assert!(html.contains("\"kind\":\"withheld\""));
		assert!(html.contains("\"kind\":\"said\""));
		if let Some(path) = std::env::var_os("TERN_VOICE_REPLAY_FIXTURE") {
			crate::view::g2::replay::write_private(std::path::Path::new(&path), &html).unwrap();
		}
	}
}
