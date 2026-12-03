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

use lore_ir::{UnitId, UnitKind};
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
        .filter(|record| unit_name(scan, record["from"].as_str()).as_deref() == Some(caller))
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

fn function_id(scope: Option<&str>, name: &str) -> String {
    UnitId::from_stable_parts_scoped(UnitKind::Function, "src/lib.rs", name, scope)
        .as_str()
        .to_string()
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
    assert!(tiers(record)
        .iter()
        .any(|(tier, _)| *tier == "receiver_parameter"));
    assert!(
        !tiers(record).iter().any(|(tier, _)| *tier == "bare_name"),
        "a written receiver must never fall back to a free function"
    );
}

#[test]
fn same_scope_let_shadowing_uses_latest_visible_binding() {
    // Rust semantics: second `let x` shadows first, so x.run() resolves to Bar.
    let scan = scan(
        "receiver_shadow",
        &[(
            "src/lib.rs",
            "pub struct Foo;\npub struct Bar;\nimpl Bar { pub fn run(&self) {} }\n\
             pub fn shadow_caller() {\n\
             \x20   let x: Foo = Foo;\n\
             \x20   let x: Bar = Bar;\n\
             \x20   x.run();\n\
             }\n",
        )],
    );
    let records = evidence_for(&scan, "shadow_caller");
    assert_eq!(records.len(), 1, "one call site");
    let record = records[0];
    assert_eq!(record["decision"], "edge");
    assert_eq!(record["resolution"], "inferred");
    assert_eq!(record["edge_added"], true);
    assert_eq!(record["receiver_type"], "Bar");
}

