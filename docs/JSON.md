# LORE Scan JSON Contract

## Proof discipline

LORE emits no **unlabeled** guesses. "Proof or silence" means: every accepted
edge is either syntax-proven or produced by an explicitly declared proxy that
is visible in `call_evidence` (`resolution: "heuristic"`, `fact_link:
"unique_name"`, constructor/`Self` naming conventions). A labeled proxy is not
a type proof: it can be withdrawn by a decoy fact, and it is counted separately
from proven edges. What cannot be proven is recorded as `no_candidates`,
`ambiguous`, or `refused` with no edge. Readers must not present a `heuristic`
or `unique_name` record as a proven architectural fact.

## Schema version

Every scan JSON includes `"schema_version": 1` (integer). Readers must accept snapshots without this field (treat as version 1) and must ignore unknown fields.

## Required for diff / history

- `units` (array of objects), each with:
  - `id` (string) — deterministic UnitId
  - `kind` (string) — unit kind
  - `name` (string) — unit name
  - `file_path` (string) — repository-relative path
  - `content_hash` (string) - content hash
  - `frontend` (string, optional) - `rust` or `go`
  - `root_path` (string, optional) - owning project/module root relative to scan root

## Required for rules / graph

- `packages` (array of package name strings)
- `package_dependency_edges` (array of `{ "from": "...", "to": "..." }`)

If either is missing, rules exits with code 2 ("no package data").

## Informational (must not break unit diff if missing or extra)

- `lore_version`, `lore_parser_version`, `all_rs`, `cargo_metadata_available`
- `project_roots` (array of `{kind,path,name,source}`) - discovered build/module roots (cargo/go_mod/go_work); optional, informational
- `frontends` (array of string) - detected frontends present in units (e.g. `rust`, `go`); optional, informational
- `build_context` (object) - explicit scan build context: optional `goos`, `goarch`, `go_tags` (array); optional, informational
- `schema_version`, `files`, `files_failed`, `files_partial`, `files_skipped`
- `skipped_files`, `candidates_considered`
- `unit_count`, `edges`, `reasons`, `hotspots`, `partial_files`
- `unsafe_items`, `contains_edges`, `implements_edges`, `calls_edges`, `other_edges`
- `path`, `root`, `graph_hash`, `architecture_hash`, `call_evidence`
- `provenance`: informational counts derived from `call_evidence`:
  `edges_without_basis`, `heuristic_edges`, `fact_link_literal`,
  `fact_link_derived_literal`, `fact_link_unique_name`, `fact_link_none`. They
  describe inserted edges only and never affect `graph_hash`.
  `scripts/lore-gate.sh` enforces `edges_without_basis == 0` and invokes
  `lore policy`; an optional `[call_graph] max_heuristic_edges` in `lore.toml`
  turns the otherwise informational `heuristic_edges` count into a hard limit.

## Implements edges

`implements_edges` counts `Implements` edges (`impl Trait for Type`).

For Rust, an edge is added only when both names in the `impl` header bind to
declared units under Rust's own lookup order, evaluated in the module that
wrote the impl (see "Name binding" below). The parser's per-file name match is
no longer used for Rust.

- An impl may precede its type's declaration; resolution is order-independent.
- `impl Display for Foo` adds an edge to a workspace trait `Display` only when
  that trait is the one in scope: declared in the same module, imported by a
  `use`, or supplied by a glob that can see it. A same-named trait elsewhere
  in the workspace, the prelude's `Default`, or `std::fmt::Display` brought in
  by `use std::fmt::*` produce no edge.
- `impl<T> Marker for T` produces no edge: `T` is a type variable.
- Traits and types outside the scanned tree are never indexed, so they do not
  produce edges.

## Name binding (Rust)

Call resolution proposes candidates from name indices; a candidate becomes an
edge only when the name written at the call site binds to it:

1. generic parameters of the enclosing item, and body-level bindings (`let`,
   parameters, pattern bindings, nested `fn`), which are never workspace units;
