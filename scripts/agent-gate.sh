#!/usr/bin/env bash
set -euo pipefail

# Agent gate wrapper: runs Lore gates and emits a machine-readable verdict.
# Usage: scripts/agent-gate.sh [root] [out_json] [verdict_json]

ROOT="${1:-.}"
OUT="${2:-.lore/agent/state/gate-scan.json}"
VERDICT="${3:-.lore/agent/state/gate-verdict.json}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
mkdir -p "$(dirname "$OUT")" "$(dirname "$VERDICT")"

set +e
GATE_OUTPUT="$("$SCRIPT_DIR/lore-gate.sh" "$ROOT" "$OUT" 2>&1)"
GATE_CODE=$?
set -e

PYTHON_BIN=""
for c in python python3 py; do
  if command -v "$c" >/dev/null 2>&1; then PYTHON_BIN="$c"; break; fi
done
if [ -z "$PYTHON_BIN" ]; then
  echo "{\"schema_version\":1,\"gate\":\"scripts/lore-gate.sh\",\"exit_code\":127,\"ok\":false,\"error\":\"python not found\"}" > "$VERDICT"
  echo "agent-gate: python/python3/py not found" >&2
  exit 127
fi

"$PYTHON_BIN" - "$OUT" "$VERDICT" "$GATE_CODE" "$GATE_OUTPUT" <<'PY'
import json, sys, pathlib, re
out, verdict, code, gate_output = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
p = pathlib.Path(out)
data = json.loads(p.read_text(encoding='utf-8')) if p.exists() else {}
prov = data.get('provenance', {}) if isinstance(data, dict) else {}
heur = prov.get('heuristic_edges')
ewb = prov.get('edges_without_basis')
calls = data.get('calls_edges')
gate_ok = code == 0
invariants = {
    'gate_pass': gate_ok,
    'edges_without_basis_zero': ewb == 0,
    'calls_edges_present': isinstance(calls, int) and calls > 0,
}
v = {
    'schema_version': 1,
    'gate': 'scripts/lore-gate.sh',
    'exit_code': code,
    'ok': gate_ok and all(invariants.values()),
    'invariants': invariants,
    'metrics': {
        'calls_edges': calls,
        'heuristic_edges': heur,
        'edges_without_basis': ewb,
    },
    'output_tail': gate_output[-4000:],
}
pathlib.Path(verdict).write_text(json.dumps(v, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')
print(json.dumps(v, ensure_ascii=False))
sys.exit(0 if v['ok'] else 1)
PY
