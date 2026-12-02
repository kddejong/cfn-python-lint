"""
Collect the observable output of cfn-lint on the fixture corpus.

The SAME code produces the frozen oracle (run on a pre-native checkout:
PyYAML + sympy) and the candidate (run on a native branch), so the two cannot
drift apart. It only uses interfaces that exist on both sides:

  decode      cfnlint.decode.cfn_yaml.load / cfn_json.load, every node and
              every mapping key with type, value and start/end marks
  findings    cfnlint.api.lint_file(regions=["us-east-1"], include_checks=["I"])
  conditions  Conditions.satisfiable / check_implies / is_always_true /
              build_scenerios_on_region / build_scenarios (legacy engine) and
              context Conditions.evolve / is_reachable

Nothing here depends on PyYAML or sympy.
"""

from __future__ import annotations

import itertools
import subprocess
import warnings
from pathlib import Path
from typing import Any, Iterator

warnings.filterwarnings("ignore")

REGIONS = ["us-east-1"]
INCLUDE_CHECKS = ["I"]  # E, W (default) and informational
CONDITION_REGIONS = ["us-east-1", "cn-north-1"]
MAX_CONDITIONS = 12  # per template; bounds the pairwise queries
MAX_SCENARIO_NAMES = 8
MAX_SCENARIOS = 256

KEY = "\x00key"
MERGE = "\x00merge"


def corpus(root: Path) -> list[str]:
    """Tracked yaml/json templates, sorted. Tracked only: tests write stray
    files into the fixtures dir (e.g. bad/limit_numbers.yaml)."""
    out = subprocess.check_output(
        ["git", "ls-files", "test/fixtures/templates"], cwd=root, text=True
    )
    return sorted(
        f
        for f in out.split("\n")
        if f.endswith((".yaml", ".json")) and "limit_size" not in f
    )


# --------------------------------------------------------------- decode
def _pos(obj: Any) -> tuple[str | None, str | None]:
    sm = getattr(obj, "start_mark", None)
    em = getattr(obj, "end_mark", None)
    return (
        f"{sm.line}:{sm.column}" if sm is not None else None,
        f"{em.line}:{em.column}" if em is not None else None,
    )


def canonical(node: Any, path: str = "") -> Iterator[list]:
    """Flatten to [path, type, value, start, end], depth first, in order."""
    start, end = _pos(node)
    tname = type(node).__name__
    if isinstance(node, dict):
        yield [path, tname, f"dict[{len(node)}]", start, end]
        if hasattr(node, "using_merge"):
            yield [path + MERGE, "bool", repr(bool(node.using_merge)), None, None]
        for k, v in node.items():
            kpath = f"{path}/{k}"
            kstart, kend = _pos(k)
            yield [kpath + KEY, type(k).__name__, str(k), kstart, kend]
            yield from canonical(v, kpath)
    elif isinstance(node, list):
        yield [path, tname, f"list[{len(node)}]", start, end]
        for i, v in enumerate(node):
            yield from canonical(v, f"{path}/{i}")
    else:
        yield [path, tname, repr(node), start, end]


def load(path: str) -> Any:
    from cfnlint.decode import cfn_json, cfn_yaml

    return cfn_json.load(path) if path.endswith(".json") else cfn_yaml.load(path)


def decode_record(root: Path, rel: str) -> dict:
    """Records, or the error a decode raises (parse errors, duplicate keys)."""
    try:
        return {"file": rel, "records": list(canonical(load(rel)))}
    except Exception as e:  # noqa: BLE001 - the error IS the observation
        return {"file": rel, "error": [type(e).__name__, str(e)]}


