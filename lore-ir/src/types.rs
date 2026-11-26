//! Foundational IR types: stable identities, kinds, and hashes.
//!
//! # Determinism contract
//!
//! [`UnitId`], [`EdgeId`], [`DeveloperId`] and [`ContentHash`] are all
//! derived with SHA-256 over a canonical encoding of stable inputs.
//! They never use randomness, PIDs, timestamps, or `std::collections`
//! hashers (SipHash is seeded per-process and therefore unstable).
//!
//! Deliberately **excluded** from identity inputs:
//! - line / column numbers (they shift on every edit),
//! - absolute paths (they differ per machine),
//! - timestamps, random UUIDs.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

use crate::error::LoreError;

/// Current version of the serialized IR schema.
///
/// Bumped only on breaking changes to [`crate::SemanticUnit`],
/// [`crate::Edge`], or [`crate::Snapshot`]. Checked on snapshot load.
pub const SCHEMA_VERSION: u32 = 1;

/// The kind of a [`crate::SemanticUnit`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    /// A single source file (coarsest unit).
    File,
    /// A module / namespace / package.
    Module,
    /// A free function.
    Function,
    /// A method on a type / impl block.
    Method,
    /// A struct / class definition.
    Struct,
    /// An enum / sum-type definition.
    Enum,
    /// A trait / interface / protocol definition.
    Trait,
    /// An impl block.
    Impl,
    /// A named constant.
    Const,
    /// A type alias.
    TypeAlias,
    /// A macro / decorator definition.
    Macro,
}

impl fmt::Display for UnitKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::File => "file",
            Self::Module => "module",
            Self::Function => "function",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Impl => "impl",
            Self::Const => "const",
            Self::TypeAlias => "type_alias",
            Self::Macro => "macro",
        };
        write!(f, "{s}")
    }
}

/// The kind of a [`crate::Edge`] between two units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeKind {
    /// Lexical containment (`impl` contains `method`, file contains `function`).
    Contains,
    /// Static call edge.
    Calls,
    /// General use / reference (variable read, type mentioned in signature).
    Uses,
    /// Module import / `use` statement.
    Imports,
    /// `impl Trait for Type`.
    Implements,
    /// Inheritance / `extends` / trait bound that is subtyping-like.
    Extends,
    /// A test covers the target unit.
    TestedBy,
}

impl fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Contains => "contains",
            Self::Calls => "calls",
            Self::Uses => "uses",
            Self::Imports => "imports",
            Self::Implements => "implements",
            Self::Extends => "extends",
            Self::TestedBy => "tested_by",
        };
        write!(f, "{s}")
    }
}

/// Source language of a unit. Optional on [`crate::SemanticUnit`];
/// kept coarse on purpose (YAGNI — extend only when a parser needs it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    Rust,
    Python,
    TypeScript,
    JavaScript,
    Go,
    Unknown,
}

/// Deterministic identity of a [`crate::SemanticUnit`].
///
/// Derived as `hex(sha256("{kind}::{normalized_path}::{name}[::{scope}]"))`.
/// The optional `scope` disambiguates same-named units of the same kind in
/// one file (e.g. two `impl Foo` blocks) without resorting to line numbers.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UnitId(String);

impl UnitId {
    /// Derive an ID from stable parts. `file_path` is normalized
    /// (backslashes unified, leading `./` stripped, whitespace trimmed).
    pub fn from_stable_parts(kind: UnitKind, file_path: &str, name: &str) -> Self {
        Self::from_stable_parts_scoped(kind, file_path, name, None)
    }

    /// Same as [`Self::from_stable_parts`] plus a stable disambiguator
    /// (parent symbol name, trait path, overload signature, …).
    /// Prefer a *logical* scope over a line number.
    pub fn from_stable_parts_scoped(
        kind: UnitKind,
        file_path: &str,
        name: &str,
        scope: Option<&str>,
    ) -> Self {
        let path = normalize_path(file_path);
        let name = name.trim();
        let mut canonical = format!("{kind}::{path}::{name}");
        if let Some(scope) = scope {
            let scope = scope.trim();
            if !scope.is_empty() {
                canonical.push_str("::");
                canonical.push_str(scope);
            }
        }
        Self(hash_hex(canonical.as_bytes()))
    }

    /// Rehydrate an ID from storage. No validation beyond non-emptiness.
    pub fn from_hex(hex: impl Into<String>) -> Result<Self, LoreError> {
        let hex = hex.into();
        if hex.trim().is_empty() {
            return Err(LoreError::EmptyField("unit id"));
        }
        Ok(Self(hex))
    }

    /// Borrow the underlying hex string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for UnitId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<UnitId> for String {
    fn from(id: UnitId) -> Self {
        id.0
    }
}

