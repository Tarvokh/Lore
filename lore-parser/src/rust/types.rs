use super::*;

pub(super) fn strip_type_prefixes(text: &str) -> Option<&str> {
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
    Some(rest.trim())
}

/// Shared allow-list of syntax-proven Rust constructor method names.
pub(super) fn is_proven_constructor_method(name: &str) -> bool {
    matches!(name, "new" | "new_scoped" | "default")
}

/// Used only for local bindings where concrete type params are proof-relevant (D5).
pub(super) fn normalize_type_text_preserve_generics(text: &str) -> Option<String> {
    let rest = strip_type_prefixes(text)?;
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
        .split(['[', '('])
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
/// syntax-only: `&mut crate::a::Foo<Bar>` -> `Foo`, `Vec<u8>` -> `Vec`.
/// Returns `None` for shapes with no usable head (tuples, arrays, â€¦).
pub(super) fn normalize_type_text(text: &str) -> Option<String> {
    let rest = strip_type_prefixes(text)?;
    let head = rest
        .split(['<', '[', '(', ',', ')', '>', ';'])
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
pub(super) fn annotation_type_name(text: &str) -> Option<String> {
    let mut t = text.trim_start();
    while let Some(rest) = t.strip_prefix('&') {
        t = rest.trim_start();
    }
    t = t.strip_prefix("mut ").unwrap_or(t).trim_start();
    if let Some(bounds) = t.strip_prefix("dyn ").or_else(|| t.strip_prefix("impl ")) {
        return Some(trait_receiver_type(bounds, None));
    }
    // `Box<dyn Store>` / `Arc<dyn Store + Send>`: one argument, a trait
    // object. The wrapper name travels with the fact; the resolver accepts
    // it only for the standard deref-to-inner smart pointers.
    if let Some((wrapper, rest)) = t.split_once('<') {
        let wrapper = wrapper.trim();
        if let Some(inner) = rest.trim_end().strip_suffix('>') {
            if let Some(bounds) = inner.trim_start().strip_prefix("dyn ") {
                if super::is_ident(wrapper) {
                    return Some(trait_receiver_type(bounds, Some(wrapper)));
                }
            }
        }
    }
    normalize_type_text_preserve_generics(text).or_else(|| normalize_type_text(text))
}

/// Receiver type of a trait object or `impl Trait` value:
/// `__TRAIT__::Store+Send` (optionally `|Box`). It never matches a concrete
/// type; the resolver uses it only to list the trait's implementations in
/// the `reach` side table. Without a nameable bound it stays opaque.
fn trait_receiver_type(bounds: &str, wrapper: Option<&str>) -> String {
    let names = super::collector::bound_trait_names(bounds);
    if names.is_empty() {
        return "__OPAQUE__".to_string();
    }
    match wrapper {
        Some(wrapper) => format!("__TRAIT__::{}|{wrapper}", names.join("+")),
        None => format!("__TRAIT__::{}", names.join("+")),
    }
}

/// Build a `LocalBinding` from a node exposing `pattern` and `type` fields.
pub(super) fn binding_from_node(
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
    let type_name = annotation_type_name(raw_ty)?;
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
pub(super) struct BindCtx<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) caller: &'a UnitId,
    pub(super) source: TypeSource,
    pub(super) scope: Option<SourceScope>,
    pub(super) decl_start: Option<usize>,
    pub(super) bindings: &'a mut Vec<LocalBinding>,
    pub(super) field_types: &'a [FieldType],
}

pub(super) fn push_typed_pattern_bindings(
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
    let mut ctx = BindCtx {
        bytes,
        caller,
        source,
        scope,
        decl_start: Some(node.start_byte()),
        bindings,
        field_types,
    };
    match (pattern.kind(), ty.kind()) {
        ("tuple_pattern", "tuple_type") => push_typed_tuple_pattern_bindings(pattern, ty, &mut ctx),
        ("slice_pattern" | "array_pattern", "array_type") => {
            push_typed_array_pattern_bindings(pattern, ty, &mut ctx)
        }
        ("struct_pattern", _) => push_typed_struct_pattern_bindings(pattern, ty, &mut ctx),
        ("tuple_struct_pattern", _) => {
            push_typed_tuple_struct_pattern_bindings(pattern, ty, &mut ctx)
        }
        _ => false,
    }
}

pub(super) fn push_typed_tuple_pattern_bindings(
    pattern: Node<'_>,
    ty: Node<'_>,
    ctx: &mut BindCtx<'_>,
) -> bool {
    let pat_elems = tuple_pattern_elements_nodes(pattern);
    let ty_elems = tuple_type_elements_nodes(ty);
    if pat_elems.is_empty() || pat_elems.len() != ty_elems.len() {
        return false;
    }
    let mut emitted = false;
    for (p, t) in pat_elems.into_iter().zip(ty_elems) {
        let pk = p.kind();
        if pk == "_" {
            continue;
        }
        if pk == "identifier" {
            let name = ident_text(p, ctx.bytes).unwrap_or_default();
            if is_ident(&name) && name != "_" {
                if let Some(type_name) = normalize_type_text(node_text(t, ctx.bytes)) {
                    ctx.bindings.push(LocalBinding {
                        caller_id: ctx.caller.clone(),
                        name,
                        type_name,
                        source: ctx.source,
                        scope: ctx.scope,
                        decl_start: ctx.decl_start,
                    });
                    emitted = true;
                }
            }
            continue;
        }
        if matches!(pk, "mut_pattern" | "reference_pattern" | "ref_pattern") {
            let mut names = Vec::new();
            collect_pattern_idents(p, ctx.bytes, &mut names);
            if names.len() == 1 {
                if let Some(type_name) = normalize_type_text(node_text(t, ctx.bytes)) {
                    ctx.bindings.push(LocalBinding {
                        caller_id: ctx.caller.clone(),
                        name: names.remove(0),
                        type_name,
                        source: ctx.source,
                        scope: ctx.scope,
                        decl_start: ctx.decl_start,
                    });
                    emitted = true;
                }
            }
            continue;
        }
        if pk == "tuple_pattern" && t.kind() == "tuple_type" {
            if push_typed_tuple_pattern_bindings(p, t, ctx) {
                emitted = true;
            }
            continue;
        }
        // Unknown/nested non-tuple shapes in typed tuple: conservative, no binding.
    }
    emitted
}

pub(super) fn tuple_pattern_elements_nodes(pattern: Node<'_>) -> Vec<Node<'_>> {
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

pub(super) fn tuple_type_elements_nodes(ty: Node<'_>) -> Vec<Node<'_>> {
    let mut out = Vec::new();
    let mut cursor = ty.walk();
    for child in ty.named_children(&mut cursor) {
        out.push(child);
    }
    out
}

pub(super) fn array_element_type(type_text: &str) -> Option<String> {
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

pub(super) fn pattern_has_rest(node: Node<'_>) -> bool {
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

pub(super) fn push_typed_pattern_bindings_for_param(
    pattern: Node<'_>,
    ty: Node<'_>,
    ctx: &mut BindCtx<'_>,
) -> bool {
    match (pattern.kind(), ty.kind()) {
        ("tuple_pattern", "tuple_type") => push_typed_tuple_pattern_bindings(pattern, ty, ctx),
        ("slice_pattern" | "array_pattern", "array_type") => {
            push_typed_array_pattern_bindings(pattern, ty, ctx)
        }
        ("struct_pattern", _) => push_typed_struct_pattern_bindings(pattern, ty, ctx),
        ("tuple_struct_pattern", _) => push_typed_tuple_struct_pattern_bindings(pattern, ty, ctx),
        _ => false,
    }
}

pub(super) fn push_typed_array_pattern_bindings(
    pattern: Node<'_>,
    ty: Node<'_>,
    ctx: &mut BindCtx<'_>,
) -> bool {
    let type_text = node_text(ty, ctx.bytes);
    let Some(elem_type) = array_element_type(type_text) else {
        return false;
    };
    if pattern_has_rest(pattern) {
        return false;
    }
    let mut names = Vec::new();
    collect_pattern_idents(pattern, ctx.bytes, &mut names);
    if names.is_empty() {
        return false;
    }
    for name in names {
        ctx.bindings.push(LocalBinding {
            caller_id: ctx.caller.clone(),
            name,
            type_name: elem_type.clone(),
            source: ctx.source,
            scope: ctx.scope,
            decl_start: ctx.decl_start,
        });
    }
    true
}

pub(super) fn struct_field_type(
    field_types: &[FieldType],
    owner: &str,
    field: &str,
) -> Option<String> {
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

pub(super) fn push_typed_struct_pattern_bindings(
    pattern: Node<'_>,
    ty: Node<'_>,
    ctx: &mut BindCtx<'_>,
) -> bool {
    let Some(owner) = normalize_type_text(node_text(ty, ctx.bytes)) else {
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
                let Some(field) = ident_text(name_node, ctx.bytes) else {
                    return false;
                };
                if !is_ident(&field) {
                    return false;
                }
                let Some(field_ty) = struct_field_type(ctx.field_types, &owner, &field) else {
                    return false;
                };
                if let Some(inner_pat) = child.child_by_field_name("pattern") {
                    match inner_pat.kind() {
                        "identifier" | "mut_pattern" | "reference_pattern" | "ref_pattern" => {
                            let mut names = Vec::new();
                            collect_pattern_idents(inner_pat, ctx.bytes, &mut names);
                            if names.len() != 1 {
                                return false;
                            }
                            ctx.bindings.push(LocalBinding {
                                caller_id: ctx.caller.clone(),
                                name: names.remove(0),
                                type_name: field_ty,
                                source: ctx.source,
                                scope: ctx.scope,
                                decl_start: ctx.decl_start,
                            });
                            emitted_any = true;
                        }
                        _ => return false,
                    }
                } else {
                    ctx.bindings.push(LocalBinding {
                        caller_id: ctx.caller.clone(),
                        name: field,
                        type_name: field_ty,
                        source: ctx.source,
                        scope: ctx.scope,
                        decl_start: ctx.decl_start,
                    });
                    emitted_any = true;
                }
            }
            "shorthand_field_identifier" => {
                let Some(name) = ident_text(child, ctx.bytes) else {
                    return false;
                };
                if !is_ident(&name) {
                    return false;
                }
                let Some(field_ty) = struct_field_type(ctx.field_types, &owner, &name) else {
                    return false;
                };
                ctx.bindings.push(LocalBinding {
                    caller_id: ctx.caller.clone(),
                    name,
                    type_name: field_ty,
                    source: ctx.source,
                    scope: ctx.scope,
                    decl_start: ctx.decl_start,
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

pub(super) fn push_typed_tuple_struct_pattern_bindings(
    pattern: Node<'_>,
    ty: Node<'_>,
    ctx: &mut BindCtx<'_>,
) -> bool {
    let Some(owner) = normalize_type_text(node_text(ty, ctx.bytes)) else {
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
            let t = node_text(child, ctx.bytes);
            if t == owner {
                continue;
            }
        }
        let field = idx.to_string();
        idx += 1;
        if kind == "_" {
            continue;
        }
        let Some(field_ty) = struct_field_type(ctx.field_types, &owner, &field) else {
            return false;
        };
        match kind {
            "identifier" => {
                let name = ident_text(child, ctx.bytes).unwrap_or_default();
                if !is_ident(&name) || name == "_" {
                    continue;
                }
                ctx.bindings.push(LocalBinding {
                    caller_id: ctx.caller.clone(),
                    name,
                    type_name: field_ty,
                    source: ctx.source,
                    scope: ctx.scope,
                    decl_start: ctx.decl_start,
                });
                emitted_any = true;
            }
            "mut_pattern" | "reference_pattern" | "ref_pattern" => {
                let mut names = Vec::new();
                collect_pattern_idents(child, ctx.bytes, &mut names);
                if names.len() != 1 {
                    return false;
                }
                ctx.bindings.push(LocalBinding {
                    caller_id: ctx.caller.clone(),
                    name: names.remove(0),
                    type_name: field_ty,
                    source: ctx.source,
                    scope: ctx.scope,
                    decl_start: ctx.decl_start,
                });
                emitted_any = true;
            }
            _ => return false,
        }
    }
    emitted_any
}

/// Reduce a *written* return type to a head type plus wrapper. `Result<T, E>`
/// and `Option<T>` keep their inner `T` because it is literally written, but
/// the wrapper is preserved: callers must not treat `T` as the binding type
/// unless unwrapping is proven by syntax (`?`, `Some(x)`, `Ok(x)`).
pub(super) fn written_return_type(text: &str) -> Option<(String, Option<ReturnWrapper>)> {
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
pub(super) fn option_inner_type(text: &str) -> Option<String> {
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

pub(super) fn vec_inner_type(text: &str) -> Option<String> {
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
pub(super) fn option_type_from_node(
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
    let (inner, wrapper) = if let Some(inner) = option_inner_type(type_text) {
        (inner, ReturnWrapper::Option)
    } else if let Some((inner, Some(wrapper))) = written_return_type(type_text) {
        if matches!(wrapper, ReturnWrapper::Option | ReturnWrapper::Result) {
            (inner, wrapper)
        } else {
            return None;
        }
    } else {
        let inner = vec_inner_type(type_text)?;
        (inner, ReturnWrapper::Vec)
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
pub(super) fn binding_from_array_literal(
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
        let t = literal_element_type(child, bytes)?;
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
pub(super) fn binding_from_vec_macro_literal(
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

pub(super) fn top_level_semicolon(s: &str) -> Option<usize> {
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

pub(super) fn split_top_level_commas(s: &str) -> Vec<&str> {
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

pub(super) fn proven_type_from_literal_text(expr: &str) -> Option<String> {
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
        if !is_proven_constructor_method(method) {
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
pub(super) fn literal_element_type(node: Node<'_>, bytes: &[u8]) -> Option<String> {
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
                if segments.len() >= 2 && is_proven_constructor_method(segments.last()?.as_str()) {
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
                    return literal_element_type(inner, bytes);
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
