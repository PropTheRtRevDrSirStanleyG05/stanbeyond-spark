//! The model interpreter: the ONLY place a BYOK model is consulted.
//!
//! The trait is synchronous and object-safe, so the deterministic
//! runner stays synchronous and the gating tests can use a counting
//! mock with zero network. The real implementation ([`ByokInterpreter`])
//! wraps the existing `byok` crate client and runs its async `chat`
//! on a private tokio runtime — call it from a non-async thread (or
//! `spawn_blocking`); calling `interpret` from inside a tokio runtime
//! will panic on the nested `block_on`, by tokio's design.
//!
//! Construction itself is gated: [`interpreter_for`] returns `None`
//! when the feature is off, so the shell never even builds a
//! [`byok::ByokClient`] unless the user opted in.

use crate::config::AiAssist;

/// The one call the model ever gets: turn a prompt built from
/// deterministic findings into plain-language notes.
pub trait ModelInterpreter {
    fn interpret(&self, prompt: &str) -> Result<String, String>;
}

/// [`ModelInterpreter`] over the existing BYOK client. No key is
/// stored here; the [`byok::ByokConfig`] carries whatever the user
/// configured (env var / local config file), exactly as the `byok`
/// crate documents.
pub struct ByokInterpreter {
    client: byok::ByokClient,
    runtime: tokio::runtime::Runtime,
}

/// Build a tokio runtime: multi-thread on native, current-thread
/// on WebAssembly (`Runtime::new` needs `rt-multi-thread`, which tokio
/// refuses on wasm targets).
#[cfg(not(target_family = "wasm"))]
fn new_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Runtime::new()
}
#[cfg(target_family = "wasm")]
fn new_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

impl ByokInterpreter {
    /// Build from a BYOK config. Fails only if the base URL is
    /// invalid — no network traffic happens here.
    pub fn new(config: byok::ByokConfig) -> Result<Self, byok::ByokError> {
        let client = byok::ByokClient::new(config)?;
        let runtime = new_runtime()
            .map_err(|e| byok::ByokError::InvalidUrl("tokio runtime".to_string(), e.to_string()))?;
        Ok(Self { client, runtime })
    }

    pub fn config(&self) -> &byok::ByokConfig {
        self.client.config()
    }
}

impl ModelInterpreter for ByokInterpreter {
    fn interpret(&self, prompt: &str) -> Result<String, String> {
        self.runtime
            .block_on(self.client.chat(&[byok::ChatMessage::system(
                "You are a game-design assistant. Summarise playtest findings in plain language. Do not invent findings that are not in the prompt.",
            ), byok::ChatMessage::user(prompt)]))
            .map_err(|e| e.to_string())
    }
}

/// Gated construction: `None` when the playtester is off — the
/// caller must not construct a BYOK client at all in that case.
/// `Some(Ok(..))` only when `assist.playtest_on()`, `Some(Err(..))`
/// when the config itself is invalid (bad base URL).
pub fn interpreter_for(
    assist: &AiAssist,
    config: &byok::ByokConfig,
) -> Option<Result<ByokInterpreter, byok::ByokError>> {
    if !assist.playtest_on() {
        return None;
    }
    Some(ByokInterpreter::new(config.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreter_for_returns_none_when_disabled() {
        let off = AiAssist::default();
        assert!(interpreter_for(&off, &byok::ByokConfig::ollama()).is_none());

        // Master off overrides the sub-flag: still None.
        let master_off = AiAssist {
            ai_enabled: false,
            playtest_enabled: true,
            ..AiAssist::default()
        };
        assert!(interpreter_for(&master_off, &byok::ByokConfig::ollama()).is_none());
    }

    #[test]
    fn interpreter_for_constructs_only_when_enabled_and_valid() {
        let on = AiAssist {
            ai_enabled: true,
            playtest_enabled: true,
            ..AiAssist::default()
        };
        let built = interpreter_for(&on, &byok::ByokConfig::ollama());
        assert!(built.is_some(), "enabled + valid URL must build a client");
        assert!(built.unwrap().is_ok());

        // Enabled but with a bad URL: construction fails honestly,
        // before any network call.
        let bad = byok::ByokConfig {
            base_url: "ftp://example.com".to_string(),
            api_key: None,
            model: "x".to_string(),
        };
        assert!(interpreter_for(&on, &bad).unwrap().is_err());
    }
}
