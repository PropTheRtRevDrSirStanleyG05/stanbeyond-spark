//! STANBEYOND Spark — glb-tab v0.1
//!
//! The isolated 3D-model tab. It has its OWN system prompt and its OWN
//! RAG index, and never touches the main assistant unless the user is
//! in this tab (see SPEC §3 and README.md).
//!
//! Two approaches only (SPEC §3):
//! 1. Asset-library search over `ccore/ThreeJS-3D-GLB-Assets`
//!    (3,918 GLBs, 40 domains) via a LOCAL index built by
//!    `scripts/fetch_datasets.py` from the Hugging Face datasets-server API.
//! 2. RAG code-gen via BYOK LLM: retrieve 2–3 similar Three.js examples
//!    from the GLB-Assets conversations + `ccore/ThreeJS-3D-Scenes`
//!    (4,146 scenes) + `ccore/ThreeJS-3D-Scenes-v2` (3,445 scenes,
//!    50 domains, MIT — see `data/rag_examples_scenes_v2.json` and
//!    `scripts/fetch_scenes_v2_sample.py`), feed them as few-shot to
//!    the BYOK LLM, run the returned Three.js code headless, export a
//!    GLB, validate it.
//!
//! NOT approach (3): no bundled fine-tuned model is shipped here.
//! Do not bundle Qwen3.5-4B-GLB-3D-Coder.
//!
//! Search ranking is honest keyword ranking (substring + token match
//! over title/domain/prompt). There are NO vector scores anywhere in
//! this crate; `score` is a plain integer match-quality count, and the
//! docs say so wherever it appears.
//!
//! # Poisoned rows and the import guard (Phase 2b)
//!
//! 3 of the 3,918 Dataset-1 rows are server-poisoned: the
//! datasets-server /rows endpoint 500s on them, so their meshes
//! cannot be fetched through the API at all. They are flagged in
//! the index JSON as `mesh_unavailable_via_api: true` (with
//! `glb_url: null`) and carried on [`GlbAsset`] as the field of
//! the same name. [`search`] filters them out; use
//! [`search_including_unavailable`] only to display them as
//! explicitly unavailable.
//!
//! Editor wiring spec (coordinator-owned — the editor crate is
//! NOT this crate): `crates/editor/src/modeling.rs`,
//! `import_library_asset`, must call `asset.check_importable()`
//! BEFORE preferring `glb_resolve_url` or fetching anything, and
//! surface the returned `GlbError::MeshUnavailable` to the user
//! as-is. That is the whole fix on the editor side: one call,
//! one error shown. Do NOT route a poisoned row through
//! `resolve_glb_url` — it refuses it too, but only after the
//! import guard should already have stopped it.

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Isolated system prompt
// ---------------------------------------------------------------------------

/// System prompt used ONLY by the GLB tab. It is deliberately separate
/// from the main assistant's prompt: the tab never shares context with
/// the main assistant.
pub const GLB_TAB_SYSTEM_PROMPT: &str = "You are the STANBEYOND Spark 3D-model assistant. \
You write Three.js (r160+) JavaScript that builds a single THREE.Scene and \
exports it as a GLB file. Rules: output ONLY a JavaScript ES module that \
exports a function `createScene(THREE)` returning a THREE.Scene; use only \
three core classes (no external loaders, no network fetches, no textures \
from URLs); keep the model self-contained with procedural geometry and \
vertex colours or MeshStandardMaterial colours; centre the model near the \
origin at a size of roughly 1-2 units; do not emit markdown fences, \
explanations, or any text outside the module code.";

// ---------------------------------------------------------------------------
// Asset index (approach 1)
// ---------------------------------------------------------------------------

/// One asset from `ccore/ThreeJS-3D-GLB-Assets` (config `meshes`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlbAsset {
    pub id: String,
    pub title: String,
    pub domain: String,
    /// "train" or "validation".
    #[serde(default)]
    pub split: String,
    #[serde(default)]
    pub row_idx: i64,
    /// GLB size in bytes, as reported by the dataset (may be absent).
    #[serde(default)]
    pub size_bytes: Option<u64>,
    /// Signed cached-assets download URL captured at fetch time.
    /// THESE EXPIRE (see README + fetch script). Re-run
    /// `scripts/fetch_datasets.py` (or one /rows call for the row)
    /// to re-resolve a fresh URL; do not treat a stored URL as permanent.
    /// May be absent for rows built from parquet (see `glb_resolve_url`).
    #[serde(default)]
    pub glb_url: Option<String>,
    /// Stable re-resolution URL: the datasets-server /rows call for this
    /// exact (split, row_idx). It works for every normal row and
    /// returns a fresh signed `glb_url` — but NOT for a poisoned
    /// row (`mesh_unavailable_via_api`): the server 500s on those
    /// rows, so `resolve_glb_url` refuses them before fetching.
    #[serde(default)]
    pub glb_resolve_url: Option<String>,
    /// True when this dataset row is one of the server-poisoned
    /// rows: the datasets-server /rows endpoint 500s on it, so its
    /// mesh cannot be fetched through the API at all (its
    /// `glb_url` is null and its `glb_resolve_url` cannot be
    /// resolved). Set by the fetch script from the server's own
    /// error; only 3 of the 3,918 Dataset-1 rows are flagged.
    /// Search filters these rows out and `check_importable`
    /// refuses them — they must never surface as importable hits.
    #[serde(default)]
    pub mesh_unavailable_via_api: bool,
    #[serde(default)]
    pub hf_dataset_url: String,
}

impl GlbAsset {
    /// True when this asset's mesh can actually be fetched: it is
    /// NOT one of the server-poisoned rows.
    pub fn is_available(&self) -> bool {
        !self.mesh_unavailable_via_api
    }

    /// Why this asset cannot be imported, if it cannot — `None`
    /// for available assets. Poisoned rows are unimportable: the
    /// datasets server 500s on their /rows call, so neither the
    /// stored `glb_url` (null) nor the `glb_resolve_url` can yield
    /// a mesh.
    pub fn unavailable_reason(&self) -> Option<String> {
        if self.mesh_unavailable_via_api {
            Some(format!(
                "asset '{}' ({}) is one of the dataset rows whose mesh \
                 is unavailable via the API (the datasets server 500s on \
                 its /rows call); it cannot be downloaded or imported",
                self.id, self.title
            ))
        } else {
            None
        }
    }

    /// Fail cleanly on a poisoned row before any fetch or import
    /// is attempted. The editor's `import_library_asset` must call
    /// this first (see the import guard spec in the module docs):
    /// a poisoned row must surface as this error, never as a
    /// silent download failure or a hit with `glb_url: None`.
    pub fn check_importable(&self) -> Result<(), GlbError> {
        if let Some(reason) = self.unavailable_reason() {
            return Err(GlbError::MeshUnavailable {
                id: self.id.clone(),
                title: self.title.clone(),
                reason,
            });
        }
        Ok(())
    }

    /// Stable, non-expiring reference to the dataset the asset came from.
    pub fn dataset_page(&self) -> &str {
        if self.hf_dataset_url.is_empty() {
            "https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets"
        } else {
            &self.hf_dataset_url
        }
    }
}

/// The local index file `data/glb_assets_index.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetIndex {
    pub dataset: String,
    pub config: String,
    #[serde(default)]
    pub fetched_at: String,
    pub count: usize,
    #[serde(default)]
    pub expected_count: usize,
    #[serde(default)]
    pub assets: Vec<GlbAsset>,
}

/// The index as shipped in the repo, embedded at compile time so the
/// tab works without any network or file lookup at runtime.
pub fn embedded_index_json() -> &'static str {
    include_str!("../data/glb_assets_index.json")
}

pub fn embedded_index() -> anyhow::Result<AssetIndex> {
    Ok(serde_json::from_str(embedded_index_json())?)
}

pub fn load_index_from_json(json: &str) -> anyhow::Result<AssetIndex> {
    Ok(serde_json::from_str(json)?)
}

pub fn load_index_from_path(path: &std::path::Path) -> anyhow::Result<AssetIndex> {
    load_index_from_json(&std::fs::read_to_string(path)?)
}

/// All distinct domains in the index, sorted.
pub fn domains(index: &AssetIndex) -> Vec<String> {
    let mut d: Vec<String> = index.assets.iter().map(|a| a.domain.clone()).collect();
    d.sort();
    d.dedup();
    d
}

// ---------------------------------------------------------------------------
// Search (approach 1)
// ---------------------------------------------------------------------------

