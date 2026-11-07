"""
Copyright 2019 Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0
"""

import itertools
import random

import pytest

from cfnlint.conditions._cnf import (
    And,
    BooleanFalse,
    BooleanFunction,
    BooleanTrue,
    EncodedCNF,
    Equivalent,
    Implies,
    Not,
    Or,
    Symbol,
)


def _models(cnf):
    """Every satisfying assignment, keyed by sorted symbol name."""
    names = sorted(str(k) for k in cnf.encoding)
    position = {v: names.index(str(k)) for k, v in cnf.encoding.items()}
    found = set()
    for bits in itertools.product([False, True], repeat=len(names)):
        satisfied = True
        for clause in cnf.data:
            if not any(
                False
                if lit == 0
                else (
                    bits[position[abs(lit)]]
                    if lit > 0
                    else not bits[position[abs(lit)]]
                )
                for lit in clause
            ):
                satisfied = False
                break
        if satisfied:
            found.add(bits)
    return names, found


def test_symbols_of_one_name_are_identical():
    assert Symbol("a") is Symbol("a")
    assert Symbol("a") is not Symbol("b")
    # usable as a dict key, which is how cfn-lint keys its equal/condition maps
    assert {Symbol("a"): 1}[Symbol("a")] == 1


def test_constants_are_singletons():
    assert BooleanTrue() is BooleanTrue()
    assert BooleanFalse() is BooleanFalse()


@pytest.mark.parametrize(
    "expr,expected",
    [
        (Not(BooleanTrue()), BooleanFalse()),
        (Not(BooleanFalse()), BooleanTrue()),
        (Not(Not(Symbol("a"))), Symbol("a")),
        (And(), BooleanTrue()),
        (Or(), BooleanFalse()),
        (And(Symbol("a")), Symbol("a")),
        (Or(Symbol("a")), Symbol("a")),
        (And(Symbol("a"), BooleanFalse()), BooleanFalse()),
        (Or(Symbol("a"), BooleanTrue()), BooleanTrue()),
        (And(Symbol("a"), BooleanTrue()), Symbol("a")),
        (Or(Symbol("a"), BooleanFalse()), Symbol("a")),
    ],
)
def test_folding(expr, expected):
    assert expr is expected or expr == expected


def test_nary_flattens():
    a, b, c = Symbol("a"), Symbol("b"), Symbol("c")
    assert And(And(a, b), c).args == (a, b, c)
    assert Or(Or(a, b), c).args == (a, b, c)


def test_and_or_not_are_boolean_functions():
    # _tseitin isinstance-checks on these
    a = Symbol("a")
    assert isinstance(And(a, Symbol("b")), BooleanFunction)
    assert isinstance(Or(a, Symbol("b")), BooleanFunction)
    assert isinstance(Not(a), BooleanFunction)


@pytest.mark.parametrize(
    "build,clauses",
    [
        (lambda a, b: a, [{1}]),
        (lambda a, b: Not(a), [{-1}]),
        (lambda a, b: Or(Not(a), b), [{-1, 2}]),
        (lambda a, b: And(a, Not(b)), [{1}, {-2}]),
        (lambda a, b: Equivalent(a, b), [{-1, 2}, {-2, 1}]),
        (lambda a, b: Implies(a, b), [{-1, 2}]),
        (lambda a, b: Not(Implies(a, b)), [{1}, {-2}]),
        (lambda a, b: BooleanFalse(), [set()]),
    ],
)
def test_encodes_to_dimacs(build, clauses):
    cnf = EncodedCNF()
    cnf.add_prop(build(Symbol("a"), Symbol("b")))
    assert cnf.data == clauses


def test_true_adds_no_clause():
    """sympy encodes the constant True as a variable literally named "True"
    and asserts it, which shifts every later symbol's index. Nothing real is
    constrained either way, so no clause is emitted and no phantom allocated."""
    cnf = EncodedCNF()
    cnf.add_prop(BooleanTrue())
    assert cnf.data == []
    assert cnf.encoding == {}


def test_false_is_unsatisfiable():
    cnf = EncodedCNF()
    cnf.add_prop(BooleanFalse())
    # the empty clause. sympy writes a literal 0, which is not a DIMACS
    # literal -- 0 terminates a clause -- and the native solver refuses it
    assert cnf.data == [set()]


def test_copy_is_independent():
    cnf = EncodedCNF()
    cnf.add_prop(Symbol("a"))
    other = cnf.copy()
    other.add_prop(Symbol("b"))
    assert len(cnf.data) == 1
    assert len(other.data) == 2
    assert "b" not in {str(k) for k in cnf.encoding}


def test_distributes_an_or_of_ands():
    a, b, c = Symbol("a"), Symbol("b"), Symbol("c")
    cnf = EncodedCNF()
    cnf.add_prop(Or(And(a, b), Not(c)))
    names, models = _models(cnf)
    assert names == ["a", "b", "c"]
    # (a and b) or not c
    expected = {
        bits
        for bits in itertools.product([False, True], repeat=3)
        if (bits[0] and bits[1]) or not bits[2]
    }
    assert models == expected


def test_random_expressions_match_a_direct_evaluation():
    """The encoder is only useful if its clauses mean what the expression
    means, so evaluate both over every assignment."""
    names = ["a", "b", "c"]
    syms = [Symbol(n) for n in names]

    def build(depth, rng):
        if depth == 0 or rng.random() < 0.3:
            s = syms[rng.randrange(3)]
            return Not(s) if rng.random() < 0.4 else s
        kind = rng.choice(["and", "or", "not"])
        if kind == "not":
            return Not(build(depth - 1, rng))
        parts = [build(depth - 1, rng) for _ in range(rng.randint(2, 3))]
        return (And if kind == "and" else Or)(*parts)

    def evaluate(expr, bits):
        if isinstance(expr, Symbol):
            return bits[names.index(expr.name)]
        if isinstance(expr, BooleanTrue):
            return True
        if isinstance(expr, BooleanFalse):
            return False
        if isinstance(expr, Not):
            return not evaluate(expr.args[0], bits)
        if isinstance(expr, And):
            return all(evaluate(a, bits) for a in expr.args)
        return any(evaluate(a, bits) for a in expr.args)

    for seed in range(300):
        rng = random.Random(seed)
        expr = build(3, rng)
        cnf = EncodedCNF()
        cnf.add_prop(expr)
        got_names, models = _models(cnf)
        direct = set()
        for bits in itertools.product([False, True], repeat=3):
            if evaluate(expr, bits):
                direct.add(tuple(bits[names.index(n)] for n in got_names))
        assert models == direct, f"seed {seed}: {expr!r}"
