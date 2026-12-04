//! Deterministic key builders and priority tiers for call resolution.

use std::collections::HashSet;

use lore_ir::UnitId;

use super::evidence::{Lookup, LookupTier};
use super::identity::CrateMap;
use super::index::CallIndex;

/// Normalize a raw scope into identifier-like segments. The `#hash` suffix
/// used for repeated `impl` headers is stripped so `Type#abc::method` is
/// reachable through the canonical `Type::method` key.
pub(crate) fn scope_segments(scope: &str) -> Vec<String> {
    scope
        .split("::")
        .filter(|s| !s.is_empty())
        .map(|s| s.split('#').next().unwrap_or(s).to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// All scoped keys for a unit: every suffix of its scope, longest first.
/// For scope `m::Type::Trait` and name `run`, this yields
/// `m::Type::Trait::run`, `Type::Trait::run`, and `Trait::run`.
pub(crate) fn scope_keys(scope: &str, name: &str) -> Vec<String> {
    let segments = scope_segments(scope);
    (1..=segments.len())
        .map(|n| {
            let start = segments.len() - n;
            format!("{}::{}", segments[start..].join("::"), name)
        })
        .collect()
}

/// Scoped keys for a full call path whose last segment is the callee.
/// A path of length 1 has no scope and therefore no scoped key; qualified
/// calls never collapse to a bare-name lookup.
pub(crate) fn path_keys(path: &[String]) -> Vec<String> {
    if path.len() < 2 {
        return Vec::new();
    }
    let name = &path[path.len() - 1];
    let scope = &path[..path.len() - 1];
    (1..=scope.len())
        .map(|n| {
            let start = scope.len() - n;
            format!("{}::{}", scope[start..].join("::"), name)
        })
        .collect()
}

/// Crate-qualified key for a function. Emits only the full module path:
/// `a::m::f` for module `m`, or `a::f` for a crate-root function. Suffixes
/// that drop leading module segments create false cross-package collisions;
/// re-exports and scoped lookups handle legitimate short paths separately.
pub(crate) fn crate_keys(crate_name: &str, module: &[String], name: &str) -> Vec<String> {
    let mut segments = vec![crate_name.to_string()];
    segments.extend_from_slice(module);
    segments.push(name.to_string());
    vec![segments.join("::")]
}

/// All suffix keys for a module path, longest first. A file at `src/a/b.rs`
/// contributes `a::b` then `b`, so a re-export can be found through either
/// the full module path or a shorter suffix.
pub(crate) fn module_keys(path: &[String]) -> Vec<String> {
    (1..=path.len())
        .rev()
        .map(|n| path[path.len() - n..].join("::"))
        .collect()
}

/// Turn syntactic path markers into real scope segments.
///
/// `crate::foo()` is a root-relative call, not a call into a module named
/// `crate`; `self::` refers to the caller's module, `Self::` to its type, and
/// each `super::` pops one module segment. When no meaningful qualifier
/// remains, the call is treated as bare (safe: the marker carried no scope
/// detail).
pub(crate) fn effective_qualifiers(
    qualifiers: &[String],
    module_scope: &str,
    self_scope: &str,
) -> (Vec<String>, bool) {
    let mut rest = qualifiers.to_vec();
    let mut base: Option<Vec<String>> = None;
    let mut supers = 0usize;
    while let Some(first) = rest.first().cloned() {
        match first.as_str() {
            "crate" => {
                base = Some(Vec::new());
                supers = 0;
                rest.remove(0);
            }
            "self" => {
                base = Some(scope_segments(module_scope));
                supers = 0;
                rest.remove(0);
            }
            "Self" => {
                base = Some(scope_segments(self_scope));
                supers = 0;
                rest.remove(0);
            }
            "super" => {
                if base.is_none() {
                    base = Some(scope_segments(module_scope));
                }
                supers += 1;
                rest.remove(0);
            }
            _ => break,
        }
    }
    let mut segments = base.unwrap_or_default();
    for _ in 0..supers {
        segments.pop();
    }
    // A leading alias was already expanded by the caller; only real scope
    // segments remain in `rest`.
    segments.extend(rest);
    let empty = segments.is_empty();
    (segments, empty)
}

/// Scoped candidates in strict priority tiers. The caller's own crate wins,
/// then the exact as-written path (for cross-crate calls such as
/// `b::components::render()`), then the legacy suffix keys. Stopping at the
/// first non-empty tier prevents a same-named item in another crate from
/// turning a clear local resolution into an ambiguity.
pub(crate) fn extend_scoped_candidates(
    path: &[String],
    caller_crate: Option<&str>,
    index: &CallIndex,
    crate_map: &CrateMap,
    out: &mut HashSet<UnitId>,
    trace: &mut Vec<Lookup>,
    tier_override: Option<LookupTier>,
) {
    // Standard library paths (`std::*`, `core::*`, `alloc::*`) never resolve to
    // workspace items unless the workspace itself defines a crate of that name.
    // Without this guard, `ScopeSuffix` could bind `std::fs::read` to an
    // unrelated local `fs::read` and silently bypass `[capability_rules]`.
    if path.first().is_some_and(|first| {
        matches!(first.as_str(), "std" | "core" | "alloc") && !index.crates.contains(first)
    }) {
        return;
    }

    // If the as-written path starts with a *different* crate that exists in
    // the index, the caller-crate tier must not silently hide it. Both tiers
    // are searched and their candidates are unioned: an explicit `b::m::f()`
    // that also matches `a::b::m::f()` is genuinely ambiguous, not a reason
    // to invent an edge to the wrong crate.
    let names_foreign_crate = path
        .first()
        .is_some_and(|first| caller_crate != Some(first.as_str()) && index.crates.contains(first));

    for (tier, keys) in scoped_tiers(path, caller_crate, crate_map) {
        let label = tier_override.unwrap_or(tier);
        let mut found = HashSet::new();
        for key in &keys {
            if let Some(ids) = index.scoped.get(key) {
                found.extend(ids.iter().cloned());
            }
        }
        trace.push(Lookup::attempted(label, keys, found.len()));
        if !found.is_empty() {
            out.extend(found);
            if !(names_foreign_crate && tier == LookupTier::CallerCratePath) {
                return;
            }
        }
    }
}

/// Priority tiers of scoped keys for one as-written path. Each tier carries
/// the evidence label that explains why it was searched.
pub(crate) fn scoped_tiers(
    path: &[String],
    caller_crate: Option<&str>,
    crate_map: &CrateMap,
) -> Vec<(LookupTier, Vec<String>)> {
    let mut tiers = Vec::new();
    let stripped: &[String] = if path.first().map(String::as_str) == Some("crate") {
        &path[1..]
    } else {
        path
    };

    if let Some(crate_name) = caller_crate {
        let crate_segments: Vec<&str> = crate_name.split("::").collect();
        let starts_with_crate = stripped.len() >= crate_segments.len()
            && crate_segments
                .iter()
                .zip(stripped.iter())
                .all(|(a, b)| a == b);
        if stripped.len() >= 2 && !starts_with_crate {
            let mut full = vec![crate_name.to_string()];
            full.extend_from_slice(stripped);
            tiers.push((LookupTier::CallerCratePath, vec![full.join("::")]));
        }
    }

    if path.len() >= 2 {
        tiers.push((LookupTier::WrittenPath, vec![path.join("::")]));
    }
    // Go module import paths are exact; suffix fallback can wrongly match by
    // short package suffix across module boundaries. A domain-like first segment
    // (e.g. example.com) is treated conservatively as module-qualified.
    let is_go_module_path = crate_map.path_starts_with_go_module(path)
        || crate_map.path_starts_with_go_module(stripped)
        || path.first().is_some_and(|s| s.contains('.'))
        || stripped.first().is_some_and(|s| s.contains('.'));
    if !is_go_module_path {
        let suffixes = path_keys(path);
        if !suffixes.is_empty() {
            tiers.push((LookupTier::ScopeSuffix, suffixes));
        }
    }
    tiers
}

/// Candidate keys for a re-exporting module.
///
/// For an explicitly foreign path (`b::m::item()` called from crate `a`) only
/// the as-written crate path may be followed. Trying the caller's crate or a
/// bare module suffix would let `a::m` re-export an unrelated `a` item and
/// report a cross-crate call as `exact` to the wrong target.
pub(crate) fn reexport_keys(
    module: &str,
    caller_crate: Option<&str>,
    foreign_crate: Option<&str>,
) -> Vec<String> {
    if let Some(foreign) = foreign_crate {
        if module == foreign || module.starts_with(&format!("{}::", foreign)) {
            return vec![module.to_string()];
        }
        return Vec::new();
    }
    let mut keys = Vec::new();
    if let Some(crate_name) = caller_crate {
        keys.push(format!("{}::{}", crate_name, module));
    }
    keys.push(module.to_string());
    keys
}
