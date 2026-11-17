mod bm25;
mod cognitive_core;
mod completeness_validator;
mod config;
mod context_builder;
mod database;
mod embedding;
mod embedding_pipeline;
mod evaluation;
mod extractor;
mod pipeline;
mod query_planner;
mod response_planner;
mod response_prompt;
mod retriever;
mod scanner;
mod snapshot;
mod source_filter;
mod vector_search;
mod workspace;
mod workspace_diff;
mod workspace_scanner;

use crate::embedding::{EmbeddingProvider, OpenAiCompatibleEmbeddingProvider};
use axum::{
    extract::State,
    http::{header, HeaderValue, Method, StatusCode},
    routing::{get, post},
    Json, Router,
};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::{env, sync::Arc, time::Duration};
use tower_http::cors::CorsLayer;

pub struct AppState {
    client: Client,
    runtime_url: String,
    system_prompt: String,
    retriever: Arc<tokio::sync::RwLock<Arc<retriever::Retriever>>>,
    embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
    pub db: sqlx::SqlitePool,
    pipeline_lock: tokio::sync::Mutex<()>,
}

#[derive(Deserialize)]
struct ExtractRequest {
    source: String,
}

#[derive(Deserialize)]
struct SearchRequest {
    query: String,

    #[serde(default = "default_top_k")]
    top_k: usize,
}

fn default_top_k() -> usize {
    5
}

