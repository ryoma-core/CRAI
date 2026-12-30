//! Generation-scoped Elasticsearch dense-vector storage.
//!
//! Vector records are streamed from the immutable embedding JSONL source. No
//! corpus-sized Vec is built in process memory. A generation index is published
//! through an alias only after the complete bulk load and count validation.
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::{
    env,
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const DEFAULT_BATCH_RECORDS: usize = 128;
const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct ElasticsearchVectorStore {
    client: Client,
    endpoint: String,
    api_key: Option<String>,
    username: Option<String>,
    password: Option<String>,
    prefix: String,
    batch_records: usize,
    slots: Arc<Semaphore>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct VectorBuildReport {
    pub generation_id: String,
    pub model_id: String,
    pub index_name: String,
    pub alias_name: String,
    pub vector_count: usize,
    pub dimensions: usize,
    pub elapsed_ms: u128,
    pub batch_records: usize,
}

impl ElasticsearchVectorStore {
    pub fn from_env() -> Result<Option<Self>, String> {
        let Some(endpoint) = env::var("CRAI_ELASTICSEARCH_URL")
            .ok()
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
        else {
            return Ok(None);
        };
        if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
            return Err("CRAI_ELASTICSEARCH_URL must use http:// or https://".into());
        }
        let prefix = env::var("CRAI_ELASTICSEARCH_VECTOR_INDEX_PREFIX")
            .unwrap_or_else(|_| "crai-knowledge-v1".into())
            .to_ascii_lowercase();
        if prefix.is_empty()
            || !prefix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        {
            return Err(
                "CRAI_ELASTICSEARCH_VECTOR_INDEX_PREFIX contains invalid characters".into(),
            );
        }
        let timeout = env::var("CRAI_ELASTICSEARCH_VECTOR_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| (1..=300).contains(v))
            .unwrap_or(120);
        let batch_records = env::var("CRAI_ELASTICSEARCH_VECTOR_BATCH_RECORDS")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|v| (1..=512).contains(v))
            .unwrap_or(DEFAULT_BATCH_RECORDS);
        let client = Client::builder()
            .timeout(Duration::from_secs(timeout))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| format!("Elasticsearch vector client initialization failed: {e}"))?;
        Ok(Some(Self {
            client,
            endpoint,
            api_key: env::var("CRAI_ELASTICSEARCH_API_KEY").ok(),
            username: env::var("CRAI_ELASTICSEARCH_USERNAME").ok(),
            password: env::var("CRAI_ELASTICSEARCH_PASSWORD").ok(),
            prefix,
            batch_records,
            slots: Arc::new(Semaphore::new(2)),
        }))
    }

    fn request(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(key) = self.api_key.as_deref() {
            request.header("Authorization", format!("ApiKey {key}"))
        } else if let (Some(user), Some(password)) =
            (self.username.as_deref(), self.password.as_deref())
        {
            request.basic_auth(user, Some(password))
        } else {
            request
        }
    }

    fn model_key(model: &str) -> String {
        let digest = Sha256::digest(model.as_bytes());
        hex::encode(&digest[..8])
    }

    fn index_name(&self, generation: &str, model: &str) -> String {
        format!(
            "{}-{}-{}-{}",
            self.prefix,
            Self::safe_component(generation),
            Self::model_key(model),
            uuid::Uuid::new_v4().simple()
        )
    }

    fn alias_name(&self, model: &str) -> String {
        format!("{}-active-{}", self.prefix, Self::model_key(model))
    }

    fn safe_component(value: &str) -> String {
        let normalized: String = value
            .to_ascii_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        normalized.trim_matches('-').chars().take(96).collect()
    }

    async fn ensure_index(&self, index: &str, dimensions: usize) -> Result<(), String> {
        let url = format!("{}/{}", self.endpoint, index);
        let head = self
            .request(self.client.head(&url))
            .send()
            .await
            .map_err(|e| format!("Elasticsearch vector index probe failed: {e}"))?;
        if head.status().is_success() {
            return Err(format!(
                "Immutable vector index already exists: {index}; refusing to overwrite"
            ));
        }
        if head.status() != StatusCode::NOT_FOUND {
            return Err(format!(
                "Elasticsearch vector index probe returned HTTP {}",
                head.status()
            ));
        }
        let response = self.request(self.client.put(&url)).json(&json!({
            "settings": {"number_of_shards": 1, "number_of_replicas": 0, "refresh_interval": "-1"},
            "mappings": {"dynamic": false, "properties": {
                "chunk_id": {"type":"keyword"}, "generation_id":{"type":"keyword"},
                "model_id":{"type":"keyword"}, "dimensions":{"type":"integer"},
                "embedding":{"type":"dense_vector","dims":dimensions,"index":true,"similarity":"cosine"}
            }}
        })).send().await.map_err(|e| format!("Elasticsearch vector index creation failed: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "Elasticsearch vector index creation returned HTTP {}",
                response.status()
            ));
        }
        Ok(())
    }

    /// Build a new immutable index from JSONL with bounded streaming Bulk requests.
    pub async fn build_generation(
        &self,
        source: &Path,
        generation: &str,
        model: &str,
    ) -> Result<VectorBuildReport, String> {
        let _permit = self
            .slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "Elasticsearch vector build admission is closed".to_string())?;
        let started = Instant::now();
        let file = File::open(source).map_err(|e| format!("Open embedding source failed: {e}"))?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut first: Option<Value> = None;
        let mut line_number = 0usize;
        while reader
            .read_line(&mut line)
            .map_err(|e| format!("Read embedding source failed: {e}"))?
            > 0
        {
            line_number += 1;
            if !line.trim().is_empty() {
                first =
                    Some(serde_json::from_str(&line).map_err(|e| {
                        format!("Invalid embedding JSON at line {line_number}: {e}")
                    })?);
                break;
            }
            line.clear();
        }
        let first = first.ok_or("Embedding source is empty")?;
        if first.get("model_id").and_then(Value::as_str) != Some(model) {
            return Err(
                "First embedding record model_id does not match the configured model".into(),
            );
        }
        let dimensions = first
            .get("embedding")
            .and_then(Value::as_array)
            .map(Vec::len)
            .filter(|n| *n > 0)
            .ok_or("Embedding record has no non-empty embedding array")?;
        if first.get("dimensions").and_then(Value::as_u64) != Some(dimensions as u64) {
            return Err("First embedding record dimensions metadata is inconsistent".into());
        }
        let index = self.index_name(generation, model);
        let alias = self.alias_name(model);
        self.ensure_index(&index, dimensions).await?;

        let mut batch = Vec::<(String, Vec<f32>)>::with_capacity(self.batch_records);
        let mut batch_bytes = 0usize;
        let mut count = 0usize;
        let mut process_record = |value: Value,
                                  batch: &mut Vec<(String, Vec<f32>)>,
                                  batch_bytes: &mut usize,
                                  count: &mut usize|
         -> Result<(), String> {
            let id = value
                .get("chunk_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("Embedding record {} has no chunk_id", *count + 1))?
                .to_owned();
            if value.get("model_id").and_then(Value::as_str) != Some(model) {
                return Err(format!("Embedding model mismatch for {id}"));
            }
            if value.get("dimensions").and_then(Value::as_u64) != Some(dimensions as u64) {
                return Err(format!("Embedding metadata dimension mismatch for {id}"));
            }
            let values = value
                .get("embedding")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("Embedding for {id} is missing"))?;
            if values.len() != dimensions {
                return Err(format!(
                    "Embedding dimension mismatch for {id}: expected {dimensions}, got {}",
                    values.len()
                ));
            }
            let vector = values
                .iter()
                .map(|v| {
                    v.as_f64()
                        .filter(|n| n.is_finite())
                        .map(|n| n as f32)
                        .ok_or_else(|| format!("Embedding for {id} contains an invalid value"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if !vector.iter().all(|v| v.is_finite()) {
                return Err(format!("Embedding for {id} contains a non-finite value"));
            }
            let record_bytes = serde_json::to_vec(&vector)
                .map_err(|e| format!("Serialize embedding for {id}: {e}"))?
                .len()
                .saturating_add(id.len())
                .saturating_add(model.len())
                .saturating_add(256);
            if record_bytes > MAX_BATCH_BYTES
                || batch_bytes.saturating_add(record_bytes) > MAX_BATCH_BYTES
            {
                return Err("Embedding vector batch exceeded the 8 MiB budget; reduce CRAI_ELASTICSEARCH_VECTOR_BATCH_RECORDS".into());
            }
            *batch_bytes = batch_bytes.saturating_add(record_bytes);
            batch.push((id, vector));
            *count += 1;
            Ok(())
        };
        process_record(first, &mut batch, &mut batch_bytes, &mut count)?;
        loop {
            line.clear();
            let read = reader
                .read_line(&mut line)
                .map_err(|e| format!("Read embedding source failed: {e}"))?;
            if read == 0 {
                break;
            }
            line_number += 1;
            if line.trim().is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(&line)
                .map_err(|e| format!("Invalid embedding JSON at line {line_number}: {e}"))?;
            process_record(value, &mut batch, &mut batch_bytes, &mut count)?;
            if batch.len() >= self.batch_records {
                let flushed = batch.len();
                self.send_batch(&index, generation, model, &batch).await?;
                eprintln!("CRAI Elasticsearch vector indexing: generation={generation}, model={model}, batch_records={flushed}, indexed_records={count}, elapsed_ms={}", started.elapsed().as_millis());
                batch.clear();
                batch_bytes = 0;
            }
        }
        if !batch.is_empty() {
            let flushed = batch.len();
            self.send_batch(&index, generation, model, &batch).await?;
            eprintln!("CRAI Elasticsearch vector indexing: generation={generation}, model={model}, batch_records={flushed}, indexed_records={count}, elapsed_ms={}", started.elapsed().as_millis());
        }
        if count == 0 {
            return Err("No embedding records were indexed".into());
        }
        let settings_url = format!("{}/{}/_settings", self.endpoint, index);
        let settings = self
            .request(self.client.put(&settings_url))
            .json(&json!({"index":{"refresh_interval":"5s"}}))
            .send()
            .await
            .map_err(|e| format!("Restore vector refresh interval failed: {e}"))?;
        if !settings.status().is_success() {
            return Err(format!(
                "Restore vector refresh interval returned HTTP {}",
                settings.status()
            ));
        }
        let refresh = self
            .request(
                self.client
                    .post(format!("{}/{}/_refresh", self.endpoint, index)),
            )
            .send()
            .await
            .map_err(|e| format!("Vector index refresh failed: {e}"))?;
        if !refresh.status().is_success() {
            return Err(format!(
                "Vector index refresh returned HTTP {}",
                refresh.status()
            ));
        }
        let count_response = self
            .request(
                self.client
                    .get(format!("{}/{}/_count", self.endpoint, index)),
            )
            .send()
            .await
            .map_err(|e| format!("Vector count validation failed: {e}"))?;
        if !count_response.status().is_success() {
            return Err(format!(
                "Vector count validation returned HTTP {}",
                count_response.status()
            ));
        }
        let count_payload: Value = count_response
            .json()
            .await
            .map_err(|e| format!("Invalid vector count response: {e}"))?;
        let indexed = count_payload
            .get("count")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        if indexed != count {
            return Err(format!("Vector index count mismatch: source={count}, indexed={indexed}; alias was not changed"));
        }
        self.publish_alias(&alias, &index).await?;
        eprintln!("CRAI Elasticsearch vector build: generation={generation}, model={model}, vectors={count}, dimensions={dimensions}, elapsed_ms={}", started.elapsed().as_millis());
        Ok(VectorBuildReport {
            generation_id: generation.into(),
            model_id: model.into(),
            index_name: index,
            alias_name: alias,
            vector_count: count,
            dimensions,
            elapsed_ms: started.elapsed().as_millis(),
            batch_records: self.batch_records,
        })
    }

    async fn send_batch(
        &self,
        index: &str,
        generation: &str,
        model: &str,
        batch: &[(String, Vec<f32>)],
    ) -> Result<(), String> {
        let mut body = String::new();
        for (id, vector) in batch {
            body.push_str(
                &serde_json::to_string(&json!({"index":{"_index":index,"_id":id}}))
                    .map_err(|e| e.to_string())?,
            );
            body.push('\n');
            body.push_str(&serde_json::to_string(&json!({"chunk_id":id,"generation_id":generation,"model_id":model,"dimensions":vector.len(),"embedding":vector})).map_err(|e| e.to_string())?);
            body.push('\n');
        }
        let mut last_error = String::new();
        for attempt in 0..3 {
            let response = self
                .request(
                    self.client
                        .post(format!("{}/_bulk?refresh=false", self.endpoint)),
                )
                .header("Content-Type", "application/x-ndjson")
                .body(body.clone())
                .send()
                .await;
            let response = match response {
                Ok(response) => response,
                Err(error) => {
                    last_error = error.to_string();
                    if attempt < 2 {
                        tokio::time::sleep(Duration::from_millis(200 * (attempt + 1) as u64)).await;
                        continue;
                    }
                    return Err(format!(
                        "Elasticsearch vector Bulk transport failed after 3 attempts: {last_error}"
                    ));
                }
            };
            let status = response.status();
            if matches!(status.as_u16(), 429 | 502 | 503 | 504) && attempt < 2 {
                last_error = format!("HTTP {status}");
                tokio::time::sleep(Duration::from_millis(200 * (attempt + 1) as u64)).await;
                continue;
            }
            let bytes = response
                .bytes()
                .await
                .map_err(|e| format!("Read vector Bulk response failed: {e}"))?;
            if bytes.len() > MAX_RESPONSE_BYTES {
                return Err("Elasticsearch vector Bulk response exceeded size limit".into());
            }
            if !status.is_success() {
                return Err(format!("Elasticsearch vector Bulk returned HTTP {status}"));
            }
            let payload: Value = serde_json::from_slice(&bytes)
                .map_err(|e| format!("Invalid vector Bulk response: {e}"))?;
            if payload.get("errors").and_then(Value::as_bool) == Some(true) {
                let failed = payload
                    .get("items")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|item| item.get("index").and_then(|v| v.get("error")).is_some())
                    .count();
                return Err(format!("Elasticsearch vector Bulk reported {failed} failed items; index remains unpublished"));
            }
            return Ok(());
        }
        Err(format!("Elasticsearch vector Bulk failed: {last_error}"))
    }

    async fn publish_alias(&self, alias: &str, index: &str) -> Result<(), String> {
        // Keep prior immutable generation indices attached. In-flight queries
        // may still hold an older Generation snapshot while a new one publishes;
        // the generation filter selects exactly one index's records.
        let response = self
            .request(self.client.post(format!("{}/_aliases", self.endpoint)))
            .json(&json!({
                "actions":[{"add":{"index":index,"alias":alias}}]
            }))
            .send()
            .await
            .map_err(|e| format!("Publish vector alias failed: {e}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "Publish vector alias returned HTTP {}",
                response.status()
            ));
        }
        Ok(())
    }

    pub async fn alias_available(&self, model: &str) -> bool {
        let alias = self.alias_name(model);
        self.request(self.client.head(format!("{}/{}", self.endpoint, alias)))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success())
    }

    pub async fn search(
        &self,
        generation: &str,
        model: &str,
        vector: &[f32],
        top_k: usize,
    ) -> Result<Vec<(String, f32)>, String> {
        if vector.is_empty() || !vector.iter().all(|v| v.is_finite()) || top_k == 0 {
            return Ok(Vec::new());
        }
        let alias = self.alias_name(model);
        let response = self.request(self.client.post(format!("{}/{}/_search", self.endpoint, alias))).json(&json!({
            "size":top_k, "_source":["chunk_id"],
            "query":{"knn":{"field":"embedding","query_vector":vector,"k":top_k,"num_candidates":top_k.saturating_mul(4).max(top_k),"filter":{"term":{"generation_id":generation}}}}
        })).send().await.map_err(|e| format!("Elasticsearch kNN request failed: {e}"))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| format!("Read Elasticsearch kNN response failed: {e}"))?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err("Elasticsearch kNN response exceeded size limit".into());
        }
        if !status.is_success() {
            return Err(format!("Elasticsearch kNN returned HTTP {status}"));
        }
        let payload: Value = serde_json::from_slice(&bytes)
            .map_err(|e| format!("Invalid Elasticsearch kNN response: {e}"))?;
        Ok(payload
            .pointer("/hits/hits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|hit| {
                Some((
                    hit.pointer("/_source/chunk_id")?.as_str()?.to_owned(),
                    hit.get("_score")?.as_f64()? as f32,
                ))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_key_is_stable_and_separates_models() {
        assert_eq!(
            ElasticsearchVectorStore::model_key("model-a"),
            ElasticsearchVectorStore::model_key("model-a")
        );
        assert_ne!(
            ElasticsearchVectorStore::model_key("model-a"),
            ElasticsearchVectorStore::model_key("model-b")
        );
        assert_eq!(ElasticsearchVectorStore::model_key("model-a").len(), 16);
    }

    #[test]
    fn generation_component_is_safe_for_elasticsearch_index_names() {
        let value = ElasticsearchVectorStore::safe_component("Generation/2026:ABC");
        assert_eq!(value, "generation-2026-abc");
        assert!(value.bytes().all(|byte| byte.is_ascii_lowercase()
            || byte.is_ascii_digit()
            || byte == b'-'
            || byte == b'_'));
    }
}
