//! Proof that `Parser` is language-agnostic.
//!
//! This is deliberately NOT a Python parser. It is a tiny, non-tree-sitter
//! backend that implements the exact same trait the Python backend will
//! implement. If this compiles and passes without touching `lore-ir` or the
//! `Parser` trait, the abstraction is real rather than rust-shaped.

use lore_ir::{Edge, EdgeKind, Language, SemanticUnit, UnitKind};
use lore_parser::{GoParser, ParseResult, Parser, ParserError};

struct LineParser;

impl Parser for LineParser {
    fn language_name(&self) -> &'static str {
        "lines"
    }

    fn parse(&self, file_path: &str, source: &str) -> Result<ParseResult, ParserError> {
        if file_path.trim().is_empty() || source.trim().is_empty() {
            return Err(ParserError::EmptyInput);
        }

        let file = SemanticUnit::new(UnitKind::File, file_path, file_path, source)?;
        let file_id = file.id.clone();
        let mut units = vec![file];
        let mut edges = Vec::new();

        for line in source.lines() {
            let text = line.trim();
            if let Some(name) = text.strip_prefix("def ") {
                let name = name.trim().trim_end_matches(':').trim();
                if name.is_empty() {
                    continue;
                }
                let mut unit = SemanticUnit::new(UnitKind::Function, file_path, name, text)?;
                unit.set_language(Language::Unknown);
                edges.push(Edge::new(
                    file_id.clone(),
                    unit.id.clone(),
                    EdgeKind::Contains,
                ));
                units.push(unit);
            }
        }

        Ok(ParseResult::new(units, edges))
    }
}

fn ids(result: &ParseResult) -> Vec<String> {
    result
        .units
        .iter()
        .map(|u| u.id.as_str().to_string())
        .collect()
}

fn edge_ids(result: &ParseResult) -> Vec<String> {
    result
        .edges
        .iter()
        .map(|e| e.id.as_str().to_string())
        .collect()
}

#[test]
fn a_non_rust_backend_implements_the_trait() {
    let backend = LineParser;
    let result = backend
        .parse("src/math.lines", "def add():\n  pass\n")
        .unwrap();
    assert_eq!(backend.language_name(), "lines");
    assert_eq!(result.units.len(), 2, "file unit + one function unit");
    assert_eq!(result.edges.len(), 1);
    assert_eq!(result.edges[0].kind, EdgeKind::Contains);
}

#[test]
fn a_second_backend_is_deterministic() {
    let backend = LineParser;
    let source = "def add():\n  pass\ndef sub():\n  pass\n";
    let first = backend.parse("src/math.lines", source).unwrap();
    let second = backend.parse("src/math.lines", source).unwrap();
    assert_eq!(ids(&first), ids(&second));
    assert_eq!(edge_ids(&first), edge_ids(&second));
}

#[test]
fn identity_is_scoped_to_path_not_to_the_backend() {
    let backend = LineParser;
    let a = backend
        .parse("src/a.lines", "def run():\n  pass\n")
        .unwrap();
    let b = backend
        .parse("src/b.lines", "def run():\n  pass\n")
        .unwrap();
    assert_ne!(
        ids(&a),
        ids(&b),
        "same symbol in a different path is a different unit"
    );
}

#[test]
fn trait_is_object_safe_for_future_backends() {
    // The CLI will hold backends behind `Box<dyn Parser>` (or a registry).
    let backend: Box<dyn Parser> = Box::new(LineParser);
    let result = backend
        .parse("src/main.lines", "def main():\n  pass\n")
        .unwrap();
    assert_eq!(backend.language_name(), "lines");
    assert_eq!(result.units.len(), 2);
}

#[test]
fn empty_input_uses_the_shared_typed_error() {
    let result = LineParser.parse("src/empty.lines", "   \n");
    assert!(matches!(result, Err(ParserError::EmptyInput)));
}

#[test]
fn parse_result_new_is_clean() {
    let result = ParseResult::new(Vec::new(), Vec::new());
    assert!(!result.partial);
    assert_eq!(result.unsafe_count, 0);
}

