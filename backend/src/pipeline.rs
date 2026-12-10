use crate::source_filter;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
};
use uuid::Uuid;
use walkdir::WalkDir;

const CHUNK_SIZE: usize = 800;
const CHUNK_OVERLAP: usize = 100;
const MIN_CHUNK_SIZE: usize = 100;
const MANIFEST_VERSION: u32 = 1;
const ARTIFACT_AUDIT_INTERVAL_SECS: u64 = 7 * 24 * 60 * 60;
const CHECKPOINT_JOURNAL_BATCH_SIZE: usize = 32;

// Serializes active-pointer replacement within this process. Generation builds
// remain concurrent; only the short publication critical section is guarded.
static GENERATION_ACTIVATION_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkRecord {
    pub chunk_id: String,
    pub document_id: String,
    pub source_path: String,
    pub extension: String,
    pub source_size_bytes: u64,
    pub chunk_index: usize,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentManifest {
    pub document_id: String,
    pub source_path: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub chunk_count: usize,
    pub artifact: String,
    #[serde(default)]
    pub lossy_decoded: bool,
    /// Byte length captured after the immutable artifact was durably written.
    #[serde(default)]
    pub artifact_size_bytes: u64,
    /// 1 means structurally validated or produced by the trusted serializer.
    #[serde(default)]
    pub validation_version: u32,
    #[serde(default)]
    pub artifact_sha256: String,
    #[serde(default)]
    pub artifact_verified_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub generation_id: String,
    pub created_at: u64,
    pub documents: BTreeMap<String, DocumentManifest>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PipelineStats {
    pub generation_id: String,
    pub scanned: usize,
    pub added: usize,
    pub modified: usize,
    pub unchanged: usize,
    pub deleted: usize,
    pub resumed_documents: usize,
    pub total_chunks: usize,
    pub lossy_decoded_files: usize,
    pub decode_warnings: Vec<String>,
    #[serde(default)]
    pub reused_active_generation: bool,
    #[serde(default)]
    pub source_bytes: u64,
    #[serde(default)]
    pub source_hash_bytes_read: u64,
    #[serde(default)]
    pub hash_cache_hits: usize,
    #[serde(default)]
    pub hash_cache_misses: usize,
    #[serde(default)]
    pub inventory_elapsed_ms: u64,
    #[serde(default)]
    pub extraction_elapsed_ms: u64,
    #[serde(default)]
    pub validation_elapsed_ms: u64,
    /// True when Extraction artifacts were reused from an already published Generation.
    #[serde(default)]
    pub extraction_reused: bool,
    #[serde(default)]
    pub aggregate_elapsed_ms: u64,
    /// True only when this Sync wrote a new aggregate chunks artifact.
    #[serde(default)]
    pub aggregate_written: bool,
    #[serde(default)]
    pub artifact_bytes: u64,
    #[serde(default)]
    pub total_elapsed_ms: u64,
}

#[derive(Debug, Clone, Copy)]
pub enum BuildMode {
    Incremental,
    FullRebuild,
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("Cannot open {}: {e}", path.display()))?;

    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];

    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|e| format!("Hash read failed: {e}"))?;

        if count == 0 {
            break;
        }

        hasher.update(&buffer[..count]);
    }

    Ok(hex::encode(hasher.finalize()))
}

fn metadata_modified_unix_nanos(metadata: &fs::Metadata) -> Option<u64> {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| u64::try_from(duration.as_nanos()).ok())
}

/// Hashes one inventory file only while its opened handle remains consistent
/// with the metadata captured by the scanner. A concurrent writer must not
/// cause a digest to be cached under stale size/mtime metadata.
fn sha256_source_snapshot(
    path: &Path,
    expected_size: u64,
    expected_modified_unix_nanos: Option<u64>,
) -> Result<String, String> {
    let mut file = File::open(path)
        .map_err(|error| format!("Cannot open source {}: {error}", path.display()))?;
    let before = file.metadata().map_err(|error| {
        format!(
            "Source metadata read failed for {}: {error}",
            path.display()
        )
    })?;
    if before.len() != expected_size
        || metadata_modified_unix_nanos(&before) != expected_modified_unix_nanos
    {
        return Err(format!(
            "Source changed after inventory scan and before hashing: {}",
            path.display()
        ));
    }

    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| format!("Source hash read failed for {}: {error}", path.display()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }

    let after_handle = file.metadata().map_err(|error| {
        format!(
            "Source metadata recheck failed for {}: {error}",
            path.display()
        )
    })?;
    let after_path = fs::metadata(path)
        .map_err(|error| format!("Source path recheck failed for {}: {error}", path.display()))?;
    let snapshot_matches = |metadata: &fs::Metadata| {
        metadata.len() == expected_size
            && metadata_modified_unix_nanos(metadata) == expected_modified_unix_nanos
    };
    if !snapshot_matches(&after_handle) || !snapshot_matches(&after_path) {
        return Err(format!(
            "Source changed while inventory hashing was in progress; retry Sync: {}",
            path.display()
        ));
    }

    Ok(hex::encode(hasher.finalize()))
}

fn sha256_string(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    hex::encode(hasher.finalize())
}

fn document_id(relative_path: &str) -> String {
    sha256_string(&relative_path.replace('\\', "/").to_lowercase())
}

/// Decode UTF-8 and BOM-marked UTF-16. Invalid byte sequences fall back to
/// replacement characters and are counted in PipelineStats for auditability.
fn bomless_utf16_hint(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 4 {
        return None;
    }
    let mut even_zero = 0usize;
    let mut odd_zero = 0usize;
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == 0 {
            if index % 2 == 0 {
                even_zero += 1;
            } else {
                odd_zero += 1;
            }
        }
    }
    let even_count = (bytes.len() + 1) / 2;
    let odd_count = bytes.len() / 2;
    let even_ratio = even_zero as f64 / even_count.max(1) as f64;
    let odd_ratio = odd_zero as f64 / odd_count.max(1) as f64;
    if odd_ratio > 0.25 && even_ratio < 0.10 {
        Some("possible-utf16le-no-bom")
    } else if even_ratio > 0.25 && odd_ratio < 0.10 {
        Some("possible-utf16be-no-bom")
    } else {
        None
    }
}

fn decode_text_bytes(bytes: &[u8]) -> (String, bool) {
    if let Some(payload) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return match std::str::from_utf8(payload) {
            Ok(value) => (value.to_owned(), false),
            Err(_) => (String::from_utf8_lossy(payload).into_owned(), true),
        };
    }
    if let Some(payload) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = payload
            .chunks_exact(2)
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        let malformed_length = payload.len() % 2 != 0;
        return match String::from_utf16(&units) {
            Ok(value) => (value, malformed_length),
            Err(_) => (String::from_utf16_lossy(&units), true),
        };
    }
    if let Some(payload) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = payload
            .chunks_exact(2)
            .map(|p| u16::from_be_bytes([p[0], p[1]]))
            .collect();
        let malformed_length = payload.len() % 2 != 0;
        return match String::from_utf16(&units) {
            Ok(value) => (value, malformed_length),
            Err(_) => (String::from_utf16_lossy(&units), true),
        };
    }
    if bomless_utf16_hint(bytes).is_some() {
        return (String::from_utf8_lossy(bytes).into_owned(), true);
    }
    match std::str::from_utf8(bytes) {
        Ok(value) => (value.to_owned(), false),
        Err(_) => (String::from_utf8_lossy(bytes).into_owned(), true),
    }
}

fn encoding_failure_diagnostic(path: &Path) -> String {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => return format!("diagnostic_read_failed={error}"),
    };
    let (encoding, offset, error_kind) =
        if let Some(payload) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            match std::str::from_utf8(payload) {
                Ok(_) => ("utf-8-bom", None, "none".to_string()),
                Err(error) => (
                    "utf-8-bom",
                    Some(error.valid_up_to() + 3),
                    format!("invalid_utf8_error_len={:?}", error.error_len()),
                ),
            }
        } else if let Some(payload) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            let units: Vec<u16> = payload
                .chunks_exact(2)
                .map(|part| u16::from_le_bytes([part[0], part[1]]))
                .collect();
            let mut invalid = None;
            let mut index = 0usize;
            while index < units.len() {
                let unit = units[index];
                if (0xD800..=0xDBFF).contains(&unit) {
                    if index + 1 >= units.len() || !(0xDC00..=0xDFFF).contains(&units[index + 1]) {
                        invalid = Some(2 + index * 2);
                        break;
                    }
                    index += 2;
                } else if (0xDC00..=0xDFFF).contains(&unit) {
                    invalid = Some(2 + index * 2);
                    break;
                } else {
                    index += 1;
                }
            }
            if invalid.is_none() && payload.len() % 2 != 0 {
                invalid = Some(bytes.len() - 1);
            }
            (
                "utf-16le-bom",
                invalid,
                "invalid_utf16_surrogate_or_odd_byte".to_string(),
            )
        } else if let Some(payload) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            let units: Vec<u16> = payload
                .chunks_exact(2)
                .map(|part| u16::from_be_bytes([part[0], part[1]]))
                .collect();
            let mut invalid = None;
            let mut index = 0usize;
            while index < units.len() {
                let unit = units[index];
                if (0xD800..=0xDBFF).contains(&unit) {
                    if index + 1 >= units.len() || !(0xDC00..=0xDFFF).contains(&units[index + 1]) {
                        invalid = Some(2 + index * 2);
                        break;
                    }
                    index += 2;
                } else if (0xDC00..=0xDFFF).contains(&unit) {
                    invalid = Some(2 + index * 2);
                    break;
                } else {
                    index += 1;
                }
            }
            if invalid.is_none() && payload.len() % 2 != 0 {
                invalid = Some(bytes.len() - 1);
            }
            (
                "utf-16be-bom",
                invalid,
                "invalid_utf16_surrogate_or_odd_byte".to_string(),
            )
        } else if let Some(hint) = bomless_utf16_hint(&bytes) {
            (
                hint,
                None,
                "alternating_zero_byte_distribution_suggests_missing_utf16_bom".to_string(),
            )
        } else {
            match std::str::from_utf8(&bytes) {
                Ok(_) => ("utf-8-no-bom", None, "none".to_string()),
                Err(error) => (
                    "no-bom-unknown-encoding",
                    Some(error.valid_up_to()),
                    format!("invalid_utf8_error_len={:?}", error.error_len()),
                ),
            }
        };
    let zero_bytes = bytes.iter().filter(|byte| **byte == 0).count();
    format!(
        "encoding_hint={encoding}; byte_offset={}; {error_kind}; zero_byte_count={zero_bytes}; legacy_codepage_not_guessed",
        offset.map(|value|value.to_string()).unwrap_or_else(||"unknown".into())
    )
}

fn read_source_text(path: &Path) -> Result<(String, bool, String), String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("Source read failed for {}: {error}", path.display()))?;
    let source_hash = hex::encode(Sha256::digest(&bytes));
    let (content, lossy_decoded) = decode_text_bytes(&bytes);
    Ok((content, lossy_decoded, source_hash))
}

fn is_supported(path: &Path) -> bool {
    source_filter::is_supported_path(path)
}

fn is_metadata(path: &Path) -> bool {
    source_filter::is_metadata_path(path)
}

fn split_content(content: &str) -> Vec<String> {
    let chars: Vec<char> = content.chars().collect();

    if chars.is_empty() {
        return Vec::new();
    }

    let mut chunks = Vec::new();
    let mut start = 0;

    while start < chars.len() {
        let mut end = (start + CHUNK_SIZE).min(chars.len());

        if end < chars.len() {
            let search_start = start + MIN_CHUNK_SIZE;

            if search_start < end {
                if let Some(relative) = chars[search_start..end].iter().rposition(|c| {
                    c.is_whitespace() || matches!(*c, '.' | ',' | ';' | ':' | '!' | '?')
                }) {
                    end = search_start + relative + 1;
                }
            }
        }

        let chunk: String = chars[start..end].iter().collect();

        if !chunk.trim().is_empty() {
            chunks.push(chunk);
        }

        if end >= chars.len() {
            break;
        }

        let next = end.saturating_sub(CHUNK_OVERLAP);

        if next <= start {
            break;
        }

        start = next;
    }

    chunks
}

fn load_manifest(path: &Path) -> Result<Option<Manifest>, String> {
    if !path.exists() {
        return Ok(None);
    }

    let file = File::open(path).map_err(|e| format!("Manifest open failed: {e}"))?;

    let manifest: Manifest =
        serde_json::from_reader(file).map_err(|e| format!("Manifest parse failed: {e}"))?;

    if manifest.version != MANIFEST_VERSION {
        return Err(format!(
            "Unsupported manifest version: {}",
            manifest.version
        ));
    }

    Ok(Some(manifest))
}

fn read_active_id(root: &Path) -> Result<Option<String>, String> {
    let pointer = root.join("State").join("active-generation.txt");

    if !pointer.exists() {
        return Ok(None);
    }

    let id =
        fs::read_to_string(pointer).map_err(|e| format!("Active generation read failed: {e}"))?;

    let id = id.trim().to_string();

    if id.is_empty() || id.contains('/') || id.contains('\\') || id.contains("..") {
        return Err("Invalid active generation ID".into());
    }

    Ok(Some(id))
}

