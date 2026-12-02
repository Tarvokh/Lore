//! Deterministic property test for call-graph soundness.
//!
//! A fixed-seed generator builds small Rust bodies from proof-relevant shapes
//! (typed/untyped bindings, shadowing blocks, wrappers, generic fields, free
//! calls). It does not assert that a particular edge exists. It asserts the
//! invariants that must hold for *every* generated body: no edge without a
//! basis, no inconsistent edge/evidence pair, no dangling target, and stable
//! output across repeated scans.
//!
//! The generator and its seed live only in this test; product scanning stays
//! free of randomness.

use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*: deterministic, no external crate, test-only.
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = (self.next() % items.len() as u64) as usize;
        &items[idx]
    }
}

fn scan_once(label: &str, dir: &std::path::Path, out_name: &str) -> Value {
    let out = dir.join(out_name);
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .arg("scan")
        .arg("--root")
        .arg(dir)
        .arg(dir)
        .arg("--all-rs")
        .arg("--max-hotspots")
        .arg("0")
        .arg("--out")
        .arg(&out)
        .status()
        .expect("run lore scan");
    assert!(status.success(), "lore scan failed for {label}");
    let text = fs::read_to_string(&out).expect("read scan output");
    serde_json::from_str(&text).expect("parse scan output")
}

fn fixture_dir(label: &str) -> std::path::PathBuf {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lore_property_{}_{}_{}",
        label,
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).expect("create fixture dir");
    dir
}

fn statement(rng: &mut Rng, idx: usize) -> String {
    let templates = [
        |i: usize| format!("let v{i}: A = A; v{i}.ping();"),
        |i: usize| format!("let v{i}: B = B; v{i}.ping();"),
        |i: usize| format!("let v{i} = A; v{i}.ping();"),
        |i: usize| format!("{{ let v{i}: B = B; v{i}.ping(); }}"),
        |i: usize| format!("{{ let v{i}: A = A; v{i}.ping(); }} v{i};"),
        |i: usize| format!("let w{i}: Wrap<A> = Wrap {{ inner: A }}; w{i}.inner.ping();"),
        |i: usize| {
            format!("let o{i}: Option<A> = Some(A); if let Some(x{i}) = o{i} {{ x{i}.ping(); }}")
        },
        |i: usize| {
            format!("let r{i}: Result<B, A> = Ok(B); if let Ok(y{i}) = r{i} {{ y{i}.ping(); }}")
        },
        |i: usize| format!("ping(); let v{i}: A = A; v{i}.ping();"),
        |i: usize| format!("free_ping(); let v{i}: B = B; v{i}.ping();"),
    ];
    let f = rng.pick(&templates);
    f(idx)
}

fn generate_body(rng: &mut Rng) -> String {
    let count = 5 + (rng.next() % 6) as usize;
    let mut body = String::new();
    for idx in 0..count {
        body.push_str("    ");
        body.push_str(&statement(rng, idx));
        body.push('\n');
    }
    body
}

fn evidence_fingerprint(scan: &Value) -> u64 {
    let mut lines: Vec<String> = scan["call_evidence"]
        .as_array()
        .expect("call_evidence array")
        .iter()
        .map(|e| {
            format!(
                "{}|{}|{}|{}|{}|{}|{}|{}",
                e["from"].as_str().unwrap_or(""),
                e["to"].as_str().unwrap_or(""),
                e["callee"].as_str().unwrap_or(""),
                e["decision"].as_str().unwrap_or(""),
                e["resolution"].as_str().unwrap_or(""),
                e["receiver_type"].as_str().unwrap_or(""),
                e["fact_link"].as_str().unwrap_or(""),
                e["edge_added"].as_bool().unwrap_or(false),
            )
        })
        .collect();
    lines.sort();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for line in lines {
        for b in line.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn assert_sound(label: &str, scan: &Value) {
    let prov = &scan["provenance"];
    assert_eq!(
        prov["edges_without_basis"].as_u64(),
        Some(0),
        "{label}: edge without basis: {prov}"
    );
    assert!(
        prov.get("heuristic_edges").is_some(),
        "{label}: heuristic_edges must be reported"
    );

    let units = scan["units"].as_array().expect("units array");
    let unit_ids: Vec<&str> = units.iter().filter_map(|u| u["id"].as_str()).collect();
    let evidence = scan["call_evidence"]
        .as_array()
        .expect("call_evidence array");

    for e in evidence {
        let callee = e["callee"].as_str().unwrap_or("");
        let decision = e["decision"].as_str().unwrap_or("");
        let added = e["edge_added"].as_bool().unwrap_or(false);
        let to = e["to"].as_str();
        if added {
            assert_eq!(
                decision, "edge",
                "{label}: edge_added with decision={decision} for {callee}: {e}"
            );
            let target = to.unwrap_or("");
            assert!(
                unit_ids.contains(&target),
                "{label}: edge to unknown unit {target} for {callee}"
            );
        } else {
            assert_ne!(
                decision, "edge",
                "{label}: decision=edge without edge_added for {callee}: {e}"
            );
        }
    }

    // The serialized `edges` field is a count, not an array. The graph-side
    // count must be backed by at least that many evidenced edge decisions.
    let evidenced_count = evidence
        .iter()
        .filter(|e| e["edge_added"].as_bool().unwrap_or(false))
        .count();
    let calls = scan["calls_edges"].as_u64().expect("calls_edges count");
    assert!(
        calls as usize <= evidenced_count,
        "{label}: calls_edges={calls} but only {evidenced_count} evidenced insertions"
    );
}

#[test]
fn generated_bodies_keep_call_graph_sound_and_deterministic() {
    let mut rng = Rng(0x5EED_1234_ABCD_0011);
    for case in 0..12 {
        let label = format!("case{case}");
        let dir = fixture_dir(&label);
        let body = generate_body(&mut rng);
        let source = format!(
            r#"
pub struct A; pub struct B; pub struct C;
impl A {{ pub fn ping(&self) {{}} }}
impl B {{ pub fn ping(&self) {{}} }}
impl C {{ pub fn ping(&self) {{}} }}
pub fn free_ping() {{}}
fn ping() {{}}
pub struct Wrap<T> {{ inner: T }}
pub fn f() {{
{body}
}}
"#
        );
        fs::write(dir.join("src").join("lib.rs"), source).expect("write fixture source");

        let first = scan_once(&label, &dir, "first.json");
        let second = scan_once(&label, &dir, "second.json");
        assert_sound(&label, &first);

        assert_eq!(
            first["graph_hash"].as_str(),
            second["graph_hash"].as_str(),
            "{label}: graph_hash drift across identical scans"
        );
        assert_eq!(
            first["architecture_hash"].as_str(),
            second["architecture_hash"].as_str(),
            "{label}: architecture_hash drift across identical scans"
        );
        assert_eq!(
            evidence_fingerprint(&first),
            evidence_fingerprint(&second),
            "{label}: call_evidence drift across identical scans"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
