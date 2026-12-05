#!/usr/bin/env python3
"""Fetch ccore/ThreeJS-3D-GLB-Assets + ccore/ThreeJS-3D-Scenes metadata
via the Hugging Face datasets-server API and build local index files.

NOTE (2026-11-27): the /rows API path below is now the FALLBACK for the
asset index. The primary build is scripts/build_index_from_parquet.py:
the /rows endpoint takes ~48s per 100-row meshes page and 500s on
poisoned rows (train row 437 "Campfire", row 1643, ...), projecting
60+ minutes for 3,918 rows, while the parquet files read in seconds
with column pruning. This script is still the tool for (a) the RAG
conversation samples (small text pages, fast) and (b) re-resolving
fresh signed GLB URLs for individual rows.

Method (recorded, reproducible):
  GET https://datasets-server.huggingface.co/rows
      ?dataset=<dataset>&config=<config>&split=<split>&offset=N&length=5
  plus /info for the authoritative per-split example counts.
  (length=5 measured fastest: ~30s for 20 rows, ~11s for 10, ~1-8s for 5.)

Outputs (relative to the glb-tab crate dir):
  data/glb_assets_index.json   -- every meshes row: id, title, domain,
                                  split, row_idx, size_bytes, glb_url
  data/rag_examples.json       -- RAG few-shot examples (prompt + Three.js
                                  code) sampled from both datasets'
                                  conversations configs
  (A third RAG source, ccore/ThreeJS-3D-Scenes-v2, is sampled by
  scripts/fetch_scenes_v2_sample.py into
  data/rag_examples_scenes_v2.json — same schema, source "scenes-v2".)

Notes:
- The GLB bytes live inside parquet files in the repo (meshes/*.parquet);
  there are NO per-asset .glb files under the repo tree. The datasets-server
  serves each mesh as a signed cached-assets URL (expires, ~24h). The index
  therefore stores the URL captured at fetch time AND documents that a
  fresh URL is re-resolved by re-running this script (or by one /rows call
  for that row). Do not treat a stored glb_url as permanent.
- RAG examples are a SAMPLE (default 120 assets + 120 scenes), not the
  full 3,918 + 4,146 conversations: the full conversations parquet files
  are ~225 MB (assets) + ~363 MB (scenes) and do not belong in the repo.
  To fetch the full set, re-run with --full (downloads every /rows page)
  or download the parquet files from
  https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets/tree/main/data
  and .../ThreeJS-3D-Scenes/tree/main/data and parse with pyarrow/pandas.
"""
import argparse
import json
import os
import sys
import time
import urllib.request

BASE = "https://datasets-server.huggingface.co"
HERE = os.path.dirname(os.path.abspath(__file__))
CRATE = os.path.dirname(HERE)  # crates/glb-tab
DATA = os.path.join(CRATE, "data")


def get_json(url):
    last = None
    for attempt in range(5):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "stanbeyond-game-engine/0.1"})
            with urllib.request.urlopen(req, timeout=120) as r:
                return json.loads(r.read().decode("utf-8"))
        except Exception as e:
            last = e
            print(f"  retry {attempt + 1}/5 {url[:110]}...: {e}", file=sys.stderr)
            time.sleep(2 * (attempt + 1))
    raise last


def fetch_page(dataset, config, split, offset, length):
    """One /rows page, with retries. Raises the last error after 5 tries."""
    url = (f"{BASE}/rows?dataset={dataset}&config={config}&split={split}"
           f"&offset={offset}&length={length}")
    return get_json(url).get("rows", [])