fn configured_embedding_provider() -> Option<Arc<dyn EmbeddingProvider>> {
    let base_url = env::var("CRAI_EMBEDDING_URL").ok()?;
    let model_id = env::var("CRAI_EMBEDDING_MODEL").ok()?;
    let api_key = env::var("CRAI_EMBEDDING_API_KEY").ok();
    let timeout_seconds = env::var("CRAI_EMBEDDING_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(120);

    match OpenAiCompatibleEmbeddingProvider::new(
        base_url,
        model_id,
        api_key,
        Duration::from_secs(timeout_seconds),
    ) {
        Ok(provider) => Some(Arc::new(provider)),
        Err(error) => {
            eprintln!("Embedding provider configuration invalid; BM25 remains active: {error}");
            None
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let database_path = env::var("CRAI_DATABASE_PATH").unwrap_or_else(|_| {
        if cfg!(windows) {
            r"D:\RYOMA-AI\Data\crai.db".to_string()
        } else {
            "/opt/crai/data/crai.db".to_string()
        }
    });
    let db = database::initialize(&database_path).await?;

    println!("CRAI Database initialized.");
    // Runtime URL
    let runtime_url =
        env::var("CRAI_RUNTIME_URL").unwrap_or_else(|_| "http://127.0.0.1:8081".to_string());

    // Configuration directory
    let config_dir = env::var("CRAI_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            if cfg!(windows) {
                PathBuf::from(r"C:\RYOMA-AI\Config")
            } else {
                PathBuf::from("/opt/crai/config")
            }
        });

    // Load permanent configuration
    let config = config::load_config(&config_dir).map_err(|error| {
        std::io::Error::other(format!("CRAI Configuration loading failed: {error}"))
    })?;

    // Build permanent system context
    let system_prompt = context_builder::build_system_prompt(&config);

    println!("CRAI Configuration loaded from: {}", config_dir.display());

    println!("CRAI System Context initialized.");

    // Initialize local Knowledge Retriever.
    let knowledge_root = env::var("CRAI_KNOWLEDGE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            if cfg!(windows) {
                PathBuf::from(r"D:\RYOMA-AI\Knowledge")
            } else {
                PathBuf::from("/opt/crai/knowledge")
            }
        });

    let embedding_provider = configured_embedding_provider();
    if let Some(provider) = embedding_provider.as_ref() {
        println!(
            "Embedding provider configured: model={}",
            provider.model_id()
        );
    } else {
        println!("Embedding provider unavailable; semantic retrieval is disabled.");
    }
    let startup_embedding_provider = embedding_provider.clone();
    let initial_retriever = tokio::task::spawn_blocking(move || {
        let pointer = knowledge_root.join("State").join("active-generation.txt");

        let pointer_exists = pointer
            .try_exists()
            .map_err(|error| format!("Active generation pointer check failed: {error}"))?;

        if pointer_exists {
            let generation_id = std::fs::read_to_string(&pointer)
                .map_err(|error| format!("Active generation pointer read failed: {error}"))?;

            let generation_id = generation_id.trim();

            if generation_id.is_empty()
                || generation_id.contains('/')
                || generation_id.contains('\\')
                || generation_id.contains("..")
            {
                return Err("Invalid active generation ID".to_string());
            }

            let chunk_path = knowledge_root
                .join("Generations")
                .join(generation_id)
                .join("chunks.jsonl");

            let embeddings_path = chunk_path.with_file_name("embeddings.jsonl");
            let retriever = retriever::Retriever::load_generation(
                &chunk_path,
                &embeddings_path,
                startup_embedding_provider,
            )?;

            println!("Active Knowledge Generation: {}", generation_id);

            Ok::<_, String>(retriever)
        } else {
            println!("No active generation found. Loading legacy index.");

            retriever::Retriever::load_latest_with_provider(
                &knowledge_root.join("Chunks"),
                startup_embedding_provider,
            )
        }
    })
    .await
    .map_err(|error| {
        std::io::Error::other(format!("Retriever initialization task failed: {error}"))
    })?
    .map_err(|error| {
        std::io::Error::other(format!(
            "Knowledge Retriever initialization failed: {error}"
        ))
    })?;

    println!(
        "CRAI Knowledge Index initialized: {} chunks",
        initial_retriever.document_count()
    );
    // Application state
    let state = Arc::new(AppState {
        client: Client::builder()
            .timeout(Duration::from_secs(300))
            .build()?,
        runtime_url,
        system_prompt,
        retriever: Arc::new(tokio::sync::RwLock::new(Arc::new(initial_retriever))),
        embedding_provider,
        db: db.clone(),
        pipeline_lock: tokio::sync::Mutex::new(()),
    });

    // CORS
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("http://127.0.0.1:5173"),
            HeaderValue::from_static("http://localhost:5173"),
        ])
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE])
        .allow_headers([header::CONTENT_TYPE]);

    // Router
    let app = Router::new()
        .route("/health", get(health))
        .route("/api/embedding/status", get(embedding_status))
        .route("/api/embedding/test", post(test_embedding_provider))
        .route("/api/knowledge/scan", post(scan_knowledge))
        .route("/api/knowledge/extract", post(extract_knowledge))
        .route("/api/knowledge/search", post(search_knowledge))
        .route("/api/knowledge/sync", post(sync_knowledge))
        .route("/api/knowledge/rebuild", post(rebuild_knowledge))
        .route("/api/knowledge/pipeline/status", get(pipeline_status))
        .route("/api/knowledge/extract/status", get(extract_status))
        .route("/api/knowledge/extract/cancel", post(cancel_extract))
        .route("/api/runtime/status", get(runtime_status))
        .route("/api/evaluation/datasets", get(list_evaluation_datasets))
        .route("/api/evaluation/reports", get(list_evaluation_reports))
        .route("/api/evaluation/compare", post(compare_evaluations))
        .route("/api/evaluation/run", post(run_evaluation))
        .route("/api/chat", post(chat))
        .route(
            "/api/projects",
            get(workspace::list_projects).post(workspace::create_project),
        )
        .route(
            "/api/projects/{id}",
            axum::routing::delete(workspace::delete_project).put(workspace::update_project),
        )
        .route(
            "/api/projects/{id}/scan",
            post(workspace_scanner::scan_project),
        )
        .route("/api/projects/{id}/diff", get(workspace_diff::diff_project))
        .route(
            "/api/projects/{id}/snapshots",
            get(snapshot::list_snapshots).post(snapshot::create_snapshot),
        )
        .route(
            "/api/projects/{project_id}/snapshots/{snapshot_id}",
            get(snapshot::get_snapshot),
        )
        .route(
            "/api/projects/{project_id}/snapshots/{snapshot_id}/verify",
            post(snapshot::verify_snapshot),
        )
        .route(
            "/api/projects/{project_id}/snapshots/{snapshot_id}/restore",
            post(snapshot::restore_snapshot),
        )
        .route(
            "/api/projects/{id}/connect",
            post(workspace::connect_project),
        )
        .route(
            "/api/conversations",
            get(workspace::list_conversations).post(workspace::save_conversation),
        )
        .route(
            "/api/conversations/{id}",
            get(workspace::get_conversation).delete(workspace::delete_conversation),
        )
        .route(
            "/api/conversations/{id}/archive",
            post(workspace::archive_conversation),
        )
        .route("/api/archives", get(workspace::list_archives))
        .route(
            "/api/archives/{id}/restore",
            post(workspace::restore_archive),
        )
        .route(
            "/api/archives/{id}",
            axum::routing::delete(workspace::delete_archive),
        )
        .with_state(state)
        .layer(cors);

    let address = env::var("CRAI_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:8080".to_string());

    println!("CRAI Backend starting at http://{address}");

    let listener = tokio::net::TcpListener::bind(&address).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

