use crate::patch_engine::{self, PatchProposal};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use std::{collections::HashSet, sync::Arc};
use uuid::Uuid;

use crate::agent_control;
use crate::AppState;

const MAX_PROJECT_FILE_READ_BYTES: u64 = 1024 * 1024;

fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": message.to_string() })))
}

#[derive(Deserialize)]
pub struct ProjectFileReadQuery {
    path: String,
}

fn valid_relative_file_path(path: &str) -> bool {
    use std::path::Component;

    if path.trim().is_empty() || path.contains('\\') || path.as_bytes().get(1) == Some(&b':') {
        return false;
    }

    let candidate = std::path::Path::new(path);
    candidate
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
}

#[derive(Deserialize)]
pub struct CreatePatchProposal {
    path: String,
    proposed_content: String,
}

async fn project_patch_file(
    root: &str,
    relative: &str,
) -> Result<std::path::PathBuf, (StatusCode, Json<Value>)> {
    if !patch_engine::valid_patch_path(relative) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Patch path must be normalized and project-relative",
        ));
    }
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(|_| api_error(StatusCode::CONFLICT, "Project directory is unavailable"))?;
    let file = tokio::fs::canonicalize(root.join(relative))
        .await
        .map_err(|_| api_error(StatusCode::NOT_FOUND, "Patch target file not found"))?;
    if !file.starts_with(&root) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "Patch target resolves outside project root",
        ));
    }
    let resolved_relative = file.strip_prefix(&root).map_err(|_| {
        api_error(
            StatusCode::FORBIDDEN,
            "Patch target resolves outside project root",
        )
    })?;
    if crate::agent_execution::sensitive_project_path(&resolved_relative.to_string_lossy()) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "Patch target resolves to a sensitive credential file",
        ));
    }
    let metadata = tokio::fs::metadata(&file)
        .await
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    if !metadata.is_file() || metadata.len() > patch_engine::MAX_PATCH_BYTES as u64 {
        return Err(api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Patch target must be a regular file no larger than 1 MiB",
        ));
    }
    Ok(file)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchProposalCreateCommand {
    pub id: String,
    pub project_id: String,
    pub path: String,
    pub expected_sha256: String,
    pub proposed_sha256: String,
    pub original_content: String,
    pub proposed_content: String,
    pub unified_diff: String,
}

pub async fn create_patch_proposal_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchProposalCreateCommand,
) -> Result<Value, String> {
    sqlx::query("INSERT INTO project_patch_proposals (id, project_id, path, expected_sha256, proposed_sha256, original_content, proposed_content, unified_diff, status) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'proposed')")
        .bind(&command.id).bind(&command.project_id).bind(&command.path)
        .bind(&command.expected_sha256).bind(&command.proposed_sha256)
        .bind(&command.original_content).bind(&command.proposed_content)
        .bind(&command.unified_diff).execute(&mut *connection).await
        .map_err(|error| format!("Patch proposal insert failed: {error}"))?;
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch.proposed",
        Some(&command.id),
        json!({
            "path":command.path,
            "expected_sha256":command.expected_sha256,
            "proposed_sha256":command.proposed_sha256
        }),
    )
    .await
    .map_err(|error| format!("Patch proposal audit append failed: {error}"))?;
    Ok(json!({
        "id":command.id,
        "project_id":command.project_id,
        "path":command.path,
        "status":"proposed",
        "expected_sha256":command.expected_sha256,
        "proposed_sha256":command.proposed_sha256,
        "unified_diff":command.unified_diff,
        "applied":false,
        "audit_recorded":true
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchProposalApproveCommand {
    pub project_id: String,
    pub patch_id: String,
}

pub async fn approve_patch_proposal_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchProposalApproveCommand,
) -> Result<Value, String> {
    let updated = sqlx::query("UPDATE project_patch_proposals SET status='approved',updated_at=CURRENT_TIMESTAMP WHERE id=? AND project_id=? AND status='proposed'")
        .bind(&command.patch_id).bind(&command.project_id)
        .execute(&mut *connection).await
        .map_err(|error| format!("Patch proposal approval update failed: {error}"))?;
    if updated.rows_affected() != 1 {
        return Err(
            "PATCH_PROPOSAL_CONFLICT: Patch proposal not found or not in proposed state".into(),
        );
    }
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch.approved",
        Some(&command.patch_id),
        json!({}),
    )
    .await
    .map_err(|error| format!("Could not persist patch approval audit event: {error}"))?;
    Ok(json!({
        "id":command.patch_id,
        "status":"approved",
        "applied":false,
        "audit_recorded":true
    }))
}

pub(crate) fn workspace_writer_task(operation: &str) -> crate::task_protocol::TaskEnvelope {
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64;
    crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.workspace".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: operation.into(),
        payload: None,
        payload_ref: None,
        status: crate::task_protocol::TaskStatus::Pending,
        created_at_unix_ms,
        deadline_at_unix_ms: created_at_unix_ms.saturating_add(30_000),
        attempt: 1,
        max_attempts: 3,
        lease_owner: None,
        lease_expires_at_unix_ms: None,
        error: None,
        cancel_requested_at_unix_ms: None,
        acknowledged_at_unix_ms: None,
    }
}

fn workspace_user_writer_task(operation: &str) -> crate::task_protocol::TaskEnvelope {
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64;
    crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.workspace".into(),
        target_id: "sqlite_writer.user".into(),
        task_type: "sqlite_writer".into(),
        operation: operation.into(),
        payload: None,
        payload_ref: None,
        status: crate::task_protocol::TaskStatus::Pending,
        created_at_unix_ms,
        deadline_at_unix_ms: created_at_unix_ms.saturating_add(30_000),
        attempt: 1,
        max_attempts: 3,
        lease_owner: None,
        lease_expires_at_unix_ms: None,
        error: None,
        cancel_requested_at_unix_ms: None,
        acknowledged_at_unix_ms: None,
    }
}

fn workspace_writer_result(
    result: crate::sqlite_writer::WriteResult,
) -> Result<Value, (StatusCode, Json<Value>)> {
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Workspace Writer result is missing",
        )
    })?;
    serde_json::from_str::<Value>(payload)
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))
}

pub async fn create_patch_proposal(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(payload): Json<CreatePatchProposal>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", &payload.path)
        .await?;
    let root: Option<String> = if let Some(pools) = state.postgres.as_ref() {
        sqlx::query_scalar("SELECT root_path FROM agent.projects WHERE id=$1")
            .bind(&project_id).fetch_optional(&pools.agent).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?
    } else {
        let row = sqlx::query("SELECT root_path FROM projects WHERE id = ?")
            .bind(&project_id).fetch_optional(&state.agent_db).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?;
        row.get("root_path")
    };
    let root = root
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "Project directory is not connected"))?;
    let file = project_patch_file(&root, &payload.path).await?;
    let current = tokio::fs::read(&file)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let proposal =
        patch_engine::create_proposal(&payload.path, &current, payload.proposed_content.as_bytes())
            .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    let command = PatchProposalCreateCommand {
        id: Uuid::new_v4().to_string(),
        project_id,
        path: proposal.path,
        expected_sha256: proposal.expected_sha256,
        proposed_sha256: proposal.proposed_sha256,
        original_content: proposal.original_content,
        proposed_content: proposal.proposed_content,
        unified_diff: proposal.unified_diff,
    };
    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools.agent.begin().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        sqlx::query(
            "INSERT INTO agent.project_patch_proposals
             (id,project_id,path,expected_sha256,proposed_sha256,original_content,
              proposed_content,unified_diff,status)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,'proposed')"
        ).bind(&command.id).bind(&command.project_id).bind(&command.path)
         .bind(&command.expected_sha256).bind(&command.proposed_sha256)
         .bind(&command.original_content).bind(&command.proposed_content)
         .bind(&command.unified_diff).execute(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        sqlx::query(
            "INSERT INTO agent.project_patch_events
             (id,proposal_id,project_id,event_type,from_status,to_status,actor)
             VALUES($1,$2,$3,'created',NULL,'proposed','api_client')"
        ).bind(Uuid::new_v4().to_string()).bind(&command.id).bind(&command.project_id)
         .execute(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        crate::postgres_integrity::append_project_audit(
            &mut *tx,&command.project_id,"patch.proposed",Some(&command.id),"local_user",
            json!({"path":command.path,"expected_sha256":command.expected_sha256,
                   "proposed_sha256":command.proposed_sha256}),
            chrono::Utc::now().timestamp()
        ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        tx.commit().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        return Ok(Json(json!({
            "id":command.id,"project_id":command.project_id,"path":command.path,
            "status":"proposed","expected_sha256":command.expected_sha256,
            "proposed_sha256":command.proposed_sha256,"unified_diff":command.unified_diff,
            "applied":false,"audit_recorded":true
        })));
    }
    let task = workspace_writer_task("workspace.patch_proposal.create");
    let ticket = state.agent_writer.submit_patch_proposal_create_task(&task, command)
        .await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let result = ticket.wait().await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    Ok(Json(workspace_writer_result(result)?))
}

pub async fn approve_patch_proposal(
    State(state): State<Arc<AppState>>,
    Path((project_id, patch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let path: Option<String> = if let Some(pools) = state.postgres.as_ref() {
        sqlx::query_scalar(
            "SELECT path FROM agent.project_patch_proposals
             WHERE id=$1 AND project_id=$2 AND status='proposed'"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&pools.agent).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    } else {
        sqlx::query_scalar(
            "SELECT path FROM project_patch_proposals WHERE id=? AND project_id=? AND status='proposed'"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    };
    let path = path.ok_or_else(|| {
        api_error(
            StatusCode::CONFLICT,
            "Patch proposal not found or not in proposed state",
        )
    })?;
    agent_control::require_permission(&state, &project_id, "workspace.write", &path).await?;
    let command = PatchProposalApproveCommand {
        project_id,
        patch_id,
    };
    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools.agent.begin().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let updated = sqlx::query(
            "UPDATE agent.project_patch_proposals SET status='approved',updated_at=now()
             WHERE id=$1 AND project_id=$2 AND status='proposed'"
        ).bind(&patch_id).bind(&project_id).execute(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if updated.rows_affected()!=1 {
            return Err(api_error(StatusCode::CONFLICT,
                "Patch proposal not found or not in proposed state"));
        }
        sqlx::query(
            "INSERT INTO agent.project_patch_events
             (id,proposal_id,project_id,event_type,from_status,to_status,actor)
             VALUES($1,$2,$3,'approved','proposed','approved','local_user')"
        ).bind(Uuid::new_v4().to_string()).bind(&patch_id).bind(&project_id)
         .execute(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        crate::postgres_integrity::append_project_audit(
            &mut *tx,&project_id,"patch.approved",Some(&patch_id),"local_user",json!({}),
            chrono::Utc::now().timestamp()
        ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        tx.commit().await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        return Ok(Json(json!({"id":patch_id,"status":"approved","applied":false,"audit_recorded":true})));
    }
    let task = workspace_writer_task("workspace.patch_proposal.approve");
    let ticket = state.agent_writer.submit_patch_proposal_approve_task(&task, command)
        .await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let result = ticket.wait().await.map_err(|error| {
        if error.contains("PATCH_PROPOSAL_CONFLICT:") {
            api_error(StatusCode::CONFLICT, error)
        } else {
            api_error(StatusCode::INTERNAL_SERVER_ERROR, error)
        }
    })?;
    Ok(Json(workspace_writer_result(result)?))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchProposalRejectCommand {
    pub project_id: String,
    pub patch_id: String,
}

pub async fn reject_patch_proposal_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchProposalRejectCommand,
) -> Result<Value, String> {
    let result = sqlx::query(
        "UPDATE project_patch_proposals SET status='rejected',updated_at=CURRENT_TIMESTAMP
         WHERE id=? AND project_id=? AND status IN ('proposed','approved')",
    )
    .bind(&command.patch_id)
    .bind(&command.project_id)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Patch rejection transaction failed: {error}"))?;
    if result.rows_affected() != 1 {
        return Err(
            "PATCH_PROPOSAL_CONFLICT: Patch proposal not found or cannot be rejected".into(),
        );
    }

    let batch_ids =
        sqlx::query("SELECT batch_id FROM project_patch_batch_items WHERE proposal_id=?")
            .bind(&command.patch_id)
            .fetch_all(&mut *connection)
            .await
            .map_err(|error| format!("Patch rejection transaction failed: {error}"))?;
    let mut rejected_experiences = Vec::<(String, String, String)>::new();
    for row in batch_ids {
        let batch_id: String = row.get("batch_id");
        sqlx::query(
            "UPDATE project_patch_batches SET status='rejected',updated_at=CURRENT_TIMESTAMP
             WHERE id=? AND project_id=? AND status IN ('proposed','approved')",
        )
        .bind(&batch_id)
        .bind(&command.project_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Patch rejection transaction failed: {error}"))?;
        sqlx::query(
            "UPDATE agent_runs
             SET status=CASE
                 WHEN EXISTS(
                     SELECT 1 FROM agent_run_patch_batches l
                     JOIN project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
                     WHERE l.project_id=agent_runs.project_id AND l.run_id=agent_runs.id AND b.status IN ('proposed','approved')
                 ) THEN 'awaiting_approval'
                 WHEN EXISTS(
                     SELECT 1 FROM agent_run_patch_batches l
                     JOIN project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
                     WHERE l.project_id=agent_runs.project_id AND l.run_id=agent_runs.id AND b.status='applied'
                 ) THEN 'awaiting_user_verification'
                 ELSE 'failed'
             END,
             error_text='Patch proposal rejected by user',
             updated_at_unix=CAST(strftime('%s','now') AS INTEGER),
             finished_at_unix=CAST(strftime('%s','now') AS INTEGER)
             WHERE project_id=? AND id IN (
                 SELECT run_id FROM agent_run_patch_batches WHERE project_id=? AND batch_id=?
             ) AND status IN ('awaiting_approval','failed','completed')"
        ).bind(&command.project_id).bind(&command.project_id).bind(&batch_id)
            .execute(&mut *connection).await
            .map_err(|error| format!("Patch rejection transaction failed: {error}"))?;

        let linked_runs = sqlx::query(
            "SELECT l.run_id,b.title
             FROM agent_run_patch_batches l
             JOIN project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
             WHERE l.project_id=? AND l.batch_id=?",
        )
        .bind(&command.project_id)
        .bind(&batch_id)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| format!("Patch rejection transaction failed: {error}"))?;
        let paths = sqlx::query(
            "SELECT p.path FROM project_patch_batch_items i
             JOIN project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=? ORDER BY i.ordinal",
        )
        .bind(&batch_id)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| format!("Patch rejection transaction failed: {error}"))?
        .into_iter()
        .map(|row| row.get::<String, _>("path"))
        .collect::<Vec<_>>();
        for linked in linked_runs {
            let linked_run_id: String = linked.get("run_id");
            let batch_title: String = linked.get("title");
            let experience_id = format!("{linked_run_id}:patch-rejected:{batch_id}");
            let path_summary = paths
                .iter()
                .take(20)
                .map(|value| value.chars().take(160).collect::<String>())
                .collect::<Vec<_>>()
                .join(", ");
            let summary = format!(
                "Patch Batch '{batch_title}' was rejected by the user for files [{path_summary}]. Do not repeat identical file changes; inspect the rejection context and propose materially different content."
            );
            rejected_experiences.push((experience_id, linked_run_id, summary));
        }
    }

    for (experience_id, linked_run_id, summary) in rejected_experiences {
        sqlx::query(
            "INSERT INTO agent_experiences
             (id,project_id,run_id,action_type,outcome,summary,confidence,created_at_unix)
             VALUES(?,?,?,'patch_batch_rejected','rejected',?,0.9,CAST(strftime('%s','now') AS INTEGER))
             ON CONFLICT(id) DO UPDATE SET
                outcome=excluded.outcome,summary=excluded.summary,
                confidence=excluded.confidence,created_at_unix=excluded.created_at_unix"
        ).bind(experience_id).bind(&command.project_id).bind(linked_run_id)
            .bind(summary).execute(&mut *connection).await
            .map_err(|error| format!("Patch rejection transaction failed: {error}"))?;
    }

    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch.rejected",
        Some(&command.patch_id),
        json!({}),
    )
    .await
    .map_err(|error| format!("Could not persist patch rejection audit event: {error}"))?;

    Ok(json!({"id": command.patch_id, "status": "rejected", "audit_recorded": true}))
}

pub async fn reject_patch_proposal(
    State(state): State<Arc<AppState>>,
    Path((project_id, patch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let path: Option<String> = if let Some(pools) = state.postgres.as_ref() {
        sqlx::query_scalar(
            "SELECT path FROM agent.project_patch_proposals
             WHERE id=$1 AND project_id=$2 AND status IN ('proposed','approved')"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&pools.agent).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    } else {
        sqlx::query_scalar(
            "SELECT path FROM project_patch_proposals
             WHERE id=? AND project_id=? AND status IN ('proposed','approved')"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    };
    let path = path.ok_or_else(|| {
        api_error(
            StatusCode::CONFLICT,
            "Patch proposal not found or cannot be rejected",
        )
    })?;
    agent_control::require_permission(&state, &project_id, "workspace.write", &path).await?;
    let command = PatchProposalRejectCommand {
        project_id,
        patch_id,
    };
    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools.agent.begin().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let updated = sqlx::query(
            "UPDATE agent.project_patch_proposals SET status='rejected',updated_at=now()
             WHERE id=$1 AND project_id=$2 AND status IN ('proposed','approved')"
        ).bind(&patch_id).bind(&project_id).execute(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if updated.rows_affected()!=1 {
            return Err(api_error(StatusCode::CONFLICT,
                "Patch proposal not found or cannot be rejected"));
        }
        sqlx::query(
            "UPDATE agent.project_patch_batches b SET status='rejected',updated_at=now()
             WHERE b.project_id=$1 AND b.status IN ('proposed','approved')
               AND EXISTS(SELECT 1 FROM agent.project_patch_batch_items i
                          WHERE i.batch_id=b.id AND i.proposal_id=$2)"
        ).bind(&project_id).bind(&patch_id).execute(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        sqlx::query(
            "INSERT INTO agent.project_patch_events
             (id,proposal_id,project_id,event_type,from_status,to_status,actor)
             VALUES($1,$2,$3,'rejected',NULL,'rejected','local_user')"
        ).bind(Uuid::new_v4().to_string()).bind(&patch_id).bind(&project_id)
         .execute(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        crate::postgres_integrity::append_project_audit(
            &mut *tx,&project_id,"patch.rejected",Some(&patch_id),"local_user",json!({}),
            chrono::Utc::now().timestamp()
        ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        tx.commit().await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        return Ok(Json(json!({"id":patch_id,"status":"rejected","audit_recorded":true})));
    }
    let task = workspace_writer_task("workspace.patch_proposal.reject");
    let ticket = state.agent_writer.submit_patch_proposal_reject_task(&task, command)
        .await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let result = ticket.wait().await.map_err(|error| {
        if error.contains("PATCH_PROPOSAL_CONFLICT:") {
            api_error(StatusCode::CONFLICT, error)
        } else {
            api_error(StatusCode::INTERNAL_SERVER_ERROR, error)
        }
    })?;
    Ok(Json(workspace_writer_result(result)?))
}

async fn atomic_replace(path: &std::path::Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "target has no parent")
    })?;
    let nonce = Uuid::new_v4();
    let temp = parent.join(format!(".crai-patch-{nonce}.tmp"));
    let backup = parent.join(format!(".crai-patch-{nonce}.bak"));
    if let Err(error) = tokio::fs::write(&temp, bytes).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(error);
    }
    if let Ok(metadata) = tokio::fs::metadata(path).await {
        if let Err(error) = tokio::fs::set_permissions(&temp, metadata.permissions()).await {
            let _ = tokio::fs::remove_file(&temp).await;
            return Err(error);
        }
    }
    if let Err(error) = tokio::fs::rename(path, &backup).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(error);
    }
    if let Err(error) = tokio::fs::rename(&temp, path).await {
        let restore = tokio::fs::rename(&backup, path).await;
        let _ = tokio::fs::remove_file(&temp).await;
        if let Err(restore_error) = restore {
            return Err(std::io::Error::new(
                restore_error.kind(),
                format!("replacement failed ({error}); restoring original also failed ({restore_error}); backup remains at {}", backup.display()),
            ));
        }
        return Err(error);
    }
    // Replacement is already committed. A failed cleanup must not report the
    // write as failed because callers would otherwise retry against a changed file.
    let _ = tokio::fs::remove_file(&backup).await;
    Ok(())
}

async fn restore_file_if_hash_matches(
    path: &std::path::Path,
    expected_hash: &str,
    restore_bytes: &[u8],
) -> Result<bool, std::io::Error> {
    let current = tokio::fs::read(path).await?;
    if patch_engine::sha256_hex(&current) != expected_hash {
        return Ok(false);
    }
    atomic_replace(path, restore_bytes).await?;
    Ok(true)
}

async fn acquire_patch_lock(
    state: &AppState,
    project_id: &str,
    patch_id: &str,
    operation: &str,
    expected_status: &str,
) -> Result<bool, (StatusCode, Json<Value>)> {
    if let Some(pools) = state.postgres.as_ref() {
        let result = sqlx::query(
            "INSERT INTO agent.project_patch_locks(proposal_id,project_id,operation)
             SELECT id,project_id,$1 FROM agent.project_patch_proposals
             WHERE id=$2 AND project_id=$3 AND status=$4
             ON CONFLICT(proposal_id) DO NOTHING"
        ).bind(operation).bind(patch_id).bind(project_id).bind(expected_status)
         .execute(&pools.agent).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        return Ok(result.rows_affected()==1);
    }
    let result = state.agent_writer.execute(
        "workspace.acquire_patch_lock",
        vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT OR IGNORE INTO project_patch_locks (proposal_id, project_id, operation)
             SELECT id, project_id, ? FROM project_patch_proposals
             WHERE id = ? AND project_id = ? AND status = ?",
            vec![
                crate::sqlite_writer::SqliteValue::Text(operation.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(patch_id.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(project_id.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(expected_status.to_owned()),
            ],
        )],
    ).await.map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
    Ok(result.rows_affected==1)
}

async fn release_patch_lock(state: &AppState, patch_id: &str) {
    if let Some(pools)=state.postgres.as_ref() {
        let _=sqlx::query("DELETE FROM agent.project_patch_locks WHERE proposal_id=$1")
            .bind(patch_id).execute(&pools.agent).await;
        return;
    }
    let _ = state.agent_writer.execute(
        "workspace.release_patch_lock",
        vec![crate::sqlite_writer::WriteStatement::new(
            "DELETE FROM project_patch_locks WHERE proposal_id = ?",
            vec![crate::sqlite_writer::SqliteValue::Text(patch_id.to_owned())],
        )],
    ).await;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchProposalApplyCommand {
    pub project_id: String,
    pub patch_id: String,
    pub applied_hash: String,
}

pub async fn apply_patch_proposal_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchProposalApplyCommand,
) -> Result<Value, String> {
    let update = sqlx::query(
        "UPDATE project_patch_proposals SET status = 'applied', applied_sha256 = ?, updated_at = CURRENT_TIMESTAMP
         WHERE id = ? AND project_id = ? AND status = 'approved'",
    )
    .bind(&command.applied_hash).bind(&command.patch_id).bind(&command.project_id)
    .execute(&mut *connection).await
    .map_err(|error| format!("Patch apply state update failed: {error}"))?;
    if update.rows_affected() != 1 {
        return Err("PATCH_APPLY_CONFLICT: Patch state changed during apply".into());
    }
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch.applied",
        Some(&command.patch_id),
        json!({"sha256":command.applied_hash}),
    )
    .await
    .map_err(|error| format!("Patch audit recording failed: {error}"))?;
    Ok(json!({
        "id":command.patch_id,
        "status":"applied",
        "sha256":command.applied_hash,
        "audit_recorded":true
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchProposalRollbackCommand {
    pub project_id: String,
    pub patch_id: String,
    pub applied_hash: String,
    pub restored_hash: String,
}

pub async fn rollback_patch_proposal_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchProposalRollbackCommand,
) -> Result<Value, String> {
    let update = sqlx::query(
        "UPDATE project_patch_proposals SET status = 'rolled_back', updated_at = CURRENT_TIMESTAMP
         WHERE id = ? AND project_id = ? AND status = 'applied' AND applied_sha256 = ?",
    )
    .bind(&command.patch_id)
    .bind(&command.project_id)
    .bind(&command.applied_hash)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Patch rollback state update failed: {error}"))?;
    if update.rows_affected() != 1 {
        return Err("PATCH_ROLLBACK_CONFLICT: Patch state changed during rollback".into());
    }
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch.rolled_back",
        Some(&command.patch_id),
        json!({"restored_sha256":command.restored_hash}),
    )
    .await
    .map_err(|error| format!("Patch audit recording failed: {error}"))?;
    Ok(json!({
        "id":command.patch_id,
        "status":"rolled_back",
        "restored_sha256":command.restored_hash,
        "audit_recorded":true
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchBatchApplyRecord {
    pub id: String,
    pub path: String,
    pub expected_hash: String,
    pub proposed_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchBatchApplyCommand {
    pub project_id: String,
    pub batch_id: String,
    pub patches: Vec<PatchBatchApplyRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchBatchRollbackRecord {
    pub id: String,
    pub path: String,
    pub applied_hash: String,
    pub original_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchBatchRollbackCommand {
    pub project_id: String,
    pub batch_id: String,
    pub patches: Vec<PatchBatchRollbackRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchBatchApproveCommand {
    pub project_id: String,
    pub batch_id: String,
}

pub async fn apply_patch_batch_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchBatchApplyCommand,
) -> Result<Value, String> {
    if command.patches.is_empty() || command.patches.len() > 20 {
        return Err("PATCH_BATCH_CONFLICT: Invalid Patch Batch apply file count".into());
    }
    for patch in &command.patches {
        let result = sqlx::query(
            "UPDATE project_patch_proposals
             SET status='applied', applied_sha256=?, updated_at=CURRENT_TIMESTAMP
             WHERE id=? AND project_id=? AND status='approved' AND expected_sha256=?",
        )
        .bind(&patch.proposed_hash)
        .bind(&patch.id)
        .bind(&command.project_id)
        .bind(&patch.expected_hash)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Patch state update failed for {}: {error}", patch.path))?;
        if result.rows_affected() != 1 {
            return Err(format!(
                "PATCH_BATCH_CONFLICT: Patch state changed during batch apply: {}",
                patch.path
            ));
        }
    }
    let batch_update = sqlx::query(
        "UPDATE project_patch_batches SET status='applied', updated_at=CURRENT_TIMESTAMP
         WHERE id=? AND project_id=? AND status='approved'",
    )
    .bind(&command.batch_id)
    .bind(&command.project_id)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Patch batch state update failed: {error}"))?;
    if batch_update.rows_affected() != 1 {
        return Err("PATCH_BATCH_CONFLICT: Patch batch state changed during apply".into());
    }

    sqlx::query(
        "UPDATE agent_runs
         SET status=CASE
             WHEN EXISTS(
                 SELECT 1 FROM agent_run_patch_batches l
                 JOIN project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
                 WHERE l.project_id=agent_runs.project_id AND l.run_id=agent_runs.id AND b.status IN ('proposed','approved')
             ) THEN 'awaiting_approval'
             WHEN EXISTS(
                 SELECT 1 FROM agent_run_patch_batches l
                 JOIN project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
                 WHERE l.project_id=agent_runs.project_id AND l.run_id=agent_runs.id AND b.status='applied'
             ) THEN 'awaiting_user_verification'
             ELSE 'failed'
         END,
         updated_at_unix=CAST(strftime('%s','now') AS INTEGER),
         finished_at_unix=CAST(strftime('%s','now') AS INTEGER)
         WHERE project_id=? AND id IN (
             SELECT run_id FROM agent_run_patch_batches WHERE project_id=? AND batch_id=?
         ) AND status IN ('awaiting_approval','failed','completed')",
    )
    .bind(&command.project_id).bind(&command.project_id).bind(&command.batch_id)
    .execute(&mut *connection).await
    .map_err(|error| format!("Linked Agent Run update failed: {error}"))?;

    let acceptance_table_exists = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='acceptance_test_links')",
    )
    .fetch_one(&mut *connection).await
    .map_err(|error| format!("Acceptance evidence schema check failed: {error}"))?;
    if acceptance_table_exists == 1 {
        sqlx::query(
            "UPDATE acceptance_test_links
             SET status='stale',updated_at_unix=CAST(strftime('%s','now') AS INTEGER)
             WHERE project_id=? AND task_id=(
                 SELECT task_id FROM project_patch_batches WHERE id=? AND project_id=?
             ) AND status='passed'",
        )
        .bind(&command.project_id)
        .bind(&command.batch_id)
        .bind(&command.project_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Acceptance evidence invalidation failed: {error}"))?;
    }
    let paths: Vec<&str> = command
        .patches
        .iter()
        .map(|patch| patch.path.as_str())
        .collect();
    crate::semantic_repair_lineage::record_in_transaction(
        connection,
        &command.project_id,
        None,
        &command.batch_id,
        "applied",
        "Patch Batch applied and every file passed independent post-write hash verification",
        json!({"file_count":command.patches.len(),"paths":paths}),
    )
    .await
    .map_err(|error| format!("Repair lineage apply recording failed: {error}"))?;
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch_batch.applied",
        Some(&command.batch_id),
        json!({"file_count":command.patches.len(),"paths":paths}),
    )
    .await
    .map_err(|error| format!("Patch batch audit recording failed: {error}"))?;
    Ok(
        json!({"batch_id":command.batch_id,"status":"applied","file_count":command.patches.len(),"audit_recorded":true}),
    )
}

pub async fn rollback_patch_batch_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchBatchRollbackCommand,
) -> Result<Value, String> {
    if command.patches.is_empty() || command.patches.len() > 20 {
        return Err("PATCH_BATCH_CONFLICT: Invalid Patch Batch rollback file count".into());
    }
    for patch in &command.patches {
        let result = sqlx::query(
            "UPDATE project_patch_proposals SET status='rolled_back',updated_at=CURRENT_TIMESTAMP
             WHERE id=? AND project_id=? AND status='applied' AND applied_sha256=?",
        )
        .bind(&patch.id)
        .bind(&command.project_id)
        .bind(&patch.applied_hash)
        .execute(&mut *connection)
        .await
        .map_err(|error| {
            format!(
                "Patch rollback state update failed for {}: {error}",
                patch.path
            )
        })?;
        if result.rows_affected() != 1 {
            return Err(format!(
                "PATCH_BATCH_CONFLICT: Patch state changed during rollback: {}",
                patch.path
            ));
        }
    }
    let files_json = json!(command
        .patches
        .iter()
        .map(|patch| { json!({"path":patch.path,"restored_sha256":patch.original_hash}) })
        .collect::<Vec<_>>())
    .to_string();
    sqlx::query(
        "INSERT INTO project_patch_batch_rollbacks(batch_id,project_id,status,files_json)
         VALUES(?,?,'rolled_back',?)",
    )
    .bind(&command.batch_id)
    .bind(&command.project_id)
    .bind(files_json)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Patch batch rollback manifest insert failed: {error}"))?;
    let paths: Vec<&str> = command
        .patches
        .iter()
        .map(|patch| patch.path.as_str())
        .collect();
    crate::semantic_repair_lineage::record_in_transaction(
        connection,
        &command.project_id,
        None,
        &command.batch_id,
        "rolled_back",
        "Applied Patch Batch was rolled back after hash-checked restoration",
        json!({"file_count":command.patches.len(),"paths":paths}),
    )
    .await
    .map_err(|error| format!("Repair lineage rollback recording failed: {error}"))?;
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch_batch.rolled_back",
        Some(&command.batch_id),
        json!({"file_count":command.patches.len(),"paths":paths}),
    )
    .await
    .map_err(|error| format!("Patch batch rollback audit recording failed: {error}"))?;
    #[cfg(test)]
    {
        let should_fail = {
            let mut fault = PATCH_ROLLBACK_AUDIT_FAILURE
                .lock()
                .expect("rollback audit fault mutex poisoned");
            if fault.as_deref() == Some(command.batch_id.as_str()) {
                *fault = None;
                true
            } else {
                false
            }
        };
        if should_fail {
            return Err("Injected rollback audit persistence failure".into());
        }
    }
    Ok(
        json!({"batch_id":command.batch_id,"status":"rolled_back","file_count":command.patches.len(),"audit_recorded":true,"idempotent_replay":false}),
    )
}

pub async fn approve_patch_batch_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchBatchApproveCommand,
) -> Result<Value, String> {
    let row = sqlx::query(
        "SELECT status, file_count FROM project_patch_batches WHERE id = ? AND project_id = ?",
    )
    .bind(&command.batch_id)
    .bind(&command.project_id)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| format!("Patch batch lookup failed: {error}"))?
    .ok_or_else(|| "PATCH_BATCH_NOT_FOUND: Patch batch not found".to_owned())?;
    let status: String = row
        .try_get("status")
        .map_err(|error| format!("Patch batch status read failed: {error}"))?;
    let expected_count: i64 = row
        .try_get("file_count")
        .map_err(|error| format!("Patch batch file count read failed: {error}"))?;
    if status != "proposed" {
        return Err("PATCH_BATCH_CONFLICT: Only proposed batches can be approved".into());
    }

    let result = sqlx::query(
        "UPDATE project_patch_proposals SET status = 'approved', updated_at = CURRENT_TIMESTAMP
         WHERE id IN (
             SELECT proposal_id FROM project_patch_batch_items WHERE batch_id = ?
         ) AND status = 'proposed'",
    )
    .bind(&command.batch_id)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Patch proposal approval failed: {error}"))?;
    if result.rows_affected() as i64 != expected_count {
        return Err(
            "PATCH_BATCH_CONFLICT: Batch contains a missing or non-proposed file patch".into(),
        );
    }

    let batch_update = sqlx::query(
        "UPDATE project_patch_batches SET status = 'approved', updated_at = CURRENT_TIMESTAMP
         WHERE id = ? AND project_id = ? AND status = 'proposed'",
    )
    .bind(&command.batch_id)
    .bind(&command.project_id)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Patch batch approval state update failed: {error}"))?;
    if batch_update.rows_affected() != 1 {
        return Err(
            "PATCH_BATCH_CONFLICT: Patch batch changed before approval could be committed".into(),
        );
    }

    crate::semantic_repair_lineage::record_in_transaction(
        connection,
        &command.project_id,
        None,
        &command.batch_id,
        "approved",
        "Patch Batch explicitly approved for supervised application",
        json!({"file_count":expected_count}),
    )
    .await
    .map_err(|error| format!("Repair lineage approval recording failed: {error}"))?;
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch_batch.approved",
        Some(&command.batch_id),
        json!({"file_count":expected_count}),
    )
    .await
    .map_err(|error| format!("Patch batch approval audit recording failed: {error}"))?;

    Ok(json!({
        "batch_id":command.batch_id,
        "status":"approved",
        "file_count":expected_count,
        "applied":false,
        "audit_recorded":true
    }))
}

async fn release_patch_lock(state: &AppState, patch_id: &str) {
    let _ = state
        .agent_writer
        .execute(
            "workspace.release_patch_lock",
            vec![crate::sqlite_writer::WriteStatement::new(
                "DELETE FROM project_patch_locks WHERE proposal_id = ?",
                vec![crate::sqlite_writer::SqliteValue::Text(patch_id.to_owned())],
            )],
        )
        .await;
}

pub async fn apply_patch_proposal(
    State(state): State<Arc<AppState>>,
    Path((project_id, patch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let row=if let Some(pools)=state.postgres.as_ref() {
        sqlx::query(
            "SELECT p.path,p.expected_sha256,p.proposed_sha256,p.original_content,p.proposed_content,
                    p.status,pr.root_path
             FROM agent.project_patch_proposals p JOIN agent.projects pr ON pr.id=p.project_id
             WHERE p.id=$1 AND p.project_id=$2"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&pools.agent).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
    } else {
        sqlx::query(
            "SELECT p.path,p.expected_sha256,p.proposed_sha256,p.original_content,p.proposed_content,
                    p.status,pr.root_path
             FROM project_patch_proposals p JOIN projects pr ON pr.id=p.project_id
             WHERE p.id=? AND p.project_id=?"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&state.agent_db).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
    }.ok_or_else(||api_error(StatusCode::NOT_FOUND,"Patch proposal not found"))?;

    let status: String = row.get("status");
    if status != "approved" {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Patch must be explicitly approved before apply",
        ));
    }
    let root: Option<String> = row.get("root_path");
    let root =
        root.ok_or_else(|| api_error(StatusCode::CONFLICT, "Project directory is not connected"))?;
    let path: String = row.get("path");
    agent_control::require_permission(&state, &project_id, "workspace.write", &path).await?;
    let file = project_patch_file(&root, &path).await?;
    if !acquire_patch_lock(&state, &project_id, &patch_id, "apply", "approved").await? {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Patch is already being processed or is no longer approved",
        ));
    }
    let current = match tokio::fs::read(&file).await {
        Ok(current) => current,
        Err(error) => {
            release_patch_lock(&state, &patch_id).await;
            return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, error));
        }
    };
    let expected_sha256: String = row.get("expected_sha256");
    let proposed_sha256: String = row.get("proposed_sha256");
    let original_content: String = row.get("original_content");
    let proposed_content: String = row.get("proposed_content");
    let proposal = PatchProposal {
        path,
        expected_sha256,
        proposed_sha256: proposed_sha256.clone(),
        original_content: original_content.clone(),
        proposed_content: proposed_content.clone(),
        unified_diff: String::new(),
    };
    let bytes = match patch_engine::approved_patch_bytes(&proposal, &current, true) {
        Ok(bytes) => bytes,
        Err(error) => {
            release_patch_lock(&state, &patch_id).await;
            return Err(api_error(StatusCode::CONFLICT, error));
        }
    };
    let actual_hash = patch_engine::sha256_hex(&bytes);
    if actual_hash != proposed_sha256 {
        release_patch_lock(&state, &patch_id).await;
        return Err(api_error(
            StatusCode::CONFLICT,
            "Stored proposal hash does not match proposed content",
        ));
    }
    if let Err(error) = atomic_replace(&file, &bytes).await {
        release_patch_lock(&state, &patch_id).await;
        return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, error));
    }
    let transaction_result:Result<(),String>=if let Some(pools)=state.postgres.as_ref() {
        async {
            let mut tx=pools.agent.begin().await.map_err(|e|e.to_string())?;
            let updated=sqlx::query(
                "UPDATE agent.project_patch_proposals SET status='applied',applied_sha256=$1,updated_at=now()
                 WHERE id=$2 AND project_id=$3 AND status='approved'"
            ).bind(&actual_hash).bind(&patch_id).bind(&project_id)
             .execute(&mut *tx).await.map_err(|e|e.to_string())?;
            if updated.rows_affected()!=1 {
                return Err("PATCH_APPLY_CONFLICT: Patch state changed during apply".into());
            }
            crate::postgres_integrity::append_project_audit(
                &mut *tx,&project_id,"patch.applied",Some(&patch_id),"local_user",
                json!({"sha256":actual_hash}),chrono::Utc::now().timestamp()
            ).await.map_err(|e|e.to_string())?;
            tx.commit().await.map_err(|e|e.to_string())?;
            Ok(())
        }.await
    } else {
        async {
            let command=PatchProposalApplyCommand {
                project_id:project_id.clone(),patch_id:patch_id.clone(),applied_hash:actual_hash.clone()
            };
            let task=workspace_writer_task("workspace.patch_proposal.apply");
            let ticket=state.agent_writer.submit_patch_proposal_apply_task(&task,command).await?;
            ticket.wait().await?;
            Ok(())
        }.await
    };
    if let Err(error) = transaction_result {
        let restored =
            restore_file_if_hash_matches(&file, &actual_hash, original_content.as_bytes())
                .await
                .unwrap_or(false);
        let message = if restored {
            format!(
                "Patch state or audit commit failed; original file content was restored: {error}"
            )
        } else {
            format!("Patch state or audit commit failed and automatic restore was refused: {error}")
        };
        release_patch_lock(&state, &patch_id).await;
        return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, message));
    }
    release_patch_lock(&state, &patch_id).await;
    Ok(Json(
        json!({"id": patch_id, "status": "applied", "sha256": actual_hash, "audit_recorded":true}),
    ))
}

pub async fn rollback_patch_proposal(
    State(state): State<Arc<AppState>>,
    Path((project_id, patch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let row = sqlx::query("SELECT p.path, p.expected_sha256, p.proposed_sha256, p.applied_sha256, p.original_content, p.proposed_content, p.status, pr.root_path FROM project_patch_proposals p JOIN projects pr ON pr.id = p.project_id WHERE p.id = ? AND p.project_id = ?")
        .bind(&patch_id).bind(&project_id).fetch_optional(&state.agent_db).await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Patch proposal not found"))?;
    let status: String = row.get("status");
    if status != "applied" {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Only applied patches can be rolled back",
        ));
    }
    let root: Option<String> = row.get("root_path");
    let root =
        root.ok_or_else(|| api_error(StatusCode::CONFLICT, "Project directory is not connected"))?;
    let path: String = row.get("path");
    agent_control::require_permission(&state, &project_id, "workspace.write", &path).await?;
    let file = project_patch_file(&root, &path).await?;
    if !acquire_patch_lock(&state, &project_id, &patch_id, "rollback", "applied").await? {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Patch is already being processed or is no longer applied",
        ));
    }
    let current = match tokio::fs::read(&file).await {
        Ok(current) => current,
        Err(error) => {
            release_patch_lock(&state, &patch_id).await;
            return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, error));
        }
    };
    let applied_hash: Option<String> = row.get("applied_sha256");
    if applied_hash.as_deref() != Some(patch_engine::sha256_hex(&current).as_str()) {
        release_patch_lock(&state, &patch_id).await;
        return Err(api_error(
            StatusCode::CONFLICT,
            "File changed after patch apply; rollback refused",
        ));
    }
    let original: String = row.get("original_content");
    let proposed: String = row.get("proposed_content");
    let expected_hash: String = row.get("expected_sha256");
    let proposed_hash: String = row.get("proposed_sha256");
    if patch_engine::sha256_hex(original.as_bytes()) != expected_hash
        || patch_engine::sha256_hex(proposed.as_bytes()) != proposed_hash
        || applied_hash.as_deref() != Some(proposed_hash.as_str())
    {
        release_patch_lock(&state, &patch_id).await;
        return Err(api_error(
            StatusCode::CONFLICT,
            "Stored patch content hash mismatch; rollback refused",
        ));
    }
    let restored_hash = patch_engine::sha256_hex(original.as_bytes());
    if let Err(error) = atomic_replace(&file, original.as_bytes()).await {
        release_patch_lock(&state, &patch_id).await;
        return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, error));
    }
    let transaction_result: Result<(), String> = async {
        let command = PatchProposalRollbackCommand {
            project_id: project_id.clone(),
            patch_id: patch_id.clone(),
            applied_hash: applied_hash.clone().unwrap_or_default(),
            restored_hash: restored_hash.clone(),
        };
        let task = workspace_writer_task("workspace.patch_proposal.rollback");
        let ticket = state
            .agent_writer
            .submit_patch_proposal_rollback_task(&task, command)
            .await?;
        ticket.wait().await?;
        Ok(())
    }
    .await;
    if let Err(error) = transaction_result {
        let restored = restore_file_if_hash_matches(&file, &restored_hash, proposed.as_bytes())
            .await
            .unwrap_or(false);
        let message = if restored {
            format!("Patch state or audit commit failed; proposed content was restored: {error}")
        } else {
            format!("Patch state or audit commit failed and automatic restore was refused: {error}")
        };
        release_patch_lock(&state, &patch_id).await;
        return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, message));
    }
    release_patch_lock(&state, &patch_id).await;
    Ok(Json(
        json!({"id": patch_id, "status": "rolled_back", "restored_sha256": restored_hash, "audit_recorded":true}),
    ))
}

