//! `Reason`: the WHY behind a [`crate::SemanticUnit`].
//!
//! Reasons are first-class citizens in LORE. Every explanation of *why*
//! code exists the way it does — a doc comment, a commit message, a human
//! annotation, or a model inference — is stored as a structured [`Reason`]
//! with an explicit provenance ([`ReasonSource`]) and a calibrated
//! `confidence` in `0.0..=1.0`.

use serde::{Deserialize, Serialize};

use crate::error::LoreError;
use crate::types::DeveloperId;

/// Where a [`Reason`] came from. Provenance drives trust:
/// `Manual` > `Comment` > `CommitMessage` > `Inferred`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonSource {
    /// A doc / inline comment harvested by the parser.
    Comment,
    /// A commit message harvested by `lore-git`.
    CommitMessage,
    /// A human-written annotation (highest trust).
    Manual,
    /// Inferred by a model or heuristic (check `confidence` + `model_version`).
    Inferred,
}

/// A structured explanation of *why* a unit exists or is shaped as it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reason {
    /// Human-readable explanation (never empty).
    pub text: String,
    /// Provenance of this explanation.
    pub source: ReasonSource,
    /// Trust in `0.0..=1.0`. Conventions: Manual = 1.0, Comment ≈ 0.8,
    /// CommitMessage ≈ 0.6, Inferred = model-provided.
    pub confidence: f32,
    /// Model / heuristic version for `Inferred` reasons, e.g. `"lore-0.1"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_version: Option<String>,
    /// Who wrote / approved it, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<DeveloperId>,
}

impl Reason {
    /// Build a reason, validating `text` and `confidence`.
    ///
    /// No wall-clock is stored: reasons live inside [`crate::SemanticUnit`],
    /// and `docs/JSON.md` forbids wall-clock data in units.
    pub fn new(
        text: impl Into<String>,
        source: ReasonSource,
        confidence: f32,
        model_version: Option<String>,
        author: Option<DeveloperId>,
    ) -> Result<Self, LoreError> {
        let text = text.into();
        if text.trim().is_empty() {
            return Err(LoreError::EmptyField("reason text"));
        }
        if !(0.0..=1.0).contains(&confidence) {
            return Err(LoreError::InvalidConfidence(confidence));
        }
        Ok(Self {
            text,
            source,
            confidence,
            model_version: model_version.filter(|m| !m.trim().is_empty()),
            author,
        })
    }

    /// Human annotation. Confidence is fixed at `1.0`.
    pub fn manual(text: impl Into<String>, author: Option<DeveloperId>) -> Result<Self, LoreError> {
        Self::new(text, ReasonSource::Manual, 1.0, None, author)
    }

    /// Comment harvested by the parser. Confidence defaults to `0.8`.
    pub fn from_comment(text: impl Into<String>) -> Result<Self, LoreError> {
        Self::new(text, ReasonSource::Comment, 0.8, None, None)
    }

    /// Commit message harvested by `lore-git`. Confidence defaults to `0.6`.
    pub fn from_commit(
        text: impl Into<String>,
        author: Option<DeveloperId>,
    ) -> Result<Self, LoreError> {
        Self::new(
            text,
            ReasonSource::CommitMessage,
            0.6,
            None,
            author,
        )
    }

    /// Model / heuristic inference. Caller supplies `confidence` and `model_version`.
    pub fn inferred(
        text: impl Into<String>,
        confidence: f32,
        model_version: impl Into<String>,
    ) -> Result<Self, LoreError> {
        Self::new(
            text,
            ReasonSource::Inferred,
            confidence,
            Some(model_version.into()),
            None,
        )
    }

    /// Attach an author after construction (builder-style).
    #[must_use]
    pub fn with_author(mut self, author: DeveloperId) -> Self {
        self.author = Some(author);
        self
    }

    /// Attach a model version after construction (builder-style).
    #[must_use]
    pub fn with_model(mut self, version: impl Into<String>) -> Self {
        self.model_version = Some(version.into());
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_text_and_bad_confidence() {
        assert!(Reason::new("", ReasonSource::Manual, 1.0, None, None).is_err());
        assert!(Reason::new("why", ReasonSource::Inferred, 1.5, None, None).is_err());
        assert!(Reason::new("why", ReasonSource::Inferred, -0.1, None, None).is_err());
    }

    #[test]
    fn manual_defaults_to_full_confidence() {
        let r = Reason::manual("chosen for cache locality", None).unwrap();
        assert_eq!(r.confidence, 1.0);
        assert_eq!(r.source, ReasonSource::Manual);
    }

    #[test]
    fn reason_round_trips_through_json() {
        let r = Reason::inferred("likely a hot path", 0.72, "lore-0.1").unwrap();
        let json = serde_json::to_string(&r).unwrap();
        let back: Reason = serde_json::from_str(&json).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn reasons_contain_no_wall_clock() {
        // Regression: a Reason lives inside SemanticUnit, so identical
        // input must produce identical reasons regardless of when parsed.
        let a = Reason::from_comment("/// cached for speed").unwrap();
        let b = Reason::from_comment("/// cached for speed").unwrap();
        assert_eq!(a, b);
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("timestamp"));
    }

    #[test]
    fn old_reason_json_with_timestamp_is_ignored() {
        // Compatibility: docs/JSON.md requires readers to ignore unknown
        // fields, so pre-fix snapshots still deserialize.
        let json = r#"{"text":"cached","source":"comment","confidence":0.8,"timestamp":"2020-01-01T00:00:00Z"}"#;
        let reason: Reason = serde_json::from_str(json).unwrap();
        assert_eq!(reason.text, "cached");
        assert_eq!(reason.source, ReasonSource::Comment);
        assert!(!serde_json::to_string(&reason).unwrap().contains("timestamp"));
    }
}
