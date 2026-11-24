//! End-to-end regressions for call-decision soundness.
//!
//! Each test builds a tiny throwaway workspace outside the repository, runs
//! the real `lore scan` binary, and asserts on `call_evidence`. These fixtures
//! are deliberately not added to the frozen evidence corpus: they exercise
//! decisions that must stay absent, and their temporary paths would make the
//! frozen manifest machine-specific.

use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn scan(label: &str, files: &[(&str, &str)]) -> Value {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lore_soundness_{}_{}_{}",
        label,
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    for (rel, body) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture parent");
        }
        fs::write(path, body).expect("write fixture file");
    }
    let out = dir.join("scan.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .arg("scan")
        .arg("--root")
        .arg(&dir)
        .arg(&dir)
        .arg("--all-rs")
        .arg("--max-hotspots")
        .arg("0")
        .arg("--out")
        .arg(&out)
        .status()
        .expect("run lore scan");
    assert!(status.success(), "lore scan failed for {label}");
    let text = fs::read_to_string(&out).expect("read scan output");
    let value: Value = serde_json::from_str(&text).expect("parse scan output");
    // Keep the fixture available for debugging on failure, but avoid leaving
    // large temporary trees behind after a successful assertion run.
    let _ = fs::remove_dir_all(&dir);
    value
}

fn unit_name(scan: &Value, id: Option<&str>) -> Option<String> {
    let id = id?;
    scan["units"]
        .as_array()?
        .iter()
        .find(|unit| unit["id"].as_str() == Some(id))
        .and_then(|unit| unit["name"].as_str())
        .map(str::to_string)
}

fn evidence_for<'a>(scan: &'a Value, caller: &str) -> Vec<&'a Value> {
    scan["call_evidence"]
        .as_array()
        .expect("call_evidence array")
        .iter()
        .filter(|record| {
            unit_name(scan, record["from"].as_str()).as_deref() == Some(caller)
        })
        .collect()
}

fn tiers(record: &Value) -> Vec<(&str, bool)> {
    record["lookups"]
        .as_array()
        .expect("lookups array")
        .iter()
        .map(|lookup| {
            (
                lookup["tier"].as_str().expect("lookup tier"),
                lookup["matched"].as_bool().unwrap_or(false),
            )
        })
        .collect()
}

#[test]
fn typed_receiver_cannot_bind_a_free_function() {
    let scan = scan(
        "typed_receiver",
        &[(
            "src/lib.rs",
            "pub struct Foo;\npub fn run() {}\npub fn typed_caller(x: Foo) { x.run(); }\n",
        )],
    );
    let records = evidence_for(&scan, "typed_caller");
    assert_eq!(records.len(), 1, "one call site");
    let record = records[0];
    assert_eq!(record["decision"], "no_candidates");
    assert_eq!(record["resolution"], "inferred");
    assert_eq!(record["edge_added"], false);
    assert_eq!(record["receiver_type"], "Foo");
    assert!(tiers(record).iter().any(|(tier, _)| *tier == "receiver_parameter"));
    assert!(
        !tiers(record).iter().any(|(tier, _)| *tier == "bare_name"),
        "a written receiver must never fall back to a free function"
    );
}

#[test]
fn conflicting_receiver_facts_refuse_instead_of_guessing() {
    let scan = scan(
        "receiver_conflict",
        &[(
            "src/lib.rs",
            "pub struct Foo;\npub struct Bar;\npub fn run() {}\n\
             pub fn conflict_caller() {\n\
             \x20   let x: Foo = Foo;\n\
             \x20   let x: Bar = Bar;\n\
             \x20   x.run();\n\
             }\n",
        )],
    );
    let records = evidence_for(&scan, "conflict_caller");
    assert_eq!(records.len(), 1, "one call site");
    let record = records[0];
    assert_eq!(record["decision"], "no_candidates");
    assert_eq!(record["resolution"], "refused");
    assert_eq!(record["edge_added"], false);
    assert_eq!(record["fact_link"], "none");
    assert!(
        tiers(record).iter().any(|(tier, _)| *tier == "receiver_conflict"),
        "conflicting written types must be visible in the decision trace"
    );
}

#[test]
fn crate_root_miss_does_not_cross_into_another_crate() {
    let scan = scan(
        "crate_root",
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
            ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("b/Cargo.toml", "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("a/src/lib.rs", "pub fn root_fallback() { crate::absent(); }\n"),
            ("b/src/lib.rs", "pub fn absent() {}\n"),
        ],
    );
    let records = evidence_for(&scan, "root_fallback");
    assert_eq!(records.len(), 1, "one call site");
    let record = records[0];
    assert_eq!(record["callee"], "absent");
    assert_eq!(record["caller_crate"], "a");
    assert_eq!(record["decision"], "no_candidates");
    assert_eq!(record["edge_added"], false);
    assert!(record["to"].is_null());
    assert!(record["target_crate"].is_null());
    assert!(
        tiers(record).iter().all(|(_, matched)| !*matched),
        "no tier may claim a candidate from another crate"
    );
}

