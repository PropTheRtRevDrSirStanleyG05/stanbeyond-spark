#!/usr/bin/env python3
"""Sample ccore/ThreeJS-3D-Scenes-v2 into data/rag_examples_scenes_v2.json.

Third RAG source for the GLB tab (approach 2), alongside the existing
rag_examples.json (300 glb-assets + 300 v1 scenes). Scenes-v2 is a
sibling dataset, NOT a replacement: 3,445 curated scene examples
across 50 domains (train 3,263 + validation 182), including 1,431
voxel scenes, with scene prompts, curated reasoning traces,
HTML/JavaScript responses and rendered references. MIT licence.

Same sampling as scripts/expand_rag_sample.py: 60 evenly spaced
5-row pages across the full train range (300 rows), keeping rows with
a user prompt + assistant code. Same output schema (code capped at
8,000 chars), source tag "scenes-v2". The reasoning traces in the
source rows are NOT sampled (the RagExample schema has no reasoning
field); the prompt + code are what the few-shot prompt needs.

Safe to re-run. Run in background; logs progress to stdout.
"""

import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from fetch_datasets import (  # noqa: E402
    DATA, fetch_page, extract_messages, info_counts,
)

DATASET = "ccore/ThreeJS-3D-Scenes-v2"
CONFIG = "default"
SOURCE = "scenes-v2"
TARGET_PAGES = 60
PAGE_LEN = 5


def stratified_sample(dataset, config, split, source):
    counts = info_counts(dataset, config)
    total = counts[split]
    print(f"  {source}: {dataset} [{config}] {split} total={total}", flush=True)
    offsets = sorted({min(int(i * total / TARGET_PAGES), total - PAGE_LEN)
                      for i in range(TARGET_PAGES)})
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
    examples, failed = stratified_sample(DATASET, CONFIG, "train", SOURCE)
    domains = sorted({e["domain"] for e in examples if e.get("domain")})
    print(f"Domain coverage: {len(domains)} domains: {domains}", flush=True)
    rag = {
        "sources": [
            "ccore/ThreeJS-3D-Scenes-v2 (config=default)",
        ],
        "count": len(examples),
        "sampled": True,
        "license": "MIT",
        "note": ("Stratified sample (2026-12-04): 60 evenly spaced 5-row "
                 "pages across the full train range (3,263 rows), so all 50 "
                 "domains are covered. Full dataset: 3,445 scenes "
                 "(train 3,263 + validation 182) across 50 domains, "
                 "including 1,431 voxel scenes, MIT. Source rows also "
                 "carry curated reasoning traces (messages[]."
                 "reasoning_content) and level/voxel fields, which are "
                 "NOT sampled — the RagExample schema carries prompt + "
                 "code only. Fetch the full set with fetch_datasets.py "
                 "--full (extended) or from the parquet files under "
                 "data/ in the dataset repo. "
                 f"Failed pages skipped: {failed}."),
        "examples": examples,
    }
    out = os.path.join(DATA, "rag_examples_scenes_v2.json")
    with open(out, "w") as f:
        json.dump(rag, f, indent=1)
    print(f"WROTE rag_examples_scenes_v2.json: {len(examples)} examples, "
          f"{len(domains)} domains", flush=True)
    print("DONE", flush=True)


if __name__ == "__main__":
    main()
