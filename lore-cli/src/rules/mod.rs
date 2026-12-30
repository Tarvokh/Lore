use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::CliError;
use crate::json_units::has_package_data;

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
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let edges_raw = value
        .get("package_dependency_edges")
        .and_then(|v| v.as_array());

    let (config, path_rules, capability_rules) = if let Some(cp) = config_path {
        match load_lore_toml(cp) {
            Ok(t) => (t.package_rules, t.path_rules, t.capability_rules),
            Err(e) => return Err(CliError::Config(cp.to_string_lossy().to_string(), e)),
        }
    } else {
        (
            PackageRulesConfig::default(),
            PathRulesConfig::default(),
            CapabilityRulesConfig::default(),
        )
    };

    let has_pkg_data = has_package_data(&value);
    let has_non_pkg_rules = !path_rules.forbid.is_empty()
        || !path_rules.forbid_transitive.is_empty()
        || !capability_rules.forbid.is_empty();

    if !has_pkg_data && !has_non_pkg_rules {
        return Ok((
            2,
            vec![(
                "no_package_data".to_string(),
                "no package data in snapshot".to_string(),
            )],
        ));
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

    let mut failures = if has_pkg_data {
        check_package_rules_with_config(&packages, &edges, &config)
    } else {
        Vec::new()
    };
    failures.extend(check_path_rules_with_config(&value, &path_rules));
    failures.extend(check_transitive_path_rules(&value, &path_rules));
    let cap_pairs = capability_rules.forbid_pairs();
    if !cap_pairs.is_empty() {
        let pg = crate::pipes::PipeGraph::from_snapshot(&value);
        failures.extend(pg.check_capability_forbids(&cap_pairs));
    }
    if failures.is_empty() {
        Ok((0, vec![]))
    } else if failures
        .iter()
        .all(|(rule, _)| rule == crate::pipes::CAPABILITY_UNPROVEN)
    {
        // Not proven clean, not proven violated: the caller decides (`--strict`).
        Ok((0, failures))
    } else {
        Ok((1, failures))
    }
}

mod sarif;
pub(crate) use sarif::build_sarif_report;

#[cfg(test)]
pub(crate) fn run_rules_with_config(
    path: &Path,
    json: bool,
    config: Option<&Path>,
    strict_config: bool,
) -> Result<i32, CliError> {
    run_rules_with_options(path, json, false, config, strict_config)
}

pub(crate) fn run_rules_with_options(
    path: &Path,
    json: bool,
    sarif: bool,
    config: Option<&Path>,
    strict_config: bool,
) -> Result<i32, CliError> {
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
    // Both fields must be present *and arrays* (docs/JSON.md). A key that is
    // present but malformed used to let a strict-config warning overwrite the
    // documented exit code 2 with exit 1.
    let has_data = has_package_data(&value);

    let packages: Vec<String> = value
        .get("packages")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    // Compute config warnings: forbid endpoints not in packages.
    // Written `Option<T>`: the `Some(cfg)` pattern below then has a syntactic
    // type fact for `cfg`. Nothing about `.ok()` is modeled by LORE.
    let config_obj: Option<PackageRulesConfig> = resolved_config
        .as_ref()
        .and_then(|cp| load_package_rules(cp).ok());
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

    if !has_data {
        if sarif {
            let out = build_sarif_report(
                &[(
                    "no_package_data".to_string(),
                    "no package data in snapshot".to_string(),
                )],
                &[],
                "lore.toml",
            );
            println!(
                "{}",
                serde_json::to_string(&out).map_err(|e| CliError::Json(
                    path.to_string_lossy().to_string(),
                    e.to_string()
                ))?
            );
        } else if json {
            let out = serde_json::json!({
                "ok": false,
                "failures": [{"rule": "no_package_data", "detail": "no package data in snapshot"}],
                "checked_rules": checked_rules,
                "config": resolved_config.as_ref().map(|p| p.to_string_lossy().to_string()),
                "config_warnings": config_warnings,
            });
            println!(
                "{}",
                serde_json::to_string(&out).map_err(|e| CliError::Json(
                    path.to_string_lossy().to_string(),
                    e.to_string()
                ))?
            );
        } else {
            eprintln!("rules: no package data in snapshot");
        }
        return Ok(2);
    }

    let strict_fail = strict_config && !config_warnings.is_empty();

    if sarif {
        let mut all_failures = failures.clone();
        if strict_fail {
            for w in &config_warnings {
                all_failures.push(("strict_config".to_string(), w.clone()));
            }
        }
        let default_uri = resolved_config
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "lore.toml".to_string());
        let out = build_sarif_report(&all_failures, &[], &default_uri);
        println!(
            "{}",
            serde_json::to_string(&out)
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?
        );
    } else if !json {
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
        let mut failures_json = failures
            .iter()
            .map(|(r, d)| serde_json::json!({"rule":r,"detail":d}))
            .collect::<Vec<_>>();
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
        println!(
            "{}",
            serde_json::to_string(&out)
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?
        );
    }

    if strict_fail {
        Ok(1)
    } else {
        Ok(code)
    }
}

