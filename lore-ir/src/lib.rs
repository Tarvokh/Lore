//! `lore-ir`: the semantic heart of LORE Core.
//!
//! LORE is an **architectural nervous system**: it remembers *why* code is
//! written the way it is, not just *what* it does. This crate defines the
//! vocabulary every other crate shares:
//!
//! - [`SemanticUnit`] — one meaningful code entity (what exists),
//! - [`Reason`] — a structured explanation (why it is that way),
//! - [`ArchitectureGraph`] + [`Edge`] — live, lightweight current state,
//! - [`Snapshot`] + [`MemoryStore`] — append-only historical digests,
//! - [`UnitId`] / [`EdgeId`] / [`DeveloperId`] / [`ContentHash`] —
//!   deterministic identities (never random, never line-number based).
//!
//! # Example
//!
//! ```rust
//! use lore_ir::{ArchitectureGraph, EdgeKind, Reason, SemanticUnit, UnitKind};
//!
//! let mut unit = SemanticUnit::new(UnitKind::Function, "src/cache.rs", "get", "fn get() {}").unwrap();
//! unit.add_reason(Reason::manual("Hot path: keep lock-free", None).unwrap());
//!
//! let mut graph = ArchitectureGraph::new();
//! graph.add_unit(unit);
//! assert_eq!(graph.unit_count(), 1);
//! ```

mod error;
mod graph;
mod memory;
mod reason;
mod semantic_unit;
mod types;

pub use error::LoreError;
pub use graph::{ArchitectureGraph, Edge};
pub use memory::{logical_timestamp, MemoryStore, Snapshot, StoredReason, UnitDigest};
pub use reason::{Reason, ReasonSource};
pub use semantic_unit::SemanticUnit;
pub use types::{
    canonicalize_relative, normalize_path, ContentHash, Developer, DeveloperId, EdgeId, EdgeKind,
    Language, UnitId, UnitKind, SCHEMA_VERSION,
};
