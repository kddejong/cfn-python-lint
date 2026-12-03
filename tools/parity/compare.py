"""
Diff a candidate (native) collection against the frozen oracle, and apply the
allow-list of differences we have decided to keep.

A Diff is a plain dict:
    scope    decode | findings | conditions
    kind     MISSING EXTRA TYPE VALUE START END ERROR MESSAGE RESULT
    file     template path
    path     template path of the node / finding position / query
    node     oracle node type (decode only)
    old,new  oracle and candidate values
    rule     rule id (findings only)

Strict fields (rule, start, end, path) decide whether a finding exists in both;
the message text is compared separately, only for findings that match strictly.
"""

from __future__ import annotations

import fnmatch
import gzip
import json
import re
from collections import Counter, defaultdict
from pathlib import Path
from typing import Callable

KEY = "\x00key"
MERGE = "\x00merge"


def read_gz(path: Path) -> list[dict]:
    with gzip.open(path, "rt", encoding="utf-8") as fh:
        return [json.loads(line) for line in fh if line.strip()]


# --------------------------------------------------------------- decode
def diff_decode(oracle: dict, cand: dict, limit: int = 2000) -> list[dict]:
    f = oracle["file"]
    base = {"scope": "decode", "file": f}
    if ("error" in oracle) != ("error" in cand) or oracle.get("error") != cand.get(
        "error"
    ):
        return [
            {
                **base,
                "kind": "ERROR",
                "path": "",
                "node": "",
                "old": oracle.get("error", "decoded"),
                "new": cand.get("error", "decoded"),
            }
        ]
    if "error" in oracle:
        return []
    a = {r[0]: r for r in oracle["records"]}
    b = {r[0]: r for r in cand["records"]}
    out: list[dict] = []
    for p, r in a.items():
        if p not in b:
            out.append(
                {
                    **base,
                    "kind": "MISSING",
                    "path": p,
                    "node": r[1],
                    "old": r[2],
                    "new": None,
                }
            )
    for p, r in b.items():
        if p not in a:
            out.append(
                {
                    **base,
                    "kind": "EXTRA",
                    "path": p,
                    "node": r[1],
                    "old": None,
                    "new": r[2],
                }
            )
    for p, ra in a.items():
        rb = b.get(p)
        if rb is None:
            continue
        for kind, i in (("TYPE", 1), ("VALUE", 2), ("START", 3), ("END", 4)):
            if ra[i] != rb[i]:
                out.append(
                    {
                        **base,
                        "kind": kind,
                        "path": p,
                        "node": ra[1],
                        "old": ra[i],
                        "new": rb[i],
                    }
                )
    if not out and [r[0] for r in oracle["records"]] != [r[0] for r in cand["records"]]:
        out.append(
            {**base, "kind": "ORDER", "path": "", "node": "", "old": None, "new": None}
        )
    return out[:limit]


# ------------------------------------------------------------- findings
def _fkey(r: dict) -> tuple:
    return (r["rule"], r["start"], r["end"], r["path"])


def diff_findings(oracle: list[dict], cand: list[dict]) -> list[dict]:
    out: list[dict] = []
    by_file: dict[str, tuple[list, list]] = defaultdict(lambda: ([], []))
    for r in oracle:
        by_file[r["file"]][0].append(r)
    for r in cand:
        by_file[r["file"]][1].append(r)
    for f, (o, c) in sorted(by_file.items()):
        om: dict[tuple, list[str]] = defaultdict(list)
        cm: dict[tuple, list[str]] = defaultdict(list)
        for r in o:
            om[_fkey(r)].append(r["message"])
        for r in c:
            cm[_fkey(r)].append(r["message"])
        for k in sorted(set(om) | set(cm), key=str):
            rule, start, end, path = k
            base = {
                "scope": "findings",
                "file": f,
                "rule": rule,
                "path": f"{start}-{end} {path}",
                "node": "",
            }
            n_o, n_c = len(om.get(k, [])), len(cm.get(k, []))
            for _ in range(max(0, n_o - n_c)):
                out.append({**base, "kind": "MISSING", "old": om[k][0], "new": None})
            for _ in range(max(0, n_c - n_o)):
                out.append({**base, "kind": "EXTRA", "old": None, "new": cm[k][0]})
            if n_o and n_c:
                mo, mc = Counter(om[k]), Counter(cm[k])
                if mo != mc:
                    old = sorted((mo - mc).elements())
                    new = sorted((mc - mo).elements())
                    # pair them one to one so each message change is one diff
                    for i in range(max(len(old), len(new))):
                        out.append(
                            {
                                **base,
                                "kind": "MESSAGE",
                                "old": old[i] if i < len(old) else None,
                                "new": new[i] if i < len(new) else None,
                            }
                        )
    return out


# ----------------------------------------------------------- conditions
def _qkey(q: dict) -> str:
    return json.dumps([q["file"], q["kind"], q["args"]], sort_keys=True)


