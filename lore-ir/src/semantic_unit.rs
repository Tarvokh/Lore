//! [`SemanticUnit`]: one meaningful code entity.
//!
//! A unit is *what* exists; [`crate::Reason`]s explain *why*.
//! Units deliberately own **no** dependency lists — relationships live as
//! [`crate::Edge`]s in the [`crate::ArchitectureGraph`]. This keeps the
//! live graph cheap to update and prevents the two classic bugs of embedded
//! adjacency lists: stale back-edges and double sources of truth.

use serde::{Deserialize, Serialize};

use crate::error::LoreError;
use crate::reason::Reason;
use crate::types::{normalize_path, ContentHash, Language, UnitId, UnitKind};

/// One meaningful code entity: a function, type, module, file, …
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticUnit {
    /// Deterministic ID: `hash(kind, file_path, name[, scope])`.
    /// See [`UnitId::from_stable_parts`].
    pub id: UnitId,
    /// Short name as written in source (`"main"`, `"OrderBook"`, …).
    pub name: String,
    /// What kind of entity this is.
    pub kind: UnitKind,
    /// Repository-relative, normalized path (`"src/main.rs"`).
    pub file_path: String,
    /// Source language, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    /// Hash of the unit's source text. Changes when the body changes,
    /// while [`Self::id`] stays stable — the basis for change detection.
    pub content_hash: ContentHash,
    /// Harvested documentation (doc comment), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documentation: Option<String>,
    /// WHY this unit exists / is shaped as it is. May be empty for
    /// freshly parsed units that no reason has been attached to yet.
    #[serde(default)]
    pub reasons: Vec<Reason>,
}

impl SemanticUnit {
    /// Create a unit, deriving [`Self::id`] deterministically from
    /// `(kind, file_path, name)` and [`Self::content_hash`] from `content`.
    ///
    /// - `file_path` should be repository-relative; it is normalized.
    /// - `content` is the unit's source text (or whole file for [`UnitKind::File`]).
    /// - No line numbers are taken, so edits elsewhere in the file do not
    ///   change the ID.
    pub fn new(
        kind: UnitKind,
        file_path: impl Into<String>,
        name: impl Into<String>,
        content: &str,
    ) -> Result<Self, LoreError> {
        Self::new_scoped(kind, file_path, name, content, None)
    }

    /// Same as [`Self::new`] plus a stable scope string to disambiguate
    /// same-named units of the same kind in one file
    /// (e.g. parent type name for two `impl Foo` blocks).
    pub fn new_scoped(
        kind: UnitKind,
        file_path: impl Into<String>,
        name: impl Into<String>,
        content: &str,
        scope: Option<&str>,
    ) -> Result<Self, LoreError> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err(LoreError::EmptyField("unit name"));
        }
        let file_path = normalize_path(&file_path.into());
        if file_path.is_empty() {
            return Err(LoreError::EmptyField("file path"));
        }
        let id = UnitId::from_stable_parts_scoped(kind, &file_path, &name, scope);
        Ok(Self {
            id,
            name,
            kind,
            file_path,
            language: None,
            content_hash: ContentHash::from_content(content),
            documentation: None,
            reasons: Vec::new(),
        })
    }

    /// Attach a reason (the WHY). Returns `&mut Self` for chaining.
    pub fn add_reason(&mut self, reason: Reason) -> &mut Self {
        self.reasons.push(reason);
        self
    }

    /// Attach documentation text. Empty / blank docs clear the field.
    pub fn set_documentation(&mut self, docs: impl Into<String>) -> &mut Self {
        let docs = docs.into();
        self.documentation = if docs.trim().is_empty() {
            None
        } else {
            Some(docs)
        };
        self
    }

    /// Set the source language.
    pub fn set_language(&mut self, language: Language) -> &mut Self {
        self.language = Some(language);
        self
    }

    /// Refresh the content hash after the source text changed.
    /// The [`Self::id`] is untouched — stability across edits is the point.
    pub fn refresh_content(&mut self, new_content: &str) -> bool {
        let next = ContentHash::from_content(new_content);
        if next == self.content_hash {
            false
        } else {
            self.content_hash = next;
            true
        }
    }

    /// Highest-confidence reason, if any. Useful for summaries.
    #[must_use]
    pub fn primary_reason(&self) -> Option<&Reason> {
        self.reasons
            .iter()
            .max_by(|a, b| a.confidence.total_cmp(&b.confidence))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_stable_across_content_change() {
        let mut u = SemanticUnit::new(UnitKind::Function, "src/a.rs", "run", "v1").unwrap();
        let id_before = u.id.clone();
        assert!(u.refresh_content("v2 — edited body"));
        assert_eq!(u.id, id_before, "ID must survive body edits");
        assert!(!u.refresh_content("v2 — edited body"));
    }

    #[test]
    fn scoped_ids_disambiguate() {
        let a = SemanticUnit::new_scoped(
            UnitKind::Impl,
            "src/a.rs",
            "Foo",
            "",
            Some("trait-A"),
        )
        .unwrap();
        let b = SemanticUnit::new_scoped(
            UnitKind::Impl,
            "src/a.rs",
            "Foo",
            "",
            Some("trait-B"),
        )
        .unwrap();
        assert_ne!(a.id, b.id);
    }

    #[test]
    fn rejects_empty_name_and_path() {
        assert!(SemanticUnit::new(UnitKind::Function, "src/a.rs", "  ", "x").is_err());
        assert!(SemanticUnit::new(UnitKind::Function, "   ", "run", "x").is_err());
    }
}