2. body-level `use` declarations;
3. items declared in the same module together with that module's named `use`
   declarations (including `type`, `const`, `static` and `extern crate` names,
   which shadow globs without being units);
4. glob imports, restricted to items the importing module can name: a private
   item is imported only into its own module subtree, `pub(super)` into the
   parent subtree, `pub(crate)` crate-wide; `pub(in path)` is refused.

A name that binds to none of these (the prelude, an external crate, a
macro-generated item) is refused. The same rule decides which type a written
type name denotes, so a receiver typed `&std::path::Path`, a field typed with
an imported external `PathBuf`, or a `-> String` return never borrows the
methods of a same-named workspace type.

Evidence for these decisions:

| Field | Value | Meaning |
| --- | --- | --- |
| lookup tier | `name_binding` | the written path was resolved by name binding to one declared function |
| lookup tier | `name_binding_refused` | same-named candidates existed, and name binding removed them |
| `refusal_code` | `name_not_bound` | the call has no edge because the written name does not bind to a workspace item |

The binder assumes the scanned code compiles. It does not check privacy on
explicit paths (a path that violates privacy is not valid Rust); it checks
visibility on glob imports because there visibility decides which glob
supplies a name.

Known limits, all of which produce a missing `Calls` edge, never a wrong one:
calls inside macro invocations, function pointers, `dyn Trait` and generic
dispatch (these four are covered by `reach_edges`, below), closures stored in
variables, macro-generated items, and trait methods reached through a trait
that is in scope only by glob from an external crate.

## Reach (`reach_edges`)

`reach_edges` lists relations weaker than a proven call. Each row is
`{from, to, kind}` with unit ids. They are **not** `Calls` edges, are not in
the frozen IR and are not an input to `graph_hash`. Capability rules, `lore
check` and `lore pipes` follow `Calls` and `reach_edges` together, because a
unit that can cause another to run inherits what it can reach.

| `kind` | written in source | `to` |
|---|---|---|
| `path_reference` | a function path used as a value: `let f = helper;`, `run(helper)`, Go `f := helper` | the unit the name binds to |
| `macro_tokens` | a path inside a macro invocation's token tree | the unit the name binds to |
| `trait_dispatch` | method call on `dyn T`, `impl T`, `Box`/`Rc`/`Arc<dyn T>`, a type parameter bounded by `T`, or `self` in a default method of `T` | that method in `T` and in every workspace `impl T for _` |
| `interface_dispatch` | Go method call on a value of interface type `I` | that method on every workspace type whose method set covers `I` |

The same names resolve by the same binder as calls, so a local that shadows
the name produces no row. A reference that binds to nothing in the workspace
is checked for an external library and, if one is named, appears in
`external_calls` with `via` set to `path_reference`, `macro_tokens` or
`dot_import`. Rows of `external_calls` without `via` are direct calls.

`reach_edges` over-approximates on purpose: `dyn Store` reaches every
implementation, including ones never constructed. Trait and interface
implementations outside the workspace, closures stored in variables and
macro-generated items are not covered.

## Call graph

`calls_edges` counts `Calls` edges. The Rust backend records syntactic call
context from function/method bodies and exports it in `ParseResult` as
`unresolved_calls`, `unit_scopes`, `use_decls`, and `local_use_decls`; `lore scan`
resolves them project-wide. `SemanticUnit` is unchanged: scope is an auxiliary
index because its field set is frozen by this contract. Calls and written
bindings inside a closure also carry the closure's stable byte range, so a
typed parameter such as `|(idx, unit): (usize, &SemanticUnit)|` resolves inside
that closure without rebinding a same-named local in the enclosing function.
The byte range is a scope key only; it is never serialized into IR.

Resolution sources are conservative and deterministic:

- **Bare name** for unqualified calls (`foo()`): only a unique `Function` /
  `Method` name produces an edge.
