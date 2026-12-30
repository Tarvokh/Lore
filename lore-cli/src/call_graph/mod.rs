//! Deterministic project-wide call resolution.
//!
//! Kept separate from filesystem walking and JSON assembly so every decision
//! can be tested and explained without touching the frozen IR.

mod binder;
mod evidence;
mod go_library;
pub(crate) mod identity;
mod index;
mod keys;
mod resolve;
mod resolve_go;
mod types;

#[cfg(test)]
pub(crate) use evidence::Decision;
pub(crate) use evidence::{CallEvidence, FactLink, LookupTier, RefusalCode, Resolution};
pub(crate) use identity::{metadata_target_defines_crate, CrateMap, CrateRef, CrateSource};
#[cfg(test)]
pub(crate) use resolve::resolve_project_wide_calls;
#[cfg(test)]
pub(crate) use resolve::resolve_project_wide_calls_with_crates;
pub(crate) use resolve::{resolve_project_wide, ReachEdge, ResolveFacts, ResolveOutput};
pub(crate) use resolve_go::GO_QUALIFIED_TYPE;

#[cfg(test)]
mod golden_tests;
