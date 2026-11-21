use crate::embedding::{
    EmbeddingProvider, EmbeddingRecord, EmbeddingStore, OpenAiCompatibleEmbeddingProvider,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use sha2::{Digest, Sha256};
use tokio::io::AsyncBufReadExt;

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
    let embedding_path = generation_dir.join("embeddings.jsonl");
    let mut store = load_previous_store(knowledge_root, &model_id)?;
    let checkpoint_dir = checkpoint_directory(knowledge_root, &model_id);
    let checkpoint_started = Instant::now();
    let checkpoint_store = load_checkpoint_store(&checkpoint_dir, &model_id)?;
    let checkpoint_count = checkpoint_store.len();
    store.merge_from(checkpoint_store)?;
    eprintln!(
        "Knowledge embedding resume: model={}, checkpoint_vectors={}, load_elapsed_ms={}, checkpoint_dir={}",
        model_id,
        checkpoint_count,
        checkpoint_started.elapsed().as_millis(),
        checkpoint_dir.display()
    );

    // Stream chunks instead of materializing the entire corpus. For a corpus
    // with hundreds of thousands of chunks this avoids retaining every chunk
    // body while the embedding vectors are also resident in memory.
    let file = tokio::fs::File::open(&chunks_path)
        .await
        .map_err(|error| format!("Failed to open generation chunks {}: {error}", chunks_path.display()))?;
    let reader = tokio::io::BufReader::new(file);
    let mut lines = reader.lines();
    let mut batch = Vec::with_capacity(EMBEDDING_BATCH_SIZE);
    let mut seen_chunk_ids = HashSet::new();
    let mut total_chunks = 0usize;
    let mut reused_embeddings = 0usize;
    let mut generated_embeddings = 0usize;
    let mut line_number = 0usize;
    let mut batch_number = 0usize;
    let embedding_started = Instant::now();
    eprintln!(
        "Knowledge embedding started: generation={}, chunks_file={}, batch_size={}, reused_vectors={}",
        generation_dir.file_name().and_then(|name| name.to_str()).unwrap_or("unknown"),
        chunks_path.display(),
        EMBEDDING_BATCH_SIZE,
        store.len()
    );

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|error| format!("Generation chunk read failed at line {}: {error}", line_number + 1))?
    {
        line_number += 1;
        let Some(chunk) = parse_chunk_line(&line, line_number)? else {
            continue;
        };
        if !seen_chunk_ids.insert(chunk.chunk_id.clone()) {
            return Err(format!(
                "Duplicate chunk ID in generation at line {line_number}: {}",
                chunk.chunk_id
            ));
        }

        total_chunks += 1;
        if store.get(&chunk.chunk_id).is_some() {
            reused_embeddings += 1;
            continue;
        }

        batch.push(chunk);
        if batch.len() == EMBEDDING_BATCH_SIZE {
            batch_number += 1;
            let batch_size = batch.len();
            let first_chunk_id = batch.first().map(|chunk| chunk.chunk_id.as_str()).unwrap_or("unknown");
            let completed = embed_batch(
                &provider,
                &model_id,
                &batch,
                &mut store,
                &checkpoint_dir,
            )
            .await
            .map_err(|error| format!(
                "Embedding batch {batch_number} failed at source line {line_number} (batch_size={batch_size}, first_chunk_id={first_chunk_id}): {error}"
            ))?;
            generated_embeddings += completed;
            if batch_number == 1 || batch_number % 100 == 0 {
                eprintln!(
                    "Knowledge embedding progress: batches={}, scanned_chunks={}, generated_vectors={}, reused_vectors={}, elapsed_secs={:.1}",
                    batch_number,
                    total_chunks,
                    generated_embeddings,
                    reused_embeddings,
                    embedding_started.elapsed().as_secs_f64()
                );
            }
            batch.clear();
        }
    }

    if !batch.is_empty() {
        batch_number += 1;
        let batch_size = batch.len();
        let first_chunk_id = batch.first().map(|chunk| chunk.chunk_id.as_str()).unwrap_or("unknown");
        let completed = embed_batch(
            &provider,
            &model_id,
            &batch,
            &mut store,
            &checkpoint_dir,
        )
        .await
        .map_err(|error| format!(
            "Final embedding batch {batch_number} failed at source line {line_number} (batch_size={batch_size}, first_chunk_id={first_chunk_id}): {error}"
        ))?;
        generated_embeddings += completed;
    }

    eprintln!(
        "Knowledge embedding scan complete: batches={}, total_chunks={}, generated_vectors={}, reused_vectors={}, elapsed_secs={:.1}",
        batch_number,
        total_chunks,
        generated_embeddings,
        reused_embeddings,
        embedding_started.elapsed().as_secs_f64()
    );

    // Previous generations and checkpoints can contain vectors for deleted
    // documents. The published artifact must contain only current chunk IDs.
    store.retain_chunk_ids(seen_chunk_ids.iter().map(String::as_str));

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

async fn embed_batch(
    provider: &dyn EmbeddingProvider,
    model_id: &str,
    batch: &[ChunkInput],
    store: &mut EmbeddingStore,
    checkpoint_dir: &Path,
) -> Result<usize, String> {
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
            model_id: model_id.to_string(),
            dimensions: embedding.len(),
            embedding,
        })
        .collect();

    store.upsert(records.clone())?;
    save_checkpoint_batch(checkpoint_dir, model_id, &records)?;
    Ok(records.len())
}

fn parse_chunk_line(line: &str, line_number: usize) -> Result<Option<ChunkInput>, String> {
    if line.trim().is_empty() {
        return Ok(None);
    }

    let chunk: ChunkInput = serde_json::from_str(line)
        .map_err(|error| format!("Invalid chunk JSON at line {line_number}: {error}"))?;
    if chunk.chunk_id.trim().is_empty() || chunk.content.trim().is_empty() {
        return Err(format!(
            "Chunk at line {line_number} has an empty ID or content"
        ));
    }

    Ok(Some(chunk))
}


fn load_previous_store(knowledge_root: &Path, model_id: &str) -> Result<EmbeddingStore, String> {
    let pointer = knowledge_root.join("State").join("active-generation.txt");
    if !pointer.exists() {
        return EmbeddingStore::new(model_id);
    }

    let previous_id = fs::read_to_string(&pointer)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_chunk_lines_and_skips_blank_lines() {
        assert!(parse_chunk_line("  ", 1).unwrap().is_none());
        let chunk = parse_chunk_line(
            r#"{"chunk_id":"a","content":"alpha"}"#,
            2,
        )
        .unwrap()
        .unwrap();
        assert_eq!(chunk.chunk_id, "a");
        assert_eq!(chunk.content, "alpha");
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
        assert!(parse_chunk_line(
            r#"{"chunk_id":"a","content":" "}"#,
            1,
        )
        .is_err());
    }
}
