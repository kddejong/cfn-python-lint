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


def _json_container_mark(line: str, path: str) -> bool:
    """cfn_json's marks for a JSON object or array do not describe it.

    On one line it reports two columns past the opening bracket; across
    several it reports a line the container does not start on and a column
    past the end of that line. Ours cover the container text exactly, checked
    against the source. Same root cause as the key end_mark that comes out
    with a negative column.
    """
    if not path.endswith(".json"):
        return False
    if not line.startswith(("START", "END")):
        return False
    return re.search(r"\b(dict_node|list_node)\b", line) is not None


def _yaml_timestamp(line: str, path: str) -> bool:
    """We keep an unquoted date as the text it was written as.

    YAML 1.1 resolves 2010-09-09 to a date, so PyYAML hands back a
    datetime.date with no marks at all. CloudFormation reads a template value
    as text, and ours keeps both the text and its position. Checked to change
    no output: an unquoted AWSTemplateFormatVersion, a policy Version and a
    date-valued tag all lint identically either way.
    """
    if re.search(r"\[(?:date|datetime)\]", line):
        return True
    if line.startswith("TYPE") and re.search(
        r"'(?:date|datetime)' -> 'str_node'", line
    ):
        return True
    return line.startswith("VALUE") and "datetime.date" in line


INTENTIONAL = (
    ("yaml timestamp kept as text", _yaml_timestamp),
    ("value end at text, not next token", lambda line, path: _value_end_at_text(line)),
    ("json container marks (cfn_json reports its own)", _json_container_mark),
)


def classify(line: str, path: str) -> str | None:
    for name, matches in INTENTIONAL:
        if matches(line, path):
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
        d = diff(list(canonical(py)), list(canonical(rs)), limit=400)
        if not d:
            stats["identical"] += 1
            clean.append(f)
            continue
        dirty[f] = len(d)
        for line in d:
            name = classify(line, f)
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