- **Scope suffixes** for qualified calls (`Type::method()`, `module::func()`,
  `crate::foo::bar()`): every suffix of a unit's scope is indexed, so a method
  scoped `m::Type::Trait::run` is reachable as `Type::Trait::run` and
  `Trait::run`. The content-derived `#hash` suffix used for repeated impls is
  normalized away. Trait-impl methods keep their `Type::Trait` identity scope,
  but the parser also exports the canonical receiver type so `Type::method()`
  is indexed too; two traits providing the same method on one type stay
  ambiguous and produce no edge. Inline `mod m { ... }` scopes come from the parser;
  file-based modules (`mod m;`) are derived from paths (`src/m.rs` → `m`,
  `src/m/mod.rs` → `m`). Crate identity is a **fact**, not a folder guess: when
  a Cargo manifest is present, `cargo metadata` supplies each `targets[].name`
  and `targets[].src_path` for crate-defining targets (`lib`, `bin`,
  `proc-macro`, and the library kinds `dylib` / `cdylib` / `rlib`). The same
  predicate drives the default scan and `CrateMap`. Target names
  become Rust crate names (`-` → `_`), so a package in `lore-cli/` whose binary
  target is named `lore` is addressed as `lore`, not as `lore_cli`. Only when
  metadata is unavailable (single file, no manifest, or failed metadata read)
  does LORE fall back to the directory before the last `src` segment; the
  evidence record marks that as `crate_source: "path_fallback"`. Go files under
  a discovered `go.mod` are identified by that module and report
  `crate_source: "go_mod"`. If metadata
  is available but two targets share the same final directory name, that
  directory is not used as a Cargo fact for files outside both source roots;
  it falls through to the path-derived name. A crate root
  also supplies a scope segment, so `x::func()` can find a local crate-root
  function. Path markers are normalized: `crate::` is root-relative, `self::`
  uses the caller's module, `Self::` uses the caller's type, and each `super::`
  pops one module segment. When `self::` / `super::` pops to the root, the
  target is the crate root: with metadata this is the crate-qualified key; in
  path-fallback mode only a same-named free function in a root file with no
  module scope is accepted, never a global bare-name candidate from a sibling
  module. Lookup uses priority tiers: the caller's
  crate-prefixed path first, then the exact as-written path (for
  `b::components::render()`), then legacy suffixes. The first tier with
  any candidates wins, so a same-named item in another crate cannot turn a
  clear local call into an ambiguity. The exception is an as-written prefix
  that is itself a known crate **other than the caller's**: then the written
  path is also searched and the two candidate sets are unioned. A local
  `a/src/b/components.rs` therefore cannot silently capture
  `b::components::render()` — that call is reported as `ambiguous`, with both
  lookup tiers in the evidence.
- **`use` imports**: parsed structurally from the `use_declaration` AST node.
  Single items, arbitrarily nested groups, `self` (including `self as alias`),
  `as` renames, raw identifiers, visibility, and globs are all recorded on
  `UseDecl`; `SemanticUnit` is still unchanged. An alias used as the callee
  (`h()`) resolves to the imported target; an alias used as a qualifier
  (`u::helper()`) expands to the imported path first. A leading `crate` marker
  is rewritten to the caller's real crate name. A glob's module name is never a
  callable alias. A `use` inside a function body is exported as
  `local_use_decls`, keyed by the enclosing `UnitId`; it shadows file-level
  aliases only for that caller and never leaks into another function.
  A file-level `use` also records its inline `module_path`; it is visible only
  to callers whose module scope starts with that path, so a `pub use` inside
  `mod api { ... }` does not become a bare alias in a sibling module.
