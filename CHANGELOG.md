# Changelog

## [0.3.2] - unreleased

### Removed: commands outside the firewall
`lore topology`, `lore impact`, `lore suggest`, `lore diff` and the start-up
banner are removed (about 1,800 lines of code plus their tests). None of them
fed `scan`, `check`, `rules` or `pipes`. Scan output and `graph_hash` are
unchanged. The memory loop (`history`, `drift`, `why`) stays.

### Build
`scripts/lore-target-guard.sh` runs first in `lore-ci.sh`: when the build
directory exceeds `LORE_TARGET_MAX_MB` (default 4096) it is deleted before
the build, so stale artifacts cannot accumulate. `.cargo/config.toml` turns
off incremental caches. A full `lore-ci.sh` run now leaves about 2.4 GB,
down from 6.4 GB.
Release builds use full LTO, one codegen unit and `panic = "abort"`; the
binary is about 22% smaller. Dev and test builds no longer carry debug info
for dependencies, which keeps `target/` far smaller.

### Coverage: `reach`, so capability rules cannot be bypassed
The same audit found nine ways to reach a forbidden library that no rule saw,
because nothing in the source was a provable direct call. They are now
recorded in a side table, `reach_edges`, which `lore check`, `lore pipes` and
capability rules follow in addition to `Calls`. `reach_edges` is not part of
the frozen IR or of `graph_hash`, and no `Calls` edge is invented.

- `path_reference`: a function named without being called (`let f =
  std::fs::remove_file;`, `run(danger)`, Go `f := os.Remove`).
- `macro_tokens`: a path inside a macro invocation's arguments
  (`println!("{:?}", std::fs::read(p))`). String literals and comments are
  skipped.
- `trait_dispatch`: a method call on `dyn Trait`, `impl Trait`,
  `Box`/`Rc`/`Arc<dyn Trait>`, a bounded type parameter (inline bound or
  `where` clause), or `self` inside a trait's default method reaches that
  method on every workspace `impl` of the bound trait.
- `interface_dispatch`: a Go method call on an interface value reaches that
  method on every workspace type whose method set covers the interface.
- Go `go f()` and `defer f()` are calls. They resolve like any call and carry
  a `scheduled` lookup tier. (0.3.1 recorded them as refusals.)
- Go dot-imports: in a file with exactly one `import . "pkg"`, a bare call to
  an exported name the package does not declare is a call into `pkg`
  (`via: "dot_import"`).
- `lore check --strict` fails with `strict_coverage` when any file was
  skipped (build constraints), partially parsed or failed to parse.
- Failures name the relation: `... -> std::fs::read (via macro_tokens)`.
- Method calls inside macro tokens (`assert!(store.wipe())`) reach every
  workspace method of that name (`macro_tokens`). Before, they were absent
  from both `Calls` and `reach`, so a capability rule did not see them.
- Go: with a Go toolchain (`GOROOT`, else `go env GOROOT`), the result
  types of standard-library functions and methods and the types of their
  struct fields are read from `GOROOT/src` (non-test files; a name whose
  build variants disagree is left out). `ts := httptest.NewServer(r)` then
  `ts.Close()` now reaches `net/http/httptest`. Packages imported by the
  workspace are read, then those named by their result types (3 levels).
  Facts are cached per GOROOT and Go version in `$XDG_CACHE_HOME/lore`
  (else `~/.cache/lore`): the first scan on chi takes 6.6 s, later ones
  0.26 s (0.24 s before). Unknown sites: chi 438 -> 239, cobra 312 -> 271.
  Without a toolchain nothing changes.
- Go: required modules are read the same way from the module cache
  (`GOMODCACHE`, else `go env GOMODCACHE`), at the version written in
  `go.mod`. A module that is replaced, required at two versions, or not
  downloaded is not read. On cobra this reads pflag, yaml and go-md2man;
  unknown sites 271 -> 267.
- Go: fewer calls with an unknown target (`?`). A library type written
  through an import alias (`*flag.FlagSet`, `flag` = pflag) is resolved in
  the file that wrote it, so it keeps its library from other files. A method
  return is found from another package (`cmd *cobra.Command`,
  `cmd.Flags()`) when the owner type name is unique in the workspace. A
  result list `(T, U, ...)` types its first value. A call on a workspace
  interface whose implementations are listed in `reach` counts as known;
  implementations outside the workspace are not modelled. Unknown sites:
  chi 532 -> 438, cobra 508 -> 312; Go type checker still contradicts 0
  Calls edges.
- `lore check`: a capability rule with no proven violation is no longer
  reported clean when the code it covers reaches a call whose target Lore
  cannot determine (method on a receiver of unknown type, Go `x.M()` on a
  value, call of a function value such as `middlewares[i](h)` or `f()`).
  Such calls are recorded in `external_calls` under library `?`
  (`via: unknown_target`) and propagate like any library. The rule prints
  `UNPROVEN capability <path> -> <lib>: N unit(s) ...; e.g. <chain>` and the
  result is `unproven`: exit 0, exit 1 with `--strict`.
- Capability view: a method called on a receiver whose type is proven and
  written through a library import (`t *testing.T` -> `t.Errorf()`,
  `buf := new(bytes.Buffer)` -> `buf.String()`, Rust `f: File` with
  `use std::fs::File`) now records that library in `external_calls`
  (`via: receiver_type`). Go `new(T)` types its result. Measured with the Go
  type checker (`lore-audit/oracle/go_reach_check.py`), pairs (function,
  library it really calls) that Lore missed: chi 213 -> 19, cobra 304 -> 7.
- Go: a closure parameter (`func(r chi.Router) { r.Get(..) }`) now hides a
  same-named outer local inside its function literal. Before, Lore typed the
  inner `r` with the outer `r := chi.NewRouter()` (`*Mux`) and claimed a
  static call through what is an interface call. Measured against the Go
  type checker (`lore-audit/oracle/go_oracle.py`): go-chi/chi 24 -> 0
  contradicted edges (recall 97.5%), spf13/cobra 0 contradicted (recall
  92.5%).
- `for x in &self.f` / `self.f` / `self.f.iter()` types `x` from a written
  `Vec<T>`, `[T; N]` or `&[T]` field. On ripgrep: 4,539 `Calls` edges,
  0 contradicted, recall 81.9%; most remaining loop variables iterate
  locals or method results.
- Receiver chains through `.unwrap()`, `.expect(..)` and `?`
  (`Glob::new(p).unwrap().compile()`, `f()?.m()`) are typed when the call
  has one written `Option<T>`/`Result<T, E>` return type.
