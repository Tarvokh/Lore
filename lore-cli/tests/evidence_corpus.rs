//! Frozen evidence corpus.
//!
//! A real `lore scan` is run over the checked-in fixture tree in
//! `lore-cli/tests/fixtures/evidence_corpus`. The assertions below are of two
//! kinds:
//!
//! 1. Semantic oracles for the decisions that motivated this layer (long
//!    re-export chains, re-export cycles, typed receivers beating bare names,
//!    `self` through the impl header, and the still-labeled heuristic).
//! 2. A frozen manifest of the complete evidence table plus the graph and
//!    full-state hashes. Any drift in resolution, ordering, evidence fields,
//!    or package-aware identity fails this test instead of being discovered in
//!    a production graph.
//!
//! This is an integration test on purpose: keeping it under `tests/` means it
//! does not add synthetic functions to the source tree that `lore scan`
//! dogfoods. `path`, `root`, and tool versions are excluded from the manifest;
//! UnitIds in the fixture are repository-relative, so it is portable across
//! checkouts.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use lore_ir::ContentHash;
use serde_json::Value;

/// Frozen digest of the fixture corpus. Regenerate deliberately (and review
/// the semantic oracles above) before replacing this value.
const FROZEN_MANIFEST: &str = concat!(
    "architecture_hash=f367599cd6b2689885505892e4feee00c378b2a29c685add83bf74ea15dec82c\n",
    "calls_edges=25\n",
    "constitution_digest=4851abac28b8f0d07be149cbb9175c422122c4551dbfba8219face31e92cfa18\n",
    "decision.ambiguous=2\n",
    "decision.edge=26\n",
    "decision.no_candidates=10\n",
    "decision.recursive=1\n",
    "edges_digest=560ccda7ded4bcf7cf15eee80f5c20a44821389aa6972c5c1b552fefe439bac9\n",
    "evidence_digest=113e064ccc0812aedc3bf05d0e98c6f25810925223d705090014e923736adf42\n",
    "evidence_records=39\n",
    "fact_link.derived_literal=3\n",
    "fact_link.literal=18\n",
    "fact_link.none=16\n",
    "fact_link.unique_name=2\n",
    "files=30\n",
    "graph_hash=831d0e854306c41630037c013cd7d63a42354832eb3c1044da17e7960b804174\n",
    "receiver_source.alias=1\n",
    "receiver_source.annotation=6\n",
    "receiver_source.constructor=1\n",
    "receiver_source.impl_self=2\n",
    "receiver_source.option_pattern=2\n",
    "receiver_source.parameter=6\n",
    "receiver_source.return_type=2\n",
    "receiver_source.struct_field=3\n",
    "resolution.exact=15\n",
    "resolution.inferred=23\n",
    "resolution.refused=1\n",
    "unit_count=113",
);

/// Both tests reuse one output file; serialize scans so neither reads a
/// half-written JSON document.
static SCAN_LOCK: Mutex<()> = Mutex::new(());

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("evidence_corpus")
}

fn scan_fixture() -> Value {
    let _guard = SCAN_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let dir = fixture_dir();
    assert!(
        dir.is_dir(),
        "missing evidence corpus fixture: {}",
        dir.display()
    );
    let out = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("target")
        .join("lore-evidence-corpus")
        .join("scan.json");
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).expect("create corpus output dir");
    }
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .arg("scan")
        .arg("--root")
        .arg(&dir)
        .arg(&dir)
        .arg("--max-hotspots")
        .arg("0")
        .arg("--out")
        .arg(&out)
        .status()
        .expect("run lore scan for evidence corpus");
    assert!(status.success(), "lore scan failed for evidence corpus");
    let text = fs::read_to_string(&out).expect("read corpus scan output");
    serde_json::from_str(&text).expect("parse corpus scan output")
}

fn digest(text: &str) -> String {
    ContentHash::from_content(text).as_str().to_string()
}

fn counts(records: &[Value], key: &str) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for record in records {
        if let Some(value) = record.get(key).and_then(Value::as_str) {
            *out.entry(value.to_string()).or_insert(0) += 1;
        }
    }
    out
}

