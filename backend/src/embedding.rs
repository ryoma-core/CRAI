use reqwest::Client;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    pin::Pin,
    time::{Duration, Instant},
};

/// Model-independent asynchronous embedding interface.
pub type EmbeddingFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>>;

pub trait EmbeddingProvider: Send + Sync {
    fn model_id(&self) -> &str;

    fn embed<'a>(&'a self, texts: &'a [String]) -> EmbeddingFuture<'a>;
}

/// Client for servers exposing the OpenAI-compatible /v1/embeddings endpoint.
pub struct OpenAiCompatibleEmbeddingProvider {
    client: Client,
    base_url: String,
    model: String,
    api_key: Option<String>,
}

impl OpenAiCompatibleEmbeddingProvider {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        Self::build(base_url, model, api_key, timeout)
    }

    fn build(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Result<Self, String> {
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let model = model.into();

        if base_url.is_empty() || model.trim().is_empty() {
            return Err("Embedding base URL and model must not be empty".into());
        }

        let client = Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|error| format!("Embedding HTTP client creation failed: {error}"))?;

        Ok(Self {
            client,
            base_url,
            model,
            api_key,
        })
    }
}

#[derive(Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: &'a [String],
}

#[derive(Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingResponseItem>,
}

#[derive(Deserialize)]
struct EmbeddingResponseItem {
    index: usize,
    embedding: Vec<f32>,
}

impl EmbeddingProvider for OpenAiCompatibleEmbeddingProvider {
    fn model_id(&self) -> &str {
        &self.model
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>> {
        Box::pin(async move {
            if texts.is_empty() {
                return Ok(Vec::new());
            }

            if texts.iter().any(|text| text.trim().is_empty()) {
                return Err("Embedding input contains an empty text".into());
            }

            let url = format!("{}/v1/embeddings", self.base_url);
            let mut request = self.client.post(url).json(&EmbeddingRequest {
                model: &self.model,
                input: texts,
            });

            if let Some(api_key) = &self.api_key {
                request = request.bearer_auth(api_key);
            }

            let response = request
                .send()
                .await
                .map_err(|error| format!("Embedding request failed: {error}"))?;

            let status = response.status();
            let body = response
                .text()
                .await
                .map_err(|error| format!("Embedding response read failed: {error}"))?;

            if !status.is_success() {
                return Err(format!(
                    "Embedding server returned HTTP {}: {}",
                    status.as_u16(),
                    body.chars().take(1000).collect::<String>()
                ));
            }

            let parsed: EmbeddingResponse = serde_json::from_str(&body)
                .map_err(|error| format!("Invalid embedding response: {error}"))?;

            if parsed.data.len() != texts.len() {
                return Err(format!(
                    "Embedding result count mismatch: expected {}, got {}",
                    texts.len(),
                    parsed.data.len()
                ));
            }

            let mut ordered: Vec<Option<Vec<f32>>> = vec![None; texts.len()];
            let mut dimensions = None;

            for item in parsed.data {
                if item.index >= texts.len() {
                    return Err(format!(
                        "Embedding response index out of range: {}",
                        item.index
                    ));
                }

                if item.embedding.is_empty()
                    || !item.embedding.iter().all(|value| value.is_finite())
                {
                    return Err(format!(
                        "Embedding at index {} is empty or contains non-finite values",
                        item.index
                    ));
                }

                match dimensions {
                    Some(expected) if expected != item.embedding.len() => {
                        return Err(format!(
                            "Embedding dimension mismatch: expected {expected}, got {}",
                            item.embedding.len()
                        ));
                    }
                    None => dimensions = Some(item.embedding.len()),
                    _ => {}
                }

                if ordered[item.index].replace(item.embedding).is_some() {
                    return Err(format!(
                        "Duplicate embedding response index: {}",
                        item.index
                    ));
                }
            }

            ordered
                .into_iter()
                .enumerate()
                .map(|(index, embedding)| {
                    embedding.ok_or_else(|| format!("Missing embedding result at index {index}"))
                })
                .collect()
        })
    }
}

/// Model-scoped embedding response cache with byte-bounded LRU eviction,
/// TTL expiry, and per-key request coalescing.
pub struct CachedEmbeddingProvider {
    inner: std::sync::Arc<dyn EmbeddingProvider>,
    state: std::sync::Arc<tokio::sync::Mutex<EmbeddingCacheState>>,
    max_bytes: usize,
    ttl: Duration,
}

struct EmbeddingCacheEntry {
    vector: Vec<f32>,
    expires_at: Instant,
    last_used: u64,
    bytes: usize,
}

#[derive(Default)]
struct EmbeddingCacheState {
    entries: HashMap<String, EmbeddingCacheEntry>,
    in_flight: HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>,
    bytes: usize,
    clock: u64,
}

impl CachedEmbeddingProvider {
    pub fn new(
        inner: std::sync::Arc<dyn EmbeddingProvider>,
        max_bytes: usize,
        ttl: Duration,
    ) -> Self {
        Self {
            inner,
            state: std::sync::Arc::new(tokio::sync::Mutex::new(EmbeddingCacheState::default())),
            max_bytes,
            ttl,
        }
    }

