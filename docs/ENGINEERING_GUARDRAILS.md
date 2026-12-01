# Engineering Guardrails (Proof-First)

## Coverage (scorecard v2, conservative v1)
- Use `scripts/lore-scorecard.py` for corpus audits. It reports refusal/no_candidate breakdowns with a conservative classifier (informational).
- Never add heuristics/guesses to reduce `refused` or `no_candidates` unless a fail-first test proves a syntactic fix.
- Contract drift: `ambiguous`, `edges_without_basis`, `heuristic_edges` must remain `0` on guarded corpora unless explicitly re-baselined with proof.

## Performance (baseline)
- Use `scripts/lore-perf-baseline.py` to record wall time and size counts on a fixed corpus set.
- No perf optimization without: (1) baseline artifact, (2) determinism preserved (`cache == no-cache`, scorecard semantic equality), (3) no precision regressions.

## Refactor discipline (resolve/types)
- Strangler seams only: extract one unit at a time with unchanged signatures/trace where possible.
- Before/after scorecard diff on reference corpora (`lore-scorecard-diff.py`) for any lookup/index change.

## Language admission
- New frontend/language requires: syntax-provable facts, explicit refusal model, adversarial corpus, CI gate, and docs/JSON impact review. Dynamic languages default to refusal-heavy static surface.
