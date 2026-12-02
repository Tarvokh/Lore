//! [`ArchitectureGraph`]: the live, lightweight architectural nervous system.
//!
//! Design rules:
//! - Units live in a `HashMap`; relationships live **only** as [`Edge`]s.
//! - The graph holds the *current* state. History lives in
//!   [`crate::Snapshot`]s (see `memory.rs`), never in this struct.
//! - All queries are deterministic: ties broken by [`UnitId`] ordering.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::LoreError;
use crate::semantic_unit::SemanticUnit;
use crate::types::{ContentHash, EdgeId, EdgeKind, UnitId, UnitKind};
use sha2::{Digest, Sha256};

/// One directed relationship between two units.
///
/// The [`Edge::id`] is deterministic over `(from, kind, to)`, so
/// re-analysis never creates duplicates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    /// Deterministic ID over `(from, kind, to)`.
    pub id: EdgeId,
    /// Source unit.
    pub from: UnitId,
    /// Target unit.
    pub to: UnitId,
    /// What kind of relationship this is.
    pub kind: EdgeKind,
}

impl Edge {
    /// Build an edge, deriving its ID deterministically.
    pub fn new(from: UnitId, to: UnitId, kind: EdgeKind) -> Self {
        let id = EdgeId::from_parts(&from, kind, &to);
        Self { id, from, to, kind }
    }
}

/// Live view of the codebase: current units + current relationships.
///
/// Keep it lightweight — no history, no file contents, no embeddings.
/// Temporal queries are a future `lore-analysis` concern built *on top of*
/// [`crate::Snapshot`]s, not inside this struct.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArchitectureGraph {
    units: HashMap<UnitId, SemanticUnit>,
    edges: Vec<Edge>,
    /// Deduplication set for edges (`EdgeId` hex → index in `edges`).
    /// Skipped in JSON to keep snapshots small; rebuilt on deserialize.
    #[serde(skip, default = "HashMap::new")]
    edge_index: HashMap<String, usize>,
}

impl ArchitectureGraph {
    /// Empty graph.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    // -- mutations -------------------------------------------------------

    /// Insert a unit. Overwrites any unit with the same ID (re-analysis of
    /// the same logical unit must converge, not duplicate).
    pub fn add_unit(&mut self, unit: SemanticUnit) -> &mut Self {
        self.units.insert(unit.id.clone(), unit);
        self
    }

    /// Insert a unit, failing if the ID already exists.
    /// Prefer [`Self::add_unit`] for parser loops; use this for tests /
    /// imports where collisions signal a bug.
    pub fn try_add_unit(&mut self, unit: SemanticUnit) -> Result<&mut Self, LoreError> {
        let id = unit.id.clone();
        if self.units.contains_key(&id) {
            return Err(LoreError::DuplicateUnit(id.to_string()));
        }
        self.units.insert(id, unit);
        Ok(self)
    }

    /// Remove a unit and all incident edges. Returns the removed unit.
    pub fn remove_unit(&mut self, id: &UnitId) -> Option<SemanticUnit> {
        let removed = self.units.remove(id)?;
        self.edges.retain(|e| &e.from != id && &e.to != id);
        self.rebuild_edge_index();
        Some(removed)
    }

    /// Insert an edge. Both endpoints must exist. Idempotent: re-adding the
    /// same `(from, kind, to)` triple is a no-op returning `false`.
    pub fn add_edge(
        &mut self,
        from: UnitId,
        to: UnitId,
        kind: EdgeKind,
    ) -> Result<bool, LoreError> {
        if !self.units.contains_key(&from) {
            return Err(LoreError::UnknownUnit(from.to_string()));
        }
        if !self.units.contains_key(&to) {
            return Err(LoreError::UnknownUnit(to.to_string()));
        }
        let edge = Edge::new(from, to, kind);
        let key = edge.id.as_str().to_string();
        if self.edge_index.contains_key(&key) {
            return Ok(false);
        }
        self.edge_index.insert(key, self.edges.len());
        self.edges.push(edge);
        Ok(true)
    }

    /// Remove a specific edge triple. Returns `true` if one was removed.
    pub fn remove_edge(&mut self, from: &UnitId, to: &UnitId, kind: EdgeKind) -> bool {
        let probe = EdgeId::from_parts(from, kind, to);
        let key = probe.as_str();
        if self.edge_index.remove(key).is_none() {
            return false;
        }
        self.edges
            .retain(|e| !(e.from == *from && e.to == *to && e.kind == kind));
        self.rebuild_edge_index();
        true
    }

    // -- basic accessors --------------------------------------------------

    /// Look up a unit by ID.
    #[must_use]
    pub fn get_unit(&self, id: &UnitId) -> Option<&SemanticUnit> {
        self.units.get(id)
    }

