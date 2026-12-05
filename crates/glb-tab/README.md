# glb-tab — STANBEYOND Spark v0.1

The isolated 3D-model tab. **It has its own system prompt and its own
RAG index, and never touches the main assistant unless the user is in
this tab** (SPEC §3). Nothing in this crate calls the main assistant,
shares its context, or writes to its index.

Two approaches only (SPEC §3). **NOT approach (3): no bundled
fine-tuned model is shipped here — do not bundle
Qwen3.5-4B-GLB-3D-Coder.**

## Approach 1 — Asset-library search

Local index of real dataset metadata: `data/glb_assets_index.json`,
built by `scripts/build_index_from_parquet.py` from the dataset's
parquet files (primary method — see below) merged with the
datasets-server API checkpoint for signed GLB URLs.

Primary method (2026-11-27): download `meshes/*.parquet`
(train-00000..00009 + validation-00000, ~670 MB) from
`https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets/resolve/main/meshes/`
and read `id`/`title`/`domain` with pyarrow column pruning — the 2 GB
of GLB bytes in the `mesh` column is never loaded. The API-only path
(`scripts/fetch_datasets.py`, `/rows` endpoint) is the fallback: it
takes ~48s per 100-row meshes page and 500s on poisoned rows (below),
projecting 60+ minutes for 3,918 rows. Parquet file order == `/rows`
order, verified row-by-row by id against the 1,849-row API checkpoint
(the build script asserts every checkpoint id matches the parquet row
at the same split/row_idx).

Proven counts (2026-11-27, `/info` + full parquet read):

- **3,918 assets** — meshes train 3,501 + validation 417
  (matches the dataset's advertised 3,918; asserted by test
  `index_row_count_is_3918`).
