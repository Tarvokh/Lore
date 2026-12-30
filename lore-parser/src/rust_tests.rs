//! Unit tests for the Rust tree-sitter frontend (extracted from `rust.rs`).

use super::*;
use lore_ir::{ReasonSource, UnitKind};

const PATH: &str = "src/math.rs";

fn parse(src: &str) -> ParseResult {
    RustParser::new()
        .parse(PATH, src)
        .expect("test source must parse")
}

fn find<'r>(result: &'r ParseResult, name: &str) -> &'r SemanticUnit {
    result
        .units
        .iter()
        .find(|u| u.name == name)
        .unwrap_or_else(|| panic!("unit {name:?} not found"))
}

fn has_contains(result: &ParseResult, from: &UnitId, to: &UnitId) -> bool {
    result
        .edges
        .iter()
        .any(|e| e.kind == EdgeKind::Contains && &e.from == from && &e.to == to)
}

#[test]
fn extracts_free_function() {
    let result = parse("fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n");
    let unit = find(&result, "add");
    assert_eq!(unit.kind, UnitKind::Function);
    assert_eq!(unit.language, Some(Language::Rust));
    assert_eq!(
        unit.id,
        UnitId::from_stable_parts(UnitKind::Function, PATH, "add")
    );

    let file_id = UnitId::from_stable_parts(UnitKind::File, PATH, "math.rs");
    assert!(result.units.iter().any(|u| u.id == file_id));
    assert!(has_contains(&result, &file_id, &unit.id));
}

#[test]
fn extracts_struct() {
    let result = parse("pub struct Point {\n    pub x: f64,\n    pub y: f64,\n}\n");
    let unit = find(&result, "Point");
    assert_eq!(unit.kind, UnitKind::Struct);
    assert_eq!(
        unit.id,
        UnitId::from_stable_parts(UnitKind::Struct, PATH, "Point")
    );
    assert!(unit.reasons.is_empty());
}

#[test]
fn attaches_doc_comment_as_reason_on_correct_unit() {
    let result = parse(
        "/// Adds two numbers.\n/// Returns their sum.\nfn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\nfn undocumented() {}\n",
    );
    let documented = find(&result, "add");
    assert_eq!(documented.reasons.len(), 1);
    let reason = &documented.reasons[0];
    assert_eq!(reason.source, ReasonSource::Comment);
    assert!(reason.text.contains("Adds two numbers."));
    assert!(reason.text.contains("Returns their sum."));
    assert_eq!(
        documented.documentation.as_deref(),
        Some("Adds two numbers.\nReturns their sum.")
    );

    let plain = find(&result, "undocumented");
    assert!(plain.reasons.is_empty());
    assert_eq!(plain.documentation, None);
}

#[test]
fn method_inside_impl_uses_scoped_unit_id() {
    let result =
        parse("struct Bar;\n\nimpl Bar {\n    /// Does the thing.\n    fn foo(&self) {}\n}\n");
    let method = find(&result, "foo");
    assert_eq!(method.kind, UnitKind::Method);
    assert_eq!(
        method.id,
        UnitId::from_stable_parts_scoped(UnitKind::Method, PATH, "foo", Some("Bar"))
    );
    assert_eq!(method.reasons.len(), 1);

    let impl_unit = result
        .units
        .iter()
        .find(|u| u.kind == UnitKind::Impl)
        .expect("impl unit must exist");
    assert_eq!(impl_unit.name, "Bar");
    assert!(has_contains(&result, &impl_unit.id, &method.id));
}

#[test]
fn trait_impl_method_scope_includes_trait() {
    let result = parse(
        "struct Bar;\n\nimpl std::fmt::Display for Bar {\n    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n        write!(f, \"bar\")\n    }\n}\n",
    );
    let method = find(&result, "fmt");
    assert_eq!(method.kind, UnitKind::Method);
    assert_eq!(
        method.id,
        UnitId::from_stable_parts_scoped(UnitKind::Method, PATH, "fmt", Some("Bar::Display"))
    );
    let record = result
        .unit_scopes
        .iter()
        .find(|s| s.unit_id == method.id)
        .expect("trait method scope record");
    assert_eq!(record.scope, "Bar::Display");
    assert_eq!(
        record.receiver_scope.as_deref(),
        Some("Bar"),
        "Type::method calls need the canonical receiver type"
    );
}

