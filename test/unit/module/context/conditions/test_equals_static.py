"""
Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0
"""

import pytest

from cfnlint.conditions._cnf import BooleanFalse, BooleanTrue, Symbol
from cfnlint.context.conditions._equals import Equal


@pytest.mark.parametrize(
    "name,instance,is_static,cnf_type",
    [
        ("boolean true equals string true", [True, "true"], True, BooleanTrue),
        ("boolean true is not Python True", [True, "True"], False, BooleanFalse),
        ("boolean false equals string false", [False, "false"], True, BooleanTrue),
        ("equal literals", ["a", "a"], True, BooleanTrue),
        ("unequal literals", ["a", "b"], False, BooleanFalse),
        ("number equals string", [1, "1"], True, BooleanTrue),
        ("Ref is a free variable", [{"Ref": "Env"}, "prod"], None, Symbol),
    ],
)
def test_static_equals_folds_to_a_constant(name, instance, is_static, cnf_type):
    equal = Equal.create_from_instance(instance)
    assert equal.is_static is is_static
    assert isinstance(equal.cnf, cnf_type)
