//! STANBEYOND Spark — byok crate (v0.1)
//!
//! Bring-your-own-key AI only. **No built-in AI, no bundled model, no
//! API key anywhere in code.** The client speaks the OpenAI-compatible
//! `POST /chat/completions` API, so it works against local endpoints
//! (Ollama `http://localhost:11434/v1`, LM Studio
//! `http://localhost:1234/v1`) and any OpenAI-compatible cloud endpoint.
//!
//! Keys come from the environment (`STANBEYOND_BYOK_API_KEY`) or from a
//! local JSON config file the user owns — never from source code, and
//! never logged. `Debug` for [`ByokConfig`] masks the key.
//!
//! Errors are honest: a refused connection, a 401, or a malformed
//! response is returned as [`ByokError`], never papered over with a
//! fake success.

#[cfg(not(target_arch = "wasm64"))]
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;
use thiserror::Error;

/// Default base URLs.
pub const OLLAMA_BASE_URL: &str = "http://localhost:11434/v1";
pub const LM_STUDIO_BASE_URL: &str = "http://localhost:1234/v1";
pub const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";

/// Environment variables read by [`ByokConfig::from_env`].
pub const ENV_BASE_URL: &str = "STANBEYOND_BYOK_BASE_URL";
pub const ENV_API_KEY: &str = "STANBEYOND_BYOK_API_KEY";
pub const ENV_MODEL: &str = "STANBEYOND_BYOK_MODEL";

/// Errors from the BYOK client. Every variant names the real failure.
#[derive(Debug, Error)]
pub enum ByokError {
    #[cfg(not(target_arch = "wasm64"))]
    #[error("HTTP transport error calling {url}: {source}")]
    Transport {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[cfg(target_arch = "wasm64")]
    #[error("BYOK network access is unavailable in the wasm64-unknown-unknown runtime")]
    Unavailable,
    #[error("HTTP {status} from {url}: {body}")]
    Status {
        url: String,
        status: u16,
        body: String,
    },
    #[error("could not parse response from {url}: {source}")]
    Parse {
        url: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("response from {url} had no usable content")]
    EmptyResponse { url: String },
    #[error("could not read config file {path}: {source}")]
    ConfigRead {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("could not parse config file {path}: {source}")]
    ConfigParse {
        path: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid base URL `{0}`: {1}")]
    InvalidUrl(String, String),
}

/// Configuration for one BYOK endpoint. The API key is optional:
/// local endpoints (Ollama / LM Studio) usually need none.
#[derive(Clone, Serialize, Deserialize)]
pub struct ByokConfig {
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    pub model: String,
}

impl fmt::Debug for ByokConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ByokConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "***redacted***"))
            .field("model", &self.model)
            .finish()
    }
}

impl ByokConfig {
    /// Ollama on localhost, no key, model `llama3.1` (override as needed).
    pub fn ollama() -> Self {
        Self {
            base_url: OLLAMA_BASE_URL.to_string(),
            api_key: None,
            model: "llama3.1".to_string(),
        }
    }

    /// LM Studio on localhost, no key, model `local-model` (LM Studio
    /// accepts any loaded model id here; set it to the loaded one).
    pub fn lm_studio() -> Self {
        Self {
            base_url: LM_STUDIO_BASE_URL.to_string(),
            api_key: None,
            model: "local-model".to_string(),
        }
    }

