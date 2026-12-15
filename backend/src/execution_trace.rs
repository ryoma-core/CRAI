use crate::{agent_control, AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde_json::{json, Value};
use sqlx::Row;
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn evidence_envelope_matches_execution(
    envelope: &Value,
    parent_execution_id: &str,
    query_execution_id: &str,
    retrieval_runs: &[Value],
) -> bool {
    // Evidence must be bound to the exact execution chain. Missing identifiers
    // are not legacy-compatible here: accepting them would let an unscoped
    // envelope appear to belong to an arbitrary Parent/Query Execution.
    let parent_matches = envelope
        .get("parent_execution_id")
        .and_then(Value::as_str)
        .is_some_and(|stored_id| stored_id == parent_execution_id);
    let query_matches = envelope
        .get("query_execution_id")
        .and_then(Value::as_str)
        .is_some_and(|stored_id| stored_id == query_execution_id);
    let retrieval_matches = envelope
        .get("retrieval_run_id")
        .and_then(Value::as_str)
        .is_some_and(|retrieval_run_id| {
            retrieval_runs.iter().any(|retrieval| {
                retrieval.get("retrieval_run_id").and_then(Value::as_str) == Some(retrieval_run_id)
                    && retrieval.get("parent_execution_id").and_then(Value::as_str)
                        == Some(parent_execution_id)
                    && retrieval.get("query_execution_id").and_then(Value::as_str)
                        == Some(query_execution_id)
            })
        });
    parent_matches && query_matches && retrieval_matches
}

fn decode_evidence_envelope(
    message_envelope_json: Option<&str>,
    outcome_json: Option<&str>,
    parent_execution_id: &str,
    query_execution_id: &str,
    retrieval_runs: &[Value],
) -> Option<Value> {
    let message_envelope =
        message_envelope_json.and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    if let Some(envelope) = message_envelope {
        if evidence_envelope_matches_execution(
            &envelope,
            parent_execution_id,
            query_execution_id,
            retrieval_runs,
        ) {
            return Some(envelope);
        }
    }

    outcome_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|outcome| outcome.get("evidence_envelope").cloned())
        .filter(|envelope| {
            evidence_envelope_matches_execution(
                envelope,
                parent_execution_id,
                query_execution_id,
                retrieval_runs,
            )
        })
}

fn group_retrieval_runs_by_execution(retrieval_runs: &[Value]) -> HashMap<String, Vec<Value>> {
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for retrieval in retrieval_runs {
        if let Some(query_execution_id) =
            retrieval.get("query_execution_id").and_then(Value::as_str)
        {
            grouped
                .entry(query_execution_id.to_owned())
                .or_default()
                .push(retrieval.clone());
        }
    }
    grouped
}

fn group_navigation_traces_by_execution(traces: &[Value]) -> HashMap<String, Vec<Value>> {
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for trace in traces {
        if let Some(query_execution_id) = trace.get("query_execution_id").and_then(Value::as_str) {
            grouped
                .entry(query_execution_id.to_owned())
                .or_default()
                .push(trace.clone());
        }
    }
    grouped
}

fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": message.to_string() })))
}

