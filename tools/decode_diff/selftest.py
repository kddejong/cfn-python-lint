"""
Self-test for the decode comparator.

Each case perturbs a real decoded tree the way a specific cfn-ast gap would,
and asserts the comparator notices. A comparator that stays silent here would
let the port land broken.
"""

from __future__ import annotations

import copy
import sys

from compare import canonical, diff

from cfnlint.decode import cfn_yaml
from cfnlint.decode.mark import Mark
from cfnlint.decode.node import dict_node, str_node

TEMPLATE = """\
Resources:
  MyFunc:
    Type: AWS::Lambda::Function
    Properties:
      Timeout: 900
      MemorySize: 128.5
      Publish: true
      Nothing: ~
      Runtime: python3.13
      Layers: [a, b]
"""


def base():
    return cfn_yaml.loads(TEMPLATE, "t.yaml")


def props(t):
    return t["Resources"]["MyFunc"]["Properties"]


CASES = []


def case(name, expect_hit):
    def deco(fn):
        CASES.append((name, fn, expect_hit))
        return fn

    return deco


@case("identical trees", False)
def _identical(t):
    return copy.deepcopy(t)


@case("gap 3: int became float", True)
def _int_to_float(t):
    t2 = copy.deepcopy(t)
    props(t2)["Timeout"] = 900.0
    return t2


@case("gap 3: float became int", True)
def _float_to_int(t):
    t2 = copy.deepcopy(t)
    props(t2)["MemorySize"] = 128
    return t2


@case("marks dropped from a str_node", True)
def _marks_dropped(t):
    t2 = copy.deepcopy(t)
    props(t2)["Runtime"] = "python3.13"  # plain str, no marks
    return t2


@case("marks shifted by one line", True)
def _marks_shifted(t):
    t2 = copy.deepcopy(t)
    old = props(t2)["Runtime"]
    shifted = Mark(old.start_mark.line + 1, old.start_mark.column)
    props(t2)["Runtime"] = str_node(str(old), shifted, old.end_mark)
    return t2


@case("mark TYPE changed, line/col equal", False)
def _marks_retyped(t):
    # YAML decode yields yaml._yaml.Mark, JSON decode yields cfnlint Mark, and
    # src/ reads only .line/.column — so a retype must not register as a diff.
    t2 = copy.deepcopy(t)
    old = props(t2)["Runtime"]
    same_s = Mark(old.start_mark.line, old.start_mark.column)
    same_e = Mark(old.end_mark.line, old.end_mark.column)
    props(t2)["Runtime"] = str_node(str(old), same_s, same_e)
    return t2


@case("gap 1: alias-resolved subtree missing", True)
def _node_dropped(t):
    t2 = copy.deepcopy(t)
    del props(t2)["Layers"]
    return t2


@case("key order changed", True)
def _reordered(t):
    t2 = copy.deepcopy(t)
    p = props(t2)
    items = list(p.items())
    items[0], items[1] = items[1], items[0]
    new = dict_node({}, p.start_mark, p.end_mark)
    for k, v in items:
        new[k] = v
    t2["Resources"]["MyFunc"]["Properties"] = new
    return t2


@case("gap 2: using_merge flag flipped", True)
def _merge_flag(t):
    t2 = copy.deepcopy(t)
    props(t2).using_merge = True
    return t2


@case("bool became int", True)
def _bool_to_int(t):
    t2 = copy.deepcopy(t)
    props(t2)["Publish"] = 1
    return t2


@case("null became empty string", True)
def _null_to_str(t):
    t2 = copy.deepcopy(t)
    props(t2)["Nothing"] = ""
    return t2


def main() -> int:
    t = base()
    a = list(canonical(t))
    failures = 0
    print(f"baseline: {len(a)} records\n")
    for name, fn, expect_hit in CASES:
        d = diff(a, list(canonical(fn(t))))
        hit = bool(d)
        ok = hit == expect_hit
        failures += not ok
        verdict = "PASS" if ok else "FAIL"
        want = "detect" if expect_hit else "stay silent"
        print(f"  [{verdict}] {name:42s} (must {want}) -> {len(d)} diff(s)")
        if not ok or (hit and expect_hit and "-v" in sys.argv):
            for line in d[:3]:
                print(f"           {line}")
    # the root node's path is "": a diff line about it must still name "" so
    # the impossible-mark classifier can see it
    from run_diff import _line_path

    root = diff(
        [("", "dict_node", "d", "1:0", "16:2")], [("", "dict_node", "d", "0:0", "16:1")]
    )
    for line in root:
        ok = (
            _line_path(line) == ""
            and _line_path("END      /a/b  '1:1' -> '1:2'") == "/a/b"
        )
        failures += not ok
        print(f"  [{'PASS' if ok else 'FAIL'}] root path parsed from diff line")
    print(f"\n{len(CASES) - failures}/{len(CASES)} cases behaved correctly")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
