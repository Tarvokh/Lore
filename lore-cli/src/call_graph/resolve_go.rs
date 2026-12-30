//! Go-specific call resolution helpers (same-package scoping, verified
//! cross-package qualified receivers, struct embedding promotion, and
//! cross-package return-binding injection).

use std::collections::HashMap;

use lore_ir::UnitId;
use lore_parser::{FieldType, FunctionReturn, LocalBinding, ReturnBinding, SourceScope, UseDecl};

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

/// Marks a Go type written through an import of a package outside the
/// workspace, resolved in the file that wrote it: `@<import path>.<Type>`.
/// The alias (`flag` for `github.com/spf13/pflag`) means nothing in another
/// file, so a method on such a value names its library only in this form.
pub(crate) const GO_QUALIFIED_TYPE: char = '@';

/// `alias.T` -> `@<import>.T` when `alias` is the declaring file's import of
/// a package outside the declaring module. Anything else is left as written.
fn qualify_go_library_type(
    type_name: &str,
    file: &str,
    use_decls: &HashMap<String, Vec<UseDecl>>,
    crate_map: &CrateMap,
) -> Option<String> {
    if !file.ends_with(".go") {
        return None;
    }
    let (alias, ty) = type_name.split_once('.')?;
    if alias.is_empty() || ty.is_empty() || ty.contains('.') || alias.starts_with(GO_QUALIFIED_TYPE)
    {
        return None;
    }
    let paths: Vec<String> = use_decls
        .get(file)?
        .iter()
        .filter(|d| !d.is_glob && d.alias == alias && !d.path.is_empty())
        .map(|d| d.path.join("/"))
        .collect();
    let [import] = paths.as_slice() else {
        return None;
    };
    let module = crate_map.crate_of_file(file)?.replace("::", "/");
    if *import == module || import.starts_with(&format!("{module}/")) {
        return None;
    }
    Some(format!("{GO_QUALIFIED_TYPE}{import}.{ty}"))
}

/// Rewrite Go return and field types written through a library import into
/// the file-independent `@<import>.<Type>` form (see [`GO_QUALIFIED_TYPE`]).
pub(crate) fn qualify_go_library_types(
    function_returns: &mut [FunctionReturn],
    field_types: &mut [FieldType],
    local_bindings: &mut [LocalBinding],
    field_files: &[String],
    use_decls: &HashMap<String, Vec<UseDecl>>,
    files: &HashMap<UnitId, String>,
    crate_map: &CrateMap,
) {
    for ret in function_returns.iter_mut() {
        if let Some(file) = files.get(&ret.unit_id) {
            if let Some(q) = qualify_go_library_type(&ret.type_name, file, use_decls, crate_map) {
                ret.type_name = q;
            }
        }
    }
    for binding in local_bindings.iter_mut() {
        if let Some(file) = files.get(&binding.caller_id) {
            if let Some(q) = qualify_go_library_type(&binding.type_name, file, use_decls, crate_map)
            {
                binding.type_name = q;
            }
        }
    }
    if field_files.len() == field_types.len() {
        for (field, file) in field_types.iter_mut().zip(field_files) {
            if let Some(q) = qualify_go_library_type(&field.type_name, file, use_decls, crate_map) {
                field.type_name = q;
            }
        }
    }
}

/// Go import path of the package that holds `file`.
fn go_package_of(file: &str, crate_map: &CrateMap) -> Option<String> {
    let module = crate_map.crate_of_file(file)?.replace("::", "/");
    let segs = file_module_segments(file, crate_map);
    Some(if segs.is_empty() {
        module
    } else {
        format!("{module}/{}", segs.join("/"))
    })
}

/// Go's predeclared type names: a return written as one of them means the
/// same thing in every package.
const GO_PREDECLARED_TYPES: &[&str] = &[
    "any",
    "bool",
    "byte",
    "complex64",
    "complex128",
    "error",
    "float32",
    "float64",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "rune",
    "string",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
];

