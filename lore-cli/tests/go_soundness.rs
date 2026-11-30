//! Soundness regressions for the Go frontend.
//!
//! Same method as call_graph_soundness.rs: build a throwaway Go workspace,
//! run the real `lore scan` binary, and assert on `call_evidence`. The oracle
//! is conservative: proven calls must exist, and every refused/dynamic shape
//! must stay silent. No fixture enters the frozen evidence corpus.

use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn scan(label: &str, files: &[(&str, &str)]) -> Value {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lore_go_soundness_{}_{}_{}",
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
    let _ = fs::remove_dir_all(&dir);
    value
}

fn evidence<'a>(scan: &'a Value, caller: &str, callee: &str) -> Vec<&'a Value> {
    let units = scan["units"].as_array().expect("units array");
    let Some(caller_id) = units.iter().find(|u| u["name"].as_str() == Some(caller))
        .and_then(|u| u["id"].as_str()) else {
        return Vec::new();
    };
    scan["call_evidence"]
        .as_array()
        .expect("call_evidence array")
        .iter()
        .filter(|e| e["from"].as_str() == Some(caller_id) && e["callee"].as_str() == Some(callee))
        .collect()
}

#[test]
fn concrete_method_call_is_proven() {
    let scan = scan(
        "concrete_method_call_is_proven",
        &[(
            "src/main.go",
            r#"package p
type T struct{}
func (r T) M() {}
func f(t T) { t.M() }
"#,
        )],
    );
    let rows = evidence(&scan, "f", "M");
    assert!(
        rows.iter().any(|e| {
            e["edge_added"] == true
                && e["decision"] == "edge"
                && e["resolution"] == "inferred"
                && e["receiver_type"] == "T"
        }),
        "typed concrete method must resolve with a written basis: {rows:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
    assert_eq!(scan["provenance"]["heuristic_edges"], 0);
}

#[test]
fn written_var_binding_is_proven() {
    let scan = scan(
        "written_var_binding_is_proven",
        &[(
            "src/main.go",
            r#"package p
type T struct{}
func (r T) M() {}
func f() { var t T; t.M() }
"#,
        )],
    );
    let rows = evidence(&scan, "f", "M");
    assert!(
        rows.iter().any(|e| e["edge_added"] == true && e["receiver_type"] == "T"),
        "written var binding must carry its type: {rows:?}"
    );
}

#[test]
fn interface_dispatch_stays_silent() {
    let scan = scan(
        "interface_dispatch_stays_silent",
        &[(
            "src/main.go",
            r#"package p
type I interface { M() }
func f(i I) { i.M() }
"#,
        )],
    );
    let rows = evidence(&scan, "f", "M");
    assert!(
        rows.iter().all(|e| e["edge_added"] != true),
        "interface dispatch is not proven: {rows:?}"
    );
}

#[test]
fn package_alias_call_is_not_guessed() {
    let scan = scan(
        "package_alias_call_is_not_guessed",
        &[(
            "src/main.go",
            r#"package p
import "fmt"
func f() { fmt.Println("x") }
"#,
        )],
    );
    let rows = evidence(&scan, "f", "Println");
    assert!(
        rows.iter().all(|e| e["edge_added"] != true),
        "external package call must not invent an edge: {rows:?}"
    );
}

#[test]
fn go_and_defer_are_not_calls_edges() {
    let scan = scan(
        "go_and_defer_are_not_calls_edges",
        &[(
            "src/main.go",
            r#"package p
func work() {}
func f() { go work(); defer work() }
"#,
        )],
    );
    let rows: Vec<&Value> = scan["call_evidence"]
        .as_array()
        .expect("call_evidence array")
        .iter()
        .filter(|e| e["callee"].as_str() == Some("work"))
        .collect();
    assert!(
        rows.iter().all(|e| e["edge_added"] != true),
        "go/defer scheduling is not a proven Calls edge: {rows:?}"
    );
}

#[test]
fn recursive_method_is_classified_recursive() {
    let scan = scan(
        "recursive_method_is_classified_recursive",
        &[(
            "src/main.go",
            r#"package p
type T struct{}
func (r T) M() { r.M() }
"#,
        )],
    );
    let rows = evidence(&scan, "M", "M");
    assert!(
        rows.iter().any(|e| e["decision"] == "recursive" && e["edge_added"] != true),
        "self call must be recursive with no new edge: {rows:?}"
    );
}

#[test]
fn pointer_receiver_and_pointer_param_resolve() {
    let scan = scan(
        "pointer_receiver_and_pointer_param_resolve",
        &[(
            "src/main.go",
            r#"package p
type T struct{}
func (r *T) M() {}
func f(x *T) { x.M() }
"#,
        )],
    );
    let rows = evidence(&scan, "f", "M");
    assert!(
        rows.iter().any(|e| e["edge_added"] == true && e["receiver_type"] == "T"),
        "pointer receiver/param should normalize to written type T: {rows:?}"
    );
}

#[test]
fn composite_literal_short_decl_is_proven() {
    let scan = scan(
        "composite_literal_short_decl_is_proven",
        &[(
            "src/main.go",
            r#"package p
type T struct{}
func (r T) M() {}
func f() { x := T{}; x.M() }
"#,
        )],
    );
    let rows = evidence(&scan, "f", "M");
    assert!(
        rows.iter().any(|e| {
            e["edge_added"] == true
                && e["resolution"] == "inferred"
                && e["receiver_type"] == "T"
        }),
        "written composite literal must give a proven receiver type: {rows:?}"
    );
}

#[test]
fn composite_literal_var_and_address_are_proven() {
    let scan = scan(
        "composite_literal_var_and_address_are_proven",
        &[(
            "src/main.go",
            r#"package p
type T struct{}
func (r T) M() {}
func f() { var x = T{}; y := &T{}; x.M(); y.M() }
"#,
        )],
    );
    let rows = evidence(&scan, "f", "M");
    let typed = rows
        .iter()
        .filter(|e| e["edge_added"] == true && e["receiver_type"] == "T")
        .count();
    assert!(typed >= 2, "var=&T{{}} and &T{{}} must be proven: {rows:?}");
}

#[test]
fn local_package_qualified_call_is_proven_not_heuristic() {
    let scan = scan(
        "local_package_qualified_call_is_proven_not_heuristic",
        &[
            ("go.mod", "module example.com/m\n"),
            ("pkg2/lib.go", "package pkg2\nfunc Hello() {}\n"),
            (
                "main.go",
                "package main\nimport \"example.com/m/pkg2\"\nfunc main(){ pkg2.Hello() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    assert!(
        rows.iter().any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
        "local package-qualified call should be proven through import, not heuristic: {rows:?}"
    );
}

#[test]
fn aliased_local_package_call_resolves_to_correct_target() {
    let scan = scan(
        "aliased_local_package_call_resolves_to_correct_target",
        &[
            ("go.mod", "module example.com/m\n"),
            ("pkg2/lib.go", "package pkg2\nfunc Hello() {}\n"),
            ("pkg3/lib.go", "package pkg3\nfunc Hello() {}\n"),
            (
                "main.go",
                "package main\nimport p2 \"example.com/m/pkg2\"\nfunc main(){ p2.Hello() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    assert!(
        rows.iter().any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
        "aliased local package call should resolve through import, not heuristic: {rows:?}"
    );
    // Ensure it resolved to pkg2.Hello, not pkg3.Hello.
    let edge_rows: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(edge_rows.len(), 1, "exactly one proven edge expected: {rows:?}");
    let to = edge_rows[0]["to"].as_str().unwrap_or("");
    let units = scan["units"].as_array().unwrap();
    let target = units.iter().find(|u| u["id"].as_str() == Some(to)).unwrap();
    assert_eq!(target["file_path"].as_str(), Some("pkg2/lib.go"));
}

#[test]
fn local_package_default_alias_follows_import_path_not_package_name() {
    let scan = scan(
        "local_package_default_alias_follows_import_path_not_package_name",
        &[
            ("go.mod", "module example.com/m\n"),
            ("pkgdir/lib.go", "package actualname\nfunc Hello() {}\n"),
            (
                "main.go",
                "package main\nimport \"example.com/m/pkgdir\"\nfunc main(){ pkgdir.Hello() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    assert!(
        rows.iter().any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
        "default import alias is last path segment, not package declaration name: {rows:?}"
    );
}

#[test]
fn import_alias_shadowed_by_local_var_is_not_treated_as_package() {
    let scan = scan(
        "import_alias_shadowed_by_local_var_is_not_treated_as_package",
        &[
            ("go.mod", "module example.com/m\n"),
            ("pkg2/lib.go", "package pkg2\nfunc Hello() {}\n"),
            (
                "main.go",
                r#"package main
import "example.com/m/pkg2"
type T struct{}
func (t T) Hello() {}
func main(){ var pkg2 T; pkg2.Hello() }
"#,
            ),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(edges.len(), 1, "expected one resolved edge: {rows:?}");
    let to = edges[0]["to"].as_str().unwrap_or("");
    let units = scan["units"].as_array().unwrap();
    let target = units.iter().find(|u| u["id"].as_str() == Some(to)).unwrap();
    assert_eq!(
        target["file_path"].as_str(),
        Some("main.go"),
        "shadowed local var must win over import alias: {rows:?}"
    );
}

#[test]
fn unimported_local_package_call_is_not_heuristically_guessed() {
    let scan = scan(
        "unimported_local_package_call_is_not_heuristically_guessed",
        &[
            ("go.mod", "module example.com/m\n"),
            ("pkg2/lib.go", "package pkg2\nfunc Hello() {}\n"),
            ("main.go", "package main\nfunc main(){ pkg2.Hello() }\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    assert!(
        rows.iter().all(|e| e["resolution"] != "heuristic"),
        "missing import must not fall back to heuristic unique-name: {rows:?}"
    );
}

#[test]
fn nested_local_package_import_resolves() {
    let scan = scan(
        "nested_local_package_import_resolves",
        &[
            ("go.mod", "module example.com/m\n"),
            ("a/b/pkg/lib.go", "package pkg\nfunc Hello() {}\n"),
            (
                "main.go",
                "package main\nimport \"example.com/m/a/b/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    assert!(
        rows.iter().any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
        "nested local package import should resolve: {rows:?}"
    );
}

#[test]
fn same_package_name_in_different_dirs_resolves_to_imported_one() {
    let scan = scan(
        "same_package_name_in_different_dirs_resolves_to_imported_one",
        &[
            ("go.mod", "module example.com/m\n"),
            ("x/util/util.go", "package util\nfunc Help() {}\n"),
            ("y/util/util.go", "package util\nfunc Help() {}\n"),
            (
                "main.go",
                "package main\nimport \"example.com/m/x/util\"\nfunc main(){ util.Help() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "Help");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(edges.len(), 1, "exactly one edge expected: {rows:?}");
    assert_ne!(
        edges[0]["resolution"].as_str(),
        Some("heuristic"),
        "should resolve through import path: {rows:?}"
    );
    let to = edges[0]["to"].as_str().unwrap_or("");
    let units = scan["units"].as_array().unwrap();
    let target = units.iter().find(|u| u["id"].as_str() == Some(to)).unwrap();
    assert_eq!(target["file_path"].as_str(), Some("x/util/util.go"));
}

#[test]
fn same_package_across_files_resolves_bare_and_typed_calls() {
    let scan = scan(
        "same_package_across_files_resolves_bare_and_typed_calls",
        &[
            ("go.mod", "module example.com/m\n"),
            ("a.go", "package p\ntype T struct{}\nfunc (t T) M() {}\nfunc A() {}\n"),
            ("b.go", "package p\nfunc B(x T) { A(); x.M() }\n"),
        ],
    );
    let a_rows = evidence(&scan, "B", "A");
    assert!(
        a_rows.iter().any(|e| e["edge_added"] == true),
        "cross-file bare call in same package should resolve: {a_rows:?}"
    );
    let m_rows = evidence(&scan, "B", "M");
    assert!(
        m_rows.iter().any(|e| e["edge_added"] == true && e["receiver_type"] == "T"),
        "cross-file typed method call in same package should resolve: {m_rows:?}"
    );
}