def diff_conditions(oracle: list[dict], cand: list[dict]) -> list[dict]:
    a = {_qkey(q): q for q in oracle}
    b = {_qkey(q): q for q in cand}
    out = []
    for k in sorted(set(a) | set(b)):
        qa, qb = a.get(k), b.get(k)
        q = qa or qb
        assert q is not None
        base = {
            "scope": "conditions",
            "file": q["file"],
            "node": q["kind"],
            "path": json.dumps(q["args"]),
        }
        if qa is None:
            assert qb is not None
            out.append({**base, "kind": "EXTRA", "old": None, "new": qb["result"]})
        elif qb is None:
            out.append({**base, "kind": "MISSING", "old": qa["result"], "new": None})
        elif qa["result"] != qb["result"]:
            out.append(
                {**base, "kind": "RESULT", "old": qa["result"], "new": qb["result"]}
            )
    return out


# ------------------------------------------------------------ allow-list
def _line(d: dict) -> str:
    return f"{d['kind']} {d['path']} {d['old']!r} -> {d['new']!r}"


def _anagram(d: dict) -> bool:
    """Same characters, different order: a Python set printed in a different
    iteration order (the text embeds a set; order is not defined)."""
    o, n = d.get("old"), d.get("new")
    return isinstance(o, str) and isinstance(n, str) and sorted(o) == sorted(n)


def _end_crosses_line(d: dict) -> bool:
    """The oracle (PyYAML) ends a value at the NEXT token, so its end is on a
    later line than the value's text. Only a cross-line difference qualifies; a
    difference on the same line is something else and stays visible."""
    if d["kind"] != "END" or KEY in d["path"] or MERGE in d["path"]:
        return False
    m = (
        re.fullmatch(r"(\d+):(\d+)", str(d["old"])),
        re.fullmatch(r"(\d+):(\d+)", str(d["new"])),
    )
    if m[0] is None or m[1] is None:
        return False
    return int(m[0].group(1)) > int(m[1].group(1))


def _end_delta(d: dict) -> int | None:
    """Native end column minus oracle end column when both ends are on the same
    line, else None."""
    if d["kind"] != "END" or KEY in d["path"] or MERGE in d["path"]:
        return None
    m = (
        re.fullmatch(r"(\d+):(\d+)", str(d["old"])),
        re.fullmatch(r"(\d+):(\d+)", str(d["new"])),
    )
    if m[0] is None or m[1] is None or m[0].group(1) != m[1].group(1):
        return None
    return int(m[1].group(2)) - int(m[0].group(2))


def _end_same_line_shorter(d: dict) -> bool:
    """The native end is on the same line but short of the oracle's: the native
    end is the start plus the DECODED length, which is less than the source
    length when the text has escapes."""
    delta = _end_delta(d)
    return delta is not None and delta < 0


def _end_same_line_within_one(d: dict) -> bool:
    """The native end is on the same line and one column off the oracle's."""
    return _end_delta(d) in (-1, 1)


CHECKS: dict[str, Callable[[dict], bool]] = {
    "message_is_reordering": _anagram,
    "end_crosses_line": _end_crosses_line,
    "end_same_line_shorter": _end_same_line_shorter,
    "end_same_line_within_one": _end_same_line_within_one,
}


def _matches(entry: dict, d: dict) -> bool:
    if entry["scope"] != d["scope"]:
        return False
    for k in ("kind", "rule", "node"):
        if k in entry:
            want = entry[k] if isinstance(entry[k], list) else [entry[k]]
            if d.get(k) not in want:
                return False
    if "file" in entry and not fnmatch.fnmatch(d["file"], entry["file"]):
        return False
    if "pattern" in entry and not re.search(entry["pattern"], _line(d), re.S):
        return False
    if "check" in entry and not CHECKS[entry["check"]](d):
        return False
    return True


def classify(diffs: list[dict], allow: list[dict]) -> tuple[list[dict], Counter]:
    """-> (unexplained diffs, accepted counts by entry id). First match wins."""
    unexplained: list[dict] = []
    accepted: Counter = Counter()
    for d in diffs:
        for e in allow:
            if _matches(e, d):
                accepted[e["id"]] += 1
                break
        else:
            unexplained.append(d)
    return unexplained, accepted


def summarize(unexplained: list[dict], n: int = 3) -> str:
    kinds: dict[str, list[dict]] = defaultdict(list)
    for d in unexplained:
        kinds[f"{d['scope']} {d['kind']} {d['node'] or d.get('rule', '')}"].append(d)
    lines = []
    for k, v in sorted(kinds.items(), key=lambda kv: -len(kv[1])):
        lines.append(f"{len(v):6d}  {k}")
        for d in v[:n]:
            lines.append(f"          {d['file']}: {_line(d)[:160]}")
    return "\n".join(lines)
