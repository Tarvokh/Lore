use std::fs;
use std::path::{Path, PathBuf};

use lore_git::{commits_for_path, reasons_from_commits};
use lore_ir::{canonicalize_relative, Reason, ReasonSource};

use crate::error::CliError;
use crate::json_units::extract_units;
use crate::memory_store;

fn canonical(path: &str) -> Result<String, CliError> {
    canonicalize_relative(path).map_err(|e| CliError::InvalidPath(e.to_string()))
}

/// Resolve a human-friendly selector against a snapshot's `units[]`:
/// - full 64-char UnitId (exact match)
/// - unique short hex prefix (>= 6 hex chars)
/// - `file_path::name` (normalized `/` separators)
/// - unique bare unit `name`
///
/// Never guesses when multiple units match; lists candidates instead.
pub(crate) fn resolve_unit_selector(
    selector: &str,
    units: &[crate::json_units::JsonUnit],
    snapshot: &Path,
) -> Result<(String, String), CliError> {
    let sel = selector.trim();
    if sel.is_empty() {
        return Err(CliError::InvalidPath("empty unit selector".to_string()));
    }
    // 1. Exact full ID match.
    if let Some(u) = units.iter().find(|u| u.id == sel) {
        return Ok((u.id.clone(), u.file_path.clone()));
    }
    // 2. Short hex prefix match (>= 6 hex chars).
    let mut matches: Vec<&crate::json_units::JsonUnit> =
        if sel.len() >= 6 && sel.chars().all(|c| c.is_ascii_hexdigit()) {
            let lower = sel.to_ascii_lowercase();
            units.iter().filter(|u| u.id.starts_with(&lower)).collect()
        } else if let Some((file_part, name_part)) = sel.rsplit_once("::") {
            // 3. Explicit `file_path::name` selector (cross-platform `/` normalization).
            let norm_file = file_part.replace('\\', "/");
            units
                .iter()
                .filter(|u| u.file_path.replace('\\', "/") == norm_file && u.name == name_part)
                .collect()
        } else {
            // 4. Bare unit name selector.
            units.iter().filter(|u| u.name == sel).collect()
        };

    if matches.len() > 1 {
        let non_files: Vec<_> = matches
            .iter()
            .copied()
            .filter(|u| u.kind != "file")
            .collect();
        if non_files.len() == 1 {
            matches = non_files;
        }
    }

    match matches.len() {
        1 => Ok((matches[0].id.clone(), matches[0].file_path.clone())),
        0 => Err(CliError::InvalidPath(format!(
            "unit selector '{sel}' not found in {}",
            snapshot.to_string_lossy()
        ))),
        n => {
            let preview: Vec<String> = matches
                .iter()
                .take(8)
                .map(|u| {
                    let short = &u.id[..u.id.len().min(10)];
                    format!("{}::{} ({short})", u.file_path, u.name)
                })
                .collect();
            Err(CliError::InvalidPath(format!(
                "ambiguous selector '{sel}' matched {n} units in {}: {}",
                snapshot.to_string_lossy(),
                preview.join(", ")
            )))
        }
    }
}

fn resolve_selector_id(selector: &str, snapshot: &Path) -> Result<String, CliError> {
    let text = fs::read_to_string(snapshot)?;
    let units = extract_units(&text, snapshot)?;
    // If the snapshot has no matching unit (e.g., synthetic evidence-only test fixture),
    // preserve exact raw ID pass-through when it looks like a raw ID.
    if units.is_empty() {
        return Ok(selector.trim().to_string());
    }
    match resolve_unit_selector(selector, &units, snapshot) {
        Ok((id, _)) => Ok(id),
        Err(err) => {
            // Preserve raw-id lookup error message when caller passed an unknown raw ID.
            let sel = selector.trim();
            if sel.len() == 64 && sel.chars().all(|c| c.is_ascii_hexdigit()) {
                Ok(sel.to_string())
            } else {
                Err(err)
            }
        }
    }
}

fn resolve_from_snapshot(unit: &str, snapshot: &Path) -> Result<(String, String), CliError> {
    let text = fs::read_to_string(snapshot)?;
    let units = extract_units(&text, snapshot)?;
    let (id, file_path) = resolve_unit_selector(unit, &units, snapshot)?;
    Ok((canonical(&file_path)?, id))
}

fn resolve_from_memory(unit: &str, memory: &Path) -> Result<(String, String), CliError> {
    let (id, path) = memory_store::resolve_unit_in_memory(memory, unit)?.ok_or_else(|| {
        CliError::InvalidPath(format!(
            "unit {unit} not found in memory {}",
            memory.to_string_lossy()
        ))
    })?;
    Ok((canonical(&path)?, id))
}

/// Resolve the git target from an explicit path, a scan snapshot, or the
/// file-backed memory store. Pure apart from reading the source files, so the
/// identity bridge is testable without git.
fn resolve_target(
    path: Option<&str>,
    unit: Option<&str>,
    snapshot: Option<&Path>,
    memory: Option<&Path>,
) -> Result<(String, Option<String>), CliError> {
    if let Some(path) = path {
        if unit.is_some() || snapshot.is_some() || memory.is_some() {
            return Err(CliError::InvalidPath(
                "PATH cannot be combined with --unit/--snapshot/--memory".to_string(),
            ));
        }
        return Ok((canonical(path)?, None));
    }

    let Some(unit) = unit else {
        return Err(CliError::InvalidPath(
            "provide PATH or --unit together with --snapshot or --memory".to_string(),
        ));
    };
    let unit = unit.trim();
    if unit.is_empty() {
        return Err(CliError::InvalidPath("empty UNIT_ID".to_string()));
    }

    let (rel, resolved_id) = match (snapshot, memory) {
        (Some(snapshot), None) => resolve_from_snapshot(unit, snapshot)?,
        (None, Some(memory)) => resolve_from_memory(unit, memory)?,
        _ => {
            return Err(CliError::InvalidPath(
                "provide exactly one of --snapshot or --memory with --unit".to_string(),
            ))
        }
    };
    Ok((rel, Some(resolved_id)))
}