pub async fn read_project_file(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(query): Query<ProjectFileReadQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", &query.path).await?;
    if !valid_relative_file_path(&query.path) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "path must be a normalized project-relative file path",
        ));
    }

    let row = sqlx::query("SELECT root_path FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_optional(&state.agent_db)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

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

    let canonical_root = tokio::fs::canonicalize(&root_path)
        .await
        .map_err(|_| api_error(StatusCode::CONFLICT, "Project directory is unavailable"))?;
    let candidate = canonical_root.join(&query.path);
    let canonical_file = tokio::fs::canonicalize(&candidate)
        .await
        .map_err(|_| api_error(StatusCode::NOT_FOUND, "Project file not found"))?;

    if !canonical_file.starts_with(&canonical_root) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "Project file path resolves outside the connected project",
        ));
    }

    let metadata = tokio::fs::metadata(&canonical_file)
        .await
        .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
    if !metadata.is_file() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Requested path is not a file",
        ));
    }
    if metadata.len() > MAX_PROJECT_FILE_READ_BYTES {
        return Err(api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Project file exceeds the 1 MiB read limit",
        ));
    }

    let bytes = tokio::fs::read(&canonical_file)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if bytes.len() as u64 > MAX_PROJECT_FILE_READ_BYTES {
        return Err(api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Project file grew beyond the 1 MiB read limit",
        ));
    }
    let content = String::from_utf8(bytes).map_err(|_| {
        api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Project file is not valid UTF-8 text",
        )
    })?;

    Ok(Json(json!({
        "project_id": project_id,
        "path": query.path,
        "size_bytes": metadata.len(),
        "content": content,
        "read_only": true
    })))
}

#[derive(Deserialize)]
pub struct CreateProject {
    pub name: String,
    pub description: Option<String>,
    pub root_path: String,
}

#[derive(Deserialize)]
pub struct UpdateProject {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Deserialize)]
pub struct SaveConversation {
    pub id: Option<String>,
    pub project_id: Option<String>,
    pub title: String,
    pub is_archived: Option<bool>,
    pub messages: Vec<SaveMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveMessage {
    pub id: Option<String>,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub evidence_envelope: Option<Value>,
}

fn project_conversation_is_archived(project_id: Option<&str>, requested: Option<bool>) -> bool {
    requested.unwrap_or(false) || project_id.is_some()
}

const RESTORE_ARCHIVE_SQL: &str = "UPDATE conversations
     SET is_archived = 0, updated_at = CURRENT_TIMESTAMP
     WHERE id = ? AND is_archived = 1 AND project_id IS NULL";

fn valid_task_title(title: &str) -> bool {
    let character_count = title.trim().chars().count();
    (1..=200).contains(&character_count)
}

#[derive(Deserialize)]
pub struct CreateProjectTask {
    title: String,
    details: Option<Value>,
}

#[derive(Deserialize)]
pub struct UpdateProjectTask {
    status: String,
    verification_evidence: Option<String>,
}

struct BatchApplyPreflight<'a> {
    current: &'a [u8],
    expected_hash: &'a str,
    original: &'a str,
    proposed: &'a str,
    proposed_hash: &'a str,
}

fn batch_apply_preflight_matches(item: &BatchApplyPreflight<'_>) -> bool {
    patch_engine::sha256_hex(item.current) == item.expected_hash
        && patch_engine::sha256_hex(item.original.as_bytes()) == item.expected_hash
        && patch_engine::sha256_hex(item.proposed.as_bytes()) == item.proposed_hash
}

fn batch_apply_preflight_all_match(items: &[BatchApplyPreflight<'_>]) -> bool {
    !items.is_empty() && items.iter().all(batch_apply_preflight_matches)
}

fn batch_rollback_preflight_state(
    current: &[u8],
    applied_hash: &str,
    original: &str,
    expected_hash: &str,
    proposed: &str,
    proposed_hash: &str,
) -> Option<bool> {
    let original_hash = patch_engine::sha256_hex(original.as_bytes());
    if original_hash != expected_hash
        || patch_engine::sha256_hex(proposed.as_bytes()) != proposed_hash
        || proposed_hash != applied_hash
    {
        return None;
    }

    let current_hash = patch_engine::sha256_hex(current);
    if current_hash == original_hash {
        Some(true)
    } else if current_hash == applied_hash {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
async fn insert_patch_lock(
    agent_db: &sqlx::SqlitePool,
    project_id: &str,
    patch_id: &str,
    operation: &str,
    expected_status: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("INSERT OR IGNORE INTO project_patch_locks (proposal_id, project_id, operation) SELECT id, project_id, ? FROM project_patch_proposals WHERE id = ? AND project_id = ? AND status = ?")
        .bind(operation)
        .bind(patch_id)
        .bind(project_id)
        .bind(expected_status)
        .execute(agent_db)
        .await?;
    Ok(result.rows_affected() == 1)
}

pub(crate) const TASK_STATUSES: &[&str] = &[
    "planned",
    "in_progress",
    "blocked",
    "failed",
    "implemented",
    "awaiting_user_verification",
    "verified",
    "completed",
    "cancelled",
];

pub(crate) fn valid_task_status(status: &str) -> bool {
    TASK_STATUSES.contains(&status)
}

pub(crate) fn allowed_task_transitions(current: &str) -> &'static [&'static str] {
    match current {
        "planned" => &["in_progress", "blocked", "cancelled"],
        "in_progress" => &["blocked", "failed", "implemented", "cancelled"],
        "blocked" => &["in_progress", "cancelled"],
        "failed" => &["in_progress", "cancelled"],
        "implemented" => &["awaiting_user_verification", "in_progress", "blocked"],
        "awaiting_user_verification" => &["verified", "implemented", "blocked"],
        "verified" => &["completed", "implemented"],
        "completed" | "cancelled" => &[],
        _ => &[],
    }
}

fn valid_task_transition(current: &str, next: &str) -> bool {
    current == next || allowed_task_transitions(current).contains(&next)
}

fn valid_verification_evidence(evidence: &str) -> bool {
    let length = evidence.trim().chars().count();
    (1..=16_384).contains(&length)
}

pub async fn list_project_tasks(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let items: Vec<Value> = if let Some(pools) = state.postgres.as_ref() {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.projects WHERE id=$1)")
            .bind(&project_id).fetch_one(&pools.agent).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if !exists { return Err(api_error(StatusCode::NOT_FOUND, "Project not found")); }
        let rows = sqlx::query(
            "SELECT id,title,status,details_json,created_at,updated_at
             FROM agent.project_tasks WHERE project_id=$1 ORDER BY updated_at DESC,id"
        ).bind(&project_id).fetch_all(&pools.agent).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        rows.into_iter().map(|row| {
            let status:String=row.get("status");
            json!({"id":row.get::<String,_>("id"),"title":row.get::<String,_>("title"),
                "status":status,"allowed_transitions":allowed_task_transitions(&status),
                "details":row.get::<Option<Value>,_>("details_json"),
                "created_at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at").to_rfc3339(),
                "updated_at":row.get::<chrono::DateTime<chrono::Utc>,_>("updated_at").to_rfc3339()})
        }).collect()
    } else {
        let exists = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE id = ?")
            .bind(&project_id).fetch_one(&state.agent_db).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if exists == 0 { return Err(api_error(StatusCode::NOT_FOUND, "Project not found")); }
        let rows = sqlx::query(
            "SELECT id,title,status,details_json,created_at,updated_at
             FROM project_tasks WHERE project_id=? ORDER BY updated_at DESC,id"
        ).bind(&project_id).fetch_all(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        rows.into_iter().map(|row| {
            let details:Option<String>=row.get("details_json"); let status:String=row.get("status");
            json!({"id":row.get::<String,_>("id"),"title":row.get::<String,_>("title"),
                "status":status,"allowed_transitions":allowed_task_transitions(&status),
                "details":details.and_then(|raw|serde_json::from_str::<Value>(&raw).ok()),
                "created_at":row.get::<String,_>("created_at"),"updated_at":row.get::<String,_>("updated_at")})
        }).collect()
    };

    Ok(Json(json!({ "project_id": project_id, "items": items })))
}

pub async fn create_project_task(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(payload): Json<CreateProjectTask>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let title = payload.title.trim();
    if !valid_task_title(title) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Task title must contain 1 to 200 characters",
        ));
    }
    if payload
        .details
        .as_ref()
        .is_some_and(|details| details.to_string().len() > 64 * 1024)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Task details must be 64 KiB or smaller",
        ));
    }
    let id = Uuid::new_v4().to_string();
    let details_json = payload.details.as_ref().map(|value| value.to_string());
    if let Some(pools) = state.postgres.as_ref() {
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.projects WHERE id=$1)")
            .bind(&project_id).fetch_one(&pools.agent).await
            .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        if !exists { return Err(api_error(StatusCode::NOT_FOUND,"Project not found")); }
        sqlx::query("INSERT INTO agent.project_tasks(id,project_id,title,status,details_json) VALUES($1,$2,$3,'planned',$4)")
            .bind(&id).bind(&project_id).bind(title)
            .bind(payload.details.clone())
            .execute(&pools.agent).await
            .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        return Ok(Json(json!({"id":id,"project_id":project_id,"title":title,
            "status":"planned","details":payload.details})));
    }
    let exists = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE id = ?")
        .bind(&project_id).fetch_one(&state.agent_db).await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if exists == 0 { return Err(api_error(StatusCode::NOT_FOUND, "Project not found")); }
    state
        .agent_writer
        .execute(
            "workspace.create_project_task",
            vec![crate::sqlite_writer::WriteStatement::new(
                "INSERT INTO project_tasks (id,project_id,title,status,details_json) VALUES (?,?,?,'planned',?)",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(title.to_owned()),
                    details_json
                        .map(crate::sqlite_writer::SqliteValue::Text)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                ],
            ).expect_rows_affected(1)],
        )
        .await
        .map_err(|error| api_error(StatusCode::SERVICE_UNAVAILABLE, error))?;

    Ok(Json(json!({
        "id": id,
        "project_id": project_id,
        "title": title,
        "status": "planned",
        "details": payload.details
    })))
}

