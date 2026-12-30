//! Deterministic project-wide call resolution.
//!
//! Kept separate from filesystem walking and JSON assembly so every decision
//! can be tested and explained without touching the frozen IR.

mod binder;
mod evidence;
pub(crate) mod identity;
mod index;
mod keys;
mod resolve;
mod resolve_go;
mod types;

pub(crate) use evidence::{CallEvidence, FactLink, RefusalCode, Resolution};
#[cfg(test)]
pub(crate) use evidence::{Decision, LookupTier};
pub(crate) use identity::{metadata_target_defines_crate, CrateMap, CrateRef, CrateSource};
#[cfg(test)]
pub(crate) use resolve::resolve_project_wide_calls;
#[cfg(test)]
pub(crate) use resolve::resolve_project_wide_calls_with_crates;
pub(crate) use resolve::{resolve_project_wide, ReachEdge, ResolveFacts, ResolveOutput};

#[cfg(test)]
mod golden_tests;