/// Deterministic identity of a [`crate::Edge`].
///
/// Derived as `hex(sha256("{from}::{kind}::{to}"))`, so re-analyzing the
/// same relationship always yields the same ID.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EdgeId(String);

impl EdgeId {
    /// Derive an edge ID from its stable triple.
    pub fn from_parts(from: &UnitId, kind: EdgeKind, to: &UnitId) -> Self {
        let canonical = format!("{}::{kind}::{}", from.as_str(), to.as_str());
        Self(hash_hex(canonical.as_bytes()))
    }

    /// Borrow the underlying hex string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EdgeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Content hash of a unit's source text (normalized to `\n` line endings).
///
/// Used for change detection and snapshot digests — never as identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ContentHash(String);

impl ContentHash {
    /// Hash raw bytes (source text) deterministically.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        // Normalize CRLF -> LF so the same logical content hashes
        // identically on Windows and Unix checkouts.
        let normalized: Vec<u8> = {
            let mut out = Vec::with_capacity(bytes.len());
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                    out.push(b'\n');
                    i += 2;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            out
        };
        Self(hash_hex(&normalized))
    }

    /// Convenience wrapper for `&str` content.
    pub fn from_content(content: &str) -> Self {
        Self::from_bytes(content.as_bytes())
    }

    /// Borrow the underlying hex string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Deterministic identity of a developer.
///
/// Derived as `hex(sha256(lower(trim(email))))`. Email is the only stable
/// cross-machine key (names collide, git `user.name` varies).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeveloperId(String);

impl DeveloperId {
    /// Derive from an email address (case-insensitive, trimmed).
    pub fn from_email(email: &str) -> Result<Self, LoreError> {
        let normalized = email.trim().to_lowercase();
        if normalized.is_empty() || !normalized.contains('@') {
            return Err(LoreError::InvalidEmail(email.to_string()));
        }
        Ok(Self(hash_hex(normalized.as_bytes())))
    }

    /// Borrow the underlying hex string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeveloperId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A human behind the code. First-class entity: [`Reason`]s point at
/// [`DeveloperId`], and `lore-git` will resolve commit authors into these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Developer {
    /// Deterministic ID (see [`DeveloperId::from_email`]).
    pub id: DeveloperId,
    /// Display name, if known. Informational only — never part of the ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Canonical (lowercased, trimmed) email, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl Developer {
    /// Build a developer from an email plus an optional display name.
    pub fn new(email: &str, name: Option<String>) -> Result<Self, LoreError> {
        let id = DeveloperId::from_email(email)?;
        Ok(Self {
            id,
            name: name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()),
            email: Some(email.trim().to_lowercase()),
        })
    }
}

/// Normalize a file path for use in identity hashing.
///
/// Legacy helper kept for `UnitId` hashing. For strict identity use
/// [`canonicalize_relative`].
#[must_use]
pub fn normalize_path(path: &str) -> String {
    // Keep simple: delegate to canonicalize_relative when possible, fall
    // back to the old whitespace/slash collapse for absolute or empty
    // inputs that canonicalize would reject. This preserves existing
    // `UnitId` callers while the strict path is used for scan identity.
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    match canonicalize_relative(trimmed) {
        Ok(canon) => canon,
        Err(_) => {
            // For absolute or otherwise invalid identities, do minimal
            // slash/whitespace cleanup so hashing stays deterministic.
            let mut p = trimmed.replace('\\', "/");
            while let Some(s) = p.strip_prefix("./") {
                p = s.to_string();
            }
            let mut out = String::with_capacity(p.len());
            let mut prev_slash = false;
            for ch in p.chars() {
                if ch == '/' {
                    if !prev_slash {
                        out.push(ch);
                    }
                    prev_slash = true;
                } else {
                    out.push(ch);
                    prev_slash = false;
                }
            }
            out
        }
    }
}

/// Strictly normalize a repository-relative path for use in identity.
///
/// Pure component-stack algorithm using `std::path::Component`. No
/// filesystem access, no special-case string matches, no repo-specific
/// literals — 100% generic.
///
/// Rules:
/// - `\` is normalized to `/` before component iteration.
/// - `Component::Normal` pushes, `CurDir` is ignored,
///   `ParentDir` pops or Err (escape/underflow),
///   `RootDir`/`Prefix` is Err (must stay strictly relative).
/// - Empty result after processing is Err.
///
/// Never touches the filesystem: no `canonicalize`, no symlink resolution.
pub fn canonicalize_relative(path: &str) -> Result<String, LoreError> {
    use std::path::{Component, Path};
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(LoreError::EmptyField("file path"));
    }
    // Normalize Windows separators before component iteration.
    let slashed = trimmed.replace('\\', "/");
    // Generic drive-prefix check (e.g. `C:`) — Component::Prefix only
    // fires on Windows, so check lexically on all platforms.
    if slashed.len() >= 2
        && slashed.as_bytes()[0].is_ascii_alphabetic()
        && slashed.as_bytes()[1] == b':'
    {
        return Err(LoreError::InvalidPath(path.to_string()));
    }
    let p = Path::new(&slashed);
    let mut stack: Vec<String> = Vec::new();
    for comp in p.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {
                return Err(LoreError::InvalidPath(path.to_string()));
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return Err(LoreError::InvalidPath(format!(
                        "{path}: `..` escapes above the root"
                    )));
                }
            }
            Component::Normal(os) => {
                stack.push(os.to_string_lossy().into_owned());
            }
        }
    }
    if stack.is_empty() {
        return Err(LoreError::EmptyField("file path"));
    }
    Ok(stack.join("/"))
}

