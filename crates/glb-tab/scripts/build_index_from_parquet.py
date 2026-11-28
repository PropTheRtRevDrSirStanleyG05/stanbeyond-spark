#!/usr/bin/env python3
"""Build the glb-tab asset index from the dataset parquet files.

Why parquet (not the /rows API)? The datasets-server /rows endpoint is
unusable for a full 3,918-row meshes pull in this VM:
  * 100-row pages take ~48s, 20-row pages ~30s, 5-row pages ~1-8s;
  * certain rows poison post-processing server-side (train row 437
    asset-000515 "Campfire" and row 1643 500 even at length=1), forcing
    slow bisection; a full API pull was projected at 60+ minutes.
The parquet files are the same data (same repo, same commit) and read
in seconds with column pruning (id/title/domain only — the 2 GB of GLB
bytes in the mesh column is never loaded).

Method:
  1. Download meshes/*.parquet from
     https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets/resolve/main/meshes/
     (train-00000..00009 + validation-00000) into --parquet-dir.
  2. Read id/title/domain with pyarrow (columns=[...]), in file order.
     File order == datasets-server row order (verified: row 0 is
     asset-000002 "Goblin", row 437 is asset-000515 "Campfire", and
     every API-fetched checkpoint row matches the parquet row at the
     same (split, row_idx) by id — asserted, not assumed).
  3. Merge the API checkpoint rows (data/_raw_meshes_*.jsonl, if any)
     for glb_url (signed, expiring) + size_bytes; rows without a
     checkpoint row get glb_url=None, size_bytes=None.
  4. Every asset gets a stable glb_resolve_url: the /rows API URL for
     its (split, row_idx), which re-resolves a fresh signed URL.
  5. Rows listed in data/_skipped_meshes_*.txt (server-poisoned) are
     flagged mesh_unavailable_via_api=true.
  6. RAG examples still come from the /rows API (conversations are
     small text pages, fast) via fetch_datasets.py helpers.
  7. Writes data/glb_assets_index.json + data/rag_examples.json, then
     deletes the parquet dir unless --keep-parquet is given.

Usage:
  python3 scripts/build_index_from_parquet.py [--parquet-dir DIR]
                                              [--keep-parquet]
                                              [--sample N]
"""
import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from fetch_datasets import (  # noqa: E402
    DATA, fetch_rows, extract_messages, info_counts,
)

HF = "https://huggingface.co/datasets/ccore/ThreeJS-3D-GLB-Assets"
BASE = "https://datasets-server.huggingface.co"
PARQUET_FILES = {
    "train": [f"train-0000{i}.parquet" for i in range(10)],
    "validation": ["validation-00000.parquet"],
}


def load_checkpoint(split):
    path = os.path.join(DATA, f"_raw_meshes_{split}.jsonl")
    rows = {}
    if os.path.exists(path):
        with open(path) as f:
            for line in f:
                line = line.strip()
                if line:
                    r = json.loads(line)
                    rows[r["row_idx"]] = r["row"]
    return rows