- **Public re-export chains**: if direct lookup finds nothing, **public**
  module imports are followed until the finite source set is exhausted. A
  visited set over `(module key, callee)` stops cycles; there is no fixed
  depth cap, so `pub use crate::api::item;` → `pub use crate::components::item;`
  resolves however long the chain is.
  Named re-exports are tried before glob re-exports (`pub use m::*`), matching
  Rust's preference for explicit imports. Only a plain `pub use` declaration
  qualifies as a cross-crate re-export: `pub(crate)`, `pub(super)`, and private
  `use` stay local and cannot create a ghost edge. A `crate` marker in a re-export is rewritten to the declaring
  crate's name. All suffixes of the module path are keys, in both bare and
  crate-qualified form, so `src/a/b.rs` is reachable as `a::b::item`,
  `b::item`, and `<crate>::a::b::item`. An inline module contributes its
  `mod` path to the same keys: `mod api { pub use crate::core::item; }` is
  reachable as `api::item`, and a longer chain such as
  `mod deep { pub use crate::api::item; }` is followed hop by hop. Such a
  re-export is not registered at crate root and is not a bare alias elsewhere.
  Chains are attempted only after direct lookup fails, so they cannot make an
  otherwise unambiguous result ambiguous.

Safety rules:

- Every lookup yields a set of candidate `UnitId`s; an edge is emitted only
  when exactly one candidate remains. Ambiguity means no edge — LORE never
  invents a ghost edge.
- Qualified calls **never** fall back to bare-name matching. `Foo::new()` must
  not bind to an unrelated free function named `new`.
- `obj.method()` is a field call. A receiver type recovered from an explicit
  written syntax fact (annotated `let`, typed parameter, `impl` header, declared
  struct field, `Foo::new()` / `Foo { .. }` initializer, a uniquely named
  function's written `-> Type`, a written `y.clone()` source local, or a
  `Some(x)` pattern over a written `Option<T>` in `match`, `if let`, or
  `while let`) is used as `Type::method`; if
  that yields no candidate there is **no bare-name fallback**. The receiver
  itself is never treated as a module scope. With no type fact, the unique bare
  name is used only when the receiver is a plain identifier (`x`, `self`) and
  the decision is labeled `heuristic`.
  One additional, narrow tier exists: `receiver_generic_base`. When a written
  receiver such as `Wrap<A>` has no exact `Wrap<A>::method` candidate, methods
  written on `impl<T> Wrap<T>` or a narrow `impl<T> Trait for Wrap<T>` (no
  bounds, no where clause, simple written args, no blanket/dyn/nested forms)
  are indexed under the base type `Wrap` and may be used. Concrete impls always
  win, and two or more base candidates remain `ambiguous` with no edge. This
  tier is an attempted lookup recorded in evidence; it changes evidence detail,
  never `graph_hash` by itself.
  A chained or computed receiver (`arr.iter()`, `display.trim()`, a multi-line
  expression) has no recovered type and is **refused** outright: no name lookup,
  no edge, `resolution: "refused"`. This is what stops `iter().collect()` from
  binding to an unrelated local helper named `collect`. The same refusal applies
  when the receiver is plain but the callee is a ubiquitous standard-collection
  method name — `is_empty`, `len`, `get`, `find`, `push`, `contains`. A unique same-named local
  method is not evidence about the receiver's type in that case (the real
  target is `Vec`/`String`/`HashMap`/`str`, which never entered the index). This
  is a **refusal list only**: it can remove an edge, never add one; project-
  specific names such as `add_unit` or `set_language` remain admissible.
- Macros (`foo!()`), unparseable callees, calls outside the scanned tree,
  self-recursion, and duplicate `(caller, callee, qualifiers, is_field_call)`
  tuples produce no edge.
- `Calls` edges feed the existing `hotness` formula (`in + 0.5·out + 0.1·reasons`),
  so hotspots now reflect call traffic, not just containment.

## Call evidence

`call_evidence` is a deterministic side table in scan JSON. It is deliberately
**outside** `lore-ir`: `SemanticUnit` stays at its frozen eight fields, `Edge`
stays `{ id, from, to, kind }`, and evidence never changes `graph_hash`. Old
readers ignore it under the unknown-field rule above.

There is one record per unique syntactic call after the existing dedupe, in
the same deterministic order as resolution (callee, qualifiers, field flag,
receiver text, caller). Each record has:

- `decision`: `edge`, `no_candidates`, `ambiguous`, or `recursive`.
- `from` / `to`: UnitId strings. `to` is present for any unique candidate,
  including recursion; `edge_added` says whether a `Calls` edge really entered
  the graph.
