//! Path references that are not calls.
//!
//! A `Calls` edge needs a call expression. Two other things written in a body
//! still tie it to another item:
//!
//! - a path used as a value: `let f = std::fs::remove_file;`, `map(parse)`;
//! - a path written inside a macro invocation: `vec![std::fs::read(p)]`.
//!   The macro decides what happens to its tokens, so evaluation is not
//!   proven; the mention is.
//!
//! Both are exported as [`PathReference`] records. `lore scan` resolves them
//! with the same name binding as calls and reports them in the `reach` side
//! table, never as `Calls` edges.

use std::collections::HashSet;

use lore_ir::UnitId;
use tree_sitter::Node;

use super::bindings::collect_pattern_idents;
use super::{is_ident, node_text};
use crate::parser::{PathReference, ReferenceKind, SourceScope};

/// Collect value-position path references and macro-token paths in `body`.
pub(super) fn collect_references(
    body: Node<'_>,
    bytes: &[u8],
    caller: &UnitId,
    params: Option<Node<'_>>,
    out: &mut Vec<PathReference>,
) {
    // Names bound anywhere in the function. A bare identifier with one of
    // these names is a local, not an item path. This is a per-function
    // approximation of scoping that can only drop a reference.
    let mut locals: HashSet<String> = HashSet::new();
    if let Some(params) = params {
        collect_bound_names(params, bytes, &mut locals);
    }
    collect_bound_names(body, bytes, &mut locals);
    let mut cx = Cx {
        bytes,
        caller,
        locals: &locals,
        out,
    };
    walk(body, None, &mut cx);
}

struct Cx<'a> {
    bytes: &'a [u8],
    caller: &'a UnitId,
    locals: &'a HashSet<String>,
    out: &'a mut Vec<PathReference>,
}

fn is_pattern_kind(kind: &str) -> bool {
    kind.ends_with("_pattern") || matches!(kind, "match_pattern" | "closure_parameters")
}

fn collect_bound_names(node: Node<'_>, bytes: &[u8], out: &mut HashSet<String>) {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if is_pattern_kind(current.kind()) || current.kind() == "parameters" {
            let mut names = Vec::new();
            collect_pattern_idents(current, bytes, &mut names);
            out.extend(names);
            // Patterns nest (`Some((a, b))`); keep walking for inner ones.
        }
        if let Some(pattern) = current.child_by_field_name("pattern") {
            let mut names = Vec::new();
            collect_pattern_idents(pattern, bytes, &mut names);
            out.extend(names);
        }
        if matches!(
            current.kind(),
            "function_item" | "const_item" | "static_item"
        ) {
            if let Some(name) = current.child_by_field_name("name") {
                out.insert(node_text(name, bytes).to_string());
            }
        }
        let mut cursor = current.walk();
        for child in current.named_children(&mut cursor) {
            stack.push(child);
        }
    }
}

fn push(
    cx: &mut Cx<'_>,
    segments: &[&str],
    kind: ReferenceKind,
    scope: Option<SourceScope>,
    start: usize,
) {
    let Some((name, qualifiers)) = segments.split_last() else {
        return;
    };
    if !segments.iter().all(|s| is_ident(s)) {
        return;
    }
    let clean = |s: &str| s.strip_prefix("r#").unwrap_or(s).to_string();
    let reference = PathReference {
        caller_id: cx.caller.clone(),
        qualifiers: qualifiers.iter().map(|s| clean(s)).collect(),
        name: clean(name),
        kind,
        scope,
        start,
    };
    if !cx.out.contains(&reference) {
        cx.out.push(reference);
    }
}

fn walk(node: Node<'_>, scope: Option<SourceScope>, cx: &mut Cx<'_>) {
    let kind = node.kind();
    if is_pattern_kind(kind) || matches!(kind, "use_declaration" | "attribute_item" | "parameters")
    {
        return;
    }
    let inner_scope = match kind {
        "closure_expression" | "block" | "unsafe_block" | "async_block" => {
            let range = node.byte_range();
            Some(SourceScope {
                start: range.start,
                end: range.end,
            })
        }
        _ => scope,
    };
    match kind {
        "macro_invocation" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if child.kind() == "token_tree" {
                    macro_paths(node_text(child, cx.bytes), node.start_byte(), scope, cx);
                }
            }
            return;
        }
        "scoped_identifier" => {
            if !is_callee(node) {
                let text = node_text(node, cx.bytes);
                let segments: Vec<&str> = text.split("::").map(str::trim).collect();
                push(cx, &segments, ReferenceKind::Path, scope, node.start_byte());
            }
            return;
        }
        "identifier" => {
            let name = node_text(node, cx.bytes);
            if !is_callee(node) && is_value_position(node) && !cx.locals.contains(name) {
                push(cx, &[name], ReferenceKind::Path, scope, node.start_byte());
            }
            return;
        }
        _ => {}
    }
    let pattern = node.child_by_field_name("pattern");
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if Some(child) == pattern {
            continue;
        }
        walk(child, inner_scope, cx);
    }
}

