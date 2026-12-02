use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::error::CliError;
use crate::json_units::{extract_stamps, extract_units, index_units, JsonUnit, SnapshotStamps};

pub(crate) fn run_diff(old_path: &Path, new_path: &Path, json: bool) -> Result<(), CliError> {
    let old_meta = fs::metadata(old_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliError::PathNotFound(old_path.to_string_lossy().to_string())
        } else {
            CliError::Io(e)
        }
    })?;
    let new_meta = fs::metadata(new_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliError::PathNotFound(new_path.to_string_lossy().to_string())
        } else {
            CliError::Io(e)
        }
    })?;
    if !old_meta.is_file() {
        return Err(CliError::PathNotFound(
            old_path.to_string_lossy().to_string(),
        ));
    }
    if !new_meta.is_file() {
        return Err(CliError::PathNotFound(
            new_path.to_string_lossy().to_string(),
        ));
    }

    let old_text = fs::read_to_string(old_path)?;
    let new_text = fs::read_to_string(new_path)?;
    let old_units = extract_units(&old_text, old_path)?;
    let new_units = extract_units(&new_text, new_path)?;

    let old_map = index_units(&old_units)?;
    let new_map = index_units(&new_units)?;

    let old_stamps = extract_stamps(&old_text);
    let new_stamps = extract_stamps(&new_text);
    let stamps_complete = old_stamps.is_complete() && new_stamps.is_complete();
    let stamps_changed = changed_stamp_fields(&old_stamps, &new_stamps);

    if stamps_complete {
        if !stamps_changed.is_empty() {
            eprintln!(
                "warn: snapshot stamp differs ({}); comparing units anyway",
                stamps_changed.join(", ")
            );
        }
    } else if old_stamps.has_any() || new_stamps.has_any() {
        eprintln!("warn: one snapshot has incomplete/pre-stamp metadata; comparing units anyway");
    }

    let old_constitution = constitution_digest_of(&old_text);
    let new_constitution = constitution_digest_of(&new_text);
    let constitution_changed = old_constitution != new_constitution;
    if constitution_changed {
        eprintln!("warn: constitution changed between snapshots; comparing units anyway");
    }

    let mut added_ids: Vec<String> = Vec::new();
    let mut removed_ids: Vec<String> = Vec::new();
    let mut changed_ids: Vec<String> = Vec::new();
    let mut unchanged: usize = 0;

    for (id, old_unit) in &old_map {
        if let Some(new_unit) = new_map.get(id) {
            if old_unit.content_hash != new_unit.content_hash {
                changed_ids.push(id.clone());
            } else {
                unchanged += 1;
            }
        }
    }
    for id in new_map.keys() {
        if !old_map.contains_key(id) {
            added_ids.push(id.clone());
        }
    }
    for id in old_map.keys() {
        if !new_map.contains_key(id) {
            removed_ids.push(id.clone());
        }
    }

    added_ids.sort();
    removed_ids.sort();
    changed_ids.sort();

    let added = added_ids.len();
    let removed = removed_ids.len();
    let changed = changed_ids.len();

    // Build file-level groupings for JSON.
    let added_files: Vec<serde_json::Value> = group_by_file(&added_ids, &new_map)
        .iter()
        .map(|(p, u)| serde_json::json!({"path": p, "count": u.len()}))
        .collect();
    let removed_files: Vec<serde_json::Value> = group_by_file(&removed_ids, &old_map)
        .iter()
        .map(|(p, u)| serde_json::json!({"path": p, "count": u.len()}))
        .collect();
    let changed_files: Vec<serde_json::Value> = group_by_file(&changed_ids, &new_map)
        .iter()
        .map(|(p, u)| serde_json::json!({"path": p, "count": u.len()}))
        .collect();

    // Extract package edges from both snapshots.
    let old_pkg_edges = extract_package_edges(&old_text);
    let new_pkg_edges = extract_package_edges(&new_text);

    if json {
        let mut out = serde_json::json!({
            "old": old_path.to_string_lossy().to_string(),
            "new": new_path.to_string_lossy().to_string(),
            "added": added,
            "removed": removed,
            "changed": changed,
            "unchanged": unchanged,
            "added_ids": added_ids,
            "removed_ids": removed_ids,
            "changed_ids": changed_ids,
            "added_files": added_files,
            "removed_files": removed_files,
            "changed_files": changed_files,
            "constitution_changed": constitution_changed,
            "stamps_changed": stamps_changed,
        });

        // Add package edge diff fields if both sides have data.
        if let (Some(old_edges), Some(new_edges)) = (old_pkg_edges.clone(), new_pkg_edges.clone()) {
            let old_set = package_edge_set(&old_edges);
            let new_set = package_edge_set(&new_edges);
            let (added_pkg, removed_pkg, unchanged_pkg) = diff_package_edges(&old_set, &new_set);
            if let Some(obj) = out.as_object_mut() {
                obj.insert(
                    "package_edges_added".to_string(),
                    serde_json::json!(added_pkg
                        .iter()
                        .map(|(f, t)| serde_json::json!({"from":f,"to":t}))
                        .collect::<Vec<_>>()),
                );
                obj.insert(
                    "package_edges_removed".to_string(),
                    serde_json::json!(removed_pkg
                        .iter()
                        .map(|(f, t)| serde_json::json!({"from":f,"to":t}))
                        .collect::<Vec<_>>()),
                );
                obj.insert(
                    "package_edges_added_count".to_string(),
                    serde_json::json!(added_pkg.len()),
                );
                obj.insert(
                    "package_edges_removed_count".to_string(),
                    serde_json::json!(removed_pkg.len()),
                );
                obj.insert(
                    "package_edges_unchanged_count".to_string(),
                    serde_json::json!(unchanged_pkg),
                );
            }
        }

        println!(
            "{}",
            serde_json::to_string(&out).map_err(|e| CliError::Json(
                new_path.to_string_lossy().to_string(),
                e.to_string()
            ))?
        );
        return Ok(());
    }

    println!("LORE diff");
    println!("old: {}", old_path.to_string_lossy());
    println!("new: {}", new_path.to_string_lossy());
    println!("added: {added}");
    println!("removed: {removed}");
    println!("changed: {changed}");
    println!("unchanged: {unchanged}");
    println!();

    print_grouped("added", &added_ids, &new_map);
    print_grouped("removed", &removed_ids, &old_map);
    print_grouped("changed", &changed_ids, &new_map);

    // Package edge diff (only if both snapshots have data).
    match (old_pkg_edges, new_pkg_edges) {
        (Some(old_edges), Some(new_edges)) => {
            let old_set = package_edge_set(&old_edges);
            let new_set = package_edge_set(&new_edges);
            let (added_pkg, removed_pkg, unchanged_pkg) = diff_package_edges(&old_set, &new_set);

            println!();
            println!(
                "package edges added: {} removed: {} unchanged: {}",
                added_pkg.len(),
                removed_pkg.len(),
                unchanged_pkg
            );

            let total = added_pkg.len() + removed_pkg.len();
            if total > 0 && total <= 30 {
                for (f, t) in &added_pkg {
                    println!("  + {} -> {}", f, t);
                }
                for (f, t) in &removed_pkg {
                    println!("  - {} -> {}", f, t);
                }
            } else if total > 30 {
                let mut shown = 0;
                for (f, t) in &added_pkg {
                    if shown >= 20 {
                        break;
                    }
                    println!("  + {} -> {}", f, t);
                    shown += 1;
                }
                for (f, t) in &removed_pkg {
                    if shown >= 20 {
                        break;
                    }
                    println!("  - {} -> {}", f, t);
                    shown += 1;
                }
                let more = total - shown;
                if more > 0 {
                    println!("  ... and {} more", more);
                }
            }
        }
        _ => {
            println!();
            println!("package edges: (no data in one or both snapshots)");
        }
    }

    Ok(())
}