pub async fn create_project(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<CreateProject>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_control_auth(&headers)?;
    let name = payload.name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Project name must contain 1 to 200 characters",
        ));
    }
    if payload
        .description
        .as_deref()
        .is_some_and(|description| description.len() > 4096)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Project description must be 4 KiB or smaller",
        ));
    }
    let requested_root = payload.root_path.trim();
    if requested_root.is_empty() || requested_root.len() > 4096 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Project root path must be a non-empty path of at most 4096 bytes",
        ));
    }
    let canonical_root = tokio::fs::canonicalize(requested_root)
        .await
        .map_err(|error| {
            api_error(
                StatusCode::BAD_REQUEST,
                format!("Project root path is unavailable: {error}"),
            )
        })?;
    if !canonical_root.is_dir() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Project root path must identify an existing directory",
        ));
    }
    let root_path = canonical_root.to_string_lossy().into_owned();

    let id = Uuid::new_v4().to_string();
    let conversation_id = Uuid::new_v4().to_string();
    let (created_at, updated_at, creation_warnings) =
        if let Some(pools) = state.postgres.as_ref() {
            let mut tx = pools.agent.begin().await
                .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            let duplicate: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM agent.projects WHERE root_path=$1)"
            ).bind(&root_path).fetch_one(&mut *tx).await
                .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            if duplicate {
                return Err(api_error(StatusCode::CONFLICT,
                    "This directory is already registered to a project"));
            }
            let row = sqlx::query(
                "INSERT INTO agent.projects(id,name,description,root_path)
                 VALUES($1,$2,$3,$4)
                 RETURNING created_at::text AS created_at, updated_at::text AS updated_at"
            ).bind(&id).bind(name).bind(payload.description.as_deref())
             .bind(&root_path).fetch_one(&mut *tx).await
             .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            let created_at: String = row.get("created_at");
            let updated_at: String = row.get("updated_at");
            let archive_title = format!("{} 프로젝트", name);
            if postgres_user_writes_enabled() {
                crate::postgres::pg_enqueue_domain_outbox(
                    &mut tx,
                    &Uuid::new_v4().to_string(),
                    "agent",
                    "project",
                    &id,
                    "workspace.project.archive_upsert",
                    &json!({"project_id":id,"conversation_id":conversation_id,"title":archive_title}),
                    &format!("workspace.project.created:{id}"),
                    1,
                ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            }
            tx.commit().await
                .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            (created_at, updated_at, Vec::<String>::new())
        } else {
            let duplicate =
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE root_path = ?")
                    .bind(&root_path)
                    .fetch_one(&state.agent_db)
                    .await
                    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            if duplicate > 0 {
                return Err(api_error(StatusCode::CONFLICT,
                    "This directory is already registered to a project"));
            }
            let project_write = state.agent_writer.execute(
                "workspace.create_project",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "INSERT INTO projects (id, name, description, root_path) VALUES (?, ?, ?, ?)",
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(name.to_owned()),
                        payload.description.clone()
                            .map(crate::sqlite_writer::SqliteValue::Text)
                            .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                        crate::sqlite_writer::SqliteValue::Text(root_path.clone()),
                    ],
                )],
            ).await;
            let mut warnings = Vec::new();
            if let Err(write_error) = project_write {
                match sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE id = ?")
                    .bind(&id).fetch_one(&state.agent_db).await {
                    Ok(1) => warnings.push(format!(
                        "Agent DB writer reported an error, but the project row was verified: {write_error}"
                    )),
                    Ok(_) => return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Project creation failed and no committed project row was found: {write_error}"))),
                    Err(verify_error) => return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Project creation outcome could not be verified: {write_error}; verification: {verify_error}"))),
                }
            }
            let timestamps = sqlx::query("SELECT created_at, updated_at FROM projects WHERE id = ?")
                .bind(&id).fetch_one(&state.agent_db).await
                .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            (timestamps.get("created_at"), timestamps.get("updated_at"), warnings)
        };

    // Every project owns one persistent archive conversation from creation.
    let archive_title = format!("{} 프로젝트", name);
    let postgres_user_enabled = postgres_user_writes_enabled();
    let archive_result: Result<(), String> = if postgres_user_enabled {
        match state.postgres.as_ref() {
            Some(pools) => sqlx::query(
                "INSERT INTO user_domain.conversations(id,project_id,title,is_archived) VALUES($1,$2,$3,TRUE)",
            ).bind(&conversation_id).bind(&id).bind(&archive_title)
             .execute(&pools.user).await.map(|_| ()).map_err(|error| error.to_string()),
            None => Err("PostgreSQL User pool is unavailable".into()),
        }
    } else {
        state.user_writer.execute(
            "workspace.create_project_archive_conversation",
            vec![crate::sqlite_writer::WriteStatement::new(
                "INSERT INTO conversations (id, project_id, title, is_archived) VALUES (?, ?, ?, 1)",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(archive_title),
                ],
            )],
        ).await.map(|_| ()).map_err(|error| error.to_string())
    };

    if postgres_user_enabled && archive_result.is_err() {
        return Ok(Json(json!({
            "id": id,
            "name": name,
            "description": payload.description,
            "root_path": root_path,
            "created_at": created_at,
            "updated_at": updated_at,
            "conversation_id": conversation_id,
            "archive_sync": "pending"
        })));
    }

    if let Err(archive_error) = archive_result {
        // Compensate in the same authoritative User store, then remove the
        // Agent project only after proving that no owned conversation remains.
        let cleanup_result: Result<(), String> = if postgres_user_enabled {
            match state.postgres.as_ref() {
                Some(pools) => sqlx::query(
                    "DELETE FROM user_domain.conversations WHERE id=$1 AND project_id=$2",
                ).bind(&conversation_id).bind(&id).execute(&pools.user).await
                 .map(|_| ()).map_err(|error| error.to_string()),
                None => Err("PostgreSQL User pool is unavailable".into()),
            }
        } else {
            state.user_writer.execute(
                "workspace.compensate_project_archive_conversation",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "DELETE FROM conversations WHERE id = ? AND project_id = ?",
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(id.clone()),
                    ],
                )],
            ).await.map(|_| ()).map_err(|error| error.to_string())
        };
        let remaining: Result<i64, String> = if postgres_user_enabled {
            match state.postgres.as_ref() {
                Some(pools) => sqlx::query_scalar(
                    "SELECT COUNT(*)::BIGINT FROM user_domain.conversations WHERE id=$1 AND project_id=$2",
                ).bind(&conversation_id).bind(&id).fetch_one(&pools.user).await
                 .map_err(|error| error.to_string()),
                None => Err("PostgreSQL User pool is unavailable".into()),
            }
        } else {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM conversations WHERE id = ? AND project_id = ?",
            ).bind(&conversation_id).bind(&id).fetch_one(&state.user_db).await
             .map_err(|error| error.to_string())
        };

        match remaining {
            Ok(0) => {}
            Ok(count) => {
                let cleanup_detail = cleanup_result.err()
                    .map(|error| format!("; cleanup error: {error}"))
                    .unwrap_or_default();
                return Err(api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Project archive initialization failed and {count} archive row(s) remain. The project was retained to preserve ownership: {archive_error}{cleanup_detail}"),
                ));
            }
            Err(verify_error) => {
                return Err(api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Project archive initialization failed and archive cleanup could not be verified. The project was retained to preserve ownership: {archive_error}; verification: {verify_error}"),
                ));
            }
        }

        let rollback_result: Result<(), String> = if let Some(pools) = state.postgres.as_ref() {
            sqlx::query("DELETE FROM agent.projects WHERE id=$1")
                .bind(&id).execute(&pools.agent).await
                .map(|_| ()).map_err(|error| error.to_string())
        } else {
            state.agent_writer.execute(
                "workspace.compensate_project_creation",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "DELETE FROM projects WHERE id = ?",
                    vec![crate::sqlite_writer::SqliteValue::Text(id.clone())],
                ).expect_rows_affected(1)],
            ).await.map(|_| ()).map_err(|error| error.to_string())
        };
        return match rollback_result {
            Ok(_) => Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Project archive initialization failed; project creation was compensated: {archive_error}"),
            )),
            Err(rollback_error) => Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Project archive initialization failed: {archive_error}; project rollback also failed: {rollback_error}"),
            )),
        };
    }

    Ok(Json(json!({
        "id": id,
        "name": name,
        "description": payload.description,
        "root_path": root_path,
        "created_at": created_at,
        "updated_at": updated_at,
        "connected": true,
        "conversation_id": conversation_id,
        "creation_warning": if creation_warnings.is_empty() { None } else { Some(creation_warnings.join("; ")) }
    })))
}

pub async fn get_patch_proposal(
    State(state): State<Arc<AppState>>,
    Path((project_id, patch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let row = if let Some(pools) = state.postgres.as_ref() {
        sqlx::query(
            "SELECT id,project_id,path,expected_sha256,proposed_sha256,original_content,
                    proposed_content,unified_diff,status,applied_sha256,
                    created_at::text AS created_at,updated_at::text AS updated_at
             FROM agent.project_patch_proposals WHERE id=$1 AND project_id=$2"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&pools.agent).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    } else {
        sqlx::query(
            "SELECT id,project_id,path,expected_sha256,proposed_sha256,original_content,proposed_content,
                    unified_diff,status,applied_sha256,created_at,updated_at
             FROM project_patch_proposals WHERE id=? AND project_id=?"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    }.ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Patch proposal not found"))?;
    Ok(Json(json!({
        "id": row.get::<String,_>("id"),
        "project_id": row.get::<String,_>("project_id"),
        "path": row.get::<String,_>("path"),
        "expected_sha256": row.get::<String,_>("expected_sha256"),
        "proposed_sha256": row.get::<String,_>("proposed_sha256"),
        "original_content": row.get::<String,_>("original_content"),
        "proposed_content": row.get::<String,_>("proposed_content"),
        "unified_diff": row.get::<String,_>("unified_diff"),
        "status": row.get::<String,_>("status"),
        "applied_sha256": row.get::<Option<String>,_>("applied_sha256"),
        "created_at": row.get::<String,_>("created_at"),
        "updated_at": row.get::<String,_>("updated_at")
    })))
}

pub async fn get_patch_events(
    State(state): State<Arc<AppState>>,
    Path((project_id, patch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let rows = if let Some(pools) = state.postgres.as_ref() {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent.project_patch_proposals WHERE id=$1 AND project_id=$2)"
        ).bind(&patch_id).bind(&project_id).fetch_one(&pools.agent).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if !exists {
            return Err(api_error(StatusCode::NOT_FOUND, "Patch proposal not found"));
        }
        sqlx::query(
            "SELECT id,event_type,from_status,to_status,actor,created_at::text AS created_at
             FROM agent.project_patch_events WHERE proposal_id=$1 AND project_id=$2
             ORDER BY created_at,id"
        ).bind(&patch_id).bind(&project_id).fetch_all(&pools.agent).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    } else {
        let exists = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM project_patch_proposals WHERE id=? AND project_id=?"
        ).bind(&patch_id).bind(&project_id).fetch_one(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if exists == 0 {
            return Err(api_error(StatusCode::NOT_FOUND, "Patch proposal not found"));
        }
        sqlx::query(
            "SELECT id,event_type,from_status,to_status,actor,created_at
             FROM project_patch_events WHERE proposal_id=? AND project_id=?
             ORDER BY created_at,id"
        ).bind(&patch_id).bind(&project_id).fetch_all(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    };
    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String,_>("id"),
                "event_type": row.get::<String,_>("event_type"),
                "from_status": row.get::<Option<String>,_>("from_status"),
                "to_status": row.get::<String,_>("to_status"),
                "actor": row.get::<String,_>("actor"),
                "created_at": row.get::<String,_>("created_at")
            })
        })
        .collect();
    Ok(Json(
        json!({"project_id":project_id,"patch_id":patch_id,"items":items}),
    ))
}

pub async fn list_project_memory(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let rows = sqlx::query(
        "SELECT id,memory_type,memory_key,content_json,source_scan_id,created_at,updated_at
         FROM project_memory WHERE project_id=? ORDER BY updated_at DESC,id LIMIT 500",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let raw: String = row.get("content_json");
            json!({
                "id": row.get::<String,_>("id"),
                "memory_type": row.get::<String,_>("memory_type"),
                "memory_key": row.get::<String,_>("memory_key"),
                "content": serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null),
                "source_scan_id": row.get::<Option<String>,_>("source_scan_id"),
                "created_at": row.get::<String,_>("created_at"),
                "updated_at": row.get::<String,_>("updated_at")
            })
        })
        .collect();
    let total = items.len();
    Ok(Json(
        json!({"project_id":project_id,"items":items,"total":total}),
    ))
}

pub async fn list_project_changes(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let rows = sqlx::query(
        "SELECT id,scan_id,path,change_type,before_sha256,after_sha256,origin,created_at
         FROM project_file_changes
         WHERE project_id=?
           AND (scan_id IS NULL OR EXISTS (
             SELECT 1 FROM workspace_scan_runs s
             WHERE s.id=project_file_changes.scan_id AND s.persistence_status='complete'
           ))
         ORDER BY created_at DESC,id DESC LIMIT 500",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String,_>("id"),
                "scan_id": row.get::<Option<String>,_>("scan_id"),
                "path": row.get::<String,_>("path"),
                "change_type": row.get::<String,_>("change_type"),
                "before_sha256": row.get::<Option<String>,_>("before_sha256"),
                "after_sha256": row.get::<Option<String>,_>("after_sha256"),
                "origin": row.get::<String,_>("origin"),
                "created_at": row.get::<String,_>("created_at")
            })
        })
        .collect();
    Ok(Json(
        json!({"project_id":project_id,"items":items,"total":items.len()}),
    ))
}

pub async fn update_project_task(
    State(state): State<Arc<AppState>>,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(payload): Json<UpdateProjectTask>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if !valid_task_status(&payload.status) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Unsupported project task status",
        ));
    }
    let (current_status, stored_details) = if let Some(pools)=state.postgres.as_ref() {
        let row=sqlx::query("SELECT status,details_json FROM agent.project_tasks WHERE id=$1 AND project_id=$2")
            .bind(&task_id).bind(&project_id).fetch_optional(&pools.agent).await
            .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
            .ok_or_else(||api_error(StatusCode::NOT_FOUND,"Project task not found"))?;
        (row.get::<String,_>("status"),row.get::<Option<Value>,_>("details_json"))
    } else {
        let row=sqlx::query("SELECT status,details_json FROM project_tasks WHERE id=? AND project_id=?")
            .bind(&task_id).bind(&project_id).fetch_optional(&state.agent_db).await
            .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
            .ok_or_else(||api_error(StatusCode::NOT_FOUND,"Project task not found"))?;
        let details=row.get::<Option<String>,_>("details_json")
            .and_then(|raw|serde_json::from_str::<Value>(&raw).ok());
        (row.get::<String,_>("status"),details)
    };
    if !valid_task_transition(&current_status, &payload.status) {
        return Err(api_error(StatusCode::CONFLICT,
            format!("Invalid project task transition: {current_status} -> {}",payload.status)));
    }
    let mut details=stored_details.filter(Value::is_object).unwrap_or_else(||json!({}));
    if let Some(evidence) = payload.verification_evidence.as_deref() {
        if !valid_verification_evidence(evidence) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Verification evidence must contain 1 to 16384 characters",
            ));
        }
        details["verification_evidence"] = json!(evidence.trim());
    }
    if payload.status == "verified"
        && details
            .get("verification_evidence")
            .and_then(Value::as_str)
            .is_none()
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Verified tasks require explicit verification evidence",
        ));
    }
    let details_json = details.to_string();
    if let Some(pools)=state.postgres.as_ref() {
        let updated=sqlx::query(
            "UPDATE agent.project_tasks SET status=$1,details_json=$2,updated_at=now()
             WHERE id=$3 AND project_id=$4 AND status=$5"
        ).bind(&payload.status).bind(details).bind(&task_id).bind(&project_id).bind(&current_status)
         .execute(&pools.agent).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        if updated.rows_affected()!=1 { return Err(api_error(StatusCode::CONFLICT,"Project task changed concurrently")); }
        return Ok(Json(json!({"project_id":project_id,"task_id":task_id,"status":payload.status,"updated":true})));
    }
    state
        .agent_writer
        .execute(
            "workspace.update_project_task",
            vec![crate::sqlite_writer::WriteStatement::new(
                "UPDATE project_tasks SET status=?,details_json=?,updated_at=CURRENT_TIMESTAMP
                 WHERE id=? AND project_id=? AND status=?",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(payload.status.clone()),
                    crate::sqlite_writer::SqliteValue::Text(details_json),
                    crate::sqlite_writer::SqliteValue::Text(task_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(current_status),
                ],
            )
            .expect_rows_affected(1)],
        )
        .await
        .map_err(|error| api_error(StatusCode::CONFLICT, error))?;
    Ok(Json(json!({
        "project_id":project_id,
        "task_id":task_id,
        "status":payload.status,
        "updated":true
    })))
}

pub async fn list_projects(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<Value>>, (StatusCode, Json<Value>)> {
    if let Some(pools) = state.postgres.as_ref() {
        let rows = sqlx::query(
            "SELECT id,name,description,root_path,created_at::text AS created_at,
                    updated_at::text AS updated_at
             FROM agent.projects ORDER BY updated_at DESC"
        ).fetch_all(&pools.agent).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let items = rows.into_iter().map(|row| json!({
            "id": row.get::<String,_>("id"),
            "name": row.get::<String,_>("name"),
            "description": row.get::<Option<String>,_>("description"),
            "root_path": row.get::<Option<String>,_>("root_path"),
            "created_at": row.get::<String,_>("created_at"),
            "updated_at": row.get::<String,_>("updated_at")
        })).collect();
        return Ok(Json(items));
    }
    let rows = sqlx::query(
        "SELECT id, name, description, root_path, created_at, updated_at
         FROM projects ORDER BY updated_at DESC",
    ).fetch_all(&state.agent_db).await
     .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let items = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "name": row.get::<String, _>("name"),
                "description": row.get::<Option<String>, _>("description"),
                "root_path": row.get::<Option<String>, _>("root_path"),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at")
            })
        })
        .collect();

    Ok(Json(items))
}

#[derive(Deserialize)]
pub struct ConnectProject {
    pub root_path: String,
}

pub async fn connect_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(payload): Json<ConnectProject>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _compiler_guard = crate::compiler_check::try_acquire_project_lifecycle_permit(&id)
        .map_err(|_| {
            api_error(
                StatusCode::CONFLICT,
                "Project connection cannot change while Compiler Check is running",
            )
        })?;
    agent_control::require_permission(&state, &id, "workspace.write", "project").await?;
    let input = payload.root_path.trim();

    if input.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Project directory path cannot be empty",
        ));
    }

    let canonical_path = tokio::fs::canonicalize(input).await.map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "Project directory does not exist or is inaccessible",
        )
    })?;

    let metadata = tokio::fs::metadata(&canonical_path)
        .await
        .map_err(|e| api_error(StatusCode::BAD_REQUEST, e))?;

    if !metadata.is_dir() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Project path must be a directory",
        ));
    }

    let root_path = canonical_path.to_string_lossy().to_string();
    let _lifecycle_guard = state.project_lifecycle_lock.lock().await;

    let project_name: String = if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools.agent.begin().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let project = sqlx::query("SELECT name FROM agent.projects WHERE id=$1 FOR UPDATE")
            .bind(&id).fetch_optional(&mut *tx).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?;
        let duplicate: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent.projects WHERE root_path=$1 AND id<>$2)"
        ).bind(&root_path).bind(&id).fetch_one(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if duplicate {
            return Err(api_error(StatusCode::CONFLICT,
                "This directory is already registered to another project"));
        }
        sqlx::query("UPDATE agent.projects SET root_path=$1,updated_at=now() WHERE id=$2")
            .bind(&root_path).bind(&id).execute(&mut *tx).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let name: String = project.get("name");
            if postgres_user_writes_enabled() {
            crate::postgres::pg_enqueue_domain_outbox(
                &mut tx,
                &Uuid::new_v4().to_string(),
                "agent",
                "project",
                &id,
                "workspace.project.archive_upsert",
                &json!({"project_id":id,"title":format!("{name} 프로젝트")}),
                &format!("workspace.project.connected:{}:{}", id, Uuid::new_v4()),
                1,
            ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            }
        tx.commit().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        name
    } else {
        let project_exists = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM projects WHERE id = ?"
        ).bind(&id).fetch_one(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if project_exists == 0 {
            return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
        }
        let duplicate = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM projects WHERE root_path = ? AND id <> ?"
        ).bind(&root_path).bind(&id).fetch_one(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if duplicate > 0 {
            return Err(api_error(StatusCode::CONFLICT,
                "This directory is already registered to another project"));
        }
        state.agent_writer.execute(
            "workspace.connect_project_root",
            vec![crate::sqlite_writer::WriteStatement::new(
                "UPDATE projects SET root_path = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(root_path.clone()),
                    crate::sqlite_writer::SqliteValue::Text(id.clone()),
                ],
            ).expect_rows_affected(1)],
        ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        sqlx::query_scalar("SELECT name FROM projects WHERE id = ?")
            .bind(&id).fetch_one(&state.agent_db).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    };
    let postgres_user_enabled = postgres_user_writes_enabled();
    let existing_conversation: Option<String> = if postgres_user_enabled {
        let pools = state.postgres.as_ref().ok_or_else(|| {
            api_error(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL User repository is unavailable")
        })?;
        sqlx::query_scalar(
            "SELECT id FROM user_domain.conversations WHERE project_id=$1 ORDER BY created_at ASC,id ASC LIMIT 1",
        ).bind(&id).fetch_optional(&pools.user).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    } else {
        sqlx::query_scalar(
            "SELECT id FROM conversations WHERE project_id = ? ORDER BY created_at ASC, id ASC LIMIT 1",
        ).bind(&id).fetch_optional(&state.user_db).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
    };

    let conversation_id = if let Some(conversation_id) = existing_conversation {
        if postgres_user_enabled {
            let pools = state.postgres.as_ref().ok_or_else(|| {
                api_error(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL User repository is unavailable")
            })?;
            let updated = sqlx::query(
                "UPDATE user_domain.conversations SET is_archived=TRUE WHERE id=$1 AND project_id=$2",
            ).bind(&conversation_id).bind(&id).execute(&pools.user).await
                .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            if updated.rows_affected() != 1 {
                return Err(api_error(StatusCode::CONFLICT, "Project archive conversation ownership changed"));
            }
        } else {
            state.user_writer.execute(
                "workspace.ensure_project_archive_conversation",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "UPDATE conversations SET is_archived = 1 WHERE id = ? AND project_id = ?",
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(id.clone()),
                    ],
                ).expect_rows_affected(1)],
            ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        }
        conversation_id
    } else {
        let conversation_id = format!("project-archive-{id}");
        let title = format!("{project_name} 프로젝트");
        if postgres_user_enabled {
            let pools = state.postgres.as_ref().ok_or_else(|| {
                api_error(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL User repository is unavailable")
            })?;
            let inserted = sqlx::query(
                "INSERT INTO user_domain.conversations(id,project_id,title,is_archived)
                 VALUES($1,$2,$3,TRUE)
                 ON CONFLICT(id) DO UPDATE SET title=EXCLUDED.title,is_archived=TRUE,updated_at=now()
                 WHERE user_domain.conversations.project_id=EXCLUDED.project_id",
            ).bind(&conversation_id).bind(&id).bind(&title).execute(&pools.user).await
                .map_err(|error| api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Project folder was connected, but its PostgreSQL archive conversation could not be created: {error}"),
                ))?;
            if inserted.rows_affected() != 1 {
                return Err(api_error(
                    StatusCode::CONFLICT,
                    "Project archive conversation ID is already owned by another project",
                ));
            }
        } else {
            state.user_writer.execute(
                "workspace.create_connected_project_archive_conversation",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "INSERT INTO conversations (id, project_id, title, is_archived) VALUES (?, ?, ?, 1)",
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(conversation_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(title),
                    ],
                )],
            ).await.map_err(|error| api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Project folder was connected, but its archive conversation could not be created: {error}"),
            ))?;
        }
        conversation_id
    };

    Ok(Json(json!({
        "id": id,
        "root_path": root_path,
        "connected": true,
        "conversation_id": conversation_id
    })))
}

