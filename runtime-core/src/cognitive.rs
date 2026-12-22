//! Retrieval orchestration contracts for the CRazy AI Cognitive Workspace.
//!
//! The inference model remains responsible for reasoning. Durable Set Database
//! knowledge and the existing CRAI Knowledge Base remain independent evidence
//! sources. A request-scoped Elasticsearch workspace fuses and ranks only the
//! bounded candidates returned by those sources; it is not a replacement for
//! either source of truth.

use std::{collections::HashSet, future::Future, pin::Pin, sync::Arc};

pub type CognitiveFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, CognitiveError>> + Send + 'a>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum EvidenceSourceKind {
    SetDatabase,
    CraiKnowledgeBase,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EvidenceRecord {
    /// Stable identity of the source record, not a request-local Elasticsearch ID.
    pub source_record_id: String,
    pub source: EvidenceSourceKind,
    pub category: Option<String>,
    pub content: String,
    pub provenance: String,
    /// Source retrieval score. The workspace may compute a separate fused score.
    pub retrieval_score: f32,
}

impl EvidenceRecord {
    fn validate(&self) -> Result<(), CognitiveError> {
        if self.source_record_id.trim().is_empty() {
            return Err(CognitiveError::InvalidEvidence(
                "source_record_id must not be empty".into(),
            ));
        }
        if self.content.trim().is_empty() {
            return Err(CognitiveError::InvalidEvidence(
                "evidence content must not be empty".into(),
            ));
        }
        if !self.retrieval_score.is_finite() {
            return Err(CognitiveError::InvalidEvidence(
                "retrieval_score must be finite".into(),
            ));
        }
        Ok(())
    }