- `callee`, `qualifiers`, `is_field_call`: the original syntactic call shape.
- `receiver`: raw receiver expression for a field call (`x`, `self.inner`, …);
  `null` otherwise.
- `receiver_type` / `receiver_source`: the shallow syntactic type fact used,
  when one exists. `receiver_source` is `annotation`, `parameter`, `impl_self`,
  `struct_field`, `constructor`, `return_type`, `alias`, or `option_pattern`.
  Each is a fact written in source text, not Rust type inference: a constructor
  only counts when `Foo::new()` / `Foo::new_scoped()` / `Foo { .. }` literally
  writes `Foo`; a return type only applies when the function name has one
  `-> Type` in the workspace; a clone alias copies an already-known source
  local's type; an option pattern requires a written `Option<T>` on the matched
  local, whether written as `match`, `if let`, or `while let` — a leading `&`
  on the scrutinee is reduced to that local without modeling deref or library
  semantics. `Result<T, E>` / `Option<T>` wrappers are unwrapped only because
  `T` is itself written.
- `fact_link`: the nature of the link from a call site to `receiver_type`.
  Independent of `resolution` and never part of `graph_hash`:
  - `literal`: the type is written in the construct that produced the fact
    (`annotation`, `parameter`, `impl_self`, `struct_field`, `constructor`).
  - `derived_literal`: the type is written but reached through a written alias
    or pattern (`alias`, `option_pattern`).
  - `unique_name`: the type is written on a signature chosen only because its
    bare name is unique in the workspace (`return_type`). This is a **proxy**,
    not a proof: adding a second function with the same name and a different
    written return type withdraws the fact and the edge.
  - `none`: no receiver type fact exists (explicit path, heuristic, or refused).
  A `calls_edges` record may therefore be `inferred` *and* `unique_name`; those
  are different axes, not a contradiction.
- `resolution`: `exact`, `inferred`, `heuristic`, or `refused`.
  - `exact`: explicit path, module scope, alias, or re-export chain.
  - `inferred`: a field call anchored by `receiver_type`. Evidence-backed, but
    still not a full type proof.
  - `heuristic`: no receiver type was available, the receiver was a plain name,
    and the call matched a unique bare function name (`x.add()` → the only
    `add` in scope). This is a **deliberate syntax-only guess**, not a proven
    architectural fact.
  - `refused`: a bare-name guess was declined because the receiver is unknown
    and complex, its name is a std-collection method, or two different written
    types were bound to the same receiver. The decision is `no_candidates` and
    no edge is emitted; the lookup tier is `field_bare_name_refused`,
    `field_receiver_unproven_refused`, `field_std_name_refused`, or
    `receiver_conflict`. `lore why` explains this
    as an absent edge, not a missing key.
  None of these change `graph_hash`; `heuristic` and `refused` do change which
  edges enter the graph.

**`resolution` is the strategy we tried; `decision` is what that strategy
produced.** They are independent axes. A `decision: "no_candidates"` record with
`resolution: "heuristic"` means "a bare-name lookup was attempted, found
nothing, and no guess was accepted" — never "a guess was made". `lore why`
prints this rule as an `axes:` line for every record. The meaningful
combinations are:

| strategy | outcome | reading |
| --- | --- | --- |
| `exact` | `edge` / `no_candidates` / `ambiguous` / `recursive` | explicit path succeeded, found nothing, was ambiguous, or looped back |
| `inferred` | `edge` / `no_candidates` / `recursive` | written receiver fact found a method, found none, or looped back; no bare-name fallback |
| `heuristic` | `edge` / `no_candidates` / `ambiguous` | a unique bare name was accepted (explicitly labeled), found nothing, or matched several names |
| `refused` | `no_candidates` | lookup was declined by policy before any guess |

An outcome of `edge` with `resolution: "refused"` is inconsistent evidence and
`lore why` says so explicitly.