#[test]
fn crate_root_miss_does_not_cross_into_another_crate() {
    let scan = scan(
        "crate_root",
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
            ),
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "b/Cargo.toml",
                "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "a/src/lib.rs",
                "pub fn root_fallback() { crate::absent(); }\n",
            ),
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
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
            ),
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "b/Cargo.toml",
                "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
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
    let dir =
        std::env::temp_dir().join(format!("lore_root_spelling_{}_{}", std::process::id(), seq));
    let _ = fs::remove_dir_all(&dir);
    for (rel, body) in [
        (
            "Cargo.toml",
            "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n",
        ),
        (
            "a/Cargo.toml",
            "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        ),
        (
            "a/src/lib.rs",
            "pub fn helper() {}\npub fn caller() { helper(); }\n",
        ),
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
    assert_eq!(
        r["caller_crate"], a["caller_crate"],
        "root spelling must not change crate identity"
    );
    assert_eq!(
        r["crate_source"], a["crate_source"],
        "root spelling must not change evidence basis"
    );
    assert_eq!(r["crate_source"], "cargo_metadata");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn file_outside_every_crate_is_not_labeled_cargo_metadata() {
    let scan = scan(
        "outside_crate",
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n",
            ),
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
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
fn shadowed_let_rebindings_do_not_create_false_edges() {
    let scan = scan(
        "shadow_rebind",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B; pub struct C;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
impl C { pub fn ping(&self) {} }
pub fn param_shadow(x: A, b: B, c: C) {
    x.ping();
    let x = b;
    x.ping();
    let x = c;
    x.ping();
}
pub fn mut_shadow(a: A, b: B) {
    let mut x = a;
    x.ping();
    {
        let x = b;
        x.ping();
    }
    x.ping();
    let x = b;
    x.ping();
}
pub fn alias_confuse(a: A, b: B) {
    let x = a;
    let y = x;
    let x = b;
    y.ping();
    x.ping();
}
"#,
        )],
    );
    let find = |caller: &str, recv: &str| -> Vec<Value> {
        scan["call_evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| {
                let from = scan["units"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|u| u["id"] == r["from"])
                    .and_then(|u| u.get("name"))
                    .and_then(|v| v.as_str());
                from == Some(caller) && r.get("receiver").and_then(|v| v.as_str()) == Some(recv)
            })
            .cloned()
            .collect()
    };
    let ps = find("param_shadow", "x");
    assert_eq!(ps.len(), 3);
    assert!(ps
        .iter()
        .all(|r| r["decision"] == "edge" && r["edge_added"] == true));
    assert_eq!(
        ps[0].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
    assert_eq!(
        ps[1].get("receiver_type").and_then(|v| v.as_str()),
        Some("B")
    );
    assert_eq!(
        ps[2].get("receiver_type").and_then(|v| v.as_str()),
        Some("C")
    );

    let ms = find("mut_shadow", "x");
    assert_eq!(ms.len(), 4);
    assert!(ms
        .iter()
        .all(|r| r["decision"] == "edge" && r["edge_added"] == true));
    assert_eq!(
        ms[0].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
    assert_eq!(
        ms[1].get("receiver_type").and_then(|v| v.as_str()),
        Some("B")
    );
    assert_eq!(
        ms[2].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
    assert_eq!(
        ms[3].get("receiver_type").and_then(|v| v.as_str()),
        Some("B")
    );

    let acy = find("alias_confuse", "y");
    assert_eq!(acy.len(), 1);
    assert_eq!(acy[0]["decision"], "edge");
    assert_eq!(
        acy[0].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
    let acx = find("alias_confuse", "x");
    assert_eq!(acx.len(), 1);
    assert_eq!(acx[0]["decision"], "edge");
    assert_eq!(
        acx[0].get("receiver_type").and_then(|v| v.as_str()),
        Some("B")
    );
}

#[test]
fn raw_ident_receivers_are_normalized() {
    let scan = scan(
        "raw_ident_receiver",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
pub fn raw_ident(a: A, b: B) {
    let r#type = a;
    r#type.ping();
    let r#match = b;
    r#match.ping();
}
"#,
        )],
    );
    let recs: Vec<_> = scan["call_evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            let from = scan["units"]
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["id"] == r["from"])
                .and_then(|u| u.get("name"))
                .and_then(|v| v.as_str());
            from == Some("raw_ident") && r.get("callee").and_then(|v| v.as_str()) == Some("ping")
        })
        .cloned()
        .collect();
    assert_eq!(recs.len(), 2);
    assert!(recs
        .iter()
        .all(|r| r["decision"] == "edge" && r["edge_added"] == true));
    assert_eq!(
        recs[0].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
    assert_eq!(
        recs[1].get("receiver_type").and_then(|v| v.as_str()),
        Some("B")
    );
}

#[test]
fn pattern_scope_shadows_block_outer_false_edges() {
    let scan = scan(
        "pattern_scope_shadow",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
pub fn if_let_shadow(a: A, b: B) {
    let x = a;
    x.ping();
    if let Some(x) = Some(b) {
        x.ping();
    } else {
        x.ping();
    }
    x.ping();
}
pub fn for_shadow(a: A, items: Vec<B>) {
    let x = a;
    x.ping();
    for x in items {
        x.ping();
    }
    x.ping();
}
"#,
        )],
    );
    let for_recs: Vec<_> = scan["call_evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            let from = scan["units"]
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["id"] == r["from"])
                .and_then(|u| u.get("name"))
                .and_then(|v| v.as_str());
            from == Some("for_shadow") && r.get("callee").and_then(|v| v.as_str()) == Some("ping")
        })
        .cloned()
        .collect();
    assert_eq!(for_recs.len(), 3);
    assert_eq!(
        for_recs[0].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
    assert_eq!(
        for_recs[1].get("receiver_type").and_then(|v| v.as_str()),
        Some("B")
    );
    assert_eq!(for_recs[1]["edge_added"], true);
    assert_eq!(
        for_recs[2].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );

    let if_recs: Vec<_> = scan["call_evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| {
            let from = scan["units"]
                .as_array()
                .unwrap()
                .iter()
                .find(|u| u["id"] == r["from"])
                .and_then(|u| u.get("name"))
                .and_then(|v| v.as_str());
            from == Some("if_let_shadow")
                && r.get("callee").and_then(|v| v.as_str()) == Some("ping")
        })
        .cloned()
        .collect();
    assert_eq!(if_recs.len(), 4);
    assert_eq!(
        if_recs[0].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
    assert_eq!(
        if_recs[1].get("receiver_type").and_then(|v| v.as_str()),
        Some("B")
    );
    assert_eq!(
        if_recs[2].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
    assert_eq!(
        if_recs[3].get("receiver_type").and_then(|v| v.as_str()),
        Some("A")
    );
}

#[test]
fn foreign_path_cannot_use_a_caller_crate_reexport() {
    let scan = scan(
        "foreign_reexport",
        &[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\", \"b\"]\nresolver = \"2\"\n",
            ),
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "b/Cargo.toml",
                "[package]\nname = \"b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "a/src/lib.rs",
                "pub fn foreign_reexport() { b::m::item(); }\n\
                 pub mod real { pub fn item() {} }\n\
                 pub mod m;\n",
            ),
            ("a/src/m.rs", "pub use crate::real::item;\n"),
            (
                "b/src/lib.rs",
                "pub fn anchor() {}\npub mod m { pub fn other() {} }\n",
            ),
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
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"a\"]\nresolver = \"2\"\n",
            ),
            (
                "a/Cargo.toml",
                "[package]\nname = \"a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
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
    assert!(
        keys.iter().any(|key| key == "a::one::run"),
        "inside: {keys:?}"
    );
    assert!(
        keys.iter().any(|key| key == "a::two::run"),
        "outside: {keys:?}"
    );
}

#[test]
fn ref_and_plain_alias_propagate_written_receiver_type() {
    let scan = scan(
        "ref_alias",
        &[(
            "src/lib.rs",
            "pub struct Builder;\npub struct Output;\nimpl Builder {\n  pub fn new() -> Self { Builder }\n  pub fn build(self) -> Output { Output }\n}\nimpl Output {\n  pub fn finish(&self) {}\n}\npub fn through_ref() {\n  let b = Builder::new();\n  let r = &b;\n  r.build();\n}\npub fn through_plain() {\n  let b = Builder::new();\n  let r = b;\n  r.build();\n}\npub fn through_mut_ref() {\n  let mut b = Builder::new();\n  let r = &mut b;\n  r.build();\n}\n",
        )],
    );
    for caller in ["through_ref", "through_plain", "through_mut_ref"] {
        let build: Vec<_> = evidence_for(&scan, caller)
            .into_iter()
            .filter(|r| r["callee"] == "build")
            .collect();
        assert_eq!(build.len(), 1, "{caller}: {build:?}");
        let build = build[0];
        assert_eq!(build["decision"], "edge", "{caller}: {build:?}");
        assert_eq!(build["resolution"], "inferred", "{caller}: {build:?}");
        assert_eq!(build["receiver_type"], "Builder", "{caller}: {build:?}");
        assert_eq!(build["receiver_source"], "alias", "{caller}: {build:?}");
        assert_eq!(build["fact_link"], "derived_literal", "{caller}: {build:?}");
    }
}

#[test]
fn unknown_or_conflicting_alias_does_not_create_false_typed_edge() {
    let scan = scan(
        "alias_conflict",
        &[(
            "src/lib.rs",
            "pub struct A;\npub struct B;\nimpl A { pub fn build(&self) {} }\nimpl B { pub fn build(&self) {} }\npub fn unknown_alias() {\n  let r = &missing;\n  r.build();\n}\npub fn conflict_alias(a: A, b: B) {\n  let x = a;\n  let x = b;\n  let r = &x;\n  r.build();\n}\n",
        )],
    );
    let unknown: Vec<_> = evidence_for(&scan, "unknown_alias")
        .into_iter()
        .filter(|r| r["callee"] == "build")
        .collect();
    assert_eq!(unknown.len(), 1, "{unknown:?}");
    assert_eq!(unknown[0]["edge_added"], false);
    assert_ne!(unknown[0]["decision"], "edge");
    assert!(unknown[0]["receiver_type"].is_null(), "{unknown:?}");

    let conflict: Vec<_> = evidence_for(&scan, "conflict_alias")
        .into_iter()
        .filter(|r| r["callee"] == "build")
        .collect();
    assert_eq!(conflict.len(), 1, "{conflict:?}");
    // Same-scope shadowing: second `let x = b` shadows first, so r=&x resolves to B.
    assert_eq!(conflict[0]["decision"], "edge", "{conflict:?}");
    assert_eq!(conflict[0]["edge_added"], true, "{conflict:?}");
    assert_eq!(conflict[0]["receiver_type"], "B", "{conflict:?}");
}

#[test]
fn local_use_self_super_and_crate_paths_resolve_in_path_fallback_mode() {
    let scan = scan(
        "local_use_scope",
        &[(
            "src/lib.rs",
            "pub mod one { pub fn f() {} }\n\
             pub fn f() {}\n\
             pub mod user {\n\
             \x20   pub fn f() {}\n\
             \x20   pub fn local_self() { use self::f; f(); }\n\
             \x20   pub fn local_super() { use super::f; f(); }\n\
             \x20   pub fn local_crate() { use crate::one::f; f(); }\n\
             }\n",
        )],
    );
    assert_eq!(scan["cargo_metadata_available"], false);
    let one_f = function_id(Some("one"), "f");
    let root_f = function_id(None, "f");
    let user_f = function_id(Some("user"), "f");

    let local_self = evidence_for(&scan, "local_self");
    assert_eq!(local_self.len(), 1);
    assert_eq!(local_self[0]["decision"], "edge");
    assert_eq!(local_self[0]["to"].as_str(), Some(user_f.as_str()));

    let local_super = evidence_for(&scan, "local_super");
    assert_eq!(local_super.len(), 1);
    assert_eq!(local_super[0]["decision"], "edge");
    assert_eq!(local_super[0]["to"].as_str(), Some(root_f.as_str()));

    let local_crate = evidence_for(&scan, "local_crate");
    assert_eq!(local_crate.len(), 1);
    assert_eq!(local_crate[0]["decision"], "edge");
    assert_eq!(local_crate[0]["to"].as_str(), Some(one_f.as_str()));
}

#[test]
fn block_local_uses_preserve_distinct_call_sites() {
    let scan = scan(
        "block_local_uses",
        &[(
            "src/lib.rs",
            "pub mod one { pub fn f() {} }\n\
             pub mod two { pub fn f() {} }\n\
             pub fn block_shadow() {\n\
             \x20   { use crate::one::f; f(); }\n\
             \x20   { use crate::two::f; f(); }\n\
             }\n",
        )],
    );
    assert_eq!(scan["cargo_metadata_available"], false);
    let one_f = function_id(Some("one"), "f");
    let two_f = function_id(Some("two"), "f");
    let mut tos: Vec<String> = evidence_for(&scan, "block_shadow")
        .into_iter()
        .filter(|r| r["callee"] == "f")
        .map(|r| {
            assert_eq!(r["decision"], "edge");
            r["to"].as_str().expect("edge has to").to_string()
        })
        .collect();
    tos.sort();
    let mut expected = vec![one_f, two_f];
    expected.sort();
    assert_eq!(tos, expected, "both block-local calls must be recorded");
}

#[test]
fn inline_module_reexports_do_not_leak_into_sibling_modules() {
    let scan = scan(
        "inline_reexports",
        &[(
            "src/lib.rs",
            "pub mod core { pub fn f() -> u32 { 1 } }\n\
             pub mod api { pub use crate::core::f; }\n\
             pub mod deep { pub use crate::api::f; }\n\
             pub fn f() -> u32 { 2 }\n\
             pub mod user {\n\
             \x20   pub fn f() -> u32 { 3 }\n\
             \x20   pub fn case_crate() { crate::deep::f(); }\n\
             \x20   pub fn case_super() { super::f(); }\n\
             \x20   pub fn case_self() { self::f(); }\n\
             \x20   pub fn case_bare() { f(); }\n\
             }\n",
        )],
    );
    assert_eq!(scan["cargo_metadata_available"], false);

    let core_f = function_id(Some("core"), "f");
    let user_f = function_id(Some("user"), "f");
    let root_f = function_id(None, "f");

    let case_crate = evidence_for(&scan, "case_crate");
    assert_eq!(case_crate.len(), 1, "one call site");
    let case_crate = case_crate[0];
    assert_eq!(case_crate["decision"], "edge");
    assert_eq!(case_crate["resolution"], "exact");
    assert_eq!(case_crate["to"].as_str(), Some(core_f.as_str()));
    assert!(
        tiers(case_crate)
            .iter()
            .any(|(tier, matched)| *tier == "reexport_named" && *matched),
        "the two inline pub use hops must be visible in evidence"
    );

    let case_self = evidence_for(&scan, "case_self");
    assert_eq!(case_self.len(), 1, "one call site");
    let case_self = case_self[0];
    assert_eq!(case_self["decision"], "edge");
    assert_eq!(case_self["to"].as_str(), Some(user_f.as_str()));

    let case_super = evidence_for(&scan, "case_super");
    assert_eq!(case_super.len(), 1, "one call site");
    let case_super = case_super[0];
    assert_eq!(case_super["decision"], "edge");
    assert_eq!(case_super["to"].as_str(), Some(root_f.as_str()));
    assert!(
        tiers(case_super)
            .iter()
            .any(|(tier, matched)| *tier == "crate_root" && *matched),
        "`super::` at module depth one must name the crate root"
    );

    let case_bare = evidence_for(&scan, "case_bare");
    assert_eq!(case_bare.len(), 1, "one call site");
    let case_bare = case_bare[0];
    assert_eq!(case_bare["decision"], "edge");
    assert_eq!(case_bare["edge_added"], true);
    assert_eq!(
        case_bare["to"].as_str(),
        Some(user_f.as_str()),
        "bare f() in mod user must resolve to user::f, never to unrelated re-export core::f"
    );
    assert!(
        tiers(case_bare)
            .iter()
            .any(|(tier, matched)| *tier == "bare_name" && *matched),
        "an unrelated re-export must not become a bare alias in a sibling module"
    );
    assert!(
        tiers(case_bare)
            .iter()
            .all(|(tier, _)| !tier.starts_with("reexport")),
        "unrelated re-export must not be consulted for bare f() in mod user"
    );
}

#[test]
fn chained_method_returns_resolve_conservatively() {
    let scan = scan(
        "method_chain",
        &[(
            "src/lib.rs",
            "pub struct Builder;\npub struct Output;\nimpl Builder {\n    pub fn new() -> Self { Builder }\n    pub fn set(self) -> Self { self }\n    pub fn build(self) -> Output { Output }\n}\nimpl Output {\n    pub fn finish(&self) {}\n}\npub fn direct() {\n    let b = Builder::new();\n    b.build().finish();\n}\npub fn chained_call_on_call() {\n    Builder::new().build().finish();\n}\npub fn chained_complex() {\n    Builder::new().set().build().finish();\n}\npub fn chained_local() {\n    let b = Builder::new();\n    b.set().build().finish();\n}\npub fn option_chain(v: Option<Builder>) {\n    v.unwrap().build();\n}\npub fn ambiguous_chain(a: A, b: B) {\n    a.make().run();\n    b.make().run();\n}\npub struct A;\npub struct B;\npub struct X;\npub struct Y;\nimpl A { pub fn make(&self) -> X { X } }\nimpl B { pub fn make(&self) -> Y { Y } }\nimpl X { pub fn run(&self) {} }\nimpl Y { pub fn run(&self) {} }\n",
        )],
    );

    let cases = [
        "direct",
        "chained_call_on_call",
        "chained_complex",
        "chained_local",
    ];
    for caller in cases {
        let finish: Vec<_> = evidence_for(&scan, caller)
            .into_iter()
            .filter(|r| r["callee"] == "finish")
            .collect();
        assert_eq!(finish.len(), 1, "{caller}: expected one finish call");
        let r = finish[0];
        assert_eq!(r["decision"], "edge", "{caller}: {r}");
        assert_eq!(r["resolution"], "inferred", "{caller}: {r}");
        assert_eq!(r["receiver_source"], "return_type", "{caller}: {r}");
        assert_eq!(r["fact_link"], "unique_name", "{caller}: {r}");
        assert!(r["edge_added"].as_bool().unwrap_or(false), "{caller}: {r}");
    }

    // std-like/unknown method in chain: no invented typed edge from unwrap result.
    let option: Vec<_> = evidence_for(&scan, "option_chain")
        .into_iter()
        .filter(|r| r["callee"] == "build")
        .collect();
    assert_eq!(option.len(), 1);
    let r = option[0];
    assert_ne!(
        r["decision"], "edge",
        "unwrap() return type unknown; must not invent edge: {r}"
    );
    assert_eq!(r["edge_added"], false, "{r}");

    // Ambiguous written return type by same owner? No, different owners; each should resolve.
    let ambig: Vec<_> = evidence_for(&scan, "ambiguous_chain")
        .into_iter()
        .filter(|r| r["callee"] == "run")
        .collect();
    assert_eq!(ambig.len(), 2);
    for r in ambig {
        assert_eq!(
            r["decision"], "edge",
            "typed owner+method should be specific: {r}"
        );
        assert_eq!(r["resolution"], "inferred", "{r}");
    }
}

#[test]
fn ambiguous_method_return_stays_conservative() {
    let scan = scan(
        "ambig_method_return",
        &[(
            "src/lib.rs",
            "pub struct A;\npub struct X;\npub struct Y;\nimpl A { pub fn make(&self) -> X { X } }\nimpl A { pub fn make(&self) -> Y { Y } }\nimpl X { pub fn run(&self) {} }\nimpl Y { pub fn run(&self) {} }\npub fn caller(a: A) { a.make().run(); }\n",
        )],
    );
    let runs: Vec<_> = evidence_for(&scan, "caller")
        .into_iter()
        .filter(|r| r["callee"] == "run")
        .collect();
    assert_eq!(runs.len(), 1);
    let r = runs[0];
    assert_ne!(
        r["decision"], "edge",
        "conflicting method return types must not guess: {r}"
    );
    assert_eq!(r["edge_added"], false, "{r}");
}

#[test]
fn result_option_wrappers_are_not_treated_as_inner_type_without_proof() {
    let scan = scan(
        "result_option_wrapper",
        &[(
            "src/lib.rs",
            "pub struct Output;\nimpl Output { pub fn finish(&self) {} }\npub struct Builder;\nimpl Builder {\n  pub fn try_output(&self) -> Result<Output, ()> { Ok(Output) }\n  pub fn maybe_output(&self) -> Option<Output> { Some(Output) }\n}\npub fn bad_try(b: Builder) { let o = b.try_output(); o.finish(); }\npub fn bad_opt(b: Builder) { let o = b.maybe_output(); o.finish(); }\npub fn good_q(b: Builder) -> Result<(), ()> { let o = b.try_output()?; o.finish(); Ok(()) }\npub fn good_some(b: Builder) { if let Some(o) = b.maybe_output() { o.finish(); } }\npub fn good_ok(b: Builder) { if let Ok(o) = b.try_output() { o.finish(); } }\n",
        )],
    );
    for bad in ["bad_try", "bad_opt"] {
        let recs: Vec<_> = evidence_for(&scan, bad)
            .into_iter()
            .filter(|r| r["callee"] == "finish")
            .collect();
        assert_eq!(recs.len(), 1, "{bad}");
        let r = recs[0];
        assert_ne!(
            r["receiver_type"].as_str(),
            Some("Output"),
            "wrapper without proof must not bind inner type: {r}"
        );
        assert_ne!(r["receiver_source"].as_str(), Some("return_type"), "{r}");
        // May fall back to labeled heuristic/no-candidate depending on name uniqueness;
        // the critical invariant is: no inferred inner-type fact.
    }
    let q: Vec<_> = evidence_for(&scan, "good_q")
        .into_iter()
        .filter(|r| r["callee"] == "finish")
        .collect();
    assert_eq!(q.len(), 1);
    assert_eq!(q[0]["decision"], "edge", "{q:?}");
    assert_eq!(q[0]["resolution"], "inferred", "{q:?}");
    assert_eq!(q[0]["receiver_source"], "return_type", "{q:?}");
    // Some(x)/Ok(x) pattern bindings are not yet modeled as proven wrapper unwraps
    // in this fix; they must not claim an inferred inner Result/Option type either.
    for name in ["good_some", "good_ok"] {
        let recs: Vec<_> = evidence_for(&scan, name)
            .into_iter()
            .filter(|r| r["callee"] == "finish")
            .collect();
        assert_eq!(recs.len(), 1, "{name}");
        assert_ne!(
            recs[0]["receiver_source"].as_str(),
            Some("return_type"),
            "{recs:?}"
        );
    }
}

/// D1: explicitly typed destructuring is proof-only. Typed tuple/array patterns
/// emit per-element bindings; untyped/ambiguous shapes remain conservative.
#[test]
fn typed_destructuring_is_syntax_proven_only() {
    let scan = scan(
        "typed_destructure",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
pub fn ok_tuple(pair:(A,B)) { let (x,y):(A,B)=pair; x.ping(); y.ping(); }
pub fn ok_array(arr:[A;2]) { let [x,y]:[A;2]=arr; x.ping(); y.ping(); }
pub fn ok_ref(a:A,b:B) { let (x,y):(&A,&B)=(&a,&b); x.ping(); y.ping(); }
pub fn ok_param_tuple((x,y):(A,B)) { x.ping(); y.ping(); }
pub fn ok_param_array([x,y]:[A;2]) { x.ping(); y.ping(); }
pub fn ok_mut_ref(pair:(A,B)) { let (mut x, ref y):(A,B)=pair; x.ping(); y.ping(); }
pub fn ok_shadow((x,y):(A,B)) { let (x,_):(B,A)=(B,A); x.ping(); y.ping(); }
pub fn no_tuple(pair:(A,B)) { let (x,y)=pair; x.ping(); y.ping(); }
pub fn no_array(arr:[A;2]) { let [x,y]=arr; x.ping(); y.ping(); }
pub fn no_rest(arr:[A;3]) { let [x, ..]:[A;3]=arr; x.ping(); }
"#,
        )],
    );

    for name in [
        "ok_tuple",
        "ok_array",
        "ok_ref",
        "ok_param_tuple",
        "ok_param_array",
        "ok_mut_ref",
    ] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(!ev.is_empty(), "{name}");
        assert!(
            ev.iter()
                .all(|e| e["decision"] == "edge" && e["resolution"] == "inferred"),
            "expected proven edges in {name}: {ev:?}"
        );
    }

    let shadow = evidence_for(&scan, "ok_shadow");
    let shadow: Vec<_> = shadow
        .into_iter()
        .filter(|e| e["callee"] == "ping")
        .collect();
    assert!(
        shadow
            .iter()
            .any(|e| e["receiver"] == "x" && e["receiver_type"] == "B" && e["edge_added"] == true),
        "shadowed x must resolve to B: {shadow:?}"
    );
    assert!(
        shadow
            .iter()
            .any(|e| e["receiver"] == "y" && e["receiver_type"] == "B" && e["edge_added"] == true),
        "y must remain param B: {shadow:?}"
    );

    for name in ["no_tuple", "no_array", "no_rest"] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(!ev.is_empty(), "{name}");
        assert!(
            ev.iter().all(|e| e["edge_added"] != true),
            "unproven destructuring must not add edges in {name}: {ev:?}"
        );
    }
}

