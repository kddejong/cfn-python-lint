"""
Write the frozen parity oracle. Run it ONLY in a pre-native checkout (PyYAML +
sympy), from that checkout's root, with that checkout's interpreter:

    tools/parity/regen.sh [<pre-native-rev>]      # does all of it

Output (deterministic: sorted, gzip mtime 0) goes to --out:
    manifest.json        sha, python, versions, corpus list, command, sizes
    decode.jsonl.gz      one record per template: every node/key with marks
    findings.jsonl.gz    one record per finding (rule, start, end, path, message)
    conditions.jsonl.gz  one record per solver query with its answer
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
import platform
import subprocess
import sys
from importlib import metadata
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import collect  # noqa: E402


def write_gz(path: Path, rows: list) -> str:
    data = "".join(
        json.dumps(r, separators=(",", ":"), sort_keys=True) + "\n" for r in rows
    )
    with (
        open(path, "wb") as raw,
        gzip.GzipFile(
            filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=9
        ) as gz,
    ):
        gz.write(data.encode())
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    args = ap.parse_args()
    root = Path.cwd()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    # the oracle is only an oracle if it ran on PyYAML and sympy
    import sympy  # noqa: F401
    import yaml  # noqa: F401

    files = collect.corpus(root)
    decode = [collect.decode_record(root, f) for f in files]
    findings = sorted(
        (r for f in files for r in collect.finding_records(root, f)),
        key=lambda r: json.dumps(r, sort_keys=True),
    )
    conditions = [q for f in files for q in collect.condition_queries(root, f)]

    sums = {
        "decode.jsonl.gz": write_gz(out / "decode.jsonl.gz", decode),
        "findings.jsonl.gz": write_gz(out / "findings.jsonl.gz", findings),
        "conditions.jsonl.gz": write_gz(out / "conditions.jsonl.gz", conditions),
    }
    sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    dirty = subprocess.check_output(
        ["git", "status", "--porcelain", "--untracked-files=no"], text=True
    ).strip()
    manifest = {
        "cfn_lint_sha": sha,
        "tree_dirty": bool(dirty),
        "python": platform.python_version(),
        "pyyaml": metadata.version("PyYAML"),
        "sympy": metadata.version("sympy"),
        "regions": collect.REGIONS,
        "include_checks": collect.INCLUDE_CHECKS,
        "condition_regions": collect.CONDITION_REGIONS,
        "command": "tools/parity/regen.sh " + sha,
        "counts": {
            "templates": len(files),
            "decode_errors": sum("error" in d for d in decode),
            "findings": len(findings),
            "condition_queries": len(conditions),
        },
        "sha256": sums,
        "sizes": {n: (out / n).stat().st_size for n in sums},
        "corpus": files,
    }
    (out / "manifest.json").write_text(
        json.dumps(manifest, indent=1, sort_keys=True) + "\n"
    )
    print(
        json.dumps(
            {k: manifest[k] for k in ("cfn_lint_sha", "counts", "sizes")}, indent=1
        )
    )
    return 0


if __name__ == "__main__":
    os.environ.setdefault("PYTHONHASHSEED", "0")
    sys.exit(main())