#[test]
fn go_backend_extracts_written_facts_only() {
    let parser = GoParser::new();
    assert_eq!(parser.language_name(), "go");
    let result = parser
        .parse(
            "src/x.go",
            r#"package foo
import "fmt"
type T struct { x int }
func (r T) M(a int) int { fmt.Println(a); r.M(a); return a }
func free(b T) { var c T; b.M(1); c.M(2) }
"#,
        )
        .expect("go parse")
        .to_owned();

    assert!(result
        .units
        .iter()
        .any(|u| u.name == "M" && u.kind == UnitKind::Method));
    assert!(result
        .field_types
        .iter()
        .any(|f| f.owner_type == "T" && f.field == "x"));
    assert!(result
        .local_bindings
        .iter()
        .any(|b| b.name == "b" && b.type_name == "T"));
    // `var c T` is a written type, not initializer inference.
    assert!(result
        .local_bindings
        .iter()
        .any(|b| b.name == "c" && b.type_name == "T"));
    assert!(!result.unresolved_calls.is_empty());
    assert!(result.use_decls.iter().any(|u| u.alias == "fmt"));
}

#[test]
fn go_backend_is_deterministic() {
    let source = "package p\nfunc f(a int) { var b int; b = a }\n";
    let a = GoParser::new().parse("src/p.go", source).unwrap();
    let b = GoParser::new().parse("src/p.go", source).unwrap();
    assert_eq!(
        serde_json::to_string(&a).unwrap(),
        serde_json::to_string(&b).unwrap()
    );
}

#[test]
fn go_backend_units_are_path_scoped() {
    let parser = GoParser::new();
    let source = "package p\ntype T struct{}\nfunc (r T) M() {}\nfunc F() {}\n";
    let a = parser.parse("src/a.go", source).unwrap();
    let b = parser.parse("src/b.go", source).unwrap();

    for (path, result) in [("src/a.go", &a), ("src/b.go", &b)] {
        for unit in &result.units {
            assert_eq!(
                unit.file_path, path,
                "Go unit {} must keep its real file_path, got {}",
                unit.name, unit.file_path
            );
        }
    }

    let a_ids: Vec<_> = a.units.iter().map(|u| u.id.as_str().to_string()).collect();
    let b_ids: Vec<_> = b.units.iter().map(|u| u.id.as_str().to_string()).collect();
    assert_ne!(
        a_ids, b_ids,
        "same Go source in different paths must produce different unit IDs"
    );
}

#[test]
fn go_backend_grouped_imports_extract_all_specs() {
    let parser = GoParser::new();
    let result = parser
        .parse(
            "src/x.go",
            r#"package p
import (
    "fmt"
    s "strings"
)
func f() {}
"#,
        )
        .unwrap();
    let aliases: Vec<_> = result.use_decls.iter().map(|u| u.alias.as_str()).collect();
    assert!(aliases.contains(&"fmt"), "missing fmt: {aliases:?}");
    assert!(
        aliases.contains(&"s"),
        "missing aliased strings import: {aliases:?}"
    );
}

#[test]
fn go_backend_dot_and_blank_imports_are_not_aliased_as_packages() {
    let parser = GoParser::new();
    let result = parser
        .parse(
            "src/x.go",
            r#"package p
import (
    . "math"
    _ "embed"
    "fmt"
)
func f() {}
"#,
        )
        .unwrap();
    let aliases: Vec<_> = result.use_decls.iter().map(|u| u.alias.as_str()).collect();
    assert!(
        aliases.contains(&"fmt"),
        "normal import missing: {aliases:?}"
    );
    assert!(
        !aliases.contains(&"math") && !aliases.contains(&"."),
        "dot import must not become a package alias: {aliases:?}"
    );
    assert!(
        !aliases.contains(&"_") && !aliases.contains(&"embed"),
        "blank import must not become a package alias: {aliases:?}"
    );
}
