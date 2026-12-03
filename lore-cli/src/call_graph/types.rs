//! Shallow receiver-type recovery from syntax facts.
//!
//! This is deliberately **not** a type-inference engine. It only consumes
//! facts the Rust backend already saw in the source: typed `let` bindings,
//! typed parameters, an `impl` receiver (`self`), declared struct fields, and
//! the *written* type name in `Foo::new()` / `Foo::new_scoped()` initializers.
//! The constructor form is not return-type inference: `Foo` is literally
//! present in the source and only conventional Self constructors are accepted.
//! No trait solving is attempted; generic field substitution is limited to
//! concrete arguments fully written in source. When a fact is missing the
//! caller falls back to the explicitly labeled unique-name heuristic; when a
//! fact is ambiguous it produces no edge. These proxies are labeled in
//! `call_evidence` (`resolution` / `fact_link`), never presented as proofs.

use std::collections::HashMap;

use lore_ir::UnitId;
use lore_parser::{
    FieldType, FunctionReturn, LocalBinding, OptionType, PatternBinding, ReturnBinding,
    ReturnWrapper, SourceScope, TypeSource, UnitScope,
};

/// A receiver text this shallow analysis is willing to treat as a plain name.
///
/// A chain, call, index, reference, or multi-line expression has no recovered
/// type here. Binding it to an unrelated local function by bare name is exactly
/// how `iter().collect()` got attached to a local helper named `collect`.
/// Refusal list for names that are ubiquitous on standard-library types.
/// This is a *policy list*, not a proof source: it can only suppress a bare-name
/// heuristic edge, never add one. Keep it broad for common `Vec`/`String`/
/// `HashMap`/`Option`/`Result`/iterator methods; project-specific names stay
/// admissible. `lore-cli/tests/call_graph_soundness.rs` pins the contract.
const STD_COLLECTION_METHODS: &[&str] = &[
    // Vec / slices / arrays
    "is_empty",
    "len",
    "get",
    "get_mut",
    "find",
    "push",
    "pop",
    "contains",
    "insert",
    "remove",
    "clear",
    "capacity",
    "reserve",
    "extend",
    "sort",
    "sort_by",
    "reverse",
    "first",
    "last",
    "iter",
    "iter_mut",
    "into_iter",
    "drain",
    "swap",
    "retain",
    // HashMap / HashSet
    "contains_key",
    "keys",
    "values",
    "entry",
    "get_or_insert",
    // str / String
    "trim",
    "starts_with",
    "ends_with",
    "replace",
    "split",
    "chars",
    "bytes",
    "as_str",
    "to_string",
    "push_str",
    "split_whitespace",
    // Iterator adapters and terminal operations
    "map",
    "filter",
    "collect",
    "count",
    "any",
    "all",
    "fold",
    "sum",
    "min",
    "max",
    "position",
    "find_map",
    "skip",
    "take",
    "zip",
    "enumerate",
    "peekable",
    "flatten",
    // Option / Result
    "unwrap",
    "expect",
    "unwrap_or",
    "unwrap_or_else",
    "is_some",
    "is_none",
    "is_ok",
    "is_err",
    "as_ref",
    "as_mut",
    "ok",
    "err",
    // Generic path/file helpers whose bare name is not receiver evidence.
    "file_name",
    "file_stem",
    "to_string_lossy",
    // std network/IO receivers written without annotations (`listener.incoming()`)
    "incoming",
    "accept",
];

/// Whether a bare name is admissible for an untyped field call.
///
/// These names are ubiquitous on standard-library collections (`Vec::len`,
/// `String::is_empty`, `HashMap::get`, `str::find`, `Vec::push`,
/// `HashSet::contains`). A unique method with one of these names somewhere in
/// the workspace is therefore **not** evidence about the receiver's type: the
/// first audit removed 95 false cross-crate edges from the LORE self-scan, and
/// adding `push` / `contains` after typed closure facts landed removed 20 more
/// (`Vec::push` -> `TypeEnv::push`, `HashSet::contains` -> `SourceScope::contains`).
/// This is a refusal list only — it can drop an edge, never add one. Names such
/// as `add_unit` or `set_language` stay admissible because they are
/// project-specific.
pub(crate) fn needs_receiver_type(callee: &str) -> bool {
    STD_COLLECTION_METHODS.contains(&callee)
}

pub(crate) fn is_simple_receiver(receiver: &str) -> bool {
    let text = receiver
        .trim()
        .strip_prefix("r#")
        .unwrap_or(receiver.trim());
    !text.is_empty()
        && text.chars().enumerate().all(|(index, ch)| {
            if index == 0 {
                ch.is_alphabetic() || ch == '_'
            } else {
                ch.is_alphanumeric() || ch == '_'
            }
        })
}

/// A receiver type recovered from one syntactic fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReceiverType {
    pub(crate) type_name: String,
    pub(crate) source: TypeSource,
}

/// Result of looking up a receiver fact. `Conflict` is deliberately distinct
/// from `Unknown`: two different written types must cause a refusal, never a
/// bare-name guess. `Unproven` means a binding exists in scope but its type is
/// not syntax-proven (conservative shadow); it must not trigger heuristic guessing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReceiverLookup {
    Known(ReceiverType),
    Unknown,
    /// Binding exists but type cannot be proven; refuse to guess.
    Unproven,
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReturnFact {
    type_name: String,
    wrapper: Option<ReturnWrapper>,
    /// Module scope of the written signature. Used to prove that a qualified
    /// call `p::get()` refers to this free function, not a same-named one in
    /// another module. Never part of IR or evidence.
    scope: String,
}

