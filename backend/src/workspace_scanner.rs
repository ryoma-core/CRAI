use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use ignore::{DirEntry, WalkBuilder};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{fs, path::PathBuf, sync::Arc, time::UNIX_EPOCH};
use uuid::Uuid;

#[cfg(test)]
use std::path::Path as FsPath;

use crate::agent_control;
use crate::AppState;

const MAX_FILES: usize = 50_000;
const MAX_SEMANTIC_FILE_BYTES: u64 = 1024 * 1024;
const MAX_TOTAL_SEMANTIC_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SEMANTIC_ANALYSIS_BYTES: usize = 384 * 1024;
const MAX_TOTAL_SEMANTIC_ANALYSIS_BYTES: usize = 8 * 1024 * 1024;
const MAX_SEMANTIC_FILES: usize = 200;

#[derive(Serialize)]
pub struct WorkspaceFile {
    path: String,
    extension: Option<String>,
    language: Option<String>,
    size_bytes: u64,
    modified_unix: Option<u64>,
    sha256: Option<String>,
    hash_skipped: bool,
}

#[derive(Serialize)]
pub struct WorkspaceScanReport {
    scan_id: String,
    root_path: String,
    scanned_at_unix: u64,
    total_files: usize,
    total_bytes: u64,
    hashed_files: usize,
    skipped_hash_files: usize,
    scan_errors: usize,
    scan_error_samples: Vec<String>,
    directories_visited: usize,
    max_depth: usize,
    excluded_directories: usize,
    scan_status: String,
    truncated: bool,
    files: Vec<WorkspaceFile>,
    semantic_analyzed_files: usize,
    semantic_error_files: usize,
    semantic_skipped_files: usize,
    #[serde(skip)]
    semantic_records: Vec<SemanticFileRecord>,
}

struct SemanticFileRecord {
    path: String,
    language: String,
    analysis_json: Option<String>,
    analysis_error: Option<String>,
}

fn should_visit(entry: &DirEntry) -> bool {
    let Some(file_type) = entry.file_type() else {
        return true;
    };

    if !file_type.is_dir() {
        return true;
    }

    let Some(name) = entry.file_name().to_str() else {
        return true;
    };

    let name = name.to_ascii_lowercase();

    !matches!(
        name.as_str(),
        ".git"
            | ".crai"
            | "target"
            | "node_modules"
            | "build"
            | "dist"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".next"
            | ".turbo"
            | "coverage"
            | "backup"
    )
}

fn detect_source_language(extension: Option<&str>) -> Option<&'static str> {
    match extension? {
        "rs" => Some("rust"),
        "c" | "h" => Some("c"),
        "cc" | "cpp" | "cxx" | "hh" | "hpp" | "hxx" => Some("cpp"),
        "py" | "pyi" => Some("python"),
        "js" | "jsx" | "mjs" | "cjs" => Some("javascript"),
        "ts" | "tsx" | "mts" | "cts" => Some("typescript"),
        "glsl" | "vert" | "frag" | "geom" | "tesc" | "tese" | "comp" => Some("glsl"),
        "hlsl" | "fx" => Some("hlsl"),
        "wgsl" => Some("wgsl"),
        "json" => Some("json"),
        "yaml" | "yml" => Some("yaml"),
        "xml" => Some("xml"),
        "toml" => Some("toml"),
        "cmake" => Some("cmake"),
        _ => None,
    }
}

fn scan_workspace(root: PathBuf, scan_id: String) -> Result<WorkspaceScanReport, String> {
    let root =
        fs::canonicalize(&root).map_err(|e| format!("Cannot access project directory: {e}"))?;

    if !root.is_dir() {
        return Err("Project root path is not a directory".to_string());
    }

    let root_string = root.to_string_lossy().to_string();

    // Do not silently omit project source files because of nested ignore files.
    // Generated and dependency directories are filtered explicitly by should_visit.
    let excluded_directory_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let excluded_directory_counter = Arc::clone(&excluded_directory_count);
    let mut builder = WalkBuilder::new(&root);
    builder
        .hidden(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .ignore(false)
        .follow_links(false)
        .filter_entry(move |entry| {
            let visit = should_visit(entry);
            if !visit {
                excluded_directory_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            visit
        });

    let walker = builder.build();

    let mut files = Vec::new();
    let mut directories_visited = 0usize;
    let mut max_depth = 0usize;
    let mut scan_error_samples = Vec::new();
    let mut total_bytes = 0u64;
    let mut scan_errors = 0usize;
    let mut truncated = false;
    let mut semantic_analyzed_files = 0usize;
    let mut semantic_error_files = 0usize;
    let mut semantic_skipped_files = 0usize;
    let mut semantic_total_bytes = 0u64;
    let mut semantic_records = Vec::new();
    let mut semantic_analysis_bytes = 0usize;
    let mut semantic_candidates = 0usize;

    for result in walker {
        let entry = match result {
            Ok(entry) => entry,
            Err(error) => {
                scan_errors += 1;
                if scan_error_samples.len() < 20 {
                    scan_error_samples.push(error.to_string());
                }
                continue;
            }
        };

        max_depth = max_depth.max(entry.depth());
        if entry
            .file_type()
            .is_some_and(|file_type| file_type.is_dir())
        {
            directories_visited += 1;
            continue;
        }

        let file_type = match entry.file_type() {
            Some(file_type) => file_type,
            None => {
                scan_errors += 1;
                if scan_error_samples.len() < 20 {
                    scan_error_samples.push(format!(
                        "Unable to determine file type: {}",
                        entry.path().display()
                    ));
                }
                continue;
            }
        };

        if !file_type.is_file() || file_type.is_symlink() {
            continue;
        }

        if files.len() >= MAX_FILES {
            truncated = true;
            break;
        }

        let metadata = match fs::metadata(entry.path()) {
            Ok(metadata) => metadata,
            Err(error) => {
                scan_errors += 1;
                if scan_error_samples.len() < 20 {
                    scan_error_samples.push(format!(
                        "Unable to read metadata for {}: {error}",
                        entry.path().display()
                    ));
                }
                continue;
            }
        };

        let relative_path = match entry.path().strip_prefix(&root) {
            Ok(path) => path.to_string_lossy().replace('\\', "/"),
            Err(error) => {
                scan_errors += 1;
                if scan_error_samples.len() < 20 {
                    scan_error_samples.push(format!(
                        "Unable to resolve relative path for {}: {error}",
                        entry.path().display()
                    ));
                }
                continue;
            }
        };

        let size_bytes = metadata.len();
        total_bytes = total_bytes.saturating_add(size_bytes);

        let extension = entry
            .path()
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_ascii_lowercase());

        let modified_unix = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs());

        // Metadata-only inventory avoids reading every project file for hashes.
        let sha256 = None;
        let hash_skipped = true;

        if matches!(
            extension.as_deref(),
            Some(
                "rs" | "cpp"
                    | "cc"
                    | "cxx"
                    | "hpp"
                    | "hh"
                    | "hxx"
                    | "c"
                    | "h"
                    | "py"
                    | "pyi"
                    | "js"
                    | "jsx"
                    | "mjs"
                    | "cjs"
                    | "ts"
                    | "tsx"
                    | "mts"
                    | "cts"
                    | "json"
                    | "toml"
                    | "yaml"
                    | "yml"
                    | "xml"
                    | "glsl"
                    | "vert"
                    | "frag"
                    | "geom"
                    | "tesc"
                    | "tese"
                    | "comp"
                    | "hlsl"
                    | "fx"
                    | "wgsl"
            )
        ) {
            semantic_candidates += 1;
            if size_bytes > MAX_SEMANTIC_FILE_BYTES
                || semantic_total_bytes.saturating_add(size_bytes) > MAX_TOTAL_SEMANTIC_BYTES
                || semantic_candidates > MAX_SEMANTIC_FILES
            {
                semantic_skipped_files += 1;
            } else {
                semantic_total_bytes = semantic_total_bytes.saturating_add(size_bytes);
                match fs::read(entry.path()) {
                    Ok(source) => {
                        match crate::semantic_analysis::analyze_source(&relative_path, &source) {
                            Ok(analysis) => {
                                match crate::program_analysis::serialize_workspace_analysis(
                                    &analysis,
                                    &relative_path,
                                    &source,
                                ) {
                                    Ok(analysis_json) => {
                                        if semantic_analysis_fits_budget(
                                            analysis_json.len(),
                                            semantic_analysis_bytes,
                                        ) {
                                            semantic_analysis_bytes = semantic_analysis_bytes
                                                .saturating_add(analysis_json.len());
                                            semantic_analyzed_files += 1;
                                            semantic_records.push(SemanticFileRecord {
                                                path: relative_path.clone(),
                                                language: detect_source_language(
                                                    extension.as_deref(),
                                                )
                                                .unwrap_or("unknown")
                                                .to_string(),
                                                analysis_json: Some(analysis_json),
                                                analysis_error: None,
                                            });
                                        } else {
                                            semantic_skipped_files += 1;
                                            semantic_records.push(SemanticFileRecord {
                                                path: relative_path.clone(),
                                                language: detect_source_language(extension.as_deref())
                                                    .unwrap_or("unknown")
                                                    .to_string(),
                                                analysis_json: None,
                                                analysis_error: Some(
                                                    "serialized semantic analysis exceeds the bounded scan budget".into()
                                                ),
                                            });
                                        }
                                    }
                                    Err(error) => {
                                        semantic_error_files += 1;
                                        semantic_records.push(SemanticFileRecord {
                                            path: relative_path.clone(),
                                            language: detect_source_language(extension.as_deref())
                                                .unwrap_or("unknown")
                                                .to_string(),
                                            analysis_json: None,
                                            analysis_error: Some(format!(
                                                "serialization failed: {error}"
                                            )),
                                        });
                                    }
                                }
                            }
                            Err(error) => {
                                semantic_error_files += 1;
                                semantic_records.push(SemanticFileRecord {
                                    path: relative_path.clone(),
                                    language: detect_source_language(extension.as_deref())
                                        .unwrap_or("unknown")
                                        .to_string(),
                                    analysis_json: None,
                                    analysis_error: Some(error.to_string()),
                                });
                            }
                        }
                    }
                    Err(_) => semantic_skipped_files += 1,
                }
            }
        }

        let language = detect_source_language(extension.as_deref()).map(str::to_string);

        files.push(WorkspaceFile {
            path: relative_path,
            extension,
            language,
            size_bytes,
            modified_unix,
            sha256,
            hash_skipped,
        });
    }

    let total_files = files.len();
    let scan_status = if scan_errors > 0 {
        "partial"
    } else if truncated {
        "truncated"
    } else if total_files == 0 {
        "empty"
    } else {
        "complete"
    };

    Ok(WorkspaceScanReport {
        scan_id,
        root_path: root_string,
        scanned_at_unix: std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        total_files,
        total_bytes,
        hashed_files: 0,
        skipped_hash_files: 0,
        scan_errors,
        scan_error_samples,
        directories_visited,
        max_depth,
        excluded_directories: excluded_directory_count.load(std::sync::atomic::Ordering::Relaxed),
        scan_status: scan_status.to_string(),
        truncated,
        files,
        semantic_analyzed_files,
        semantic_error_files,
        semantic_skipped_files,
        semantic_records,
    })
}

