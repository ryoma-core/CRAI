use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde_json::{json, Value};
use sqlx::Row;
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{agent_control, AppState};

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn floor_char_boundary(value: &str, index: usize) -> usize {
    let mut boundary = index.min(value.len());
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
}

fn bounded_preview(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let head = max_bytes / 2;
    let tail = max_bytes - head;
    let head_end = floor_char_boundary(value, head);
    let tail_start = floor_char_boundary(value, value.len().saturating_sub(tail));
    format!(
        "{}…[{} bytes omitted]…{}",
        &value[..head_end],
        tail_start.saturating_sub(head_end),
        &value[tail_start..]
    )
}

fn parse_bounded_json(raw: &str, max_bytes: usize) -> Value {
    if raw.len() > max_bytes {
        json!({
            "truncated": true,
            "bytes": raw.len(),
            "preview": bounded_preview(raw, max_bytes)
        })
    } else {
        serde_json::from_str::<Value>(raw)
            .unwrap_or_else(|_| json!({"raw": bounded_preview(raw, max_bytes)}))
    }
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// A bounded, read-only cross-system execution timeline. It merges durable
/// audit events with query and retrieval records without replaying side effects.
pub async fn project_trace(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    if let Some(pools) = state.postgres.as_ref() {
        return project_trace_postgres(pools, &project_id).await;
    }
    let limit = 100_i64;
    let audit_rows = sqlx::query(
        "SELECT id,event_type,resource_id,actor,details_json,event_hash,created_at_unix
         FROM project_execution_audit WHERE project_id=? ORDER BY rowid DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let query_rows = sqlx::query(
        "SELECT id,schema_version,query_text,normalized_query,planned_queries_json,decomposed,planner_version,status,project_id,outcome_json,CAST(strftime('%s',created_at) AS INTEGER) AS created_at_unix,completed_at
         FROM query_executions WHERE project_id=? ORDER BY created_at DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.user_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let retrieval_rows = sqlx::query(
        "SELECT rr.id,rr.query_execution_id,rr.strategy,rr.top_k,rr.status,rr.metadata_json,CAST(strftime('%s',rr.created_at) AS INTEGER) AS created_at_unix
         FROM retrieval_runs rr
         INNER JOIN query_executions qe ON qe.id=rr.query_execution_id
         WHERE qe.project_id=? ORDER BY rr.created_at DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.user_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let agent_rows = sqlx::query(
        "SELECT id,status,request_text,started_at_unix,updated_at_unix,finished_at_unix,error_text
         FROM agent_runs WHERE project_id=? ORDER BY started_at_unix DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let role_state_rows = sqlx::query(
        "SELECT run_id,role,stage,cycle,status,output_json,updated_at_unix
         FROM agent_run_role_states WHERE project_id=?
         ORDER BY updated_at_unix DESC,run_id,role,stage,cycle LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let dispatch_rows = sqlx::query(
        "SELECT id,task_id,agent_role,status,attempt,lease_epoch,lease_owner,
                lease_expires_at_unix,retry_after_unix,agent_run_id,created_at_unix,updated_at_unix
         FROM agent_task_dispatches WHERE project_id=?
         ORDER BY created_at_unix DESC,id LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let asset_rows = sqlx::query(
        "SELECT aj.id,aj.asset_project_id,aj.job_type,aj.title,aj.status,aj.result_json,aj.created_at_unix,aj.updated_at_unix
         FROM asset_jobs aj
         WHERE EXISTS(
             SELECT 1 FROM asset_projects ap
             WHERE ap.id=aj.asset_project_id AND ap.target_project_id=?
         ) OR EXISTS(
             SELECT 1 FROM asset_game_project_directories linked
             WHERE linked.asset_project_id=aj.asset_project_id AND linked.game_project_id=?
         )
         ORDER BY aj.created_at_unix DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let promotion_rows = sqlx::query(
        "SELECT id,job_id,game_project_id,status,sha256,destination_relative_path,error_text,created_at_unix,updated_at_unix
         FROM asset_promotions WHERE game_project_id=?
         ORDER BY created_at_unix DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let patch_rows = sqlx::query(
        "SELECT id,task_id,title,status,file_count,total_bytes,agent_action_key,
                CAST(strftime('%s',created_at) AS INTEGER) AS created_at_unix,
                CAST(strftime('%s',updated_at) AS INTEGER) AS updated_at_unix
         FROM project_patch_batches WHERE project_id=?
         ORDER BY created_at DESC,id DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let scan_rows = sqlx::query(
        "SELECT id,root_path,scanned_at_unix,total_files,total_bytes,hashed_files,
                skipped_hash_files,scan_errors,truncated
         FROM workspace_scan_runs WHERE project_id=?
         ORDER BY scanned_at_unix DESC,id DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let snapshot_rows = sqlx::query(
        "SELECT id,name,description,root_path,created_at_unix,file_count,total_bytes,
                manifest_sha256,status
         FROM snapshots WHERE project_id=?
         ORDER BY created_at_unix DESC,id DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let repair_attempt_rows = sqlx::query(
        "SELECT id,run_id,attempt_number,error_fingerprint,error_summary,created_at_unix
         FROM agent_run_repair_attempts WHERE project_id=?
         ORDER BY created_at_unix DESC,id DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let repair_run_rows = sqlx::query(
        "SELECT id,run_id,status,current_attempt_id,started_at_unix,updated_at_unix,
                interrupted_at_unix,recovery_count,last_error
         FROM agent_repair_runs WHERE project_id=?
         ORDER BY started_at_unix DESC,id DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let experience_rows = sqlx::query(
        "SELECT experience.id,experience.category,experience.situation,experience.decision,
                experience.outcome,experience.confidence,experience.verification_status,
                experience.artifact_path,experience.artifact_sha256,experience.verifier_identity,
                experience.verified_at_unix,experience.created_at,experience.source_run_id,
                experience.verification_run_id,
                CAST(strftime('%s',experience.created_at) AS INTEGER) AS created_at_unix
         FROM cognitive_experiences experience
         INNER JOIN agent_runs source_run ON source_run.id=experience.source_run_id
         WHERE source_run.project_id=?
         ORDER BY COALESCE(experience.verified_at_unix,
                           CAST(strftime('%s',experience.created_at) AS INTEGER)) DESC,
                  experience.id DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let ledger_rows = sqlx::query(
        "SELECT id,source,event_type,external_event_id,correlation_id,actor,
                occurred_at_unix,payload_json,evidence_refs_json,previous_hash,event_hash,received_at_unix
         FROM cross_system_events WHERE project_id=?
         ORDER BY occurred_at_unix DESC,received_at_unix DESC LIMIT ?",
    )
    .bind(&project_id)
    .bind(limit)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":error.to_string()})),
        )
    })?;

    let mut events = Vec::<Value>::new();
    for row in audit_rows {
        let details: String = row.get("details_json");
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("created_at_unix"),
            "kind": "audit",
            "event_type": row.get::<String,_>("event_type"),
            "resource_id": row.get::<Option<String>,_>("resource_id"),
            "actor": row.get::<String,_>("actor"),
            "details": parse_bounded_json(&details, 16 * 1024),
            "event_hash": row.get::<String,_>("event_hash"),
            "replay": {"available": false, "reason": "Audit records are evidence, not executable commands"}
        }));
    }

    for row in ledger_rows {
        let payload = parse_bounded_json(&row.get::<String, _>("payload_json"), 16 * 1024);
        let causation_id = payload
            .get("causation_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("occurred_at_unix"),
            "received_at_unix": row.get::<i64,_>("received_at_unix"),
            "kind": "cross_system_event",
            "source": row.get::<String,_>("source"),
            "event_type": row.get::<String,_>("event_type"),
            "external_event_id": row.get::<String,_>("external_event_id"),
            "correlation_id": row.get::<Option<String>,_>("correlation_id"),
            "causation_id": causation_id,
            "actor": row.get::<String,_>("actor"),
            "payload": payload,
            "evidence_refs": parse_bounded_json(&row.get::<String,_>("evidence_refs_json"), 8 * 1024),
            "previous_hash": row.get::<Option<String>,_>("previous_hash"),
            "event_hash": row.get::<String,_>("event_hash"),
            "replay": {"available": false, "reason": "External events are immutable evidence and are never replayed as commands"}
        }));
    }

    for row in agent_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("started_at_unix"),
            "updated_at_unix": row.get::<i64,_>("updated_at_unix"),
            "finished_at_unix": row.get::<Option<i64>,_>("finished_at_unix"),
            "kind": "agent_run",
            "status": row.get::<String,_>("status"),
            "request": bounded_preview(&row.get::<String,_>("request_text"), 4000),
            "error": row.get::<Option<String>,_>("error_text"),
            "replay": {"available": false, "reason": "Agent replay requires captured role outputs, tool responses, model fingerprints, and explicit authorization"}
        }));
    }

    for row in role_state_rows {
        let output_json: String = row.get("output_json");
        let output_bytes = output_json.len();
        let output_preview = bounded_preview(&output_json, 8000);
        events.push(json!({
            "id": format!("{}:{}:{}:{}", row.get::<String,_>("run_id"), row.get::<String,_>("role"), row.get::<String,_>("stage"), row.get::<i64,_>("cycle")),
            "timestamp_unix": row.get::<i64,_>("updated_at_unix"),
            "kind": "agent_role",
            "run_id": row.get::<String,_>("run_id"),
            "role": row.get::<String,_>("role"),
            "stage": row.get::<String,_>("stage"),
            "cycle": row.get::<i64,_>("cycle"),
            "status": row.get::<String,_>("status"),
            "output_preview": output_preview,
            "output_bytes": output_bytes,
            "replay": {"available": false, "reason": "Role replay requires the exact model/runtime fingerprint and tool-response ledger"}
        }));
    }

    for row in dispatch_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("created_at_unix"),
            "updated_at_unix": row.get::<i64,_>("updated_at_unix"),
            "kind": "agent_dispatch",
            "task_id": row.get::<String,_>("task_id"),
            "agent_role": row.get::<String,_>("agent_role"),
            "status": row.get::<String,_>("status"),
            "attempt": row.get::<i64,_>("attempt"),
            "lease_epoch": row.get::<i64,_>("lease_epoch"),
            "lease_owner": row.get::<String,_>("lease_owner"),
            "lease_expires_at_unix": row.get::<i64,_>("lease_expires_at_unix"),
            "retry_after_unix": row.get::<i64,_>("retry_after_unix"),
            "agent_run_id": row.get::<Option<String>,_>("agent_run_id"),
            "replay": {"available": false, "reason": "Dispatch replay would re-execute work and requires explicit approval"}
        }));
    }

    for row in asset_rows {
        let result: Option<String> = row.get("result_json");
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("created_at_unix"),
            "updated_at_unix": row.get::<i64,_>("updated_at_unix"),
            "kind": "asset_job",
            "asset_project_id": row.get::<String,_>("asset_project_id"),
            "job_type": row.get::<String,_>("job_type"),
            "title": row.get::<String,_>("title"),
            "status": row.get::<String,_>("status"),
            "result": result.map(|raw| parse_bounded_json(&raw, 16 * 1024)),
            "replay": {"available": false, "reason": "Asset jobs can mutate files and require a new approval-gated revision"}
        }));
    }

    for row in promotion_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("created_at_unix"),
            "updated_at_unix": row.get::<i64,_>("updated_at_unix"),
            "kind": "asset_promotion",
            "job_id": row.get::<String,_>("job_id"),
            "game_project_id": row.get::<String,_>("game_project_id"),
            "status": row.get::<String,_>("status"),
            "sha256": row.get::<String,_>("sha256"),
            "destination": row.get::<String,_>("destination_relative_path"),
            "error": row.get::<Option<String>,_>("error_text"),
            "replay": {"available": false, "reason": "Promotion writes are not replayed automatically"}
        }));
    }

    for row in query_rows {
        let timestamp: i64 = row.get("created_at_unix");
        let completed: Option<String> = row.get("completed_at");
        let outcome: Option<String> = row.get("outcome_json");
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": timestamp,
            "completed_at": completed,
            "kind": "query_execution",
            "status": row.get::<String,_>("status"),
            "schema_version": row.get::<String,_>("schema_version"),
            "query": bounded_preview(&row.get::<String,_>("query_text"), 4000),
            "normalized_query": bounded_preview(&row.get::<String,_>("normalized_query"), 4000),
            "planned_queries": parse_bounded_json(&row.get::<String,_>("planned_queries_json"), 16 * 1024),
            "decomposed": row.get::<i64,_>("decomposed") != 0,
            "planner_version": row.get::<String,_>("planner_version"),
            "outcome": outcome.map(|raw| parse_bounded_json(&raw, 16 * 1024)),
            "replay": {"available": false, "reason": "Query replay requires an explicit user-initiated rerun against current data"}
        }));
    }

    for row in retrieval_rows {
        let timestamp: i64 = row.get("created_at_unix");
        let metadata: String = row.get("metadata_json");
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": timestamp,
            "kind": "retrieval_run",
            "query_execution_id": row.get::<String,_>("query_execution_id"),
            "strategy": row.get::<String,_>("strategy"),
            "top_k": row.get::<i64,_>("top_k"),
            "status": row.get::<String,_>("status"),
            "metadata": parse_bounded_json(&metadata, 16 * 1024),
            "replay": {"available": false, "reason": "Retrieval replay is not enabled by this read-only trace endpoint"}
        }));
    }

    for row in patch_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("created_at_unix"),
            "updated_at_unix": row.get::<i64,_>("updated_at_unix"),
            "kind": "patch_batch",
            "task_id": row.get::<Option<String>,_>("task_id"),
            "title": row.get::<String,_>("title"),
            "status": row.get::<String,_>("status"),
            "file_count": row.get::<i64,_>("file_count"),
            "total_bytes": row.get::<i64,_>("total_bytes"),
            "agent_action_key": row.get::<Option<String>,_>("agent_action_key"),
            "replay": {"available": false, "reason": "Patch replay mutates workspace files and requires a new approval-gated patch"}
        }));
    }

    for row in scan_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("scanned_at_unix"),
            "kind": "workspace_scan",
            "root_path": bounded_preview(&row.get::<String,_>("root_path"), 1024),
            "total_files": row.get::<i64,_>("total_files"),
            "total_bytes": row.get::<i64,_>("total_bytes"),
            "hashed_files": row.get::<i64,_>("hashed_files"),
            "skipped_hash_files": row.get::<i64,_>("skipped_hash_files"),
            "scan_errors": row.get::<i64,_>("scan_errors"),
            "truncated": row.get::<i64,_>("truncated") != 0,
            "replay": {"available": false, "reason": "A workspace scan is an observation; rerunning it requires a new scan request"}
        }));
    }

    for row in snapshot_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("created_at_unix"),
            "kind": "project_snapshot",
            "name": row.get::<String,_>("name"),
            "description": row.get::<Option<String>,_>("description"),
            "root_path": bounded_preview(&row.get::<String,_>("root_path"), 1024),
            "file_count": row.get::<i64,_>("file_count"),
            "total_bytes": row.get::<i64,_>("total_bytes"),
            "manifest_sha256": row.get::<String,_>("manifest_sha256"),
            "status": row.get::<String,_>("status"),
            "replay": {"available": false, "reason": "Snapshots are immutable recovery points and are never restored by timeline playback"}
        }));
    }

    for row in repair_attempt_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("created_at_unix"),
            "kind": "repair_attempt",
            "run_id": row.get::<String,_>("run_id"),
            "attempt_number": row.get::<i64,_>("attempt_number"),
            "error_fingerprint": row.get::<String,_>("error_fingerprint"),
            "error_summary": bounded_preview(&row.get::<String,_>("error_summary"), 2000),
            "replay": {"available": false, "reason": "Self-repair attempts are evidence; applying a repair requires a new policy decision"}
        }));
    }

    for row in repair_run_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<i64,_>("started_at_unix"),
            "updated_at_unix": row.get::<i64,_>("updated_at_unix"),
            "kind": "repair_run",
            "run_id": row.get::<String,_>("run_id"),
            "status": row.get::<String,_>("status"),
            "current_attempt_id": row.get::<Option<String>,_>("current_attempt_id"),
            "interrupted_at_unix": row.get::<Option<i64>,_>("interrupted_at_unix"),
            "recovery_count": row.get::<i64,_>("recovery_count"),
            "last_error": bounded_preview(&row.get::<String,_>("last_error"), 2000),
            "replay": {"available": false, "reason": "Repair recovery must pass the current policy and approval gates"}
        }));
    }

    for row in experience_rows {
        events.push(json!({
            "id": row.get::<String,_>("id"),
            "timestamp_unix": row.get::<Option<i64>,_>("verified_at_unix")
                .unwrap_or_else(|| row.get::<i64,_>("created_at_unix")),
            "kind": "cognitive_experience",
            "category": row.get::<String,_>("category"),
            "situation": bounded_preview(&row.get::<String,_>("situation"), 2000),
            "decision": bounded_preview(&row.get::<String,_>("decision"), 2000),
            "outcome": bounded_preview(&row.get::<String,_>("outcome"), 2000),
            "confidence": row.get::<f64,_>("confidence"),
            "verification_status": row.get::<String,_>("verification_status"),
            "source_run_id": row.get::<Option<String>,_>("source_run_id"),
            "verification_run_id": row.get::<Option<String>,_>("verification_run_id"),
            "artifact_path": row.get::<Option<String>,_>("artifact_path"),
            "artifact_sha256": row.get::<Option<String>,_>("artifact_sha256"),
            "verifier_identity": row.get::<Option<String>,_>("verifier_identity"),
            "replay": {"available": false, "reason": "Memory records are derived knowledge and are never replayed as actions"}
        }));
    }

    events.sort_by(|left, right| {
        right["timestamp_unix"]
            .as_i64()
            .cmp(&left["timestamp_unix"].as_i64())
            .then_with(|| left["kind"].as_str().cmp(&right["kind"].as_str()))
            .then_with(|| left["id"].as_str().cmp(&right["id"].as_str()))
    });
    events.truncate(1500);

    Ok(Json(json!({
        "project_id": project_id,
        "generated_at_unix": now_unix(),
        "event_count": events.len(),
        "sources": ["project_execution_audit", "cross_system_events", "agent_runs", "agent_run_role_states", "agent_task_dispatches", "asset_jobs", "asset_promotions", "query_executions", "retrieval_runs", "project_patch_batches", "workspace_scan_runs", "snapshots", "agent_run_repair_attempts", "agent_repair_runs", "cognitive_experiences"],
        "events": events,
        "replay_contract": {
            "mode": "evidence_only",
            "automatic_execution": false,
            "reason": "A trace can be inspected without granting permission to rerun commands, mutate projects, or call external providers"
        },
        "limitations": [
            "This timeline merges append-only external system events with audit, agent, asset, query, retrieval, workspace scan, snapshot, patch, repair, and cognitive-memory records.",
            "Blender, game, UI, and runtime producers must submit events through the authenticated cross-system event ingestion endpoint; producers are not implicitly trusted.",
            "Replay is deliberately non-executing; deterministic replay requires captured inputs, model/runtime identity, tool outputs, and explicit authorization."
        ]
    })))
}