/// D1 extension: nested typed tuples are syntax-proven when both pattern and
/// type nest align; struct/unknown shapes remain conservative.
#[test]
fn typed_destructuring_nested_and_struct_shapes() {
    let scan = scan(
        "typed_destructure_nested",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B; pub struct C;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
impl C { pub fn ping(&self) {} }
pub struct S { a: A, b: B }
pub fn ok_nested(v:((A,B),C)) { let ((x,y),z):((A,B),C)=v; x.ping(); y.ping(); z.ping(); }
pub fn ok_nested_param(((x,y),z):((A,B),C)) { x.ping(); y.ping(); z.ping(); }
pub fn no_struct(s:S) { let S { a, b }: S = s; a.ping(); b.ping(); }
"#,
        )],
    );

    for name in ["ok_nested", "ok_nested_param"] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert_eq!(ev.len(), 3, "{name}: {ev:?}");
        assert!(
            ev.iter()
                .all(|e| e["decision"] == "edge" && e["resolution"] == "inferred"),
            "expected proven nested edges in {name}: {ev:?}"
        );
    }

    let struct_ev = evidence_for(&scan, "no_struct");
    let struct_ev: Vec<_> = struct_ev
        .into_iter()
        .filter(|e| e["callee"] == "ping")
        .collect();
    assert!(!struct_ev.is_empty(), "{struct_ev:?}");
    assert!(
        struct_ev
            .iter()
            .all(|e| e["edge_added"] == true && e["resolution"] == "inferred"),
        "same-file typed struct destructuring should be syntax-proven: {struct_ev:?}"
    );
}

