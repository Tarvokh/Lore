//! LORE IR error types.
//!
//! A single small error enum keeps failure modes explicit and lets all
//! crates in the workspace share one vocabulary. No anyhow, no boxing:
//! every variant is deterministic and serializable via `Display`.

use thiserror::Error;

/// All errors produced by the `lore-ir` crate.
#[derive(Debug, Error, PartialEq)]
pub enum LoreError {
    /// A required string field was empty after trimming.
    #[error("empty field: {0}")]
    EmptyField(&'static str),

    /// Reason confidence must be within `0.0..=1.0` (got `{0}`).
    #[error("confidence out of range (expected 0.0..=1.0, got {0})")]
    InvalidConfidence(f32),

    /// Developer email could not be used as a stable identity.
    #[error("invalid developer email: {0}")]
    InvalidEmail(String),

    /// An edge referenced a unit that is not present in the graph.
    #[error("unknown unit in graph: {0}")]
    UnknownUnit(String),

    /// A unit with the same [`crate::UnitId`] was inserted twice
    /// via an API that forbids overwriting.
    #[error("duplicate unit: {0}")]
    DuplicateUnit(String),

    /// A structurally identical edge already exists.
    #[error("duplicate edge: {0} -> {1}")]
    DuplicateEdge(String, String),

    /// Snapshot was built with an incompatible schema version.
    #[error("unsupported schema version: expected {expected}, got {found}")]
    UnsupportedSchemaVersion {
        /// Version this build of lore-ir understands.
        expected: u32,
        /// Version found on the payload.
        found: u32,
    },

    /// A path could not be used as a stable, root-relative identity.
    #[error("invalid relative path: {0}")]
    InvalidPath(String),

    /// JSON (de)serialization of IR types failed.
    #[error("serialization error: {0}")]
    Serialization(String),
}

impl From<serde_json::Error> for LoreError {
    fn from(err: serde_json::Error) -> Self {
        Self::Serialization(err.to_string())
    }
}
