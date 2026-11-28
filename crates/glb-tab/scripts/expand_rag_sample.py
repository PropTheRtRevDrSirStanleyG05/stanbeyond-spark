#!/usr/bin/env python3
"""Expand the RAG example sample with STRATIFIED sampling (dataset 2 + 1).

Problem found 2026-11-28: rag_examples.json held 120 asset examples
taken from the FIRST 120 conversations rows — but the conversations
config is row-ordered by domain, so those 120 covered only 10 of the
40 asset domains. Retrieval (retrieve 2-3 similar examples per
prompt) would have nothing to return for the other 30 domains.

Fix: sample evenly across the whole train range. For each source,
60 pages of 5 rows at evenly spaced offsets across the split
(300 rows/source), keeping rows with a user prompt + assistant code.
A failed page is logged and skipped (a sample tolerates holes;
poisoned rows are recorded, not bisected). Same output schema as
before (code capped at 8000 chars), sampled=true.

Run in background; logs progress to stdout. Safe to re-run.
"""
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from fetch_datasets import (  # noqa: E402
    DATA, fetch_page, extract_messages, info_counts,
)

TARGET_PER_SOURCE = 300
PAGES_PER_SOURCE = 60
PAGE_LEN = 5


def stratified_sample(dataset, config, split, source):
    counts = info_counts(dataset, config)
    total = counts[split]
    print(f"  {source}: {dataset} [{config}] {split} total={total}", flush=True)
    offsets = sorted({min(int(i * total / PAGES_PER_SOURCE), total - PAGE_LEN)
                      for i in range(PAGES_PER_SOURCE)})
    examples = []
    failed_pages = []
    for off in offsets:
        try:
            batch = fetch_page(dataset, config, split, off, PAGE_LEN)
        except Exception as e:
            print(f"    SKIP page offset {off} ({source}): {e}", flush=True)
            failed_pages.append(off)
            continue
        for r in batch:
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
        time.sleep(0.2)
    print(f"  {source}: kept {len(examples)} examples, "
          f"failed pages: {failed_pages}", flush=True)
    return examples, failed_pages


def main():
    examples = []
    failed = {}
    for ds, cfg, source in [
        ("ccore/ThreeJS-3D-GLB-Assets", "conversations", "glb-assets"),
        ("ccore/ThreeJS-3D-Scenes", "default", "scenes"),
    ]:
        print(f"Sampling {source} conversations ...", flush=True)
        ex, bad = stratified_sample(ds, cfg, "train", source)
        examples.extend(ex)
        failed[source] = bad
    import collections
    cov = {s: len({e["domain"] for e in examples if e["source"] == s})
           for s in ("glb-assets", "scenes")}
    print(f"Domain coverage: {cov} (assets should be 40)", flush=True)
    rag = {
        "sources": [
            "ccore/ThreeJS-3D-GLB-Assets (config=conversations)",
            "ccore/ThreeJS-3D-Scenes (config=default)",
        ],
        "count": len(examples),
        "sampled": True,
        "note": ("Stratified sample (2026-11-28): 60 evenly spaced 5-row "
                 "pages per source across the full train range, so all 40 "
                 "asset domains are covered — the previous 120+120 sample "
                 "took the first rows only and covered just 10 asset "
                 "domains. Full conversation sets: 3,918 asset + 4,146 "
                 "scene rows; fetch with fetch_datasets.py --full or from "
                 "the parquet files under data/ in each dataset repo. "
                 f"Failed pages skipped: {failed}."),
        "examples": examples,
    }
    with open(os.path.join(DATA, "rag_examples.json"), "w") as f:
        json.dump(rag, f, indent=1)
    print(f"WROTE rag_examples.json: {len(examples)} examples, "
          f"coverage {cov}", flush=True)
    print("DONE", flush=True)


if __name__ == "__main__":
    main()
