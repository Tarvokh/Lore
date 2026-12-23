use super::*;

fn unit(path: &str, name: &str) -> UnitId {
    UnitId::from_stable_parts(lore_ir::UnitKind::Function, path, name)
}

fn binding(caller: &UnitId, name: &str, ty: &str, source: TypeSource) -> LocalBinding {
    LocalBinding {
        caller_id: caller.clone(),
        name: name.to_string(),
        type_name: ty.to_string(),
        source,
        scope: None,
        decl_start: None,
    }
}

#[test]
fn only_plain_names_are_trusted_for_bare_name_fallback() {
    for simple in ["x", " self ", "_value2", "Self"] {
        assert!(is_simple_receiver(simple), "{simple}");
    }
    for complex in [
        "cfg.inner",
        "arr.iter()",
        "display.trim()",
        "&value",
        "items[0]",
        "(1..3).map(f)",
        "LORE_LOGO\n.lines()",
    ] {
        assert!(!is_simple_receiver(complex), "{complex}");
    }
}

#[test]
fn std_collection_names_are_refused_without_a_type_fact() {
    // Representative names from every family in STD_COLLECTION_METHODS.
    for name in [
        "is_empty",
        "len",
        "get",
        "find",
        "push",
        "contains",
        "first",
        "last",
        "contains_key",
        "iter",
        "collect",
        "unwrap",
        "expect",
        "trim",
        "to_string",
        "capacity",
        "keys",
        "values",
        "map",
        "filter",
        "count",
        "sort",
        "clear",
    ] {
        assert!(needs_receiver_type(name), "{name}");
    }
    for name in ["add_unit", "set_language", "graph_hash", "finish"] {
        assert!(!needs_receiver_type(name), "{name}");
    }
    // The whole list must be self-consistent: no duplicates, no blanks.
    let mut seen = std::collections::BTreeSet::new();
    for name in STD_COLLECTION_METHODS {
        assert!(
            !name.is_empty() && !seen.contains(name),
            "duplicate/blank: {name}"
        );
        seen.insert(*name);
    }
}

#[test]
fn follows_annotated_locals_and_struct_fields() {
    let caller = unit("src/a.rs", "caller");
    let env = TypeEnv::new(
        TypeFacts {
            bindings: vec![binding(&caller, "cfg", "Config", TypeSource::Annotation)],
            fields: vec![FieldType {
                owner_type: "Config".to_string(),
                field: "inner".to_string(),
                type_name: "Engine".to_string(),
                generic_param: false,
                generic_index: None,
            }],
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
        },
        &[],
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        env.receiver(&caller, "cfg.inner", None),
        Some(ReceiverType {
            type_name: "Engine".to_string(),
            source: TypeSource::StructField,
        })
    );
    assert_eq!(env.receiver(&caller, "missing", None), None);
}

#[test]
fn conflicting_types_are_unknown_not_a_guess() {
    let caller = unit("src/a.rs", "caller");
    let env = TypeEnv::new(
        TypeFacts {
            bindings: vec![
                binding(&caller, "x", "A", TypeSource::Annotation),
                binding(&caller, "x", "B", TypeSource::Parameter),
            ],
            fields: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
        },
        &[],
        &std::collections::HashSet::new(),
    );
    assert_eq!(env.receiver(&caller, "x", None), None);
}

#[test]
fn self_and_self_type_use_the_impl_receiver() {
    let caller = unit("src/a.rs", "run");
    let scope = UnitScope {
        unit_id: caller.clone(),
        scope: "Engine".to_string(),
        receiver_scope: Some("Engine".to_string()),
    };
    let env = TypeEnv::new(
        TypeFacts {
            bindings: vec![binding(&caller, "self", "Engine", TypeSource::ImplSelf)],
            fields: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
        },
        &[scope],
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        env.receiver(&caller, "self", None)
            .map(|value| value.type_name),
        Some("Engine".to_string())
    );
    assert_eq!(
        env.receiver(&caller, "Self", None)
            .map(|value| value.type_name),
        Some("Engine".to_string())
    );
}

fn written_return(name: &str, ty: &str) -> FunctionReturn {
    FunctionReturn {
        unit_id: unit("src/a.rs", name),
        name: name.to_string(),
        owner_type: None,
        type_name: ty.to_string(),
        wrapper: None,
    }
}

#[test]
fn written_return_type_binds_a_bare_call_local() {
    let caller = unit("src/a.rs", "caller");
    let env = TypeEnv::new(
        TypeFacts {
            bindings: Vec::new(),
            fields: Vec::new(),
            function_returns: vec![written_return("load", "Store")],
            return_bindings: vec![ReturnBinding {
                caller_id: caller.clone(),
                name: "s".to_string(),
                callee: "load".to_string(),
                qualifiers: Vec::new(),
                is_field_call: false,
                receiver: None,
                proven_try_unwrap: false,
                scope: None,
                decl_start: None,
            }],
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
        },
        &[],
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        env.receiver(&caller, "s", None),
        Some(ReceiverType {
            type_name: "Store".to_string(),
            source: TypeSource::ReturnType,
        })
    );
}

