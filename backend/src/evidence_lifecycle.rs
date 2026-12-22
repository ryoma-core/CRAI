//! Bounded claim-level Evidence Lifecycle state machine.
//!
//! This module controls the policy transitions independently of Elasticsearch
//! transport. The backend adapter persists the emitted decisions and removes
//! temporary claim payloads only after a terminal resolved decision.

use std::collections::{HashMap, HashSet};

use crate::evidence_contract::{Claim, ClaimDecision, ClaimDecisionStatus, EvidenceReference};

pub const DEFAULT_MAX_RETRIES: u8 = 2;
pub const DEFAULT_MAX_EVIDENCE_PER_CLAIM: usize = 16;
pub const DEFAULT_MAX_TOTAL_EVIDENCE: usize = 256;
pub const MAX_SUPPORTED_RETRIES: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimLifecycleState {
    Drafted,
    EvidenceGathering,
    CrossChecking,
    Conflict,
    Resolved,
    Finalized,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceLifecycleEvent {
    EvidenceGatheringStarted,
    EvidenceAdded,
    CrossCheckStarted,
    ConflictDetected,
    RetryScheduled,
    ClaimResolved,
    ClaimFinalized,
    ClaimExpired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceLifecycleTrace {
    pub sequence: u64,
    pub claim_id: String,
    pub state: ClaimLifecycleState,
    pub event: EvidenceLifecycleEvent,
    pub evidence_ids: Vec<String>,
    pub retry_count: u8,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LifecycleError {
    UnknownClaim(String),
    InvalidTransition {
        claim_id: String,
        state: ClaimLifecycleState,
    },
    RetryLimitReached,
    EvidenceLimitReached,
    DuplicateEvidence(String),
    ConflictingDecision(String),
    IncompleteFinalization(String),
    InvalidConfiguration,
}

impl std::fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for LifecycleError {}

#[derive(Debug, Clone)]
pub struct ClaimLifecycleConfig {
    pub max_retries: u8,
    pub max_evidence_per_claim: usize,
    pub max_total_evidence: usize,
}
impl Default for ClaimLifecycleConfig {
    fn default() -> Self {
        Self {
            max_retries: DEFAULT_MAX_RETRIES,
            max_evidence_per_claim: DEFAULT_MAX_EVIDENCE_PER_CLAIM,
            max_total_evidence: DEFAULT_MAX_TOTAL_EVIDENCE,
        }
    }
}
impl ClaimLifecycleConfig {
    pub fn validate(&self) -> Result<(), LifecycleError> {
        if self.max_retries > MAX_SUPPORTED_RETRIES
            || self.max_evidence_per_claim == 0
            || self.max_evidence_per_claim > 32
            || self.max_total_evidence == 0
            || self.max_total_evidence > 1024
        {
            return Err(LifecycleError::InvalidConfiguration);
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct ClaimState {
    claim: Claim,
    state: ClaimLifecycleState,
    retry_count: u8,
    evidence: HashMap<String, EvidenceReference>,
    seen_chunks: HashSet<String>,
    seen_documents: HashSet<String>,
    decision: Option<ClaimDecision>,
}

#[derive(Debug, Clone)]
pub struct EvidenceLifecycle {
    config: ClaimLifecycleConfig,
    claims: HashMap<String, ClaimState>,
    trace: Vec<EvidenceLifecycleTrace>,
    total_evidence: usize,
}

impl EvidenceLifecycle {
    pub fn new(claims: Vec<Claim>, config: ClaimLifecycleConfig) -> Result<Self, LifecycleError> {
        config.validate()?;
        if claims.is_empty() || claims.len() > crate::evidence_contract::MAX_CLAIMS {
            return Err(LifecycleError::InvalidConfiguration);
        }
        let mut states = HashMap::with_capacity(claims.len());
        for claim in claims {
            let id = claim.claim_id.clone();
            if states.contains_key(&id) {
                return Err(LifecycleError::InvalidConfiguration);
            }
            states.insert(
                id,
                ClaimState {
                    claim,
                    state: ClaimLifecycleState::Drafted,
                    retry_count: 0,
                    evidence: HashMap::new(),
                    seen_chunks: HashSet::new(),
                    seen_documents: HashSet::new(),
                    decision: None,
                },
            );
        }
        Ok(Self {
            config,
            claims: states,
            trace: Vec::new(),
            total_evidence: 0,
        })
    }

    pub fn state(&self, claim_id: &str) -> Result<ClaimLifecycleState, LifecycleError> {
        self.claims
            .get(claim_id)
            .map(|state| state.state)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))
    }

    pub fn retry_count(&self, claim_id: &str) -> Result<u8, LifecycleError> {
        self.claims
            .get(claim_id)
            .map(|state| state.retry_count)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))
    }

    pub fn claim_text(&self, claim_id: &str) -> Result<&str, LifecycleError> {
        self.claims
            .get(claim_id)
            .map(|state| state.claim.text.as_str())
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))
    }

    pub fn add_evidence(
        &mut self,
        claim_id: &str,
        evidence: EvidenceReference,
    ) -> Result<bool, LifecycleError> {
        let (state_kind, state_evidence_len, chunk_seen, evidence_seen) = {
            let state = self
                .claims
                .get(claim_id)
                .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
            (
                state.state,
                state.evidence.len(),
                state.seen_chunks.contains(&evidence.chunk_id),
                state.evidence.contains_key(&evidence.evidence_id),
            )
        };
        if matches!(
            state_kind,
            ClaimLifecycleState::Resolved
                | ClaimLifecycleState::Finalized
                | ClaimLifecycleState::Expired
        ) {
            return Err(LifecycleError::InvalidTransition {
                claim_id: claim_id.to_owned(),
                state: state_kind,
            });
        }
        if evidence_seen || chunk_seen {
            return Ok(false);
        }
        if state_evidence_len >= self.config.max_evidence_per_claim
            || self.total_evidence >= self.config.max_total_evidence
        {
            return Err(LifecycleError::EvidenceLimitReached);
        }
        let next_total = self.total_evidence.saturating_add(1);
        let state = self
            .claims
            .get_mut(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
        state.seen_chunks.insert(evidence.chunk_id.clone());
        state.seen_documents.insert(evidence.document_id.clone());
        state
            .evidence
            .insert(evidence.evidence_id.clone(), evidence.clone());
        state.state = ClaimLifecycleState::EvidenceGathering;
        self.total_evidence = next_total;
        let evidence_id = evidence.evidence_id;
        self.push_trace(
            claim_id,
            ClaimLifecycleState::EvidenceGathering,
            EvidenceLifecycleEvent::EvidenceAdded,
            vec![evidence_id],
            "Evidence staged into the current execution workspace.",
        );
        Ok(true)
    }

    pub fn seen_chunk_ids(&self, claim_id: &str) -> Result<Vec<String>, LifecycleError> {
        let state = self
            .claims
            .get(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
        let mut values = state.seen_chunks.iter().cloned().collect::<Vec<_>>();
        values.sort();
        Ok(values)
    }

    /// Document IDs are diversity hints, not hard exclusions. A second chunk
    /// from the same document may be relevant when it is independently useful.
    pub fn document_diversity_hints(&self, claim_id: &str) -> Result<Vec<String>, LifecycleError> {
        let state = self
            .claims
            .get(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
        let mut values = state.seen_documents.iter().cloned().collect::<Vec<_>>();
        values.sort();
        Ok(values)
    }

    pub fn begin_cross_check(&mut self, claim_id: &str) -> Result<(), LifecycleError> {
        let state = self
            .claims
            .get_mut(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
        if state.state != ClaimLifecycleState::EvidenceGathering || state.evidence.is_empty() {
            return Err(LifecycleError::InvalidTransition {
                claim_id: claim_id.to_owned(),
                state: state.state,
            });
        }
        state.state = ClaimLifecycleState::CrossChecking;
        self.push_trace(
            claim_id,
            ClaimLifecycleState::CrossChecking,
            EvidenceLifecycleEvent::CrossCheckStarted,
            Vec::new(),
            "Maker and Checker must assess the same bounded evidence snapshot.",
        );
        Ok(())
    }

    pub fn apply_decision(&mut self, decision: ClaimDecision) -> Result<bool, LifecycleError> {
        let claim_id = decision.claim_id.clone();
        let state = self
            .claims
            .get_mut(&claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.clone()))?;
        if state.state != ClaimLifecycleState::CrossChecking {
            return Err(LifecycleError::InvalidTransition {
                claim_id,
                state: state.state,
            });
        }
        for evidence_id in &decision.evidence_ids {
            if !state.evidence.contains_key(evidence_id) {
                return Err(LifecycleError::ConflictingDecision(
                    "decision references evidence outside this claim snapshot".to_owned(),
                ));
            }
        }
        let expected_families = decision
            .evidence_ids
            .iter()
            .filter_map(|id| state.evidence.get(id))
            .map(|evidence| evidence.source_family.as_str())
            .collect::<HashSet<_>>();
        if decision
            .source_families
            .iter()
            .any(|family| !expected_families.contains(family.as_str()))
        {
            return Err(LifecycleError::ConflictingDecision(
                "decision source family is not present in the cited evidence".to_owned(),
            ));
        }
        let resolved = matches!(
            decision.status,
            ClaimDecisionStatus::Supported | ClaimDecisionStatus::Contradicted
        );
        let evidence_ids = decision.evidence_ids.clone();
        let retry_count = state.retry_count;
        state.decision = Some(decision);
        state.state = if resolved {
            ClaimLifecycleState::Resolved
        } else {
            ClaimLifecycleState::Conflict
        };
        self.trace.push(EvidenceLifecycleTrace {
            sequence: self.trace.len() as u64 + 1,
            claim_id,
            state: if resolved {
                ClaimLifecycleState::Resolved
            } else {
                ClaimLifecycleState::Conflict
            },
            event: if resolved {
                EvidenceLifecycleEvent::ClaimResolved
            } else {
                EvidenceLifecycleEvent::ConflictDetected
            },
            evidence_ids,
            retry_count,
            detail: if resolved {
                "Claim decision is terminal; temporary claim payloads may now be reclaimed.".into()
            } else {
                "Claim remains conditional or insufficient; retain bounded conflict evidence."
                    .into()
            },
        });
        Ok(resolved)
    }

    pub fn mark_insufficient_without_evidence(
        &mut self,
        claim_id: &str,
        rationale: &str,
    ) -> Result<ClaimDecision, LifecycleError> {
        let state = self
            .claims
            .get_mut(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
        if !state.evidence.is_empty()
            || !matches!(
                state.state,
                ClaimLifecycleState::Drafted | ClaimLifecycleState::EvidenceGathering
            )
        {
            return Err(LifecycleError::InvalidTransition {
                claim_id: claim_id.to_owned(),
                state: state.state,
            });
        }
        let decision = ClaimDecision {
            claim_id: claim_id.to_owned(),
            status: ClaimDecisionStatus::Insufficient,
            evidence_ids: Vec::new(),
            source_families: Vec::new(),
            retry_count: state.retry_count,
            rationale: rationale
                .chars()
                .take(crate::evidence_contract::MAX_RATIONALE_CHARS)
                .collect(),
        };
        state.state = ClaimLifecycleState::Conflict;
        state.decision = Some(decision.clone());
        self.push_trace(
            claim_id,
            ClaimLifecycleState::Conflict,
            EvidenceLifecycleEvent::ConflictDetected,
            Vec::new(),
            "No evidence was available for this claim; the final status is insufficient.",
        );
        Ok(decision)
    }

    pub fn finish_retry_without_new_evidence(
        &mut self,
        claim_id: &str,
    ) -> Result<ClaimDecision, LifecycleError> {
        let state = self
            .claims
            .get_mut(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
        if state.state != ClaimLifecycleState::EvidenceGathering {
            return Err(LifecycleError::InvalidTransition {
                claim_id: claim_id.to_owned(),
                state: state.state,
            });
        }
        let mut decision = state
            .decision
            .clone()
            .ok_or_else(|| LifecycleError::IncompleteFinalization(claim_id.to_owned()))?;
        decision.retry_count = state.retry_count;
        state.decision = Some(decision.clone());
        state.state = ClaimLifecycleState::Conflict;
        let retry_count = state.retry_count;
        self.trace.push(EvidenceLifecycleTrace {
            sequence: self.trace.len() as u64 + 1,
            claim_id: claim_id.to_owned(),
            state: ClaimLifecycleState::Conflict,
            event: EvidenceLifecycleEvent::ConflictDetected,
            evidence_ids: decision.evidence_ids.clone(),
            retry_count,
            detail: "No new evidence was retrieved; the previous conflict decision remains final."
                .into(),
        });
        Ok(decision)
    }

    pub fn schedule_retry(&mut self, claim_id: &str) -> Result<(), LifecycleError> {
        let state = self
            .claims
            .get_mut(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
        if state.state != ClaimLifecycleState::Conflict {
            return Err(LifecycleError::InvalidTransition {
                claim_id: claim_id.to_owned(),
                state: state.state,
            });
        }
        if state.retry_count >= self.config.max_retries {
            return Err(LifecycleError::RetryLimitReached);
        }
        state.retry_count += 1;
        // Keep the last conflict decision while a retry is pending. If the
        // retrieval layer finds no new evidence, the adapter can restore this
        // decision instead of leaving the claim stuck in EvidenceGathering.
        state.state = ClaimLifecycleState::EvidenceGathering;
        self.push_trace(
            claim_id,
            ClaimLifecycleState::EvidenceGathering,
            EvidenceLifecycleEvent::RetryScheduled,
            Vec::new(),
            "New evidence may be fetched; seen chunk IDs remain excluded.",
        );
        Ok(())
    }

    pub fn finalize(&mut self) -> Result<Vec<ClaimDecision>, LifecycleError> {
        let mut decisions = Vec::with_capacity(self.claims.len());
        for (claim_id, state) in &self.claims {
            let Some(decision) = state.decision.clone() else {
                return Err(LifecycleError::IncompleteFinalization(claim_id.clone()));
            };
            if state.state != ClaimLifecycleState::Resolved
                && state.state != ClaimLifecycleState::Conflict
            {
                return Err(LifecycleError::IncompleteFinalization(claim_id.clone()));
            }
            decisions.push(decision);
        }
        decisions.sort_by(|a, b| a.claim_id.cmp(&b.claim_id));
        for decision in &decisions {
            let state = self
                .claims
                .get_mut(&decision.claim_id)
                .expect("claim exists");
            state.state = ClaimLifecycleState::Finalized;
            self.push_trace(
                &decision.claim_id,
                ClaimLifecycleState::Finalized,
                EvidenceLifecycleEvent::ClaimFinalized,
                decision.evidence_ids.clone(),
                "Final claim status recorded; unresolved payloads remain bounded by workspace TTL.",
            );
        }
        Ok(decisions)
    }

    pub fn trace(&self) -> &[EvidenceLifecycleTrace] {
        &self.trace
    }

    pub fn resolved_claim_ids(&self) -> Vec<String> {
        let mut ids = self
            .claims
            .iter()
            .filter(|(_, state)| state.state == ClaimLifecycleState::Resolved)
            .map(|(claim_id, _)| claim_id.clone())
            .collect::<Vec<_>>();
        ids.sort();
        ids
    }

    pub fn decision(&self, claim_id: &str) -> Result<&ClaimDecision, LifecycleError> {
        self.claims
            .get(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?
            .decision
            .as_ref()
            .ok_or_else(|| LifecycleError::IncompleteFinalization(claim_id.to_owned()))
    }

    pub fn evidence_snapshot(
        &self,
        claim_id: &str,
    ) -> Result<Vec<EvidenceReference>, LifecycleError> {
        let state = self
            .claims
            .get(claim_id)
            .ok_or_else(|| LifecycleError::UnknownClaim(claim_id.to_owned()))?;
        let mut evidence = state.evidence.values().cloned().collect::<Vec<_>>();
        evidence.sort_by(|left, right| left.evidence_id.cmp(&right.evidence_id));
        Ok(evidence)
    }

    fn push_trace(
        &mut self,
        claim_id: &str,
        state: ClaimLifecycleState,
        event: EvidenceLifecycleEvent,
        evidence_ids: Vec<String>,
        detail: &str,
    ) {
        self.trace.push(EvidenceLifecycleTrace {
            sequence: self.trace.len() as u64 + 1,
            claim_id: claim_id.to_owned(),
            state,
            event,
            evidence_ids,
            retry_count: self
                .claims
                .get(claim_id)
                .map(|s| s.retry_count)
                .unwrap_or(0),
            detail: detail.to_owned(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim() -> Claim {
        Claim {
            claim_id: "claim-1".into(),
            text: "Bulk item acknowledgement is checked individually.".into(),
            scope: None,
            required_conditions: Vec::new(),
        }
    }

    fn evidence(id: &str, chunk: &str, document: &str, family: &str) -> EvidenceReference {
        EvidenceReference {
            evidence_id: id.into(),
            chunk_id: chunk.into(),
            document_id: document.into(),
            source_family: family.into(),
            content_hash: format!("sha256:{id}"),
            version: None,
            environment: None,
            scope: None,
            temporary_payload: true,
        }
    }

    fn decision(status: ClaimDecisionStatus, ids: Vec<&str>) -> ClaimDecision {
        ClaimDecision {
            claim_id: "claim-1".into(),
            status,
            evidence_ids: ids.into_iter().map(str::to_owned).collect(),
            source_families: vec!["family-a".into()],
            retry_count: 0,
            rationale: "Evidence relation was checked against the claim.".into(),
        }
    }

    #[test]
    fn evidence_ids_and_chunks_are_deduplicated() {
        let mut lifecycle =
            EvidenceLifecycle::new(vec![claim()], ClaimLifecycleConfig::default()).unwrap();
        assert!(lifecycle
            .add_evidence("claim-1", evidence("ev-1", "chunk-1", "doc-1", "family-a"))
            .unwrap());
        assert!(!lifecycle
            .add_evidence("claim-1", evidence("ev-2", "chunk-1", "doc-2", "family-b"))
            .unwrap());
        assert_eq!(
            lifecycle.seen_chunk_ids("claim-1").unwrap(),
            vec!["chunk-1"]
        );
    }

    #[test]
    fn document_ids_are_hints_not_hard_exclusions() {
        let mut lifecycle =
            EvidenceLifecycle::new(vec![claim()], ClaimLifecycleConfig::default()).unwrap();
        lifecycle
            .add_evidence("claim-1", evidence("ev-1", "chunk-1", "doc-1", "family-a"))
            .unwrap();
        assert!(lifecycle
            .add_evidence("claim-1", evidence("ev-2", "chunk-2", "doc-1", "family-a"))
            .unwrap());
        assert_eq!(
            lifecycle.document_diversity_hints("claim-1").unwrap(),
            vec!["doc-1"]
        );
    }

    #[test]
    fn supported_decision_resolves_claim_and_conflict_can_retry() {
        let mut lifecycle =
            EvidenceLifecycle::new(vec![claim()], ClaimLifecycleConfig::default()).unwrap();
        lifecycle
            .add_evidence("claim-1", evidence("ev-1", "chunk-1", "doc-1", "family-a"))
            .unwrap();
        lifecycle.begin_cross_check("claim-1").unwrap();
        assert!(
            lifecycle
                .apply_decision(decision(ClaimDecisionStatus::Conditional, vec!["ev-1"]))
                .unwrap()
                == false
        );
        assert_eq!(
            lifecycle.state("claim-1").unwrap(),
            ClaimLifecycleState::Conflict
        );
        lifecycle.schedule_retry("claim-1").unwrap();
        assert_eq!(lifecycle.retry_count("claim-1").unwrap(), 1);
        lifecycle.begin_cross_check("claim-1").unwrap();
        assert!(lifecycle
            .apply_decision(decision(ClaimDecisionStatus::Supported, vec!["ev-1"]))
            .unwrap());
        assert_eq!(
            lifecycle.state("claim-1").unwrap(),
            ClaimLifecycleState::Resolved
        );
    }

    #[test]
    fn retry_without_new_evidence_restores_previous_conflict_for_finalization() {
        let mut lifecycle =
            EvidenceLifecycle::new(vec![claim()], ClaimLifecycleConfig::default()).unwrap();
        lifecycle
            .add_evidence("claim-1", evidence("ev-1", "chunk-1", "doc-1", "family-a"))
            .unwrap();
        lifecycle.begin_cross_check("claim-1").unwrap();
        lifecycle
            .apply_decision(decision(ClaimDecisionStatus::Conditional, vec!["ev-1"]))
            .unwrap();
        lifecycle.schedule_retry("claim-1").unwrap();
        let restored = lifecycle
            .finish_retry_without_new_evidence("claim-1")
            .unwrap();
        assert_eq!(restored.status, ClaimDecisionStatus::Conditional);
        assert_eq!(
            lifecycle.state("claim-1").unwrap(),
            ClaimLifecycleState::Conflict
        );
        assert_eq!(lifecycle.finalize().unwrap().len(), 1);
    }

    #[test]
    fn retry_and_total_evidence_limits_are_enforced() {
        let config = ClaimLifecycleConfig {
            max_retries: 0,
            max_evidence_per_claim: 1,
            max_total_evidence: 1,
        };
        let mut lifecycle = EvidenceLifecycle::new(vec![claim()], config).unwrap();
        lifecycle
            .add_evidence("claim-1", evidence("ev-1", "chunk-1", "doc-1", "family-a"))
            .unwrap();
        assert_eq!(
            lifecycle.add_evidence("claim-1", evidence("ev-2", "chunk-2", "doc-2", "family-b")),
            Err(LifecycleError::EvidenceLimitReached)
        );
        lifecycle.begin_cross_check("claim-1").unwrap();
        lifecycle
            .apply_decision(decision(ClaimDecisionStatus::Insufficient, vec!["ev-1"]))
            .unwrap();
        assert_eq!(
            lifecycle.schedule_retry("claim-1"),
            Err(LifecycleError::RetryLimitReached)
        );
    }

    #[test]
    fn retry_without_new_evidence_preserves_previous_conflict_decision() {
        let mut lifecycle =
            EvidenceLifecycle::new(vec![claim()], ClaimLifecycleConfig::default()).unwrap();
        lifecycle
            .add_evidence("claim-1", evidence("ev-1", "chunk-1", "doc-1", "family-a"))
            .unwrap();
        lifecycle.begin_cross_check("claim-1").unwrap();
        lifecycle
            .apply_decision(decision(ClaimDecisionStatus::Conditional, vec!["ev-1"]))
            .unwrap();
        lifecycle.schedule_retry("claim-1").unwrap();
        let final_decision = lifecycle
            .finish_retry_without_new_evidence("claim-1")
            .unwrap();
        assert_eq!(final_decision.status, ClaimDecisionStatus::Conditional);
        assert_eq!(final_decision.retry_count, 1);
        assert_eq!(lifecycle.finalize().unwrap().len(), 1);
    }

    #[test]
    fn no_evidence_claim_can_be_finalized_as_insufficient() {
        let mut lifecycle =
            EvidenceLifecycle::new(vec![claim()], ClaimLifecycleConfig::default()).unwrap();
        let decision = lifecycle
            .mark_insufficient_without_evidence("claim-1", "No source evidence was available.")
            .unwrap();
        assert_eq!(decision.status, ClaimDecisionStatus::Insufficient);
        assert_eq!(
            lifecycle.state("claim-1").unwrap(),
            ClaimLifecycleState::Conflict
        );
        assert_eq!(lifecycle.finalize().unwrap().len(), 1);
    }

    #[test]
    fn finalization_requires_all_claims_to_have_decisions() {
        let first = claim();
        let second = Claim {
            claim_id: "claim-2".into(),
            text: "Second claim.".into(),
            scope: None,
            required_conditions: Vec::new(),
        };
        let mut lifecycle =
            EvidenceLifecycle::new(vec![first, second], ClaimLifecycleConfig::default()).unwrap();
        lifecycle
            .add_evidence("claim-1", evidence("ev-1", "chunk-1", "doc-1", "family-a"))
            .unwrap();
        lifecycle.begin_cross_check("claim-1").unwrap();
        lifecycle
            .apply_decision(decision(ClaimDecisionStatus::Supported, vec!["ev-1"]))
            .unwrap();
        assert!(matches!(
            lifecycle.finalize(),
            Err(LifecycleError::IncompleteFinalization(_))
        ));
    }
}