/// Turn the git history of one file — or one UnitId's file — into reasons.
///
/// With `record`, the harvested reasons are persisted to the memory store
/// (deduped by content key). Without it, previously recorded reasons in
/// `--memory` are used when present, so explanations survive git deletion or
/// branch changes; otherwise git history is harvested as before.
pub(crate) struct WhyOptions<'a> {
    pub path: Option<&'a str>,
    pub unit: Option<&'a str>,
    pub snapshot: Option<&'a Path>,
    pub memory: Option<&'a Path>,
    pub dir: Option<&'a Path>,
    pub limit: usize,
    pub json: bool,
    pub record: bool,
    pub note: Option<&'a str>,
}

pub(crate) fn run_why(opts: &WhyOptions<'_>) -> Result<(), CliError> {
    let WhyOptions {
        path,
        unit,
        snapshot,
        memory,
        dir,
        limit,
        json,
        record,
        note,
    } = *opts;
    let (rel, unit_id) = resolve_target(path, unit, snapshot, memory)?;
    let repo = dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));

    // Explicit human architectural decision note persisted to memory (ReasonSource::Manual).
    if let Some(note_text) = note {
        let mem = memory
            .ok_or_else(|| CliError::InvalidPath("--note requires --memory <DIR>".to_string()))?;
        let uid = unit_id
            .as_deref()
            .ok_or_else(|| CliError::InvalidPath("--note requires --unit <UNIT_ID>".to_string()))?;
        let reason = Reason::manual(note_text.trim(), None)
            .map_err(|e| CliError::InvalidPath(format!("invalid --note: {e}")))?;
        let reasons = vec![reason];
        let added = memory_store::record_reasons(mem, uid, &reasons)?;
        emit(&EmitCtx {
            rel: &rel,
            unit_id: unit_id.as_deref(),
            repo: &repo,
            reasons: &reasons,
            json,
            origin: "manual",
            recorded: Some(added),
            commit_count: 1,
        })?;
        return Ok(());
    }

    // Explicit persistence: harvest from git, then append to memory.
    if record {
        let mem = memory
            .ok_or_else(|| CliError::InvalidPath("--record requires --memory <DIR>".to_string()))?;
        let uid = unit_id.as_deref().ok_or_else(|| {
            CliError::InvalidPath("--record requires --unit <UNIT_ID>".to_string())
        })?;
        let commits =
            commits_for_path(&repo, &rel, limit).map_err(|e| CliError::Git(e.to_string()))?;
        let reasons = reasons_from_commits(&commits, limit);
        let added = memory_store::record_reasons(mem, uid, &reasons)?;
        emit(&EmitCtx {
            rel: &rel,
            unit_id: unit_id.as_deref(),
            repo: &repo,
            reasons: &reasons,
            json,
            origin: "git",
            recorded: Some(added),
            commit_count: commits.len(),
        })?;
        return Ok(());
    }

    // Read-first: stored reasons take precedence over git when using memory.
    if let (Some(mem), Some(uid)) = (memory, unit_id.as_deref()) {
        let stored = memory_store::stored_reasons(mem, uid)?;
        if !stored.is_empty() {
            let count = stored.len();
            emit(&EmitCtx {
                rel: &rel,
                unit_id: unit_id.as_deref(),
                repo: &repo,
                reasons: &stored[..count.min(limit)],
                json,
                origin: "memory",
                recorded: None,
                commit_count: count,
            })?;
            return Ok(());
        }
    }

    let commits = commits_for_path(&repo, &rel, limit).map_err(|e| CliError::Git(e.to_string()))?;
    let reasons = reasons_from_commits(&commits, limit);
    emit(&EmitCtx {
        rel: &rel,
        unit_id: unit_id.as_deref(),
        repo: &repo,
        reasons: &reasons,
        json,
        origin: "git",
        recorded: None,
        commit_count: commits.len(),
    })
}

/// Read the deterministic call-evidence side table from a scan snapshot.
/// This never touches git, the working tree, or the memory store.
fn load_evidence(snapshot: &Path) -> Result<Vec<serde_json::Value>, CliError> {
    let text = fs::read_to_string(snapshot)?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|err| CliError::Json(snapshot.to_string_lossy().to_string(), err.to_string()))?;
    value
        .get("call_evidence")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .ok_or_else(|| CliError::NotScanJson(snapshot.to_string_lossy().to_string()))
}

fn edge_records(snapshot: &Path, from: &str, to: &str) -> Result<Vec<serde_json::Value>, CliError> {
    let matches: Vec<serde_json::Value> = load_evidence(snapshot)?
        .into_iter()
        .filter(|record| {
            record.get("from").and_then(serde_json::Value::as_str) == Some(from)
                && record.get("to").and_then(serde_json::Value::as_str) == Some(to)
        })
        .collect();
    if matches.is_empty() {
        return Err(CliError::InvalidPath(format!(
            "no call evidence for edge {from} -> {to} in {}",
            snapshot.to_string_lossy()
        )));
    }
    Ok(matches)
}