/// D2: homogeneous array/vec literals and explicitly typed Vec/array locals
/// can produce conservative receiver facts for integer-indexed access.
/// Heterogeneous or unknown elements remain conservative.
#[test]
fn homogeneous_collection_literals_are_syntax_proven() {
    let scan = scan(
        "homogeneous_collection_literals",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} pub fn new() -> Self { A } }
impl B { pub fn ping(&self) {} pub fn new() -> Self { B } }
pub fn ok_array() { let xs = [A::new(), A::new()]; xs[0].ping(); }
pub fn ok_vec_macro() { let xs = vec![A::new(), A::new()]; xs[0].ping(); }
pub fn ok_array_repeat() { let xs = [A::new(); 2]; xs[0].ping(); }
pub fn ok_vec_typed() { let xs: Vec<A> = Vec::new(); xs[0].ping(); }
pub fn ok_vec_typed_shadow() { let xs: Vec<A> = Vec::new(); let xs: Vec<B> = Vec::new(); xs[0].ping(); }
pub fn no_hetero() { let xs = [A::new(), B::new()]; xs[0].ping(); }
pub fn no_unknown() { let xs = vec![A::new(), make()]; xs[0].ping(); }
fn make() -> A { A }
"#,
        )],
    );

    for name in [
        "ok_array",
        "ok_vec_macro",
        "ok_array_repeat",
        "ok_vec_typed",
    ] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(!ev.is_empty(), "{name}");
        assert!(
            ev.iter().all(|e| e["decision"] == "edge"
                && e["resolution"] == "inferred"
                && e["receiver_type"] == "A"),
            "expected proven A edge in {name}: {ev:?}"
        );
    }

    let shadow = evidence_for(&scan, "ok_vec_typed_shadow");
    let shadow: Vec<_> = shadow
        .into_iter()
        .filter(|e| e["callee"] == "ping")
        .collect();
    assert!(
        shadow.iter().all(|e| e["decision"] == "edge"
            && e["resolution"] == "inferred"
            && e["receiver_type"] == "B"),
        "shadowed typed vec should resolve to latest B: {shadow:?}"
    );

    for name in ["no_hetero", "no_unknown"] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(!ev.is_empty(), "{name}");
        assert!(
            ev.iter().all(|e| e["edge_added"] != true),
            "heterogeneous/unknown collection must not add edges in {name}: {ev:?}"
        );
    }
}

