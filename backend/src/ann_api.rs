use crate::{
    ann_dataset::{AnnQuerySet, AnnQuerySetExpectation},
    ann_hnsw, AppState,
};
use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

// ANN graph construction is memory-intensive. Serialize build requests within
// one backend process so concurrent API calls cannot multiply peak RAM usage.
static ANN_BUILD_MUTEX: Mutex<()> = Mutex::new(());

type ApiError = (StatusCode, Json<Value>);
type ApiResult = Result<Json<Value>, ApiError>;

fn error(status: StatusCode, message: impl ToString) -> ApiError {
    (status, Json(json!({"error": message.to_string()})))
}

fn active_generation(root: &Path) -> Result<(String, PathBuf, PathBuf), String> {
    let pointer = root.join("State").join("active-generation.txt");
    let generation = fs::read_to_string(&pointer)
        .map_err(|e| format!("Active Generation pointer unavailable: {e}"))?;
    let generation = generation.trim();
    if generation.is_empty()
        || generation.contains('/')
        || generation.contains('\\')
        || generation.contains("..")
    {
        return Err("Active Generation ID is invalid".into());
    }
    let dir = root.join("Generations").join(generation);
    let chunks = dir.join("chunks.jsonl");
    let embeddings = dir.join("embeddings.jsonl");
    if !chunks.is_file() || !embeddings.is_file() {
        return Err("Active Generation is missing chunks.jsonl or embeddings.jsonl".into());
    }
    Ok((generation.to_string(), chunks, embeddings))
}