fn semantic_analysis_fits_budget(encoded_bytes: usize, accumulated_bytes: usize) -> bool {
    encoded_bytes <= MAX_SEMANTIC_ANALYSIS_BYTES
        && accumulated_bytes.saturating_add(encoded_bytes) <= MAX_TOTAL_SEMANTIC_ANALYSIS_BYTES
}

const MAX_SCAN_WRITER_BATCH_STATEMENTS: usize = 256;
const MAX_SCAN_WRITER_BATCH_BYTES: usize = 900 * 1024;

async fn submit_scan_writer_batch(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    request_id: String,
    statements: Vec<crate::sqlite_writer::WriteStatement>,
) -> Result<(), String> {
    if statements.is_empty() {
        return Ok(());
    }
    let ticket = writer
        .submit_with_request_id(request_id, "workspace-scanner", statements)
        .await?;
    ticket
        .wait()
        .await
        .map_err(|error| format!("Workspace scan SQLite Writer request failed: {error}"))?;
    Ok(())
}

async fn submit_scan_writer_batches<'a>(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    request_prefix: &str,
    mut statements: Box<dyn Iterator<Item = crate::sqlite_writer::WriteStatement> + Send + 'a>,
) -> Result<(), String> {
    let mut batch = Vec::with_capacity(MAX_SCAN_WRITER_BATCH_STATEMENTS);
    let mut batch_bytes = 0usize;
    let mut batch_index = 0usize;

    for statement in statements.by_ref() {
        let statement_bytes = serde_json::to_vec(&statement)
            .map_err(|error| format!("Workspace scan Writer statement encoding failed: {error}"))?
            .len();
        if statement_bytes > MAX_SCAN_WRITER_BATCH_BYTES {
            return Err(format!(
                "Workspace scan Writer statement is {statement_bytes} bytes; maximum is {MAX_SCAN_WRITER_BATCH_BYTES}"
            ));
        }
        if !batch.is_empty()
            && (batch.len() >= MAX_SCAN_WRITER_BATCH_STATEMENTS
                || batch_bytes.saturating_add(statement_bytes) > MAX_SCAN_WRITER_BATCH_BYTES)
        {
            let request_id = format!("{request_prefix}:{batch_index}");
            submit_scan_writer_batch(writer, request_id, std::mem::take(&mut batch)).await?;
            batch_index += 1;
            batch_bytes = 0;
        }
        batch_bytes = batch_bytes.saturating_add(statement_bytes);
        batch.push(statement);
    }

    if !batch.is_empty() {
        let request_id = format!("{request_prefix}:{batch_index}");
        submit_scan_writer_batch(writer, request_id, batch).await?;
    }
    Ok(())
}

fn workspace_change_id(scan_id: &str, change_type: &str, path: &str) -> String {
    let digest = Sha256::digest(path.as_bytes());
    format!(
        "workspace-scan:{scan_id}:{change_type}:{}",
        hex::encode(digest)
    )
}

/// Persist a complete scan generation in one PostgreSQL transaction. The
/// staging marker is never visible outside the transaction; readers only see
/// the generation after all file and semantic rows have been inserted.
pub async fn persist_scan_report_postgres(
    pool: &sqlx::PgPool,
    project_id: &str,
    report: &WorkspaceScanReport,
) -> Result<(), String> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| format!("Start workspace scan transaction: {e}"))?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("workspace-scan:{project_id}:{}", report.root_path))
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("Lock workspace scan: {e}"))?;
    sqlx::query("INSERT INTO agent.workspace_scan_runs(id,project_id,root_path,scanned_at_unix,total_files,total_bytes,hashed_files,skipped_hash_files,scan_errors,truncated,persistence_status) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'staging')")
        .bind(&report.scan_id).bind(project_id).bind(&report.root_path)
        .bind(report.scanned_at_unix as i64).bind(report.total_files as i64)
        .bind(report.total_bytes as i64).bind(report.hashed_files as i64)
        .bind(report.skipped_hash_files as i64).bind(report.scan_errors as i64)
        .bind(report.truncated).execute(&mut *tx).await
        .map_err(|e|format!("Insert workspace scan generation: {e}"))?;
    for file in &report.files {
        sqlx::query("INSERT INTO agent.workspace_files(scan_id,path,extension,language,size_bytes,modified_unix,sha256,hash_skipped) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(&report.scan_id).bind(&file.path).bind(&file.extension).bind(&file.language)
            .bind(file.size_bytes as i64).bind(file.modified_unix.map(|v|v as i64))
            .bind(&file.sha256).bind(file.hash_skipped).execute(&mut *tx).await
            .map_err(|e|format!("Insert workspace file {}: {e}",file.path))?;
    }
    for record in &report.semantic_records {
        sqlx::query("INSERT INTO agent.workspace_semantic_files(scan_id,path,language,analysis_json,analysis_error) VALUES($1,$2,$3,$4::jsonb,$5)")
            .bind(&report.scan_id).bind(&record.path).bind(&record.language)
            .bind(&record.analysis_json).bind(&record.analysis_error).execute(&mut *tx).await
            .map_err(|e|format!("Insert semantic workspace file {}: {e}",record.path))?;
    }
    sqlx::query("UPDATE agent.workspace_scan_runs SET persistence_status='complete' WHERE id=$1 AND project_id=$2 AND persistence_status='staging'")
        .bind(&report.scan_id).bind(project_id).execute(&mut *tx).await
        .map_err(|e|format!("Publish workspace scan: {e}"))?;
    tx.commit()
        .await
        .map_err(|e| format!("Commit workspace scan: {e}"))?;
    Ok(())
}