# ------------------------------------------------------------- findings
def finding_records(root: Path, rel: str) -> list[dict]:
    from cfnlint.api import lint_file
    from cfnlint.config import ManualArgs

    try:
        matches = lint_file(
            Path(rel), config=ManualArgs(regions=REGIONS, include_checks=INCLUDE_CHECKS)
        )
    except Exception as e:  # noqa: BLE001
        return [
            {
                "file": rel,
                "rule": "EXC",
                "start": None,
                "end": None,
                "path": None,
                "message": f"{type(e).__name__}: {e}",
            }
        ]
    out = []
    for m in matches:
        out.append(
            {
                "file": rel,
                "rule": m.rule.id,
                "start": f"{m.linenumber}:{m.columnnumber}",
                "end": f"{m.linenumberend}:{m.columnnumberend}",
                "path": "/".join(str(p) for p in (getattr(m, "path", None) or [])),
                "message": m.message,
            }
        )
    return out


# ----------------------------------------------------------- conditions
def _tri(fn) -> Any:
    try:
        return bool(fn())
    except Exception as e:  # noqa: BLE001
        return f"raises {type(e).__name__}"


def _legacy(root: Path, rel: str) -> Any:
    from cfnlint.template import Template

    decoded = load(rel)
    if not isinstance(decoded, dict):
        return None
    return Template(rel, decoded, REGIONS)


def condition_queries(root: Path, rel: str) -> list[dict]:
    """Deterministic query set -> answers, for one template."""
    try:
        cfn = _legacy(root, rel)
        if cfn is None:
            return []
        names = sorted(
            n for n in (cfn.template.get("Conditions") or {}) if isinstance(n, str)
        )[:MAX_CONDITIONS]
        if not names:
            return []
        conds = cfn.conditions
    except Exception:  # noqa: BLE001
        return []

    out: list[dict] = []

    def add(kind: str, args: Any, result: Any) -> None:
        out.append({"file": rel, "kind": kind, "args": args, "result": result})

    for n in names:
        add("is_always_true", [n], _tri(lambda n=n: conds.is_always_true(n)))
        for region in CONDITION_REGIONS:
            add(
                "on_region",
                [n, region],
                _tri_val(
                    lambda n=n, r=region: sorted(conds.build_scenerios_on_region(n, r))
                ),
            )
        for v in (True, False):
            add(
                "satisfiable",
                [[n, v]],
                _tri(lambda n=n, v=v: conds.satisfiable({n: v}, {})),
            )
    for a, b in itertools.combinations(names, 2):
        for va, vb in itertools.product((True, False), repeat=2):
            add(
                "satisfiable",
                [[a, va], [b, vb]],
                _tri(
                    lambda a=a, b=b, va=va, vb=vb: conds.satisfiable({a: va, b: vb}, {})
                ),
            )
        for va in (True, False):
            add(
                "implies",
                [[a, va], b],
                _tri(lambda a=a, b=b, va=va: conds.check_implies({a: va}, b)),
            )
            add(
                "implies",
                [[b, va], a],
                _tri(lambda a=a, b=b, va=va: conds.check_implies({b: va}, a)),
            )

    def scenarios() -> list:
        req = {n: {True, False} for n in names[:MAX_SCENARIO_NAMES]}
        res = []
        for s in conds.build_scenarios(req):
            res.append(sorted(s.items()))
            if len(res) >= MAX_SCENARIOS:
                break
        return sorted(res)

    add("build_scenarios", names[:MAX_SCENARIO_NAMES], _tri_val(scenarios))

    # context engine: reachability of each value, then of each value after
    # pinning another condition
    try:
        from cfnlint.context import create_context_for_template

        ctx = create_context_for_template(cfn).conditions
    except Exception:  # noqa: BLE001
        return out
    for n in names:
        for v in (True, False):
            add("ctx_reachable", [n, v], _tri(lambda n=n, v=v: ctx.is_reachable(n, v)))
    for a, b in itertools.combinations(names, 2):
        for va, vb in itertools.product((True, False), repeat=2):
            add(
                "ctx_evolve",
                [[a, va], [b, vb]],
                _tri_val(
                    lambda a=a, b=b, va=va, vb=vb: sorted(
                        (k, c.status)
                        for k, c in ctx.evolve({a: va})
                        .evolve({b: vb})
                        .conditions.items()
                    )
                ),
            )
    return out


def _tri_val(fn) -> Any:
    try:
        return fn()
    except Exception as e:  # noqa: BLE001
        return f"raises {type(e).__name__}"