/// One search hit. `score` is a plain integer keyword-match count —
/// NOT a vector / embedding similarity. Higher = better title/domain match.
#[derive(Debug, Clone)]
pub struct SearchHit<'a> {
    pub asset: &'a GlbAsset,
    pub score: i64,
    /// Which query tokens matched, in query order.
    pub matched_tokens: Vec<String>,
}

fn tokenize(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_string())
        .collect()
}

/// Ranked keyword search over title + domain.
///
/// Scoring (integer, fully explainable, no fake vector scores):
/// - whole query == title (case-insensitive): +100
/// - whole query is a substring of the title: +50
/// - each query token appearing in the title: +20
/// - each query token appearing in the domain: +10
/// - title starts with the whole query: +25
/// Hits with score 0 are dropped. Ties break by title, then id, so
/// results are deterministic. `domain` filters to one exact domain
/// (case-insensitive) before scoring.
/// Search the index by title/domain keywords (plain substring
/// scoring; no vectors). Poisoned rows
/// (`mesh_unavailable_via_api`) are filtered out: their meshes
/// cannot be fetched at all, so they must never surface as hits.
/// Use `search_including_unavailable` only when the caller needs
/// to show them explicitly as unavailable.
pub fn search<'a>(
    index: &'a AssetIndex,
    query: &str,
    domain: Option<&str>,
    limit: usize,
) -> Vec<SearchHit<'a>> {
    search_impl(index, query, domain, limit, true)
}

/// Like [`search`] but includes poisoned rows in the results.
/// Callers must check `hit.asset.is_available()` / call
/// `check_importable()` before offering an import — the hit's
/// `glb_url` is null and its resolve URL cannot be resolved.
pub fn search_including_unavailable<'a>(
    index: &'a AssetIndex,
    query: &str,
    domain: Option<&str>,
    limit: usize,
) -> Vec<SearchHit<'a>> {
    search_impl(index, query, domain, limit, false)
}

fn search_impl<'a>(
    index: &'a AssetIndex,
    query: &str,
    domain: Option<&str>,
    limit: usize,
    available_only: bool,
) -> Vec<SearchHit<'a>> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let tokens = tokenize(&q);
    let domain_filter = domain.map(|d| d.trim().to_lowercase());

    let mut hits: Vec<SearchHit<'a>> = index
        .assets
        .iter()
        .filter(|a| !available_only || a.is_available())
        .filter(|a| match &domain_filter {
            Some(d) => a.domain.to_lowercase() == *d,
            None => true,
        })
        .filter_map(|a| {
            let title = a.title.to_lowercase();
            let dom = a.domain.to_lowercase();
            let mut score: i64 = 0;
            if title == q {
                score += 100;
            }
            if title.contains(&q) {
                score += 50;
            }
            if title.starts_with(&q) {
                score += 25;
            }
            let mut matched = Vec::new();
            for t in &tokens {
                let title_match = title.contains(t.as_str());
                let domain_match = dom.contains(t.as_str());
                if title_match {
                    score += 20;
                }
                if domain_match {
                    score += 10;
                }
                if title_match || domain_match {
                    matched.push(t.clone());
                }
            }
            if score == 0 {
                return None;
            }
            Some(SearchHit {
                asset: a,
                score,
                matched_tokens: matched,
            })
        })
        .collect();

    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.asset.title.cmp(&b.asset.title))
            .then_with(|| a.asset.id.cmp(&b.asset.id))
    });
    hits.truncate(limit);
    hits
}

// ---------------------------------------------------------------------------
// RAG examples (approach 2)
// ---------------------------------------------------------------------------

/// One few-shot example: a real user prompt + real Three.js code from
/// the GLB-Assets conversations or the Scenes conversations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagExample {
    /// "glb-assets" or "scenes".
    pub source: String,
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub domain: String,
    pub prompt: String,
    /// Three.js code; may be truncated at 8,000 chars at fetch time.
    pub code: String,
    #[serde(default)]
    pub code_truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RagExampleSet {
    #[serde(default)]
    pub sources: Vec<String>,
    pub count: usize,
    #[serde(default)]
    pub sampled: bool,
    #[serde(default)]
    pub examples: Vec<RagExample>,
}

pub fn embedded_rag_json() -> &'static str {
    include_str!("../data/rag_examples.json")
}

pub fn embedded_rag_examples() -> anyhow::Result<RagExampleSet> {
    Ok(serde_json::from_str(embedded_rag_json())?)
}

pub fn load_rag_from_json(json: &str) -> anyhow::Result<RagExampleSet> {
    Ok(serde_json::from_str(json)?)
}

/// The Scenes-v2 sample (`data/rag_examples_scenes_v2.json`), embedded
/// at compile time: 300 stratified examples from
/// `ccore/ThreeJS-3D-Scenes-v2` (3,445 scenes, 50 domains, MIT),
/// source tag "scenes-v2". Same `RagExample` schema as the v1 set;
/// built by `scripts/fetch_scenes_v2_sample.py`.
pub fn embedded_rag_examples_v2_json() -> &'static str {
    include_str!("../data/rag_examples_scenes_v2.json")
}

pub fn embedded_rag_examples_v2() -> anyhow::Result<RagExampleSet> {
    Ok(serde_json::from_str(embedded_rag_examples_v2_json())?)
}

pub fn load_rag_v2_from_json(json: &str) -> anyhow::Result<RagExampleSet> {
    Ok(serde_json::from_str(json)?)
}

/// The full retrieval set: the v1 sample (`rag_examples.json`: 300
/// glb-assets + 300 v1 scenes) plus the Scenes-v2 sample (300
/// scenes-v2). Retrieval scores all three sources together; the
/// existing v1 sources are untouched by the addition.
pub fn combined_rag_examples() -> anyhow::Result<RagExampleSet> {
    let mut base = embedded_rag_examples()?;
    let v2 = embedded_rag_examples_v2()?;
    base.sources.extend(v2.sources);
    base.count += v2.count;
    base.examples.extend(v2.examples);
    Ok(base)
}

/// Retrieve the `n` most similar examples for a prompt, by the same
/// honest keyword scoring as [`search`]: tokens of the prompt matched
/// against each example's prompt + title + domain. No vector scores.
pub fn retrieve_examples<'a>(
    examples: &'a RagExampleSet,
    prompt: &str,
    n: usize,
) -> Vec<(&'a RagExample, i64)> {
    let tokens = tokenize(prompt);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(&RagExample, i64)> = examples
        .examples
        .iter()
        .map(|e| {
            let hay = format!("{} {} {}", e.prompt, e.title, e.domain).to_lowercase();
            let mut score: i64 = 0;
            for t in &tokens {
                if hay.contains(t.as_str()) {
                    score += 1;
                }
            }
            // Prefer examples whose prompt actually contains the query words
            // over ones that only match via title/domain.
            let prompt_lc = e.prompt.to_lowercase();
            for t in &tokens {
                if prompt_lc.contains(t.as_str()) {
                    score += 2;
                }
            }
            (e, score)
        })
        .filter(|(_, s)| *s > 0)
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    scored.truncate(n);
    scored
}

// ---------------------------------------------------------------------------
// Few-shot prompt construction for the BYOK LLM
// ---------------------------------------------------------------------------

/// One OpenAI-compatible chat message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// Build the OpenAI-compatible chat messages for a BYOK LLM call:
/// isolated system prompt, then one user/assistant pair per retrieved
/// example, then the user's prompt. The model is asked to return ONLY
/// the JS module (see [`GLB_TAB_SYSTEM_PROMPT`]).
pub fn build_few_shot_prompt(user_prompt: &str, examples: &[&RagExample]) -> Vec<ChatMessage> {
    let mut msgs = vec![ChatMessage::system(GLB_TAB_SYSTEM_PROMPT)];
    for e in examples {
        msgs.push(ChatMessage::user(format!(
            "Create a 3D model: {}",
            e.prompt.trim()
        )));
        msgs.push(ChatMessage::assistant(e.code.clone()));
    }
    msgs.push(ChatMessage::user(format!(
        "Create a 3D model: {}",
        user_prompt.trim()
    )));
    msgs
}

// ---------------------------------------------------------------------------
// GLB validation
// ---------------------------------------------------------------------------

