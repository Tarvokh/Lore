//! Name binding for Rust: which declared unit does a written name denote?
//!
//! Call resolution proposes candidates from name indices. This module is the
//! proof step: a candidate survives only when the name written at the call
//! site binds to it under Rust's own lookup order:
//!
//! 1. generic parameters of the enclosing item (a type variable, never a unit)
//! 2. body-local `use` declarations
//! 3. items declared in the same module, and that module's named `use`s
//! 4. glob imports, restricted to items the importing module can name
//!
//! Anything that does not bind to a workspace unit this way (the prelude, an
//! external crate, a macro-generated item) is refused. Refusal is always safe:
//! it removes an edge, it never adds one.
//!
//! The binder assumes the scanned code compiles. It does not check privacy on
//! explicit paths, because a path that violates privacy is not valid Rust; it
//! does check visibility for glob imports, because there visibility decides
//! *which* glob supplies a name.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};

use lore_ir::{ArchitectureGraph, UnitId, UnitKind};
use lore_parser::{GenericBound, ImplFact, NameFacts, TypeSource, UnitScope, UseDecl, Visibility};

use super::identity::{file_module_segments, CrateMap};

/// Lookups nest through `use` chains and re-exports, two levels per hop. The
/// bound only exists to stop a re-export cycle (which is not valid Rust);
/// it is far above any chain real code writes.
const MAX_DEPTH: usize = 256;

/// Type and value namespaces are separate in Rust: a function and a struct
/// may share a name without conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Ns {
    Type,
    Value,
}

/// Where items are physically written: one file plus an inline `mod` path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ModInst {
    pub(crate) file: String,
    pub(crate) inline: Vec<String>,
}

/// Logical module address: crate name plus full module path.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ModPath {
    krate: String,
    path: Vec<String>,
}

/// Parser encoding of a trait-object or `impl Trait` receiver type.
pub(crate) const TRAIT_RECEIVER: &str = "__TRAIT__::";
/// The same receiver after its trait names were bound to units.
pub(crate) const TRAIT_RECEIVER_ID: &str = "__TRAITID__::";

/// One in-flight export lookup: target module, namespace, name, importer.
type ExportKey = (ModPath, Ns, String, Option<ModPath>);

/// What a name or path denotes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Resolved {
    /// A declared function, struct, enum or trait.
    Unit(UnitId),
    /// A workspace module.
    Module(ModPath),
    /// `Type::name` / `Trait::name`: a member of a declared type or trait.
    Member(UnitId),
    /// Bound, but to something outside the workspace or not representable.
    Opaque,
}

/// Outcome of one lookup step.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    Yes(Resolved),
    /// Nothing in this scope binds the name; an outer scope may.
    No,
    /// The name is bound here, but the target cannot be decided from syntax.
    Refuse,
}

/// Facts for one written call site that the binder needs from the caller.
pub(crate) struct CallSite<'a> {
    pub(crate) caller: &'a UnitId,
    /// Body-local `use` declarations visible at the call site.
    pub(crate) local_uses: Vec<&'a UseDecl>,
}

pub(crate) struct Binder {
    inst_of_unit: HashMap<UnitId, ModInst>,
    kinds: HashMap<UnitId, UnitKind>,
    names: HashMap<UnitId, String>,
    /// `(instance, namespace, name)` -> declared units.
    items: HashMap<(ModInst, Ns, String), Vec<UnitId>>,
    /// `(instance, name)` for `mod name` declarations.
    module_decls: HashMap<(ModInst, String), Vec<UnitId>>,
    /// Non-unit names that occupy a namespace in an instance.
    shadows: HashSet<(ModInst, String)>,
    uses: HashMap<ModInst, Vec<UseDecl>>,
    insts_by_path: HashMap<ModPath, Vec<ModInst>>,
    path_of_inst: HashMap<ModInst, ModPath>,
    visibility: HashMap<UnitId, Visibility>,
    generics: HashMap<UnitId, Vec<String>>,
    bounds: HashMap<UnitId, Vec<GenericBound>>,
    parents: HashMap<UnitId, UnitId>,
    impls: HashMap<UnitId, ImplFact>,
    qualified: HashMap<(UnitId, String), Vec<Vec<String>>>,
    receiver_scopes: HashMap<UnitId, String>,
    workspace_crates: HashSet<String>,
    /// Rust struct/enum/trait units by bare name.
    type_units_by_name: HashMap<String, Vec<UnitId>>,
    /// Units that carried an explicit name fact. Units built by hand in tests
    /// have none and fall back to permissive visibility.
    has_fact: HashSet<UnitId>,
    /// Lookups currently being computed. Resolving a glob's own path can ask
    /// for the same name again (`use std::cmp::*` needs `std`, and `std`
    /// could in principle come from a glob). A re-entrant lookup cannot be
    /// answered by the lookup that is waiting on it, so it reports "not
    /// found here" and the outer lookup decides.
    active_scoped: RefCell<HashSet<(ModInst, Ns, String)>>,
    active_exported: RefCell<HashSet<ExportKey>>,
}

fn is_rust(file: &str) -> bool {
    file.ends_with(".rs")
}

