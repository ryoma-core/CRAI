use crate::embedding::{
    EmbeddingProvider, EmbeddingRecord, EmbeddingStore, OpenAiCompatibleEmbeddingProvider,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::{BufRead, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use tokio::io::AsyncBufReadExt;

const INITIAL_EMBEDDING_BATCH_SIZE: usize = 384;
const DEFAULT_MAX_EMBEDDING_BATCH_SIZE: usize = 768;
const MAX_EMBEDDING_BATCH_SIZE: usize = 768;
const DEFAULT_EMBEDDING_REQUEST_TIMEOUT_SECS: u64 = 300;
const DEFAULT_EMBEDDING_MAX_ATTEMPTS: u32 = 8;
const DEFAULT_EMBEDDING_JOB_TIMEOUT_SECS: u64 = 86_400;
const DEFAULT_EMBEDDING_BATCH_MEMORY_MIB: u64 = 1536;
const MAX_EMBEDDING_BATCH_MEMORY_MIB: u64 = 3072;

fn configured_embedding_job_timeout() -> Duration {
    let seconds = std::env::var("CRAI_EMBEDDING_JOB_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (3_600..=604_800).contains(value))
        .unwrap_or(DEFAULT_EMBEDDING_JOB_TIMEOUT_SECS);
    Duration::from_secs(seconds)
}

fn configured_embedding_batch_memory_bytes() -> usize {
    let configured_mib = std::env::var("CRAI_EMBEDDING_BATCH_MEMORY_MIB")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (8..=MAX_EMBEDDING_BATCH_MEMORY_MIB).contains(value))
        .unwrap_or(DEFAULT_EMBEDDING_BATCH_MEMORY_MIB);

    let selected_mib = match query_available_ram_mib() {
        Some(available_mib) => {
            let reserve_mib = std::env::var("CRAI_EMBEDDING_RAM_RESERVE_MIB")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|value| (1024..=16384).contains(value))
                .unwrap_or(4096);
            let selected = ram_batch_budget_mib(available_mib, reserve_mib, configured_mib);
            eprintln!(
                "Knowledge RAM batch governor: available_ram_mib={}, reserve_mib={}, configured_payload_mib={}, selected_payload_mib={}",
                available_mib, reserve_mib, configured_mib, selected
            );
            selected
        }
        None => {
            eprintln!("Knowledge RAM batch governor: system memory telemetry unavailable; retaining configured payload budget={configured_mib} MiB");
            configured_mib
        }
    };

    selected_mib
        .saturating_mul(1024 * 1024)
        .min(usize::MAX as u64) as usize
}

fn ram_batch_budget_mib(available_mib: u64, reserve_mib: u64, configured_mib: u64) -> u64 {
    let headroom_mib = available_mib.saturating_sub(reserve_mib);
    let safe_budget_mib = (headroom_mib / 16).clamp(32, MAX_EMBEDDING_BATCH_MEMORY_MIB);
    configured_mib.min(safe_budget_mib)
}

fn query_available_ram_mib() -> Option<u64> {
    #[cfg(target_os = "windows")]
    {
        let mut child = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::Write([Math]::Floor((Get-CimInstance -ClassName Win32_OperatingSystem).FreePhysicalMemory / 1024))",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return None,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
        let mut output = String::new();
        child.stdout.take()?.read_to_string(&mut output).ok()?;
        output.trim().parse::<u64>().ok()
    }

    #[cfg(not(target_os = "windows"))]
    {
        // RAM telemetry is currently implemented with the Windows CIM provider.
        // Keep the configured conservative budget on other targets until a native
        // provider is added rather than failing compilation or guessing capacity.
        None
    }
}

fn configured_embedding_batch_ceiling() -> usize {
    let configured = std::env::var("CRAI_EMBEDDING_BATCH_SIZE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MAX_EMBEDDING_BATCH_SIZE)
        .min(MAX_EMBEDDING_BATCH_SIZE);

    let governor_enabled = !std::env::var("CRAI_EMBEDDING_GPU_BATCH_GOVERNOR")
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            )
        });
    if !governor_enabled {
        return configured;
    }

    match query_free_vram_mib() {
        Some(free_mib) => {
            let reserve_mib = std::env::var("CRAI_EMBEDDING_VRAM_RESERVE_MIB")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .filter(|value| (512..=8192).contains(value))
                .unwrap_or(768);
            let headroom_mib = free_mib.saturating_sub(reserve_mib);
            let gpu_ceiling = vram_batch_ceiling(headroom_mib);
            let selected = configured.min(gpu_ceiling);
            eprintln!(
                "Knowledge GPU batch governor: free_vram_mib={}, reserve_mib={}, safe_headroom_mib={}, configured_ceiling={}, selected_ceiling={}",
                free_mib, reserve_mib, headroom_mib, configured, selected
            );
            selected
        }
        None => {
            eprintln!("Knowledge GPU batch governor: nvidia-smi unavailable or timed out; retaining conservative configured batch ceiling={configured}");
            configured
        }
    }
}

/// Converts free VRAM after the configured safety reserve into a conservative
/// request-size ceiling. This shapes inference activation pressure; it does not
/// allocate/free CUDA memory or change model GPU-layer residency in the server.
fn vram_batch_ceiling(headroom_mib: u64) -> usize {
    match headroom_mib {
        8192.. => 768,
        6144..=8191 => 640,
        4096..=6143 => 512,
        2048..=4095 => 256,
        1024..=2047 => 128,
        512..=1023 => 32,
        _ => 8,
    }
}

/// Reads the minimum free memory across visible NVIDIA GPUs. nvidia-smi is
/// bounded to two seconds so a broken driver cannot stall Knowledge Sync.

/// Per-device NVIDIA telemetry. Returns None when nvidia-smi is unavailable.
pub(crate) fn query_gpu_telemetry() -> Option<Vec<serde_json::Value>> {
    let mut child = Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,utilization.gpu,memory.used,memory.total,memory.free",
            "--format=csv,noheader,nounits",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    let devices = output.lines().filter_map(|line| {
        let f = line.split(',').map(str::trim).collect::<Vec<_>>();
        if f.len() != 5 { return None; }
        let index = f[0].parse::<u32>().ok()?;
        let utilization = f[1].parse::<u64>().ok()?;
        let used = f[2].parse::<u64>().ok()?;
        let total = f[3].parse::<u64>().ok()?;
        let free = f[4].parse::<u64>().ok()?;
        if used > total || free > total { return None; }
        Some(serde_json::json!({"index":index,"utilization_percent":utilization,"memory_used_mib":used,"memory_total_mib":total,"memory_free_mib":free}))
    }).collect::<Vec<_>>();
    (!devices.is_empty()).then_some(devices)
}

