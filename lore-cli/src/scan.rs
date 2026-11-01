use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::CliError;
use crate::json_units::{JsonOutput, JsonHotspot, JsonUnit};
use lore_ir::{canonicalize_relative, ArchitectureGraph, ContentHash, UnitKind};
use lore_parser::{Parser, RustParser};
use serde_json;
use walkdir::WalkDir;

pub(crate) fn run_scan(
    scan_path: &Path,
    root_opt: Option<&Path>,
    json: bool,
    verbose: bool,
    max_hotspots: usize,
    out: Option<&Path>,
    all_rs: bool,
) -> Result<(), CliError> {
    let shown = scan_path.to_string_lossy().to_string();
    let meta = fs::metadata(scan_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CliError::PathNotFound(shown.clone())
        } else {
            CliError::Io(err)
        }
    })?;

    let (identity_root, root_display) = resolve_root(scan_path, meta.is_dir(), root_opt)?;

    // Always try cargo metadata when scanning a directory, regardless of
    // all_rs (which only controls file filtering, not metadata availability).
    let cargo_metadata_result = if meta.is_dir() {
        cargo_lib_bin_roots(&identity_root)
    } else {
        CargoLibBinRoots {
            available: false,
            dirs: Vec::new(),
            files: Vec::new(),
            packages: Vec::new(),
            package_deps: Vec::new(),
        }
    };
    let cargo_metadata_available = cargo_metadata_result.available;
    let packages = cargo_metadata_result.packages.clone();
    let package_deps = cargo_metadata_result.package_deps.clone();
    let meta_roots = cargo_metadata_result;

    let candidates: Vec<PathBuf> = if meta.is_dir() {
        collect_rs_files(scan_path)
    } else {
        vec![scan_path.to_path_buf()]
    };

    // candidates_considered = walked .rs files after skipping target/ and .git/ directories, before file_allowed filter.
    let candidates_considered = candidates.len();

    let mut skipped_files: Vec<String> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();

    for file in &candidates {
        let abs_file = if file.is_absolute() {
            file.clone()
        } else {
            std::env::current_dir()
                .map(|d| d.join(file))
                .unwrap_or_else(|_| file.clone())
        };
        let rel = identity_path(&identity_root, file.as_path())
            .unwrap_or_else(|_| file.to_string_lossy().to_string());
        if file_allowed(&rel, &abs_file, all_rs, &meta_roots) {
            files.push(file.clone());
        } else {
            skipped_files.push(rel);
        }
    }
    skipped_files.sort();
    let files_skipped = skipped_files.len();

    if files.is_empty() {
        eprintln!("warn: no .rs files found in the specified path");
    }

    let parser = RustParser::new();
    let mut graph = ArchitectureGraph::new();
    let mut files_seen: usize = 0;
    let mut files_failed: usize = 0;
    let mut files_partial: usize = 0;
    let mut reasons_total: usize = 0;
    let mut partial_files: Vec<String> = Vec::new();
    let mut unsafe_items: u32 = 0;

    for file in &files {
        files_seen += 1;
        let rel_path = match identity_path(&identity_root, file) {
            Ok(rel_path) => rel_path,
            Err(err) => {
                eprintln!(
                    "warn: skip {}: {err}",
                    file.to_string_lossy()
                );
                files_failed += 1;
                continue;
            }
        };

        let source = match fs::read_to_string(file) {
            Ok(source) => source,
            Err(err) => {
                eprintln!("warn: skip {rel_path}: {err}");
                files_failed += 1;
                continue;
            }
        };
        let parsed = match parser.parse(&rel_path, &source) {
            Ok(parsed) => parsed,
            Err(err) => {
                eprintln!("warn: skip {rel_path}: {err}");
                files_failed += 1;
                continue;
            }
        };
        if parsed.partial {
            files_partial += 1;
            partial_files.push(rel_path.clone());
        }

        for unit in parsed.units {
            reasons_total += unit.reasons.len();
            graph.add_unit(unit);
        }
        for edge in parsed.edges {
            match graph.add_edge(edge.from.clone(), edge.to.clone(), edge.kind) {
                Ok(_) => {}
                Err(err) => eprintln!("warn: skip {rel_path}: {err}"),
            }
        }
        unsafe_items += parsed.unsafe_count;
    }

    let contains_edges = graph.edges().into_iter().filter(|e| e.kind == lore_ir::EdgeKind::Contains).count();
    let implements_edges = graph.edges().into_iter().filter(|e| e.kind == lore_ir::EdgeKind::Implements).count();
    let total_edges = graph.edge_count();
    let other_edges = total_edges - contains_edges - implements_edges;

    partial_files.sort();

    let hotspot_units = if max_hotspots == 0 || graph.unit_count() == 0 {
        Vec::new()
    } else {
        let take = max_hotspots;
        let candidates = graph.hotspots(take.saturating_mul(4).max(16));
        candidates
            .into_iter()
            .filter(|u| !is_test_noise(u.kind, &u.name, &u.file_path))
            .take(take)
            .cloned()
            .collect::<Vec<_>>()
    };

    let constitution_digest = {
        let cfg_path = crate::rules::discover_lore_toml_from(&identity_root);
        let cfg_text = match &cfg_path {
            Some(p) => fs::read_to_string(p).map_err(|e| CliError::Io(e))?,
            None => String::new(),
        };
        ContentHash::from_content(&cfg_text).as_str().to_string()
    };

    if json || out.is_some() {
        let hotspots_json: Vec<JsonHotspot> = hotspot_units
            .iter()
            .enumerate()
            .map(|(idx, unit)| {
                let score = graph.hotness(&unit.id).unwrap_or(0.0);
                let hotness = ((score as f64) * 100.0).round() / 100.0;
                let why = unit
                    .primary_reason()
                    .map(|r| oneline_why(&r.text))
                    .unwrap_or_else(|| "(no reason yet)".to_string());
                JsonHotspot {
                    rank: idx + 1,
                    name: unit.name.clone(),
                    kind: unit.kind.to_string(),
                    file_path: unit.file_path.clone(),
                    hotness,
                    why,
                }
            })
            .collect();
        let mut units_list: Vec<JsonUnit> = graph.units().map(|u| JsonUnit {
            id: u.id.as_str().to_string(),
            kind: u.kind.to_string(),
            name: u.name.clone(),
            file_path: u.file_path.clone(),
            content_hash: u.content_hash.as_str().to_string(),
        }).collect();
        units_list.sort_by(|a, b| a.id.cmp(&b.id));
        let json_output = JsonOutput {
            schema_version: 1,
            path: shown.clone(),
            root: root_display.clone(),
            files: files_seen,
            files_failed,
            files_partial,
            files_skipped,
            skipped_files,

            candidates_considered,
            lore_version: env!("CARGO_PKG_VERSION").to_string(),
            lore_parser_version: lore_parser::VERSION.to_string(),
            all_rs,
            cargo_metadata_available,
            packages: packages.clone(),
            package_dependency_edges: package_deps
                .iter()
                .map(|(f, t)| serde_json::json!({"from": f, "to": t}))
                .collect(),
            package_dependency_edge_count: package_deps.len(),
            unit_count: graph.unit_count(),
            edges: total_edges,
            reasons: reasons_total,
            hotspots: hotspots_json,
            partial_files: partial_files.clone(),
            unsafe_items,
            contains_edges,
            implements_edges,
            other_edges,
            units: units_list,
            constitution_digest: constitution_digest.clone(),
            constitution_version: 1,
        };
        let json_str = serde_json::to_string(&json_output)
            .map_err(|e| CliError::Json(shown.clone(), e.to_string()))?;
        if let Some(out_path) = out {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| CliError::Io(e))?;
            }
            fs::write(out_path, json_str).map_err(|e| CliError::Io(e))?;
        } else {
            println!("{}", json_str);
        }
        if json {
            return Ok(());
        }
    }

    for p in &partial_files {
        eprintln!("warn: partial parse: {p}");
    }

    if !verbose {
        // Quiet single-line summary.
        println!(
            "lore scan root={} files={} units={} packages={} -> {}",
            root_display,
            files_seen,
            graph.unit_count(),
            packages.len(),
            out.map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|| "(stdout)".to_string())
        );
        return Ok(());
    }

    println!("LORE scan");
    println!("path: {shown}");
    println!("root: {root_display}");
    println!("files: {files_seen}");
    println!("files_failed: {files_failed}");
    println!("files_partial: {files_partial}");
    println!("files_skipped: {files_skipped}");
    println!("lore_version: {}", env!("CARGO_PKG_VERSION"));
    println!("lore_parser_version: {}", lore_parser::VERSION);
    println!("all_rs: {all_rs}");
    println!("cargo_metadata_available: {cargo_metadata_available}");
    println!("packages: {}", packages.len());
    println!("package_dependency_edges: {}", package_deps.len());
    if package_deps.len() <= 20 {
        for (f, t) in &package_deps {
            println!("  {} -> {}", f, t);
        }
    }
    println!("units: {}", graph.unit_count());
    println!("edges: {}", total_edges);
    println!("reasons: {reasons_total}");
    println!("unsafe_items: {unsafe_items}");
    println!("contains_edges: {contains_edges}");
    println!("implements_edges: {implements_edges}");
    println!("other_edges: {other_edges}");

    if graph.unit_count() == 0 {
        println!("No semantic units found.");
        return Ok(());
    }
    if max_hotspots == 0 {
        return Ok(());
    }
    println!();
    println!("hotspots:");
    if hotspot_units.is_empty() {
        println!("  (none)");
    } else {
        for (index, unit) in hotspot_units.iter().enumerate() {
            let score = graph.hotness(&unit.id).unwrap_or(0.0);
            let why = unit
                .primary_reason()
                .map(|reason| oneline_why(&reason.text))
                .unwrap_or_else(|| "(no reason yet)".to_string());
            println!(
                "  {}. {} {} ({}) hotness={score:.2}",
                index + 1,
                unit.kind,
                unit.name,
                unit.file_path
            );
            println!("     why: {why}");
        }
    }
    Ok(())
}

