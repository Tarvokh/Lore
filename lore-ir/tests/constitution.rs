//! Executable form of `docs/JSON.md`.
//!
//! The contract used to live only in prose. These tests make the rules fail
//! automatically instead of relying on a reviewer remembering them. In
//! particular, "FORBIDDEN: putting wall-clock into units" is checked both on
//! the serialized JSON and on the sources that define unit-bearing types.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use lore_ir::{DeveloperId, Edge, EdgeKind, Language, Reason, SemanticUnit, UnitKind};
use serde_json::{json, Value};

/// Field names of a fully populated `SemanticUnit`. Adding, renaming or
/// removing one is a breaking change under `docs/JSON.md`.
const UNIT_FIELDS: [&str; 8] = [
    "id",
    "kind",
    "name",
    "file_path",
    "language",
    "content_hash",
    "documentation",
    "reasons",
];

/// Field names of a fully populated `Reason`. Reasons live inside units, so
/// their field names are part of the unit contract too.
const REASON_FIELDS: [&str; 5] = ["text", "source", "confidence", "model_version", "author"];

/// No wall-clock / random field may appear anywhere inside a unit.
const FORBIDDEN_FIELDS: [&str; 8] = [
    "timestamp",
    "created_at",
    "updated_at",
    "generated_at",
    "recorded_at",
    "wall_clock",
    "wallclock",
    "now",
];

fn collect_keys(value: &Value, keys: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                keys.insert(key.clone());
                collect_keys(child, keys);
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_keys(child, keys);
            }
        }
        _ => {}
    }
}

fn sample_unit() -> SemanticUnit {
    let author = DeveloperId::from_email("ada@example.com").unwrap();
    let mut unit = SemanticUnit::new(
        UnitKind::Function,
        "src/cache.rs",
        "get",
        "fn get() -> u8 { 1 }",
    )
    .unwrap();
    unit.set_language(Language::Rust);
    unit.set_documentation("/// cached for speed");
    unit.add_reason(Reason::manual("keep lock-free", Some(author.clone())).unwrap());
    unit.add_reason(Reason::from_comment("/// cached for speed").unwrap());
    unit.add_reason(Reason::from_commit("introduce cache", Some(author)).unwrap());
    unit.add_reason(Reason::inferred("likely hot path", 0.72, "lore-0.1").unwrap());
    unit
}

#[test]
fn unit_field_names_are_frozen() {
    let value = serde_json::to_value(sample_unit()).unwrap();
    let actual: BTreeSet<String> = value
        .as_object()
        .expect("unit must serialize to an object")
        .keys()
        .cloned()
        .collect();
    let expected: BTreeSet<String> = UNIT_FIELDS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        actual, expected,
        "unit field names are part of the JSON contract"
    );
}

#[test]
fn reason_field_names_are_frozen() {
    let reason = Reason::inferred("likely hot path", 0.72, "lore-0.1")
        .unwrap()
        .with_author(DeveloperId::from_email("ada@example.com").unwrap());
    let value = serde_json::to_value(reason).unwrap();
    let actual: BTreeSet<String> = value
        .as_object()
        .expect("reason must serialize to an object")
        .keys()
        .cloned()
        .collect();
    let expected: BTreeSet<String> = REASON_FIELDS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        actual, expected,
        "reason field names are part of the unit contract"
    );
}

#[test]
fn units_contain_no_wall_clock_fields_at_any_depth() {
    let value = serde_json::to_value(sample_unit()).unwrap();
    let mut keys = BTreeSet::new();
    collect_keys(&value, &mut keys);
    for forbidden in FORBIDDEN_FIELDS {
        assert!(
            !keys.contains(forbidden),
            "docs/JSON.md forbids wall-clock field {forbidden:?} inside a unit; found keys: {keys:?}"
        );
    }
}

#[test]
fn deterministic_sources_have_no_wall_clock_or_randomness() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Snapshot stamps and IDs are part of the deterministic state too:
    // `memory.rs` must not reintroduce wall-clock or randomness there.
    for rel in [
        "src/reason.rs",
        "src/memory.rs",
        "src/semantic_unit.rs",
        "src/types.rs",
    ] {
        let source = fs::read_to_string(root.join(rel)).unwrap();
        for token in [
            "Utc::now",
            "Local::now",
            "SystemTime",
            "std::time",
            "rand::",
            "thread_rng",
            "process::id",
        ] {
            assert!(
                !source.contains(token),
                "{rel} uses forbidden non-deterministic source token {token:?}"
            );
        }
    }
}

#[test]
fn readers_ignore_unknown_fields_including_old_timestamps() {
    let original = sample_unit();
    let mut value = serde_json::to_value(&original).unwrap();
    let object = value.as_object_mut().unwrap();
    object.insert("timestamp".to_string(), json!("2020-01-01T00:00:00Z"));
    object.insert("created_at".to_string(), json!(1_577_836_800));
    object.insert("future_field".to_string(), json!({"nested": "ignored"}));

    let back: SemanticUnit = serde_json::from_value(value).unwrap();
    assert_eq!(back, original, "unknown fields must not change a unit");
}

#[test]
fn identities_are_plain_fixed_width_hex_not_timestamps() {
    let unit = sample_unit();
    for hex in [unit.id.as_str(), unit.content_hash.as_str()] {
        assert_eq!(hex.len(), 64, "identity must be SHA-256 hex");
        assert!(
            hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "identity must be plain hex: {hex}"
        );
    }
    let other =
        SemanticUnit::new(UnitKind::Function, "src/cache.rs", "set", "fn set() {}").unwrap();
    let edge = Edge::new(unit.id.clone(), other.id, EdgeKind::Contains);
    assert_eq!(edge.id.as_str().len(), 64);
    assert!(edge.id.as_str().bytes().all(|b| b.is_ascii_hexdigit()));
}
