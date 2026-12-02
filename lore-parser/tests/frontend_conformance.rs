//! Conformance harness for the language-agnostic frontend contract.
//!
//! `docs/FRONTENDS.md` is the source of truth; this test is its executable
//! half. It runs the registered Rust backend through the checks every backend
//! must pass, without touching IR identity, hashes, or scan JSON.

use std::path::PathBuf;

use lore_ir::{EdgeKind, UnitKind};
use lore_parser::{ParseResult, Parser, RustParser, FRONTEND_CONTRACT_VERSION};
use serde_json::Value;

fn parse(path: &str, source: &str) -> ParseResult {
    RustParser::new()
        .parse(path, source)
        .expect("parse fixture")
}

fn json(result: &ParseResult) -> Value {
    serde_json::to_value(result).expect("serialize ParseResult")
}

fn collect_bad_keys(value: &Value, bad: &[&str], out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let lowered = key.to_ascii_lowercase();
                if bad.iter().any(|b| lowered.contains(b)) {
                    out.push(key.clone());
                }
                collect_bad_keys(child, bad, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_bad_keys(item, bad, out);
            }
        }
        _ => {}
    }
}

#[test]
fn frontend_contract_version_is_documented() {
    let doc = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../docs/FRONTENDS.md"),
    )
    .expect("docs/FRONTENDS.md must exist");
    assert!(doc.contains("Frontend Contract (v1)"));
    assert!(doc.contains("FRONTEND_CONTRACT_VERSION"));
    assert_eq!(FRONTEND_CONTRACT_VERSION, 1);
}

#[test]
fn rust_backend_is_byte_deterministic() {
    let source = r#"
pub struct A;
pub trait T { fn run(&self); }
impl T for A { fn run(&self) {} }
pub fn caller(a: A) { a.run(); helper(); }
fn helper() {}
"#;
    let first = json(&parse("src/lib.rs", source));
    let second = json(&parse("src/lib.rs", source));
    let third = json(&RustParser::new().parse("src/lib.rs", source).unwrap());
    assert_eq!(first, second, "same parser instance drifted");
    assert_eq!(first, third, "separate parser instances drifted");
}

#[test]
fn identity_is_path_scoped() {
    let source = "pub fn same() {}\n";
    let a = parse("src/a.rs", source);
    let b = parse("src/b.rs", source);
    let ids_a: Vec<&str> = a.units.iter().map(|u| u.id.as_str()).collect();
    let ids_b: Vec<&str> = b.units.iter().map(|u| u.id.as_str()).collect();
    assert!(!ids_a.is_empty());
    assert!(
        ids_a.iter().all(|id| !ids_b.contains(id)),
        "identical source at different paths must not share unit ids"
    );
}

#[test]
fn parse_result_has_no_clock_or_random_fields() {
    let result = parse(
        "src/lib.rs",
        "pub fn f() {}\npub struct S;\nimpl S { fn m(&self) {} }\n",
    );
    let mut bad = Vec::new();
    collect_bad_keys(
        &json(&result),
        &[
            "created_at",
            "updated_at",
            "timestamp",
            "random",
            "nonce",
            "pid",
        ],
        &mut bad,
    );
    assert!(
        bad.is_empty(),
        "clock/random-derived fields in ParseResult: {bad:?}"
    );
}

#[test]
fn frontends_never_emit_calls_edges() {
    let snippets = [
        "pub fn a() { b(); } fn b() {}",
        "pub struct A; impl A { fn ping(&self) {} } fn f(x: A) { x.ping(); }",
        "pub trait T { fn run(&self); } pub struct A; impl T for A { fn run(&self) {} }",
        "pub fn g() { for x in [1, 2] { drop(x); } }",
    ];
    for (idx, source) in snippets.iter().enumerate() {
        let result = parse("src/lib.rs", source);
        assert!(
            result.edges.iter().all(|e| e.kind != EdgeKind::Calls),
            "snippet {idx}: frontends must emit UnresolvedCall, not Calls edges"
        );
        assert!(
            !result.unresolved_calls.is_empty() || idx >= 2,
            "snippet {idx}: call facts must be exported for project-wide resolution"
        );
    }
}

#[test]
fn refused_generic_trait_impls_emit_no_impl_units() {
    let cases = [
        (
            "bounded",
            "pub struct A; pub struct W<T> { i: T }\npub trait Q { fn step(&self); }\nimpl<T: Clone> Q for W<T> { fn step(&self) {} }\n",
            "step",
        ),
        (
            "where",
            "pub struct A; pub struct W<T> { i: T }\npub trait R { fn tick(&self); }\nimpl<T> R for W<T> where T: Clone { fn tick(&self) {} }\n",
            "tick",
        ),
        (
            "blanket",
            "pub struct A; pub trait Z { fn zap(&self); }\nimpl<T> Z for T { fn zap(&self) {} }\n",
            "zap",
        ),
        (
            "nested",
            "pub struct A; pub struct W<T> { i: T }\npub trait S { fn jump(&self); }\nimpl<T> S for W<Vec<T>> { fn jump(&self) {} }\n",
            "jump",
        ),
    ];
    for (name, source, method) in cases {
        let result = parse("src/lib.rs", source);
        // The trait signature itself is one Method unit. A refused impl adds
        // no second (impl-body) unit with that name.
        let method_units = result
            .units
            .iter()
            .filter(|u| u.kind == UnitKind::Method && u.name == method)
            .count();
        assert_eq!(
            method_units, 1,
            "{name}: refused impl must not emit an impl method unit"
        );
        assert!(
            result.edges.iter().all(|e| e.kind != EdgeKind::Implements),
            "{name}: refused impl must not emit an Implements edge"
        );
    }
}

#[test]
fn narrow_generic_trait_impl_emits_method_unit() {
    let result = parse(
        "src/lib.rs",
        "pub struct A; pub struct W<T> { i: T }\npub trait T { fn run(&self); }\nimpl<T> T for W<T> { fn run(&self) {} }\n",
    );
    let run_units = result
        .units
        .iter()
        .filter(|u| u.kind == UnitKind::Method && u.name == "run")
        .count();
    assert!(
        run_units >= 2,
        "narrow proven impl must add an impl method unit beyond the trait signature"
    );
    assert!(
        result.edges.iter().any(|e| e.kind == EdgeKind::Implements),
        "narrow proven impl must emit an Implements edge"
    );
}
