use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CliError;

/// Evaluate rules without printing. Returns (exit_code, failures).
/// Resolve config path: --config > scan JSON root/lore.toml > cwd walk > None.
pub(crate) fn resolve_config_path(scan_path: &Path, config_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(cp) = config_path {
        return Some(cp.to_path_buf());
    }
    // Try scan JSON root field.
    if let Ok(text) = fs::read_to_string(scan_path) {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(root) = value.get("root").and_then(|v| v.as_str()) {
                let candidate = std::path::PathBuf::from(root).join("lore.toml");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    discover_lore_toml()
}

pub(crate) fn evaluate_rules_with_config(
    path: &Path,
    config_path: Option<&Path>,
) -> Result<(i32, Vec<(String, String)>), CliError> {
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
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();

    let edges_raw = value.get("package_dependency_edges").and_then(|v| v.as_array());
    let has_package_data = value.get("packages").is_some() || value.get("package_dependency_edges").is_some();

    if !has_package_data {
        return Ok((2, vec![("no_package_data".to_string(), "no package data in snapshot".to_string())]));
    }

    let edges: std::collections::BTreeSet<(String, String)> = edges_raw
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

    let config = if let Some(cp) = config_path {
        match load_package_rules(cp) {
            Ok(c) => c,
            Err(e) => return Err(CliError::Config(cp.to_string_lossy().to_string(), e)),
        }
    } else {
        PackageRulesConfig::default()
    };

    let failures = check_package_rules_with_config(&packages, &edges, &config);
    if failures.is_empty() {
        Ok((0, vec![]))
    } else {
        Ok((1, failures))
    }
}

pub(crate) fn run_rules_with_config(path: &Path, json: bool, config: Option<&Path>, strict_config: bool) -> Result<i32, CliError> {
    let resolved_config = resolve_config_path(path, config);

    let (code, failures) = evaluate_rules_with_config(path, resolved_config.as_deref())?;
    let checked_rules = vec![
        "no_package_cycles",
        "ir_does_not_depend_upward",
        "parser_does_not_depend_on_cli",
    ];

    // Re-read for has_package_data check and package list.
    let text = fs::read_to_string(path)?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?;
    let has_package_data = value.get("packages").is_some() || value.get("package_dependency_edges").is_some();

    let packages: Vec<String> = value
        .get("packages")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();

    // Compute config warnings: forbid endpoints not in packages.
    let config_obj = resolved_config.as_ref().and_then(|cp| load_package_rules(cp).ok());
    let mut config_warnings: Vec<String> = Vec::new();
    if let Some(cfg) = &config_obj {
        let pkg_set: std::collections::BTreeSet<String> = packages.iter().cloned().collect();
        for (from, to) in cfg.forbid_pairs() {
            if !pkg_set.contains(&from) {
                config_warnings.push(format!("unknown package in forbid: {}", from));
            }
            if !pkg_set.contains(&to) {
                config_warnings.push(format!("unknown package in forbid: {}", to));
            }
        }
    }
    config_warnings.sort();
    config_warnings.dedup();

    if !has_package_data {
        if json {
            let out = serde_json::json!({
                "ok": false,
                "failures": [{"rule": "no_package_data", "detail": "no package data in snapshot"}],
                "checked_rules": checked_rules,
                "config": resolved_config.as_ref().map(|p| p.to_string_lossy().to_string()),
                "config_warnings": config_warnings,
            });
            println!("{}", serde_json::to_string(&out)
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?);
        } else {
            eprintln!("rules: no package data in snapshot");
        }
        return Ok(2);
    }

    let strict_fail = strict_config && !config_warnings.is_empty();

    if !json {
        match &resolved_config {
            Some(p) => println!("config: {}", p.display()),
            None => println!("config: (embedded defaults)"),
        }
        for w in &config_warnings {
            eprintln!("warn: {}", w);
        }
        if code == 0 && !strict_fail {
            println!("rules: ok");
        } else {
            for (rule, detail) in &failures {
                println!("FAIL {}: {}", rule, detail);
            }
            if strict_fail {
                for w in &config_warnings {
                    println!("FAIL strict_config: {}", w);
                }
            }
        }
    } else {
        let mut failures_json = failures.iter().map(|(r,d)| serde_json::json!({"rule":r,"detail":d})).collect::<Vec<_>>();
        if strict_fail {
            for w in &config_warnings {
                failures_json.push(serde_json::json!({"rule": "strict_config", "detail": w}));
            }
        }
        let out = serde_json::json!({
            "ok": code == 0 && !strict_fail,
            "config": resolved_config.as_ref().map(|p| p.to_string_lossy().to_string()),
            "config_warnings": config_warnings,
            "failures": failures_json,
            "checked_rules": checked_rules,
        });
        println!("{}", serde_json::to_string(&out)
            .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?);
    }

    if strict_fail {
        Ok(1)
    } else {
        Ok(code)
    }
}

/// Sanitize a package name for use as a Mermaid node ID.

pub(crate) fn find_cycle(edges: &std::collections::BTreeSet<(String, String)>) -> Option<Vec<String>> {
    // Build adjacency list sorted.
    let mut nodes: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (f, t) in edges {
        nodes.insert(f.clone());
        nodes.insert(t.clone());
    }
    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (f, t) in edges {
        adj.entry(f.clone()).or_default().push(t.clone());
    }
    for v in adj.values_mut() {
        v.sort();
        v.dedup();
    }

    // DFS with path tracking.
    #[derive(Clone, Copy, PartialEq)]
    enum Color {
        White,
        Gray,
        Black,
    }
    let mut color: BTreeMap<String, Color> = nodes.iter().map(|n| (n.clone(), Color::White)).collect();
    let mut parent: BTreeMap<String, Option<String>> = BTreeMap::new();

    // Iterative DFS to avoid stack overflow on large graphs.
    for start in nodes.iter() {
        if color[start] != Color::White {
            continue;
        }
        // Stack of (node, child_index)
        let mut stack: Vec<(String, usize)> = vec![(start.clone(), 0)];
        color.insert(start.clone(), Color::Gray);
        parent.insert(start.clone(), None);

        while let Some((node, idx)) = stack.last().cloned() {
            let children = adj.get(&node).cloned().unwrap_or_default();
            if idx < children.len() {
                // Advance child index.
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                let child = &children[idx];
                match color.get(child).copied().unwrap_or(Color::White) {
                    Color::White => {
                        color.insert(child.clone(), Color::Gray);
                        parent.insert(child.clone(), Some(node.clone()));
                        stack.push((child.clone(), 0));
                    }
                    Color::Gray => {
                        // Found a cycle: reconstruct from child to node.
                        let mut path = vec![child.clone()];
                        let mut cur = node.clone();
                        while cur != *child {
                            path.push(cur.clone());
                            cur = parent.get(&cur).cloned().flatten().unwrap_or_else(|| child.clone());
                            if cur == *child {
                                break;
                            }
                        }
                        path.push(child.clone());
                        path.reverse();
                        return Some(path);
                    }
                    Color::Black => {}
                }
            } else {
                stack.pop();
                color.insert(node, Color::Black);
            }
        }
    }
    None
}

/// Check package layer rules. Returns list of (rule_name, detail) failures.
/// Package rules configuration loaded from lore.toml or defaults.
#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct PackageRulesConfig {
    #[serde(default = "default_true")]
    pub deny_cycles: bool,
    #[serde(default)]
    pub forbid: Vec<Vec<String>>,
}

fn default_true() -> bool {
    true
}

impl Default for PackageRulesConfig {
    fn default() -> Self {
        Self {
            deny_cycles: true,
            forbid: vec![
                vec!["lore-ir".to_string(), "lore-cli".to_string()],
                vec!["lore-ir".to_string(), "lore-parser".to_string()],
                vec!["lore-parser".to_string(), "lore-cli".to_string()],
            ],
        }
    }
}

impl PackageRulesConfig {
    /// Convert forbid (Vec<Vec<String>>) to (String, String) pairs.
    pub fn forbid_pairs(&self) -> Vec<(String, String)> {
        self.forbid
            .iter()
            .filter_map(|v| {
                if v.len() >= 2 {
                    Some((v[0].clone(), v[1].clone()))
                } else {
                    None
                }
            })
            .collect()
    }
}

/// Wrapper for toml deserialization.
#[derive(Debug, serde::Deserialize)]
struct LoreToml {
    #[serde(default)]
    package_rules: PackageRulesConfig,
}

/// Load package rules from a lore.toml file.
/// Returns Err with message if file can't be read or parsed.
pub(crate) fn load_package_rules(path: &std::path::Path) -> Result<PackageRulesConfig, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    let parsed: LoreToml = toml::from_str(&text).map_err(|e| format!("invalid toml in {}: {}", path.display(), e))?;
    Ok(parsed.package_rules)
}