fn load_active_manifest(root: &Path) -> Result<Option<(PathBuf, Manifest)>, String> {
    let Some(id) = read_active_id(root)? else {
        return Ok(None);
    };

    let generation_dir = root.join("Generations").join(&id);

    if !generation_dir.join("chunks.jsonl").exists() {
        return Err("Active generation chunks file is missing".into());
    }

    let manifest = load_manifest(&generation_dir.join("manifest.json"))?
        .ok_or("Active generation manifest is missing")?;

    if manifest.generation_id != id {
        return Err("Active generation ID mismatch".into());
    }

    Ok(Some((generation_dir, manifest)))
}

struct DigestWriter<W> {
    inner: W,
    hasher: Sha256,
}

impl<W: Write> Write for DigestWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn write_document_chunks(path: &Path, chunks: &[ChunkRecord]) -> Result<(u64, String), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Artifact path has no parent: {}", path.display()))?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("artifact"),
        Uuid::new_v4()
    ));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| format!("Artifact temporary create failed: {e}"))?;
    let mut writer = DigestWriter {
        inner: BufWriter::new(file),
        hasher: Sha256::new(),
    };

    for chunk in chunks {
        if let Err(error) = serde_json::to_writer(&mut writer, chunk) {
            drop(writer);
            let _ = fs::remove_file(&temporary);
            return Err(format!("Artifact serialization failed: {error}"));
        }
        if let Err(error) = writer.write_all(b"\n") {
            drop(writer);
            let _ = fs::remove_file(&temporary);
            return Err(format!("Artifact write failed: {error}"));
        }
    }

    if let Err(error) = writer.flush() {
        drop(writer);
        let _ = fs::remove_file(&temporary);
        return Err(format!("Artifact flush failed: {error}"));
    }
    if let Err(error) = writer.inner.get_ref().sync_all() {
        drop(writer);
        let _ = fs::remove_file(&temporary);
        return Err(format!("Document artifact durable flush failed: {error}"));
    }
    let size_bytes = match writer.inner.get_ref().metadata() {
        Ok(metadata) => metadata.len(),
        Err(error) => {
            drop(writer);
            let _ = fs::remove_file(&temporary);
            return Err(format!("Artifact metadata read failed: {error}"));
        }
    };
    let artifact_sha256 = hex::encode(writer.hasher.clone().finalize());
    drop(writer);
    replace_file(&temporary, path)
        .map_err(|error| format!("Artifact atomic publication failed: {error}"))?;
    Ok((size_bytes, artifact_sha256))
}

fn build_document(
    source: &Path,
    relative_path: &str,
    source_hash: &str,
    generation_dir: &Path,
) -> Result<(DocumentManifest, bool), String> {
    let (content, lossy_decoded, actual_source_hash) = read_source_text(source)?;
    if actual_source_hash != source_hash {
        return Err(format!(
            "Source changed between inventory scan and Extraction: {}",
            source.display()
        ));
    }

    let id = document_id(relative_path);

    let extension = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let size_bytes = fs::metadata(source).map_err(|e| e.to_string())?.len();

    let chunks: Vec<ChunkRecord> = split_content(&content)
        .into_iter()
        .enumerate()
        .map(|(index, content)| {
            let content_hash = sha256_string(&content);

            ChunkRecord {
                chunk_id: format!("{id}:{index}:{content_hash}"),
                document_id: id.clone(),
                source_path: relative_path.to_string(),
                extension: extension.clone(),
                source_size_bytes: size_bytes,
                chunk_index: index,
                content,
            }
        })
        .collect();

    let artifact = format!("documents/{id}.jsonl");
    let artifact_path = generation_dir.join(&artifact);

    let (artifact_size_bytes, artifact_sha256) = write_document_chunks(&artifact_path, &chunks)?;

    Ok((
        DocumentManifest {
            document_id: id,
            source_path: relative_path.to_string(),
            sha256: source_hash.to_string(),
            size_bytes,
            chunk_count: chunks.len(),
            artifact,
            lossy_decoded,
            artifact_size_bytes,
            validation_version: 1,
            artifact_sha256,
            artifact_verified_at: now_unix(),
        },
        lossy_decoded,
    ))
}

fn validate_generation(
    generation_dir: &Path,
    manifest: &mut Manifest,
) -> Result<(usize, bool), String> {
    let mut total = 0usize;
    let mut manifest_changed = false;

    for (manifest_id, document) in manifest.documents.iter_mut() {
        if manifest_id != &document.document_id {
            return Err(format!(
                "Manifest document identity mismatch: {manifest_id}"
            ));
        }
        let expected_artifact = format!("documents/{}.jsonl", document.document_id);
        if document.artifact != expected_artifact {
            return Err(format!(
                "Unexpected artifact path for {}",
                document.source_path
            ));
        }
        let artifact = generation_dir.join(&document.artifact);
        let metadata = fs::metadata(&artifact)
            .map_err(|e| format!("Missing artifact {}: {e}", document.source_path))?;
        let actual_size = metadata.len();

        // Immutable artifacts need no JSON parse on every Sync. A weekly SHA-256
        // audit detects same-size external modification without rereading every
        // artifact on every run.
        if document.validation_version >= 1
            && document.artifact_size_bytes == actual_size
            && !document.artifact_sha256.is_empty()
        {
            let audit_due = document.artifact_verified_at == 0
                || now_unix().saturating_sub(document.artifact_verified_at)
                    >= ARTIFACT_AUDIT_INTERVAL_SECS;
            if audit_due {
                let actual_hash = sha256_file(&artifact)?;
                if actual_hash != document.artifact_sha256 {
                    return Err(format!(
                        "Artifact SHA-256 integrity mismatch: {}",
                        document.source_path
                    ));
                }
                document.artifact_verified_at = now_unix();
                manifest_changed = true;
            }
            total = total
                .checked_add(document.chunk_count)
                .ok_or("Generation chunk count overflow")?;
            continue;
        }

        let file = File::open(&artifact).map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::with_capacity(4096);
        let mut line_number = 0usize;
        let mut count = 0usize;

        loop {
            line.clear();
            let bytes_read = reader
                .read_until(b'\n', &mut line)
                .map_err(|error| error.to_string())?;
            if bytes_read == 0 {
                break;
            }
            line_number += 1;
            let line_text = std::str::from_utf8(&line).map_err(|error| error.to_string())?;
            if line_text.trim().is_empty() {
                continue;
            }
            let chunk: ChunkRecord = serde_json::from_slice(&line).map_err(|e| {
                format!(
                    "Invalid chunk in {} line {}: {e}",
                    document.source_path, line_number
                )
            })?;
            let expected_id = format!(
                "{}:{}:{}",
                document.document_id,
                count,
                sha256_string(&chunk.content)
            );
            if chunk.chunk_id != expected_id
                || chunk.chunk_index != count
                || chunk.document_id != document.document_id
                || chunk.source_path != document.source_path
            {
                return Err(format!(
                    "Chunk ID integrity mismatch or metadata mismatch in {} line {}",
                    document.source_path,
                    line_number + 1
                ));
            }
            count += 1;
        }

        if count != document.chunk_count {
            return Err(format!("Chunk count mismatch in {}", document.source_path));
        }
        document.artifact_size_bytes = actual_size;
        document.artifact_sha256 = sha256_file(&artifact)?;
        document.artifact_verified_at = now_unix();
        document.validation_version = 1;
        manifest_changed = true;
        total = total
            .checked_add(count)
            .ok_or("Generation chunk count overflow")?;
    }
    Ok((total, manifest_changed))
}

