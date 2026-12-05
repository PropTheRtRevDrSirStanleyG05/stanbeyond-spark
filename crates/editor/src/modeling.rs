//! 3D Modeling tab execution (feature `gpui` only).
//!
//! The live half of the third tab: dataset 1 library search +
//! dataset 2 RAG code-gen, wired to the REAL `glb-tab` crate.
//! Tab *state* lives in [`crate::tabs::ModelingTabState`] (plain
//! data, no `glb-tab` dependency); this module fills it in:
//!
//! * **Search (approach 1)** — [`run_search`] scores the embedded
//!   3,918-asset index by keyword match (substring + token, never
//!   a vector score) and stores the hits in the tab state.
//! * **RAG retrieve (approach 2)** — [`run_retrieve`] pulls the
//!   2-3 most similar few-shot examples for the tab's RAG prompt
//!   from the embedded 600-example set, same keyword scoring.
//! * **Code-gen** — [`generation_messages`] builds the OpenAI-
//!   compatible few-shot prompt from the retrieved examples and
//!   [`generate_code`] asks the user's BYOK endpoint for Three.js
//!   code (mock LLM in tests; never a bundled model).
//! * **Export + validate** — [`export_generated`] runs the
//!   headless Node + three export and validates the GLB bytes;
//!   [`import_exported`] puts the validated GLB into the scene as
//!   a Model3d object.
//!
//! **Isolation.** The tab's RAG index (retrieved examples) and
//! generated code live ONLY in the tab state and in the generation
//! messages built here. They are never copied into the main chat
//! assistant: [`modeling_system_prompt`] (the tab's own system
//! prompt) is built from the index + the Basic reference only, and
//! the main chat's prompt is built separately in `chat.rs`. The
//! test `modeling_state_isolated_from_main_chat` proves it.
//!
//! **Honesty notes.** Search URLs are signed and expire: a library
//! hit stores `glb_url` as captured and `glb_resolve_url` for
//! re-resolution; [`import_library_asset`] runs the import guard
//! first ([`glb_tab::GlbAsset::check_importable`] — poisoned rows
//! are refused, never fetched) and stores the resolve URL only,
//! refusing a row with no resolve URL instead of storing its
//! expired captured URL — it does not claim the file was
//! downloaded. Export needs Node + `three` installed
//! (`npm install three` in `crates/glb-tab`); when they are
//! missing the export fails with that reason in `state.error`,
//! and the validation field records it instead of pretending.

use crate::tabs::{GlbSearchHit, GlbValidation, ModelingTabState, RagExampleSummary};
use crate::EditorState;
use byok::{ByokClient, ByokConfig, ChatMessage as ByokMessage};
use engine_core::GameObject;
use std::path::{Path, PathBuf};

/// The Modeling tab's live backend: the embedded asset index +
/// the embedded RAG example set, loaded once at shell startup.
pub struct ModelingBackend {
    /// 3,918 assets (`ccore/ThreeJS-3D-GLB-Assets`, meshes).
    pub index: glb_tab::AssetIndex,
    /// 600 few-shot examples (GLB-Assets + Scenes conversations).
    pub rag: glb_tab::RagExampleSet,
    /// The 40 domains in the index, sorted.
    pub domains: Vec<String>,
}

impl ModelingBackend {
    /// Load the embedded index + RAG set (no network, no files).
    pub fn load() -> anyhow::Result<Self> {
        let index = glb_tab::embedded_index()?;
        let domains = glb_tab::domains(&index);
        let rag = glb_tab::embedded_rag_examples()?;
        Ok(Self {
            index,
            rag,
            domains,
        })
    }

    /// Assets in the embedded index (3,918).
    pub fn index_count(&self) -> usize {
        self.index.assets.len()
    }

    /// RAG examples in the embedded set (600).
    pub fn rag_count(&self) -> usize {
        self.rag.examples.len()
    }
}

