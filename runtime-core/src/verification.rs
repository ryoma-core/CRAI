//! Claim-level evidence verification state machine.
//!
//! This module owns verification policy and bounded retry bookkeeping only.
//! Retrieval adapters and model calls stay outside Runtime Core. Model/agent
//! assessments are proposals; final statuses are derived from validated evidence
//! links, source independence, contradictions, and scope conditions.

use std::collections::{HashMap, HashSet};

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
    policy: VerificationPolicy,
}

impl VerificationContext {
    pub fn new(
        query: impl Into<String>,
        claims: Vec<Claim>,
        policy: VerificationPolicy,
    ) -> Result<Self, VerificationError> {
        let query = query.into();
        if query.trim().is_empty() || claims.is_empty() {
            return Err(VerificationError::InvalidInput(
                "query and at least one claim are required".into(),
            ));
        }
        let mut ids = HashSet::with_capacity(claims.len());
        for claim in &claims {
            if claim.claim_id.trim().is_empty()
                || claim.text.trim().is_empty()
                || !ids.insert(claim.claim_id.as_str())
            {
                return Err(VerificationError::InvalidInput(
                    "claim IDs and text must be non-empty; IDs must be unique".into(),
                ));
            }
        }
        if policy.min_independent_sources == 0 {
            return Err(VerificationError::InvalidInput(
                "min_independent_sources must be non-zero".into(),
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
            policy,
        })
    }

    pub fn begin_evidence_gathering(&mut self) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::Draft)?;
        self.stage = VerificationStage::GatherEvidence;
        Ok(())
    }

    /// Adds validated source records. Seen document IDs are deliberately not
    /// rejected: a different chunk may contain decisive evidence.
    pub fn add_evidence(&mut self, evidence: Vec<Evidence>) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::GatherEvidence)?;
        let mut known: HashSet<&str> = self
            .evidence
            .iter()
            .map(|item| item.evidence_id.as_str())
            .collect();
        for item in &evidence {
            if item.evidence_id.trim().is_empty()
                || item.chunk_id.trim().is_empty()
                || item.document_id.trim().is_empty()
                || item.source_family.trim().is_empty()
                || item.content.trim().is_empty()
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
        for item in evidence {
            if !self.exclusions.excludes_chunk(&item.chunk_id) {
                self.exclusions.exclude_chunk(item.chunk_id.clone());
                self.exclusions.note_document(item.document_id.clone());
                self.evidence.push(item);
            }
        }
        Ok(())
    }

    pub fn begin_cross_check(&mut self) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::GatherEvidence)?;
        self.stage = VerificationStage::CrossCheck;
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

        let mut by_claim: HashMap<&str, Vec<&EvidenceAssessment>> = HashMap::new();
        for assessment in assessments {
            if !claims.contains(assessment.claim_id.as_str()) {
                return Err(VerificationError::UnknownClaim(assessment.claim_id.clone()));
            }
            if !evidence.contains_key(assessment.evidence_id.as_str()) {
                return Err(VerificationError::UnknownEvidence(
                    assessment.evidence_id.clone(),
                ));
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
                    EvidenceRelation::Contradiction => has_contradiction = true,
                    EvidenceRelation::ContextOnly => {}
                }
            }

            let independent_source_count = supporting_families.len();
            let status = if has_contradiction && independent_source_count > 0 {
                VerificationStatus::Conditional
            } else if has_contradiction {
                VerificationStatus::Contradicted
            } else if conditional_scope && independent_source_count == 0 {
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
                    "validated evidence links; {independent_source_count} independent supporting source families; contradiction={has_contradiction}; scope_condition={conditional_scope}"
                ),
            });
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
        Ok(())
    }

    pub fn begin_retry_gathering(&mut self) -> Result<(), VerificationError> {
        self.require_stage(VerificationStage::Retry)?;
        self.stage = VerificationStage::GatherEvidence;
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
        Ok(&self.results)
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
            rationale: String::new(),
        };
        assert_eq!(
            context.evaluate(&[invalid]),
            Err(VerificationError::UnknownClaim("missing".into()))
        );
    }
}