#[test]
fn same_input_always_gives_same_ids_and_edges() {
    let src = "//! Crate docs.\n\n/// A number holder.\nstruct Holder {\n    value: i32,\n}\n\nimpl Holder {\n    fn get(&self) -> i32 {\n        self.value\n    }\n}\n";
    let first = parse(src);
    let second = parse(src);
    let ids = |r: &ParseResult| r.units.iter().map(|u| u.id.to_string()).collect::<Vec<_>>();
    let edges = |r: &ParseResult| {
        r.edges
            .iter()
            .map(|e| {
                (
                    e.from.as_str().to_string(),
                    e.to.as_str().to_string(),
                    e.kind,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&first), ids(&second));
    assert_eq!(edges(&first), edges(&second));
}

#[test]
fn ids_survive_line_shifts() {
    let before = parse("fn target() {}\n");
    let after = parse("\n\n// a new comment shifts every line below\n\nfn target() {}\n");
    assert_eq!(find(&before, "target").id, find(&after, "target").id);
}

#[test]
fn rejects_empty_input_and_broken_files_gracefully() {
    assert!(matches!(
        RustParser::new().parse(PATH, ""),
        Err(ParserError::EmptyInput)
    ));
    assert!(matches!(
        RustParser::new().parse("  ", "fn f() {}"),
        Err(ParserError::EmptyInput)
    ));
    // Unclosed item: partial tree still yields the file unit, no panic.
    let result = parse("fn broken( {\n");
    assert!(!result.units.is_empty());
    assert_eq!(result.units[0].kind, UnitKind::File);
}

#[test]
fn partial_parse_keeps_earlier_ids_deterministic() {
    // DIRECTIVE BRAVO: verify before you "fix" — tree-sitter already
    // emits partial trees. This test proves earlier complete items keep
    // their stable IDs when a later syntax error appears.
    let valid_src = "struct Alpha {\n    x: i32,\n}\n\nfn beta() {}\n";
    let broken_src = "struct Alpha {\n    x: i32,\n}\n\nfn beta() {}\n\nfn broken( {\n";

    let valid = parse(valid_src);
    assert!(!valid.partial, "valid snippet must not be partial");
    let broken = parse(broken_src);
    // Must not panic; File unit must exist.
    assert!(broken.partial, "trailing syntax error must mark partial");
    assert!(!broken.units.is_empty());
    assert_eq!(broken.units[0].kind, UnitKind::File);

    // Earlier items keep the same stable IDs.
    let valid_alpha = find(&valid, "Alpha");
    let valid_beta = find(&valid, "beta");
    let broken_alpha = find(&broken, "Alpha");
    let broken_beta = find(&broken, "beta");
    assert_eq!(valid_alpha.id, broken_alpha.id);
    assert_eq!(valid_beta.id, broken_beta.id);
    // File unit ID also stable (same path, same File kind).
    assert_eq!(valid.units[0].id, broken.units[0].id);
}

#[test]
fn repeated_impl_scopes_are_stable_when_a_new_impl_is_inserted() {
    let before_src =
        "struct Bar;\n\nimpl Bar { fn first(&self) {} }\nimpl Bar { fn second(&self) {} }\n";
    let after_src = "struct Bar;\n\nimpl Bar { fn inserted(&self) {} }\nimpl Bar { fn first(&self) {} }\nimpl Bar { fn second(&self) {} }\n";
    let before = parse(before_src);
    let after = parse(after_src);

    let ids = |r: &ParseResult| -> Vec<String> {
        r.units
            .iter()
            .filter(|u| matches!(u.kind, UnitKind::Impl | UnitKind::Method))
            .map(|u| u.id.to_string())
            .collect()
    };
    let before_ids = ids(&before);
    let after_ids = ids(&after);

    // Two identical headers must not collapse into one ID.
    let impl_units: Vec<_> = before
        .units
        .iter()
        .filter(|u| u.kind == UnitKind::Impl)
        .collect();
    assert_eq!(impl_units.len(), 2);
    assert_ne!(impl_units[0].id, impl_units[1].id);

    // Insertion above must not rename any existing impl or method.
    assert_eq!(before_ids.len(), 4);
    for id in &before_ids {
        assert!(after_ids.contains(id), "id {id} changed after insertion");
    }
}

#[test]
fn plain_comment_breaks_doc_attribution() {
    let result = parse("/// Real doc.\n// unrelated note\nfn f() {}\n");
    let unit = find(&result, "f");
    assert!(unit.reasons.is_empty());
    assert_eq!(unit.documentation, None);
}

#[test]
fn implements_and_unsafe_count() {
    let src = "struct Foo;\ntrait T { fn t(&self); }\nimpl T for Foo { fn t(&self) {} }\nimpl Foo { fn x(&self) {} }\nunsafe fn dangerous() {}\n";
    let result = parse(src);
    assert!(!result.partial);
    assert!(!result.units.is_empty());

    // Contains edges still present.
    let file_id = UnitId::from_stable_parts(UnitKind::File, PATH, "math.rs");
    let foo = find(&result, "Foo");
    assert_eq!(foo.kind, UnitKind::Struct);
    assert!(has_contains(&result, &file_id, &foo.id));

    let t = find(&result, "T");
    assert_eq!(t.kind, UnitKind::Trait);

    // Implements edge: from Foo (type) to T (trait), both in same file.
    let impl_edge = result.edges.iter().find(|e| e.kind == EdgeKind::Implements);
    assert!(impl_edge.is_some(), "should have an Implements edge");
    let impl_edge = impl_edge.unwrap();
    assert_eq!(impl_edge.from, foo.id, "Implements from = Foo type");
    assert_eq!(impl_edge.to, t.id, "Implements to = T trait");
    assert!(
        result.units.iter().any(|u| u.id == impl_edge.from),
        "from unit must exist"
    );
    assert!(
        result.units.iter().any(|u| u.id == impl_edge.to),
        "to unit must exist"
    );

    // inherent impl Foo does not produce an extra Implements edge.
    let impl_edges: Vec<_> = result
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Implements)
        .collect();
    assert_eq!(
        impl_edges.len(),
        1,
        "only one Implements edge (impl T for Foo)"
    );

    // unsafe_count >= 1: unsafe fn dangerous() {}.
    assert!(
        result.unsafe_count >= 1,
        "unsafe_count should be >= 1, got {}",
        result.unsafe_count
    );

    // Determinism: parse twice, same IDs and same (from, to, kind) triples.
    let result2 = parse(src);
    assert_eq!(result.units.len(), result2.units.len());
    let triples = |r: &ParseResult| -> Vec<(String, String, EdgeKind)> {
        r.edges
            .iter()
            .map(|e| {
                (
                    e.from.as_str().to_string(),
                    e.to.as_str().to_string(),
                    e.kind,
                )
            })
            .collect()
    };
    assert_eq!(triples(&result), triples(&result2));
}

#[test]
fn implements_edge_survives_impl_before_type_declaration() {
    // Valid Rust: an impl may precede the struct it targets. The edge
    // must still resolve (regression: type registry was consulted during
    // the source-order walk, so forward declarations lost the edge).
    let src = r#"
pub trait Engine { fn run(&self); }

impl Engine for Runner {
fn run(&self) {}
}

pub struct Runner;
"#;
    let result = parse(src);
    let t = find(&result, "Engine");
    // `impl Engine for Runner` also creates an Impl unit named "Runner";
    // the edge must point at the Struct, not that Impl unit.
    let runner = result
        .units
        .iter()
        .find(|u| u.name == "Runner" && u.kind == UnitKind::Struct)
        .expect("Runner struct unit");
    let edges: Vec<_> = result
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Implements)
        .collect();
    assert_eq!(
        edges.len(),
        1,
        "forward-declared type must still get an edge"
    );
    assert_eq!(edges[0].from, runner.id);
    assert_eq!(edges[0].to, t.id);
}