def fetch_rows(dataset, config, split, limit=None, resume_from=None,
                checkpoint_path=None, skipped_path=None, total=None):
    """Fetch all rows for a split, resilient to poisoned rows.

    The datasets-server 500s on ANY page containing certain rows (found
    2026-11-27: meshes/train row 437, asset-000515 "Campfire", fails even
    at length=1 with "Server error while post-processing the rows. This
    occured on row 437"). On a persistent page failure the range is
    bisected until the single bad row is isolated; bad rows are recorded
    in skipped_path (one row_idx per line) and skipped, never silently
    dropped from the accounting. Rows are appended to checkpoint_path
    (JSONL) after EVERY successful page, so a crash resumes.
    """
    rows = list(resume_from or [])
    covered = {r.get("row_idx") for r in rows}
    skipped = set()
    if skipped_path and os.path.exists(skipped_path):
        with open(skipped_path) as f:
            skipped = {int(l.strip()) for l in f if l.strip()}
    if total is None:
        total = len(rows) if limit is None else limit
    end = total if limit is None else min(total, limit)
    ckpt_f = open(checkpoint_path, "a") if checkpoint_path else None
    skip_f = open(skipped_path, "a") if skipped_path else None
    try:
        # Work queue of [start, stop) row ranges not yet covered.
        queue = [[0, end]]
        while queue:
            start, stop = queue.pop(0)
            # Trim already-covered prefix.
            while start < stop and (start in covered or start in skipped):
                start += 1
            if start >= stop:
                continue
            length = min(5, stop - start)  # measured 2026-11-27: the server
            # takes ~30s for a 20-row meshes page, ~11s for 10 rows, but
            # ~1s for 5 rows (superlinear post-processing cost). 5 it is.
            try:
                batch = fetch_page(dataset, config, split, start, length)
            except Exception as e:
                if length == 1:
                    print(f"  SKIP poisoned row {start} "
                          f"({dataset}/{config}/{split}): {e}", file=sys.stderr)
                    skipped.add(start)
                    if skip_f:
                        skip_f.write(f"{start}\n")
                        skip_f.flush()
                    queue.append([start + 1, stop])
                    continue
                mid = start + length // 2
                queue.append([start, mid])
                queue.append([mid, stop])
                continue
            if not batch:
                for i in range(start, stop):
                    skipped.add(i)
                continue
            for r in batch:
                covered.add(r.get("row_idx"))
            rows.extend(batch)
            if ckpt_f:
                for r in batch:
                    ckpt_f.write(json.dumps(r) + "\n")
                ckpt_f.flush()
            if len(batch) < length:
                # Short page: rest of the range does not exist.
                for i in range(start + len(batch), stop):
                    skipped.add(i)
                continue
            queue.append([start + len(batch), stop])
            if len(rows) % 500 < len(batch):
                print(f"  ... {len(rows)} rows ({dataset}/{config}/{split})")
            time.sleep(0.2)
    finally:
        if ckpt_f:
            ckpt_f.close()
        if skip_f:
            skip_f.close()
    rows.sort(key=lambda r: r.get("row_idx", 0))
    return rows, sorted(skipped)


def load_jsonl(path):
    rows = []
    with open(path) as f:
        for line in f:
            line = line.strip()
            if line:
                rows.append(json.loads(line))
    return rows


def info_counts(dataset, config):
    d = get_json(f"{BASE}/info?dataset={dataset}&config={config}")
    return {k: v["num_examples"] for k, v in d["dataset_info"]["splits"].items()}