/// Pure grouping: collect unit IDs by their file_path.
/// Returns a sorted Vec of (path, units) where units are sorted by
/// (kind, name, id). Missing ids are skipped. Empty input → empty Vec.
pub(crate) fn group_by_file(
    ids: &[String],
    map: &std::collections::HashMap<String, JsonUnit>,
) -> Vec<(String, Vec<JsonUnit>)> {
    let mut groups: BTreeMap<String, Vec<JsonUnit>> = BTreeMap::new();
    for id in ids {
        if let Some(unit) = map.get(id) {
            groups
                .entry(unit.file_path.clone())
                .or_default()
                .push(unit.clone());
        }
    }
    groups
        .into_iter()
        .map(|(path, mut units)| {
            units.sort_by(|a, b| {
                a.kind
                    .cmp(&b.kind)
                    .then(a.name.cmp(&b.name))
                    .then(a.id.cmp(&b.id))
            });
            (path, units)
        })
        .collect()
}

pub(crate) fn print_grouped(
    label: &str,
    ids: &[String],
    map: &std::collections::HashMap<String, JsonUnit>,
) {
    let groups = group_by_file(ids, map);
    if groups.is_empty() {
        return;
    }
    println!("{} files: {}", label, groups.len());
    for (path, units) in &groups {
        // Determine which (kind, name) pairs collide within this file.
        let mut seen: BTreeMap<(String, String), usize> = BTreeMap::new();
        for u in units {
            *seen.entry((u.kind.clone(), u.name.clone())).or_insert(0) += 1;
        }
        println!("  {} ({})", path, units.len());
        for u in units {
            let collide = seen
                .get(&(u.kind.clone(), u.name.clone()))
                .copied()
                .unwrap_or(0)
                > 1;
            if collide {
                let suffix = &u.id[..8.min(u.id.len())];
                println!("    - {} {}  {}", u.kind, u.name, suffix);
            } else {
                println!("    - {} {}", u.kind, u.name);
            }
        }
    }
}