#[test]
fn clone_alias_copies_a_written_source_type() {
    let caller = unit("src/a.rs", "caller");
    let env = TypeEnv::new(
        TypeFacts {
            bindings: vec![
                binding(&caller, "a", "Store", TypeSource::Annotation),
                binding(&caller, "b", "a", TypeSource::Alias),
            ],
            fields: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
        },
        &[],
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        env.receiver(&caller, "b", None),
        Some(ReceiverType {
            type_name: "Store".to_string(),
            source: TypeSource::Alias,
        })
    );
}

#[test]
fn closure_binding_is_visible_only_inside_its_closure() {
    let caller = unit("src/a.rs", "caller");
    let closure = SourceScope { start: 20, end: 80 };
    let call_inside = SourceScope { start: 40, end: 50 };
    let mut scoped = binding(&caller, "unit", "Inner", TypeSource::Parameter);
    scoped.scope = Some(closure);
    let env = TypeEnv::new(
        TypeFacts {
            bindings: vec![
                binding(&caller, "unit", "Outer", TypeSource::Parameter),
                scoped,
            ],
            fields: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
        },
        &[],
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        env.receiver(&caller, "unit", Some(call_inside))
            .map(|fact| fact.type_name),
        Some("Inner".to_string())
    );
    assert_eq!(
        env.receiver(&caller, "unit", None)
            .map(|fact| fact.type_name),
        Some("Outer".to_string())
    );
    let outside = SourceScope {
        start: 90,
        end: 100,
    };
    assert_eq!(
        env.receiver(&caller, "unit", Some(outside))
            .map(|fact| fact.type_name),
        Some("Outer".to_string())
    );
}

#[test]
fn conflicting_closure_types_are_unknown_and_do_not_withdraw_the_outer_fact() {
    let caller = unit("src/a.rs", "caller");
    let closure = SourceScope { start: 20, end: 80 };
    let first = {
        let mut b = binding(&caller, "x", "A", TypeSource::Parameter);
        b.scope = Some(closure);
        b
    };
    let second = {
        let mut b = binding(&caller, "x", "B", TypeSource::Parameter);
        b.scope = Some(closure);
        b
    };
    let env = TypeEnv::new(
        TypeFacts {
            bindings: vec![
                binding(&caller, "x", "Outer", TypeSource::Parameter),
                first,
                second,
            ],
            fields: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
        },
        &[],
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        env.receiver(&caller, "x", Some(SourceScope { start: 40, end: 50 })),
        None,
        "two different written types in one closure must stay unknown"
    );
    assert_eq!(
        env.receiver(&caller, "x", None).map(|fact| fact.type_name),
        Some("Outer".to_string())
    );
}

#[test]
fn some_pattern_uses_the_written_option_inner_type() {
    let caller = unit("src/a.rs", "caller");
    let env = TypeEnv::new(
        TypeFacts {
            bindings: Vec::new(),
            fields: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: vec![OptionType {
                caller_id: caller.clone(),
                local_name: "enc".to_string(),
                type_name: "Enclosing".to_string(),
                wrapper: lore_parser::ReturnWrapper::Option,
                scope: None,
                decl_start: None,
            }],
            pattern_bindings: vec![PatternBinding {
                caller_id: caller.clone(),
                name: "inner".to_string(),
                source: "enc".to_string(),
                wrapper: lore_parser::ReturnWrapper::Option,
                variant: None,
                variant_index: 0,
                scope: None,
                decl_start: None,
            }],
        },
        &[],
        &std::collections::HashSet::new(),
    );
    assert_eq!(
        env.receiver(&caller, "inner", None),
        Some(ReceiverType {
            type_name: "Enclosing".to_string(),
            source: TypeSource::OptionPattern,
        })
    );
    assert_eq!(env.receiver(&caller, "enc", None), None);
}

#[test]
fn two_different_written_return_types_are_unknown() {
    let caller = unit("src/a.rs", "caller");
    let env = TypeEnv::new(
        TypeFacts {
            bindings: Vec::new(),
            fields: Vec::new(),
            function_returns: vec![
                written_return("load", "Store"),
                written_return("load", "Other"),
            ],
            return_bindings: vec![ReturnBinding {
                caller_id: caller.clone(),
                name: "s".to_string(),
                callee: "load".to_string(),
                qualifiers: Vec::new(),
                is_field_call: false,
                receiver: None,
                proven_try_unwrap: false,
                scope: None,
                decl_start: None,
            }],
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
        },
        &[],
        &std::collections::HashSet::new(),
    );
    assert_eq!(env.receiver(&caller, "s", None), None);
}
