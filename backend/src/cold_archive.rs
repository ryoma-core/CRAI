use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{QueryBuilder, Row, Sqlite, SqlitePool};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{Cursor, Read, Write},
    path::{Component, Path as FsPath, PathBuf},
};
use uuid::Uuid;

const FORMAT_VERSION: i64 = 2;
const RETENTION_DAYS: i64 = 180;
const MAX_COMPRESSED_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_UNCOMPRESSED_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SEARCH_ARCHIVES: usize = 8;
const MAX_SEARCH_HITS: usize = 12;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "record_type", rename_all = "snake_case")]
enum ArchiveRecord {
    Conversation {
        id: String,
        title: String,
        created_at: String,
        updated_at: String,
        #[serde(default)]
        is_archived: i64,
    },
    Message {
        id: String,
        conversation_id: String,
        role: String,
        content: String,
        evidence_envelope_json: Option<String>,
        created_at: String,
    },
    QueryLink {
        query_execution_id: String,
        message_id: String,
    },
    RetrievalLink {
        retrieval_run_id: String,
        message_id: String,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchiveSummary {
    pub id: String,
    pub codec: String,
    pub format_version: i64,
    pub archive_sha256: String,
    pub payload_sha256: String,
    pub compressed_size_bytes: i64,
    pub uncompressed_size_bytes: i64,
    pub record_count: i64,
    pub conversation_count: i64,
    pub created_at: String,
    pub status: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct ArchiveSearchHit {
    pub archive_id: String,
    pub conversation_id: String,
    pub conversation_title: String,
    pub message_id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
    pub matched_terms: usize,
    pub score: f64,
    pub archive_sha256: String,
    pub content_truncated: bool,
}
#[derive(Debug, Clone, Serialize)]
pub struct CompactStats {
    pub cutoff_days: i64,
    pub conversations_archived: usize,
    pub messages_archived: usize,
    pub archives_created: Vec<String>,
    pub skipped_active_or_unsupported: usize,
    pub deferred_by_limit: usize,
}
#[derive(Debug, Deserialize)]
pub struct ArchiveSearchQuery {
    pub q: String,
}
#[derive(Debug, Deserialize)]
pub struct CompactRequest {
    #[serde(default)]
    pub older_than_days: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn archive_file_name(id: &str) -> String {
    format!("archive-{id}.jsonl.zst")
}

fn safe_archive_path(root: &FsPath, relative: &str) -> Result<PathBuf, String> {
    let path = FsPath::new(relative);
    if path.is_absolute()
        || path.components().count() != 1
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        || !relative.starts_with("archive-")
        || !relative.ends_with(".jsonl.zst")
    {
        return Err("Archive catalog contains an unsafe relative path".into());
    }
    Ok(root.join(path))
}

fn encode_records(records: &[ArchiveRecord]) -> Result<Vec<u8>, String> {
    let mut payload = Vec::new();
    for record in records {
        let line = serde_json::to_vec(record).map_err(|error| error.to_string())?;
        let next_size = payload.len().saturating_add(line.len()).saturating_add(1);
        if next_size as u64 > MAX_UNCOMPRESSED_ARCHIVE_BYTES {
            return Err("Conversation exceeds the 64 MiB Cold Archive payload limit".into());
        }
        payload.extend_from_slice(&line);
        payload.push(b'\n');
    }
    Ok(payload)
}
fn decode_archive(compressed: &[u8]) -> Result<Vec<u8>, String> {
    if compressed.len() as u64 > MAX_COMPRESSED_ARCHIVE_BYTES {
        return Err("Cold Archive exceeds the compressed-size limit".into());
    }
    let decoder = zstd::stream::read::Decoder::new(Cursor::new(compressed))
        .map_err(|error| format!("Zstd archive header is invalid: {error}"))?;
    let mut bounded = decoder.take(MAX_UNCOMPRESSED_ARCHIVE_BYTES + 1);
    let mut payload = Vec::new();
    bounded
        .read_to_end(&mut payload)
        .map_err(|error| format!("Zstd decompression failed: {error}"))?;
    if payload.len() as u64 > MAX_UNCOMPRESSED_ARCHIVE_BYTES {
        return Err("Cold Archive exceeds the uncompressed-size limit".into());
    }
    Ok(payload)
}
fn parse_records(payload: &[u8]) -> Result<Vec<ArchiveRecord>, String> {
    payload
        .split(|byte| *byte == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.is_empty())
        .map(|(index, line)| {
            serde_json::from_slice(line)
                .map_err(|error| format!("Invalid JSONL record at line {}: {error}", index + 1))
        })
        .collect()
}
fn bounded_excerpt(content: &str, terms: &[String], max_chars: usize) -> (String, bool) {
    let characters = content.chars().collect::<Vec<_>>();
    if characters.len() <= max_chars {
        return (content.to_string(), false);
    }
    let lowered = content.to_lowercase();
    let first_match = terms
        .iter()
        .filter_map(|term| lowered.find(term.as_str()))
        .min()
        .unwrap_or(0);
    let match_character = lowered[..first_match].chars().count();
    let start = match_character.saturating_sub(max_chars / 4);
    let end = (start + max_chars).min(characters.len());
    let mut excerpt = String::new();
    if start > 0 {
        excerpt.push_str("[... earlier content omitted ...]\n");
    }
    excerpt.extend(characters[start..end].iter().copied());
    if end < characters.len() {
        excerpt.push_str("\n[... later content omitted ...]");
    }
    (excerpt, true)
}

fn search_terms(value: &str) -> Vec<String> {
    let mut terms = HashSet::new();
    let mut current = String::new();
    for character in value.chars() {
        if character.is_alphanumeric() || character == '_' || character == '-' {
            current.extend(character.to_lowercase());
        } else if !current.is_empty() {
            if (2..=128).contains(&current.chars().count()) {
                terms.insert(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
    }
    if (2..=128).contains(&current.chars().count()) {
        terms.insert(current);
    }
    let mut terms = terms.into_iter().collect::<Vec<_>>();
    terms.sort();
    terms.truncate(128);
    terms
}

#[cfg(test)]
pub(crate) async fn initialize(pool: &SqlitePool, root: &FsPath) -> Result<(), String> {
    initialize_inner(pool, root).await
}

pub(crate) async fn initialize_queued(
    pool: &SqlitePool,
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    root: &FsPath,
) -> Result<(), String> {
    // Serialize startup DDL with queued operations, then release the gate
    // before orphan reconciliation submits its own durable Writer request.
    {
        let _writer_guard = writer.lock_transaction().await;
        initialize_schema(pool, root).await?;
    }
    recover_orphan_files(pool, root, Some(writer)).await
}

#[cfg(test)]
async fn initialize_inner(pool: &SqlitePool, root: &FsPath) -> Result<(), String> {
    initialize_schema(pool, root).await?;
    recover_orphan_files(pool, root, None).await
}

async fn initialize_schema(pool: &SqlitePool, root: &FsPath) -> Result<(), String> {
    fs::create_dir_all(root)
        .map_err(|error| format!("Cold Archive directory creation failed: {error}"))?;
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS cold_archives (
            id TEXT PRIMARY KEY, format_version INTEGER NOT NULL,
            codec TEXT NOT NULL CHECK(codec='zstd'), relative_path TEXT NOT NULL UNIQUE,
            archive_sha256 TEXT NOT NULL, payload_sha256 TEXT NOT NULL,
            compressed_size_bytes INTEGER NOT NULL CHECK(compressed_size_bytes>=0),
            uncompressed_size_bytes INTEGER NOT NULL CHECK(uncompressed_size_bytes>=0),
            record_count INTEGER NOT NULL CHECK(record_count>=0),
            status TEXT NOT NULL CHECK(status IN ('ready','corrupt')),
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS cold_archive_conversations (
            archive_id TEXT NOT NULL REFERENCES cold_archives(id) ON DELETE CASCADE,
            conversation_id TEXT NOT NULL, title TEXT NOT NULL, created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL, message_count INTEGER NOT NULL CHECK(message_count>=0),
            restored_at TEXT, is_archived INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(archive_id,conversation_id), UNIQUE(conversation_id)
        );
        CREATE INDEX IF NOT EXISTS idx_cold_archive_conversations_restore
            ON cold_archive_conversations(restored_at,updated_at);
        CREATE TABLE IF NOT EXISTS cold_archive_terms (
            archive_id TEXT NOT NULL, conversation_id TEXT NOT NULL, message_id TEXT NOT NULL,
            term TEXT NOT NULL, PRIMARY KEY(archive_id,message_id,term),
            FOREIGN KEY(archive_id,conversation_id)
                REFERENCES cold_archive_conversations(archive_id,conversation_id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_cold_archive_terms_lookup
            ON cold_archive_terms(term,archive_id,message_id);
    "#,
    )
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    let catalog_columns = sqlx::query("PRAGMA table_info(cold_archive_conversations)")
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    if !catalog_columns.iter().any(|row| {
        row.get::<String, _>("name")
            .eq_ignore_ascii_case("is_archived")
    }) {
        sqlx::query("ALTER TABLE cold_archive_conversations ADD COLUMN is_archived INTEGER NOT NULL DEFAULT 0")
            .execute(pool).await.map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// Reconcile a fully published archive whose catalog transaction was interrupted.
/// The original conversation must be absent before the orphan can become authoritative.
async fn reconcile_orphan_archive(
    pool: &SqlitePool,
    root: &FsPath,
    relative: &str,
    writer: Option<&crate::sqlite_writer::SqliteWriteQueue>,
) -> Result<bool, String> {
    let path = safe_archive_path(root, relative)?;
    let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_COMPRESSED_ARCHIVE_BYTES
    {
        return Err("Orphan archive is not a bounded regular file".into());
    }
    let compressed = fs::read(&path).map_err(|error| error.to_string())?;
    let payload = decode_archive(&compressed)?;
    let records = parse_records(&payload)?;
    let mut conversation: Option<(String, String, String, i64)> = None;
    let mut messages = Vec::new();
    let mut message_ids = HashSet::new();
    for record in &records {
        match record {
            ArchiveRecord::Conversation {
                id,
                title,
                created_at,
                updated_at: _,
                is_archived,
            } => {
                if conversation.is_some() {
                    return Err("Orphan archive contains multiple conversations".into());
                }
                conversation = Some((id.clone(), title.clone(), created_at.clone(), *is_archived));
            }
            ArchiveRecord::Message {
                id,
                conversation_id,
                role,
                content,
                ..
            } => {
                if !message_ids.insert(id.clone()) {
                    return Err("Orphan archive contains duplicate message IDs".into());
                }
                messages.push((
                    id.clone(),
                    conversation_id.clone(),
                    role.clone(),
                    content.clone(),
                ));
            }
            ArchiveRecord::QueryLink { .. } | ArchiveRecord::RetrievalLink { .. } => {}
        }
    }
    let (conversation_id, title, created_at, is_archived) =
        conversation.ok_or_else(|| "Orphan archive has no conversation record".to_string())?;
    if messages
        .iter()
        .any(|(_, owner, _, _)| owner != &conversation_id)
    {
        return Err("Orphan archive contains a message owned by another conversation".into());
    }
    for record in &records {
        match record {
            ArchiveRecord::QueryLink { message_id, .. }
            | ArchiveRecord::RetrievalLink { message_id, .. }
                if !message_ids.contains(message_id) =>
            {
                return Err("Orphan archive contains a dangling execution link".into());
            }
            _ => {}
        }
    }
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE id=?")
        .bind(&conversation_id)
        .fetch_one(pool)
        .await
        .map_err(|error| error.to_string())?;
    if exists != 0 {
        return Ok(false);
    }

    let archive_id = relative
        .strip_prefix("archive-")
        .and_then(|value| value.strip_suffix(".jsonl.zst"))
        .ok_or_else(|| "Orphan archive filename is invalid".to_string())?;
    Uuid::parse_str(archive_id).map_err(|_| "Orphan archive ID is invalid".to_string())?;
    let archive_hash = sha256(&compressed);
    let payload_hash = sha256(&payload);
    let updated_at = records
        .iter()
        .find_map(|record| match record {
            ArchiveRecord::Conversation { updated_at, .. } => Some(updated_at.as_str()),
            _ => None,
        })
        .unwrap_or(&created_at)
        .to_owned();
    let mut statements = Vec::new();
    statements.push(crate::sqlite_writer::WriteStatement::new(
        "INSERT INTO cold_archives(id,format_version,codec,relative_path,archive_sha256,payload_sha256,compressed_size_bytes,uncompressed_size_bytes,record_count,status) SELECT ?,?,'zstd',?,?,?,?,?,?,'ready' WHERE NOT EXISTS(SELECT 1 FROM conversations WHERE id=?) AND NOT EXISTS(SELECT 1 FROM cold_archives WHERE id=?)",
        vec![
            crate::sqlite_writer::SqliteValue::Text(archive_id.to_owned()),
            crate::sqlite_writer::SqliteValue::Integer(FORMAT_VERSION),
            crate::sqlite_writer::SqliteValue::Text(relative.to_owned()),
            crate::sqlite_writer::SqliteValue::Text(archive_hash.clone()),
            crate::sqlite_writer::SqliteValue::Text(payload_hash.clone()),
            crate::sqlite_writer::SqliteValue::Integer(compressed.len() as i64),
            crate::sqlite_writer::SqliteValue::Integer(payload.len() as i64),
            crate::sqlite_writer::SqliteValue::Integer(records.len() as i64),
            crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
            crate::sqlite_writer::SqliteValue::Text(archive_id.to_owned()),
        ],
    ).expect_rows_affected(1));
    statements.push(crate::sqlite_writer::WriteStatement::new(
        "INSERT INTO cold_archive_conversations(archive_id,conversation_id,title,created_at,updated_at,message_count,is_archived) SELECT ?,?,?,?,?,?,? WHERE EXISTS(SELECT 1 FROM cold_archives WHERE id=?) AND NOT EXISTS(SELECT 1 FROM conversations WHERE id=?)",
        vec![
            crate::sqlite_writer::SqliteValue::Text(archive_id.to_owned()),
            crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
            crate::sqlite_writer::SqliteValue::Text(title.clone()),
            crate::sqlite_writer::SqliteValue::Text(created_at.clone()),
            crate::sqlite_writer::SqliteValue::Text(updated_at.clone()),
            crate::sqlite_writer::SqliteValue::Integer(messages.len() as i64),
            crate::sqlite_writer::SqliteValue::Integer(is_archived),
            crate::sqlite_writer::SqliteValue::Text(archive_id.to_owned()),
            crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
        ],
    ).expect_rows_affected(1));
    for (message_id, _, role, content) in &messages {
        if role != "user" && role != "assistant" {
            continue;
        }
        for term in search_terms(content) {
            statements.push(crate::sqlite_writer::WriteStatement::new(
                "INSERT OR IGNORE INTO cold_archive_terms(archive_id,conversation_id,message_id,term) VALUES(?,?,?,?)",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(archive_id.to_owned()),
                    crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(message_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(term),
                ],
            ));
        }
    }
    if let Some(writer) = writer {
        if let Err(error) = writer
            .execute("cold-archive.reconcile-orphan", statements)
            .await
        {
            if error.contains("expected 1 affected row(s), received 0") {
                return Ok(false);
            }
            return Err(format!(
                "Orphan archive reconciliation Writer failed: {error}"
            ));
        }
    } else {
        #[cfg(test)]
        {
            let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
            let still_absent: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE id=?")
                    .bind(&conversation_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| error.to_string())?;
            if still_absent != 0 {
                return Ok(false);
            }
            sqlx::query(
                "INSERT INTO cold_archives(id,format_version,codec,relative_path,archive_sha256,payload_sha256,compressed_size_bytes,uncompressed_size_bytes,record_count,status) VALUES(?,?,'zstd',?,?,?,?,?,?,'ready')"
            )
            .bind(archive_id)
            .bind(FORMAT_VERSION)
            .bind(relative)
            .bind(archive_hash)
            .bind(payload_hash)
            .bind(compressed.len() as i64)
            .bind(payload.len() as i64)
            .bind(records.len() as i64)
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
            sqlx::query(
                "INSERT INTO cold_archive_conversations(archive_id,conversation_id,title,created_at,updated_at,message_count,is_archived) VALUES(?,?,?,?,?,?,?)"
            )
            .bind(archive_id)
            .bind(&conversation_id)
            .bind(&title)
            .bind(&created_at)
            .bind(&updated_at)
            .bind(messages.len() as i64)
            .bind(is_archived)
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
            for (message_id, _, role, content) in &messages {
                if role != "user" && role != "assistant" {
                    continue;
                }
                for term in search_terms(content) {
                    sqlx::query(
                        "INSERT OR IGNORE INTO cold_archive_terms(archive_id,conversation_id,message_id,term) VALUES(?,?,?,?)"
                    )
                    .bind(archive_id)
                    .bind(&conversation_id)
                    .bind(message_id)
                    .bind(term)
                    .execute(&mut *tx)
                    .await
                    .map_err(|error| error.to_string())?;
                }
            }
            tx.commit().await.map_err(|error| error.to_string())?;
        }
        #[cfg(not(test))]
        {
            let _ = pool;
            return Err("Production orphan reconciliation requires the SQLite Writer".into());
        }
    }
    Ok(true)
}

async fn recover_orphan_files(
    pool: &SqlitePool,
    root: &FsPath,
    writer: Option<&crate::sqlite_writer::SqliteWriteQueue>,
) -> Result<(), String> {
    let registered = sqlx::query_scalar::<_, String>("SELECT relative_path FROM cold_archives")
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?
        .into_iter()
        .collect::<HashSet<_>>();
    for entry in fs::read_dir(root).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if name.starts_with(".staging-") {
            let metadata = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                continue;
            }
            // Multiple Backend instances may share the archive directory. Never
            // remove a staging file that another live process may still be writing.
            let stale = metadata
                .modified()
                .ok()
                .and_then(|modified| std::time::SystemTime::now().duration_since(modified).ok())
                .map(|age| age >= std::time::Duration::from_secs(24 * 60 * 60))
                .unwrap_or(false);
            if stale {
                fs::remove_file(&path).map_err(|error| error.to_string())?;
            }
        } else if name.starts_with("archive-")
            && name.ends_with(".jsonl.zst")
            && !registered.contains(name)
        {
            match reconcile_orphan_archive(pool, root, name, writer).await {
                Ok(true) => eprintln!("Recovered Cold Archive catalog from orphan: {name}"),
                Ok(false) => eprintln!(
                    "Cold Archive orphan retained because its conversation is still live: {name}"
                ),
                Err(error) => eprintln!(
                    "Cold Archive orphan retained for manual reconciliation ({name}): {error}"
                ),
            }
        }
    }
    Ok(())
}

async fn mark_archive_corrupt(
    pool: &SqlitePool,
    writer: Option<&crate::sqlite_writer::SqliteWriteQueue>,
    archive_id: String,
) {
    #[cfg(not(test))]
    let _ = pool;
    if let Some(writer) = writer {
        if let Err(error) = writer
            .execute(
                "cold-archive-mark-corrupt",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "UPDATE cold_archives SET status='corrupt' WHERE id=?",
                    vec![crate::sqlite_writer::SqliteValue::Text(archive_id.clone())],
                )],
            )
            .await
        {
            eprintln!(
                "Cold Archive corruption status update was deferred for {archive_id}: {error}"
            );
        }
    } else {
        #[cfg(test)]
        {
            let _ = sqlx::query("UPDATE cold_archives SET status='corrupt' WHERE id=?")
                .bind(archive_id)
                .execute(pool)
                .await;
        }
    }
}

async fn load_archive_bytes(
    pool: SqlitePool,
    root: PathBuf,
    archive_id: String,
    writer: Option<&crate::sqlite_writer::SqliteWriteQueue>,
) -> Result<(Vec<u8>, String), String> {
    let row = sqlx::query(
        "SELECT relative_path,archive_sha256,payload_sha256,compressed_size_bytes, \
                uncompressed_size_bytes,record_count,format_version,codec \
         FROM cold_archives WHERE id=? AND status='ready'",
    )
    .bind(archive_id.clone())
    .fetch_optional(&pool)
    .await
    .map_err(|error| error.to_string())?
    .ok_or_else(|| "Cold Archive not found or not ready".to_string())?;
    let relative: String = row
        .try_get("relative_path")
        .map_err(|error| error.to_string())?;
    let archive_hash: String = row
        .try_get("archive_sha256")
        .map_err(|error| error.to_string())?;
    let payload_hash: String = row
        .try_get("payload_sha256")
        .map_err(|error| error.to_string())?;
    let expected_size: i64 = row
        .try_get("compressed_size_bytes")
        .map_err(|error| error.to_string())?;
    let expected_payload_size: i64 = row
        .try_get("uncompressed_size_bytes")
        .map_err(|error| error.to_string())?;
    let expected_record_count: i64 = row
        .try_get("record_count")
        .map_err(|error| error.to_string())?;
    let format_version: i64 = row
        .try_get("format_version")
        .map_err(|error| error.to_string())?;
    let codec: String = row.try_get("codec").map_err(|error| error.to_string())?;
    if !(1..=FORMAT_VERSION).contains(&format_version) || codec != "zstd" {
        return Err("Cold Archive format or codec version is unsupported".into());
    }
    let path = match safe_archive_path(&root, &relative) {
        Ok(path) => path,
        Err(error) => {
            mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
            return Err(error);
        }
    };
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) => {
            mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
            return Err(format!("Cold Archive file unavailable: {error}"));
        }
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_COMPRESSED_ARCHIVE_BYTES
        || metadata.len() as i64 != expected_size
    {
        mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
        return Err("Cold Archive size does not match its catalog entry".into());
    }
    let compressed = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
            return Err(error.to_string());
        }
    };
    if sha256(&compressed) != archive_hash {
        mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
        return Err("Cold Archive SHA-256 verification failed".into());
    }
    let payload = match decode_archive(&compressed) {
        Ok(payload) => payload,
        Err(error) => {
            mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
            return Err(error);
        }
    };
    if payload.len() as i64 != expected_payload_size {
        mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
        return Err("Cold Archive uncompressed size does not match its catalog entry".into());
    }
    if sha256(&payload) != payload_hash {
        mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
        return Err("Cold Archive payload SHA-256 verification failed".into());
    }
    let records = match parse_records(&payload) {
        Ok(records) => records,
        Err(error) => {
            mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
            return Err(error);
        }
    };
    if records.len() as i64 != expected_record_count {
        mark_archive_corrupt(&pool, writer, archive_id.clone()).await;
        return Err("Cold Archive record count does not match its catalog entry".into());
    }
    Ok((payload, archive_hash))
}

async fn load_archive_bytes_postgres(
    pool: &sqlx::PgPool,
    root: PathBuf,
    archive_id: String,
) -> Result<(Vec<u8>, String), String> {
    let row = sqlx::query(
        "SELECT relative_path,archive_sha256,payload_sha256,compressed_size_bytes,uncompressed_size_bytes,record_count,format_version,codec \
         FROM user_domain.cold_archives WHERE id=$1 AND status='ready'",
    ).bind(&archive_id).fetch_optional(pool).await.map_err(|e| e.to_string())?
        .ok_or_else(|| "Cold Archive not found or not ready".to_owned())?;
    let relative: String = row.try_get("relative_path").map_err(|e| e.to_string())?;
    let archive_hash: String = row.try_get("archive_sha256").map_err(|e| e.to_string())?;
    let payload_hash: String = row.try_get("payload_sha256").map_err(|e| e.to_string())?;
    let expected_size: i64 = row
        .try_get("compressed_size_bytes")
        .map_err(|e| e.to_string())?;
    let expected_payload_size: i64 = row
        .try_get("uncompressed_size_bytes")
        .map_err(|e| e.to_string())?;
    let expected_records: i64 = row.try_get("record_count").map_err(|e| e.to_string())?;
    let format_version: i64 = row.try_get("format_version").map_err(|e| e.to_string())?;
    let codec: String = row.try_get("codec").map_err(|e| e.to_string())?;
    if !(1..=FORMAT_VERSION).contains(&format_version) || codec != "zstd" {
        return Err("Cold Archive format or codec version is unsupported".into());
    }
    let path = safe_archive_path(&root, &relative)?;
    let metadata =
        fs::symlink_metadata(&path).map_err(|e| format!("Cold Archive file unavailable: {e}"))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_COMPRESSED_ARCHIVE_BYTES
        || metadata.len() as i64 != expected_size
    {
        let _ = sqlx::query("UPDATE user_domain.cold_archives SET status='corrupt' WHERE id=$1")
            .bind(&archive_id)
            .execute(pool)
            .await;
        return Err("Cold Archive size does not match its catalog entry".into());
    }
    let compressed = fs::read(&path).map_err(|e| e.to_string())?;
    let fail = |message: &str| message.to_owned();
    if sha256(&compressed) != archive_hash {
        let _ = sqlx::query("UPDATE user_domain.cold_archives SET status='corrupt' WHERE id=$1")
            .bind(&archive_id)
            .execute(pool)
            .await;
        return Err(fail("Cold Archive SHA-256 verification failed"));
    }
    let payload = match decode_archive(&compressed) {
        Ok(payload) => payload,
        Err(error) => {
            let _ =
                sqlx::query("UPDATE user_domain.cold_archives SET status='corrupt' WHERE id=$1")
                    .bind(&archive_id)
                    .execute(pool)
                    .await;
            return Err(error);
        }
    };
    let records = match parse_records(&payload) {
        Ok(records) => records,
        Err(error) => {
            let _ =
                sqlx::query("UPDATE user_domain.cold_archives SET status='corrupt' WHERE id=$1")
                    .bind(&archive_id)
                    .execute(pool)
                    .await;
            return Err(error);
        }
    };
    if payload.len() as i64 != expected_payload_size
        || sha256(&payload) != payload_hash
        || records.len() as i64 != expected_records
    {
        let _ = sqlx::query("UPDATE user_domain.cold_archives SET status='corrupt' WHERE id=$1")
            .bind(&archive_id)
            .execute(pool)
            .await;
        return Err("Cold Archive payload metadata verification failed".into());
    }
    Ok((payload, archive_hash))
}

async fn archive_one_conversation(
    pool: SqlitePool,
    root: PathBuf,
    conversation_id: String,
    writer: Option<crate::sqlite_writer::SqliteWriteQueue>,
) -> Result<(String, usize), String> {
    let conversation = sqlx::query(
        "SELECT id,title,created_at,updated_at,project_id,is_archived FROM conversations WHERE id=?")
        .bind(conversation_id.clone()).fetch_optional(&pool).await.map_err(|error| error.to_string())?
        .ok_or_else(|| "Conversation disappeared before archive".to_string())?;
    let project_id: Option<String> = conversation
        .try_get("project_id")
        .map_err(|error| error.to_string())?;
    if project_id.is_some() {
        return Err("Project-owned conversations are not eligible".into());
    }
    let original_updated_at: String = conversation
        .try_get("updated_at")
        .map_err(|error| error.to_string())?;
    let content_bytes: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(length(CAST(content AS BLOB))),0) FROM messages WHERE conversation_id=?",
    ).bind(conversation_id.clone()).fetch_one(&pool).await.map_err(|error| error.to_string())?;
    let largest_message_bytes: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(length(CAST(content AS BLOB))),0) FROM messages WHERE conversation_id=?",
    ).bind(conversation_id.clone()).fetch_one(&pool).await.map_err(|error| error.to_string())?;
    if content_bytes < 0
        || content_bytes as u64 > MAX_UNCOMPRESSED_ARCHIVE_BYTES
        || largest_message_bytes < 0
        || largest_message_bytes as u64 > 8 * 1024 * 1024
    {
        return Err(
            "Conversation exceeds the Cold Archive payload or per-message size limit".into(),
        );
    }

