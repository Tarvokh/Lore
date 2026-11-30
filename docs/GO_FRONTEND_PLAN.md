# Go Frontend Plan (measured spike, not preference)

**Status:** plan only — no Go code has been added yet.
**Why Go first:** highest ratio of syntax-proven facts per line of code, closest
mental model to Rust's proof engine, and a real `go.mod`-backed module identity.
Python is deliberately deferred: it is a valuable *refusal-heavy* conformance
case, but a weak first demonstration that the pipeline emits correct edges in a
second language.

**Non-negotiables:** frozen IR unchanged (`SemanticUnit` 8 fields, `Edge`
`{id,from,to,kind}`); `graph_hash` semantics unchanged; no silent heuristic;
`docs/JSON.md` remains the JSON contract; `scripts/lore-ci.sh` is not weakened;
no `game/` commit; no `Lore.tar.gz` modification.

---

## Phase 0 — Decisions before code

| Decision | Rule |
|---|---|
| Frontend per file | `.go` ⇒ GoParser, `.rs` ⇒ RustParser, `--frontend` overrides both |
| Project identity | nearest `go.mod` (mirrors `Cargo.toml`), module path from `module ...` |
| Provable | typed params/locals, struct fields, concrete method calls, package-qualified calls, import aliases |
| Refused | interface dispatch, `reflect`, `go`/`defer` as `Calls`, unwritten generic args, ambiguous embedding |
| Frozen contracts | untouched; any new `ParseResult` field is `#[serde(default)]` and documented |

Exit: `docs/FRONTENDS.md` gains a Go row; `FRONTEND_CONTRACT_VERSION` stays 1
unless semantics change.

## Phase 1 — Skeleton backend

- `lore-parser/src/go.rs` implements `Parser`: `language_name() -> "go"`,
  `parse(path, source) -> Result<ParseResult, ParserError>`.
- **Gate first:** `tree-sitter-go` must be available offline. If not, stop and
  report before touching Cargo.
- `pub use go::GoParser` in `lore-parser/src/lib.rs`.
- `lore-parser/tests/parser_contract.rs` gains a real second backend:
  determinism, purity, path-scoped identity.

## Phase 2 — Syntax facts into side tables

| Go syntax | ParseResult field |
|---|---|
| `package foo` | UnitScope / module scope |
| `import "x"`, `import a "x"` | `UseDecl` with alias |
| `func f(x T)`, `var x T` | `LocalBinding` (Annotation) |
| `struct { F T }` | `FieldType` |
| `func (r T) M()` | Method unit + receiver_scope |
| `x.M()` | `UnresolvedCall` with receiver text |
| `go.mod require` | package edges (CLI side, not parser) |

The parser stays pure: `(path, source)` only. No `go list`, no build, no clock.

## Phase 3 — CLI frontend selection

- `scan.rs` selects parser by extension or `--frontend`.
- identity root: `go.mod` for Go, `Cargo.toml` for Rust.
- `CrateMap` generalizes to a module map with a labelled source
  (`cargo_metadata` / `go_mod`) in evidence.
- package edges from `require`, sorted deterministically.
- cache fingerprint includes frontend selection.

## Phase 4 — Resolution adaptations

- concretely typed receiver ⇒ direct `Type::method` lookup.
- interface receiver ⇒ `refused`; no dyn-like guessing.
- generics: only fully written concrete args (same rules as D5/D6).
- std calls via import alias ⇒ scoped tiers, never bare heuristic.
- adversarial corpus `game/cases/go_*` with `@expect`; promote key cases to a
  committed test file.

## Phase 5 — Gates and measurement

- before/after: `edges_without_basis=0`, `heuristic_edges` visible, decision
  counts, zero false edges.
- `go_contract.rs` in CI; `parser_contract` includes Go.
- `lore-ci.sh` stays the single CI contract, unweakened.
- `docs/JSON.md` documents `crate_source: "go_mod"`.

## Phase 6 — GUI

- breadcrumb shows `FRONTEND go`; gate chip shows conformance; blueprint groups
  by Go package.
- GUI reads Lore only — it never becomes a second source of truth.

---

## Risks to acknowledge

- offline availability of `tree-sitter-go` — check before any Cargo change.
- Go build tags / generated code: any `//go:build`/`// +build` constraint or GOOS/GOARCH filename-implied constraint without build context is excluded conservatively (proof-first). Explicit `--goos/--goarch/--go-tag` evaluates constraints; unknown/unsatisfied constraints remain excluded.
- same package name in two directories ⇒ scoped tiers, never a guess.
- pointer receivers `(*T).M` vs `T.M` ⇒ separate proof rules.
- no `go list` in the hot path ⇒ read `go.mod` directly, deterministically.

## Acceptance

conformance PASS · `edges_without_basis=0` · `calls_edges>0` fully evidenced ·
cache == no-cache · CI green · zero frozen-contract changes without approval.

## Explicitly out of scope

no new IR shape · no silent heuristic · no gate weakening · no `game/` commit ·
no `Lore.tar.gz` modification.