#[derive(Deserialize)]
struct EmbeddingTestRequest {
    text: Option<String>,
}

async fn embedding_status(State(state): State<Arc<AppState>>) -> Json<Value> {
    let retriever = state.retriever.read().await.clone();
    let provider = state.embedding_provider.as_ref();

    Json(json!({
        "provider_configured": provider.is_some(),
        "provider_model": provider.map(|value| value.model_id()),
        "vector_index_ready": retriever.has_vector_index(),
        "vector_documents": retriever.vector_document_count(),
        "retriever_model": retriever.embedding_model_id(),
        "retrieval_mode": if retriever.has_vector_index() { "hybrid" } else { "bm25" },
        "indexed_chunks": retriever.document_count(),
        "chunks_file": retriever.source_path().map(|path| path.to_string_lossy().to_string())
    }))
}

async fn test_embedding_provider(
    State(state): State<Arc<AppState>>,
    Json(request): Json<EmbeddingTestRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let provider = state.embedding_provider.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "success": false,
                "error": "Embedding provider is not configured"
            })),
        )
    })?;

    let text = request
        .text
        .unwrap_or_else(|| "CRAI embedding connectivity test".to_string());

    if text.trim().is_empty() || text.chars().count() > 8192 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "success": false,
                "error": "text must contain 1 to 8192 characters"
            })),
        ));
    }

    let started = std::time::Instant::now();
    let vectors = provider.embed(&[text]).await.map_err(|error| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "success": false,
                "error": "Embedding runtime request failed",
                "details": error
            })),
        )
    })?;

    if vectors.len() != 1 || vectors[0].is_empty() {
        return Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "success": false,
                "error": "Embedding runtime returned an invalid vector count or dimension"
            })),
        ));
    }

    Ok(Json(json!({
        "success": true,
        "model": provider.model_id(),
        "dimensions": vectors[0].len(),
        "elapsed_ms": started.elapsed().as_millis()
    })))
}

// Health Check
async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "service": "crai-backend"
    }))
}

// Evaluation Harness

#[derive(Deserialize)]
struct EvaluationRunRequest {
    dataset: Option<evaluation::EvaluationDataset>,
    dataset_file: Option<String>,
    #[serde(default = "default_evaluation_top_k")]
    top_k: usize,
    #[serde(default)]
    retrieval_mode: evaluation::RetrievalMode,
}

fn default_evaluation_top_k() -> usize {
    5
}

async fn list_evaluation_datasets() -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let dataset_dir = evaluation_dataset_dir();
    let result = tokio::task::spawn_blocking(move || evaluation::list_datasets(&dataset_dir))
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    json!({ "error": "Dataset listing task failed", "details": error.to_string() }),
                ),
            )
        })?
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Dataset listing failed", "details": error })),
            )
        })?;

    Ok(Json(json!({ "datasets": result })))
}

fn evaluation_report_dir() -> PathBuf {
    env::var("CRAI_EVALUATION_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"D:\RYOMA-AI\Data\Evaluations"))
        .join("Reports")
}

async fn list_evaluation_reports() -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let report_dir = evaluation_report_dir();
    let reports = tokio::task::spawn_blocking(move || evaluation::list_reports(&report_dir))
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(
                    json!({ "error": "Report listing task failed", "details": error.to_string() }),
                ),
            )
        })?
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Report listing failed", "details": error })),
            )
        })?;

    Ok(Json(json!({ "reports": reports })))
}

