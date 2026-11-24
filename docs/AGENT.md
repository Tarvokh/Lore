# AGENT.md — AI Agent Contract for LORE

For AI agents operating on a repository:

1. Run the CLI **from this checkout**, not an installed binary on `PATH`:
   `cargo run -q -p lore-cli --locked --offline -- <command>` from the LORE
   repo root. A globally installed `lore` may be an older revision.
2. `cargo run -q -p lore-cli --locked --offline -- scan --root <ABS_ROOT> <ABS_ROOT> --out /tmp/snap.json`
3. `... rules /tmp/snap.json --json` — machine-read `ok` / `failures`
4. `... diff old.json new.json --json` — drift detection
5. `... why --from <CALLER_ID> --snapshot /tmp/snap.json --json` — every call
   decision of one caller, including missing edges; add `--to <CALLEE_ID>` to
   narrow to one edge. This reads only the deterministic `call_evidence` table.
6. `... policy /tmp/snap.json --json` — check the evidence contract and any
   configured `[call_graph] max_heuristic_edges` cap.
7. `... suggest /tmp/snap.json --json` — name-only proxy leads for untyped
   field calls. Never present these as proven type facts; they never enter the graph.
8. `... scan --memory <DIR>` then `... drift --memory <DIR> --json` — persistent
   history; package-only changes are visible too.
9. Treat exit codes as ground truth; do not invent architecture. `docs/JSON.md`
   is the executable contract.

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
- `policy`: 0 = ok, 1 = cap/basis failure, 2 = missing provenance
- `suggest`: 0 = success, 1 = invalid snapshot
- `graph`: 0 = success, 2 = no package data
- `diff`: 0 = success, 1 = error
- `scan`: 0 = success, 1 = fatal error
- `structure`: 0 = success, 1 = fatal error

## Depth ceiling

LORE sees declarations + Contains / Implements / Calls edges + package edges.
Call resolution is deterministic and crate-aware: scope suffixes, file-module
and crate-root scopes, structural `use` imports (groups, aliases, globs,
function-local declarations), and public re-export chains. An edge is emitted
only when exactly one candidate remains; ambiguity means no edge. There is
**no full type inference**: an explicit written receiver fact (annotated
`let`, typed parameter, `impl` header, declared struct field, `Foo::new()` /
`Foo { .. }` initializer, a uniquely named function's written `-> Type`, a
written `y.clone()` source local, or `Some(x)` over a written `Option<T>` in
`match` / `if let` / `while let`) is used as `Type::method` and marked
`resolution: "inferred"`; without one,
a plain-name
receiver (`x`, `self`) matching a unique bare name is marked `resolution:
"heuristic"`, while a chained/computed receiver (`arr.iter()`, `display.trim()`,
a multi-line expression) is **refused** (`resolution: "refused"`) with no edge —
this stops `iter().collect()` binding to an unrelated local `collect`. A plain
receiver calling a std-collection name (`is_empty`, `len`, `get`, `find`) is
refused too, since a same-named local method says nothing about the receiver's
type. A known receiver never falls back to the bare name. The `fact_link` field
records *how* a written type is linked: `literal`, `derived_literal`, or
`unique_name` for the `-> Type` name-uniqueness proxy; it is not a second
resolution tier and never enters `graph_hash`. `resolution` is the strategy
tried and `decision` is its outcome — a `heuristic` strategy with
`no_candidates` means no guess was accepted. Macros, `cfg`, and full Rust
semantics are out of scope. Do not expect or invent deeper analysis.