/// Run a library search for the tab's current query (+ domain
/// filter) and store the hits in the tab state. Returns the hit
/// count. A blank query stores no hits and records the reason in
/// `state.error` instead of pretending to have searched.
pub fn run_search(backend: &ModelingBackend, state: &mut ModelingTabState, limit: usize) -> usize {
    state.error = None;
    state.selected_asset = None;
    if state.query.trim().is_empty() {
        state.results.clear();
        state.error = Some("Type a search query first.".to_string());
        return 0;
    }
    let domain = state.domain_filter.as_deref();
    let hits = glb_tab::search(&backend.index, &state.query, domain, limit);
    state.results = hits
        .iter()
        .map(|h| GlbSearchHit {
            id: h.asset.id.clone(),
            title: h.asset.title.clone(),
            domain: h.asset.domain.clone(),
            score: h.score,
            glb_url: h.asset.glb_url.clone(),
        })
        .collect();
    state.search_available = true;
    if state.results.is_empty() {
        state.error = Some(format!(
            "No assets matched \"{}\"{}",
            state.query,
            match &state.domain_filter {
                Some(d) => format!(" in domain \"{d}\""),
                None => String::new(),
            }
        ));
    }
    state.results.len()
}

/// Retrieve the `n` most similar RAG examples for the tab's
/// current RAG prompt and store their summaries in the tab state.
/// Returns the retrieved count.
pub fn run_retrieve(backend: &ModelingBackend, state: &mut ModelingTabState, n: usize) -> usize {
    state.error = None;
    if state.rag_prompt.trim().is_empty() {
        state.retrieved.clear();
        state.error = Some("Type a RAG prompt first (what should the model be?).".to_string());
        return 0;
    }
    let top = glb_tab::retrieve_examples(&backend.rag, &state.rag_prompt, n);
    state.retrieved = top
        .iter()
        .map(|(e, score)| RagExampleSummary {
            id: e.id.clone(),
            source: e.source.clone(),
            title: e.title.clone(),
            domain: e.domain.clone(),
            prompt: e.prompt.clone(),
            code_excerpt: e.code.chars().take(500).collect(),
            score: *score,
        })
        .collect();
    if state.retrieved.is_empty() {
        state.error = Some(format!("No RAG examples matched \"{}\"", state.rag_prompt));
    }
    state.retrieved.len()
}

/// Build the OpenAI-compatible few-shot prompt for code-gen: the
/// system contract + the retrieved examples + the tab's RAG prompt.
/// The retrieved examples are looked up fresh from the backend
/// (the tab state holds summaries only, never full code).
pub fn generation_messages(
    backend: &ModelingBackend,
    state: &ModelingTabState,
) -> Vec<glb_tab::ChatMessage> {
    let top = glb_tab::retrieve_examples(&backend.rag, &state.rag_prompt, 3);
    let examples: Vec<&glb_tab::RagExample> = top.iter().map(|(e, _)| *e).collect();
    glb_tab::build_few_shot_prompt(&state.rag_prompt, &examples)
}

/// The 3D Modeling tab's own isolated system prompt: the full
/// Basic reference + the GLB workflow over the real index. Built
/// ONLY for this tab — the main chat assistant never sees it, and
/// it never contains retrieved examples or generated code.
pub fn modeling_system_prompt(backend: &ModelingBackend) -> String {
    glb_tab::glb_tab_context_with_basic(&backend.index, scripting::basic_reference())
}

/// Extract raw Three.js code from an LLM reply: a fenced
/// ```js / ```javascript / ``` block is unwrapped, anything else
/// is taken as-is (trimmed). The generation system prompt asks
/// for bare code, so the fence path is the defensive one.
pub fn extract_three_code(reply: &str) -> String {
    let trimmed = reply.trim();
    for fence in ["```javascript", "```js", "```"] {
        if let Some(rest) = trimmed.strip_prefix(fence) {
            let body = rest.strip_prefix('\n').unwrap_or(rest);
            if let Some(end) = body.find("\n```") {
                return body[..end].trim().to_string();
            }
            if let Some(stripped) = body.strip_suffix("```") {
                return stripped.trim().to_string();
            }
        }
    }
    trimmed.to_string()
}