#[derive(Deserialize)]
struct EvaluationCompareRequest {
    baseline_file: String,
    candidate_file: String,
}

async fn compare_evaluations(
    Json(request): Json<EvaluationCompareRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let report_dir = evaluation_report_dir();
    let baseline_file = request.baseline_file;
    let candidate_file = request.candidate_file;

    if baseline_file == candidate_file {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "baseline_file and candidate_file must be different" })),
        ));
    }

    let comparison = tokio::task::spawn_blocking(move || {
        let baseline = evaluation::load_report(&report_dir, &baseline_file)?;
        let candidate = evaluation::load_report(&report_dir, &candidate_file)?;
        evaluation::compare_reports(&baseline, &candidate)
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Comparison task failed", "details": error.to_string() })),
        )
    })?
    .map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Evaluation comparison failed", "details": error })),
        )
    })?;

    Ok(Json(json!({ "comparison": comparison })))
}

fn evaluation_dataset_dir() -> PathBuf {
    env::var("CRAI_EVALUATION_DATASET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"D:\RYOMA-AI\Data\Evaluations\Datasets"))
}

async fn run_evaluation(
    State(state): State<Arc<AppState>>,
    Json(request): Json<EvaluationRunRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if request.top_k == 0 || request.top_k > 100 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "top_k must be between 1 and 100"
            })),
        ));
    }

    if request.dataset.is_some() == request.dataset_file.is_some() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "Provide exactly one of dataset or dataset_file"
            })),
        ));
    }

    let dataset = if let Some(dataset) = request.dataset {
        dataset
    } else {
        let dataset_dir = evaluation_dataset_dir();
        let filename = request
            .dataset_file
            .expect("validated dataset_file presence");
        tokio::task::spawn_blocking(move || evaluation::load_dataset(&dataset_dir, &filename))
            .await
            .map_err(|error| (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Dataset loading task failed", "details": error.to_string() })),
            ))?
            .map_err(|error| (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Dataset loading failed", "details": error })),
            ))?
    };

    let retriever = state.retriever.read().await.clone();
    let top_k = request.top_k;
    let retrieval_mode = request.retrieval_mode;

    let report = evaluation::run(&retriever, dataset, top_k, retrieval_mode)
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "Evaluation run failed",
                    "details": error
                })),
            )
        })?;

    let result = tokio::task::spawn_blocking(move || {
        let output_dir = env::var("CRAI_EVALUATION_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(r"D:\RYOMA-AI\Data\Evaluations"));

        let reports_dir = output_dir.join("Reports");
        std::fs::create_dir_all(&reports_dir)
            .map_err(|error| format!("Failed to create evaluation report directory: {error}"))?;

        let filename = format!("{}_{}.json", report.created_at_unix, report.run_id);
        let report_path = reports_dir.join(filename);
        let temporary_path = report_path.with_extension("json.tmp");

        let serialized = serde_json::to_vec_pretty(&report)
            .map_err(|error| format!("Failed to serialize evaluation report: {error}"))?;
        std::fs::write(&temporary_path, serialized)
            .map_err(|error| format!("Failed to write evaluation report: {error}"))?;
        std::fs::rename(&temporary_path, &report_path)
            .map_err(|error| format!("Failed to finalize evaluation report: {error}"))?;

        Ok::<_, String>((report, report_path))
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Evaluation task failed",
                "details": error.to_string()
            })),
        )
    })?
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Evaluation run failed",
                "details": error
            })),
        )
    })?;

    let (report, report_path) = result;
    Ok(Json(json!({
        "success": true,
        "report": report,
        "report_path": report_path
    })))
}

// Runtime Status
async fn runtime_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let url = format!("{}/health", state.runtime_url);

    match state.client.get(&url).send().await {
        Ok(response) if response.status().is_success() => Ok(Json(json!({
            "status": "connected",
            "runtime_url": state.runtime_url
        }))),
        Ok(response) => Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "status": "disconnected",
                "runtime_status": response.status().as_u16()
            })),
        )),
        Err(error) => Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "status": "disconnected",
                "error": error.to_string()
            })),
        )),
    }
}

