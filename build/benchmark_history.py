"""Measure context construction with 1000 synthetic attachments, never a real chat."""
import argparse
import importlib.util
import json
import os
from pathlib import Path
import statistics
import sys
import tempfile
import time


def main():
    root = Path(__file__).resolve().parents[1]
    sys.path.insert(0, str(root))
    p = argparse.ArgumentParser()
    p.add_argument("--source", type=Path, default=root / "hub_server.py")
    p.add_argument("--output", type=Path, required=True)
    args = p.parse_args()
    # Import starts the hub's background file flusher, but never its HTTP server.
    with tempfile.TemporaryDirectory(prefix="blackfox-history-") as tmp:
        os.environ["BLACKFOX_DATA"] = tmp
        spec = importlib.util.spec_from_file_location("bench_hub", args.source)
        hs = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(hs)
        thread = hs.threads.create(owner_id="synthetic")
        for i in range(1000):
            fid = f"synthetic{i}"
            (hs.FILES.root / f"{fid}.txt").write_text("test data " * 600, encoding="utf-8")
            hs.FILES.index[fid] = {"id": fid, "kind": "text", "name": fid, "ext": ".txt"}
            thread["messages"].extend([{"role": "user", "content": str(i), "files": [{"id": fid}]},
                                       {"role": "assistant", "content": "answer", "node_key": "test"}])
        reads = [0]
        original_text = hs.FILES.text
        def read(fid, limit=None):
            reads[0] += 1
            return original_text(fid, limit)
        hs.FILES.text = read
        durations = []
        for _ in range(20):
            start = time.perf_counter()
            history = hs.threads.history_for(thread["id"], "test", 8)
            durations.append((time.perf_counter() - start) * 1000)
        result = {"turns": 1000, "context_turns": 8, "iterations": 20, "file_reads_per_call": reads[0] // 20,
                  "p50_ms": round(statistics.median(durations), 3), "p95_ms": round(sorted(durations)[18], 3),
                  "output_messages": len(history), "output_sha256": __import__('hashlib').sha256(json.dumps(history).encode()).hexdigest()}
        hs.threads._dirty = False
        args.output.write_text(json.dumps(result, indent=2), encoding="utf-8")
        print(json.dumps(result))


if __name__ == "__main__":
    main()
