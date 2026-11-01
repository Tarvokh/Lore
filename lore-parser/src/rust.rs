//! Rust backend for [`crate::Parser`], built on tree-sitter.
//!
//! MVP scope (deliberate):
//! - unit kinds: File, Module, Function, Method, Struct, Enum, Trait, Impl.
//! - edges: `Contains` only.
//! - doc comments (`///`, `/** */`, file-level `//!`) become
//!   [`lore_ir::Reason::from_comment`] on the matching unit.
//! - everything else (macros, consts, Calls/Uses/Imports, name resolution)
//!   is skipped, not approximated.
//!
//! Partial trees (`root.has_error()`) are still walked: whatever valid
//! item nodes exist are extracted, the rest is ignored, and this module
//! never panics on parser output.

use std::cell::RefCell;
use std::collections::HashMap;

use lore_ir::{Edge, EdgeKind, Language, Reason, SemanticUnit, UnitId, UnitKind};
use tree_sitter::{Node, Parser as TsParser};

use crate::error::ParserError;
use crate::parser::{ParseResult, Parser};

/// Deterministic extractor for Rust source files.
pub struct RustParser {
    /// Reused tree-sitter parser. `RefCell` because `TsParser` is not
    /// `Sync` and `Parser::parse` takes `&self`. Single-threaded reuse.
    ts: RefCell<TsParser>,
}

impl RustParser {
    /// Build a parser. The tree-sitter parser is created once and reused
    /// across all `parse()` calls on this instance.
    #[must_use]
    pub fn new() -> Self {
        let mut ts = TsParser::new();
        ts.set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("failed to load Rust grammar");
        Self {
            ts: RefCell::new(ts),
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
        let tree = self
            .ts
            .borrow_mut()
            .parse(source, None)
            .ok_or_else(|| {
                ParserError::ParseFailed(format!("tree-sitter returned no tree for {file_path}"))
            })?;

        let partial = tree.root_node().has_error();
        let mut cx = Collector::new(file_path, source);
        cx.collect(tree.root_node())?;
        let (units, edges, unsafe_count) = cx.finish();
        let mut result = ParseResult::new(units, edges);
        result.partial = partial;
        result.unsafe_count = unsafe_count;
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

/// Logical context that turns a `function_item` into a Method.
#[derive(Debug, Clone)]
enum Enclosing {
    /// `impl Bar` — methods scoped to `"Bar"`.
    Inherent { ty: String },
    /// `impl Trait for Bar` — methods scoped to `"Bar::Trait"`.
    TraitImpl { ty: String, tr: String },
    /// `trait Trait` — methods scoped to `"Trait"`.
    TraitDef { name: String },
}

impl Enclosing {
    /// Scope string for methods, prefixed with the module path when nested.
    fn method_scope(&self, mod_path: &[String]) -> String {
        let base = match self {
            Self::Inherent { ty } => ty.clone(),
            Self::TraitImpl { ty, tr } => format!("{ty}::{tr}"),
            Self::TraitDef { name } => name.clone(),
        };
        prefix_mod_path(mod_path, &base)
    }
}

/// Accumulates units plus `(parent, child)` containment links during the walk.
struct Collector<'a> {
    file_path: &'a str,
    bytes: &'a [u8],
    units: Vec<SemanticUnit>,
    links: Vec<(UnitId, UnitId, EdgeKind)>,
    /// Occurrence counters so repeated `impl Foo` blocks stay distinct
    /// without line numbers: first keeps the base scope, later ones get
    /// a stable `#2`, `#3`, … suffix in source order.
    impl_occurrences: HashMap<String, usize>,
    /// Local type registry: type name -> UnitId. Registered for
    /// Struct, Enum, and Trait only (not File, Module, Function,
    /// Method, Impl, or tests modules). Used for Implements edges.
    type_registry: HashMap<String, UnitId>,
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
            impl_occurrences: HashMap::new(),
            type_registry: HashMap::new(),
            unsafe_count: 0,
        }
    }