fn manifest(scan: &Value) -> String {
    let records = scan["call_evidence"]
        .as_array()
        .expect("call_evidence array");

    let mut edges: Vec<String> = records
        .iter()
        .filter(|record| record["edge_added"].as_bool() == Some(true))
        .map(|record| {
            format!(
                "{}->{}",
                record["from"].as_str().unwrap_or("?"),
                record["to"].as_str().unwrap_or("?")
            )
        })
        .collect();
    edges.sort();

    let evidence_bytes = serde_json::to_string(records).expect("serialize evidence");
    let mut lines = vec![
        format!("files={}", scan["files"].as_u64().unwrap_or(0)),
        format!("unit_count={}", scan["unit_count"].as_u64().unwrap_or(0)),
        format!("calls_edges={}", scan["calls_edges"].as_u64().unwrap_or(0)),
        format!("graph_hash={}", scan["graph_hash"].as_str().unwrap_or("?")),
        format!(
            "architecture_hash={}",
            scan["architecture_hash"].as_str().unwrap_or("?")
        ),
        format!(
            "constitution_digest={}",
            scan["constitution_digest"].as_str().unwrap_or("?")
        ),
        format!("evidence_records={}", records.len()),
        format!("evidence_digest={}", digest(&evidence_bytes)),
        format!("edges_digest={}", digest(&edges.join("\n"))),
    ];
    for (name, key) in [
        ("decision", "decision"),
        ("resolution", "resolution"),
        ("receiver_source", "receiver_source"),
        ("fact_link", "fact_link"),
    ] {
        for (value, count) in counts(records, key) {
            lines.push(format!("{name}.{value}={count}"));
        }
    }
    lines.sort();
    lines.join("\n")
}

fn label(scan: &Value, id: &str) -> String {
    scan["units"]
        .as_array()
        .expect("units array")
        .iter()
        .find(|unit| unit["id"].as_str() == Some(id))
        .map(|unit| {
            format!(
                "{}::{}",
                unit["file_path"].as_str().unwrap_or("?"),
                unit["name"].as_str().unwrap_or("?")
            )
        })
        .unwrap_or_else(|| format!("<unknown unit {id}>"))
}

fn unit_id(scan: &Value, caller: &str) -> String {
    let (file, name) = caller
        .rsplit_once("::")
        .unwrap_or_else(|| panic!("bad caller label: {caller}"));
    scan["units"]
        .as_array()
        .expect("units array")
        .iter()
        .find(|unit| {
            unit["name"].as_str() == Some(name)
                && unit["file_path"]
                    .as_str()
                    .is_some_and(|path| path.ends_with(file))
        })
        .map(|unit| unit["id"].as_str().unwrap_or("?").to_string())
        .unwrap_or_else(|| panic!("no unit for {caller}"))
}

fn find<'a>(scan: &Value, records: &'a [Value], caller: &str, callee: &str) -> &'a Value {
    let id = unit_id(scan, caller);
    records
        .iter()
        .find(|record| {
            record["from"].as_str() == Some(id.as_str())
                && record["callee"].as_str() == Some(callee)
        })
        .unwrap_or_else(|| panic!("no evidence for {caller} -> {callee}"))
}

fn find_with_receiver<'a>(
    scan: &Value,
    records: &'a [Value],
    caller: &str,
    callee: &str,
    receiver: &str,
) -> &'a Value {
    let id = unit_id(scan, caller);
    records
        .iter()
        .find(|record| {
            record["from"].as_str() == Some(id.as_str())
                && record["callee"].as_str() == Some(callee)
                && record["receiver"].as_str() == Some(receiver)
        })
        .unwrap_or_else(|| panic!("no evidence for {caller} -> {receiver}.{callee}"))
}

fn record_string<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn has_tier(record: &Value, tier: &str) -> bool {
    record["lookups"].as_array().is_some_and(|lookups| {
        lookups
            .iter()
            .any(|lookup| lookup["tier"].as_str() == Some(tier))
    })
}

#[test]
fn frozen_evidence_corpus_is_stable() {
    let scan = scan_fixture();
    let actual = manifest(&scan);
    if std::env::var_os("LORE_PRINT_EVIDENCE_MANIFEST").is_some() {
        // Deliberate regeneration aid: review the semantic oracles first, then
        // copy this output into FROZEN_MANIFEST in a separate, reviewed change.
        // Printing never mutates the golden value; re-baselining is a contract
        // change and must be accompanied by a test-delta explanation.
        eprintln!(
            "WARNING: regenerating evidence manifest. Review semantic oracles and \
             the graph_hash/edge delta before replacing FROZEN_MANIFEST."
        );
        println!("--- BEGIN EVIDENCE MANIFEST ---\n{actual}\n--- END EVIDENCE MANIFEST ---");
    }
    assert_eq!(actual, FROZEN_MANIFEST);
}

