//! `lore drift`: architectural changes across stored memory snapshots.

use std::path::Path;

use crate::error::CliError;
use crate::memory_store;

pub(crate) fn run_drift(memory: &Path, json: bool) -> Result<(), CliError> {
    let events = memory_store::drift_view(memory)?;

    if json {
        let out = serde_json::json!({
            "memory": memory.to_string_lossy(),
            "event_count": events.len(),
            "events": events,
        });
        let text = serde_json::to_string(&out)
            .map_err(|e| CliError::Json(memory.to_string_lossy().to_string(), e.to_string()))?;
        println!("{text}");
        return Ok(());
    }

    println!("LORE drift");
    println!("memory: {}", memory.to_string_lossy());
    println!("events: {}", events.len());
    println!();
    if events.is_empty() {
        println!("no snapshots recorded yet");
        return Ok(());
    }
    for event in &events {
        println!(
            "#{} {}: {} {}",
            event.snapshot, event.id, event.event, event.detail
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_units::JsonUnit;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lore_drift_{}_{}_{}",
            tag,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn unit() -> JsonUnit {
        JsonUnit {
            id: "u1".to_string(),
            kind: "function".to_string(),
            name: "get".to_string(),
            file_path: "src/a.rs".to_string(),
            content_hash: "h1".to_string(),
            frontend: None,
            root_path: None,
        }
    }

    #[test]
    fn drift_reports_package_and_edge_changes() {
        let dir = temp_dir("changes");
        memory_store::append_from_scan(
            &dir,
            &[unit()],
            "aa11bb22cc33dd44",
            1,
            &["tira-api".to_string(), "tira-store".to_string()],
            &[("tira-api".to_string(), "tira-store".to_string())],
        )
        .unwrap();
        memory_store::append_from_scan(
            &dir,
            &[unit()],
            "ff00ee11dd22cc33",
            2,
            &[
                "tira-api".to_string(),
                "tira-store".to_string(),
                "tira-vault".to_string(),
            ],
            &[
                ("tira-api".to_string(), "tira-store".to_string()),
                ("tira-api".to_string(), "tira-vault".to_string()),
            ],
        )
        .unwrap();

        assert!(run_drift(&dir, false).is_ok());
        let events = memory_store::drift_view(&dir).unwrap();
        let kinds: Vec<&str> = events.iter().map(|e| e.event.as_str()).collect();
        assert!(kinds.contains(&"baseline"), "{kinds:?}");
        assert!(kinds.contains(&"package_added"), "{kinds:?}");
        assert!(kinds.contains(&"edge_added"), "{kinds:?}");
        assert!(kinds.contains(&"graph_changed"), "{kinds:?}");
        assert!(!kinds.contains(&"package_removed"), "{kinds:?}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn package_only_change_is_visible_even_when_graph_hash_is_equal() {
        let dir = temp_dir("pkgonly");
        let hash = "aa11bb22cc33dd44";
        memory_store::append_from_scan(&dir, &[unit()], hash, 1, &[], &[]).unwrap();
        memory_store::append_from_scan(&dir, &[unit()], hash, 1, &["new-crate".to_string()], &[])
            .unwrap();

        let events = memory_store::drift_view(&dir).unwrap();
        let kinds: Vec<&str> = events.iter().map(|e| e.event.as_str()).collect();
        assert!(kinds.contains(&"baseline"), "{kinds:?}");
        assert!(kinds.contains(&"package_added"), "{kinds:?}");
        assert!(!kinds.contains(&"graph_changed"), "{kinds:?}");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn drift_on_empty_memory_is_not_an_error() {
        let dir = temp_dir("empty");
        assert!(run_drift(&dir, false).is_ok());
        assert!(run_drift(&dir, true).is_ok());
        let _ = fs::remove_dir_all(dir);
    }
}
