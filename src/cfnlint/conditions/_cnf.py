"""
Copyright 2019 Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0
"""

from __future__ import annotations

import itertools
from typing import Any, Iterable, Union

__all__ = [
    "Symbol",
    "Dummy",
    "Not",
    "And",
    "Or",
    "Implies",
    "Equivalent",
    "BooleanTrue",
    "BooleanFalse",
    "Boolean",
    "BooleanFunction",
    "EncodedCNF",
]


class Boolean:
    """Base of every node, so a rule can isinstance-check an expression.

    Carries the operators sympy's Boolean defines, because cfn-lint builds
    expressions with ``~a``, ``a & b`` and ``a | b`` as often as it calls the
    constructors.
    """

    __slots__ = ()

    def __invert__(self) -> Any:
        return Not(self)

    def __and__(self, other: Any) -> Any:
        return And(self, other)

    def __rand__(self, other: Any) -> Any:
        return And(other, self)

    def __or__(self, other: Any) -> Any:
        return Or(self, other)

    def __ror__(self, other: Any) -> Any:
        return Or(other, self)

    def __rshift__(self, other: Any) -> Any:
        return Implies(self, other)

    def __lshift__(self, other: Any) -> Any:
        return Implies(other, self)


class BooleanFunction(Boolean):
    """Base of every node with arguments: And, Or, Not."""

    __slots__ = ("args",)

    args: tuple[Boolean, ...]


class Symbol(Boolean):
    """A named variable. Interned, so two Symbols of one name are identical
    and usable as dict keys."""

    __slots__ = ("name",)
    name: str
    _interned: dict[str, Symbol] = {}

    def __new__(cls, name: str) -> Symbol:
        name = str(name)
        existing = cls._interned.get(name)
        if existing is not None:
            return existing
        self = object.__new__(cls)
        object.__setattr__(self, "name", name)
        cls._interned[name] = self
        return self

    def __repr__(self) -> str:
        return self.name

    def __str__(self) -> str:
        return self.name


class Dummy(Symbol):
    """A fresh variable, for a Tseitin auxiliary. Deliberately NOT interned:
    two Dummies are distinct even when their names collide, and one becomes
    collectable as soon as the formula holding it does."""

    __slots__ = ()
    _counter = itertools.count()

    def __new__(cls, prefix: str = "cond") -> "Dummy":
        self = object.__new__(cls)
        object.__setattr__(self, "name", f"_{prefix}{next(cls._counter)}")
        return self


class _Constant(Boolean):
    __slots__ = ("value",)
    value: bool

    def __init__(self, value: bool) -> None:
        object.__setattr__(self, "value", value)

    def __repr__(self) -> str:
        return "True" if self.value else "False"


class BooleanTrue(_Constant):
    __slots__ = ()
    _instance: BooleanTrue | None = None

    def __new__(cls) -> BooleanTrue:
        if cls._instance is None:
            cls._instance = object.__new__(cls)
            object.__setattr__(cls._instance, "value", True)
        return cls._instance

    def __init__(self) -> None:  # __new__ already set value
        pass


class BooleanFalse(_Constant):
    __slots__ = ()
    _instance: BooleanFalse | None = None

    def __new__(cls) -> BooleanFalse:
        if cls._instance is None:
            cls._instance = object.__new__(cls)
            object.__setattr__(cls._instance, "value", False)
        return cls._instance

    def __init__(self) -> None:  # __new__ already set value
        pass


class Not(BooleanFunction):
    __slots__ = ()

    def __new__(cls, arg: Boolean) -> Any:
        # fold eagerly, the way sympy does, so callers never see Not(Not(x))
        if isinstance(arg, BooleanTrue):
            return BooleanFalse()
        if isinstance(arg, BooleanFalse):
            return BooleanTrue()
        if isinstance(arg, Not):
            return arg.args[0]
        self = object.__new__(cls)
        object.__setattr__(self, "args", (arg,))
        return self

    def __repr__(self) -> str:
        return f"~{self.args[0]!r}"


class _NAry(BooleanFunction):
    __slots__ = ()

    def __repr__(self) -> str:
        joiner = " & " if isinstance(self, And) else " | "
        return "(" + joiner.join(repr(a) for a in self.args) + ")"


class And(_NAry):
    __slots__ = ()

    def __new__(cls, *args: Boolean) -> Any:
        flat: list[Boolean] = []
        for a in args:
            if isinstance(a, BooleanTrue):
                continue
            if isinstance(a, BooleanFalse):
                return BooleanFalse()
            if isinstance(a, And):
                flat.extend(a.args)
            else:
                flat.append(a)
        if not flat:
            return BooleanTrue()
        if len(flat) == 1:
            return flat[0]
        self = object.__new__(cls)
        object.__setattr__(self, "args", tuple(flat))
        return self


class Or(_NAry):
    __slots__ = ()

    def __new__(cls, *args: Boolean) -> Any:
        flat: list[Boolean] = []
        for a in args:
            if isinstance(a, BooleanFalse):
                continue
            if isinstance(a, BooleanTrue):
                return BooleanTrue()
            if isinstance(a, Or):
                flat.extend(a.args)
            else:
                flat.append(a)
        if not flat:
            return BooleanFalse()
        if len(flat) == 1:
            return flat[0]
        self = object.__new__(cls)
        object.__setattr__(self, "args", tuple(flat))
        return self


