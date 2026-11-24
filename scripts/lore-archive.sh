#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="${1:-.}"
ARCHIVE_DIR="${2:-}"

# Resolve repo root to absolute
REPO_ROOT="$(cd "$REPO_ROOT" && pwd)"

# Determine archive dir
if [ -z "$ARCHIVE_DIR" ]; then
    if [ -w "$REPO_ROOT/snaps" ]; then
        ARCHIVE_DIR="$REPO_ROOT/snaps"
    else
        REPO_NAME="$(basename "$REPO_ROOT")"
        ARCHIVE_DIR="/tmp/lore-snaps/$REPO_NAME"
    fi
fi

mkdir -p "$ARCHIVE_DIR"

# Determine filename (handle same-day collision)
DATE="$(date +%Y-%m-%d)"
FILENAME="$DATE.json"
if [ -f "$ARCHIVE_DIR/$FILENAME" ]; then
    FILENAME="$(date +%Y-%m-%dT%H%M).json"
fi

OUT="$ARCHIVE_DIR/$FILENAME"

# Resolve this script's own repository (independent of the caller's cwd).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
LORE_REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

# Always use this checkout's locked CLI. A `lore` on PATH may be an older
# release and would make the archive depend on the machine, not the revision.
LORE=(cargo run -q -p lore-cli --locked --offline --manifest-path "$LORE_REPO_ROOT/Cargo.toml" --)

# Scan with absolute root for identity stability
"${LORE[@]}" scan --root "$REPO_ROOT" "$REPO_ROOT" --max-hotspots 0 --out "$OUT" >/dev/null 2>&1

# Print summary line
UNITS=$(python3 -c "import json; print(json.load(open('$OUT'))['unit_count'])" 2>/dev/null || echo "?")
echo "archived: $OUT (units=$UNITS)"