/// Deterministic result of the optional call-graph policy check.
#[derive(Debug)]
pub(crate) struct CallGraphPolicy {
    pub(crate) config: Option<PathBuf>,
    pub(crate) max_heuristic_edges: Option<u64>,
    pub(crate) edges_without_basis: Option<u64>,
    pub(crate) heuristic_edges: Option<u64>,
    pub(crate) failures: Vec<(String, String)>,
    pub(crate) exit_code: i32,
}

impl CallGraphPolicy {
    fn new(config: Option<PathBuf>, max_heuristic_edges: Option<u64>) -> Self {
        Self {
            config,
            max_heuristic_edges,
            edges_without_basis: None,
            heuristic_edges: None,
            failures: Vec::new(),
            exit_code: 0,
        }
    }

    fn fail(&mut self, rule: &str, detail: impl Into<String>, code: i32) {
        self.failures.push((rule.to_string(), detail.into()));
        self.exit_code = self.exit_code.max(code);
    }

    pub(crate) fn ok(&self) -> bool {
        self.failures.is_empty()
    }
}

/// Recompute the two gate-critical counters from the raw evidence table.
///
/// `provenance` in a supplied snapshot is a declaration, not a proof: a caller
/// can write `edges_without_basis: 0` beside a `refused` record whose
/// `edge_added` is true. The scanner derives these counts from `call_evidence`
/// (`scan.rs`), so the policy must derive them too instead of trusting fields.
fn enum_field<'a>(record: &'a Value, field: &str, allowed: &[&str]) -> Option<&'a str> {
    let value = record.get(field)?.as_str()?;
    allowed.contains(&value).then_some(value)
}

fn recompute_provenance(value: &Value) -> Option<(u64, u64, u64, Vec<String>)> {
    let records = value.get("call_evidence")?.as_array()?;
    let mut edges_without_basis = 0u64;
    let mut heuristic_edges = 0u64;
    let mut evidenced_edges = 0u64;
    let mut contradictions = Vec::new();
    for (index, record) in records.iter().enumerate() {
        // Every field the policy reasons over must be present and well typed.
        // Defaulting a missing `fact_link` to "" used to make an unbased edge
        // look based; defaulting a missing `edge_added` to false skipped the
        // record altogether.
        let Some(added) = record.get("edge_added").and_then(Value::as_bool) else {
            contradictions.push(format!(
                "call_evidence[{index}] has missing/non-boolean edge_added"
            ));
            continue;
        };
        let Some(decision) = enum_field(
            record,
            "decision",
            &["edge", "no_candidates", "ambiguous", "recursive"],
        ) else {
            contradictions.push(format!(
                "call_evidence[{index}] has missing/unknown decision"
            ));
            continue;
        };
        let Some(resolution) = enum_field(
            record,
            "resolution",
            &["exact", "inferred", "heuristic", "refused"],
        ) else {
            contradictions.push(format!(
                "call_evidence[{index}] has missing/unknown resolution"
            ));
            continue;
        };
        let Some(link) = enum_field(
            record,
            "fact_link",
            &["literal", "derived_literal", "unique_name", "none"],
        ) else {
            contradictions.push(format!(
                "call_evidence[{index}] has missing/unknown fact_link"
            ));
            continue;
        };
        if resolution == "refused" && decision != "no_candidates" {
            contradictions.push(format!(
                "call_evidence[{index}] is refused but decision={decision}"
            ));
        }
        if !added {
            continue;
        }
        evidenced_edges += 1;
        if decision != "edge" || resolution == "refused" {
            contradictions.push(format!(
                "call_evidence[{index}] has edge_added=true but decision={decision} resolution={resolution}"
            ));
        }
        if resolution == "heuristic" {
            heuristic_edges += 1;
        } else if resolution != "exact" && link == "none" {
            edges_without_basis += 1;
        }
    }
    Some((
        edges_without_basis,
        heuristic_edges,
        evidenced_edges,
        contradictions,
    ))
}

