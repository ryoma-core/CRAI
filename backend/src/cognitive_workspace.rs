//! Ephemeral, execution-scoped cognitive workspaces backed by Elasticsearch.
//!
//! SQLite remains the source of truth for durable CRAI state. This module stores
//! only temporary retrieval/reasoning material. The frontend explicitly ACKs a
//! delivered response for eager cleanup; TTL reclamation handles disconnects and
//! crashes. Shared indices are partitioned by workspace_id; we never create an
//! Elasticsearch index per user request.

use bytes::{Bytes, BytesMut};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ops::Range;
use std::{
    env,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Semaphore;
use uuid::Uuid;

const WORKSPACE_INDEX_KINDS: [WorkspaceIndex; 7] = [
    WorkspaceIndex::Documents,
    WorkspaceIndex::Evidence,
    WorkspaceIndex::Problems,
    WorkspaceIndex::AgentResults,
    WorkspaceIndex::Reasoning,
    WorkspaceIndex::Relationships,
    WorkspaceIndex::Metadata,
];
const MAX_BULK_BATCH: usize = 100;
const MAX_RECORDS_PER_WRITE: usize = 500;
const MAX_RECORD_BYTES: usize = 256 * 1024;
const MAX_BULK_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_IN_FLIGHT_BULK_REQUESTS: usize = 2;
const MAX_BULK_RETRIES: usize = 3;
const MAX_CLAIM_CLEANUP_BATCHES: usize = 8;
const MAX_SEARCH_SIZE: usize = 50;
const MAX_WORKSPACE_RESPONSE_BYTES: usize = 3 * 1024 * 1024;
const MAX_ERROR_RESPONSE_BYTES: usize = 64 * 1024;

struct BulkItem {
    action: Vec<u8>,
    source: Vec<u8>,
}
const MAX_QUERY_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, Copy)]
pub enum WorkspaceIndex {
    Documents,
    Evidence,
    Problems,
    AgentResults,
    Reasoning,
    Relationships,
    Metadata,
}

impl WorkspaceIndex {
    fn suffix(self) -> &'static str {
        match self {
            Self::Documents => "documents",
            Self::Evidence => "evidence",
            Self::Problems => "problems",
            Self::AgentResults => "agent-results",
            Self::Reasoning => "reasoning",
            Self::Relationships => "relationships",
            Self::Metadata => "metadata",
        }
    }
}

pub struct WorkspaceManager {
    client: Client,
    endpoint: Option<String>,
    api_key: Option<String>,
    basic_auth: Option<(String, String)>,
    index_prefix: String,
    ttl: Duration,
    required: bool,
    bulk_slots: Arc<Semaphore>,
}

async fn read_json_response_limited(
    mut response: reqwest::Response,
    max_bytes: usize,
    context: &str,
) -> Result<Value, String> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(format!(
            "Elasticsearch {context} response exceeds {max_bytes} bytes"
        ));
    }

    let mut bytes =
        Vec::with_capacity(response.content_length().unwrap_or(0).min(max_bytes as u64) as usize);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Elasticsearch {context} response read failed: {error}"))?
    {
        if !append_bounded_response_chunk(&mut bytes, &chunk, max_bytes) {
            return Err(format!(
                "Elasticsearch {context} response exceeds {max_bytes} bytes"
            ));
        }
    }

    serde_json::from_slice(&bytes)
        .map_err(|error| format!("Elasticsearch {context} response was invalid: {error}"))
}

impl WorkspaceManager {
    pub fn from_env() -> Result<Self, String> {
        let endpoint = env::var("CRAI_ELASTICSEARCH_URL")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty());
        if let Some(value) = endpoint.as_deref() {
            if !(value.starts_with("http://") || value.starts_with("https://")) {
                return Err("CRAI_ELASTICSEARCH_URL must use http:// or https://".into());
            }
        }
        let required = env_flag("CRAI_ELASTICSEARCH_REQUIRED");
        if required && endpoint.is_none() {
            return Err(
                "CRAI_ELASTICSEARCH_REQUIRED is enabled but CRAI_ELASTICSEARCH_URL is unset".into(),
            );
        }
        let timeout_secs = env::var("CRAI_ELASTICSEARCH_TIMEOUT_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| (1..=60).contains(value))
            .unwrap_or(5);
        let ttl_secs = env::var("CRAI_COGNITIVE_WORKSPACE_TTL_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| (60..=604_800).contains(value))
            .unwrap_or(21_600);
        let index_prefix = env::var("CRAI_ELASTICSEARCH_INDEX_PREFIX")
            .unwrap_or_else(|_| "crai-workspace-v1".to_string())
            .to_ascii_lowercase();
        if index_prefix.is_empty()
            || !index_prefix.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
            })
        {
            return Err("CRAI_ELASTICSEARCH_INDEX_PREFIX contains invalid characters".into());
        }
        let basic_auth = match (
            env::var("CRAI_ELASTICSEARCH_USERNAME").ok(),
            env::var("CRAI_ELASTICSEARCH_PASSWORD").ok(),
        ) {
            (Some(username), Some(password)) if !username.is_empty() => Some((username, password)),
            (None, None) => None,
            _ => {
                return Err(
                    "Set both CRAI_ELASTICSEARCH_USERNAME and CRAI_ELASTICSEARCH_PASSWORD".into(),
                )
            }
        };
        let client = Client::builder()
            .timeout(Duration::from_secs(timeout_secs))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .map_err(|error| format!("Elasticsearch HTTP client initialization failed: {error}"))?;

