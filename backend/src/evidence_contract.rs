//! Bounded evidence-backed claim contracts for the Chat verification pipeline.
//!
//! These types are deliberately independent of model/runtime adapters. Model
//! responses are untrusted proposals; validation is performed before any
//! identifier can be used to read or delete workspace records.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const MAX_CLAIMS: usize = 64;
pub const MAX_EVIDENCE_PER_CLAIM: usize = 32;
pub const MAX_ASSESSMENTS: usize = 1024;
pub const MAX_CLAIM_TEXT_CHARS: usize = 2_000;
pub const MAX_EVIDENCE_ID_CHARS: usize = 128;
pub const MAX_SOURCE_FAMILY_CHARS: usize = 128;
pub const MAX_SCOPE_CHARS: usize = 512;
pub const MAX_RATIONALE_CHARS: usize = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimDecisionStatus {
    Supported,
    Contradicted,
    Conditional,
    Insufficient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidencePolarity {
    Supports,
    Contradicts,
    Neutral,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub claim_id: String,
    pub text: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub required_conditions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceReference {
    pub evidence_id: String,
    pub chunk_id: String,
    pub document_id: String,
    pub source_family: String,
    pub content_hash: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub temporary_payload: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceAssessment {
    pub claim_id: String,
    pub evidence_id: String,
    pub polarity: EvidencePolarity,
    #[serde(alias = "directly_supports")]
    pub directly_relevant: bool,
    pub scope_matches: bool,
    pub rationale: String,
    pub assessor: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimDecision {
    pub claim_id: String,
    pub status: ClaimDecisionStatus,
    pub evidence_ids: Vec<String>,
    pub source_families: Vec<String>,
    pub retry_count: u8,
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContractError {
    TooManyClaims,
    TooManyEvidence,
    TooManyAssessments,
    EmptyOrInvalidField(&'static str),
    FieldTooLong(&'static str),
    DuplicateClaimId(String),
    DuplicateEvidenceId(String),
    DuplicateAssessment {
        claim_id: String,
        evidence_id: String,
    },
    UnknownClaim(String),
    UnknownEvidence(String),
    EvidenceNotInWorkspace(String),
    InvalidRetryCount,
    DecisionRequiresEvidence,
    DuplicateDecisionEvidence(String),
    DecisionSourceFamiliesMismatch,
    MissingClaimDecision(String),
}

impl std::fmt::Display for ContractError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ContractError {}

fn valid_token(value: &str, max: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max
        && !value.contains('\0')
        && !value.chars().any(char::is_control)
}

fn validate_optional(
    value: Option<&str>,
    max: usize,
    field: &'static str,
) -> Result<(), ContractError> {
    if let Some(value) = value {
        if !valid_token(value, max) {
            return Err(if value.len() > max {
                ContractError::FieldTooLong(field)
            } else {
                ContractError::EmptyOrInvalidField(field)
            });
        }
    }
    Ok(())
}

pub fn validate_claims(claims: &[Claim]) -> Result<(), ContractError> {
    if claims.is_empty() || claims.len() > MAX_CLAIMS {
        return Err(ContractError::TooManyClaims);
    }
    let mut ids = HashSet::with_capacity(claims.len());
    for claim in claims {
        if !valid_token(&claim.claim_id, 128) {
            return Err(ContractError::EmptyOrInvalidField("claim_id"));
        }
        if claim.text.trim().is_empty() || claim.text.chars().count() > MAX_CLAIM_TEXT_CHARS {
            return Err(ContractError::FieldTooLong("claim.text"));
        }
        if !ids.insert(claim.claim_id.as_str()) {
            return Err(ContractError::DuplicateClaimId(claim.claim_id.clone()));
        }
        validate_optional(claim.scope.as_deref(), MAX_SCOPE_CHARS, "claim.scope")?;
        if claim.required_conditions.len() > 16 {
            return Err(ContractError::TooManyClaims);
        }
        for condition in &claim.required_conditions {
            if !valid_token(condition, MAX_SCOPE_CHARS) {
                return Err(ContractError::EmptyOrInvalidField(
                    "claim.required_conditions",
                ));
            }
        }
    }
    Ok(())
}

pub fn validate_evidence(evidence: &[EvidenceReference]) -> Result<(), ContractError> {
    if evidence.len() > MAX_CLAIMS * MAX_EVIDENCE_PER_CLAIM {
        return Err(ContractError::TooManyEvidence);
    }
    let mut ids = HashSet::with_capacity(evidence.len());
    for item in evidence {
        for (field, value, max) in [
            (
                "evidence_id",
                item.evidence_id.as_str(),
                MAX_EVIDENCE_ID_CHARS,
            ),
            ("chunk_id", item.chunk_id.as_str(), 128),
            ("document_id", item.document_id.as_str(), 128),
            (
                "source_family",
                item.source_family.as_str(),
                MAX_SOURCE_FAMILY_CHARS,
            ),
            ("content_hash", item.content_hash.as_str(), 128),
        ] {
            if !valid_token(value, max) {
                return Err(if value.len() > max {
                    ContractError::FieldTooLong(field)
                } else {
                    ContractError::EmptyOrInvalidField(field)
                });
            }
        }
        if !ids.insert(item.evidence_id.as_str()) {
            return Err(ContractError::DuplicateEvidenceId(item.evidence_id.clone()));
        }
        validate_optional(item.version.as_deref(), 256, "evidence.version")?;
        validate_optional(item.environment.as_deref(), 256, "evidence.environment")?;
        validate_optional(item.scope.as_deref(), MAX_SCOPE_CHARS, "evidence.scope")?;
    }
    Ok(())
}

pub fn validate_assessments(
    claims: &[Claim],
    evidence: &[EvidenceReference],
    assessments: &[EvidenceAssessment],
) -> Result<(), ContractError> {
    if assessments.len() > MAX_ASSESSMENTS {
        return Err(ContractError::TooManyAssessments);
    }
    let claim_ids = claims
        .iter()
        .map(|claim| claim.claim_id.as_str())
        .collect::<HashSet<_>>();
    let evidence_by_id = evidence
        .iter()
        .map(|item| (item.evidence_id.as_str(), item))
        .collect::<HashMap<_, _>>();
    let mut seen = HashSet::with_capacity(assessments.len());
    for assessment in assessments {
        if !claim_ids.contains(assessment.claim_id.as_str()) {
            return Err(ContractError::UnknownClaim(assessment.claim_id.clone()));
        }
        let source = evidence_by_id
            .get(assessment.evidence_id.as_str())
            .ok_or_else(|| ContractError::UnknownEvidence(assessment.evidence_id.clone()))?;
        if !source.temporary_payload {
            return Err(ContractError::EvidenceNotInWorkspace(
                assessment.evidence_id.clone(),
            ));
        }
        if assessment.rationale.trim().is_empty()
            || assessment.rationale.chars().count() > MAX_RATIONALE_CHARS
        {
            return Err(ContractError::FieldTooLong("assessment.rationale"));
        }
        if !valid_token(&assessment.assessor, 64) {
            return Err(ContractError::EmptyOrInvalidField("assessment.assessor"));
        }
        let key = (
            assessment.claim_id.as_str(),
            assessment.evidence_id.as_str(),
        );
        if !seen.insert(key) {
            return Err(ContractError::DuplicateAssessment {
                claim_id: assessment.claim_id.clone(),
                evidence_id: assessment.evidence_id.clone(),
            });
        }
    }
    Ok(())
}

pub fn validate_decision(
    claims: &[Claim],
    evidence: &[EvidenceReference],
    decision: &ClaimDecision,
) -> Result<(), ContractError> {
    if decision.retry_count > 2 {
        return Err(ContractError::InvalidRetryCount);
    }
    if !claims
        .iter()
        .any(|claim| claim.claim_id == decision.claim_id)
    {
        return Err(ContractError::UnknownClaim(decision.claim_id.clone()));
    }
    let by_id = evidence
        .iter()
        .map(|item| (item.evidence_id.as_str(), item))
        .collect::<HashMap<_, _>>();
    if decision.evidence_ids.len() > MAX_EVIDENCE_PER_CLAIM {
        return Err(ContractError::TooManyEvidence);
    }
    if matches!(
        decision.status,
        ClaimDecisionStatus::Supported | ClaimDecisionStatus::Contradicted
    ) && decision.evidence_ids.is_empty()
    {
        return Err(ContractError::DecisionRequiresEvidence);
    }
    let mut seen_ids = HashSet::new();
    let mut families = HashSet::new();
    for evidence_id in &decision.evidence_ids {
        let item = by_id
            .get(evidence_id.as_str())
            .ok_or_else(|| ContractError::UnknownEvidence(evidence_id.clone()))?;
        if !item.temporary_payload {
            return Err(ContractError::EvidenceNotInWorkspace(evidence_id.clone()));
        }
        if !seen_ids.insert(evidence_id.as_str()) {
            return Err(ContractError::DuplicateDecisionEvidence(
                evidence_id.clone(),
            ));
        }
        families.insert(item.source_family.as_str());
    }
    let declared_families = decision
        .source_families
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    if declared_families.len() != decision.source_families.len()
        || declared_families != families
    {
        return Err(ContractError::DecisionSourceFamiliesMismatch);
    }
    if decision.rationale.trim().is_empty()
        || decision.rationale.chars().count() > MAX_RATIONALE_CHARS
    {
        return Err(ContractError::FieldTooLong("decision.rationale"));
    }
    Ok(())
}

pub fn parse_model_claims(value: &Value) -> Result<Vec<Claim>, ContractError> {
    let claims: Vec<Claim> = serde_json::from_value(value.clone())
        .map_err(|_| ContractError::EmptyOrInvalidField("model.claims"))?;
    validate_claims(&claims)?;
    Ok(claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim() -> Claim {
        Claim {
            claim_id: "claim-1".into(),
            text: "Elasticsearch Bulk items are individually acknowledged.".into(),
            scope: Some("Elasticsearch 8.x".into()),
            required_conditions: vec![],
        }
    }

    fn evidence(temporary_payload: bool) -> EvidenceReference {
        EvidenceReference {
            evidence_id: "ev-1".into(),
            chunk_id: "chunk-1".into(),
            document_id: "doc-1".into(),
            source_family: "elastic-docs".into(),
            content_hash: "sha256:abc".into(),
            version: Some("8.x".into()),
            environment: Some("production".into()),
            scope: Some("Elasticsearch 8.x".into()),
            temporary_payload,
        }
    }

    #[test]
    fn validates_atomic_claim_contract() {
        assert!(validate_claims(&[claim()]).is_ok());
        let mut invalid = claim();
        invalid.claim_id.clear();
        assert_eq!(
            validate_claims(&[invalid]),
            Err(ContractError::EmptyOrInvalidField("claim_id"))
        );
    }

    #[test]
    fn rejects_duplicate_evidence_identity() {
        let item = evidence(true);
        assert_eq!(
            validate_evidence(&[item.clone(), item]),
            Err(ContractError::DuplicateEvidenceId("ev-1".into()))
        );
    }

    #[test]
    fn assessments_must_reference_workspace_evidence_and_unique_pairs() {
        let c = claim();
        let e = evidence(true);
        let assessment = EvidenceAssessment {
            claim_id: "claim-1".into(),
            evidence_id: "ev-1".into(),
            polarity: EvidencePolarity::Supports,
            directly_relevant: true,
            scope_matches: true,
            rationale: "The source directly states this behavior.".into(),
            assessor: "checker".into(),
        };
        assert!(validate_assessments(&[c.clone()], &[e.clone()], &[assessment.clone()]).is_ok());
        assert_eq!(
            validate_assessments(&[c], &[e], &[assessment.clone(), assessment]),
            Err(ContractError::DuplicateAssessment {
                claim_id: "claim-1".into(),
                evidence_id: "ev-1".into()
            })
        );
    }

    #[test]
    fn rejects_canonical_evidence_from_claim_assessment() {
        let assessment = EvidenceAssessment {
            claim_id: "claim-1".into(),
            evidence_id: "ev-1".into(),
            polarity: EvidencePolarity::Supports,
            directly_relevant: true,
            scope_matches: true,
            rationale: "A valid reason.".into(),
            assessor: "checker".into(),
        };
        assert_eq!(
            validate_assessments(&[claim()], &[evidence(false)], &[assessment]),
            Err(ContractError::EvidenceNotInWorkspace("ev-1".into()))
        );
    }

    #[test]
    fn decision_caps_retry_count_and_validates_source_family_membership() {
        let mut decision = ClaimDecision {
            claim_id: "claim-1".into(),
            status: ClaimDecisionStatus::Supported,
            evidence_ids: vec!["ev-1".into()],
            source_families: vec!["elastic-docs".into()],
            retry_count: 2,
            rationale: "Validated within the declared scope.".into(),
        };
        assert!(validate_decision(&[claim()], &[evidence(true)], &decision).is_ok());
        decision.retry_count = 3;
        assert_eq!(
            validate_decision(&[claim()], &[evidence(true)], &decision),
            Err(ContractError::InvalidRetryCount)
        );
    }

    #[test]
    fn supported_decision_requires_at_least_one_evidence_reference() {
        let decision = ClaimDecision {
            claim_id: "claim-1".into(),
            status: ClaimDecisionStatus::Supported,
            evidence_ids: vec![],
            source_families: vec![],
            retry_count: 0,
            rationale: "No source was provided.".into(),
        };
        assert_eq!(
            validate_decision(&[claim()], &[], &decision),
            Err(ContractError::DecisionRequiresEvidence)
        );
    }

    #[test]
    fn decision_source_families_must_exactly_match_unique_cited_sources() {
        let mut decision = ClaimDecision {
            claim_id: "claim-1".into(),
            status: ClaimDecisionStatus::Supported,
            evidence_ids: vec!["ev-1".into()],
            source_families: vec!["elastic-docs".into(), "invented-family".into()],
            retry_count: 0,
            rationale: "Direct source support.".into(),
        };
        assert_eq!(
            validate_decision(&[claim()], &[evidence(true)], &decision),
            Err(ContractError::DecisionSourceFamiliesMismatch)
        );
        decision.source_families = vec!["elastic-docs".into(), "elastic-docs".into()];
        assert_eq!(
            validate_decision(&[claim()], &[evidence(true)], &decision),
            Err(ContractError::DecisionSourceFamiliesMismatch)
        );
    }

    #[test]
    fn refuses_model_claim_payloads_that_are_not_valid_arrays() {
        assert!(parse_model_claims(&serde_json::json!({"claims":[]})).is_err());
        assert!(parse_model_claims(&serde_json::json!([{
            "claim_id":"claim-1",
            "text":"A valid claim",
            "scope":null,
            "required_conditions":[]
        }]))
        .is_ok());
    }
}