- `candidates`: sorted UnitIds that survived the lookups.
- `lookups`: every tier searched, with `tier`, the exact `keys`,
  `candidate_count`, and `matched`. Empty attempts are recorded too, so a
  missing edge is explainable rather than silent. Receiver tiers are
  `receiver_annotation`, `receiver_parameter`, `receiver_impl_self`,
  `receiver_struct_field`, `receiver_constructor`, `receiver_return_type`,
  `receiver_alias`, `receiver_option_pattern`, and `receiver_conflict`;
  re-export chains terminate through a visited set, so no tier reports an
  arbitrary depth ceiling.
- `caller_crate` / `target_crate`: crate/module names used by this decision.
- `crate_source`: `cargo_metadata`, `go_mod`, or `path_fallback`, so a reader
  can tell a Cargo fact, a Go module fact, or a degraded fallback. A file
  outside every known crate/module root, or one matched only by the directory
  heuristic, is `path_fallback`; it is never labeled `cargo_metadata`/`go_mod`
  just because other files in the scan had module metadata.
- `proxy_candidates`: name-only follow-ups for plain untyped field calls whose
  method name has **exactly one written method owner** in an `impl` header.
  Each row is `{ target, owner_type, method }`. Std-collection names that need
  a receiver type (`is_empty`, `len`, `get`, `find`, `push`, `contains`) are
  excluded: a unique local `push` is not evidence about a `Vec`. These rows are
  `unique_name` proxies, never facts: they are not consulted by resolution, do
  not enter the graph, and are absent when a written receiver type exists or
  several owners compete. `lore suggest` only reformats this field.
- `refusal_code`, `missing_fact`, `explain`: additive deterministic explanation
  for no-edge decisions. `refusal_code` is a stable machine-readable code,
  `missing_fact` names the missing proof category (never a suggested edge), and
  `explain` is a short deterministic human/AI summary. Present only when
  applicable; old readers ignore them.

Both `lore why --from <CALLER_ID> --snapshot snap.json [--json]` and
`lore why --from <CALLER_ID> --to <CALLEE_ID> --snapshot snap.json [--json]`
read only this table. They never touch git, the working tree, or memory. With
`--to`, all records that produced that exact edge are shown; without `--to`,
**every decision for the caller is shown, including the ones that deliberately
produced no edge**, each with a plain-language reason and its `resolution`
label. This is the "why is there no edge?" view; `to` is `null` for
`no_candidates` and `ambiguous` records, so call-site form is the only way to
audit them.

In callsite JSON form (`--from` without `--to`), the output keeps existing
`decision_counts` for compatibility and adds an optional `summary` object with
`decision_counts`, `resolution_counts`, `fact_link_counts`, `refusal_reasons`,
and `proxy_candidate_count`. These are derived from `call_evidence` records and
never affect `graph_hash`.

The older `LORE_DECISION_DUMP` environment variable writes the baseline decision
array as pretty-printed JSON for regression comparison. Each row contains
`caller`, `callee`, `qualifiers`, `decision`, `chosen`, and `candidates`; it
deliberately omits the richer evidence fields. Setting it is neutral: the scan
JSON and `graph_hash` are byte-identical with and without the variable.

### Suggestions and policy

`lore suggest <snapshot.json> [--json]` reads only `call_evidence` and `units`.
It prints `proxy_candidates` with `basis: proxy_unique_method_owner` and
`fact_link: unique_name`, plus whether LORE accepted the same target as a
heuristic edge. It never rescans, never touches git, and never changes the
graph. A suggestion is an operator lead, not an architectural fact.

`lore policy <snapshot.json> [--config <FILE>] [--json]` reports the evidence
contract and the optional cap. Unset `max_heuristic_edges` means visible-only;
setting it (for example `max_heuristic_edges = 0`) makes excess heuristic edges
a policy failure. `lore policy` recomputes `edges_without_basis`, `heuristic_edges`, and the
number of evidenced inserted edges from `call_evidence`; a missing evidence
array, a declared value that disagrees with the recomputed one, an
`edge_added: true` record whose `decision` is not `edge` (or whose `resolution`
is `refused`), a missing/unknown `decision`, `resolution`, `fact_link`, or
`edge_added` field, or a `calls_edges` count larger than the number of
`edge_added: true` records is a failure. `edges_without_basis != 0` or a missing
`provenance` block is always a failure. The gate calls this command with the
same config path used by `lore rules`.

