"""
Run the current tree against the frozen oracle and report.

    cd <repo root> && python tools/parity/run.py [--json out.json] [-v]

Exit 0 when there are no unexplained differences. The pytest wrapper is
test/unit/module/test_parity_oracle.py.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import collect  # noqa: E402
import compare  # noqa: E402

FIXTURES = Path("test/fixtures/parity")


def oracle_present(root: Path, fixtures: Path = FIXTURES) -> bool:
    return all(
        (root / fixtures / n).exists()
        for n in (
            "manifest.json",
            "decode.jsonl.gz",
            "findings.jsonl.gz",
            "conditions.jsonl.gz",
        )
    )


def evaluate(root: Path, fixtures: Path = FIXTURES) -> dict:
    import os

    os.chdir(root)  # templates reference each other relative to the repo root
    fx = root / fixtures
    manifest = json.loads((fx / "manifest.json").read_text())
    files: list[str] = manifest["corpus"]
    allow = json.loads((fx / "accepted.json").read_text())["accepted"]

    o_decode = {r["file"]: r for r in compare.read_gz(fx / "decode.jsonl.gz")}
    o_find = compare.read_gz(fx / "findings.jsonl.gz")
    o_cond = compare.read_gz(fx / "conditions.jsonl.gz")

    def native(x):  # what the oracle file holds: JSON, so tuples become lists
        return json.loads(json.dumps(x))

    diffs: list[dict] = []
    for f in files:
        diffs += compare.diff_decode(
            o_decode[f], native(collect.decode_record(root, f))
        )
    c_find = native([r for f in files for r in collect.finding_records(root, f)])
    diffs += compare.diff_findings(o_find, c_find)
    c_cond = native([q for f in files for q in collect.condition_queries(root, f)])
    diffs += compare.diff_conditions(o_cond, c_cond)

    unexplained, accepted = compare.classify(diffs, allow)
    bad_files = {d["file"] for d in unexplained}
    any_files = {d["file"] for d in diffs}
    return {
        "manifest": manifest,
        "templates": len(files),
        "templates_identical": len(files) - len(any_files),
        "templates_accepted_only": len(any_files - bad_files),
        "templates_unexplained": len(bad_files),
        "observations": {
            "decode_nodes": sum(len(r.get("records", [])) for r in o_decode.values()),
            "findings": len(o_find),
            "condition_queries": len(o_cond),
        },
        "diffs_total": len(diffs),
        "diffs_accepted": sum(accepted.values()),
        "diffs_unexplained": len(unexplained),
        "accepted_by_entry": dict(accepted),
        "unused_allow_entries": sorted(
            e["id"] for e in allow if e["id"] not in accepted
        ),
        "unexplained": unexplained,
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--json")
    ap.add_argument("-v", action="store_true")
    ap.add_argument(
        "--fixtures",
        default=str(FIXTURES),
        help="oracle dir (relative to cwd, or absolute)",
    )
    args = ap.parse_args()
    root = Path.cwd()
    if not oracle_present(root, Path(args.fixtures)):
        print("oracle missing: run tools/parity/regen.sh")
        return 2
    r = evaluate(root, Path(args.fixtures))
    print(f"oracle built from {r['manifest']['cfn_lint_sha']}")
    print(f"templates              {r['templates']}")
    print(f"  identical            {r['templates_identical']}")
    print(f"  accepted differences {r['templates_accepted_only']}")
    print(f"  unexplained          {r['templates_unexplained']}")
    print(
        f"differences            total {r['diffs_total']}"
        f"  accepted {r['diffs_accepted']}  unexplained {r['diffs_unexplained']}"
    )
    for k, v in sorted(r["accepted_by_entry"].items()):
        print(f"  accepted {v:7d}  {k}")
    if r["unused_allow_entries"]:
        print(
            "  allow-list entries that matched nothing:",
            ", ".join(r["unused_allow_entries"]),
        )
    if r["unexplained"]:
        print("\nunexplained, by kind:")
        print(compare.summarize(r["unexplained"], n=20 if args.v else 3))
    if args.json:
        Path(args.json).write_text(json.dumps(r, indent=1, default=str))
    return 1 if r["unexplained"] else 0


if __name__ == "__main__":
    sys.exit(main())