/// Evaluate the evidence policy without printing. The invariant (no edge
/// without a declared basis) is always enforced; the heuristic cap is a
/// repository choice and is active only when configured. Both counters are
/// recomputed from `call_evidence`; declared `provenance` is checked, never
/// trusted.
pub(crate) fn evaluate_call_graph_policy(
    snapshot: &Path,
    config_path: Option<&Path>,
) -> Result<CallGraphPolicy, CliError> {
    let resolved = resolve_config_path(snapshot, config_path);
    let max = match resolved.as_deref() {
        Some(path) => {
            load_call_graph_config(path)
                .map_err(|message| CliError::Config(path.to_string_lossy().to_string(), message))?
                .max_heuristic_edges
        }
        None => None,
    };
    let mut policy = CallGraphPolicy::new(resolved, max);

    let text = fs::read_to_string(snapshot)?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(snapshot.to_string_lossy().to_string(), e.to_string()))?;
    let Some(provenance) = value.get("provenance") else {
        policy.fail(
            "missing_provenance",
            format!("{} has no provenance block", snapshot.display()),
            2,
        );
        return Ok(policy);
    };
    let Some((derived_without_basis, derived_heuristic, derived_evidenced, contradictions)) =
        recompute_provenance(&value)
    else {
        policy.fail(
            "missing_call_evidence",
            format!("{} has no call_evidence array", snapshot.display()),
            2,
        );
        return Ok(policy);
    };
    for contradiction in contradictions {
        policy.fail("invalid_edge_evidence", contradiction, 1);
    }
    // The side table must account for every inserted Calls edge. Several call
    // sites may collapse into one graph edge, so evidence may exceed the graph
    // count, but a larger declared count than evidence is unexplainable.
    if let Some(calls_edges) = value.get("calls_edges").and_then(Value::as_u64) {
        if calls_edges > derived_evidenced {
            policy.fail(
                "unexplained_calls_edge",
                format!(
                    "calls_edges={calls_edges} but only {derived_evidenced} call_evidence records have edge_added=true"
                ),
                1,
            );
        }
    }

    let declared_without_basis = provenance
        .get("edges_without_basis")
        .and_then(Value::as_u64);
    let declared_heuristic = provenance.get("heuristic_edges").and_then(Value::as_u64);
    if declared_without_basis.is_none() || declared_heuristic.is_none() {
        policy.fail(
            "missing_field",
            "provenance.edges_without_basis and provenance.heuristic_edges must be integers",
            2,
        );
    } else if declared_without_basis != Some(derived_without_basis)
        || declared_heuristic != Some(derived_heuristic)
    {
        policy.fail(
            "provenance_mismatch",
            format!(
                "declared edges_without_basis={} heuristic_edges={} but call_evidence implies {} and {}",
                declared_without_basis.unwrap_or_default(),
                declared_heuristic.unwrap_or_default(),
                derived_without_basis,
                derived_heuristic
            ),
            1,
        );
    }

    policy.edges_without_basis = Some(derived_without_basis);
    policy.heuristic_edges = Some(derived_heuristic);
    if derived_without_basis != 0 {
        policy.fail(
            "edge_without_basis",
            format!("{derived_without_basis} inserted edges have no declared basis"),
            1,
        );
    }
    if let (Some(max), Some(actual)) = (policy.max_heuristic_edges, policy.heuristic_edges) {
        if actual > max {
            policy.fail(
                "max_heuristic_edges",
                format!("heuristic_edges={actual} exceeds configured maximum {max}"),
                1,
            );
        }
    }
    Ok(policy)
}

