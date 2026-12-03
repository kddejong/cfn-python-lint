"""
Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0

Node types and marks the native decoder must keep from the PyYAML loader.
The expected values were read off PyYAML (0-based line and column).
"""

from test.testlib.testcase import BaseTestCase

from cfnlint.decode import decode_str
from cfnlint.decode.cfn_yaml import loads
from cfnlint.decode.node import dict_node, list_node, str_node


def _marks(node):
    return (
        node.start_mark.line,
        node.start_mark.column,
        node.end_mark.line,
        node.end_mark.column,
    )


class TestNativeMarks(BaseTestCase):
    def test_block_scalar_starts_at_indicator(self):
        for source, start in (
            ("a: >\n  text\n", (0, 3)),
            ("a: |\n  text\n", (0, 3)),
            ("a:\n  - |\n    x\n", None),
        ):
            with self.subTest(source=source):
                value = loads(source)["a"]
                if start is None:
                    value = value[0]
                    start = (1, 4)
                self.assertIsInstance(value, str_node)
                self.assertEqual(
                    (value.start_mark.line, value.start_mark.column), start
                )

    def test_nonspecific_tag_key_starts_at_tag(self):
        result = loads('a:\n  - ! "Ref": b\n')
        (key,) = result["a"][0]
        self.assertEqual(key, "Ref")
        self.assertIsInstance(key, str_node)
        self.assertEqual(_marks(key), (1, 4, 1, 11))

    def test_getatt_flow_sequence_is_list_node(self):
        for source, marks in (
            ("a: !GetAtt [a, b]\n", (0, 3, 0, 17)),
            ('a: !GetAtt [!Sub "S${I}", {"Ref": "P"}]\n', (0, 3, 0, 39)),
        ):
            with self.subTest(source=source):
                args = loads(source)["a"]["Fn::GetAtt"]
                self.assertIsInstance(args, list_node)
                self.assertEqual(_marks(args), marks)

    def test_tagged_mapping_argument_is_plain_dict(self):
        # PyYAML builds a plain dict, with marked keys, for a tagged mapping
        result = loads("a: !Select\n- a\n- !GetAZs\n  Ref: AWS::Region\n")
        args = result["a"]["Fn::Select"][1]["Fn::GetAZs"]
        self.assertIs(type(args), dict)
        (key,) = args
        self.assertIsInstance(key, str_node)
        self.assertEqual(_marks(key), (3, 2, 3, 5))
        self.assertIsInstance(result["a"]["Fn::Select"][1], dict_node)

    def test_multiple_documents_are_rejected(self):
        for source, first, second in (
            ("a: 1\n---\nb: 2\n", (1, 1), (2, 1)),
            ("---\na: 1\n---\n", (2, 1), (3, 1)),
        ):
            with self.subTest(source=source):
                template, matches = decode_str(source)
                self.assertIsNone(template)
                self.assertEqual(len(matches), 1)
                self.assertEqual(matches[0].rule.id, "E0000")
                self.assertEqual(
                    (matches[0].linenumber, matches[0].columnnumber), (1, 1)
                )
                self.assertEqual(
                    matches[0].message,
                    "Template could not be parsed: expected a single document "
                    "in the stream\n"
                    f'  in "<unicode string>", line {first[0]}, column {first[1]}\n'
                    "but found another document\n"
                    f'  in "<unicode string>", line {second[0]}, column {second[1]}',
                )

    def test_anchored_node_starts_at_anchor(self):
        # PyYAML starts an anchored node, and every alias of it, at the anchor
        for source, path, marks in (
            ("a: &x\n  - k\n  - v\nb: *x\nc: *x\n", ("a",), (0, 3, 3, 0)),
            ("a: &x\n  - k\n  - v\nb: *x\nc: *x\n", ("b",), (0, 3, 3, 0)),
            ("a: &x\n  - k\n  - v\nb: *x\nc: *x\n", ("c",), (0, 3, 3, 0)),
            ("a: &x [p, q]\nb: *x\n", ("a",), (0, 3, 0, 12)),
            ("a: &m\n  k: v\nb: *m\n", ("a",), (0, 3, 2, 0)),
            ("a: &m\n  k: v\nb: *m\n", ("b",), (0, 3, 2, 0)),
            ("a: &m {k: v}\nb: *m\n", ("a",), (0, 3, 0, 12)),
            ("a: &s v\nb: *s\nc: *s\n", ("a",), (0, 3, 0, 7)),
            ("a: &s v\nb: *s\nc: *s\n", ("c",), (0, 3, 0, 7)),
            ("a: &x !!str v\n", ("a",), (0, 3, 0, 13)),
            ("&r\na: 1\n", (), (0, 0, 2, 0)),
            ("&r\n- a\n- b\n", (), (0, 0, 3, 0)),
            ("&r a\n", (), (0, 0, 0, 4)),
        ):
            with self.subTest(source=source, path=path):
                node = loads(source)
                for key in path:
                    node = node[key]
                self.assertEqual(_marks(node), marks)
