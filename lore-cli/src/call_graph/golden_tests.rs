//! Golden edge-set corpus for crate-qualified call resolution.
//!
//! These tests assert exact `(from, to)` pairs, not counts. A resolution tier
//! change that keeps the edge count but routes an edge to a different crate
//! must fail here. Absence of an edge is asserted explicitly for the cases
//! where LORE is expected to stay conservative.

use std::collections::HashMap;

use lore_ir::{ArchitectureGraph, EdgeKind, SemanticUnit, UnitId, UnitKind};
use lore_parser::{
    FieldType, FunctionReturn, LocalBinding, OptionType, PatternBinding, ReturnBinding,
    SourceScope, TypeSource, UnitScope, UnresolvedCall, UseDecl,
};

use super::{
    resolve_project_wide_calls, resolve_project_wide_calls_with_crates, CallEvidence, CrateMap,
    Decision, FactLink, LookupTier, Resolution,
};

fn func(path: &str, name: &str) -> SemanticUnit {
    SemanticUnit::new(UnitKind::Function, path, name, "placeholder").unwrap()
}

fn method(path: &str, name: &str, scope: &str) -> SemanticUnit {
    SemanticUnit::new_scoped(UnitKind::Method, path, name, "placeholder", Some(scope)).unwrap()
}

fn call(caller: &UnitId, callee: &str, qualifiers: &[&str]) -> UnresolvedCall {
    UnresolvedCall {
        callee_name: callee.to_string(),
        qualifiers: qualifiers.iter().map(|s| s.to_string()).collect(),
        is_field_call: false,
        caller_id: caller.clone(),
        receiver: None,
        scope: None,
        source_span: None,
        scheduled: false,
    }
}

fn field_call(caller: &UnitId, callee: &str) -> UnresolvedCall {
    UnresolvedCall {
        callee_name: callee.to_string(),
        qualifiers: vec![],
        is_field_call: true,
        caller_id: caller.clone(),
        receiver: None,
        scope: None,
        source_span: None,
        scheduled: false,
    }
}

fn typed_field_call(caller: &UnitId, callee: &str, receiver: &str) -> UnresolvedCall {
    UnresolvedCall {
        callee_name: callee.to_string(),
        qualifiers: vec![],
        is_field_call: true,
        caller_id: caller.clone(),
        receiver: Some(receiver.to_string()),
        scope: None,
        source_span: None,
        scheduled: false,
    }
}

fn use_decl(alias: &str, path: &[&str], is_glob: bool, is_pub: bool) -> UseDecl {
    UseDecl {
        alias: alias.to_string(),
        path: path.iter().map(|s| s.to_string()).collect(),
        is_glob,
        is_pub,
        module_path: Vec::new(),
    }
}

/// Render a call edge as `(declaring file::function, target file::function)`.
/// Using file paths in the label makes a wrong-crate target visible even when
/// both crates define a function with the same name.
fn label_of(graph: &ArchitectureGraph, id: &str) -> String {
    graph
        .units()
        .find(|unit| unit.id.as_str() == id)
        .map(|unit| format!("{}::{}", unit.file_path, unit.name))
        .unwrap_or_else(|| id.to_string())
}

fn edge_labels(graph: &ArchitectureGraph) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = graph
        .edges()
        .into_iter()
        .filter(|edge| edge.kind == EdgeKind::Calls)
        .map(|edge| {
            let label = |id: &UnitId| {
                graph
                    .units()
                    .find(|unit| &unit.id == id)
                    .map(|unit| format!("{}::{}", unit.file_path, unit.name))
                    .unwrap_or_else(|| id.as_str().to_string())
            };
            (label(&edge.from), label(&edge.to))
        })
        .collect();
    out.sort();
    out
}

