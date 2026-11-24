#!/usr/bin/env bash
set -euo pipefail

# Resolve repo root relative to this script.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

cd "$REPO_ROOT"

echo "Installing LORE CLI as 'lore' from $REPO_ROOT..."
echo "  (using --path lore-cli --locked, NOT bare cargo install)"
cargo install --path lore-cli --locked --offline --force

echo ""
echo "Installed. Ensure ~/.cargo/bin is on your PATH:"
echo '  export PATH="$HOME/.cargo/bin:$PATH"'
echo ""
echo "Then run:"
echo "  lore --help"
echo "  lore check ."
