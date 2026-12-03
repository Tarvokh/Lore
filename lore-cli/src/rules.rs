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

    if !has_package_data(&value) {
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

    let (config, path_rules) = if let Some(cp) = config_path {
        match load_lore_toml(cp) {
            Ok(t) => (t.package_rules, t.path_rules),
            Err(e) => return Err(CliError::Config(cp.to_string_lossy().to_string(), e)),
        }
    } else {
        (PackageRulesConfig::default(), PathRulesConfig::default())
    };

    let mut failures = check_package_rules_with_config(&packages, &edges, &config);
    failures.extend(check_path_rules_with_config(&value, &path_rules));
    if failures.is_empty() {
        Ok((0, vec![]))
    } else {
        Ok((1, failures))
    }
}

/// Extract a workspace-relative artifact URI from a rule failure detail when
/// possible (for `[path_rules]` violations formatted as `<file> -> <target>`),
/// falling back to the config file (`lore.toml`) for package-level rules.
fn sarif_artifact_uri(detail: &str, default_uri: &str) -> String {
    if let Some((lhs, _)) = detail.split_once(" -> ") {
        let candidate = lhs.trim().split("::").next().unwrap_or(lhs.trim()).trim();
        if candidate.contains('/')
            || candidate.ends_with(".rs")
            || candidate.ends_with(".go")
            || candidate.ends_with(".toml")
        {
            return candidate.replace('\\', "/");
        }
    }
    default_uri.replace('\\', "/")
}

/// Build a deterministic SARIF 2.1.0 report for GitHub Code Scanning / PR annotations.
pub(crate) fn build_sarif_report(
    rule_failures: &[(String, String)],
    policy_failures: &[(String, String)],
    default_artifact_uri: &str,
) -> serde_json::Value {
    let mut rule_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut results: Vec<serde_json::Value> = Vec::new();

    for (rule, detail) in rule_failures {
        let id = format!("lore/rules/{rule}");
        rule_ids.insert(id.clone());
        let uri = sarif_artifact_uri(detail, default_artifact_uri);
        results.push(serde_json::json!({
            "ruleId": id,
            "level": "error",
            "message": { "text": format!("{rule}: {detail}") },
            "locations": [{
                "physicalLocation": {
                    "artifactLocation": { "uri": uri }
                }
            }]
        }));
    }

    for (rule, detail) in policy_failures {
        let id = format!("lore/policy/{rule}");
        rule_ids.insert(id.clone());
        results.push(serde_json::json!({
            "ruleId": id,
            "level": "error",
            "message": { "text": format!("policy {rule}: {detail}") },
            "locations": [{
                "physicalLocation": {
                    "artifactLocation": { "uri": default_artifact_uri.replace('\\', "/") }
                }
            }]
        }));
    }

    let rules: Vec<serde_json::Value> = rule_ids
        .into_iter()
        .map(|id| {
            serde_json::json!({
                "id": id,
                "shortDescription": { "text": format!("LORE architectural rule: {id}") }
            })
        })
        .collect();

    serde_json::json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "LORE",
                    "version": env!("CARGO_PKG_VERSION"),
                    "informationUri": "https://github.com/Tarvokh/Lore",
                    "rules": rules
                }
            },
            "results": results
        }]
    })
}

#[cfg_attr(not(test), allow(dead_code))]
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

