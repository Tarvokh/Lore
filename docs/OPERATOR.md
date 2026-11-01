# OPERATOR.md

## Install

```bash
cargo install --path lore-cli --force
# ensure ~/.cargo/bin is on PATH
export PATH="$HOME/.cargo/bin:$PATH"
lore --help
```

Or use the helper script:

```bash
bash scripts/install-lore.sh
```

## Routine structural check (weekly)

```bash
cargo run -q -p lore-cli -- scan --root . . --max-hotspots 0 --out /tmp/s.json
cargo run -q -p lore-cli -- structure /tmp/s.json
cargo run -q -p lore-cli -- rules /tmp/s.json        # exit 0 = pass, 1 = fail, 2 = no package data
cargo run -q -p lore-cli -- graph /tmp/s.json       # paste Mermaid into PR/README
cargo run -q -p lore-cli -- diff <old-snapshot.json> /tmp/s.json
cargo test --workspace
```

## CI

```bash
bash scripts/lore-gate.sh . /tmp/lore-gate-scan.json
# With explicit config:
bash scripts/lore-gate.sh . /tmp/lore-gate-scan.json ./lore.toml
```

Exit 0 = all package rules pass. Exit 1 = rule failure. Exit 2 = no package data.

## Config discovery order

1. `--config <PATH>` flag
2. `{scan_json_root}/lore.toml` if scan JSON has `root` field
3. `lore.toml` in cwd, walking up to 64 ancestors
4. Embedded defaults (deny_cycles=true, forbid lore-ir→lore-cli, lore-ir→lore-parser, lore-parser→lore-cli)

## Mermaid export

```bash
lore graph <scan.json>  # paste into PR description or README
```

## Help

```bash
./target/debug/lore --help          # overview + typical flow
./target/debug/lore scan --help     # scan flags
./target/debug/lore rules --help    # rules + exit codes
./target/debug/lore diff --help     # diff usage
```

## Exit code meanings

- `rules`: 0 = all pass, 1 = rule failure, 2 = no package data in snapshot
- `graph`: 0 = success, 2 = no package data in snapshot
- `diff`: 0 = success (including stamp mismatch), 1 = path not found / invalid JSON / missing units / duplicate UnitId
- `scan`: 0 = success, 1 = fatal error (path not found, no identity root, etc.)
- `structure`: 0 = success, 1 = fatal error
- `history`: 0 = success, 1 = fatal error
