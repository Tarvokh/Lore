# Lore Map

Proof-first, corpus-driven. No invented edges. No silent heuristics.

## Current Baseline
- Contracts: `SemanticUnit` 8 fields, `Edge {id,from,to,kind}` frozen; evidence outside IR/`graph_hash`; `LORE CONTRACT OK`.
- Go frontend measured on real corpora: kustomize (go.work), opentelemetry-go (nested go.mod), etcd (go.work) => `ambiguous 0, basis 0, heur 0`.
- GUI: read-only consumer (project roots, build context, refusal summary/drill-down).

## Next (only with evidence)
1. **Corpus hunting**: scan harder go.work/replace/vendor/generated/build-tag repos; record scorecards (`scripts/lore-scorecard.py`); fix only provable gaps with fail-first tests.
2. **`go.work use` semantics**: only if corpus shows current discover/report behavior causes a provable gap or misleading diagnostics.
3. **Rust depth**: syntax-provable patterns only, driven by observed corpus gaps.
4. **GUI depth (read-only)**: filter/link refusals by root/package/build context; no second source of truth.
5. **Scale/perf**: profile and optimize without changing precision/contracts.

## Never
- No type inference, no guessed edges, no silent heuristics.
- No frozen-contract drift.
- No push/PR/archive changes without explicit permission.