fn count_chunk_records(path: &Path) -> Result<usize, String> {
    let file = fs::File::open(path).map_err(|e| format!("Chunk source open failed: {e}"))?;
    let reader = std::io::BufReader::new(file);
    let mut count = 0usize;
    for (index, line) in std::io::BufRead::lines(reader).enumerate() {
        let line =
            line.map_err(|e| format!("Chunk source read failed at line {}: {e}", index + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(&line)
            .map_err(|e| format!("Invalid Chunk JSON at line {}: {e}", index + 1))?;
        if value
            .get("chunk_id")
            .and_then(Value::as_str)
            .is_none_or(|id| id.trim().is_empty())
        {
            return Err(format!("Chunk ID missing at line {}", index + 1));
        }
        count = count.saturating_add(1);
    }
    Ok(count)
}

fn available_chunk_ids(path: &Path) -> Result<HashSet<String>, String> {
    let file = fs::File::open(path).map_err(|e| format!("Chunk source open failed: {e}"))?;
    let reader = std::io::BufReader::new(file);
    let mut ids = HashSet::new();
    for (index, line) in std::io::BufRead::lines(reader).enumerate() {
        let line =
            line.map_err(|e| format!("Chunk source read failed at line {}: {e}", index + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(&line)
            .map_err(|e| format!("Invalid Chunk JSON at line {}: {e}", index + 1))?;
        let id = value
            .get("chunk_id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("Chunk ID missing at line {}", index + 1))?;
        let normalized_id = id.trim().to_string();
        if normalized_id.is_empty() || !ids.insert(normalized_id) {
            return Err(format!(
                "Empty or duplicate Chunk ID after whitespace normalization at line {}",
                index + 1
            ));
        }
    }
    Ok(ids)
}

fn evaluation_dir(root: &Path) -> PathBuf {
    root.parent()
        .unwrap_or(root)
        .join("Evaluations")
        .join("ANN")
}

fn atomic_new_json(path: &Path, value: &impl serde::Serialize) -> Result<(), String> {
    let parent = path.parent().ok_or("Artifact path has no parent")?;
    fs::create_dir_all(parent).map_err(|e| format!("Create artifact directory: {e}"))?;
    let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let bytes =
            serde_json::to_vec_pretty(value).map_err(|e| format!("Serialize artifact: {e}"))?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| format!("Create temporary artifact: {e}"))?;
        file.write_all(&bytes)
            .map_err(|e| format!("Write temporary artifact: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Sync temporary artifact: {e}"))?;
        fs::hard_link(&temp, path).map_err(|e| format!("Publish immutable artifact: {e}"))?;
        fs::remove_file(&temp).map_err(|e| format!("Remove temporary artifact: {e}"))?;
        Ok::<(), String>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn latest_generation_artifact(root: &Path, generation_id: &str) -> Result<PathBuf, String> {
    let artifacts = root.join("ANNArtifacts");
    let mut candidates = fs::read_dir(&artifacts)
        .map_err(|e| format!("ANN artifact directory unavailable: {e}"))?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.path())
        .filter(|path| path.join("manifest.json").is_file())
        .filter(|path| {
            fs::read(path.join("manifest.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|manifest| {
                    manifest
                        .get("generation_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .as_deref()
                == Some(generation_id)
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
    candidates
        .pop()
        .ok_or_else(|| "No HNSW artifact exists for the active Generation. Build one first.".into())
}

fn latest_incremental_generation_artifact(
    root: &Path,
    generation_id: &str,
) -> Result<PathBuf, String> {
    let artifacts = root.join("ANNArtifacts");
    let mut candidates = fs::read_dir(&artifacts)
        .map_err(|e| format!("ANN artifact directory unavailable: {e}"))?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.path())
        .filter(|path| path.join("manifest.json").is_file())
        .filter(|path| {
            fs::read(path.join("manifest.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|manifest| {
                    manifest.get("generation_id").and_then(Value::as_str) == Some(generation_id)
                        && manifest
                            .pointer("/parameters/incremental_parent_generation")
                            .and_then(Value::as_str)
                            .is_some()
                })
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|path| {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
    });
    candidates
        .pop()
        .ok_or_else(|| "No Incremental HNSW artifact exists for the active Generation".into())
}

fn query_set_expectation<'a>(
    generation: &'a str,
    model: &'a str,
    dimensions: usize,
    ids: &'a HashSet<String>,
) -> AnnQuerySetExpectation<'a> {
    AnnQuerySetExpectation {
        generation_id: generation,
        embedding_model_id: model,
        dimensions,
        available_chunk_ids: ids,
    }
}

pub async fn elasticsearch_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let Some(provider) = state.embedding_provider.as_ref() else {
        return Json(
            json!({"configured":false,"ready":false,"reason":"embedding_provider_unconfigured"}),
        );
    };
    match crate::elasticsearch_vector::ElasticsearchVectorStore::from_env() {
        Ok(Some(store)) => {
            let alias_available = store.alias_available(provider.model_id()).await;
            Json(json!({
                "configured":true,
                "ready":true,
                "alias_available":alias_available,
                "generation_id":active_generation(&state.knowledge_root).ok().map(|value| value.0),
                "model_id":provider.model_id(),
                "index_prefix":std::env::var("CRAI_ELASTICSEARCH_VECTOR_INDEX_PREFIX").unwrap_or_else(|_| "crai-knowledge-v1".into()),
                "build_policy":"explicit_endpoint_only",
                "default_retrieval_unchanged":true
            }))
        }
        Ok(None) => {
            Json(json!({"configured":false,"ready":false,"reason":"CRAI_ELASTICSEARCH_URL_unset"}))
        }
        Err(error) => Json(json!({"configured":false,"ready":false,"error":error})),
    }
}

/// Explicitly streams the active Generation's embedding JSONL into a new
/// immutable Elasticsearch dense_vector index. Existing aliases are switched
/// only after bulk indexing and exact document-count validation succeed.
pub async fn build_elasticsearch_vectors(State(state): State<Arc<AppState>>) -> ApiResult {
    let provider = state.embedding_provider.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Embedding provider is not configured",
        )
    })?;
    let (generation, chunks, embeddings) =
        active_generation(&state.knowledge_root).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let model = provider.model_id().to_owned();
    let (embedding_count, _dimensions, _source_hash) =
        ann_hnsw::inspect_source(&embeddings, &model)
            .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let chunk_count = count_chunk_records(&chunks).map_err(|e| error(StatusCode::CONFLICT, e))?;
    if embedding_count != chunk_count {
        return Err(error(StatusCode::CONFLICT, format!(
            "Embedding/Chunk count mismatch: {embedding_count} vectors vs {chunk_count} chunks; vector index was not built"
        )));
    }
    let store = crate::elasticsearch_vector::ElasticsearchVectorStore::from_env()
        .map_err(|e| error(StatusCode::BAD_REQUEST, e))?
        .ok_or_else(|| {
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "CRAI_ELASTICSEARCH_URL is not configured",
            )
        })?;
    let report = store
        .build_generation(&embeddings, &generation, &model)
        .await
        .map_err(|e| error(StatusCode::BAD_GATEWAY, e))?;
    Ok(Json(json!({
        "success":true,
        "report":report,
        "default_retrieval_unchanged":true,
        "note":"The generation-scoped vector index was validated and published. Existing HNSW and BM25 artifacts were not modified."
    })))
}

pub async fn status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let provider = state.embedding_provider.as_ref();
    let active = active_generation(&state.knowledge_root);
    let (generation_id, chunks_path, embeddings_path) = match active {
        Ok(value) => value,
        Err(error) => {
            return Json(
                json!({"ready":false,"error":error,"provider_configured":provider.is_some()}),
            )
        }
    };
    let Some(provider) = provider else {
        return Json(
            json!({"ready":false,"generation_id":generation_id,"error":"Embedding provider is not configured","ann_opt_in":true,"ann_enabled":false}),
        );
    };
    let ann_enabled = std::env::var("CRAI_KNOWLEDGE_ANN_ENABLED")
        .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE"));
    // A status poll reads filesystem metadata only; corpus and payload hashing
    // are not part of ANN readiness or artifact loading.
    let chunk_bytes = fs::metadata(&chunks_path).map(|m| m.len()).unwrap_or(0);
    let embedding_bytes = fs::metadata(&embeddings_path).map(|m| m.len()).unwrap_or(0);
    let artifact_count = fs::read_dir(state.knowledge_root.join("ANNArtifacts"))
        .ok()
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().join("manifest.json").is_file())
                .count()
        })
        .unwrap_or(0);
    let active_artifact_available =
        latest_generation_artifact(&state.knowledge_root, &generation_id).is_ok();
    Json(json!({
        "ready":true,"generation_id":generation_id,"embedding_model_id":provider.model_id(),
        "chunk_source_bytes":chunk_bytes,"embedding_source_bytes":embedding_bytes,
        "artifact_count":artifact_count,"active_artifact_available":active_artifact_available,
        "default_retrieval":if ann_enabled {"hybrid_if_prebuilt_artifact_valid_else_bm25"} else {"bm25"},
        "ann_is_opt_in":true,"ann_enabled":ann_enabled,
        "ann_build_policy":"explicit_endpoint_only_no_automatic_build_during_retriever_load",
        "status_scope":"filesystem_presence_and_generation_metadata_only"
    }))
}