    pub fn from_environment(inner: std::sync::Arc<dyn EmbeddingProvider>) -> Self {
        let max_bytes = std::env::var("CRAI_EMBEDDING_CACHE_MAX_BYTES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| (1024 * 1024..=1024 * 1024 * 1024).contains(value))
            .unwrap_or(64 * 1024 * 1024);
        let ttl = std::env::var("CRAI_EMBEDDING_CACHE_TTL_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| (1..=86_400).contains(value))
            .unwrap_or(600);
        Self::new(inner, max_bytes, Duration::from_secs(ttl))
    }

    fn cache_key(&self, text: &str) -> String {
        let mut digest = Sha256::new();
        digest.update(self.inner.model_id().as_bytes());
        digest.update([0]);
        digest.update(text.as_bytes());
        format!("{:x}", digest.finalize())
    }
}

impl EmbeddingProvider for CachedEmbeddingProvider {
    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>> {
        Box::pin(async move {
            if texts.is_empty() {
                return Ok(Vec::new());
            }

            let keys = texts
                .iter()
                .map(|text| self.cache_key(text))
                .collect::<Vec<_>>();
            let mut results = HashMap::<String, Vec<f32>>::new();
            let mut missing = std::collections::BTreeMap::<String, String>::new();

            {
                let mut state = self.state.lock().await;
                let now = Instant::now();
                state.entries.retain(|_, entry| entry.expires_at > now);
                state.bytes = state.entries.values().map(|entry| entry.bytes).sum();
                for (key, text) in keys.iter().zip(texts) {
                    state.clock = state.clock.saturating_add(1);
                    let last_used = state.clock;
                    if let Some(entry) = state.entries.get_mut(key) {
                        entry.last_used = last_used;
                        results.insert(key.clone(), entry.vector.clone());
                    } else {
                        missing.entry(key.clone()).or_insert_with(|| text.clone());
                    }
                }
            }

            if !missing.is_empty() {
                // Acquire key locks in sorted order. Overlapping batches therefore
                // cannot deadlock and identical concurrent requests share one embed.
                let locks = {
                    let mut state = self.state.lock().await;
                    missing
                        .keys()
                        .map(|key| {
                            let lock = state
                                .in_flight
                                .get(key)
                                .and_then(std::sync::Weak::upgrade)
                                .unwrap_or_else(|| {
                                    let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
                                    state
                                        .in_flight
                                        .insert(key.clone(), std::sync::Arc::downgrade(&lock));
                                    lock
                                });
                            (key.clone(), lock)
                        })
                        .collect::<Vec<_>>()
                };
                let mut guards = Vec::with_capacity(locks.len());
                for (_, lock) in locks {
                    guards.push(lock.lock_owned().await);
                }

                let to_embed = {
                    let mut state = self.state.lock().await;
                    let now = Instant::now();
                    let mut to_embed = Vec::new();
                    for (key, text) in &missing {
                        state.clock = state.clock.saturating_add(1);
                        let last_used = state.clock;
                        if let Some(entry) = state
                            .entries
                            .get_mut(key)
                            .filter(|entry| entry.expires_at > now)
                        {
                            entry.last_used = last_used;
                            results.insert(key.clone(), entry.vector.clone());
                        } else {
                            to_embed.push((key.clone(), text.clone()));
                        }
                    }
                    to_embed
                };

                if !to_embed.is_empty() {
                    let batch = to_embed
                        .iter()
                        .map(|(_, text)| text.clone())
                        .collect::<Vec<_>>();
                    let vectors = self.inner.embed(&batch).await?;
                    if vectors.len() != to_embed.len() {
                        return Err(format!(
                            "Embedding cache inner provider returned {} vectors for {} inputs",
                            vectors.len(),
                            to_embed.len()
                        ));
                    }

                    let mut state = self.state.lock().await;
                    let now = Instant::now();
                    for ((key, _), vector) in to_embed.into_iter().zip(vectors) {
                        if vector.is_empty() || !vector.iter().all(|value| value.is_finite()) {
                            return Err(
                                "Embedding cache rejected an empty or non-finite vector".into()
                            );
                        }
                        let bytes = vector
                            .len()
                            .saturating_mul(std::mem::size_of::<f32>())
                            .saturating_add(key.len());
                        if bytes <= self.max_bytes {
                            state.clock = state.clock.saturating_add(1);
                            let last_used = state.clock;
                            if let Some(previous) = state.entries.remove(&key) {
                                state.bytes = state.bytes.saturating_sub(previous.bytes);
                            }
                            state.bytes = state.bytes.saturating_add(bytes);
                            state.entries.insert(
                                key.clone(),
                                EmbeddingCacheEntry {
                                    vector: vector.clone(),
                                    expires_at: now + self.ttl,
                                    last_used,
                                    bytes,
                                },
                            );
                            while state.bytes > self.max_bytes {
                                let oldest = state
                                    .entries
                                    .iter()
                                    .min_by_key(|(_, entry)| entry.last_used)
                                    .map(|(key, _)| key.clone());
                                let Some(oldest) = oldest else { break };
                                if let Some(evicted) = state.entries.remove(&oldest) {
                                    state.bytes = state.bytes.saturating_sub(evicted.bytes);
                                }
                            }
                        }
                        results.insert(key, vector);
                    }
                }

                drop(guards);
                let mut state = self.state.lock().await;
                state.in_flight.retain(|_, lock| lock.strong_count() > 0);
            }

            keys.iter()
                .map(|key| {
                    results
                        .get(key)
                        .cloned()
                        .ok_or_else(|| "Embedding cache lost a completed vector".to_string())
                })
                .collect()
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EmbeddingRecord {
    pub chunk_id: String,
    pub model_id: String,
    pub dimensions: usize,
    pub embedding: Vec<f32>,
}

/// JSONL-backed embedding cache. A store must be scoped to one model ID.
#[derive(Debug)]
pub struct EmbeddingStore {
    model_id: String,
    dimensions: Option<usize>,
    records: HashMap<String, EmbeddingRecord>,
    lazy_source: Option<LazyEmbeddingSource>,
}

#[derive(Debug)]
struct LazyEmbeddingSource {
    path: PathBuf,
    offsets: HashMap<String, (u64, u64)>,
    compatible_model_id: Option<String>,
}

impl EmbeddingStore {
    pub fn new(model_id: impl Into<String>) -> Result<Self, String> {
        let model_id = model_id.into();
        if model_id.trim().is_empty() {
            return Err("Embedding model ID must not be empty".into());
        }

        Ok(Self {
            model_id,
            dimensions: None,
            records: HashMap::new(),
            lazy_source: None,
        })
    }

    pub fn load(path: &Path, model_id: impl Into<String>) -> Result<Self, String> {
        Self::load_with_model_alias(path, model_id, None)
    }

    pub fn load_on_demand(path: &Path, model_id: impl Into<String>) -> Result<Self, String> {
        Self::load_on_demand_with_model_alias(path, model_id, None)
    }

    pub fn load_on_demand_with_model_alias(
        path: &Path,
        model_id: impl Into<String>,
        compatible_model_id: Option<&str>,
    ) -> Result<Self, String> {
        let model_id = model_id.into();
        let mut store = Self::new(model_id.clone())?;
        if !path.exists() {
            return Ok(store);
        }
        let file = std::fs::File::open(path)
            .map_err(|error| format!("Embedding store open failed: {error}"))?;
        let mut reader = BufReader::new(file);
        let mut offsets = HashMap::new();
        let mut line = Vec::new();
        let mut byte_offset = 0u64;
        let mut line_index = 0usize;
        let mut expected_dimensions = None;
        loop {
            line.clear();
            let line_bytes = reader.read_until(b'\n', &mut line).map_err(|error| {
                format!(
                    "Embedding store read failed at line {}: {error}",
                    line_index + 1
                )
            })?;
            if line_bytes == 0 {
                break;
            }
            line_index += 1;
            let raw = std::str::from_utf8(&line).map_err(|error| {
                format!("Embedding store UTF-8 error at line {line_index}: {error}")
            })?;
            if !raw.trim().is_empty() {
                let mut record: EmbeddingRecord = serde_json::from_str(raw).map_err(|error| {
                    format!("Invalid embedding record at line {line_index}: {error}")
                })?;
                if compatible_model_id == Some(record.model_id.as_str()) {
                    record.model_id = model_id.clone();
                }
                store.validate_record(&record).map_err(|error| {
                    format!("Invalid embedding record at line {line_index}: {error}")
                })?;
                match expected_dimensions {
                    Some(expected) if expected != record.dimensions => {
                        return Err(format!(
                            "Embedding dimension mismatch: expected {expected}, got {}",
                            record.dimensions
                        ));
                    }
                    None => expected_dimensions = Some(record.dimensions),
                    _ => {}
                }
                if offsets
                    .insert(record.chunk_id.clone(), (byte_offset, line_bytes as u64))
                    .is_some()
                {
                    return Err(format!(
                        "Duplicate embedding chunk ID '{}' at line {line_index}",
                        record.chunk_id
                    ));
                }
            }
            byte_offset = byte_offset.saturating_add(line_bytes as u64);
        }
        store.dimensions = expected_dimensions;
        store.lazy_source = Some(LazyEmbeddingSource {
            path: path.to_path_buf(),
            offsets,
            compatible_model_id: compatible_model_id.map(str::to_owned),
        });
        Ok(store)
    }

    /// Loads records produced under a previous model ID and normalizes that ID
    /// only when the caller has independently verified model-file identity.
    /// The source JSONL is read-only and is never rewritten.
    pub fn load_with_model_alias(
        path: &Path,
        model_id: impl Into<String>,
        compatible_model_id: Option<&str>,
    ) -> Result<Self, String> {
        let model_id = model_id.into();
        let mut store = Self::new(model_id.clone())?;

        if !path.exists() {
            return Ok(store);
        }

        let file = std::fs::File::open(path)
            .map_err(|error| format!("Embedding store open failed: {error}"))?;
        let file_size = file
            .metadata()
            .map_err(|error| format!("Embedding store metadata read failed: {error}"))?
            .len();
        let started = Instant::now();
        let report_progress = file_size >= 64 * 1024 * 1024;
        let reader = BufReader::new(file);
        let mut loaded_records = 0usize;

        for (line_index, line) in reader.lines().enumerate() {
            let line = line.map_err(|error| {
                format!(
                    "Embedding store read failed at line {}: {error}",
                    line_index + 1
                )
            })?;
            if line.trim().is_empty() {
                continue;
            }

            let mut record: EmbeddingRecord = serde_json::from_str(&line).map_err(|error| {
                format!(
                    "Invalid embedding record at line {}: {error}",
                    line_index + 1
                )
            })?;

            if compatible_model_id == Some(record.model_id.as_str()) {
                record.model_id = model_id.clone();
            }

            if store.get(&record.chunk_id).is_some() {
                return Err(format!(
                    "Duplicate embedding chunk ID '{}' at line {}",
                    record.chunk_id,
                    line_index + 1
                ));
            }

            store.insert(record).map_err(|error| {
                format!(
                    "Invalid embedding record at line {}: {error}",
                    line_index + 1
                )
            })?;
            loaded_records += 1;

            if report_progress && loaded_records.is_multiple_of(100_000) {
                eprintln!(
                    "Embedding store load progress: path={}, records={}, bytes={}, elapsed_secs={:.1}",
                    path.display(),
                    loaded_records,
                    file_size,
                    started.elapsed().as_secs_f64()
                );
            }
        }

        if report_progress {
            eprintln!(
                "Embedding store load complete: path={}, records={}, bytes={}, elapsed_secs={:.1}",
                path.display(),
                loaded_records,
                file_size,
                started.elapsed().as_secs_f64()
            );
        }

        Ok(store)
    }

    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    /// Returns the vector dimension shared by all records, if the store is non-empty.
    pub fn dimensions(&self) -> Option<usize> {
        self.dimensions
    }

    pub fn len(&self) -> usize {
        self.records.len().saturating_add(
            self.lazy_source
                .as_ref()
                .map_or(0, |source| source.offsets.len()),
        )
    }

    /// Returns whether the store currently contains no embedding records.
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
            && self
                .lazy_source
                .as_ref()
                .is_none_or(|source| source.offsets.is_empty())
    }

    /// Returns a loaded vector record. On-demand records are checked with contains()
    /// and read from JSONL only when needed by an embedding consumer.
    pub fn get(&self, chunk_id: &str) -> Option<&EmbeddingRecord> {
        self.records.get(chunk_id)
    }

    pub fn contains(&self, chunk_id: &str) -> bool {
        self.records.contains_key(chunk_id)
            || self
                .lazy_source
                .as_ref()
                .is_some_and(|source| source.offsets.contains_key(chunk_id))
    }

    /// Consumes the store and loads all vectors into the caller on request.
    /// Normal pipeline membership checks and saves do not call this eager API.
    pub fn into_records(self) -> Result<Vec<EmbeddingRecord>, String> {
        let mut records: Vec<EmbeddingRecord> = self.records.into_values().collect();
        let mut seen = records
            .iter()
            .map(|record| record.chunk_id.clone())
            .collect::<HashSet<_>>();
        if let Some(source) = self.lazy_source {
            let file = std::fs::File::open(&source.path)
                .map_err(|error| format!("On-demand embedding source open failed: {error}"))?;
            for (line_index, line) in BufReader::new(file).lines().enumerate() {
                let line = line.map_err(|error| {
                    format!(
                        "On-demand embedding source read failed at line {}: {error}",
                        line_index + 1
                    )
                })?;
                if line.trim().is_empty() {
                    continue;
                }
                let mut record: EmbeddingRecord = serde_json::from_str(&line).map_err(|error| {
                    format!(
                        "On-demand embedding source became invalid at line {}: {error}",
                        line_index + 1
                    )
                })?;
                if source.offsets.contains_key(&record.chunk_id)
                    && seen.insert(record.chunk_id.clone())
                {
                    if source.compatible_model_id.as_deref() == Some(record.model_id.as_str()) {
                        record.model_id = self.model_id.clone();
                    }
                    records.push(record);
                }
            }
        }
        Ok(records)
    }

    pub fn missing_ids<'a>(&self, chunk_ids: impl IntoIterator<Item = &'a str>) -> Vec<String> {
        chunk_ids
            .into_iter()
            .filter(|chunk_id| !self.contains(chunk_id))
            .map(str::to_string)
            .collect()
    }

    /// Removes cached vectors that are not part of the current generation.
    pub fn retain_chunk_ids<'a>(&mut self, chunk_ids: impl IntoIterator<Item = &'a str>) {
        let retained: HashSet<&str> = chunk_ids.into_iter().collect();
        self.records
            .retain(|chunk_id, _| retained.contains(chunk_id.as_str()));
        if let Some(source) = self.lazy_source.as_mut() {
            source
                .offsets
                .retain(|chunk_id, _| retained.contains(chunk_id.as_str()));
        }
        if self.records.is_empty()
            && self
                .lazy_source
                .as_ref()
                .is_none_or(|source| source.offsets.is_empty())
        {
            self.dimensions = None;
        }
    }

    /// Moves compatible cached vectors into this store without cloning vector buffers.
    // Retained as a tested cache-reconciliation primitive; no production caller is wired yet.
    #[allow(dead_code)]
    pub fn merge_from(&mut self, other: Self) -> Result<(), String> {
        if self.model_id != other.model_id {
            return Err(format!(
                "Embedding model mismatch: expected '{}', got '{}'",
                self.model_id, other.model_id
            ));
        }

        self.upsert(other.into_records()?)
    }

    /// Applies a batch atomically: validation errors leave the existing store unchanged.
    pub fn upsert(
        &mut self,
        records: impl IntoIterator<Item = EmbeddingRecord>,
    ) -> Result<(), String> {
        let batch: Vec<EmbeddingRecord> = records.into_iter().collect();
        let mut seen = HashSet::with_capacity(batch.len());
        let mut expected_dimensions = self.dimensions;

        // Validate the complete batch, including its compatibility with the
        // existing store, before mutating any record.
        for record in &batch {
            if !seen.insert(record.chunk_id.as_str()) {
                return Err(format!(
                    "Duplicate chunk ID in embedding batch: {}",
                    record.chunk_id
                ));
            }
            self.validate_record(record)?;

            match expected_dimensions {
                Some(expected) if expected != record.dimensions => {
                    return Err(format!(
                        "Embedding dimension mismatch: expected {expected}, got {}",
                        record.dimensions
                    ));
                }
                None => expected_dimensions = Some(record.dimensions),
                _ => {}
            }
        }

        for record in batch {
            if let Some(source) = self.lazy_source.as_mut() {
                source.offsets.remove(&record.chunk_id);
            }
            self.records.insert(record.chunk_id.clone(), record);
        }
        self.dimensions = expected_dimensions;

        Ok(())
    }

    /// Writes a validated batch directly without cloning its embedding vectors.
    /// The caller may then move the same records into the in-memory store.
    pub fn save_records(
        path: &Path,
        model_id: &str,
        records: &[EmbeddingRecord],
        existing_dimensions: Option<usize>,
    ) -> Result<(), String> {
        if records.is_empty() {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                format!("Embedding checkpoint directory creation failed: {error}")
            })?;
        }

        let mut seen = HashSet::with_capacity(records.len());
        let mut expected_dimensions = existing_dimensions;
        for record in records {
            if record.chunk_id.trim().is_empty() {
                return Err("Embedding chunk ID must not be empty".into());
            }
            if record.model_id != model_id {
                return Err(format!(
                    "Embedding model mismatch: expected '{}', got '{}'",
                    model_id, record.model_id
                ));
            }
            if record.dimensions == 0 || record.embedding.len() != record.dimensions {
                return Err(format!(
                    "Invalid embedding dimensions for '{}': declared {}, actual {}",
                    record.chunk_id,
                    record.dimensions,
                    record.embedding.len()
                ));
            }
            if !record.embedding.iter().all(|value| value.is_finite()) {
                return Err(format!(
                    "Embedding for '{}' contains a non-finite value",
                    record.chunk_id
                ));
            }
            if !seen.insert(record.chunk_id.as_str()) {
                return Err(format!(
                    "Duplicate chunk ID in embedding batch: {}",
                    record.chunk_id
                ));
            }
            match expected_dimensions {
                Some(expected) if expected != record.dimensions => {
                    return Err(format!(
                        "Embedding dimension mismatch: expected {expected}, got {}",
                        record.dimensions
                    ));
                }
                None => expected_dimensions = Some(record.dimensions),
                _ => {}
            }
        }

        let temporary = temporary_path(path);
        let result = (|| {
            {
                let file = std::fs::File::create(&temporary).map_err(|error| {
                    format!("Embedding checkpoint temp file creation failed: {error}")
                })?;
                let mut writer = std::io::BufWriter::new(file);
                let mut ordered: Vec<&EmbeddingRecord> = records.iter().collect();
                ordered.sort_unstable_by(|left, right| left.chunk_id.cmp(&right.chunk_id));
                for record in ordered {
                    serde_json::to_writer(&mut writer, record).map_err(|error| {
                        format!("Embedding checkpoint serialization failed: {error}")
                    })?;
                    writer
                        .write_all(b"\n")
                        .map_err(|error| format!("Embedding checkpoint write failed: {error}"))?;
                }
                writer
                    .flush()
                    .map_err(|error| format!("Embedding checkpoint flush failed: {error}"))?;
                writer.get_ref().sync_all().map_err(|error| {
                    format!("Embedding checkpoint durability sync failed: {error}")
                })?;
            }
            replace_file(&temporary, path)
        })();

        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("Embedding store directory creation failed: {error}"))?;
        }

