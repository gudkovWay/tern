//! Opt-in local CONNECT router. The username identifies a stream, not a credential.
//! Keep the proxy URL stable while the router changes upstreams between connections.
use std::{fs, io, path::Path};

use hmac::{Hmac, KeyInit, Mac};

fn root() -> Option<std::path::PathBuf> {
	crate::settings::config_dir().map(|dir| dir.join("ai-routes"))
}

fn endpoint(root: &Path, agent: &str, pane: u64) -> Option<String> {
	let port_file = root.join("port");
	if !port_file.exists() {
		return None;
	}
	// A broken opt-in must not silently restore a different provider proxy.
	let disabled = || Some(String::from("http://127.0.0.1:0"));
	let Some(port) = fs::read_to_string(port_file)
		.ok()
		.and_then(|s| s.trim().parse::<std::num::NonZeroU16>().ok())
	else {
		return disabled();
	};
	let Ok(secret) = fs::read(root.join("key")) else { return disabled() };
	if secret.len() != 32 {
		return disabled();
	}
	let user = format!("{agent}-{pane}");
	let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&secret).expect("fixed key size");
	mac.update(user.as_bytes());
	let token = stencil_encoding::hex::encode(&mac.finalize().into_bytes());
	Some(format!("http://{user}:{token}@127.0.0.1:{port}"))
}

pub(crate) fn pane_env(pane: u64, env: &mut Vec<(String, String)>) {
	let Some(root) = root() else { return };
	let Some(url) = endpoint(&root, "omp", pane) else { return };
	// The client otherwise reuses one host (and its first pane's provider env).
	let runtime = std::env::var_os("XDG_RUNTIME_DIR")
		.map(std::path::PathBuf::from)
		.filter(|path| path.is_absolute())
		.unwrap_or(root);
	let socket = runtime.join(format!("tern-omp-{pane}.sock"));
	env.push(("OMP_HOST_SOCKET".into(), socket.to_string_lossy().into_owned()));
	env.push(("PI_PROXY".into(), url));
}

#[cfg(desktop)]
pub(crate) fn agent_env(agent: &str) -> Vec<(String, String)> {
	if agent != "agy" {
		return Vec::new();
	}
	let Some(pane) = std::env::var("TERN_PANE").ok().and_then(|v| v.parse().ok()) else {
		return Vec::new();
	};
	let Some(url) = root().and_then(|root| endpoint(&root, agent, pane)) else {
		return Vec::new();
	};
	["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"]
		.into_iter()
		.map(|key| (key.into(), url.clone()))
		.collect()
}

pub(crate) fn inherit(from: u64, to: u64) -> Result<(), String> {
	let Some(root) = root() else { return Ok(()) };
	if from == to || !root.join("port").is_file() {
		return Ok(());
	}
	for agent in ["omp", "agy"] {
		copy_mode(&root, agent, from, to).map_err(|error| error.to_string())?;
	}
	Ok(())
}

fn copy_mode(root: &Path, agent: &str, from: u64, to: u64) -> io::Result<()> {
	let path = |id| root.join(format!("{agent}-{id}.mode"));
	match fs::read(path(from)) {
		Ok(bytes) => {
			let mut file = fs::File::create_new(path(to))?;
			io::Write::write_all(&mut file, &bytes)
		},
		Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
		Err(error) => Err(error),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn agent_routes_are_opt_in_and_forks_do_not_share_edits() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path();
		assert_eq!(endpoint(root, "omp", 1), None);
		fs::write(root.join("port"), "11222\n").unwrap();
		fs::write(root.join("key"), [1_u8; 32]).unwrap();
		assert_eq!(
			endpoint(root, "omp", 1).unwrap(),
			"http://omp-1:8f85c65f6231df2b009efd168692d7d61661801cd1ec62c231439c869585977f@127.0.0.1:11222"
		);
		assert_ne!(endpoint(root, "omp", 1), endpoint(root, "omp", 2));
		assert_ne!(endpoint(root, "omp", 1), endpoint(root, "agy", 1));
		fs::write(root.join("omp-1.mode"), "auto").unwrap();
		copy_mode(root, "omp", 1, 2).unwrap();
		fs::write(root.join("omp-1.mode"), "system").unwrap();
		assert_eq!(fs::read_to_string(root.join("omp-2.mode")).unwrap(), "auto");
		assert!(!root.join("agy-2.mode").exists());
	}
}