pub async fn bootstrap_query_set(State(state): State<Arc<AppState>>) -> ApiResult {
    let provider = state.embedding_provider.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Embedding provider is not configured",
        )
    })?;
    let (generation, chunks, embeddings) =
        active_generation(&state.knowledge_root).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let (count, dimensions, _) = ann_hnsw::inspect_source(&embeddings, provider.model_id())
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let ids = available_chunk_ids(&chunks).map_err(|e| error(StatusCode::CONFLICT, e))?;
    if count != ids.len() {
        return Err(error(
            StatusCode::CONFLICT,
            format!(
                "Embedding/Chunk count mismatch: {count} embeddings vs {} chunks",
                ids.len()
            ),
        ));
    }
    let dataset = AnnQuerySet::bootstrap_synthetic(
        generation.clone(),
        provider.model_id().to_string(),
        dimensions,
        10,
    );
    let expected = query_set_expectation(&generation, provider.model_id(), dimensions, &ids);
    let validation = dataset
        .validate(&expected)
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let dataset_id = dataset.dataset_id.clone();
    let query_ids = dataset
        .cases
        .iter()
        .map(|case| case.query_id.clone())
        .collect::<Vec<_>>();
    let path = evaluation_dir(&state.knowledge_root)
        .join("QuerySets")
        .join(format!("{dataset_id}.json"));
    dataset
        .write_new_atomic(&path, &expected)
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        json!({"success":true,"dataset_id":dataset_id,"path":path.to_string_lossy(),"validation":validation,"query_ids":query_ids,"note":"All starter queries are synthetic and unreviewed; they measure Exact/ANN agreement only, not relevance."}),
    ))
}