/// Persist a scan through the Agent DB single-writer. The scan is first marked
/// staging; bounded, idempotent batches populate its rows, and a final Writer
/// transaction publishes it as complete. Readers never observe partial scans.
#[cfg(test)]
pub async fn persist_scan_report_queued(
    pool: &sqlx::SqlitePool,
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    project_id: &str,
    report: &WorkspaceScanReport,
) -> Result<(), String> {
    use crate::sqlite_writer::{SqliteValue as V, WriteStatement as S};
    use std::collections::{HashMap, HashSet};

    let result = async {
        // The previous snapshot is read-only input to the diff. Every mutation
        // below, including the scan's publication marker, goes through Writer.
        let previous_run = sqlx::query(
            "SELECT id, truncated, scan_errors FROM workspace_scan_runs
             WHERE project_id = ? AND root_path = ? AND persistence_status = 'complete'
             ORDER BY scanned_at_unix DESC, rowid DESC LIMIT 1",
        )
        .bind(project_id)
        .bind(&report.root_path)
        .fetch_optional(pool)
        .await
        .map_err(|error| format!("Read previous workspace scan: {error}"))?;
        let previous_scan = previous_run.as_ref().map(|row| row.get::<String, _>("id"));
        let previous_complete = previous_run.as_ref().is_some_and(|row| {
            row.get::<i64, _>("truncated") == 0 && row.get::<i64, _>("scan_errors") == 0
        });

        let mut previous = HashMap::<String, (i64, Option<i64>)>::new();
        if let Some(previous_id) = previous_scan.as_deref() {
            let rows = sqlx::query(
                "SELECT path, size_bytes, modified_unix FROM workspace_files WHERE scan_id = ?",
            )
            .bind(previous_id)
            .fetch_all(pool)
            .await
            .map_err(|error| format!("Read previous workspace files: {error}"))?;
            for row in rows {
                previous.insert(
                    row.try_get("path").map_err(|error| error.to_string())?,
                    (
                        row.try_get("size_bytes").map_err(|error| error.to_string())?,
                        row.try_get("modified_unix").map_err(|error| error.to_string())?,
                    ),
                );
            }
        }

        let begin = S::new(
            "INSERT OR IGNORE INTO workspace_scan_runs (
                id,project_id,root_path,scanned_at_unix,total_files,total_bytes,
                hashed_files,skipped_hash_files,scan_errors,truncated,persistence_status
             ) VALUES (?,?,?,?,?,?,?,?,?,?,'staging')",
            vec![
                V::Text(report.scan_id.clone()),
                V::Text(project_id.to_owned()),
                V::Text(report.root_path.clone()),
                V::Integer(report.scanned_at_unix.min(i64::MAX as u64) as i64),
                V::Integer(report.total_files.min(i64::MAX as usize) as i64),
                V::Integer(report.total_bytes.min(i64::MAX as u64) as i64),
                V::Integer(report.hashed_files.min(i64::MAX as usize) as i64),
                V::Integer(report.skipped_hash_files.min(i64::MAX as usize) as i64),
                V::Integer(report.scan_errors.min(i64::MAX as usize) as i64),
                V::Integer(i64::from(report.truncated)),
            ],
        );
        submit_scan_writer_batch(
            writer,
            format!("workspace-scan:{}:begin", report.scan_id),
            vec![begin],
        )
        .await?;

        let semantic_statements = report.semantic_records.iter().map(|record| {
            S::new(
                "INSERT OR IGNORE INTO workspace_semantic_files
                 (scan_id,path,language,analysis_json,analysis_error) VALUES (?,?,?,?,?)",
                vec![
                    V::Text(report.scan_id.clone()),
                    V::Text(record.path.clone()),
                    V::Text(record.language.clone()),
                    record.analysis_json.clone().map(V::Text).unwrap_or(V::Null),
                    record.analysis_error.clone().map(V::Text).unwrap_or(V::Null),
                ],
            )
        });
        submit_scan_writer_batches(
            writer,
            &format!("workspace-scan:{}:semantic", report.scan_id),
            Box::new(semantic_statements),
        )
        .await?;

        let file_statements = report.files.iter().map(|file| {
            S::new(
                "INSERT OR IGNORE INTO workspace_files
                 (scan_id,path,extension,size_bytes,modified_unix,sha256,hash_skipped)
                 VALUES (?,?,?,?,?,?,?)",
                vec![
                    V::Text(report.scan_id.clone()),
                    V::Text(file.path.clone()),
                    file.extension.clone().map(V::Text).unwrap_or(V::Null),
                    V::Integer(file.size_bytes.min(i64::MAX as u64) as i64),
                    file.modified_unix
                        .map(|value| V::Integer(value.min(i64::MAX as u64) as i64))
                        .unwrap_or(V::Null),
                    file.sha256.clone().map(V::Text).unwrap_or(V::Null),
                    V::Integer(i64::from(file.hash_skipped)),
                ],
            )
        });
        submit_scan_writer_batches(
            writer,
            &format!("workspace-scan:{}:files", report.scan_id),
            Box::new(file_statements),
        )
        .await?;

        let mut current_paths = HashSet::with_capacity(report.files.len());
        let mut added = 0usize;
        let mut modified = 0usize;
        let mut unchanged = 0usize;
        let mut unverified = 0usize;

        for file in &report.files {
            current_paths.insert(file.path.as_str());
            let size = file.size_bytes.min(i64::MAX as u64) as i64;
            if let Some((before_size, before_modified)) = previous.get(&file.path) {
                let current_modified = file
                    .modified_unix
                    .map(|value| value.min(i64::MAX as u64) as i64);
                if *before_size != size || *before_modified != current_modified {
                    modified += 1;
                } else {
                    unchanged += 1;
                }
            } else if previous_complete {
                added += 1;
            } else if previous_scan.is_some() {
                unverified += 1;
            }
        }

        let current_change_statements = report.files.iter().filter_map(|file| {
            let change_type = if let Some((before_size, before_modified)) = previous.get(&file.path) {
                let size = file.size_bytes.min(i64::MAX as u64) as i64;
                let modified = file
                    .modified_unix
                    .map(|value| value.min(i64::MAX as u64) as i64);
                (*before_size != size || *before_modified != modified)
                    .then_some("modified_unverified")
            } else if previous_complete {
                Some("added")
            } else {
                None
            }?;
            Some(S::new(
                "INSERT OR IGNORE INTO project_file_changes
                 (id,project_id,scan_id,path,change_type,origin) VALUES (?,?,?,?,?,'observed')",
                vec![
                    V::Text(workspace_change_id(&report.scan_id, change_type, &file.path)),
                    V::Text(project_id.to_owned()),
                    V::Text(report.scan_id.clone()),
                    V::Text(file.path.clone()),
                    V::Text(change_type.to_owned()),
                ],
            ))
        });
        let deleted_change_statements = previous.keys().filter_map(|path| {
            if !previous_complete || current_paths.contains(path.as_str()) {
                return None;
            }
            Some(S::new(
                "INSERT OR IGNORE INTO project_file_changes
                 (id,project_id,scan_id,path,change_type,origin) VALUES (?,?,?,?, 'deleted','observed')",
                vec![
                    V::Text(workspace_change_id(&report.scan_id, "deleted", path)),
                    V::Text(project_id.to_owned()),
                    V::Text(report.scan_id.clone()),
                    V::Text(path.clone()),
                ],
            ))
        });
        submit_scan_writer_batches(
            writer,
            &format!("workspace-scan:{}:changes", report.scan_id),
            Box::new(current_change_statements.chain(deleted_change_statements)),
        )
        .await?;

        let summary = serde_json::json!({
            "scan_id": report.scan_id,
            "root_path": report.root_path,
            "total_files": report.total_files,
            "total_bytes": report.total_bytes,
            "hashed_files": report.hashed_files,
            "scan_errors": report.scan_errors,
            "scan_error_samples": report.scan_error_samples,
            "directories_visited": report.directories_visited,
            "max_depth": report.max_depth,
            "excluded_directories": report.excluded_directories,
            "scan_status": report.scan_status,
            "truncated": report.truncated,
            "semantic": {
                "analyzed": report.semantic_analyzed_files,
                "errors": report.semantic_error_files,
                "skipped": report.semantic_skipped_files
            },
            "delta": {
                "added": added,
                "modified": modified,
                "unchanged": unchanged,
                "unverified": unverified
            }
        });
        let finalize = vec![
            S::new(
                "UPDATE workspace_scan_runs SET persistence_status='complete'
                 WHERE id=? AND project_id=? AND persistence_status='staging'",
                vec![V::Text(report.scan_id.clone()), V::Text(project_id.to_owned())],
            ),
            S::new(
                "INSERT INTO project_memory
                 (id,project_id,memory_type,memory_key,content_json,source_scan_id)
                 VALUES (?,?, 'workspace_scan','latest',?,?)
                 ON CONFLICT(project_id,memory_type,memory_key) DO UPDATE SET
                   content_json=excluded.content_json,source_scan_id=excluded.source_scan_id,
                   updated_at=CURRENT_TIMESTAMP
                 WHERE NOT EXISTS (
                   SELECT 1
                   FROM workspace_scan_runs current_scan
                   JOIN workspace_scan_runs incoming_scan
                     ON incoming_scan.id=excluded.source_scan_id
                   WHERE current_scan.id=project_memory.source_scan_id
                     AND (
                       current_scan.scanned_at_unix > incoming_scan.scanned_at_unix
                       OR (
                         current_scan.scanned_at_unix = incoming_scan.scanned_at_unix
                         AND current_scan.rowid > incoming_scan.rowid
                       )
                     )
                 )",
                vec![
                    V::Text(format!("workspace-scan-summary:{project_id}")),
                    V::Text(project_id.to_owned()),
                    V::Text(summary.to_string()),
                    V::Text(report.scan_id.clone()),
                ],
            ),
        ];
        submit_scan_writer_batch(
            writer,
            format!("workspace-scan:{}:complete", report.scan_id),
            finalize,
        )
        .await?;
        Ok::<(), String>(())
    }
    .await;

    if let Err(error) = result {
        if let Err(cleanup_error) = writer
            .execute(
                "workspace-scan-staging-cleanup",
                vec![
                    S::new(
                        "DELETE FROM project_file_changes
                         WHERE scan_id=? AND EXISTS (
                           SELECT 1 FROM workspace_scan_runs
                           WHERE id=? AND persistence_status='staging'
                         )",
                        vec![
                            V::Text(report.scan_id.clone()),
                            V::Text(report.scan_id.clone()),
                        ],
                    ),
                    S::new(
                        "DELETE FROM workspace_scan_runs
                         WHERE id=? AND project_id=? AND persistence_status='staging'",
                        vec![
                            V::Text(report.scan_id.clone()),
                            V::Text(project_id.to_owned()),
                        ],
                    ),
                ],
            )
            .await
        {
            eprintln!(
                "Workspace scan {} staging cleanup deferred: {cleanup_error}",
                report.scan_id
            );
        }
        return Err(error);
    }
    Ok(())
}