struct Fixture {
    graph: ArchitectureGraph,
    calls: Vec<UnresolvedCall>,
    decls: HashMap<String, Vec<UseDecl>>,
    locals: Vec<(UnitId, UseDecl, Option<SourceScope>)>,
    bindings: Vec<LocalBinding>,
    fields: Vec<FieldType>,
    scopes: Vec<UnitScope>,
    option_types: Vec<OptionType>,
    pattern_bindings: Vec<PatternBinding>,
    function_returns: Vec<FunctionReturn>,
    return_bindings: Vec<ReturnBinding>,
    ids: HashMap<String, UnitId>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            graph: ArchitectureGraph::new(),
            calls: Vec::new(),
            decls: HashMap::new(),
            locals: Vec::new(),
            bindings: Vec::new(),
            fields: Vec::new(),
            scopes: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            ids: HashMap::new(),
        }
    }

    fn add(&mut self, path: &str, name: &str) -> UnitId {
        let unit = func(path, name);
        let id = unit.id.clone();
        self.graph.add_unit(unit);
        self.ids.insert(format!("{path}::{name}"), id.clone());
        id
    }

    fn add_method(&mut self, path: &str, name: &str, scope: &str) -> UnitId {
        let unit = method(path, name, scope);
        let id = unit.id.clone();
        self.graph.add_unit(unit);
        self.scopes.push(UnitScope {
            unit_id: id.clone(),
            scope: scope.to_string(),
            receiver_scope: None,
        });
        self.ids.insert(format!("{path}::{name}"), id.clone());
        id
    }

    fn decl(&mut self, file: &str, decl: UseDecl) {
        self.decls.entry(file.to_string()).or_default().push(decl);
    }

    fn local(&mut self, caller: &str, decl: UseDecl) {
        let id = self
            .ids
            .get(caller)
            .unwrap_or_else(|| panic!("unknown caller: {caller}"))
            .clone();
        self.locals.push((id, decl, None));
    }

    fn bind(&mut self, caller: &str, name: &str, ty: &str, source: TypeSource) {
        let id = self
            .ids
            .get(caller)
            .unwrap_or_else(|| panic!("unknown caller: {caller}"))
            .clone();
        self.bindings.push(LocalBinding {
            caller_id: id,
            name: name.to_string(),
            type_name: ty.to_string(),
            source,
            scope: None,
            decl_start: None,
        });
    }

    fn field(&mut self, owner: &str, field: &str, ty: &str) {
        self.fields.push(FieldType {
            owner_type: owner.to_string(),
            field: field.to_string(),
            type_name: ty.to_string(),
            generic_param: false,
            generic_index: None,
        });
    }

    fn option_pattern(&mut self, caller: &str, source: &str, inner: &str, bound: &str) {
        let id = self
            .ids
            .get(caller)
            .unwrap_or_else(|| panic!("unknown caller: {caller}"))
            .clone();
        self.option_types.push(OptionType {
            caller_id: id.clone(),
            local_name: source.to_string(),
            type_name: inner.to_string(),
            wrapper: lore_parser::ReturnWrapper::Option,
            scope: None,
            decl_start: None,
        });
        self.pattern_bindings.push(PatternBinding {
            caller_id: id,
            name: bound.to_string(),
            source: source.to_string(),
            wrapper: lore_parser::ReturnWrapper::Option,
            scope: None,
            decl_start: None,
        });
    }

    fn return_fact(&mut self, unit_label: &str, name: &str, ty: &str) {
        let id = self
            .ids
            .get(unit_label)
            .unwrap_or_else(|| panic!("unknown unit: {unit_label}"))
            .clone();
        self.function_returns.push(FunctionReturn {
            unit_id: id,
            name: name.to_string(),
            owner_type: None,
            type_name: ty.to_string(),
            wrapper: None,
        });
    }

    fn return_binding(&mut self, caller: &str, local: &str, callee: &str) {
        let id = self
            .ids
            .get(caller)
            .unwrap_or_else(|| panic!("unknown caller: {caller}"))
            .clone();
        self.return_bindings.push(ReturnBinding {
            caller_id: id,
            name: local.to_string(),
            callee: callee.to_string(),
            qualifiers: Vec::new(),
            is_field_call: false,
            receiver: None,
            proven_try_unwrap: false,
            scope: None,
            decl_start: None,
        });
    }

    fn receiver_scope(&mut self, unit: &str, ty: &str) {
        let id = self
            .ids
            .get(unit)
            .unwrap_or_else(|| panic!("unknown unit: {unit}"))
            .clone();
        self.scopes.push(UnitScope {
            unit_id: id,
            scope: ty.to_string(),
            receiver_scope: Some(ty.to_string()),
        });
    }

    fn resolve_typed_with_evidence(mut self) -> (ArchitectureGraph, Vec<CallEvidence>) {
        let evidence = resolve_project_wide_calls_with_crates(
            &mut self.graph,
            self.calls,
            self.scopes,
            self.decls,
            self.locals,
            self.bindings,
            self.fields,
            self.function_returns,
            self.return_bindings,
            self.option_types,
            self.pattern_bindings,
            &CrateMap::path_only(),
        );
        (self.graph, evidence)
    }

    fn resolve_with_evidence(mut self) -> (ArchitectureGraph, Vec<CallEvidence>) {
        // No UnitScope records are needed: every module here comes from a
        // file path, which is the half of Rust's module system this fixture
        // exercises. Inline `mod` scopes are covered by the scan.rs unit tests.
        let evidence = resolve_project_wide_calls(
            &mut self.graph,
            self.calls,
            Vec::<UnitScope>::new(),
            self.decls,
            self.locals,
        );
        (self.graph, evidence)
    }

    fn resolve(self) -> ArchitectureGraph {
        self.resolve_with_evidence().0
    }
}