fn write_embedding_suffix(
    source: &Path,
    destination: &Path,
    skip_records: usize,
) -> Result<(), String> {
    use std::io::{BufRead, BufReader};
    let input = fs::File::open(source).map_err(|e| format!("Open current embeddings: {e}"))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| format!("Create incremental delta file: {e}"))?;
    let mut seen = 0usize;
    for (index, line) in BufReader::new(input).lines().enumerate() {
        let line = line.map_err(|e| format!("Read embedding line {}: {e}", index + 1))?;
        if line.trim().is_empty() {
            continue;
        }
        if seen >= skip_records {
            output
                .write_all(line.as_bytes())
                .and_then(|_| output.write_all(b"\\n"))
                .map_err(|e| format!("Write incremental delta line {}: {e}", index + 1))?;
        }
        seen += 1;
    }
    if seen <= skip_records {
        return Err(format!(
            "Incremental base has {skip_records} vectors but current source has only {seen}"
        ));
    }
    output
        .sync_all()
        .map_err(|e| format!("Sync incremental delta file: {e}"))?;
    Ok(())
}

pub async fn build_incremental_artifact(State(state): State<Arc<AppState>>) -> ApiResult {
    let provider = state.embedding_provider.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Embedding provider is not configured",
        )
    })?;
    let (generation, chunks, embeddings) =
        active_generation(&state.knowledge_root).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let root = state.knowledge_root.join("ANNArtifacts");
    let model = provider.model_id().to_string();
    let generation_for_build = generation.clone();
    let result = tokio::task::spawn_blocking(
        move || -> Result<(ann_hnsw::AnnBuildReport, bool, Vec<String>), String> {
            let _build_guard = ANN_BUILD_MUTEX
                .try_lock()
                .map_err(|_| "Another ANN build is already running in this backend process; retry after it completes".to_string())?;
            let ids = available_chunk_ids(&chunks)?;
            let embedding_ids = ann_hnsw::read_source_chunk_ids(&embeddings, &model)?;
            if embedding_ids != ids {
                return Err(
                    "Embedding and Chunk ID sets do not match; ANN build was not started".into(),
                );
            }
            let current_count = embedding_ids.len();
            use std::cmp::Reverse;
            fs::create_dir_all(&root).map_err(|e| format!("Create ANN artifact root: {e}"))?;
            let mut candidates = Vec::<(usize, PathBuf)>::new();
            for entry in fs::read_dir(&root).map_err(|e| format!("Read ANN artifact root: {e}"))? {
                let entry = entry.map_err(|e| format!("Read ANN artifact entry: {e}"))?;
                if !entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                    continue;
                }
                let path = entry.path();
                let manifest_path = path.join("manifest.json");
                let Ok(bytes) = fs::read(&manifest_path) else {
                    continue;
                };
                let Ok(manifest) = serde_json::from_slice::<Value>(&bytes) else {
                    continue;
                };
                if manifest.get("embedding_model_id").and_then(Value::as_str)
                    != Some(model.as_str())
                    || manifest.get("generation_id").and_then(Value::as_str)
                        == Some(generation_for_build.as_str())
                {
                    continue;
                }
                let Some(count) = manifest
                    .get("vector_count")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                else {
                    continue;
                };
                if count > 0 && count < current_count {
                    candidates.push((count, path));
                }
            }
            candidates.sort_by_key(|(count, _)| Reverse(*count));
            let mut failures = Vec::new();
            if candidates.is_empty() {
                failures
                    .push("no smaller base artifact exists for the active generation".to_string());
            }
            for (base_count, base_path) in candidates {
                let delta_path = root.join(format!(".delta-{}.jsonl", uuid::Uuid::new_v4()));
                let attempt = (|| {
                    let verified_base_count = ann_hnsw::validate_incremental_prefix(
                        &base_path,
                        &embeddings,
                        &model,
                    )?;
                    if verified_base_count != base_count {
                        return Err("Incremental base vector count changed during prefix validation".into());
                    }
                    write_embedding_suffix(&embeddings, &delta_path, base_count)?;
                    ann_hnsw::build_incremental_artifact(
                        &base_path,
                        &embeddings,
                        &delta_path,
                        &root,
                        &generation_for_build,
                        &model,
                    )
                })();
                let _ = fs::remove_file(&delta_path);
                match attempt {
                    Ok(report) => return Ok((report, true, failures)),
                    Err(reason) => failures.push(format!("base={} vectors: {reason}", base_count)),
                }
            }
            // Changed, deleted, or reordered source records cannot be appended safely.
            // Build a new immutable artifact from the complete active generation instead
            // of leaving callers to infer that a second API call is required.
            let report =
                ann_hnsw::build_artifact(&embeddings, &root, &generation_for_build, &model)?;
            Ok((report, false, failures))
        },
    )
    .await
    .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let (report, incremental, fallback_reasons) =
        result.map_err(|e| error(StatusCode::CONFLICT, e))?;
    Ok(Json(json!({
        "success": true,
        "artifact": report,
        "incremental": incremental,
        "build_mode": if incremental { "append_only_incremental" } else { "safe_full_rebuild_fallback" },
        "fallback_reasons": fallback_reasons,
        "default_retrieval_unchanged": true
    })))
}

