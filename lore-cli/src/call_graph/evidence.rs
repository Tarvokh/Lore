//! Side-channel decision recording.
//!
//! This data is deliberately outside `SemanticUnit`, `Edge`, and `graph_hash`.
//! It exists to make every resolution decision auditable without changing the
//! frozen IR. Nothing here is a hint for resolution: evidence records what the
//! deterministic lookup already did.

use super::identity::CrateSource;

/// Why one unresolved call ended in a particular state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    /// Exactly one candidate remained and a `Calls` edge was emitted.
    Edge,
    /// No index key produced a candidate.
    NoCandidates,
    /// More than one candidate remained; LORE stays conservative.
    Ambiguous,
    /// The unique candidate was the caller itself; recursion is not an
    /// architectural dependency.
    Recursive,
}

impl Decision {
    /// Preserve the frozen baseline dump vocabulary exactly.
    pub(crate) fn as_baseline_str(self) -> &'static str {
        match self {
            Self::Edge => "edge",
            Self::NoCandidates | Self::Ambiguous => "no_edge",
            Self::Recursive => "recursive",
        }
    }
}

/// How confidently a call was resolved, independent of whether an edge was
/// emitted. `heuristic` means the receiver type was unavailable and the call
/// matched a unique bare function name (`x.add()` -> the only `add` in scope).
/// It is a deliberate syntax-only guess, not a proven architectural fact.
/// `inferred` means the receiver type came from an explicit syntax fact
/// (annotation, parameter, `impl` receiver, or struct field) — still not a
/// full Rust type proof, but evidence-backed rather than a name guess.
/// `refused` means the bare-name guess was deliberately not attempted because
/// the untyped receiver was a complex expression (a chain or call), where a
/// same-named local function is usually unrelated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Resolution {
    /// Resolved through an explicit path, module scope, alias, or re-export.
    Exact,
    /// Field call anchored by a shallow, syntax-derived receiver type.
    Inferred,
    /// Resolved by unique bare name because the receiver type is unknown and
    /// the receiver text is a plain name.
    Heuristic,
    /// No receiver type, and the receiver was too complex for a name guess.
    Refused,
}

/// What actually connects a call site to a recovered type. This is a separate
/// axis from `resolution`: the type may be written literally while the link to
/// the specific signature is only a uniqueness proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FactLink {
    /// The type name is written in the construct that produced the fact.
    Literal,
    /// The type is written, but reached through a written alias or pattern.
    DerivedLiteral,
    /// The type is written on a signature chosen only because its name is
    /// unique in the workspace. A second same-named function removes the fact.
    UniqueName,
    /// No receiver type fact exists (explicit path, heuristic, or refused).
    None,
}

impl FactLink {
    /// Derive the link kind from the already-recorded receiver source. Keeping
    /// this derivation here avoids a second, drift-prone classification.
    pub(crate) fn from_source(source: Option<&str>) -> Self {
        match source {
            None => Self::None,
            Some("return_type") => Self::UniqueName,
            Some("alias") | Some("option_pattern") => Self::DerivedLiteral,
            Some(_) => Self::Literal,
        }
    }
}

/// Machine-readable reason for a no-edge decision. Additive, deterministic,
/// and derived from evidence; never a suggested edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RefusalCode {
    ComplexReceiverUntyped,
    ReceiverTypeMissing,
    StdMethodUntypedReceiver,
    ReceiverTypeConflict,
    ReceiverTypeUnproven,
    LocalBindingShadowsCallee,
    ScheduledCallNotDirect,
    AmbiguousCandidates,
    TypedTargetNotFound,
    TargetNotFound,
    /// Candidates existed by name, but the written name does not bind to any
    /// of them under Rust's lookup order.
    NameNotBound,
    RecursiveSelfCall,
}

/// Missing proof fact category. Describes what is absent, never what edge to add.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MissingFact {
    ReceiverType,
    ConcreteReceiverType,
    UniqueTarget,
    NonDynamicDispatch,
    LocalScope,
    Target,
    NoneProvable,
}

