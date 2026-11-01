#!/usr/bin/env bash
set -euo pipefail

ROOT="${1:-.}"
OUT="${2:-/tmp/lore-gate-scan.json}"
CONFIG="${3:-}"

# Use lore on PATH if available, otherwise cargo run from repo root
if command -v lore >/dev/null 2>&1; then
    LORE="lore"
else
    LORE="cargo run -q -p lore-cli --"
fi

# Build rules args
RULES_ARGS=("$OUT")
if [ -n "$CONFIG" ]; then
    RULES_ARGS+=("--config" "$CONFIG")
fi

# Scan
$LORE scan --root "$ROOT" "$ROOT" --max-hotspots 0 --out "$OUT"

# Rules (propagate exit code)
$LORE rules "${RULES_ARGS[@]}" || exit $?

# Structure (informational)
$LORE structure "$OUT" 2>/dev/null || true

# Graph (informational)
$LORE graph "$OUT" 2>/dev/null || true
