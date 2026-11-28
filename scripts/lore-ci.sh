#!/usr/bin/env bash
# The single source of truth for the LORE contract. .github/workflows/lore.yml
# fetches locked dependencies and then calls this script, so CI and local runs
# enforce exactly the same checks.
# On Windows, a MinGW toolchain is required by tree-sitter's C code. Prefer
# an already-configured CC, otherwise auto-detect the common MSYS2 install so
# a plain `bash scripts/lore-ci.sh` works from PowerShell too.
set -euo pipefail

if [ -z "${CC:-}" ]; then
    for candidate in /c/msys64/mingw64/bin/gcc.exe /c/msys64/usr/bin/gcc.exe; do
        if [ -x "$candidate" ]; then
            export CC="$candidate"
            export PATH="$(dirname "$candidate"):$PATH"
            break
        fi
    done
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$ROOT"

echo "== lockfile =="
cargo metadata --locked --offline --no-deps --format-version 1 >/dev/null

echo "== contract: docs/JSON.md =="
cargo test --locked --offline -p lore-ir --test constitution

echo "== contract: language-agnostic Parser =="
cargo test --locked --offline -p lore-parser --test parser_contract

echo "== all tests (includes the mutation phase: decoy_return_type_withdraws_the_edge_in_ci) =="
cargo test --workspace --locked --offline

echo "== cli build =="
cargo build -q -p lore-cli --locked --offline

echo "== docs contract =="
bash scripts/lore-docs-check.sh

echo "== script syntax =="
for script in scripts/*.sh; do
    bash -n "$script"
done

echo "== agent sidecar contract =="
bash scripts/agent-contract.sh

echo "== architecture gate =="
OUT="${TMPDIR:-/tmp}/lore-ci-scan.json"
bash scripts/lore-gate.sh . "$OUT"
CALLS=$(grep -o '"calls_edges":[0-9]*' "$OUT" | sed -n '1p' | cut -d: -f2 || true)
if [ -z "$CALLS" ] || [ "$CALLS" -eq 0 ]; then
    echo "call graph is empty: expected at least one Calls edge" >&2
    exit 1
fi

echo "== memory loop: scan -> history -> why =="
# Same rule as the gate: validate this checkout, never an older installed lore.
LORE=(cargo run -q -p lore-cli --locked --offline --manifest-path "$ROOT/Cargo.toml" --)
MEM_DIR="${TMPDIR:-/tmp}/lore-ci-memory"
SNAP="${TMPDIR:-/tmp}/lore-ci-memory-scan.json"
rm -rf "$MEM_DIR"
"${LORE[@]}" scan --root . . --max-hotspots 0 --memory "$MEM_DIR" >/dev/null
"${LORE[@]}" scan --root . . --max-hotspots 0 --memory "$MEM_DIR" >/dev/null
# Count graph_hash *values*, not the string "graph_hash" — a unit can be
# named graph_hash (e.g. ArchitectureGraph::graph_hash), which would skew a
# naive grep -o count.
SNAPSHOTS=$(grep -o '"graph_hash":"[0-9a-f]\{64\}"' "$MEM_DIR/memory.json" | wc -l | tr -d ' ' || true)
if [ "$SNAPSHOTS" -ne 1 ]; then
    echo "memory dedupe failed: expected 1 snapshot, got $SNAPSHOTS" >&2
    exit 1
fi
"${LORE[@]}" scan --root . . --max-hotspots 0 --out "$SNAP" >/dev/null

# Pick a unit from a tracked source file. The first unit can belong to a new,
# untracked file (no git history), which would make the reason-persistence
# check below correctly record zero reasons for the wrong reason.
UNIT=$(tr ',' '\n' < "$SNAP" |
    grep -B3 '"file_path":"lore-ir/src/graph.rs"' |
    grep -o '"id":"[0-9a-f]\{64\}"' |
    sed -n '1p' |
    sed -E 's/"id":"([0-9a-f]+)"/\1/' || true)
if [ -z "$UNIT" ]; then
    echo "no unit id found in scan JSON" >&2
    exit 1
fi

# Edge explanations must come from the call_evidence side table alone.
EDGE_FROM=$(tr ',' '\n' < "$SNAP" |
    grep -A1 '"decision":"edge"' |
    grep -o '"from":"[0-9a-f]\{64\}"' |
    sed -n '1p' |
    sed -E 's/"from":"([0-9a-f]+)"/\1/' || true)
EDGE_TO=$(tr ',' '\n' < "$SNAP" |
    grep -A2 '"decision":"edge"' |
    grep -o '"to":"[0-9a-f]\{64\}"' |
    sed -n '1p' |
    sed -E 's/"to":"([0-9a-f]+)"/\1/' || true)
if [ -z "$EDGE_FROM" ] || [ -z "$EDGE_TO" ]; then
    echo "no call evidence edge found in scan JSON" >&2
    exit 1
fi
"${LORE[@]}" why --from "$EDGE_FROM" --to "$EDGE_TO" --snapshot "$SNAP" --json >/dev/null
# Call-site form must also explain decisions that deliberately emitted no edge.
CALLEE_WHY=$("${LORE[@]}" why --from "$EDGE_FROM" --snapshot "$SNAP" --json)
if ! printf '%s' "$CALLEE_WHY" | grep -q '"decision_counts"'; then
    echo "call-site explanation missing decision_counts" >&2
    exit 1
fi
"${LORE[@]}" history "$UNIT" --memory "$MEM_DIR" --json >/dev/null
"${LORE[@]}" why --unit "$UNIT" --memory "$MEM_DIR" --limit 1 >/dev/null

echo "== reason persistence + drift =="
"${LORE[@]}" why --unit "$UNIT" --memory "$MEM_DIR" --limit 1 --record --json >/dev/null
# Re-recording the same reason must add nothing (content-derived dedupe).
ORIGIN=$("${LORE[@]}" why --unit "$UNIT" --memory "$MEM_DIR" --limit 1 --json | grep -o '"origin":"memory"' || true)
if [ "$ORIGIN" != '"origin":"memory"' ]; then
    echo "persisted reason was not served from memory" >&2
    exit 1
fi
"${LORE[@]}" drift --memory "$MEM_DIR" --json >/dev/null

echo "LORE CONTRACT OK"