/// The lookup tier that produced a candidate set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LookupTier {
    /// `obj.method()` with no usable receiver type: unique bare name only.
    #[allow(dead_code)]
    FieldBareName,
    /// The same call, but the receiver was a complex expression, so no name
    /// lookup was attempted and no edge can be emitted.
    FieldBareNameRefused,
    /// Receiver was resolved to a binding, but its type could not be proven.
    FieldReceiverUnprovenRefused,
    /// Simple receiver with no proven type fact: unique-name heuristic is
    /// intentionally refused to avoid false-positive edges.
    FieldNoReceiverTypeRefused,
    /// The receiver is plain but the callee is a ubiquitous std-collection
    /// method name, so a same-named local method is not evidence.
    FieldStdNameRefused,
    /// `go`/`defer` scheduled call: no proven direct call edge.
    ScheduledRefused,
    /// `foo()` with no alias: unique bare name.
    BareName,
    /// The written path was resolved by name binding (module items, `use`
    /// declarations and visible glob imports) to one declared function.
    NameBinding,
    /// Name binding removed candidates: the written name is bound to a local,
    /// a type variable, the prelude or an external item, not to them.
    NameBindingRefused,
    /// A local binding in scope shadows the callee name; bare package
    /// resolution is refused to avoid misbinding to a package symbol.
    LocalBindingRefused,
    /// A file-local or module `use` alias used as the callee.
    UseAliasPath,
    /// Fallback to the imported item's own name after a `use` path missed.
    /// Retained for schema vocabulary stability; no longer emitted under strict Rust visibility.
    #[allow(dead_code)]
    UseAliasTarget,
    /// An alias used as a qualifier, e.g. `u::helper()`.
    AliasQualifierPath,
    /// A root marker (`crate::`, or `self::` / `super::` that pops to the
    /// root) resolved against the caller's crate root.
    CrateRoot,
    /// Caller-crate-qualified scoped key.
    CallerCratePath,
    /// Exact as-written scoped key.
    WrittenPath,
    /// Legacy suffix of the written scope.
    ScopeSuffix,
    /// Named public re-export chain.
    ReexportNamed,
    /// Glob public re-export chain.
    ReexportGlob,
    /// Receiver type from a `let` annotation.
    ReceiverAnnotation,
    /// Receiver type from a typed function parameter.
    ReceiverParameter,
    /// Receiver type from an `impl` header (`self` / `Self`).
    ReceiverImplSelf,
    /// Receiver type reached through a declared struct field.
    ReceiverStructField,
    /// Receiver type written in a `let x = Foo::new()` constructor path.
    ReceiverConstructor,
    /// Receiver type from an uppercase path-only candidate, proven by graph Struct/Enum.
    ReceiverUnitStructPath,
    /// Receiver type from a uniquely named function's written return type.
    ReceiverReturnType,
    /// Receiver type copied from a written `y.clone()` source local.
    ReceiverAlias,
    /// Receiver type from `Some(x)` over a written `Option<T>` local.
    ReceiverOptionPattern,
    /// Generic base type fallback: `Wrap<A>` matched methods written on
    /// `impl<T> Wrap<T>` or a narrow `impl<T> Trait for Wrap<T>`. Only used
    /// when the exact `Wrap<A>::method` key had no candidates.
    ReceiverGenericBase,
    /// The same local carries two different written types. This is a known
    /// conflict, not an absent fact, so no name guess is attempted.
    ReceiverConflict,
}

/// One attempted lookup. Empty attempts are recorded too, so a reader can see
/// that LORE searched a tier and deliberately emitted no edge.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct Lookup {
    pub(crate) tier: LookupTier,
    pub(crate) keys: Vec<String>,
    pub(crate) candidate_count: usize,
    pub(crate) matched: bool,
}

impl Lookup {
    pub(crate) fn attempted(tier: LookupTier, keys: Vec<String>, candidate_count: usize) -> Self {
        Self {
            tier,
            keys,
            candidate_count,
            matched: candidate_count > 0,
        }
    }
}

/// A name-only candidate that LORE deliberately did **not** accept as a fact.
///
/// It is computed only when a plain, untyped field call has exactly one
/// *method owner* (the written type in an `impl` header) named `method`. That
/// owner is a uniqueness proxy, not a receiver type proof: a second owner or a
/// written receiver annotation withdraws it. Suggestions live in the evidence
/// side table and never enter the graph or `graph_hash`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ProxyCandidate {
    /// UnitId of the method whose owner name is unique.
    pub(crate) target: String,
    /// Written receiver type from the method's `impl` header.
    pub(crate) owner_type: String,
    /// Method name, repeated for a self-contained suggestion record.
    pub(crate) method: String,
}

