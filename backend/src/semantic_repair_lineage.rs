use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Row, SqliteConnection};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;
fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error":message.to_string()})))
}
fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_secs() as i64)
        .unwrap_or(0)
}

/// Parse optional execution correlation without silently discarding malformed IDs.
/// Absence remains valid for legacy/non-correlated repair events; an explicitly
/// supplied value must be a usable identifier or the transaction is rejected.
fn parse_parent_execution_id(metadata: &Value) -> Result<Option<String>, String> {
    let Some(value) = metadata.get("parent_execution_id") else {
        return Ok(None);
    };
    let value = value
        .as_str()
        .ok_or_else(|| "Repair lineage parent_execution_id must be a string".to_owned())?
        .trim();
    if value.is_empty() || value.len() > 128 || value.contains('\0') {
        return Err("Repair lineage parent_execution_id is invalid".into());
    }
    Ok(Some(value.to_owned()))
}

pub async fn record_in_transaction(
    tx: &mut SqliteConnection,
    project_id: &str,
    task_id: Option<&str>,
    batch_id: &str,
    event_type: &str,
    summary: &str,
    metadata: Value,
) -> Result<String, String> {
    if !matches!(
        event_type,
        "proposed" | "approved" | "applied" | "rolled_back" | "verification_attached"
    ) {
        return Err("Unsupported semantic repair lineage event".into());
    }
    if summary.trim().is_empty() || summary.len() > 1200 || metadata.to_string().len() > 16 * 1024 {
        return Err("Repair lineage summary or metadata exceeds its bound".into());
    }
    // Resolve the batch within the requested project before creating lineage.
    // A caller-supplied task ID must match the batch's persisted task association;
    // otherwise an event could be attached to another repair task's history.
    let batch_task_id: Option<Option<String>> =
        sqlx::query_scalar("SELECT task_id FROM project_patch_batches WHERE id=? AND project_id=?")
            .bind(batch_id)
            .bind(project_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    let Some(batch_task_id) = batch_task_id else {
        return Err("Patch Batch does not exist in the specified project".into());
    };
    if task_id.is_some_and(|provided| Some(provided) != batch_task_id.as_deref()) {
        return Err(
            "Repair lineage task ID does not match the Patch Batch task association".into(),
        );
    }
    let effective_task_id = batch_task_id;
    let parent_execution_id = parse_parent_execution_id(&metadata)?;
    // Task-scoped lineage connects successive Patch Batches for the same repair task.
    // Batches without a task remain independent repair lineages.
    let repair_id = effective_task_id.as_deref().unwrap_or(batch_id);
    let sequence: i64 = sqlx::query_scalar(
        "INSERT INTO semantic_repair_lineage_cursors(project_id,repair_id,last_sequence)
         VALUES(?,?,1) ON CONFLICT(project_id,repair_id) DO UPDATE
         SET last_sequence=last_sequence+1 RETURNING last_sequence",
    )
    .bind(project_id)
    .bind(repair_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let parent:Option<String>=sqlx::query_scalar(
        "SELECT id FROM semantic_repair_lineage WHERE project_id=? AND repair_id=? ORDER BY sequence DESC LIMIT 1"
    ).bind(project_id).bind(repair_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO semantic_repair_lineage
        (id,project_id,task_id,patch_batch_id,repair_id,parent_event_id,parent_execution_id,sequence,event_type,summary,metadata_json,created_at_unix)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&id).bind(project_id).bind(&effective_task_id).bind(batch_id).bind(repair_id).bind(parent)
        .bind(parent_execution_id.clone()).bind(sequence).bind(event_type).bind(summary).bind(metadata.to_string()).bind(now_unix())
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    crate::agent_control::record_event_in_transaction(&mut *tx,project_id,
        "semantic_repair.lineage_recorded",Some(&id),
        json!({"repair_id":repair_id,"parent_execution_id":parent_execution_id,"patch_batch_id":batch_id,"task_id":effective_task_id,"sequence":sequence,"event_type":event_type}))
        .await.map_err(|e|e.to_string())?;
    Ok(id)
}

#[derive(Deserialize)]
pub struct LineageQuery {
    pub task_id: Option<String>,
    pub repair_id: Option<String>,
    pub limit: Option<i64>,
}

pub async fn list_lineage(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(query): Query<LineageQuery>,
) -> ApiResult {
    crate::agent_control::require_permission(&state, &project_id, "workspace.read", "project")
        .await?;
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let rows=sqlx::query("SELECT id,task_id,patch_batch_id,repair_id,parent_event_id,parent_execution_id,sequence,event_type,summary,metadata_json,created_at_unix
        FROM semantic_repair_lineage WHERE project_id=? AND (? IS NULL OR task_id=?)
        AND (? IS NULL OR repair_id=?) ORDER BY repair_id ASC,sequence ASC LIMIT ?")
        .bind(&project_id).bind(&query.task_id).bind(&query.task_id).bind(&query.repair_id)
        .bind(&query.repair_id).bind(limit).fetch_all(&state.agent_db).await
        .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let events:Vec<Value>=rows.into_iter().map(|row|{
        let metadata:String=row.get("metadata_json");
        json!({"id":row.get::<String,_>("id"),"task_id":row.get::<Option<String>,_>("task_id"),
            "patch_batch_id":row.get::<String,_>("patch_batch_id"),"repair_id":row.get::<String,_>("repair_id"),
            "parent_execution_id":row.get::<Option<String>,_>("parent_execution_id"),
            "parent_event_id":row.get::<Option<String>,_>("parent_event_id"),"sequence":row.get::<i64,_>("sequence"),
            "event_type":row.get::<String,_>("event_type"),"summary":row.get::<String,_>("summary"),
            "metadata":serde_json::from_str::<Value>(&metadata).unwrap_or(json!({})),
            "created_at_unix":row.get::<i64,_>("created_at_unix")})
    }).collect();
    Ok(Json(
        json!({"project_id":project_id,"events":events,"count":events.len(),
        "append_only":true,"deletion_semantics":"Lineage rows reject UPDATE and DELETE, including cascading deletion through their parent project or Patch Batch. Retention cleanup must use a future audited archival/export policy rather than physical deletion.","lineage_model":"patch_batch_repair"}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_execution_id_rejects_malformed_explicit_values() {
        assert_eq!(
            parse_parent_execution_id(&json!({})).unwrap(),
            None,
            "legacy events may omit execution correlation"
        );
        assert_eq!(
            parse_parent_execution_id(&json!({"parent_execution_id":"  exec-1  "})).unwrap(),
            Some("exec-1".to_owned())
        );
        for invalid in [
            json!(null),
            json!(42),
            json!(""),
            json!("   "),
            json!("x".repeat(129)),
            json!("bad\\0id"),
        ] {
            assert!(
                parse_parent_execution_id(&json!({"parent_execution_id":invalid})).is_err(),
                "explicit malformed parent execution IDs must not be silently dropped"
            );
        }
    }
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn repair_lineage_connects_batches_and_records_actual_repair_id() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("create in-memory database");
        sqlx::raw_sql(
            "CREATE TABLE projects(id TEXT PRIMARY KEY);
             CREATE TABLE project_tasks(id TEXT PRIMARY KEY);
             CREATE TABLE project_patch_batches(id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT);
             CREATE TABLE project_execution_audit(
                 id TEXT PRIMARY KEY, project_id TEXT NOT NULL, event_type TEXT NOT NULL,
                 resource_id TEXT, actor TEXT NOT NULL, details_json TEXT NOT NULL,
                 previous_hash TEXT, event_hash TEXT NOT NULL, created_at_unix INTEGER NOT NULL
             );
             CREATE TABLE semantic_repair_lineage_cursors(
                 project_id TEXT NOT NULL, repair_id TEXT NOT NULL, last_sequence INTEGER NOT NULL,
                 PRIMARY KEY(project_id,repair_id)
             );
             CREATE TABLE semantic_repair_lineage(
                 id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT,
                 patch_batch_id TEXT NOT NULL, repair_id TEXT NOT NULL, parent_event_id TEXT,
                 parent_execution_id TEXT, sequence INTEGER NOT NULL, event_type TEXT NOT NULL, summary TEXT NOT NULL,
                 metadata_json TEXT NOT NULL, created_at_unix INTEGER NOT NULL,
                 UNIQUE(project_id,repair_id,sequence)
             );
             CREATE TRIGGER trg_semantic_repair_lineage_no_update
             BEFORE UPDATE ON semantic_repair_lineage BEGIN
                 SELECT RAISE(ABORT,'semantic repair lineage is append-only');
             END;
             CREATE TRIGGER trg_semantic_repair_lineage_no_delete
             BEFORE DELETE ON semantic_repair_lineage BEGIN
                 SELECT RAISE(ABORT,'semantic repair lineage retention is immutable');
             END;"
        ).execute(&pool).await.expect("create lineage test schema");
        sqlx::query("INSERT INTO projects(id) VALUES('project-1')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO project_tasks(id) VALUES('task-1')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO project_patch_batches(id,project_id,task_id) VALUES('batch-1','project-1','task-1'),('batch-2','project-1','task-1')")
            .execute(&pool).await.unwrap();

        let mut first_tx = pool.begin().await.unwrap();
        let first_id = record_in_transaction(
            &mut *first_tx,
            "project-1",
            None,
            "batch-1",
            "proposed",
            "first proposal",
            json!({"title":"first","parent_execution_id":"parent-execution-1"}),
        )
        .await
        .unwrap();
        first_tx.commit().await.unwrap();

        let mut second_tx = pool.begin().await.unwrap();
        let second_id = record_in_transaction(
            &mut *second_tx,
            "project-1",
            None,
            "batch-2",
            "approved",
            "second batch approval",
            json!({"approved":true,"parent_execution_id":"parent-execution-1"}),
        )
        .await
        .unwrap();
        second_tx.commit().await.unwrap();

        // Explicit task IDs cannot redirect a batch's repair history.
        let mut mismatched_tx = pool.begin().await.unwrap();
        let mismatch = record_in_transaction(
            &mut *mismatched_tx,
            "project-1",
            Some("task-other"),
            "batch-1",
            "proposed",
            "mismatched task association",
            json!({}),
        )
        .await;
        assert!(mismatch.is_err());
        mismatched_tx.rollback().await.unwrap();

        // A batch from another/nonexistent project must not create an orphan lineage.
        let mut missing_tx = pool.begin().await.unwrap();
        let missing = record_in_transaction(
            &mut *missing_tx,
            "project-other",
            None,
            "batch-1",
            "proposed",
            "cross-project batch",
            json!({}),
        )
        .await;
        assert!(missing.is_err());
        missing_tx.rollback().await.unwrap();

        let rows = sqlx::query(
            "SELECT id,repair_id,parent_event_id,parent_execution_id,sequence FROM semantic_repair_lineage
             WHERE project_id='project-1' ORDER BY sequence",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get::<String, _>("id"), first_id);
        assert_eq!(rows[0].get::<String, _>("repair_id"), "task-1");
        assert_eq!(
            rows[0]
                .get::<Option<String>, _>("parent_execution_id")
                .as_deref(),
            Some("parent-execution-1")
        );
        assert_eq!(rows[0].get::<i64, _>("sequence"), 1);
        assert_eq!(rows[1].get::<String, _>("id"), second_id);
        assert_eq!(rows[1].get::<String, _>("repair_id"), "task-1");
        assert_eq!(
            rows[1]
                .get::<Option<String>, _>("parent_event_id")
                .as_deref(),
            Some(first_id.as_str())
        );
        assert_eq!(rows[1].get::<i64, _>("sequence"), 2);

        let mutation =
            sqlx::query("UPDATE semantic_repair_lineage SET summary='tampered' WHERE id=?")
                .bind(&first_id)
                .execute(&pool)
                .await;
        assert!(mutation.is_err(), "append-only lineage must reject UPDATE");
        let deletion = sqlx::query("DELETE FROM semantic_repair_lineage WHERE id=?")
            .bind(&first_id)
            .execute(&pool)
            .await;
        assert!(deletion.is_err(), "retained lineage must reject DELETE");

        let audit: String = sqlx::query_scalar(
            "SELECT details_json FROM project_execution_audit
             WHERE event_type='semantic_repair.lineage_recorded' ORDER BY rowid DESC LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let details: Value = serde_json::from_str(&audit).unwrap();
        assert_eq!(details["repair_id"], "task-1");
        assert_eq!(details["patch_batch_id"], "batch-2");
    }
}