- `debug_assert*!` arguments are no longer read as calls: they are not
  evaluated when debug assertions are off (release builds). On ripgrep:
  4,536 `Calls` edges, 0 contradicted, recall 81.9%.
- Calls inside the arguments of std expression macros (`assert!`,
  `assert_eq!`, `assert_ne!`, `format!`, `print*!`, `write*!`, `panic!`, `todo!`, `unreachable!`,
  `vec!`, `dbg!` ...) are read as ordinary expressions and proven like any
  other call. They are dropped when the workspace defines a `macro_rules!`
  of that name anywhere (ripgrep redefines `write!`/`writeln!`) or a file
  imports the name with `use`. `matches!` is excluded (pattern argument).
  On ripgrep: 4,530 `Calls` edges, 0 contradicted by rust-analyzer, recall
  81.8% (from 73.8%); cold scan 1.32 s -> 1.45 s.
- Rust receiver typing: `match self { Variant(ref x) => x.m() }` types `x`
  from the variant's declared field; tuple-struct fields (`self.0.m()`) are
  now recorded (they never were: the grammar has no per-field node); and
  `let x = f().unwrap()` / `.expect()` / `?` unwrap a written
  `Option`/`Result` return type. On ripgrep: 4,086 `Calls` edges (from
  4,055), 0 contradicted by rust-analyzer, recall 73.8% (from 73.2%).
- `--strict` also fails when a Cargo workspace was scanned without
  `cargo metadata` (on ripgrep this loses about 15% of call edges).

References and macro paths are bound with the same name binder as calls: a
shadowing local, an unrelated trait with the same method name, or an
interface the type does not satisfy produces nothing. See
`lore-cli/tests/reach_coverage.rs`.

### Recall: found by a differential run against rust-analyzer
Comparing every `Calls` edge on ripgrep with rust-analyzer's resolution
showed the first name-binding build refusing valid calls in two cases:

- A crate whose root file is not under `src/` (`[[bin]] path =
  "crates/core/main.rs"`). Module paths now start at the crate root Cargo
  declares.
- `pub extern crate grep_cli as cli;` now binds and re-exports the crate like
  `pub use`.

### Soundness: Rust name binding
An independent audit of 0.3.1 found `Calls` and `Implements` edges on
rustc-valid code that the source does not prove. All of them came from one
cause: identity was decided by bare name. A call to `std::mem::swap` bound to
an unrelated private `fn swap`; a receiver typed `&std::path::Path` bound to
the methods of a local `struct Path`; `impl Display for Foo` after
`use std::fmt::*` bound to a local `trait Display`.

- New `call_graph::binder`: a candidate becomes an edge only when the name
  written at the call site binds to it under Rust's lookup order (generic
  parameters and body bindings, body `use`, module items and named `use`,
  then visible glob imports). Anything else is refused. See
  `docs/JSON.md`, "Name binding (Rust)".
- Type facts (`let`, parameters, fields, return types, `Option` patterns) are
  dropped before use unless the written type binds to a workspace type where
  it was written. `let x = helper()` takes a return type only from the
  function `helper` binds to.
- Glob imports respect written visibility. `use crate::decoy::*` no longer
  supplies a private or `pub(in ...)` item.
- Rust `Implements` edges are derived from `impl` headers bound in the module
  that wrote them. Blanket impls (`impl<T> Tr for T`), prelude types and
  external traits no longer produce edges.
- Untyped `let name = ...`, nested `fn` items, closure and pattern bindings
  shadow a same-named function.
- Go: a struct field named like a promoted method (`Run func()`) hides the
  embedded type's method, as Go's selector rule requires. Fields of function,
  channel and inline-struct type are now recorded for this purpose.
- The name lists added in the unreleased 0.3.2 draft (prelude names,
  `std`/`core`/`alloc` prefixes) are gone; they did not cover `serde_json` or
  glob imports and the binder makes them unnecessary.
- New evidence values: lookup tiers `name_binding` and `name_binding_refused`,
  refusal code `name_not_bound`.

Behavior change: `graph_hash` changes for any tree where 0.3.1 emitted one of
these edges. Fewer edges is the fix, not a regression. A receiver whose
written type is not a workspace type is now reported as
`receiver_type_unproven` with no `receiver_type`, instead of naming the
external type.

The frozen evidence fixture used `pub use crate::m1::item` for a module that
lives at `crate::chain::m1`, which rustc rejects; the old resolver accepted it
by suffix match. The fixture now uses valid paths. Its edge set is unchanged.

Parser additions are additive (`ParseResult.name_facts`); `SemanticUnit` and
`Edge` are unchanged. The parse cache schema is bumped to 4.

### CLI
- `lore check` and `lore scan` default to the current directory.
- `lore` with no command prints the help instead of a one-line banner.
- `lore check` takes `--goos`, `--goarch`, `--go-tag` and `--cache`. Before,
  only `scan` did, so `check` silently skipped build-constrained Go files with
  no way to include them.
- `lore check` ends with `result: ok` or `result: FAIL (N finding(s))`, and
  prints a `skipped:` line when files were left out of the scan.
- `lore check` no longer leaves its temporary snapshot in the temp directory
  (text mode without `--out`).
- Every `check` option is documented; `-v` is accepted as on `scan`.
- Commands are listed in workflow order; the root help states exit codes.

### Not fixed (reported as missing edges, never wrong ones)
Calls inside macro invocations (`vec![std::fs::read(..)]`), function pointers
and closures held in variables, `dyn Trait` and generic dispatch, Go
dot-imports, `go`/`defer` calls to workspace functions, and Go interface
dispatch. A capability rule can be bypassed through any of these; treat
`lore check` as a proof of what it reports, not of absence.

## [0.3.1] - 2026-12-03

### Highlights
- **External Library X-Ray (`lore pipes`)**: added deterministic external library reachability via iterative Tarjan SCC condensation + multi-word `u64` BitSet propagation + BFS shortest proof chains (`lore pipes snap.json`, `--ext <LIB>`, `--target <FILE_OR_UNIT>`, `--json`), strictly outside frozen `lore-ir`.
- **Transitive Path & Capability Firewall (`lore.toml`)**:
  - `[path_rules] forbid_transitive = [["src/domain", "src/infra"]]` catches multi-hop architectural leaks (`A -> B -> C`) with shortest witness chains.
  - `[capability_rules] forbid = [["src/domain", "std::fs"]]` blocks forbidden direct or transitive external library access with segment-boundary path matching (`src/domain` never false-matches `src/domain_extra`) and native **SARIF 2.1.0** emission.