        Ok(Self {
            client,
            endpoint,
            api_key: env::var("CRAI_ELASTICSEARCH_API_KEY").ok(),
            basic_auth,
            index_prefix,
            ttl: Duration::from_secs(ttl_secs),
            required,
            bulk_slots: Arc::new(Semaphore::new(MAX_IN_FLIGHT_BULK_REQUESTS)),
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.endpoint.is_some()
    }

    pub fn is_required(&self) -> bool {
        self.required
    }

    fn index_name(&self, kind: WorkspaceIndex) -> String {
        format!("{}-{}", self.index_prefix, kind.suffix())
    }

    fn authenticated(&self, request: RequestBuilder) -> RequestBuilder {
        if let Some(api_key) = self.api_key.as_deref() {
            request.header("Authorization", format!("ApiKey {api_key}"))
        } else if let Some((username, password)) = self.basic_auth.as_ref() {
            request.basic_auth(username, Some(password))
        } else {
            request
        }
    }

    fn url(&self, path: &str) -> Result<String, String> {
        let endpoint = self
            .endpoint
            .as_deref()
            .ok_or_else(|| "Elasticsearch workspace is disabled".to_string())?;
        Ok(format!("{endpoint}/{}", path.trim_start_matches('/')))
    }

    async fn ensure_index(&self, kind: WorkspaceIndex) -> Result<(), String> {
        let index = self.index_name(kind);
        let url = self.url(&index)?;
        let head = self
            .authenticated(self.client.head(&url))
            .send()
            .await
            .map_err(|error| format!("Elasticsearch index probe failed ({index}): {error}"))?;
        if head.status().is_success() {
            return Ok(());
        }
        if head.status() != StatusCode::NOT_FOUND {
            return Err(format!(
                "Elasticsearch index probe failed ({index}): HTTP {}",
                head.status()
            ));
        }
        let response = self
            .authenticated(self.client.put(&url))
            .json(&json!({
                "settings": {
                    "number_of_shards": 1,
                    "number_of_replicas": 0,
                    "refresh_interval": "5s"
                },
                "mappings": {
                    "dynamic": true,
                    "properties": {
                        "workspace_id": { "type": "keyword" },
                        "execution_id": { "type": "keyword" },
                        "record_kind": { "type": "keyword" },
                        "claim_id": { "type": "keyword" },
                        "temporary_payload": { "type": "boolean" },
                        "created_at_unix": { "type": "long" },
                        "lease_expires_at_unix": { "type": "long" },
                        "content": { "type": "text" },
                        "title": { "type": "text" },
                        "source_id": { "type": "keyword" },
                        "project_id": { "type": "keyword" },
                        "metadata": { "type": "object", "dynamic": true }
                    }
                }
            }))
            .send()
            .await
            .map_err(|error| format!("Elasticsearch index creation failed ({index}): {error}"))?;
        if response.status().is_success() {
            return Ok(());
        }
        // Another CRAI process may have created the shared index after our HEAD.
        let status = response.status();
        let body = read_response_prefix_limited(response, MAX_ERROR_RESPONSE_BYTES).await;
        if status == StatusCode::BAD_REQUEST && body.contains("resource_already_exists_exception") {
            return Ok(());
        }
        Err(format!(
            "Elasticsearch index creation failed ({index}): HTTP {status}: {body}"
        ))
    }

    pub async fn initialize(self: &Arc<Self>) -> Result<(), String> {
        if !self.is_enabled() {
            if self.required {
                return Err("Elasticsearch is required but no endpoint is configured".into());
            }
            return Ok(());
        }
        let health_url = self.url("_cluster/health")?;
        let health = self
            .authenticated(self.client.get(&health_url))
            .send()
            .await
            .map_err(|error| format!("Elasticsearch is unavailable: {error}"))?;
        if !health.status().is_success() {
            return Err(format!(
                "Elasticsearch health check failed: HTTP {}",
                health.status()
            ));
        }
        for kind in WORKSPACE_INDEX_KINDS {
            self.ensure_index(kind).await?;
        }
        let reclaimed = self.reclaim_expired().await?;
        if reclaimed > 0 {
            eprintln!("Cognitive Workspace recovery reclaimed {reclaimed} expired records.");
        }
        let recovered_tasks = self.reclaim_expired_tasks(500).await?;
        let acknowledged_tasks = self.cleanup_acknowledged_tasks(500).await?;
        if recovered_tasks > 0 || acknowledged_tasks > 0 {
            eprintln!(
                "Task Workspace startup recovery failed {recovered_tasks} expired tasks and removed {acknowledged_tasks} acknowledged tasks."
            );
        }

        Ok(())
    }

    pub async fn create_workspace(
        self: &Arc<Self>,
        execution_id: String,
    ) -> Result<WorkspaceLease, String> {
        let workspace_id = Uuid::new_v4().to_string();
        if self.is_enabled() {
            self.index_records(
                WorkspaceIndex::Metadata,
                &workspace_id,
                &execution_id,
                vec![json!({
                    "record_kind": "workspace_created",
                    "source_id": execution_id,
                    "title": "Ephemeral Cognitive Workspace",
                    "content": "Execution-scoped temporary workspace",
                    "workspace_state": "active",
                    "active_task_admissions": [],
                    "cleanup_requested": false,
                    "metadata": { "state": "active" }
                })],
            )
            .await?;
            self.refresh_index(WorkspaceIndex::Metadata).await?;
        }
        let heartbeat_interval = self.ttl.div_f32(3.0).max(Duration::from_secs(10));
        let manager = self.clone();
        let heartbeat_workspace_id = workspace_id.clone();
        let heartbeat_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(heartbeat_interval);
            interval.tick().await;
            loop {
                interval.tick().await;
                if let Err(error) = manager.heartbeat_workspace(&heartbeat_workspace_id).await {
                    eprintln!(
                        "Cognitive Workspace heartbeat failed for {heartbeat_workspace_id}: {error}"
                    );
                }
            }
        });
        Ok(WorkspaceLease {
            manager: self.clone(),
            workspace_id,
            execution_id,
            heartbeat_task: Some(heartbeat_task),
        })
    }

    async fn index_records(
        &self,
        kind: WorkspaceIndex,
        workspace_id: &str,
        execution_id: &str,
        records: impl IntoIterator<Item = Value>,
    ) -> Result<usize, String> {
        if !self.is_enabled() {
            return Ok(0);
        }

        let index = self.index_name(kind);
        // Keep only a bounded batch in the serializer and cap concurrent Bulk
        // requests across all executions sharing this WorkspaceManager.
        let url = self.url("_bulk?refresh=false")?;
        // Reserve a global ingestion slot before consuming the iterator. Slow
        // Elasticsearch therefore pauses readers instead of accumulating
        // serialized batches in callers waiting for a request slot.
        let _bulk_permit = self
            .bulk_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "Elasticsearch Bulk admission is closed".to_string())?;
        let mut input = records.into_iter();
        let mut indexed = 0usize;
        let mut consumed = 0usize;
        let mut seen = std::collections::HashSet::with_capacity(MAX_RECORDS_PER_WRITE);
        let mut exhausted = false;
        let mut batch = Vec::<BulkItem>::with_capacity(MAX_BULK_BATCH);
        let mut batch_bytes = 0usize;

        loop {
            while batch.len() < MAX_BULK_BATCH && !exhausted {
                if consumed >= MAX_RECORDS_PER_WRITE {
                    if input.next().is_some() {
                        return Err(format!(
                            "Workspace write exceeds the {MAX_RECORDS_PER_WRITE} record limit"
                        ));
                    }
                    exhausted = true;
                    break;
                }
                let Some(mut record) = input.next() else {
                    exhausted = true;
                    break;
                };
                consumed += 1;
                validate_workspace_record_count(consumed)?;
                let id = workspace_record_id(workspace_id, &record);
                let duplicate_key = workspace_record_dedup_key(&id, &record);
                if duplicate_key
                    .as_ref()
                    .is_some_and(|key| !seen.insert(key.clone()))
                {
                    continue;
                }
                if !record.is_object() {
                    record = json!({ "content": record.to_string() });
                }
                let object = record
                    .as_object_mut()
                    .expect("workspace record is an object");
                object.insert("workspace_id".into(), json!(workspace_id));
                object.insert("execution_id".into(), json!(execution_id));
                let now = unix_time();
                object.insert("created_at_unix".into(), json!(now));
                object.insert(
                    "lease_expires_at_unix".into(),
                    json!(lease_expires_at(now, self.ttl)),
                );

                let source = serde_json::to_vec(&record)
                    .map_err(|error| format!("Workspace record serialization failed: {error}"))?;
                validate_workspace_record_size(source.len())?;
                let action = serde_json::to_vec(&json!({
                    "index": { "_index": index, "_id": id }
                }))
                .map_err(|error| error.to_string())?;
                let item_bytes = action.len().saturating_add(source.len()).saturating_add(2);
                if item_bytes > MAX_BULK_REQUEST_BYTES {
                    return Err("Workspace record exceeds the Bulk request byte budget".into());
                }

                if !batch.is_empty()
                    && batch_bytes.saturating_add(item_bytes) > MAX_BULK_REQUEST_BYTES
                {
                    // Keep the current item for the next batch. It has already
                    // been serialized once, so append it after the ACK below.
                    let current = BulkItem { action, source };
                    indexed += self.send_bulk_batch(&url, &mut batch).await?;
                    batch.push(current);
                    batch_bytes = item_bytes;
                    break;
                }

                batch_bytes = batch_bytes.saturating_add(item_bytes);
                batch.push(BulkItem { action, source });
            }

            if !batch.is_empty() {
                indexed += self.send_bulk_batch(&url, &mut batch).await?;
                batch_bytes = 0;
            }
            if exhausted {
                break;
            }
        }

        Ok(indexed)
    }

    async fn send_bulk_batch(&self, url: &str, batch: &mut Vec<BulkItem>) -> Result<usize, String> {
        let pending = std::mem::take(batch);
        let (mut body, mut item_ranges) = bulk_body_from_items(pending);
        let mut pending_count = item_ranges.len();
        let mut indexed = 0usize;

        for attempt in 0..=MAX_BULK_RETRIES {
            if pending_count == 0 {
                break;
            }

            let response = self
                .authenticated(self.client.post(url))
                .header("Content-Type", "application/x-ndjson")
                // Bytes clones share the same immutable allocation. A transport
                // retry therefore does not rebuild or duplicate the whole body.
                .body(body.clone())
                .send()
                .await;

            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    if attempt == MAX_BULK_RETRIES {
                        return Err(format!(
                            "Elasticsearch bulk indexing failed after {} attempts: {error}",
                            MAX_BULK_RETRIES + 1
                        ));
                    }
                    tokio::time::sleep(Duration::from_millis(100u64 << attempt)).await;
                    continue;
                }
            };

            let status = response.status();
            if !status.is_success() {
                let payload = read_response_prefix_limited(response, 64 * 1024).await;
                if attempt == MAX_BULK_RETRIES {
                    return Err(format!(
                        "Elasticsearch bulk indexing failed after {} attempts: HTTP {status}: {payload}",
                        MAX_BULK_RETRIES + 1
                    ));
                }
                if !(status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS) {
                    return Err(format!(
                        "Elasticsearch bulk indexing rejected the request: HTTP {status}: {payload}"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(100u64 << attempt)).await;
                continue;
            }

            let status = response.status();
            if response
                .content_length()
                .is_some_and(|length| length > MAX_WORKSPACE_RESPONSE_BYTES as u64)
            {
                return Err(format!(
                    "Elasticsearch Bulk response exceeds {MAX_WORKSPACE_RESPONSE_BYTES} bytes"
                ));
            }
            let mut response = response;
            let mut response_bytes = Vec::with_capacity(
                response
                    .content_length()
                    .unwrap_or(0)
                    .min(MAX_WORKSPACE_RESPONSE_BYTES as u64) as usize,
            );
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|error| format!("Elasticsearch Bulk response read failed: {error}"))?
            {
                if !append_bounded_response_chunk(
                    &mut response_bytes,
                    &chunk,
                    MAX_WORKSPACE_RESPONSE_BYTES,
                ) {
                    return Err(format!(
                        "Elasticsearch Bulk response exceeds {MAX_WORKSPACE_RESPONSE_BYTES} bytes"
                    ));
                }
            }
            let payload: Value = serde_json::from_slice(&response_bytes)
                .map_err(|error| format!("Elasticsearch bulk response was invalid: {error}"))?;
            drop(response_bytes);
            if !status.is_success() {
                return Err(format!("Elasticsearch Bulk request failed: HTTP {status}"));
            }
            let success_flags = bulk_item_success_flags(&payload, pending_count)?;
            let (failed_body, failed_ranges, succeeded) =
                retain_failed_bulk_items(&body, &item_ranges, &success_flags)?;
            indexed += succeeded;

            if failed_ranges.is_empty() {
                break;
            }
            if attempt == MAX_BULK_RETRIES {
                return Err(format!(
                    "Elasticsearch rejected {} Bulk item(s) after {} attempts",
                    failed_ranges.len(),
                    MAX_BULK_RETRIES + 1
                ));
            }
            // Drop the acknowledged batch body and keep only failed item bytes.
            body = failed_body;
            item_ranges = failed_ranges;
            pending_count = item_ranges.len();
            tokio::time::sleep(Duration::from_millis(100u64 << attempt)).await;
        }

        Ok(indexed)
    }

    pub(crate) async fn refresh_index(&self, kind: WorkspaceIndex) -> Result<(), String> {
        let url = self.url(&format!("{}/_refresh", self.index_name(kind)))?;
        let response = self
            .authenticated(self.client.post(&url))
            .send()
            .await
            .map_err(|error| format!("Elasticsearch workspace refresh failed: {error}"))?;
        if !response.status().is_success() {
            let status = response.status();
            let body = read_response_prefix_limited(response, 64 * 1024).await;
            return Err(format!(
                "Elasticsearch workspace refresh failed: HTTP {status}: {body}"
            ));
        }
        Ok(())
    }

    async fn search(
        &self,
        kind: WorkspaceIndex,
        workspace_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Value>, String> {
        if !self.is_enabled() || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        if query.len() > MAX_QUERY_BYTES {
            return Err(format!(
                "Workspace search query exceeds {MAX_QUERY_BYTES} bytes"
            ));
        }
        let url = self.url(&format!("{}/_search", self.index_name(kind)))?;
        let response = self
            .authenticated(self.client.post(&url))
            .json(&json!({
                "size": limit.clamp(1, MAX_SEARCH_SIZE),
                "track_total_hits": false,
                "query": {
                    "bool": {
                        "filter": [{ "term": { "workspace_id": workspace_id } }],
                        "must": [{
                            "multi_match": {
                                "query": query,
                                "fields": ["title^2", "content", "metadata.*"],
                                "type": "best_fields",
                                "lenient": true
                            }
                        }]
                    }
                },
                "_source": [
                    "workspace_id", "execution_id", "record_kind", "title", "content",
                    "source_id", "project_id", "claim_id", "temporary_payload", "metadata",
                    "created_at_unix", "lease_expires_at_unix"
                ]
            }))
            .send()
            .await
            .map_err(|error| format!("Elasticsearch workspace search failed: {error}"))?;
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_WORKSPACE_RESPONSE_BYTES as u64)
        {
            return Err(format!(
                "Elasticsearch workspace search response exceeds {MAX_WORKSPACE_RESPONSE_BYTES} bytes"
            ));
        }
        let mut response = response;
        let mut response_bytes = Vec::with_capacity(
            response
                .content_length()
                .unwrap_or(0)
                .min(MAX_WORKSPACE_RESPONSE_BYTES as u64) as usize,
        );
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("Elasticsearch search response read failed: {error}"))?
        {
            if !append_bounded_response_chunk(
                &mut response_bytes,
                &chunk,
                MAX_WORKSPACE_RESPONSE_BYTES,
            ) {
                return Err(format!(
                    "Elasticsearch workspace search response exceeds {MAX_WORKSPACE_RESPONSE_BYTES} bytes"
                ));
            }
        }
        let mut payload: Value = serde_json::from_slice(&response_bytes)
            .map_err(|error| format!("Elasticsearch search response was invalid: {error}"))?;
        drop(response_bytes);
        if !status.is_success() {
            return Err(format!(
                "Elasticsearch workspace search failed: HTTP {status}: {payload}"
            ));
        }
        let hits = payload
            .pointer_mut("/hits/hits")
            .and_then(Value::as_array_mut)
            .map(|hits| {
                hits.drain(..)
                    .filter_map(|mut hit| hit.as_object_mut()?.remove("_source"))
                    .collect()
            })
            .unwrap_or_default();
        Ok(hits)
    }

    async fn find_workspace_id(&self, execution_id: &str) -> Result<Option<String>, String> {
        if !self.is_enabled() {
            return Ok(None);
        }
        let url = self.url(&format!(
            "{}/_search",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response = self
            .authenticated(self.client.post(&url))
            .json(&json!({
                "size": 1,
                "track_total_hits": false,
                "sort": [{ "created_at_unix": { "order": "desc" } }],
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "execution_id": execution_id } },
                            { "term": { "record_kind": "workspace_created" } }
                        ]
                    }
                },
                "_source": ["workspace_id"]
            }))
            .send()
            .await
            .map_err(|error| format!("Workspace lookup failed: {error}"))?;
        let status = response.status();
        let payload: Value = response
            .json()
            .await
            .map_err(|error| format!("Workspace lookup response was invalid: {error}"))?;
        if !status.is_success() {
            return Err(format!("Workspace lookup failed: HTTP {status}: {payload}"));
        }
        Ok(payload
            .pointer("/hits/hits/0/_source/workspace_id")
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    /// Persist a versioned Agent/LLM task in the execution-scoped Elasticsearch workspace.
    /// Elasticsearch create semantics make task IDs immutable and prevent overwriting.
    pub async fn enqueue_task(
        &self,
        execution_id: &str,
        task: &crate::task_protocol::TaskEnvelope,
    ) -> Result<(), String> {
        task.validate()?;
        if task.status != crate::task_protocol::TaskStatus::Pending {
            return Err("Task Workspace accepts only pending tasks".into());
        }
        if !self.is_enabled() {
            return Err("Elasticsearch Task Workspace is disabled".into());
        }
        let workspace_id = self
            .find_workspace_id(execution_id)
            .await?
            .ok_or_else(|| format!("No active workspace for execution {execution_id}"))?;
        let metadata_id = self
            .find_workspace_metadata_id(&workspace_id, execution_id)
            .await?
            .ok_or_else(|| format!("Workspace metadata is missing for execution {execution_id}"))?;
        let admission_id = Uuid::new_v4().to_string();
        if let Err(error) = self
            .reserve_task_admission(&metadata_id, &admission_id)
            .await
        {
            // The reservation request may have reached Elasticsearch even if
            // its response was lost. A token-specific release is idempotent.
            let _ = self
                .release_task_admission(&metadata_id, &admission_id)
                .await;
            return Err(error);
        }

        // The admission reservation and Closing Fence are serialized by one
        // Elasticsearch document update. Cleanup cannot pass the fence while
        // this reservation is outstanding.
        let enqueue_result = async {
            let mut record = json!({
                "record_kind": "agent_task",
                "source_id": task.task_id,
                "execution_id": execution_id,
                "task": task,
                "status": "pending",
                "attempt": task.attempt,
                "lease_owner": null,
                "lease_expires_at_unix_ms": null,
                "result": null,
                "error": null,
                "acknowledged_at_unix_ms": null,
                "delete_after_unix": null
            });
            let object = record
                .as_object_mut()
                .ok_or_else(|| "Task Workspace record must be a JSON object".to_string())?;
            object.insert("workspace_id".into(), json!(workspace_id));
            let now = unix_time();
            object.insert("created_at_unix".into(), json!(now));
            object.insert(
                "lease_expires_at_unix".into(),
                json!(lease_expires_at(now, self.ttl)),
            );
            let id = workspace_record_id(&workspace_id, &record);
            let url = self.url(&format!(
                "{}/_create/{}?refresh=true",
                self.index_name(WorkspaceIndex::Metadata),
                id
            ))?;
            let response = self
                .authenticated(self.client.put(&url))
                .json(&record)
                .send()
                .await
                .map_err(|error| format!("Task Workspace enqueue failed: {error}"))?;
            let status = response.status();
            if status == StatusCode::CONFLICT {
                let existing_url = self.url(&format!(
                    "{}/_doc/{id}",
                    self.index_name(WorkspaceIndex::Metadata)
                ))?;
                let existing: Value = self
                    .authenticated(self.client.get(&existing_url))
                    .send()
                    .await
                    .map_err(|error| format!("Task Workspace duplicate lookup failed: {error}"))?
                    .error_for_status()
                    .map_err(|error| format!("Task Workspace duplicate lookup failed: {error}"))?
                    .json()
                    .await
                    .map_err(|error| {
                        format!("Task Workspace duplicate response was invalid: {error}")
                    })?;
                let expected_task = serde_json::to_value(task).map_err(|error| {
                    format!("Task Workspace envelope serialization failed: {error}")
                })?;
                if existing.pointer("/_source/task") == Some(&expected_task) {
                    return Ok(());
                }
                return Err(format!(
                    "Task {} already exists with a different envelope",
                    task.task_id
                ));
            }
            if !status.is_success() {
                let payload = read_response_prefix_limited(response, 64 * 1024).await;
                return Err(format!(
                    "Task Workspace enqueue failed: HTTP {status}: {payload}"
                ));
            }
            Ok(())
        }
        .await;

        // Always release the reservation, including duplicate and failed
        // creates. If delivery ACK raced with this enqueue, release activates
        // the deferred Closing Fence and the finalizer checks the created task.
        let release_result = self
            .release_task_admission(&metadata_id, &admission_id)
            .await;
        if let Err(release_error) = release_result {
            return Err(match enqueue_result {
                Ok(()) => {
                    format!("Task was enqueued but admission release failed: {release_error}")
                }
                Err(enqueue_error) => {
                    format!("{enqueue_error}; admission release also failed: {release_error}")
                }
            });
        }
        if let Err(error) = self
            .try_complete_deferred_cleanup(&workspace_id, execution_id)
            .await
        {
            eprintln!("Deferred Workspace cleanup check failed for {execution_id}: {error}");
        }
        enqueue_result
    }

    async fn find_workspace_metadata_id(
        &self,
        workspace_id: &str,
        execution_id: &str,
    ) -> Result<Option<String>, String> {
        let url = self.url(&format!(
            "{}/_search",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response: Value = self
            .authenticated(self.client.post(&url))
            .json(&json!({
                "size": 1,
                "track_total_hits": false,
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "workspace_id": workspace_id } },
                            { "term": { "execution_id": execution_id } },
                            { "term": { "record_kind": "workspace_created" } }
                        ]
                    }
                },
                "_source": false
            }))
            .send()
            .await
            .map_err(|error| format!("Workspace metadata ID lookup failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Workspace metadata ID lookup failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Workspace metadata ID response was invalid: {error}"))?;
        Ok(response
            .pointer("/hits/hits/0/_id")
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    async fn workspace_is_expired(
        &self,
        workspace_id: &str,
        execution_id: &str,
    ) -> Result<bool, String> {
        let Some(metadata_id) = self
            .find_workspace_metadata_id(workspace_id, execution_id)
            .await?
        else {
            return Ok(false);
        };
        let url = self.url(&format!(
            "{}/_doc/{metadata_id}",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response: Value = self
            .authenticated(self.client.get(&url))
            .send()
            .await
            .map_err(|error| format!("Workspace state lookup failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Workspace state lookup failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Workspace state response was invalid: {error}"))?;
        let source = response.get("_source").unwrap_or(&response);
        let expired_flag = source
            .get("workspace_expired")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let lease_expired = source
            .get("lease_expires_at_unix")
            .and_then(Value::as_i64)
            .is_some_and(|expires_at| expires_at <= unix_time());
        Ok(expired_flag || lease_expired)
    }

    async fn reserve_task_admission(
        &self,
        metadata_id: &str,
        admission_id: &str,
    ) -> Result<(), String> {
        let url = self.url(&format!(
            "{}/_update/{metadata_id}?retry_on_conflict=10&refresh=true",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response = self.authenticated(self.client.post(&url))
            .json(&json!({
                "script": {
                    "lang": "painless",
                    "source": "if ((ctx._source.workspace_state ?: 'active') == 'active' && ctx._source.cleanup_requested != true) { List admissions = ctx._source.active_task_admissions; if (admissions == null) { admissions = new ArrayList(); ctx._source.active_task_admissions = admissions; } if (!admissions.contains(params.admission_id)) { admissions.add(params.admission_id); } } else { ctx.op = 'noop'; }",
                    "params": { "admission_id": admission_id }
                }
            }))
            .send()
            .await
            .map_err(|error| format!("Workspace task admission reservation request failed: {error}"))?;
        if !response.status().is_success() {
            let status = response.status();
            let body = read_response_prefix_limited(response, 64 * 1024).await;
            return Err(format!(
                "Workspace task admission reservation failed: HTTP {status}: {body}"
            ));
        }
        let response: Value = response
            .json()
            .await
            .map_err(|error| format!("Workspace admission response was invalid: {error}"))?;
        if response.get("result").and_then(Value::as_str) != Some("updated") {
            return Err("Workspace is closing and no longer accepts new Agent tasks".into());
        }
        Ok(())
    }

    async fn release_task_admission(
        &self,
        metadata_id: &str,
        admission_id: &str,
    ) -> Result<(), String> {
        let url = self.url(&format!(
            "{}/_update/{metadata_id}?retry_on_conflict=10&refresh=true",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response: Value = self.authenticated(self.client.post(&url))
            .json(&json!({
                "script": {
                    "lang": "painless",
                    "source": "List admissions = ctx._source.active_task_admissions; if (admissions != null) { int index = admissions.indexOf(params.admission_id); if (index >= 0) { admissions.remove(index); } } if ((ctx._source.cleanup_requested == true) && (ctx._source.active_task_admissions == null || ctx._source.active_task_admissions.isEmpty())) { ctx._source.workspace_state = (ctx._source.workspace_expired == true) ? 'expired' : 'closing'; }",
                    "params": { "admission_id": admission_id }
                }
            }))
            .send().await
            .map_err(|error| format!("Workspace task admission release failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Workspace task admission release failed: {error}"))?
            .json().await
            .map_err(|error| format!("Workspace admission release response was invalid: {error}"))?;
        if !matches!(
            response.get("result").and_then(Value::as_str),
            Some("updated" | "noop")
        ) {
            return Err("Workspace metadata disappeared before admission could be released".into());
        }
        Ok(())
    }

    /// Atomically claim the oldest pending or expired-lease task for one execution.
    /// The scripted update is the fence, so concurrent workers cannot both own a task.
    pub async fn claim_task(
        &self,
        execution_id: &str,
        worker_id: &str,
        lease: Duration,
    ) -> Result<Option<crate::task_protocol::TaskEnvelope>, String> {
        self.claim_task_inner(execution_id, worker_id, None, lease)
            .await
    }

    pub async fn claim_task_for_target(
        &self,
        execution_id: &str,
        worker_id: &str,
        target_id: &str,
        lease: Duration,
    ) -> Result<Option<crate::task_protocol::TaskEnvelope>, String> {
        if target_id.trim().is_empty() || target_id.len() > crate::task_protocol::MAX_ACTOR_ID_BYTES
        {
            return Err("Task Workspace target ID is invalid".into());
        }
        self.claim_task_inner(execution_id, worker_id, Some(target_id), lease)
            .await
    }

    async fn claim_task_inner(
        &self,
        execution_id: &str,
        worker_id: &str,
        target_id: Option<&str>,
        lease: Duration,
    ) -> Result<Option<crate::task_protocol::TaskEnvelope>, String> {
        if worker_id.trim().is_empty() || worker_id.len() > crate::task_protocol::MAX_ACTOR_ID_BYTES
        {
            return Err("Task Workspace worker ID is invalid".into());
        }
        if !self.is_enabled() {
            return Err("Elasticsearch Task Workspace is disabled".into());
        }
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(None);
        };
        if self
            .workspace_is_expired(&workspace_id, execution_id)
            .await?
        {
            return Ok(None);
        }
        let index = self.index_name(WorkspaceIndex::Metadata);
        let search_url = self.url(&format!("{index}/_search"))?;
        let now_ms = unix_time_ms();
        let mut claim_query = json!({
            "size": 32,
            "sort": [{ "created_at_unix": "asc" }, { "source_id": "asc" }],
            "_source": ["task", "status"],
            "query": {
                "bool": {
                    "filter": [
                        { "term": { "workspace_id": workspace_id } },
                        { "term": { "execution_id": execution_id } },
                        { "term": { "record_kind": "agent_task" } }
                    ],
                    "should": [
                        { "term": { "status": "pending" } },
                        {
                            "bool": {
                                "filter": [
                                    { "terms": { "status": ["claimed", "processing"] } },
                                    { "range": { "lease_expires_at_unix_ms": { "lte": now_ms } } }
                                ]
                            }
                        }
                    ],
                    "minimum_should_match": 1
                }
            }
        });
        if let Some(target_id) = target_id {
            claim_query["query"]["bool"]["filter"]
                .as_array_mut()
                .ok_or_else(|| "Task Workspace claim filter is invalid".to_string())?
                .push(json!({"term":{"task.target_id.keyword":target_id}}));
        }
        let candidates: Value = self
            .authenticated(self.client.post(&search_url))
            .json(&claim_query)
            .send()
            .await
            .map_err(|error| format!("Task Workspace claim search failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Task Workspace claim search failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Task Workspace claim response was invalid: {error}"))?;
        let hits = candidates
            .pointer("/hits/hits")
            .and_then(Value::as_array)
            .ok_or_else(|| "Task Workspace claim response has no hits array".to_string())?;
        let lease_ms = i64::try_from(lease.as_millis())
            .unwrap_or(i64::MAX)
            .clamp(1_000, 3_600_000);
        for hit in hits {
            let id = hit
                .get("_id")
                .and_then(Value::as_str)
                .ok_or_else(|| "Task Workspace candidate has no document ID".to_string())?;
            let mut task: crate::task_protocol::TaskEnvelope = serde_json::from_value(
                hit.pointer("/_source/task")
                    .cloned()
                    .ok_or_else(|| "Task Workspace candidate has no envelope".to_string())?,
            )
            .map_err(|error| format!("Task Workspace envelope was invalid: {error}"))?;
            let retry = hit.pointer("/_source/status").and_then(Value::as_str) != Some("pending");
            if task.is_deadline_expired(now_ms) || (retry && task.attempt >= task.max_attempts) {
                continue;
            }
            let update_url = self.url(&format!(
                "{index}/_update/{id}?retry_on_conflict=3&refresh=false"
            ))?;
            let response: Value = self.authenticated(self.client.post(&update_url))
                .json(&json!({
                    "script": {
                        "lang": "painless",
                        "source": "if ((ctx._source.status == 'pending' || ((ctx._source.status == 'claimed' || ctx._source.status == 'processing') && (ctx._source.lease_expires_at_unix_ms ?: 0) <= params.now)) && ctx._source.task.deadline_at_unix_ms > params.now && (ctx._source.status == 'pending' || ctx._source.attempt < ctx._source.task.max_attempts)) { if (ctx._source.status != 'pending') { ctx._source.attempt += 1; } ctx._source.status = 'claimed'; ctx._source.lease_owner = params.owner; ctx._source.lease_expires_at_unix_ms = params.expiry; ctx._source.task.status = 'claimed'; ctx._source.task.lease_owner = params.owner; ctx._source.task.lease_expires_at_unix_ms = params.expiry; ctx._source.task.attempt = ctx._source.attempt; ctx._source.updated_at_unix_ms = params.now; } else { ctx.op = 'noop'; }",
                        "params": { "now": now_ms, "expiry": now_ms.saturating_add(lease_ms), "owner": worker_id }
                    }
                }))
                .send().await
                .map_err(|error| format!("Task Workspace claim update failed: {error}"))?
                .error_for_status()
                .map_err(|error| format!("Task Workspace claim update failed: {error}"))?
                .json().await
                .map_err(|error| format!("Task Workspace claim response was invalid: {error}"))?;
            if response.get("result").and_then(Value::as_str) == Some("updated") {
                task.status = crate::task_protocol::TaskStatus::Claimed;
                if retry {
                    task.attempt = task.attempt.saturating_add(1);
                }
                task.lease_owner = Some(worker_id.to_owned());
                task.lease_expires_at_unix_ms = Some(now_ms.saturating_add(lease_ms));
                return Ok(Some(task));
            }
        }
        Ok(None)
    }

    /// Fail tasks whose deadlines expired or whose final lease expired after
    /// exhausting the retry budget. The update-by-query is capped per pass.
    pub async fn reclaim_expired_tasks(&self, max_docs: usize) -> Result<u64, String> {
        if !self.is_enabled() {
            return Ok(0);
        }
        let max_docs = max_docs.clamp(1, 5_000);
        let now_ms = unix_time_ms();
        let now_secs = unix_time();
        let url = self.url(&format!(
            "{}/_update_by_query?conflicts=proceed&refresh=true&max_docs={max_docs}",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response: Value = self
            .authenticated(self.client.post(&url))
            .json(&json!({
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "record_kind": "agent_task" } },
                            { "terms": { "status": ["pending", "claimed", "processing"] } }
                        ],
                        "should": [
                            { "range": { "task.deadline_at_unix_ms": { "lte": now_ms } } },
                            {
                                "bool": {
                                    "filter": [
                                        { "terms": { "status": ["claimed", "processing"] } },
                                        { "range": { "lease_expires_at_unix_ms": { "lte": now_ms } } }
                                    ]
                                }
                            },
                            {
                                "bool": {
                                    "filter": [
                                        { "term": { "status": "pending" } },
                                        { "range": { "lease_expires_at_unix": { "lte": now_secs } } }
                                    ]
                                }
                            }
                        ],
                        "minimum_should_match": 1
                    }
                },
                "script": {
                    "lang": "painless",
                    "source": "boolean deadline = ctx._source.task.deadline_at_unix_ms <= params.now; boolean leaseExpired = (ctx._source.status == 'claimed' || ctx._source.status == 'processing') && (ctx._source.lease_expires_at_unix_ms ?: 0) <= params.now; boolean workspaceExpired = (ctx._source.lease_expires_at_unix ?: params.now_seconds + 1) <= params.now_seconds; boolean pendingOrphan = workspaceExpired && ctx._source.status == 'pending'; boolean expiredWorkerOrphan = workspaceExpired && leaseExpired; boolean exhausted = leaseExpired && ctx._source.attempt >= ctx._source.task.max_attempts; if (deadline || pendingOrphan || expiredWorkerOrphan || exhausted) { String code = deadline ? 'deadline_exceeded' : ((pendingOrphan || expiredWorkerOrphan) ? 'workspace_expired' : 'lease_expired'); String message = deadline ? 'task deadline expired' : ((pendingOrphan || expiredWorkerOrphan) ? 'execution workspace expired before task completion' : 'task lease expired and retry budget is exhausted'); Map error = ['code': code, 'message': message, 'retryable': false]; ctx._source.status = 'failed'; ctx._source.error = error; ctx._source.finished_at_unix_ms = params.now; ctx._source.lease_owner = null; ctx._source.lease_expires_at_unix_ms = null; ctx._source.task.status = 'failed'; ctx._source.task.error = error; ctx._source.task.lease_owner = null; ctx._source.task.lease_expires_at_unix_ms = null; } else { ctx.op = 'noop'; }",
                    "params": { "now": now_ms, "now_seconds": now_secs }
                }
            }))
            .send()
            .await
            .map_err(|error| format!("Task Workspace lease recovery failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Task Workspace lease recovery failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Task Workspace lease recovery response was invalid: {error}"))?;
        Ok(response.get("updated").and_then(Value::as_u64).unwrap_or(0))
    }

    /// Read current task state so a leased worker can observe cancellation requests.
    pub async fn task_status(
        &self,
        execution_id: &str,
        task_id: &str,
    ) -> Result<Option<Value>, String> {
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(None);
        };
        let id = workspace_record_id(
            &workspace_id,
            &json!({
                "record_kind": "agent_task", "source_id": task_id
            }),
        );
        let url = self.url(&format!(
            "{}/_doc/{id}",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response = self
            .authenticated(self.client.get(&url))
            .send()
            .await
            .map_err(|error| format!("Task Workspace status lookup failed: {error}"))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let response: Value = response
            .error_for_status()
            .map_err(|error| format!("Task Workspace status lookup failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Task Workspace status response was invalid: {error}"))?;
        Ok(response.get("_source").cloned())
    }

    /// Cancel pending tasks immediately and signal active lease owners without
    /// racing their claim. A worker observes the signal through task_status.
    pub async fn request_task_cancellation(
        &self,
        execution_id: &str,
        task_id: &str,
    ) -> Result<bool, String> {
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(false);
        };
        let id = workspace_record_id(
            &workspace_id,
            &json!({
                "record_kind": "agent_task", "source_id": task_id
            }),
        );
        let index = self.index_name(WorkspaceIndex::Metadata);
        let url = self.url(&format!(
            "{index}/_update/{id}?retry_on_conflict=3&refresh=false"
        ))?;
        let now_ms = unix_time_ms();
        let response: Value = self.authenticated(self.client.post(&url))
            .json(&json!({
                "script": {
                    "lang": "painless",
                    "source": "if (ctx._source.status == 'pending') { Map error = ['code': 'cancelled', 'message': 'task was cancelled before claim', 'retryable': false]; ctx._source.status = 'cancelled'; ctx._source.error = error; ctx._source.finished_at_unix_ms = params.now; ctx._source.task.status = 'cancelled'; ctx._source.task.error = error; ctx._source.task.cancel_requested_at_unix_ms = params.now; ctx._source.task.lease_owner = null; ctx._source.task.lease_expires_at_unix_ms = null; } else if (ctx._source.status == 'claimed' || ctx._source.status == 'processing') { ctx._source.task.cancel_requested_at_unix_ms = ctx._source.task.cancel_requested_at_unix_ms ?: params.now; ctx._source.cancel_requested_at_unix_ms = ctx._source.task.cancel_requested_at_unix_ms; } else { ctx.op = 'noop'; }",
                    "params": { "now": now_ms }
                }
            }))
            .send().await
            .map_err(|error| format!("Task Workspace cancellation failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Task Workspace cancellation failed: {error}"))?
            .json().await
            .map_err(|error| format!("Task Workspace cancellation response was invalid: {error}"))?;
        Ok(response.get("result").and_then(Value::as_str) == Some("updated"))
    }

    /// Store a result only while the caller still owns its unexpired lease.
    pub async fn finish_task(
        &self,
        execution_id: &str,
        task_id: &str,
        worker_id: &str,
        result: Result<Value, crate::task_protocol::TaskError>,
    ) -> Result<bool, String> {
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(false);
        };
        let id = workspace_record_id(
            &workspace_id,
            &json!({
                "record_kind": "agent_task", "source_id": task_id
            }),
        );
        let index = self.index_name(WorkspaceIndex::Metadata);
        let url = self.url(&format!(
            "{index}/_update/{id}?retry_on_conflict=3&refresh=true"
        ))?;
        let (status, value, error) = match result {
            Ok(value) => ("succeeded", Some(value), None),
            Err(error) if error.code == crate::task_protocol::TaskErrorCode::Cancelled => {
                ("cancelled", None, Some(error))
            }
            Err(error) => ("failed", None, Some(error)),
        };
        let response: Value = self.authenticated(self.client.post(&url))
            .json(&json!({
                "script": {
                    "lang": "painless",
                    "source": "if ((ctx._source.status == 'claimed' || ctx._source.status == 'processing') && ctx._source.lease_owner == params.owner && ctx._source.lease_expires_at_unix_ms > params.now) { if (ctx._source.task.cancel_requested_at_unix_ms != null) { Map cancelled = ['code': 'cancelled', 'message': 'task cancellation was requested by its requester', 'retryable': false]; ctx._source.status = 'cancelled'; ctx._source.result = null; ctx._source.error = cancelled; ctx._source.task.status = 'cancelled'; ctx._source.task.error = cancelled; } else { ctx._source.status = params.status; ctx._source.result = params.result; ctx._source.error = params.error; ctx._source.task.status = params.status; ctx._source.task.error = params.error; } ctx._source.finished_at_unix_ms = params.now; ctx._source.lease_owner = null; ctx._source.lease_expires_at_unix_ms = null; ctx._source.task.lease_owner = null; ctx._source.task.lease_expires_at_unix_ms = null; } else { ctx.op = 'noop'; }",
                    "params": {
                        "owner": worker_id, "now": unix_time_ms(), "status": status,
                        "result": value, "error": error
                    }
                }
            }))
            .send().await
            .map_err(|error| format!("Task Workspace result update failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Task Workspace result update failed: {error}"))?
            .json().await
            .map_err(|error| format!("Task Workspace result response was invalid: {error}"))?;
        let updated = response.get("result").and_then(Value::as_str) == Some("updated");
        if updated {
            if let Err(error) = self
                .try_complete_deferred_cleanup(&workspace_id, execution_id)
                .await
            {
                eprintln!("Deferred Workspace cleanup after task completion failed for {execution_id}: {error}");
            }
        }
        Ok(updated)
    }

    /// Retain acknowledged results for an explicit audit window before cleanup.
    pub async fn acknowledge_task(
        &self,
        execution_id: &str,
        task_id: &str,
        retention: Duration,
    ) -> Result<bool, String> {
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(false);
        };
        let id = workspace_record_id(
            &workspace_id,
            &json!({
                "record_kind": "agent_task", "source_id": task_id
            }),
        );
        let index = self.index_name(WorkspaceIndex::Metadata);
        let url = self.url(&format!(
            "{index}/_update/{id}?retry_on_conflict=3&refresh=false"
        ))?;
        let now_ms = unix_time_ms();
        let retention_secs = retention.as_secs().min(i64::MAX as u64) as i64;
        let response: Value = self.authenticated(self.client.post(&url))
            .json(&json!({
                "script": {
                    "lang": "painless",
                    "source": "if (ctx._source.status == 'succeeded' || ctx._source.status == 'failed' || ctx._source.status == 'cancelled') { ctx._source.status = 'acknowledged'; ctx._source.acknowledged_at_unix_ms = params.now; ctx._source.delete_after_unix = (params.now / 1000) + params.retention; ctx._source.task.status = 'acknowledged'; ctx._source.task.acknowledged_at_unix_ms = params.now; } else { ctx.op = 'noop'; }",
                    "params": { "now": now_ms, "retention": retention_secs }
                }
            }))
            .send().await
            .map_err(|error| format!("Task Workspace acknowledgement failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Task Workspace acknowledgement failed: {error}"))?
            .json().await
            .map_err(|error| format!("Task Workspace acknowledgement response was invalid: {error}"))?;
        Ok(response.get("result").and_then(Value::as_str) == Some("updated"))
    }

    /// Delete a bounded batch of ACKed task results after their retention window.
    pub async fn cleanup_acknowledged_tasks(&self, max_docs: usize) -> Result<u64, String> {
        if !self.is_enabled() {
            return Ok(0);
        }
        let max_docs = max_docs.clamp(1, 5_000);
        let url = self.url(&format!(
            "{}/_delete_by_query?conflicts=proceed&refresh=false&max_docs={max_docs}",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response: Value = self
            .authenticated(self.client.post(&url))
            .json(&json!({
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "record_kind": "agent_task" } },
                            { "term": { "status": "acknowledged" } },
                            { "range": { "delete_after_unix": { "lte": unix_time() } } }
                        ]
                    }
                }
            }))
            .send()
            .await
            .map_err(|error| format!("Task Workspace cleanup failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Task Workspace cleanup failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Task Workspace cleanup response was invalid: {error}"))?;
        Ok(response.get("deleted").and_then(Value::as_u64).unwrap_or(0))
    }

    /// Remove an execution-scoped workspace only after the client has
    /// acknowledged receipt of the final response. Active Agent tasks prevent
    /// eager deletion; the normal TTL reclaimer remains the crash/disconnect fallback.
    pub async fn cleanup_execution_after_delivery(
        &self,
        execution_id: &str,
    ) -> Result<usize, String> {
        if !self.is_enabled() {
            return Ok(0);
        }
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(0);
        };
        let Some(metadata_id) = self
            .find_workspace_metadata_id(&workspace_id, execution_id)
            .await?
        else {
            return Ok(0);
        };
        let fence_url = self.url(&format!(
            "{}/_update/{metadata_id}?retry_on_conflict=10&refresh=true",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let fence: Value = self.authenticated(self.client.post(&fence_url))
            .json(&json!({
                "script": {
                    "lang": "painless",
                    "source": "ctx._source.cleanup_requested = true; if (ctx._source.active_task_admissions == null || ctx._source.active_task_admissions.isEmpty()) { ctx._source.workspace_state = 'closing'; }"
                }
            }))
            .send().await
            .map_err(|error| format!("Workspace cleanup fence failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Workspace cleanup fence failed: {error}"))?
            .json().await
            .map_err(|error| format!("Workspace cleanup fence response was invalid: {error}"))?;
        if fence.get("result").and_then(Value::as_str) != Some("updated") {
            return Ok(0);
        }
        self.try_complete_deferred_cleanup(&workspace_id, execution_id)
            .await
    }

    /// Complete a delivery cleanup only after all enqueue reservations have
    /// drained and every Agent task is terminal. The metadata document's
    /// Closing state rejects future admissions before this count is evaluated.
    async fn try_complete_deferred_cleanup(
        &self,
        workspace_id: &str,
        execution_id: &str,
    ) -> Result<usize, String> {
        let Some(metadata_id) = self
            .find_workspace_metadata_id(workspace_id, execution_id)
            .await?
        else {
            return Ok(0);
        };
        let metadata_url = self.url(&format!(
            "{}/_doc/{metadata_id}",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let metadata_response = self
            .authenticated(self.client.get(&metadata_url))
            .send()
            .await
            .map_err(|error| format!("Workspace cleanup metadata lookup failed: {error}"))?;

        // Deferred cleanup can be finalized concurrently by the delivery-ACK
        // path, the TTL reclaimer, or the periodic maintenance sweep. A stale
        // search hit may therefore point at metadata another worker already
        // deleted. Treat that 404 as an idempotent cleanup race and continue
        // deleting any residual records for this workspace.
        if metadata_response.status() == StatusCode::NOT_FOUND {
            return self.delete_workspace(workspace_id).await;
        }

        let metadata: Value = metadata_response
            .error_for_status()
            .map_err(|error| format!("Workspace cleanup metadata lookup failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Workspace cleanup metadata was invalid: {error}"))?;
        let source = metadata.get("_source").unwrap_or(&metadata);
        if source.get("cleanup_requested").and_then(Value::as_bool) != Some(true)
            || !matches!(
                source.get("workspace_state").and_then(Value::as_str),
                Some("closing" | "expired")
            )
            || source
                .get("active_task_admissions")
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        {
            return Ok(0);
        }

        let count_url = self.url(&format!(
            "{}/_count",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let count: Value = self
            .authenticated(self.client.post(&count_url))
            .json(&json!({
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "workspace_id": workspace_id } },
                            { "term": { "record_kind": "agent_task" } },
                            { "terms": { "status": ["pending", "claimed", "processing"] } }
                        ]
                    }
                }
            }))
            .send()
            .await
            .map_err(|error| format!("Workspace active-task check failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Workspace active-task check failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Workspace active-task response was invalid: {error}"))?;
        let active = count.get("count").and_then(Value::as_u64).unwrap_or(0);
        if active > 0 {
            return Ok(0);
        }
        let workspace_state = source
            .get("workspace_state")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if workspace_state == "closing" {
            let unresolved_claim_ids = self.unresolved_claim_ids(workspace_id).await?;
            if !unresolved_claim_ids.is_empty() {
                return self
                    .retain_unresolved_claim_workspace(
                        workspace_id,
                        &metadata_id,
                        &unresolved_claim_ids,
                    )
                    .await;
            }
        }
        self.delete_workspace(workspace_id).await
    }

    async fn unresolved_claim_ids(&self, workspace_id: &str) -> Result<Vec<String>, String> {
        let url = self.url(&format!(
            "{}/_search",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response = self
            .authenticated(self.client.post(&url))
            .json(&json!({
                "size": 64,
                "track_total_hits": false,
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "workspace_id": workspace_id } },
                            { "term": { "record_kind": "claim_decision_ledger" } }
                        ]
                    }
                },
                "_source": ["claim_id", "metadata"]
            }))
            .send()
            .await
            .map_err(|error| format!("Unresolved claim ledger lookup failed: {error}"))?;
        let status = response.status();
        let payload = read_json_response_limited(
            response,
            MAX_WORKSPACE_RESPONSE_BYTES,
            "unresolved claim ledger",
        )
        .await?;
        if !status.is_success() {
            return Err(format!(
                "Unresolved claim ledger lookup failed: HTTP {status}: {payload}"
            ));
        }
        let hits = payload
            .pointer("/hits/hits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut claim_ids = std::collections::BTreeSet::new();
        for hit in hits {
            let source = hit.get("_source").unwrap_or(&hit);
            let decision = source
                .pointer("/metadata/decision/decision")
                .or_else(|| source.pointer("/metadata/decision"));
            let unresolved = decision
                .and_then(|value| value.get("status"))
                .and_then(Value::as_str)
                .is_some_and(|status| matches!(status, "conditional" | "insufficient"));
            if unresolved {
                if let Some(claim_id) = source
                    .get("claim_id")
                    .and_then(Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                {
                    claim_ids.insert(claim_id.to_owned());
                }
            }
        }
        Ok(claim_ids.into_iter().collect())
    }

    /// Keep only unresolved claim payloads and compact ledgers after delivery
    /// ACK. Canonical source chunks and unrelated reasoning records are pruned;
    /// the normal workspace TTL reclaimer later removes the retained conflicts.
    async fn retain_unresolved_claim_workspace(
        &self,
        workspace_id: &str,
        metadata_id: &str,
        claim_ids: &[String],
    ) -> Result<usize, String> {
        validate_workspace_scope_id(workspace_id, "workspace_id")?;
        if claim_ids.is_empty() || claim_ids.len() > 64 {
            return Err("Unresolved claim retention requires 1 to 64 claim IDs".into());
        }
        for claim_id in claim_ids {
            validate_workspace_scope_id(claim_id, "claim_id")?;
        }
        let mut deleted = 0usize;
        for kind in [
            WorkspaceIndex::Documents,
            WorkspaceIndex::Evidence,
            WorkspaceIndex::Problems,
            WorkspaceIndex::AgentResults,
            WorkspaceIndex::Reasoning,
            WorkspaceIndex::Relationships,
        ] {
            let mut drained = false;
            for _batch in 0..MAX_CLAIM_CLEANUP_BATCHES {
                let url = self.url(&format!(
                    "{}/_delete_by_query?conflicts=proceed&refresh=true&max_docs=500",
                    self.index_name(kind)
                ))?;
                let response = self
                    .authenticated(self.client.post(&url))
                    .json(&json!({
                        "query": {
                            "bool": {
                                "filter": [{ "term": { "workspace_id": workspace_id } }],
                                "must_not": [{
                                    "bool": {
                                        "filter": [
                                            { "term": { "temporary_payload": true } },
                                            { "terms": { "claim_id": claim_ids } }
                                        ]
                                    }
                                }]
                            }
                        }
                    }))
                    .send()
                    .await
                    .map_err(|error| format!("Conflict workspace pruning failed: {error}"))?;
                let status = response.status();
                let payload = read_json_response_limited(
                    response,
                    MAX_WORKSPACE_RESPONSE_BYTES,
                    "conflict workspace pruning",
                )
                .await?;
                if !status.is_success()
                    || payload
                        .get("failures")
                        .and_then(Value::as_array)
                        .is_some_and(|items| !items.is_empty())
                    || payload
                        .get("version_conflicts")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        > 0
                    || payload
                        .get("timed_out")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                {
                    return Err(format!(
                        "Conflict workspace pruning failed for {}: HTTP {status}: {payload}",
                        kind.suffix()
                    ));
                }
                let removed = payload.get("deleted").and_then(Value::as_u64).unwrap_or(0);
                deleted = deleted.saturating_add(removed as usize);
                if removed < 500 {
                    drained = true;
                    break;
                }
            }
            if !drained {
                return Err(format!(
                    "Conflict workspace pruning exceeded the bounded batch budget for {}",
                    kind.suffix()
                ));
            }
        }

        let mut metadata_drained = false;
        for _batch in 0..MAX_CLAIM_CLEANUP_BATCHES {
            let metadata_url = self.url(&format!(
                "{}/_delete_by_query?conflicts=proceed&refresh=true&max_docs=500",
                self.index_name(WorkspaceIndex::Metadata)
            ))?;
            let metadata_response = self
                .authenticated(self.client.post(&metadata_url))
                .json(&json!({
                    "query": {
                        "bool": {
                            "filter": [{ "term": { "workspace_id": workspace_id } }],
                            "must_not": [{
                                "terms": {
                                    "record_kind": ["workspace_created", "claim_decision_ledger"]
                                }
                            }]
                        }
                    }
                }))
                .send()
                .await
                .map_err(|error| format!("Conflict metadata pruning failed: {error}"))?;
            let metadata_status = metadata_response.status();
            let metadata_payload = read_json_response_limited(
                metadata_response,
                MAX_WORKSPACE_RESPONSE_BYTES,
                "conflict metadata pruning",
            )
            .await?;
            if !metadata_status.is_success()
                || metadata_payload
                    .get("failures")
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty())
                || metadata_payload
                    .get("version_conflicts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    > 0
                || metadata_payload
                    .get("timed_out")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            {
                return Err(format!(
                    "Conflict metadata pruning failed: HTTP {metadata_status}: {metadata_payload}"
                ));
            }
            let removed = metadata_payload
                .get("deleted")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            deleted = deleted.saturating_add(removed as usize);
            if removed < 500 {
                metadata_drained = true;
                break;
            }
        }
        if !metadata_drained {
            return Err("Conflict metadata pruning exceeded the bounded batch budget".into());
        }

        let update_url = self.url(&format!(
            "{}/_update/{metadata_id}?retry_on_conflict=10&refresh=true",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let update_response = self
            .authenticated(self.client.post(&update_url))
            .json(&json!({
                "script": {
                    "lang": "painless",
                    "source": "ctx._source.cleanup_requested = false; ctx._source.workspace_state = 'conflict_retained'; ctx._source.conflict_retained = true; ctx._source.unresolved_claim_ids = params.claim_ids; ctx._source.conflict_retained_at_unix = params.retained_at;",
                    "params": {
                        "claim_ids": claim_ids,
                        "retained_at": unix_time()
                    }
                }
            }))
            .send()
            .await
            .map_err(|error| format!("Conflict workspace retention update failed: {error}"))?;
        let update_status = update_response.status();
        let update_payload = read_json_response_limited(
            update_response,
            MAX_ERROR_RESPONSE_BYTES,
            "conflict workspace retention update",
        )
        .await?;
        if !update_status.is_success()
            || update_payload.get("result").and_then(Value::as_str) != Some("updated")
        {
            return Err(format!(
                "Conflict workspace retention update failed: HTTP {update_status}: {update_payload}"
            ));
        }
        Ok(deleted)
    }

    async fn delete_workspace(&self, workspace_id: &str) -> Result<usize, String> {
        validate_workspace_scope_id(workspace_id, "workspace_id")?;
        let mut deleted = 0usize;
        for kind in WORKSPACE_INDEX_KINDS {
            let mut drained = false;
            for _batch in 0..MAX_CLAIM_CLEANUP_BATCHES {
                let url = self.url(&format!(
                    "{}/_delete_by_query?conflicts=proceed&refresh=true&max_docs=500",
                    self.index_name(kind)
                ))?;
                let response = self
                    .authenticated(self.client.post(&url))
                    .json(&json!({
                        "query": {
                            "term": { "workspace_id": workspace_id }
                        }
                    }))
                    .send()
                    .await
                    .map_err(|error| format!("Workspace deletion request failed: {error}"))?;
                let status = response.status();
                let payload = read_json_response_limited(
                    response,
                    MAX_WORKSPACE_RESPONSE_BYTES,
                    "workspace deletion",
                )
                .await?;
                if !status.is_success() {
                    return Err(format!(
                        "Workspace deletion failed for {}: HTTP {status}: {payload}",
                        kind.suffix()
                    ));
                }
                if payload
                    .get("failures")
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty())
                    || payload
                        .get("version_conflicts")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        > 0
                    || payload
                        .get("timed_out")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                {
                    return Err(format!(
                        "Workspace deletion was partial or timed out for {}: {payload}",
                        kind.suffix()
                    ));
                }
                let removed = payload.get("deleted").and_then(Value::as_u64).unwrap_or(0);
                deleted = deleted.saturating_add(removed as usize);
                if removed < 500 {
                    drained = true;
                    break;
                }
            }
            if !drained {
                return Err(format!(
                    "Claim workspace cleanup exceeded the bounded batch budget for {}",
                    kind.suffix()
                ));
            }
        }
        Ok(deleted)
    }

    pub async fn index_for_execution(
        &self,
        kind: WorkspaceIndex,
        execution_id: &str,
        records: Vec<Value>,
    ) -> Result<usize, String> {
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(0);
        };
        self.index_records(kind, &workspace_id, execution_id, records)
            .await
    }

    pub async fn search_for_execution(
        &self,
        kind: WorkspaceIndex,
        execution_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Value>, String> {
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(Vec::new());
        };
        self.search(kind, &workspace_id, query, limit).await
    }

    /// Traverse the execution-scoped relationship graph from one or more
    /// source IDs. Edges are treated as undirected so callers can start from
    /// either the navigation trace or the evidence node.
    pub async fn traverse_relationships_for_execution(
        &self,
        execution_id: &str,
        seed_source_ids: &[String],
        max_depth: usize,
        limit: usize,
    ) -> Result<Value, String> {
        if !self.is_enabled() || seed_source_ids.is_empty() {
            return Ok(json!({
                "relationships": [],
                "source_ids": seed_source_ids,
                "depth_reached": 0
            }));
        }
        if seed_source_ids
            .iter()
            .any(|id| id.trim().is_empty() || id.len() > 512)
        {
            return Err("Relationship traversal source IDs must contain 1 to 512 bytes".into());
        }
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(json!({
                "relationships": [],
                "source_ids": seed_source_ids,
                "depth_reached": 0
            }));
        };

        let mut visited = seed_source_ids
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        let mut frontier = visited.clone();
        let mut relationships = Vec::<Value>::new();
        let mut relationship_keys = std::collections::HashSet::<String>::new();
        let mut depth_reached = 0usize;
        let depth_limit = max_depth.clamp(1, 8);
        let result_limit = limit.clamp(1, 100);

        for depth in 1..=depth_limit {
            if frontier.is_empty() || relationships.len() >= result_limit {
                break;
            }
            let ids = frontier.iter().cloned().collect::<Vec<_>>();
            let url = self.url(&format!(
                "{}/_search",
                self.index_name(WorkspaceIndex::Relationships)
            ))?;
            let response = self
                .authenticated(self.client.post(&url))
                .json(&json!({
                    "size": result_limit.saturating_sub(relationships.len()).max(1),
                    "track_total_hits": false,
                    "query": {
                        "bool": {
                            "filter": [{ "term": { "workspace_id": workspace_id } }],
                            "should": [
                                { "terms": { "source_id": ids } },
                                { "terms": { "metadata.target_source_id.keyword": ids } }
                            ],
                            "minimum_should_match": 1
                        }
                    },
                    "_source": [
                        "workspace_id", "execution_id", "record_kind", "title", "content",
                        "source_id", "project_id", "metadata", "created_at_unix",
                        "lease_expires_at_unix"
                    ]
                }))
                .send()
                .await
                .map_err(|error| format!("Relationship traversal search failed: {error}"))?;
            let status = response.status();
            let payload = read_json_response_limited(
                response,
                MAX_WORKSPACE_RESPONSE_BYTES,
                "Relationship traversal",
            )
            .await?;
            if !status.is_success() {
                return Err(format!(
                    "Relationship traversal failed: HTTP {status}: {payload}"
                ));
            }

            let mut next_frontier = std::collections::BTreeSet::new();
            let hits = payload.pointer("/hits/hits").and_then(Value::as_array);
            for hit in hits.into_iter().flatten() {
                let Some(record) = hit.get("_source") else {
                    continue;
                };
                let source_id = record
                    .get("source_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target_id = record
                    .pointer("/metadata/target_source_id")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if source_id.is_empty() || target_id.is_empty() {
                    continue;
                }
                let key = if source_id <= target_id {
                    format!("{source_id}\u{1f}{target_id}")
                } else {
                    format!("{target_id}\u{1f}{source_id}")
                };
                if relationship_keys.insert(key) {
                    let mut enriched = record.clone();
                    if let Some(object) = enriched.as_object_mut() {
                        object.insert("_traversal_depth".into(), json!(depth));
                    }
                    relationships.push(enriched);
                }
                for candidate in [source_id, target_id] {
                    if !visited.contains(candidate) {
                        visited.insert(candidate.to_owned());
                        next_frontier.insert(candidate.to_owned());
                    }
                }
                if relationships.len() >= result_limit {
                    break;
                }
            }
            if !next_frontier.is_empty() {
                depth_reached = depth;
            }
            frontier = next_frontier;
        }

        Ok(json!({
            "relationships": relationships,
            "source_ids": visited,
            "depth_reached": depth_reached
        }))
    }

    /// Retrieve evidence and prior reasoning artifacts across the execution's
    /// shared workspace in one scored query. The workspace filter is mandatory
    /// so results from concurrent executions can never bleed into this context.
    pub async fn search_context_for_execution(
        &self,
        execution_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Value>, String> {
        if !self.is_enabled() || query.trim().is_empty() {
            return Ok(Vec::new());
        }
        if query.len() > MAX_QUERY_BYTES {
            return Err(format!(
                "Workspace context query exceeds {MAX_QUERY_BYTES} bytes"
            ));
        }
        let Some(workspace_id) = self.find_workspace_id(execution_id).await? else {
            return Ok(Vec::new());
        };
        let indices = [
            WorkspaceIndex::Documents,
            WorkspaceIndex::Evidence,
            WorkspaceIndex::Problems,
            WorkspaceIndex::AgentResults,
            WorkspaceIndex::Reasoning,
            WorkspaceIndex::Relationships,
        ]
        .iter()
        .map(|kind| self.index_name(*kind))
        .collect::<Vec<_>>()
        .join(",");
        let url = self.url(&format!("{indices}/_search"))?;
        let response = self
            .authenticated(self.client.post(&url))
            .json(&json!({
                "size": limit.clamp(1, 8),
                "track_total_hits": false,
                "sort": [{ "_score": { "order": "desc" } }],
                "query": {
                    "bool": {
                        "filter": [{ "term": { "workspace_id": workspace_id } }],
                        "must": [{
                            "multi_match": {
                                "query": query,
                                "fields": ["title^3", "content"],
                                "type": "best_fields",
                                "operator": "or",
                                "lenient": true
                            }
                        }]
                    }
                },
                "_source": [
                    "workspace_id", "execution_id", "record_kind", "title", "content",
                    "source_id", "project_id", "metadata", "created_at_unix",
                    "lease_expires_at_unix", "result", "error", "status", "task_id",
                    "role", "agent_id", "from_source_id", "to_source_id", "relation"
                ]
            }))
            .send()
            .await
            .map_err(|error| format!("Elasticsearch workspace context search failed: {error}"))?;
        let status = response.status();
        if response
            .content_length()
            .is_some_and(|length| length > MAX_WORKSPACE_RESPONSE_BYTES as u64)
        {
            return Err(format!(
                "Elasticsearch workspace context response exceeds {MAX_WORKSPACE_RESPONSE_BYTES} bytes"
            ));
        }
        let mut response = response;
        let mut response_bytes = Vec::with_capacity(
            response
                .content_length()
                .unwrap_or(0)
                .min(MAX_WORKSPACE_RESPONSE_BYTES as u64) as usize,
        );
        while let Some(chunk) = response.chunk().await.map_err(|error| {
            format!("Elasticsearch workspace context response read failed: {error}")
        })? {
            if !append_bounded_response_chunk(
                &mut response_bytes,
                &chunk,
                MAX_WORKSPACE_RESPONSE_BYTES,
            ) {
                return Err(format!(
                    "Elasticsearch workspace context response exceeds {MAX_WORKSPACE_RESPONSE_BYTES} bytes"
                ));
            }
        }
        let mut payload: Value = serde_json::from_slice(&response_bytes)
            .map_err(|error| format!("Workspace context response was invalid: {error}"))?;
        drop(response_bytes);
        if !status.is_success() {
            return Err(format!(
                "Elasticsearch workspace context search failed: HTTP {status}: {payload}"
            ));
        }
        let hits = payload
            .pointer_mut("/hits/hits")
            .and_then(Value::as_array_mut)
            .map(|hits| {
                hits.drain(..)
                    .filter_map(|mut hit| {
                        let object = hit.as_object_mut()?;
                        let mut source = object.remove("_source")?;
                        if let Some(source_object) = source.as_object_mut() {
                            if let Some(index) = object.get("_index").and_then(Value::as_str) {
                                source_object.insert("_workspace_index".into(), json!(index));
                            }
                            if let Some(score) = object.get("_score") {
                                source_object.insert("_relevance_score".into(), score.clone());
                            }
                        }
                        Some(source)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        Ok(deduplicate_workspace_hits(hits))
    }

    async fn heartbeat_workspace(&self, workspace_id: &str) -> Result<(), String> {
        if !self.is_enabled() {
            return Ok(());
        }
        let now = unix_time();
        let expires_at = lease_expires_at(now, self.ttl);

        // Workspace expiry is driven by the workspace_created metadata record.
        // Agent task records also live in the Metadata index and carry the
        // workspace lease expiry used by task recovery. Updating the other six
        // shared indices only rewrites evidence/reasoning documents without
        // changing the reclaimer's decision, creating avoidable Lucene writes.
        let url = self.url(&format!(
            "{}/_update_by_query?conflicts=proceed&refresh=false",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response = self
            .authenticated(self.client.post(&url))
            .json(&workspace_heartbeat_update(workspace_id, expires_at))
            .send()
            .await
            .map_err(|error| format!("Workspace heartbeat failed: {error}"))?;
        let status = response.status();
        let payload: Value = response
            .json()
            .await
            .map_err(|error| format!("Workspace heartbeat response was invalid: {error}"))?;
        if !status.is_success() {
            return Err(format!(
                "Workspace heartbeat failed for Metadata: HTTP {status}: {payload}"
            ));
        }
        if payload
            .get("failures")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty())
        {
            return Err(format!(
                "Workspace heartbeat reported update failures for Metadata: {payload}"
            ));
        }
        Ok(())
    }

    /// Delete temporary records for a single claim without touching the
    /// canonical Knowledge corpus or records belonging to another claim.
    /// The caller must provide a claim id created by this execution.
    async fn delete_claim_records(
        &self,
        workspace_id: &str,
        claim_id: &str,
    ) -> Result<usize, String> {
        if !self.is_enabled() {
            return Ok(0);
        }
        validate_workspace_scope_id(workspace_id, "workspace_id")?;
        validate_workspace_scope_id(claim_id, "claim_id")?;
        let mut deleted = 0usize;
        // Repeat bounded delete passes until no claim-scoped temporary payload
        // remains. A failure leaves the ledger intact for an idempotent retry.
        for kind in [
            WorkspaceIndex::Documents,
            WorkspaceIndex::Evidence,
            WorkspaceIndex::Problems,
            WorkspaceIndex::AgentResults,
            WorkspaceIndex::Reasoning,
            WorkspaceIndex::Relationships,
        ] {
            let mut drained = false;
            for _batch in 0..MAX_CLAIM_CLEANUP_BATCHES {
                let url = self.url(&format!(
                    "{}/_delete_by_query?conflicts=proceed&refresh=true&max_docs=500",
                    self.index_name(kind)
                ))?;
                let response = self
                    .authenticated(self.client.post(&url))
                    .json(&json!({
                        "query": {
                            "bool": {
                                "filter": [
                                    { "term": { "workspace_id": workspace_id } },
                                    {
                                        "bool": {
                                            "should": [
                                                { "term": { "claim_id": claim_id } },
                                                { "term": { "claim_id.keyword": claim_id } }
                                            ],
                                            "minimum_should_match": 1
                                        }
                                    },
                                    { "term": { "temporary_payload": true } }
                                ]
                            }
                        }
                    }))
                    .send()
                    .await
                    .map_err(|error| format!("Claim workspace cleanup request failed: {error}"))?;
                let status = response.status();
                let payload = read_json_response_limited(
                    response,
                    MAX_WORKSPACE_RESPONSE_BYTES,
                    "claim cleanup",
                )
                .await?;
                if !status.is_success() {
                    return Err(format!(
                        "Claim workspace cleanup failed for {}: HTTP {status}: {payload}",
                        kind.suffix()
                    ));
                }
                if payload
                    .get("failures")
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty())
                    || payload
                        .get("version_conflicts")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        > 0
                    || payload
                        .get("timed_out")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                {
                    return Err(format!(
                        "Claim workspace cleanup was partial or timed out for {}: {payload}",
                        kind.suffix()
                    ));
                }
                let removed = payload.get("deleted").and_then(Value::as_u64).unwrap_or(0);
                deleted = deleted.saturating_add(removed as usize);
                if removed < 500 {
                    drained = true;
                    break;
                }
            }
            if !drained {
                return Err(format!(
                    "Claim workspace cleanup exceeded the {MAX_CLAIM_CLEANUP_BATCHES}-batch safety limit for {}",
                    kind.suffix()
                ));
            }
        }
        Ok(deleted)
    }

    pub async fn reclaim_expired(&self) -> Result<usize, String> {
        if !self.is_enabled() {
            return Ok(0);
        }
        let now = unix_time();
        let url = self.url(&format!(
            "{}/_update_by_query?conflicts=proceed&refresh=true",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        self.authenticated(self.client.post(&url))
            .json(&json!({
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "record_kind": "workspace_created" } },
                            { "range": { "lease_expires_at_unix": { "lte": now } } }
                        ]
                    }
                },
                "script": {
                    "lang": "painless",
                    "source": "ctx._source.cleanup_requested = true; ctx._source.workspace_expired = true; if (ctx._source.active_task_admissions == null || ctx._source.active_task_admissions.isEmpty()) { ctx._source.workspace_state = 'expired'; }"
                }
            }))
            .send().await
            .map_err(|error| format!("Expired workspace fencing failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Expired workspace fencing failed: {error}"))?
            .json::<Value>().await
            .map_err(|error| format!("Expired workspace fencing response was invalid: {error}"))?;

        self.cleanup_deferred_workspaces(500).await
    }

    /// Retry cleanup for workspaces whose delivery ACK or TTL cleanup arrived
    /// while Agent tasks were still active. Task completion and this periodic
    /// sweep are both allowed to finalize the same idempotent deletion.
    pub async fn cleanup_deferred_workspaces(&self, max_docs: usize) -> Result<usize, String> {
        if !self.is_enabled() {
            return Ok(0);
        }
        let max_docs = max_docs.clamp(1, 5_000);
        let url = self.url(&format!(
            "{}/_search",
            self.index_name(WorkspaceIndex::Metadata)
        ))?;
        let response: Value = self
            .authenticated(self.client.post(&url))
            .json(&json!({
                "size": max_docs,
                "track_total_hits": false,
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "record_kind": "workspace_created" } },
                            { "term": { "cleanup_requested": true } },
                            { "terms": { "workspace_state": ["closing", "expired"] } }
                        ]
                    }
                },
                "_source": ["workspace_id", "execution_id"]
            }))
            .send()
            .await
            .map_err(|error| format!("Deferred workspace cleanup scan failed: {error}"))?
            .error_for_status()
            .map_err(|error| format!("Deferred workspace cleanup scan failed: {error}"))?
            .json()
            .await
            .map_err(|error| format!("Deferred workspace cleanup response was invalid: {error}"))?;
        let hits = response
            .pointer("/hits/hits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut deleted = 0usize;
        for hit in hits {
            let source = hit.get("_source").unwrap_or(&hit);
            let workspace_id = source.get("workspace_id").and_then(Value::as_str);
            let execution_id = source.get("execution_id").and_then(Value::as_str);
            if let (Some(workspace_id), Some(execution_id)) = (workspace_id, execution_id) {
                deleted = deleted.saturating_add(
                    self.try_complete_deferred_cleanup(workspace_id, execution_id)
                        .await?,
                );
            }
        }
        Ok(deleted)
    }

    /// Start bounded periodic recovery for expired tasks and deferred workspace
    /// cleanup. The worker is owned by the Backend runtime and exits on shutdown.
    pub fn spawn_maintenance_worker(self: &Arc<Self>) {
        let manager = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            interval.tick().await;
            loop {
                interval.tick().await;
                if !manager.is_enabled() {
                    continue;
                }
                if let Err(error) = manager.reclaim_expired_tasks(500).await {
                    eprintln!("Cognitive Workspace task recovery failed: {error}");
                }
                if let Err(error) = manager.cleanup_acknowledged_tasks(500).await {
                    eprintln!("Cognitive Workspace acknowledged-task cleanup failed: {error}");
                }
                if let Err(error) = manager.reclaim_expired().await {
                    eprintln!("Cognitive Workspace orphan cleanup failed: {error}");
                }
            }
        });
    }
}

