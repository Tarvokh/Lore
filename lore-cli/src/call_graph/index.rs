//! Indices built once per scan from all parsed units.

use std::collections::{HashMap, HashSet};

use lore_ir::{ArchitectureGraph, UnitId, UnitKind};
use lore_parser::UnitScope;

use super::identity::{file_module_segments, CrateMap};
use super::keys::{crate_keys, scope_keys, scope_segments};

/// Indices used to resolve calls. Every lookup yields a *set* of candidate
/// unit ids; an edge is emitted only when that set has exactly one element.
#[derive(Default)]
pub(crate) struct CallIndex {
    pub(crate) bare: HashMap<String, Vec<UnitId>>,
    pub(crate) scoped: HashMap<String, Vec<UnitId>>,
    /// Only `Type::method` keys from written receiver facts. A free function
    /// in a module named `Type` must never satisfy a typed `x.method()` call.
    pub(crate) methods: HashMap<String, Vec<UnitId>>,
    /// Crate names observed in the indexed files. Used to recognise an
    /// explicit foreign-crate prefix before the caller-crate tier wins.
    pub(crate) crates: HashSet<String>,
    /// Type names (`Struct`/`Enum`/`Trait`) declared in 2+ distinct units
    /// across the workspace. A bare receiver type name in this set cannot be
    /// matched across files without path disambiguation.
    pub(crate) ambiguous_types: HashSet<String>,
}

pub(crate) fn index_push(index: &mut HashMap<String, Vec<UnitId>>, key: String, id: &UnitId) {
    let entry = index.entry(key).or_default();
    if !entry.contains(id) {
        entry.push(id.clone());
    }
}

pub(crate) fn build_call_index(
    graph: &ArchitectureGraph,
    unit_scopes: &[UnitScope],
    crate_map: &CrateMap,
) -> CallIndex {
    let scopes: HashMap<&UnitId, &str> = unit_scopes
        .iter()
        .map(|s| (&s.unit_id, s.scope.as_str()))
        .collect();
    let receivers: HashMap<&UnitId, &str> = unit_scopes
        .iter()
        .filter_map(|s| {
            s.receiver_scope
                .as_deref()
                .map(|receiver| (&s.unit_id, receiver))
        })
        .collect();
    let mut index = CallIndex::default();
    let mut seen_types: HashSet<String> = HashSet::new();
    for unit in graph.units() {
        if matches!(
            unit.kind,
            UnitKind::Struct | UnitKind::Enum | UnitKind::Trait
        ) && !unit.file_path.ends_with(".go")
            && !seen_types.insert(unit.name.clone())
        {
            index.ambiguous_types.insert(unit.name.clone());
        }
        if !matches!(unit.kind, UnitKind::Function | UnitKind::Method) {
            continue;
        }
        if unit.kind == UnitKind::Function {
            index_push(&mut index.bare, unit.name.clone(), &unit.id);
        }
        let is_go = unit.file_path.ends_with(".go");
        if !is_go || unit.kind == UnitKind::Function {
            if let Some(scope) = scopes.get(&unit.id) {
                if !scope.is_empty() {
                    for key in scope_keys(scope, &unit.name) {
                        index_push(&mut index.scoped, key, &unit.id);
                    }
                }
            }
        }
        // Trait-impl methods have a `Type::Trait` identity scope, but Rust
        // callers may write `Type::method()` when the trait is in scope. The
        // receiver type is exported separately by the parser, so add that
        // canonical key here. Ambiguous cases still resolve to zero candidates.
        if unit.kind == UnitKind::Method && !is_go {
            if let Some(receiver) = receivers.get(&unit.id) {
                index_push(
                    &mut index.scoped,
                    format!("{}::{}", receiver, unit.name),
                    &unit.id,
                );
            }
        }
        // A typed `x.method()` may only resolve through a written `impl`
        // receiver. Keep that key set separate from `scoped`: a free function
        // in a module named like the type must never satisfy a field call.
        if unit.kind == UnitKind::Method {
            if let Some(crate_name) = crate_map.crate_of_file(&unit.file_path) {
                index.crates.insert(crate_name.clone());
            }
            if let Some(scope) = scopes.get(&unit.id) {
                for key in scope_keys(scope, &unit.name) {
                    index_push(&mut index.methods, key, &unit.id);
                }
            }
            if let Some(receiver) = receivers.get(&unit.id) {
                index_push(
                    &mut index.methods,
                    format!("{}::{}", receiver, unit.name),
                    &unit.id,
                );
            }
        }
        // `mod locale;` has no inline body for the parser to see. Derive the
        // module path from the file so `locale::resolve()` can find a free
        // function in `src/locale.rs`. Methods keep only their type scope:
        // file modules are not valid receivers for method calls.
        if unit.kind == UnitKind::Function {
            let file_segments = file_module_segments(&unit.file_path, crate_map);
            if !file_segments.is_empty() {
                for key in scope_keys(&file_segments.join("::"), &unit.name) {
                    index_push(&mut index.scoped, key, &unit.id);
                }
            }
            let crate_names = crate_map.crate_names_of_file(&unit.file_path);
            if !crate_names.is_empty() {
                // Inline `mod` scopes live in the parser record; file modules
                // live in the path. Combining both gives crate-qualified keys
                // for either form without changing the unit identity.
                let mut qualified = file_segments.clone();
                if let Some(scope) = scopes.get(&unit.id) {
                    if !scope.is_empty() {
                        qualified.extend(scope_segments(scope));
                    }
                }
                for crate_name in crate_names {
                    index.crates.insert(crate_name.clone());
                    for key in crate_keys(&crate_name, &qualified, &unit.name) {
                        index_push(&mut index.scoped, key, &unit.id);
                    }
                }
            }
        }
    }
    index
}

pub(crate) fn caller_files(graph: &ArchitectureGraph) -> HashMap<UnitId, String> {
    graph
        .units()
        .filter(|u| matches!(u.kind, UnitKind::Function | UnitKind::Method))
        .map(|u| (u.id.clone(), u.file_path.clone()))
        .collect()
}