/// Info extracted by [`validate_glb_bytes`].
#[derive(Debug, Clone)]
pub struct GlbInfo {
    pub version: u32,
    pub total_length: u32,
    pub json_length: u32,
    /// The parsed JSON chunk (the glTF asset description).
    pub json: serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
pub enum GlbError {
    #[error("file too short for a GLB header ({0} bytes, need 12)")]
    TooShort(usize),
    #[error("bad GLB magic: expected 'glTF', got {0:?}")]
    BadMagic([u8; 4]),
    #[error("unsupported GLB version {0} (expected 2)")]
    BadVersion(u32),
    #[error("declared length {0} does not match actual byte length {1}")]
    LengthMismatch(u32, usize),
    #[error("file too short for the JSON chunk header")]
    TruncatedJsonHeader,
    #[error("bad JSON chunk type 0x{0:08X} (expected 0x4E4F534A 'JSON')")]
    BadJsonChunkType(u32),
    #[error("JSON chunk overruns the file (chunk length {0}, file length {1})")]
    JsonChunkOverrun(u32, usize),
    #[error("file too short for a GLB chunk header at byte {0}")]
    TruncatedChunkHeader(usize),
    #[error("GLB chunk length {0} is not 4-byte aligned")]
    UnalignedChunk(u32),
    #[error("GLB chunk overruns the file (chunk length {0}, file length {1})")]
    ChunkOverrun(u32, usize),
    #[error("GLB contains an unexpected additional JSON chunk")]
    UnexpectedJsonChunk,
    #[error("GLB contains more than one BIN chunk")]
    DuplicateBinChunk,
    #[error("JSON chunk is not valid JSON: {0}")]
    BadJson(String),
    #[error("JSON chunk has no glTF asset version")]
    NoAssetVersion,
    /// The asset's mesh cannot be fetched at all: it is one of the
    /// dataset rows the server refuses (`mesh_unavailable_via_api`).
    /// `reason` names the asset and says why, so an import attempt
    /// fails with a clear message instead of a silent download
    /// failure. See `GlbAsset::check_importable`.
    #[error("mesh unavailable via the API for asset '{id}' ({title}): {reason}")]
    MeshUnavailable {
        id: String,
        title: String,
        reason: String,
    },
}

/// Validate GLB bytes: `glTF` magic, version 2, declared length matches,
/// first chunk is JSON and parses, and it carries an asset version.
/// Returns the parsed JSON chunk on success.
pub fn validate_glb_bytes(bytes: &[u8]) -> Result<GlbInfo, GlbError> {
    if bytes.len() < 12 {
        return Err(GlbError::TooShort(bytes.len()));
    }
    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if &magic != b"glTF" {
        return Err(GlbError::BadMagic(magic));
    }
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != 2 {
        return Err(GlbError::BadVersion(version));
    }
    let total = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if total as usize != bytes.len() {
        return Err(GlbError::LengthMismatch(total, bytes.len()));
    }
    if bytes.len() < 20 {
        return Err(GlbError::TruncatedJsonHeader);
    }
    let json_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    let chunk_type = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    if chunk_type != 0x4E4F_534A {
        return Err(GlbError::BadJsonChunkType(chunk_type));
    }
    if json_len % 4 != 0 {
        return Err(GlbError::UnalignedChunk(json_len));
    }
    let json_end = 20usize
        .checked_add(json_len as usize)
        .ok_or(GlbError::JsonChunkOverrun(json_len, bytes.len()))?;
    if json_end > bytes.len() {
        return Err(GlbError::JsonChunkOverrun(json_len, bytes.len()));
    }
    let mut offset = json_end;
    let mut seen_bin_chunk = false;
    while offset < bytes.len() {
        if bytes.len() - offset < 8 {
            return Err(GlbError::TruncatedChunkHeader(offset));
        }
        let chunk_len = u32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]);
        let following_chunk_type = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]);
        if following_chunk_type == 0x4E4F_534A {
            return Err(GlbError::UnexpectedJsonChunk);
        }
        if following_chunk_type == 0x004E_4942 {
            if seen_bin_chunk {
                return Err(GlbError::DuplicateBinChunk);
            }
            seen_bin_chunk = true;
        }
        if chunk_len % 4 != 0 {
            return Err(GlbError::UnalignedChunk(chunk_len));
        }
        let data_start = offset + 8;
        let chunk_end = data_start
            .checked_add(chunk_len as usize)
            .ok_or(GlbError::ChunkOverrun(chunk_len, bytes.len()))?;
        if chunk_end > bytes.len() {
            return Err(GlbError::ChunkOverrun(chunk_len, bytes.len()));
        }
        offset = chunk_end;
    }
    let json_text =
        std::str::from_utf8(&bytes[20..json_end]).map_err(|e| GlbError::BadJson(e.to_string()))?;
    let json: serde_json::Value =
        serde_json::from_str(json_text).map_err(|e| GlbError::BadJson(e.to_string()))?;
    if json
        .get("asset")
        .and_then(|a| a.get("version"))
        .and_then(serde_json::Value::as_str)
        != Some("2.0")
    {
        return Err(GlbError::NoAssetVersion);
    }
    Ok(GlbInfo {
        version,
        total_length: total,
        json_length: json_len,
        json,
    })
}

// ---------------------------------------------------------------------------
// GLB resolution (Phase 2b, item 9) — on demand, never a bulk refresh
// ---------------------------------------------------------------------------
//
// The stored `glb_url`s in the index are signed Hugging Face URLs
// and EXPIRE (the 3,915 captured ones all expired 2026-11-28).
// Re-running the fetch script to rewrite all 3,918 rows would buy
// ~24 hours and then go stale again — so the index is NOT bulk
// refreshed. Instead each row carries a stable `glb_resolve_url`
// (a datasets-server /rows call for that exact split/row_idx),
// and the resolver below fetches a FRESH signed URL through it at
// the moment of use, downloads the GLB, and validates it with
// `validate_glb_bytes` before it is written anywhere. The stored
// `glb_url` is treated as a possibly-stale hint only and is never
// fetched directly by this crate.
//
// Datasets-server /rows response shape (one row):
//   {"rows": [{"row": {"mesh": {"src": "<signed url>",
//                              "size_bytes": 12345}, ...}}], ...}
// Poisoned rows 500 on the /rows call itself; `resolve_glb_url`
// refuses them up front via `check_importable` instead of
// attempting the fetch.

/// Per-request timeout for a resolve or download HTTP call.
pub const GLB_HTTP_TIMEOUT_SECS: u64 = 60;
/// Largest GLB download accepted (the largest row in the index is
/// far below this; the cap exists so a bad signed URL cannot fill
/// the disk).
pub const MAX_GLB_DOWNLOAD_BYTES: u64 = 64 * 1024 * 1024;
/// User-Agent for GLB resolution requests.
pub const GLB_USER_AGENT: &str = "STANBEYOND-Spark-glb-tab/0.1";

/// Resolve an asset to a fresh signed download URL: GET its
/// `glb_resolve_url` (a datasets-server /rows call) and read
/// `rows[0].row.mesh.src`. Poisoned rows are refused before any
/// fetch (`GlbError::MeshUnavailable`); rows without a resolve
/// URL fail with a clear error. On wasm32 there is no blocking
/// HTTP client, so this returns a clear error instead of fetching.
#[cfg(not(target_family = "wasm"))]
pub fn resolve_glb_url(asset: &GlbAsset) -> anyhow::Result<String> {
    asset
        .check_importable()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let resolve_url = asset.glb_resolve_url.as_deref().ok_or_else(|| {
        anyhow::anyhow!(
            "asset '{}' ({}) has no glb_resolve_url — cannot re-resolve a fresh download URL",
            asset.id,
            asset.title
        )
    })?;
    let body = http_get_bytes(resolve_url, 1_048_576, "resolve")?;
    let value: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| anyhow::anyhow!("resolve response for '{}' is not JSON: {e}", asset.id))?;
    let src = value
        .get("rows")
        .and_then(|r| r.as_array())
        .and_then(|rows| rows.first())
        .and_then(|r| r.get("row"))
        .and_then(|r| r.get("mesh"))
        .and_then(|m| m.get("src"))
        .and_then(|s| s.as_str())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "resolve response for '{}' has no rows[0].row.mesh.src (row may have been removed from the dataset)",
                asset.id
            )
        })?;
    if src.is_empty() {
        return Err(anyhow::anyhow!(
            "resolve response for '{}' has an empty rows[0].row.mesh.src",
            asset.id
        ));
    }
    Ok(src.to_string())
}

/// Download an asset's GLB bytes: resolve a fresh signed URL, GET
/// it, and validate the bytes with [`validate_glb_bytes`] before
/// returning. Nothing is written to disk; use [`download_glb`]
/// for the file form. The returned `GlbInfo` is the parsed header
/// of the validated module.
#[cfg(not(target_family = "wasm"))]
pub fn download_glb_bytes(asset: &GlbAsset) -> anyhow::Result<(Vec<u8>, GlbInfo)> {
    let url = resolve_glb_url(asset)?;
    let bytes = http_get_bytes(&url, MAX_GLB_DOWNLOAD_BYTES, "download")?;
    let info = validate_glb_bytes(&bytes)
        .map_err(|e| anyhow::anyhow!("downloaded GLB for '{}' failed validation: {e}", asset.id))?;
    Ok((bytes, info))
}