pub(crate) fn collect_rs_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let walker = WalkDir::new(dir).into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.file_type().is_dir() {
            let name = entry.file_name().to_string_lossy();
            if is_skip_dir_name(&name) || name.starts_with('.') {
                return false;
            }
        }
        true
    });
    for entry in walker {
        let Ok(entry) = entry else { continue };
        if entry.file_type().is_file() && entry.path().extension().is_some_and(|ext| ext == "rs") {
            out.push(entry.path().to_path_buf());
        }
    }
    out.sort();
    out
}

pub(crate) fn is_skip_dir_name(name: &str) -> bool {
    name == "target" || name == ".git"
}

pub(crate) fn is_tests_rel(rel: &str) -> bool {
    let rel = rel.replace('\\', "/");
    rel == "tests.rs"
        || rel == "test.rs"
        || rel.starts_with("tests/")
        || rel.contains("/tests/")
        || rel.ends_with("/tests.rs")
        || rel.ends_with("/test.rs")
}


pub(crate) struct CargoLibBinRoots {
    available: bool,
    dirs: Vec<PathBuf>,
    files: Vec<PathBuf>,
    /// Sorted workspace package names (empty when metadata unavailable).
    packages: Vec<String>,
    /// Sorted (from, to) dependency edges among workspace packages.
    package_deps: Vec<(String, String)>,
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
            };
        }
    };
    let output = match std::process::Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps", "--manifest-path", manifest_str])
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
            };
        }
    };
    let empty: Vec<serde_json::Value> = Vec::new();
    let mut dirs = Vec::new();
    let mut files = Vec::new();

    // Extract workspace member packages and their dependency edges.
    let (packages, package_deps) = parse_metadata_packages(&value);

    // Extract lib/bin targets (existing behavior).
    if let Some(packages) = value["packages"].as_array() {
        for pkg in packages {
            if let Some(targets) = pkg["targets"].as_array() {
                for tgt in targets {
                    let kind_arr = tgt["kind"].as_array().unwrap_or(&empty);
                    let is_lib_or_bin = kind_arr.iter().any(|k| k.as_str() == Some("lib") || k.as_str() == Some("bin"));
                    if !is_lib_or_bin {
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

    CargoLibBinRoots {
        available: true,
        dirs,
        files,
        packages,
        package_deps,
    }
}

/// Parse workspace package names and dependency edges from cargo metadata JSON.
/// Returns (sorted package names, sorted (from, to) edges).
/// Used by cargo_lib_bin_roots and unit tests.
pub(crate) fn parse_metadata_packages(value: &serde_json::Value) -> (Vec<String>, Vec<(String, String)>) {
    let workspace_member_ids: std::collections::HashSet<String> = value["workspace_members"]
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();

    let mut member_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut member_pkgs: Vec<&serde_json::Value> = Vec::new();

    if let Some(packages) = value["packages"].as_array() {
        for pkg in packages {
            let is_member = if workspace_member_ids.is_empty() {
                true
            } else {
                pkg["id"].as_str().map_or(false, |id| workspace_member_ids.contains(id))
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

/// Extract package dependency edges from a scan JSON text.
/// Returns None if the field is missing or null.

pub(crate) fn is_under(prefix: &Path, file: &Path) -> bool {
    file.starts_with(prefix)
}

pub(crate) fn file_allowed(rel: &str, file: &Path, all_rs: bool, meta: &CargoLibBinRoots) -> bool {
    let components: Vec<_> = file.components().collect();
    for comp in &components {
        if let std::path::Component::Normal(name) = comp {
            if is_skip_dir_name(&name.to_string_lossy()) {
                return false;
            }
        }
    }
    if all_rs {
        return true;
    }
    if is_tests_rel(rel) {
        return false;
    }
    if meta.available {
        meta.files.iter().any(|f| file == f.as_path())
            || meta.dirs.iter().any(|d| is_under(d, file))
    } else {
        true
    }
}

/// Resolve the identity root all UnitIds are relative to.
///
/// - `--root` wins when present (used exactly as typed, never canonicalized).
/// - Otherwise walk upward from the scan path (or its parent directory when
///   PATH is a file) looking for a directory containing `.git`.
/// - Otherwise fail: without a root no stable identity is possible.
pub(crate) fn resolve_root(
    scan_path: &Path,
    scan_is_dir: bool,
    root_opt: Option<&Path>,
) -> Result<(PathBuf, String), CliError> {
    if let Some(root) = root_opt {
        let display = root.to_string_lossy().to_string();
        if display.trim().is_empty() {
            return Err(CliError::NoIdentityRoot(
                "empty --root; pass a directory such as --root .".to_string(),
            ));
        }
        return Ok((root.to_path_buf(), display));
    }

    let start: PathBuf = if scan_is_dir {
        scan_path.to_path_buf()
    } else {
        match scan_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        }
    };
    let mut current = start;
    for _ in 0..64 {
        if current.join(".git").is_dir() {
            if current.as_os_str().is_empty() {
                return Ok((PathBuf::from("."), ".".to_string()));
            }
            return Ok((current.clone(), current.to_string_lossy().to_string()));
        }
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => break,
        }
    }
    Err(CliError::NoIdentityRoot(format!(
        "could not find a .git directory above {}; pass --root <ROOT>",
        scan_path.to_string_lossy()
    )))
}

/// Stable identity path of `file` relative to `root` (e.g.
/// `"lore-ir/src/types.rs"`), for use as the parse path in
/// [`RustParser::parse`] and therefore inside every [`lore_ir::UnitId`].
///
/// Purely lexical: no `canonicalize`, so absolute on-disk locations and
/// resolved symlinks can never leak into an ID. Fails when the file is
/// not under the root or when `..` would escape above it.
pub(crate) fn identity_path(root: &Path, file: &Path) -> Result<String, CliError> {
    let rel = lexical_relative(root, file)?;
    canonicalize_relative(&rel)
        .map_err(|err| CliError::InvalidPath(format!("{rel}: {err}")))
}

/// Lexical `root -> file` relativization without filesystem access.
/// Computes the string that, once passed through `canonicalize_relative`,
/// yields the stable identity. No `std::fs` is touched — the check is
/// purely on components, so symlinks and absolute on-disk paths never
/// enter the identity.
pub(crate) fn lexical_relative(root: &Path, file: &Path) -> Result<String, CliError> {
    let describe = || {
        format!(
            "file {} is not under root {}",
            file.to_string_lossy(),
            root.to_string_lossy()
        )
    };
    // Normalize separators for the lexical prefix check but do NOT resolve
    // `..` yet — that is `canonicalize_relative`'s job.
    let root_raw = root.to_string_lossy().replace('\\', "/");
    let file_raw = file.to_string_lossy().replace('\\', "/");

    // Reject absolute vs relative mismatch without touching the filesystem.
    let root_abs = root_raw.starts_with('/')
        || (root_raw.len() >= 2
            && root_raw.as_bytes()[0].is_ascii_alphabetic()
            && root_raw.as_bytes()[1] == b':');
    let file_abs = file_raw.starts_with('/')
        || (file_raw.len() >= 2
            && file_raw.as_bytes()[0].is_ascii_alphabetic()
            && file_raw.as_bytes()[1] == b':');
    if root_abs != file_abs {
        return Err(CliError::NotUnderRoot(describe()));
    }

    // Special: root "." (or "./", "" ) means "current directory" — every
    // relative file is under it, identity is the file itself.
    let root_trimmed = root_raw.trim();
    if root_trimmed == "." || root_trimmed == "./" || root_trimmed.is_empty() {
        if file_abs {
            return Err(CliError::NotUnderRoot(describe()));
        }
        // Return the file path verbatim for `canonicalize_relative` to clean.
        // Trim leading "./" so `lexical_relative(".", "./a/b")` -> "a/b".
        let mut rel = file_raw.trim().to_string();
        while let Some(s) = rel.strip_prefix("./") {
            rel = s.to_string();
        }
        if rel.trim().is_empty() || rel == "." {
            return Err(CliError::InvalidPath("empty identity".to_string()));
        }
        return Ok(rel);
    }

    // For a concrete root like "lore-ir" or "lore-ir/src", require that
    // the file path starts with the root as a path prefix (component
    // boundary). Do this lexically on the raw strings, not on resolved
    // stacks, so `..` handling stays in one place.
    let root_norm = {
        let mut r = root_raw.clone();
        // Remove trailing slashes for the prefix test.
        while r.ends_with('/') && r.len() > 1 {
            r.pop();
        }
        // Also strip a single leading "./" for the comparison.
        if let Some(s) = r.strip_prefix("./") {
            s.to_string()
        } else {
            r
        }
    };
    if file_raw == root_norm {
        return Ok(file_raw);
    }
    let prefix = format!("{root_norm}/");
    if let Some(rest) = file_raw.strip_prefix(&prefix) {
        if rest.is_empty() {
            return Ok(file_raw);
        }
        return Ok(rest.to_string());
    }
    // File is not lexically under root as typed. As a fallback, try the
    // component-resolved check to give a better error for `..` escapes that
    // would otherwise look like "not under root" — keep the original error
    // kind but let `canonicalize_relative` decide escape vs not-under.
    // For now, report not-under.
    Err(CliError::NotUnderRoot(describe()))
}

pub(crate) fn is_test_noise(kind: UnitKind, name: &str, file_path: &str) -> bool {
    if kind == UnitKind::Module && (name == "tests" || name == "test") {
        return true;
    }
    if file_path.contains("/tests/") || file_path.starts_with("tests/") {
        return true;
    }
    if file_path == "tests.rs"
        || file_path == "test.rs"
        || file_path.ends_with("/tests.rs")
        || file_path.ends_with("/test.rs")
    {
        return true;
    }
    false
}

/// Collapse a reason to one display line: all whitespace runs become a
/// single space, then truncate by Unicode scalar values to 120 chars max
/// (117 + `"..."`). Never slices bytes, so multi-byte chars stay intact.
pub(crate) fn oneline_why(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.trim();
    if flat.chars().count() <= 120 {
        flat.to_string()
    } else {
        let truncated: String = flat.chars().take(117).collect();
        format!("{truncated}...")
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_rel_examples() {
        assert!(!is_tests_rel("src/lib.rs"));
        assert!(is_tests_rel("tests/foo.rs"));
        assert!(is_tests_rel("tests\\foo.rs"));
        assert!(is_tests_rel("crates/x/tests/a.rs"));
        assert!(!is_tests_rel("src/test_utils.rs"));
    }

    #[test]
    fn skip_dir_names() {
        assert!(is_skip_dir_name("target"));
        assert!(is_skip_dir_name(".git"));
        assert!(!is_skip_dir_name("src"));
    }

    #[test]
    fn file_allowed_all_rs_keeps_tests() {
        assert!(file_allowed("tests/foo.rs", &std::path::PathBuf::from("/proj/tests/foo.rs"), true, &CargoLibBinRoots { available: false, dirs: vec![], files: vec![], packages: vec![], package_deps: vec![] }));
    }

    #[test]
    fn file_allowed_default_drops_tests() {
        assert!(!file_allowed("tests/foo.rs", &std::path::PathBuf::from("/proj/tests/foo.rs"), false, &CargoLibBinRoots { available: false, dirs: vec![], files: vec![], packages: vec![], package_deps: vec![] }));
    }

    #[test]
    fn cargo_lib_bin_roots_fallback_when_no_manifest() {
        let meta = cargo_lib_bin_roots(std::path::Path::new("/nonexistent"));
        assert!(!meta.available);
        assert!(meta.dirs.is_empty());
        assert!(meta.files.is_empty());
    }

    #[test]
    fn parse_metadata_packages_two_pkgs_one_dep() {
        let json = r#"{
            "workspace_members": ["a 0.1.0 (path+file:///a)", "b 0.1.0 (path+file:///b)"],
            "packages": [
                {
                    "id": "a 0.1.0 (path+file:///a)",
                    "name": "a",
                    "dependencies": [{"name": "b"}]
                },
                {
                    "id": "b 0.1.0 (path+file:///b)",
                    "name": "b",
                    "dependencies": []
                }
            ]
        }"#;
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        let (pkgs, edges) = parse_metadata_packages(&value);
        assert_eq!(pkgs, vec!["a", "b"]);
        assert_eq!(edges, vec![("a".to_string(), "b".to_string())]);
    }

    #[test]
    fn parse_metadata_packages_empty_no_panic() {
        let json = r#"{"packages": [], "workspace_members": []}"#;
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        let (pkgs, edges) = parse_metadata_packages(&value);
        assert!(pkgs.is_empty());
        assert!(edges.is_empty());

        let json2 = r#"{}"#;
        let value2: serde_json::Value = serde_json::from_str(json2).unwrap();
        let (pkgs2, edges2) = parse_metadata_packages(&value2);
        assert!(pkgs2.is_empty());
        assert!(edges2.is_empty());
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn newlines_become_one_line() {
        let out = oneline_why("Line one.\n\nLine two.\n\tTabbed  and   spaced.");
        assert_eq!(out, "Line one. Line two. Tabbed and spaced.");
        assert!(!out.contains('\n'));
    }

    #[test]
    fn short_text_is_unchanged_except_trimmed() {
        assert_eq!(oneline_why("  just short  "), "just short");
    }

    #[test]
    fn equivalent_spellings_share_one_identity() {
        let root = Path::new(".");
        for spelling in [
            "lore-ir/src/types.rs",
            "./lore-ir/src/types.rs",
            "lore-ir/src/./types.rs",
            "lore-ir/../lore-ir/src/types.rs",
            "lore-ir//src/types.rs",
        ] {
            assert_eq!(
                identity_path(root, Path::new(spelling)).unwrap(),
                "lore-ir/src/types.rs",
                "{spelling}"
            );
        }
    }

    #[test]
    fn absolute_paths_are_rejected() {
        assert!(identity_path(Path::new("."), Path::new("/abs/types.rs")).is_err());
    }
}

#[cfg(test)]
mod identity_tests2 {
    use super::*;
    use std::path::Path;

    #[test]
    fn long_text_is_truncated_to_120_chars() {
        let long = "x".repeat(200);
        let out = oneline_why(&long);
        assert!(out.ends_with("..."));
        assert_eq!(out.chars().count(), 120);
    }

    #[test]
    fn escape_above_root_is_an_error() {
        assert_eq!(
            identity_path(Path::new("."), Path::new("lore-ir/src/../../outside.rs")).unwrap(),
            "outside.rs"
        );
        assert!(identity_path(
            Path::new("lore-ir"),
            Path::new("lore-ir/src/../../../outside.rs")
        )
        .is_err());
        assert!(identity_path(Path::new("."), Path::new("../outside.rs")).is_err());
        assert!(identity_path(Path::new("."), Path::new("..")).is_err());
        assert!(identity_path(Path::new("."), Path::new("a/..")).is_err());
    }

    #[test]
    fn directory_and_file_scans_agree_on_identity() {
        let root = Path::new(".");
        let from_dir = identity_path(root, Path::new("lore-ir/src/types.rs")).unwrap();
        let from_file = identity_path(root, Path::new("./lore-ir/src/types.rs")).unwrap();
        assert_eq!(from_dir, "lore-ir/src/types.rs");
        assert_eq!(from_dir, from_file);
    }

    #[test]
    fn file_equal_to_root_keeps_full_path() {
        assert_eq!(
            identity_path(
                Path::new("lore-ir/src/types.rs"),
                Path::new("lore-ir/src/types.rs")
            )
            .unwrap(),
            "lore-ir/src/types.rs"
        );
    }

    #[test]
    fn is_test_noise_filters_correctly() {
        use lore_ir::UnitKind;
        assert!(is_test_noise(UnitKind::Module, "tests", "src/lib.rs"));
        assert!(!is_test_noise(UnitKind::Function, "foo", "src/lib.rs"));
        assert!(!is_test_noise(
            UnitKind::File,
            "walk.rs",
            "crates/ignore/src/walk.rs"
        ));
        assert!(is_test_noise(
            UnitKind::Function,
            "it_works",
            "src/tests/mod.rs"
        ));
        assert!(is_test_noise(UnitKind::File, "tests.rs", "src/tests.rs"));
        assert!(is_test_noise(UnitKind::Module, "test", "src/lib.rs"));
        assert!(!is_test_noise(UnitKind::File, "defs.rs", "crates/mdbook-core/src/defs.rs"));
        assert!(!is_test_noise(UnitKind::File, "config.rs", "crates/config/src/config.rs"));
    }

    #[test]
    fn max_hotspots_zero_yields_empty() {
        use lore_ir::{ArchitectureGraph, SemanticUnit, UnitKind};
        let mut g = ArchitectureGraph::new();
        g.add_unit(
            SemanticUnit::new(UnitKind::Function, "a.rs", "foo", "fn foo(){}").unwrap(),
        );
        assert!(g.hotspots(0).is_empty());
        let n = 0usize;
        let hs = if n == 0 || g.unit_count() == 0 {
            Vec::new()
        } else {
            g.hotspots(n)
        };
        assert!(hs.is_empty());
    }

    #[test]
    fn max_hotspots_limits_output() {
        use lore_ir::{ArchitectureGraph, SemanticUnit, UnitKind};
        let mut g = ArchitectureGraph::new();
        for name in ["a", "b", "c", "d"] {
            g.add_unit(
                SemanticUnit::new(UnitKind::Function, "a.rs", name, "fn x(){}").unwrap(),
            );
        }
        assert_eq!(g.hotspots(1).len(), 1);
        assert_eq!(g.hotspots(2).len(), 2);
    }

    #[test]
    fn json_hotness_rounds_to_two_decimals() {
        let score: f32 = 12.100000381469727;
        let hotness = ((score as f64) * 100.0).round() / 100.0;
        assert_eq!(hotness, 12.1);
        let s = serde_json::to_string(&serde_json::json!({ "hotness": hotness })).unwrap();
        assert!(s.contains("12.1"));
        assert!(!s.contains("12.100000381469727"));
    }
}

#[cfg(test)]
mod root_relative_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn relative_root_identity_works() {
        // Regression: --root . with relative scan path must not skip all files.
        let root = Path::new(".");
        let rel = identity_path(root, Path::new("src/lib.rs")).unwrap();
        assert_eq!(rel, "src/lib.rs");
    }
}
