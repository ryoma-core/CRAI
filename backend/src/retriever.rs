use crate::{
    bm25::SearchResult, disk_bm25::DiskBm25Index, elasticsearch_vector::ElasticsearchVectorStore,
    embedding::EmbeddingProvider, vector_search::reciprocal_rank_fusion,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub const MAX_WORKSPACE_CHUNK_SOURCE_BYTES: usize = 224 * 1024;

#[derive(Debug, Clone)]
pub struct RetrievedChunk {
    pub chunk_id: String,
    pub document_id: String,
    pub source_path: String,
    pub extension: String,
    pub category: String,
    pub subcategory: String,
    pub source_size_bytes: u64,
    pub chunk_index: usize,
    pub content: String,
    pub score: f64,
    pub generation_id: Option<String>,
    pub source_sha256: Option<String>,
}

/// Ranked Chunk identity without loading its body from the immutable JSONL source.
/// Callers can resolve these references in bounded batches after ranking.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RankedChunkRef {
    pub chunk_id: String,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RetrievalChannelHit {
    pub query_index: usize,
    pub channel: String,
    pub chunk_id: String,
    pub rank: usize,
    pub score: Option<f64>,
    pub distance: Option<f64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RetrievalChannelMetrics {
    pub channel: String,
    pub hit_count: usize,
    pub unique_chunk_count: usize,
    pub queries_with_hits: usize,
    pub mean_reciprocal_rank: f64,
}

/// Per-channel ranking quality summary. Scores/distances are deliberately not
/// averaged together because BM25 scores and ANN distances have different units.
#[derive(Debug, Clone, Serialize)]
pub struct RetrievalRunTrace {
    pub channel_hits: Vec<RetrievalChannelHit>,
    pub channel_metrics: Vec<RetrievalChannelMetrics>,
    pub fallback_reasons: Vec<String>,
}

/// Machine-readable outcome for callers that must distinguish a valid empty
/// result from a provider/index failure or an elapsed retrieval deadline.
#[derive(Debug, Clone, PartialEq)]
pub enum TypedRetrievalOutcome {
    Success,
    Empty,
    Partial(Vec<String>),
    Timeout,
    Failure(String),
}

#[derive(Debug, Clone)]
pub struct TypedRetrievalResult {
    pub outcome: TypedRetrievalOutcome,
    pub results: Vec<RetrievedChunk>,
}

fn all_vector_channels_empty(
    local_hnsw_hits: usize,
    elasticsearch_knn_hits: usize,
    secondary_hnsw_hits: usize,
) -> bool {
    local_hnsw_hits == 0 && elasticsearch_knn_hits == 0 && secondary_hnsw_hits == 0
}

/// Bound persisted channel detail while retaining complete aggregate metrics.
/// The User DB writer intentionally caps each durable request at 1 MiB.
pub const MAX_PERSISTED_CHANNEL_HITS_PER_QUERY_CHANNEL: usize = 32;

pub fn bounded_channel_hits(
    hits: &[RetrievalChannelHit],
    per_query_channel_limit: usize,
) -> Vec<RetrievalChannelHit> {
    let mut counts = HashMap::<(usize, String), usize>::new();
    hits.iter()
        .filter_map(|hit| {
            let count = counts
                .entry((hit.query_index, hit.channel.clone()))
                .or_default();
            if *count >= per_query_channel_limit {
                return None;
            }
            *count += 1;
            Some(hit.clone())
        })
        .collect()
}

fn summarize_channel_hits(
    hits: &[RetrievalChannelHit],
    query_count: usize,
) -> Vec<RetrievalChannelMetrics> {
    let mut by_channel = BTreeMap::<String, Vec<&RetrievalChannelHit>>::new();
    for hit in hits {
        by_channel.entry(hit.channel.clone()).or_default().push(hit);
    }

    by_channel
        .into_iter()
        .map(|(channel, channel_hits)| {
            let mut unique_chunks = HashSet::new();
            let mut best_rank_by_query = BTreeMap::<usize, usize>::new();
            for hit in &channel_hits {
                unique_chunks.insert(hit.chunk_id.as_str());
                best_rank_by_query
                    .entry(hit.query_index)
                    .and_modify(|rank| *rank = (*rank).min(hit.rank))
                    .or_insert(hit.rank);
            }
            let reciprocal_rank_sum = best_rank_by_query
                .values()
                .map(|rank| 1.0 / (*rank as f64))
                .sum::<f64>();
            RetrievalChannelMetrics {
                channel,
                hit_count: channel_hits.len(),
                unique_chunk_count: unique_chunks.len(),
                queries_with_hits: best_rank_by_query.len(),
                mean_reciprocal_rank: if query_count == 0 {
                    0.0
                } else {
                    reciprocal_rank_sum / query_count as f64
                },
            }
        })
        .collect()
}

pub struct Retriever {
    index: Option<Arc<DiskBm25Index>>,
    ann_artifact_path: Option<PathBuf>,
    ann_generation_id: Option<String>,
    ann_model_id: Option<String>,
    ann_vector_count: usize,
    embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
    document_count: usize,
    source_path: Option<PathBuf>,
    generation_id: Option<String>,
    vector_index_state: &'static str,
    vector_index_error: Option<String>,
    embedding_records: usize,
    matched_embedding_records: usize,
    unmatched_embedding_records: usize,
    sample_unmatched_embedding_ids: Vec<String>,
    sample_missing_chunk_ids: Vec<String>,
    secondary_ann_artifact_path: Option<PathBuf>,
    secondary_ann_generation_id: Option<String>,
    secondary_ann_model_id: Option<String>,
    secondary_ann_vector_count: usize,
    secondary_embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
    secondary_vector_index_state: &'static str,
    secondary_vector_index_error: Option<String>,
    elasticsearch_vector_store: Option<Arc<ElasticsearchVectorStore>>,
    elasticsearch_embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
}

impl Retriever {
    pub fn new() -> Self {
        Self {
            index: None,
            ann_artifact_path: None,
            ann_generation_id: None,
            ann_model_id: None,
            ann_vector_count: 0,
            embedding_provider: None,
            document_count: 0,
            source_path: None,
            generation_id: None,
            vector_index_state: "provider_unconfigured",
            vector_index_error: None,
            embedding_records: 0,
            matched_embedding_records: 0,
            unmatched_embedding_records: 0,
            sample_unmatched_embedding_ids: Vec::new(),
            sample_missing_chunk_ids: Vec::new(),
            secondary_ann_artifact_path: None,
            secondary_ann_generation_id: None,
            secondary_ann_model_id: None,
            secondary_ann_vector_count: 0,
            secondary_embedding_provider: None,
            secondary_vector_index_state: "provider_unconfigured",
            secondary_vector_index_error: None,
            elasticsearch_vector_store: match ElasticsearchVectorStore::from_env() {
                Ok(Some(store)) => {
                    eprintln!("CRAI Elasticsearch vector provider configured.");
                    Some(Arc::new(store))
                }
                Ok(None) => {
                    eprintln!(
                        "CRAI Elasticsearch vector provider is not configured: CRAI_ELASTICSEARCH_URL is unset."
                    );
                    None
                }
                Err(error) => {
                    eprintln!("CRAI Elasticsearch vector provider configuration failed: {error}");
                    None
                }
            },
            elasticsearch_embedding_provider: None,
        }
    }

    /// Loads the latest legacy Chunk file and, when available, its optional
    /// sidecar embedding store. The original Chunk JSONL is never modified.
    pub fn load_latest_with_provider(
        chunks_root: &Path,
        provider: Option<Arc<dyn EmbeddingProvider>>,
    ) -> Result<Self, String> {
        let ann_enabled = std::env::var("CRAI_KNOWLEDGE_ANN_ENABLED")
            .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE"));
        Self::load_latest_with_providers(chunks_root, provider, None, ann_enabled)
    }

    pub(crate) fn load_latest_with_providers(
        chunks_root: &Path,
        primary_provider: Option<Arc<dyn EmbeddingProvider>>,
        secondary_provider: Option<Arc<dyn EmbeddingProvider>>,
        ann_enabled: bool,
    ) -> Result<Self, String> {
        if !chunks_root.is_dir() {
            return Ok(Self::new());
        }

        let mut files: Vec<PathBuf> = std::fs::read_dir(chunks_root)
            .map_err(|e| format!("Failed to read Chunk directory: {e}"))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.is_file()
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .map(|name| name.starts_with("chunks-"))
                        .unwrap_or(false)
                    && path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
            })
            .collect();

        files.sort_by_key(|path| {
            std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::UNIX_EPOCH)
        });

        match files.pop() {
            Some(chunks_path) => {
                let embeddings_path = chunks_path.with_extension("embeddings.jsonl");
                Self::load_generation_with_providers(
                    &chunks_path,
                    &embeddings_path,
                    primary_provider,
                    secondary_provider,
                    ann_enabled,
                )
            }
            None => Ok(Self::new()),
        }
    }

    /// Loads one immutable generation. Vector retrieval is enabled only when
    /// both the configured provider and a matching, valid embedding store exist.
    pub fn load_generation(
        chunks_path: &Path,
        embeddings_path: &Path,
        provider: Option<Arc<dyn EmbeddingProvider>>,
    ) -> Result<Self, String> {
        let ann_enabled = std::env::var("CRAI_KNOWLEDGE_ANN_ENABLED")
            .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE"));
        Self::load_generation_with_ann_policy(chunks_path, embeddings_path, provider, ann_enabled)
    }

    /// Loads primary and optional secondary embedding channels against the same immutable generation.
    /// Each channel is validated independently so a stale secondary artifact never disables primary/BM25.
    pub(crate) fn load_generation_with_providers(
        chunks_path: &Path,
        embeddings_path: &Path,
        primary_provider: Option<Arc<dyn EmbeddingProvider>>,
        secondary_provider: Option<Arc<dyn EmbeddingProvider>>,
        ann_enabled: bool,
    ) -> Result<Self, String> {
        let mut retriever = Self::load_generation_with_ann_policy(
            chunks_path,
            embeddings_path,
            primary_provider,
            ann_enabled,
        )?;
        retriever.load_secondary_generation(chunks_path, secondary_provider, ann_enabled)?;
        Ok(retriever)
    }

    fn load_secondary_generation(
        &mut self,
        chunks_path: &Path,
        provider: Option<Arc<dyn EmbeddingProvider>>,
        ann_enabled: bool,
    ) -> Result<(), String> {
        let Some(provider) = provider else {
            self.secondary_vector_index_state = "provider_unconfigured";
            return Ok(());
        };
        if !ann_enabled {
            self.secondary_vector_index_state = "ann_opted_out";
            self.secondary_vector_index_error = Some(
                "ANN is disabled; set CRAI_KNOWLEDGE_ANN_ENABLED=1 to load secondary ANN".into(),
            );
            return Ok(());
        }

        let is_legacy_chunk_file = chunks_path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|name| name.starts_with("chunks-"));
        let embeddings_path = if is_legacy_chunk_file {
            chunks_path.with_extension("embeddings.secondary.jsonl")
        } else {
            chunks_path.with_file_name("embeddings.secondary.jsonl")
        };
        if !embeddings_path.is_file() {
            self.secondary_vector_index_state = "embedding_source_missing";
            self.secondary_vector_index_error = Some(
                "Secondary embedding JSONL is missing; other retrieval channels remain active"
                    .into(),
            );
            return Ok(());
        }

        let generation_dir = chunks_path
            .parent()
            .ok_or("Chunk generation directory is missing")?;
        let (generation_id, artifact_root) = if generation_dir
            .parent()
            .and_then(Path::file_name)
            .and_then(|value| value.to_str())
            == Some("Generations")
        {
            let generation_id = generation_dir
                .file_name()
                .and_then(|value| value.to_str())
                .ok_or("Generation ID is invalid")?
                .to_string();
            let knowledge_root = generation_dir
                .parent()
                .and_then(Path::parent)
                .ok_or("Knowledge root could not be resolved from Generation path")?;
            (generation_id, knowledge_root.join("ANNArtifacts"))
        } else {
            let generation_id = chunks_path
                .file_stem()
                .and_then(|value| value.to_str())
                .ok_or("Legacy Chunk filename is invalid")?
                .to_string();
            (generation_id, generation_dir.join("ANNArtifacts"))
        };

        let result = (|| -> Result<(PathBuf, usize), String> {
            let artifact = crate::ann_hnsw::find_generation_artifact(
                &artifact_root,
                &generation_id,
                provider.model_id(),
            )?
            .ok_or_else(|| {
                format!(
                    "No secondary ANN artifact for generation '{}' and model '{}'",
                    generation_id,
                    provider.model_id()
                )
            })?;
            let count = crate::ann_hnsw::validate_artifact_against_source(
                &artifact,
                &embeddings_path,
                &generation_id,
                provider.model_id(),
            )?;
            let mapping = self
                .index
                .as_ref()
                .ok_or("Disk BM25 index is unavailable during secondary ANN mapping validation")?
                .validate_chunk_mapping(&artifact.join("chunk_ids.jsonl"))?;
            if mapping.total != count || mapping.matched == 0 || mapping.duplicate > 0 {
                return Err(format!(
                    "Secondary ANN mapping mismatch: {} rows, {} vectors, {} matched, {} duplicates",
                    mapping.total, count, mapping.matched, mapping.duplicate
                ));
            }
            Ok((artifact, count))
        })();

        match result {
            Ok((artifact, count)) => {
                self.secondary_ann_artifact_path = Some(artifact);
                self.secondary_ann_generation_id = Some(generation_id);
                self.secondary_ann_model_id = Some(provider.model_id().to_string());
                self.secondary_ann_vector_count = count;
                self.secondary_embedding_provider = Some(provider);
                self.secondary_vector_index_state = "ready";
                self.secondary_vector_index_error = None;
            }
            Err(error) => {
                self.secondary_vector_index_state = "ann_unavailable";
                self.secondary_vector_index_error = Some(error);
                // Secondary is an optional independent channel. Preserve the
                // primary ANN and lexical indexes when it cannot be loaded.
            }
        }
        Ok(())
    }

    pub(crate) fn load_generation_with_ann_policy(
        chunks_path: &Path,
        embeddings_path: &Path,
        provider: Option<Arc<dyn EmbeddingProvider>>,
        ann_enabled: bool,
    ) -> Result<Self, String> {
        let mut retriever = Self::new();
        retriever.load(chunks_path)?;

        retriever.elasticsearch_embedding_provider = provider.clone();
        let Some(provider) = provider else {
            return Ok(retriever);
        };

        if !ann_enabled {
            retriever.vector_index_state = "ann_opted_out";
            retriever.vector_index_error = Some(
                "ANN is disabled by default; set CRAI_KNOWLEDGE_ANN_ENABLED=1 to load a prebuilt artifact".into()
            );
            return Ok(retriever);
        }

        if !embeddings_path.is_file() {
            retriever.vector_index_state = "embedding_source_missing";
            retriever.vector_index_error =
                Some("Embedding JSONL is missing; BM25 remains active".into());
            return Ok(retriever);
        }
        let generation_dir = chunks_path
            .parent()
            .ok_or("Chunk generation directory is missing")?;
        let (generation_id, knowledge_root) =
            if generation_dir.file_name().and_then(|v| v.to_str()) == Some("Generations") {
                return Err("Generation directory path is missing its ID component".into());
            } else if generation_dir
                .parent()
                .and_then(Path::file_name)
                .and_then(|v| v.to_str())
                == Some("Generations")
            {
                (
                    generation_dir
                        .file_name()
                        .and_then(|name| name.to_str())
                        .ok_or("Generation ID is invalid")?
                        .to_string(),
                    generation_dir
                        .parent()
                        .and_then(Path::parent)
                        .ok_or("Knowledge root could not be resolved from Generation path")?
                        .to_path_buf(),
                )
            } else {
                (
                    chunks_path
                        .file_stem()
                        .and_then(|name| name.to_str())
                        .ok_or("Legacy Chunk filename is invalid")?
                        .to_string(),
                    generation_dir
                        .parent()
                        .unwrap_or(generation_dir)
                        .to_path_buf(),
                )
            };
        let ann_result =
            (|| -> Result<(PathBuf, usize, crate::disk_bm25::ChunkMappingValidation), String> {
                let artifact_root = if generation_dir
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|v| v.to_str())
                    == Some("Generations")
                {
                    knowledge_root.join("ANNArtifacts")
                } else {
                    generation_dir.join("ANNArtifacts")
                };

                crate::ann_hnsw::recover_stale_ann_staging(
                    &artifact_root,
                    std::time::Duration::from_secs(7 * 24 * 60 * 60),
                )?;
                let existing_artifact = crate::ann_hnsw::find_generation_artifact(
                    &artifact_root,
                    &generation_id,
                    provider.model_id(),
                )?;
                let Some(path) = existing_artifact else {
                    return Err("No prebuilt ANN artifact exists for this Generation and model; use the explicit ANN build endpoint".into());
                };
                let count = crate::ann_hnsw::validate_artifact_against_source(
                    &path,
                    embeddings_path,
                    &generation_id,
                    provider.model_id(),
                )?;
                let mapping = retriever
                    .index
                    .as_ref()
                    .ok_or("Disk BM25 index is unavailable during ANN mapping validation")?
                    .validate_chunk_mapping(&path.join("chunk_ids.jsonl"))?;
                Ok((path, count, mapping))
            })();

        let (artifact_path, vector_count, mapping) = match ann_result {
            Ok(result) => result,
            Err(error) => {
                // ANN is an optional acceleration path. A graph build or
                // artifact validation failure must not take the lexical index
                // or a fully built Knowledge Generation offline.
                retriever.vector_index_state = "ann_unavailable";
                retriever.vector_index_error = Some(error.clone());
                eprintln!(
                    "ANN unavailable for Generation {generation_id}; retaining BM25: {error}"
                );
                return Ok(retriever);
            }
        };
        retriever.embedding_records = mapping.total;
        retriever.matched_embedding_records = mapping.matched;
        retriever.unmatched_embedding_records = mapping.unmatched;
        retriever.sample_unmatched_embedding_ids = mapping.sample_unmatched.clone();

        if mapping.total != vector_count || mapping.matched == 0 || mapping.duplicate > 0 {
            // A structurally incomplete mapping or a mapping with no valid Chunk
            // IDs disables ANN without taking lexical retrieval offline.
            retriever.vector_index_state = "ann_chunk_mapping_mismatch";
            retriever.vector_index_error = Some(format!(
                "ANN mapping validation failed: {} mapping rows for {} vectors, {} valid Chunk IDs, {} duplicate IDs",
                mapping.total, vector_count, mapping.matched, mapping.duplicate
            ));
            eprintln!(
                "ANN disabled for Generation {generation_id}: {}",
                retriever
                    .vector_index_error
                    .as_deref()
                    .unwrap_or("Chunk mapping mismatch")
            );
            return Ok(retriever);
        }

        if mapping.unmatched > 0 {
            // Keep valid vector candidates; unknown IDs are filtered before RRF.
            // This tolerates small stale tails in legacy embedding artifacts.
            retriever.vector_index_state = "ready_with_unmatched_chunks";
            retriever.vector_index_error = Some(format!(
                "{} of {} ANN IDs do not exist in this Generation; sample={:?}",
                mapping.unmatched, mapping.total, mapping.sample_unmatched
            ));
            eprintln!(
                "ANN loaded with stale Chunk IDs filtered: {}",
                retriever.vector_index_error.as_deref().unwrap_or_default()
            );
        }
        if mapping.total != retriever.document_count() {
            eprintln!(
                "ANN mapping contains {} vector records for {} Chunk records",
                mapping.total,
                retriever.document_count()
            );
        }
        retriever.ann_vector_count = vector_count;
        retriever.ann_artifact_path = Some(artifact_path);
        retriever.ann_generation_id = Some(generation_id);
        retriever.ann_model_id = Some(provider.model_id().to_string());
        if mapping.unmatched == 0 {
            retriever.vector_index_state = "ready";
        }
        retriever.embedding_provider = Some(provider);
        eprintln!(
            "Disk-backed HNSW retrieval ready: {} vectors; mmap artifact validated",
            retriever.ann_vector_count
        );
        Ok(retriever)
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    pub fn generation_id(&self) -> Option<&str> {
        self.generation_id.as_deref()
    }

    pub fn load(&mut self, path: &Path) -> Result<usize, String> {
        // The SQLite index stores Posting lists and source byte ranges. Chunk
        // metadata and bodies are not duplicated in process memory.
        let index = DiskBm25Index::build_for_chunks(path)?;
        let loaded_count = index.chunk_count();
        self.document_count = loaded_count;
        self.index = Some(Arc::new(index));
        self.source_path = Some(path.to_path_buf());
        self.generation_id = None;
        let manifest_path = path.parent().map(|parent| parent.join("manifest.json"));
        if let Some(manifest_path) = manifest_path.filter(|candidate| candidate.is_file()) {
            let manifest_bytes = std::fs::read(&manifest_path)
                .map_err(|error| format!("Generation manifest read failed: {error}"))?;
            let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)
                .map_err(|error| format!("Generation manifest parse failed: {error}"))?;
            let manifest_generation_id = manifest
                .get("generation_id")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())
                .ok_or("Generation manifest has no valid generation_id")?;
            if path
                .parent()
                .and_then(Path::file_name)
                .and_then(|value| value.to_str())
                == Some(manifest_generation_id)
                && path
                    .parent()
                    .and_then(Path::parent)
                    .and_then(Path::file_name)
                    .and_then(|value| value.to_str())
                    == Some("Generations")
            {
                self.generation_id = Some(manifest_generation_id.to_owned());
            } else if path
                .parent()
                .and_then(Path::file_name)
                .and_then(|value| value.to_str())
                == Some("Generations")
            {
                return Err("Generation manifest ID does not match its immutable directory".into());
            } else {
                self.generation_id = Some(manifest_generation_id.to_owned());
            }
            let documents = manifest
                .get("documents")
                .and_then(serde_json::Value::as_object)
                .ok_or("Generation manifest documents must be an object")?;
            let mut document_ids = HashSet::new();
            for document in documents.values() {
                let document_id = document
                    .get("document_id")
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.trim().is_empty())
                    .ok_or("Generation manifest document has no valid document_id")?;
                if !document_ids.insert(document_id.to_owned()) {
                    return Err(format!(
                        "Duplicate document_id in Generation manifest: {document_id}"
                    ));
                }
            }
        }
        Ok(loaded_count)
    }

    pub fn load_chunk(&self, chunk_id: &str) -> Option<RetrievedChunk> {
        let record = self.index.as_ref()?.load_chunk(chunk_id)?;
        Some(RetrievedChunk {
            chunk_id: record.chunk_id,
            document_id: record.document_id,
            source_path: record.source_path,
            extension: record.extension,
            category: record.category,
            subcategory: record.subcategory,
            source_size_bytes: record.source_size_bytes,
            chunk_index: record.chunk_index,
            content: record.content,
            score: 0.0,
            generation_id: self.generation_id.clone(),
            source_sha256: None,
        })
    }

    /// Searches several planned queries in one embedding request, then fuses
    /// their already-hybrid rankings with RRF.
    pub async fn search_hybrid_queries(
        &self,
        queries: Vec<String>,
        top_k: usize,
    ) -> Vec<RetrievedChunk> {
        let (ranked, _) = self
            .search_hybrid_chunk_refs_impl(queries, top_k, false)
            .await;
        self.load_ranked_chunk_batch(&ranked)
    }

    /// Executes the same multi-query hybrid RRF path while retaining the
    /// channel-local ranks and native score semantics for audit purposes.
    pub async fn search_hybrid_queries_with_trace(
        &self,
        queries: Vec<String>,
        top_k: usize,
    ) -> (Vec<RetrievedChunk>, RetrievalRunTrace) {
        let (ranked, trace) = self
            .search_hybrid_chunk_refs_impl(queries, top_k, true)
            .await;
        (self.load_ranked_chunk_batch(&ranked), trace)
    }

    /// Returns fused identities and scores only. Chunk bodies remain on disk
    /// until the caller explicitly resolves a bounded slice.
    pub async fn search_hybrid_chunk_refs_with_trace(
        &self,
        queries: Vec<String>,
        top_k: usize,
    ) -> (Vec<RankedChunkRef>, RetrievalRunTrace) {
        self.search_hybrid_chunk_refs_impl(queries, top_k, true)
            .await
    }

    /// Resolves ranked Chunk references without changing their RRF order.
    /// The caller controls peak body memory by limiting the input slice.
    pub fn load_ranked_chunk_batch(&self, ranked: &[RankedChunkRef]) -> Vec<RetrievedChunk> {
        self.resolve_ranked_chunk_batch(ranked, None)
    }

    /// Workspace ingestion applies a pre-allocation source-line ceiling that
    /// does not alter the compatibility retrieval API's historical behavior.
    pub fn load_ranked_chunk_batch_bounded(
        &self,
        ranked: &[RankedChunkRef],
        max_source_bytes: usize,
    ) -> Vec<RetrievedChunk> {
        self.resolve_ranked_chunk_batch(ranked, Some(max_source_bytes))
    }

    fn resolve_ranked_chunk_batch(
        &self,
        ranked: &[RankedChunkRef],
        max_source_bytes: Option<usize>,
    ) -> Vec<RetrievedChunk> {
        let Some(index) = self.index.as_ref() else {
            return Vec::new();
        };
        let chunk_ids = ranked
            .iter()
            .map(|reference| reference.chunk_id.as_str())
            .collect::<Vec<_>>();
        let scores = ranked
            .iter()
            .map(|reference| (reference.chunk_id.as_str(), reference.score))
            .collect::<HashMap<_, _>>();
        let records = match max_source_bytes {
            Some(max_bytes) => index.load_chunks_bounded(&chunk_ids, max_bytes),
            None => index.load_chunks(&chunk_ids),
        };
        records
            .into_iter()
            .map(|record| RetrievedChunk {
                score: scores
                    .get(record.chunk_id.as_str())
                    .copied()
                    .unwrap_or_default(),
                chunk_id: record.chunk_id,
                document_id: record.document_id,
                source_path: record.source_path,
                extension: record.extension,
                category: record.category,
                subcategory: record.subcategory,
                source_size_bytes: record.source_size_bytes,
                chunk_index: record.chunk_index,
                content: record.content,
                generation_id: self.generation_id.clone(),
                source_sha256: None,
            })
            .collect()
    }

    async fn search_hybrid_chunk_refs_impl(
        &self,
        queries: Vec<String>,
        top_k: usize,
        capture_trace: bool,
    ) -> (Vec<RankedChunkRef>, RetrievalRunTrace) {
        let mut trace = RetrievalRunTrace {
            channel_hits: Vec::new(),
            channel_metrics: Vec::new(),
            fallback_reasons: Vec::new(),
        };
        if top_k == 0 || queries.is_empty() {
            return (Vec::new(), trace);
        }

        let query_top_k = top_k.saturating_mul(4).max(top_k);
        let channel_top_k = query_top_k.saturating_mul(4).max(query_top_k);

        // Run synchronous SQLite-backed BM25 work on the blocking pool while
        // query embedding and HNSW retrieval proceed on the async executor.
        // The immutable Generation index is shared through Arc and remains
        // alive until this task has completed.
        let bm25_started = std::time::Instant::now();
        let bm25_task = self.index.as_ref().map(|index| {
            let index = Arc::clone(index);
            let bm25_queries = queries.clone();
            tokio::task::spawn_blocking(move || {
                let started = std::time::Instant::now();
                let batches = index.search_many(&bm25_queries, channel_top_k);
                (batches, started.elapsed().as_millis())
            })
        });
        let vector_usable = self.vector_index_usable();
        let elasticsearch_usable = match (
            self.elasticsearch_vector_store.as_ref(),
            self.elasticsearch_embedding_provider.as_ref(),
            self.generation_id.as_ref(),
        ) {
            (Some(store), Some(provider), Some(_)) => {
                store.alias_available(provider.model_id()).await
            }
            _ => false,
        };
        let vector_provider = if vector_usable {
            self.embedding_provider.as_ref()
        } else if elasticsearch_usable {
            self.elasticsearch_embedding_provider.as_ref()
        } else {
            if capture_trace {
                trace.fallback_reasons.push(format!(
                    "ANN channels unavailable: local_hnsw={}, elasticsearch={}",
                    self.vector_index_error()
                        .unwrap_or_else(|| self.vector_index_state()),
                    self.elasticsearch_vector_store.is_some()
                ));
            }
            None
        };

        let secondary_provider = if self.secondary_vector_index_usable() {
            self.secondary_embedding_provider.as_ref()
        } else {
            if capture_trace && self.secondary_embedding_provider.is_some() {
                trace.fallback_reasons.push(format!(
                    "Secondary ANN channel unavailable: {}",
                    self.secondary_vector_index_error
                        .as_deref()
                        .unwrap_or(self.secondary_vector_index_state)
                ));
            }
            None
        };

        // Independent embedding services are queried concurrently. Each channel
        // is validated separately so one provider failure cannot suppress the other.
        let embedding_started = std::time::Instant::now();
        let (primary_embedding_result, secondary_embedding_result) = tokio::join!(
            async {
                match vector_provider {
                    Some(provider) => Some(provider.embed(&queries).await),
                    None => None,
                }
            },
            async {
                match secondary_provider {
                    Some(provider) => Some(provider.embed(&queries).await),
                    None => None,
                }
            }
        );

        let query_vectors = match primary_embedding_result {
            Some(Ok(vectors)) if vectors.len() == queries.len() => Some(vectors),
            Some(Ok(vectors)) => {
                if capture_trace {
                    trace.fallback_reasons.push(format!(
                        "Query embedding batch count mismatch: expected {}, received {}",
                        queries.len(),
                        vectors.len()
                    ));
                }
                None
            }
            Some(Err(error)) => {
                if capture_trace {
                    trace
                        .fallback_reasons
                        .push(format!("Query embedding failed: {error}"));
                }
                None
            }
            None => None,
        };

        // Elasticsearch dense-vector retrieval is an independent ANN channel.
        // It is usable even when the local HNSW artifact is disabled or absent.
        let elasticsearch_started = std::time::Instant::now();
        let elasticsearch_batches = if elasticsearch_usable {
            if let (Some(store), Some(provider), Some(generation), Some(vectors)) = (
                self.elasticsearch_vector_store.as_ref(),
                self.elasticsearch_embedding_provider.as_ref(),
                self.generation_id.as_deref(),
                query_vectors.as_ref(),
            ) {
                let mut batches = Vec::with_capacity(vectors.len());
                for (query_index, vector) in vectors.iter().enumerate() {
                    match store
                        .search(generation, provider.model_id(), vector, channel_top_k)
                        .await
                    {
                        Ok(hits) => batches.push(hits),
                        Err(error) => {
                            if capture_trace {
                                trace.fallback_reasons.push(format!(
                                    "Elasticsearch kNN failed for query {query_index}: {error}"
                                ));
                            }
                            batches.push(Vec::new());
                        }
                    }
                }
                Some(batches)
            } else {
                None
            }
        } else {
            if capture_trace && self.elasticsearch_vector_store.is_some() {
                trace.fallback_reasons.push("Elasticsearch vector alias is not available for the configured embedding model".into());
            }
            None
        };
        let elasticsearch_search_elapsed_ms = elasticsearch_started.elapsed().as_millis();

        // Load the mmap-backed HNSW graph once for the entire planned-query batch.
        // If batch validation fails, retry each vector independently so one bad
        // query does not suppress valid ANN results for its siblings.
        let ann_search_started = std::time::Instant::now();
        let ann_batches = if let (Some(vectors), Some(artifact), Some(generation), Some(model)) = (
            query_vectors.as_ref(),
            self.ann_artifact_path.as_ref(),
            self.ann_generation_id.as_deref(),
            self.ann_model_id.as_deref(),
        ) {
            match crate::ann_hnsw::search_batch_from_validated_artifact(
                artifact,
                generation,
                model,
                vectors,
                channel_top_k,
            ) {
                Ok(batches) if batches.len() == queries.len() => Some(batches),
                Ok(_) => {
                    if capture_trace {
                        trace.fallback_reasons.push(format!(
                            "ANN batch result count mismatch: expected {}",
                            queries.len()
                        ));
                    }
                    None
                }
                Err(_) => {
                    let mut isolated_batches = Vec::with_capacity(vectors.len());
                    for (query_index, vector) in vectors.iter().enumerate() {
                        match crate::ann_hnsw::search_batch_from_validated_artifact(
                            artifact,
                            generation,
                            model,
                            std::slice::from_ref(vector),
                            channel_top_k,
                        ) {
                            Ok(mut batches) => {
                                isolated_batches.push(batches.pop().unwrap_or_default());
                            }
                            Err(error) => {
                                if capture_trace {
                                    trace.fallback_reasons.push(format!(
                                        "ANN search failed for query {query_index}: {error}"
                                    ));
                                }
                                isolated_batches.push(Vec::new());
                            }
                        }
                    }
                    Some(isolated_batches)
                }
            }
        } else {
            None
        };

        let secondary_query_vectors = match secondary_embedding_result {
            Some(Ok(vectors)) if vectors.len() == queries.len() => Some(vectors),
            Some(Ok(vectors)) => {
                if capture_trace {
                    trace.fallback_reasons.push(format!(
                        "Secondary query embedding batch count mismatch: expected {}, received {}",
                        queries.len(),
                        vectors.len()
                    ));
                }
                None
            }
            Some(Err(error)) => {
                if capture_trace {
                    trace
                        .fallback_reasons
                        .push(format!("Secondary query embedding failed: {error}"));
                }
                None
            }
            None => None,
        };

        let secondary_ann_batches =
            if let (Some(vectors), Some(artifact), Some(generation), Some(model)) = (
                secondary_query_vectors.as_ref(),
                self.secondary_ann_artifact_path.as_ref(),
                self.secondary_ann_generation_id.as_deref(),
                self.secondary_ann_model_id.as_deref(),
            ) {
                match crate::ann_hnsw::search_batch_from_validated_artifact(
                    artifact,
                    generation,
                    model,
                    vectors,
                    channel_top_k,
                ) {
                    Ok(batches) if batches.len() == queries.len() => Some(batches),
                    Ok(_) => {
                        if capture_trace {
                            trace
                                .fallback_reasons
                                .push("Secondary ANN batch result count mismatch".into());
                        }
                        None
                    }
                    Err(error) => {
                        if capture_trace {
                            trace
                                .fallback_reasons
                                .push(format!("Secondary ANN search failed: {error}"));
                        }
                        None
                    }
                }
            } else {
                None
            };

        let ann_search_elapsed_ms = ann_search_started.elapsed().as_millis();

        // Validate the union of primary and secondary ANN candidates once,
        // before fusion. This preserves stale-ID filtering without one SQLite
        // round trip and connection-pool lock acquisition per candidate.
        let mut ann_candidate_ids = Vec::new();
        let mut seen_ann_candidate_ids = HashSet::new();
        if let Some(batches) = ann_batches.as_ref() {
            for hit in batches.iter().flatten() {
                if seen_ann_candidate_ids.insert(hit.chunk_id.as_str()) {
                    ann_candidate_ids.push(hit.chunk_id.as_str());
                }
            }
        }
        if let Some(batches) = secondary_ann_batches.as_ref() {
            for hit in batches.iter().flatten() {
                if seen_ann_candidate_ids.insert(hit.chunk_id.as_str()) {
                    ann_candidate_ids.push(hit.chunk_id.as_str());
                }
            }
        }
        if let Some(batches) = elasticsearch_batches.as_ref() {
            for hit in batches.iter().flatten() {
                if seen_ann_candidate_ids.insert(hit.0.as_str()) {
                    ann_candidate_ids.push(hit.0.as_str());
                }
            }
        }
        let candidate_validation_started = std::time::Instant::now();
        let valid_ann_candidate_ids = self
            .index
            .as_ref()
            .map(|index| index.contains_chunk_ids(&ann_candidate_ids))
            .unwrap_or_default();
        let candidate_validation_elapsed_ms = candidate_validation_started.elapsed().as_millis();

        let embedding_elapsed_ms = embedding_started.elapsed().as_millis();
        let (bm25_batches, bm25_elapsed_ms) = match bm25_task {
            Some(task) => match task.await {
                Ok((batches, elapsed_ms)) => (batches, elapsed_ms),
                Err(error) => {
                    if capture_trace {
                        trace
                            .fallback_reasons
                            .push(format!("BM25 blocking task failed: {error}"));
                    }
                    eprintln!("CRAI retrieval BM25 task failed: {error}");
                    (Vec::new(), 0)
                }
            },
            None => {
                if capture_trace {
                    trace.fallback_reasons.push("BM25 index unavailable".into());
                }
                (Vec::new(), 0)
            }
        };
        // This wall time includes concurrent embedding/ANN work. Keep it
        // separate from the BM25 worker's measured execution time.
        let bm25_wall_elapsed_ms = bm25_started.elapsed().as_millis();
        let fusion_started = std::time::Instant::now();
        let mut ranked_lists = Vec::with_capacity(queries.len());
        for (query_index, _query) in queries.iter().enumerate() {
            let bm25_results: Vec<SearchResult> =
                bm25_batches.get(query_index).cloned().unwrap_or_default();
            let bm25_ids = bm25_results
                .iter()
                .map(|result| result.document_id.clone())
                .collect::<Vec<_>>();
            if capture_trace {
                for (rank, result) in bm25_results.iter().take(channel_top_k).enumerate() {
                    trace.channel_hits.push(RetrievalChannelHit {
                        query_index,
                        channel: "bm25".to_string(),
                        chunk_id: result.document_id.clone(),
                        rank: rank + 1,
                        score: Some(result.score),
                        distance: None,
                    });
                }
            }

            let mut ann_ids = Vec::new();
            if let Some(hits) = ann_batches
                .as_ref()
                .and_then(|batches| batches.get(query_index))
            {
                let mut seen = HashSet::with_capacity(hits.len());
                for hit in hits {
                    if !seen.insert(hit.chunk_id.as_str())
                        || !valid_ann_candidate_ids.contains(hit.chunk_id.as_str())
                    {
                        continue;
                    }
                    let rank = ann_ids.len() + 1;
                    if capture_trace && rank <= channel_top_k {
                        trace.channel_hits.push(RetrievalChannelHit {
                            query_index,
                            channel: "ann_hnsw".to_string(),
                            chunk_id: hit.chunk_id.clone(),
                            rank,
                            score: None,
                            distance: Some(hit.distance as f64),
                        });
                    }
                    ann_ids.push(hit.chunk_id.clone());
                }
            }

            let mut elasticsearch_ids = Vec::new();
            if let Some(hits) = elasticsearch_batches
                .as_ref()
                .and_then(|batches| batches.get(query_index))
            {
                let mut seen = HashSet::with_capacity(hits.len());
                for (chunk_id, score) in hits {
                    if !seen.insert(chunk_id.as_str())
                        || !valid_ann_candidate_ids.contains(chunk_id.as_str())
                    {
                        continue;
                    }
                    let rank = elasticsearch_ids.len() + 1;
                    if capture_trace && rank <= channel_top_k {
                        trace.channel_hits.push(RetrievalChannelHit {
                            query_index,
                            channel: "ann_elasticsearch".to_string(),
                            chunk_id: chunk_id.clone(),
                            rank,
                            score: Some(*score as f64),
                            distance: None,
                        });
                    }
                    elasticsearch_ids.push(chunk_id.clone());
                }
            }

            let mut secondary_ann_ids = Vec::new();
            if let Some(hits) = secondary_ann_batches
                .as_ref()
                .and_then(|batches| batches.get(query_index))
            {
                let mut seen = HashSet::with_capacity(hits.len());
                for hit in hits {
                    if !seen.insert(hit.chunk_id.as_str())
                        || !valid_ann_candidate_ids.contains(hit.chunk_id.as_str())
                    {
                        continue;
                    }
                    let rank = secondary_ann_ids.len() + 1;
                    if capture_trace && rank <= channel_top_k {
                        trace.channel_hits.push(RetrievalChannelHit {
                            query_index,
                            channel: "ann_hnsw_secondary".to_string(),
                            chunk_id: hit.chunk_id.clone(),
                            rank,
                            score: None,
                            distance: Some(hit.distance as f64),
                        });
                    }
                    secondary_ann_ids.push(hit.chunk_id.clone());
                }
            }

            if capture_trace
                && query_vectors.is_some()
                && all_vector_channels_empty(
                    ann_ids.len(),
                    elasticsearch_ids.len(),
                    secondary_ann_ids.len(),
                )
            {
                trace.fallback_reasons.push(format!(
                    "No valid candidates returned by any vector channel for query {query_index}; lexical retrieval is the remaining channel"
                ));
            }
            let mut channels = vec![bm25_ids];
            if !ann_ids.is_empty() {
                channels.push(ann_ids);
            }
            if !secondary_ann_ids.is_empty() {
                channels.push(secondary_ann_ids);
            }
            if !elasticsearch_ids.is_empty() {
                channels.push(elasticsearch_ids);
            }
            let fused_ids = if channels.len() == 1 {
                channels
                    .pop()
                    .unwrap_or_default()
                    .into_iter()
                    .take(query_top_k)
                    .collect::<Vec<_>>()
            } else {
                reciprocal_rank_fusion(&channels, channel_top_k, 60)
                    .into_iter()
                    .take(query_top_k)
                    .map(|result| result.document_id)
                    .collect::<Vec<_>>()
            };
            ranked_lists.push(fused_ids);
        }

        let fused_results = reciprocal_rank_fusion(&ranked_lists, top_k, 60);
        let fused_ids = fused_results
            .iter()
            .map(|result| result.document_id.as_str())
            .collect::<Vec<_>>();
        let valid_ids = self
            .index
            .as_ref()
            .map(|index| index.contains_chunk_ids(&fused_ids))
            .unwrap_or_default();
        let results: Vec<RankedChunkRef> = fused_results
            .into_iter()
            .filter(|result| valid_ids.contains(&result.document_id))
            .map(|result| RankedChunkRef {
                chunk_id: result.document_id,
                score: result.score as f64,
            })
            .collect();
        let fusion_elapsed_ms = fusion_started.elapsed().as_millis();
        trace.channel_metrics = summarize_channel_hits(&trace.channel_hits, queries.len());
        if capture_trace {
            let channel_summary = trace
                .channel_metrics
                .iter()
                .map(|metric| {
                    format!(
                        "{}:hits={},unique={},queries_with_hits={},mrr={:.4}",
                        metric.channel,
                        metric.hit_count,
                        metric.unique_chunk_count,
                        metric.queries_with_hits,
                        metric.mean_reciprocal_rank
                    )
                })
                .collect::<Vec<_>>()
                .join(";");
            eprintln!(
                "CRAI retrieval trace: generation={}, queries={}, top_k={}, query_top_k={}, channel_top_k={}, bm25_index={}, bm25_elapsed_ms={}, bm25_wall_elapsed_ms={}, embedding_elapsed_ms={}, ann_search_elapsed_ms={}, candidate_validation_elapsed_ms={}, elasticsearch_search_elapsed_ms={}, fusion_elapsed_ms={}, ann_state={}, ann_vectors={}, elasticsearch_knn_available={}, secondary_ann_state={}, secondary_ann_vectors={}, ann_candidates={}, valid_ann_candidates={}, fused_results={}, channels=[{}], fallback_reasons={:?}",
                self.generation_id.as_deref().unwrap_or("unknown"),
                queries.len(),
                top_k,
                query_top_k,
                channel_top_k,
                self.index.is_some(),
                bm25_elapsed_ms,
                bm25_wall_elapsed_ms,
                embedding_elapsed_ms,
                ann_search_elapsed_ms,
                candidate_validation_elapsed_ms,
                elasticsearch_search_elapsed_ms,
                fusion_elapsed_ms,
                self.vector_index_state(),
                self.ann_vector_count,
                elasticsearch_usable,
                self.secondary_vector_index_state,
                self.secondary_ann_vector_count,
                ann_candidate_ids.len(),
                valid_ann_candidate_ids.len(),
                results.len(),
                channel_summary,
                trace.fallback_reasons
            );
        }
        (results, trace)
    }

    /// Searches only the vector index and distinguishes retrieval failures
    /// from a valid query that simply returns no neighbors. Never falls back to BM25.
    pub async fn search_vector_only(
        &self,
        query: &str,
        top_k: usize,
    ) -> Result<Vec<RetrievedChunk>, String> {
        if query.trim().is_empty() {
            return Err("Vector-only search query cannot be empty".to_string());
        }
        if top_k == 0 {
            return Ok(Vec::new());
        }
        let (Some(provider), Some(artifact), Some(generation), Some(model)) = (
            self.embedding_provider.as_ref(),
            self.ann_artifact_path.as_ref(),
            self.ann_generation_id.as_deref(),
            self.ann_model_id.as_deref(),
        ) else {
            return Err(
                "Vector-only retrieval requires an embedding provider and a loaded ANN artifact"
                    .to_string(),
            );
        };

        if provider.model_id() != model {
            return Err(format!(
                "Embedding provider model '{}' does not match ANN artifact model '{}'",
                provider.model_id(),
                model
            ));
        }

        let vectors = provider
            .embed(&[query.to_string()])
            .await
            .map_err(|error| format!("Query embedding failed: {error}"))?;
        if vectors.len() != 1
            || vectors[0].is_empty()
            || !vectors[0].iter().all(|value| value.is_finite())
        {
            return Err("Embedding provider returned an invalid vector count, dimension, or non-finite value".to_string());
        }

        let mut batches = crate::ann_hnsw::search_batch_from_validated_artifact(
            artifact,
            generation,
            model,
            &vectors,
            top_k.saturating_mul(4).max(top_k),
        )
        .map_err(|error| format!("Disk-backed HNSW search failed: {error}"))?;
        let hits = batches.pop().unwrap_or_default();

        let mut seen = HashSet::new();
        let mut results = Vec::with_capacity(top_k.min(hits.len()));
        for hit in hits {
            if !seen.insert(hit.chunk_id.clone()) {
                continue;
            }
            match self.load_chunk(&hit.chunk_id) {
                Some(mut chunk) => {
                    chunk.score = 1.0 / (1.0 + hit.distance.max(0.0) as f64);
                    results.push(chunk);
                    if results.len() >= top_k {
                        break;
                    }
                }
                // Embedding stores may contain stale IDs from an older Generation.
                // They are excluded from results, while valid neighbors remain usable.
                None => continue,
            }
        }
        Ok(results)
    }

    /// Typed vector retrieval with an explicit deadline. Unlike the hybrid
    /// fallback API, this preserves the distinction between no neighbors,
    /// timeout, and an actual provider/index failure.
    pub async fn search_vector_only_typed(
        &self,
        query: &str,
        top_k: usize,
        timeout: Duration,
    ) -> TypedRetrievalResult {
        match tokio::time::timeout(timeout, self.search_vector_only(query, top_k)).await {
            Err(_) => TypedRetrievalResult {
                outcome: TypedRetrievalOutcome::Timeout,
                results: Vec::new(),
            },
            Ok(Err(error)) => TypedRetrievalResult {
                outcome: TypedRetrievalOutcome::Failure(error),
                results: Vec::new(),
            },
            Ok(Ok(results)) if results.is_empty() => TypedRetrievalResult {
                outcome: TypedRetrievalOutcome::Empty,
                results,
            },
            Ok(Ok(results)) => TypedRetrievalResult {
                outcome: TypedRetrievalOutcome::Success,
                results,
            },
        }
    }

    /// Hybrid retrieval with an explicit deadline and a machine-readable
    /// outcome. Channel/provider fallback with usable results is reported as
    /// Partial so callers can preserve degraded-result provenance.
    pub async fn search_hybrid_typed(
        &self,
        query: &str,
        top_k: usize,
        timeout: Duration,
    ) -> TypedRetrievalResult {
        let operation = self.search_hybrid_queries_with_trace(vec![query.to_string()], top_k);
        match tokio::time::timeout(timeout, operation).await {
            Err(_) => TypedRetrievalResult {
                outcome: TypedRetrievalOutcome::Timeout,
                results: Vec::new(),
            },
            Ok((results, trace)) if results.is_empty() && !trace.fallback_reasons.is_empty() => {
                TypedRetrievalResult {
                    outcome: TypedRetrievalOutcome::Failure(trace.fallback_reasons.join("; ")),
                    results,
                }
            }
            Ok((results, _trace)) if results.is_empty() => TypedRetrievalResult {
                outcome: TypedRetrievalOutcome::Empty,
                results,
            },
            Ok((results, trace)) if !trace.fallback_reasons.is_empty() => TypedRetrievalResult {
                outcome: TypedRetrievalOutcome::Partial(trace.fallback_reasons),
                results,
            },
            Ok((results, _)) => TypedRetrievalResult {
                outcome: TypedRetrievalOutcome::Success,
                results,
            },
        }
    }

    /// Uses the configured embedding provider for a single query. Any provider
    /// error is non-fatal and falls back to the established BM25 path.
    pub async fn search_hybrid(&self, query: &str, top_k: usize) -> Vec<RetrievedChunk> {
        if top_k == 0 || query.trim().is_empty() {
            return Vec::new();
        }
        self.search_hybrid_queries(vec![query.to_string()], top_k)
            .await
    }

    pub fn search(&self, query: &str, top_k: usize) -> Vec<RetrievedChunk> {
        self.search_with_embedding(query, top_k, None)
    }

    /// Explicitly scoped lexical lookup; default hybrid retrieval remains cross-domain.
    pub fn search_in_category(
        &self,
        query: &str,
        top_k: usize,
        category: &str,
        subcategory: Option<&str>,
    ) -> Vec<RetrievedChunk> {
        let Some(index) = self.index.as_ref() else {
            return Vec::new();
        };
        index
            .search_in_category(query, top_k, category, subcategory)
            .into_iter()
            .filter_map(|hit| {
                let mut chunk = self.load_chunk(&hit.document_id)?;
                chunk.score = hit.score;
                Some(chunk)
            })
            .collect()
    }

    fn search_with_embedding(
        &self,
        query: &str,
        top_k: usize,
        query_embedding: Option<&[f32]>,
    ) -> Vec<RetrievedChunk> {
        if top_k == 0 {
            return Vec::new();
        }

        // Retrieval must search the complete active generation. A lexical
        // check such as "query contains windows" is not a reliable domain
        // classifier and can discard useful Security, Network, or
        // SystemSoftware evidence for cross-domain questions.
        let candidate_k = top_k.saturating_mul(4).max(top_k);

        let bm25_results: Vec<SearchResult> = self
            .index
            .as_ref()
            .map(|index| index.search(query, candidate_k))
            .unwrap_or_default();
        let bm25_ids = bm25_results
            .iter()
            .map(|result| result.document_id.clone())
            .collect::<Vec<_>>();

        let vector_ids = if self.vector_index_usable() {
            if let (Some(query_vector), Some(artifact), Some(generation), Some(model)) = (
                query_embedding,
                self.ann_artifact_path.as_ref(),
                self.ann_generation_id.as_deref(),
                self.ann_model_id.as_deref(),
            ) {
                match crate::ann_hnsw::search_batch_from_validated_artifact(
                    artifact,
                    generation,
                    model,
                    &[query_vector.to_vec()],
                    candidate_k,
                ) {
                    Ok(mut batches) => {
                        let mut seen = HashSet::new();
                        batches
                            .pop()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|hit| hit.chunk_id)
                            .filter(|chunk_id| seen.insert(chunk_id.clone()))
                            .filter(|chunk_id| {
                                self.index
                                    .as_ref()
                                    .is_some_and(|index| index.contains_chunk_id(chunk_id))
                            })
                            .collect::<Vec<_>>()
                    }
                    Err(error) => {
                        eprintln!("Disk-backed HNSW search failed; using BM25: {error}");
                        Vec::new()
                    }
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        let fused = if vector_ids.is_empty() {
            bm25_ids
                .into_iter()
                .enumerate()
                .map(|(rank, document_id)| (document_id, 1.0 / (60.0 + rank as f64 + 1.0)))
                .collect::<Vec<_>>()
        } else {
            reciprocal_rank_fusion(&[bm25_ids, vector_ids], candidate_k, 60)
                .into_iter()
                .map(|result| (result.document_id, result.score as f64))
                .collect()
        };

        fused
            .into_iter()
            .filter_map(|(document_id, score)| {
                let mut retrieved = self.load_chunk(&document_id)?;
                retrieved.score = score;
                Some(retrieved)
            })
            .take(top_k)
            .collect()
    }

    pub fn has_vector_index(&self) -> bool {
        self.ann_artifact_path.is_some() && self.ann_vector_count > 0
    }

    pub fn ann_model_id(&self) -> Option<&str> {
        self.ann_model_id.as_deref()
    }

    pub fn vector_index_usable(&self) -> bool {
        let (Some(provider_model), Some(ann_model)) =
            (self.embedding_model_id(), self.ann_model_id())
        else {
            return false;
        };
        self.has_vector_index() && provider_model == ann_model
    }

    pub fn secondary_vector_index_usable(&self) -> bool {
        self.secondary_embedding_provider
            .as_ref()
            .is_some_and(|provider| {
                self.secondary_ann_model_id.as_deref() == Some(provider.model_id())
                    && self.secondary_ann_artifact_path.is_some()
                    && self.secondary_ann_vector_count > 0
            })
    }

    pub fn secondary_ann_model_id(&self) -> Option<&str> {
        self.secondary_ann_model_id.as_deref()
    }

    pub fn secondary_embedding_model_id(&self) -> Option<&str> {
        self.secondary_embedding_provider
            .as_ref()
            .map(|provider| provider.model_id())
    }

    pub fn secondary_vector_index_state(&self) -> &'static str {
        self.secondary_vector_index_state
    }

    pub fn secondary_vector_index_error(&self) -> Option<&str> {
        self.secondary_vector_index_error.as_deref()
    }

    pub fn secondary_vector_document_count(&self) -> usize {
        self.secondary_ann_vector_count
    }

    pub fn vector_document_count(&self) -> usize {
        self.ann_vector_count
    }

    pub fn embedding_model_id(&self) -> Option<&str> {
        self.embedding_provider
            .as_ref()
            .map(|provider| provider.model_id())
    }

    pub fn vector_index_state(&self) -> &'static str {
        self.vector_index_state
    }

    pub fn vector_index_error(&self) -> Option<&str> {
        self.vector_index_error.as_deref()
    }

    pub fn embedding_record_count(&self) -> usize {
        self.embedding_records
    }

    pub fn matched_embedding_record_count(&self) -> usize {
        self.matched_embedding_records
    }

    pub fn unmatched_embedding_record_count(&self) -> usize {
        self.unmatched_embedding_records
    }

    pub fn sample_unmatched_embedding_ids(&self) -> &[String] {
        &self.sample_unmatched_embedding_ids
    }

    pub fn sample_missing_chunk_ids(&self) -> &[String] {
        &self.sample_missing_chunk_ids
    }

    pub fn document_count(&self) -> usize {
        self.document_count
    }
}

