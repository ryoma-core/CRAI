use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
};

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

#[derive(Debug, Clone, Copy, PartialEq)]
struct HeapEntry<'a> {
    document_id: &'a str,
    score: f32,
}

// BinaryHeap is a max-heap. Reverse the ordering so its head is the
// worst retained candidate (lowest score, then lexicographically largest ID).
impl Eq for HeapEntry<'_> {}

impl PartialOrd for HeapEntry<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapEntry<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| other.document_id.cmp(&self.document_id))
    }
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
    pub fn add_documents(&mut self, documents: Vec<VectorDocument>) -> Result<(), String> {
        let mut dimensions = None;
        let mut embeddings = HashMap::with_capacity(documents.len());

        for document in documents {
            let current_dimensions = document.embedding.len();
            if current_dimensions == 0 {
                return Err(format!("Embedding for '{}' is empty", document.id));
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

            // Move the ID into the map instead of allocating a duplicate
            // String for every indexed embedding.
            match embeddings.entry(document.id) {
                std::collections::hash_map::Entry::Occupied(entry) => {
                    return Err(format!("Duplicate embedding ID: {}", entry.key()));
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(document.embedding);
                }
            }
        }

        self.dimensions = dimensions;
        self.embeddings = embeddings;
        Ok(())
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

        // Keep only the best K candidates while scanning. Materializing and
        // sorting every vector result makes memory usage proportional to the
        // entire corpus (millions of IDs) even though callers need only K.
        let mut best: BinaryHeap<HeapEntry<'_>> =
            BinaryHeap::with_capacity(top_k.min(self.embeddings.len()));

        for (document_id, embedding) in &self.embeddings {
            let Some(score) = cosine_similarity(query, query_norm, embedding) else {
                continue;
            };

            let should_insert = if best.len() < top_k {
                true
            } else {
                best.peek().is_some_and(|worst| {
                    score.total_cmp(&worst.score) == Ordering::Greater
                        || (score.total_cmp(&worst.score) == Ordering::Equal
                            && document_id.as_str() < worst.document_id)
                })
            };

            if should_insert {
                if best.len() == top_k {
                    best.pop();
                }
                best.push(HeapEntry {
                    document_id: document_id.as_str(),
                    score,
                });
            }
        }

        let mut results = best.into_vec();
        results.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| left.document_id.cmp(&right.document_id))
        });

        results
            .into_iter()
            .map(|entry| VectorSearchResult {
                document_id: entry.document_id.to_owned(),
                score: entry.score,
            })
            .collect()
    }
}

// Accumulate in f64: squaring valid f32 embeddings in f32 can overflow for
// large magnitudes or underflow to zero for small magnitudes.
fn vector_norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|value| {
            let value = f64::from(*value);
            value * value
        })
        .sum::<f64>()
        .sqrt()
}

fn cosine_similarity(left: &[f32], left_norm: f64, right: &[f32]) -> Option<f32> {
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
        .map(|(a, b)| f64::from(*a) * f64::from(*b))
        .sum::<f64>();

    let score = dot / (left_norm * right_norm);
    score.is_finite().then_some(score as f32)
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
        let mut unique_rank = 0usize;

        for document_id in ranked_list {
            if !seen_in_list.insert(document_id) {
                continue;
            }

            let contribution = 1.0 / (constant + unique_rank as f32 + 1.0);
            *scores.entry(document_id.clone()).or_insert(0.0) += contribution;
            unique_rank += 1;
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
    fn search_keeps_only_top_k_and_uses_deterministic_tie_breaking() {
        let mut index = VectorIndex::new();
        index
            .add_documents(vec![
                document("z-tie", &[1.0, 0.0]),
                document("b-best", &[0.9, 0.1]),
                document("a-tie", &[1.0, 0.0]),
                document("low", &[0.0, 1.0]),
            ])
            .unwrap();

        let results = index.search(&[1.0, 0.0], 2);

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].document_id, "a-tie");
        assert_eq!(results[1].document_id, "z-tie");
    }

    #[test]
    fn cosine_search_is_stable_for_large_and_small_finite_values() {
        let mut index = VectorIndex::new();
        index
            .add_documents(vec![
                document("large-aligned", &[1.0e30, 1.0e30]),
                document("large-orthogonal", &[1.0e30, -1.0e30]),
                document("small-aligned", &[1.0e-30, 1.0e-30]),
                document("small-orthogonal", &[1.0e-30, -1.0e-30]),
            ])
            .unwrap();

        let large = index.search(&[1.0e30, 1.0e30], 4);
        assert_eq!(large[0].document_id, "large-aligned");
        assert_eq!(large[1].document_id, "small-aligned");
        assert!(large[0].score > 0.999_99);
        assert!(large[1].score > 0.999_99);

        let small = index.search(&[1.0e-30, 1.0e-30], 4);
        assert_eq!(small[0].document_id, "large-aligned");
        assert_eq!(small[1].document_id, "small-aligned");
        assert!(small[0].score > 0.999_99);
        assert!(small[1].score > 0.999_99);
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
    fn reciprocal_rank_fusion_ignores_duplicates_per_list_without_penalizing_later_candidates() {
        let results = reciprocal_rank_fusion(&[vec!["a".into(), "a".into(), "b".into()]], 5, 60);

        assert_eq!(results.len(), 2);
        let score_a = results
            .iter()
            .find(|item| item.document_id == "a")
            .unwrap()
            .score;
        let score_b = results
            .iter()
            .find(|item| item.document_id == "b")
            .unwrap()
            .score;
        assert!((score_a - (1.0 / 61.0)).abs() < 1e-6);
        assert!((score_b - (1.0 / 62.0)).abs() < 1e-6);
    }
}