/// Download an asset's GLB to `dest` (parent dirs created):
/// resolve → download → validate → write. Returns the validated
/// `GlbInfo`. The file is written only after validation passes,
/// so a bad download never leaves a corrupt `.glb` behind.
#[cfg(not(target_family = "wasm"))]
pub fn download_glb(asset: &GlbAsset, dest: &std::path::Path) -> anyhow::Result<GlbInfo> {
    let (bytes, info) = download_glb_bytes(asset)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(dest, &bytes)?;
    Ok(info)
}

/// One HTTP GET with a timeout, a non-2xx check, and a byte cap.
/// `what` names the step in errors ("resolve" / "download").
#[cfg(not(target_family = "wasm"))]
fn http_get_bytes(url: &str, max_bytes: u64, what: &str) -> anyhow::Result<Vec<u8>> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(GLB_USER_AGENT)
        .timeout(std::time::Duration::from_secs(GLB_HTTP_TIMEOUT_SECS))
        .build()?;
    let resp = client
        .get(url)
        .send()
        .map_err(|e| anyhow::anyhow!("GLB {what} request failed for {url}: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(anyhow::anyhow!(
            "GLB {what} request for {url} returned HTTP {status}"
        ));
    }
    if let Some(len) = resp.content_length() {
        if len > max_bytes {
            return Err(anyhow::anyhow!(
                "GLB {what} response for {url} is {len} bytes, over the {max_bytes}-byte cap"
            ));
        }
    }
    let bytes = resp.bytes().map_err(|e| {
        anyhow::anyhow!("GLB {what} response body could not be read for {url}: {e}")
    })?;
    if bytes.len() as u64 > max_bytes {
        return Err(anyhow::anyhow!(
            "GLB {what} response for {url} is {} bytes, over the {max_bytes}-byte cap",
            bytes.len()
        ));
    }
    Ok(bytes.to_vec())
}

// wasm32 has no blocking HTTP client: the resolver refuses clearly
// instead of pretending to fetch.
#[cfg(target_family = "wasm")]
pub fn resolve_glb_url(_asset: &GlbAsset) -> anyhow::Result<String> {
    Err(anyhow::anyhow!(
        "GLB resolution needs a native target (no blocking HTTP client on wasm32)"
    ))
}

#[cfg(target_family = "wasm")]
pub fn download_glb_bytes(_asset: &GlbAsset) -> anyhow::Result<(Vec<u8>, GlbInfo)> {
    Err(anyhow::anyhow!(
        "GLB resolution needs a native target (no blocking HTTP client on wasm32)"
    ))
}

#[cfg(target_family = "wasm")]
pub fn download_glb(_asset: &GlbAsset, _dest: &std::path::Path) -> anyhow::Result<GlbInfo> {
    Err(anyhow::anyhow!(
        "GLB resolution needs a native target (no blocking HTTP client on wasm32)"
    ))
}

/// Build a minimal valid GLB in memory (one JSON chunk, no BIN chunk).
/// Used by tests and by the headless-export smoke test; NOT a model.
pub fn make_minimal_glb(json: &serde_json::Value) -> Vec<u8> {
    let json_bytes = serde_json::to_vec(json).unwrap();
    // JSON chunk is padded with spaces to a 4-byte boundary.
    let mut padded = json_bytes.clone();
    while padded.len() % 4 != 0 {
        padded.push(b' ');
    }
    let total = 12 + 8 + padded.len() as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&(padded.len() as u32).to_le_bytes());
    out.extend_from_slice(&0x4E4F_534Au32.to_le_bytes());
    out.extend_from_slice(&padded);
    out
}

// ---------------------------------------------------------------------------
// Headless export (documented Node + three step)
// ---------------------------------------------------------------------------

/// The Node runner contract: the LLM's Three.js code must be an ES module
/// exporting `createScene(THREE)` returning a THREE.Scene. The runner
/// (`scripts/export_glb.mjs`) imports it, runs GLTFExporter in binary
/// mode and writes the `.glb`. This function only *runs* that documented
/// step; it does not claim success unless node actually produced a file
/// that passes [`validate_glb_bytes`].
///
/// Exact command it runs (also in README.md):
/// `node <crate>/scripts/export_glb.mjs <code.mjs> <out.glb>`
/// with `three` resolvable from the working directory
/// (`npm install three` in the directory that runs the export).
struct HeadlessExportTempDir {
    path: std::path::PathBuf,
}

impl HeadlessExportTempDir {
    fn new() -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);

        loop {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir()
                .join(format!("stanbeyond-glb-export-{}-{id}", std::process::id()));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for HeadlessExportTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub fn run_headless_export(
    three_js_code: &str,
    out_path: &std::path::Path,
) -> anyhow::Result<std::path::PathBuf> {
    let temp_dir = HeadlessExportTempDir::new()?;
    let code_path = temp_dir.path.join("model_code.mjs");
    std::fs::write(&code_path, three_js_code)?;
    let runner = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("scripts")
        .join("export_glb.mjs");
    if !runner.exists() {
        anyhow::bail!("headless-export runner missing: {}", runner.display());
    }
    let output = std::process::Command::new("node")
        .arg(&runner)
        .arg(&code_path)
        .arg(out_path)
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "node headless export failed (status {}): stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let bytes = std::fs::read(out_path)?;
    validate_glb_bytes(&bytes)?;
    Ok(out_path.to_path_buf())
}

// ---------------------------------------------------------------------------
// Tab context (3D Modeling Tab context flooding)
// ---------------------------------------------------------------------------

/// Section marker for the STANBEYOND Basic reference inside the tab
/// context. Tests assert this marker is present.
pub const BASIC_REFERENCE_MARKER: &str = "STANBEYOND BASIC REFERENCE";

/// Path to the STANBEYOND Basic spec, relative to this crate's directory.
/// The scripting crate owns that file (`crates/scripting/STANBEYOND-BASIC.md`);
/// this crate only READS it, never writes it.
pub const BASIC_REFERENCE_REL_PATH: &str = "../scripting/STANBEYOND-BASIC.md";

/// Where the Basic reference text came from. Reported honestly so the
/// chat panel / MCP server (and tests) can tell a full reference from
/// the fallback summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BasicReferenceSource {
    /// Read from the scripting crate's spec file.
    ScriptingCrateFile(std::path::PathBuf),
    /// The spec file was not there yet; the built-in summary below.
    Fallback,
}

/// Short fallback summary of STANBEYOND Basic, used ONLY when the
/// scripting crate's `STANBEYOND-BASIC.md` does not exist yet. It is a
/// condensed restatement of the actually-implemented transpiler surface
/// (see `scripting/src/basic.rs` doc comment), NOT the full spec, and
/// the context says so wherever it appears. Never present this as the
/// full reference.
pub const BASIC_REFERENCE_FALLBACK: &str = "\
[NOTE: the full STANBEYOND Basic reference (crates/scripting/STANBEYOND-BASIC.md) \
was not found when this context was built, so the summary below is a FALLBACK \
condensed from the implemented transpiler surface in scripting/src/basic.rs. \
Replace it with the full reference as soon as the scripting crate ships it.]\n\
STANBEYOND Basic is a small BlitzBasic (Blitz3D-style) INSPIRED dialect — not a \
clone — that transpiles to Lua and runs on the mlua engine. Keywords are \
case-insensitive; identifiers and string literals keep their case.\n\
Statements: REM comment (or a line starting with `;`); PRINT \"text\" (items \
separated by `;`, BlitzBasic-style); LET x = 5 / x = 5; IF ... THEN ... ELSE ... \
ENDIF; FOR i = 1 TO 10 [STEP 2] ... NEXT; WHILE ... WEND; CREATE SPRITE \"name\"; \
CREATE MODEL \"name\", \"asset.glb\"; CREATE BOX \"name\"; MOVE hero, 10, 20 [, 5]; \
SET hero, \"visible\", true; END. Conditions translate Basic operators to Lua: \
`=` -> `==`, `<>` -> `~=`, AND/OR/NOT -> and/or/not. On any non-PRINT line, `;` \
outside a string starts a comment.";

fn default_basic_reference_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("STANBEYOND_BASIC_PATH") {
        if !p.is_empty() {
            return std::path::PathBuf::from(p);
        }
    }
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(BASIC_REFERENCE_REL_PATH)
}

