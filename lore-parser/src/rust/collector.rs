use super::*;

#[derive(Debug, Clone)]
pub(super) enum Enclosing {
    /// `impl Bar` — methods scoped to `"Bar"` (plus a stable suffix when
    /// the file has repeated identical impl headers).
    Inherent { ty: String, suffix: Option<String> },
    /// `impl Trait for Bar` — methods scoped to `"Bar::Trait"`.
    TraitImpl {
        ty: String,
        tr: String,
        suffix: Option<String>,
    },
    /// `trait Trait` — methods scoped to `"Trait"`.
    TraitDef { name: String },
}

pub(super) type EnclosingOutput = (
    Vec<SemanticUnit>,
    Vec<Edge>,
    u32,
    Vec<UnresolvedImpl>,
    Vec<UnresolvedCall>,
    Vec<UnitScope>,
    Vec<UseDecl>,
    Vec<(UnitId, UseDecl, Option<SourceScope>)>,
    Vec<LocalBinding>,
    Vec<FieldType>,
    Vec<FunctionReturn>,
    Vec<ReturnBinding>,
    Vec<OptionType>,
    Vec<PatternBinding>,
    NameFacts,
    Vec<PathReference>,
);

/// Head names of the traits in a bound list: `Store + Send + 'a + ?Sized`
/// -> `["Store", "Send"]`. Higher-ranked and unparsable parts are dropped.
pub(super) fn bound_trait_names(bounds: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut parts = Vec::new();
    for (i, ch) in bounds.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            '+' if depth == 0 => {
                parts.push(&bounds[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&bounds[start..]);
    for part in parts {
        let part = part.trim();
        if part.is_empty()
            || part.starts_with('\'')
            || part.starts_with('?')
            || part.starts_with("for<")
        {
            continue;
        }
        let head = part.split(['<', '(']).next().unwrap_or("").trim();
        let last = head.rsplit("::").next().unwrap_or("").trim();
        let last = last.strip_prefix("r#").unwrap_or(last);
        if is_ident(last) && !names.iter().any(|n| n == last) {
            names.push(last.to_string());
        }
    }
    names
}

/// Split `text` on top-level commas (outside `<>`, `()` and `[]`).
fn top_level_commas(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let bytes = text.as_bytes();
    for (i, ch) in text.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            // `->` in `Fn(A) -> B` is not a closing angle bracket.
            '>' if i > 0 && bytes[i - 1] == b'-' => {}
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(&text[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// Trait bounds written on `node`'s generic parameter list and `where`
/// clause, for plain type parameters only.
fn generic_bounds_of(node: Node<'_>, bytes: &[u8]) -> Vec<GenericBound> {
    let mut out: Vec<GenericBound> = Vec::new();
    let mut add = |param: &str, bounds: &str| {
        let param = param.trim();
        if !is_ident(param) {
            return;
        }
        let traits = bound_trait_names(bounds);
        if traits.is_empty() {
            return;
        }
        match out.iter_mut().find(|b| b.param == param) {
            Some(existing) => {
                for name in traits {
                    if !existing.traits.contains(&name) {
                        existing.traits.push(name);
                    }
                }
            }
            None => out.push(GenericBound {
                param: param.to_string(),
                traits,
            }),
        }
    };
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "type_parameters" => {
                let text = node_text(child, bytes);
                let inner = text
                    .trim()
                    .strip_prefix('<')
                    .and_then(|t| t.strip_suffix('>'))
                    .unwrap_or("");
                for part in top_level_commas(inner) {
                    let part = part.split('=').next().unwrap_or(part);
                    if let Some((param, bounds)) = part.split_once(':') {
                        add(param, bounds);
                    }
                }
            }
            "where_clause" => {
                let text = node_text(child, bytes);
                let inner = text.trim().strip_prefix("where").unwrap_or("");
                for part in top_level_commas(inner) {
                    if let Some((param, bounds)) = part.split_once(':') {
                        add(param, bounds);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The string of a `#[path = "..."]` attribute attached to `node`.
fn path_attribute(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut current = node.prev_named_sibling();
    while let Some(sibling) = current {
        match sibling.kind() {
            "attribute_item" => {
                let text: String = node_text(sibling, bytes).split_whitespace().collect();
                if let Some(rest) = text.strip_prefix("#[path=\"") {
                    return rest.split('"').next().map(str::to_string);
                }
            }
            "line_comment" | "block_comment" => {}
            _ => return None,
        }
        current = sibling.prev_named_sibling();
    }
    None
}

/// Written visibility of an item node.
fn visibility_of(node: Node<'_>, bytes: &[u8]) -> Visibility {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() != "visibility_modifier" {
            continue;
        }
        let text: String = node_text(child, bytes).split_whitespace().collect();
        return match text.as_str() {
            "pub" => Visibility::Public,
            "pub(crate)" => Visibility::Crate,
            "pub(super)" => Visibility::Super,
            "pub(self)" => Visibility::Private,
            _ => Visibility::Restricted,
        };
    }
    Visibility::Private
}

/// Path segments written before a type head: `&mut crate::a::Foo<T>` ->
/// `["crate", "a"]`. Empty for a bare name or an unsupported shape.
pub(super) fn head_path(text: &str) -> Vec<String> {
    let mut t = text.trim();
    loop {
        let next = t
            .strip_prefix('&')
            .or_else(|| t.strip_prefix("mut "))
            .or_else(|| t.strip_prefix("dyn "))
            .map(str::trim_start);
        match next {
            Some(rest) => t = rest,
            None => break,
        }
    }
    if t.starts_with('\'') {
        // `&'a Foo`: drop the lifetime token.
        t = t.split_once(' ').map_or("", |(_, rest)| rest).trim_start();
        t = t.strip_prefix("mut ").unwrap_or(t).trim_start();
    }
    let head = t.split('<').next().unwrap_or("").trim();
    let segments: Vec<&str> = head.split("::").map(str::trim).collect();
    if segments.len() < 2 || !segments.iter().all(|s| is_ident(s)) {
        return Vec::new();
    }
    segments[..segments.len() - 1]
        .iter()
        .map(|s| s.strip_prefix("r#").unwrap_or(s).to_string())
        .collect()
}

/// Record every path-qualified name written under `node`. For `a::b::C::new`
/// this records `(b, [a])`, `(C, [a, b])` and `(new, [a, b, C])`; the reader
/// only consults the entry whose name matches the type it is binding.
fn collect_qualified(node: Node<'_>, bytes: &[u8], unit: &UnitId, out: &mut Vec<QualifiedName>) {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if matches!(
            current.kind(),
            "scoped_identifier" | "scoped_type_identifier"
        ) {
            let text = node_text(current, bytes);
            let segments: Vec<&str> = text.split("::").map(str::trim).collect();
            if segments.iter().all(|s| is_ident(s)) {
                for i in 1..segments.len() {
                    let fact = QualifiedName {
                        unit_id: unit.clone(),
                        name: segments[i]
                            .strip_prefix("r#")
                            .unwrap_or(segments[i])
                            .to_string(),
                        path: segments[..i]
                            .iter()
                            .map(|s| s.strip_prefix("r#").unwrap_or(s).to_string())
                            .collect(),
                    };
                    if !out.contains(&fact) {
                        out.push(fact);
                    }
                }
                continue;
            }
        }
        let mut cursor = current.walk();
        for child in current.named_children(&mut cursor) {
            stack.push(child);
        }
    }
}

impl Enclosing {
    /// Scope string for methods, prefixed with the module path when nested.
    fn method_scope(&self, mod_path: &[String]) -> String {
        let base = match self {
            Self::Inherent { ty, suffix } => suffix
                .as_ref()
                .map_or_else(|| ty.clone(), |s| format!("{ty}{s}")),
            Self::TraitImpl { ty, tr, suffix } => {
                let base = format!("{ty}::{tr}");
                match suffix.as_ref() {
                    Some(s) => format!("{base}{s}"),
                    None => base,
                }
            }
            Self::TraitDef { name } => name.clone(),
        };
        prefix_mod_path(mod_path, &base)
    }

    /// Canonical receiver type, if this context declares a method on a type.
    /// Trait-impl identities are `Type::Trait`, but Rust also allows
    /// `Type::method()` calls, so the type is exported separately.
    fn receiver_type(&self) -> Option<String> {
        match self {
            // The impl *identity* scope keeps the written header (including
            // generics) so unit IDs stay stable. The receiver type used for
            // call resolution must be canonical: a written `Collector<'a>` and
            // a constructor path `Collector::new()` name the same type.
            Self::Inherent { ty, .. } | Self::TraitImpl { ty, .. } => {
                Some(normalize_type_text(ty).unwrap_or_else(|| ty.clone()))
            }
            // A trait default method has `self: Self`, which implements this
            // trait. Using the trait name as the written receiver makes
            // `self.method()` an exact `Trait::method` lookup instead of a
            // bare-name guess. It is scoped to the trait, so another trait's
            // same-named method cannot satisfy it.
            Self::TraitDef { name } => Some(name.clone()),
        }
    }
}

/// Accumulates units plus `(parent, child)` containment links during the walk.
pub(super) struct Collector<'a> {
    file_path: &'a str,
    bytes: &'a [u8],
    units: Vec<SemanticUnit>,
    links: Vec<(UnitId, UnitId, EdgeKind)>,
    /// How many impl blocks share each header key in this file. A suffix
    /// is only needed when this count is greater than one.
    impl_counts: HashMap<String, usize>,
    /// Counter for byte-identical impl blocks sharing a header key. Only
    /// used as a last-resort tie-breaker: identical text has no other
    /// stable discriminator.
    impl_occurrences: HashMap<String, usize>,
    /// Local type registry: type name -> UnitId. Registered for
    /// Struct, Enum, and Trait only (not File, Module, Function,
    /// Method, Impl, or tests modules). Used for Implements edges.
    /// Declared type names in this file. A name declared twice is `None`:
    /// same-file `Implements` resolution must skip it instead of silently
    /// binding to whichever declaration happened to be walked last.
    type_registry: HashMap<String, Option<UnitId>>,
    /// `(Type, Trait, impl UnitId)` triples from `impl Trait for Type`,
    /// resolved in `finish()` once every type in the file has been
    /// registered. Deferring this makes implements edges independent of
    /// source order (an impl may legally precede its type's declaration).
    pending_impls: Vec<(String, String, UnitId)>,
    /// Endpoints not found in this file, handed to `lore scan` for
    /// project-wide resolution. Keeps this backend pure and per-file.
    unresolved_impls: Vec<UnresolvedImpl>,
    /// Call expressions with qualifier context, resolved project-wide.
    unresolved_calls: Vec<UnresolvedCall>,
    /// Scope strings of emitted units (schema-safe call resolution seam).
    unit_scopes: Vec<UnitScope>,
    /// File-level `use` declarations for alias-aware resolution.
    use_decls: Vec<UseDecl>,
    /// Body-local `use` declarations, keyed by the enclosing function/method.
    local_use_decls: Vec<(UnitId, UseDecl, Option<SourceScope>)>,
    /// Explicitly typed locals and parameters, keyed by their enclosing unit.
    local_bindings: Vec<LocalBinding>,
    /// Declared struct field types for receiver-chain following.
    field_types: Vec<FieldType>,
    /// Explicit `-> Type` written on function signatures.
    function_returns: Vec<FunctionReturn>,
    /// `let x = helper()` bindings awaiting a written return type.
    return_bindings: Vec<ReturnBinding>,
    /// Written `Option<T>` inner types for typed locals.
    option_types: Vec<OptionType>,
    /// `Some(x)`/`Ok(x)` patterns awaiting a matching wrapper fact.
    pattern_bindings: Vec<PatternBinding>,
    /// Count of unsafe fn / unsafe impl / unsafe {} blocks.
    unsafe_count: u32,
    /// Name-binding facts (module path, visibility, generics, shadows).
    name_facts: NameFacts,
    /// Generic type parameters of the `impl`/`trait` currently being walked.
    enclosing_generics: Vec<String>,
    /// Their trait bounds.
    enclosing_bounds: Vec<GenericBound>,
    /// Value-position and macro-token path references per body.
    references: Vec<PathReference>,
}

impl<'a> Collector<'a> {
    pub(super) fn new(file_path: &'a str, source: &'a str) -> Self {
        Self {
            file_path,
            bytes: source.as_bytes(),
            units: Vec::new(),
            links: Vec::new(),
            impl_counts: HashMap::new(),
            impl_occurrences: HashMap::new(),
            type_registry: HashMap::new(),
            pending_impls: Vec::new(),
            unresolved_impls: Vec::new(),
            unresolved_calls: Vec::new(),
            unit_scopes: Vec::new(),
            use_decls: Vec::new(),
            local_use_decls: Vec::new(),
            local_bindings: Vec::new(),
            field_types: Vec::new(),
            function_returns: Vec::new(),
            return_bindings: Vec::new(),
            option_types: Vec::new(),
            pattern_bindings: Vec::new(),
            unsafe_count: 0,
            name_facts: NameFacts::default(),
            enclosing_generics: Vec::new(),
            enclosing_bounds: Vec::new(),
            references: Vec::new(),
        }
    }

    pub(super) fn collect(&mut self, root: Node<'_>) -> Result<(), ParserError> {
        debug_assert_eq!(root.kind(), "source_file");
        self.impl_counts = count_impl_headers(root, self.bytes);

        // 1. File unit first: identity from (File, path, basename),
        //    content hash from the full source.
        let mut file_unit = SemanticUnit::new(
            UnitKind::File,
            self.file_path,
            file_name_of(self.file_path),
            str_of(self.bytes),
        )?;
        file_unit.set_language(Language::Rust);
        if let Some(doc) = file_inner_doc(root, self.bytes) {
            attach_doc(&mut file_unit, &doc);
        }
        let file_id = self.push_unit(file_unit, None);

        // 2. Top-level items, in source order.
        self.walk_item_list(root, &file_id, &Vec::new(), None)?;
        Ok(())
    }

    pub(super) fn finish(mut self) -> EnclosingOutput {
        // Resolve after the whole file has been walked: an `impl` may appear
        // before its `struct`/`enum`/`trait` declaration in valid Rust.
        // Anything still unresolved is exported for project-wide resolution.
        for (ty, tr, impl_id) in &self.pending_impls {
            // If `tr` was explicitly imported from a non-local root (e.g.
            // `use std::fmt::Display;` or `use serde::Serialize;`), never bind
            // it to an unrelated local trait of the same name.
            let imported_external_trait = self.use_decls.iter().any(|d| {
                !d.is_glob
                    && d.alias == *tr
                    && d.path
                        .first()
                        .is_some_and(|root| !matches!(root.as_str(), "crate" | "self" | "super"))
            });
            if imported_external_trait {
                continue;
            }
            let ty_id = self.type_registry.get(ty).cloned().flatten();
            let tr_id = self.type_registry.get(tr).cloned().flatten();
            match (ty_id, tr_id) {
                (Some(ty_id), Some(tr_id)) => {
                    self.links.push((ty_id, tr_id, EdgeKind::Implements));
                }
                _ => self.unresolved_impls.push(UnresolvedImpl {
                    type_name: ty.clone(),
                    trait_name: tr.clone(),
                    impl_unit_id: impl_id.clone(),
                    impl_type_params: Vec::new(),
                    has_where_clause: false,
                }),
            }
        }
        let edges = self
            .links
            .into_iter()
            .map(|(from, to, kind)| Edge::new(from, to, kind))
            .collect();
        (
            self.units,
            edges,
            self.unsafe_count,
            self.unresolved_impls,
            self.unresolved_calls,
            self.unit_scopes,
            self.use_decls,
            self.local_use_decls,
            self.local_bindings,
            self.field_types,
            self.function_returns,
            self.return_bindings,
            self.option_types,
            self.pattern_bindings,
            self.name_facts,
            self.references,
        )
    }

    /// Record where a unit was declared and what its header binds.
    fn note_unit(
        &mut self,
        id: &UnitId,
        mod_path: &[String],
        node: Node<'_>,
        generic_params: Vec<String>,
        parent_id: Option<&UnitId>,
    ) {
        // A method sees its own bounds and those of the enclosing impl/trait.
        let mut generic_bounds = if parent_id.is_some() {
            self.enclosing_bounds.clone()
        } else {
            Vec::new()
        };
        for bound in generic_bounds_of(node, self.bytes) {
            match generic_bounds.iter_mut().find(|b| b.param == bound.param) {
                Some(existing) => {
                    for name in bound.traits {
                        if !existing.traits.contains(&name) {
                            existing.traits.push(name);
                        }
                    }
                }
                None => generic_bounds.push(bound),
            }
        }
        self.name_facts.units.push(UnitNameFact {
            unit_id: id.clone(),
            module_path: mod_path.to_vec(),
            visibility: visibility_of(node, self.bytes),
            generic_params,
            parent_id: parent_id.cloned(),
            generic_bounds,
        });
    }

    /// Module-level names declared by items that are not units.
    fn note_shadow(&mut self, node: Node<'_>, mod_path: &[String]) {
        let name = item_name(node, self.bytes);
        if let Some(name) = name {
            self.name_facts.shadows.push(ModuleShadow {
                module_path: mod_path.to_vec(),
                name,
            });
        }
    }

    /// Register a declared type name. A second declaration with the same name
    /// makes the key ambiguous; both same-file and project-wide `Implements`
    /// resolution then skip it rather than guessing an endpoint.
    fn register_type(&mut self, name: String, id: UnitId) {
        match self.type_registry.entry(name) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Some(id));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                if slot.get().as_ref() != Some(&id) {
                    slot.insert(None);
                }
            }
        }
    }

    /// Push a unit and remember the scope used for its identity. Keeping this
    /// in one place guarantees every emitted unit has a matching `UnitScope`,
    /// so `lore scan` can build scoped call indices without touching IR.
    fn push_unit(&mut self, unit: SemanticUnit, scope: Option<&str>) -> UnitId {
        let id = unit.id.clone();
        self.units.push(unit);
        self.unit_scopes.push(UnitScope {
            unit_id: id.clone(),
            scope: scope.unwrap_or("").to_string(),
            receiver_scope: None,
        });
        id
    }

    /// Walk the direct item children of `container` (either the `source_file`
    /// root or a `declaration_list` body). Unknown/tolerant nodes are skipped.
    fn walk_item_list(
        &mut self,
        container: Node<'_>,
        parent_id: &UnitId,
        mod_path: &[String],
        enclosing: Option<&Enclosing>,
    ) -> Result<(), ParserError> {
        let mut cursor = container.walk();
        // Collect node handles first so the cursor borrow ends before
        // the recursive mutable borrow of `self`.
        let children: Vec<Node<'_>> = container.named_children(&mut cursor).collect();
        for child in children {
            self.walk_item(child, parent_id, mod_path, enclosing)?;
        }
        Ok(())
    }

    fn walk_item(
        &mut self,
        node: Node<'_>,
        parent_id: &UnitId,
        mod_path: &[String],
        enclosing: Option<&Enclosing>,
    ) -> Result<(), ParserError> {
        match node.kind() {
            "function_item" | "function_signature_item" => {
                self.emit_function(node, parent_id, mod_path, enclosing)
            }
            "struct_item" => self.emit_simple_item(node, UnitKind::Struct, parent_id, mod_path),
            "enum_item" => self.emit_simple_item(node, UnitKind::Enum, parent_id, mod_path),
            "trait_item" => self.emit_trait(node, parent_id, mod_path),
            "impl_item" => self.emit_impl(node, parent_id, mod_path),
            "mod_item" => self.emit_module(node, parent_id, mod_path),
            "use_declaration" => {
                self.use_decls
                    .extend(parse_use_decls(node, self.bytes, mod_path));
                Ok(())
            }
            // Not units, but they occupy the module's type or value namespace
            // and therefore shadow glob imports and the prelude.
            "type_item" | "union_item" | "const_item" | "static_item" if enclosing.is_none() => {
                self.note_shadow(node, mod_path);
                Ok(())
            }
            // `extern crate foo as bar;` binds `bar` to the crate root, like
            // `use ::foo as bar;`, and `pub extern crate` re-exports it.
            "extern_crate_declaration" if enclosing.is_none() => {
                let name = node
                    .child_by_field_name("name")
                    .and_then(|n| ident_text(n, self.bytes));
                let alias = node
                    .child_by_field_name("alias")
                    .and_then(|n| ident_text(n, self.bytes));
                if let Some(name) = name {
                    self.use_decls.push(UseDecl {
                        alias: alias.clone().unwrap_or_else(|| name.clone()),
                        path: vec![name],
                        is_glob: false,
                        is_pub: visibility_of(node, self.bytes) != Visibility::Private,
                        module_path: mod_path.to_vec(),
                        alias_explicit: alias.is_some(),
                    });
                }
                Ok(())
            }
            "foreign_mod_item" if enclosing.is_none() => {
                if let Some(body) = find_body(node) {
                    let mut cursor = body.walk();
                    let children: Vec<Node<'_>> = body.named_children(&mut cursor).collect();
                    for child in children {
                        if matches!(child.kind(), "function_signature_item" | "static_item") {
                            self.note_shadow(child, mod_path);
                        }
                    }
                }
                Ok(())
            }
            // MVP skip: macros, comments, attributes, ERROR nodes, and
            // anything unrecognized.
            _ => Ok(()),
        }
    }

    /// Free function, or method when inside an impl/trait context.
    fn emit_function(
        &mut self,
        node: Node<'_>,
        parent_id: &UnitId,
        mod_path: &[String],
        enclosing: Option<&Enclosing>,
    ) -> Result<(), ParserError> {
        let Some(name) = item_name(node, self.bytes) else {
            return Ok(()); // broken partial node: skip, don't fail the file
        };
        if has_unsafe_direct_child(node) {
            self.unsafe_count += 1;
        }
        let (kind, scope, receiver_scope) = match enclosing {
            Some(enc) => (
                UnitKind::Method,
                Some(enc.method_scope(mod_path)),
                enc.receiver_type(),
            ),
            None => (UnitKind::Function, opt_mod_scope(mod_path), None),
        };
        // An explicit `-> Type` in the signature is a written fact. Wrappers
        // `Result<T, E>` and `Option<T>` are unwrapped only because T is also
        // written. `Self` in a method resolves to the impl owner type; in a
        // free function it has no concrete written type and is skipped.
        let written_return = node
            .child_by_field_name("return_type")
            .and_then(|node| written_return_type(node_text(node, self.bytes)));
        let function_name = name.clone();
        let mut unit = SemanticUnit::new_scoped(
            kind,
            self.file_path,
            name,
            node_text(node, self.bytes),
            scope.as_deref(),
        )?;
        unit.set_language(Language::Rust);
        if let Some(doc) = leading_doc(node, self.bytes) {
            attach_doc(&mut unit, &doc);
        }
        let caller_id = self.push_unit(unit, scope.as_deref());
        let mut generic_params = self.enclosing_generics.clone();
        for param in self.collect_generic_type_params(node) {
            if !generic_params.contains(&param) {
                generic_params.push(param);
            }
        }
        self.note_unit(
            &caller_id,
            mod_path,
            node,
            generic_params,
            enclosing.map(|_| parent_id),
        );
        collect_qualified(node, self.bytes, &caller_id, &mut self.name_facts.qualified);
        let owner_type = receiver_scope
            .as_ref()
            .and_then(|owner| normalize_type_text(owner));
        if let Some((type_name, wrapper)) = written_return {
            let resolved = if type_name == "Self" {
                owner_type.clone()
            } else {
                Some(type_name)
            };
            if let Some(type_name) = resolved {
                self.function_returns.push(FunctionReturn {
                    unit_id: caller_id.clone(),
                    name: function_name,
                    owner_type,
                    type_name,
                    wrapper,
                });
            }
        }
        if let Some(receiver_scope) = &receiver_scope {
            if let Some(record) = self
                .unit_scopes
                .iter_mut()
                .rev()
                .find(|s| s.unit_id == caller_id)
            {
                record.receiver_scope = Some(receiver_scope.clone());
            }
        }
        // `self` has the impl's receiver type. This is a syntax fact from the
        // `impl` header, not an inferred type.
        if let Some(receiver_type) = receiver_scope {
            self.local_bindings.push(LocalBinding {
                caller_id: caller_id.clone(),
                name: "self".to_string(),
                type_name: normalize_type_text(&receiver_type).unwrap_or(receiver_type),
                source: TypeSource::ImplSelf,
                scope: None,
                decl_start: None,
            });
        }
        // Typed parameters are stable local facts for `param.method()` calls.
        if let Some(params) = node.child_by_field_name("parameters") {
            let mut cursor = params.walk();
            for param in params.named_children(&mut cursor) {
                if param.kind() != "parameter" {
                    continue;
                }
                let Some(pattern) = param.child_by_field_name("pattern") else {
                    continue;
                };
                let Some(ty) = param.child_by_field_name("type") else {
                    continue;
                };
                let decl_start = Some(param.start_byte());
                let mut emitted_typed = false;
                if pattern.kind() == "identifier" {
                    if let Some(mut binding) = binding_from_node(
                        param,
                        self.bytes,
                        &caller_id,
                        TypeSource::Parameter,
                        None,
                    ) {
                        binding.decl_start = decl_start;
                        self.local_bindings.push(binding);
                        emitted_typed = true;
                    }
                } else {
                    emitted_typed = push_typed_pattern_bindings_for_param(
                        pattern,
                        ty,
                        &mut BindCtx {
                            bytes: self.bytes,
                            caller: &caller_id,
                            source: TypeSource::Parameter,
                            scope: None,
                            decl_start,
                            bindings: &mut self.local_bindings,
                            field_types: &self.field_types,
                        },
                    );
                }
                if let Some(fact) = option_type_from_node(param, self.bytes, &caller_id, None) {
                    self.option_types.push(fact);
                }
                if !emitted_typed {
                    let mut names = Vec::new();
                    collect_pattern_idents(pattern, self.bytes, &mut names);
                    for name in names {
                        self.local_bindings.push(LocalBinding {
                            caller_id: caller_id.clone(),
                            name,
                            type_name: String::new(),
                            source: TypeSource::Annotation,
                            scope: None,
                            decl_start,
                        });
                    }
                }
            }
        }
        self.links
            .push((parent_id.clone(), caller_id.clone(), EdgeKind::Contains));

        // Call graph: record callee names, body-local `use` declarations, and
        // explicitly typed locals. Resolution happens later in `lore scan`
        // against the project-wide index, so this backend stays pure per-file.
        if let Some(body) = node.child_by_field_name("body") {
            super::reach::collect_references(
                body,
                self.bytes,
                &caller_id,
                node.child_by_field_name("parameters"),
                &mut self.references,
            );
            collect_body_items(
                body,
                None,
                &mut BodyCtx {
                    bytes: self.bytes,
                    caller: &caller_id,
                    calls: &mut self.unresolved_calls,
                    uses: &mut self.local_use_decls,
                    bindings: &mut self.local_bindings,
                    return_bindings: &mut self.return_bindings,
                    option_types: &mut self.option_types,
                    pattern_bindings: &mut self.pattern_bindings,
                    field_types: &self.field_types,
                },
            );
        }
        Ok(())
    }

    fn collect_generic_type_params(&self, node: Node<'_>) -> Vec<String> {
        let mut out = Vec::new();
        let mut tp = node.child_by_field_name("type_parameters");
        if tp.is_none() {
            let mut c = node.walk();
            for ch in node.named_children(&mut c) {
                if ch.kind() == "type_parameters" {
                    tp = Some(ch);
                    break;
                }
            }
        }
        let Some(tp) = tp else {
            return out;
        };
        let mut cursor = tp.walk();
        for child in tp.named_children(&mut cursor) {
            match child.kind() {
                "type_identifier" => {
                    if let Some(name) = ident_text(child, self.bytes) {
                        if is_ident(&name) {
                            out.push(name);
                        }
                    }
                }
                "type_parameter" => {
                    // type_parameter may have name field or first type_identifier child
                    if let Some(name_node) = child.child_by_field_name("name") {
                        if let Some(name) = ident_text(name_node, self.bytes) {
                            if is_ident(&name) {
                                out.push(name);
                            }
                        }
                    } else {
                        let mut cc = child.walk();
                        for gc in child.named_children(&mut cc) {
                            if gc.kind() == "type_identifier" {
                                if let Some(name) = ident_text(gc, self.bytes) {
                                    if is_ident(&name) {
                                        out.push(name);
                                    }
                                }
                                break;
                            }
                        }
                    }
                }
                "constrained_type_parameter" => {
                    if let Some(left) = child
                        .child_by_field_name("left")
                        .or_else(|| child.named_child(0))
                    {
                        if let Some(name) = ident_text(left, self.bytes) {
                            if is_ident(&name) {
                                out.push(name);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Walk a struct body and record declared field types. Recursing keeps
    /// this independent of grammar-level container node names.
    fn collect_struct_fields(&mut self, node: Node<'_>, owner: &str, generic_params: &[String]) {
        if node.kind() == "ordered_field_declaration_list" {
            // tree-sitter-rust puts each field's type directly under the list
            // (`type:` children), with optional visibility and attributes
            // before it; there is no per-field wrapper node.
            let mut oc = node.walk();
            let mut tuple_idx: usize = 0;
            for of in node.named_children(&mut oc) {
                if matches!(
                    of.kind(),
                    "visibility_modifier" | "line_comment" | "block_comment" | "attribute_item"
                ) {
                    continue;
                }
                if let Some(type_name) = normalize_type_text(node_text(of, self.bytes)) {
                    let generic_param = generic_params.iter().any(|p| p == &type_name);
                    self.field_types.push(FieldType {
                        owner_type: owner.to_string(),
                        field: tuple_idx.to_string(),
                        generic_index: generic_params.iter().position(|p| p == &type_name),
                        type_name,
                        generic_param,
                    });
                }
                tuple_idx += 1;
            }
            return;
        }
        let mut cursor = node.walk();
        let mut tuple_idx: usize = 0;
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "field_declaration" => {
                    let Some(name_node) = child.child_by_field_name("name") else {
                        continue;
                    };
                    let Some(type_node) = child.child_by_field_name("type") else {
                        continue;
                    };
                    let Some(field) = ident_text(name_node, self.bytes) else {
                        continue;
                    };
                    if !is_ident(&field) {
                        continue;
                    }
                    let type_text = node_text(type_node, self.bytes);
                    // `items: Vec<T>` / `[T; N]` / `&[T]`: the element type,
                    // keyed `items[]`, types `for x in &self.items`.
                    if let Some(element) = vec_inner_type(type_text) {
                        let generic_param = generic_params.iter().any(|p| p == &element);
                        self.field_types.push(FieldType {
                            owner_type: owner.to_string(),
                            field: format!("{field}[]"),
                            generic_index: generic_params.iter().position(|p| p == &element),
                            type_name: element,
                            generic_param,
                        });
                    }
                    if let Some(type_name) = normalize_type_text(type_text) {
                        let generic_param = generic_params.iter().any(|p| p == &type_name);
                        self.field_types.push(FieldType {
                            owner_type: owner.to_string(),
                            field,
                            generic_index: generic_params.iter().position(|p| p == &type_name),
                            type_name,
                            generic_param,
                        });
                    }
                }
                "ordered_field_declaration_list" => {
                    let mut oc = child.walk();
                    for of in child.named_children(&mut oc) {
                        let ok = of.kind();
                        if matches!(
                            ok,
                            "visibility_modifier"
                                | "line_comment"
                                | "block_comment"
                                | "attribute_item"
                        ) {
                            continue;
                        }
                        if ok == "ordered_field_declaration" {
                            let mut tc = of.walk();
                            for tchild in of.named_children(&mut tc) {
                                let tk = tchild.kind();
                                if matches!(
                                    tk,
                                    "visibility_modifier"
                                        | "line_comment"
                                        | "block_comment"
                                        | "attribute_item"
                                ) {
                                    continue;
                                }
                                if let Some(type_name) =
                                    normalize_type_text(node_text(tchild, self.bytes))
                                {
                                    let generic_param =
                                        generic_params.iter().any(|p| p == &type_name);
                                    self.field_types.push(FieldType {
                                        owner_type: owner.to_string(),
                                        field: tuple_idx.to_string(),
                                        generic_index: generic_params
                                            .iter()
                                            .position(|p| p == &type_name),
                                        type_name,
                                        generic_param,
                                    });
                                    tuple_idx += 1;
                                }
                                break;
                            }
                        } else if let Some(type_name) =
                            normalize_type_text(node_text(of, self.bytes))
                        {
                            // tree-sitter-rust may expose tuple fields as type nodes directly
                            let generic_param = generic_params.iter().any(|p| p == &type_name);
                            self.field_types.push(FieldType {
                                owner_type: owner.to_string(),
                                field: tuple_idx.to_string(),
                                generic_index: generic_params.iter().position(|p| p == &type_name),
                                type_name,
                                generic_param,
                            });
                            tuple_idx += 1;
                        } else {
                            self.collect_struct_fields(of, owner, generic_params);
                        }
                    }
                }
                "ordered_field_declaration" => {
                    let mut tc = child.walk();
                    for tchild in child.named_children(&mut tc) {
                        let tk = tchild.kind();
                        if matches!(
                            tk,
                            "visibility_modifier"
                                | "line_comment"
                                | "block_comment"
                                | "attribute_item"
                        ) {
                            continue;
                        }
                        if let Some(type_name) = normalize_type_text(node_text(tchild, self.bytes))
                        {
                            let generic_param = generic_params.iter().any(|p| p == &type_name);
                            self.field_types.push(FieldType {
                                owner_type: owner.to_string(),
                                field: tuple_idx.to_string(),
                                generic_index: generic_params.iter().position(|p| p == &type_name),
                                type_name,
                                generic_param,
                            });
                            tuple_idx += 1;
                        }
                        break;
                    }
                }
                _ => {
                    self.collect_struct_fields(child, owner, generic_params);
                }
            }
        }
    }

    /// Struct / enum: leaf items with no method children of their own.
    fn emit_simple_item(
        &mut self,
        node: Node<'_>,
        kind: UnitKind,
        parent_id: &UnitId,
        mod_path: &[String],
    ) -> Result<(), ParserError> {
        let Some(name) = item_name(node, self.bytes) else {
            return Ok(());
        };
        let scope = opt_mod_scope(mod_path);
        let mut unit = SemanticUnit::new_scoped(
            kind,
            self.file_path,
            name.clone(),
            node_text(node, self.bytes),
            scope.as_deref(),
        )?;
        unit.set_language(Language::Rust);
        if let Some(doc) = leading_doc(node, self.bytes) {
            attach_doc(&mut unit, &doc);
        }
        let unit_id = self.push_unit(unit, scope.as_deref());
        let own_generics = self.collect_generic_type_params(node);
        self.note_unit(&unit_id, mod_path, node, own_generics, None);
        collect_qualified(node, self.bytes, &unit_id, &mut self.name_facts.qualified);
        self.links
            .push((parent_id.clone(), unit_id.clone(), EdgeKind::Contains));
        if kind == UnitKind::Struct {
            let generic_params = self.collect_generic_type_params(node);
            self.collect_struct_fields(node, &name, &generic_params);
        }
        if kind == UnitKind::Enum {
            let generic_params = self.collect_generic_type_params(node);
            if let Some(body) = node.child_by_field_name("body") {
                let mut cursor = body.walk();
                for variant in body.named_children(&mut cursor) {
                    if variant.kind() != "enum_variant" {
                        continue;
                    }
                    let (Some(vname), Some(vbody)) = (
                        variant.child_by_field_name("name"),
                        variant.child_by_field_name("body"),
                    ) else {
                        continue;
                    };
                    let owner = format!("{name}::{}", node_text(vname, self.bytes));
                    self.collect_struct_fields(vbody, &owner, &generic_params);
                }
            }
        }
        if matches!(kind, UnitKind::Struct | UnitKind::Enum) {
            self.register_type(name, unit_id);
        }
        Ok(())
    }

    fn emit_trait(
        &mut self,
        node: Node<'_>,
        parent_id: &UnitId,
        mod_path: &[String],
    ) -> Result<(), ParserError> {
        let Some(name) = item_name(node, self.bytes) else {
            return Ok(());
        };
        let scope = opt_mod_scope(mod_path);
        let mut unit = SemanticUnit::new_scoped(
            UnitKind::Trait,
            self.file_path,
            name.clone(),
            node_text(node, self.bytes),
            scope.as_deref(),
        )?;
        unit.set_language(Language::Rust);
        if let Some(doc) = leading_doc(node, self.bytes) {
            attach_doc(&mut unit, &doc);
        }
        let trait_id = self.push_unit(unit, scope.as_deref());
        let trait_generics = self.collect_generic_type_params(node);
        self.note_unit(&trait_id, mod_path, node, trait_generics.clone(), None);
        self.links
            .push((parent_id.clone(), trait_id.clone(), EdgeKind::Contains));
        self.register_type(name.clone(), trait_id.clone());

        // Trait signatures become Methods scoped to the trait name.
        if let Some(body) = find_body(node) {
            let enc = Enclosing::TraitDef { name: name.clone() };
            let outer = std::mem::replace(&mut self.enclosing_generics, trait_generics);
            let outer_bounds = std::mem::replace(
                &mut self.enclosing_bounds,
                generic_bounds_of(node, self.bytes),
            );
            let walked = self.walk_item_list(body, &trait_id, mod_path, Some(&enc));
            self.enclosing_generics = outer;
            self.enclosing_bounds = outer_bounds;
            walked?;
        }
        Ok(())
    }

    fn emit_impl(
        &mut self,
        node: Node<'_>,
        parent_id: &UnitId,
        mod_path: &[String],
    ) -> Result<(), ParserError> {
        let Some((ty, tr, saw_type_params, has_for)) = parse_impl_header(node, self.bytes) else {
            return Ok(());
        };

        let (ty, tr) = if saw_type_params && has_for {
            // D6/G3: only a narrow, syntax-proven generic trait impl is emitted.
            // `impl<T> Trait for Wrap<T>` (no bounds, no where clause, simple
            // written args) is proof that a concrete `Wrap<A>` has that method.
            // Bounded/where/blanket/nested forms stay conservative.
            if !is_narrow_generic_trait_impl(node, self.bytes) {
                return Ok(());
            }
            (ty, tr)
        } else {
            (ty, tr)
        };

        // Count unsafe: if the impl node has a direct `unsafe` child,
        // count it once (do not also count the body).
        if has_unsafe_direct_child(node) {
            self.unsafe_count += 1;
        }

        let mod_prefix = mod_path.join("::");
        let base_scope = match &tr {
            Some(tr) => {
                if mod_prefix.is_empty() {
                    tr.clone()
                } else {
                    format!("{mod_prefix}::{tr}")
                }
            }
            None => mod_prefix.clone(),
        };
        let counter_key = impl_counter_key(&ty, tr.as_deref(), mod_path);
        let suffix = self.impl_suffix(&counter_key, node_text(node, self.bytes));
        let scope = match &suffix {
            Some(suffix) => with_scope_suffix(base_scope, suffix),
            None => base_scope,
        };
        let scope_opt = if scope.is_empty() {
            None
        } else {
            Some(scope.as_str())
        };

        let mut unit = SemanticUnit::new_scoped(
            UnitKind::Impl,
            self.file_path,
            ty.clone(),
            node_text(node, self.bytes),
            scope_opt,
        )?;
        unit.set_language(Language::Rust);
        if let Some(doc) = leading_doc(node, self.bytes) {
            attach_doc(&mut unit, &doc);
        }
        let impl_id = self.push_unit(unit, scope_opt);
        let impl_generics = self.collect_generic_type_params(node);
        self.note_unit(&impl_id, mod_path, node, impl_generics.clone(), None);
        let raw_type = node
            .child_by_field_name("type")
            .map(|n| node_text(n, self.bytes))
            .unwrap_or("");
        let raw_trait_text = node
            .child_by_field_name("trait")
            .map(|n| node_text(n, self.bytes))
            .unwrap_or("");
        self.name_facts.impls.push(ImplFact {
            impl_unit_id: impl_id.clone(),
            module_path: mod_path.to_vec(),
            type_name: normalize_type_text(&ty).unwrap_or_else(|| ty.clone()),
            type_path: head_path(raw_type),
            trait_name: tr.clone(),
            trait_path: head_path(raw_trait_text),
            type_params: impl_generics.clone(),
        });
        self.links
            .push((parent_id.clone(), impl_id.clone(), EdgeKind::Contains));

        if let Some(tr) = &tr {
            let raw_trait = node
                .child_by_field_name("trait")
                .map(|n| node_text(n, self.bytes).trim())
                .unwrap_or("");
            let is_external_qualified_trait = raw_trait.contains("::")
                && !raw_trait.starts_with("crate::")
                && !raw_trait.starts_with("self::")
                && !raw_trait.starts_with("super::");
            if !is_external_qualified_trait {
                self.pending_impls
                    .push((ty.clone(), tr.clone(), impl_id.clone()));
            }
        }

        if let Some(body) = find_body(node) {
            let enc = match tr {
                Some(tr) => Enclosing::TraitImpl { ty, tr, suffix },
                None => Enclosing::Inherent { ty, suffix },
            };
            let outer = std::mem::replace(&mut self.enclosing_generics, impl_generics);
            let outer_bounds = std::mem::replace(
                &mut self.enclosing_bounds,
                generic_bounds_of(node, self.bytes),
            );
            let walked = self.walk_item_list(body, &impl_id, mod_path, Some(&enc));
            self.enclosing_generics = outer;
            self.enclosing_bounds = outer_bounds;
            walked?;
        }
        Ok(())
    }

    fn emit_module(
        &mut self,
        node: Node<'_>,
        parent_id: &UnitId,
        mod_path: &[String],
    ) -> Result<(), ParserError> {
        let Some(name) = item_name(node, self.bytes) else {
            return Ok(());
        };
        let scope = opt_mod_scope(mod_path);
        let mut unit = SemanticUnit::new_scoped(
            UnitKind::Module,
            self.file_path,
            name.clone(),
            node_text(node, self.bytes),
            scope.as_deref(),
        )?;
        unit.set_language(Language::Rust);
        if let Some(doc) = leading_doc(node, self.bytes) {
            attach_doc(&mut unit, &doc);
        }
        let mod_id = self.push_unit(unit, scope.as_deref());
        self.note_unit(&mod_id, mod_path, node, Vec::new(), None);
        self.links
            .push((parent_id.clone(), mod_id.clone(), EdgeKind::Contains));

        if find_body(node).is_none() {
            if let Some(path) = path_attribute(node, self.bytes) {
                self.name_facts.path_mods.push(PathMod {
                    module_path: mod_path.to_vec(),
                    name: name.clone(),
                    path,
                });
            }
        }

        // Recurse into an inline `mod name { .. }` with an extended module path.
        // `mod name;` (no body) simply has no children to walk.
        if let Some(body) = find_body(node) {
            let mut child_path = mod_path.to_vec();
            child_path.push(name);
            self.walk_item_list(body, &mod_id, &child_path, None)?;
        }
        Ok(())
    }

    /// Suffix used only for repeated impl headers. It is derived from the
    /// impl block's content, not its source position, so inserting an impl
    /// above another does not change existing UnitIds. Byte-identical
    /// blocks are indistinguishable and get a counted `.n` tie-breaker.
    fn impl_suffix(&mut self, key: &str, text: &str) -> Option<String> {
        if self.impl_counts.get(key).copied().unwrap_or(1) <= 1 {
            return None;
        }
        let hash = ContentHash::from_content(text);
        let hash_str = hash.as_str();
        let disambig_key = format!("{key}::{hash_str}");
        let n = self.impl_occurrences.entry(disambig_key).or_insert(0);
        *n += 1;
        let short: String = hash_str.chars().take(12).collect();
        let mut suffix = format!("#{short}");
        if *n > 1 {
            suffix.push_str(&format!(".{}", *n));
        }
        Some(suffix)
    }
}
