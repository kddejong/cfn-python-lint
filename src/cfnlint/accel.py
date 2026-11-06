"""
Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0
"""

from __future__ import annotations

import logging
from typing import Any

LOGGER = logging.getLogger(__name__)

#: The native module, or None when it could not be loaded.
_module: Any = None

#: Why the native module is unavailable. None when it loaded.
unavailable_reason: str | None = None

try:
    from cfnlint import _cfn_lint_rs as _native  # type: ignore[attr-defined]

    _module = _native
except ImportError as e:  # pragma: no cover - depends on how the wheel was built
    unavailable_reason = str(e)


def is_available() -> bool:
    """Whether the native acceleration module loaded."""
    return _module is not None


def get(name: str) -> Any | None:
    """Return a native function, or None when it or the module is absent."""
    return getattr(_module, name, None) if _module is not None else None


def build_info() -> str:
    """One line for `--info`, so a user can tell which path is in use.

    PyYAML and sympy both degrade silently when their compiled backends are
    missing, which makes a slow run indistinguishable from a normal one. Say
    it out loud instead.
    """
    if _module is None:
        return f"cfn-lint native acceleration: unavailable ({unavailable_reason})"
    version, abi = _module.build_info()
    return f"cfn-lint native acceleration: active (cfn-lint-rs {version}, {abi})"


def log_build_info() -> None:
    LOGGER.info(build_info())