    let messages = sqlx::query(
        "SELECT id,conversation_id,role,content,evidence_envelope_json,created_at \
         FROM messages WHERE conversation_id=? ORDER BY rowid",
    )
    .bind(conversation_id.clone())
    .fetch_all(&pool)
    .await
    .map_err(|error| error.to_string())?;
    let message_ids = messages
        .iter()
        .map(|row| {
            row.try_get::<String, _>("id")
                .map_err(|error| error.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    if !message_ids.is_empty() {
        let marks = std::iter::repeat_n("?", message_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let attachment_sql =
            format!("SELECT COUNT(*) FROM attachments WHERE message_id IN ({marks})");
        let mut query = sqlx::query_scalar::<_, i64>(&attachment_sql);
        for id in &message_ids {
            query = query.bind(id.clone());
        }
        if query
            .fetch_one(&pool)
            .await
            .map_err(|error| error.to_string())?
            > 0
        {
            return Err(
                "Conversation contains attachments not supported by this archive format".into(),
            );
        }
    }

    let mut records = vec![ArchiveRecord::Conversation {
        id: conversation
            .try_get("id")
            .map_err(|error| error.to_string())?,
        title: conversation
            .try_get("title")
            .map_err(|error| error.to_string())?,
        created_at: conversation
            .try_get("created_at")
            .map_err(|error| error.to_string())?,
        updated_at: conversation
            .try_get("updated_at")
            .map_err(|error| error.to_string())?,
        is_archived: conversation
            .try_get("is_archived")
            .map_err(|error| error.to_string())?,
    }];
    for row in &messages {
        records.push(ArchiveRecord::Message {
            id: row.try_get("id").map_err(|error| error.to_string())?,
            conversation_id: row
                .try_get("conversation_id")
                .map_err(|error| error.to_string())?,
            role: row.try_get("role").map_err(|error| error.to_string())?,
            content: row.try_get("content").map_err(|error| error.to_string())?,
            evidence_envelope_json: row
                .try_get("evidence_envelope_json")
                .map_err(|error| error.to_string())?,
            created_at: row
                .try_get("created_at")
                .map_err(|error| error.to_string())?,
        });
    }
    if !message_ids.is_empty() {
        let marks = std::iter::repeat_n("?", message_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let link_sql = format!(
            "SELECT id,message_id FROM query_executions WHERE message_id IN ({marks}) \
             AND status IN ('answered','failed','interrupted')"
        );
        let mut query = sqlx::query(&link_sql);
        for id in &message_ids {
            query = query.bind(id.clone());
        }
        for row in query
            .fetch_all(&pool)
            .await
            .map_err(|error| error.to_string())?
        {
            records.push(ArchiveRecord::QueryLink {
                query_execution_id: row.try_get("id").map_err(|error| error.to_string())?,
                message_id: row
                    .try_get("message_id")
                    .map_err(|error| error.to_string())?,
            });
        }

        let retrieval_link_sql =
            format!("SELECT id,message_id FROM retrieval_runs WHERE message_id IN ({marks})");
        let mut retrieval_query = sqlx::query(&retrieval_link_sql);
        for id in &message_ids {
            retrieval_query = retrieval_query.bind(id.clone());
        }
        for row in retrieval_query
            .fetch_all(&pool)
            .await
            .map_err(|error| error.to_string())?
        {
            records.push(ArchiveRecord::RetrievalLink {
                retrieval_run_id: row.try_get("id").map_err(|error| error.to_string())?,
                message_id: row
                    .try_get("message_id")
                    .map_err(|error| error.to_string())?,
            });
        }
    }

    let payload = encode_records(&records)?;
    let compressed = zstd::stream::encode_all(Cursor::new(&payload), 9)
        .map_err(|error| format!("Zstd compression failed: {error}"))?;
    if compressed.len() as u64 > MAX_COMPRESSED_ARCHIVE_BYTES
        || payload.len() as u64 > MAX_UNCOMPRESSED_ARCHIVE_BYTES
    {
        return Err("Conversation exceeds Cold Archive size limits".into());
    }
    if decode_archive(&compressed)? != payload || parse_records(&payload)?.len() != records.len() {
        return Err("Cold Archive post-compression verification failed".into());
    }

    let archive_id = Uuid::new_v4().to_string();
    let relative = archive_file_name(&archive_id);
    let final_path = safe_archive_path(&root, &relative)?;
    let staging = root.join(format!(".staging-{archive_id}"));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
            .map_err(|error| error.to_string())?;
        file.write_all(&compressed)
            .map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
    }
    fs::rename(&staging, &final_path)
        .map_err(|error| format!("Atomic archive publication failed: {error}"))?;

    let archive_hash = sha256(&compressed);
    let payload_hash = sha256(&payload);
    let created_at: String = conversation
        .try_get("created_at")
        .map_err(|error| error.to_string())?;
    let updated_at: String = conversation
        .try_get("updated_at")
        .map_err(|error| error.to_string())?;
    let title: String = conversation
        .try_get("title")
        .map_err(|error| error.to_string())?;
    let is_archived: i64 = conversation
        .try_get("is_archived")
        .map_err(|error| error.to_string())?;
    let mut statements = Vec::with_capacity(3 + messages.len() * 8);
    statements.push(
        crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO cold_archives(id,format_version,codec,relative_path,archive_sha256,payload_sha256,compressed_size_bytes,uncompressed_size_bytes,record_count,status) VALUES (?,?,'zstd',?,?,?,?,?,?,'ready')",
            vec![
                crate::sqlite_writer::SqliteValue::Text(archive_id.clone()),
                crate::sqlite_writer::SqliteValue::Integer(FORMAT_VERSION),
                crate::sqlite_writer::SqliteValue::Text(relative.clone()),
                crate::sqlite_writer::SqliteValue::Text(archive_hash.clone()),
                crate::sqlite_writer::SqliteValue::Text(payload_hash.clone()),
                crate::sqlite_writer::SqliteValue::Integer(compressed.len() as i64),
                crate::sqlite_writer::SqliteValue::Integer(payload.len() as i64),
                crate::sqlite_writer::SqliteValue::Integer(records.len() as i64),
            ],
        )
        .expect_rows_affected(1),
    );
    statements.push(
        crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO cold_archive_conversations(archive_id,conversation_id,title,created_at,updated_at,message_count,is_archived) VALUES (?,?,?,?,?,?,?)",
            vec![
                crate::sqlite_writer::SqliteValue::Text(archive_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(title.clone()),
                crate::sqlite_writer::SqliteValue::Text(created_at.clone()),
                crate::sqlite_writer::SqliteValue::Text(updated_at.clone()),
                crate::sqlite_writer::SqliteValue::Integer(messages.len() as i64),
                crate::sqlite_writer::SqliteValue::Integer(is_archived),
            ],
        )
        .expect_rows_affected(1),
    );
    for row in &messages {
        let role: String = row.try_get("role").map_err(|error| error.to_string())?;
        if role != "user" && role != "assistant" {
            continue;
        }
        let message_id: String = row.try_get("id").map_err(|error| error.to_string())?;
        let content: String = row.try_get("content").map_err(|error| error.to_string())?;
        for term in search_terms(&content) {
            statements.push(crate::sqlite_writer::WriteStatement::new(
                "INSERT OR IGNORE INTO cold_archive_terms(archive_id,conversation_id,message_id,term) VALUES (?,?,?,?)",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(archive_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(message_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(term),
                ],
            ));
        }
    }
    // The final conditional DELETE is the transaction's compare-and-swap. It
    // rechecks every safety predicate under the Writer transaction so the
    // archive cannot remove a conversation that changed during compression.
    statements.push(
        crate::sqlite_writer::WriteStatement::new(
            "DELETE FROM conversations WHERE id=? AND project_id IS NULL AND updated_at=?              AND (SELECT COUNT(*) FROM messages WHERE conversation_id=?)=?              AND (SELECT COUNT(*) FROM attachments a JOIN messages m ON m.id=a.message_id WHERE m.conversation_id=?)=0              AND (SELECT COUNT(*) FROM query_executions q JOIN messages m ON m.id=q.message_id WHERE m.conversation_id=? AND q.status NOT IN ('answered','failed','interrupted'))=0              AND (SELECT COUNT(*) FROM query_executions WHERE status IN ('planned','retrieved') AND lease_expires_at>CURRENT_TIMESTAMP)=0",
            vec![
                crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(original_updated_at.clone()),
                crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                crate::sqlite_writer::SqliteValue::Integer(messages.len() as i64),
                crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
            ],
        )
        .expect_rows_affected(1),
    );

    if let Some(writer) = writer.as_ref() {
        writer.execute("cold-archive.archive", statements).await
            .map_err(|error| {
                if error.contains("expected 1 affected row(s), received 0") {
                    "Conversation or execution state changed while the archive was being prepared; retry later".to_owned()
                } else {
                    error
                }
            })?;
    } else {
        #[cfg(test)]
        {
            let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
            sqlx::query(
                "INSERT INTO cold_archives(id,format_version,codec,relative_path,archive_sha256,payload_sha256,compressed_size_bytes,uncompressed_size_bytes,record_count,status) VALUES (?,?,'zstd',?,?,?,?,?,?,'ready')",
            ).bind(archive_id.clone()).bind(FORMAT_VERSION).bind(relative.clone())
             .bind(archive_hash.clone()).bind(payload_hash.clone()).bind(compressed.len() as i64)
             .bind(payload.len() as i64).bind(records.len() as i64)
             .execute(&mut *tx).await.map_err(|error| error.to_string())?;
            sqlx::query(
                "INSERT INTO cold_archive_conversations(archive_id,conversation_id,title,created_at,updated_at,message_count,is_archived) VALUES (?,?,?,?,?,?,?)",
            ).bind(archive_id.clone()).bind(conversation_id.clone()).bind(title.clone())
             .bind(created_at.clone()).bind(updated_at.clone()).bind(messages.len() as i64)
             .bind(is_archived).execute(&mut *tx).await.map_err(|error| error.to_string())?;
            for row in &messages {
                let role: String = row.try_get("role").map_err(|error| error.to_string())?;
                if role != "user" && role != "assistant" {
                    continue;
                }
                let message_id: String = row.try_get("id").map_err(|error| error.to_string())?;
                let content: String = row.try_get("content").map_err(|error| error.to_string())?;
                for term in search_terms(&content) {
                    sqlx::query("INSERT OR IGNORE INTO cold_archive_terms(archive_id,conversation_id,message_id,term) VALUES (?,?,?,?)")
                        .bind(archive_id.clone()).bind(conversation_id.clone()).bind(message_id.clone()).bind(term)
                        .execute(&mut *tx).await.map_err(|error| error.to_string())?;
                }
            }
            let current_updated_at: Option<String> = sqlx::query_scalar(
                "SELECT updated_at FROM conversations WHERE id=? AND project_id IS NULL",
            )
            .bind(conversation_id.clone())
            .fetch_optional(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
            let current_message_count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id=?")
                    .bind(conversation_id.clone())
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|error| error.to_string())?;
            let current_attachment_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM attachments a JOIN messages m ON m.id=a.message_id WHERE m.conversation_id=?",
            ).bind(conversation_id.clone()).fetch_one(&mut *tx).await.map_err(|error| error.to_string())?;
            let linked_active_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM query_executions q JOIN messages m ON m.id=q.message_id WHERE m.conversation_id=? AND q.status NOT IN ('answered','failed','interrupted')",
            ).bind(conversation_id.clone()).fetch_one(&mut *tx).await.map_err(|error| error.to_string())?;
            let any_active_execution: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM query_executions WHERE status IN ('planned','retrieved') AND lease_expires_at>CURRENT_TIMESTAMP",
            ).fetch_one(&mut *tx).await.map_err(|error| error.to_string())?;
            if current_updated_at.as_deref() != Some(original_updated_at.as_str())
                || current_message_count != messages.len() as i64
                || current_attachment_count != 0
                || linked_active_count != 0
                || any_active_execution != 0
            {
                return Err("Conversation or execution state changed while the archive was being prepared; retry later".into());
            }
            let deleted = sqlx::query(
                "DELETE FROM conversations WHERE id=? AND project_id IS NULL AND updated_at=?",
            )
            .bind(conversation_id.clone())
            .bind(original_updated_at.clone())
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
            if deleted.rows_affected() != 1 {
                return Err("Conversation ownership changed before archive commit".to_string());
            }
            tx.commit().await.map_err(|error| error.to_string())?;
        }
        #[cfg(not(test))]
        {
            return Err("Cold Archive requires the SQLite Writer queue".into());
        }
    }
    Ok((archive_id, messages.len()))
}

pub(crate) async fn recover_orphan_files_postgres(
    pool: &sqlx::PgPool,
    root: &FsPath,
) -> Result<usize, String> {
    fs::create_dir_all(root).map_err(|e| format!("Cold Archive directory creation failed: {e}"))?;
    let entries = fs::read_dir(root).map_err(|e| e.to_string())?;
    let mut recovered = 0usize;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("archive-") || !name.ends_with(".jsonl.zst") {
            continue;
        }
        let archive_id = match name
            .strip_prefix("archive-")
            .and_then(|v| v.strip_suffix(".jsonl.zst"))
        {
            Some(value) if Uuid::parse_str(value).is_ok() => value.to_owned(),
            _ => continue,
        };
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM user_domain.cold_archives WHERE id=$1 OR relative_path=$2)",
        ).bind(&archive_id).bind(&name).fetch_one(pool).await.map_err(|e| e.to_string())?;
        if exists {
            continue;
        }

        let metadata = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if metadata.file_type().is_symlink()
            || !metadata.is_file()
            || metadata.len() == 0
            || metadata.len() > MAX_COMPRESSED_ARCHIVE_BYTES
        {
            return Err(format!(
                "Cold Archive orphan {name} is not a bounded regular file"
            ));
        }
        let compressed = fs::read(entry.path()).map_err(|e| e.to_string())?;
        let payload = decode_archive(&compressed)?;
        let records = parse_records(&payload)?;
        let mut conversation: Option<(String, String, String, String, i64)> = None;
        let mut messages = Vec::new();
        let mut ids = HashSet::new();
        for record in &records {
            match record {
                ArchiveRecord::Conversation {
                    id,
                    title,
                    created_at,
                    updated_at,
                    is_archived,
                } => {
                    if conversation.is_some() {
                        return Err(format!("Orphan {name} contains multiple conversations"));
                    }
                    conversation = Some((
                        id.clone(),
                        title.clone(),
                        created_at.clone(),
                        updated_at.clone(),
                        *is_archived,
                    ));
                }
                ArchiveRecord::Message {
                    id,
                    conversation_id,
                    role,
                    content,
                    ..
                } => {
                    if !ids.insert(id.clone()) {
                        return Err(format!("Orphan {name} contains duplicate message IDs"));
                    }
                    messages.push((
                        id.clone(),
                        conversation_id.clone(),
                        role.clone(),
                        content.clone(),
                    ));
                }
                _ => {}
            }
        }
        let (conversation_id, title, created_at, updated_at, is_archived) =
            conversation.ok_or_else(|| format!("Orphan {name} has no conversation record"))?;
        if messages
            .iter()
            .any(|(_, owner, _, _)| owner != &conversation_id)
        {
            return Err(format!(
                "Orphan {name} contains a message owned by another conversation"
            ));
        }
        for record in &records {
            match record {
                ArchiveRecord::QueryLink { message_id, .. }
                | ArchiveRecord::RetrievalLink { message_id, .. }
                    if !ids.contains(message_id) =>
                {
                    return Err(format!("Orphan {name} contains a dangling execution link"))
                }
                _ => {}
            }
        }
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM user_domain.conversations WHERE id=$1)",
        )
        .bind(&conversation_id)
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())?;
        if live {
            // The file may still be referenced by the legacy SQLite catalog while
            // User-domain import is incomplete. Never delete it during cutover.
            // A later reviewed import can attach the catalog row safely.
            continue;
        }

        let archive_hash = sha256(&compressed);
        let payload_hash = sha256(&payload);
        let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
        let inserted = sqlx::query(
            "INSERT INTO user_domain.cold_archives \
             (id,format_version,codec,relative_path,archive_sha256,payload_sha256,compressed_size_bytes,uncompressed_size_bytes,record_count,status) \
             VALUES($1,$2,'zstd',$3,$4,$5,$6,$7,$8,'ready') ON CONFLICT DO NOTHING",
        ).bind(&archive_id).bind(FORMAT_VERSION).bind(&name).bind(&archive_hash)
         .bind(&payload_hash).bind(compressed.len() as i64).bind(payload.len() as i64)
         .bind(records.len() as i64).execute(&mut *tx).await.map_err(|e| e.to_string())?;
        if inserted.rows_affected() == 0 {
            tx.rollback().await.map_err(|e| e.to_string())?;
            continue;
        }
        sqlx::query(
            "INSERT INTO user_domain.cold_archive_conversations \
             (archive_id,conversation_id,title,created_at,updated_at,message_count,is_archived) \
             VALUES($1,$2,$3,$4,$5,$6,$7)",
        )
        .bind(&archive_id)
        .bind(&conversation_id)
        .bind(&title)
        .bind(&created_at)
        .bind(&updated_at)
        .bind(messages.len() as i64)
        .bind(is_archived != 0)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        for (message_id, _, role, content) in &messages {
            if role != "user" && role != "assistant" {
                continue;
            }
            for term in search_terms(content) {
                sqlx::query(
                    "INSERT INTO user_domain.cold_archive_terms(archive_id,conversation_id,message_id,term) \
                     VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
                ).bind(&archive_id).bind(&conversation_id).bind(message_id).bind(term)
                 .execute(&mut *tx).await.map_err(|e| e.to_string())?;
            }
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        recovered += 1;
    }
    Ok(recovered)
}

