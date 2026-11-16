use crate::bm25::{Bm25Document, Bm25Index, SearchResult};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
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
    chunks: Vec<RetrievedChunk>,
    chunk_lookup: HashMap<String, usize>,
    source_path: Option<PathBuf>,
}

impl Retriever {
    pub fn new() -> Self {
        Self {
            index: Bm25Index::new(),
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

            // Skip duplicate chunk IDs before indexing.
            if lookup.contains_key(&record.chunk_id) {
                continue;
            }

            let index = chunks.len();

            documents.push(Bm25Document {
                id: record.chunk_id.clone(),
                content: record.content.clone(),
            });

            // Preserve the previous behavior for duplicate IDs:
            // the first occurrence is used for result lookup.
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

    pub fn search(&self, query: &str, top_k: usize) -> Vec<RetrievedChunk> {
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
            top_k
        };

        let results: Vec<SearchResult> = self.index.search(query, candidate_k);

        results
            .into_iter()
            .filter_map(|result| {
                let index = self.chunk_lookup.get(&result.document_id)?;
                let mut retrieved = self.chunks.get(*index)?.clone();

                if windows_query
                    && !retrieved
                        .source_path
                        .to_ascii_lowercase()
                        .contains("\\sources\\windows\\")
                {
                    return None;
                }

                retrieved.score = result.score;
                Some(retrieved)
            })
            .take(top_k)
            .collect()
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
