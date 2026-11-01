# LORE — Structural memory for Rust codebases

## Install (do this first)

```bash
cargo install --path lore-cli --force
export PATH="$HOME/.cargo/bin:$PATH"
lore --help
```

Or use the helper script:

```bash
bash scripts/install-lore.sh
```

**Do not run `cargo install --force` from the workspace root** — the root is a virtual manifest.
Always use `--path lore-cli`.

## What LORE is

LORE records structure, package layers, and drift over time for Rust workspaces.
It is not a typechecker, not a security scanner, not a call-graph engine.

## Quick start

```bash
lore scan --root . . --out snap.json
lore rules snap.json
lore graph snap.json
lore diff old.json snap.json
bash scripts/lore-gate.sh .
```

## Depth ceiling

No call graph, no full Rust semantics, no Python, no UI.

## Routine

See `docs/OPERATOR.md` for the full routine and exit code meanings.