impl Binder {
    pub(crate) fn new(
        graph: &ArchitectureGraph,
        unit_scopes: &[UnitScope],
        use_decls: &HashMap<String, Vec<UseDecl>>,
        name_facts: &HashMap<String, NameFacts>,
        crate_map: &CrateMap,
    ) -> Self {
        let mut binder = Self {
            inst_of_unit: HashMap::new(),
            kinds: HashMap::new(),
            names: HashMap::new(),
            items: HashMap::new(),
            module_decls: HashMap::new(),
            shadows: HashSet::new(),
            uses: HashMap::new(),
            insts_by_path: HashMap::new(),
            path_of_inst: HashMap::new(),
            visibility: HashMap::new(),
            generics: HashMap::new(),
            bounds: HashMap::new(),
            parents: HashMap::new(),
            impls: HashMap::new(),
            qualified: HashMap::new(),
            receiver_scopes: HashMap::new(),
            workspace_crates: HashSet::new(),
            type_units_by_name: HashMap::new(),
            has_fact: HashSet::new(),
            active_scoped: RefCell::new(HashSet::new()),
            active_exported: RefCell::new(HashSet::new()),
        };

        let mut fact_module: HashMap<UnitId, Vec<String>> = HashMap::new();
        for (file, facts) in name_facts {
            for unit in &facts.units {
                fact_module.insert(unit.unit_id.clone(), unit.module_path.clone());
                binder
                    .visibility
                    .insert(unit.unit_id.clone(), unit.visibility);
                binder
                    .generics
                    .insert(unit.unit_id.clone(), unit.generic_params.clone());
                if !unit.generic_bounds.is_empty() {
                    binder
                        .bounds
                        .insert(unit.unit_id.clone(), unit.generic_bounds.clone());
                }
                if let Some(parent) = &unit.parent_id {
                    binder.parents.insert(unit.unit_id.clone(), parent.clone());
                }
                binder.has_fact.insert(unit.unit_id.clone());
            }
            for shadow in &facts.shadows {
                binder.shadows.insert((
                    ModInst {
                        file: file.clone(),
                        inline: shadow.module_path.clone(),
                    },
                    shadow.name.clone(),
                ));
            }
            for q in &facts.qualified {
                let entry = binder
                    .qualified
                    .entry((q.unit_id.clone(), q.name.clone()))
                    .or_default();
                if !entry.contains(&q.path) {
                    entry.push(q.path.clone());
                }
            }
            for imp in &facts.impls {
                binder.impls.insert(imp.impl_unit_id.clone(), imp.clone());
            }
        }

        let scopes: HashMap<&UnitId, &UnitScope> =
            unit_scopes.iter().map(|s| (&s.unit_id, s)).collect();

        // Inline modules known per file, for units without an explicit fact.
        let mut inline_modules: HashSet<(String, Vec<String>)> = HashSet::new();
        for unit in graph.units() {
            if unit.kind != UnitKind::Module || !is_rust(&unit.file_path) {
                continue;
            }
            let mut path = fact_module.get(&unit.id).cloned().unwrap_or_else(|| {
                scopes
                    .get(&unit.id)
                    .map(|s| super::keys::scope_segments(&s.scope))
                    .unwrap_or_default()
            });
            path.push(unit.name.clone());
            inline_modules.insert((unit.file_path.clone(), path));
        }

        let mut files: BTreeSet<String> = BTreeSet::new();
        for unit in graph.units() {
            if !is_rust(&unit.file_path) {
                continue;
            }
            files.insert(unit.file_path.clone());
            let inline = fact_module.get(&unit.id).cloned().unwrap_or_else(|| {
                let segments = scopes
                    .get(&unit.id)
                    .map(|s| super::keys::scope_segments(&s.scope))
                    .unwrap_or_default();
                match unit.kind {
                    UnitKind::Method | UnitKind::Impl => {
                        // The scope ends with type/trait segments. Keep the
                        // longest prefix that is a declared inline module.
                        let mut keep = 0;
                        for n in 1..=segments.len() {
                            if inline_modules
                                .contains(&(unit.file_path.clone(), segments[..n].to_vec()))
                            {
                                keep = n;
                            }
                        }
                        segments[..keep].to_vec()
                    }
                    _ => segments,
                }
            });
            let inst = ModInst {
                file: unit.file_path.clone(),
                inline,
            };
            binder.inst_of_unit.insert(unit.id.clone(), inst.clone());
            binder.kinds.insert(unit.id.clone(), unit.kind);
            binder.names.insert(unit.id.clone(), unit.name.clone());
            if let Some(receiver) = scopes
                .get(&unit.id)
                .and_then(|s| s.receiver_scope.as_deref())
            {
                binder
                    .receiver_scopes
                    .insert(unit.id.clone(), receiver.to_string());
            }
            let ns = match unit.kind {
                UnitKind::Function => Some(Ns::Value),
                UnitKind::Struct | UnitKind::Enum | UnitKind::Trait => Some(Ns::Type),
                _ => None,
            };
            if let Some(ns) = ns {
                let slot = binder
                    .items
                    .entry((inst.clone(), ns, unit.name.clone()))
                    .or_default();
                if !slot.contains(&unit.id) {
                    slot.push(unit.id.clone());
                }
                if ns == Ns::Type {
                    let slot = binder
                        .type_units_by_name
                        .entry(unit.name.clone())
                        .or_default();
                    if !slot.contains(&unit.id) {
                        slot.push(unit.id.clone());
                    }
                }
            }
            if unit.kind == UnitKind::Module {
                binder
                    .module_decls
                    .entry((inst.clone(), unit.name.clone()))
                    .or_default()
                    .push(unit.id.clone());
            }
        }

        // Every file root and every inline module is a module instance.
        let mut instances: BTreeSet<ModInst> = BTreeSet::new();
        for file in &files {
            instances.insert(ModInst {
                file: file.clone(),
                inline: Vec::new(),
            });
        }
        for (file, path) in &inline_modules {
            instances.insert(ModInst {
                file: file.clone(),
                inline: path.clone(),
            });
        }
        for inst in binder.inst_of_unit.values() {
            instances.insert(inst.clone());
        }
        // `#[path = "x.rs"] mod name;` places a file in the module tree by
        // declaration, not by its location on disk.
        let mut declared_at: HashMap<String, (String, Vec<String>)> = HashMap::new();
        for (file, facts) in name_facts {
            for decl in &facts.path_mods {
                // Inside an inline module rustc resolves the path against a
                // directory derived from that module; only file-level
                // declarations are modelled.
                if !decl.module_path.is_empty() {
                    continue;
                }
                if let Some(target) = join_relative(file, &decl.path) {
                    declared_at.insert(target, (file.clone(), vec![decl.name.clone()]));
                }
            }
        }
        let file_base = |file: &str| -> Vec<String> {
            let mut suffix: Vec<String> = Vec::new();
            let mut current = file.to_string();
            // Follow declarations upward; the bound stops a declaration cycle.
            for _ in 0..16 {
                match declared_at.get(&current) {
                    Some((parent, tail)) => {
                        let mut next = tail.clone();
                        next.extend(suffix);
                        suffix = next;
                        current = parent.clone();
                    }
                    None => break,
                }
            }
            let mut base = file_module_segments(&current, crate_map);
            base.extend(suffix);
            base
        };
        for inst in instances {
            let krate = crate_map.crate_of_file(&inst.file).unwrap_or_default();
            if !krate.is_empty() {
                binder.workspace_crates.insert(krate.clone());
            }
            let mut path = file_base(&inst.file);
            path.extend(inst.inline.iter().cloned());
            let mod_path = ModPath { krate, path };
            binder
                .insts_by_path
                .entry(mod_path.clone())
                .or_default()
                .push(inst.clone());
            binder.path_of_inst.insert(inst, mod_path);
        }
        for insts in binder.insts_by_path.values_mut() {
            insts.sort();
            insts.dedup();
        }

        for (file, decls) in use_decls {
            if !is_rust(file) {
                continue;
            }
            for decl in decls {
                binder
                    .uses
                    .entry(ModInst {
                        file: file.clone(),
                        inline: decl.module_path.clone(),
                    })
                    .or_default()
                    .push(decl.clone());
            }
        }
        binder
    }