    /// An OpenAI-compatible cloud endpoint with an explicit key.
    /// The key is passed in by the caller (env var / config file),
    /// never hardcoded.
    pub fn openai_compatible(base_url: &str, api_key: &str, model: &str) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key: Some(api_key.to_string()),
            model: model.to_string(),
        }
    }

    /// Read config from the environment. Defaults: Ollama base URL,
    /// no key, model `llama3.1`. Any of the three env vars overrides
    /// its field.
    pub fn from_env() -> Self {
        let mut cfg = Self::ollama();
        if let Ok(v) = std::env::var(ENV_BASE_URL) {
            if !v.trim().is_empty() {
                cfg.base_url = v.trim_end_matches('/').to_string();
            }
        }
        if let Ok(v) = std::env::var(ENV_API_KEY) {
            if !v.trim().is_empty() {
                cfg.api_key = Some(v);
            }
        }
        if let Ok(v) = std::env::var(ENV_MODEL) {
            if !v.trim().is_empty() {
                cfg.model = v;
            }
        }
        cfg
    }

    /// Read config from a local JSON file, e.g.:
    /// ```json
    /// { "base_url": "http://localhost:11434/v1", "api_key": "ollama", "model": "llama3.1" }
    /// ```
    /// `api_key` may be omitted for local endpoints.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ByokError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|e| ByokError::ConfigRead {
            path: path.display().to_string(),
            source: e,
        })?;
        let mut cfg: Self = serde_json::from_str(&text).map_err(|e| ByokError::ConfigParse {
            path: path.display().to_string(),
            source: e,
        })?;
        cfg.base_url = cfg.base_url.trim_end_matches('/').to_string();
        Ok(cfg)
    }

    /// URL of the chat-completions endpoint.
    pub fn chat_url(&self) -> String {
        append_endpoint(&self.base_url, "chat/completions")
    }

    /// URL of the models endpoint.
    pub fn models_url(&self) -> String {
        append_endpoint(&self.base_url, "models")
    }
}

fn append_endpoint(base_url: &str, endpoint: &str) -> String {
    let suffix_start = base_url
        .find(|character| character == '?' || character == '#')
        .unwrap_or(base_url.len());
    let (base_path, suffix) = base_url.split_at(suffix_start);
    format!("{}/{}{}", base_path.trim_end_matches('/'), endpoint, suffix)
}

/// One chat message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: &str) -> Self {
        Self {
            role: "system".to_string(),
            content: content.to_string(),
        }
    }
    pub fn user(content: &str) -> Self {
        Self {
            role: "user".to_string(),
            content: content.to_string(),
        }
    }
    pub fn assistant(content: &str) -> Self {
        Self {
            role: "assistant".to_string(),
            content: content.to_string(),
        }
    }
}

/// Exact wire shape of an OpenAI-compatible chat-completions request.
/// `stream` is always sent (false) so servers never stream unexpectedly.
#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    pub stream: bool,
}

impl ChatRequest {
    pub fn new(model: &str, messages: Vec<ChatMessage>) -> Self {
        Self {
            model: model.to_string(),
            messages,
            temperature: None,
            max_tokens: None,
            stream: false,
        }
    }
}

/// Subset of a chat-completions response we actually use.
#[derive(Debug, Clone, Deserialize)]
pub struct ChatResponse {
    #[serde(default)]
    pub choices: Vec<ChatChoice>,
    /// Some servers return an `error` object instead of choices.
    #[serde(default)]
    pub error: Option<ApiErrorBody>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatChoice {
    #[serde(default)]
    pub message: Option<ChatMessage>,
    /// Some servers put the text in `text` (completions-style).
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApiErrorBody {
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default, rename = "type")]
    pub error_type: Option<String>,
    #[serde(default)]
    pub code: Option<serde_json::Value>,
}

