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
use crate::reason::Reason;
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
    /// Display name. Optional so older, lighter digests still deserialize.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Repository-relative path. Optional for the same reason as `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

impl UnitDigest {
    /// Build a digest from the fields a scan JSON already carries.
    #[must_use]
    pub fn new(
        id: UnitId,
        content_hash: ContentHash,
        kind: UnitKind,
        name: Option<String>,
        file_path: Option<String>,
    ) -> Self {
        Self {
            id,
            content_hash,
            kind,
            name,
            file_path,
        }
    }
}

/// A persisted reason bound to a [`UnitId`].
///
/// Reasons live in a *separate* append-only log inside [`MemoryStore`], never
/// inside a [`Snapshot`]: snapshots stay lightweight and content-addressed,
/// while reasons accumulate independently as `lore why --record` is used.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredReason {
    /// Unit this explanation belongs to.
    pub unit_id: UnitId,
    /// Content-derived dedupe key (hash of the reason fields).
    pub key: ContentHash,
    /// The explanation itself.
    pub reason: Reason,
}

impl StoredReason {
    /// Build a stored reason, deriving its dedupe key from the reason's
    /// stable fields. No wall-clock, no randomness: re-recording the same
    /// explanation always yields the same key.
    #[must_use]
    pub fn new(unit_id: UnitId, reason: Reason) -> Self {
        let canonical = format!(
            "{}::{}::{:?}::{}::{}::{}",
            unit_id.as_str(),
            reason.text,
            reason.source,
            reason.confidence,
            reason.model_version.as_deref().unwrap_or(""),
            reason.author.as_ref().map(|a| a.as_str()).unwrap_or(""),
        );
        Self {
            unit_id,
            key: ContentHash::from_content(&canonical),
            reason,
        }
    }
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
    /// Package names at snapshot time. Optional so older snapshots still load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packages: Vec<String>,
    /// Sorted `(from, to)` package dependency pairs. Optional for the same
    /// reason as `packages`; this is what `lore drift` compares over time.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub package_edges: Vec<(String, String)>,
}

impl Snapshot {
    /// Capture the current state of `graph`.
    ///
    /// The stamp is derived from `graph_hash`, never from the wall clock. Two
    /// captures of the same graph therefore get the same `created_at` and the
    /// same [`Snapshot::id`]. Use [`Self::from_graph_at`] when an explicit time
    /// is required (tests, backfills).
    #[must_use]
    pub fn from_graph(graph: &ArchitectureGraph) -> Self {
        let graph_hash = graph.graph_hash();
        let created_at = logical_timestamp(&graph_hash).unwrap_or_else(|| {
            DateTime::<Utc>::from_timestamp(0, 0).expect("the Unix epoch is always valid")
        });
        Self::from_graph_at(graph, created_at)
    }

    /// Capture with an explicit timestamp (deterministic tests, backfills).
    #[must_use]
    pub fn from_graph_at(graph: &ArchitectureGraph, created_at: DateTime<Utc>) -> Self {
        let graph_hash = graph.graph_hash();
        let units: Vec<UnitDigest> = graph
            .units()
            .map(|u| {
                UnitDigest::new(
                    u.id.clone(),
                    u.content_hash.clone(),
                    u.kind,
                    Some(u.name.clone()),
                    Some(u.file_path.clone()),
                )
            })
            .collect();
        Self::from_digests_at(units, graph_hash, created_at, graph.edge_count())
    }