## State identity

`graph_hash` stays the frozen digest of units and graph edges. Scan JSON also
emits `architecture_hash`: the same canonical state used for memory identity —
`graph_hash` plus sorted, deduplicated package names and package dependency
edges. It is the field to compare when a `Cargo.toml`-only change must be
visible; `graph_hash` alone cannot see it. Neither hash includes
`call_evidence`, tool versions, or filesystem paths.

This distinction is easy to misread: `call_evidence` records are outside the
hash, but the `Calls` **edges they cause are inside it** (`graph_hash` hashes
all graph edges). A change to resolution policy can therefore legitimately
move `graph_hash` even though no source file changed. Such a change must be
explained by a test delta (`lore-cli/tests/call_graph_soundness.rs` or
`call_graph_property.rs`) and a reviewed frozen-manifest update — never by
silently re-baselining the golden digest. `LORE_PRINT_EVIDENCE_MANIFEST` is a
deliberate regeneration aid; it prints a warning, does not mutate any file,
and requires the same review as any other contract change.

`lore topology <snapshot.json> --out <view.html>` renders a **read-only
projection** of a scan: unit/file/package layers from `units` and
`package_dependency_edges`, evidenced `Calls` edges from `call_evidence`, and
absent/refused call decisions as ghost markers. Node positions are computed
deterministically in Rust from the snapshot's `graph_hash`; the emitted HTML
is self-contained (no network, no clock, no randomness). It never modifies the
snapshot, graph, or source and adds no field to the scan JSON. It is a viewer,
not a second source of truth.

`lore impact <snapshot.json> --target <PATH_OR_UNIT> [--git-diff <REV>] [--depth N] [--json]`
computes transitive proven callers, direct proven callees, and the honest
`uncertain_boundary` separated into `workspace_candidate` (symbols defined in
the workspace that need manual review) versus `external_only` (stdlib/external
refusals). It is read-only and deterministic.

The optional parse cache (`lore scan --cache <DIR>`) is keyed by schema version,
tool versions, config/all-rs/constitution fingerprint, relative path, source
hash, **and a compile-time hash of the parser/resolver/IR source text**. A
Cargo version bump alone is not a sufficient invalidation signal: fact and
resolver fixes ship between releases, and replaying facts written by an older
binary against new code can silently emit wrong edges. A cached entry whose
code fingerprint differs is always treated as a miss; cache and no-cache scans
must remain semantically identical.

## Memory store

`lore scan --memory <DIR>` appends a compact `Snapshot` to `<DIR>/memory.json`.
The store is an append-only log of `UnitDigest`s (`id`, `content_hash`, `kind`,
plus optional `name` / `file_path`); it never embeds full units or reasons.

- Identical trees converge: `created_at` is a content-derived *logical* stamp,
  never wall-clock. It is derived from a hash of the full stored state
  (`graph_hash` + sorted packages + sorted package edges), so the same tree is
  recorded once and a Cargo.toml-only change is recorded as a new snapshot.
  `graph_hash` itself keeps its original meaning and definition.
- Dedupe compares that full-state key against the **whole** log, not only the
  latest entry: `A → B → A` adds nothing. The IR path is deterministic too —
  `Snapshot::from_graph` and `MemoryStore::record` derive their stamp from
  `graph_hash` instead of calling `Utc::now()`. `record` / `record_at` /
  `record_digests_at` return the existing entry when the content-derived ID is
  already present, so they can never put two snapshots with the same ID in the
  log. `from_graph_at` / `record_at` remain the explicit-timestamp seams for
  tests and backfills, and the low-level `push_snapshot` stays append-only for
  callers (the CLI) that carry extra state and dedupe it themselves.
- `lore history <UNIT_ID> --memory <DIR>` reads this log. The older
  `--dir <folder of scan JSON files>` form remains supported for compatibility.
