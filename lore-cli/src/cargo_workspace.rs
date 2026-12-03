//! Cargo workspace metadata and lib/bin root discovery.
//!
//! Extracted from `scan.rs` to keep Cargo-specific discovery isolated from
//! the core scan orchestration pipeline.

use std::path::{Path, PathBuf};

use crate::call_graph::{metadata_target_defines_crate, CrateMap};

pub(crate) struct CargoLibBinRoots {
    pub(crate) available: bool,
    pub(crate) dirs: Vec<PathBuf>,
    pub(crate) files: Vec<PathBuf>,
    /// Sorted workspace package names (empty when metadata unavailable).
    pub(crate) packages: Vec<String>,
    /// Sorted (from, to) dependency edges among workspace packages.
    pub(crate) package_deps: Vec<(String, String)>,
    /// Cargo-backed file -> crate identity, used by call resolution.
    pub(crate) crate_map: CrateMap,
}

pub(crate) fn cargo_lib_bin_roots(root: &Path) -> CargoLibBinRoots {
    let manifest = root.join("Cargo.toml");
    if !manifest.exists() {
        return CargoLibBinRoots {
            available: false,
            dirs: Vec::new(),
            files: Vec::new(),
            packages: Vec::new(),
            package_deps: Vec::new(),
            crate_map: CrateMap::path_only(),
        };
    }
    let manifest_str = match manifest.to_str() {
        Some(s) => s,
        None => {
            eprintln!("warn: cargo metadata unavailable; falling back to path walk");
            return CargoLibBinRoots {
                available: false,
                dirs: Vec::new(),
                files: Vec::new(),
                packages: Vec::new(),
                package_deps: Vec::new(),
                crate_map: CrateMap::path_only(),
            };
        }
    };
    let output = match std::process::Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
            manifest_str,
        ])
        .output()
    {
        Ok(o) => o,
        Err(_) => {
            eprintln!("warn: cargo metadata unavailable; falling back to path walk");
            return CargoLibBinRoots {
                available: false,
                dirs: Vec::new(),
                files: Vec::new(),
                packages: Vec::new(),
                package_deps: Vec::new(),
                crate_map: CrateMap::path_only(),
            };
        }
    };
    if !output.status.success() {
        eprintln!("warn: cargo metadata unavailable; falling back to path walk");
        return CargoLibBinRoots {
            available: false,
            dirs: Vec::new(),
            files: Vec::new(),
            packages: Vec::new(),
            package_deps: Vec::new(),
            crate_map: CrateMap::path_only(),
        };
    }
    let stdout = String::from_utf8(output.stdout).unwrap_or_default();
    let value: serde_json::Value = match serde_json::from_str(&stdout) {
        Ok(v) => v,
        Err(_) => {
            eprintln!("warn: cargo metadata unavailable; falling back to path walk");
            return CargoLibBinRoots {
                available: false,
                dirs: Vec::new(),
                files: Vec::new(),
                packages: Vec::new(),
                package_deps: Vec::new(),
                crate_map: CrateMap::path_only(),
            };
        }
    };
    let empty: Vec<serde_json::Value> = Vec::new();
    let mut dirs = Vec::new();
    let mut files = Vec::new();

    // Extract workspace member packages and their dependency edges.
    let (packages, package_deps) = parse_metadata_packages(&value);

    // Scan every crate-defining Cargo target, using the same predicate as
    // CrateMap. A proc-macro or custom library target must not be known to the
    // resolver while its source stays outside the default scan.
    if let Some(packages) = value["packages"].as_array() {
        for pkg in packages {
            if let Some(targets) = pkg["targets"].as_array() {
                for tgt in targets {
                    let kind_arr = tgt["kind"].as_array().unwrap_or(&empty);
                    let kinds: Vec<&str> = kind_arr.iter().filter_map(|k| k.as_str()).collect();
                    if !metadata_target_defines_crate(&kinds) {
                        continue;
                    }
                    if let Some(src_path) = tgt["src_path"].as_str() {
                        let src_path = PathBuf::from(src_path);
                        if src_path.is_file() {
                            files.push(src_path.clone());
                            if let Some(parent) = src_path.parent() {
                                dirs.push(parent.to_path_buf());
                            }
                        } else if src_path.is_dir() {
                            dirs.push(src_path);
                        }
                    }
                }
            }
        }
    }

    // `cargo metadata` reports absolute `src_path` values. Stripping a
    // relative identity root such as `--root .` silently yielded no crate
    // refs, so the same file was `cargo_metadata` with an absolute root and
    // `path_fallback` with `.`. Use the absolute counterpart only for path
    // stripping; UnitId identity still uses the caller's exact root spelling.
    let abs_root = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(root))
            .unwrap_or_else(|_| root.to_path_buf())
    };
    let crate_map = CrateMap::from_metadata(&value, &abs_root);
    CargoLibBinRoots {
        available: true,
        dirs,
        files,
        packages,
        package_deps,
        crate_map,
    }
}

/// Parse workspace package names and dependency edges from cargo metadata JSON.
/// Returns (sorted package names, sorted (from, to) edges).
/// Used by cargo_lib_bin_roots and unit tests.
pub(crate) fn parse_metadata_packages(
    value: &serde_json::Value,
) -> (Vec<String>, Vec<(String, String)>) {
    let workspace_member_ids: std::collections::HashSet<String> = value["workspace_members"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let mut member_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut member_pkgs: Vec<&serde_json::Value> = Vec::new();

    if let Some(packages) = value["packages"].as_array() {
        for pkg in packages {
            let is_member = if workspace_member_ids.is_empty() {
                true
            } else {
                pkg["id"]
                    .as_str()
                    .is_some_and(|id| workspace_member_ids.contains(id))
            };
            if is_member {
                if let Some(name) = pkg["name"].as_str() {
                    member_names.insert(name.to_string());
                    member_pkgs.push(pkg);
                }
            }
        }
    }

    let mut package_deps: Vec<(String, String)> = Vec::new();
    for pkg in &member_pkgs {
        let from_name = match pkg["name"].as_str() {
            Some(n) => n.to_string(),
            None => continue,
        };
        if let Some(deps) = pkg["dependencies"].as_array() {
            for dep in deps {
                if let Some(dep_name) = dep["name"].as_str() {
                    if member_names.contains(dep_name) {
                        package_deps.push((from_name.clone(), dep_name.to_string()));
                    }
                }
            }
        }
    }

    package_deps.sort();
    package_deps.dedup();

    let packages: Vec<String> = member_names.into_iter().collect();
    (packages, package_deps)
}
