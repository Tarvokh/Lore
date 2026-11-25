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
mod parser;
mod rust;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub use error::ParserError;
pub use parser::{
    FieldType, FunctionReturn, LocalBinding, OptionType, ParseResult, Parser, PatternBinding,
    ReturnBinding, ReturnWrapper, SourceScope, TypeSource, UnitScope, UnresolvedCall,
    UnresolvedImpl, UseDecl,
};
pub use rust::RustParser;