async fn archive_one_conversation_postgres(
    user_pool: &sqlx::PgPool,
    evidence_pool: &sqlx::PgPool,
    root: PathBuf,
    conversation_id: String,
) -> Result<(String, usize), String> {
    use sqlx::Row;

    let conversation = sqlx::query(
        "SELECT id,title,created_at::text AS created_at,updated_at::text AS updated_at,project_id,is_archived \
         FROM user_domain.conversations WHERE id=$1",
    ).bind(&conversation_id).fetch_optional(user_pool).await.map_err(|e| e.to_string())?
        .ok_or_else(|| "Conversation disappeared before archive".to_owned())?;
    let project_id: Option<String> = conversation
        .try_get("project_id")
        .map_err(|e| e.to_string())?;
    if project_id.is_some() {
        return Err("Project-owned conversations are not eligible".into());
    }
    let original_updated_at: String = conversation
        .try_get("updated_at")
        .map_err(|e| e.to_string())?;
    let messages = sqlx::query(
        "SELECT id,conversation_id,role,content,evidence_envelope_json::text AS evidence_envelope_json,created_at::text AS created_at \
         FROM user_domain.messages WHERE conversation_id=$1 ORDER BY sequence_no,id",
    ).bind(&conversation_id).fetch_all(user_pool).await.map_err(|e| e.to_string())?;
    let message_ids = messages
        .iter()
        .map(|row| row.try_get::<String, _>("id").map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let content_bytes: usize = messages.iter().try_fold(0usize, |total, row| {
        let content: String = row
            .try_get("content")
            .map_err(|e: sqlx::Error| e.to_string())?;
        total
            .checked_add(content.len())
            .ok_or_else(|| "Cold Archive payload size overflow".to_owned())
    })?;
    if content_bytes as u64 > MAX_UNCOMPRESSED_ARCHIVE_BYTES
        || messages.iter().any(|row| {
            row.try_get::<String, _>("content")
                .map(|v| v.len() > 8 * 1024 * 1024)
                .unwrap_or(true)
        })
    {
        return Err(
            "Conversation exceeds the Cold Archive payload or per-message size limit".into(),
        );
    }
    let attachment_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM user_domain.attachments a \
         JOIN user_domain.messages m ON m.id=a.message_id WHERE m.conversation_id=$1",
    )
    .bind(&conversation_id)
    .fetch_one(user_pool)
    .await
    .map_err(|e| e.to_string())?;
    if attachment_count > 0 {
        return Err(
            "Conversation contains attachments not supported by this archive format".into(),
        );
    }

    let active_linked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM evidence.query_executions \
         WHERE message_id=ANY($1) AND status NOT IN ('answered','failed','interrupted')",
    )
    .bind(&message_ids)
    .fetch_one(evidence_pool)
    .await
    .map_err(|e| e.to_string())?;
    let active_global: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM evidence.query_executions \
         WHERE status IN ('planned','retrieved') AND lease_expires_at>now()",
    )
    .fetch_one(evidence_pool)
    .await
    .map_err(|e| e.to_string())?;
    if active_linked > 0 || active_global > 0 {
        return Err("Conversation has active QueryExecution state".into());
    }

    let mut records = vec![ArchiveRecord::Conversation {
        id: conversation.try_get("id").map_err(|e| e.to_string())?,
        title: conversation.try_get("title").map_err(|e| e.to_string())?,
        created_at: conversation
            .try_get("created_at")
            .map_err(|e| e.to_string())?,
        updated_at: original_updated_at.clone(),
        is_archived: if conversation
            .try_get::<bool, _>("is_archived")
            .map_err(|e| e.to_string())?
        {
            1
        } else {
            0
        },
    }];
    for row in &messages {
        records.push(ArchiveRecord::Message {
            id: row.try_get("id").map_err(|e| e.to_string())?,
            conversation_id: row.try_get("conversation_id").map_err(|e| e.to_string())?,
            role: row.try_get("role").map_err(|e| e.to_string())?,
            content: row.try_get("content").map_err(|e| e.to_string())?,
            evidence_envelope_json: row
                .try_get("evidence_envelope_json")
                .map_err(|e| e.to_string())?,
            created_at: row.try_get("created_at").map_err(|e| e.to_string())?,
        });
    }
    if !message_ids.is_empty() {
        let query_rows = sqlx::query(
            "SELECT id,message_id FROM evidence.query_executions \
             WHERE message_id=ANY($1) AND status IN ('answered','failed','interrupted')",
        )
        .bind(&message_ids)
        .fetch_all(evidence_pool)
        .await
        .map_err(|e| e.to_string())?;
        for row in query_rows {
            records.push(ArchiveRecord::QueryLink {
                query_execution_id: row.try_get("id").map_err(|e| e.to_string())?,
                message_id: row.try_get("message_id").map_err(|e| e.to_string())?,
            });
        }
        let retrieval_rows = sqlx::query(
            "SELECT id,message_id FROM evidence.retrieval_runs WHERE message_id=ANY($1)",
        )
        .bind(&message_ids)
        .fetch_all(evidence_pool)
        .await
        .map_err(|e| e.to_string())?;
        for row in retrieval_rows {
            records.push(ArchiveRecord::RetrievalLink {
                retrieval_run_id: row.try_get("id").map_err(|e| e.to_string())?,
                message_id: row.try_get("message_id").map_err(|e| e.to_string())?,
            });
        }
    }

    let payload = encode_records(&records)?;
    let compressed = zstd::stream::encode_all(Cursor::new(&payload), 9)
        .map_err(|e| format!("Zstd compression failed: {e}"))?;
    if compressed.len() as u64 > MAX_COMPRESSED_ARCHIVE_BYTES
        || decode_archive(&compressed)? != payload
    {
        return Err("Cold Archive compression verification or size limit failed".into());
    }
    fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let archive_id = Uuid::new_v4().to_string();
    let relative = archive_file_name(&archive_id);
    let final_path = safe_archive_path(&root, &relative)?;
    let staging = root.join(format!(".staging-{archive_id}"));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
            .map_err(|e| e.to_string())?;
        file.write_all(&compressed).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
    }
    fs::rename(&staging, &final_path)
        .map_err(|e| format!("Atomic archive publication failed: {e}"))?;

    let archive_hash = sha256(&compressed);
    let payload_hash = sha256(&payload);
    let title: String = records
        .iter()
        .find_map(|record| match record {
            ArchiveRecord::Conversation { title, .. } => Some(title.clone()),
            _ => None,
        })
        .ok_or_else(|| "Archive conversation record is missing".to_owned())?;
    let created_at: String = records
        .iter()
        .find_map(|record| match record {
            ArchiveRecord::Conversation { created_at, .. } => Some(created_at.clone()),
            _ => None,
        })
        .ok_or_else(|| "Archive conversation timestamp is missing".to_owned())?;
    let is_archived = records
        .iter()
        .any(|record| matches!(record, ArchiveRecord::Conversation { is_archived: 1, .. }));

    let mut tx = user_pool.begin().await.map_err(|e| e.to_string())?;
    let locked = sqlx::query(
        "SELECT updated_at::text AS updated_at FROM user_domain.conversations \
         WHERE id=$1 AND project_id IS NULL FOR UPDATE",
    )
    .bind(&conversation_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let Some(locked) = locked else {
        let _ = fs::remove_file(&final_path);
        return Err("Conversation ownership changed before archive commit".into());
    };
    let current_updated_at: String = locked.try_get("updated_at").map_err(|e| e.to_string())?;
    let current_message_ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM user_domain.messages WHERE conversation_id=$1 ORDER BY sequence_no,id",
    )
    .bind(&conversation_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let mut expected_message_ids = message_ids.clone();
    expected_message_ids.sort();
    let mut actual_message_ids = current_message_ids.clone();
    actual_message_ids.sort();
    let current_attachments: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM user_domain.attachments a \
         JOIN user_domain.messages m ON m.id=a.message_id WHERE m.conversation_id=$1",
    )
    .bind(&conversation_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let active_linked_at_commit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM evidence.query_executions \
         WHERE message_id=ANY($1) AND status NOT IN ('answered','failed','interrupted')",
    )
    .bind(&message_ids)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let active_global_at_commit: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM evidence.query_executions \
         WHERE status IN ('planned','retrieved') AND lease_expires_at>now()",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if current_updated_at != original_updated_at
        || actual_message_ids != expected_message_ids
        || current_attachments != 0
        || active_linked_at_commit > 0
        || active_global_at_commit > 0
    {
        tx.rollback().await.map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&final_path);
        return Err("Conversation or execution state changed while its archive was being prepared; retry later".into());
    }

    sqlx::query(
        "INSERT INTO user_domain.cold_archives \
         (id,format_version,codec,relative_path,archive_sha256,payload_sha256,compressed_size_bytes,uncompressed_size_bytes,record_count,status) \
         VALUES ($1,$2,'zstd',$3,$4,$5,$6,$7,$8,'ready')",
    ).bind(&archive_id).bind(FORMAT_VERSION).bind(&relative).bind(&archive_hash)
     .bind(&payload_hash).bind(compressed.len() as i64).bind(payload.len() as i64)
     .bind(records.len() as i64).execute(&mut *tx).await.map_err(|e| e.to_string())?;
    sqlx::query(
        "INSERT INTO user_domain.cold_archive_conversations \
         (archive_id,conversation_id,title,created_at,updated_at,message_count,is_archived) \
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(&archive_id)
    .bind(&conversation_id)
    .bind(&title)
    .bind(&created_at)
    .bind(&original_updated_at)
    .bind(messages.len() as i64)
    .bind(is_archived)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    for row in &messages {
        let role: String = row.try_get("role").map_err(|e| e.to_string())?;
        if role != "user" && role != "assistant" {
            continue;
        }
        let message_id: String = row.try_get("id").map_err(|e| e.to_string())?;
        let content: String = row.try_get("content").map_err(|e| e.to_string())?;
        for term in search_terms(&content) {
            sqlx::query(
                "INSERT INTO user_domain.cold_archive_terms(archive_id,conversation_id,message_id,term) \
                 VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
            ).bind(&archive_id).bind(&conversation_id).bind(&message_id).bind(term)
             .execute(&mut *tx).await.map_err(|e| e.to_string())?;
        }
    }
    let deleted = sqlx::query(
        "DELETE FROM user_domain.conversations WHERE id=$1 AND project_id IS NULL \
         AND updated_at::text=$2",
    )
    .bind(&conversation_id)
    .bind(&original_updated_at)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if deleted.rows_affected() != 1 {
        tx.rollback().await.map_err(|e| e.to_string())?;
        let _ = fs::remove_file(&final_path);
        return Err("Conversation ownership changed before archive commit".into());
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok((archive_id, messages.len()))
}

async fn compact_eligible_postgres(
    user_pool: &sqlx::PgPool,
    evidence_pool: &sqlx::PgPool,
    root: PathBuf,
    days: i64,
    limit: usize,
) -> Result<CompactStats, String> {
    if !(180..=36500).contains(&days) {
        return Err("older_than_days must be between 180 and 36500".into());
    }
    let limit = limit.clamp(1, 100);
    let old_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM user_domain.conversations \
         WHERE project_id IS NULL AND updated_at <= now()-($1::BIGINT * interval '1 day')",
    )
    .bind(days)
    .fetch_one(user_pool)
    .await
    .map_err(|e| e.to_string())?;
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT c.id FROM user_domain.conversations c \
         WHERE c.project_id IS NULL AND c.updated_at <= now()-($1::BIGINT * interval '1 day') \
         AND NOT EXISTS(SELECT 1 FROM user_domain.attachments a JOIN user_domain.messages m ON m.id=a.message_id WHERE m.conversation_id=c.id) \
         AND NOT EXISTS(SELECT 1 FROM user_domain.cold_archive_conversations ca WHERE ca.conversation_id=c.id) \
         ORDER BY c.updated_at,c.id LIMIT $2",
    ).bind(days).bind(limit as i64).fetch_all(user_pool).await.map_err(|e| e.to_string())?;
    let active_global: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM evidence.query_executions \
         WHERE status IN ('planned','retrieved') AND lease_expires_at>now()",
    )
    .fetch_one(evidence_pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut stats = CompactStats {
        cutoff_days: days,
        conversations_archived: 0,
        messages_archived: 0,
        archives_created: Vec::new(),
        skipped_active_or_unsupported: 0,
        deferred_by_limit: old_count.saturating_sub(ids.len() as i64).max(0) as usize,
    };
    for id in ids {
        if active_global > 0 {
            stats.skipped_active_or_unsupported += 1;
            continue;
        }
        match archive_one_conversation_postgres(user_pool, evidence_pool, root.clone(), id).await {
            Ok((archive_id, count)) => {
                stats.conversations_archived += 1;
                stats.messages_archived += count;
                stats.archives_created.push(archive_id);
            }
            Err(error) => {
                eprintln!("PostgreSQL Cold Archive skipped a conversation: {error}");
                stats.skipped_active_or_unsupported += 1;
            }
        }
    }
    Ok(stats)
}