#[test]
fn extracts_call_names_from_function_bodies() {
    let result = parse(
        "fn helper() {}\n\
         fn caller() {\n\
         \x20   helper();\n\
         \x20   crate::helper();\n\
         \x20   let x = Foo::new();\n\
         \x20   x.run();\n\
         }\n",
    );
    let caller = find(&result, "caller");
    let calls: Vec<&str> = result
        .unresolved_calls
        .iter()
        .filter(|c| c.caller_id == caller.id)
        .map(|c| c.callee_name.as_str())
        .collect();
    assert!(calls.contains(&"helper"), "{calls:?}");
    // scoped path -> last segment
    assert!(calls.contains(&"helper"), "crate::helper must yield helper");
    assert!(calls.contains(&"new"), "Foo::new must yield new");
    assert!(calls.contains(&"run"), "x.run() must yield run");
    assert!(result
        .unresolved_calls
        .iter()
        .all(|c| c.caller_id == caller.id));
}

#[test]
fn constructor_paths_are_written_type_facts_not_inference() {
    let result = parse(
        "fn f() {\n\
         \x20   let g = Graph::new();\n\
         \x20   g.run();\n\
         \x20   let u = crate::ir::Unit::new_scoped();\n\
         \x20   u.emit();\n\
         \x20   let t = Graph::new()?;\n\
         }\n",
    );
    let caller = find(&result, "f");
    let binds: Vec<(&str, &str, TypeSource)> = result
        .local_bindings
        .iter()
        .filter(|b| b.caller_id == caller.id)
        .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
        .collect();
    assert!(
        binds.contains(&("g", "Graph", TypeSource::Constructor)),
        "{binds:?}"
    );
    assert!(
        binds.contains(&("u", "Unit", TypeSource::Constructor)),
        "{binds:?}"
    );
    assert!(
        binds.contains(&("t", "Graph", TypeSource::Constructor)),
        "{binds:?}"
    );
}

