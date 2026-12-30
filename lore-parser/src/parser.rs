//! The `Parser` trait: a pure, deterministic extraction engine.
//!
//! Input is always `(repository-relative file_path, source text)`.
//! Output is always [`ParseResult`] holding `lore-ir` units plus the
//! relationships between them as [`lore_ir::Edge`]s — never as dependency
//! lists embedded in a unit.

use lore_ir::{Edge, SemanticUnit, UnitId};
use serde::{Deserialize, Serialize};

use crate::error::ParserError;

/// Byte range of an enclosing closure inside one source file.
///
/// This is a *scope key*, not a type or an IR field: it keeps a written
/// parameter annotation from a closure from silently rebinding a same-named
/// local in the enclosing function. Byte offsets are content-derived and
/// stable for a given source text, so scope survives repeated scans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceScope {
    pub start: usize,
    pub end: usize,
}

impl SourceScope {
    /// Whether `inner` is this scope or lies entirely inside it.
    #[must_use]
    pub fn contains(self, inner: Self) -> bool {
        self.start <= inner.start && inner.end <= self.end
    }
}

/// A `impl Trait for Type` whose endpoints are not both declared in the file
/// being parsed. The parser stays pure and per-file; `lore scan` resolves
/// these project-wide once every file has been read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedImpl {
    /// Name of the implementing type.
    pub type_name: String,
    /// Name of the trait being implemented.
    pub trait_name: String,
    /// UnitId of the `impl` block, for stable ordering and dedupe.
    pub impl_unit_id: UnitId,
    /// Declared generic type parameters on the impl header (e.g. ["T"]). Proof-only metadata.
    #[serde(default)]
    pub impl_type_params: Vec<String>,
    /// True when the impl had a where-clause. Conservative: disables proof-based substitution.
    #[serde(default)]
    pub has_where_clause: bool,
}

/// A `callee(...)` expression inside a function/method body.
///
/// The Rust backend records only syntactic context; `lore scan` resolves it
/// project-wide. Keeping resolution out of the parser preserves purity and
/// avoids guessing at Rust name resolution (traits, generics, macros).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnresolvedCall {
    /// Callee name (last identifier-like segment), e.g. `method`.
    pub callee_name: String,
    /// Qualifier segments before the name: `["Type"]` for `Type::method()`,
    /// `["crate", "foo"]` for `crate::foo::bar()`. Empty for a bare call.
    pub qualifiers: Vec<String>,
    /// `true` for `obj.method()` (field expression). With a recovered
    /// receiver type this is resolved by type; otherwise it falls back to
    /// unique-name resolution and is labeled as a heuristic.
    pub is_field_call: bool,
    /// UnitId of the enclosing function/method (the caller).
    pub caller_id: UnitId,
    /// Syntactic receiver text for a field call (`x`, `self.inner`, â€¦).
    /// Deliberately *not* resolved here: interpretation belongs to `lore scan`.
    pub receiver: Option<String>,
    /// Innermost closure containing this call, when any. Used only to select
    /// the right written binding; never serialized into `lore-ir`.
    pub scope: Option<SourceScope>,
    /// Source byte span of the call expression. This is a parser-side seam for
    /// dedup/evidence identity inside one scan; it is never serialized into
    /// `lore-ir` and never part of frozen IR identity.
    pub source_span: Option<(usize, usize)>,
    /// Parser-marked scheduled call (`go`/`defer` in Go). Resolver must refuse it
    /// without inventing an edge, but evidence should still record it.
    #[serde(default)]
    pub scheduled: bool,
}

/// Where a shallow type fact came from. Syntax-only; never a type proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeSource {
    /// `let x: Foo = â€¦`
    Annotation,
    /// `fn f(x: Foo)`
    Parameter,
    /// `impl Foo { fn m(&self) }` (including trait impls).
    ImplSelf,
    /// `struct S { field: Foo }`, followed through `owner.field`.
    StructField,
    /// `let x = Foo::new()` / `Foo::new_scoped()` / `Foo { .. }` — the type
    /// name is written literally in the initializer. This is a syntax fact,
    /// not initializer inference: no return type is computed or trait solved.
    Constructor,
    /// `let x = traits::A;` path-only uppercase candidate. Accepted as Known
    /// only when a graph-proven Struct/Enum unit matches; otherwise Unproven.
    UnitStructPath,
    /// `let x = helper()` where `helper` has exactly one explicit written
    /// return type in the workspace. The type comes from that signature, not
    /// from inferring the call's result.
    ReturnType,
    /// `let x = y.clone()` — `type_name` holds the *source local name*, which
    /// `lore scan` replaces with that local's already-known written type.
    Alias,
    /// `match opt { Some(x) => â€¦ }` or `if let Some(x) = &opt` — the inner
    /// type comes from the source local's written `Option<T>` annotation.
    /// A leading `&` on the scrutinee is ignored; no runtime value inspected.
    OptionPattern,
}

