# Lore Frontend Contract (v1)

This is the source of truth for what a language frontend must do. It is a
**platform contract**, not a Rust contract: a second backend is accepted only
if it satisfies the same rules and passes `lore-parser/tests/frontend_conformance.rs`.

`FRONTEND_CONTRACT_VERSION` in `lore-parser/src/lib.rs` is the machine-readable
marker for this document. It is additive metadata: it never enters
`SemanticUnit`, `Edge`, `graph_hash`, `architecture_hash`, or scan JSON.

## 1. Purity

A frontend is a pure function `(file_path, source_text) -> ParseResult`.

- No git, no filesystem reads beyond the two inputs, no clock, no randomness,
  no network, no model calls, no environment-dependent behavior.
- No wall-clock or pid-derived fields at any depth in serialized `ParseResult`.
- Diagnostics are factual counts/flags (`partial`, `unsafe_count`), never
  severity decisions or policy judgments.

## 2. Identity and determinism

- UnitId / EdgeId come only from `lore-ir` content-derived rules. The same
  `(path, source)` pair yields byte-identical `ParseResult` JSON across calls
  and across parser instances.
- Identity is path-scoped: identical source at two paths yields two different
  unit sets.
- Emission order is source order. No `HashMap` iteration may reach output.

## 3. Frozen vocabulary

- `SemanticUnit` stays exactly 8 fields; `Edge` stays `{id, from, to, kind}`.
- Frontends may add **side facts** outside IR (`ParseResult` side tables) but
  may never widen the frozen unit or edge shape.
- Capability gaps are declared, never guessed. Unsupported syntax is either
  omitted or recorded as a side fact for conservative project-wide resolution.

## 4. Resolution boundary

- Frontends emit `UnresolvedCall` / `UnresolvedImpl` and `Contains` /
  `Implements` edges only. They never emit `Calls` edges: call resolution is
  the deterministic `lore-cli` pass, where evidence and ambiguity are decided.
- A frontend that cannot prove an impl shape emits no `Implements` edge and no
  method units for it. Refusal is by construction, not by a later filter.
- Every side fact must be syntax-written. No type inference, no trait solving,
  no dynamic-dispatch guessing, no indirect/fn-pointer resolution.

## 5. Capability matrix

| Language | Status | Backend | Proveable | Refused by construction |
|---|---|---|---|---|
| Rust | **supported** | `RustParser` (tree-sitter) | typed bindings, typed destructuring, written containers, concrete generic field substitution, narrow generic trait impls, written return/impl facts | `dyn` / `impl Trait`, indirect calls, fn pointers, macro-expanded code, bounded/where/blanket generic trait impls, nested generic substitution chains |
| TypeScript | not implemented | — | — | all; refuse by construction until a conformance pass exists |
| Go | **supported (spike)** | `GoParser` (tree-sitter-go) | typed params/locals (`var`), struct fields, concrete method calls, written return types, import aliases, package-qualified calls, `go.mod` module identity + require edges | interface dispatch, `reflect`, `go`/`defer` as Calls, unwritten generic args, ambiguous embedding |
| Java | not implemented | — | — | all; refuse by construction until a conformance pass exists |
| Kotlin | not implemented | — | — | all; refuse by construction until a conformance pass exists |

A language becomes "candidate" only after a **measured spike** (fixture corpus,
refusal audit, deterministic parity). Preference alone never selects a second
language. Promotion to "supported" requires `docs/JSON.md`-compatible side
facts, the conformance harness passing, and an explicit capability matrix row.

## 6. Conformance gate

`lore-parser/tests/frontend_conformance.rs` runs for every registered backend:

1. byte-identical `ParseResult` JSON on repeated parse;
2. path-scoped identity;
3. no clock/random keys in serialized output;
4. no `Calls` edges from any frontend;
5. refused impl shapes produce no impl/method units and no `Implements` edges;
6. narrow proven shapes produce the expected method units;
7. capability matrix documentation is present and mentions every registered
   backend.

The harness lives in CI through `cargo test --workspace`. A backend that fails
any check is not a Lore frontend, regardless of parser quality.

## 7. Contract changes

Adding a capability or a side fact is additive and requires: conformance test
update, this matrix update, and a `FRONTEND_CONTRACT_VERSION` bump only if the
change alters what "conformant" means. Changing frozen IR, hash semantics,
`docs/JSON.md`, or weakening `scripts/lore-ci.sh` is **not** a frontend change
and requires the human boundary in `docs/AGENT_SELF_IMPROVEMENT.md`.