/// `GET /models` response shape.
#[derive(Debug, Clone, Deserialize)]
pub struct ModelsResponse {
    #[serde(default)]
    pub data: Vec<ModelEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelEntry {
    pub id: String,
}

/// OpenAI-compatible chat client. No key is ever stored in code;
/// [`ByokConfig`] carries whatever the user configured.
#[cfg(not(target_arch = "wasm64"))]
#[derive(Debug, Clone)]
pub struct ByokClient {
    config: ByokConfig,
    http: Client,
}

#[cfg(not(target_arch = "wasm64"))]
impl ByokClient {
    /// Build a client from config. Fails only if the base URL is not
    /// a parseable HTTP(S) URL — no network traffic happens here.
    pub fn new(config: ByokConfig) -> Result<Self, ByokError> {
        let parsed = reqwest::Url::parse(&config.base_url)
            .map_err(|e| ByokError::InvalidUrl(config.base_url.clone(), e.to_string()))?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(ByokError::InvalidUrl(
                config.base_url.clone(),
                format!("unsupported scheme `{}`", parsed.scheme()),
            ));
        }
        // reqwest's wasm (fetch) ClientBuilder has no `timeout`
        // method — the browser fetch API has no request timeout.
        // On wasm32 the client is built without one; native keeps
        // the 120 s timeout.
        #[cfg(not(target_family = "wasm"))]
        let http = Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .build()
            .map_err(|e| ByokError::Transport {
                url: config.base_url.clone(),
                source: e,
            })?;
        #[cfg(target_family = "wasm")]
        let http = Client::builder()
            .build()
            .map_err(|e| ByokError::Transport {
                url: config.base_url.clone(),
                source: e,
            })?;
        Ok(Self { config, http })
    }

    /// The config this client was built with.
    pub fn config(&self) -> &ByokConfig {
        &self.config
    }

    /// Send a chat-completions request and return the assistant's text.
    /// Honest errors: connection refused, 401/404/500 with the server's
    /// body, and malformed responses all surface as [`ByokError`].
    pub async fn chat(&self, messages: &[ChatMessage]) -> Result<String, ByokError> {
        self.chat_with_options(messages, None, None).await
    }

    /// Like [`chat`](Self::chat) with optional sampling overrides.
    pub async fn chat_with_options(
        &self,
        messages: &[ChatMessage],
        temperature: Option<f32>,
        max_tokens: Option<u32>,
    ) -> Result<String, ByokError> {
        let url = self.config.chat_url();
        let mut req = ChatRequest::new(&self.config.model, messages.to_vec());
        req.temperature = temperature;
        req.max_tokens = max_tokens;

        let mut call = self.http.post(&url).json(&req);
        if let Some(key) = &self.config.api_key {
            call = call.bearer_auth(key);
        }
        let resp = call.send().await.map_err(|e| ByokError::Transport {
            url: url.clone(),
            source: e,
        })?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| ByokError::Transport {
            url: url.clone(),
            source: e,
        })?;
        if !status.is_success() {
            return Err(ByokError::Status {
                url,
                status: status.as_u16(),
                body: text.chars().take(500).collect(),
            });
        }
        let parsed: ChatResponse = serde_json::from_str(&text).map_err(|e| ByokError::Parse {
            url: url.clone(),
            source: e,
        })?;
        if let Some(err) = &parsed.error {
            return Err(ByokError::Status {
                url,
                status: status.as_u16(),
                body: err
                    .message
                    .clone()
                    .unwrap_or_else(|| "server returned an error object".to_string()),
            });
        }
        let content = parsed
            .choices
            .first()
            .and_then(|c| {
                c.message
                    .as_ref()
                    .map(|m| m.content.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .or(c.text.as_deref())
            })
            .map(str::trim)
            .map(str::to_string)
            .filter(|s| !s.is_empty());
        content.ok_or(ByokError::EmptyResponse { url })
    }

    /// Best-effort model list: returns the model ids the server
    /// reports. Transport / HTTP errors are still returned honestly;
    /// a response without a `data` array yields an empty list.
    pub async fn list_models(&self) -> Result<Vec<String>, ByokError> {
        let url = self.config.models_url();
        let mut call = self.http.get(&url);
        if let Some(key) = &self.config.api_key {
            call = call.bearer_auth(key);
        }
        let resp = call.send().await.map_err(|e| ByokError::Transport {
            url: url.clone(),
            source: e,
        })?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| ByokError::Transport {
            url: url.clone(),
            source: e,
        })?;
        if status == StatusCode::NOT_FOUND {
            // Some local servers do not implement /models at all.
            return Ok(vec![]);
        }
        if !status.is_success() {
            return Err(ByokError::Status {
                url,
                status: status.as_u16(),
                body: text.chars().take(500).collect(),
            });
        }
        let parsed: ModelsResponse = serde_json::from_str(&text).map_err(|e| ByokError::Parse {
            url: url.clone(),
            source: e,
        })?;
        Ok(parsed.data.into_iter().map(|m| m.id).collect())
    }
}