pub(crate) fn query_free_vram_mib() -> Option<u64> {
    let mut child = Command::new("nvidia-smi")
        .args(["--query-gpu=memory.free", "--format=csv,noheader,nounits"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }

    let mut output = String::new();
    child.stdout.take()?.read_to_string(&mut output).ok()?;
    output
        .lines()
        .filter_map(|line| line.trim().parse::<u64>().ok())
        .min()
}

fn adapt_embedding_batch_size(current: usize, ceiling: usize, elapsed: Duration) -> usize {
    if current >= ceiling {
        return ceiling;
    }

    // Grow cautiously when the provider is responding quickly. A slow successful
    // request reduces the next batch to limit memory pressure and queueing latency.
    if elapsed <= Duration::from_secs(4) {
        current.saturating_add((current / 3).max(1)).min(ceiling)
    } else if elapsed >= Duration::from_secs(20) {
        (current.saturating_mul(3) / 4).max(1)
    } else {
        current
    }
}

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
    /// Vectors restored from durable embedding checkpoints, separate from prior Generation reuse.
    #[serde(default)]
    pub checkpoint_restored_embeddings: usize,
    #[serde(default)]
    pub cache_restore_elapsed_ms: u64,
    #[serde(default)]
    pub embedding_elapsed_ms: u64,
    #[serde(default)]
    pub artifact_write_elapsed_ms: u64,
    #[serde(default)]
    pub paused: bool,
}

pub async fn build_generation_embeddings(
    generation_dir: &Path,
    knowledge_root: &Path,
) -> Result<EmbeddingPipelineStats, String> {
    build_generation_embeddings_with_pause(generation_dir, knowledge_root, None).await
}