pub async fn update_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(payload): Json<UpdateProject>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &id, "workspace.write", "project").await?;
    let name = payload.name.trim();

    if name.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Project name cannot be empty",
        ));
    }

    let _lifecycle_guard = state.project_lifecycle_lock.lock().await;
    if let Some(pools) = state.postgres.as_ref() {
        let row = sqlx::query(
            "UPDATE agent.projects
             SET name=$1, description=$2, updated_at=now()
             WHERE id=$3
             RETURNING id,name,description,root_path,created_at::text AS created_at,
                       updated_at::text AS updated_at"
        ).bind(name).bind(payload.description.as_deref()).bind(&id)
         .fetch_optional(&pools.agent).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
         .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?;
        return Ok(Json(json!({
            "id": row.get::<String,_>("id"),
            "name": row.get::<String,_>("name"),
            "description": row.get::<Option<String>,_>("description"),
            "root_path": row.get::<Option<String>,_>("root_path"),
            "created_at": row.get::<String,_>("created_at"),
            "updated_at": row.get::<String,_>("updated_at")
        })));
    }
    let result = state.agent_writer.execute(
        "workspace.update_project",
        vec![crate::sqlite_writer::WriteStatement::new(
            "UPDATE projects SET name=?, description=?, updated_at=CURRENT_TIMESTAMP WHERE id=?",
            vec![
                crate::sqlite_writer::SqliteValue::Text(name.to_owned()),
                payload.description.clone().map(crate::sqlite_writer::SqliteValue::Text).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                crate::sqlite_writer::SqliteValue::Text(id.clone()),
            ],
        )],
    ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if result.rows_affected == 0 {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    }
    let row = sqlx::query(
        "SELECT id, name, description, root_path, created_at, updated_at
         FROM projects WHERE id = ?",
    ).bind(&id).fetch_one(&state.agent_db).await
     .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({
        "id": row.get::<String, _>("id"),
        "name": row.get::<String, _>("name"),
        "description": row.get::<Option<String>, _>("description"),
        "root_path": row.get::<Option<String>, _>("root_path"),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at")
    })))
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DeleteProjectCommand {
    pub project_id: String,
}

pub(crate) async fn delete_project_in_writer_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: DeleteProjectCommand,
) -> Result<Value, String> {
    let active_patch_locks = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM project_patch_locks WHERE project_id = ?",
    )
    .bind(&command.project_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;
    if active_patch_locks > 0 {
        return Err(format!("ACTIVE_PATCH_LOCKS:{active_patch_locks}"));
    }
    let result = sqlx::query("DELETE FROM projects WHERE id = ?")
        .bind(&command.project_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    if result.rows_affected() == 0 {
        return Err("PROJECT_DISAPPEARED".into());
    }
    Ok(json!({"deleted":true,"project_id":command.project_id}))
}

pub async fn delete_project(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let _compiler_guard = crate::compiler_check::try_acquire_project_lifecycle_permit(&id)
        .map_err(|_| {
            api_error(
                StatusCode::CONFLICT,
                "Project deletion is blocked while Compiler Check is running",
            )
        })?;
    // Project deletion is an owner-level lifecycle operation, not an Agent write
    // capability. A missing workspace.write grant must never strand a project.
    // Serialize lifecycle changes with conversation saves. Acquire lifecycle
    // before storage everywhere to keep a single lock order.
    let _lifecycle_guard = state.project_lifecycle_lock.lock().await;
    // Serialize project deletion and blob reclamation with Snapshot creation.
    let _storage_guard = state.snapshot_storage_lock.lock().await;
    let mut cleanup_warnings = Vec::new();
    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools.agent.begin().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("crai:project-lifecycle:{id}"))
            .execute(&mut *tx).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let active_patch_locks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent.project_patch_locks WHERE project_id=$1"
        ).bind(&id).fetch_one(&mut *tx).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if active_patch_locks > 0 {
            return Err(api_error(StatusCode::CONFLICT, format!(
                "Project has {active_patch_locks} active patch operation(s). Wait for them to finish before deleting the project."
            )));
        }
        let deleted = sqlx::query("DELETE FROM agent.projects WHERE id=$1")
            .bind(&id).execute(&mut *tx).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if deleted.rows_affected() == 0 {
            return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
        }
            if postgres_user_writes_enabled() {
            crate::postgres::pg_enqueue_domain_outbox(
                &mut tx,
                &Uuid::new_v4().to_string(),
                "agent",
                "project",
                &id,
                "workspace.project.archive_delete",
                &json!({"project_id":id}),
                &format!("workspace.project.deleted:{id}"),
                1,
            ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            }
        tx.commit().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        cleanup_warnings.push(
            "Snapshot blob reclamation is deferred: PostgreSQL orphan-blob collection is not yet implemented".to_owned()
        );
    } else {
        let exists = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM projects WHERE id = ?"
        ).bind(&id).fetch_one(&state.agent_db).await
         .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if exists == 0 {
            return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
        }
        let task = crate::workspace::workspace_writer_task("workspace.project.delete");
        let ticket = state.agent_writer.submit_delete_project_task(
            &task, DeleteProjectCommand { project_id: id.clone() }
        ).await.map_err(|error| api_error(StatusCode::SERVICE_UNAVAILABLE, error))?;
        if let Err(delete_error) = ticket.wait().await {
            match sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE id = ?")
                .bind(&id).fetch_one(&state.agent_db).await {
                Ok(0) => cleanup_warnings.push(format!(
                    "Agent DB delete task returned an error, but project deletion was verified: {delete_error}"
                )),
                Ok(_) if delete_error.starts_with("ACTIVE_PATCH_LOCKS:") => {
                    let count = delete_error.trim_start_matches("ACTIVE_PATCH_LOCKS:")
                        .parse::<i64>().unwrap_or(1);
                    return Err(api_error(StatusCode::CONFLICT, format!(
                        "Project has {count} active patch operation(s). Wait for them to finish before deleting the project."
                    )));
                }
                Ok(_) => return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, format!(
                    "Agent DB project deletion did not commit; User DB conversations were left unchanged: {delete_error}"
                ))),
                Err(verify_error) => return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, format!(
                    "Agent DB deletion outcome could not be verified; User DB conversations were left unchanged: {delete_error}; verification: {verify_error}"
                ))),
            }
        }
    }

    if postgres_user_writes_enabled() {
        let pools = state.postgres.as_ref().ok_or_else(|| {
            api_error(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL User repository is unavailable")
        })?;
        if let Err(commit_error) = sqlx::query(
            "DELETE FROM user_domain.conversations WHERE project_id=$1",
        ).bind(&id).execute(&pools.user).await {
            let retry = sqlx::query(
                "DELETE FROM user_domain.conversations WHERE project_id=$1",
            ).bind(&id).execute(&pools.user).await;
            if let Err(retry_error) = retry {
                let remaining: Result<i64, sqlx::Error> = sqlx::query_scalar(
                    "SELECT COUNT(*)::BIGINT FROM user_domain.conversations WHERE project_id=$1",
                ).bind(&id).fetch_one(&pools.user).await;
                match remaining {
                    Ok(0) => cleanup_warnings.push(format!(
                        "PostgreSQL User cleanup returned errors, but verification found no remaining project conversations: {commit_error}; {retry_error}"
                    )),
                    Ok(count) => return Err(api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Project was deleted from Agent DB, but {count} project conversation(s) remain in PostgreSQL User domain: {commit_error}; retry: {retry_error}"),
                    )),
                    Err(verify_error) => return Err(api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        format!("Project was deleted from Agent DB, but PostgreSQL User cleanup could not be verified: {commit_error}; retry: {retry_error}; verification: {verify_error}"),
                    )),
                }
            }
        }
    } else {
        if let Err(commit_error) = state
            .user_writer
            .execute(
                "workspace.delete_project_conversations",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "DELETE FROM conversations WHERE project_id = ?",
                    vec![crate::sqlite_writer::SqliteValue::Text(id.clone())],
                )],
            )
            .await
        {
            // The Agent DB project is already gone. Retry this idempotent User DB
            // cleanup and verify the final state instead of leaving stale links.
            match state.user_writer.execute(
                "workspace.reconcile_project_archive_cleanup",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "DELETE FROM conversations WHERE project_id = ?",
                    vec![crate::sqlite_writer::SqliteValue::Text(id.clone())],
                )],
            ).await {
                Ok(_) => cleanup_warnings.push(format!(
                    "User DB conversation cleanup returned an error; fallback cleanup was applied: {commit_error}"
                )),
                Err(cleanup_error) => {
                    let remaining = sqlx::query_scalar::<_, i64>(
                        "SELECT COUNT(*) FROM conversations WHERE project_id = ?",
                    ).bind(&id).fetch_one(&state.user_db).await;
                    match remaining {
                        Ok(0) => cleanup_warnings.push(format!(
                            "User DB cleanup returned errors, but verification found no remaining project conversations: {commit_error}; {cleanup_error}"
                        )),
                        Ok(count) => return Err(api_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("Project was deleted from Agent DB, but {count} project conversation(s) remain in User DB. Manual reconciliation is required: {commit_error}; cleanup: {cleanup_error}"),
                        )),
                        Err(verify_error) => return Err(api_error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("Project was deleted from Agent DB, but User DB cleanup could not be verified. Manual reconciliation is required: {commit_error}; cleanup: {cleanup_error}; verification: {verify_error}"),
                        )),
                    }
                }
            }
        }
    }

    // Blob garbage collection is post-commit maintenance. Release the
    // lifecycle-held storage guard before the collector acquires it itself.
    drop(_storage_guard);
    let reclaimed_blobs = match crate::snapshot::collect_orphaned_blobs(
        &state.agent_db,
        &state.agent_writer,
        &state.snapshot_storage_lock,
    )
    .await
    {
        Ok(count) => count,
        Err(error) => {
            cleanup_warnings.push(format!("Snapshot Blob cleanup deferred: {error}"));
            0
        }
    };
    let cleanup_warning = if cleanup_warnings.is_empty() {
        None
    } else {
        Some(cleanup_warnings.join("; "))
    };
    Ok(Json(json!({
        "deleted": true,
        "id": id,
        "orphaned_blobs_reclaimed": reclaimed_blobs,
        "cleanup_warning": cleanup_warning
    })))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveConversationCommand {
    pub id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub is_archived: bool,
    pub messages: Vec<SaveMessage>,
}

fn postgres_user_reads_enabled() -> bool {
    std::env::var("CRAI_POSTGRES_USER_READS")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

fn postgres_user_writes_enabled() -> bool {
    std::env::var("CRAI_POSTGRES_USER_WRITES")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

pub async fn save_conversation_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &SaveConversationCommand,
) -> Result<Value, String> {
    let exists = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM conversations WHERE id = ?")
        .bind(&command.id)
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| format!("Conversation lookup failed: {error}"))?;
    if exists > 0 {
        let existing_project_id: Option<String> =
            sqlx::query_scalar("SELECT project_id FROM conversations WHERE id = ?")
                .bind(&command.id)
                .fetch_one(&mut *connection)
                .await
                .map_err(|error| format!("Conversation ownership lookup failed: {error}"))?;
        if existing_project_id != command.project_id {
            return Err("CONVERSATION_PROJECT_CONFLICT: A conversation cannot be detached from or reassigned to its project".into());
        }
        sqlx::query(
            "UPDATE conversations
             SET project_id = ?, title = ?, is_archived = ?,
                 updated_at = CURRENT_TIMESTAMP
             WHERE id = ?",
        )
        .bind(&command.project_id)
        .bind(&command.title)
        .bind(command.is_archived)
        .bind(&command.id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Conversation update failed: {error}"))?;
    } else {
        sqlx::query(
            "INSERT INTO conversations (id, project_id, title, is_archived)
             VALUES (?, ?, ?, ?)",
        )
        .bind(&command.id)
        .bind(&command.project_id)
        .bind(&command.title)
        .bind(command.is_archived)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Conversation insert failed: {error}"))?;
    }

    for message in &command.messages {
        let message_id = message
            .id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let persisted = sqlx::query(
            "INSERT INTO messages (id, conversation_id, role, content, evidence_envelope_json)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                role=excluded.role,
                content=excluded.content,
                evidence_envelope_json=excluded.evidence_envelope_json
             WHERE messages.conversation_id = excluded.conversation_id
               AND (messages.role IS NOT excluded.role
                 OR messages.content IS NOT excluded.content
                 OR messages.evidence_envelope_json IS NOT excluded.evidence_envelope_json)",
        )
        .bind(&message_id)
        .bind(&command.id)
        .bind(&message.role)
        .bind(&message.content)
        .bind(message.evidence_envelope.as_ref().map(Value::to_string))
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Message persistence failed: {error}"))?;
        if persisted.rows_affected() == 0 {
            let same_conversation: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM messages WHERE id=? AND conversation_id=?",
            )
            .bind(&message_id)
            .bind(&command.id)
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| format!("Message ownership check failed: {error}"))?;
            if same_conversation != 1 {
                return Err(
                    "MESSAGE_OWNER_CONFLICT: Message ID is already owned by another conversation"
                        .into(),
                );
            }
        }
        if let Some(envelope) = message.evidence_envelope.as_ref() {
            let query_execution_id = envelope.get("query_execution_id").and_then(Value::as_str);
            let retrieval_run_id = envelope.get("retrieval_run_id").and_then(Value::as_str);
            match (query_execution_id, retrieval_run_id) {
                (Some(query_id), Some(retrieval_id)) if message.role == "assistant" => {
                    let linked = crate::database::link_execution_records_to_message(
                        &mut *connection,
                        &message_id,
                        query_id,
                        retrieval_id,
                    )
                    .await
                    .map_err(|error| format!("Evidence execution link failed: {error}"))?;
                    if !linked {
                        return Err("EVIDENCE_LINK_CONFLICT: Evidence Envelope references an unknown or mismatched QueryExecution/RetrievalRun".into());
                    }
                }
                (None, None) => {}
                _ => return Err("EVIDENCE_LINK_CONFLICT: Evidence Envelope must link both execution IDs on an assistant message".into()),
            }
        }
    }
    Ok(json!({
        "id":command.id,
        "saved":true,
        "message_count":command.messages.len()
    }))
}

pub async fn save_conversation(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<SaveConversation>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let title = payload.title.trim();
    if title.is_empty() || payload.messages.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Title and at least one message are required",
        ));
    }
    if payload
        .messages
        .iter()
        .any(|message| !matches!(message.role.as_str(), "user" | "assistant" | "system"))
    {
        return Err(api_error(StatusCode::BAD_REQUEST, "Invalid message role"));
    }
    for message in &payload.messages {
        if let Some(envelope) = message.evidence_envelope.as_ref() {
            if message.role != "assistant" {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "Evidence Envelope metadata is only valid on assistant messages",
                ));
            }
            crate::evidence_envelope::validate_envelope(envelope)
                .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
        }
    }
    let mut message_ids = HashSet::with_capacity(payload.messages.len());
    for message in &payload.messages {
        if let Some(message_id) = message.id.as_deref() {
            if message_id.trim().is_empty()
                || message_id.len() > 128
                || !message_ids.insert(message_id)
            {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "Message IDs must be non-empty, unique, and at most 128 bytes",
                ));
            }
        }
    }
    let id = payload
        .id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    // Hold the project lifecycle lock across the Agent DB ownership check and
    // the User Writer commit so project deletion cannot race conversation save.
    let _lifecycle_guard = state.project_lifecycle_lock.lock().await;
    let postgres_user_writes = std::env::var("CRAI_POSTGRES_USER_WRITES").is_ok_and(|value| {
        matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    });
    if let Some(project_id) = payload.project_id.as_ref() {
        let exists: bool = if postgres_user_writes {
            let postgres = state.postgres.as_ref().ok_or_else(|| {
                api_error(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL is required for User writes but unavailable")
            })?;
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.projects WHERE id=$1)")
                .bind(project_id)
                .fetch_one(&postgres.agent)
                .await
                .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
        } else {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE id = ?")
                .bind(project_id)
                .fetch_one(&state.agent_db)
                .await
                .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))? > 0
        };
        if !exists {
            return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
        }
    }
    let is_archived =
        project_conversation_is_archived(payload.project_id.as_deref(), payload.is_archived);
    if postgres_user_writes {
        {
            let postgres = state.postgres.as_ref().ok_or_else(|| {
                api_error(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL is required for User writes but unavailable")
            })?;
            let mut evidence_links = Vec::new();
            let mut messages = Vec::with_capacity(payload.messages.len());
            for message in &payload.messages {
                let message_id = message
                    .id
                    .clone()
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                if let Some(envelope) = message.evidence_envelope.as_ref() {
                    let query_id = envelope.get("query_execution_id").and_then(Value::as_str);
                    let retrieval_id = envelope.get("retrieval_run_id").and_then(Value::as_str);
                    match (query_id, retrieval_id) {
                        (Some(query_id), Some(retrieval_id)) if message.role == "assistant" =>
                            evidence_links.push((message_id.clone(), query_id.to_owned(), retrieval_id.to_owned())),
                        (None, None) => {},
                        _ => return Err(api_error(StatusCode::CONFLICT, "EVIDENCE_LINK_CONFLICT: Evidence Envelope must link both execution IDs on an assistant message")),
                    }
                }
                messages.push(crate::postgres::PgSaveMessage {
                    id: message_id,
                    role: message.role.clone(),
                    content: message.content.clone(),
                    evidence_envelope_json: message.evidence_envelope.clone(),
                });
            }
            let conversation = crate::postgres::PgConversation {
                id: id.clone(),
                project_id: payload.project_id.clone(),
                title: title.to_owned(),
                is_archived,
            };
            crate::postgres::pg_save_conversation_with_evidence(
                &postgres.user,
                &conversation,
                &messages,
                &evidence_links,
            )
            .await
            .map_err(|error| {
                if error.contains("CONVERSATION_PROJECT_CONFLICT")
                    || error.contains("MESSAGE_OWNER_CONFLICT")
                    || error.contains("EVIDENCE_LINK_CONFLICT")
                {
                    api_error(StatusCode::CONFLICT, error)
                } else {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error)
                }
            })?;
            return Ok(Json(json!({
                "success": true, "id": id, "project_id": payload.project_id,
                "title": title, "is_archived": is_archived,
                "message_count": messages.len(), "storage": "postgresql"
            })));
        }
    }
    let command = SaveConversationCommand {
        id,
        project_id: payload.project_id,
        title: title.to_owned(),
        is_archived,
        messages: payload.messages,
    };
    let task = workspace_user_writer_task("workspace.conversation.save");
    let ticket = state
        .user_writer
        .submit_save_conversation_task(&task, command)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let result = ticket.wait().await.map_err(|error| {
        if error.contains("CONVERSATION_PROJECT_CONFLICT:")
            || error.contains("MESSAGE_OWNER_CONFLICT:")
            || error.contains("EVIDENCE_LINK_CONFLICT:")
        {
            api_error(StatusCode::CONFLICT, error)
        } else {
            api_error(StatusCode::INTERNAL_SERVER_ERROR, error)
        }
    })?;
    Ok(Json(workspace_writer_result(result)?))
}

pub async fn list_conversations(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<Value>>, (StatusCode, Json<Value>)> {
    if postgres_user_reads_enabled() {
        if let Some(postgres) = state.postgres.as_ref() {
            let rows = sqlx::query("SELECT id,project_id,title,is_archived,created_at,updated_at FROM user_domain.conversations WHERE is_archived=FALSE ORDER BY updated_at DESC,id LIMIT 500")
                .fetch_all(&postgres.user).await
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let items = rows.into_iter().map(|row| json!({
                "id":row.get::<String,_>("id"),"project_id":row.get::<Option<String>,_>("project_id"),
                "title":row.get::<String,_>("title"),"is_archived":row.get::<bool,_>("is_archived"),
                "created_at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at").to_rfc3339(),
                "updated_at":row.get::<chrono::DateTime<chrono::Utc>,_>("updated_at").to_rfc3339()
            })).collect();
            return Ok(Json(items));
        }
    }
    let rows = sqlx::query(
        "SELECT id, project_id, title, is_archived, created_at, updated_at
         FROM conversations
         WHERE is_archived = 0
         ORDER BY updated_at DESC",
    )
    .fetch_all(&state.user_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let items = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<Option<String>, _>("project_id"),
                "title": row.get::<String, _>("title"),
                "is_archived": row.get::<i64, _>("is_archived") != 0,
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at")
            })
        })
        .collect();

    Ok(Json(items))
}

pub async fn get_conversation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if postgres_user_reads_enabled() {
        if let Some(postgres) = state.postgres.as_ref() {
            let row = sqlx::query("SELECT id,project_id,title,is_archived,created_at,updated_at FROM user_domain.conversations WHERE id=$1")
                .bind(&id).fetch_optional(&postgres.user).await
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let Some(row) = row else {
                return Err(api_error(StatusCode::NOT_FOUND, "Conversation not found"));
            };
            let conversation = json!({
                "id":row.get::<String,_>("id"),"project_id":row.get::<Option<String>,_>("project_id"),
                "title":row.get::<String,_>("title"),"is_archived":row.get::<bool,_>("is_archived"),
                "created_at":row.get::<chrono::DateTime<chrono::Utc>,_>("created_at").to_rfc3339(),
                "updated_at":row.get::<chrono::DateTime<chrono::Utc>,_>("updated_at").to_rfc3339()
            });
            let messages = crate::postgres::pg_list_messages(&postgres.user, &id, 2000)
                .await
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let items: Vec<Value> = messages
                .into_iter()
                .map(|m| {
                    json!({
                        "id":m.id,"role":m.role,"content":m.content,
                        "evidence_envelope":m.evidence_envelope_json,"created_at":m.created_at.to_rfc3339()
                    })
                })
                .collect();
            return Ok(Json(json!({"conversation":conversation,"messages":items})));
        }
    }
    let row = sqlx::query(
        "SELECT id, project_id, title, is_archived, created_at, updated_at
         FROM conversations WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&state.user_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let Some(row) = row else {
        return Err(api_error(StatusCode::NOT_FOUND, "Conversation not found"));
    };

    let conversation = json!({
        "id": row.get::<String, _>("id"),
        "project_id": row.get::<Option<String>, _>("project_id"),
        "title": row.get::<String, _>("title"),
        "is_archived": row.get::<i64, _>("is_archived") != 0,
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at")
    });

    let messages = sqlx::query(
        "SELECT id, role, content, evidence_envelope_json, created_at
         FROM messages WHERE conversation_id = ? ORDER BY rowid ASC",
    )
    .bind(&id)
    .fetch_all(&state.user_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let message_items: Vec<Value> = messages
        .into_iter()
        .map(|row| {
            let evidence_envelope = row
                .get::<Option<String>, _>("evidence_envelope_json")
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
            json!({
                "id": row.get::<String, _>("id"),
                "role": row.get::<String, _>("role"),
                "content": row.get::<String, _>("content"),
                "evidence_envelope": evidence_envelope,
                "created_at": row.get::<String, _>("created_at")
            })
        })
        .collect();

    Ok(Json(json!({
        "conversation": conversation,
        "messages": message_items
    })))
}

pub async fn delete_conversation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if postgres_user_writes_enabled() {
        if let Some(postgres) = state.postgres.as_ref() {
            let changed = crate::postgres::pg_delete_personal_conversation(&postgres.user, &id)
                .await
                .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
            if !changed {
                return Err(api_error(StatusCode::NOT_FOUND, "Conversation not found"));
            }
            return Ok(Json(json!({"deleted":true,"id":id,"storage":"postgresql"})));
        }
    }
    let result = state
        .user_writer
        .execute(
            "workspace.delete_conversation",
            vec![crate::sqlite_writer::WriteStatement::new(
                "DELETE FROM conversations WHERE id=? AND project_id IS NULL",
                vec![crate::sqlite_writer::SqliteValue::Text(id.clone())],
            )],
        )
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    if result.rows_affected == 0 {
        return Err(api_error(StatusCode::NOT_FOUND, "Conversation not found"));
    }

    Ok(Json(json!({ "deleted": true, "id": id })))
}

pub async fn archive_conversation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if postgres_user_writes_enabled() {
        if let Some(postgres) = state.postgres.as_ref() {
            let changed = crate::postgres::pg_set_conversation_archived(&postgres.user, &id, true)
                .await
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            if !changed {
                return Err(api_error(StatusCode::NOT_FOUND, "Conversation not found"));
            }
            return Ok(Json(
                json!({"archived":true,"id":id,"storage":"postgresql"}),
            ));
        }
    }
    let result = state
        .user_writer
        .execute(
            "workspace.archive_conversation",
            vec![crate::sqlite_writer::WriteStatement::new(
                "UPDATE conversations SET is_archived=1, updated_at=CURRENT_TIMESTAMP WHERE id=?",
                vec![crate::sqlite_writer::SqliteValue::Text(id.clone())],
            )],
        )
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    if result.rows_affected == 0 {
        return Err(api_error(StatusCode::NOT_FOUND, "Conversation not found"));
    }

    Ok(Json(json!({ "archived": true, "id": id })))
}

pub async fn list_archives(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<Value>>, (StatusCode, Json<Value>)> {
    if postgres_user_reads_enabled() {
        if let Some(postgres) = state.postgres.as_ref() {
            let rows = crate::postgres::pg_list_archives(&postgres.user, 500)
                .await
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let items = rows
                .into_iter()
                .map(|(c, count)| {
                    json!({
                        "id":c.id,"project_id":c.project_id,"title":c.title,
                        "is_archived":c.is_archived,"message_count":count
                    })
                })
                .collect();
            return Ok(Json(items));
        }
    }
    let rows = sqlx::query(
        "SELECT c.id, c.project_id, c.title, c.is_archived, c.created_at, c.updated_at,
                (SELECT COUNT(*) FROM messages m WHERE m.conversation_id = c.id) AS message_count
         FROM conversations c
         WHERE c.is_archived = 1
         ORDER BY c.updated_at DESC",
    )
    .fetch_all(&state.user_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let items = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<Option<String>, _>("project_id"),
                "title": row.get::<String, _>("title"),
                "is_archived": row.get::<i64, _>("is_archived") != 0,
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at"),
                "message_count": row.get::<i64, _>("message_count")
            })
        })
        .collect();

    Ok(Json(items))
}

