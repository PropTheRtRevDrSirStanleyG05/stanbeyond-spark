//! Steps 3–4 of the share flow: publish to itch.io via butler.
//!
//! The publish path is split in two so tests can prove the whole
//! flow without ever touching itch.io:
//!
//! * [`publish`] — the flow itself: read the key (missing key =
//!   [`ShareError::KeyMissing`], NO network attempted), resolve the
//!   `user/project` target, hand the zip to the [`Uploader`].
//! * [`Uploader`] — the transport. [`ButlerUploader`] is the real
//!   one (shells out to `butler push`, key via the `BUTLER_API_KEY`
//!   environment variable only — never argv, never logs).
//!   [`HttpUploader`] POSTs the zip to an HTTP endpoint and exists
//!   so tests can publish against a LOCAL mock server; it is also
//!   the seam a future non-butler uploader would use.
//!
//! Butler command shape (pinned by test):
//! `butler push <zip> <user>/<project>:<channel>`
//! with `BUTLER_API_KEY=<key>` in the child environment.

use crate::{
    butler_missing_message, read_api_key, redact_secret, ShareConfig, ShareError, ShareResult,
    DEFAULT_CHANNEL,
};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

/// Outcome of a publish attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishOutcome {
    /// What was published to, e.g. `stanley/my-game:html`.
    pub target: String,
    /// Public page URL once published (itch project page).
    pub url: Option<String>,
    /// Human-readable detail (butler's last line, or the mock
    /// server's response).
    pub detail: String,
}

/// A publish transport. Implementations must never log or echo the
/// API key.
pub trait Uploader {
    /// Upload `zip_path` for `target` (`user/project:channel`).
    /// `api_key` is the itch.io API key; how it is transmitted is
    /// the implementation's business — [`ButlerUploader`] uses the
    /// `BUTLER_API_KEY` env var, [`HttpUploader`] uses a Bearer
    /// header over the (test-local) endpoint.
    fn upload(&self, zip_path: &Path, target: &str, api_key: &str) -> ShareResult<PublishOutcome>;
}

/// The publish flow: key check → target resolution → uploader.
///
/// Order matters and is pinned by test: a missing key fails BEFORE
/// the uploader is ever called (so no network is attempted), and a
/// missing itch user fails before the key is even read.
pub fn publish(
    config: &ShareConfig,
    zip_path: &Path,
    uploader: &dyn Uploader,
) -> ShareResult<PublishOutcome> {
    let target = format!("{}:{}", config.itch_target()?, DEFAULT_CHANNEL);
    let api_key = read_api_key(config)?;
    uploader.upload(zip_path, &target, &api_key)
}

/// The exact butler invocation, built as pure data so tests can
/// assert on it without running anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ButlerCommand {
    pub program: String,
    /// argv (never contains the API key — see below).
    pub args: Vec<String>,
    /// Child environment additions: exactly one entry,
    /// `BUTLER_API_KEY=<key>`.
    pub env: Vec<(String, String)>,
}

/// Build the butler push command. The API key goes ONLY into
/// `env` (`BUTLER_API_KEY`); argv carries the zip path and the
/// `user/project:channel` target and must never contain the key
/// (asserted by test — argv is visible to `ps`).
pub fn butler_command(
    butler_program: &str,
    zip_path: &Path,
    target: &str,
    api_key: &str,
) -> ButlerCommand {
    ButlerCommand {
        program: butler_program.to_string(),
        args: vec![
            "push".to_string(),
            zip_path.to_string_lossy().into_owned(),
            target.to_string(),
        ],
        env: vec![("BUTLER_API_KEY".to_string(), api_key.to_string())],
    }
}

