//! Claim-level evidence verification state machine.
//!
//! This module owns verification policy and bounded retry bookkeeping only.
//! Retrieval adapters and model calls stay outside Runtime Core. Model/agent
//! assessments are proposals; final statuses are derived from validated evidence
//! links, source independence, contradictions, and scope conditions.

use std::collections::{HashMap, HashSet};

const MAX_QUERY_CHARS: usize = 4_096;
const MAX_CLAIMS: usize = 64;
const MAX_EVIDENCE: usize = 256;
const MAX_ID_CHARS: usize = 128;
const MAX_TEXT_CHARS: usize = 16_384;
const MAX_ASSESSMENTS: usize = 1_024;
const MAX_RATIONALE_CHARS: usize = 1_024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VerificationStatus {
    Supported,
    Contradicted,
    Conditional,
    Insufficient,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VerificationStage {
    Draft,
    GatherEvidence,
    CrossCheck,
    Retry,
    Finalize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvidenceRelation {
    DirectSupport,
    Contradiction,
    ContextOnly,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Claim {
    pub claim_id: String,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Evidence {
    pub evidence_id: String,
    pub chunk_id: String,
    pub document_id: String,
    /// Stable publisher/product/source family. Different chunks from one
    /// document must share a document_id; mirrors/reprints should share a family.
    pub source_family: String,
    pub content: String,
    /// Scope in which this evidence applies, e.g. product/version/deployment.
    pub scope: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SearchExclusions {
    pub seen_chunk_ids: Vec<String>,
    /// A soft diversity hint, never a hard exclusion.
    pub seen_doc_ids: Vec<String>,
    pub rejected_claims: Vec<String>,
}

impl SearchExclusions {
    pub fn exclude_chunk(&mut self, chunk_id: impl Into<String>) {
        push_unique(&mut self.seen_chunk_ids, chunk_id.into());
    }

    pub fn note_document(&mut self, document_id: impl Into<String>) {
        push_unique(&mut self.seen_doc_ids, document_id.into());
    }

    pub fn reject_claim(&mut self, claim_id: impl Into<String>) {
        push_unique(&mut self.rejected_claims, claim_id.into());
    }

    pub fn excludes_chunk(&self, chunk_id: &str) -> bool {
        self.seen_chunk_ids.iter().any(|seen| seen == chunk_id)
    }

    pub fn prefers_new_document(&self, document_id: &str) -> bool {
        !self.seen_doc_ids.iter().any(|seen| seen == document_id)
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !value.trim().is_empty() && !values.iter().any(|existing| existing == &value) {
        values.push(value);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvidenceAssessment {
    pub claim_id: String,
    pub evidence_id: String,
    pub relation: EvidenceRelation,
    /// True only when the evidence's product/version/deployment scope matches
    /// the claim being assessed.
    pub scope_matches: bool,
    pub rationale: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaimVerification {
    pub claim_id: String,
    pub status: VerificationStatus,
    pub evidence_ids: Vec<String>,
    pub independent_source_count: usize,
    pub has_contradiction: bool,
    pub conditional_scope: bool,
    pub rationale: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerificationTraceEvent {
    pub sequence: u64,
    pub stage: VerificationStage,
    pub event: String,
    pub claim_id: Option<String>,
    pub status: Option<VerificationStatus>,
    pub evidence_ids: Vec<String>,
    pub retry_count: u8,
    pub detail: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerificationPolicy {
    pub max_retries: u8,
    pub min_independent_sources: usize,
}

impl Default for VerificationPolicy {
    fn default() -> Self {
        Self {
            max_retries: 2,
            min_independent_sources: 2,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VerificationError {
    InvalidInput(String),
    InvalidStage {
        expected: VerificationStage,
        actual: VerificationStage,
    },
    UnknownClaim(String),
    UnknownEvidence(String),
    DuplicateEvidence(String),
    RetryLimitReached,
    UnresolvedClaims,
}

impl std::fmt::Display for VerificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(f, "invalid verification input: {message}"),
            Self::InvalidStage { expected, actual } => {
                write!(
                    f,
                    "verification stage mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::UnknownClaim(id) => write!(f, "unknown claim: {id}"),
            Self::UnknownEvidence(id) => write!(f, "unknown evidence: {id}"),
            Self::DuplicateEvidence(id) => write!(f, "duplicate evidence: {id}"),
            Self::RetryLimitReached => f.write_str("verification retry limit reached"),
            Self::UnresolvedClaims => {
                f.write_str("one or more claims have no final verification result")
            }
        }
    }
}

impl std::error::Error for VerificationError {}

#[derive(Clone, Debug)]
pub struct VerificationContext {
    pub query: String,
    pub claims: Vec<Claim>,
    pub evidence: Vec<Evidence>,
    pub retry_count: u8,
    pub max_retries: u8,
    pub exclusions: SearchExclusions,
    pub stage: VerificationStage,
    pub results: Vec<ClaimVerification>,
    pub trace: Vec<VerificationTraceEvent>,
    policy: VerificationPolicy,
}

impl VerificationContext {
    pub fn new(
        query: impl Into<String>,
        claims: Vec<Claim>,
        policy: VerificationPolicy,
    ) -> Result<Self, VerificationError> {
        let query = query.into();
        if query.trim().is_empty()
            || query.chars().count() > MAX_QUERY_CHARS
            || claims.is_empty()
            || claims.len() > MAX_CLAIMS
        {
            return Err(VerificationError::InvalidInput(
                "query and at least one claim are required".into(),
            ));
        }
        let mut ids = HashSet::with_capacity(claims.len());
        for claim in &claims {
            if claim.claim_id.trim().is_empty()
                || claim.claim_id.chars().count() > MAX_ID_CHARS
                || claim.text.trim().is_empty()
                || claim.text.chars().count() > MAX_TEXT_CHARS
                || !ids.insert(claim.claim_id.as_str())
            {
                return Err(VerificationError::InvalidInput(
                    "claim IDs and text must be non-empty; IDs must be unique".into(),
                ));
            }
        }
        if policy.min_independent_sources == 0
            || policy.min_independent_sources > 16
            || policy.max_retries > 2
        {
            return Err(VerificationError::InvalidInput(
                "min_independent_sources must be 1..=16 and max_retries must be 0..=2".into(),
            ));
        }
        Ok(Self {
            query,
            claims,
            evidence: Vec::new(),
            retry_count: 0,
            max_retries: policy.max_retries,
            exclusions: SearchExclusions::default(),
            stage: VerificationStage::Draft,
            results: Vec::new(),
            trace: vec![VerificationTraceEvent {
                sequence: 1,
                stage: VerificationStage::Draft,
                event: "draft_created".into(),
                claim_id: None,
                status: None,
                evidence_ids: Vec::new(),
                retry_count: 0,
                detail: "Claim-level verification context created.".into(),
            }],
            policy,
        })
    }

    pub fn begin_evidence_gathering(&mut self) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::Draft)?;
        self.stage = VerificationStage::GatherEvidence;
        self.record_trace(
            "evidence_gathering_started",
            None,
            None,
            Vec::new(),
            "Evidence Hunter may now add source records.",
        );
        Ok(())
    }

    /// Adds validated source records. Seen document IDs are deliberately not
    /// rejected: a different chunk may contain decisive evidence.
    pub fn add_evidence(&mut self, evidence: Vec<Evidence>) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::GatherEvidence)?;
        if self.evidence.len().saturating_add(evidence.len()) > MAX_EVIDENCE {
            return Err(VerificationError::InvalidInput(format!(
                "evidence count exceeds the {MAX_EVIDENCE} record limit"
            )));
        }
        let mut known: HashSet<&str> = self
            .evidence
            .iter()
            .map(|item| item.evidence_id.as_str())
            .collect();
        for item in &evidence {
            if item.evidence_id.trim().is_empty()
                || item.evidence_id.chars().count() > MAX_ID_CHARS
                || item.chunk_id.trim().is_empty()
                || item.chunk_id.chars().count() > MAX_ID_CHARS
                || item.document_id.trim().is_empty()
                || item.document_id.chars().count() > MAX_ID_CHARS
                || item.source_family.trim().is_empty()
                || item.source_family.chars().count() > MAX_ID_CHARS
                || item.content.trim().is_empty()
                || item.content.chars().count() > MAX_TEXT_CHARS
                || item
                    .scope
                    .as_ref()
                    .is_some_and(|scope| scope.chars().count() > MAX_TEXT_CHARS)
            {
                return Err(VerificationError::InvalidInput(
                    "evidence identity, provenance, and content must be non-empty".into(),
                ));
            }
            if self.exclusions.excludes_chunk(&item.chunk_id) {
                continue;
            }
            if !known.insert(item.evidence_id.as_str()) {
                return Err(VerificationError::DuplicateEvidence(
                    item.evidence_id.clone(),
                ));
            }
        }
        let mut added_ids = Vec::new();
        for item in evidence {
            if !self.exclusions.excludes_chunk(&item.chunk_id) {
                self.exclusions.exclude_chunk(item.chunk_id.clone());
                self.exclusions.note_document(item.document_id.clone());
                added_ids.push(item.evidence_id.clone());
                self.evidence.push(item);
            }
        }
        if !added_ids.is_empty() {
            self.record_trace(
                "evidence_added",
                None,
                None,
                added_ids,
                "Validated evidence records were added; document exclusions remain soft hints.",
            );
        }
        Ok(())
    }

    pub fn begin_cross_check(&mut self) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::GatherEvidence)?;
        self.stage = VerificationStage::CrossCheck;
        self.record_trace(
            "cross_check_started",
            None,
            None,
            Vec::new(),
            "Evidence assessments are proposals and must reference known claims and evidence.",
        );
        Ok(())
    }

    /// Cross-check assessments are treated as untrusted proposals. Unknown IDs
    /// are rejected and final statuses are calculated by deterministic policy.
    pub fn evaluate(
        &mut self,
        assessments: &[EvidenceAssessment],
    ) -> Result<&[ClaimVerification], VerificationError> {
        self.require_stage(VerificationStage::CrossCheck)?;
        let claims: HashSet<&str> = self
            .claims
            .iter()
            .map(|claim| claim.claim_id.as_str())
            .collect();
        let evidence: HashMap<&str, &Evidence> = self
            .evidence
            .iter()
            .map(|item| (item.evidence_id.as_str(), item))
            .collect();

        if assessments.len() > MAX_ASSESSMENTS {
            return Err(VerificationError::InvalidInput(format!(
                "assessment count exceeds the {MAX_ASSESSMENTS} record limit"
            )));
        }
        let mut seen_pairs: HashMap<(&str, &str), (EvidenceRelation, bool)> = HashMap::new();
        let mut by_claim: HashMap<&str, Vec<&EvidenceAssessment>> = HashMap::new();
        for assessment in assessments {
            if assessment.rationale.trim().is_empty()
                || assessment.rationale.chars().count() > MAX_RATIONALE_CHARS
            {
                return Err(VerificationError::InvalidInput(
                    "assessment rationale must be non-empty and within the supported limit".into(),
                ));
            }
            if !claims.contains(assessment.claim_id.as_str()) {
                return Err(VerificationError::UnknownClaim(assessment.claim_id.clone()));
            }
            if !evidence.contains_key(assessment.evidence_id.as_str()) {
                return Err(VerificationError::UnknownEvidence(
                    assessment.evidence_id.clone(),
                ));
            }
            let key = (
                assessment.claim_id.as_str(),
                assessment.evidence_id.as_str(),
            );
            if let Some(previous) =
                seen_pairs.insert(key, (assessment.relation, assessment.scope_matches))
            {
                if previous != (assessment.relation, assessment.scope_matches) {
                    return Err(VerificationError::InvalidInput(format!(
                        "conflicting assessments for claim {} and evidence {}",
                        assessment.claim_id, assessment.evidence_id
                    )));
                }
                continue;
            }
            by_claim
                .entry(&assessment.claim_id)
                .or_default()
                .push(assessment);
        }

        self.results.clear();
        for claim in &self.claims {
            let entries = by_claim
                .get(claim.claim_id.as_str())
                .cloned()
                .unwrap_or_default();
            let mut evidence_ids = Vec::new();
            let mut supporting_families = HashSet::new();
            let mut has_contradiction = false;
            let mut conditional_scope = false;
            for assessment in entries {
                let item = evidence[assessment.evidence_id.as_str()];
                if !evidence_ids.iter().any(|id| id == &assessment.evidence_id) {
                    evidence_ids.push(assessment.evidence_id.clone());
                }
                match assessment.relation {
                    EvidenceRelation::DirectSupport if assessment.scope_matches => {
                        supporting_families.insert(item.source_family.as_str());
                    }
                    EvidenceRelation::DirectSupport => conditional_scope = true,
                    EvidenceRelation::Contradiction if assessment.scope_matches => {
                        has_contradiction = true;
                    }
                    EvidenceRelation::Contradiction => conditional_scope = true,
                    EvidenceRelation::ContextOnly => {}
                }
            }

            let independent_source_count = supporting_families.len();
            let status = if has_contradiction && independent_source_count > 0 {
                VerificationStatus::Conditional
            } else if has_contradiction {
                VerificationStatus::Contradicted
            } else if conditional_scope {
                VerificationStatus::Conditional
            } else if independent_source_count >= self.policy.min_independent_sources {
                VerificationStatus::Supported
            } else {
                VerificationStatus::Insufficient
            };
            self.results.push(ClaimVerification {
                claim_id: claim.claim_id.clone(),
                status,
                evidence_ids,
                independent_source_count,
                has_contradiction,
                conditional_scope,
                rationale: format!(
                    "validated evidence links; {independent_source_count} independent supporting source families; in-scope contradiction={has_contradiction}; scope_condition={conditional_scope}"
                ),
            });
        }
        let trace_results = self.results.clone();
        for result in &trace_results {
            self.record_trace(
                "claim_evaluated",
                Some(result.claim_id.clone()),
                Some(result.status),
                result.evidence_ids.clone(),
                &result.rationale,
            );
        }
        Ok(&self.results)
    }

    pub fn schedule_retry(&mut self) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::CrossCheck)?;
        if self.retry_count >= self.max_retries {
            return Err(VerificationError::RetryLimitReached);
        }
        for result in &self.results {
            if matches!(
                result.status,
                VerificationStatus::Insufficient
                    | VerificationStatus::Contradicted
                    | VerificationStatus::Conditional
            ) {
                self.exclusions.reject_claim(result.claim_id.clone());
            }
        }
        self.retry_count += 1;
        self.stage = VerificationStage::Retry;
        self.record_trace(
            "retry_scheduled",
            None,
            None,
            Vec::new(),
            "Retry scheduled for claims that are insufficient, contradicted, or conditional.",
        );
        Ok(())
    }

    pub fn begin_retry_gathering(&mut self) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::Retry)?;
        self.stage = VerificationStage::GatherEvidence;
        self.record_trace(
            "retry_evidence_gathering_started",
            None,
            None,
            Vec::new(),
            "Evidence Hunter may search again using chunk exclusions and document diversity hints.",
        );
        Ok(())
    }

    pub fn finalize(&mut self) -> Result<&[ClaimVerification], VerificationError> {
        if self.stage != VerificationStage::CrossCheck {
            return Err(VerificationError::InvalidStage {
                expected: VerificationStage::CrossCheck,
                actual: self.stage,
            });
        }
        if self.results.len() != self.claims.len() {
            return Err(VerificationError::UnresolvedClaims);
        }
        self.stage = VerificationStage::Finalize;
        self.record_trace(
            "verification_finalized",
            None,
            None,
            Vec::new(),
            "Final per-claim statuses are available.",
        );
        Ok(&self.results)
    }

    pub fn trace(&self) -> &[VerificationTraceEvent] {
        &self.trace
    }

    fn record_trace(
        &mut self,
        event: &str,
        claim_id: Option<String>,
        status: Option<VerificationStatus>,
        evidence_ids: Vec<String>,
        detail: &str,
    ) {
        self.trace.push(VerificationTraceEvent {
            sequence: self.trace.len() as u64 + 1,
            stage: self.stage,
            event: event.to_owned(),
            claim_id,
            status,
            evidence_ids,
            retry_count: self.retry_count,
            detail: detail.to_owned(),
        });
    }

    fn require_stage(&self, expected: VerificationStage) -> Result<(), VerificationError> {
        if self.stage != expected {
            return Err(VerificationError::InvalidStage {
                expected,
                actual: self.stage,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim() -> Claim {
        Claim {
            claim_id: "c1".into(),
            text: "Feature works offline".into(),
        }
    }

    fn evidence(id: &str, chunk: &str, doc: &str, family: &str) -> Evidence {
        Evidence {
            evidence_id: id.into(),
            chunk_id: chunk.into(),
            document_id: doc.into(),
            source_family: family.into(),
            content: "Evidence text".into(),
            scope: None,
        }
    }

    fn context() -> VerificationContext {
        VerificationContext::new(
            "Does the feature work offline?",
            vec![claim()],
            VerificationPolicy::default(),
        )
        .unwrap()
    }

    #[test]
    fn requires_two_independent_source_families_for_supported() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![
                evidence("e1", "ch1", "doc1", "publisher-a"),
                evidence("e2", "ch2", "doc2", "publisher-a"),
                evidence("e3", "ch3", "doc3", "publisher-b"),
            ])
            .unwrap();
        context.begin_cross_check().unwrap();
        let results = context
            .evaluate(&[
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e1".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: true,
                    rationale: "direct".into(),
                },
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e2".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: true,
                    rationale: "same publisher".into(),
                },
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e3".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: true,
                    rationale: "independent".into(),
                },
            ])
            .unwrap();
        assert_eq!(results[0].status, VerificationStatus::Supported);
        assert_eq!(results[0].independent_source_count, 2);
        context.finalize().unwrap();
    }

    #[test]
    fn same_document_other_chunk_is_not_hard_excluded() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![evidence("e1", "ch1", "doc1", "publisher-a")])
            .unwrap();
        context.begin_cross_check().unwrap();
        context.evaluate(&[]).unwrap();
        context.schedule_retry().unwrap();
        context.begin_retry_gathering().unwrap();
        assert!(!context.exclusions.excludes_chunk("ch2"));
        assert!(!context.exclusions.prefers_new_document("doc1"));
        context
            .add_evidence(vec![evidence("e2", "ch2", "doc1", "publisher-a")])
            .unwrap();
        assert_eq!(context.evidence.len(), 2);
        assert!(context.exclusions.excludes_chunk("ch2"));
    }

    #[test]
    fn conflicting_evidence_is_conditional_not_supported() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![
                evidence("e1", "ch1", "doc1", "publisher-a"),
                evidence("e2", "ch2", "doc2", "publisher-b"),
            ])
            .unwrap();
        context.begin_cross_check().unwrap();
        let results = context
            .evaluate(&[
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e1".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: true,
                    rationale: "support".into(),
                },
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e2".into(),
                    relation: EvidenceRelation::Contradiction,
                    scope_matches: true,
                    rationale: "conflict".into(),
                },
            ])
            .unwrap();
        assert_eq!(results[0].status, VerificationStatus::Conditional);
        assert!(results[0].has_contradiction);
    }

    #[test]
    fn retry_limit_is_enforced() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context.begin_cross_check().unwrap();
        context.evaluate(&[]).unwrap();
        context.schedule_retry().unwrap();
        context.begin_retry_gathering().unwrap();
        context.begin_cross_check().unwrap();
        context.evaluate(&[]).unwrap();
        context.schedule_retry().unwrap();
        context.begin_retry_gathering().unwrap();
        context.begin_cross_check().unwrap();
        context.evaluate(&[]).unwrap();
        assert_eq!(
            context.schedule_retry(),
            Err(VerificationError::RetryLimitReached)
        );
    }

    #[test]
    fn same_source_family_never_counts_as_two_independent_sources() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![
                evidence("e1", "ch1", "doc1", "publisher-a"),
                evidence("e2", "ch2", "doc2", "publisher-a"),
            ])
            .unwrap();
        context.begin_cross_check().unwrap();
        let results = context
            .evaluate(&[
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e1".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: true,
                    rationale: "first document".into(),
                },
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e2".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: true,
                    rationale: "second document from same publisher".into(),
                },
            ])
            .unwrap();
        assert_eq!(results[0].status, VerificationStatus::Insufficient);
        assert_eq!(results[0].independent_source_count, 1);
    }

    #[test]
    fn out_of_scope_support_cannot_become_unconditional_support() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![
                evidence("e1", "ch1", "doc1", "publisher-a"),
                evidence("e2", "ch2", "doc2", "publisher-b"),
            ])
            .unwrap();
        context.begin_cross_check().unwrap();
        let results = context
            .evaluate(&[
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e1".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: true,
                    rationale: "applies to target environment".into(),
                },
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e2".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: false,
                    rationale: "only applies to a different deployment".into(),
                },
            ])
            .unwrap();
        assert_eq!(results[0].status, VerificationStatus::Conditional);
        assert!(results[0].conditional_scope);
    }

    #[test]
    fn out_of_scope_contradiction_does_not_override_in_scope_evidence() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![
                evidence("e1", "ch1", "doc1", "publisher-a"),
                evidence("e2", "ch2", "doc2", "publisher-b"),
            ])
            .unwrap();
        context.begin_cross_check().unwrap();
        let results = context
            .evaluate(&[
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e1".into(),
                    relation: EvidenceRelation::DirectSupport,
                    scope_matches: true,
                    rationale: "applies to target environment".into(),
                },
                EvidenceAssessment {
                    claim_id: "c1".into(),
                    evidence_id: "e2".into(),
                    relation: EvidenceRelation::Contradiction,
                    scope_matches: false,
                    rationale: "different deployment scope".into(),
                },
            ])
            .unwrap();
        assert_eq!(results[0].status, VerificationStatus::Conditional);
        assert!(!results[0].has_contradiction);
        assert!(results[0].conditional_scope);
    }

    #[test]
    fn conflicting_duplicate_assessments_are_rejected() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![evidence("e1", "ch1", "doc1", "publisher-a")])
            .unwrap();
        context.begin_cross_check().unwrap();
        let support = EvidenceAssessment {
            claim_id: "c1".into(),
            evidence_id: "e1".into(),
            relation: EvidenceRelation::DirectSupport,
            scope_matches: true,
            rationale: "supports".into(),
        };
        let contradiction = EvidenceAssessment {
            relation: EvidenceRelation::Contradiction,
            rationale: "contradicts".into(),
            ..support.clone()
        };
        assert!(matches!(
            context.evaluate(&[support, contradiction]),
            Err(VerificationError::InvalidInput(_))
        ));
    }

    #[test]
    fn verification_trace_records_claim_decisions_and_retry_transitions() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![evidence("e1", "ch1", "doc1", "publisher-a")])
            .unwrap();
        context.begin_cross_check().unwrap();
        context
            .evaluate(&[EvidenceAssessment {
                claim_id: "c1".into(),
                evidence_id: "e1".into(),
                relation: EvidenceRelation::DirectSupport,
                scope_matches: true,
                rationale: "one source is not enough".into(),
            }])
            .unwrap();
        context.schedule_retry().unwrap();

        assert!(context.trace().iter().any(|event| {
            event.event == "claim_evaluated"
                && event.claim_id.as_deref() == Some("c1")
                && event.status == Some(VerificationStatus::Insufficient)
        }));
        assert!(context
            .trace()
            .iter()
            .any(|event| event.event == "retry_scheduled"));
        assert!(context
            .trace()
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence));
    }

    #[test]
    fn policy_rejects_more_than_two_retries_and_unbounded_source_threshold() {
        assert!(VerificationContext::new(
            "query",
            vec![claim()],
            VerificationPolicy {
                max_retries: 3,
                min_independent_sources: 2
            }
        )
        .is_err());
        assert!(VerificationContext::new(
            "query",
            vec![claim()],
            VerificationPolicy {
                max_retries: 2,
                min_independent_sources: 17
            }
        )
        .is_err());
    }

    #[test]
    fn unknown_claim_or_evidence_reference_is_rejected() {
        let mut context = context();
        context.begin_evidence_gathering().unwrap();
        context
            .add_evidence(vec![evidence("e1", "ch1", "doc1", "publisher-a")])
            .unwrap();
        context.begin_cross_check().unwrap();
        let invalid = EvidenceAssessment {
            claim_id: "missing".into(),
            evidence_id: "e1".into(),
            relation: EvidenceRelation::DirectSupport,
            scope_matches: true,
            rationale: "valid rationale for unknown claim test".into(),
        };
        assert_eq!(
            context.evaluate(&[invalid]),
            Err(VerificationError::UnknownClaim("missing".into()))
        );
    }
}