pub async fn build_artifact(State(state): State<Arc<AppState>>) -> ApiResult {
    let provider = state.embedding_provider.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Embedding provider is not configured",
        )
    })?;
    let (generation, chunks, embeddings) =
        active_generation(&state.knowledge_root).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let root = state.knowledge_root.join("ANNArtifacts");
    let generation_for_build = generation.clone();
    let model = provider.model_id().to_string();
    let report = tokio::task::spawn_blocking(move || {
        let _build_guard = ANN_BUILD_MUTEX.try_lock().map_err(|_| {
            "Another ANN build is already running in this backend process; retry after it completes"
                .to_string()
        })?;
        let chunk_ids = available_chunk_ids(&chunks)?;
        let embedding_ids = ann_hnsw::read_source_chunk_ids(&embeddings, &model)?;
        if chunk_ids != embedding_ids {
            return Err(
                "Embedding and Chunk ID sets do not match; ANN build was not started".to_string(),
            );
        }
        ann_hnsw::build_artifact(&embeddings, &root, &generation_for_build, &model)
    })
    .await
    .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .map_err(|e| error(StatusCode::CONFLICT, e))?;
    Ok(Json(
        json!({"success":true,"artifact":report,"default_retrieval_unchanged":true}),
    ))
}

#[derive(Deserialize)]
pub struct LabelRequest {
    pub dataset_id: String,
    pub query_id: String,
    pub relevant_chunk_ids: Vec<String>,
    pub rationale: String,
}

pub async fn label_query(
    State(state): State<Arc<AppState>>,
    Json(request): Json<LabelRequest>,
) -> ApiResult {
    if request.dataset_id.trim().is_empty()
        || request.dataset_id.len() > 128
        || !request
            .dataset_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "dataset_id contains invalid characters",
        ));
    }
    if request.query_id.trim().is_empty()
        || request.rationale.trim().is_empty()
        || request.relevant_chunk_ids.is_empty()
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "query_id, rationale and at least one relevant Chunk ID are required",
        ));
    }
    let provider = state.embedding_provider.as_ref().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Embedding provider is not configured",
        )
    })?;
    let (generation, chunks, embeddings) =
        active_generation(&state.knowledge_root).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let ids = available_chunk_ids(&chunks).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let (_, dimensions, _) = ann_hnsw::inspect_source(&embeddings, provider.model_id())
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let expected = query_set_expectation(&generation, provider.model_id(), dimensions, &ids);
    let source_path = evaluation_dir(&state.knowledge_root)
        .join("QuerySets")
        .join(format!("{}.json", request.dataset_id));
    let (mut dataset, _) = AnnQuerySet::load_validated(&source_path, &expected)
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let case = dataset
        .cases
        .iter_mut()
        .find(|case| case.query_id == request.query_id)
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "query_id was not found in Query Set"))?;
    let mut unique = HashSet::new();
    let mut normalized = Vec::new();
    for id in request.relevant_chunk_ids {
        let id = id.trim().to_string();
        if id.is_empty() || !ids.contains(&id) || !unique.insert(id.clone()) {
            return Err(error(
                StatusCode::BAD_REQUEST,
                format!("Unknown, empty, or duplicate relevant Chunk ID: {id}"),
            ));
        }
        normalized.push(id);
    }
    case.relevant_chunk_ids = normalized;
    case.label_status = crate::ann_dataset::RelevanceLabelStatus::Reviewed;
    case.label_rationale = Some(request.rationale.trim().to_string());
    dataset.dataset_id = format!("{}-review-{}", request.dataset_id, uuid::Uuid::new_v4());
    let validation = dataset
        .validate(&expected)
        .map_err(|e| error(StatusCode::BAD_REQUEST, e))?;
    let query_ids = dataset
        .cases
        .iter()
        .map(|case| case.query_id.clone())
        .collect::<Vec<_>>();
    let output = evaluation_dir(&state.knowledge_root)
        .join("QuerySets")
        .join(format!("{}.json", dataset.dataset_id));
    dataset
        .write_new_atomic(&output, &expected)
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        json!({"success":true,"dataset_id":dataset.dataset_id,"validation":validation,"query_ids":query_ids,"source_dataset_id":request.dataset_id,"immutable_version":true}),
    ))
}

