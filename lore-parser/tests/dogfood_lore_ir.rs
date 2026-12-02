//! Dogfood test: parse the real `lore-ir/src/types.rs` file and prove
//! `lore-parser` extracts valid `lore-ir` data from production Rust code.

use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;

use lore_ir::{EdgeKind, Language, ReasonSource, UnitKind};
use lore_parser::{Parser, RustParser};

const REL_PATH: &str = "lore-ir/src/types.rs";

fn parse_types_rs() -> (String, lore_parser::ParseResult) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../lore-ir/src/types.rs");
    let source = fs::read_to_string(&path).expect("lore-ir/src/types.rs must exist");
    let parser = RustParser::new();
    let result = parser
        .parse(REL_PATH, &source)
        .expect("parse must succeed on valid Rust code");
    (source, result)
}

#[test]
fn dogfood_lore_ir_types() {
    let (_source, result) = parse_types_rs();

    // -- structure -------------------------------------------------------
    assert!(!result.units.is_empty(), "units must not be empty");
    let file_units: Vec<_> = result
        .units
        .iter()
        .filter(|u| u.kind == UnitKind::File)
        .collect();
    assert_eq!(file_units.len(), 1, "exactly one File unit expected");
    assert_eq!(file_units[0].file_path, REL_PATH);
    assert!(result.units.len() >= 8, "expected at least 8 units");

    // -- quality ----------------------------------------------------------
    for u in &result.units {
        assert_eq!(
            u.language,
            Some(Language::Rust),
            "unit {:?} must be Language::Rust",
            u.name
        );
        assert!(!u.name.trim().is_empty(), "unit name must be non-empty");
        assert!(
            !u.content_hash.as_str().is_empty(),
            "unit {:?} must have a content hash",
            u.name
        );
        assert_eq!(
            u.file_path, REL_PATH,
            "unit {:?} must carry the repo-relative path",
            u.name
        );
    }

    // -- reasons -----------------------------------------------------------
    assert!(
        result.units.iter().any(|u| !u.reasons.is_empty()),
        "at least one unit must carry a reason"
    );
    assert!(
        result
            .units
            .iter()
            .flat_map(|u| &u.reasons)
            .any(|r| r.source == ReasonSource::Comment),
        "at least one Comment reason expected"
    );
    for u in &result.units {
        for r in &u.reasons {
            assert!(!r.text.trim().is_empty(), "reason text must be non-empty");
            assert!(
                (0.0..=1.0).contains(&r.confidence),
                "reason confidence out of range"
            );
        }
        if !u.reasons.is_empty() {
            assert!(
                u.documentation.is_some(),
                "unit {:?} with reasons must also have documentation",
                u.name
            );
        }
    }

    // -- edges --------------------------------------------------------------
    assert!(!result.edges.is_empty(), "edges must not be empty");
    let ids: HashSet<&str> = result.units.iter().map(|u| u.id.as_str()).collect();
    for e in &result.edges {
        assert_eq!(e.kind, EdgeKind::Contains, "MVP edges are Contains only");
        assert!(
            ids.contains(e.from.as_str()),
            "edge source must be an extracted unit"
        );
        assert!(
            ids.contains(e.to.as_str()),
            "edge target must be an extracted unit"
        );
    }

    // -- determinism ---------------------------------------------------------
    let source = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../lore-ir/src/types.rs"),
    )
    .expect("lore-ir/src/types.rs must exist");
    let second = RustParser::new()
        .parse(REL_PATH, &source)
        .expect("second parse must succeed");

    let ids_of = |r: &lore_parser::ParseResult| {
        r.units
            .iter()
            .map(|u| u.id.as_str().to_string())
            .collect::<Vec<_>>()
    };
    let triples_of = |r: &lore_parser::ParseResult| {
        r.edges
            .iter()
            .map(|e| {
                (
                    e.from.as_str().to_string(),
                    e.to.as_str().to_string(),
                    e.kind,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids_of(&result),
        ids_of(&second),
        "unit ids must match in order"
    );
    assert_eq!(
        triples_of(&result),
        triples_of(&second),
        "edge triples must match in order"
    );
}
