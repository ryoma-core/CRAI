use crate::{
    bm25::SearchResult,
    disk_bm25::DiskBm25Index,
    embedding::{EmbeddingProvider, EmbeddingStore},
    vector_search::{reciprocal_rank_fusion, VectorDocument, VectorIndex},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Deserialize)]
struct ChunkRecord {
    chunk_id: String,
    document_id: String,
    source_path: String,
    extension: String,
    source_size_bytes: u64,
    chunk_index: usize,
    content: String,
}

#[derive(Debug, Clone)]
pub struct RetrievedChunk {
    pub chunk_id: String,
    pub document_id: String,
    pub source_path: String,
    pub extension: String,
    pub source_size_bytes: u64,
    pub chunk_index: usize,
    pub content: String,
    pub score: f64,
}

pub struct Retriever {
    index: Option<DiskBm25Index>,
    vector_index: Option<VectorIndex>,
    embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
    chunks: Vec<RetrievedChunk>,
    chunk_offsets: Vec<(u64, u64)>,
    chunk_lookup: HashMap<String, usize>,
    source_path: Option<PathBuf>,
    vector_index_state: &'static str,
    vector_index_error: Option<String>,
    embedding_records: usize,
    matched_embedding_records: usize,
    unmatched_embedding_records: usize,
    sample_unmatched_embedding_ids: Vec<String>,
    sample_missing_chunk_ids: Vec<String>,
}

impl Retriever {
    pub fn new() -> Self {
        Self {
            index: None,
            vector_index: None,
            embedding_provider: None,
            chunks: Vec::new(),
            chunk_offsets: Vec::new(),
            chunk_lookup: HashMap::new(),
            source_path: None,
            vector_index_state: "provider_unconfigured",
            vector_index_error: None,
            embedding_records: 0,
            matched_embedding_records: 0,
            unmatched_embedding_records: 0,
            sample_unmatched_embedding_ids: Vec::new(),
            sample_missing_chunk_ids: Vec::new(),
        }
    }

    pub fn load_latest(chunks_root: &Path) -> Result<Self, String> {
        Self::load_latest_with_provider(chunks_root, None)
    }

