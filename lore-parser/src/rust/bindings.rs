use super::*;

pub(super) fn binding_from_constructor(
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
    let mut smart_ptr_inner: Option<String> = None;
    if value.kind() == "call_expression" {
        let function = value.child_by_field_name("function")?;
        path_segments(function, bytes, &mut segments);
        if segments.len() < 2 || !is_proven_constructor_method(segments.last()?.as_str()) {
            return None;
        }
        let ctor_method = segments.pop()?;
        if ctor_method == "new"
            && segments
                .last()
                .is_some_and(|w| matches!(w.as_str(), "Box" | "Arc" | "Rc"))
        {
            if let Some(args) = value.child_by_field_name("arguments") {
                let mut cursor = args.walk();
                let named_args: Vec<Node<'_>> = args.named_children(&mut cursor).collect();
                if named_args.len() == 1 {
                    if let Some(inner) = literal_element_type(named_args[0], bytes) {
                        smart_ptr_inner = Some(inner);
                    }
                }
            }
        }
    } else if value.kind() == "struct_expression" {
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
        let ty = path.last()?;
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
    let type_name = if let Some(inner) = smart_ptr_inner {
        format!("{type_name}<{inner}>")
    } else {
        type_name
    };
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
pub(super) fn binding_from_generic_turbofish_constructor(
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

pub(super) fn binding_from_typed_container_constructor(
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
        .unwrap_or(ftxt)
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

/// The receiver of `recv.unwrap()` / `recv.expect(..)`, when `node` is such a call.
fn unwrap_call_receiver<'a>(node: Node<'a>, bytes: &[u8]) -> Option<Node<'a>> {
    if node.kind() != "call_expression" {
        return None;
    }
    let function = node.child_by_field_name("function")?;
    if function.kind() != "field_expression" {
        return None;
    }
    let method = ident_text(function.child_by_field_name("field")?, bytes)?;
    if method == "unwrap" || method == "expect" {
        function.child_by_field_name("value")
    } else {
        None
    }
}

/// Record `let x = helper()` or `let x = recv.method()` or `let x = recv.method()` so `lore scan` can
/// attach an explicit written return type conservatively. Qualified non-field
/// paths (e.g. `Type::new()`) are handled as constructors elsewhere; field
/// calls and bare calls can become return bindings.
pub(super) fn binding_from_return_call(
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
    // `?`, `.unwrap()` and `.expect(..)` on the call result each yield the
    // wrapped `T` of a written `Option<T>` / `Result<T, E>` return type
    // (`unwrap`/`expect` are inherent methods, so no trait can replace them).
    // Exactly one unwrap step is accepted.
    if value.kind() == "try_expression" {
        proven_try_unwrap = true;
        value = value.named_child(0)?;
    } else if let Some(inner) = unwrap_call_receiver(value, bytes) {
        proven_try_unwrap = true;
        value = inner;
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
pub(super) fn binding_from_alias(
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
    // `let r = &b;` / `let r = &mut b;` — reference expression over a simple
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
pub(super) fn wrapper_pattern_names(node: Node<'_>, bytes: &[u8]) -> Vec<(String, ReturnWrapper)> {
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
pub(super) fn option_source_local(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut current = node;
    if current.kind() == "reference_expression" {
        current = current.named_child(0)?;
    }
    let text = ident_text(current, bytes)?;
    is_ident(&text).then_some(text)
}

/// `self.f` for a for-loop over `self.f`, `&self.f`, `&mut self.f`,
/// `self.f.iter()` or `self.f.iter_mut()`. For a written `Vec<T>`, `[T; N]`
/// or `&[T]` field each of these yields the elements (`T`, `&T` or `&mut T`).
pub(super) fn self_field_iter_source(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let mut current = node;
    if current.kind() == "reference_expression" {
        current = current.child_by_field_name("value")?;
    } else if current.kind() == "call_expression" {
        let function = current.child_by_field_name("function")?;
        let args = current.child_by_field_name("arguments")?;
        if function.kind() != "field_expression" || args.named_child_count() != 0 {
            return None;
        }
        let method = ident_text(function.child_by_field_name("field")?, bytes)?;
        if method != "iter" && method != "iter_mut" {
            return None;
        }
        current = function.child_by_field_name("value")?;
    }
    if current.kind() != "field_expression" {
        return None;
    }
    let base = current.child_by_field_name("value")?;
    let field = ident_text(current.child_by_field_name("field")?, bytes)?;
    (base.kind() == "self" && is_ident(&field)).then(|| format!("self.{field}"))
}

/// Bind `Some(x)` / `Ok(x)` names to the local they were matched from.
/// Resolution to a type happens later and only if that local has a written
/// matching wrapper type (`Option<T>` / `Result<T, E>`).
pub(super) fn push_wrapper_pattern_bindings(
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
            variant: None,
            variant_index: 0,
            scope,
            decl_start: Some(pattern.start_byte()),
        });
    }
    bound
}

/// Bind the names of a `Variant(a, ref b, ..)` match-arm pattern to the field
/// slots of that variant. The scrutinee must be `self`, `*self`, `&self` or a
/// local (optionally behind `&`/`*`). Whether the variant belongs to a
/// workspace enum, and the field's type, are decided later from declarations.
pub(super) fn push_variant_pattern_bindings(
    caller: &UnitId,
    pattern: Node<'_>,
    value: Node<'_>,
    bytes: &[u8],
    scope: Option<SourceScope>,
    pattern_bindings: &mut Vec<PatternBinding>,
) -> std::collections::HashSet<String> {
    let mut bound = std::collections::HashSet::new();
    // A match arm's pattern field is a `match_pattern` wrapping the pattern
    // (and an optional guard).
    let pattern = if pattern.kind() == "match_pattern" {
        match pattern.named_child(0) {
            Some(inner) => inner,
            None => return bound,
        }
    } else {
        pattern
    };
    if pattern.kind() != "tuple_struct_pattern" {
        return bound;
    }
    let mut source_node = value;
    while matches!(
        source_node.kind(),
        "reference_expression" | "unary_expression"
    ) && source_node.named_child_count() == 1
    {
        let Some(inner) = source_node.named_child(0) else {
            return bound;
        };
        source_node = inner;
    }
    let source = match source_node.kind() {
        "self" => "self".to_string(),
        "identifier" => match ident_text(source_node, bytes) {
            Some(name) if is_ident(&name) => name,
            _ => return bound,
        },
        _ => return bound,
    };
    let Some(ty) = pattern.child_by_field_name("type") else {
        return bound;
    };
    let type_text = node_text(ty, bytes);
    let variant = type_text
        .rsplit("::")
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if !is_ident(&variant)
        || !variant.starts_with(char::is_uppercase)
        || matches!(variant.as_str(), "Some" | "Ok" | "Err")
    {
        return bound;
    }
    let mut cursor = pattern.walk();
    let mut index = 0usize;
    for inner in pattern.named_children(&mut cursor) {
        if inner.id() == ty.id() || matches!(inner.kind(), "line_comment" | "block_comment") {
            continue;
        }
        if inner.kind() == "remaining_field_pattern" {
            break;
        }
        let mut name_node = inner;
        while matches!(name_node.kind(), "ref_pattern" | "mut_pattern") {
            match name_node.named_child(0) {
                Some(next) => name_node = next,
                None => break,
            }
        }
        if name_node.kind() == "identifier" {
            if let Some(name) = ident_text(name_node, bytes) {
                if is_ident(&name) && !name.starts_with(char::is_uppercase) {
                    bound.insert(name.clone());
                    pattern_bindings.push(PatternBinding {
                        caller_id: caller.clone(),
                        name,
                        source: source.clone(),
                        wrapper: ReturnWrapper::Option,
                        variant: Some(variant.clone()),
                        variant_index: index,
                        scope,
                        decl_start: Some(pattern.start_byte()),
                    });
                }
            }
        }
        index += 1;
    }
    bound
}

/// Names introduced by a closure pattern. Type nodes are skipped so a tuple
/// annotation never contributes its element type names as local bindings.
/// Conservative pattern binding for shadowing: any identifier bound by a
/// for/if-let/while-let/match pattern is recorded as an untyped scope fact.
/// We do not infer its type; this prevents an outer same-name binding from
/// leaking into the pattern scope (false edges).
pub(super) fn push_literal_wrapper_aliases(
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

pub(super) fn push_for_iter_aliases(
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
pub(super) fn push_pattern_shadow_bindings_except(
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

pub(super) fn collect_pattern_idents(node: Node<'_>, bytes: &[u8], out: &mut Vec<String>) {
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
        if node.kind() == "tuple_struct_pattern"
            && child.kind() == "identifier"
            && node
                .child_by_field_name("type")
                .is_some_and(|t| t.id() == child.id())
        {
            continue;
        }
        collect_pattern_idents(child, bytes, out);
    }
}
/// Extract written type annotations from `closure_parameters`.
///
/// Three shapes are handled: `|x: T|`, `|(a, b): (A, B)|`, and unannotated
/// parameters (which contribute no fact). Tuple names and tuple types are
/// paired positionally; no library semantics or inference is used.
pub(super) fn collect_closure_parameters(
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
                &mut BindCtx {
                    bytes,
                    caller,
                    source: TypeSource::Parameter,
                    scope: Some(scope),
                    decl_start,
                    bindings,
                    field_types,
                },
            );
        } else if ty.kind() == "array_type"
            && matches!(pattern.kind(), "slice_pattern" | "array_pattern")
        {
            emitted_typed = push_typed_array_pattern_bindings(
                pattern,
                ty,
                &mut BindCtx {
                    bytes,
                    caller,
                    source: TypeSource::Parameter,
                    scope: Some(scope),
                    decl_start,
                    bindings,
                    field_types,
                },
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
pub(super) struct BodyCtx<'a> {
    pub(super) bytes: &'a [u8],
    pub(super) caller: &'a UnitId,
    pub(super) calls: &'a mut Vec<UnresolvedCall>,
    pub(super) uses: &'a mut Vec<(UnitId, UseDecl, Option<SourceScope>)>,
    pub(super) bindings: &'a mut Vec<LocalBinding>,
    pub(super) return_bindings: &'a mut Vec<ReturnBinding>,
    pub(super) option_types: &'a mut Vec<OptionType>,
    pub(super) pattern_bindings: &'a mut Vec<PatternBinding>,
    pub(super) field_types: &'a [FieldType],
}

/// std macros whose arguments are ordinary expressions, each evaluated when
/// the invocation is reached in every build (std documentation). Not here:
/// `matches!` (its second argument is a pattern) and `debug_assert*!` (their
/// arguments are not evaluated when debug assertions are off, as in release).
pub(super) const STD_EXPRESSION_MACROS: &[&str] = &[
    "assert",
    "assert_eq",
    "assert_ne",
    "format",
    "format_args",
    "print",
    "println",
    "eprint",
    "eprintln",
    "write",
    "writeln",
    "panic",
    "unreachable",
    "todo",
    "unimplemented",
    "vec",
    "dbg",
];

/// The std macro name of `node` (`assert!`, `std::assert!`), if any.
pub(super) fn std_macro_name(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let text = node_text(node.child_by_field_name("macro")?, bytes);
    let segments: Vec<&str> = text
        .split("::")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let (last, prefix) = segments.split_last()?;
    let prefix_ok = match prefix {
        [] => true,
        [root] => matches!(*root, "std" | "core" | "alloc"),
        _ => false,
    };
    (prefix_ok && STD_EXPRESSION_MACROS.contains(last)).then(|| (*last).to_string())
}

thread_local! {
    static MACRO_PARSER: std::cell::RefCell<Option<tree_sitter::Parser>> = {
        let mut parser = tree_sitter::Parser::new();
        let loaded = parser.set_language(&tree_sitter_rust::LANGUAGE.into()).is_ok();
        std::cell::RefCell::new(loaded.then_some(parser))
    };
}

/// Read the arguments of a std expression macro as expressions. Only the
/// token tree is parsed, as `fn f(){f<tokens>;}`; the tree is then shifted so
/// the tokens sit at their offsets in the file, and walked against the file's
/// own bytes. Anything that does not parse cleanly is skipped.
fn collect_std_macro_arguments(node: Node<'_>, scope: Option<SourceScope>, ctx: &mut BodyCtx<'_>) {
    const PREFIX: &[u8] = b"fn f(){f";
    if std_macro_name(node, ctx.bytes).is_none() {
        return;
    }
    let mut cursor = node.walk();
    let Some(tt) = node
        .named_children(&mut cursor)
        .find(|child| child.kind() == "token_tree")
    else {
        return;
    };
    let (tt_start, tt_end) = (tt.start_byte(), tt.end_byte());
    if tt_start < PREFIX.len()
        || tt_end > ctx.bytes.len()
        || !matches!(ctx.bytes[tt_start], b'(' | b'[')
    {
        return;
    }
    let mut buf = Vec::with_capacity(PREFIX.len() + (tt_end - tt_start) + 2);
    buf.extend_from_slice(PREFIX);
    buf.extend_from_slice(&ctx.bytes[tt_start..tt_end]);
    buf.extend_from_slice(b";}");
    let Some(mut tree) = MACRO_PARSER.with(|cell| {
        cell.borrow_mut()
            .as_mut()
            .and_then(|parser| parser.parse(&buf, None))
    }) else {
        return;
    };
    if tree.root_node().has_error() {
        return;
    }
    let shift = tt_start - PREFIX.len();
    tree.edit(&tree_sitter::InputEdit {
        start_byte: 0,
        old_end_byte: 0,
        new_end_byte: shift,
        start_position: tree_sitter::Point::new(0, 0),
        old_end_position: tree_sitter::Point::new(0, 0),
        new_end_position: tree_sitter::Point::new(0, shift),
    });
    let Some(mut wrapper) = tree.root_node().descendant_for_byte_range(tt_start, tt_end) else {
        return;
    };
    while !matches!(wrapper.kind(), "call_expression" | "index_expression")
        || wrapper.end_byte() < tt_end
    {
        match wrapper.parent() {
            Some(parent) => wrapper = parent,
            None => return,
        }
    }
    let arguments: Vec<Node<'_>> = match wrapper.kind() {
        "call_expression" => match wrapper.child_by_field_name("arguments") {
            Some(args) => {
                let mut c = args.walk();
                args.named_children(&mut c).collect()
            }
            None => return,
        },
        _ => {
            let mut c = wrapper.walk();
            wrapper.named_children(&mut c).skip(1).collect()
        }
    };
    for argument in arguments {
        collect_body_items(argument, scope, ctx);
    }
}

pub(super) fn collect_body_items(
    node: Node<'_>,
    scope: Option<SourceScope>,
    ctx: &mut BodyCtx<'_>,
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
                    ctx.bytes,
                    ctx.caller,
                    inner,
                    ctx.bindings,
                    ctx.option_types,
                    ctx.field_types,
                );
            }
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_body_items(child, Some(inner), ctx);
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
                collect_body_items(child, Some(inner), ctx);
            }
            return;
        }
        "call_expression" => {
            if let Some((callee_name, qualifiers, is_field_call, receiver)) =
                parse_callee(node, ctx.bytes)
            {
                let range = node.byte_range();
                ctx.calls.push(UnresolvedCall {
                    callee_name,
                    qualifiers,
                    is_field_call,
                    caller_id: ctx.caller.clone(),
                    receiver,
                    scope,
                    source_span: Some((range.start, range.end)),
                    scheduled: false,
                });
            }
        }
        "macro_invocation" => {
            collect_std_macro_arguments(node, scope, ctx);
            return;
        }
        "use_declaration" => {
            // Body-local `use` inherits the module scope of its ctx.caller at
            // resolution time. The empty module path here means "file-local to
            // that ctx.caller"; qualified resolution does not use module_path.
            ctx.uses.extend(
                parse_use_decls(node, ctx.bytes, &[])
                    .into_iter()
                    .map(|decl| (ctx.caller.clone(), decl, scope)),
            );
        }
        "function_item" | "const_item" | "static_item" => {
            // A block-level item is visible in its whole block and shadows a
            // same-named module item. It is not a unit, so a bare call to it
            // must not bind to the module-level function.
            if let Some(name) = item_name(node, ctx.bytes) {
                ctx.bindings.push(LocalBinding {
                    caller_id: ctx.caller.clone(),
                    name,
                    type_name: String::new(),
                    source: TypeSource::Annotation,
                    scope,
                    decl_start: None,
                });
            }
        }
        "let_declaration" => {
            let mut bound_name: Option<String> = None;
            let mut typed_destructure_ok = false;
            if let Some(binding) =
                binding_from_node(node, ctx.bytes, ctx.caller, TypeSource::Annotation, scope)
            {
                bound_name = Some(binding.name.clone());
                ctx.bindings.push(binding);
            } else if push_typed_pattern_bindings(
                node,
                ctx.bytes,
                ctx.caller,
                TypeSource::Annotation,
                scope,
                ctx.bindings,
                ctx.field_types,
            ) {
                typed_destructure_ok = true;
                // Explicitly typed destructuring: per-element proof ctx.bindings emitted.
                // Mark as handled so we don't add blanket conservative shadows for proven names.
                if let Some(pat) = node.child_by_field_name("pattern") {
                    let mut names = Vec::new();
                    collect_pattern_idents(pat, ctx.bytes, &mut names);
                    // keep first as representative to skip blanket shadow below
                    if let Some(n) = names.first() {
                        bound_name = Some(n.clone());
                    }
                }
            } else if let Some(binding) =
                binding_from_array_literal(node, ctx.bytes, ctx.caller, scope)
            {
                bound_name = Some(binding.name.clone());
                ctx.bindings.push(binding);
            } else if let Some(binding) =
                binding_from_vec_macro_literal(node, ctx.bytes, ctx.caller, scope)
            {
                bound_name = Some(binding.name.clone());
                ctx.bindings.push(binding);
            } else if let Some(binding) =
                binding_from_generic_turbofish_constructor(node, ctx.bytes, ctx.caller, scope)
            {
                bound_name = Some(binding.name.clone());
                ctx.bindings.push(binding);
            } else if let Some(binding) =
                binding_from_typed_container_constructor(node, ctx.bytes, ctx.caller, scope)
            {
                bound_name = Some(binding.name.clone());
                ctx.bindings.push(binding);
            } else if let Some(binding) =
                binding_from_constructor(node, ctx.bytes, ctx.caller, scope)
            {
                bound_name = Some(binding.name.clone());
                ctx.bindings.push(binding);
            } else if let Some(binding) = binding_from_alias(node, ctx.bytes, ctx.caller, scope) {
                bound_name = Some(binding.name.clone());
                ctx.bindings.push(binding);
            } else if let Some(binding) =
                binding_from_return_call(node, ctx.bytes, ctx.caller, scope)
            {
                bound_name = Some(binding.name.clone());
                ctx.return_bindings.push(binding);
            }
            if let Some(fact) = option_type_from_node(node, ctx.bytes, ctx.caller, scope) {
                ctx.option_types.push(fact);
            }
            let mut let_else_bound: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            if node.child_by_field_name("alternative").is_some() {
                if let (Some(pattern), Some(value)) = (
                    node.child_by_field_name("pattern"),
                    node.child_by_field_name("value"),
                ) {
                    let_else_bound = push_wrapper_pattern_bindings(
                        ctx.caller,
                        pattern,
                        value,
                        ctx.bytes,
                        scope,
                        ctx.pattern_bindings,
                    );
                    push_literal_wrapper_aliases(
                        ctx.caller,
                        pattern,
                        value,
                        ctx.bytes,
                        scope,
                        ctx.bindings,
                    );
                    for name in &let_else_bound {
                        ctx.bindings.push(LocalBinding {
                            caller_id: ctx.caller.clone(),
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
            // same-name ctx.bindings from leaking (false edges).
            if let Some(pattern) = node.child_by_field_name("pattern") {
                if pattern.kind() == "identifier" && bound_name.is_none() {
                    // `let helper = || {};` / `let x = 5;`: the name is bound
                    // but no type fact was written. It still shadows a
                    // same-named function or outer local.
                    if let Some(name) = ident_text(pattern, ctx.bytes) {
                        if is_ident(&name) {
                            ctx.bindings.push(LocalBinding {
                                caller_id: ctx.caller.clone(),
                                name,
                                type_name: String::new(),
                                source: TypeSource::Annotation,
                                scope,
                                decl_start: Some(node.start_byte()),
                            });
                        }
                    }
                }
                if pattern.kind() != "identifier" {
                    let mut except = let_else_bound.clone();
                    // Exclude explicitly typed/proven destructured names.
                    if typed_destructure_ok {
                        let mut v = Vec::new();
                        collect_pattern_idents(pattern, ctx.bytes, &mut v);
                        for n in &v {
                            except.insert(n.clone());
                        }
                    } else if let Some(n) = bound_name.as_ref() {
                        except.insert(n.clone());
                    }
                    push_pattern_shadow_bindings_except(
                        ctx.caller,
                        pattern,
                        ctx.bytes,
                        scope,
                        ctx.bindings,
                        &except,
                    );
                }
            }
        }
        "match_expression" => {
            // `match opt { Some(x) => ... }` where `opt` is a written local.
            // Bindings are scoped to the match arm, not the whole match.
            if let Some(scrutinee) = node.child_by_field_name("value") {
                collect_body_items(scrutinee, scope, ctx);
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
                    if let (Some(pattern), Some(scrutinee)) = (
                        arm.child_by_field_name("pattern"),
                        node.child_by_field_name("value"),
                    ) {
                        let mut bound = push_wrapper_pattern_bindings(
                            ctx.caller,
                            pattern,
                            scrutinee,
                            ctx.bytes,
                            arm_scope,
                            ctx.pattern_bindings,
                        );
                        bound.extend(push_variant_pattern_bindings(
                            ctx.caller,
                            pattern,
                            scrutinee,
                            ctx.bytes,
                            arm_scope,
                            ctx.pattern_bindings,
                        ));
                        push_literal_wrapper_aliases(
                            ctx.caller,
                            pattern,
                            scrutinee,
                            ctx.bytes,
                            arm_scope,
                            ctx.bindings,
                        );
                        push_pattern_shadow_bindings_except(
                            ctx.caller,
                            pattern,
                            ctx.bytes,
                            arm_scope,
                            ctx.bindings,
                            &bound,
                        );
                        for name in &bound {
                            ctx.bindings.push(LocalBinding {
                                caller_id: ctx.caller.clone(),
                                name: name.clone(),
                                type_name: String::new(),
                                source: TypeSource::Annotation,
                                scope: arm_scope,
                                decl_start: Some(pattern.start_byte()),
                            });
                        }
                    }
                    // Recurse into arm contents with arm scope so ctx.calls see pattern ctx.bindings.
                    let mut ac = arm.walk();
                    for child in arm.named_children(&mut ac) {
                        // pattern already handled; condition/value/body should use arm scope
                        if child.kind() == "match_pattern" {
                            continue;
                        }
                        collect_body_items(child, arm_scope, ctx);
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
                            ctx.caller,
                            pattern,
                            value,
                            ctx.bytes,
                            body_scope,
                            ctx.pattern_bindings,
                        );
                        // Provable typed wrapper binding from literal `Some(local)` / `Ok(local)`.
                        push_literal_wrapper_aliases(
                            ctx.caller,
                            pattern,
                            value,
                            ctx.bytes,
                            body_scope,
                            ctx.bindings,
                        );
                        // Conservative shadow for any remaining pattern idents.
                        push_pattern_shadow_bindings_except(
                            ctx.caller,
                            pattern,
                            ctx.bytes,
                            body_scope,
                            ctx.bindings,
                            &bound,
                        );
                        // Also shadow wrapper-bound names that may remain unresolved by OptionType facts.
                        for name in &bound {
                            ctx.bindings.push(LocalBinding {
                                caller_id: ctx.caller.clone(),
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
                let mut typed = push_for_iter_aliases(
                    ctx.caller,
                    pattern,
                    value,
                    ctx.bytes,
                    body_scope,
                    ctx.bindings,
                );
                // If iterating over a simple local or a `self` field, record a Vec
                // pattern binding; TypeEnv resolves it from a written `Vec<T>`.
                if let Some(source) = option_source_local(value, ctx.bytes)
                    .or_else(|| self_field_iter_source(value, ctx.bytes))
                {
                    let mut names = Vec::new();
                    collect_pattern_idents(pattern, ctx.bytes, &mut names);
                    if names.len() == 1 {
                        ctx.pattern_bindings.push(PatternBinding {
                            caller_id: ctx.caller.clone(),
                            name: names[0].clone(),
                            source,
                            wrapper: ReturnWrapper::Vec,
                            variant: None,
                            variant_index: 0,
                            scope: body_scope,
                            decl_start: Some(pattern.start_byte()),
                        });
                        typed.insert(names[0].clone());
                    }
                }
                push_pattern_shadow_bindings_except(
                    ctx.caller,
                    pattern,
                    ctx.bytes,
                    body_scope,
                    ctx.bindings,
                    &typed,
                );
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        collect_body_items(child, scope, ctx);
    }
}