/// Return the persisted child records associated with one Parent Execution ID.
/// User DB and Agent DB remain independent; correlation is performed by the
fn trace_integrity_report(
    parent_execution_id: &str,
    query_executions: &[Value],
    retrieval_runs: &[Value],
    agent_runs: &[Value],
    dispatches: &[Value],
    repair_attempts: &[Value],
    repair_lineage: &[Value],
) -> Value {
    let query_by_id: HashMap<&str, &Value> = query_executions
        .iter()
        .filter_map(|record| {
            record
                .get("query_execution_id")
                .and_then(Value::as_str)
                .map(|id| (id, record))
        })
        .collect();
    let agent_by_id: HashMap<&str, &Value> = agent_runs
        .iter()
        .filter_map(|record| {
            record
                .get("agent_run_id")
                .and_then(Value::as_str)
                .map(|id| (id, record))
        })
        .collect();
    let mut violations = Vec::<Value>::new();
    let mut checked_links = 0usize;

    for record in query_executions {
        let has_retrieval = record
            .get("query_execution_id")
            .and_then(Value::as_str)
            .is_some_and(|query_id| {
                retrieval_runs.iter().any(|retrieval| {
                    retrieval.get("query_execution_id").and_then(Value::as_str) == Some(query_id)
                        && retrieval.get("parent_execution_id").and_then(Value::as_str)
                            == Some(parent_execution_id)
                })
            });
        let completed = record.get("status").and_then(Value::as_str) == Some("completed");
        if completed && has_retrieval && record.get("evidence_envelope").is_none_or(Value::is_null)
        {
            checked_links += 1;
            violations.push(json!({
                "code": "completed_query_missing_evidence_envelope",
                "record_type": "query_execution",
                "record_id": record.get("query_execution_id").and_then(Value::as_str).unwrap_or("unknown"),
                "message": "A completed QueryExecution with retrieval evidence must persist a matching Evidence Envelope."
            }));
        }
    }

    for record in retrieval_runs {
        checked_links += 1;
        let id = record
            .get("retrieval_run_id")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let linked_query = record
            .get("query_execution_id")
            .and_then(Value::as_str)
            .and_then(|query_id| query_by_id.get(query_id).copied());
        if record.get("parent_execution_id").and_then(Value::as_str) != Some(parent_execution_id)
            || linked_query.is_none()
            || linked_query
                .and_then(|query| query.get("parent_execution_id"))
                .and_then(Value::as_str)
                != Some(parent_execution_id)
        {
            violations.push(json!({
                "code": "retrieval_query_parent_mismatch",
                "record_type": "retrieval_run",
                "record_id": id,
                "message": "RetrievalRun must reference a QueryExecution belonging to the same Parent Execution."
            }));
        }
    }

    for record in dispatches {
        let Some(agent_run_id) = record.get("agent_run_id").and_then(Value::as_str) else {
            // A claimed dispatch may legitimately be waiting for its Agent Run,
            // but a running dispatch must already be bound to the persisted run.
            if record.get("status").and_then(Value::as_str) == Some("running") {
                checked_links += 1;
                violations.push(json!({
                    "code": "running_dispatch_missing_agent_run",
                    "record_type": "dag_dispatch",
                    "record_id": record.get("dispatch_id").and_then(Value::as_str).unwrap_or("unknown"),
                    "message": "A running DAG Dispatch must reference its persisted Agent Run."
                }));
            }
            continue;
        };
        checked_links += 1;
        let linked_run = agent_by_id.get(agent_run_id).copied();
        if record.get("parent_execution_id").and_then(Value::as_str) != Some(parent_execution_id)
            || linked_run
                .and_then(|run| run.get("parent_execution_id"))
                .and_then(Value::as_str)
                != Some(parent_execution_id)
        {
            violations.push(json!({
                "code": "dispatch_agent_parent_mismatch",
                "record_type": "dag_dispatch",
                "record_id": record.get("dispatch_id").and_then(Value::as_str).unwrap_or("unknown"),
                "linked_agent_run_id": agent_run_id,
                "message": "A DAG Dispatch and its Agent Run must share the same Parent Execution."
            }));
        }
    }

    for record in repair_attempts {
        checked_links += 1;
        let agent_run_id = record
            .get("agent_run_id")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let linked_run = agent_by_id.get(agent_run_id).copied();
        if record.get("parent_execution_id").and_then(Value::as_str) != Some(parent_execution_id)
            || linked_run
                .and_then(|run| run.get("parent_execution_id"))
                .and_then(Value::as_str)
                != Some(parent_execution_id)
        {
            violations.push(json!({
                "code": "repair_agent_parent_mismatch",
                "record_type": "repair_attempt",
                "record_id": record.get("repair_attempt_id").and_then(Value::as_str).unwrap_or("unknown"),
                "linked_agent_run_id": agent_run_id,
                "message": "A Self-Repair Attempt must reference an Agent Run in the same Parent Execution."
            }));
        }
    }

    for record in repair_lineage {
        checked_links += 1;
        if record.get("parent_execution_id").and_then(Value::as_str) != Some(parent_execution_id) {
            violations.push(json!({
                "code": "repair_lineage_parent_mismatch",
                "record_type": "repair_lineage",
                "record_id": record.get("lineage_event_id").and_then(Value::as_str).unwrap_or("unknown"),
                "message": "Repair lineage must retain the owning Parent Execution."
            }));
        }
    }

    json!({
        "status": if violations.is_empty() { "consistent" } else { "inconsistent" },
        "parent_execution_id": parent_execution_id,
        "checked_links": checked_links,
        "violation_count": violations.len(),
        "violations": violations
    })
}

