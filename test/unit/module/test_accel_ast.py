"""
Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0
"""

import pytest

import cfnlint.accel as accel

parse_ast = accel.get("parse_ast")
parse = accel.get("parse")

pytestmark = pytest.mark.skipif(parse_ast is None, reason="native module absent")

TEMPLATE = """Resources:
  Bucket:
    Type: AWS::S3::Bucket
    Properties:
      BucketName: !Ref Name
      Tags:
        - Key: a
          Value: b
"""


def test_kind_and_navigation():
    root = parse_ast(TEMPLATE, False)
    assert root.kind == "object"
    assert root.keys() == ["Resources"]
    bucket = root.get("Resources").get("Bucket")
    assert bucket.kind == "object"
    assert bucket.keys() == ["Type", "Properties"]
    assert bucket.get("Type").value == "AWS::S3::Bucket"


def test_missing_key_is_none_and_wrong_kind_raises():
    root = parse_ast(TEMPLATE, False)
    assert root.get("Outputs") is None
    with pytest.raises(TypeError):
        root.get("Resources").get("Bucket").get("Type").keys()


def test_arrays_are_indexed_and_bounds_checked():
    tags = (
        parse_ast(TEMPLATE, False)
        .get("Resources")
        .get("Bucket")
        .get("Properties")
        .get("Tags")
    )
    assert tags.kind == "array"
    assert len(tags) == 1
    assert tags.child(0).get("Key").value == "a"
    with pytest.raises(IndexError):
        tags.child(1)


def test_function_form_is_preserved():
    """The dict materialisation cannot tell !Ref from {"Ref": ...}; the AST can"""
    root = parse_ast("A: !Ref Foo\nB:\n  Ref: Foo\n", False)
    assert root.get("A").function_name == "Ref"
    assert root.get("A").function_form == "shorthand"
    assert root.get("B").function_form == "long"
    assert root.get("A").child(0).value == "Foo"


def test_scalars():
    root = parse_ast("s: text\nn: 2\nf: 1.0\nb: true\nz: null\n", False)
    assert root.get("s").value == "text"
    # the parser records which was written, so both are exact
    assert root.get("f").value == 1.0
    assert root.get("f").is_integer is False
    assert isinstance(root.get("n").value, int)
    assert root.get("n").is_integer is True
    assert root.get("b").value is True
    assert root.get("z").value is None
    with pytest.raises(TypeError):
        root.get("s").keys()


def test_spans_point_at_the_source():
    root = parse_ast(TEMPLATE, False)
    bucket = root.get("Resources")
    # cfn-lint anchors errors on the mapping key, so that span is what matters
    assert bucket.key_span(0)[:2] == (1, 2)
    assert root.get("Resources").get("Bucket").get("Type").span[0] == 2


def test_to_dict_matches_the_dict_path():
    root = parse_ast(TEMPLATE, False)
    bridged = root.get("Resources").get("Bucket").to_dict()
    direct = parse(TEMPLATE, False)["Resources"]["Bucket"]
    assert bridged == direct
    assert isinstance(bridged, dict)
    assert type(bridged).__name__ == "dict_node"


def test_json_parses_too():
    root = parse_ast('{"A": {"B": [1, 2]}}', True)
    assert root.get("A").get("B").kind == "array"
    assert len(root.get("A").get("B")) == 2


def test_large_integers_are_exact():
    """f64 cannot hold these, so the digits are what the parser keeps"""
    root = parse_ast(
        "big: 123456789012345678901234567890\nhex: 0x10\noct: 010\n", False
    )
    assert root.get("big").value == 123456789012345678901234567890
    assert root.get("hex").value == 16
    assert root.get("oct").value == 8
