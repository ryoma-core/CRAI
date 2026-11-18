use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use ignore::{DirEntry, WalkBuilder};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::UNIX_EPOCH,
};
use uuid::Uuid;

use crate::AppState;

const MAX_FILES: usize = 50_000;
const MAX_HASH_FILE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_TOTAL_HASH_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SEMANTIC_FILE_BYTES: u64 = 1024 * 1024;
const MAX_TOTAL_SEMANTIC_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SEMANTIC_FILES: usize = 200;

#[derive(Serialize)]
pub struct WorkspaceFile {
    path: String,
    extension: Option<String>,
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

fn calculate_sha256(path: &FsPath) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];

    loop {
        let read_bytes = file.read(&mut buffer)?;

        if read_bytes == 0 {
            break;
        }

        hasher.update(&buffer[..read_bytes]);
    }

    Ok(hex::encode(hasher.finalize()))
}

fn scan_workspace(root: PathBuf, scan_id: String) -> Result<WorkspaceScanReport, String> {
    let root =
        fs::canonicalize(&root).map_err(|e| format!("Cannot access project directory: {e}"))?;

    if !root.is_dir() {
        return Err("Project root path is not a directory".to_string());
    }

    let root_string = root.to_string_lossy().to_string();

    let mut builder = WalkBuilder::new(&root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .ignore(true)
        .follow_links(false)
        .filter_entry(should_visit);

    let walker = builder.build();

    let mut files = Vec::new();
    let mut total_bytes = 0u64;
    let mut hashed_files = 0usize;
    let mut skipped_hash_files = 0usize;
    let mut scan_errors = 0usize;
    let mut total_hashed_bytes = 0u64;
    let mut truncated = false;
    let mut semantic_analyzed_files = 0usize;
    let mut semantic_error_files = 0usize;
    let mut semantic_skipped_files = 0usize;
    let mut semantic_total_bytes = 0u64;
    let mut semantic_records = Vec::new();
    let mut semantic_candidates = 0usize;

    for result in walker {
        let entry = match result {
            Ok(entry) => entry,
            Err(_) => {
                scan_errors += 1;
                continue;
            }
        };

        if entry.depth() == 0 {
            continue;
        }

        let file_type = match entry.file_type() {
            Some(file_type) => file_type,
            None => {
                scan_errors += 1;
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
            Err(_) => {
                scan_errors += 1;
                continue;
            }
        };

        let relative_path = match entry.path().strip_prefix(&root) {
            Ok(path) => path.to_string_lossy().replace('\\', "/"),
            Err(_) => {
                scan_errors += 1;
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

        let can_hash = size_bytes <= MAX_HASH_FILE_BYTES
            && total_hashed_bytes.saturating_add(size_bytes) <= MAX_TOTAL_HASH_BYTES;

        let (sha256, hash_skipped) = if can_hash {
            match calculate_sha256(entry.path()) {
                Ok(hash) => {
                    hashed_files += 1;
                    total_hashed_bytes = total_hashed_bytes.saturating_add(size_bytes);
                    (Some(hash), false)
                }
                Err(_) => {
                    scan_errors += 1;
                    skipped_hash_files += 1;
                    (None, true)
                }
            }
        } else {
            skipped_hash_files += 1;
            (None, true)
        };

        if extension.as_deref() == Some("rs") {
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
                            Ok(analysis) => match serde_json::to_string(&analysis) {
                                Ok(analysis_json) => {
                                    semantic_analyzed_files += 1;
                                    semantic_records.push(SemanticFileRecord {
                                        path: relative_path.clone(),
                                        analysis_json: Some(analysis_json),
                                        analysis_error: None,
                                    });
                                }
                                Err(error) => {
                                    semantic_error_files += 1;
                                    semantic_records.push(SemanticFileRecord {
                                        path: relative_path.clone(),
                                        analysis_json: None,
                                        analysis_error: Some(format!(
                                            "serialization failed: {error}"
                                        )),
                                    });
                                }
                            },
                            Err(error) => {
                                semantic_error_files += 1;
                                semantic_records.push(SemanticFileRecord {
                                    path: relative_path.clone(),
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

        files.push(WorkspaceFile {
            path: relative_path,
            extension,
            size_bytes,
            modified_unix,
            sha256,
            hash_skipped,
        });
    }

    Ok(WorkspaceScanReport {
        scan_id,
        root_path: root_string,
        scanned_at_unix: std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        total_files: files.len(),
        total_bytes,
        hashed_files,
        skipped_hash_files,
        scan_errors,
        truncated,
        files,
        semantic_analyzed_files,
        semantic_error_files,
        semantic_skipped_files,
        semantic_records,
    })
}

async fn persist_scan_report(
    pool: &sqlx::SqlitePool,
    project_id: &str,
    report: &WorkspaceScanReport,
) -> Result<(), sqlx::Error> {
    use std::collections::{HashMap, HashSet};

    let mut tx = pool.begin().await?;
    let previous_run = sqlx::query(
        "SELECT id, truncated, scan_errors FROM workspace_scan_runs
         WHERE project_id = ? ORDER BY scanned_at_unix DESC LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await?;
    let previous_scan = previous_run.as_ref().map(|row| row.get::<String, _>("id"));
    let previous_complete = previous_run.as_ref().is_some_and(|row| {
        row.get::<i64, _>("truncated") == 0 && row.get::<i64, _>("scan_errors") == 0
    });

    let mut previous = HashMap::<String, (Option<String>, i64)>::new();
    if let Some(previous_id) = previous_scan.as_deref() {
        let rows =
            sqlx::query("SELECT path, sha256, size_bytes FROM workspace_files WHERE scan_id = ?")
                .bind(previous_id)
                .fetch_all(&mut *tx)
                .await?;
        for row in rows {
            previous.insert(row.get("path"), (row.get("sha256"), row.get("size_bytes")));
        }
    }

    sqlx::query(
        "INSERT INTO workspace_scan_runs (
            id, project_id, root_path, scanned_at_unix, total_files, total_bytes,
            hashed_files, skipped_hash_files, scan_errors, truncated
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&report.scan_id)
    .bind(project_id)
    .bind(&report.root_path)
    .bind(report.scanned_at_unix.min(i64::MAX as u64) as i64)
    .bind(report.total_files.min(i64::MAX as usize) as i64)
    .bind(report.total_bytes.min(i64::MAX as u64) as i64)
    .bind(report.hashed_files.min(i64::MAX as usize) as i64)
    .bind(report.skipped_hash_files.min(i64::MAX as usize) as i64)
    .bind(report.scan_errors.min(i64::MAX as usize) as i64)
    .bind(i64::from(report.truncated))
    .execute(&mut *tx)
    .await?;

    for record in &report.semantic_records {
        sqlx::query(
            "INSERT INTO workspace_semantic_files (scan_id, path, language, analysis_json, analysis_error)
             VALUES (?, ?, 'rust', ?, ?)",
        )
        .bind(&report.scan_id)
        .bind(&record.path)
        .bind(record.analysis_json.as_deref())
        .bind(record.analysis_error.as_deref())
        .execute(&mut *tx)
        .await?;
    }

    let mut current_paths = HashSet::with_capacity(report.files.len());
    let mut added = 0usize;
    let mut modified = 0usize;
    let mut unchanged = 0usize;
    let mut unverified = 0usize;

    for file in &report.files {
        current_paths.insert(file.path.as_str());
        let size = file.size_bytes.min(i64::MAX as u64) as i64;
        sqlx::query(
            "INSERT INTO workspace_files (scan_id, path, extension, size_bytes, modified_unix, sha256, hash_skipped)
             VALUES (?, ?, ?, ?, ?, ?, ?)"
        )
        .bind(&report.scan_id).bind(&file.path).bind(file.extension.as_deref()).bind(size)
        .bind(file.modified_unix.map(|v| v.min(i64::MAX as u64) as i64))
        .bind(file.sha256.as_deref()).bind(i64::from(file.hash_skipped))
        .execute(&mut *tx).await?;

        if let Some((before_hash, before_size)) = previous.get(&file.path) {
            let change = match (before_hash.as_deref(), file.sha256.as_deref()) {
                (Some(before), Some(after)) if before != after => {
                    modified += 1;
                    Some("modified")
                }
                (Some(_), Some(_)) => {
                    unchanged += 1;
                    None
                }
                _ if *before_size != size => {
                    modified += 1;
                    Some("modified_unverified")
                }
                _ => {
                    unverified += 1;
                    None
                }
            };
            if let Some(change_type) = change {
                sqlx::query(
                    "INSERT INTO project_file_changes (id, project_id, scan_id, path, change_type, before_sha256, after_sha256, origin)
                     VALUES (?, ?, ?, ?, ?, ?, ?, 'observed')"
                )
                .bind(Uuid::new_v4().to_string()).bind(project_id).bind(&report.scan_id)
                .bind(&file.path).bind(change_type).bind(before_hash).bind(file.sha256.as_deref())
                .execute(&mut *tx).await?;
            }
        } else if previous_complete {
            added += 1;
            sqlx::query(
                "INSERT INTO project_file_changes (id, project_id, scan_id, path, change_type, after_sha256, origin)
                 VALUES (?, ?, ?, ?, 'added', ?, 'observed')"
            )
            .bind(Uuid::new_v4().to_string()).bind(project_id).bind(&report.scan_id)
            .bind(&file.path).bind(file.sha256.as_deref()).execute(&mut *tx).await?;
        } else if previous_scan.is_some() {
            // A partial previous scan cannot prove that this path is newly added.
            unverified += 1;
        }
    }

    if previous_complete && !report.truncated && report.scan_errors == 0 {
        for (path, (before_hash, _)) in &previous {
            if !current_paths.contains(path.as_str()) {
                sqlx::query(
                    "INSERT INTO project_file_changes (id, project_id, scan_id, path, change_type, before_sha256, origin)
                     VALUES (?, ?, ?, ?, 'deleted', ?, 'observed')"
                )
                .bind(Uuid::new_v4().to_string()).bind(project_id).bind(&report.scan_id)
                .bind(path).bind(before_hash.as_deref()).execute(&mut *tx).await?;
            }
        }
    }

    let summary = serde_json::json!({
        "scan_id": report.scan_id,
        "root_path": report.root_path,
        "total_files": report.total_files,
        "total_bytes": report.total_bytes,
        "hashed_files": report.hashed_files,
        "scan_errors": report.scan_errors,
        "truncated": report.truncated,
        "semantic": { "analyzed": report.semantic_analyzed_files, "errors": report.semantic_error_files, "skipped": report.semantic_skipped_files },
        "delta": { "added": added, "modified": modified, "unchanged": unchanged, "unverified": unverified }
    });
    sqlx::query(
        "INSERT INTO project_memory (id, project_id, memory_type, memory_key, content_json, source_scan_id)
         VALUES (?, ?, 'workspace_scan', 'latest', ?, ?)
         ON CONFLICT(project_id, memory_type, memory_key) DO UPDATE SET
            content_json = excluded.content_json, source_scan_id = excluded.source_scan_id,
            updated_at = CURRENT_TIMESTAMP"
    )
    .bind(Uuid::new_v4().to_string()).bind(project_id)
    .bind(summary.to_string()).bind(&report.scan_id).execute(&mut *tx).await?;

    tx.commit().await?;
    Ok(())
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
    let row = sqlx::query("SELECT root_path FROM projects WHERE id = ?")
        .bind(&id)
        .fetch_optional(&state.agent_db)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let Some(row) = row else {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    };

    let root_path: Option<String> = row.get("root_path");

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

    persist_scan_report(&state.agent_db, &id, &report)
        .await
        .map_err(|e| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to persist workspace scan: {e}"),
            )
        })?;

    Ok(Json(report))
}


pub async fn get_project_semantic_analysis(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let latest_scan = sqlx::query_scalar::<_, String>(
        "SELECT id FROM workspace_scan_runs WHERE project_id = ? ORDER BY scanned_at_unix DESC LIMIT 1",
    )
    .bind(&id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let Some(scan_id) = latest_scan else {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Project has no workspace scan",
        ));
    };

    let rows = sqlx::query(
        "SELECT path, language, analysis_json, analysis_error FROM workspace_semantic_files WHERE scan_id = ? ORDER BY path LIMIT 500",
    )
    .bind(&scan_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let analysis_json: Option<String> = row.get("analysis_json");
            let analysis = analysis_json
                .as_deref()
                .and_then(|value| serde_json::from_str::<Value>(value).ok());
            serde_json::json!({
                "path": row.get::<String, _>("path"),
                "language": row.get::<String, _>("language"),
                "analysis": analysis,
                "error": row.get::<Option<String>, _>("analysis_error"),
            })
        })
        .collect();

    let returned = items.len();
    Ok(Json(serde_json::json!({
        "project_id": id,
        "scan_id": scan_id,
        "items": items,
        "returned": returned,
        "limit": 500
    })))
}
