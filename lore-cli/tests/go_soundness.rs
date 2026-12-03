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
    scan_extra(label, files, &[])
}

fn scan_extra(label: &str, files: &[(&str, &str)], extra: &[&str]) -> Value {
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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lore"));
    cmd.arg("scan")
        .arg("--root")
        .arg(&dir)
        .arg(&dir)
        .arg("--all-rs")
        .arg("--max-hotspots")
        .arg("0");
    for a in extra {
        cmd.arg(a);
    }
    let status = cmd.arg("--out").arg(&out).status().expect("run lore scan");
    assert!(status.success(), "lore scan failed for {label}");
    let text = fs::read_to_string(&out).expect("read scan output");
    let value: Value = serde_json::from_str(&text).expect("parse scan output");
    let _ = fs::remove_dir_all(&dir);
    value
}

fn evidence<'a>(scan: &'a Value, caller: &str, callee: &str) -> Vec<&'a Value> {
    let units = scan["units"].as_array().expect("units array");
    let Some(caller_id) = units
        .iter()
        .find(|u| u["name"].as_str() == Some(caller))
        .and_then(|u| u["id"].as_str())
    else {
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
        rows.iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "T"),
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
        rows.iter()
            .any(|e| e["decision"] == "recursive" && e["edge_added"] != true),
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
        rows.iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "T"),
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
            e["edge_added"] == true && e["resolution"] == "inferred" && e["receiver_type"] == "T"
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
        rows.iter()
            .any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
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
        rows.iter()
            .any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
        "aliased local package call should resolve through import, not heuristic: {rows:?}"
    );
    // Ensure it resolved to pkg2.Hello, not pkg3.Hello.
    let edge_rows: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edge_rows.len(),
        1,
        "exactly one proven edge expected: {rows:?}"
    );
    let to = edge_rows[0]["to"].as_str().unwrap_or("");
    let units = scan["units"].as_array().unwrap();
    let target = units.iter().find(|u| u["id"].as_str() == Some(to)).unwrap();
    assert_eq!(target["file_path"].as_str(), Some("pkg2/lib.go"));
}

#[test]
fn local_package_default_alias_uses_package_declaration_name() {
    let result = scan(
        "local_package_default_alias_uses_package_declaration_name",
        &[
            ("go.mod", "module example.com/m\n"),
            ("pkgdir/lib.go", "package actualname\nfunc Hello() {}\n"),
            (
                "main.go",
                "package main\nimport \"example.com/m/pkgdir\"\nfunc main(){ actualname.Hello() }\n",
            ),
        ],
    );
    let rows = evidence(&result, "main", "Hello");
    assert!(
        rows.iter()
            .any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
        "default Go import alias must follow package declaration name: {rows:?}"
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
        rows.iter()
            .any(|e| e["edge_added"] == true && e["resolution"] != "heuristic"),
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
            (
                "a.go",
                "package p\ntype T struct{}\nfunc (t T) M() {}\nfunc A() {}\n",
            ),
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
        m_rows
            .iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "T"),
        "cross-file typed method call in same package should resolve: {m_rows:?}"
    );
}

#[test]
fn go_build_ignore_file_is_excluded_conservatively() {
    let scan = scan(
        "go_build_ignore_file_is_excluded_conservatively",
        &[
            ("go.mod", "module example.com/m\n"),
            (
                "ignored.go",
                "//go:build ignore\n\npackage p\nfunc Hidden() {}\n",
            ),
            ("main.go", "package p\nfunc Main() {}\n"),
        ],
    );
    let units = scan["units"].as_array().expect("units");
    assert!(
        !units.iter().any(|u| u["name"].as_str() == Some("Hidden")),
        "go:build ignore file must be excluded conservatively: {units:?}"
    );
    assert!(
        units.iter().any(|u| u["name"].as_str() == Some("Main")),
        "normal file must still be scanned: {units:?}"
    );
}

#[test]
fn vendor_directory_is_excluded_conservatively() {
    let scan = scan(
        "vendor_directory_is_excluded_conservatively",
        &[
            ("go.mod", "module example.com/m\n"),
            ("main.go", "package main\nfunc Main() {}\n"),
            (
                "vendor/example.com/dep/dep.go",
                "package dep\nfunc Vendored() {}\n",
            ),
        ],
    );
    let units = scan["units"].as_array().expect("units");
    assert!(
        !units.iter().any(|u| u["name"].as_str() == Some("Vendored")),
        "vendor directory must be excluded conservatively: {units:?}"
    );
    assert!(
        units.iter().any(|u| u["name"].as_str() == Some("Main")),
        "non-vendor file must still be scanned: {units:?}"
    );
}

