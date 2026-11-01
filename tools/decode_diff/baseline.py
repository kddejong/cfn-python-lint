"""
Record the Python decode baseline for the fixture corpus, and verify it is a
valid oracle (decode is deterministic run to run).

    baseline.py build    write baseline.jsonl + report mark coverage
    baseline.py verify   re-decode everything and diff against the baseline
"""

from __future__ import annotations

import glob
import json
import os
import sys
import warnings
from collections import Counter

from compare import canonical, diff, load

warnings.filterwarnings("ignore")

OUT = os.path.join(os.path.dirname(__file__), "baseline.jsonl")


def corpus() -> list[str]:
    # yaml AND json — a yaml-only glob silently drops the condition-heavy
    # templates, which already bit the SAT harness once
    files = sorted(
        glob.glob("test/fixtures/templates/**/*.yaml", recursive=True)
        + glob.glob("test/fixtures/templates/**/*.json", recursive=True)
    )
    return [f for f in files if "limit_size" not in f]


def build() -> int:
    files = corpus()
    stats: Counter = Counter()
    marks: dict[str, list[int]] = {}
    with open(OUT, "w") as fh:
        for f in files:
            try:
                recs = [list(r) for r in canonical(load(f))]
            except Exception as e:
                stats["decode_failed"] += 1
                stats[f"err:{type(e).__name__}"] += 1
                continue
            stats["templates"] += 1
            stats["records"] += len(recs)
            for r in recs:
                slot = marks.setdefault(r[1], [0, 0])
                slot[0 if r[3] is not None else 1] += 1
            fh.write(
                json.dumps({"file": f, "records": recs}, separators=(",", ":")) + "\n"
            )

    marked = sum(v[0] for v in marks.values())
    bare = sum(v[1] for v in marks.values())
    print(f"templates   {stats['templates']}  (decode failed {stats['decode_failed']})")
    print(f"records     {stats['records']}")
    print(
        f"\nposition coverage: {marked} marked / {bare} bare "
        f"({100 * bare / max(1, marked + bare):.1f}% carry NO position today)"
    )
    print(f"\n{'node type':16s} {'marked':>9s} {'bare':>9s}")
    for t, (m, b) in sorted(marks.items(), key=lambda kv: -(kv[1][0] + kv[1][1])):
        flag = "  <-- gap" if b and not m else ""
        print(f"{t:16s} {m:9d} {b:9d}{flag}")
    for k, v in stats.items():
        if k.startswith("err:"):
            print(f"  {k} {v}")
    print(f"\nwrote {OUT}")
    return 0


def verify() -> int:
    if not os.path.exists(OUT):
        print("no baseline; run `build` first")
        return 1
    bad = 0
    n = 0
    for line in open(OUT):
        rec = json.loads(line)
        n += 1
        try:
            fresh = [list(r) for r in canonical(load(rec["file"]))]
        except Exception as e:
            print(f"  DECODE FAILED  {rec['file']}  {type(e).__name__}")
            bad += 1
            continue
        d = diff([tuple(r) for r in rec["records"]], [tuple(r) for r in fresh])
        if d:
            bad += 1
            print(f"  NONDETERMINISTIC  {rec['file']}")
            for line2 in d[:3]:
                print(f"      {line2}")
    print(
        f"\n{n - bad}/{n} templates re-decode identically"
        f"{'  — baseline is a valid oracle' if not bad else '  <-- PROBLEM'}"
    )
    return 1 if bad else 0


if __name__ == "__main__":
    cmd = sys.argv[1] if len(sys.argv) > 1 else "build"
    sys.exit(build() if cmd == "build" else verify())