pub async fn restore_archive(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if postgres_user_writes_enabled() {
        if let Some(postgres) = state.postgres.as_ref() {
            let changed = crate::postgres::pg_restore_conversation(&postgres.user, &id)
                .await
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            if !changed {
                return Err(api_error(
                    StatusCode::NOT_FOUND,
                    "Archived conversation not found",
                ));
            }
            return Ok(Json(
                json!({"restored":true,"id":id,"storage":"postgresql"}),
            ));
        }
    }
    let result = state
        .user_writer
        .execute(
            "workspace.restore_archive",
            vec![crate::sqlite_writer::WriteStatement::new(
                RESTORE_ARCHIVE_SQL,
                vec![crate::sqlite_writer::SqliteValue::Text(id.clone())],
            )],
        )
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    if result.rows_affected == 0 {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Archived conversation not found",
        ));
    }

    Ok(Json(json!({
        "restored": true,
        "id": id
    })))
}

pub async fn delete_archive(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if postgres_user_writes_enabled() {
        if let Some(postgres) = state.postgres.as_ref() {
            let changed = crate::postgres::pg_delete_personal_archive(&postgres.user, &id)
                .await
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            if !changed {
                return Err(api_error(
                    StatusCode::NOT_FOUND,
                    "Archived conversation not found",
                ));
            }
            return Ok(Json(json!({"deleted":true,"id":id,"storage":"postgresql"})));
        }
    }
    let result = state
        .user_writer
        .execute(
            "workspace.delete_archive",
            vec![crate::sqlite_writer::WriteStatement::new(
                "DELETE FROM conversations WHERE id=? AND is_archived=1 AND project_id IS NULL",
                vec![crate::sqlite_writer::SqliteValue::Text(id.clone())],
            )],
        )
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    if result.rows_affected == 0 {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Archived conversation not found",
        ));
    }

    Ok(Json(json!({
        "deleted": true,
        "id": id
    })))
}

#[cfg(test)]
fn should_dispatch_next_dag_wave(status: &str) -> bool {
    matches!(status, "verified" | "completed")
}

#[cfg(test)]
mod tests {

    #[cfg(windows)]
    use super::project_patch_file;

    use super::{
        allowed_task_transitions, atomic_replace, batch_apply_preflight_all_match,
        batch_apply_preflight_matches, batch_rollback_preflight_state, insert_patch_lock,
        project_conversation_is_archived, rejected_patch_fingerprint_matches,
        restore_file_if_hash_matches, should_dispatch_next_dag_wave, valid_relative_file_path,
        valid_task_status, valid_task_title, valid_task_transition, valid_verification_evidence,
        BatchApplyPreflight, Uuid, RESTORE_ARCHIVE_SQL,
    };

    #[test]
    fn failed_task_can_be_requeued_for_a_bounded_scheduler_retry() {
        assert!(!valid_task_transition("failed", "planned"));
        assert!(valid_task_transition("failed", "in_progress"));
        assert!(!valid_task_transition("completed", "planned"));
        assert!(!valid_task_transition("cancelled", "planned"));
    }

    #[test]
    fn dag_wave_dispatch_requires_verified_dependency_state() {
        assert!(should_dispatch_next_dag_wave("verified"));
        assert!(should_dispatch_next_dag_wave("completed"));
        assert!(!should_dispatch_next_dag_wave("implemented"));
        assert!(!should_dispatch_next_dag_wave("awaiting_user_verification"));
        assert!(!should_dispatch_next_dag_wave("failed"));
        assert!(!should_dispatch_next_dag_wave("planned"));
    }

    #[test]
    fn rejected_patch_fingerprint_blocks_identical_or_subset_retries_only() {
        let mut rejected = std::collections::BTreeSet::new();
        rejected.insert(("src/a.rs".into(), "a".repeat(64), "b".repeat(64)));
        rejected.insert(("src/b.rs".into(), "c".repeat(64), "d".repeat(64)));
        let identical = vec![("src/a.rs".into(), "a".repeat(64), "b".repeat(64))];
        assert!(rejected_patch_fingerprint_matches(&identical, &rejected));
        let changed = vec![("src/a.rs".into(), "a".repeat(64), "e".repeat(64))];
        assert!(!rejected_patch_fingerprint_matches(&changed, &rejected));
        let mixed = vec![
            ("src/a.rs".into(), "a".repeat(64), "b".repeat(64)),
            ("src/new.rs".into(), "f".repeat(64), "g".repeat(64)),
        ];
        assert!(!rejected_patch_fingerprint_matches(&mixed, &rejected));
    }

    #[test]
    fn patch_batch_idempotency_hash_is_stable_and_payload_sensitive() {
        let first = vec![super::CreatePatchBatchItem {
            path: "src/lib.rs".into(),
            expected_sha256: Some("a".repeat(64)),
            proposed_content: Some("fn one() {}".into()),
            edits: None,
        }];
        let same = first.clone();
        let changed = vec![super::CreatePatchBatchItem {
            path: "src/lib.rs".into(),
            expected_sha256: Some("a".repeat(64)),
            proposed_content: Some("fn two() {}".into()),
            edits: None,
        }];
        let first_hash = super::patch_batch_idempotency_hash("patch", None, &first).unwrap();
        assert_eq!(
            first_hash,
            super::patch_batch_idempotency_hash("patch", None, &same).unwrap()
        );
        assert_ne!(
            first_hash,
            super::patch_batch_idempotency_hash("patch", None, &changed).unwrap()
        );
    }

    #[test]
    fn exact_text_edits_require_unique_matches_and_preserve_unmodified_content() {
        let current = "fn old() {\n    keep();\n}\n";
        let edits = vec![super::CreatePatchBatchEdit {
            expected_text: "old".into(),
            replacement: "new".into(),
        }];
        assert_eq!(
            super::apply_exact_text_edits(current, &edits).unwrap(),
            "fn new() {\n    keep();\n}\n"
        );

        let ambiguous = vec![super::CreatePatchBatchEdit {
            expected_text: "keep".into(),
            replacement: "changed".into(),
        }];
        assert!(super::apply_exact_text_edits("keep(); keep();", &ambiguous).is_err());
        let overlapping = vec![super::CreatePatchBatchEdit {
            expected_text: "aa".into(),
            replacement: "b".into(),
        }];
        assert!(super::apply_exact_text_edits("aaa", &overlapping).is_err());

        let missing = vec![super::CreatePatchBatchEdit {
            expected_text: "missing".into(),
            replacement: "changed".into(),
        }];
        assert!(super::apply_exact_text_edits(current, &missing).is_err());
    }

    #[tokio::test]
    async fn atomic_patch_replace_and_hash_guard_restore_files() {
        let directory = std::env::temp_dir().join(format!("crai-patch-test-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory)
            .await
            .expect("create test directory");
        let path = directory.join("target.rs");
        tokio::fs::write(&path, b"original")
            .await
            .expect("write original file");

        atomic_replace(&path, b"proposed")
            .await
            .expect("atomic replacement");
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"proposed");

        let refused = restore_file_if_hash_matches(&path, "not-the-current-hash", b"original")
            .await
            .expect("hash mismatch should be a safe refusal");
        assert!(!refused);
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"proposed");

        let proposed_hash = crate::patch_engine::sha256_hex(b"proposed");
        let restored = restore_file_if_hash_matches(&path, &proposed_hash, b"original")
            .await
            .expect("restore original file");
        assert!(restored);
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"original");

        tokio::fs::remove_dir_all(&directory)
            .await
            .expect("remove test directory");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn project_patch_rejects_windows_symlink_escape() {
        use std::os::windows::fs::symlink_dir;

        let directory =
            std::env::temp_dir().join(format!("crai-windows-symlink-test-{}", Uuid::new_v4()));
        let root = directory.join("project");
        let outside = directory.join("outside");
        tokio::fs::create_dir_all(&root).await.unwrap();
        tokio::fs::create_dir_all(&outside).await.unwrap();
        tokio::fs::write(outside.join("secret.txt"), b"outside")
            .await
            .unwrap();

        let link = root.join("escape");
        if let Err(error) = symlink_dir(&outside, &link) {
            let _ = tokio::fs::remove_dir_all(&directory).await;
            if error.kind() == std::io::ErrorKind::PermissionDenied {
                eprintln!("SKIP: Windows symlink privilege is unavailable: {error}");
                return;
            }
            panic!("failed to create Windows directory symlink: {error}");
        }

        let result = project_patch_file(root.to_str().unwrap(), "escape").await;
        assert!(
            result.is_err(),
            "a Windows symlink resolving outside the project must be rejected"
        );
        assert_eq!(
            tokio::fs::read(outside.join("secret.txt")).await.unwrap(),
            b"outside"
        );
        tokio::fs::remove_dir_all(&directory).await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn project_patch_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;
        let directory = std::env::temp_dir().join(format!("crai-symlink-test-{}", Uuid::new_v4()));
        let root = directory.join("project");
        let outside = directory.join("outside.txt");
        tokio::fs::create_dir_all(&root).await.unwrap();
        tokio::fs::write(&outside, b"outside").await.unwrap();
        symlink(&outside, root.join("escape.txt")).unwrap();
        let result = project_patch_file(root.to_str().unwrap(), "escape.txt").await;
        assert!(
            result.is_err(),
            "a symlink resolving outside the project must be rejected"
        );
        assert_eq!(tokio::fs::read(&outside).await.unwrap(), b"outside");
        tokio::fs::remove_dir_all(&directory).await.unwrap();
    }

    #[tokio::test]
    async fn batch_apply_preflight_is_all_or_none_when_later_file_is_stale() {
        let directory =
            std::env::temp_dir().join(format!("crai-batch-preflight-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.unwrap();
        let first = directory.join("first.rs");
        let second = directory.join("second.rs");
        tokio::fs::write(&first, b"first-original").await.unwrap();
        tokio::fs::write(&second, b"second-modified-externally")
            .await
            .unwrap();

        let first_current = tokio::fs::read(&first).await.unwrap();
        let second_current = tokio::fs::read(&second).await.unwrap();
        let first_expected = crate::patch_engine::sha256_hex(b"first-original");
        let second_expected = crate::patch_engine::sha256_hex(b"second-original");
        let first_proposed = crate::patch_engine::sha256_hex(b"first-proposed");
        let second_proposed = crate::patch_engine::sha256_hex(b"second-proposed");
        let preflight = [
            BatchApplyPreflight {
                current: &first_current,
                expected_hash: &first_expected,
                original: "first-original",
                proposed: "first-proposed",
                proposed_hash: &first_proposed,
            },
            BatchApplyPreflight {
                current: &second_current,
                expected_hash: &second_expected,
                original: "second-original",
                proposed: "second-proposed",
                proposed_hash: &second_proposed,
            },
        ];
        assert!(batch_apply_preflight_matches(&preflight[0]));
        assert!(!batch_apply_preflight_matches(&preflight[1]));
        assert!(!batch_apply_preflight_all_match(&preflight));
        assert_eq!(
            tokio::fs::read(&first).await.unwrap(),
            b"first-original",
            "no file may be written before every preflight succeeds",
        );
        assert_eq!(
            tokio::fs::read(&second).await.unwrap(),
            b"second-modified-externally"
        );
        tokio::fs::remove_dir_all(&directory).await.unwrap();
    }

    #[test]
    fn batch_rollback_refuses_changed_file_or_tampered_stored_hashes() {
        let original = "original";
        let proposed = "proposed";
        let expected = crate::patch_engine::sha256_hex(original.as_bytes());
        let proposed_hash = crate::patch_engine::sha256_hex(proposed.as_bytes());
        assert_eq!(
            batch_rollback_preflight_state(
                proposed.as_bytes(),
                &proposed_hash,
                original,
                &expected,
                proposed,
                &proposed_hash,
            ),
            Some(false),
            "the applied content still needs restoration"
        );
        assert_eq!(
            batch_rollback_preflight_state(
                original.as_bytes(),
                &proposed_hash,
                original,
                &expected,
                proposed,
                &proposed_hash,
            ),
            Some(true),
            "an exact original hash indicates a prior interrupted rollback step"
        );
        assert!(batch_rollback_preflight_state(
            proposed.as_bytes(),
            &proposed_hash,
            original,
            &expected,
            proposed,
            &proposed_hash,
        )
        .is_some());
        assert!(batch_rollback_preflight_state(
            original.as_bytes(),
            &proposed_hash,
            original,
            &expected,
            proposed,
            &proposed_hash,
        )
        .is_some());
        assert!(!batch_rollback_preflight_state(
            b"external",
            &proposed_hash,
            original,
            &expected,
            proposed,
            &proposed_hash,
        )
        .is_some());
        assert!(!batch_rollback_preflight_state(
            proposed.as_bytes(),
            "wrong-hash",
            original,
            &expected,
            proposed,
            &proposed_hash,
        )
        .is_some());
        assert!(!batch_rollback_preflight_state(
            proposed.as_bytes(),
            &proposed_hash,
            "tampered",
            &expected,
            proposed,
            &proposed_hash,
        )
        .is_some());
    }

    #[tokio::test]
    async fn patch_lock_contention_allows_exactly_one_owner() {
        let path = std::env::temp_dir().join(format!("crai-lock-test-{}.db", Uuid::new_v4()));
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE project_patch_proposals (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, status TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE project_patch_locks (proposal_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, operation TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO project_patch_proposals (id, project_id, status) VALUES ('patch-1', 'project-1', 'approved')")
            .execute(&pool).await.unwrap();
        let (left, right) = tokio::join!(
            insert_patch_lock(&pool, "project-1", "patch-1", "apply", "approved"),
            insert_patch_lock(&pool, "project-1", "patch-1", "apply", "approved"),
        );
        let acquired = [left.unwrap(), right.unwrap()]
            .into_iter()
            .filter(|value| *value)
            .count();
        assert_eq!(
            acquired, 1,
            "the unique proposal lock must have exactly one winner"
        );
        pool.close().await;
        let _ = tokio::fs::remove_file(path).await;
    }

    #[test]
    fn project_conversations_are_always_archive_owned() {
        assert!(!project_conversation_is_archived(None, None));
        assert!(!project_conversation_is_archived(None, Some(false)));
        assert!(project_conversation_is_archived(None, Some(true)));
        assert!(project_conversation_is_archived(Some("project-1"), None));
        assert!(project_conversation_is_archived(
            Some("project-1"),
            Some(false)
        ));
        assert!(project_conversation_is_archived(
            Some("project-1"),
            Some(true)
        ));
    }

    #[tokio::test]
    async fn archive_restore_never_detaches_a_project_conversation() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("create in-memory test database");
        sqlx::query("CREATE TABLE conversations (id TEXT PRIMARY KEY, project_id TEXT, is_archived INTEGER NOT NULL, updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)")
            .execute(&pool).await.expect("create conversations table");
        sqlx::query("INSERT INTO conversations (id, project_id, is_archived) VALUES ('personal', NULL, 1), ('project', 'project-1', 1)")
            .execute(&pool).await.expect("insert archive fixtures");

        let personal = sqlx::query(RESTORE_ARCHIVE_SQL)
            .bind("personal")
            .execute(&pool)
            .await
            .unwrap();
        let project = sqlx::query(RESTORE_ARCHIVE_SQL)
            .bind("project")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(personal.rows_affected(), 1);
        assert_eq!(project.rows_affected(), 0);
        let project_archived: i64 =
            sqlx::query_scalar("SELECT is_archived FROM conversations WHERE id = 'project'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(project_archived, 1);
        pool.close().await;
    }

    #[test]
    fn project_file_paths_must_be_normalized_and_relative() {
        assert!(valid_relative_file_path("src/main.rs"));
        assert!(valid_relative_file_path("assets/characters/hero.py"));
        assert!(!valid_relative_file_path(""));
        assert!(!valid_relative_file_path("../secrets.txt"));
        assert!(!valid_relative_file_path("src/../secrets.txt"));
        assert!(!valid_relative_file_path("/etc/passwd"));
        assert!(!valid_relative_file_path("C:/Windows/win.ini"));
        assert!(!valid_relative_file_path("src\\\\main.rs"));
    }

    #[test]
    fn task_status_supports_user_verification_lifecycle() {
        for status in [
            "planned",
            "in_progress",
            "blocked",
            "failed",
            "implemented",
            "awaiting_user_verification",
            "verified",
            "completed",
            "cancelled",
        ] {
            assert!(valid_task_status(status), "status {status}");
        }
        assert!(!valid_task_status("approved"));
        assert!(!valid_task_status("executed"));
    }

    #[test]
    fn task_transitions_follow_backend_allowlist_including_failed_retry() {
        let cases: &[(&str, &[&str])] = &[
            ("planned", &["in_progress", "blocked", "cancelled"]),
            (
                "in_progress",
                &["blocked", "failed", "implemented", "cancelled"],
            ),
            ("blocked", &["in_progress", "cancelled"]),
            ("failed", &["in_progress", "cancelled"]),
            (
                "implemented",
                &["awaiting_user_verification", "in_progress", "blocked"],
            ),
            (
                "awaiting_user_verification",
                &["verified", "implemented", "blocked"],
            ),
            ("verified", &["completed", "implemented"]),
            ("completed", &[]),
            ("cancelled", &[]),
        ];
        for (current, expected) in cases {
            assert_eq!(
                allowed_task_transitions(current),
                *expected,
                "current status: {current}"
            );
            for next in *expected {
                assert!(valid_task_transition(current, next), "{current} -> {next}");
            }
        }
        assert!(valid_task_transition("failed", "in_progress"));
        assert!(valid_task_transition("failed", "cancelled"));
        assert!(!valid_task_transition("failed", "completed"));
        assert!(!valid_task_transition("planned", "completed"));
        assert!(!valid_task_transition("completed", "in_progress"));
        assert!(!valid_task_transition("cancelled", "planned"));
    }

    #[test]
    fn verification_evidence_must_be_non_empty_and_bounded() {
        assert!(!valid_verification_evidence(""));
        assert!(!valid_verification_evidence("  "));
        assert!(valid_verification_evidence("cargo test: 42 passed"));
        assert!(valid_verification_evidence(&"x".repeat(16_384)));
        assert!(!valid_verification_evidence(&"x".repeat(16_385)));
    }

    #[test]
    fn task_title_accepts_200_korean_characters() {
        assert!(valid_task_title(&"\u{AC00}".repeat(200)));
    }

    #[test]
    fn task_title_rejects_more_than_200_characters() {
        assert!(!valid_task_title(&"\u{AC00}".repeat(201)));
    }

    #[test]
    fn task_title_rejects_empty_or_whitespace_only_values() {
        assert!(!valid_task_title(""));
        assert!(!valid_task_title("   \t\n"));
    }
}

#[derive(Deserialize)]
pub struct TaskScheduleRequest {
    pub priority: Option<i64>,
    pub depends_on: Option<Vec<String>>,
}

/// Stores scheduling metadata in details_json to remain compatible with existing databases.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduleProjectTaskCommand {
    pub project_id: String,
    pub task_id: String,
    pub priority: i64,
    pub dependencies: Vec<String>,
}

pub async fn schedule_project_task_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &ScheduleProjectTaskCommand,
) -> Result<Value, String> {
    let rows =
        sqlx::query("SELECT id, status, details_json FROM project_tasks WHERE project_id = ?")
            .bind(&command.project_id)
            .fetch_all(&mut *connection)
            .await
            .map_err(|error| format!("Task dependency graph lookup failed: {error}"))?;
    let mut tasks = std::collections::BTreeMap::<String, (String, Value)>::new();
    for row in rows {
        let id: String = row.get("id");
        let status: String = row.get("status");
        let details: Option<String> = row.get("details_json");
        let value = details
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .unwrap_or_else(|| json!({}));
        tasks.insert(id, (status, value));
    }
    let Some((_, current_details)) = tasks.get(&command.task_id) else {
        return Err("TASK_NOT_FOUND: Project task not found".into());
    };
    for dependency in &command.dependencies {
        if !tasks.contains_key(dependency) {
            return Err(format!(
                "DEPENDENCY_NOT_FOUND: Dependency task {dependency} does not exist in this project"
            ));
        }
    }
    let mut graph = std::collections::BTreeMap::<String, Vec<String>>::new();
    for (id, (_, details)) in &tasks {
        let deps = details
            .get("depends_on")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        graph.insert(id.clone(), deps);
    }
    graph.insert(command.task_id.clone(), command.dependencies.clone());
    let mut visiting = std::collections::BTreeSet::new();
    let mut visited = std::collections::BTreeSet::new();
    let mut stack = vec![(command.task_id.clone(), false)];
    while let Some((node, exiting)) = stack.pop() {
        if exiting {
            visiting.remove(&node);
            visited.insert(node);
            continue;
        }
        if visited.contains(&node) {
            continue;
        }
        if !visiting.insert(node.clone()) {
            return Err("TASK_DEPENDENCY_CYCLE: Task dependency cycle detected".into());
        }
        stack.push((node.clone(), true));
        if let Some(next) = graph.get(&node) {
            for child in next.iter().rev() {
                if visiting.contains(child) {
                    return Err("TASK_DEPENDENCY_CYCLE: Task dependency cycle detected".into());
                }
                if !visited.contains(child) {
                    stack.push((child.clone(), false));
                }
            }
        }
    }
    let mut details = current_details.clone();
    if !details.is_object() {
        details = json!({"user_details": details});
    }
    if let Some(object) = details.as_object_mut() {
        object.insert("priority".to_string(), json!(command.priority));
        object.insert("depends_on".to_string(), json!(command.dependencies));
    }
    let updated = sqlx::query("UPDATE project_tasks SET details_json = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ? AND project_id = ?")
        .bind(details.to_string()).bind(&command.task_id).bind(&command.project_id)
        .execute(&mut *connection).await
        .map_err(|error| format!("Task schedule update failed: {error}"))?;
    if updated.rows_affected() != 1 {
        return Err("TASK_NOT_FOUND: Project task disappeared during schedule update".into());
    }
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "task.scheduled",
        Some(&command.task_id),
        json!({"priority":command.priority,"depends_on":command.dependencies}),
    )
    .await
    .map_err(|error| format!("Task schedule audit append failed: {error}"))?;
    Ok(json!({
        "project_id":command.project_id,
        "task_id":command.task_id,
        "priority":command.priority,
        "depends_on":command.dependencies,
        "audit_recorded":true
    }))
}

pub async fn schedule_project_task(
    State(state): State<Arc<AppState>>,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(payload): Json<TaskScheduleRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let priority = payload.priority.unwrap_or(3);
    if !(1..=5).contains(&priority) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "priority must be between 1 (highest) and 5 (lowest)",
        ));
    }
    let dependencies = payload.depends_on.unwrap_or_default();
    if dependencies.len() > 100 || dependencies.iter().any(|id| id == &task_id) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "depends_on must contain at most 100 task IDs and cannot include itself",
        ));
    }
    let unique: std::collections::BTreeSet<&String> = dependencies.iter().collect();
    if unique.len() != dependencies.len() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "depends_on contains duplicate task IDs",
        ));
    }
    let command = ScheduleProjectTaskCommand {
        project_id,
        task_id,
        priority,
        dependencies,
    };
    let task = workspace_writer_task("workspace.task.schedule");
    let ticket = state
        .agent_writer
        .submit_schedule_project_task(&task, command)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let result = ticket.wait().await.map_err(|error| {
        let status = if error.contains("TASK_DEPENDENCY_CYCLE:") {
            StatusCode::CONFLICT
        } else if error.contains("TASK_NOT_FOUND:") {
            StatusCode::NOT_FOUND
        } else if error.contains("DEPENDENCY_NOT_FOUND:") {
            StatusCode::BAD_REQUEST
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        api_error(status, error)
    })?;
    Ok(Json(workspace_writer_result(result)?))
}

fn dependency_graph_missing_reference_count(
    graph: &std::collections::BTreeMap<String, Vec<String>>,
) -> usize {
    graph
        .values()
        .map(|dependencies| {
            let unique: std::collections::BTreeSet<&String> = dependencies.iter().collect();
            unique
                .into_iter()
                .filter(|dependency| !graph.contains_key(*dependency))
                .count()
        })
        .sum()
}

fn dependency_graph_has_cycle(graph: &std::collections::BTreeMap<String, Vec<String>>) -> bool {
    let mut indegree = std::collections::BTreeMap::<String, usize>::new();
    let mut dependents = std::collections::BTreeMap::<String, Vec<String>>::new();
    for id in graph.keys() {
        indegree.insert(id.clone(), 0);
    }
    for (task, dependencies) in graph {
        let unique: std::collections::BTreeSet<&String> = dependencies.iter().collect();
        for dependency in unique {
            if graph.contains_key(dependency) {
                *indegree.entry(task.clone()).or_default() += 1;
                dependents
                    .entry(dependency.clone())
                    .or_default()
                    .push(task.clone());
            }
        }
    }
    let mut queue: std::collections::VecDeque<String> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut visited = 0usize;
    while let Some(node) = queue.pop_front() {
        visited += 1;
        if let Some(children) = dependents.get(&node) {
            for child in children {
                if let Some(degree) = indegree.get_mut(child) {
                    *degree = degree.saturating_sub(1);
                    if *degree == 0 {
                        queue.push_back(child.clone());
                    }
                }
            }
        }
    }
    visited < graph.len()
}

