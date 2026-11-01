//! [`Snapshot`] and [`MemoryStore`]: lightweight architectural memory.
//!
//! Separation of concerns (deliberate):
//! - [`crate::ArchitectureGraph`] = **live** current state (mutable, full units).
//! - [`Snapshot`] = **frozen** digest of one moment (immutable, IDs + hashes only).
//! - [`MemoryStore`] = **ordered** snapshot history (append-only log).
//!
//! A snapshot never embeds full [`crate::SemanticUnit`]s or [`crate::Reason`]s,
//! so long histories stay small. Anything needing full detail reloads the
//! unit from the live graph or re-parses source; the digest is enough to
//! answer "what changed?" via set-diff on `(id, content_hash)` pairs.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::LoreError;
use crate::graph::ArchitectureGraph;
use crate::types::{ContentHash, UnitId, UnitKind, SCHEMA_VERSION};

/// Minimal per-unit fingerprint stored in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitDigest {
    /// Stable identity of the unit.
    pub id: UnitId,
    /// Content hash at snapshot time.
    pub content_hash: ContentHash,
    /// Kind (lets readers filter without the live graph).
    pub kind: UnitKind,
}

/// A frozen, lightweight summary of the graph at one instant.
///
/// `id` is deterministic over `(created_at RFC3339, graph_hash)`, so
/// re-recording the same graph at the same instant converges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Deterministic snapshot ID (hex SHA-256, truncated to 32 chars).
    pub id: String,
    /// When the snapshot was taken.
    pub created_at: DateTime<Utc>,
    /// Schema version that wrote this snapshot. Must equal
    /// [`SCHEMA_VERSION`] on load.
    pub schema_version: u32,
    /// Live-graph sizes at snapshot time (cheap statistics).
    pub unit_count: usize,
    /// Live-graph sizes at snapshot time (cheap statistics).
    pub edge_count: usize,
    /// Deterministic digest of full graph state (see `graph_hash`).
    pub graph_hash: ContentHash,
    /// Per-unit digests, sorted by [`UnitId`] for determinism.
    pub units: Vec<UnitDigest>,
}

impl Snapshot {
    /// Capture the current state of `graph`.
    #[must_use]
    pub fn from_graph(graph: &ArchitectureGraph) -> Self {
        Self::from_graph_at(graph, Utc::now())
    }

    /// Capture with an explicit timestamp (deterministic tests, backfills).
    #[must_use]
    pub fn from_graph_at(graph: &ArchitectureGraph, created_at: DateTime<Utc>) -> Self {
        let graph_hash = graph.graph_hash();
        let mut units: Vec<UnitDigest> = graph
            .units()
            .map(|u| UnitDigest {
                id: u.id.clone(),
                content_hash: u.content_hash.clone(),
                kind: u.kind,
            })
            .collect();
        units.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));

        let id = {
            let mut hasher = Sha256::new();
            hasher.update(created_at.to_rfc3339().as_bytes());
            hasher.update([0x1F]);
            hasher.update(graph_hash.as_str().as_bytes());
            hex::encode(hasher.finalize())[..32].to_string()
        };

        Self {
            id,
            created_at,
            schema_version: SCHEMA_VERSION,
            unit_count: graph.unit_count(),
            edge_count: graph.edge_count(),
            graph_hash,
            units,
        }
    }

    /// Validate schema compatibility. Call after deserializing snapshots
    /// that may have been written by another LORE version.
    pub fn validate_schema(&self) -> Result<(), LoreError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(LoreError::UnsupportedSchemaVersion {
                expected: SCHEMA_VERSION,
                found: self.schema_version,
            });
        }
        Ok(())
    }

    /// IDs present in `next` but not in `self` (created units).
    #[must_use]
    pub fn added_since(&self, next: &Snapshot) -> Vec<UnitId> {
        next.units
            .iter()
            .filter(|u| !self.units.iter().any(|p| p.id == u.id))
            .map(|u| u.id.clone())
            .collect()
    }

    /// IDs present in `self` but not in `next` (deleted units).
    #[must_use]
    pub fn removed_since(&self, next: &Snapshot) -> Vec<UnitId> {
        self.units
            .iter()
            .filter(|u| !next.units.iter().any(|n| n.id == u.id))
            .map(|u| u.id.clone())
            .collect()
    }

    /// IDs present in both but with different content hashes (edited units).
    #[must_use]
    pub fn changed_since(&self, next: &Snapshot) -> Vec<UnitId> {
        next.units
            .iter()
            .filter(|n| {
                self.units
                    .iter()
                    .find(|p| p.id == n.id)
                    .is_some_and(|p| p.content_hash != n.content_hash)
            })
            .map(|n| n.id.clone())
            .collect()
    }

    /// `true` when both snapshots digest the same graph state.
    #[must_use]
    pub fn same_state(&self, other: &Snapshot) -> bool {
        self.graph_hash == other.graph_hash
    }
}