- **`lore why` 360° & `lore impact` proof chains**:
  - `lore why --from A --to B --snapshot snap.json` now falls back to BFS shortest transitive proof paths when no direct edge exists, and supports external library targets (`--to std::fs`).
  - `lore why --unit <U> --memory <DIR> --note "..."` persists manual architectural decision records (`ReasonSource::Manual`) into memory.
  - `lore impact` now includes exact `proof_chain` per proven caller.
- **Slimmer `CallEvidence` JSON & Monorepo Benchmarks**:
  - Omitted empty/null optional fields in `CallEvidence` serialization (shrinking `prometheus/prometheus` snapshots from `93.26 MB` to `79.96 MB` and speeding `lore pipes` by `17%` with zero semantic change; optional `--compact-evidence` is planned for `v0.3.2`).
  - Added real-world monorepo benchmarks in `README.md`: `tokio-rs/tokio` (`461` files, `6,950` units in `649 ms`), `BurntSushi/ripgrep` (`3,797` units in `367 ms`), and `prometheus/prometheus` (`770` files, `12,846` units, `18,070` proven calls in `3.61 s`, `0` failed/partial, `0` `edges_without_basis`, `0` `heuristic_edges`).

## [0.3.0] - 2026-12-03

### Highlights
- **SARIF 2.1.0 & GitHub Code Scanning (`--sarif`)**: added deterministic SARIF 2.1.0 output to `lore check` and `lore rules` (extracting source file URIs for `[path_rules]` and config URIs for package/policy violations) with automated upload in `.github/workflows/lore.yml`.
- **Go G2 — Struct embedding & field chains**: parse Go embedded struct fields (`*Logger`, `pkg.Logger`) and multi-name field declarations (`a, b *T`); promote unique embedded methods layer-by-layer (depth <= 4, cycle-safe) with direct-method shadowing and strict `ambiguous` refusal on same-depth diamond collisions.
- **Go G3 — Typed `range` loops & container indexing**: extract concrete element types from Go slices (`[]*T`, `[]T`), arrays (`[N]*T`), and maps (`map[K]*T`), bind 2-variable `for _, v := range items` loops with loop-scoped `SourceScope`, and prove single-element indexing (`workers[0].Start()`, `byName["a"].Start()`) while leaving `[]any`, 1-var index loops, and slice ranges silent.

## [0.2.0] - 2026-12-03

### Highlights
- **Cross-platform Linux + Windows parity**: fixed `lore-git` executable path handling on Windows, normalized line endings via `.gitattributes`, added Ubuntu + Windows GitHub Actions CI (`cargo fmt --check`, `cargo clippy --all-targets -D warnings`, full `lore-ci.sh`), and automated Linux/Windows release builds with `SHA256SUMS.txt`.
- **Lean, deterministic CLI v2.0**:
  - Deterministic parallel parsing (`lore scan -j / --jobs N`) with byte-for-byte parity verified in CI.
  - Proof-carrying impact analysis (`lore impact <snap> --target ...` and `--git-diff <REV_RANGE>`).
  - Intra-crate architectural boundaries (`[path_rules]` in `lore.toml`).
  - Human-friendly selectors (`name`, `file::name`, `>= 6`-char hex prefix) in `lore why` and `lore history`.
  - One-shot `lore check . -j N` running both `rules` and `policy` checks.
  - Clean `Broken pipe` handling and removal of legacy web GUI + JS assets.
- **Rust call-graph accuracy**: same-language and same-`(file, module)` bare-name scoping, `TypeEnv` shadowing conflict reset, concrete `Box`/`Arc`/`Rc` deref, `Type::default()`, and panic-free `match` parsing (`0` ambiguous and `0` receiver conflicts on Lore self-scan).
- **Go frontend deep upgrades**: receiver-scoped method `UnitId`s, `interface` classified as `UnitKind::Trait`, compile-time interface assertions (`var _ I = (*T)(nil)`) emitting proven `Implements` edges, type assertions (`a, ok := x.(*T)`), scoped type switches (`switch v := x.(type)`), `(T, error)` tuple returns, and cross-package verified `ReturnBinding` resolution (`+59.3%` proven edges on `go-chi/chi`).
- **Crash-safe `O(N)` memory store**: linear-time `Snapshot::{added_since,removed_since,changed_since}`, atomic/backup-swapped `memory.json` writes on POSIX and Windows, and `unit_drift` summaries in `lore drift`.

## [Unreleased]
### Fixed
- `Result<T, E>` / `Option<T>` written return wrappers are no longer treated as
  proven inner-type facts. Parser keeps the wrapper on `FunctionReturn`; TypeEnv
  only binds the inner `T` when unwrapping is syntactically proven (`?` for
  `Result`). Unproven wrapper receivers no longer get false `inferred/return_type`
  edges to `T` methods; they remain conservative (no invented inner-type fact).
  Pattern-wrapper parsing (`Some(x)`/`Ok(x)`) is made wrapper-aware for future
  proof-based binding, but unproven pattern bindings stay conservative.
- Conservative typed propagation for method chains/returns (Step 2). Parser
  records method `owner_type` on written `FunctionReturn` facts and captures
  field-call/receiver shape in `ReturnBinding`; `-> Self` on methods resolves
  to the impl owner type. `TypeEnv` evaluates safe written receiver expressions
  (plain known receiver, known field segments, scoped `Type::new()`/path calls
  and method calls whose `(owner_type, method)` written return is unique) with
  bounded depth/passes. Resolved chains become `inferred/return_type` with
  `fact_link=unique_name` only when the written signature is unique; ambiguous,
  unknown, `dyn`/fn-ptr/indirect, or non-provable receivers remain
  refused/no_candidates with no invented edges. `SemanticUnit` and `Edge`
  remain frozen.
- Simple written local aliases now propagate receiver types conservatively:
  `let r = b;`, `let r = &b;`, and `let r = &mut b;` are recorded as
  `TypeSource::Alias` when RHS is a plain identifier, so field calls on `r`
  can resolve as `inferred/derived_literal` instead of `heuristic`. Complex
  RHS (`foo()`, `a.b()`, `*a`, indexing, etc.) remains unsupported and does not
  create alias facts.
- Local `use` aliases now normalize `self`/`super`/`crate` relative to the
  caller module scope before lookup, so function-body `use self::f; f()` and
  `use super::f; f()` resolve to the intended module/root targets instead of
  becoming ambiguous bare-name guesses. Marker-based local aliases no longer
  fall back to global `use_alias_target` when the normalized path misses.
- Block-local `use` bindings are scoped to the innermost block/unsafe/async
  block. `UnresolvedCall` now carries an optional parser-side `source_span`
  (never serialized into `lore-ir`) so distinct call sites in different blocks
  are not collapsed by dedup, preserving evidence for shadowed block-local
  calls. `SemanticUnit` and `Edge` remain frozen.