impl Default for Retriever {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedding::{EmbeddingRecord, EmbeddingStore};
    use std::{future::Future, pin::Pin};

    struct RecordingEmbeddingProvider {
        calls: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl EmbeddingProvider for RecordingEmbeddingProvider {
        fn model_id(&self) -> &str {
            "test-model"
        }
        fn embed<'a>(
            &'a self,
            texts: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(texts.to_vec());
                Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
            })
        }
    }

    struct FixedEmbeddingProvider;

    struct SecondaryFixedEmbeddingProvider;

    impl EmbeddingProvider for SecondaryFixedEmbeddingProvider {
        fn model_id(&self) -> &str {
            "secondary-test-model@http://secondary.test"
        }

        fn embed<'a>(
            &'a self,
            texts: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>> {
            Box::pin(async move { Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect()) })
        }
    }

    fn build_test_ann_artifact(root: &std::path::Path, embeddings_path: &std::path::Path) {
        crate::ann_hnsw::build_artifact(
            embeddings_path,
            &root.join("ANNArtifacts"),
            "chunks",
            "test-model",
        )
        .expect("build explicit test ANN artifact");
    }

    impl EmbeddingProvider for FixedEmbeddingProvider {
        fn model_id(&self) -> &str {
            "test-model"
        }

        fn embed<'a>(
            &'a self,
            texts: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>> {
            Box::pin(async move { Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect()) })
        }
    }

    #[test]
    fn korean_and_exact_identifier_queries_retrieve_expected_chunks() {
        let root =
            std::env::temp_dir().join(format!("crai-korean-retrieval-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        std::fs::write(&chunks_path, concat!(
            r#"{"chunk_id":"ko-kernel","document_id":"doc-ko","source_path":"Windows/Internals/kernel.md","extension":"md","source_size_bytes":100,"chunk_index":0,"content":"Windows 커널 모드와 사용자 모드 사이의 전환은 시스템 콜을 통해 이루어진다."}"#, "\n",
            r#"{"chunk_id":"nt-query","document_id":"doc-nt","source_path":"Windows/API/native-api.md","extension":"md","source_size_bytes":100,"chunk_index":0,"content":"NtQuerySystemInformation retrieves system information from the Windows kernel."}"#, "\n",
            r#"{"chunk_id":"snake-case","document_id":"doc-code","source_path":"Rust/Identifiers.md","extension":"md","source_size_bytes":100,"chunk_index":0,"content":"snake_case_value is a Rust-style identifier used in source code."}"#, "\n"
        )).unwrap();

        let mut retriever = Retriever::new();
        retriever.load(&chunks_path).unwrap();

        let korean = retriever.search("커널 모드 사용자 모드 전환", 3);
        assert_eq!(
            korean.first().map(|chunk| chunk.chunk_id.as_str()),
            Some("ko-kernel")
        );
        assert!(korean
            .iter()
            .any(|chunk| chunk.content.contains("시스템 콜")));

        let native_api = retriever.search("NtQuerySystemInformation", 3);
        assert_eq!(
            native_api.first().map(|chunk| chunk.chunk_id.as_str()),
            Some("nt-query")
        );

        let snake_case = retriever.search("snake_case_value", 3);
        assert_eq!(
            snake_case.first().map(|chunk| chunk.chunk_id.as_str()),
            Some("snake-case")
        );

        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn windows_queries_keep_cross_domain_knowledge_candidates() {
        let root = std::env::temp_dir().join(format!("crai-cross-domain-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");

        std::fs::write(
            &chunks_path,
            concat!(
                r#"{"chunk_id":"security-kerberos","document_id":"doc-1","source_path":"Security/Identity/kerberos.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"Windows Kerberos authentication depends on ticket validation and secure identity protocols"}"#, "\n",
                r#"{"chunk_id":"windows-process","document_id":"doc-2","source_path":"Windows/Internals/process.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"Windows process and memory internals"}"#, "\n"
            ),
        )
        .unwrap();

        let mut retriever = Retriever::new();
        retriever.load(&chunks_path).unwrap();

        let results = retriever.search("Windows Kerberos authentication", 2);
        assert!(results
            .iter()
            .any(|chunk| chunk.chunk_id == "security-kerberos"));

        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn planned_queries_are_embedded_as_one_batch_and_reach_both_retrievers() {
        let root =
            std::env::temp_dir().join(format!("crai-planned-query-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");
        std::fs::write(&chunks_path, concat!(
            r#"{"chunk_id":"lex-alpha","document_id":"doc-a","source_path":"docs/alpha.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"alpha token lexical evidence"}"#, "\n",
            r#"{"chunk_id":"lex-beta","document_id":"doc-b","source_path":"docs/beta.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"beta token lexical evidence"}"#, "\n",
            r#"{"chunk_id":"vector-only","document_id":"doc-v","source_path":"docs/vector.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"semantic evidence with unrelated wording"}"#, "\n"
        )).unwrap();
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([
                EmbeddingRecord {
                    chunk_id: "lex-alpha".into(),
                    model_id: "test-model".into(),
                    dimensions: 2,
                    embedding: vec![0.0, 1.0],
                },
                EmbeddingRecord {
                    chunk_id: "lex-beta".into(),
                    model_id: "test-model".into(),
                    dimensions: 2,
                    embedding: vec![0.0, 1.0],
                },
                EmbeddingRecord {
                    chunk_id: "vector-only".into(),
                    model_id: "test-model".into(),
                    dimensions: 2,
                    embedding: vec![1.0, 0.0],
                },
            ])
            .unwrap();
        store.save(&embeddings_path).unwrap();
        build_test_ann_artifact(&root, &embeddings_path);
        let provider = Arc::new(RecordingEmbeddingProvider {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let retriever = Retriever::load_generation_with_ann_policy(
            &chunks_path,
            &embeddings_path,
            Some(provider.clone()),
            true,
        )
        .unwrap();
        let queries = vec!["alpha token".to_string(), "beta token".to_string()];
        let (ranked_refs, ranked_trace) = retriever
            .search_hybrid_chunk_refs_with_trace(queries.clone(), 3)
            .await;
        assert!(!ranked_refs.is_empty());
        assert!(!ranked_trace.channel_metrics.is_empty());
        let resolved = retriever.load_ranked_chunk_batch(&ranked_refs[..ranked_refs.len().min(2)]);
        assert_eq!(
            resolved
                .iter()
                .map(|chunk| chunk.chunk_id.as_str())
                .collect::<Vec<_>>(),
            ranked_refs
                .iter()
                .take(2)
                .map(|reference| reference.chunk_id.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            resolved.iter().map(|chunk| chunk.score).collect::<Vec<_>>(),
            ranked_refs
                .iter()
                .take(2)
                .map(|reference| reference.score)
                .collect::<Vec<_>>()
        );
        let results = retriever.search_hybrid_queries(queries.clone(), 3).await;
        let ids = results
            .iter()
            .map(|chunk| chunk.chunk_id.as_str())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(
            provider.calls.lock().unwrap().as_slice(),
            &[queries.clone(), queries.clone()]
        );
        assert!(
            ids.contains("lex-alpha"),
            "first planned query must reach BM25"
        );
        assert!(
            ids.contains("lex-beta"),
            "second planned query must reach BM25"
        );
        assert!(
            ids.contains("vector-only"),
            "vector candidates must participate in planned fusion"
        );
        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn secondary_ann_is_loaded_and_fused_as_an_independent_retrieval_channel() {
        let root =
            std::env::temp_dir().join(format!("crai-secondary-ann-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let primary_path = root.join("embeddings.jsonl");
        let secondary_path = root.join("embeddings.secondary.jsonl");
        std::fs::write(&chunks_path, concat!(
            r#"{"chunk_id":"lexical","document_id":"doc-a","source_path":"a.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"lexical evidence about unrelated topic"}"#, "\n",
            r#"{"chunk_id":"secondary-semantic","document_id":"doc-b","source_path":"b.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"deep semantic concept not sharing query tokens"}"#, "\n"
        )).unwrap();

        let mut primary = EmbeddingStore::new("test-model").unwrap();
        primary
            .upsert([EmbeddingRecord {
                chunk_id: "lexical".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.0, 1.0],
            }])
            .unwrap();
        primary.save(&primary_path).unwrap();

        let mut secondary =
            EmbeddingStore::new("secondary-test-model@http://secondary.test").unwrap();
        secondary
            .upsert([EmbeddingRecord {
                chunk_id: "secondary-semantic".into(),
                model_id: "secondary-test-model@http://secondary.test".into(),
                dimensions: 2,
                embedding: vec![1.0, 0.0],
            }])
            .unwrap();
        secondary.save(&secondary_path).unwrap();
        crate::ann_hnsw::build_artifact(
            &secondary_path,
            &root.join("ANNArtifacts"),
            "chunks",
            "secondary-test-model@http://secondary.test",
        )
        .unwrap();

        let retriever = Retriever::load_generation_with_providers(
            &chunks_path,
            &primary_path,
            None,
            Some(Arc::new(SecondaryFixedEmbeddingProvider)),
            true,
        )
        .unwrap();
        assert!(retriever.secondary_vector_index_usable());
        assert_eq!(
            retriever.secondary_ann_model_id(),
            Some("secondary-test-model@http://secondary.test")
        );

        let (results, trace) = retriever
            .search_hybrid_queries_with_trace(vec!["query with no lexical overlap".to_string()], 2)
            .await;
        assert!(results
            .iter()
            .any(|chunk| chunk.chunk_id == "secondary-semantic"));
        assert!(trace
            .channel_hits
            .iter()
            .any(|hit| hit.channel == "ann_hnsw_secondary"));
        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ann_disabled_policy_does_not_build_or_load_artifacts() {
        let root = std::env::temp_dir().join(format!("crai-ann-opt-out-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");
        std::fs::write(
            &chunks_path,
            r#"{"chunk_id":"chunk-a","document_id":"doc-a","source_path":"a.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"alpha lexical evidence"}"#.to_string() + "\n",
        ).unwrap();
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([EmbeddingRecord {
                chunk_id: "chunk-a".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![1.0, 0.0],
            }])
            .unwrap();
        store.save(&embeddings_path).unwrap();
        let provider: Arc<dyn EmbeddingProvider> = Arc::new(FixedEmbeddingProvider);

        let retriever = Retriever::load_generation_with_ann_policy(
            &chunks_path,
            &embeddings_path,
            Some(provider),
            false,
        )
        .unwrap();

        assert_eq!(retriever.vector_index_state(), "ann_opted_out");
        assert!(!retriever.has_vector_index());
        assert!(!root.join("ANNArtifacts").exists());
        assert_eq!(
            retriever
                .search("alpha", 1)
                .first()
                .map(|chunk| chunk.chunk_id.as_str()),
            Some("chunk-a")
        );

        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn partial_embedding_coverage_keeps_ann_available() {
        let root = std::env::temp_dir().join(format!("crai-partial-ann-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");
        std::fs::write(&chunks_path, concat!(
            r#"{"chunk_id":"chunk-a","document_id":"doc-a","source_path":"a.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"alpha lexical evidence"}"#, "\n",
            r#"{"chunk_id":"chunk-b","document_id":"doc-b","source_path":"b.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"beta lexical evidence"}"#, "\n"
        )).unwrap();
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([
                EmbeddingRecord {
                    chunk_id: "chunk-a".into(),
                    model_id: "test-model".into(),
                    dimensions: 2,
                    embedding: vec![0.0, 1.0],
                },
                EmbeddingRecord {
                    chunk_id: "stale-chunk-from-previous-generation".into(),
                    model_id: "test-model".into(),
                    dimensions: 2,
                    embedding: vec![1.0, 0.0],
                },
            ])
            .unwrap();
        store.save(&embeddings_path).unwrap();
        build_test_ann_artifact(&root, &embeddings_path);

        let provider: Arc<dyn EmbeddingProvider> = Arc::new(FixedEmbeddingProvider);
        let retriever = Retriever::load_generation_with_ann_policy(
            &chunks_path,
            &embeddings_path,
            Some(provider),
            true,
        )
        .unwrap();
        assert!(retriever.has_vector_index());
        assert_eq!(retriever.document_count(), 2);
        assert_eq!(retriever.vector_document_count(), 2);
        assert_eq!(retriever.matched_embedding_record_count(), 1);
        assert_eq!(retriever.unmatched_embedding_record_count(), 1);
        assert_eq!(
            retriever.vector_index_state(),
            "ready_with_unmatched_chunks"
        );

        let vector_results = retriever.search_vector_only("unrelated", 1).await.unwrap();
        assert_eq!(
            vector_results.first().map(|chunk| chunk.chunk_id.as_str()),
            Some("chunk-a")
        );
        let results = retriever.search("alpha", 2);
        assert!(!results.is_empty());
        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn malformed_embeddings_disable_ann_but_keep_bm25_generation_loadable() {
        let root =
            std::env::temp_dir().join(format!("crai-malformed-ann-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");
        std::fs::write(&chunks_path,
            r#"{"chunk_id":"chunk-current","document_id":"doc-a","source_path":"a.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"current lexical evidence"}"#.to_string() + "\n"
        ).unwrap();
        std::fs::write(&embeddings_path, "{invalid embedding json}\n").unwrap();

        let provider: Arc<dyn EmbeddingProvider> = Arc::new(FixedEmbeddingProvider);
        let retriever = Retriever::load_generation_with_ann_policy(
            &chunks_path,
            &embeddings_path,
            Some(provider),
            true,
        )
        .unwrap();
        assert!(!retriever.has_vector_index());
        assert_eq!(retriever.vector_index_state(), "ann_unavailable");
        assert!(retriever.vector_index_error().is_some());
        let results = retriever.search("current lexical", 1);
        assert_eq!(
            results.first().map(|chunk| chunk.chunk_id.as_str()),
            Some("chunk-current")
        );

        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn stale_embedding_chunk_ids_disable_only_ann_not_bm25() {
        let root = std::env::temp_dir().join(format!("crai-stale-ann-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");
        std::fs::write(&chunks_path,
            r#"{"chunk_id":"chunk-current","document_id":"doc-a","source_path":"a.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"current lexical evidence"}"#.to_string() + "\n"
        ).unwrap();
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([EmbeddingRecord {
                chunk_id: "chunk-from-old-generation".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![1.0, 0.0],
            }])
            .unwrap();
        store.save(&embeddings_path).unwrap();
        build_test_ann_artifact(&root, &embeddings_path);

        let provider: Arc<dyn EmbeddingProvider> = Arc::new(FixedEmbeddingProvider);
        let retriever = Retriever::load_generation_with_ann_policy(
            &chunks_path,
            &embeddings_path,
            Some(provider),
            true,
        )
        .unwrap();
        assert!(!retriever.has_vector_index());
        assert_eq!(retriever.vector_index_state(), "ann_chunk_mapping_mismatch");
        assert_eq!(retriever.unmatched_embedding_record_count(), 1);
        let results = retriever.search("current lexical", 1);
        assert_eq!(
            results.first().map(|chunk| chunk.chunk_id.as_str()),
            Some("chunk-current")
        );

        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn hybrid_retrieval_finds_semantic_match_without_bm25_match() {
        let root = std::env::temp_dir().join(format!("crai-hybrid-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");

        std::fs::write(
            &chunks_path,
            r#"{"chunk_id":"semantic","document_id":"doc-1","source_path":"docs/semantic.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"vector retrieval target"}"#.to_string() + "\n",
        )
        .unwrap();

        let mut store = EmbeddingStore::new("test-model").unwrap();
        store
            .upsert([EmbeddingRecord {
                chunk_id: "  semantic  ".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![1.0, 0.0],
            }])
            .unwrap();
        store.save(&embeddings_path).unwrap();
        build_test_ann_artifact(&root, &embeddings_path);

        let provider: Arc<dyn EmbeddingProvider> = Arc::new(FixedEmbeddingProvider);
        let retriever = Retriever::load_generation_with_ann_policy(
            &chunks_path,
            &embeddings_path,
            Some(provider),
            true,
        )
        .unwrap();
        let results = retriever.search_hybrid("unrelated query tokens", 1).await;

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].chunk_id, "semantic");

        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn channel_metrics_report_mrr_and_keep_native_score_units_separate() {
        let hits = vec![
            RetrievalChannelHit {
                query_index: 0,
                channel: "bm25".into(),
                chunk_id: "a".into(),
                rank: 1,
                score: Some(12.0),
                distance: None,
            },
            RetrievalChannelHit {
                query_index: 0,
                channel: "bm25".into(),
                chunk_id: "b".into(),
                rank: 2,
                score: Some(8.0),
                distance: None,
            },
            RetrievalChannelHit {
                query_index: 1,
                channel: "ann_hnsw".into(),
                chunk_id: "c".into(),
                rank: 2,
                score: None,
                distance: Some(0.12),
            },
        ];

        let metrics = summarize_channel_hits(&hits, 2);
        assert_eq!(metrics.len(), 2);
        let bm25 = metrics.iter().find(|item| item.channel == "bm25").unwrap();
        assert_eq!(bm25.hit_count, 2);
        assert_eq!(bm25.unique_chunk_count, 2);
        assert_eq!(bm25.queries_with_hits, 1);
        assert_eq!(bm25.mean_reciprocal_rank, 0.5);

        let ann = metrics
            .iter()
            .find(|item| item.channel == "ann_hnsw")
            .unwrap();
        assert_eq!(ann.hit_count, 1);
        assert_eq!(ann.mean_reciprocal_rank, 0.25);
    }

    #[test]
    fn persisted_channel_hits_are_bounded_per_query_and_channel() {
        let hits = (0..3)
            .flat_map(|query_index| {
                ["bm25", "ann_elasticsearch"]
                    .into_iter()
                    .flat_map(move |channel| {
                        (1..=40).map(move |rank| RetrievalChannelHit {
                            query_index,
                            channel: channel.to_string(),
                            chunk_id: format!("{channel}-{query_index}-{rank}"),
                            rank,
                            score: Some(rank as f64),
                            distance: None,
                        })
                    })
            })
            .collect::<Vec<_>>();
        let bounded = bounded_channel_hits(&hits, 8);
        assert_eq!(bounded.len(), 3 * 2 * 8);
        assert!(bounded.iter().all(|hit| hit.rank <= 8));
    }

    #[test]
    fn elasticsearch_knn_hits_prevent_false_all_ann_channels_fallback() {
        assert!(all_vector_channels_empty(0, 0, 0));
        assert!(!all_vector_channels_empty(0, 12, 0));
        assert!(!all_vector_channels_empty(4, 0, 0));
        assert!(!all_vector_channels_empty(0, 0, 3));
    }

    #[tokio::test]
    async fn traced_hybrid_search_records_bm25_rank_and_ann_fallback_reason() {
        let root =
            std::env::temp_dir().join(format!("crai-retrieval-trace-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");
        std::fs::write(
            &chunks_path,
            r#"{"chunk_id":"chunk-a","document_id":"doc-a","source_path":"a.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"alpha retrieval evidence"}"#.to_string() + "\n",
        ).unwrap();

        let retriever =
            Retriever::load_generation_with_ann_policy(&chunks_path, &embeddings_path, None, false)
                .unwrap();
        let queries = vec!["alpha retrieval".to_string()];
        let (chunks, trace) = retriever
            .search_hybrid_queries_with_trace(queries.clone(), 1)
            .await;

        assert_eq!(
            chunks.first().map(|chunk| chunk.chunk_id.as_str()),
            Some("chunk-a")
        );
        assert!(trace.channel_hits.iter().any(|hit| {
            hit.channel == "bm25"
                && hit.chunk_id == "chunk-a"
                && hit.rank == 1
                && hit.score.is_some()
        }));
        assert!(trace
            .fallback_reasons
            .iter()
            .any(|reason| reason.contains("ANN channels unavailable")));

        drop(retriever);
        std::fs::remove_dir_all(root).unwrap();
    }
}