/// Load the STANBEYOND Basic reference from one explicit path.
/// File present -> full text, source `ScriptingCrateFile`.
/// File absent -> [`BASIC_REFERENCE_FALLBACK`], source `Fallback`.
pub fn load_basic_reference_from(path: &std::path::Path) -> (BasicReferenceSource, String) {
    match std::fs::read_to_string(path) {
        Ok(text) => (
            BasicReferenceSource::ScriptingCrateFile(path.to_path_buf()),
            text,
        ),
        Err(_) => (
            BasicReferenceSource::Fallback,
            BASIC_REFERENCE_FALLBACK.to_string(),
        ),
    }
}

/// Load the STANBEYOND Basic reference from its canonical location
/// (the scripting crate's `STANBEYOND-BASIC.md`, or
/// `$STANBEYOND_BASIC_PATH` when set).
pub fn load_basic_reference() -> (BasicReferenceSource, String) {
    load_basic_reference_from(&default_basic_reference_path())
}

/// Build the 3D Modeling Tab context with an explicitly supplied Basic
/// reference text. Prefer this from the editor / MCP server once the
/// scripting crate exposes its public `basic_reference()` function:
/// pass that function's return value here and the context always
/// carries the authoritative reference.
pub fn glb_tab_context_with_basic(index: &AssetIndex, basic_reference: &str) -> String {
    let domain_list = domains(index);
    let mut out = String::new();
    out.push_str("STANBEYOND SPARK — 3D MODELING TAB CONTEXT\n");
    out.push_str("==================================================\n");
    out.push_str(
        "This context is loaded ONLY for the 3D Modeling Tab (chat panel + MCP server). \
        The tab has its own system prompt and its own RAG index and never touches the \
        main assistant unless the user is in this tab. Do not leak this context into \
        the main assistant, and do not answer general game questions from it: it is \
        about 3D models, the GLB workflow, and STANBEYOND Basic only.\n\n",
    );
    out.push_str(&format!("{BASIC_REFERENCE_MARKER}\n"));
    out.push_str("--------------------------\n");
    out.push_str(basic_reference.trim());
    out.push_str("\n\n");
    out.push_str("GLB WORKFLOW\n");
    out.push_str("------------\n");
    out.push_str(
        "Follow these steps in order whenever the user wants a 3D model in the scene. \
        Never skip validation, never claim a model exists before it is validated.\n\n",
    );
    out.push_str(&format!(
        "WORKFLOW STEP 1 — Dataset 1 library search: search the local asset-library index \
        (ccore/ThreeJS-3D-GLB-Assets, {} GLBs, {} domains) by title/domain keywords. \
        Ranking is plain keyword matching (substring + token match), never a vector score. \
        A hit returns the asset id, title, domain, and its GLB download URL. GLB URLs are \
        signed and expire: re-resolve a fresh URL before downloading. If the user names a \
        domain, filter to it. The 40 domains are: {}.\n\n",
        index.assets.len(),
        domain_list.len(),
        domain_list.join(", ")
    ));
    out.push_str(
        "WORKFLOW STEP 2 — Dataset 2 RAG code-gen: when no library asset fits, retrieve \
        2-3 similar Three.js examples (from the GLB-Assets conversations, \
        ccore/ThreeJS-3D-Scenes, 4,146 scenes, and ccore/ThreeJS-3D-Scenes-v2, \
        3,445 scenes across 50 domains including voxel scenes) by keyword similarity \
        to the user's prompt, \
        feed them as few-shot examples to the BYOK LLM (OpenAI-compatible chat messages), \
        and have the LLM write Three.js code. The code MUST be a JavaScript ES module \
        exporting `createScene(THREE)` returning a THREE.Scene, using only three core \
        classes, no external loaders, no network fetches, no URL textures.\n\n",
    );
    out.push_str(
        "WORKFLOW STEP 3 — Run headless: run the returned Three.js code headless with \
        Node + three (`node scripts/export_glb.mjs <code.mjs> <out.glb>`, three installed \
        via `npm install three`) and export a GLB. No browser, no GPU, no DOM needed.\n\n",
    );
    out.push_str(
        "WORKFLOW STEP 4 — Validate: validate the exported GLB bytes before anything else \
        (check the `glTF` magic, version 2, declared length == actual length, first chunk \
        is JSON and parses, asset version present). Reject garbage; never import an \
        unvalidated file.\n\n",
    );
    out.push_str(
        "WORKFLOW STEP 5 — Import: import the validated GLB into the scene with the \
        importers crate (GLB is canonical; it normalises to the internal glTF-like \
        format and becomes a Model3d GameObject with the asset path). Per the Basic \
        reference §11, a generated model enters the scene as: IMPORT GLB \
        \"models/dragon.glb\", \"Dragon Boss\" followed by CREATE MODEL \"Dragon Boss\", \
        \"models/dragon.glb\", 0, 0, 0. Then place it with the MCP tools below.\n\n",
    );
    out.push_str("MCP TOOLS — WHEN TO USE EACH\n");
    out.push_str("----------------------------\n");
    out.push_str(
        "- import_glb: use when you have a .glb FILE PATH and want it validated (glTF magic \
        header) and added to the scene as a Model3d object. This is the tool for the end of \
        the GLB workflow (after headless export + validation). It takes `path` (required) \
        and `name`. For .gltf/.obj files use import_model instead. The MCP tool validates \
        the header; the importers crate does the full mesh parse.\n\
        - create_object: use when creating a NEW scene object directly — kind model_3d \
        with an `asset` path (e.g. models/tree.glb), or sprite_2d / box_3d / light / camera \
        / text. Use it when the model is already an available asset path. Never use it to \
        change an existing object.\n\
        - set_property: use when changing ONE property of an EXISTING object — property \
        name, visible, asset, position, rotation, or scale (with `id`, `property`, `value`). \
        Never use it to create objects; create first with create_object, then adjust with \
        set_property.\n\n",
    );
    out.push_str(
        "RULES\n-----\n\
        - No bundled fine-tuned model: the tab never bundles Qwen3.5-4B-GLB-3D-Coder or any \
        other model. AI is BYOK only (local Ollama / LM Studio or cloud, user's own key).\n\
        - GLB is canonical: imports normalise to the internal glTF-like format.\n\
        - Never invent a vector/embedding score: search and retrieval rank by keyword match \
        only, and say so.\n\
        - Never claim a headless export or import worked unless the file was produced and \
        passed validation.\n",
    );
    out
}

/// Build the 3D Modeling Tab context for an index: Basic reference loaded
/// from the scripting crate's spec file when it exists, else the clearly
/// marked fallback summary. The chat panel + MCP server load this string
/// for the 3D Modeling Tab.
pub fn glb_tab_context(index: &AssetIndex) -> String {
    let (source, text) = load_basic_reference();
    let mut ctx = glb_tab_context_with_basic(index, &text);
    if source == BasicReferenceSource::Fallback {
        ctx.push_str(&format!(
            "\n[Basic reference provenance: FALLBACK summary in use — \
            {BASIC_REFERENCE_REL_PATH} was not found relative to the glb-tab crate. \
            Load the full reference from the scripting crate when it ships.]\n"
        ));
    }
    ctx
}

