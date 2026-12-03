//! File-backed LORE memory for the CLI.
//!
//! `lore-ir::MemoryStore` is the in-memory append-only log. This module is
//! the thin persistence seam: one `memory.json` per memory directory, written
//! atomically via a temp file + rename. All timestamps are content-derived
//! (`logical_timestamp`), so recording the same tree twice converges instead
//! of producing a new wall-clock-stamped entry.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use lore_ir::{logical_timestamp, ContentHash, MemoryStore, Reason, Snapshot, UnitId};

use crate::error::CliError;
use crate::json_units::JsonUnit;

pub(crate) const STORE_FILE: &str = "memory.json";
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn store_path(dir: &Path) -> PathBuf {
    dir.join(STORE_FILE)
}

fn json_error(path: &Path, err: impl std::fmt::Display) -> CliError {
    CliError::Json(path.to_string_lossy().to_string(), err.to_string())
}

/// Content-derived identity of the *whole* stored state.
///
/// `graph_hash` covers units and graph edges only. Package names and package
/// edges are attached after hashing, so a Cargo.toml-only change would keep
/// the same `graph_hash` and be silently deduped away — invisible to
/// `lore drift`. Folding them into the logical timestamp also keeps snapshot
/// IDs distinct when only the package graph changed.
pub(crate) fn state_hash(
    graph_hash_hex: &str,
    packages: &[String],
    package_edges: &[(String, String)],
) -> ContentHash {
    // Canonicalize here as `Snapshot::with_packages` does, so callers passing
    // a different order cannot create a duplicate snapshot by accident.
    let mut names: Vec<&str> = packages.iter().map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    let mut edges: Vec<(&str, &str)> = package_edges
        .iter()
        .map(|(from, to)| (from.as_str(), to.as_str()))
        .collect();
    edges.sort_unstable();
    edges.dedup();

    let mut canonical = String::from(graph_hash_hex);
    for name in names {
        canonical.push('\x1f');
        canonical.push_str(name);
    }
    for (from, to) in edges {
        canonical.push('\x1e');
        canonical.push_str(from);
        canonical.push('\x1f');
        canonical.push_str(to);
    }
    ContentHash::from_content(&canonical)
}

/// Load a store, or return an empty one when nothing has been recorded yet.
pub(crate) fn load_store(dir: &Path) -> Result<MemoryStore, CliError> {
    let path = store_path(dir);
    if !path.exists() {
        return Ok(MemoryStore::new());
    }
    let text = fs::read_to_string(&path)?;
    let store: MemoryStore = serde_json::from_str(&text).map_err(|e| json_error(&path, e))?;
    store.validate_schema().map_err(|e| json_error(&path, e))?;
    Ok(store)
}