fn two_crate_fixture() -> Fixture {
    let mut f = Fixture::new();

    // Crate A: same module and function names used throughout the corpus.
    let a_caller = f.add("crates/a/src/caller.rs", "caller");
    let a_cross = f.add("crates/a/src/cross.rs", "cross");
    let a_facade = f.add("crates/a/src/facade.rs", "facade");
    let a_ghost = f.add("crates/a/src/ghost.rs", "ghost");
    let a_ambiguous = f.add("crates/a/src/ambiguous.rs", "ambiguous");
    let a_glob = f.add("crates/a/src/globcaller.rs", "glob_caller");
    let a_local = f.add("crates/a/src/local.rs", "local_alias");
    f.add("crates/a/src/components.rs", "render");
    f.add("crates/a/src/util.rs", "helper");
    f.add("crates/a/src/api.rs", "api_marker");
    f.add("crates/a/src/globmod.rs", "glob_marker");
    f.add("crates/a/src/private_pages.rs", "private_marker");

    // Crate B: deliberately identical module name and function name.
    let b_caller = f.add("crates/b/src/bcaller.rs", "b_caller");
    f.add("crates/b/src/components.rs", "render");

    f.call_path(&a_caller, "render", &["components"]);
    f.call_path(&a_cross, "render", &["b", "components"]);
    f.call_path(&a_facade, "render", &["api"]);
    f.call_path(&a_ghost, "render", &["private_pages"]);
    f.call_path(&a_glob, "helper", &["globmod"]);
    f.call_path(&a_ambiguous, "render", &[]);
    f.call_path(&b_caller, "render", &["components"]);

    // Function-local alias shadows only its own caller.
    f.local(
        "crates/a/src/local.rs::local_alias",
        use_decl("h", &["crate", "util", "helper"], false, false),
    );
    f.calls.push(call(&a_local, "h", &[]));

    // A private `use` is not a re-export and must never create a module edge.
    f.decl(
        "crates/a/src/private_pages.rs",
        use_decl("render", &["components", "render"], false, false),
    );
    // Multi-hop public re-export: api.rs -> crate::components::render.
    f.decl(
        "crates/a/src/api.rs",
        use_decl("render", &["crate", "components", "render"], false, true),
    );
    // Public glob re-export: globmod.rs -> crate::util::*.
    f.decl(
        "crates/a/src/globmod.rs",
        use_decl("util", &["crate", "util"], true, true),
    );

    f
}

impl Fixture {
    fn call_path(&mut self, caller: &UnitId, callee: &str, qualifiers: &[&str]) {
        self.calls.push(call(caller, callee, qualifiers));
    }
}

#[test]
fn golden_edge_set_is_exact() {
    let graph = two_crate_fixture().resolve();
    assert_eq!(
        edge_labels(&graph),
        vec![
            (
                "crates/a/src/caller.rs::caller".to_string(),
                "crates/a/src/components.rs::render".to_string(),
            ),
            (
                "crates/a/src/cross.rs::cross".to_string(),
                "crates/b/src/components.rs::render".to_string(),
            ),
            (
                "crates/a/src/facade.rs::facade".to_string(),
                "crates/a/src/components.rs::render".to_string(),
            ),
            (
                "crates/a/src/globcaller.rs::glob_caller".to_string(),
                "crates/a/src/util.rs::helper".to_string(),
            ),
            (
                "crates/a/src/local.rs::local_alias".to_string(),
                "crates/a/src/util.rs::helper".to_string(),
            ),
            (
                "crates/b/src/bcaller.rs::b_caller".to_string(),
                "crates/b/src/components.rs::render".to_string(),
            ),
        ]
    );
}

#[test]
fn local_call_prefers_own_crate_over_same_named_item_elsewhere() {
    let graph = two_crate_fixture().resolve();
    let edges = edge_labels(&graph);
    assert!(edges.contains(&(
        "crates/a/src/caller.rs::caller".to_string(),
        "crates/a/src/components.rs::render".to_string(),
    )));
    assert!(!edges.iter().any(|(from, to)| {
        from == "crates/a/src/caller.rs::caller" && to == "crates/b/src/components.rs::render"
    }));
}

#[test]
fn private_use_creates_no_module_edge() {
    let graph = two_crate_fixture().resolve();
    let edges = edge_labels(&graph);
    assert!(
        !edges
            .iter()
            .any(|(from, _)| from == "crates/a/src/ghost.rs::ghost"),
        "a private `use` is not a re-export"
    );
}

#[test]
fn ambiguous_bare_name_creates_no_edge() {
    let graph = two_crate_fixture().resolve();
    let edges = edge_labels(&graph);
    assert!(
        !edges
            .iter()
            .any(|(from, _)| from == "crates/a/src/ambiguous.rs::ambiguous"),
        "two same-named functions in different crates must stay ambiguous"
    );
}

