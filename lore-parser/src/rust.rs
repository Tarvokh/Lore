//! Rust backend for [`crate::Parser`], built on tree-sitter.
//!
//! Scope (deliberate):
//! - unit kinds: File, Module, Function, Method, Struct, Enum, Trait, Impl.
//! - edges: `Contains` + `Implements` (same-file), with `Implements` and
//!   `Calls` references exported for project-wide resolution in `lore scan`.
//! - doc comments (`///`, `/** */`, file-level `//!`) become
//!   [`lore_ir::Reason::from_comment`] on the matching unit.
//! - `use` declarations are exported as syntactic [`UseDecl`] records;
//!   everything else (macros, consts, externs, type aliases, module/type
//!   resolution) is skipped, not approximated.
//!
//! Partial trees (`root.has_error()`) are still walked: whatever valid
//! item nodes exist are extracted, the rest is ignored, and this module
//! never panics on parser output.

use std::cell::RefCell;
use std::collections::HashMap;

use lore_ir::{ContentHash, Edge, EdgeKind, Language, Reason, SemanticUnit, UnitId, UnitKind};
use tree_sitter::{Node, Parser as TsParser};

use crate::error::ParserError;
use crate::parser::{
    FieldType, FunctionReturn, LocalBinding, OptionType, ParseResult, Parser, PatternBinding,
    ReturnBinding, ReturnWrapper, SourceScope, TypeSource, UnitScope, UnresolvedCall,
    UnresolvedImpl, UseDecl,
};

/// Deterministic extractor for Rust source files.
pub struct RustParser {
    /// Reused tree-sitter parser. `RefCell` because `TsParser` is not
    /// `Sync` and `Parser::parse` takes `&self`. Single-threaded reuse.
    /// `None` means grammar setup failed; `parse()` returns a typed error
    /// instead of panicking.
    ts: RefCell<Option<TsParser>>,
}

impl RustParser {
    /// Build a parser. The tree-sitter parser is created once and reused
    /// across all `parse()` calls on this instance. Never panics.
    #[must_use]
    pub fn new() -> Self {
        let mut ts = TsParser::new();
        let loaded = ts.set_language(&tree_sitter_rust::LANGUAGE.into()).is_ok();
        Self {
            ts: RefCell::new(loaded.then_some(ts)),
        }
    }
}

impl Default for RustParser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser for RustParser {
    fn language_name(&self) -> &'static str {
        "rust"
    }

    fn parse(&self, file_path: &str, source: &str) -> Result<ParseResult, ParserError> {
        if file_path.trim().is_empty() || source.trim().is_empty() {
            return Err(ParserError::EmptyInput);
        }
        let mut ts = self.ts.borrow_mut();
        let ts = ts
            .as_mut()
            .ok_or_else(|| ParserError::LanguageInit("Rust grammar is unavailable".to_string()))?;
        let tree = ts.parse(source, None).ok_or_else(|| {
            ParserError::ParseFailed(format!("tree-sitter returned no tree for {file_path}"))
        })?;

        let partial = tree.root_node().has_error();
        let mut cx = Collector::new(file_path, source);
        cx.collect(tree.root_node())?;
        let (
            units,
            edges,
            unsafe_count,
            unresolved_impls,
            unresolved_calls,
            unit_scopes,
            use_decls,
            local_use_decls,
            local_bindings,
            field_types,
            function_returns,
            return_bindings,
            option_types,
            pattern_bindings,
        ) = cx.finish();
        let mut result = ParseResult::new(units, edges);
        result.partial = partial;
        result.unsafe_count = unsafe_count;
        result.unresolved_impls = unresolved_impls;
        result.unresolved_calls = unresolved_calls;
        result.unit_scopes = unit_scopes;
        result.use_decls = use_decls;
        result.local_use_decls = local_use_decls;
        result.local_bindings = local_bindings;
        result.field_types = field_types;
        result.function_returns = function_returns;
        result.return_bindings = return_bindings;
        result.option_types = option_types;
        result.pattern_bindings = pattern_bindings;
        Ok(result)
    }
}

/// Returns `true` if the node has a direct `unsafe` child
/// or a direct `function_modifiers` child containing `unsafe`
/// (i.e. `unsafe fn`, `unsafe impl`, `unsafe {}` block).
fn has_unsafe_direct_child(node: Node<'_>) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "unsafe" {
            return true;
        }
        if child.kind() == "function_modifiers" {
            let mut fm_cursor = child.walk();
            return child.children(&mut fm_cursor).any(|c| c.kind() == "unsafe");
        }
    }
    false
}

