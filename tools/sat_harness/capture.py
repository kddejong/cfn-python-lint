"""
Capture every CNF formula cfn-lint's conditions engine solves, plus sympy's
answer, as a language-neutral corpus.

Why this first: sympy's EncodedCNF.data is already DIMACS (a list of sets of
signed 1-based ints), so the captured corpus can be replayed against ANY
solver -- the Rust one with no Python involved at all -- and sympy's recorded
answer is the oracle. Build the oracle before the implementation.

Usage:
    python tools/sat_harness/capture.py [--limit N] [--out corpus.jsonl]
"""

from __future__ import annotations

import argparse
import glob
import hashlib
import json
import os
import sys
import warnings
from collections import Counter

import cfnlint.api as api
import cfnlint.conditions.conditions as cond_mod

warnings.filterwarnings("ignore")

_real_satisfiable = cond_mod.satisfiable  # type: ignore[attr-defined]

# digest -> record, so identical formulas collapse
_corpus: dict[str, dict] = {}
_stats: Counter = Counter()


def _normalize(cnf) -> tuple[list[list[int]], int]:
    """EncodedCNF -> (sorted clause list, var count). Sorted so the digest is
    stable across runs and set-iteration order."""
    clauses = sorted(sorted(int(x) for x in clause) for clause in cnf.data)
    nvars = max((abs(x) for clause in clauses for x in clause), default=0)
    return clauses, nvars


def _recording_satisfiable(cnf, *args, **kwargs):
    result = _real_satisfiable(cnf, *args, **kwargs)
    try:
        clauses, nvars = _normalize(cnf)
        digest = hashlib.sha1(
            json.dumps(clauses, separators=(",", ":")).encode()
        ).hexdigest()
        _stats["calls"] += 1
        if digest in _corpus:
            _corpus[digest]["seen"] += 1
        else:
            _corpus[digest] = {
                "digest": digest,
                "clauses": clauses,
                "nvars": nvars,
                "sat": bool(result),
                "seen": 1,
            }
    except Exception as e:  # never break the lint because capture failed
        _stats["capture_errors"] += 1
        _stats[f"err:{type(e).__name__}"] += 1
    return result


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--limit", type=int, default=0, help="max templates (0 = all)")
    ap.add_argument("--out", default="tools/sat_harness/corpus.jsonl")
    ap.add_argument("--glob", default="test/fixtures/templates/**/*.yaml")
    args = ap.parse_args()

    cond_mod.satisfiable = _recording_satisfiable  # type: ignore[attr-defined]

    files = sorted(glob.glob(args.glob, recursive=True))
    files = [f for f in files if "limit_size" not in f]
    if args.limit:
        files = files[: args.limit]

    for i, f in enumerate(files, 1):
        try:
            api.lint_all(open(f, encoding="utf-8").read())
            _stats["templates_ok"] += 1
        except Exception:
            _stats["templates_failed"] += 1
        if i % 50 == 0:
            print(
                f"  {i}/{len(files)} templates, {len(_corpus)} unique formulas",
                file=sys.stderr,
            )

    os.makedirs(os.path.dirname(args.out), exist_ok=True)
    with open(args.out, "w") as fh:
        for rec in sorted(_corpus.values(), key=lambda r: (-r["seen"], r["digest"])):
            fh.write(json.dumps(rec, separators=(",", ":")) + "\n")

    # ---- report ----
    recs = list(_corpus.values())
    sizes = sorted(len(r["clauses"]) for r in recs)
    nvars = sorted(r["nvars"] for r in recs)

    def pct(xs, p):
        return xs[min(len(xs) - 1, int(len(xs) * p))] if xs else 0

    print(
        f"\ntemplates linted      {_stats['templates_ok']}"
        f"  (failed {_stats['templates_failed']})"
    )
    print(f"solver calls          {_stats['calls']}")
    print(f"unique formulas       {len(recs)}")
    if recs:
        print(
            f"  SAT / UNSAT         {sum(r['sat'] for r in recs)} / "
            f"{sum(not r['sat'] for r in recs)}"
        )
        print(
            f"  clauses  min/p50/p95/max  "
            f"{sizes[0]}/{pct(sizes, 0.5)}/{pct(sizes, 0.95)}/{sizes[-1]}"
        )
        print(
            f"  vars     min/p50/p95/max  "
            f"{nvars[0]}/{pct(nvars, 0.5)}/{pct(nvars, 0.95)}/{nvars[-1]}"
        )
    if _stats["capture_errors"]:
        print(f"capture errors        {_stats['capture_errors']}")
        for k, v in _stats.items():
            if k.startswith("err:"):
                print(f"  {k}  {v}")
    print(f"\nwrote {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