impl TypeSource {
    /// Stable snake-case label for `call_evidence`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Annotation => "annotation",
            Self::Parameter => "parameter",
            Self::ImplSelf => "impl_self",
            Self::StructField => "struct_field",
            Self::Constructor => "constructor",
            Self::UnitStructPath => "unit_struct_path",
            Self::ReturnType => "return_type",
            Self::Alias => "alias",
            Self::OptionPattern => "option_pattern",
        }
    }
}

/// A local name with an explicit syntactic type. Kept outside `lore-ir` so the
/// frozen `SemanticUnit` schema is untouched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalBinding {
    /// The function/method whose body contains the binding.
    pub caller_id: UnitId,
    /// Binding name as written (`r#type` is normalized to `type`).
    pub name: String,
    /// Normalized type name (`&mut crate::a::Foo` -> `Foo`).
    pub type_name: String,
    /// Source of the fact, echoed in evidence.
    pub source: TypeSource,
    /// Enclosing closure, when the binding is a closure parameter or a `let`
    /// inside one. `None` means the enclosing function/method scope.
    pub scope: Option<SourceScope>,
    /// Source byte start of the declaring node. Used only for same-scope
    /// shadowing precedence inside TypeEnv; never serialized into IR.
    pub decl_start: Option<usize>,
}

/// Wrapper written around a function return type. Only wrappers whose inner
/// type is literally written are represented; unknown/generic wrappers are not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReturnWrapper {
    /// `Option<T>` - inner type is `T` only after proven unwrapping.
    Option,
    /// `Result<T, E>` - inner type is `T` only after proven unwrapping (`?`).
    Result,
    /// `Vec<T>` / `&[T]` / slice-like written container - inner `T` is the
    /// iteration item type when the container is written explicitly.
    Vec,
}

/// An explicit `-> Type` written on a function signature. Kept as a syntax
/// fact; `lore scan` only uses it when the name/owner is unambiguous.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionReturn {
    /// The function/method whose signature carries the type.
    pub unit_id: UnitId,
    /// Function or method name as written, normalized like a call's bare name.
    pub name: String,
    /// For methods, the normalized impl receiver type (`Foo`). `None` for free
    /// functions. This lets typed method chains resolve without global name
    /// collisions.
    pub owner_type: Option<String>,
    /// Head type from the written return type. If `wrapper` is set, this is
    /// the inner `T` written inside the wrapper; it must NOT be treated as the
    /// binding type unless unwrapping is proven by syntax (`?`, Some/Ok pattern).
    pub type_name: String,
    /// Written wrapper, if any. Absent means the type is written directly.
    pub wrapper: Option<ReturnWrapper>,
}

/// A `let x = helper()` or `let x = recv.method()` binding awaiting an
/// explicit written return type. Method bindings carry receiver shape so
/// resolution can be type-aware and conservative.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReturnBinding {
    pub caller_id: UnitId,
    /// Local name introduced by the `let`.
    pub name: String,
    /// Bare function/method name called in the initializer.
    pub callee: String,
    /// Qualifier segments for non-field scoped calls (usually empty here).
    pub qualifiers: Vec<String>,
    /// `true` for `recv.method()`.
    pub is_field_call: bool,
    /// Receiver expression for field calls.
    pub receiver: Option<String>,
    /// `true` when the call result was syntactically unwrapped with `?`.
    /// This proves `Result<T,E> -> T` at the binding site. It does not prove
    /// `Option<T> -> T` by itself.
    pub proven_try_unwrap: bool,
    /// Enclosing closure, when the `let` is inside one.
    pub scope: Option<SourceScope>,
    /// Source byte start of the declaring node. Used only for same-scope
    /// shadowing precedence inside TypeEnv; never serialized into IR.
    pub decl_start: Option<usize>,
}

