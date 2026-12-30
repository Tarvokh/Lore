use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::CliError;
use crate::graph::run_graph;
use crate::json_units::has_package_data;
use crate::rules::{evaluate_call_graph_policy, evaluate_rules_with_config};
use crate::scan::run_scan;
use crate::structure::run_structure;

/// Fallback root discovery: walk up from `start` looking for Cargo.toml.
/// Used only when no `.git` root can be found, so `check` and `scan` agree
/// on the same identity root for normal repositories.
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

/// Unique scratch path for an implicit `check` scan.
fn default_scan_out() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "lore-check-scan-{}-{nanos}-{seq}.json",
        std::process::id()
    ))
}

pub(crate) struct CheckOptions<'a> {
    pub root: Option<&'a Path>,
    pub json: bool,
    pub sarif: bool,
    pub verbose: bool,
    pub all_rs: bool,
    pub no_structure: bool,
    pub no_graph: bool,
    pub out: Option<&'a Path>,
    pub config: Option<&'a Path>,
    pub strict: bool,
    pub cache_dir: Option<&'a Path>,
    pub goos: Option<&'a str>,
    pub goarch: Option<&'a str>,
    pub go_tags: &'a [String],
    pub jobs: Option<usize>,
}

pub(crate) fn run_check(path: &Path, opts: &CheckOptions<'_>) -> Result<i32, CliError> {
    let CheckOptions {
        root: root_opt,
        json,
        sarif,
        verbose,
        all_rs,
        no_structure,
        no_graph,
        out,
        config,
        strict,
        cache_dir,
        goos,
        goarch,
        go_tags,
        jobs,
    } = *opts;
    let machine_output = json || sarif;
    // Discover root if not provided. Use the same `.git`-based rule as
    // `scan`; only fall back to Cargo.toml when there is no git root.
    let root = match root_opt {
        Some(r) => r.to_path_buf(),
        None => match crate::scan::resolve_root(path, path.is_dir(), None) {
            Ok((resolved, _)) => resolved,
            Err(_) => discover_root(path),
        },
    };

    let scan_path_str = path.to_string_lossy().to_string();
    let root_str = root.to_string_lossy().to_string();

    if !path.exists() {
        return Err(CliError::PathNotFound(scan_path_str));
    }

    // Determine scan output path.
    let scan_out = match out {
        Some(p) => p.to_path_buf(),
        None => default_scan_out(),
    };

    // Text preamble.
    if !machine_output {
        println!("LORE check");
        println!("path: {}", scan_path_str);
        println!("root: {}", root_str);
    }

    // Run scan. In verbose mode, print full scan text; otherwise silent (json to file).
    let scan_json_flag = machine_output || !verbose;
    run_scan(
        path,
        &crate::scan::ScanOptions {
            root: Some(&root),
            json: scan_json_flag,
            verbose: false,
            max_hotspots: 0,
            out: Some(&scan_out),
            all_rs,
            memory: None,
            cache_dir,
            goos,
            goarch,
            go_tags,
            jobs,
        },
    )?;

    // Resolve config path: --config > scan JSON root > cwd walk.
    let resolved_config = if let Some(cp) = config {
        Some(cp.to_path_buf())
    } else {
        crate::rules::resolve_config_path(&scan_out, None)
    };

    // Run rules and evidence policy (evaluate without printing for JSON mode).
    let (rules_code, failures) = evaluate_rules_with_config(&scan_out, resolved_config.as_deref())?;
    let policy = evaluate_call_graph_policy(&scan_out, resolved_config.as_deref()).ok();
    let policy_ok = policy.as_ref().is_none_or(|p| p.ok());
    // Read scan JSON for package data check.
    let scan_text = fs::read_to_string(&scan_out)?;
    let scan_value: serde_json::Value = serde_json::from_str(&scan_text)
        .map_err(|e| CliError::Json(scan_out.to_string_lossy().to_string(), e.to_string()))?;
    // `--strict`: code no rule saw is a failure, not a footnote.
    let unseen = scan_value["files_skipped"].as_u64().unwrap_or(0)
        + scan_value["files_partial"].as_u64().unwrap_or(0)
        + scan_value["files_failed"].as_u64().unwrap_or(0);
    let mut failures = failures;
    if strict && unseen > 0 {
        failures.push((
            "strict_coverage".to_string(),
            format!(
                "{} file(s) skipped, {} partially parsed, {} failed; no rule saw that code",
                scan_value["files_skipped"].as_u64().unwrap_or(0),
                scan_value["files_partial"].as_u64().unwrap_or(0),
                scan_value["files_failed"].as_u64().unwrap_or(0)
            ),
        ));
    }
    // Without `cargo metadata` crate roots are guessed from paths and many
    // calls lose their edge; for a Cargo workspace that is unanalysed code too.
    let metadata_missing = root.join("Cargo.toml").is_file()
        && scan_value["cargo_metadata_available"].as_bool() == Some(false);
    if strict && metadata_missing {
        failures.push((
            "strict_coverage".to_string(),
            "cargo metadata unavailable (is cargo on PATH?); crate roots were guessed from paths"
                .to_string(),
        ));
    }
    let unproven: Vec<(String, String)> = failures
        .iter()
        .filter(|(rule, _)| rule == crate::pipes::CAPABILITY_UNPROVEN)
        .cloned()
        .collect();
    failures.retain(|(rule, _)| rule != crate::pipes::CAPABILITY_UNPROVEN);
    let strict_failed = strict && (unseen > 0 || metadata_missing || !unproven.is_empty());
    let exit_code = if rules_code != 0 && rules_code != 2 {
        rules_code
    } else if !policy_ok || strict_failed {
        1
    } else {
        rules_code
    };
    let has_pkg_data = has_package_data(&scan_value);

    if !machine_output {
        match &resolved_config {
            Some(p) => println!("config: {}", p.display()),
            None => println!("config: (embedded defaults)"),
        }
        if rules_code == 0 && failures.is_empty() && unproven.is_empty() {
            println!("rules: ok");
        } else if rules_code == 2 {
            eprintln!("rules: no package data in snapshot");
        }
        for (rule, detail) in &failures {
            println!("FAIL {}: {}", rule, detail);
        }
        for (_, detail) in &unproven {
            println!("UNPROVEN capability {detail}");
        }
        if let Some(p) = &policy {
            if p.ok() {
                println!(
                    "policy: ok (edges_without_basis={}, heuristic_edges={})",
                    p.edges_without_basis.unwrap_or(0),
                    p.heuristic_edges.unwrap_or(0)
                );
            } else {
                for (rule, detail) in &p.failures {
                    println!("FAIL policy {}: {}", rule, detail);
                }
            }
        }
        if let Ok(snap_txt) = fs::read_to_string(&scan_out) {
            if let Ok(snap_val) = serde_json::from_str::<serde_json::Value>(&snap_txt) {
                let files = snap_val["files"].as_u64().unwrap_or(0);
                let proven_calls = snap_val["calls_edges"].as_u64().unwrap_or(0);
                let ext_libs = snap_val["external_calls"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|r| r["library"].as_str())
                            .collect::<std::collections::HashSet<_>>()
                            .len()
                    })
                    .unwrap_or(0);
                let refused = snap_val["call_evidence"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter(|r| r["resolution"].as_str() == Some("refused"))
                            .count()
                    })
                    .unwrap_or(0);
                println!(
                    "trust: files={files} proven_calls={proven_calls} ext_libs={ext_libs} refused={refused}"
                );
                // Files left out of the scan are outside every rule above. Say
                // so next to the verdict instead of only in the snapshot.
                let skipped = snap_val["files_skipped"].as_u64().unwrap_or(0);
                if skipped > 0 {
                    println!(
                        "skipped: {skipped} file(s) not scanned (Go build constraints); rules did not see them. Pass --goos/--goarch/--go-tag to include them."
                    );
                }
            }
        }
        if exit_code == 0 && !unproven.is_empty() {
            println!(
                "result: unproven ({} capability rule(s) not proven to hold; --strict fails on this)",
                unproven.len()
            );
        } else if exit_code == 0 {
            println!("result: ok");
        } else {
            let count = failures.len() + policy.as_ref().map_or(0, |p| p.failures.len());
            println!("result: FAIL ({count} finding(s))");
        }
    }

    // Structure (unless --no-structure). Only in verbose mode by default.
    if !no_structure && !machine_output && verbose {
        run_structure(&scan_out, false)?;
    }

    // Graph (unless --no-graph), only if package data present. Only in verbose mode by default.
    if !no_graph && !machine_output && verbose {
        if has_pkg_data {
            run_graph(&scan_out, false)?;
        } else {
            eprintln!("graph: no package data in snapshot");
        }
    }

    if sarif {
        let policy_failures: Vec<(String, String)> = policy
            .as_ref()
            .map(|p| p.failures.clone())
            .unwrap_or_default();
        let default_uri = resolved_config
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "lore.toml".to_string());
        let out = crate::rules::build_sarif_report(&failures, &policy_failures, &default_uri);
        println!(
            "{}",
            serde_json::to_string(&out)
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?
        );
    } else if json {
        let policy_failures: Vec<serde_json::Value> = policy
            .as_ref()
            .map(|p| {
                p.failures
                    .iter()
                    .map(|(r, d)| serde_json::json!({"rule": r, "detail": d}))
                    .collect()
            })
            .unwrap_or_default();
        let out = serde_json::json!({
            "ok": exit_code == 0,
            "root": root_str,
            "path": scan_path_str,
            "rules_exit": rules_code,
            "policy_ok": policy_ok,
            "config": resolved_config.as_ref().map(|p| p.to_string_lossy().to_string()),
            "scan_out": scan_out.to_string_lossy().to_string(),
            "failures": failures.iter().map(|(r,d)| serde_json::json!({"rule":r,"detail":d})).collect::<Vec<_>>(),
            "policy_failures": policy_failures,
        });
        println!(
            "{}",
            serde_json::to_string(&out)
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?
        );
    }

    // The default snapshot is a temporary file. JSON output names it in
    // `scan_out`, so it is only removed when no machine output refers to it.
    if out.is_none() && !machine_output {
        let _ = fs::remove_file(&scan_out);
    }

    Ok(exit_code)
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

    #[test]
    fn check_and_scan_agree_on_git_root() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_root_agreement_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git")).unwrap();
        let nested = tmp.join("crates").join("inner");
        fs::create_dir_all(&nested).unwrap();
        // A nested Cargo.toml must NOT change the identity root.
        fs::write(nested.join("Cargo.toml"), "[package]\nname = \"inner\"\n").unwrap();
        let source = nested.join("lib.rs");
        fs::write(&source, "pub fn f() {}\n").unwrap();

        let (scan_root, _) = crate::scan::resolve_root(&source, false, None).unwrap();
        assert_eq!(scan_root, tmp);
        let check_root = match crate::scan::resolve_root(&source, false, None) {
            Ok((root, _)) => root,
            Err(_) => discover_root(&source),
        };
        assert_eq!(check_root, scan_root);
        assert_ne!(discover_root(&source), scan_root);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn default_scan_out_is_unique_per_call() {
        let a = default_scan_out();
        let b = default_scan_out();
        assert_ne!(a, b);
        assert!(a
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("lore-check-scan-"));
    }
}
