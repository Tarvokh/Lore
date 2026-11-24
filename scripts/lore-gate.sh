#!/usr/bin/env bash
set -euo pipefail

ROOT="${1:-.}"
OUT="${2:-/tmp/lore-gate-scan.json}"
CONFIG="${3:-}"

# Always build and use the binary from this checkout. A `lore` installed on
# PATH may be an older release and must never decide whether this revision
# passes the gate.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LORE_REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
LORE=(cargo run -q -p lore-cli --locked --offline --manifest-path "$LORE_REPO_ROOT/Cargo.toml" --)

# Build shared config args. The same optional lore.toml governs package rules
# and the optional call_graph heuristic cap.
CONFIG_ARGS=()
if [ -n "$CONFIG" ]; then
    CONFIG_ARGS+=("--config" "$CONFIG")
fi
RULES_ARGS=("$OUT")
# Bash 4.3 treats an empty "${ARRAY[@]}" expansion as unbound under `set -u`.
if [ "${#CONFIG_ARGS[@]}" -gt 0 ]; then
    RULES_ARGS+=("${CONFIG_ARGS[@]}")
fi

# Scan
"${LORE[@]}" scan --root "$ROOT" "$ROOT" --max-hotspots 0 --out "$OUT"

# Every stage below is part of the contract. An `|| true` here used to let a
# broken structure/graph command print nothing and still return success, which
# made a failed analysis look like a passed gate. stderr stays visible so the
# reason for a failure is explainable.
"${LORE[@]}" rules "${RULES_ARGS[@]}" || exit $?
"${LORE[@]}" structure "$OUT" || exit $?
"${LORE[@]}" graph "$OUT" || exit $?

# An empty call graph is not a passing architecture: it usually means the scan
# missed the tree, not that the tree has no calls. Keep this assertion in the
# gate itself so a direct `lore-gate.sh` run cannot report success on it.
CALLS=$(grep -o '"calls_edges":[0-9]*' "$OUT" | sed -n '1p' | cut -d: -f2 || true)
if [ -z "$CALLS" ] || [ "$CALLS" -eq 0 ]; then
    echo "lore-gate: no Calls edges in $OUT; refusing to pass an empty call graph" >&2
    exit 1
fi

# A non-empty graph is still not explainable unless its audit side table is
# present. Each inserted edge records `edge_added:true` in `call_evidence`;
# fewer such records than graph edges means `lore why` cannot account for the
# graph and the analysis must not pass. Counts may legitimately be higher
# because duplicate call sites collapse into one graph edge.
EVIDENCED=$(grep -o '"edge_added"[[:space:]]*:[[:space:]]*true' "$OUT" | wc -l | tr -d '[:space:]' || true)
EVIDENCED=${EVIDENCED:-0}
if [ "$EVIDENCED" -lt "$CALLS" ]; then
    echo "lore-gate: only $EVIDENCED evidenced edges for $CALLS Calls edges in $OUT; refusing to pass unexplainable edges" >&2
    exit 1
fi

# Provenance-aware check. An inserted edge must declare a basis: an explicit
# path (`exact`), a written receiver fact (`inferred` with a non-`none`
# `fact_link`), or an explicitly labeled `heuristic` guess. `refused` edges or
# untyped `inferred` edges are inconsistent evidence and fail the gate.
# Banning heuristic edges outright is a repository policy, not a technical
# invariant, so the count is reported here rather than enforced.
NO_BASIS=$(grep -o '"edges_without_basis":[0-9]*' "$OUT" | sed -n '1p' | cut -d: -f2 || true)
if [ -z "$NO_BASIS" ]; then
    echo "lore-gate: $OUT has no provenance block; refusing to pass an unauditable scan" >&2
    exit 1
fi
if [ "$NO_BASIS" -ne 0 ]; then
    echo "lore-gate: $NO_BASIS inserted edges have no declared basis in $OUT; refusing to pass" >&2
    exit 1
fi
HEURISTIC=$(grep -o '"heuristic_edges":[0-9]*' "$OUT" | sed -n '1p' | cut -d: -f2 || true)
echo "lore-gate: heuristic_edges=${HEURISTIC:-?} (declared guesses are visible, not silently banned)"

# Optional repository policy. Unset means the count above is informational;
# `max_heuristic_edges` in lore.toml turns it into a hard, explainable limit.
POLICY_ARGS=("$OUT")
if [ "${#CONFIG_ARGS[@]}" -gt 0 ]; then
    POLICY_ARGS+=("${CONFIG_ARGS[@]}")
fi
"${LORE[@]}" policy "${POLICY_ARGS[@]}" || exit $?
