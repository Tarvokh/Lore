use std::fs;
use std::path::Path;

use crate::error::CliError;
use crate::json_units::{JsonUnit, HistoryEvent};
use serde_json;

pub(crate) fn run_history(unit_id: &str, dir: &Path, json: bool) -> Result<(), CliError> {
    if !dir.exists() || !dir.is_dir() {
        return Err(CliError::PathNotFound(dir.to_string_lossy().to_string()));
    }
    let unit_id = unit_id.trim();
    if unit_id.is_empty() {
        return Err(CliError::InvalidPath("empty UNIT_ID".to_string()));
    }

    let mut entries: Vec<String> = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| CliError::Io(e))? {
        let entry = entry.map_err(CliError::Io)?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let filename = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        entries.push(filename);
    }
    entries.sort();

    let mut snapshots: Vec<(String, Vec<JsonUnit>)> = Vec::new();
    for filename in &entries {
        let path = dir.join(filename);
        let text = fs::read_to_string(&path).map_err(CliError::Io)?;
        let value: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => {
                eprintln!("warn: skip {filename}: not a scan snapshot");
                continue;
            }
        };
        let units_array = match value.get("units") {
            Some(a) => a,
            None => {
                eprintln!("warn: skip {filename}: not a scan snapshot");
                continue;
            }
        };
        let units = match units_array.as_array() {
            Some(a) => a,
            None => {
                eprintln!("warn: skip {filename}: not a scan snapshot");
                continue;
            }
        };
        let parsed: Result<Vec<JsonUnit>, _> = units.iter().map(|v| {
            serde_json::from_value(v.clone())
                .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))
        }).collect();
        match parsed {
            Ok(u) => snapshots.push((filename.clone(), u)),
            Err(_) => {
                eprintln!("warn: skip {filename}: not a scan snapshot");
                continue;
            }
        }
    }

    if snapshots.is_empty() {
        return Err(CliError::NotScanJson(dir.to_string_lossy().to_string()));
    }

    let snapshots_count = snapshots.len();

    let mut events: Vec<HistoryEvent> = Vec::new();
    let mut prev_present = false;
    let mut prev_hash: Option<String> = None;
    let mut first_seen: Option<String> = None;
    let mut last_seen: Option<String> = None;
    let mut found = false;

    for (filename, ref units) in &snapshots {
        let unit = units.iter().find(|u| u.id == unit_id);
        match unit {
            Some(u) => {
                found = true;
                if first_seen.is_none() {
                    first_seen = Some(filename.clone());
                }
                last_seen = Some(filename.clone());
                let state = if !prev_present {
                    "new".to_string()
                } else if prev_hash.as_ref() == Some(&u.content_hash) {
                    "stable".to_string()
                } else {
                    "changed".to_string()
                };
                events.push(HistoryEvent {
                    file: filename.clone(),
                    state: state.clone(),
                    content_hash: Some(u.content_hash.clone()),
                    file_path: Some(u.file_path.clone()),
                    name: Some(u.name.clone()),
                    kind: Some(u.kind.clone()),
                });
                prev_present = true;
                prev_hash = Some(u.content_hash.clone());
            }
            None => {
                if prev_present {
                    events.push(HistoryEvent {
                        file: filename.clone(),
                        state: "gone".to_string(),
                        content_hash: None,
                        file_path: None,
                        name: None,
                        kind: None,
                    });
                }
                prev_present = false;
                prev_hash = None;
            }
        }
    }

if !found {
        println!("LORE history");
        println!("id: {unit_id}");
        println!("dir: {}", dir.to_string_lossy());
        println!("snapshots: {snapshots_count}");
        println!("first_seen: (never)");
        println!("last_seen: (never)");
        println!();
        println!("unit not found in any snapshot");
        return Ok(());
    }

let first_seen_str = first_seen.as_ref().cloned().unwrap_or_else(|| "(never)".to_string());
    let last_seen_str = last_seen.as_ref().cloned().unwrap_or_else(|| "(never)".to_string());

    if json {
        let first_seen_cloned = first_seen;
        let last_seen_cloned = last_seen;
        let out = serde_json::json!({
            "id": unit_id,
            "dir": dir.to_string_lossy().to_string(),
            "snapshots": snapshots_count,
            "first_seen": first_seen_cloned,
            "last_seen": last_seen_cloned,
            "events": events,
        });
        println!("{}", serde_json::to_string(&out)
            .map_err(|e| CliError::Json(dir.to_string_lossy().to_string(), e.to_string()))?);
        return Ok(());
    }

    println!("LORE history");
    println!("id: {unit_id}");
    println!("dir: {}", dir.to_string_lossy());
    println!("snapshots: {snapshots_count}");
    println!("first_seen: {first_seen_str}");
    println!("last_seen: {last_seen_str}");
    println!();
    println!("timeline:");
    let mut prev_hash_for_text: Option<String> = None;
    for event in &events {
        match event.state.as_str() {
            "new" => {
                println!("{}: new     hash={} path={}",
                    event.file,
                    event.content_hash.as_deref().unwrap_or("<unknown>"),
                    event.file_path.as_deref().unwrap_or("<unknown>"));
                prev_hash_for_text = event.content_hash.clone();
            }
            "stable" => {
                println!("{}: stable  hash={} path={}",
                    event.file,
                    event.content_hash.as_deref().unwrap_or("<unknown>"),
                    event.file_path.as_deref().unwrap_or("<unknown>"));
                prev_hash_for_text = event.content_hash.clone();
            }
            "changed" => {
                let was = prev_hash_for_text.as_deref().unwrap_or("<unknown>");
                println!("{}: changed hash={} (was {}) path={}",
                    event.file,
                    event.content_hash.as_deref().unwrap_or("<unknown>"),
                    was,
                    event.file_path.as_deref().unwrap_or("<unknown>"));
                prev_hash_for_text = event.content_hash.clone();
            }
            "gone" => {
                println!("{}: gone", event.file);
            }
            _ => {}
        }
    }

    Ok(())
}


#[cfg(test)]
mod tests {
    use super::*;
use crate::json_units::index_units;

    #[test]
    fn index_units_basic() {
        let units = vec![
            JsonUnit { id: "a".into(), kind: "struct".into(), name: "Foo".into(), file_path: "a.rs".into(), content_hash: "h1".into() },
        ];
        let map = index_units(&units).unwrap();
        assert_eq!(map.len(), 1);
    }
}