- Inline-module `use` records now carry their module path, so a `pub use` inside
  `mod api { ... }` resolves as `api::item` (and through longer `pub use`
  chains) without leaking as a bare alias to sibling callers. `super::f()` /
  `self::f()` that pop to the crate root now resolve to a root-file function
  even in path-fallback mode, instead of falling through to an ambiguous
  global bare name. `UseDecl` has one added syntax-only field; `SemanticUnit`
  and `Edge` remain frozen. The adversarial round-6 repro now resolves the
  two re-export/root cases correctly, keeps the bare call ambiguous, and
  reports the chain in `call_evidence`.
- README no longer contradicts the contract: LORE documents a deterministic,
  evidence-backed call graph while stating clearly that it is not a typechecker,
  not full Rust semantics, and not a security scanner. `scripts/lore-docs-check.sh`
  guards the claim and is wired into `scripts/lore-ci.sh`.
- Call decisions are now sound at the negative cases. A typed receiver can only
  bind a written `impl` method (never a same-named free function), conflicting
  written receiver facts produce `resolution=refused` with a `receiver_conflict`
  lookup, `crate::absent()` no longer crosses into another crate, a foreign path
  cannot borrow the caller crate's re-exports, and closure-local `use` aliases
  no longer leak to calls outside the closure.
- `lore policy` recomputes `edges_without_basis` and `heuristic_edges` from
  `call_evidence` and rejects tampered provenance or `edge_added=true` on a
  refused record. `lore rules --strict-config` keeps exit 2 for missing package
  data.
- Parser fidelity: raw identifiers, trait signatures, qualified struct
  literals, fully qualified `<T as Trait>::m()` calls, and call-returning-a-call
  expressions are handled; constants, associated items, `Self {}`, and
  duplicate type names no longer create false facts or `Implements` edges.
- `lore policy` now rejects missing or unknown `decision`, `resolution`,
  `fact_link`, and `edge_added` fields instead of silently treating an unbased
  edge as based, and it refuses a `calls_edges` count that has no matching
  `edge_added:true` evidence. Turbofish struct literals (`Config::<T> { .. }`)
  again produce a constructor fact. The last self-scan heuristic edge is gone:
  `TypeEnv::new` now writes the receiver type, so `env.local_lookup(...)` is
  `inferred`/`literal` instead of a bare-name guess (`heuristic_edges=0`).
- A relative `--root .` no longer degrades Cargo-backed crate identity to a
  path guess: metadata `src_path` values are stripped against the absolute
  counterpart of the root, so absolute and relative roots produce identical
  `caller_crate` / `crate_source` evidence.
- Pre-commit review fixes: the gate is fully `--locked --offline`; proc-macro
  and custom library targets share one crate-kind predicate between `CrateMap`
  and the default scan; `--strict-config` keeps exit 2 for present-but-malformed
  package data; the std-collection refusal list is documented consistently.
- Vendored files without a Cargo target report `crate_source=path_fallback`
  per evidence record; shell scripts avoid Bash 4.3 empty-array failures, use
  this checkout's locked CLI for install/archive, and tolerate absent grep
  matches. Docs now state that only plain `pub use` is a cross-crate re-export.

### Added
- Scope-safe closure facts. The Rust backend now records each closure's stable
  byte range on calls, let bindings, option patterns, aliases, and return
  bindings, and extracts typed `|x: T|` / `|(a, b): (A, B)|` parameters.
  `TypeEnv` keeps closure facts in a separate scope index: a call sees the
  innermost enclosing closure, so `|(idx, unit): (usize, &SemanticUnit)|` resolves
  inside that closure without withdrawing or rebinding an outer same-named
  local. Conflicting written types inside one closure stay unknown. The byte
  range is only a scope key — `SemanticUnit`, `Edge`, and `graph_hash` are
  untouched.
- `lore suggest <SNAPSHOT> [--json]` reformats `call_evidence.proxy_candidates`
  as `proxy_unique_method_owner` / `unique_name` leads for plain untyped field
  calls with exactly one written method owner. It never rescans or edits the
  graph. Std-collection names needing a receiver type are excluded so a local
  `push` / `is_empty` is not offered as evidence about a `Vec`.
- Optional `[call_graph] max_heuristic_edges` in `lore.toml`. Unset means
  visible-only; setting it makes excess heuristic edges a policy failure.
  `lore policy <SNAPSHOT> [--config FILE] [--json]` reports the evidence
  contract, and `scripts/lore-gate.sh` invokes it with the same config as
  `lore rules`. `edges_without_basis == 0` and a present `provenance` block stay
  mandatory.
- Written-token invariant tests in the frozen corpus: every non-`none`
  `receiver_type` and every proxy owner must appear in scanned `.rs` text,
  `fact_link` must follow `receiver_source`, and every inserted edge must have
  a declared basis. No new `FactRegistry` is introduced.
- Extended the std-collection refusal list with `push` and `contains`. The
  typed-closure expansion had exposed 20 false heuristic edges (`Vec::push` →
  `TypeEnv::push`, `HashSet::contains` → `SourceScope::contains`) that the
  original four-name list missed; the LORE self-scan now returns to
  `heuristic_edges=0` while keeping the new inferred closure edges.
- Provenance is now explicit and machine-checkable. `call_evidence` carries
  `fact_link` (`literal` / `derived_literal` / `unique_name` / `none`), a
  separate axis from `resolution`: a `return_type` edge is written evidence
  connected through a **name-uniqueness proxy**, not a proof. Scan JSON adds an
  informational `provenance` block with `edges_without_basis` plus the
  `fact_link` distribution. `scripts/lore-gate.sh` now rejects any inserted edge
  without a declared basis (explicit path, written receiver fact, or explicitly
  labeled heuristic), while reporting — not banning — `heuristic_edges` as a
  repository policy decision. `lore why` prints an `axes:` line that states
  `strategy` (`resolution`) and `outcome` (`decision`) for every record, with a
  total matrix and an explicit `INCONSISTENT` warning for `refused` + `edge`.
  A CI mutation test (`decoy_return_type_withdraws_the_edge_in_ci`) adds a second
  written return type to the frozen fixture and proves the proxy edge is
  withdrawn instead of guessed. `docs/JSON.md` documents the matrix and the
  proxy semantics. Frozen manifest regenerated: `graph_hash`, `architecture_hash`,
  and `edges_digest` are unchanged; only `evidence_digest` and the new
  `fact_link.*` counts moved. No `lore-ir` field or `graph_hash` rule changed.