#[test]
fn explicit_cross_crate_path_wins_over_caller_crate_tier() {
    let graph = two_crate_fixture().resolve();
    let edges = edge_labels(&graph);
    assert!(edges.contains(&(
        "crates/a/src/cross.rs::cross".to_string(),
        "crates/b/src/components.rs::render".to_string(),
    )));
    assert!(!edges.iter().any(|(from, to)| {
        from == "crates/a/src/cross.rs::cross" && to == "crates/a/src/components.rs::render"
    }));
}

#[test]
fn wrong_local_module_cannot_hide_an_explicit_foreign_crate_path() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    // A same-named local module must not silently win over `b::components`.
    f.add("crates/a/src/b/components.rs", "render");
    f.add("crates/b/src/components.rs", "render");
    f.calls.push(call(&caller, "render", &["b", "components"]));

    let (graph, evidence) = f.resolve_with_evidence();
    assert!(
        edge_labels(&graph).is_empty(),
        "two equally written paths must stay ambiguous, not pick a wrong crate"
    );
    let record = &evidence[0];
    assert_eq!(record.decision, Decision::Ambiguous);
    assert_eq!(record.candidates.len(), 2);
    let tiers: Vec<LookupTier> = record.lookups.iter().map(|lookup| lookup.tier).collect();
    assert!(tiers.contains(&LookupTier::CallerCratePath));
    assert!(tiers.contains(&LookupTier::WrittenPath));
}

#[test]
fn long_reexport_chains_resolve_without_a_depth_ceiling() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    for index in 0..12 {
        let next = format!("m{}", index + 1);
        f.decl(
            &format!("crates/a/src/m{index}.rs"),
            use_decl("item", &["crate", next.as_str(), "item"], false, true),
        );
    }
    let target = f.add("crates/a/src/m12.rs", "item");
    f.calls.push(call(&caller, "item", &["m0"]));

    let (graph, evidence) = f.resolve_with_evidence();
    assert_eq!(
        edge_labels(&graph),
        vec![(
            "crates/a/src/caller.rs::caller".to_string(),
            "crates/a/src/m12.rs::item".to_string(),
        )],
        "a 12-hop chain must resolve; cycles are stopped by the visited set"
    );
    assert_eq!(evidence[0].decision, Decision::Edge);
    assert_eq!(evidence[0].to.as_deref(), Some(target.as_str()));
}

#[test]
fn cyclic_reexports_terminate_without_an_edge() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    f.decl(
        "crates/a/src/one.rs",
        use_decl("item", &["crate", "two", "item"], false, true),
    );
    f.decl(
        "crates/a/src/two.rs",
        use_decl("item", &["crate", "one", "item"], false, true),
    );
    f.calls.push(call(&caller, "item", &["one"]));

    let (graph, _) = f.resolve_with_evidence();
    assert!(
        edge_labels(&graph).is_empty(),
        "a re-export cycle must terminate conservatively"
    );
}

#[test]
fn annotated_receiver_beats_a_unique_bare_name() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    let foo_run = f.add_method("crates/a/src/foo.rs", "run", "Foo");
    f.add_method("crates/a/src/bar.rs", "run", "Bar");
    f.bind(
        "crates/a/src/caller.rs::caller",
        "x",
        "Foo",
        TypeSource::Annotation,
    );
    f.calls.push(typed_field_call(&caller, "run", "x"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert_eq!(
        edge_labels(&graph),
        vec![(
            "crates/a/src/caller.rs::caller".to_string(),
            "crates/a/src/foo.rs::run".to_string(),
        )]
    );
    let record = &evidence[0];
    assert_eq!(record.decision, Decision::Edge);
    assert_eq!(record.resolution, Resolution::Inferred);
    assert_eq!(record.receiver.as_deref(), Some("x"));
    assert_eq!(record.receiver_type.as_deref(), Some("Foo"));
    assert_eq!(record.receiver_source.as_deref(), Some("annotation"));
    assert_eq!(record.to.as_deref(), Some(foo_run.as_str()));
    assert!(record
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::ReceiverAnnotation));
    assert!(!record
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareName));
}

#[test]
fn constructor_path_anchors_the_receiver_without_a_bare_name_guess() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    let foo_run = f.add_method("crates/a/src/foo.rs", "run", "Foo");
    f.add_method("crates/a/src/bar.rs", "run", "Bar");
    // The type name is written in `let g = Foo::new()`; no annotation exists.
    f.bind(
        "crates/a/src/caller.rs::caller",
        "g",
        "Foo",
        TypeSource::Constructor,
    );
    f.calls.push(typed_field_call(&caller, "run", "g"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert_eq!(
        edge_labels(&graph),
        vec![(
            "crates/a/src/caller.rs::caller".to_string(),
            "crates/a/src/foo.rs::run".to_string(),
        )]
    );
    let record = &evidence[0];
    assert_eq!(record.resolution, Resolution::Inferred);
    assert_eq!(record.receiver_source.as_deref(), Some("constructor"));
    assert_eq!(record.receiver_type.as_deref(), Some("Foo"));
    assert_eq!(record.to.as_deref(), Some(foo_run.as_str()));
    assert!(record
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::ReceiverConstructor));
    assert!(!record
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareName));
}

