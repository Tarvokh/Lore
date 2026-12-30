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
    FieldType, FunctionReturn, GenericBound, ImplFact, LocalBinding, ModuleShadow, NameFacts,
    OptionType, ParseResult, Parser, PathMod, PathReference, PatternBinding, QualifiedName,
    ReachFacts, ReturnBinding, ReturnWrapper, SourceScope, TypeSource, UnitNameFact, UnitScope,
    UnresolvedCall, UnresolvedImpl, UseDecl, Visibility,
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
            name_facts,
            references,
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
        result.name_facts = name_facts;
        let (macro_rules, std_macro_calls) =
            std_macro_facts(tree.root_node(), source.as_bytes(), &mut result);
        result.name_facts.macro_rules = macro_rules;
        result.name_facts.std_macro_calls = std_macro_calls;
        result.reach_facts = ReachFacts {
            references,
            ..ReachFacts::default()
        };
        Ok(result)
    }
}

/// Returns `true` if the node has a direct `unsafe` child
/// or a direct `function_modifiers` child containing `unsafe`
/// (i.e. `unsafe fn`, `unsafe impl`, `unsafe {}` block).
pub(super) fn has_unsafe_direct_child(node: Node<'_>) -> bool {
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

pub(super) fn is_ident(seg: &str) -> bool {
    let seg = seg.strip_prefix("r#").unwrap_or(seg);
    !seg.is_empty() && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Parse the callee of a `call_expression` into
/// `(name, qualifiers, is_field, receiver)`.
///
/// Text-based for the name so it survives grammar-version changes; the
/// receiver is taken structurally from `field_expression.value` when present.
/// - `foo()` -> `("foo", [], false, None)`
/// - `crate::foo::bar()` -> `("bar", ["crate", "foo"], false, None)`
/// - `Type::method()` -> `("method", ["Type"], false, None)`
/// - `obj.method()` -> `("method", [], true, Some("obj"))`
/// - `self.a.run()` -> `("run", [], true, Some("self.a"))`
/// - `foo::<T>()` -> `("foo", [], false, None)`
/// - `println!()` -> `None` (macros are never call_expression callees here)
pub(super) fn parse_callee(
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
                        .and_then(|node| normalize_type_text(node_text(node, bytes)))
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
        .split([':', '.'])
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

mod bindings;
mod collector;
/// Reduce a type expression to its head name, preserving concrete generic args.
/// Strip leading `&`, lifetimes (`'a`), and `mut`/`const`/`unsafe` qualifiers
/// from a Rust type expression. Returns `None` for opaque `dyn`/`impl` heads.
mod reach;
mod types;

use bindings::*;
use collector::*;
use types::*;

pub(super) fn ident_text(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let text = node_text(node, bytes).trim();
    if text.is_empty() {
        return None;
    }
    Some(text.strip_prefix("r#").unwrap_or(text).to_string())
}

/// Append the segments of a `_path` node (`identifier`, `scoped_identifier`,
/// `crate`, `super`, `self`). Path markers are kept: `lore scan` resolves them
/// through suffix keys, exactly as it does for qualified calls.
pub(super) fn path_segments(node: Node<'_>, bytes: &[u8], out: &mut Vec<String>) {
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
pub(super) fn collect_use_clause(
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
pub(super) fn parse_use_decls(
    node: Node<'_>,
    bytes: &[u8],
    module_path: &[String],
) -> Vec<UseDecl> {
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
pub(super) fn impl_counter_key(ty: &str, tr: Option<&str>, mod_path: &[String]) -> String {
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
pub(super) fn count_impl_headers(root: Node<'_>, bytes: &[u8]) -> HashMap<String, usize> {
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

pub(super) fn with_scope_suffix(base: String, suffix: &str) -> String {
    if base.is_empty() {
        suffix.to_string()
    } else {
        format!("{base}{suffix}")
    }
}

// -- small, testable helpers -------------------------------------------------

/// Source slice for a node; empty on invalid UTF-8 ranges (never panics).
pub(super) fn node_text<'b>(node: Node<'_>, bytes: &'b [u8]) -> &'b str {
    node.utf8_text(bytes).unwrap_or("")
}

/// Lossy view of the whole file (File-unit content is always valid UTF-8
/// here because `parse` already rejected non-UTF-8 `&str` input upstream).
pub(super) fn str_of(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or("")
}

/// Display name of the file itself: text after the last `/`.
pub(super) fn file_name_of(file_path: &str) -> String {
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
pub(super) fn opt_mod_scope(mod_path: &[String]) -> Option<String> {
    if mod_path.is_empty() {
        None
    } else {
        Some(mod_path.join("::"))
    }
}

pub(super) fn prefix_mod_path(mod_path: &[String], base: &str) -> String {
    match opt_mod_scope(mod_path) {
        Some(prefix) => format!("{prefix}::{base}"),
        None => base.to_string(),
    }
}

/// Declared name of an item via the `name` field, falling back to the
/// first identifier-like named child (partial-tree tolerance).
pub(super) fn item_name(node: Node<'_>, bytes: &[u8]) -> Option<String> {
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
pub(super) fn find_body(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    let found = node
        .named_children(&mut cursor)
        .find(|c| c.kind() == "declaration_list");
    found
}

/// Parse `impl â€¦` headers without name resolution:
/// returns `(self_type, Option<trait>)`, whitespace-normalized.
/// `None` when no type child exists (broken partial tree).
/// Narrow, syntax-proven generic trait impl: `impl<T> Trait for Wrap<T>` with
/// no bounds, no where clause, and simple written generic args. Only these are
/// emitted; bounded/where/blanket/nested forms stay conservative (no impl unit,
/// no methods, no edges). This is a proof gate, not type inference.
pub(super) fn is_narrow_generic_trait_impl(node: Node<'_>, bytes: &[u8]) -> bool {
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

pub(super) fn parse_impl_header(
    node: Node<'_>,
    bytes: &[u8],
) -> Option<(String, Option<String>, bool, bool)> {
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
pub(super) fn attach_doc(unit: &mut SemanticUnit, doc: &str) {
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
pub(super) fn leading_doc(node: Node<'_>, bytes: &[u8]) -> Option<String> {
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
pub(super) fn file_inner_doc(root: Node<'_>, bytes: &[u8]) -> Option<String> {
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

/// `/// text` -> `Some("text")`. `////â€¦` is a plain comment -> `None`.
pub(super) fn strip_line_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("///")?;
    if rest.starts_with('/') {
        return None;
    }
    Some(rest.strip_prefix(' ').unwrap_or(rest).to_string())
}

/// `/** text */` -> `Some("text")`, unwrapping per-line `*` prefixes.
pub(super) fn strip_block_doc(comment: &str) -> Option<String> {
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

/// `//! text` -> `Some("text")`. `//!!â€¦` is a plain comment -> `None`.
pub(super) fn strip_inner_line_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("//!")?;
    if rest.starts_with('!') || rest.starts_with('/') {
        return None;
    }
    Some(rest.strip_prefix(' ').unwrap_or(rest).to_string())
}

/// `/*! text */` -> `Some("text")`.
pub(super) fn strip_inner_block_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("/*!")?;
    if rest.starts_with('*') || rest.starts_with('!') {
        return None;
    }
    let inner = rest.strip_suffix("*/").unwrap_or(rest);
    Some(inner.trim().to_string())
}

#[cfg(test)]
#[path = "../rust_tests.rs"]
mod tests;

/// Caller, call start byte, and the std macro names around the call.
type StdMacroCall = (UnitId, usize, Vec<String>);

/// `macro_rules!` names of the file, and the std macros around each call that
/// was read from std macro arguments. Calls under a std macro name that this
/// file imports with `use` are removed here: the name may denote another macro.
fn std_macro_facts(
    root: tree_sitter::Node<'_>,
    bytes: &[u8],
    result: &mut ParseResult,
) -> (Vec<String>, Vec<StdMacroCall>) {
    let mut macro_rules = Vec::new();
    let mut ranges: Vec<(usize, usize, Vec<String>)> = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node.kind() {
            "macro_definition" => {
                if let Some(name) = node.child_by_field_name("name") {
                    macro_rules.push(node_text(name, bytes).to_string());
                }
            }
            "macro_invocation" => {
                if let Some(name) = bindings::std_macro_name(node, bytes) {
                    let text = String::from_utf8_lossy(&bytes[node.byte_range()]);
                    let mut names = vec![name];
                    for inner in bindings::STD_EXPRESSION_MACROS {
                        if text.contains(&format!("{inner}!")) && !names.iter().any(|n| n == inner)
                        {
                            names.push((*inner).to_string());
                        }
                    }
                    ranges.push((node.start_byte(), node.end_byte(), names));
                }
                continue;
            }
            _ => {}
        }
        let mut cursor = node.walk();
        stack.extend(node.named_children(&mut cursor));
    }
    let imported: std::collections::HashSet<&str> = result
        .use_decls
        .iter()
        .map(|decl| decl.alias.as_str())
        .chain(
            result
                .local_use_decls
                .iter()
                .map(|(_, decl, _)| decl.alias.as_str()),
        )
        .collect();
    let mut origins = Vec::new();
    let mut shadowed_spans = std::collections::HashSet::new();
    for call in &result.unresolved_calls {
        let Some((call_start, _)) = call.source_span else {
            continue;
        };
        for (start, end, names) in &ranges {
            if call_start > *start && call_start < *end {
                if names.iter().any(|n| imported.contains(n.as_str())) {
                    shadowed_spans.insert((call.caller_id.clone(), call_start));
                } else {
                    origins.push((call.caller_id.clone(), call_start, names.clone()));
                }
            }
        }
    }
    if !shadowed_spans.is_empty() {
        result.unresolved_calls.retain(|call| {
            call.source_span
                .is_none_or(|(s, _)| !shadowed_spans.contains(&(call.caller_id.clone(), s)))
        });
    }
    (macro_rules, origins)
}
