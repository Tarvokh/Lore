//! Pure Go frontend: source text -> Lore facts, no I/O and no type inference.
//!
//! Only syntax-written facts are exported. Dynamic constructs (interface
//! dispatch, reflection, `go`/`defer`) are left unresolved for `lore scan`,
//! which refuses them rather than inventing edges.

use lore_ir::{Edge, EdgeKind, Language, SemanticUnit, UnitId, UnitKind};
use tree_sitter::{Node, Parser as TsParser};

use crate::error::ParserError;
use crate::parser::{
    FieldType, FunctionReturn, GoInterface, LocalBinding, OptionType, ParseResult, Parser,
    PathReference, PatternBinding, ReferenceKind, ReturnBinding, ReturnWrapper, SourceScope,
    TypeSource, UnitScope, UnresolvedCall, UnresolvedImpl, UseDecl,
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
                    collect_dot_imports(child, bytes, &mut result.reach_facts.go_dot_imports);
                }
                "type_declaration" => {
                    for spec in named_kind(child, "type_spec") {
                        if let Some(interface) = interface_fact(spec, bytes) {
                            result.reach_facts.go_interfaces.push(interface);
                        }
                        if let Some((name, kind, ty)) = type_spec(spec, bytes) {
                            register(
                                &mut RegCtx {
                                    result: &mut result,
                                    decls: &mut decls,
                                    file_id: &file_id,
                                    file_path,
                                },
                                kind,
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
                "var_declaration" => {
                    // Explicit Go compile-time interface assertion:
                    //   `var _ Handler = (*MyHandler)(nil)`
                    //   `var _ Handler = MyHandler{}`
                    //   `var _ Handler = &MyHandler{}`
                    // Emits an `UnresolvedImpl` so `resolve_project_wide_impls` can emit
                    // a proven `EdgeKind::Implements` without structural guessing.
                    collect_interface_assertions(child, bytes, &file_id, &mut result);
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
                        let recv_norm = recv
                            .as_ref()
                            .map(|r| normalize_type(r))
                            .filter(|s| !s.is_empty());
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
                            recv_norm.as_deref().unwrap_or(""),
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

/// Import paths of dot-imports (`import . "os/exec"`) under `node`.
fn collect_dot_imports(node: Node<'_>, bytes: &[u8], out: &mut Vec<String>) {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        if current.kind() == "import_spec" && first_named(current, &["dot"]).is_some() {
            if let Some(lit) = first_named(
                current,
                &["interpreted_string_literal", "raw_string_literal"],
            ) {
                let raw = node_text(lit, bytes);
                let path = raw.trim_matches('"').trim_matches('`').to_string();
                if !path.is_empty() && !out.contains(&path) {
                    out.push(path);
                }
            }
        }
        let mut cursor = current.walk();
        for child in current.named_children(&mut cursor) {
            stack.push(child);
        }
    }
}

/// Name and listed methods of `type Name interface { ... }`.
fn interface_fact(spec: Node<'_>, bytes: &[u8]) -> Option<GoInterface> {
    let name = first_named(spec, &["type_identifier"]).and_then(|n| ident_text(n, bytes))?;
    let body = first_named(spec, &["interface_type"])?;
    let mut methods = Vec::new();
    let mut has_embedded = false;
    let mut cursor = body.walk();
    for child in body.named_children(&mut cursor) {
        match child.kind() {
            "method_elem" | "method_spec" => {
                match first_named(child, &["field_identifier"]).and_then(|n| ident_text(n, bytes)) {
                    Some(method) => methods.push(method),
                    None => has_embedded = true,
                }
            }
            "comment" => {}
            _ => has_embedded = true,
        }
    }
    Some(GoInterface {
        name,
        methods,
        has_embedded,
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

type TypeSpec = (String, UnitKind, Vec<(String, String)>);

fn type_spec(node: Node<'_>, bytes: &[u8]) -> Option<TypeSpec> {
    let name = first_named(node, &["type_identifier"]).and_then(|n| ident_text(n, bytes))?;
    let kind = if first_named(node, &["interface_type"]).is_some() {
        UnitKind::Trait
    } else {
        UnitKind::Struct
    };
    let mut fields = Vec::new();
    if let Some(st) = first_named(node, &["struct_type"]) {
        if let Some(list) = first_named(st, &["field_declaration_list"]) {
            let field_nodes: Vec<Node<'_>> = named_kind(list, "field_declaration");
            for field in field_nodes {
                let fnames: Vec<String> = named_kind(field, "field_identifier")
                    .into_iter()
                    .filter_map(|n| ident_text(n, bytes))
                    .collect();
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
                .map(|n| normalize_type(&node_text(n, bytes)))
                .filter(|t| !t.is_empty());
                if let Some(t) = fty {
                    if fnames.is_empty() {
                        // Go embedded struct field (`type S struct { *Logger }` or `{ pkg.Logger }`):
                        // exposes both explicit field access (`s.Logger.Log()`) and promoted methods (`s.Log()`).
                        let base = t.rsplit('.').next().unwrap_or(&t).trim();
                        if !base.is_empty() {
                            fields.push((base.to_string(), t.clone()));
                            fields.push((format!("__embed__:{base}"), t));
                        }
                    } else {
                        for f in fnames {
                            fields.push((f, t.clone()));
                        }
                    }
                } else {
                    // `Run func()`, `ch chan T`, inline structs: the type is
                    // not followed, but the field name still exists and
                    // shadows a promoted method of the same name.
                    for f in fnames {
                        fields.push((f, "__OPAQUE__".to_string()));
                    }
                }
            }
        }
    }
    Some((name, kind, fields))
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

/// A function named without being called: `f := os.Remove`, `run(worker)`.
/// Selectors on a local variable are field or method values of that
/// variable and are not recorded.
fn go_reference(node: Node<'_>, bytes: &[u8], caller: &UnitId, result: &mut ParseResult) {
    let Some(parent) = node.parent() else {
        return;
    };
    let is_callee =
        parent.kind() == "call_expression" && parent.child_by_field_name("function") == Some(node);
    if is_callee {
        return;
    }
    let is_local = |name: &str, result: &ParseResult| {
        result
            .local_bindings
            .iter()
            .any(|b| b.caller_id == *caller && b.name == name)
            || result
                .pattern_bindings
                .iter()
                .any(|b| b.caller_id == *caller && b.name == name)
    };
    let (qualifiers, name) = match node.kind() {
        "selector_expression" => {
            let text = node_text(node, bytes);
            let Some((recv, field)) = text.rsplit_once('.') else {
                return;
            };
            let (recv, field) = (recv.trim(), field.trim());
            let simple =
                |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !simple(recv) || !simple(field) || is_local(recv, result) {
                return;
            }
            (vec![recv.to_string()], field.to_string())
        }
        "identifier" => {
            // Only where a value is being passed or stored.
            let value_list = parent.kind() == "argument_list"
                || (parent.kind() == "expression_list"
                    && parent.parent().is_some_and(|g| {
                        matches!(
                            g.kind(),
                            "short_var_declaration" | "assignment_statement" | "var_spec"
                        ) && g.child_by_field_name("right") == Some(parent)
                            || g.kind() == "return_statement"
                    }));
            let name = node_text(node, bytes);
            if !value_list || is_local(&name, result) {
                return;
            }
            (Vec::new(), name)
        }
        _ => return,
    };
    let reference = PathReference {
        caller_id: caller.clone(),
        qualifiers,
        name,
        kind: ReferenceKind::Path,
        scope: enclosing_block_scope(node),
        start: node.start_byte(),
    };
    if !result.reach_facts.references.contains(&reference) {
        result.reach_facts.references.push(reference);
    }
}

type FuncSig = (String, Vec<(String, String)>, Option<String>);

fn func_sig(node: Node<'_>, bytes: &[u8], method: bool) -> Option<FuncSig> {
    let name = if method {
        first_named(node, &["field_identifier"]).and_then(|n| ident_text(n, bytes))
    } else {
        first_named(node, &["identifier"]).and_then(|n| ident_text(n, bytes))
    }?;
    let lists = named_kind(node, "parameter_list");
    let (ps, result_list) = if method {
        (lists.get(1), lists.get(2))
    } else {
        (lists.first(), lists.get(1))
    };
    let p = ps.map(|n| params(*n, bytes)).unwrap_or_default();
    let end = first_named(node, &["block"])
        .map(|b| b.start_byte())
        .unwrap_or(node.end_byte());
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
    .and_then(|n| (n.start_byte() < end).then(|| node_text(n, bytes)))
    .or_else(|| {
        // A result list `(T, U, ...)`: only the first value can carry a type
        // to a binding (`x, err := f()` binds `x`), and a call with several
        // results cannot be a receiver, so the first type is what is used.
        let rlist = result_list.filter(|n| n.start_byte() < end)?;
        let decls = named_kind(*rlist, "parameter_declaration");
        if decls.is_empty() {
            return None;
        }
        let type_kinds = [
            "type_identifier",
            "qualified_type",
            "pointer_type",
            "slice_type",
            "array_type",
            "map_type",
            "interface_type",
        ];
        first_named(decls[0], &type_kinds).map(|n| node_text(n, bytes))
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
    let unit_scope = (!scope.is_empty()).then_some(scope);
    let unit = SemanticUnit::new_scoped(kind, ctx.file_path, name, source, unit_scope)?;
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

/// Extract the concrete element type from a written Go slice (`[]*T`, `[]T`),
/// array (`[4]*T`), or map (`map[K]*T`) type. Returns `None` for nested
/// containers, `any`, `interface{}`, or non-concrete element types.
fn go_container_element_type(raw: &str) -> Option<String> {
    let s = raw.trim();
    let elem_raw = if let Some(rest) = s.strip_prefix("[]") {
        rest.trim()
    } else if s.starts_with('[') {
        let close = s.find(']')?;
        s[close + 1..].trim()
    } else {
        let after_map = s.strip_prefix("map[")?;
        // Match nested brackets in key type (if any) conservatively.
        let mut depth = 1usize;
        let mut end = None;
        for (idx, ch) in after_map.char_indices() {
            match ch {
                '[' => depth += 1,
                ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(idx);
                        break;
                    }
                }
                _ => {}
            }
        }
        after_map[end? + 1..].trim()
    };
    if elem_raw.is_empty()
        || elem_raw.starts_with('[')
        || elem_raw.starts_with("map[")
        || elem_raw.starts_with("func(")
        || elem_raw.starts_with("chan ")
        || elem_raw.starts_with("<-chan")
        || elem_raw == "any"
        || elem_raw.starts_with("interface{")
    {
        return None;
    }
    let norm = normalize_type(elem_raw);
    (!norm.is_empty() && norm != "any").then_some(norm)
}

fn add_locals(
    result: &mut ParseResult,
    caller: &UnitId,
    params: &[(String, String)],
    source: TypeSource,
) {
    for (name, ty) in params {
        if let Some(elem) = go_container_element_type(ty) {
            result.option_types.push(OptionType {
                caller_id: caller.clone(),
                local_name: name.clone(),
                type_name: elem,
                wrapper: ReturnWrapper::Vec,
                scope: None,
                decl_start: None,
            });
        }
        let norm = normalize_type(ty);
        if norm.is_empty() {
            continue;
        }
        result.local_bindings.push(LocalBinding {
            caller_id: caller.clone(),
            name: name.clone(),
            type_name: norm,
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
            let norm = normalize_type(&type_name);
            if !norm.is_empty() {
                result.function_returns.push(FunctionReturn {
                    unit_id: caller.clone(),
                    name: name.to_string(),
                    owner_type: owner.map(str::to_string),
                    type_name: norm,
                    wrapper: None,
                });
            }
        }
    }
}

fn normalize_type(text: &str) -> String {
    let t = text.trim();
    let t = t.trim_start_matches('*').trim();
    // Composite container/channel/function types are not concrete named structs.
    if t.is_empty()
        || t.starts_with('[')
        || t.starts_with("map[")
        || t.starts_with("chan ")
        || t.starts_with("<-chan")
        || t.starts_with("func(")
        || t.starts_with("interface{")
        || t.starts_with("struct{")
    {
        return String::new();
    }
    // Strip generic type arguments (e.g. `Box[int]` -> `Box`), preserving an
    // explicit package qualifier (`*sql.DB` -> `sql.DB`) so cross-package method
    // resolution can verify the imported package rather than matching bare names.
    let no_generics = t.split(['<', '[', ' ']).next().unwrap_or(t).trim();
    no_generics
        .rsplit('/')
        .next()
        .unwrap_or(no_generics)
        .trim()
        .to_string()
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
    // `new(T)` is a `*T`: the type is written as the only argument. A file
    // that declares its own `new` is skipped (the builtin can be shadowed).
    if node.kind() == "call_expression" {
        let function = node.child_by_field_name("function")?;
        let args = node.child_by_field_name("arguments")?;
        if node_text(function, bytes).trim() != "new" || args.named_child_count() != 1 {
            return None;
        }
        let source = std::str::from_utf8(bytes).ok()?;
        if source.contains("func new(") {
            return None;
        }
        let ty = normalize_type(&node_text(args.named_child(0)?, bytes));
        return (!ty.is_empty()).then_some(ty);
    }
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

fn type_assertion_type(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    if node.kind() != "type_assertion_expression" {
        return None;
    }
    let ty = node.child_by_field_name("type").or_else(|| {
        first_named(
            node,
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
    })?;
    let norm = normalize_type(&node_text(ty, bytes));
    (!norm.is_empty()).then_some(norm)
}

/// Extract concrete type from `(*T)(nil)`, `T{}`, `&T{}`, or `new(T)` in a
/// compile-time interface assertion `var _ Interface = <expr>`.
fn asserted_concrete_type(node: Node<'_>, bytes: &[u8]) -> Option<String> {
    if let Some(ty) = composite_literal_type(node, bytes).filter(|t| !t.is_empty()) {
        return Some(ty);
    }
    if node.kind() == "type_conversion_expression" {
        let ty = node.child_by_field_name("type")?;
        let text = node_text(ty, bytes);
        let stripped = text
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .trim();
        let norm = normalize_type(stripped);
        return (!norm.is_empty()).then_some(norm);
    }
    if node.kind() == "call_expression" {
        // Tree-sitter-go may parse `(*T)(nil)` as a call_expression whose function is
        // `parenthesized_expression` wrapping `*T` (pointer_type / unary_expression).
        if let Some(fun) = node.child_by_field_name("function") {
            let ftxt = node_text(fun, bytes);
            let ftrim = ftxt.trim();
            if ftrim == "new" {
                if let Some(args) = node.child_by_field_name("arguments") {
                    let mut c = args.walk();
                    let named: Vec<Node<'_>> = args.named_children(&mut c).collect();
                    if named.len() == 1 {
                        let norm = normalize_type(&node_text(named[0], bytes));
                        return (!norm.is_empty()).then_some(norm);
                    }
                }
            } else if ftrim.starts_with('(') && ftrim.ends_with(')') {
                let inner = ftrim[1..ftrim.len() - 1].trim();
                if let Some(after_star) = inner.strip_prefix('*') {
                    let norm = normalize_type(after_star);
                    return (!norm.is_empty()).then_some(norm);
                }
            }
        }
    }
    None
}

fn collect_interface_assertions(
    decl: Node<'_>,
    bytes: &[u8],
    file_id: &UnitId,
    result: &mut ParseResult,
) {
    let type_kinds = [
        "type_identifier",
        "qualified_type",
        "pointer_type",
        "interface_type",
    ];
    for spec in named_kind(decl, "var_spec") {
        let names: Vec<String> = named_kind(spec, "identifier")
            .into_iter()
            .filter_map(|n| ident_text(n, bytes))
            .collect();
        if names.as_slice() != ["_"] {
            continue;
        }
        let Some(iface_node) = first_named(spec, &type_kinds) else {
            continue;
        };
        let trait_raw = normalize_type(&node_text(iface_node, bytes));
        let trait_name = trait_raw
            .rsplit('.')
            .next()
            .unwrap_or(&trait_raw)
            .to_string();
        if trait_name.is_empty() {
            continue;
        }
        let values: Vec<Node<'_>> = first_named(spec, &["expression_list"])
            .map(|l| {
                let mut c = l.walk();
                l.named_children(&mut c).collect()
            })
            .unwrap_or_default();
        if values.len() != 1 {
            continue;
        }
        let Some(type_raw) = asserted_concrete_type(values[0], bytes) else {
            continue;
        };
        let type_name = type_raw.rsplit('.').next().unwrap_or(&type_raw).to_string();
        if type_name.is_empty() {
            continue;
        }
        result.unresolved_impls.push(UnresolvedImpl {
            type_name,
            trait_name,
            impl_unit_id: file_id.clone(),
            impl_type_params: Vec::new(),
            has_where_clause: false,
        });
    }
}

fn enclosing_block_scope(node: Node<'_>) -> Option<SourceScope> {
    let mut curr = node.parent();
    while let Some(p) = curr {
        if p.kind() == "type_case"
            || p.kind() == "func_literal"
            || (p.kind() == "for_statement" && first_named(p, &["range_clause"]).is_some())
        {
            return Some(SourceScope {
                start: p.start_byte(),
                end: p.end_byte(),
            });
        }
        curr = p.parent();
    }
    None
}

fn collect_calls(result: &mut ParseResult, body: Node<'_>, bytes: &[u8], caller: &UnitId) {
    // Type switch statements: `switch v := x.(type) { case *Server: v.Start() }`.
    // Each single-type `type_case` gets a scoped `LocalBinding` confined to that case.
    // Multi-type cases (`case *A, *B:`) and `default_case` emit an empty unproven shadow
    // so no outer binding can leak into them.
    let case_type_kinds = [
        "type_identifier",
        "qualified_type",
        "pointer_type",
        "slice_type",
        "array_type",
        "map_type",
        "interface_type",
    ];
    for tsw in descend_kind(body, "type_switch_statement") {
        let alias = tsw
            .child_by_field_name("alias")
            .and_then(|n| ident_text(n, bytes))
            .or_else(|| {
                // Fallback: look for an identifier before `:=` inside the switch header.
                first_named(tsw, &["expression_list"])
                    .and_then(|l| first_named(l, &["identifier"]))
                    .and_then(|n| ident_text(n, bytes))
            });
        let Some(var_name) = alias.filter(|n| n != "_") else {
            continue;
        };
        for tc in named_kind(tsw, "type_case") {
            let scope = Some(SourceScope {
                start: tc.start_byte(),
                end: tc.end_byte(),
            });
            let mut case_types: Vec<String> = Vec::new();
            let mut cursor = tc.walk();
            for ch in tc.named_children(&mut cursor) {
                if ch.kind() == "type_list" {
                    let mut lc = ch.walk();
                    for tnode in ch.named_children(&mut lc) {
                        if case_type_kinds.contains(&tnode.kind()) {
                            case_types.push(normalize_type(&node_text(tnode, bytes)));
                        }
                    }
                } else if case_type_kinds.contains(&ch.kind()) {
                    case_types.push(normalize_type(&node_text(ch, bytes)));
                }
            }
            let type_name = if case_types.len() == 1 && !case_types[0].is_empty() {
                case_types[0].clone()
            } else {
                // Multi-type case (`case *A, *B:`) or composite type: unproven, never guess.
                String::new()
            };
            result.local_bindings.push(LocalBinding {
                caller_id: caller.clone(),
                name: var_name.clone(),
                type_name,
                source: TypeSource::Annotation,
                scope,
                decl_start: Some(tc.start_byte()),
            });
        }
    }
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
                    if let Some(elem) = go_container_element_type(&ty) {
                        result.option_types.push(OptionType {
                            caller_id: caller.clone(),
                            local_name: name.clone(),
                            type_name: elem,
                            wrapper: ReturnWrapper::Vec,
                            scope: None,
                            decl_start: Some(decl.start_byte()),
                        });
                    }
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

    // `func(r chi.Router) { r.Get(..) }`: a closure parameter is visible only
    // inside its function literal and hides a same-named outer local there.
    // Its written type is recorded; an unwritten one still shadows (unproven).
    for literal in descend_kind(body, "func_literal") {
        let Some(params) = literal.child_by_field_name("parameters") else {
            continue;
        };
        let scope = Some(SourceScope {
            start: literal.start_byte(),
            end: literal.end_byte(),
        });
        for decl in named_kind(params, "parameter_declaration") {
            let type_name = decl
                .child_by_field_name("type")
                .map(|t| normalize_type(&node_text(t, bytes)))
                .unwrap_or_default();
            for name in named_kind(decl, "identifier")
                .into_iter()
                .filter_map(|n| ident_text(n, bytes))
            {
                result.local_bindings.push(LocalBinding {
                    caller_id: caller.clone(),
                    name,
                    type_name: type_name.clone(),
                    source: TypeSource::Parameter,
                    scope,
                    decl_start: Some(literal.start_byte()),
                });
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
                let value_node = values.get(i).copied();
                if let Some(v) = value_node {
                    if v.kind() == "composite_literal" {
                        if let Some(ty_node) =
                            first_named(v, &["slice_type", "array_type", "map_type"])
                        {
                            if let Some(elem) =
                                go_container_element_type(&node_text(ty_node, bytes))
                            {
                                result.option_types.push(OptionType {
                                    caller_id: caller.clone(),
                                    local_name: name.clone(),
                                    type_name: elem,
                                    wrapper: ReturnWrapper::Vec,
                                    scope: None,
                                    decl_start: Some(decl.start_byte()),
                                });
                            }
                        }
                    }
                }
                let (type_name, source) = value_node
                    .and_then(|v| {
                        composite_literal_type(v, bytes)
                            .filter(|t| !t.is_empty())
                            .map(|t| (t, TypeSource::Constructor))
                            .or_else(|| {
                                (i == 0)
                                    .then(|| type_assertion_type(v, bytes))
                                    .flatten()
                                    .map(|t| (t, TypeSource::Annotation))
                            })
                    })
                    .unwrap_or_else(|| (String::new(), TypeSource::Annotation));

                // `s := NewServer()` / `s, err := pkg.NewServer()`: emit a proof-only
                // ReturnBinding on the primary target (i == 0) when the initializer is a
                // direct call expression; resolution stays silent if return type is unproven.
                if type_name.is_empty() && i == 0 {
                    if let Some(val) = value_node.filter(|v| v.kind() == "call_expression") {
                        if let Some(fun) = first_named(
                            val,
                            &["selector_expression", "identifier", "field_identifier"],
                        ) {
                            let text = node_text(fun, bytes);
                            let (callee, qualifiers, is_field_call, receiver) =
                                if let Some((recv, method)) = text.rsplit_once('.') {
                                    let recv = recv.trim();
                                    let method = method.trim().to_string();
                                    let simple_recv = !recv.is_empty()
                                        && recv
                                            .chars()
                                            .all(|c| c.is_ascii_alphanumeric() || c == '_');
                                    let shadowed = simple_recv
                                        && (result
                                            .local_bindings
                                            .iter()
                                            .any(|b| b.caller_id == *caller && b.name == recv)
                                            || result
                                                .pattern_bindings
                                                .iter()
                                                .any(|b| b.caller_id == *caller && b.name == recv));
                                    if simple_recv && !shadowed {
                                        (method, vec![recv.to_string()], false, None)
                                    } else {
                                        (method, Vec::new(), true, Some(recv.to_string()))
                                    }
                                } else {
                                    (text.trim().to_string(), Vec::new(), false, None)
                                };
                            if !callee.is_empty() {
                                result.return_bindings.push(ReturnBinding {
                                    caller_id: caller.clone(),
                                    name: name.clone(),
                                    callee,
                                    qualifiers,
                                    is_field_call,
                                    receiver,
                                    proven_try_unwrap: false,
                                    scope: None,
                                    decl_start: Some(decl.start_byte()),
                                });
                            }
                        }
                    }
                }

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
    // `for _, s := range servers` / `for k, v := range m`: bind the value variable
    // (2nd LHS identifier) to the container's written element type, scoped strictly
    // to the `for_statement`. Single-variable `for i := range servers` binds index/key
    // only and is intentionally left unbound.
    for for_stmt in descend_kind(body, "for_statement") {
        let Some(rc) = first_named(for_stmt, &["range_clause"]) else {
            continue;
        };
        let Some(left) = rc.child_by_field_name("left") else {
            continue;
        };
        let Some(right) = rc.child_by_field_name("right") else {
            continue;
        };
        if right.kind() != "identifier" {
            continue;
        }
        let Some(source_name) = ident_text(right, bytes) else {
            continue;
        };
        let lhs_names: Vec<String> = named_kind(left, "identifier")
            .into_iter()
            .filter_map(|n| ident_text(n, bytes))
            .collect();
        if lhs_names.len() == 2 && lhs_names[1] != "_" {
            let scope = Some(SourceScope {
                start: for_stmt.start_byte(),
                end: for_stmt.end_byte(),
            });
            result.pattern_bindings.push(PatternBinding {
                caller_id: caller.clone(),
                name: lhs_names[1].clone(),
                source: source_name,
                wrapper: ReturnWrapper::Vec,
                variant: None,
                variant_index: 0,
                scope,
                decl_start: Some(for_stmt.start_byte()),
            });
        }
    }

    let mut stack = vec![body];
    while let Some(node) = stack.pop() {
        go_reference(node, bytes, caller, result);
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
                        let simple_recv = !recv.is_empty()
                            && recv.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                        let shadowed = simple_recv
                            && (result
                                .local_bindings
                                .iter()
                                .any(|b| b.caller_id == *caller && b.name == recv)
                                || result
                                    .pattern_bindings
                                    .iter()
                                    .any(|b| b.caller_id == *caller && b.name == recv));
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
                    scope: enclosing_block_scope(node),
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

/// A result type written in a Go library's source: `func NewServer(..) *Server`
/// in `net/http/httptest` gives `owner: None, name: "NewServer",
/// type_name: "@net/http/httptest.Server"`. Types are in the file-independent
/// `@<import path>.<Type>` form; predeclared types are kept as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoLibraryReturn {
    /// `@<import path>.<Type>` of a method's receiver or a field's struct;
    /// `None` for a function.
    pub owner: Option<String>,
    /// Function, method or field name.
    pub name: String,
    pub type_name: String,
    /// A struct field's written type, not a result.
    pub is_field: bool,
}

const GO_PREDECLARED_TYPE_NAMES: &[&str] = &[
    "any",
    "bool",
    "byte",
    "complex64",
    "complex128",
    "error",
    "float32",
    "float64",
    "int",
    "int8",
    "int16",
    "int32",
    "int64",
    "rune",
    "string",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "uint64",
    "uintptr",
];

/// Written result types of the functions and methods in the files of one Go
/// library package (`sources`: path and text of each non-test `.go` file of
/// `import_path`). A name whose files disagree (build-constraint variants
/// with different results) is left out, as is any result that is not a
/// named type (`[]T`, `func(..)`, generics) or whose package qualifier the
/// file does not import.
pub fn go_library_returns(import_path: &str, sources: &[(String, String)]) -> Vec<GoLibraryReturn> {
    use std::collections::BTreeMap;
    let mut found: BTreeMap<(Option<String>, String, bool), Vec<String>> = BTreeMap::new();
    let mut parser = TsParser::new();
    if parser
        .set_language(&tree_sitter_go::LANGUAGE.into())
        .is_err()
    {
        return Vec::new();
    }
    for (_, source) in sources {
        let Some(tree) = parser.parse(source, None) else {
            continue;
        };
        let root = tree.root_node();
        if root.has_error() {
            continue;
        }
        let bytes = source.as_bytes();
        let mut imports: Vec<UseDecl> = Vec::new();
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            if child.kind() == "import_declaration" {
                imports.extend(import_decls(child, bytes));
            }
        }
        let qualify = |written: &str| -> Option<String> {
            let ty = normalize_type(written);
            if ty.is_empty()
                || !ty
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            {
                return None;
            }
            match ty.split_once('.') {
                None if GO_PREDECLARED_TYPE_NAMES.contains(&ty.as_str()) => Some(ty),
                None => Some(format!("@{import_path}.{ty}")),
                Some((alias, name)) if !name.contains('.') => {
                    let paths: Vec<String> = imports
                        .iter()
                        .filter(|d| d.alias == alias)
                        .map(|d| d.path.join("/"))
                        .collect();
                    match paths.as_slice() {
                        [path] => Some(format!("@{path}.{name}")),
                        _ => None,
                    }
                }
                Some(_) => None,
            }
        };
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            if child.kind() == "type_declaration" {
                for spec in named_kind(child, "type_spec") {
                    let Some((type_name, _, fields)) = type_spec(spec, bytes) else {
                        continue;
                    };
                    let owner = format!("@{import_path}.{type_name}");
                    for (field, field_ty) in fields {
                        let types = found.entry((Some(owner.clone()), field, true)).or_default();
                        let ty = qualify(&field_ty).unwrap_or_default();
                        if !types.contains(&ty) {
                            types.push(ty);
                        }
                    }
                }
                continue;
            }
            let method = match child.kind() {
                "function_declaration" => false,
                "method_declaration" => true,
                _ => continue,
            };
            let Some((name, _, Some(ret))) = func_sig(child, bytes, method) else {
                continue;
            };
            let owner = if method {
                match receiver_type(child, bytes).and_then(|r| qualify(&r)) {
                    Some(owner) if owner.starts_with('@') => Some(owner),
                    _ => continue,
                }
            } else {
                None
            };
            let types = found.entry((owner, name, false)).or_default();
            match qualify(&ret) {
                Some(ty) => {
                    if !types.contains(&ty) {
                        types.push(ty);
                    }
                }
                // An unusable result still makes the name ambiguous.
                None => types.push(String::new()),
            }
        }
    }
    found
        .into_iter()
        .filter_map(|((owner, name, is_field), types)| match types.as_slice() {
            [ty] if !ty.is_empty() => Some(GoLibraryReturn {
                owner,
                name,
                type_name: ty.clone(),
                is_field,
            }),
            _ => None,
        })
        .collect()
}