#[test]
fn some_pattern_uses_the_written_option_inner_type() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    let enclosing_run = f.add_method("crates/a/src/enclosing.rs", "run", "Enclosing");
    f.add_method("crates/a/src/other.rs", "run", "Other");
    // `match opt { Some(enc) => enc.run(), ... }` with `opt: Option<&Enclosing>`.
    f.option_pattern("crates/a/src/caller.rs::caller", "opt", "Enclosing", "enc");
    f.calls.push(typed_field_call(&caller, "run", "enc"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert_eq!(
        edge_labels(&graph),
        vec![(
            "crates/a/src/caller.rs::caller".to_string(),
            "crates/a/src/enclosing.rs::run".to_string(),
        )]
    );
    let record = &evidence[0];
    assert_eq!(record.resolution, Resolution::Inferred);
    assert_eq!(record.receiver_source.as_deref(), Some("option_pattern"));
    assert_eq!(record.receiver_type.as_deref(), Some("Enclosing"));
    assert_eq!(record.to.as_deref(), Some(enclosing_run.as_str()));
    assert!(record
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::ReceiverOptionPattern));
    assert!(!record
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareName));
}

fn return_type_fixture(decoy: bool) -> Fixture {
    let mut f = Fixture::new();
    f.add("crates/a/src/caller.rs", "caller");
    f.add("crates/a/src/builder.rs", "build");
    f.add_method("crates/a/src/widget.rs", "halt", "Widget");
    f.return_fact("crates/a/src/builder.rs::build", "build", "Widget");
    if decoy {
        // A second written return type for the same bare name breaks the
        // uniqueness proxy. The local becomes untyped instead of guessing.
        f.add("crates/a/src/decoy.rs", "build_decoy");
        f.return_fact("crates/a/src/decoy.rs::build_decoy", "build", "Other");
        f.add_method("crates/a/src/other.rs", "halt", "Other");
    }
    f.return_binding("crates/a/src/caller.rs::caller", "w", "build");
    let caller = f.ids.get("crates/a/src/caller.rs::caller").unwrap().clone();
    f.calls.push(typed_field_call(&caller, "halt", "w"));
    f
}

#[test]
fn method_return_chain_resolves_through_written_owner_type() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    f.add_method("crates/a/src/builder.rs", "new", "Builder");
    f.add_method("crates/a/src/builder.rs", "set", "Builder");
    f.add_method("crates/a/src/builder.rs", "build", "Builder");
    f.add_method("crates/a/src/output.rs", "finish", "Output");
    f.function_returns.push(FunctionReturn {
        unit_id: f.ids["crates/a/src/builder.rs::new"].clone(),
        name: "new".to_string(),
        owner_type: Some("Builder".to_string()),
        type_name: "Builder".to_string(),
        wrapper: None,
    });
    f.function_returns.push(FunctionReturn {
        unit_id: f.ids["crates/a/src/builder.rs::set"].clone(),
        name: "set".to_string(),
        owner_type: Some("Builder".to_string()),
        type_name: "Builder".to_string(),
        wrapper: None,
    });
    f.function_returns.push(FunctionReturn {
        unit_id: f.ids["crates/a/src/builder.rs::build"].clone(),
        name: "build".to_string(),
        owner_type: Some("Builder".to_string()),
        type_name: "Output".to_string(),
        wrapper: None,
    });
    f.calls.push(typed_field_call(
        &caller,
        "finish",
        "Builder::new().set().build()",
    ));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert_eq!(
        edge_labels(&graph),
        vec![(
            "crates/a/src/caller.rs::caller".to_string(),
            "crates/a/src/output.rs::finish".to_string()
        )]
    );
    assert_eq!(evidence[0].decision, Decision::Edge);
    assert_eq!(evidence[0].resolution, Resolution::Inferred);
    assert_eq!(evidence[0].receiver_source.as_deref(), Some("return_type"));
    assert_eq!(evidence[0].fact_link, FactLink::UniqueName);
}

#[test]
fn unique_return_type_is_labeled_as_a_name_proxy() {
    let (graph, evidence) = return_type_fixture(false).resolve_typed_with_evidence();
    assert_eq!(
        edge_labels(&graph),
        vec![(
            "crates/a/src/caller.rs::caller".to_string(),
            "crates/a/src/widget.rs::halt".to_string(),
        )]
    );
    assert_eq!(evidence[0].resolution, Resolution::Inferred);
    assert_eq!(evidence[0].receiver_source.as_deref(), Some("return_type"));
    assert_eq!(evidence[0].fact_link, FactLink::UniqueName);
    assert!(evidence[0]
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::ReceiverReturnType));
}

