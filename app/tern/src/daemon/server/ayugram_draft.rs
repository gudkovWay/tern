//! Fail-closed local Unix-socket client for AyuGram's MCP RPC server
//! (`$AYUGRAM_MCP_SOCKET` or `$XDG_RUNTIME_DIR/ayugram-mcp.sock`).
//!
//! Used by Even G2 voice-reply draft fallback to save a cloud draft in AyuGram
//! (`search_chats` → `create_draft`) without ever logging message text or
//! connecting to an insecure socket.

#[cfg(unix)]
use std::{
	fs,
	io::{BufRead, BufReader, Read, Write},
	os::unix::{
		fs::{FileTypeExt, MetadataExt},
		net::UnixStream,
	},
	path::{Path, PathBuf},
	time::Duration,
};

#[cfg(unix)]
use serde_json::{Value, json};

#[cfg(unix)]
const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
#[cfg(unix)]
const SOCKET_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CHAT_LEN: usize = 256;
const MAX_TEXT_LEN: usize = 4_096;

/// Saves `text` as a cloud draft in the AyuGram chat matching `chat` via the
/// host's local owner-only Unix socket. Never logs `chat` or `text`.
#[cfg(unix)]
pub(super) fn save_draft(chat: &str, text: &str) -> Result<String, String> {
	let path = default_socket_path();
	save_draft_at(&path, chat, text)
}

#[cfg(not(unix))]
pub(super) fn save_draft(_chat: &str, _text: &str) -> Result<String, String> {
	Err(String::from("AyuGram MCP недоступен на этой платформе"))
}

#[cfg(unix)]
fn default_socket_path() -> PathBuf {
	if let Some(override_path) = std::env::var_os("AYUGRAM_MCP_SOCKET") {
		let s = override_path.to_string_lossy();
		let trimmed = s.trim();
		if !trimmed.is_empty() {
			return PathBuf::from(trimmed);
		}
	}
	if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
		let s = runtime_dir.to_string_lossy();
		let trimmed = s.trim();
		if !trimmed.is_empty() {
			return PathBuf::from(trimmed).join("ayugram-mcp.sock");
		}
	}
	// SAFETY: `geteuid` is always safe to call and has no preconditions.
	let euid = unsafe { libc::geteuid() };
	PathBuf::from(format!("/tmp/ayugram-mcp-{euid}")).join("ayugram-mcp.sock")
}

/// Fail-closed ownership & permission verification (`0700` dir, `0600` socket,
/// matching `euid`, non-symlink) mirroring `ayugram_mcp_bridge.py`.
#[cfg(unix)]
pub(crate) fn verify_socket_security(sock_path: &Path) -> Result<(), String> {
	// SAFETY: `geteuid` is always safe to call and has no preconditions.
	let euid = unsafe { libc::geteuid() };
	let parent = sock_path
		.parent()
		.ok_or_else(|| String::from("Некорректный путь к сокету AyuGram MCP"))?;

	let dir_meta = fs::symlink_metadata(parent)
		.map_err(|_| String::from("Каталог AyuGram MCP не найден"))?;
	if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
		return Err(String::from("Каталог AyuGram MCP небезопасен"));
	}
	if dir_meta.uid() != euid {
		return Err(String::from("Каталог AyuGram MCP принадлежит другому пользователю"));
	}
	if (dir_meta.mode() & 0o077) != 0 {
		return Err(String::from("Слишком открытые права каталога AyuGram MCP"));
	}

	let sock_meta = fs::symlink_metadata(sock_path)
		.map_err(|_| String::from("AyuGram MCP сокет не запущен"))?;
	if sock_meta.file_type().is_symlink() || !sock_meta.file_type().is_socket() {
		return Err(String::from("Путь AyuGram MCP не является Unix-сокетом"));
	}
	if sock_meta.uid() != euid {
		return Err(String::from("Сокет AyuGram MCP принадлежит другому пользователю"));
	}
	if (sock_meta.mode() & 0o077) != 0 {
		return Err(String::from("Слишком открытые права сокета AyuGram MCP"));
	}
	Ok(())
}

