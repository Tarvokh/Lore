#!/usr/bin/env bash
# Guard against stale public claims drifting away from the actual contract.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$ROOT"

fail() {
    echo "docs-check: $*" >&2
    exit 1
}

README="README.md"
[ -f "$README" ] || fail "missing $README"

if grep -Fq "not a call-graph engine" "$README"; then
    fail "README contradicts current contract: LORE has a deterministic, evidence-backed call graph"
fi

grep -Fqi "deterministic" "$README" || fail "README must describe the call graph as deterministic"
grep -Fqi "call graph" "$README" || fail "README must state that LORE includes a call graph"
grep -Fq "not a typechecker" "$README" || fail "README must state that LORE is not a typechecker"
grep -Fqi "call_evidence" "$README" || fail "README must mention auditable call_evidence"

echo "docs-check: ok"