#[test]
fn nested_go_mod_scopes_files_to_nearest_module() {
    let scan = scan(
        "nested_go_mod_scopes_files_to_nearest_module",
        &[
            ("go.mod", "module example.com/a\n"),
            (
                "main.go",
                "package main\nimport \"example.com/b/lib\"\nfunc main(){ lib.Hello() }\n",
            ),
            ("sub/go.mod", "module example.com/b\n"),
            ("sub/lib/lib.go", "package lib\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "nested module call should resolve exactly: {rows:?}"
    );
    let to = edges[0]["to"].as_str().unwrap_or("");
    let units = scan["units"].as_array().unwrap();
    let target = units.iter().find(|u| u["id"].as_str() == Some(to)).unwrap();
    assert_eq!(
        target["file_path"].as_str(),
        Some("sub/lib/lib.go"),
        "target should belong to nested module: {rows:?}"
    );
}

#[test]
fn nested_go_mod_file_segments_are_relative_to_module_root() {
    let scan = scan(
        "nested_go_mod_file_segments_are_relative_to_module_root",
        &[
            ("go.mod", "module example.com/a\n"),
            (
                "main.go",
                "package main\nimport \"example.com/b/sub/lib\"\nfunc main(){ lib.Hello() }\n",
            ),
            ("sub/go.mod", "module example.com/b\n"),
            ("sub/lib/lib.go", "package lib\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let added: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        added.is_empty(),
        "import path must be relative to nested module root, not parent scan root: {rows:?}"
    );
}

#[test]
fn nested_go_mod_cross_boundary_import_resolves_when_provable() {
    let scan = scan(
        "nested_go_mod_cross_boundary_import_resolves_when_provable",
        &[
            ("go.mod", "module example.com/a\n"),
            ("pkg/pkg.go", "package pkg\nfunc P() {}\n"),
            ("sub/go.mod", "module example.com/b\n"),
            (
                "sub/main.go",
                "package main\nimport \"example.com/a/pkg\"\nfunc main(){ pkg.P() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "P");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "cross-boundary import should resolve when provable: {rows:?}"
    );
    let to = edges[0]["to"].as_str().unwrap_or("");
    let units = scan["units"].as_array().unwrap();
    let target = units.iter().find(|u| u["id"].as_str() == Some(to)).unwrap();
    assert_eq!(target["file_path"].as_str(), Some("pkg/pkg.go"), "{rows:?}");
}

#[test]
fn nested_go_mod_cross_boundary_import_does_not_leak_parent_package_path() {
    let scan = scan(
        "nested_go_mod_cross_boundary_import_does_not_leak_parent_package_path",
        &[
            ("go.mod", "module example.com/a\n"),
            ("sub/lib/lib.go", "package lib\nfunc ParentLike() {}\n"),
            ("sub/go.mod", "module example.com/b\n"),
            (
                "main.go",
                "package main\nimport \"example.com/a/sub/lib\"\nfunc main(){ lib.ParentLike() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "ParentLike");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        edges.is_empty(),
        "file inside nested module must not be addressable through parent module path: {rows:?}"
    );
}

#[test]
fn nested_go_mod_sibling_modules_cross_boundary_resolves_by_import_path() {
    let scan = scan(
        "nested_go_mod_sibling_modules_cross_boundary_resolves_by_import_path",
        &[
            ("go.mod", "module example.com/root\n"),
            ("a/go.mod", "module example.com/a\n"),
            ("a/lib/lib.go", "package lib\nfunc A() {}\n"),
            ("b/go.mod", "module example.com/b\n"),
            (
                "b/main.go",
                "package main\nimport \"example.com/a/lib\"\nfunc main(){ lib.A() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "A");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "sibling nested module import should resolve: {rows:?}"
    );
    let to = edges[0]["to"].as_str().unwrap_or("");
    let units = scan["units"].as_array().unwrap();
    let target = units.iter().find(|u| u["id"].as_str() == Some(to)).unwrap();
    assert_eq!(
        target["file_path"].as_str(),
        Some("a/lib/lib.go"),
        "{rows:?}"
    );
}

#[test]
fn nested_go_mod_cross_boundary_missing_target_is_absent() {
    let scan = scan(
        "nested_go_mod_cross_boundary_missing_target_is_absent",
        &[
            ("go.mod", "module example.com/a\n"),
            ("sub/go.mod", "module example.com/b\n"),
            (
                "sub/main.go",
                "package main\nimport \"example.com/a/missing\"\nfunc main(){ missing.F() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "F");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        edges.is_empty(),
        "missing cross-boundary target must not produce heuristic edge: {rows:?}"
    );
}

#[test]
fn go_mod_replace_local_dir_resolves_import() {
    let scan = scan(
        "go_mod_replace_local_dir_resolves_import",
        &[
            (
                "go.mod",
                "module example.com/a\nrequire example.com/dep v0.0.0\nreplace example.com/dep => ./dep\n",
            ),
            (
                "main.go",
                "package main\nimport \"example.com/dep/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
            ("dep/go.mod", "module example.com/dep\n"),
            ("dep/pkg/pkg.go", "package pkg\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "replaced local module import should resolve: {rows:?}"
    );
}

#[test]
fn go_mod_replace_local_dir_with_replaced_module_path_resolves() {
    let scan = scan(
        "go_mod_replace_local_dir_with_replaced_module_path_resolves",
        &[
            (
                "go.mod",
                "module example.com/a\nrequire example.com/dep v0.0.0\nreplace example.com/dep => ./localdep\n",
            ),
            (
                "main.go",
                "package main\nimport \"example.com/dep/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
            ("localdep/go.mod", "module example.com/localdep\n"),
            ("localdep/pkg/pkg.go", "package pkg\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "replace should map imported module to local dir: {rows:?}"
    );
}

#[test]
fn go_mod_unregistered_domain_import_does_not_suffix_match() {
    let scan = scan(
        "go_mod_unregistered_domain_import_does_not_suffix_match",
        &[
            ("go.mod", "module example.com/a\n"),
            (
                "main.go",
                "package main\nimport \"example.com/dep/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
            ("localdep/go.mod", "module example.com/localdep\n"),
            ("localdep/pkg/pkg.go", "package pkg\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        edges.is_empty(),
        "domain-qualified import without registered module or replace must not suffix-match: {rows:?}"
    );
}

#[test]
fn go_mod_replace_block_local_dir_resolves_import() {
    let scan = scan(
        "go_mod_replace_block_local_dir_resolves_import",
        &[
            (
                "go.mod",
                "module example.com/a\nrequire example.com/dep v0.0.0\nreplace (\n\texample.com/dep => ./dep\n)\n",
            ),
            (
                "main.go",
                "package main\nimport \"example.com/dep/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
            ("dep/go.mod", "module example.com/dep\n"),
            ("dep/pkg/pkg.go", "package pkg\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "replace block local module import should resolve: {rows:?}"
    );
}

#[test]
fn go_mod_replace_module_path_to_local_module_resolves() {
    let scan = scan(
        "go_mod_replace_module_path_to_local_module_resolves",
        &[
            (
                "go.mod",
                "module example.com/a\nrequire example.com/old v0.0.0\nreplace example.com/old => example.com/new v1.0.0\n",
            ),
            (
                "main.go",
                "package main\nimport \"example.com/old/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
            ("new/go.mod", "module example.com/new\n"),
            ("new/pkg/pkg.go", "package pkg\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "module-path replace to known local module should resolve: {rows:?}"
    );
}

#[test]
fn go_mod_replace_module_path_to_unknown_module_is_absent() {
    let scan = scan(
        "go_mod_replace_module_path_to_unknown_module_is_absent",
        &[
            (
                "go.mod",
                "module example.com/a\nrequire example.com/old v0.0.0\nreplace example.com/old => example.com/new v1.0.0\n",
            ),
            (
                "main.go",
                "package main\nimport \"example.com/old/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        edges.is_empty(),
        "replace to unknown non-local module must not invent edge: {rows:?}"
    );
}

#[test]
fn nested_go_mod_does_not_inherit_root_dot_module_identity() {
    let scan = scan(
        "nested_go_mod_does_not_inherit_root_dot_module_identity",
        &[
            ("go.mod", "module example.com/root\n"),
            ("a/go.mod", "module example.com/a\n"),
            ("a/lib/lib.go", "package lib\nfunc B() {}\n"),
            (
                "main.go",
                "package main\nimport \"example.com/a/lib\"\nfunc main(){ lib.B() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "B");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "nested module call should resolve: {rows:?}"
    );
    assert_eq!(
        edges[0]["target_crate"].as_str(),
        Some("example.com::a"),
        "target must belong to nested module, not root dot module: {rows:?}"
    );
}

#[test]
fn go_and_defer_calls_are_recorded_as_scheduled_refusals() {
    let scan = scan(
        "go_and_defer_calls_are_recorded_as_scheduled_refusals",
        &[
            ("go.mod", "module example.com/m\n"),
            (
                "main.go",
                "package main\nfunc N() {}\nfunc main(){ go N(); defer N() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "main", "N");
    assert_eq!(
        rows.len(),
        2,
        "go and defer should be visible in evidence: {rows:?}"
    );
    for row in &rows {
        assert_eq!(row["edge_added"], false, "{rows:?}");
        assert_eq!(row["resolution"], "refused", "{rows:?}");
        assert_eq!(row["decision"], "no_candidates", "{rows:?}");
        let lookups = row["lookups"].as_array().unwrap();
        assert!(
            lookups.iter().any(|l| l["tier"] == "scheduled_refused"),
            "scheduled refusal tier missing: {rows:?}"
        );
    }
}

#[test]
fn go_work_replace_resolves_import() {
    let scan = scan(
        "go_work_replace_resolves_import",
        &[
            (
                "go.work",
                "go 1.21\nuse ./a\nuse ./new\nreplace example.com/old => example.com/new v1.0.0\n",
            ),
            (
                "a/go.mod",
                "module example.com/a\nrequire example.com/old v0.0.0\n",
            ),
            (
                "a/main.go",
                "package main\nimport \"example.com/old/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
            ("new/go.mod", "module example.com/new\n"),
            ("new/pkg/pkg.go", "package pkg\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(edges.len(), 1, "go.work replace should resolve: {rows:?}");
    let roots = scan["project_roots"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        roots.iter().any(|r| r["kind"] == "go_work"),
        "missing go_work root: {roots:?}"
    );
}

#[test]
fn go_work_replace_local_dir_resolves_import() {
    let scan = scan(
        "go_work_replace_local_dir_resolves_import",
        &[
            (
                "go.work",
                "go 1.21\nuse ./a\nreplace example.com/dep => ./dep\n",
            ),
            (
                "a/go.mod",
                "module example.com/a\nrequire example.com/dep v0.0.0\n",
            ),
            (
                "a/main.go",
                "package main\nimport \"example.com/dep/pkg\"\nfunc main(){ pkg.Hello() }\n",
            ),
            ("dep/go.mod", "module example.com/dep\n"),
            ("dep/pkg/pkg.go", "package pkg\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "go.work local replace should resolve: {rows:?}"
    );
}

#[test]
fn go_mod_replace_chain_resolves() {
    let scan = scan(
        "go_mod_replace_chain_resolves",
        &[
            ("go.mod", "module example.com/a\nrequire example.com/old v0.0.0\nreplace example.com/old => example.com/mid v1.0.0\nreplace example.com/mid => ./new v1.0.0\n"),
            ("a_main.go", "package main\nimport \"example.com/old/pkg\"\nfunc main(){ pkg.Hello() }\n"),
            ("new/go.mod", "module example.com/new\n"),
            ("new/pkg/pkg.go", "package pkg\nfunc Hello() {}\n"),
        ],
    );
    let rows = evidence(&scan, "main", "Hello");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(edges.len(), 1, "replace chain should resolve: {rows:?}");
}

#[test]
fn go_build_tag_without_context_is_excluded_conservatively() {
    let scan = scan(
        "go_build_tag_without_context_is_excluded_conservatively",
        &[
            ("go.mod", "module example.com/m\n"),
            ("a.go", "package p\nfunc A() { B() }\n"),
            ("b_linux.go", "//go:build linux\n\npackage p\nfunc B() {}\n"),
        ],
    );
    let rows = evidence(&scan, "A", "B");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        edges.is_empty(),
        "build-tagged file without context must be excluded: {rows:?}"
    );
    let skipped = scan["skipped_files"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        skipped
            .iter()
            .any(|s| s.as_str().unwrap_or("").contains("b_linux.go")),
        "tagged file should be skipped: {skipped:?}"
    );
}

#[test]
fn go_filename_implied_build_constraint_is_excluded_conservatively() {
    let scan = scan(
        "go_filename_implied_build_constraint_is_excluded_conservatively",
        &[
            ("go.mod", "module example.com/m\n"),
            ("a.go", "package p\nfunc A() { B() }\n"),
            ("b_linux.go", "package p\nfunc B() {}\n"),
            ("b_windows.go", "package p\nfunc B() {}\n"),
        ],
    );
    let rows = evidence(&scan, "A", "B");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        edges.is_empty(),
        "filename-implied build constraint without context must be excluded: {rows:?}"
    );
    let skipped = scan["skipped_files"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        skipped
            .iter()
            .any(|s| s.as_str().unwrap_or("").contains("b_linux.go")),
        "linux file should be skipped: {skipped:?}"
    );
    assert!(
        skipped
            .iter()
            .any(|s| s.as_str().unwrap_or("").contains("b_windows.go")),
        "windows file should be skipped: {skipped:?}"
    );
}

#[test]
fn go_filename_constraint_respects_explicit_goos_goarch() {
    let scan = scan_extra(
        "go_filename_constraint_respects_explicit_goos_goarch",
        &[
            ("go.mod", "module example.com/m\n"),
            ("a.go", "package p\nfunc A() { B() }\n"),
            ("b_linux.go", "package p\nfunc B() {}\n"),
            ("b_windows.go", "package p\nfunc B() {}\n"),
        ],
        &["--goos", "linux", "--goarch", "amd64"],
    );
    let rows = evidence(&scan, "A", "B");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "linux file should be included with explicit goos: {rows:?}"
    );
    let skipped = scan["skipped_files"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(
        skipped
            .iter()
            .any(|s| s.as_str().unwrap_or("").contains("b_windows.go")),
        "windows file should be skipped: {skipped:?}"
    );
    assert!(
        !skipped
            .iter()
            .any(|s| s.as_str().unwrap_or("").contains("b_linux.go")),
        "linux file should not be skipped: {skipped:?}"
    );
}

#[test]
fn go_build_tag_respects_explicit_context() {
    let scan = scan_extra(
        "go_build_tag_respects_explicit_context",
        &[
            ("go.mod", "module example.com/m\n"),
            ("a.go", "package p\nfunc A() { B(); C() }\n"),
            ("b.go", "//go:build linux\n\npackage p\nfunc B() {}\n"),
            ("c.go", "//go:build windows\n\npackage p\nfunc C() {}\n"),
        ],
        &["--goos", "linux", "--goarch", "amd64"],
    );
    let b = evidence(&scan, "A", "B");
    let c = evidence(&scan, "A", "C");
    assert!(
        b.iter().any(|e| e["edge_added"] == true),
        "linux build tag should be included: {b:?}"
    );
    assert!(
        !c.iter().any(|e| e["edge_added"] == true),
        "windows build tag should be excluded: {c:?}"
    );
}

#[test]
fn go_bare_call_does_not_cross_package_directory() {
    let scan = scan(
        "go_bare_call_does_not_cross_package_directory",
        &[
            ("go.mod", "module example.com/m\n"),
            (
                "v1/a_test.go",
                "package p_test\nfunc TestA() { helper() }\nfunc helper() {}\n",
            ),
            ("v2/a_test.go", "package p_test\nfunc helper() {}\n"),
        ],
    );
    let rows = evidence(&scan, "TestA", "helper");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "bare call should resolve only within same package dir: {rows:?}"
    );
}

#[test]
fn go_bare_call_respects_package_name_in_same_dir() {
    let scan = scan(
        "go_bare_call_respects_package_name_in_same_dir",
        &[
            ("go.mod", "module example.com/m\n"),
            ("p/a.go", "package p\nfunc helper() {}\n"),
            ("p/a_test.go", "package p_test\nfunc TestA() { helper() }\n"),
        ],
    );
    let rows = evidence(&scan, "TestA", "helper");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        edges.is_empty(),
        "bare call must not cross _test package boundary: {rows:?}"
    );
}

#[test]
fn go_qualified_call_does_not_match_method_with_same_key() {
    let scan = scan(
        "go_qualified_call_does_not_match_method_with_same_key",
        &[
            ("go.mod", "module example.com/m\n"),
            ("filter/f.go", "package filter\nfunc Filter() {}\n"),
            (
                "other/o.go",
                "package other\ntype Filter struct{}\nfunc (f Filter) Filter() {}\n",
            ),
            (
                "main.go",
                "package main\nimport \"example.com/m/filter\"\nfunc Run() { filter.Filter() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "Run", "Filter");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "qualified package call should resolve to function, not method: {rows:?}"
    );
}

#[test]
fn go_qualified_call_does_not_match_same_name_in_subpackage() {
    let scan = scan(
        "go_qualified_call_does_not_match_same_name_in_subpackage",
        &[
            ("go.mod", "module example.com/m\n"),
            ("root.go", "package m\nfunc Set() {}\n"),
            ("sub/sub.go", "package sub\nfunc Set() {}\n"),
            (
                "caller/c.go",
                "package caller\nimport \"example.com/m\"\nfunc Run() { m.Set() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "Run", "Set");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "qualified call to module root must not match subpackage function: {rows:?}"
    );
}

#[test]
fn go_nested_module_file_does_not_match_parent_module_qualified_call() {
    let scan = scan(
        "go_nested_module_file_does_not_match_parent_module_qualified_call",
        &[
            ("go.mod", "module example.com/otel\ngo 1.21\n"),
            ("sdk/metric/go.mod", "module example.com/otel/sdk/metric\ngo 1.21\n"),
            ("sdk/metric/x/go.mod", "module example.com/otel/sdk/metric/x\ngo 1.21\n"),
            ("sdk/log/go.mod", "module example.com/otel/sdk/log\ngo 1.21\n"),
            ("sdk/metric/view.go", "package metric\nfunc NewView() {}\n"),
            ("sdk/metric/x/view.go", "package x\nfunc NewView() {}\n"),
            ("sdk/log/use.go", "package log\nimport \"example.com/otel/sdk/metric\"\nfunc Run() { metric.NewView() }\n"),
        ],
    );
    let rows = evidence(&scan, "Run", "NewView");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "nested module function must not be indexed under parent module: {rows:?}"
    );
}

#[test]
fn go_old_build_tag_respects_explicit_context() {
    let scan = scan_extra(
        "go_old_build_tag_respects_explicit_context",
        &[
            ("go.mod", "module example.com/m\n"),
            ("a.go", "package p\nfunc A() { B(); C() }\n"),
            ("b.go", "// +build linux\n\npackage p\nfunc B() {}\n"),
            ("c.go", "// +build windows\n\npackage p\nfunc C() {}\n"),
        ],
        &["--goos", "linux", "--goarch", "amd64"],
    );
    let b = evidence(&scan, "A", "B");
    let c = evidence(&scan, "A", "C");
    assert!(
        b.iter().any(|e| e["edge_added"] == true),
        "linux +build should be included: {b:?}"
    );
    assert!(
        !c.iter().any(|e| e["edge_added"] == true),
        "windows +build should be excluded: {c:?}"
    );
}

#[test]
fn go_local_func_var_shadows_package_init() {
    let scan = scan(
        "go_local_func_var_shadows_package_init",
        &[
            ("go.mod", "module example.com/m\n"),
            (
                "a.go",
                "package p\nfunc init() {}\nfunc Test() { init := func() {}; init() }\n",
            ),
        ],
    );
    let rows = evidence(&scan, "Test", "init");
    let amb: Vec<_> = rows
        .iter()
        .filter(|e| e["decision"] == "ambiguous")
        .collect();
    assert!(
        amb.is_empty(),
        "local func var must not resolve as package init: {rows:?}"
    );
}

#[test]
fn go_qualified_call_does_not_match_same_suffix_in_other_package() {
    let scan = scan(
        "go_qualified_call_does_not_match_same_suffix_in_other_package",
        &[
            ("go.mod", "module example.com/m\n"),
            ("rangekey/r.go", "package rangekey\nfunc Decode() {}\n"),
            ("internal/rangekey/r.go", "package rangekey\nfunc Decode() {}\n"),
            ("main.go", "package main\nimport \"example.com/m/rangekey\"\nfunc Run() { rangekey.Decode() }\n"),
        ],
    );
    let rows = evidence(&scan, "Run", "Decode");
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        edges.len(),
        1,
        "qualified call should resolve to imported package only: {rows:?}"
    );
}

#[test]
fn go_local_func_var_in_closure_shadows_package_init() {
    let scan = scan(
        "go_local_func_var_in_closure_shadows_package_init",
        &[
            ("go.mod", "module example.com/m\n"),
            ("a.go", "package p\nfunc init() {}\nfunc Test() {\n  init := func(x int) {}\n  f := func() { init(1) }\n  f()\n}\n"),
        ],
    );
    let rows = evidence(&scan, "Test", "init");
    let amb: Vec<_> = rows
        .iter()
        .filter(|e| e["decision"] == "ambiguous")
        .collect();
    let edges: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert!(
        amb.is_empty() && edges.is_empty(),
        "closure call to local func var must not bind package init: {rows:?}"
    );
}

#[test]
fn same_file_same_name_methods_do_not_collide() {
    let scan = scan(
        "same_file_same_name_methods_do_not_collide",
        &[(
            "src/main.go",
            r#"package p
type A struct{}
type B struct{}
func (a *A) Run() {}
func (b *B) Run() {}
func CallA(a *A) { a.Run() }
func CallB(b *B) { b.Run() }
"#,
        )],
    );
    let units = scan["units"].as_array().expect("units array");
    let run_methods: Vec<_> = units
        .iter()
        .filter(|u| u["name"].as_str() == Some("Run") && u["kind"].as_str() == Some("method"))
        .collect();
    assert_eq!(
        run_methods.len(),
        2,
        "A.Run and B.Run in the same file must have distinct UnitIds: {run_methods:?}"
    );
    assert_ne!(run_methods[0]["id"], run_methods[1]["id"]);
    let a_rows = evidence(&scan, "CallA", "Run");
    let b_rows = evidence(&scan, "CallB", "Run");
    assert!(
        a_rows
            .iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "A"),
        "CallA must prove A.Run: {a_rows:?}"
    );
    assert!(
        b_rows
            .iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "B"),
        "CallB must prove B.Run: {b_rows:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
}

#[test]
fn qualified_pointer_param_type_is_proven() {
    let scan = scan(
        "qualified_pointer_param_type_is_proven",
        &[
            ("go.mod", "module example.com/m\n"),
            ("sub/server.go", "package sub\ntype Server struct{}\nfunc (s *Server) Start() {}\n"),
            ("main.go", "package main\nimport \"example.com/m/sub\"\nfunc Handle(s *sub.Server) { s.Start() }\n"),
        ],
    );
    let rows = evidence(&scan, "Handle", "Start");
    assert!(
        rows.iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "sub.Server"),
        "qualified *sub.Server must resolve via imported package sub: {rows:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
}

#[test]
fn interface_is_classified_as_trait_not_struct() {
    let scan = scan(
        "interface_is_classified_as_trait_not_struct",
        &[(
            "src/main.go",
            "package p\ntype Runner interface { Run() }\ntype Worker struct{}\n",
        )],
    );
    let units = scan["units"].as_array().expect("units array");
    let runner = units
        .iter()
        .find(|u| u["name"].as_str() == Some("Runner"))
        .expect("Runner unit present");
    assert_eq!(
        runner["kind"].as_str(),
        Some("trait"),
        "Go interface must be UnitKind::Trait, not Struct: {runner:?}"
    );
}

#[test]
fn go_tuple_error_return_binding_is_proven() {
    let scan = scan(
        "go_tuple_error_return_binding_is_proven",
        &[(
            "src/main.go",
            r#"package p
type Server struct{}
func (s *Server) Start() {}
func NewServer() (*Server, error) { return &Server{}, nil }
func Boot() {
    s, _ := NewServer()
    s.Start()
}
"#,
        )],
    );
    let rows = evidence(&scan, "Boot", "Start");
    assert!(
        rows.iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "Server"),
        "s, _ := NewServer() returning (*Server, error) must prove s.Start(): {rows:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
}

#[test]
fn go_compile_time_interface_assertion_emits_implements_edge() {
    let scan = scan(
        "go_compile_time_interface_assertion_emits_implements_edge",
        &[(
            "src/main.go",
            r#"package p
type Handler interface { Serve() }
type MyHandler struct{}
func (h *MyHandler) Serve() {}
var _ Handler = (*MyHandler)(nil)
"#,
        )],
    );
    assert_eq!(
        scan["implements_edges"].as_u64(),
        Some(1),
        "var _ Handler = (*MyHandler)(nil) must emit 1 proven Implements edge: {scan:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
}

#[test]
fn go_type_assertion_and_type_switch_are_proven_and_multi_case_stays_silent() {
    let scan = scan(
        "go_type_assertion_and_type_switch_are_proven_and_multi_case_stays_silent",
        &[(
            "src/main.go",
            r#"package p
type Alpha struct{}
func (a *Alpha) Ping() {}
type Beta struct{}
func (b *Beta) Pong() {}

func viaAssert(x any) {
    a, ok := x.(*Alpha)
    if ok {
        a.Ping()
    }
}

func viaSwitch(x any) {
    switch v := x.(type) {
    case *Alpha:
        v.Ping()
    case *Beta:
        v.Pong()
    }
}

func viaMultiCase(x any) {
    switch v := x.(type) {
    case *Alpha, *Beta:
        v.Ping()
    }
}
"#,
        )],
    );
    let assert_rows = evidence(&scan, "viaAssert", "Ping");
    assert!(
        assert_rows
            .iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "Alpha"),
        "a, ok := x.(*Alpha) must prove a.Ping(): {assert_rows:?}"
    );

    let sw_ping = evidence(&scan, "viaSwitch", "Ping");
    let sw_pong = evidence(&scan, "viaSwitch", "Pong");
    assert!(
        sw_ping
            .iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "Alpha"),
        "type switch case *Alpha must prove v.Ping(): {sw_ping:?}"
    );
    assert!(
        sw_pong
            .iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "Beta"),
        "type switch case *Beta must prove v.Pong(): {sw_pong:?}"
    );

    let multi = evidence(&scan, "viaMultiCase", "Ping");
    assert!(
        multi.iter().all(|e| e["edge_added"] != true),
        "multi-type case *Alpha, *Beta must stay silent (no invented edge): {multi:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
    assert_eq!(scan["provenance"]["heuristic_edges"], 0);
}

#[test]
fn go_cross_package_return_binding_is_proven_via_import() {
    let scan = scan(
        "go_cross_package_return_binding_is_proven_via_import",
        &[
            ("go.mod", "module example.com/app\n"),
            (
                "router/mux.go",
                r#"package router
type Mux struct{}
func (m *Mux) Get() {}
func NewRouter() *Mux { return &Mux{} }
"#,
            ),
            (
                "main.go",
                r#"package main
import "example.com/app/router"
func Boot() {
    r := router.NewRouter()
    r.Get()
}
"#,
            ),
        ],
    );
    let rows = evidence(&scan, "Boot", "Get");
    assert!(
        rows.iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "router.Mux"),
        "r := router.NewRouter() must prove r.Get() via verified import: {rows:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
    assert_eq!(scan["provenance"]["heuristic_edges"], 0);
}

#[test]
fn go_struct_embedding_promotes_unique_method_and_supports_field_chain() {
    let scan = scan(
        "go_struct_embedding_promotes_unique_method_and_supports_field_chain",
        &[(
            "src/main.go",
            r#"package p
type Logger struct{}
func (l *Logger) Log() {}

type Store struct{}
func (st *Store) Save() {}

type Server struct {
    *Logger
    store *Store
}

func Run(s *Server) {
    s.Log()
    s.Logger.Log()
    s.store.Save()
}
"#,
        )],
    );
    let log_rows = evidence(&scan, "Run", "Log");
    assert_eq!(
        log_rows.iter().filter(|e| e["edge_added"] == true).count(),
        2,
        "both promoted s.Log() and explicit s.Logger.Log() must resolve: {log_rows:?}"
    );
    let save_rows = evidence(&scan, "Run", "Save");
    assert!(
        save_rows
            .iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "Store"),
        "chained field call s.store.Save() must resolve to Store::Save: {save_rows:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
    assert_eq!(scan["provenance"]["heuristic_edges"], 0);
}

#[test]
fn go_struct_embedding_direct_method_shadows_and_diamond_is_ambiguous() {
    let scan = scan(
        "go_struct_embedding_direct_method_shadows_and_diamond_is_ambiguous",
        &[(
            "src/main.go",
            r#"package p
type A struct{}
func (a *A) Ping() {}
func (a *A) Shared() {}

type B struct{}
func (b *B) Shared() {}

type Child struct {
    *A
    *B
}
func (c *Child) Ping() {}

func Use(c *Child) {
    c.Ping()
    c.Shared()
}
"#,
        )],
    );
    let ping_rows = evidence(&scan, "Use", "Ping");
    assert!(
        ping_rows
            .iter()
            .any(|e| e["edge_added"] == true && e["receiver_type"] == "Child"),
        "direct Child.Ping() must shadow embedded A.Ping(): {ping_rows:?}"
    );
    let shared_rows = evidence(&scan, "Use", "Shared");
    assert!(
        shared_rows
            .iter()
            .all(|e| e["edge_added"] != true && e["decision"] == "ambiguous"),
        "diamond embedded A.Shared() vs B.Shared() must be ambiguous with no edge: {shared_rows:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
    assert_eq!(scan["provenance"]["heuristic_edges"], 0);
}

#[test]
fn go_typed_range_and_index_calls_are_proven_and_untyped_stay_silent() {
    let scan = scan(
        "go_typed_range_and_index_calls_are_proven_and_untyped_stay_silent",
        &[(
            "src/main.go",
            r#"package p
type Worker struct{}
func (w *Worker) Start() {}

func RunAll(workers []*Worker, byName map[string]*Worker, opaque []any) {
    for _, w := range workers {
        w.Start()
    }
    workers[0].Start()
    for _, m := range byName {
        m.Start()
    }
    byName["a"].Start()
    for _, x := range opaque {
        x.Start()
    }
    for i := range workers {
        i.Start()
    }
}
"#,
        )],
    );
    let rows = evidence(&scan, "RunAll", "Start");
    let proven: Vec<_> = rows.iter().filter(|e| e["edge_added"] == true).collect();
    assert_eq!(
        proven.len(),
        4,
        "slice range, slice index, map range, and map index must prove Start(), while []any and 1-var index range stay silent: {rows:?}"
    );
    assert_eq!(scan["provenance"]["edges_without_basis"], 0);
    assert_eq!(scan["provenance"]["heuristic_edges"], 0);
}