/// Reclaim incomplete PostgreSQL workspace scans left behind by a process crash.
/// Child file/semantic rows are removed through their scan-generation foreign keys.
pub async fn cleanup_incomplete_scans_postgres(pool: &sqlx::PgPool) -> Result<u64, String> {
    let result =
        sqlx::query("DELETE FROM agent.workspace_scan_runs WHERE persistence_status='staging'")
            .execute(pool)
            .await
            .map_err(|error| format!("Reclaim incomplete PostgreSQL workspace scans: {error}"))?;
    Ok(result.rows_affected())
}

#[cfg(test)]
/// Legacy SQLite recovery adapter used only by tests.
pub async fn cleanup_incomplete_scans_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
) -> Result<u64, String> {
    let result = writer
        .execute(
            "workspace-scan-incomplete-reclaim",
            vec![
                crate::sqlite_writer::WriteStatement::new(
                    "DELETE FROM project_file_changes
                     WHERE scan_id IN (
                       SELECT id FROM workspace_scan_runs WHERE persistence_status='staging'
                     )",
                    vec![],
                ),
                crate::sqlite_writer::WriteStatement::new(
                    "DELETE FROM workspace_scan_runs WHERE persistence_status='staging'",
                    vec![],
                ),
            ],
        )
        .await?;
    Ok(result.rows_affected)
}

#[cfg(test)]
async fn persist_scan_report(
    pool: &sqlx::SqlitePool,
    project_id: &str,
    report: &WorkspaceScanReport,
) -> Result<(), String> {
    let writer = crate::sqlite_writer::SqliteWriteQueue::start(pool.clone(), "workspace-scan-test")
        .await
        .map_err(|error| error.to_string())?;
    let result = persist_scan_report_queued(pool, &writer, project_id, report).await;
    let shutdown = writer.shutdown().await;
    match (result, shutdown) {
        (Ok(()), Ok(_)) => Ok(()),
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(error),
    }
}

fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (
        status,
        Json(serde_json::json!({
            "error": message.to_string()
        })),
    )
}

pub async fn scan_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<WorkspaceScanReport>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &id, "workspace.read", "project").await?;
    let pool = &state
        .postgres
        .as_ref()
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Agent workspace repository is unavailable",
            )
        })?
        .agent;
    let project = sqlx::query("SELECT root_path FROM agent.projects WHERE id=$1")
        .bind(&id)
        .fetch_optional(pool)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let Some(project) = project else {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    };
    let root_path: Option<String> = project.get("root_path");
    let Some(root_path) = root_path else {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Project directory is not connected",
        ));
    };
    let scan_id = Uuid::new_v4().to_string();
    let result =
        tokio::task::spawn_blocking(move || scan_workspace(PathBuf::from(root_path), scan_id))
            .await
            .map_err(|e| {
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Workspace scan task failed: {e}"),
                )
            })?;
    let report = result.map_err(|e| api_error(StatusCode::BAD_REQUEST, e))?;
    persist_scan_report_postgres(pool, &id, &report)
        .await
        .map_err(|e| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to persist workspace scan: {e}"),
            )
        })?;
    Ok(Json(report))
}

async fn latest_scan_id(
    pool: &sqlx::PgPool,
    project_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM agent.workspace_scan_runs
         WHERE project_id=$1 AND persistence_status='complete'
         ORDER BY scanned_at_unix DESC,id DESC LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
}

pub async fn get_project_semantic_analysis(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &id, "workspace.read", "project").await?;
    let pool = &state
        .postgres
        .as_ref()
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Agent workspace repository is unavailable",
            )
        })?
        .agent;
    let scan_id = latest_scan_id(pool, &id)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project has no workspace scan"))?;
    let rows = sqlx::query(
        "SELECT path,language,analysis_json,analysis_error
         FROM agent.workspace_semantic_files WHERE scan_id=$1 ORDER BY path LIMIT 500",
    )
    .bind(&scan_id)
    .fetch_all(pool)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "path":row.get::<String,_>("path"),
                "language":row.get::<String,_>("language"),
                "analysis":row.get::<Option<Value>,_>("analysis_json"),
                "error":row.get::<Option<String>,_>("analysis_error")
            })
        })
        .collect();
    let returned = items.len();
    Ok(Json(
        json!({"project_id":id,"scan_id":scan_id,"items":items,"returned":returned,"limit":500,"storage":"postgresql"}),
    ))
}

