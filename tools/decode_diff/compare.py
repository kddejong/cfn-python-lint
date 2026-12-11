"""
Decode-boundary differential test.

Canonicalises a decoded template into a flat, ordered record list — one entry
per node AND per mapping key — then diffs two of them. Flat beats nested here:
a mismatch reports the exact template path.

Records the Python type name, not just the value, so the f64-only gap (1.0
arriving as int) is caught rather than silently passing.

    dump     write the Python baseline for the corpus
    selftest prove the comparator catches what it must
    compare  diff a candidate against the baseline
"""

from __future__ import annotations

import json
from typing import Any, Iterator

KEY = "\x00key"
MERGE = "\x00merge"


def _pos(obj: Any) -> tuple[str | None, str | None]:
    sm = getattr(obj, "start_mark", None)
    em = getattr(obj, "end_mark", None)
    return (
        f"{sm.line}:{sm.column}" if sm is not None else None,
        f"{em.line}:{em.column}" if em is not None else None,
    )


def canonical(node: Any, path: str = "") -> Iterator[tuple]:
    """Flatten to (path, type_name, value, start, end), depth-first, in order."""
    tname = type(node).__name__
    start, end = _pos(node)

    if isinstance(node, dict):
        yield (path, tname, f"dict[{len(node)}]", start, end)
        # using_merge is load-bearing for duplicate-key detection
        if hasattr(node, "using_merge"):
            yield (path + MERGE, "bool", repr(bool(node.using_merge)), None, None)
        for k, v in node.items():
            kpath = f"{path}/{k}"
            kstart, kend = _pos(k)
            yield (kpath + KEY, type(k).__name__, str(k), kstart, kend)
            yield from canonical(v, kpath)
    elif isinstance(node, list):
        yield (path, tname, f"list[{len(node)}]", start, end)
        for i, v in enumerate(node):
            yield from canonical(v, f"{path}/{i}")
    else:
        # bool before int: bool is an int subclass
        yield (path, tname, repr(node), start, end)


def diff(a: list[tuple], b: list[tuple], limit: int = 25) -> list[str]:
    """Report differences between two canonical forms."""
    out: list[str] = []
    amap = {r[0]: r for r in a}
    bmap = {r[0]: r for r in b}

    for p in amap:
        if p not in bmap:
            out.append(f"MISSING  {p}  (baseline had {amap[p][1]})")
            if len(out) >= limit:
                return out
    for p in bmap:
        if p not in amap:
            out.append(f"EXTRA    {p}  (candidate has {bmap[p][1]})")
            if len(out) >= limit:
                return out
    for p, ra in amap.items():
        rb = bmap.get(p)
        if rb is None:
            continue
        for field, i in (("type", 1), ("value", 2), ("start", 3), ("end", 4)):
            if ra[i] != rb[i]:
                # a position difference reads very differently on a scalar
                # than on a container, so name the node it is about
                kind = f"  [{ra[1]}]" if field in ("start", "end") else ""
                out.append(f"{field.upper():8s} {p}  {ra[i]!r} -> {rb[i]!r}{kind}")
                if len(out) >= limit:
                    return out

    # order matters: a dict whose keys were reordered is not the same tree
    if [r[0] for r in a] != [r[0] for r in b] and not out:
        out.append("ORDER    node ordering differs with identical membership")
    return out


def load(path: str) -> Any:
    """Decode a template the way cfn-lint does."""
    from cfnlint.decode import cfn_json

    if path.endswith(".json"):
        return cfn_json.load(path)
    # cfn_yaml is native now, so the oracle is the frozen PyYAML loader
    import pyyaml_loader

    return pyyaml_loader.load(path)


def record(path: str) -> list[list]:
    return [list(r) for r in canonical(load(path))]


def mark_stats(recs: list) -> dict[str, int]:
    """How many nodes carry a position. Quantifies the gap step 1 closes."""
    s = {"total": 0, "with_marks": 0, "without_marks": 0}
    by_type: dict[str, list[int]] = {}
    for r in recs:
        s["total"] += 1
        has = r[3] is not None
        s["with_marks" if has else "without_marks"] += 1
        slot = by_type.setdefault(r[1], [0, 0])
        slot[0 if has else 1] += 1
    s_by = {k: f"{v[0]} marked / {v[1]} bare" for k, v in sorted(by_type.items())}
    return {**s, "by_type": s_by}  # type: ignore[dict-item]


def dump_json(recs: list) -> str:
    return json.dumps(recs, separators=(",", ":"))