type LocalFacts = HashMap<String, Vec<(Option<usize>, ReceiverType)>>;
type ScopedLocalFacts = HashMap<String, Vec<(SourceScope, Option<usize>, ReceiverType)>>;
type ElementFacts = Vec<(Option<SourceScope>, Option<usize>, ReceiverType)>;

/// Caller-local type facts, assembled once per scan.
#[derive(Default)]
pub(crate) struct TypeEnv {
    /// Function/method-level facts, keyed by `(caller, name)`. Each fact keeps
    /// its declaration start so same-scope shadowing can be resolved by order.
    locals: HashMap<UnitId, LocalFacts>,
    /// Closure/block-level facts. A call only sees a binding when that scope
    /// contains the call site; the innermost match wins.
    scoped_locals: HashMap<UnitId, ScopedLocalFacts>,
    fields: HashMap<(String, String), String>,
    self_types: HashMap<UnitId, String>,
    /// Unique free-function written return types, by bare name.
    fn_returns: HashMap<String, Vec<ReturnFact>>,
    /// Unique method written return types, by `(owner_type, method)`.
    method_returns: HashMap<(String, String), Vec<ReturnFact>>,
    /// Written container element facts from `Vec<T>`/`&[T]` annotations.
    element_types: HashMap<(UnitId, String), ElementFacts>,
    /// Declared generic type params per owner struct, in declaration order. Proof-only.
    generic_owner_params: HashMap<String, Vec<String>>,
    /// Go embedded struct types per owner struct, in declaration order.
    embedded_structs: HashMap<String, Vec<String>>,
}