    /// Loads the latest legacy Chunk file and, when available, its optional
    /// sidecar embedding store. The original Chunk JSONL is never modified.
    pub fn load_latest_with_provider(
        chunks_root: &Path,
        provider: Option<Arc<dyn EmbeddingProvider>>,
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
                Self::load_generation(&chunks_path, &embeddings_path, provider)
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
        let mut retriever = Self::new();
        retriever.load(chunks_path)?;

        let Some(provider) = provider else {
            return Ok(retriever);
        };

        let max_in_memory_bytes = std::env::var("CRAI_MAX_IN_MEMORY_EMBEDDING_BYTES")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(512 * 1024 * 1024);
        if let Ok(metadata) = std::fs::metadata(embeddings_path) {
            if metadata.len() > max_in_memory_bytes {
                retriever.vector_index_state = "embedding_store_exceeds_memory_budget";
                retriever.vector_index_error = Some(format!(
                    "Embedding store is {} bytes; in-memory loading limit is {} bytes.                      Configure a disk-backed vector index before loading this generation.",
                    metadata.len(),
                    max_in_memory_bytes
                ));
                eprintln!(
                    "Hybrid retrieval disabled to protect memory: {}",
                    retriever.vector_index_error.as_deref().unwrap_or("embedding store exceeds memory budget")
                );
                return Ok(retriever);
            }
        }

        let store = match EmbeddingStore::load(embeddings_path, provider.model_id()) {
            Ok(store) => store,
            Err(error) => {
                retriever.vector_index_state = "embedding_store_unavailable";
                retriever.vector_index_error = Some(error.clone());
                eprintln!("Hybrid retrieval disabled; embedding store unavailable: {error}");
                return Ok(retriever);
            }
        };

        retriever.embedding_records = store.len();
        let mut documents = Vec::new();
        for record in store.into_records() {
            let normalized_id = normalize_chunk_id(&record.chunk_id);
            if retriever.chunk_lookup.contains_key(&normalized_id) {
                documents.push(VectorDocument {
                    id: normalized_id,
                    embedding: record.embedding,
                });
            } else if retriever.sample_unmatched_embedding_ids.len() < 5 {
                retriever.sample_unmatched_embedding_ids.push(record.chunk_id);
            }
        }
        let matched_ids: std::collections::HashSet<&str> =
            documents.iter().map(|document| document.id.as_str()).collect();
        retriever.sample_missing_chunk_ids = retriever.chunks.iter()
            .filter(|chunk| !matched_ids.contains(chunk.chunk_id.as_str()))
            .take(5)
            .map(|chunk| chunk.chunk_id.clone())
            .collect();

        retriever.matched_embedding_records = documents.len();
        retriever.unmatched_embedding_records = retriever
            .embedding_records
            .saturating_sub(retriever.matched_embedding_records);

        if documents.is_empty() {
            retriever.vector_index_state = "no_matching_embeddings";
            retriever.vector_index_error = Some(format!(
                "Embedding store contains {} records but none match the {} loaded chunks",
                retriever.embedding_records,
                retriever.document_count()
            ));
            eprintln!("Hybrid retrieval disabled; {}", retriever.vector_index_error.as_deref().unwrap_or("no matching embeddings"));
            return Ok(retriever);
        }

        let mut vector_index = VectorIndex::new();
        if let Err(error) = vector_index.add_documents(documents) {
            retriever.vector_index_state = "vector_index_invalid";
            retriever.vector_index_error = Some(error.clone());
            eprintln!("Hybrid retrieval disabled; vector index validation failed: {error}");
            return Ok(retriever);
        }

        retriever.vector_index_state = "ready";
        eprintln!(
            "Hybrid retrieval ready: {} vectors, {} unmatched embeddings, model={}",
            vector_index.document_count(),
            retriever.unmatched_embedding_records,
            provider.model_id()
        );
        retriever.vector_index = Some(vector_index);
        retriever.embedding_provider = Some(provider);
        Ok(retriever)
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    pub fn load(&mut self, path: &Path) -> Result<usize, String> {
        let file = File::open(path)
            .map_err(|e| format!("Failed to open Chunk file {}: {e}", path.display()))?;

        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut chunks = Vec::new();
        let mut offsets = Vec::new();
        let mut lookup = HashMap::new();
        let mut line_number = 0usize;

        loop {
            let start = reader.stream_position()
                .map_err(|error| format!("Failed to locate Chunk line: {error}"))?;
            line.clear();
            let bytes_read = reader.read_line(&mut line)
                .map_err(|error| format!("Failed to read line {}: {error}", line_number + 1))?;
            if bytes_read == 0 {
                break;
            }
            line_number += 1;

            if line.trim().is_empty() {
                continue;
            }

            let record: ChunkRecord = serde_json::from_str(&line)
                .map_err(|error| format!("Invalid Chunk JSON at line {line_number}: {error}"))?;

            let chunk_id = normalize_chunk_id(&record.chunk_id);
            if chunk_id.is_empty() {
                return Err(format!("Chunk ID is empty after normalization at line {line_number}"));
            }
            if lookup.contains_key(&chunk_id) {
                return Err(format!("Duplicate Chunk ID after whitespace normalization at line {line_number}"));
            }

            let index = chunks.len();
            // Lexical indexing is built into a generation-scoped SQLite artifact
            // after the source scan; no Posting vectors are retained in RAM.
            lookup.insert(chunk_id.clone(), index);
            chunks.push(RetrievedChunk {
                chunk_id,
                document_id: record.document_id,
                source_path: record.source_path,
                extension: record.extension,
                source_size_bytes: record.source_size_bytes,
                chunk_index: record.chunk_index,
                content: String::new(),
                score: 0.0,
            });
            offsets.push((start, bytes_read as u64));
        }

        let loaded_count = chunks.len();
        self.chunks = chunks;
        self.chunk_offsets = offsets;
        self.chunk_lookup = lookup;
        self.source_path = Some(path.to_path_buf());
        self.index = Some(DiskBm25Index::build_for_chunks(path)?);
        Ok(loaded_count)
    }

    fn load_chunk(&self, index: usize) -> Option<RetrievedChunk> {
        let mut chunk = self.chunks.get(index)?.clone();
        let path = self.source_path.as_ref()?;
        let (offset, length) = *self.chunk_offsets.get(index)?;
        let mut file = File::open(path).ok()?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut line = String::with_capacity(length.min(1024 * 1024) as usize);
        file.take(length).read_to_string(&mut line).ok()?;
        let record: ChunkRecord = serde_json::from_str(&line).ok()?;
        chunk.content = record.content;
        Some(chunk)
    }

    /// Searches several planned queries in one embedding request, then fuses
    /// their already-hybrid rankings with RRF.
    pub async fn search_hybrid_queries(
        &self,
        queries: &[String],
        top_k: usize,
    ) -> Vec<RetrievedChunk> {
        if top_k == 0 || queries.is_empty() {
            return Vec::new();
        }

        let candidate_k = top_k.saturating_mul(4).max(top_k);
        let ranked_lists = if let Some(provider) = self.embedding_provider.as_ref() {
            match provider.embed(queries).await {
                Ok(vectors) if vectors.len() == queries.len() => queries
                    .iter()
                    .zip(vectors.iter())
                    .map(|(query, vector)| {
                        self.search_with_embedding(query, candidate_k, Some(vector))
                            .into_iter()
                            .map(|chunk| chunk.chunk_id)
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>(),
                Ok(_) => {
                    eprintln!("Query embedding batch count mismatch; falling back to BM25.");
                    queries
                        .iter()
                        .map(|query| {
                            self.search(query, candidate_k)
                                .into_iter()
                                .map(|chunk| chunk.chunk_id)
                                .collect()
                        })
                        .collect()
                }
                Err(error) => {
                    eprintln!("Query embedding batch failed; falling back to BM25: {error}");
                    queries
                        .iter()
                        .map(|query| {
                            self.search(query, candidate_k)
                                .into_iter()
                                .map(|chunk| chunk.chunk_id)
                                .collect()
                        })
                        .collect()
                }
            }
        } else {
            queries
                .iter()
                .map(|query| {
                    self.search(query, candidate_k)
                        .into_iter()
                        .map(|chunk| chunk.chunk_id)
                        .collect()
                })
                .collect()
        };

        reciprocal_rank_fusion(&ranked_lists, top_k, 60)
            .into_iter()
            .filter_map(|result| {
                let index = self.chunk_lookup.get(&result.document_id)?;
                let mut chunk = self.load_chunk(*index)?;
                chunk.score = result.score as f64;
                Some(chunk)
            })
            .collect()
    }

    /// Searches only the vector index. It never falls back to BM25, so evaluation
    /// can distinguish an unavailable vector path from lexical retrieval.
    pub async fn search_vector_only(&self, query: &str, top_k: usize) -> Vec<RetrievedChunk> {
        if top_k == 0 {
            return Vec::new();
        }
        let (Some(provider), Some(index)) =
            (self.embedding_provider.as_ref(), self.vector_index.as_ref())
        else {
            return Vec::new();
        };

        let input = vec![query.to_string()];
        let vectors = match provider.embed(&input).await {
            Ok(vectors) if vectors.len() == 1 => vectors,
            Ok(_) => {
                eprintln!("Vector-only query embedding count mismatch.");
                return Vec::new();
            }
            Err(error) => {
                eprintln!("Vector-only query embedding failed: {error}");
                return Vec::new();
            }
        };
        let vector = &vectors[0];
        if index.dimensions() != Some(vector.len()) {
            eprintln!(
                "Vector-only query dimension mismatch: expected {:?}, got {}",
                index.dimensions(),
                vector.len()
            );
            return Vec::new();
        }

        index.search(vector, top_k)
            .into_iter()
            .filter_map(|result| {
                let chunk_index = self.chunk_lookup.get(&result.document_id)?;
                let mut chunk = self.load_chunk(*chunk_index)?;
                chunk.score = result.score as f64;
                Some(chunk)
            })
            .collect()
    }

    /// Uses the configured embedding provider for a single query. Any provider
    /// error is non-fatal and falls back to the established BM25 path.
    pub async fn search_hybrid(&self, query: &str, top_k: usize) -> Vec<RetrievedChunk> {
        let Some(provider) = self.embedding_provider.as_ref() else {
            return self.search(query, top_k);
        };

        let input = vec![query.to_string()];
        match provider.embed(&input).await {
            Ok(vectors) if vectors.len() == 1 => {
                self.search_with_embedding(query, top_k, Some(&vectors[0]))
            }
            Ok(_) => {
                eprintln!("Query embedding result count mismatch; falling back to BM25.");
                self.search(query, top_k)
            }
            Err(error) => {
                eprintln!("Query embedding failed; falling back to BM25: {error}");
                self.search(query, top_k)
            }
        }
    }

    pub fn search(&self, query: &str, top_k: usize) -> Vec<RetrievedChunk> {
        self.search_with_embedding(query, top_k, None)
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

        let bm25_results: Vec<SearchResult> = self.index.as_ref()
            .map(|index| index.search(query, candidate_k))
            .unwrap_or_default();
        let bm25_ids = bm25_results
            .iter()
            .map(|result| result.document_id.clone())
            .collect::<Vec<_>>();

        let vector_results = query_embedding
            .zip(self.vector_index.as_ref())
            .and_then(|(query_vector, index)| {
                if index.dimensions() != Some(query_vector.len()) {
                    eprintln!(
                        "Query embedding dimension mismatch; expected {:?}, got {}; using BM25 fallback for this query.",
                        index.dimensions(),
                        query_vector.len()
                    );
                    return None;
                }
                Some(index.search(query_vector, candidate_k))
            })
            .unwrap_or_default();
        let vector_ids = vector_results
            .iter()
            .map(|result| result.document_id.clone())
            .collect::<Vec<_>>();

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
                let index = self.chunk_lookup.get(&document_id)?;
                let mut retrieved = self.load_chunk(*index)?;
                retrieved.score = score;
                Some(retrieved)
            })
            .take(top_k)
            .collect()
    }

    pub fn has_vector_index(&self) -> bool {
        self.vector_index
            .as_ref()
            .map(|index| index.document_count() > 0)
            .unwrap_or(false)
    }

    pub fn vector_document_count(&self) -> usize {
        self.vector_index
            .as_ref()
            .map(VectorIndex::document_count)
            .unwrap_or(0)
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
        self.index.document_count()
    }
}


/// Chunk IDs are opaque identifiers. The only safe canonicalization is removing
/// surrounding Unicode whitespace; case and path separators remain significant.
fn normalize_chunk_id(value: &str) -> String {
    value.trim().to_string()
}

impl Default for Retriever {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedding::EmbeddingRecord;
    use std::{future::Future, pin::Pin};