pub struct WorkspaceLease {
    manager: Arc<WorkspaceManager>,
    workspace_id: String,
    execution_id: String,
    heartbeat_task: Option<tokio::task::JoinHandle<()>>,
}

impl WorkspaceLease {
    pub fn id(&self) -> &str {
        &self.workspace_id
    }

    pub async fn index_records(
        &self,
        kind: WorkspaceIndex,
        records: impl IntoIterator<Item = Value>,
    ) -> Result<usize, String> {
        self.manager
            .index_records(kind, &self.workspace_id, &self.execution_id, records)
            .await
    }

    /// Remove only temporary payload records for this execution and claim.
    pub async fn cleanup_claim_payload(&self, claim_id: &str) -> Result<usize, String> {
        self.manager
            .delete_claim_records(&self.workspace_id, claim_id)
            .await
    }

    /// Persist a compact decision ledger entry without retaining source text.
    pub async fn record_claim_decision(
        &self,
        claim_id: &str,
        decision: &Value,
    ) -> Result<usize, String> {
        validate_workspace_scope_id(claim_id, "claim_id")?;
        let serialized = serde_json::to_vec(decision)
            .map_err(|error| format!("Claim decision serialization failed: {error}"))?;
        if serialized.len() > 16 * 1024 {
            return Err("Claim decision exceeds the 16 KiB ledger record limit".into());
        }
        self.manager.index_records(
            WorkspaceIndex::Metadata,
            &self.workspace_id,
            &self.execution_id,
            vec![json!({
                "record_kind": "claim_decision_ledger",
                "source_id": claim_id,
                "claim_id": claim_id,
                "temporary_payload": false,
                "title": "Claim verification decision",
                "content": "Compact claim-level verification decision; no source body retained.",
                "metadata": { "claim_id": claim_id, "decision": decision }
            })],
        ).await
    }