    /// Mutable access to a unit (e.g. to attach reasons).
    pub fn get_unit_mut(&mut self, id: &UnitId) -> Option<&mut SemanticUnit> {
        self.units.get_mut(id)
    }

    /// Number of units.
    #[must_use]
    pub fn unit_count(&self) -> usize {
        self.units.len()
    }

    /// Number of edges.
    #[must_use]
    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// All units (unordered — sort by ID for deterministic output).
    pub fn units(&self) -> impl Iterator<Item = &SemanticUnit> {
        self.units.values()
    }

    /// All edges.
    #[must_use]
    pub fn edges(&self) -> &[Edge] {
        &self.edges
    }

    // -- queries ----------------------------------------------------------

    /// All units of a given kind, sorted by ID for determinism.
    #[must_use]
    pub fn units_by_kind(&self, kind: UnitKind) -> Vec<&SemanticUnit> {
        let mut out: Vec<&SemanticUnit> = self.units.values().filter(|u| u.kind == kind).collect();
        out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        out
    }

    /// All units declared in a given file path (normalized before compare).
    #[must_use]
    pub fn units_in_file(&self, file_path: &str) -> Vec<&SemanticUnit> {
        let normalized = crate::types::normalize_path(file_path);
        let mut out: Vec<&SemanticUnit> = self
            .units
            .values()
            .filter(|u| u.file_path == normalized)
            .collect();
        out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        out
    }

    /// Outgoing edges of a unit (optionally filtered by kind).
    #[must_use]
    pub fn outgoing(&self, id: &UnitId, kind: Option<EdgeKind>) -> Vec<&Edge> {
        let mut out: Vec<&Edge> = self
            .edges
            .iter()
            .filter(|e| &e.from == id && kind.is_none_or(|k| e.kind == k))
            .collect();
        out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        out
    }

    /// Incoming edges of a unit (optionally filtered by kind).
    #[must_use]
    pub fn incoming(&self, id: &UnitId, kind: Option<EdgeKind>) -> Vec<&Edge> {
        let mut out: Vec<&Edge> = self
            .edges
            .iter()
            .filter(|e| &e.to == id && kind.is_none_or(|k| e.kind == k))
            .collect();
        out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        out
    }

    /// Units that `id` points to (callees / dependencies).
    #[must_use]
    pub fn callees(&self, id: &UnitId) -> Vec<&SemanticUnit> {
        let mut out: Vec<&SemanticUnit> = self
            .outgoing(id, None)
            .into_iter()
            .filter_map(|e| self.units.get(&e.to))
            .collect();
        out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        out
    }

    /// Units that point to `id` (callers / dependents).
    #[must_use]
    pub fn callers(&self, id: &UnitId) -> Vec<&SemanticUnit> {
        let mut out: Vec<&SemanticUnit> = self
            .incoming(id, None)
            .into_iter()
            .filter_map(|e| self.units.get(&e.from))
            .collect();
        out.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
        out
    }

    // -- hotness ----------------------------------------------------------
    //
    // Structural heuristic only: how *connected* and *annotated* a unit is.
    // Deliberately simple (YAGNI). Temporal signals — churn, recency,
    // co-change coupling from lore-git — layer on top later without
    // changing this signature.

    /// Structural hotness of one unit: `in + 0.5·out + 0.1·reasons`.
    ///
    /// Returns `None` for unknown IDs. Values are comparable within one
    /// graph but not calibrated across graphs.
    ///
    /// Degree counts are computed from the current edge set in O(e).
    #[must_use]
    pub fn hotness(&self, id: &UnitId) -> Option<f32> {
        let unit = self.units.get(id)?;
        let mut in_deg: u32 = 0;
        let mut out_deg: u32 = 0;
        for e in &self.edges {
            if &e.to == id {
                in_deg += 1;
            }
            if &e.from == id {
                out_deg += 1;
            }
        }
        let incoming = in_deg as f32;
        let outgoing = out_deg as f32;
        Some(incoming + 0.5 * outgoing + 0.1 * unit.reasons.len() as f32)
    }

