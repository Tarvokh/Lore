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

LORE records structure, package layers, drift over time, and a deterministic call graph for Rust workspaces.
It emits auditable `call_evidence` for call decisions, but it is **not a typechecker**, **not full Rust semantics**, and **not a security scanner**.

## Quick start

```bash
lore scan --root . . --out snap.json
lore rules snap.json
lore policy snap.json
lore why --from <CALLER_ID> --snapshot snap.json
lore suggest snap.json
lore graph snap.json
lore diff old.json snap.json
bash scripts/lore-gate.sh .
```

## Depth ceiling

Deterministic syntax-only call graph with cargo-metadata crate facts and auditable `call_evidence`; no full Rust semantics, no Python, no UI. Explain any emitted or missing edge with `lore why --from <CALLER_ID> --snapshot snap.json` (add `--to <CALLEE_ID>` to narrow). `lore suggest` emits only labeled `proxy_unique_method_owner` leads; it never changes the graph. `lore policy` checks the evidence contract and the optional `[call_graph] max_heuristic_edges` cap.

## Routine

See `docs/OPERATOR.md` for the full routine and exit code meanings.