// Chat
async fn chat(
    State(state): State<Arc<AppState>>,
    Json(mut payload): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    // Extract the latest user message before modifying the payload.
    let user_query = payload
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            messages
                .iter()
                .rev()
                .find(|message| message["role"].as_str() == Some("user"))
        })
        .and_then(|message| message["content"].as_str())
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_string);

    // Build the first-stage Cognitive Core plan without changing the
    // established retrieval budget or response-planning behavior.
    let cognitive_plan = user_query
        .as_deref()
        .map(cognitive_core::CognitivePlan::from_question);

    // Apply permanent configuration.
    context_builder::apply_to_payload(&mut payload, &state.system_prompt).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "Failed to build system context",
                "details": error
            })),
        )
    })?;

    // Retrieve local Knowledge and build a citation registry.
    let mut citation_sources: Vec<context_builder::CitationSource> = Vec::new();

    if let Some(query) = user_query.as_deref() {
        let retriever = state.retriever.read().await.clone();
        let retrieval_top_k = cognitive_plan
            .as_ref()
            .map(|plan| plan.retrieval_top_k)
            .unwrap_or(20);
        let query_plan = query_planner::QueryPlan::from_question(query);
        let queries = query_plan.queries.clone();
        let query_count = queries.len();

        // Each planned query gets hybrid retrieval; RRF then combines the
        // independently ranked query lists without comparing raw BM25/vector scores.
        let chunks = retriever
            .search_hybrid_queries(&queries, retrieval_top_k)
            .await;

        citation_sources = context_builder::apply_knowledge_context(&mut payload, &chunks)
            .map_err(|error| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": "Failed to build Knowledge context",
                        "details": error
                    })),
                )
            })?;

        println!(
            "Query Planner: {} search queries, decomposed={}",
            query_count, query_plan.decomposed
        );
        println!(
            "Knowledge Retrieval: {} chunks found, {} citation sources injected",
            chunks.len(),
            citation_sources.len()
        );
    }
    const MAX_COMPLETION_TOKENS: u64 = 20480;

    let question = payload
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| {
            messages
                .iter()
                .rev()
                .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
        })
        .and_then(|message| message.get("content").and_then(Value::as_str))
        .map(str::to_owned)
        .unwrap_or_default();

    let cognitive_plan =
        cognitive_plan.unwrap_or_else(|| cognitive_core::CognitivePlan::from_question(&question));
    let plan = cognitive_plan.response.clone();

    println!(
        "Cognitive Core: intent={}, retrieval_top_k={}",
        cognitive_plan.intent.as_str(),
        cognitive_plan.retrieval_top_k
    );

    let requested_tokens = payload
        .get("max_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(plan.max_tokens);

    let effective_tokens = requested_tokens
        .min(plan.max_tokens)
        .min(MAX_COMPLETION_TOKENS);

    payload["max_tokens"] = json!(effective_tokens);

    println!(
        "Response Planner: mode={:?}, max_tokens={}",
        plan.mode, effective_tokens
    );
    response_prompt::apply_to_payload(&mut payload, &plan).map_err(|error| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "Failed to build response prompt",
                "details": error
            })),
        )
    })?;

    let url = format!("{}/v1/chat/completions", state.runtime_url);

    let response = state
        .client
        .post(&url)
        .json(&payload)
        .send()
        .await
        .map_err(|error| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "Failed to communicate with llama.cpp",
                    "details": error.to_string()
                })),
            )
        })?;

    let status = response.status();

    let mut body: Value = response.json().await.map_err(|error| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": "Invalid response from llama.cpp",
                "details": error.to_string()
            })),
        )
    })?;

    if !status.is_success() {
        return Err((
            StatusCode::BAD_GATEWAY,
            Json(json!({
                "error": "llama.cpp returned an error",
                "runtime_status": status.as_u16(),
                "details": body
            })),
        ));
    }

    context_builder::validate_response(&mut body, &citation_sources);

    completeness_validator::validate_response(&mut body, &question);

    // Never expose runtime reasoning fields through the CRAI API.
    if let Some(choices) = body.get_mut("choices").and_then(Value::as_array_mut) {
        for choice in choices {
            if let Some(message) = choice.get_mut("message").and_then(Value::as_object_mut) {
                message.remove("reasoning_content");
            }
        }
    }

    Ok(Json(body))
}

