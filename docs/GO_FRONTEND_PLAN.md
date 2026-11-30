# Go Frontend Plan (measured, proof-first)

**Status:** Go frontend implemented and measured on real corpora (including go.work repos). Work continues only on corpus-justified, provable gaps.
**Non-negotiables:** frozen IR unchanged (`SemanticUnit` 8 fields, `Edge {id,from,to,kind}`); `graph_hash` semantics unchanged; no silent heuristic; `docs/JSON.md` remains the JSON contract; `scripts/lore-ci.sh` is not weakened; no `game/` commit; no `Lore.tar.gz` modification.

---

## Implemented

| Area | State |
|---|---|
| Frontend selection | `.go` -> GoParser, `.rs` -> RustParser, `--frontend` overrides |
| Project identity | nearest `go.mod`; `go.work` discovered/reported; module path from `module ...`; replace/replace chains resolved; `project_roots` reports `cargo/cargo_metadata/go_mod/go_work` |
| Parse facts | package, imports/aliases, typed params/locals/fields, method receivers, calls, `go`/`defer` as calls (scheduled_refused), struct/field facts |
| Build context | `--goos/--goarch/--go-tag`; `//go:build` expr eval (&&/\|\|/!/()); GOOS/GOARCH filename constraints; `ignore` never satisfied; unknown/unsatisfied excluded; old `// +build` conservatively excluded even with explicit context unless corpus-justified support is added |
| Resolution | typed receiver lookup, package-qualified calls, import aliases, Go package scoping (dir+package name), Go methods excluded from scoped function index, nested go.mod ownership prevents parent-module key collisions |
| Refusals | interface dispatch, `reflect`, `go`/`defer` edge creation, unwritten generic args, ambiguous embedding, function/method values, indirect calls, receiver conflicts, unproven typed receivers |
| JSON/GUI | additive `frontend`, `root_path`, `project_roots`, `frontends`, `build_context`; GUI shows read-only project/build/refusal summary as consumer |

## Proven Corpus Results

- `kubernetes-sigs/kustomize` (go.work, 780 files / 5166 units): `ambiguous 0`, `basis=0`, `heur=0`
- `open-telemetry/opentelemetry-go` (nested go.mod modules, 1398 files / 36848 units): `ambiguous 0`, `basis=0`, `heur=0`
- `etcd-io/etcd` (go.work, 837 files / 7677 units): `ambiguous 0`, `basis=0`, `heur=0`

## Remaining (corpus-driven only)

- `// +build` legacy syntax under explicit build context: add only with corpus justification + fail-first tests.
- `go.work use` semantics: discovery/reporting exists; constraining discovery needs evidence-backed decision.
- Additional go.work/replace/vendor/build-tag corpora: scan, classify, fix only provable gaps.
- GUI: deeper refusal/sample drill-down while remaining read-only consumer.
- Rust depth: only on observed, provable corpus gaps.

## Acceptance

conformance PASS · `edges_without_basis=0` · evidenced calls only · cache == no-cache · CI green · no frozen-contract drift.