def Implies(a: Boolean, b: Boolean) -> Boolean:
    return Or(Not(a), b)


def Equivalent(a: Boolean, b: Boolean) -> Boolean:
    return And(Or(Not(a), b), Or(Not(b), a))


def _nnf(expr: Boolean, negate: bool = False) -> Boolean:
    """Push negations down to the leaves."""
    if isinstance(expr, Symbol):
        return Not(expr) if negate else expr
    if isinstance(expr, _Constant):
        flipped = expr.value != negate
        return BooleanTrue() if flipped else BooleanFalse()
    if isinstance(expr, Not):
        return _nnf(expr.args[0], not negate)
    if isinstance(expr, And):
        parts = [_nnf(a, negate) for a in expr.args]
        return Or(*parts) if negate else And(*parts)
    if isinstance(expr, Or):
        parts = [_nnf(a, negate) for a in expr.args]
        return And(*parts) if negate else Or(*parts)
    raise TypeError(f"cannot negate {type(expr).__name__}")


def _clauses(expr: Boolean) -> list[list[Boolean]]:
    """Distribute an NNF expression into a list of literal clauses."""
    if isinstance(expr, (Symbol, Not)):
        return [[expr]]
    if isinstance(expr, BooleanTrue):
        return []
    if isinstance(expr, BooleanFalse):
        return [[]]
    if isinstance(expr, And):
        out: list[list[Boolean]] = []
        for a in expr.args:
            out.extend(_clauses(a))
        return out
    if isinstance(expr, Or):
        product: list[list[Boolean]] = [[]]
        for a in expr.args:
            sub = _clauses(a)
            if sub == [[]]:
                continue
            product = [left + right for left in product for right in sub]
        return product
    raise TypeError(f"cannot clausify {type(expr).__name__}")


class EncodedCNF:
    """A DIMACS formula, carrying the same four members of sympy's EncodedCNF
    that cfn-lint uses: ``data``, ``encoding``, ``add_prop`` and ``copy``.

    ``data`` is a list of sets of signed 1-based ints, which is what the
    native solver already consumes, and False is the empty clause.
    """

    __slots__ = ("data", "encoding")

    def __init__(
        self,
        data: list[set[int]] | None = None,
        encoding: dict[Symbol, int] | None = None,
    ) -> None:
        self.data: list[set[int]] = [] if data is None else data
        self.encoding: dict[Symbol, int] = {} if encoding is None else encoding

    @property
    def symbols(self) -> list[Symbol]:
        """Every symbol seen, in the order they were encoded."""
        return list(self.encoding)

    def copy(self) -> EncodedCNF:
        return EncodedCNF([set(c) for c in self.data], dict(self.encoding))

    def _index(self, symbol: Symbol) -> int:
        idx = self.encoding.get(symbol)
        if idx is None:
            idx = len(self.encoding) + 1
            self.encoding[symbol] = idx
        return idx

    def _literal(self, lit: Boolean) -> int:
        if isinstance(lit, Not):
            return -self._index(lit.args[0])  # type: ignore[arg-type]
        return self._index(lit)  # type: ignore[arg-type]

    def add_prop(self, prop: Boolean) -> None:
        for clause in _clauses(_nnf(prop)):
            if not clause:
                # False is the empty clause, which no assignment satisfies.
                # sympy writes a literal 0 here, which is not a DIMACS literal
                # at all -- 0 terminates a clause -- and the solver refuses it.
                self.data.append(set())
                continue
            self.data.append({self._literal(lit) for lit in clause})

    def add_clauses(self, clauses: Iterable[Iterable[int]]) -> None:
        for clause in clauses:
            self.data.append(set(clause))

    def __repr__(self) -> str:
        return f"EncodedCNF({len(self.data)} clauses, {len(self.encoding)} vars)"


Expression = Union[Boolean, Symbol]

# The solver class, looked up once. _UNSET distinguishes "not yet looked up"
# from "looked up and absent", which a plain None cannot.
_UNSET: Any = object()
_solver_class: Any = _UNSET


def solver_class() -> Any:
    """The native CnfSolver, or None when the extension is missing.

    Looked up inside the function on purpose: importing cfnlint.accel at
    module level changes how the cfnlint package namespace resolves and
    surfaces as mypy no-redef errors in the runner modules, which import a
    function named decode from the package of the same name.
    """
    global _solver_class
    if _solver_class is _UNSET:
        from cfnlint.accel import get

        _solver_class = get("CnfSolver")
    return _solver_class


def decide(cnf: EncodedCNF) -> bool:
    """Whether ``cnf`` is satisfiable.

    ``cnf.data`` is already DIMACS, so nothing is translated. Callers use the
    answer as a truth value, so a bool is enough.
    """
    cls = solver_class()
    if cls is None:
        raise RuntimeError(
            "cfn-lint's native extension is missing, so conditions cannot be "
            "decided. Reinstall cfn-lint; a build without the extension is "
            "not supported."
        )
    return bool(cls(cnf.data).is_satisfiable())