#[test]
fn option_parameter_and_some_pattern_are_written_facts() {
    let result = parse(
        "fn f(opt: Option<&Enclosing>) {\n\
         \x20   match opt { Some(enc) => enc.run(), None => {} }\n\
         }\n",
    );
    let caller = find(&result, "f");
    let opts: Vec<(&str, &str)> = result
        .option_types
        .iter()
        .filter(|o| o.caller_id == caller.id)
        .map(|o| (o.local_name.as_str(), o.type_name.as_str()))
        .collect();
    assert_eq!(opts, vec![("opt", "Enclosing")]);
    let pats: Vec<(&str, &str)> = result
        .pattern_bindings
        .iter()
        .filter(|p| p.caller_id == caller.id)
        .map(|p| (p.name.as_str(), p.source.as_str()))
        .collect();
    assert_eq!(pats, vec![("enc", "opt")]);
}

#[test]
fn let_patterns_bind_from_a_written_option_local() {
    let result = parse(
        "fn f(opt: Option<&Enclosing>, opt2: Option<Other>) {\n\
         \x20   if let Some(cfg) = &opt { cfg.run(); }\n\
         \x20   while let Some(item) = opt2 { item.stop(); }\n\
         }\n",
    );
    let caller = find(&result, "f");
    let pats: Vec<(&str, &str)> = result
        .pattern_bindings
        .iter()
        .filter(|p| p.caller_id == caller.id)
        .map(|p| (p.name.as_str(), p.source.as_str()))
        .collect();
    assert_eq!(pats, vec![("cfg", "opt"), ("item", "opt2")]);
}

#[test]
fn reference_typed_parameters_are_receiver_facts() {
    let result =
        parse("fn f(graph: &ArchitectureGraph, cfg: &mut Config) { graph.run(); cfg.check(); }\n");
    let caller = find(&result, "f");
    let binds: Vec<(&str, &str, TypeSource)> = result
        .local_bindings
        .iter()
        .filter(|b| b.caller_id == caller.id)
        .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
        .collect();
    assert!(
        binds.contains(&("graph", "ArchitectureGraph", TypeSource::Parameter)),
        "{binds:?}"
    );
    assert!(
        binds.contains(&("cfg", "Config", TypeSource::Parameter)),
        "{binds:?}"
    );
}

#[test]
fn closure_typed_parameters_are_scoped_written_facts() {
    let result = parse(
        "fn f(items: &[usize]) {\n\
         \x20   items.iter().map(|(idx, unit): (usize, &SemanticUnit)| unit.halt());\n\
         \x20   items.iter().for_each(|x: &Other| x.stop());\n\
         }\n",
    );
    let caller = find(&result, "f");
    let binds: Vec<(&str, &str, Option<SourceScope>)> = result
        .local_bindings
        .iter()
        .filter(|binding| binding.caller_id == caller.id)
        .map(|binding| {
            (
                binding.name.as_str(),
                binding.type_name.as_str(),
                binding.scope,
            )
        })
        .collect();
    assert!(
        binds
            .iter()
            .any(|(name, ty, scope)| *name == "unit" && *ty == "SemanticUnit" && scope.is_some()),
        "{binds:?}"
    );
    assert!(
        binds
            .iter()
            .any(|(name, ty, scope)| *name == "x" && *ty == "Other" && scope.is_some()),
        "{binds:?}"
    );
    assert!(
        result.unresolved_calls.iter().any(|call| {
            call.caller_id == caller.id
                && call.receiver.as_deref() == Some("unit")
                && call.scope.is_some()
        }),
        "calls inside the closure must carry the closure scope"
    );
}