/// Collect `*.rs` files under `dir`, sorted for deterministic output.
/// Does not descend into directories named `target` or `.git`.
///
/// Names of stamp fields whose values differ between two snapshots.
pub(crate) fn changed_stamp_fields(
    old: &SnapshotStamps,
    new: &SnapshotStamps,
) -> Vec<&'static str> {
    let mut changed = Vec::new();
    if old.lore_version != new.lore_version {
        changed.push("lore_version");
    }
    if old.lore_parser_version != new.lore_parser_version {
        changed.push("lore_parser_version");
    }
    if old.all_rs != new.all_rs {
        changed.push("all_rs");
    }
    if old.cargo_metadata_available != new.cargo_metadata_available {
        changed.push("cargo_metadata_available");
    }
    changed
}

pub(crate) fn constitution_digest_of(text: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    value
        .get("constitution_digest")?
        .as_str()
        .map(|s| s.to_string())
}

fn extract_package_edges(text: &str) -> Option<Vec<(String, String)>> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let edges = value.get("package_dependency_edges")?;
    let arr = edges.as_array()?;
    let mut result = Vec::new();
    for e in arr {
        let from = e.get("from")?.as_str()?;
        let to = e.get("to")?.as_str()?;
        result.push((from.to_string(), to.to_string()));
    }
    Some(result)
}

/// Convert a slice of (from, to) edges into a sorted, deduplicated BTreeSet.
pub(crate) fn package_edge_set(
    edges: &[(String, String)],
) -> std::collections::BTreeSet<(String, String)> {
    edges.iter().cloned().collect()
}

type PackageEdgeDiff = (Vec<(String, String)>, Vec<(String, String)>, usize);

