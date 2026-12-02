//! Pure Go frontend: source text -> Lore facts, no I/O and no type inference.
//!
//! Only syntax-written facts are exported. Dynamic constructs (interface
//! dispatch, reflection, `go`/`defer`) are left unresolved for `lore scan`,
//! which refuses them rather than inventing edges.

use lore_ir::{Edge, EdgeKind, Language, SemanticUnit, UnitId, UnitKind};
use tree_sitter::{Node, Parser as TsParser};

use crate::error::ParserError;
use crate::parser::{
    FieldType, FunctionReturn, LocalBinding, ParseResult, Parser, TypeSource, UnitScope,
    UnresolvedCall, UseDecl,
};

/// Stable language tag for evidence and GUI breadcrumbs.
const GO: &str = "go";

pub struct GoParser;

impl GoParser {
    pub fn new() -> Self {
        Self
    }
}

impl Default for GoParser {
    fn default() -> Self {
        Self::new()
    }
}

impl Parser for GoParser {
    fn language_name(&self) -> &'static str {
        GO
    }

    fn parse(&self, file_path: &str, source: &str) -> Result<ParseResult, ParserError> {
        let mut parser = TsParser::new();
        parser
            .set_language(&tree_sitter_go::LANGUAGE.into())
            .map_err(|e| ParserError::LanguageInit(e.to_string()))?;
        let tree = parser
            .parse(source, None)
            .ok_or_else(|| ParserError::LanguageInit("Go parser returned no tree".into()))?;
        let bytes = source.as_bytes();
        let root = tree.root_node();
        let partial = root.has_error();

        let mut result = ParseResult::new(Vec::new(), Vec::new());
        result.partial = partial;
        let mut decls: Vec<(UnitId, String)> = Vec::new();

        // File unit comes first for deterministic ordering.
        let file_unit = SemanticUnit::new(UnitKind::File, file_path, file_name(file_path), source)?;
        let file_id = file_unit.id.clone();
        result.units.push(file_unit);
        result.unit_scopes.push(UnitScope {
            unit_id: file_id.clone(),
            scope: String::new(),
            receiver_scope: None,
        });

        let package = package_name(root, bytes);
        result.go_package_name = package;

        for child in root.named_children(&mut root.walk()) {
            match child.kind() {
                "import_declaration" => {
                    for decl in import_decls(child, bytes) {
                        result.use_decls.push(decl);
                    }
                }
                "type_declaration" => {
                    for spec in named_kind(child, "type_spec") {
                        if let Some((name, ty)) = type_spec(spec, bytes) {
                            register(
                                &mut RegCtx {
                                    result: &mut result,
                                    decls: &mut decls,
                                    file_id: &file_id,
                                    file_path,
                                },
                                UnitKind::Struct,
                                &name,
                                &node_text(spec, bytes),
                                "",
                            )?;
                            for (field, field_ty) in ty {
                                result.field_types.push(FieldType {
                                    owner_type: name.clone(),
                                    field,
                                    type_name: field_ty,
                                    generic_param: false,
                                    generic_index: None,
                                });
                            }
                        }
                    }
                }
                "function_declaration" => {
                    if let Some((name, params, ret)) = func_sig(child, bytes, false) {
                        let id = register(
                            &mut RegCtx {
                                result: &mut result,
                                decls: &mut decls,
                                file_id: &file_id,
                                file_path,
                            },
                            UnitKind::Function,
                            &name,
                            node_text(child, bytes).as_str(),
                            "",
                        )?;
                        add_locals(&mut result, &id, &params, TypeSource::Parameter);
                        add_returns(&mut result, &id, &name, &ret, None);
                        collect_calls(&mut result, child, bytes, &id);
                    }
                }
                "method_declaration" => {
                    if let Some((name, params, ret)) = func_sig(child, bytes, true) {
                        let recv = receiver_type(child, bytes);
                        let recv_norm = recv.as_ref().map(|r| normalize_type(r));
                        let id = register(
                            &mut RegCtx {
                                result: &mut result,
                                decls: &mut decls,
                                file_id: &file_id,
                                file_path,
                            },
                            UnitKind::Method,
                            &name,
                            node_text(child, bytes).as_str(),
                            "",
                        )?;
                        if let Some(owner) = &recv_norm {
                            if let Some(s) = result.unit_scopes.iter_mut().find(|s| s.unit_id == id)
                            {
                                s.receiver_scope = Some(owner.clone());
                            }
                            result.local_bindings.push(LocalBinding {
                                caller_id: id.clone(),
                                name: receiver_name(child, bytes).unwrap_or_else(|| "r".into()),
                                type_name: owner.clone(),
                                source: TypeSource::ImplSelf,
                                scope: None,
                                decl_start: None,
                            });
                        }
                        add_locals(&mut result, &id, &params, TypeSource::Parameter);
                        add_returns(&mut result, &id, &name, &ret, recv_norm.as_deref());
                        collect_calls(&mut result, child, bytes, &id);
                    }
                }
                _ => {}
            }
        }

        for (id, _name) in decls {
            result
                .edges
                .push(Edge::new(file_id.clone(), id, EdgeKind::Contains));
        }
        Ok(result)
    }
}

