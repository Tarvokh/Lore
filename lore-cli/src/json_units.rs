use serde::{Deserialize, Serialize};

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