pub async fn list_ready_project_tasks(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let mut states = std::collections::BTreeMap::<String, String>::new();
    let mut tasks = Vec::new();
    if let Some(pools)=state.postgres.as_ref() {
        let rows=sqlx::query(
            "SELECT id,title,status,details_json FROM agent.project_tasks WHERE project_id=$1"
        ).bind(&project_id).fetch_all(&pools.agent).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        for row in rows {
            let id:String=row.get("id"); let title:String=row.get("title"); let status:String=row.get("status");
            let details=row.get::<Option<Value>,_>("details_json").filter(Value::is_object).unwrap_or_else(||json!({}));
            states.insert(id.clone(),status.clone()); tasks.push((id,title,status,details));
        }
    } else {
        let rows=sqlx::query(
            "SELECT id,title,status,details_json FROM project_tasks WHERE project_id=?"
        ).bind(&project_id).fetch_all(&state.agent_db).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        for row in rows {
            let id:String=row.get("id"); let title:String=row.get("title"); let status:String=row.get("status");
            let details=row.get::<Option<String>,_>("details_json")
                .and_then(|raw|serde_json::from_str::<Value>(&raw).ok())
                .filter(Value::is_object).unwrap_or_else(||json!({}));
            states.insert(id.clone(),status.clone()); tasks.push((id,title,status,details));
        }
    }

    let mut ready = Vec::new();
    let mut blocked = Vec::new();
    let mut dependency_graph = std::collections::BTreeMap::<String, Vec<String>>::new();
    let mut pending_count = 0usize;
    for (id, title, status, details) in tasks {
        let dependencies: Vec<String> = details
            .get("depends_on")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        dependency_graph.insert(id.clone(), dependencies.clone());
        if status != "planned" && status != "in_progress" {
            continue;
        }
        pending_count += 1;
        let blocked_by: Vec<String> = dependencies
            .iter()
            .filter(|dependency| {
                states
                    .get(*dependency)
                    .is_none_or(|value| value != "completed" && value != "verified")
            })
            .cloned()
            .collect();
        if blocked_by.is_empty() {
            ready.push(json!({
                "id":id,"title":title,"status":status,
                "priority":details.get("priority").and_then(Value::as_i64).unwrap_or(3),
                "depends_on":dependencies
            }));
        } else {
            blocked.push(json!({
                "id":id,"title":title,"status":status,
                "priority":details.get("priority").and_then(Value::as_i64).unwrap_or(3),
                "depends_on":dependencies,"blocked_by":blocked_by
            }));
        }
    }
    ready.sort_by(|a, b| {
        a["priority"]
            .as_i64()
            .unwrap_or(3)
            .cmp(&b["priority"].as_i64().unwrap_or(3))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });
    blocked.sort_by(|a, b| {
        a["priority"]
            .as_i64()
            .unwrap_or(3)
            .cmp(&b["priority"].as_i64().unwrap_or(3))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });

    let cycle_detected = dependency_graph_has_cycle(&dependency_graph);
    let missing_dependency_count = dependency_graph_missing_reference_count(&dependency_graph);
    let active_dispatch_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_task_dispatches WHERE project_id=? AND status IN ('claimed','running')",
    ).bind(&project_id).fetch_one(&state.agent_db).await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let expired_lease_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_task_dispatches WHERE project_id=? AND status IN ('claimed','running') AND lease_expires_at_unix < CAST(strftime('%s','now') AS INTEGER)",
    ).bind(&project_id).fetch_one(&state.agent_db).await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let stalled = pending_count > 0 && ready.is_empty() && active_dispatch_count == 0;
    let health = if cycle_detected {
        "dependency_cycle_detected"
    } else if expired_lease_count > 0 {
        "lease_recovery_required"
    } else if missing_dependency_count > 0 {
        "missing_dependencies"
    } else if stalled {
        "dependency_stall_or_manual_gate"
    } else {
        "healthy_or_idle"
    };
    let deadlock_suspected = cycle_detected;
    Ok(Json(json!({
        "project_id":project_id,
        "ready_tasks":ready,
        "ready_count":ready.len(),
        "blocked_tasks":blocked,
        "blocked_count":blocked.len(),
        "scheduler_health":{
            "state":health,
            "pending_tasks":pending_count,
            "active_dispatches":active_dispatch_count,
            "expired_leases":expired_lease_count,
            "dependency_cycle_detected":cycle_detected,
            "missing_dependency_references":missing_dependency_count,
            "deadlock_suspected":deadlock_suspected,
            "deadlock_scope":"dependency_graph_only",
            "runtime_lock_deadlock_detection":"trace_analysis_available_instrumentation_not_automatic",
            "runtime_lock_trace_endpoint":"/api/runtime/locks/analyze",
            "interpretation":"A blocked dependency graph without active dispatches is a stall candidate, not proof of a runtime mutex deadlock."
        }
    })))
}

#[derive(Deserialize)]
pub struct RecoverPatchLockRequest {
    /// Operator assertion that the process which owned this lock is no longer running.
    pub confirm_process_stopped: bool,
}

pub async fn inspect_patch_recovery(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let rows = sqlx::query(
        "SELECT l.proposal_id, l.operation, l.created_at, p.path, p.status,
                p.expected_sha256, p.proposed_sha256, pr.root_path
         FROM project_patch_locks l
         JOIN project_patch_proposals p ON p.id = l.proposal_id AND p.project_id = l.project_id
         JOIN projects pr ON pr.id = l.project_id
         WHERE l.project_id = ? ORDER BY l.created_at",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut items = Vec::new();
    for row in rows {
        let patch_id: String = row.get("proposal_id");
        let path: String = row.get("path");
        let root: Option<String> = row.get("root_path");
        let expected: String = row.get("expected_sha256");
        let proposed: String = row.get("proposed_sha256");
        let status: String = row.get("status");
        let created_at: String = row.get("created_at");
        let operation: String = row.get("operation");
        let file_state = if let Some(root) = root {
            match project_patch_file(&root, &path).await {
                Ok(file) => match tokio::fs::read(file).await {
                    Ok(bytes) => {
                        let hash = patch_engine::sha256_hex(&bytes);
                        if hash == expected {
                            "original"
                        } else if hash == proposed {
                            "proposed"
                        } else {
                            "diverged"
                        }
                    }
                    Err(_) => "unreadable",
                },
                Err(_) => "unavailable",
            }
        } else {
            "project_disconnected"
        };
        items.push(json!({
            "patch_id":patch_id,"operation":operation,"created_at":created_at,
            "proposal_status":status,"file_state":file_state,
            "recovery_action_required":true
        }));
    }
    Ok(Json(
        json!({"project_id":project_id,"active_or_stale_locks":items,
        "note":"Inspection is read-only. A lock is never cleared automatically."}),
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoverPatchLockCommand {
    pub project_id: String,
    pub patch_id: String,
    pub outcome: String,
    pub actual_hash: String,
    pub proposed_hash: String,
    pub path: String,
}

pub async fn recover_patch_lock_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &RecoverPatchLockCommand,
) -> Result<Value, String> {
    if command.outcome == "reconciled_applied" {
        let update = sqlx::query(
            "UPDATE project_patch_proposals SET status = 'applied', applied_sha256 = ?, updated_at = CURRENT_TIMESTAMP
             WHERE id = ? AND project_id = ? AND status = 'approved' AND proposed_sha256 = ?",
        )
        .bind(&command.actual_hash).bind(&command.patch_id)
        .bind(&command.project_id).bind(&command.proposed_hash)
        .execute(&mut *connection).await
        .map_err(|error| format!("Patch recovery proposal update failed: {error}"))?;
        if update.rows_affected() != 1 {
            return Err("PATCH_STATE_CONFLICT: Proposal state changed during recovery".into());
        }
    }
    let deleted =
        sqlx::query("DELETE FROM project_patch_locks WHERE proposal_id = ? AND project_id = ?")
            .bind(&command.patch_id)
            .bind(&command.project_id)
            .execute(&mut *connection)
            .await
            .map_err(|error| format!("Patch recovery lock deletion failed: {error}"))?;
    if deleted.rows_affected() != 1 {
        return Err("PATCH_LOCK_CONFLICT: Patch lock changed during recovery".into());
    }
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch_lock.recovered",
        Some(&command.patch_id),
        json!({
            "recovery":command.outcome,
            "file_sha256":command.actual_hash,
            "path":command.path
        }),
    )
    .await
    .map_err(|error| format!("Patch recovery audit append failed: {error}"))?;
    Ok(json!({
        "project_id":command.project_id,
        "patch_id":command.patch_id,
        "recovery":command.outcome,
        "file_sha256":command.actual_hash,
        "status":"recovered",
        "audit_recorded":true
    }))
}

pub async fn recover_patch_lock(
    State(state): State<Arc<AppState>>,
    Path((project_id, patch_id)): Path<(String, String)>,
    Json(payload): Json<RecoverPatchLockRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !payload.confirm_process_stopped {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Explicit confirmation that the lock owner has stopped is required",
        ));
    }
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let row = if let Some(pools)=state.postgres.as_ref() {
        sqlx::query(
            "SELECT l.created_at,p.path,p.status,p.expected_sha256,p.proposed_sha256,
                    p.original_content,p.proposed_content,pr.root_path,
                    (l.created_at < now()-interval '5 minutes') AS stale
             FROM agent.project_patch_locks l
             JOIN agent.project_patch_proposals p ON p.id=l.proposal_id AND p.project_id=l.project_id
             JOIN agent.projects pr ON pr.id=l.project_id
             WHERE l.proposal_id=$1 AND l.project_id=$2"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&pools.agent).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
    } else {
        sqlx::query(
            "SELECT l.created_at,p.path,p.status,p.expected_sha256,p.proposed_sha256,
                    p.original_content,p.proposed_content,pr.root_path
             FROM project_patch_locks l
             JOIN project_patch_proposals p ON p.id=l.proposal_id AND p.project_id=l.project_id
             JOIN projects pr ON pr.id=l.project_id
             WHERE l.proposal_id=? AND l.project_id=?"
        ).bind(&patch_id).bind(&project_id).fetch_optional(&state.agent_db).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
    }.ok_or_else(||api_error(StatusCode::NOT_FOUND,"Patch lock not found"))?;
    let stale:bool=if state.postgres.is_some() {
        row.get("stale")
    } else {
        let created_at:String=row.get("created_at");
        sqlx::query_scalar("SELECT CASE WHEN ? < datetime('now','-5 minutes') THEN 1 ELSE 0 END")
            .bind(created_at).fetch_one(&state.agent_db).await
            .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))? == 1
    };
    if !stale {
        return Err(api_error(StatusCode::CONFLICT,
            "Patch lock is newer than five minutes; recovery is refused"));
    }
    let root: Option<String> = row.get("root_path");
    let root =
        root.ok_or_else(|| api_error(StatusCode::CONFLICT, "Project directory is disconnected"))?;
    let path: String = row.get("path");
    let file = project_patch_file(&root, &path).await?;
    let bytes = tokio::fs::read(&file)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let actual_hash = patch_engine::sha256_hex(&bytes);
    let proposed: String = row.get("proposed_sha256");
    let status: String = row.get("status");
    let outcome = if status == "approved" && actual_hash == row.get::<String, _>("expected_sha256")
    {
        "released_without_file_change"
    } else if status == "approved" && actual_hash == proposed {
        "reconciled_applied"
    } else if status != "approved" {
        "released_terminal_proposal"
    } else {
        return Err(api_error(StatusCode::CONFLICT, "File content diverged from both stored original and proposed hashes; manual recovery required"));
    };
    let command = RecoverPatchLockCommand {
        project_id,
        patch_id,
        outcome: outcome.to_owned(),
        actual_hash,
        proposed_hash: proposed,
        path,
    };
    if let Some(pools)=state.postgres.as_ref() {
        let mut tx=pools.agent.begin().await
            .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if outcome=="reconciled_applied" {
            let updated=sqlx::query(
                "UPDATE agent.project_patch_proposals SET status='applied',applied_sha256=$1,updated_at=now()
                 WHERE id=$2 AND project_id=$3 AND status='approved' AND proposed_sha256=$4"
            ).bind(&actual_hash).bind(&patch_id).bind(&project_id).bind(&proposed)
             .execute(&mut *tx).await
             .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            if updated.rows_affected()!=1 {
                return Err(api_error(StatusCode::CONFLICT,"Proposal state changed during recovery"));
            }
        }
        let deleted=sqlx::query(
            "DELETE FROM agent.project_patch_locks WHERE proposal_id=$1 AND project_id=$2"
        ).bind(&patch_id).bind(&project_id).execute(&mut *tx).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if deleted.rows_affected()!=1 {
            return Err(api_error(StatusCode::CONFLICT,"Patch lock changed during recovery"));
        }
        crate::postgres_integrity::append_project_audit(
            &mut *tx,&project_id,"patch_lock.recovered",Some(&patch_id),"local_user",
            json!({"recovery":outcome,"file_sha256":actual_hash,"path":path}),
            chrono::Utc::now().timestamp()
        ).await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        tx.commit().await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({
            "project_id":project_id,"patch_id":patch_id,"recovery":outcome,
            "file_sha256":actual_hash,"status":"recovered","audit_recorded":true
        })));
    }
    let task = workspace_writer_task("workspace.patch_lock.recover");
    let ticket = state.agent_writer.submit_recover_patch_lock_task(&task, command)
        .await.map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;

    let result = ticket.wait().await.map_err(|error| {
        if error.contains("PATCH_STATE_CONFLICT:") || error.contains("PATCH_LOCK_CONFLICT:") {
            api_error(StatusCode::CONFLICT, error)
        } else {
            api_error(StatusCode::INTERNAL_SERVER_ERROR, error)
        }
    })?;
    Ok(Json(workspace_writer_result(result)?))
}

#[derive(Clone, Deserialize, Serialize)]
pub struct CreatePatchBatchItem {
    pub path: String,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub proposed_content: Option<String>,
    #[serde(default)]
    pub edits: Option<Vec<CreatePatchBatchEdit>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePatchBatchEdit {
    pub expected_text: String,
    pub replacement: String,
}

fn apply_exact_text_edits(current: &str, edits: &[CreatePatchBatchEdit]) -> Result<String, String> {
    if edits.is_empty() || edits.len() > 50 {
        return Err("A text-edit patch requires 1-50 exact replacements".into());
    }
    let mut proposed = current.to_string();
    for (index, edit) in edits.iter().enumerate() {
        if edit.expected_text.is_empty()
            || edit.expected_text.len() > 64 * 1024
            || edit.replacement.len() > 64 * 1024
        {
            return Err(format!(
                "Text edit {} has an empty or oversized match/replacement",
                index + 1
            ));
        }
        let Some(start) = proposed.find(&edit.expected_text) else {
            return Err(format!(
                "Text edit {} could not find its exact expected_text",
                index + 1
            ));
        };
        let next_character = proposed[start..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        if proposed[start + next_character..].contains(&edit.expected_text) {
            return Err(format!(
                "Text edit {} is ambiguous because expected_text occurs more than once",
                index + 1
            ));
        }
        proposed.replace_range(start..start + edit.expected_text.len(), &edit.replacement);
        if proposed.len() > patch_engine::MAX_PATCH_BYTES {
            return Err("Edited file exceeds the 1 MiB patch limit".into());
        }
    }
    Ok(proposed)
}

fn rejected_patch_fingerprint_matches(
    current: &[(String, String, String)],
    rejected: &std::collections::BTreeSet<(String, String, String)>,
) -> bool {
    !current.is_empty() && current.iter().all(|entry| rejected.contains(entry))
}

fn patch_batch_idempotency_hash(
    title: &str,
    task_id: Option<&str>,
    files: &[CreatePatchBatchItem],
) -> Result<String, String> {
    let canonical =
        serde_json::to_vec(&(title, task_id, files)).map_err(|error| error.to_string())?;
    Ok(patch_engine::sha256_hex(&canonical))
}

async fn existing_agent_patch_batch_response(
    state: &AppState,
    project_id: &str,
    key: &str,
    expected_hash: &str,
) -> Result<Option<Value>, (StatusCode, Json<Value>)> {
    let (existing,existing_files)=if let Some(pools)=state.postgres.as_ref() {
        let row=sqlx::query(
            "SELECT id,task_id,title,status,file_count::bigint AS file_count,total_bytes,agent_action_hash,impact_analysis_json
             FROM agent.project_patch_batches WHERE project_id=$1 AND agent_action_key=$2"
        ).bind(project_id).bind(key).fetch_optional(&pools.agent).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let Some(row)=row else{return Ok(None)};
        let id:String=row.get("id");
        let files=sqlx::query(
            "SELECT p.id,p.path,p.expected_sha256,p.proposed_sha256,p.unified_diff,p.status
             FROM agent.project_patch_batch_items i
             JOIN agent.project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=$1 ORDER BY i.ordinal"
        ).bind(&id).fetch_all(&pools.agent).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        (row,files)
    } else {
        let row=sqlx::query(
            "SELECT id,task_id,title,status,file_count,total_bytes,agent_action_hash,impact_analysis_json
             FROM project_patch_batches WHERE project_id=? AND agent_action_key=?"
        ).bind(project_id).bind(key).fetch_optional(&state.agent_db).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let Some(row)=row else{return Ok(None)};
        let id:String=row.get("id");
        let files=sqlx::query(
            "SELECT p.id,p.path,p.expected_sha256,p.proposed_sha256,p.unified_diff,p.status
             FROM project_patch_batch_items i JOIN project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=? ORDER BY i.ordinal"
        ).bind(&id).fetch_all(&state.agent_db).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        (row,files)
    };
    let stored_hash:Option<String>=existing.get("agent_action_hash");
    if stored_hash.as_deref()!=Some(expected_hash) {
        return Err(api_error(StatusCode::CONFLICT,
            "Agent action idempotency key was already used with a different patch payload"));
    }
    let id:String=existing.get("id");
    let status:String=existing.get("status");
    let files:Vec<Value>=existing_files.into_iter().map(|row|json!({
        "patch_id":row.get::<String,_>("id"),
        "path":row.get::<String,_>("path"),
        "expected_sha256":row.get::<String,_>("expected_sha256"),
        "proposed_sha256":row.get::<String,_>("proposed_sha256"),
        "unified_diff":row.get::<String,_>("unified_diff"),
        "status":row.get::<String,_>("status")
    })).collect();
    let impact=existing.try_get::<Value,_>("impact_analysis_json")
        .or_else(|_|serde_json::from_str::<Value>(&existing.get::<String,_>("impact_analysis_json")))
        .unwrap_or_else(|_|json!({}));
    Ok(Some(json!({
        "batch_id":id,"project_id":project_id,
        "task_id":existing.get::<Option<String>,_>("task_id"),
        "title":existing.get::<String,_>("title"),
        "status":status,
        "file_count":existing.get::<i64,_>("file_count"),
        "total_bytes":existing.get::<i64,_>("total_bytes"),
        "files":files,"impact_analysis":impact,
        "audit_recorded":false,"approval_required":status=="proposed",
        "awaiting_apply":status=="approved","applied":status=="applied",
        "idempotent_replay":true
    })))
}

#[derive(Deserialize)]
pub struct CreatePatchBatch {
    pub title: String,
    pub task_id: Option<String>,
    pub files: Vec<CreatePatchBatchItem>,
    #[serde(default)]
    pub agent_action_key: Option<String>,
}

/// Creates one review unit containing multiple file proposals. Proposal creation
/// is transactional: either every file diff is persisted or none is.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchBatchProposalRecord {
    pub id: String,
    pub ordinal: usize,
    pub path: String,
    pub expected_sha256: String,
    pub proposed_sha256: String,
    pub original_content: String,
    pub proposed_content: String,
    pub unified_diff: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchBatchCreateCommand {
    pub batch_id: String,
    pub project_id: String,
    pub task_id: Option<String>,
    pub title: String,
    pub file_count: usize,
    pub total_bytes: usize,
    pub agent_action_key: Option<String>,
    pub idempotency_hash: Option<String>,
    pub impact_analysis: Value,
    pub proposals: Vec<PatchBatchProposalRecord>,
}

pub async fn create_patch_batch_postgres_in_transaction(
    connection: &mut sqlx::PgConnection,
    command: &PatchBatchCreateCommand,
) -> Result<Value, String> {
    let inserted = sqlx::query(
        "INSERT INTO agent.project_patch_batches
         (id,project_id,task_id,title,status,file_count,total_bytes,agent_action_key,agent_action_hash,impact_analysis_json)
         VALUES($1,$2,$3,$4,'proposed',$5,$6,$7,$8,$9)
         ON CONFLICT DO NOTHING"
    ).bind(&command.batch_id).bind(&command.project_id).bind(&command.task_id)
     .bind(&command.title).bind(command.file_count as i32).bind(command.total_bytes as i64)
     .bind(&command.agent_action_key).bind(&command.idempotency_hash)
     .bind(&command.impact_analysis)
     .execute(&mut *connection).await
     .map_err(|error| format!("PostgreSQL Patch Batch insert failed: {error}"))?;
    if inserted.rows_affected()==0 {
        if let (Some(key),Some(expected_hash))=(command.agent_action_key.as_deref(),command.idempotency_hash.as_deref()) {
            let existing_hash: Option<String> = sqlx::query_scalar(
                "SELECT agent_action_hash FROM agent.project_patch_batches WHERE project_id=$1 AND agent_action_key=$2"
            ).bind(&command.project_id).bind(key).fetch_optional(&mut *connection).await
             .map_err(|error| format!("Patch Batch idempotency lookup failed: {error}"))?;
            if existing_hash.as_deref()==Some(expected_hash) {
                return Err("PATCH_BATCH_IDEMPOTENCY_REPLAY: matching action already committed".into());
            }
        }
        return Err("PATCH_BATCH_CONFLICT: Patch Batch insert conflicted".into());
    }
    if let Some(action_key)=command.agent_action_key.as_deref() {
        if let Some((run_id,_))=action_key.split_once(':') {
            let rows=sqlx::query(
                "SELECT p.path,p.expected_sha256,p.proposed_sha256
                 FROM agent.agent_run_patch_batches l
                 JOIN agent.project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
                 JOIN agent.project_patch_batch_items i ON i.batch_id=b.id
                 JOIN agent.project_patch_proposals p ON p.id=i.proposal_id
                 WHERE l.run_id=$1 AND l.project_id=$2 AND b.status='rejected'"
            ).bind(run_id).bind(&command.project_id).fetch_all(&mut *connection).await
             .map_err(|error|format!("Rejected patch fingerprint lookup failed: {error}"))?;
            let rejected:std::collections::BTreeSet<(String,String,String)>=rows.into_iter()
                .map(|r|(r.get("path"),r.get("expected_sha256"),r.get("proposed_sha256"))).collect();
            let current:Vec<(String,String,String)>=command.proposals.iter()
                .map(|p|(p.path.clone(),p.expected_sha256.clone(),p.proposed_sha256.clone())).collect();
            if rejected_patch_fingerprint_matches(&current,&rejected) {
                return Err("PATCH_BATCH_REJECTED_FINGERPRINT: identical rejected file changes cannot be proposed again".into());
            }
        }
    }
    let mut previews=Vec::with_capacity(command.proposals.len());
    for proposal in &command.proposals {
        sqlx::query(
            "INSERT INTO agent.project_patch_proposals
             (id,project_id,path,expected_sha256,proposed_sha256,original_content,proposed_content,unified_diff,status)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,'proposed')"
        ).bind(&proposal.id).bind(&command.project_id).bind(&proposal.path)
         .bind(&proposal.expected_sha256).bind(&proposal.proposed_sha256)
         .bind(&proposal.original_content).bind(&proposal.proposed_content).bind(&proposal.unified_diff)
         .execute(&mut *connection).await
         .map_err(|error| format!("Patch Batch proposal insert failed: {error}"))?;
        sqlx::query(
            "INSERT INTO agent.project_patch_batch_items(batch_id,proposal_id,ordinal) VALUES($1,$2,$3)"
        ).bind(&command.batch_id).bind(&proposal.id).bind(proposal.ordinal as i32)
         .execute(&mut *connection).await
         .map_err(|error| format!("Patch Batch item insert failed: {error}"))?;
        sqlx::query(
            "INSERT INTO agent.project_patch_events
             (id,proposal_id,project_id,event_type,from_status,to_status,actor)
             VALUES($1,$2,$3,'created',NULL,'proposed','agent')"
        ).bind(Uuid::new_v4().to_string()).bind(&proposal.id).bind(&command.project_id)
         .execute(&mut *connection).await
         .map_err(|error| format!("Patch proposal event insert failed: {error}"))?;
        previews.push(json!({
            "patch_id":proposal.id,"path":proposal.path,
            "expected_sha256":proposal.expected_sha256,
            "proposed_sha256":proposal.proposed_sha256,
            "unified_diff":proposal.unified_diff
        }));
    }
    // Persist the Agent Run link in the same transaction as the Batch and
    // proposal rows. The action key is emitted by Agent execution as
    // "{run_id}:{action_round}:{action_index}".
    if let Some(action_key)=command.agent_action_key.as_deref() {
        let parts:Vec<&str>=action_key.split(':').collect();
        if parts.len()==3 {
            if let (Ok(action_round),Ok(action_index))=(parts[1].parse::<i32>(),parts[2].parse::<i32>()) {
                if (1..=2).contains(&action_round) && action_index>=0 {
                    sqlx::query(
                        "INSERT INTO agent.agent_run_patch_batches
                         (run_id,project_id,batch_id,action_round,action_index,created_at_unix)
                         VALUES($1,$2,$3,$4,$5,$6)"
                    ).bind(parts[0]).bind(&command.project_id).bind(&command.batch_id)
                     .bind(action_round).bind(action_index).bind(chrono::Utc::now().timestamp())
                     .execute(&mut *connection).await
                     .map_err(|error|format!("Agent Run Patch Batch link insert failed: {error}"))?;
                }
            }
        }
    }
    crate::postgres_integrity::append_project_audit(
        connection,&command.project_id,"patch_batch.proposed",Some(&command.batch_id),"local_user",
        json!({"title":command.title,"file_count":previews.len(),"total_bytes":command.total_bytes}),
        chrono::Utc::now().timestamp()
    ).await.map_err(|error|format!("Patch Batch audit append failed: {error}"))?;
    Ok(json!({
        "batch_id":command.batch_id,"project_id":command.project_id,"task_id":command.task_id,
        "title":command.title,"status":"proposed","file_count":previews.len(),
        "total_bytes":command.total_bytes,"files":previews,
        "impact_analysis":command.impact_analysis,"audit_recorded":true,
        "approval_required":true,"applied":false,"idempotent_replay":false
    }))
}

pub async fn create_patch_batch_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &PatchBatchCreateCommand,
) -> Result<Value, String> {
    let inserted = sqlx::query(
        "INSERT OR IGNORE INTO project_patch_batches
         (id, project_id, task_id, title, status, file_count, total_bytes, agent_action_key, agent_action_hash)
         VALUES (?, ?, ?, ?, 'proposed', ?, ?, ?, ?)",
    )
    .bind(&command.batch_id).bind(&command.project_id).bind(&command.task_id)
    .bind(&command.title).bind(command.file_count as i64).bind(command.total_bytes as i64)
    .bind(&command.agent_action_key).bind(&command.idempotency_hash)
    .execute(&mut *connection).await
    .map_err(|error| format!("Patch Batch insert failed: {error}"))?;
    if inserted.rows_affected() == 0 {
        if let (Some(key), Some(expected_hash)) = (
            command.agent_action_key.as_deref(),
            command.idempotency_hash.as_deref(),
        ) {
            let existing_hash: Option<String> = sqlx::query_scalar(
                "SELECT agent_action_hash FROM project_patch_batches WHERE project_id=? AND agent_action_key=?",
            )
            .bind(&command.project_id).bind(key)
            .fetch_optional(&mut *connection).await
            .map_err(|error| format!("Patch Batch idempotency lookup failed: {error}"))?;
            if existing_hash.as_deref() == Some(expected_hash) {
                return Err(
                    "PATCH_BATCH_IDEMPOTENCY_REPLAY: matching action already committed".into(),
                );
            }
        }
        return Err("PATCH_BATCH_CONFLICT: Patch Batch insert was ignored without a matching idempotent action".into());
    }

    let mut previews = Vec::with_capacity(command.proposals.len());
    let mut current_fingerprint = Vec::with_capacity(command.proposals.len());
    for proposal in &command.proposals {
        sqlx::query("INSERT INTO project_patch_proposals (id, project_id, path, expected_sha256, proposed_sha256, original_content, proposed_content, unified_diff, status) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'proposed')")
            .bind(&proposal.id).bind(&command.project_id).bind(&proposal.path)
            .bind(&proposal.expected_sha256).bind(&proposal.proposed_sha256)
            .bind(&proposal.original_content).bind(&proposal.proposed_content)
            .bind(&proposal.unified_diff).execute(&mut *connection).await
            .map_err(|error| format!("Patch Batch proposal insert failed: {error}"))?;
        sqlx::query("INSERT INTO project_patch_batch_items (batch_id, proposal_id, ordinal) VALUES (?, ?, ?)")
            .bind(&command.batch_id).bind(&proposal.id).bind(proposal.ordinal as i64)
            .execute(&mut *connection).await
            .map_err(|error| format!("Patch Batch item insert failed: {error}"))?;
        current_fingerprint.push((
            proposal.path.clone(),
            proposal.expected_sha256.clone(),
            proposal.proposed_sha256.clone(),
        ));
        previews.push(json!({
            "patch_id":proposal.id,
            "path":proposal.path,
            "expected_sha256":proposal.expected_sha256,
            "proposed_sha256":proposal.proposed_sha256,
            "unified_diff":proposal.unified_diff
        }));
    }

    if let Some(action_key) = command.agent_action_key.as_deref() {
        if let Some((run_id, _)) = action_key.split_once(':') {
            let previous_rows = sqlx::query(
                "SELECT p.path,p.expected_sha256,p.proposed_sha256
                 FROM agent_run_patch_batches l
                 JOIN project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
                 JOIN project_patch_batch_items i ON i.batch_id=b.id
                 JOIN project_patch_proposals p ON p.id=i.proposal_id AND p.project_id=l.project_id
                 WHERE l.run_id=? AND l.project_id=? AND b.status='rejected'",
            )
            .bind(run_id)
            .bind(&command.project_id)
            .fetch_all(&mut *connection)
            .await
            .map_err(|error| format!("Rejected patch fingerprint lookup failed: {error}"))?;
            let rejected_fingerprints: std::collections::BTreeSet<(String, String, String)> =
                previous_rows
                    .into_iter()
                    .map(|row| {
                        (
                            row.get::<String, _>("path"),
                            row.get::<String, _>("expected_sha256"),
                            row.get::<String, _>("proposed_sha256"),
                        )
                    })
                    .collect();
            if rejected_patch_fingerprint_matches(&current_fingerprint, &rejected_fingerprints) {
                return Err("PATCH_BATCH_REJECTED_FINGERPRINT: identical rejected file changes cannot be proposed again".into());
            }
        }
    }

    sqlx::query("UPDATE project_patch_batches SET impact_analysis_json=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND project_id=?")
        .bind(command.impact_analysis.to_string()).bind(&command.batch_id).bind(&command.project_id)
        .execute(&mut *connection).await
        .map_err(|error| format!("Patch Batch impact analysis update failed: {error}"))?;
    crate::semantic_repair_lineage::record_in_transaction(
        connection,
        &command.project_id,
        command.task_id.as_deref(),
        &command.batch_id,
        "proposed",
        "Patch Batch proposal created",
        json!({"title":command.title,"file_count":previews.len(),"total_bytes":command.total_bytes}),
    )
    .await
    .map_err(|error| format!("Repair lineage proposal recording failed: {error}"))?;
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "patch_batch.proposed",
        Some(&command.batch_id),
        json!({"title":command.title,"file_count":previews.len(),"total_bytes":command.total_bytes}),
    )
    .await
    .map_err(|error| format!("Patch Batch audit append failed: {error}"))?;
    Ok(json!({
        "batch_id":command.batch_id,
        "project_id":command.project_id,
        "task_id":command.task_id,
        "title":command.title,
        "status":"proposed",
        "file_count":previews.len(),
        "total_bytes":command.total_bytes,
        "files":previews,
        "impact_analysis":command.impact_analysis,
        "audit_recorded":true,
        "approval_required":true,
        "applied":false,
        "idempotent_replay":false
    }))
}

