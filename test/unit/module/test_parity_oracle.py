"""
Parity test: the current tree against a frozen oracle built from the last
pre-native code (PyYAML + sympy). See tools/parity/ and
test/fixtures/parity/manifest.json.

Compared on the fixture templates pinned in the manifest:
  * decode      every node and mapping key: type, value, start/end marks
  * findings    rule, start, end and path strictly; message text separately
  * conditions  ~4.7k solver queries (satisfiable, implies, scenarios, ...)

Differences we keep are listed with a reason in test/fixtures/parity/accepted.json.
Anything else is an unexplained difference and fails the test. To rebuild the
oracle: tools/parity/regen.sh
"""

import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
FIXTURES = ROOT / "test" / "fixtures" / "parity"
RUN = ROOT / "tools" / "parity" / "run.py"
NEEDED = (
    "manifest.json",
    "accepted.json",
    "decode.jsonl.gz",
    "findings.jsonl.gz",
    "conditions.jsonl.gz",
)
MISSING = [n for n in NEEDED if not (FIXTURES / n).exists()]


@pytest.mark.skipif(
    bool(MISSING) or not RUN.exists(),
    reason=(
        f"parity oracle missing ({', '.join(MISSING) or RUN}); "
        "run tools/parity/regen.sh"
    ),
)
def test_native_matches_frozen_oracle(tmp_path):
    out = tmp_path / "result.json"
    # A fresh interpreter with a fixed hash seed: finding messages embed sets,
    # and the oracle was built with PYTHONHASHSEED=0.
    env = {**os.environ, "PYTHONHASHSEED": "0"}
    proc = subprocess.run(
        [sys.executable, str(RUN), "--json", str(out), "-v"],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=900,
    )
    assert out.exists(), f"parity run failed:\n{proc.stdout}\n{proc.stderr[-2000:]}"
    result = json.loads(out.read_text())
    assert result["diffs_unexplained"] == 0, (
        f"{result['diffs_unexplained']} unexplained differences in "
        f"{result['templates_unexplained']} of {result['templates']} templates "
        f"(identical {result['templates_identical']}, "
        f"accepted-only {result['templates_accepted_only']}):\n{proc.stdout}"
    )