/// Append-only history of snapshots: LORE's persistent memory.
///
/// This is the in-memory working set. The `lore-memory` crate will add
/// file-backed persistence on top without changing this API: `record` /
/// `latest` / `get` stay the seam.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemoryStore {
    /// Schema version that wrote this store.
    pub schema_version: u32,
    snapshots: Vec<Snapshot>,
}

impl MemoryStore {
    /// Empty store stamped with the current [`SCHEMA_VERSION`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            snapshots: Vec::new(),
        }
    }

    /// Validate schema compatibility after deserialization.
    pub fn validate_schema(&self) -> Result<(), LoreError> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(LoreError::UnsupportedSchemaVersion {
                expected: SCHEMA_VERSION,
                found: self.schema_version,
            });
        }
        Ok(())
    }

    /// Record the current graph state as a new snapshot and return it.
    ///
    /// Consecutive snapshots with identical `graph_hash` are still stored
    /// (timestamps differ) — callers that want dedup can check
    /// [`Snapshot::same_state`] against [`Self::latest`] first.
    pub fn record(&mut self, graph: &ArchitectureGraph) -> &Snapshot {
        let snapshot = Snapshot::from_graph(graph);
        self.snapshots.push(snapshot);
        // SAFETY: just pushed, so last() is Some.
        self.snapshots.last().expect("just pushed snapshot")
    }

    /// Most recent snapshot, if any.
    #[must_use]
    pub fn latest(&self) -> Option<&Snapshot> {
        self.snapshots.last()
    }

    /// Look up a snapshot by ID.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Snapshot> {
        self.snapshots.iter().find(|s| s.id == id)
    }

    /// All snapshots, oldest first.
    #[must_use]
    pub fn snapshots(&self) -> &[Snapshot] {
        &self.snapshots
    }

    /// Number of stored snapshots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    /// `true` when no snapshots have been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantic_unit::SemanticUnit;

    fn graph_with_units() -> ArchitectureGraph {
        let mut g = ArchitectureGraph::new();
        g.add_unit(SemanticUnit::new(UnitKind::Function, "src/a.rs", "a", "body-a").unwrap());
        g.add_unit(SemanticUnit::new(UnitKind::Function, "src/a.rs", "b", "body-b").unwrap());
        g
    }

    #[test]
    fn snapshot_is_lightweight_and_diffable() {
        let g1 = graph_with_units();
        let s1 = Snapshot::from_graph(&g1);

        let mut g2 = g1.clone();
        let id_b = UnitId::from_stable_parts(UnitKind::Function, "src/a.rs", "b");
        g2.get_unit_mut(&id_b).unwrap().refresh_content("body-b-edited");
        let s2 = Snapshot::from_graph(&g2);

        assert!(!s1.same_state(&s2));
        assert_eq!(s1.changed_since(&s2).len(), 1);
        assert_eq!(s2.changed_since(&s1).len(), 1);
        assert!(s1.added_since(&s2).is_empty());
        assert!(s1.removed_since(&s2).is_empty());
    }

    #[test]
    fn memory_store_records_and_retrieves() {
        let mut store = MemoryStore::new();
        assert!(store.is_empty());
        let g = graph_with_units();
        let id = store.record(&g).id.clone();
        assert_eq!(store.len(), 1);
        assert_eq!(store.latest().unwrap().id, id);
        assert!(store.get(&id).is_some());
        store.validate_schema().unwrap();
    }

    #[test]
    fn rejects_future_schema() {
        let mut s = Snapshot::from_graph(&graph_with_units());
        s.schema_version = SCHEMA_VERSION + 1;
        assert!(s.validate_schema().is_err());
    }
}