    fn identity(&self) -> (EvidenceSourceKind, String) {
        (self.source, self.source_record_id.clone())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetrievalRequest {
    pub request_id: String,
    pub query: String,
    pub max_candidates_per_source: usize,
    pub max_candidate_bytes_per_source: u64,
    pub max_workspace_results: usize,
}

impl RetrievalRequest {
    pub fn validate(&self) -> Result<(), CognitiveError> {
        if self.request_id.trim().is_empty() {
            return Err(CognitiveError::InvalidRequest(
                "request_id must not be empty".into(),
            ));
        }
        if self.query.trim().is_empty() {
            return Err(CognitiveError::InvalidRequest(
                "query must not be empty".into(),
            ));
        }
        if self.max_candidates_per_source == 0
            || self.max_candidate_bytes_per_source == 0
            || self.max_workspace_results == 0
        {
            return Err(CognitiveError::InvalidRequest(
                "candidate and workspace limits must be non-zero".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetrievalSummary {
    pub set_candidates: usize,
    pub kb_candidates: usize,
    pub duplicate_candidates: usize,
    pub indexed_candidates: usize,
    pub selected_evidence: usize,
    pub selected_bytes: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CognitiveRetrievalResult {
    pub evidence: Vec<EvidenceRecord>,
    pub summary: RetrievalSummary,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CognitiveError {
    InvalidRequest(String),
    InvalidEvidence(String),
    SourceContractViolation {
        expected: EvidenceSourceKind,
        actual: EvidenceSourceKind,
    },
    CandidateLimitExceeded {
        source: EvidenceSourceKind,
        candidates: usize,
        limit: usize,
    },
    CandidateBytesExceeded {
        source: EvidenceSourceKind,
        bytes: u64,
        limit: u64,
    },
    Source(String),
    Workspace(String),
}

impl std::fmt::Display for CognitiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidRequest(message) => write!(f, "invalid cognitive request: {message}"),
            Self::InvalidEvidence(message) => write!(f, "invalid evidence: {message}"),
            Self::SourceContractViolation { expected, actual } => {
                write!(
                    f,
                    "evidence source mismatch: expected {expected:?}, got {actual:?}"
                )
            }
            Self::CandidateLimitExceeded {
                source,
                candidates,
                limit,
            } => write!(
                f,
                "{source:?} returned {candidates} candidates, limit is {limit}"
            ),
            Self::CandidateBytesExceeded {
                source,
                bytes,
                limit,
            } => write!(
                f,
                "{source:?} returned {bytes} candidate bytes, limit is {limit}"
            ),
            Self::Source(message) => write!(f, "evidence source error: {message}"),
            Self::Workspace(message) => write!(f, "cognitive workspace error: {message}"),
        }
    }
}

impl std::error::Error for CognitiveError {}

/// A durable evidence provider. Implementations must apply candidate and byte
/// limits inside their query/reader before materializing results, not afterward.
pub trait EvidenceSource: Send + Sync {
    fn kind(&self) -> EvidenceSourceKind;

    fn retrieve<'a>(
        &'a self,
        request: &'a RetrievalRequest,
    ) -> CognitiveFuture<'a, Vec<EvidenceRecord>>;
}

/// Request-scoped evidence fusion boundary.
///
/// The Elasticsearch adapter is expected to create an isolated request namespace,
/// bulk-index only the supplied bounded candidates, fuse/rank them, return at most
/// limit records, and remove the temporary namespace before resolving. It must
/// also apply a short TTL/startup scavenger as a cancellation/crash safety net.
/// Existing CRAI KB indices and canonical Set DB records must never be mutated.
pub trait CognitiveWorkspace: Send + Sync {
    fn fuse_and_select<'a>(
        &'a self,
        request_id: &'a str,
        query: &'a str,
        candidates: &'a [EvidenceRecord],
        limit: usize,
    ) -> CognitiveFuture<'a, Vec<EvidenceRecord>>;
}

pub struct CognitiveRetrievalCoordinator {
    set: Arc<dyn EvidenceSource>,
    kb: Arc<dyn EvidenceSource>,
    workspace: Arc<dyn CognitiveWorkspace>,
}

impl CognitiveRetrievalCoordinator {
    pub fn new(
        set: Arc<dyn EvidenceSource>,
        kb: Arc<dyn EvidenceSource>,
        workspace: Arc<dyn CognitiveWorkspace>,
    ) -> Result<Self, CognitiveError> {
        if set.kind() != EvidenceSourceKind::SetDatabase {
            return Err(CognitiveError::SourceContractViolation {
                expected: EvidenceSourceKind::SetDatabase,
                actual: set.kind(),
            });
        }
        if kb.kind() != EvidenceSourceKind::CraiKnowledgeBase {
            return Err(CognitiveError::SourceContractViolation {
                expected: EvidenceSourceKind::CraiKnowledgeBase,
                actual: kb.kind(),
            });
        }
        Ok(Self { set, kb, workspace })
    }

    /// Retrieves bounded candidates from Set and the existing CRAI KB, removes
    /// duplicate source identities, then delegates fusion/ranking to the
    /// request-scoped Cognitive Workspace.
    pub async fn retrieve(
        &self,
        request: &RetrievalRequest,
    ) -> Result<CognitiveRetrievalResult, CognitiveError> {
        request.validate()?;

        let set_candidates = self.set.retrieve(request).await?;
        let kb_candidates = self.kb.retrieve(request).await?;
        let mut summary = RetrievalSummary {
            set_candidates: set_candidates.len(),
            kb_candidates: kb_candidates.len(),
            ..RetrievalSummary::default()
        };

        let mut candidates =
            Vec::with_capacity(set_candidates.len().saturating_add(kb_candidates.len()));
        let mut identities: HashSet<(EvidenceSourceKind, String)> = HashSet::new();
        let mut set_bytes = 0u64;
        let mut kb_bytes = 0u64;

        for (expected_source, records) in [
            (EvidenceSourceKind::SetDatabase, set_candidates),
            (EvidenceSourceKind::CraiKnowledgeBase, kb_candidates),
        ] {
            if records.len() > request.max_candidates_per_source {
                return Err(CognitiveError::CandidateLimitExceeded {
                    source: expected_source,
                    candidates: records.len(),
                    limit: request.max_candidates_per_source,
                });
            }

            for record in records {
                record.validate()?;
                if record.source != expected_source {
                    return Err(CognitiveError::SourceContractViolation {
                        expected: expected_source,
                        actual: record.source,
                    });
                }
                let bytes = u64::try_from(record.content.len()).map_err(|_| {
                    CognitiveError::InvalidEvidence("evidence byte length overflow".into())
                })?;
                let total = match expected_source {
                    EvidenceSourceKind::SetDatabase => &mut set_bytes,
                    EvidenceSourceKind::CraiKnowledgeBase => &mut kb_bytes,
                };
                *total = total.checked_add(bytes).ok_or_else(|| {
                    CognitiveError::InvalidEvidence("candidate byte accounting overflow".into())
                })?;
                if *total > request.max_candidate_bytes_per_source {
                    return Err(CognitiveError::CandidateBytesExceeded {
                        source: expected_source,
                        bytes: *total,
                        limit: request.max_candidate_bytes_per_source,
                    });
                }
                if identities.insert(record.identity()) {
                    candidates.push(record);
                } else {
                    summary.duplicate_candidates += 1;
                }
            }
        }

        summary.indexed_candidates = candidates.len();
        let evidence = self
            .workspace
            .fuse_and_select(
                &request.request_id,
                &request.query,
                &candidates,
                request.max_workspace_results,
            )
            .await?;

        if evidence.len() > request.max_workspace_results {
            return Err(CognitiveError::Workspace(format!(
                "workspace returned {} records, limit is {}",
                evidence.len(),
                request.max_workspace_results
            )));
        }

        let mut selected_ids: HashSet<(EvidenceSourceKind, String)> = HashSet::new();
        let mut selected_bytes = 0u64;
        for record in &evidence {
            record.validate()?;
            if !identities.contains(&record.identity()) {
                return Err(CognitiveError::Workspace(format!(
                    "workspace returned unknown source record {}",
                    record.source_record_id
                )));
            }
            if !selected_ids.insert(record.identity()) {
                return Err(CognitiveError::Workspace(format!(
                    "workspace returned duplicate source record {}",
                    record.source_record_id
                )));
            }
            selected_bytes = selected_bytes
                .checked_add(u64::try_from(record.content.len()).map_err(|_| {
                    CognitiveError::Workspace("selected evidence byte length overflow".into())
                })?)
                .ok_or_else(|| {
                    CognitiveError::Workspace("selected evidence byte accounting overflow".into())
                })?;
        }

        summary.selected_evidence = evidence.len();
        summary.selected_bytes = selected_bytes;
        Ok(CognitiveRetrievalResult { evidence, summary })
    }
}