- Shallow receiver-type recovery for field calls. The Rust backend records
  annotated `let` bindings, typed parameters, `impl` receivers, and declared
  struct fields outside `lore-ir`; `lore-cli/src/call_graph/types.rs` turns
  them into a caller-local `TypeEnv`. `obj.method()` now resolves as
  `Type::method` when a fact exists (`resolution: "inferred"` with
  `receiver`, `receiver_type`, and `receiver_source` in evidence and in
  `lore why`), and deliberately emits **no edge** rather than falling back to
  a bare name when a known type has no local method. Without any type fact the
  unique-name rule remains, explicitly labeled `heuristic`. Conflicting
  declared types for one name are treated as unknown, not guessed.
- `resolution` now has four values: `exact | inferred | heuristic | refused`.
  The former `reexport_depth_exceeded` lookup is gone because the depth cap
  itself is gone: re-export chains are bounded only by a visited set over
  `(module key, callee)`, so cycles terminate and long chains resolve. Golden
  tests cover a 12-hop chain, a cycle, the receiver sources, typed rejection
  of external methods, and the explicit `heuristic` / `refused` labels.
- Complex receivers no longer produce false heuristic edges. When a field call
  has no type fact **and** its receiver is a chained/computed expression
  (`arr.iter()`, `display.trim()`, a multi-line chain), the bare-name guess is
  refused: no lookup, no edge, decision `no_candidates`, `resolution:
  "refused"`. A new `FieldBareNameRefused` lookup tier and `is_simple_receiver`
  guard make the absence explainable in evidence and `lore why`. This removes
  the bulk of the 362 heuristic edges (the `collect`/`is_empty` clusters were
  mostly std-library calls bound to unrelated local helpers); plain-name
  receivers such as `graph.add_unit()` keep the labeled `heuristic` behavior.
  The frozen evidence corpus manifest was regenerated explicitly with
  `LORE_PRINT_EVIDENCE_MANIFEST=1`.
- Audited all remaining heuristic edges against the source before changing any
  rule: 219 were present, and 95 were demonstrably false (`Vec`/`String`/
  `HashMap`/`str` calls to `is_empty` ×46, `len` ×32, `get` ×16, `find` ×1 bound
  to same-named `MemoryStore` methods in another crate). A conservative refusal
  list for those four names now adds the `field_std_name_refused` lookup tier;
  it can only remove edges, never add them, and leaves project-specific names
  (`add_unit`, `set_language`, `collect`, `finish`, …) alone. The LORE self-scan
  drops from 873 to 804 calls edges and from 219 to 127 heuristic edges; a
  golden test proves a decoy `len` produces no edge while `add_unit` still does,
  and `lore why` distinguishes both refusal reasons.
- Deep-audited the remaining heuristic edges and added four more written-syntax
  receiver facts: `Foo::new()` / `Foo::new_scoped()` / `Foo { .. }` initializers
  (with `.unwrap()` / `.expect()` / `?` unwrapping), a uniquely named function's
  explicit `-> Type` (unwrapping only written `Result<T, E>` / `Option<T>`),
  `let y = x.clone()` carrying the source local's already-known type, and
  `Some(x)` over a local with a written `Option<T>` annotation. Each adds a
  `receiver_source` / `receiver_*` lookup tier, stays outside `lore-ir`, and
  never falls back to a bare name when the recovered type has no candidate.
  Constructor-only acceptance deliberately excludes arbitrary associated
  functions (`Foo::parse()`), and ambiguous return types or option sources
  produce no edge. The LORE self-scan goes from 804 to 865 calls edges with
  heuristic **edges** dropping from 127 to 0; the frozen evidence corpus gained
  a fixture covering all four new sources and was regenerated with
  `LORE_PRINT_EVIDENCE_MANIFEST=1`.
- The final two heuristic edges were closed without adding library semantics.
  The pattern engine now also records `if let Some(x) = &local` and
  `while let Some(x) = local`, reducing a written leading `&` to the annotated
  `Option<T>` local; LORE's own source makes the two anchors explicit with
  `let config_obj: Option<PackageRulesConfig>` (`rules.rs`) and
  `let unit: &SemanticUnit = unit` (`scan.rs`). Both edges are now `inferred`
  with `receiver_option_pattern` / `receiver_annotation` tiers
  (`PackageRulesConfig::forbid_pairs`, `SemanticUnit::primary_reason`). No
  `Result::ok`, iterator, or other `std` behavior was encoded; 525 heuristic
  decisions remain in `call_evidence` but none of them create a `Calls` edge.
- `architecture_hash` in scan JSON: `graph_hash` plus canonical package names
  and package dependency edges, sharing the exact state function used by the
  memory store. `graph_hash` stays the frozen units+edges digest; callers that
  need to notice a Cargo.toml-only change now have an explicit field.
- Package-layer DAG is now verified from `Cargo.toml` itself:
  `lore-cli/tests/cargo_metadata_dag.rs` asks Cargo for workspace dependencies
  (`metadata --offline --locked --no-deps`, so no network is needed), asserts
  the expected layer edges, and fails on a cycle. A synthetic triangle guards
  against a vacuous cycle detector. `lore rules` still checks the edges present
  in scan JSON; this test covers what happens when that JSON is wrong.
- Frozen evidence corpus: `lore-cli/tests/fixtures/evidence_corpus/` (30 files)
  plus the integration test `lore-cli/tests/evidence_corpus.rs`, which drives
  the built `lore` binary. Keeping it under `tests/` avoids adding synthetic
  functions to the source tree that `lore scan` dogfoods. The tests assert semantic
  oracles and a frozen digest over the entire evidence table, emitted edges,
  both hashes, and decision/resolution/receiver-source counts. Regeneration
  is explicit via `LORE_PRINT_EVIDENCE_MANIFEST=1`.
