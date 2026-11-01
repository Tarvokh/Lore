use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::error::CliError;

#[derive(Serialize, Deserialize, Clone)]
pub struct JsonUnit {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub file_path: String,
    pub content_hash: String,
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

#[derive(Serialize)]
pub struct JsonOutput {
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
    pub packages: Vec<String>,
    pub package_dependency_edges: Vec<serde_json::Value>,
    pub package_dependency_edge_count: usize,
    pub unit_count: usize,
    pub edges: usize,
    pub reasons: usize,
    pub hotspots: Vec<JsonHotspot>,
    pub partial_files: Vec<String>,
    pub unsafe_items: u32,
    pub contains_edges: usize,
    pub implements_edges: usize,
    pub other_edges: usize,
    /// Constitution (rules) content digest applied to this scan.
    pub constitution_digest: String,
    /// Constitution version (rules schema version; currently 1).
    pub constitution_version: u32,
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

pub fn index_units(
    units: &[JsonUnit],
) -> Result<HashMap<String, JsonUnit>, CliError> {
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
            JsonUnit { id: "a".into(), kind: "struct".into(), name: "Foo".into(), file_path: "a.rs".into(), content_hash: "h1".into() },
            JsonUnit { id: "a".into(), kind: "fn".into(), name: "Bar".into(), file_path: "b.rs".into(), content_hash: "h2".into() },
        ];
        let err = index_units(&units);
        assert!(matches!(err, Err(CliError::DuplicateUnitId(_, _))));
    }
}
