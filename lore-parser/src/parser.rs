//! The `Parser` trait: a pure, deterministic extraction engine.
//!
//! Input is always `(repository-relative file_path, source text)`.
//! Output is always [`ParseResult`] holding `lore-ir` units plus the
//! relationships between them as [`lore_ir::Edge`]s — never as dependency
//! lists embedded in a unit.

use lore_ir::{Edge, SemanticUnit};

use crate::error::ParserError;

/// Output of one [`Parser::parse`] call.
#[derive(Debug, Clone)]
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