        let temporary = temporary_path(path);
        let result = (|| {
            {
                let mut writer =
                    std::io::BufWriter::new(std::fs::File::create(&temporary).map_err(
                        |error| format!("Embedding store temp file creation failed: {error}"),
                    )?);

                if let Some(source) = self.lazy_source.as_ref() {
                    let file = std::fs::File::open(&source.path).map_err(|error| {
                        format!("On-demand embedding source open failed: {error}")
                    })?;
                    let reader = BufReader::new(file);
                    for (line_index, line) in reader.lines().enumerate() {
                        let line = line.map_err(|error| {
                            format!(
                                "On-demand embedding source read failed at line {}: {error}",
                                line_index + 1
                            )
                        })?;
                        if line.trim().is_empty() {
                            continue;
                        }
                        let mut record: EmbeddingRecord =
                            serde_json::from_str(&line).map_err(|error| {
                                format!(
                                    "On-demand embedding source became invalid at line {}: {error}",
                                    line_index + 1
                                )
                            })?;
                        if !source.offsets.contains_key(&record.chunk_id)
                            || self.records.contains_key(&record.chunk_id)
                        {
                            continue;
                        }
                        if source.compatible_model_id.as_deref() == Some(record.model_id.as_str()) {
                            record.model_id = self.model_id.clone();
                        }
                        serde_json::to_writer(&mut writer, &record)
                            .map_err(|error| format!("Embedding serialization failed: {error}"))?;
                        writer
                            .write_all(b"\n")
                            .map_err(|error| format!("Embedding store write failed: {error}"))?;
                    }
                }

                // Resident overlay records are bounded to generated/checkpoint vectors.
                // The base JSONL vectors above are streamed instead of retained in RAM.
                let mut ordered: Vec<_> = self.records.values().collect();
                ordered.sort_unstable_by(|left, right| left.chunk_id.cmp(&right.chunk_id));
                for record in ordered {
                    serde_json::to_writer(&mut writer, record)
                        .map_err(|error| format!("Embedding serialization failed: {error}"))?;
                    use std::io::Write;
                    writer
                        .write_all(b"\n")
                        .map_err(|error| format!("Embedding store write failed: {error}"))?;
                }

                use std::io::Write;
                writer
                    .flush()
                    .map_err(|error| format!("Embedding store flush failed: {error}"))?;
                writer
                    .get_ref()
                    .sync_all()
                    .map_err(|error| format!("Embedding store durability sync failed: {error}"))?;
            }

            replace_file(&temporary, path)
        })();

        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }

