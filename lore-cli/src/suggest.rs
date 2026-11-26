//! Proxy-only follow-ups derived from the scan evidence side table.
//!
//! This command never rescans, never touches git, and never edits the graph.
//! It only reformats `proxy_candidates` that resolution deliberately kept out
//! of `graph_hash`. Every row is labeled as a unique-name proxy so a caller
//! cannot mistake it for a written receiver fact.

use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::error::CliError;

fn label_of(units: &[Value], id: &str) -> String {
    units
        .iter()
        .find(|unit| unit["id"].as_str() == Some(id))
        .map(|unit| {
            format!(
                "{}::{}",
                unit["file_path"].as_str().unwrap_or("?"),
                unit["name"].as_str().unwrap_or("?")
            )
        })
        .unwrap_or_else(|| id.to_string())
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("unknown")
}

/// Read `call_evidence.proxy_candidates` from an existing snapshot and print
/// only explicitly labeled proxy candidates. An empty result is a valid answer.
pub(crate) fn run_suggest(snapshot: &Path, json: bool) -> Result<(), CliError> {
    let text = fs::read_to_string(snapshot)?;
    let scan: Value = serde_json::from_str(&text)
        .map_err(|err| CliError::Json(snapshot.to_string_lossy().to_string(), err.to_string()))?;
    let records = scan
        .get("call_evidence")
        .and_then(Value::as_array)
        .ok_or_else(|| CliError::NotScanJson(snapshot.to_string_lossy().to_string()))?;
    let units = scan["units"].as_array().map(Vec::as_slice).unwrap_or(&[]);

    let mut rows: Vec<Value> = Vec::new();
    for record in records {
        let Some(proxies) = record.get("proxy_candidates").and_then(Value::as_array) else {
            continue;
        };
        for proxy in proxies {
            let target = str_of(proxy, "target").to_string();
            let accepted = record["edge_added"].as_bool().unwrap_or(false)
                && record["to"].as_str() == Some(target.as_str());
            rows.push(serde_json::json!({
                "from": str_of(record, "from"),
                "from_label": label_of(units, str_of(record, "from")),
                "callee": str_of(record, "callee"),
                "receiver": record["receiver"].as_str().unwrap_or("(none)"),
                "resolution": str_of(record, "resolution"),
                "decision": str_of(record, "decision"),
                "target": target,
                "target_label": label_of(units, &target),
                "owner_type": str_of(proxy, "owner_type"),
                "method": str_of(proxy, "method"),
                "basis": "proxy_unique_method_owner",
                "fact_link": "unique_name",
                "accepted": accepted,
            }));
        }
    }
    rows.sort_by(|a, b| {
        str_of(a, "from")
            .cmp(str_of(b, "from"))
            .then_with(|| str_of(a, "callee").cmp(str_of(b, "callee")))
            .then_with(|| str_of(a, "target").cmp(str_of(b, "target")))
    });

    if json {
        let out = serde_json::json!({
            "snapshot": snapshot.to_string_lossy().to_string(),
            "basis": "proxy_unique_method_owner",
            "fact_link": "unique_name",
            "warning": "name-only proxy; not a written receiver fact and not used to insert an edge",
            "count": rows.len(),
            "candidates": rows,
        });
        println!(
            "{}",
            serde_json::to_string(&out).map_err(|err| CliError::Json(
                snapshot.to_string_lossy().to_string(),
                err.to_string()
            ))?
        );
    } else {
        println!(
            "suggest: {} proxy candidate(s) from {} (unique method owner only; not proven facts)",
            rows.len(),
            snapshot.display()
        );
        for row in &rows {
            println!(
                "  {} -> {}.{} | proxy=unique_method_owner fact_link=unique_name owner={} target={} accepted={}",
                str_of(row, "from_label"),
                str_of(row, "receiver"),
                str_of(row, "callee"),
                str_of(row, "owner_type"),
                str_of(row, "target_label"),
                row["accepted"].as_bool().unwrap_or(false),
            );
        }
    }
    Ok(())
}
