//! Go-specific call resolution helpers (same-package scoping, verified
//! cross-package qualified receivers, struct embedding promotion, and
//! cross-package return-binding injection).

use std::collections::HashMap;

use lore_ir::UnitId;
use lore_parser::{FunctionReturn, LocalBinding, ReturnBinding, SourceScope, UseDecl};

use crate::call_graph::identity::{file_module_segments, CrateMap};
use crate::call_graph::index::CallIndex;
use crate::call_graph::types::TypeEnv;

/// Filter Go candidate IDs to the caller's own directory and Go package name.
pub(crate) fn filter_go_same_package<'a>(
    caller_file: &str,
    files: &HashMap<UnitId, String>,
    go_package_names: &HashMap<String, String>,
    ids: impl IntoIterator<Item = &'a UnitId>,
) -> Vec<UnitId> {
    let caller_dir = caller_file.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let caller_pkg = go_package_names.get(caller_file);
    ids.into_iter()
        .filter(|id| {
            let Some(cf) = files.get(*id) else {
                return false;
            };
            if !cf.ends_with(".go") {
                return false;
            }
            let cand_dir = cf.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            if cand_dir != caller_dir {
                return false;
            }
            match (caller_pkg, go_package_names.get(cf)) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
        })
        .cloned()
        .collect()
}

/// Filter Go method candidates to those residing in one of the caller's
/// explicitly imported Go package paths for `pkg_alias`.
pub(crate) fn filter_go_imported_package(
    caller_id: &UnitId,
    pkg_alias: &str,
    ids: &[UnitId],
    aliases_by_caller: &HashMap<UnitId, Vec<(UseDecl, Option<SourceScope>)>>,
    files: &HashMap<UnitId, String>,
    crate_map: &CrateMap,
) -> Vec<UnitId> {
    let imported_paths: Vec<String> = aliases_by_caller
        .get(caller_id)
        .map(|decls| {
            decls
                .iter()
                .filter(|(d, _)| d.alias == pkg_alias)
                .map(|(d, _)| d.path.join("/"))
                .collect()
        })
        .unwrap_or_default();
    if imported_paths.is_empty() {
        return Vec::new();
    }
    ids.iter()
        .filter(|id| {
            let Some(tf) = files.get(*id) else {
                return false;
            };
            if !tf.ends_with(".go") {
                return false;
            }
            let Some(module) = crate_map.crate_of_file(tf) else {
                return false;
            };
            let segs = file_module_segments(tf, crate_map);
            let mod_path = module.replace("::", "/");
            let target_import = if segs.is_empty() {
                mod_path
            } else {
                format!("{mod_path}/{}", segs.join("/"))
            };
            imported_paths.iter().any(|p| p == &target_import)
        })
        .cloned()
        .collect()
}

/// Promote Go embedded struct methods layer-by-layer (shallowest embedding wins).
/// Returns all unique hits at the first non-empty depth so >1 hit at the same
/// depth is classified as `ambiguous` with zero invented edges.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_go_embedded_method(
    caller_id: &UnitId,
    caller_file: &str,
    owner_type: &str,
    callee_name: &str,
    index: &CallIndex,
    types: &TypeEnv,
    aliases_by_caller: &HashMap<UnitId, Vec<(UseDecl, Option<SourceScope>)>>,
    files: &HashMap<UnitId, String>,
    go_package_names: &HashMap<String, String>,
    crate_map: &CrateMap,
) -> Vec<UnitId> {
    // Go selector rule: the shallowest field or method named `callee_name`
    // wins, and a field counts. A field on the receiver's own struct
    // (`Run func()`) therefore hides every promoted `Run` method.
    if types.has_field(owner_type, callee_name) {
        return Vec::new();
    }
    for layer in types.embedded_layers(owner_type) {
        // A same-named field at this depth makes the selector ambiguous or
        // binds it to the field; either way no promoted method is proven.
        if layer
            .iter()
            .any(|embedded| types.has_field(embedded, callee_name))
        {
            return Vec::new();
        }
        let mut layer_hits: Vec<UnitId> = Vec::new();
        for emb_ty in &layer {
            let (emb_pkg, emb_bare) = match emb_ty.rsplit_once('.') {
                Some((p, b)) => (Some(p), b),
                None => (None, emb_ty.as_str()),
            };
            let emb_key = format!("{emb_bare}::{callee_name}");
            let Some(ids) = index.methods.get(&emb_key) else {
                continue;
            };
            let matched = if let Some(pkg_alias) = emb_pkg {
                filter_go_imported_package(
                    caller_id,
                    pkg_alias,
                    ids,
                    aliases_by_caller,
                    files,
                    crate_map,
                )
            } else {
                filter_go_same_package(caller_file, files, go_package_names, ids.iter())
            };
            for id in matched {
                if !layer_hits.contains(&id) {
                    layer_hits.push(id);
                }
            }
        }
        if !layer_hits.is_empty() {
            return layer_hits;
        }
    }
    Vec::new()
}

