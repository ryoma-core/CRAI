use crate::{
    bm25::{Bm25Document, Bm25Index, SearchResult},
    embedding::{EmbeddingProvider, EmbeddingStore},
    vector_search::{reciprocal_rank_fusion, VectorDocument, VectorIndex},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader},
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
    index: Bm25Index,
    vector_index: Option<VectorIndex>,
    embedding_provider: Option<Arc<dyn EmbeddingProvider>>,
    chunks: Vec<RetrievedChunk>,
    chunk_lookup: HashMap<String, usize>,
    source_path: Option<PathBuf>,
}

impl Retriever {
    pub fn new() -> Self {
        Self {
            index: Bm25Index::new(),
            vector_index: None,
            embedding_provider: None,
            chunks: Vec::new(),
            chunk_lookup: HashMap::new(),
            source_path: None,
        }
    }

    pub fn load_latest(chunks_root: &Path) -> Result<Self, String> {
        let mut retriever = Self::new();

        if !chunks_root.is_dir() {
            return Ok(retriever);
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

        if let Some(path) = files.pop() {
            retriever.load(&path)?;
        }

        Ok(retriever)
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

        let store = match EmbeddingStore::load(embeddings_path, provider.model_id()) {
            Ok(store) => store,
            Err(error) => {
                eprintln!("Hybrid retrieval disabled; embedding store unavailable: {error}");
                return Ok(retriever);
            }
        };

        let documents = store
            .records()
            .filter(|record| retriever.chunk_lookup.contains_key(&record.chunk_id))
            .map(|record| VectorDocument {
                id: record.chunk_id.clone(),
                embedding: record.embedding.clone(),
            })
            .collect::<Vec<_>>();

        if documents.is_empty() {
            eprintln!("Hybrid retrieval disabled; no matching chunk embeddings were found.");
            return Ok(retriever);
        }

        let mut vector_index = VectorIndex::new();
        if let Err(error) = vector_index.add_documents(documents) {
            eprintln!("Hybrid retrieval disabled; vector index validation failed: {error}");
            return Ok(retriever);
        }

        eprintln!(
            "Hybrid retrieval ready: {} vectors, model={}",
            vector_index.document_count(),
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

        let reader = BufReader::new(file);
        let mut documents = Vec::new();
        let mut chunks = Vec::new();
        let mut lookup = HashMap::new();

        for (line_number, line) in reader.lines().enumerate() {
            let line = line.map_err(|e| format!("Failed to read line {}: {e}", line_number + 1))?;

            if line.trim().is_empty() {
                continue;
            }

            let record: ChunkRecord = serde_json::from_str(&line)
                .map_err(|e| format!("Invalid Chunk JSON at line {}: {e}", line_number + 1))?;

            if lookup.contains_key(&record.chunk_id) {
                continue;
            }

            let index = chunks.len();
            documents.push(Bm25Document {
                id: record.chunk_id.clone(),
                content: record.content.clone(),
            });
            lookup.entry(record.chunk_id.clone()).or_insert(index);

            chunks.push(RetrievedChunk {
                chunk_id: record.chunk_id,
                document_id: record.document_id,
                source_path: record.source_path,
                extension: record.extension,
                source_size_bytes: record.source_size_bytes,
                chunk_index: record.chunk_index,
                content: record.content,
                score: 0.0,
            });
        }

        let loaded_count = documents.len();
        self.index.add_documents(documents);
        self.chunks = chunks;
        self.chunk_lookup = lookup;
        self.source_path = Some(path.to_path_buf());
        Ok(loaded_count)
    }

    /// Uses the configured embedding provider for a query vector. Any provider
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

        let query_lower = query.to_ascii_lowercase();
        let windows_query = [
            "windows", "win32", "win64", "ntdll", "ntoskrnl", "ntquery", "ntstatus", "wow64",
            "kisystem",
        ]
        .iter()
        .any(|term| query_lower.contains(term));

        let candidate_k = if windows_query {
            top_k.saturating_mul(10)
        } else {
            top_k.saturating_mul(4).max(top_k)
        };

        let bm25_results: Vec<SearchResult> = self.index.search(query, candidate_k);
        let bm25_ids = bm25_results
            .iter()
            .filter(|result| self.is_allowed_chunk(&result.document_id, windows_query))
            .map(|result| result.document_id.clone())
            .collect::<Vec<_>>();

        let vector_results = query_embedding
            .zip(self.vector_index.as_ref())
            .map(|(query_vector, index)| index.search(query_vector, candidate_k))
            .unwrap_or_default();
        let vector_ids = vector_results
            .iter()
            .filter(|result| self.is_allowed_chunk(&result.document_id, windows_query))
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
                let mut retrieved = self.chunks.get(*index)?.clone();
                retrieved.score = score;
                Some(retrieved)
            })
            .take(top_k)
            .collect()
    }

    fn is_allowed_chunk(&self, chunk_id: &str, windows_query: bool) -> bool {
        if !windows_query {
            return self.chunk_lookup.contains_key(chunk_id);
        }
        self.chunk_lookup
            .get(chunk_id)
            .and_then(|index| self.chunks.get(*index))
            .map(|chunk| {
                chunk
                    .source_path
                    .to_ascii_lowercase()
                    .contains("\\sources\\windows\\")
            })
            .unwrap_or(false)
    }

    pub fn document_count(&self) -> usize {
        self.index.document_count()
    }
}

impl Default for Retriever {
    fn default() -> Self {
        Self::new()
    }
}
