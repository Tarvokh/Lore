//! `lore impact`: proof-carrying impact analysis + honest uncertainty boundary.
//!
//! Given a scan snapshot JSON and one or more target file paths, path prefixes,
//! or unit IDs, computes:
//! - `proven_callers`: transitive callers reachable via proven `Calls` edges
//! - `proven_callees`: direct callees of the targets via proven `Calls` edges
//! - `uncertain_boundary`: `refused` / `ambiguous` call sites touching targets
//!   or their proven callers, where static proof stops and manual review is required.
//!
//! Never mutates the graph or IR; 100% deterministic output ordering.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::error::CliError;

#[derive(Debug, Clone)]
struct UnitSummary {
    id: String,
    name: String,
    kind: String,
    file_path: String,
}

#[derive(Debug, Clone)]
struct CallEvidenceRow {
    from: String,
    to: Option<String>,
    raw_callee: String,
    decision: String,
    resolution: String,
    refusal_code: Option<String>,
    explain: Option<String>,
}

fn normalize_target(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string()
}

fn matches_target(unit: &UnitSummary, targets: &[String]) -> bool {
    let unit_path = unit.file_path.replace('\\', "/");
    targets.iter().any(|t| {
        unit.id == *t
            || unit_path == *t
            || unit_path.starts_with(&format!("{t}/"))
            || (!t.contains('/') && unit.name == *t)
    })
}

fn load_snapshot_data(value: &Value) -> (BTreeMap<String, UnitSummary>, Vec<CallEvidenceRow>) {
    let mut units = BTreeMap::new();
    if let Some(arr) = value["units"].as_array() {
        for u in arr {
            let Some(id) = u["id"].as_str() else { continue };
            let name = u["name"].as_str().unwrap_or("").to_string();
            let kind = u["kind"].as_str().unwrap_or("").to_string();
            let file_path = u["file_path"].as_str().unwrap_or("").to_string();
            units.insert(
                id.to_string(),
                UnitSummary {
                    id: id.to_string(),
                    name,
                    kind,
                    file_path,
                },
            );
        }
    }

    let mut evidence = Vec::new();
    if let Some(arr) = value["call_evidence"].as_array() {
        for row in arr {
            let Some(from) = row["from"].as_str() else {
                continue;
            };
            let callee = row["callee"]
                .as_str()
                .or_else(|| row["raw_callee"].as_str())
                .unwrap_or("")
                .to_string();
            evidence.push(CallEvidenceRow {
                from: from.to_string(),
                to: row["to"].as_str().map(|s| s.to_string()),
                raw_callee: callee,
                decision: row["decision"].as_str().unwrap_or("").to_string(),
                resolution: row["resolution"].as_str().unwrap_or("").to_string(),
                refusal_code: row["refusal_code"].as_str().map(|s| s.to_string()),
                explain: row["explain"].as_str().map(|s| s.to_string()),
            });
        }
    }

    (units, evidence)
}

