use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::call_graph::CallEvidence;
use crate::error::CliError;

#[derive(Serialize, Deserialize, Clone)]
pub struct JsonUnit {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub file_path: String,
    pub content_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_path: Option<String>,
}

#[derive(Serialize)]
pub struct JsonHotspot {
    pub rank: usize,
    pub name: String,
    pub kind: String,
    pub file_path: String,
    pub hotness: f64,
    pub why: String,
}

#[derive(Serialize)]
pub struct HistoryEvent {
    pub file: String,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// Provenance counts for the call graph, computed from the evidence side table.
/// These are informational like `calls_edges`; the gate is what enforces them.
#[derive(Serialize)]
pub(crate) struct JsonProvenance {
    /// Inserted edges with no declared basis: neither an explicit path, nor a
    /// written receiver fact, nor an explicitly labeled heuristic. The gate
    /// rejects any non-zero value.
    pub edges_without_basis: usize,
    pub heuristic_edges: usize,
    pub fact_link_literal: usize,
    pub fact_link_derived_literal: usize,
    pub fact_link_unique_name: usize,
    pub fact_link_none: usize,
}

#[derive(Serialize, Clone)]
pub(crate) struct JsonProjectRoot {
    pub kind: String,
    pub path: String,
    pub name: String,
    pub source: String,
}

#[derive(Serialize, Default, Clone)]
pub(crate) struct JsonBuildContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goos: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goarch: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub go_tags: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct JsonOutput {
    /// Schema version of the scan JSON format. Always 1 for this version.
    pub schema_version: u32,
    pub path: String,
    pub root: String,
    pub files: usize,
    pub files_failed: usize,
    pub files_partial: usize,
    pub files_skipped: usize,
    pub skipped_files: Vec<String>,
    pub candidates_considered: usize,
    pub lore_version: String,
    pub lore_parser_version: String,
    pub all_rs: bool,
    pub cargo_metadata_available: bool,
    pub project_roots: Vec<JsonProjectRoot>,
    pub frontends: Vec<String>,
    pub build_context: JsonBuildContext,
    pub packages: Vec<String>,
    pub package_dependency_edges: Vec<serde_json::Value>,
    pub package_dependency_edge_count: usize,
    pub unit_count: usize,
    pub edges: usize,
    /// Digest of the live graph, used by the memory store. Informational for
    /// older readers (they ignore unknown fields per docs/JSON.md).
    pub graph_hash: String,
    /// Content-derived identity of the *whole* scan state: `graph_hash` plus
    /// canonical package names and package dependency edges. `graph_hash`
    /// itself stays the frozen digest of units and graph edges; readers that
    /// need to detect a Cargo.toml-only change must use this field.
    pub architecture_hash: String,
    pub reasons: usize,
    pub hotspots: Vec<JsonHotspot>,
    pub partial_files: Vec<String>,
    pub unsafe_items: u32,
    pub contains_edges: usize,
    pub implements_edges: usize,
    /// Call graph edges (`EdgeKind::Calls`). Informational for older readers.
    pub calls_edges: usize,
    pub other_edges: usize,
    /// Constitution (rules) content digest applied to this scan.
    pub constitution_digest: String,
    /// Constitution version (rules schema version; currently 1).
    pub constitution_version: u32,
    /// Side table of call-resolution decisions. It lives outside `lore-ir`
    /// and never changes `graph_hash`; older readers ignore it.
    pub call_evidence: Vec<CallEvidence>,
    /// Verified external library calls (`from`, `library`, `symbol`) derived from
    /// syntax-proven `use`/`import` bindings. Strictly outside `lore-ir` and `graph_hash`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_calls: Vec<crate::pipes::ExternalCall>,
    /// Relations weaker than a proven call (`path_reference`, `macro_tokens`,
    /// `trait_dispatch`, `interface_dispatch`). Never `Calls` edges and never
    /// part of `graph_hash`; capability and pipe reachability follow them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reach_edges: Vec<crate::call_graph::ReachEdge>,
    pub provenance: JsonProvenance,
    pub units: Vec<JsonUnit>,
}

pub fn extract_units(text: &str, path: &std::path::Path) -> Result<Vec<JsonUnit>, CliError> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?;
    let units_array = value
        .get("units")
        .ok_or_else(|| CliError::NotScanJson(path.to_string_lossy().to_string()))?
        .as_array()
        .ok_or_else(|| CliError::NotScanJson(path.to_string_lossy().to_string()))?;
    units_array
        .iter()
        .map(|v| {
            serde_json::from_value(v.clone())
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))
        })
        .collect::<Result<Vec<JsonUnit>, CliError>>()
}

pub fn index_units(units: &[JsonUnit]) -> Result<HashMap<String, JsonUnit>, CliError> {
    let mut map = HashMap::new();
    for unit in units {
        if map.contains_key(&unit.id) {
            return Err(CliError::DuplicateUnitId(
                unit.id.clone(),
                "scan JSON".to_string(),
            ));
        }
        map.insert(unit.id.clone(), unit.clone());
    }
    Ok(map)
}

