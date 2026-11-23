use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const ANN_QUERY_SET_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RelevanceLabelStatus {
    Unreviewed,
    Reviewed,
    Disputed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnnQueryCase {
    pub query_id: String,
    pub query: String,
    pub language: String,
    pub domain: String,
    /// "user_observed" or "synthetic". Synthetic examples must never be
    /// represented as real user history.
    pub origin: String,
    #[serde(default)]
    pub relevant_chunk_ids: Vec<String>,
    pub label_status: RelevanceLabelStatus,
    #[serde(default)]
    pub label_rationale: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnnQuerySet {
    pub schema_version: u32,
    pub dataset_id: String,
    pub generation_id: String,
    pub embedding_model_id: String,
    pub dimensions: usize,
    pub k: usize,
    pub cases: Vec<AnnQueryCase>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnQuerySetExpectation<'a> {
    pub generation_id: &'a str,
    pub embedding_model_id: &'a str,
    pub dimensions: usize,
    pub available_chunk_ids: &'a HashSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnnQuerySetValidation {
    pub query_count: usize,
    pub reviewed_count: usize,
    pub disputed_count: usize,
    pub unreviewed_count: usize,
    pub relevance_ready: bool,
    pub fingerprint_sha256: String,
}

impl AnnQuerySet {
    pub fn validate(
        &self,
        expected: &AnnQuerySetExpectation<'_>,
    ) -> Result<AnnQuerySetValidation, String> {
        if self.schema_version != ANN_QUERY_SET_SCHEMA_VERSION {
            return Err(format!(
                "ANN Query Set schema mismatch: expected {}, got {}",
                ANN_QUERY_SET_SCHEMA_VERSION, self.schema_version
            ));
        }
        if self.dataset_id.trim().is_empty() || self.generation_id.trim().is_empty()
            || self.embedding_model_id.trim().is_empty()
        {
            return Err("ANN Query Set identity fields cannot be empty".into());
        }
        if self.generation_id != expected.generation_id {
            return Err("ANN Query Set Generation ID mismatch".into());
        }
        if self.embedding_model_id != expected.embedding_model_id {
            return Err("ANN Query Set Embedding Model ID mismatch".into());
        }
        if self.dimensions == 0 || self.dimensions != expected.dimensions {
            return Err("ANN Query Set embedding dimension mismatch".into());
        }
        if self.k == 0 || self.cases.is_empty() {
            return Err("ANN Query Set requires k > 0 and at least one query".into());
        }

        let mut seen_queries = HashSet::with_capacity(self.cases.len());
        let mut reviewed_count = 0;
        let mut disputed_count = 0;
        let mut unreviewed_count = 0;

        for case in &self.cases {
            if case.query_id.trim().is_empty() || !seen_queries.insert(case.query_id.as_str()) {
                return Err(format!("ANN Query Set contains an empty or duplicate query ID: '{}'", case.query_id));
            }
            if case.query.trim().is_empty() || case.language.trim().is_empty()
                || case.domain.trim().is_empty()
            {
                return Err(format!("ANN Query Set case '{}' has empty query metadata", case.query_id));
            }
            if case.origin != "user_observed" && case.origin != "synthetic" {
                return Err(format!("ANN Query Set case '{}' has unsupported origin '{}'", case.query_id, case.origin));
            }

            let mut seen_labels = HashSet::new();
            for chunk_id in &case.relevant_chunk_ids {
                if chunk_id.trim().is_empty() || !seen_labels.insert(chunk_id.as_str()) {
                    return Err(format!("ANN Query Set case '{}' has an empty or duplicate relevance label", case.query_id));
                }
                if !expected.available_chunk_ids.contains(chunk_id) {
                    return Err(format!("ANN Query Set case '{}' references unknown Chunk ID '{}'", case.query_id, chunk_id));
                }
            }

            match case.label_status {
                RelevanceLabelStatus::Unreviewed => {
                    unreviewed_count += 1;
                    if !case.relevant_chunk_ids.is_empty() {
                        return Err(format!("Unreviewed case '{}' cannot contain relevance labels", case.query_id));
                    }
                }
                RelevanceLabelStatus::Reviewed => {
                    reviewed_count += 1;
                    if case.relevant_chunk_ids.is_empty()
                        || case.label_rationale.as_deref().unwrap_or("").trim().is_empty()
                    {
                        return Err(format!("Reviewed case '{}' requires relevant Chunk IDs and a rationale", case.query_id));
                    }
                }
                RelevanceLabelStatus::Disputed => disputed_count += 1,
            }
        }

        let canonical = serde_json::to_vec(self)
            .map_err(|error| format!("ANN Query Set fingerprint serialization failed: {error}"))?;
        let fingerprint_sha256 = hex::encode(Sha256::digest(canonical));

        Ok(AnnQuerySetValidation {
            query_count: self.cases.len(),
            reviewed_count,
            disputed_count,
            unreviewed_count,
            relevance_ready: reviewed_count > 0 && disputed_count == 0 && unreviewed_count == 0,
            fingerprint_sha256,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected() -> HashSet<String> {
        HashSet::from(["chunk-a".to_string(), "chunk-b".to_string()])
    }

    fn case(status: RelevanceLabelStatus) -> AnnQueryCase {
        AnnQueryCase {
            query_id: "q1".into(),
            query: "Rust ownership and borrowing".into(),
            language: "en".into(),
            domain: "rust".into(),
            origin: "synthetic".into(),
            relevant_chunk_ids: Vec::new(),
            label_status: status,
            label_rationale: None,
        }
    }

    fn dataset(case: AnnQueryCase) -> AnnQuerySet {
        AnnQuerySet {
            schema_version: ANN_QUERY_SET_SCHEMA_VERSION,
            dataset_id: "bootstrap-v1".into(),
            generation_id: "gen-1".into(),
            embedding_model_id: "embed-v1".into(),
            dimensions: 3,
            k: 10,
            cases: vec![case],
        }
    }

    #[test]
    fn accepts_unlabeled_bootstrap_query_set_without_claiming_relevance_quality() {
        let chunks = expected();
        let result = dataset(case(RelevanceLabelStatus::Unreviewed))
            .validate(&AnnQuerySetExpectation {
                generation_id: "gen-1",
                embedding_model_id: "embed-v1",
                dimensions: 3,
                available_chunk_ids: &chunks,
            }).unwrap();
        assert_eq!(result.query_count, 1);
        assert_eq!(result.unreviewed_count, 1);
        assert!(!result.relevance_ready);
        assert_eq!(result.fingerprint_sha256.len(), 64);
    }

    #[test]
    fn reviewed_labels_require_existing_chunk_ids_and_rationale() {
        let chunks = expected();
        let mut reviewed = case(RelevanceLabelStatus::Reviewed);
        reviewed.relevant_chunk_ids = vec!["chunk-a".into()];
        reviewed.label_rationale = Some("Contains the ownership rule".into());
        assert!(dataset(reviewed.clone()).validate(&AnnQuerySetExpectation {
            generation_id: "gen-1",
            embedding_model_id: "embed-v1",
            dimensions: 3,
            available_chunk_ids: &chunks,
        }).is_ok());

        reviewed.relevant_chunk_ids = vec!["missing-chunk".into()];
        assert!(dataset(reviewed).validate(&AnnQuerySetExpectation {
            generation_id: "gen-1",
            embedding_model_id: "embed-v1",
            dimensions: 3,
            available_chunk_ids: &chunks,
        }).is_err());
    }

    #[test]
    fn rejects_duplicate_query_ids_and_generation_or_model_mismatch() {
        let chunks = expected();
        let mut duplicate = dataset(case(RelevanceLabelStatus::Unreviewed));
        duplicate.cases.push(duplicate.cases[0].clone());
        assert!(duplicate.validate(&AnnQuerySetExpectation {
            generation_id: "gen-1",
            embedding_model_id: "embed-v1",
            dimensions: 3,
            available_chunk_ids: &chunks,
        }).is_err());

        let valid = dataset(case(RelevanceLabelStatus::Unreviewed));
        assert!(valid.validate(&AnnQuerySetExpectation {
            generation_id: "old-gen",
            embedding_model_id: "embed-v1",
            dimensions: 3,
            available_chunk_ids: &chunks,
        }).is_err());
        assert!(valid.validate(&AnnQuerySetExpectation {
            generation_id: "gen-1",
            embedding_model_id: "other-model",
            dimensions: 3,
            available_chunk_ids: &chunks,
        }).is_err());
    }
}