fn substitute_generic_field(
    owner_concrete: &str,
    param: &str,
    generic_owner_params: &HashMap<String, Vec<String>>,
) -> Option<String> {
    let base = owner_concrete.split('<').next()?.trim();
    let params = generic_owner_params.get(base)?;
    let idx = params.iter().position(|p| p == param)?;
    let lt = owner_concrete.find('<')?;
    let gt = owner_concrete.rfind('>')?;
    if gt <= lt + 1 {
        return None;
    }
    let inner = &owner_concrete[lt + 1..gt];
    // split top-level commas
    let mut args = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, ch) in inner.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                args.push(inner[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    args.push(inner[start..].trim().to_string());
    let arg = args.get(idx)?.trim();
    if arg.contains("dyn ") || arg.contains("impl ") {
        return None;
    }
    let arg_norm = arg
        .split('<')
        .next()
        .unwrap_or("")
        .trim()
        .rsplit("::")
        .next()
        .unwrap_or("")
        .trim();
    let arg_norm = arg_norm.strip_prefix("r#").unwrap_or(arg_norm);
    if arg_norm.is_empty()
        || !arg_norm
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
    {
        return None;
    }
    if matches!(arg_norm, "Self") {
        return None;
    }
    Some(arg_norm.to_string())
}

fn is_dyn_or_impl_trait_type(type_name: &str) -> bool {
    let t = type_name.trim();
    t == "__OPAQUE__"
        || t.starts_with("dyn ")
        || t.starts_with("impl ")
        || t.contains("&dyn ")
        || t.contains("Box<dyn ")
}

pub(crate) struct TypeFacts {
    pub bindings: Vec<LocalBinding>,
    pub fields: Vec<FieldType>,
    pub function_returns: Vec<FunctionReturn>,
    pub return_bindings: Vec<ReturnBinding>,
    pub option_types: Vec<OptionType>,
    pub pattern_bindings: Vec<PatternBinding>,
}

impl TypeEnv {
    pub(crate) fn new(
        facts: TypeFacts,
        scopes: &[UnitScope],
        proven_unit_struct_names: &std::collections::HashSet<String>,
    ) -> Self {
        let TypeFacts {
            bindings,
            fields,
            function_returns,
            return_bindings,
            option_types,
            pattern_bindings,
        } = facts;
        let mut env: TypeEnv = Self::default();
        let scopes_by_unit: std::collections::HashMap<&UnitId, &str> = scopes
            .iter()
            .map(|s| (&s.unit_id, s.scope.as_str()))
            .collect();
        let mut aliases = Vec::new();
        for binding in bindings {
            if binding.source == TypeSource::Alias {
                aliases.push(binding);
                continue;
            }
            let type_name = if binding.source == TypeSource::UnitStructPath
                && !proven_unit_struct_names.contains(&binding.type_name)
            {
                String::new()
            } else {
                binding.type_name
            };
            env.push(
                binding.caller_id,
                binding.name,
                binding.scope,
                binding.decl_start,
                ReceiverType {
                    type_name,
                    source: binding.source,
                },
            );
        }
        // Free-function returns are usable only when the name has one written
        // meaning in the whole workspace. Method returns are keyed by owner type
        // and method name for typed, conservative chain propagation.
        for record in function_returns {
            let fact = ReturnFact {
                type_name: record.type_name,
                wrapper: record.wrapper,
                scope: scopes_by_unit
                    .get(&record.unit_id)
                    .map(|s| s.to_string())
                    .unwrap_or_default(),
            };
            if let Some(owner) = record.owner_type {
                let types = env.method_returns.entry((owner, record.name)).or_default();
                if !types.contains(&fact) {
                    types.push(fact);
                }
            } else {
                let types = env.fn_returns.entry(record.name).or_default();
                if !types.contains(&fact) {
                    types.push(fact);
                }
            }
        }
        // Generic params must be known before return bindings are resolved:
        // `impl<T> W<T>` return facts are written with `T` and are substituted
        // against a concrete owner during the pending-returns pass.
        // Order by the OWNER's declaration index, not by field appearance:
        // `struct Flip<U,T> { left: T, right: U }` declares [U,T] even though
        // the fields appear T then U. Declaration order is the substitution
        // contract for `Flip<A,B>`.
        let mut generic_fields: Vec<&FieldType> =
            fields.iter().filter(|f| f.generic_param).collect();
        generic_fields.sort_by(|a, b| {
            a.owner_type
                .cmp(&b.owner_type)
                .then(a.generic_index.cmp(&b.generic_index))
        });
        for field in generic_fields {
            let params = env
                .generic_owner_params
                .entry(field.owner_type.clone())
                .or_default();
            if !params.iter().any(|p| p == &field.type_name) {
                params.push(field.type_name.clone());
            }
        }
        let mut pending_returns = Vec::new();
        for binding in return_bindings {
            let proven = if !binding.is_field_call && binding.qualifiers.is_empty() {
                env.fn_returns
                    .get(&binding.callee)
                    .cloned()
                    .and_then(|types| Self::proven_return_type(&types, binding.proven_try_unwrap))
            } else if !binding.is_field_call {
                // A qualified free-function call (`let o = p::get();`) has no
                // receiver expression. Prove its written return from the
                // qualified path, whose scope must match the signature's.
                let qualified = format!("{}::{}", binding.qualifiers.join("::"), binding.callee);
                match env.scoped_call_return_lookup(&qualified) {
                    ReceiverLookup::Known(fact) => Some(fact.type_name),
                    _ => None,
                }
            } else {
                None
            };
            if let Some(type_name) = proven {
                env.push(
                    binding.caller_id,
                    binding.name,
                    binding.scope,
                    binding.decl_start,
                    ReceiverType {
                        type_name,
                        source: TypeSource::ReturnType,
                    },
                );
                continue;
            }
            pending_returns.push(binding);
        }
        // Resolve method return bindings in bounded passes. A receiver may itself
        // come from a previously resolved alias/return binding. No fixed-point
        // guess: unresolved or ambiguous receivers stay unknown.
        for _ in 0..4 {
            if pending_returns.is_empty() {
                break;
            }
            let mut next = Vec::new();
            let mut progressed = false;
            for binding in pending_returns {
                let Some(receiver) = binding.receiver.as_deref() else {
                    continue;
                };
                let receiver_lookup = env.receiver_expr_lookup(
                    &binding.caller_id,
                    receiver,
                    binding.scope,
                    binding.decl_start,
                    0,
                );
                let receiver_ty = match receiver_lookup {
                    ReceiverLookup::Known(rt) => rt.type_name,
                    _ => {
                        next.push(binding);
                        continue;
                    }
                };
                let type_name = if let Some(types) = env
                    .method_returns
                    .get(&(receiver_ty.clone(), binding.callee.clone()))
                {
                    Self::proven_return_type(types, binding.proven_try_unwrap)
                } else {
                    // Concrete generic owner (`W<A>`) with a method written on
                    // `impl<T> W<T>`: use the base lookup with proof-only
                    // substitution of the written generic argument.
                    match env.method_return_lookup(&receiver_ty, &binding.callee) {
                        ReceiverLookup::Known(rt) => Some(rt.type_name),
                        _ => None,
                    }
                };
                if let Some(type_name) = type_name {
                    env.push(
                        binding.caller_id,
                        binding.name,
                        binding.scope,
                        binding.decl_start,
                        ReceiverType {
                            type_name,
                            source: TypeSource::ReturnType,
                        },
                    );
                    progressed = true;
                } else {
                    next.push(binding);
                }
            }
            pending_returns = next;
            if !progressed {
                break;
            }
        }
        // `Some(x)` over a local with a written `Option<T>` binds `x` to the
        // written inner type `T`. Both halves come from source syntax; no
        // value or runtime type is inspected. A pattern inside a closure first
        // looks for an annotation in the same closure, then in the enclosing
        // function, so an outer `Option<T>` still binds an inner pattern.
        // Also used for Vec/array element facts (`Vec<T>` -> `T`) on simple index access.
        type OptionTypeMap =
            HashMap<(UnitId, String), Vec<(Option<SourceScope>, String, ReturnWrapper)>>;
        let mut option_types_map: OptionTypeMap = HashMap::new();
        for fact in &option_types {
            option_types_map
                .entry((fact.caller_id.clone(), fact.local_name.clone()))
                .or_default()
                .push((fact.scope, fact.type_name.clone(), fact.wrapper));
            if fact.wrapper == ReturnWrapper::Vec {
                env.element_types
                    .entry((fact.caller_id.clone(), fact.local_name.clone()))
                    .or_default()
                    .push((
                        fact.scope,
                        fact.decl_start,
                        ReceiverType {
                            type_name: fact.type_name.clone(),
                            source: TypeSource::Annotation,
                        },
                    ));
            }
        }
        for binding in pattern_bindings {
            let inner = option_types_map
                .get(&(binding.caller_id.clone(), binding.source.clone()))
                .and_then(|facts| {
                    facts
                        .iter()
                        .find(|(scope, _, wrapper)| {
                            *scope == binding.scope && *wrapper == binding.wrapper
                        })
                        .or_else(|| {
                            facts.iter().find(|(scope, _, wrapper)| {
                                scope.is_none() && *wrapper == binding.wrapper
                            })
                        })
                        .map(|(_, inner, _)| inner)
                });
            if let Some(type_name) = inner {
                env.push(
                    binding.caller_id.clone(),
                    binding.name.clone(),
                    binding.scope,
                    binding.decl_start,
                    ReceiverType {
                        type_name: type_name.clone(),
                        source: TypeSource::OptionPattern,
                    },
                );
            } else {
                env.push(
                    binding.caller_id,
                    binding.name,
                    binding.scope,
                    binding.decl_start,
                    ReceiverType {
                        type_name: String::new(),
                        source: TypeSource::OptionPattern,
                    },
                );
            }
        }
        for scope in scopes {
            if let Some(receiver) = &scope.receiver_scope {
                env.self_types
                    .insert(scope.unit_id.clone(), receiver.clone());
            }
        }
        // `x.clone()` carries the source local's already-written type. Resolve
        // in bounded passes so short chains work and a self-alias cannot loop.
        for _ in 0..4 {
            if aliases.is_empty() {
                break;
            }
            let mut pending = Vec::new();
            for alias in aliases {
                let resolved = match env.local_lookup(
                    &alias.caller_id,
                    &alias.type_name,
                    alias.scope,
                    alias.decl_start,
                ) {
                    ReceiverLookup::Known(found) => Some(found),
                    _ => None,
                };
                if let Some(found) = resolved {
                    env.push(
                        alias.caller_id,
                        alias.name,
                        alias.scope,
                        alias.decl_start,
                        ReceiverType {
                            type_name: found.type_name,
                            source: TypeSource::Alias,
                        },
                    );
                } else {
                    pending.push(alias);
                }
            }
            aliases = pending;
        }
        for field in fields {
            if field.field.starts_with("__embed__:") {
                let list = env.embedded_structs.entry(field.owner_type).or_default();
                if !list.contains(&field.type_name) {
                    list.push(field.type_name);
                }
                continue;
            }
            let type_name = if field.generic_param {
                format!("__GENERIC__::{}", field.type_name)
            } else {
                field.type_name
            };
            env.fields
                .insert((field.owner_type, field.field), type_name);
        }
        env
    }

    /// Embedded struct types of `owner`, grouped by BFS depth (up to depth 4),
    /// so Go's shallowest-embedding-wins and same-depth ambiguity rules can be
    /// enforced without cycles or guessing.
    pub(crate) fn embedded_layers(&self, owner: &str) -> Vec<Vec<String>> {
        let mut layers = Vec::new();
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        visited.insert(owner.to_string());
        let mut frontier: Vec<String> = vec![owner.to_string()];
        for _ in 0..4 {
            let mut next_layer = Vec::new();
            for curr in &frontier {
                let bare = curr.rsplit('.').next().unwrap_or(curr);
                if let Some(direct) = self
                    .embedded_structs
                    .get(curr)
                    .or_else(|| self.embedded_structs.get(bare))
                {
                    for emb in direct {
                        if visited.insert(emb.clone()) {
                            next_layer.push(emb.clone());
                        }
                    }
                }
            }
            if next_layer.is_empty() {
                break;
            }
            frontier = next_layer.clone();
            layers.push(next_layer);
        }
        layers
    }

    /// Store one written fact at its syntactic scope.
    fn push(
        &mut self,
        caller: UnitId,
        name: String,
        scope: Option<SourceScope>,
        decl_start: Option<usize>,
        fact: ReceiverType,
    ) {
        let name = Self::normalize_ident(&name).to_string();
        if let Some(scope) = scope {
            let entries = self
                .scoped_locals
                .entry(caller)
                .or_default()
                .entry(name)
                .or_default();
            // Same scope+decl: typed fact wins over conservative empty shadow.
            if let Some(existing) = entries
                .iter_mut()
                .find(|(s, ds, _)| *s == scope && *ds == decl_start)
            {
                if existing.2.type_name.is_empty() && !fact.type_name.is_empty() {
                    existing.2 = fact;
                } else if !existing.2.type_name.is_empty() && fact.type_name.is_empty() {
                    return;
                } else if existing.2 != fact {
                    entries.push((scope, decl_start, fact));
                }
                return;
            }
            entries.push((scope, decl_start, fact));
        } else {
            let entries = self
                .locals
                .entry(caller)
                .or_default()
                .entry(name)
                .or_default();
            if let Some(existing) = entries.iter_mut().find(|(ds, _)| *ds == decl_start) {
                if existing.1.type_name.is_empty() && !fact.type_name.is_empty() {
                    existing.1 = fact;
                } else if !existing.1.type_name.is_empty() && fact.type_name.is_empty() {
                    return;
                } else if existing.1 != fact {
                    entries.push((decl_start, fact));
                }
                return;
            }
            entries.push((decl_start, fact));
        }
    }

    fn visible_decl_start(call_start: Option<usize>, decl_start: Option<usize>) -> bool {
        match (call_start, decl_start) {
            (Some(call), Some(decl)) => decl <= call,
            _ => true,
        }
    }

    /// Resolve the type of a receiver expression such as `x`, `self`, or
    /// `self.config`. A chain is followed only through declared struct fields.
    /// `scope` is the enclosing closure of the call site, when any.
    #[cfg(test)]
    pub(crate) fn receiver(
        &self,
        caller: &UnitId,
        receiver: &str,
        scope: Option<SourceScope>,
    ) -> Option<ReceiverType> {
        match self.receiver_lookup(caller, receiver, scope, None) {
            ReceiverLookup::Known(fact) => Some(fact),
            _ => None,
        }
    }

    /// Same lookup, but keeps a known conflict distinguishable from an absent
    /// fact so the resolver can refuse the call instead of guessing.
    pub(crate) fn receiver_lookup(
        &self,
        caller: &UnitId,
        receiver: &str,
        scope: Option<SourceScope>,
        call_start: Option<usize>,
    ) -> ReceiverLookup {
        self.receiver_expr_lookup(caller, receiver, scope, call_start, 0)
    }

    fn receiver_expr_lookup(
        &self,
        caller: &UnitId,
        receiver: &str,
        scope: Option<SourceScope>,
        call_start: Option<usize>,
        depth: usize,
    ) -> ReceiverLookup {
        if depth > 8 {
            return ReceiverLookup::Unknown;
        }
        let text = Self::strip_receiver_wrappers(receiver);
        if text.is_empty() {
            return ReceiverLookup::Unknown;
        }
        if let Some(lookup) = self.call_receiver_lookup(caller, text, scope, call_start, depth) {
            return lookup;
        }
        let segments = match Self::split_receiver_segments(text) {
            Some(segments) => segments,
            None => return ReceiverLookup::Unknown,
        };
        let Some(first) = segments.first() else {
            return ReceiverLookup::Unknown;
        };
        let mut current = if first.ends_with(')') {
            match self.call_receiver_lookup(caller, first, scope, call_start, depth) {
                Some(ReceiverLookup::Known(fact)) => fact,
                Some(other) => return other,
                None => return ReceiverLookup::Unknown,
            }
        } else if let Some(base) = Self::index_segment_base(first) {
            match self.element_lookup(caller, base, scope, call_start) {
                ReceiverLookup::Known(fact) => fact,
                other => return other,
            }
        } else {
            match self.local_lookup(caller, first, scope, call_start) {
                ReceiverLookup::Known(fact) => fact,
                other => return other,
            }
        };
        if is_dyn_or_impl_trait_type(&current.type_name) {
            return ReceiverLookup::Unproven;
        }
        for field in &segments[1..] {
            if field.ends_with(')') {
                let method =
                    field[..Self::matching_open_paren(field).unwrap_or(field.len())].trim();
                if !Self::is_ident_like(method) {
                    return ReceiverLookup::Unknown;
                }
                current = match self.method_return_lookup(&current.type_name, method) {
                    ReceiverLookup::Known(fact) => fact,
                    other => return other,
                };
                continue;
            }
            if Self::index_segment_base(field).is_some() {
                // Indexing into a proven container element is only supported when the
                // base receiver itself is a written Vec/array element fact; field/index
                // chains like `obj.items[0]` stay conservative unless modeled explicitly.
                return ReceiverLookup::Unknown;
            }
            let (next, owner_for_subst) =
                if let Some(next) = self.fields.get(&(current.type_name.clone(), field.clone())) {
                    (next, current.type_name.clone())
                } else {
                    let base = current
                        .type_name
                        .split('<')
                        .next()
                        .unwrap_or(&current.type_name)
                        .trim();
                    let base_key = (base.to_string(), field.clone());
                    match self.fields.get(&base_key) {
                        Some(next) => (next, current.type_name.clone()),
                        None => return ReceiverLookup::Unknown,
                    }
                };
            let resolved_type = if let Some(param) = next.strip_prefix("__GENERIC__::") {
                substitute_generic_field(&owner_for_subst, param, &self.generic_owner_params)
                    .unwrap_or_else(|| next.clone())
            } else {
                next.clone()
            };
            if resolved_type.starts_with("__GENERIC__::")
                || is_dyn_or_impl_trait_type(&resolved_type)
            {
                return ReceiverLookup::Unproven;
            }
            current = ReceiverType {
                type_name: resolved_type,
                source: TypeSource::StructField,
            };
        }
        ReceiverLookup::Known(current)
    }

    fn strip_receiver_wrappers(mut text: &str) -> &str {
        loop {
            let trimmed = text.trim();
            let next = if let Some(inner) = trimmed.strip_prefix("&mut ") {
                inner
            } else if let Some(inner) = trimmed.strip_prefix('&') {
                inner
            } else if let Some(inner) = trimmed.strip_prefix('*') {
                inner
            } else if Self::is_wrapped_in_parens(trimmed) {
                &trimmed[1..trimmed.len() - 1]
            } else {
                return trimmed;
            };
            if next == trimmed {
                return trimmed;
            }
            text = next;
        }
    }

    fn is_wrapped_in_parens(text: &str) -> bool {
        if !(text.starts_with('(') && text.ends_with(')')) {
            return false;
        }
        let mut depth = 0i32;
        let mut in_str: Option<char> = None;
        let mut escaped = false;
        for (idx, ch) in text.char_indices() {
            if let Some(q) = in_str {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == q {
                    in_str = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => in_str = Some(ch),
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 && idx != text.len() - 1 {
                        return false;
                    }
                }
                _ => {}
            }
        }
        depth == 0
    }

    fn split_receiver_segments(text: &str) -> Option<Vec<String>> {
        let mut segments = Vec::new();
        let mut start = 0usize;
        let mut paren = 0i32;
        let mut bracket = 0i32;
        let mut brace = 0i32;
        let mut in_str: Option<char> = None;
        let mut escaped = false;
        for (idx, ch) in text.char_indices() {
            if let Some(q) = in_str {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == q {
                    in_str = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => in_str = Some(ch),
                '(' => paren += 1,
                ')' => paren -= 1,
                '[' => bracket += 1,
                ']' => bracket -= 1,
                '{' => brace += 1,
                '}' => brace -= 1,
                '.' if paren == 0 && bracket == 0 && brace == 0 => {
                    let segment = text[start..idx].trim();
                    if segment.is_empty() {
                        return None;
                    }
                    segments.push(segment.to_string());
                    start = idx + 1;
                }
                _ => {}
            }
        }
        if paren != 0 || bracket != 0 || brace != 0 || in_str.is_some() {
            return None;
        }
        let segment = text[start..].trim();
        if segment.is_empty() {
            return None;
        }
        segments.push(segment.to_string());
        Some(segments)
    }

    fn index_segment_base(segment: &str) -> Option<&str> {
        let trimmed = segment.trim();
        if !trimmed.ends_with(']') {
            return None;
        }
        let open = trimmed.find('[')?;
        let base = trimmed[..open].trim();
        if base.is_empty() || !Self::is_ident_like(base) {
            return None;
        }
        let inner = trimmed[open + 1..trimmed.len() - 1].trim();
        // Conservative: single-element index (integer literal, plain identifier,
        // or simple string literal key for maps). Reject slice ranges (`:`, `..`)
        // because slicing returns a slice rather than an element.
        if inner.is_empty() || inner.contains(':') || inner.contains("..") {
            return None;
        }
        let is_int = inner.chars().all(|c| c.is_ascii_digit() || c == '_');
        let is_ident = Self::is_ident_like(inner);
        let is_str_lit = inner.len() >= 2
            && inner.starts_with('"')
            && inner.ends_with('"')
            && !inner[1..inner.len() - 1].contains('"');
        if !(is_int || is_ident || is_str_lit) {
            return None;
        }
        Some(base)
    }

    fn call_receiver_lookup(
        &self,
        caller: &UnitId,
        text: &str,
        scope: Option<SourceScope>,
        call_start: Option<usize>,
        depth: usize,
    ) -> Option<ReceiverLookup> {
        if !text.ends_with(')') {
            return None;
        }
        let open = Self::matching_open_paren(text)?;
        let callee = text[..open].trim();
        if callee.is_empty() {
            return Some(ReceiverLookup::Unknown);
        }
        if callee.contains("::") && !callee.contains('.') {
            return Some(self.scoped_call_return_lookup(callee));
        }
        let callee_segments = Self::split_receiver_segments(callee)?;
        let (method, receiver_segments) = callee_segments.split_last()?;
        if !Self::is_ident_like(method) {
            return Some(ReceiverLookup::Unknown);
        }
        if receiver_segments.is_empty() {
            return Some(self.bare_call_return_lookup(method));
        }
        let receiver_expr = receiver_segments.join(".");
        let receiver_ty =
            match self.receiver_expr_lookup(caller, &receiver_expr, scope, call_start, depth + 1) {
                ReceiverLookup::Known(rt) => rt.type_name,
                other => return Some(other),
            };
        if is_dyn_or_impl_trait_type(&receiver_ty) {
            return Some(ReceiverLookup::Unproven);
        }
        Some(self.method_return_lookup(&receiver_ty, method))
    }

    fn matching_open_paren(text: &str) -> Option<usize> {
        let mut depth = 0i32;
        let mut in_str: Option<char> = None;
        let mut escaped = false;
        let mut open = None;
        for (idx, ch) in text.char_indices() {
            if let Some(q) = in_str {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == q {
                    in_str = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => in_str = Some(ch),
                '(' => {
                    if depth == 0 {
                        open = Some(idx);
                    }
                    depth += 1;
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 && idx != text.len() - 1 {
                        return None;
                    }
                }
                _ => {}
            }
        }
        if depth == 0 {
            open
        } else {
            None
        }
    }

    fn normalize_ident(text: &str) -> &str {
        text.trim().strip_prefix("r#").unwrap_or(text.trim())
    }

    fn is_ident_like(text: &str) -> bool {
        let text = Self::normalize_ident(text);
        let mut chars = text.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        (first.is_alphabetic() || first == '_') && chars.all(|ch| ch.is_alphanumeric() || ch == '_')
    }

    fn scoped_call_return_lookup(&self, callee: &str) -> ReceiverLookup {
        let segments: Vec<&str> = callee
            .split("::")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if segments.len() < 2 {
            return ReceiverLookup::Unknown;
        }
        let method = segments[segments.len() - 1];
        let owner = segments[segments.len() - 2];
        if !Self::is_ident_like(method) || !Self::is_ident_like(owner) {
            return ReceiverLookup::Unknown;
        }
        // Constructor-like `Type::new/default/from_*` or any method with a
        // unique written method return for this owner is acceptable only when
        // the owner name is a concrete type ident. No path guessing.
        let direct = self.method_return_lookup(owner, method);
        if direct != ReceiverLookup::Unknown {
            return direct;
        }
        // A free function in a module (`p::get()`) is not an impl method, so it
        // lives in `fn_returns`. Accept its written return type only when the
        // written qualifier path ends with exactly one matching signature's
        // module scope. Same-named functions in other modules cannot satisfy
        // the call, and a bare `get()` elsewhere can never satisfy `p::get()`.
        let written: Vec<&str> = segments[..segments.len() - 1]
            .iter()
            .filter(|s| **s != "crate" && **s != "self" && **s != "super")
            .copied()
            .collect();
        let Some(types) = self.fn_returns.get(method) else {
            return ReceiverLookup::Unknown;
        };
        let matched: Vec<&ReturnFact> = types
            .iter()
            .filter(|fact| {
                let scope_segments: Vec<&str> =
                    fact.scope.split("::").filter(|s| !s.is_empty()).collect();
                !scope_segments.is_empty()
                    && written.len() >= scope_segments.len()
                    && written[written.len() - scope_segments.len()..] == scope_segments[..]
            })
            .collect();
        if matched.len() != 1 || matched[0].wrapper.is_some() {
            return ReceiverLookup::Unknown;
        }
        ReceiverLookup::Known(ReceiverType {
            type_name: matched[0].type_name.clone(),
            source: TypeSource::ReturnType,
        })
    }

    fn bare_call_return_lookup(&self, callee: &str) -> ReceiverLookup {
        if !Self::is_ident_like(callee) {
            return ReceiverLookup::Unknown;
        }
        match self.fn_returns.get(callee) {
            Some(types) if types.len() == 1 && types[0].wrapper.is_none() => {
                ReceiverLookup::Known(ReceiverType {
                    type_name: types[0].type_name.clone(),
                    source: TypeSource::ReturnType,
                })
            }
            Some(types) if types.len() == 1 => ReceiverLookup::Unknown,
            Some(_) => ReceiverLookup::Conflict,
            None => ReceiverLookup::Unknown,
        }
    }

    fn method_return_lookup(&self, owner: &str, method: &str) -> ReceiverLookup {
        let key = (owner.to_string(), method.to_string());
        let mut types = self.method_returns.get(&key).cloned();
        let mut concrete_owner: Option<&str> = None;
        if types.is_none() {
            // A concrete owner such as `W<A>` uses methods written on the
            // generic impl `impl<T> W<T>`. The base lookup is the same proof
            // rule used for struct fields; substitute the written args into
            // the written return type before using it.
            let base = owner.split('<').next().unwrap_or(owner).trim();
            if base != owner && !base.is_empty() {
                let base_key = (base.to_string(), method.to_string());
                types = self.method_returns.get(&base_key).cloned();
                concrete_owner = Some(owner);
            }
        }
        match types {
            Some(types) if types.len() == 1 && types[0].wrapper.is_none() => {
                let mut type_name = types[0].type_name.clone();
                if let Some(owner_concrete) = concrete_owner {
                    if let Some(param) = type_name.strip_prefix("__GENERIC__::") {
                        type_name = substitute_generic_field(
                            owner_concrete,
                            param,
                            &self.generic_owner_params,
                        )
                        .unwrap_or(type_name);
                    } else if self
                        .generic_owner_params
                        .get(
                            owner_concrete
                                .split('<')
                                .next()
                                .unwrap_or(owner_concrete)
                                .trim(),
                        )
                        .is_some_and(|params| params.contains(&type_name))
                    {
                        type_name = substitute_generic_field(
                            owner_concrete,
                            &type_name,
                            &self.generic_owner_params,
                        )
                        .unwrap_or(type_name);
                    }
                }
                if is_dyn_or_impl_trait_type(&type_name) {
                    return ReceiverLookup::Unproven;
                }
                ReceiverLookup::Known(ReceiverType {
                    type_name,
                    source: TypeSource::ReturnType,
                })
            }
            Some(types) if types.len() == 1 => ReceiverLookup::Unknown,
            Some(_) => ReceiverLookup::Conflict,
            None => ReceiverLookup::Unknown,
        }
    }

    fn proven_return_type(types: &[ReturnFact], proven_try_unwrap: bool) -> Option<String> {
        if types.len() != 1 {
            return None;
        }
        let fact = &types[0];
        match fact.wrapper {
            None => Some(fact.type_name.clone()),
            Some(ReturnWrapper::Result) if proven_try_unwrap => Some(fact.type_name.clone()),
            _ => None,
        }
    }

    /// A name with two different declared types at the selected scope is a
    /// conflict, not unknown. A scoped binding is visible only inside the scope
    /// (or a nested one) that wrote it. Within the same scope, the latest
    /// binding whose declaration starts at or before the call site wins; this
    /// models Rust shadowing conservatively without treating later bindings as
    /// visible before their declaration.
    fn element_lookup(
        &self,
        caller: &UnitId,
        name: &str,
        scope: Option<SourceScope>,
        call_start: Option<usize>,
    ) -> ReceiverLookup {
        let name_norm = Self::normalize_ident(name).to_string();
        if let Some(facts) = self.element_types.get(&(caller.clone(), name_norm.clone())) {
            let mut best: Option<(i32, usize, &ReceiverType)> = None;
            let mut conflict = false;
            for (f_scope, decl_start, fact) in facts {
                if !Self::visible_decl_start(call_start, *decl_start) {
                    continue;
                }
                let scope_rank = match (scope, f_scope) {
                    (Some(call_scope), Some(binding_scope))
                        if binding_scope.contains(call_scope) =>
                    {
                        2i32
                    }
                    (_, None) => 1i32,
                    _ => continue,
                };
                let ds = decl_start.unwrap_or(usize::MIN);
                match best {
                    None => best = Some((scope_rank, ds, fact)),
                    Some((br, bds, _)) if scope_rank > br || (scope_rank == br && ds > bds) => {
                        best = Some((scope_rank, ds, fact));
                        conflict = false;
                    }
                    Some((br, bds, bf))
                        if scope_rank == br && ds == bds && bf.type_name != fact.type_name =>
                    {
                        conflict = true;
                    }
                    _ => {}
                }
            }
            if conflict {
                return ReceiverLookup::Conflict;
            }
            if let Some((_, _, fact)) = best {
                return ReceiverLookup::Known(fact.clone());
            }
        }

        let base = self.local_lookup(caller, name, scope, call_start);
        match base {
            ReceiverLookup::Known(fact) => {
                if matches!(
                    fact.type_name.as_str(),
                    "Vec" | "VecDeque" | "LinkedList" | "Option" | "Result"
                ) {
                    return ReceiverLookup::Unknown;
                }
                ReceiverLookup::Known(fact)
            }
            other => other,
        }
    }

    pub(crate) fn local_lookup(
        &self,
        caller: &UnitId,
        name: &str,
        scope: Option<SourceScope>,
        call_start: Option<usize>,
    ) -> ReceiverLookup {
        let name = Self::normalize_ident(name);
        if name == "self" || name == "Self" {
            if let Some(type_name) = self.self_types.get(caller) {
                return ReceiverLookup::Known(ReceiverType {
                    type_name: type_name.clone(),
                    source: TypeSource::ImplSelf,
                });
            }
        }
        if let Some(scope) = scope {
            if let Some(scoped) = self
                .scoped_locals
                .get(caller)
                .and_then(|names| names.get(name))
            {
                let mut scopes: Vec<SourceScope> = scoped
                    .iter()
                    .filter_map(|(key, _, _)| key.contains(scope).then_some(*key))
                    .collect();
                scopes.sort_by_key(|s| s.end - s.start);
                scopes.dedup();
                for enclosing in scopes {
                    let mut latest: Option<(usize, &ReceiverType)> = None;
                    let mut conflict = false;
                    for (decl_start, fact) in scoped.iter().filter_map(|(key, decl_start, fact)| {
                        (*key == enclosing && Self::visible_decl_start(call_start, *decl_start))
                            .then_some((*decl_start, fact))
                    }) {
                        let ds = decl_start.unwrap_or(usize::MIN);
                        match latest {
                            None => latest = Some((ds, fact)),
                            Some((best_ds, _)) if ds > best_ds => {
                                latest = Some((ds, fact));
                                conflict = false;
                            }
                            Some((best_ds, best_fact))
                                if ds == best_ds && best_fact.type_name != fact.type_name =>
                            {
                                if best_fact.type_name.is_empty() && !fact.type_name.is_empty() {
                                    latest = Some((ds, fact));
                                } else if !best_fact.type_name.is_empty()
                                    && fact.type_name.is_empty()
                                {
                                } else {
                                    conflict = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    if conflict {
                        return ReceiverLookup::Conflict;
                    }
                    if let Some((_, fact)) = latest {
                        if fact.type_name.is_empty() {
                            return ReceiverLookup::Unproven;
                        }
                        return ReceiverLookup::Known(fact.clone());
                    }
                }
            }
        }
        if let Some(facts) = self.locals.get(caller).and_then(|names| names.get(name)) {
            let mut latest: Option<(usize, &ReceiverType)> = None;
            let mut conflict = false;
            for (decl_start, fact) in facts.iter().filter_map(|(decl_start, fact)| {
                Self::visible_decl_start(call_start, *decl_start).then_some((*decl_start, fact))
            }) {
                let ds = decl_start.unwrap_or(usize::MIN);
                match latest {
                    None => latest = Some((ds, fact)),
                    Some((best_ds, _)) if ds > best_ds => {
                        latest = Some((ds, fact));
                        conflict = false;
                    }
                    Some((best_ds, best_fact))
                        if ds == best_ds && best_fact.type_name != fact.type_name =>
                    {
                        if best_fact.type_name.is_empty() && !fact.type_name.is_empty() {
                            latest = Some((ds, fact));
                        } else if !best_fact.type_name.is_empty() && fact.type_name.is_empty() {
                        } else {
                            conflict = true;
                        }
                    }
                    _ => {}
                }
            }
            if conflict {
                return ReceiverLookup::Conflict;
            }
            if let Some((_, fact)) = latest {
                if fact.type_name.is_empty() {
                    return ReceiverLookup::Unproven;
                }
                return ReceiverLookup::Known(fact.clone());
            }
        }
        ReceiverLookup::Unknown
    }
}

#[cfg(test)]
mod tests {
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
}