/// Ask the user's BYOK endpoint for Three.js code for the given
/// few-shot messages. Blocks on a fresh current-thread runtime
/// (the shell calls this from a button press, not from the chat
/// runtime). Returns the extracted code, or a readable error.
/// No bundled model, no second client: the same `byok` crate the
/// chat uses.
/// Build a tokio runtime: multi-thread on native, current-thread
/// on WebAssembly (`Runtime::new` needs `rt-multi-thread`, which
/// tokio refuses on wasm targets).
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

pub fn generate_code(
    config: &ByokConfig,
    messages: &[glb_tab::ChatMessage],
) -> Result<String, String> {
    let client = ByokClient::new(config.clone()).map_err(|e| e.to_string())?;
    let byok_messages: Vec<ByokMessage> = messages
        .iter()
        .map(|m| match m.role.as_str() {
            "system" => ByokMessage::system(&m.content),
            "assistant" => ByokMessage::assistant(&m.content),
            _ => ByokMessage::user(&m.content),
        })
        .collect();
    let runtime = new_runtime().map_err(|e| format!("could not start runtime: {e}"))?;
    let reply = runtime
        .block_on(client.chat(&byok_messages))
        .map_err(|e| e.to_string())?;
    let code = extract_three_code(&reply);
    if code.is_empty() {
        return Err("The LLM returned no code.".to_string());
    }
    Ok(code)
}

/// Export the tab's generated code to a GLB file headlessly
/// (Node + three) and validate the bytes. On success the exported
/// path + a `Valid` validation are stored in the tab state and the
/// path is returned. On failure the reason is stored in
/// `state.error` + `state.validation = Invalid(reason)` and the
/// error is returned — the tab never claims an export worked
/// unless the file was produced and passed validation.
pub fn export_generated(state: &mut ModelingTabState, out_path: &Path) -> Result<PathBuf, String> {
    let code = match &state.generated_code {
        Some(c) if !c.trim().is_empty() => c.clone(),
        _ => {
            let msg = "No generated code to export — generate code first.".to_string();
            state.error = Some(msg.clone());
            state.validation = Some(GlbValidation::Invalid(msg.clone()));
            return Err(msg);
        }
    };
    match glb_tab::run_headless_export(&code, out_path) {
        Ok(path) => {
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            match glb_tab::validate_glb_bytes(&bytes) {
                Ok(info) => {
                    state.validation = Some(GlbValidation::Valid {
                        version: info.version,
                        total_length: info.total_length as usize,
                    });
                    state.exported_path = Some(path.clone());
                    state.error = None;
                    Ok(path)
                }
                Err(e) => {
                    let msg = format!("exported GLB failed validation: {e}");
                    state.validation = Some(GlbValidation::Invalid(msg.clone()));
                    state.error = Some(msg.clone());
                    Err(msg)
                }
            }
        }
        Err(e) => {
            let msg = format!("headless export failed: {e}");
            state.validation = Some(GlbValidation::Invalid(msg.clone()));
            state.error = Some(msg.clone());
            Err(msg)
        }
    }
}

/// Import the tab's exported GLB into the editor scene as a
/// Model3d object. Returns the new object id. The object carries
/// the exported file path as its asset, so it renders and takes
/// part in physics (auto collider picked on placement).
pub fn import_exported(
    editor: &mut EditorState,
    state: &ModelingTabState,
    name: &str,
) -> anyhow::Result<String> {
    let path = state
        .exported_path
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("nothing exported yet — export a GLB first"))?;
    let mut n = editor.scene.objects.len() + 1;
    let id = loop {
        let candidate = format!("obj-model-{n}");
        if !editor.scene.objects.iter().any(|o| o.id == candidate) {
            break candidate;
        }
        n += 1;
    };
    let obj = GameObject::model_3d(&id, name, &path.to_string_lossy());
    editor.add_object(obj)?;
    let _ = editor.select_object(Some(&id));
    Ok(id)
}