        result
    }

    fn insert(&mut self, record: EmbeddingRecord) -> Result<(), String> {
        self.validate_record(&record)?;

        match self.dimensions {
            Some(expected) if expected != record.dimensions => {
                return Err(format!(
                    "Embedding dimension mismatch: expected {expected}, got {}",
                    record.dimensions
                ));
            }
            None => self.dimensions = Some(record.dimensions),
            _ => {}
        }

        self.records.insert(record.chunk_id.clone(), record);
        Ok(())
    }

    fn validate_record(&self, record: &EmbeddingRecord) -> Result<(), String> {
        if record.chunk_id.trim().is_empty() {
            return Err("Embedding chunk ID must not be empty".into());
        }
        if record.model_id != self.model_id {
            return Err(format!(
                "Embedding model mismatch: expected '{}', got '{}'",
                self.model_id, record.model_id
            ));
        }
        if record.dimensions == 0 || record.embedding.len() != record.dimensions {
            return Err(format!(
                "Invalid embedding dimensions for '{}': declared {}, actual {}",
                record.chunk_id,
                record.dimensions,
                record.embedding.len()
            ));
        }
        if !record.embedding.iter().all(|value| value.is_finite()) {
            return Err(format!(
                "Embedding for '{}' contains a non-finite value",
                record.chunk_id
            ));
        }
        Ok(())
    }
}

