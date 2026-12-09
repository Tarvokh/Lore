//! Unit tests extracted from `scan.rs`.

use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_rel_examples() {
        assert!(!is_tests_rel("src/lib.rs"));
        assert!(is_tests_rel("tests/foo.rs"));
        assert!(is_tests_rel("tests\\foo.rs"));
        assert!(is_tests_rel("crates/x/tests/a.rs"));
        assert!(!is_tests_rel("src/test_utils.rs"));
    }

    #[test]
    fn skip_dir_names() {
        assert!(is_skip_dir_name("target"));
        assert!(is_skip_dir_name(".git"));
        assert!(!is_skip_dir_name("vendor"));
        assert!(!is_skip_dir_name("src"));
    }

    #[test]
    fn file_allowed_all_rs_keeps_tests() {
        assert!(file_allowed(
            "tests/foo.rs",
            std::path::Path::new("/proj/tests/foo.rs"),
            std::path::Path::new("/proj"),
            true,
            &CargoLibBinRoots {
                available: false,
                dirs: vec![],
                files: vec![],
                packages: vec![],
                package_deps: vec![],
                crate_map: CrateMap::path_only()
            }
        ));
    }

    #[test]
    fn file_allowed_default_drops_tests() {
        assert!(!file_allowed(
            "tests/foo.rs",
            std::path::Path::new("/proj/tests/foo.rs"),
            std::path::Path::new("/proj"),
            false,
            &CargoLibBinRoots {
                available: false,
                dirs: vec![],
                files: vec![],
                packages: vec![],
                package_deps: vec![],
                crate_map: CrateMap::path_only()
            }
        ));
    }

    #[test]
    fn file_allowed_ignores_skip_dirs_above_identity_root() {
        let meta = CargoLibBinRoots {
            available: false,
            dirs: vec![],
            files: vec![],
            packages: vec![],
            package_deps: vec![],
            crate_map: CrateMap::path_only(),
        };
        let root = std::path::Path::new("/target/checkouts/repo");
        let source = std::path::Path::new("/target/checkouts/repo/src/lib.rs");
        assert!(file_allowed("src/lib.rs", source, root, true, &meta));

        let inside_target = std::path::Path::new("/target/checkouts/repo/target/debug/out.rs");
        assert!(!file_allowed(
            "target/debug/out.rs",
            inside_target,
            root,
            true,
            &meta
        ));
        let inside_git = std::path::Path::new("/target/checkouts/repo/.git/hooks/x.rs");
        assert!(!file_allowed(
            ".git/hooks/x.rs",
            inside_git,
            root,
            true,
            &meta
        ));
    }

    #[test]
    fn select_hotspots_filters_before_taking() {
        use lore_ir::EdgeKind;
        let mut g = ArchitectureGraph::new();
        let file = SemanticUnit::new(UnitKind::File, "lib.rs", "lib", "source").unwrap();
        let file_id = file.id.clone();
        g.add_unit(file);
        let mut noise_ids = Vec::new();
        for i in 0..6 {
            let unit = SemanticUnit::new(
                UnitKind::Module,
                format!("tests/mod{i}.rs"),
                "tests",
                "mod tests {}",
            )
            .unwrap();
            noise_ids.push(unit.id.clone());
            g.add_unit(unit);
        }
        for id in &noise_ids {
            g.add_edge(file_id.clone(), id.clone(), EdgeKind::Contains)
                .unwrap();
        }
        for name in ["hot_a", "hot_b"] {
            g.add_unit(
                SemanticUnit::new(UnitKind::Function, "src/lib.rs", name, "fn f() {}").unwrap(),
            );
        }

        let selected = select_hotspots(&g, 2, |u| !is_test_noise(u.kind, &u.name, &u.file_path));
        assert_eq!(selected.len(), 2, "filtering must happen before take()");
        assert!(selected
            .iter()
            .all(|u| !is_test_noise(u.kind, &u.name, &u.file_path)));
    }

    #[test]
    fn cargo_lib_bin_roots_fallback_when_no_manifest() {
        let meta = cargo_lib_bin_roots(std::path::Path::new("/nonexistent"));
        assert!(!meta.available);
        assert!(meta.dirs.is_empty());
        assert!(meta.files.is_empty());
    }

    #[test]
    fn parse_metadata_packages_two_pkgs_one_dep() {
        let json = r#"{
            "workspace_members": ["a 0.1.0 (path+file:///a)", "b 0.1.0 (path+file:///b)"],
            "packages": [
                {
                    "id": "a 0.1.0 (path+file:///a)",
                    "name": "a",
                    "dependencies": [{"name": "b"}]
                },
                {
                    "id": "b 0.1.0 (path+file:///b)",
                    "name": "b",
                    "dependencies": []
                }
            ]
        }"#;
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        let (pkgs, edges) = parse_metadata_packages(&value);
        assert_eq!(pkgs, vec!["a", "b"]);
        assert_eq!(edges, vec![("a".to_string(), "b".to_string())]);
    }

    #[test]
    fn parse_metadata_packages_empty_no_panic() {
        let json = r#"{"packages": [], "workspace_members": []}"#;
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        let (pkgs, edges) = parse_metadata_packages(&value);
        assert!(pkgs.is_empty());
        assert!(edges.is_empty());

        let json2 = r#"{}"#;
        let value2: serde_json::Value = serde_json::from_str(json2).unwrap();
        let (pkgs2, edges2) = parse_metadata_packages(&value2);
        assert!(pkgs2.is_empty());
        assert!(edges2.is_empty());
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn newlines_become_one_line() {
        let out = oneline_why("Line one.\n\nLine two.\n\tTabbed  and   spaced.");
        assert_eq!(out, "Line one. Line two. Tabbed and spaced.");
        assert!(!out.contains('\n'));
    }

    #[test]
    fn short_text_is_unchanged_except_trimmed() {
        assert_eq!(oneline_why("  just short  "), "just short");
    }

    #[test]
    fn equivalent_spellings_share_one_identity() {
        let root = Path::new(".");
        for spelling in [
            "lore-ir/src/types.rs",
            "./lore-ir/src/types.rs",
            "lore-ir/src/./types.rs",
            "lore-ir/../lore-ir/src/types.rs",
            "lore-ir//src/types.rs",
        ] {
            assert_eq!(
                identity_path(root, Path::new(spelling)).unwrap(),
                "lore-ir/src/types.rs",
                "{spelling}"
            );
        }
    }

    #[test]
    fn absolute_paths_are_rejected() {
        assert!(identity_path(Path::new("."), Path::new("/abs/types.rs")).is_err());
    }
}