/// `lore policy`: report the evidence contract and any configured heuristic cap.
pub(crate) fn run_policy(
    snapshot: &Path,
    config: Option<&Path>,
    json: bool,
) -> Result<i32, CliError> {
    let policy = evaluate_call_graph_policy(snapshot, config)?;
    if json {
        let failures: Vec<serde_json::Value> = policy
            .failures
            .iter()
            .map(|(rule, detail)| serde_json::json!({"rule": rule, "detail": detail}))
            .collect();
        let out = serde_json::json!({
            "ok": policy.ok(),
            "config": policy.config.as_ref().map(|p| p.to_string_lossy().to_string()),
            "max_heuristic_edges": policy.max_heuristic_edges,
            "edges_without_basis": policy.edges_without_basis,
            "heuristic_edges": policy.heuristic_edges,
            "failures": failures,
        });
        println!(
            "{}",
            serde_json::to_string(&out).map_err(|e| CliError::Json(
                snapshot.to_string_lossy().to_string(),
                e.to_string()
            ))?
        );
    } else {
        match &policy.config {
            Some(path) => println!("policy config: {}", path.display()),
            None => println!("policy config: (embedded defaults; heuristic limit unset)"),
        }
        match policy.max_heuristic_edges {
            Some(max) => println!("max_heuristic_edges={max}"),
            None => println!("max_heuristic_edges=(unset; guesses are visible only)"),
        }
        println!(
            "edges_without_basis={}",
            policy
                .edges_without_basis
                .map_or("?".to_string(), |n| n.to_string())
        );
        println!(
            "heuristic_edges={}",
            policy
                .heuristic_edges
                .map_or("?".to_string(), |n| n.to_string())
        );
        for (rule, detail) in &policy.failures {
            println!("FAIL {rule}: {detail}");
        }
        println!("policy: {}", if policy.ok() { "ok" } else { "failed" });
    }
    Ok(policy.exit_code)
}

/// Find one directed cycle in a package dependency graph, if any.
pub(crate) fn find_cycle(
    edges: &std::collections::BTreeSet<(String, String)>,
) -> Option<Vec<String>> {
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
    let mut color: BTreeMap<String, Color> =
        nodes.iter().map(|n| (n.clone(), Color::White)).collect();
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
                            cur = parent
                                .get(&cur)
                                .cloned()
                                .flatten()
                                .unwrap_or_else(|| child.clone());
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
            forbid: Vec::new(),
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

/// Optional repository policy for the call-graph evidence table.
///
/// `None` means "report, do not enforce": heuristic guesses stay visible in
/// `provenance` but do not fail a gate. Setting the key makes it a hard limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct CallGraphConfig {
    pub(crate) max_heuristic_edges: Option<u64>,
}

/// Optional module/path-level architectural boundary rules.
///
/// Enforces forbidden proven `Calls` edges across normalized file-path prefixes
/// (e.g., `forbid = [["src/domain", "src/infra"]]`), enabling intra-crate
/// boundary governance beyond Cargo's crate-level DAG.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct PathRulesConfig {
    #[serde(default)]
    pub forbid: Vec<Vec<String>>,
    /// Transitive path forbids: `forbid_transitive = [["src/domain", "src/infra"]]`
    /// detects multi-hop leaks (`A -> B -> C`) with shortest witness chain.
    #[serde(default)]
    pub forbid_transitive: Vec<Vec<String>>,
}