- `lore why --unit <UNIT_ID> --memory <DIR>` resolves the most recent stored
  `file_path` for that UnitId before harvesting git reasons (or serves reasons
  persisted with `--record`; see "Persisted reasons").
- Old snapshots without `name` / `file_path` in a digest still deserialize.
- Each snapshot also stores a sorted `packages` list and sorted `package_edges`
  `(from, to)` pairs (both with serde defaults, so older snapshots still load).
  These are what `lore drift` compares over time.

## Persisted reasons

`lore why --unit <UNIT_ID> --memory <DIR> --record` harvests git reasons and
appends them to a separate `reasons` log in `memory.json` (never inside a
snapshot, so snapshots stay lightweight and content-addressed). Each entry is
`{ unit_id, key, reason }` where `key` is a SHA-256 of the reason's stable
fields (text, source, confidence, model_version, author) — no wall-clock or
randomness, so re-recording the same explanation is a no-op.

- Without `--record`, `lore why --unit ... --memory <DIR>` serves previously
  recorded reasons first (`origin: "memory"` in JSON); if none exist it falls
  back to git. This makes explanations survive git deletion or branch changes.
- `--record` requires both `--unit` and `--memory`. It still prints the
  harvested reasons and reports `recorded: <N>` (newly added) in JSON.
- Old stores without a `reasons` field deserialize as empty.

## Drift

`lore drift --memory <DIR>` replays the stored snapshots in order and prints
architectural changes between consecutive entries. `--json` emits
`{ memory, event_count, events }` where each event is `{ snapshot, id, event,
detail }`.

- The first snapshot emits a `baseline` event; consecutive snapshots with the
  same full stored state (`graph_hash`, packages, and package edges) are
  skipped. A package-only change is therefore reported even when `graph_hash`
  is unchanged.
- Event kinds: `baseline`, `package_added`, `package_removed`, `edge_added`,
  `edge_removed`, `units_changed`, `edges_changed`, `graph_changed`.
- Comparisons rely only on stored, sorted data and content hashes — no
  wall-clock and no reliance on file-walk order, so drift output is deterministic.
- Old snapshots without `packages` / `package_edges` compare as empty sets.

## Compatibility rules

- Readers MUST accept snapshots without `schema_version` (treat as version 1).
- Readers MUST ignore unknown fields.
- FORBIDDEN: renaming or removing existing unit field names.
- FORBIDDEN: putting wall-clock into units, content_hash, package edges, or call_evidence.
- Old snapshots (pre-0.1.8) remain valid for unit diffing.

## Enforcement

These rules are executable, not advisory:

- `lore-ir/tests/constitution.rs` freezes unit and reason field names, rejects
  wall-clock fields at any depth inside a unit, checks that readers ignore
  unknown fields (including old `timestamp` fields), verifies identities are
  plain SHA-256 hex, and scans the deterministic IR sources (units, reasons,
  and snapshot memory) for wall-clock and randomness tokens.
- `lore-parser/tests/parser_contract.rs` proves `Parser` is language-agnostic
  by implementing it for a non-Rust, non-tree-sitter backend.
- `lore-cli/tests/cargo_metadata_dag.rs` reads the package DAG from Cargo itself
  (`metadata --offline --locked --no-deps`, no registry download), freezes the
  workspace layer edges, and rejects cycles. A synthetic triangle proves the
  cycle detector can actually fail.
- `scripts/lore-ci.sh` is the single contract definition: both contracts, the
  full test suite, repeated-scan memory dedupe, and `lore why` evidence checks.
  It invokes `scripts/lore-gate.sh`, where `rules`, `structure`, `graph`, and
  `calls_edges > 0` are all mandatory; a failure in any stage exits with its
  code and stderr intact. `.github/workflows/lore.yml` fetches locked
  dependencies and runs that same script, so a spec violation or an empty call
  graph fails the build instead of a review. The gate always runs the CLI built
  from the checkout, never a stale `lore` from `PATH`.