#[cfg(unix)]
pub(crate) fn save_draft_at(sock_path: &Path, chat: &str, text: &str) -> Result<String, String> {
	let chat = chat.trim();
	let text = text.trim();
	if chat.is_empty() || chat.len() > MAX_CHAT_LEN {
		return Err(String::from("Некорректное имя чата"));
	}
	if text.is_empty() || text.len() > MAX_TEXT_LEN {
		return Err(String::from("Пустой или слишком длинный черновик"));
	}

	verify_socket_security(sock_path)?;

	let stream = UnixStream::connect(sock_path)
		.map_err(|_| String::from("Не удалось подключиться к AyuGram MCP"))?;
	let _ = stream.set_read_timeout(Some(SOCKET_TIMEOUT));
	let _ = stream.set_write_timeout(Some(SOCKET_TIMEOUT));
	let reader_stream = stream
		.try_clone()
		.map_err(|_| String::from("Ошибка сокета AyuGram MCP"))?;
	let mut writer = stream;
	let mut reader = BufReader::new(reader_stream);

	let search_res = rpc_tool_call(
		&mut writer,
		&mut reader,
		1,
		"search_chats",
		json!({ "query": chat, "limit": 10 }),
	)?;
	let (chat_id, matched_title) = match_chat(&search_res, chat)
		.ok_or_else(|| String::from("Чат не найден в AyuGram"))?;

	let draft_res = rpc_tool_call(
		&mut writer,
		&mut reader,
		2,
		"create_draft",
		json!({ "chatId": chat_id, "text": text }),
	)?;
	if draft_res
		.get("status")
		.and_then(Value::as_str)
		.is_some_and(|s| matches!(s, "error" | "denied"))
	{
		return Err(String::from("AyuGram отклонил сохранение черновика"));
	}
	Ok(matched_title)
}