fn caller_records(snapshot: &Path, from: &str) -> Result<Vec<serde_json::Value>, CliError> {
    let matches: Vec<serde_json::Value> = load_evidence(snapshot)?
        .into_iter()
        .filter(|record| record.get("from").and_then(serde_json::Value::as_str) == Some(from))
        .collect();
    if matches.is_empty() {
        return Err(CliError::InvalidPath(format!(
            "no call evidence for caller {from} in {}",
            snapshot.to_string_lossy()
        )));
    }
    Ok(matches)
}

fn json_str(value: Option<&serde_json::Value>) -> &str {
    value
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
}

fn json_keys(value: Option<&serde_json::Value>) -> String {
    value
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn has_lookup_tier(record: &serde_json::Value, tier: &str) -> bool {
    record
        .get("lookups")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|items| items.iter().any(|item| json_str(item.get("tier")) == tier))
}

/// A plain-language reason for a decision, including the ones that produced
/// no edge. This is what makes an *absent* edge auditable.
fn decision_reason(record: &serde_json::Value) -> String {
    let count = record
        .get("candidates")
        .and_then(serde_json::Value::as_array)
        .map_or(0, Vec::len);
    match json_str(record.get("decision")) {
        "edge" => {
            if record
                .get("edge_added")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
            {
                format!("unique candidate; Calls edge inserted ({count} candidate)")
            } else {
                "unique candidate, but graph rejected the edge".to_string()
            }
        }
        "recursive" => "unique candidate is the caller itself; recursion is not an edge".into(),
        "ambiguous" => {
            format!("{count} candidates survived; LORE stays conservative and emits no edge")
        }
        "no_candidates" => {
            if json_str(record.get("resolution")) == "refused" {
                if has_lookup_tier(record, "receiver_conflict") {
                    "two different written types for the same receiver; ambiguity is refused, not guessed".into()
                } else if has_lookup_tier(record, "field_std_name_refused") {
                    "std-collection method name with no receiver type; a same-named local method is not evidence, so no edge".into()
                } else {
                    "bare-name guess refused for a complex receiver with no type fact; no edge"
                        .into()
                }
            } else {
                "no index key produced a candidate (external or unavailable receiver)".into()
            }
        }
        other => format!("unknown decision: {other}"),
    }
}

fn resolution_note(record: &serde_json::Value) -> String {
    match json_str(record.get("resolution")) {
        "heuristic" => {
            "resolution=heuristic (receiver type unknown; unique bare name only)".to_string()
        }
        "refused" => {
            if has_lookup_tier(record, "receiver_conflict") {
                "resolution=refused (conflicting written receiver facts; no bare-name guess)"
                    .to_string()
            } else if has_lookup_tier(record, "field_std_name_refused") {
                "resolution=refused (receiver type unknown; std-collection method name needs a type fact; no bare-name guess)".to_string()
            } else {
                "resolution=refused (receiver type unknown and receiver is a complex expression; no bare-name guess)".to_string()
            }
        }
        "inferred" => {
            let source = json_str(record.get("receiver_source"));
            let ty = json_str(record.get("receiver_type"));
            format!(
                "resolution=inferred (receiver type {ty} from {source}; syntax fact, not full type inference)"
            )
        }
        "exact" => {
            "resolution=exact (explicit path/scope/alias lookup; no name-only guess)".to_string()
        }
        other => format!("resolution unknown: {other}"),
    }
}

/// `resolution` is the strategy we tried; `decision` is what it produced.
/// They are independent axes, so a no-edge outcome must never be read as an
/// accepted guess just because the strategy was `heuristic`.
fn axes_note(record: &serde_json::Value) -> String {
    let strategy = json_str(record.get("resolution"));
    let outcome = json_str(record.get("decision"));
    let link = json_str(record.get("fact_link"));
    let meaning = match (strategy, outcome) {
        ("exact", "edge") => "an explicit path produced one candidate; edge inserted",
        ("exact", "no_candidates") => {
            "an explicit path was tried and found no candidate; no edge, not a guess"
        }
        ("exact", "ambiguous") => "an explicit path found several candidates; no edge",
        ("exact", "recursive") => "an explicit path resolved back to the caller; no edge",
        ("inferred", "edge") => {
            "a written receiver fact produced one method candidate; edge inserted"
        }
        ("inferred", "no_candidates") => {
            "the receiver type is known but no local method matched; no bare-name fallback"
        }
        ("inferred", "ambiguous") => {
            "the receiver type is known but several methods matched; no edge"
        }
        ("inferred", "recursive") => "a written receiver fact resolved back to the caller; no edge",
        ("heuristic", "edge") => {
            "a unique bare name produced an edge; explicitly labeled heuristic"
        }
        ("heuristic", "no_candidates") => {
            "a bare-name lookup was attempted and found no candidate; no guessed edge was accepted"
        }
        ("heuristic", "ambiguous") => {
            "a bare-name lookup was attempted but several names matched; no edge"
        }
        ("heuristic", "recursive") => "a bare-name lookup resolved back to the caller; no edge",
        ("refused", "no_candidates") => {
            "name lookup was refused by policy before any guess; no edge"
        }
        ("refused", "ambiguous") => {
            "name lookup was refused by policy; no candidates were considered"
        }
        ("refused", "recursive") => {
            "name lookup was refused by policy; no candidates were considered"
        }
        ("refused", "edge") => "INCONSISTENT: a refused lookup cannot legitimately insert an edge",
        _ => "unknown strategy/outcome combination",
    };
    format!("axes: strategy={strategy} outcome={outcome} fact_link={link} — {meaning}")
}