    /// Top-`n` hottest units, deterministically ordered
    /// (score desc, then [`UnitId`] asc to break ties).
    ///
    /// Degree counts are built once in O(e), then units are scored in O(u).
    /// Total: O(e + u log u).
    #[must_use]
    pub fn hotspots(&self, n: usize) -> Vec<&SemanticUnit> {
        // Build degree index in one pass over edges.
        let mut in_deg: HashMap<&UnitId, u32> = HashMap::new();
        let mut out_deg: HashMap<&UnitId, u32> = HashMap::new();
        for e in &self.edges {
            *out_deg.entry(&e.from).or_insert(0) += 1;
            *in_deg.entry(&e.to).or_insert(0) += 1;
        }
        let mut scored: Vec<(f32, &SemanticUnit)> = self
            .units
            .values()
            .map(|u| {
                let incoming = in_deg.get(&u.id).copied().unwrap_or(0) as f32;
                let outgoing = out_deg.get(&u.id).copied().unwrap_or(0) as f32;
                let score = incoming + 0.5 * outgoing + 0.1 * u.reasons.len() as f32;
                (score, u)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.total_cmp(&a.0)
                .then_with(|| a.1.id.as_str().cmp(b.1.id.as_str()))
        });
        scored.into_iter().take(n).map(|(_, u)| u).collect()
    }

    // -- hashing ----------------------------------------------------------

    /// Deterministic digest of the whole graph state.
    ///
    /// Hashes sorted `(unit_id, content_hash)` pairs then sorted
    /// `(from, kind, to)` triples. Used by [`crate::Snapshot`] so history
    /// can detect "nothing changed" without storing full graphs.
    #[must_use]
    pub fn graph_hash(&self) -> ContentHash {
        let mut hasher = Sha256::new();

        let mut unit_keys: Vec<(&UnitId, &SemanticUnit)> = self.units.iter().collect();
        unit_keys.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
        for (id, unit) in unit_keys {
            hasher.update(id.as_str().as_bytes());
            hasher.update([0x1F]); // unit separator
            hasher.update(unit.content_hash.as_str().as_bytes());
            hasher.update([0x1E]); // record separator
        }

        let mut edge_keys: Vec<String> = self
            .edges
            .iter()
            .map(|e| format!("{}::{}::{}", e.from, e.kind, e.to))
            .collect();
        edge_keys.sort();
        for key in edge_keys {
            hasher.update(key.as_bytes());
            hasher.update([0x1E]);
        }

        ContentHash::from_bytes(&hasher.finalize())
    }

    fn rebuild_edge_index(&mut self) {
        self.edge_index.clear();
        for (idx, edge) in self.edges.iter().enumerate() {
            self.edge_index.insert(edge.id.as_str().to_string(), idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::UnitKind;

    fn unit(kind: UnitKind, path: &str, name: &str) -> SemanticUnit {
        SemanticUnit::new(kind, path, name, "content").unwrap()
    }

    #[test]
    fn edges_require_known_endpoints() {
        let mut g = ArchitectureGraph::new();
        let a = unit(UnitKind::Function, "src/a.rs", "a");
        let missing_id =
            crate::types::UnitId::from_stable_parts(UnitKind::Function, "src/a.rs", "ghost");
        g.add_unit(a.clone());
        assert!(g
            .add_edge(a.id.clone(), missing_id, EdgeKind::Calls)
            .is_err());
    }

    #[test]
    fn edge_insert_is_idempotent() {
        let mut g = ArchitectureGraph::new();
        let a = unit(UnitKind::Function, "src/a.rs", "a");
        let b = unit(UnitKind::Function, "src/a.rs", "b");
        g.add_unit(a.clone());
        g.add_unit(b.clone());
        assert!(g
            .add_edge(a.id.clone(), b.id.clone(), EdgeKind::Calls)
            .unwrap());
        assert!(!g
            .add_edge(a.id.clone(), b.id.clone(), EdgeKind::Calls)
            .unwrap());
        assert_eq!(g.edge_count(), 1);
    }

    #[test]
    fn callers_callees_and_hotspots() {
        let mut g = ArchitectureGraph::new();
        let hub = unit(UnitKind::Function, "src/a.rs", "hub");
        let c1 = unit(UnitKind::Function, "src/a.rs", "c1");
        let c2 = unit(UnitKind::Function, "src/a.rs", "c2");
        for u in [&hub, &c1, &c2] {
            g.add_unit(u.clone());
        }
        g.add_edge(c1.id.clone(), hub.id.clone(), EdgeKind::Calls)
            .unwrap();
        g.add_edge(c2.id.clone(), hub.id.clone(), EdgeKind::Calls)
            .unwrap();
        assert_eq!(g.callers(&hub.id).len(), 2);
        assert_eq!(g.callees(&c1.id).len(), 1);
        assert_eq!(g.hotspots(1)[0].id, hub.id);
    }

    #[test]
    fn graph_survives_serde_round_trip() {
        let mut g = ArchitectureGraph::new();
        let a = unit(UnitKind::Struct, "src/a.rs", "Foo");
        g.add_unit(a);
        let json = serde_json::to_string(&g).unwrap();
        let back: ArchitectureGraph = serde_json::from_str(&json).unwrap();
        assert_eq!(back.unit_count(), 1);
    }
}