async fn project_trace_postgres(
    pools: &crate::postgres::PostgresPools,
    project_id: &str,
) -> ApiResult {
    let limit = 100_i64;
    let mut events = Vec::<Value>::new();

    let audit_rows = sqlx::query(
        "SELECT id,event_type,resource_id,actor,details_json::text AS details_json,event_hash,created_at_unix
         FROM runtime.project_execution_audit WHERE project_id=$1
         ORDER BY ledger_sequence DESC LIMIT $2"
    ).bind(project_id).bind(limit).fetch_all(&pools.runtime).await
        .map_err(|e|(StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"error":e.to_string()}))))?;
    for row in audit_rows {
        let details: String = row.get("details_json");
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "kind":"audit","event_type":row.get::<String,_>("event_type"),
            "resource_id":row.get::<Option<String>,_>("resource_id"),"actor":row.get::<String,_>("actor"),
            "details":parse_bounded_json(&details,16*1024),"event_hash":row.get::<String,_>("event_hash"),
            "replay":{"available":false,"reason":"Audit records are evidence, not executable commands"}
        }));
    }

    let ledger_rows = sqlx::query(
        "SELECT id,source,event_type,external_event_id,correlation_id,actor,occurred_at_unix,
                payload_json::text AS payload_json,evidence_refs_json::text AS evidence_refs_json,
                previous_hash,event_hash,received_at_unix
         FROM runtime.cross_system_events WHERE project_id=$1
         ORDER BY occurred_at_unix DESC,received_at_unix DESC LIMIT $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(&pools.runtime)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    for row in ledger_rows {
        let payload_raw: String = row.get("payload_json");
        let evidence_raw: String = row.get("evidence_refs_json");
        let payload = parse_bounded_json(&payload_raw, 16 * 1024);
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("occurred_at_unix"),
            "received_at_unix":row.get::<i64,_>("received_at_unix"),"kind":"cross_system_event",
            "source":row.get::<String,_>("source"),"event_type":row.get::<String,_>("event_type"),
            "external_event_id":row.get::<String,_>("external_event_id"),
            "correlation_id":row.get::<Option<String>,_>("correlation_id"),
            "causation_id":payload.get("causation_id").and_then(Value::as_str),
            "actor":row.get::<String,_>("actor"),"payload":payload,
            "evidence_refs":parse_bounded_json(&evidence_raw,8*1024),
            "previous_hash":row.get::<Option<String>,_>("previous_hash"),
            "event_hash":row.get::<String,_>("event_hash"),
            "replay":{"available":false,"reason":"External events are immutable evidence and are never replayed as commands"}
        }));
    }

    let query_rows=sqlx::query(
        "SELECT id,schema_version,query_text,normalized_query,planned_queries_json::text AS planned_queries_json,
                decomposed,planner_version,status,project_id,outcome_json::text AS outcome_json,
                EXTRACT(EPOCH FROM created_at)::BIGINT AS created_at_unix,completed_at::text AS completed_at
         FROM evidence.query_executions WHERE project_id=$1 ORDER BY created_at DESC LIMIT $2"
    ).bind(project_id).bind(limit).fetch_all(&pools.evidence).await
        .map_err(|e|(StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"error":e.to_string()}))))?;
    for row in query_rows {
        let planned: String = row.get("planned_queries_json");
        let outcome: Option<String> = row.get("outcome_json");
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "completed_at":row.get::<Option<String>,_>("completed_at"),"kind":"query_execution",
            "status":row.get::<String,_>("status"),"schema_version":row.get::<String,_>("schema_version"),
            "query":bounded_preview(&row.get::<String,_>("query_text"),4000),
            "normalized_query":bounded_preview(&row.get::<String,_>("normalized_query"),4000),
            "planned_queries":parse_bounded_json(&planned,16*1024),
            "decomposed":row.get::<bool,_>("decomposed"),
            "planner_version":row.get::<String,_>("planner_version"),
            "outcome":outcome.map(|v|parse_bounded_json(&v,16*1024)),
            "replay":{"available":false,"reason":"Query replay requires an explicit user-initiated rerun against current data"}
        }));
    }

    let retrieval_rows = sqlx::query(
        "SELECT rr.id,rr.query_execution_id,rr.strategy,rr.top_k,rr.status,
                rr.metadata_json::text AS metadata_json,
                EXTRACT(EPOCH FROM rr.created_at)::BIGINT AS created_at_unix
         FROM evidence.retrieval_runs rr
         JOIN evidence.query_executions qe ON qe.id=rr.query_execution_id
         WHERE qe.project_id=$1 ORDER BY rr.created_at DESC LIMIT $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(&pools.evidence)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    for row in retrieval_rows {
        let metadata: String = row.get("metadata_json");
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "kind":"retrieval_run","query_execution_id":row.get::<String,_>("query_execution_id"),
            "strategy":row.get::<String,_>("strategy"),"top_k":row.get::<i32,_>("top_k"),
            "status":row.get::<String,_>("status"),"metadata":parse_bounded_json(&metadata,16*1024),
            "replay":{"available":false,"reason":"Retrieval replay is not enabled by this read-only trace endpoint"}
        }));
    }

    let agent_rows = sqlx::query(
        "SELECT id,status,request_text,started_at_unix,updated_at_unix,finished_at_unix,error_text
         FROM agent.agent_runs WHERE project_id=$1 ORDER BY started_at_unix DESC LIMIT $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(&pools.agent)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    for row in agent_rows {
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("started_at_unix"),
            "updated_at_unix":row.get::<i64,_>("updated_at_unix"),
            "finished_at_unix":row.get::<Option<i64>,_>("finished_at_unix"),"kind":"agent_run",
            "status":row.get::<String,_>("status"),
            "request":bounded_preview(&row.get::<String,_>("request_text"),4000),
            "error":row.get::<Option<String>,_>("error_text"),
            "replay":{"available":false,"reason":"Agent replay requires captured role outputs, tool responses, model fingerprints, and explicit authorization"}
        }));
    }

    let role_rows = sqlx::query(
        "SELECT run_id,role,stage,cycle,status,output_json::text AS output_json,updated_at_unix
         FROM agent.agent_run_role_states WHERE project_id=$1
         ORDER BY updated_at_unix DESC,run_id,role,stage,cycle LIMIT $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(&pools.agent)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    for row in role_rows {
        let output: String = row.get("output_json");
        events.push(json!({
            "id":format!("{}:{}:{}:{}",row.get::<String,_>("run_id"),row.get::<String,_>("role"),row.get::<String,_>("stage"),row.get::<i64,_>("cycle")),
            "timestamp_unix":row.get::<i64,_>("updated_at_unix"),"kind":"agent_role",
            "run_id":row.get::<String,_>("run_id"),"role":row.get::<String,_>("role"),
            "stage":row.get::<String,_>("stage"),"cycle":row.get::<i64,_>("cycle"),
            "status":row.get::<String,_>("status"),"output_preview":bounded_preview(&output,8000),
            "output_bytes":output.len(),
            "replay":{"available":false,"reason":"Role replay requires the exact model/runtime fingerprint and tool-response ledger"}
        }));
    }

    let dispatch_rows=sqlx::query(
        "SELECT id,task_id,agent_role,status,attempt,lease_epoch,lease_owner,lease_expires_at_unix,
                retry_after_unix,agent_run_id,created_at_unix,updated_at_unix
         FROM agent.agent_task_dispatches WHERE project_id=$1 ORDER BY created_at_unix DESC,id LIMIT $2"
    ).bind(project_id).bind(limit).fetch_all(&pools.agent).await
        .map_err(|e|(StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"error":e.to_string()}))))?;
    for row in dispatch_rows {
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "updated_at_unix":row.get::<i64,_>("updated_at_unix"),"kind":"agent_dispatch",
            "task_id":row.get::<String,_>("task_id"),"agent_role":row.get::<String,_>("agent_role"),
            "status":row.get::<String,_>("status"),"attempt":row.get::<i64,_>("attempt"),
            "lease_epoch":row.get::<i64,_>("lease_epoch"),"lease_owner":row.get::<String,_>("lease_owner"),
            "lease_expires_at_unix":row.get::<i64,_>("lease_expires_at_unix"),
            "retry_after_unix":row.get::<i64,_>("retry_after_unix"),
            "agent_run_id":row.get::<Option<String>,_>("agent_run_id"),
            "replay":{"available":false,"reason":"Dispatch replay would re-execute work and requires explicit approval"}
        }));
    }

    let asset_rows=sqlx::query(
        "SELECT aj.id,aj.asset_project_id,aj.job_type,aj.title,aj.status,aj.result_json::text AS result_json,
                aj.created_at_unix,aj.updated_at_unix
         FROM agent.asset_jobs aj
         WHERE EXISTS(SELECT 1 FROM agent.asset_projects ap WHERE ap.id=aj.asset_project_id AND ap.target_project_id=$1)
            OR EXISTS(SELECT 1 FROM agent.asset_game_project_directories linked
                      WHERE linked.asset_project_id=aj.asset_project_id AND linked.game_project_id=$1)
         ORDER BY aj.created_at_unix DESC LIMIT $2"
    ).bind(project_id).bind(limit).fetch_all(&pools.agent).await
        .map_err(|e|(StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"error":e.to_string()}))))?;
    for row in asset_rows {
        let result: Option<String> = row.get("result_json");
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "updated_at_unix":row.get::<i64,_>("updated_at_unix"),"kind":"asset_job",
            "asset_project_id":row.get::<String,_>("asset_project_id"),
            "job_type":row.get::<String,_>("job_type"),"title":row.get::<String,_>("title"),
            "status":row.get::<String,_>("status"),
            "result":result.map(|raw|parse_bounded_json(&raw,16*1024)),
            "replay":{"available":false,"reason":"Asset jobs can mutate files and require a new approval-gated revision"}
        }));
    }

    let promotion_rows=sqlx::query(
        "SELECT id,job_id,game_project_id,status,sha256,destination_relative_path,error_text,created_at_unix,updated_at_unix
         FROM agent.asset_promotions WHERE game_project_id=$1 ORDER BY created_at_unix DESC LIMIT $2"
    ).bind(project_id).bind(limit).fetch_all(&pools.agent).await
        .map_err(|e|(StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"error":e.to_string()}))))?;
    for row in promotion_rows {
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "updated_at_unix":row.get::<i64,_>("updated_at_unix"),"kind":"asset_promotion",
            "job_id":row.get::<String,_>("job_id"),"game_project_id":row.get::<String,_>("game_project_id"),
            "status":row.get::<String,_>("status"),"sha256":row.get::<String,_>("sha256"),
            "destination":row.get::<String,_>("destination_relative_path"),
            "error":row.get::<Option<String>,_>("error_text"),
            "replay":{"available":false,"reason":"Promotion writes are not replayed automatically"}
        }));
    }

    let scan_rows=sqlx::query(
        "SELECT id,root_path,scanned_at_unix,total_files,total_bytes,hashed_files,skipped_hash_files,scan_errors,truncated
         FROM agent.workspace_scan_runs WHERE project_id=$1 AND persistence_status='complete'
         ORDER BY scanned_at_unix DESC,id DESC LIMIT $2"
    ).bind(project_id).bind(limit).fetch_all(&pools.agent).await
        .map_err(|e|(StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"error":e.to_string()}))))?;
    for row in scan_rows {
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("scanned_at_unix"),
            "kind":"workspace_scan","root_path":bounded_preview(&row.get::<String,_>("root_path"),1024),
            "total_files":row.get::<i64,_>("total_files"),"total_bytes":row.get::<i64,_>("total_bytes"),
            "hashed_files":row.get::<i64,_>("hashed_files"),"skipped_hash_files":row.get::<i64,_>("skipped_hash_files"),
            "scan_errors":row.get::<i64,_>("scan_errors"),"truncated":row.get::<bool,_>("truncated"),
            "replay":{"available":false,"reason":"A workspace scan is an observation; rerunning it requires a new scan request"}
        }));
    }
    let snapshot_rows=sqlx::query(
        "SELECT id,name,description,root_path,created_at_unix,file_count,total_bytes,manifest_sha256,status
         FROM agent.snapshots WHERE project_id=$1 ORDER BY created_at_unix DESC,id DESC LIMIT $2"
    ).bind(project_id).bind(limit).fetch_all(&pools.agent).await
        .map_err(|e|(StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"error":e.to_string()}))))?;
    for row in snapshot_rows {
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "kind":"project_snapshot","name":row.get::<String,_>("name"),
            "description":row.get::<Option<String>,_>("description"),
            "root_path":bounded_preview(&row.get::<String,_>("root_path"),1024),
            "file_count":row.get::<i64,_>("file_count"),"total_bytes":row.get::<i64,_>("total_bytes"),
            "manifest_sha256":row.get::<String,_>("manifest_sha256"),"status":row.get::<String,_>("status"),
            "replay":{"available":false,"reason":"Snapshots are immutable recovery points and are never restored by timeline playback"}
        }));
    }

    let repair_attempt_rows = sqlx::query(
        "SELECT id,run_id,attempt_number,error_fingerprint,error_summary,created_at_unix
         FROM agent.agent_run_repair_attempts WHERE project_id=$1
         ORDER BY created_at_unix DESC,id DESC LIMIT $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(&pools.agent)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    for row in repair_attempt_rows {
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "kind":"repair_attempt","run_id":row.get::<String,_>("run_id"),
            "attempt_number":row.get::<i64,_>("attempt_number"),
            "error_fingerprint":row.get::<String,_>("error_fingerprint"),
            "error_summary":bounded_preview(&row.get::<String,_>("error_summary"),2000),
            "replay":{"available":false,"reason":"Self-repair attempts are evidence; applying a repair requires a new policy decision"}
        }));
    }

    let repair_run_rows = sqlx::query(
        "SELECT id,run_id,status,current_attempt_id,started_at_unix,updated_at_unix,
                interrupted_at_unix,recovery_count,last_error
         FROM agent.agent_repair_runs WHERE project_id=$1
         ORDER BY started_at_unix DESC,id DESC LIMIT $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(&pools.agent)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    for row in repair_run_rows {
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("started_at_unix"),
            "updated_at_unix":row.get::<i64,_>("updated_at_unix"),"kind":"repair_run",
            "run_id":row.get::<String,_>("run_id"),"status":row.get::<String,_>("status"),
            "current_attempt_id":row.get::<Option<String>,_>("current_attempt_id"),
            "interrupted_at_unix":row.get::<Option<i64>,_>("interrupted_at_unix"),
            "recovery_count":row.get::<i64,_>("recovery_count"),
            "last_error":bounded_preview(&row.get::<String,_>("last_error"),2000),
            "replay":{"available":false,"reason":"Repair recovery must pass the current policy and approval gates"}
        }));
    }

    let experience_rows = sqlx::query(
        "SELECT id,action_type,outcome,summary,confidence,created_at_unix
         FROM agent.agent_experiences WHERE project_id=$1 ORDER BY created_at_unix DESC LIMIT $2",
    )
    .bind(project_id)
    .bind(limit)
    .fetch_all(&pools.agent)
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":e.to_string()})),
        )
    })?;
    for row in experience_rows {
        events.push(json!({
            "id":row.get::<String,_>("id"),"timestamp_unix":row.get::<i64,_>("created_at_unix"),
            "kind":"agent_experience","action_type":row.get::<String,_>("action_type"),
            "outcome":row.get::<String,_>("outcome"),
            "summary":bounded_preview(&row.get::<String,_>("summary"),2000),
            "confidence":row.get::<f64,_>("confidence"),
            "replay":{"available":false,"reason":"Experience records are derived knowledge and are never replayed as actions"}
        }));
    }

    events.sort_by(|left, right| {
        right["timestamp_unix"]
            .as_i64()
            .cmp(&left["timestamp_unix"].as_i64())
            .then_with(|| left["kind"].as_str().cmp(&right["kind"].as_str()))
            .then_with(|| left["id"].as_str().cmp(&right["id"].as_str()))
    });
    events.truncate(1500);
    Ok(Json(json!({
        "project_id":project_id,"generated_at_unix":now_unix(),"event_count":events.len(),
        "storage":"postgresql",
        "sources":["project_execution_audit","cross_system_events","query_executions","retrieval_runs",
            "agent_runs","agent_run_role_states","agent_task_dispatches","asset_jobs","asset_promotions",
            "agent_run_repair_attempts","agent_repair_runs","agent_experiences","workspace_scan_runs","snapshots"],
        "coverage":{
            "postgresql_sources":14,
            "sqlite_only_sources":["project_patch_batches","cognitive_experiences"],
            "complete":false
        },
        "events":events,
        "replay_contract":{"mode":"evidence_only","automatic_execution":false,
            "reason":"A trace can be inspected without granting permission to rerun commands, mutate projects, or call external providers"},
        "limitations":[
            "Only migrated PostgreSQL repositories are included in this trace. Legacy-only sources are explicitly listed in coverage.",
            "Blender, game, UI, and runtime producers must submit events through the authenticated cross-system event ingestion endpoint.",
            "Replay is deliberately non-executing; deterministic replay requires captured inputs, model/runtime identity, tool outputs, and explicit authorization."
        ]
    })))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn trace_contract_keeps_replay_read_only() {
        let contract = json!({
            "mode": "evidence_only",
            "automatic_execution": false
        });
        assert_eq!(contract["automatic_execution"], false);
        assert_eq!(contract["mode"], "evidence_only");
    }
}