fn print_record(index: usize, record: &serde_json::Value) {
    let qualifiers = json_keys(record.get("qualifiers"));
    println!(
        "  [{}] decision={} callee={} qualifiers=[{}] edge_added={}",
        index + 1,
        json_str(record.get("decision")),
        json_str(record.get("callee")),
        qualifiers,
        record
            .get("edge_added")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    );
    println!("      reason: {}", decision_reason(record));
    println!("      {}", resolution_note(record));
    println!("      {}", axes_note(record));
    println!("      fact_link={}", json_str(record.get("fact_link")));
    if let Some(code) = record
        .get("refusal_code")
        .and_then(serde_json::Value::as_str)
    {
        println!(
            "      refusal_code={} missing_fact={} explain={}",
            code,
            json_str(record.get("missing_fact")),
            json_str(record.get("explain"))
        );
    }
    if record
        .get("is_field_call")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        println!(
            "      receiver: {} type={} source={}",
            json_str(record.get("receiver")),
            json_str(record.get("receiver_type")),
            json_str(record.get("receiver_source"))
        );
    }
    println!(
        "      crate_source={} caller_crate={} target_crate={}",
        json_str(record.get("crate_source")),
        json_str(record.get("caller_crate")),
        json_str(record.get("target_crate"))
    );
    if let Some(candidates) = record
        .get("candidates")
        .and_then(serde_json::Value::as_array)
    {
        if !candidates.is_empty() {
            let names = candidates
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            println!("      candidates: [{names}]");
        }
    }
    if let Some(lookups) = record.get("lookups").and_then(serde_json::Value::as_array) {
        for lookup in lookups {
            println!(
                "      lookup: tier={} matched={} candidates={} keys=[{}]",
                json_str(lookup.get("tier")),
                lookup
                    .get("matched")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                lookup
                    .get("candidate_count")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0),
                json_keys(lookup.get("keys"))
            );
        }
    }
    if let Some(proxies) = record
        .get("proxy_candidates")
        .and_then(serde_json::Value::as_array)
    {
        for proxy in proxies {
            println!(
                "      proxy: owner_type={} method={} target={} basis=proxy_unique_method_owner fact_link=unique_name",
                json_str(proxy.get("owner_type")),
                json_str(proxy.get("method")),
                json_str(proxy.get("target"))
            );
        }
    }
}

fn callsite_json_value(
    snapshot: &Path,
    from: &str,
    to: Option<&str>,
    records: &[serde_json::Value],
) -> serde_json::Value {
    let mut out = serde_json::json!({
        "snapshot": snapshot.to_string_lossy(),
        "from": from,
        "to": to,
        "record_count": records.len(),
        "records": records,
    });
    if to.is_none() {
        let mut decision_counts = std::collections::BTreeMap::new();
        let mut resolution_counts = std::collections::BTreeMap::new();
        let mut fact_link_counts = std::collections::BTreeMap::new();
        let mut refusal_reasons = std::collections::BTreeMap::new();
        let mut proxy_candidate_count = 0usize;
        for record in records {
            *decision_counts
                .entry(json_str(record.get("decision")).to_string())
                .or_insert(0usize) += 1;
            *resolution_counts
                .entry(json_str(record.get("resolution")).to_string())
                .or_insert(0usize) += 1;
            *fact_link_counts
                .entry(json_str(record.get("fact_link")).to_string())
                .or_insert(0usize) += 1;
            if json_str(record.get("resolution")) == "refused" {
                let key = if has_lookup_tier(record, "receiver_conflict") {
                    "receiver_conflict"
                } else if has_lookup_tier(record, "field_std_name_refused") {
                    "std_name_refused"
                } else {
                    "complex_receiver_refused"
                };
                *refusal_reasons.entry(key.to_string()).or_insert(0usize) += 1;
            }
            proxy_candidate_count += record
                .get("proxy_candidates")
                .and_then(serde_json::Value::as_array)
                .map_or(0, Vec::len);
        }
        out["summary"] = serde_json::json!({
            "decision_counts": decision_counts,
            "resolution_counts": resolution_counts,
            "fact_link_counts": fact_link_counts,
            "refusal_reasons": refusal_reasons,
            "proxy_candidate_count": proxy_candidate_count,
        });
        // Back-compat: keep top-level decision_counts for existing readers.
        out["decision_counts"] = out["summary"]["decision_counts"].clone();
    }
    out
}

fn emit_json(
    snapshot: &Path,
    from: &str,
    to: Option<&str>,
    records: &[serde_json::Value],
) -> Result<(), CliError> {
    let out = callsite_json_value(snapshot, from, to, records);
    let text = serde_json::to_string(&out)
        .map_err(|err| CliError::Json(snapshot.to_string_lossy().to_string(), err.to_string()))?;
    println!("{text}");
    Ok(())
}

