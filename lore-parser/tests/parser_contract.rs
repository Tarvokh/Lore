//! Proof that `Parser` is language-agnostic.
//!
//! This is deliberately NOT a Python parser. It is a tiny, non-tree-sitter
//! backend that implements the exact same trait the Python backend will
//! implement. If this compiles and passes without touching `lore-ir` or the
//! `Parser` trait, the abstraction is real rather than rust-shaped.

use lore_ir::{Edge, EdgeKind, Language, SemanticUnit, UnitKind};
use lore_parser::{ParseResult, Parser, ParserError};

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