    /// Stage records and wait for visibility when the same execution must
    /// immediately read them back. Other writes remain asynchronous.
    pub async fn refresh(&self, kind: WorkspaceIndex) -> Result<(), String> {
        self.manager.refresh_index(kind).await
    }

    pub async fn search(
        &self,
        kind: WorkspaceIndex,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Value>, String> {
        self.manager
            .search(kind, &self.workspace_id, query, limit)
            .await
    }
}

impl Drop for WorkspaceLease {
    fn drop(&mut self) {
        // Dropping the request-side lease is not proof that the client received
        // the response. Stop heartbeats and leave data for explicit client ACK
        // or TTL orphan reclamation; never race HTTP response delivery.
        if let Some(task) = self.heartbeat_task.take() {
            task.abort();
        }
    }
}

async fn read_response_prefix_limited(mut response: reqwest::Response, max_bytes: usize) -> String {
    let mut body =
        Vec::with_capacity(response.content_length().unwrap_or(0).min(max_bytes as u64) as usize);
    while let Ok(Some(chunk)) = response.chunk().await {
        let remaining = max_bytes.saturating_sub(body.len());
        if remaining == 0 {
            break;
        }
        let take = remaining.min(chunk.len());
        body.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            break;
        }
    }
    String::from_utf8_lossy(&body).into_owned()
}