/// Shortest proven transitive path (`from -> ... -> to`) over `decision == "edge"`
/// rows in a scan snapshot, returning human-readable `file::name` labels.
fn shortest_transitive_path(
    snapshot: &Path,
    from_id: &str,
    to_id: &str,
) -> Result<Option<Vec<String>>, CliError> {
    let text = fs::read_to_string(snapshot)?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(snapshot.to_string_lossy().to_string(), e.to_string()))?;
    let mut labels: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(units) = value["units"].as_array() {
        for u in units {
            if let Some(id) = u["id"].as_str() {
                let fp = u["file_path"].as_str().unwrap_or("");
                let name = u["name"].as_str().unwrap_or("");
                labels.insert(id.to_string(), format!("{fp}::{name}"));
            }
        }
    }
    let mut fwd: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    if let Some(ev) = value["call_evidence"].as_array() {
        for row in ev {
            if row["decision"].as_str() != Some("edge") {
                continue;
            }
            if let (Some(f), Some(t)) = (row["from"].as_str(), row["to"].as_str()) {
                fwd.entry(f.to_string()).or_default().insert(t.to_string());
            }
        }
    }
    let mut visited = std::collections::HashSet::new();
    let mut parent: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut q = std::collections::VecDeque::new();
    visited.insert(from_id.to_string());
    q.push_back(from_id.to_string());
    while let Some(curr) = q.pop_front() {
        if curr == to_id && from_id != to_id {
            let mut chain = Vec::new();
            let mut cur = Some(curr.as_str());
            while let Some(id) = cur {
                chain.push(labels.get(id).cloned().unwrap_or_else(|| id.to_string()));
                cur = parent.get(id).map(|s| s.as_str());
            }
            chain.reverse();
            return Ok(Some(chain));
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
    Ok(None)
}

/// Explain one `(from, to)` call edge (direct or transitive) or an external
/// library capability path (`--to std::fs`) using scan evidence.
pub(crate) fn run_why_edge(
    from: &str,
    to: &str,
    snapshot: &Path,
    json: bool,
) -> Result<(), CliError> {
    let from = resolve_selector_id(from, snapshot)?;
    let to_resolved = resolve_selector_id(to, snapshot);

    // If `--to` is not an internal unit, check whether it matches an external library pipe.
    if to_resolved.is_err() {
        let text = fs::read_to_string(snapshot)?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| CliError::Json(snapshot.to_string_lossy().to_string(), e.to_string()))?;
        let pg = crate::pipes::PipeGraph::from_snapshot(&value);
        if let Some(chain) = pg.shortest_chain_for_unit_to_ext(&from, to) {
            if json {
                let out = serde_json::json!({
                    "snapshot": snapshot.to_string_lossy(),
                    "from": from,
                    "to_external": to,
                    "hops": chain.len().saturating_sub(2),
                    "proof_chain": chain,
                });
                println!(
                    "{}",
                    serde_json::to_string(&out).map_err(|e| CliError::Json(
                        snapshot.to_string_lossy().to_string(),
                        e.to_string()
                    ))?
                );
            } else {
                println!(
                    "lore why external pipe {from} -> {to} ({} hop(s)) from {}",
                    chain.len().saturating_sub(2),
                    snapshot.to_string_lossy()
                );
                println!("  {}", chain.join(" -> "));
            }
            return Ok(());
        }
    }

    let to = to_resolved?;
    let (records, transitive_path) = match edge_records(snapshot, &from, &to) {
        Ok(records) => (records, None),
        Err(err) => match shortest_transitive_path(snapshot, &from, &to)? {
            Some(chain) => (Vec::new(), Some(chain)),
            None => return Err(err),
        },
    };
    if json {
        if let Some(chain) = transitive_path {
            let out = serde_json::json!({
                "snapshot": snapshot.to_string_lossy(),
                "from": from,
                "to": to,
                "count": 0,
                "records": [],
                "transitive_hops": chain.len().saturating_sub(1),
                "transitive_path": chain,
            });
            println!(
                "{}",
                serde_json::to_string(&out).map_err(|e| CliError::Json(
                    snapshot.to_string_lossy().to_string(),
                    e.to_string()
                ))?
            );
            return Ok(());
        }
        return emit_json(snapshot, &from, Some(&to), &records);
    }
    println!(
        "lore why edge {from} -> {to} — {} record(s) from {}",
        records.len(),
        snapshot.to_string_lossy()
    );
    for (index, record) in records.iter().enumerate() {
        print_record(index, record);
    }
    if let Some(chain) = transitive_path {
        println!(
            "  no direct edge, but proven transitive path ({} hops): {}",
            chain.len().saturating_sub(1),
            chain.join(" -> ")
        );
    }
    Ok(())
}

/// Explain every call decision made by one caller, including decisions that
/// deliberately produced no edge. This is the "why is there no edge?" view.
pub(crate) fn run_why_callsite(from: &str, snapshot: &Path, json: bool) -> Result<(), CliError> {
    let from = resolve_selector_id(from, snapshot)?;
    let records = caller_records(snapshot, &from)?;
    if json {
        return emit_json(snapshot, &from, None, &records);
    }
    println!(
        "lore why caller {from} — {} decision(s) from {}",
        records.len(),
        snapshot.to_string_lossy()
    );
    let mut decision_counts = std::collections::BTreeMap::new();
    let mut resolution_counts = std::collections::BTreeMap::new();
    let mut fact_link_counts = std::collections::BTreeMap::new();
    let mut proxy_candidate_count = 0usize;
    for record in &records {
        *decision_counts
            .entry(json_str(record.get("decision")).to_string())
            .or_insert(0usize) += 1;
        *resolution_counts
            .entry(json_str(record.get("resolution")).to_string())
            .or_insert(0usize) += 1;
        *fact_link_counts
            .entry(json_str(record.get("fact_link")).to_string())
            .or_insert(0usize) += 1;
        proxy_candidate_count += record
            .get("proxy_candidates")
            .and_then(serde_json::Value::as_array)
            .map_or(0, Vec::len);
    }
    let fmt_counts = |counts: &std::collections::BTreeMap<String, usize>| {
        counts
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    println!("  decisions: {}", fmt_counts(&decision_counts));
    println!("  resolutions: {}", fmt_counts(&resolution_counts));
    println!("  fact_links: {}", fmt_counts(&fact_link_counts));
    if proxy_candidate_count > 0 {
        println!("  proxy_candidates: {proxy_candidate_count}");
    }
    for (index, record) in records.iter().enumerate() {
        print_record(index, record);
    }
    Ok(())
}

struct EmitCtx<'a> {
    rel: &'a str,
    unit_id: Option<&'a str>,
    repo: &'a Path,
    reasons: &'a [Reason],
    json: bool,
    origin: &'a str,
    recorded: Option<usize>,
    commit_count: usize,
}