#[cfg(test)]
async fn compact_eligible(
    pool: SqlitePool,
    root: PathBuf,
    days: i64,
    limit: usize,
) -> Result<CompactStats, String> {
    compact_eligible_with_writer(pool, root, days, limit, None).await
}

async fn compact_eligible_with_writer(
    pool: SqlitePool,
    root: PathBuf,
    days: i64,
    limit: usize,
    writer: Option<crate::sqlite_writer::SqliteWriteQueue>,
) -> Result<CompactStats, String> {
    if !(180..=36500).contains(&days) {
        return Err("older_than_days must be between 180 and 36500".into());
    }
    let limit = limit.clamp(1, 100);
    let old_personal_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM conversations c WHERE c.project_id IS NULL \
         AND c.updated_at <= datetime('now','-' || ? || ' days')",
    )
    .bind(days)
    .fetch_one(&pool)
    .await
    .map_err(|e| e.to_string())?;
    let eligible_count: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*) FROM conversations c
        WHERE c.project_id IS NULL
          AND c.updated_at <= datetime('now','-' || ? || ' days')
          AND NOT EXISTS (
            SELECT 1 FROM attachments a JOIN messages m ON m.id=a.message_id
            WHERE m.conversation_id=c.id)
          AND NOT EXISTS (
            SELECT 1 FROM messages m JOIN query_executions q ON q.message_id=m.id
            WHERE m.conversation_id=c.id AND q.status NOT IN ('answered','failed','interrupted'))
          AND NOT EXISTS (
            SELECT 1 FROM query_executions q
            WHERE q.status IN ('planned','retrieved') AND q.lease_expires_at>CURRENT_TIMESTAMP)
          AND NOT EXISTS (
            SELECT 1 FROM cold_archive_conversations ca WHERE ca.conversation_id=c.id)
    "#,
    )
    .bind(days)
    .fetch_one(&pool)
    .await
    .map_err(|e| e.to_string())?;
    let ids = sqlx::query_scalar::<_, String>(
        r#"
        SELECT c.id FROM conversations c
        WHERE c.project_id IS NULL
          AND c.updated_at <= datetime('now','-' || ? || ' days')
          AND NOT EXISTS (
            SELECT 1 FROM attachments a JOIN messages m ON m.id=a.message_id
            WHERE m.conversation_id=c.id)
          AND NOT EXISTS (
            SELECT 1 FROM messages m JOIN query_executions q ON q.message_id=m.id
            WHERE m.conversation_id=c.id AND q.status NOT IN ('answered','failed','interrupted'))
          AND NOT EXISTS (
            SELECT 1 FROM query_executions q
            WHERE q.status IN ('planned','retrieved') AND q.lease_expires_at>CURRENT_TIMESTAMP)
          AND NOT EXISTS (
            SELECT 1 FROM cold_archive_conversations ca WHERE ca.conversation_id=c.id)
        ORDER BY c.updated_at ASC,c.id ASC LIMIT ?
    "#,
    )
    .bind(days)
    .bind(limit as i64)
    .fetch_all(&pool)
    .await
    .map_err(|e| e.to_string())?;

    let mut stats = CompactStats {
        cutoff_days: days,
        conversations_archived: 0,
        messages_archived: 0,
        archives_created: Vec::new(),
        skipped_active_or_unsupported: old_personal_count.saturating_sub(eligible_count).max(0)
            as usize,
        deferred_by_limit: eligible_count.saturating_sub(ids.len() as i64).max(0) as usize,
    };
    for id in ids {
        match archive_one_conversation(pool.clone(), root.clone(), id.clone(), writer.clone()).await
        {
            Ok((archive_id, count)) => {
                stats.conversations_archived += 1;
                stats.messages_archived += count;
                stats.archives_created.push(archive_id);
            }
            Err(error) => {
                eprintln!("Cold Archive skipped {id}: {error}");
                stats.skipped_active_or_unsupported += 1;
            }
        }
    }
    Ok(stats)
}

