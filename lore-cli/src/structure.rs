use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::error::CliError;
use crate::json_units::{extract_units, JsonUnit};
use serde_json;

pub(crate) fn run_structure(path: &Path, json: bool) -> Result<(), CliError> {
    let meta = fs::metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliError::PathNotFound(path.to_string_lossy().to_string())
        } else {
            CliError::Io(e)
        }
    })?;
    if !meta.is_file() {
        return Err(CliError::PathNotFound(path.to_string_lossy().to_string()));
    }
    let text = fs::read_to_string(path)?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?;
    let units = extract_units(&text, path)?;
    let by_kind = count_units_by_kind(&units);

    // Edge counts from JSON fields if present.
    let contains_edges = value
        .get("contains_edges")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let implements_edges = value
        .get("implements_edges")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let calls_edges = value
        .get("calls_edges")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;

    // Packages.
    let packages: Vec<String> = value
        .get("packages")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut packages_sorted = packages.clone();
    packages_sorted.sort();

    let pkg_edges_raw = value
        .get("package_dependency_edges")
        .and_then(|v| v.as_array());
    let pkg_edges: Vec<(String, String)> = pkg_edges_raw
        .map(|arr| {
            arr.iter()
                .filter_map(|e| {
                    let f = e.get("from")?.as_str()?;
                    let t = e.get("to")?.as_str()?;
                    Some((f.to_string(), t.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut pkg_edges_sorted = pkg_edges.clone();
    pkg_edges_sorted.sort();

    let files = value.get("files").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let unit_count = value
        .get("unit_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(units.len() as u64) as usize;
    let lore_version = value
        .get("lore_version")
        .and_then(|v| v.as_str())
        .unwrap_or("(unknown)")
        .to_string();

    // Top files by unit count.
    let mut file_counts: BTreeMap<String, usize> = BTreeMap::new();
    for u in &units {
        *file_counts.entry(u.file_path.clone()).or_insert(0) += 1;
    }
    let mut top_files: Vec<(String, usize)> = file_counts.into_iter().collect();
    top_files.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    top_files.truncate(5);

    if json {
        let out = serde_json::json!({
            "lore_version": lore_version,
            "files": files,
            "units": unit_count,
            "by_kind": by_kind,
            "contains_edges": contains_edges,
            "implements_edges": implements_edges,
            "calls_edges": calls_edges,
            "packages": packages_sorted,
            "package_dependency_edges": pkg_edges_sorted.iter().map(|(f,t)| serde_json::json!({"from":f,"to":t})).collect::<Vec<_>>(),
            "package_dependency_edge_count": pkg_edges_sorted.len(),
            "top_files_by_unit_count": top_files.iter().map(|(p,c)| serde_json::json!({"path":p,"count":c})).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string(&out)
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?
        );
        return Ok(());
    }

    println!("LORE structure");
    println!("lore_version: {}", lore_version);
    println!("files: {}", files);
    println!("units: {}", unit_count);
    println!("  by_kind:");
    for (kind, count) in &by_kind {
        println!("    {}: {}", kind, count);
    }
    println!("contains_edges: {}", contains_edges);
    println!("implements_edges: {}", implements_edges);
    println!("calls_edges: {}", calls_edges);
    println!("packages: {}", packages_sorted.len());
    for p in &packages_sorted {
        println!("  - {}", p);
    }
    println!("package_dependency_edges: {}", pkg_edges_sorted.len());
    for (f, t) in &pkg_edges_sorted {
        println!("  {} -> {}", f, t);
    }
    println!("top_files_by_unit_count:");
    for (p, c) in &top_files {
        println!("  {} ({})", p, c);
    }
    Ok(())
}

pub(crate) fn count_units_by_kind(units: &[JsonUnit]) -> BTreeMap<String, usize> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for u in units {
        *counts.entry(u.kind.clone()).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_units_by_kind_aggregates() {
        let units = vec![
            JsonUnit {
                id: "a".into(),
                kind: "struct".into(),
                name: "Foo".into(),
                file_path: "a.rs".into(),
                content_hash: "h1".into(),

                frontend: None,

                root_path: None,
            },
            JsonUnit {
                id: "b".into(),
                kind: "struct".into(),
                name: "Bar".into(),
                file_path: "a.rs".into(),
                content_hash: "h2".into(),

                frontend: None,

                root_path: None,
            },
            JsonUnit {
                id: "c".into(),
                kind: "fn".into(),
                name: "baz".into(),
                file_path: "b.rs".into(),
                content_hash: "h3".into(),

                frontend: None,

                root_path: None,
            },
        ];
        let counts = count_units_by_kind(&units);
        assert_eq!(counts.get("struct"), Some(&2));
        assert_eq!(counts.get("fn"), Some(&1));
    }
}