fn append_bounded_response_chunk(buffer: &mut Vec<u8>, chunk: &[u8], max_bytes: usize) -> bool {
    if buffer.len().saturating_add(chunk.len()) > max_bytes {
        return false;
    }
    buffer.extend_from_slice(chunk);
    true
}

fn bulk_body_from_items(items: Vec<BulkItem>) -> (Bytes, Vec<Range<usize>>) {
    let capacity = items.iter().fold(0usize, |total, item| {
        total
            .saturating_add(item.action.len())
            .saturating_add(item.source.len())
            .saturating_add(2)
    });
    let mut body = BytesMut::with_capacity(capacity);
    let mut ranges = Vec::with_capacity(items.len());
    for item in items {
        let start = body.len();
        body.extend_from_slice(&item.action);
        body.extend_from_slice(b"\n");
        body.extend_from_slice(&item.source);
        body.extend_from_slice(b"\n");
        ranges.push(start..body.len());
    }
    (body.freeze(), ranges)
}

/// Retain only failed NDJSON item slices for an item-level retry. The original
/// batch body is immutable/ref-counted, so retrying transport failures is cheap.
fn retain_failed_bulk_items(
    body: &Bytes,
    ranges: &[Range<usize>],
    success_flags: &[bool],
) -> Result<(Bytes, Vec<Range<usize>>, usize), String> {
    if ranges.len() != success_flags.len() {
        return Err("Elasticsearch Bulk item result count did not match the request".into());
    }
    let failed_bytes = ranges
        .iter()
        .zip(success_flags)
        .filter(|(_, succeeded)| !**succeeded)
        .fold(0usize, |total, (range, _)| {
            total.saturating_add(range.len())
        });
    let mut failed_body = BytesMut::with_capacity(failed_bytes);
    let mut failed_ranges = Vec::with_capacity(ranges.len());
    let mut indexed = 0usize;
    for (range, succeeded) in ranges.iter().zip(success_flags) {
        if *succeeded {
            indexed += 1;
            continue;
        }
        let start = failed_body.len();
        failed_body.extend_from_slice(&body[range.clone()]);
        failed_ranges.push(start..failed_body.len());
    }
    Ok((failed_body.freeze(), failed_ranges, indexed))
}