// Knowledge Pipeline

async fn run_knowledge_pipeline(
    state: Arc<AppState>,
    mode: pipeline::BuildMode,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _guard = state.pipeline_lock.lock().await;

    let source_root = PathBuf::from(r"D:\RYOMA-AI\Knowledge\Sources");
    let knowledge_root = PathBuf::from(r"D:\RYOMA-AI\Knowledge");

    let build_source = source_root.clone();
    let build_knowledge = knowledge_root.clone();

    let stats = tokio::task::spawn_blocking(move || {
        pipeline::build_generation(&build_source, &build_knowledge, mode)
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Pipeline task failed",
                "details": error.to_string()
            })),
        )
    })?
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Pipeline build failed",
                "details": error
            })),
        )
    })?;

    let generation_dir = knowledge_root
        .join("Generations")
        .join(&stats.generation_id);
    let embedding_result =
        embedding_pipeline::build_generation_embeddings(&generation_dir, &knowledge_root).await;

    let embedding_stats = match embedding_result {
        Ok(result) => {
            if result.enabled {
                println!(
                    "Knowledge embeddings prepared: {} generated, {} reused, {} total (model: {})",
                    result.generated_embeddings,
                    result.reused_embeddings,
                    result.total_chunks,
                    result.model_id.as_deref().unwrap_or("unknown")
                );
            } else {
                println!("Knowledge embeddings disabled; BM25 remains active.");
            }
            result
        }
        Err(error) => {
            eprintln!("Knowledge embedding preparation failed; continuing with BM25: {error}");
            embedding_pipeline::EmbeddingPipelineStats {
                enabled: false,
                model_id: None,
                total_chunks: 0,
                reused_embeddings: 0,
                generated_embeddings: 0,
            }
        }
    };

    // Load the new Retriever before changing the active generation.
    let chunk_path = knowledge_root
        .join("Generations")
        .join(&stats.generation_id)
        .join("chunks.jsonl");

    let embedding_provider = if embedding_stats.enabled {
        configured_embedding_provider()
    } else {
        None
    };
    let embeddings_path = chunk_path.with_file_name("embeddings.jsonl");
    let new_retriever = tokio::task::spawn_blocking(move || {
        let retriever = retriever::Retriever::load_generation(
            &chunk_path,
            &embeddings_path,
            embedding_provider,
        )?;
        let count = retriever.document_count();
        Ok::<_, String>((retriever, count))
    })
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Retriever task failed",
                "details": error.to_string()
            })),
        )
    })?
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Retriever loading failed",
                "details": error
            })),
        )
    })?;

    let (new_retriever, loaded_count) = new_retriever;

    // Acquire the write lock before activating the new generation.
    let mut active = state.retriever.write().await;

    // Activate only after the new Retriever has loaded successfully.
    pipeline::activate_generation(&knowledge_root, &stats.generation_id).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Generation activation failed",
                "details": error
            })),
        )
    })?;

    // Replace the in-memory Retriever after successful activation.
    *active = Arc::new(new_retriever);
    drop(active);

    println!(
        "Knowledge Generation activated: {} ({} chunks)",
        stats.generation_id, loaded_count
    );

    Ok(Json(json!({
        "success": true,
        "message": "Knowledge generation activated",
        "stats": stats,
        "loaded_chunks": loaded_count,
        "embeddings": embedding_stats
    })))
}

async fn sync_knowledge(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    run_knowledge_pipeline(state, pipeline::BuildMode::Incremental).await
}

async fn rebuild_knowledge(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    run_knowledge_pipeline(state, pipeline::BuildMode::FullRebuild).await
}

