"""
Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0
"""

import pytest

import cfnlint.accel as accel

CnfSolver = accel.get("CnfSolver")
sat_solve = accel.get("sat_solve")

pytestmark = pytest.mark.skipif(CnfSolver is None, reason="native module absent")


def test_assumptions_do_not_modify_the_formula():
    # 1 xor 2
    solver = CnfSolver([[1, 2], [-1, -2]])
    assert solver.is_satisfiable() is True
    assert solver.is_satisfiable([1, 2]) is False
    assert solver.is_satisfiable([1]) is True
    assert solver.is_satisfiable([-1, -2]) is False
    assert solver.is_satisfiable([]) is True
    assert solver.num_clauses == 2


def test_accepts_sets_like_encoded_cnf_data():
    solver = CnfSolver([{1, -2}, {2}])
    assert solver.is_satisfiable({-1}) is False
    assert solver.num_vars == 2


def test_contradictory_assumptions_are_unsatisfiable():
    assert CnfSolver([[1, 3]]).is_satisfiable([3, -3]) is False


def test_empty_formula_and_empty_clause():
    assert CnfSolver([]).is_satisfiable() is True
    assert CnfSolver([[1], []]).is_satisfiable() is False


def test_add_clause():
    solver = CnfSolver([[1, 2]])
    solver.add_clause([-2])
    assert solver.is_satisfiable([-1]) is False
    assert solver.num_clauses == 2


@pytest.mark.parametrize(
    "call",
    [
        lambda: CnfSolver([[1, 0]]),
        lambda: CnfSolver([[1]]).add_clause([0]),
        lambda: CnfSolver([[1]]).is_satisfiable([0]),
    ],
)
def test_zero_literal_is_rejected(call):
    with pytest.raises(ValueError, match="0 is not a valid literal"):
        call()


def test_non_integer_literal_is_rejected():
    with pytest.raises(TypeError):
        CnfSolver([["a"]])


def test_sat_solve_rejects_bad_input():
    """sat_solve shares the validated construction path, so it agrees with CnfSolver"""
    assert sat_solve([[]]) is False
    assert sat_solve([[1], [-1]]) is False
    assert sat_solve([[1, -1]]) is True
    with pytest.raises(ValueError):
        sat_solve([[0]])