    struct RecordingEmbeddingProvider {
        calls: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl EmbeddingProvider for RecordingEmbeddingProvider {
        fn model_id(&self) -> &str { "test-model" }
        fn embed<'a>(&'a self, texts: &'a [String]) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, String>> + Send + 'a>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(texts.to_vec());
                Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
            })
        }
    }

    struct FixedEmbeddingProvider;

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
        assert!(results.iter().any(|chunk| chunk.chunk_id == "security-kerberos"));

        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn planned_queries_are_embedded_as_one_batch_and_reach_both_retrievers() {
        let root = std::env::temp_dir().join(format!("crai-planned-query-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let chunks_path = root.join("chunks.jsonl");
        let embeddings_path = root.join("embeddings.jsonl");
        std::fs::write(&chunks_path, concat!(
            r#"{"chunk_id":"lex-alpha","document_id":"doc-a","source_path":"docs/alpha.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"alpha token lexical evidence"}"#, "\n",
            r#"{"chunk_id":"lex-beta","document_id":"doc-b","source_path":"docs/beta.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"beta token lexical evidence"}"#, "\n",
            r#"{"chunk_id":"vector-only","document_id":"doc-v","source_path":"docs/vector.md","extension":"md","source_size_bytes":10,"chunk_index":0,"content":"semantic evidence with unrelated wording"}"#, "\n"
        )).unwrap();
        let mut store = EmbeddingStore::new("test-model").unwrap();
        store.upsert([
            EmbeddingRecord { chunk_id: "lex-alpha".into(), model_id: "test-model".into(), dimensions: 2, embedding: vec![0.0, 1.0] },
            EmbeddingRecord { chunk_id: "lex-beta".into(), model_id: "test-model".into(), dimensions: 2, embedding: vec![0.0, 1.0] },
            EmbeddingRecord { chunk_id: "vector-only".into(), model_id: "test-model".into(), dimensions: 2, embedding: vec![1.0, 0.0] },
        ]).unwrap();
        store.save(&embeddings_path).unwrap();
        let provider = Arc::new(RecordingEmbeddingProvider { calls: std::sync::Mutex::new(Vec::new()) });
        let retriever = Retriever::load_generation(&chunks_path, &embeddings_path, Some(provider.clone())).unwrap();
        let queries = vec!["alpha token".to_string(), "beta token".to_string()];
        let results = retriever.search_hybrid_queries(&queries, 3).await;
        let ids = results.iter().map(|chunk| chunk.chunk_id.as_str()).collect::<std::collections::HashSet<_>>();
        assert_eq!(provider.calls.lock().unwrap().as_slice(), &[queries.clone()]);
        assert!(ids.contains("lex-alpha"), "first planned query must reach BM25");
        assert!(ids.contains("lex-beta"), "second planned query must reach BM25");
        assert!(ids.contains("vector-only"), "vector candidates must participate in planned fusion");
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

        let provider: Arc<dyn EmbeddingProvider> = Arc::new(FixedEmbeddingProvider);
        let retriever =
            Retriever::load_generation(&chunks_path, &embeddings_path, Some(provider)).unwrap();
        let results = retriever.search_hybrid("unrelated query tokens", 1).await;

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].chunk_id, "semantic");

        std::fs::remove_dir_all(root).unwrap();
    }
}
