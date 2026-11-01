# AGENT.md — AI Agent Contract for LORE

For AI agents operating on a repository:

1. `cargo install --path lore-cli --force` (once, from LORE repo root)
2. `export PATH="$HOME/.cargo/bin:$PATH"`
3. `lore scan --root <ABS_ROOT> <ABS_ROOT> --out /tmp/snap.json`
4. `lore rules /tmp/snap.json --json` — machine-read `ok` / `failures`
5. `lore diff old.json new.json --json` — drift detection
6. Treat exit codes as ground truth; do not invent architecture

## Rules JSON contract (stable fields)

```json
{
  "ok": true,
  "config": "/path/to/lore.toml",
  "config_warnings": [],
  "failures": [],
  "checked_rules": ["no_package_cycles", "ir_does_not_depend_upward", "parser_does_not_depend_on_cli"]
}
```

`config_warnings` lists forbid endpoints that name packages not present in the snapshot.
`--strict-config` promotes those warnings to failures (exit 1).

## Exit codes

- `rules`: 0 = ok, 1 = fail, 2 = no package data
- `graph`: 0 = success, 2 = no package data
- `diff`: 0 = success, 1 = error
- `scan`: 0 = success, 1 = fatal error
- `structure`: 0 = success, 1 = fatal error

## Depth ceiling

LORE sees declarations + Contains edges + package edges only.
No call graph, no type resolution, no full Rust semantics.
Do not expect or invent deeper analysis.