/// Import a library-search hit into the scene as a Model3d object.
/// The import guard runs FIRST: [`glb_tab::GlbAsset::check_importable`]
/// refuses a poisoned row (`mesh_unavailable_via_api` — the
/// datasets server 500s on its /rows call, so its mesh cannot be
/// fetched at all) with a clear `MeshUnavailable` error, and the
/// import never fetches anything for it.
///
/// The hit's GLB is a signed URL that EXPIRES (the stored
/// `glb_url`s all expired 2026-11-28): the object stores the
/// stable re-resolution URL (`glb_resolve_url`) as its asset, and
/// the actual download re-resolves a fresh signed URL on demand
/// through [`glb_tab::resolve_glb_url`] — refresh is on-demand,
/// never bulk. When a row has NO resolve URL, the import is
/// refused with a clear "URL expired, re-resolve" error instead
/// of storing the dead stored URL as the object's asset. The
/// returned note says the asset is a re-resolution link —
/// download/re-resolve the file before the model can render.
/// Returns (object id, note).
pub fn import_library_asset(
    editor: &mut EditorState,
    backend: &ModelingBackend,
    hit_id: &str,
) -> anyhow::Result<(String, String)> {
    let asset = backend
        .index
        .assets
        .iter()
        .find(|a| a.id == hit_id)
        .ok_or_else(|| anyhow::anyhow!("no library asset with id '{hit_id}'"))?;
    // Import guard: refuse poisoned rows before preferring any
    // URL or fetching anything (see the module docs in glb-tab).
    asset
        .check_importable()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    // The stored glb_url is a signed URL captured at fetch time
    // and expired 2026-11-28 — it is never stored as the object's
    // asset. Only the stable re-resolution URL is importable: the
    // download re-resolves a fresh signed URL on demand. A row
    // with no resolve URL cannot be imported honestly.
    let asset_ref = match &asset.glb_resolve_url {
        Some(url) => url.clone(),
        None => {
            return Err(anyhow::anyhow!(
                "asset '{}' ({}) has no re-resolution URL — its stored GLB URL expired \
                 2026-11-28; re-resolve a fresh URL via the datasets-server /rows call \
                 (or re-run scripts/fetch_datasets.py) before importing",
                asset.id,
                asset.title
            ));
        }
    };
    let mut n = editor.scene.objects.len() + 1;
    let id = loop {
        let candidate = format!("obj-model-{n}");
        if !editor.scene.objects.iter().any(|o| o.id == candidate) {
            break candidate;
        }
        n += 1;
    };
    let obj = GameObject::model_3d(&id, &asset.title, &asset_ref);
    editor.add_object(obj)?;
    let _ = editor.select_object(Some(&id));
    Ok((
        id,
        format!(
            "Added \"{}\" (asset URL is a re-resolution link — download the GLB before it renders).",
            asset.title
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EditorState;
    use byok::ByokConfig;
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn backend() -> ModelingBackend {
        ModelingBackend::load().expect("embedded index + RAG must load")
    }

    fn state() -> ModelingTabState {
        ModelingTabState {
            search_available: true,
            ..ModelingTabState::default()
        }
    }

    /// Minimal valid Three.js module (a green cube) for the mock
    /// LLM to "generate" — the same contract the headless exporter
    /// requires: an ES module exporting `createScene(THREE)`.
    const TEST_CUBE_CODE: &str = r#"export function createScene(THREE) {
  const scene = new THREE.Scene();
  const geo = new THREE.BoxGeometry(1, 1, 1);
  const mat = new THREE.MeshStandardMaterial({ color: 0x00ff00 });
  scene.add(new THREE.Mesh(geo, mat));
  return scene;
}
"#;

    /// A mock BYOK endpoint: serves one canned OpenAI-compatible
    /// chat-completions response, then stops. The mock is the LLM
    /// only — search, RAG, prompt building, export and validation
    /// are all real.
    struct MockByok {
        port: u16,
        handle: Option<thread::JoinHandle<()>>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl MockByok {
        fn new(response_content: &str) -> Self {
            let body = serde_json::to_string(&json!({
                "choices": [{ "message": { "role": "assistant", "content": response_content } }]
            }))
            .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let requests_clone = Arc::clone(&requests);
            let handle = thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut raw: Vec<u8> = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                                    // Read Content-Length bytes if present.
                                    let text = String::from_utf8_lossy(&raw).to_string();
                                    let len = text
                                        .lines()
                                        .find_map(|l| {
                                            l.to_ascii_lowercase()
                                                .strip_prefix("content-length:")
                                                .and_then(|v| v.trim().parse::<usize>().ok())
                                        })
                                        .unwrap_or(0);
                                    if raw.len() >= text.find("\r\n\r\n").unwrap_or(0) + 4 + len {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    requests_clone
                        .lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&raw).to_string());
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            });
            Self {
                port,
                handle: Some(handle),
                requests,
            }
        }

        fn config(&self) -> ByokConfig {
            ByokConfig {
                base_url: format!("http://127.0.0.1:{}", self.port),
                api_key: None,
                model: "mock-model".to_string(),
            }
        }

        fn finish(mut self) {
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    #[test]
    fn backend_loads_real_index_and_rag() {
        let b = backend();
        assert_eq!(b.index_count(), 3918);
        assert_eq!(b.domains.len(), 40);
        assert_eq!(b.rag_count(), 600);
    }

    #[test]
    fn search_real_index_returns_goblin_first() {
        let b = backend();
        let mut st = state();
        st.query = "goblin".to_string();
        let n = run_search(&b, &mut st, 10);
        assert!(n > 0, "search 'goblin' must return hits");
        assert_eq!(st.results[0].title, "Goblin");
        assert!(st.results.iter().all(|h| h.score > 0));
        assert!(st.search_available);
        assert!(st.error.is_none());
        // Selecting a hit resolves it.
        st.selected_asset = Some(st.results[0].id.clone());
        assert_eq!(st.selected_hit().unwrap().title, "Goblin");
    }

    #[test]
    fn search_blank_query_and_no_match_are_honest() {
        let b = backend();
        let mut st = state();
        st.query = "   ".to_string();
        assert_eq!(run_search(&b, &mut st, 10), 0);
        assert!(st.results.is_empty());
        assert!(st.error.as_deref().unwrap().contains("search query"));

        st.query = "zzzqqqxwv".to_string();
        assert_eq!(run_search(&b, &mut st, 10), 0);
        assert!(st.error.as_deref().unwrap().contains("No assets matched"));
    }

    #[test]
    fn retrieve_real_rag_returns_three_examples() {
        let b = backend();
        let mut st = state();
        st.rag_prompt = "goblin enemy character".to_string();
        let n = run_retrieve(&b, &mut st, 3);
        assert_eq!(n, 3);
        assert_eq!(st.retrieved.len(), 3);
        for e in &st.retrieved {
            assert!(e.score > 0);
            assert!(!e.prompt.is_empty());
            assert!(!e.code_excerpt.is_empty());
        }
    }

    #[test]
    fn generation_prompt_is_openai_compatible() {
        let b = backend();
        let mut st = state();
        st.rag_prompt = "a small oak tree".to_string();
        run_retrieve(&b, &mut st, 2);
        let msgs = generation_messages(&b, &st);
        assert_eq!(msgs[0].role, "system");
        assert!(msgs[0].content.contains("createScene(THREE)"));
        assert_eq!(msgs.last().unwrap().role, "user");
        assert!(msgs.last().unwrap().content.contains("oak tree"));
        // 1 system + 3 retrieved example pairs + 1 user prompt:
        // generation always retrieves 3, whatever the tab retrieved.
        assert_eq!(msgs.len(), 1 + 2 * 3 + 1);
    }

    #[test]
    fn extract_three_code_unwraps_fences() {
        assert_eq!(
            extract_three_code("```js\nconst x = 1;\n```"),
            "const x = 1;"
        );
        assert_eq!(
            extract_three_code("```javascript\nconst y = 2;\n```"),
            "const y = 2;"
        );
        assert_eq!(
            extract_three_code("export function createScene(THREE) {}"),
            "export function createScene(THREE) {}"
        );
    }

    #[test]
    fn rag_codegen_end_to_end_mock_llm_then_headless_export() {
        // Full approach-2 path with the mock as the LLM only:
        // retrieve -> few-shot prompt -> mock BYOK generates code
        // -> headless Node + three export -> validate -> import.
        // Needs Node + `three` (`npm install three` in
        // crates/glb-tab — installed 2026-11-27); the failure
        // message names that step if it is ever missing.
        let b = backend();
        let mut st = state();
        st.rag_prompt = "a green cube".to_string();
        assert_eq!(run_retrieve(&b, &mut st, 2), 2);
        let msgs = generation_messages(&b, &st);
        let mock = MockByok::new(TEST_CUBE_CODE);
        let code = generate_code(&mock.config(), &msgs).expect("mock LLM must return code");
        mock.finish();
        assert!(
            code.contains("createScene(THREE)"),
            "generated code must export createScene: {code}"
        );
        st.generated_code = Some(code);

        let out = std::env::temp_dir().join(format!(
            "stanbeyond-modeling-test-{}.glb",
            std::process::id()
        ));
        let exported = export_generated(&mut st, &out).unwrap_or_else(|e| {
            panic!("headless export failed — is Node + three installed? (npm install three in crates/glb-tab) {e}")
        });
        assert!(exported.is_file());
        let bytes = std::fs::read(&exported).unwrap();
        assert!(!bytes.is_empty(), "exported GLB must not be empty");
        assert!(
            matches!(st.validation, Some(GlbValidation::Valid { .. })),
            "exported GLB must validate: {:?}",
            st.validation
        );
        assert_eq!(st.exported_path.as_ref().unwrap(), &exported);

        // Import the validated GLB into the scene.
        let mut editor = EditorState::new_empty("ModelingImport");
        let id = import_exported(&mut editor, &st, "Generated Cube").unwrap();
        let obj = editor
            .scene
            .objects
            .iter()
            .find(|o| o.id == id)
            .expect("imported object must be in the scene");
        assert_eq!(obj.kind, engine_core::ObjectKind::Model3d);
        assert!(obj.asset.as_deref().unwrap().ends_with(".glb"));
        std::fs::remove_file(&exported).ok();
    }

    #[test]
    fn export_without_code_and_garbage_validation_are_honest() {
        let mut st = state();
        let out = std::env::temp_dir().join("stanbeyond-modeling-test-none.glb");
        assert!(export_generated(&mut st, &out).is_err());
        assert!(matches!(st.validation, Some(GlbValidation::Invalid(_))));
        // Garbage bytes never validate (proves the validate step
        // without Node).
        let bad = glb_tab::validate_glb_bytes(b"not a glb at all, just text");
        assert!(bad.is_err());
        let mut st2 = state();
        st2.validation = Some(GlbValidation::Invalid(format!("{bad:?}")));
        assert!(matches!(st2.validation, Some(GlbValidation::Invalid(_))));
    }

    #[test]
    fn import_library_asset_references_resolve_url() {
        let b = backend();
        let goblin = b
            .index
            .assets
            .iter()
            .find(|a| a.title == "Goblin")
            .expect("Goblin asset must exist in the index");
        let mut editor = EditorState::new_empty("LibImport");
        let (id, note) = import_library_asset(&mut editor, &b, &goblin.id).unwrap();
        let obj = editor.scene.objects.iter().find(|o| o.id == id).unwrap();
        assert_eq!(obj.kind, engine_core::ObjectKind::Model3d);
        assert!(
            note.contains("re-resolution"),
            "note must be honest: {note}"
        );
    }

    #[test]
    fn import_library_asset_refuses_poisoned_rows() {
        // The 3 server-poisoned rows (their meshes cannot be
        // fetched at all): the guard refuses them with a clear
        // MeshUnavailable error and adds NOTHING to the scene —
        // never a silent download failure, never a dead URL.
        let b = backend();
        let poisoned: Vec<&glb_tab::GlbAsset> = b
            .index
            .assets
            .iter()
            .filter(|a| a.mesh_unavailable_via_api)
            .collect();
        assert_eq!(poisoned.len(), 3, "the index flags exactly 3 poisoned rows");
        for asset in poisoned {
            assert!(asset.check_importable().is_err());
            let mut editor = EditorState::new_empty("PoisonedImport");
            let err = import_library_asset(&mut editor, &b, &asset.id)
                .expect_err("a poisoned row must never import");
            let msg = err.to_string();
            assert!(
                msg.contains("mesh unavailable via the API"),
                "guard error must name the cause: {msg}"
            );
            assert!(
                msg.contains(&asset.id),
                "guard error must name the asset: {msg}"
            );
            assert!(
                editor.scene.objects.is_empty(),
                "a refused import adds no object"
            );
        }
    }

    #[test]
    fn import_library_asset_refuses_row_without_resolve_url() {
        // A row with no glb_resolve_url has only its stored
        // glb_url — a signed URL captured at fetch time that
        // expired 2026-11-28. The import refuses it with a clear
        // "expired, re-resolve" error instead of storing the dead
        // link as the object's asset. (No shipped row lacks a
        // resolve URL, so the row is hand-built here.)
        let asset = glb_tab::GlbAsset {
            id: "asset-stale".to_string(),
            title: "Stale".to_string(),
            domain: "test".to_string(),
            split: "train".to_string(),
            row_idx: 0,
            size_bytes: Some(1234),
            glb_url: Some(
                "https://cdn-lfs.hf.co/stale-signed-url-that-expired-2026-11-28".to_string(),
            ),
            glb_resolve_url: None,
            mesh_unavailable_via_api: false,
            hf_dataset_url: String::new(),
        };
        let backend = ModelingBackend {
            index: glb_tab::AssetIndex {
                dataset: "test".to_string(),
                config: "meshes".to_string(),
                fetched_at: String::new(),
                count: 1,
                expected_count: 1,
                assets: vec![asset],
            },
            rag: glb_tab::RagExampleSet {
                sources: Vec::new(),
                count: 0,
                sampled: false,
                examples: Vec::new(),
            },
            domains: vec!["test".to_string()],
        };
        let mut editor = EditorState::new_empty("StaleImport");
        let err = import_library_asset(&mut editor, &backend, "asset-stale")
            .expect_err("a row with no resolve URL must never import its expired URL");
        let msg = err.to_string();
        assert!(msg.contains("expired"), "error must say the URL expired: {msg}");
        assert!(
            msg.contains("re-resolve"),
            "error must say how to get a fresh URL: {msg}"
        );
        assert!(
            editor.scene.objects.is_empty(),
            "a refused import adds no object"
        );
    }

    #[test]
    fn modeling_state_isolated_from_main_chat() {
        // Run the tab's search + RAG, then build the main chat
        // session: the retrieved examples / generated code must NOT
        // appear in the main assistant's system prompt or messages.
        let b = backend();
        let mut st = state();
        st.query = "goblin".to_string();
        run_search(&b, &mut st, 5);
        st.rag_prompt = "goblin enemy character".to_string();
        run_retrieve(&b, &mut st, 3);
        st.generated_code = Some(TEST_CUBE_CODE.to_string());
        assert!(!st.retrieved.is_empty());

        let session = crate::ChatSession::new_without_byok().expect("chat session must start");
        assert!(session.mcp_connected());
        for ex in &st.retrieved {
            assert!(
                !session.system_prompt().contains(&ex.id),
                "main chat prompt must not contain retrieved example id {}",
                ex.id
            );
            let excerpt_head: String = ex.code_excerpt.chars().take(20).collect();
            assert!(
                !session.system_prompt().contains(&excerpt_head),
                "main chat prompt must not contain retrieved example code"
            );
        }
        assert!(
            !session.system_prompt().contains("BoxGeometry"),
            "main chat prompt must not contain generated code"
        );
        assert!(session.messages().is_empty());
        // The tab's OWN prompt is a different, isolated prompt.
        let tab_prompt = modeling_system_prompt(&b);
        assert!(tab_prompt.contains("3D MODELING TAB CONTEXT"));
        assert!(tab_prompt.contains("STANBEYOND BASIC REFERENCE"));
    }
}