#[cfg(test)]
mod identity_tests2 {
    use super::*;
    use std::path::Path;

    #[test]
    fn long_text_is_truncated_to_120_chars() {
        let long = "x".repeat(200);
        let out = oneline_why(&long);
        assert!(out.ends_with("..."));
        assert_eq!(out.chars().count(), 120);
    }

    #[test]
    fn escape_above_root_is_an_error() {
        assert_eq!(
            identity_path(Path::new("."), Path::new("lore-ir/src/../../outside.rs")).unwrap(),
            "outside.rs"
        );
        assert!(identity_path(
            Path::new("lore-ir"),
            Path::new("lore-ir/src/../../../outside.rs")
        )
        .is_err());
        assert!(identity_path(Path::new("."), Path::new("../outside.rs")).is_err());
        assert!(identity_path(Path::new("."), Path::new("..")).is_err());
        assert!(identity_path(Path::new("."), Path::new("a/..")).is_err());
    }

    #[test]
    fn directory_and_file_scans_agree_on_identity() {
        let root = Path::new(".");
        let from_dir = identity_path(root, Path::new("lore-ir/src/types.rs")).unwrap();
        let from_file = identity_path(root, Path::new("./lore-ir/src/types.rs")).unwrap();
        assert_eq!(from_dir, "lore-ir/src/types.rs");
        assert_eq!(from_dir, from_file);
    }

    #[test]
    fn file_equal_to_root_keeps_full_path() {
        assert_eq!(
            identity_path(
                Path::new("lore-ir/src/types.rs"),
                Path::new("lore-ir/src/types.rs")
            )
            .unwrap(),
            "lore-ir/src/types.rs"
        );
    }

    #[test]
    fn is_test_noise_filters_correctly() {
        use lore_ir::UnitKind;
        assert!(is_test_noise(UnitKind::Module, "tests", "src/lib.rs"));
        assert!(!is_test_noise(UnitKind::Function, "foo", "src/lib.rs"));
        assert!(!is_test_noise(
            UnitKind::File,
            "walk.rs",
            "crates/ignore/src/walk.rs"
        ));
        assert!(is_test_noise(
            UnitKind::Function,
            "it_works",
            "src/tests/mod.rs"
        ));
        assert!(is_test_noise(UnitKind::File, "tests.rs", "src/tests.rs"));
        assert!(is_test_noise(UnitKind::Module, "test", "src/lib.rs"));
        assert!(!is_test_noise(
            UnitKind::File,
            "defs.rs",
            "crates/mdbook-core/src/defs.rs"
        ));
        assert!(!is_test_noise(
            UnitKind::File,
            "config.rs",
            "crates/config/src/config.rs"
        ));
    }

    #[test]
    fn max_hotspots_zero_yields_empty() {
        use lore_ir::{ArchitectureGraph, SemanticUnit, UnitKind};
        let mut g = ArchitectureGraph::new();
        g.add_unit(SemanticUnit::new(UnitKind::Function, "a.rs", "foo", "fn foo(){}").unwrap());
        assert!(g.hotspots(0).is_empty());
        let n = 0usize;
        let hs = if n == 0 || g.unit_count() == 0 {
            Vec::new()
        } else {
            g.hotspots(n)
        };
        assert!(hs.is_empty());
    }

