#!/usr/bin/env bash
# Rebuild the frozen parity oracle from a pre-native revision (PyYAML + sympy).
#   tools/parity/regen.sh [<rev>]
# <rev> defaults to the merge base of upstream/main and HEAD, i.e. the code the
# native branches were cut from. After rebasing the native branches onto a newer
# upstream, pass that new base so the oracle and the branch differ only by the
# native code. Needs git and python3 (>=3.11) with network for pip.
# Writes into this repo's test/fixtures/parity/. Scratch lives under ${TMPDIR:-/tmp}.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(git -C "$here" rev-parse --show-toplevel)
rev=${1:-$(git -C "$repo" merge-base upstream/main HEAD)}
work=$(mktemp -d "${TMPDIR:-/tmp}/parity-oracle.XXXXXX")
trap 'git -C "$repo" worktree remove --force "$work/src" 2>/dev/null || true; rm -rf "$work"' EXIT
git -C "$repo" worktree add --detach "$work/src" "$rev" >/dev/null
python3 -m venv "$work/venv"
"$work/venv/bin/pip" install -q -e "$work/src"
(cd "$work/src" && PYTHONHASHSEED=0 "$work/venv/bin/python" "$here/make_oracle.py" \
  --out "$repo/test/fixtures/parity")