/// Is `butler` installed and runnable? Runs `butler --version`
/// and requires exit status 0. (A stub script that exits 0 counts
/// as "installed" — that is how tests fake butler.)
pub fn butler_available(butler_program: &str) -> bool {
    Command::new(butler_program)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The real uploader: shells out to `butler push`.
///
/// * Butler missing → [`ShareError::ButlerMissing`] with the
///   install URL (checked BEFORE any upload is attempted).
/// * Non-zero butler exit → [`ShareError::PublishFailed`] with
///   butler's stderr, key redacted.
pub struct ButlerUploader {
    pub butler_program: String,
}

impl ButlerUploader {
    pub fn new(butler_program: impl Into<String>) -> Self {
        Self {
            butler_program: butler_program.into(),
        }
    }

    pub fn from_config(config: &ShareConfig) -> Self {
        Self::new(config.butler_program())
    }
}

impl Uploader for ButlerUploader {
    fn upload(&self, zip_path: &Path, target: &str, api_key: &str) -> ShareResult<PublishOutcome> {
        if !butler_available(&self.butler_program) {
            return Err(ShareError::ButlerMissing(butler_missing_message()));
        }
        let cmd = butler_command(&self.butler_program, zip_path, target, api_key);
        let output = Command::new(&cmd.program)
            .args(&cmd.args)
            .envs(cmd.env.iter().map(|(k, v)| (k, v)))
            .output()
            .map_err(|e| ShareError::PublishFailed(format!("could not run butler: {e}")))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        if !output.status.success() {
            return Err(ShareError::PublishFailed(redact_secret(
                &format!("butler push exited {}: {}", output.status, stderr.trim()),
                api_key,
            )));
        }
        let detail = stdout
            .lines()
            .last()
            .unwrap_or("butler push ok")
            .to_string();
        let (user_project, _channel) = target.split_once(':').unwrap_or((target, DEFAULT_CHANNEL));
        let (user, project) = user_project.split_once('/').unwrap_or((user_project, ""));
        Ok(PublishOutcome {
            target: target.to_string(),
            url: if user.is_empty() || project.is_empty() {
                None
            } else {
                Some(format!("https://{user}.itch.io/{project}"))
            },
            detail: redact_secret(&detail, api_key),
        })
    }
}

/// Minimal HTTP uploader (std only, no HTTP client dependency).
/// POSTs the zip bytes to `endpoint` (e.g.
/// `http://127.0.0.1:PORT/upload`) with a `Bearer <key>` header
/// and requires a 2xx response. Used by tests against a LOCAL mock
/// server — never pointed at itch.io by this crate.
pub struct HttpUploader {
    pub endpoint: String,
}

impl HttpUploader {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
        }
    }
}

impl Uploader for HttpUploader {
    fn upload(&self, zip_path: &Path, target: &str, api_key: &str) -> ShareResult<PublishOutcome> {
        let (host, port, path) = parse_http_endpoint(&self.endpoint)?;
        reject_http_controls("request path", &path)?;
        reject_http_controls("API key", api_key)?;
        reject_http_controls("target", target)?;
        let body = std::fs::read(zip_path)?;
        let mut stream = TcpStream::connect((host.as_str(), port)).map_err(|e| {
            ShareError::PublishFailed(format!("connect to {host}:{port} failed: {e}"))
        })?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| ShareError::PublishFailed(e.to_string()))?;
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .map_err(|e| ShareError::PublishFailed(e.to_string()))?;
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/zip\r\nContent-Length: {}\r\nAuthorization: Bearer {api_key}\r\nConnection: close\r\nX-Butler-Target: {target}\r\n\r\n",
            body.len()
        );
        stream.write_all(request.as_bytes())?;
        stream.write_all(&body)?;
        stream.flush()?;
        let mut response = Vec::new();
        stream.read_to_end(&mut response)?;
        let header_end = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap_or(response.len());
        let headers = String::from_utf8_lossy(&response[..header_end]);
        let status: u32 = headers
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if (200..300).contains(&status) {
            Ok(PublishOutcome {
                target: target.to_string(),
                url: None,
                detail: format!("mock upload accepted (HTTP {status})"),
            })
        } else {
            Err(ShareError::PublishFailed(format!(
                "upload endpoint returned HTTP {status}: {}",
                redact_secret(&String::from_utf8_lossy(&response), api_key)
            )))
        }
    }
}