/// D1: struct and tuple-struct typed destructuring are proof-only when field
/// types are syntax-known in the same file.
#[test]
fn typed_struct_destructuring_is_syntax_proven() {
    let scan = scan(
        "typed_struct_destructuring",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
pub struct Wrap { a: A, b: B }
pub struct Pair(A, B);

pub fn ok_struct(w: Wrap) { let Wrap { a, b }: Wrap = w; a.ping(); b.ping(); }
pub fn ok_struct_shorthand(w: Wrap) { let Wrap { a, .. }: Wrap = w; a.ping(); }
pub fn ok_tuple_struct(p: Pair) { let Pair(x, y): Pair = p; x.ping(); y.ping(); }
pub fn ok_param_struct(Wrap { a, .. }: Wrap) { a.ping(); }
pub struct External { a: A }
pub fn no_unknown_struct(s: External) { let External { a }: External = s; a.ping(); }
"#,
        )],
    );
    for name in ["ok_struct", "ok_struct_shorthand", "ok_param_struct"] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev
            .into_iter()
            .filter(|e| e["callee"] == "ping" && e["receiver_type"] == "A")
            .collect();
        assert!(
            !ev.is_empty() && ev.iter().all(|e| e["edge_added"] == true),
            "{name}: {:?}",
            evidence_for(&scan, name)
        );
    }
    let ok_struct = evidence_for(&scan, "ok_struct");
    assert!(
        ok_struct
            .iter()
            .any(|e| e["callee"] == "ping" && e["receiver_type"] == "B" && e["edge_added"] == true),
        "{ok_struct:?}"
    );
    let ok_tuple = evidence_for(&scan, "ok_tuple_struct");
    assert!(
        ok_tuple
            .iter()
            .any(|e| e["receiver"] == "x" && e["receiver_type"] == "A" && e["edge_added"] == true),
        "{ok_tuple:?}"
    );
    assert!(
        ok_tuple
            .iter()
            .any(|e| e["receiver"] == "y" && e["receiver_type"] == "B" && e["edge_added"] == true),
        "{ok_tuple:?}"
    );
    let no_unknown = evidence_for(&scan, "no_unknown_struct");
    let no_unknown: Vec<_> = no_unknown
        .into_iter()
        .filter(|e| e["callee"] == "ping")
        .collect();
    assert!(
        no_unknown
            .iter()
            .all(|e| e["edge_added"] == true && e["receiver_type"] == "A"),
        "same-file field type is provable: {no_unknown:?}"
    );
}

/// D2 adversarial: Vec::new()+push flow is not syntax-proven; must stay conservative.
#[test]
fn clear_scope_vec_new_push_is_conservative() {
    let scan = scan(
        "clear_scope_vec_new_push_is_conservative",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
pub fn mixed(a:A,b:B){ let mut xs=Vec::new(); xs.push(a); xs.push(b); xs[0].ping(); }
pub fn clear(a:A,a2:A){ let mut xs=Vec::new(); xs.push(a); xs.push(a2); xs[0].ping(); }
"#,
        )],
    );
    for name in ["mixed", "clear"] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(
            ev.iter().all(|e| e["edge_added"] != true),
            "Vec::new()+push flow inference is not syntax-proven in {name}: {ev:?}"
        );
    }
}

/// D2: proven containers/constructors only; no flow inference.
#[test]
fn d2_container_proof_only_corpus() {
    let scan = scan(
        "d2_container_proof_only_corpus",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} pub fn new() -> Self { A } }
impl B { pub fn ping(&self) {} pub fn new() -> Self { B } }
pub fn ok_vec_new_turbofish() { let xs = Vec::<A>::new(); xs[0].ping(); }
pub fn ok_vec_default_turbofish() { let xs = Vec::<A>::default(); xs[0].ping(); }
pub fn ok_turbofish_push_same(a:A,a2:A){ let mut xs = Vec::<A>::new(); xs.push(a); xs.push(a2); xs[0].ping(); }
pub fn no_vec_new_no_type() { let xs = Vec::new(); xs[0].ping(); }
pub fn no_push_flow(a:A) { let mut xs = Vec::new(); xs.push(a); xs[0].ping(); }
pub fn no_unknown_elem() { let xs = vec![make()]; xs[0].ping(); }
fn make() -> A { A }
"#,
        )],
    );
    for name in [
        "ok_vec_new_turbofish",
        "ok_vec_default_turbofish",
        "ok_turbofish_push_same",
    ] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(
            ev.iter()
                .any(|e| e["edge_added"] == true && e["receiver_type"] == "A"),
            "expected proven A in {name}: {ev:?}"
        );
    }
    for name in ["no_vec_new_no_type", "no_push_flow", "no_unknown_elem"] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(
            ev.iter().all(|e| e["edge_added"] != true),
            "must stay conservative in {name}: {ev:?}"
        );
    }
}