#[derive(Deserialize)]
pub struct BenchmarkRequest {
    dataset_id: String,
}

pub async fn run_benchmark(
    State(state): State<Arc<AppState>>,
    Json(request): Json<BenchmarkRequest>,
) -> ApiResult {
    if request.dataset_id.trim().is_empty()
        || request.dataset_id.len() > 128
        || !request
            .dataset_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "dataset_id contains invalid characters",
        ));
    }
    let provider = state.embedding_provider.clone().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Embedding provider is not configured",
        )
    })?;
    let (generation, chunks, embeddings) =
        active_generation(&state.knowledge_root).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let ids = available_chunk_ids(&chunks).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let (count, dimensions, _) = ann_hnsw::inspect_source(&embeddings, provider.model_id())
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    if count != ids.len() {
        return Err(error(
            StatusCode::CONFLICT,
            "Embedding and Chunk counts do not match",
        ));
    }
    let expected = query_set_expectation(&generation, provider.model_id(), dimensions, &ids);
    let query_path = evaluation_dir(&state.knowledge_root)
        .join("QuerySets")
        .join(format!("{}.json", request.dataset_id));
    let (dataset, validation) = AnnQuerySet::load_validated(&query_path, &expected)
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let artifact = latest_generation_artifact(&state.knowledge_root, &generation)
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let report = ann_hnsw::run_query_set_benchmark(
        &artifact,
        &embeddings,
        &generation,
        &dataset,
        provider.as_ref(),
    )
    .await
    .map_err(|e| error(StatusCode::BAD_GATEWAY, e))?;
    let report_id = uuid::Uuid::new_v4().to_string();
    let report_path = evaluation_dir(&state.knowledge_root)
        .join("Reports")
        .join(format!("{report_id}.json"));
    atomic_new_json(&report_path, &report)
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        json!({"success":true,"report_id":report_id,"report_path":report_path.to_string_lossy(),"dataset_validation":validation,"report":report,"default_retrieval_unchanged":true}),
    ))
}

#[derive(Deserialize)]
pub struct EfSweepRequest {
    dataset_id: String,
    ef_search_values: Vec<usize>,
}