- Call resolution negative corpus for three silent-failure modes: an explicit foreign-crate path can no longer be captured by a same-named local module (the call becomes `ambiguous` with both lookup tiers in evidence), colliding crate directory names are no longer treated as Cargo facts for unrelated files, and a dead first module key no longer stops the search of later re-export keys. The old re-export depth cap and its `reexport_depth_exceeded` lookup were removed later — chains are now bounded only by a visited set. Golden tests assert the exact decisions; `docs/JSON.md` updated.
- `call_evidence` now labels every decision with `resolution: "exact" | "heuristic"`. A heuristic decision is one whose receiver type was unavailable and which matched a unique bare function name; this makes the syntax-only guess visible instead of presenting it as a proven edge. The frozen IR, `graph_hash`, and the baseline decision dump are unchanged.
- `lore why --from <CALLER_ID> --snapshot snap.json [--json]` now works without `--to`. It explains every decision of one call site, including `no_candidates` and `ambiguous` records whose `to` is `null`, with a plain-language reason, the exact lookup tiers, and the `resolution` label. The `--to` edge form is unchanged and also prints `resolution`. `docs/JSON.md` updated.
- Release profile now strips symbols and uses thin LTO: the `lore` binary shrinks from 8.5 MB to 3.58 MB with byte-identical scan output.
- Executable JSON contract: `lore-ir/tests/constitution.rs` freezes unit/reason field names, forbids wall-clock inside units, verifies unknown fields are ignored, and scans unit-defining IR sources for non-deterministic tokens.
- `lore-parser/tests/parser_contract.rs` proves the `Parser` trait is language-agnostic using a non-Rust toy backend (object-safe, deterministic, path-scoped IDs).
- `scripts/lore-ci.sh` is the single contract definition (both contracts, full suite, script syntax, architecture gate with `calls_edges > 0`, memory dedupe, and evidence explanations); `.github/workflows/lore.yml` fetches locked dependencies and runs that same script.
- New `lore-git` crate turns git history into deterministic `Reason::from_commit` values with stable `DeveloperId` authors; pure parsing/conversion is separated from the thin `git log` invocation.
- New `lore why` command prints those commit reasons as text or JSON. It accepts either a repository-relative `PATH` or `--unit <UNIT_ID> --snapshot <SNAPSHOT>`, resolving the UnitId to its `file_path` so git reasons are addressable by LORE identity, not only by path. Both forms reuse the IR's strict relative-path rules.
- `lore-git` now resolves git itself: `LORE_GIT` override, then PATH, then standard Windows install locations. `lore why` works on Windows without manually editing PATH, and the override/error messages say so.
- `MemoryStore` is now file-backed: `lore scan --memory <DIR>` appends a compact `Snapshot` to `<DIR>/memory.json`, completing the `scan → memory → why → history` loop. Storage is atomic (temp file + rename) and `lore-ir` gained `Snapshot::from_digests_at`, `logical_timestamp`, `record_at` / `record_digests_at`, and `UnitDigest::new` so a scan can be stored without rebuilding the graph.
- `Snapshot` digests carry optional `name` / `file_path` (serde defaults keep old snapshots readable). `lore history <UNIT_ID> --memory <DIR>` reads the persistent log; the legacy `--dir <snapshot folder>` form remains supported. `lore why --unit <UNIT_ID> --memory <DIR>` resolves the most recent stored path for a UnitId before harvesting git reasons.
- Scan JSON now emits `graph_hash` (deterministic digest of units + edges) so memory dedupe can detect "nothing changed". `scripts/lore-ci.sh` now runs an end-to-end memory loop: two identical scans must dedupe to one snapshot, then `history --memory` and `why --memory` must succeed.
- `lore drift --memory <DIR>` replays stored snapshots and reports architectural changes over time (`package_added`, `edge_added`, `units_changed`, etc.) as text or `--json`. Snapshots now persist a sorted package summary (`packages` + `package_edges`) with serde defaults for backward compatibility. Contract documented in `docs/JSON.md`.
- `lore why --unit <UNIT_ID> --memory <DIR> --record` persists git-harvested reasons in a separate append-only `reasons` log in `memory.json`, deduped by a content-derived key (no wall-clock). Without `--record`, stored reasons are served first (`origin: "memory"`) so explanations survive git loss; otherwise git is harvested as before. `MemoryStore` gained `record_reason` / `reasons_for` / `StoredReason`. Contract documented in `docs/JSON.md`.
- Call graph: `lore-parser` exports `unresolved_calls` (syntactic callee names from function bodies) and `lore scan` resolves them project-wide with strict unique-name matching against `Function`/`Method` units. `calls_edges` is now reported in scan/structure JSON and text. Ambiguous names, external callees, recursion, and macros are skipped (no ghost edges). Contract documented in `docs/JSON.md`; Tira Mail now shows 872 call edges.
- Call graph resolution now understands scopes and `use` imports: `ParseResult` additionally exports `unit_scopes` (scope strings keyed by `UnitId`, without changing the frozen `SemanticUnit` schema) and `use` declarations. `lore scan` indexes `{scope}::{name}` suffixes (including `Type::method` and `module::func`), derives scopes for file-based modules and workspace crate roots, normalizes `crate` / `self` / `Self` / `super` path markers and repeated-impl `#hash` suffixes, expands single-item and simple grouped imports, and follows one-hop module re-exports only when direct lookup finds nothing. An edge is still emitted only when exactly one candidate remains. Qualified calls never fall back to bare names; field calls remain unique-name-only. Trait-impl methods additionally expose their receiver type so `Type::method()` resolves even though the UnitId scope is `Type::Trait`; two traits with the same method on one type remain ambiguous. Regression tests cover scoped methods, trait-impl receiver calls, module functions, both alias forms, file-module and crate-root scopes, re-exports, ambiguity, no-ghost fallback, and field calls. Contract updated in `docs/JSON.md`; Tira Mail validation ends at 912 call edges (43 legitimate edges recovered, 3 old ghost edges removed).
- `use` parsing is now structural instead of text-based. `lore-parser` walks the `use_declaration` AST (`argument`, `use_list`, `scoped_use_list`, `use_as_clause`, `use_wildcard`, `visibility_modifier`) and records `is_glob` / `is_pub` on `UseDecl` without touching the frozen `SemanticUnit` schema. Arbitrarily nested groups, `self as alias`, raw identifiers, `pub(crate) use`, globs, and glob re-exports are supported; globs are expanded only through **public** re-exports, so a private `use` no longer masquerades as `module::item`. Re-export keys now cover every suffix of the module path (`src/a/b.rs` → `a::b`, `b`), and explicit re-exports are preferred over globs. Contract and regression tests updated in `docs/JSON.md`; the adversarial fixture goes from 12 to 14 resolved call edges (glob re-export and nested-module re-export), while the private-import case stays unresolved. At that stage Tira Mail remained at 912 call edges.
- Call resolution is now crate-aware and body-local. `lore scan` derives a crate name from any `crates/<name>/src/...` path (`-` becomes `_`), indexes crate-qualified keys for both file modules and inline `mod` scopes, and uses priority tiers (caller crate, exact written path, legacy suffixes) so a same-named function in another crate cannot create a false ambiguity. A leading `crate` marker is rewritten to the declaring crate's name in both aliases and re-exports. `ParseResult` gains `local_use_decls: Vec<(UnitId, UseDecl)>` for `use` statements inside function bodies; they shadow file-level aliases only for their own caller. Public re-exports are followed as chains with a visited set and depth cap. Regression tests cover two crates with the same module name, explicit cross-crate paths, crate markers in aliases, local-import isolation, and multi-hop re-exports. `docs/JSON.md` updated; the adversarial fixture still resolves 14 edges with byte-identical snapshots, LORE dogfooding rises to 827 call edges, and Tira Mail reaches 916 (informational only).
- Call resolution now lives in `lore-cli/src/call_graph/` (`identity`, `keys`, `index`, `resolve`, `evidence`); `scan.rs` is filesystem/parse/JSON orchestration only. A move-only baseline check proved the three external fixtures stayed byte-identical and every unchanged LORE self-scan edge survived; the self-scan difference is limited to the new source files and the relocated resolver. The full CI contract remains green.
- Crate identity now comes from `cargo metadata` targets (`targets[].name` + `targets[].src_path`) instead of folder names. A target named `lore` in `lore-cli/` is addressed as `lore`; the folder-derived name remains only as an explicitly marked `path_fallback` when metadata is unavailable. `CrateRef`, `CrateMap`, and `CrateSource` make the provenance testable; tests cover lying directories, hyphenated target names, nested crates, and ignored test targets.
- Golden edge corpus (`call_graph/golden_tests.rs`) now asserts exact `(from, to)` sets plus explicit negative cases (private `use`, ambiguity, wrong-crate route), not merely edge counts. Evidence tests prove every emitted edge has exactly one matching `Edge` decision record.
- Scan JSON now carries a `call_evidence` side table outside `lore-ir`: each call records its decision, sorted candidates, every lookup tier with keys and match state, caller/target crate, crate-source provenance, and whether an edge was actually inserted. `graph_hash` is unchanged by this table, and `LORE_DECISION_DUMP` stays byte-neutral for the normal JSON. `lore why --from <CALLER_ID> --to <CALLEE_ID> --snapshot snap.json [--json]` explains an edge from this table without git. Contract documented in `docs/JSON.md`.