#[test]
fn clone_records_a_source_local_name_not_a_type_guess() {
    let result = parse("fn f() { let a = load(); let b = a.clone(); b.run(); }\n");
    let caller = find(&result, "f");
    let binds: Vec<(&str, &str, TypeSource)> = result
        .local_bindings
        .iter()
        .filter(|b| b.caller_id == caller.id)
        .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
        .collect();
    assert!(binds.contains(&("b", "a", TypeSource::Alias)), "{binds:?}");
}

#[test]
fn ref_and_plain_local_aliases_are_recorded_as_written_source_names() {
    let result = parse(
        "fn f() {\n\
         \x20   let a = load();\n\
         \x20   let b = a;\n\
         \x20   let c = &a;\n\
         \x20   let d = &mut a;\n\
         \x20   let e = a.clone();\n\
         \x20   b.run(); c.run(); d.run(); e.run();\n\
         }\n",
    );
    let caller = find(&result, "f");
    let binds: Vec<(&str, &str, TypeSource)> = result
        .local_bindings
        .iter()
        .filter(|b| b.caller_id == caller.id)
        .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
        .collect();
    for name in ["b", "c", "d", "e"] {
        assert!(
            binds.contains(&(name, "a", TypeSource::Alias)),
            "{name}: {binds:?}"
        );
    }
}

#[test]
fn complex_alias_rhs_is_not_recorded_as_simple_alias() {
    let result = parse(
        "fn f() {\n\
         \x20   let a = load();\n\
         \x20   let b = a.get();\n\
         \x20   let c = foo();\n\
         \x20   let d = *a;\n\
         \x20   let e = arr[0];\n\
         \x20   b.run(); c.run(); d.run(); e.run();\n\
         }\n",
    );
    let caller = find(&result, "f");
    let binds: Vec<(&str, &str, TypeSource)> = result
        .local_bindings
        .iter()
        .filter(|b| b.caller_id == caller.id)
        .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
        .collect();
    assert!(
        !binds
            .iter()
            .any(|(name, _, src)| *src == TypeSource::Alias
                && matches!(*name, "b" | "c" | "d" | "e")),
        "complex RHS must not become simple alias facts: {binds:?}"
    );
}

#[test]
fn probe_tuple_param() {
    let result =
        parse("pub struct A; pub struct B;\npub fn f((x,y):(A,B)){ x.ping(); y.ping(); }\n");
    eprintln!(
        "BINDINGS={:?}",
        result
            .local_bindings
            .iter()
            .map(|b| (&b.name, &b.type_name, &b.source))
            .collect::<Vec<_>>()
    );
}

#[test]
fn written_return_types_preserve_wrappers_for_proof_based_unwrapping() {
    let result = parse(
        "fn load() -> Result<Store, Error> { unimplemented!() }\n\
         fn find() -> Option<&Thing> { None }\n\
         fn raw() -> &mut Node { unimplemented!() }\n",
    );
    let returns: Vec<(&str, &str, Option<ReturnWrapper>)> = result
        .function_returns
        .iter()
        .map(|r| (r.name.as_str(), r.type_name.as_str(), r.wrapper))
        .collect();
    assert!(
        returns.contains(&("load", "Store", Some(ReturnWrapper::Result))),
        "{returns:?}"
    );
    assert!(
        returns.contains(&("find", "Thing", Some(ReturnWrapper::Option))),
        "{returns:?}"
    );
    assert!(returns.contains(&("raw", "Node", None)), "{returns:?}");
}

