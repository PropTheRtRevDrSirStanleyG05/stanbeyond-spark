#!/usr/bin/env python3
"""Resume the meshes /rows fetch (dataset 1) and merge into the index.

Resumes from the existing checkpoints (data/_raw_meshes_train.jsonl,
1,849 rows) — never restarts from scratch — fetches the remaining
meshes/train rows to 3,501 plus the whole meshes/validation split
(417 rows, no checkpoint yet), then merges the new checkpoint rows
into data/glb_assets_index.json, filling glb_url/size_bytes where
they were None. The parquet-built index (glb_resolve_url per row,
3,918 assets) is PRESERVED — only URL/size fields are filled and the
note/fetched_at updated. Poisoned rows are recorded in the
_skipped_meshes_*.txt files by fetch_datasets.fetch_rows (bisection).

Run in background; logs progress to stdout. Safe to re-run: resume
logic skips already-covered rows.
"""
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from fetch_datasets import DATA, fetch_rows, info_counts, load_jsonl  # noqa: E402

DS = "ccore/ThreeJS-3D-GLB-Assets"


def main():
    counts = info_counts(DS, "meshes")
    print(f"Authoritative meshes counts: {counts}", flush=True)
    ckpt_rows = {}
    for split in ("train", "validation"):
        ckpt = os.path.join(DATA, f"_raw_meshes_{split}.jsonl")
        skipped_path = os.path.join(DATA, f"_skipped_meshes_{split}.txt")
        resume = None
        if os.path.exists(ckpt):
            resume = load_jsonl(ckpt)
            print(f"Resuming meshes/{split} from checkpoint ({len(resume)} rows)",
                  flush=True)
        else:
            print(f"meshes/{split}: no checkpoint, fetching fresh "
                  f"(total {counts[split]})", flush=True)
        rows, skipped = fetch_rows(
            DS, "meshes", split, resume_from=resume,
            checkpoint_path=ckpt, skipped_path=skipped_path,
            total=counts[split])
        print(f"  meshes/{split}: got {len(rows)} rows, "
              f"skipped poisoned: {skipped}", flush=True)
        for r in rows:
            ckpt_rows[(split, r.get("row_idx"))] = r["row"]

    # ---- Merge into the parquet-built index, preserving its fields ----
    idx_path = os.path.join(DATA, "glb_assets_index.json")
    with open(idx_path) as f:
        index = json.load(f)
    before = sum(1 for a in index["assets"] if a.get("glb_url"))
    filled = 0
    for a in index["assets"]:
        key = (a["split"], a["row_idx"])
        if key in ckpt_rows and not a.get("glb_url"):
            mesh = ckpt_rows[key].get("mesh") or {}
            if mesh.get("src"):
                a["glb_url"] = mesh["src"]
                a["size_bytes"] = mesh.get("size_bytes")
                filled += 1
    after = sum(1 for a in index["assets"] if a.get("glb_url"))
    poisoned = [(a["split"], a["row_idx"]) for a in index["assets"]
                if a.get("mesh_unavailable_via_api")]
    index["fetched_at"] = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    index["note"] = (index.get("note", "") +
                     f" Resumed /rows fetch 2026-11-28: filled {filled} "
                     f"more glb_urls (now {after}/3918 with live URLs). "
                     f"Poisoned rows: {poisoned}.")
    with open(idx_path, "w") as f:
        json.dump(index, f, indent=1)
    print(f"MERGED: glb_url coverage {before} -> {after} / 3918 "
          f"(filled {filled}); index count {index['count']} "
          f"(expected {index['expected_count']})", flush=True)
    print("DONE", flush=True)


if __name__ == "__main__":
    main()