/// wasm64-unknown-unknown currently has no supported HTTP transport in
/// this project. Keep the public client API available, but fail honestly
/// instead of enabling unsupported native networking or pretending to
/// have sent a request.
#[cfg(target_arch = "wasm64")]
#[derive(Debug, Clone)]
pub struct ByokClient {
    config: ByokConfig,
}

#[cfg(target_arch = "wasm64")]
impl ByokClient {
    pub fn new(config: ByokConfig) -> Result<Self, ByokError> {
        Ok(Self { config })
    }

    pub fn config(&self) -> &ByokConfig {
        &self.config
    }

    pub async fn chat(&self, _messages: &[ChatMessage]) -> Result<String, ByokError> {
        Err(ByokError::Unavailable)
    }

    pub async fn chat_with_options(
        &self,
        _messages: &[ChatMessage],
        _temperature: Option<f32>,
        _max_tokens: Option<u32>,
    ) -> Result<String, ByokError> {
        Err(ByokError::Unavailable)
    }

    pub async fn list_models(&self) -> Result<Vec<String>, ByokError> {
        Err(ByokError::Unavailable)
    }
}

#[cfg(all(test, not(target_arch = "wasm64")))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::thread;

    /// Tiny single-shot HTTP stub: listens on 127.0.0.1:0, serves one
    /// canned response, and reports the raw request it received.
    /// Reads until the full request (headers + Content-Length body)
    /// has arrived, so no assertion depends on TCP segmentation.
    /// No external network, no real key.
    fn mock_server(
        status: u16,
        reason: &str,
        body: &str,
    ) -> (u16, mpsc::Receiver<String>, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let body = body.to_string();
        let reason = reason.to_string();
        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw: Vec<u8> = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = find_subslice(&raw, b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&raw[..pos]).to_string();
                    let len = headers
                        .lines()
                        .find_map(|l| {
                            l.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    if raw.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            let _ = tx.send(String::from_utf8_lossy(&raw).to_string());
            let resp = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                status,
                reason,
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        });
        (port, rx, handle)
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn mock_client(port: u16) -> ByokClient {
        ByokClient::new(ByokConfig {
            base_url: format!("http://127.0.0.1:{}", port),
            api_key: Some("test-key-not-real".to_string()),
            model: "mock-model".to_string(),
        })
        .unwrap()
    }

    #[test]
    fn request_body_has_exact_chat_completions_shape() {
        let req = ChatRequest {
            model: "llama3.1".to_string(),
            messages: vec![
                ChatMessage::system("You are a game dev helper."),
                ChatMessage::user("Add a coin to the scene."),
            ],
            temperature: Some(0.7),
            max_tokens: None,
            stream: false,
        };
        let value = serde_json::to_value(&req).unwrap();
        assert_eq!(
            value,
            json!({
                "model": "llama3.1",
                "messages": [
                    { "role": "system", "content": "You are a game dev helper." },
                    { "role": "user", "content": "Add a coin to the scene." }
                ],
                // f32 0.7 serializes as its exact value 0.699999988079071.
                "temperature": 0.7f32,
                "stream": false
            }),
            "max_tokens must be omitted when None; stream must be present and false"
        );
    }

    #[test]
    fn request_body_omits_optional_fields_when_unset() {
        let req = ChatRequest::new("local-model", vec![ChatMessage::user("hi")]);
        let value = serde_json::to_value(&req).unwrap();
        assert_eq!(
            value,
            json!({
                "model": "local-model",
                "messages": [{ "role": "user", "content": "hi" }],
                "stream": false
            })
        );
    }

    #[test]
    fn response_parsing_extracts_assistant_content() {
        let body = r#"{
            "id": "chatcmpl-1", "object": "chat.completion",
            "choices": [{ "index": 0, "message": { "role": "assistant", "content": "Here is your coin." }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 6, "total_tokens": 11 }
        }"#;
        let parsed: ChatResponse = serde_json::from_str(body).unwrap();
        let content = parsed.choices[0].message.as_ref().unwrap().content.clone();
        assert_eq!(content, "Here is your coin.");
    }

    #[test]
    fn response_parsing_handles_error_object() {
        let body = r#"{"error": {"message": "Incorrect API key provided.", "type": "invalid_request_error", "code": "invalid_api_key"}}"#;
        let parsed: ChatResponse = serde_json::from_str(body).unwrap();
        assert_eq!(
            parsed.error.as_ref().unwrap().message.as_deref(),
            Some("Incorrect API key provided.")
        );
    }

    #[test]
    fn config_from_env_and_redacted_debug() {
        std::env::set_var(ENV_BASE_URL, "http://localhost:1234/v1");
        std::env::set_var(ENV_API_KEY, "super-secret-key");
        std::env::set_var(ENV_MODEL, "qwen3-8b");
        let cfg = ByokConfig::from_env();
        assert_eq!(cfg.base_url, "http://localhost:1234/v1");
        assert_eq!(cfg.api_key.as_deref(), Some("super-secret-key"));
        assert_eq!(cfg.model, "qwen3-8b");
        let debug = format!("{:?}", cfg);
        assert!(
            !debug.contains("super-secret-key"),
            "key must never appear in Debug: {debug}"
        );
        assert!(debug.contains("***redacted***"));
        std::env::remove_var(ENV_BASE_URL);
        std::env::remove_var(ENV_API_KEY);
        std::env::remove_var(ENV_MODEL);
    }

    #[test]
    fn config_from_file_round_trips() {
        let dir = std::env::temp_dir().join("byok-test-config");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("byok.json");
        std::fs::write(
            &path,
            r#"{"base_url": "http://localhost:11434/v1/", "model": "llama3.1"}"#,
        )
        .unwrap();
        let cfg = ByokConfig::from_file(&path).unwrap();
        assert_eq!(
            cfg.base_url, "http://localhost:11434/v1",
            "trailing slash is trimmed"
        );
        assert_eq!(cfg.api_key, None);
        assert_eq!(cfg.model, "llama3.1");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalid_base_url_is_rejected_before_any_network() {
        let err = ByokClient::new(ByokConfig {
            base_url: "ftp://example.com".to_string(),
            api_key: None,
            model: "x".to_string(),
        })
        .unwrap_err();
        assert!(matches!(err, ByokError::InvalidUrl(..)), "got: {err}");
    }

    #[test]
    fn config_appends_endpoints_before_query_and_fragment() {
        let cfg = ByokConfig {
            base_url: "https://example.test/v1/?tenant=x#section".to_string(),
            api_key: None,
            model: "x".to_string(),
        };

        assert_eq!(
            cfg.chat_url(),
            "https://example.test/v1/chat/completions?tenant=x#section"
        );
        assert_eq!(
            cfg.models_url(),
            "https://example.test/v1/models?tenant=x#section"
        );
    }

    #[tokio::test]
    async fn chat_against_mock_server() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":"Mock reply here."}}]}"#;
        let (port, rx, handle) = mock_server(200, "OK", body);
        let client = mock_client(port);
        let reply = client
            .chat(&[ChatMessage::user("hello")])
            .await
            .expect("mock chat must succeed");
        assert_eq!(reply, "Mock reply here.");
        let raw = rx.recv().unwrap();
        assert!(
            raw.starts_with("POST /chat/completions HTTP/1.1"),
            "got: {raw}"
        );
        // reqwest/http writes header names lowercase on the wire.
        let raw_lower = raw.to_ascii_lowercase();
        assert!(
            raw_lower.contains("authorization: bearer test-key-not-real"),
            "got: {raw}"
        );
        assert!(raw.contains(r#""model":"mock-model""#));
        assert!(raw.contains(r#""stream":false"#));
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn chat_falls_back_to_text_when_message_content_is_empty() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":""},"text":"usable fallback"}]}"#;
        let (port, _rx, handle) = mock_server(200, "OK", body);
        let client = mock_client(port);
        let reply = client.chat(&[ChatMessage::user("hello")]).await;
        handle.join().unwrap();
        assert_eq!(reply.unwrap(), "usable fallback");
    }

    #[tokio::test]
    async fn chat_endpoint_is_appended_before_base_query() {
        let body = r#"{"choices":[{"message":{"role":"assistant","content":"OK"}}]}"#;
        let (port, rx, handle) = mock_server(200, "OK", body);
        let client = ByokClient::new(ByokConfig {
            base_url: format!("http://127.0.0.1:{port}/v1?tenant=x"),
            api_key: None,
            model: "mock-model".to_string(),
        })
        .unwrap();

        client.chat(&[ChatMessage::user("hello")]).await.unwrap();
        let raw = rx.recv().unwrap();
        assert!(
            raw.starts_with("POST /v1/chat/completions?tenant=x HTTP/1.1"),
            "got: {raw}"
        );
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn models_endpoint_is_appended_before_base_query() {
        let (port, rx, handle) = mock_server(200, "OK", r#"{"data":[]}"#);
        let client = ByokClient::new(ByokConfig {
            base_url: format!("http://127.0.0.1:{port}/v1?tenant=x"),
            api_key: None,
            model: "mock-model".to_string(),
        })
        .unwrap();

        assert!(client.list_models().await.unwrap().is_empty());
        let raw = rx.recv().unwrap();
        assert!(
            raw.starts_with("GET /v1/models?tenant=x HTTP/1.1"),
            "got: {raw}"
        );
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn chat_reports_401_honestly() {
        let body =
            r#"{"error":{"message":"Incorrect API key provided.","type":"invalid_request_error"}}"#;
        let (port, _rx, handle) = mock_server(401, "Unauthorized", body);
        let client = mock_client(port);
        let err = client.chat(&[ChatMessage::user("hi")]).await.unwrap_err();
        match &err {
            ByokError::Status { status, body, .. } => {
                assert_eq!(*status, 401);
                assert!(body.contains("Incorrect API key"), "got: {body}");
            }
            other => panic!("expected a 401 Status error, got: {other}"),
        }
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn chat_reports_connection_refused_honestly() {
        // Port 1 on localhost is (practically) never listening.
        let client = ByokClient::new(ByokConfig {
            base_url: "http://127.0.0.1:1".to_string(),
            api_key: None,
            model: "x".to_string(),
        })
        .unwrap();
        let err = client.chat(&[ChatMessage::user("hi")]).await.unwrap_err();
        // reqwest classifies a refused TCP connect as a connect error;
        // the top-level message alone does not name it, so assert on
        // the classification, not on a substring.
        assert!(
            matches!(&err, ByokError::Transport { source, .. } if source.is_connect()),
            "expected a connect-classified transport error, got: {err}"
        );
        assert!(err.to_string().contains("127.0.0.1:1"));
    }

    #[tokio::test]
    async fn list_models_against_mock_server() {
        let body = r#"{"object":"list","data":[{"id":"llama3.1"},{"id":"qwen3-8b"}]}"#;
        let (port, rx, handle) = mock_server(200, "OK", body);
        let client = mock_client(port);
        let models = client.list_models().await.expect("mock list must succeed");
        assert_eq!(models, vec!["llama3.1", "qwen3-8b"]);
        let raw = rx.recv().unwrap();
        assert!(raw.starts_with("GET /models HTTP/1.1"), "got: {raw}");
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn list_models_missing_endpoint_is_empty_not_an_error() {
        let (port, _rx, handle) = mock_server(404, "Not Found", r#"{"error":"not found"}"#);
        let client = mock_client(port);
        let models = client
            .list_models()
            .await
            .expect("404 /models is best-effort");
        assert!(models.is_empty());
        handle.join().unwrap();
    }
}