pub(crate) fn compute_impact(value: &Value, raw_targets: &[String], max_depth: usize) -> Value {
    let targets_norm: Vec<String> = raw_targets.iter().map(|t| normalize_target(t)).collect();
    let (units, evidence) = load_snapshot_data(value);

    let mut target_ids: BTreeSet<String> = BTreeSet::new();
    let mut target_names: BTreeSet<String> = BTreeSet::new();
    for unit in units.values() {
        if matches_target(unit, &targets_norm) {
            target_ids.insert(unit.id.clone());
            if !unit.name.is_empty() {
                target_names.insert(unit.name.clone());
            }
        }
    }

    // Build deterministic forward and reverse proven call adjacency.
    let mut reverse_adj: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut forward_adj: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for row in &evidence {
        if row.decision == "edge" {
            if let Some(to) = &row.to {
                reverse_adj
                    .entry(to.clone())
                    .or_default()
                    .entry(row.from.clone())
                    .or_insert_with(|| row.resolution.clone());
                forward_adj
                    .entry(row.from.clone())
                    .or_default()
                    .entry(to.clone())
                    .or_insert_with(|| row.resolution.clone());
            }
        }
    }

    // Bounded BFS for transitive proven callers, storing `next_hop` to reconstruct
    // the exact shortest proof chain (`caller -> ... -> target`) in O(|V| + |E|).
    let mut visited_depth: BTreeMap<String, (usize, String)> = BTreeMap::new();
    let mut next_hop: BTreeMap<String, String> = BTreeMap::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    for id in &target_ids {
        queue.push_back((id.clone(), 0));
    }

    while let Some((curr, depth)) = queue.pop_front() {
        if depth >= max_depth {
            continue;
        }
        if let Some(callers) = reverse_adj.get(&curr) {
            for (caller_id, resolution) in callers {
                if target_ids.contains(caller_id) || visited_depth.contains_key(caller_id) {
                    continue;
                }
                visited_depth.insert(caller_id.clone(), (depth + 1, resolution.clone()));
                next_hop.insert(caller_id.clone(), curr.clone());
                queue.push_back((caller_id.clone(), depth + 1));
            }
        }
    }

    // Direct proven callees of the targets.
    let mut direct_callees: BTreeMap<String, String> = BTreeMap::new();
    for id in &target_ids {
        if let Some(callees) = forward_adj.get(id) {
            for (callee_id, resolution) in callees {
                if !target_ids.contains(callee_id) {
                    direct_callees
                        .entry(callee_id.clone())
                        .or_insert_with(|| resolution.clone());
                }
            }
        }
    }

    // Honest uncertainty boundary: refused/ambiguous sites touching targets or proven callers,
    // or referencing a target unit name without proof. Distinguish workspace-defined callees
    // from external/stdlib noise so agents and reviewers prioritize real blind spots.
    let workspace_callable_names: BTreeSet<&str> = units
        .values()
        .filter(|u| matches!(u.kind.as_str(), "function" | "method"))
        .map(|u| u.name.as_str())
        .collect();
    let impacted_set: BTreeSet<&String> = target_ids.iter().chain(visited_depth.keys()).collect();
    let mut uncertain: Vec<Value> = Vec::new();
    let mut seen_uncertain: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut uncertain_workspace_count: usize = 0;
    let mut uncertain_external_count: usize = 0;
    for row in &evidence {
        if row.decision == "edge" || row.decision == "recursive" {
            continue;
        }
        let is_refused_or_ambig = row.decision == "ambiguous" || row.resolution == "refused";
        if !is_refused_or_ambig {
            continue;
        }
        let bare_callee = row
            .raw_callee
            .rsplit(['.', ':'])
            .next()
            .unwrap_or(&row.raw_callee);
        let touches_scope = impacted_set.contains(&row.from) || target_names.contains(bare_callee);
        if !touches_scope {
            continue;
        }
        let dedup_key = (
            row.from.clone(),
            row.raw_callee.clone(),
            row.decision.clone(),
        );
        if !seen_uncertain.insert(dedup_key) {
            continue;
        }
        let is_workspace =
            row.decision == "ambiguous" || workspace_callable_names.contains(bare_callee);
        let scope_label = if is_workspace {
            uncertain_workspace_count += 1;
            "workspace_candidate"
        } else {
            uncertain_external_count += 1;
            "external_only"
        };
        let from_unit = units.get(&row.from);
        uncertain.push(json!({
            "from_id": row.from,
            "from_name": from_unit.map(|u| u.name.as_str()).unwrap_or(""),
            "from_file": from_unit.map(|u| u.file_path.as_str()).unwrap_or(""),
            "raw_callee": row.raw_callee,
            "decision": row.decision,
            "resolution": row.resolution,
            "scope": scope_label,
            "refusal_code": row.refusal_code,
            "explain": row.explain,
        }));
    }
    uncertain.sort_by(|a, b| {
        let rank = |v: &Value| {
            if v["scope"].as_str() == Some("workspace_candidate") {
                0u8
            } else {
                1u8
            }
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a["from_file"].as_str().cmp(&b["from_file"].as_str()))
            .then_with(|| a["from_id"].as_str().cmp(&b["from_id"].as_str()))
            .then_with(|| a["raw_callee"].as_str().cmp(&b["raw_callee"].as_str()))
    });

    let targets_json: Vec<Value> = target_ids
        .iter()
        .filter_map(|id| units.get(id))
        .map(|u| {
            json!({
                "id": u.id,
                "name": u.name,
                "kind": u.kind,
                "file_path": u.file_path,
            })
        })
        .collect();

    let mut callers_json: Vec<Value> = visited_depth
        .iter()
        .map(|(id, (depth, resolution))| {
            let u = units.get(id);
            let mut chain = Vec::new();
            let mut cur = Some(id.as_str());
            let mut guard = 0usize;
            while let Some(nid) = cur {
                if guard > max_depth + 2 {
                    break;
                }
                guard += 1;
                if let Some(nu) = units.get(nid) {
                    chain.push(format!("{}::{}", nu.file_path, nu.name));
                } else {
                    chain.push(nid.to_string());
                }
                cur = next_hop.get(nid).map(|s| s.as_str());
            }
            json!({
                "id": id,
                "name": u.map(|x| x.name.as_str()).unwrap_or(""),
                "kind": u.map(|x| x.kind.as_str()).unwrap_or(""),
                "file_path": u.map(|x| x.file_path.as_str()).unwrap_or(""),
                "depth": depth,
                "resolution": resolution,
                "proof_chain": chain,
            })
        })
        .collect();
    callers_json.sort_by(|a, b| {
        a["depth"]
            .as_u64()
            .cmp(&b["depth"].as_u64())
            .then_with(|| a["file_path"].as_str().cmp(&b["file_path"].as_str()))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });

    let callees_json: Vec<Value> = direct_callees
        .iter()
        .map(|(id, resolution)| {
            let u = units.get(id);
            json!({
                "id": id,
                "name": u.map(|x| x.name.as_str()).unwrap_or(""),
                "kind": u.map(|x| x.kind.as_str()).unwrap_or(""),
                "file_path": u.map(|x| x.file_path.as_str()).unwrap_or(""),
                "resolution": resolution,
            })
        })
        .collect();

    let mut impacted_files: BTreeSet<String> = BTreeSet::new();
    for id in &target_ids {
        if let Some(u) = units.get(id) {
            impacted_files.insert(u.file_path.clone());
        }
    }
    for id in visited_depth.keys() {
        if let Some(u) = units.get(id) {
            impacted_files.insert(u.file_path.clone());
        }
    }

    json!({
        "targets_requested": targets_norm,
        "max_depth": max_depth,
        "summary": {
            "matched_units": targets_json.len(),
            "proven_callers": callers_json.len(),
            "proven_callees": callees_json.len(),
            "impacted_files": impacted_files.len(),
            "uncertain_boundary_sites": uncertain.len(),
            "uncertain_workspace_candidates": uncertain_workspace_count,
            "uncertain_external_only": uncertain_external_count,
        },
        "impacted_files": impacted_files.into_iter().collect::<Vec<_>>(),
        "targets": targets_json,
        "proven_callers": callers_json,
        "proven_callees": callees_json,
        "uncertain_boundary": uncertain,
    })
}