/// Inner type written in a local's `Option<T>` or `Result<T,E>` annotation.
/// Pure syntax: the value is never inspected, only the written `T`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionType {
    pub caller_id: UnitId,
    /// The local holding the wrapper.
    pub local_name: String,
    /// The inner type `T` as written (`&Enclosing` ? `Enclosing`).
    pub type_name: String,
    /// Which wrapper was written.
    pub wrapper: ReturnWrapper,
    /// Enclosing closure, when the annotation is inside one.
    pub scope: Option<SourceScope>,
    /// Source byte start of the declaring node. Used only for same-scope
    /// shadowing precedence inside TypeEnv; never serialized into IR.
    pub decl_start: Option<usize>,
}

/// A `Some(x)`/`Ok(x)` pattern bound from a source local with a matching
/// written wrapper type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatternBinding {
    pub caller_id: UnitId,
    /// Name introduced by the pattern (`x` in `Some(x)` / `Ok(x)`).
    pub name: String,
    /// The local being matched (`opt` in `match opt { Some(x) => ... }` or in
    /// `if let Ok(x) = &res`). A written leading `&` is already removed.
    pub source: String,
    /// Wrapper pattern that must match the source local's written wrapper.
    /// Ignored when `variant` is set.
    pub wrapper: ReturnWrapper,
    /// For `Variant(.., x, ..)` patterns of a workspace enum: the variant name.
    /// The bound name takes the declared type of field `variant_index` of that
    /// variant, on the scrutinee's type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default)]
    pub variant_index: usize,
    /// Enclosing closure, when the pattern is inside one.
    pub scope: Option<SourceScope>,
    /// Source byte start of the declaring node. Used only for same-scope
    /// shadowing precedence inside TypeEnv; never serialized into IR.
    pub decl_start: Option<usize>,
}

/// A declared struct field type, used to follow `owner.field.method()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldType {
    /// Struct name, normalized the same way as `LocalBinding::type_name`.
    pub owner_type: String,
    pub field: String,
    pub type_name: String,
    /// True when `type_name` is a declared generic type parameter of `owner_type`
    /// (e.g. field `inner: T` in `struct Wrap<T>`). Proof-only; no trait bounds solved.
    #[serde(default)]
    pub generic_param: bool,
    /// Position of `type_name` in the OWNER's declared generic parameter list
    /// (e.g. `0` for `T` in `struct Flip<U, T>` where field `left: T`).
    /// Declaration order can differ from field order; substitution must use
    /// this index, not the order fields happen to appear in the source.
    #[serde(default)]
    pub generic_index: Option<usize>,
}

/// Scope string used to build a unit's [`UnitId`].
///
/// `SemanticUnit` deliberately does not store scope (its fields are frozen by
/// `docs/JSON.md`), so the parser exports it separately for call resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitScope {
    /// The unit whose ID was derived with this scope.
    pub unit_id: UnitId,
    /// Raw scope string; empty when the unit was unscoped.
    pub scope: String,
    /// Receiver type for methods declared in an impl. Trait-impl methods have
    /// a `Type::Trait` identity scope, but Rust also lets callers write
    /// `Type::method()` when the trait is in scope. This carries the canonical
    /// type so `lore scan` can index that additional, unambiguous form.
    pub receiver_scope: Option<String>,
}

/// A `use` declaration imported into a file or inline module.
///
/// Parsed structurally from the `use_declaration` AST node, so single items,
/// arbitrary nested groups, `self`, `as` renames, and globs are all captured.
/// Resolution stays in `lore scan`; this type only records syntax.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UseDecl {
    /// Name bound in the file (last path segment or explicit `as` alias).
    /// Glob imports store the module name here for diagnostics only; callers
    /// must check [`UseDecl::is_glob`] before treating it as an alias.
    pub alias: String,
    /// Path segments as written, e.g. `["crate", "foo", "bar"]`.
    /// For a glob, this is the module being globbed, not an item.
    pub path: Vec<String>,
    /// `use path::*;` — every public item of `path` is imported.
    pub is_glob: bool,
    /// A visibility modifier was present (`pub use`, `pub(crate) use`, ...).
    /// Only these declarations may act as module re-exports.
    pub is_pub: bool,
    /// Inline-module scope where this `use` appeared, empty for file root.
    /// A `pub use` inside `mod api { ... }` belongs to `["api"]`, not the file.
    pub module_path: Vec<String>,
    /// True when the alias was written explicitly in source. Additive; not in IR/hash.
    #[serde(default)]
    pub alias_explicit: bool,
}