/// D5/G1-G2 adversarial: concrete generic substitution only when fully written/proven.
#[test]
fn generic_concrete_substitution_is_proof_only() {
    let scan = scan(
        "generic_concrete_substitution_is_proof_only",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
pub struct Wrap<T> { inner: T }
pub struct Pair<T, U> { left: T, right: U }
pub fn ok(w: Wrap<A>) { w.inner.ping(); }
pub fn ok_pair(p: Pair<A, B>) { p.left.ping(); p.right.ping(); }
pub fn no_unproven<T>(w: Wrap<T>) { w.inner.ping(); }
pub fn no_impl(w: Wrap<impl std::fmt::Debug>) { w.inner.ping(); }
pub fn no_dyn(w: Wrap<Box<dyn std::fmt::Debug>>) { w.inner.ping(); }
"#,
        )],
    );
    let ok = evidence_for(&scan, "ok");
    let ok: Vec<_> = ok.into_iter().filter(|e| e["callee"] == "ping").collect();
    assert!(
        ok.iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "A"),
        "concrete generic field substitution should be provable: {ok:?}"
    );
    let pair = evidence_for(&scan, "ok_pair");
    let pair_ping: Vec<_> = pair
        .iter()
        .filter(|e| e["callee"] == "ping")
        .cloned()
        .collect();
    assert!(
        pair_ping.iter().any(|e| e["receiver"] == "p.left"
            && e["edge_added"] == true
            && e["receiver_type"] == "A"),
        "pair.left should resolve: {pair_ping:?}"
    );
    assert!(
        pair_ping.iter().any(|e| e["receiver"] == "p.right"
            && e["edge_added"] == true
            && e["receiver_type"] == "B"),
        "pair.right should resolve: {pair_ping:?}"
    );
    for name in ["no_unproven", "no_impl", "no_dyn"] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(
            ev.iter().all(|e| e["edge_added"] != true),
            "must stay conservative in {name}: {ev:?}"
        );
    }
}

/// A non-marker `use path::item;` must resolve through the written path,
/// not fall back to an ambiguous bare-name lookup when a same-named item
/// exists in another module.
#[test]
fn plain_path_use_alias_resolves_written_path() {
    let scan = scan(
        "plain_path_use_alias_resolves_written_path",
        &[(
            "src/lib.rs",
            r#"
pub mod a { pub fn other() {} }
pub mod b { pub fn other() {} }
pub fn call_a() {
    use a::other;
    other();
}
pub fn call_b() {
    use b::other;
    other();
}
"#,
        )],
    );
    for (caller, expected_module) in [("call_a", "a"), ("call_b", "b")] {
        let ev = evidence_for(&scan, caller);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "other").collect();
        assert!(
            ev.iter().any(|e| {
                e["decision"] == "edge"
                    && e["edge_added"] == true
                    && e["resolution"] == "exact"
                    && e["lookups"].as_array().is_some_and(|l| {
                        l.iter().any(|x| {
                            x["tier"] == "use_alias_path"
                                && x["matched"] == true
                                && x["keys"].as_array().is_some_and(|k| {
                                    k.iter().any(|key| {
                                        key.as_str() == Some(&format!("{expected_module}::other"))
                                    })
                                })
                        })
                    })
            }),
            "{caller} must resolve through written alias path: {ev:?}"
        );
    }
}

/// Generic field substitution must follow the owner's DECLARED parameter
/// order, not the order in which fields appear in the struct body.
#[test]
fn generic_field_substitution_uses_declaration_order() {
    let scan = scan(
        "generic_field_substitution_uses_declaration_order",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn hit(&self) {} }
impl B { pub fn hit(&self) {} }
pub struct Flip<U, T> { left: T, right: U }
pub fn flipped(p: Flip<A, B>) {
    p.left.hit();
    p.right.hit();
}
"#,
        )],
    );
    let ev = evidence_for(&scan, "flipped");
    let hits: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "hit").collect();
    assert!(
        hits.iter().any(|e| e["receiver"] == "p.left"
            && e["edge_added"] == true
            && e["receiver_type"] == "B"),
        "Flip.left is T (impl B): {hits:?}"
    );
    assert!(
        hits.iter().any(|e| e["receiver"] == "p.right"
            && e["edge_added"] == true
            && e["receiver_type"] == "A"),
        "Flip.right is U (impl A): {hits:?}"
    );
}

/// A permuted generic impl maps impl params to different struct fields.
/// Substituting declaration order would fabricate an edge to the wrong type,
/// so the impl must stay conservative.
#[test]
fn permuted_generic_impl_never_binds_a_wrong_type() {
    let scan = scan(
        "permuted_generic_impl_never_binds_a_wrong_type",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn hit(&self) {} }
impl B { pub fn hit(&self) {} }
pub struct Pair<T, U> { left: T, right: U }
pub trait Tr<X> { fn get(&self) -> &X; }
impl<T, U> Tr<T> for Pair<U, T> { fn get(&self) -> &T { &self.right } }
pub fn permuted(p: Pair<A, B>) { let x = p.get(); x.hit(); }
"#,
        )],
    );
    let ev = evidence_for(&scan, "permuted");
    let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "hit").collect();
    assert!(
        ev.iter().all(|e| e["edge_added"] != true),
        "permuted impl must not bind a wrong concrete type: {ev:?}"
    );
}

/// A written turbofish constructor carries its concrete owner type, and a
/// method return written with a generic param is substituted before use.
#[test]
fn turbofish_owner_proves_generic_return_chain() {
    let scan = scan(
        "turbofish_owner_proves_generic_return_chain",
        &[(
            "src/lib.rs",
            r#"
pub struct A;
impl A { pub fn ping(&self) {} }
pub struct W<T>(pub T);
impl<T> W<T> {
    pub fn new(v: T) -> Self { W(v) }
    pub fn get(&self) -> &T { &self.0 }
}
pub fn ok() {
    let w = W::<A>::new(A);
    let inner = w.get();
    inner.ping();
}
"#,
        )],
    );
    let ev = evidence_for(&scan, "ok");
    let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
    assert!(
        ev.iter().any(|e| e["edge_added"] == true
            && e["decision"] == "edge"
            && e["receiver_type"] == "A"),
        "turbofish owner must prove the generic return chain: {ev:?}"
    );
}

/// `self` inside a trait default method is the trait itself, so a call to a
/// sibling trait method must be exact/inferred — never a bare-name guess.
#[test]
fn trait_default_self_call_is_not_a_heuristic() {
    let scan = scan(
        "trait_default_self_call_is_not_a_heuristic",
        &[(
            "src/lib.rs",
            r#"
pub trait T { fn ping(&self) {} fn call(&self) { self.ping(); } }
pub struct A;
impl T for A {}
pub fn use_it(a: A) { a.call(); }
"#,
        )],
    );
    let ev = evidence_for(&scan, "call");
    let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
    assert!(
        ev.iter()
            .any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
        "trait self call must be proven, not guessed: {ev:?}"
    );
}