pub async fn build_generation_embeddings_with_pause(
    generation_dir: &Path,
    knowledge_root: &Path,
    sync_jobs: Option<crate::knowledge_sync_job::SyncJobManager>,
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
            checkpoint_restored_embeddings: 0,
            cache_restore_elapsed_ms: 0,
            embedding_elapsed_ms: 0,
            artifact_write_elapsed_ms: 0,
            paused: false,
        });
    };

    let api_key = std::env::var("CRAI_EMBEDDING_API_KEY").ok();
    // Bound each provider request. A timed-out batch remains uncommitted and is
    // safely retried; durable checkpoints from earlier batches remain reusable.
    let timeout_secs = std::env::var("CRAI_EMBEDDING_REQUEST_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (30..=3600).contains(value))
        .unwrap_or(DEFAULT_EMBEDDING_REQUEST_TIMEOUT_SECS);
    let provider = OpenAiCompatibleEmbeddingProvider::new(
        base_url,
        model_id.clone(),
        api_key,
        Duration::from_secs(timeout_secs),
    )?;

    let chunks_path = generation_dir.join("chunks.jsonl");
    let embedding_path = generation_dir.join("embeddings.jsonl");
    let checkpoint_dir = checkpoint_directory(knowledge_root, &model_id);
    let restore_started = Instant::now();
    eprintln!(
        "Knowledge embedding cache restore started: model={}, checkpoint_root={}",
        model_id,
        knowledge_root
            .join("State")
            .join("EmbeddingCheckpoints")
            .display()
    );

    // Checkpoint restoration performs blocking filesystem I/O over potentially
    // tens of thousands of small files. Keep it off Tokio's async worker so the
    // backend can continue serving health/status requests while restoration runs.
    let restore_root = knowledge_root.to_path_buf();
    let restore_generation = generation_dir.to_path_buf();
    let restore_model = model_id.clone();
    let (mut store, checkpoint_count, previous_count) =
        tokio::task::spawn_blocking(move || {
            let previous_started = Instant::now();
            let (mut previous, cache_source) = load_generation_or_previous_store(
                &restore_generation,
                &restore_root,
                &restore_model,
            )?;
            let previous_count = previous.len();
            eprintln!(
                "Knowledge embedding cache loaded: source={}, vectors={}, elapsed_secs={:.1}",
                cache_source,
                previous_count,
                previous_started.elapsed().as_secs_f64()
            );

            // Merge each checkpoint shard directly into the selected cache.
            // Holding two complete BTreeMap-backed stores at once can nearly
            // double peak memory for multi-million-vector corpora.
            let checkpoint_started = Instant::now();
            let count =
                load_checkpoint_store(&restore_root, &restore_model, &mut previous)?;
            eprintln!(
                "Knowledge embedding checkpoint cache merged: new_vectors={}, total_cached_vectors={}, elapsed_secs={:.1}",
                count,
                previous.len(),
                checkpoint_started.elapsed().as_secs_f64()
            );
            Ok::<_, String>((previous, count, previous_count))
        })
        .await
        .map_err(|error| format!("Embedding cache restore task failed: {error}"))??;
    let cache_restore_elapsed_ms = restore_started.elapsed().as_millis() as u64;
    eprintln!(
        "Knowledge embedding resume complete: model={}, previous_vectors={}, checkpoint_new_vectors={}, total_cached_vectors={}, load_elapsed_ms={}, checkpoint_dir={}",
        model_id,
        previous_count,
        checkpoint_count,
        store.len(),
        cache_restore_elapsed_ms,
        checkpoint_dir.display()
    );

    // Stream chunks instead of materializing the entire corpus. For a corpus
    // with hundreds of thousands of chunks this avoids retaining every chunk
    // body while the embedding vectors are also resident in memory.
    let file = tokio::fs::File::open(&chunks_path).await.map_err(|error| {
        format!(
            "Failed to open generation chunks {}: {error}",
            chunks_path.display()
        )
    })?;
    let reader = tokio::io::BufReader::new(file);
    let mut lines = reader.lines();
    let batch_ceiling = configured_embedding_batch_ceiling();
    let mut batch_limit = INITIAL_EMBEDDING_BATCH_SIZE.min(batch_ceiling);
    let mut batch = Vec::with_capacity(batch_ceiling);
    let max_batch_memory_bytes = configured_embedding_batch_memory_bytes();
    let mut batch_memory_bytes = 0usize;
    let mut seen_chunk_ids = HashSet::new();
    let mut total_chunks = 0usize;
    let mut reused_embeddings = 0usize;
    let mut generated_embeddings = 0usize;
    let mut line_number = 0usize;
    let mut batch_number = 0usize;
    let embedding_started = Instant::now();
    let embedding_job_timeout = configured_embedding_job_timeout();
    eprintln!(
        "Knowledge embedding started: generation={}, chunks_file={}, batch_size={}, reused_vectors={}",
        generation_dir.file_name().and_then(|name| name.to_str()).unwrap_or("unknown"),
        chunks_path.display(),
        batch_limit,
        store.len()
    );

    while let Some(line) = lines.next_line().await.map_err(|error| {
        format!(
            "Generation chunk read failed at line {}: {error}",
            line_number + 1
        )
    })? {
        line_number += 1;
        if embedding_started.elapsed() > embedding_job_timeout {
            return Err(format!("Embedding job exceeded {:?}; completed batch checkpoints are preserved for the next Sync", embedding_job_timeout));
        }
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
        if store.contains(&chunk.chunk_id) {
            reused_embeddings += 1;
            continue;
        }

        let chunk_bytes = chunk.content.len();
        if !batch.is_empty()
            && batch_memory_bytes.saturating_add(chunk_bytes) > max_batch_memory_bytes
        {
            batch_number += 1;
            let completed = embed_batch(&provider, &model_id, &mut batch, &mut store, &checkpoint_dir)
                .await
                .map_err(|error| format!("Embedding memory-bounded batch {batch_number} failed at source line {line_number}: {error}"))?;
            generated_embeddings += completed;
            batch.clear();
            batch_memory_bytes = 0;
            if sync_jobs
                .as_ref()
                .is_some_and(|jobs| jobs.pause_requested())
            {
                eprintln!("Knowledge embedding pause acknowledged at durable batch boundary: batches={}, generated_vectors={}", batch_number, generated_embeddings);
                return Ok(EmbeddingPipelineStats {
                    enabled: true,
                    model_id: Some(model_id.clone()),
                    total_chunks,
                    reused_embeddings,
                    generated_embeddings,
                    checkpoint_restored_embeddings: checkpoint_count,
                    cache_restore_elapsed_ms,
                    embedding_elapsed_ms: embedding_started.elapsed().as_millis() as u64,
                    artifact_write_elapsed_ms: 0,
                    paused: true,
                });
            }
        }
        batch_memory_bytes = batch_memory_bytes.saturating_add(chunk_bytes);
        batch.push(chunk);
        if batch.len() >= batch_limit {
            batch_number += 1;
            let completed_batch_size = batch.len();
            let batch_started = Instant::now();
            let first_chunk_id = batch
                .first()
                .map(|chunk| chunk.chunk_id.clone())
                .unwrap_or_else(|| "unknown".to_string());
            let completed = embed_batch(
                &provider,
                &model_id,
                &mut batch,
                &mut store,
                &checkpoint_dir,
            )
            .await
            .map_err(|error| format!(
                "Embedding batch {batch_number} failed at source line {line_number} (batch_size={completed_batch_size}, first_chunk_id={first_chunk_id}): {error}"
            ))?;
            let batch_elapsed = batch_started.elapsed();
            generated_embeddings += completed;
            let next_batch_limit =
                adapt_embedding_batch_size(batch_limit, batch_ceiling, batch_elapsed);
            if next_batch_limit != batch_limit {
                eprintln!(
                    "Knowledge embedding batch tuned: previous={}, next={}, ceiling={}, elapsed_ms={}",
                    batch_limit,
                    next_batch_limit,
                    batch_ceiling,
                    batch_elapsed.as_millis()
                );
                batch_limit = next_batch_limit;
            }
            if batch_number == 1 || batch_number.is_multiple_of(100) {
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
            batch_memory_bytes = 0;
            if sync_jobs
                .as_ref()
                .is_some_and(|jobs| jobs.pause_requested())
            {
                eprintln!("Knowledge embedding pause acknowledged at durable batch boundary: batches={}, generated_vectors={}", batch_number, generated_embeddings);
                return Ok(EmbeddingPipelineStats {
                    enabled: true,
                    model_id: Some(model_id.clone()),
                    total_chunks,
                    reused_embeddings,
                    generated_embeddings,
                    checkpoint_restored_embeddings: checkpoint_count,
                    cache_restore_elapsed_ms,
                    embedding_elapsed_ms: embedding_started.elapsed().as_millis() as u64,
                    artifact_write_elapsed_ms: 0,
                    paused: true,
                });
            }
        }
    }

    if !batch.is_empty() {
        batch_number += 1;
        let batch_size = batch.len();
        let first_chunk_id = batch
            .first()
            .map(|chunk| chunk.chunk_id.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let completed = embed_batch(
            &provider,
            &model_id,
            &mut batch,
            &mut store,
            &checkpoint_dir,
        )
        .await
        .map_err(|error| format!(
            "Final embedding batch {batch_number} failed at source line {line_number} (batch_size={batch_size}, first_chunk_id={first_chunk_id}): {error}"
        ))?;
        generated_embeddings += completed;
    }

    if sync_jobs
        .as_ref()
        .is_some_and(|jobs| jobs.pause_requested())
    {
        eprintln!(
            "Knowledge embedding pause acknowledged after final durable batch: batches={}, generated_vectors={}",
            batch_number, generated_embeddings
        );
        return Ok(EmbeddingPipelineStats {
            enabled: true,
            model_id: Some(model_id.clone()),
            total_chunks,
            reused_embeddings,
            generated_embeddings,
            checkpoint_restored_embeddings: checkpoint_count,
            cache_restore_elapsed_ms,
            embedding_elapsed_ms: embedding_started.elapsed().as_millis() as u64,
            artifact_write_elapsed_ms: 0,
            paused: true,
        });
    }

    eprintln!(
        "Knowledge embedding scan complete: batches={}, total_chunks={}, generated_vectors={}, reused_vectors={}, elapsed_secs={:.1}",
        batch_number,
        total_chunks,
        generated_embeddings,
        reused_embeddings,
        embedding_started.elapsed().as_secs_f64()
    );

    let embedding_elapsed_ms = embedding_started.elapsed().as_millis() as u64;

    // Previous generations and checkpoints can contain vectors for deleted
    // documents. The published artifact must contain only current chunk IDs.
    store.retain_chunk_ids(seen_chunk_ids.iter().map(String::as_str));

    let missing_ids = store.missing_ids(seen_chunk_ids.iter().map(String::as_str));
    if !missing_ids.is_empty() || store.len() != seen_chunk_ids.len() {
        return Err(format!(
            "Embedding ID coverage mismatch: chunks={}, embeddings={}, missing={}, first_missing={}",
            seen_chunk_ids.len(),
            store.len(),
            missing_ids.len(),
            missing_ids.first().map(String::as_str).unwrap_or("<none>")
        ));
    }

    let artifact_write_started = Instant::now();
    let output = embedding_path.clone();
    tokio::task::spawn_blocking(move || store.save(&output))
        .await
        .map_err(|error| format!("Embedding store save task failed: {error}"))??;
    let artifact_write_elapsed_ms = artifact_write_started.elapsed().as_millis() as u64;

    Ok(EmbeddingPipelineStats {
        enabled: true,
        model_id: Some(model_id),
        total_chunks,
        reused_embeddings,
        generated_embeddings,
        checkpoint_restored_embeddings: checkpoint_count,
        cache_restore_elapsed_ms,
        embedding_elapsed_ms,
        artifact_write_elapsed_ms,
        paused: false,
    })
}

/// Optional second embedding pass. It writes an isolated sidecar artifact and
/// model-scoped checkpoints; it never overwrites the primary retriever vectors.
pub async fn build_generation_secondary_embeddings(
    generation_dir: &Path,
    knowledge_root: &Path,
) -> Result<Option<EmbeddingPipelineStats>, String> {
    let base_url = std::env::var("CRAI_EMBEDDING_SECONDARY_URL").ok();
    let provider_model = std::env::var("CRAI_EMBEDDING_SECONDARY_MODEL").ok();
    let (Some(base_url), Some(provider_model)) = (base_url, provider_model) else {
        if std::env::var_os("CRAI_EMBEDDING_SECONDARY_URL").is_some()
            || std::env::var_os("CRAI_EMBEDDING_SECONDARY_MODEL").is_some()
        {
            return Err("Secondary embedding requires both CRAI_EMBEDDING_SECONDARY_URL and CRAI_EMBEDDING_SECONDARY_MODEL".into());
        }
        return Ok(None);
    };
    let model_id = format!("{}@{}", provider_model, base_url.trim_end_matches('/'));
    let api_key = std::env::var("CRAI_EMBEDDING_SECONDARY_API_KEY")
        .ok()
        .or_else(|| std::env::var("CRAI_EMBEDDING_API_KEY").ok());
    let timeout_secs = std::env::var("CRAI_EMBEDDING_REQUEST_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| (30..=3600).contains(value))
        .unwrap_or(DEFAULT_EMBEDDING_REQUEST_TIMEOUT_SECS);
    let provider = OpenAiCompatibleEmbeddingProvider::new(
        base_url,
        provider_model,
        api_key,
        Duration::from_secs(timeout_secs),
    )?;

    let output_path = generation_dir.join("embeddings.secondary.jsonl");
    let checkpoint_dir = checkpoint_directory(knowledge_root, &model_id);
    let mut store = if output_path.is_file() {
        load_secondary_store(&output_path, &model_id)?
    } else {
        let pointer = knowledge_root.join("State").join("active-generation.txt");
        let previous_path = if pointer.is_file() {
            let previous = fs::read_to_string(&pointer).map_err(|error| {
                format!("Secondary active generation pointer read failed: {error}")
            })?;
            let previous = previous.trim();
            if previous.is_empty()
                || previous.contains('/')
                || previous.contains('\\')
                || previous.contains("..")
            {
                return Err("Invalid active generation ID for secondary embedding reuse".into());
            }
            knowledge_root
                .join("Generations")
                .join(previous)
                .join("embeddings.secondary.jsonl")
        } else {
            PathBuf::new()
        };
        load_secondary_store(&previous_path, &model_id)?
    };
    let checkpoint_count = load_checkpoint_store(knowledge_root, &model_id, &mut store)?;

    let chunks_path = generation_dir.join("chunks.jsonl");
    let file = tokio::fs::File::open(&chunks_path)
        .await
        .map_err(|error| format!("Secondary chunks open failed: {error}"))?;
    let mut lines = tokio::io::BufReader::new(file).lines();
    let ceiling = configured_embedding_batch_ceiling();
    let mut batch_limit = INITIAL_EMBEDDING_BATCH_SIZE.min(ceiling);
    let mut batch = Vec::with_capacity(batch_limit);
    let max_batch_memory_bytes = configured_embedding_batch_memory_bytes();
    let mut batch_memory_bytes = 0usize;
    let mut seen = HashSet::new();
    let mut total = 0usize;
    let mut reused = 0usize;
    let mut generated = 0usize;
    let mut line_number = 0usize;
    let mut batch_number = 0usize;
    let started = Instant::now();
    let embedding_job_timeout = configured_embedding_job_timeout();

    while let Some(line) = lines.next_line().await.map_err(|error| {
        format!(
            "Secondary chunk read failed at line {}: {error}",
            line_number + 1
        )
    })? {
        line_number += 1;
        if started.elapsed() > embedding_job_timeout {
            return Err(format!("Secondary embedding job exceeded {:?}; completed batch checkpoints are preserved for the next Sync", embedding_job_timeout));
        }
        let Some(chunk) = parse_chunk_line(&line, line_number)? else {
            continue;
        };
        if !seen.insert(chunk.chunk_id.clone()) {
            return Err(format!(
                "Duplicate chunk ID in secondary generation at line {line_number}: {}",
                chunk.chunk_id
            ));
        }
        total += 1;
        if store.contains(&chunk.chunk_id) {
            reused += 1;
            continue;
        }
        let chunk_bytes = chunk.content.len();
        if !batch.is_empty()
            && batch_memory_bytes.saturating_add(chunk_bytes) > max_batch_memory_bytes
        {
            batch_number += 1;
            generated += embed_batch(
                &provider,
                &model_id,
                &mut batch,
                &mut store,
                &checkpoint_dir,
            )
            .await
            .map_err(|error| {
                format!("Secondary memory-bounded batch {batch_number} failed: {error}")
            })?;
            batch.clear();
            batch_memory_bytes = 0;
        }
        batch_memory_bytes = batch_memory_bytes.saturating_add(chunk_bytes);
        batch.push(chunk);
        if batch.len() >= batch_limit {
            batch_number += 1;
            let batch_started = Instant::now();
            generated += embed_batch(
                &provider,
                &model_id,
                &mut batch,
                &mut store,
                &checkpoint_dir,
            )
            .await
            .map_err(|error| format!("Secondary embedding batch {batch_number} failed: {error}"))?;
            batch_limit = adapt_embedding_batch_size(batch_limit, ceiling, batch_started.elapsed());
            batch.clear();
            batch_memory_bytes = 0;
        }
    }
    if !batch.is_empty() {
        batch_number += 1;
        generated += embed_batch(
            &provider,
            &model_id,
            &mut batch,
            &mut store,
            &checkpoint_dir,
        )
        .await
        .map_err(|error| {
            format!("Secondary final embedding batch {batch_number} failed: {error}")
        })?;
    }

    store.retain_chunk_ids(seen.iter().map(String::as_str));
    let missing = store.missing_ids(seen.iter().map(String::as_str));
    if !missing.is_empty() || store.len() != seen.len() {
        return Err(format!(
            "Secondary embedding coverage mismatch: chunks={}, vectors={}, missing={}",
            seen.len(),
            store.len(),
            missing.len()
        ));
    }
    let save_path = output_path.clone();
    tokio::task::spawn_blocking(move || store.save(&save_path))
        .await
        .map_err(|error| format!("Secondary embedding save task failed: {error}"))??;

    Ok(Some(EmbeddingPipelineStats {
        enabled: true,
        model_id: Some(model_id),
        total_chunks: total,
        reused_embeddings: reused,
        generated_embeddings: generated,
        checkpoint_restored_embeddings: checkpoint_count,
        cache_restore_elapsed_ms: 0,
        embedding_elapsed_ms: started.elapsed().as_millis() as u64,
        artifact_write_elapsed_ms: 0,
        paused: false,
    }))
}

async fn embed_with_retry(
    provider: &dyn EmbeddingProvider,
    texts: &[String],
) -> Result<Vec<Vec<f32>>, String> {
    let max_attempts = std::env::var("CRAI_EMBEDDING_MAX_ATTEMPTS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| (1..=20).contains(value))
        .unwrap_or(DEFAULT_EMBEDDING_MAX_ATTEMPTS);
    let mut attempt = 0u32;
    loop {
        match provider.embed(texts).await {
            Ok(vectors) => return Ok(vectors),
            Err(error) if !is_retryable_embedding_error(&error) => return Err(error),
            Err(error) => {
                attempt = attempt.saturating_add(1);
                if attempt >= max_attempts {
                    return Err(format!("Embedding request exhausted {max_attempts} attempts; batch remains uncommitted for the next Sync: {error}"));
                }
                let exponent = attempt.saturating_sub(1).min(6);
                let delay_seconds = (1u64 << exponent).min(60);
                eprintln!(
                    "Knowledge embedding request failed; retaining batch and retrying: attempt={}, retry_in_secs={}, error={}",
                    attempt, delay_seconds, error
                );
                tokio::time::sleep(Duration::from_secs(delay_seconds)).await;
            }
        }
    }
}

fn is_retryable_embedding_error(error: &str) -> bool {
    let Some((_, status_text)) = error.split_once("HTTP ") else {
        return true;
    };
    let Some(status) = status_text
        .get(..3)
        .and_then(|value| value.parse::<u16>().ok())
    else {
        return true;
    };
    status == 408 || status == 429 || status >= 500
}

async fn embed_batch(
    provider: &dyn EmbeddingProvider,
    model_id: &str,
    batch: &mut [ChunkInput],
    store: &mut EmbeddingStore,
    checkpoint_dir: &Path,
) -> Result<usize, String> {
    // The caller clears this batch immediately after a successful embed, and
    // aborts the pipeline on failure. Move each owned content buffer into the
    // provider request instead of cloning it into a second batch-sized buffer.
    let texts: Vec<String> = batch
        .iter_mut()
        .map(|chunk| std::mem::take(&mut chunk.content))
        .collect();
    let vectors = embed_with_retry(provider, &texts).await?;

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

    // Persist the recovery checkpoint before moving records into the live store.
    let record_count = records.len();
    save_checkpoint_batch(checkpoint_dir, model_id, &records, store.dimensions())?;
    store.upsert(records)?;
    Ok(record_count)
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

    match EmbeddingStore::load_on_demand(&previous_store, model_id) {
        Ok(store) => Ok(store),
        Err(error) if error.contains("Embedding model mismatch") => {
            eprintln!("Embedding cache model changed; rebuilding embeddings: {error}");
            EmbeddingStore::new(model_id)
        }
        Err(error) => Err(error),
    }
}

fn load_generation_or_previous_store(
    generation_dir: &Path,
    knowledge_root: &Path,
    model_id: &str,
) -> Result<(EmbeddingStore, &'static str), String> {
    let generation_embeddings = generation_dir.join("embeddings.jsonl");
    if generation_embeddings.is_file() {
        match EmbeddingStore::load_on_demand(&generation_embeddings, model_id) {
            Ok(store) => return Ok((store, "generation")),
            Err(error) => eprintln!(
                "Generation-local embedding artifact is not reusable; falling back to active Generation: {error}"
            ),
        }
    }
    Ok((load_previous_store(knowledge_root, model_id)?, "active"))
}

fn checkpoint_directory(knowledge_root: &Path, model_id: &str) -> PathBuf {
    let model_hash = hex::encode(Sha256::digest(model_id.as_bytes()));
    knowledge_root
        .join("State")
        .join("EmbeddingCheckpoints")
        .join(model_hash)
}

fn load_secondary_store(path: &Path, model_id: &str) -> Result<EmbeddingStore, String> {
    if !path.is_file() {
        return EmbeddingStore::new(model_id.to_string());
    }
    match EmbeddingStore::load_on_demand(path, model_id.to_string()) {
        Ok(store) => Ok(store),
        Err(error)
            if error.contains("Embedding model mismatch")
                || error.contains("Embedding dimension mismatch") =>
        {
            eprintln!(
                "Secondary embedding cache is incompatible with the configured model; rebuilding into a new isolated artifact: {error}"
            );
            EmbeddingStore::new(model_id.to_string())
        }
        Err(error) => Err(error),
    }
}

pub fn cleanup_embedding_checkpoints(knowledge_root: &Path, model_id: &str) -> Result<(), String> {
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
    knowledge_root: &Path,
    model_id: &str,
    store: &mut EmbeddingStore,
) -> Result<usize, String> {
    if store.model_id() != model_id {
        return Err(format!(
            "Checkpoint restore model mismatch: expected '{}', got '{}'",
            model_id,
            store.model_id()
        ));
    }
    let initial_count = store.len();
    let checkpoint_root = knowledge_root.join("State").join("EmbeddingCheckpoints");
    if !checkpoint_root.exists() {
        return Ok(0);
    }

    let current_checkpoint_dir = checkpoint_directory(knowledge_root, model_id);
    // Keep model-directory traversal deterministic. The directory list is small
    // (one entry per model identity), while sorting prevents filesystem iteration
    // order from changing which compatible checkpoint directory is applied last.
    let mut directories = fs::read_dir(&checkpoint_root)
        .map_err(|error| format!("Embedding checkpoint root read failed: {error}"))?
        .map(|entry| {
            let entry = entry
                .map_err(|error| format!("Embedding checkpoint entry read failed: {error}"))?;
            let is_directory = entry
                .file_type()
                .map_err(|error| format!("Embedding checkpoint entry type failed: {error}"))?
                .is_dir();
            Ok::<_, String>((entry.path(), is_directory))
        })
        .collect::<Result<Vec<_>, _>>()?;
    directories.sort_by(|left, right| left.0.cmp(&right.0));
    for (directory, is_directory) in directories {
        if !is_directory {
            continue;
        }

        let compatible_model_id = if directory == current_checkpoint_dir {
            None
        } else {
            let Some(candidate_model_id) = checkpoint_model_id(&directory)? else {
                continue;
            };

            // A directory is eligible for migration only when its name matches
            // the hash of the stored ID and both IDs resolve to byte-identical
            // model files. Matching vector dimensions alone is not sufficient.
            if checkpoint_directory(knowledge_root, &candidate_model_id) != directory
                || !model_files_match(model_id, &candidate_model_id)
            {
                continue;
            }
            Some(candidate_model_id)
        };

        // Count files in a lightweight first pass so progress remains useful.
        // The second pass retains only path metadata to restore shards in the
        // same deterministic order as the previous sorted implementation.
        let total_files = fs::read_dir(&directory)
            .map_err(|error| format!("Embedding checkpoint directory read failed: {error}"))?
            .try_fold(0usize, |count, entry| {
                let entry = entry
                    .map_err(|error| format!("Embedding checkpoint entry read failed: {error}"))?;
                let file_type = entry
                    .file_type()
                    .map_err(|error| format!("Embedding checkpoint entry type failed: {error}"))?;
                Ok::<_, String>(
                    if file_type.is_file()
                        && entry.path().extension().and_then(|value| value.to_str())
                            == Some("jsonl")
                    {
                        count + 1
                    } else {
                        count
                    },
                )
            })?;
        let directory_started = Instant::now();
        let mut processed_files = 0usize;
        let mut loaded_vectors = 0usize;
        let mut last_progress = Instant::now();
        eprintln!(
            "Knowledge embedding checkpoint directory started: directory={}, files={}",
            directory.display(),
            total_files
        );

        // Preserve the historical lexicographic shard-application order.
        // Only paths are retained, never the shard contents/vectors; this keeps
        // peak memory far below loading all checkpoint stores simultaneously.
        let mut shard_paths = fs::read_dir(&directory)
            .map_err(|error| format!("Embedding checkpoint directory read failed: {error}"))?
            .map(|entry| {
                let entry = entry
                    .map_err(|error| format!("Embedding checkpoint entry read failed: {error}"))?;
                let is_file = entry
                    .file_type()
                    .map_err(|error| format!("Embedding checkpoint entry type failed: {error}"))?
                    .is_file();
                Ok::<_, String>((entry.path(), is_file))
            })
            .collect::<Result<Vec<_>, _>>()?;
        shard_paths.retain(|(path, is_file)| {
            *is_file && path.extension().and_then(|value| value.to_str()) == Some("jsonl")
        });
        shard_paths.sort_by(|left, right| left.0.cmp(&right.0));
        for (path, _) in shard_paths {
            let batch = EmbeddingStore::load_with_model_alias(
                &path,
                model_id,
                compatible_model_id.as_deref(),
            )
            .map_err(|error| {
                format!(
                    "Embedding checkpoint {} is invalid: {error}",
                    path.display()
                )
            })?;
            let batch_vectors = batch.len();
            store.upsert(batch.into_records()?)?;
            processed_files += 1;
            loaded_vectors += batch_vectors;

            if processed_files == 1
                || processed_files.is_multiple_of(1000)
                || last_progress.elapsed() >= Duration::from_secs(10)
            {
                eprintln!(
                    "Knowledge embedding checkpoint progress: directory={}, files={}/{}, loaded_vectors={}, elapsed_secs={:.1}",
                    directory.display(),
                    processed_files,
                    total_files,
                    loaded_vectors,
                    directory_started.elapsed().as_secs_f64()
                );
                last_progress = Instant::now();
            }
        }

        eprintln!(
            "Knowledge embedding checkpoint directory complete: directory={}, files={}, loaded_vectors={}, elapsed_secs={:.1}",
            directory.display(),
            processed_files,
            loaded_vectors,
            directory_started.elapsed().as_secs_f64()
        );
    }

    Ok(store.len().saturating_sub(initial_count))
}

fn checkpoint_model_id(checkpoint_dir: &Path) -> Result<Option<String>, String> {
    let paths = fs::read_dir(checkpoint_dir)
        .map_err(|error| format!("Embedding checkpoint directory read failed: {error}"))?;

    // Every shard in a model-scoped checkpoint directory must carry the same
    // model identity. The first non-empty record is enough to identify it;
    // full shard validation still occurs when the store is restored.
    for entry in paths {
        let entry =
            entry.map_err(|error| format!("Embedding checkpoint entry read failed: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("Embedding checkpoint entry type failed: {error}"))?;
        let path = entry.path();
        if !file_type.is_file()
            || path.extension().and_then(|value| value.to_str()) != Some("jsonl")
        {
            continue;
        }

        let file = fs::File::open(&path)
            .map_err(|error| format!("Embedding checkpoint open failed: {error}"))?;
        for line in std::io::BufReader::new(file).lines() {
            let line =
                line.map_err(|error| format!("Embedding checkpoint read failed: {error}"))?;
            if line.trim().is_empty() {
                continue;
            }
            let record: EmbeddingRecord = serde_json::from_str(&line)
                .map_err(|error| format!("Invalid embedding checkpoint record: {error}"))?;
            return Ok(Some(record.model_id));
        }
    }

    Ok(None)
}

fn model_files_match(current_model_id: &str, stored_model_id: &str) -> bool {
    if current_model_id == stored_model_id {
        return true;
    }

    let current_path = Path::new(current_model_id);
    let stored_path = Path::new(stored_model_id);
    if !current_path.is_file() || !stored_path.is_file() {
        return false;
    }

    match (file_sha256(current_path), file_sha256(stored_path)) {
        (Ok(current_hash), Ok(stored_hash)) => current_hash == stored_hash,
        _ => false,
    }
}

fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|error| format!("Model file open failed for {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];

    loop {
        let read = file.read(&mut buffer).map_err(|error| {
            format!(
                "Model file hash read failed for {}: {error}",
                path.display()
            )
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }

    Ok(hex::encode(hasher.finalize()))
}

fn save_checkpoint_batch(
    checkpoint_dir: &Path,
    model_id: &str,
    records: &[EmbeddingRecord],
    existing_dimensions: Option<usize>,
) -> Result<(), String> {
    if records.is_empty() {
        return Ok(());
    }

    // A checkpoint shard is identified by its chunk set, not by provider
    // response order. Canonicalize IDs so replaying the same batch in a
    // different order replaces the same durable shard instead of duplicating it.
    let mut chunk_ids = records
        .iter()
        .map(|record| record.chunk_id.as_str())
        .collect::<Vec<_>>();
    chunk_ids.sort_unstable();
    let mut hasher = Sha256::new();
    for chunk_id in chunk_ids {
        hasher.update(chunk_id.as_bytes());
        hasher.update([0]);
    }
    let checkpoint_path = checkpoint_dir.join(format!("{}.jsonl", hex::encode(hasher.finalize())));

    // Serialize borrowed records directly. This avoids cloning every embedding
    // vector just to build a temporary checkpoint store.
    EmbeddingStore::save_records(&checkpoint_path, model_id, records, existing_dimensions)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secondary_embedding_store_rebuilds_on_model_identity_change() {
        let root = std::env::temp_dir().join(format!(
            "crai-secondary-model-mismatch-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("embeddings.secondary.jsonl");
        let mut old = EmbeddingStore::new("old-model@http://old").unwrap();
        old.upsert([EmbeddingRecord {
            chunk_id: "chunk-a".into(),
            model_id: "old-model@http://old".into(),
            dimensions: 2,
            embedding: vec![0.1, 0.2],
        }])
        .unwrap();
        old.save(&path).unwrap();

        let rebuilt = load_secondary_store(&path, "new-model@http://new").unwrap();
        assert!(rebuilt.is_empty());
        assert_eq!(rebuilt.model_id(), "new-model@http://new");
        assert!(
            path.is_file(),
            "the old artifact must remain untouched until a new pass succeeds"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn adaptive_batch_size_grows_and_shrinks_with_provider_latency() {
        assert_eq!(
            adapt_embedding_batch_size(128, 512, Duration::from_secs(1)),
            170
        );
        assert_eq!(
            adapt_embedding_batch_size(128, 512, Duration::from_secs(25)),
            96
        );
        assert_eq!(
            adapt_embedding_batch_size(500, 512, Duration::from_secs(1)),
            512
        );
        assert_eq!(
            adapt_embedding_batch_size(128, 128, Duration::from_secs(1)),
            128
        );
    }

    #[test]
    fn parses_chunk_lines_and_skips_blank_lines() {
        assert!(parse_chunk_line("  ", 1).unwrap().is_none());
        let chunk = parse_chunk_line(r#"{"chunk_id":"a","content":"alpha"}"#, 2)
            .unwrap()
            .unwrap();
        assert_eq!(chunk.chunk_id, "a");
        assert_eq!(chunk.content, "alpha");
    }

    #[test]
    fn published_generation_embeddings_are_preferred_over_active_generation() {
        let root = std::env::temp_dir().join(format!(
            "crai-generation-embedding-reuse-{}",
            uuid::Uuid::new_v4()
        ));
        let knowledge_root = root.join("Knowledge");
        let generation_dir = knowledge_root.join("Generations").join("generation-new");
        let active_dir = knowledge_root.join("Generations").join("generation-active");
        fs::create_dir_all(&generation_dir).unwrap();
        fs::create_dir_all(&active_dir).unwrap();
        fs::create_dir_all(knowledge_root.join("State")).unwrap();

        let mut active = EmbeddingStore::new("test-model").unwrap();
        active
            .upsert([EmbeddingRecord {
                chunk_id: "old-chunk".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.1, 0.2],
            }])
            .unwrap();
        active.save(&active_dir.join("embeddings.jsonl")).unwrap();
        fs::write(
            knowledge_root.join("State").join("active-generation.txt"),
            "generation-active",
        )
        .unwrap();

        let mut published = EmbeddingStore::new("test-model").unwrap();
        published
            .upsert([EmbeddingRecord {
                chunk_id: "new-chunk".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.8, 0.9],
            }])
            .unwrap();
        published
            .save(&generation_dir.join("embeddings.jsonl"))
            .unwrap();

        let (reused, source) =
            load_generation_or_previous_store(&generation_dir, &knowledge_root, "test-model")
                .unwrap();
        assert_eq!(source, "generation");
        assert_eq!(reused.len(), 1);
        // Generation stores are loaded on demand; membership checks must not
        // materialize vectors into the in-memory record map.
        assert!(reused.contains("new-chunk"));
        assert!(!reused.contains("old-chunk"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ram_batch_budget_respects_reserve_and_configured_ceiling() {
        assert_eq!(ram_batch_budget_mib(65_536, 4_096, 64), 64);
        assert_eq!(ram_batch_budget_mib(8_192, 4_096, 256), 256);
        assert_eq!(ram_batch_budget_mib(5_120, 4_096, 256), 64);
        assert_eq!(ram_batch_budget_mib(2_048, 4_096, 256), 32);
    }

    #[test]
    fn gpu_vram_governor_reduces_batch_size_as_free_memory_falls() {
        assert_eq!(vram_batch_ceiling(10_240), 768);
        assert_eq!(vram_batch_ceiling(7_000), 640);
        assert_eq!(vram_batch_ceiling(5_000), 512);
        assert_eq!(vram_batch_ceiling(3_000), 256);
        assert_eq!(vram_batch_ceiling(1_500), 128);
        assert_eq!(vram_batch_ceiling(700), 32);
        assert_eq!(vram_batch_ceiling(100), 8);
    }

    #[test]
    fn embedding_retry_policy_retries_transient_failures_only() {
        assert!(is_retryable_embedding_error(
            "Embedding request failed: connection reset"
        ));
        assert!(is_retryable_embedding_error(
            "Embedding server returned HTTP 408: timeout"
        ));
        assert!(is_retryable_embedding_error(
            "Embedding server returned HTTP 429: busy"
        ));
        assert!(is_retryable_embedding_error(
            "Embedding server returned HTTP 503: unavailable"
        ));
        assert!(!is_retryable_embedding_error(
            "Embedding server returned HTTP 400: invalid input"
        ));
        assert!(!is_retryable_embedding_error(
            "Embedding server returned HTTP 401: unauthorized"
        ));
    }

    #[test]
    fn embedding_checkpoints_survive_reload_and_resume_by_chunk_id() {
        let root = std::env::temp_dir().join(format!(
            "crai-embedding-checkpoints-{}",
            uuid::Uuid::new_v4()
        ));
        let knowledge_root = root.join("Knowledge");
        let checkpoint_dir = checkpoint_directory(&knowledge_root, "test-model");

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
        save_checkpoint_batch(&checkpoint_dir, "test-model", &first_batch, None).unwrap();

        let second_batch = vec![EmbeddingRecord {
            chunk_id: "chunk-c".into(),
            model_id: "test-model".into(),
            dimensions: 2,
            embedding: vec![0.5, 0.6],
        }];
        save_checkpoint_batch(&checkpoint_dir, "test-model", &second_batch, Some(2)).unwrap();

        let mut resumed = EmbeddingStore::new("test-model").unwrap();
        let restored = load_checkpoint_store(&knowledge_root, "test-model", &mut resumed).unwrap();
        assert_eq!(restored, 3);
        assert_eq!(resumed.len(), 3);
        assert!(resumed
            .missing_ids(["chunk-a", "chunk-b", "chunk-c"])
            .is_empty());
        assert_eq!(resumed.get("chunk-a").unwrap().embedding, vec![0.1, 0.2]);
        assert_eq!(resumed.get("chunk-c").unwrap().embedding, vec![0.5, 0.6]);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replaying_checkpoint_batch_in_different_order_is_idempotent() {
        let root = std::env::temp_dir().join(format!(
            "crai-embedding-checkpoint-idempotent-{}",
            uuid::Uuid::new_v4()
        ));
        let checkpoint_dir = checkpoint_directory(&root, "test-model");
        let first = vec![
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
        let reordered = vec![first[1].clone(), first[0].clone()];
        save_checkpoint_batch(&checkpoint_dir, "test-model", &first, None).unwrap();
        let original_files = fs::read_dir(&checkpoint_dir).unwrap().count();
        save_checkpoint_batch(&checkpoint_dir, "test-model", &reordered, None).unwrap();
        assert_eq!(
            fs::read_dir(&checkpoint_dir).unwrap().count(),
            original_files
        );
        let mut restored = EmbeddingStore::new("test-model").unwrap();
        assert_eq!(
            load_checkpoint_store(&root, "test-model", &mut restored).unwrap(),
            2
        );
        assert_eq!(restored.get("chunk-a").unwrap().embedding, vec![0.1, 0.2]);
        assert_eq!(restored.get("chunk-b").unwrap().embedding, vec![0.3, 0.4]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checkpoint_shard_restore_uses_deterministic_path_order_for_overlapping_ids() {
        let root = std::env::temp_dir().join(format!(
            "crai-embedding-checkpoint-order-{}",
            uuid::Uuid::new_v4()
        ));
        let knowledge_root = root.join("Knowledge");
        let checkpoint_dir = checkpoint_directory(&knowledge_root, "test-model");

        let first_batch = vec![
            EmbeddingRecord {
                chunk_id: "shared-chunk".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.1, 0.2],
            },
            EmbeddingRecord {
                chunk_id: "first-only".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.3, 0.4],
            },
        ];
        let second_batch = vec![
            EmbeddingRecord {
                chunk_id: "shared-chunk".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.8, 0.9],
            },
            EmbeddingRecord {
                chunk_id: "second-only".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.5, 0.6],
            },
        ];
        save_checkpoint_batch(&checkpoint_dir, "test-model", &first_batch, None).unwrap();
        save_checkpoint_batch(&checkpoint_dir, "test-model", &second_batch, Some(2)).unwrap();

        let batch_hash = |records: &[EmbeddingRecord]| {
            let mut hasher = Sha256::new();
            for record in records {
                hasher.update(record.chunk_id.as_bytes());
                hasher.update([0]);
            }
            hex::encode(hasher.finalize())
        };
        let first_hash = batch_hash(&first_batch);
        let second_hash = batch_hash(&second_batch);
        let expected_shared = if first_hash < second_hash {
            vec![0.8, 0.9]
        } else {
            vec![0.1, 0.2]
        };

        let mut resumed = EmbeddingStore::new("test-model").unwrap();
        load_checkpoint_store(&knowledge_root, "test-model", &mut resumed).unwrap();
        assert_eq!(
            resumed.get("shared-chunk").unwrap().embedding,
            expected_shared
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checkpoint_vectors_resume_after_model_path_migration() {
        let root = std::env::temp_dir().join(format!(
            "crai-embedding-path-migration-{}",
            uuid::Uuid::new_v4()
        ));
        let models = root.join("models");
        let knowledge_root = root.join("knowledge");
        fs::create_dir_all(&models).unwrap();

        let old_model = models.join("old-model.gguf");
        let new_model = models.join("new-model.gguf");
        fs::write(&old_model, b"identical model fixture").unwrap();
        fs::write(&new_model, b"identical model fixture").unwrap();

        let old_model_id = old_model.to_string_lossy().into_owned();
        let new_model_id = new_model.to_string_lossy().into_owned();
        let old_checkpoint_dir = checkpoint_directory(&knowledge_root, &old_model_id);
        let records = vec![EmbeddingRecord {
            chunk_id: "preserved-chunk".into(),
            model_id: old_model_id.clone(),
            dimensions: 2,
            embedding: vec![0.25, 0.75],
        }];
        save_checkpoint_batch(&old_checkpoint_dir, &old_model_id, &records, None).unwrap();

        let mut resumed = EmbeddingStore::new(new_model_id.clone()).unwrap();
        let restored = load_checkpoint_store(&knowledge_root, &new_model_id, &mut resumed).unwrap();
        assert_eq!(restored, 1);
        assert_eq!(resumed.len(), 1);
        let record = resumed.get("preserved-chunk").unwrap();
        assert_eq!(record.model_id, new_model_id);
        assert_eq!(record.embedding, vec![0.25, 0.75]);
        assert!(old_checkpoint_dir.exists());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_empty_chunk_fields() {
        assert!(parse_chunk_line(r#"{"chunk_id":"a","content":" "}"#, 1,).is_err());
    }
}