fn write_aggregate(generation_dir: &Path, manifest: &Manifest) -> Result<(), String> {
    let output_path = generation_dir.join("chunks.jsonl");
    let temporary = generation_dir.join(format!(".chunks.{}.tmp", Uuid::new_v4()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| format!("Aggregate temporary create failed: {e}"))?;
    let mut writer = BufWriter::new(file);

    for document in manifest.documents.values() {
        let artifact = generation_dir.join(&document.artifact);
        let file = File::open(artifact).map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(file);
        let mut line = Vec::with_capacity(8192);
        loop {
            line.clear();
            let bytes_read = reader
                .read_until(b'\n', &mut line)
                .map_err(|error| format!("Aggregate artifact read failed: {error}"))?;
            if bytes_read == 0 {
                break;
            }
            let mut content_end = line.len();
            if content_end > 0 && line[content_end - 1] == b'\n' {
                content_end -= 1;
            }
            if content_end > 0 && line[content_end - 1] == b'\r' {
                content_end -= 1;
            }
            if std::str::from_utf8(&line[..content_end])
                .map(|value| !value.trim().is_empty())
                .unwrap_or(true)
            {
                writer
                    .write_all(&line[..content_end])
                    .map_err(|error| format!("Aggregate write failed: {error}"))?;
                writer
                    .write_all(b"\n")
                    .map_err(|error| format!("Aggregate newline write failed: {error}"))?;
            }
        }
    }

    writer.flush().map_err(|e| e.to_string())?;
    writer
        .get_ref()
        .sync_all()
        .map_err(|error| format!("Aggregate chunks durable flush failed: {error}"))?;
    drop(writer);
    replace_file(&temporary, &output_path)
        .map_err(|error| format!("Aggregate atomic publication failed: {error}"))?;
    Ok(())
}

/// Cross-process exclusive lease for the complete Knowledge build/activation
/// transaction. The OS releases no resources for this create-new lock file, so
/// the owner PID is checked and a dead owner's file is quarantined on next use.
#[derive(Debug, Serialize, Deserialize)]
struct KnowledgeBuildLockRecord {
    pid: u32,
    created_at_unix: u64,
    token: String,
}

pub struct KnowledgeBuildLock {
    path: PathBuf,
    token: String,
}

impl Drop for KnowledgeBuildLock {
    fn drop(&mut self) {
        let record = fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<KnowledgeBuildLockRecord>(&bytes).ok());
        if record.as_ref().map(|record| record.token.as_str()) == Some(self.token.as_str()) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Acquires a per-Knowledge-root lock shared by independent CRAI backend
/// processes. Existing locks owned by live processes are never stolen.
pub fn acquire_knowledge_build_lock(knowledge_root: &Path) -> Result<KnowledgeBuildLock, String> {
    let state_dir = knowledge_root.join("State");
    fs::create_dir_all(&state_dir)
        .map_err(|error| format!("Knowledge build lock directory creation failed: {error}"))?;
    let lock_path = state_dir.join("knowledge-build.lock");

    for _ in 0..4 {
        let token = Uuid::new_v4().to_string();
        let record = KnowledgeBuildLockRecord {
            pid: std::process::id(),
            created_at_unix: now_unix(),
            token: token.clone(),
        };
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let write_result = (|| {
                    let bytes = serde_json::to_vec(&record).map_err(|error| {
                        format!("Knowledge build lock serialization failed: {error}")
                    })?;
                    file.write_all(&bytes)
                        .map_err(|error| format!("Knowledge build lock write failed: {error}"))?;
                    file.sync_all()
                        .map_err(|error| format!("Knowledge build lock sync failed: {error}"))?;
                    Ok::<(), String>(())
                })();
                if let Err(error) = write_result {
                    drop(file);
                    let _ = fs::remove_file(&lock_path);
                    return Err(error);
                }
                return Ok(KnowledgeBuildLock {
                    path: lock_path,
                    token,
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let metadata = fs::metadata(&lock_path).map_err(|read_error| {
                    format!("Existing Knowledge build lock metadata unavailable: {read_error}")
                })?;
                let bytes = fs::read(&lock_path).map_err(|read_error| {
                    format!("Existing Knowledge build lock read failed: {read_error}")
                })?;
                let owner = serde_json::from_slice::<KnowledgeBuildLockRecord>(&bytes).ok();

                let stale = if let Some(owner) = owner.as_ref() {
                    if owner.pid == 0 || owner.token.trim().is_empty() {
                        return Err("Existing Knowledge build lock has invalid owner metadata; refusing to steal it".into());
                    }
                    !knowledge_build_process_is_running(owner.pid)?
                } else {
                    metadata
                        .modified()
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .map(|age| age >= std::time::Duration::from_secs(30))
                        .unwrap_or(false)
                };

                if !stale {
                    let owner_text = owner
                        .map(|record| format!("PID {}", record.pid))
                        .unwrap_or_else(|| "unknown owner".into());
                    return Err(format!("Knowledge build is already locked by {owner_text}"));
                }

                let quarantine =
                    state_dir.join(format!(".knowledge-build-stale-{}.lock", Uuid::new_v4()));
                match fs::rename(&lock_path, &quarantine) {
                    Ok(()) => {
                        fs::remove_file(&quarantine).map_err(|remove_error| {
                            format!("Stale Knowledge build lock cleanup failed: {remove_error}")
                        })?;
                    }
                    Err(rename_error) if rename_error.kind() == std::io::ErrorKind::NotFound => {
                        continue
                    }
                    Err(rename_error) => {
                        return Err(format!(
                            "Stale Knowledge build lock quarantine failed: {rename_error}"
                        ))
                    }
                }
            }
            Err(error) => return Err(format!("Knowledge build lock acquisition failed: {error}")),
        }
    }

    Err("Knowledge build lock changed repeatedly while acquiring it; retry the operation".into())
}

fn knowledge_build_process_is_running(_pid: u32) -> Result<bool, String> {
    #[cfg(windows)]
    {
        let filter = format!("PID eq {_pid}");
        let output = std::process::Command::new("tasklist")
            .args(["/FI", filter.as_str(), "/FO", "CSV", "/NH"])
            .output()
            .map_err(|error| {
                format!("Unable to inspect Knowledge build owner PID {_pid}: {error}")
            })?;
        if !output.status.success() {
            return Err(format!(
                "tasklist failed while inspecting Knowledge build owner PID {_pid}"
            ));
        }
        let output = String::from_utf8_lossy(&output.stdout);
        return Ok(output.lines().any(|line| {
            line.split(',')
                .nth(1)
                .map(|value| value.trim().trim_matches('"') == _pid.to_string())
                .unwrap_or(false)
        }));
    }

    #[cfg(not(windows))]
    Err(
        "Knowledge build lock recovery is supported only on Windows; refusing to steal the lock"
            .into(),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeMetadata {
    version: u32,
    resume_key: String,
    inventory_fingerprint: String,
    generation_id: String,
    source_root: String,
    mode: String,
    base_generation_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DocumentCheckpoint {
    source_sha256: String,
    document: DocumentManifest,
    lossy_decoded: bool,
    #[serde(default)]
    durability_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CheckpointJournalEntry {
    document_id: String,
    source_sha256: String,
    artifact_sha256: String,
    artifact_size_bytes: u64,
    committed_at_unix: u64,
}

struct CheckpointJournal {
    file: File,
    entries: BTreeMap<String, CheckpointJournalEntry>,
    pending: usize,
    batch_size: usize,
}

impl CheckpointJournal {
    fn open(path: &Path, batch_size: usize) -> Result<Self, String> {
        let parent = path.parent().ok_or("Checkpoint journal has no parent")?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("Checkpoint journal directory creation failed: {error}"))?;
        let mut entries = BTreeMap::new();
        let mut repair_to = None;
        let mut append_newline = false;

        // Stream the journal one record at a time. A large Knowledge corpus can
        // produce a substantial journal; reading the entire JSONL file into a
        // Vec duplicates that memory during every resume/recovery operation.
        if path.is_file() {
            let file = File::open(path)
                .map_err(|error| format!("Checkpoint journal read failed: {error}"))?;
            let mut reader = BufReader::new(file);
            let mut line = Vec::with_capacity(4096);
            let mut complete_bytes = 0u64;

            loop {
                line.clear();
                let bytes_read = reader
                    .read_until(b'\n', &mut line)
                    .map_err(|error| format!("Checkpoint journal read failed: {error}"))?;
                if bytes_read == 0 {
                    break;
                }

                let terminated = line.last() == Some(&b'\n');
                let record = if terminated {
                    &line[..line.len() - 1]
                } else {
                    line.as_slice()
                };

                if terminated {
                    if !record.iter().all(u8::is_ascii_whitespace) {
                        match serde_json::from_slice::<CheckpointJournalEntry>(record) {
                            Ok(entry) => {
                                entries.insert(entry.document_id.clone(), entry);
                            }
                            Err(error) => {
                                // A malformed complete record is not trusted. Its
                                // document will be reprocessed on the next build.
                                eprintln!("Ignoring invalid checkpoint journal record: {error}");
                            }
                        }
                    }
                    complete_bytes = complete_bytes.saturating_add(bytes_read as u64);
                    continue;
                }

                // A final record without a newline is recoverable only when its
                // JSON payload is complete. Otherwise truncate only this tail.
                match serde_json::from_slice::<CheckpointJournalEntry>(record) {
                    Ok(entry) => {
                        entries.insert(entry.document_id.clone(), entry);
                        append_newline = true;
                    }
                    Err(_) => repair_to = Some(complete_bytes),
                }
                break;
            }
        }

        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(path)
            .map_err(|error| format!("Checkpoint journal open failed: {error}"))?;
        if let Some(valid_len) = repair_to {
            file.set_len(valid_len)
                .and_then(|_| file.sync_all())
                .map_err(|error| format!("Checkpoint journal torn-tail repair failed: {error}"))?;
            eprintln!("Repaired torn checkpoint journal tail: valid_bytes={valid_len}");
        }
        file.seek(SeekFrom::End(0))
            .map_err(|error| format!("Checkpoint journal seek-to-end failed: {error}"))?;
        if append_newline {
            file.write_all(b"\n")
                .and_then(|_| file.flush())
                .and_then(|_| file.sync_all())
                .map_err(|error| {
                    format!("Checkpoint journal delimiter recovery failed: {error}")
                })?;
        }
        Ok(Self {
            file,
            entries,
            pending: 0,
            batch_size: batch_size.max(1),
        })
    }
    fn append(&mut self, checkpoint: &DocumentCheckpoint) -> Result<(), String> {
        let entry = CheckpointJournalEntry {
            document_id: checkpoint.document.document_id.clone(),
            source_sha256: checkpoint.source_sha256.clone(),
            artifact_sha256: checkpoint.document.artifact_sha256.clone(),
            artifact_size_bytes: checkpoint.document.artifact_size_bytes,
            committed_at_unix: now_unix(),
        };
        serde_json::to_writer(&mut self.file, &entry)
            .map_err(|error| format!("Checkpoint journal serialization failed: {error}"))?;
        self.file
            .write_all(b"\n")
            .map_err(|error| format!("Checkpoint journal append failed: {error}"))?;
        self.entries.insert(entry.document_id.clone(), entry);
        self.pending += 1;
        if self.pending >= self.batch_size {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<(), String> {
        if self.pending == 0 {
            return Ok(());
        }
        self.file
            .flush()
            .and_then(|_| self.file.sync_all())
            .map_err(|error| format!("Checkpoint journal group commit failed: {error}"))?;
        eprintln!(
            "Knowledge checkpoint journal group committed: records={}",
            self.pending
        );
        self.pending = 0;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SourceInventoryEntry {
    size_bytes: u64,
    modified_unix_nanos: Option<u64>,
    sha256: String,
    verified_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SourceInventoryCache {
    version: u32,
    source_root: String,
    #[serde(default)]
    entries: BTreeMap<String, SourceInventoryEntry>,
}

fn write_json_atomically<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Checkpoint path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Checkpoint directory creation failed: {error}"))?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("checkpoint"),
        Uuid::new_v4()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("Checkpoint temporary file creation failed: {error}"))?;
    if let Err(error) = serde_json::to_writer(&mut file, value) {
        drop(file);
        let _ = fs::remove_file(&temporary);
        return Err(format!("Checkpoint serialization failed: {error}"));
    }
    if let Err(error) = file.write_all(b"\n") {
        drop(file);
        let _ = fs::remove_file(&temporary);
        return Err(format!("Checkpoint write failed: {error}"));
    }
    file.flush()
        .map_err(|error| format!("Checkpoint flush failed: {error}"))?;
    file.sync_all()
        .map_err(|error| format!("Checkpoint durable flush failed: {error}"))?;
    drop(file);
    replace_file(&temporary, path)
        .map_err(|error| format!("Atomic checkpoint publication failed: {error}"))
}

fn write_checkpoint_atomically_unflushed<T: Serialize>(
    path: &Path,
    value: &T,
) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("Checkpoint path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Checkpoint directory creation failed: {error}"))?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("checkpoint"),
        Uuid::new_v4()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("Checkpoint temporary file creation failed: {error}"))?;
    if let Err(error) = serde_json::to_writer(&mut file, value) {
        drop(file);
        let _ = fs::remove_file(&temporary);
        return Err(format!("Checkpoint serialization failed: {error}"));
    }
    if let Err(error) = file.write_all(b"\n") {
        drop(file);
        let _ = fs::remove_file(&temporary);
        return Err(format!("Checkpoint write failed: {error}"));
    }
    file.flush()
        .map_err(|error| format!("Checkpoint flush failed: {error}"))?;
    drop(file);
    replace_file(&temporary, path)
        .map_err(|error| format!("Atomic checkpoint publication failed: {error}"))
}

fn load_document_checkpoint(
    checkpoint_dir: &Path,
    document_id: &str,
    source_path: &str,
    source_hash: &str,
    generation_dir: &Path,
    journal_entries: &BTreeMap<String, CheckpointJournalEntry>,
) -> Result<Option<DocumentCheckpoint>, String> {
    let checkpoint_path = checkpoint_dir.join(format!("{document_id}.json"));
    if !checkpoint_path.is_file() {
        return Ok(None);
    }
    let checkpoint: DocumentCheckpoint = match fs::read(&checkpoint_path)
        .map_err(|error| format!("Document checkpoint read failed: {error}"))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|error| format!("Document checkpoint parse failed: {error}"))
        }) {
        Ok(checkpoint) => checkpoint,
        Err(error) => {
            eprintln!(
                "Ignoring invalid document checkpoint {}: {error}",
                checkpoint_path.display()
            );
            let _ = fs::remove_file(&checkpoint_path);
            return Ok(None);
        }
    };

    let expected_artifact = format!("documents/{document_id}.jsonl");
    if checkpoint.source_sha256 != source_hash
        || checkpoint.document.sha256 != source_hash
        || checkpoint.document.document_id != document_id
        || checkpoint.document.source_path != source_path
        || checkpoint.document.artifact != expected_artifact
    {
        return Ok(None);
    }

    let artifact_path = generation_dir.join(&checkpoint.document.artifact);
    if !artifact_path.is_file() {
        return Ok(None);
    }
    let actual_size = fs::metadata(&artifact_path)
        .map_err(|error| format!("Checkpoint artifact metadata read failed: {error}"))?
        .len();
    if checkpoint.durability_version >= 1
        && !journal_entries.get(document_id).is_some_and(|entry| {
            entry.source_sha256 == checkpoint.source_sha256
                && entry.artifact_sha256 == checkpoint.document.artifact_sha256
                && entry.artifact_size_bytes == checkpoint.document.artifact_size_bytes
        })
    {
        return Ok(None);
    }
    if checkpoint.document.validation_version >= 1
        && checkpoint.document.artifact_size_bytes == actual_size
        && !checkpoint.document.artifact_sha256.is_empty()
    {
        let audit_due = checkpoint.document.artifact_verified_at == 0
            || now_unix().saturating_sub(checkpoint.document.artifact_verified_at)
                >= ARTIFACT_AUDIT_INTERVAL_SECS;
        if !audit_due {
            return Ok(Some(checkpoint));
        }
        let actual_hash = sha256_file(&artifact_path)?;
        if actual_hash != checkpoint.document.artifact_sha256 {
            return Ok(None);
        }
        let mut checkpoint = checkpoint;
        checkpoint.document.artifact_verified_at = now_unix();
        write_json_atomically(&checkpoint_path, &checkpoint)?;
        return Ok(Some(checkpoint));
    }

    // Upgrade older checkpoints after one full structural audit.
    let file = File::open(&artifact_path)
        .map_err(|error| format!("Checkpoint artifact open failed: {error}"))?;
    let reader = BufReader::new(file);
    let mut count = 0usize;
    for line in reader.lines() {
        let line = line.map_err(|error| format!("Checkpoint artifact read failed: {error}"))?;
        let chunk: ChunkRecord = match serde_json::from_str(&line) {
            Ok(chunk) => chunk,
            Err(_) => return Ok(None),
        };
        let expected_chunk_id = format!(
            "{}:{}:{}",
            document_id,
            count,
            sha256_string(&chunk.content)
        );
        if chunk.document_id != document_id
            || chunk.source_path != source_path
            || chunk.chunk_index != count
            || chunk.chunk_id != expected_chunk_id
        {
            return Ok(None);
        }
        count += 1;
    }
    if count != checkpoint.document.chunk_count {
        return Ok(None);
    }
    let mut checkpoint = checkpoint;
    checkpoint.document.artifact_size_bytes = actual_size;
    checkpoint.document.artifact_sha256 = sha256_file(&artifact_path)?;
    checkpoint.document.artifact_verified_at = now_unix();
    checkpoint.document.validation_version = 1;
    checkpoint.durability_version = 0;
    write_json_atomically(&checkpoint_path, &checkpoint)?;
    Ok(Some(checkpoint))
}

fn source_inventory_fingerprint(
    source_root: &Path,
    files: &[(PathBuf, String)],
    mode: &str,
    base_generation_id: Option<&str>,
) -> Result<String, String> {
    let canonical_root = fs::canonicalize(source_root)
        .map_err(|error| format!("Knowledge source root canonicalization failed: {error}"))?;
    let mut hasher = Sha256::new();
    hasher.update(canonical_root.to_string_lossy().as_bytes());
    hasher.update([0]);
    hasher.update(mode.as_bytes());
    hasher.update([0]);
    hasher.update(
        base_generation_id
            .unwrap_or("no-active-generation")
            .as_bytes(),
    );
    hasher.update([0]);
    for (path, hash) in files {
        let relative = path
            .strip_prefix(source_root)
            .map_err(|error| format!("Source inventory path mismatch: {error}"))?;
        hasher.update(relative.to_string_lossy().replace('\\', "/").as_bytes());
        hasher.update([0]);
        hasher.update(hash.as_bytes());
        hasher.update([0]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn source_resume_key(
    source_root: &Path,
    mode: &str,
    base_generation_id: Option<&str>,
) -> Result<String, String> {
    let canonical_root = fs::canonicalize(source_root)
        .map_err(|error| format!("Knowledge source root canonicalization failed: {error}"))?;
    let mut hasher = Sha256::new();
    hasher.update(canonical_root.to_string_lossy().as_bytes());
    hasher.update([0]);
    hasher.update(mode.as_bytes());
    hasher.update([0]);
    hasher.update(
        base_generation_id
            .unwrap_or("no-active-generation")
            .as_bytes(),
    );
    Ok(hex::encode(hasher.finalize()))
}

fn stats_for_published_generation(
    generation_dir: &Path,
    manifest: &Manifest,
    files: &[(PathBuf, String)],
    source_root: &Path,
    previous_docs: Option<&BTreeMap<String, DocumentManifest>>,
) -> Result<PipelineStats, String> {
    if manifest.documents.len() != files.len() {
        return Err("Published Generation source inventory does not match current sources".into());
    }
    let validation_started = std::time::Instant::now();
    let mut validated_manifest = manifest.clone();
    let (total_chunks, manifest_changed) =
        validate_generation(generation_dir, &mut validated_manifest)?;
    let validation_elapsed_ms = validation_started.elapsed().as_millis() as u64;
    if manifest_changed {
        write_json_atomically(&generation_dir.join("manifest.json"), &validated_manifest)?;
    }
    let mut stats = PipelineStats {
        generation_id: manifest.generation_id.clone(),
        scanned: 0,
        added: 0,
        modified: 0,
        unchanged: 0,
        deleted: 0,
        resumed_documents: files.len(),
        total_chunks,
        lossy_decoded_files: 0,
        decode_warnings: Vec::new(),
        reused_active_generation: false,
        source_bytes: manifest
            .documents
            .values()
            .map(|document| document.size_bytes)
            .sum(),
        source_hash_bytes_read: 0,
        hash_cache_hits: 0,
        hash_cache_misses: 0,
        inventory_elapsed_ms: 0,
        extraction_elapsed_ms: 0,
        validation_elapsed_ms,
        extraction_reused: true,
        aggregate_elapsed_ms: 0,
        aggregate_written: false,
        artifact_bytes: manifest
            .documents
            .values()
            .map(|document| document.artifact_size_bytes)
            .sum(),
        total_elapsed_ms: 0,
    };
    for (source, source_hash) in files {
        let relative = source
            .strip_prefix(source_root)
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        let id = document_id(&relative);
        let document = manifest
            .documents
            .get(&id)
            .ok_or_else(|| format!("Published Generation is missing source: {relative}"))?;
        if document.sha256 != *source_hash {
            return Err(format!(
                "Published Generation source hash mismatch: {relative}"
            ));
        }
        stats.scanned += 1;
        match previous_docs.and_then(|documents| documents.get(&id)) {
            Some(previous) if previous.sha256 == *source_hash => stats.unchanged += 1,
            Some(_) => stats.modified += 1,
            None => stats.added += 1,
        }
        if document.lossy_decoded {
            stats.lossy_decoded_files += 1;
            stats.decode_warnings.push(format!(
                "Decoded with an encoding warning: {relative}; {}",
                encoding_failure_diagnostic(source)
            ));
        }
    }
    if let Some(previous_docs) = previous_docs {
        stats.deleted = previous_docs
            .keys()
            .filter(|id| !manifest.documents.contains_key(*id))
            .count();
    }
    Ok(stats)
}

#[derive(Debug, Clone, Copy)]
enum DocumentProcessStatus {
    Added,
    Modified,
    Unchanged,
}

fn knowledge_worker_count() -> usize {
    let available = std::thread::available_parallelism()
        .map(|value| value.get())
        .unwrap_or(4);
    std::env::var("CRAI_KNOWLEDGE_WORKERS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(available)
        .min(available)
}

fn process_source_document(
    source: &Path,
    source_root: &Path,
    source_hash: &str,
    previous_docs: Option<&BTreeMap<String, DocumentManifest>>,
    previous_dir: Option<&Path>,
    generation_dir: &Path,
    checkpoint_dir: &Path,
    journal: &Arc<Mutex<CheckpointJournal>>,
    journal_entries: &BTreeMap<String, CheckpointJournalEntry>,
) -> Result<(String, DocumentManifest, DocumentProcessStatus, bool, bool), String> {
    let relative = source
        .strip_prefix(source_root)
        .map_err(|error| error.to_string())?
        .to_string_lossy()
        .replace('\\', "/");
    let id = document_id(&relative);
    let old = previous_docs.and_then(|documents| documents.get(&id));

    if let Some(checkpoint) = load_document_checkpoint(
        checkpoint_dir,
        &id,
        &relative,
        source_hash,
        generation_dir,
        journal_entries,
    )? {
        let status = if old.is_some_and(|document| document.sha256 == source_hash) {
            DocumentProcessStatus::Unchanged
        } else if old.is_some() {
            DocumentProcessStatus::Modified
        } else {
            DocumentProcessStatus::Added
        };
        return Ok((
            id,
            checkpoint.document,
            status,
            checkpoint.lossy_decoded,
            true,
        ));
    }

    let (document, lossy) = if let Some(old) = old.filter(|document| document.sha256 == source_hash)
    {
        let old_dir = previous_dir.ok_or("Previous generation directory unavailable")?;
        let old_artifact = old_dir.join(&old.artifact);
        let new_artifact = generation_dir.join(&old.artifact);
        if !old_artifact.is_file() {
            return Err(format!("Previous artifact missing: {}", old.source_path));
        }
        if new_artifact.exists() {
            fs::remove_file(&new_artifact)
                .map_err(|error| format!("Stale staging artifact removal failed: {error}"))?;
        }
        if fs::hard_link(&old_artifact, &new_artifact).is_err() {
            // Cross-volume or unsupported-filesystem fallback.
            fs::copy(&old_artifact, &new_artifact).map_err(|error| {
                format!("Artifact reuse failed for {}: {error}", old.source_path)
            })?;
            File::open(&new_artifact)
                .and_then(|file| file.sync_all())
                .map_err(|error| format!("Copied artifact durable flush failed: {error}"))?;
        }
        let mut reused = old.clone();
        reused.artifact_size_bytes = fs::metadata(&new_artifact)
            .map_err(|error| format!("Reused artifact metadata failed: {error}"))?
            .len();
        (reused, old.lossy_decoded)
    } else {
        build_document(source, &relative, source_hash, generation_dir)?
    };

    // build_document verifies the content hash from the same byte buffer it decodes.
    // Unchanged artifacts are reused against the hash captured by the inventory scan.

    let checkpoint = DocumentCheckpoint {
        source_sha256: source_hash.to_string(),
        document: document.clone(),
        lossy_decoded: lossy,
        durability_version: 1,
    };
    write_checkpoint_atomically_unflushed(&checkpoint_dir.join(format!("{id}.json")), &checkpoint)?;
    journal
        .lock()
        .map_err(|_| "Checkpoint journal lock poisoned".to_string())?
        .append(&checkpoint)?;

    let status = if old.is_some_and(|document| document.sha256 == source_hash) {
        DocumentProcessStatus::Unchanged
    } else if old.is_some() {
        DocumentProcessStatus::Modified
    } else {
        DocumentProcessStatus::Added
    };
    Ok((id, document, status, lossy, false))
}

pub fn build_generation(
    source_root: &Path,
    knowledge_root: &Path,
    mode: BuildMode,
) -> Result<PipelineStats, String> {
    if !source_root.is_dir() {
        return Err(format!(
            "Source directory not found: {}",
            source_root.display()
        ));
    }

    let archive_stats = crate::archive_ingest::ingest_root_archives(knowledge_root, source_root)?;
    if archive_stats.archives_seen > 0 {
        eprintln!(
            "Knowledge ZIP ingestion: seen={} extracted={} skipped={} files_written={} files_replaced={}",
            archive_stats.archives_seen,
            archive_stats.archives_extracted,
            archive_stats.archives_skipped,
            archive_stats.files_written,
            archive_stats.files_replaced
        );
    }

    let total_started = std::time::Instant::now();
    let inventory_started = std::time::Instant::now();
    let active = load_active_manifest(knowledge_root)?;
    let previous = match mode {
        BuildMode::Incremental => active,
        BuildMode::FullRebuild => None,
    };
    let previous_docs = previous.as_ref().map(|(_, manifest)| &manifest.documents);
    let previous_dir = previous.as_ref().map(|(directory, _)| directory.as_path());
    // The active generation is part of the build identity even for FullRebuild.
    // This makes a retry idempotent before activation while allowing an explicit
    // later FullRebuild to create a fresh Generation after activation.
    let base_generation_id = read_active_id(knowledge_root)?;

    let generations_root = knowledge_root.join("Generations");
    fs::create_dir_all(&generations_root)
        .map_err(|error| format!("Generations directory creation failed: {error}"))?;

    let mut sources = Vec::new();
    for entry in WalkDir::new(source_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| source_filter::should_visit(entry, source_root))
    {
        let entry = entry.map_err(|error| format!("Source scan failed: {error}"))?;
        if entry.file_type().is_file() {
            let path = entry.into_path();
            if is_supported(&path) && !is_metadata(&path) {
                sources.push(path);
            }
        }
    }
    sources.sort();

    // Reuse cached source digests only while size and modification timestamp
    // are unchanged. Every entry is forcibly rehashed at least once per week.
    // Set CRAI_KNOWLEDGE_FORCE_HASH=1 to bypass this optimization for an audit.
    let canonical_source_root = fs::canonicalize(source_root)
        .map_err(|error| format!("Knowledge source root canonicalization failed: {error}"))?
        .to_string_lossy()
        .into_owned();
    let cache_path = knowledge_root.join("State").join("source-inventory.json");
    let mut source_cache = if cache_path.is_file() {
        match fs::read(&cache_path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                serde_json::from_slice::<SourceInventoryCache>(&bytes)
                    .map_err(|error| error.to_string())
            }) {
            Ok(cache) if cache.version == 1 && cache.source_root == canonical_source_root => cache,
            Ok(_) => SourceInventoryCache {
                version: 1,
                source_root: canonical_source_root.clone(),
                entries: BTreeMap::new(),
            },
            Err(error) => {
                eprintln!("Ignoring invalid Source Inventory Cache: {error}");
                SourceInventoryCache {
                    version: 1,
                    source_root: canonical_source_root.clone(),
                    entries: BTreeMap::new(),
                }
            }
        }
    } else {
        SourceInventoryCache {
            version: 1,
            source_root: canonical_source_root.clone(),
            entries: BTreeMap::new(),
        }
    };
    let force_hash = matches!(mode, BuildMode::FullRebuild)
        || std::env::var("CRAI_KNOWLEDGE_FORCE_HASH")
            .is_ok_and(|value| matches!(value.as_str(), "1" | "true" | "TRUE"));
    let now = now_unix();
    let mut files = Vec::with_capacity(sources.len());
    let mut sources_to_hash = Vec::new();
    let mut next_cache_entries = BTreeMap::new();
    let mut reused_hashes = 0usize;
    let mut source_bytes_total = 0u64;

    for source in &sources {
        let metadata = fs::metadata(source).map_err(|error| {
            format!(
                "Source metadata read failed for {}: {error}",
                source.display()
            )
        })?;
        source_bytes_total = source_bytes_total.saturating_add(metadata.len());
        let relative = source
            .strip_prefix(source_root)
            .map_err(|error| error.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        let modified_unix_nanos = metadata_modified_unix_nanos(&metadata);
        let cached = source_cache.entries.get(&relative);
        let reusable = !force_hash
            && modified_unix_nanos.is_some()
            && cached.is_some_and(|entry| {
                entry.size_bytes == metadata.len()
                    && entry.modified_unix_nanos == modified_unix_nanos
                    && !entry.sha256.is_empty()
                    && now.saturating_sub(entry.verified_at_unix) < ARTIFACT_AUDIT_INTERVAL_SECS
            });

        if reusable {
            let entry = cached.expect("reusable cache entry must exist").clone();
            files.push((source.clone(), entry.sha256.clone()));
            next_cache_entries.insert(relative, entry);
            reused_hashes += 1;
        } else {
            sources_to_hash.push((
                source.clone(),
                relative,
                metadata.len(),
                modified_unix_nanos,
            ));
        }
    }

    let source_hash_bytes_read = sources_to_hash
        .iter()
        .fold(0u64, |total, (_, _, size, _)| total.saturating_add(*size));
    let hash_cache_misses = sources_to_hash.len();
    let hash_workers = knowledge_worker_count().min(sources_to_hash.len().max(1));
    let next_hash = AtomicUsize::new(0);
    let mut hashed_sources = Vec::with_capacity(sources_to_hash.len());
    std::thread::scope(|scope| -> Result<(), String> {
        let mut workers = Vec::with_capacity(hash_workers);
        for _ in 0..hash_workers {
            workers.push(scope.spawn(
                || -> Result<Vec<(usize, Result<String, String>)>, String> {
                    let mut local_results = Vec::new();
                    loop {
                        let index = next_hash.fetch_add(1, Ordering::Relaxed);
                        let Some((source, _, size_bytes, modified_unix_nanos)) =
                            sources_to_hash.get(index)
                        else {
                            break;
                        };
                        local_results.push((
                            index,
                            sha256_source_snapshot(source, *size_bytes, *modified_unix_nanos),
                        ));
                    }
                    Ok(local_results)
                },
            ));
        }
        for worker in workers {
            let mut local_results = worker
                .join()
                .map_err(|_| "Knowledge hash worker panicked".to_string())??;
            hashed_sources.append(&mut local_results);
        }
        Ok(())
    })?;

    // Worker-local result buffers avoid one contended Mutex acquisition and
    // PathBuf/String clone pair per file. Restore inventory order before pairing
    // hashes with their owned source metadata.
    hashed_sources.sort_unstable_by_key(|(index, _)| *index);
    let hashes_computed = sources_to_hash.len();
    if hashed_sources.len() != sources_to_hash.len() {
        return Err("Knowledge hash worker result count mismatch".into());
    }
    for (
        expected_index,
        ((source, relative, size_bytes, modified_unix_nanos), (actual_index, hash_result)),
    ) in sources_to_hash.into_iter().zip(hashed_sources).enumerate()
    {
        if expected_index != actual_index {
            return Err("Knowledge hash worker result index mismatch".into());
        }
        let sha256 = hash_result?;
        next_cache_entries.insert(
            relative,
            SourceInventoryEntry {
                size_bytes,
                modified_unix_nanos,
                sha256: sha256.clone(),
                verified_at_unix: now,
            },
        );
        files.push((source, sha256));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let cache_changed =
        hashes_computed != 0 || source_cache.entries.len() != next_cache_entries.len();
    source_cache.entries = next_cache_entries;
    if cache_changed {
        write_json_atomically(&cache_path, &source_cache)?;
    }
    let inventory_elapsed_ms = inventory_started.elapsed().as_millis() as u64;
    eprintln!(
        "Knowledge inventory complete: files={}, hashes_computed={}, hashes_reused={}, elapsed_ms={}",
        files.len(),
        hashes_computed,
        reused_hashes,
        inventory_started.elapsed().as_millis()
    );

    if matches!(mode, BuildMode::Incremental) {
        if let Some((active_dir, active_manifest)) = previous.as_ref() {
            let inventory_unchanged = active_manifest.documents.len() == files.len()
                && files.iter().all(|(source, source_hash)| {
                    source
                        .strip_prefix(source_root)
                        .ok()
                        .map(|relative| {
                            let relative = relative.to_string_lossy().replace('\\', "/");
                            let id = document_id(&relative);
                            active_manifest.documents.get(&id).is_some_and(|document| {
                                document.source_path == relative && document.sha256 == *source_hash
                            })
                        })
                        .unwrap_or(false)
                });
            if inventory_unchanged {
                let mut stats = stats_for_published_generation(
                    active_dir,
                    active_manifest,
                    &files,
                    source_root,
                    Some(&active_manifest.documents),
                )?;
                stats.resumed_documents = 0;
                stats.reused_active_generation = true;
                stats.source_bytes = source_bytes_total;
                stats.source_hash_bytes_read = source_hash_bytes_read;
                stats.hash_cache_hits = reused_hashes;
                stats.hash_cache_misses = hash_cache_misses;
                stats.inventory_elapsed_ms = inventory_elapsed_ms;
                stats.total_elapsed_ms = total_started.elapsed().as_millis() as u64;
                eprintln!(
                    "Knowledge incremental Sync no-op: generation={}, unchanged={}, chunks={}",
                    stats.generation_id, stats.unchanged, stats.total_chunks
                );
                return Ok(stats);
            }
        }
    }

    let mode_name = match mode {
        BuildMode::Incremental => "incremental",
        BuildMode::FullRebuild => "full-rebuild",
    };
    let inventory_fingerprint = source_inventory_fingerprint(
        source_root,
        &files,
        mode_name,
        base_generation_id.as_deref(),
    )?;
    let resume_key = source_resume_key(source_root, mode_name, base_generation_id.as_deref())?;
    let generation_id = format!("generation-{inventory_fingerprint}");
    let published_generation_dir = generations_root.join(&generation_id);

    // If the process died after publishing Extraction but before Embedding or
    // Activation, reuse the already validated immutable Generation.
    if published_generation_dir.is_dir() {
        let manifest = load_manifest(&published_generation_dir.join("manifest.json"))?
            .ok_or("Published resumable Generation manifest is missing")?;
        if manifest.generation_id != generation_id {
            return Err("Published resumable Generation identity mismatch".into());
        }
        let mut stats = stats_for_published_generation(
            &published_generation_dir,
            &manifest,
            &files,
            source_root,
            previous_docs,
        )?;
        stats.source_bytes = source_bytes_total;
        stats.source_hash_bytes_read = source_hash_bytes_read;
        stats.hash_cache_hits = reused_hashes;
        stats.hash_cache_misses = hash_cache_misses;
        stats.inventory_elapsed_ms = inventory_elapsed_ms;
        stats.total_elapsed_ms = total_started.elapsed().as_millis() as u64;
        eprintln!(
            "Knowledge Extraction resumed from published Generation: generation={}, documents={}, chunks={}",
            generation_id, stats.resumed_documents, stats.total_chunks
        );
        return Ok(stats);
    }

    // Unlike legacy .staging-generation-* directories, resumable staging
    // directories are deliberately excluded from age-based cleanup.
    let generation_dir = generations_root.join(format!(".resume-generation-{resume_key}"));
    let documents_dir = generation_dir.join("documents");
    let checkpoint_dir = generation_dir.join(".resume").join("documents");
    fs::create_dir_all(&documents_dir)
        .map_err(|error| format!("Generation staging directory creation failed: {error}"))?;
    fs::create_dir_all(&checkpoint_dir)
        .map_err(|error| format!("Document checkpoint directory creation failed: {error}"))?;

    let canonical_root = fs::canonicalize(source_root)
        .map_err(|error| format!("Knowledge source root canonicalization failed: {error}"))?
        .to_string_lossy()
        .into_owned();
    let metadata_path = generation_dir.join("resume.json");
    let expected_metadata = ResumeMetadata {
        version: 1,
        resume_key: resume_key.clone(),
        inventory_fingerprint: inventory_fingerprint.clone(),
        generation_id: generation_id.clone(),
        source_root: canonical_root,
        mode: mode_name.to_string(),
        base_generation_id: base_generation_id.clone(),
    };
    if metadata_path.is_file() {
        let existing: ResumeMetadata = serde_json::from_slice(
            &fs::read(&metadata_path)
                .map_err(|error| format!("Generation resume metadata read failed: {error}"))?,
        )
        .map_err(|error| format!("Generation resume metadata parse failed: {error}"))?;
        if existing.version != 1
            || existing.resume_key != expected_metadata.resume_key
            || existing.source_root != expected_metadata.source_root
            || existing.mode != expected_metadata.mode
            || existing.base_generation_id != expected_metadata.base_generation_id
        {
            return Err("Existing staging Generation belongs to a different Sync identity".into());
        }
        if existing.inventory_fingerprint != expected_metadata.inventory_fingerprint
            || existing.generation_id != expected_metadata.generation_id
        {
            // The source inventory changed between attempts. Keep the staging
            // directory and all per-document checkpoints; each checkpoint is
            // independently revalidated against the current source SHA-256.
            write_json_atomically(&metadata_path, &expected_metadata)?;
        }
    } else {
        write_json_atomically(&metadata_path, &expected_metadata)?;
    }

    let extraction_started = std::time::Instant::now();
    let checkpoint_journal = Arc::new(Mutex::new(CheckpointJournal::open(
        &generation_dir
            .join(".resume")
            .join("checkpoint-journal.jsonl"),
        CHECKPOINT_JOURNAL_BATCH_SIZE,
    )?));
    let journal_entries = checkpoint_journal
        .lock()
        .map_err(|_| "Checkpoint journal lock poisoned".to_string())?
        .entries
        .clone();
    let worker_count = knowledge_worker_count().min(files.len().max(1));
    let next_file = AtomicUsize::new(0);
    let processed = Mutex::new(Vec::with_capacity(files.len()));
    eprintln!(
        "Knowledge extraction started: files={}, workers={}, mode={}, resumed_stage={}",
        files.len(),
        worker_count,
        mode_name,
        generation_dir.display()
    );

    let worker_result = std::thread::scope(|scope| -> Result<(), String> {
        let mut workers = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            workers.push(scope.spawn(|| -> Result<(), String> {
                loop {
                    let index = next_file.fetch_add(1, Ordering::Relaxed);
                    let Some((source, source_hash)) = files.get(index) else {
                        break;
                    };
                    let result = process_source_document(
                        source,
                        source_root,
                        source_hash,
                        previous_docs,
                        previous_dir,
                        &generation_dir,
                        &checkpoint_dir,
                        &checkpoint_journal,
                        &journal_entries,
                    );
                    processed
                        .lock()
                        .map_err(|_| "Knowledge worker result lock poisoned".to_string())?
                        .push(result);
                }
                Ok(())
            }));
        }
        for worker in workers {
            worker
                .join()
                .map_err(|_| "Knowledge extraction worker panicked".to_string())??;
        }
        Ok(())
    });
    let journal_flush_result = checkpoint_journal
        .lock()
        .map_err(|_| "Checkpoint journal lock poisoned".to_string())?
        .flush();
    worker_result?;
    journal_flush_result?;

    // The journal owns an open file handle inside the staging directory.
    // Flush alone is insufficient on Windows: the directory cannot be renamed
    // while that handle remains open without FILE_SHARE_DELETE. All workers
    // have joined above, so releasing the final Arc now is safe and preserves
    // the durable checkpoint contents before Generation publication.
    drop(checkpoint_journal);

    eprintln!(
        "Knowledge extraction workers complete: files={}, elapsed_ms={}",
        files.len(),
        extraction_started.elapsed().as_millis()
    );
    let processed = processed
        .into_inner()
        .map_err(|_| "Knowledge worker result lock poisoned".to_string())?;
    let mut manifest = Manifest {
        version: MANIFEST_VERSION,
        generation_id: generation_id.clone(),
        created_at: now_unix(),
        documents: BTreeMap::new(),
    };
    let mut stats = PipelineStats {
        generation_id: generation_id.clone(),
        scanned: 0,
        added: 0,
        modified: 0,
        unchanged: 0,
        deleted: 0,
        resumed_documents: 0,
        total_chunks: 0,
        lossy_decoded_files: 0,
        decode_warnings: Vec::new(),
        reused_active_generation: false,
        source_bytes: source_bytes_total,
        source_hash_bytes_read,
        hash_cache_hits: reused_hashes,
        hash_cache_misses,
        inventory_elapsed_ms,
        extraction_elapsed_ms: extraction_started.elapsed().as_millis() as u64,
        validation_elapsed_ms: 0,
        extraction_reused: false,
        aggregate_elapsed_ms: 0,
        aggregate_written: false,
        artifact_bytes: 0,
        total_elapsed_ms: 0,
    };

    for result in processed {
        let (id, document, status, lossy, resumed) = result?;
        stats.scanned += 1;
        if resumed {
            stats.resumed_documents += 1;
        }
        match status {
            DocumentProcessStatus::Added => stats.added += 1,
            DocumentProcessStatus::Modified => stats.modified += 1,
            DocumentProcessStatus::Unchanged => stats.unchanged += 1,
        }
        if lossy {
            stats.lossy_decoded_files += 1;
            stats.decode_warnings.push(format!(
                "Decoded with an encoding warning: {}; {}",
                document.source_path,
                encoding_failure_diagnostic(source_root.join(&document.source_path).as_path())
            ));
        }
        manifest.documents.insert(id, document);
    }

    if let Some(previous_docs) = previous_docs {
        stats.deleted = previous_docs
            .keys()
            .filter(|id| !manifest.documents.contains_key(*id))
            .count();
    }

    let validation_started = std::time::Instant::now();
    stats.total_chunks = validate_generation(&generation_dir, &mut manifest)?.0;
    stats.validation_elapsed_ms = validation_started.elapsed().as_millis() as u64;
    stats.artifact_bytes = manifest.documents.values().fold(0u64, |total, document| {
        total.saturating_add(document.artifact_size_bytes)
    });
    eprintln!(
        "Knowledge generation validation complete: chunks={}, elapsed_ms={}",
        stats.total_chunks,
        validation_started.elapsed().as_millis()
    );
    write_json_atomically(&generation_dir.join("manifest.json"), &manifest)?;
    let aggregate_started = std::time::Instant::now();
    write_aggregate(&generation_dir, &manifest)?;
    stats.aggregate_elapsed_ms = aggregate_started.elapsed().as_millis() as u64;
    stats.aggregate_written = true;
    eprintln!(
        "Knowledge aggregate write complete: elapsed_ms={}",
        aggregate_started.elapsed().as_millis()
    );

    let aggregate = generation_dir.join("chunks.jsonl");
    if !aggregate.exists() {
        return Err("Aggregate chunks file was not created".into());
    }

    if published_generation_dir.exists() {
        return Err(format!(
            "Refusing to replace existing Generation: {}",
            published_generation_dir.display()
        ));
    }
    // Windows security scanners and indexers can briefly hold a handle while
    // the completed staging directory is being published. Retry only transient
    // access-denied failures; never delete or overwrite either generation.
    let publication_result = {
        #[cfg(windows)]
        {
            let mut result = fs::rename(&generation_dir, &published_generation_dir);
            for retry in 0..5 {
                if !result
                    .as_ref()
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied)
                {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(25_u64 << retry));
                result = fs::rename(&generation_dir, &published_generation_dir);
            }
            result
        }
        #[cfg(not(windows))]
        {
            fs::rename(&generation_dir, &published_generation_dir)
        }
    };
    publication_result
        .map_err(|error| format!("Generation staging publication failed: {error}"))?;

    // Checkpoints are no longer needed once the immutable Generation has been
    // atomically published. Cleanup is best-effort and never affects activation.
    if let Err(error) = fs::remove_dir_all(published_generation_dir.join(".resume")) {
        if error.kind() != std::io::ErrorKind::NotFound {
            eprintln!("Published Generation checkpoint cleanup deferred: {error}");
        }
    }
    let _ = fs::remove_file(published_generation_dir.join("resume.json"));

    stats.total_elapsed_ms = total_started.elapsed().as_millis() as u64;
    eprintln!(
        "Knowledge extraction complete: generation={}, scanned={}, resumed={}, chunks={}, source_bytes={}, hash_bytes_read={}, cache_hits={}, cache_misses={}, artifact_bytes={}, inventory_ms={}, extraction_ms={}, validation_ms={}, aggregate_ms={}, total_ms={}",
        stats.generation_id, stats.scanned, stats.resumed_documents, stats.total_chunks,
        stats.source_bytes, stats.source_hash_bytes_read, stats.hash_cache_hits,
        stats.hash_cache_misses, stats.artifact_bytes, stats.inventory_elapsed_ms,
        stats.extraction_elapsed_ms, stats.validation_elapsed_ms,
        stats.aggregate_elapsed_ms, stats.total_elapsed_ms
    );
    Ok(stats)
}

/// Reports legacy staging directories without deleting them. Resumable and
/// legacy staging data is retained until an explicit, reviewed cleanup operation.
pub fn recover_stale_generation_staging(
    generations_root: &Path,
    _max_age: std::time::Duration,
) -> Result<usize, String> {
    if !generations_root.is_dir() {
        return Ok(0);
    }
    let mut retained = 0usize;
    for entry in fs::read_dir(generations_root)
        .map_err(|error| format!("Generation recovery scan failed: {error}"))?
    {
        let entry = entry.map_err(|error| format!("Generation recovery entry failed: {error}"))?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            continue;
        }
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| {
            name.starts_with(".staging-generation-") || name.starts_with(".resume-generation-")
        }) {
            retained += 1;
        }
    }
    if retained > 0 {
        eprintln!(
            "Knowledge staging recovery: retained {} unfinished staging directories; automatic age-based deletion is disabled",
            retained
        );
    }
    Ok(0)
}

/// Removes abandoned active-pointer temporary files. The authoritative
/// active-generation.txt pointer is never inspected for deletion.
pub fn recover_stale_generation_pointer_temps(
    state_root: &Path,
    max_age: std::time::Duration,
) -> Result<usize, String> {
    if !state_root.is_dir() {
        return Ok(0);
    }
    let mut recovered = 0usize;
    for entry in fs::read_dir(state_root)
        .map_err(|error| format!("Generation pointer recovery scan failed: {error}"))?
    {
        let entry =
            entry.map_err(|error| format!("Generation pointer recovery entry failed: {error}"))?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("active-generation-") || !name.ends_with(".tmp") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map_err(|error| format!("Generation pointer temp timestamp unavailable: {error}"))?;
        if modified.elapsed().unwrap_or_default() < max_age {
            continue;
        }
        fs::remove_file(entry.path())
            .map_err(|error| format!("Stale Generation pointer temp cleanup failed: {error}"))?;
        recovered += 1;
    }
    Ok(recovered)
}

pub fn activate_generation(knowledge_root: &Path, generation_id: &str) -> Result<(), String> {
    if generation_id.is_empty()
        || generation_id.contains('/')
        || generation_id.contains('\\')
        || generation_id.contains("..")
    {
        return Err("Invalid generation ID".into());
    }

    let generation_dir = knowledge_root.join("Generations").join(generation_id);

    let manifest = load_manifest(&generation_dir.join("manifest.json"))?
        .ok_or("Generation manifest missing")?;

    if manifest.generation_id != generation_id || !generation_dir.join("chunks.jsonl").exists() {
        return Err("Generation validation failed".into());
    }

    // Windows may reject concurrent MoveFileExW replacements of the same
    // destination with ERROR_ACCESS_DENIED. Keep generation construction
    // parallel, but serialize the atomic active-pointer publication.
    let activation_lock = GENERATION_ACTIVATION_LOCK.get_or_init(|| Mutex::new(()));
    let _activation_guard = activation_lock
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let state_dir = knowledge_root.join("State");

    fs::create_dir_all(&state_dir).map_err(|e| e.to_string())?;

    let target = state_dir.join("active-generation.txt");

    let temporary = state_dir.join(format!("active-generation-{}.tmp", Uuid::new_v4()));

    let mut pointer_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| format!("Generation pointer staging file create failed: {error}"))?;
    pointer_file
        .write_all(generation_id.as_bytes())
        .map_err(|error| format!("Generation pointer write failed: {error}"))?;
    pointer_file
        .sync_all()
        .map_err(|error| format!("Generation pointer flush failed: {error}"))?;
    drop(pointer_file);

    replace_file(&temporary, &target)
}

fn replace_file(source: &Path, target: &Path) -> Result<(), String> {
    // Delegate platform-specific path normalization and replacement semantics
    // to Rust's standard library. Its Windows implementation handles verbatim
    // paths and UTF-16 conversion; maintaining a second hand-written
    // MoveFileExW path layer caused invalid-name failures on Windows.
    fs::rename(source, target).map_err(|error| {
        format!(
            "Atomic file publication failed ({} -> {}): {error}",
            source.display(),
            target.display()
        )
    })?;

    Ok(())
}

// Pipeline Tests
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomic_file_publication_replaces_existing_destination() {
        let workspace = TestWorkspace::new();
        let source = workspace.root.join("staged.tmp");
        let target = workspace.root.join("published.json");

        fs::write(&source, "new-content").unwrap();
        fs::write(&target, "old-content").unwrap();

        replace_file(&source, &target).unwrap();

        assert!(!source.exists());
        assert_eq!(fs::read_to_string(&target).unwrap(), "new-content");
    }

    #[test]
    fn atomic_file_publication_failure_preserves_existing_destination() {
        let workspace = TestWorkspace::new();
        let source = workspace.root.join("missing.tmp");
        let target = workspace.root.join("published.json");
        fs::write(&target, "stable-content").unwrap();

        let error = replace_file(&source, &target).unwrap_err();

        assert!(error.contains("Atomic file publication failed"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "stable-content");
    }

    struct TestWorkspace {
        root: PathBuf,
        source: PathBuf,
        knowledge: PathBuf,
    }

    impl TestWorkspace {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("crai-pipeline-test-{}", Uuid::new_v4()));

            let source = root.join("Sources");
            let knowledge = root.join("Knowledge");

            fs::create_dir_all(&source).unwrap();
            fs::create_dir_all(&knowledge).unwrap();

            Self {
                root,
                source,
                knowledge,
            }
        }

        fn write_source(&self, name: &str, content: &str) {
            let path = self.source.join(name);

            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }

            fs::write(path, content).unwrap();
        }

        fn manifest(&self, generation_id: &str) -> Manifest {
            let path = self
                .knowledge
                .join("Generations")
                .join(generation_id)
                .join("manifest.json");

            load_manifest(&path)
                .unwrap()
                .expect("Generation manifest should exist")
        }
    }

    impl Drop for TestWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn source_inventory_hash_rejects_stale_scan_metadata() {
        let workspace = TestWorkspace::new();
        workspace.write_source("snapshot.md", "stable source snapshot");
        let source = workspace.source.join("snapshot.md");
        let metadata = fs::metadata(&source).unwrap();

        let hash = sha256_source_snapshot(
            &source,
            metadata.len(),
            metadata_modified_unix_nanos(&metadata),
        )
        .unwrap();
        assert_eq!(hash, sha256_file(&source).unwrap());

        let error = sha256_source_snapshot(
            &source,
            metadata.len().saturating_add(1),
            metadata_modified_unix_nanos(&metadata),
        )
        .unwrap_err();
        assert!(error.contains("changed after inventory scan"));
    }

    #[test]
    fn incremental_build_tracks_document_changes() {
        let workspace = TestWorkspace::new();

        workspace.write_source("a.md", "Initial document A");
        workspace.write_source("b.md", "Initial document B");

        // Initial build.
        let first = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::Incremental,
        )
        .unwrap();

        assert_eq!(first.scanned, 2);
        assert_eq!(first.added, 2);
        assert_eq!(first.modified, 0);
        assert_eq!(first.unchanged, 0);
        assert_eq!(first.deleted, 0);
        let expected_source_bytes = fs::metadata(workspace.source.join("a.md")).unwrap().len()
            + fs::metadata(workspace.source.join("b.md")).unwrap().len();
        assert_eq!(first.source_bytes, expected_source_bytes);
        assert_eq!(first.source_hash_bytes_read, expected_source_bytes);
        assert_eq!(first.hash_cache_misses, 2);
        assert_eq!(first.hash_cache_hits, 0);
        let published = workspace
            .knowledge
            .join("Generations")
            .join(&first.generation_id);
        assert!(published.join("chunks.jsonl").is_file());
        assert!(!workspace
            .knowledge
            .join("Generations")
            .join(format!(".staging-{}", first.generation_id))
            .exists());

        activate_generation(&workspace.knowledge, &first.generation_id).unwrap();

        // No changes: both documents should be reused.
        let second = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::Incremental,
        )
        .unwrap();

        assert_eq!(second.scanned, 2);
        assert_eq!(second.added, 0);
        assert_eq!(second.modified, 0);
        assert_eq!(second.unchanged, 2);
        assert_eq!(second.deleted, 0);
        assert!(second.reused_active_generation);
        assert_eq!(second.source_bytes, expected_source_bytes);
        assert_eq!(second.source_hash_bytes_read, 0);
        assert_eq!(second.hash_cache_hits, 2);
        assert_eq!(second.hash_cache_misses, 0);

        let first_manifest = workspace.manifest(&first.generation_id);
        let second_manifest = workspace.manifest(&second.generation_id);

        for (id, document) in &first_manifest.documents {
            let reused = second_manifest.documents.get(id).unwrap();

            assert_eq!(document.sha256, reused.sha256);
            assert_eq!(document.artifact, reused.artifact);

            assert!(workspace
                .knowledge
                .join("Generations")
                .join(&second.generation_id)
                .join(&reused.artifact)
                .is_file());
        }

        activate_generation(&workspace.knowledge, &second.generation_id).unwrap();

        // Modify A, delete B, and add C.
        workspace.write_source("a.md", "Modified document A");
        fs::remove_file(workspace.source.join("b.md")).unwrap();
        workspace.write_source("c.md", "New document C");

        let third = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::Incremental,
        )
        .unwrap();

        assert_eq!(third.scanned, 2);
        assert_eq!(third.added, 1);
        assert_eq!(third.modified, 1);
        assert_eq!(third.unchanged, 0);
        assert_eq!(third.deleted, 1);

        let third_manifest = workspace.manifest(&third.generation_id);

        assert_eq!(third_manifest.documents.len(), 2);
        assert!(third_manifest
            .documents
            .values()
            .any(|document| document.source_path == "a.md"));
        assert!(third_manifest
            .documents
            .values()
            .any(|document| document.source_path == "c.md"));
        assert!(!third_manifest
            .documents
            .values()
            .any(|document| document.source_path == "b.md"));
    }

    #[test]
    fn generation_validation_rejects_chunk_id_content_or_metadata_drift() {
        let workspace = TestWorkspace::new();
        workspace.write_source("identity.md", "Chunk identity integrity fixture");
        let stats = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();
        let generation_dir = workspace
            .knowledge
            .join("Generations")
            .join(&stats.generation_id);
        let mut manifest = workspace.manifest(&stats.generation_id);
        let document = manifest.documents.values().next().unwrap();
        let artifact = generation_dir.join(&document.artifact);
        let original = fs::read_to_string(&artifact).unwrap();
        let mut chunk: ChunkRecord = serde_json::from_str(original.trim()).unwrap();
        chunk.content.push_str(" changed");
        fs::write(&artifact, serde_json::to_string(&chunk).unwrap() + "\n").unwrap();

        let error = validate_generation(&generation_dir, &mut manifest).unwrap_err();
        assert!(error.contains("Chunk ID integrity mismatch"));
    }

    #[test]
    fn generation_validation_audits_same_size_artifact_modification() {
        let workspace = TestWorkspace::new();
        workspace.write_source("audit.md", "Chunk identity integrity fixture");
        let stats = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();
        let generation_dir = workspace
            .knowledge
            .join("Generations")
            .join(&stats.generation_id);
        let mut manifest = workspace.manifest(&stats.generation_id);
        let document = manifest.documents.values_mut().next().unwrap();
        let artifact = generation_dir.join(&document.artifact);
        let original = fs::read_to_string(&artifact).unwrap();
        let tampered = original.replace("fixture", "changed");
        assert_ne!(original, tampered);
        assert_eq!(original.len(), tampered.len());
        fs::write(&artifact, tampered).unwrap();

        // Force the scheduled integrity audit without waiting seven days.
        document.artifact_verified_at = 0;
        let error = validate_generation(&generation_dir, &mut manifest).unwrap_err();
        assert!(error.contains("Artifact SHA-256 integrity mismatch"));
    }

    #[test]
    fn source_inventory_cache_reuses_stable_metadata_and_rehashes_modified_source() {
        let workspace = TestWorkspace::new();
        workspace.write_source("cache.md", "Stable source content");
        let first = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();

        activate_generation(&workspace.knowledge, &first.generation_id).unwrap();

        let cache_path = workspace.knowledge.join("State/source-inventory.json");
        let mut cache: SourceInventoryCache =
            serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        let entry = cache.entries.get_mut("cache.md").unwrap();
        let original_hash = entry.sha256.clone();
        entry.verified_at_unix = now_unix().saturating_sub(10);
        let cached_timestamp = entry.verified_at_unix;
        write_json_atomically(&cache_path, &cache).unwrap();

        let second = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::Incremental,
        )
        .unwrap();
        assert_eq!(first.generation_id, second.generation_id);
        let after_reuse: SourceInventoryCache =
            serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(
            after_reuse.entries["cache.md"].verified_at_unix, cached_timestamp,
            "unchanged size/mtime should reuse the cached digest"
        );

        workspace.write_source("cache.md", "Modified source with a different size");
        let third = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::Incremental,
        )
        .unwrap();
        assert_ne!(first.generation_id, third.generation_id);
        let after_change: SourceInventoryCache =
            serde_json::from_slice(&fs::read(&cache_path).unwrap()).unwrap();
        assert_ne!(after_change.entries["cache.md"].sha256, original_hash);
        assert!(after_change.entries["cache.md"].verified_at_unix >= cached_timestamp);
    }

    #[test]
    fn incremental_sync_without_source_changes_keeps_active_generation() {
        let workspace = TestWorkspace::new();
        workspace.write_source("a.md", "Stable document A");
        workspace.write_source("b.md", "Stable document B");

        let first = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();
        activate_generation(&workspace.knowledge, &first.generation_id).unwrap();

        let second = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::Incremental,
        )
        .unwrap();

        assert_eq!(second.generation_id, first.generation_id);
        assert_eq!(second.scanned, 2);
        assert_eq!(second.added, 0);
        assert_eq!(second.modified, 0);
        assert_eq!(second.unchanged, 2);
        assert_eq!(second.deleted, 0);
        assert_eq!(second.resumed_documents, 0);
        assert_eq!(second.total_chunks, first.total_chunks);
    }

    #[test]
    fn incremental_sync_accounts_for_modified_deleted_and_renamed_sources() {
        let workspace = TestWorkspace::new();
        workspace.write_source("keep.md", "Stable document content");
        workspace.write_source("modify.md", "Original document content");
        workspace.write_source("rename-old.md", "Document that will be renamed");
        workspace.write_source("delete.md", "Document that will be deleted");

        let first = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();
        activate_generation(&workspace.knowledge, &first.generation_id).unwrap();

        fs::write(
            workspace.source.join("modify.md"),
            "Modified document content with a different size",
        )
        .unwrap();
        fs::rename(
            workspace.source.join("rename-old.md"),
            workspace.source.join("rename-new.md"),
        )
        .unwrap();
        fs::remove_file(workspace.source.join("delete.md")).unwrap();

        let second = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::Incremental,
        )
        .unwrap();

        assert_ne!(second.generation_id, first.generation_id);
        assert_eq!(second.scanned, 3);
        assert_eq!(
            second.added, 1,
            "renamed source must be a new document identity"
        );
        assert_eq!(second.modified, 1);
        assert_eq!(second.unchanged, 1);
        assert_eq!(
            second.deleted, 2,
            "old rename path and deleted source must disappear"
        );

        let manifest = workspace.manifest(&second.generation_id);
        let paths = manifest
            .documents
            .values()
            .map(|document| document.source_path.as_str())
            .collect::<std::collections::HashSet<_>>();
        assert!(paths.contains("keep.md"));
        assert!(paths.contains("modify.md"));
        assert!(paths.contains("rename-new.md"));
        assert!(!paths.contains("rename-old.md"));
        assert!(!paths.contains("delete.md"));
        assert_eq!(manifest.documents.len(), 3);
    }

    #[test]
    fn checkpoint_journal_group_commits_multiple_document_checkpoints() {
        let root = std::env::temp_dir().join(format!("crai-checkpoint-journal-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("checkpoint-journal.jsonl");
        let make_checkpoint = |id: &str| DocumentCheckpoint {
            source_sha256: format!("source-{id}"),
            document: DocumentManifest {
                document_id: id.to_string(),
                source_path: format!("{id}.md"),
                sha256: format!("source-{id}"),
                size_bytes: 10,
                chunk_count: 1,
                artifact: format!("documents/{id}.jsonl"),
                lossy_decoded: false,
                artifact_size_bytes: 128,
                validation_version: 1,
                artifact_sha256: format!("artifact-{id}"),
                artifact_verified_at: now_unix(),
            },
            lossy_decoded: false,
            durability_version: 1,
        };

        {
            let mut journal = CheckpointJournal::open(&path, 2).unwrap();
            journal.append(&make_checkpoint("doc-a")).unwrap();
            assert_eq!(journal.pending, 1);
            journal.append(&make_checkpoint("doc-b")).unwrap();
            assert_eq!(
                journal.pending, 0,
                "second record should group-commit both entries"
            );
        }

        let reopened = CheckpointJournal::open(&path, 2).unwrap();
        assert_eq!(reopened.entries.len(), 2);
        assert_eq!(reopened.entries["doc-a"].source_sha256, "source-doc-a");
        assert_eq!(reopened.entries["doc-b"].artifact_sha256, "artifact-doc-b");
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checkpoint_journal_recovers_complete_final_record_without_newline() {
        let root = std::env::temp_dir().join(format!(
            "crai-checkpoint-journal-no-newline-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("checkpoint-journal.jsonl");
        let entry = CheckpointJournalEntry {
            document_id: "doc-final".into(),
            source_sha256: "source-final".into(),
            artifact_sha256: "artifact-final".into(),
            artifact_size_bytes: 42,
            committed_at_unix: now_unix(),
        };
        fs::write(&path, serde_json::to_vec(&entry).unwrap()).unwrap();

        let journal = CheckpointJournal::open(&path, 8).unwrap();
        assert_eq!(journal.entries.len(), 1);
        assert_eq!(
            journal.entries["doc-final"].artifact_sha256,
            "artifact-final"
        );
        drop(journal);

        let recovered_bytes = fs::read(&path).unwrap();
        assert_eq!(
            recovered_bytes.last(),
            Some(&b'\n'),
            "recovery must delimit the complete final JSONL record"
        );
        let reopened = CheckpointJournal::open(&path, 8).unwrap();
        assert_eq!(reopened.entries.len(), 1);
        drop(reopened);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checkpoint_journal_ignores_a_torn_trailing_record() {
        let root =
            std::env::temp_dir().join(format!("crai-checkpoint-journal-tail-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("checkpoint-journal.jsonl");
        let checkpoint = DocumentCheckpoint {
            source_sha256: "source-a".into(),
            document: DocumentManifest {
                document_id: "doc-a".into(),
                source_path: "a.md".into(),
                sha256: "source-a".into(),
                size_bytes: 10,
                chunk_count: 1,
                artifact: "documents/doc-a.jsonl".into(),
                lossy_decoded: false,
                artifact_size_bytes: 128,
                validation_version: 1,
                artifact_sha256: "artifact-a".into(),
                artifact_verified_at: now_unix(),
            },
            lossy_decoded: false,
            durability_version: 1,
        };
        {
            let mut journal = CheckpointJournal::open(&path, 1).unwrap();
            journal.append(&checkpoint).unwrap();
        }
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{partial")
            .unwrap();

        let mut reopened = CheckpointJournal::open(&path, 1).unwrap();
        assert_eq!(reopened.entries.len(), 1);
        assert!(reopened.entries.contains_key("doc-a"));

        // Appending after recovery must start on a fresh JSONL record. Without
        // repairing the torn tail, this record would be concatenated to "{partial".
        let mut second = checkpoint.clone();
        second.source_sha256 = "source-b".into();
        second.document.document_id = "doc-b".into();
        second.document.source_path = "b.md".into();
        second.document.sha256 = "source-b".into();
        second.document.artifact = "documents/doc-b.jsonl".into();
        second.document.artifact_sha256 = "artifact-b".into();
        reopened.append(&second).unwrap();
        reopened.flush().unwrap();
        drop(reopened);

        let recovered_again = CheckpointJournal::open(&path, 1).unwrap();
        assert_eq!(recovered_again.entries.len(), 2);
        assert!(recovered_again.entries.contains_key("doc-a"));
        assert!(recovered_again.entries.contains_key("doc-b"));
        drop(recovered_again);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn full_rebuild_processes_all_current_documents() {
        let workspace = TestWorkspace::new();

        workspace.write_source("a.md", "Document A");
        workspace.write_source("b.md", "Document B");

        let first = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();

        activate_generation(&workspace.knowledge, &first.generation_id).unwrap();

        workspace.write_source("a.md", "Updated document A");
        fs::remove_file(workspace.source.join("b.md")).unwrap();
        workspace.write_source("c.md", "New document C");

        let rebuilt = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();

        assert_eq!(rebuilt.scanned, 2);
        assert_eq!(rebuilt.added, 2);
        assert_eq!(rebuilt.modified, 0);
        assert_eq!(rebuilt.unchanged, 0);
        assert_eq!(rebuilt.deleted, 0);

        let manifest = workspace.manifest(&rebuilt.generation_id);

        assert_eq!(manifest.documents.len(), 2);
        assert!(manifest
            .documents
            .values()
            .any(|document| document.source_path == "a.md"));
        assert!(manifest
            .documents
            .values()
            .any(|document| document.source_path == "c.md"));
    }

    #[test]
    fn recovery_removes_stale_pointer_temps_but_keeps_active_pointer() {
        let workspace = TestWorkspace::new();
        let state = workspace.knowledge.join("State");
        fs::create_dir_all(&state).unwrap();
        fs::write(state.join("active-generation.txt"), "generation-current").unwrap();
        fs::write(state.join("active-generation-abandoned.tmp"), "partial").unwrap();

        assert_eq!(
            recover_stale_generation_pointer_temps(&state, std::time::Duration::ZERO).unwrap(),
            1
        );
        assert_eq!(
            fs::read_to_string(state.join("active-generation.txt")).unwrap(),
            "generation-current"
        );
        assert!(!state.join("active-generation-abandoned.tmp").exists());
    }

    #[test]
    fn staging_recovery_never_deletes_interrupted_generation_data() {
        let workspace = TestWorkspace::new();
        let generations = workspace.knowledge.join("Generations");
        fs::create_dir_all(generations.join(".staging-generation-legacy")).unwrap();
        fs::write(
            generations.join(".staging-generation-legacy/partial.jsonl"),
            "partial",
        )
        .unwrap();
        fs::create_dir_all(generations.join(".resume-generation-current")).unwrap();
        fs::write(
            generations.join(".resume-generation-current/resume.json"),
            "{}",
        )
        .unwrap();
        fs::create_dir_all(generations.join("generation-active")).unwrap();
        fs::write(generations.join("generation-active/chunks.jsonl"), "active").unwrap();

        let recovered =
            recover_stale_generation_staging(&generations, std::time::Duration::ZERO).unwrap();
        assert_eq!(recovered, 0);
        assert!(generations
            .join(".staging-generation-legacy/partial.jsonl")
            .exists());
        assert!(generations
            .join(".resume-generation-current/resume.json")
            .exists());
        assert!(generations.join("generation-active/chunks.jsonl").exists());
    }

    #[test]
    fn concurrent_generation_builds_are_excluded_and_published_result_is_reused() {
        let workspace = TestWorkspace::new();
        workspace.write_source("shared.md", "Concurrent generation build fixture");
        let lock = acquire_knowledge_build_lock(&workspace.knowledge).unwrap();
        assert!(acquire_knowledge_build_lock(&workspace.knowledge).is_err());

        let first = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();
        let published = workspace
            .knowledge
            .join("Generations")
            .join(&first.generation_id);
        assert!(published.join("manifest.json").is_file());
        assert!(published.join("chunks.jsonl").is_file());
        drop(lock);

        // Simulate restart after Extraction publication but before Embedding/Activation.
        let resumed = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();
        assert_eq!(resumed.generation_id, first.generation_id);
        assert_eq!(resumed.resumed_documents, 1);
        assert_eq!(resumed.total_chunks, first.total_chunks);
    }

    #[test]
    fn build_generation_resumes_partial_staging_generation_after_restart() {
        let workspace = TestWorkspace::new();
        workspace.write_source("a.md", "Already extracted before simulated crash");
        workspace.write_source("b.md", "Not yet extracted before simulated crash");

        let mut files = vec![
            (
                workspace.source.join("a.md"),
                sha256_file(&workspace.source.join("a.md")).unwrap(),
            ),
            (
                workspace.source.join("b.md"),
                sha256_file(&workspace.source.join("b.md")).unwrap(),
            ),
        ];
        files.sort_by(|left, right| left.0.cmp(&right.0));
        let inventory_fingerprint =
            source_inventory_fingerprint(&workspace.source, &files, "full-rebuild", None).unwrap();
        let resume_key = source_resume_key(&workspace.source, "full-rebuild", None).unwrap();
        let generation_id = format!("generation-{inventory_fingerprint}");
        let generation_dir = workspace
            .knowledge
            .join("Generations")
            .join(format!(".resume-generation-{resume_key}"));
        let checkpoint_dir = generation_dir.join(".resume").join("documents");
        fs::create_dir_all(generation_dir.join("documents")).unwrap();
        fs::create_dir_all(&checkpoint_dir).unwrap();

        let metadata = ResumeMetadata {
            version: 1,
            resume_key,
            inventory_fingerprint,
            generation_id,
            source_root: fs::canonicalize(&workspace.source)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            mode: "full-rebuild".into(),
            base_generation_id: None,
        };
        write_json_atomically(&generation_dir.join("resume.json"), &metadata).unwrap();

        // Simulate a hard stop after the first document's Artifact and Checkpoint
        // have reached disk, but before the complete Generation was published.
        let journal = Arc::new(Mutex::new(
            CheckpointJournal::open(
                &generation_dir
                    .join(".resume")
                    .join("checkpoint-journal.jsonl"),
                1,
            )
            .unwrap(),
        ));
        let journal_entries = journal.lock().unwrap().entries.clone();
        process_source_document(
            &files[0].0,
            &workspace.source,
            &files[0].1,
            None,
            None,
            &generation_dir,
            &checkpoint_dir,
            &journal,
            &journal_entries,
        )
        .unwrap();
        // Simulate process termination: release the fixture's open journal handle
        // before the resumed build publishes the staging directory on Windows.
        drop(journal);

        // A source inventory change must not discard checkpoints for unchanged
        // documents in the same source root and build base.
        workspace.write_source("b.md", "Newly changed source after simulated crash");

        let resumed = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();

        assert_eq!(resumed.scanned, 2);
        assert_eq!(resumed.added, 2);
        assert_eq!(resumed.resumed_documents, 1);
        assert!(workspace
            .knowledge
            .join("Generations")
            .join(&resumed.generation_id)
            .join("chunks.jsonl")
            .is_file());
    }

    #[test]
    fn document_extraction_checkpoint_survives_restart_and_invalidates_changed_source() {
        let workspace = TestWorkspace::new();
        workspace.write_source("checkpoint.md", "Initial checkpoint content");
        let generation_dir = workspace.root.join("staging");
        let checkpoint_dir = generation_dir.join(".resume").join("documents");
        fs::create_dir_all(generation_dir.join("documents")).unwrap();
        fs::create_dir_all(&checkpoint_dir).unwrap();
        let source = workspace.source.join("checkpoint.md");

        let first_hash = sha256_file(&source).unwrap();
        let journal = Arc::new(Mutex::new(
            CheckpointJournal::open(
                &generation_dir
                    .join(".resume")
                    .join("checkpoint-journal.jsonl"),
                1,
            )
            .unwrap(),
        ));
        let mut journal_entries = journal.lock().unwrap().entries.clone();
        let first = process_source_document(
            &source,
            &workspace.source,
            &first_hash,
            None,
            None,
            &generation_dir,
            &checkpoint_dir,
            &journal,
            &journal_entries,
        )
        .unwrap();
        assert!(!first.4, "first execution must perform Extraction");
        journal_entries = journal.lock().unwrap().entries.clone();

        let resumed = process_source_document(
            &source,
            &workspace.source,
            &first_hash,
            None,
            None,
            &generation_dir,
            &checkpoint_dir,
            &journal,
            &journal_entries,
        )
        .unwrap();
        assert!(
            resumed.4,
            "completed document must be resumed from checkpoint"
        );
        assert_eq!(resumed.1.sha256, first_hash);
        assert_eq!(resumed.1.chunk_count, first.1.chunk_count);

        workspace.write_source("checkpoint.md", "Changed source invalidates checkpoint");
        let changed_hash = sha256_file(&source).unwrap();
        assert_ne!(changed_hash, first_hash);
        let changed = process_source_document(
            &source,
            &workspace.source,
            &changed_hash,
            None,
            None,
            &generation_dir,
            &checkpoint_dir,
            &journal,
            &journal_entries,
        )
        .unwrap();
        assert!(!changed.4, "changed source must be extracted again");
        assert_eq!(changed.1.sha256, changed_hash);
    }

    #[test]
    fn activation_updates_pointer_and_rejects_invalid_ids() {
        let workspace = TestWorkspace::new();

        workspace.write_source("activation.md", "Activation test document");

        let generation = build_generation(
            &workspace.source,
            &workspace.knowledge,
            BuildMode::FullRebuild,
        )
        .unwrap();

        activate_generation(&workspace.knowledge, &generation.generation_id).unwrap();

        let pointer = workspace
            .knowledge
            .join("State")
            .join("active-generation.txt");

        let active_id = fs::read_to_string(pointer).unwrap();

        assert_eq!(active_id, generation.generation_id);

        assert!(activate_generation(&workspace.knowledge, "../invalid").is_err());

        assert!(activate_generation(&workspace.knowledge, "missing-generation").is_err());
        let active_after_failed_activation = fs::read_to_string(
            workspace
                .knowledge
                .join("State")
                .join("active-generation.txt"),
        )
        .unwrap();
        assert_eq!(active_after_failed_activation, generation.generation_id);
    }
}

// Content and Chunk Tests
#[cfg(test)]
mod content_tests {
    use super::*;

    #[test]
    fn decodes_utf8_bom_and_utf16_bom() {
        assert_eq!(
            decode_text_bytes(&[0xEF, 0xBB, 0xBF, b'h', b'i']),
            ("hi".to_string(), false)
        );
        assert_eq!(
            decode_text_bytes(&[0xFF, 0xFE, b'h', 0, b'i', 0]),
            ("hi".to_string(), false)
        );
        assert_eq!(
            decode_text_bytes(&[0xFE, 0xFF, 0, b'h', 0, b'i']),
            ("hi".to_string(), false)
        );
    }

    #[test]
    fn flags_bomless_utf16_patterns_without_silently_decoding_them_as_utf8() {
        let little_endian = [b'h', 0, b'i', 0, b'!', 0];
        let big_endian = [0, b'h', 0, b'i', 0, b'!'];
        assert_eq!(
            bomless_utf16_hint(&little_endian),
            Some("possible-utf16le-no-bom")
        );
        assert_eq!(
            bomless_utf16_hint(&big_endian),
            Some("possible-utf16be-no-bom")
        );
        let (_, warning) = decode_text_bytes(&little_endian);
        assert!(warning);
    }

    #[test]
    fn invalid_utf8_uses_lossy_fallback_and_is_reported() {
        let (decoded, lossy) = decode_text_bytes(&[b'a', 0xFF, b'b']);
        assert!(lossy);
        assert_eq!(decoded, "a�b");
    }

    #[test]
    fn knowledge_build_lock_excludes_second_writer_and_releases_on_drop() {
        let root = std::env::temp_dir().join(format!("crai-build-lock-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();

        let first = acquire_knowledge_build_lock(&root).unwrap();
        assert!(acquire_knowledge_build_lock(&root).is_err());
        drop(first);

        let second = acquire_knowledge_build_lock(&root).unwrap();
        drop(second);
        assert!(!root.join("State").join("knowledge-build.lock").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn knowledge_build_lock_recovers_file_owned_by_missing_process() {
        let root = std::env::temp_dir().join(format!("crai-build-lock-stale-{}", Uuid::new_v4()));
        let state = root.join("State");
        fs::create_dir_all(&state).unwrap();
        let lock = state.join("knowledge-build.lock");
        let missing_pid = 2_000_000_000;
        let record = KnowledgeBuildLockRecord {
            pid: missing_pid,
            created_at_unix: now_unix(),
            token: "abandoned-owner".into(),
        };
        fs::write(&lock, serde_json::to_vec(&record).unwrap()).unwrap();

        let acquired = acquire_knowledge_build_lock(&root).unwrap();
        let active: KnowledgeBuildLockRecord =
            serde_json::from_slice(&fs::read(&lock).unwrap()).unwrap();
        assert_eq!(active.pid, std::process::id());
        assert_ne!(active.token, "abandoned-owner");
        drop(acquired);

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(not(windows))]
    #[test]
    fn knowledge_build_lock_recovery_refuses_unsupported_platform_without_stealing() {
        let root =
            std::env::temp_dir().join(format!("crai-build-lock-unsupported-{}", Uuid::new_v4()));
        let state = root.join("State");
        fs::create_dir_all(&state).unwrap();
        let lock = state.join("knowledge-build.lock");
        let record = KnowledgeBuildLockRecord {
            pid: 2_000_000_000,
            created_at_unix: now_unix(),
            token: "abandoned-owner".into(),
        };
        fs::write(&lock, serde_json::to_vec(&record).unwrap()).unwrap();

        let error = match acquire_knowledge_build_lock(&root) {
            Ok(guard) => {
                drop(guard);
                panic!("unsupported platform unexpectedly recovered a stale lock");
            }
            Err(error) => error,
        };
        assert!(error.contains("supported only on Windows"));
        let still_present: KnowledgeBuildLockRecord =
            serde_json::from_slice(&fs::read(&lock).unwrap()).unwrap();
        assert_eq!(still_present.token, "abandoned-owner");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pipeline_build_continues_with_invalid_utf8_source() {
        let root = std::env::temp_dir().join(format!("crai-invalid-utf8-test-{}", Uuid::new_v4()));
        let source = root.join("Sources");
        let knowledge = root.join("Knowledge");

        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&knowledge).unwrap();

        let result = (|| {
            fs::write(source.join("legacy.asm"), [b'a', 0xFF, b'b']).unwrap();

            let stats = build_generation(&source, &knowledge, BuildMode::FullRebuild)?;

            assert_eq!(stats.scanned, 1);
            assert_eq!(stats.added, 1);
            assert_eq!(stats.lossy_decoded_files, 1);
            assert_eq!(stats.decode_warnings.len(), 1);
            assert!(stats.decode_warnings[0].contains("legacy.asm"));
            assert!(knowledge
                .join("Generations")
                .join(&stats.generation_id)
                .join("chunks.jsonl")
                .is_file());

            Ok::<(), String>(())
        })();

        let _ = fs::remove_dir_all(&root);
        result.unwrap();
    }

    #[test]
    fn utf16_with_invalid_surrogate_is_lossy() {
        let (decoded, lossy) = decode_text_bytes(&[0xFF, 0xFE, 0x00, 0xD8]);
        assert!(lossy);
        assert!(decoded.contains('�'));
    }

    #[test]
    fn supported_extensions_are_filtered_correctly() {
        let supported = [
            "document.md",
            "document.txt",
            "source.rs",
            "source.cpp",
            "source.hpp",
            "script.ps1",
            "source.s",
            "source.asm",
            "source.inc",
            "config.json",
        ];

        for name in supported {
            assert!(
                is_supported(Path::new(name)),
                "Expected supported extension: {name}"
            );
        }

        let unsupported = [
            "document.pdf",
            "document.html",
            "document.xml",
            "image.png",
            "archive.zip",
        ];

        for name in unsupported {
            assert!(
                !is_supported(Path::new(name)),
                "Expected unsupported extension: {name}"
            );
        }
    }

    #[test]
    fn metadata_files_are_excluded_case_insensitively() {
        let excluded = [
            "toc.yml",
            "toc.yaml",
            ".renames.txt",
            ".openpublishing.redirection.json",
            "TOC.YML",
            "TOC.YAML",
        ];

        for name in excluded {
            assert!(
                is_metadata(Path::new(name)),
                "Expected metadata exclusion: {name}"
            );
        }

        assert!(!is_metadata(Path::new("README.md")));
        assert!(!is_metadata(Path::new("Cargo.toml")));
    }

    #[test]
    fn chunks_respect_size_and_overlap_limits() {
        let content = "Rust ownership and borrowing. ".repeat(200);

        let chunks = split_content(&content);

        assert!(chunks.len() > 1);

        for chunk in &chunks {
            assert!(
                chunk.chars().count() <= CHUNK_SIZE,
                "Chunk exceeded maximum size"
            );
        }

        for pair in chunks.windows(2) {
            let previous: Vec<char> = pair[0].chars().collect();
            let next: Vec<char> = pair[1].chars().collect();

            assert!(previous.len() >= CHUNK_OVERLAP);
            assert!(next.len() >= CHUNK_OVERLAP);

            assert_eq!(
                &previous[previous.len() - CHUNK_OVERLAP..],
                &next[..CHUNK_OVERLAP],
                "Adjacent chunks must preserve the configured overlap"
            );
        }
    }

    #[test]
    fn empty_content_produces_no_chunks() {
        assert!(split_content("").is_empty());
        assert!(split_content("     ").is_empty());
    }

    #[test]
    fn aggregate_jsonl_loads_into_retriever() {
        let root = std::env::temp_dir().join(format!("crai-aggregate-test-{}", Uuid::new_v4()));

        let source = root.join("Sources");
        let knowledge = root.join("Knowledge");

        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&knowledge).unwrap();

        let result = (|| {
            fs::write(
                source.join("rust.md"),
                "Rust ownership controls memory safety. Borrowing enables safe references.",
            )
            .unwrap();

            let stats = build_generation(&source, &knowledge, BuildMode::FullRebuild).unwrap();

            let generation_dir = knowledge.join("Generations").join(&stats.generation_id);

            let aggregate = generation_dir.join("chunks.jsonl");

            let file = File::open(&aggregate).unwrap();
            let reader = BufReader::new(file);

            let mut parsed = 0usize;

            for line in reader.lines() {
                let line = line.unwrap();

                let _: ChunkRecord = serde_json::from_str(&line).unwrap();

                parsed += 1;
            }

            assert_eq!(parsed, stats.total_chunks);

            let mut retriever = crate::retriever::Retriever::new();

            let loaded = retriever.load(&aggregate).unwrap();

            assert_eq!(loaded, stats.total_chunks);
            assert_eq!(retriever.document_count(), stats.total_chunks);

            activate_generation(&knowledge, &stats.generation_id).unwrap();

            Ok::<(), String>(())
        })();

        let _ = fs::remove_dir_all(&root);

        result.unwrap();
    }
}