/// Optional external capability rules (`[capability_rules]`).
/// Forbids units under a path prefix from reaching an external library directly
/// or transitively (e.g. `forbid = [["lore-ir/", "std::fs"]]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct CapabilityRulesConfig {
    #[serde(default)]
    pub forbid: Vec<Vec<String>>,
}

impl CapabilityRulesConfig {
    pub fn forbid_pairs(&self) -> Vec<(String, String)> {
        self.forbid
            .iter()
            .filter_map(|v| {
                if v.len() >= 2 {
                    Some((
                        v[0].replace('\\', "/").trim_end_matches('/').to_string(),
                        v[1].trim().to_string(),
                    ))
                } else {
                    None
                }
            })
            .collect()
    }
}

impl PathRulesConfig {
    pub fn forbid_pairs(&self) -> Vec<(String, String)> {
        self.forbid
            .iter()
            .filter_map(|v| {
                if v.len() >= 2 {
                    Some((
                        v[0].replace('\\', "/").trim_end_matches('/').to_string(),
                        v[1].replace('\\', "/").trim_end_matches('/').to_string(),
                    ))
                } else {
                    None
                }
            })
            .collect()
    }
}

fn path_matches_prefix(file_path: &str, prefix: &str) -> bool {
    let fp = file_path.replace('\\', "/");
    fp == prefix || fp.starts_with(&format!("{prefix}/"))
}

fn check_path_rules_with_config(value: &Value, config: &PathRulesConfig) -> Vec<(String, String)> {
    let pairs = config.forbid_pairs();
    if pairs.is_empty() {
        return Vec::new();
    }

    let mut units: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    if let Some(arr) = value.get("units").and_then(|v| v.as_array()) {
        for u in arr {
            if let (Some(id), Some(fp), Some(name)) = (
                u.get("id").and_then(|v| v.as_str()),
                u.get("file_path").and_then(|v| v.as_str()),
                u.get("name").and_then(|v| v.as_str()),
            ) {
                units.insert(id, (fp, name));
            }
        }
    }

    let mut violations: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    if let Some(arr) = value.get("call_evidence").and_then(|v| v.as_array()) {
        for row in arr {
            if row.get("decision").and_then(|v| v.as_str()) != Some("edge") {
                continue;
            }
            let (Some(from_id), Some(to_id)) = (
                row.get("from").and_then(|v| v.as_str()),
                row.get("to").and_then(|v| v.as_str()),
            ) else {
                continue;
            };
            let (Some(&(from_file, from_name)), Some(&(to_file, to_name))) =
                (units.get(from_id), units.get(to_id))
            else {
                continue;
            };
            for (from_prefix, to_prefix) in &pairs {
                if path_matches_prefix(from_file, from_prefix)
                    && path_matches_prefix(to_file, to_prefix)
                {
                    violations.insert(format!(
                        "{from_file}::{from_name} -> {to_file}::{to_name} (forbids {from_prefix} -> {to_prefix})"
                    ));
                }
            }
        }
    }

    violations
        .into_iter()
        .map(|msg| ("path_forbid".to_string(), msg))
        .collect()
}