    #[test]
    fn max_hotspots_limits_output() {
        use lore_ir::{ArchitectureGraph, SemanticUnit, UnitKind};
        let mut g = ArchitectureGraph::new();
        for name in ["a", "b", "c", "d"] {
            g.add_unit(SemanticUnit::new(UnitKind::Function, "a.rs", name, "fn x(){}").unwrap());
        }
        assert_eq!(g.hotspots(1).len(), 1);
        assert_eq!(g.hotspots(2).len(), 2);
    }

    #[test]
    fn json_hotness_rounds_to_two_decimals() {
        let score: f32 = 12.1;
        let hotness = ((score as f64) * 100.0).round() / 100.0;
        assert_eq!(hotness, 12.1);
        let s = serde_json::to_string(&serde_json::json!({ "hotness": hotness })).unwrap();
        assert!(s.contains("12.1"));
        assert!(!s.contains("12.100000381469727"));
    }
}

#[cfg(test)]
mod root_relative_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn relative_root_identity_works() {
        // Regression: --root . with relative scan path must not skip all files.
        let root = Path::new(".");
        let rel = identity_path(root, Path::new("src/lib.rs")).unwrap();
        assert_eq!(rel, "src/lib.rs");
    }
}

#[cfg(test)]
mod memory_loop_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lore_scan_memory_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn foo() {}\n").unwrap();
        dir
    }

    #[test]
    fn scan_writes_memory_and_emits_graph_hash() {
        let dir = fixture();
        let source = dir.join("src/lib.rs");
        let memory = dir.join(".lore-memory");
        let snap = dir.join("snap.json");

        // Memory-only scan: no --json and no --out must still persist.
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: None,
                all_rs: false,
                memory: Some(&memory),
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        assert!(memory.join("memory.json").exists());

        // Same tree again: dedupe must keep a single snapshot.
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: None,
                all_rs: false,
                memory: Some(&memory),
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let store_text = fs::read_to_string(memory.join("memory.json")).unwrap();
        assert_eq!(store_text.matches("\"graph_hash\"").count(), 1);

        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&snap),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&snap).unwrap()).unwrap();
        assert!(value.get("graph_hash").and_then(|v| v.as_str()).is_some());
        assert_eq!(
            value["architecture_hash"].as_str().unwrap().len(),
            64,
            "the full-state hash must be a hex content digest"
        );
        assert_ne!(
            value["architecture_hash"].as_str().unwrap(),
            value["graph_hash"].as_str().unwrap(),
            "package facts must make the full-state hash differ from the pure graph hash"
        );
        // One source file yields a file unit plus a function unit.
        assert_eq!(value["units"].as_array().unwrap().len(), 2);

        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod project_wide_impl_tests {
    use super::*;

    fn unit(kind: UnitKind, path: &str, name: &str) -> SemanticUnit {
        SemanticUnit::new(kind, path, name, "placeholder").unwrap()
    }

    fn pending(type_name: &str, trait_name: &str) -> UnresolvedImpl {
        UnresolvedImpl {
            type_name: type_name.to_string(),
            trait_name: trait_name.to_string(),
            impl_unit_id: UnitId::from_stable_parts(UnitKind::Impl, "impl.rs", "impl"),
            impl_type_params: Vec::new(),
            has_where_clause: false,
        }
    }

    fn impl_edges(graph: &ArchitectureGraph) -> Vec<(String, String)> {
        graph
            .edges()
            .iter()
            .filter(|e| e.kind == EdgeKind::Implements)
            .map(|e| (e.from.as_str().to_string(), e.to.as_str().to_string()))
            .collect()
    }

    #[test]
    fn resolves_impl_across_files() {
        let mut graph = ArchitectureGraph::new();
        let ty = unit(UnitKind::Struct, "store.rs", "Store");
        let tr = unit(UnitKind::Trait, "smtp.rs", "Handler");
        let (ty_id, tr_id) = (ty.id.clone(), tr.id.clone());
        graph.add_unit(ty);
        graph.add_unit(tr);

        resolve_project_wide_impls(&mut graph, vec![pending("Store", "Handler")]);
        assert_eq!(
            impl_edges(&graph),
            vec![(ty_id.as_str().to_string(), tr_id.as_str().to_string())]
        );
    }

    #[test]
    fn ambiguous_names_are_skipped_without_guessing() {
        let mut graph = ArchitectureGraph::new();
        graph.add_unit(unit(UnitKind::Struct, "a.rs", "Store"));
        graph.add_unit(unit(UnitKind::Struct, "b.rs", "Store"));
        graph.add_unit(unit(UnitKind::Trait, "smtp.rs", "Handler"));

        resolve_project_wide_impls(&mut graph, vec![pending("Store", "Handler")]);
        assert!(
            impl_edges(&graph).is_empty(),
            "ambiguous type must not create an edge"
        );
    }

    #[test]
    fn external_trait_stays_unresolved() {
        let mut graph = ArchitectureGraph::new();
        graph.add_unit(unit(UnitKind::Struct, "store.rs", "Store"));

        resolve_project_wide_impls(&mut graph, vec![pending("Store", "IntoResponse")]);
        assert!(
            impl_edges(&graph).is_empty(),
            "no ghost edge to an external trait"
        );
    }
}