/// Shared output for git-harvested and memory-stored reasons.
fn emit(ctx: &EmitCtx<'_>) -> Result<(), CliError> {
    let EmitCtx {
        rel,
        unit_id,
        repo,
        reasons,
        json,
        origin,
        recorded,
        commit_count,
    } = *ctx;
    if json {
        let out = serde_json::json!({
            "path": rel,
            "unit_id": unit_id,
            "repo": repo.to_string_lossy(),
            "origin": origin,
            "recorded": recorded,
            "commit_count": commit_count,
            "reasons": reasons,
        });
        let text = serde_json::to_string(&out)
            .map_err(|e| CliError::Json(rel.to_string(), e.to_string()))?;
        println!("{text}");
        return Ok(());
    }

    let subject = match unit_id {
        Some(id) => format!("{rel} (unit {id})"),
        None => rel.to_string(),
    };

    if reasons.is_empty() {
        println!("lore why: no reasons for {subject}");
        return Ok(());
    }

    let origin_note = match origin {
        "memory" => "from memory",
        "manual" => "from manual note",
        _ => "from git history",
    };
    let mut header = format!(
        "lore why {subject} — {} reason(s) {origin_note}",
        reasons.len()
    );
    if let Some(added) = recorded {
        header.push_str(&format!(" (recorded {added} new)"));
    }
    println!("{header}");
    for (i, reason) in reasons.iter().enumerate() {
        let author = reason
            .author
            .as_ref()
            .map(|id| id.as_str().chars().take(8).collect::<String>())
            .unwrap_or_else(|| "unknown".to_string());
        println!(
            "  [{}] {} conf={:.2} author={}",
            i + 1,
            source_label(reason.source),
            reason.confidence,
            author
        );
        println!("      {}", reason.text);
    }
    Ok(())
}

