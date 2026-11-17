use std::collections::HashMap;

/// A document embedding keyed by the stable Chunk ID.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorDocument {
    pub id: String,
    pub embedding: Vec<f32>,
}

/// A vector-search result. Higher scores indicate greater cosine similarity.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorSearchResult {
    pub document_id: String,
    pub score: f32,
}

#[derive(Debug, Default)]
pub struct VectorIndex {
    dimensions: Option<usize>,
    embeddings: HashMap<String, Vec<f32>>,
}

impl VectorIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the index contents after validating every embedding.
    pub fn add_documents(
        &mut self,
        documents: Vec<VectorDocument>,
    ) -> Result<(), String> {
        let mut dimensions = None;
        let mut embeddings = HashMap::with_capacity(documents.len());

        for document in documents {
            let current_dimensions = document.embedding.len();
            if current_dimensions == 0 {
                return Err(format!(
                    "Embedding for '{}' is empty",
                    document.id
                ));
            }

            if !document.embedding.iter().all(|value| value.is_finite()) {
                return Err(format!(
                    "Embedding for '{}' contains a non-finite value",
                    document.id
                ));
            }

            match dimensions {
                Some(expected) if expected != current_dimensions => {
                    return Err(format!(
                        "Embedding dimension mismatch: expected {expected}, got {current_dimensions}"
                    ));
                }
                None => dimensions = Some(current_dimensions),
                _ => {}
            }

            if embeddings
                .insert(document.id.clone(), document.embedding)
                .is_some()
            {
                return Err(format!("Duplicate embedding ID: {}", document.id));
            }
        }

        self.dimensions = dimensions;
        self.embeddings = embeddings;
        Ok(())
    }

    pub fn document_count(&self) -> usize {
        self.embeddings.len()
    }

    pub fn dimensions(&self) -> Option<usize> {
        self.dimensions
    }

    /// Searches by cosine similarity. Invalid query vectors return no results.
    pub fn search(&self, query: &[f32], top_k: usize) -> Vec<VectorSearchResult> {
        if top_k == 0
            || query.is_empty()
            || self.dimensions != Some(query.len())
            || !query.iter().all(|value| value.is_finite())
        {
            return Vec::new();
        }

        let query_norm = vector_norm(query);
        if query_norm == 0.0 {
            return Vec::new();
        }

        let mut results: Vec<VectorSearchResult> = self
            .embeddings
            .iter()
            .filter_map(|(document_id, embedding)| {
                let score = cosine_similarity(query, query_norm, embedding)?;
                Some(VectorSearchResult {
                    document_id: document_id.clone(),
                    score,
                })
            })
            .collect();

        results.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.document_id.cmp(&right.document_id))
        });
        results.truncate(top_k);
        results
    }
}

fn vector_norm(vector: &[f32]) -> f32 {
    vector.iter().map(|value| value * value).sum::<f32>().sqrt()
}

fn cosine_similarity(left: &[f32], left_norm: f32, right: &[f32]) -> Option<f32> {
    if left.len() != right.len() {
        return None;
    }

    let right_norm = vector_norm(right);
    if right_norm == 0.0 || !right_norm.is_finite() {
        return None;
    }

    let dot = left
        .iter()
        .zip(right)
        .map(|(a, b)| a * b)
        .sum::<f32>();

    let score = dot / (left_norm * right_norm);
    score.is_finite().then_some(score)
}

/// Reciprocal Rank Fusion combines ranked result lists without comparing
/// scores produced by different retrieval algorithms.
pub fn reciprocal_rank_fusion(
    ranked_lists: &[Vec<String>],
    top_k: usize,
    rank_constant: usize,
) -> Vec<VectorSearchResult> {
    if top_k == 0 {
        return Vec::new();
    }

    let mut scores: HashMap<String, f32> = HashMap::new();
    let constant = rank_constant as f32;

    for ranked_list in ranked_lists {
        let mut seen_in_list = std::collections::HashSet::new();

        for (rank, document_id) in ranked_list.iter().enumerate() {
            if !seen_in_list.insert(document_id) {
                continue;
            }

            let contribution = 1.0 / (constant + rank as f32 + 1.0);
            *scores.entry(document_id.clone()).or_insert(0.0) += contribution;
        }
    }

    let mut results: Vec<VectorSearchResult> = scores
        .into_iter()
        .map(|(document_id, score)| VectorSearchResult { document_id, score })
        .collect();

    results.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.document_id.cmp(&right.document_id))
    });
    results.truncate(top_k);
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(id: &str, embedding: &[f32]) -> VectorDocument {
        VectorDocument {
            id: id.to_string(),
            embedding: embedding.to_vec(),
        }
    }

    #[test]
    fn cosine_search_ranks_similar_vectors_first() {
        let mut index = VectorIndex::new();
        index
            .add_documents(vec![
                document("aligned", &[1.0, 0.0]),
                document("diagonal", &[1.0, 1.0]),
                document("opposite", &[-1.0, 0.0]),
            ])
            .unwrap();

        let results = index.search(&[1.0, 0.0], 3);

        assert_eq!(results[0].document_id, "aligned");
        assert_eq!(results[1].document_id, "diagonal");
        assert_eq!(results[2].document_id, "opposite");
    }

    #[test]
    fn search_rejects_invalid_query_vectors() {
        let mut index = VectorIndex::new();
        index
            .add_documents(vec![document("valid", &[1.0, 0.0])])
            .unwrap();

        assert!(index.search(&[], 5).is_empty());
        assert!(index.search(&[1.0], 5).is_empty());
        assert!(index.search(&[0.0, 0.0], 5).is_empty());
        assert!(index.search(&[f32::NAN, 0.0], 5).is_empty());
        assert!(index.search(&[1.0, 0.0], 0).is_empty());
    }

    #[test]
    fn index_rejects_mixed_dimensions_and_non_finite_values() {
        let mut index = VectorIndex::new();

        assert!(index
            .add_documents(vec![
                document("two", &[1.0, 0.0]),
                document("three", &[1.0, 0.0, 0.0]),
            ])
            .is_err());

        assert!(index
            .add_documents(vec![document("invalid", &[f32::INFINITY])])
            .is_err());
    }

    #[test]
    fn index_rejects_duplicate_ids() {
        let mut index = VectorIndex::new();

        assert!(index
            .add_documents(vec![
                document("same", &[1.0, 0.0]),
                document("same", &[0.0, 1.0]),
            ])
            .is_err());
    }

    #[test]
    fn reciprocal_rank_fusion_combines_rankings() {
        let results = reciprocal_rank_fusion(
            &[
                vec!["a".into(), "b".into(), "c".into()],
                vec!["b".into(), "d".into(), "a".into()],
            ],
            4,
            60,
        );

        assert_eq!(results[0].document_id, "b");
        assert_eq!(results[1].document_id, "a");
        assert_eq!(results.len(), 4);
    }

    #[test]
    fn reciprocal_rank_fusion_ignores_duplicates_per_list() {
        let results = reciprocal_rank_fusion(
            &[vec!["a".into(), "a".into(), "b".into()]],
            5,
            60,
        );

        assert_eq!(results.len(), 2);
        assert!(results[0].score > results[1].score);
    }
}