/// Build the tab context from the embedded (shipped) asset index.
pub fn glb_tab_context_embedded() -> anyhow::Result<String> {
    Ok(glb_tab_context(&embedded_index()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> AssetIndex {
        embedded_index().expect("embedded index must parse")
    }

    #[test]
    fn search_scores_title_and_domain_token_matches_independently() {
        let idx = AssetIndex {
            dataset: "test".into(),
            config: "meshes".into(),
            fetched_at: String::new(),
            count: 1,
            expected_count: 1,
            assets: vec![GlbAsset {
                id: "boss-dragon".into(),
                title: "bosses dragon".into(),
                domain: "bosses".into(),
                split: "train".into(),
                row_idx: 0,
                size_bytes: None,
                glb_url: None,
                glb_resolve_url: None,
                hf_dataset_url: String::new(),
                mesh_unavailable_via_api: false,
            }],
        };

        let hits = search(&idx, "bosses", None, 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].score, 105);
        assert_eq!(hits[0].matched_tokens, vec!["bosses"]);
    }

    #[test]
    fn index_row_count_is_3918() {
        let idx = index();
        assert_eq!(idx.dataset, "ccore/ThreeJS-3D-GLB-Assets");
        assert_eq!(idx.config, "meshes");
        assert_eq!(idx.count, idx.assets.len(), "count field must match rows");
        assert_eq!(
            idx.assets.len(),
            3918,
            "meshes train (3501) + validation (417)"
        );
        assert_eq!(idx.expected_count, 3918);
    }

    #[test]
    fn index_has_40_domains() {
        let idx = index();
        let d = domains(&idx);
        assert_eq!(d.len(), 40, "dataset advertises 40 domains, got {:?}", d);
    }

    #[test]
    fn search_goblin_returns_goblin_assets() {
        let idx = index();
        let hits = search(&idx, "goblin", None, 10);
        assert!(!hits.is_empty(), "search 'goblin' must return hits");
        assert!(
            hits.iter()
                .any(|h| h.asset.title.to_lowercase().contains("goblin")),
            "at least one hit must be a Goblin asset, got {:?}",
            hits.iter().map(|h| &h.asset.title).collect::<Vec<_>>()
        );
        assert!(
            hits.iter().all(|h| h.score > 0),
            "scores must be positive keyword scores, not fake vectors"
        );
        // Best hit should be the exact "Goblin" title.
        assert_eq!(hits[0].asset.title, "Goblin");
    }

    #[test]
    fn search_oak_tree_returns_oak_tree() {
        let idx = index();
        let hits = search(&idx, "oak tree", None, 10);
        assert!(!hits.is_empty());
        assert!(
            // Dataset casing is "Oak tree" (lowercase 't'), not "Oak Tree".
            hits.iter().any(|h| h.asset.title == "Oak tree"),
            "expected an 'Oak tree' asset, got {:?}",
            hits.iter().map(|h| &h.asset.title).collect::<Vec<_>>()
        );
    }

    #[test]
    fn search_domain_filter_works() {
        let idx = index();
        let hits = search(&idx, "dragon", Some("bosses"), 10);
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|h| h.asset.domain == "bosses"));
        assert!(hits.iter().any(|h| h.asset.title.contains("Dragon")));
        let none = search(&idx, "dragon", Some("no-such-domain"), 10);
        assert!(none.is_empty());
    }

    #[test]
    fn search_empty_query_returns_nothing() {
        let idx = index();
        assert!(search(&idx, "", None, 10).is_empty());
        assert!(search(&idx, "   ", None, 10).is_empty());
    }

    #[test]
    fn rag_examples_load_and_retrieve() {
        let set = embedded_rag_examples().expect("embedded RAG examples must parse");
        assert!(!set.examples.is_empty());
        assert!(set.examples.iter().any(|e| e.source == "glb-assets"));
        assert!(set.examples.iter().any(|e| e.source == "scenes"));
        for e in &set.examples {
            assert!(!e.prompt.is_empty(), "example {} has empty prompt", e.id);
            assert!(!e.code.is_empty(), "example {} has empty code", e.id);
        }
        let top = retrieve_examples(&set, "goblin enemy character", 3);
        assert_eq!(top.len(), 3.min(set.examples.len()));
        assert!(top[0].1 > 0);
    }

    #[test]
    fn rag_examples_v2_loads_and_parses() {
        let set = embedded_rag_examples_v2().expect("embedded Scenes-v2 RAG examples must parse");
        assert_eq!(set.count, set.examples.len(), "count field must match rows");
        assert_eq!(
            set.examples.len(),
            300,
            "stratified sample is 300 v2 scenes"
        );
        assert!(
            set.sources
                .iter()
                .any(|s| s.contains("ThreeJS-3D-Scenes-v2")),
            "sources must name Scenes-v2, got {:?}",
            set.sources
        );
        assert!(
            set.examples.iter().all(|e| e.source == "scenes-v2"),
            "every v2 example must carry source \"scenes-v2\""
        );
        let domains: std::collections::HashSet<&str> =
            set.examples.iter().map(|e| e.domain.as_str()).collect();
        assert_eq!(
            domains.len(),
            50,
            "v2 sample covers all 50 domains, got {}",
            domains.len()
        );
        for e in &set.examples {
            assert!(!e.prompt.is_empty(), "example {} has empty prompt", e.id);
            assert!(!e.code.is_empty(), "example {} has empty code", e.id);
        }
    }

    #[test]
    fn combined_rag_examples_include_all_three_sources() {
        let set = combined_rag_examples().expect("combined RAG set must load");
        assert_eq!(
            set.examples.len(),
            900,
            "300 glb-assets + 300 v1 scenes + 300 v2 scenes"
        );
        assert_eq!(set.count, 900);
        for source in ["glb-assets", "scenes", "scenes-v2"] {
            assert!(
                set.examples.iter().any(|e| e.source == source),
                "combined set must contain {source}"
            );
        }
        // A knowledge-oriented prompt only the v2 sample covers well:
        // the top hit must be a scenes-v2 example.
        let top = retrieve_examples(&set, "epithelial connective tissue basement membrane", 3);
        assert!(!top.is_empty());
        assert_eq!(
            top[0].0.source, "scenes-v2",
            "top hit for an epithelial prompt must come from Scenes-v2, got {:?}",
            top[0].0.id
        );
        assert!(top[0].1 > 0);
    }

    #[test]
    fn few_shot_prompt_shape_is_openai_compatible() {
        let set = embedded_rag_examples().unwrap();
        let top = retrieve_examples(&set, "oak tree", 2);
        let examples: Vec<&RagExample> = top.iter().map(|(e, _)| *e).collect();
        let msgs = build_few_shot_prompt("a small oak tree", &examples);
        assert_eq!(msgs[0].role, "system");
        assert!(msgs[0].content.contains("createScene(THREE)"));
        assert_eq!(msgs.last().unwrap().role, "user");
        assert!(msgs.last().unwrap().content.contains("oak tree"));
        // 1 system + 2 per example + 1 final user.
        assert_eq!(msgs.len(), 1 + 2 * examples.len() + 1);
        // Serialises as OpenAI-style chat JSON.
        let v = serde_json::to_value(&msgs).unwrap();
        assert!(v.is_array());
    }

    #[test]
    fn headless_export_temp_directories_are_unique() {
        let first = HeadlessExportTempDir::new().unwrap();
        let second = HeadlessExportTempDir::new().unwrap();
        assert_ne!(first.path, second.path);

        let first_code = first.path.join("model_code.mjs");
        let second_code = second.path.join("model_code.mjs");
        std::fs::write(&first_code, "first export").unwrap();
        std::fs::write(&second_code, "second export").unwrap();
        assert_eq!(std::fs::read_to_string(first_code).unwrap(), "first export");
        assert_eq!(
            std::fs::read_to_string(second_code).unwrap(),
            "second export"
        );
    }

    #[test]
    fn validate_glb_accepts_minimal_real_header() {
        let json =
            serde_json::json!({"asset": {"version": "2.0"}, "scene": 0, "scenes": [{"nodes": []}]});
        let bytes = make_minimal_glb(&json);
        let info = validate_glb_bytes(&bytes).expect("minimal GLB must validate");
        assert_eq!(info.version, 2);
        assert_eq!(info.total_length as usize, bytes.len());
        assert_eq!(info.json["asset"]["version"], "2.0");
    }

    #[test]
    fn validate_glb_rejects_garbage() {
        assert!(matches!(
            validate_glb_bytes(b""),
            Err(GlbError::TooShort(0))
        ));
        assert!(matches!(
            validate_glb_bytes(b"not a glb at all, just text"),
            Err(GlbError::BadMagic(_))
        ));
        // Right magic, wrong version.
        let mut bad = make_minimal_glb(&serde_json::json!({"asset": {"version": "2.0"}}));
        bad[4] = 1;
        assert!(matches!(
            validate_glb_bytes(&bad),
            Err(GlbError::BadVersion(1))
        ));
        // Declared length lies.
        let mut bad2 = make_minimal_glb(&serde_json::json!({"asset": {"version": "2.0"}}));
        bad2[8] = 0xFF;
        assert!(matches!(
            validate_glb_bytes(&bad2),
            Err(GlbError::LengthMismatch(_, _))
        ));
        // JSON chunk is not JSON.
        let mut bad3 = make_minimal_glb(&serde_json::json!({"asset": {"version": "2.0"}}));
        bad3[20] = b'!';
        assert!(matches!(
            validate_glb_bytes(&bad3),
            Err(GlbError::BadJson(_))
        ));
    }

    #[test]
    fn validate_glb_rejects_unframed_trailing_bytes() {
        let mut bytes = make_minimal_glb(&serde_json::json!({"asset": {"version": "2.0"}}));
        bytes.extend_from_slice(b"junk");
        let total = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&total.to_le_bytes());
        assert!(matches!(
            validate_glb_bytes(&bytes),
            Err(GlbError::TruncatedChunkHeader(_))
        ));
    }

    #[test]
    fn validate_glb_accepts_a_framed_binary_chunk() {
        let mut bytes = make_minimal_glb(&serde_json::json!({"asset": {"version": "2.0"}}));
        bytes.extend_from_slice(&4u32.to_le_bytes());
        bytes.extend_from_slice(&0x004E_4942u32.to_le_bytes());
        bytes.extend_from_slice(&[1, 2, 3, 4]);
        let total = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&total.to_le_bytes());

        validate_glb_bytes(&bytes).expect("a correctly framed BIN chunk is valid");
    }

    #[test]
    fn validate_glb_rejects_duplicate_binary_chunks() {
        let mut bytes = make_minimal_glb(&serde_json::json!({"asset": {"version": "2.0"}}));
        for payload in [[1, 2, 3, 4], [5, 6, 7, 8]] {
            bytes.extend_from_slice(&4u32.to_le_bytes());
            bytes.extend_from_slice(&0x004E_4942u32.to_le_bytes());
            bytes.extend_from_slice(&payload);
        }
        let total = bytes.len() as u32;
        bytes[8..12].copy_from_slice(&total.to_le_bytes());

        assert!(matches!(
            validate_glb_bytes(&bytes),
            Err(GlbError::DuplicateBinChunk)
        ));
    }
    #[test]
    fn validate_glb_requires_exact_string_asset_version() {
        for asset in [
            serde_json::json!({}),
            serde_json::json!({"version": 1}),
            serde_json::json!({"version": "1.0"}),
            serde_json::json!({"version": null}),
        ] {
            let bytes = make_minimal_glb(&serde_json::json!({"asset": asset}));
            assert!(matches!(
                validate_glb_bytes(&bytes),
                Err(GlbError::NoAssetVersion)
            ));
        }
    }
    // --- Tab-context tests (scope addition 2026-11-27) ---

    fn context() -> String {
        glb_tab_context(&index())
    }

    #[test]
    fn tab_context_contains_basic_reference_marker() {
        let ctx = context();
        assert!(
            ctx.contains(BASIC_REFERENCE_MARKER),
            "tab context must contain the Basic reference marker {BASIC_REFERENCE_MARKER:?}"
        );
        // The Basic reference itself must be present, not just the header:
        // either the full spec file or the explicitly-marked fallback.
        assert!(
            ctx.contains("STANBEYOND Basic"),
            "tab context must name STANBEYOND Basic"
        );
    }

    #[test]
    fn tab_context_contains_workflow_steps() {
        let ctx = context();
        for step in [
            "WORKFLOW STEP 1",
            "WORKFLOW STEP 2",
            "WORKFLOW STEP 3",
            "WORKFLOW STEP 4",
            "WORKFLOW STEP 5",
        ] {
            assert!(ctx.contains(step), "tab context missing {step}");
        }
        // Step content, in the user's words.
        assert!(
            ctx.contains("3,918") || ctx.contains("3918"),
            "step 1 must give the library size"
        );
        assert!(
            ctx.contains("RAG code-gen"),
            "step 2 must name RAG code-gen"
        );
        assert!(
            ctx.contains("createScene(THREE)"),
            "step 2 must state the code contract"
        );
        assert!(
            ctx.contains("headless"),
            "step 3 must name the headless run"
        );
        assert!(ctx.contains("validate"), "step 4 must name validation");
        assert!(ctx.contains("Import"), "step 5 must name import");
        assert!(
            ctx.contains("GLB is canonical"),
            "context must state GLB is canonical"
        );
    }

    #[test]
    fn tab_context_contains_all_40_domains_from_real_index() {
        let idx = index();
        let expected = domains(&idx);
        assert_eq!(expected.len(), 40, "index must really have 40 domains");
        let ctx = context();
        for d in &expected {
            assert!(
                ctx.contains(d.as_str()),
                "tab context is missing domain {d:?} (domains come from the real index, not memory)"
            );
        }
    }

    #[test]
    fn tab_context_contains_mcp_tool_names() {
        let ctx = context();
        for tool in ["import_glb", "create_object", "set_property"] {
            assert!(ctx.contains(tool), "tab context missing MCP tool {tool}");
        }
        // When-to-use guidance must be present for each tool.
        assert!(
            ctx.contains("when you have a .glb FILE PATH"),
            "import_glb usage missing"
        );
        assert!(
            ctx.contains("creating a NEW scene object"),
            "create_object usage missing"
        );
        assert!(
            ctx.contains("EXISTING object"),
            "set_property usage missing"
        );
    }

    #[test]
    fn basic_reference_load_reports_source_honestly() {
        // Missing file -> fallback, honestly labelled.
        let missing = std::path::Path::new("/tmp/does-not-exist-basic.md");
        let (source, text) = load_basic_reference_from(missing);
        assert_eq!(source, BasicReferenceSource::Fallback);
        assert!(text.contains("FALLBACK"), "fallback text must say FALLBACK");
        assert!(
            text.contains("CREATE MODEL"),
            "fallback must summarise the real dialect"
        );
        // Real file -> full text, source recorded.
        let dir = std::env::temp_dir().join(format!("glb-tab-basic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("STANBEYOND-BASIC.md");
        std::fs::write(&path, "# STANBEYOND Basic\nFull reference text.\n").unwrap();
        let (source, text) = load_basic_reference_from(&path);
        assert_eq!(
            source,
            BasicReferenceSource::ScriptingCrateFile(path.clone())
        );
        assert!(text.contains("Full reference text."));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn basic_reference_source_matches_reality() {
        // The default-path load must agree with the filesystem: file
        // present -> ScriptingCrateFile (full reference, no paraphrase);
        // file absent -> Fallback (clearly marked). Verified 2026-11-27:
        // the real STANBEYOND-BASIC.md exists, so this asserts the file
        // path is live. If the scripting crate ever moves the file, this
        // test fails loudly instead of silently flooding a paraphrase.
        let path =
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(BASIC_REFERENCE_REL_PATH);
        let (source, text) = load_basic_reference();
        if path.exists() {
            assert_eq!(source, BasicReferenceSource::ScriptingCrateFile(path));
            assert!(
                text.contains("STANBEYOND Basic"),
                "loaded reference must be the real spec text"
            );
            assert!(
                !text.contains("FALLBACK"),
                "real spec must not carry the fallback note"
            );
        } else {
            assert_eq!(source, BasicReferenceSource::Fallback);
        }
    }

    #[test]
    fn tab_context_with_injected_basic_uses_it_verbatim() {
        // The editor/MCP path: inject the scripting crate's reference.
        let idx = index();
        let ctx = glb_tab_context_with_basic(&idx, "INJECTED BASIC REFERENCE BODY");
        assert!(ctx.contains("INJECTED BASIC REFERENCE BODY"));
        assert!(ctx.contains(BASIC_REFERENCE_MARKER));
    }

    // --- Poisoned rows (Phase 2b, item 8) ---

    #[test]
    fn embedded_index_flags_exactly_the_three_poisoned_rows() {
        let idx = embedded_index().expect("embedded index must parse");
        assert_eq!(idx.assets.len(), 3_918);
        let poisoned: Vec<&GlbAsset> = idx
            .assets
            .iter()
            .filter(|a| a.mesh_unavailable_via_api)
            .collect();
        assert_eq!(
            poisoned.len(),
            3,
            "exactly the 3 known poisoned rows must be flagged"
        );
        let ids: Vec<&str> = poisoned.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["asset-000515", "asset-001832", "asset-002042"]);
        for a in &poisoned {
            assert!(a.glb_url.is_none(), "{} must have no stored glb_url", a.id);
            assert!(
                a.glb_resolve_url.is_some(),
                "{} keeps its resolve URL",
                a.id
            );
            assert!(!a.is_available());
            assert!(a.unavailable_reason().is_some());
            assert!(a.check_importable().is_err());
        }
        // The flag is carried by serde, not dropped: a round-trip
        // through JSON keeps it.
        let json = serde_json::to_string(&poisoned[0]).unwrap();
        assert!(json.contains("\"mesh_unavailable_via_api\":true"));
        let back: GlbAsset = serde_json::from_str(&json).unwrap();
        assert!(back.mesh_unavailable_via_api);
    }

    #[test]
    fn search_never_surfaces_poisoned_rows_as_importable_hits() {
        let idx = index();
        for query in ["Campfire", "Hidden flame floor trap", "Flame hazard vent"] {
            let hits = search(&idx, query, None, 50);
            assert!(
                hits.iter().all(|h| h.asset.is_available()),
                "search({query:?}) surfaced a poisoned row"
            );
            assert!(
                !hits.iter().any(|h| h.asset.mesh_unavailable_via_api),
                "search({query:?}) surfaced a poisoned row"
            );
        }
        // The poisoned rows themselves are never returned — other
        // assets sharing a token (e.g. other "Flame …" assets) may
        // still match, and that is fine: they are importable.
        for (query, poisoned_id) in [
            ("Hidden flame floor trap", "asset-001832"),
            ("Flame hazard vent", "asset-002042"),
            ("Campfire", "asset-000515"),
        ] {
            let hits = search(&idx, query, None, 50);
            assert!(
                !hits.iter().any(|h| h.asset.id == poisoned_id),
                "search({query:?}) surfaced poisoned row {poisoned_id}"
            );
        }
        // "Campfire" still returns the 8 valid campfires.
        let campfires = search(&idx, "Campfire", None, 50);
        assert_eq!(campfires.len(), 8);
        // The including variant still finds the poisoned row, so a
        // caller that wants to show it as unavailable can — but it
        // must check before importing. (The query also matches
        // other "Flame …" assets by token, so assert containment,
        // not exact count.)
        let all = search_including_unavailable(&idx, "Hidden flame floor trap", None, 50);
        assert!(
            all.iter().any(|h| h.asset.id == "asset-001832"),
            "including search must still find the poisoned row"
        );
        assert!(
            all.iter().any(|h| h.asset.mesh_unavailable_via_api),
            "including search must surface the poisoned flag"
        );
    }

    #[test]
    fn import_guard_fails_cleanly_on_a_poisoned_row() {
        let idx = index();
        let poisoned = idx
            .assets
            .iter()
            .find(|a| a.id == "asset-000515")
            .expect("asset-000515 must exist");
        let err = poisoned.check_importable().unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("asset-000515"),
            "error must name the asset: {msg}"
        );
        assert!(msg.contains("Campfire"), "error must name the title: {msg}");
        assert!(
            msg.contains("unavailable via the API"),
            "error must say why, not just fail: {msg}"
        );
        // A normal row passes the guard.
        let normal = idx
            .assets
            .iter()
            .find(|a| a.id == "asset-000525")
            .expect("asset-000525 must exist");
        assert!(normal.check_importable().is_ok());
    }

    // --- GLB resolver (Phase 2b, item 9) ---
    //
    // The unit tests run a real local HTTP server (TcpListener) so
    // resolve → download is exercised through the real reqwest
    // code path with no internet. The live test below is
    // #[ignore]d and runs against Hugging Face for real.

    fn test_asset(resolve_url: &str) -> GlbAsset {
        GlbAsset {
            id: "asset-test".to_string(),
            title: "Test Asset".to_string(),
            domain: "test".to_string(),
            split: "train".to_string(),
            row_idx: 0,
            size_bytes: None,
            glb_url: None,
            glb_resolve_url: Some(resolve_url.to_string()),
            hf_dataset_url: String::new(),
            mesh_unavailable_via_api: false,
        }
    }

    /// Serve `rows_template` at /rows* and `glb_bytes` at /glb, up
    /// to six requests, then stop. `{BASE}` in the template is
    /// replaced with the server's own base URL (known only after
    /// bind). Returns the base URL.
    fn serve_rows_and_glb(rows_template: &str, glb_bytes: Vec<u8>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let base = format!("http://127.0.0.1:{port}");
        let rows_json = rows_template.replace("{BASE}", &base);
        std::thread::spawn(move || {
            let mut served = 0;
            for stream in listener.incoming().take(6) {
                let mut stream = match stream {
                    Ok(s) => s,
                    Err(_) => break,
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body, ctype): (&str, Vec<u8>, &str) = if req.starts_with("GET /rows") {
                    ("200 OK", rows_json.clone().into_bytes(), "application/json")
                } else if req.starts_with("GET /glb") {
                    ("200 OK", glb_bytes.clone(), "model/gltf-binary")
                } else {
                    ("404 Not Found", b"not found".to_vec(), "text/plain")
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.write_all(&body);
                let _ = stream.flush();
                served += 1;
                if served >= 6 {
                    break;
                }
            }
        });
        base
    }

    #[test]
    fn resolver_fetches_a_fresh_url_and_validates_the_download() {
        let glb = make_minimal_glb(&serde_json::json!({"asset": {"version": "2.0"}}));
        let rows_template = format!(
            "{{\"rows\":[{{\"row\":{{\"mesh\":{{\"src\":\"{{BASE}}/glb\",\"size_bytes\":{}}}}}}}]}}",
            glb.len()
        );
        let base = serve_rows_and_glb(&rows_template, glb.clone());
        let asset = test_asset(&format!(
            "{base}/rows?dataset=x&config=meshes&split=train&offset=0&length=1"
        ));
        let url = resolve_glb_url(&asset).expect("local resolve must succeed");
        assert_eq!(url, format!("{base}/glb"));
        let (bytes, info) = download_glb_bytes(&asset).expect("local download must succeed");
        assert_eq!(bytes, glb);
        assert_eq!(info.version, 2);
        let dest =
            std::env::temp_dir().join(format!("glb-resolver-test-{}.glb", std::process::id()));
        let info = download_glb(&asset, &dest).expect("download_glb must write the file");
        assert_eq!(info.version, 2);
        assert_eq!(std::fs::read(&dest).unwrap(), glb);
        let _ = std::fs::remove_file(dest);
    }

    #[test]
    fn resolver_refuses_a_poisoned_row_before_any_fetch() {
        // Unreachable resolve URL: if the resolver tried to fetch,
        // the error would be a connection failure. It must instead
        // refuse with the MeshUnavailable message.
        let mut asset = test_asset("http://127.0.0.1:9/rows");
        asset.mesh_unavailable_via_api = true;
        let err = resolve_glb_url(&asset).unwrap_err();
        assert!(
            err.to_string().contains("unavailable via the API"),
            "poisoned row must be refused pre-fetch, got: {err}"
        );
        assert!(download_glb_bytes(&asset).is_err());
    }

    #[test]
    fn resolver_reports_a_rows_response_with_no_mesh_src() {
        let base = serve_rows_and_glb(r#"{"rows":[{"row":{}}]}"#, Vec::new());
        let asset = test_asset(&format!("{base}/rows"));
        let err = resolve_glb_url(&asset).unwrap_err();
        assert!(
            err.to_string().contains("rows[0].row.mesh.src"),
            "missing src must be a clear error, got: {err}"
        );
    }

    #[test]
    fn download_refuses_invalid_glb_bytes_and_writes_nothing() {
        let base = serve_rows_and_glb(
            r#"{"rows":[{"row":{"mesh":{"src":"{BASE}/glb"}}}]}"#,
            b"this is not a GLB at all".to_vec(),
        );
        let asset = test_asset(&format!("{base}/rows"));
        let err = download_glb_bytes(&asset).unwrap_err();
        assert!(
            err.to_string().contains("failed validation"),
            "non-GLB download must fail validation, got: {err}"
        );
        let dest =
            std::env::temp_dir().join(format!("glb-resolver-bad-{}.glb", std::process::id()));
        assert!(download_glb(&asset, &dest).is_err());
        assert!(
            !dest.exists(),
            "a failed download must not leave a corrupt file"
        );
    }

    /// Live-network test (#[ignore]: needs internet). Resolves and
    /// downloads a REAL asset from Hugging Face through the real
    /// code path and validates the module. Run explicitly:
    ///   cargo test -p glb-tab --lib -- --ignored live_
    /// Proven live 2026-12-04 in this VM (see the Phase 2b report
    /// for the asset, size, and validation result).
    #[test]
    #[ignore]
    fn live_resolver_downloads_a_real_asset_from_hugging_face() {
        let idx = embedded_index().expect("embedded index must parse");
        let asset = idx
            .assets
            .iter()
            .find(|a| a.is_available() && a.glb_resolve_url.is_some())
            .expect("index must contain an available, resolvable asset");
        println!("live asset: {} ({})", asset.id, asset.title);
        let url = resolve_glb_url(asset)
            .unwrap_or_else(|e| panic!("live resolve of {} failed: {e}", asset.id));
        assert!(
            url.starts_with("https://"),
            "resolved URL must be https: {url}"
        );
        let dest =
            std::env::temp_dir().join(format!("glb-live-{}-{}.glb", asset.id, std::process::id()));
        let info = download_glb(asset, &dest)
            .unwrap_or_else(|e| panic!("live download of {} failed: {e}", asset.id));
        let size = std::fs::metadata(&dest).unwrap().len();
        println!(
            "live download OK: {} bytes -> {}, version {}, json_len {}",
            size,
            dest.display(),
            info.version,
            info.json_length
        );
        assert!(size > 0);
        assert_eq!(info.version, 2);
        assert!(info.json.get("asset").is_some());
        let _ = std::fs::remove_file(dest);
    }
}