async fn list_archives(pool: &SqlitePool) -> Result<Vec<ArchiveSummary>, String> {
    let rows = sqlx::query(
        r#"
        SELECT a.id,a.codec,a.format_version,a.archive_sha256,a.payload_sha256,
          a.compressed_size_bytes,a.uncompressed_size_bytes,a.record_count,a.created_at,a.status,
          COUNT(c.conversation_id) AS conversation_count
        FROM cold_archives a LEFT JOIN cold_archive_conversations c ON c.archive_id=a.id
        GROUP BY a.id ORDER BY a.created_at DESC
    "#,
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    rows.into_iter()
        .map(|row| {
            Ok(ArchiveSummary {
                id: row.try_get("id").map_err(|e| e.to_string())?,
                codec: row.try_get("codec").map_err(|e| e.to_string())?,
                format_version: row.try_get("format_version").map_err(|e| e.to_string())?,
                archive_sha256: row.try_get("archive_sha256").map_err(|e| e.to_string())?,
                payload_sha256: row.try_get("payload_sha256").map_err(|e| e.to_string())?,
                compressed_size_bytes: row
                    .try_get("compressed_size_bytes")
                    .map_err(|e| e.to_string())?,
                uncompressed_size_bytes: row
                    .try_get("uncompressed_size_bytes")
                    .map_err(|e| e.to_string())?,
                record_count: row.try_get("record_count").map_err(|e| e.to_string())?,
                created_at: row.try_get("created_at").map_err(|e| e.to_string())?,
                status: row.try_get("status").map_err(|e| e.to_string())?,
                conversation_count: row
                    .try_get("conversation_count")
                    .map_err(|e| e.to_string())?,
            })
        })
        .collect()
}

pub(crate) async fn resolve_archived_message(
    pool: SqlitePool,
    root: PathBuf,
    archive_id: String,
    conversation_id: String,
    message_id: String,
    writer: &crate::sqlite_writer::SqliteWriteQueue,
) -> Result<Option<Value>, String> {
    let (payload, _) = load_archive_bytes(pool, root, archive_id.clone(), Some(writer)).await?;
    let records = parse_records(&payload)?;
    let title = records.iter().find_map(|record| match record {
        ArchiveRecord::Conversation { id, title, .. } if id == &conversation_id => {
            Some(title.clone())
        }
        _ => None,
    });
    let Some(title) = title else {
        return Ok(None);
    };
    let message = records.iter().find_map(|record| match record {
        ArchiveRecord::Message {
            id,
            conversation_id: archived_conversation_id,
            role,
            content,
            evidence_envelope_json,
            created_at,
        } if id == &message_id && archived_conversation_id == &conversation_id => Some(json!({
            "source_kind": "archive_message",
            "source_id": id,
            "namespace": archive_id,
            "conversation_id": archived_conversation_id,
            "title": title,
            "role": role,
            "content": content,
            "evidence_envelope": evidence_envelope_json.as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok()),
            "created_at": created_at,
        })),
        _ => None,
    });
    Ok(message)
}