/// opaque ID and every project is permission-checked before any records return.
pub async fn get_execution_trace(
    State(state): State<Arc<AppState>>,
    Path(parent_execution_id): Path<String>,
) -> ApiResult {
    if parent_execution_id.trim().is_empty()
        || parent_execution_id.len() > 128
        || parent_execution_id.contains('\0')
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Parent Execution ID is invalid",
        ));
    }

    let query_rows = sqlx::query(
        "SELECT qe.id,qe.parent_execution_id,qe.project_id,qe.status,qe.query_text,qe.message_id,qe.created_at,
                qe.outcome_json,m.evidence_envelope_json
         FROM query_executions qe
         LEFT JOIN messages m ON m.id=qe.message_id
         WHERE qe.parent_execution_id=?
         ORDER BY qe.created_at,qe.id",
    )
    .bind(&parent_execution_id)
    .fetch_all(&state.user_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let retrieval_rows = sqlx::query(
        "SELECT rr.id,rr.parent_execution_id,rr.query_execution_id,rr.strategy,rr.status,
                rr.metadata_json,rr.created_at,qe.project_id
         FROM retrieval_runs rr
         LEFT JOIN query_executions qe ON qe.id=rr.query_execution_id
         WHERE rr.parent_execution_id=?
         ORDER BY rr.created_at,rr.id",
    )
    .bind(&parent_execution_id)
    .fetch_all(&state.user_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let navigation_rows = sqlx::query(
        "SELECT link.trace_id,link.query_execution_id,link.parent_execution_id,link.project_id,
                trace.query_text,trace.strategy_json,trace.result_refs_json,trace.created_at
         FROM navigation_query_links link
         JOIN navigation_traces trace ON trace.id=link.trace_id
         WHERE link.parent_execution_id=?
         ORDER BY link.created_at,link.trace_id",
    )
    .bind(&parent_execution_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let agent_run_rows = sqlx::query(
        "SELECT id,parent_execution_id,project_id,conversation_id,status,request_text,started_at_unix,
                updated_at_unix,finished_at_unix
         FROM agent_runs WHERE parent_execution_id=?
         ORDER BY started_at_unix,id",
    )
    .bind(&parent_execution_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let dispatch_rows = sqlx::query(
        "SELECT id,parent_execution_id,project_id,task_id,agent_role,status,attempt,agent_run_id,
                lease_epoch,created_at_unix,updated_at_unix
         FROM agent_task_dispatches WHERE parent_execution_id=?
         ORDER BY created_at_unix,id",
    )
    .bind(&parent_execution_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let repair_attempt_rows = sqlx::query(
        "SELECT id,parent_execution_id,project_id,run_id,attempt_number,error_fingerprint,error_summary,created_at_unix
         FROM agent_run_repair_attempts WHERE parent_execution_id=?
         ORDER BY created_at_unix,id",
    )
    .bind(&parent_execution_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let asset_job_rows = sqlx::query(
        "SELECT link.job_id,link.project_id,link.run_id,link.action_key,
                link.asset_project_id,run.parent_execution_id,job.job_type,job.title,job.status,
                job.parent_job_id,job.revision_number,job.result_json,
                job.created_at_unix,job.updated_at_unix
         FROM agent_run_asset_jobs link
         JOIN agent_runs run ON run.id=link.run_id AND run.project_id=link.project_id
         JOIN asset_jobs job ON job.id=link.job_id
             AND job.asset_project_id=link.asset_project_id
         WHERE run.parent_execution_id=?
         ORDER BY link.created_at_unix,link.job_id",
    )
    .bind(&parent_execution_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let repair_lineage_rows = sqlx::query(
        "SELECT id,parent_execution_id,project_id,task_id,patch_batch_id,repair_id,parent_event_id,sequence,
                event_type,summary,created_at_unix
         FROM semantic_repair_lineage WHERE parent_execution_id=?
         ORDER BY created_at_unix,id",
    )
    .bind(&parent_execution_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let mut project_ids = BTreeSet::new();
    for row in &query_rows {
        if let Some(project_id) = row.get::<Option<String>, _>("project_id") {
            project_ids.insert(project_id);
        }
    }
    for row in &retrieval_rows {
        if let Some(project_id) = row.get::<Option<String>, _>("project_id") {
            project_ids.insert(project_id);
        }
    }
    for row in &navigation_rows {
        if let Some(project_id) = row.get::<Option<String>, _>("project_id") {
            project_ids.insert(project_id);
        }
    }
    for row in &agent_run_rows {
        project_ids.insert(row.get::<String, _>("project_id"));
    }
    for row in &dispatch_rows {
        project_ids.insert(row.get::<String, _>("project_id"));
    }
    for row in &repair_attempt_rows {
        project_ids.insert(row.get::<String, _>("project_id"));
    }
    for row in &asset_job_rows {
        project_ids.insert(row.get::<String, _>("project_id"));
    }
    for row in &repair_lineage_rows {
        project_ids.insert(row.get::<String, _>("project_id"));
    }

    for project_id in &project_ids {
        agent_control::require_permission(&state, project_id, "workspace.read", "project").await?;
    }

    let retrieval_runs: Vec<Value> = retrieval_rows
        .iter()
        .map(|row| {
            let metadata_raw: String = row.get("metadata_json");
            let metadata = serde_json::from_str::<Value>(&metadata_raw).unwrap_or(Value::Null);
            json!({
                "retrieval_run_id": row.get::<String, _>("id"),
                "parent_execution_id": row.get::<Option<String>, _>("parent_execution_id"),
                "project_id": row.get::<Option<String>, _>("project_id"),
                "query_execution_id": row.get::<String, _>("query_execution_id"),
                "strategy": row.get::<String, _>("strategy"),
                "status": row.get::<String, _>("status"),
                "metadata": metadata,
                "created_at": row.get::<String, _>("created_at")
            })
        })
        .collect();

    let navigation_traces: Vec<Value> = navigation_rows
        .iter()
        .map(|row| {
            let strategy_raw: String = row.get("strategy_json");
            let refs_raw: String = row.get("result_refs_json");
            json!({
                "navigation_trace_id": row.get::<String, _>("trace_id"),
                "query_execution_id": row.get::<String, _>("query_execution_id"),
                "parent_execution_id": row.get::<Option<String>, _>("parent_execution_id"),
                "project_id": row.get::<Option<String>, _>("project_id"),
                "query": row.get::<String, _>("query_text"),
                "strategy": serde_json::from_str::<Value>(&strategy_raw).unwrap_or(Value::Null),
                "evidence_refs": serde_json::from_str::<Value>(&refs_raw).unwrap_or(Value::Array(Vec::new())),
                "created_at": row.get::<String, _>("created_at")
            })
        })
        .collect();
    let mut navigation_traces_by_execution =
        group_navigation_traces_by_execution(&navigation_traces);

    // Keep every retrieval visible at the top level. Nested grouping is only
    // a convenience and must not hide rows with a mismatched execution link.
    let mut retrievals_by_execution = group_retrieval_runs_by_execution(&retrieval_runs);

    let query_executions: Vec<Value> = query_rows
        .iter()
        .map(|row| {
            let query_execution_id: String = row.get("id");
            let evidence_raw: Option<String> = row.get("evidence_envelope_json");
            let outcome_raw: Option<String> = row.get("outcome_json");
            let evidence_envelope = decode_evidence_envelope(
                evidence_raw.as_deref(),
                outcome_raw.as_deref(),
                &parent_execution_id,
                &query_execution_id,
                &retrieval_runs,
            );
            json!({
                "query_execution_id": query_execution_id,
                "parent_execution_id": row.get::<Option<String>, _>("parent_execution_id"),
                "project_id": row.get::<Option<String>, _>("project_id"),
                "status": row.get::<String, _>("status"),
                "query": row.get::<String, _>("query_text"),
                "message_id": row.get::<Option<String>, _>("message_id"),
                "created_at": row.get::<String, _>("created_at"),
                "retrieval_runs": retrievals_by_execution.remove(&query_execution_id).unwrap_or_default(),
                "navigation_traces": navigation_traces_by_execution.remove(&query_execution_id).unwrap_or_default(),
                "evidence_envelope": evidence_envelope
            })
        })
        .collect();

    let agent_runs: Vec<Value> = agent_run_rows
        .iter()
        .map(|row| {
            json!({
                "agent_run_id": row.get::<String, _>("id"),
                "parent_execution_id": row.get::<Option<String>, _>("parent_execution_id"),
                "project_id": row.get::<String, _>("project_id"),
                "conversation_id": row.get::<Option<String>, _>("conversation_id"),
                "status": row.get::<String, _>("status"),
                "request": row.get::<String, _>("request_text"),
                "started_at_unix": row.get::<i64, _>("started_at_unix"),
                "updated_at_unix": row.get::<i64, _>("updated_at_unix"),
                "finished_at_unix": row.get::<Option<i64>, _>("finished_at_unix")
            })
        })
        .collect();

    let dispatches: Vec<Value> = dispatch_rows
        .iter()
        .map(|row| {
            json!({
                "dispatch_id": row.get::<String, _>("id"),
                "parent_execution_id": row.get::<Option<String>, _>("parent_execution_id"),
                "project_id": row.get::<String, _>("project_id"),
                "task_id": row.get::<String, _>("task_id"),
                "agent_role": row.get::<String, _>("agent_role"),
                "status": row.get::<String, _>("status"),
                "attempt": row.get::<i64, _>("attempt"),
                "agent_run_id": row.get::<Option<String>, _>("agent_run_id"),
                "lease_epoch": row.get::<i64, _>("lease_epoch"),
                "created_at_unix": row.get::<i64, _>("created_at_unix"),
                "updated_at_unix": row.get::<i64, _>("updated_at_unix")
            })
        })
        .collect();

    let repair_attempts: Vec<Value> = repair_attempt_rows
        .iter()
        .map(|row| {
            json!({
                "repair_attempt_id": row.get::<String, _>("id"),
                "parent_execution_id": row.get::<Option<String>, _>("parent_execution_id"),
                "project_id": row.get::<String, _>("project_id"),
                "agent_run_id": row.get::<String, _>("run_id"),
                "attempt_number": row.get::<i64, _>("attempt_number"),
                "error_fingerprint": row.get::<String, _>("error_fingerprint"),
                "error_summary": row.get::<String, _>("error_summary"),
                "created_at_unix": row.get::<i64, _>("created_at_unix")
            })
        })
        .collect();

    let asset_jobs: Vec<Value> = asset_job_rows
        .iter()
        .map(|row| {
            let result_raw: Option<String> = row.get("result_json");
            let result = result_raw
                .as_deref()
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
            json!({
                "asset_job_id": row.get::<String, _>("job_id"),
                "project_id": row.get::<String, _>("project_id"),
                "agent_run_id": row.get::<String, _>("run_id"),
                "action_key": row.get::<String, _>("action_key"),
                "asset_project_id": row.get::<String, _>("asset_project_id"),
                "parent_execution_id": row.get::<Option<String>, _>("parent_execution_id"),
                "job_type": row.get::<String, _>("job_type"),
                "title": row.get::<String, _>("title"),
                "status": row.get::<String, _>("status"),
                "parent_job_id": row.get::<Option<String>, _>("parent_job_id"),
                "revision_number": row.get::<i64, _>("revision_number"),
                "result": result,
                "created_at_unix": row.get::<i64, _>("created_at_unix"),
                "updated_at_unix": row.get::<i64, _>("updated_at_unix")
            })
        })
        .collect();

    let repair_lineage: Vec<Value> = repair_lineage_rows
        .iter()
        .map(|row| {
            json!({
                "lineage_event_id": row.get::<String, _>("id"),
                "parent_execution_id": row.get::<Option<String>, _>("parent_execution_id"),
                "project_id": row.get::<String, _>("project_id"),
                "task_id": row.get::<Option<String>, _>("task_id"),
                "patch_batch_id": row.get::<String, _>("patch_batch_id"),
                "repair_id": row.get::<String, _>("repair_id"),
                "parent_event_id": row.get::<Option<String>, _>("parent_event_id"),
                "sequence": row.get::<i64, _>("sequence"),
                "event_type": row.get::<String, _>("event_type"),
                "summary": row.get::<String, _>("summary"),
                "created_at_unix": row.get::<i64, _>("created_at_unix")
            })
        })
        .collect();

    let integrity = trace_integrity_report(
        &parent_execution_id,
        &query_executions,
        &retrieval_runs,
        &agent_runs,
        &dispatches,
        &repair_attempts,
        &repair_lineage,
    );

    let total_records = query_executions.len()
        + retrieval_rows.len()
        + navigation_traces.len()
        + agent_runs.len()
        + dispatches.len()
        + asset_jobs.len()
        + repair_attempts.len()
        + repair_lineage.len();
    if total_records == 0 {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Parent Execution ID was not found",
        ));
    }

    Ok(Json(json!({
        "schema": "cr-execution-trace/1.1.0",
        "parent_execution_id": parent_execution_id,
        "integrity": integrity,
        "project_ids": project_ids,
        "counts": {
            "query_executions": query_executions.len(),
            "retrieval_runs": retrieval_rows.len(),
            "navigation_traces": navigation_traces.len(),
            "agent_runs": agent_runs.len(),
            "dag_dispatches": dispatches.len(),
            "asset_jobs": asset_jobs.len(),
            "repair_attempts": repair_attempts.len(),
            "repair_lineage_events": repair_lineage.len()
        },
        "query_executions": query_executions,
        "retrieval_runs": retrieval_runs,
        "navigation_traces": navigation_traces,
        "agent_runs": agent_runs,
        "dag_dispatches": dispatches,
        "asset_jobs": asset_jobs,
        "repair_attempts": repair_attempts,
        "repair_lineage": repair_lineage
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The databases intentionally have no cross-database FK; the opaque parent ID is the join key.
    #[tokio::test]
    async fn parent_execution_id_correlates_records_across_independent_databases() {
        use sqlx::sqlite::SqlitePoolOptions;

        let user_db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let agent_db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        sqlx::query(
            "CREATE TABLE query_executions (
                id TEXT PRIMARY KEY,
                parent_execution_id TEXT,
                project_id TEXT,
                status TEXT NOT NULL DEFAULT 'retrieved'
            )",
        )
        .execute(&user_db)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE retrieval_runs (
                id TEXT PRIMARY KEY,
                parent_execution_id TEXT NOT NULL,
                query_execution_id TEXT NOT NULL
            )",
        )
        .execute(&user_db)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE agent_runs (
                id TEXT PRIMARY KEY,
                parent_execution_id TEXT NOT NULL,
                project_id TEXT NOT NULL DEFAULT 'project-main'
            )",
        )
        .execute(&agent_db)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE agent_task_dispatches (
                id TEXT PRIMARY KEY,
                parent_execution_id TEXT NOT NULL,
                agent_run_id TEXT
            )",
        )
        .execute(&agent_db)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE agent_run_repair_attempts (
                id TEXT PRIMARY KEY,
                parent_execution_id TEXT NOT NULL,
                run_id TEXT NOT NULL
            )",
        )
        .execute(&agent_db)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE semantic_repair_lineage (
                id TEXT PRIMARY KEY,
                parent_execution_id TEXT NOT NULL
            )",
        )
        .execute(&agent_db)
        .await
        .unwrap();

        let parent_id = "parent-cross-db-1";
        sqlx::query(
            "INSERT INTO query_executions (id,parent_execution_id,project_id) VALUES (?,?,?)",
        )
        .bind("query-child-1")
        .bind(parent_id)
        .bind("project-main")
        .execute(&user_db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO retrieval_runs (id,parent_execution_id,query_execution_id) VALUES (?,?,?)",
        )
        .bind("retrieval-child-1")
        .bind(parent_id)
        .bind("query-child-1")
        .execute(&user_db)
        .await
        .unwrap();

        // A mismatched QueryExecution parent must not make the RetrievalRun
        // disappear or bypass the owning project's permission check.
        sqlx::query(
            "INSERT INTO query_executions (id,parent_execution_id,project_id) VALUES (?,?,?)",
        )
        .bind("query-child-mismatched")
        .bind("parent-unrelated")
        .bind("project-private")
        .execute(&user_db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO retrieval_runs (id,parent_execution_id,query_execution_id) VALUES (?,?,?)",
        )
        .bind("retrieval-child-mismatched")
        .bind(parent_id)
        .bind("query-child-mismatched")
        .execute(&user_db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_runs (id,parent_execution_id) VALUES (?,?)")
            .bind("agent-child-1")
            .bind(parent_id)
            .execute(&agent_db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_task_dispatches (id,parent_execution_id,agent_run_id) VALUES (?,?,?)")
            .bind("dispatch-child-1")
            .bind(parent_id)
            .bind("agent-child-1")
            .execute(&agent_db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO agent_run_repair_attempts (id,parent_execution_id,run_id) VALUES (?,?,?)",
        )
        .bind("repair-child-1")
        .bind(parent_id)
        .bind("agent-child-1")
        .execute(&agent_db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO semantic_repair_lineage (id,parent_execution_id) VALUES (?,?)")
            .bind("lineage-child-1")
            .bind(parent_id)
            .execute(&agent_db)
            .await
            .unwrap();

        // A second execution proves the trace query does not mix unrelated work.
        sqlx::query(
            "INSERT INTO query_executions (id,parent_execution_id,project_id) VALUES (?,?,?)",
        )
        .bind("query-child-unrelated")
        .bind("parent-unrelated")
        .bind("project-unrelated")
        .execute(&user_db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_runs (id,parent_execution_id) VALUES (?,?)")
            .bind("agent-child-unrelated")
            .bind("parent-unrelated")
            .execute(&agent_db)
            .await
            .unwrap();
        // Legacy rows have no correlation identity and must never be
        // attributed to a newly-created Parent Execution ID.
        sqlx::query("INSERT INTO query_executions (id,parent_execution_id) VALUES (?,NULL)")
            .bind("query-child-legacy")
            .execute(&user_db)
            .await
            .unwrap();
        // Agent DB migration gives legacy Agent Runs a synthetic, non-null
        // identity derived from their legacy dispatch rather than retaining NULL.
        sqlx::query("INSERT INTO agent_runs (id,parent_execution_id) VALUES (?,?)")
            .bind("agent-child-legacy")
            .bind("legacy-dispatch:dispatch-child-legacy")
            .execute(&agent_db)
            .await
            .unwrap();

        let user_query_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM query_executions WHERE parent_execution_id=?")
                .bind(parent_id)
                .fetch_one(&user_db)
                .await
                .unwrap();
        let retrieval_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM retrieval_runs WHERE parent_execution_id=?")
                .bind(parent_id)
                .fetch_one(&user_db)
                .await
                .unwrap();
        let agent_run_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs WHERE parent_execution_id=?")
                .bind(parent_id)
                .fetch_one(&agent_db)
                .await
                .unwrap();
        let dispatch_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_task_dispatches WHERE parent_execution_id=?",
        )
        .bind(parent_id)
        .fetch_one(&agent_db)
        .await
        .unwrap();
        let repair_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_run_repair_attempts WHERE parent_execution_id=?",
        )
        .bind(parent_id)
        .fetch_one(&agent_db)
        .await
        .unwrap();

        assert_eq!(user_query_count, 1);
        assert_eq!(retrieval_count, 2);

        let mismatched_retrieval_project: Option<String> = sqlx::query_scalar(
            "SELECT qe.project_id FROM retrieval_runs rr
             LEFT JOIN query_executions qe ON qe.id=rr.query_execution_id
             WHERE rr.parent_execution_id=? AND rr.id=?",
        )
        .bind(parent_id)
        .bind("retrieval-child-mismatched")
        .fetch_one(&user_db)
        .await
        .unwrap();
        assert_eq!(
            mismatched_retrieval_project.as_deref(),
            Some("project-private")
        );
        assert_eq!(agent_run_count, 1);
        assert_eq!(dispatch_count, 1);
        assert_eq!(repair_count, 1);

        let legacy_user_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM query_executions WHERE parent_execution_id IS NULL",
        )
        .fetch_one(&user_db)
        .await
        .unwrap();
        let legacy_agent_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_runs WHERE parent_execution_id LIKE 'legacy-dispatch:%'",
        )
        .fetch_one(&agent_db)
        .await
        .unwrap();

        assert_eq!(legacy_user_count, 1);
        assert_eq!(legacy_agent_count, 1);
        assert_eq!(
            user_query_count + retrieval_count + agent_run_count + dispatch_count + repair_count,
            6
        );

        // Read the persisted rows back from both independent databases and
        // evaluate their cross-stage joins using the same integrity contract
        // exposed by the Execution Trace API.
        let query_records = sqlx::query(
            "SELECT id,parent_execution_id,status FROM query_executions WHERE parent_execution_id=?",
        )
        .bind(parent_id)
        .fetch_all(&user_db)
        .await
        .unwrap()
        .iter()
        .map(|row| json!({
            "query_execution_id": row.get::<String,_>("id"),
            "parent_execution_id": row.get::<Option<String>,_>("parent_execution_id"),
            "status": row.get::<String,_>("status")
        }))
        .collect::<Vec<_>>();
        let retrieval_records = sqlx::query(
            "SELECT id,parent_execution_id,query_execution_id FROM retrieval_runs WHERE parent_execution_id=?",
        )
        .bind(parent_id)
        .fetch_all(&user_db)
        .await
        .unwrap()
        .iter()
        .map(|row| json!({
            "retrieval_run_id": row.get::<String,_>("id"),
            "parent_execution_id": row.get::<Option<String>,_>("parent_execution_id"),
            "query_execution_id": row.get::<String,_>("query_execution_id")
        }))
        .collect::<Vec<_>>();
        let agent_records = sqlx::query(
            "SELECT id,parent_execution_id FROM agent_runs WHERE parent_execution_id=?",
        )
        .bind(parent_id)
        .fetch_all(&agent_db)
        .await
        .unwrap()
        .iter()
        .map(|row| {
            json!({
                "agent_run_id": row.get::<String,_>("id"),
                "parent_execution_id": row.get::<Option<String>,_>("parent_execution_id")
            })
        })
        .collect::<Vec<_>>();
        let dispatch_records = sqlx::query(
            "SELECT id,parent_execution_id,agent_run_id FROM agent_task_dispatches WHERE parent_execution_id=?",
        )
        .bind(parent_id)
        .fetch_all(&agent_db)
        .await
        .unwrap()
        .iter()
        .map(|row| json!({
            "dispatch_id": row.get::<String,_>("id"),
            "parent_execution_id": row.get::<Option<String>,_>("parent_execution_id"),
            "agent_run_id": row.get::<Option<String>,_>("agent_run_id")
        }))
        .collect::<Vec<_>>();
        let repair_records = sqlx::query(
            "SELECT id,parent_execution_id,run_id FROM agent_run_repair_attempts WHERE parent_execution_id=?",
        )
        .bind(parent_id)
        .fetch_all(&agent_db)
        .await
        .unwrap()
        .iter()
        .map(|row| json!({
            "repair_attempt_id": row.get::<String,_>("id"),
            "parent_execution_id": row.get::<Option<String>,_>("parent_execution_id"),
            "agent_run_id": row.get::<String,_>("run_id")
        }))
        .collect::<Vec<_>>();
        let lineage_records = sqlx::query(
            "SELECT id,parent_execution_id FROM semantic_repair_lineage WHERE parent_execution_id=?",
        )
        .bind(parent_id)
        .fetch_all(&agent_db)
        .await
        .unwrap()
        .iter()
        .map(|row| json!({
            "lineage_event_id": row.get::<String,_>("id"),
            "parent_execution_id": row.get::<Option<String>,_>("parent_execution_id")
        }))
        .collect::<Vec<_>>();

        let integrity = trace_integrity_report(
            parent_id,
            &query_records,
            &retrieval_records,
            &agent_records,
            &dispatch_records,
            &repair_records,
            &lineage_records,
        );
        assert_eq!(integrity["status"], "inconsistent");
        assert_eq!(integrity["violation_count"], 1);
        assert_eq!(
            integrity["violations"][0]["code"],
            "retrieval_query_parent_mismatch"
        );
        user_db.close().await;
        agent_db.close().await;
    }

    #[test]
    fn trace_integrity_detects_cross_parent_retrieval_dispatch_and_repair_links() {
        let parent = "parent-expected";
        let queries = vec![json!({"query_execution_id":"query-1","parent_execution_id":parent})];
        let retrievals = vec![
            json!({"retrieval_run_id":"retrieval-good","query_execution_id":"query-1","parent_execution_id":parent}),
            json!({"retrieval_run_id":"retrieval-wrong","query_execution_id":"query-missing","parent_execution_id":parent}),
        ];
        let agents = vec![
            json!({"agent_run_id":"agent-1","parent_execution_id":parent}),
            json!({"agent_run_id":"agent-other","parent_execution_id":"parent-other"}),
        ];
        let dispatches = vec![
            json!({"dispatch_id":"dispatch-good","parent_execution_id":parent,"agent_run_id":"agent-1"}),
            json!({"dispatch_id":"dispatch-wrong","parent_execution_id":parent,"agent_run_id":"agent-other"}),
            json!({"dispatch_id":"dispatch-pending","parent_execution_id":parent,"agent_run_id":null}),
        ];
        let repairs = vec![
            json!({"repair_attempt_id":"repair-wrong","parent_execution_id":parent,"agent_run_id":"agent-other"}),
        ];
        let lineage =
            vec![json!({"lineage_event_id":"lineage-wrong","parent_execution_id":"parent-other"})];

        let report = trace_integrity_report(
            parent,
            &queries,
            &retrievals,
            &agents,
            &dispatches,
            &repairs,
            &lineage,
        );
        assert_eq!(report["status"], "inconsistent");
        assert_eq!(report["violation_count"], 4);
        let codes = report["violations"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["code"].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert!(codes.contains("retrieval_query_parent_mismatch"));
        assert!(codes.contains("dispatch_agent_parent_mismatch"));
        assert!(codes.contains("repair_agent_parent_mismatch"));
        assert!(codes.contains("repair_lineage_parent_mismatch"));
    }

    #[test]
    fn trace_integrity_requires_evidence_envelope_for_completed_retrieved_query() {
        let parent = "parent-evidence";
        let queries = vec![json!({
            "query_execution_id":"query-complete",
            "parent_execution_id":parent,
            "status":"completed",
            "evidence_envelope":null
        })];
        let retrievals = vec![json!({
            "retrieval_run_id":"retrieval-complete",
            "query_execution_id":"query-complete",
            "parent_execution_id":parent
        })];
        let report = trace_integrity_report(parent, &queries, &retrievals, &[], &[], &[], &[]);
        assert_eq!(report["status"], "inconsistent");
        assert_eq!(report["violation_count"], 1);
        assert_eq!(
            report["violations"][0]["code"],
            "completed_query_missing_evidence_envelope"
        );
    }

    #[test]
    fn trace_integrity_rejects_running_dispatch_without_agent_run_but_allows_claimed_dispatch() {
        let parent = "parent-running-dispatch";
        let dispatches = vec![
            json!({
                "dispatch_id":"dispatch-claimed",
                "parent_execution_id":parent,
                "status":"claimed",
                "agent_run_id":null
            }),
            json!({
                "dispatch_id":"dispatch-running",
                "parent_execution_id":parent,
                "status":"running",
                "agent_run_id":null
            }),
        ];

        let report = trace_integrity_report(parent, &[], &[], &[], &dispatches, &[], &[]);
        assert_eq!(report["status"], "inconsistent");
        assert_eq!(report["violation_count"], 1);
        assert_eq!(
            report["violations"][0]["code"],
            "running_dispatch_missing_agent_run"
        );
        assert_eq!(report["violations"][0]["record_id"], "dispatch-running");
    }

    #[test]
    fn trace_integrity_accepts_consistent_parent_chain_and_unassigned_dispatch() {
        let parent = "parent-1";
        let queries = vec![json!({"query_execution_id":"query-1","parent_execution_id":parent})];
        let retrievals = vec![
            json!({"retrieval_run_id":"retrieval-1","query_execution_id":"query-1","parent_execution_id":parent}),
        ];
        let agents = vec![json!({"agent_run_id":"agent-1","parent_execution_id":parent})];
        let dispatches = vec![
            json!({"dispatch_id":"dispatch-1","parent_execution_id":parent,"agent_run_id":"agent-1"}),
            json!({"dispatch_id":"dispatch-2","parent_execution_id":parent,"agent_run_id":null}),
        ];
        let repairs = vec![
            json!({"repair_attempt_id":"repair-1","parent_execution_id":parent,"agent_run_id":"agent-1"}),
        ];
        let lineage = vec![json!({"lineage_event_id":"lineage-1","parent_execution_id":parent})];

        let report = trace_integrity_report(
            parent,
            &queries,
            &retrievals,
            &agents,
            &dispatches,
            &repairs,
            &lineage,
        );
        assert_eq!(report["status"], "consistent");
        assert_eq!(report["violation_count"], 0);
        assert_eq!(report["checked_links"], 4);
    }

    #[test]
    fn navigation_traces_are_grouped_under_their_query_execution() {
        let traces = vec![
            json!({"navigation_trace_id":"nav-1","query_execution_id":"query-1"}),
            json!({"navigation_trace_id":"nav-2","query_execution_id":"query-1"}),
            json!({"navigation_trace_id":"nav-3","query_execution_id":"query-2"}),
        ];
        let grouped = group_navigation_traces_by_execution(&traces);
        assert_eq!(grouped.get("query-1").map(Vec::len), Some(2));
        assert_eq!(grouped.get("query-2").map(Vec::len), Some(1));
        assert_eq!(
            grouped.get("query-1").unwrap()[0]["navigation_trace_id"],
            "nav-1"
        );
    }

    #[test]
    fn retrieval_runs_remain_visible_when_parent_execution_links_are_inconsistent() {
        let retrievals = vec![
            json!({"retrieval_run_id": "linked", "query_execution_id": "query-1"}),
            json!({"retrieval_run_id": "orphaned", "query_execution_id": "query-other"}),
        ];
        let grouped = group_retrieval_runs_by_execution(&retrievals);

        assert_eq!(retrievals.len(), 2);
        assert_eq!(grouped.get("query-1").map(Vec::len), Some(1));
        assert_eq!(grouped.get("query-other").map(Vec::len), Some(1));
        assert_eq!(retrievals[1]["retrieval_run_id"], "orphaned");
    }

    #[test]
    fn evidence_envelope_falls_back_to_query_outcome_when_message_link_is_missing() {
        let outcome = json!({
            "answer_gate": "accepted",
            "evidence_envelope": {
                "parent_execution_id": "parent-1",
                "query_execution_id": "query-1",
                "retrieval_run_id": "retrieval-1",
                "evidence_ids": ["e1"]
            }
        });
        let outcome_raw = outcome.to_string();
        let decoded = decode_evidence_envelope(
            None,
            Some(&outcome_raw),
            "parent-1",
            "query-1",
            &[json!({
                "retrieval_run_id": "retrieval-1",
                "parent_execution_id": "parent-1",
                "query_execution_id": "query-1"
            })],
        )
        .unwrap();
        assert_eq!(decoded["parent_execution_id"], "parent-1");
        assert_eq!(decoded["evidence_ids"][0], "e1");
    }

    #[test]
    fn mismatched_message_evidence_falls_back_to_matching_query_outcome() {
        let message = json!({
            "parent_execution_id": "different-parent",
            "query_execution_id": "query-expected",
            "retrieval_run_id": "retrieval-1",
            "source": "wrong-execution"
        })
        .to_string();
        let outcome = json!({
            "evidence_envelope": {
                "parent_execution_id": "parent-expected",
                "query_execution_id": "query-expected",
                "retrieval_run_id": "retrieval-1",
                "source": "correct-execution"
            }
        })
        .to_string();

        let decoded = decode_evidence_envelope(
            Some(&message),
            Some(&outcome),
            "parent-expected",
            "query-expected",
            &[json!({
                "retrieval_run_id": "retrieval-1",
                "parent_execution_id": "parent-expected",
                "query_execution_id": "query-expected"
            })],
        )
        .unwrap();
        assert_eq!(decoded["source"], "correct-execution");
        assert_eq!(decoded["parent_execution_id"], "parent-expected");
    }

    #[test]
    fn mismatched_evidence_envelopes_are_not_returned_for_another_parent() {
        let message = json!({
            "parent_execution_id": "parent-a",
            "query_execution_id": "query-1",
            "retrieval_run_id": "retrieval-1"
        })
        .to_string();
        let outcome = json!({
            "evidence_envelope": {
                "parent_execution_id": "parent-b",
                "query_execution_id": "query-1",
                "retrieval_run_id": "retrieval-1"
            }
        })
        .to_string();

        assert!(decode_evidence_envelope(
            Some(&message),
            Some(&outcome),
            "parent-requested",
            "query-1",
            &[json!({
                "retrieval_run_id": "retrieval-1",
                "parent_execution_id": "parent-requested",
                "query_execution_id": "query-1"
            })],
        )
        .is_none());
    }

    #[test]
    fn evidence_envelope_from_another_query_execution_is_rejected() {
        let message = json!({
            "parent_execution_id": "parent-1",
            "query_execution_id": "query-other",
            "retrieval_run_id": "retrieval-1",
            "source": "wrong-query"
        })
        .to_string();
        let outcome = json!({
            "evidence_envelope": {
                "parent_execution_id": "parent-1",
                "query_execution_id": "query-other",
                "retrieval_run_id": "retrieval-1",
                "source": "wrong-query"
            }
        })
        .to_string();

        assert!(decode_evidence_envelope(
            Some(&message),
            Some(&outcome),
            "parent-1",
            "query-current",
            &[json!({
                "retrieval_run_id": "retrieval-1",
                "parent_execution_id": "parent-1",
                "query_execution_id": "query-current"
            })],
        )
        .is_none());
    }

    #[test]
    fn evidence_envelope_with_unlinked_retrieval_run_is_rejected() {
        let message = json!({
            "parent_execution_id": "parent-1",
            "query_execution_id": "query-1",
            "retrieval_run_id": "retrieval-from-another-query"
        })
        .to_string();
        let outcome = json!({
            "evidence_envelope": {
                "parent_execution_id": "parent-1",
                "query_execution_id": "query-1",
                "retrieval_run_id": "retrieval-from-another-query"
            }
        })
        .to_string();

        assert!(decode_evidence_envelope(
            Some(&message),
            Some(&outcome),
            "parent-1",
            "query-1",
            &[json!({
                "retrieval_run_id": "retrieval-current",
                "parent_execution_id": "parent-1",
                "query_execution_id": "query-1"
            })],
        )
        .is_none());
    }

    #[test]
    fn evidence_envelope_without_execution_identifiers_is_rejected() {
        let message = json!({
            "retrieval_run_id": "retrieval-1"
        })
        .to_string();
        let outcome = json!({
            "evidence_envelope": {
                "retrieval_run_id": "retrieval-1"
            }
        })
        .to_string();
        let retrievals = [json!({
            "retrieval_run_id": "retrieval-1",
            "parent_execution_id": "parent-1",
            "query_execution_id": "query-1"
        })];

        assert!(decode_evidence_envelope(
            Some(&message),
            Some(&outcome),
            "parent-1",
            "query-1",
            &retrievals,
        )
        .is_none());
    }

    #[test]
    fn persisted_message_evidence_envelope_takes_precedence_over_outcome_copy() {
        let message = json!({
            "source": "message",
            "parent_execution_id": "parent-message",
            "query_execution_id": "query-message",
            "retrieval_run_id": "retrieval-message"
        })
        .to_string();
        let outcome = json!({
            "evidence_envelope": {
                "source": "outcome",
                "parent_execution_id": "parent-message",
                "query_execution_id": "query-message",
                "retrieval_run_id": "retrieval-message"
            }
        })
        .to_string();
        let decoded = decode_evidence_envelope(
            Some(&message),
            Some(&outcome),
            "parent-message",
            "query-message",
            &[json!({
                "retrieval_run_id": "retrieval-message",
                "parent_execution_id": "parent-message",
                "query_execution_id": "query-message"
            })],
        )
        .unwrap();
        assert_eq!(decoded["source"], "message");
    }
}