fn bulk_item_success_flags(payload: &Value, expected_items: usize) -> Result<Vec<bool>, String> {
    let item_results = payload
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| "Elasticsearch Bulk response did not contain item results".to_string())?;

    Ok((0..expected_items)
        .map(|position| {
            item_results
                .get(position)
                .and_then(Value::as_object)
                .and_then(|operations| operations.values().next())
                .and_then(Value::as_object)
                .and_then(|result| result.get("status").and_then(Value::as_u64))
                .is_some_and(|status| (200..300).contains(&status))
        })
        .collect())
}

fn workspace_record_dedup_key(record_id: &str, record: &Value) -> Option<String> {
    record
        .get("content")
        .and_then(Value::as_str)
        .map(|content| {
            format!(
                "{record_id}:{}",
                hex::encode(Sha256::digest(content.as_bytes()))
            )
        })
}

fn validate_workspace_record_count(record_count: usize) -> Result<(), String> {
    if record_count > MAX_RECORDS_PER_WRITE {
        return Err(format!(
            "Workspace write contains {record_count} records; maximum is {MAX_RECORDS_PER_WRITE}"
        ));
    }
    Ok(())
}

fn validate_workspace_scope_id(value: &str, field: &str) -> Result<(), String> {
    if value.trim().is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(format!("Invalid {field} for Cognitive Workspace scope"));
    }
    Ok(())
}

fn validate_workspace_record_size(encoded_bytes: usize) -> Result<(), String> {
    if encoded_bytes > MAX_RECORD_BYTES {
        return Err(format!(
            "Workspace record is {encoded_bytes} bytes; maximum is {MAX_RECORD_BYTES}"
        ));
    }
    Ok(())
}

#[cfg(test)]
fn workspace_metadata_record_id(workspace_id: &str, execution_id: &str) -> String {
    workspace_record_id(
        workspace_id,
        &json!({"record_kind": "workspace_created", "source_id": execution_id}),
    )
}

fn workspace_record_id(workspace_id: &str, record: &Value) -> String {
    let record_kind = record.get("record_kind").and_then(Value::as_str);
    let source_id = record.get("source_id").and_then(Value::as_str);
    match (record_kind, source_id) {
        (Some(kind), Some(source)) if !kind.is_empty() && !source.is_empty() => {
            // Use the already-required SHA-256 dependency for deterministic IDs.
            // Mark the result as a custom name-based UUID (version 8) rather than
            // enabling UUID v5's additional SHA-1 dependency and changing Cargo.lock.
            let identity = format!("{workspace_id}\\0{kind}\\0{source}");
            let digest = Sha256::digest(identity.as_bytes());
            let mut bytes = [0u8; 16];
            bytes.copy_from_slice(&digest[..16]);
            bytes[6] = (bytes[6] & 0x0f) | 0x80;
            bytes[8] = (bytes[8] & 0x3f) | 0x80;
            Uuid::from_bytes(bytes).to_string()
        }
        _ => Uuid::new_v4().to_string(),
    }
}

