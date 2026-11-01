//! Error types for `lore-parser`.

use lore_ir::LoreError;
use thiserror::Error;

/// All errors produced by the `lore-parser` crate.
#[derive(Debug, Error)]
pub enum ParserError {
    /// Either `file_path` or `source` was empty after trimming.
    #[error("empty input: file path and source must both be non-empty")]
    EmptyInput,

    /// The tree-sitter grammar could not be loaded into the parser.
    #[error("failed to initialize Rust language: {0}")]
    LanguageInit(String),

    /// tree-sitter returned no tree at all (not a partial tree — no tree).
    /// Partial trees with ERROR nodes are still walked, never rejected here.
    #[error("parse failed: {0}")]
    ParseFailed(String),

    /// A harvested item could not be mapped onto a valid `lore-ir` unit.
    /// Carries the underlying IR validation error.
    #[error("invalid unit: {0}")]
    InvalidUnit(#[from] LoreError),
}
