"""
Run the decode differential across the whole fixture corpus.

Python decode is the oracle. Differences are bucketed by kind so a systematic
problem (an off-by-one, a missing node type) reads as one bucket rather than
thousands of lines.

A difference we have decided to keep is classified instead of counted, so the
unexplained total is the number that should trend to zero.
"""

from __future__ import annotations

import glob
import re
import sys
import warnings
from collections import Counter

from compare import KEY, MERGE, canonical, diff, load

from cfnlint import _cfn_lint_rs as cfn_decode_rs

warnings.filterwarnings("ignore")


def corpus() -> list[str]:
    files = sorted(
        glob.glob("test/fixtures/templates/**/*.yaml", recursive=True)
        + glob.glob("test/fixtures/templates/**/*.json", recursive=True)
    )
    return [f for f in files if "limit_size" not in f]


# Differences we mean to have. Each is a (name, predicate) that must match the
# shape of the difference, not the template it appeared in, so a new instance of
# an accepted difference is accepted and anything else still reports.
def _value_end_at_text(line: str) -> bool:
    """We end a value at its text; PyYAML ends it at the next token.

    Kept on purpose: the text end is the one an editor can underline. It
    reaches no output, because cfn-lint takes a position from the mapping KEY
    and key ends agree exactly.

    Only a difference that crosses a line qualifies. PyYAML reaching the next
    token means passing a newline, so a difference on the SAME line is
    something else -- an end computed from a value whose escapes make it
    shorter than its source -- and has to stay visible.
    """
    if not line.startswith("END") or KEY in line or MERGE in line:
        return False
    m = re.search(r"'(\d+):(\d+)' -> '(\d+):(\d+)'", line)
    if not m:
        return False
    pl, pc, rl, rc = (int(g) for g in m.groups())
    return pl > rl


def _yaml_timestamp(line: str) -> bool:
    """We keep an unquoted date as the text it was written as.

    YAML 1.1 resolves 2010-09-09 to a date, so PyYAML hands back a
    datetime.date with no marks at all. CloudFormation reads a template value
    as text, and ours keeps both the text and its position. Checked to change
    no output: an unquoted AWSTemplateFormatVersion, a policy Version and a
    date-valued tag all lint identically either way.
    """
    if re.search(r"\[(?:date|datetime)\]", line):
        return True
    retyped = re.search(r"'(?:date|datetime)' -> 'str_node'", line)
    if line.startswith("TYPE") and retyped:
        return True
    return line.startswith("VALUE") and "datetime.date" in line


def impossible_marks(records: list[tuple], text: str) -> set[str]:
    """Paths where the baseline's own mark cannot be right.

    Judged without reference to ours: an end before its own start, a negative
    column, or a column past the end of the line it names. cfn_json produces
    all three, from the line arithmetic in get_beg_end_mark, and every mark it
    disagrees with us about is one of them.
    """
    lines = text.split("\n")
    broken = set()
    for path, _type, _value, start, end in records:
        if start is None or end is None:
            continue
        sl, sc = (int(v) for v in start.split(":"))
        el, ec = (int(v) for v in end.split(":"))
        if sc < 0 or ec < 0:
            broken.add(path)
        elif (el, ec) < (sl, sc):
            broken.add(path)
        elif el < len(lines) and ec > len(lines[el]):
            broken.add(path)
    return broken


def _line_path(line: str) -> str:
    """The template path a diff line names.

    diff() pads the kind to 8 columns plus a space, then writes the path, then
    two spaces. The root path is the empty string, so splitting on whitespace
    would read the first position as the path and miss the root node.
    """
    return line[9:].split("  ", 1)[0]


INTENTIONAL = (
    ("yaml timestamp kept as text", _yaml_timestamp),
    ("value end at text, not next token", _value_end_at_text),
)


def classify(line: str, broken: set[str]) -> str | None:
    if line.startswith(("START", "END")) and _line_path(line) in broken:
        return "baseline mark is impossible (cfn_json)"
    for name, matches in INTENTIONAL:
        if matches(line):
            return name
    return None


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
    accepted: Counter = Counter()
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
        py_records = list(canonical(py))
        broken = impossible_marks(py_records, src)
        d = diff(py_records, list(canonical(rs)), limit=400)
        if not d:
            stats["identical"] += 1
            clean.append(f)
            continue
        dirty[f] = len(d)
        for line in d:
            name = classify(line, broken)
            if name is not None:
                accepted[name] += 1
                continue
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

    if accepted:
        print(f"\naccepted differences ({sum(accepted.values())} total):")
        for name, n in accepted.most_common():
            print(f"  {n:7d}  {name}")
    print(f"\nunexplained difference kinds ({sum(kinds.values())} total):")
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