/// Method returns are keyed by owner type name as written at the call site.
/// From another package the owner is written `alias.T` (`cobra.Command`), so
/// `cmd.Flags()` there found no fact. Add the fact under `alias.T` for every
/// alias some Go file uses to import `T`'s package, when `T` names exactly one
/// type in the workspace and the method is declared in that package. The
/// return type is rewritten for the other package: a type of the same
/// package becomes `alias.R`; `@...` and predeclared types stay; any other
/// return is left out. Two packages imported under the same alias that give
/// different returns make the key ambiguous, which the lookup refuses.
pub(crate) fn add_go_qualified_method_returns(
    function_returns: &mut Vec<FunctionReturn>,
    type_units: &HashMap<String, Vec<String>>,
    use_decls: &HashMap<String, Vec<UseDecl>>,
    files: &HashMap<UnitId, String>,
    crate_map: &CrateMap,
) {
    let mut aliases_by_import: HashMap<String, Vec<String>> = HashMap::new();
    for (file, decls) in use_decls {
        if !file.ends_with(".go") {
            continue;
        }
        for d in decls.iter().filter(|d| !d.is_glob && !d.path.is_empty()) {
            let entry = aliases_by_import.entry(d.path.join("/")).or_default();
            if !entry.contains(&d.alias) {
                entry.push(d.alias.clone());
            }
        }
    }
    let package_of_type = |name: &str| -> Option<String> {
        let [file] = type_units.get(name)?.as_slice() else {
            return None;
        };
        file.ends_with(".go")
            .then(|| go_package_of(file, crate_map))
            .flatten()
    };
    let mut added = Vec::new();
    for ret in function_returns.iter() {
        let Some(owner) = ret.owner_type.as_deref() else {
            continue;
        };
        let Some(file) = files.get(&ret.unit_id).filter(|f| f.ends_with(".go")) else {
            continue;
        };
        let Some(package) = package_of_type(owner) else {
            continue;
        };
        if go_package_of(file, crate_map).as_deref() != Some(package.as_str()) {
            continue;
        }
        let Some(aliases) = aliases_by_import.get(&package) else {
            continue;
        };
        let written = ret.type_name.as_str();
        let same_package_type = !written.is_empty()
            && written
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
            && package_of_type(written).as_deref() == Some(package.as_str());
        let portable =
            written.starts_with(GO_QUALIFIED_TYPE) || GO_PREDECLARED_TYPES.contains(&written);
        if !same_package_type && !portable {
            continue;
        }
        for alias in aliases {
            if alias == "_" || alias == "." {
                continue;
            }
            added.push(FunctionReturn {
                unit_id: ret.unit_id.clone(),
                name: ret.name.clone(),
                owner_type: Some(format!("{alias}.{owner}")),
                type_name: if same_package_type {
                    format!("{alias}.{written}")
                } else {
                    written.to_string()
                },
                wrapper: ret.wrapper,
            });
        }
    }
    function_returns.extend(added);
}

/// Resolve Go package-qualified return bindings (`r := pkg.NewRouter()`)
/// against verified imports before TypeEnv construction, preserving the package
/// qualifier (`pkg.Mux`) so downstream method calls verify package membership.
pub(crate) fn inject_go_cross_package_return_bindings(
    local_bindings: &mut Vec<LocalBinding>,
    function_returns: &[FunctionReturn],
    library_fn_returns: &[(String, String, String)],
    return_bindings: &[ReturnBinding],
    use_decls: &HashMap<String, Vec<UseDecl>>,
    files: &HashMap<UnitId, String>,
    crate_map: &CrateMap,
) {
    let mut go_fn_ret_by_import: HashMap<(String, String), Vec<String>> = HashMap::new();
    for (import, name, type_name) in library_fn_returns {
        go_fn_ret_by_import
            .entry((import.clone(), name.clone()))
            .or_default()
            .push(type_name.clone());
    }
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
