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
    pub exact_latency_p50_us: u64,
    pub exact_latency_p95_us: u64,
    pub ann_latency_p50_us: u64,
    pub ann_latency_p95_us: u64,
    pub build_duration_ms: Option<u64>,
    pub resident_memory_bytes: Option<u64>,
    pub artifact_size_bytes: Option<u64>,
    pub measurement_status: String,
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
    let mut exact_latencies = Vec::with_capacity(input.queries.len());
    let mut ann_latencies = Vec::with_capacity(input.queries.len());

    for query in &input.queries {
        if query.query_id.trim().is_empty() || !seen_queries.insert(query.query_id.as_str()) {
            return Err(format!("query_id is empty or duplicated: '{}'", query.query_id));
        }

        let exact = unique_prefix(&query.exact_ids, input.k);
        let ann = unique_prefix(&query.ann_ids, input.k);
        if exact.is_empty() {
            return Err(format!("Exact result set is empty for query '{}'", query.query_id));
        }

        let exact_set: HashSet<&str> = exact.iter().copied().collect();
        let ann_set: HashSet<&str> = ann.iter().copied().collect();
        let overlap = exact_set.intersection(&ann_set).count();
        neighbor_recall_sum += overlap as f64 / exact_set.len() as f64;

        if !query.relevant_ids.is_empty() {
            let relevant: HashSet<&str> = query.relevant_ids.iter().map(String::as_str).collect();
            let exact_hits = exact_set.intersection(&relevant).count();
            let ann_hits = ann_set.intersection(&relevant).count();
            exact_recall_sum += exact_hits as f64 / relevant.len() as f64;
            ann_recall_sum += ann_hits as f64 / relevant.len() as f64;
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
        exact_latency_p50_us,
        exact_latency_p95_us,
        ann_latency_p50_us,
        ann_latency_p95_us,
        build_duration_ms: input.build_duration_ms,
        resident_memory_bytes: input.resident_memory_bytes,
        artifact_size_bytes: input.artifact_size_bytes,
        measurement_status: "computed_from_supplied_measurements_not_live_index_execution".to_string(),
    })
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
        }).unwrap();

        assert_eq!(report.neighbor_recall_at_k, 0.0);
        assert_eq!(report.exact_retrieval_recall_at_k, Some(1.0));
        assert_eq!(report.ann_retrieval_recall_at_k, Some(0.0));
        assert_eq!(report.ann_latency_p50_us, 20);
        assert_eq!(report.build_duration_ms, Some(500));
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
        }).unwrap();

        assert!((report.neighbor_recall_at_k - (2.0 / 3.0)).abs() < 1e-9);
        assert_eq!(report.ann_retrieval_recall_at_k, None);
    }

    #[test]
    fn rejects_empty_exact_results_and_duplicate_queries() {
        let empty = AnnBenchmarkInput {
            generation_id: "gen-1".into(), k: 2,
            queries: vec![query("q1", &[], &["a"], &[])],
            build_duration_ms: None, resident_memory_bytes: None, artifact_size_bytes: None,
        };
        assert!(evaluate(empty).is_err());

        let duplicate = AnnBenchmarkInput {
            generation_id: "gen-1".into(), k: 2,
            queries: vec![query("q1", &["a"], &["a"], &[]), query("q1", &["b"], &["b"], &[])],
            build_duration_ms: None, resident_memory_bytes: None, artifact_size_bytes: None,
        };
        assert!(evaluate(duplicate).is_err());
    }

    #[test]
    fn nearest_rank_percentiles_are_deterministic() {
        let mut values = [90, 10, 50, 30, 70];
        assert_eq!(percentile_nearest_rank(&mut values, 50), 50);
        assert_eq!(percentile_nearest_rank(&mut values, 95), 90);
    }
}
