//! Deterministic evidence-corpus fixture. This tree is scanned by
//! `evidence_corpus.rs`; do not add comments that change call shapes casually.

pub mod types;
pub mod calls;
pub mod ambiguous;
pub mod reexport;
pub mod chain;
pub mod cycle;
pub mod alias;
pub mod heuristic;
pub mod external;
pub mod recursive;
pub mod generic;
pub mod syntax_facts;