/// Runs an opt-in ef_search sweep against one immutable, reviewed Query Set.
pub async fn run_ef_sweep(
    State(state): State<Arc<AppState>>,
    Json(request): Json<EfSweepRequest>,
) -> ApiResult {
    if request.dataset_id.trim().is_empty()
        || request.dataset_id.len() > 128
        || !request
            .dataset_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "dataset_id contains invalid characters",
        ));
    }
    if request.ef_search_values.is_empty() || request.ef_search_values.len() > 16 {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "ef_search_values must contain between 1 and 16 values",
        ));
    }
    let provider = state.embedding_provider.clone().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Embedding provider is not configured",
        )
    })?;
    let (generation, chunks, embeddings) =
        active_generation(&state.knowledge_root).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let ids = available_chunk_ids(&chunks).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let (count, dimensions, _) = ann_hnsw::inspect_source(&embeddings, provider.model_id())
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    if count != ids.len() {
        return Err(error(
            StatusCode::CONFLICT,
            "Embedding and Chunk counts do not match",
        ));
    }
    let expected = query_set_expectation(&generation, provider.model_id(), dimensions, &ids);
    let query_path = evaluation_dir(&state.knowledge_root)
        .join("QuerySets")
        .join(format!("{}.json", request.dataset_id));
    let (dataset, validation) = AnnQuerySet::load_validated(&query_path, &expected)
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let artifact = latest_generation_artifact(&state.knowledge_root, &generation)
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let report = ann_hnsw::run_hnsw_ef_sweep(
        &artifact,
        &embeddings,
        &generation,
        &dataset,
        provider.as_ref(),
        &request.ef_search_values,
    )
    .await
    .map_err(|e| error(StatusCode::BAD_GATEWAY, e))?;
    let report_id = uuid::Uuid::new_v4().to_string();
    let report_path = evaluation_dir(&state.knowledge_root)
        .join("Reports")
        .join(format!("{report_id}.json"));
    atomic_new_json(&report_path, &report)
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({
        "success": true, "report_id": report_id, "report_path": report_path.to_string_lossy(),
        "dataset_validation": validation, "report": report, "default_retrieval_unchanged": true
    })))
}

/// Builds a fresh Full Rebuild artifact and compares it with the active
/// Incremental artifact using one immutable, reviewed Query Set.
pub async fn run_rebuild_comparison(
    State(state): State<Arc<AppState>>,
    Json(request): Json<BenchmarkRequest>,
) -> ApiResult {
    if request.dataset_id.trim().is_empty()
        || request.dataset_id.len() > 128
        || !request
            .dataset_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "dataset_id contains invalid characters",
        ));
    }
    let provider = state.embedding_provider.clone().ok_or_else(|| {
        error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Embedding provider is not configured",
        )
    })?;
    let (generation, chunks, embeddings) =
        active_generation(&state.knowledge_root).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let ids = available_chunk_ids(&chunks).map_err(|e| error(StatusCode::CONFLICT, e))?;
    let (count, dimensions, _) = ann_hnsw::inspect_source(&embeddings, provider.model_id())
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    if count != ids.len() {
        return Err(error(
            StatusCode::CONFLICT,
            "Embedding and Chunk counts do not match",
        ));
    }
    let expected = query_set_expectation(&generation, provider.model_id(), dimensions, &ids);
    let query_path = evaluation_dir(&state.knowledge_root)
        .join("QuerySets")
        .join(format!("{}.json", request.dataset_id));
    let (dataset, validation) = AnnQuerySet::load_validated(&query_path, &expected)
        .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let incremental_artifact =
        latest_incremental_generation_artifact(&state.knowledge_root, &generation)
            .map_err(|e| error(StatusCode::CONFLICT, e))?;
    let full_build = ann_hnsw::build_artifact(
        &embeddings,
        &state.knowledge_root.join("ANNArtifacts"),
        &generation,
        provider.model_id(),
    )
    .map_err(|e| error(StatusCode::BAD_GATEWAY, format!("Full Rebuild failed: {e}")))?;
    let full_artifact = PathBuf::from(&full_build.artifact_path);
    let comparison = ann_hnsw::compare_incremental_with_full_rebuild(
        &incremental_artifact,
        &full_artifact,
        &embeddings,
        &generation,
        &dataset,
        provider.as_ref(),
    )
    .await
    .map_err(|e| error(StatusCode::BAD_GATEWAY, e))?;
    let report_id = uuid::Uuid::new_v4().to_string();
    let report_path = evaluation_dir(&state.knowledge_root)
        .join("Reports")
        .join(format!("{report_id}.json"));
    let report = json!({
        "comparison":comparison,
        "incremental_artifact":incremental_artifact.to_string_lossy(),
        "full_rebuild_artifact":full_build.artifact_path,
        "full_rebuild_duration_ms":full_build.build_duration_ms,
        "dataset_validation":validation,
        "generation_id":generation,
        "embedding_model_id":provider.model_id()
    });
    atomic_new_json(&report_path, &report)
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({
        "success":true,"report_id":report_id,"report_path":report_path.to_string_lossy(),
        "report":report,"default_retrieval_unchanged":true,
        "note":"A full HNSW artifact was built for comparison; no active ANN pointer was changed."
    })))
}