fn deduplicate_workspace_hits(hits: Vec<Value>) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::with_capacity(hits.len());
    for hit in hits {
        let identity = hit
            .get("record_kind")
            .and_then(Value::as_str)
            .zip(hit.get("source_id").and_then(Value::as_str))
            .filter(|(kind, source)| !kind.is_empty() && !source.is_empty())
            .map(|(kind, source)| format!("{kind}\\0{source}"));
        if identity
            .as_ref()
            .is_some_and(|key| !seen.insert(key.clone()))
        {
            continue;
        }
        unique.push(hit);
    }
    unique
}

fn env_flag(name: &str) -> bool {
    env::var(name)
        .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "YES"))
        .unwrap_or(false)
}

fn workspace_heartbeat_update(workspace_id: &str, expires_at: i64) -> Value {
    json!({
        "query": {
            "bool": {
                "filter": [
                    { "term": { "workspace_id": workspace_id } },
                    { "terms": { "record_kind": ["workspace_created", "agent_task"] } }
                ]
            }
        },
        "script": {
            "lang": "painless",
            "source": "ctx._source.lease_expires_at_unix = params.expires_at;",
            "params": { "expires_at": expires_at }
        }
    })
}

fn lease_expires_at(now: i64, ttl: Duration) -> i64 {
    now.saturating_add(ttl.as_secs().min(i64::MAX as u64) as i64)
}

fn unix_time() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or_default()
}

fn unix_time_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_response_buffer_never_exceeds_its_byte_budget() {
        let mut buffer = Vec::new();
        assert!(append_bounded_response_chunk(&mut buffer, b"abc", 3));
        assert!(!append_bounded_response_chunk(&mut buffer, b"d", 3));
        assert_eq!(buffer.as_slice(), b"abc");
        assert!(append_bounded_response_chunk(&mut buffer, b"", 3));
    }

    #[test]
    fn workspace_write_budget_rejects_oversized_batches_and_records() {
        assert!(validate_workspace_record_count(MAX_RECORDS_PER_WRITE).is_ok());
        assert!(validate_workspace_record_count(MAX_RECORDS_PER_WRITE + 1).is_err());
        assert!(validate_workspace_record_size(MAX_RECORD_BYTES).is_ok());
        assert!(validate_workspace_record_size(MAX_RECORD_BYTES + 1).is_err());
    }

    #[test]
    fn bulk_acknowledgement_marks_only_successful_items() {
        let payload = json!({
            "items": [
                { "index": { "status": 201 } },
                { "index": { "status": 429, "error": { "type": "rejected" } } },
                { "index": { "status": 200 } }
            ]
        });
        assert_eq!(
            bulk_item_success_flags(&payload, 4).unwrap(),
            vec![true, false, true, false]
        );
    }

    #[test]
    fn bulk_retry_body_retains_only_unacknowledged_item_slices() {
        let items = vec![
            BulkItem {
                action: br#"{ "index": { "_id": "one" } }"#.to_vec(),
                source: br#"{ "content": "first" }"#.to_vec(),
            },
            BulkItem {
                action: br#"{ "index": { "_id": "two" } }"#.to_vec(),
                source: br#"{ "content": "second" }"#.to_vec(),
            },
            BulkItem {
                action: br#"{ "index": { "_id": "three" } }"#.to_vec(),
                source: br#"{ "content": "third" }"#.to_vec(),
            },
        ];
        let (body, ranges) = bulk_body_from_items(items);
        assert_eq!(ranges.len(), 3);
        let (retry_body, retry_ranges, acknowledged) =
            retain_failed_bulk_items(&body, &ranges, &[true, false, true]).unwrap();

        assert_eq!(acknowledged, 2);
        assert_eq!(retry_ranges.len(), 1);
        assert_eq!(
            &retry_body[retry_ranges[0].clone()],
            b"{ \"index\": { \"_id\": \"two\" } }\n{ \"content\": \"second\" }\n"
        );
        assert_eq!(ranges.len(), 3, "original body ranges remain immutable");
        assert!(retain_failed_bulk_items(&body, &ranges, &[true]).is_err());
    }

    #[test]
    fn claim_cleanup_query_is_workspace_claim_and_temporary_payload_scoped() {
        let query = json!({
            "bool": {
                "filter": [
                    { "term": { "workspace_id": "workspace-1" } },
                    { "term": { "claim_id": "claim-1" } },
                    { "term": { "temporary_payload": true } }
                ]
            }
        });
        let filters = query.pointer("/bool/filter").unwrap().as_array().unwrap();
        assert_eq!(filters.len(), 3);
        assert_eq!(filters[0]["term"]["workspace_id"], "workspace-1");
        assert_eq!(filters[1]["term"]["claim_id"], "claim-1");
        assert_eq!(filters[2]["term"]["temporary_payload"], true);
    }

    #[test]
    fn workspace_ingestion_deduplicates_only_matching_source_and_content() {
        let record = json!({
            "record_kind": "retrieved_chunk",
            "source_id": "chunk-1",
            "content": "same source payload"
        });
        let same = json!({
            "record_kind": "retrieved_chunk",
            "source_id": "chunk-1",
            "content": "same source payload"
        });
        let changed = json!({
            "record_kind": "retrieved_chunk",
            "source_id": "chunk-1",
            "content": "updated source payload"
        });
        let id = workspace_record_id("workspace-a", &record);
        assert_eq!(
            workspace_record_dedup_key(&id, &record),
            workspace_record_dedup_key(&id, &same)
        );
        assert_ne!(
            workspace_record_dedup_key(&id, &record),
            workspace_record_dedup_key(&id, &changed)
        );
        assert!(workspace_record_dedup_key(&id, &json!({"source_id":"no-content"})).is_none());
    }

    #[test]
    fn workspace_indices_are_shared_and_stable() {
        let names = WORKSPACE_INDEX_KINDS
            .iter()
            .map(|kind| kind.suffix())
            .collect::<Vec<_>>();
        assert_eq!(names.len(), 7);
        assert!(names.contains(&"documents"));
        assert!(names.contains(&"relationships"));
        assert!(!names.iter().any(|name| name.contains("workspace-id")));
    }

    #[test]
    fn workspace_record_ids_are_stable_and_scoped() {
        let record = json!({
            "record_kind": "retrieved_chunk",
            "source_id": "chunk-123",
            "content": "first version"
        });
        let first = workspace_record_id("workspace-a", &record);
        let second = workspace_record_id("workspace-a", &record);
        let other_workspace = workspace_record_id("workspace-b", &record);
        assert_eq!(first, second);
        assert_ne!(first, other_workspace);

        let updated = json!({
            "record_kind": "retrieved_chunk",
            "source_id": "chunk-123",
            "content": "updated version"
        });
        assert_eq!(first, workspace_record_id("workspace-a", &updated));
    }

    #[test]
    fn workspace_metadata_ids_are_stable_and_execution_scoped() {
        let first = workspace_metadata_record_id("workspace-a", "execution-1");
        let same = workspace_metadata_record_id("workspace-a", "execution-1");
        let other_execution = workspace_metadata_record_id("workspace-a", "execution-2");
        let other_workspace = workspace_metadata_record_id("workspace-b", "execution-1");
        assert_eq!(first, same);
        assert_ne!(first, other_execution);
        assert_ne!(first, other_workspace);
    }

    #[test]
    fn workspace_hits_deduplicate_by_record_kind_and_source_id() {
        let hits = vec![
            json!({"record_kind":"retrieved_chunk","source_id":"chunk-1","_workspace_index":"documents"}),
            json!({"record_kind":"retrieved_chunk","source_id":"chunk-1","_workspace_index":"evidence"}),
            json!({"record_kind":"retrieved_chunk","source_id":"chunk-2"}),
            json!({"record_kind":"agent_result","source_id":"chunk-1"}),
            json!({"record_kind":"retrieved_chunk","content":"no stable identity"}),
        ];
        let unique = deduplicate_workspace_hits(hits);
        assert_eq!(unique.len(), 4);
        assert_eq!(unique[0]["_workspace_index"], "documents");
        assert_eq!(unique[1]["source_id"], "chunk-2");
        assert_eq!(unique[2]["record_kind"], "agent_result");
    }

    #[test]
    fn workspace_expiration_cutoff_is_bounded_by_unix_time() {
        let ttl = Duration::from_secs(600);
        let cutoff = unix_time().saturating_sub(ttl.as_secs() as i64);
        assert!(cutoff <= unix_time());
    }

    #[test]
    fn workspace_heartbeat_updates_only_metadata_lease_records() {
        let request = workspace_heartbeat_update("workspace-1", 1234);
        let filters = request
            .pointer("/query/bool/filter")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(filters.len(), 2);
        assert_eq!(filters[0]["term"]["workspace_id"], "workspace-1");
        assert_eq!(
            filters[1]["terms"]["record_kind"],
            json!(["workspace_created", "agent_task"])
        );
        assert_eq!(
            request
                .pointer("/script/params/expires_at")
                .and_then(Value::as_i64),
            Some(1234)
        );
    }

    #[test]
    fn workspace_lease_expiration_is_monotonic_and_saturating() {
        assert_eq!(lease_expires_at(100, Duration::from_secs(60)), 160);
        assert_eq!(
            lease_expires_at(i64::MAX - 5, Duration::from_secs(60)),
            i64::MAX
        );
    }
}

#[cfg(test)]
mod elasticsearch_workspace_e2e_tests {
    use super::*;

