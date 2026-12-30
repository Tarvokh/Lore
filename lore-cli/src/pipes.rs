//! `lore pipes`: strip a codebase naked and reveal its verified external library
//! communication pipes (direct + transitive via Tarjan SCC + Bitset propagation,
//! plus BFS shortest proof chains).
//!
//! Strictly outside the frozen IR (`lore-ir`): derived only from syntax-proven
//! `use`/`import` declarations and `call_evidence` edges. No keyword guessing.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::Path;

use lore_parser::UseDecl;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::call_graph::CallEvidence;
use crate::error::CliError;

/// One syntax-proven external library call from a workspace unit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct ExternalCall {
    /// Calling workspace unit ID.
    pub from: String,
    /// Verified external library/module path (e.g. `std::fs`, `serde_json`, `net/http`).
    pub library: String,
    /// Called symbol name (e.g. `read_to_string`, `ListenAndServe`).
    pub symbol: String,
    /// Empty for a call. Otherwise how the symbol was written without being
    /// called directly: `path_reference` (`let f = std::fs::remove_file`),
    /// `macro_tokens` (inside a macro invocation) or `dot_import`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub via: String,
}

/// External symbols named by references that bound to no workspace unit.
/// The same extraction as for calls; each result is tagged with how the
/// reference was written, and one already present as a call is dropped.
pub(crate) fn extend_with_references(
    calls: Vec<ExternalCall>,
    references: &[(CallEvidence, &'static str)],
    use_decls: &HashMap<String, Vec<UseDecl>>,
    local_use_decls: &HashMap<String, Vec<UseDecl>>,
    unit_files: &HashMap<String, String>,
    workspace_packages: &[String],
) -> Vec<ExternalCall> {
    let mut all: BTreeSet<ExternalCall> = calls.into_iter().collect();
    for kind in ["path_reference", "macro_tokens"] {
        let evidence: Vec<CallEvidence> = references
            .iter()
            .filter(|(_, k)| *k == kind)
            .map(|(ev, _)| ev.clone())
            .collect();
        for mut found in extract_external_calls(
            &evidence,
            use_decls,
            local_use_decls,
            unit_files,
            workspace_packages,
            workspace_packages,
        ) {
            // A glob import only "exposes" a library to an unresolved call.
            // A reference is not a call, so that rule does not carry over.
            if found.symbol == "*" {
                continue;
            }
            // A bare name written as a value (`f(i)`) is a variable read, not
            // code that runs. A method value (`h.ServeHTTP`) may run later.
            if kind == "path_reference"
                && found.library == UNKNOWN_LIBRARY
                && !found.symbol.contains('.')
            {
                continue;
            }
            let already_called = all.iter().any(|c| {
                c.from == found.from && c.library == found.library && c.symbol == found.symbol
            });
            if !already_called {
                found.via = kind.to_string();
                all.insert(found);
            }
        }
    }
    all.into_iter().collect()
}

/// Extract deterministic, syntax-proven external library calls from `call_evidence`
/// and file-level `use_decls` without modifying the frozen IR.
pub(crate) fn extract_external_calls(
    call_evidence: &[CallEvidence],
    use_decls: &HashMap<String, Vec<UseDecl>>,
    local_use_decls: &HashMap<String, Vec<UseDecl>>,
    unit_files: &HashMap<String, String>,
    workspace_packages: &[String],
    go_module_roots: &[String],
) -> Vec<ExternalCall> {
    let ws_rust_roots: BTreeSet<String> = workspace_packages
        .iter()
        .map(|p| p.replace('-', "_"))
        .collect();
    let norm_go_roots: Vec<String> = go_module_roots
        .iter()
        .map(|m| m.replace("::", "/"))
        .collect();
    let mut found: BTreeSet<ExternalCall> = BTreeSet::new();

    for ev in call_evidence {
        if ev.edge_added {
            continue;
        }
        let Some(caller_file) = unit_files.get(&ev.from) else {
            continue;
        };
        let is_go = caller_file.ends_with(".go");

        // Gather both function-local `use` declarations and file-level `use` declarations.
        let mut combined_decls: Vec<&UseDecl> = Vec::new();
        if let Some(ldecls) = local_use_decls.get(&ev.from) {
            combined_decls.extend(ldecls.iter());
        }
        if let Some(fdecls) = use_decls.get(caller_file) {
            combined_decls.extend(fdecls.iter());
        }

        // Case M: a method on a receiver whose type is proven and written as a
        // library type: Go `t *testing.T` -> `t.Errorf()` uses `testing`; Rust
        // `f: File` with `use std::fs::File` -> `f.sync_all()` uses `std::fs`.
        // The method may run code of that library, so the library is reached.
        if ev.is_field_call && ev.qualifiers.is_empty() {
            if let Some(library) =
                receiver_type_library(ev, is_go, &combined_decls, &ws_rust_roots, &norm_go_roots)
            {
                let type_name = ev.receiver_type.as_deref().unwrap_or_default();
                let short = type_name.rsplit(['.', ':']).next().unwrap_or(type_name);
                found.insert(ExternalCall {
                    from: ev.from.as_str().to_string(),
                    library,
                    symbol: format!("{short}.{}", ev.callee),
                    via: "receiver_type".to_string(),
                });
            } else if call_target_unknown(ev) {
                found.insert(unknown_call(ev));
            }
            continue;
        }
        // A call through a function value (`f()` with `f` a local or a
        // parameter) runs code Lore cannot name.
        if ev.qualifiers.is_empty() && (call_target_unknown(ev) || go_value_call(ev, is_go)) {
            found.insert(unknown_call(ev));
            continue;
        }

        // Case A: bare direct symbol import in Rust (`use std::fs::read_to_string;`
        // or `use std::fs::read_to_string as grab;`) where `ev.qualifiers` is empty.
        if ev.qualifiers.is_empty() {
            if is_go || ev.is_field_call {
                continue;
            }
            let matching: Vec<&UseDecl> = combined_decls
                .iter()
                .copied()
                .filter(|d| !d.is_glob && d.alias == ev.callee && d.path.len() >= 2)
                .collect();
            if matching.is_empty() {
                // External glob imports (`use std::fs::*;` or `use serde_json::*;`)
                // syntactically expose that library to unresolved bare calls in this
                // file; record with symbol `*` so capability rules catch them.
                for g in combined_decls
                    .iter()
                    .copied()
                    .filter(|d| d.is_glob && !d.path.is_empty())
                {
                    let root = g.path[0].as_str();
                    if matches!(root, "crate" | "self" | "super") || ws_rust_roots.contains(root) {
                        continue;
                    }
                    let library = if g.path.len() >= 2 {
                        format!("{}::{}", g.path[0], g.path[1])
                    } else {
                        g.path[0].clone()
                    };
                    found.insert(ExternalCall {
                        from: ev.from.as_str().to_string(),
                        library,
                        symbol: "*".to_string(),
                        via: String::new(),
                    });
                }
                continue;
            }
            let decl = matching[0];
            let root = decl.path[0].as_str();
            if matches!(root, "crate" | "self" | "super") || ws_rust_roots.contains(root) {
                continue;
            }
            let library = if decl.path.len() >= 3 {
                format!("{}::{}", decl.path[0], decl.path[1])
            } else {
                decl.path[0].clone()
            };
            let symbol = decl
                .path
                .last()
                .cloned()
                .unwrap_or_else(|| ev.callee.clone());
            found.insert(ExternalCall {
                from: ev.from.as_str().to_string(),
                library,
                symbol,
                via: String::new(),
            });
            continue;
        }

        let first = ev.qualifiers[0].as_str();

        let library = if !is_go && matches!(first, "std" | "core" | "alloc") {
            if ev.qualifiers.len() >= 2 {
                format!("{}::{}", ev.qualifiers[0], ev.qualifiers[1])
            } else {
                first.to_string()
            }
        } else if !combined_decls.is_empty() {
            let matching: Vec<&UseDecl> = combined_decls
                .iter()
                .copied()
                .filter(|d| !d.is_glob && d.alias == first && !d.path.is_empty())
                .collect();
            if matching.is_empty() {
                // Go `x.M()` where `x` is no import: `x` is a value (local,
                // parameter, field, package variable), so with no proven
                // edge the method that runs is unknown.
                if is_go && !ev.edge_added {
                    found.insert(unknown_call(ev));
                }
                continue;
            }
            let decl = matching[0];
            if is_go {
                let full_import = decl.path.join("/");
                if norm_go_roots
                    .iter()
                    .any(|m| full_import == *m || full_import.starts_with(&format!("{m}/")))
                {
                    continue;
                }
                full_import
            } else {
                let root = decl.path[0].as_str();
                if matches!(root, "crate" | "self" | "super") || ws_rust_roots.contains(root) {
                    continue;
                }
                if decl.path.len() >= 2 {
                    format!("{}::{}", decl.path[0], decl.path[1])
                } else {
                    decl.path[0].clone()
                }
            }
        } else {
            continue;
        };

        found.insert(ExternalCall {
            from: ev.from.as_str().to_string(),
            library,
            symbol: ev.callee.clone(),
            via: String::new(),
        });
    }

    found.into_iter().collect()
}

/// Library name for calls whose target Lore cannot determine. Capability
/// rules that reach it are reported as unproven instead of clean.
pub(crate) const UNKNOWN_LIBRARY: &str = "?";

use crate::call_graph::GO_QUALIFIED_TYPE;

/// Rule name of a capability rule with no proven violation that is still not
/// proven to hold (see [`UNKNOWN_LIBRARY`]).
pub(crate) const CAPABILITY_UNPROVEN: &str = "capability_unproven";

/// Is this unresolved call one whose callee could be any code? A method on a
/// receiver of unknown type (or of a known type whose method was not found,
/// e.g. promoted from an embedded library type), or a call of a function value.
fn call_target_unknown(ev: &CallEvidence) -> bool {
    if ev.edge_added {
        return false;
    }
    use crate::call_graph::{LookupTier, RefusalCode};
    // A method on a workspace interface or trait: every workspace
    // implementation is listed in `reach`, which capability rules follow.
    // (Implementations outside the workspace are not modelled.)
    if ev.lookups.iter().any(|l| l.tier == LookupTier::Dispatch) {
        return false;
    }
    if ev.is_field_call {
        return ev.receiver_type.is_none()
            || ev.refusal_code == Some(RefusalCode::TypedTargetNotFound);
    }
    ev.refusal_code == Some(RefusalCode::LocalBindingShadowsCallee)
}

/// Go's predeclared functions and types (the language spec's universe
/// block). A bare call to one of them is a builtin or a conversion.
const GO_PREDECLARED: &[&str] = &[
    "append",
    "cap",
    "clear",
    "close",
    "complex",
    "copy",
    "delete",
    "imag",
    "len",
    "make",
    "max",
    "min",
    "new",
    "panic",
    "print",
    "println",
    "real",
    "recover",
    "any",
    "bool",
    "byte",
    "comparable",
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

/// Go bare call `f()` with no workspace function `f`: `f` is a function
/// value (parameter, local, variable) or a conversion to a workspace type.
/// The first runs unknown code; the second is counted too (over-approximate).
fn go_value_call(ev: &CallEvidence, is_go: bool) -> bool {
    use crate::call_graph::RefusalCode;
    is_go
        && !ev.edge_added
        && !ev.is_field_call
        && ev.refusal_code == Some(RefusalCode::TargetNotFound)
        && !GO_PREDECLARED.contains(&ev.callee.as_str())
}

fn unknown_call(ev: &CallEvidence) -> ExternalCall {
    let receiver = ev
        .receiver
        .clone()
        .or_else(|| (!ev.qualifiers.is_empty()).then(|| ev.qualifiers.join(".")))
        .unwrap_or_default();
    ExternalCall {
        from: ev.from.as_str().to_string(),
        library: UNKNOWN_LIBRARY.to_string(),
        symbol: if receiver.is_empty() {
            format!("{}()", ev.callee)
        } else {
            format!("{receiver}.{}()", ev.callee)
        },
        via: "unknown_target".to_string(),
    }
}

/// The library that declares a call's proven receiver type, when that type
/// is written through an import of a library outside the workspace.
fn receiver_type_library(
    ev: &CallEvidence,
    is_go: bool,
    decls: &[&UseDecl],
    ws_rust_roots: &BTreeSet<String>,
    go_roots: &[String],
) -> Option<String> {
    let written = ev.receiver_type.as_deref()?;
    let written = written
        .trim_start_matches(['*', '&'])
        .trim_start_matches("mut ")
        .trim();
    let written = written.split('<').next().unwrap_or(written).trim();
    if is_go {
        if let Some(qualified) = written.strip_prefix(GO_QUALIFIED_TYPE) {
            // Resolved where the type was written; already outside the module.
            let (import, _) = qualified.rsplit_once('.')?;
            let in_workspace = go_roots
                .iter()
                .any(|m| import == m || import.starts_with(&format!("{m}/")));
            return (!in_workspace).then(|| import.to_string());
        }
        let (alias, type_name) = written.split_once('.')?;
        if alias.is_empty() || type_name.is_empty() || type_name.contains('.') {
            return None;
        }
        let decl = decls
            .iter()
            .find(|d| !d.is_glob && d.alias == alias && !d.path.is_empty())?;
        let import = decl.path.join("/");
        let in_workspace = go_roots
            .iter()
            .any(|m| import == *m || import.starts_with(&format!("{m}/")));
        return (!in_workspace).then_some(import);
    }
    let segments: Vec<&str> = written.split("::").map(str::trim).collect();
    let path: Vec<String> = if segments.len() >= 2 {
        segments.iter().map(|s| (*s).to_string()).collect()
    } else {
        let decl = decls
            .iter()
            .find(|d| !d.is_glob && d.alias == segments[0] && d.path.len() >= 2)?;
        decl.path.clone()
    };
    let root = path.first()?.as_str();
    if matches!(root, "crate" | "self" | "super") || ws_rust_roots.contains(root) {
        return None;
    }
    if !matches!(root, "std" | "core" | "alloc") && segments.len() >= 2 {
        // A written multi-segment path that is not std must come from an import.
        decls.iter().find(|d| !d.is_glob && d.alias == root)?;
    }
    Some(if path.len() >= 3 {
        format!("{}::{}", path[0], path[1])
    } else {
        path[0].clone()
    })
}

#[derive(Debug, Clone)]
struct UnitMeta {
    id: String,
    name: String,
    file_path: String,
}

/// Condensed graph + Bitset capability matrix over a scan snapshot.
pub(crate) struct PipeGraph {
    units: Vec<UnitMeta>,
    id_to_idx: HashMap<String, usize>,
    forward: Vec<Vec<usize>>,
    reverse: Vec<Vec<usize>>,
    /// Sorted unique external library names (`bit_idx -> library`).
    pub(crate) libraries: Vec<String>,
    /// Direct external calls per unit index: `unit_idx -> Vec<(lib_idx, symbol)>`.
    direct_ext: Vec<Vec<(usize, String)>>,
    /// Transitive capability BitSet per unit index (`Vec<u64>` of length `words`).
    trans_bits: Vec<Vec<u64>>,
    /// Edges of `forward` that are not proven calls, with their `reach`
    /// kind. Chains name the kind so a reader can tell proof from dispatch.
    reach_kind: HashMap<(usize, usize), String>,
}

impl PipeGraph {
    pub(crate) fn from_snapshot(value: &Value) -> Self {
        let mut units_map: BTreeMap<String, UnitMeta> = BTreeMap::new();
        if let Some(arr) = value["units"].as_array() {
            for u in arr {
                let Some(id) = u["id"].as_str() else {
                    continue;
                };
                units_map.insert(
                    id.to_string(),
                    UnitMeta {
                        id: id.to_string(),
                        name: u["name"].as_str().unwrap_or("").to_string(),
                        file_path: u["file_path"].as_str().unwrap_or("").to_string(),
                    },
                );
            }
        }
        let units: Vec<UnitMeta> = units_map.into_values().collect();
        let id_to_idx: HashMap<String, usize> = units
            .iter()
            .enumerate()
            .map(|(i, u)| (u.id.clone(), i))
            .collect();
        let n = units.len();

        let mut fwd_sets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
        let mut rev_sets: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
        if let Some(arr) = value["call_evidence"].as_array() {
            for row in arr {
                if row["decision"].as_str() != Some("edge") {
                    continue;
                }
                let (Some(f), Some(t)) = (row["from"].as_str(), row["to"].as_str()) else {
                    continue;
                };
                if let (Some(&fi), Some(&ti)) = (id_to_idx.get(f), id_to_idx.get(t)) {
                    if fi != ti {
                        fwd_sets[fi].insert(ti);
                        rev_sets[ti].insert(fi);
                    }
                }
            }
        }
        // `reach` rows: references, macro tokens and dynamic dispatch. They
        // are not calls, but a unit that can cause another to run inherits
        // what that unit can reach, so capability checks follow them too.
        let mut reach_kind: HashMap<(usize, usize), String> = HashMap::new();
        if let Some(arr) = value["reach_edges"].as_array() {
            for row in arr {
                let (Some(f), Some(t), Some(kind)) = (
                    row["from"].as_str(),
                    row["to"].as_str(),
                    row["kind"].as_str(),
                ) else {
                    continue;
                };
                if let (Some(&fi), Some(&ti)) = (id_to_idx.get(f), id_to_idx.get(t)) {
                    if fi != ti && !fwd_sets[fi].contains(&ti) {
                        reach_kind
                            .entry((fi, ti))
                            .or_insert_with(|| kind.to_string());
                    }
                }
            }
        }
        for &(fi, ti) in reach_kind.keys() {
            fwd_sets[fi].insert(ti);
            rev_sets[ti].insert(fi);
        }
        let forward: Vec<Vec<usize>> = fwd_sets
            .into_iter()
            .map(|s| s.into_iter().collect())
            .collect();
        let reverse: Vec<Vec<usize>> = rev_sets
            .into_iter()
            .map(|s| s.into_iter().collect())
            .collect();

        // Collect external calls & assign dense bit indices.
        let mut lib_set: BTreeSet<String> = BTreeSet::new();
        let mut raw_ext: Vec<(usize, String, String)> = Vec::new();
        if let Some(arr) = value["external_calls"].as_array() {
            for row in arr {
                let (Some(from), Some(lib), Some(sym)) = (
                    row["from"].as_str(),
                    row["library"].as_str(),
                    row["symbol"].as_str(),
                ) else {
                    continue;
                };
                if let Some(&ui) = id_to_idx.get(from) {
                    lib_set.insert(lib.to_string());
                    let shown = match row["via"].as_str().filter(|v| !v.is_empty()) {
                        Some(via) => format!("{sym} (via {via})"),
                        None => sym.to_string(),
                    };
                    raw_ext.push((ui, lib.to_string(), shown));
                }
            }
        }
        let libraries: Vec<String> = lib_set.into_iter().collect();
        let lib_to_idx: HashMap<&str, usize> = libraries
            .iter()
            .enumerate()
            .map(|(i, l)| (l.as_str(), i))
            .collect();

        let words = libraries.len().div_ceil(64).max(1);
        let mut direct_ext: Vec<Vec<(usize, String)>> = vec![Vec::new(); n];
        let mut direct_bits: Vec<Vec<u64>> = vec![vec![0u64; words]; n];
        for (ui, lib, sym) in raw_ext {
            if let Some(&li) = lib_to_idx.get(lib.as_str()) {
                direct_ext[ui].push((li, sym));
                direct_bits[ui][li / 64] |= 1u64 << (li % 64);
            }
        }
        for list in &mut direct_ext {
            list.sort();
            list.dedup();
        }

        // Tarjan's SCC in O(|V| + |E|): produces SCCs in reverse topological order
        // (callees before callers), so a single forward pass over SCCs propagates
        // every BitSet transitively in O((|V| + |E|) * words).
        let (scc_of, sccs) = tarjan_scc(&forward);
        let mut scc_bits: Vec<Vec<u64>> = vec![vec![0u64; words]; sccs.len()];
        for (c_id, members) in sccs.iter().enumerate() {
            for &u in members {
                for w in 0..words {
                    scc_bits[c_id][w] |= direct_bits[u][w];
                }
            }
            for &u in members {
                for &v in &forward[u] {
                    let vc = scc_of[v];
                    if vc != c_id {
                        for w in 0..words {
                            scc_bits[c_id][w] |= scc_bits[vc][w];
                        }
                    }
                }
            }
        }
        let mut trans_bits: Vec<Vec<u64>> = vec![vec![0u64; words]; n];
        for u in 0..n {
            trans_bits[u] = scc_bits[scc_of[u]].clone();
        }

        Self {
            units,
            id_to_idx,
            forward,
            reverse,
            libraries,
            direct_ext,
            trans_bits,
            reach_kind,
        }
    }

    fn has_bit(bits: &[u64], lib_idx: usize) -> bool {
        (bits[lib_idx / 64] & (1u64 << (lib_idx % 64))) != 0
    }

    /// Shortest proven call chain from unit `start_idx` to any unit directly
    /// calling a library matching `lib_predicate`, returned as display labels.
    pub(crate) fn shortest_chain_to_lib(
        &self,
        start_idx: usize,
        matching_libs: &BTreeSet<usize>,
    ) -> Option<Vec<String>> {
        let mut visited = vec![false; self.units.len()];
        let mut parent: Vec<Option<usize>> = vec![None; self.units.len()];
        let mut queue = VecDeque::new();
        visited[start_idx] = true;
        queue.push_back(start_idx);

        while let Some(u) = queue.pop_front() {
            if let Some((li, sym)) = self.direct_ext[u]
                .iter()
                .find(|(li, _)| matching_libs.contains(li))
            {
                let mut chain = Vec::new();
                let mut cur = Some(u);
                while let Some(node) = cur {
                    let m = &self.units[node];
                    let via = parent[node].and_then(|p| self.reach_kind.get(&(p, node)));
                    chain.push(match via {
                        Some(kind) => format!("{}::{} (via {kind})", m.file_path, m.name),
                        None => format!("{}::{}", m.file_path, m.name),
                    });
                    cur = parent[node];
                }
                chain.reverse();
                chain.push(format!("{}::{}", self.libraries[*li], sym));
                return Some(chain);
            }
            for &v in &self.forward[u] {
                if !visited[v]
                    && matching_libs
                        .iter()
                        .any(|&li| Self::has_bit(&self.trans_bits[v], li))
                {
                    visited[v] = true;
                    parent[v] = Some(u);
                    queue.push_back(v);
                }
            }
        }
        None
    }

    /// Explain why a specific unit ID can reach an external library (prefix or exact),
    /// returning the shortest proven call chain if reachable.
    pub(crate) fn shortest_chain_for_unit_to_ext(
        &self,
        unit_id: &str,
        ext_filter: &str,
    ) -> Option<Vec<String>> {
        let &u_idx = self.id_to_idx.get(unit_id)?;
        let matching_libs: BTreeSet<usize> = self
            .libraries
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                l.as_str() == ext_filter
                    || l.starts_with(&format!("{ext_filter}::"))
                    || l.starts_with(&format!("{ext_filter}/"))
            })
            .map(|(i, _)| i)
            .collect();
        if matching_libs.is_empty() {
            return None;
        }
        self.shortest_chain_to_lib(u_idx, &matching_libs)
    }

    /// Check `[capability_rules]` violations: forbid any unit whose `file_path`
    /// starts with `path_prefix` from reaching any external library matching
    /// `lib_prefix` (directly or transitively), returning shortest proof chains.
    pub(crate) fn check_capability_forbids(
        &self,
        forbids: &[(String, String)],
    ) -> Vec<(String, String)> {
        let mut failures = Vec::new();
        let unknown: BTreeSet<usize> = self
            .libraries
            .iter()
            .position(|l| l == UNKNOWN_LIBRARY)
            .into_iter()
            .collect();
        for (path_prefix, lib_prefix) in forbids {
            let matching_libs: BTreeSet<usize> = self
                .libraries
                .iter()
                .enumerate()
                .filter(|(_, l)| {
                    l.as_str() == lib_prefix.as_str()
                        || l.starts_with(&format!("{lib_prefix}::"))
                        || l.starts_with(&format!("{lib_prefix}/"))
                })
                .map(|(i, _)| i)
                .collect();
            let mut unproven: Vec<usize> = Vec::new();
            for (u_idx, unit) in self.units.iter().enumerate() {
                let norm_fp = unit.file_path.replace('\\', "/");
                let norm_pref = path_prefix
                    .replace('\\', "/")
                    .trim_end_matches('/')
                    .to_string();
                let matches_prefix =
                    norm_fp == norm_pref || norm_fp.starts_with(&format!("{norm_pref}/"));
                if !matches_prefix {
                    continue;
                }
                if matching_libs
                    .iter()
                    .any(|&li| Self::has_bit(&self.trans_bits[u_idx], li))
                {
                    if let Some(chain) = self.shortest_chain_to_lib(u_idx, &matching_libs) {
                        failures.push((
                            "capability_forbid".to_string(),
                            format!(
                                "{} (forbidden capability: {} -> {})",
                                chain.join(" -> "),
                                path_prefix,
                                lib_prefix
                            ),
                        ));
                    }
                } else if unknown
                    .iter()
                    .any(|&li| Self::has_bit(&self.trans_bits[u_idx], li))
                {
                    unproven.push(u_idx);
                }
            }
            // No proven path, but some reached call has a target Lore cannot
            // name: the rule is not proven to hold.
            if let Some(&first) = unproven.first() {
                let example = self
                    .shortest_chain_to_lib(first, &unknown)
                    .map(|chain| chain.join(" -> "))
                    .unwrap_or_default();
                failures.push((
                    CAPABILITY_UNPROVEN.to_string(),
                    format!(
                        "{path_prefix} -> {lib_prefix}: {} unit(s) reach a call whose target is unknown; e.g. {example}",
                        unproven.len()
                    ),
                ));
            }
        }
        failures.sort();
        failures.dedup();
        failures
    }
}

/// Iterative Tarjan's Strongly Connected Components in O(|V| + |E|).
/// Returns `(scc_id_per_node, sccs)` where `sccs` are in reverse topological order.
fn tarjan_scc(adj: &[Vec<usize>]) -> (Vec<usize>, Vec<Vec<usize>>) {
    let n = adj.len();
    let mut index = 0usize;
    let mut indices = vec![usize::MAX; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack = Vec::new();
    let mut scc_of = vec![0usize; n];
    let mut sccs = Vec::new();

    for start in 0..n {
        if indices[start] != usize::MAX {
            continue;
        }
        let mut call_stack: Vec<(usize, usize)> = vec![(start, 0)];
        indices[start] = index;
        lowlink[start] = index;
        index += 1;
        tarjan_stack.push(start);
        on_stack[start] = true;

        while let Some((u, edge_i)) = call_stack.last_mut() {
            let u_val = *u;
            if *edge_i < adj[u_val].len() {
                let v = adj[u_val][*edge_i];
                *edge_i += 1;
                if indices[v] == usize::MAX {
                    indices[v] = index;
                    lowlink[v] = index;
                    index += 1;
                    tarjan_stack.push(v);
                    on_stack[v] = true;
                    call_stack.push((v, 0));
                } else if on_stack[v] {
                    lowlink[u_val] = lowlink[u_val].min(indices[v]);
                }
            } else {
                let finished = u_val;
                call_stack.pop();
                if let Some((parent, _)) = call_stack.last() {
                    lowlink[*parent] = lowlink[*parent].min(lowlink[finished]);
                }
                if lowlink[finished] == indices[finished] {
                    let scc_id = sccs.len();
                    let mut comp = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        scc_of[w] = scc_id;
                        comp.push(w);
                        if w == finished {
                            break;
                        }
                    }
                    sccs.push(comp);
                }
            }
        }
    }
    (scc_of, sccs)
}

pub(crate) fn compute_pipes_report(
    value: &Value,
    target: Option<&str>,
    ext_filter: Option<&str>,
) -> Value {
    let pg = PipeGraph::from_snapshot(value);

    // 1. If `--ext <LIB>` is specified: show every direct and transitive caller with shortest proof chain.
    if let Some(ext) = ext_filter {
        let matching_libs: BTreeSet<usize> = pg
            .libraries
            .iter()
            .enumerate()
            .filter(|(_, l)| {
                l.as_str() == ext
                    || l.starts_with(&format!("{ext}::"))
                    || l.starts_with(&format!("{ext}/"))
            })
            .map(|(i, _)| i)
            .collect();

        let mut direct_callers = Vec::new();
        let mut transitive_callers = Vec::new();
        for (u_idx, unit) in pg.units.iter().enumerate() {
            let is_direct = pg.direct_ext[u_idx]
                .iter()
                .any(|(li, _)| matching_libs.contains(li));
            let is_trans = matching_libs
                .iter()
                .any(|&li| PipeGraph::has_bit(&pg.trans_bits[u_idx], li));
            if !is_trans {
                continue;
            }
            let chain = pg
                .shortest_chain_to_lib(u_idx, &matching_libs)
                .unwrap_or_default();
            let entry = serde_json::json!({
                "unit_id": unit.id,
                "name": unit.name,
                "file_path": unit.file_path,
                "direct": is_direct,
                "hops": chain.len().saturating_sub(2),
                "proof_chain": chain,
            });
            if is_direct {
                direct_callers.push(entry);
            } else {
                transitive_callers.push(entry);
            }
        }
        return serde_json::json!({
            "mode": "ext",
            "ext_filter": ext,
            "matched_libraries": matching_libs.iter().map(|&i| pg.libraries[i].clone()).collect::<Vec<_>>(),
            "direct_count": direct_callers.len(),
            "transitive_count": transitive_callers.len(),
            "direct_callers": direct_callers,
            "transitive_callers": transitive_callers,
        });
    }

    // 2. If `--target <FILE_OR_UNIT>` is specified: show all external libraries reachable from target.
    if let Some(raw_t) = target {
        let norm_t = raw_t.replace('\\', "/");
        let matched_units: Vec<usize> = pg
            .units
            .iter()
            .enumerate()
            .filter(|(_, u)| {
                u.id == norm_t
                    || u.file_path == norm_t
                    || u.file_path.starts_with(&format!("{norm_t}/"))
                    || format!("{}::{}", u.file_path, u.name) == norm_t
                    || u.name == norm_t
            })
            .map(|(i, _)| i)
            .collect();

        let mut libs_out = Vec::new();
        for (li, lib) in pg.libraries.iter().enumerate() {
            let mut single = BTreeSet::new();
            single.insert(li);
            let mut best_chain: Option<Vec<String>> = None;
            let mut direct = false;
            for &ui in &matched_units {
                if pg.direct_ext[ui].iter().any(|(dli, _)| *dli == li) {
                    direct = true;
                }
                if PipeGraph::has_bit(&pg.trans_bits[ui], li) {
                    if let Some(c) = pg.shortest_chain_to_lib(ui, &single) {
                        if best_chain.as_ref().is_none_or(|b| c.len() < b.len()) {
                            best_chain = Some(c);
                        }
                    }
                }
            }
            if let Some(chain) = best_chain {
                libs_out.push(serde_json::json!({
                    "library": lib,
                    "direct": direct,
                    "hops": chain.len().saturating_sub(2),
                    "proof_chain": chain,
                }));
            }
        }
        return serde_json::json!({
            "mode": "target",
            "target": raw_t,
            "matched_units": matched_units.len(),
            "reachable_libraries_count": libs_out.len(),
            "reachable_libraries": libs_out,
        });
    }

    // 3. Default overview: strip entire repo naked — every external library ranked by reach.
    let mut lib_rows: Vec<(usize, usize, String, Vec<String>)> = Vec::new();
    for (li, lib) in pg.libraries.iter().enumerate() {
        let mut direct_cnt = 0usize;
        let mut trans_cnt = 0usize;
        let mut syms: BTreeSet<String> = BTreeSet::new();
        for u_idx in 0..pg.units.len() {
            let mut is_dir = false;
            for (dli, sym) in &pg.direct_ext[u_idx] {
                if *dli == li {
                    is_dir = true;
                    syms.insert(sym.clone());
                }
            }
            if is_dir {
                direct_cnt += 1;
            }
            if PipeGraph::has_bit(&pg.trans_bits[u_idx], li) {
                trans_cnt += 1;
            }
        }
        lib_rows.push((
            trans_cnt,
            direct_cnt,
            lib.clone(),
            syms.into_iter().collect(),
        ));
    }
    lib_rows.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    // Top entrypoints (units with 0 callers or highest transitive external library count).
    let mut entrypoints: Vec<(usize, usize, &UnitMeta)> = pg
        .units
        .iter()
        .enumerate()
        .filter_map(|(ui, u)| {
            let cap_cnt: usize = pg.trans_bits[ui]
                .iter()
                .map(|w| w.count_ones() as usize)
                .sum();
            (cap_cnt > 0 && pg.reverse[ui].is_empty()).then_some((cap_cnt, ui, u))
        })
        .collect();
    entrypoints.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.2.file_path.cmp(&b.2.file_path))
            .then_with(|| a.2.name.cmp(&b.2.name))
    });
    let top_entries: Vec<Value> = entrypoints
        .into_iter()
        .take(15)
        .map(|(cnt, ui, u)| {
            let libs: Vec<String> = pg
                .libraries
                .iter()
                .enumerate()
                .filter(|(li, _)| PipeGraph::has_bit(&pg.trans_bits[ui], *li))
                .map(|(_, l)| l.clone())
                .collect();
            serde_json::json!({
                "name": u.name,
                "file_path": u.file_path,
                "external_libraries_count": cnt,
                "libraries": libs,
            })
        })
        .collect();

    let libraries_json: Vec<Value> = lib_rows
        .into_iter()
        .map(|(trans, direct, lib, syms)| {
            serde_json::json!({
                "library": lib,
                "direct_callers": direct,
                "transitive_callers": trans,
                "symbols": syms,
            })
        })
        .collect();

    let _ = pg.id_to_idx.len();
    serde_json::json!({
        "mode": "overview",
        "total_units": pg.units.len(),
        "external_libraries_count": libraries_json.len(),
        "external_libraries": libraries_json,
        "top_entrypoints": top_entries,
    })
}