pub(crate) fn git_diff_targets(
    rev_range: &str,
    repo_dir: Option<&Path>,
) -> Result<Vec<String>, CliError> {
    let repo = repo_dir.unwrap_or_else(|| Path::new("."));
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", "--name-only", rev_range])
        .output()
        .map_err(|e| CliError::Git(format!("failed to run git diff: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(CliError::Git(format!(
            "git diff --name-only {rev_range} failed: {stderr}"
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut files: Vec<String> = text
        .lines()
        .map(normalize_target)
        .filter(|s| !s.is_empty())
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

pub(crate) fn run_impact(
    snapshot_path: &Path,
    targets: &[String],
    git_diff: Option<&str>,
    repo_dir: Option<&Path>,
    max_depth: usize,
    json_out: bool,
) -> Result<(), CliError> {
    let mut all_targets: Vec<String> = targets.to_vec();
    if let Some(rev) = git_diff {
        all_targets.extend(git_diff_targets(rev, repo_dir)?);
    }
    all_targets.sort();
    all_targets.dedup();
    let text = fs::read_to_string(snapshot_path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CliError::PathNotFound(snapshot_path.to_string_lossy().to_string())
        } else {
            CliError::Io(e)
        }
    })?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(snapshot_path.to_string_lossy().to_string(), e.to_string()))?;

    let report = compute_impact(&value, &all_targets, max_depth);

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|e| CliError::Json("impact".to_string(), e.to_string()))?
        );
        return Ok(());
    }

    let s = &report["summary"];
    println!(
        "impact: targets={} proven_callers={} proven_callees={} impacted_files={} uncertain_workspace={} uncertain_external={}",
        s["matched_units"],
        s["proven_callers"],
        s["proven_callees"],
        s["impacted_files"],
        s["uncertain_workspace_candidates"],
        s["uncertain_external_only"],
    );

    if let Some(callers) = report["proven_callers"].as_array() {
        if !callers.is_empty() {
            println!("proven callers:");
            for c in callers {
                println!(
                    "  [d={}] {} ({}) [{}]",
                    c["depth"],
                    c["name"].as_str().unwrap_or(""),
                    c["file_path"].as_str().unwrap_or(""),
                    c["resolution"].as_str().unwrap_or(""),
                );
            }
        }
    }

    if let Some(unc) = report["uncertain_boundary"].as_array() {
        let ws: Vec<&Value> = unc
            .iter()
            .filter(|u| u["scope"].as_str() == Some("workspace_candidate"))
            .collect();
        if !ws.is_empty() {
            println!("uncertain workspace boundary (manual check required):");
            for u in ws.iter().take(20) {
                println!(
                    "  {} ({}) -> {} [{}/{}]",
                    u["from_name"].as_str().unwrap_or(""),
                    u["from_file"].as_str().unwrap_or(""),
                    u["raw_callee"].as_str().unwrap_or(""),
                    u["decision"].as_str().unwrap_or(""),
                    u["resolution"].as_str().unwrap_or(""),
                );
            }
            if ws.len() > 20 {
                println!(
                    "  ... and {} more workspace sites (use --json for full list)",
                    ws.len() - 20
                );
            }
        }
        let ext_count = unc.len().saturating_sub(ws.len());
        if ext_count > 0 {
            println!(
                "external/stdlib refused sites: {} (omitted from text; use --json to inspect)",
                ext_count
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_transitive_proven_callers_and_uncertain_boundary() {
        let snap = json!({
            "units": [
                {"id": "u_target", "name": "parse_token", "kind": "function", "file_path": "src/lexer.rs"},
                {"id": "u_mid", "name": "parse_expr", "kind": "function", "file_path": "src/parser.rs"},
                {"id": "u_top", "name": "compile", "kind": "function", "file_path": "src/main.rs"},
                {"id": "u_callee", "name": "next_char", "kind": "function", "file_path": "src/cursor.rs"},
                {"id": "u_other", "name": "dyn_runner", "kind": "function", "file_path": "src/dyn.rs"}
            ],
            "call_evidence": [
                {"from": "u_mid", "to": "u_target", "callee": "parse_token", "decision": "edge", "resolution": "exact"},
                {"from": "u_top", "to": "u_mid", "callee": "parse_expr", "decision": "edge", "resolution": "exact"},
                {"from": "u_target", "to": "u_callee", "callee": "next_char", "decision": "edge", "resolution": "inferred"},
                {"from": "u_other", "to": null, "callee": "parse_token", "decision": "no_candidates", "resolution": "refused", "refusal_code": "chained_receiver", "explain": "receiver unproven"}
            ]
        });

        // Windows-style backslash target must normalize and match cleanly.
        let report = compute_impact(&snap, &[r"src\lexer.rs".to_string()], 3);
        assert_eq!(report["summary"]["matched_units"], 1);
        assert_eq!(report["summary"]["proven_callers"], 2);
        assert_eq!(report["summary"]["proven_callees"], 1);
        assert_eq!(report["summary"]["uncertain_boundary_sites"], 1);
        assert_eq!(report["proven_callers"][0]["id"], "u_mid");
        assert_eq!(report["proven_callers"][0]["depth"], 1);
        assert_eq!(report["proven_callers"][1]["id"], "u_top");
        assert_eq!(report["proven_callers"][1]["depth"], 2);
        assert_eq!(report["uncertain_boundary"][0]["from_id"], "u_other");
    }
}
