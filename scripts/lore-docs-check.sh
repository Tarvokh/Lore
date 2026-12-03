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

# Guard ARCHITECTURE.md and DESIGN.md against stale scope contradictions.
for doc in ARCHITECTURE.md DESIGN.md; do
    [ -f "$doc" ] || fail "missing $doc"
    if grep -Fq "only the Rust tree-sitter backend ships" "$doc"; then
        fail "$doc contradicts current contract: both Rust and Go frontends ship"
    fi
    if grep -Fq "parallel scan" "$doc" && grep -Fq "OUT:" "$doc"; then
        if grep -E "OUT:.*parallel scan" "$doc" >/dev/null; then
            fail "$doc contradicts current contract: deterministic parallel scan (--jobs) is implemented"
        fi
    fi
done

echo "docs-check: ok"