fn reject_http_controls(field: &str, value: &str) -> ShareResult<()> {
    if value.chars().any(char::is_control) {
        return Err(ShareError::InvalidConfig(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(())
}

/// Parse `http://host:port/path` (host defaults to 127.0.0.1,
/// port required, path defaults to `/`).
fn parse_http_endpoint(endpoint: &str) -> ShareResult<(String, u16, String)> {
    let rest = endpoint.strip_prefix("http://").ok_or_else(|| {
        ShareError::InvalidConfig(format!("endpoint must be http://…: {endpoint}"))
    })?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match hostport.split_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>().map_err(|_| {
                ShareError::InvalidConfig(format!("bad port in endpoint: {endpoint}"))
            })?,
        ),
        None => (hostport.to_string(), 80u16),
    };
    if host != "127.0.0.1" && !host.eq_ignore_ascii_case("localhost") {
        return Err(ShareError::InvalidConfig(
            "plain HTTP publishing is restricted to localhost; use the Butler uploader for remote publishing".to_string(),
        ));
    }
    Ok((host, port, path))
}

/// The dry-run text the editor shows before a real publish:
/// the exact butler command, plus where the key comes from. The
/// key itself is never rendered — not even as a placeholder next
/// to `BUTLER_API_KEY=` (an output layer that redacts
/// `NAME=value` lines would eat the whole command). The key is
/// named only by its source file.
pub fn publish_dry_run(config: &ShareConfig, zip_path: &Path) -> ShareResult<String> {
    let target = format!("{}:{}", config.itch_target()?, DEFAULT_CHANNEL);
    let cmd = butler_command(&config.butler_program(), zip_path, &target, "[REDACTED]");
    Ok(format!(
        "{} {}\n  (API key supplied to butler via the BUTLER_API_KEY environment variable, read from {})",
        cmd.program,
        cmd.args.join(" "),
        config.key_path().display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::tests::Scratch;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    #[test]
    fn http_upload_accepts_success_with_non_utf8_body() {
        use std::net::TcpListener;
        use std::thread;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 512];
            let mut request_end = None;
            loop {
                let n = stream.read(&mut chunk).unwrap();
                if n == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..n]);
                if request_end.is_none() {
                    if let Some(header_end) = request
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|i| i + 4)
                    {
                        let headers = String::from_utf8_lossy(&request[..header_end]);
                        let content_length = headers
                            .lines()
                            .find(|line| line.to_ascii_lowercase().starts_with("content-length:"))
                            .and_then(|line| line.split_once(':')?.1.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        request_end = Some(header_end + content_length);
                    }
                }
                if request_end.is_some_and(|end| request.len() >= end) {
                    break;
                }
            }
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n\xff\xfe",
                )
                .unwrap();
        });
        let scratch = Scratch::new("non-utf8-http");
        let zip = scratch.path.join("payload.zip");
        std::fs::write(&zip, b"zip").unwrap();
        let result =
            HttpUploader::new(format!("http://{addr}/upload")).upload(&zip, "u/p:html", "key");
        server.join().unwrap();
        assert_eq!(
            result.unwrap().detail,
            "mock upload accepted (HTTP 200)",
            "a successful response must not depend on body UTF-8"
        );
    }

    #[test]
    fn http_upload_rejects_control_characters_before_connecting() {
        use std::io::ErrorKind;
        use std::net::TcpListener;

        let scratch = Scratch::new("http-header-controls");
        let zip = scratch.path.join("payload.zip");
        std::fs::write(&zip, b"zip").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let valid_endpoint = format!("http://{addr}/upload");

        let invalid_requests = [
            (
                format!("http://{addr}/upload\r\nX-Injected: yes"),
                "u/p:html",
                "key",
                "request path",
            ),
            (
                valid_endpoint.clone(),
                "u/p:html",
                "key\r\nX-Injected: yes",
                "API key",
            ),
            (
                valid_endpoint,
                "u/p:html\r\nX-Injected: yes",
                "key",
                "target",
            ),
        ];

        for (endpoint, target, api_key, field) in invalid_requests {
            let error = HttpUploader::new(endpoint)
                .upload(&zip, target, api_key)
                .unwrap_err();
            assert!(matches!(error, ShareError::InvalidConfig(_)));
            assert!(error.to_string().contains(field));
            assert!(matches!(
                listener.accept(),
                Err(ref error) if error.kind() == ErrorKind::WouldBlock
            ));
        }
    }

    /// Uploader that records whether it was called (and with what).
    /// Never touches a network.
    struct CountingUploader {
        calls: Arc<Mutex<Vec<(PathBuf, String)>>>,
    }
    impl CountingUploader {
        fn new() -> (Self, Arc<Mutex<Vec<(PathBuf, String)>>>) {
            let calls = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    calls: calls.clone(),
                },
                calls,
            )
        }
    }
    impl Uploader for CountingUploader {
        fn upload(
            &self,
            zip_path: &Path,
            target: &str,
            _api_key: &str,
        ) -> ShareResult<PublishOutcome> {
            self.calls
                .lock()
                .unwrap()
                .push((zip_path.to_path_buf(), target.to_string()));
            Ok(PublishOutcome {
                target: target.to_string(),
                url: Some("https://stanley.itch.io/my-game".to_string()),
                detail: "counted".to_string(),
            })
        }
    }

    fn keyed_config(s: &Scratch) -> ShareConfig {
        let mut cfg = ShareConfig::new(s.path.clone(), "my-game");
        cfg.itch_user = Some("stanley".to_string());
        cfg.itch_project = Some("my-game".to_string());
        let slot = s.path.join("itch.key");
        std::fs::write(&slot, "test-key-123\n").unwrap();
        cfg.key_path = Some(slot);
        cfg
    }

    #[test]
    fn publish_with_missing_key_calls_no_uploader_and_no_network() {
        let s = Scratch::new("pub-nokey");
        let mut cfg = ShareConfig::new(s.path.clone(), "my-game");
        cfg.itch_user = Some("stanley".to_string());
        // No key file at all.
        let (uploader, calls) = CountingUploader::new();
        let err = publish(&cfg, Path::new("game.zip"), &uploader).unwrap_err();
        assert!(matches!(err, ShareError::KeyMissing(_)));
        assert!(err.to_string().contains(crate::ITCH_API_KEYS_URL));
        assert!(
            calls.lock().unwrap().is_empty(),
            "uploader must never be called"
        );
    }

    #[test]
    fn publish_with_key_reaches_uploader_with_target() {
        let s = Scratch::new("pub-ok");
        let cfg = keyed_config(&s);
        let (uploader, calls) = CountingUploader::new();
        let out = publish(&cfg, Path::new("game.zip"), &uploader).unwrap();
        assert_eq!(out.target, "stanley/my-game:html");
        assert_eq!(out.url.as_deref(), Some("https://stanley.itch.io/my-game"));
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1, "stanley/my-game:html");
    }

    #[test]
    fn publish_without_itch_user_fails_before_key_read() {
        let s = Scratch::new("pub-nouser");
        let cfg = ShareConfig::new(s.path.clone(), "my-game");
        let (uploader, calls) = CountingUploader::new();
        let err = publish(&cfg, Path::new("game.zip"), &uploader).unwrap_err();
        assert!(matches!(err, ShareError::InvalidConfig(_)));
        assert!(calls.lock().unwrap().is_empty());
    }

    #[test]
    fn butler_command_keeps_key_out_of_argv() {
        let cmd = butler_command(
            "butler",
            Path::new("/tmp/my-game-web.zip"),
            "stanley/my-game:html",
            "SECRET-KEY-XYZ",
        );
        assert_eq!(cmd.program, "butler");
        assert_eq!(
            cmd.args,
            vec!["push", "/tmp/my-game-web.zip", "stanley/my-game:html"]
        );
        assert_eq!(
            cmd.env,
            vec![("BUTLER_API_KEY".to_string(), "SECRET-KEY-XYZ".to_string())]
        );
        // The key appears nowhere in argv (visible via `ps`).
        assert!(!cmd.args.iter().any(|a| a.contains("SECRET-KEY-XYZ")));
    }

    #[test]
    fn butler_missing_is_a_clear_error_with_install_url() {
        let up = ButlerUploader::new("/definitely/not/a/real/butler-binary");
        let err = up
            .upload(Path::new("g.zip"), "stanley/my-game:html", "k")
            .unwrap_err();
        assert!(matches!(err, ShareError::ButlerMissing(_)));
        assert!(err.to_string().contains(crate::BUTLER_INSTALL_URL));
        assert!(!butler_available("/definitely/not/a/real/butler-binary"));
    }

    #[test]
    fn butler_stub_records_env_key_and_succeeds() {
        // A fake `butler` shell script that records its environment
        // and argv, then exits 0 — proves the real uploader passes
        // the key via env, not argv.
        let s = Scratch::new("butler-stub");
        let stub = s.path.join("butler");
        std::fs::write(
            &stub,
            "#!/usr/bin/env bash\nif [ \"$1\" = \"--version\" ]; then echo 'butler 1.2.3'; exit 0; fi\necho \"ARGS:$*\" > \"$0.args\"\necho \"KEY:$BUTLER_API_KEY\" > \"$0.key\"\necho 'push ok: my-game'\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(butler_available(stub.to_str().unwrap()));
        let up = ButlerUploader::new(stub.to_str().unwrap());
        let out = up
            .upload(
                Path::new("game.zip"),
                "stanley/my-game:html",
                "SECRET-KEY-XYZ",
            )
            .unwrap();
        assert_eq!(out.url.as_deref(), Some("https://stanley.itch.io/my-game"));
        assert_eq!(out.detail, "push ok: my-game");
        let args = std::fs::read_to_string(format!("{}.args", stub.display())).unwrap();
        assert!(args.contains("push game.zip stanley/my-game:html"));
        assert!(!args.contains("SECRET-KEY-XYZ"), "key must not be in argv");
        let key = std::fs::read_to_string(format!("{}.key", stub.display())).unwrap();
        assert_eq!(key.trim(), "KEY:SECRET-KEY-XYZ", "key must arrive via env");
    }

    #[test]
    fn butler_nonzero_exit_is_publish_failed_with_redacted_stderr() {
        let s = Scratch::new("butler-fail");
        let stub = s.path.join("butler");
        std::fs::write(
            &stub,
            "#!/usr/bin/env bash\nif [ \"$1\" = \"--version\" ]; then exit 0; fi\necho 'bad key SECRET-KEY-XYZ rejected' >&2\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let up = ButlerUploader::new(stub.to_str().unwrap());
        let err = up
            .upload(
                Path::new("game.zip"),
                "stanley/my-game:html",
                "SECRET-KEY-XYZ",
            )
            .unwrap_err();
        assert!(matches!(err, ShareError::PublishFailed(_)));
        assert!(
            !err.to_string().contains("SECRET-KEY-XYZ"),
            "stderr must be redacted"
        );
        assert!(err.to_string().contains("[REDACTED]"));
    }

    /// A one-shot local mock HTTP server: records the request, then
    /// answers with the given status. Returns (endpoint, recorded).
    struct MockServer {
        endpoint: String,
        recorded: Arc<Mutex<Option<(String, Vec<u8>)>>>,
    }
    fn mock_server(status: u16) -> MockServer {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let recorded: Arc<Mutex<Option<(String, Vec<u8>)>>> = Arc::new(Mutex::new(None));
        let rec = recorded.clone();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
                let mut chunk = [0u8; 4096];
                // Read headers first.
                let mut headers = Vec::new();
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            headers.extend_from_slice(&chunk[..n]);
                            if headers.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let header_end = headers
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|i| i + 4)
                    .unwrap_or(headers.len());
                let header_text = String::from_utf8_lossy(&headers[..header_end]).into_owned();
                let content_length: usize = header_text
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("content-length:"))
                    .and_then(|l| l.split(':').nth(1)?.trim().parse().ok())
                    .unwrap_or(0);
                let mut body = headers[header_end..].to_vec();
                while body.len() < content_length {
                    match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => body.extend_from_slice(&chunk[..n]),
                        Err(_) => break,
                    }
                }
                body.truncate(content_length);
                *rec.lock().unwrap() = Some((header_text, body));
                let reason = if status == 200 { "OK" } else { "Error" };
                let _ = stream.write_all(
                    format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK").as_bytes(),
                );
                let _ = stream.flush();
            }
        });
        MockServer {
            endpoint: format!("http://127.0.0.1:{port}/upload"),
            recorded,
        }
    }

    #[test]
    fn publish_flow_posts_zip_to_local_mock_server_not_itch() {
        let s = Scratch::new("pub-mock");
        let bundle = s.bundle();
        let zip_path = s.path.join("my-game-web.zip");
        crate::package::create_zip(&bundle, &zip_path).unwrap();
        let zip_bytes = std::fs::read(&zip_path).unwrap();
        let server = mock_server(200);
        let cfg = keyed_config(&s);
        let up = HttpUploader::new(server.endpoint.clone());
        let out = publish(&cfg, &zip_path, &up).unwrap();
        assert_eq!(out.target, "stanley/my-game:html");
        // The mock server received exactly the zip bytes.
        let rec = server.recorded.lock().unwrap();
        let (headers, body) = rec.as_ref().expect("mock server saw no request");
        assert!(
            headers.starts_with("POST /upload HTTP/1.1"),
            "got: {headers}"
        );
        assert!(headers.contains("Content-Type: application/zip"));
        assert!(headers.contains("Authorization: Bearer test-key-123"));
        assert!(headers.contains("X-Butler-Target: stanley/my-game:html"));
        assert_eq!(
            body, &zip_bytes,
            "uploaded body must be the zip byte-for-byte"
        );
        assert_eq!(&body[..4], b"PK\x03\x04");
        // And the endpoint is localhost, never itch.io.
        assert!(server.endpoint.contains("127.0.0.1"));
        assert!(!server.endpoint.contains("itch.io"));
    }

    #[test]
    fn mock_server_error_is_publish_failed() {
        let s = Scratch::new("pub-mock-err");
        let bundle = s.bundle();
        let zip_path = s.path.join("g.zip");
        crate::package::create_zip(&bundle, &zip_path).unwrap();
        let server = mock_server(500);
        let cfg = keyed_config(&s);
        let up = HttpUploader::new(server.endpoint);
        let err = publish(&cfg, &zip_path, &up).unwrap_err();
        assert!(matches!(err, ShareError::PublishFailed(_)));
        assert!(err.to_string().contains("HTTP 500"));
    }

    #[test]
    fn dry_run_shows_the_command_with_key_redacted() {
        let s = Scratch::new("pub-dryrun");
        let cfg = keyed_config(&s);
        let text = publish_dry_run(&cfg, Path::new("my-game-web.zip")).unwrap();
        assert!(text.contains("butler push my-game-web.zip stanley/my-game:html"));
        assert!(text.contains("BUTLER_API_KEY"));
        assert!(text.contains(&cfg.key_path().display().to_string()));
        assert!(
            !text.contains("test-key-123"),
            "the real key must never appear"
        );
        // No `NAME=value` shape: output layers that redact
        // credential assignments must not be able to eat the command.
        assert!(!text.contains("BUTLER_API_KEY="));
    }
}

#[cfg(test)]
mod audit_regressions {
    use super::*;

    #[test]
    fn rejects_remote_http_endpoints_for_bearer_credentials() {
        assert!(parse_http_endpoint("http://uploads.example:8080/upload").is_err());
        assert!(parse_http_endpoint("http://127.0.0.1:8080/upload").is_ok());
    }
}