async fn pipeline_status() -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let root = PathBuf::from(r"D:\RYOMA-AI\Knowledge");

    let pointer = root.join("State").join("active-generation.txt");

    let active_generation = if pointer.exists() {
        Some(
            std::fs::read_to_string(&pointer)
                .map_err(|error| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({
                            "error": "Failed to read active generation",
                            "details": error.to_string()
                        })),
                    )
                })?
                .trim()
                .to_string(),
        )
    } else {
        None
    };

    let generation_dir = active_generation
        .as_ref()
        .map(|id| root.join("Generations").join(id));

    let manifest_exists = generation_dir
        .as_ref()
        .map(|path| path.join("manifest.json").is_file())
        .unwrap_or(false);

    let chunks_exists = generation_dir
        .as_ref()
        .map(|path| path.join("chunks.jsonl").is_file())
        .unwrap_or(false);

    Ok(Json(json!({
        "active_generation": active_generation,
        "manifest_exists": manifest_exists,
        "chunks_exists": chunks_exists,
        "valid": manifest_exists && chunks_exists
    })))
}
// Knowledge Scanner
async fn scan_knowledge() -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let source = PathBuf::from(r"D:\RYOMA-AI\Knowledge\Sources");
    let catalog = PathBuf::from(r"D:\RYOMA-AI\Knowledge\Catalog");

    let result = tokio::task::spawn_blocking(move || scanner::scan_knowledge(&source, &catalog))
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": error.to_string() })),
            )
        })?
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": error })),
            )
        })?;

    Ok(Json(json!(result)))
}

// Knowledge Extractor

async fn extract_knowledge(
    body: Option<Json<ExtractRequest>>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let knowledge_root = PathBuf::from(r"D:\RYOMA-AI\Knowledge");

    let requested_source = body
        .map(|Json(request)| request.source)
        .unwrap_or_else(|| r"D:\RYOMA-AI\Knowledge\TestSources".to_string());

    let source = PathBuf::from(&requested_source)
        .canonicalize()
        .map_err(|error| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": "Invalid Knowledge source path",
                    "details": error.to_string()
                })),
            )
        })?;

    let knowledge_root = knowledge_root.canonicalize().map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "Knowledge directory not found",
                "details": error.to_string()
            })),
        )
    })?;

    let allowed = ["Sources", "TestSources"]
        .iter()
        .filter_map(|name| knowledge_root.join(name).canonicalize().ok())
        .any(|root| source.starts_with(root));

    if !allowed || !source.is_dir() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "Source path is outside allowed Knowledge directories",
                "source": source.to_string_lossy()
            })),
        ));
    }

    let output = knowledge_root.join("Extracted");

    extractor::start_job(source.clone(), output).map_err(|error| {
        (
            StatusCode::CONFLICT,
            Json(json!({
                "error": error
            })),
        )
    })?;

    Ok(Json(json!({
        "message": "Extraction job started",
        "source": source.to_string_lossy(),
        "status": extractor::job_status()
    })))
}

// Extraction Status
async fn extract_status() -> Json<Value> {
    Json(json!(extractor::job_status()))
}

// Extraction Cancellation
async fn cancel_extract() -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    extractor::cancel_job()
        .map_err(|error| (StatusCode::CONFLICT, Json(json!({ "error": error }))))?;

    Ok(Json(json!({
        "message": "Cancellation requested",
        "status": extractor::job_status()
    })))
}

// Knowledge Search
async fn search_knowledge(
    State(state): State<Arc<AppState>>,
    Json(request): Json<SearchRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let query = request.query.trim().to_string();

    if query.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "Search query cannot be empty"
            })),
        ));
    }

    if request.top_k == 0 || request.top_k > 20 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "top_k must be between 1 and 20"
            })),
        ));
    }

    let top_k = request.top_k;

    // Use the same active hybrid Retriever as Chat and Evaluation.
    let retriever = state.retriever.read().await.clone();
    let indexed_chunks = retriever.document_count();
    let chunks_file = retriever
        .source_path()
        .map(|path| path.to_string_lossy().to_string());
    let results = retriever.search_hybrid(&query, top_k).await;

    let total_results = results.len();

    let response_results: Vec<Value> = results
        .into_iter()
        .map(|result| {
            json!({
                "chunk_id": result.chunk_id,
                "document_id": result.document_id,
                "source_path": result.source_path,
                "extension": result.extension,
                "source_size_bytes": result.source_size_bytes,
                "chunk_index": result.chunk_index,
                "score": result.score,
                "content": result.content
            })
        })
        .collect();

    Ok(Json(json!({
        "query": query,
        "indexed_chunks": indexed_chunks,
        "total_results": total_results,
        "chunks_file": chunks_file,
        "results": response_results
    })))
}