pub(crate) fn run_pipes(
    snapshot: &Path,
    target: Option<&str>,
    ext: Option<&str>,
    json: bool,
) -> Result<(), CliError> {
    let text = fs::read_to_string(snapshot)?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(snapshot.to_string_lossy().to_string(), e.to_string()))?;
    let report = compute_pipes_report(&value, target, ext);

    if json {
        println!(
            "{}",
            serde_json::to_string(&report).map_err(|e| CliError::Json(
                snapshot.to_string_lossy().to_string(),
                e.to_string()
            ))?
        );
        return Ok(());
    }

    match report["mode"].as_str().unwrap_or("overview") {
        "ext" => {
            println!(
                "pipes --ext {}: direct={} transitive={}",
                report["ext_filter"].as_str().unwrap_or(""),
                report["direct_count"].as_u64().unwrap_or(0),
                report["transitive_count"].as_u64().unwrap_or(0),
            );
            if let Some(arr) = report["direct_callers"].as_array() {
                if !arr.is_empty() {
                    println!("direct callers:");
                    for row in arr.iter().take(25) {
                        let chain: Vec<&str> = row["proof_chain"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                            .unwrap_or_default();
                        println!("  [direct] {}", chain.join(" -> "));
                    }
                }
            }
            if let Some(arr) = report["transitive_callers"].as_array() {
                if !arr.is_empty() {
                    println!("transitive callers (shortest proof chains):");
                    for row in arr.iter().take(25) {
                        let hops = row["hops"].as_u64().unwrap_or(0);
                        let chain: Vec<&str> = row["proof_chain"]
                            .as_array()
                            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                            .unwrap_or_default();
                        println!("  [+{hops} hops] {}", chain.join(" -> "));
                    }
                }
            }
        }
        "target" => {
            println!(
                "pipes --target {}: matched_units={} reachable_external_libraries={}",
                report["target"].as_str().unwrap_or(""),
                report["matched_units"].as_u64().unwrap_or(0),
                report["reachable_libraries_count"].as_u64().unwrap_or(0),
            );
            if let Some(arr) = report["reachable_libraries"].as_array() {
                for row in arr {
                    let lib = row["library"].as_str().unwrap_or("");
                    let hops = row["hops"].as_u64().unwrap_or(0);
                    let chain: Vec<&str> = row["proof_chain"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                        .unwrap_or_default();
                    let tag = if row["direct"].as_bool().unwrap_or(false) {
                        "direct".to_string()
                    } else {
                        format!("+{hops} hops")
                    };
                    println!("  [{tag}] {lib}: {}", chain.join(" -> "));
                }
            }
        }
        _ => {
            println!(
                "pipes: total_units={} external_libraries={}",
                report["total_units"].as_u64().unwrap_or(0),
                report["external_libraries_count"].as_u64().unwrap_or(0),
            );
            if let Some(arr) = report["external_libraries"].as_array() {
                println!("external libraries (ranked by transitive reach):");
                for row in arr.iter().take(25) {
                    let lib = row["library"].as_str().unwrap_or("");
                    let dir = row["direct_callers"].as_u64().unwrap_or(0);
                    let tr = row["transitive_callers"].as_u64().unwrap_or(0);
                    println!("  {lib:<28} direct={dir:<4} transitive={tr}");
                }
            }
            if let Some(arr) = report["top_entrypoints"].as_array() {
                if !arr.is_empty() {
                    println!("top entrypoints by external surface:");
                    for row in arr.iter().take(10) {
                        let name = row["name"].as_str().unwrap_or("");
                        let fp = row["file_path"].as_str().unwrap_or("");
                        let cnt = row["external_libraries_count"].as_u64().unwrap_or(0);
                        println!("  {fp}::{name} ({cnt} external libs)");
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tarjan_scc_and_bitset_propagate_through_cycles_and_chains() {
        // Cycle: u1 <-> u2, and u2 -> u3 -> ext(std::fs::read)
        let snap = serde_json::json!({
            "units": [
                {"id": "u0", "name": "main", "file_path": "src/main.rs"},
                {"id": "u1", "name": "a", "file_path": "src/domain/a.rs"},
                {"id": "u2", "name": "b", "file_path": "src/domain/b.rs"},
                {"id": "u3", "name": "io", "file_path": "src/infra/io.rs"}
            ],
            "call_evidence": [
                {"from": "u0", "to": "u1", "decision": "edge", "resolution": "exact"},
                {"from": "u1", "to": "u2", "decision": "edge", "resolution": "exact"},
                {"from": "u2", "to": "u1", "decision": "edge", "resolution": "exact"},
                {"from": "u2", "to": "u3", "decision": "edge", "resolution": "exact"}
            ],
            "external_calls": [
                {"from": "u3", "library": "std::fs", "symbol": "read_to_string"}
            ]
        });
        let report = compute_pipes_report(&snap, None, Some("std::fs"));
        assert_eq!(report["direct_count"], 1);
        assert_eq!(report["transitive_count"], 3);

        let pg = PipeGraph::from_snapshot(&snap);
        let forbids = vec![("src/domain/".to_string(), "std::fs".to_string())];
        let violations = pg.check_capability_forbids(&forbids);
        assert_eq!(
            violations.len(),
            2,
            "both u1 and u2 in src/domain/ reach std::fs: {violations:?}"
        );
        assert!(violations[0].1.contains("std::fs::read_to_string"));

        // Prefix boundary regression: `src/domain_extra/io.rs` must never match `src/domain`.
        let extra = serde_json::json!({
            "units": [
                {"id": "e1", "name": "touch", "file_path": "src/domain_extra/io.rs"}
            ],
            "call_evidence": [],
            "external_calls": [
                {"from": "e1", "library": "std::fs", "symbol": "read_to_string"}
            ]
        });
        let pg_extra = PipeGraph::from_snapshot(&extra);
        let v_extra =
            pg_extra.check_capability_forbids(&[("src/domain".to_string(), "std::fs".to_string())]);
        assert!(
            v_extra.is_empty(),
            "src/domain_extra must not match src/domain prefix: {v_extra:?}"
        );
    }
}
