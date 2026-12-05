"""
Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
SPDX-License-Identifier: MIT-0
"""

from __future__ import annotations

import fileinput
import logging
import sys
from typing import Any, NamedTuple

import cfnlint._cfn_lint_rs as _cfn_lint_rs
from cfnlint.decode.mark import Mark
from cfnlint.rules import Match
from cfnlint.rules.errors import ParseError

# CloudFormation rejects YAML aliases; the AWS CLI "package" command and SAM
# resolve them client-side, so cfn-lint resolves them too. A small template
# using nested aliases ("billion laughs") can expand to an exponentially large
# structure that exhausts CPU in any consumer that walks the template. The
# parser enforces this cap, and it is read from there so the two cannot drift.
_MAX_EXPANDED_NODES = _cfn_lint_rs.MAX_EXPANDED_NODES

LOGGER = logging.getLogger(__name__)


class YamlAlias(NamedTuple):
    """A YAML alias ("*name") used in the source template"""

    name: str
    path: list[str | int]
    start_mark: Mark
    end_mark: Mark


class CfnParseError(Exception):
    """
    Error thrown when the template contains Cfn Error
    """

    def __init__(self, filename, errors, character: int | None = None):
        if isinstance(errors, Match):
            errors = [errors]

        super().__init__(errors[0].message)

        self.filename = filename
        self.matches = errors
        # code point of a character YAML does not allow: decode.py retries
        # the source as JSON, which allows U+007F to U+009F
        self.character = character


class YamlParseError(Exception):
    """A YAML scan or parse failure.

    Carries ``problem`` and ``problem_mark`` because decode.py reads the first
    to decide whether to retry the source as JSON and the second to place the
    error, which is the shape PyYAML's ScannerError and ParserError had.
    """

    def __init__(self, problem: str, line: int, column: int) -> None:
        super().__init__(problem)
        self.problem = problem
        self.problem_mark = Mark(line, column)


def build_match(filename, message, line_number, column_number, key):
    return Match.create(
        message=message,
        filename=filename,
        rule=ParseError(),
        linenumber=line_number + 1,
        columnnumber=column_number + 1,
        linenumberend=line_number + 1,
        columnnumberend=column_number + 1 + len(key),
    )


def _duplicate_matches(filename, duplicates) -> list[Match]:
    """Matches for repeated mapping keys.

    The original occurrence is reported only alongside the FIRST repeat,
    because PyYAML's check was per-mapping rather than per-key: three
    occurrences of one key give three matches, not four.
    """
    matches: list[Match] = []
    for key, first, repeat in duplicates:
        text = str(key)
        places = [repeat] if matches else [first, repeat]
        for line, column in places:
            matches.append(
                build_match(
                    filename=filename,
                    message=f"Duplicate found {key!r} (line {line + 1})",
                    line_number=line,
                    column_number=column,
                    key=text,
                )
            )
    return matches


def loads(yaml_string, fname=None) -> Any:
    """
    Load the given YAML string
    """
    try:
        # a dict keeps only the last of a repeated key, so the duplicates have
        # to be read off the parse tree before it is materialised
        duplicates = _cfn_lint_rs.parse_duplicates(yaml_string, False)
        if duplicates:
            raise CfnParseError(fname, _duplicate_matches(fname, duplicates))
        return _cfn_lint_rs.parse(yaml_string, False)
    except CfnParseError:
        raise
    except _cfn_lint_rs.YamlParseError as err:
        # let decode.py mark it, and decide whether to retry the source as JSON
        problem, line, column = err.args
        raise YamlParseError(problem, line, column) from err
    except _cfn_lint_rs.InvalidCharacterError as err:
        message, character = err.args
        raise CfnParseError(
            fname,
            [
                build_match(
                    filename=fname,
                    message=f"Template could not be parsed: {message}",
                    line_number=0,
                    column_number=0,
                    key="",
                )
            ],
            character,
        ) from err
    except _cfn_lint_rs.TemplateTooLargeError as err:
        raise CfnParseError(
            fname,
            [
                build_match(
                    filename=fname,
                    message=str(err),
                    line_number=0,
                    column_number=0,
                    key="",
                )
            ],
        ) from err
    except _cfn_lint_rs.MappingKeyError as err:
        message, line, column = err.args
        raise CfnParseError(
            fname,
            [
                build_match(
                    filename=fname,
                    message=message,
                    line_number=line,
                    column_number=column,
                    key="",
                )
            ],
        ) from err
    except Exception as exc:
        raise CfnParseError(
            fname,
            [
                build_match(
                    filename=fname,
                    message=f"Template could not be parsed: {str(exc)}",
                    line_number=0,
                    column_number=0,
                    key="",
                )
            ],
        ) from exc


def load(filename):
    """
    Load the given YAML file
    """

    content = ""

    if (filename is None) and (not sys.stdin.isatty()):
        filename = "-"  # no filename provided, it's stdin
        fileinput_args = {"files": filename, "encoding": "utf-8"}
        with fileinput.input(**fileinput_args) as f:
            for line in f:
                content = content + line
    else:
        with open(filename, encoding="utf-8") as fp:
            content = fp.read()

    return loads(content, filename)