fn temporary_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("embeddings.jsonl");
    path.with_file_name(format!("{file_name}.{}.tmp", uuid::Uuid::new_v4()))
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "Kernel32")]
    extern "system" {
        fn MoveFileExW(existing_name: *const u16, new_name: *const u16, flags: u32) -> i32;
    }

    // Checkpoint paths contain model and shard SHA-256 identifiers and can
    // exceed MAX_PATH. Use the Win32 extended-length namespace for absolute paths.
    fn extended_path(path: &Path) -> Vec<u16> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        let extended_prefix: Vec<u16> = "\\\\?\\".encode_utf16().collect();
        let unc_prefix: Vec<u16> = "\\\\?\\UNC\\".encode_utf16().collect();
        let mut result = if wide.starts_with(&extended_prefix) {
            wide
        } else if wide.starts_with(&[92, 92]) {
            unc_prefix
                .into_iter()
                .chain(wide.into_iter().skip(2))
                .collect()
        } else if path.is_absolute() {
            extended_prefix.into_iter().chain(wide).collect()
        } else {
            wide
        };
        result.push(0);
        result
    }

    let source_wide = extended_path(source);
    let target_wide = extended_path(target);
    // The temporary file is created beside the target, so replacement stays
    // on the same volume and does not require a copy-and-delete fallback.
    let replaced = unsafe {
        MoveFileExW(
            source_wide.as_ptr(),
            target_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if replaced == 0 {
        return Err(format!(
            "Embedding store replacement failed: {}; source={} (exists={}); target={} (exists={})",
            std::io::Error::last_os_error(),
            source.display(),
            source.is_file(),
            target.display(),
            target.exists(),
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> Result<(), String> {
    std::fs::rename(source, target).map_err(|error| {
        let parent = target.parent();
        format!(
            "Embedding store replacement failed: {error}; source={} (exists={}); target={} (exists={}); parent={} (exists={})",
            source.display(),
            source.is_file(),
            target.display(),
            target.exists(),
            parent.map(|path| path.display().to_string()).unwrap_or_else(|| "<none>".into()),
            parent.is_some_and(Path::is_dir),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(chunk_id: &str, model_id: &str, embedding: &[f32]) -> EmbeddingRecord {
        EmbeddingRecord {
            chunk_id: chunk_id.into(),
            model_id: model_id.into(),
            dimensions: embedding.len(),
            embedding: embedding.to_vec(),
        }
    }

    #[test]
    fn on_demand_jsonl_cache_streams_vectors_and_preserves_overrides() {
        let root =
            std::env::temp_dir().join(format!("crai-embedding-lazy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("source.jsonl");
        let output = root.join("output.jsonl");
        let mut original = EmbeddingStore::new("test-model").unwrap();
        original
            .upsert([
                record("chunk-a", "test-model", &[0.1, 0.2]),
                record("chunk-b", "test-model", &[0.3, 0.4]),
                record("chunk-c", "test-model", &[0.5, 0.6]),
            ])
            .unwrap();
        original.save(&source).unwrap();

        let mut lazy = EmbeddingStore::load_on_demand(&source, "test-model").unwrap();
        assert_eq!(lazy.len(), 3);
        assert!(lazy.contains("chunk-a"));
        assert!(
            lazy.get("chunk-a").is_none(),
            "lazy records must not retain decoded vectors"
        );
        assert_eq!(lazy.missing_ids(["chunk-a", "chunk-d"]), vec!["chunk-d"]);

        lazy.upsert([
            record("chunk-b", "test-model", &[0.7, 0.8]),
            record("chunk-d", "test-model", &[0.9, 1.0]),
        ])
        .unwrap();
        lazy.retain_chunk_ids(["chunk-a", "chunk-b", "chunk-d"]);
        lazy.save(&output).unwrap();

        let loaded = EmbeddingStore::load(&output, "test-model").unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded.get("chunk-a").unwrap().embedding, vec![0.1, 0.2]);
        assert_eq!(loaded.get("chunk-b").unwrap().embedding, vec![0.7, 0.8]);
        assert_eq!(loaded.get("chunk-d").unwrap().embedding, vec![0.9, 1.0]);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn store_reuses_existing_chunk_embeddings() {
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([record("chunk-a", "test-model", &[0.1, 0.2])])
            .unwrap();

        assert_eq!(
            store.missing_ids(["chunk-a", "chunk-b"]),
            vec!["chunk-b".to_string()]
        );
        assert_eq!(store.get("chunk-a").unwrap().embedding, vec![0.1, 0.2]);
        assert!(!store.is_empty());
    }

    #[test]
    fn save_records_atomically_replaces_an_existing_checkpoint() {
        let root =
            std::env::temp_dir().join(format!("crai-embedding-replace-{}", uuid::Uuid::new_v4()));
        let path = root.join("batch.jsonl");

        EmbeddingStore::save_records(
            &path,
            "test-model",
            &[record("chunk-a", "test-model", &[0.1, 0.2])],
            None,
        )
        .unwrap();
        EmbeddingStore::save_records(
            &path,
            "test-model",
            &[record("chunk-a", "test-model", &[0.8, 0.9])],
            None,
        )
        .unwrap();

        let loaded = EmbeddingStore::load(&path, "test-model").unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded.get("chunk-a").unwrap().embedding, vec![0.8, 0.9]);
        assert_eq!(
            std::fs::read_dir(&root).unwrap().count(),
            1,
            "successful replacement must not leave its temporary file behind"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn save_records_writes_sorted_checkpoint_without_mutating_input() {
        let root = std::env::temp_dir().join(format!(
            "crai-embedding-batch-save-{}",
            uuid::Uuid::new_v4()
        ));
        let path = root.join("batch.jsonl");
        let records = vec![
            record("chunk-b", "test-model", &[0.3, 0.4]),
            record("chunk-a", "test-model", &[0.1, 0.2]),
        ];

        EmbeddingStore::save_records(&path, "test-model", &records, None).unwrap();

        let contents = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains(r#""chunk-a""#));
        assert!(lines[1].contains(r#""chunk-b""#));
        assert_eq!(records[0].embedding, vec![0.3, 0.4]);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn upsert_dimension_failure_does_not_partially_mutate_store() {
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([record("existing", "test-model", &[0.1, 0.2])])
            .unwrap();

        let error = store
            .upsert([
                record("would-be-inserted", "test-model", &[0.3, 0.4]),
                record("invalid-dimension", "test-model", &[0.5, 0.6, 0.7]),
            ])
            .unwrap_err();

        assert!(error.contains("Embedding dimension mismatch"));
        assert_eq!(store.len(), 1);
        assert!(store.get("existing").is_some());
        assert!(store.get("would-be-inserted").is_none());
        assert!(store.get("invalid-dimension").is_none());
        assert_eq!(store.dimensions(), Some(2));
    }

    #[test]
    fn upsert_rejects_inconsistent_dimensions_within_batch_atomically() {
        let mut store = EmbeddingStore::new("test-model").unwrap();

        let error = store
            .upsert([
                record("first", "test-model", &[0.1, 0.2]),
                record("second", "test-model", &[0.3, 0.4, 0.5]),
            ])
            .unwrap_err();

        assert!(error.contains("Embedding dimension mismatch"));
        assert!(store.is_empty());
        assert_eq!(store.dimensions(), None);
    }

    #[test]
    fn store_merges_compatible_cache_without_changing_records() {
        let mut target = EmbeddingStore::new("test-model").unwrap();
        let mut checkpoint = EmbeddingStore::new("test-model").unwrap();
        checkpoint
            .upsert([record("chunk-a", "test-model", &[0.1, 0.2])])
            .unwrap();

        target.merge_from(checkpoint).unwrap();

        assert_eq!(target.len(), 1);
        assert_eq!(target.get("chunk-a").unwrap().embedding, vec![0.1, 0.2]);
    }

    #[test]
    fn store_prunes_embeddings_not_present_in_generation() {
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([
                record("keep", "test-model", &[0.1, 0.2]),
                record("remove", "test-model", &[0.3, 0.4]),
            ])
            .unwrap();

        store.retain_chunk_ids(["keep"]);

        assert_eq!(store.len(), 1);
        assert!(store.get("keep").is_some());
        assert!(store.get("remove").is_none());
        assert_eq!(store.dimensions(), Some(2));
    }

    #[test]
    fn store_load_rejects_duplicate_chunk_ids_instead_of_silently_overwriting() {
        let root = std::env::temp_dir().join(format!(
            "crai-duplicate-embeddings-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("embeddings.jsonl");
        let first = record("chunk-a", "test-model", &[0.1, 0.2]);
        let second = record("chunk-a", "test-model", &[0.9, 0.8]);
        let mut file = std::fs::File::create(&path).unwrap();
        serde_json::to_writer(&mut file, &first).unwrap();
        use std::io::Write;
        file.write_all(b"\n").unwrap();
        serde_json::to_writer(&mut file, &second).unwrap();
        file.write_all(b"\n").unwrap();

        let error = EmbeddingStore::load(&path, "test-model").unwrap_err();
        assert!(error.contains("Duplicate embedding chunk ID 'chunk-a'"));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn store_rejects_wrong_model_and_invalid_dimensions() {
        let mut store = EmbeddingStore::new("model-a").unwrap();
        assert!(store
            .upsert([record("chunk-a", "model-b", &[0.1, 0.2])])
            .is_err());
        assert!(store
            .upsert([EmbeddingRecord {
                chunk_id: "chunk-a".into(),
                model_id: "model-a".into(),
                dimensions: 3,
                embedding: vec![0.1, 0.2],
            }])
            .is_err());
    }

    #[test]
    fn store_rejects_mixed_dimensions_and_non_finite_values() {
        let mut store = EmbeddingStore::new("test-model").unwrap();
        assert!(store
            .upsert([
                record("chunk-a", "test-model", &[0.1, 0.2]),
                record("chunk-b", "test-model", &[0.1, 0.2, 0.3]),
            ])
            .is_err());
        assert!(store
            .upsert([record("chunk-c", "test-model", &[f32::NAN])])
            .is_err());
    }

    #[test]
    fn store_rejects_duplicate_ids_in_one_batch() {
        let mut store = EmbeddingStore::new("test-model").unwrap();
        assert!(store
            .upsert([
                record("chunk-a", "test-model", &[0.1, 0.2]),
                record("chunk-a", "test-model", &[0.3, 0.4]),
            ])
            .is_err());
    }

    #[test]
    fn store_serialization_is_deterministic_across_insertion_orders() {
        let first_path = std::env::temp_dir().join(format!(
            "crai-embeddings-order-a-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        let second_path = std::env::temp_dir().join(format!(
            "crai-embeddings-order-b-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        let records = [
            record("chunk-c", "test-model", &[0.5, 0.6]),
            record("chunk-a", "test-model", &[0.1, 0.2]),
            record("chunk-b", "test-model", &[0.3, 0.4]),
        ];
        let mut first = EmbeddingStore::new("test-model").unwrap();
        first.upsert(records.clone()).unwrap();
        let mut second = EmbeddingStore::new("test-model").unwrap();
        second.upsert(records.into_iter().rev()).unwrap();

        first.save(&first_path).unwrap();
        second.save(&second_path).unwrap();
        assert_eq!(
            std::fs::read(&first_path).unwrap(),
            std::fs::read(&second_path).unwrap()
        );
        let _ = std::fs::remove_file(first_path);
        let _ = std::fs::remove_file(second_path);
    }

    #[test]
    fn store_round_trips_jsonl_records() {
        let path =
            std::env::temp_dir().join(format!("crai-embeddings-{}.jsonl", uuid::Uuid::new_v4()));
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([record("chunk-a", "test-model", &[0.1, 0.2])])
            .unwrap();
        store.save(&path).unwrap();

        let loaded = EmbeddingStore::load(&path, "test-model").unwrap();
        assert_eq!(loaded.get("chunk-a"), store.get("chunk-a"));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn store_replaces_existing_jsonl_records() {
        let path = std::env::temp_dir().join(format!(
            "crai-embeddings-replace-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        let mut original = EmbeddingStore::new("test-model").unwrap();
        original
            .upsert([record("old-chunk", "test-model", &[0.1, 0.2])])
            .unwrap();
        original.save(&path).unwrap();

        let mut replacement = EmbeddingStore::new("test-model").unwrap();
        replacement
            .upsert([record("new-chunk", "test-model", &[0.3, 0.4])])
            .unwrap();
        replacement.save(&path).unwrap();

        let loaded = EmbeddingStore::load(&path, "test-model").unwrap();
        assert!(loaded.get("old-chunk").is_none());
        assert_eq!(loaded.get("new-chunk").unwrap().embedding, vec![0.3, 0.4]);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn store_rejects_corrupt_jsonl() {
        let path = std::env::temp_dir().join(format!(
            "crai-embeddings-corrupt-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "{invalid json}\n").unwrap();

        assert!(EmbeddingStore::load(&path, "test-model").is_err());
        let _ = std::fs::remove_file(path);
    }

    struct CountingEmbeddingProvider {
        calls: std::sync::atomic::AtomicUsize,
        delay: Duration,
    }

    impl EmbeddingProvider for CountingEmbeddingProvider {
        fn model_id(&self) -> &str {
            "cache-test-model"
        }

        fn embed<'a>(
            &'a self,
            texts: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>> {
            Box::pin(async move {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(self.delay).await;
                Ok(texts
                    .iter()
                    .map(|text| vec![text.len() as f32, 1.0])
                    .collect())
            })
        }
    }

    fn counting_provider(delay: Duration) -> std::sync::Arc<CountingEmbeddingProvider> {
        std::sync::Arc::new(CountingEmbeddingProvider {
            calls: std::sync::atomic::AtomicUsize::new(0),
            delay,
        })
    }

    #[tokio::test]
    async fn cached_provider_coalesces_concurrent_identical_requests() {
        let inner = counting_provider(Duration::from_millis(30));
        let cached =
            CachedEmbeddingProvider::new(inner.clone(), 1024 * 1024, Duration::from_secs(60));
        let input = vec!["same query".to_string()];
        let (first, second) = tokio::join!(cached.embed(&input), cached.embed(&input));
        assert_eq!(first.unwrap(), second.unwrap());
        assert_eq!(
            inner.calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "overlapping requests for the same input must share one provider call"
        );
    }

    #[tokio::test]
    async fn cached_provider_expires_entries_after_ttl() {
        let inner = counting_provider(Duration::ZERO);
        let cached =
            CachedEmbeddingProvider::new(inner.clone(), 1024 * 1024, Duration::from_millis(10));
        let input = vec!["ttl query".to_string()];
        cached.embed(&input).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        cached.embed(&input).await.unwrap();
        assert_eq!(
            inner.calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "expired vectors must be recomputed"
        );
    }

    #[tokio::test]
    async fn cached_provider_evicts_least_recently_used_vectors_by_byte_budget() {
        let inner = counting_provider(Duration::ZERO);
        let cached = CachedEmbeddingProvider::new(inner.clone(), 150, Duration::from_secs(60));
        cached
            .embed(&["first".to_string(), "second".to_string()])
            .await
            .unwrap();
        cached.embed(&["first".to_string()]).await.unwrap();
        cached.embed(&["third".to_string()]).await.unwrap();
        cached.embed(&["second".to_string()]).await.unwrap();
        assert_eq!(
            inner.calls.load(std::sync::atomic::Ordering::SeqCst),
            3,
            "accessing the first vector must protect it while the least-recently-used second vector is evicted"
        );
    }

    #[test]
    fn provider_validates_configuration() {
        assert!(OpenAiCompatibleEmbeddingProvider::new(
            "",
            "test-model",
            None,
            Duration::from_secs(10),
        )
        .is_err());
        assert!(OpenAiCompatibleEmbeddingProvider::new(
            "http://127.0.0.1:8081",
            "",
            None,
            Duration::from_secs(10),
        )
        .is_err());
    }
}
