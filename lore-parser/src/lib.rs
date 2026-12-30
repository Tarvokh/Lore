//! `lore-parser`: pure, deterministic extraction engines.
//!
//! Each backend turns `(file_path, source text)` into `lore-ir` units and
//! edges. Backends never touch git, memory, or models — they only read
//! source and map it onto the shared [`lore_ir`] vocabulary.
//!
//! # Example
//!
//! ```rust
//! use lore_parser::{Parser, RustParser};
//!
//! let parser = RustParser::new();
//! let result = parser.parse("src/main.rs", "fn main() {}\n").unwrap();
//! assert!(result.units.iter().any(|u| u.name == "main"));
//! ```

mod error;
mod go;
mod parser;
mod rust;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Version of the language-agnostic frontend contract documented in
/// `docs/FRONTENDS.md`. Additive changes bump this only with a conformance
/// harness update; it is not part of any IR or scan-JSON identity.
pub const FRONTEND_CONTRACT_VERSION: u32 = 1;

pub use error::ParserError;
pub use go::{go_library_returns, GoLibraryReturn, GoParser};
pub use parser::{
    FieldType, FunctionReturn, GenericBound, GoInterface, ImplFact, LocalBinding, ModuleShadow,
    NameFacts, OptionType, ParseResult, Parser, PathMod, PathReference, PatternBinding,
    QualifiedName, ReachFacts, ReferenceKind, ReturnBinding, ReturnWrapper, SourceScope,
    TypeSource, UnitNameFact, UnitScope, UnresolvedCall, UnresolvedImpl, UseDecl, Visibility,
};
pub use rust::RustParser;