pub(crate) async fn search_archives(
    pool: SqlitePool,
    root: PathBuf,
    query: String,
    limit: usize,
    writer: Option<&crate::sqlite_writer::SqliteWriteQueue>,
) -> Result<Vec<ArchiveSearchHit>, String> {
    let terms = search_terms(&query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let mut query_builder = QueryBuilder::<Sqlite>::new(
        "SELECT t.archive_id,t.conversation_id,t.message_id,COUNT(DISTINCT t.term) AS matched_terms,c.title
         FROM cold_archive_terms t
         JOIN cold_archive_conversations c ON c.archive_id=t.archive_id AND c.conversation_id=t.conversation_id
         JOIN cold_archives a ON a.id=t.archive_id AND a.status='ready'
         WHERE t.term IN (",
    );
    let mut separated = query_builder.separated(", ");
    for term in terms.iter().cloned() {
        separated.push_bind(term);
    }
    separated.push_unseparated(
        ") AND c.restored_at IS NULL
         GROUP BY t.archive_id,t.conversation_id,t.message_id,c.title
         ORDER BY matched_terms DESC,c.updated_at DESC LIMIT ",
    );
    query_builder.push_bind((limit.clamp(1, MAX_SEARCH_HITS) * 4) as i64);
    let rows = query_builder
        .build()
        .fetch_all(&pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut by_archive: HashMap<String, Vec<(String, String, usize)>> = HashMap::new();
    let mut titles = HashMap::new();
    for row in rows {
        let archive: String = row.try_get("archive_id").map_err(|e| e.to_string())?;
        let conversation: String = row.try_get("conversation_id").map_err(|e| e.to_string())?;
        let message: String = row.try_get("message_id").map_err(|e| e.to_string())?;
        let matched: i64 = row.try_get("matched_terms").map_err(|e| e.to_string())?;
        let title: String = row.try_get("title").map_err(|e| e.to_string())?;
        titles.insert(conversation.clone(), title);
        by_archive.entry(archive).or_default().push((
            conversation,
            message,
            matched.max(0) as usize,
        ));
    }
    let mut archive_candidates = by_archive.into_iter().collect::<Vec<_>>();
    archive_candidates.sort_by(|left, right| {
        let left_score = left
            .1
            .iter()
            .map(|(_, _, matched)| *matched)
            .max()
            .unwrap_or(0);
        let right_score = right
            .1
            .iter()
            .map(|(_, _, matched)| *matched)
            .max()
            .unwrap_or(0);
        right_score.cmp(&left_score)
    });
    let mut hits = Vec::new();
    for (archive_id, candidates) in archive_candidates.into_iter().take(MAX_SEARCH_ARCHIVES) {
        let (payload, archive_hash) = match load_archive_bytes(
            pool.clone(),
            root.clone(),
            archive_id.clone(),
            writer,
        )
        .await
        {
            Ok(value) => value,
            Err(error) => {
                eprintln!("Cold Archive retrieval skipped corrupt/unavailable archive {archive_id}: {error}");
                continue;
            }
        };
        let wanted = candidates
            .iter()
            .map(|(_, id, _)| id.clone())
            .collect::<HashSet<_>>();
        for record in parse_records(&payload)? {
            if let ArchiveRecord::Message {
                id,
                conversation_id,
                role,
                content,
                created_at,
                ..
            } = record
            {
                if !wanted.contains(&id) || (role != "user" && role != "assistant") {
                    continue;
                }
                let matched = candidates
                    .iter()
                    .find(|(_, message, _)| message == &id)
                    .map(|(_, _, n)| *n)
                    .unwrap_or(0);
                let (content_excerpt, content_truncated) =
                    bounded_excerpt(&content, &terms, 12_000);
                hits.push(ArchiveSearchHit {
                    archive_id: archive_id.clone(),
                    conversation_title: titles.get(&conversation_id).cloned().unwrap_or_default(),
                    conversation_id,
                    message_id: id,
                    role,
                    content: content_excerpt,
                    created_at,
                    matched_terms: matched,
                    score: matched as f64 / terms.len() as f64,
                    archive_sha256: archive_hash.clone(),
                    content_truncated,
                });
            }
        }
    }
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    hits.truncate(limit.clamp(1, MAX_SEARCH_HITS));
    Ok(hits)
}

async fn restore_conversation(
    pool: SqlitePool,
    root: PathBuf,
    archive_id: String,
    conversation_id: String,
    writer: Option<crate::sqlite_writer::SqliteWriteQueue>,
) -> Result<usize, String> {
    let (payload, _) = load_archive_bytes(
        pool.clone(),
        root.clone(),
        archive_id.clone(),
        writer.as_ref(),
    )
    .await?;
    let mut conversation = None;
    let mut messages = Vec::new();
    let mut links = Vec::new();
    let mut retrieval_links = Vec::new();
    for record in parse_records(&payload)? {
        match &record {
            ArchiveRecord::Conversation {
                id,
                title,
                created_at,
                updated_at,
                is_archived,
            } if id == &conversation_id => {
                conversation = Some((
                    title.clone(),
                    created_at.clone(),
                    updated_at.clone(),
                    *is_archived,
                ));
            }
            ArchiveRecord::Message {
                conversation_id: owner,
                ..
            } if owner == &conversation_id => messages.push(record.clone()),
            ArchiveRecord::QueryLink { .. } => links.push(record),
            ArchiveRecord::RetrievalLink { .. } => retrieval_links.push(record),
            _ => {}
        }
    }
    let (title, created_at, updated_at, is_archived) =
        conversation.ok_or_else(|| "Conversation is not part of this Cold Archive".to_string())?;
    let message_ids = messages
        .iter()
        .filter_map(|record| match record {
            ArchiveRecord::Message { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    let mut statements =
        Vec::with_capacity(2 + messages.len() + links.len() + retrieval_links.len());
    statements.push(
        crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO conversations(id,project_id,title,is_archived,created_at,updated_at) VALUES (?,NULL,?,?,?,?)",
            vec![
                crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(title.clone()),
                crate::sqlite_writer::SqliteValue::Integer(is_archived),
                crate::sqlite_writer::SqliteValue::Text(created_at.clone()),
                crate::sqlite_writer::SqliteValue::Text(updated_at.clone()),
            ],
        )
        .expect_rows_affected(1),
    );
    for record in &messages {
        if let ArchiveRecord::Message {
            id,
            conversation_id: owner,
            role,
            content,
            evidence_envelope_json,
            created_at,
        } = record
        {
            statements.push(
                crate::sqlite_writer::WriteStatement::new(
                    "INSERT INTO messages(id,conversation_id,role,content,evidence_envelope_json,created_at) VALUES (?,?,?,?,?,?)",
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(owner.clone()),
                        crate::sqlite_writer::SqliteValue::Text(role.clone()),
                        crate::sqlite_writer::SqliteValue::Text(content.clone()),
                        evidence_envelope_json.clone()
                            .map(crate::sqlite_writer::SqliteValue::Text)
                            .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                        crate::sqlite_writer::SqliteValue::Text(created_at.clone()),
                    ],
                )
                .expect_rows_affected(1),
            );
        }
    }
    for record in &links {
        if let ArchiveRecord::QueryLink {
            query_execution_id,
            message_id,
        } = record
        {
            if !message_ids.contains(message_id) {
                continue;
            }
            statements.push(
                crate::sqlite_writer::WriteStatement::new(
                    "UPDATE query_executions SET message_id=? WHERE id=? AND (message_id IS NULL OR message_id=?)",
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(message_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(query_execution_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(message_id.clone()),
                    ],
                )
                .expect_rows_affected(1),
            );
        }
    }
    for record in &retrieval_links {
        if let ArchiveRecord::RetrievalLink {
            retrieval_run_id,
            message_id,
        } = record
        {
            if !message_ids.contains(message_id) {
                continue;
            }
            statements.push(
                crate::sqlite_writer::WriteStatement::new(
                    "UPDATE retrieval_runs SET message_id=? WHERE id=? AND (message_id IS NULL OR message_id=?)",
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(message_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(retrieval_run_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(message_id.clone()),
                    ],
                )
                .expect_rows_affected(1),
            );
        }
    }
    statements.push(
        crate::sqlite_writer::WriteStatement::new(
            "UPDATE cold_archive_conversations SET restored_at=CURRENT_TIMESTAMP WHERE archive_id=? AND conversation_id=? AND restored_at IS NULL",
            vec![
                crate::sqlite_writer::SqliteValue::Text(archive_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
            ],
        )
        .expect_rows_affected(1),
    );

    if let Some(writer) = writer.as_ref() {
        writer.execute("cold-archive.restore", statements).await
            .map_err(|error| {
                if error.contains("expected 1 affected row(s), received 0") {
                    "Cold Archive restore conflict: a QueryExecution, RetrievalRun or archive catalog link changed".to_owned()
                } else if error.contains("UNIQUE constraint failed: conversations.id") {
                    "Conversation already exists; refusing to overwrite live data".to_owned()
                } else {
                    error
                }
            })?;
    } else {
        #[cfg(test)]
        {
            let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
            let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE id=?")
                .bind(conversation_id.clone())
                .fetch_one(&mut *tx)
                .await
                .map_err(|error| error.to_string())?;
            if exists != 0 {
                return Err(
                    "Conversation already exists; refusing to overwrite live data".to_string(),
                );
            }
            sqlx::query("INSERT INTO conversations(id,project_id,title,is_archived,created_at,updated_at) VALUES (?,NULL,?,?,?,?)")
                .bind(conversation_id.clone()).bind(title).bind(is_archived).bind(created_at).bind(updated_at)
                .execute(&mut *tx).await.map_err(|error| error.to_string())?;
            for record in &messages {
                if let ArchiveRecord::Message {
                    id,
                    conversation_id,
                    role,
                    content,
                    evidence_envelope_json,
                    created_at,
                } = record
                {
                    sqlx::query("INSERT INTO messages(id,conversation_id,role,content,evidence_envelope_json,created_at) VALUES (?,?,?,?,?,?)")
                        .bind(id.clone()).bind(conversation_id.clone()).bind(role.clone()).bind(content.clone())
                        .bind(evidence_envelope_json.clone()).bind(created_at)
                        .execute(&mut *tx).await.map_err(|error| error.to_string())?;
                }
            }
            for record in &links {
                if let ArchiveRecord::QueryLink {
                    query_execution_id,
                    message_id,
                } = record
                {
                    if !message_ids.contains(message_id) {
                        continue;
                    }
                    let linked = sqlx::query("UPDATE query_executions SET message_id=? WHERE id=? AND (message_id IS NULL OR message_id=?)")
                        .bind(message_id.clone()).bind(query_execution_id.clone()).bind(message_id.clone())
                        .execute(&mut *tx).await.map_err(|error| error.to_string())?;
                    if linked.rows_affected() == 0 {
                        return Err(format!(
                            "QueryExecution {query_execution_id} could not be safely relinked"
                        ));
                    }
                }
            }
            for record in &retrieval_links {
                if let ArchiveRecord::RetrievalLink {
                    retrieval_run_id,
                    message_id,
                } = record
                {
                    if !message_ids.contains(message_id) {
                        continue;
                    }
                    let linked = sqlx::query("UPDATE retrieval_runs SET message_id=? WHERE id=? AND (message_id IS NULL OR message_id=?)")
                        .bind(message_id.clone()).bind(retrieval_run_id.clone()).bind(message_id.clone())
                        .execute(&mut *tx).await.map_err(|error| error.to_string())?;
                    if linked.rows_affected() == 0 {
                        return Err(format!(
                            "RetrievalRun {retrieval_run_id} could not be safely relinked"
                        ));
                    }
                }
            }
            let marked = sqlx::query("UPDATE cold_archive_conversations SET restored_at=CURRENT_TIMESTAMP WHERE archive_id=? AND conversation_id=? AND restored_at IS NULL")
                .bind(archive_id.clone()).bind(conversation_id.clone())
                .execute(&mut *tx).await.map_err(|error| error.to_string())?;
            if marked.rows_affected() != 1 {
                return Err(
                    "Cold Archive conversation is already restored or not cataloged".into(),
                );
            }
            tx.commit().await.map_err(|error| error.to_string())?;
        }
        #[cfg(not(test))]
        {
            return Err("Cold Archive requires the SQLite Writer queue".into());
        }
    }
    Ok(messages.len())
}

pub(crate) async fn search_archives_postgres(
    pool: &sqlx::PgPool,
    root: PathBuf,
    query: String,
    limit: usize,
) -> Result<Vec<ArchiveSearchHit>, String> {
    let terms = search_terms(&query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        r#"SELECT t.archive_id,t.conversation_id,t.message_id,
                  COUNT(DISTINCT t.term)::BIGINT AS matched_terms,
                  c.title AS conversation_title,a.archive_sha256
           FROM user_domain.cold_archive_terms t
           JOIN user_domain.cold_archive_conversations c
             ON c.archive_id=t.archive_id AND c.conversation_id=t.conversation_id
           JOIN user_domain.cold_archives a ON a.id=t.archive_id AND a.status='ready'
           WHERE t.term=ANY($1) AND c.restored_at IS NULL
           GROUP BY t.archive_id,t.conversation_id,t.message_id,c.title,a.archive_sha256
           ORDER BY matched_terms DESC,a.created_at DESC
           LIMIT $2"#,
    )
    .bind(&terms)
    .bind(limit.clamp(1, MAX_SEARCH_HITS) as i64)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    let mut hits = Vec::new();
    let mut loaded = HashMap::<String, Vec<ArchiveRecord>>::new();
    for row in rows {
        let archive_id: String = row.try_get("archive_id").map_err(|e| e.to_string())?;
        if !loaded.contains_key(&archive_id) {
            let (payload, _) =
                load_archive_bytes_postgres(pool, root.clone(), archive_id.clone()).await?;
            loaded.insert(archive_id.clone(), parse_records(&payload)?);
        }
        let message_id: String = row.try_get("message_id").map_err(|e| e.to_string())?;
        let message = loaded.get(&archive_id).and_then(|records| {
            records.iter().find_map(|record| match record {
                ArchiveRecord::Message {
                    id,
                    role,
                    content,
                    created_at,
                    ..
                } if id == &message_id => Some((role.clone(), content.clone(), created_at.clone())),
                _ => None,
            })
        });
        let Some((role, content, created_at)) = message else {
            continue;
        };
        let matched_terms: i64 = row.try_get("matched_terms").map_err(|e| e.to_string())?;
        let (excerpt, truncated) = bounded_excerpt(&content, &terms, 4000);
        hits.push(ArchiveSearchHit {
            archive_id,
            conversation_id: row.try_get("conversation_id").map_err(|e| e.to_string())?,
            conversation_title: row
                .try_get("conversation_title")
                .map_err(|e| e.to_string())?,
            message_id,
            role,
            content: excerpt,
            created_at,
            matched_terms: matched_terms.max(0) as usize,
            score: matched_terms as f64 / terms.len().max(1) as f64,
            archive_sha256: row.try_get("archive_sha256").map_err(|e| e.to_string())?,
            content_truncated: truncated,
        });
    }
    Ok(hits)
}

async fn list_archives_postgres(pool: &sqlx::PgPool) -> Result<Vec<ArchiveSummary>, String> {
    let rows = sqlx::query(
        r#"SELECT a.id,a.codec,a.format_version,a.archive_sha256,a.payload_sha256,
                  a.compressed_size_bytes,a.uncompressed_size_bytes,a.record_count,
                  a.created_at::text AS created_at,a.status,
                  COUNT(c.conversation_id)::BIGINT AS conversation_count
           FROM user_domain.cold_archives a
           LEFT JOIN user_domain.cold_archive_conversations c ON c.archive_id=a.id
           GROUP BY a.id ORDER BY a.created_at DESC"#,
    )
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    rows.into_iter()
        .map(|row| {
            Ok(ArchiveSummary {
                id: row.try_get("id").map_err(|e| e.to_string())?,
                codec: row.try_get("codec").map_err(|e| e.to_string())?,
                format_version: row.try_get("format_version").map_err(|e| e.to_string())?,
                archive_sha256: row.try_get("archive_sha256").map_err(|e| e.to_string())?,
                payload_sha256: row.try_get("payload_sha256").map_err(|e| e.to_string())?,
                compressed_size_bytes: row
                    .try_get("compressed_size_bytes")
                    .map_err(|e| e.to_string())?,
                uncompressed_size_bytes: row
                    .try_get("uncompressed_size_bytes")
                    .map_err(|e| e.to_string())?,
                record_count: row.try_get("record_count").map_err(|e| e.to_string())?,
                created_at: row.try_get("created_at").map_err(|e| e.to_string())?,
                status: row.try_get("status").map_err(|e| e.to_string())?,
                conversation_count: row
                    .try_get("conversation_count")
                    .map_err(|e| e.to_string())?,
            })
        })
        .collect()
}

async fn restore_conversation_postgres(
    pool: &sqlx::PgPool,
    root: PathBuf,
    archive_id: String,
    conversation_id: String,
) -> Result<usize, String> {
    use sqlx::Row;
    let (payload, _) = load_archive_bytes_postgres(pool, root, archive_id.clone()).await?;
    let mut conversation = None;
    let mut messages = Vec::new();
    let mut query_links = Vec::new();
    let mut retrieval_links = Vec::new();
    for record in parse_records(&payload)? {
        match &record {
            ArchiveRecord::Conversation {
                id,
                title,
                created_at,
                updated_at,
                is_archived,
            } if id == &conversation_id => {
                conversation = Some((
                    title.clone(),
                    created_at.clone(),
                    updated_at.clone(),
                    *is_archived != 0,
                ));
            }
            ArchiveRecord::Message {
                conversation_id: owner,
                ..
            } if owner == &conversation_id => {
                messages.push(record.clone());
            }
            ArchiveRecord::QueryLink { message_id, .. }
                if messages
                    .iter()
                    .any(|r| matches!(r, ArchiveRecord::Message{id,..} if id == message_id)) =>
            {
                query_links.push(record);
            }
            ArchiveRecord::RetrievalLink { message_id, .. }
                if messages
                    .iter()
                    .any(|r| matches!(r, ArchiveRecord::Message{id,..} if id == message_id)) =>
            {
                retrieval_links.push(record);
            }
            _ => {}
        }
    }
    let (title, created_at, updated_at, is_archived) =
        conversation.ok_or_else(|| "Conversation is not part of this Cold Archive".to_owned())?;
    let message_ids = messages
        .iter()
        .filter_map(|record| match record {
            ArchiveRecord::Message { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect::<HashSet<_>>();

    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let catalog = sqlx::query(
        "SELECT restored_at::text AS restored_at FROM user_domain.cold_archive_conversations \
         WHERE archive_id=$1 AND conversation_id=$2 FOR UPDATE",
    )
    .bind(&archive_id)
    .bind(&conversation_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Cold Archive conversation is not cataloged".to_owned())?;
    let restored_at: Option<String> = catalog.try_get("restored_at").map_err(|e| e.to_string())?;
    if restored_at.is_some() {
        return Err("Cold Archive conversation is already restored".into());
    }
    let existing: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM user_domain.conversations WHERE id=$1)")
            .bind(&conversation_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    if existing {
        return Err("Conversation already exists; refusing to overwrite live data".into());
    }
    sqlx::query(
        "INSERT INTO user_domain.conversations(id,project_id,title,is_archived,created_at,updated_at) \
         VALUES($1,NULL,$2,$3,$4::timestamptz,$5::timestamptz)",
    ).bind(&conversation_id).bind(&title).bind(is_archived).bind(&created_at).bind(&updated_at)
     .execute(&mut *tx).await.map_err(|e| e.to_string())?;

    for (index, record) in messages.iter().enumerate() {
        if let ArchiveRecord::Message {
            id,
            conversation_id: owner,
            role,
            content,
            evidence_envelope_json,
            created_at,
        } = record
        {
            let envelope = evidence_envelope_json
                .as_ref()
                .map(|raw| {
                    serde_json::from_str::<Value>(raw)
                        .map_err(|e| format!("Invalid evidence envelope for message {id}: {e}"))
                })
                .transpose()?;
            sqlx::query(
                "INSERT INTO user_domain.messages(id,conversation_id,role,content,evidence_envelope_json,created_at,sequence_no) \
                 VALUES($1,$2,$3,$4,$5,$6::timestamptz,$7)",
            ).bind(id).bind(owner).bind(role).bind(content).bind(envelope).bind(created_at)
             .bind(index as i64 + 1).execute(&mut *tx).await.map_err(|e| e.to_string())?;
        }
    }
    for record in &query_links {
        if let ArchiveRecord::QueryLink {
            query_execution_id,
            message_id,
        } = record
        {
            if !message_ids.contains(message_id) {
                continue;
            }
            let linked = sqlx::query(
                "UPDATE evidence.query_executions SET message_id=$1 \
                 WHERE id=$2 AND (message_id IS NULL OR message_id=$1)",
            )
            .bind(message_id)
            .bind(query_execution_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            if linked.rows_affected() != 1 {
                return Err(format!(
                    "QueryExecution {query_execution_id} could not be safely relinked"
                ));
            }
        }
    }
    for record in &retrieval_links {
        if let ArchiveRecord::RetrievalLink {
            retrieval_run_id,
            message_id,
        } = record
        {
            if !message_ids.contains(message_id) {
                continue;
            }
            let linked = sqlx::query(
                "UPDATE evidence.retrieval_runs SET message_id=$1 \
                 WHERE id=$2 AND (message_id IS NULL OR message_id=$1)",
            )
            .bind(message_id)
            .bind(retrieval_run_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            if linked.rows_affected() != 1 {
                return Err(format!(
                    "RetrievalRun {retrieval_run_id} could not be safely relinked"
                ));
            }
        }
    }
    let marked = sqlx::query(
        "UPDATE user_domain.cold_archive_conversations SET restored_at=now() \
         WHERE archive_id=$1 AND conversation_id=$2 AND restored_at IS NULL",
    )
    .bind(&archive_id)
    .bind(&conversation_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if marked.rows_affected() != 1 {
        return Err("Cold Archive restore state changed during the transaction".into());
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(messages.len())
}

fn api_error(status: StatusCode, message: impl Into<String>) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error":message.into()})))
}
pub async fn list(
    State(state): State<std::sync::Arc<crate::AppState>>,
    headers: HeaderMap,
) -> Result<Json<Vec<ArchiveSummary>>, (StatusCode, Json<Value>)> {
    crate::agent_control::require_control_auth(&headers)?;
    let pool = state
        .postgres
        .as_ref()
        .map(|pools| &pools.user)
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL User repository is unavailable",
            )
        })?;
    list_archives_postgres(pool)
        .await
        .map(Json)
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchiveConversationSummary {
    pub conversation_id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub message_count: i64,
    pub is_archived: bool,
    pub restored_at: Option<String>,
}

pub async fn list_conversations(
    State(state): State<std::sync::Arc<crate::AppState>>,
    Path(archive_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<ArchiveConversationSummary>>, (StatusCode, Json<Value>)> {
    crate::agent_control::require_control_auth(&headers)?;
    let pool = state
        .postgres
        .as_ref()
        .map(|pools| &pools.user)
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL User repository is unavailable",
            )
        })?;
    let rows = sqlx::query(
        "SELECT conversation_id,title,created_at,updated_at,message_count,is_archived,
                restored_at::text AS restored_at
         FROM user_domain.cold_archive_conversations
         WHERE archive_id=$1 ORDER BY updated_at DESC",
    )
    .bind(&archive_id)
    .fetch_all(pool)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    let items = rows
        .into_iter()
        .map(|row| {
            Ok(ArchiveConversationSummary {
                conversation_id: row.try_get("conversation_id").map_err(|error| {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
                })?,
                title: row.try_get("title").map_err(|error| {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
                })?,
                created_at: row.try_get("created_at").map_err(|error| {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
                })?,
                updated_at: row.try_get("updated_at").map_err(|error| {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
                })?,
                message_count: row.try_get("message_count").map_err(|error| {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
                })?,
                is_archived: row.try_get::<bool, _>("is_archived").map_err(|error| {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
                })?,
                restored_at: row.try_get("restored_at").map_err(|error| {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
                })?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(items))
}

pub async fn verify(
    State(state): State<std::sync::Arc<crate::AppState>>,
    Path(archive_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    crate::agent_control::require_control_auth(&headers)?;
    let pool = state
        .postgres
        .as_ref()
        .map(|pools| &pools.user)
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL User repository is unavailable",
            )
        })?;
    let (payload, archive_hash) =
        load_archive_bytes_postgres(pool, state.archive_root.clone(), archive_id.clone())
            .await
            .map_err(|error| api_error(StatusCode::CONFLICT, error))?;
    let records =
        parse_records(&payload).map_err(|error| api_error(StatusCode::CONFLICT, error))?;
    Ok(Json(json!({
        "archive_id": archive_id,
        "verified": true,
        "archive_sha256": archive_hash,
        "payload_sha256": sha256(&payload),
        "record_count": records.len(),
        "uncompressed_size_bytes": payload.len()
    })))
}

pub async fn search(
    State(state): State<std::sync::Arc<crate::AppState>>,
    Query(query): Query<ArchiveSearchQuery>,
    headers: HeaderMap,
) -> Result<Json<Vec<ArchiveSearchHit>>, (StatusCode, Json<Value>)> {
    crate::agent_control::require_control_auth(&headers)?;
    if query.q.len() > 2048 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Cold Archive search query exceeds 2048 bytes",
        ));
    }
    let pool = state
        .postgres
        .as_ref()
        .map(|pools| &pools.user)
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL User repository is unavailable",
            )
        })?;
    search_archives_postgres(pool, state.archive_root.clone(), query.q, 8)
        .await
        .map(Json)
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))
}

pub async fn compact(
    State(state): State<std::sync::Arc<crate::AppState>>,
    headers: HeaderMap,
    Json(request): Json<CompactRequest>,
) -> Result<Json<CompactStats>, (StatusCode, Json<Value>)> {
    crate::agent_control::require_control_auth(&headers)?;
    let pools = state.postgres.as_ref().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL pools are unavailable",
        )
    })?;
    compact_eligible_postgres(
        &pools.user,
        &pools.evidence,
        state.archive_root.clone(),
        request.older_than_days.unwrap_or(RETENTION_DAYS),
        request.limit.unwrap_or(100),
    )
    .await
    .map(Json)
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))
}