#[test]
fn decoy_return_type_withdraws_the_edge_instead_of_guessing() {
    let (graph, evidence) = return_type_fixture(true).resolve_typed_with_evidence();
    assert!(
        edge_labels(&graph).is_empty(),
        "a second written return type must withdraw the proxy edge"
    );
    // With the proxy withdrawn, the untyped receiver is left to the bare-name
    // tier, which sees two `halt` methods and stays ambiguous. Either way no
    // edge is inserted; the important invariant is the withdrawal.
    assert_eq!(evidence[0].decision, Decision::Ambiguous);
    assert_eq!(evidence[0].resolution, Resolution::Heuristic);
    assert_eq!(evidence[0].fact_link, FactLink::None);
    assert!(evidence[0].receiver_type.is_none());
    assert!(!evidence[0]
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::ReceiverReturnType));
    assert!(!evidence[0].lookups.iter().any(|lookup| matches!(
        lookup.tier,
        LookupTier::ReceiverReturnType | LookupTier::ReceiverAnnotation
    )));
    assert!(evidence[0]
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareName));
    assert!(!evidence[0].edge_added);
}

#[test]
fn known_receiver_never_falls_back_to_a_bare_name() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    // A free `run` exists, but the typed receiver says `Foo` and Foo has none.
    f.add("crates/a/src/decoy.rs", "run");
    f.add_method("crates/a/src/bar.rs", "run", "Bar");
    f.bind(
        "crates/a/src/caller.rs::caller",
        "x",
        "Foo",
        TypeSource::ImplSelf,
    );
    f.calls.push(typed_field_call(&caller, "run", "x"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert!(
        edge_labels(&graph).is_empty(),
        "no typed match means no guess"
    );
    assert_eq!(evidence[0].decision, Decision::NoCandidates);
    assert_eq!(evidence[0].resolution, Resolution::Inferred);
    assert_eq!(evidence[0].receiver_source.as_deref(), Some("impl_self"));
    assert!(!evidence[0]
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareName));
}

#[test]
fn struct_field_chain_uses_the_last_field_type() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    f.add_method("crates/a/src/engine.rs", "run", "Engine");
    f.bind(
        &"crates/a/src/caller.rs::caller",
        "cfg",
        "Config",
        TypeSource::Parameter,
    );
    f.field("Config", "engine", "Engine");
    f.calls.push(typed_field_call(&caller, "run", "cfg.engine"));

    let (_, evidence) = f.resolve_typed_with_evidence();
    assert_eq!(evidence[0].decision, Decision::Edge);
    assert_eq!(evidence[0].receiver.as_deref(), Some("cfg.engine"));
    assert_eq!(evidence[0].receiver_type.as_deref(), Some("Engine"));
    assert_eq!(evidence[0].receiver_source.as_deref(), Some("struct_field"));
    assert!(evidence[0]
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::ReceiverStructField));
}

#[test]
fn impl_receiver_resolves_self_calls_by_type() {
    let mut f = Fixture::new();
    let caller = f.add_method("crates/a/src/engine.rs", "run", "Engine");
    f.add_method("crates/a/src/engine.rs", "stop", "Engine");
    f.add_method("crates/a/src/other.rs", "stop", "Other");
    f.receiver_scope("crates/a/src/engine.rs::run", "Engine");
    f.calls.push(typed_field_call(&caller, "stop", "self"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert_eq!(
        edge_labels(&graph),
        vec![(
            "crates/a/src/engine.rs::run".to_string(),
            "crates/a/src/engine.rs::stop".to_string(),
        )]
    );
    assert_eq!(evidence[0].resolution, Resolution::Inferred);
    assert_eq!(evidence[0].receiver_source.as_deref(), Some("impl_self"));
    assert!(evidence[0]
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::ReceiverImplSelf));
}

#[test]
fn unknown_receiver_keeps_the_labeled_heuristic() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    f.add("crates/a/src/run.rs", "run");
    f.calls.push(field_call(&caller, "run"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert_eq!(edge_labels(&graph).len(), 1);
    assert_eq!(evidence[0].decision, Decision::Edge);
    assert_eq!(evidence[0].resolution, Resolution::Heuristic);
    assert!(evidence[0]
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareName));
}

#[test]
fn complex_receiver_with_no_type_never_binds_by_bare_name() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    // Decoys with the same bare names. The installed `lore` really had these,
    // and `iter().collect()` was being attributed to the local `collect`.
    f.add("crates/a/src/util.rs", "collect");
    f.add("crates/a/src/util.rs", "run");
    f.calls
        .push(typed_field_call(&caller, "collect", "LORE_LOGO.lines()"));
    f.calls.push(typed_field_call(&caller, "run", "graph"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert_eq!(
        edge_labels(&graph).len(),
        1,
        "only the plain-name receiver may produce a bare-name edge"
    );

    let refused = evidence
        .iter()
        .find(|item| item.callee == "collect")
        .expect("refused evidence");
    assert_eq!(refused.decision, Decision::NoCandidates);
    assert_eq!(refused.resolution, Resolution::Refused);
    assert!(refused.to.is_none());
    assert!(!refused.edge_added);
    assert!(refused
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareNameRefused));
    assert!(!refused
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareName));

    let guess = evidence
        .iter()
        .find(|item| item.callee == "run")
        .expect("heuristic evidence");
    assert_eq!(guess.decision, Decision::Edge);
    assert_eq!(guess.resolution, Resolution::Heuristic);
}