/// A qualified free-function call is a written return-type fact only when
/// the qualifier matches that signature's module scope. Same-named functions
/// in other modules and unknown scopes must not create or steal an edge.
#[test]
fn qualified_free_function_return_is_scope_proven() {
    let scan = scan(
        "qualified_free_function_return_is_scope_proven",
        &[(
            "src/lib.rs",
            r#"
pub struct A; pub struct B;
impl A { pub fn ping(&self) {} }
impl B { pub fn ping(&self) {} }
pub mod p { use super::A; pub fn get() -> A { A } }
pub mod q { use super::B; pub fn get() -> B { B } }
pub fn ok_p() { let o = p::get(); o.ping(); }
pub fn ok_q() { let o = q::get(); o.ping(); }
pub fn wrong_scope() { let o = missing::get(); o.ping(); }
"#,
        )],
    );
    for (caller, ty) in [("ok_p", "A"), ("ok_q", "B")] {
        let ev = evidence_for(&scan, caller);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
        assert!(
            ev.iter().any(|e| e["edge_added"] == true
                && e["decision"] == "edge"
                && e["resolution"] == "inferred"
                && e["receiver_type"] == ty),
            "{caller} must prove its scoped return type: {ev:?}"
        );
    }
    let bad = evidence_for(&scan, "wrong_scope");
    let bad: Vec<_> = bad.into_iter().filter(|e| e["callee"] == "ping").collect();
    assert!(
        bad.iter().all(|e| e["edge_added"] != true),
        "an unknown scope must not fabricate a concrete type: {bad:?}"
    );
}

/// D6/G3 adversarial: limited trait-method resolution must be conservative.
#[test]
fn limited_trait_impl_resolution_is_conservative() {
    let scan = scan(
        "limited_trait_impl_resolution_is_conservative",
        &[(
            "src/lib.rs",
            r#"
pub struct A;
pub trait T { fn run(&self); }
impl T for A { fn run(&self) {} }
pub fn ok(a: A) { a.run(); }

pub struct B;
pub trait U { fn go(&self); }
pub trait V { fn go(&self); }
impl U for B { fn go(&self) {} }
impl V for B { fn go(&self) {} }
pub fn ambiguous(b: B) { b.go(); }

pub struct C;
pub trait W { fn zap(&self); }
impl<T> W for T { fn zap(&self) {} }
pub fn blanket(c: C) { c.zap(); }
"#,
        )],
    );
    let ok = evidence_for(&scan, "ok");
    let ok: Vec<_> = ok.into_iter().filter(|e| e["callee"] == "run").collect();
    assert!(
        ok.iter()
            .any(|e| e["edge_added"] == true && e["decision"] == "edge"),
        "concrete trait impl should resolve or be conservatively absent: {ok:?}"
    );

    let amb = evidence_for(&scan, "ambiguous");
    let amb: Vec<_> = amb.into_iter().filter(|e| e["callee"] == "go").collect();
    assert!(
        amb.iter().all(|e| e["edge_added"] != true),
        "ambiguous trait methods must not edge: {amb:?}"
    );

    let bl = evidence_for(&scan, "blanket");
    let bl: Vec<_> = bl.into_iter().filter(|e| e["callee"] == "zap").collect();
    assert!(
        bl.iter().all(|e| e["edge_added"] != true),
        "blanket impl must not be guessed: {bl:?}"
    );
}

/// D6/G3 fail-first: a narrow generic trait impl with a concrete receiver is
/// syntax-proven; bounded/where/blanket/nested forms must stay conservative.
#[test]
fn narrow_generic_trait_impl_resolves_concrete_receiver() {
    let scan = scan(
        "narrow_generic_trait_impl_resolves_concrete_receiver",
        &[(
            "src/lib.rs",
            r#"
pub struct A;
pub struct Wrap<T> { inner: T }
pub trait T { fn run(&self); }
impl<T> T for Wrap<T> { fn run(&self) {} }
pub fn ok(w: Wrap<A>) { w.run(); }

pub struct W2<T> { inner: T }
pub trait Q { fn step(&self); }
impl<T> Q for W2<T> where T: Clone { fn step(&self) {} }
pub fn no_where(w: W2<A>) { w.step(); }

pub struct W3<T> { inner: T }
pub trait R { fn tick(&self); }
impl<T: Clone> R for W3<T> { fn tick(&self) {} }
pub fn no_bound(w: W3<A>) { w.tick(); }

pub struct W4<T> { inner: T }
pub trait S { fn jump(&self); }
impl<T> S for W4<Vec<T>> { fn jump(&self) {} }
pub fn no_nested(w: W4<A>) { w.jump(); }

pub struct X;
pub trait U { fn go(&self); }
pub trait V { fn go(&self); }
impl<T> U for Wrap<T> { fn go(&self) {} }
impl<T> V for Wrap<T> { fn go(&self) {} }
pub fn no_ambiguous(w: Wrap<A>) { w.go(); }
"#,
        )],
    );

    let ok = evidence_for(&scan, "ok");
    let ok: Vec<_> = ok.into_iter().filter(|e| e["callee"] == "run").collect();
    assert!(
        ok.iter()
            .any(|e| e["edge_added"] == true && e["decision"] == "edge"),
        "narrow generic trait impl should resolve a concrete receiver: {ok:?}"
    );

    for (name, callee) in [
        ("no_where", "step"),
        ("no_bound", "tick"),
        ("no_nested", "jump"),
        ("no_ambiguous", "go"),
    ] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == callee).collect();
        assert!(
            ev.iter().all(|e| e["edge_added"] != true),
            "must stay conservative in {name}: {ev:?}"
        );
    }
}

/// An explicit `dyn` annotation is opaque even when its initializer names a
/// concrete type. The alias fact must not override it: a later reassignment
/// can change the dynamic target, so every call stays refused.
#[test]
fn dyn_alias_initializer_cannot_fabricate_a_concrete_edge() {
    let scan = scan(
        "dyn_alias_initializer_cannot_fabricate_a_concrete_edge",
        &[(
            "src/lib.rs",
            r#"
pub trait T { fn run(&self); }
pub struct A; pub struct B;
impl T for A { fn run(&self) {} }
impl T for B { fn run(&self) {} }
pub fn concrete(a: &A) { a.run(); }
pub fn dyn_alias(a: &A, b: &B) {
    let mut s: &dyn T = a;
    s.run();
    s = b;
    s.run();
}
"#,
        )],
    );
    let ok = evidence_for(&scan, "concrete");
    let ok: Vec<_> = ok.into_iter().filter(|e| e["callee"] == "run").collect();
    assert!(
        ok.iter()
            .any(|e| e["edge_added"] == true && e["decision"] == "edge"),
        "a concretely typed receiver must still resolve: {ok:?}"
    );
    let bad = evidence_for(&scan, "dyn_alias");
    let bad: Vec<_> = bad.into_iter().filter(|e| e["callee"] == "run").collect();
    assert_eq!(bad.len(), 2, "both dyn calls must be recorded: {bad:?}");
    assert!(
        bad.iter().all(|e| {
            e["edge_added"] != true
                && e["decision"] == "no_candidates"
                && e["resolution"] == "refused"
        }),
        "dyn alias must be refused, not bound to the initializer type: {bad:?}"
    );
}