    #[tokio::test]
    async fn claim_scoped_cleanup_preserves_other_claim_canonical_source_and_ledger() {
        if env::var("CRAI_ELASTICSEARCH_URL").is_err() {
            if env_flag("CRAI_ELASTICSEARCH_REQUIRED") {
                panic!("CRAI_ELASTICSEARCH_REQUIRED is enabled, but the Elasticsearch E2E endpoint is missing.");
            }
            eprintln!("Skipping claim cleanup E2E: CRAI_ELASTICSEARCH_URL is not configured.");
            return;
        }

        let manager = Arc::new(WorkspaceManager::from_env().unwrap());
        for kind in WORKSPACE_INDEX_KINDS {
            manager.ensure_index(kind).await.unwrap();
        }
        let execution_id = format!("claim-cleanup-e2e-{}", Uuid::new_v4());
        let lease = manager
            .create_workspace(execution_id.clone())
            .await
            .unwrap();
        lease
            .index_records(
                WorkspaceIndex::Documents,
                vec![json!({
                    "record_kind":"canonical_source",
                    "title":"Canonical source preserved",
                    "content":"canonical source must remain after claim cleanup",
                    "source_id":"canonical-source-1",
                    "claim_id":Value::Null,
                    "temporary_payload":false
                })],
            )
            .await
            .unwrap();
        lease
            .index_records(
                WorkspaceIndex::Evidence,
                vec![
                    json!({
                        "record_kind":"claim_evidence_snapshot",
                        "title":"Claim one temporary evidence",
                        "content":"claimonepayload unique temporary evidence body",
                        "source_id":"claim-one-chunk",
                        "claim_id":"claim-one",
                        "temporary_payload":true
                    }),
                    json!({
                        "record_kind":"claim_evidence_snapshot",
                        "title":"Claim two temporary evidence",
                        "content":"claimtwopayload unique temporary evidence body",
                        "source_id":"claim-two-chunk",
                        "claim_id":"claim-two",
                        "temporary_payload":true
                    }),
                ],
            )
            .await
            .unwrap();
        lease
            .record_claim_decision(
                "claim-one",
                &json!({"status":"supported","evidence_ids":["claim-one-chunk"],"retry_count":1}),
            )
            .await
            .unwrap();
        for kind in [
            WorkspaceIndex::Documents,
            WorkspaceIndex::Evidence,
            WorkspaceIndex::Metadata,
        ] {
            lease.refresh(kind).await.unwrap();
        }

        assert!(!lease
            .search(WorkspaceIndex::Evidence, "claimonepayload", 10)
            .await
            .unwrap()
            .is_empty());
        assert!(!lease
            .search(WorkspaceIndex::Evidence, "claimtwopayload", 10)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(lease.cleanup_claim_payload("claim-one").await.unwrap(), 1);
        for kind in [
            WorkspaceIndex::Documents,
            WorkspaceIndex::Evidence,
            WorkspaceIndex::Metadata,
        ] {
            lease.refresh(kind).await.unwrap();
        }

        assert!(
            lease
                .search(WorkspaceIndex::Evidence, "claimonepayload", 10)
                .await
                .unwrap()
                .is_empty(),
            "resolved Claim 1 temporary payload must be removed"
        );
        assert!(
            !lease
                .search(WorkspaceIndex::Evidence, "claimtwopayload", 10)
                .await
                .unwrap()
                .is_empty(),
            "Claim 2 temporary payload must remain untouched"
        );
        assert!(
            !lease
                .search(WorkspaceIndex::Documents, "canonical source preserved", 10)
                .await
                .unwrap()
                .is_empty(),
            "canonical Knowledge source must not be removed"
        );
        assert!(
            !lease
                .search(WorkspaceIndex::Metadata, "claim verification decision", 10)
                .await
                .unwrap()
                .is_empty(),
            "compact decision ledger must survive payload cleanup"
        );

        drop(lease);
        manager
            .cleanup_execution_after_delivery(&execution_id)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn unresolved_claim_payload_survives_delivery_ack_until_ttl() {
        if env::var("CRAI_ELASTICSEARCH_URL").is_err() {
            if env_flag("CRAI_ELASTICSEARCH_REQUIRED") {
                panic!("CRAI_ELASTICSEARCH_REQUIRED is enabled, but the Elasticsearch E2E endpoint is missing.");
            }
            eprintln!("Skipping unresolved claim retention E2E: Elasticsearch is not configured.");
            return;
        }

        let manager = Arc::new(WorkspaceManager::from_env().unwrap());
        manager.initialize().await.unwrap();
        let execution_id = format!("conflict-retention-e2e-{}", Uuid::new_v4());
        let lease = manager
            .create_workspace(execution_id.clone())
            .await
            .unwrap();
        let workspace_id = lease.id().to_owned();
        lease
            .index_records(
                WorkspaceIndex::Documents,
                vec![json!({
                    "record_kind":"retrieved_chunk",
                    "title":"Canonical source",
                    "content":"canonical source should be pruned after delivery acknowledgement",
                    "source_id":"conflict-retention-canonical",
                    "temporary_payload":false
                })],
            )
            .await
            .unwrap();
        lease
            .index_records(
                WorkspaceIndex::Evidence,
                vec![json!({
                    "record_kind":"claim_evidence_snapshot",
                    "title":"Unresolved claim evidence",
                    "content":"unresolvedclaimpayload: retain this conflicting evidence until TTL",
                    "source_id":"conflict-retention-chunk",
                    "claim_id":"claim-retained",
                    "temporary_payload":true
                })],
            )
            .await
            .unwrap();
        lease
            .record_claim_decision(
                "claim-retained",
                &json!({
                    "decision": {
                        "status":"conditional",
                        "evidence_ids":["conflict-retention-chunk"],
                        "retry_count":2
                    },
                    "trace":[{"event":"conflict_detected"}]
                }),
            )
            .await
            .unwrap();
        for kind in [
            WorkspaceIndex::Documents,
            WorkspaceIndex::Evidence,
            WorkspaceIndex::Metadata,
        ] {
            lease.refresh(kind).await.unwrap();
        }

        drop(lease);
        let pruned = manager
            .cleanup_execution_after_delivery(&execution_id)
            .await
            .unwrap();
        assert!(
            pruned > 0,
            "delivery ACK should prune non-conflict workspace records"
        );

        let retained = manager
            .search_for_execution(
                WorkspaceIndex::Evidence,
                &execution_id,
                "unresolvedclaimpayload",
                10,
            )
            .await
            .unwrap();
        assert!(
            retained.iter().any(|record| {
                record.get("claim_id").and_then(Value::as_str) == Some("claim-retained")
                    && record.get("temporary_payload").and_then(Value::as_bool) == Some(true)
            }),
            "unresolved claim evidence must survive delivery ACK"
        );
        assert!(
            manager
                .search_for_execution(
                    WorkspaceIndex::Documents,
                    &execution_id,
                    "canonical source should be pruned",
                    10,
                )
                .await
                .unwrap()
                .is_empty(),
            "canonical source snapshots should be pruned while retaining only conflicts"
        );
        assert!(
            !manager
                .search_for_execution(
                    WorkspaceIndex::Metadata,
                    &execution_id,
                    "claim verification decision",
                    10,
                )
                .await
                .unwrap()
                .is_empty(),
            "the compact unresolved decision ledger must survive delivery ACK"
        );

        let expire_url = manager
            .url(&format!(
                "{}/_update_by_query?refresh=true",
                manager.index_name(WorkspaceIndex::Metadata)
            ))
            .unwrap();
        let expire_response = manager
            .authenticated(manager.client.post(&expire_url))
            .json(&json!({
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "workspace_id": workspace_id } },
                            { "term": { "record_kind": "workspace_created" } }
                        ]
                    }
                },
                "script": {
                    "lang": "painless",
                    "source": "ctx._source.lease_expires_at_unix = 0;"
                }
            }))
            .send()
            .await
            .unwrap();
        assert!(expire_response.status().is_success());
        let _: Value = expire_response.json().await.unwrap();
        manager.reclaim_expired().await.unwrap();
        assert!(
            manager
                .find_workspace_id(&execution_id)
                .await
                .unwrap()
                .is_none(),
            "TTL reclamation must finally remove retained conflict payloads and ledger"
        );
    }

    #[tokio::test]
    async fn elasticsearch_workspace_isolates_retrieves_and_cleans_execution_context() {
        if env::var("CRAI_ELASTICSEARCH_URL").is_err() {
            if env_flag("CRAI_ELASTICSEARCH_REQUIRED") {
                panic!(
                    "CRAI_ELASTICSEARCH_REQUIRED is enabled, but the Elasticsearch E2E endpoint is missing."
                );
            }
            eprintln!(
                "Skipping Elasticsearch workspace E2E: CRAI_ELASTICSEARCH_URL is not configured."
            );
            return;
        }

        let manager = Arc::new(WorkspaceManager::from_env().unwrap());
        for kind in WORKSPACE_INDEX_KINDS {
            manager.ensure_index(kind).await.unwrap();
        }

        let execution_id = format!("workspace-e2e-{}", Uuid::new_v4());
        let other_execution_id = format!("workspace-e2e-other-{}", Uuid::new_v4());
        let lease = manager
            .create_workspace(execution_id.clone())
            .await
            .unwrap();
        let other_lease = manager
            .create_workspace(other_execution_id.clone())
            .await
            .unwrap();

        let evidence = json!({
            "record_kind": "retrieval_evidence",
            "title": "Navigation workspace evidence",
            "content": "navigation workspace evidence for isolated retrieval",
            "source_id": "e2e-source-1"
        });
        let agent_result = json!({
            "record_kind": "agent_action_result",
            "title": "Navigation workspace agent result",
            "content": "navigation workspace evidence from a prior agent result",
            "source_id": "e2e-agent-1"
        });
        let relationship = json!({
            "record_kind": "evidence_relationship",
            "title": "Navigation workspace relationship",
            "content": "navigation workspace evidence relationship",
            "source_id": "e2e-trace-1",
            "metadata": {
                "target_source_id": "e2e-source-1",
                "relationship": "retrieved_by"
            }
        });

        lease
            .index_records(WorkspaceIndex::Evidence, vec![evidence])
            .await
            .unwrap();
        lease
            .index_records(WorkspaceIndex::AgentResults, vec![agent_result])
            .await
            .unwrap();
        lease
            .index_records(WorkspaceIndex::Relationships, vec![relationship])
            .await
            .unwrap();

        let now_ms = unix_time_ms();
        let task = crate::task_protocol::TaskEnvelope {
            protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
            task_id: format!("task-{}", Uuid::new_v4()),
            correlation_id: format!("corr-{}", Uuid::new_v4()),
            requester_id: "agent-planner".to_owned(),
            target_id: "agent-worker".to_owned(),
            task_type: "research".to_owned(),
            operation: "summarize".to_owned(),
            payload: Some(json!({"query":"navigation evidence"})),
            payload_ref: None,
            status: crate::task_protocol::TaskStatus::Pending,
            created_at_unix_ms: now_ms,
            deadline_at_unix_ms: now_ms + 60_000,
            attempt: 1,
            max_attempts: 3,
            lease_owner: None,
            lease_expires_at_unix_ms: None,
            error: None,
            cancel_requested_at_unix_ms: None,
            acknowledged_at_unix_ms: None,
        };
        manager.enqueue_task(&execution_id, &task).await.unwrap();

        // Bulk writes are intentionally asynchronous; explicitly refresh the
        // indices to verify read-after-write behavior without forcing production
        // Agent writes to wait for a shard refresh.
        for kind in [
            WorkspaceIndex::Evidence,
            WorkspaceIndex::AgentResults,
            WorkspaceIndex::Relationships,
            WorkspaceIndex::Metadata,
        ] {
            let refresh_url = manager
                .url(&format!("{}/_refresh", manager.index_name(kind)))
                .unwrap();
            let response = manager
                .authenticated(manager.client.post(&refresh_url))
                .send()
                .await
                .unwrap();
            assert!(response.status().is_success());
        }

        let wrong_target = manager
            .claim_task_for_target(
                &execution_id,
                "agent-outsider",
                "agent-outsider",
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert!(
            wrong_target.is_none(),
            "an Agent must not claim work addressed to another target"
        );

        let (first_claim, second_claim) = tokio::join!(
            manager.claim_task_for_target(
                &execution_id,
                "worker-a",
                "agent-worker",
                Duration::from_secs(1)
            ),
            manager.claim_task_for_target(
                &execution_id,
                "worker-b",
                "agent-worker",
                Duration::from_secs(1)
            ),
        );
        let claims = [first_claim.unwrap(), second_claim.unwrap()];
        assert_eq!(
            claims.iter().filter(|claim| claim.is_some()).count(),
            1,
            "exactly one concurrent worker may own a Task Workspace lease"
        );
        let claimed = claims.into_iter().flatten().next().unwrap();
        let stale_owner = claimed.lease_owner.clone().unwrap();
        assert_eq!(claimed.attempt, 1, "the initial claim is attempt one");
        manager
            .refresh_index(WorkspaceIndex::Metadata)
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        let retried = manager
            .claim_task_for_target(
                &execution_id,
                "worker-retry",
                "agent-worker",
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .expect("an expired lease with retry budget should be reclaimed");
        assert_eq!(
            retried.attempt, 2,
            "lease recovery must increment the attempt"
        );
        assert!(
            !manager
                .finish_task(
                    &execution_id,
                    &claimed.task_id,
                    &stale_owner,
                    Ok(json!({"summary":"stale result"})),
                )
                .await
                .unwrap(),
            "a stale lease owner must be fenced out"
        );
        let retry_owner = retried.lease_owner.clone().unwrap();
        assert!(manager
            .finish_task(
                &execution_id,
                &retried.task_id,
                &retry_owner,
                Ok(json!({"summary":"navigation evidence resolved"})),
            )
            .await
            .unwrap());
        assert!(manager
            .acknowledge_task(&execution_id, &retried.task_id, Duration::ZERO)
            .await
            .unwrap());
        manager
            .refresh_index(WorkspaceIndex::Metadata)
            .await
            .unwrap();
        assert!(
            manager.cleanup_acknowledged_tasks(500).await.unwrap() >= 1,
            "ACKed tasks must be removed by the bounded TTL cleanup pass"
        );

        let mut cancelled_task = task.clone();
        cancelled_task.task_id = format!("task-cancel-{}", Uuid::new_v4());
        cancelled_task.correlation_id = format!("corr-cancel-{}", Uuid::new_v4());
        manager
            .enqueue_task(&execution_id, &cancelled_task)
            .await
            .unwrap();
        manager
            .refresh_index(WorkspaceIndex::Metadata)
            .await
            .unwrap();
        assert!(manager
            .request_task_cancellation(&execution_id, &cancelled_task.task_id)
            .await
            .unwrap());
        let cancelled_status = manager
            .task_status(&execution_id, &cancelled_task.task_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            cancelled_status.pointer("/status").and_then(Value::as_str),
            Some("cancelled"),
            "cancelling an unclaimed task must make it terminal"
        );
        assert!(manager
            .acknowledge_task(&execution_id, &cancelled_task.task_id, Duration::ZERO)
            .await
            .unwrap());
        manager
            .refresh_index(WorkspaceIndex::Metadata)
            .await
            .unwrap();
        assert!(manager.cleanup_acknowledged_tasks(500).await.unwrap() >= 1);

        for (kind, expected_source_id) in [
            (WorkspaceIndex::Evidence, "e2e-source-1"),
            (WorkspaceIndex::AgentResults, "e2e-agent-1"),
            (WorkspaceIndex::Relationships, "e2e-trace-1"),
        ] {
            let indexed = manager
                .search(kind, lease.id(), "navigation workspace evidence", 10)
                .await
                .unwrap();
            assert!(
                indexed.iter().any(|record| {
                    record.get("source_id").and_then(Value::as_str) == Some(expected_source_id)
                }),
                "fixture {expected_source_id} must be searchable in its own workspace index"
            );
        }

        let context = manager
            .search_context_for_execution(&execution_id, "navigation workspace evidence", 10)
            .await
            .unwrap();
        let context_source_ids = context
            .iter()
            .filter_map(|record| record.get("source_id").and_then(Value::as_str))
            .collect::<std::collections::HashSet<_>>();
        assert!(
            ["e2e-source-1", "e2e-agent-1", "e2e-trace-1"]
                .iter()
                .all(|source_id| context_source_ids.contains(source_id)),
            "multi-index retrieval must include evidence, agent results, and relationships; found {context_source_ids:?}"
        );
        let traversal = manager
            .traverse_relationships_for_execution(
                &execution_id,
                &["e2e-trace-1".to_string()],
                2,
                10,
            )
            .await
            .unwrap();
        assert_eq!(
            traversal["relationships"].as_array().unwrap().len(),
            1,
            "traversal must resolve the relationship edge from the navigation trace"
        );
        assert!(
            traversal["source_ids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == "e2e-source-1"),
            "traversal must discover the linked evidence source"
        );
        assert!(
            other_lease
                .search(
                    WorkspaceIndex::Evidence,
                    "navigation workspace evidence",
                    10
                )
                .await
                .unwrap()
                .is_empty(),
            "another execution must not observe this workspace's evidence"
        );

        // A delivery ACK fences new Agent admissions but must defer deletion
        // while a pending Agent task still belongs to this execution.
        let mut deferred_task = task.clone();
        deferred_task.task_id = format!("task-deferred-{}", Uuid::new_v4());
        deferred_task.correlation_id = format!("corr-deferred-{}", Uuid::new_v4());
        manager
            .enqueue_task(&execution_id, &deferred_task)
            .await
            .unwrap();
        manager
            .refresh_index(WorkspaceIndex::Metadata)
            .await
            .unwrap();

        let deferred = manager
            .cleanup_execution_after_delivery(&execution_id)
            .await
            .unwrap();
        assert_eq!(
            deferred, 0,
            "delivery ACK must defer deletion while an Agent task is pending"
        );
        assert!(
            manager
                .find_workspace_id(&execution_id)
                .await
                .unwrap()
                .is_some(),
            "the shared workspace must remain available until its Agent task is terminal"
        );

        assert!(manager
            .request_task_cancellation(&execution_id, &deferred_task.task_id)
            .await
            .unwrap());
        assert!(manager
            .acknowledge_task(&execution_id, &deferred_task.task_id, Duration::ZERO)
            .await
            .unwrap());
        manager
            .refresh_index(WorkspaceIndex::Metadata)
            .await
            .unwrap();

        let removed = manager.cleanup_deferred_workspaces(500).await.unwrap();
        assert!(
            removed > 0,
            "deferred cleanup must finish after the last Agent task becomes terminal"
        );
        assert!(
            manager
                .find_workspace_id(&execution_id)
                .await
                .unwrap()
                .is_none(),
            "deferred cleanup must remove the execution workspace metadata"
        );
        drop(lease);

        // Exercise the crash/disconnect fallback independently: stop the
        // second heartbeat, expire its metadata lease, then run the reclaimer.
        let other_workspace_id = other_lease.id().to_owned();
        drop(other_lease);
        let expire_url = manager
            .url(&format!(
                "{}/_update_by_query?refresh=true",
                manager.index_name(WorkspaceIndex::Metadata)
            ))
            .unwrap();
        let expired = manager
            .authenticated(manager.client.post(&expire_url))
            .json(&json!({
                "query": {
                    "bool": {
                        "filter": [
                            { "term": { "workspace_id": other_workspace_id } },
                            { "term": { "record_kind": "workspace_created" } }
                        ]
                    }
                },
                "script": {
                    "lang": "painless",
                    "source": "ctx._source.lease_expires_at_unix = 0;"
                }
            }))
            .send()
            .await
            .unwrap();
        assert!(
            expired.status().is_success(),
            "test must expire the orphan workspace lease"
        );
        let reclaimed = manager.reclaim_expired().await.unwrap();
        assert!(
            reclaimed > 0,
            "TTL reclaimer must delete an expired orphan workspace"
        );
        assert!(
            manager
                .find_workspace_id(&other_execution_id)
                .await
                .unwrap()
                .is_none(),
            "TTL recovery must remove the orphan workspace metadata"
        );
    }
}