/// Wrapper for toml deserialization. Unknown sections are ignored so older
/// readers and older `lore.toml` files stay compatible.
#[derive(Debug, serde::Deserialize)]
struct LoreToml {
    #[serde(default)]
    package_rules: PackageRulesConfig,
    #[serde(default)]
    path_rules: PathRulesConfig,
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
        let packages = vec![
            "lore-cli".to_string(),
            "lore-ir".to_string(),
            "lore-parser".to_string(),
        ];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-cli".to_string(), "lore-ir".to_string()));
        edges.insert(("lore-cli".to_string(), "lore-parser".to_string()));
        edges.insert(("lore-parser".to_string(), "lore-ir".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(
            failures.is_empty(),
            "expected no failures, got {:?}",
            failures
        );
    }

    #[test]
    fn check_package_rules_ir_upward_fails() {
        let packages = vec!["lore-cli".to_string(), "lore-ir".to_string()];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-ir".to_string(), "lore-cli".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(!failures.is_empty());
        assert!(failures
            .iter()
            .any(|(r, _)| r == "ir_does_not_depend_upward"));
    }

    #[test]
    fn check_package_rules_parser_to_cli_fails() {
        let packages = vec!["lore-cli".to_string(), "lore-parser".to_string()];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-parser".to_string(), "lore-cli".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(!failures.is_empty());
        assert!(failures
            .iter()
            .any(|(r, _)| r == "parser_does_not_depend_on_cli"));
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
        assert_eq!(
            config.forbid_pairs(),
            vec![("a".to_string(), "b".to_string())]
        );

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
    fn call_graph_policy_is_optional_and_explicit() {
        let dir = std::env::temp_dir().join("lore_test_call_graph_config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lore.toml");
        std::fs::write(&path, "[package_rules]\nforbid = []\n").unwrap();
        assert_eq!(
            load_call_graph_config(&path).unwrap().max_heuristic_edges,
            None
        );

        std::fs::write(
            &path,
            "[package_rules]\nforbid = []\n[call_graph]\nmax_heuristic_edges = 0\n",
        )
        .unwrap();
        assert_eq!(
            load_call_graph_config(&path).unwrap().max_heuristic_edges,
            Some(0)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_config_matches_lore_policy() {
        let config = PackageRulesConfig::default();
        assert!(config.deny_cycles);
        assert!(config
            .forbid_pairs()
            .contains(&("lore-ir".to_string(), "lore-cli".to_string())));
        assert!(config
            .forbid_pairs()
            .contains(&("lore-ir".to_string(), "lore-parser".to_string())));
        assert!(config
            .forbid_pairs()
            .contains(&("lore-parser".to_string(), "lore-cli".to_string())));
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
        let scan_json = serde_json::json!({
            "root": tmp.to_string_lossy(),
            "packages": ["a", "b"],
            "package_dependency_edges": [{"from": "a", "to": "b"}],
            "units": []
        })
        .to_string();
        let scan_path = tmp.join("scan.json");
        std::fs::write(&scan_path, &scan_json).unwrap();

        let resolved = resolve_config_path(&scan_path, None);
        assert_eq!(resolved, Some(tmp.join("lore.toml")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn call_graph_policy_enforces_only_configured_heuristic_cap() {
        let tmp = std::env::temp_dir().join("lore_test_call_graph_policy");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{"provenance":{"edges_without_basis":0,"heuristic_edges":3},"call_evidence":[{"edge_added":true,"decision":"edge","resolution":"heuristic","fact_link":"none"},{"edge_added":true,"decision":"edge","resolution":"heuristic","fact_link":"none"},{"edge_added":true,"decision":"edge","resolution":"heuristic","fact_link":"none"}]}"#,
        )
        .unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[call_graph]\nmax_heuristic_edges = 0\n").unwrap();

        let unset = evaluate_call_graph_policy(&scan_path, None).unwrap();
        assert!(unset.ok(), "unset policy must remain visible-only");
        assert_eq!(unset.heuristic_edges, Some(3));

        let capped = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
        assert!(!capped.ok());
        assert_eq!(capped.exit_code, 1);
        assert!(capped
            .failures
            .iter()
            .any(|(rule, _)| rule == "max_heuristic_edges"));

        std::fs::write(
            &scan_path,
            r#"{"provenance":{"edges_without_basis":1,"heuristic_edges":0},"call_evidence":[{"edge_added":true,"decision":"edge","resolution":"refused","fact_link":"none"}]}"#,
        )
        .unwrap();
        let bad = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(bad.exit_code, 1);
        assert!(bad
            .failures
            .iter()
            .any(|(rule, _)| rule == "edge_without_basis"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fixture_forbid_exit_1() {
        let tmp = std::env::temp_dir().join("lore_test_forbid");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // Create lore.toml forbidding a->b
        let config_path = tmp.join("lore.toml");
        std::fs::write(
            &config_path,
            "[package_rules]\ndeny_cycles = true\nforbid = [[\"a\", \"b\"]]\n",
        )
        .unwrap();

        // Create scan JSON with edge a->b
        let scan_json = r#"{"packages": ["a","b"], "package_dependency_edges": [{"from":"a","to":"b"}], "units": []}"#;
        let scan_path = tmp.join("scan.json");
        std::fs::write(&scan_path, scan_json).unwrap();

        let (code, failures) = evaluate_rules_with_config(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(code, 1);
        assert!(!failures.is_empty());

        // Empty forbid → exit 0
        std::fs::write(
            &config_path,
            "[package_rules]\ndeny_cycles = true\nforbid = []\n",
        )
        .unwrap();
        let (code2, _) = evaluate_rules_with_config(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(code2, 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn policy_recomputes_provenance_from_call_evidence() {
        let tmp = std::env::temp_dir().join(format!("lore_test_tampered_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[package_rules]\nforbid = []\n").unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{"provenance":{"edges_without_basis":0,"heuristic_edges":0},"call_evidence":[{"edge_added":true,"decision":"edge","resolution":"refused","fact_link":"none"}]}"#,
        )
        .unwrap();
        let policy = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
        assert!(!policy.ok());
        assert_eq!(policy.edges_without_basis, Some(1));
        assert!(policy
            .failures
            .iter()
            .any(|(rule, _)| rule == "invalid_edge_evidence"));
        assert!(policy
            .failures
            .iter()
            .any(|(rule, _)| rule == "provenance_mismatch"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn policy_rejects_missing_or_unknown_evidence_fields() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_evidence_fields_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[package_rules]\nforbid = []\n").unwrap();
        let scan_path = tmp.join("scan.json");
        for record in [
            // Missing fact_link used to be read as "" and counted as based.
            r#"{"edge_added":true,"decision":"edge","resolution":"inferred"}"#,
            r#"{"edge_added":true,"decision":"edge","resolution":"inferred","fact_link":"bogus"}"#,
            r#"{"edge_added":true,"decision":"edge","resolution":"mystery","fact_link":"none"}"#,
            r#"{"decision":"edge","resolution":"inferred","fact_link":"literal"}"#,
        ] {
            let json = format!(
                r#"{{"provenance":{{"edges_without_basis":0,"heuristic_edges":0}},"call_evidence":[{record}]}}"#
            );
            std::fs::write(&scan_path, json).unwrap();
            let policy = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
            assert!(
                policy
                    .failures
                    .iter()
                    .any(|(rule, _)| rule == "invalid_edge_evidence"),
                "malformed record must fail: {record}"
            );
            assert_eq!(policy.exit_code, 1);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn policy_requires_evidence_for_declared_calls_edges() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_calls_counter_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[package_rules]\nforbid = []\n").unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{"calls_edges":2,"provenance":{"edges_without_basis":0,"heuristic_edges":0},"call_evidence":[{"edge_added":true,"decision":"edge","resolution":"exact","fact_link":"none"}]}"#,
        )
        .unwrap();
        let policy = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
        assert!(!policy.ok());
        assert!(policy
            .failures
            .iter()
            .any(|(rule, _)| rule == "unexplained_calls_edge"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn strict_config_keeps_missing_package_data_exit_2() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_strict_exit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(
            &config_path,
            "[package_rules]\nforbid = [[\"lore-ir\", \"lore-cli\"]]\n",
        )
        .unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(&scan_path, r#"{"packages":["a"],"units":[]}"#).unwrap();
        let code = run_rules_with_config(&scan_path, true, Some(&config_path), true).unwrap();
        assert_eq!(code, 2, "missing package_dependency_edges must stay exit 2");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn strict_config_keeps_malformed_package_data_exit_2() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_strict_malformed_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(
            &config_path,
            "[package_rules]\nforbid = [[\"lore-ir\", \"lore-cli\"]]\n",
        )
        .unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{"packages":["a"],"package_dependency_edges":"not-an-array","units":[]}"#,
        )
        .unwrap();
        let code = run_rules_with_config(&scan_path, true, Some(&config_path), true).unwrap();
        assert_eq!(code, 2, "a present but non-array field must stay exit 2");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn path_rules_forbid_cross_boundary_calls_cross_platform() {
        let tmp = std::env::temp_dir().join(format!("lore_test_path_rules_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        // Verify Windows-style backslashes in lore.toml normalize cleanly on Linux and Windows.
        std::fs::write(
            &config_path,
            "[package_rules]\ndeny_cycles = true\nforbid = []\n\n[path_rules]\nforbid = [[\"src\\\\domain\", \"src/infra\"]]\n",
        )
        .unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{
                "packages": ["app"],
                "package_dependency_edges": [],
                "units": [
                    {"id": "u1", "name": "place_order", "file_path": "src/domain/order.rs"},
                    {"id": "u2", "name": "sql_insert", "file_path": "src/infra/db.rs"}
                ],
                "call_evidence": [
                    {"from": "u1", "to": "u2", "decision": "edge", "resolution": "exact"}
                ]
            }"#,
        )
        .unwrap();
        let (code, failures) = evaluate_rules_with_config(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(code, 1);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].0, "path_forbid");
        assert!(failures[0]
            .1
            .contains("src/domain/order.rs::place_order -> src/infra/db.rs::sql_insert"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sarif_report_is_valid_2_1_0_and_extracts_path_rule_uris() {
        let rule_failures = vec![
            (
                "path_forbid".to_string(),
                "src/domain/order.rs::place_order -> src/infra/db.rs::sql_insert".to_string(),
            ),
            (
                "package_forbid".to_string(),
                "lore-ir -> lore-cli".to_string(),
            ),
        ];
        let policy_failures = vec![(
            "edges_without_basis".to_string(),
            "edges_without_basis=1".to_string(),
        )];
        let sarif = build_sarif_report(&rule_failures, &policy_failures, "lore.toml");
        assert_eq!(sarif["version"], "2.1.0");
        assert_eq!(sarif["runs"][0]["tool"]["driver"]["name"], "LORE");
        let results = sarif["runs"][0]["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/domain/order.rs"
        );
        assert_eq!(
            results[1]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "lore.toml"
        );
        assert_eq!(results[2]["ruleId"], "lore/policy/edges_without_basis");
    }
}