pub async fn restore(
    State(state): State<std::sync::Arc<crate::AppState>>,
    Path((archive_id, conversation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    crate::agent_control::require_control_auth(&headers)?;
    let pool = state
        .postgres
        .as_ref()
        .map(|pools| &pools.user)
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL User repository is unavailable",
            )
        })?;
    restore_conversation_postgres(
        pool,
        state.archive_root.clone(),
        archive_id.clone(),
        conversation_id.clone(),
    )
    .await
    .map(|count| {
        Json(json!({
            "restored": true,
            "archive_id": archive_id,
            "conversation_id": conversation_id,
            "message_count": count
        }))
    })
    .map_err(|error| {
        let status = if error.contains("already exists")
            || error.contains("already restored")
            || error.contains("could not be safely relinked")
        {
            StatusCode::CONFLICT
        } else if error.contains("not found")
            || error.contains("not part")
            || error.contains("not cataloged")
        {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        api_error(status, error)
    })
}

pub fn spawn_auto_worker_postgres(
    user_pool: sqlx::PgPool,
    evidence_pool: sqlx::PgPool,
    root: PathBuf,
    disk_io: crate::disk_io_pressure::DiskIoPressure,
) {
    let enabled = std::env::var("CRAI_COLD_ARCHIVE_AUTO_COMPACT").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if !enabled {
        return;
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(24 * 60 * 60)).await;
            loop {
                let backoff = disk_io.background_backoff().await;
                if backoff.is_zero() {
                    break;
                }
                eprintln!("PostgreSQL Cold Archive maintenance deferred for {backoff:?} due to disk I/O pressure.");
                tokio::time::sleep(backoff).await;
            }
            match compact_eligible_postgres(
                &user_pool,
                &evidence_pool,
                root.clone(),
                RETENTION_DAYS,
                100,
            ).await {
                Ok(stats) => println!(
                    "PostgreSQL Cold Archive maintenance: {} conversations and {} messages archived.",
                    stats.conversations_archived, stats.messages_archived
                ),
                Err(error) => eprintln!("PostgreSQL Cold Archive maintenance failed: {error}"),
            }
        }
    });
}

