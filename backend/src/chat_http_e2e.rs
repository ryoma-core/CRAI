use super::*;
use axum::{body::to_bytes, http::Request};
use serde_json::{json, Value};
use tokio::{net::TcpListener, sync::Mutex};
use tower::ServiceExt;

type RuntimeCalls = Arc<Mutex<Vec<Value>>>;

async fn mock_models() -> Json<Value> {
    Json(json!({
        "data": [{
            "id": "mock-model",
            "name": "mock-model",
            "path": "mock-model"
        }]
    }))
}

async fn mock_props() -> Json<Value> {
    Json(json!({
        "default_generation_settings": { "n_ctx": 8192 }
    }))
}

async fn mock_tokenize(Json(_request): Json<Value>) -> Json<Value> {
    Json(json!({ "tokens": [1, 2, 3] }))
}

async fn mock_chat_completion(
    State(calls): State<RuntimeCalls>,
    Json(request): Json<Value>,
) -> Response {
    calls.lock().await.push(request.clone());
    let messages = request
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let system = messages
        .iter()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        .and_then(|message| message.get("content").and_then(Value::as_str))
        .unwrap_or_default();
    let user_content = messages
        .iter()
        .rev()
        .find(|message| message.get("role").and_then(Value::as_str) == Some("user"))
        .and_then(|message| message.get("content").and_then(Value::as_str))
        .unwrap_or_default();
    let user_json = serde_json::from_str::<Value>(user_content).unwrap_or(Value::Null);

    let content = if system.contains("Korean-to-English retrieval-query translator") {
        let protected = user_json
            .pointer("/constraints/protected_identifiers/0")
            .and_then(Value::as_str);
        let retrieval_query = protected
            .map(|placeholder| format!("{placeholder} configuration troubleshooting"))
            .unwrap_or_else(|| "Kerberos configuration troubleshooting".to_string());
        json!({ "retrieval_query": retrieval_query }).to_string()
    } else if system.contains("bounded intent-analysis stage") {
        json!({
            "intent": "troubleshooting",
            "subquestions": [],
            "reasoning_summary": "The question asks about a Kerberos configuration issue.",
            "verification_required": true
        })
        .to_string()
    } else if system.contains("evidence-selection stage") {
        let selected = user_json
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|candidates| candidates.first())
            .and_then(|candidate| candidate.get("chunk_id"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        json!({
            "selected_chunk_ids": [selected],
            "needs_more_evidence": false,
            "follow_up_queries": [],
            "reasoning_summary": "The retrieved Kerberos passage directly matches the question."
        })
        .to_string()
    } else {
        "Kerberos 설정 문제는 시간 동기화, SPN 중복, DNS 및 도메인 컨트롤러 연결 상태를 확인해야 합니다. [K1]".to_string()
    };

    let model = request
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("mock-model");
    let chunks = [
        json!({
            "id": "chatcmpl-crai-e2e",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": { "role": "assistant", "content": content },
                "finish_reason": null
            }]
        }),
        json!({
            "id": "chatcmpl-crai-e2e",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": model,
            "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }]
        }),
        json!({
            "id": "chatcmpl-crai-e2e",
            "object": "chat.completion.chunk",
            "created": 1,
            "model": model,
            "choices": [],
            "usage": { "prompt_tokens": 12, "completion_tokens": 24, "total_tokens": 36 }
        }),
    ];
    let mut body = String::new();
    for chunk in chunks {
        body.push_str("data: ");
        body.push_str(&chunk.to_string());
        body.push_str("\n\n");
    }
    body.push_str("data: [DONE]\n\n");
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from(body))
        .expect("mock SSE response")
}

