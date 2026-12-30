//! Project-wide call resolution.

use std::collections::{BTreeSet, HashMap, HashSet};

use lore_ir::{ArchitectureGraph, EdgeKind, UnitId, UnitKind};
use lore_parser::{
    FieldType, FunctionReturn, GoInterface, LocalBinding, NameFacts, OptionType, PathReference,
    PatternBinding, ReferenceKind, ReturnBinding, SourceScope, TypeSource, UnitScope,
    UnresolvedCall, UseDecl,
};

use super::binder::{Binder, CallSite, Resolved, TRAIT_RECEIVER, TRAIT_RECEIVER_ID};

use super::evidence::{
    baseline_decisions, dump_baseline_decisions, CallEvidence, Decision, FactLink, Lookup,
    LookupTier, ProxyCandidate, Resolution,
};
use super::identity::{file_module_segments, CrateMap};
use super::index::{build_call_index, caller_files, CallIndex};
use super::keys::{effective_qualifiers, extend_scoped_candidates, module_keys, reexport_keys};
use super::resolve_go::{
    filter_go_imported_package, filter_go_same_package, inject_go_cross_package_return_bindings,
    resolve_go_embedded_method,
};
use super::types::{
    is_simple_receiver, needs_receiver_type, ReceiverLookup, ReceiverType, TypeEnv, TypeFacts,
};

fn is_bare_name_refused_tier(tier: &LookupTier) -> bool {
    matches!(
        tier,
        LookupTier::FieldBareNameRefused
            | LookupTier::FieldReceiverUnprovenRefused
            | LookupTier::FieldStdNameRefused
            | LookupTier::FieldNoReceiverTypeRefused
    )
}

struct ResolveCtx<'a> {
    index: &'a CallIndex,
    files: &'a HashMap<UnitId, String>,
    module_scopes: &'a HashMap<UnitId, String>,
    self_scopes: &'a HashMap<UnitId, String>,
    aliases_by_caller: &'a HashMap<UnitId, Vec<(UseDecl, Option<SourceScope>)>>,
    reexports: &'a HashMap<String, Vec<UseDecl>>,
    crate_map: &'a CrateMap,
    go_package_names: &'a HashMap<String, String>,
    types: &'a TypeEnv,
}

struct LookupOut<'a> {
    out: &'a mut HashSet<UnitId>,
    trace: &'a mut Vec<Lookup>,
}