#[test]
fn std_collection_names_do_not_bind_by_bare_name() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/caller.rs", "caller");
    // Decoys with the exact names of a ubiquitous std method and of a real
    // project method. Only the latter may produce a heuristic edge.
    f.add_method("crates/a/src/util.rs", "len", "Counter");
    f.add_method("crates/a/src/util.rs", "add_unit", "Graph");
    f.calls.push(typed_field_call(&caller, "len", "items"));
    f.calls.push(typed_field_call(&caller, "add_unit", "graph"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    let edges = edge_labels(&graph);
    assert_eq!(edges.len(), 1, "only add_unit may survive: {edges:?}");
    assert!(edges[0].1.ends_with("add_unit"), "{edges:?}");

    let len = evidence
        .iter()
        .find(|item| item.callee == "len")
        .expect("len evidence");
    assert_eq!(len.decision, Decision::NoCandidates);
    assert_eq!(len.resolution, Resolution::Refused);
    assert!(!len.edge_added);
    assert!(len
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldStdNameRefused));
    assert!(!len
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::FieldBareName));

    let add = evidence
        .iter()
        .find(|item| item.callee == "add_unit")
        .expect("add_unit evidence");
    assert_eq!(add.resolution, Resolution::Heuristic);
    assert!(add.edge_added);
}

#[test]
fn evidence_records_the_exact_decision_and_its_lookup_tier() {
    let (graph, evidence) = two_crate_fixture().resolve_with_evidence();
    let find = |from: &str| {
        evidence
            .iter()
            .find(|item| label_of(&graph, &item.from) == from)
            .unwrap_or_else(|| panic!("no evidence for {from}"))
    };

    let cross = find("crates/a/src/cross.rs::cross");
    assert_eq!(cross.decision, Decision::Edge);
    assert!(cross.edge_added);
    assert_eq!(
        cross.to.as_deref().map(|id| label_of(&graph, id)),
        Some("crates/b/src/components.rs::render".to_string())
    );
    assert_eq!(cross.caller_crate.as_deref(), Some("a"));
    assert_eq!(cross.target_crate.as_deref(), Some("b"));
    assert!(cross
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::WrittenPath && lookup.matched));

    let local = find("crates/a/src/local.rs::local_alias");
    assert_eq!(local.decision, Decision::Edge);
    assert!(local.lookups.iter().any(|lookup| {
        matches!(
            lookup.tier,
            LookupTier::UseAliasPath | LookupTier::CrateRoot
        ) && lookup.matched
    }));

    let facade = find("crates/a/src/facade.rs::facade");
    assert_eq!(facade.decision, Decision::Edge);
    assert!(facade
        .lookups
        .iter()
        .any(|lookup| lookup.tier == LookupTier::ReexportNamed && lookup.matched));

    assert_eq!(
        find("crates/a/src/ghost.rs::ghost").decision,
        Decision::NoCandidates,
        "a private `use` must be recorded as an explicit non-decision"
    );
    assert_eq!(
        find("crates/a/src/ambiguous.rs::ambiguous").decision,
        Decision::Ambiguous,
        "two candidates must be recorded as ambiguity, not as an edge"
    );
}

#[test]
fn field_calls_are_marked_heuristic_and_named_calls_exact() {
    let mut f = Fixture::new();
    let caller = f.add("crates/a/src/main.rs", "caller");
    f.add("crates/a/src/util.rs", "unique_helper");
    f.calls.push(call(&caller, "unique_helper", &[]));
    f.calls.push(field_call(&caller, "unique_helper"));

    let (_, evidence) = f.resolve_with_evidence();
    let named = evidence
        .iter()
        .find(|item| !item.is_field_call)
        .expect("named call evidence");
    let field = evidence
        .iter()
        .find(|item| item.is_field_call)
        .expect("field call evidence");
    assert_eq!(named.resolution, Resolution::Exact);
    assert_eq!(field.resolution, Resolution::Heuristic);
    assert_eq!(named.decision, Decision::Edge);
    assert_eq!(field.decision, Decision::Edge);
    assert_eq!(named.to, field.to, "both routes must reach the same unit");
}