async fn send_json(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let request_body = if let Some(value) = body {
        builder = builder.header("content-type", "application/json");
        Body::from(value.to_string())
    } else {
        Body::empty()
    };
    let response = app
        .clone()
        .oneshot(builder.body(request_body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

#[tokio::test]
async fn full_chat_http_e2e_translates_retrieves_answers_and_acknowledges_workspace() {
    if std::env::var("CRAI_ELASTICSEARCH_URL").is_err() {
        if std::env::var("CRAI_ELASTICSEARCH_REQUIRED")
            .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE"))
        {
            panic!("CRAI_ELASTICSEARCH_REQUIRED is enabled but the Full Chat E2E Elasticsearch endpoint is missing.");
        }
        eprintln!("Skipping Full Chat HTTP E2E: CRAI_ELASTICSEARCH_URL is not configured.");
        return;
    }

    let elasticsearch_url = std::env::var("CRAI_ELASTICSEARCH_URL").unwrap();
    let health_url = format!(
        "{}/_cluster/health",
        elasticsearch_url.trim_end_matches('/')
    );
    let elasticsearch_available = Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .build()
        .expect("Elasticsearch probe client")
        .get(&health_url)
        .send()
        .await
        .is_ok();
    if !elasticsearch_available {
        if std::env::var("CRAI_ELASTICSEARCH_REQUIRED")
            .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE"))
        {
            panic!("CRAI_ELASTICSEARCH_REQUIRED is enabled but Elasticsearch is unreachable at {health_url}.");
        }
        eprintln!("Skipping Full Chat HTTP E2E: Elasticsearch is unreachable at {health_url}.");
        return;
    }

    let root = std::env::temp_dir().join(format!("crai-full-chat-http-e2e-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let user_db_path = root.join("user.db");
    let agent_db_path = root.join("agent.db");
    let pools = database::initialize_split(
        user_db_path.to_str().unwrap(),
        agent_db_path.to_str().unwrap(),
        None,
    )
    .await
    .unwrap();

    engineering_intelligence::initialize(&pools.agent)
        .await
        .unwrap();
    native_runtime_telemetry::initialize(&pools.agent)
        .await
        .unwrap();
    asset_research::initialize(&pools.agent).await.unwrap();
    knowledge_graph::initialize(&pools.agent).await.unwrap();
    cognitive_memory::initialize(&pools.agent).await.unwrap();
    navigation::initialize(&pools.agent).await.unwrap();
    memory_lifecycle::initialize(&pools.user).await.unwrap();

    let knowledge_root = root.join("Knowledge");
    let generation_id = format!("generation-{}", "c".repeat(64));
    let document_id = "d".repeat(64);
    let generation_dir = knowledge_root.join("Generations").join(&generation_id);
    std::fs::create_dir_all(&generation_dir).unwrap();
    let chunk = json!({
        "chunk_id": format!("{document_id}:0"),
        "document_id": document_id,
        "source_path": "ActiveDirectory/Kerberos-Troubleshooting.md",
        "extension": "md",
        "source_size_bytes": 512,
        "chunk_index": 0,
        "content": "Kerberos authentication troubleshooting: verify client and domain controller time synchronization, inspect Service Principal Name (SPN) uniqueness, validate DNS resolution, and confirm domain controller connectivity."
    });
    let item_dir = generation_dir.join("documents");
    std::fs::create_dir_all(&item_dir).unwrap();
    std::fs::write(
        item_dir.join(format!("{document_id}.jsonl")),
        format!("{}\n", chunk),
    )
    .unwrap();
    std::fs::write(
        generation_dir.join("manifest.json"),
        json!({
            "generation_id":generation_id,
            "documents":{
                (document_id.clone()):{
                    "source_path":"ActiveDirectory/Kerberos-Troubleshooting.md",
                    "artifact":format!("documents/{document_id}.jsonl"),
                    "chunk_count":1,
                    "source_version":"chat-e2e-fixture-v1"
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(knowledge_root.join("State")).unwrap();
    std::fs::write(
        knowledge_root.join("State").join("active-generation.txt"),
        &generation_id,
    )
    .unwrap();

    let calls: RuntimeCalls = Arc::new(Mutex::new(Vec::new()));
    let mock_runtime = Router::new()
        // RuntimeManager probes /models while RuntimeCore's llama.cpp
        // adapter verifies the OpenAI-compatible /v1/models endpoint.
        .route("/models", get(mock_models))
        .route("/v1/models", get(mock_models))
        .route("/props", get(mock_props))
        .route("/tokenize", post(mock_tokenize))
        .route("/v1/chat/completions", post(mock_chat_completion))
        .with_state(calls.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let runtime_url = format!("http://{}", listener.local_addr().unwrap());
    let runtime_server = tokio::spawn(async move {
        axum::serve(listener, mock_runtime).await.unwrap();
    });

    // Translation is deliberately isolated from the Primary Runtime. Give
    // this E2E an independently addressed mock endpoint so it verifies the
    // supported auxiliary path instead of relying on Primary fallback.
    let reasoning_calls: RuntimeCalls = Arc::new(Mutex::new(Vec::new()));
    let reasoning_runtime = Router::new()
        .route("/props", get(mock_props))
        .route("/tokenize", post(mock_tokenize))
        .route("/v1/chat/completions", post(mock_chat_completion))
        .with_state(reasoning_calls.clone());
    let reasoning_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reasoning_runtime_url = format!("http://{}", reasoning_listener.local_addr().unwrap());
    let reasoning_server = tokio::spawn(async move {
        axum::serve(reasoning_listener, reasoning_runtime)
            .await
            .unwrap();
    });
    let previous_reasoning_runtime_url = std::env::var("CRAI_REASONING_RUNTIME_URL").ok();
    let previous_reasoning_model = std::env::var("CRAI_REASONING_MODEL").ok();
    std::env::set_var("CRAI_REASONING_RUNTIME_URL", &reasoning_runtime_url);
    std::env::set_var("CRAI_REASONING_MODEL", "mock-model");

    let user_writer = sqlite_writer::SqliteWriteQueue::start(pools.user.clone(), "chat-e2e-user")
        .await
        .unwrap();
    let agent_writer =
        sqlite_writer::SqliteWriteQueue::start(pools.agent.clone(), "chat-e2e-agent")
            .await
            .unwrap();
    navigation::synchronize_catalog_queued(&agent_writer, &knowledge_root)
        .await
        .unwrap();
    cold_archive::initialize_queued(
        &pools.user,
        &user_writer,
        &root.join("Archives").join("Cold"),
    )
    .await
    .unwrap();
    let workspace_manager = Arc::new(cognitive_workspace::WorkspaceManager::from_env().unwrap());
    workspace_manager.initialize().await.unwrap();
    let state = Arc::new(AppState {
        backend_instance_id: Uuid::new_v4().to_string(),
        knowledge_root: knowledge_root.clone(),
        archive_root: root.join("Archives").join("Cold"),
        runtime_core: None,
        runtime_core_registry: Arc::new(RuntimeCoreRegistry::new()),
        runtime_manager: Arc::new(runtime_manager::RuntimeManager::new(
            Client::new(),
            runtime_url.clone(),
            "mock-model".to_owned(),
            "mock-model".to_owned(),
        )),
        client: Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap(),
        chat_client: Client::new(),
        runtime_url,
        system_prompt: String::new(),
        knowledge_status: Arc::new(tokio::sync::RwLock::new("ready".to_string())),
        embedding_provider: None,
        secondary_embedding_provider: None,
        retriever_registry: retriever_registry::GenerationRetrieverRegistry::new(),
        user_db: pools.user.clone(),
        agent_db: pools.agent.clone(),
        user_writer,
        agent_writer,
        pipeline_lock: lock_order::TrackedMutex::new("pipeline", ()),
        snapshot_storage_lock: lock_order::TrackedMutex::new("snapshot_storage", ()),
        project_lifecycle_lock: lock_order::TrackedMutex::new("project_lifecycle", ()),
        asset_vision_qa_lock: lock_order::TrackedMutex::new("asset_vision_qa", ()),
        sync_jobs: knowledge_sync_job::SyncJobManager::open(&root.join("Knowledge")).unwrap(),
        workspace_manager: workspace_manager.clone(),
        disk_io_pressure: disk_io_pressure::DiskIoPressure::default(),
    });

    let app = Router::new()
        .route(
            "/api/chat",
            post(chat).layer(DefaultBodyLimit::max(MAX_CHAT_AND_CONVERSATION_BODY_BYTES)),
        )
        .route(
            "/api/cognitive/workspaces/{execution_id}/acknowledge",
            post(acknowledge_cognitive_workspace_delivery),
        )
        .with_state(state.clone());

    let original_query = "Kerberos 설정 오류를 해결하는 방법은?";
    let (status, response) = send_json(
        &app,
        "POST",
        "/api/chat",
        Some(json!({
            "model": "mock-model",
            "messages": [{ "role": "user", "content": original_query }],
            "stream": false,
            "max_tokens": 512
        })),
    )
    .await;
    match previous_reasoning_runtime_url {
        Some(value) => std::env::set_var("CRAI_REASONING_RUNTIME_URL", value),
        None => std::env::remove_var("CRAI_REASONING_RUNTIME_URL"),
    }
    match previous_reasoning_model {
        Some(value) => std::env::set_var("CRAI_REASONING_MODEL", value),
        None => std::env::remove_var("CRAI_REASONING_MODEL"),
    }
    assert_eq!(status, StatusCode::OK, "chat response: {response}");
    let final_answer = response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let contains_hangul = final_answer.chars().any(
        |character| matches!(character as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF),
    );
    assert!(
        contains_hangul,
        "the final user-facing response must remain Korean; actual response: {final_answer:?}; answer gate: {}",
        response.get("crai_answer_gate").unwrap_or(&Value::Null)
    );
    if response
        .pointer("/crai_answer_gate/status")
        .and_then(Value::as_str)
        == Some("blocked")
    {
        assert!(
            final_answer.contains("근거 검증"),
            "a fail-closed answer-gate response must use the Korean abstention message"
        );
    }

    let execution_id = response
        .get("crai_query_execution_id")
        .and_then(Value::as_str)
        .expect("chat response must expose its QueryExecution ID")
        .to_owned();

    let request_log = reasoning_calls.lock().await.clone();
    let translator_calls = request_log
        .iter()
        .filter(|request| {
            request
                .get("messages")
                .and_then(Value::as_array)
                .is_some_and(|messages| {
                    messages.iter().any(|message| {
                        message
                            .get("content")
                            .and_then(Value::as_str)
                            .is_some_and(|content| {
                                content.contains("Korean-to-English retrieval-query translator")
                            })
                    })
                })
        })
        .count();
    assert_eq!(
        translator_calls, 1,
        "Korean query translation must run exactly once"
    );

    workspace_manager
        .refresh_index(cognitive_workspace::WorkspaceIndex::Reasoning)
        .await
        .unwrap();
    let plan_records = workspace_manager
        .search_for_execution(
            cognitive_workspace::WorkspaceIndex::Reasoning,
            &execution_id,
            "Kerberos",
            20,
        )
        .await
        .unwrap();
    let query_plan = plan_records
        .iter()
        .find(|record| record.get("record_kind").and_then(Value::as_str) == Some("query_plan"))
        .expect("the English retrieval query plan must be persisted in Elasticsearch");
    let metadata = query_plan.get("metadata").expect("query-plan metadata");
    assert_eq!(
        metadata.get("original_query").and_then(Value::as_str),
        Some(original_query)
    );
    assert_eq!(
        metadata.get("source_language").and_then(Value::as_str),
        Some("ko")
    );
    assert_eq!(
        metadata.get("response_language").and_then(Value::as_str),
        Some("ko")
    );
    let retrieval_query = metadata
        .get("retrieval_query")
        .and_then(Value::as_str)
        .unwrap();
    assert_eq!(
        retrieval_query, original_query,
        "the persisted initial retrieval plan must retain the original Korean query; translation is now a conditional fallback"
    );
    let planned_queries = metadata.get("queries").and_then(Value::as_array).unwrap();
    assert_eq!(
        planned_queries.len(),
        1,
        "the fixture must exercise one deterministic initial retrieval query"
    );
    assert_eq!(
        planned_queries[0].as_str(),
        Some(original_query),
        "the initial retrieval plan must not require an eager translation"
    );
    assert_eq!(
        response
            .pointer("/crai_evidence_flow/user_query")
            .and_then(Value::as_str),
        Some(original_query),
        "the durable evidence envelope must preserve the original Korean question"
    );

    let staged_documents = workspace_manager
        .search_for_execution(
            cognitive_workspace::WorkspaceIndex::Documents,
            &execution_id,
            "Kerberos",
            10,
        )
        .await
        .unwrap();
    assert!(
        staged_documents.iter().any(|record| {
            record.get("source_id").and_then(Value::as_str) == Some(format!("{document_id}:0").as_str())
        }),
        "the bounded Chunk staging path must index the retrieved source into the execution workspace"
    );

    let evidence_records = workspace_manager
        .search_for_execution(
            cognitive_workspace::WorkspaceIndex::Evidence,
            &execution_id,
            "Kerberos",
            10,
        )
        .await
        .unwrap();
    assert!(
        evidence_records.iter().any(|record| {
            record.get("source_id").and_then(Value::as_str)
                == Some(format!("{document_id}:0").as_str())
        }),
        "the chat path must read and retain selected evidence from Elasticsearch"
    );
    assert!(
        response
            .pointer("/crai_evidence_flow/citations")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty()),
        "final response must carry a citation linked to the selected Elasticsearch evidence"
    );

    let ack_uri = format!("/api/cognitive/workspaces/{execution_id}/acknowledge");
    let (ack_status, ack_response) = send_json(&app, "POST", &ack_uri, None).await;
    assert_eq!(
        ack_status,
        StatusCode::OK,
        "delivery ACK response: {ack_response}"
    );
    assert_eq!(
        ack_response.get("cleanup").and_then(Value::as_str),
        Some("completed")
    );
    assert!(
        ack_response
            .get("deleted_records")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            > 0,
        "delivery ACK must remove execution-scoped workspace records"
    );
    let after_ack = workspace_manager
        .search_for_execution(
            cognitive_workspace::WorkspaceIndex::Evidence,
            &execution_id,
            "Kerberos",
            10,
        )
        .await
        .unwrap();
    assert!(
        after_ack.is_empty(),
        "ACK must clean the delivered execution workspace"
    );

    drop(app);
    runtime_server.abort();
    reasoning_server.abort();
    let user_shutdown = state.user_writer.shutdown().await.unwrap();
    let agent_shutdown = state.agent_writer.shutdown().await.unwrap();
    drop(state);
    pools.user.close().await;
    pools.agent.close().await;
    drop(pools);
    for _ in 0..10 {
        match std::fs::remove_dir_all(&root) {
            Ok(()) => break,
            Err(error) if matches!(error.raw_os_error(), Some(32 | 33)) => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("failed to clean Full Chat E2E temp directory: {error}"),
        }
    }
    let _ = (user_shutdown, agent_shutdown);
}