    /// Capture from digests produced by a scan without rebuilding the graph.
    ///
    /// `graph_hash` and `edge_count` come from the live graph at scan time;
    /// the unit list is already sorted by callers that read scan JSON. This
    /// is the seam the file-backed CLI store uses.
    #[must_use]
    pub fn from_digests_at(
        mut units: Vec<UnitDigest>,
        graph_hash: ContentHash,
        created_at: DateTime<Utc>,
        edge_count: usize,
    ) -> Self {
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
            unit_count: units.len(),
            edge_count,
            graph_hash,
            units,
            packages: Vec::new(),
            package_edges: Vec::new(),
        }
    }

    /// Attach a project's package summary, sorted and deduplicated so the
    /// stored form is deterministic. Used by `lore scan --memory`.
    #[must_use]
    pub fn with_packages(
        mut self,
        packages: Vec<String>,
        package_edges: Vec<(String, String)>,
    ) -> Self {
        self.packages = packages;
        self.packages.sort();
        self.packages.dedup();
        self.package_edges = package_edges;
        self.package_edges.sort();
        self.package_edges.dedup();
        self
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
    /// Two-pointer sorted merge: `O(|self| + |next|)` time, `O(1)` extra RAM.
    #[must_use]
    pub fn added_since(&self, next: &Snapshot) -> Vec<UnitId> {
        let mut out = Vec::new();
        let (mut i, mut j) = (0, 0);
        while j < next.units.len() {
            if i >= self.units.len() {
                out.push(next.units[j].id.clone());
                j += 1;
            } else {
                match self.units[i].id.as_str().cmp(next.units[j].id.as_str()) {
                    std::cmp::Ordering::Less => i += 1,
                    std::cmp::Ordering::Equal => {
                        i += 1;
                        j += 1;
                    }
                    std::cmp::Ordering::Greater => {
                        out.push(next.units[j].id.clone());
                        j += 1;
                    }
                }
            }
        }
        out
    }

    /// IDs present in `self` but not in `next` (deleted units).
    /// Two-pointer sorted merge: `O(|self| + |next|)` time, `O(1)` extra RAM.
    #[must_use]
    pub fn removed_since(&self, next: &Snapshot) -> Vec<UnitId> {
        let mut out = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < self.units.len() {
            if j >= next.units.len() {
                out.push(self.units[i].id.clone());
                i += 1;
            } else {
                match self.units[i].id.as_str().cmp(next.units[j].id.as_str()) {
                    std::cmp::Ordering::Less => {
                        out.push(self.units[i].id.clone());
                        i += 1;
                    }
                    std::cmp::Ordering::Equal => {
                        i += 1;
                        j += 1;
                    }
                    std::cmp::Ordering::Greater => j += 1,
                }
            }
        }
        out
    }

    /// IDs present in both but with different content hashes (edited units).
    /// Two-pointer sorted merge: `O(|self| + |next|)` time, `O(1)` extra RAM.
    #[must_use]
    pub fn changed_since(&self, next: &Snapshot) -> Vec<UnitId> {
        let mut out = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < self.units.len() && j < next.units.len() {
            match self.units[i].id.as_str().cmp(next.units[j].id.as_str()) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => {
                    if self.units[i].content_hash != next.units[j].content_hash {
                        out.push(next.units[j].id.clone());
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        out
    }

    /// `true` when both snapshots digest the same graph state.
    #[must_use]
    pub fn same_state(&self, other: &Snapshot) -> bool {
        self.graph_hash == other.graph_hash
    }
}

/// Content-derived logical timestamp for deterministic snapshots.
///
/// LORE deliberately does not put wall-clock time into stored memory: two
/// scans of the same tree must converge to the same snapshot. The leading
/// 32 bits of the content-derived hash are seconds since the epoch, and the
/// following 28 bits are sub-second precision. Both come from the hash, so
/// this is a *logical* stamp for ordering and identity, not a claim about
/// when the scan physically ran.
///
/// Using only seconds made two distinct states with the same 32-bit hash
/// prefix collapse onto the same `created_at` and therefore the same snapshot
/// ID. Seven more hex digits shrink that collision window from 2^32 to about
/// 2^60 while keeping the stamp fully deterministic.
#[must_use]
pub fn logical_timestamp(graph_hash: &ContentHash) -> Option<DateTime<Utc>> {
    let hex = graph_hash.as_str();
    if hex.len() < 8 {
        return None;
    }
    let seconds = u32::from_str_radix(&hex[..8], 16).ok()? as i64;
    // 7 hex digits = 28 bits, max 268_435_455, always a valid nanosecond
    // value. Shorter legacy hashes simply carry no sub-second component.
    let nanos = if hex.len() >= 15 {
        u32::from_str_radix(&hex[8..15], 16).unwrap_or(0)
    } else {
        0
    };
    DateTime::<Utc>::from_timestamp(seconds, nanos)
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
    /// Append-only log of persisted reasons. Optional so stores written
    /// before reason persistence still deserialize.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reasons: Vec<StoredReason>,
}

impl MemoryStore {
    /// Empty store stamped with the current [`SCHEMA_VERSION`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            snapshots: Vec::new(),
            reasons: Vec::new(),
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

    /// Record the current graph state and return its snapshot.
    ///
    /// The stamp is content-derived (see [`Snapshot::from_graph`]), so the same
    /// graph always yields the same `created_at` and `id`. Re-recording it
    /// returns the existing snapshot instead of creating a duplicate ID in the
    /// log. [`Self::record_at`] accepts an explicit stamp for backfills.
    pub fn record(&mut self, graph: &ArchitectureGraph) -> &Snapshot {
        self.push_unique(Snapshot::from_graph(graph))
    }

    /// Record a graph at an explicit (possibly content-derived) timestamp.
    /// An existing snapshot with the same ID is returned unchanged.
    pub fn record_at(&mut self, graph: &ArchitectureGraph, created_at: DateTime<Utc>) -> &Snapshot {
        self.push_unique(Snapshot::from_graph_at(graph, created_at))
    }

    /// Record a snapshot built from scan digests without a live graph.
    /// An existing snapshot with the same ID is returned unchanged.
    pub fn record_digests_at(
        &mut self,
        units: Vec<UnitDigest>,
        graph_hash: ContentHash,
        created_at: DateTime<Utc>,
        edge_count: usize,
    ) -> &Snapshot {
        self.push_unique(Snapshot::from_digests_at(
            units, graph_hash, created_at, edge_count,
        ))
    }

    /// Append a fully built snapshot (e.g. one carrying a package summary).
    ///
    /// This low-level seam stays append-only: callers that add out-of-band
    /// state (the CLI adds packages) own their own dedupe policy.
    pub fn push_snapshot(&mut self, snapshot: Snapshot) -> &Snapshot {
        let index = self.snapshots.len();
        self.snapshots.push(snapshot);
        &self.snapshots[index]
    }

    /// Append only when the content-derived ID is new.
    fn push_unique(&mut self, snapshot: Snapshot) -> &Snapshot {
        if let Some(index) = self.snapshots.iter().position(|s| s.id == snapshot.id) {
            return &self.snapshots[index];
        }
        self.push_snapshot(snapshot)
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

    /// Persist a reason for a unit. Returns `true` when it was newly
    /// recorded, `false` when the same `(unit_id, content key)` already
    /// exists. Append-only: reasons are never removed or rewritten.
    pub fn record_reason(&mut self, unit_id: UnitId, reason: Reason) -> bool {
        let stored = StoredReason::new(unit_id, reason);
        if self
            .reasons
            .iter()
            .any(|r| r.unit_id == stored.unit_id && r.key == stored.key)
        {
            return false;
        }
        self.reasons.push(stored);
        true
    }

    /// Persisted reasons for a unit, oldest first.
    #[must_use]
    pub fn reasons_for(&self, unit_id: &UnitId) -> Vec<&Reason> {
        self.reasons
            .iter()
            .filter(|r| &r.unit_id == unit_id)
            .map(|r| &r.reason)
            .collect()
    }

    /// Number of persisted reasons (across all units).
    #[must_use]
    pub fn reason_count(&self) -> usize {
        self.reasons.len()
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
        g2.get_unit_mut(&id_b)
            .unwrap()
            .refresh_content("body-b-edited");
        let s2 = Snapshot::from_graph(&g2);

        assert!(!s1.same_state(&s2));
        assert_eq!(s1.changed_since(&s2).len(), 1);
        assert_eq!(s2.changed_since(&s1).len(), 1);
        assert!(s1.added_since(&s2).is_empty());
        assert!(s1.removed_since(&s2).is_empty());
    }

    #[test]
    fn from_graph_never_uses_the_wall_clock() {
        let graph = graph_with_units();
        let first = Snapshot::from_graph(&graph);
        let second = Snapshot::from_graph(&graph);
        assert_eq!(first.created_at, second.created_at);
        assert_eq!(first.id, second.id);
        assert_eq!(
            first.created_at,
            logical_timestamp(&graph.graph_hash()).unwrap()
        );
    }

    #[test]
    fn record_is_idempotent_for_the_same_graph() {
        let mut store = MemoryStore::new();
        let graph = graph_with_units();
        let first = store.record(&graph).id.clone();

        assert_eq!(store.record(&graph).id, first);
        assert_eq!(
            store.len(),
            1,
            "the same graph must not duplicate a snapshot ID"
        );

        let at = logical_timestamp(&graph.graph_hash()).unwrap();
        assert_eq!(store.record_at(&graph, at).id, first);
        assert_eq!(store.len(), 1);

        let mut changed = graph.clone();
        let id = UnitId::from_stable_parts(UnitKind::Function, "src/a.rs", "a");
        changed
            .get_unit_mut(&id)
            .unwrap()
            .refresh_content("body-a-edited");
        assert_ne!(store.record(&changed).id, first);
        assert_eq!(store.len(), 2);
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

    #[test]
    fn digests_from_scan_converge_with_graph_snapshots() {
        let graph = graph_with_units();
        let at = DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap();
        let from_graph = Snapshot::from_graph_at(&graph, at);

        let digests: Vec<UnitDigest> = graph
            .units()
            .map(|u| {
                UnitDigest::new(
                    u.id.clone(),
                    u.content_hash.clone(),
                    u.kind,
                    Some(u.name.clone()),
                    Some(u.file_path.clone()),
                )
            })
            .collect();
        let from_scan =
            Snapshot::from_digests_at(digests, graph.graph_hash(), at, graph.edge_count());

        assert_eq!(
            from_graph, from_scan,
            "both construction paths must converge"
        );
    }

    #[test]
    fn logical_timestamp_is_content_derived() {
        let graph = graph_with_units();
        let hash = graph.graph_hash();
        assert_eq!(logical_timestamp(&hash), logical_timestamp(&hash));
        assert!(logical_timestamp(&hash).is_some());

        let mut other = graph.clone();
        let id = UnitId::from_stable_parts(UnitKind::Function, "src/a.rs", "a");
        other.get_unit_mut(&id).unwrap().refresh_content("changed");
        assert_ne!(
            logical_timestamp(&hash),
            logical_timestamp(&other.graph_hash())
        );
    }

    #[test]
    fn logical_timestamp_separates_states_with_the_same_32_bit_prefix() {
        // Two distinct hashes sharing the old 32-bit prefix used to produce
        // the same `created_at` and hence the same snapshot ID.
        let hash = |nanos: &str| -> ContentHash {
            let hex =
                format!("aaaaaaaa{nanos}0000000000000000000000000000000000000000000000000000");
            serde_json::from_value(serde_json::json!(hex)).expect("64-char hex hash")
        };
        let a = hash("0000001");
        let b = hash("0000002");
        assert_eq!(&a.as_str()[..8], &b.as_str()[..8]);

        let stamp_a = logical_timestamp(&a).expect("timestamp from hash a");
        let stamp_b = logical_timestamp(&b).expect("timestamp from hash b");
        assert_ne!(stamp_a, stamp_b, "sub-second hash bits must separate them");

        let graph_hash = graph_with_units().graph_hash();
        let id_a = Snapshot::from_digests_at(Vec::new(), graph_hash.clone(), stamp_a, 0).id;
        let id_b = Snapshot::from_digests_at(Vec::new(), graph_hash, stamp_b, 0).id;
        assert_ne!(id_a, id_b, "snapshot IDs must not collide on a hash prefix");
    }

    #[test]
    fn old_unit_digests_without_location_still_deserialize() {
        let json = r#"{"id":"abc","content_hash":"def","kind":"function"}"#;
        let digest: UnitDigest = serde_json::from_str(json).unwrap();
        assert!(digest.name.is_none());
        assert!(digest.file_path.is_none());
        let round_trip = serde_json::to_string(&digest).unwrap();
        assert!(!round_trip.contains("name"));
        assert!(!round_trip.contains("file_path"));
    }

    #[test]
    fn reason_dedupe_is_content_derived() {
        let id = UnitId::from_stable_parts(UnitKind::Function, "src/a.rs", "get");
        let reason = Reason::from_commit("cache for speed", None).unwrap();
        let a = StoredReason::new(id.clone(), reason.clone());
        let b = StoredReason::new(id.clone(), reason);
        assert_eq!(a.key, b.key, "same reason must yield the same key");

        let different =
            StoredReason::new(id, Reason::from_commit("a different reason", None).unwrap());
        assert_ne!(a.key, different.key);
    }

    #[test]
    fn store_records_reasons_with_dedupe_and_retrieves_by_unit() {
        let id_a = UnitId::from_stable_parts(UnitKind::Function, "src/a.rs", "a");
        let id_b = UnitId::from_stable_parts(UnitKind::Function, "src/b.rs", "b");
        let mut store = MemoryStore::new();

        assert!(store.record_reason(id_a.clone(), Reason::from_commit("why a", None).unwrap()));
        assert!(!store.record_reason(id_a.clone(), Reason::from_commit("why a", None).unwrap()));
        assert!(store.record_reason(id_a.clone(), Reason::manual("also a", None).unwrap()));
        assert!(store.record_reason(id_b.clone(), Reason::from_comment("why b").unwrap()));

        assert_eq!(store.reason_count(), 3);
        assert_eq!(store.reasons_for(&id_a).len(), 2);
        assert_eq!(store.reasons_for(&id_b).len(), 1);
        assert_eq!(store.reasons_for(&id_a)[0].text, "why a");
    }

    #[test]
    fn old_store_without_reasons_still_deserializes() {
        let json = r#"{"schema_version":1,"snapshots":[]}"#;
        let store: MemoryStore = serde_json::from_str(json).unwrap();
        assert_eq!(store.reason_count(), 0);
        assert_eq!(store.len(), 0);
        let round_trip = serde_json::to_string(&store).unwrap();
        assert!(!round_trip.contains("reasons"));
    }

    #[test]
    fn store_can_record_digests_at_an_explicit_time() {
        let graph = graph_with_units();
        let at = logical_timestamp(&graph.graph_hash()).unwrap();
        let digests: Vec<UnitDigest> = graph
            .units()
            .map(|u| {
                UnitDigest::new(
                    u.id.clone(),
                    u.content_hash.clone(),
                    u.kind,
                    Some(u.name.clone()),
                    Some(u.file_path.clone()),
                )
            })
            .collect();
        let mut store = MemoryStore::new();
        let id = store
            .record_digests_at(digests, graph.graph_hash(), at, graph.edge_count())
            .id
            .clone();
        assert_eq!(store.len(), 1);
        assert_eq!(store.latest().unwrap().id, id);
        assert_eq!(store.latest().unwrap().units[0].name.as_deref(), Some("a"));
    }
}
