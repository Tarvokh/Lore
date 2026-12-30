#!/usr/bin/env bash
# Keep the cargo build directory within a fixed size budget.
#
# Rule: before a build, if the target directory is larger than the budget,
# delete it. Cargo rebuilds what it needs from source, so nothing is lost but
# time. Stale artifacts from old compiler settings, old dependency versions
# and old test binaries are never reused by cargo; without this rule they
# accumulate across rebuilds (a local Lore tree reached 33 GB of them while
# its source was 28 MB).
#
# Budget: LORE_TARGET_MAX_MB (default 4096). Target directory:
# CARGO_TARGET_DIR if set, else <repo>/target.
# Usage: bash scripts/lore-target-guard.sh   (lore-ci.sh calls it first)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
BUDGET_MB="${LORE_TARGET_MAX_MB:-4096}"
[ -d "$TARGET" ] || exit 0
USED_MB="$(du -sm "$TARGET" | cut -f1)"
if [ "$USED_MB" -gt "$BUDGET_MB" ]; then
    echo "target-guard: $TARGET is ${USED_MB} MB, over the ${BUDGET_MB} MB budget; removing it"
    rm -rf "$TARGET"
else
    echo "target-guard: $TARGET is ${USED_MB} MB (budget ${BUDGET_MB} MB)"
fi