pub fn spawn_auto_worker(
    pool: SqlitePool,
    writer: crate::sqlite_writer::SqliteWriteQueue,
    root: PathBuf,
    disk_io: crate::disk_io_pressure::DiskIoPressure,
) {
    let enabled = std::env::var("CRAI_COLD_ARCHIVE_AUTO_COMPACT")
        .map(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false);
    if !enabled {
        return;
    }
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(24 * 60 * 60)).await;
            loop {
                let backoff = disk_io.background_backoff().await;
                if backoff.is_zero() {
                    break;
                }
                eprintln!(
                    "Cold Archive maintenance deferred for {backoff:?} due to disk I/O pressure."
                );
                tokio::time::sleep(backoff).await;
            }
            match compact_eligible_with_writer(
                pool.clone(),
                root.clone(),
                RETENTION_DAYS,
                100,
                Some(writer.clone()),
            )
            .await
            {
                Ok(stats) => eprintln!(
                    "Cold Archive maintenance: conversations={} messages={} skipped={}",
                    stats.conversations_archived,
                    stats.messages_archived,
                    stats.skipped_active_or_unsupported
                ),
                Err(error) => eprintln!("Cold Archive maintenance deferred: {error}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zstd_jsonl_round_trip_preserves_records_and_hashes() {
        let records = vec![
            ArchiveRecord::Conversation {
                id: "c1".into(),
                title: "archive".into(),
                created_at: "2020".into(),
                updated_at: "2020".into(),
                is_archived: 1,
            },
            ArchiveRecord::Message {
                id: "m1".into(),
                conversation_id: "c1".into(),
                role: "user".into(),
                content: "integrity".into(),
                evidence_envelope_json: None,
                created_at: "2020".into(),
            },
        ];
        let payload = encode_records(&records).unwrap();
        let compressed = zstd::stream::encode_all(Cursor::new(&payload), 3).unwrap();
        let decoded = decode_archive(&compressed).unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(parse_records(&decoded).unwrap().len(), 2);
        assert_eq!(sha256(&decoded), sha256(&payload));
    }
    #[test]
    fn rejects_archive_path_traversal() {
        let root = PathBuf::from("archives");
        for path in [
            "../archive-a.jsonl.zst",
            "nested/archive-a.jsonl.zst",
            "C:\\archive-a.jsonl.zst",
            "other.bin",
        ] {
            assert!(safe_archive_path(&root, path).is_err());
        }
        assert!(safe_archive_path(&root, "archive-a.jsonl.zst").is_ok());
    }
    async fn test_pool() -> (SqlitePool, PathBuf) {
        use sqlx::sqlite::SqlitePoolOptions;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("PRAGMA foreign_keys=ON")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"
            CREATE TABLE conversations(
                id TEXT PRIMARY KEY, project_id TEXT, title TEXT NOT NULL,
                is_archived INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE messages(
                id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL,
                role TEXT NOT NULL, content TEXT NOT NULL, evidence_envelope_json TEXT,
                created_at TEXT NOT NULL,
                FOREIGN KEY(conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
            );
            CREATE TABLE attachments(
                id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                FOREIGN KEY(message_id) REFERENCES messages(id) ON DELETE CASCADE
            );
            CREATE TABLE query_executions(
                id TEXT PRIMARY KEY, message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
                status TEXT NOT NULL, lease_expires_at TEXT
            );
            CREATE TABLE retrieval_runs(
                id TEXT PRIMARY KEY, query_execution_id TEXT NOT NULL,
                message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
                status TEXT NOT NULL
            );
        "#,
        )
        .execute(&pool)
        .await
        .unwrap();
        let root = std::env::temp_dir().join(format!("crai-cold-archive-{}", Uuid::new_v4()));
        initialize(&pool, &root).await.unwrap();
        (pool, root)
    }

    #[tokio::test]
    async fn compaction_search_and_restore_preserve_message_and_execution_identity() {
        let (pool, root) = test_pool().await;
        sqlx::query("INSERT INTO conversations(id,title,created_at,updated_at) VALUES('c1','Old conversation','2020-01-01','2020-01-01')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages(id,conversation_id,role,content,created_at) VALUES('m1','c1','user','Rust systems archive retrieval','2020-01-01')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages(id,conversation_id,role,content,created_at) VALUES('m2','c1','assistant','Working memory evidence','2020-01-01')")
            .execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO query_executions(id,message_id,status) VALUES('qe1','m2','answered')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO retrieval_runs(id,query_execution_id,message_id,status) VALUES('rr1','qe1','m2','completed')")
            .execute(&pool).await.unwrap();

        let stats = compact_eligible(pool.clone(), root.clone(), 180, 10)
            .await
            .unwrap();
        assert_eq!(stats.conversations_archived, 1);
        assert_eq!(stats.messages_archived, 2);
        let archive_id = stats.archives_created.first().unwrap();

        let live_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE id='c1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(live_count, 0);
        let link_after_archive: Option<String> =
            sqlx::query_scalar("SELECT message_id FROM query_executions WHERE id='qe1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(link_after_archive, None);
        let retrieval_link_after_archive: Option<String> =
            sqlx::query_scalar("SELECT message_id FROM retrieval_runs WHERE id='rr1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(retrieval_link_after_archive, None);

        let hits = search_archives(
            pool.clone(),
            root.clone(),
            "Rust systems".to_string(),
            5,
            None,
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].message_id, "m1");
        assert_eq!(hits[0].conversation_id, "c1");

        assert_eq!(
            restore_conversation(
                pool.clone(),
                root.clone(),
                archive_id.to_owned(),
                "c1".to_owned(),
                None,
            )
            .await
            .unwrap(),
            2
        );
        let restored: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE conversation_id='c1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(restored, 2);
        let restored_archive_flag: i64 =
            sqlx::query_scalar("SELECT is_archived FROM conversations WHERE id='c1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(restored_archive_flag, 0);
        let relinked: Option<String> =
            sqlx::query_scalar("SELECT message_id FROM query_executions WHERE id='qe1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(relinked.as_deref(), Some("m2"));
        let retrieval_relinked: Option<String> =
            sqlx::query_scalar("SELECT message_id FROM retrieval_runs WHERE id='rr1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(retrieval_relinked.as_deref(), Some("m2"));
        assert!(restore_conversation(
            pool.clone(),
            root.clone(),
            archive_id.to_owned(),
            "c1".to_owned(),
            None,
        )
        .await
        .is_err());

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn archive_hash_mismatch_marks_catalog_corrupt() {
        let (pool, root) = test_pool().await;
        sqlx::query("INSERT INTO conversations(id,title,created_at,updated_at) VALUES('c-corrupt','Corruption test','2020-01-01','2020-01-01')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages(id,conversation_id,role,content,created_at) VALUES('m-corrupt','c-corrupt','user','tamper detection','2020-01-01')")
            .execute(&pool).await.unwrap();
        let stats = compact_eligible(pool.clone(), root.clone(), 180, 1)
            .await
            .unwrap();
        let archive_id = stats.archives_created.first().unwrap();
        let relative: String =
            sqlx::query_scalar("SELECT relative_path FROM cold_archives WHERE id=?")
                .bind(archive_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        let path = safe_archive_path(&root, &relative).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        bytes[0] ^= 0x01;
        fs::write(&path, bytes).unwrap();

        assert!(
            load_archive_bytes(pool.clone(), root.clone(), archive_id.to_owned(), None)
                .await
                .is_err()
        );
        let status: String = sqlx::query_scalar("SELECT status FROM cold_archives WHERE id=?")
            .bind(archive_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "corrupt");
        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn startup_recovers_catalog_for_published_orphan_archive() {
        let (pool, root) = test_pool().await;
        sqlx::query("INSERT INTO conversations(id,title,created_at,updated_at) VALUES('c-orphan','Orphan recovery','2020-01-01','2020-01-01')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages(id,conversation_id,role,content,created_at) VALUES('m-orphan','c-orphan','user','recover this catalog','2020-01-01')")
            .execute(&pool).await.unwrap();

        let stats = compact_eligible(pool.clone(), root.clone(), 180, 1)
            .await
            .unwrap();
        let archive_id = stats.archives_created.first().unwrap().clone();
        let relative: String =
            sqlx::query_scalar("SELECT relative_path FROM cold_archives WHERE id=?")
                .bind(&archive_id)
                .fetch_one(&pool)
                .await
                .unwrap();

        // Simulate the database catalog transaction being lost after the archive file
        // was durably published. The live conversation is already absent.
        sqlx::query("DELETE FROM cold_archives WHERE id=?")
            .bind(&archive_id)
            .execute(&pool)
            .await
            .unwrap();
        recover_orphan_files(&pool, &root, None).await.unwrap();

        let recovered: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cold_archives WHERE id=? AND status='ready'")
                .bind(&archive_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(recovered, 1);
        let recovered_terms: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cold_archive_terms WHERE archive_id=? AND term='recover'",
        )
        .bind(&archive_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(recovered_terms, 1);
        let hits = search_archives(
            pool.clone(),
            root.clone(),
            "recover catalog".to_string(),
            5,
            None,
        )
        .await
        .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].conversation_id, "c-orphan");
        assert_eq!(relative, archive_file_name(&archive_id));

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn catalog_record_count_mismatch_marks_archive_corrupt() {
        let (pool, root) = test_pool().await;
        sqlx::query("INSERT INTO conversations(id,title,created_at,updated_at) VALUES('c-count','Record count','2020-01-01','2020-01-01')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages(id,conversation_id,role,content,created_at) VALUES('m-count','c-count','user','record count check','2020-01-01')")
            .execute(&pool).await.unwrap();
        let stats = compact_eligible(pool.clone(), root.clone(), 180, 1)
            .await
            .unwrap();
        let archive_id = stats.archives_created.first().unwrap();

        sqlx::query("UPDATE cold_archives SET record_count=record_count+1 WHERE id=?")
            .bind(archive_id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            load_archive_bytes(pool.clone(), root.clone(), archive_id.to_owned(), None)
                .await
                .is_err()
        );
        let status: String = sqlx::query_scalar("SELECT status FROM cold_archives WHERE id=?")
            .bind(archive_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(status, "corrupt");

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn compaction_excludes_attachments_and_active_executions() {
        let (pool, root) = test_pool().await;
        sqlx::query("INSERT INTO conversations(id,title,created_at,updated_at) VALUES('c1','Attached','2020-01-01','2020-01-01'),('c2','Active','2020-01-01','2020-01-01')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages(id,conversation_id,role,content,created_at) VALUES('m1','c1','user','attachment','2020-01-01'),('m2','c2','user','active','2020-01-01')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO attachments(id,message_id) VALUES('a1','m1')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO query_executions(id,message_id,status,lease_expires_at) VALUES('qe2','m2','retrieved',datetime('now','+60 seconds'))")
            .execute(&pool).await.unwrap();

        let stats = compact_eligible(pool.clone(), root.clone(), 180, 10)
            .await
            .unwrap();
        assert_eq!(stats.conversations_archived, 0);
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_search_excerpt_is_bounded_and_keeps_the_match_nearby() {
        let content = format!(
            "{} important archive evidence {}",
            "prefix ".repeat(5000),
            "suffix ".repeat(5000)
        );
        let terms = vec!["important".to_string()];
        let (excerpt, truncated) = bounded_excerpt(&content, &terms, 1000);
        assert!(truncated);
        assert!(excerpt.chars().count() < 1100);
        assert!(excerpt.contains("important"));
        assert!(excerpt.contains("earlier content omitted"));
    }

    #[test]
    fn search_terms_keep_korean_and_identifiers() {
        let terms = search_terms("Active Directory 계정 복구 CRAI-123");
        for term in ["active", "directory", "계정", "복구", "crai-123"] {
            assert!(terms.contains(&term.to_string()), "missing {term}");
        }
    }
}