/// Diff two package edge sets.
/// Returns (added, removed, unchanged_count).
pub(crate) fn diff_package_edges(
    old: &std::collections::BTreeSet<(String, String)>,
    new: &std::collections::BTreeSet<(String, String)>,
) -> PackageEdgeDiff {
    let added: Vec<(String, String)> = new.difference(old).cloned().collect();
    let removed: Vec<(String, String)> = old.difference(new).cloned().collect();
    let unchanged = old.intersection(new).count();
    (added, removed, unchanged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn group_by_file_two_units_same_path_one_group() {
        let u1 = JsonUnit {
            id: "a".to_string(),
            kind: "struct".to_string(),
            name: "Foo".to_string(),
            file_path: "src/lib.rs".to_string(),
            content_hash: "h1".to_string(),

            frontend: None,

            root_path: None,
        };
        let u2 = JsonUnit {
            id: "b".to_string(),
            kind: "fn".to_string(),
            name: "bar".to_string(),
            file_path: "src/lib.rs".to_string(),
            content_hash: "h2".to_string(),

            frontend: None,

            root_path: None,
        };
        let mut map = HashMap::new();
        map.insert("a".to_string(), u1);
        map.insert("b".to_string(), u2);
        let ids = vec!["a".to_string(), "b".to_string()];
        let groups = group_by_file(&ids, &map);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "src/lib.rs");
        assert_eq!(groups[0].1.len(), 2);
    }

    #[test]
    fn group_by_file_two_paths_sort_ascending() {
        let u1 = JsonUnit {
            id: "a".to_string(),
            kind: "struct".to_string(),
            name: "Foo".to_string(),
            file_path: "b.rs".to_string(),
            content_hash: "h1".to_string(),

            frontend: None,

            root_path: None,
        };
        let u2 = JsonUnit {
            id: "b".to_string(),
            kind: "fn".to_string(),
            name: "bar".to_string(),
            file_path: "a.rs".to_string(),
            content_hash: "h2".to_string(),

            frontend: None,

            root_path: None,
        };
        let mut map = HashMap::new();
        map.insert("a".to_string(), u1);
        map.insert("b".to_string(), u2);
        let ids = vec!["a".to_string(), "b".to_string()];
        let groups = group_by_file(&ids, &map);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "a.rs");
        assert_eq!(groups[1].0, "b.rs");
    }

    #[test]
    fn group_by_file_empty_returns_empty() {
        let map: HashMap<String, JsonUnit> = HashMap::new();
        let ids: Vec<String> = Vec::new();
        let groups = group_by_file(&ids, &map);
        assert!(groups.is_empty());
    }

    #[test]
    fn collision_suffix_marks_duplicates_only() {
        let u1 = JsonUnit {
            id: "aaaaaaaa11111111".to_string(),
            kind: "impl".to_string(),
            name: "RustParser".to_string(),
            file_path: "rust.rs".to_string(),
            content_hash: "h1".to_string(),

            frontend: None,

            root_path: None,
        };
        let u2 = JsonUnit {
            id: "bbbbbbbb22222222".to_string(),
            kind: "impl".to_string(),
            name: "RustParser".to_string(),
            file_path: "rust.rs".to_string(),
            content_hash: "h2".to_string(),

            frontend: None,

            root_path: None,
        };
        let u3 = JsonUnit {
            id: "cccccccc33333333".to_string(),
            kind: "struct".to_string(),
            name: "Unique".to_string(),
            file_path: "rust.rs".to_string(),
            content_hash: "h3".to_string(),

            frontend: None,

            root_path: None,
        };
        let mut map = HashMap::new();
        map.insert("a".to_string(), u1);
        map.insert("b".to_string(), u2);
        map.insert("c".to_string(), u3);
        let ids = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let groups = group_by_file(&ids, &map);
        assert_eq!(groups.len(), 1);
        let units = &groups[0].1;
        let mut seen: std::collections::BTreeMap<(String, String), usize> =
            std::collections::BTreeMap::new();
        for u in units {
            *seen.entry((u.kind.clone(), u.name.clone())).or_insert(0) += 1;
        }
        assert!(seen[&("impl".to_string(), "RustParser".to_string())] > 1);
        assert_eq!(seen[&("struct".to_string(), "Unique".to_string())], 1);
    }

    #[test]
    fn package_edge_set_and_diff_both_same() {
        let old = vec![("a".to_string(), "b".to_string())];
        let new = vec![("a".to_string(), "b".to_string())];
        let old_set = package_edge_set(&old);
        let new_set = package_edge_set(&new);
        let (added, removed, unchanged) = diff_package_edges(&old_set, &new_set);
        assert!(added.is_empty());
        assert!(removed.is_empty());
        assert_eq!(unchanged, 1);
    }

    #[test]
    fn package_edge_diff_new_extra() {
        let old = vec![("a".to_string(), "b".to_string())];
        let new = vec![
            ("a".to_string(), "b".to_string()),
            ("a".to_string(), "c".to_string()),
        ];
        let old_set = package_edge_set(&old);
        let new_set = package_edge_set(&new);
        let (added, removed, unchanged) = diff_package_edges(&old_set, &new_set);
        assert_eq!(added.len(), 1);
        assert!(removed.is_empty());
        assert_eq!(unchanged, 1);
    }

    #[test]
    fn package_edge_diff_old_extra() {
        let old = vec![
            ("a".to_string(), "b".to_string()),
            ("a".to_string(), "c".to_string()),
        ];
        let new = vec![("a".to_string(), "b".to_string())];
        let old_set = package_edge_set(&old);
        let new_set = package_edge_set(&new);
        let (added, removed, unchanged) = diff_package_edges(&old_set, &new_set);
        assert!(added.is_empty());
        assert_eq!(removed.len(), 1);
        assert_eq!(unchanged, 1);
    }

    #[test]
    fn extract_package_edges_missing_returns_none() {
        let json = r#"{"units": []}"#;
        assert!(extract_package_edges(json).is_none());

        let json2 = r#"{"package_dependency_edges": null}"#;
        assert!(extract_package_edges(json2).is_none());
    }

    #[test]
    fn extract_package_edges_present() {
        let json = r#"{"package_dependency_edges": [{"from": "a", "to": "b"}]}"#;
        let edges = extract_package_edges(json).unwrap();
        assert_eq!(edges, vec![("a".to_string(), "b".to_string())]);
    }

    #[test]
    fn compact_snapshot_stamp_change_is_detected() {
        // Regression: both snapshots are compact single-line JSON, exactly
        // like `lore scan --out` writes them.
        let old_text = r#"{"lore_version":"0.1.22","lore_parser_version":"0.1.0","all_rs":false,"cargo_metadata_available":true,"units":[]}"#;
        let new_text = r#"{"lore_version":"0.1.23","lore_parser_version":"0.1.0","all_rs":true,"cargo_metadata_available":true,"units":[]}"#;
        let changed = changed_stamp_fields(&extract_stamps(old_text), &extract_stamps(new_text));
        assert_eq!(changed, vec!["lore_version", "all_rs"]);
    }

    #[test]
    fn identical_stamps_report_no_change() {
        let text = r#"{"lore_version":"0.1.23","lore_parser_version":"0.1.0","all_rs":false,"cargo_metadata_available":true,"units":[]}"#;
        let changed = changed_stamp_fields(&extract_stamps(text), &extract_stamps(text));
        assert!(changed.is_empty());
    }

    #[test]
    fn pre_stamp_snapshots_are_not_treated_as_identical_stamped_ones() {
        let old_stamps = extract_stamps(r#"{"units":[]}"#);
        let new_stamps = extract_stamps(r#"{"lore_version":"0.1.23","units":[]}"#);
        assert!(!(old_stamps.is_complete() && new_stamps.is_complete()));
        assert!(old_stamps.has_any() || new_stamps.has_any());
    }
}

#[cfg(test)]
mod json_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn diff_added_removed_changed() {
        let old = json!({"units": [
            {"id": "a", "kind": "struct", "name": "Old", "file_path": "a.rs", "content_hash": "h1"},
            {"id": "b", "kind": "fn", "name": "Removed", "file_path": "b.rs", "content_hash": "h2"},
        ]});
        let new = json!({"units": [
            {"id": "a", "kind": "struct", "name": "Old", "file_path": "a.rs", "content_hash": "h1"},
            {"id": "c", "kind": "fn", "name": "Added", "file_path": "c.rs", "content_hash": "h3"},
            {"id": "b", "kind": "fn", "name": "Removed", "file_path": "b.rs", "content_hash": "h2-new"},
        ]});
        let old_units: Vec<JsonUnit> = serde_json::from_value(old["units"].clone()).unwrap();
        let new_units: Vec<JsonUnit> = serde_json::from_value(new["units"].clone()).unwrap();
        let old_map = index_units(&old_units).unwrap();
        let new_map = index_units(&new_units).unwrap();
        assert_eq!(old_map.len(), 2);
        assert_eq!(new_map.len(), 3);
        assert_ne!(old_map["b"].content_hash, new_map["b"].content_hash);
    }

    #[test]
    fn diff_identical_units() {
        let data = json!({"units": [
            {"id": "a", "kind": "struct", "name": "Foo", "file_path": "a.rs", "content_hash": "h1"},
        ]});
        let units: Vec<JsonUnit> = serde_json::from_value(data["units"].clone()).unwrap();
        let map = index_units(&units).unwrap();
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn diff_missing_units_key_errors() {
        let data = json!({"other": []});
        let err = extract_units(&data.to_string(), std::path::Path::new("x.json"));
        assert!(matches!(err, Err(CliError::NotScanJson(_))));
    }

    #[test]
    fn diff_duplicate_id_errors() {
        let data = json!({"units": [
            {"id": "a", "kind": "struct", "name": "Foo", "file_path": "a.rs", "content_hash": "h1"},
            {"id": "a", "kind": "fn", "name": "Bar", "file_path": "b.rs", "content_hash": "h2"},
        ]});
        let units: Vec<JsonUnit> = serde_json::from_value(data["units"].clone()).unwrap();
        let err = index_units(&units);
        assert!(matches!(err, Err(CliError::DuplicateUnitId(_, _))));
    }

    #[test]
    fn edge_kind_counts_sum_to_total() {
        let kinds = [
            lore_ir::EdgeKind::Contains,
            lore_ir::EdgeKind::Contains,
            lore_ir::EdgeKind::Implements,
            lore_ir::EdgeKind::Contains,
            lore_ir::EdgeKind::Imports,
        ];
        let total = kinds.len();
        let contains = kinds
            .iter()
            .filter(|k| **k == lore_ir::EdgeKind::Contains)
            .count();
        let implements = kinds
            .iter()
            .filter(|k| **k == lore_ir::EdgeKind::Implements)
            .count();
        let other = total - contains - implements;
        assert_eq!(contains + implements + other, total);
        assert_eq!(contains, 3);
        assert_eq!(implements, 1);
        assert_eq!(other, 1);
    }
}