/// Check transitive `[path_rules] forbid_transitive` leaks via BFS over proven
/// `call_evidence` edges, emitting the shortest witness chain per leaking unit.
fn check_transitive_path_rules(
    scan_value: &serde_json::Value,
    config: &PathRulesConfig,
) -> Vec<(String, String)> {
    let pairs: Vec<(String, String)> = config
        .forbid_transitive
        .iter()
        .filter_map(|v| {
            if v.len() >= 2 {
                Some((
                    v[0].replace('\\', "/").trim_end_matches('/').to_string(),
                    v[1].replace('\\', "/").trim_end_matches('/').to_string(),
                ))
            } else {
                None
            }
        })
        .collect();
    if pairs.is_empty() {
        return Vec::new();
    }
    let mut unit_meta: std::collections::BTreeMap<String, (String, String)> =
        std::collections::BTreeMap::new();
    if let Some(units) = scan_value.get("units").and_then(|v| v.as_array()) {
        for u in units {
            if let (Some(id), Some(fp)) = (
                u.get("id").and_then(|v| v.as_str()),
                u.get("file_path").and_then(|v| v.as_str()),
            ) {
                let name = u.get("name").and_then(|v| v.as_str()).unwrap_or("");
                unit_meta.insert(id.to_string(), (fp.replace('\\', "/"), name.to_string()));
            }
        }
    }
    let mut fwd: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    if let Some(ev) = scan_value.get("call_evidence").and_then(|v| v.as_array()) {
        for row in ev {
            if row.get("decision").and_then(|v| v.as_str()) != Some("edge") {
                continue;
            }
            if let (Some(f), Some(t)) = (
                row.get("from").and_then(|v| v.as_str()),
                row.get("to").and_then(|v| v.as_str()),
            ) {
                fwd.entry(f.to_string()).or_default().insert(t.to_string());
            }
        }
    }
    let mut out = std::collections::BTreeSet::new();
    for (from_prefix, to_prefix) in &pairs {
        for (start_id, (start_fp, _)) in &unit_meta {
            if !path_matches_prefix(start_fp, from_prefix) {
                continue;
            }
            let mut visited = std::collections::HashSet::new();
            let mut parent: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            let mut q = std::collections::VecDeque::new();
            visited.insert(start_id.clone());
            q.push_back(start_id.clone());
            while let Some(curr) = q.pop_front() {
                if curr != *start_id {
                    if let Some((fp, _)) = unit_meta.get(&curr) {
                        if path_matches_prefix(fp, to_prefix) {
                            let mut chain = Vec::new();
                            let mut cur = Some(curr.as_str());
                            while let Some(id) = cur {
                                if let Some((cfp, cname)) = unit_meta.get(id) {
                                    chain.push(format!("{cfp}::{cname}"));
                                }
                                cur = parent.get(id).map(|s| s.as_str());
                            }
                            chain.reverse();
                            out.insert(format!(
                                "{} (forbidden transitive path: {} -> {})",
                                chain.join(" -> "),
                                from_prefix,
                                to_prefix
                            ));
                            break;
                        }
                    }
                }
                if let Some(nexts) = fwd.get(&curr) {
                    for nxt in nexts {
                        if visited.insert(nxt.clone()) {
                            parent.insert(nxt.clone(), curr.clone());
                            q.push_back(nxt.clone());
                        }
                    }
                }
            }
        }
    }
    out.into_iter()
        .map(|msg| ("path_forbid_transitive".to_string(), msg))
        .collect()
}

/// Wrapper for toml deserialization. Unknown sections are ignored so older
/// readers and older `lore.toml` files stay compatible.
#[derive(Debug, serde::Deserialize)]
struct LoreToml {
    #[serde(default)]
    package_rules: PackageRulesConfig,
    #[serde(default)]
    path_rules: PathRulesConfig,
    #[serde(default)]
    capability_rules: CapabilityRulesConfig,
    #[serde(default)]
    call_graph: CallGraphConfig,
}

fn load_lore_toml(path: &std::path::Path) -> Result<LoreToml, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    toml::from_str(&text).map_err(|e| format!("invalid toml in {}: {}", path.display(), e))
}

/// Load package rules from a lore.toml file.
/// Returns Err with message if file can't be read or parsed.
pub(crate) fn load_package_rules(path: &std::path::Path) -> Result<PackageRulesConfig, String> {
    Ok(load_lore_toml(path)?.package_rules)
}

/// Load the optional call-graph policy from the same lore.toml file.
pub(crate) fn load_call_graph_config(path: &std::path::Path) -> Result<CallGraphConfig, String> {
    Ok(load_lore_toml(path)?.call_graph)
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
            failures.push((rule.to_string(), format!("{} -> {}", from, to)));
        }
    }

    failures
}

#[cfg(test)]
mod tests;