/// Complete, deterministic explanation of one unresolved call.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(crate) struct CallEvidence {
    pub(crate) decision: Decision,
    pub(crate) from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) to: Option<String>,
    pub(crate) callee: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) qualifiers: Vec<String>,
    pub(crate) is_field_call: bool,
    /// `exact` for explicit paths, `inferred` for a syntax-derived receiver
    /// type, `heuristic` only when a plain untyped receiver consulted the
    /// unique bare name, and `refused` when a complex untyped receiver was not
    /// allowed to guess. Does not change `graph_hash` or the frozen baseline
    /// decision dump.
    pub(crate) resolution: Resolution,
    /// Raw receiver expression for a field call (`x`, `self.inner`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) receiver: Option<String>,
    /// Receiver type recovered from syntax, when one was available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) receiver_type: Option<String>,
    /// Where that type fact came from: `annotation`, `parameter`,
    /// `impl_self`, or `struct_field`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) receiver_source: Option<String>,
    /// Nature of the link to `receiver_type`. Orthogonal to `resolution`:
    /// an `inferred` edge can still rest on a `unique_name` proxy.
    pub(crate) fact_link: FactLink,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) candidates: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) lookups: Vec<Lookup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) caller_crate: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) target_crate: Option<String>,
    pub(crate) crate_source: CrateSource,
    /// Name-only follow-ups for plain untyped field calls whose method name
    /// has exactly one written method owner. These are proxies, never facts:
    /// they are absent when no owner or several owners exist, and they are not
    /// consulted by resolution. `lore suggest` only reformats this field.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) proxy_candidates: Vec<ProxyCandidate>,
    /// `true` only when `graph.add_edge` succeeded. A decision of `Edge` with
    /// this field `false` means the resolution was sound but edge insertion
    /// was rejected by the graph.
    pub(crate) edge_added: bool,
    /// Stable, machine-readable reason for no-edge/ambiguous decisions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) refusal_code: Option<RefusalCode>,
    /// Missing proof fact category; never a suggested edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) missing_fact: Option<MissingFact>,
    /// Short deterministic human/AI explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) explain: Option<String>,
}

impl CallEvidence {
    pub(crate) fn attach_explain(&mut self) {
        let (code, missing, msg) = explain_call(self.decision, self.resolution, &self.lookups);
        self.refusal_code = code;
        self.missing_fact = missing;
        self.explain = msg;
    }
}

fn has_tier(lookups: &[Lookup], tier: LookupTier) -> bool {
    lookups.iter().any(|l| l.tier == tier)
}

