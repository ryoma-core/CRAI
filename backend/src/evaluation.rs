use crate::retriever::{RetrievedChunk, Retriever};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RetrievalMode {
    Bm25,
    VectorOnly,
    #[default]
    Hybrid,
    PlannedHybrid,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EvaluationDataset {
    pub version: String,
    pub cases: Vec<EvaluationCase>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EvaluationCase {
    pub id: String,
    pub question: String,
    pub expected_sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationMetrics {
    pub recall_at_k: f64,
    pub precision_at_k: f64,
    pub mean_reciprocal_rank: f64,
    pub ndcg_at_k: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationCaseResult {
    pub id: String,
    pub question: String,
    pub expected_sources: Vec<String>,
    pub retrieved_sources: Vec<String>,
    pub relevant_sources_found: usize,
    pub recall_at_k: f64,
    pub precision_at_k: f64,
    pub reciprocal_rank: f64,
    pub ndcg_at_k: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationReport {
    pub run_id: String,
    pub created_at_unix: u64,
    pub dataset_version: String,
    #[serde(default)]
    pub dataset_fingerprint: String,
    #[serde(default)]
    pub retrieval_mode: RetrievalMode,
    pub generation_id: Option<String>,
    pub top_k: usize,
    pub case_count: usize,
    pub metrics: EvaluationMetrics,
    pub cases: Vec<EvaluationCaseResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluationDatasetSummary {
    pub file_name: String,
    pub version: String,
    pub case_count: usize,
}

pub fn validate_dataset_file_name(file_name: &str) -> Result<(), String> {
    if file_name.trim().is_empty()
        || file_name != file_name.trim()
        || file_name.contains('/')
        || file_name.contains('\\')
        || file_name.contains("..")
        || file_name.contains(':')
        || file_name.contains('\0')
        || !file_name.to_ascii_lowercase().ends_with(".json")
        || std::path::Path::new(file_name)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(file_name)
    {
        return Err(
            "dataset_file must be a plain .json filename without path components".to_string(),
        );
    }
    Ok(())
}

pub fn save_dataset(
    directory: &std::path::Path,
    file_name: &str,
    dataset: &EvaluationDataset,
) -> Result<String, String> {
    validate_dataset_file_name(file_name)?;
    validate_dataset(dataset)?;
    let bytes = serde_json::to_vec_pretty(dataset)
        .map_err(|error| format!("Dataset could not be serialized: {error}"))?;
    if bytes.len() > 2 * 1024 * 1024 {
        return Err("Dataset file exceeds the 2 MiB size limit".to_string());
    }
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("Dataset directory could not be created: {error}"))?;
    let target = directory.join(file_name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&target)
        .map_err(|error| {
            format!(
                "Dataset file could not be created without overwriting an existing file: {error}"
            )
        })?;
    use std::io::Write;
    if let Err(error) = file.write_all(&bytes) {
        drop(file);
        let _ = std::fs::remove_file(&target);
        return Err(format!("Dataset file could not be written: {error}"));
    }
    if let Err(error) = file.sync_all() {
        drop(file);
        let _ = std::fs::remove_file(&target);
        return Err(format!("Dataset file could not be synchronized: {error}"));
    }
    Ok(hex::encode(Sha256::digest(&bytes)))
}

pub fn load_dataset(
    directory: &std::path::Path,
    file_name: &str,
) -> Result<EvaluationDataset, String> {
    validate_dataset_file_name(file_name)?;
    let root = directory
        .canonicalize()
        .map_err(|error| format!("Dataset directory is unavailable: {error}"))?;
    let candidate = root
        .join(file_name)
        .canonicalize()
        .map_err(|error| format!("Dataset file could not be opened: {error}"))?;
    if !candidate.starts_with(&root) || !candidate.is_file() {
        return Err("Dataset file is outside the configured dataset directory".to_string());
    }
    let metadata = std::fs::metadata(&candidate)
        .map_err(|error| format!("Dataset metadata could not be read: {error}"))?;
    if metadata.len() > 2 * 1024 * 1024 {
        return Err("Dataset file exceeds the 2 MiB size limit".to_string());
    }
    let bytes = std::fs::read(&candidate)
        .map_err(|error| format!("Dataset file could not be read: {error}"))?;
    let dataset: EvaluationDataset = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Dataset JSON is invalid: {error}"))?;
    validate_dataset(&dataset)?;
    Ok(dataset)
}

pub fn list_datasets(directory: &std::path::Path) -> Result<Vec<EvaluationDatasetSummary>, String> {
    if !directory.exists() {
        return Ok(Vec::new());
    }
    let root = directory
        .canonicalize()
        .map_err(|error| format!("Dataset directory could not be resolved: {error}"))?;
    let entries = std::fs::read_dir(&root)
        .map_err(|error| format!("Dataset directory could not be listed: {error}"))?;
    let mut datasets = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("Dataset entry could not be read: {error}"))?;
        let path = entry.path();
        if path
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.eq_ignore_ascii_case("json"))
            != Some(true)
        {
            continue;
        }
        let canonical = match path.canonicalize() {
            Ok(path) if path.starts_with(&root) && path.is_file() => path,
            _ => continue,
        };
        let file_name = match canonical.file_name().and_then(|name| name.to_str()) {
            Some(name) => name.to_string(),
            None => continue,
        };
        if let Ok(dataset) = load_dataset(&root, &file_name) {
            datasets.push(EvaluationDatasetSummary {
                file_name,
                version: dataset.version,
                case_count: dataset.cases.len(),
            });
        }
    }
    datasets.sort_by(|left, right| left.file_name.cmp(&right.file_name));
    Ok(datasets)
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluationReportSummary {
    pub file_name: String,
    pub run_id: String,
    pub created_at_unix: u64,
    pub dataset_version: String,
    pub dataset_fingerprint: String,
    pub retrieval_mode: RetrievalMode,
    pub generation_id: Option<String>,
    pub top_k: usize,
    pub case_count: usize,
    pub metrics: EvaluationMetrics,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluationMetricDelta {
    pub baseline: f64,
    pub candidate: f64,
    pub delta: f64,
    pub regressed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluationComparison {
    pub baseline_run_id: String,
    pub candidate_run_id: String,
    pub baseline_mode: RetrievalMode,
    pub candidate_mode: RetrievalMode,
    pub dataset_version: String,
    pub top_k: usize,
    pub metrics: EvaluationComparisonMetrics,
    pub regression_detected: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct EvaluationComparisonMetrics {
    pub recall_at_k: EvaluationMetricDelta,
    pub precision_at_k: EvaluationMetricDelta,
    pub mean_reciprocal_rank: EvaluationMetricDelta,
    pub ndcg_at_k: EvaluationMetricDelta,
}

fn metric_delta(baseline: f64, candidate: f64) -> EvaluationMetricDelta {
    let delta = candidate - baseline;
    EvaluationMetricDelta {
        baseline,
        candidate,
        delta,
        regressed: delta < -f64::EPSILON,
    }
}

pub fn compare_reports(
    baseline: &EvaluationReport,
    candidate: &EvaluationReport,
) -> Result<EvaluationComparison, String> {
    if baseline.dataset_version != candidate.dataset_version {
        return Err("Cannot compare reports from different dataset versions".to_string());
    }
    if baseline.top_k != candidate.top_k {
        return Err("Cannot compare reports with different top_k values".to_string());
    }
    if baseline.case_count != candidate.case_count {
        return Err("Cannot compare reports with different case counts".to_string());
    }
    if baseline.dataset_fingerprint.trim().is_empty()
        || candidate.dataset_fingerprint.trim().is_empty()
    {
        return Err("Cannot compare reports without dataset content fingerprints".to_string());
    }
    if baseline.dataset_fingerprint != candidate.dataset_fingerprint {
        return Err("Cannot compare reports from different dataset contents".to_string());
    }
    if baseline.generation_id != candidate.generation_id {
        return Err("Cannot compare reports from different Knowledge generations".to_string());
    }

    let metrics = EvaluationComparisonMetrics {
        recall_at_k: metric_delta(baseline.metrics.recall_at_k, candidate.metrics.recall_at_k),
        precision_at_k: metric_delta(
            baseline.metrics.precision_at_k,
            candidate.metrics.precision_at_k,
        ),
        mean_reciprocal_rank: metric_delta(
            baseline.metrics.mean_reciprocal_rank,
            candidate.metrics.mean_reciprocal_rank,
        ),
        ndcg_at_k: metric_delta(baseline.metrics.ndcg_at_k, candidate.metrics.ndcg_at_k),
    };
    let regression_detected = metrics.recall_at_k.regressed
        || metrics.precision_at_k.regressed
        || metrics.mean_reciprocal_rank.regressed
        || metrics.ndcg_at_k.regressed;

    Ok(EvaluationComparison {
        baseline_run_id: baseline.run_id.clone(),
        candidate_run_id: candidate.run_id.clone(),
        baseline_mode: baseline.retrieval_mode,
        candidate_mode: candidate.retrieval_mode,
        dataset_version: baseline.dataset_version.clone(),
        top_k: baseline.top_k,
        metrics,
        regression_detected,
    })
}

pub fn list_reports(directory: &std::path::Path) -> Result<Vec<EvaluationReportSummary>, String> {
    if !directory.exists() {
        return Ok(Vec::new());
    }
    let root = directory
        .canonicalize()
        .map_err(|error| format!("Report directory could not be resolved: {error}"))?;
    let entries = std::fs::read_dir(&root)
        .map_err(|error| format!("Report directory could not be listed: {error}"))?;
    let mut reports = Vec::new();

    for entry in entries {
        let entry = entry.map_err(|error| format!("Report entry could not be read: {error}"))?;
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let canonical = match path.canonicalize() {
            Ok(path) if path.starts_with(&root) && path.is_file() => path,
            _ => continue,
        };
        let metadata = std::fs::metadata(&canonical)
            .map_err(|error| format!("Report metadata could not be read: {error}"))?;
        if metadata.len() > 5 * 1024 * 1024 {
            continue;
        }
        let bytes = std::fs::read(&canonical)
            .map_err(|error| format!("Report could not be read: {error}"))?;
        let report: EvaluationReport = match serde_json::from_slice(&bytes) {
            Ok(report) => report,
            Err(_) => continue,
        };
        reports.push(EvaluationReportSummary {
            file_name: canonical
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default()
                .to_string(),
            run_id: report.run_id,
            created_at_unix: report.created_at_unix,
            dataset_version: report.dataset_version,
            dataset_fingerprint: report.dataset_fingerprint,
            retrieval_mode: report.retrieval_mode,
            generation_id: report.generation_id,
            top_k: report.top_k,
            case_count: report.case_count,
            metrics: report.metrics,
        });
    }

    reports.sort_by(|left, right| right.created_at_unix.cmp(&left.created_at_unix));
    Ok(reports)
}

pub fn load_report(
    directory: &std::path::Path,
    file_name: &str,
) -> Result<EvaluationReport, String> {
    validate_dataset_file_name(file_name)?;
    let root = directory
        .canonicalize()
        .map_err(|error| format!("Report directory is unavailable: {error}"))?;
    let candidate = root
        .join(file_name)
        .canonicalize()
        .map_err(|error| format!("Report file could not be opened: {error}"))?;
    if !candidate.starts_with(&root) || !candidate.is_file() {
        return Err("Report file is outside the configured report directory".to_string());
    }
    let metadata = std::fs::metadata(&candidate)
        .map_err(|error| format!("Report metadata could not be read: {error}"))?;
    if metadata.len() > 5 * 1024 * 1024 {
        return Err("Report file exceeds the 5 MiB size limit".to_string());
    }
    let bytes = std::fs::read(&candidate)
        .map_err(|error| format!("Report file could not be read: {error}"))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("Report JSON is invalid: {error}"))
}

pub async fn run(
    retriever: &Retriever,
    dataset: EvaluationDataset,
    top_k: usize,
    retrieval_mode: RetrievalMode,
) -> Result<EvaluationReport, String> {
    validate_dataset(&dataset)?;

    if top_k == 0 || top_k > 100 {
        return Err("top_k must be between 1 and 100".to_string());
    }

    let dataset_bytes = serde_json::to_vec(&dataset)
        .map_err(|error| format!("Evaluation dataset could not be fingerprinted: {error}"))?;
    let dataset_fingerprint = hex::encode(Sha256::digest(&dataset_bytes));

    let generation_id = retriever
        .source_path()
        .and_then(|path| path.parent())
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::to_string);

    let mut cases = Vec::with_capacity(dataset.cases.len());

    for case in dataset.cases {
        let candidate_k = top_k.saturating_mul(10).max(top_k);
        let candidates = match retrieval_mode {
            RetrievalMode::Bm25 => retriever.search(&case.question, candidate_k),
            RetrievalMode::VectorOnly => {
                if !retriever.vector_index_usable() {
                    return Err(
                        "Vector-only evaluation requires a model-compatible ready ANN index"
                            .to_string(),
                    );
                }
                retriever
                    .search_vector_only(&case.question, candidate_k)
                    .await?
            }
            RetrievalMode::Hybrid => retriever.search_hybrid(&case.question, candidate_k).await,
            RetrievalMode::PlannedHybrid => {
                let plan = crate::query_planner::QueryPlan::from_question(&case.question);
                retriever
                    .search_hybrid_queries(&plan.queries, candidate_k)
                    .await
            }
        };
        let retrieved_sources = unique_sources(&candidates, top_k);
        cases.push(evaluate_case(case, retrieved_sources, top_k));
    }

    let count = cases.len() as f64;
    let metrics = EvaluationMetrics {
        recall_at_k: cases.iter().map(|case| case.recall_at_k).sum::<f64>() / count,
        precision_at_k: cases.iter().map(|case| case.precision_at_k).sum::<f64>() / count,
        mean_reciprocal_rank: cases.iter().map(|case| case.reciprocal_rank).sum::<f64>() / count,
        ndcg_at_k: cases.iter().map(|case| case.ndcg_at_k).sum::<f64>() / count,
    };

    let created_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
        .as_secs();

    Ok(EvaluationReport {
        run_id: Uuid::new_v4().to_string(),
        created_at_unix,
        dataset_version: dataset.version,
        dataset_fingerprint,
        retrieval_mode,
        generation_id,
        top_k,
        case_count: cases.len(),
        metrics,
        cases,
    })
}

pub fn validate_dataset(dataset: &EvaluationDataset) -> Result<(), String> {
    if dataset.version.trim().is_empty() {
        return Err("dataset version must not be empty".to_string());
    }

    if dataset.cases.is_empty() || dataset.cases.len() > 1000 {
        return Err("dataset must contain between 1 and 1000 cases".to_string());
    }

    let mut ids = HashSet::new();

    for case in &dataset.cases {
        if case.id.trim().is_empty() {
            return Err("case id must not be empty".to_string());
        }
        if !ids.insert(case.id.as_str()) {
            return Err(format!("duplicate evaluation case id: {}", case.id));
        }
        if case.question.trim().is_empty() {
            return Err(format!("case {} has an empty question", case.id));
        }
        if case.expected_sources.is_empty() {
            return Err(format!(
                "case {} must contain at least one expected source",
                case.id
            ));
        }
        if case
            .expected_sources
            .iter()
            .any(|source| source.trim().is_empty())
        {
            return Err(format!(
                "case {} contains an empty expected source",
                case.id
            ));
        }
    }

    Ok(())
}

fn unique_sources(chunks: &[RetrievedChunk], top_k: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut sources = Vec::new();

    for chunk in chunks {
        let normalized = normalize_source(&chunk.source_path);
        if !normalized.is_empty() && seen.insert(normalized) {
            sources.push(chunk.source_path.clone());
            if sources.len() == top_k {
                break;
            }
        }
    }

    sources
}

fn evaluate_case(
    case: EvaluationCase,
    retrieved_sources: Vec<String>,
    top_k: usize,
) -> EvaluationCaseResult {
    let expected: HashSet<String> = case
        .expected_sources
        .iter()
        .map(|source| normalize_source(source))
        .collect();
    let retrieved: Vec<String> = retrieved_sources
        .iter()
        .map(|source| normalize_source(source))
        .collect();

    let mut relevant_sources_found = 0usize;
    let mut reciprocal_rank = 0.0;
    let mut dcg = 0.0;

    for (index, source) in retrieved.iter().enumerate() {
        if expected.contains(source) {
            relevant_sources_found += 1;
            let rank = index + 1;
            if reciprocal_rank == 0.0 {
                reciprocal_rank = 1.0 / rank as f64;
            }
            dcg += 1.0 / ((rank + 1) as f64).log2();
        }
    }

    let recall_at_k = relevant_sources_found as f64 / expected.len() as f64;
    // Precision@K is normalized by the requested K slots, matching the
    // benchmark definition documented for CRAI retrieval reports.
    let precision_at_k = relevant_sources_found as f64 / top_k as f64;
    let ideal_relevant = expected.len().min(top_k);
    let idcg: f64 = (0..ideal_relevant)
        .map(|index| 1.0 / ((index + 2) as f64).log2())
        .sum();
    let ndcg_at_k = if idcg > 0.0 { dcg / idcg } else { 0.0 };

    EvaluationCaseResult {
        id: case.id,
        question: case.question,
        expected_sources: case.expected_sources,
        retrieved_sources,
        relevant_sources_found,
        recall_at_k,
        precision_at_k,
        reciprocal_rank,
        ndcg_at_k,
    }
}

fn normalize_source(source: &str) -> String {
    let normalized = source.replace('\\', "/").trim_matches('/').to_lowercase();

    // Knowledge chunk records may store absolute Windows paths (including the
    // extended-length \\?\\ prefix), while committed datasets should remain
    // portable and use paths relative to Knowledge/Sources.
    const SOURCES_MARKER: &str = "/knowledge/sources/";
    if let Some(index) = normalized.find(SOURCES_MARKER) {
        return normalized[index + SOURCES_MARKER.len()..].to_string();
    }

    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixtureEmbeddingProvider;

    impl crate::embedding::EmbeddingProvider for FixtureEmbeddingProvider {
        fn model_id(&self) -> &str {
            "evaluation-test-model"
        }

        fn embed<'a>(
            &'a self,
            texts: &'a [String],
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>,
        > {
            Box::pin(async move { Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect()) })
        }
    }

    fn case(expected_sources: &[&str]) -> EvaluationCase {
        EvaluationCase {
            id: "case-1".to_string(),
            question: "sample question".to_string(),
            expected_sources: expected_sources
                .iter()
                .map(|value| value.to_string())
                .collect(),
        }
    }

    #[test]
    fn retrieval_mode_deserializes_supported_modes_and_defaults_to_hybrid() {
        assert_eq!(
            serde_json::from_str::<RetrievalMode>(r#""bm25""#).unwrap(),
            RetrievalMode::Bm25
        );
        assert_eq!(
            serde_json::from_str::<RetrievalMode>(r#""hybrid""#).unwrap(),
            RetrievalMode::Hybrid
        );
        assert_eq!(
            serde_json::from_str::<RetrievalMode>(r#""vector_only""#).unwrap(),
            RetrievalMode::VectorOnly
        );
        assert_eq!(RetrievalMode::default(), RetrievalMode::Hybrid);
        assert!(serde_json::from_str::<RetrievalMode>(r#""unknown""#).is_err());
    }

    #[tokio::test]
    async fn four_retrieval_modes_use_the_same_operator_dataset_and_generation() {
        use crate::embedding::{EmbeddingRecord, EmbeddingStore};
        use std::sync::Arc;

        let root = std::env::temp_dir().join(format!("crai-four-mode-eval-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");
        std::fs::write(&chunks_path, concat!(
            r#"{"chunk_id":"alpha","document_id":"doc-a","source_path":"docs/alpha.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"alpha authentication evidence"}"#, "\n",
            r#"{"chunk_id":"beta","document_id":"doc-b","source_path":"docs/beta.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"beta network evidence"}"#, "\n"
        )).unwrap();

        let mut store = EmbeddingStore::new("evaluation-test-model").unwrap();
        store
            .upsert([
                EmbeddingRecord {
                    chunk_id: "alpha".into(),
                    model_id: "evaluation-test-model".into(),
                    dimensions: 2,
                    embedding: vec![0.0, 1.0],
                },
                EmbeddingRecord {
                    chunk_id: "beta".into(),
                    model_id: "evaluation-test-model".into(),
                    dimensions: 2,
                    embedding: vec![1.0, 0.0],
                },
            ])
            .unwrap();
        store.save(&embeddings_path).unwrap();
        crate::ann_hnsw::build_artifact(
            &embeddings_path,
            &root.join("ANNArtifacts"),
            "chunks",
            "evaluation-test-model",
        )
        .expect("build explicit evaluation ANN artifact");

        let retriever = Retriever::load_generation_with_ann_policy(
            &chunks_path,
            &embeddings_path,
            Some(Arc::new(FixtureEmbeddingProvider)),
            true,
        )
        .unwrap();
        let dataset = EvaluationDataset {
            version: "operator-relevance-fixture-v1".into(),
            cases: vec![EvaluationCase {
                id: "alpha-case".into(),
                question: "alpha authentication".into(),
                expected_sources: vec!["docs/alpha.md".into()],
            }],
        };

        let modes = [
            RetrievalMode::Bm25,
            RetrievalMode::VectorOnly,
            RetrievalMode::Hybrid,
            RetrievalMode::PlannedHybrid,
        ];
        let mut reports = Vec::new();
        for mode in modes {
            reports.push(run(&retriever, dataset.clone(), 1, mode).await.unwrap());
        }

        let fingerprint = &reports[0].dataset_fingerprint;
        for (report, expected_mode) in reports.iter().zip(modes) {
            assert_eq!(report.retrieval_mode, expected_mode);
            assert_eq!(&report.dataset_fingerprint, fingerprint);
            assert_eq!(report.dataset_version, "operator-relevance-fixture-v1");
            assert_eq!(
                report.generation_id.as_deref(),
                chunks_path
                    .parent()
                    .and_then(|path| path.file_name())
                    .and_then(|name| name.to_str())
            );
            assert_eq!(report.case_count, 1);
        }

        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn metrics_are_calculated_for_ranked_document_sources() {
        let result = evaluate_case(
            case(&["docs/a.md", "docs/b.md"]),
            vec![
                "docs/a.md".to_string(),
                "docs/unrelated.md".to_string(),
                "docs/b.md".to_string(),
            ],
            3,
        );

        assert!((result.recall_at_k - 1.0).abs() < f64::EPSILON);
        assert!((result.precision_at_k - (2.0 / 3.0)).abs() < f64::EPSILON);
        assert!((result.reciprocal_rank - 1.0).abs() < f64::EPSILON);
        assert!(result.ndcg_at_k > 0.0 && result.ndcg_at_k <= 1.0);
    }

    #[test]
    fn source_comparison_is_case_and_separator_insensitive() {
        let result = evaluate_case(
            case(&["Windows/Security/LSASS.md"]),
            vec!["windows\\security\\lsass.md".to_string()],
            5,
        );

        assert!((result.recall_at_k - 1.0).abs() < f64::EPSILON);
        assert!((result.precision_at_k - 0.2).abs() < f64::EPSILON);
    }

    #[test]
    fn absolute_knowledge_source_paths_match_portable_dataset_paths() {
        let result = evaluate_case(
            case(&["Windows/Win32/win32-docs/desktop-src/AD/searching-global-catalog-contents.md"]),
            vec![r"\\?\D:\RYOMA-AI\Knowledge\Sources\Windows\Win32\win32-docs\desktop-src\AD\searching-global-catalog-contents.md".to_string()],
            5,
        );

        assert_eq!(result.relevant_sources_found, 1);
        assert!((result.recall_at_k - 1.0).abs() < f64::EPSILON);
        assert!((result.precision_at_k - 0.2).abs() < f64::EPSILON);
    }

    #[test]
    fn missing_relevant_sources_produce_zero_metrics() {
        let result = evaluate_case(
            case(&["docs/expected.md"]),
            vec!["docs/other.md".to_string()],
            5,
        );

        assert_eq!(result.recall_at_k, 0.0);
        assert_eq!(result.precision_at_k, 0.0);
        assert_eq!(result.reciprocal_rank, 0.0);
        assert_eq!(result.ndcg_at_k, 0.0);
    }

    fn sample_report(run_id: &str, recall: f64) -> EvaluationReport {
        EvaluationReport {
            run_id: run_id.to_string(),
            created_at_unix: 1,
            dataset_version: "1.0".to_string(),
            dataset_fingerprint: "dataset-hash".to_string(),
            retrieval_mode: RetrievalMode::Hybrid,
            generation_id: Some("generation".to_string()),
            top_k: 5,
            case_count: 2,
            metrics: EvaluationMetrics {
                recall_at_k: recall,
                precision_at_k: 0.5,
                mean_reciprocal_rank: 0.7,
                ndcg_at_k: 0.6,
            },
            cases: Vec::new(),
        }
    }

    #[test]
    fn report_comparison_detects_metric_regression() {
        let baseline = sample_report("baseline", 0.9);
        let candidate = sample_report("candidate", 0.8);
        let mut candidate = candidate;
        candidate.retrieval_mode = RetrievalMode::Bm25;
        let comparison = compare_reports(&baseline, &candidate).unwrap();

        assert_eq!(comparison.baseline_mode, RetrievalMode::Hybrid);
        assert_eq!(comparison.candidate_mode, RetrievalMode::Bm25);
        assert!(comparison.regression_detected);
        assert!(comparison.metrics.recall_at_k.regressed);
        assert!((comparison.metrics.recall_at_k.delta + 0.1).abs() < 1e-9);
    }

    #[test]
    fn report_comparison_rejects_different_dataset_versions() {
        let baseline = sample_report("baseline", 0.9);
        let mut candidate = sample_report("candidate", 0.8);
        candidate.dataset_version = "2.0".to_string();

        assert!(compare_reports(&baseline, &candidate).is_err());
    }

    #[test]
    fn report_comparison_rejects_different_dataset_contents_with_same_version() {
        let baseline = sample_report("baseline", 0.9);
        let mut candidate = sample_report("candidate", 0.8);
        candidate.dataset_fingerprint = "different-dataset-hash".to_string();

        assert!(compare_reports(&baseline, &candidate)
            .unwrap_err()
            .contains("different dataset contents"));
    }

    #[test]
    fn report_comparison_rejects_legacy_reports_without_dataset_fingerprints() {
        let mut baseline = sample_report("baseline", 0.9);
        let mut candidate = sample_report("candidate", 0.8);
        baseline.dataset_fingerprint.clear();
        candidate.dataset_fingerprint.clear();

        assert!(compare_reports(&baseline, &candidate)
            .unwrap_err()
            .contains("without dataset content fingerprints"));
    }

    #[test]
    fn report_comparison_rejects_different_knowledge_generations() {
        let baseline = sample_report("baseline", 0.9);
        let mut candidate = sample_report("candidate", 0.8);
        candidate.generation_id = Some("another-generation".to_string());

        assert!(compare_reports(&baseline, &candidate)
            .unwrap_err()
            .contains("different Knowledge generations"));
    }

    #[test]
    fn save_dataset_creates_immutable_golden_fixture_and_fingerprint() {
        let directory = std::env::temp_dir().join(format!("crai-eval-{}", Uuid::new_v4()));
        let dataset = EvaluationDataset {
            version: "golden-v1".to_string(),
            cases: vec![EvaluationCase {
                id: "kerberos-001".to_string(),
                question: "Kerberos KDC ticket flow".to_string(),
                expected_sources: vec!["Windows/Security/kerberos.md".to_string()],
            }],
        };
        let fingerprint = save_dataset(&directory, "golden-v1.json", &dataset).unwrap();
        assert_eq!(fingerprint.len(), 64);
        assert!(load_dataset(&directory, "golden-v1.json").is_ok());
        assert!(save_dataset(&directory, "golden-v1.json", &dataset).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn dataset_file_name_rejects_traversal_and_non_json_paths() {
        for name in [
            "../secret.json",
            "..\\\\secret.json",
            "folder/data.json",
            "C:secret.json",
            "dataset.txt",
            "",
        ] {
            assert!(
                validate_dataset_file_name(name).is_err(),
                "accepted {name:?}"
            );
        }
        assert!(validate_dataset_file_name("golden-v1.json").is_ok());
    }

    #[test]
    fn dataset_validation_rejects_duplicate_ids() {
        let dataset = EvaluationDataset {
            version: "1".to_string(),
            cases: vec![case(&["a.md"]), case(&["b.md"])],
        };
        let mut duplicate = dataset.clone();
        duplicate.cases[1].id = duplicate.cases[0].id.clone();

        assert!(validate_dataset(&duplicate).is_err());
    }
}
