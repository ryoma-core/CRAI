use crate::embedding::{
    EmbeddingProvider, EmbeddingRecord, EmbeddingStore, OpenAiCompatibleEmbeddingProvider,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::Duration,
};
use sha2::{Digest, Sha256};

const EMBEDDING_BATCH_SIZE: usize = 32;

#[derive(Debug, Deserialize)]
struct ChunkInput {
    chunk_id: String,
    content: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EmbeddingPipelineStats {
    pub enabled: bool,
    pub model_id: Option<String>,
    pub total_chunks: usize,
    pub reused_embeddings: usize,
    pub generated_embeddings: usize,
}

pub async fn build_generation_embeddings(
    generation_dir: &Path,
    knowledge_root: &Path,
) -> Result<EmbeddingPipelineStats, String> {
    let base_url = std::env::var("CRAI_EMBEDDING_URL").ok();
    let model_id = std::env::var("CRAI_EMBEDDING_MODEL").ok();

    let (Some(base_url), Some(model_id)) = (base_url, model_id) else {
        return Ok(EmbeddingPipelineStats {
            enabled: false,
            model_id: None,
            total_chunks: 0,
            reused_embeddings: 0,
            generated_embeddings: 0,
        });
    };

    let api_key = std::env::var("CRAI_EMBEDDING_API_KEY").ok();
    let timeout_seconds = std::env::var("CRAI_EMBEDDING_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(120);

    let provider = OpenAiCompatibleEmbeddingProvider::new(
        base_url,
        model_id.clone(),
        api_key,
        Duration::from_secs(timeout_seconds),
    )?;

    let chunks_path = generation_dir.join("chunks.jsonl");
    let chunks = tokio::task::spawn_blocking(move || read_chunks(&chunks_path))
        .await
        .map_err(|error| format!("Embedding chunk read task failed: {error}"))??;

    let total_chunks = chunks.len();
    let embedding_path = generation_dir.join("embeddings.jsonl");
    let mut store = load_previous_store(knowledge_root, &model_id)?;
    let checkpoint_dir = checkpoint_directory(knowledge_root, &model_id);
    let checkpoint_store = load_checkpoint_store(&checkpoint_dir, &model_id)?;
    store.upsert(checkpoint_store.records().cloned())?;

    let missing = store.missing_ids(chunks.iter().map(|chunk| chunk.chunk_id.as_str()));
    let reused_embeddings = total_chunks.saturating_sub(missing.len());
    // Avoid a quadratic scan when a generation has many chunks and few cached embeddings.
    // A HashSet keeps membership checks amortized O(1), so filtering remains O(chunks + missing).
    let missing_ids: std::collections::HashSet<&str> =
        missing.iter().map(String::as_str).collect();
    let missing_chunks: Vec<&ChunkInput> = chunks
        .iter()
        .filter(|chunk| missing_ids.contains(chunk.chunk_id.as_str()))
        .collect();

    for batch in missing_chunks.chunks(EMBEDDING_BATCH_SIZE) {
        let texts: Vec<String> = batch.iter().map(|chunk| chunk.content.clone()).collect();
        let vectors = provider.embed(&texts).await?;

        if vectors.len() != batch.len() {
            return Err(format!(
                "Embedding batch result mismatch: expected {}, got {}",
                batch.len(),
                vectors.len()
            ));
        }

        let records: Vec<EmbeddingRecord> = batch
            .iter()
            .zip(vectors)
            .map(|(chunk, embedding)| EmbeddingRecord {
                chunk_id: chunk.chunk_id.clone(),
                model_id: model_id.clone(),
                dimensions: embedding.len(),
                embedding,
            })
            .collect();

        // Persist each completed batch independently. A process interruption can
        // therefore resume from durable, atomically-written batch files instead
        // of repeating every embedding request from the beginning.
        store.upsert(records.clone())?;
        save_checkpoint_batch(&checkpoint_dir, &model_id, &records)?;
    }

    // The previous generation and persistent checkpoints may contain vectors
    // for removed or modified-outdated chunks. Keep the new artifact generation-scoped.
    store.retain_chunk_ids(chunks.iter().map(|chunk| chunk.chunk_id.as_str()));

    let generated_embeddings = missing.len();
    let output = embedding_path.clone();
    tokio::task::spawn_blocking(move || store.save(&output))
        .await
        .map_err(|error| format!("Embedding store save task failed: {error}"))??;

    Ok(EmbeddingPipelineStats {
        enabled: true,
        model_id: Some(model_id),
        total_chunks,
        reused_embeddings,
        generated_embeddings,
    })
}

fn checkpoint_directory(knowledge_root: &Path, model_id: &str) -> PathBuf {
    let model_hash = hex::encode(Sha256::digest(model_id.as_bytes()));
    knowledge_root
        .join("State")
        .join("EmbeddingCheckpoints")
        .join(model_hash)
}

pub fn cleanup_embedding_checkpoints(
    knowledge_root: &Path,
    model_id: &str,
) -> Result<(), String> {
    let checkpoint_dir = checkpoint_directory(knowledge_root, model_id);
    if checkpoint_dir.exists() {
        fs::remove_dir_all(&checkpoint_dir).map_err(|error| {
            format!(
                "Embedding checkpoint cleanup failed for {}: {error}",
                checkpoint_dir.display()
            )
        })?;
    }
    Ok(())
}

fn load_checkpoint_store(
    checkpoint_dir: &Path,
    model_id: &str,
) -> Result<EmbeddingStore, String> {
    let mut store = EmbeddingStore::new(model_id)?;
    if !checkpoint_dir.exists() {
        return Ok(store);
    }

    let mut paths = fs::read_dir(checkpoint_dir)
        .map_err(|error| format!("Embedding checkpoint directory read failed: {error}"))?
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| format!("Embedding checkpoint entry read failed: {error}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    paths.sort();

    for path in paths {
        if path.extension().and_then(|value| value.to_str()) != Some("jsonl")
            || !path.is_file()
        {
            continue;
        }

        let batch = EmbeddingStore::load(&path, model_id).map_err(|error| {
            format!(
                "Embedding checkpoint {} is invalid: {error}",
                path.display()
            )
        })?;
        store.upsert(batch.records().cloned())?;
    }

    Ok(store)
}

fn save_checkpoint_batch(
    checkpoint_dir: &Path,
    model_id: &str,
    records: &[EmbeddingRecord],
) -> Result<(), String> {
    if records.is_empty() {
        return Ok(());
    }

    let mut batch_store = EmbeddingStore::new(model_id)?;
    batch_store.upsert(records.iter().cloned())?;

    let mut hasher = Sha256::new();
    for record in records {
        hasher.update(record.chunk_id.as_bytes());
        hasher.update([0]);
    }
    let checkpoint_path = checkpoint_dir.join(format!(
        "{}.jsonl",
        hex::encode(hasher.finalize())
    ));

    // EmbeddingStore::save writes to a temporary sibling and atomically replaces
    // the destination, so an interrupted write cannot leave a partial checkpoint.
    batch_store.save(&checkpoint_path)
}

fn read_chunks(path: &Path) -> Result<Vec<ChunkInput>, String> {
    let file = File::open(path).map_err(|error| {
        format!(
            "Failed to open generation chunks {}: {error}",
            path.display()
        )
    })?;
    let reader = BufReader::new(file);
    let mut chunks = Vec::new();

    for (index, line) in reader.lines().enumerate() {
        let line =
            line.map_err(|error| format!("Failed to read chunk line {}: {error}", index + 1))?;
        if line.trim().is_empty() {
            continue;
        }

        let chunk: ChunkInput = serde_json::from_str(&line)
            .map_err(|error| format!("Invalid chunk JSON at line {}: {error}", index + 1))?;
        if chunk.chunk_id.trim().is_empty() || chunk.content.trim().is_empty() {
            return Err(format!(
                "Chunk at line {} has an empty ID or content",
                index + 1
            ));
        }
        chunks.push(chunk);
    }

    Ok(chunks)
}

fn load_previous_store(knowledge_root: &Path, model_id: &str) -> Result<EmbeddingStore, String> {
    let pointer = knowledge_root.join("State").join("active-generation.txt");
    if !pointer.exists() {
        return EmbeddingStore::new(model_id);
    }

    let previous_id = std::fs::read_to_string(pointer)
        .map_err(|error| format!("Previous generation pointer read failed: {error}"))?;
    let previous_id = previous_id.trim();

    if previous_id.is_empty()
        || previous_id.contains('/')
        || previous_id.contains('\\')
        || previous_id.contains("..")
    {
        return Err("Invalid previous generation ID for embedding reuse".into());
    }

    let previous_store = knowledge_root
        .join("Generations")
        .join(previous_id)
        .join("embeddings.jsonl");

    if !previous_store.exists() {
        return EmbeddingStore::new(model_id);
    }

    match EmbeddingStore::load(&previous_store, model_id) {
        Ok(store) => Ok(store),
        Err(error) if error.contains("Embedding model mismatch") => {
            eprintln!("Embedding cache model changed; rebuilding embeddings: {error}");
            EmbeddingStore::new(model_id)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_chunk_jsonl_and_skips_blank_lines() {
        let path = std::env::temp_dir().join(format!(
            "crai-embedding-chunks-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &path,
            "{\"chunk_id\":\"a\",\"content\":\"alpha\"}\n\n{\"chunk_id\":\"b\",\"content\":\"beta\"}\n",
        )
        .unwrap();

        let chunks = read_chunks(&path).unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].chunk_id, "a");
        assert_eq!(chunks[1].content, "beta");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn embedding_checkpoints_survive_reload_and_resume_by_chunk_id() {
        let root = std::env::temp_dir().join(format!(
            "crai-embedding-checkpoints-{}",
            uuid::Uuid::new_v4()
        ));
        let checkpoint_dir = root.join("checkpoints");

        let first_batch = vec![
            EmbeddingRecord {
                chunk_id: "chunk-a".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.1, 0.2],
            },
            EmbeddingRecord {
                chunk_id: "chunk-b".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.3, 0.4],
            },
        ];
        save_checkpoint_batch(&checkpoint_dir, "test-model", &first_batch).unwrap();

        let resumed = load_checkpoint_store(&checkpoint_dir, "test-model").unwrap();
        assert_eq!(resumed.len(), 2);
        assert_eq!(
            resumed.missing_ids(["chunk-a", "chunk-b", "chunk-c"]),
            vec!["chunk-c".to_string()]
        );
        assert_eq!(
            resumed.get("chunk-a").unwrap().embedding,
            vec![0.1, 0.2]
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_empty_chunk_fields() {
        let path = std::env::temp_dir().join(format!(
            "crai-embedding-invalid-{}.jsonl",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, "{\"chunk_id\":\"a\",\"content\":\" \"}\n").unwrap();

        assert!(read_chunks(&path).is_err());
        let _ = std::fs::remove_file(path);
    }
}