#[test]
fn a_closure_parameter_selects_its_own_method_without_rebinding_the_outer_local() {
    let mut f = Fixture::new();
    let caller = f.add("src/main.rs", "caller");
    let _outer_halt = f.add_method("src/outer.rs", "halt", "Outer");
    let inner_halt = f.add_method("src/inner.rs", "halt", "Inner");
    f.receiver_scope("src/outer.rs::halt", "Outer");
    f.receiver_scope("src/inner.rs::halt", "Inner");

    let closure = SourceScope { start: 20, end: 80 };
    f.bindings.push(LocalBinding {
        caller_id: caller.clone(),
        name: "unit".to_string(),
        type_name: "Outer".to_string(),
        source: TypeSource::Parameter,
        scope: None,
        decl_start: None,
    });
    f.bindings.push(LocalBinding {
        caller_id: caller.clone(),
        name: "unit".to_string(),
        type_name: "Inner".to_string(),
        source: TypeSource::Parameter,
        scope: Some(closure),
        decl_start: None,
    });
    f.calls.push(typed_field_call(&caller, "halt", "unit"));
    f.calls.push(UnresolvedCall {
        callee_name: "halt".to_string(),
        qualifiers: Vec::new(),
        is_field_call: true,
        caller_id: caller.clone(),
        receiver: Some("unit".to_string()),
        scope: Some(SourceScope { start: 40, end: 50 }),
        source_span: None,
        scheduled: false,
    });

    let (graph, evidence) = f.resolve_typed_with_evidence();
    let labels = edge_labels(&graph);
    assert!(labels.contains(&(
        "src/main.rs::caller".to_string(),
        "src/outer.rs::halt".to_string()
    )));
    assert!(labels.contains(&(
        "src/main.rs::caller".to_string(),
        "src/inner.rs::halt".to_string()
    )));
    let inner = evidence
        .iter()
        .find(|item| item.to.as_deref() == Some(inner_halt.as_str()))
        .expect("inner closure edge evidence");
    assert_eq!(inner.resolution, Resolution::Inferred);
    assert_eq!(inner.receiver_type.as_deref(), Some("Inner"));
    assert_eq!(inner.receiver_source.as_deref(), Some("parameter"));
}

#[test]
fn proxy_suggestion_is_recorded_but_never_becomes_an_edge() {
    let mut f = Fixture::new();
    let caller = f.add("src/main.rs", "caller");
    let target = f.add_method("src/cfg.rs", "halt", "Config");
    f.receiver_scope("src/cfg.rs::halt", "Config");
    // A second method on the same written owner makes the bare name ambiguous
    // (no edge) while the owner is still a unique proxy.
    f.add_method("src/other.rs", "halt", "Config");
    f.receiver_scope("src/other.rs::halt", "Config");
    f.calls.push(typed_field_call(&caller, "halt", "x"));

    let (graph, evidence) = f.resolve_typed_with_evidence();
    assert!(edge_labels(&graph).is_empty(), "a proxy is not an edge");
    let record = &evidence[0];
    assert_eq!(record.decision, Decision::Ambiguous);
    assert_eq!(record.resolution, Resolution::Heuristic);
    assert_eq!(record.proxy_candidates.len(), 2);
    assert_eq!(record.proxy_candidates[0].owner_type, "Config");
    assert!(record.proxy_candidates.iter().all(|p| p.method == "halt"));
    assert!(record
        .proxy_candidates
        .iter()
        .any(|p| p.target == target.as_str()));
}

#[test]
fn std_name_refusal_does_not_offer_a_false_proxy() {
    let mut f = Fixture::new();
    let caller = f.add("src/main.rs", "caller");
    f.add_method("src/cfg.rs", "is_empty", "Config");
    f.receiver_scope("src/cfg.rs::is_empty", "Config");
    f.add_method("src/cfg.rs", "push", "Config");
    f.receiver_scope("src/cfg.rs::push", "Config");
    f.calls.push(typed_field_call(&caller, "is_empty", "x"));
    f.calls.push(typed_field_call(&caller, "push", "x"));

    let (_, evidence) = f.resolve_typed_with_evidence();
    for record in &evidence {
        assert_eq!(record.resolution, Resolution::Refused);
        assert!(
            record.proxy_candidates.is_empty(),
            "a unique local `{}` is not evidence for an untyped receiver",
            record.callee
        );
    }
}

#[test]
fn every_emitted_edge_has_matching_edge_evidence() {
    let (graph, evidence) = two_crate_fixture().resolve_with_evidence();
    let emitted: Vec<(String, String)> = edge_labels(&graph);
    let mut explained: Vec<(String, String)> = evidence
        .iter()
        .filter(|item| item.decision == Decision::Edge && item.edge_added)
        .map(|item| {
            (
                label_of(&graph, &item.from),
                item.to
                    .as_deref()
                    .map(|id| label_of(&graph, id))
                    .unwrap_or_default(),
            )
        })
        .collect();
    explained.sort();
    assert_eq!(emitted, explained);
}
