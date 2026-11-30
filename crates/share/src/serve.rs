//! Step 4 of the share flow: shareable play links.
//!
//! Two link paths:
//!
//! * **itch.io project page** — `https://<user>.itch.io/<project>`,
//!   once published ([`itch_project_url`]).
//! * **Local play link** — a tiny std-only static file server
//!   ([`LocalServer`]) that serves the exported folder on
//!   `http://127.0.0.1:<port>/stanbeyond-game.html`. The same server
//!   is reachable on the LAN via [`lan_address`] (best effort), so
//!   the user can share the link with anyone on their Wi-Fi. When a LAN
//!   route is available, the server binds all interfaces; anyone able to
//!   reach the machine can access the served folder until it is stopped.
//!   It serves GETs only, and refuses
//!   path traversal (`..` never escapes the served folder).

use crate::{ShareError, ShareResult};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

/// `https://<user>.itch.io/<project>` — the public page once the
/// game is published.
pub fn itch_project_url(user: &str, project: &str) -> String {
    format!("https://{user}.itch.io/{project}")
}

/// Best-effort LAN address of this machine (the address other
/// devices on the same Wi-Fi use to reach it). Uses the UDP
/// connect trick: no packet is ever sent. Returns `None` when no
/// route exists (offline machine, VPN-only, ...).
pub fn lan_address() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    // Connecting a UDP socket sends nothing; it only picks the
    // source address the OS would use for this destination.
    socket.connect("8.8.8.8:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    if ip.is_loopback() || ip.is_unspecified() {
        None
    } else {
        Some(ip.to_string())
    }
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("json") => "application/json",
        Some("css") => "text/css; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        _ => "application/octet-stream",
    }
}