pub async fn create_patch_batch(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(payload): Json<CreatePatchBatch>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let title = payload.title.trim();
    if title.is_empty()
        || title.chars().count() > 160
        || payload.files.is_empty()
        || payload.files.len() > 20
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "A title and 1-20 patch files are required",
        ));
    }
    if let Some(key) = payload.agent_action_key.as_deref() {
        if key.is_empty()
            || key.len() > 256
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'_' | b'-'))
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "agent_action_key contains invalid characters or length",
            ));
        }
    }
    let idempotency_hash = if payload.agent_action_key.is_some() {
        Some(
            patch_batch_idempotency_hash(title, payload.task_id.as_deref(), &payload.files)
                .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?,
        )
    } else {
        None
    };

    if let (Some(key), Some(expected_hash)) = (
        payload.agent_action_key.as_deref(),
        idempotency_hash.as_deref(),
    ) {
        if let Some(existing) =
            existing_agent_patch_batch_response(&state, &project_id, key, expected_hash).await?
        {
            return Ok(Json(existing));
        }
    }

    let mut seen = std::collections::BTreeSet::new();
    let mut input_bytes = 0usize;
    for item in &payload.files {
        if !patch_engine::valid_patch_path(&item.path) || !seen.insert(item.path.clone()) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Patch paths must be normalized, unique project-relative paths",
            ));
        }
        if item.proposed_content.is_some() == item.edits.is_some() {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Each patch file must contain exactly one of proposed_content or edits",
            ));
        }
        if let Some(content) = item.proposed_content.as_ref() {
            if content.len() > patch_engine::MAX_PATCH_BYTES {
                return Err(api_error(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "A proposed file exceeds the 1 MiB limit",
                ));
            }
            input_bytes = input_bytes.saturating_add(content.len());
        }
        if let Some(edits) = item.edits.as_ref() {
            if edits.is_empty() || edits.len() > 50 {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "A text-edit patch requires 1-50 exact replacements",
                ));
            }
            for edit in edits {
                if edit.expected_text.is_empty()
                    || edit.expected_text.len() > 64 * 1024
                    || edit.replacement.len() > 64 * 1024
                {
                    return Err(api_error(
                        StatusCode::BAD_REQUEST,
                        "Text edit match/replacement exceeds the 64 KiB limit",
                    ));
                }
                input_bytes = input_bytes
                    .saturating_add(edit.expected_text.len())
                    .saturating_add(edit.replacement.len());
            }
        }
        if input_bytes > 5 * 1024 * 1024 {
            return Err(api_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Patch batch input exceeds the 5 MiB total limit",
            ));
        }
    }

    let root: Option<String> = if let Some(pools) = state.postgres.as_ref() {
        sqlx::query_scalar("SELECT root_path FROM agent.projects WHERE id=$1")
            .bind(&project_id).fetch_optional(&pools.agent).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?
    } else {
        let project = sqlx::query("SELECT root_path FROM projects WHERE id = ?")
            .bind(&project_id).fetch_optional(&state.agent_db).await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
            .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?;
        project.get("root_path")
    };

    let root =
        root.ok_or_else(|| api_error(StatusCode::CONFLICT, "Project directory is not connected"))?;

    if let Some(task_id)=payload.task_id.as_deref() {
        let exists:bool=if let Some(pools)=state.postgres.as_ref() {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM agent.project_tasks WHERE id=$1 AND project_id=$2)"
            ).bind(task_id).bind(&project_id).fetch_one(&pools.agent).await
             .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        } else {
            sqlx::query_scalar::<_,i64>(
                "SELECT COUNT(*) FROM project_tasks WHERE id=? AND project_id=?"
            ).bind(task_id).bind(&project_id).fetch_one(&state.agent_db).await
             .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))? > 0
        };
        if !exists {
            return Err(api_error(StatusCode::BAD_REQUEST,
                "task_id must reference a task in this project"));
        }
    }
    let changed_paths=payload.files.iter().map(|item|item.path.clone()).collect::<Vec<_>>();
    let impact_analysis=if state.postgres.is_some() {
        json!({
            "status":"unavailable",
            "reason":"PostgreSQL workspace impact analysis has not yet been ported",
            "requires_manual_review":true,
            "changed_paths":changed_paths
        })
    } else {
        crate::workspace_intelligence::analyze_patch_batch_impact(
            &state.agent_db,&project_id,&changed_paths
        ).await.unwrap_or_else(|error|json!({
            "status":"unavailable",
            "reason":format!("Impact analysis failed: {error}"),
            "requires_manual_review":true
        }))
    };

    let mut total_bytes = 0usize;
    let batch_id = Uuid::new_v4().to_string();
    let mut proposals = Vec::with_capacity(payload.files.len());
    for (ordinal, item) in payload.files.iter().enumerate() {
        let file = project_patch_file(&root, &item.path).await?;
        let current = tokio::fs::read(&file)
            .await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if let Some(expected_sha256) = item.expected_sha256.as_deref() {
            let actual_sha256 = patch_engine::sha256_hex(&current);
            if !expected_sha256.eq_ignore_ascii_case(&actual_sha256) {
                return Err(api_error(
                    StatusCode::CONFLICT,
                    format!(
                        "Patch target changed after inspection: {} (expected {}, current {})",
                        item.path, expected_sha256, actual_sha256
                    ),
                ));
            }
        }
        let proposed_content = match (&item.proposed_content, &item.edits) {
            (Some(content), None) => content.clone(),
            (None, Some(edits)) => {
                let current_text = std::str::from_utf8(&current).map_err(|_| {
                    api_error(
                        StatusCode::BAD_REQUEST,
                        "Text edits cannot target a binary or non-UTF-8 file",
                    )
                })?;
                apply_exact_text_edits(current_text, edits)
                    .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?
            }
            _ => {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "Each patch file must contain exactly one patch representation",
                ))
            }
        };
        total_bytes = total_bytes.saturating_add(proposed_content.len());
        if total_bytes > 5 * 1024 * 1024 {
            return Err(api_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Patch batch proposed content exceeds the 5 MiB total limit",
            ));
        }
        let proposal =
            patch_engine::create_proposal(&item.path, &current, proposed_content.as_bytes())
                .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;
        proposals.push(PatchBatchProposalRecord {
            id: Uuid::new_v4().to_string(),
            ordinal,
            path: proposal.path,
            expected_sha256: proposal.expected_sha256,
            proposed_sha256: proposal.proposed_sha256,
            original_content: proposal.original_content,
            proposed_content: proposal.proposed_content,
            unified_diff: proposal.unified_diff,
        });
    }
    let command = PatchBatchCreateCommand {
        batch_id,
        project_id,
        task_id: payload.task_id,
        title: title.to_owned(),
        file_count: payload.files.len(),
        total_bytes,
        agent_action_key: payload.agent_action_key,
        idempotency_hash,
        impact_analysis,
        proposals,
    };
    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools.agent.begin().await
            .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let value = create_patch_batch_postgres_in_transaction(&mut *tx, &command).await
            .map_err(|error| {
                if error.contains("PATCH_BATCH_CONFLICT:") || error.contains("PATCH_BATCH_REJECTED_FINGERPRINT:") {
                    api_error(StatusCode::CONFLICT, error)
                } else {
                    api_error(StatusCode::INTERNAL_SERVER_ERROR, error)
                }
            })?;
        tx.commit().await.map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        return Ok(Json(value));
    }
    let replay_project_id = command.project_id.clone();
    let replay_action_key = command.agent_action_key.clone();
    let replay_idempotency_hash = command.idempotency_hash.clone();
    let task = workspace_writer_task("workspace.patch_batch.create");
    let ticket = state.agent_writer.submit_patch_batch_create_task(&task, command)
        .await.map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
    match ticket.wait().await {
        Ok(result) => Ok(Json(workspace_writer_result(result)?)),
        Err(error) if error.contains("PATCH_BATCH_IDEMPOTENCY_REPLAY:") => {
            if let (Some(key),Some(expected_hash))=(replay_action_key.as_deref(),replay_idempotency_hash.as_deref()) {
                if let Some(existing)=existing_agent_patch_batch_response(&state,&replay_project_id,key,expected_hash).await? {
                    return Ok(Json(existing));
                }
            }
            Err(api_error(StatusCode::CONFLICT,error))
        }
        Err(error) if error.contains("PATCH_BATCH_REJECTED_FINGERPRINT:") || error.contains("PATCH_BATCH_CONFLICT:") =>
            Err(api_error(StatusCode::CONFLICT,error)),
        Err(error) => Err(api_error(StatusCode::INTERNAL_SERVER_ERROR,error)),
    }
}

pub async fn list_patch_batches(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let rows = if let Some(pools) = state.postgres.as_ref() {
        sqlx::query(
            "SELECT b.id,b.task_id,b.title,b.status,b.file_count::bigint AS file_count,b.total_bytes,
                    b.created_at::text AS created_at,b.updated_at::text AS updated_at,
                    b.impact_analysis_json,r.status AS rollback_status
             FROM agent.project_patch_batches b
             LEFT JOIN agent.project_patch_batch_rollbacks r ON r.batch_id=b.id
             WHERE b.project_id=$1 ORDER BY b.created_at DESC,b.id DESC LIMIT 100"
        ).bind(&project_id).fetch_all(&pools.agent).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    } else {
        sqlx::query(
            "SELECT b.id,b.task_id,b.title,b.status,b.file_count,b.total_bytes,b.created_at,b.updated_at,
                    b.impact_analysis_json,r.status AS rollback_status
             FROM project_patch_batches b LEFT JOIN project_patch_batch_rollbacks r ON r.batch_id=b.id
             WHERE b.project_id=? ORDER BY b.created_at DESC,b.id DESC LIMIT 100"
        ).bind(&project_id).fetch_all(&state.agent_db).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    };
    let batches: Vec<Value> = rows.into_iter().map(|row| json!({
        "batch_id": row.get::<String, _>("id"),
        "task_id": row.get::<Option<String>, _>("task_id"),
        "title": row.get::<String, _>("title"),
        "status": row.get::<String, _>("status"),
        "file_count": row.get::<i64, _>("file_count"),
        "total_bytes": row.get::<i64, _>("total_bytes"),
        "created_at": row.get::<String, _>("created_at"),
        "updated_at": row.get::<String, _>("updated_at"),
        "rollback_status": row.get::<Option<String>, _>("rollback_status"),
        "impact_analysis": row.try_get::<Value,_>("impact_analysis_json").unwrap_or_else(|_| json!({}))
    })).collect();
    Ok(Json(
        json!({"project_id":project_id,"batches":batches,"count":batches.len()}),
    ))
}

pub async fn get_patch_batch(
    State(state): State<Arc<AppState>>,
    Path((project_id, batch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let row = if let Some(pools) = state.postgres.as_ref() {
        sqlx::query(
            "SELECT b.id,b.task_id,b.title,b.status,b.file_count,b.total_bytes,
                    b.created_at::text AS created_at,b.updated_at::text AS updated_at,
                    b.impact_analysis_json,r.status AS rollback_status
             FROM agent.project_patch_batches b
             LEFT JOIN agent.project_patch_batch_rollbacks r ON r.batch_id=b.id
             WHERE b.id=$1 AND b.project_id=$2"
        ).bind(&batch_id).bind(&project_id).fetch_optional(&pools.agent).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    } else {
        sqlx::query(
            "SELECT b.id,b.task_id,b.title,b.status,b.file_count,b.total_bytes,b.created_at,b.updated_at,
                    b.impact_analysis_json,r.status AS rollback_status
             FROM project_patch_batches b LEFT JOIN project_patch_batch_rollbacks r ON r.batch_id=b.id
             WHERE b.id=? AND b.project_id=?"
        ).bind(&batch_id).bind(&project_id).fetch_optional(&state.agent_db).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    }.ok_or_else(||api_error(StatusCode::NOT_FOUND,"Patch batch not found"))?;
    let rows = if let Some(pools) = state.postgres.as_ref() {
        sqlx::query(
            "SELECT p.id,p.path,p.expected_sha256,p.proposed_sha256,p.status,p.unified_diff,i.ordinal
             FROM agent.project_patch_batch_items i
             JOIN agent.project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=$1 ORDER BY i.ordinal"
        ).bind(&batch_id).fetch_all(&pools.agent).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    } else {
        sqlx::query(
            "SELECT p.id,p.path,p.expected_sha256,p.proposed_sha256,p.status,p.unified_diff,i.ordinal
             FROM project_patch_batch_items i JOIN project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=? ORDER BY i.ordinal"
        ).bind(&batch_id).fetch_all(&state.agent_db).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    };
    let files: Vec<Value> = rows
        .into_iter()
        .map(|item| {
            json!({
                "patch_id": item.get::<String, _>("id"),
                "path": item.get::<String, _>("path"),
                "expected_sha256": item.get::<String, _>("expected_sha256"),
                "proposed_sha256": item.get::<String, _>("proposed_sha256"),
                "status": item.get::<String, _>("status"),
                "unified_diff": item.get::<String, _>("unified_diff"),
                "ordinal": item.get::<i64, _>("ordinal")
            })
        })
        .collect();
    Ok(Json(json!({
        "batch_id": row.get::<String, _>("id"), "project_id": project_id,
        "task_id": row.get::<Option<String>, _>("task_id"),
        "title": row.get::<String, _>("title"), "status": row.get::<String, _>("status"),
        "file_count": row.get::<i64, _>("file_count"), "total_bytes": row.get::<i64, _>("total_bytes"),
        "created_at": row.get::<String, _>("created_at"), "updated_at": row.get::<String, _>("updated_at"),
        "files": files,
        "rollback_status": row.get::<Option<String>, _>("rollback_status"),
        "impact_analysis": row.try_get::<Value,_>("impact_analysis_json").unwrap_or_else(|_| json!({}))
    })))
}

#[cfg(test)]
static PATCH_ROLLBACK_FAULT_INJECTION: std::sync::Mutex<Option<(String, usize)>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn inject_patch_rollback_interruption_after(batch_id: &str, restored_files: usize) {
    *PATCH_ROLLBACK_FAULT_INJECTION
        .lock()
        .expect("rollback fault mutex poisoned") =
        Some((batch_id.to_string(), restored_files.max(1)));
}

#[cfg(test)]
static PATCH_ROLLBACK_AUDIT_FAILURE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn inject_patch_rollback_audit_failure(batch_id: &str) {
    *PATCH_ROLLBACK_AUDIT_FAILURE
        .lock()
        .expect("rollback audit fault mutex poisoned") = Some(batch_id.to_string());
}

/// Resumes or completes a batch rollback only when every file matches either
/// the exact applied hash or the exact original hash from an interrupted attempt.
/// Unknown content is never overwritten. A durable marker makes completed
/// rollback requests idempotent without rewriting the historical batch status.
pub async fn rollback_patch_batch(
    State(state): State<Arc<AppState>>,
    Path((project_id, batch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let batch = if let Some(pools)=state.postgres.as_ref() {
        sqlx::query(
            "SELECT b.status,p.root_path,r.status AS rollback_status
             FROM agent.project_patch_batches b JOIN agent.projects p ON p.id=b.project_id
             LEFT JOIN agent.project_patch_batch_rollbacks r ON r.batch_id=b.id
             WHERE b.id=$1 AND b.project_id=$2"
        ).bind(&batch_id).bind(&project_id).fetch_optional(&pools.agent).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
    } else {
        sqlx::query(
            "SELECT b.status,p.root_path,r.status AS rollback_status
             FROM project_patch_batches b JOIN projects p ON p.id=b.project_id
             LEFT JOIN project_patch_batch_rollbacks r ON r.batch_id=b.id
             WHERE b.id=? AND b.project_id=?"
        ).bind(&batch_id).bind(&project_id).fetch_optional(&state.agent_db).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
    }.ok_or_else(||api_error(StatusCode::NOT_FOUND,"Patch batch not found"))?;

    let status: String = batch.get("status");
    let rollback_status: Option<String> = batch.get("rollback_status");
    if status == "applied" && rollback_status.as_deref() == Some("rolled_back") {
        return Ok(Json(json!({
            "batch_id":batch_id,
            "status":"rolled_back",
            "idempotent_replay":true
        })));
    }
    if status != "applied" || rollback_status.is_some() {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Only an applied batch or an interrupted rollback can be restored",
        ));
    }
    let root: Option<String> = batch.get("root_path");
    let root =
        root.ok_or_else(|| api_error(StatusCode::CONFLICT, "Project directory is not connected"))?;
    let rows=if let Some(pools)=state.postgres.as_ref() {
        sqlx::query(
            "SELECT p.id,p.path,p.expected_sha256,p.proposed_sha256,p.applied_sha256,
                    p.original_content,p.proposed_content,p.status
             FROM agent.project_patch_batch_items i
             JOIN agent.project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=$1 ORDER BY i.ordinal"
        ).bind(&batch_id).fetch_all(&pools.agent).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
    } else {
        sqlx::query(
            "SELECT p.id,p.path,p.expected_sha256,p.proposed_sha256,p.applied_sha256,
                    p.original_content,p.proposed_content,p.status
             FROM project_patch_batch_items i JOIN project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=? ORDER BY i.ordinal"
        ).bind(&batch_id).fetch_all(&state.agent_db).await
         .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?
    };

    if rows.is_empty() || rows.len() > 20 {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Patch batch has an invalid file count",
        ));
    }
    struct RollbackFile {
        id: String,
        path: String,
        file: std::path::PathBuf,
        applied_hash: String,
        original: String,
        proposed: String,
        original_hash: String,
        already_restored: bool,
    }
    let mut files = Vec::<RollbackFile>::new();
    let mut locked = Vec::<String>::new();
    for row in rows {
        let id: String = row.get("id");
        let patch_status: String = row.get("status");
        if patch_status != "applied" {
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            return Err(api_error(
                StatusCode::CONFLICT,
                "Every patch in the batch must still be applied",
            ));
        }
        let lock = match acquire_patch_lock(&state, &project_id, &id, "rollback", "applied").await {
            Ok(value) => value,
            Err(error) => {
                for held in &locked {
                    release_patch_lock(&state, held).await;
                }
                return Err(error);
            }
        };
        if !lock {
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            return Err(api_error(
                StatusCode::CONFLICT,
                "A file patch is already being processed",
            ));
        }
        locked.push(id.clone());
        let path: String = row.get("path");
        let file = match project_patch_file(&root, &path).await {
            Ok(file) => file,
            Err(error) => {
                for held in &locked {
                    release_patch_lock(&state, held).await;
                }
                return Err(error);
            }
        };
        let current = match tokio::fs::read(&file).await {
            Ok(bytes) => bytes,
            Err(error) => {
                for held in &locked {
                    release_patch_lock(&state, held).await;
                }
                return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, error));
            }
        };
        let applied_hash: Option<String> = row.get("applied_sha256");
        let Some(applied_hash) = applied_hash else {
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            return Err(api_error(
                StatusCode::CONFLICT,
                format!("Applied hash is missing for {path}"),
            ));
        };
        let expected_hash: String = row.get("expected_sha256");
        let proposed_hash: String = row.get("proposed_sha256");
        let original: String = row.get("original_content");
        let proposed: String = row.get("proposed_content");
        let Some(already_restored) = batch_rollback_preflight_state(
            &current,
            &applied_hash,
            &original,
            &expected_hash,
            &proposed,
            &proposed_hash,
        ) else {
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            return Err(api_error(
                StatusCode::CONFLICT,
                format!("File or stored patch hash mismatch; rollback refused: {path}"),
            ));
        };
        files.push(RollbackFile {
            id,
            path,
            file,
            applied_hash,
            original_hash: patch_engine::sha256_hex(original.as_bytes()),
            original,
            proposed,
            already_restored,
        });
    }

    let mut restored = Vec::<usize>::new();
    for index in 0..files.len() {
        if files[index].already_restored {
            continue;
        }
        if let Err(error) =
            atomic_replace(&files[index].file, files[index].original.as_bytes()).await
        {
            let mut compensation_errors = Vec::new();
            for restored_index in restored.iter().rev() {
                let item = &files[*restored_index];
                match tokio::fs::read(&item.file).await {
                    Ok(current) if patch_engine::sha256_hex(&current) == item.original_hash => {
                        if let Err(restore_error) =
                            atomic_replace(&item.file, item.proposed.as_bytes()).await
                        {
                            compensation_errors.push(format!("{}: {}", item.path, restore_error));
                        }
                    }
                    _ => compensation_errors.push(format!(
                        "{}: content changed; compensation refused",
                        item.path
                    )),
                }
            }
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            let suffix = if compensation_errors.is_empty() {
                String::new()
            } else {
                format!("; compensation issues: {}", compensation_errors.join(", "))
            };
            return Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "Batch rollback failed at {}: {}{}",
                    files[index].path, error, suffix
                ),
            ));
        }
        restored.push(index);
        #[cfg(test)]
        {
            let should_interrupt = {
                let mut fault = PATCH_ROLLBACK_FAULT_INJECTION
                    .lock()
                    .expect("rollback fault mutex poisoned");
                if fault
                    .as_ref()
                    .is_some_and(|(target, count)| target == &batch_id && *count == restored.len())
                {
                    *fault = None;
                    true
                } else {
                    false
                }
            };
            if should_interrupt {
                for held in &locked {
                    release_patch_lock(&state, held).await;
                }
                return Err(api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Injected rollback interruption after partial file restoration",
                ));
            }
        }
    }

    // Do not commit rollback metadata until a separate read confirms every
    // restored file has the exact original digest recorded in the manifest.
    let mut postflight_errors = Vec::new();
    for item in &files {
        match tokio::fs::read(&item.file).await {
            Ok(current) if patch_engine::sha256_hex(&current) == item.original_hash => {}
            Ok(_) => postflight_errors.push(format!("{}: restored hash mismatch", item.path)),
            Err(error) => postflight_errors.push(format!(
                "{}: restored file read failed: {}",
                item.path, error
            )),
        }
    }
    if !postflight_errors.is_empty() {
        let mut compensation_errors = Vec::new();
        for restored_index in restored.iter().rev() {
            let item = &files[*restored_index];
            match tokio::fs::read(&item.file).await {
                Ok(current) if patch_engine::sha256_hex(&current) == item.original_hash => {
                    if let Err(error) = atomic_replace(&item.file, item.proposed.as_bytes()).await {
                        compensation_errors
                            .push(format!("{}: compensation failed: {}", item.path, error));
                    }
                }
                Ok(current) if patch_engine::sha256_hex(&current) == item.applied_hash => {}
                _ => compensation_errors.push(format!(
                    "{}: content changed; compensation refused",
                    item.path
                )),
            }
        }
        for held in &locked {
            release_patch_lock(&state, held).await;
        }
        let detail = if compensation_errors.is_empty() {
            String::new()
        } else {
            format!("; compensation issues: {}", compensation_errors.join(", "))
        };
        return Err(api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "Batch rollback post-write verification failed: {}{}",
                postflight_errors.join(", "),
                detail
            ),
        ));
    }

    let command = PatchBatchRollbackCommand {
        project_id: project_id.clone(),
        batch_id: batch_id.clone(),
        patches: files
            .iter()
            .map(|item| PatchBatchRollbackRecord {
                id: item.id.clone(),
                path: item.path.clone(),
                applied_hash: item.applied_hash.clone(),
                original_hash: item.original_hash.clone(),
            })
            .collect(),
    };
    if let Some(pools)=state.postgres.as_ref() {
        let mut tx=pools.agent.begin().await
            .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let mut failure:Option<String>=None;
        for item in &files {
            let updated=sqlx::query(
                "UPDATE agent.project_patch_proposals SET status='rolled_back',updated_at=now()
                 WHERE id=$1 AND project_id=$2 AND status='applied' AND applied_sha256=$3"
            ).bind(&item.id).bind(&project_id).bind(&item.applied_hash)
             .execute(&mut *tx).await;
            match updated {
                Ok(done) if done.rows_affected()==1=>{},
                Ok(_)=>{failure=Some(format!("PATCH_BATCH_CONFLICT: proposal state changed: {}",item.path));break;}
                Err(e)=>{failure=Some(e.to_string());break;}
            }
        }
        if failure.is_none() {
            let manifest=json!(files.iter().map(|item|json!({
                "path":item.path,"restored_sha256":item.original_hash
            })).collect::<Vec<_>>());
            if let Err(e)=sqlx::query(
                "INSERT INTO agent.project_patch_batch_rollbacks(batch_id,project_id,status,files_json)
                 VALUES($1,$2,'rolled_back',$3)"
            ).bind(&batch_id).bind(&project_id).bind(manifest)
             .execute(&mut *tx).await { failure=Some(e.to_string()); }
        }
        if failure.is_none() {
            let paths:Vec<&str>=files.iter().map(|item|item.path.as_str()).collect();
            if let Err(e)=crate::postgres_integrity::append_project_audit(
                &mut *tx,&project_id,"patch_batch.rolled_back",Some(&batch_id),"local_user",
                json!({"file_count":files.len(),"paths":paths}),chrono::Utc::now().timestamp()
            ).await { failure=Some(e.to_string()); }
        }
        if let Some(error)=failure {
            let _=tx.rollback().await;
            let mut compensation_errors=Vec::new();
            for item in restored.iter().rev().map(|i|&files[*i]) {
                match tokio::fs::read(&item.file).await {
                    Ok(current) if patch_engine::sha256_hex(&current)==item.original_hash => {
                        if let Err(e)=atomic_replace(&item.file,item.proposed.as_bytes()).await {
                            compensation_errors.push(format!("{}: {e}",item.path));
                        }
                    }
                    Ok(current) if patch_engine::sha256_hex(&current)==item.applied_hash=>{},
                    _=>compensation_errors.push(format!("{}: content changed; compensation refused",item.path))
                }
            }
            for held in &locked { release_patch_lock(&state,held).await; }
            let suffix=if compensation_errors.is_empty(){String::new()}else{format!("; compensation issues: {}",compensation_errors.join(", "))};
            return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR,format!("Rollback state commit failed: {error}{suffix}")));
        }
        tx.commit().await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        for held in &locked { release_patch_lock(&state,held).await; }
        return Ok(Json(json!({
            "batch_id":batch_id,"status":"rolled_back","file_count":files.len(),
            "audit_recorded":true,"idempotent_replay":false
        })));
    }
    let task = workspace_writer_task("workspace.patch_batch.rollback");
    let writer_result = match state
        .agent_writer
        .submit_patch_batch_rollback_task(&task, command)
        .await
    {
        Ok(ticket) => ticket
            .wait()
            .await
            .map(|result| result.returned_text.unwrap_or_else(|| "{}".into())),
        Err(error) => Err(error),
    };
    if let Err(error) = writer_result {
        // A Writer commit error can be ambiguous. Read the durable marker before
        // compensating files, so a committed rollback is never undone blindly.
        let committed = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM project_patch_batch_rollbacks
             WHERE batch_id=? AND project_id=? AND status='rolled_back'",
        )
        .bind(&batch_id)
        .bind(&project_id)
        .fetch_one(&state.agent_db)
        .await
        .unwrap_or(0)
            > 0;
        if !committed {
            let mut compensation_errors = Vec::new();
            for restored_index in restored.iter().rev() {
                let item = &files[*restored_index];
                match tokio::fs::read(&item.file).await {
                    Ok(current) if patch_engine::sha256_hex(&current) == item.original_hash => {
                        if let Err(restore_error) =
                            atomic_replace(&item.file, item.proposed.as_bytes()).await
                        {
                            compensation_errors.push(format!("{}: {}", item.path, restore_error));
                        }
                    }
                    Ok(current) if patch_engine::sha256_hex(&current) == item.applied_hash => {}
                    _ => compensation_errors.push(format!(
                        "{}: content changed; compensation refused",
                        item.path
                    )),
                }
            }
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            let suffix = if compensation_errors.is_empty() {
                String::new()
            } else {
                format!("; compensation issues: {}", compensation_errors.join(", "))
            };
            return Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Rollback state commit failed: {error}{suffix}"),
            ));
        }
    }
    for held in &locked {
        release_patch_lock(&state, held).await;
    }
    Ok(Json(
        json!({"batch_id":batch_id,"status":"rolled_back","file_count":files.len(),"audit_recorded":true,"idempotent_replay":false}),
    ))
}