pub(crate) fn explain_call(
    decision: Decision,
    resolution: Resolution,
    lookups: &[Lookup],
) -> (Option<RefusalCode>, Option<MissingFact>, Option<String>) {
    match decision {
        Decision::Edge => (None, None, None),
        Decision::Recursive => (
            Some(RefusalCode::RecursiveSelfCall),
            Some(MissingFact::NoneProvable),
            Some("Recursive self-call is not an architectural dependency edge.".to_string()),
        ),
        Decision::Ambiguous => (
            Some(RefusalCode::AmbiguousCandidates),
            Some(MissingFact::UniqueTarget),
            Some("Multiple candidates remain; Lore refuses to guess a single target.".to_string()),
        ),
        Decision::NoCandidates => {
            if has_tier(lookups, LookupTier::ReceiverConflict) {
                return (
                    Some(RefusalCode::ReceiverTypeConflict),
                    Some(MissingFact::ConcreteReceiverType),
                    Some(
                        "Receiver has conflicting written types; no safe target resolution."
                            .to_string(),
                    ),
                );
            }
            if has_tier(lookups, LookupTier::LocalBindingRefused) {
                return (
                    Some(RefusalCode::LocalBindingShadowsCallee),
                    Some(MissingFact::LocalScope),
                    Some(
                        "A local binding shadows the callee name; package fallback refused."
                            .to_string(),
                    ),
                );
            }
            if has_tier(lookups, LookupTier::NameBindingRefused) {
                return (
                    Some(RefusalCode::NameNotBound),
                    Some(MissingFact::Target),
                    Some(
                        "A same-named workspace item exists, but the written name does not bind to it (local, generic, prelude or external name)."
                            .to_string(),
                    ),
                );
            }
            if has_tier(lookups, LookupTier::ScheduledRefused) {
                return (
                    Some(RefusalCode::ScheduledCallNotDirect),
                    Some(MissingFact::NonDynamicDispatch),
                    Some(
                        "Scheduled call (go/defer) is not proven as a direct Calls edge."
                            .to_string(),
                    ),
                );
            }
            if has_tier(lookups, LookupTier::FieldStdNameRefused) {
                return (
                    Some(RefusalCode::StdMethodUntypedReceiver),
                    Some(MissingFact::ReceiverType),
                    Some(
                        "Untyped receiver uses a common std method name; refusing name-only guess."
                            .to_string(),
                    ),
                );
            }
            if has_tier(lookups, LookupTier::FieldReceiverUnprovenRefused) {
                return (
                    Some(RefusalCode::ReceiverTypeUnproven),
                    Some(MissingFact::ConcreteReceiverType),
                    Some(
                        "Receiver binding exists but its type is not provably resolved."
                            .to_string(),
                    ),
                );
            }
            if has_tier(lookups, LookupTier::FieldBareNameRefused) {
                return (
                    Some(RefusalCode::ComplexReceiverUntyped),
                    Some(MissingFact::ReceiverType),
                    Some("Complex/untyped receiver; refusing bare-name guess.".to_string()),
                );
            }
            if has_tier(lookups, LookupTier::FieldNoReceiverTypeRefused) {
                return (
                    Some(RefusalCode::ReceiverTypeMissing),
                    Some(MissingFact::ReceiverType),
                    Some("No proven receiver type fact; refusing field-call guess.".to_string()),
                );
            }
            if resolution == Resolution::Refused
                && lookups.iter().any(|l| {
                    matches!(
                        l.tier,
                        LookupTier::ReceiverAnnotation
                            | LookupTier::ReceiverParameter
                            | LookupTier::ReceiverImplSelf
                            | LookupTier::ReceiverStructField
                            | LookupTier::ReceiverConstructor
                            | LookupTier::ReceiverUnitStructPath
                            | LookupTier::ReceiverReturnType
                            | LookupTier::ReceiverAlias
                            | LookupTier::ReceiverOptionPattern
                            | LookupTier::ReceiverGenericBase
                    )
                })
            {
                return (
                    Some(RefusalCode::ReceiverTypeUnproven),
                    Some(MissingFact::ConcreteReceiverType),
                    Some(
                        "Receiver binding exists but its type is not provably resolved."
                            .to_string(),
                    ),
                );
            }
            if lookups.iter().any(|l| {
                matches!(
                    l.tier,
                    LookupTier::ReceiverAnnotation
                        | LookupTier::ReceiverParameter
                        | LookupTier::ReceiverImplSelf
                        | LookupTier::ReceiverStructField
                        | LookupTier::ReceiverConstructor
                        | LookupTier::ReceiverUnitStructPath
                        | LookupTier::ReceiverReturnType
                        | LookupTier::ReceiverAlias
                        | LookupTier::ReceiverOptionPattern
                        | LookupTier::ReceiverGenericBase
                )
            }) {
                return (
                    Some(RefusalCode::TypedTargetNotFound),
                    Some(MissingFact::UniqueTarget),
                    Some(
                        "Receiver type was proven, but no matching target method was found."
                            .to_string(),
                    ),
                );
            }
            (
                Some(RefusalCode::TargetNotFound),
                Some(MissingFact::Target),
                Some("No provable target candidate found.".to_string()),
            )
        }
    }
}

/// Baseline-only decision dump. Written when `LORE_DECISION_DUMP` is set;
/// it never affects the graph, `graph_hash`, or normal scan JSON.
#[derive(serde::Serialize)]
pub(crate) struct BaselineDecision {
    pub(crate) caller: String,
    pub(crate) callee: String,
    pub(crate) qualifiers: Vec<String>,
    pub(crate) decision: &'static str,
    pub(crate) chosen: Option<String>,
    pub(crate) candidates: Vec<String>,
}

impl BaselineDecision {
    /// Build the frozen baseline shape from the richer evidence record. The
    /// serialized bytes stay identical for unchanged decisions.
    pub(crate) fn from_evidence(evidence: &CallEvidence) -> Self {
        Self {
            caller: evidence.from.clone(),
            callee: evidence.callee.clone(),
            qualifiers: evidence.qualifiers.clone(),
            decision: evidence.decision.as_baseline_str(),
            chosen: match evidence.decision {
                Decision::Edge => evidence.to.clone(),
                _ => None,
            },
            candidates: evidence.candidates.clone(),
        }
    }
}

pub(crate) fn baseline_decisions(evidence: &[CallEvidence]) -> Vec<BaselineDecision> {
    evidence
        .iter()
        .map(BaselineDecision::from_evidence)
        .collect()
}

