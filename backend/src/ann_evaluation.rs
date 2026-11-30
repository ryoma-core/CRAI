use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// One paired query measurement. IDs must refer to the same corpus and generation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnQueryMeasurement {
    pub query_id: String,
    pub exact_ids: Vec<String>,
    pub ann_ids: Vec<String>,
    /// Human-reviewed relevant source IDs for this query.
    #[serde(default)]
    pub relevant_ids: Vec<String>,
    /// End-to-end index search latency, excluding query embedding unless both
    /// backends explicitly include it.
    pub exact_latency_us: u64,
    pub ann_latency_us: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnBenchmarkInput {
    pub generation_id: String,
    pub k: usize,
    pub queries: Vec<AnnQueryMeasurement>,
    #[serde(default)]
    pub build_duration_ms: Option<u64>,
    #[serde(default)]
    pub resident_memory_bytes: Option<u64>,
    #[serde(default)]
    pub artifact_size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnBenchmarkReport {
    pub generation_id: String,
    pub k: usize,
    pub query_count: usize,
    pub neighbor_recall_at_k: f64,
    pub exact_retrieval_recall_at_k: Option<f64>,
    pub ann_retrieval_recall_at_k: Option<f64>,
    pub exact_mrr_at_k: Option<f64>,
    pub ann_mrr_at_k: Option<f64>,
    pub exact_ndcg_at_k: Option<f64>,
    pub ann_ndcg_at_k: Option<f64>,
    pub exact_latency_p50_us: u64,
    pub exact_latency_p95_us: u64,
    pub ann_latency_p50_us: u64,
    pub ann_latency_p95_us: u64,
    pub build_duration_ms: Option<u64>,
    pub resident_memory_bytes: Option<u64>,
    pub artifact_size_bytes: Option<u64>,
    pub measurement_status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnRebuildQueryComparison {
    pub query_id: String,
    pub shared_neighbors_at_k: usize,
    pub agreement_at_k: f64,
    pub incremental_ids: Vec<String>,
    pub full_rebuild_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnRebuildComparisonReport {
    pub generation_id: String,
    pub k: usize,
    pub query_count: usize,
    pub identical_top_k_query_count: usize,
    pub mean_neighbor_agreement_at_k: f64,
    pub incremental_report: AnnBenchmarkReport,
    pub full_rebuild_report: AnnBenchmarkReport,
    pub per_query: Vec<AnnRebuildQueryComparison>,
}

pub fn compare_rebuild_measurements(
    generation_id: &str,
    k: usize,
    incremental: Vec<AnnQueryMeasurement>,
    full_rebuild: Vec<AnnQueryMeasurement>,
) -> Result<AnnRebuildComparisonReport, String> {
    if generation_id.trim().is_empty()
        || k == 0
        || incremental.is_empty()
        || incremental.len() != full_rebuild.len()
    {
        return Err(
            "Rebuild comparison requires one generation, k > 0 and matching non-empty query sets"
                .into(),
        );
    }
    let mut per_query = Vec::with_capacity(incremental.len());
    let mut agreement_sum = 0.0;
    let mut identical = 0usize;
    for (left, right) in incremental.iter().zip(full_rebuild.iter()) {
        if left.query_id != right.query_id
            || left.exact_ids != right.exact_ids
            || left.relevant_ids != right.relevant_ids
        {
            return Err(format!(
                "Rebuild comparison query/corpus mismatch at '{}'",
                left.query_id
            ));
        }
        let left_ids = unique_prefix(&left.ann_ids, k);
        let right_ids = unique_prefix(&right.ann_ids, k);
        let left_set: HashSet<&str> = left_ids.iter().copied().collect();
        let right_set: HashSet<&str> = right_ids.iter().copied().collect();
        let shared = left_set.intersection(&right_set).count();
        let denominator = left_set.len().max(right_set.len());
        let agreement = if denominator == 0 {
            0.0
        } else {
            shared as f64 / denominator as f64
        };
        agreement_sum += agreement;
        if left_ids == right_ids {
            identical += 1;
        }
        per_query.push(AnnRebuildQueryComparison {
            query_id: left.query_id.clone(),
            shared_neighbors_at_k: shared,
            agreement_at_k: agreement,
            incremental_ids: left_ids.iter().map(|id| (*id).to_string()).collect(),
            full_rebuild_ids: right_ids.iter().map(|id| (*id).to_string()).collect(),
        });
    }
    let incremental_report = evaluate(AnnBenchmarkInput {
        generation_id: generation_id.into(),
        k,
        queries: incremental,
        build_duration_ms: None,
        resident_memory_bytes: None,
        artifact_size_bytes: None,
    })?;
    let full_rebuild_report = evaluate(AnnBenchmarkInput {
        generation_id: generation_id.into(),
        k,
        queries: full_rebuild,
        build_duration_ms: None,
        resident_memory_bytes: None,
        artifact_size_bytes: None,
    })?;
    let query_count = per_query.len();
    Ok(AnnRebuildComparisonReport {
        generation_id: generation_id.into(),
        k,
        query_count,
        identical_top_k_query_count: identical,
        mean_neighbor_agreement_at_k: agreement_sum / query_count as f64,
        incremental_report,
        full_rebuild_report,
        per_query,
    })
}

pub fn evaluate(input: AnnBenchmarkInput) -> Result<AnnBenchmarkReport, String> {
    if input.generation_id.trim().is_empty() {
        return Err("generation_id cannot be empty".into());
    }
    if input.k == 0 {
        return Err("k must be greater than zero".into());
    }
    if input.queries.is_empty() {
        return Err("at least one paired query measurement is required".into());
    }

    let mut seen_queries = HashSet::new();
    let mut neighbor_recall_sum = 0.0;
    let mut exact_recall_sum = 0.0;
    let mut ann_recall_sum = 0.0;
    let mut labeled_query_count = 0usize;
    let mut exact_mrr_sum = 0.0;
    let mut ann_mrr_sum = 0.0;
    let mut exact_ndcg_sum = 0.0;
    let mut ann_ndcg_sum = 0.0;
    let mut exact_latencies = Vec::with_capacity(input.queries.len());
    let mut ann_latencies = Vec::with_capacity(input.queries.len());

    for query in &input.queries {
        if query.query_id.trim().is_empty() || !seen_queries.insert(query.query_id.as_str()) {
            return Err(format!(
                "query_id is empty or duplicated: '{}'",
                query.query_id
            ));
        }

        if query
            .exact_ids
            .iter()
            .chain(query.ann_ids.iter())
            .chain(query.relevant_ids.iter())
            .any(|id| id.trim().is_empty())
        {
            return Err(format!(
                "query '{}' contains an empty result or relevance Chunk ID",
                query.query_id
            ));
        }

        let exact = unique_prefix(&query.exact_ids, input.k);
        let ann = unique_prefix(&query.ann_ids, input.k);
        if exact.is_empty() {
            return Err(format!(
                "Exact result set is empty for query '{}'",
                query.query_id
            ));
        }

        let exact_set: HashSet<&str> = exact.iter().copied().collect();
        let ann_set: HashSet<&str> = ann.iter().copied().collect();
        let overlap = exact_set.intersection(&ann_set).count();
        neighbor_recall_sum += overlap as f64 / exact_set.len() as f64;

        if !query.relevant_ids.is_empty() {
            let relevant: HashSet<&str> = query.relevant_ids.iter().map(String::as_str).collect();
            let exact_hits = exact_set.intersection(&relevant).count();
            let ann_hits = ann_set.intersection(&relevant).count();
            // Relevance labels are a set: duplicate annotations must not
            // inflate the denominator and artificially depress Recall@K.
            let relevant_count = relevant.len();
            if relevant_count > 0 {
                exact_recall_sum += exact_hits as f64 / relevant_count as f64;
                ann_recall_sum += ann_hits as f64 / relevant_count as f64;
            }
            exact_mrr_sum += reciprocal_rank(&exact, &relevant);
            ann_mrr_sum += reciprocal_rank(&ann, &relevant);
            let ideal_dcg = ideal_binary_dcg(relevant.len(), input.k);
            if ideal_dcg > 0.0 {
                exact_ndcg_sum += binary_dcg(&exact, &relevant) / ideal_dcg;
                ann_ndcg_sum += binary_dcg(&ann, &relevant) / ideal_dcg;
            }
            labeled_query_count += 1;
        }

        exact_latencies.push(query.exact_latency_us);
        ann_latencies.push(query.ann_latency_us);
    }

    let exact_latency_p50_us = percentile_nearest_rank(&mut exact_latencies, 50);
    let exact_latency_p95_us = percentile_nearest_rank(&mut exact_latencies, 95);
    let ann_latency_p50_us = percentile_nearest_rank(&mut ann_latencies, 50);
    let ann_latency_p95_us = percentile_nearest_rank(&mut ann_latencies, 95);

    Ok(AnnBenchmarkReport {
        generation_id: input.generation_id,
        k: input.k,
        query_count: input.queries.len(),
        neighbor_recall_at_k: neighbor_recall_sum / input.queries.len() as f64,
        exact_retrieval_recall_at_k: (labeled_query_count > 0)
            .then(|| exact_recall_sum / labeled_query_count as f64),
        ann_retrieval_recall_at_k: (labeled_query_count > 0)
            .then(|| ann_recall_sum / labeled_query_count as f64),
        exact_mrr_at_k: (labeled_query_count > 0)
            .then(|| exact_mrr_sum / labeled_query_count as f64),
        ann_mrr_at_k: (labeled_query_count > 0).then(|| ann_mrr_sum / labeled_query_count as f64),
        exact_ndcg_at_k: (labeled_query_count > 0)
            .then(|| exact_ndcg_sum / labeled_query_count as f64),
        ann_ndcg_at_k: (labeled_query_count > 0).then(|| ann_ndcg_sum / labeled_query_count as f64),
        exact_latency_p50_us,
        exact_latency_p95_us,
        ann_latency_p50_us,
        ann_latency_p95_us,
        build_duration_ms: input.build_duration_ms,
        resident_memory_bytes: input.resident_memory_bytes,
        artifact_size_bytes: input.artifact_size_bytes,
        measurement_status: "computed_from_supplied_measurements_not_live_index_execution"
            .to_string(),
    })
}

fn reciprocal_rank(ranked: &[&str], relevant: &HashSet<&str>) -> f64 {
    ranked
        .iter()
        .position(|id| relevant.contains(*id))
        .map(|index| 1.0 / (index + 1) as f64)
        .unwrap_or(0.0)
}

fn binary_dcg(ranked: &[&str], relevant: &HashSet<&str>) -> f64 {
    ranked
        .iter()
        .enumerate()
        .filter(|(_, id)| relevant.contains(**id))
        .map(|(index, _)| 1.0 / ((index + 2) as f64).log2())
        .sum()
}

fn ideal_binary_dcg(relevant_count: usize, k: usize) -> f64 {
    (0..relevant_count.min(k))
        .map(|index| 1.0 / ((index + 2) as f64).log2())
        .sum()
}

fn unique_prefix<'a>(ids: &'a [String], k: usize) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    ids.iter()
        .map(String::as_str)
        .filter(|id| seen.insert(*id))
        .take(k)
        .collect()
}

fn percentile_nearest_rank(values: &mut [u64], percentile: usize) -> u64 {
    values.sort_unstable();
    let rank = (percentile * values.len()).div_ceil(100).max(1);
    values[rank.saturating_sub(1).min(values.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(id: &str, exact: &[&str], ann: &[&str], relevant: &[&str]) -> AnnQueryMeasurement {
        AnnQueryMeasurement {
            query_id: id.into(),
            exact_ids: exact.iter().map(|s| (*s).into()).collect(),
            ann_ids: ann.iter().map(|s| (*s).into()).collect(),
            relevant_ids: relevant.iter().map(|s| (*s).into()).collect(),
            exact_latency_us: 100,
            ann_latency_us: 20,
        }
    }

    #[test]
    fn neighbor_agreement_and_relevance_recall_are_independent_metrics() {
        let report = evaluate(AnnBenchmarkInput {
            generation_id: "gen-1".into(),
            k: 2,
            queries: vec![query("q1", &["a", "b"], &["x", "y"], &["a", "b"])],
            build_duration_ms: Some(500),
            resident_memory_bytes: Some(1024),
            artifact_size_bytes: Some(2048),
        })
        .unwrap();

        assert_eq!(report.neighbor_recall_at_k, 0.0);
        assert_eq!(report.exact_retrieval_recall_at_k, Some(1.0));
        assert_eq!(report.ann_retrieval_recall_at_k, Some(0.0));
        assert_eq!(report.ann_latency_p50_us, 20);
        assert_eq!(report.build_duration_ms, Some(500));
    }

    #[test]
    fn computes_mrr_and_ndcg_from_reviewed_relevance_labels() {
        let report = evaluate(AnnBenchmarkInput {
            generation_id: "gen-1".into(),
            k: 3,
            queries: vec![query("q1", &["a", "b", "c"], &["x", "b", "a"], &["a", "b"])],
            build_duration_ms: None,
            resident_memory_bytes: None,
            artifact_size_bytes: None,
        })
        .unwrap();
        assert_eq!(report.exact_mrr_at_k, Some(1.0));
        assert_eq!(report.ann_mrr_at_k, Some(0.5));
        assert_eq!(report.exact_ndcg_at_k, Some(1.0));
        assert!(report.ann_ndcg_at_k.unwrap() < 1.0);
    }

    #[test]
    fn duplicate_relevance_labels_do_not_inflate_recall_denominator() {
        let report = evaluate(AnnBenchmarkInput {
            generation_id: "gen-1".into(),
            k: 2,
            queries: vec![query("q1", &["a", "b"], &["a"], &["a", "a", "b"])],
            build_duration_ms: None,
            resident_memory_bytes: None,
            artifact_size_bytes: None,
        })
        .unwrap();

        assert_eq!(report.exact_retrieval_recall_at_k, Some(1.0));
        assert_eq!(report.ann_retrieval_recall_at_k, Some(0.5));
    }

    #[test]
    fn duplicate_result_ids_do_not_inflate_neighbor_recall() {
        let report = evaluate(AnnBenchmarkInput {
            generation_id: "gen-1".into(),
            k: 3,
            queries: vec![query("q1", &["a", "b", "c"], &["a", "a", "b"], &[])],
            build_duration_ms: None,
            resident_memory_bytes: None,
            artifact_size_bytes: None,
        })
        .unwrap();

        assert!((report.neighbor_recall_at_k - (2.0 / 3.0)).abs() < 1e-9);
        assert_eq!(report.ann_retrieval_recall_at_k, None);
    }

    #[test]
    fn rejects_blank_chunk_ids_in_results_and_relevance_labels() {
        for (exact, ann, relevant) in [
            (vec![""], vec!["a"], vec!["a"]),
            (vec!["a"], vec![" "], vec!["a"]),
            (vec!["a"], vec!["a"], vec!["\\t"]),
        ] {
            let input = AnnBenchmarkInput {
                generation_id: "gen-1".into(),
                k: 2,
                queries: vec![query("q1", &exact, &ann, &relevant)],
                build_duration_ms: None,
                resident_memory_bytes: None,
                artifact_size_bytes: None,
            };
            assert!(evaluate(input).is_err());
        }
    }

    #[test]
    fn rejects_empty_exact_results_and_duplicate_queries() {
        let empty = AnnBenchmarkInput {
            generation_id: "gen-1".into(),
            k: 2,
            queries: vec![query("q1", &[], &["a"], &[])],
            build_duration_ms: None,
            resident_memory_bytes: None,
            artifact_size_bytes: None,
        };
        assert!(evaluate(empty).is_err());

        let duplicate = AnnBenchmarkInput {
            generation_id: "gen-1".into(),
            k: 2,
            queries: vec![
                query("q1", &["a"], &["a"], &[]),
                query("q1", &["b"], &["b"], &[]),
            ],
            build_duration_ms: None,
            resident_memory_bytes: None,
            artifact_size_bytes: None,
        };
        assert!(evaluate(duplicate).is_err());
    }

    #[test]
    fn rebuild_comparison_requires_same_generation_query_order_and_exact_corpus() {
        let left = vec![query("q1", &["a", "b"], &["a", "b"], &["a"])];
        let right = vec![query("q1", &["a", "b"], &["b", "a"], &["a"])];
        let report = compare_rebuild_measurements("gen-1", 2, left.clone(), right).unwrap();
        assert_eq!(report.identical_top_k_query_count, 0);
        assert_eq!(report.mean_neighbor_agreement_at_k, 1.0);
        assert_eq!(report.per_query[0].shared_neighbors_at_k, 2);

        let mismatched = vec![query("q1", &["x", "y"], &["a", "b"], &["a"])];
        assert!(compare_rebuild_measurements("gen-1", 2, left, mismatched).is_err());
    }

    #[test]
    fn nearest_rank_percentiles_are_deterministic() {
        let mut values = [90, 10, 50, 30, 70];
        assert_eq!(percentile_nearest_rank(&mut values, 50), 50);
        assert_eq!(percentile_nearest_rank(&mut values, 95), 90);
    }
}