#[test]
fn bare_call_locals_wait_for_a_written_return_type() {
    let result = parse(
        "fn load() -> Result<Store, Error> { unimplemented!() }\n\
         fn f() { let s = load()?; s.run(); }\n",
    );
    let caller = find(&result, "f");
    let pending: Vec<(&str, &str, bool)> = result
        .return_bindings
        .iter()
        .filter(|b| b.caller_id == caller.id)
        .map(|b| (b.name.as_str(), b.callee.as_str(), b.proven_try_unwrap))
        .collect();
    assert_eq!(pending, vec![("s", "load", true)]);
}
#[test]
fn unwrap_and_struct_literals_keep_the_written_type() {
    let result = parse(
        "fn f() {\n\
         \x20   let g = Graph::new().unwrap();\n\
         \x20   let h = Graph::new_scoped().expect(\"ok\");\n\
         \x20   let c = Config { debug: true };\n\
         }\n",
    );
    let caller = find(&result, "f");
    let binds: Vec<(&str, &str, TypeSource)> = result
        .local_bindings
        .iter()
        .filter(|b| b.caller_id == caller.id)
        .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
        .collect();
    assert!(
        binds.contains(&("g", "Graph", TypeSource::Constructor)),
        "{binds:?}"
    );
    assert!(
        binds.contains(&("h", "Graph", TypeSource::Constructor)),
        "{binds:?}"
    );
    assert!(
        binds.contains(&("c", "Config", TypeSource::Constructor)),
        "{binds:?}"
    );
}

#[test]
fn generic_impl_receivers_use_the_canonical_type_name() {
    let result = parse(
        "struct Box<T>(T);\n\
         impl<'a> Box<'a> {\n\
         \x20   fn run(&self) {}\n\
         }\n\
         fn f() { let b = Box::new(); b.run(); }\n",
    );
    let run = find(&result, "run");
    let scope = result
        .unit_scopes
        .iter()
        .find(|s| s.unit_id == run.id)
        .expect("method scope record");
    assert_eq!(
        scope.receiver_scope.as_deref(),
        Some("Box"),
        "a written Box<'a> must match a constructor path Box::new()"
    );
}

#[test]
fn arbitrary_associated_functions_and_lowercase_paths_are_not_type_facts() {
    let result = parse(
        "fn f() {\n\
         \x20   let parsed = Parser::parse();\n\
         \x20   let m = module::new();\n\
         \x20   let annotated: Other = Graph::new();\n\
         \x20   let shadow = Graph::new();\n\
         \x20   let shadow = Other::new();\n\
         }\n",
    );
    let caller = find(&result, "f");
    let binds: Vec<(&str, &str, TypeSource)> = result
        .local_bindings
        .iter()
        .filter(|b| b.caller_id == caller.id)
        .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
        .collect();
    assert!(!binds.iter().any(|b| b.0 == "parsed"), "{binds:?}");
    assert!(!binds.iter().any(|b| b.0 == "m"), "{binds:?}");
    assert!(
        binds.contains(&("annotated", "Other", TypeSource::Annotation)),
        "explicit annotation must win: {binds:?}"
    );
    let shadows: Vec<_> = binds.iter().filter(|b| b.0 == "shadow").collect();
    assert_eq!(
        shadows.len(),
        2,
        "conflicting bindings stay conflicting: {binds:?}"
    );
}

#[test]
fn call_context_distinguishes_scopes_and_field_calls() {
    let result = parse(
        "fn caller() {\n\
         \x20   Foo::new();\n\
         \x20   crate::util::helper();\n\
         \x20   let x = Foo::new();\n\
         \x20   x.run();\n\
         }\n",
    );
    let caller = find(&result, "caller");
    let calls: Vec<_> = result
        .unresolved_calls
        .iter()
        .filter(|c| c.caller_id == caller.id)
        .collect();

    let new = calls
        .iter()
        .find(|c| c.callee_name == "new")
        .expect("Foo::new call");
    assert_eq!(new.qualifiers, vec!["Foo"]);
    assert!(!new.is_field_call);

    let helper = calls
        .iter()
        .find(|c| c.callee_name == "helper")
        .expect("crate::util::helper call");
    assert_eq!(helper.qualifiers, vec!["crate", "util"]);
    assert!(!helper.is_field_call);

    let run = calls
        .iter()
        .find(|c| c.callee_name == "run")
        .expect("x.run call");
    assert!(run.is_field_call);
    assert!(run.qualifiers.is_empty(), "field receiver is not a scope");
}

