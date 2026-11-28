# byok — STANBEYOND Spark

Bring-your-own-key AI only. **No built-in AI, no bundled model, no
API key anywhere in code.** An OpenAI-compatible chat-completions
client (reqwest + tokio + serde_json) that works against local
endpoints and any OpenAI-compatible cloud endpoint.

## Endpoints

| Preset | Base URL | Key |
|---|---|---|
| Ollama | `http://localhost:11434/v1` | none needed |
| LM Studio | `http://localhost:1234/v1` | none needed |
| OpenAI-compatible cloud | e.g. `https://api.openai.com/v1` | yours, from env/file |

## Configuration

Keys come from the environment or from a local JSON config file the
user owns — never from source code, and never logged. `Debug` for
`ByokConfig` prints the key as `***redacted***`.

```rust
use byok::{ByokClient, ByokConfig, ChatMessage};

// Local, no key:
let client = ByokClient::new(ByokConfig::ollama())?;
let client = ByokClient::new(ByokConfig::lm_studio())?;

// From the environment (STANBEYOND_BYOK_BASE_URL /
// STANBEYOND_BYOK_API_KEY / STANBEYOND_BYOK_MODEL):
let client = ByokClient::new(ByokConfig::from_env())?;

// From a local JSON file (api_key may be omitted for local endpoints):
// { "base_url": "http://localhost:11434/v1", "api_key": "ollama", "model": "llama3.1" }
let client = ByokClient::new(ByokConfig::from_file("byok.json")?)?;

// Cloud, key supplied by the caller:
let client = ByokClient::new(ByokConfig::openai_compatible(
    "https://api.openai.com/v1",
    &std::env::var("MY_API_KEY")?,
    "gpt-4o-mini",
))?;
```

## Usage

```rust
let reply = client.chat(&[
    ChatMessage::system("You are a game-dev helper."),
    ChatMessage::user("Add a coin to the scene."),
]).await?;

// Optional sampling overrides:
let reply = client.chat_with_options(&messages, Some(0.7), Some(512)).await?;

// Best-effort model list (empty vec if the server has no /models):
let models = client.list_models().await?;
```

## Errors are honest

A refused connection, a 401, a 500, or a malformed response is
returned as `ByokError` — never a fake success:

- `ByokError::Transport` — e.g. connection refused, DNS failure, timeout (120 s)
- `ByokError::Status { status, body, .. }` — e.g. HTTP 401 with the server's message
- `ByokError::Parse` — response was not valid chat-completions JSON
- `ByokError::EmptyResponse` — 200 OK but no usable content
- `ByokError::InvalidUrl` — bad base URL, rejected before any network

## Wire shape

`POST {base_url}/chat/completions`, `Authorization: Bearer <key>`
only when a key is configured:

```json
{
  "model": "llama3.1",
  "messages": [{ "role": "user", "content": "hello" }],
  "stream": false
}
```

`temperature` / `max_tokens` are omitted when unset; `stream` is
always sent as `false`.

## Tests

`cargo test -p byok` — request-body serialization (exact JSON
shape), response parsing (success + error object), config from env
and file (including the redacted-`Debug` check), and mock-server
tests using a tiny local TCP/HTTP stub written in the test itself
(no external network, no real key): successful chat, 401 handling,
connection-refused handling, `list_models`, and the 404-`/models`
best-effort case.