/// Optional stamps emitted by `scan`. Missing fields mean "pre-stamp snapshot"
/// and are compatible with older snapshots (see `docs/JSON.md`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotStamps {
    pub lore_version: Option<String>,
    pub lore_parser_version: Option<String>,
    pub all_rs: Option<bool>,
    pub cargo_metadata_available: Option<bool>,
}

impl SnapshotStamps {
    pub fn has_any(&self) -> bool {
        self.lore_version.is_some()
            || self.lore_parser_version.is_some()
            || self.all_rs.is_some()
            || self.cargo_metadata_available.is_some()
    }

    pub fn is_complete(&self) -> bool {
        self.lore_version.is_some()
            && self.lore_parser_version.is_some()
            && self.all_rs.is_some()
            && self.cargo_metadata_available.is_some()
    }
}

/// Parse stamps with a real JSON parser. The old line-based `split(':')`
/// approach returned garbage for compact single-line scan output.
pub fn extract_stamps(text: &str) -> SnapshotStamps {
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return SnapshotStamps::default(),
    };
    SnapshotStamps {
        lore_version: value
            .get("lore_version")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        lore_parser_version: value
            .get("lore_parser_version")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        all_rs: value.get("all_rs").and_then(|v| v.as_bool()),
        cargo_metadata_available: value
            .get("cargo_metadata_available")
            .and_then(|v| v.as_bool()),
    }
}

/// `rules` and `graph` require BOTH package fields (docs/JSON.md: exit 2
/// when either is missing). Non-array values count as missing.
pub fn has_package_data(value: &serde_json::Value) -> bool {
    value.get("packages").is_some_and(|v| v.is_array())
        && value
            .get("package_dependency_edges")
            .is_some_and(|v| v.is_array())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_units_missing_key() {
        let data = serde_json::json!({"other": []});
        let err = extract_units(&data.to_string(), std::path::Path::new("x.json"));
        assert!(matches!(err, Err(CliError::NotScanJson(_))));
    }

    #[test]
    fn index_units_duplicate() {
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
                id: "a".into(),
                kind: "fn".into(),
                name: "Bar".into(),
                file_path: "b.rs".into(),
                content_hash: "h2".into(),

                frontend: None,

                root_path: None,
            },
        ];
        let err = index_units(&units);
        assert!(matches!(err, Err(CliError::DuplicateUnitId(_, _))));
    }

    #[test]
    fn extract_stamps_from_compact_json() {
        let compact = r#"{"schema_version":1,"path":"/old/snap.json","lore_version":"0.1.23","lore_parser_version":"0.1.0","all_rs":false,"cargo_metadata_available":true,"units":[]}"#;
        let stamps = extract_stamps(compact);
        assert!(stamps.is_complete());
        assert_eq!(stamps.lore_version.as_deref(), Some("0.1.23"));
        assert_eq!(stamps.lore_parser_version.as_deref(), Some("0.1.0"));
        assert_eq!(stamps.all_rs, Some(false));
        assert_eq!(stamps.cargo_metadata_available, Some(true));
    }

    #[test]
    fn extract_stamps_detects_real_changes() {
        let old = extract_stamps(
            r#"{"lore_version":"0.1.22","lore_parser_version":"0.1.0","all_rs":false,"cargo_metadata_available":true,"units":[]}"#,
        );
        let new = extract_stamps(
            r#"{"lore_version":"0.1.23","lore_parser_version":"0.1.0","all_rs":true,"cargo_metadata_available":false,"units":[]}"#,
        );
        assert_ne!(old.lore_version, new.lore_version);
        assert_ne!(old.all_rs, new.all_rs);
        assert_ne!(old.cargo_metadata_available, new.cargo_metadata_available);
    }

    #[test]
    fn extract_stamps_missing_or_wrong_types() {
        let missing = extract_stamps(r#"{"units":[]}"#);
        assert!(!missing.has_any());
        assert!(!missing.is_complete());

        let partial =
            extract_stamps(r#"{"lore_version":"0.1.23","all_rs":"not-a-bool","units":[]}"#);
        assert!(partial.has_any());
        assert!(!partial.is_complete());
        assert_eq!(partial.lore_version.as_deref(), Some("0.1.23"));
        assert_eq!(partial.all_rs, None);
    }

    #[test]
    fn package_data_requires_both_fields_as_arrays() {
        let both = serde_json::json!({"packages": [], "package_dependency_edges": []});
        assert!(has_package_data(&both));

        let only_packages = serde_json::json!({"packages": ["a"]});
        assert!(!has_package_data(&only_packages));

        let only_edges = serde_json::json!({"package_dependency_edges": []});
        assert!(!has_package_data(&only_edges));

        let nulls = serde_json::json!({"packages": null, "package_dependency_edges": []});
        assert!(!has_package_data(&nulls));
    }
}
