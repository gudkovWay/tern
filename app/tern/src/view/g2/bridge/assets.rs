//! Unauthenticated Even Hub preview. Never derive an APK path from request
//! bytes.

use std::ffi::CStr;

use tokio::io::{AsyncWrite, AsyncWriteExt};

const JSON: &str = "application/json";
const MAX_ASSET: usize = 2 * 1024 * 1024;

pub(super) struct Asset {
	file: &'static CStr,
	mime: &'static str,
}

impl Asset {
	pub fn lookup(path: &str) -> Option<Self> {
		let (file, mime) = match path {
			"/" | "/index.html" => (c"g2/index.html", "text/html"),
			"/main.js" => (c"g2/main.js", "text/javascript"),
			"/settings.css" => (c"g2/settings.css", "text/css"),
			"/app.json" => (c"g2/app.json", JSON),
			"/widget/manifest.json" => (c"g2/widget/manifest.json", JSON),
			"/widget/layout.json" => (c"g2/widget/layout.json", JSON),
			_ => return None,
		};
		Some(Self { file, mime })
	}

	#[cfg(target_os = "android")]
	fn load(&self) -> Option<Vec<u8>> {
		let app = stencil_platform::android::activity()?;
		let mut asset = app.asset_manager().open(self.file)?;
		let len = asset.length();
		if !(1..=MAX_ASSET).contains(&len) {
			return None;
		}
		// NDK assets are thread-local; release the handle before awaiting socket
		// I/O.
		let bytes = asset.buffer().ok()?;
		(bytes.len() == len).then(|| bytes.to_vec())
	}

	#[cfg(all(test, not(target_os = "android")))]
	fn load(&self) -> Option<Vec<u8>> {
		// Native tests don't require Bun's generated dist/ or an APK.
		macro_rules! source {
			($path:literal) => {
				include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../tern-g2/", $path)).to_vec()
			};
		}
		Some(match self.file.to_bytes() {
			b"g2/index.html" => source!("index.html"),
			b"g2/main.js" => vec![b' '; MAX_ASSET],
			b"g2/settings.css" => source!("settings.css"),
			b"g2/app.json" => source!("app.json"),
			b"g2/widget/manifest.json" => source!("public/widget/manifest.json"),
			b"g2/widget/layout.json" => source!("public/widget/layout.json"),
			_ => return None,
		})
	}

	pub async fn send(self, stream: &mut (impl AsyncWrite + Unpin)) -> std::io::Result<()> {
		let Some(bytes) = self.load() else {
			return stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Length: 0\r\n\r\n").await;
		};
		let head = format!(
			"HTTP/1.1 200 OK\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Type: {}; \
			 charset=utf-8\r\nContent-Length: {}\r\nX-Content-Type-Options: \
			 nosniff\r\nReferrer-Policy: no-referrer\r\nCross-Origin-Resource-Policy: \
			 same-origin\r\nContent-Security-Policy: default-src 'none'; script-src 'self'; \
			 style-src 'self'; connect-src 'self'; worker-src 'none'; base-uri 'none'; form-action \
			 'none'; frame-ancestors 'none'\r\n\r\n",
			self.mime,
			bytes.len()
		);
		stream.write_all(head.as_bytes()).await?;
		stream.write_all(&bytes).await
	}
}
