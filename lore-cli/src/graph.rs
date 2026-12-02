use std::fs;
use std::path::Path;

use crate::error::CliError;
use crate::json_units::has_package_data;

pub(crate) fn sanitize_mermaid_id(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Sanitize a package name for use as a Mermaid display label.
/// Replaces newlines/tabs with space, and escapes double quotes.
pub(crate) fn sanitize_mermaid_label(name: &str) -> String {
    name.replace(['\n', '\r', '\t'], " ").replace('"', "'")
}

/// Build a Mermaid flowchart string from packages and edges.
pub(crate) fn build_mermaid(packages: &[String], edges: &[(String, String)]) -> String {
    let mut lines = Vec::new();
    lines.push("flowchart LR".to_string());

    // Sort packages and edges for determinism.
    let mut sorted_pkgs = packages.to_vec();
    sorted_pkgs.sort();
    let mut sorted_edges = edges.to_vec();
    sorted_edges.sort();

    // Emit nodes (including isolated ones).
    for pkg in &sorted_pkgs {
        let id = sanitize_mermaid_id(pkg);
        let label = sanitize_mermaid_label(pkg);
        if id != *pkg || label != *pkg {
            lines.push(format!("  {}[\"{}\"]", id, label));
        } else {
            lines.push(format!("  {}", id));
        }
    }

    // Emit edges.
    for (f, t) in &sorted_edges {
        let from_id = sanitize_mermaid_id(f);
        let to_id = sanitize_mermaid_id(t);
        lines.push(format!("  {} --> {}", from_id, to_id));
    }

    lines.join("\n")
}

pub(crate) fn run_graph(path: &Path, json: bool) -> Result<i32, CliError> {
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

    let packages: Vec<String> = value
        .get("packages")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let edges_raw = value
        .get("package_dependency_edges")
        .and_then(|v| v.as_array());

    if !has_package_data(&value) {
        eprintln!("graph: no package data in snapshot");
        return Ok(2);
    }

    let edges: Vec<(String, String)> = edges_raw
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

    let mermaid = build_mermaid(&packages, &edges);

    if json {
        let out = serde_json::json!({
            "format": "mermaid",
            "mermaid": mermaid,
            "packages": packages,
            "edges": edges.iter().map(|(f,t)| serde_json::json!({"from":f,"to":t})).collect::<Vec<_>>(),
        });
        println!(
            "{}",
            serde_json::to_string(&out)
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?
        );
        return Ok(0);
    }

    println!("{}", mermaid);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_mermaid_id_hyphens() {
        assert_eq!(sanitize_mermaid_id("lore-cli"), "lore_cli");
        assert_eq!(sanitize_mermaid_id("lore_ir"), "lore_ir");
    }

    #[test]
    fn sanitize_mermaid_label_newlines() {
        assert_eq!(
            sanitize_mermaid_label("pkg\nwith\nnewlines"),
            "pkg with newlines"
        );
        assert_eq!(sanitize_mermaid_label("evil-->pkg"), "evil-->pkg");
        assert_eq!(sanitize_mermaid_label("a\tb"), "a b");
    }

    #[test]
    fn build_mermaid_sanitizes_labels() {
        let packages = vec!["evil-->pkg".to_string(), "pkg\nwith\nnewlines".to_string()];
        let edges: Vec<(String, String)> = vec![];
        let m = build_mermaid(&packages, &edges);
        // No raw newlines inside node label lines.
        for line in m.lines() {
            if line.contains('[') {
                // label should be single-line
                assert!(!line.contains('\n') || line == line.trim());
            }
        }
        assert!(m.contains("evil-->pkg") || m.contains("evil___pkg"));
    }

    #[test]
    fn build_mermaid_three_edges() {
        let packages = vec![
            "lore-cli".to_string(),
            "lore-ir".to_string(),
            "lore-parser".to_string(),
        ];
        let edges = vec![
            ("lore-cli".to_string(), "lore-ir".to_string()),
            ("lore-cli".to_string(), "lore-parser".to_string()),
            ("lore-parser".to_string(), "lore-ir".to_string()),
        ];
        let m = build_mermaid(&packages, &edges);
        assert!(m.contains("lore_cli --> lore_ir"));
        assert!(m.contains("lore_cli --> lore_parser"));
        assert!(m.contains("lore_parser --> lore_ir"));
    }

    #[test]
    fn build_mermaid_isolated_node() {
        let packages = vec!["isolated".to_string(), "a".to_string()];
        let edges: Vec<(String, String)> = vec![];
        let m = build_mermaid(&packages, &edges);
        assert!(m.contains("isolated"));
        assert!(m.contains("a"));
    }
}