fn write_store(dir: &Path, store: &MemoryStore) -> Result<(), CliError> {
    fs::create_dir_all(dir)?;
    let text = serde_json::to_string(store).map_err(|e| json_error(&store_path(dir), e))?;
    let temp = dir.join(format!(
        ".memory.{}.{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&temp, text)?;

    let target = store_path(dir);
    // Crash-safe replacement: try atomic rename first (works on POSIX even when target exists).
    // On Windows where rename fails over an existing file, back up target before swapping so
    // an I/O failure never leaves the repository without memory.json.
    if let Err(first_err) = fs::rename(&temp, &target) {
        if target.exists() {
            let backup = dir.join(format!(
                ".memory.{}.{}.bak",
                std::process::id(),
                TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            if fs::rename(&target, &backup).is_ok() {
                match fs::rename(&temp, &target) {
                    Ok(()) => {
                        let _ = fs::remove_file(&backup);
                        return Ok(());
                    }
                    Err(err) => {
                        let _ = fs::rename(&backup, &target);
                        let _ = fs::remove_file(&temp);
                        return Err(CliError::Io(err));
                    }
                }
            }
        }
        let _ = fs::remove_file(&temp);
        return Err(CliError::Io(first_err));
    }
    Ok(())
}

/// Build IR digests directly from the unit list a scan already produced,
/// avoiding per-unit intermediate `serde_json::Value` object allocations.
pub(crate) fn digests_from_scan(units: &[JsonUnit]) -> Result<Vec<lore_ir::UnitDigest>, CliError> {
    let mut out = Vec::with_capacity(units.len());
    for unit in units {
        let id = UnitId::from_hex(&unit.id).map_err(|e| json_error(Path::new(&unit.id), e))?;
        let content_hash: ContentHash =
            serde_json::from_value(serde_json::Value::String(unit.content_hash.clone()))
                .map_err(|e| json_error(Path::new(&unit.id), e))?;
        let kind: lore_ir::UnitKind =
            serde_json::from_value(serde_json::Value::String(unit.kind.clone()))
                .map_err(|e| json_error(Path::new(&unit.id), e))?;
        out.push(lore_ir::UnitDigest::new(
            id,
            content_hash,
            kind,
            Some(unit.name.clone()),
            Some(unit.file_path.clone()),
        ));
    }
    Ok(out)
}

/// Append one scan to the store. Returns `false` when *any* snapshot in the
/// history already has the same full state — graph hash, packages, and package
/// edges. Scanning the whole log makes `A → B → A` a no-op instead of silently
/// adding a third, duplicate entry.
pub(crate) fn append_from_scan(
    dir: &Path,
    units: &[JsonUnit],
    graph_hash_hex: &str,
    edge_count: usize,
    packages: &[String],
    package_edges: &[(String, String)],
) -> Result<bool, CliError> {
    let hash_path = Path::new("<scan graph_hash>");
    let graph_hash: ContentHash = serde_json::from_value(serde_json::json!(graph_hash_hex))
        .map_err(|e| json_error(hash_path, e))?;
    let stamp_hash = state_hash(graph_hash_hex, packages, package_edges);
    let created_at = logical_timestamp(&stamp_hash)
        .ok_or_else(|| json_error(hash_path, "state hash cannot yield a logical timestamp"))?;

    let mut store = load_store(dir)?;
    if store.snapshots().iter().any(|s| {
        s.graph_hash == graph_hash
            && state_hash(s.graph_hash.as_str(), &s.packages, &s.package_edges) == stamp_hash
    }) {
        return Ok(false);
    }

    let digests = digests_from_scan(units)?;
    let snapshot = Snapshot::from_digests_at(digests, graph_hash, created_at, edge_count)
        .with_packages(packages.to_vec(), package_edges.to_vec());
    store.push_snapshot(snapshot);
    write_store(dir, &store)?;
    Ok(true)
}

/// Present stored snapshots in the same shape `history` already consumes.
pub(crate) fn history_view(dir: &Path) -> Result<Vec<(String, Vec<JsonUnit>)>, CliError> {
    let store = load_store(dir)?;
    Ok(store
        .snapshots()
        .iter()
        .enumerate()
        .map(|(index, snapshot)| {
            let short: String = snapshot.id.chars().take(12).collect();
            let label = format!("#{} {}", index + 1, short);
            let units = snapshot
                .units
                .iter()
                .map(|digest| JsonUnit {
                    id: digest.id.as_str().to_string(),
                    kind: digest.kind.to_string(),
                    name: digest
                        .name
                        .clone()
                        .unwrap_or_else(|| "<unknown>".to_string()),
                    file_path: digest
                        .file_path
                        .clone()
                        .unwrap_or_else(|| "<unknown>".to_string()),
                    content_hash: digest.content_hash.as_str().to_string(),

                    frontend: None,

                    root_path: None,
                })
                .collect();
            (label, units)
        })
        .collect())
}

/// One architectural change between two consecutive memory snapshots.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct DriftEvent {
    /// 1-based snapshot index.
    pub snapshot: usize,
    /// Short snapshot id.
    pub id: String,
    /// Stable event kind (`baseline`, `package_added`, …).
    pub event: String,
    /// Human-readable detail.
    pub detail: String,
}

/// Compare consecutive snapshots and report architectural drift over time.
/// Consecutive entries with the same full stored state are skipped: units and
/// graph edges alone are not enough, because package-only changes are real
/// architectural drift too.
pub(crate) fn drift_view(dir: &Path) -> Result<Vec<DriftEvent>, CliError> {
    let store = load_store(dir)?;
    let snapshots = store.snapshots();
    if snapshots.is_empty() {
        return Ok(Vec::new());
    }

    let mut events: Vec<DriftEvent> = Vec::new();
    let mut previous: Option<&Snapshot> = None;

    for (index, snapshot) in snapshots.iter().enumerate() {
        let position = index + 1;
        let short: String = snapshot.id.chars().take(12).collect();
        let mut push = |event: &str, detail: String| {
            events.push(DriftEvent {
                snapshot: position,
                id: short.clone(),
                event: event.to_string(),
                detail,
            });
        };

        match previous {
            None => push(
                "baseline",
                format!(
                    "packages={} package_edges={} units={} edges={}",
                    snapshot.packages.len(),
                    snapshot.package_edges.len(),
                    snapshot.unit_count,
                    snapshot.edge_count
                ),
            ),
            Some(prev)
                if prev.graph_hash == snapshot.graph_hash
                    && prev.packages == snapshot.packages
                    && prev.package_edges == snapshot.package_edges => {}
            Some(prev) => {
                for name in &snapshot.packages {
                    if !prev.packages.contains(name) {
                        push("package_added", name.clone());
                    }
                }
                for name in &prev.packages {
                    if !snapshot.packages.contains(name) {
                        push("package_removed", name.clone());
                    }
                }
                for edge in &snapshot.package_edges {
                    if !prev.package_edges.contains(edge) {
                        push("edge_added", format!("{} -> {}", edge.0, edge.1));
                    }
                }
                for edge in &prev.package_edges {
                    if !snapshot.package_edges.contains(edge) {
                        push("edge_removed", format!("{} -> {}", edge.0, edge.1));
                    }
                }
                if prev.unit_count != snapshot.unit_count {
                    push(
                        "units_changed",
                        format!("{} -> {}", prev.unit_count, snapshot.unit_count),
                    );
                }
                if prev.edge_count != snapshot.edge_count {
                    push(
                        "edges_changed",
                        format!("{} -> {}", prev.edge_count, snapshot.edge_count),
                    );
                }
                if prev.graph_hash != snapshot.graph_hash {
                    let added = prev.added_since(snapshot).len();
                    let removed = prev.removed_since(snapshot).len();
                    let changed = prev.changed_since(snapshot).len();
                    if added > 0 || removed > 0 || changed > 0 {
                        push(
                            "unit_drift",
                            format!("+{added} added, -{removed} removed, ~{changed} changed"),
                        );
                    }
                    let hash: String = snapshot.graph_hash.as_str().chars().take(12).collect();
                    push("graph_changed", hash);
                }
            }
        }
        previous = Some(snapshot);
    }

    Ok(events)
}

/// Persist reasons for a unit in the append-only log. Returns the number of
/// reasons that were newly recorded (duplicates are skipped by content key).
pub(crate) fn record_reasons(
    dir: &Path,
    unit_id: &str,
    reasons: &[Reason],
) -> Result<usize, CliError> {
    if reasons.is_empty() {
        return Ok(0);
    }
    let id = UnitId::from_hex(unit_id).map_err(|e| json_error(Path::new(unit_id), e))?;
    let mut store = load_store(dir)?;
    let mut added = 0;
    for reason in reasons {
        if store.record_reason(id.clone(), reason.clone()) {
            added += 1;
        }
    }
    if added > 0 {
        write_store(dir, &store)?;
    }
    Ok(added)
}

/// Read persisted reasons for a unit (oldest first).
pub(crate) fn stored_reasons(dir: &Path, unit_id: &str) -> Result<Vec<Reason>, CliError> {
    let id = UnitId::from_hex(unit_id).map_err(|e| json_error(Path::new(unit_id), e))?;
    let store = load_store(dir)?;
    Ok(store.reasons_for(&id).into_iter().cloned().collect())
}

/// Most recent stored path and canonical UnitId for a selector in memory,
/// supporting full 64-char UnitIds, unique hex prefixes (>= 6 chars),
/// `file::name`, and unique bare unit names.
pub(crate) fn resolve_unit_in_memory(
    dir: &Path,
    selector: &str,
) -> Result<Option<(String, String)>, CliError> {
    let store = load_store(dir)?;
    let sel = selector.trim();
    if sel.is_empty() {
        return Ok(None);
    }
    if let Some(found) = store.snapshots().iter().rev().find_map(|snapshot| {
        snapshot
            .units
            .iter()
            .find(|digest| digest.id.as_str() == sel)
            .and_then(|digest| {
                digest
                    .file_path
                    .clone()
                    .map(|fp| (digest.id.as_str().to_string(), fp))
            })
    }) {
        return Ok(Some(found));
    }
    let mut latest_by_id: std::collections::BTreeMap<String, JsonUnit> =
        std::collections::BTreeMap::new();
    for snapshot in store.snapshots() {
        for d in &snapshot.units {
            latest_by_id.insert(
                d.id.as_str().to_string(),
                JsonUnit {
                    id: d.id.as_str().to_string(),
                    kind: d.kind.to_string(),
                    name: d.name.clone().unwrap_or_default(),
                    file_path: d.file_path.clone().unwrap_or_default(),
                    content_hash: d.content_hash.as_str().to_string(),
                    frontend: None,
                    root_path: None,
                },
            );
        }
    }
    let all_units: Vec<JsonUnit> = latest_by_id.into_values().collect();
    if all_units.is_empty() {
        return Ok(None);
    }
    match crate::why::resolve_unit_selector(sel, &all_units, dir) {
        Ok((id, fp)) if !fp.is_empty() => Ok(Some((id, fp))),
        Ok(_) => Ok(None),
        Err(CliError::InvalidPath(msg)) if msg.contains("not found") => Ok(None),
        Err(err) => Err(err),
    }
}

/// Most recent stored path for a UnitId, used by `lore why --unit --memory`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn file_for_unit(dir: &Path, unit_id: &str) -> Result<Option<String>, CliError> {
    Ok(resolve_unit_in_memory(dir, unit_id)?.map(|(_, fp)| fp))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lore_memory_store_{}_{}_{}",
            std::process::id(),
            tag,
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn unit(id: &str, hash: &str, path: &str) -> JsonUnit {
        JsonUnit {
            id: id.to_string(),
            kind: "function".to_string(),
            name: id.to_string(),
            file_path: path.to_string(),
            content_hash: hash.to_string(),
            frontend: None,
            root_path: None,
        }
    }

    #[test]
    fn missing_store_is_empty() {
        let dir = temp_dir("missing");
        assert!(load_store(&dir).unwrap().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn identical_scans_dedupe_and_change_appends() {
        let dir = temp_dir("dedupe");
        let units = vec![unit("u1", "h1", "src/a.rs")];
        assert!(append_from_scan(&dir, &units, "aa11bb22cc33dd44", 3, &[], &[]).unwrap());
        assert!(!append_from_scan(&dir, &units, "aa11bb22cc33dd44", 3, &[], &[]).unwrap());
        assert_eq!(load_store(&dir).unwrap().len(), 1);
        assert!(append_from_scan(&dir, &units, "ff00ee11dd22cc33", 4, &[], &[]).unwrap());
        assert_eq!(load_store(&dir).unwrap().len(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn returning_to_an_earlier_state_does_not_append_a_duplicate() {
        let dir = temp_dir("dedupe-history");
        let first = vec![unit("u1", "h1", "src/a.rs")];
        let second = vec![unit("u1", "h2", "src/a.rs")];
        let hash_a = "aa11bb22cc33dd44";
        let hash_b = "ff00ee11dd22cc33";

        assert!(append_from_scan(&dir, &first, hash_a, 3, &[], &[]).unwrap());
        assert!(append_from_scan(&dir, &second, hash_b, 4, &[], &[]).unwrap());
        assert_eq!(load_store(&dir).unwrap().len(), 2);

        // The latest entry is B, but A is still in the log. Comparing only
        // `latest()` used to append A again with a different timestamp.
        assert!(!append_from_scan(&dir, &first, hash_a, 3, &[], &[]).unwrap());
        assert_eq!(load_store(&dir).unwrap().len(), 2);

        // Same rule for package-only state: B has packages, A does not.
        let with_package = ["new-crate".to_string()];
        assert!(append_from_scan(&dir, &first, hash_a, 3, &with_package, &[]).unwrap());
        assert_eq!(load_store(&dir).unwrap().len(), 3);
        assert!(!append_from_scan(&dir, &first, hash_a, 3, &[], &[]).unwrap());
        assert_eq!(load_store(&dir).unwrap().len(), 3);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn package_only_changes_are_appended_not_deduped() {
        let dir = temp_dir("packages");
        let units = vec![unit("u1", "h1", "src/a.rs")];
        let hash = "aa11bb22cc33dd44";
        assert!(append_from_scan(&dir, &units, hash, 3, &[], &[]).unwrap());
        // Same source graph, but Cargo gained a package: this must be visible
        // to `lore drift` instead of being treated as "nothing changed".
        assert!(append_from_scan(&dir, &units, hash, 3, &["new-crate".to_string()], &[]).unwrap());
        let store = load_store(&dir).unwrap();
        assert_eq!(store.len(), 2);
        assert_ne!(store.snapshots()[0].id, store.snapshots()[1].id);
        assert!(store.snapshots()[1]
            .packages
            .contains(&"new-crate".to_string()));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn package_edge_only_changes_are_appended_not_deduped() {
        let dir = temp_dir("pkgedges");
        let units = vec![unit("u1", "h1", "src/a.rs")];
        let hash = "aa11bb22cc33dd44";
        assert!(append_from_scan(&dir, &units, hash, 3, &[], &[]).unwrap());
        assert!(append_from_scan(
            &dir,
            &units,
            hash,
            3,
            &[],
            &[("a".to_string(), "b".to_string())]
        )
        .unwrap());
        let store = load_store(&dir).unwrap();
        assert_eq!(store.len(), 2);
        assert_eq!(
            store.snapshots()[1].package_edges,
            vec![("a".to_string(), "b".to_string())]
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn package_order_does_not_create_duplicate_snapshots() {
        let dir = temp_dir("pkgorder");
        let units = vec![unit("u1", "h1", "src/a.rs")];
        let hash = "aa11bb22cc33dd44";
        assert!(append_from_scan(
            &dir,
            &units,
            hash,
            3,
            &["a".to_string(), "b".to_string()],
            &[]
        )
        .unwrap());
        assert!(!append_from_scan(
            &dir,
            &units,
            hash,
            3,
            &["b".to_string(), "a".to_string()],
            &[]
        )
        .unwrap());
        assert_eq!(load_store(&dir).unwrap().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn store_file_is_single_clean_json() {
        let dir = temp_dir("clean");
        append_from_scan(
            &dir,
            &[unit("u1", "h1", "src/a.rs")],
            "aa11bb22cc33dd44",
            1,
            &[],
            &[],
        )
        .unwrap();
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![STORE_FILE.to_string()],
            "no temp files left behind"
        );
        let text = fs::read_to_string(store_path(&dir)).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["snapshots"].as_array().unwrap().len(), 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn history_view_keeps_name_and_path() {
        let dir = temp_dir("history");
        append_from_scan(
            &dir,
            &[unit("u1", "h1", "src/a.rs")],
            "aa11bb22cc33dd44",
            1,
            &[],
            &[],
        )
        .unwrap();
        let view = history_view(&dir).unwrap();
        assert_eq!(view.len(), 1);
        assert!(view[0].0.starts_with("#1 "));
        assert_eq!(view[0].1[0].name, "u1");
        assert_eq!(view[0].1[0].file_path, "src/a.rs");
        assert_eq!(view[0].1[0].content_hash, "h1");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn latest_path_wins_for_a_unit() {
        let dir = temp_dir("latest");
        append_from_scan(
            &dir,
            &[unit("u1", "h1", "src/old.rs")],
            "aa11bb22cc33dd44",
            1,
            &[],
            &[],
        )
        .unwrap();
        append_from_scan(
            &dir,
            &[unit("u1", "h2", "src/new.rs")],
            "ff00ee11dd22cc33",
            1,
            &[],
            &[],
        )
        .unwrap();
        assert_eq!(
            file_for_unit(&dir, "u1").unwrap().as_deref(),
            Some("src/new.rs")
        );
        assert!(file_for_unit(&dir, "missing").unwrap().is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_store_is_a_clear_error() {
        let dir = temp_dir("corrupt");
        fs::create_dir_all(&dir).unwrap();
        fs::write(store_path(&dir), "not json").unwrap();
        assert!(matches!(load_store(&dir), Err(CliError::Json(_, _))));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn reasons_persist_with_dedupe_and_survive_reload() {
        let dir = temp_dir("reasons");
        let r1 = Reason::from_commit("because of caching", None).unwrap();
        let r2 = Reason::manual("keep this ordering", None).unwrap();
        assert_eq!(
            record_reasons(&dir, "unit-123", &[r1.clone(), r2.clone()]).unwrap(),
            2
        );
        // Re-recording the same reasons adds nothing.
        assert_eq!(record_reasons(&dir, "unit-123", &[r1, r2]).unwrap(), 0);
        let stored = stored_reasons(&dir, "unit-123").unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[0].text, "because of caching");
        assert_eq!(stored[1].source, lore_ir::ReasonSource::Manual);
        assert!(stored_reasons(&dir, "other-unit").unwrap().is_empty());
        let _ = fs::remove_dir_all(dir);
    }
}