def extract_messages(row):
    """Return (prompt, code) from a conversations row, or (None, None)."""
    msgs = row.get("messages") or []
    prompt = None
    code = None
    for m in msgs:
        role = m.get("role", "")
        content = m.get("content") or ""
        if role == "user" and prompt is None:
            prompt = content
        if role == "assistant" and code is None:
            code = content
    return prompt, code


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--full", action="store_true",
                    help="fetch ALL conversation rows for RAG (default: sample)")
    ap.add_argument("--sample", type=int, default=120,
                    help="RAG examples per dataset when not --full")
    args = ap.parse_args()

    os.makedirs(DATA, exist_ok=True)

    print("Authoritative counts (/info):")
    for ds, cfg in [("ccore/ThreeJS-3D-GLB-Assets", "meshes"),
                    ("ccore/ThreeJS-3D-GLB-Assets", "conversations"),
                    ("ccore/ThreeJS-3D-Scenes", "default")]:
        print(f"  {ds} [{cfg}]: {info_counts(ds, cfg)}")

    # ---- 1. Full meshes index: train + validation -------------------------
    # Checkpoint raw rows per split so a network stall resumes, not restarts.
    counts = info_counts("ccore/ThreeJS-3D-GLB-Assets", "meshes")
    assets = []
    skipped_rows = []  # (split, row_idx) poisoned rows, patched below
    for split in ("train", "validation"):
        ckpt = os.path.join(DATA, f"_raw_meshes_{split}.jsonl")
        skipped_path = os.path.join(DATA, f"_skipped_meshes_{split}.txt")
        resume = None
        if os.path.exists(ckpt):
            resume = load_jsonl(ckpt)
            print(f"Resuming meshes/{split} from checkpoint ({len(resume)} rows)")
        print(f"Fetching meshes/{split} (total {counts[split]}) ...")
        rows, skipped = fetch_rows(
            "ccore/ThreeJS-3D-GLB-Assets", "meshes", split,
            resume_from=resume, checkpoint_path=ckpt,
            skipped_path=skipped_path, total=counts[split])
        print(f"  got {len(rows)} rows, skipped poisoned rows: {skipped}")
        skipped_rows.extend((split, s) for s in skipped)
        for r in rows:
            row = r["row"]
            mesh = row.get("mesh") or {}
            assets.append({
                "id": row.get("id"),
                "title": row.get("title"),
                "domain": row.get("domain"),
                "split": split,
                "row_idx": r.get("row_idx"),
                "size_bytes": mesh.get("size_bytes"),
                "glb_url": mesh.get("src"),  # signed cached-assets URL, expires
                "hf_dataset_url": "https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets",
            })
    assets.sort(key=lambda a: (a["id"] or ""))
    # Patch poisoned rows: the conversations config shares row order, so
    # the same offset there yields id/title/domain. The mesh itself is
    # unservable via the datasets-server API (server-side post-processing
    # failure); the entry is kept so the count stays honest, with no URL.
    if skipped_rows:
        print(f"Patching {len(skipped_rows)} poisoned mesh rows from "
              "conversations config (id/title/domain only, no GLB URL) ...")
        for split, row_idx in skipped_rows:
            try:
                conv = fetch_rows("ccore/ThreeJS-3D-GLB-Assets",
                                  "conversations", split,
                                  limit=row_idx + 1, total=row_idx + 1)[0]
                crow = [r for r in conv if r.get("row_idx") == row_idx]
                if crow:
                    row = crow[0]["row"]
                    assets.append({
                        "id": row.get("id"),
                        "title": row.get("title"),
                        "domain": row.get("domain"),
                        "split": split,
                        "row_idx": row_idx,
                        "size_bytes": None,
                        "glb_url": None,
                        "hf_dataset_url": "https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets",
                        "mesh_unavailable_via_api": True,
                    })
                    print(f"  patched row {row_idx}: {row.get('id')} "
                          f"'{row.get('title')}' (no GLB URL)")
            except Exception as e:
                print(f"  WARNING: could not patch row {row_idx}: {e}",
                      file=sys.stderr)
        assets.sort(key=lambda a: (a["id"] or ""))
    index = {
        "dataset": "ccore/ThreeJS-3D-GLB-Assets",
        "config": "meshes",
        "fetched_via": "https://datasets-server.huggingface.co/rows",
        "fetched_at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "count": len(assets),
        "expected_count": 3918,
        "note": ("glb_url values are signed cached-assets URLs captured at "
                 "fetch time; they expire. Re-run this script (or one /rows "
                 "call for the row) to re-resolve a fresh URL. Rows flagged "
                 "mesh_unavailable_via_api could not be served by the "
                 "datasets-server at fetch time (server-side post-processing "
                 "failure on that row); their id/title/domain come from the "
                 "conversations config, which shares row order. "
                 f"Poisoned rows skipped: {skipped_rows}."),
        "assets": assets,
    }
    with open(os.path.join(DATA, "glb_assets_index.json"), "w") as f:
        json.dump(index, f, indent=1)
    print(f"WROTE glb_assets_index.json: {len(assets)} assets "
          f"(expected 3918, match={len(assets) == 3918})")

    # ---- 2. RAG examples (sample, or full with --full) --------------------
    examples = []
    for ds, cfg, source in [
        ("ccore/ThreeJS-3D-GLB-Assets", "conversations", "glb-assets"),
        ("ccore/ThreeJS-3D-Scenes", "default", "scenes"),
    ]:
        limit = None if args.full else args.sample
        print(f"Fetching {source} conversations (limit={limit}) ...")
        rows, _ = fetch_rows(ds, cfg, "train", limit=limit)
        kept = 0
        for r in rows:
            row = r["row"]
            prompt, code = extract_messages(row)
            if not prompt or not code:
                continue
            examples.append({
                "source": source,
                "id": row.get("id"),
                "title": row.get("title"),
                "domain": row.get("domain"),
                "prompt": prompt,
                "code": code[:8000],  # cap: keep the file shippable
                "code_truncated": len(code) > 8000,
            })
            kept += 1
        print(f"  kept {kept} examples from {source}")
    rag = {
        "sources": [
            "ccore/ThreeJS-3D-GLB-Assets (config=conversations)",
            "ccore/ThreeJS-3D-Scenes (config=default)",
        ],
        "count": len(examples),
        "sampled": not args.full,
        "note": ("Sample only. Full conversation sets: 3,918 asset + 4,146 "
                 "scene rows; fetch with --full or from the parquet files "
                 "under data/ in each dataset repo."),
        "examples": examples,
    }
    with open(os.path.join(DATA, "rag_examples.json"), "w") as f:
        json.dump(rag, f, indent=1)
    print(f"WROTE rag_examples.json: {len(examples)} examples")
    print("DONE")


if __name__ == "__main__":
    main()