/// Resolve Go package-qualified return bindings (`r := pkg.NewRouter()`)
/// against verified imports before TypeEnv construction, preserving the package
/// qualifier (`pkg.Mux`) so downstream method calls verify package membership.
pub(crate) fn inject_go_cross_package_return_bindings(
    local_bindings: &mut Vec<LocalBinding>,
    function_returns: &[FunctionReturn],
    return_bindings: &[ReturnBinding],
    use_decls: &HashMap<String, Vec<UseDecl>>,
    files: &HashMap<UnitId, String>,
    crate_map: &CrateMap,
) {
    let mut go_fn_ret_by_import: HashMap<(String, String), Vec<String>> = HashMap::new();
    for ret in function_returns {
        if ret.owner_type.is_some() || ret.wrapper.is_some() {
            continue;
        }
        let Some(tf) = files.get(&ret.unit_id) else {
            continue;
        };
        if !tf.ends_with(".go") {
            continue;
        }
        let Some(module) = crate_map.crate_of_file(tf) else {
            continue;
        };
        let segs = file_module_segments(tf, crate_map);
        let mod_path = module.replace("::", "/");
        let import_path = if segs.is_empty() {
            mod_path
        } else {
            format!("{mod_path}/{}", segs.join("/"))
        };
        let entry = go_fn_ret_by_import
            .entry((import_path, ret.name.clone()))
            .or_default();
        if !entry.contains(&ret.type_name) {
            entry.push(ret.type_name.clone());
        }
    }
    for rb in return_bindings {
        if rb.is_field_call || rb.qualifiers.len() != 1 {
            continue;
        }
        let Some(cf) = files.get(&rb.caller_id) else {
            continue;
        };
        if !cf.ends_with(".go") {
            continue;
        }
        let pkg_alias = &rb.qualifiers[0];
        let Some(decls) = use_decls.get(cf) else {
            continue;
        };
        let imported_paths: Vec<String> = decls
            .iter()
            .filter(|d| d.alias == *pkg_alias)
            .map(|d| d.path.join("/"))
            .collect();
        if imported_paths.len() != 1 {
            continue;
        }
        if let Some(types) =
            go_fn_ret_by_import.get(&(imported_paths[0].clone(), rb.callee.clone()))
        {
            if types.len() == 1 {
                let ret_ty = &types[0];
                let qualified_ty = if ret_ty.contains('.') {
                    ret_ty.clone()
                } else {
                    format!("{pkg_alias}.{ret_ty}")
                };
                local_bindings.push(LocalBinding {
                    caller_id: rb.caller_id.clone(),
                    name: rb.name.clone(),
                    type_name: qualified_ty,
                    source: lore_parser::TypeSource::ReturnType,
                    scope: rb.scope,
                    decl_start: rb.decl_start,
                });
            }
        }
    }
}