#[test]
fn decoy_return_type_withdraws_the_edge_in_ci() {
    // Mutation phase: CI runs this with the rest of `cargo test`. It proves the
    // proxy is honest by breaking it — a second written return type for `build`
    // must remove the edge rather than silently keeping or guessing it.
    let _guard = SCAN_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let dir = std::env::temp_dir().join(format!("lore_mutation_{}", std::process::id()));
    let src = dir.join("src");
    fs::create_dir_all(&src).expect("create mutation fixture dir");
    let original = fs::read_to_string(fixture_dir().join("src").join("syntax_facts.rs"))
        .expect("read syntax facts fixture");
    let mutated = format!(
        "{original}\n\n// mutation: a second written return type for the same bare name\n\
         pub struct Other;\nfn build() -> Other {{ Other }}\n\
         impl Other {{ pub fn halt(&self) {{}} }}\n"
    );
    let file = src.join("syntax_facts.rs");
    fs::write(&file, mutated).expect("write mutated fixture");

    let out = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("target")
        .join("lore-mutation-scan.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .arg("scan")
        .arg("--root")
        .arg(&dir)
        .arg(&dir)
        .arg("--max-hotspots")
        .arg("0")
        .arg("--out")
        .arg(&out)
        .status()
        .expect("run lore scan for mutation fixture");
    assert!(status.success(), "mutation scan failed");
    let scan: Value = serde_json::from_str(&fs::read_to_string(&out).expect("read mutation scan"))
        .expect("parse mutation scan");
    let records = scan["call_evidence"]
        .as_array()
        .expect("call_evidence array");

    let ret = find(
        &scan,
        records,
        "src/syntax_facts.rs::return_type_fact",
        "halt",
    );
    assert_eq!(ret["edge_added"].as_bool(), Some(false));
    assert_eq!(record_string(ret, "fact_link"), Some("none"));
    assert!(ret["receiver_type"].is_null());
    assert_eq!(
        scan["provenance"]["fact_link_unique_name"].as_u64(),
        Some(0)
    );

    // Control: a written constructor fact must survive the same mutation.
    let ctor = find(
        &scan,
        records,
        "src/syntax_facts.rs::constructor_fact",
        "act",
    );
    assert_eq!(ctor["edge_added"].as_bool(), Some(true));
    assert_eq!(record_string(ctor, "fact_link"), Some("literal"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn semantic_oracles_hold_on_the_frozen_fixture() {
    let scan = scan_fixture();
    let records = scan["call_evidence"]
        .as_array()
        .expect("call_evidence array");

    // The depth cap is gone: a twelve-hop re-export chain reaches its target.
    let chain = find(
        &scan,
        records,
        "src/chain/caller.rs::through_twelve_hops",
        "item",
    );
    assert_eq!(chain["decision"].as_str(), Some("edge"));
    assert!(
        record_string(chain, "to")
            .is_some_and(|to| label(&scan, to).ends_with("src/chain/m12.rs::item")),
        "twelve-hop chain resolved to {}",
        chain["to"]
            .as_str()
            .map(|to| label(&scan, to))
            .unwrap_or_default()
    );
    assert_eq!(chain["resolution"].as_str(), Some("exact"));
    assert!(has_tier(chain, "reexport_named"));

    // A `pub use` inside an inline module is reachable through that module's
    // key, but must not leak as a bare alias into sibling modules.
    let inline_named = find(&scan, records, "src/reexport.rs::through", "item");
    assert_eq!(inline_named["decision"].as_str(), Some("edge"));
    assert_eq!(inline_named["resolution"].as_str(), Some("exact"));
    assert!(record_string(inline_named, "to")
        .is_some_and(|to| label(&scan, to).ends_with("src/reexport.rs::item")));
    assert!(has_tier(inline_named, "reexport_named"));

    let inline_glob = find(&scan, records, "src/reexport.rs::through_glob", "item");
    assert_eq!(inline_glob["decision"].as_str(), Some("edge"));
    assert!(record_string(inline_glob, "to")
        .is_some_and(|to| label(&scan, to).ends_with("src/reexport.rs::item")));
    assert!(has_tier(inline_glob, "reexport_glob"));

    let inline_glob_qualified = find(&scan, records, "src/alias.rs::glob_export", "item");
    assert_eq!(inline_glob_qualified["decision"].as_str(), Some("edge"));
    assert!(record_string(inline_glob_qualified, "to")
        .is_some_and(|to| label(&scan, to).ends_with("src/reexport.rs::item")));
    assert!(has_tier(inline_glob_qualified, "reexport_glob"));

    // A re-export cycle terminates conservatively instead of looping or
    // falling back to the ambiguous bare name.
    let cycle = find(&scan, records, "src/cycle/caller.rs::through_cycle", "item");
    assert_ne!(cycle["decision"].as_str(), Some("edge"));
    assert!(cycle["to"].is_null());
    assert_eq!(cycle["edge_added"].as_bool(), Some(false));

    // A known receiver beats a local bare-name decoy: `external::len` exists,
    // but `String::len` does not resolve to it.
    let external = find(&scan, records, "src/external.rs::external", "len");
    assert_eq!(external["decision"].as_str(), Some("no_candidates"));
    assert_eq!(external["resolution"].as_str(), Some("inferred"));
    assert_eq!(external["receiver_type"].as_str(), Some("String"));
    assert_eq!(external["receiver_source"].as_str(), Some("parameter"));
    assert_eq!(external["edge_added"].as_bool(), Some(false));
    assert!(has_tier(external, "receiver_parameter"));
    assert!(!has_tier(external, "field_bare_name"));

    // When no type fact exists, no unique-bare-name heuristic edge is emitted.
    let guess = find(&scan, records, "src/heuristic.rs::guess", "ping");
    assert_eq!(guess["resolution"].as_str(), Some("refused"));
    assert_eq!(record_string(guess, "receiver"), Some("candidate"));
    assert!(guess["receiver_type"].is_null());
    assert_eq!(guess["decision"].as_str(), Some("no_candidates"));
    assert_eq!(guess["edge_added"].as_bool(), Some(false));
    assert!(has_tier(guess, "field_no_receiver_type_refused"));

    // Constructor: `let w = Widget::new()` anchors the receiver in source text.
    let ctor = find(
        &scan,
        records,
        "src/syntax_facts.rs::constructor_fact",
        "act",
    );
    assert_eq!(ctor["decision"].as_str(), Some("edge"));
    assert_eq!(ctor["resolution"].as_str(), Some("inferred"));
    assert_eq!(ctor["receiver_source"].as_str(), Some("constructor"));
    assert_eq!(ctor["receiver_type"].as_str(), Some("Widget"));
    assert!(has_tier(ctor, "receiver_constructor"));

    // Return type: `build()` has one explicit `-> Widget` in the workspace.
    let ret = find(
        &scan,
        records,
        "src/syntax_facts.rs::return_type_fact",
        "halt",
    );
    assert_eq!(ret["decision"].as_str(), Some("edge"));
    assert_eq!(ret["resolution"].as_str(), Some("inferred"));
    assert_eq!(ret["receiver_source"].as_str(), Some("return_type"));
    assert_eq!(ret["receiver_type"].as_str(), Some("Widget"));
    assert!(has_tier(ret, "receiver_return_type"));

    // Clone alias: `w2` carries the written type of its source local `w`.
    let alias = find(&scan, records, "src/syntax_facts.rs::alias_fact", "pulse");
    assert_eq!(alias["decision"].as_str(), Some("edge"));
    assert_eq!(alias["resolution"].as_str(), Some("inferred"));
    assert_eq!(alias["receiver_source"].as_str(), Some("alias"));
    assert_eq!(alias["receiver_type"].as_str(), Some("Widget"));
    assert!(has_tier(alias, "receiver_alias"));

    // Option pattern: `Some(w)` over `opt: Option<&Widget>` binds `w: Widget`.
    let option = find(
        &scan,
        records,
        "src/syntax_facts.rs::option_pattern_fact",
        "spin",
    );
    assert_eq!(option["decision"].as_str(), Some("edge"));
    assert_eq!(option["resolution"].as_str(), Some("inferred"));
    assert_eq!(option["receiver_source"].as_str(), Some("option_pattern"));
    assert_eq!(option["receiver_type"].as_str(), Some("Widget"));
    assert!(has_tier(option, "receiver_option_pattern"));

    // `if let Some(w) = &opt` uses the same written `Option<T>` annotation;
    // only the leading `&` is reduced, with no library semantics involved.
    let if_let = find(
        &scan,
        records,
        "src/syntax_facts.rs::if_let_option_fact",
        "twist",
    );
    assert_eq!(if_let["decision"].as_str(), Some("edge"));
    assert_eq!(if_let["resolution"].as_str(), Some("inferred"));
    assert_eq!(if_let["receiver_source"].as_str(), Some("option_pattern"));
    assert_eq!(if_let["receiver_type"].as_str(), Some("Widget"));
    assert!(has_tier(if_let, "receiver_option_pattern"));

    // `fact_link` is a separate axis: written receivers are literal or derived,
    // while `return_type` is only a uniqueness proxy.
    assert_eq!(record_string(external, "fact_link"), Some("literal"));
    assert_eq!(record_string(guess, "fact_link"), Some("none"));
    assert_eq!(record_string(ctor, "fact_link"), Some("literal"));
    assert_eq!(record_string(ret, "fact_link"), Some("unique_name"));
    assert_eq!(record_string(alias, "fact_link"), Some("derived_literal"));
    assert_eq!(record_string(option, "fact_link"), Some("derived_literal"));
    assert_eq!(record_string(if_let, "fact_link"), Some("derived_literal"));

    // Every shallow type source is represented in the corpus.
    for source in [
        "annotation",
        "parameter",
        "impl_self",
        "struct_field",
        "constructor",
        "return_type",
        "alias",
        "option_pattern",
    ] {
        assert!(
            records
                .iter()
                .any(|record| record["receiver_source"].as_str() == Some(source)),
            "no evidence record with receiver_source={source}"
        );
    }
    let restart = find(&scan, records, "src/calls.rs::restart", "run");
    assert_eq!(restart["receiver"].as_str(), Some("self"));
    assert_eq!(restart["receiver_type"].as_str(), Some("Engine"));
    assert_eq!(restart["receiver_source"].as_str(), Some("impl_self"));
    assert!(has_tier(restart, "receiver_impl_self"));

    let chained = find_with_receiver(
        &scan,
        records,
        "src/calls.rs::annotated",
        "run",
        "cfg.inner",
    );
    assert_eq!(chained["receiver"].as_str(), Some("cfg.inner"));
    assert_eq!(chained["receiver_type"].as_str(), Some("Engine"));
    assert_eq!(chained["receiver_source"].as_str(), Some("struct_field"));

    // Recursion remains a distinct decision, not an architectural edge.
    let recursive = find(&scan, records, "src/recursive.rs::recurse", "recurse");
    assert_eq!(recursive["decision"].as_str(), Some("recursive"));
    assert_eq!(recursive["edge_added"].as_bool(), Some(false));
}

fn collect_rs_text(dir: &Path) -> String {
    fn visit(dir: &Path, out: &mut String) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                visit(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push_str(&fs::read_to_string(&path).expect("read fixture source"));
            }
        }
    }
    let mut out = String::new();
    visit(dir, &mut out);
    out
}

#[test]
fn receiver_types_are_written_in_source_and_every_edge_declares_a_basis() {
    let scan = scan_fixture();
    let source = collect_rs_text(&fixture_dir());
    let records = scan["call_evidence"]
        .as_array()
        .expect("call_evidence array");

    let mut typed = 0usize;
    for record in records {
        let Some(ty) = record["receiver_type"].as_str() else {
            continue;
        };
        let link = record["fact_link"].as_str().unwrap_or("none");
        if link == "none" {
            continue;
        }
        assert!(
            source.contains(ty),
            "receiver type {ty} is not written in any scanned .rs file"
        );
        let expected = match record["receiver_source"].as_str() {
            Some("return_type") => "unique_name",
            Some("alias") | Some("option_pattern") => "derived_literal",
            Some(_) => "literal",
            None => "none",
        };
        assert_eq!(link, expected, "fact_link must follow receiver_source");
        typed += 1;
    }
    assert!(typed > 0, "fixture must contain typed receiver facts");

    let no_basis: usize = records
        .iter()
        .filter(|record| record["edge_added"].as_bool() == Some(true))
        .filter(|record| {
            let resolution = record["resolution"].as_str().unwrap_or("");
            resolution != "exact"
                && resolution != "heuristic"
                && record["fact_link"].as_str().unwrap_or("none") == "none"
        })
        .count();
    assert_eq!(no_basis, 0, "an inserted edge without a declared basis");
    assert_eq!(scan["provenance"]["edges_without_basis"].as_u64(), Some(0));

    for record in records {
        let Some(proxies) = record["proxy_candidates"].as_array() else {
            continue;
        };
        if proxies.is_empty() {
            continue;
        }
        assert!(
            matches!(
                record["resolution"].as_str(),
                Some("heuristic") | Some("refused")
            ),
            "proxy candidates are only for untyped field calls"
        );
        assert!(
            record["receiver_type"].is_null(),
            "a written receiver type must resolve by fact, not by proxy"
        );
        for proxy in proxies {
            let owner = proxy["owner_type"].as_str().expect("proxy owner");
            assert!(
                source.contains(owner),
                "proxy owner type {owner} is not written in any scanned .rs file"
            );
            assert_eq!(proxy["method"].as_str(), record["callee"].as_str());
        }
    }
}