#[cfg(unix)]
fn rpc_tool_call<W: Write, R: BufRead>(
	writer: &mut W,
	reader: &mut R,
	req_id: u64,
	tool_name: &str,
	arguments: Value,
) -> Result<Value, String> {
	let frame = json!({
		"jsonrpc": "2.0",
		"id": req_id,
		"method": "tools.call",
		"params": {
			"name": tool_name,
			"arguments": arguments,
			"sessionId": "tern-g2-draft",
		}
	});
	let mut encoded = serde_json::to_vec(&frame)
		.map_err(|_| String::from("Ошибка кодирования запроса AyuGram MCP"))?;
	encoded.push(b'\n');
	if encoded.len() > MAX_FRAME_BYTES {
		return Err(String::from("Запрос AyuGram MCP превышает лимит"));
	}
	writer
		.write_all(&encoded)
		.and_then(|()| writer.flush())
		.map_err(|_| String::from("Ошибка отправки запроса AyuGram MCP"))?;

	let mut buf = Vec::new();
	let limit = (MAX_FRAME_BYTES as u64) + 1;
	let read = reader
		.take(limit)
		.read_until(b'\n', &mut buf)
		.map_err(|_| String::from("Таймаут ответа AyuGram MCP"))?;
	if read == 0 {
		return Err(String::from("AyuGram MCP закрыл соединение"));
	}
	if buf.len() > MAX_FRAME_BYTES {
		return Err(String::from("Ответ AyuGram MCP превышает лимит"));
	}

	let resp: Value = serde_json::from_slice(&buf)
		.map_err(|_| String::from("Некорректный JSON от AyuGram MCP"))?;
	let obj = resp
		.as_object()
		.ok_or_else(|| String::from("Некорректный ответ AyuGram MCP"))?;
	if let Some(err) = obj.get("error") {
		let msg = err
			.get("message")
			.and_then(Value::as_str)
			.unwrap_or("AyuGram MCP вернул ошибку");
		return Err(msg.chars().take(80).collect());
	}
	Ok(obj.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(unix)]
fn match_chat(result: &Value, query: &str) -> Option<(String, String)> {
	let items = result
		.get("chats")
		.and_then(Value::as_array)
		.or_else(|| result.get("results").and_then(Value::as_array))
		.or_else(|| result.get("items").and_then(Value::as_array))
		.or_else(|| result.as_array())?;

	let mut candidates: Vec<(String, String, String)> = Vec::new();
	for item in items {
		let id = item
			.get("chatId")
			.or_else(|| item.get("id"))
			.and_then(|v| {
				v.as_str()
					.map(str::to_owned)
					.or_else(|| v.as_i64().map(|n| n.to_string()))
					.or_else(|| v.as_u64().map(|n| n.to_string()))
			})
			.filter(|s| !s.is_empty());
		let Some(id) = id else { continue };
		let title = item
			.get("title")
			.or_else(|| item.get("name"))
			.or_else(|| item.get("chatTitle"))
			.and_then(Value::as_str)
			.unwrap_or("")
			.trim()
			.to_owned();
		let username = item
			.get("username")
			.and_then(Value::as_str)
			.unwrap_or("")
			.trim()
			.trim_start_matches('@')
			.to_owned();
		candidates.push((id, title, username));
	}
	if candidates.is_empty() {
		return None;
	}

	let q_lower = query.trim().to_lowercase();
	let q_user = q_lower.trim_start_matches('@');

	// 1. Exact case-insensitive title or username match.
	if let Some((id, title, _)) = candidates.iter().find(|(_, title, user)| {
		title.to_lowercase() == q_lower
			|| (!user.is_empty() && user.to_lowercase() == q_user)
	}) {
		return Some((id.clone(), if title.is_empty() { query.to_owned() } else { title.clone() }));
	}
	// 2. Single result returned by AyuGram search.
	if candidates.len() == 1 {
		let (id, title, _) = &candidates[0];
		return Some((id.clone(), if title.is_empty() { query.to_owned() } else { title.clone() }));
	}
	// 3. Prefix match on title.
	if let Some((id, title, _)) = candidates
		.iter()
		.find(|(_, title, _)| title.to_lowercase().starts_with(&q_lower))
	{
		return Some((id.clone(), title.clone()));
	}
	// 4. Substring match on title.
	if let Some((id, title, _)) = candidates
		.iter()
		.find(|(_, title, _)| title.to_lowercase().contains(&q_lower))
	{
		return Some((id.clone(), title.clone()));
	}
	None
}

#[cfg(all(test, unix))]
mod tests {
	use std::{
		os::unix::{fs::PermissionsExt, net::UnixListener},
		sync::{Arc, Mutex},
		thread,
	};

	use super::*;

	fn temp_dir(tag: &str, mode: u32) -> PathBuf {
		let uniq = format!(
			"tern-ayugram-test-{tag}-{}-{}",
			std::process::id(),
			std::time::SystemTime::now()
				.duration_since(std::time::UNIX_EPOCH)
				.unwrap()
				.as_nanos()
		);
		let dir = std::env::temp_dir().join(uniq);
		fs::create_dir_all(&dir).unwrap();
		fs::set_permissions(&dir, fs::Permissions::from_mode(mode)).unwrap();
		dir
	}

	#[test]
	fn rejects_missing_socket_and_insecure_permissions_fail_closed() {
		let dir = temp_dir("missing", 0o700);
		let missing = dir.join("ayugram-mcp.sock");
		assert!(save_draft_at(&missing, "Алекс", "Привет").is_err());

		// Socket with group/world-readable 0644 permissions must be rejected.
		let listener = UnixListener::bind(&missing).unwrap();
		fs::set_permissions(&missing, fs::Permissions::from_mode(0o644)).unwrap();
		let err = verify_socket_security(&missing).unwrap_err();
		assert!(err.contains("права"), "unexpected err: {err}");
		drop(listener);
		let _ = fs::remove_dir_all(&dir);

		// Parent dir with 0755 permissions must be rejected even if socket is 0600.
		let open_dir = temp_dir("open-dir", 0o755);
		let open_sock = open_dir.join("ayugram-mcp.sock");
		let listener = UnixListener::bind(&open_sock).unwrap();
		fs::set_permissions(&open_sock, fs::Permissions::from_mode(0o600)).unwrap();
		let err = verify_socket_security(&open_sock).unwrap_err();
		assert!(err.contains("права"), "unexpected err: {err}");
		drop(listener);
		let _ = fs::remove_dir_all(&open_dir);
	}

	#[test]
	fn searches_chat_and_creates_cloud_draft_over_owner_only_unix_socket() {
		let dir = temp_dir("ok", 0o700);
		let sock = dir.join("ayugram-mcp.sock");
		let listener = UnixListener::bind(&sock).unwrap();
		fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();

		let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
		let seen_srv = Arc::clone(&seen);
		let srv = thread::spawn(move || {
			let (stream, _) = listener.accept().unwrap();
			let mut writer = stream.try_clone().unwrap();
			let mut reader = BufReader::new(stream);
			for expected_id in [1u64, 2u64] {
				let mut line = String::new();
				reader.read_line(&mut line).unwrap();
				let req: Value = serde_json::from_str(&line).unwrap();
				seen_srv.lock().unwrap().push(req.clone());
				let resp = if expected_id == 1 {
					json!({
						"jsonrpc": "2.0",
						"id": 1,
						"result": {
							"chats": [
								{ "chatId": "111", "title": "Алексей Работа" },
								{ "chatId": "222", "title": "Алекс" }
							]
						}
					})
				} else {
					json!({
						"jsonrpc": "2.0",
						"id": 2,
						"result": { "ok": true }
					})
				};
				writeln!(writer, "{resp}").unwrap();
				writer.flush().unwrap();
			}
		});

		let matched = save_draft_at(&sock, "алекс", "Буду через 10 минут").unwrap();
		srv.join().unwrap();
		assert_eq!(matched, "Алекс");

		let requests = seen.lock().unwrap();
		assert_eq!(requests.len(), 2);
		assert_eq!(requests[0]["method"], "tools.call");
		assert_eq!(requests[0]["params"]["name"], "search_chats");
		assert_eq!(requests[0]["params"]["arguments"]["query"], "алекс");
		assert_eq!(requests[1]["params"]["name"], "create_draft");
		assert_eq!(requests[1]["params"]["arguments"]["chatId"], "222");
		assert_eq!(requests[1]["params"]["arguments"]["text"], "Буду через 10 минут");

		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn handles_rpc_error_and_unmatched_chat_cleanly() {
		let dir = temp_dir("err", 0o700);
		let sock = dir.join("ayugram-mcp.sock");
		let listener = UnixListener::bind(&sock).unwrap();
		fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();

		let srv = thread::spawn(move || {
			let (stream, _) = listener.accept().unwrap();
			let mut writer = stream.try_clone().unwrap();
			let mut reader = BufReader::new(stream);
			let mut line = String::new();
			reader.read_line(&mut line).unwrap();
			let resp = json!({
				"jsonrpc": "2.0",
				"id": 1,
				"error": { "code": -32010, "message": "Denied by policy" }
			});
			writeln!(writer, "{resp}").unwrap();
			writer.flush().unwrap();
		});

		let err = save_draft_at(&sock, "Алекс", "Тест").unwrap_err();
		srv.join().unwrap();
		assert!(err.contains("Denied by policy"));

		let _ = fs::remove_dir_all(&dir);
	}
}