/// D6/G3: dyn/opaque impl Trait receivers must not be resolved by guessing.
#[test]
fn dyn_and_impl_trait_receivers_are_conservative() {
    let scan = scan(
        "dyn_and_impl_trait_receivers_are_conservative",
        &[(
            "src/lib.rs",
            r#"
pub trait T { fn run(&self); }
pub struct A;
impl T for A { fn run(&self) {} }
pub fn dyn_recv(x: &dyn T) { x.run(); }
pub fn impl_recv(x: impl T) { x.run(); }
pub fn boxed(x: Box<dyn T>) { x.run(); }
"#,
        )],
    );
    for name in ["dyn_recv", "impl_recv", "boxed"] {
        let ev = evidence_for(&scan, name);
        let ev: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "run").collect();
        assert!(
            ev.iter().all(|e| e["edge_added"] != true),
            "dyn/opaque impl Trait must stay conservative in {name}: {ev:?}"
        );
    }
}

#[test]
fn let_else_option_binding_resolves() {
    let scan = scan(
        "let_else_option_binding_resolves",
        &[(
            "src/lib.rs",
            r#"
pub struct B;
impl B { pub fn ping(&self) {} }
pub fn f(opt: Option<B>) {
    let Some(x) = opt else { return; };
    x.ping();
}
"#,
        )],
    );
    let ev = evidence_for(&scan, "f");
    let ping: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "ping").collect();
    assert_eq!(ping.len(), 1, "{ping:?}");
    assert_eq!(ping[0]["edge_added"], true, "{ping:?}");
    assert_eq!(ping[0]["receiver_type"], "B", "{ping:?}");
}

#[test]
fn super_qualified_path_resolves_to_parent_module() {
    let scan = scan(
        "super_qualified_path_resolves_to_parent_module",
        &[
            ("src/lib.rs", "mod util;\nmod sub;\npub fn root() {}\n"),
            ("src/util.rs", "pub fn log() {}\n"),
            ("src/sub/mod.rs", "pub fn work() { super::util::log(); }\n"),
        ],
    );
    let ev = evidence_for(&scan, "work");
    let log: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "log").collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0]["edge_added"], true, "{log:?}");
}

#[test]
fn super_super_qualified_path_resolves_to_grandparent_module() {
    let scan = scan(
        "super_super_qualified_path_resolves_to_grandparent_module",
        &[
            ("src/lib.rs", "mod util;\nmod sub;\npub fn root() {}\n"),
            ("src/util.rs", "pub fn log() {}\n"),
            ("src/sub/mod.rs", "pub mod inner;\n"),
            (
                "src/sub/inner.rs",
                "pub fn work() { super::super::util::log(); }\n",
            ),
        ],
    );
    let ev = evidence_for(&scan, "work");
    let log: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "log").collect();
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!(log[0]["edge_added"], true, "{log:?}");
}

#[test]
fn unit_struct_path_binding_resolves_when_graph_proven() {
    let scan = scan(
        "unit_struct_path_binding_resolves_when_graph_proven",
        &[
            (
                "src/lib.rs",
                "mod traits;\npub fn run() { let a = traits::A; a.work(); }\n",
            ),
            (
                "src/traits.rs",
                "pub struct A;\nimpl A { pub fn work(&self) {} }\n",
            ),
        ],
    );
    let ev = evidence_for(&scan, "run");
    let work: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "work").collect();
    assert_eq!(work.len(), 1, "{work:?}");
    assert_eq!(work[0]["edge_added"], true, "{work:?}");
}

#[test]
fn unit_struct_plain_path_binding_resolves_when_graph_proven() {
    let scan = scan(
        "unit_struct_plain_path_binding_resolves_when_graph_proven",
        &[
            ("src/lib.rs", "pub struct A;\nimpl A { pub fn work(&self) {} }\npub fn run() { let a = A; a.work(); }\n"),
        ],
    );
    let ev = evidence_for(&scan, "run");
    let work: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "work").collect();
    assert_eq!(work.len(), 1, "{work:?}");
    assert_eq!(work[0]["edge_added"], true, "{work:?}");
}

#[test]
fn const_path_binding_does_not_resolve_as_unit_struct() {
    let scan = scan(
        "const_path_binding_does_not_resolve_as_unit_struct",
        &[
            ("src/lib.rs", "pub const A: i32 = 1;\npub struct B;\nimpl B { pub fn work(&self) {} }\npub fn run() { let a = A; a.work(); }\n"),
        ],
    );
    let ev = evidence_for(&scan, "run");
    let work: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "work").collect();
    assert_eq!(work.len(), 1, "{work:?}");
    assert_eq!(work[0]["edge_added"], false, "{work:?}");
}

#[test]
fn rust_default_constructor_binding_is_proven() {
    let scan = scan(
        "rust_default_constructor_binding_is_proven",
        &[(
            "src/lib.rs",
            "#[derive(Default)]\npub struct Config;\nimpl Config { pub fn validate(&self) {} }\npub fn run() { let cfg = Config::default(); cfg.validate(); }\n",
        )],
    );
    let ev = evidence_for(&scan, "run");
    let val: Vec<_> = ev
        .into_iter()
        .filter(|e| e["callee"] == "validate")
        .collect();
    assert!(
        val.iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "Config"),
        "Config::default() must prove cfg.validate(): {val:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
}

#[test]
fn rust_smart_pointer_arc_box_rc_deref_is_proven() {
    let scan = scan(
        "rust_smart_pointer_arc_box_rc_deref_is_proven",
        &[(
            "src/lib.rs",
            r#"
use std::sync::Arc;
use std::rc::Rc;
pub struct Server;
impl Server {
    pub fn new() -> Self { Server }
    pub fn start(&self) {}
}
pub fn via_arc_param(s: Arc<Server>) { s.start(); }
pub fn via_nested_box_arc(s: Box<Arc<Server>>) { s.start(); }
pub fn via_arc_ctor() { let s = Arc::new(Server::new()); s.start(); }
pub fn via_rc_ctor() { let s = Rc::new(Server::new()); s.start(); }
"#,
        )],
    );
    for caller in [
        "via_arc_param",
        "via_nested_box_arc",
        "via_arc_ctor",
        "via_rc_ctor",
    ] {
        let ev = evidence_for(&scan, caller);
        let starts: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "start").collect();
        assert!(
            starts.iter().any(|e| e["edge_added"] == true),
            "{caller} must prove concrete smart-pointer deref call: {starts:?}"
        );
    }
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
    assert_eq!(scan["provenance"]["heuristic_edges"], 0);
}

#[test]
fn rust_smart_pointer_dyn_trait_stays_silent() {
    let scan = scan(
        "rust_smart_pointer_dyn_trait_stays_silent",
        &[(
            "src/lib.rs",
            r#"
use std::sync::Arc;
pub trait Runner { fn run(&self); }
pub struct Worker;
impl Worker { pub fn run(&self) {} }
impl Runner for Worker { fn run(&self) {} }
pub fn via_box_dyn(r: Box<dyn Runner>) { r.run(); }
pub fn via_arc_dyn(r: Arc<dyn Runner>) { r.run(); }
"#,
        )],
    );
    for caller in ["via_box_dyn", "via_arc_dyn"] {
        let ev = evidence_for(&scan, caller);
        let runs: Vec<_> = ev.into_iter().filter(|e| e["callee"] == "run").collect();
        assert!(
            runs.iter().all(|e| e["edge_added"] != true),
            "{caller} over dyn Trait must stay silent, never guess concrete impl: {runs:?}"
        );
    }
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
}