fn normalize_workspace_candidate(path: &std::path::Path) -> String {
    use std::path::Component;
    let mut parts = Vec::<String>::new();
    for component in path.components() {
        match component {
            Component::Normal(value) => parts.push(value.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop();
            }
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return String::new(),
        }
    }
    parts.join("/")
}

fn append_typescript_import_candidates(candidates: &mut Vec<String>, base: &std::path::Path) {
    let mut push = |path: &std::path::Path| {
        let candidate = normalize_workspace_candidate(path);
        if !candidate.is_empty() && !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    };
    push(base);
    if let Some(extension) = base.extension().and_then(|value| value.to_str()) {
        let alternatives: &[&str] = match extension.to_ascii_lowercase().as_str() {
            "js" => &["ts", "tsx", "js", "jsx"],
            "jsx" => &["tsx", "jsx"],
            "mjs" => &["mts", "mjs"],
            "cjs" => &["cts", "cjs"],
            _ => &[],
        };
        for alternative in alternatives {
            push(&base.with_extension(*alternative));
        }
    } else {
        for extension in ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs", "json"] {
            push(&base.with_extension(extension));
        }
        for extension in ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"] {
            push(&base.join(format!("index.{extension}")));
        }
    }
}

fn resolve_dependency_file(
    source_path: &str,
    source_module: &str,
    target: &str,
    dependency_kind: &str,
    file_paths: &[String],
) -> Option<String> {
    let target = target.trim().trim_matches(['<', '>', '"', '\'']);
    if target.is_empty() {
        return None;
    }
    let source_file = std::path::Path::new(source_path);
    let source_parent = source_file
        .parent()
        .unwrap_or_else(|| std::path::Path::new(""));
    let source_extension = source_file
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    let is_typescript_javascript = matches!(
        source_extension.to_ascii_lowercase().as_str(),
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs"
    );
    if dependency_kind == "import"
        && is_typescript_javascript
        && (target.starts_with("./") || target.starts_with("../"))
    {
        let mut candidates = Vec::new();
        append_typescript_import_candidates(&mut candidates, &source_parent.join(target));
        return candidates.iter().find_map(|candidate| {
            file_paths
                .iter()
                .find(|path| path.as_str() == candidate || path.ends_with(&format!("/{candidate}")))
                .cloned()
        });
    }
    let leading_dots = if dependency_kind == "import" {
        target
            .chars()
            .take_while(|character| *character == '.')
            .count()
    } else {
        0
    };
    let target = if dependency_kind == "import" {
        target.trim_start_matches('.')
    } else {
        target
    };
    let mut import_parent = source_parent.to_path_buf();
    for _ in 1..leading_dots {
        import_parent.pop();
    }
    let module_path = target.replace('.', "/").replace("::", "/");
    let mut candidates = vec![
        normalize_workspace_candidate(&import_parent.join(target)),
        normalize_workspace_candidate(std::path::Path::new(target)),
        normalize_workspace_candidate(&import_parent.join(format!("{module_path}.py"))),
        normalize_workspace_candidate(&import_parent.join(format!("{module_path}.rs"))),
        normalize_workspace_candidate(&import_parent.join(format!("{module_path}/mod.rs"))),
        normalize_workspace_candidate(&import_parent.join(format!("{module_path}/__init__.py"))),
        normalize_workspace_candidate(std::path::Path::new(&format!("{module_path}.py"))),
        normalize_workspace_candidate(std::path::Path::new(&format!("{module_path}/__init__.py"))),
        normalize_workspace_candidate(std::path::Path::new(&format!("{module_path}.rs"))),
        normalize_workspace_candidate(std::path::Path::new(&format!("{module_path}/mod.rs"))),
    ];
    if dependency_kind == "import" && leading_dots > 0 && target.is_empty() {
        candidates.push(normalize_workspace_candidate(
            &import_parent.join("__init__.py"),
        ));
    }
    if dependency_kind == "mod" {
        let file_name = std::path::Path::new(source_path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let file_stem = std::path::Path::new(source_path)
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        let last_module = source_module.rsplit("::").next().unwrap_or_default();
        let mut module_dir = source_parent.to_path_buf();
        if file_name != "mod.rs" {
            if file_stem == last_module {
                module_dir.push(last_module);
            } else if let Some(nested) = source_module.strip_prefix("crate::") {
                for component in nested.split("::") {
                    if !component.is_empty() {
                        module_dir.push(component);
                    }
                }
            }
        }
        candidates.push(normalize_workspace_candidate(
            &module_dir.join(format!("{target}.rs")),
        ));
        candidates.push(normalize_workspace_candidate(
            &module_dir.join(format!("{target}/mod.rs")),
        ));
    }
    if !target.contains('/') && !target.contains('.') && !target.contains("::") {
        candidates.push(normalize_workspace_candidate(
            &source_parent.join(format!("{target}.h")),
        ));
        candidates.push(normalize_workspace_candidate(
            &source_parent.join(format!("{target}.hpp")),
        ));
    }
    candidates.retain(|candidate| !candidate.is_empty());
    file_paths
        .iter()
        .find(|path| {
            candidates.iter().any(|candidate| {
                path.as_str() == candidate || path.ends_with(&format!("/{candidate}"))
            })
        })
        .cloned()
}

fn resolve_source_symbol_id(
    symbol_index: &std::collections::HashMap<String, Vec<String>>,
    source_path: &str,
    source_module: &str,
) -> String {
    let source_prefix = format!("{source_path}::");
    symbol_index
        .get(source_module)
        .and_then(|ids| ids.iter().find(|id| id.starts_with(&source_prefix)))
        .cloned()
        .or_else(|| {
            symbol_index
                .iter()
                .filter(|(qualified, _)| qualified.ends_with(&format!("::{source_module}")))
                .flat_map(|(_, ids)| ids.iter())
                .find(|id| id.starts_with(&source_prefix))
                .cloned()
        })
        .unwrap_or_else(|| format!("file:{source_path}"))
}

fn resolve_symbol_targets(
    symbol_index: &std::collections::HashMap<String, Vec<String>>,
    target: &str,
) -> Vec<String> {
    let normalized = target
        .trim()
        .trim_start_matches("::")
        .strip_suffix("::*")
        .unwrap_or(target.trim().trim_start_matches("::"));
    let normalized = normalized.strip_prefix("crate::").unwrap_or(normalized);
    if let Some(exact) = symbol_index.get(normalized) {
        return exact.clone();
    }

    // Preserve ambiguity: collect every namespace-qualified suffix match instead
    // of selecting an arbitrary HashMap entry.
    let mut qualified = symbol_index
        .iter()
        .filter(|(name, _)| name.ends_with(&format!("::{normalized}")))
        .flat_map(|(_, ids)| ids.iter().cloned())
        .collect::<Vec<_>>();
    qualified.sort();
    qualified.dedup();
    if !qualified.is_empty() {
        return qualified;
    }

    let tail = normalized
        .rsplit(['.', ':', '>'])
        .find(|part| !part.is_empty())
        .unwrap_or(normalized);
    let mut short = symbol_index.get(tail).cloned().unwrap_or_default();
    short.sort();
    short.dedup();
    short
}

pub async fn get_project_symbol_graph(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &id, "workspace.read", "project").await?;
    use std::collections::HashMap;

    let pool = &state
        .postgres
        .as_ref()
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Agent workspace repository is unavailable",
            )
        })?
        .agent;
    let scan_id = latest_scan_id(pool, &id)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project has no workspace scan"))?;
    let rows = sqlx::query(
        "SELECT path,language,analysis_json FROM agent.workspace_semantic_files
         WHERE scan_id=$1 AND analysis_json IS NOT NULL ORDER BY path LIMIT 500",
    )
    .bind(&scan_id)
    .fetch_all(pool)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut nodes = Vec::<Value>::new();
    let mut edges = Vec::<Value>::new();
    let mut symbol_index = HashMap::<String, Vec<String>>::new();
    let mut file_paths = Vec::<String>::new();
    let mut pending = Vec::<(String, String, String, String)>::new();

    for row in rows {
        let path: String = row.get("path");
        let language: String = row.get("language");
        let analysis: Value = row
            .try_get("analysis_json")
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        file_paths.push(path.clone());
        nodes.push(serde_json::json!({
            "id": format!("file:{path}"),
            "path": path,
            "language": language,
            "kind": "file"
        }));

        if let Some(symbols) = analysis.get("symbols").and_then(Value::as_array) {
            for symbol in symbols {
                let Some(name) = symbol.get("name").and_then(Value::as_str) else {
                    continue;
                };
                let Some(qualified) = symbol.get("qualified_name").and_then(Value::as_str) else {
                    continue;
                };
                let node_id = format!("{path}::{qualified}");
                symbol_index
                    .entry(qualified.to_string())
                    .or_default()
                    .push(node_id.clone());
                symbol_index
                    .entry(name.to_string())
                    .or_default()
                    .push(node_id.clone());
                nodes.push(serde_json::json!({
                    "id": node_id, "path": path, "language": language,
                    "name": name, "qualified_name": qualified,
                    "kind": symbol.get("kind").cloned().unwrap_or(Value::Null),
                    "public": symbol.get("public").and_then(Value::as_bool).unwrap_or(false)
                }));
            }
        }
        if let Some(dependencies) = analysis.get("dependencies").and_then(Value::as_array) {
            for dependency in dependencies {
                let source_module = dependency
                    .get("source_module")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target = dependency
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let kind = dependency
                    .get("dependency_kind")
                    .and_then(Value::as_str)
                    .unwrap_or("dependency");
                pending.push((
                    path.clone(),
                    source_module.to_string(),
                    target.to_string(),
                    kind.to_string(),
                ));
            }
        }
    }

    let mut unresolved_symbols = 0usize;
    let mut ambiguous_symbols = 0usize;
    let mut unresolved_files = 0usize;
    for (source_path, source_module, target, kind) in pending {
        if kind == "system_include" {
            continue;
        }
        if matches!(kind.as_str(), "include" | "import" | "mod") {
            let destination =
                resolve_dependency_file(&source_path, &source_module, &target, &kind, &file_paths);
            if let Some(destination) = destination {
                edges.push(serde_json::json!({
                    "source": format!("file:{source_path}"),
                    "target": format!("file:{destination}"),
                    "kind": "file_dependency",
                    "dependency_kind": kind
                }));
            } else {
                unresolved_files += 1;
            }
        } else {
            let source_id = resolve_source_symbol_id(&symbol_index, &source_path, &source_module);
            let destinations = resolve_symbol_targets(&symbol_index, &target);
            if destinations.is_empty() {
                unresolved_symbols += 1;
            } else {
                let resolution = if destinations.len() > 1 {
                    ambiguous_symbols += 1;
                    "ambiguous"
                } else {
                    "resolved"
                };
                for destination in destinations {
                    edges.push(serde_json::json!({
                        "source": source_id,
                        "target": destination,
                        "kind": kind,
                        "resolution": resolution
                    }));
                }
            }
        }
    }

    let node_count = nodes.len();
    let edge_count = edges.len();
    Ok(Json(serde_json::json!({
        "project_id": id,
        "scan_id": scan_id,
        "nodes": nodes,
        "edges": edges,
        "summary": {
            "nodes": node_count,
            "resolved_edges": edge_count,
            "unresolved_symbol_references": unresolved_symbols,
            "ambiguous_symbol_references": ambiguous_symbols,
            "unresolved_file_dependencies": unresolved_files
        }
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::initialize_split;

    struct TestWorkspace {
        path: PathBuf,
    }

    impl TestWorkspace {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("crai-workspace-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).expect("create temporary workspace");
            Self { path }
        }

        fn write(&self, relative: &str, contents: &[u8]) {
            let path = self.path.join(relative);
            fs::create_dir_all(path.parent().expect("file parent")).expect("create parent");
            fs::write(path, contents).expect("write workspace fixture");
        }
    }

    impl Drop for TestWorkspace {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct TestDatabases {
        _dir: TestWorkspace,
        pools: crate::database::DatabasePools,
    }

    async fn test_databases() -> TestDatabases {
        let dir = TestWorkspace::new();
        let user = dir.path.join("user.db");
        let agent = dir.path.join("agent.db");
        let pools = initialize_split(
            user.to_str().expect("user database path"),
            agent.to_str().expect("agent database path"),
            None,
        )
        .await
        .expect("initialize isolated test databases");

        sqlx::query(
            "INSERT INTO projects (id, name, root_path) VALUES ('project-1', 'Scanner test', ?)",
        )
        .bind(dir.path.to_string_lossy().to_string())
        .execute(&pools.agent)
        .await
        .expect("insert test project");

        TestDatabases { _dir: dir, pools }
    }

    #[test]
    fn symbol_resolution_preserves_namespace_ambiguity() {
        let index = std::collections::HashMap::from([
            (
                "crate::audio::Mixer".to_string(),
                vec!["a.rs::Mixer".to_string()],
            ),
            (
                "crate::video::Mixer".to_string(),
                vec!["b.rs::Mixer".to_string()],
            ),
        ]);
        let matches = resolve_symbol_targets(&index, "Mixer");
        assert_eq!(matches.len(), 2);
        assert!(matches.contains(&"a.rs::Mixer".to_string()));
        assert!(matches.contains(&"b.rs::Mixer".to_string()));
    }

    #[test]
    fn symbol_resolution_prefers_exact_qualified_name() {
        let index = std::collections::HashMap::from([
            (
                "crate::audio::Mixer".to_string(),
                vec!["a.rs::Mixer".to_string()],
            ),
            (
                "crate::video::Mixer".to_string(),
                vec!["b.rs::Mixer".to_string()],
            ),
        ]);
        assert_eq!(
            resolve_symbol_targets(&index, "crate::audio::Mixer"),
            vec!["a.rs::Mixer".to_string()]
        );
    }

    #[test]
    fn symbol_resolution_supports_namespace_suffix_and_crate_prefix() {
        let index = std::collections::HashMap::from([(
            "crate::audio::Mixer".to_string(),
            vec!["a.rs::Mixer".to_string()],
        )]);
        assert_eq!(
            resolve_symbol_targets(&index, "audio::Mixer"),
            vec!["a.rs::Mixer".to_string()]
        );
        assert_eq!(
            resolve_symbol_targets(&index, "::crate::audio::Mixer"),
            vec!["a.rs::Mixer".to_string()]
        );
    }
    #[test]
    fn detects_common_engineering_and_graphics_source_languages() {
        let cases = [
            ("src/main.rs", Some("rust")),
            ("src/engine.cpp", Some("cpp")),
            ("include/engine.hpp", Some("cpp")),
            ("tools/character.py", Some("python")),
            ("ui/App.tsx", Some("typescript")),
            ("ui/app.jsx", Some("javascript")),
            ("ui/worker.mts", Some("typescript")),
            ("ui/worker.mjs", Some("javascript")),
            ("shaders/lighting.wgsl", Some("wgsl")),
            ("shaders/material.hlsl", Some("hlsl")),
            ("shaders/basic.frag", Some("glsl")),
            ("README.md", None),
        ];

        for (path, expected) in cases {
            let extension = FsPath::new(path)
                .extension()
                .and_then(|value| value.to_str());
            assert_eq!(
                detect_source_language(extension),
                expected,
                "language detection for {path}"
            );
        }
    }

    #[test]
    fn scanner_semantically_analyzes_typescript_and_javascript_sources() {
        let workspace = TestWorkspace::new();
        workspace.write(
            "src/App.tsx",
            b"import { Button } from './Button'; export interface Props { label: string; } export const App = (props: Props) => <Button>{props.label}</Button>;"
        );
        workspace.write("src/helper.js", b"export function helper() { return 1; }");
        let report = scan_workspace(workspace.path.clone(), "scan-web-languages".to_string())
            .expect("scan TypeScript and JavaScript sources");
        assert_eq!(report.total_files, 2);
        assert_eq!(report.semantic_analyzed_files, 2);
        assert!(report.files.iter().any(
            |file| file.path == "src/App.tsx" && file.language.as_deref() == Some("typescript")
        ));
        assert!(report
            .files
            .iter()
            .any(|file| file.path == "src/helper.js"
                && file.language.as_deref() == Some("javascript")));
    }

    #[test]
    fn scanner_recurses_through_deep_directories_and_reports_depth() {
        let workspace = TestWorkspace::new();
        let deep_path = (1..=12)
            .map(|level| format!("level-{level}"))
            .collect::<Vec<_>>()
            .join("/");
        workspace.write(
            &format!("{deep_path}/src/deep.rs"),
            b"pub fn deeply_nested() {}\n",
        );

        let report = scan_workspace(workspace.path.clone(), "scan-deep".to_string())
            .expect("scan deeply nested workspace");

        assert_eq!(report.scan_status, "complete");
        assert_eq!(report.total_files, 1);
        assert!(report.directories_visited >= 13);
        assert!(report.max_depth >= 13);
        assert_eq!(report.files[0].path, format!("{deep_path}/src/deep.rs"));
    }

    #[test]
    fn scanner_does_not_silently_drop_files_from_nested_ignore_rules() {
        let workspace = TestWorkspace::new();
        workspace.write("module/.gitignore", b"src/\n");
        workspace.write("module/src/important.rs", b"pub fn important() {}\n");

        let report = scan_workspace(workspace.path.clone(), "scan-ignore".to_string())
            .expect("scan workspace with nested gitignore");

        assert_eq!(report.total_files, 2);
        assert!(report
            .files
            .iter()
            .any(|file| file.path == "module/src/important.rs"));
        assert_eq!(report.scan_status, "complete");
    }

    #[test]
    fn semantic_analysis_payloads_respect_per_record_and_total_budgets() {
        assert!(semantic_analysis_fits_budget(
            MAX_SEMANTIC_ANALYSIS_BYTES,
            0
        ));
        assert!(!semantic_analysis_fits_budget(
            MAX_SEMANTIC_ANALYSIS_BYTES + 1,
            0
        ));
        assert!(semantic_analysis_fits_budget(
            MAX_SEMANTIC_ANALYSIS_BYTES,
            MAX_TOTAL_SEMANTIC_ANALYSIS_BYTES - MAX_SEMANTIC_ANALYSIS_BYTES
        ));
        assert!(!semantic_analysis_fits_budget(
            1,
            MAX_TOTAL_SEMANTIC_ANALYSIS_BYTES
        ));
    }

    #[test]
    fn scanner_reports_empty_and_excluded_workspace_states_explicitly() {
        let workspace = TestWorkspace::new();
        fs::create_dir_all(workspace.path.join("target/debug")).expect("create excluded tree");
        fs::write(
            workspace.path.join("target/debug/generated.rs"),
            "fn generated() {}",
        )
        .expect("write excluded source");

        let report = scan_workspace(workspace.path.clone(), "scan-empty".to_string())
            .expect("scan empty effective workspace");

        assert_eq!(report.total_files, 0);
        assert_eq!(report.scan_status, "empty");
        assert_eq!(report.excluded_directories, 1);
    }

    #[test]
    fn scanner_collects_rust_semantics_and_reports_invalid_or_skipped_files() {
        let workspace = TestWorkspace::new();
        workspace.write("src/lib.rs", b"pub struct Engine;\npub fn start() {}\n");
        workspace.write("src/broken.rs", b"pub fn broken( {");
        workspace.write("README.md", b"not rust");

        let oversized = vec![b' '; (MAX_SEMANTIC_FILE_BYTES + 1) as usize];
        workspace.write("src/oversized.rs", &oversized);

        let report = scan_workspace(workspace.path.clone(), "scan-test".to_string())
            .expect("scan fixture workspace");

        assert_eq!(report.total_files, 4);
        assert_eq!(report.semantic_analyzed_files, 1);
        assert_eq!(report.semantic_error_files, 1);
        assert_eq!(report.semantic_skipped_files, 1);
        assert_eq!(report.semantic_records.len(), 2);

        let valid = report
            .semantic_records
            .iter()
            .find(|record| record.path == "src/lib.rs")
            .expect("valid Rust semantic record");
        let analysis: Value = serde_json::from_str(valid.analysis_json.as_deref().unwrap())
            .expect("serialized semantic analysis");
        let symbols = analysis["symbols"].as_array().expect("symbols array");
        assert!(symbols.iter().any(|symbol| symbol["name"] == "Engine"));
        assert!(symbols.iter().any(|symbol| symbol["name"] == "start"));

        let invalid = report
            .semantic_records
            .iter()
            .find(|record| record.path == "src/broken.rs")
            .expect("invalid Rust semantic record");
        assert!(invalid.analysis_json.is_none());
        assert!(invalid.analysis_error.is_some());
    }

    #[tokio::test]
    async fn scanner_does_not_compare_different_workspace_roots() {
        let databases = test_databases().await;
        let first_workspace = TestWorkspace::new();
        first_workspace.write("src/old.rs", b"pub fn old() {}\\n");
        let first = scan_workspace(first_workspace.path.clone(), "scan-old-root".to_string())
            .expect("scan original workspace");
        persist_scan_report(&databases.pools.agent, "project-1", &first)
            .await
            .expect("persist original workspace scan");

        let second_workspace = TestWorkspace::new();
        second_workspace.write("src/new.rs", b"pub fn new() {}\\n");
        let second = scan_workspace(second_workspace.path.clone(), "scan-new-root".to_string())
            .expect("scan replacement workspace");
        persist_scan_report(&databases.pools.agent, "project-1", &second)
            .await
            .expect("persist replacement workspace scan");

        let changes: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_file_changes WHERE project_id = 'project-1'",
        )
        .fetch_one(&databases.pools.agent)
        .await
        .expect("count project file changes");
        assert_eq!(
            changes, 0,
            "files from unrelated workspace roots must not be compared"
        );

        databases.pools.user.close().await;
        databases.pools.agent.close().await;
    }

    #[tokio::test]
    async fn scanner_persists_semantics_and_latest_scan_is_queryable() {
        let databases = test_databases().await;
        let workspace = TestWorkspace::new();
        workspace.write("src/main.rs", b"pub fn boot() {}\n");

        let first = scan_workspace(workspace.path.clone(), "scan-first".to_string())
            .expect("first workspace scan");
        assert_eq!(first.semantic_analyzed_files, 1);
        persist_scan_report(&databases.pools.agent, "project-1", &first)
            .await
            .expect("persist first scan");

        let stored: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM workspace_semantic_files WHERE scan_id = 'scan-first'",
        )
        .fetch_one(&databases.pools.agent)
        .await
        .expect("count persisted semantic rows");
        assert_eq!(stored, 1);

        let stored_json: String = sqlx::query_scalar(
            "SELECT analysis_json FROM workspace_semantic_files WHERE scan_id = 'scan-first' AND path = 'src/main.rs'",
        )
        .fetch_one(&databases.pools.agent)
        .await
        .expect("read persisted semantic analysis");
        let stored_analysis: Value =
            serde_json::from_str(&stored_json).expect("parse persisted analysis");
        assert!(stored_analysis["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "boot"));

        workspace.write("src/main.rs", b"pub fn shutdown() {}\n");
        let second = scan_workspace(workspace.path.clone(), "scan-second".to_string())
            .expect("second workspace scan");
        persist_scan_report(&databases.pools.agent, "project-1", &second)
            .await
            .expect("persist second scan");

        let latest_scan = latest_scan_id(&databases.pools.agent, "project-1")
            .await
            .expect("query latest scan id")
            .expect("latest scan exists");
        assert_eq!(latest_scan, "scan-second");

        let latest_path_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM workspace_semantic_files WHERE scan_id = ?")
                .bind(&latest_scan)
                .fetch_one(&databases.pools.agent)
                .await
                .expect("count latest semantic rows");
        assert_eq!(latest_path_count, 1);

        let latest_json: String = sqlx::query_scalar(
            "SELECT analysis_json FROM workspace_semantic_files WHERE scan_id = ? AND path = 'src/main.rs'",
        )
        .bind(&latest_scan)
        .fetch_one(&databases.pools.agent)
        .await
        .expect("read latest semantic analysis");
        let latest_analysis: Value =
            serde_json::from_str(&latest_json).expect("parse latest semantic analysis");
        assert!(latest_analysis["symbols"]
            .as_array()
            .unwrap()
            .iter()
            .any(|symbol| symbol["name"] == "shutdown"));

        let memory_json: String = sqlx::query_scalar(
            "SELECT content_json FROM project_memory WHERE project_id = 'project-1' AND memory_type = 'workspace_scan' AND memory_key = 'latest'",
        )
        .fetch_one(&databases.pools.agent)
        .await
        .expect("read workspace scan memory");
        let memory: Value =
            serde_json::from_str(&memory_json).expect("parse workspace scan memory");
        assert_eq!(memory["scan_id"], "scan-second");
        assert_eq!(memory["semantic"]["analyzed"], 1);

        databases.pools.user.close().await;
        databases.pools.agent.close().await;
    }
    #[test]
    fn resolves_source_relative_import_include_and_module_files() {
        let files = vec![
            "src/main.c".to_string(),
            "src/helper.h".to_string(),
            "src/pkg/module.py".to_string(),
            "src/pkg/__init__.py".to_string(),
            "src/audio.rs".to_string(),
            "src/audio/effects.rs".to_string(),
            "src/nested/mod.rs".to_string(),
            "src/nested/child.rs".to_string(),
            "include/shared.hpp".to_string(),
        ];
        assert_eq!(
            resolve_dependency_file("src/main.c", "", "helper.h", "include", &files).as_deref(),
            Some("src/helper.h")
        );
        assert_eq!(
            resolve_dependency_file("src/main.py", "", "pkg.module", "import", &files).as_deref(),
            Some("src/pkg/module.py")
        );
        assert_eq!(
            resolve_dependency_file("src/pkg/sub.py", "", ".", "import", &files).as_deref(),
            Some("src/pkg/__init__.py")
        );
        assert_eq!(
            resolve_dependency_file("src/pkg/__init__.py", "", ".module", "import", &files)
                .as_deref(),
            Some("src/pkg/module.py")
        );
        assert_eq!(
            resolve_dependency_file("src/lib.rs", "crate", "audio", "mod", &files).as_deref(),
            Some("src/audio.rs")
        );
        assert_eq!(
            resolve_dependency_file("src/lib.rs", "crate::audio", "effects", "mod", &files)
                .as_deref(),
            Some("src/audio/effects.rs")
        );
        assert_eq!(
            resolve_dependency_file("src/nested/mod.rs", "crate::nested", "child", "mod", &files)
                .as_deref(),
            Some("src/nested/child.rs")
        );
        assert_eq!(
            resolve_dependency_file("src/main.c", "", "../include/shared.hpp", "include", &files)
                .as_deref(),
            Some("include/shared.hpp")
        );
    }

    #[test]
    fn typescript_imports_resolve_relative_extensions_and_index_files() {
        let files = vec![
            "src/Button.tsx".to_string(),
            "src/utils.ts".to_string(),
            "src/components/index.tsx".to_string(),
            "src/legacy.tsx".to_string(),
        ];
        assert_eq!(
            resolve_dependency_file("src/App.tsx", "", "./Button", "import", &files).as_deref(),
            Some("src/Button.tsx")
        );
        assert_eq!(
            resolve_dependency_file("src/pages/Home.tsx", "", "../utils", "import", &files)
                .as_deref(),
            Some("src/utils.ts")
        );
        assert_eq!(
            resolve_dependency_file("src/App.tsx", "", "./components", "import", &files).as_deref(),
            Some("src/components/index.tsx")
        );
        assert_eq!(
            resolve_dependency_file("src/App.tsx", "", "./legacy.js", "import", &files).as_deref(),
            Some("src/legacy.tsx")
        );
    }

    #[test]
    fn resolves_call_sources_and_qualified_member_targets() {
        let mut index = std::collections::HashMap::<String, Vec<String>>::new();
        index.insert(
            "global::audio::render".into(),
            vec!["src/audio.cpp::global::audio::render".into()],
        );
        index.insert(
            "helper".into(),
            vec!["src/audio.cpp::global::audio::helper".into()],
        );
        index.insert("run".into(), vec!["src/main.py::run".into()]);

        assert_eq!(
            resolve_source_symbol_id(&index, "src/audio.cpp", "audio::render"),
            "src/audio.cpp::global::audio::render"
        );
        assert_eq!(
            resolve_source_symbol_id(&index, "src/main.py", "run"),
            "src/main.py::run"
        );
        index.insert(
            "crate::audio".into(),
            vec!["src/lib.rs::crate::audio".into()],
        );
        assert_eq!(
            resolve_symbol_targets(&index, "crate::audio::*")[0],
            "src/lib.rs::crate::audio"
        );
        assert_eq!(
            resolve_symbol_targets(&index, "self.helper")[0],
            "src/audio.cpp::global::audio::helper"
        );
        assert_eq!(
            resolve_source_symbol_id(&index, "src/missing.rs", "missing"),
            "file:src/missing.rs"
        );
    }

    #[tokio::test]
    async fn patch_lifecycle_audit_and_operation_lock_are_consistent() {
        let databases = test_databases().await;
        sqlx::query(
            "INSERT INTO project_patch_proposals
             (id, project_id, path, expected_sha256, proposed_sha256, original_content, proposed_content, unified_diff, status)
             VALUES ('patch-1', 'project-1', 'src/lib.rs', 'old-hash', 'new-hash', 'old', 'new', 'diff', 'proposed')",
        )
        .execute(&databases.pools.agent)
        .await
        .expect("insert patch proposal");

        let created_events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_patch_events WHERE proposal_id = 'patch-1' AND event_type = 'created'",
        )
        .fetch_one(&databases.pools.agent)
        .await
        .expect("read created audit event");
        assert_eq!(created_events, 1);

        sqlx::query("UPDATE project_patch_proposals SET status = 'approved' WHERE id = 'patch-1'")
            .execute(&databases.pools.agent)
            .await
            .expect("approve patch proposal");
        let approval_events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_patch_events WHERE proposal_id = 'patch-1' AND event_type = 'approved'",
        )
        .fetch_one(&databases.pools.agent)
        .await
        .expect("read approval audit event");
        assert_eq!(approval_events, 1);

        let first_lock = sqlx::query(
            "INSERT OR IGNORE INTO project_patch_locks (proposal_id, project_id, operation)
             SELECT id, project_id, 'apply' FROM project_patch_proposals
             WHERE id = 'patch-1' AND project_id = 'project-1' AND status = 'approved'",
        )
        .execute(&databases.pools.agent)
        .await
        .expect("acquire first operation lock");
        assert_eq!(first_lock.rows_affected(), 1);

        let second_lock = sqlx::query(
            "INSERT OR IGNORE INTO project_patch_locks (proposal_id, project_id, operation)
             SELECT id, project_id, 'apply' FROM project_patch_proposals
             WHERE id = 'patch-1' AND project_id = 'project-1' AND status = 'approved'",
        )
        .execute(&databases.pools.agent)
        .await
        .expect("attempt duplicate operation lock");
        assert_eq!(second_lock.rows_affected(), 0);

        databases.pools.user.close().await;
        databases.pools.agent.close().await;
    }
}