/// Written visibility of a module-level item. Only used to decide whether a
/// glob import can bring the item into another module; never a policy input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// No modifier, or `pub(self)`.
    #[default]
    Private,
    /// `pub`.
    Public,
    /// `pub(crate)`.
    Crate,
    /// `pub(super)`.
    Super,
    /// `pub(in path)`: the reachable set is not decided from syntax alone.
    Restricted,
}

/// Where a unit was declared and which names its own header binds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitNameFact {
    pub unit_id: UnitId,
    /// Inline `mod` path inside the file where the unit is declared.
    pub module_path: Vec<String>,
    pub visibility: Visibility,
    /// Generic type parameters in scope for this unit (its own plus those of
    /// an enclosing `impl`/`trait`). A type written with one of these names
    /// is a type variable, never a declared type.
    pub generic_params: Vec<String>,
    /// Enclosing `impl` or `trait` unit for a method.
    pub parent_id: Option<UnitId>,
    /// Trait bounds of the parameters in `generic_params`, from the generic
    /// list and `where` clauses of the unit and its enclosing `impl`.
    #[serde(default)]
    pub generic_bounds: Vec<GenericBound>,
}

/// A module-level name that is not a unit but still occupies the type or
/// value namespace (`type`, `union`, `const`, `static`, `extern crate`,
/// foreign items). It shadows glob imports and the prelude.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleShadow {
    pub module_path: Vec<String>,
    pub name: String,
}

/// A path-qualified name written inside a unit (`b::Config` records
/// `name = "Config"`, `path = ["b"]`). Lets resolution refuse a bare-name
/// reading of a type that was written with an explicit path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualifiedName {
    pub unit_id: UnitId,
    pub name: String,
    pub path: Vec<String>,
}

/// One `impl` header: the written self type, the written trait (if any) and
/// the module that wrote them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImplFact {
    pub impl_unit_id: UnitId,
    pub module_path: Vec<String>,
    /// Normalized self type head (`Wrap<T>` -> `Wrap`).
    pub type_name: String,
    /// Path written before the self type head (`b::Config` -> `["b"]`).
    pub type_path: Vec<String>,
    pub trait_name: Option<String>,
    pub trait_path: Vec<String>,
    /// Generic type parameters declared on the impl header.
    pub type_params: Vec<String>,
}

/// A `mod name;` declaration whose file is named by `#[path = "..."]`. Without
/// this the file's module path would be guessed from its location on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathMod {
    /// Inline module path of the declaration inside its file.
    pub module_path: Vec<String>,
    pub name: String,
    /// The attribute's string, as written.
    pub path: String,
}

/// Syntax facts used only for name binding. Additive; never part of IR or
/// `graph_hash`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameFacts {
    pub units: Vec<UnitNameFact>,
    pub shadows: Vec<ModuleShadow>,
    pub qualified: Vec<QualifiedName>,
    pub impls: Vec<ImplFact>,
    #[serde(default)]
    pub path_mods: Vec<PathMod>,
    /// Names defined by `macro_rules!` in this file.
    #[serde(default)]
    pub macro_rules: Vec<String>,
    /// Calls read from the arguments of std expression macros
    /// (`assert!(x.f())`): caller, call start byte, and every std macro name
    /// written around or inside that argument list. `lore scan` drops the
    /// call when the workspace defines a `macro_rules!` of one of those names.
    #[serde(default)]
    pub std_macro_calls: Vec<(UnitId, usize, Vec<String>)>,
}

/// How a [`PathReference`] was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    /// A path used as a value, not called: `let f = std::fs::remove_file;`.
    Path,
    /// A path written inside a macro invocation's tokens. Whether the macro
    /// evaluates it is not decided from syntax.
    MacroTokens,
    /// A method name called inside a macro invocation's tokens
    /// (`assert!(x.save())`). The receiver's type is not available, so the
    /// reference reaches every workspace method of that name.
    MacroMethod,
}

/// A path written in a body that is not the callee of a call expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathReference {
    pub caller_id: UnitId,
    pub qualifiers: Vec<String>,
    pub name: String,
    pub kind: ReferenceKind,
    pub scope: Option<SourceScope>,
    /// Start byte of the reference (of the macro invocation for macro tokens).
    pub start: usize,
}

/// A Go interface declaration: its name and the methods it lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoInterface {
    pub name: String,
    pub methods: Vec<String>,
    /// The interface embeds another type or a type set, so `methods` is a
    /// lower bound of its method set.
    pub has_embedded: bool,
}