### Fixed
- `scripts/lore-gate.sh` no longer treats `structure` and `graph` as
  informational: both propagate their exit codes with stderr visible, so a
  broken analysis can no longer be reported as a passing gate. The gate also
  asserts `calls_edges > 0` itself instead of relying on a separate CI-only
  check, and now requires at least as many `edge_added:true` evidence records
  as graph edges — an edge without an audit record cannot be explained by
  `lore why`. A synthetic scan with edges but no evidence is rejected.
  `docs/OPERATOR.md` and `docs/JSON.md` document the mandatory stages.
- The IR no longer calls `Utc::now()` on its default snapshot path:
  `Snapshot::from_graph` and `MemoryStore::record` derive `created_at` from
  `graph_hash` (falling back to the Unix epoch for an unparseable hash), so the
  same graph always gets the same snapshot ID. `from_graph_at` / `record_at`
  keep explicit stamps for tests and backfills. `record`, `record_at`, and
  `record_digests_at` now return the existing entry instead of appending a
  second snapshot with the same ID; `push_snapshot` stays append-only for the
  CLI, which dedupes its own package-aware state.
- `append_from_scan` dedupes against the entire snapshot log instead of only
  `latest()`. A sequence `A → B → A` used to append a second copy of A; it is
  now a no-op, including for package-only state changes.
- `logical_timestamp` now derives sub-second precision from the next 28 bits
  of the content hash instead of using only its leading 32 bits as seconds.
  Two distinct states sharing a 32-bit hash prefix used to collapse onto one
  `created_at` and therefore one snapshot ID; the collision window is now
  about 2^60. A regression test builds two hashes with the same prefix and
  proves both the timestamp and the resulting snapshot ID differ. Still fully
  deterministic — no wall clock is read.
- Memory dedupe and `lore drift` now compare `(graph_hash, packages, package_edges)` instead of `graph_hash` alone. `graph_hash` covers units and graph edges only, so a Cargo.toml-only dependency change used to be silently discarded — and even when recorded, `drift` skipped it. The logical timestamp and snapshot ID are derived from a hash of the full stored state; `graph_hash` itself is untouched. Regression tests cover package-only, package-edge-only, and reordered-package cases.
- `.github/workflows/lore.yml` now runs `scripts/lore-ci.sh` after `cargo fetch --locked`, instead of a weaker step list that skipped the `calls_edges > 0` assertion and the memory/evidence checks.
- `scripts/lore-gate.sh` and the memory/evidence section of `scripts/lore-ci.sh` always run `cargo run` from this checkout; a stale `lore` installed on `PATH` can no longer decide whether a revision passes. The evidence-extraction pipelines use `sed -n '1p'` instead of `head -n 1`, which under `pipefail` could abort CI with SIGPIPE once the evidence table grew.
- `lore diff` now parses snapshot stamps with `serde_json`; compact scan JSON no longer makes all stamp changes invisible.
- `rules`, `graph`, and `check` now exit 2 when **either** `packages` or `package_dependency_edges` is missing, matching `docs/JSON.md`.
- `scripts/lore-archive.sh` and `scripts/lore-gate.sh` resolve the LORE repo from the script location instead of a hardcoded `/home/ghost141/Desktop/Lore`.
- `scan` only applies `target`/`.git` skip rules below the identity root; repos stored under a `target/` ancestor are no longer skipped.
- Repeated `impl` headers use a content-derived scope suffix, so inserting an impl no longer renames existing UnitIds; methods now share that disambiguation.
- Reasons no longer carry wall-clock timestamps (forbidden by `docs/JSON.md` for units).
- `check` uses the same `.git`-based identity root as `scan` and writes to a unique temporary snapshot path.
- Hotspot filtering removes test noise before taking `--max-hotspots`.
- Plain `//` comments now terminate doc-comment attribution.
- Removed remaining `expect()` calls from `MemoryStore::record` and `RustParser::new`.
- `lore-ir` and `lore-parser` versions synced to `0.1.23`.
- Memory snapshots use content-derived logical timestamps instead of wall-clock time, so scanning an unchanged tree twice converges to one snapshot instead of producing a new entry.
- `scripts/lore-ci.sh` memory dedupe check counts `graph_hash` **values** rather than the literal string `"graph_hash"`, which also appears as a unit name in the scanned repo and caused a false failure.
- `lore --help` now shows a stable `Usage: lore [COMMAND]` instead of the platform-specific `lore.exe`, documents `--memory` in the `why` summary, and lists the full `scan → why → history` memory loop in Quick start.
- Rust `Implements` edges are resolved after the whole file is walked, so an `impl Trait for Type` that appears before its type declaration (valid Rust) no longer loses its edge. Regression test added.
- `Implements` edges now resolve across files: `lore-parser` exports unresolved impl references in `ParseResult`, and `lore scan` resolves them with a project-wide index of `Struct`/`Enum`/`Trait` names. Ambiguous names and external traits are skipped (no ghost edges). `implements_edges` on the Tira Mail project went 3 → 4 → 5 after the two fixes; contract documented in `docs/JSON.md`.