fn is_ident(seg: &str) -> bool {
    let seg = seg.strip_prefix("r#").unwrap_or(seg);
    !seg.is_empty() && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Parse the callee of a `call_expression` into
/// `(name, qualifiers, is_field, receiver)`.
///
/// Text-based for the name so it survives grammar-version changes; the
/// receiver is taken structurally from `field_expression.value` when present.
/// - `foo()` â†’ `("foo", [], false, None)`
/// - `crate::foo::bar()` â†’ `("bar", ["crate", "foo"], false, None)`
/// - `Type::method()` â†’ `("method", ["Type"], false, None)`
/// - `obj.method()` â†’ `("method", [], true, Some("obj"))`
/// - `self.a.run()` â†’ `("run", [], true, Some("self.a"))`
/// - `foo::<T>()` â†’ `("foo", [], false, None)`
/// - `println!()` â†’ `None` (macros are never call_expression callees here)
fn parse_callee(
    node: Node<'_>,
    bytes: &[u8],
) -> Option<(String, Vec<String>, bool, Option<String>)> {
    let mut func = node.child_by_field_name("function")?;
    if func.kind() == "generic_function" {
        func = func.named_child(0)?;
    }
    // A call returning a callable (`factory()(arg)`) is not a named callee.
    // The inner `factory()` call is recorded by the recursive body walk; using
    // its text here would invent a bogus qualifier/name pair.
    if func.kind() == "call_expression" {
        return None;
    }
    // Fully qualified syntax `<Type as Trait>::method()` keeps both written
    // components. Dropping the bracketed path would turn it into a bare
    // `method()` and let a same-named free function steal the edge.
    if func.kind() == "scoped_identifier" {
        if let Some(path) = func.child_by_field_name("path") {
            if path.kind() == "bracketed_type" {
                let mut cursor = path.walk();
                for child in path.named_children(&mut cursor) {
                    if child.kind() != "qualified_type" {
                        continue;
                    }
                    let mut qualifiers = Vec::new();
                    if let Some(ty) = child
                        .child_by_field_name("type")
                        .and_then(|node| normalize_type_text(&node_text(node, bytes)))
                    {
                        qualifiers.push(ty);
                    }
                    if let Some(tr) = child
                        .child_by_field_name("alias")
                        .and_then(|node| ident_text(node, bytes))
                    {
                        qualifiers.push(tr);
                    }
                    let name = func
                        .child_by_field_name("name")
                        .and_then(|node| ident_text(node, bytes))?;
                    return Some((name, qualifiers, false, None));
                }
            }
        }
    }
    let text = node_text(func, bytes);
    if text.contains('!') {
        return None; // macro
    }
    let is_field = text.contains('.');
    // Split on both `::` and `.`; the last identifier is the callee name.
    let segments: Vec<String> = text
        .split(|c: char| c == ':' || c == '.')
        .filter(|s| is_ident(s))
        .map(|s| s.strip_prefix("r#").unwrap_or(s).to_string())
        .collect();
    let name = segments.last()?.clone();
    let (qualifiers, receiver) = if is_field {
        // A field expression's leading text is the receiver, not a path.
        // Preserve it verbatim so `lore scan` can recover a shallow type;
        // never treat it as a module/type scope here.
        let receiver = func
            .child_by_field_name("value")
            .map(|value| node_text(value, bytes).trim().to_string())
            .filter(|value| !value.is_empty());
        (Vec::new(), receiver)
    } else {
        (segments[..segments.len() - 1].to_vec(), None)
    };
    Some((name, qualifiers, is_field, receiver))
}

/// Reduce a type expression to its head name, preserving concrete generic args.
/// Used only for local bindings where concrete type params are proof-relevant (D5).
fn normalize_type_text_preserve_generics(text: &str) -> Option<String> {
    let mut rest = text.trim();
    loop {
        let trimmed = rest.trim_start();
        let next = if let Some(after) = trimmed.strip_prefix('&') {
            after
        } else if trimmed.starts_with('\'') {
            trimmed
                .find(char::is_whitespace)
                .map(|i| &trimmed[i..])
                .unwrap_or("")
        } else {
            let token = trimmed
                .split(|c: char| c.is_whitespace() || c == '<')
                .next()
                .unwrap_or("");
            if ["dyn", "impl"].contains(&token) {
                return None;
            }
            if ["mut", "const", "unsafe"].contains(&token) {
                &trimmed[token.len()..]
            } else {
                trimmed
            }
        };
        if next.trim().is_empty() || next == rest {
            if !next.trim().is_empty() {
                rest = next;
            }
            break;
        }
        rest = next;
    }
    let rest = rest.trim();
    let mut depth = 0i32;
    let mut end = rest.len();
    for (i, ch) in rest.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => {
                depth -= 1;
                if depth == 0 && ch == '>' {
                    end = i + 1;
                    break;
                }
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
    let head_full = rest[..end].trim();
    let (base_part, args_part) = if let Some(lt) = head_full.find('<') {
        (&head_full[..lt], Some(&head_full[lt..]))
    } else {
        (head_full, None)
    };
    let base_part = base_part
        .split(|c: char| matches!(c, '[' | '('))
        .next()
        .unwrap_or(base_part)
        .trim();
    let last = base_part
        .rsplit("::")
        .next()?
        .trim()
        .strip_prefix("r#")
        .unwrap_or(base_part.rsplit("::").next()?.trim());
    if last.is_empty() || !last.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    if let Some(args) = args_part {
        if args.contains("dyn ") || args.contains("impl ") {
            return Some(last.to_string());
        }
        let inner = args.strip_prefix('<')?.strip_suffix('>')?;
        let parts: Vec<String> = split_top_level_commas(inner)
            .into_iter()
            .filter_map(|p| {
                let p = p.trim();
                normalize_type_text_preserve_generics(p)
                    .or_else(|| normalize_type_text(p))
                    .or_else(|| {
                        (!p.is_empty() && !p.contains("dyn ") && !p.contains("impl "))
                            .then(|| p.to_string())
                    })
            })
            .collect();
        if parts.is_empty() {
            return Some(last.to_string());
        }
        return Some(format!("{}<{}>", last, parts.join(", ")));
    }
    Some(last.to_string())
}

/// Reduce a type expression to its head name. Deliberately shallow and
/// syntax-only: `&mut crate::a::Foo<Bar>` â†’ `Foo`, `Vec<u8>` â†’ `Vec`.
/// Returns `None` for shapes with no usable head (tuples, arrays, â€¦).
fn normalize_type_text(text: &str) -> Option<String> {
    let mut rest = text.trim();
    loop {
        let trimmed = rest.trim_start();
        let next = if let Some(after) = trimmed.strip_prefix('&') {
            after
        } else if trimmed.starts_with('\'') {
            let after = trimmed
                .find(char::is_whitespace)
                .map(|index| &trimmed[index..])
                .unwrap_or("");
            after
        } else {
            let token = trimmed
                .split(|c: char| c.is_whitespace() || c == '<')
                .next()
                .unwrap_or("");
            if ["dyn", "impl"].contains(&token) {
                return None; // opaque/dynamic dispatch - no proof
            }
            if ["mut", "const", "unsafe"].contains(&token) {
                &trimmed[token.len()..]
            } else {
                trimmed
            }
        };
        if next.trim().is_empty() || next == rest {
            if !next.trim().is_empty() {
                rest = next;
            }
            break;
        }
        rest = next;
    }
    let head = rest
        .split(|c: char| matches!(c, '<' | '[' | '(' | ',' | ')' | '>' | ';'))
        .next()?
        .trim();
    let last = head.rsplit("::").next()?.trim();
    let last = last.strip_prefix("r#").unwrap_or(last);
    (!last.is_empty() && last.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then(|| last.to_string())
}

/// Written annotation type name. Explicit `dyn Trait` / `impl Trait` is not a
/// proof of any concrete receiver, but it MUST be recorded as an opaque fact:
/// otherwise the initializer alias (`let s: &dyn T = a;`) wins and fabricates
/// an edge to `a`'s concrete impl. The sentinel is parser-side only.
fn annotation_type_name(text: &str) -> Option<String> {
    let mut t = text.trim_start();
    while let Some(rest) = t.strip_prefix('&') {
        t = rest.trim_start();
    }
    t = t.strip_prefix("mut ").unwrap_or(t).trim_start();
    if t.starts_with("dyn ") || t.starts_with("impl ") {
        return Some("__OPAQUE__".to_string());
    }
    normalize_type_text_preserve_generics(text).or_else(|| normalize_type_text(text))
}

/// Build a `LocalBinding` from a node exposing `pattern` and `type` fields.
fn binding_from_node(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    source: TypeSource,
    scope: Option<SourceScope>,
) -> Option<LocalBinding> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let raw_ty = node_text(node.child_by_field_name("type")?, bytes);
    let type_name = annotation_type_name(&raw_ty)?;
    Some(LocalBinding {
        caller_id: caller.clone(),
        name,
        type_name,
        source,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

/// Extract explicit, syntax-proven bindings from typed destructuring patterns.
/// Only active when the node exposes both `pattern` and `type` fields.
/// Supported proof shapes: tuple pattern + tuple type, array/slice pattern +
/// array type `[T; N]`/`[T]` (same written element type for each slot), and
/// single-identifier pattern (delegated to `binding_from_node` by caller).
/// Unsupported/unclear shapes produce no bindings; callers should add
/// conservative shadows separately.
fn push_typed_pattern_bindings(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    source: TypeSource,
    scope: Option<SourceScope>,
    bindings: &mut Vec<LocalBinding>,
    field_types: &[FieldType],
) -> bool {
    let Some(pattern) = node.child_by_field_name("pattern") else {
        return false;
    };
    let Some(ty) = node.child_by_field_name("type") else {
        return false;
    };
    if pattern.kind() == "identifier" {
        return false; // handled by binding_from_node
    }
    match (pattern.kind(), ty.kind()) {
        ("tuple_pattern", "tuple_type") => push_typed_tuple_pattern_bindings(
            pattern,
            ty,
            bytes,
            caller,
            source,
            scope,
            Some(node.start_byte()),
            bindings,
        ),
        ("slice_pattern" | "array_pattern", "array_type") => push_typed_array_pattern_bindings(
            pattern,
            ty,
            bytes,
            caller,
            source,
            scope,
            Some(node.start_byte()),
            bindings,
        ),
        ("struct_pattern", _) => push_typed_struct_pattern_bindings(
            pattern,
            ty,
            bytes,
            caller,
            source,
            scope,
            Some(node.start_byte()),
            bindings,
            field_types,
        ),
        ("tuple_struct_pattern", _) => push_typed_tuple_struct_pattern_bindings(
            pattern,
            ty,
            bytes,
            caller,
            source,
            scope,
            Some(node.start_byte()),
            bindings,
            field_types,
        ),
        _ => false,
    }
}

fn push_typed_tuple_pattern_bindings(
    pattern: Node<'_>,
    ty: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    source: TypeSource,
    scope: Option<SourceScope>,
    decl_start: Option<usize>,
    bindings: &mut Vec<LocalBinding>,
) -> bool {
    let pat_elems = tuple_pattern_elements_nodes(pattern);
    let ty_elems = tuple_type_elements_nodes(ty);
    if pat_elems.is_empty() || pat_elems.len() != ty_elems.len() {
        return false;
    }
    let mut emitted = false;
    for (p, t) in pat_elems.into_iter().zip(ty_elems.into_iter()) {
        let pk = p.kind();
        if pk == "_" {
            continue;
        }
        if pk == "identifier" {
            let name = ident_text(p, bytes).unwrap_or_default();
            if is_ident(&name) && name != "_" {
                if let Some(type_name) = normalize_type_text(&node_text(t, bytes)) {
                    bindings.push(LocalBinding {
                        caller_id: caller.clone(),
                        name,
                        type_name,
                        source,
                        scope,
                        decl_start,
                    });
                    emitted = true;
                }
            }
            continue;
        }
        if matches!(pk, "mut_pattern" | "reference_pattern" | "ref_pattern") {
            let mut names = Vec::new();
            collect_pattern_idents(p, bytes, &mut names);
            if names.len() == 1 {
                if let Some(type_name) = normalize_type_text(&node_text(t, bytes)) {
                    bindings.push(LocalBinding {
                        caller_id: caller.clone(),
                        name: names.remove(0),
                        type_name,
                        source,
                        scope,
                        decl_start,
                    });
                    emitted = true;
                }
            }
            continue;
        }
        if pk == "tuple_pattern" && t.kind() == "tuple_type" {
            if push_typed_tuple_pattern_bindings(
                p, t, bytes, caller, source, scope, decl_start, bindings,
            ) {
                emitted = true;
            }
            continue;
        }
        // Unknown/nested non-tuple shapes in typed tuple: conservative, no binding.
    }
    emitted
}

fn tuple_pattern_elements_nodes(pattern: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    let mut cursor = pattern.walk();
    for child in pattern.children(&mut cursor) {
        let kind = child.kind();
        if !child.is_named() {
            if kind == "_" {
                out.push(child);
            }
            continue;
        }
        out.push(child);
    }
    out
}

fn tuple_type_elements_nodes(ty: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    let mut cursor = ty.walk();
    for child in ty.named_children(&mut cursor) {
        out.push(child);
    }
    out
}

fn array_element_type(type_text: &str) -> Option<String> {
    let t = type_text.trim();
    if !t.starts_with('[') || !t.ends_with(']') {
        return None;
    }
    let inner = &t[1..t.len() - 1];
    let mut depth = 0usize;
    let mut end = inner.len();
    for (i, ch) in inner.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth = depth.saturating_sub(1),
            ';' if depth == 0 => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    normalize_type_text(inner[..end].trim())
}

fn pattern_has_rest(node: Node<'_>) -> bool {
    if node.kind() == "remaining_field_pattern"
        || node.kind() == "rest_pattern"
        || node.kind() == ".."
    {
        return true;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == ".." {
            return true;
        }
        if child.is_named() && pattern_has_rest(child) {
            return true;
        }
    }
    false
}

fn push_typed_pattern_bindings_for_param(
    pattern: Node<'_>,
    ty: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    source: TypeSource,
    scope: Option<SourceScope>,
    decl_start: Option<usize>,
    bindings: &mut Vec<LocalBinding>,
    field_types: &[FieldType],
) -> bool {
    match (pattern.kind(), ty.kind()) {
        ("tuple_pattern", "tuple_type") => push_typed_tuple_pattern_bindings(
            pattern, ty, bytes, caller, source, scope, decl_start, bindings,
        ),
        ("slice_pattern" | "array_pattern", "array_type") => push_typed_array_pattern_bindings(
            pattern, ty, bytes, caller, source, scope, decl_start, bindings,
        ),
        ("struct_pattern", _) => push_typed_struct_pattern_bindings(
            pattern,
            ty,
            bytes,
            caller,
            source,
            scope,
            decl_start,
            bindings,
            field_types,
        ),
        ("tuple_struct_pattern", _) => push_typed_tuple_struct_pattern_bindings(
            pattern,
            ty,
            bytes,
            caller,
            source,
            scope,
            decl_start,
            bindings,
            field_types,
        ),
        _ => false,
    }
}

fn push_typed_array_pattern_bindings(
    pattern: Node<'_>,
    ty: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    source: TypeSource,
    scope: Option<SourceScope>,
    decl_start: Option<usize>,
    bindings: &mut Vec<LocalBinding>,
) -> bool {
    let type_text = node_text(ty, bytes);
    let Some(elem_type) = array_element_type(&type_text) else {
        return false;
    };
    if pattern_has_rest(pattern) {
        return false;
    }
    let mut names = Vec::new();
    collect_pattern_idents(pattern, bytes, &mut names);
    if names.is_empty() {
        return false;
    }
    for name in names {
        bindings.push(LocalBinding {
            caller_id: caller.clone(),
            name,
            type_name: elem_type.clone(),
            source,
            scope,
            decl_start,
        });
    }
    true
}

fn push_typed_pattern_bindings_probe(
    node: Node<'_>,
    bytes: &[u8],
    field_types: &[FieldType],
) -> bool {
    let Some(pattern) = node.child_by_field_name("pattern") else {
        return false;
    };
    let Some(ty) = node.child_by_field_name("type") else {
        return false;
    };
    if pattern.kind() == "identifier" {
        return false;
    }
    match (pattern.kind(), ty.kind()) {
        ("tuple_pattern", "tuple_type") => typed_tuple_has_provable_binding(pattern, ty, bytes),
        ("slice_pattern" | "array_pattern", "array_type") => {
            !pattern_has_rest(pattern) && array_element_type(&node_text(ty, bytes)).is_some()
        }
        ("struct_pattern", _) => typed_struct_has_provable_binding(pattern, ty, bytes, field_types),
        ("tuple_struct_pattern", _) => {
            typed_tuple_struct_has_provable_binding(pattern, ty, bytes, field_types)
        }
        _ => false,
    }
}

fn struct_field_type(field_types: &[FieldType], owner: &str, field: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for ft in field_types {
        if ft.owner_type == owner && ft.field == field {
            if found.as_ref().is_some_and(|t| t != &ft.type_name) {
                return None;
            }
            found = Some(ft.type_name.clone());
        }
    }
    found
}

fn push_typed_struct_pattern_bindings(
    pattern: Node<'_>,
    ty: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    source: TypeSource,
    scope: Option<SourceScope>,
    decl_start: Option<usize>,
    bindings: &mut Vec<LocalBinding>,
    field_types: &[FieldType],
) -> bool {
    let Some(owner) = normalize_type_text(&node_text(ty, bytes)) else {
        return false;
    };
    let mut emitted_any = false;
    let mut cursor = pattern.walk();
    for child in pattern.named_children(&mut cursor) {
        match child.kind() {
            "field_pattern" => {
                let Some(name_node) = child.child_by_field_name("name") else {
                    return false;
                };
                let Some(field) = ident_text(name_node, bytes) else {
                    return false;
                };
                if !is_ident(&field) {
                    return false;
                }
                let Some(field_ty) = struct_field_type(field_types, &owner, &field) else {
                    return false;
                };
                if let Some(inner_pat) = child.child_by_field_name("pattern") {
                    match inner_pat.kind() {
                        "identifier" | "mut_pattern" | "reference_pattern" | "ref_pattern" => {
                            let mut names = Vec::new();
                            collect_pattern_idents(inner_pat, bytes, &mut names);
                            if names.len() != 1 {
                                return false;
                            }
                            bindings.push(LocalBinding {
                                caller_id: caller.clone(),
                                name: names.remove(0),
                                type_name: field_ty,
                                source,
                                scope,
                                decl_start,
                            });
                            emitted_any = true;
                        }
                        _ => return false,
                    }
                } else {
                    bindings.push(LocalBinding {
                        caller_id: caller.clone(),
                        name: field,
                        type_name: field_ty,
                        source,
                        scope,
                        decl_start,
                    });
                    emitted_any = true;
                }
            }
            "shorthand_field_identifier" => {
                let Some(name) = ident_text(child, bytes) else {
                    return false;
                };
                if !is_ident(&name) {
                    return false;
                }
                let Some(field_ty) = struct_field_type(field_types, &owner, &name) else {
                    return false;
                };
                bindings.push(LocalBinding {
                    caller_id: caller.clone(),
                    name,
                    type_name: field_ty,
                    source,
                    scope,
                    decl_start,
                });
                emitted_any = true;
            }
            "remaining_field_pattern" | "rest_pattern" => {}
            "type_identifier"
            | "scoped_type_identifier"
            | "identifier"
            | "scoped_identifier"
            | "field_pattern_list" => {}
            _ => return false,
        }
    }
    emitted_any
}

fn push_typed_tuple_struct_pattern_bindings(
    pattern: Node<'_>,
    ty: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    source: TypeSource,
    scope: Option<SourceScope>,
    decl_start: Option<usize>,
    bindings: &mut Vec<LocalBinding>,
    field_types: &[FieldType],
) -> bool {
    let Some(owner) = normalize_type_text(&node_text(ty, bytes)) else {
        return false;
    };
    if pattern_has_rest(pattern) {
        return false;
    }
    let pat_type = pattern.child_by_field_name("type");
    let mut idx: usize = 0;
    let mut emitted_any = false;
    let mut cursor = pattern.walk();
    for child in pattern.named_children(&mut cursor) {
        let kind = child.kind();
        if Some(child.id()) == pat_type.map(|n| n.id())
            || matches!(
                kind,
                "type_identifier" | "scoped_type_identifier" | "scoped_identifier"
            )
        {
            continue;
        }
        if kind == "identifier" {
            let t = node_text(child, bytes);
            if t == owner {
                continue;
            }
        }
        let field = idx.to_string();
        idx += 1;
        if kind == "_" {
            continue;
        }
        let Some(field_ty) = struct_field_type(field_types, &owner, &field) else {
            return false;
        };
        match kind {
            "identifier" => {
                let name = ident_text(child, bytes).unwrap_or_default();
                if !is_ident(&name) || name == "_" {
                    continue;
                }
                bindings.push(LocalBinding {
                    caller_id: caller.clone(),
                    name,
                    type_name: field_ty,
                    source,
                    scope,
                    decl_start,
                });
                emitted_any = true;
            }
            "mut_pattern" | "reference_pattern" | "ref_pattern" => {
                let mut names = Vec::new();
                collect_pattern_idents(child, bytes, &mut names);
                if names.len() != 1 {
                    return false;
                }
                bindings.push(LocalBinding {
                    caller_id: caller.clone(),
                    name: names.remove(0),
                    type_name: field_ty,
                    source,
                    scope,
                    decl_start,
                });
                emitted_any = true;
            }
            _ => return false,
        }
    }
    emitted_any
}

fn typed_struct_has_provable_binding(
    pattern: Node<'_>,
    ty: Node<'_>,
    bytes: &[u8],
    field_types: &[FieldType],
) -> bool {
    let Some(owner) = normalize_type_text(&node_text(ty, bytes)) else {
        return false;
    };
    let mut cursor = pattern.walk();
    for child in pattern.named_children(&mut cursor) {
        match child.kind() {
            "field_pattern" => {
                let Some(name_node) = child.child_by_field_name("name") else {
                    continue;
                };
                let Some(field) = ident_text(name_node, bytes) else {
                    continue;
                };
                if struct_field_type(field_types, &owner, &field).is_some() {
                    return true;
                }
            }
            "shorthand_field_identifier" => {
                let Some(name) = ident_text(child, bytes) else {
                    continue;
                };
                if struct_field_type(field_types, &owner, &name).is_some() {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn typed_tuple_struct_has_provable_binding(
    pattern: Node<'_>,
    ty: Node<'_>,
    bytes: &[u8],
    field_types: &[FieldType],
) -> bool {
    let Some(owner) = normalize_type_text(&node_text(ty, bytes)) else {
        return false;
    };
    let pat_type = pattern.child_by_field_name("type");
    let mut idx = 0usize;
    let mut cursor = pattern.walk();
    for child in pattern.named_children(&mut cursor) {
        let kind = child.kind();
        if Some(child.id()) == pat_type.map(|n| n.id())
            || matches!(
                kind,
                "type_identifier" | "scoped_type_identifier" | "scoped_identifier"
            )
        {
            continue;
        }
        if kind == "identifier" {
            let t = node_text(child, bytes);
            if t == owner {
                continue;
            }
        }
        let field = idx.to_string();
        idx += 1;
        if kind == "_" {
            continue;
        }
        if struct_field_type(field_types, &owner, &field).is_some() {
            return true;
        }
    }
    false
}
fn typed_tuple_has_provable_binding(pattern: Node<'_>, ty: Node<'_>, bytes: &[u8]) -> bool {
    let pat_elems = tuple_pattern_elements_nodes(pattern);
    let ty_elems = tuple_type_elements_nodes(ty);
    if pat_elems.is_empty() || pat_elems.len() != ty_elems.len() {
        return false;
    }
    pat_elems
        .into_iter()
        .zip(ty_elems.into_iter())
        .any(|(p, t)| {
            let pk = p.kind();
            if pk == "_" {
                return false;
            }
            if pk == "identifier" {
                let name = ident_text(p, bytes).unwrap_or_default();
                return is_ident(&name)
                    && name != "_"
                    && normalize_type_text(&node_text(t, bytes)).is_some();
            }
            if matches!(pk, "mut_pattern" | "reference_pattern" | "ref_pattern") {
                let mut names = Vec::new();
                collect_pattern_idents(p, bytes, &mut names);
                return names.len() == 1 && normalize_type_text(&node_text(t, bytes)).is_some();
            }
            if pk == "tuple_pattern" && t.kind() == "tuple_type" {
                return typed_tuple_has_provable_binding(p, t, bytes);
            }
            false
        })
}

/// Reduce a *written* return type to a head type plus wrapper. `Result<T, E>`
/// and `Option<T>` keep their inner `T` because it is literally written, but
/// the wrapper is preserved: callers must not treat `T` as the binding type
/// unless unwrapping is proven by syntax (`?`, `Some(x)`, `Ok(x)`).
fn written_return_type(text: &str) -> Option<(String, Option<ReturnWrapper>)> {
    let head = normalize_type_text(text)?;
    if head != "Result" && head != "Option" {
        return Some((head, None));
    }
    let inner = &text[text.find('<')? + 1..];
    let mut depth = 0usize;
    let mut end = inner.len();
    for (index, ch) in inner.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => {
                if depth == 0 {
                    end = index;
                    break;
                }
                depth -= 1;
            }
            ',' if depth == 0 => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    let inner_ty = normalize_type_text(&inner[..end])?;
    let wrapper = if head == "Result" {
        ReturnWrapper::Result
    } else {
        ReturnWrapper::Option
    };
    Some((inner_ty, Some(wrapper)))
}

/// Extract `T` from a *written* `Option<T>` annotation. No value inspection.
fn option_inner_type(text: &str) -> Option<String> {
    if normalize_type_text(text)? != "Option" {
        return None;
    }
    let inner = &text[text.find('<')? + 1..];
    let mut depth = 0usize;
    let mut end = inner.len();
    for (index, ch) in inner.char_indices() {
        match ch {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => {
                if depth == 0 {
                    end = index;
                    break;
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    normalize_type_text(&inner[..end])
}

fn vec_inner_type(text: &str) -> Option<String> {
    // &[T] / &mut [T] - check before normalize_type_text because slice heads normalize to None.
    let t = text.trim();
    let tref = t.strip_prefix('&').unwrap_or(t).trim_start();
    let tref = tref.strip_prefix("mut ").unwrap_or(tref).trim_start();
    if tref.starts_with('[') && tref.ends_with(']') {
        return normalize_type_text(&tref[1..tref.len() - 1]);
    }
    let head = normalize_type_text(text)?;
    if head == "Vec" || head == "VecDeque" || head == "LinkedList" {
        let inner = &text[text.find('<')? + 1..];
        let mut depth = 0usize;
        let mut end = inner.len();
        for (index, ch) in inner.char_indices() {
            match ch {
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => {
                    if depth == 0 {
                        end = index;
                        break;
                    }
                    depth -= 1;
                }
                ',' if depth == 0 => {
                    end = index;
                    break;
                }
                _ => {}
            }
        }
        return normalize_type_text(&inner[..end]);
    }
    None
}

/// Emit an `OptionType`/container fact from a node exposing `pattern` and `type` fields.
fn option_type_from_node(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<OptionType> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let type_text = node_text(node.child_by_field_name("type")?, bytes);
    let (inner, wrapper) = if let Some(inner) = option_inner_type(&type_text) {
        (inner, ReturnWrapper::Option)
    } else if let Some((inner, Some(wrapper))) =
        written_return_type(&type_text).map(|(i, w)| (i, w))
    {
        if matches!(wrapper, ReturnWrapper::Option | ReturnWrapper::Result) {
            (inner, wrapper)
        } else {
            return None;
        }
    } else if let Some(inner) = vec_inner_type(&type_text) {
        (inner, ReturnWrapper::Vec)
    } else {
        return None;
    };
    Some(OptionType {
        caller_id: caller.clone(),
        local_name: name,
        type_name: inner,
        wrapper,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

/// Build a `LocalBinding` from a homogeneous array literal: `let xs = [A::new(), A::new()]`.
/// Only when every element has a syntax-provable written type and all agree.
fn binding_from_array_literal(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<LocalBinding> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let value = node.child_by_field_name("value")?;
    if value.kind() != "array_expression" {
        return None;
    }
    let raw = value.utf8_text(bytes).ok().unwrap_or("");
    let is_repeat = raw.contains(';') && value.named_child_count() == 2;

    let mut elem_type: Option<String> = None;
    let mut saw = false;
    let mut cursor = value.walk();
    for child in value.named_children(&mut cursor) {
        let t = literal_element_type(child, bytes, caller, scope)?;
        saw = true;
        match &elem_type {
            None => elem_type = Some(t),
            Some(prev) if prev == &t => {}
            Some(_) => return None,
        }
        if is_repeat {
            // `[expr; n]`: only first element is type-proven; second is length.
            break;
        }
    }
    if !saw {
        return None;
    }
    Some(LocalBinding {
        caller_id: caller.clone(),
        name,
        type_name: elem_type?,
        source: TypeSource::Annotation,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

/// Build a `LocalBinding` from homogeneous `vec![A::new(), ...]` macro literal.
/// `vec![expr; n]` repeat form is accepted when expr type is provable.
/// Uses conservative text parsing of token_tree because tree-sitter-rust
/// tokenizes macro bodies as tokens, not full expressions.
fn binding_from_vec_macro_literal(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<LocalBinding> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let value = node.child_by_field_name("value")?;
    if value.kind() != "macro_invocation" {
        return None;
    }
    let macro_name = value
        .child_by_field_name("macro")
        .and_then(|n| ident_text(n, bytes))
        .or_else(|| {
            let mut c = value.walk();
            let mut found = None;
            for ch in value.named_children(&mut c) {
                if ch.kind() == "identifier" {
                    found = ident_text(ch, bytes);
                    break;
                }
            }
            found
        })?;
    if macro_name != "vec" {
        return None;
    }
    let mut token_tree = None;
    let mut c = value.walk();
    for ch in value.named_children(&mut c) {
        if ch.kind() == "token_tree" {
            token_tree = Some(ch);
            break;
        }
    }
    let tt = token_tree?;
    let raw = tt.utf8_text(bytes).ok()?.trim();
    let inner = raw
        .strip_prefix('[')
        .or_else(|| raw.strip_prefix('('))
        .unwrap_or(raw);
    let inner = inner
        .strip_suffix(']')
        .or_else(|| inner.strip_suffix(')'))
        .unwrap_or(inner)
        .trim();
    if inner.is_empty() {
        return None;
    }
    // Repeat form: expr ; len
    let elems: Vec<&str> = if let Some(semi) = top_level_semicolon(inner) {
        vec![inner[..semi].trim()]
    } else {
        split_top_level_commas(inner)
    };
    if elems.is_empty() {
        return None;
    }
    let mut elem_type: Option<String> = None;
    for elem in elems {
        let t = proven_type_from_literal_text(elem)?;
        match &elem_type {
            None => elem_type = Some(t),
            Some(prev) if prev == &t => {}
            Some(_) => return None,
        }
    }
    Some(LocalBinding {
        caller_id: caller.clone(),
        name,
        type_name: elem_type?,
        source: TypeSource::Annotation,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

fn top_level_semicolon(s: &str) -> Option<usize> {
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut in_str: Option<char> = None;
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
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
            ';' if paren == 0 && bracket == 0 && brace == 0 => return Some(i),
            _ => {}
        }
    }
    None
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    let mut brace = 0i32;
    let mut in_str: Option<char> = None;
    let mut escaped = false;
    for (i, ch) in s.char_indices() {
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
            ',' if paren == 0 && bracket == 0 && brace == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn proven_type_from_literal_text(expr: &str) -> Option<String> {
    let mut e = expr.trim();
    // unwrap simple wrappers: (e), &e, &mut e, e?
    loop {
        if let Some(inner) = e.strip_suffix('?') {
            e = inner.trim_end();
            continue;
        }
        if e.starts_with('(') && e.ends_with(')') {
            e = e[1..e.len() - 1].trim();
            continue;
        }
        if let Some(inner) = e.strip_prefix("&mut ") {
            e = inner.trim();
            continue;
        }
        if let Some(inner) = e.strip_prefix('&') {
            e = inner.trim();
            continue;
        }
        break;
    }
    // unwrap .unwrap() / .expect(...)
    loop {
        if let Some(prefix) = e.strip_suffix(".unwrap()") {
            e = prefix.trim_end();
            continue;
        }
        if let Some(idx) = e.rfind(".expect(") {
            if e.ends_with(')') {
                e = e[..idx].trim_end();
                continue;
            }
        }
        break;
    }
    // Struct literal: Type { ... } or path::Type { ... }
    if let Some(brace) = e.find('{') {
        let head = e[..brace].trim();
        let type_head = match head.find('<') {
            Some(open) if head[open..].contains('>') => head[..open].trim_end_matches(':').trim(),
            _ => head,
        };
        let ty = type_head.rsplit("::").next().unwrap_or("").trim();
        if ty.starts_with(char::is_uppercase) && is_ident(ty) {
            return Some(ty.to_string());
        }
        return None;
    }
    // Constructor call: Type::new() / path::Type::new_scoped()
    if e.ends_with(')') {
        let open = e.find('(')?;
        let callee = e[..open].trim();
        let mut segs: Vec<&str> = callee.split("::").collect();
        if segs.len() < 2 {
            return None;
        }
        let method = segs.pop()?.trim();
        if method != "new" && method != "new_scoped" {
            return None;
        }
        // last segment before method should be type
        let ty = segs
            .last()?
            .trim()
            .trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_');
        let ty = ty
            .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
            .next()
            .unwrap_or("");
        if ty.starts_with(char::is_uppercase) && is_ident(ty) {
            return Some(ty.to_string());
        }
    }
    None
}

/// Syntax-proven element type from a literal element expression.
/// Accepts: `Type::new()`, struct literal `Type {..}`, simple identifier whose
/// type is not known here (rejected), or unit struct path `Type` not accepted.
/// Conservative: only constructor forms with literal type name.
fn literal_element_type(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<String> {
    let mut value = node;
    while value.kind() == "try_expression" {
        value = value.named_child(0)?;
    }
    match value.kind() {
        "call_expression" => {
            let function = value.child_by_field_name("function")?;
            if function.kind() == "scoped_identifier" || function.kind() == "identifier" {
                let mut segments = Vec::new();
                path_segments(function, bytes, &mut segments);
                if segments.len() >= 2 && ["new", "new_scoped"].contains(&segments.last()?.as_str())
                {
                    segments.pop();
                    let type_name = segments.last()?.clone();
                    if type_name.starts_with(char::is_uppercase) && is_ident(&type_name) {
                        return Some(type_name);
                    }
                }
            }
            // method call like A::new().unwrap() handled by unwrapping above? no, unwrap is call_expression
            if function.kind() == "field_expression" {
                let field = function.child_by_field_name("field")?;
                let method = ident_text(field, bytes)?;
                if method == "unwrap" || method == "expect" {
                    let inner = function.child_by_field_name("value")?;
                    return literal_element_type(inner, bytes, caller, scope);
                }
            }
            None
        }
        "struct_expression" => {
            let text = node_text(value, bytes);
            let head = text.split('{').next().unwrap_or("").trim();
            let type_head = match head.find('<') {
                Some(open) if head[open..].contains('>') => {
                    head[..open].trim_end_matches(':').trim()
                }
                _ => head,
            };
            let ty = type_head.rsplit("::").next().unwrap_or("").trim();
            if ty.starts_with(char::is_uppercase) && is_ident(ty) {
                Some(ty.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Build a `LocalBinding` from a `let x = Type::new()` initializer.
///
/// Only conventionally Self-returning constructors are accepted, and the type
/// name must be literally present as the path segment before the method name.
/// No call graph, no trait solving, and no arbitrary associated function is
/// inspected: `Type::parse()` is deliberately not treated as a type fact.
fn binding_from_constructor(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<LocalBinding> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let mut value = node.child_by_field_name("value")?;
    while value.kind() == "try_expression" {
        value = value.named_child(0)?;
    }
    loop {
        if value.kind() != "call_expression" {
            break;
        }
        let Some(function) = value.child_by_field_name("function") else {
            break;
        };
        if function.kind() != "field_expression" {
            break;
        }
        let Some(field) = function.child_by_field_name("field") else {
            break;
        };
        let method = ident_text(field, bytes)?;
        if method != "unwrap" && method != "expect" {
            break;
        }
        value = function.child_by_field_name("value")?;
        while value.kind() == "try_expression" {
            value = value.named_child(0)?;
        }
    }
    let mut segments = Vec::new();
    let mut is_unit_path = false;
    if value.kind() == "call_expression" {
        let function = value.child_by_field_name("function")?;
        path_segments(function, bytes, &mut segments);
        if segments.len() < 2 || !["new", "new_scoped"].contains(&segments.last()?.as_str()) {
            return None;
        }
        segments.pop();
    } else if node_text(value, bytes).contains('{') {
        let text = node_text(value, bytes);
        let head = text.split('{').next().unwrap_or("").trim();
        let type_head = match head.find('<') {
            Some(open) if head[open..].contains('>') => head[..open].trim_end_matches(':').trim(),
            _ => head,
        };
        let ty = type_head.rsplit("::").next().unwrap_or("").trim();
        if ty == "Self" || !ty.starts_with(char::is_uppercase) || !is_ident(ty) {
            return None;
        }
        segments.push(ty.to_string());
    } else if matches!(value.kind(), "identifier" | "scoped_identifier") {
        let mut path = Vec::new();
        path_segments(value, bytes, &mut path);
        let Some(ty) = path.last() else {
            return None;
        };
        if ty == "Self"
            || !ty.starts_with(char::is_uppercase)
            || !is_ident(ty)
            || (ty.len() > 1
                && ty
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
        {
            return None;
        }
        segments = path;
        is_unit_path = true;
    } else {
        return None;
    }
    let type_name = segments.last()?.clone();
    if !type_name.starts_with(char::is_uppercase) || !is_ident(&type_name) {
        return None;
    }
    let source = if is_unit_path {
        TypeSource::UnitStructPath
    } else {
        TypeSource::Constructor
    };
    Some(LocalBinding {
        caller_id: caller.clone(),
        name,
        type_name,
        source,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

/// Proof-only typed container constructor: `let xs = Vec::<A>::new()`.
/// Emits a local binding whose type is the proven element type, so `xs[0]`
/// can resolve conservatively via element lookup.
/// `let w = W::<A>::new(...)` carries a *written* concrete generic owner type.
/// Unlike the Vec-family helper (which records the element type for indexed
/// access), this records the whole owner `W<A>` so field/method chains can
/// substitute concrete arguments. Only `new`/`default` and fully written
/// concrete arguments are accepted: no bounds, dyn, impl, or unbound params.
fn binding_from_generic_turbofish_constructor(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<LocalBinding> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let mut value = node.child_by_field_name("value")?;
    while value.kind() == "try_expression" {
        value = value.named_child(0)?;
    }
    if value.kind() != "call_expression" {
        return None;
    }
    let function = value.child_by_field_name("function")?;
    let raw = node_text(function, bytes);
    let head = raw
        .strip_suffix("::new")
        .or_else(|| raw.strip_suffix("::default"))?
        .trim();
    let normalized = normalize_type_text_preserve_generics(&head.replace("::<", "<"))?;
    if !normalized.contains('<') || normalized.contains("dyn ") || normalized.contains("impl ") {
        return None;
    }
    let base = normalized.split('<').next()?.trim();
    if base.is_empty() || base.chars().next().is_some_and(|c| c.is_ascii_lowercase()) {
        return None;
    }
    // Vec-family turbofish is handled by the element-type helper below so
    // that `xs[0]` keeps its proven element fact.
    if matches!(base, "Vec" | "VecDeque" | "LinkedList") {
        return None;
    }
    Some(LocalBinding {
        caller_id: caller.clone(),
        name,
        type_name: normalized,
        source: TypeSource::Constructor,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

fn binding_from_typed_container_constructor(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<LocalBinding> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let mut value = node.child_by_field_name("value")?;
    while value.kind() == "try_expression" {
        value = value.named_child(0)?;
    }
    if value.kind() != "call_expression" {
        return None;
    }
    let function = value.child_by_field_name("function")?;
    let ftxt = node_text(function, bytes);
    let head = ftxt
        .strip_suffix("::new")
        .or_else(|| ftxt.strip_suffix("::default"))
        .unwrap_or(&ftxt)
        .trim();
    if head == ftxt.trim() {
        return None;
    }
    let base_ty = head
        .split('<')
        .next()
        .unwrap_or("")
        .trim()
        .rsplit("::")
        .filter(|s| !s.is_empty())
        .last()
        .unwrap_or("")
        .trim();
    if !matches!(base_ty, "Vec" | "VecDeque" | "LinkedList") {
        return None;
    }
    let lt = head.find('<')?;
    let gt = head.rfind('>')?;
    if gt <= lt + 1 {
        return None;
    }
    let inner = head[lt + 1..gt]
        .trim()
        .strip_prefix("::")
        .unwrap_or(head[lt + 1..gt].trim())
        .trim();
    let elem = normalize_type_text(inner)?;
    Some(LocalBinding {
        caller_id: caller.clone(),
        name,
        type_name: elem,
        source: TypeSource::Annotation,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

/// Record `let x = helper()` or `let x = recv.method()` or `let x = recv.method()` so `lore scan` can
/// attach an explicit written return type conservatively. Qualified non-field
/// paths (e.g. `Type::new()`) are handled as constructors elsewhere; field
/// calls and bare calls can become return bindings.
fn binding_from_return_call(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<ReturnBinding> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let mut value = node.child_by_field_name("value")?;
    let mut proven_try_unwrap = false;
    while value.kind() == "try_expression" {
        proven_try_unwrap = true;
        value = value.named_child(0)?;
    }
    if value.kind() != "call_expression" {
        return None;
    }
    let (callee, qualifiers, is_field, receiver) = parse_callee(value, bytes)?;
    // Qualified free-function calls (`let o = p::get();`) are proof-relevant:
    // their written return type is verified against the signature's module
    // scope in TypeEnv. Constructors are already handled earlier in the
    // let-binding chain, so they never reach this branch.
    Some(ReturnBinding {
        caller_id: caller.clone(),
        name,
        callee,
        qualifiers,
        is_field_call: is_field,
        receiver: if is_field { receiver } else { None },
        proven_try_unwrap,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

/// `let x = y.clone()` or `let r = &b` / `let r = b` keeps the type of the
/// *written* source local. The source name is stored here and resolved after
/// all written facts are known. Only simple identifier sources are accepted:
/// no method chains, calls, deref, indexing, or field projections.
fn binding_from_alias(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
) -> Option<LocalBinding> {
    let name = ident_text(node.child_by_field_name("pattern")?, bytes)?;
    if !is_ident(&name) {
        return None;
    }
    let mut value = node.child_by_field_name("value")?;
    while value.kind() == "try_expression" {
        value = value.named_child(0)?;
    }
    // `let r = &b;` / `let r = &mut b;` â€” reference expression over a simple
    // local name. This is a written alias, not type inference.
    while value.kind() == "reference_expression" {
        value = value.child_by_field_name("value")?;
    }
    if value.kind() == "identifier" {
        let source = ident_text(value, bytes)?;
        if !is_ident(&source) {
            return None;
        }
        return Some(LocalBinding {
            caller_id: caller.clone(),
            name,
            type_name: source,
            source: TypeSource::Alias,
            scope,
            decl_start: Some(node.start_byte()),
        });
    }
    if value.kind() != "call_expression" {
        return None;
    }
    let function = value.child_by_field_name("function")?;
    if function.kind() != "field_expression" {
        return None;
    }
    let method = ident_text(function.child_by_field_name("field")?, bytes)?;
    if method != "clone" {
        return None;
    }
    let source = ident_text(function.child_by_field_name("value")?, bytes)?;
    if !is_ident(&source) {
        return None;
    }
    Some(LocalBinding {
        caller_id: caller.clone(),
        name,
        type_name: source,
        source: TypeSource::Alias,
        scope,
        decl_start: Some(node.start_byte()),
    })
}

/// Names bound by a written `Some(...)` or `Ok(...)` tuple-struct pattern.
/// Pure syntax: only the literal constructor and identifier bindings accepted.
fn wrapper_pattern_names(node: Node<'_>, bytes: &[u8]) -> Vec<(String, ReturnWrapper)> {
    let mut out = Vec::new();
    if node.kind() == "tuple_struct_pattern" {
        if let Some(ty) = node.child_by_field_name("type") {
            let wrapper = match ident_text(ty, bytes).as_deref() {
                Some("Some") => Some(ReturnWrapper::Option),
                Some("Ok") => Some(ReturnWrapper::Result),
                _ => None,
            };
            if let Some(wrapper) = wrapper {
                let mut cursor = node.walk();
                for inner in node.named_children(&mut cursor) {
                    if inner.kind() != "identifier" || inner.id() == ty.id() {
                        continue;
                    }
                    if let Some(name) = ident_text(inner, bytes) {
                        if is_ident(&name) {
                            out.push((name, wrapper));
                        }
                    }
                }
            }
        }
        return out;
    }
    let mut cursor = node.walk();
    for inner in node.named_children(&mut cursor) {
        out.extend(wrapper_pattern_names(inner, bytes));
    }
    out
}

/// Local name used as the scrutinee of an `Option` pattern. A leading `&`
/// (reference expression) is discarded because the written annotation on the
/// local is the fact we consume; no deref or library semantics are modeled.
fn option_source_local(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut current = node;
    if current.kind() == "reference_expression" {
        current = current.named_child(0)?;
    }
    let text = ident_text(current, bytes)?;
    is_ident(&text).then_some(text)
}

/// Bind `Some(x)` / `Ok(x)` names to the local they were matched from.
/// Resolution to a type happens later and only if that local has a written
/// matching wrapper type (`Option<T>` / `Result<T, E>`).
fn push_wrapper_pattern_bindings(
    caller: &UnitId,
    pattern: Node<'_>,
    value: Node<'_>,
    bytes: &[u8],
    scope: Option<SourceScope>,
    pattern_bindings: &mut Vec<PatternBinding>,
) -> std::collections::HashSet<String> {
    let mut bound = std::collections::HashSet::new();
    let Some(source) = option_source_local(value, bytes) else {
        return bound;
    };
    for (name, wrapper) in wrapper_pattern_names(pattern, bytes) {
        bound.insert(name.clone());
        pattern_bindings.push(PatternBinding {
            caller_id: caller.clone(),
            name,
            source: source.clone(),
            wrapper,
            scope,
            decl_start: Some(pattern.start_byte()),
        });
    }
    bound
}

/// Names introduced by a closure pattern. Type nodes are skipped so a tuple
/// annotation never contributes its element type names as local bindings.
/// Conservative pattern binding for shadowing: any identifier bound by a
/// for/if-let/while-let/match pattern is recorded as an untyped scope fact.
/// We do not infer its type; this prevents an outer same-name binding from
/// leaking into the pattern scope (false edges).

fn push_literal_wrapper_aliases(
    caller: &UnitId,
    pattern: Node<'_>,
    value: Node<'_>,
    bytes: &[u8],
    scope: Option<SourceScope>,
    bindings: &mut Vec<LocalBinding>,
) {
    // Only literal `Some(x)` / `Ok(x)` where x is a simple local identifier.
    let mut scrutinee = value;
    while scrutinee.kind() == "reference_expression" {
        if let Some(v) = scrutinee.child_by_field_name("value") {
            scrutinee = v;
        } else {
            break;
        }
    }
    if scrutinee.kind() != "call_expression" {
        return;
    }
    let Some(func) = scrutinee.child_by_field_name("function") else {
        return;
    };
    let fname = ident_text(func, bytes).unwrap_or_default();
    let wrapper = match fname.as_str() {
        "Some" => ReturnWrapper::Option,
        "Ok" => ReturnWrapper::Result,
        _ => return,
    };
    let Some(args) = scrutinee.child_by_field_name("arguments") else {
        return;
    };
    let mut cursor = args.walk();
    let named: Vec<_> = args.named_children(&mut cursor).collect();
    if named.len() != 1 {
        return;
    }
    let arg = named[0];
    if arg.kind() != "identifier" {
        return;
    }
    let Some(source_local) = ident_text(arg, bytes) else {
        return;
    };
    if !is_ident(&source_local) {
        return;
    }
    for (name, pw) in wrapper_pattern_names(pattern, bytes) {
        if pw != wrapper {
            continue;
        }
        bindings.push(LocalBinding {
            caller_id: caller.clone(),
            name,
            type_name: source_local.clone(),
            source: TypeSource::Alias,
            scope,
            decl_start: Some(pattern.start_byte()),
        });
    }
}

fn push_for_iter_aliases(
    caller: &UnitId,
    pattern: Node<'_>,
    value: Node<'_>,
    bytes: &[u8],
    scope: Option<SourceScope>,
    bindings: &mut Vec<LocalBinding>,
) -> std::collections::HashSet<String> {
    let typed = std::collections::HashSet::new();
    let mut names = Vec::new();
    collect_pattern_idents(pattern, bytes, &mut names);
    if names.len() != 1 {
        return typed;
    }
    let name = names.remove(0);
    // Conservative proof: for x in vec![y] / vec(y) / iter literal over simple local - skip complex.
    // Handle: for x in items where items is simple ident with Vec<T> known? not provable here.
    // Handle: for x in vec![a, b]? no.
    // Provable case: for x in [y, ...] array literal of idents same type? no.
    // Provable case: for x in &items / items where items is simple ident; cannot type without facts.
    // We only add typed alias when iterating over `Some(x)`-like not applicable.
    // For now: no typed proof here; return empty. Keep conservative shadow.
    let _ = (caller, pattern, value, bytes, scope, bindings, &name);
    typed
}
fn push_pattern_shadow_bindings_except(
    caller: &UnitId,
    pattern: Node<'_>,
    bytes: &[u8],
    scope: Option<SourceScope>,
    bindings: &mut Vec<LocalBinding>,
    except: &std::collections::HashSet<String>,
) {
    let mut names = Vec::new();
    collect_pattern_idents(pattern, bytes, &mut names);
    for name in names {
        if except.contains(&name) {
            continue;
        }
        bindings.push(LocalBinding {
            caller_id: caller.clone(),
            name,
            type_name: String::new(),
            source: TypeSource::Annotation,
            scope,
            decl_start: Some(pattern.start_byte()),
        });
    }
}

fn collect_pattern_idents(node: Node<'_>, bytes: &[u8], out: &mut Vec<String>) {
    match node.kind() {
        "identifier" => {
            if let Some(name) = ident_text(node, bytes) {
                if is_ident(&name) && name != "_" {
                    out.push(name);
                }
            }
            return;
        }
        // Don't treat type names in patterns as bindings.
        "type_identifier"
        | "scoped_type_identifier"
        | "generic_type"
        | "reference_type"
        | "tuple_type"
        | "primitive_type"
        | "type_annotation" => return,
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        // Skip constructor type in tuple_struct_pattern.
        if node.kind() == "tuple_struct_pattern" && child.kind() == "identifier" {
            if node
                .child_by_field_name("type")
                .is_some_and(|t| t.id() == child.id())
            {
                continue;
            }
        }
        collect_pattern_idents(child, bytes, out);
    }
}
/// Extract written type annotations from `closure_parameters`.
///
/// Three shapes are handled: `|x: T|`, `|(a, b): (A, B)|`, and unannotated
/// parameters (which contribute no fact). Tuple names and tuple types are
/// paired positionally; no library semantics or inference is used.
fn collect_closure_parameters(
    params: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: SourceScope,
    bindings: &mut Vec<LocalBinding>,
    option_types: &mut Vec<OptionType>,
    field_types: &[FieldType],
) {
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        if param.kind() != "parameter" {
            continue; // unannotated `|a, b|` has no written type fact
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
            if let Some(mut binding) =
                binding_from_node(param, bytes, caller, TypeSource::Parameter, Some(scope))
            {
                binding.scope = Some(scope);
                binding.decl_start = decl_start;
                bindings.push(binding);
                emitted_typed = true;
            }
        } else if ty.kind() == "tuple_type" && matches!(pattern.kind(), "tuple_pattern") {
            emitted_typed = push_typed_pattern_bindings_for_param(
                pattern,
                ty,
                bytes,
                caller,
                TypeSource::Parameter,
                Some(scope),
                decl_start,
                bindings,
                field_types,
            );
        } else if ty.kind() == "array_type"
            && matches!(pattern.kind(), "slice_pattern" | "array_pattern")
        {
            emitted_typed = push_typed_array_pattern_bindings(
                pattern,
                ty,
                bytes,
                caller,
                TypeSource::Parameter,
                Some(scope),
                decl_start,
                bindings,
            );
        }

        if let Some(fact) = option_type_from_node(param, bytes, caller, Some(scope)) {
            option_types.push(fact);
        }

        if !emitted_typed {
            let mut names = Vec::new();
            collect_pattern_idents(pattern, bytes, &mut names);
            for name in names {
                bindings.push(LocalBinding {
                    caller_id: caller.clone(),
                    name,
                    type_name: String::new(),
                    source: TypeSource::Annotation,
                    scope: Some(scope),
                    decl_start,
                });
            }
        }
    }
}

/// Recursively collect `call_expression`, `use_declaration`, and explicitly
/// typed `let` bindings inside a function/method body. All are attributed to
/// the enclosing unit so `lore scan` keeps caller-local facts local. `scope`
/// is the innermost closure byte range and prevents a closure parameter from
/// rebinding a same-named local in the enclosing function.
fn collect_body_items(
    node: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    scope: Option<SourceScope>,
    calls: &mut Vec<UnresolvedCall>,
    uses: &mut Vec<(UnitId, UseDecl, Option<SourceScope>)>,
    bindings: &mut Vec<LocalBinding>,
    return_bindings: &mut Vec<ReturnBinding>,
    option_types: &mut Vec<OptionType>,
    pattern_bindings: &mut Vec<PatternBinding>,
    field_types: &[FieldType],
) {
    match node.kind() {
        "closure_expression" => {
            let range = node.byte_range();
            let inner = SourceScope {
                start: range.start,
                end: range.end,
            };
            if let Some(params) = node.child_by_field_name("parameters") {
                collect_closure_parameters(
                    params,
                    bytes,
                    caller,
                    inner,
                    bindings,
                    option_types,
                    field_types,
                );
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_body_items(
                    child,
                    bytes,
                    caller,
                    Some(inner),
                    calls,
                    uses,
                    bindings,
                    return_bindings,
                    option_types,
                    pattern_bindings,
                    field_types,
                );
            }
            return;
        }
        "block" | "unsafe_block" | "async_block" => {
            let range = node.byte_range();
            let inner = SourceScope {
                start: range.start,
                end: range.end,
            };
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_body_items(
                    child,
                    bytes,
                    caller,
                    Some(inner),
                    calls,
                    uses,
                    bindings,
                    return_bindings,
                    option_types,
                    pattern_bindings,
                    field_types,
                );
            }
            return;
        }
        "call_expression" => {
            if let Some((callee_name, qualifiers, is_field_call, receiver)) =
                parse_callee(node, bytes)
            {
                let range = node.byte_range();
                calls.push(UnresolvedCall {
                    callee_name,
                    qualifiers,
                    is_field_call,
                    caller_id: caller.clone(),
                    receiver,
                    scope,
                    source_span: Some((range.start, range.end)),
                    scheduled: false,
                });
            }
        }
        "use_declaration" => {
            // Body-local `use` inherits the module scope of its caller at
            // resolution time. The empty module path here means "file-local to
            // that caller"; qualified resolution does not use module_path.
            uses.extend(
                parse_use_decls(node, bytes, &[])
                    .into_iter()
                    .map(|decl| (caller.clone(), decl, scope)),
            );
        }
        "let_declaration" => {
            let mut bound_name: Option<String> = None;
            if let Some(binding) =
                binding_from_node(node, bytes, caller, TypeSource::Annotation, scope)
            {
                bound_name = Some(binding.name.clone());
                bindings.push(binding);
            } else if push_typed_pattern_bindings(
                node,
                bytes,
                caller,
                TypeSource::Annotation,
                scope,
                bindings,
                field_types,
            ) {
                // Explicitly typed destructuring: per-element proof bindings emitted.
                // Mark as handled so we don't add blanket conservative shadows for proven names.
                if let Some(pat) = node.child_by_field_name("pattern") {
                    let mut names = Vec::new();
                    collect_pattern_idents(pat, bytes, &mut names);
                    // keep first as representative to skip blanket shadow below
                    if let Some(n) = names.first() {
                        bound_name = Some(n.clone());
                    }
                }
            } else if let Some(binding) = binding_from_array_literal(node, bytes, caller, scope) {
                bound_name = Some(binding.name.clone());
                bindings.push(binding);
            } else if let Some(binding) = binding_from_vec_macro_literal(node, bytes, caller, scope)
            {
                bound_name = Some(binding.name.clone());
                bindings.push(binding);
            } else if let Some(binding) =
                binding_from_generic_turbofish_constructor(node, bytes, caller, scope)
            {
                bound_name = Some(binding.name.clone());
                bindings.push(binding);
            } else if let Some(binding) =
                binding_from_typed_container_constructor(node, bytes, caller, scope)
            {
                bound_name = Some(binding.name.clone());
                bindings.push(binding);
            } else if let Some(binding) = binding_from_constructor(node, bytes, caller, scope) {
                bound_name = Some(binding.name.clone());
                bindings.push(binding);
            } else if let Some(binding) = binding_from_alias(node, bytes, caller, scope) {
                bound_name = Some(binding.name.clone());
                bindings.push(binding);
            } else if let Some(binding) = binding_from_return_call(node, bytes, caller, scope) {
                bound_name = Some(binding.name.clone());
                return_bindings.push(binding);
            }
            if let Some(fact) = option_type_from_node(node, bytes, caller, scope) {
                option_types.push(fact);
            }
            let mut let_else_bound: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            if node.child_by_field_name("alternative").is_some() {
                if let (Some(pattern), Some(value)) = (
                    node.child_by_field_name("pattern"),
                    node.child_by_field_name("value"),
                ) {
                    let_else_bound = push_wrapper_pattern_bindings(
                        caller,
                        pattern,
                        value,
                        bytes,
                        scope,
                        pattern_bindings,
                    );
                    push_literal_wrapper_aliases(caller, pattern, value, bytes, scope, bindings);
                    for name in &let_else_bound {
                        bindings.push(LocalBinding {
                            caller_id: caller.clone(),
                            name: name.clone(),
                            type_name: String::new(),
                            source: TypeSource::Annotation,
                            scope,
                            decl_start: Some(pattern.start_byte()),
                        });
                    }
                }
            }
            // Conservative: destructuring/complex let patterns bind names but we
            // cannot prove their types here. Shadow them to prevent outer
            // same-name bindings from leaking (false edges).
            if let Some(pattern) = node.child_by_field_name("pattern") {
                if pattern.kind() != "identifier" {
                    let mut except = let_else_bound.clone();
                    // Exclude explicitly typed/proven destructured names.
                    if push_typed_pattern_bindings_probe(node, bytes, field_types) {
                        let mut v = Vec::new();
                        collect_pattern_idents(pattern, bytes, &mut v);
                        for n in &v {
                            except.insert(n.clone());
                        }
                    } else if let Some(n) = bound_name.as_ref() {
                        except.insert(n.clone());
                    }
                    push_pattern_shadow_bindings_except(
                        caller, pattern, bytes, scope, bindings, &except,
                    );
                }
            }
        }
        "match_expression" => {
            // `match opt { Some(x) => ... }` where `opt` is a written local.
            // Bindings are scoped to the match arm, not the whole match.
            if let Some(scrutinee) = node.child_by_field_name("value") {
                collect_body_items(
                    scrutinee,
                    bytes,
                    caller,
                    scope,
                    calls,
                    uses,
                    bindings,
                    return_bindings,
                    option_types,
                    pattern_bindings,
                    field_types,
                );
            }
            if let Some(body) = node.child_by_field_name("body") {
                let mut cursor = body.walk();
                for arm in body.named_children(&mut cursor) {
                    if arm.kind() != "match_arm" {
                        continue;
                    }
                    let arm_range = arm.byte_range();
                    let arm_scope = Some(SourceScope {
                        start: arm_range.start,
                        end: arm_range.end,
                    });
                    if let Some(pattern) = arm.child_by_field_name("pattern") {
                        let bound = push_wrapper_pattern_bindings(
                            caller,
                            pattern,
                            node.child_by_field_name("value").unwrap(),
                            bytes,
                            arm_scope,
                            pattern_bindings,
                        );
                        push_literal_wrapper_aliases(
                            caller,
                            pattern,
                            node.child_by_field_name("value").unwrap(),
                            bytes,
                            arm_scope,
                            bindings,
                        );
                        push_pattern_shadow_bindings_except(
                            caller, pattern, bytes, arm_scope, bindings, &bound,
                        );
                        for name in &bound {
                            bindings.push(LocalBinding {
                                caller_id: caller.clone(),
                                name: name.clone(),
                                type_name: String::new(),
                                source: TypeSource::Annotation,
                                scope: arm_scope,
                                decl_start: Some(pattern.start_byte()),
                            });
                        }
                    }
                    // Recurse into arm contents with arm scope so calls see pattern bindings.
                    let mut ac = arm.walk();
                    for child in arm.named_children(&mut ac) {
                        // pattern already handled; condition/value/body should use arm scope
                        if child.kind() == "match_pattern" {
                            continue;
                        }
                        collect_body_items(
                            child,
                            bytes,
                            caller,
                            arm_scope,
                            calls,
                            uses,
                            bindings,
                            return_bindings,
                            option_types,
                            pattern_bindings,
                            field_types,
                        );
                    }
                }
            }
            return;
        }
        "if_expression" | "while_expression" => {
            // `if let Some(x) = &opt {}` / `while let Some(x) = opt {}`.
            // Bindings are scoped to consequence/body only, not the whole statement.
            if let Some(condition) = node.child_by_field_name("condition") {
                if matches!(condition.kind(), "let_condition" | "let_expression") {
                    if let (Some(pattern), Some(value)) = (
                        condition.child_by_field_name("pattern"),
                        condition.child_by_field_name("value"),
                    ) {
                        let body_scope = node
                            .child_by_field_name("consequence")
                            .or_else(|| node.child_by_field_name("body"))
                            .map(|b| {
                                let r = b.byte_range();
                                SourceScope {
                                    start: r.start,
                                    end: r.end,
                                }
                            })
                            .or(scope);
                        let bound = push_wrapper_pattern_bindings(
                            caller,
                            pattern,
                            value,
                            bytes,
                            body_scope,
                            pattern_bindings,
                        );
                        // Provable typed wrapper binding from literal `Some(local)` / `Ok(local)`.
                        push_literal_wrapper_aliases(
                            caller, pattern, value, bytes, body_scope, bindings,
                        );
                        // Conservative shadow for any remaining pattern idents.
                        push_pattern_shadow_bindings_except(
                            caller, pattern, bytes, body_scope, bindings, &bound,
                        );
                        // Also shadow wrapper-bound names that may remain unresolved by OptionType facts.
                        for name in &bound {
                            bindings.push(LocalBinding {
                                caller_id: caller.clone(),
                                name: name.clone(),
                                type_name: String::new(),
                                source: TypeSource::Annotation,
                                scope: body_scope,
                                decl_start: Some(pattern.start_byte()),
                            });
                        }
                    }
                }
            }
        }
        "for_expression" => {
            if let (Some(pattern), Some(body), Some(value)) = (
                node.child_by_field_name("pattern"),
                node.child_by_field_name("body"),
                node.child_by_field_name("value"),
            ) {
                let r = body.byte_range();
                let body_scope = Some(SourceScope {
                    start: r.start,
                    end: r.end,
                });
                let mut typed =
                    push_for_iter_aliases(caller, pattern, value, bytes, body_scope, bindings);
                // If iterating over simple local, record a Vec pattern binding; TypeEnv resolves it if local has Vec<T>.
                if let Some(source) = option_source_local(value, bytes) {
                    let mut names = Vec::new();
                    collect_pattern_idents(pattern, bytes, &mut names);
                    if names.len() == 1 {
                        pattern_bindings.push(PatternBinding {
                            caller_id: caller.clone(),
                            name: names[0].clone(),
                            source,
                            wrapper: ReturnWrapper::Vec,
                            scope: body_scope,
                            decl_start: Some(pattern.start_byte()),
                        });
                        typed.insert(names[0].clone());
                    }
                }
                push_pattern_shadow_bindings_except(
                    caller, pattern, bytes, body_scope, bindings, &typed,
                );
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_body_items(
            child,
            bytes,
            caller,
            scope,
            calls,
            uses,
            bindings,
            return_bindings,
            option_types,
            pattern_bindings,
            field_types,
        );
    }
}

/// Normalize an identifier node for internal string keys. Raw identifiers
/// (`r#type`) bind the same name as their plain form in Rust.
fn ident_text(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let text = node_text(node, bytes).trim();
    if text.is_empty() {
        return None;
    }
    Some(text.strip_prefix("r#").unwrap_or(text).to_string())
}

/// Append the segments of a `_path` node (`identifier`, `scoped_identifier`,
/// `crate`, `super`, `self`). Path markers are kept: `lore scan` resolves them
/// through suffix keys, exactly as it does for qualified calls.
fn path_segments(node: Node<'_>, bytes: &[u8], out: &mut Vec<String>) {
    match node.kind() {
        "identifier" | "crate" | "super" | "self" => {
            if let Some(segment) = ident_text(node, bytes) {
                out.push(segment);
            }
        }
        "scoped_identifier" => {
            if let Some(path) = node.child_by_field_name("path") {
                path_segments(path, bytes, out);
            }
            if let Some(name) = node.child_by_field_name("name") {
                if let Some(segment) = ident_text(name, bytes) {
                    out.push(segment);
                }
            }
        }
        _ => {}
    }
}

/// Recursively flatten one `_use_clause` into `UseDecl` records.
///
/// `prefix` is the module path accumulated by enclosing `scoped_use_list` nodes.
/// `self` inside a group refers to that module itself, including in
/// `self as alias` form. `module_path` is the inline module scope where the
/// declaration appears; it is empty for file-root declarations.
fn collect_use_clause(
    node: Node<'_>,
    prefix: &[String],
    bytes: &[u8],
    is_pub: bool,
    module_path: &[String],
    out: &mut Vec<UseDecl>,
) {
    match node.kind() {
        "identifier" | "crate" | "super" | "scoped_identifier" => {
            let mut path = prefix.to_vec();
            path_segments(node, bytes, &mut path);
            if let Some(alias) = path.last().cloned() {
                out.push(UseDecl {
                    alias,
                    path,
                    is_glob: false,
                    is_pub,
                    module_path: module_path.to_vec(),
                    alias_explicit: false,
                });
            }
        }
        "self" => {
            // `use crate::a::{self, b}`: `self` binds the prefix module.
            // A top-level `use self;` is not valid Rust, so skip it.
            if let Some(alias) = prefix.last().cloned() {
                out.push(UseDecl {
                    alias,
                    path: prefix.to_vec(),
                    is_glob: false,
                    is_pub,
                    module_path: module_path.to_vec(),
                    alias_explicit: false,
                });
            }
        }
        "use_as_clause" => {
            let (Some(target), Some(alias_node)) = (
                node.child_by_field_name("path"),
                node.child_by_field_name("alias"),
            ) else {
                return;
            };
            let Some(alias) = ident_text(alias_node, bytes) else {
                return;
            };
            let mut path = prefix.to_vec();
            if target.kind() != "self" {
                path_segments(target, bytes, &mut path);
            }
            if !path.is_empty() {
                out.push(UseDecl {
                    alias,
                    path,
                    is_glob: false,
                    is_pub,
                    module_path: module_path.to_vec(),
                    alias_explicit: true,
                });
            }
        }
        "use_wildcard" => {
            let mut path = prefix.to_vec();
            if let Some(target) = node.named_child(0) {
                path_segments(target, bytes, &mut path);
            }
            if let Some(alias) = path.last().cloned() {
                out.push(UseDecl {
                    alias,
                    path,
                    is_glob: true,
                    is_pub,
                    module_path: module_path.to_vec(),
                    alias_explicit: false,
                });
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_use_clause(child, prefix, bytes, is_pub, module_path, out);
            }
        }
        "scoped_use_list" => {
            let mut path = prefix.to_vec();
            if let Some(target) = node.child_by_field_name("path") {
                path_segments(target, bytes, &mut path);
            }
            let Some(list) = node.child_by_field_name("list") else {
                return;
            };
            let mut cursor = list.walk();
            for child in list.named_children(&mut cursor) {
                collect_use_clause(child, &path, bytes, is_pub, module_path, out);
            }
        }
        _ => {}
    }
}

/// Parse `use` declarations structurally from the `use_declaration` node.
///
/// The grammar exposes `argument` (`_use_clause`) plus an optional
/// `visibility_modifier`, which makes nested groups, globs, `self`, renames,
/// and `pub(crate) use` exact instead of approximated by text splitting.
/// `module_path` records the inline module scope (empty for file root) so a
/// `pub use` inside `mod m { ... }` can be followed as `m::item`.
fn parse_use_decls(node: Node<'_>, bytes: &[u8], module_path: &[String]) -> Vec<UseDecl> {
    let Some(argument) = node.child_by_field_name("argument") else {
        return Vec::new();
    };
    let mut cursor = node.walk();
    // Only a plain `pub` is a public re-export. `pub(crate)` / `pub(super)`
    // are restricted and must not be followed as cross-crate evidence.
    let is_pub = node.children(&mut cursor).any(|child| {
        child.kind() == "visibility_modifier" && node_text(child, bytes).trim() == "pub"
    });
    let mut decls = Vec::new();
    collect_use_clause(argument, &[], bytes, is_pub, module_path, &mut decls);
    decls
}

/// Logical context that turns a `function_item` into a Method.
#[derive(Debug, Clone)]
enum Enclosing {
    /// `impl Bar` â€” methods scoped to `"Bar"` (plus a stable suffix when
    /// the file has repeated identical impl headers).
    Inherent { ty: String, suffix: Option<String> },
    /// `impl Trait for Bar` â€” methods scoped to `"Bar::Trait"`.
    TraitImpl {
        ty: String,
        tr: String,
        suffix: Option<String>,
    },
    /// `trait Trait` â€” methods scoped to `"Trait"`.
    TraitDef { name: String },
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
struct Collector<'a> {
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
}

impl<'a> Collector<'a> {
    fn new(file_path: &'a str, source: &'a str) -> Self {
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
        }
    }

    fn collect(&mut self, root: Node<'_>) -> Result<(), ParserError> {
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

    fn finish(
        mut self,
    ) -> (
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
    ) {
        // Resolve after the whole file has been walked: an `impl` may appear
        // before its `struct`/`enum`/`trait` declaration in valid Rust.
        // Anything still unresolved is exported for project-wide resolution.
        for (ty, tr, impl_id) in &self.pending_impls {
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
        )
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
            // MVP skip: const/static/extern/macro/type-alias, comments,
            // attributes, ERROR nodes, and anything unrecognized.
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
            .and_then(|node| written_return_type(&node_text(node, self.bytes)));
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
                        self.bytes,
                        &caller_id,
                        TypeSource::Parameter,
                        None,
                        decl_start,
                        &mut self.local_bindings,
                        &self.field_types,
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
            collect_body_items(
                body,
                self.bytes,
                &caller_id,
                None,
                &mut self.unresolved_calls,
                &mut self.local_use_decls,
                &mut self.local_bindings,
                &mut self.return_bindings,
                &mut self.option_types,
                &mut self.pattern_bindings,
                &self.field_types,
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
            let mut oc = node.walk();
            let mut tuple_idx: usize = 0;
            for of in node.named_children(&mut oc) {
                if of.kind() != "ordered_field_declaration" {
                    self.collect_struct_fields(of, owner, generic_params);
                    continue;
                }
                let mut tc = of.walk();
                for tchild in of.named_children(&mut tc) {
                    let tk = tchild.kind();
                    if matches!(
                        tk,
                        "visibility_modifier" | "line_comment" | "block_comment" | "attribute_item"
                    ) {
                        continue;
                    }
                    if let Some(type_name) = normalize_type_text(&node_text(tchild, self.bytes)) {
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
                    if let Some(type_name) = normalize_type_text(&node_text(type_node, self.bytes))
                    {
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
                                    normalize_type_text(&node_text(tchild, self.bytes))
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
                            normalize_type_text(&node_text(of, self.bytes))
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
                        if let Some(type_name) = normalize_type_text(&node_text(tchild, self.bytes))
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
        self.links
            .push((parent_id.clone(), unit_id.clone(), EdgeKind::Contains));
        if kind == UnitKind::Struct {
            let generic_params = self.collect_generic_type_params(node);
            self.collect_struct_fields(node, &name, &generic_params);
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
        self.links
            .push((parent_id.clone(), trait_id.clone(), EdgeKind::Contains));
        self.register_type(name.clone(), trait_id.clone());

        // Trait signatures become Methods scoped to the trait name.
        if let Some(body) = find_body(node) {
            let enc = Enclosing::TraitDef { name: name.clone() };
            self.walk_item_list(body, &trait_id, mod_path, Some(&enc))?;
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
        self.links
            .push((parent_id.clone(), impl_id.clone(), EdgeKind::Contains));

        if let Some(tr) = &tr {
            self.pending_impls
                .push((ty.clone(), tr.clone(), impl_id.clone()));
        }

        if let Some(body) = find_body(node) {
            let enc = match tr {
                Some(tr) => Enclosing::TraitImpl { ty, tr, suffix },
                None => Enclosing::Inherent { ty, suffix },
            };
            self.walk_item_list(body, &impl_id, mod_path, Some(&enc))?;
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
        self.links
            .push((parent_id.clone(), mod_id.clone(), EdgeKind::Contains));

        // Recurse into inline `mod name { â€¦ }` with an extended module path.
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

/// Counter key shared by the pre-pass and `emit_impl`.
fn impl_counter_key(ty: &str, tr: Option<&str>, mod_path: &[String]) -> String {
    let mod_prefix = mod_path.join("::");
    match tr {
        Some(tr) => format!("impl::{mod_prefix}::{ty}::{tr}"),
        None => format!("impl::{mod_prefix}::{ty}"),
    }
}

/// Count repeated impl headers in the whole file before emitting units,
/// so a single impl keeps the plain `Bar` / `Bar::Trait` scope. The walk
/// mirrors `walk_item_list`: only item-list bodies are visited, so local
/// `impl` items inside function bodies are not counted.
fn count_impl_headers(root: Node<'_>, bytes: &[u8]) -> HashMap<String, usize> {
    fn walk_container(
        container: Node<'_>,
        bytes: &[u8],
        mod_path: &[String],
        counts: &mut HashMap<String, usize>,
    ) {
        let mut cursor = container.walk();
        let children: Vec<Node<'_>> = container.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                "impl_item" => {
                    if let Some((ty, tr, saw_type_params, has_for)) =
                        parse_impl_header(child, bytes)
                    {
                        if saw_type_params && has_for {
                            continue;
                        }
                        let key = impl_counter_key(&ty, tr.as_deref(), mod_path);
                        *counts.entry(key).or_insert(0) += 1;
                    }
                    if let Some(body) = find_body(child) {
                        walk_container(body, bytes, mod_path, counts);
                    }
                }
                "trait_item" => {
                    if let Some(body) = find_body(child) {
                        walk_container(body, bytes, mod_path, counts);
                    }
                }
                "mod_item" => {
                    let child_path = item_name(child, bytes).map(|name| {
                        let mut path = mod_path.to_vec();
                        path.push(name);
                        path
                    });
                    if let Some(body) = find_body(child) {
                        let effective = child_path.as_deref().unwrap_or(mod_path);
                        walk_container(body, bytes, effective, counts);
                    }
                }
                _ => {}
            }
        }
    }

    let mut counts = HashMap::new();
    walk_container(root, bytes, &[], &mut counts);
    counts
}

fn with_scope_suffix(base: String, suffix: &str) -> String {
    if base.is_empty() {
        suffix.to_string()
    } else {
        format!("{base}{suffix}")
    }
}

// -- small, testable helpers -------------------------------------------------

/// Source slice for a node; empty on invalid UTF-8 ranges (never panics).
fn node_text<'b>(node: Node<'_>, bytes: &'b [u8]) -> &'b str {
    node.utf8_text(bytes).unwrap_or("")
}

/// Lossy view of the whole file (File-unit content is always valid UTF-8
/// here because `parse` already rejected non-UTF-8 `&str` input upstream).
fn str_of(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or("")
}

/// Display name of the file itself: text after the last `/`.
fn file_name_of(file_path: &str) -> String {
    let normalized = lore_ir::normalize_path(file_path);
    normalized
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&normalized)
        .to_string()
}

/// Module scope as lore-ir expects it: `None` at the top level so plain
/// items keep the canonical `from_stable_parts` identity.
fn opt_mod_scope(mod_path: &[String]) -> Option<String> {
    if mod_path.is_empty() {
        None
    } else {
        Some(mod_path.join("::"))
    }
}

fn prefix_mod_path(mod_path: &[String], base: &str) -> String {
    match opt_mod_scope(mod_path) {
        Some(prefix) => format!("{prefix}::{base}"),
        None => base.to_string(),
    }
}

/// Declared name of an item via the `name` field, falling back to the
/// first identifier-like named child (partial-tree tolerance).
fn item_name(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    if let Some(field) = node.child_by_field_name("name") {
        if let Ok(text) = field.utf8_text(bytes) {
            let text = text.trim();
            if !text.is_empty() {
                return Some(text.strip_prefix("r#").unwrap_or(text).to_string());
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "identifier" | "type_identifier" => {
                if let Ok(text) = child.utf8_text(bytes) {
                    return Some(
                        text.trim()
                            .strip_prefix("r#")
                            .unwrap_or(text.trim())
                            .to_string(),
                    );
                }
            }
            _ => {}
        }
    }
    None
}

/// Body of a container item (`trait` / `impl` / inline `mod`):
/// the `declaration_list` named child, if present.
fn find_body(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == "declaration_list" {
            return Some(child);
        }
    }
    None
}

/// Parse `impl â€¦` headers without name resolution:
/// returns `(self_type, Option<trait>)`, whitespace-normalized.
/// `None` when no type child exists (broken partial tree).
/// Narrow, syntax-proven generic trait impl: `impl<T> Trait for Wrap<T>` with
/// no bounds, no where clause, and simple written generic args. Only these are
/// emitted; bounded/where/blanket/nested forms stay conservative (no impl unit,
/// no methods, no edges). This is a proof gate, not type inference.
fn is_narrow_generic_trait_impl(node: Node<'_>, bytes: &[u8]) -> bool {
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
    let mut params: Vec<String> = Vec::new();
    let mut saw_params = false;
    let mut saw_where = false;
    let mut type_texts: Vec<String> = Vec::new();
    for child in children {
        if !child.is_named() {
            continue;
        }
        match child.kind() {
            "type_parameters" => {
                saw_params = true;
                let raw = child.utf8_text(bytes).unwrap_or("").trim();
                let Some(inner) = raw.strip_prefix('<').and_then(|v| v.strip_suffix('>')) else {
                    return false;
                };
                for part in split_top_level_commas(inner) {
                    let p = part.trim();
                    if p.is_empty()
                        || !p.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        || p.chars().next().is_some_and(|c| c.is_ascii_digit())
                    {
                        return false; // bounds, lifetimes, defaults
                    }
                    params.push(p.to_string());
                }
            }
            "where_clause" => saw_where = true,
            "attribute_item"
            | "declaration_list"
            | "block"
            | "line_comment"
            | "block_comment"
            | "lifetime"
            | "visibility_modifier" => {}
            _ => {
                if let Ok(text) = child.utf8_text(bytes) {
                    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !normalized.is_empty() {
                        type_texts.push(normalized);
                    }
                }
            }
        }
    }
    if !saw_params || saw_where || params.is_empty() {
        return false;
    }
    let Some(self_ty) = type_texts.last() else {
        return false;
    };
    if self_ty.contains('&') || self_ty.contains('*') {
        return false; // reference/pointer self types are not the base type
    }
    let Some((base, args_raw)) = self_ty.split_once('<') else {
        return false;
    };
    let base = base.trim();
    if base.is_empty() || !base.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    let Some(args) = args_raw.strip_suffix('>') else {
        return false;
    };
    if args.contains('<') || args.contains('>') || args.contains("dyn ") || args.contains("impl ") {
        return false;
    }
    let parts: Vec<&str> = split_top_level_commas(args)
        .into_iter()
        .map(str::trim)
        .collect();
    if parts.is_empty() || parts.len() != params.len() {
        return false;
    }
    // Arguments must be the declared params IN ORDER. A permuted self type
    // (`Pair<U,T>` with params `[T,U]`) maps impl params to different struct
    // fields; substituting declaration order would bind the wrong concrete
    // type and fabricate a false edge. Such impls stay conservative.
    parts
        .iter()
        .zip(params.iter())
        .all(|(arg, param)| arg == param)
}

fn parse_impl_header(node: Node<'_>, bytes: &[u8]) -> Option<(String, Option<String>, bool, bool)> {
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
    let mut has_for = false;
    let mut saw_type_params = false;
    let mut types: Vec<String> = Vec::new();
    for child in children {
        if !child.is_named() {
            if child.kind() == "for" {
                has_for = true;
            }
            continue;
        }
        match child.kind() {
            "type_parameters" => {
                saw_type_params = true;
            }
            "attribute_item" | "where_clause" | "declaration_list" | "block" | "lifetime"
            | "line_comment" | "block_comment" => {}
            _ => {
                if let Ok(text) = child.utf8_text(bytes) {
                    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !normalized.is_empty() {
                        types.push(normalized);
                    }
                }
            }
        }
    }
    let ty = types.pop().and_then(|text| normalize_type_text(&text))?;
    let tr = if has_for {
        types.pop().and_then(|text| normalize_type_text(&text))
    } else {
        None
    };
    Some((ty, tr, saw_type_params, has_for))
}

/// Attach harvested docs twice: as searchable `documentation` and as a
/// first-class `Reason::from_comment` (the WHY).
fn attach_doc(unit: &mut SemanticUnit, doc: &str) {
    if doc.trim().is_empty() {
        return;
    }
    unit.set_documentation(doc);
    if let Ok(reason) = Reason::from_comment(doc) {
        unit.add_reason(reason);
    }
}

/// `///` / `/** */` docs directly above an item, skipping over `#[â€¦]`
/// attributes. Stops at any other node so unrelated comments above a
/// blank line or another item are never misattributed.
fn leading_doc(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = node.prev_named_sibling();
    while let Some(sib) = current {
        match sib.kind() {
            "line_comment" => {
                // A plain `//` comment is a boundary: anything above it
                // belongs to a different explanation and must not attach.
                let text = sib.utf8_text(bytes).unwrap_or("");
                let Some(doc) = strip_line_doc(text) else {
                    break;
                };
                lines.push(doc);
                current = sib.prev_named_sibling();
            }
            "block_comment" => {
                let text = sib.utf8_text(bytes).unwrap_or("");
                let Some(doc) = strip_block_doc(text) else {
                    break;
                };
                lines.push(doc);
                current = sib.prev_named_sibling();
            }
            "attribute_item" => current = sib.prev_named_sibling(),
            _ => break,
        }
    }
    if lines.is_empty() {
        return None;
    }
    lines.reverse();
    let joined = lines.join("\n");
    if joined.trim().is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// Leading `//!` / `/*! */` inner docs at the top of the file.
fn file_inner_doc(root: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cursor = root.walk();
    let children: Vec<Node<'_>> = root.named_children(&mut cursor).collect();
    for child in children {
        match child.kind() {
            "line_comment" => {
                if let Ok(text) = child.utf8_text(bytes) {
                    if let Some(doc) = strip_inner_line_doc(text) {
                        lines.push(doc);
                    }
                }
            }
            "block_comment" => {
                if let Ok(text) = child.utf8_text(bytes) {
                    if let Some(doc) = strip_inner_block_doc(text) {
                        lines.push(doc);
                    }
                }
            }
            "attribute_item" => {} // `#![â€¦]` may sit among inner docs: allow
            _ => break,            // first real item ends the header region
        }
    }
    if lines.is_empty() {
        return None;
    }
    let joined = lines.join("\n");
    if joined.trim().is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// `/// text` â†’ `Some("text")`. `////â€¦` is a plain comment â†’ `None`.
fn strip_line_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("///")?;
    if rest.starts_with('/') {
        return None;
    }
    Some(rest.strip_prefix(' ').unwrap_or(rest).to_string())
}

/// `/** text */` â†’ `Some("text")`, unwrapping per-line `*` prefixes.
fn strip_block_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("/**")?;
    if rest.starts_with('*') {
        return None;
    }
    let inner = rest.strip_suffix("*/").unwrap_or(rest);
    let lines: Vec<String> = inner
        .lines()
        .map(|line| {
            let line = line.trim();
            let line = line.strip_prefix('*').unwrap_or(line);
            line.strip_prefix(' ').unwrap_or(line).to_string()
        })
        .collect();
    Some(lines.join("\n"))
}

/// `//! text` â†’ `Some("text")`. `//!!â€¦` is a plain comment â†’ `None`.
fn strip_inner_line_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("//!")?;
    if rest.starts_with('!') || rest.starts_with('/') {
        return None;
    }
    Some(rest.strip_prefix(' ').unwrap_or(rest).to_string())
}

/// `/*! text */` â†’ `Some("text")`.
fn strip_inner_block_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("/*!")?;
    if rest.starts_with('*') || rest.starts_with('!') {
        return None;
    }
    let inner = rest.strip_suffix("*/").unwrap_or(rest);
    Some(inner.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lore_ir::{ReasonSource, UnitKind};

    const PATH: &str = "src/math.rs";

    fn parse(src: &str) -> ParseResult {
        RustParser::new()
            .parse(PATH, src)
            .expect("test source must parse")
    }

    fn find<'r>(result: &'r ParseResult, name: &str) -> &'r SemanticUnit {
        result
            .units
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("unit {name:?} not found"))
    }

    fn has_contains(result: &ParseResult, from: &UnitId, to: &UnitId) -> bool {
        result
            .edges
            .iter()
            .any(|e| e.kind == EdgeKind::Contains && &e.from == from && &e.to == to)
    }

    #[test]
    fn extracts_free_function() {
        let result = parse("fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n");
        let unit = find(&result, "add");
        assert_eq!(unit.kind, UnitKind::Function);
        assert_eq!(unit.language, Some(Language::Rust));
        assert_eq!(
            unit.id,
            UnitId::from_stable_parts(UnitKind::Function, PATH, "add")
        );

        let file_id = UnitId::from_stable_parts(UnitKind::File, PATH, "math.rs");
        assert!(result.units.iter().any(|u| u.id == file_id));
        assert!(has_contains(&result, &file_id, &unit.id));
    }

    #[test]
    fn extracts_struct() {
        let result = parse("pub struct Point {\n    pub x: f64,\n    pub y: f64,\n}\n");
        let unit = find(&result, "Point");
        assert_eq!(unit.kind, UnitKind::Struct);
        assert_eq!(
            unit.id,
            UnitId::from_stable_parts(UnitKind::Struct, PATH, "Point")
        );
        assert!(unit.reasons.is_empty());
    }

    #[test]
    fn attaches_doc_comment_as_reason_on_correct_unit() {
        let result = parse(
            "/// Adds two numbers.\n/// Returns their sum.\nfn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\nfn undocumented() {}\n",
        );
        let documented = find(&result, "add");
        assert_eq!(documented.reasons.len(), 1);
        let reason = &documented.reasons[0];
        assert_eq!(reason.source, ReasonSource::Comment);
        assert!(reason.text.contains("Adds two numbers."));
        assert!(reason.text.contains("Returns their sum."));
        assert_eq!(
            documented.documentation.as_deref(),
            Some("Adds two numbers.\nReturns their sum.")
        );

        let plain = find(&result, "undocumented");
        assert!(plain.reasons.is_empty());
        assert_eq!(plain.documentation, None);
    }

    #[test]
    fn method_inside_impl_uses_scoped_unit_id() {
        let result =
            parse("struct Bar;\n\nimpl Bar {\n    /// Does the thing.\n    fn foo(&self) {}\n}\n");
        let method = find(&result, "foo");
        assert_eq!(method.kind, UnitKind::Method);
        assert_eq!(
            method.id,
            UnitId::from_stable_parts_scoped(UnitKind::Method, PATH, "foo", Some("Bar"))
        );
        assert_eq!(method.reasons.len(), 1);

        let impl_unit = result
            .units
            .iter()
            .find(|u| u.kind == UnitKind::Impl)
            .expect("impl unit must exist");
        assert_eq!(impl_unit.name, "Bar");
        assert!(has_contains(&result, &impl_unit.id, &method.id));
    }

    #[test]
    fn trait_impl_method_scope_includes_trait() {
        let result = parse(
            "struct Bar;\n\nimpl std::fmt::Display for Bar {\n    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n        write!(f, \"bar\")\n    }\n}\n",
        );
        let method = find(&result, "fmt");
        assert_eq!(method.kind, UnitKind::Method);
        assert_eq!(
            method.id,
            UnitId::from_stable_parts_scoped(UnitKind::Method, PATH, "fmt", Some("Bar::Display"))
        );
        let record = result
            .unit_scopes
            .iter()
            .find(|s| s.unit_id == method.id)
            .expect("trait method scope record");
        assert_eq!(record.scope, "Bar::Display");
        assert_eq!(
            record.receiver_scope.as_deref(),
            Some("Bar"),
            "Type::method calls need the canonical receiver type"
        );
    }

    #[test]
    fn same_input_always_gives_same_ids_and_edges() {
        let src = "//! Crate docs.\n\n/// A number holder.\nstruct Holder {\n    value: i32,\n}\n\nimpl Holder {\n    fn get(&self) -> i32 {\n        self.value\n    }\n}\n";
        let first = parse(src);
        let second = parse(src);
        let ids = |r: &ParseResult| r.units.iter().map(|u| u.id.to_string()).collect::<Vec<_>>();
        let edges = |r: &ParseResult| {
            r.edges
                .iter()
                .map(|e| {
                    (
                        e.from.as_str().to_string(),
                        e.to.as_str().to_string(),
                        e.kind,
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&first), ids(&second));
        assert_eq!(edges(&first), edges(&second));
    }

    #[test]
    fn ids_survive_line_shifts() {
        let before = parse("fn target() {}\n");
        let after = parse("\n\n// a new comment shifts every line below\n\nfn target() {}\n");
        assert_eq!(find(&before, "target").id, find(&after, "target").id);
    }

    #[test]
    fn rejects_empty_input_and_broken_files_gracefully() {
        assert!(matches!(
            RustParser::new().parse(PATH, ""),
            Err(ParserError::EmptyInput)
        ));
        assert!(matches!(
            RustParser::new().parse("  ", "fn f() {}"),
            Err(ParserError::EmptyInput)
        ));
        // Unclosed item: partial tree still yields the file unit, no panic.
        let result = parse("fn broken( {\n");
        assert!(!result.units.is_empty());
        assert_eq!(result.units[0].kind, UnitKind::File);
    }

    #[test]
    fn partial_parse_keeps_earlier_ids_deterministic() {
        // DIRECTIVE BRAVO: verify before you "fix" â€” tree-sitter already
        // emits partial trees. This test proves earlier complete items keep
        // their stable IDs when a later syntax error appears.
        let valid_src = "struct Alpha {\n    x: i32,\n}\n\nfn beta() {}\n";
        let broken_src = "struct Alpha {\n    x: i32,\n}\n\nfn beta() {}\n\nfn broken( {\n";

        let valid = parse(valid_src);
        assert!(!valid.partial, "valid snippet must not be partial");
        let broken = parse(broken_src);
        // Must not panic; File unit must exist.
        assert!(broken.partial, "trailing syntax error must mark partial");
        assert!(!broken.units.is_empty());
        assert_eq!(broken.units[0].kind, UnitKind::File);

        // Earlier items keep the same stable IDs.
        let valid_alpha = find(&valid, "Alpha");
        let valid_beta = find(&valid, "beta");
        let broken_alpha = find(&broken, "Alpha");
        let broken_beta = find(&broken, "beta");
        assert_eq!(valid_alpha.id, broken_alpha.id);
        assert_eq!(valid_beta.id, broken_beta.id);
        // File unit ID also stable (same path, same File kind).
        assert_eq!(valid.units[0].id, broken.units[0].id);
    }

    #[test]
    fn repeated_impl_scopes_are_stable_when_a_new_impl_is_inserted() {
        let before_src =
            "struct Bar;\n\nimpl Bar { fn first(&self) {} }\nimpl Bar { fn second(&self) {} }\n";
        let after_src = "struct Bar;\n\nimpl Bar { fn inserted(&self) {} }\nimpl Bar { fn first(&self) {} }\nimpl Bar { fn second(&self) {} }\n";
        let before = parse(before_src);
        let after = parse(after_src);

        let ids = |r: &ParseResult| -> Vec<String> {
            r.units
                .iter()
                .filter(|u| matches!(u.kind, UnitKind::Impl | UnitKind::Method))
                .map(|u| u.id.to_string())
                .collect()
        };
        let before_ids = ids(&before);
        let after_ids = ids(&after);

        // Two identical headers must not collapse into one ID.
        let impl_units: Vec<_> = before
            .units
            .iter()
            .filter(|u| u.kind == UnitKind::Impl)
            .collect();
        assert_eq!(impl_units.len(), 2);
        assert_ne!(impl_units[0].id, impl_units[1].id);

        // Insertion above must not rename any existing impl or method.
        assert_eq!(before_ids.len(), 4);
        for id in &before_ids {
            assert!(after_ids.contains(id), "id {id} changed after insertion");
        }
    }

    #[test]
    fn plain_comment_breaks_doc_attribution() {
        let result = parse("/// Real doc.\n// unrelated note\nfn f() {}\n");
        let unit = find(&result, "f");
        assert!(unit.reasons.is_empty());
        assert_eq!(unit.documentation, None);
    }

    #[test]
    fn implements_and_unsafe_count() {
        let src = "struct Foo;\ntrait T { fn t(&self); }\nimpl T for Foo { fn t(&self) {} }\nimpl Foo { fn x(&self) {} }\nunsafe fn dangerous() {}\n";
        let result = parse(src);
        assert!(!result.partial);
        assert!(!result.units.is_empty());

        // Contains edges still present.
        let file_id = UnitId::from_stable_parts(UnitKind::File, PATH, "math.rs");
        let foo = find(&result, "Foo");
        assert_eq!(foo.kind, UnitKind::Struct);
        assert!(has_contains(&result, &file_id, &foo.id));

        let t = find(&result, "T");
        assert_eq!(t.kind, UnitKind::Trait);

        // Implements edge: from Foo (type) to T (trait), both in same file.
        let impl_edge = result.edges.iter().find(|e| e.kind == EdgeKind::Implements);
        assert!(impl_edge.is_some(), "should have an Implements edge");
        let impl_edge = impl_edge.unwrap();
        assert_eq!(impl_edge.from, foo.id, "Implements from = Foo type");
        assert_eq!(impl_edge.to, t.id, "Implements to = T trait");
        assert!(
            result.units.iter().any(|u| u.id == impl_edge.from),
            "from unit must exist"
        );
        assert!(
            result.units.iter().any(|u| u.id == impl_edge.to),
            "to unit must exist"
        );

        // inherent impl Foo does not produce an extra Implements edge.
        let impl_edges: Vec<_> = result
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Implements)
            .collect();
        assert_eq!(
            impl_edges.len(),
            1,
            "only one Implements edge (impl T for Foo)"
        );

        // unsafe_count >= 1: unsafe fn dangerous() {}.
        assert!(
            result.unsafe_count >= 1,
            "unsafe_count should be >= 1, got {}",
            result.unsafe_count
        );

        // Determinism: parse twice, same IDs and same (from, to, kind) triples.
        let result2 = parse(src);
        assert_eq!(result.units.len(), result2.units.len());
        let triples = |r: &ParseResult| -> Vec<(String, String, EdgeKind)> {
            r.edges
                .iter()
                .map(|e| {
                    (
                        e.from.as_str().to_string(),
                        e.to.as_str().to_string(),
                        e.kind,
                    )
                })
                .collect()
        };
        assert_eq!(triples(&result), triples(&result2));
    }

    #[test]
    fn implements_edge_survives_impl_before_type_declaration() {
        // Valid Rust: an impl may precede the struct it targets. The edge
        // must still resolve (regression: type registry was consulted during
        // the source-order walk, so forward declarations lost the edge).
        let src = r#"
pub trait Engine { fn run(&self); }

impl Engine for Runner {
    fn run(&self) {}
}

pub struct Runner;
"#;
        let result = parse(src);
        let t = find(&result, "Engine");
        // `impl Engine for Runner` also creates an Impl unit named "Runner";
        // the edge must point at the Struct, not that Impl unit.
        let runner = result
            .units
            .iter()
            .find(|u| u.name == "Runner" && u.kind == UnitKind::Struct)
            .expect("Runner struct unit");
        let edges: Vec<_> = result
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Implements)
            .collect();
        assert_eq!(
            edges.len(),
            1,
            "forward-declared type must still get an edge"
        );
        assert_eq!(edges[0].from, runner.id);
        assert_eq!(edges[0].to, t.id);
    }

    #[test]
    fn extracts_call_names_from_function_bodies() {
        let result = parse(
            "fn helper() {}\n\
             fn caller() {\n\
             \x20   helper();\n\
             \x20   crate::helper();\n\
             \x20   let x = Foo::new();\n\
             \x20   x.run();\n\
             }\n",
        );
        let caller = find(&result, "caller");
        let calls: Vec<&str> = result
            .unresolved_calls
            .iter()
            .filter(|c| c.caller_id == caller.id)
            .map(|c| c.callee_name.as_str())
            .collect();
        assert!(calls.contains(&"helper"), "{calls:?}");
        // scoped path -> last segment
        assert!(calls.contains(&"helper"), "crate::helper must yield helper");
        assert!(calls.contains(&"new"), "Foo::new must yield new");
        assert!(calls.contains(&"run"), "x.run() must yield run");
        assert!(result
            .unresolved_calls
            .iter()
            .all(|c| c.caller_id == caller.id));
    }

    #[test]
    fn constructor_paths_are_written_type_facts_not_inference() {
        let result = parse(
            "fn f() {\n\
             \x20   let g = Graph::new();\n\
             \x20   g.run();\n\
             \x20   let u = crate::ir::Unit::new_scoped();\n\
             \x20   u.emit();\n\
             \x20   let t = Graph::new()?;\n\
             }\n",
        );
        let caller = find(&result, "f");
        let binds: Vec<(&str, &str, TypeSource)> = result
            .local_bindings
            .iter()
            .filter(|b| b.caller_id == caller.id)
            .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
            .collect();
        assert!(
            binds.contains(&("g", "Graph", TypeSource::Constructor)),
            "{binds:?}"
        );
        assert!(
            binds.contains(&("u", "Unit", TypeSource::Constructor)),
            "{binds:?}"
        );
        assert!(
            binds.contains(&("t", "Graph", TypeSource::Constructor)),
            "{binds:?}"
        );
    }

    #[test]
    fn option_parameter_and_some_pattern_are_written_facts() {
        let result = parse(
            "fn f(opt: Option<&Enclosing>) {\n\
             \x20   match opt { Some(enc) => enc.run(), None => {} }\n\
             }\n",
        );
        let caller = find(&result, "f");
        let opts: Vec<(&str, &str)> = result
            .option_types
            .iter()
            .filter(|o| o.caller_id == caller.id)
            .map(|o| (o.local_name.as_str(), o.type_name.as_str()))
            .collect();
        assert_eq!(opts, vec![("opt", "Enclosing")]);
        let pats: Vec<(&str, &str)> = result
            .pattern_bindings
            .iter()
            .filter(|p| p.caller_id == caller.id)
            .map(|p| (p.name.as_str(), p.source.as_str()))
            .collect();
        assert_eq!(pats, vec![("enc", "opt")]);
    }

    #[test]
    fn let_patterns_bind_from_a_written_option_local() {
        let result = parse(
            "fn f(opt: Option<&Enclosing>, opt2: Option<Other>) {\n\
             \x20   if let Some(cfg) = &opt { cfg.run(); }\n\
             \x20   while let Some(item) = opt2 { item.stop(); }\n\
             }\n",
        );
        let caller = find(&result, "f");
        let pats: Vec<(&str, &str)> = result
            .pattern_bindings
            .iter()
            .filter(|p| p.caller_id == caller.id)
            .map(|p| (p.name.as_str(), p.source.as_str()))
            .collect();
        assert_eq!(pats, vec![("cfg", "opt"), ("item", "opt2")]);
    }

    #[test]
    fn reference_typed_parameters_are_receiver_facts() {
        let result = parse(
            "fn f(graph: &ArchitectureGraph, cfg: &mut Config) { graph.run(); cfg.check(); }\n",
        );
        let caller = find(&result, "f");
        let binds: Vec<(&str, &str, TypeSource)> = result
            .local_bindings
            .iter()
            .filter(|b| b.caller_id == caller.id)
            .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
            .collect();
        assert!(
            binds.contains(&("graph", "ArchitectureGraph", TypeSource::Parameter)),
            "{binds:?}"
        );
        assert!(
            binds.contains(&("cfg", "Config", TypeSource::Parameter)),
            "{binds:?}"
        );
    }

    #[test]
    fn closure_typed_parameters_are_scoped_written_facts() {
        let result = parse(
            "fn f(items: &[usize]) {\n\
             \x20   items.iter().map(|(idx, unit): (usize, &SemanticUnit)| unit.halt());\n\
             \x20   items.iter().for_each(|x: &Other| x.stop());\n\
             }\n",
        );
        let caller = find(&result, "f");
        let binds: Vec<(&str, &str, Option<SourceScope>)> = result
            .local_bindings
            .iter()
            .filter(|binding| binding.caller_id == caller.id)
            .map(|binding| {
                (
                    binding.name.as_str(),
                    binding.type_name.as_str(),
                    binding.scope,
                )
            })
            .collect();
        assert!(
            binds.iter().any(|(name, ty, scope)| *name == "unit"
                && *ty == "SemanticUnit"
                && scope.is_some()),
            "{binds:?}"
        );
        assert!(
            binds
                .iter()
                .any(|(name, ty, scope)| *name == "x" && *ty == "Other" && scope.is_some()),
            "{binds:?}"
        );
        assert!(
            result.unresolved_calls.iter().any(|call| {
                call.caller_id == caller.id
                    && call.receiver.as_deref() == Some("unit")
                    && call.scope.is_some()
            }),
            "calls inside the closure must carry the closure scope"
        );
    }

    #[test]
    fn clone_records_a_source_local_name_not_a_type_guess() {
        let result = parse("fn f() { let a = load(); let b = a.clone(); b.run(); }\n");
        let caller = find(&result, "f");
        let binds: Vec<(&str, &str, TypeSource)> = result
            .local_bindings
            .iter()
            .filter(|b| b.caller_id == caller.id)
            .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
            .collect();
        assert!(binds.contains(&("b", "a", TypeSource::Alias)), "{binds:?}");
    }

    #[test]
    fn ref_and_plain_local_aliases_are_recorded_as_written_source_names() {
        let result = parse(
            "fn f() {\n\
             \x20   let a = load();\n\
             \x20   let b = a;\n\
             \x20   let c = &a;\n\
             \x20   let d = &mut a;\n\
             \x20   let e = a.clone();\n\
             \x20   b.run(); c.run(); d.run(); e.run();\n\
             }\n",
        );
        let caller = find(&result, "f");
        let binds: Vec<(&str, &str, TypeSource)> = result
            .local_bindings
            .iter()
            .filter(|b| b.caller_id == caller.id)
            .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
            .collect();
        for name in ["b", "c", "d", "e"] {
            assert!(
                binds.contains(&(name, "a", TypeSource::Alias)),
                "{name}: {binds:?}"
            );
        }
    }

    #[test]
    fn complex_alias_rhs_is_not_recorded_as_simple_alias() {
        let result = parse(
            "fn f() {\n\
             \x20   let a = load();\n\
             \x20   let b = a.get();\n\
             \x20   let c = foo();\n\
             \x20   let d = *a;\n\
             \x20   let e = arr[0];\n\
             \x20   b.run(); c.run(); d.run(); e.run();\n\
             }\n",
        );
        let caller = find(&result, "f");
        let binds: Vec<(&str, &str, TypeSource)> = result
            .local_bindings
            .iter()
            .filter(|b| b.caller_id == caller.id)
            .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
            .collect();
        assert!(
            !binds.iter().any(|(name, _, src)| *src == TypeSource::Alias
                && matches!(*name, "b" | "c" | "d" | "e")),
            "complex RHS must not become simple alias facts: {binds:?}"
        );
    }

    #[test]
    fn probe_tuple_param() {
        let result =
            parse("pub struct A; pub struct B;\npub fn f((x,y):(A,B)){ x.ping(); y.ping(); }\n");
        eprintln!(
            "BINDINGS={:?}",
            result
                .local_bindings
                .iter()
                .map(|b| (&b.name, &b.type_name, &b.source))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn written_return_types_preserve_wrappers_for_proof_based_unwrapping() {
        let result = parse(
            "fn load() -> Result<Store, Error> { unimplemented!() }\n\
             fn find() -> Option<&Thing> { None }\n\
             fn raw() -> &mut Node { unimplemented!() }\n",
        );
        let returns: Vec<(&str, &str, Option<ReturnWrapper>)> = result
            .function_returns
            .iter()
            .map(|r| (r.name.as_str(), r.type_name.as_str(), r.wrapper))
            .collect();
        assert!(
            returns.contains(&("load", "Store", Some(ReturnWrapper::Result))),
            "{returns:?}"
        );
        assert!(
            returns.contains(&("find", "Thing", Some(ReturnWrapper::Option))),
            "{returns:?}"
        );
        assert!(returns.contains(&("raw", "Node", None)), "{returns:?}");
    }

    #[test]
    fn bare_call_locals_wait_for_a_written_return_type() {
        let result = parse(
            "fn load() -> Result<Store, Error> { unimplemented!() }\n\
             fn f() { let s = load()?; s.run(); }\n",
        );
        let caller = find(&result, "f");
        let pending: Vec<(&str, &str, bool)> = result
            .return_bindings
            .iter()
            .filter(|b| b.caller_id == caller.id)
            .map(|b| (b.name.as_str(), b.callee.as_str(), b.proven_try_unwrap))
            .collect();
        assert_eq!(pending, vec![("s", "load", true)]);
    }
    #[test]
    fn unwrap_and_struct_literals_keep_the_written_type() {
        let result = parse(
            "fn f() {\n\
             \x20   let g = Graph::new().unwrap();\n\
             \x20   let h = Graph::new_scoped().expect(\"ok\");\n\
             \x20   let c = Config { debug: true };\n\
             }\n",
        );
        let caller = find(&result, "f");
        let binds: Vec<(&str, &str, TypeSource)> = result
            .local_bindings
            .iter()
            .filter(|b| b.caller_id == caller.id)
            .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
            .collect();
        assert!(
            binds.contains(&("g", "Graph", TypeSource::Constructor)),
            "{binds:?}"
        );
        assert!(
            binds.contains(&("h", "Graph", TypeSource::Constructor)),
            "{binds:?}"
        );
        assert!(
            binds.contains(&("c", "Config", TypeSource::Constructor)),
            "{binds:?}"
        );
    }

    #[test]
    fn generic_impl_receivers_use_the_canonical_type_name() {
        let result = parse(
            "struct Box<T>(T);\n\
             impl<'a> Box<'a> {\n\
             \x20   fn run(&self) {}\n\
             }\n\
             fn f() { let b = Box::new(); b.run(); }\n",
        );
        let run = find(&result, "run");
        let scope = result
            .unit_scopes
            .iter()
            .find(|s| s.unit_id == run.id)
            .expect("method scope record");
        assert_eq!(
            scope.receiver_scope.as_deref(),
            Some("Box"),
            "a written Box<'a> must match a constructor path Box::new()"
        );
    }

    #[test]
    fn arbitrary_associated_functions_and_lowercase_paths_are_not_type_facts() {
        let result = parse(
            "fn f() {\n\
             \x20   let parsed = Parser::parse();\n\
             \x20   let m = module::new();\n\
             \x20   let annotated: Other = Graph::new();\n\
             \x20   let shadow = Graph::new();\n\
             \x20   let shadow = Other::new();\n\
             }\n",
        );
        let caller = find(&result, "f");
        let binds: Vec<(&str, &str, TypeSource)> = result
            .local_bindings
            .iter()
            .filter(|b| b.caller_id == caller.id)
            .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
            .collect();
        assert!(!binds.iter().any(|b| b.0 == "parsed"), "{binds:?}");
        assert!(!binds.iter().any(|b| b.0 == "m"), "{binds:?}");
        assert!(
            binds.contains(&("annotated", "Other", TypeSource::Annotation)),
            "explicit annotation must win: {binds:?}"
        );
        let shadows: Vec<_> = binds.iter().filter(|b| b.0 == "shadow").collect();
        assert_eq!(
            shadows.len(),
            2,
            "conflicting bindings stay conflicting: {binds:?}"
        );
    }

    #[test]
    fn call_context_distinguishes_scopes_and_field_calls() {
        let result = parse(
            "fn caller() {\n\
             \x20   Foo::new();\n\
             \x20   crate::util::helper();\n\
             \x20   let x = Foo::new();\n\
             \x20   x.run();\n\
             }\n",
        );
        let caller = find(&result, "caller");
        let calls: Vec<_> = result
            .unresolved_calls
            .iter()
            .filter(|c| c.caller_id == caller.id)
            .collect();

        let new = calls
            .iter()
            .find(|c| c.callee_name == "new")
            .expect("Foo::new call");
        assert_eq!(new.qualifiers, vec!["Foo"]);
        assert!(!new.is_field_call);

        let helper = calls
            .iter()
            .find(|c| c.callee_name == "helper")
            .expect("crate::util::helper call");
        assert_eq!(helper.qualifiers, vec!["crate", "util"]);
        assert!(!helper.is_field_call);

        let run = calls
            .iter()
            .find(|c| c.callee_name == "run")
            .expect("x.run call");
        assert!(run.is_field_call);
        assert!(run.qualifiers.is_empty(), "field receiver is not a scope");
    }

    #[test]
    fn simple_grouped_glob_and_visible_use_declarations_are_captured() {
        let result = parse(
            "use crate::alpha::beta;\n\
             use crate::gamma::Delta as D;\n\
             use crate::*;\n\
             use crate::util::{self, helper as h, extra};\n\
             pub use crate::hidden::Secret;\n\
             pub(crate) use crate::inner::Visible;\n\
             fn f() {}\n",
        );
        let decls: Vec<(String, String, bool, bool)> = result
            .use_decls
            .iter()
            .map(|d| (d.alias.clone(), d.path.join("::"), d.is_glob, d.is_pub))
            .collect();
        assert_eq!(
            decls,
            vec![
                ("beta".into(), "crate::alpha::beta".into(), false, false),
                ("D".into(), "crate::gamma::Delta".into(), false, false),
                ("crate".into(), "crate".into(), true, false),
                ("util".into(), "crate::util".into(), false, false),
                ("h".into(), "crate::util::helper".into(), false, false),
                ("extra".into(), "crate::util::extra".into(), false, false),
                ("Secret".into(), "crate::hidden::Secret".into(), false, true),
                (
                    "Visible".into(),
                    "crate::inner::Visible".into(),
                    false,
                    false
                ),
            ],
            "globs, groups, aliases, and visibility must all be recorded"
        );
    }

    #[test]
    fn nested_use_groups_are_flattened() {
        let result = parse(
            "use crate::{a, b::{c as d, e}, self as root, nested::*};\n\
             fn f() {}\n",
        );
        let decls: Vec<(String, String, bool)> = result
            .use_decls
            .iter()
            .map(|d| (d.alias.clone(), d.path.join("::"), d.is_glob))
            .collect();
        assert_eq!(
            decls,
            vec![
                ("a".into(), "crate::a".into(), false),
                ("d".into(), "crate::b::c".into(), false),
                ("e".into(), "crate::b::e".into(), false),
                ("root".into(), "crate".into(), false),
                ("nested".into(), "crate::nested".into(), true),
            ],
            "nested groups, self-as, and inner globs must be flattened in source order"
        );
    }

    #[test]
    fn raw_identifiers_are_normalized_for_keys() {
        let result = parse("use crate::r#type as kind;\nfn f() {}\n");
        let decl = &result.use_decls[0];
        assert_eq!(decl.alias, "kind");
        assert_eq!(decl.path.join("::"), "crate::type");
    }

    #[test]
    fn function_local_use_declarations_are_keyed_by_enclosing_unit() {
        let result = parse(
            "use crate::outer::O;\n\
             fn f() { use util::helper as h; { use util::deep as d; h(); } }\n\
             fn g() {}\n",
        );
        let f_id = find(&result, "f").id.clone();
        let g_id = find(&result, "g").id.clone();

        assert!(result.use_decls.iter().all(|decl| decl.alias != "h"));
        assert_eq!(result.local_use_decls.len(), 2);
        assert!(
            result
                .local_use_decls
                .iter()
                .all(|(unit_id, _, _)| unit_id == &f_id),
            "body-local imports belong to their function, not the file"
        );
        assert!(result
            .local_use_decls
            .iter()
            .all(|(unit_id, _, _)| unit_id != &g_id));
        let aliases: Vec<&str> = result
            .local_use_decls
            .iter()
            .map(|(_, decl, _)| decl.alias.as_str())
            .collect();
        assert_eq!(aliases, vec!["h", "d"]);
    }

    #[test]
    fn every_unit_has_a_scope_record() {
        let result = parse(
            "mod m {\n\
             \x20 fn free() {}\n\
             \x20 struct S;\n\
             \x20 impl S { fn method(&self) {} }\n\
             }\n",
        );
        assert_eq!(result.unit_scopes.len(), result.units.len());
        let scope_of = |name: &str| -> String {
            let unit = find(&result, name);
            result
                .unit_scopes
                .iter()
                .find(|s| s.unit_id == unit.id)
                .unwrap_or_else(|| panic!("scope for {name}"))
                .scope
                .clone()
        };
        assert_eq!(scope_of("free"), "m");
        assert_eq!(scope_of("S"), "m");
        assert_eq!(scope_of("method"), "m::S");
    }

    #[test]
    fn generic_and_macro_calls_are_handled() {
        let result = parse(
            "fn id<T>(x: T) -> T { x }\n\
             fn caller() {\n\
             \x20   id::<i32>(1);\n\
             \x20   println!(\"hi\");\n\
             }\n",
        );
        let names: Vec<&str> = result
            .unresolved_calls
            .iter()
            .map(|c| c.callee_name.as_str())
            .collect();
        assert!(
            names.contains(&"id"),
            "generic call must yield id: {names:?}"
        );
        assert!(
            !names.contains(&"println"),
            "macros must be skipped: {names:?}"
        );
    }

    #[test]
    fn calls_are_not_contained_edges() {
        let result = parse("fn a() { b(); }\nfn b() {}\n");
        assert!(result.unresolved_calls.iter().any(|c| c.callee_name == "b"));
        assert!(result.edges.iter().all(|e| e.kind == EdgeKind::Contains));
    }

    #[test]
    fn fully_qualified_call_keeps_type_and_trait() {
        let result = parse("fn caller() { <Foo as Trait>::run(); }\n");
        let call = result
            .unresolved_calls
            .iter()
            .find(|c| c.callee_name == "run")
            .expect("qualified call");
        assert_eq!(call.qualifiers, vec!["Foo", "Trait"]);
        assert!(!call.is_field_call);
    }

    #[test]
    fn call_returning_a_callable_does_not_invent_a_callee() {
        let result =
            parse("fn factory() -> fn() { unimplemented!() }\nfn caller() { factory()(); }\n");
        let names: Vec<&str> = result
            .unresolved_calls
            .iter()
            .map(|c| c.callee_name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["factory"],
            "only the real call is emitted: {names:?}"
        );
    }

    #[test]
    fn duplicate_type_names_do_not_create_implements_edges() {
        let result = parse(
            "trait Marker {}\n\
             mod a { pub struct Duplicate; }\n\
             mod b { pub struct Duplicate; }\n\
             impl Marker for Duplicate {}\n",
        );
        assert!(
            result.edges.iter().all(|e| e.kind != EdgeKind::Implements),
            "an ambiguous type name must never bind an Implements edge"
        );
        assert_eq!(result.unresolved_impls.len(), 1);
        assert_eq!(result.unresolved_impls[0].type_name, "Duplicate");
    }

    #[test]
    fn raw_identifier_function_is_extracted_by_plain_name() {
        let result = parse("fn r#type() {}\nfn caller() { r#type(); }\n");
        let unit = find(&result, "type");
        assert_eq!(unit.kind, UnitKind::Function);
        assert!(result
            .unresolved_calls
            .iter()
            .any(|c| c.callee_name == "type"));
    }

    #[test]
    fn trait_signature_is_emitted_as_a_method() {
        let result = parse("struct Foo;\ntrait Loader { fn load(&self) -> Foo; }\n");
        let method = find(&result, "load");
        assert_eq!(method.kind, UnitKind::Method);
        let scope = result
            .unit_scopes
            .iter()
            .find(|s| s.unit_id == method.id)
            .expect("trait method scope");
        assert_eq!(scope.scope, "Loader");
    }

    #[test]
    fn qualified_struct_literal_binds_its_type() {
        let result = parse(
            "mod cfg { pub struct Config; }\n\
             fn caller() { let c = crate::cfg::Config {}; }\n",
        );
        assert!(result
            .local_bindings
            .iter()
            .any(|b| b.name == "c" && b.type_name == "Config"));
    }

    #[test]
    fn turbofish_struct_literal_binds_its_type() {
        let result = parse(
            "struct Config<T> { value: T }\n\
             fn caller<T>() { let c = Config::<T> { value: unreachable!() }; }\n",
        );
        assert!(result
            .local_bindings
            .iter()
            .any(|b| b.name == "c" && b.type_name == "Config"));
    }

    #[test]
    fn constants_and_associated_items_are_not_constructor_facts() {
        let result = parse(
            "const MAX_RETRIES: usize = 3;\n\
             struct Foo;\n\
             impl Foo { const BAR: usize = 1; fn make(&self) -> Foo { Foo } }\n\
             fn caller() {\n\
             \x20   let a = MAX_RETRIES;\n\
             \x20   let b = Foo::BAR;\n\
             \x20   let c = Self {};\n\
             }\n",
        );
        let bound: Vec<(&str, &str, TypeSource)> = result
            .local_bindings
            .iter()
            .map(|b| (b.name.as_str(), b.type_name.as_str(), b.source))
            .collect();
        assert!(
            !bound
                .iter()
                .any(|(name, _, src)| *src == TypeSource::Constructor
                    && matches!(*name, "a" | "b" | "c")),
            "constants, associated items, and Self are not constructor facts: {bound:?}"
        );
        // A plain identifier RHS may be recorded as a conservative alias; it must
        // not become a constructor fact or a guessed type name.
        assert!(
            !bound.iter().any(|(name, _, _)| matches!(*name, "b" | "c")),
            "associated items and Self must not produce bindings: {bound:?}"
        );
    }
}
