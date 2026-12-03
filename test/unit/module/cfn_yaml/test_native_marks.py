"""
Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0

Node types and marks the native decoder must keep from the PyYAML loader.
The expected values were read off PyYAML (0-based line and column).
"""

from test.testlib.testcase import BaseTestCase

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