/// Discover lore.toml: walk up from cwd.
pub(crate) fn discover_lore_toml() -> Option<std::path::PathBuf> {
    let current = std::env::current_dir().ok()?;
    discover_lore_toml_from(&current)
}

pub(crate) fn discover_lore_toml_from(start: &Path) -> Option<std::path::PathBuf> {
    let mut current = start.to_path_buf();
    for _ in 0..64 {
        let candidate = current.join("lore.toml");
        if candidate.is_file() {
            return Some(candidate);
        }
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => break,
        }
    }
    None
}

fn check_package_rules_with_config(
    _packages: &[String],
    edges: &std::collections::BTreeSet<(String, String)>,
    config: &PackageRulesConfig,
) -> Vec<(String, String)> {
    let mut failures = Vec::new();

    // no_package_cycles
    if config.deny_cycles {
        if let Some(cycle) = find_cycle(edges) {
            failures.push((
                "no_package_cycles".to_string(),
                format!("cycle: {}", cycle.join(" -> ")),
            ));
        }
    }

    // forbid pairs
    for (from, to) in config.forbid_pairs() {
        if edges.contains(&(from.clone(), to.clone())) {
            let rule = match (from.as_str(), to.as_str()) {
                ("lore-ir", "lore-cli") | ("lore-ir", "lore-parser") => "ir_does_not_depend_upward",
                ("lore-parser", "lore-cli") => "parser_does_not_depend_on_cli",
                _ => "forbid",
            };
            failures.push((
                rule.to_string(),
                format!("{} -> {}", from, to),
            ));
        }
    }

    failures
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn find_cycle_detects_triangle() {
        let mut edges = BTreeSet::new();
        edges.insert(("A".to_string(), "B".to_string()));
        edges.insert(("B".to_string(), "C".to_string()));
        edges.insert(("C".to_string(), "A".to_string()));
        let cycle = find_cycle(&edges);
        assert!(cycle.is_some());
        let c = cycle.unwrap();
        assert_eq!(c.first(), c.last());
    }

    #[test]
    fn find_cycle_none_for_dag() {
        let mut edges = BTreeSet::new();
        edges.insert(("A".to_string(), "B".to_string()));
        edges.insert(("B".to_string(), "C".to_string()));
        assert!(find_cycle(&edges).is_none());
    }

    #[test]
    fn check_package_rules_lore_ok() {
        let packages = vec!["lore-cli".to_string(), "lore-ir".to_string(), "lore-parser".to_string()];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-cli".to_string(), "lore-ir".to_string()));
        edges.insert(("lore-cli".to_string(), "lore-parser".to_string()));
        edges.insert(("lore-parser".to_string(), "lore-ir".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(failures.is_empty(), "expected no failures, got {:?}", failures);
    }

    #[test]
    fn check_package_rules_ir_upward_fails() {
        let packages = vec!["lore-cli".to_string(), "lore-ir".to_string()];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-ir".to_string(), "lore-cli".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(!failures.is_empty());
        assert!(failures.iter().any(|(r, _)| r == "ir_does_not_depend_upward"));
    }

    #[test]
    fn check_package_rules_parser_to_cli_fails() {
        let packages = vec!["lore-cli".to_string(), "lore-parser".to_string()];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-parser".to_string(), "lore-cli".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(!failures.is_empty());
        assert!(failures.iter().any(|(r, _)| r == "parser_does_not_depend_on_cli"));
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn load_package_rules_from_file() {
        let dir = std::env::temp_dir().join("lore_test_config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lore.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "[package_rules]").unwrap();
        writeln!(f, "deny_cycles = true").unwrap();
        writeln!(f, "forbid = [").unwrap();
        writeln!(f, "  [\"a\", \"b\"],").unwrap();
        writeln!(f, "]").unwrap();
        f.flush().unwrap();

        let config = load_package_rules(&path).unwrap();
        assert!(config.deny_cycles);
        assert_eq!(config.forbid_pairs(), vec![("a".to_string(), "b".to_string())]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_package_rules_missing_returns_err() {
        let path = std::path::Path::new("/nonexistent/lore.toml");
        assert!(load_package_rules(path).is_err());
    }

    #[test]
    fn load_package_rules_malformed_returns_err() {
        let dir = std::env::temp_dir().join("lore_test_bad_config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lore.toml");
        std::fs::write(&path, "this is not valid toml [[[[").unwrap();
        assert!(load_package_rules(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_config_matches_lore_policy() {
        let config = PackageRulesConfig::default();
        assert!(config.deny_cycles);
        assert!(config.forbid_pairs().contains(&("lore-ir".to_string(), "lore-cli".to_string())));
        assert!(config.forbid_pairs().contains(&("lore-ir".to_string(), "lore-parser".to_string())));
        assert!(config.forbid_pairs().contains(&("lore-parser".to_string(), "lore-cli".to_string())));
    }
}

#[cfg(test)]
mod config_discovery_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn resolve_config_from_scan_root() {
        let tmp = std::env::temp_dir().join("lore_test_scanroot");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // Create lore.toml in tmp
        let mut f = std::fs::File::create(tmp.join("lore.toml")).unwrap();
        writeln!(f, "[package_rules]").unwrap();
        writeln!(f, "deny_cycles = true").unwrap();
        writeln!(f, "forbid = []").unwrap();
        f.flush().unwrap();

        // Create scan JSON with root field pointing to tmp
        let scan_json = format!(r#"{{"root": "{}", "packages": ["a","b"], "package_dependency_edges": [{{"from":"a","to":"b"}}], "units": []}}"#, tmp.display());
        let scan_path = tmp.join("scan.json");
        std::fs::write(&scan_path, &scan_json).unwrap();

        let resolved = resolve_config_path(&scan_path, None);
        assert_eq!(resolved, Some(tmp.join("lore.toml")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fixture_forbid_exit_1() {
        let tmp = std::env::temp_dir().join("lore_test_forbid");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // Create lore.toml forbidding a->b
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[package_rules]\ndeny_cycles = true\nforbid = [[\"a\", \"b\"]]\n").unwrap();

        // Create scan JSON with edge a->b
        let scan_json = r#"{"packages": ["a","b"], "package_dependency_edges": [{"from":"a","to":"b"}], "units": []}"#;
        let scan_path = tmp.join("scan.json");
        std::fs::write(&scan_path, scan_json).unwrap();

        let (code, failures) = evaluate_rules_with_config(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(code, 1);
        assert!(!failures.is_empty());

        // Empty forbid → exit 0
        std::fs::write(&config_path, "[package_rules]\ndeny_cycles = true\nforbid = []\n").unwrap();
        let (code2, _) = evaluate_rules_with_config(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(code2, 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