#[test]
fn vendored_path_fallback_is_not_labeled_cargo_metadata() {
    let scan = scan(
        "crate_source",
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
            ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("b/Cargo.toml", "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("a/src/lib.rs", "pub fn anchor() {}\n"),
            ("b/src/lib.rs", "pub fn absent() {}\n"),
            (
                "a/vendor/other/src/foo.rs",
                "pub fn rogue() { crate::absent(); }\n",
            ),
        ],
    );
    let records = evidence_for(&scan, "rogue");
    assert_eq!(records.len(), 1, "one call site");
    let record = records[0];
    assert_eq!(record["caller_crate"], "other");
    assert_eq!(
        record["crate_source"], "path_fallback",
        "a vendored file has no Cargo target of its own"
    );
}

#[test]
fn relative_root_keeps_cargo_metadata_crate_identity() {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lore_root_spelling_{}_{}",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    for (rel, body) in [
        ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
        ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("a/src/lib.rs", "pub fn helper() {}\npub fn caller() { helper(); }\n"),
    ] {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let run = |root: &str, out: &str, cwd: bool| {
        let out_path = dir.join(out);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lore"));
        cmd.arg("scan")
            .arg("--root")
            .arg(root)
            .arg(root)
            .arg("--max-hotspots")
            .arg("0")
            .arg("--out")
            .arg(&out_path);
        if cwd {
            cmd.current_dir(&dir);
        }
        assert!(cmd.status().expect("run lore scan").success());
        serde_json::from_str::<Value>(&fs::read_to_string(&out_path).unwrap()).unwrap()
    };
    let absolute = run(dir.to_str().unwrap(), "absolute.json", false);
    let relative = run(".", "relative.json", true);
    let pick = |value: &Value| {
        value["call_evidence"]
            .as_array()
            .unwrap()
            .iter()
            .find(|record| record["callee"].as_str() == Some("helper"))
            .unwrap()
            .clone()
    };
    let a = pick(&absolute);
    let r = pick(&relative);
    assert_eq!(r["caller_crate"], a["caller_crate"], "root spelling must not change crate identity");
    assert_eq!(r["crate_source"], a["crate_source"], "root spelling must not change evidence basis");
    assert_eq!(r["crate_source"], "cargo_metadata");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_outside_every_crate_is_not_labeled_cargo_metadata() {
    let scan = scan(
        "outside_crate",
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
            ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("a/src/lib.rs", "pub fn anchor() {}\n"),
            ("tools/foo.rs", "pub fn rogue() { absent(); }\n"),
        ],
    );
    assert_eq!(scan["cargo_metadata_available"], true);
    let records = evidence_for(&scan, "rogue");
    assert_eq!(records.len(), 1, "one call site");
    assert!(records[0]["caller_crate"].is_null());
    assert_eq!(
        records[0]["crate_source"], "path_fallback",
        "no crate name means no Cargo-backed identity"
    );
}

#[test]
fn foreign_path_cannot_use_a_caller_crate_reexport() {
    let scan = scan(
        "foreign_reexport",
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n"),
            ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("b/Cargo.toml", "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (
                "a/src/lib.rs",
                "pub fn foreign_reexport() { b::m::item(); }\n\
                 pub mod real { pub fn item() {} }\n\
                 pub mod m;\n",
            ),
            ("a/src/m.rs", "pub use crate::real::item;\n"),
            ("b/src/lib.rs", "pub fn anchor() {}\npub mod m { pub fn other() {} }\n"),
        ],
    );
    let records = evidence_for(&scan, "foreign_reexport");
    assert_eq!(records.len(), 1, "one call site");
    let record = records[0];
    assert_eq!(record["callee"], "item");
    assert_eq!(record["caller_crate"], "a");
    assert_eq!(record["decision"], "no_candidates");
    assert_eq!(record["edge_added"], false);
    assert!(record["to"].is_null());
    assert!(
        tiers(record)
            .iter()
            .all(|(tier, matched)| !(tier.starts_with("reexport") && *matched)),
        "a caller-crate re-export is not evidence for a foreign path"
    );
}

#[test]
fn closure_local_import_does_not_leak_to_the_enclosing_function() {
    let scan = scan(
        "closure_scope",
        &[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n"),
            ("a/Cargo.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (
                "a/src/lib.rs",
                "use crate::two::run;\n\
                 pub fn alias_leak() {\n\
                 \x20   let f = || { use crate::one::run; run(); };\n\
                 \x20   run();\n\
                 \x20   f();\n\
                 }\n\
                 pub mod one { pub fn run() {} }\n\
                 pub mod two { pub fn run() {} }\n",
            ),
        ],
    );
    let mut runs: Vec<&Value> = evidence_for(&scan, "alias_leak")
        .into_iter()
        .filter(|record| record["callee"] == "run")
        .collect();
    runs.sort_by_key(|record| {
        record["lookups"][0]["keys"][0]
            .as_str()
            .unwrap_or("")
            .to_string()
    });
    assert_eq!(runs.len(), 2, "one call inside and one outside the closure");
    let keys: Vec<String> = runs
        .iter()
        .map(|record| {
            record["lookups"]
                .as_array()
                .and_then(|lookups| {
                    lookups
                        .iter()
                        .find(|lookup| lookup["tier"] == "use_alias_path")
                })
                .and_then(|lookup| lookup["keys"][0].as_str())
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert!(keys.iter().any(|key| key == "a::one::run"), "inside: {keys:?}");
    assert!(keys.iter().any(|key| key == "a::two::run"), "outside: {keys:?}");
}
