use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use crate::agent_control;
use crate::AppState;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum DiffStatus {
    Added,
    Deleted,
    Modified,
    Unchanged,
    Unverified,
}

#[derive(Deserialize)]
pub struct DiffQuery {
    from: String,
    to: String,
}

#[derive(Debug, Serialize)]
struct WorkspaceDiffEntry {
    path: String,
    status: DiffStatus,
    previous_size_bytes: Option<u64>,
    current_size_bytes: Option<u64>,
    previous_sha256: Option<String>,
    current_sha256: Option<String>,
}

#[derive(Debug, Default, Serialize)]
struct DiffSummary {
    added: usize,
    deleted: usize,
    modified: usize,
    unchanged: usize,
    unverified: usize,
}

#[derive(Serialize)]
pub struct WorkspaceDiffReport {
    project_id: String,
    from_scan_id: String,
    to_scan_id: String,
    from_complete: bool,
    to_complete: bool,
    summary: DiffSummary,
    changes: Vec<WorkspaceDiffEntry>,
}

struct FileSnapshot {
    size_bytes: u64,
    sha256: Option<String>,
}

fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (
        status,
        Json(serde_json::json!({
            "error": message.to_string()
        })),
    )
}

fn increment_summary(summary: &mut DiffSummary, status: DiffStatus) {
    match status {
        DiffStatus::Added => summary.added += 1,
        DiffStatus::Deleted => summary.deleted += 1,
        DiffStatus::Modified => summary.modified += 1,
        DiffStatus::Unchanged => summary.unchanged += 1,
        DiffStatus::Unverified => summary.unverified += 1,
    }
}

pub async fn diff_project(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(query): Query<DiffQuery>,
) -> Result<Json<WorkspaceDiffReport>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let from_run = sqlx::query(
        "SELECT root_path, truncated, scan_errors \
         FROM workspace_scan_runs WHERE id = ? AND project_id = ?",
    )
    .bind(&query.from)
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let Some(from_run) = from_run else {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Previous scan not found for this project",
        ));
    };

    let to_run = sqlx::query(
        "SELECT root_path, truncated, scan_errors \
         FROM workspace_scan_runs WHERE id = ? AND project_id = ?",
    )
    .bind(&query.to)
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let Some(to_run) = to_run else {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Current scan not found for this project",
        ));
    };

    let from_root: String = from_run
        .try_get("root_path")
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let to_root: String = to_run
        .try_get("root_path")
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    if from_root != to_root {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Cannot compare scans from different project root paths",
        ));
    }

    let from_complete = from_run.try_get::<i64, _>("truncated").unwrap_or(1) == 0
        && from_run.try_get::<i64, _>("scan_errors").unwrap_or(1) == 0;

    let to_complete = to_run.try_get::<i64, _>("truncated").unwrap_or(1) == 0
        && to_run.try_get::<i64, _>("scan_errors").unwrap_or(1) == 0;

    let from_rows =
        sqlx::query("SELECT path, size_bytes, sha256 FROM workspace_files WHERE scan_id = ?")
            .bind(&query.from)
            .fetch_all(&state.agent_db)
            .await
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let to_rows =
        sqlx::query("SELECT path, size_bytes, sha256 FROM workspace_files WHERE scan_id = ?")
            .bind(&query.to)
            .fetch_all(&state.agent_db)
            .await
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut from_files = HashMap::<String, FileSnapshot>::new();
    let mut to_files = HashMap::<String, FileSnapshot>::new();

    for row in from_rows {
        let path: String = row
            .try_get("path")
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let size: i64 = row
            .try_get("size_bytes")
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let sha256: Option<String> = row
            .try_get("sha256")
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        from_files.insert(
            path,
            FileSnapshot {
                size_bytes: size.max(0) as u64,
                sha256,
            },
        );
    }

    for row in to_rows {
        let path: String = row
            .try_get("path")
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let size: i64 = row
            .try_get("size_bytes")
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        let sha256: Option<String> = row
            .try_get("sha256")
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

        to_files.insert(
            path,
            FileSnapshot {
                size_bytes: size.max(0) as u64,
                sha256,
            },
        );
    }

    let paths: BTreeSet<String> = from_files.keys().chain(to_files.keys()).cloned().collect();

    let mut summary = DiffSummary::default();
    let mut changes = Vec::with_capacity(paths.len());

    for path in paths {
        let previous = from_files.get(&path);
        let current = to_files.get(&path);

        let status = match (previous, current) {
            (None, Some(_)) if from_complete => DiffStatus::Added,
            (Some(_), None) if to_complete => DiffStatus::Deleted,
            (None, Some(_)) | (Some(_), None) => DiffStatus::Unverified,

            (Some(previous), Some(current)) => {
                if previous.size_bytes != current.size_bytes {
                    DiffStatus::Modified
                } else {
                    match (&previous.sha256, &current.sha256) {
                        (Some(old_hash), Some(new_hash)) => {
                            if old_hash == new_hash {
                                DiffStatus::Unchanged
                            } else {
                                DiffStatus::Modified
                            }
                        }
                        _ => DiffStatus::Unverified,
                    }
                }
            }

            (None, None) => continue,
        };

        increment_summary(&mut summary, status);

        changes.push(WorkspaceDiffEntry {
            path,
            status,
            previous_size_bytes: previous.map(|file| file.size_bytes),
            current_size_bytes: current.map(|file| file.size_bytes),
            previous_sha256: previous.and_then(|file| file.sha256.clone()),
            current_sha256: current.and_then(|file| file.sha256.clone()),
        });
    }

    Ok(Json(WorkspaceDiffReport {
        project_id,
        from_scan_id: query.from,
        to_scan_id: query.to,
        from_complete,
        to_complete,
        summary,
        changes,
    }))
}
