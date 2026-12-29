use crate::{embedding::EmbeddingProvider, retriever::Retriever};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct RetrieverCacheKey {
    generation_id: String,
    chunks_path: PathBuf,
    embeddings_path: PathBuf,
    primary_model_id: Option<String>,
    secondary_model_id: Option<String>,
    ann_enabled: bool,
}

struct CachedRetriever {
    key: RetrieverCacheKey,
    value: Arc<Retriever>,
}

/// Process-local cache for immutable Knowledge Generation retrieval snapshots.
///
/// A replacement is published only after the complete BM25/ANN load and
/// compatibility validation succeeds. Existing requests keep their Arc to the
/// previous generation while new requests observe the newly published one.
pub struct GenerationRetrieverRegistry {
    current: tokio::sync::Mutex<Option<CachedRetriever>>,
}

impl Default for GenerationRetrieverRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl GenerationRetrieverRegistry {
    pub fn new() -> Self {
        Self {
            current: tokio::sync::Mutex::new(None),
        }
    }

    pub async fn get_or_load(
        &self,
        generation_id: &str,
        chunks_path: &Path,
        embeddings_path: &Path,
        primary_provider: Option<Arc<dyn EmbeddingProvider>>,
        secondary_provider: Option<Arc<dyn EmbeddingProvider>>,
        ann_enabled: bool,
    ) -> Result<Arc<Retriever>, String> {
        if generation_id.trim().is_empty() {
            return Err("Knowledge Generation ID cannot be empty".into());
        }
        if !chunks_path.is_file() {
            return Err(format!(
                "Generation Chunk source is missing: {}",
                chunks_path.display()
            ));
        }

        let key = RetrieverCacheKey {
            generation_id: generation_id.to_owned(),
            chunks_path: chunks_path.to_path_buf(),
            embeddings_path: embeddings_path.to_path_buf(),
            primary_model_id: primary_provider
                .as_ref()
                .map(|provider| provider.model_id().to_owned()),
            secondary_model_id: secondary_provider
                .as_ref()
                .map(|provider| provider.model_id().to_owned()),
            ann_enabled,
        };

        // Serialize cache misses so concurrent first requests cannot build the
        // same disk indexes repeatedly. The lock is not held by search calls.
        let mut current = self.current.lock().await;
        if let Some(cached) = current.as_ref() {
            if cached.key == key {
                eprintln!(
                    "CRAI retriever registry: cache_hit=true, generation={}, ann_enabled={}, primary_embedding={}, secondary_embedding={}",
                    generation_id,
                    ann_enabled,
                    key.primary_model_id.as_deref().unwrap_or("unconfigured"),
                    key.secondary_model_id.as_deref().unwrap_or("unconfigured")
                );
                return Ok(cached.value.clone());
            }
        }

        let load_started = std::time::Instant::now();
        eprintln!(
            "CRAI retriever registry: cache_hit=false, loading_generation={}, chunks_source_exists={}, embeddings_source_exists={}, ann_enabled={}, primary_embedding={}, secondary_embedding={}",
            generation_id,
            chunks_path.is_file(),
            embeddings_path.is_file(),
            ann_enabled,
            key.primary_model_id.as_deref().unwrap_or("unconfigured"),
            key.secondary_model_id.as_deref().unwrap_or("unconfigured")
        );
        let chunks = chunks_path.to_path_buf();
        let embeddings = embeddings_path.to_path_buf();
        let loaded = tokio::task::spawn_blocking(move || {
            Retriever::load_generation_with_providers(
                &chunks,
                &embeddings,
                primary_provider,
                secondary_provider,
                ann_enabled,
            )
        })
        .await
        .map_err(|error| format!("Generation Retriever load task failed: {error}"))??;

        if loaded.generation_id() != Some(generation_id) {
            return Err(format!(
                "Loaded Retriever Generation mismatch: expected '{}', got '{}'",
                generation_id,
                loaded.generation_id().unwrap_or("unknown")
            ));
        }

        eprintln!(
            "CRAI retriever registry: load_complete=true, generation={}, elapsed_ms={}, vector_index_state={}, document_count={}",
            generation_id,
            load_started.elapsed().as_millis(),
            loaded.vector_index_state(),
            loaded.document_count()
        );
        let value = Arc::new(loaded);
        *current = Some(CachedRetriever {
            key,
            value: value.clone(),
        });
        Ok(value)
    }

    /// Drops only the registry's reference. In-flight requests retain their
    /// immutable snapshot until their own Arc references are released.
    pub async fn invalidate(&self) {
        *self.current.lock().await = None;
    }

    pub async fn cached_generation_id(&self) -> Option<String> {
        self.current
            .lock()
            .await
            .as_ref()
            .map(|cached| cached.key.generation_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(root: &Path, generation_id: &str) -> (PathBuf, PathBuf) {
        let generation = root.join("Generations").join(generation_id);
        fs::create_dir_all(&generation).unwrap();
        let chunks = generation.join("chunks.jsonl");
        fs::write(&chunks, "").unwrap();
        fs::write(
            generation.join("manifest.json"),
            format!(r#"{{"generation_id":"{generation_id}","documents":{{}}}}"#),
        )
        .unwrap();
        (chunks, generation.join("embeddings.jsonl"))
    }

    #[tokio::test]
    async fn concurrent_requests_reuse_one_generation_snapshot() {
        let root =
            std::env::temp_dir().join(format!("crai-retriever-registry-{}", uuid::Uuid::new_v4()));
        let generation_id = "generation-test";
        let (chunks, embeddings) = fixture(&root, generation_id);
        let registry = Arc::new(GenerationRetrieverRegistry::new());

        let first = registry.get_or_load(generation_id, &chunks, &embeddings, None, None, false);
        let second = registry.get_or_load(generation_id, &chunks, &embeddings, None, None, false);
        let (first, second) = tokio::join!(first, second);
        let first = first.unwrap();
        let second = second.unwrap();

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(
            registry.cached_generation_id().await.as_deref(),
            Some(generation_id)
        );

        registry.invalidate().await;
        assert_eq!(registry.cached_generation_id().await, None);
        assert_eq!(first.generation_id(), Some(generation_id));
        drop(second);
        drop(first);
        let _ = fs::remove_dir_all(root);
    }

    #[tokio::test]
    async fn failed_generation_load_does_not_publish_a_snapshot() {
        let root = std::env::temp_dir().join(format!(
            "crai-retriever-registry-invalid-{}",
            uuid::Uuid::new_v4()
        ));
        let (chunks, embeddings) = fixture(&root, "actual-generation");
        let registry = GenerationRetrieverRegistry::new();

        let result = registry
            .get_or_load(
                "different-generation",
                &chunks,
                &embeddings,
                None,
                None,
                false,
            )
            .await;

        assert!(result.is_err());
        assert_eq!(registry.cached_generation_id().await, None);
        let _ = fs::remove_dir_all(root);
    }
}