- **40 domains** (asserted by test `index_has_40_domains`).
- **Three rows could NOT be served by the datasets-server API** at
  fetch time: meshes/train row 437, `asset-000515` "Campfire"
  (`props_and_furniture`); row 1643, `asset-001832` "Hidden flame
  floor trap"; row 1836, `asset-002042` "Flame hazard vent". Any page
  containing one returns HTTP 500 ("Server error while post-processing
  the rows. This occured on row N") — verified directly, even at
  `length=1`. They are flagged `mesh_unavailable_via_api: true` in the
  index; their id/title/domain come from parquet (their GLB bytes are
  in the parquet `mesh` column — recoverable from parquet, just not
  via `/rows`).

Search (`search(index, query, domain?, limit)` in `src/lib.rs`) is
**honest keyword ranking — substring + token match over title/domain.
There are NO vector scores anywhere in this crate.** The integer
`score` is a plain match-quality count, documented in the code:

- whole query == title: +100; query substring of title: +50;
  title starts with query: +25; each query token in title: +20;
  each query token in domain: +10. Score 0 = no hit.
- `domain` filters to one exact domain before scoring.
- Ties break by title, then id — results are deterministic.

Example: `search(&index, "goblin", None, 10)` → `Goblin`
(enemies) first; `search(&index, "oak tree", None, 10)` → `Oak tree`
(dataset casing — lowercase 't').

### GLB URLs expire

The GLB bytes live inside parquet files in the dataset repo
(`meshes/*.parquet`); there are NO per-asset `.glb` files in the repo
tree. The datasets-server serves each mesh as a **signed
cached-assets URL that expires (~24h)**. The index stores the URL
captured at fetch time — **1,845 of 3,918 rows** have one (the rows
reached by the API checkpoint before the build switched to parquet);
the rest have `glb_url: null` and a stable `glb_resolve_url` instead:
the `/rows` API URL for that exact (split, row_idx), which returns a
fresh signed URL on demand. **Re-run `scripts/fetch_datasets.py`
(or one `/rows` call via `glb_resolve_url`) to re-resolve a fresh URL**.
Never treat a stored `glb_url` as permanent. The API fetch script
checkpoints every page to `data/_raw_meshes_<split>.jsonl`, so a
re-run resumes instead of restarting, and it bisects around
server-poisoned rows (see above) rather than dying on them.

Re-build the index:
`python3 scripts/build_index_from_parquet.py --parquet-dir DIR`
(downloads the parquet files first — see that script's docstring).
Re-fetch RAG samples / URLs:
`python3 scripts/fetch_datasets.py`
(full RAG sample: default 120 examples per dataset;
`--full` fetches every conversation row).

## Approach 2 — RAG code-gen via BYOK LLM

`data/rag_examples.json` holds a **sample** of real examples —
prompt + Three.js code — from both conversation sets:

- `ccore/ThreeJS-3D-GLB-Assets`, config `conversations`
  (3,918 rows: train 3,501 + validation 417)
- `ccore/ThreeJS-3D-Scenes`, config `default`
  (4,146 rows: train 3,933 + validation 213)

Sample size: **600 examples (300 + 300)** at fetch time; code capped
at 8,000 chars per example (flagged `code_truncated`). It is a sample
on purpose: the full conversation sets are ~225 MB (assets) +
~363 MB (scenes) of parquet and do not belong in the repo. Fetch the
full set with `python3 scripts/fetch_datasets.py --full`, or download
the parquet files from `data/` in each dataset repo and parse them
with pyarrow/pandas.

A third source lives in `data/rag_examples_scenes_v2.json` — **300
stratified examples from `ccore/ThreeJS-3D-Scenes-v2`**, config
`default` (3,445 scenes: train 3,263 + validation 182, across 50
domains including 1,431 voxel scenes, MIT). Same `RagExample`
schema, source tag `scenes-v2`; re-fetch with
`python3 scripts/fetch_scenes_v2_sample.py`. Retrieval
(`combined_rag_examples()`) scores all three sources together;
the v1 file is untouched by the addition.

Flow (`src/lib.rs`):

1. `retrieve_examples(&set, prompt, n)` — same honest keyword scoring
   over each example's prompt + title + domain; returns the top `n`
   (default use: 2–3). No vector scores.
2. `build_few_shot_prompt(user_prompt, examples)` — OpenAI-compatible
   chat messages: the tab's isolated system prompt
   (`GLB_TAB_SYSTEM_PROMPT`), one user/assistant pair per example,
   then the user's prompt. The model must return ONLY a JS module
   exporting `createScene(THREE)` returning a `THREE.Scene`.
3. The BYOK LLM (local Ollama/LM Studio or cloud — caller's key, this
   crate makes no network calls) returns the code.
4. `run_headless_export(code, out_path)` — runs the documented Node
   step and **validates the output** with `validate_glb_bytes`
   before reporting success.

## Headless export — PROVEN, not claimed

Exact command (also what `run_headless_export` runs):

```
npm install three            # once, in the export working directory
node scripts/export_glb.mjs <code.mjs> <out.glb>
```

`scripts/export_glb.mjs` imports the code module, calls
`createScene(THREE)`, runs three's `GLTFExporter` in binary mode,
writes the `.glb`. It needs **no browser, no GPU, no DOM** — but
three r187's `GLTFExporter` uses the browser-only `FileReader` when
writing the binary blob, so the runner ships a minimal Node
`FileReader` polyfill (backed by `Blob.arrayBuffer()`, firing both
`onload` and `onloadend`, which the exporter actually uses).

**Actually run 2026-11-27** (Node v24.22.1, three 0.187.0, box scene):
`wrote out.glb (2256 bytes)` — magic `glTF`, version 2, declared
length == actual length, asset 2.0, node `TestCube`. That GLB is also
parsed by the `importers` crate test
(`parses_real_three_js_exported_glb`), closing the loop
code-gen → GLB → import.

## GLB validation

`validate_glb_bytes(bytes)` checks: `glTF` magic, version 2, declared
length == actual length, first chunk is JSON (`0x4E4F534A`) and parses,
and it carries an asset version. Returns `GlbInfo` (version, lengths,
parsed JSON). Garbage / wrong version / lying length / non-JSON chunk
are all rejected (tested).

## 3D Modeling Tab context (context flooding)

`glb_tab_context()` (`src/lib.rs`) returns the context text the chat
panel + MCP server load for the 3D Modeling Tab. It floods the tab
with everything the connected AI needs to work the GLB workflow
correctly, in one string:

1. **Isolation header** — this context is for the 3D Modeling Tab
   only; the tab never touches the main assistant.
2. **`STANBEYOND BASIC REFERENCE`** — the full STANBEYOND Basic
   reference, loaded from the scripting crate's
   `crates/scripting/STANBEYOND-BASIC.md`. Loading is by design:
   `load_basic_reference()` reads that file at runtime (or
   `$STANBEYOND_BASIC_PATH` when set); the editor/MCP should prefer
   `glb_tab_context_with_basic(index, scripting::basic_reference())`
   once the scripting crate exposes its public `basic_reference()`
   function (the spec's single-source-of-truth contract — verified
   2026-11-27: the file exists, the function does not yet).
   If the file is absent, the context embeds a clearly-marked
   **FALLBACK** summary condensed from the implemented transpiler
   surface (`scripting/src/basic.rs` doc comment) and says so in the
   text — never a silent paraphrase. Verified 2026-11-27 against the
   real file: the fallback's statements/operators match the
   implemented transpiler.
3. **GLB WORKFLOW, steps 1–5** — dataset 1 library search (3,918
   GLBs, 40 domains — the domain list is generated from the real
   embedded index, never from memory); dataset 2 RAG code-gen
   (retrieve 2–3 Three.js examples, BYOK LLM writes the
   `createScene(THREE)` module); headless run; validation; import.
   Step 5 also quotes the Basic reference §11 (`IMPORT GLB ...` /
   `CREATE MODEL ...`).
4. **MCP TOOLS — when to use each** — `import_glb` (have a `.glb`
   file path, end of the workflow), `create_object` (new object
   directly), `set_property` (change one property of an existing
   object). Tool names/descriptions verified against
   `crates/mcp-server/src/lib.rs` (`tool_definitions()`).
5. **Rules** — no bundled fine-tuned model, BYOK only, GLB canonical,
   no invented vector scores, no unvalidated claims.

Flag for the parent (scripting crate, not this one): the Basic spec
file is a DRAFT that documents statements the transpiler's own doc
comment does not list (`DESTROY`, `PLAY`/`STOP`, `FUNCTION`,
`SET PHYSICS`/`SET LIGHT`/`SET MATERIAL`, `ON`/`ENDON` event blocks)
— the spec itself says "do not document a statement the transpiler
cannot run". That mismatch is the scripting agent's to resolve; this
crate loads the file verbatim either way.

## Tests

`CARGO_BUILD_JOBS=1 cargo test -p glb-tab` — **17 tests, all passing**
(2026-11-27), in two groups:

Core (10):

- Index: row count 3,918; 40 domains.
- Search: "goblin" → Goblin first; "oak tree" → Oak tree (dataset casing); domain
  filter (`bosses`); empty query → nothing.
- RAG: examples load (both sources present, non-empty prompt/code),
  retrieval returns ranked examples, few-shot prompt shape is
  OpenAI-compatible chat JSON (system + 2/example + final user).
- Validation: minimal GLB accepted; garbage / bad version / lying
  length / non-JSON chunk rejected.

Tab context (7, scope addition 2026-11-27):

- Context contains the Basic reference marker + "STANBEYOND Basic".
- Context contains all five workflow steps and their content
  (library size, RAG code-gen, `createScene(THREE)`, headless run,
  validation, import, "GLB is canonical").
- Context contains **all 40 domain names from the real index**.
- Context contains the MCP tool names `import_glb`, `create_object`,
  `set_property` plus when-to-use guidance for each.
- Basic-reference loading reports its source honestly (missing file
  → FALLBACK; real file → full text), and the default-path load
  agrees with the filesystem (verified live against the real
  `STANBEYOND-BASIC.md`).
- Injected-Basic path (`glb_tab_context_with_basic`) uses the
  injected reference verbatim (the editor/MCP path for when
  `scripting::basic_reference()` lands).