/// A background-thread static file server for one exported folder.
pub struct LocalServer {
    port: u16,
    dir: PathBuf,
    index: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LocalServer {
    /// Serve `dir` on an ephemeral localhost port. `index` is the
    /// file served for `/` (usually `stanbeyond-game.html`).
    pub fn serve_dir(dir: &Path, index: &str) -> ShareResult<Self> {
        let dir = dir
            .canonicalize()
            .map_err(|e| ShareError::ServeFailed(format!("cannot serve {}: {e}", dir.display())))?;
        let bind_addr = if lan_address().is_some() {
            "0.0.0.0:0"
        } else {
            "127.0.0.1:0"
        };
        let listener = TcpListener::bind(bind_addr)
            .map_err(|e| ShareError::ServeFailed(format!("bind {bind_addr} failed: {e}")))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| ShareError::ServeFailed(e.to_string()))?;
        let local_addr = listener.local_addr()?;
        let port = local_addr.port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let serve_dir = dir.clone();
        let index = index.to_string();
        let index_for_thread = index.clone();
        let handle = std::thread::spawn(move || {
            serve_loop(listener, serve_dir, &index_for_thread, &stop_flag);
        });
        Ok(Self {
            port,
            dir,
            index,
            stop,
            handle: Some(handle),
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The folder being served.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `http://127.0.0.1:<port>/<index>` — the shareable play link.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/{}", self.port, self.index)
    }

    /// Same server via the LAN address, if one is known — shareable
    /// with other devices on the same Wi-Fi.
    pub fn lan_url(&self) -> Option<String> {
        lan_address().map(|ip| format!("http://{ip}:{}/{}", self.port, self.index))
    }

    /// Stop the server thread. Safe to call twice; also runs on drop.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            // Wake the nonblocking accept loop so it notices the flag.
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            let _ = handle.join();
        }
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_loop(listener: TcpListener, dir: PathBuf, index: &str, stop: &AtomicBool) {
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => handle_connection(stream, &dir, index),
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
    }
}

fn handle_connection(mut stream: TcpStream, dir: &Path, index: &str) {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let mut buf = [0u8; 8192];
    let n = match stream.read(&mut buf) {
        Ok(n) => n,
        Err(_) => return,
    };
    let request = String::from_utf8_lossy(&buf[..n]);
    let mut lines = request.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_path = parts.next().unwrap_or("/");
    if method != "GET" {
        respond(&mut stream, 405, "text/plain", b"method not allowed");
        return;
    }
    // Strip query string, URL-decode %XX minimally, reject traversal.
    let path_part = raw_path.split('?').next().unwrap_or("/");
    let decoded = url_decode(path_part);
    let rel = decoded.trim_start_matches('/');
    let rel = if rel.is_empty() { index } else { rel };
    let candidate = dir.join(rel);
    let resolved = match candidate.canonicalize() {
        Ok(p) => p,
        Err(_) => {
            respond(&mut stream, 404, "text/plain", b"not found");
            return;
        }
    };
    if !resolved.starts_with(dir) {
        respond(&mut stream, 403, "text/plain", b"forbidden");
        return;
    }
    if !resolved.is_file() {
        respond(&mut stream, 404, "text/plain", b"not found");
        return;
    }
    match std::fs::read(&resolved) {
        Ok(bytes) => respond(&mut stream, 200, content_type(&resolved), &bytes),
        Err(_) => respond(&mut stream, 404, "text/plain", b"not found"),
    }
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                out.push((high << 4) | low);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn respond(stream: &mut TcpStream, status: u16, ctype: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::Scratch;
    use crate::LOADER_PAGE;

    fn http_get(url: &str) -> (u16, Vec<u8>) {
        // Minimal GET over TcpStream; returns (status, body).
        let rest = url.strip_prefix("http://").unwrap();
        let (hostport, path) = rest.split_once('/').unwrap_or((rest, ""));
        let (host, port) = hostport.split_once(':').unwrap();
        let port: u16 = port.parse().unwrap();
        let mut stream = TcpStream::connect((host, port)).unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(
                format!("GET /{path} HTTP/1.1\r\nHost: {hostport}\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .unwrap();
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw);
        let status: u16 = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|i| raw[i + 4..].to_vec())
            .unwrap_or_default();
        (status, body)
    }

    #[test]
    fn itch_project_url_format() {
        assert_eq!(
            itch_project_url("stanley", "my-game"),
            "https://stanley.itch.io/my-game"
        );
    }

    #[test]
    fn local_server_serves_the_loader_page_and_wasm() {
        let s = Scratch::new("serve-ok");
        let bundle = s.bundle();
        let mut server = LocalServer::serve_dir(&bundle, LOADER_PAGE).unwrap();
        assert!(server.url().starts_with("http://127.0.0.1:"));
        assert!(server.url().ends_with("/stanbeyond-game.html"));
        let (status, body) = http_get(&server.url());
        assert_eq!(status, 200);
        assert_eq!(body, b"<html>fake game</html>");
        let wasm_url = format!(
            "http://127.0.0.1:{}/pkg/stanbeyond_game_bg.wasm",
            server.port()
        );
        let (status, body) = http_get(&wasm_url);
        assert_eq!(status, 200);
        assert_eq!(body, b"\0asm\x01\0\0\0fake-wasm-bytes");
        let (status, _) = http_get(&format!("http://127.0.0.1:{}/nope.txt", server.port()));
        assert_eq!(status, 404);
        server.stop();
    }

    #[test]
    fn malformed_utf8_percent_escape_does_not_kill_local_server() {
        let s = Scratch::new("serve-bad-escape");
        let bundle = s.bundle();
        let mut server = LocalServer::serve_dir(&bundle, LOADER_PAGE).unwrap();

        let malformed = format!("http://127.0.0.1:{}/%aé", server.port());
        let (status, _) = http_get(&malformed);
        assert_eq!(
            status, 404,
            "malformed escape should be handled as a bad path"
        );

        let (status, body) = http_get(&server.url());
        assert_eq!(
            status, 200,
            "the server must remain alive after the bad request"
        );
        assert_eq!(body, b"<html>fake game</html>");
        server.stop();
    }

    #[test]
    fn local_server_blocks_path_traversal() {
        let s = Scratch::new("serve-trav");
        let bundle = s.bundle();
        // A secret file OUTSIDE the served folder.
        std::fs::write(s.path.join("secret.txt"), "do-not-serve").unwrap();
        let mut server = LocalServer::serve_dir(&bundle, LOADER_PAGE).unwrap();
        let (status, body) = http_get(&format!(
            "http://127.0.0.1:{}/..%2Fsecret.txt",
            server.port()
        ));
        assert_eq!(status, 403, "traversal must be refused, got body {body:?}");
        assert_ne!(body, b"do-not-serve");
        let (status, _) = http_get(&format!(
            "http://127.0.0.1:{}/..%2F..%2Fsecret.txt",
            server.port()
        ));
        assert_ne!(status, 200);
        server.stop();
    }

    #[test]
    fn local_server_rejects_a_missing_dir() {
        let s = Scratch::new("serve-missing");
        assert!(matches!(
            LocalServer::serve_dir(&s.path.join("nope"), LOADER_PAGE),
            Err(ShareError::ServeFailed(_))
        ));
    }

    #[test]
    fn lan_url_is_consistent_with_url_when_present() {
        let s = Scratch::new("serve-lan");
        let bundle = s.bundle();
        let mut server = LocalServer::serve_dir(&bundle, LOADER_PAGE).unwrap();
        if let Some(lan) = server.lan_url() {
            let (status, body) = http_get(&lan);
            assert_eq!(status, 200);
            assert_eq!(body, b"<html>fake game</html>");
            assert!(lan.ends_with("/stanbeyond-game.html"));
            assert!(
                !lan.contains("127.0.0.1"),
                "LAN URL must use the LAN address"
            );
            assert_eq!(lan_address().map(|ip| ip), {
                let rest = lan.strip_prefix("http://").unwrap();
                Some(rest.split(':').next().unwrap().to_string())
            });
        }
        // lan_address() returning None (offline VM) is also fine —
        // the test only asserts consistency when it is present.
        server.stop();
    }
}
