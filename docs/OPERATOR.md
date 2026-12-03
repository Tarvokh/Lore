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

`scripts/lore-ci.sh` is the single contract definition used by both local runs
and `.github/workflows/lore.yml` (which first runs `cargo fetch --locked`):

```bash
bash scripts/lore-ci.sh
```

For a quick gate only:

```bash
bash scripts/lore-gate.sh . /tmp/lore-gate-scan.json
# With explicit config:
bash scripts/lore-gate.sh . /tmp/lore-gate-scan.json ./lore.toml
```

The gate always runs `cargo run -p lore-cli` from this checkout, never a `lore`
found on `PATH`. All checks are mandatory: `rules`, `structure`, `graph`,
`calls_edges > 0`, an evidence check that counts `edge_added:true` records in
`call_evidence`, a provenance check that requires `edges_without_basis == 0`,
and `lore policy` using the same config path. An inserted edge must declare a
basis: an explicit path, a written receiver fact, or an explicitly labeled
heuristic. A graph whose edges have no audit records cannot be explained by
`lore why`, so it fails just like an empty graph. `heuristic_edges` is printed
for visibility; banning it is a repository policy, not a technical invariant.
Set `[call_graph] max_heuristic_edges` in `lore.toml` to make that count a hard
limit. There is no informational mode — a failing stage exits immediately with
its own code and keeps stderr visible, so a broken analysis cannot be reported
as a pass.

Exit 0 = every check passed. Exit 1 = rule/structure failure, an empty call
graph, edges without evidence, or edges without a declared basis. Exit 2 = no
package data (`rules` or `graph`).

## Config discovery order

1. `--config <PATH>` flag
2. `{scan_json_root}/lore.toml` if scan JSON has `root` field
3. `lore.toml` in cwd, walking up to 64 ancestors
4. Embedded defaults (deny_cycles=true, forbid lore-ir→lore-cli, lore-ir→lore-parser, lore-parser→lore-cli; `max_heuristic_edges` unset)

Example optional sections:

```toml
[path_rules]
forbid = [["src/domain", "src/infra"]]

[call_graph]
max_heuristic_edges = 0
```

Leaving `[call_graph] max_heuristic_edges` unset keeps heuristic edges visible
but non-failing.

## CI Matrix (Linux + Windows)

`.github/workflows/lore.yml` enforces `cargo clippy --workspace --locked --offline -- -D warnings`
and `bash scripts/lore-ci.sh` on both `ubuntu-latest` and `windows-latest`, including
deterministic parallel parse parity (`--jobs 1` == `--jobs 4`), human-friendly
`lore why` selectors, and the `lore impact` contract.

## Mermaid export

```bash
lore graph <scan.json>  # paste into PR description or README
```

## Help

```bash
./target/debug/lore --help          # overview + typical flow
./target/debug/lore scan --help     # scan flags
./target/debug/lore rules --help    # rules + exit codes
./target/debug/lore policy --help   # evidence policy + heuristic cap
./target/debug/lore suggest --help  # proxy-only suggestions
./target/debug/lore diff --help     # diff usage
```

## Exit code meanings

- `rules`: 0 = all pass, 1 = rule failure, 2 = no package data in snapshot
- `policy`: 0 = evidence contract ok, 1 = configured cap/basis failure, 2 = missing provenance
- `suggest`: 0 = success (zero suggestions is a valid answer), 1 = invalid snapshot
- `graph`: 0 = success, 2 = no package data in snapshot
- `diff`: 0 = success (including stamp mismatch), 1 = path not found / invalid JSON / missing units / duplicate UnitId
- `scan`: 0 = success, 1 = fatal error (path not found, no identity root, etc.)
- `structure`: 0 = success, 1 = fatal error
- `history`: 0 = success, 1 = fatal error