    fn collect(&mut self, root: Node<'_>) -> Result<(), ParserError> {
        debug_assert_eq!(root.kind(), "source_file");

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
        let file_id = file_unit.id.clone();
        self.units.push(file_unit);

        // 2. Top-level items, in source order.
        self.walk_item_list(root, &file_id, &Vec::new(), None)?;
        Ok(())
    }

    fn finish(self) -> (Vec<SemanticUnit>, Vec<Edge>, u32) {
        let edges = self
            .links
            .into_iter()
            .map(|(from, to, kind)| Edge::new(from, to, kind))
            .collect();
        (self.units, edges, self.unsafe_count)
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
            "function_item" => self.emit_function(node, parent_id, mod_path, enclosing),
            "struct_item" => {
                self.emit_simple_item(node, UnitKind::Struct, parent_id, mod_path)
            }
            "enum_item" => self.emit_simple_item(node, UnitKind::Enum, parent_id, mod_path),
            "trait_item" => self.emit_trait(node, parent_id, mod_path),
            "impl_item" => self.emit_impl(node, parent_id, mod_path),
            "mod_item" => self.emit_module(node, parent_id, mod_path),
            // MVP skip: const/static/use/extern/macro/type-alias, comments,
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
        let (kind, scope) = match enclosing {
            Some(enc) => (UnitKind::Method, Some(enc.method_scope(mod_path))),
            None => (UnitKind::Function, opt_mod_scope(mod_path)),
        };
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
        self.links.push((parent_id.clone(), unit.id.clone(), EdgeKind::Contains));
        self.units.push(unit);
        Ok(())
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
        let mut unit = SemanticUnit::new_scoped(
            kind,
            self.file_path,
            name.clone(),
            node_text(node, self.bytes),
            opt_mod_scope(mod_path).as_deref(),
        )?;
        unit.set_language(Language::Rust);
        if let Some(doc) = leading_doc(node, self.bytes) {
            attach_doc(&mut unit, &doc);
        }
        let unit_id = unit.id.clone();
        self.links.push((parent_id.clone(), unit_id.clone(), EdgeKind::Contains));
        self.units.push(unit);
        if matches!(kind, UnitKind::Struct | UnitKind::Enum) {
            self.type_registry.insert(name, unit_id);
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
        let mut unit = SemanticUnit::new_scoped(
            UnitKind::Trait,
            self.file_path,
            name.clone(),
            node_text(node, self.bytes),
            opt_mod_scope(mod_path).as_deref(),
        )?;
        unit.set_language(Language::Rust);
        if let Some(doc) = leading_doc(node, self.bytes) {
            attach_doc(&mut unit, &doc);
        }
        let trait_id = unit.id.clone();
        self.links.push((parent_id.clone(), trait_id.clone(), EdgeKind::Contains));
        self.units.push(unit);
        self.type_registry.insert(name.clone(), trait_id.clone());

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
        let Some((ty, tr)) = parse_impl_header(node, self.bytes) else {
            return Ok(()); // unparseable header in a partial tree: skip
        };

        // Count unsafe: if the impl node has a direct `unsafe` child,
        // count it once (do not also count the body).
        if has_unsafe_direct_child(node) {
            self.unsafe_count += 1;
        }

        // Base scope: trait name for `impl Trait for Ty`, module path
        // (or nothing) for inherent impls. Duplicates get `#n` suffixes.
        let mod_prefix = mod_path.join("::");
        let (base_scope, counter_key) = match &tr {
            Some(tr) => {
                let base = if mod_prefix.is_empty() {
                    tr.clone()
                } else {
                    format!("{mod_prefix}::{tr}")
                };
                (base.clone(), format!("impl::{mod_prefix}::{ty}::{tr}"))
            }
            None => (
                mod_prefix.clone(),
                format!("impl::{mod_prefix}::{ty}"),
            ),
        };
        let scope = self.dedup_impl_scope(&counter_key, base_scope);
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
        let impl_id = unit.id.clone();
        self.links.push((parent_id.clone(), impl_id.clone(), EdgeKind::Contains));
        self.units.push(unit);

        // Implements edge: only inherent-trait form `impl Trait for Type`.
        // Both Type and Trait must exist in the local type registry
        // (same file). No ghost units.
        if let Some(tr) = &tr {
            if let Some(ty_id) = self.type_registry.get(ty.as_str()).cloned() {
                if let Some(tr_id) = self.type_registry.get(tr.as_str()).cloned() {
                    self.links.push((ty_id, tr_id, EdgeKind::Implements));
                }
            }
        }

        if let Some(body) = find_body(node) {
            let enc = match tr {
                Some(tr) => Enclosing::TraitImpl { ty, tr },
                None => Enclosing::Inherent { ty },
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
        let mut unit = SemanticUnit::new_scoped(
            UnitKind::Module,
            self.file_path,
            name.clone(),
            node_text(node, self.bytes),
            opt_mod_scope(mod_path).as_deref(),
        )?;
        unit.set_language(Language::Rust);
        if let Some(doc) = leading_doc(node, self.bytes) {
            attach_doc(&mut unit, &doc);
        }
        let mod_id = unit.id.clone();
        self.links.push((parent_id.clone(), mod_id.clone(), EdgeKind::Contains));
        self.units.push(unit);

        // Recurse into inline `mod name { … }` with an extended module path.
        // `mod name;` (no body) simply has no children to walk.
        if let Some(body) = find_body(node) {
            let mut child_path = mod_path.to_vec();
            child_path.push(name);
            self.walk_item_list(body, &mod_id, &child_path, None)?;
        }
        Ok(())
    }

    /// Stable disambiguation for repeated identical impl headers.
    fn dedup_impl_scope(&mut self, key: &str, base: String) -> String {
        let n = self.impl_occurrences.entry(key.to_string()).or_insert(0);
        *n += 1;
        if *n == 1 {
            base
        } else if base.is_empty() {
            format!("#{}", *n)
        } else {
            format!("{base}#{}", *n)
        }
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
                return Some(text.to_string());
            }
        }
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "identifier" | "type_identifier" => {
                if let Ok(text) = child.utf8_text(bytes) {
                    return Some(text.to_string());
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

/// Parse `impl …` headers without name resolution:
/// returns `(self_type, Option<trait>)`, whitespace-normalized.
/// `None` when no type child exists (broken partial tree).
fn parse_impl_header(node: Node<'_>, bytes: &[u8]) -> Option<(String, Option<String>)> {
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.children(&mut cursor).collect();
    let mut has_for = false;
    let mut types: Vec<String> = Vec::new();
    for child in children {
        if !child.is_named() {
            if child.kind() == "for" {
                has_for = true;
            }
            continue;
        }
        match child.kind() {
            // Grammar noise that is never the target type.
            "attribute_item" | "type_parameters" | "where_clause" | "declaration_list"
            | "block" | "lifetime" | "line_comment" | "block_comment" => {}
            _ => {
                if let Ok(text) = child.utf8_text(bytes) {
                    let normalized: String =
                        text.split_whitespace().collect::<Vec<_>>().join(" ");
                    if !normalized.is_empty() {
                        types.push(normalized);
                    }
                }
            }
        }
    }
    let ty = types.pop()?;
    let tr = if has_for { types.pop() } else { None };
    Some((ty, tr))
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

/// `///` / `/** */` docs directly above an item, skipping over `#[…]`
/// attributes. Stops at any other node so unrelated comments above a
/// blank line or another item are never misattributed.
fn leading_doc(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut current = node.prev_named_sibling();
    while let Some(sib) = current {
        match sib.kind() {
            "line_comment" => {
                if let Ok(text) = sib.utf8_text(bytes) {
                    if let Some(doc) = strip_line_doc(text) {
                        lines.push(doc);
                    }
                    // Plain `//` comments are skipped, not collected.
                }
                current = sib.prev_named_sibling();
            }
            "block_comment" => {
                if let Ok(text) = sib.utf8_text(bytes) {
                    if let Some(doc) = strip_block_doc(text) {
                        lines.push(doc);
                    }
                }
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
            "attribute_item" => {} // `#![…]` may sit among inner docs: allow
            _ => break,           // first real item ends the header region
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

/// `/// text` → `Some("text")`. `////…` is a plain comment → `None`.
fn strip_line_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("///")?;
    if rest.starts_with('/') {
        return None;
    }
    Some(rest.strip_prefix(' ').unwrap_or(rest).to_string())
}

/// `/** text */` → `Some("text")`, unwrapping per-line `*` prefixes.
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

/// `//! text` → `Some("text")`. `//!!…` is a plain comment → `None`.
fn strip_inner_line_doc(comment: &str) -> Option<String> {
    let trimmed = comment.trim();
    let rest = trimmed.strip_prefix("//!")?;
    if rest.starts_with('!') || rest.starts_with('/') {
        return None;
    }
    Some(rest.strip_prefix(' ').unwrap_or(rest).to_string())
}

/// `/*! text */` → `Some("text")`.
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
        RustParser::new().parse(PATH, src).expect("test source must parse")
    }

    fn find<'r>(result: &'r ParseResult, name: &str) -> &'r SemanticUnit {
        result
            .units
            .iter()
            .find(|u| u.name == name)
            .unwrap_or_else(|| panic!("unit {name:?} not found"))
    }

    fn has_contains(result: &ParseResult, from: &UnitId, to: &UnitId) -> bool {
        result.edges.iter().any(|e| {
            e.kind == EdgeKind::Contains && &e.from == from && &e.to == to
        })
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
        let result = parse(
            "struct Bar;\n\nimpl Bar {\n    /// Does the thing.\n    fn foo(&self) {}\n}\n",
        );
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
            UnitId::from_stable_parts_scoped(
                UnitKind::Method,
                PATH,
                "fmt",
                Some("Bar::std::fmt::Display")
            )
        );
    }

    #[test]
    fn same_input_always_gives_same_ids_and_edges() {
        let src = "//! Crate docs.\n\n/// A number holder.\nstruct Holder {\n    value: i32,\n}\n\nimpl Holder {\n    fn get(&self) -> i32 {\n        self.value\n    }\n}\n";
        let first = parse(src);
        let second = parse(src);
        let ids = |r: &ParseResult| {
            r.units.iter().map(|u| u.id.to_string()).collect::<Vec<_>>()
        };
        let edges = |r: &ParseResult| {
            r.edges
                .iter()
                .map(|e| (e.from.as_str().to_string(), e.to.as_str().to_string(), e.kind))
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
        // DIRECTIVE BRAVO: verify before you "fix" — tree-sitter already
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
        assert!(result.units.iter().any(|u| u.id == impl_edge.from), "from unit must exist");
        assert!(result.units.iter().any(|u| u.id == impl_edge.to), "to unit must exist");

        // inherent impl Foo does not produce an extra Implements edge.
        let impl_edges: Vec<_> = result.edges.iter().filter(|e| e.kind == EdgeKind::Implements).collect();
        assert_eq!(impl_edges.len(), 1, "only one Implements edge (impl T for Foo)");

        // unsafe_count >= 1: unsafe fn dangerous() {}.
        assert!(result.unsafe_count >= 1, "unsafe_count should be >= 1, got {}", result.unsafe_count);

        // Determinism: parse twice, same IDs and same (from, to, kind) triples.
        let result2 = parse(src);
        assert_eq!(result.units.len(), result2.units.len());
        let triples = |r: &ParseResult| -> Vec<(String, String, EdgeKind)> {
            r.edges.iter()
                .map(|e| (e.from.as_str().to_string(), e.to.as_str().to_string(), e.kind))
                .collect()
        };
        assert_eq!(triples(&result), triples(&result2));
    }
}