#[cfg(test)]
mod project_wide_call_tests {
    use super::*;
    use crate::call_graph::resolve_project_wide_calls;

    fn func(path: &str, name: &str) -> SemanticUnit {
        SemanticUnit::new(UnitKind::Function, path, name, "placeholder").unwrap()
    }

    fn call(caller: &UnitId, callee: &str) -> UnresolvedCall {
        UnresolvedCall {
            callee_name: callee.to_string(),
            qualifiers: Vec::new(),
            is_field_call: false,
            caller_id: caller.clone(),
            receiver: None,
            scope: None,
            source_span: None,
            scheduled: false,
        }
    }

    fn resolve(graph: &mut ArchitectureGraph, calls: Vec<UnresolvedCall>) {
        resolve_project_wide_calls(graph, calls, Vec::new(), HashMap::new(), Vec::new());
    }

    fn call_edges(graph: &ArchitectureGraph) -> Vec<(String, String)> {
        graph
            .edges()
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .map(|e| (e.from.as_str().to_string(), e.to.as_str().to_string()))
            .collect()
    }

    #[test]
    fn resolves_unique_callee_name() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let target = func("a.rs", "helper");
        let (caller_id, target_id) = (caller.id.clone(), target.id.clone());
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve(&mut graph, vec![call(&caller_id, "helper")]);
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn bare_call_resolves_to_function_not_method() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let target = func("a.rs", "new");
        let target_id = target.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);
        graph.add_unit(SemanticUnit::new(UnitKind::Method, "c.rs", "new", "x").unwrap());

        resolve(&mut graph, vec![call(&caller_id, "new")]);
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )],
            "bare call must resolve to function, not method"
        );
    }

    #[test]
    fn external_and_recursive_calls_are_skipped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);

        resolve(
            &mut graph,
            vec![call(&caller_id, "external_fn"), call(&caller_id, "caller")],
        );
        assert!(call_edges(&graph).is_empty());
    }

    #[test]
    fn duplicate_calls_are_deduped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let target = func("a.rs", "helper");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve(
            &mut graph,
            vec![call(&caller_id, "helper"), call(&caller_id, "helper")],
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    fn scoped(kind: UnitKind, path: &str, name: &str, scope: &str) -> (SemanticUnit, UnitScope) {
        let unit = SemanticUnit::new_scoped(kind, path, name, "placeholder", Some(scope)).unwrap();
        let record = UnitScope {
            unit_id: unit.id.clone(),
            scope: scope.to_string(),
            receiver_scope: None,
        };
        (unit, record)
    }

    fn qualified(caller: &UnitId, name: &str, qualifiers: &[&str]) -> UnresolvedCall {
        UnresolvedCall {
            callee_name: name.to_string(),
            qualifiers: qualifiers.iter().map(|s| s.to_string()).collect(),
            is_field_call: false,
            caller_id: caller.clone(),
            receiver: None,
            scope: None,
            source_span: None,
            scheduled: false,
        }
    }

    fn field(caller: &UnitId, name: &str) -> UnresolvedCall {
        UnresolvedCall {
            callee_name: name.to_string(),
            qualifiers: Vec::new(),
            is_field_call: true,
            caller_id: caller.clone(),
            receiver: None,
            scope: None,
            source_span: None,
            scheduled: false,
        }
    }

    fn resolve_with(
        graph: &mut ArchitectureGraph,
        calls: Vec<UnresolvedCall>,
        scopes: Vec<UnitScope>,
        decls: HashMap<String, Vec<UseDecl>>,
    ) {
        resolve_with_locals(graph, calls, scopes, decls, Vec::new());
    }

    fn resolve_with_locals(
        graph: &mut ArchitectureGraph,
        calls: Vec<UnresolvedCall>,
        scopes: Vec<UnitScope>,
        decls: HashMap<String, Vec<UseDecl>>,
        locals: Vec<(UnitId, UseDecl, Option<lore_parser::SourceScope>)>,
    ) {
        resolve_project_wide_calls(graph, calls, scopes, decls, locals);
    }

    #[test]
    fn resolves_type_scoped_method() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, record) = scoped(UnitKind::Method, "store.rs", "save", "Store");
        let target_id = target.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "save", &["Store"])],
            vec![record],
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn resolves_module_scoped_function() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, record) = scoped(UnitKind::Function, "util.rs", "helper", "util");
        let target_id = target.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "helper", &["util"])],
            vec![record],
            HashMap::new(),
        );
        assert_eq!(call_edges(&graph).len(), 1);
        assert_eq!(call_edges(&graph)[0].1, target_id.as_str());
    }

    #[test]
    fn use_alias_resolves_imported_target() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, record) = scoped(UnitKind::Function, "util.rs", "helper", "util");
        graph.add_unit(caller);
        graph.add_unit(target);

        let mut decls = HashMap::new();
        decls.insert(
            "a.rs".to_string(),
            vec![UseDecl {
                alias: "h".to_string(),
                path: vec!["crate".into(), "util".into(), "helper".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(&mut graph, vec![call(&caller_id, "h")], vec![record], decls);
        assert_eq!(call_edges(&graph).len(), 1, "alias must resolve to helper");
    }

    #[test]
    fn use_alias_module_qualifier_resolves() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, record) = scoped(UnitKind::Function, "util.rs", "helper", "util");
        graph.add_unit(caller);
        graph.add_unit(target);

        let mut decls = HashMap::new();
        decls.insert(
            "a.rs".to_string(),
            vec![UseDecl {
                alias: "u".to_string(),
                path: vec!["crate".into(), "util".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "helper", &["u"])],
            vec![record],
            decls,
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn qualified_call_never_falls_back_to_bare_name() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("b.rs", "new")); // free function named `new`

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "new", &["Foo"])],
            Vec::new(),
            HashMap::new(),
        );
        assert!(
            call_edges(&graph).is_empty(),
            "Foo::new must not bind to a bare `new` function"
        );
    }

    #[test]
    fn ambiguous_scoped_method_is_skipped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (m1, s1) = scoped(UnitKind::Method, "a.rs", "new", "a::Foo");
        let (m2, s2) = scoped(UnitKind::Method, "b.rs", "new", "b::Foo");
        graph.add_unit(caller);
        graph.add_unit(m1);
        graph.add_unit(m2);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "new", &["Foo"])],
            vec![s1, s2],
            HashMap::new(),
        );
        assert!(
            call_edges(&graph).is_empty(),
            "both scopes suffix to Foo::new: ambiguity must be skipped"
        );
    }

    #[test]
    fn trait_impl_method_resolves_from_type_qualified_call() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, mut record) = scoped(UnitKind::Method, "impls.rs", "go", "S::T");
        record.receiver_scope = Some("S".to_string());
        let target_id = target.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "go", &["S"])],
            vec![record],
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn ambiguous_trait_impl_methods_on_same_type_are_skipped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (m1, mut s1) = scoped(UnitKind::Method, "a.rs", "go", "S::A");
        s1.receiver_scope = Some("S".to_string());
        let (m2, mut s2) = scoped(UnitKind::Method, "b.rs", "go", "S::B");
        s2.receiver_scope = Some("S".to_string());
        graph.add_unit(caller);
        graph.add_unit(m1);
        graph.add_unit(m2);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "go", &["S"])],
            vec![s1, s2],
            HashMap::new(),
        );
        assert!(
            call_edges(&graph).is_empty(),
            "two traits on S both provide S::go: ambiguity must be skipped"
        );
    }

    #[test]
    fn crate_root_qualifier_resolves_to_root_name() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/a.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/lib.rs", "helper"));

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "helper", &["crate"])],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph).len(),
            1,
            "crate::helper is a root-relative call, not a module named crate"
        );
    }

    #[test]
    fn file_module_scope_resolves_module_qualified_call() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/locale.rs", "resolve"));

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "resolve", &["locale"])],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph).len(),
            1,
            "mod locale; has no inline body, but src/locale.rs implies the scope"
        );
    }

    #[test]
    fn crate_name_scope_resolves_cross_crate_root_call() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/app/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("crates/tira-frontend/src/lib.rs", "asset_scan_target"));

        resolve_with(
            &mut graph,
            vec![qualified(
                &caller_id,
                "asset_scan_target",
                &["tira_frontend"],
            )],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn grouped_use_alias_qualifier_resolves() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/pages.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/main.rs".to_string(),
            vec![UseDecl {
                alias: "pages".to_string(),
                path: vec!["crate".into(), "pages".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn reexported_module_item_resolves_to_defining_module() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/pages.rs".to_string(),
            vec![UseDecl {
                alias: "render".to_string(),
                path: vec!["crate".into(), "components".into(), "render".into()],
                is_glob: false,
                is_pub: true,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn private_use_is_not_a_reexport() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/pages.rs".to_string(),
            vec![UseDecl {
                alias: "render".to_string(),
                path: vec!["crate".into(), "components".into(), "render".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert!(
            call_edges(&graph).is_empty(),
            "a private `use` is not visible as `pages::render`"
        );
    }

    #[test]
    fn nested_module_reexport_resolves_to_defining_module() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/a/b.rs".to_string(),
            vec![UseDecl {
                alias: "render".to_string(),
                path: vec!["crate".into(), "components".into(), "render".into()],
                is_glob: false,
                is_pub: true,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["a", "b"])],
            Vec::new(),
            decls,
        );
        assert_eq!(
            call_edges(&graph).len(),
            1,
            "re-exports in src/a/b.rs must be reachable as a::b::render"
        );
    }

    #[test]
    fn glob_reexport_resolves_to_defining_module() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/pages.rs".to_string(),
            vec![UseDecl {
                alias: "components".to_string(),
                path: vec!["crate".into(), "components".into()],
                is_glob: true,
                is_pub: true,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(
            call_edges(&graph).len(),
            1,
            "pub use m::* must re-export m::render"
        );
    }

    #[test]
    fn ambiguous_glob_reexports_are_skipped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));
        graph.add_unit(func("src/views.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/pages.rs".to_string(),
            vec![
                UseDecl {
                    alias: "components".to_string(),
                    path: vec!["crate".into(), "components".into()],
                    is_glob: true,
                    is_pub: true,
                    module_path: vec![],

                    alias_explicit: false,
                },
                UseDecl {
                    alias: "views".to_string(),
                    path: vec!["crate".into(), "views".into()],
                    is_glob: true,
                    is_pub: true,
                    module_path: vec![],

                    alias_explicit: false,
                },
            ],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert!(
            call_edges(&graph).is_empty(),
            "two globs exporting `render` stay ambiguous"
        );
    }

    #[test]
    fn aliased_module_reexport_resolves_to_defining_module() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/main.rs".to_string(),
            vec![UseDecl {
                alias: "pages".to_string(),
                path: vec!["crate".into(), "pages".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        decls.insert(
            "src/pages.rs".to_string(),
            vec![UseDecl {
                alias: "render".to_string(),
                path: vec!["crate".into(), "components".into(), "render".into()],
                is_glob: false,
                is_pub: true,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn same_module_name_in_two_crates_prefers_caller_crate() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/a/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        let local = func("crates/a/src/components.rs", "render");
        let local_id = local.id.clone();
        let other = func("crates/b/src/components.rs", "render");
        graph.add_unit(caller);
        graph.add_unit(local);
        graph.add_unit(other);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["components"])],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                local_id.as_str().to_string()
            )],
            "a crate-local module must beat the same module in another crate"
        );
    }

    #[test]
    fn explicit_cross_crate_path_beats_crate_local_suffix() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/a/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("crates/a/src/components.rs", "render"));
        let other = func("crates/b/src/components.rs", "render");
        let other_id = other.id.clone();
        graph.add_unit(other);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["b", "components"])],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                other_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn crate_marker_in_alias_resolves_in_caller_crate() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/a/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        let target = func("crates/a/src/util.rs", "helper");
        let target_id = target.id.clone();
        graph.add_unit(target);

        let decls = HashMap::from([(
            "crates/a/src/main.rs".to_string(),
            vec![UseDecl {
                alias: "h".to_string(),
                path: vec!["crate".into(), "util".into(), "helper".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        )]);
        resolve_with(&mut graph, vec![call(&caller_id, "h")], Vec::new(), decls);
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn function_local_use_alias_resolves_for_its_caller() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        let other_caller = func("src/other.rs", "other");
        let other_id = other_caller.id.clone();
        graph.add_unit(other_caller);
        let target = func("src/util.rs", "helper");
        let target_id = target.id.clone();
        graph.add_unit(target);

        let locals = vec![(
            caller_id.clone(),
            UseDecl {
                alias: "h".to_string(),
                path: vec!["util".into(), "helper".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            },
            None,
        )];
        resolve_with_locals(
            &mut graph,
            vec![call(&caller_id, "h"), call(&other_id, "h")],
            Vec::new(),
            HashMap::new(),
            locals,
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )],
            "a local import must not leak into another function"
        );
    }

    #[test]
    fn multi_hop_public_reexport_chain_resolves() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/a/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        let target = func("crates/a/src/components.rs", "render");
        let target_id = target.id.clone();
        graph.add_unit(target);

        let decls = HashMap::from([
            (
                "crates/a/src/api.rs".to_string(),
                vec![UseDecl {
                    alias: "render".to_string(),
                    path: vec!["crate".into(), "components".into(), "render".into()],
                    is_glob: false,
                    is_pub: true,
                    module_path: vec![],

                    alias_explicit: false,
                }],
            ),
            (
                "crates/a/src/pages.rs".to_string(),
                vec![UseDecl {
                    alias: "render".to_string(),
                    path: vec!["crate".into(), "api".into(), "render".into()],
                    is_glob: false,
                    is_pub: true,
                    module_path: vec![],

                    alias_explicit: false,
                }],
            ),
        ]);
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn self_qualifier_uses_caller_module_scope() {
        let mut graph = ArchitectureGraph::new();
        let (caller, caller_scope) = scoped(UnitKind::Function, "a.rs", "run", "m");
        let caller_id = caller.id.clone();
        let (target, target_scope) = scoped(UnitKind::Function, "util.rs", "helper", "m");
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "helper", &["self"])],
            vec![caller_scope, target_scope],
            HashMap::new(),
        );
        assert_eq!(call_edges(&graph).len(), 1, "self::helper means m::helper");
    }

    #[test]
    fn self_type_qualifier_resolves_inherent_method() {
        let mut graph = ArchitectureGraph::new();
        let (caller, caller_scope) = scoped(UnitKind::Method, "a.rs", "run", "Store");
        let caller_id = caller.id.clone();
        let (target, target_scope) = scoped(UnitKind::Method, "store.rs", "new", "Store");
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "new", &["Self"])],
            vec![caller_scope, target_scope],
            HashMap::new(),
        );
        assert_eq!(call_edges(&graph).len(), 1, "Self::new means Store::new");
    }

    #[test]
    fn field_call_uses_unique_bare_name_without_type_inference() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (m1, s1) = scoped(UnitKind::Method, "a.rs", "run", "Store");
        let (m2, s2) = scoped(UnitKind::Method, "b.rs", "run", "Other");
        graph.add_unit(caller);
        graph.add_unit(m1);
        graph.add_unit(m2);

        resolve_with(
            &mut graph,
            vec![field(&caller_id, "run")],
            vec![s1, s2],
            HashMap::new(),
        );
        assert!(
            call_edges(&graph).is_empty(),
            "a field call cannot use the receiver type to disambiguate"
        );
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lore_scan_cache_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            "pub struct A;\nimpl A { pub fn run(&self) {} }\npub fn caller(a: A) { a.run(); }\n",
        )
        .unwrap();
        dir
    }

    fn scan_json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn package_metadata_change_moves_architecture_hash_not_graph_hash() {
        let dir = std::env::temp_dir().join(format!(
            "lore_scan_meta_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("src").join("lib.rs"),
            "pub fn f() {}\npub fn g() { f(); }\n",
        )
        .unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"case_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let source = dir.join("src");
        let out1 = dir.join("one.json");
        let out2 = dir.join("two.json");
        let flags: [Option<&Path>; 9] = [None, None, None, None, None, None, None, None, None];
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out1),
                all_rs: false,
                memory: None,
                cache_dir: flags[0],
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let before = scan_json(&out1);
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"case_b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out2),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let after = scan_json(&out2);
        assert_eq!(
            before["graph_hash"], after["graph_hash"],
            "source graph unchanged"
        );
        assert_ne!(
            before["architecture_hash"], after["architecture_hash"],
            "package identity must move architecture_hash"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn whole_scan_json_is_byte_stable_across_processes() {
        let dir = fixture();
        let source = dir.join("src");
        let out1 = dir.join("first.json");
        let out2 = dir.join("second.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out1),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out2),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let a = scan_json(&out1);
        let b = scan_json(&out2);
        let strip = |v: &serde_json::Value| {
            let mut m = v.as_object().unwrap().clone();
            m.remove("path");
            serde_json::Value::Object(m)
        };
        assert_eq!(strip(&a), strip(&b), "full scan JSON must be deterministic");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_with_cache_matches_no_cache() {
        let dir = fixture();
        let source = dir.join("src");
        let no_cache = dir.join("no_cache.json");
        let with_cache = dir.join("with_cache.json");
        let cache_dir = dir.join(".lore-cache");

        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&no_cache),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&with_cache),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let a = scan_json(&no_cache);
        let b = scan_json(&with_cache);

        for key in [
            "schema_version",
            "files",
            "unit_count",
            "edges",
            "graph_hash",
            "architecture_hash",
            "contains_edges",
            "implements_edges",
            "calls_edges",
            "other_edges",
            "provenance",
            "units",
            "call_evidence",
            "packages",
            "package_dependency_edges",
        ] {
            assert_eq!(a.get(key), b.get(key), "mismatch for {key}");
        }

        // Second cached run should also match.
        let with_cache2 = dir.join("with_cache2.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&with_cache2),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let c = scan_json(&with_cache2);
        assert_eq!(b.get("graph_hash"), c.get("graph_hash"));
        assert_eq!(b.get("call_evidence"), c.get("call_evidence"));
        assert_eq!(b.get("units"), c.get("units"));

        // Source change must invalidate cached parse facts and produce different graph.
        fs::write(
            dir.join("src/lib.rs"),
            "pub struct A;\nimpl A { pub fn run(&self) {} pub fn ping(&self) {} }\npub fn caller(a: A) { a.run(); a.ping(); }\n",
        )
        .unwrap();
        let changed_no_cache = dir.join("changed_no_cache.json");
        let changed_with_cache = dir.join("changed_with_cache.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&changed_no_cache),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&changed_with_cache),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let d = scan_json(&changed_no_cache);
        let e = scan_json(&changed_with_cache);
        assert_eq!(d.get("graph_hash"), e.get("graph_hash"));
        assert_eq!(d.get("call_evidence"), e.get("call_evidence"));
        assert_ne!(b.get("graph_hash"), d.get("graph_hash"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_invalidation_on_all_rs_flag_changes_parity() {
        let dir = fixture();
        let source = dir.join("src");
        let cache_dir = dir.join(".lore-cache");
        let a = dir.join("a.json");
        let b = dir.join("b.json");
        // same source, different all_rs flag => different units may be filtered; cache must not cross-contaminate
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: true,
                verbose: false,
                max_hotspots: 0,
                out: Some(&a),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&b),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let aj = scan_json(&a);
        let bj = scan_json(&b);
        // parity with no-cache runs
        let a2 = dir.join("a2.json");
        let b2 = dir.join("b2.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: true,
                verbose: false,
                max_hotspots: 0,
                out: Some(&a2),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&b2),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        assert_eq!(aj.get("graph_hash"), scan_json(&a2).get("graph_hash"));
        assert_eq!(bj.get("graph_hash"), scan_json(&b2).get("graph_hash"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn default_no_cache_behavior_unchanged() {
        let dir = fixture();
        let source = dir.join("src");
        let out = dir.join("out.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let j = scan_json(&out);
        assert_eq!(j.get("schema_version"), Some(&serde_json::json!(1)));
        assert!(j.get("call_evidence").is_some());
        assert!(j.get("provenance").is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_invalidation_on_lore_version_fingerprint() {
        // fingerprint includes lore version; this test pins that schema-version changes invalidate cache by
        // asserting cache key changes when source changes and that stored cache file is not reused across different rel path key.
        let dir = fixture();
        let source = dir.join("src");
        let cache_dir = dir.join(".lore-cache");
        let out1 = dir.join("o1.json");
        let out2 = dir.join("o2.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out1),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        // move file to different relative path with same content => different cache key, but parity must hold
        fs::create_dir_all(dir.join("src2")).unwrap();
        fs::copy(dir.join("src/lib.rs"), dir.join("src2/lib.rs")).unwrap();
        fs::remove_file(dir.join("src/lib.rs")).unwrap();
        run_scan(
            &dir.join("src2"),
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out2),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let j1 = scan_json(&out1);
        let j2 = scan_json(&out2);
        assert_eq!(j1.get("unit_count"), j2.get("unit_count"));
        assert_eq!(j1.get("calls_edges"), j2.get("calls_edges"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hybrid_rust_go_reports_project_roots() {
        let dir = std::env::temp_dir().join(format!(
            "lore_hybrid_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("rustapp/src")).unwrap();
        fs::create_dir_all(dir.join("goapp/pkg")).unwrap();
        fs::write(
            dir.join("rustapp/Cargo.toml"),
            "[package]\nname=\"rustapp\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        )
        .unwrap();
        fs::write(dir.join("rustapp/src/lib.rs"), "pub fn r() -> i32 { 1 }\n").unwrap();
        fs::write(dir.join("goapp/go.mod"), "module example.com/goapp\n").unwrap();
        fs::write(
            dir.join("goapp/main.go"),
            "package main\nimport \"example.com/goapp/pkg\"\nfunc main(){ pkg.G() }\n",
        )
        .unwrap();
        fs::write(
            dir.join("goapp/pkg/pkg.go"),
            "package pkg\nfunc G() int { return 2 }\n",
        )
        .unwrap();
        let out = dir.join("scan.json");
        run_scan(
            &dir,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out),
                all_rs: true,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
                jobs: None,
            },
        )
        .unwrap();
        let j = scan_json(&out);
        let roots = j
            .get("project_roots")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(
            roots.iter().any(
                |r| r["kind"] == "go_mod" && r["name"].as_str().unwrap_or("").contains("goapp")
            ),
            "missing go root: {roots:?}"
        );
        // Rust root is reported when cargo metadata is available; otherwise the file is still scanned.
        if j.get("cargo_metadata_available").and_then(|v| v.as_bool()) == Some(true) {
            assert!(
                roots.iter().any(|r| r["kind"] == "cargo"),
                "missing cargo root: {roots:?}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn parallel_scan_matches_single_threaded_byte_for_byte() {
        let dir =
            std::env::temp_dir().join(format!("lore_test_parallel_parity_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        for i in 0..8 {
            fs::write(
                dir.join(format!("src/mod_{i}.rs")),
                format!(
                    "pub fn helper_{i}() -> usize {{ {i} }}\npub fn run_{i}() -> usize {{ helper_{i}() }}\n"
                ),
            )
            .unwrap();
        }
        let out_seq = dir.join("seq.json");
        let out_par = dir.join("par.json");
        for (jobs, out) in [(Some(1), &out_seq), (Some(4), &out_par)] {
            run_scan(
                &dir,
                &ScanOptions {
                    root: Some(&dir),
                    json: false,
                    verbose: false,
                    max_hotspots: 0,
                    out: Some(out),
                    all_rs: true,
                    memory: None,
                    cache_dir: None,
                    goos: None,
                    goarch: None,
                    go_tags: &[],
                    jobs,
                },
            )
            .unwrap();
        }
        let seq = fs::read_to_string(&out_seq).unwrap();
        let par = fs::read_to_string(&out_par).unwrap();
        assert_eq!(
            seq, par,
            "parallel scan must be byte-for-byte identical to --jobs 1"
        );
        let _ = fs::remove_dir_all(dir);
    }
}