fn node_text(node: Node<'_>, bytes: &[u8]) -> String {
    String::from_utf8_lossy(&bytes[node.byte_range()]).to_string()
}

fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn named_kind<'a>(node: Node<'a>, kind: &str) -> Vec<Node<'a>> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if child.kind() == kind {
            out.push(child);
        }
    }
    out
}

fn first_named<'a>(node: Node<'a>, kinds: &[&str]) -> Option<Node<'a>> {
    let mut found = None;
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if kinds.contains(&child.kind()) {
            found = Some(child);
            break;
        }
    }
    found
}

fn package_name(root: Node<'_>, bytes: &[u8]) -> Option<String> {
    let clause = named_kind(root, "package_clause").into_iter().next()?;
    let ident = first_named(clause, &["package_identifier"])?;
    ident_text(ident, bytes)
}

fn ident_text(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let text = node_text(node, bytes);
    let ident: String = text
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!ident.is_empty()).then_some(ident)
}

fn import_spec(spec: Node<'_>, bytes: &[u8]) -> Option<UseDecl> {
    let lit = first_named(spec, &["interpreted_string_literal", "raw_string_literal"])?;
    let raw = node_text(lit, bytes);
    let path = raw.trim_matches('"').trim_matches('`').to_string();
    // Dot/blank imports change scope semantics; treating them as normal package
    // aliases would be unsound. Keep them out of alias facts until modeled.
    if first_named(spec, &["dot", "blank_identifier"]).is_some() {
        return None;
    }
    let explicit_alias =
        first_named(spec, &["package_identifier"]).and_then(|n| ident_text(n, bytes));
    let alias_explicit = explicit_alias.is_some();
    let alias =
        explicit_alias.unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path).to_string());
    Some(UseDecl {
        alias,
        path: path
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        is_glob: false,
        is_pub: false,
        module_path: Vec::new(),
        alias_explicit,
    })
}