def load_skipped(split):
    path = os.path.join(DATA, f"_skipped_meshes_{split}.txt")
    if not os.path.exists(path):
        return set()
    with open(path) as f:
        return {int(l.strip()) for l in f if l.strip()}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--parquet-dir", default="/tmp/glb-parquet")
    ap.add_argument("--keep-parquet", action="store_true")
    ap.add_argument("--sample", type=int, default=120)
    args = ap.parse_args()

    import pyarrow.parquet as pq

    print("Authoritative counts (/info):")
    print("  meshes:", info_counts("ccore/ThreeJS-3D-GLB-Assets", "meshes"))

    assets = []
    for split in ("train", "validation"):
        ckpt = load_checkpoint(split)
        skipped = load_skipped(split)
        row_idx = 0
        for fname in PARQUET_FILES[split]:
            path = os.path.join(args.parquet_dir, fname)
            if not os.path.exists(path):
                print(f"  MISSING {path} — download it first (see module docstring)",
                      file=sys.stderr)
                sys.exit(2)
            table = pq.read_table(path, columns=["id", "title", "domain"])
            print(f"  {fname}: {table.num_rows} rows")
            for row in table.to_pylist():
                api = ckpt.get(row_idx)
                if api is not None:
                    # Cross-check: API row and parquet row must agree.
                    assert api["id"] == row["id"], (
                        f"id mismatch at {split}/{row_idx}: "
                        f"API {api['id']} vs parquet {row['id']}")
                    mesh = api.get("mesh") or {}
                    glb_url = mesh.get("src")
                    size_bytes = mesh.get("size_bytes")
                else:
                    glb_url = None
                    size_bytes = None
                assets.append({
                    "id": row["id"],
                    "title": row["title"],
                    "domain": row["domain"],
                    "split": split,
                    "row_idx": row_idx,
                    "size_bytes": size_bytes,
                    "glb_url": glb_url,
                    "glb_resolve_url": (
                        f"{BASE}/rows?dataset=ccore/ThreeJS-3D-GLB-Assets"
                        f"&config=meshes&split={split}"
                        f"&offset={row_idx}&length=1"),
                    "hf_dataset_url": HF,
                    **({"mesh_unavailable_via_api": True}
                       if row_idx in skipped else {}),
                })
                row_idx += 1
        print(f"  {split}: {row_idx} rows "
              f"({len(ckpt)} with captured API URLs, "
              f"{len(skipped)} server-poisoned: {sorted(skipped)})")

    assets.sort(key=lambda a: (a["id"] or ""))
    poisoned = [(a["split"], a["row_idx"]) for a in assets
                if a.get("mesh_unavailable_via_api")]
    index = {
        "dataset": "ccore/ThreeJS-3D-GLB-Assets",
        "config": "meshes",
        "fetched_via": ("parquet meshes/*.parquet (pyarrow, id/title/domain) "
                        "+ datasets-server /rows checkpoint for URLs"),
        "fetched_at": __import__("time").strftime("%Y-%m-%dT%H:%M:%SZ",
                                                  __import__("time").gmtime()),
        "count": len(assets),
        "expected_count": 3918,
        "note": ("Built from parquet (authoritative row order, verified "
                 "against the API checkpoint row-by-row by id). glb_url "
                 "values are signed cached-assets URLs captured at fetch "
                 "time; they expire — re-resolve via glb_resolve_url (the "
                 "stable /rows URL for that row) or re-run the fetch "
                 "script. Rows flagged mesh_unavailable_via_api could not "
                 "be served by the datasets-server at fetch time "
                 "(server-side post-processing failure on that row); their "
                 "GLB bytes still exist in the parquet mesh column. "
                 f"Poisoned rows: {poisoned}."),
        "assets": assets,
    }
    with open(os.path.join(DATA, "glb_assets_index.json"), "w") as f:
        json.dump(index, f, indent=1)
    print(f"WROTE glb_assets_index.json: {len(assets)} assets "
          f"(expected 3918, match={len(assets) == 3918})")

    # ---- RAG examples via the /rows API (small text pages, fast) -------
    examples = []
    for ds, cfg, source in [
        ("ccore/ThreeJS-3D-GLB-Assets", "conversations", "glb-assets"),
        ("ccore/ThreeJS-3D-Scenes", "default", "scenes"),
    ]:
        print(f"Fetching {source} conversations (limit={args.sample}) ...")
        rows, _ = fetch_rows(ds, cfg, "train", limit=args.sample)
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
                "code": code[:8000],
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
        "sampled": True,
        "note": ("Sample only. Full conversation sets: 3,918 asset + 4,146 "
                 "scene rows; fetch with fetch_datasets.py --full or from "
                 "the parquet files under data/ in each dataset repo."),
        "examples": examples,
    }
    with open(os.path.join(DATA, "rag_examples.json"), "w") as f:
        json.dump(rag, f, indent=1)
    print(f"WROTE rag_examples.json: {len(examples)} examples")

    if not args.keep_parquet:
        import shutil
        shutil.rmtree(args.parquet_dir, ignore_errors=True)
        print(f"Removed parquet dir {args.parquet_dir}")
    print("DONE")


if __name__ == "__main__":
    main()