pub(crate) fn dump_baseline_decisions(decisions: &[BaselineDecision]) {
    let Ok(path) = std::env::var("LORE_DECISION_DUMP") else {
        return;
    };
    let text = match serde_json::to_string_pretty(decisions) {
        Ok(text) => text,
        Err(err) => {
            eprintln!("warn: cannot serialize decision dump: {err}");
            return;
        }
    };
    if let Err(err) = std::fs::write(path, text) {
        eprintln!("warn: cannot write decision dump: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fact_link_separates_written_types_from_unique_name_proxies() {
        assert_eq!(FactLink::from_source(None), FactLink::None);
        assert_eq!(
            FactLink::from_source(Some("constructor")),
            FactLink::Literal
        );
        assert_eq!(FactLink::from_source(Some("annotation")), FactLink::Literal);
        assert_eq!(
            FactLink::from_source(Some("alias")),
            FactLink::DerivedLiteral
        );
        assert_eq!(
            FactLink::from_source(Some("option_pattern")),
            FactLink::DerivedLiteral
        );
        assert_eq!(
            FactLink::from_source(Some("return_type")),
            FactLink::UniqueName
        );
        assert_eq!(
            serde_json::to_string(&FactLink::UniqueName).unwrap(),
            "\"unique_name\""
        );
    }

    #[test]
    fn non_edge_decisions_keep_the_baseline_vocabulary() {
        assert_eq!(Decision::Edge.as_baseline_str(), "edge");
        assert_eq!(Decision::NoCandidates.as_baseline_str(), "no_edge");
        assert_eq!(Decision::Ambiguous.as_baseline_str(), "no_edge");
        assert_eq!(Decision::Recursive.as_baseline_str(), "recursive");
    }

    #[test]
    fn lookup_records_empty_attempts() {
        let lookup = Lookup::attempted(LookupTier::BareName, vec!["missing".into()], 0);
        assert!(!lookup.matched);
        assert_eq!(lookup.candidate_count, 0);
    }

    #[test]
    fn resolution_uses_the_stable_snake_case_vocabulary() {
        assert_eq!(
            serde_json::to_string(&Resolution::Exact).unwrap(),
            "\"exact\""
        );
        assert_eq!(
            serde_json::to_string(&Resolution::Inferred).unwrap(),
            "\"inferred\""
        );
        assert_eq!(
            serde_json::to_string(&Resolution::Heuristic).unwrap(),
            "\"heuristic\""
        );
        assert_eq!(
            serde_json::to_string(&Resolution::Refused).unwrap(),
            "\"refused\""
        );
    }

    #[test]
    fn resolution_never_leaks_into_the_baseline_dump() {
        let mut base = CallEvidence {
            decision: Decision::Edge,
            from: "caller".into(),
            to: Some("target".into()),
            callee: "run".into(),
            qualifiers: vec![],
            is_field_call: false,
            resolution: Resolution::Exact,
            receiver: None,
            receiver_type: None,
            receiver_source: None,
            fact_link: FactLink::None,
            candidates: vec!["target".into()],
            lookups: vec![],
            caller_crate: None,
            target_crate: None,
            crate_source: CrateSource::PathFallback,
            proxy_candidates: vec![],
            edge_added: true,
            refusal_code: None,
            missing_fact: None,
            explain: None,
        };
        let exact = serde_json::to_string(&BaselineDecision::from_evidence(&base)).unwrap();
        base.is_field_call = true;
        base.resolution = Resolution::Heuristic;
        let heuristic = serde_json::to_string(&BaselineDecision::from_evidence(&base)).unwrap();
        base.resolution = Resolution::Inferred;
        base.receiver = Some("x".into());
        base.receiver_type = Some("Foo".into());
        base.receiver_source = Some("annotation".into());
        let inferred = serde_json::to_string(&BaselineDecision::from_evidence(&base)).unwrap();
        assert_eq!(exact, heuristic);
        assert_eq!(exact, inferred);
    }

    #[test]
    fn explain_call_maps_common_refusals_deterministically() {
        let (c, m, e) = explain_call(
            Decision::NoCandidates,
            Resolution::Refused,
            &[Lookup::attempted(
                LookupTier::FieldNoReceiverTypeRefused,
                vec!["x".into()],
                0,
            )],
        );
        assert_eq!(c, Some(RefusalCode::ReceiverTypeMissing));
        assert_eq!(m, Some(MissingFact::ReceiverType));
        assert!(e.unwrap().contains("No proven receiver type"));
        let (c, _, _) = explain_call(Decision::Ambiguous, Resolution::Exact, &[]);
        assert_eq!(c, Some(RefusalCode::AmbiguousCandidates));
        let (c, _, _) = explain_call(Decision::Edge, Resolution::Exact, &[]);
        assert_eq!(c, None);
    }
}