fn import_decls(node: Node<'_>, bytes: &[u8]) -> Vec<UseDecl> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        match child.kind() {
            "import_spec" => {
                if let Some(decl) = import_spec(child, bytes) {
                    out.push(decl);
                }
            }
            "import_spec_list" => {
                let mut list_cursor = child.walk();
                for spec in child.named_children(&mut list_cursor) {
                    if spec.kind() == "import_spec" {
                        if let Some(decl) = import_spec(spec, bytes) {
                            out.push(decl);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn type_spec(node: Node<'_>, bytes: &[u8]) -> Option<(String, Vec<(String, String)>)> {
    let name = first_named(node, &["type_identifier"]).and_then(|n| ident_text(n, bytes))?;
    let mut fields = Vec::new();
    if let Some(st) = first_named(node, &["struct_type"]) {
        if let Some(list) = first_named(st, &["field_declaration_list"]) {
            let field_nodes: Vec<Node<'_>> = named_kind(list, "field_declaration");
            for field in field_nodes {
                let fname =
                    first_named(field, &["field_identifier"]).and_then(|n| ident_text(n, bytes));
                let fty = first_named(
                    field,
                    &[
                        "type_identifier",
                        "qualified_type",
                        "pointer_type",
                        "slice_type",
                        "array_type",
                        "map_type",
                        "interface_type",
                    ],
                )
                .map(|n| node_text(n, bytes));
                if let (Some(f), Some(t)) = (fname, fty) {
                    fields.push((f, t));
                }
            }
        }
    }
    Some((name, fields))
}

fn params(node: Node<'_>, bytes: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cursor = node.walk();
    for decl in node.named_children(&mut cursor) {
        if decl.kind() != "parameter_declaration" {
            continue;
        }
        let names: Vec<String> = named_kind(decl, "identifier")
            .into_iter()
            .filter_map(|n| ident_text(n, bytes))
            .collect();
        let ty = first_named(
            decl,
            &[
                "type_identifier",
                "qualified_type",
                "pointer_type",
                "slice_type",
                "array_type",
                "map_type",
                "interface_type",
                "function_type",
            ],
        )
        .map(|n| node_text(n, bytes));
        if let Some(ty) = ty {
            for name in names {
                out.push((name, ty.clone()));
            }
        }
    }
    out
}

type FuncSig = (String, Vec<(String, String)>, Option<String>);

fn func_sig(node: Node<'_>, bytes: &[u8], method: bool) -> Option<FuncSig> {
    let name = if method {
        first_named(node, &["field_identifier"]).and_then(|n| ident_text(n, bytes))
    } else {
        first_named(node, &["identifier"]).and_then(|n| ident_text(n, bytes))
    }?;
    let lists = named_kind(node, "parameter_list");
    let ps = if method { lists.get(1) } else { lists.first() };
    let p = ps.map(|n| params(*n, bytes)).unwrap_or_default();
    let ret = first_named(
        node,
        &[
            "type_identifier",
            "qualified_type",
            "pointer_type",
            "slice_type",
            "map_type",
            "interface_type",
        ],
    )
    .and_then(|n| {
        // Return type is the last such node before the block.
        let end = first_named(node, &["block"])
            .map(|b| b.start_byte())
            .unwrap_or(node.end_byte());
        (n.start_byte() < end).then(|| node_text(n, bytes))
    });
    Some((name, p, ret))
}

fn receiver_type(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let list = named_kind(node, "parameter_list").into_iter().next()?;
    let decl = named_kind(list, "parameter_declaration")
        .into_iter()
        .next()?;
    first_named(decl, &["type_identifier", "pointer_type"]).map(|n| node_text(n, bytes))
}

fn receiver_name(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let list = named_kind(node, "parameter_list").into_iter().next()?;
    let decl = named_kind(list, "parameter_declaration")
        .into_iter()
        .next()?;
    named_kind(decl, "identifier")
        .into_iter()
        .next()
        .and_then(|n| ident_text(n, bytes))
}

struct RegCtx<'a> {
    result: &'a mut ParseResult,
    decls: &'a mut Vec<(UnitId, String)>,
    file_id: &'a UnitId,
    file_path: &'a str,
}

fn register(
    ctx: &mut RegCtx<'_>,
    kind: UnitKind,
    name: &str,
    source: &str,
    scope: &str,
) -> Result<UnitId, ParserError> {
    let unit = SemanticUnit::new_scoped(kind, ctx.file_path, name, source, None)?;
    let mut unit = unit;
    unit.set_language(Language::Go);
    let id = unit.id.clone();
    ctx.result.units.push(unit);
    ctx.result.unit_scopes.push(UnitScope {
        unit_id: id.clone(),
        scope: scope.to_string(),
        receiver_scope: None,
    });
    ctx.decls.push((id.clone(), name.to_string()));
    let _ = ctx.file_id;
    Ok(id)
}

fn add_locals(
    result: &mut ParseResult,
    caller: &UnitId,
    params: &[(String, String)],
    source: TypeSource,
) {
    for (name, ty) in params {
        result.local_bindings.push(LocalBinding {
            caller_id: caller.clone(),
            name: name.clone(),
            type_name: normalize_type(ty),
            source,
            scope: None,
            decl_start: None,
        });
    }
}

fn add_returns(
    result: &mut ParseResult,
    caller: &UnitId,
    name: &str,
    ret: &Option<String>,
    owner: Option<&str>,
) {
    if let Some(ty) = ret {
        let resolved = if ty == "Self" {
            owner.map(str::to_string)
        } else {
            Some(ty.clone())
        };
        if let Some(type_name) = resolved {
            result.function_returns.push(FunctionReturn {
                unit_id: caller.clone(),
                name: name.to_string(),
                owner_type: owner.map(str::to_string),
                type_name: normalize_type(&type_name),
                wrapper: None,
            });
        }
    }
}

fn normalize_type(text: &str) -> String {
    let t = text.trim();
    let t = t.trim_start_matches('*').trim();
    let base = t.split(['<', '[', '.', ' ']).next().unwrap_or(t).trim();
    base.rsplit('/').next().unwrap_or(base).to_string()
}

fn descend_kind<'a>(node: Node<'a>, kind: &str) -> Vec<Node<'a>> {
    let mut out = Vec::new();
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        if n.kind() == kind {
            out.push(n);
        }
        let mut cursor = n.walk();
        for child in n.named_children(&mut cursor) {
            stack.push(child);
        }
    }
    out.sort_by_key(|n| n.start_byte());
    out
}

fn composite_literal_type(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    let n = if node.kind() == "unary_expression" {
        // &T{} / *T{} (rare) - only take address-of composite literal.
        let op = node
            .child(0)
            .map(|c| node_text(c, bytes))
            .unwrap_or_default();
        if op.trim() != "&" {
            return None;
        }
        first_named(node, &["composite_literal"])?
    } else {
        node
    };
    if n.kind() != "composite_literal" {
        return None;
    }
    let ty = first_named(
        n,
        &[
            "type_identifier",
            "qualified_type",
            "pointer_type",
            "struct_type",
            "array_type",
            "slice_type",
            "map_type",
        ],
    )?;
    Some(normalize_type(&node_text(ty, bytes)))
}

fn collect_calls(result: &mut ParseResult, body: Node<'_>, bytes: &[u8], caller: &UnitId) {
    // Written `var x T` declarations are syntax facts, not inference.
    for decl in descend_kind(body, "var_declaration") {
        for spec in named_kind(decl, "var_spec") {
            let names: Vec<String> = named_kind(spec, "identifier")
                .into_iter()
                .filter_map(|n| ident_text(n, bytes))
                .collect();
            let ty = first_named(
                spec,
                &[
                    "type_identifier",
                    "qualified_type",
                    "pointer_type",
                    "slice_type",
                    "array_type",
                    "map_type",
                    "interface_type",
                    "function_type",
                ],
            )
            .map(|n| node_text(n, bytes));
            if let Some(ty) = ty {
                for name in names {
                    result.local_bindings.push(LocalBinding {
                        caller_id: caller.clone(),
                        name,
                        type_name: normalize_type(&ty),
                        source: TypeSource::Annotation,
                        scope: None,
                        decl_start: None,
                    });
                }
            } else {
                // `var x = T{}` / `var x = &T{}` - type is written literally.
                let values: Vec<Node<'_>> = first_named(spec, &["expression_list"])
                    .map(|l| {
                        let mut c = l.walk();
                        l.named_children(&mut c).collect()
                    })
                    .unwrap_or_default();
                for (i, name) in names.iter().enumerate() {
                    if let Some(v) = values.get(i) {
                        if let Some(type_name) = composite_literal_type(*v, bytes) {
                            result.local_bindings.push(LocalBinding {
                                caller_id: caller.clone(),
                                name: name.clone(),
                                type_name,
                                source: TypeSource::Constructor,
                                scope: None,
                                decl_start: None,
                            });
                        }
                    }
                }
            }
        }
    }

    // `x := T{}` - written composite literal type, no inference.
    for decl in descend_kind(body, "short_var_declaration") {
        let lists: Vec<Node<'_>> = named_kind(decl, "expression_list");
        if lists.len() == 2 {
            let names: Vec<String> = named_kind(lists[0], "identifier")
                .into_iter()
                .filter_map(|n| ident_text(n, bytes))
                .collect();
            let mut values: Vec<Node<'_>> = Vec::new();
            let mut cursor = lists[1].walk();
            for child in lists[1].named_children(&mut cursor) {
                values.push(child);
            }
            for (i, name) in names.iter().enumerate() {
                if name == "_" {
                    continue;
                }
                let (type_name, source) = values
                    .get(i)
                    .and_then(|v| composite_literal_type(*v, bytes))
                    .map(|t| (t, TypeSource::Constructor))
                    .unwrap_or_else(|| (String::new(), TypeSource::Annotation));
                result.local_bindings.push(LocalBinding {
                    caller_id: caller.clone(),
                    name: name.clone(),
                    type_name,
                    source,
                    scope: None,
                    decl_start: Some(decl.start_byte()),
                });
            }
        }
    }
    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        if node.kind() == "call_expression" {
            // `go f()` and `defer f()` schedule work; they are not proven direct
            // Calls edges. Record them as scheduled so resolve emits a visible refusal.
            let scheduled = node
                .parent()
                .is_some_and(|p| matches!(p.kind(), "go_statement" | "defer_statement"));
            if let Some(fun) = first_named(
                node,
                &["selector_expression", "identifier", "field_identifier"],
            ) {
                let text = node_text(fun, bytes);
                let (name, qualifiers, is_field, receiver) =
                    if let Some((recv, method)) = text.rsplit_once('.') {
                        let recv = recv.trim();
                        let method = method.trim().to_string();
                        let simple_recv = !recv.contains('.') && !recv.is_empty();
                        let shadowed = simple_recv
                            && result
                                .local_bindings
                                .iter()
                                .any(|b| b.caller_id == *caller && b.name == recv);
                        // A simple unshadowed receiver is either an import alias or an
                        // unknown package qualifier. Emitting it as qualified avoids the
                        // field_bare_name heuristic; if it cannot be proven, no edge.
                        if simple_recv && !shadowed {
                            (method, vec![recv.to_string()], false, None)
                        } else {
                            (method, Vec::new(), true, Some(recv.to_string()))
                        }
                    } else {
                        (text.trim().to_string(), Vec::new(), false, None)
                    };
                result.unresolved_calls.push(UnresolvedCall {
                    callee_name: name,
                    qualifiers,
                    is_field_call: is_field,
                    caller_id: caller.clone(),
                    receiver,
                    scope: None,
                    source_span: Some((node.start_byte(), node.end_byte())),
                    scheduled,
                });
            }
        }
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            stack.push(child);
        }
    }
}
