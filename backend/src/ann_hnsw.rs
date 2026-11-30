use crate::ann_artifact::{
    publish_staged_directory, AnnArtifactExpectation, AnnArtifactManifest,
    ANN_ARTIFACT_SCHEMA_VERSION, ANN_BACKEND_HNSW,
};
use crate::embedding::EmbeddingRecord;
use hnsw_rs::api::AnnT;
use hnsw_rs::prelude::{DistCosine, Hnsw, HnswIo};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const HNSW_M: usize = 16;
const HNSW_EF_CONSTRUCTION: usize = 200;
const HNSW_MAX_LAYER: usize = 16;
const HNSW_EF_SEARCH: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnBuildReport {
    pub artifact_path: String,
    pub generation_id: String,
    pub embedding_model_id: String,
    pub dimensions: usize,
    pub vector_count: usize,
    pub source_embedding_sha256: String,
    pub build_duration_ms: u128,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnSearchHit {
    pub chunk_id: String,
    pub distance: f32,
}

#[derive(Debug, Clone)]
struct SourceVector {
    chunk_id: String,
    embedding: Vec<f32>,
}

/// Builds a separate immutable HNSW artifact. The source embeddings JSONL is
/// opened read-only and is never rewritten or moved.
pub fn build_artifact(
    embeddings_path: &Path,
    artifact_root: &Path,
    generation_id: &str,
    embedding_model_id: &str,
) -> Result<AnnBuildReport, String> {
    if generation_id.trim().is_empty() || embedding_model_id.trim().is_empty() {
        return Err("Generation ID and embedding model ID are required".into());
    }
    let started = Instant::now();
    // Pass one validates the complete source and computes its immutable fingerprint.
    let (vector_count, dimensions, source_hash) =
        inspect_source(embeddings_path, embedding_model_id)?;
    if vector_count == 0 {
        return Err("Cannot build HNSW from an empty embedding source".into());
    }
    if vector_count > u32::MAX as usize {
        return Err("HNSW point ID capacity exceeded".into());
    }
    let vector_payload_bytes = check_hnsw_build_vector_budget(vector_count, dimensions)?;
    eprintln!(
        "HNSW build preflight: vectors={vector_count}, dimensions={dimensions}, raw_vector_payload_lower_bound_bytes={vector_payload_bytes}; graph overhead is additional"
    );

    fs::create_dir_all(artifact_root)
        .map_err(|error| format!("ANN artifact root creation failed: {error}"))?;
    recover_stale_ann_staging(
        artifact_root,
        std::time::Duration::from_secs(7 * 24 * 60 * 60),
    )?;
    let artifact_name = format!("{}-{}", safe_component(generation_id), uuid::Uuid::new_v4());
    let staging = artifact_root.join(format!(".staging-{artifact_name}"));
    let destination = artifact_root.join(artifact_name);
    fs::create_dir(&staging)
        .map_err(|error| format!("ANN staging directory creation failed: {error}"))?;

    let result = (|| {
        let hnsw = Hnsw::new(
            HNSW_M,
            vector_count,
            HNSW_MAX_LAYER,
            HNSW_EF_CONSTRUCTION,
            DistCosine {},
        );
        // Pass two inserts one embedding at a time. The 45GB JSONL is never
        // materialized as Vec<SourceVector>; only HNSW's build graph is resident.
        let (chunk_ids_sha256, chunk_id_offsets_sha256, streamed_count, streamed_hash) =
            stream_vectors_into_hnsw(
                embeddings_path,
                embedding_model_id,
                dimensions,
                &staging,
                |embedding, point_id| {
                    hnsw.insert((embedding, point_id));
                    Ok(())
                },
            )?;
        if streamed_count != vector_count || streamed_hash != source_hash {
            return Err(format!("Embedding source changed during HNSW build: inspected {vector_count} records, streamed {streamed_count}"));
        }
        hnsw.file_dump(&staging, "index")
            .map_err(|error| format!("HNSW graph/data dump failed: {error}"))?;

        let graph_path = staging.join("index.hnsw.graph");
        let data_path = staging.join("index.hnsw.data");
        let graph_hash = sha256_file(&graph_path)?;
        let data_hash = sha256_file(&data_path)?;
        let mut parameters = BTreeMap::new();
        parameters.insert("chunk_ids_sha256".into(), chunk_ids_sha256);
        parameters.insert("chunk_id_offsets_sha256".into(), chunk_id_offsets_sha256);
        parameters.insert("hnsw_rs".into(), "0.3.5".into());
        parameters.insert("distance".into(), "cosine".into());
        parameters.insert("m".into(), HNSW_M.to_string());
        parameters.insert("ef_construction".into(), HNSW_EF_CONSTRUCTION.to_string());
        parameters.insert("max_layer".into(), HNSW_MAX_LAYER.to_string());
        parameters.insert(
            "point_id_mapping".into(),
            "embedding_source_order_v1".into(),
        );
        let manifest = AnnArtifactManifest {
            schema_version: ANN_ARTIFACT_SCHEMA_VERSION,
            backend: ANN_BACKEND_HNSW.into(),
            generation_id: generation_id.into(),
            embedding_model_id: embedding_model_id.into(),
            dimensions,
            vector_count,
            source_embedding_sha256: source_hash.clone(),
            graph_sha256: graph_hash,
            data_sha256: data_hash,
            parameters,
        };
        let expected = AnnArtifactExpectation {
            backend: ANN_BACKEND_HNSW,
            generation_id,
            embedding_model_id,
            dimensions,
            vector_count,
            source_embedding_sha256: &source_hash,
        };
        manifest.validate(&expected)?;
        manifest.verify_payloads(&graph_path, &data_path)?;
        manifest.write_new_atomic(&staging.join("manifest.json"))?;
        publish_staged_directory(&staging, &destination)?;
        Ok::<(), String>(())
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result?;
    Ok(AnnBuildReport {
        artifact_path: destination.to_string_lossy().into_owned(),
        generation_id: generation_id.into(),
        embedding_model_id: embedding_model_id.into(),
        dimensions,
        vector_count,
        source_embedding_sha256: source_hash,
        build_duration_ms: started.elapsed().as_millis(),
    })
}

/// Optional preflight guard for the raw f32 vector payload that HNSW construction
/// must hold while building. This is a lower bound only; graph overhead is extra.
/// Set CRAI_MAX_HNSW_BUILD_VECTOR_BYTES to a positive byte limit to reject larger
/// builds before allocating the HNSW graph. Zero/unset means no configured cap.
fn check_hnsw_build_vector_budget(vector_count: usize, dimensions: usize) -> Result<u64, String> {
    let bytes = (vector_count as u128)
        .checked_mul(dimensions as u128)
        .and_then(|count| count.checked_mul(std::mem::size_of::<f32>() as u128))
        .ok_or("HNSW raw vector payload estimate overflow")?;
    let bytes = u64::try_from(bytes).map_err(|_| "HNSW raw vector payload exceeds u64")?;
    let configured = std::env::var("CRAI_MAX_HNSW_BUILD_VECTOR_BYTES")
        .ok()
        .map(|value| {
            value
                .trim()
                .parse::<u64>()
                .map_err(|error| format!("CRAI_MAX_HNSW_BUILD_VECTOR_BYTES is invalid: {error}"))
        })
        .transpose()?
        .unwrap_or(0);
    if configured > 0 && bytes > configured {
        return Err(format!(
            "HNSW build rejected by CRAI_MAX_HNSW_BUILD_VECTOR_BYTES: raw vector payload lower bound {bytes} exceeds configured limit {configured}; graph overhead is additional"
        ));
    }
    Ok(bytes)
}

/// Sequentially streams the source JSONL, writing the point-to-Chunk mapping
/// in exactly the same point order as HNSW insertion.
fn stream_vectors_into_hnsw<F>(
    embeddings_path: &Path,
    embedding_model_id: &str,
    dimensions: usize,
    staging: &Path,
    mut insert: F,
) -> Result<(String, String, usize, String), String>
where
    F: FnMut(&Vec<f32>, usize) -> Result<(), String>,
{
    let file = File::open(embeddings_path)
        .map_err(|error| format!("ANN embedding source open failed: {error}"))?;
    let mut reader = BufReader::new(file);
    let ids_path = staging.join("chunk_ids.jsonl");
    let offsets_path = staging.join("chunk_id_offsets.bin");
    let mut ids = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ids_path)
        .map_err(|error| format!("ANN Chunk ID mapping create failed: {error}"))?;
    let mut offsets = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&offsets_path)
        .map_err(|error| format!("ANN Chunk ID offsets create failed: {error}"))?;
    let mut line = String::new();
    let mut point_id = 0usize;
    let mut hasher = Sha256::new();
    loop {
        line.clear();
        if reader
            .read_line(&mut line)
            .map_err(|e| format!("ANN embedding source read failed: {e}"))?
            == 0
        {
            break;
        }
        hasher.update(line.as_bytes());
        if line.trim().is_empty() {
            continue;
        }
        let record: EmbeddingRecord = serde_json::from_str(&line)
            .map_err(|e| format!("ANN embedding record {} invalid: {e}", point_id + 1))?;
        if record.model_id != embedding_model_id
            || record.dimensions != dimensions
            || record.embedding.len() != dimensions
            || !record.embedding.iter().all(|value| value.is_finite())
        {
            return Err(format!(
                "ANN embedding record {} failed model/dimension/value validation",
                point_id + 1
            ));
        }
        let offset = ids
            .stream_position()
            .map_err(|e| format!("ANN ID map position failed: {e}"))?;
        offsets
            .write_all(&offset.to_le_bytes())
            .map_err(|e| format!("ANN offset write failed: {e}"))?;
        serde_json::to_writer(&mut ids, &record.chunk_id.trim())
            .map_err(|e| format!("ANN ID serialization failed: {e}"))?;
        ids.write_all(b"\n")
            .map_err(|e| format!("ANN ID newline write failed: {e}"))?;
        insert(&record.embedding, point_id)?;
        point_id += 1;
    }
    if point_id == 0 {
        return Err("ANN embedding source is empty".into());
    }
    ids.sync_all()
        .map_err(|e| format!("ANN ID mapping sync failed: {e}"))?;
    offsets
        .sync_all()
        .map_err(|e| format!("ANN ID offsets sync failed: {e}"))?;
    Ok((
        sha256_file(&ids_path)?,
        sha256_file(&offsets_path)?,
        point_id,
        hex::encode(hasher.finalize()),
    ))
}

/// Extends a validated immutable HNSW artifact with only the newly added
/// embedding records. The active artifact is never modified; the updated graph
/// and point-to-Chunk mapping are published as a new immutable generation.
pub fn build_incremental_artifact(
    base_artifact: &Path,
    current_embeddings_path: &Path,
    delta_embeddings_path: &Path,
    artifact_root: &Path,
    generation_id: &str,
    embedding_model_id: &str,
) -> Result<AnnBuildReport, String> {
    if generation_id.trim().is_empty() || embedding_model_id.trim().is_empty() {
        return Err("Generation ID and embedding model ID are required".into());
    }
    let started = Instant::now();
    let base_count = validate_artifact(
        base_artifact,
        &read_manifest(base_artifact)?.generation_id,
        embedding_model_id,
    )?;
    let base_manifest = read_manifest(base_artifact)?;
    if base_manifest.embedding_model_id != embedding_model_id {
        return Err("Incremental HNSW base model does not match the requested model".into());
    }
    let (delta_count, delta_dimensions, delta_hash) =
        inspect_source(delta_embeddings_path, embedding_model_id)?;
    if delta_count == 0 {
        return Err("Incremental HNSW update contains no new vectors".into());
    }
    if delta_dimensions != base_manifest.dimensions {
        return Err("Incremental HNSW delta dimensions do not match the base graph".into());
    }
    let (prefix_hash, suffix_hash, current_count, current_dimensions, current_hash) =
        inspect_source_prefix_suffix(current_embeddings_path, embedding_model_id, base_count)?;
    if prefix_hash != base_manifest.source_embedding_sha256 {
        return Err("Incremental HNSW update rejected: current source does not preserve the base embedding prefix".into());
    }
    if suffix_hash != delta_hash {
        return Err("Incremental HNSW update rejected: delta embeddings do not exactly match the current source suffix".into());
    }
    if current_count
        != base_count
            .checked_add(delta_count)
            .ok_or("Incremental HNSW vector count overflow")?
        || current_dimensions != base_manifest.dimensions
    {
        return Err(
            "Incremental HNSW current source count/dimensions do not match base plus delta".into(),
        );
    }
    let _ = check_hnsw_build_vector_budget(delta_count, delta_dimensions)?;
    fs::create_dir_all(artifact_root)
        .map_err(|error| format!("ANN artifact root creation failed: {error}"))?;
    recover_stale_ann_staging(
        artifact_root,
        std::time::Duration::from_secs(7 * 24 * 60 * 60),
    )?;
    let artifact_name = format!("{}-{}", safe_component(generation_id), uuid::Uuid::new_v4());
    let staging = artifact_root.join(format!(".staging-{artifact_name}"));
    let destination = artifact_root.join(artifact_name);
    fs::create_dir(&staging)
        .map_err(|error| format!("ANN staging directory creation failed: {error}"))?;

    let result = (|| {
        fs::copy(
            base_artifact.join("chunk_ids.jsonl"),
            staging.join("chunk_ids.jsonl"),
        )
        .map_err(|error| format!("Copy base Chunk ID mapping failed: {error}"))?;
        fs::copy(
            base_artifact.join("chunk_id_offsets.bin"),
            staging.join("chunk_id_offsets.bin"),
        )
        .map_err(|error| format!("Copy base Chunk ID offsets failed: {error}"))?;

        let mut io_owner = HnswIo::new(base_artifact, "index");
        let hnsw = io_owner
            .load_hnsw::<f32, DistCosine>()
            .map_err(|error| format!("Incremental HNSW base reload failed: {error}"))?;
        if hnsw.get_nb_point() != base_count {
            return Err("Incremental HNSW base graph point count changed after validation".into());
        }
        let (streamed_delta, streamed_hash) = append_delta_vectors(
            delta_embeddings_path,
            embedding_model_id,
            delta_dimensions,
            base_count,
            &staging,
            |embedding, point_id| {
                hnsw.insert((embedding, point_id));
                Ok(())
            },
        )?;
        if streamed_delta != delta_count || streamed_hash != delta_hash {
            return Err(
                "Incremental HNSW delta source changed while the graph was being updated".into(),
            );
        }
        if hnsw.get_nb_point() != current_count {
            return Err(format!(
                "Incremental HNSW graph point count mismatch: expected {current_count}, got {}",
                hnsw.get_nb_point()
            ));
        }
        hnsw.file_dump(&staging, "index")
            .map_err(|error| format!("Incremental HNSW graph/data dump failed: {error}"))?;
        drop(hnsw);
        drop(io_owner);

        let graph_path = staging.join("index.hnsw.graph");
        let data_path = staging.join("index.hnsw.data");
        let ids_path = staging.join("chunk_ids.jsonl");
        let offsets_path = staging.join("chunk_id_offsets.bin");
        let mut parameters = base_manifest.parameters.clone();
        parameters.insert("chunk_ids_sha256".into(), sha256_file(&ids_path)?);
        parameters.insert(
            "chunk_id_offsets_sha256".into(),
            sha256_file(&offsets_path)?,
        );
        parameters.insert(
            "incremental_parent_generation".into(),
            base_manifest.generation_id.clone(),
        );
        parameters.insert("incremental_delta_sha256".into(), delta_hash.clone());
        parameters.insert(
            "incremental_delta_vector_count".into(),
            delta_count.to_string(),
        );
        let manifest = AnnArtifactManifest {
            schema_version: ANN_ARTIFACT_SCHEMA_VERSION,
            backend: ANN_BACKEND_HNSW.into(),
            generation_id: generation_id.into(),
            embedding_model_id: embedding_model_id.into(),
            dimensions: current_dimensions,
            vector_count: current_count,
            source_embedding_sha256: current_hash.clone(),
            graph_sha256: sha256_file(&graph_path)?,
            data_sha256: sha256_file(&data_path)?,
            parameters,
        };
        let expected = AnnArtifactExpectation {
            backend: ANN_BACKEND_HNSW,
            generation_id,
            embedding_model_id,
            dimensions: current_dimensions,
            vector_count: current_count,
            source_embedding_sha256: &current_hash,
        };
        manifest.validate(&expected)?;
        manifest.verify_payloads(&graph_path, &data_path)?;
        validate_chunk_id_offsets(&offsets_path, current_count)?;
        manifest.write_new_atomic(&staging.join("manifest.json"))?;
        publish_staged_directory(&staging, &destination)?;
        Ok::<(), String>(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    result?;
    Ok(AnnBuildReport {
        artifact_path: destination.to_string_lossy().into_owned(),
        generation_id: generation_id.into(),
        embedding_model_id: embedding_model_id.into(),
        dimensions: current_dimensions,
        vector_count: current_count,
        source_embedding_sha256: current_hash,
        build_duration_ms: started.elapsed().as_millis(),
    })
}

fn read_manifest(artifact: &Path) -> Result<AnnArtifactManifest, String> {
    serde_json::from_slice(
        &fs::read(artifact.join("manifest.json"))
            .map_err(|error| format!("ANN manifest read failed: {error}"))?,
    )
    .map_err(|error| format!("ANN manifest parse failed: {error}"))
}

fn inspect_source_prefix_suffix(
    path: &Path,
    expected_model: &str,
    prefix_records: usize,
) -> Result<(String, String, usize, usize, String), String> {
    let file = File::open(path)
        .map_err(|error| format!("Current embedding source open failed: {error}"))?;
    let mut reader = BufReader::new(file);
    let mut prefix_hasher = Sha256::new();
    let mut suffix_hasher = Sha256::new();
    let mut full_hasher = Sha256::new();
    let mut count = 0usize;
    let mut dimensions = None;
    let mut line_number = 0usize;
    loop {
        let mut line = String::new();
        if reader
            .read_line(&mut line)
            .map_err(|error| format!("Current embedding source read failed: {error}"))?
            == 0
        {
            break;
        }
        line_number += 1;
        full_hasher.update(line.as_bytes());
        if line.trim().is_empty() {
            if count < prefix_records {
                prefix_hasher.update(line.as_bytes());
            } else {
                suffix_hasher.update(line.as_bytes());
            }
            continue;
        }
        let record: EmbeddingRecord = serde_json::from_str(&line)
            .map_err(|error| format!("Current embedding record {line_number} invalid: {error}"))?;
        if record.chunk_id.trim().is_empty()
            || record.model_id != expected_model
            || record.embedding.is_empty()
            || record.dimensions != record.embedding.len()
            || !record.embedding.iter().all(|value| value.is_finite())
        {
            return Err(format!(
                "Current embedding record {line_number} failed validation"
            ));
        }
        match dimensions {
            Some(expected) if expected != record.dimensions => {
                return Err(format!(
                    "Current embedding dimension mismatch at line {line_number}"
                ))
            }
            None => dimensions = Some(record.dimensions),
            _ => {}
        }
        if count < prefix_records {
            prefix_hasher.update(line.as_bytes());
        } else {
            suffix_hasher.update(line.as_bytes());
        }
        count = count
            .checked_add(1)
            .ok_or("Current embedding record count overflow")?;
    }
    if count <= prefix_records {
        return Err("Current embedding source does not contain a non-empty delta suffix".into());
    }
    Ok((
        hex::encode(prefix_hasher.finalize()),
        hex::encode(suffix_hasher.finalize()),
        count,
        dimensions.ok_or("Current embedding source is empty")?,
        hex::encode(full_hasher.finalize()),
    ))
}

fn append_delta_vectors<F>(
    delta_path: &Path,
    model_id: &str,
    dimensions: usize,
    first_point_id: usize,
    staging: &Path,
    mut insert: F,
) -> Result<(usize, String), String>
where
    F: FnMut(&Vec<f32>, usize) -> Result<(), String>,
{
    let file =
        File::open(delta_path).map_err(|error| format!("ANN delta source open failed: {error}"))?;
    let mut reader = BufReader::new(file);
    let mut ids = OpenOptions::new()
        .read(true)
        .append(true)
        .open(staging.join("chunk_ids.jsonl"))
        .map_err(|error| format!("ANN delta ID mapping open failed: {error}"))?;
    let mut offsets = OpenOptions::new()
        .append(true)
        .open(staging.join("chunk_id_offsets.bin"))
        .map_err(|error| format!("ANN delta offsets open failed: {error}"))?;
    let mut line = String::new();
    let mut count = 0usize;
    let mut hasher = Sha256::new();
    loop {
        line.clear();
        if reader
            .read_line(&mut line)
            .map_err(|error| format!("ANN delta source read failed: {error}"))?
            == 0
        {
            break;
        }
        hasher.update(line.as_bytes());
        if line.trim().is_empty() {
            continue;
        }
        let record: EmbeddingRecord = serde_json::from_str(&line)
            .map_err(|error| format!("ANN delta record {} invalid: {error}", count + 1))?;
        if record.model_id != model_id
            || record.dimensions != dimensions
            || record.embedding.len() != dimensions
            || record.chunk_id.trim().is_empty()
            || !record.embedding.iter().all(|value| value.is_finite())
        {
            return Err(format!(
                "ANN delta record {} failed model/dimension/value validation",
                count + 1
            ));
        }
        let point_id = first_point_id
            .checked_add(count)
            .ok_or("ANN delta point ID overflow")?;
        let offset = ids
            .seek(SeekFrom::End(0))
            .map_err(|error| format!("ANN delta ID mapping seek failed: {error}"))?;
        offsets
            .write_all(&offset.to_le_bytes())
            .map_err(|error| format!("ANN delta offset write failed: {error}"))?;
        serde_json::to_writer(&mut ids, &record.chunk_id.trim())
            .map_err(|error| format!("ANN delta ID serialization failed: {error}"))?;
        ids.write_all(b"\n")
            .map_err(|error| format!("ANN delta ID newline write failed: {error}"))?;
        insert(&record.embedding, point_id)?;
        count += 1;
    }
    ids.sync_all()
        .map_err(|error| format!("ANN delta ID mapping sync failed: {error}"))?;
    offsets
        .sync_all()
        .map_err(|error| format!("ANN delta offsets sync failed: {error}"))?;
    Ok((count, hex::encode(hasher.finalize())))
}

/// Removes abandoned ANN staging directories left by a process crash.
/// Only private staging paths older than the recovery horizon are eligible.
pub fn recover_stale_ann_staging(
    artifact_root: &Path,
    max_age: std::time::Duration,
) -> Result<usize, String> {
    if !artifact_root.is_dir() {
        return Ok(0);
    }
    let mut recovered = 0usize;
    for entry in
        fs::read_dir(artifact_root).map_err(|error| format!("ANN recovery scan failed: {error}"))?
    {
        let entry = entry.map_err(|error| format!("ANN recovery entry failed: {error}"))?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(".staging-") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map_err(|error| format!("ANN staging timestamp unavailable: {error}"))?;
        if modified.elapsed().unwrap_or_default() < max_age {
            continue;
        }
        fs::remove_dir_all(entry.path())
            .map_err(|error| format!("Stale ANN staging cleanup failed: {error}"))?;
        recovered += 1;
    }
    Ok(recovered)
}

/// Finds an immutable HNSW artifact for a Generation/model pair.
pub fn find_generation_artifact(
    root: &Path,
    generation_id: &str,
    model_id: &str,
) -> Result<Option<PathBuf>, String> {
    if !root.is_dir() {
        return Ok(None);
    }
    let mut matches = Vec::new();
    for entry in fs::read_dir(root).map_err(|e| format!("ANN artifact root read failed: {e}"))? {
        let entry = entry.map_err(|e| format!("ANN artifact entry read failed: {e}"))?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        let path = entry.path();
        let manifest_path = path.join("manifest.json");
        if !manifest_path.is_file() {
            continue;
        }
        let manifest: AnnArtifactManifest = match fs::read(&manifest_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        {
            Some(value) => value,
            None => continue,
        };
        if manifest.generation_id == generation_id
            && manifest.embedding_model_id == model_id
            && manifest.backend == ANN_BACKEND_HNSW
            && manifest.schema_version == ANN_ARTIFACT_SCHEMA_VERSION
        {
            matches.push(path);
        }
    }
    matches.sort_by_key(|path| fs::metadata(path).and_then(|m| m.modified()).ok());
    Ok(matches.pop())
}

/// Performs the expensive integrity checks once when a Generation is loaded,
/// not on every user query.
pub fn validate_artifact(
    artifact_path: &Path,
    generation_id: &str,
    model_id: &str,
) -> Result<usize, String> {
    let manifest: AnnArtifactManifest = serde_json::from_slice(
        &fs::read(artifact_path.join("manifest.json"))
            .map_err(|e| format!("ANN manifest read failed: {e}"))?,
    )
    .map_err(|e| format!("ANN manifest parse failed: {e}"))?;
    if manifest.schema_version != ANN_ARTIFACT_SCHEMA_VERSION
        || manifest.backend != ANN_BACKEND_HNSW
        || manifest.generation_id != generation_id
        || manifest.embedding_model_id != model_id
    {
        return Err("ANN artifact Generation/model/schema identity mismatch".into());
    }
    let expected_parameters = [
        ("hnsw_rs", "0.3.5".to_string()),
        ("distance", "cosine".to_string()),
        ("m", HNSW_M.to_string()),
        ("ef_construction", HNSW_EF_CONSTRUCTION.to_string()),
        ("max_layer", HNSW_MAX_LAYER.to_string()),
        ("point_id_mapping", "embedding_source_order_v1".to_string()),
    ];
    for (key, expected) in expected_parameters {
        if manifest.parameters.get(key) != Some(&expected) {
            return Err(format!("ANN artifact parameter mismatch for '{key}'"));
        }
    }
    manifest.verify_payloads(
        &artifact_path.join("index.hnsw.graph"),
        &artifact_path.join("index.hnsw.data"),
    )?;
    let ids_path = artifact_path.join("chunk_ids.jsonl");
    let offsets_path = artifact_path.join("chunk_id_offsets.bin");
    let ids_hash = manifest
        .parameters
        .get("chunk_ids_sha256")
        .ok_or("ANN Chunk ID mapping checksum missing")?;
    let offsets_hash = manifest
        .parameters
        .get("chunk_id_offsets_sha256")
        .ok_or("ANN Chunk ID offsets checksum missing")?;
    if sha256_file(&ids_path)? != *ids_hash || sha256_file(&offsets_path)? != *offsets_hash {
        return Err("ANN Chunk ID mapping checksum mismatch".into());
    }
    validate_chunk_id_offsets(&offsets_path, manifest.vector_count)?;
    Ok(manifest.vector_count)
}

/// Validates an existing immutable artifact against the current Embeddings JSONL.
/// This expensive provenance scan runs at Generation load, never per query.
pub fn validate_artifact_against_source(
    artifact_path: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    model_id: &str,
) -> Result<usize, String> {
    let (source_count, dimensions, source_hash) = inspect_source(embeddings_path, model_id)?;
    let vector_count = validate_artifact(artifact_path, generation_id, model_id)?;
    let manifest: AnnArtifactManifest = serde_json::from_slice(
        &fs::read(artifact_path.join("manifest.json"))
            .map_err(|error| format!("ANN manifest read failed: {error}"))?,
    )
    .map_err(|error| format!("ANN manifest parse failed: {error}"))?;
    if vector_count != source_count
        || manifest.dimensions != dimensions
        || manifest.source_embedding_sha256 != source_hash
    {
        return Err("ANN artifact does not match the current Embeddings JSONL source".into());
    }
    Ok(vector_count)
}

/// Searches an already validated immutable artifact. The source Embeddings JSONL
/// is not reopened or deserialized at query time.
fn validate_search_parameters(k: usize, ef_search: usize) -> Result<(), String> {
    if k == 0 {
        return Err("HNSW top-k must be greater than zero".into());
    }
    if ef_search < k {
        return Err(format!(
            "HNSW ef_search ({ef_search}) must be greater than or equal to top-k ({k})"
        ));
    }
    Ok(())
}

fn validate_ef_sweep_values(k: usize, ef_search_values: &[usize]) -> Result<(), String> {
    if ef_search_values.is_empty() {
        return Err("HNSW ef sweep requires at least one ef_search value".into());
    }
    let mut seen = std::collections::HashSet::new();
    for &ef_search in ef_search_values {
        validate_search_parameters(k, ef_search)?;
        if !seen.insert(ef_search) {
            return Err(format!(
                "HNSW ef sweep contains duplicate ef_search value: {ef_search}"
            ));
        }
    }
    Ok(())
}

/// Searches using the default HNSW search breadth (at least k + 1).
pub fn search_batch_from_validated_artifact(
    artifact_path: &Path,
    generation_id: &str,
    model_id: &str,
    query_vectors: &[Vec<f32>],
    k: usize,
) -> Result<Vec<Vec<AnnSearchHit>>, String> {
    let ef_search = HNSW_EF_SEARCH.max(k.saturating_add(1));
    search_batch_from_validated_artifact_with_ef(
        artifact_path,
        generation_id,
        model_id,
        query_vectors,
        k,
        ef_search,
    )
}

/// Searches an already validated immutable artifact with an explicit HNSW
/// exploration breadth. This enables recall/latency sweeps without rebuilding
/// the graph or changing its persisted artifact.
pub fn search_batch_from_validated_artifact_with_ef(
    artifact_path: &Path,
    generation_id: &str,
    model_id: &str,
    query_vectors: &[Vec<f32>],
    k: usize,
    ef_search: usize,
) -> Result<Vec<Vec<AnnSearchHit>>, String> {
    validate_search_parameters(k, ef_search)?;
    let manifest: AnnArtifactManifest = serde_json::from_slice(
        &fs::read(artifact_path.join("manifest.json"))
            .map_err(|e| format!("ANN manifest read failed: {e}"))?,
    )
    .map_err(|e| format!("ANN manifest parse failed: {e}"))?;
    if manifest.generation_id != generation_id
        || manifest.embedding_model_id != model_id
        || manifest.backend != ANN_BACKEND_HNSW
        || manifest.schema_version != ANN_ARTIFACT_SCHEMA_VERSION
    {
        return Err("Validated ANN artifact identity changed".into());
    }
    if query_vectors
        .iter()
        .any(|q| q.len() != manifest.dimensions || !q.iter().all(|v| v.is_finite()))
    {
        return Err("Query embedding contains invalid values or wrong dimensions".into());
    }
    let mut offsets_file = File::open(artifact_path.join("chunk_id_offsets.bin"))
        .map_err(|e| format!("ANN Chunk ID offsets open failed: {e}"))?;
    let ids_path = artifact_path.join("chunk_ids.jsonl");
    let mut ids_file =
        File::open(&ids_path).map_err(|e| format!("ANN Chunk ID mapping open failed: {e}"))?;
    let mut io_owner = HnswIo::new(artifact_path, "index");
    let hnsw = io_owner
        .load_hnsw::<f32, DistCosine>()
        .map_err(|e| format!("HNSW mmap reload failed: {e}"))?;
    if hnsw.get_nb_point() != manifest.vector_count {
        return Err("HNSW point count changed after artifact validation".into());
    }
    let mut all = Vec::with_capacity(query_vectors.len());
    for query in query_vectors {
        let neighbours = hnsw.search(query, k, ef_search);
        let mut hits = Vec::with_capacity(neighbours.len());
        for neighbour in neighbours {
            if neighbour.d_id < manifest.vector_count {
                hits.push(AnnSearchHit {
                    chunk_id: read_chunk_id_for_point(
                        &mut offsets_file,
                        &mut ids_file,
                        neighbour.d_id,
                    )?,
                    distance: neighbour.distance,
                });
            }
        }
        all.push(hits);
    }
    drop(hnsw);
    drop(io_owner);
    Ok(all)
}

/// Reloads and verifies the immutable artifact on each batch invocation. The
/// HnswIo owner remains alive while its mmap-backed HNSW graph is queried.
#[cfg(test)]
pub fn search_batch_after_reload(
    artifact_path: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    embedding_model_id: &str,
    query_vectors: &[Vec<f32>],
    k: usize,
) -> Result<Vec<Vec<AnnSearchHit>>, String> {
    if k == 0 {
        return Err("HNSW top-k must be greater than zero".into());
    }
    // Query-time ANN must not deserialize the multi-gigabyte embedding JSONL.
    // Inspect it sequentially for provenance, then resolve only the returned
    // HNSW point IDs through the compact on-disk Chunk ID mapping.
    let (vector_count, dimensions, source_hash) =
        inspect_source(embeddings_path, embedding_model_id)?;
    let manifest: AnnArtifactManifest = serde_json::from_slice(
        &fs::read(artifact_path.join("manifest.json"))
            .map_err(|error| format!("ANN manifest read failed: {error}"))?,
    )
    .map_err(|error| format!("ANN manifest parse failed: {error}"))?;
    let expected = AnnArtifactExpectation {
        backend: ANN_BACKEND_HNSW,
        generation_id,
        embedding_model_id,
        dimensions,
        vector_count,
        source_embedding_sha256: &source_hash,
    };
    manifest.validate(&expected)?;
    manifest.verify_payloads(
        &artifact_path.join("index.hnsw.graph"),
        &artifact_path.join("index.hnsw.data"),
    )?;
    let ids_path = artifact_path.join("chunk_ids.jsonl");
    let offsets_path = artifact_path.join("chunk_id_offsets.bin");
    let expected_ids_hash = manifest
        .parameters
        .get("chunk_ids_sha256")
        .ok_or("ANN artifact is missing Chunk ID mapping checksum")?;
    let expected_offsets_hash = manifest
        .parameters
        .get("chunk_id_offsets_sha256")
        .ok_or("ANN artifact is missing Chunk ID offset checksum")?;
    if sha256_file(&ids_path)? != *expected_ids_hash
        || sha256_file(&offsets_path)? != *expected_offsets_hash
    {
        return Err("ANN Chunk ID mapping checksum mismatch".into());
    }
    validate_chunk_id_offsets(&offsets_path, vector_count)?;
    let mut offsets_file =
        File::open(&offsets_path).map_err(|e| format!("ANN Chunk ID offsets open failed: {e}"))?;
    if query_vectors
        .iter()
        .any(|q| q.len() != dimensions || !q.iter().all(|v| v.is_finite()))
    {
        return Err("Query embedding contains invalid values or wrong dimensions".into());
    }

    let mut io_owner = HnswIo::new(artifact_path, "index");
    let hnsw = io_owner
        .load_hnsw::<f32, DistCosine>()
        .map_err(|error| format!("HNSW reload failed: {error}"))?;
    if hnsw.get_nb_point() != vector_count {
        return Err(format!(
            "Reloaded HNSW point count mismatch: expected {}, got {}",
            vector_count,
            hnsw.get_nb_point()
        ));
    }
    let mut ids_file = File::open(&ids_path)
        .map_err(|error| format!("ANN Chunk ID mapping open failed: {error}"))?;
    let ef_search = HNSW_EF_SEARCH.max(k);
    let mut all = Vec::with_capacity(query_vectors.len());
    for query in query_vectors {
        let neighbours = hnsw.search(query, k, ef_search);
        let mut hits = Vec::with_capacity(neighbours.len());
        for neighbour in neighbours {
            if neighbour.d_id < vector_count {
                let chunk_id =
                    read_chunk_id_for_point(&mut offsets_file, &mut ids_file, neighbour.d_id)?;
                hits.push(AnnSearchHit {
                    chunk_id,
                    distance: neighbour.distance,
                });
            }
        }
        all.push(hits);
    }
    // Explicitly keep the owner in scope until after all HNSW searches finish.
    drop(hnsw);
    drop(io_owner);
    Ok(all)
}

/// Paired exact-vs-HNSW execution. Every query vector is consumed unchanged by
/// both indexes; query embedding is deliberately outside this function.
pub fn paired_search_after_reload(
    artifact_path: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    embedding_model_id: &str,
    query_ids: &[String],
    query_vectors: &[Vec<f32>],
    k: usize,
) -> Result<Vec<crate::ann_evaluation::AnnQueryMeasurement>, String> {
    let ef_search = HNSW_EF_SEARCH.max(k.saturating_add(1));
    paired_search_after_reload_with_ef(
        artifact_path,
        embeddings_path,
        generation_id,
        embedding_model_id,
        query_ids,
        query_vectors,
        k,
        ef_search,
    )
}

/// Runs paired Exact/HNSW measurements at an explicit exploration breadth.
/// Reuse the same query vectors across calls to compare recall/latency as
/// ef_search changes without rebuilding the ANN artifact.
pub fn paired_search_after_reload_with_ef(
    artifact_path: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    embedding_model_id: &str,
    query_ids: &[String],
    query_vectors: &[Vec<f32>],
    k: usize,
    ef_search: usize,
) -> Result<Vec<crate::ann_evaluation::AnnQueryMeasurement>, String> {
    use crate::vector_search::{VectorDocument, VectorIndex};
    validate_search_parameters(k, ef_search)?;
    if query_ids.len() != query_vectors.len() || query_ids.is_empty() {
        return Err("Paired benchmark requires matching non-empty query IDs/vectors".into());
    }
    let (mut vectors, source_hash) = read_source_vectors(embeddings_path, embedding_model_id)?;
    vectors.sort_by(|a, b| a.chunk_id.cmp(&b.chunk_id));
    if vectors.is_empty() {
        return Err("Embedding source is empty".into());
    }
    let dimensions = vectors[0].embedding.len();
    if query_vectors
        .iter()
        .any(|q| q.len() != dimensions || !q.iter().all(|v| v.is_finite()))
    {
        return Err("Paired benchmark query vector dimension/value validation failed".into());
    }
    let manifest: AnnArtifactManifest = serde_json::from_slice(
        &fs::read(artifact_path.join("manifest.json"))
            .map_err(|error| format!("ANN manifest read failed: {error}"))?,
    )
    .map_err(|error| format!("ANN manifest parse failed: {error}"))?;
    let expected = AnnArtifactExpectation {
        backend: ANN_BACKEND_HNSW,
        generation_id,
        embedding_model_id,
        dimensions,
        vector_count: vectors.len(),
        source_embedding_sha256: &source_hash,
    };
    manifest.validate(&expected)?;
    manifest.verify_payloads(
        &artifact_path.join("index.hnsw.graph"),
        &artifact_path.join("index.hnsw.data"),
    )?;

    let mut exact = VectorIndex::new();
    exact.add_documents(
        vectors
            .iter()
            .map(|v| VectorDocument {
                id: v.chunk_id.clone(),
                embedding: v.embedding.clone(),
            })
            .collect(),
    )?;

    let mut io_owner = HnswIo::new(artifact_path, "index");
    let hnsw = io_owner
        .load_hnsw::<f32, DistCosine>()
        .map_err(|error| format!("HNSW reload failed: {error}"))?;
    if hnsw.get_nb_point() != vectors.len() {
        return Err("Reloaded HNSW point count does not match source embeddings".into());
    }

    let mut measurements = Vec::with_capacity(query_vectors.len());
    for (index, query) in query_vectors.iter().enumerate() {
        let exact_started = Instant::now();
        let exact_ids = exact
            .search(query, k)
            .into_iter()
            .map(|hit| hit.document_id)
            .collect();
        let exact_latency_us = exact_started.elapsed().as_micros().min(u64::MAX as u128) as u64;

        let ann_started = Instant::now();
        let ann_ids = hnsw
            .search(query, k, ef_search)
            .into_iter()
            .filter_map(|hit| vectors.get(hit.d_id).map(|vector| vector.chunk_id.clone()))
            .collect();
        let ann_latency_us = ann_started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        measurements.push(crate::ann_evaluation::AnnQueryMeasurement {
            query_id: query_ids[index].clone(),
            exact_ids,
            ann_ids,
            relevant_ids: Vec::new(),
            exact_latency_us,
            ann_latency_us,
        });
    }
    drop(hnsw);
    drop(io_owner);
    Ok(measurements)
}

/// Embeds each Query Set entry exactly once, then feeds the resulting vectors
/// unchanged to both Exact and HNSW. Reviewed Chunk labels are carried into the
/// benchmark metrics; unreviewed synthetic questions contribute agreement only.

/// Loads and validates the exact baseline and HNSW artifact once, then executes
/// every ef_search setting against identical query vectors. This avoids
/// rebuilding the in-memory exact index and reloading the graph per setting.
pub fn paired_search_after_reload_ef_sweep(
    artifact_path: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    embedding_model_id: &str,
    query_ids: &[String],
    query_vectors: &[Vec<f32>],
    k: usize,
    ef_search_values: &[usize],
) -> Result<Vec<(usize, Vec<crate::ann_evaluation::AnnQueryMeasurement>)>, String> {
    use crate::vector_search::{VectorDocument, VectorIndex};
    validate_ef_sweep_values(k, ef_search_values)?;
    if query_ids.len() != query_vectors.len() || query_ids.is_empty() {
        return Err("Paired ef sweep requires matching non-empty query IDs/vectors".into());
    }
    let (mut vectors, source_hash) = read_source_vectors(embeddings_path, embedding_model_id)?;
    vectors.sort_by(|a, b| a.chunk_id.cmp(&b.chunk_id));
    if vectors.is_empty() {
        return Err("Embedding source is empty".into());
    }
    let dimensions = vectors[0].embedding.len();
    if vectors
        .iter()
        .any(|v| v.embedding.len() != dimensions || v.embedding.iter().any(|x| !x.is_finite()))
    {
        return Err(
            "Embedding source contains inconsistent dimensions or non-finite values".into(),
        );
    }
    if query_vectors
        .iter()
        .any(|q| q.len() != dimensions || !q.iter().all(|v| v.is_finite()))
    {
        return Err("Paired ef sweep query vector dimension/value validation failed".into());
    }
    let manifest: AnnArtifactManifest = serde_json::from_slice(
        &fs::read(artifact_path.join("manifest.json"))
            .map_err(|error| format!("ANN manifest read failed: {error}"))?,
    )
    .map_err(|error| format!("ANN manifest parse failed: {error}"))?;
    let expected = AnnArtifactExpectation {
        backend: ANN_BACKEND_HNSW,
        generation_id,
        embedding_model_id,
        dimensions,
        vector_count: vectors.len(),
        source_embedding_sha256: &source_hash,
    };
    manifest.validate(&expected)?;
    manifest.verify_payloads(
        &artifact_path.join("index.hnsw.graph"),
        &artifact_path.join("index.hnsw.data"),
    )?;
    let mut exact = VectorIndex::new();
    exact.add_documents(
        vectors
            .iter()
            .map(|v| VectorDocument {
                id: v.chunk_id.clone(),
                embedding: v.embedding.clone(),
            })
            .collect(),
    )?;
    let mut io_owner = HnswIo::new(artifact_path, "index");
    let hnsw = io_owner
        .load_hnsw::<f32, DistCosine>()
        .map_err(|error| format!("HNSW reload failed: {error}"))?;
    if hnsw.get_nb_point() != vectors.len() {
        return Err("Reloaded HNSW point count does not match source embeddings".into());
    }
    let mut exact_results = Vec::with_capacity(query_vectors.len());
    for query in query_vectors {
        let started = Instant::now();
        let ids: Vec<String> = exact
            .search(query, k)
            .into_iter()
            .map(|hit| hit.document_id)
            .collect();
        let latency = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
        exact_results.push((ids, latency));
    }
    let mut sweep = Vec::with_capacity(ef_search_values.len());
    for &ef_search in ef_search_values {
        let mut measurements = Vec::with_capacity(query_vectors.len());
        for (index, query) in query_vectors.iter().enumerate() {
            let started = Instant::now();
            let ann_ids = hnsw
                .search(query, k, ef_search)
                .into_iter()
                .filter_map(|hit| vectors.get(hit.d_id).map(|vector| vector.chunk_id.clone()))
                .collect();
            let ann_latency_us = started.elapsed().as_micros().min(u64::MAX as u128) as u64;
            let (exact_ids, exact_latency_us) = &exact_results[index];
            measurements.push(crate::ann_evaluation::AnnQueryMeasurement {
                query_id: query_ids[index].clone(),
                exact_ids: exact_ids.clone(),
                ann_ids,
                relevant_ids: Vec::new(),
                exact_latency_us: *exact_latency_us,
                ann_latency_us,
            });
        }
        sweep.push((ef_search, measurements));
    }
    drop(hnsw);
    drop(io_owner);
    Ok(sweep)
}

pub async fn run_query_set_benchmark(
    artifact_path: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    query_set: &crate::ann_dataset::AnnQuerySet,
    provider: &dyn crate::embedding::EmbeddingProvider,
) -> Result<crate::ann_evaluation::AnnBenchmarkReport, String> {
    let ef_search = HNSW_EF_SEARCH.max(query_set.k.saturating_add(1));
    run_query_set_benchmark_with_ef(
        artifact_path,
        embeddings_path,
        generation_id,
        query_set,
        provider,
        ef_search,
    )
    .await
}

/// Runs a Query Set benchmark with a caller-selected HNSW exploration breadth.
/// Query embeddings are generated once and shared by Exact and HNSW.
pub async fn run_query_set_benchmark_with_ef(
    artifact_path: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    query_set: &crate::ann_dataset::AnnQuerySet,
    provider: &dyn crate::embedding::EmbeddingProvider,
    ef_search: usize,
) -> Result<crate::ann_evaluation::AnnBenchmarkReport, String> {
    validate_search_parameters(query_set.k, ef_search)?;
    if query_set.generation_id != generation_id {
        return Err("Query Set Generation ID does not match active Generation".into());
    }
    if query_set.embedding_model_id != provider.model_id() {
        return Err("Query Set Embedding Model ID does not match configured provider".into());
    }
    if query_set.cases.is_empty() {
        return Err("Query Set benchmark requires at least one query".into());
    }
    let query_ids = query_set
        .cases
        .iter()
        .map(|case| case.query_id.clone())
        .collect::<Vec<_>>();
    let query_texts = query_set
        .cases
        .iter()
        .map(|case| case.query.clone())
        .collect::<Vec<_>>();
    let query_vectors = provider.embed(&query_texts).await?;
    if query_vectors.len() != query_texts.len()
        || query_vectors
            .iter()
            .any(|vector| vector.len() != query_set.dimensions)
    {
        return Err("Query embedding count/dimensions do not match Query Set".into());
    }
    let mut measurements = paired_search_after_reload_with_ef(
        artifact_path,
        embeddings_path,
        generation_id,
        provider.model_id(),
        &query_ids,
        &query_vectors,
        query_set.k,
        ef_search,
    )?;
    for (measurement, case) in measurements.iter_mut().zip(query_set.cases.iter()) {
        if case.label_status == crate::ann_dataset::RelevanceLabelStatus::Reviewed {
            measurement.relevant_ids = case.relevant_chunk_ids.clone();
        }
    }
    let mut report = crate::ann_evaluation::evaluate(crate::ann_evaluation::AnnBenchmarkInput {
        generation_id: generation_id.into(),
        k: query_set.k,
        queries: measurements,
        build_duration_ms: None,
        resident_memory_bytes: None,
        artifact_size_bytes: None,
    })?;
    report.measurement_status = "live_exact_and_reloaded_hnsw_search_same_query_vectors; query_embedding_excluded_from_latency; relevance_metrics_require_reviewed_labels".into();
    Ok(report)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnHnswEfSweepEntry {
    pub ef_search: usize,
    pub report: crate::ann_evaluation::AnnBenchmarkReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnnHnswEfSweepReport {
    pub generation_id: String,
    pub embedding_model_id: String,
    pub query_set_id: String,
    pub query_set_fingerprint_sha256: String,
    pub k: usize,
    pub entries: Vec<AnnHnswEfSweepEntry>,
    pub measurement_provenance: String,
}

/// Embeds the Query Set once and compares all requested ef_search values on
/// the same Generation, model, corpus artifact, and query vectors.
pub async fn run_hnsw_ef_sweep(
    artifact_path: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    query_set: &crate::ann_dataset::AnnQuerySet,
    provider: &dyn crate::embedding::EmbeddingProvider,
    ef_search_values: &[usize],
) -> Result<AnnHnswEfSweepReport, String> {
    if query_set.generation_id != generation_id
        || query_set.embedding_model_id != provider.model_id()
    {
        return Err("HNSW ef sweep Generation/Embedding Model metadata mismatch".into());
    }
    if query_set.cases.is_empty() {
        return Err("HNSW ef sweep requires at least one Query Set case".into());
    }
    validate_ef_sweep_values(query_set.k, ef_search_values)?;
    let available_chunk_ids = read_source_chunk_ids(embeddings_path, provider.model_id())?;
    let validation = query_set.validate(&crate::ann_dataset::AnnQuerySetExpectation {
        generation_id,
        embedding_model_id: provider.model_id(),
        dimensions: query_set.dimensions,
        available_chunk_ids: &available_chunk_ids,
    })?;
    let query_set_fingerprint_sha256 = validation.fingerprint_sha256;
    let query_ids = query_set
        .cases
        .iter()
        .map(|case| case.query_id.clone())
        .collect::<Vec<_>>();
    let query_texts = query_set
        .cases
        .iter()
        .map(|case| case.query.clone())
        .collect::<Vec<_>>();
    let query_vectors = provider.embed(&query_texts).await?;
    if query_vectors.len() != query_texts.len()
        || query_vectors
            .iter()
            .any(|v| v.len() != query_set.dimensions)
    {
        return Err("HNSW ef sweep query embedding count/dimensions mismatch".into());
    }
    let paired_sweep = paired_search_after_reload_ef_sweep(
        artifact_path,
        embeddings_path,
        generation_id,
        provider.model_id(),
        &query_ids,
        &query_vectors,
        query_set.k,
        ef_search_values,
    )?;
    let mut entries = Vec::with_capacity(paired_sweep.len());
    for (ef_search, mut measurements) in paired_sweep {
        for (measurement, case) in measurements.iter_mut().zip(query_set.cases.iter()) {
            if case.label_status == crate::ann_dataset::RelevanceLabelStatus::Reviewed {
                measurement.relevant_ids = case.relevant_chunk_ids.clone();
            }
        }
        let mut report =
            crate::ann_evaluation::evaluate(crate::ann_evaluation::AnnBenchmarkInput {
                generation_id: generation_id.into(),
                k: query_set.k,
                queries: measurements,
                build_duration_ms: None,
                resident_memory_bytes: None,
                artifact_size_bytes: None,
            })?;
        report.measurement_status = format!("live_exact_and_reloaded_hnsw_search; ef_search={ef_search}; query_embedding_excluded_from_latency; relevance_metrics_require_reviewed_labels");
        entries.push(AnnHnswEfSweepEntry { ef_search, report });
    }
    Ok(AnnHnswEfSweepReport {
        generation_id: generation_id.into(),
        embedding_model_id: provider.model_id().into(),
        query_set_id: query_set.dataset_id.clone(),
        query_set_fingerprint_sha256,
        k: query_set.k,
        entries,
        measurement_provenance: "live_exact_and_reloaded_hnsw_search_same_query_vectors; query_embedding_excluded_from_latency; relevance_metrics_require_reviewed_labels".into(),
    })
}

/// Runs the same embedded query vectors against Incremental and Full Rebuild
/// artifacts for one immutable corpus generation. Both artifacts are independently
/// validated against the same source embedding fingerprint before comparison.
pub async fn compare_incremental_with_full_rebuild(
    incremental_artifact: &Path,
    full_rebuild_artifact: &Path,
    embeddings_path: &Path,
    generation_id: &str,
    query_set: &crate::ann_dataset::AnnQuerySet,
    provider: &dyn crate::embedding::EmbeddingProvider,
) -> Result<crate::ann_evaluation::AnnRebuildComparisonReport, String> {
    if query_set.generation_id != generation_id {
        return Err("Query Set Generation ID does not match comparison Generation".into());
    }
    if query_set.embedding_model_id != provider.model_id() {
        return Err("Query Set Embedding Model ID does not match configured provider".into());
    }
    if query_set.k == 0 || query_set.cases.is_empty() {
        return Err("Rebuild comparison requires a non-empty Query Set and k > 0".into());
    }
    let query_ids = query_set
        .cases
        .iter()
        .map(|case| case.query_id.clone())
        .collect::<Vec<_>>();
    let query_texts = query_set
        .cases
        .iter()
        .map(|case| case.query.clone())
        .collect::<Vec<_>>();
    let query_vectors = provider.embed(&query_texts).await?;
    if query_vectors.len() != query_texts.len()
        || query_vectors
            .iter()
            .any(|vector| vector.len() != query_set.dimensions)
    {
        return Err("Query embeddings do not match Query Set count/dimensions".into());
    }
    let mut incremental = paired_search_after_reload(
        incremental_artifact,
        embeddings_path,
        generation_id,
        provider.model_id(),
        &query_ids,
        &query_vectors,
        query_set.k,
    )?;
    let mut full_rebuild = paired_search_after_reload(
        full_rebuild_artifact,
        embeddings_path,
        generation_id,
        provider.model_id(),
        &query_ids,
        &query_vectors,
        query_set.k,
    )?;
    for (measurements, case) in [
        (&mut incremental, query_set.cases.as_slice()),
        (&mut full_rebuild, query_set.cases.as_slice()),
    ] {
        for (measurement, case) in measurements.iter_mut().zip(case.iter()) {
            if case.label_status == crate::ann_dataset::RelevanceLabelStatus::Reviewed {
                measurement.relevant_ids = case.relevant_chunk_ids.clone();
            }
        }
    }
    crate::ann_evaluation::compare_rebuild_measurements(
        generation_id,
        query_set.k,
        incremental,
        full_rebuild,
    )
}

/// Reads source metadata without modifying the embedding artifact.
pub fn inspect_source(
    embeddings_path: &Path,
    expected_model: &str,
) -> Result<(usize, usize, String), String> {
    // Status/bootstrap inspection is streaming: never retain the complete
    // embedding corpus in RAM just to report dimensions, count and fingerprint.
    let file = File::open(embeddings_path)
        .map_err(|error| format!("Embedding source open failed: {error}"))?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut count = 0usize;
    let mut dimensions = None;
    let mut line_number = 0usize;
    loop {
        let mut line = String::new();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|error| format!("Embedding source read failed: {error}"))?;
        if bytes == 0 {
            break;
        }
        hasher.update(line.as_bytes());
        line_number += 1;
        if line.trim().is_empty() {
            continue;
        }
        let record: EmbeddingRecord = serde_json::from_str(&line)
            .map_err(|error| format!("Invalid embedding JSON at line {line_number}: {error}"))?;
        if record.chunk_id.trim().is_empty()
            || record.model_id != expected_model
            || record.embedding.is_empty()
            || !record.embedding.iter().all(|value| value.is_finite())
            || record.dimensions != record.embedding.len()
        {
            return Err(format!(
                "Invalid embedding identity/model/vector at line {line_number}"
            ));
        }
        match dimensions {
            Some(expected) if expected != record.dimensions => {
                return Err(format!(
                    "Embedding dimension mismatch at line {line_number}"
                ))
            }
            None => dimensions = Some(record.dimensions),
            _ => {}
        }
        count = count
            .checked_add(1)
            .ok_or("Embedding record count overflow")?;
    }
    let dimensions = dimensions.ok_or("Embedding source is empty")?;
    Ok((count, dimensions, hex::encode(hasher.finalize())))
}

/// Reads only canonical Chunk IDs for Query Set validation. Keeping the
/// embedding vectors out of this pass avoids materializing the full corpus
/// twice when an ef_search sweep subsequently builds its exact baseline.
fn read_source_chunk_ids(
    path: &Path,
    expected_model: &str,
) -> Result<std::collections::HashSet<String>, String> {
    let file =
        File::open(path).map_err(|error| format!("Embedding source open failed: {error}"))?;
    let mut reader = BufReader::new(file);
    let mut chunk_ids = std::collections::HashSet::new();
    let mut dimensions = None;
    let mut line_number = 0usize;

    loop {
        let mut line = String::new();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|error| format!("Embedding source read failed: {error}"))?;
        if bytes == 0 {
            break;
        }
        line_number += 1;
        if line.trim().is_empty() {
            continue;
        }

        let record: EmbeddingRecord = serde_json::from_str(&line)
            .map_err(|error| format!("Invalid embedding JSON at line {line_number}: {error}"))?;
        if record.chunk_id.trim().is_empty()
            || record.model_id != expected_model
            || record.embedding.is_empty()
            || record.dimensions != record.embedding.len()
            || !record.embedding.iter().all(|value| value.is_finite())
        {
            return Err(format!(
                "Invalid embedding identity/model/vector at line {line_number}"
            ));
        }
        match dimensions {
            Some(expected) if expected != record.dimensions => {
                return Err(format!(
                    "Embedding dimension mismatch at line {line_number}"
                ));
            }
            None => dimensions = Some(record.dimensions),
            _ => {}
        }

        // Match the canonical Chunk ID normalization used by retrieval.
        let chunk_id = record.chunk_id.trim().to_string();
        if !chunk_ids.insert(chunk_id.clone()) {
            return Err(format!("Duplicate embedding Chunk ID: {chunk_id}"));
        }
    }

    if chunk_ids.is_empty() {
        return Err("Embedding source is empty".into());
    }
    Ok(chunk_ids)
}

fn read_source_vectors(
    path: &Path,
    expected_model: &str,
) -> Result<(Vec<SourceVector>, String), String> {
    let file =
        File::open(path).map_err(|error| format!("Embedding source open failed: {error}"))?;
    let mut hasher = Sha256::new();
    let mut reader = BufReader::new(file);
    let mut vectors = Vec::new();
    let mut dimensions = None;
    let mut line_number = 0usize;
    loop {
        let mut line = String::new();
        let bytes = reader
            .read_line(&mut line)
            .map_err(|error| format!("Embedding source read failed: {error}"))?;
        if bytes == 0 {
            break;
        }
        hasher.update(line.as_bytes());
        line_number += 1;
        if line.trim().is_empty() {
            continue;
        }
        let record: EmbeddingRecord = serde_json::from_str(&line)
            .map_err(|error| format!("Invalid embedding JSON at line {line_number}: {error}"))?;
        if record.chunk_id.trim().is_empty() || record.model_id != expected_model {
            return Err(format!(
                "Embedding identity/model mismatch at line {line_number}"
            ));
        }
        // Match Retriever's canonical ID rule: trim surrounding Unicode whitespace,
        // but preserve case and all interior characters.
        let chunk_id = record.chunk_id.trim().to_string();
        if record.embedding.is_empty() || !record.embedding.iter().all(|v| v.is_finite()) {
            return Err(format!("Invalid embedding vector at line {line_number}"));
        }
        if record.dimensions != record.embedding.len() {
            return Err(format!(
                "Declared embedding dimension mismatch at line {line_number}"
            ));
        }
        match dimensions {
            Some(expected) if expected != record.dimensions => {
                return Err(format!(
                    "Embedding dimension mismatch at line {line_number}"
                ))
            }
            None => dimensions = Some(record.dimensions),
            _ => {}
        }
        vectors.push(SourceVector {
            chunk_id,
            embedding: record.embedding,
        });
    }
    vectors.sort_by(|a, b| a.chunk_id.cmp(&b.chunk_id));
    for pair in vectors.windows(2) {
        if pair[0].chunk_id == pair[1].chunk_id {
            return Err(format!(
                "Duplicate embedding Chunk ID: {}",
                pair[0].chunk_id
            ));
        }
    }
    Ok((vectors, hex::encode(hasher.finalize())))
}

fn validate_chunk_id_offsets(path: &Path, expected_count: usize) -> Result<(), String> {
    let metadata = fs::metadata(path)
        .map_err(|error| format!("ANN Chunk ID offsets metadata failed: {error}"))?;
    let expected_bytes = (expected_count as u64)
        .checked_mul(8)
        .ok_or("ANN Chunk ID offsets size overflow")?;
    if metadata.len() != expected_bytes {
        return Err(format!(
            "ANN Chunk ID offsets size mismatch: expected {expected_bytes}, got {}",
            metadata.len()
        ));
    }
    Ok(())
}

fn read_chunk_id_for_point(
    offsets: &mut File,
    ids: &mut File,
    point_id: usize,
) -> Result<String, String> {
    let byte_offset = (point_id as u64)
        .checked_mul(8)
        .ok_or("ANN point offset overflow")?;
    offsets
        .seek(SeekFrom::Start(byte_offset))
        .map_err(|e| format!("ANN point offset seek failed: {e}"))?;
    let mut bytes = [0u8; 8];
    offsets
        .read_exact(&mut bytes)
        .map_err(|e| format!("ANN point offset read failed: {e}"))?;
    read_chunk_id_at(ids, u64::from_le_bytes(bytes))
}

fn read_chunk_id_at(file: &mut File, offset: u64) -> Result<String, String> {
    let cloned = file
        .try_clone()
        .map_err(|error| format!("ANN Chunk ID file clone failed: {error}"))?;
    let mut reader = BufReader::new(cloned);
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|error| format!("ANN Chunk ID seek failed: {error}"))?;
    let mut line = Vec::new();
    reader
        .read_until(b'\n', &mut line)
        .map_err(|error| format!("ANN Chunk ID read failed: {error}"))?;
    serde_json::from_slice(&line)
        .map_err(|error| format!("ANN Chunk ID mapping JSON invalid: {error}"))
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| format!("ANN payload open failed: {error}"))?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("ANN payload read failed: {error}"))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn safe_component(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn streamed_chunk_id_validation_normalizes_ids_and_rejects_duplicates() {
        let root = std::env::temp_dir().join(format!(
            "crai-ann-chunk-id-scan-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("embeddings.jsonl");

        let records = [
            EmbeddingRecord {
                chunk_id: " chunk-a ".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![1.0, 0.0],
            },
            EmbeddingRecord {
                chunk_id: "chunk-b".into(),
                model_id: "test-model".into(),
                dimensions: 2,
                embedding: vec![0.0, 1.0],
            },
        ];
        let mut bytes = Vec::new();
        for record in records {
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\\n');
        }
        fs::write(&source, &bytes).unwrap();

        let ids = read_source_chunk_ids(&source, "test-model").unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains("chunk-a"));
        assert!(ids.contains("chunk-b"));

        let duplicate = EmbeddingRecord {
            chunk_id: "chunk-a".into(),
            model_id: "test-model".into(),
            dimensions: 2,
            embedding: vec![0.5, 0.5],
        };
        serde_json::to_writer(&mut bytes, &duplicate).unwrap();
        bytes.push(b'\\n');
        fs::write(&source, bytes).unwrap();
        assert!(read_source_chunk_ids(&source, "test-model")
            .unwrap_err()
            .contains("Duplicate embedding Chunk ID"));

        assert!(read_source_chunk_ids(&source, "other-model").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hnsw_search_parameters_require_ef_at_least_top_k() {
        assert!(super::validate_search_parameters(0, 64).is_err());
        assert!(super::validate_search_parameters(10, 9).is_err());
        assert!(super::validate_search_parameters(10, 10).is_ok());
        assert!(super::validate_search_parameters(10, 64).is_ok());
    }

    use super::*;

    #[test]
    fn hnsw_ef_sweep_rejects_empty_invalid_and_duplicate_values() {
        assert!(validate_ef_sweep_values(10, &[]).is_err());
        assert!(validate_ef_sweep_values(10, &[9, 32]).is_err());
        assert!(validate_ef_sweep_values(10, &[32, 32]).is_err());
        assert!(validate_ef_sweep_values(10, &[10, 32, 64]).is_ok());
    }

    #[test]
    fn hnsw_build_vector_budget_uses_checked_raw_payload_estimate() {
        assert_eq!(check_hnsw_build_vector_budget(10, 4).unwrap(), 160);
        assert!(check_hnsw_build_vector_budget(usize::MAX, usize::MAX).is_err());
    }

    #[test]
    fn recovery_removes_only_staging_artifacts() {
        let root = std::env::temp_dir().join(format!("crai-ann-recovery-{}", uuid::Uuid::new_v4()));
        let staging = root.join(".staging-generation-old");
        let published = root.join("generation-current");
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&published).unwrap();
        fs::write(staging.join("partial"), "partial").unwrap();
        fs::write(published.join("manifest.json"), "{}").unwrap();

        assert_eq!(
            recover_stale_ann_staging(&root, std::time::Duration::ZERO).unwrap(),
            1
        );
        assert!(!staging.exists());
        assert!(published.join("manifest.json").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hnsw_reverse_edge_fix_retrieves_every_inserted_vector() {
        let root =
            std::env::temp_dir().join(format!("crai-ann-reverse-edge-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("embeddings.jsonl");
        let artifact_root = root.join("ann");
        let mut records = Vec::new();
        let mut bytes = Vec::new();
        for index in 0..128usize {
            let angle = std::f32::consts::TAU * index as f32 / 128.0;
            let embedding = vec![
                angle.cos(),
                angle.sin(),
                (index % 17) as f32 / 17.0,
                (index % 29) as f32 / 29.0,
            ];
            let record = EmbeddingRecord {
                chunk_id: format!("reverse-edge-{index:03}"),
                model_id: "reverse-edge-test".into(),
                dimensions: embedding.len(),
                embedding,
            };
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\n');
            records.push(record);
        }
        fs::write(&source, bytes).unwrap();

        let report = build_artifact(
            &source,
            &artifact_root,
            "reverse-edge-generation",
            "reverse-edge-test",
        )
        .unwrap();
        let artifact = PathBuf::from(report.artifact_path);
        let queries = records
            .iter()
            .map(|record| record.embedding.clone())
            .collect::<Vec<_>>();
        let results = search_batch_from_validated_artifact(
            &artifact,
            "reverse-edge-generation",
            "reverse-edge-test",
            &queries,
            1,
        )
        .unwrap();

        assert_eq!(results.len(), records.len());
        for (index, (hits, record)) in results.iter().zip(records.iter()).enumerate() {
            assert_eq!(
                hits.first().map(|hit| hit.chunk_id.as_str()),
                Some(record.chunk_id.as_str()),
                "identical query vector {index} did not retrieve its own inserted point"
            );
        }

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn incremental_build_appends_only_delta_vectors_and_preserves_base_artifact() {
        let root =
            std::env::temp_dir().join(format!("crai-ann-incremental-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let base_source = root.join("base.jsonl");
        let delta_source = root.join("delta.jsonl");
        let current_source = root.join("current.jsonl");
        let artifact_root = root.join("ann");
        let make_record = |id: &str, embedding: Vec<f32>| EmbeddingRecord {
            chunk_id: id.into(),
            model_id: "incremental-model".into(),
            dimensions: embedding.len(),
            embedding,
        };
        let base = vec![
            make_record("base-a", vec![1.0, 0.0, 0.0]),
            make_record("base-b", vec![0.0, 1.0, 0.0]),
            make_record("base-c", vec![0.0, 0.0, 1.0]),
        ];
        let delta = vec![
            make_record("delta-a", vec![0.8, 0.2, 0.0]),
            make_record("delta-b", vec![0.0, 0.8, 0.2]),
        ];
        let encode = |records: &[EmbeddingRecord]| {
            let mut bytes = Vec::new();
            for record in records {
                serde_json::to_writer(&mut bytes, record).unwrap();
                bytes.push(b'\n');
            }
            bytes
        };
        let base_bytes = encode(&base);
        let delta_bytes = encode(&delta);
        let mut current_bytes = base_bytes.clone();
        current_bytes.extend_from_slice(&delta_bytes);
        fs::write(&base_source, &base_bytes).unwrap();
        fs::write(&delta_source, &delta_bytes).unwrap();
        fs::write(&current_source, &current_bytes).unwrap();

        let base_report = build_artifact(
            &base_source,
            &artifact_root,
            "incremental-base",
            "incremental-model",
        )
        .unwrap();
        let base_path = PathBuf::from(&base_report.artifact_path);
        let incremental = build_incremental_artifact(
            &base_path,
            &current_source,
            &delta_source,
            &artifact_root,
            "incremental-next",
            "incremental-model",
        )
        .unwrap();
        let updated_path = PathBuf::from(incremental.artifact_path);
        assert_eq!(incremental.vector_count, 5);
        assert_eq!(
            validate_artifact_against_source(
                &updated_path,
                &current_source,
                "incremental-next",
                "incremental-model"
            )
            .unwrap(),
            5
        );
        assert!(base_path.join("manifest.json").is_file());
        let hits = search_batch_from_validated_artifact(
            &updated_path,
            "incremental-next",
            "incremental-model",
            &[delta[0].embedding.clone()],
            1,
        )
        .unwrap();
        assert_eq!(hits[0][0].chunk_id, "delta-a");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn build_and_reload_keeps_source_embedding_jsonl_read_only() {
        let root = std::env::temp_dir().join(format!("crai-ann-hnsw-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("embeddings.jsonl");
        let artifact_root = root.join("ann");
        let records = [
            EmbeddingRecord {
                chunk_id: "chunk-a".into(),
                model_id: "test-model".into(),
                dimensions: 3,
                embedding: vec![1.0, 0.0, 0.0],
            },
            EmbeddingRecord {
                chunk_id: "chunk-b".into(),
                model_id: "test-model".into(),
                dimensions: 3,
                embedding: vec![0.0, 1.0, 0.0],
            },
            EmbeddingRecord {
                chunk_id: "chunk-c".into(),
                model_id: "test-model".into(),
                dimensions: 3,
                embedding: vec![0.0, 0.0, 1.0],
            },
        ];
        let mut bytes = Vec::new();
        for record in &records {
            serde_json::to_writer(&mut bytes, record).unwrap();
            bytes.push(b'\n');
        }
        fs::write(&source, &bytes).unwrap();
        let original = fs::read(&source).unwrap();

        let report =
            build_artifact(&source, &artifact_root, "generation-test", "test-model").unwrap();
        assert_eq!(fs::read(&source).unwrap(), original);
        let artifact = PathBuf::from(report.artifact_path);
        let results = search_batch_after_reload(
            &artifact,
            &source,
            "generation-test",
            "test-model",
            &[vec![1.0, 0.0, 0.0]],
            2,
        )
        .unwrap();
        assert_eq!(
            validate_artifact(&artifact, "generation-test", "test-model").unwrap(),
            3
        );
        let validated_results = search_batch_from_validated_artifact(
            &artifact,
            "generation-test",
            "test-model",
            &[vec![1.0, 0.0, 0.0]],
            2,
        )
        .unwrap();
        assert_eq!(validated_results[0][0].chunk_id, "chunk-a");
        let paired = paired_search_after_reload(
            &artifact,
            &source,
            "generation-test",
            "test-model",
            &["q1".into()],
            &[vec![1.0, 0.0, 0.0]],
            2,
        )
        .unwrap();
        assert_eq!(paired.len(), 1);
        assert_eq!(paired[0].exact_ids[0], "chunk-a");
        assert_eq!(paired[0].ann_ids[0], "chunk-a");
        assert_eq!(
            validate_artifact_against_source(&artifact, &source, "generation-test", "test-model")
                .unwrap(),
            3
        );
        let mut changed = records[0].clone();
        changed.embedding = vec![0.5, 0.5, 0.0];
        let mut changed_bytes = Vec::new();
        for record in [changed, records[1].clone(), records[2].clone()] {
            serde_json::to_writer(&mut changed_bytes, &record).unwrap();
            changed_bytes.push(b'\n');
        }
        fs::write(&source, changed_bytes).unwrap();
        assert!(validate_artifact_against_source(
            &artifact,
            &source,
            "generation-test",
            "test-model"
        )
        .is_err());
        assert_eq!(results.len(), 1);
        assert_eq!(results[0][0].chunk_id, "chunk-a");

        assert!(paired_search_after_reload(
            &artifact, &source, "generation-test", "test-model",
            &["q1".into()], &[vec![1.0, 0.0, 0.0]], 2
        ).is_err(), "paired benchmark must reject a source whose fingerprint no longer matches the artifact");
        let _ = fs::remove_dir_all(root);
    }
}
