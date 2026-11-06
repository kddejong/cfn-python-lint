"""
Run the decode differential across the whole fixture corpus.

Python decode is the oracle. Differences are bucketed by kind so a systematic
problem (an off-by-one, a missing node type) reads as one bucket rather than
thousands of lines.
"""

from __future__ import annotations

import glob
import re
import sys
import warnings
from collections import Counter

from compare import canonical, diff, load

from cfnlint import _cfn_lint_rs as cfn_decode_rs

warnings.filterwarnings("ignore")


def corpus() -> list[str]:
    files = sorted(
        glob.glob("test/fixtures/templates/**/*.yaml", recursive=True)
        + glob.glob("test/fixtures/templates/**/*.json", recursive=True)
    )
    return [f for f in files if "limit_size" not in f]


def bucket(line: str) -> str:
    """Collapse a diff line into a comparable kind."""
    kind = line.split()[0]
    if kind in ("TYPE", "VALUE"):
        m = re.search(r"'(\w+)' -> '(\w+)'", line)
        if m:
            return f"{kind} {m.group(1)}->{m.group(2)}"
        m = re.search(r"(\S+) -> (\S+)$", line)
        return f"{kind} {m.group(1)}->{m.group(2)}" if m else kind
    if kind in ("START", "END"):
        return f"{kind} position"
    if kind in ("MISSING", "EXTRA"):
        m = re.search(r"\((?:baseline had|candidate has) (\w+)\)", line)
        return f"{kind} {m.group(1)}" if m else kind
    return kind


def main() -> int:
    files = corpus()
    stats: Counter = Counter()
    kinds: Counter = Counter()
    examples: dict[str, str] = {}
    clean: list[str] = []
    dirty: dict[str, int] = {}

    for f in files:
        src = open(f, encoding="utf-8", errors="replace").read()
        try:
            py = load(f)
        except Exception:
            stats["python_decode_failed"] += 1
            continue
        try:
            rs = cfn_decode_rs.parse(src, f.endswith(".json"))
        except Exception as e:
            stats["rust_decode_failed"] += 1
            k = f"rust parse error: {str(e)[:60]}"
            kinds[k] += 1
            examples.setdefault(k, f)
            continue
        stats["compared"] += 1
        d = diff(list(canonical(py)), list(canonical(rs)), limit=400)
        if not d:
            stats["identical"] += 1
            clean.append(f)
            continue
        dirty[f] = len(d)
        for line in d:
            k = bucket(line)
            kinds[k] += 1
            examples.setdefault(k, f"{f}: {line}")

    print(f"templates            {len(files)}")
    print(f"  compared           {stats['compared']}")
    print(f"  IDENTICAL          {stats['identical']}")
    print(f"  differing          {len(dirty)}")
    print(f"  python decode fail {stats['python_decode_failed']}")
    print(f"  rust decode fail   {stats['rust_decode_failed']}")
    if stats["compared"]:
        print(
            f"\nparity: {100 * stats['identical'] / stats['compared']:.1f}% "
            f"of comparable templates match exactly"
        )

    print(f"\ndifference kinds ({sum(kinds.values())} total):")
    for k, v in kinds.most_common(18):
        print(f"  {v:7d}  {k}")
        print(f"           e.g. {examples[k][:130]}")

    if dirty and "-v" in sys.argv:
        print("\nworst templates:")
        for f, n in sorted(dirty.items(), key=lambda kv: -kv[1])[:10]:
            print(f"  {n:5d} diffs  {f}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