#[test]
fn simple_grouped_glob_and_visible_use_declarations_are_captured() {
    let result = parse(
        "use crate::alpha::beta;\n\
         use crate::gamma::Delta as D;\n\
         use crate::*;\n\
         use crate::util::{self, helper as h, extra};\n\
         pub use crate::hidden::Secret;\n\
         pub(crate) use crate::inner::Visible;\n\
         fn f() {}\n",
    );
    let decls: Vec<(String, String, bool, bool)> = result
        .use_decls
        .iter()
        .map(|d| (d.alias.clone(), d.path.join("::"), d.is_glob, d.is_pub))
        .collect();
    assert_eq!(
        decls,
        vec![
            ("beta".into(), "crate::alpha::beta".into(), false, false),
            ("D".into(), "crate::gamma::Delta".into(), false, false),
            ("crate".into(), "crate".into(), true, false),
            ("util".into(), "crate::util".into(), false, false),
            ("h".into(), "crate::util::helper".into(), false, false),
            ("extra".into(), "crate::util::extra".into(), false, false),
            ("Secret".into(), "crate::hidden::Secret".into(), false, true),
            (
                "Visible".into(),
                "crate::inner::Visible".into(),
                false,
                false
            ),
        ],
        "globs, groups, aliases, and visibility must all be recorded"
    );
}

#[test]
fn nested_use_groups_are_flattened() {
    let result = parse(
        "use crate::{a, b::{c as d, e}, self as root, nested::*};\n\
         fn f() {}\n",
    );
    let decls: Vec<(String, String, bool)> = result
        .use_decls
        .iter()
        .map(|d| (d.alias.clone(), d.path.join("::"), d.is_glob))
        .collect();
    assert_eq!(
        decls,
        vec![
            ("a".into(), "crate::a".into(), false),
            ("d".into(), "crate::b::c".into(), false),
            ("e".into(), "crate::b::e".into(), false),
            ("root".into(), "crate".into(), false),
            ("nested".into(), "crate::nested".into(), true),
        ],
        "nested groups, self-as, and inner globs must be flattened in source order"
    );
}

#[test]
fn raw_identifiers_are_normalized_for_keys() {
    let result = parse("use crate::r#type as kind;\nfn f() {}\n");
    let decl = &result.use_decls[0];
    assert_eq!(decl.alias, "kind");
    assert_eq!(decl.path.join("::"), "crate::type");
}

#[test]
fn function_local_use_declarations_are_keyed_by_enclosing_unit() {
    let result = parse(
        "use crate::outer::O;\n\
         fn f() { use util::helper as h; { use util::deep as d; h(); } }\n\
         fn g() {}\n",
    );
    let f_id = find(&result, "f").id.clone();
    let g_id = find(&result, "g").id.clone();

    assert!(result.use_decls.iter().all(|decl| decl.alias != "h"));
    assert_eq!(result.local_use_decls.len(), 2);
    assert!(
        result
            .local_use_decls
            .iter()
            .all(|(unit_id, _, _)| unit_id == &f_id),
        "body-local imports belong to their function, not the file"
    );
    assert!(result
        .local_use_decls
        .iter()
        .all(|(unit_id, _, _)| unit_id != &g_id));
    let aliases: Vec<&str> = result
        .local_use_decls
        .iter()
        .map(|(_, decl, _)| decl.alias.as_str())
        .collect();
    assert_eq!(aliases, vec!["h", "d"]);
}

#[test]
fn every_unit_has_a_scope_record() {
    let result = parse(
        "mod m {\n\
         \x20 fn free() {}\n\
         \x20 struct S;\n\
         \x20 impl S { fn method(&self) {} }\n\
         }\n",
    );
    assert_eq!(result.unit_scopes.len(), result.units.len());
    let scope_of = |name: &str| -> String {
        let unit = find(&result, name);
        result
            .unit_scopes
            .iter()
            .find(|s| s.unit_id == unit.id)
            .unwrap_or_else(|| panic!("scope for {name}"))
            .scope
            .clone()
    };
    assert_eq!(scope_of("free"), "m");
    assert_eq!(scope_of("S"), "m");
    assert_eq!(scope_of("method"), "m::S");
}

#[test]
fn generic_and_macro_calls_are_handled() {
    let result = parse(
        "fn id<T>(x: T) -> T { x }\n\
         fn caller() {\n\
         \x20   id::<i32>(1);\n\
         \x20   println!(\"hi\");\n\
         }\n",
    );
    let names: Vec<&str> = result
        .unresolved_calls
        .iter()
        .map(|c| c.callee_name.as_str())
        .collect();
    assert!(
        names.contains(&"id"),
        "generic call must yield id: {names:?}"
    );
    assert!(
        !names.contains(&"println"),
        "macros must be skipped: {names:?}"
    );
}