pub async fn approve_patch_batch(
    State(state): State<Arc<AppState>>,
    Path((project_id, batch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools.agent.begin().await
            .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        let row = sqlx::query(
            "SELECT status,file_count FROM agent.project_patch_batches
             WHERE id=$1 AND project_id=$2 FOR UPDATE"
        ).bind(&batch_id).bind(&project_id).fetch_optional(&mut *tx).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
         .ok_or_else(||api_error(StatusCode::NOT_FOUND,"Patch batch not found"))?;
        let status:String=row.get("status");
        let expected:i32=row.get("file_count");
        if status!="proposed" {
            return Err(api_error(StatusCode::CONFLICT,"Only proposed batches can be approved"));
        }
        let changed=sqlx::query(
            "UPDATE agent.project_patch_proposals SET status='approved',updated_at=now()
             WHERE id IN (SELECT proposal_id FROM agent.project_patch_batch_items WHERE batch_id=$1)
               AND project_id=$2 AND status='proposed'"
        ).bind(&batch_id).bind(&project_id).execute(&mut *tx).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        if changed.rows_affected()!=expected as u64 {
            return Err(api_error(StatusCode::CONFLICT,
                "Batch contains a missing or non-proposed file patch"));
        }
        let updated=sqlx::query(
            "UPDATE agent.project_patch_batches SET status='approved',updated_at=now()
             WHERE id=$1 AND project_id=$2 AND status='proposed'"
        ).bind(&batch_id).bind(&project_id).execute(&mut *tx).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        if updated.rows_affected()!=1 {
            return Err(api_error(StatusCode::CONFLICT,"Patch batch changed before approval"));
        }
        sqlx::query(
            "INSERT INTO agent.project_patch_events
             (id,proposal_id,project_id,event_type,from_status,to_status,actor)
             SELECT gen_random_uuid()::text,p.id,$2,'approved','proposed','approved','local_user'
             FROM agent.project_patch_batch_items i
             JOIN agent.project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=$1"
        ).bind(&batch_id).bind(&project_id).execute(&mut *tx).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        crate::postgres_integrity::append_project_audit(
            &mut *tx,&project_id,"patch_batch.approved",Some(&batch_id),"local_user",
            json!({"file_count":expected}),chrono::Utc::now().timestamp()
        ).await.map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        tx.commit().await.map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        return Ok(Json(json!({
            "batch_id":batch_id,"status":"approved","file_count":expected,
            "audit_recorded":true,"approval_required":false,"awaiting_apply":true
        })));
    }
    let command = PatchBatchApproveCommand {
        project_id: project_id.clone(),
        batch_id: batch_id.clone(),
    };
    let task = workspace_writer_task("workspace.patch_batch.approve");
    let ticket = state
        .agent_writer
        .submit_patch_batch_approve_task(&task, command)
        .await
        .map_err(|error| api_error(StatusCode::SERVICE_UNAVAILABLE, error))?;
    let result = ticket.wait().await.map_err(|error| {
        let status = if error.contains("PATCH_BATCH_NOT_FOUND") {
            StatusCode::NOT_FOUND
        } else if error.contains("PATCH_BATCH_CONFLICT") {
            StatusCode::CONFLICT
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        api_error(status, error)
    })?;
    let response: Value = serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(response))
}

/// Applies every approved file in a batch as one supervised operation.
/// All file hashes are checked before the first write. If a later write or DB
/// state update fails, already-written files are restored only while their
/// bytes still match this operation's proposed hash.
pub async fn apply_patch_batch(
    State(state): State<Arc<AppState>>,
    Path((project_id, batch_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let batch = if let Some(pools)=state.postgres.as_ref() {
        sqlx::query(
            "SELECT b.status,p.root_path FROM agent.project_patch_batches b
             JOIN agent.projects p ON p.id=b.project_id WHERE b.id=$1 AND b.project_id=$2"
        ).bind(&batch_id).bind(&project_id).fetch_optional(&pools.agent).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    } else {
        sqlx::query(
            "SELECT b.status,p.root_path FROM project_patch_batches b
             JOIN projects p ON p.id=b.project_id WHERE b.id=? AND b.project_id=?"
        ).bind(&batch_id).bind(&project_id).fetch_optional(&state.agent_db).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    }.ok_or_else(||api_error(StatusCode::NOT_FOUND,"Patch batch not found"))?;

    let status: String = batch.get("status");
    if status != "approved" {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Patch batch must be explicitly approved before apply",
        ));
    }
    let root: Option<String> = batch.get("root_path");
    let root =
        root.ok_or_else(|| api_error(StatusCode::CONFLICT, "Project directory is not connected"))?;
    let rows = if let Some(pools)=state.postgres.as_ref() {
        sqlx::query(
            "SELECT p.id,p.path,p.expected_sha256,p.proposed_sha256,p.original_content,p.proposed_content,p.status
             FROM agent.project_patch_batch_items i
             JOIN agent.project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=$1 ORDER BY i.ordinal"
        ).bind(&batch_id).fetch_all(&pools.agent).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    } else {
        sqlx::query(
            "SELECT p.id,p.path,p.expected_sha256,p.proposed_sha256,p.original_content,p.proposed_content,p.status
             FROM project_patch_batch_items i JOIN project_patch_proposals p ON p.id=i.proposal_id
             WHERE i.batch_id=? ORDER BY i.ordinal"
        ).bind(&batch_id).fetch_all(&state.agent_db).await
         .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?
    };

    if rows.is_empty() || rows.len() > 20 {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Patch batch has an invalid file count",
        ));
    }

    struct PreparedPatch {
        id: String,
        path: String,
        file: std::path::PathBuf,
        expected: String,
        proposed_hash: String,
        original: String,
        proposed: String,
        current: Vec<u8>,
    }
    let mut prepared = Vec::new();
    let mut locked: Vec<String> = Vec::new();
    for row in rows {
        let id: String = row.get("id");
        let patch_status: String = row.get("status");
        if patch_status != "approved" {
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            return Err(api_error(
                StatusCode::CONFLICT,
                "Every file patch in the batch must be approved",
            ));
        }
        let lock_acquired =
            match acquire_patch_lock(&state, &project_id, &id, "apply", "approved").await {
                Ok(acquired) => acquired,
                Err(error) => {
                    for held in &locked {
                        release_patch_lock(&state, held).await;
                    }
                    return Err(error);
                }
            };
        if !lock_acquired {
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            return Err(api_error(
                StatusCode::CONFLICT,
                "A file patch is already being processed",
            ));
        }
        locked.push(id.clone());
        let path: String = row.get("path");
        let file = match project_patch_file(&root, &path).await {
            Ok(file) => file,
            Err(error) => {
                for held in &locked {
                    release_patch_lock(&state, held).await;
                }
                return Err(error);
            }
        };
        let current = match tokio::fs::read(&file).await {
            Ok(bytes) => bytes,
            Err(error) => {
                for held in &locked {
                    release_patch_lock(&state, held).await;
                }
                return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, error));
            }
        };
        let expected: String = row.get("expected_sha256");
        let proposed_hash: String = row.get("proposed_sha256");
        let original: String = row.get("original_content");
        let proposed: String = row.get("proposed_content");
        prepared.push(PreparedPatch {
            id,
            path,
            file,
            expected,
            proposed_hash,
            original,
            proposed,
            current,
        });
    }

    let preflight: Vec<BatchApplyPreflight<'_>> = prepared
        .iter()
        .map(|patch| BatchApplyPreflight {
            current: &patch.current,
            expected_hash: &patch.expected,
            original: &patch.original,
            proposed: &patch.proposed,
            proposed_hash: &patch.proposed_hash,
        })
        .collect();
    if !batch_apply_preflight_all_match(&preflight) {
        for held in &locked {
            release_patch_lock(&state, held).await;
        }
        return Err(api_error(StatusCode::CONFLICT, "One or more batch files changed or failed stored hash validation; no files were written"));
    }

    let mut applied: Vec<usize> = Vec::new();
    for index in 0..prepared.len() {
        if let Err(error) =
            atomic_replace(&prepared[index].file, prepared[index].proposed.as_bytes()).await
        {
            let mut rollback_errors = Vec::new();
            for applied_index in applied.iter().rev() {
                let patch = &prepared[*applied_index];
                match tokio::fs::read(&patch.file).await {
                    Ok(current) if patch_engine::sha256_hex(&current) == patch.proposed_hash => {
                        if let Err(restore_error) =
                            atomic_replace(&patch.file, patch.original.as_bytes()).await
                        {
                            rollback_errors.push(format!("{}: {}", patch.path, restore_error));
                        }
                    }
                    _ => rollback_errors.push(format!(
                        "{}: changed concurrently; restore refused",
                        patch.path
                    )),
                }
            }
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            let detail = if rollback_errors.is_empty() {
                String::new()
            } else {
                format!("; rollback issues: {}", rollback_errors.join(", "))
            };
            return Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!(
                    "Batch write failed at {}: {}{}",
                    prepared[index].path, error, detail
                ),
            ));
        }
        applied.push(index);
    }

    // Independently read back every committed file before persisting the batch as
    // applied. Atomic rename success alone is not proof that the final bytes match.
    let mut postflight_errors = Vec::new();
    for patch in &prepared {
        match tokio::fs::read(&patch.file).await {
            Ok(current) if patch_engine::sha256_hex(&current) == patch.proposed_hash => {}
            Ok(_) => postflight_errors.push(format!("{}: post-write hash mismatch", patch.path)),
            Err(error) => {
                postflight_errors.push(format!("{}: post-write read failed: {}", patch.path, error))
            }
        }
    }
    if !postflight_errors.is_empty() {
        let mut rollback_errors = Vec::new();
        for patch in prepared.iter().rev() {
            match tokio::fs::read(&patch.file).await {
                Ok(current) if patch_engine::sha256_hex(&current) == patch.proposed_hash => {
                    if let Err(error) = atomic_replace(&patch.file, patch.original.as_bytes()).await
                    {
                        rollback_errors
                            .push(format!("{}: compensation failed: {}", patch.path, error));
                    }
                }
                _ => rollback_errors.push(format!(
                    "{}: content changed; compensation refused",
                    patch.path
                )),
            }
        }
        for held in &locked {
            release_patch_lock(&state, held).await;
        }
        let detail = if rollback_errors.is_empty() {
            String::new()
        } else {
            format!("; compensation issues: {}", rollback_errors.join(", "))
        };
        return Err(api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!(
                "Batch post-write verification failed: {}{}",
                postflight_errors.join(", "),
                detail
            ),
        ));
    }

    if let Some(pools)=state.postgres.as_ref() {
        let mut tx=pools.agent.begin().await
            .map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        let mut commit_error=None;
        for patch in &prepared {
            let result=sqlx::query(
                "UPDATE agent.project_patch_proposals SET status='applied',applied_sha256=$1,updated_at=now()
                 WHERE id=$2 AND project_id=$3 AND status='approved' AND expected_sha256=$4"
            ).bind(&patch.proposed_hash).bind(&patch.id).bind(&project_id).bind(&patch.expected)
             .execute(&mut *tx).await;
            match result {
                Ok(done) if done.rows_affected()==1 => {},
                Ok(_) => {commit_error=Some(format!("PATCH_BATCH_CONFLICT: patch state changed: {}",patch.path));break;}
                Err(error)=>{commit_error=Some(format!("Patch state update failed: {error}"));break;}
            }
        }
        if commit_error.is_none() {
            let updated=sqlx::query(
                "UPDATE agent.project_patch_batches SET status='applied',updated_at=now()
                 WHERE id=$1 AND project_id=$2 AND status='approved'"
            ).bind(&batch_id).bind(&project_id).execute(&mut *tx).await;
            match updated {
                Ok(done) if done.rows_affected()==1 => {},
                Ok(_)=>commit_error=Some("PATCH_BATCH_CONFLICT: batch state changed during apply".into()),
                Err(error)=>commit_error=Some(error.to_string())
            }
        }
        if commit_error.is_none() {
            let paths:Vec<&str>=prepared.iter().map(|p|p.path.as_str()).collect();
            if let Err(error)=crate::postgres_integrity::append_project_audit(
                &mut *tx,&project_id,"patch_batch.applied",Some(&batch_id),"local_user",
                json!({"file_count":prepared.len(),"paths":paths}),chrono::Utc::now().timestamp()
            ).await { commit_error=Some(error.to_string()); }
        }
        if let Some(error)=commit_error {
            let _=tx.rollback().await;
            let mut rollback_errors=Vec::new();
            for patch in prepared.iter().rev() {
                match tokio::fs::read(&patch.file).await {
                    Ok(current) if patch_engine::sha256_hex(&current)==patch.proposed_hash => {
                        if let Err(e)=atomic_replace(&patch.file,patch.original.as_bytes()).await {
                            rollback_errors.push(format!("{}: {e}",patch.path));
                        }
                    }
                    _=>rollback_errors.push(format!("{}: content changed; restore refused",patch.path))
                }
            }
            for held in &locked { release_patch_lock(&state,held).await; }
            let suffix=if rollback_errors.is_empty(){String::new()}else{format!("; compensation issues: {}",rollback_errors.join(", "))};
            return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR,format!("{error}{suffix}")));
        }
        tx.commit().await.map_err(|error|api_error(StatusCode::INTERNAL_SERVER_ERROR,error))?;
        for held in &locked { release_patch_lock(&state,held).await; }
        return Ok(Json(json!({
            "batch_id":batch_id,"status":"applied","file_count":prepared.len(),
            "audit_recorded":true,
            "files":prepared.iter().map(|p|json!({"patch_id":p.id,"path":p.path,"sha256":p.proposed_hash})).collect::<Vec<_>>(),
            "note":"All file hashes were checked before writes; failed persistence triggers hash-guarded compensation."
        })));
    }

    let command = PatchBatchApplyCommand {
        project_id: project_id.clone(),
        batch_id: batch_id.clone(),
        patches: prepared
            .iter()
            .map(|patch| PatchBatchApplyRecord {
                id: patch.id.clone(),
                path: patch.path.clone(),
                expected_hash: patch.expected.clone(),
                proposed_hash: patch.proposed_hash.clone(),
            })
            .collect(),
    };
    let task = workspace_writer_task("workspace.patch_batch.apply");
    let writer_result = match state
        .agent_writer
        .submit_patch_batch_apply_task(&task, command)
        .await
    {
        Ok(ticket) => ticket
            .wait()
            .await
            .map(|result| result.returned_text.unwrap_or_else(|| "{}".into())),
        Err(error) => Err(error),
    };
    if let Err(error) = writer_result {
        // Resolve an ambiguous Writer commit before restoring filesystem bytes.
        let committed = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM project_patch_batches WHERE id=? AND project_id=? AND status='applied'",
        )
        .bind(&batch_id).bind(&project_id)
        .fetch_one(&state.agent_db).await.unwrap_or(0) > 0;
        if !committed {
            let mut rollback_errors = Vec::new();
            for patch in prepared.iter().rev() {
                match tokio::fs::read(&patch.file).await {
                    Ok(current) if patch_engine::sha256_hex(&current) == patch.proposed_hash => {
                        if let Err(restore_error) =
                            atomic_replace(&patch.file, patch.original.as_bytes()).await
                        {
                            rollback_errors.push(format!("{}: {}", patch.path, restore_error));
                        }
                    }
                    _ => rollback_errors
                        .push(format!("{}: content changed; restore refused", patch.path)),
                }
            }
            for held in &locked {
                release_patch_lock(&state, held).await;
            }
            let suffix = if rollback_errors.is_empty() {
                String::new()
            } else {
                format!("; rollback issues: {}", rollback_errors.join(", "))
            };
            return Err(api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("{error}{suffix}"),
            ));
        }
    }
    for held in &locked {
        release_patch_lock(&state, held).await;
    }
    Ok(Json(json!({
        "batch_id": batch_id, "status": "applied", "file_count": prepared.len(), "audit_recorded": true,
        "files": prepared.iter().map(|patch| json!({"patch_id":patch.id,"path":patch.path,"sha256":patch.proposed_hash})).collect::<Vec<_>>(),
        "note": "All file hashes were checked before writes. A failed write triggers hash-guarded restoration of files already changed."
    })))
}

#[cfg(test)]
mod scheduler_diagnostics_tests {
    use super::{dependency_graph_has_cycle, dependency_graph_missing_reference_count};
    use std::collections::BTreeMap;

    #[test]
    fn detects_dependency_cycle_in_legacy_graph() {
        let graph = BTreeMap::from([
            ("a".to_string(), vec!["b".to_string()]),
            ("b".to_string(), vec!["c".to_string()]),
            ("c".to_string(), vec!["a".to_string()]),
        ]);
        assert!(dependency_graph_has_cycle(&graph));
    }

    #[test]
    fn counts_missing_dependencies_without_misclassifying_them_as_cycles() {
        let graph = BTreeMap::from([
            (
                "a".to_string(),
                vec!["missing".to_string(), "missing".to_string()],
            ),
            ("b".to_string(), vec!["a".to_string()]),
        ]);
        assert!(!dependency_graph_has_cycle(&graph));
        assert_eq!(dependency_graph_missing_reference_count(&graph), 1);
    }

    #[test]
    fn accepts_acyclic_graph_and_ignores_missing_dependency_for_cycle_test() {
        let graph = BTreeMap::from([
            ("a".to_string(), vec![]),
            ("b".to_string(), vec!["a".to_string()]),
            ("c".to_string(), vec!["missing".to_string()]),
        ]);
        assert!(!dependency_graph_has_cycle(&graph));
    }
}

#[cfg(test)]
mod project_delete_writer_tests {
    use super::{workspace_writer_task, DeleteProjectCommand};
    use crate::sqlite_writer::{SqliteValue, SqliteWriteQueue, WriteStatement};
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn project_delete_is_fenced_by_patch_locks_and_commits_through_writer() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE projects(id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE project_patch_locks(id TEXT PRIMARY KEY, project_id TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO projects(id) VALUES('project-delete-test')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO project_patch_locks(id,project_id) VALUES('lock-1','project-delete-test')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let writer = SqliteWriteQueue::start(pool.clone(), "workspace-project-delete-test")
            .await
            .unwrap();
        let task = workspace_writer_task("workspace.project.delete");
        let ticket = writer
            .submit_delete_project_task(
                &task,
                DeleteProjectCommand {
                    project_id: "project-delete-test".to_owned(),
                },
            )
            .await
            .unwrap();
        let error = ticket.wait().await.unwrap_err();
        assert!(error.contains("ACTIVE_PATCH_LOCKS:1"));
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id='project-delete-test'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            remaining, 1,
            "failed deletion must roll back the project row"
        );

        writer
            .execute(
                "test.remove_project_patch_lock",
                vec![WriteStatement::new(
                    "DELETE FROM project_patch_locks WHERE project_id=?",
                    vec![SqliteValue::Text("project-delete-test".to_owned())],
                )],
            )
            .await
            .unwrap();
        let task = workspace_writer_task("workspace.project.delete");
        let ticket = writer
            .submit_delete_project_task(
                &task,
                DeleteProjectCommand {
                    project_id: "project-delete-test".to_owned(),
                },
            )
            .await
            .unwrap();
        let result = ticket.wait().await.unwrap();
        assert!(result
            .returned_text
            .as_deref()
            .unwrap_or_default()
            .contains("project-delete-test"));
        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id='project-delete-test'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(remaining, 0);
        writer.shutdown().await.unwrap();
    }
}