/// SHA-256 hex helper shared by all ID types.
fn hash_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_id_is_deterministic() {
        let a = UnitId::from_stable_parts(UnitKind::Function, "src/main.rs", "main");
        let b = UnitId::from_stable_parts(UnitKind::Function, "src/main.rs", "main");
        assert_eq!(a, b);
    }

    #[test]
    fn unit_id_ignores_path_noise_but_not_logic() {
        let a = UnitId::from_stable_parts(UnitKind::Function, "src/main.rs", "main");
        let b = UnitId::from_stable_parts(UnitKind::Function, "./src//main.rs", "main");
        assert_eq!(a, b);

        let c = UnitId::from_stable_parts(UnitKind::Function, "src/main.rs", "other");
        assert_ne!(a, c);

        let d = UnitId::from_stable_parts(UnitKind::Method, "src/main.rs", "main");
        assert_ne!(a, d);
    }

    #[test]
    fn developer_id_is_case_insensitive() {
        let a = DeveloperId::from_email("Ada@Example.com").unwrap();
        let b = DeveloperId::from_email("  ada@example.com ").unwrap();
        assert_eq!(a, b);
        assert!(DeveloperId::from_email("not-an-email").is_err());
    }

    #[test]
    fn content_hash_normalizes_crlf() {
        let a = ContentHash::from_content("fn main() {}\n");
        let b = ContentHash::from_content("fn main() {}\r\n");
        assert_eq!(a, b);
    }

    #[test]
    fn canonicalize_relative_unifies_equivalent_spellings() {
        // Pure Component stack: these four are the true equivalents.
        // The brief's `lore-ir/src/../lore-ir/src/types.rs` is lexically
        // `lore-ir/lore-ir/src/types.rs` (distinct) — the genuine
        // equivalent is `lore-ir/../lore-ir/src/types.rs`.
        let expected = "lore-ir/src/types.rs";
        for spelling in [
            "lore-ir/src/types.rs",
            "./lore-ir/src/types.rs",
            "lore-ir/src/./types.rs",
            "lore-ir/../lore-ir/src/types.rs",
            "lore-ir//src/types.rs",
        ] {
            assert_eq!(
                canonicalize_relative(spelling).unwrap(),
                expected,
                "{spelling}"
            );
        }
        // Distinct file, not an alias — must stay distinct.
        assert_eq!(
            canonicalize_relative("lore-ir/src/../lore-ir/src/types.rs").unwrap(),
            "lore-ir/lore-ir/src/types.rs"
        );
    }

    #[test]
    fn canonicalize_relative_converts_backslashes() {
        assert_eq!(
            canonicalize_relative("lore-ir\\src\\types.rs").unwrap(),
            "lore-ir/src/types.rs"
        );
    }

    #[test]
    fn canonicalize_relative_rejects_escapes_and_absolute() {
        // Pure stack: `lore-ir/src/../../outside.rs` is `outside.rs` (2 pops for 2 pushes, no underflow).
        assert_eq!(
            canonicalize_relative("lore-ir/src/../../outside.rs").unwrap(),
            "outside.rs"
        );
        assert!(canonicalize_relative("lore-ir/src/../../../outside.rs").is_err());
        assert!(canonicalize_relative("../../outside.rs").is_err());
        assert!(canonicalize_relative("../outside.rs").is_err());
        assert!(canonicalize_relative("..").is_err());
        assert!(canonicalize_relative(".").is_err());
        assert!(canonicalize_relative("a/..").is_err());
        assert!(canonicalize_relative("/abs/path.rs").is_err());
        assert!(canonicalize_relative("C:/win/path.rs").is_err());
        assert!(canonicalize_relative("   ").is_err());
    }

    #[test]
    fn canonicalize_relative_generic_stack() {
        assert_eq!(canonicalize_relative("a/b/../c/./d//e").unwrap(), "a/c/d/e");
    }
}