fn source_label(source: ReasonSource) -> &'static str {
    match source {
        ReasonSource::Comment => "comment",
        ReasonSource::CommitMessage => "commit",
        ReasonSource::Manual => "manual",
        ReasonSource::Inferred => "inferred",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_units::JsonUnit;

    fn temp_path(tag: &str, unit_id: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "lore_why_{}_{}_{}",
            tag,
            std::process::id(),
            unit_id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
        ))
    }

    fn snapshot_with(tag: &str, unit_id: &str, file_path: &str) -> PathBuf {
        let path = temp_path(tag, unit_id);
        let json = serde_json::json!({
            "units": [{
                "id": unit_id,
                "kind": "function",
                "name": "get",
                "file_path": file_path,
                "content_hash": "abc123"
            }]
        });
        fs::write(&path, json.to_string()).unwrap();
        path
    }

    fn memory_with(tag: &str, unit_id: &str, file_path: &str) -> PathBuf {
        let path = temp_path(tag, unit_id);
        let _ = fs::remove_dir_all(&path);
        let unit = JsonUnit {
            id: unit_id.to_string(),
            kind: "function".to_string(),
            name: "get".to_string(),
            file_path: file_path.to_string(),
            content_hash: "abc123".to_string(),

            frontend: None,

            root_path: None,
        };
        memory_store::append_from_scan(&path, &[unit], "aa11bb22cc33dd44", 1, &[], &[]).unwrap();
        path
    }

    #[test]
    fn rejects_escaping_paths_without_touching_git() {
        let err = resolve_target(Some("../escape.rs"), None, None, None).unwrap_err();
        assert!(matches!(err, CliError::InvalidPath(_)));
    }

    #[test]
    fn requires_a_complete_selection() {
        assert!(resolve_target(None, None, None, None).is_err());
        assert!(resolve_target(None, Some("id"), None, None).is_err());
        assert!(resolve_target(Some("a.rs"), Some("id"), None, None).is_err());
    }

    #[test]
    fn cannot_combine_snapshot_and_memory() {
        let snap = snapshot_with("both", "unit-123", "src/a.rs");
        let mem = memory_with("bothmem", "unit-123", "src/a.rs");
        assert!(resolve_target(None, Some("unit-123"), Some(&snap), Some(&mem)).is_err());
        let _ = fs::remove_file(snap);
        let _ = fs::remove_dir_all(mem);
    }

    #[test]
    fn resolves_a_unit_id_to_its_file_path() {
        let snap = snapshot_with("resolve", "unit-123", "src\\\\cache.rs");
        let (path, unit) = resolve_target(None, Some("unit-123"), Some(&snap), None).unwrap();
        assert_eq!(path, "src/cache.rs");
        assert_eq!(unit.as_deref(), Some("unit-123"));
        let _ = fs::remove_file(snap);
    }

    #[test]
    fn resolves_a_unit_id_from_memory() {
        let mem = memory_with("memory", "unit-123", "src\\\\cached.rs");
        let (path, unit) = resolve_target(None, Some("unit-123"), None, Some(&mem)).unwrap();
        assert_eq!(path, "src/cached.rs");
        assert_eq!(unit.as_deref(), Some("unit-123"));
        let _ = fs::remove_dir_all(mem);
    }

    #[test]
    fn unknown_unit_id_is_a_clear_error() {
        let snap = snapshot_with("unknown", "unit-123", "src/cache.rs");
        let err = resolve_target(None, Some("missing"), Some(&snap), None).unwrap_err();
        assert!(matches!(err, CliError::InvalidPath(_)));
        let _ = fs::remove_file(snap);
    }

    #[test]
    fn stored_reasons_are_used_without_touching_git() {
        // Pre-record a reason so run_why takes the memory-first branch.
        // `dir` points at a non-git temp folder: if git were consulted the
        // call would fail, so success proves the stored path was used.
        let mem = memory_with("stored", "unit-123", "src/cache.rs");
        memory_store::record_reasons(
            &mem,
            "unit-123",
            &[Reason::from_commit("cached for speed", None).unwrap()],
        )
        .unwrap();
        let no_git = std::env::temp_dir().join(format!(
            "lore_why_nogit_{}_{}",
            std::process::id(),
            "stored"
        ));
        let _ = fs::create_dir_all(&no_git);

        assert!(run_why(&WhyOptions {
            path: None,
            unit: Some("unit-123"),
            snapshot: None,
            memory: Some(&mem),
            dir: Some(&no_git),
            limit: 5,
            json: true,
            record: false,
            note: None,
        })
        .is_ok());

        let _ = fs::remove_dir_all(mem);
        let _ = fs::remove_dir_all(no_git);
    }

    #[test]
    fn record_requires_memory_and_unit() {
        // Defensive runtime check even though clap enforces it at the CLI.
        let err = run_why(&WhyOptions {
            path: Some("a.rs"),
            unit: None,
            snapshot: None,
            memory: None,
            dir: None,
            limit: 5,
            json: false,
            record: true,
            note: None,
        })
        .unwrap_err();
        assert!(matches!(err, CliError::InvalidPath(_)));
    }

    #[test]
    fn labels_all_reason_sources() {
        assert_eq!(source_label(ReasonSource::Comment), "comment");
        assert_eq!(source_label(ReasonSource::CommitMessage), "commit");
        assert_eq!(source_label(ReasonSource::Manual), "manual");
        assert_eq!(source_label(ReasonSource::Inferred), "inferred");
    }

    #[test]
    fn inferred_resolution_names_the_receiver_fact() {
        let record = serde_json::json!({
            "resolution": "inferred",
            "receiver": "cfg.inner",
            "receiver_type": "Engine",
            "receiver_source": "struct_field",
        });
        let note = resolution_note(&record);
        assert!(note.contains("receiver type Engine"), "{note}");
        assert!(note.contains("struct_field"), "{note}");
        assert!(note.contains("not full type inference"), "{note}");
    }

    #[test]
    fn refused_resolution_explains_the_absent_edge() {
        let record = serde_json::json!({
            "decision": "no_candidates",
            "resolution": "refused",
            "receiver": "LORE_LOGO.lines()",
        });
        let note = resolution_note(&record);
        let reason = decision_reason(&record);
        assert!(note.contains("no bare-name guess"), "{note}");
        assert!(reason.contains("refused"), "{reason}");
    }

    #[test]
    fn std_name_refusal_explains_the_absent_edge() {
        let record = serde_json::json!({
            "decision": "no_candidates",
            "resolution": "refused",
            "callee": "len",
            "receiver": "items",
            "lookups": [{ "tier": "field_std_name_refused", "keys": ["len"] }],
        });
        let note = resolution_note(&record);
        let reason = decision_reason(&record);
        assert!(note.contains("std-collection"), "{note}");
        assert!(
            reason.contains("same-named local method is not evidence"),
            "{reason}"
        );
    }

    fn evidence_snapshot(tag: &str) -> PathBuf {
        let path = temp_path(tag, "evidence");
        let json = serde_json::json!({
            "call_evidence": [
                {
                    "decision": "edge",
                    "from": "from-1",
                    "to": "to-1",
                    "callee": "render",
                    "qualifiers": ["b", "components"],
                    "resolution": "exact",
                    "edge_added": true,
                    "crate_source": "cargo_metadata",
                    "caller_crate": "a",
                    "target_crate": "b",
                    "lookups": [
                        {
                            "tier": "written_path",
                            "keys": ["b::components::render"],
                            "candidate_count": 1,
                            "matched": true
                        }
                    ]
                },
                {
                    "decision": "edge",
                    "from": "from-2",
                    "to": "to-2",
                    "callee": "other",
                    "qualifiers": [],
                    "resolution": "heuristic",
                    "edge_added": true,
                    "crate_source": "cargo_metadata",
                    "caller_crate": "a",
                    "target_crate": "a",
                    "lookups": []
                },
                {
                    "decision": "no_candidates",
                    "from": "from-1",
                    "to": null,
                    "callee": "to_string",
                    "qualifiers": [],
                    "resolution": "heuristic",
                    "candidates": [],
                    "edge_added": false,
                    "crate_source": "cargo_metadata",
                    "caller_crate": "a",
                    "target_crate": null,
                    "lookups": []
                },
                {
                    "decision": "ambiguous",
                    "from": "from-1",
                    "to": null,
                    "callee": "render",
                    "qualifiers": ["b"],
                    "resolution": "exact",
                    "candidates": ["to-1", "to-3"],
                    "edge_added": false,
                    "crate_source": "cargo_metadata",
                    "caller_crate": "a",
                    "target_crate": null,
                    "lookups": []
                }
            ]
        });
        fs::write(&path, json.to_string()).unwrap();
        path
    }

    #[test]
    fn edge_records_filter_exactly_by_from_and_to() {
        let snap = evidence_snapshot("edges");
        let records = edge_records(&snap, "from-1", "to-1").unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(json_str(records[0].get("callee")), "render");
        assert!(edge_records(&snap, "from-1", "to-2").is_err());
        let _ = fs::remove_file(snap);
    }

    #[test]
    fn caller_records_include_decisions_that_emitted_no_edge() {
        let snap = evidence_snapshot("caller");
        let records = caller_records(&snap, "from-1").unwrap();
        assert_eq!(records.len(), 3);
        let decisions: Vec<&str> = records
            .iter()
            .map(|record| json_str(record.get("decision")))
            .collect();
        assert_eq!(decisions, vec!["edge", "no_candidates", "ambiguous"]);
        assert!(caller_records(&snap, "missing").is_err());
        let _ = fs::remove_file(snap);
    }

    #[test]
    fn decision_reason_explains_absent_edges() {
        let snap = evidence_snapshot("reasons");
        let records = caller_records(&snap, "from-1").unwrap();
        assert!(decision_reason(&records[0]).contains("Calls edge inserted"));
        assert!(decision_reason(&records[1]).contains("no index key"));
        assert!(decision_reason(&records[2]).contains("2 candidates"));

        assert!(resolution_note(&records[0]).contains("exact"));
        assert!(resolution_note(&records[1]).contains("receiver type unknown"));
        let _ = fs::remove_file(snap);
    }

    #[test]
    fn axes_note_is_total_and_names_the_strategy_and_outcome() {
        let combinations = [
            ("exact", "edge"),
            ("exact", "no_candidates"),
            ("exact", "ambiguous"),
            ("exact", "recursive"),
            ("inferred", "edge"),
            ("inferred", "no_candidates"),
            ("inferred", "ambiguous"),
            ("inferred", "recursive"),
            ("heuristic", "edge"),
            ("heuristic", "no_candidates"),
            ("heuristic", "ambiguous"),
            ("heuristic", "recursive"),
            ("refused", "no_candidates"),
            ("refused", "ambiguous"),
            ("refused", "recursive"),
            ("refused", "edge"),
        ];
        for (strategy, outcome) in combinations {
            let record = serde_json::json!({
                "resolution": strategy,
                "decision": outcome,
                "fact_link": "none",
            });
            let note = axes_note(&record);
            assert!(
                !note.contains("unknown strategy/outcome"),
                "undocumented combination: {strategy}/{outcome}"
            );
            assert!(
                note.contains(&format!("strategy={strategy} outcome={outcome}")),
                "axes not named for {strategy}/{outcome}: {note}"
            );
        }

        let no_guess = serde_json::json!({
            "resolution": "heuristic",
            "decision": "no_candidates",
            "fact_link": "none",
        });
        assert!(axes_note(&no_guess).contains("no guessed edge was accepted"));
        let inconsistent = serde_json::json!({
            "resolution": "refused",
            "decision": "edge",
            "fact_link": "none",
        });
        assert!(axes_note(&inconsistent).contains("INCONSISTENT"));
    }

    #[test]
    fn callsite_json_reports_decision_counts() {
        let snap = evidence_snapshot("counts");
        let records = caller_records(&snap, "from-1").unwrap();
        let out = callsite_json_value(&snap, "from-1", None, &records);
        assert_eq!(out["record_count"], 3);
        assert_eq!(out["decision_counts"]["edge"], 1);
        assert_eq!(out["decision_counts"]["no_candidates"], 1);
        assert_eq!(out["decision_counts"]["ambiguous"], 1);
        assert_eq!(out["summary"]["decision_counts"]["edge"], 1);
        assert_eq!(out["summary"]["resolution_counts"]["exact"], 2);
        assert_eq!(out["summary"]["resolution_counts"]["heuristic"], 1);
        let _ = fs::remove_file(snap);
    }

    #[test]
    fn callsite_json_summary_is_optional_and_backcompat() {
        let snap = evidence_snapshot("compat");
        let records = caller_records(&snap, "from-1").unwrap();
        let out = callsite_json_value(&snap, "from-1", None, &records);
        assert!(out.get("decision_counts").is_some());
        assert!(out.get("summary").is_some());
        assert_eq!(out["summary"]["decision_counts"], out["decision_counts"]);
        let edge = callsite_json_value(&snap, "from-1", Some("to-1"), &records);
        assert!(edge.get("summary").is_none());
        assert!(edge.get("decision_counts").is_none());
        let _ = fs::remove_file(snap);
    }

    #[test]
    fn missing_call_evidence_is_a_clear_error() {
        let snap = temp_path("noedges", "evidence");
        fs::write(&snap, r#"{"units":[]}"#).unwrap();
        let err = edge_records(&snap, "a", "b").unwrap_err();
        assert!(matches!(err, CliError::NotScanJson(_)));
        let _ = fs::remove_file(snap);
    }
}