/// Facts for the `reach` side table. Additive; never part of IR or
/// `graph_hash`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReachFacts {
    pub references: Vec<PathReference>,
    pub go_interfaces: Vec<GoInterface>,
    /// Import paths of Go dot-imports (`import . "os/exec"`), `/`-joined.
    pub go_dot_imports: Vec<String>,
}

/// Trait bounds written for one generic type parameter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenericBound {
    pub param: String,
    /// Head names of the bound traits (`S: Store + Send` -> `Store`, `Send`).
    pub traits: Vec<String>,
}

/// Output of one [`Parser::parse`] call.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParseResult {
    /// Extracted code entities, File unit first, then items in source order.
    pub units: Vec<SemanticUnit>,
    /// Relationships between those units (`Contains` in the MVP).
    pub edges: Vec<Edge>,
    /// `true` when tree-sitter reported a partial/error tree. Valid earlier
    /// items are still extracted; callers may surface this as a warning.
    pub partial: bool,
    /// Count of `unsafe fn`, `unsafe impl`, and `unsafe {}` blocks
    /// encountered in this file. Factual only; no severity implied.
    pub unsafe_count: u32,
    /// Trait impls that need project-wide resolution. Empty for backends
    /// that only emit same-file relationships.
    pub unresolved_impls: Vec<UnresolvedImpl>,
    /// Call expressions that need project-wide name resolution. Empty for
    /// backends that do not extract a call graph.
    pub unresolved_calls: Vec<UnresolvedCall>,
    /// Scopes of the emitted units, keyed by UnitId. Lets `lore scan` build
    /// `{scope}::{name}` indices without changing the frozen unit schema.
    pub unit_scopes: Vec<UnitScope>,
    /// File-level `use` declarations for alias-aware call resolution.
    pub use_decls: Vec<UseDecl>,
    /// `use` declarations inside function/method bodies, keyed by the
    /// enclosing unit. They are separate from `use_decls` so `UseDecl` stays
    /// a plain syntax record and local imports can shadow file-level ones.
    /// Body-local `use` declarations with their enclosing byte scope, so a
    /// closure-local alias cannot shadow calls outside that closure.
    pub local_use_decls: Vec<(UnitId, UseDecl, Option<SourceScope>)>,
    /// Explicitly typed locals (`let` annotations, parameters, `self`).
    /// Shallow syntax facts only: no inference from initializers.
    pub local_bindings: Vec<LocalBinding>,
    /// Declared struct field types, keyed by owner type and field name.
    pub field_types: Vec<FieldType>,
    /// Explicit return types written on function signatures.
    pub function_returns: Vec<FunctionReturn>,
    /// Locals awaiting a `FunctionReturn` fact; resolved in `lore scan`.
    pub return_bindings: Vec<ReturnBinding>,
    /// Written `Option<T>` inner types for typed locals.
    pub option_types: Vec<OptionType>,
    /// `Some(x)` patterns awaiting an `OptionType` fact; resolved in `lore scan`.
    pub pattern_bindings: Vec<PatternBinding>,
    /// Go package declaration name (`package foo`), when known. Additive; not in IR/hash.
    #[serde(default)]
    pub go_package_name: Option<String>,
    /// Name-binding facts (module paths, visibility, generics, shadows).
    /// Additive; not in IR/hash. Empty for backends that do not need them.
    #[serde(default)]
    pub name_facts: NameFacts,
    /// References, Go interfaces and dot-imports for the `reach` side table.
    #[serde(default)]
    pub reach_facts: ReachFacts,
}

impl ParseResult {
    /// Assemble a result. Insertion order is source order (deterministic).
    /// `partial` is `false`; the Rust backend sets it from `has_error()`.
    #[must_use]
    pub fn new(units: Vec<SemanticUnit>, edges: Vec<Edge>) -> Self {
        Self {
            units,
            edges,
            partial: false,
            unsafe_count: 0,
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
            go_package_name: None,
            name_facts: NameFacts::default(),
            reach_facts: ReachFacts::default(),
        }
    }
}

/// A pure extraction backend for one source language.
///
/// Implementations must be deterministic: the same `file_path` plus the
/// same `source` must always yield the same unit IDs and the same
/// unit/edge set. No I/O, no git, no network, no model calls.
pub trait Parser {
    /// Stable language tag, e.g. `"rust"`, `"python"`.
    fn language_name(&self) -> &'static str;

    /// Extract units and edges from one file's source text.
    ///
    /// `file_path` must be repository-relative (e.g. `"src/main.rs"`).
    fn parse(&self, file_path: &str, source: &str) -> Result<ParseResult, ParserError>;
}