## [0.1.23] — 2026-11-01
### Added
- `rules --json` includes `config_warnings` and supports `--strict-config` for unknown forbid packages
- Scan JSON now emits `constitution_digest` + `constitution_version` (Constitution of the scanned root)
- `lore diff` reports `constitution_changed` between snapshots

### Fixed
- Production `unwrap()` calls in lore-cli command layer replaced with graceful error handling (no runtime-path unwraps remain)
- Removed tautological runtime `assert!` invariants in scan (panic risk eliminated)

## [0.1.22] — 2026-10-18
### Fixed
- `lore scan --root . .` no longer skips all files (relative root identity fix)

### Added
- `scripts/lore-archive.sh` for dated snapshots
- `docs/AGENT.md` AI agent contract

## [0.1.21] — 2026-10-18
### Added
- README.md with Install section (cargo install --path lore-cli --force)
- scripts/install-lore.sh hardened (resolves repo root relative to script)
### Changed
- Banner and help mention full install command with --path lore-cli

## [0.1.20] — 2026-10-18
### Added
- `scripts/install-lore.sh` for installing `lore` on PATH
- Install section in docs/OPERATOR.md

### Changed
- Banner and help mention install path if `lore` is not on PATH

## [0.1.19] — 2026-10-18
### Changed
- Clearer CLI help text for programmers (about, long_about, examples)

## [0.1.18] — 2026-10-18
### Added
- `lore` (no subcommand) prints identity banner with emblem ASCII art
- `lore scan` quiet by default (single summary line); `--verbose`/`-v` for full report

## [0.1.17] — 2026-10-18
### Added
- `rules --json` includes `config` field (path or null)
- Config discovery from scan JSON `root` field
- `scripts/lore-gate.sh` supports optional third arg for `--config`
- Fixture test: forbid existing edge → exit 1

## [0.1.16] — 2026-10-18
### Fixed
- Config parse errors now reported as `invalid config` instead of `invalid JSON`

## [0.1.15] — 2026-10-18
### Changed
- lore.toml parsing uses official toml crate (replaced hand-rolled parser)
- rules prints config source path (config: ... or embedded defaults)
- invalid lore.toml via --config returns clear error (no silent fallback)

## [0.1.14] — 2026-10-18
### Changed
- `lore check` default output is quieter (preamble + rules); full scan/structure/graph behind `--verbose`
### Fixed
- `lore check` JSON mode no longer dumps scan text to stdout

## [0.1.13] — 2026-10-18
### Added
- `lore check <PATH>` one-shot gate: discover root, scan, rules, structure, graph
- `--json`, `--out`, `--no-structure`, `--no-graph`, `--all-rs` flags for check
- Clearer clap help with examples and depth ceiling

## [0.1.12] — 2026-10-18
### Fixed
- Mermaid display labels sanitized (newlines/tabs replaced with space)
- cargo metadata manifest path no longer panics on non-UTF-8 paths

## [0.1.11] — 2026-10-18
### Changed
- Split lore-cli/src/main.rs into modules (error, json_units, scan, diff, history, structure, rules, graph). Logic-preserving.

## [0.1.10] — 2026-10-18
### Added
- `lore graph <SCAN.json>` Mermaid package dependency export

## [0.1.9] — 2026-10-18
### Added
- `lore structure <SCAN.json>` deterministic structure summary
- `lore rules <SCAN.json>` package layer gates (no cycles, ir upward, parser to cli)

## [0.1.8] — 2026-10-18
### Added
- Package/crate dependency edges from cargo metadata: packages[], package_dependency_edges[], package_dependency_edge_count
- Text summary: packages: N, package_dependency_edges: M
- Package edge diff in `lore diff`: added/removed/unchanged when both snapshots have data

## [0.1.7] — 2026-09-27
### Added
- `lore history <UNIT_ID> --dir <DIR>` reads unit history across scan JSON snapshots
- `--json` output for `lore history`
- No SQLite
### Changed
- diff text groups units by file_path (display only; stamp unchanged)

## [0.1.6] — 2026-09-23
### Added
- Scan JSON/text stamp: lore_version, lore_parser_version, all_rs, cargo_metadata_available
- JSON skipped_files[] (sorted identity paths); files_skipped == skipped_files.len()
### Changed
- diff warns on stamp mismatch or pre-stamp snapshots; still compares units (exit 0)
### Fixed
- Dead CliError::NotRustFile removed

## [0.1.5] — 2026-09-15
### Added
- Default scan skips tests/ and, when cargo metadata works, keeps lib/bin sources only.
- `--all-rs`: all .rs except target/ and .git/.
- `files_skipped` in text and JSON; `files + files_skipped == candidates`.
- `cargo metadata` via subprocess; warn and fall back on failure.

## [0.1.2] — 2026-09-15
### Added
- CLI: JSON `partial_files` and text `warn: partial parse:` list partial identity paths
- CLI: `unsafe_items` count (unsafe fn, unsafe impl, unsafe blocks)
- CLI: `contains_edges`, `implements_edges`, `other_edges` edge-kind counts
- Parser: local type registry for `Implements` edges (`impl Trait for Type` only, same-file)
- Parser: `unsafe_count` in `ParseResult`
### Changed
- `ParseResult` now includes `unsafe_count: u32`

## [0.1.1] — 2026-09-15
### Added
- CLI: --json, --max-hotspots N
### Changed
- CLI empty-result messaging (no .rs / no units / hide empty hotspots)
- JSON hotspot hotness rounded to 2 decimal places
- CLI hotspots omit test modules and files under tests/ paths

## [0.1.0-identity] — 2026-09-15

### Fixed

- Unit identity is stable under a shared `--root` via pure `std::path::Component` stack (`canonicalize_relative`).
- Removed path-string aliases / special-case matches from production identity code.

### Added

- `lore scan <PATH> [--root <ROOT>]` with `.git` root discovery and `root:` / `files_partial` in summary.
- Partial-parse determinism test (earlier units keep IDs when a later syntax error exists).

### Notes

- Structural hotspots only; no Git churn.
- Rust-only parser (tree-sitter).
