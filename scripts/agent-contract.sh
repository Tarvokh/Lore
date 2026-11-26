#!/usr/bin/env bash
set -euo pipefail

# Agent governance contract, invoked by scripts/lore-ci.sh.
# Both the sidecar unit tests and the CI-facing playbook check are mandatory.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

export PYTHONDONTWRITEBYTECODE=1

PYTHON_BIN=""
for c in python python3 py; do
  if command -v "$c" >/dev/null 2>&1; then PYTHON_BIN="$c"; break; fi
done
if [ -z "$PYTHON_BIN" ]; then
  echo "agent-contract: python/python3/py not found" >&2
  exit 127
fi

echo "== agent sidecar: unit tests =="
"$PYTHON_BIN" "$SCRIPT_DIR/test_agent_sidecar.py"

echo "== agent sidecar: playbook contract =="
"$PYTHON_BIN" "$SCRIPT_DIR/agent_playbook.py" check-contract --cwd "$ROOT"