#[test]
fn calls_are_not_contained_edges() {
    let result = parse("fn a() { b(); }\nfn b() {}\n");
    assert!(result.unresolved_calls.iter().any(|c| c.callee_name == "b"));
    assert!(result.edges.iter().all(|e| e.kind == EdgeKind::Contains));
}

#[test]
fn fully_qualified_call_keeps_type_and_trait() {
    let result = parse("fn caller() { <Foo as Trait>::run(); }\n");
    let call = result
        .unresolved_calls
        .iter()
        .find(|c| c.callee_name == "run")
        .expect("qualified call");
    assert_eq!(call.qualifiers, vec!["Foo", "Trait"]);
    assert!(!call.is_field_call);
}

#[test]
fn call_returning_a_callable_does_not_invent_a_callee() {
    let result = parse("fn factory() -> fn() { unimplemented!() }\nfn caller() { factory()(); }\n");
    let names: Vec<&str> = result
        .unresolved_calls
        .iter()
        .map(|c| c.callee_name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["factory"],
        "only the real call is emitted: {names:?}"
    );
}

#[test]
fn duplicate_type_names_do_not_create_implements_edges() {
    let result = parse(
        "trait Marker {}\n\
         mod a { pub struct Duplicate; }\n\
         mod b { pub struct Duplicate; }\n\
         impl Marker for Duplicate {}\n",
    );
    assert!(
        result.edges.iter().all(|e| e.kind != EdgeKind::Implements),
        "an ambiguous type name must never bind an Implements edge"
    );
    assert_eq!(result.unresolved_impls.len(), 1);
    assert_eq!(result.unresolved_impls[0].type_name, "Duplicate");
}

#[test]
fn raw_identifier_function_is_extracted_by_plain_name() {
    let result = parse("fn r#type() {}\nfn caller() { r#type(); }\n");
    let unit = find(&result, "type");
    assert_eq!(unit.kind, UnitKind::Function);
    assert!(result
        .unresolved_calls
        .iter()
        .any(|c| c.callee_name == "type"));
}

#[test]
fn trait_signature_is_emitted_as_a_method() {
    let result = parse("struct Foo;\ntrait Loader { fn load(&self) -> Foo; }\n");
    let method = find(&result, "load");
    assert_eq!(method.kind, UnitKind::Method);
    let scope = result
        .unit_scopes
        .iter()
        .find(|s| s.unit_id == method.id)
        .expect("trait method scope");
    assert_eq!(scope.scope, "Loader");
}

#[test]
fn qualified_struct_literal_binds_its_type() {
    let result = parse(
        "mod cfg { pub struct Config; }\n\
         fn caller() { let c = crate::cfg::Config {}; }\n",
    );
    assert!(result
        .local_bindings
        .iter()
        .any(|b| b.name == "c" && b.type_name == "Config"));
}

#[test]
fn turbofish_struct_literal_binds_its_type() {
    let result = parse(
        "struct Config<T> { value: T }\n\
         fn caller<T>() { let c = Config::<T> { value: unreachable!() }; }\n",
    );
    assert!(result
        .local_bindings
        .iter()
        .any(|b| b.name == "c" && b.type_name == "Config"));
}

#[test]
fn constants_and_associated_items_are_not_constructor_facts() {
    let result = parse(
        "const MAX_RETRIES: usize = 3;\n\
         struct Foo;\n\
         impl Foo { const BAR: usize = 1; fn make(&self) -> Foo { Foo } }\n\
         fn caller() {\n\
         \x20   let a = MAX_RETRIES;\n\
         \x20   let b = Foo::BAR;\n\
         \x20   let c = Self {};\n\
         }\n",
    );
    let bound: Vec<(&str, &str, TypeSource)> = result
        .local_bindings
        .iter()
        .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
        .collect();
    assert!(
        !bound
            .iter()
            .any(|(name, _, src)| *src == TypeSource::Constructor
                && matches!(*name, "a" | "b" | "c")),
        "constants, associated items, and Self are not constructor facts: {bound:?}"
    );
    // A plain identifier RHS may be recorded as a conservative alias; it must
    // not become a constructor fact or a guessed type name.
    // An untyped `let` still binds its name, so `b` and `c` are recorded as
    // empty-type shadows. What must never appear is a type for them.
    assert!(
        !bound
            .iter()
            .any(|(name, ty, _)| matches!(*name, "b" | "c") && !ty.is_empty()),
        "associated items and Self must not produce typed bindings: {bound:?}"
    );
}
