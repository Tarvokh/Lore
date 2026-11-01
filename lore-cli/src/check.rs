use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CliError;
use crate::rules::evaluate_rules_with_config;
use crate::scan::run_scan;
use crate::structure::run_structure;
use crate::graph::run_graph;

/// Discover the project root by walking up from `start` looking for Cargo.toml.
pub(crate) fn discover_root(start: &Path) -> PathBuf {
    let mut current = if start.is_file() {
        start.parent().unwrap_or(start).to_path_buf()
    } else {
        start.to_path_buf()
    };
    for _ in 0..64 {
        if current.join("Cargo.toml").is_file() {
            return current;
        }
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => break,
        }
    }
    // Fallback: starting directory.
    if start.is_file() {
        start.parent().unwrap_or(start).to_path_buf()
    } else {
        start.to_path_buf()
    }
}

pub(crate) fn run_check(
    path: &Path,
    root_opt: Option<&Path>,
    json: bool,
    verbose: bool,
    all_rs: bool,
    no_structure: bool,
    no_graph: bool,
    out: Option<&Path>,
    config: Option<&Path>,
) -> Result<i32, CliError> {
    // Discover root if not provided.
    let root = match root_opt {
        Some(r) => r.to_path_buf(),
        None => discover_root(path),
    };

    let scan_path_str = path.to_string_lossy().to_string();
    let root_str = root.to_string_lossy().to_string();

    if !path.exists() {
        return Err(CliError::PathNotFound(scan_path_str));
    }

    // Determine scan output path.
    let scan_out = match out {
        Some(p) => p.to_path_buf(),
        None => std::env::temp_dir().join("lore-check-scan.json"),
    };

    // Text preamble.
    if !json {
        println!("LORE check");
        println!("path: {}", scan_path_str);
        println!("root: {}", root_str);
    }

    // Run scan. In verbose mode, print full scan text; otherwise silent (json to file).
    let scan_json_flag = json || !verbose;
    run_scan(path, Some(&root), scan_json_flag, false, 0, Some(&scan_out), all_rs)?;

    // Resolve config path: --config > scan JSON root > cwd walk.
    let resolved_config = if let Some(cp) = config {
        Some(cp.to_path_buf())
    } else {
        crate::rules::resolve_config_path(&scan_out, None)
    };

    // Run rules (evaluate without printing for JSON mode).
    let (rules_code, failures) = evaluate_rules_with_config(&scan_out, resolved_config.as_deref())?;

    // Read scan JSON for package data check.
    let scan_text = fs::read_to_string(&scan_out)?;
    let scan_value: serde_json::Value = serde_json::from_str(&scan_text)
        .map_err(|e| CliError::Json(scan_out.to_string_lossy().to_string(), e.to_string()))?;
    let has_pkg_data = scan_value.get("packages").is_some()
        || scan_value.get("package_dependency_edges").is_some();

    if !json {
        match &resolved_config {
            Some(p) => println!("config: {}", p.display()),
            None => println!("config: (embedded defaults)"),
        }
        if rules_code == 0 {
            println!("rules: ok");
        } else if rules_code == 2 {
            eprintln!("rules: no package data in snapshot");
        } else {
            for (rule, detail) in &failures {
                println!("FAIL {}: {}", rule, detail);
            }
        }
    }

    // Structure (unless --no-structure). Only in verbose mode by default.
    if !no_structure && !json && verbose {
        run_structure(&scan_out, false)?;
    }

    // Graph (unless --no-graph), only if package data present. Only in verbose mode by default.
    if !no_graph && !json && verbose {
        if has_pkg_data {
            run_graph(&scan_out, false)?;
        } else {
            eprintln!("graph: no package data in snapshot");
        }
    }

    // JSON summary.
    if json {
        let out = serde_json::json!({
            "ok": rules_code == 0,
            "root": root_str,
            "path": scan_path_str,
            "rules_exit": rules_code,
            "config": resolved_config.as_ref().map(|p| p.to_string_lossy().to_string()),
            "scan_out": scan_out.to_string_lossy().to_string(),
            "failures": failures.iter().map(|(r,d)| serde_json::json!({"rule":r,"detail":d})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string(&out)
            .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?);
    }

    Ok(rules_code)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn discover_root_finds_cargo_toml() {
        let tmp = std::env::temp_dir().join("lore_test_discover");
        let _ = fs::remove_dir_all(&tmp);
        let nested = tmp.join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        fs::write(tmp.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();

        // Nested path finds ancestor.
        assert_eq!(discover_root(&nested), tmp);

        // File under package finds parent dir's Cargo.toml.
        let file = nested.join("main.rs");
        fs::write(&file, "fn main(){}").unwrap();
        assert_eq!(discover_root(&file), tmp);

        // No Cargo.toml → fallback to start dir.
        let no_cargo = std::env::temp_dir().join("lore_test_nocargo");
        let _ = fs::remove_dir_all(&no_cargo);
        fs::create_dir_all(&no_cargo).unwrap();
        assert_eq!(discover_root(&no_cargo), no_cargo);

        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::remove_dir_all(&no_cargo);
    }
}