/// Add candidates for an unqualified name, or for the target of a `use`
/// alias. The alias case also tries the imported target's bare name because
/// the alias explicitly names that item.
fn extend_bare_or_alias(
    name: &str,
    decl: Option<&UseDecl>,
    caller_id: &UnitId,
    caller_crate: Option<&str>,
    ctx: &ResolveCtx<'_>,
    lookup: &mut LookupOut<'_>,
) {
    if let Some(decl) = decl {
        let module_scope = ctx
            .module_scopes
            .get(caller_id)
            .map(String::as_str)
            .unwrap_or("");
        let self_scope = ctx
            .self_scopes
            .get(caller_id)
            .map(String::as_str)
            .unwrap_or("");
        let callee_name = decl
            .path
            .last()
            .cloned()
            .unwrap_or_else(|| name.to_string());
        let alias_qualifiers = if decl.path.len() > 1 {
            &decl.path[..decl.path.len() - 1]
        } else {
            &[][..]
        };
        let (mut path, root_relative) =
            effective_qualifiers(alias_qualifiers, module_scope, self_scope);
        let marker_based = alias_qualifiers
            .iter()
            .any(|q| matches!(q.as_str(), "crate" | "self" | "super"));
        if root_relative || marker_based {
            if let Some(crate_name) = caller_crate {
                let key = format!("{}::{}", crate_name, callee_name);
                let ids = ctx.index.scoped.get(&key);
                lookup.trace.push(Lookup::attempted(
                    LookupTier::CrateRoot,
                    vec![key],
                    ids.map_or(0, Vec::len),
                ));
                if let Some(ids) = ids {
                    if ids.len() == 1 {
                        lookup.out.extend(ids.iter().cloned());
                        return;
                    }
                }
            }
            if caller_crate.is_some() && decl.path.first().map(String::as_str) == Some("crate") {
                // Try the normalized full path before giving up. `crate::m::f`
                // should resolve to the specific module, not ambiguous crate root.
            }
            if path.is_empty() && marker_based {
                let root_ids: Vec<UnitId> = ctx
                    .index
                    .bare
                    .get(&callee_name)
                    .map(|ids| {
                        ids.iter()
                            .filter(|id| {
                                ctx.files.get(id).is_some_and(|file| {
                                    file_module_segments(file, ctx.crate_map).is_empty()
                                }) && ctx.module_scopes.get(id).is_some_and(String::is_empty)
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                lookup.trace.push(Lookup::attempted(
                    LookupTier::CrateRoot,
                    vec![format!("root::{}", callee_name)],
                    root_ids.len(),
                ));
                lookup.out.extend(root_ids);
                return;
            }
            path.push(callee_name.clone());
            extend_scoped_candidates(
                &path,
                caller_crate,
                ctx.index,
                ctx.crate_map,
                lookup.out,
                lookup.trace,
                Some(LookupTier::UseAliasPath),
            );
            // Proof or silence: if an explicit `use` path does not match a
            // workspace unit, never fall back to a global bare-name guess.
            return;
        }

        // `alias_qualifiers` excludes the imported item's own name. For a
        // plain path alias (`use a::item;`) the written path must include that
        // name, or the lookup degrades to a bare-name guess and a same-named
        // item in another module makes the call falsely ambiguous.
        if path.last().map(String::as_str) != Some(callee_name.as_str()) {
            path.push(callee_name.clone());
        }
        extend_scoped_candidates(
            &path,
            caller_crate,
            ctx.index,
            ctx.crate_map,
            lookup.out,
            lookup.trace,
            Some(LookupTier::UseAliasPath),
        );
        // Proof or silence: if an explicit `use` path does not resolve in the
        // workspace (e.g. `std::*`, `serde_json::*`, any external crate), stop
        // cleanly without falling back to `ctx.index.bare`.
        return;
    }
    let ids = ctx.index.bare.get(name);
    lookup.trace.push(Lookup::attempted(
        LookupTier::BareName,
        vec![name.to_string()],
        ids.map_or(0, Vec::len),
    ));
    if let Some(ids) = ids {
        let caller_file = ctx.files.get(caller_id).map(String::as_str);
        if let Some(cf) = caller_file.filter(|f| f.ends_with(".go")) {
            lookup.out.extend(filter_go_same_package(
                cf,
                ctx.files,
                ctx.go_package_names,
                ids.iter(),
            ));
        } else if let Some(cf) = caller_file.filter(|f| f.ends_with(".rs")) {
            let rs_ids: Vec<&UnitId> = ids
                .iter()
                .filter(|id| ctx.files.get(*id).is_some_and(|f| f.ends_with(".rs")))
                .collect();
            let caller_mod = ctx
                .module_scopes
                .get(caller_id)
                .map(String::as_str)
                .unwrap_or("");
            let same_mod: Vec<UnitId> = rs_ids
                .iter()
                .copied()
                .filter(|id| {
                    ctx.files.get(*id).map(String::as_str) == Some(cf)
                        && ctx.module_scopes.get(*id).map(String::as_str).unwrap_or("")
                            == caller_mod
                })
                .cloned()
                .collect();
            if !same_mod.is_empty() {
                lookup.out.extend(same_mod);
            } else {
                // Rust visibility rule: a bare call without `use` cannot reach
                // another module unless brought into scope by a glob `use`
                // pointing to a proven workspace module.
                if let Some(decls) = ctx.aliases_by_caller.get(caller_id) {
                    for (decl, _) in decls
                        .iter()
                        .filter(|(d, _)| d.is_glob && !d.path.is_empty())
                    {
                        let mut full = decl.path.clone();
                        full.push(name.to_string());
                        extend_scoped_candidates(
                            &full,
                            caller_crate,
                            ctx.index,
                            ctx.crate_map,
                            lookup.out,
                            lookup.trace,
                            Some(LookupTier::ReexportGlob),
                        );
                    }
                }
            }
        } else {
            lookup.out.extend(ids.iter().cloned());
        }
    }
}

/// Follow a public re-export chain. A visited set over `(key, callee)` is the
/// only bound: re-export declarations come from a finite source set, so cycles
/// terminate and arbitrarily long chains resolve without an arbitrary depth
/// ceiling. Direct scoped matches win; only when none are found do we follow
/// the re-export one more hop.
fn follow_reexports(
    path: &[String],
    callee: &str,
    caller_crate: Option<&str>,
    ctx: &ResolveCtx<'_>,
    lookup: &mut LookupOut<'_>,
    visited: &mut HashSet<String>,
) {
    if path.len() < 2 {
        return;
    }
    // An explicitly foreign crate prefix must never be satisfied through the
    // caller's crate re-exports or a bare module name. See `reexport_keys`.
    let foreign_crate = path
        .first()
        .filter(|first| {
            caller_crate != Some(first.as_str()) && ctx.index.crates.contains(first.as_str())
        })
        .map(String::as_str);
    let scope_path = &path[..path.len() - 1];
    for module in module_keys(scope_path) {
        for key in reexport_keys(&module, caller_crate, foreign_crate) {
            if !visited.insert(format!("{}::{}", key, callee)) {
                continue;
            }
            let Some(decls) = ctx.reexports.get(&key) else {
                continue;
            };

            let candidates_before = lookup.out.len();
            let explicit: Vec<&UseDecl> = decls
                .iter()
                .filter(|d| !d.is_glob && d.alias == callee)
                .collect();
            if !explicit.is_empty() {
                for decl in explicit {
                    let mut found = HashSet::new();
                    extend_scoped_candidates(
                        &decl.path,
                        caller_crate,
                        ctx.index,
                        ctx.crate_map,
                        &mut found,
                        lookup.trace,
                        Some(LookupTier::ReexportNamed),
                    );
                    if found.is_empty() {
                        if let Some(target) = decl.path.last() {
                            follow_reexports(
                                &decl.path,
                                target,
                                caller_crate,
                                ctx,
                                &mut LookupOut {
                                    out: &mut found,
                                    trace: lookup.trace,
                                },
                                visited,
                            );
                        }
                        if found.is_empty() {
                            if let Some(target) = decl.path.last() {
                                let ids = ctx.index.bare.get(target);
                                lookup.trace.push(Lookup::attempted(
                                    LookupTier::ReexportNamed,
                                    vec![target.clone()],
                                    ids.map_or(0, Vec::len),
                                ));
                                if let Some(ids) = ids {
                                    found.extend(ids.iter().cloned());
                                }
                            }
                        }
                    }
                    lookup.out.extend(found);
                }
                // Only stop when this module key actually resolved something;
                // otherwise a later module key may still hold the chain.
                if lookup.out.len() > candidates_before {
                    return;
                }
            }

            let mut globbed = false;
            for decl in decls.iter().filter(|d| d.is_glob) {
                globbed = true;
                let mut full = decl.path.clone();
                full.push(callee.to_string());
                let mut found = HashSet::new();
                extend_scoped_candidates(
                    &full,
                    caller_crate,
                    ctx.index,
                    ctx.crate_map,
                    &mut found,
                    lookup.trace,
                    Some(LookupTier::ReexportGlob),
                );
                if found.is_empty() {
                    follow_reexports(
                        &full,
                        callee,
                        caller_crate,
                        ctx,
                        &mut LookupOut {
                            out: &mut found,
                            trace: lookup.trace,
                        },
                        visited,
                    );
                }
                lookup.out.extend(found);
            }
            if globbed && lookup.out.len() > candidates_before {
                return;
            }
        }
    }
}

/// Add candidates from a public module re-export when direct scoped lookup
/// found nothing. Never runs after a direct match, so it cannot turn an
/// unambiguous resolution into an ambiguous one.
fn extend_reexport_candidates(
    path: &[String],
    callee: &str,
    caller_crate: Option<&str>,
    ctx: &ResolveCtx<'_>,
    lookup: &mut LookupOut<'_>,
) {
    if !lookup.out.is_empty() || path.len() < 2 {
        return;
    }
    let mut visited = HashSet::new();
    follow_reexports(path, callee, caller_crate, ctx, lookup, &mut visited);
}

fn candidate_ids(
    call: &UnresolvedCall,
    ctx: &ResolveCtx<'_>,
    receiver_hint: Option<&ReceiverType>,
    receiver_conflict: bool,
    receiver_unproven: bool,
    trace: &mut Vec<Lookup>,
) -> HashSet<UnitId> {
    let mut out = HashSet::new();
    let caller_crate = ctx
        .files
        .get(&call.caller_id)
        .and_then(|file| ctx.crate_map.crate_of_file(file));

    // Two different written ctx.types for the same local are a genuine conflict,
    // not an absent fact. Refuse the call outright: falling through to a bare
    // name would turn known ambiguity into a heuristic edge.
    if call.is_field_call && receiver_conflict {
        trace.push(Lookup::attempted(
            LookupTier::ReceiverConflict,
            vec![call.receiver.clone().unwrap_or_default()],
            0,
        ));
        return out;
    }

    // A binding exists in scope but its type is not syntax-proven (conservative
    // shadow for destructuring/capture). Do not fall back to bare-name guessing;
    // that would fabricate edges from unknown receiver ctx.types.
    if call.is_field_call && receiver_unproven {
        trace.push(Lookup::attempted(
            LookupTier::FieldReceiverUnprovenRefused,
            vec![call.receiver.clone().unwrap_or_default()],
            0,
        ));
        return out;
    }

    // A receiver with a recovered type becomes an explicit `Type::method`
    // lookup. When the type is known but yields no candidate, we deliberately
    // do NOT fall back to a bare name: that would turn typed evidence into a
    // guess. Only a completely unknown receiver uses the labeled heuristic.
    if call.is_field_call {
        if let Some(hint) = receiver_hint {
            let tier = match hint.source {
                TypeSource::Annotation => LookupTier::ReceiverAnnotation,
                TypeSource::Parameter => LookupTier::ReceiverParameter,
                TypeSource::ImplSelf => LookupTier::ReceiverImplSelf,
                TypeSource::StructField => LookupTier::ReceiverStructField,
                TypeSource::Constructor => LookupTier::ReceiverConstructor,
                TypeSource::UnitStructPath => LookupTier::ReceiverUnitStructPath,
                TypeSource::ReturnType => LookupTier::ReceiverReturnType,
                TypeSource::Alias => LookupTier::ReceiverAlias,
                TypeSource::OptionPattern => LookupTier::ReceiverOptionPattern,
            };
            // Only written `impl` methods are admissible for a typed field
            // call. `ctx.index.scoped` also holds `module::function` keys, which
            // made `let x: Foo; x.run()` bind to a free `Foo::run`.
            let caller_file = ctx.files.get(&call.caller_id).map(String::as_str);
            let caller_go = caller_file.is_some_and(|f| f.ends_with(".go"));
            if caller_go {
                if let Some((pkg_alias, bare_ty)) = hint.type_name.rsplit_once('.') {
                    let key = format!("{bare_ty}::{}", call.callee_name);
                    let ids = ctx.index.methods.get(&key);
                    trace.push(Lookup::attempted(tier, vec![key], ids.map_or(0, Vec::len)));
                    if let Some(ids) = ids {
                        let filtered = filter_go_imported_package(
                            &call.caller_id,
                            pkg_alias,
                            ids,
                            ctx.aliases_by_caller,
                            ctx.files,
                            ctx.crate_map,
                        );
                        if !filtered.is_empty() {
                            out.extend(filtered);
                            return out;
                        }
                    }
                    return out;
                }
            }
            let key = format!("{}::{}", hint.type_name, call.callee_name);
            let ids = ctx.index.methods.get(&key);
            trace.push(Lookup::attempted(tier, vec![key], ids.map_or(0, Vec::len)));
            if let Some(ids) = ids {
                let filtered: Vec<UnitId> =
                    if caller_go && !hint.type_name.contains("::") && !hint.type_name.contains('.')
                    {
                        filter_go_same_package(
                            caller_file.unwrap_or(""),
                            ctx.files,
                            ctx.go_package_names,
                            ids.iter(),
                        )
                    } else {
                        ids.to_vec()
                    };
                if !filtered.is_empty() {
                    out.extend(filtered);
                    return out;
                }
            }
            // Go struct embedding promotion: only reached when the receiver's
            // own struct does not define `callee_name` (direct methods always shadow).
            // Walks embedded structs layer-by-layer; a unique match at the shallowest
            // layer resolves, while >1 match at the same layer returns all candidates
            // so resolve marks the call `ambiguous` with zero invented edges.
            if caller_go {
                let embedded_hits = resolve_go_embedded_method(
                    &call.caller_id,
                    caller_file.unwrap_or(""),
                    &hint.type_name,
                    &call.callee_name,
                    ctx.index,
                    ctx.types,
                    ctx.aliases_by_caller,
                    ctx.files,
                    ctx.go_package_names,
                    ctx.crate_map,
                );
                if !embedded_hits.is_empty() {
                    out.extend(embedded_hits);
                    return out;
                }
            }
            // D6/G3 narrow base fallback. A concrete `Wrap<A>` may legitimately
            // use methods written on `impl<T> Wrap<T>` or on a narrow proven
            // `impl<T> Trait for Wrap<T>`. Those are indexed under the base type
            // `Wrap`. This is only reached when the exact key was empty, so a
            // concrete impl always wins; ambiguity still yields no edge.
            let base = hint
                .type_name
                .split('<')
                .next()
                .unwrap_or(&hint.type_name)
                .trim();
            if base != hint.type_name && !base.is_empty() {
                let base_key = format!("{}::{}", base, call.callee_name);
                let base_ids = ctx.index.methods.get(&base_key);
                trace.push(Lookup::attempted(
                    LookupTier::ReceiverGenericBase,
                    vec![base_key],
                    base_ids.map_or(0, Vec::len),
                ));
                if let Some(ids) = base_ids {
                    if caller_go && !base.contains("::") && !base.contains('.') {
                        out.extend(filter_go_same_package(
                            caller_file.unwrap_or(""),
                            ctx.files,
                            ctx.go_package_names,
                            ids.iter(),
                        ));
                    } else {
                        out.extend(ids.iter().cloned());
                    }
                }
            }
            // Transparent Rust std smart-pointer Deref (`Box<T>`, `Arc<T>`, `Rc<T>`):
            // only when the inner concrete type is explicitly written (never `dyn`/`impl`).
            if out.is_empty() && !caller_go {
                let mut curr = hint.type_name.as_str();
                while let Some(inner) = curr
                    .strip_prefix("Box<")
                    .or_else(|| curr.strip_prefix("Arc<"))
                    .or_else(|| curr.strip_prefix("Rc<"))
                    .and_then(|s| s.strip_suffix('>'))
                {
                    let inner = inner.trim();
                    if inner.is_empty() || inner.contains(',') {
                        break;
                    }
                    curr = inner;
                    let deref_key = format!("{curr}::{}", call.callee_name);
                    let deref_ids = ctx.index.methods.get(&deref_key);
                    trace.push(Lookup::attempted(
                        LookupTier::ReceiverGenericBase,
                        vec![deref_key],
                        deref_ids.map_or(0, Vec::len),
                    ));
                    if let Some(ids) = deref_ids {
                        out.extend(ids.iter().cloned());
                        break;
                    }
                }
            }
            return out;
        }
        // Without a type fact a plain name is a labeled guess. A chained or
        // computed receiver is different: `iter().collect()` binding to a local
        // `collect` is a false edge, not a conservative inference. Record the
        // refusal as a lookup so the absent edge stays explainable.
        if let Some(receiver) = call.receiver.as_deref() {
            if !is_simple_receiver(receiver) {
                trace.push(Lookup::attempted(
                    LookupTier::FieldBareNameRefused,
                    vec![receiver.trim().to_string()],
                    0,
                ));
                return out;
            }
        }
        // A unique local `len` / `get` / `is_empty` / `find` says nothing about
        // an untyped receiver: the real target is almost always a standard
        // collection method that never entered this ctx.index.
        if needs_receiver_type(&call.callee_name) {
            trace.push(Lookup::attempted(
                LookupTier::FieldStdNameRefused,
                vec![call.callee_name.clone()],
                0,
            ));
            return out;
        }
        // No receiver type fact: refusing the unique-bare-name guess is safer
        // than emitting a heuristic edge that can be wrong.
        trace.push(Lookup::attempted(
            LookupTier::FieldNoReceiverTypeRefused,
            vec![call.callee_name.clone()],
            0,
        ));
        return out;
    }

    let aliases: &[(UseDecl, Option<SourceScope>)] = ctx
        .aliases_by_caller
        .get(&call.caller_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    // A body-local alias is visible only at call sites inside the closure that
    // declared it. File-level aliases have no scope and stay visible
    // everywhere; a local one shadows them because it is stored first.
    let alias = |name: &str| {
        aliases
            .iter()
            .find(|(decl, decl_scope)| {
                decl.alias == name
                    && !decl.is_glob
                    && decl_scope
                        .is_none_or(|outer| call.scope.is_some_and(|inner| outer.contains(inner)))
            })
            .map(|(decl, _)| decl)
    };

    if call.qualifiers.is_empty() {
        let call_start = call.source_span.map(|(s, _)| s);
        if !matches!(
            ctx.types
                .local_lookup(&call.caller_id, &call.callee_name, call.scope, call_start),
            ReceiverLookup::Unknown
        ) {
            trace.push(Lookup::attempted(
                LookupTier::LocalBindingRefused,
                vec![call.callee_name.clone()],
                0,
            ));
            return out;
        }
        extend_bare_or_alias(
            &call.callee_name,
            alias(&call.callee_name),
            &call.caller_id,
            caller_crate.as_deref(),
            ctx,
            &mut LookupOut {
                out: &mut out,
                trace,
            },
        );
        return out;
    }

    // An alias used as a qualifier expands to its imported path before any
    // scope lookup. Markers (`crate`, `self`, `super`, `Self`) are not aliases.
    if let Some(decl) = alias(&call.qualifiers[0]) {
        let mut path = decl.path.clone();
        path.extend(call.qualifiers.iter().skip(1).cloned());
        path.push(call.callee_name.clone());
        let module_scope = ctx
            .module_scopes
            .get(&call.caller_id)
            .map(String::as_str)
            .unwrap_or("");
        let self_scope = ctx
            .self_scopes
            .get(&call.caller_id)
            .map(String::as_str)
            .unwrap_or("");
        let (path, root_relative) = effective_qualifiers(&path, module_scope, self_scope);
        if root_relative {
            if let Some(crate_name) = &caller_crate {
                let key = format!("{}::{}", crate_name, call.callee_name);
                let ids = ctx.index.scoped.get(&key);
                trace.push(Lookup::attempted(
                    LookupTier::CrateRoot,
                    vec![key],
                    ids.map_or(0, Vec::len),
                ));
                if let Some(ids) = ids {
                    out.extend(ids.iter().cloned());
                }
                if !out.is_empty() {
                    return out;
                }
            }
            if caller_crate.is_some() && decl.path.first().map(String::as_str) == Some("crate") {
                return out;
            }
            if path.is_empty()
                && decl
                    .path
                    .iter()
                    .all(|q| matches!(q.as_str(), "self" | "super"))
            {
                let root_ids: Vec<UnitId> = ctx
                    .index
                    .bare
                    .get(&call.callee_name)
                    .map(|ids| {
                        ids.iter()
                            .filter(|id| {
                                ctx.files.get(id).is_some_and(|file| {
                                    file_module_segments(file, ctx.crate_map).is_empty()
                                }) && ctx.module_scopes.get(id).is_some_and(String::is_empty)
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                trace.push(Lookup::attempted(
                    LookupTier::CrateRoot,
                    vec![format!("root::{}", call.callee_name)],
                    root_ids.len(),
                ));
                out.extend(root_ids);
                return out;
            }
            extend_scoped_candidates(
                &path,
                caller_crate.as_deref(),
                ctx.index,
                ctx.crate_map,
                &mut out,
                trace,
                Some(LookupTier::AliasQualifierPath),
            );
            extend_reexport_candidates(
                &path,
                &call.callee_name,
                caller_crate.as_deref(),
                ctx,
                &mut LookupOut {
                    out: &mut out,
                    trace,
                },
            );
            return out;
        }
        extend_scoped_candidates(
            &path,
            caller_crate.as_deref(),
            ctx.index,
            ctx.crate_map,
            &mut out,
            trace,
            Some(LookupTier::AliasQualifierPath),
        );
        extend_reexport_candidates(
            &path,
            &call.callee_name,
            caller_crate.as_deref(),
            ctx,
            &mut LookupOut {
                out: &mut out,
                trace,
            },
        );
        return out;
    }

    let module_scope = ctx
        .module_scopes
        .get(&call.caller_id)
        .map(String::as_str)
        .unwrap_or("");
    let self_scope = ctx
        .self_scopes
        .get(&call.caller_id)
        .map(String::as_str)
        .unwrap_or("");
    let (mut path, root_relative) =
        effective_qualifiers(&call.qualifiers, module_scope, self_scope);
    if root_relative {
        // `crate::foo()` with no remaining scope detail is an explicit
        // reference to the caller's crate root. Prefer that before the global
        // bare name, which may exist in several crates.
        if let Some(crate_name) = &caller_crate {
            let key = format!("{}::{}", crate_name, call.callee_name);
            let ids = ctx.index.scoped.get(&key);
            trace.push(Lookup::attempted(
                LookupTier::CrateRoot,
                vec![key],
                ids.map_or(0, Vec::len),
            ));
            if let Some(ids) = ids {
                out.extend(ids.iter().cloned());
            }
            if !out.is_empty() {
                return out;
            }
        }
        if caller_crate.is_some() && call.qualifiers.first().map(String::as_str) == Some("crate") {
            // `crate::foo()` is rooted at the caller's crate. A miss there
            // is `no_candidates`, never a global bare-name guess that can
            // land in a different crate and still be labeled `exact`. With
            // no crate metadata at all, the unique bare name is the only
            // conservative fallback left.
            return out;
        }
        // An empty `self::` / `super::` still names the current crate root.
        // With Cargo metadata the crate-qualified key above is authoritative;
        // in path-fallback mode the only sound substitute is a function in a
        // root file (`src/lib.rs` / `src/main.rs`) with no module scope. A
        // global bare-name fallback would let a sibling module win.
        if path.is_empty()
            && call
                .qualifiers
                .iter()
                .all(|q| matches!(q.as_str(), "crate" | "self" | "super"))
        {
            let root_ids: Vec<UnitId> = ctx
                .index
                .bare
                .get(&call.callee_name)
                .map(|ids| {
                    ids.iter()
                        .filter(|id| {
                            ctx.files.get(id).is_some_and(|file| {
                                file_module_segments(file, ctx.crate_map).is_empty()
                            }) && ctx.module_scopes.get(id).is_some_and(String::is_empty)
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            trace.push(Lookup::attempted(
                LookupTier::CrateRoot,
                vec![format!("root::{}", call.callee_name)],
                root_ids.len(),
            ));
            out.extend(root_ids);
            return out;
        }
        // Empty `crate::` markers carry no real scope in path-fallback mode:
        // a unique bare name is the only conservative fallback left.
        extend_bare_or_alias(
            &call.callee_name,
            alias(&call.callee_name),
            &call.caller_id,
            caller_crate.as_deref(),
            ctx,
            &mut LookupOut {
                out: &mut out,
                trace,
            },
        );
        return out;
    }
    path.push(call.callee_name.clone());

    // Qualified call: `Type::method`, `module::func`, `super::mod::func`.
    // Priority tiers keep the caller's crate first; no bare-name fallback.
    extend_scoped_candidates(
        &path,
        caller_crate.as_deref(),
        ctx.index,
        ctx.crate_map,
        &mut out,
        trace,
        None,
    );

    extend_reexport_candidates(
        &path,
        &call.callee_name,
        caller_crate.as_deref(),
        ctx,
        &mut LookupOut {
            out: &mut out,
            trace,
        },
    );
    out
}

fn evidence_type_head(ty: &str) -> String {
    let t = ty.trim();
    if t.is_empty() {
        return String::new();
    }
    let mut depth = 0i32;
    let mut end = t.len();
    for (i, ch) in t.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => {
                if depth == 0 {
                    end = i;
                    break;
                }
                depth -= 1;
            }
            ',' | ';' if depth == 0 => {
                end = i;
                break;
            }
            _ if depth == 0 && ch.is_whitespace() => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let head = t[..end].trim();
    let base = head.split('<').next().unwrap_or(head).trim();
    let last = base.rsplit("::").next().unwrap_or(base).trim();
    let last = last.strip_prefix("r#").unwrap_or(last);
    if last.is_empty() {
        t.to_string()
    } else {
        last.to_string()
    }
}
pub(crate) struct ResolveFacts {
    pub unit_scopes: Vec<UnitScope>,
    pub use_decls: HashMap<String, Vec<UseDecl>>,
    pub local_use_decls: Vec<(UnitId, UseDecl, Option<SourceScope>)>,
    pub local_bindings: Vec<LocalBinding>,
    pub field_types: Vec<FieldType>,
    pub function_returns: Vec<FunctionReturn>,
    pub return_bindings: Vec<ReturnBinding>,
    pub option_types: Vec<OptionType>,
    pub pattern_bindings: Vec<PatternBinding>,
    /// Name-binding facts per file. Empty for hand-built test facts.
    pub name_facts: HashMap<String, NameFacts>,
    /// Source file of each entry in `field_types`, same order. Empty when the
    /// caller did not track it.
    pub field_files: Vec<String>,
    /// Path references that are not calls (values, macro tokens).
    pub references: Vec<PathReference>,
    /// Go interface declarations per file.
    pub go_interfaces: HashMap<String, Vec<GoInterface>>,
}

/// One row of the `reach` side table: `from` can cause `to` to run, by a
/// relation weaker than a proven call. Never part of IR or `graph_hash`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub(crate) struct ReachEdge {
    pub from: String,
    pub to: String,
    /// `path_reference`, `macro_tokens`, `trait_dispatch` or
    /// `interface_dispatch`.
    pub kind: String,
}

/// Everything call resolution produces.
pub(crate) struct ResolveOutput {
    pub evidence: Vec<CallEvidence>,
    pub reach_edges: Vec<ReachEdge>,
    /// References that bound to no workspace unit, as evidence-shaped
    /// records with their kind, for external-library extraction.
    pub unresolved_references: Vec<(CallEvidence, &'static str)>,
}

fn reference_kind_label(kind: ReferenceKind) -> &'static str {
    match kind {
        ReferenceKind::Path => "path_reference",
        ReferenceKind::MacroTokens | ReferenceKind::MacroMethod => "macro_tokens",
    }
}

/// Workspace Go types that satisfy an interface, as the methods a call
/// through that interface can reach.
struct GoDispatch<'a> {
    /// `(package dir, interface name)` -> declaration.
    interfaces: HashMap<(String, String), &'a GoInterface>,
    /// `(package dir, receiver type)` -> method name -> unit.
    method_sets: HashMap<(String, String), HashMap<String, UnitId>>,
    /// package dir -> package name.
    package_of_dir: HashMap<String, String>,
}

fn dir_of(file: &str) -> String {
    file.rsplit_once('/')
        .map_or(String::new(), |(dir, _)| dir.to_string())
}

impl<'a> GoDispatch<'a> {
    fn new(
        graph: &ArchitectureGraph,
        unit_scopes: &[UnitScope],
        go_interfaces: &'a HashMap<String, Vec<GoInterface>>,
        go_package_names: &HashMap<String, String>,
    ) -> Self {
        let mut interfaces = HashMap::new();
        for (file, list) in go_interfaces {
            for interface in list {
                interfaces.insert((dir_of(file), interface.name.clone()), interface);
            }
        }
        let receivers: HashMap<&UnitId, &str> = unit_scopes
            .iter()
            .filter_map(|s| Some((&s.unit_id, s.receiver_scope.as_deref()?)))
            .collect();
        let mut method_sets: HashMap<(String, String), HashMap<String, UnitId>> = HashMap::new();
        for unit in graph.units() {
            if unit.kind != UnitKind::Method || !unit.file_path.ends_with(".go") {
                continue;
            }
            let Some(receiver) = receivers.get(&unit.id) else {
                continue;
            };
            method_sets
                .entry((
                    dir_of(&unit.file_path),
                    receiver.trim_start_matches('*').to_string(),
                ))
                .or_default()
                .insert(unit.name.clone(), unit.id.clone());
        }
        let package_of_dir = go_package_names
            .iter()
            .map(|(file, package)| (dir_of(file), package.clone()))
            .collect();
        Self {
            interfaces,
            method_sets,
            package_of_dir,
        }
    }

    /// Methods named `method` on every workspace type whose method set
    /// covers the interface `type_name` as written in `caller_file`.
    fn targets(&self, caller_file: &str, type_name: &str, method: &str) -> Vec<UnitId> {
        let written = type_name.trim_start_matches('*');
        let interface = match written.split_once('.') {
            None => self
                .interfaces
                .get(&(dir_of(caller_file), written.to_string())),
            Some((package, name)) => {
                // `store.Store`: the interface of that name in the one
                // workspace package called `store`.
                let mut found = self.interfaces.iter().filter(|((dir, iname), _)| {
                    iname == name
                        && self.package_of_dir.get(dir).map(String::as_str) == Some(package)
                });
                match (found.next(), found.next()) {
                    (Some((_, interface)), None) => Some(interface),
                    _ => None,
                }
            }
        };
        let Some(interface) = interface else {
            return Vec::new();
        };
        if interface.methods.is_empty() || !interface.methods.iter().any(|m| m == method) {
            return Vec::new();
        }
        let mut targets: Vec<UnitId> = self
            .method_sets
            .values()
            .filter(|set| interface.methods.iter().all(|m| set.contains_key(m)))
            .filter_map(|set| set.get(method).cloned())
            .collect();
        targets.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        targets
    }
}

/// Body-local `use` declarations per caller, each with the block scope that
/// wrote it.
type LocalUses = HashMap<UnitId, Vec<(UseDecl, Option<SourceScope>)>>;

/// Body-local `use` declarations visible at one call site.
fn visible_local_uses<'a>(
    locals: &'a LocalUses,
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Vec<&'a UseDecl> {
    locals
        .get(caller)
        .map(|decls| {
            decls
                .iter()
                .filter(|(_, decl_scope)| {
                    decl_scope.is_none_or(|outer| scope.is_some_and(|inner| outer.contains(inner)))
                })
                .map(|(decl, _)| decl)
                .collect()
        })
        .unwrap_or_default()
}

/// Drop or neutralize Rust type facts whose written type does not bind to a
/// declared workspace type where it was written.
///
/// The type environment matches types by bare name. That is only sound when
/// every fact naming `Config` really denotes the workspace's `Config`, so a
/// fact that names an external, prelude or generic `Config` is removed here.
/// A local binding is turned into an untyped shadow instead of being removed,
/// so it still hides an outer binding of the same name.
#[allow(clippy::too_many_arguments)]
fn retain_bound_type_facts(
    binder: &Binder,
    locals: &LocalUses,
    local_bindings: &mut Vec<LocalBinding>,
    field_types: &mut Vec<FieldType>,
    field_files: &[String],
    function_returns: &mut Vec<FunctionReturn>,
    return_bindings: &mut Vec<ReturnBinding>,
    option_types: &mut Vec<OptionType>,
) {
    for binding in local_bindings.iter_mut() {
        if binding.source == TypeSource::Alias
            || binding.type_name.is_empty()
            || !binder.governs(&binding.caller_id)
        {
            continue;
        }
        // Trait objects, `impl Trait` and bounded type parameters: keep the
        // bound traits (as unit ids) so dispatch can be listed in `reach`.
        if let Some(encoded) = binder.trait_receiver(&binding.type_name, &binding.caller_id) {
            binding.type_name = encoded;
            continue;
        }
        if binding.type_name.starts_with(TRAIT_RECEIVER)
            || !binder.type_text_is_bound(&binding.type_name, &binding.caller_id)
        {
            binding.type_name.clear();
        }
    }

    let files_known = field_files.len() == field_types.len();
    let mut index = 0;
    field_types.retain(|field| {
        let file = files_known.then(|| field_files[index].as_str());
        index += 1;
        if file.is_some_and(|f| !f.ends_with(".rs")) {
            return true;
        }
        // Enum variant fields are keyed `Enum::Variant`; the declared type is `Enum`.
        let owner_type = field
            .owner_type
            .split("::")
            .next()
            .unwrap_or(&field.owner_type);
        let owners = binder.type_units_named(owner_type);
        if owners.is_empty() {
            // Not a Rust type (Go struct, or facts built without units).
            return file.is_none();
        }
        // Field facts are keyed by owner name, so the name must denote one
        // declared type in the whole workspace.
        if owners.iter().any(|owner| !binder.governs(owner)) {
            return true;
        }
        let [owner] = owners else {
            return false;
        };
        field.generic_param || binder.type_text_is_bound(&field.type_name, owner)
    });

    function_returns.retain(|ret| {
        if !binder.governs(&ret.unit_id) {
            return true;
        }
        if let Some(owner) = &ret.owner_type {
            if binder.type_units_named(owner).len() != 1 {
                return false;
            }
        }
        binder.return_text_is_bound(&ret.type_name, &ret.unit_id)
    });

    option_types.retain(|opt| {
        !binder.governs(&opt.caller_id) || binder.type_text_is_bound(&opt.type_name, &opt.caller_id)
    });

    // `let x = helper()` takes its type from `helper`'s written return type.
    // The callee must bind to a declared function that still has such a fact;
    // otherwise a same-named function elsewhere would lend its return type.
    let with_return: HashSet<&UnitId> = function_returns.iter().map(|r| &r.unit_id).collect();
    // `(owner type name, method)` pairs that still carry a written return.
    let method_returns: HashSet<(&str, &str)> = function_returns
        .iter()
        .filter_map(|r| Some((r.owner_type.as_deref()?, r.name.as_str())))
        .collect();
    let mut shadows = Vec::new();
    return_bindings.retain(|binding| {
        if binding.is_field_call || !binder.governs(&binding.caller_id) {
            return true;
        }
        let site = CallSite {
            caller: &binding.caller_id,
            local_uses: visible_local_uses(locals, &binding.caller_id, binding.scope),
        };
        let proven = match binder.resolve_callable(&binding.qualifiers, &binding.callee, &site) {
            Some(Resolved::Unit(target)) => with_return.contains(&target),
            // `Type::new()`: the type is bound here, and its name is unique
            // among workspace types (checked on the return facts above), so
            // the `(type, method)` return fact is this type's.
            Some(Resolved::Member(owner)) => binder
                .name_of(&owner)
                .is_some_and(|name| method_returns.contains(&(name, binding.callee.as_str()))),
            _ => false,
        };
        if !proven {
            shadows.push(LocalBinding {
                caller_id: binding.caller_id.clone(),
                name: binding.name.clone(),
                type_name: String::new(),
                source: TypeSource::Annotation,
                scope: binding.scope,
                decl_start: binding.decl_start,
            });
        }
        proven
    });
    local_bindings.extend(shadows);
}

/// Path-fallback wrapper used by in-memory tests and single-file scans.
#[cfg(test)]
pub(crate) fn resolve_project_wide_calls(
    graph: &mut ArchitectureGraph,
    unresolved: Vec<UnresolvedCall>,
    unit_scopes: Vec<UnitScope>,
    use_decls: HashMap<String, Vec<UseDecl>>,
    local_use_decls: Vec<(UnitId, UseDecl, Option<SourceScope>)>,
) -> Vec<CallEvidence> {
    resolve_project_wide_calls_with_crates(
        graph,
        unresolved,
        ResolveFacts {
            unit_scopes,
            use_decls,
            local_use_decls,
            local_bindings: Vec::new(),
            field_types: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
            name_facts: HashMap::new(),
            field_files: Vec::new(),
            references: Vec::new(),
            go_interfaces: HashMap::new(),
        },
        &CrateMap::path_only(),
        &HashMap::new(),
    )
}

/// Resolve call expressions project-wide using conservative sources: shallow
/// receiver types from written syntax (annotations, parameters, `impl` receiver,
/// struct fields, constructors, unique written return types, `clone` aliases,
/// and `Some(x)` over a written `Option<T>`), `{scope}::{name}` suffixes
/// (including `Type::method`), unique bare names, file-local `use` aliases, and
/// public module re-exports (named or glob). Ambiguity at any stage means no
/// edge — LORE never invents a dependency.
///
/// Crate names come from `crate_map`, which is Cargo-backed when metadata is
/// available. No crate name is guessed from a directory when Cargo supplied
/// one.
/// Call evidence only; used by tests that do not look at `reach`.
#[cfg(test)]
pub(crate) fn resolve_project_wide_calls_with_crates(
    graph: &mut ArchitectureGraph,
    unresolved: Vec<UnresolvedCall>,
    facts: ResolveFacts,
    crate_map: &CrateMap,
    go_package_names: &HashMap<String, String>,
) -> Vec<CallEvidence> {
    resolve_project_wide(graph, unresolved, facts, crate_map, go_package_names).evidence
}

pub(crate) fn resolve_project_wide(
    graph: &mut ArchitectureGraph,
    mut unresolved: Vec<UnresolvedCall>,
    facts: ResolveFacts,
    crate_map: &CrateMap,
    go_package_names: &HashMap<String, String>,
) -> ResolveOutput {
    let ResolveFacts {
        unit_scopes,
        use_decls,
        local_use_decls,
        local_bindings,
        field_types,
        function_returns,
        return_bindings,
        option_types,
        pattern_bindings,
        name_facts,
        field_files,
        references,
        go_interfaces,
    } = facts;
    let index = build_call_index(graph, &unit_scopes, crate_map);
    let files = caller_files(graph);
    let binder = Binder::new(graph, &unit_scopes, &use_decls, &name_facts, crate_map);
    // Rust `impl Trait for Type` edges are proven here, where both names can
    // be bound in the module that wrote the impl.
    for (ty, tr) in binder.proven_impls() {
        if let Err(err) = graph.add_edge(ty, tr, EdgeKind::Implements) {
            eprintln!("warn: skip impl edge: {err}");
        }
    }
    let mut locals_by_caller: LocalUses = HashMap::new();
    for (unit_id, decl, scope) in local_use_decls {
        locals_by_caller
            .entry(unit_id)
            .or_default()
            .push((decl, scope));
    }
    let mut field_types = field_types;
    let mut function_returns = function_returns;
    let mut return_bindings = return_bindings;
    let mut option_types = option_types;
    let proven_unit_struct_names: HashSet<String> = graph
        .units()
        .filter(|u| matches!(u.kind, UnitKind::Struct | UnitKind::Enum))
        .map(|u| u.name.clone())
        .collect();
    let mut local_bindings = local_bindings;
    // Before `retain_bound_type_facts`, which drops fields and leaves
    // `field_files` no longer parallel.
    crate::call_graph::resolve_go::qualify_go_library_types(
        &mut function_returns,
        &mut field_types,
        &mut local_bindings,
        &field_files,
        &use_decls,
        &files,
        crate_map,
    );
    retain_bound_type_facts(
        &binder,
        &locals_by_caller,
        &mut local_bindings,
        &mut field_types,
        &field_files,
        &mut function_returns,
        &mut return_bindings,
        &mut option_types,
    );
    let mut type_units: HashMap<String, Vec<String>> = HashMap::new();
    for unit in graph.units().filter(|u| {
        matches!(
            u.kind,
            UnitKind::Struct | UnitKind::Enum | UnitKind::Trait | UnitKind::TypeAlias
        )
    }) {
        type_units
            .entry(unit.name.clone())
            .or_default()
            .push(unit.file_path.clone());
    }
    let go_library = crate::call_graph::go_library::load_go_library_facts(&use_decls, crate_map);
    function_returns.extend(go_library.method_returns);
    field_types.extend(go_library.fields);
    crate::call_graph::resolve_go::add_go_qualified_method_returns(
        &mut function_returns,
        &type_units,
        &use_decls,
        &files,
        crate_map,
    );
    inject_go_cross_package_return_bindings(
        &mut local_bindings,
        &function_returns,
        &go_library.fn_returns,
        &return_bindings,
        &use_decls,
        &files,
        crate_map,
    );
    let types = TypeEnv::new(
        TypeFacts {
            bindings: local_bindings,
            fields: field_types,
            function_returns,
            return_bindings,
            option_types,
            pattern_bindings,
        },
        &unit_scopes,
        &proven_unit_struct_names,
    );

    let parser_scopes: HashMap<UnitId, String> = unit_scopes
        .iter()
        .map(|s| (s.unit_id.clone(), s.scope.clone()))
        .collect();
    let mut module_scopes: HashMap<UnitId, String> = HashMap::new();
    let mut self_scopes: HashMap<UnitId, String> = HashMap::new();
    for unit in graph.units() {
        if !matches!(unit.kind, UnitKind::Function | UnitKind::Method) {
            continue;
        }
        let parser_scope = parser_scopes
            .get(&unit.id)
            .map(String::as_str)
            .unwrap_or("");
        let file_scope = file_module_segments(&unit.file_path, crate_map).join("::");
        let module = if unit.kind == UnitKind::Function && !parser_scope.is_empty() {
            parser_scope.to_string()
        } else {
            file_scope
        };
        module_scopes.insert(unit.id.clone(), module);
        if unit.kind == UnitKind::Method {
            self_scopes.insert(unit.id.clone(), parser_scope.to_string());
        }
    }

    // Body-local imports are attached to their enclosing unit and shadow
    // file-level imports with the same alias. Keeping this index outside the
    // IR preserves the frozen `SemanticUnit` schema. File-level imports are
    // visible only when their inline-module path is a prefix of the caller's
    // module scope: a `pub use` inside `mod api { ... }` must not leak as a
    // bare alias into sibling modules.
    let aliases_by_caller: HashMap<UnitId, Vec<(UseDecl, Option<SourceScope>)>> = files
        .iter()
        .map(|(unit_id, file)| {
            let mut decls = locals_by_caller.get(unit_id).cloned().unwrap_or_default();
            let caller_mod = module_scopes.get(unit_id).map(String::as_str).unwrap_or("");
            let caller_segs: Vec<&str> = if caller_mod.is_empty() {
                Vec::new()
            } else {
                caller_mod.split("::").collect()
            };
            if let Some(file_decls) = use_decls.get(file) {
                for decl in file_decls {
                    let mp = &decl.module_path;
                    let visible = mp.len() <= caller_segs.len()
                        && mp.iter().zip(caller_segs.iter()).all(|(a, b)| a == b);
                    if visible {
                        decls.push((decl.clone(), None));
                    }
                }
            }
            (unit_id.clone(), decls)
        })
        .collect();

    // Group file-level *public* `use` declarations by every module name that
    // can reach them, including crate-qualified keys. A `crate` marker is
    // rewritten to the declaring crate's real name, otherwise a re-export in
    // crate A would resolve through an index key shared with crate B.
    // `module_path` matters: `pub use` inside `mod api { ... }` is reachable as
    // `api::item`, not as a crate-root item.
    let mut reexports: HashMap<String, Vec<UseDecl>> = HashMap::new();
    for (file, decls) in &use_decls {
        let crate_name = crate_map.crate_of_file(file);
        let file_mods = file_module_segments(file, crate_map);
        for decl in decls.iter().filter(|decl| decl.is_pub) {
            let mut decl = decl.clone();
            if decl.path.first().map(String::as_str) == Some("crate") {
                if let Some(crate_name) = &crate_name {
                    decl.path[0] = crate_name.clone();
                }
            }
            let mut full_module = file_mods.clone();
            full_module.extend(decl.module_path.iter().cloned());
            let mkeys = module_keys(&full_module);
            let mut keys: Vec<String> = Vec::new();
            if let Some(crate_name) = &crate_name {
                if mkeys.is_empty() {
                    keys.push(crate_name.clone());
                } else {
                    for module in &mkeys {
                        keys.push(format!("{}::{}", crate_name, module));
                    }
                }
            }
            keys.extend(mkeys);
            let mut unique = Vec::new();
            for key in keys {
                if !unique.contains(&key) {
                    unique.push(key);
                }
            }
            for key in unique {
                reexports.entry(key).or_default().push(decl.clone());
            }
        }
    }

    // Name-only proxy surface for `lore suggest`. It uses the same written
    // `impl` receiver facts as typed resolution, but is never consulted by
    // resolution: a call has to be plain and untyped, and the method name must
    // have exactly one written owner. A second owner removes the suggestion.
    let proxy_receivers: HashMap<&UnitId, &str> = unit_scopes
        .iter()
        .filter_map(|scope| {
            scope
                .receiver_scope
                .as_deref()
                .map(|receiver| (&scope.unit_id, receiver))
        })
        .collect();
    let mut owners_by_method: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut targets_by_owner: HashMap<(String, String), BTreeSet<String>> = HashMap::new();
    for unit in graph.units() {
        if unit.kind != UnitKind::Method {
            continue;
        }
        if let Some(owner) = proxy_receivers.get(&unit.id) {
            owners_by_method
                .entry(unit.name.clone())
                .or_default()
                .insert((*owner).to_string());
            targets_by_owner
                .entry((unit.name.clone(), (*owner).to_string()))
                .or_default()
                .insert(unit.id.as_str().to_string());
        }
    }

    // Deterministic order independent of the file walk. `source_span` keeps
    // distinct call sites apart: two identical calls in different blocks can
    // resolve differently because body-local `use` declarations are scoped.
    unresolved.sort_by(|a, b| {
        a.caller_id
            .as_str()
            .cmp(b.caller_id.as_str())
            .then_with(|| a.source_span.cmp(&b.source_span))
            .then_with(|| a.callee_name.cmp(&b.callee_name))
            .then_with(|| a.qualifiers.cmp(&b.qualifiers))
            .then_with(|| a.is_field_call.cmp(&b.is_field_call))
            .then_with(|| a.receiver.cmp(&b.receiver))
            .then_with(|| {
                a.scope
                    .map(|s| (s.start, s.end))
                    .cmp(&b.scope.map(|s| (s.start, s.end)))
            })
    });
    unresolved.dedup();

    let ctx = ResolveCtx {
        index: &index,
        files: &files,
        module_scopes: &module_scopes,
        self_scopes: &self_scopes,
        aliases_by_caller: &aliases_by_caller,
        reexports: &reexports,
        crate_map,
        go_package_names,
        types: &types,
    };

    let go_dispatch = GoDispatch::new(graph, &unit_scopes, &go_interfaces, go_package_names);

    // References go through the same lookup and name binding as calls. They
    // differ only in where the result is recorded: `reach`, never `Calls`.
    let mut references = references;
    references.sort_by(|a, b| {
        a.caller_id
            .as_str()
            .cmp(b.caller_id.as_str())
            .then_with(|| a.start.cmp(&b.start))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.qualifiers.cmp(&b.qualifiers))
            .then_with(|| a.kind.cmp(&b.kind))
    });
    references.dedup();
    // Method calls written inside macro tokens: no receiver type is known, so
    // each reaches every workspace Rust method of that name (sound for code in
    // the workspace; methods of external types are not covered).
    let mut reach_edges: Vec<ReachEdge> = Vec::new();
    {
        let mut methods_by_name: HashMap<&str, Vec<&UnitId>> = HashMap::new();
        for unit in graph.units() {
            if unit.kind == UnitKind::Method && unit.file_path.ends_with(".rs") {
                methods_by_name
                    .entry(unit.name.as_str())
                    .or_default()
                    .push(&unit.id);
            }
        }
        for reference in references
            .iter()
            .filter(|r| r.kind == ReferenceKind::MacroMethod)
        {
            for target in methods_by_name
                .get(reference.name.as_str())
                .into_iter()
                .flatten()
            {
                if **target != reference.caller_id {
                    reach_edges.push(ReachEdge {
                        from: reference.caller_id.as_str().to_string(),
                        to: target.as_str().to_string(),
                        kind: "macro_tokens".to_string(),
                    });
                }
            }
        }
        references.retain(|r| r.kind != ReferenceKind::MacroMethod);
    }
    let work: Vec<(UnresolvedCall, Option<ReferenceKind>)> = unresolved
        .into_iter()
        .map(|call| (call, None))
        .chain(references.into_iter().map(|reference| {
            (
                UnresolvedCall {
                    callee_name: reference.name,
                    qualifiers: reference.qualifiers,
                    is_field_call: false,
                    caller_id: reference.caller_id,
                    receiver: None,
                    scope: reference.scope,
                    source_span: Some((reference.start, reference.start)),
                    scheduled: false,
                },
                Some(reference.kind),
            )
        }))
        .collect();

    let mut evidence = Vec::new();
    let mut unresolved_references: Vec<(CallEvidence, &'static str)> = Vec::new();
    for (call, reference_kind) in work {
        let mut lookups = Vec::new();
        if call.scheduled {
            lookups.push(Lookup::attempted(
                LookupTier::Scheduled,
                vec![call.callee_name.clone()],
                0,
            ));
        }
        let call_start = call.source_span.map(|(s, _)| s);
        let receiver_lookup = call.receiver.as_deref().map(|receiver| {
            types.receiver_lookup(&call.caller_id, receiver, call.scope, call_start)
        });
        let receiver_conflict = matches!(receiver_lookup, Some(ReceiverLookup::Conflict));
        let receiver_unproven = matches!(receiver_lookup, Some(ReceiverLookup::Unproven));
        let receiver_hint = match &receiver_lookup {
            Some(ReceiverLookup::Known(fact)) => Some(fact.clone()),
            _ => None,
        };
        let mut candidates = candidate_ids(
            &call,
            &ctx,
            receiver_hint.as_ref(),
            receiver_conflict,
            receiver_unproven,
            &mut lookups,
        );
        // Proof step for Rust callers: the indices above propose candidates by
        // name; a candidate stays only when the written name binds to it.
        if !candidates.is_empty() && binder.governs(&call.caller_id) {
            let site = CallSite {
                caller: &call.caller_id,
                local_uses: visible_local_uses(&locals_by_caller, &call.caller_id, call.scope),
            };
            let proposed = candidates.len();
            candidates.retain(|candidate| {
                if call.is_field_call {
                    receiver_hint
                        .as_ref()
                        .is_some_and(|hint| binder.admits_method(hint.source, &site, candidate))
                } else {
                    binder.admits_path_call(&call.qualifiers, &call.callee_name, &site, candidate)
                }
            });
            if candidates.len() < proposed {
                lookups.push(Lookup::attempted(
                    LookupTier::NameBindingRefused,
                    vec![call.callee_name.clone()],
                    candidates.len(),
                ));
            }
        }
        // The key-based tiers do not model every valid path (`use super::*`
        // reaching a private parent item, for one). When they found nothing,
        // a path that name binding resolves to exactly one declared function
        // is itself the proof.
        // An earlier tier that refused on purpose (the callee name is a local
        // binding, for instance) is final: the binder only knows module-level
        // names and must not override a body-level shadow.
        let refused_on_purpose = lookups
            .iter()
            .any(|lookup| format!("{:?}", lookup.tier).ends_with("Refused"));
        if candidates.is_empty()
            && !call.is_field_call
            && !receiver_conflict
            && !refused_on_purpose
            && binder.governs(&call.caller_id)
        {
            let site = CallSite {
                caller: &call.caller_id,
                local_uses: visible_local_uses(&locals_by_caller, &call.caller_id, call.scope),
            };
            if let Some(target) =
                binder.resolve_function(&call.qualifiers, &call.callee_name, &site)
            {
                let mut written = call.qualifiers.clone();
                written.push(call.callee_name.clone());
                lookups.push(Lookup::attempted(
                    LookupTier::NameBinding,
                    vec![written.join("::")],
                    1,
                ));
                candidates.insert(target);
            }
        }
        let mut candidate_names: Vec<String> = candidates
            .iter()
            .map(|id| id.as_str().to_string())
            .collect();
        candidate_names.sort();

        let caller_file_for_reach = files.get(&call.caller_id).map(String::as_str);
        if let Some(kind) = reference_kind {
            // A reference to several same-named items reaches each of them.
            for target in &candidate_names {
                if target != call.caller_id.as_str() {
                    reach_edges.push(ReachEdge {
                        from: call.caller_id.as_str().to_string(),
                        to: target.clone(),
                        kind: reference_kind_label(kind).to_string(),
                    });
                }
            }
        } else if call.is_field_call {
            // Dynamic dispatch: the targets are a set, so none is a `Calls`
            // edge. List every workspace implementation in `reach`.
            let mut targets: Vec<(UnitId, &'static str)> = Vec::new();
            let simple_receiver = call.receiver.as_deref().filter(|r| is_simple_receiver(r));
            if binder.governs(&call.caller_id) {
                if let Some(receiver) = simple_receiver {
                    let traits: Vec<String> = if receiver == "self" {
                        // A trait's default method calling a sibling method.
                        binder
                            .declaring_trait(&call.caller_id)
                            .map(|t| vec![t.as_str().to_string()])
                            .unwrap_or_default()
                    } else {
                        match types.local_lookup(&call.caller_id, receiver, call.scope, call_start)
                        {
                            ReceiverLookup::Known(fact) => fact
                                .type_name
                                .strip_prefix(TRAIT_RECEIVER_ID)
                                .map(|ids| ids.split('+').map(str::to_string).collect())
                                .unwrap_or_default(),
                            _ => Vec::new(),
                        }
                    };
                    for trait_id in &traits {
                        for target in binder.trait_dispatch_targets(trait_id, &call.callee_name) {
                            targets.push((target, "trait_dispatch"));
                        }
                    }
                }
            } else if let (Some(file), Some(hint)) = (
                caller_file_for_reach.filter(|f| f.ends_with(".go")),
                receiver_hint.as_ref(),
            ) {
                for target in go_dispatch.targets(file, &hint.type_name, &call.callee_name) {
                    targets.push((target, "interface_dispatch"));
                }
            }
            targets.retain(|(target, _)| *target != call.caller_id && !candidates.contains(target));
            if !targets.is_empty() {
                lookups.push(Lookup::attempted(
                    LookupTier::Dispatch,
                    vec![call.callee_name.clone()],
                    targets.len(),
                ));
            }
            for (target, kind) in targets {
                reach_edges.push(ReachEdge {
                    from: call.caller_id.as_str().to_string(),
                    to: target.as_str().to_string(),
                    kind: kind.to_string(),
                });
            }
        }

        let chosen = if candidates.len() == 1 {
            candidates.iter().next().cloned()
        } else {
            None
        };
        let decision = match candidates.len() {
            0 => Decision::NoCandidates,
            1 if chosen.as_ref() == Some(&call.caller_id) => Decision::Recursive,
            1 => Decision::Edge,
            _ => Decision::Ambiguous,
        };
        let bare_name_refused = lookups
            .iter()
            .any(|lookup| is_bare_name_refused_tier(&lookup.tier));
        let caller_file = files.get(&call.caller_id).map(String::as_str);
        let caller_crate = caller_file.and_then(|file| crate_map.crate_of_file(file));
        let target_crate = chosen
            .as_ref()
            .and_then(|id| files.get(id))
            .and_then(|file| crate_map.crate_of_file(file));

        let proxy_candidates = if call.is_field_call
            && receiver_hint.is_none()
            && !receiver_conflict
            && call.receiver.as_deref().is_some_and(is_simple_receiver)
            && !needs_receiver_type(&call.callee_name)
        {
            owners_by_method
                .get(&call.callee_name)
                .filter(|owners| owners.len() == 1)
                .and_then(|owners| {
                    let owner = owners.iter().next()?;
                    let targets =
                        targets_by_owner.get(&(call.callee_name.clone(), owner.clone()))?;
                    Some(
                        targets
                            .iter()
                            .map(|target| ProxyCandidate {
                                target: target.clone(),
                                owner_type: owner.clone(),
                                method: call.callee_name.clone(),
                            })
                            .collect(),
                    )
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };

        let mut edge_added = false;
        if decision == Decision::Edge && reference_kind.is_none() {
            let to = chosen.clone().expect("one candidate checked above");
            match graph.add_edge(call.caller_id.clone(), to, EdgeKind::Calls) {
                Ok(_) => edge_added = true,
                Err(err) => eprintln!("warn: skip call edge: {err}"),
            }
        }

        let receiver_source = receiver_hint
            .as_ref()
            .map(|hint| hint.source.as_str().to_string());
        let fact_link = FactLink::from_source(receiver_source.as_deref());

        let mut ev = CallEvidence {
            decision,
            from: call.caller_id.as_str().to_string(),
            to: chosen.map(|id| id.as_str().to_string()),
            callee: call.callee_name.clone(),
            qualifiers: call.qualifiers.clone(),
            is_field_call: call.is_field_call,
            resolution: if receiver_conflict || receiver_unproven {
                Resolution::Refused
            } else {
                match (call.is_field_call, &receiver_hint) {
                    (_, Some(_)) => Resolution::Inferred,
                    (true, None) if bare_name_refused => Resolution::Refused,
                    (true, None) => Resolution::Heuristic,
                    (false, None) => Resolution::Exact,
                }
            },
            receiver: call.receiver.clone(),
            receiver_type: receiver_hint
                .as_ref()
                .map(|hint| evidence_type_head(&hint.type_name)),
            receiver_source,
            fact_link,
            candidates: candidate_names,
            lookups,
            caller_crate,
            target_crate,
            crate_source: crate_map.source_of_file(caller_file.unwrap_or("")),
            proxy_candidates,
            edge_added,
            refusal_code: None,
            missing_fact: None,
            explain: None,
        };
        ev.attach_explain();
        match reference_kind {
            None => evidence.push(ev),
            Some(kind) if ev.candidates.is_empty() => {
                unresolved_references.push((ev, reference_kind_label(kind)));
            }
            Some(_) => {}
        }
    }
    let baseline = baseline_decisions(&evidence);
    dump_baseline_decisions(&baseline);
    reach_edges.sort();
    reach_edges.dedup();
    ResolveOutput {
        evidence,
        reach_edges,
        unresolved_references,
    }
}

#[cfg(test)]
#[path = "resolve_tests.rs"]
mod tests;