/// `node` is the function being called (directly or under a turbofish).
fn is_callee(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        "call_expression" => parent.child_by_field_name("function") == Some(node),
        "generic_function" => is_callee(parent),
        _ => false,
    }
}

/// A bare identifier that is read as a value. Field receivers, macro names,
/// labels and struct-shorthand fields are excluded.
fn is_value_position(node: Node<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    !matches!(
        parent.kind(),
        "field_expression"
            | "macro_invocation"
            | "scoped_identifier"
            | "scoped_type_identifier"
            | "generic_function"
            | "shorthand_field_initializer"
            | "field_initializer"
            | "parameter"
            | "self_parameter"
            | "label"
            | "macro_definition"
            | "meta_item"
    ) || (parent.kind() == "field_initializer" && parent.child_by_field_name("value") == Some(node))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok<'a> {
    Ident(&'a str),
    PathSep,
    Dot,
    Bang,
    Open,
    Other,
}

/// Tokens of a macro's token tree, with literals and comments removed.
fn lex(text: &str) -> Vec<Tok<'_>> {
    let bytes = text.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
                tokens.push(Tok::Other);
            }
            b'\'' => {
                // `'a'` / `'\n'` are char literals; `'a` is a lifetime.
                if bytes.get(i + 1) == Some(&b'\\') {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\'' {
                        i += 1;
                    }
                    i += 1;
                } else if bytes.get(i + 2) == Some(&b'\'') {
                    i += 3;
                } else {
                    i += 1;
                    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                }
                tokens.push(Tok::Other);
            }
            b'r' if matches!(bytes.get(i + 1), Some(b'"' | b'#'))
                && raw_string_end(bytes, i).is_some() =>
            {
                i = raw_string_end(bytes, i).unwrap_or(bytes.len());
                tokens.push(Tok::Other);
            }
            _ if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(Tok::Ident(&text[start..i]));
            }
            b':' if bytes.get(i + 1) == Some(&b':') => {
                tokens.push(Tok::PathSep);
                i += 2;
            }
            b'.' => {
                tokens.push(Tok::Dot);
                i += 1;
            }
            b'!' => {
                tokens.push(Tok::Bang);
                i += 1;
            }
            b'(' => {
                tokens.push(Tok::Open);
                i += 1;
            }
            _ if c.is_ascii_whitespace() => i += 1,
            _ => {
                tokens.push(Tok::Other);
                i += 1;
            }
        }
    }
    tokens
}

/// End offset of a raw string starting at `start` (`r"..."`, `r#"..."#`).
fn raw_string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut hashes = 0;
    while bytes.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        let rest = &bytes[i + 1..];
        if bytes[i] == b'"' && rest.len() >= hashes && rest[..hashes].iter().all(|b| *b == b'#') {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    None
}

/// Paths written in a macro's tokens: `a::b::c` anywhere, and `name(` when it
/// is not a method call. Macro names (`inner!`) are skipped.
fn macro_paths(text: &str, start: usize, scope: Option<SourceScope>, cx: &mut Cx<'_>) {
    let tokens = lex(text);
    let mut i = 0;
    while i < tokens.len() {
        let Tok::Ident(first) = tokens[i] else {
            i += 1;
            continue;
        };
        let after_dot = i > 0 && tokens[i - 1] == Tok::Dot;
        let after_sep = i > 0 && tokens[i - 1] == Tok::PathSep;
        let mut segments = vec![first];
        let mut j = i + 1;
        while tokens.get(j) == Some(&Tok::PathSep) {
            match tokens.get(j + 1) {
                Some(Tok::Ident(next)) => {
                    segments.push(next);
                    j += 2;
                }
                _ => break,
            }
        }
        let next = tokens.get(j).copied();
        if after_dot && segments.len() == 1 && next == Some(Tok::Open) {
            push(cx, &segments, ReferenceKind::MacroMethod, scope, start);
            i = j;
            continue;
        }
        let is_macro_name = next == Some(Tok::Bang);
        if !after_dot
            && !after_sep
            && !is_macro_name
            && (segments.len() >= 2 || (next == Some(Tok::Open) && !cx.locals.contains(first)))
        {
            push(cx, &segments, ReferenceKind::MacroTokens, scope, start);
        }
        i = j.max(i + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idents(text: &str) -> Vec<String> {
        lex(text)
            .into_iter()
            .filter_map(|t| match t {
                Tok::Ident(s) => Some(s.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn lexer_skips_literals_comments_and_lifetimes() {
        assert_eq!(
            idents(r#"("std::fs::read {}", x, 'a', r"y::z", /* q::w */ k)"#),
            vec!["x", "k"]
        );
        assert_eq!(idents("(&'a T, b)"), vec!["T", "b"]);
        assert_eq!(idents(r##"(r#"a::b"#, c)"##), vec!["c"]);
    }
}