    /// Whether name binding applies to `unit`: a Rust unit whose parser
    /// emitted name facts. Every Rust unit produced by `lore scan` has them;
    /// facts assembled by hand in unit tests do not, and those tests exercise
    /// candidate lookup only.
    pub(crate) fn governs(&self, unit: &UnitId) -> bool {
        self.has_fact.contains(unit) && self.inst_of_unit.contains_key(unit)
    }

    /// Number of Rust struct/enum/trait units sharing a bare name.
    pub(crate) fn type_units_named(&self, name: &str) -> &[UnitId] {
        self.type_units_by_name
            .get(name)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn generics_of(&self, unit: &UnitId) -> &[String] {
        self.generics.get(unit).map(Vec::as_slice).unwrap_or(&[])
    }

    fn mod_path(&self, inst: &ModInst) -> Option<&ModPath> {
        self.path_of_inst.get(inst)
    }

    /// `inner` is `outer` or one of its descendants.
    fn within(inner: &ModPath, outer: &ModPath) -> bool {
        inner.krate == outer.krate
            && inner.path.len() >= outer.path.len()
            && inner.path[..outer.path.len()] == outer.path[..]
    }

    /// Can a glob import in `importer` bring in `unit`, declared in `home`?
    /// `None` means the written visibility does not decide it.
    fn glob_imports_unit(&self, unit: &UnitId, home: &ModPath, importer: &ModPath) -> Option<bool> {
        if !self.has_fact.contains(unit) {
            return Some(true);
        }
        match self.visibility.get(unit).copied().unwrap_or_default() {
            Visibility::Public => Some(true),
            Visibility::Crate => Some(home.krate == importer.krate),
            Visibility::Private => Some(Self::within(importer, home)),
            Visibility::Super => {
                let mut parent = home.clone();
                if parent.path.pop().is_none() {
                    return Some(Self::within(importer, home));
                }
                Some(Self::within(importer, &parent))
            }
            Visibility::Restricted => None,
        }
    }

    /// Items written directly in one instance (no imports).
    fn declared_in(&self, ns: Ns, name: &str, inst: &ModInst) -> Found {
        if let Some(units) = self.items.get(&(inst.clone(), ns, name.to_string())) {
            return match units.as_slice() {
                [one] => Found::Yes(Resolved::Unit(one.clone())),
                _ => Found::Refuse,
            };
        }
        if self.shadows.contains(&(inst.clone(), name.to_string())) {
            return Found::Refuse;
        }
        if ns == Ns::Type {
            if let Some(path) = self.mod_path(inst) {
                let mut child = path.clone();
                child.path.push(name.to_string());
                if self.insts_by_path.contains_key(&child)
                    || self
                        .module_decls
                        .contains_key(&(inst.clone(), name.to_string()))
                {
                    return Found::Yes(Resolved::Module(child));
                }
            }
        }
        Found::No
    }

    /// Combine the targets of several declarations that bind the same name.
    fn unique(found: Vec<Found>) -> Found {
        let mut targets: Vec<Resolved> = Vec::new();
        for item in found {
            match item {
                Found::Refuse => return Found::Refuse,
                Found::No => {}
                Found::Yes(target) => {
                    if !targets.contains(&target) {
                        targets.push(target);
                    }
                }
            }
        }
        match targets.len() {
            0 => Found::No,
            1 => Found::Yes(targets.remove(0)),
            _ => Found::Refuse,
        }
    }

    /// Named (non-glob) `use` declarations binding `name`.
    fn named_uses(
        &self,
        ns: Ns,
        name: &str,
        decls: &[&UseDecl],
        inst: &ModInst,
        depth: usize,
    ) -> Found {
        let mut found = Vec::new();
        for decl in decls {
            if decl.is_glob || decl.alias != name || decl.path.is_empty() {
                continue;
            }
            // `use a::b as c; c` and `use a::b::c; c` both resolve `decl.path`.
            // A single-segment path (`extern crate foo as bar;`, `use foo;`)
            // names a crate: a workspace crate's root module, or something
            // external.
            if decl.path.len() == 1 {
                found.push(
                    if ns == Ns::Type && self.workspace_crates.contains(&decl.path[0]) {
                        Found::Yes(Resolved::Module(ModPath {
                            krate: decl.path[0].clone(),
                            path: Vec::new(),
                        }))
                    } else if ns == Ns::Type {
                        Found::Yes(Resolved::Opaque)
                    } else {
                        Found::No
                    },
                );
                continue;
            }
            found.push(self.resolve_path_inner(ns, &decl.path, inst, &[], &[], depth + 1));
        }
        Self::unique(found)
    }

    /// Glob `use` declarations that could supply `name`.
    fn glob_uses(
        &self,
        ns: Ns,
        name: &str,
        decls: &[&UseDecl],
        inst: &ModInst,
        depth: usize,
    ) -> Found {
        let Some(importer) = self.mod_path(inst).cloned() else {
            return Found::Refuse;
        };
        let mut found = Vec::new();
        for decl in decls {
            if !decl.is_glob {
                continue;
            }
            match self.resolve_path_inner(Ns::Type, &decl.path, inst, &[], &[], depth + 1) {
                Found::Yes(Resolved::Module(target)) => {
                    let mut visited = HashSet::new();
                    found.push(self.exported(
                        ns,
                        name,
                        &target,
                        Some(&importer),
                        depth + 1,
                        &mut visited,
                    ));
                }
                // `use Enum::*` imports variants, and an external glob may
                // supply anything; neither supplies a workspace unit.
                Found::Yes(_) | Found::No => {}
                Found::Refuse => found.push(Found::Refuse),
            }
        }
        Self::unique(found)
    }

    /// Lookup of `name` among what module `target` offers to other modules.
    /// With `importer` set this is a glob import and visibility is enforced;
    /// without it, it is one step of an explicit path.
    fn exported(
        &self,
        ns: Ns,
        name: &str,
        target: &ModPath,
        importer: Option<&ModPath>,
        depth: usize,
        visited: &mut HashSet<(ModPath, String)>,
    ) -> Found {
        let key = (target.clone(), ns, name.to_string(), importer.cloned());
        if !self.active_exported.borrow_mut().insert(key.clone()) {
            return Found::No;
        }
        let found = self.exported_inner(ns, name, target, importer, depth, visited);
        self.active_exported.borrow_mut().remove(&key);
        found
    }

    fn exported_inner(
        &self,
        ns: Ns,
        name: &str,
        target: &ModPath,
        importer: Option<&ModPath>,
        depth: usize,
        visited: &mut HashSet<(ModPath, String)>,
    ) -> Found {
        if depth > MAX_DEPTH || !visited.insert((target.clone(), name.to_string())) {
            return Found::No;
        }
        let Some(instances) = self.insts_by_path.get(target) else {
            return Found::No;
        };
        let mut explicit = Vec::new();
        let mut globbed = Vec::new();
        for inst in instances {
            match self.declared_in(ns, name, inst) {
                Found::Yes(Resolved::Unit(unit)) => match importer {
                    None => explicit.push(Found::Yes(Resolved::Unit(unit))),
                    Some(importer) => match self.glob_imports_unit(&unit, target, importer) {
                        Some(true) => explicit.push(Found::Yes(Resolved::Unit(unit))),
                        Some(false) => {}
                        None => explicit.push(Found::Refuse),
                    },
                },
                Found::Yes(Resolved::Module(child)) => {
                    // A child module reached through a glob needs a visible
                    // `mod` declaration; a file module with no scanned
                    // declaration is left undecided.
                    let visible = match importer {
                        None => Some(true),
                        Some(importer) => {
                            let decls = self.module_decls.get(&(inst.clone(), name.to_string()));
                            match decls.map(Vec::as_slice) {
                                Some([one]) => self.glob_imports_unit(one, target, importer),
                                _ => None,
                            }
                        }
                    };
                    match visible {
                        Some(true) => explicit.push(Found::Yes(Resolved::Module(child))),
                        Some(false) => {}
                        None => explicit.push(Found::Refuse),
                    }
                }
                other => explicit.push(other),
            }
            let decls: Vec<&UseDecl> = self
                .uses
                .get(inst)
                .map(|d| d.iter().collect())
                .unwrap_or_default();
            // A private `use` is only re-exported to the module's own subtree.
            let reachable: Vec<&UseDecl> = decls
                .into_iter()
                .filter(|d| match importer {
                    None => true,
                    Some(importer) => d.is_pub || Self::within(importer, target),
                })
                .collect();
            explicit.push(self.named_uses(ns, name, &reachable, inst, depth));
            for decl in reachable.iter().filter(|d| d.is_glob) {
                match self.resolve_path_inner(Ns::Type, &decl.path, inst, &[], &[], depth + 1) {
                    Found::Yes(Resolved::Module(next)) => {
                        globbed.push(self.exported(ns, name, &next, importer, depth + 1, visited));
                    }
                    Found::Yes(_) | Found::No => {}
                    Found::Refuse => globbed.push(Found::Refuse),
                }
            }
        }
        match Self::unique(explicit) {
            Found::No => Self::unique(globbed),
            decided => decided,
        }
    }

    /// Lookup of a bare `name` as written inside module instance `inst`.
    fn scoped(
        &self,
        ns: Ns,
        name: &str,
        inst: &ModInst,
        local_uses: &[&UseDecl],
        generics: &[String],
        depth: usize,
    ) -> Found {
        let key = (inst.clone(), ns, name.to_string());
        if !self.active_scoped.borrow_mut().insert(key.clone()) {
            return Found::No;
        }
        let found = self.scoped_inner(ns, name, inst, local_uses, generics, depth);
        self.active_scoped.borrow_mut().remove(&key);
        found
    }

    fn scoped_inner(
        &self,
        ns: Ns,
        name: &str,
        inst: &ModInst,
        local_uses: &[&UseDecl],
        generics: &[String],
        depth: usize,
    ) -> Found {
        if depth > MAX_DEPTH {
            return Found::Refuse;
        }
        if ns == Ns::Type && generics.iter().any(|g| g == name) {
            return Found::Refuse;
        }
        // Block scope first: its named imports, then its globs.
        match self.named_uses(ns, name, local_uses, inst, depth) {
            Found::No => {}
            decided => return decided,
        }
        match self.glob_uses(ns, name, local_uses, inst, depth) {
            Found::No => {}
            decided => return decided,
        }
        // Module scope: declared items and named imports share one tier.
        let decls: Vec<&UseDecl> = self
            .uses
            .get(inst)
            .map(|d| d.iter().collect())
            .unwrap_or_default();
        let explicit = Self::unique(vec![
            self.declared_in(ns, name, inst),
            self.named_uses(ns, name, &decls, inst, depth),
        ]);
        match explicit {
            Found::No => {}
            decided => return decided,
        }
        self.glob_uses(ns, name, &decls, inst, depth)
    }

    fn resolve_path_inner(
        &self,
        ns_last: Ns,
        segments: &[String],
        inst: &ModInst,
        local_uses: &[&UseDecl],
        generics: &[String],
        depth: usize,
    ) -> Found {
        if depth > MAX_DEPTH || segments.is_empty() {
            return Found::Refuse;
        }
        if segments.len() == 1
            && !matches!(segments[0].as_str(), "crate" | "self" | "super" | "Self")
        {
            return self.scoped(ns_last, &segments[0], inst, local_uses, generics, depth);
        }
        let Some(here) = self.mod_path(inst).cloned() else {
            return Found::Refuse;
        };
        let mut index = 0;
        let mut current = match segments[0].as_str() {
            "crate" => {
                index = 1;
                Resolved::Module(ModPath {
                    krate: here.krate.clone(),
                    path: Vec::new(),
                })
            }
            "self" => {
                index = 1;
                Resolved::Module(here.clone())
            }
            "super" => {
                let mut path = here.clone();
                while index < segments.len() && segments[index] == "super" {
                    if path.path.pop().is_none() {
                        return Found::Refuse;
                    }
                    index += 1;
                }
                Resolved::Module(path)
            }
            "Self" => return Found::Refuse,
            head => {
                index = 1;
                match self.scoped(Ns::Type, head, inst, local_uses, generics, depth) {
                    Found::Yes(target) => target,
                    Found::Refuse => return Found::Refuse,
                    Found::No => {
                        if self.workspace_crates.contains(head) {
                            Resolved::Module(ModPath {
                                krate: head.to_string(),
                                path: Vec::new(),
                            })
                        } else {
                            // `std`, an external crate, or an unknown name.
                            return Found::Yes(Resolved::Opaque);
                        }
                    }
                }
            }
        };
        if index >= segments.len() {
            // `use super;`-like paths that name only a module.
            return Found::Yes(current);
        }
        for (position, segment) in segments.iter().enumerate().skip(index) {
            let last = position == segments.len() - 1;
            current = match current {
                Resolved::Module(module) => {
                    let ns = if last { ns_last } else { Ns::Type };
                    let mut visited = HashSet::new();
                    match self.exported(ns, segment, &module, None, depth + 1, &mut visited) {
                        Found::Yes(next) => next,
                        other => return other,
                    }
                }
                Resolved::Unit(owner) if last => {
                    return match self.kinds.get(&owner) {
                        Some(UnitKind::Struct | UnitKind::Enum | UnitKind::Trait) => {
                            Found::Yes(Resolved::Member(owner))
                        }
                        _ => Found::Refuse,
                    };
                }
                Resolved::Opaque => return Found::Yes(Resolved::Opaque),
                // `Type::Assoc::f`, `fn::x`: not provable from declarations.
                _ => return Found::Refuse,
            };
        }
        Found::Yes(current)
    }

    fn resolve(
        &self,
        ns_last: Ns,
        segments: &[String],
        context: &UnitId,
        local_uses: &[&UseDecl],
    ) -> Option<Resolved> {
        let inst = self.inst_of_unit.get(context)?;
        match self.resolve_path_inner(
            ns_last,
            segments,
            inst,
            local_uses,
            self.generics_of(context),
            0,
        ) {
            Found::Yes(target) => Some(target),
            Found::No | Found::Refuse => None,
        }
    }

    /// The struct/enum/trait unit a type name denotes when written inside
    /// `context`. A name that was also written with an explicit path inside
    /// the same unit must agree on every reading.
    pub(crate) fn bind_type(
        &self,
        name: &str,
        context: &UnitId,
        local_uses: &[&UseDecl],
    ) -> Option<UnitId> {
        let as_type = |target: Option<Resolved>| match target {
            Some(Resolved::Unit(unit))
                if matches!(
                    self.kinds.get(&unit),
                    Some(UnitKind::Struct | UnitKind::Enum | UnitKind::Trait)
                ) =>
            {
                Some(unit)
            }
            _ => None,
        };
        let inst = self.inst_of_unit.get(context)?;
        let bare = self.resolve_path_inner(
            Ns::Type,
            &[name.to_string()],
            inst,
            local_uses,
            self.generics_of(context),
            0,
        );
        let paths = self
            .qualified
            .get(&(context.clone(), name.to_string()))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if paths.is_empty() {
            return match bare {
                Found::Yes(target) => as_type(Some(target)),
                _ => None,
            };
        }
        let mut agreed: Option<UnitId> = None;
        for path in paths {
            let mut full = path.clone();
            full.push(name.to_string());
            let unit = as_type(self.resolve(Ns::Type, &full, context, local_uses))?;
            match &agreed {
                None => agreed = Some(unit),
                Some(prev) if *prev == unit => {}
                Some(_) => return None,
            }
        }
        match bare {
            Found::No => agreed,
            Found::Yes(target) => {
                let bare_unit = as_type(Some(target))?;
                (Some(&bare_unit) == agreed.as_ref()).then_some(bare_unit)
            }
            Found::Refuse => None,
        }
    }

    /// The type or trait a method belongs to.
    pub(crate) fn owner_of(&self, method: &UnitId) -> Option<UnitId> {
        if let Some(parent) = self.parents.get(method) {
            return match self.kinds.get(parent) {
                Some(UnitKind::Trait) => Some(parent.clone()),
                Some(UnitKind::Impl) => self.impl_self_type(parent),
                _ => None,
            };
        }
        // No explicit fact (hand-built test facts): bind the receiver name in
        // the method's own module.
        let receiver = self.receiver_scopes.get(method)?;
        let inst = self.inst_of_unit.get(method)?;
        match self.resolve_path_inner(Ns::Type, std::slice::from_ref(receiver), inst, &[], &[], 0) {
            Found::Yes(Resolved::Unit(unit)) => Some(unit),
            _ => None,
        }
    }

    /// The declared type an `impl` block is written for.
    pub(crate) fn impl_self_type(&self, impl_unit: &UnitId) -> Option<UnitId> {
        let fact = self.impls.get(impl_unit)?;
        if fact.type_params.iter().any(|p| p == &fact.type_name) {
            return None;
        }
        let mut path = fact.type_path.clone();
        path.push(fact.type_name.clone());
        let inst = self.inst_of_unit.get(impl_unit)?;
        match self.resolve_path_inner(Ns::Type, &path, inst, &[], &fact.type_params, 0) {
            Found::Yes(Resolved::Unit(unit))
                if matches!(
                    self.kinds.get(&unit),
                    Some(UnitKind::Struct | UnitKind::Enum)
                ) =>
            {
                Some(unit)
            }
            _ => None,
        }
    }

    /// The declared trait an `impl Trait for Type` block implements.
    pub(crate) fn impl_trait(&self, impl_unit: &UnitId) -> Option<UnitId> {
        let fact = self.impls.get(impl_unit)?;
        let trait_name = fact.trait_name.as_ref()?;
        let mut path = fact.trait_path.clone();
        path.push(trait_name.clone());
        let inst = self.inst_of_unit.get(impl_unit)?;
        match self.resolve_path_inner(Ns::Type, &path, inst, &[], &fact.type_params, 0) {
            Found::Yes(Resolved::Unit(unit)) if self.kinds.get(&unit) == Some(&UnitKind::Trait) => {
                Some(unit)
            }
            _ => None,
        }
    }

    /// Every `impl Trait for Type` whose two endpoints are declared units,
    /// as `(type, trait)` pairs in deterministic order.
    pub(crate) fn proven_impls(&self) -> Vec<(UnitId, UnitId)> {
        let mut pairs: Vec<(UnitId, UnitId)> = self
            .impls
            .keys()
            .filter_map(|impl_unit| {
                Some((self.impl_self_type(impl_unit)?, self.impl_trait(impl_unit)?))
            })
            .collect();
        pairs.sort_by(|a, b| {
            a.0.as_str()
                .cmp(b.0.as_str())
                .then_with(|| a.1.as_str().cmp(b.1.as_str()))
        });
        pairs.dedup();
        pairs
    }

    /// Does the non-receiver call `qualifiers::name()` written at `site`
    /// denote `candidate`?
    pub(crate) fn admits_path_call(
        &self,
        qualifiers: &[String],
        name: &str,
        site: &CallSite<'_>,
        candidate: &UnitId,
    ) -> bool {
        if qualifiers.first().map(String::as_str) == Some("Self") {
            // `Self::helper()` names a member of the caller's own type or
            // trait. Deeper `Self::Assoc::f()` paths are not provable.
            return qualifiers.len() == 1
                && self.owner_of(site.caller).is_some()
                && self.owner_of(site.caller) == self.owner_of(candidate);
        }
        let mut segments = qualifiers.to_vec();
        segments.push(name.to_string());
        match self.resolve(Ns::Value, &segments, site.caller, &site.local_uses) {
            Some(Resolved::Unit(unit)) => unit == *candidate,
            Some(Resolved::Member(owner)) => self.owner_of(candidate) == Some(owner),
            _ => false,
        }
    }

    /// Does the receiver call `x.name()` written at `site`, whose receiver
    /// type fact came from `source`, denote the method `candidate`?
    ///
    /// The candidate's owner is the type the method is declared on. A type
    /// name written in the caller itself is bound in the caller's scope. A
    /// name reached through a field, return type or alias was written
    /// elsewhere; it is accepted only when the workspace declares exactly one
    /// type with that name, because every such fact was already checked to
    /// bind to a workspace type where it was written.
    pub(crate) fn admits_method(
        &self,
        source: TypeSource,
        site: &CallSite<'_>,
        candidate: &UnitId,
    ) -> bool {
        let Some(owner) = self.owner_of(candidate) else {
            return false;
        };
        let Some(owner_name) = self.names.get(&owner) else {
            return false;
        };
        match source {
            TypeSource::ImplSelf => self.owner_of(site.caller) == Some(owner),
            TypeSource::Parameter
            | TypeSource::Annotation
            | TypeSource::Constructor
            | TypeSource::UnitStructPath => {
                self.bind_type(owner_name, site.caller, &site.local_uses) == Some(owner)
            }
            TypeSource::StructField
            | TypeSource::ReturnType
            | TypeSource::Alias
            | TypeSource::OptionPattern => self.type_units_named(owner_name) == [owner],
        }
    }

    /// Does a function called as a bare or qualified path at `site` resolve
    /// to a declared function? Used to prove `let x = helper()` facts.
    pub(crate) fn resolve_function(
        &self,
        qualifiers: &[String],
        name: &str,
        site: &CallSite<'_>,
    ) -> Option<UnitId> {
        let mut segments = qualifiers.to_vec();
        segments.push(name.to_string());
        match self.resolve(Ns::Value, &segments, site.caller, &site.local_uses) {
            Some(Resolved::Unit(unit)) if self.kinds.get(&unit) == Some(&UnitKind::Function) => {
                Some(unit)
            }
            _ => None,
        }
    }

    /// Rewrite a receiver whose type is a trait object, `impl Trait`, or a
    /// bounded type parameter into `__TRAITID__::<trait unit ids>`, binding
    /// each written trait name in `context`. Such a receiver never matches a
    /// concrete type; the ids let the resolver list the trait's
    /// implementations in the `reach` side table. `None` when the type is
    /// not of this shape or no bound names a workspace trait.
    pub(crate) fn trait_receiver(&self, type_name: &str, context: &UnitId) -> Option<String> {
        let names: Vec<String> = if let Some(rest) = type_name.strip_prefix(TRAIT_RECEIVER) {
            let (names, wrapper) = match rest.split_once('|') {
                Some((names, wrapper)) => (names, Some(wrapper)),
                None => (rest, None),
            };
            if let Some(wrapper) = wrapper {
                // Only pointers that deref to their one argument, and only
                // when the workspace does not give the name another meaning.
                if !matches!(wrapper, "Box" | "Rc" | "Arc")
                    || self.bind_type(wrapper, context, &[]).is_some()
                {
                    return None;
                }
            }
            names.split('+').map(str::to_string).collect()
        } else {
            let name = type_name.trim();
            if !self.generics_of(context).iter().any(|g| g == name) {
                return None;
            }
            self.bounds
                .get(context)?
                .iter()
                .find(|b| b.param == name)?
                .traits
                .clone()
        };
        let mut ids: Vec<String> = names
            .iter()
            .filter_map(|name| self.bind_type(name, context, &[]))
            .filter(|unit| self.kinds.get(unit) == Some(&UnitKind::Trait))
            .map(|unit| unit.as_str().to_string())
            .collect();
        ids.sort();
        ids.dedup();
        (!ids.is_empty()).then(|| format!("{TRAIT_RECEIVER_ID}{}", ids.join("+")))
    }

    /// The trait a method's own type is, when the method is declared in a
    /// `trait` block (a default method or a signature).
    pub(crate) fn declaring_trait(&self, method: &UnitId) -> Option<UnitId> {
        let parent = self.parents.get(method)?;
        (self.kinds.get(parent) == Some(&UnitKind::Trait)).then(|| parent.clone())
    }

    /// Every workspace method `name` that a call through trait `trait_id`
    /// can run: the trait's own default method and each `impl Trait for T`.
    pub(crate) fn trait_dispatch_targets(&self, trait_id: &str, name: &str) -> Vec<UnitId> {
        let mut targets: Vec<UnitId> = self
            .parents
            .iter()
            .filter(|(method, parent)| {
                self.names.get(*method).map(String::as_str) == Some(name)
                    && (parent.as_str() == trait_id
                        || self
                            .impl_trait(parent)
                            .is_some_and(|t| t.as_str() == trait_id))
            })
            .map(|(method, _)| method.clone())
            .collect();
        targets.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        targets
    }

    /// What `qualifiers::name` denotes when called at `site`: a declared
    /// function, or a member of a declared type (`Type::new`).
    pub(crate) fn resolve_callable(
        &self,
        qualifiers: &[String],
        name: &str,
        site: &CallSite<'_>,
    ) -> Option<Resolved> {
        let mut segments = qualifiers.to_vec();
        segments.push(name.to_string());
        self.resolve(Ns::Value, &segments, site.caller, &site.local_uses)
    }

    /// Bare name of a declared unit.
    pub(crate) fn name_of(&self, unit: &UnitId) -> Option<&str> {
        self.names.get(unit).map(String::as_str)
    }

    /// Is every type name in `text`, as written inside `context`, either a
    /// declared workspace type or a type variable of `context`? Names the
    /// resolver treats structurally (`Box`, `Vec`, ...) are accepted only
    /// when the workspace does not rebind them.
    pub(crate) fn type_text_is_bound(&self, text: &str, context: &UnitId) -> bool {
        self.type_text_check(text, context, false)
    }

    /// As [`Self::type_text_is_bound`], but a bare type variable (`-> &T`) is
    /// kept so the type environment can substitute it from a proven owner
    /// (`W<A>`). It is kept only when no workspace type shares the variable's
    /// name, so an unsubstituted `T` can never match a declared type.
    pub(crate) fn return_text_is_bound(&self, text: &str, context: &UnitId) -> bool {
        self.type_text_check(text, context, true)
    }

    fn type_text_check(&self, text: &str, context: &UnitId, allow_variable: bool) -> bool {
        let generics = self.generics_of(context);
        let mut saw_type = false;
        for token in type_tokens(text) {
            if generics.iter().any(|g| g == token) {
                // A bare type variable is not a type fact; inside arguments
                // (`Wrap<T>`) it is substituted later from proven facts.
                if token == text.trim() {
                    return allow_variable && self.type_units_named(token).is_empty();
                }
                continue;
            }
            if token == "Self" {
                if self.owner_of(context).is_none() {
                    return false;
                }
                saw_type = true;
                continue;
            }
            if is_structural_wrapper(token) {
                if self.bind_type(token, context, &[]).is_some() {
                    return false;
                }
                continue;
            }
            if self.bind_type(token, context, &[]).is_none() {
                return false;
            }
            saw_type = true;
        }
        saw_type
    }
}

/// `dir(file) / relative`, normalised with `/` separators. `None` when the
/// path climbs above the scan root or is absolute.
fn join_relative(file: &str, relative: &str) -> Option<String> {
    let relative = relative.replace('\\', "/");
    if relative.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = file.split('/').collect();
    parts.pop();
    for segment in relative.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// Wrapper names the type environment follows structurally (deref, element
/// and unwrap facts) without needing them to be declared units.
fn is_structural_wrapper(name: &str) -> bool {
    matches!(
        name,
        "Box" | "Arc" | "Rc" | "Vec" | "VecDeque" | "LinkedList" | "Option" | "Result"
    )
}

/// Identifier tokens of a written type, skipping lifetimes, keywords and
/// numeric literals.
fn type_tokens(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let lifetime = start > 0 && bytes[start - 1] == b'\'';
            let token = &text[start..i];
            if !lifetime && !matches!(token, "dyn" | "impl" | "mut" | "const" | "r" | "_") {
                tokens.push(token);
            }
        } else {
            i += 1;
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_tokens_skip_lifetimes_and_keywords() {
        assert_eq!(type_tokens("Collector<'a>"), vec!["Collector"]);
        assert_eq!(type_tokens("Box<dyn Store>"), vec!["Box", "Store"]);
        assert_eq!(type_tokens("Wrap<A, B>"), vec!["Wrap", "A", "B"]);
        assert_eq!(type_tokens("[u8; 3]"), vec!["u8"]);
    }

    #[test]
    fn path_attributes_resolve_against_the_declaring_file() {
        assert_eq!(
            join_relative("lore-cli/src/scan.rs", "scan_tests.rs").as_deref(),
            Some("lore-cli/src/scan_tests.rs")
        );
        assert_eq!(
            join_relative("lore-parser/src/rust/mod.rs", "../rust_tests.rs").as_deref(),
            Some("lore-parser/src/rust_tests.rs")
        );
        assert_eq!(join_relative("lib.rs", "../outside.rs"), None);
        assert_eq!(join_relative("src/lib.rs", "/abs.rs"), None);
    }
}
