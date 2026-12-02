use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn authorize(headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    let expected = std::env::var("CRAI_CONTROL_TOKEN").unwrap_or_default();
    let supplied = headers
        .get("x-crai-control-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !(32..=256).contains(&expected.len())
        || supplied.len() != expected.len()
        || !expected
            .bytes()
            .zip(supplied.bytes())
            .fold(0u8, |diff, (a, b)| diff | (a ^ b))
            .eq(&0)
    {
        return Err(err(
            StatusCode::UNAUTHORIZED,
            "Valid CRAI control token required",
        ));
    }
    Ok(())
}

fn valid_role(role: &str) -> bool {
    matches!(role, "Architect" | "Developer" | "Reviewer" | "Tester")
}

pub(crate) fn validate_evidence_refs(value: &Value) -> Result<(), &'static str> {
    let refs = value.as_array().ok_or("evidence_refs must be an array")?;
    if refs.len() > 16 {
        return Err("At most 16 evidence references are allowed");
    }
    if value.to_string().len() > 16 * 1024 {
        return Err("Serialized evidence_refs must not exceed 16384 bytes");
    }
    for item in refs {
        let object = item
            .as_object()
            .ok_or("Each evidence reference must be an object")?;
        let kind = object.get("kind").and_then(Value::as_str).unwrap_or("");
        let locator = object.get("locator").and_then(Value::as_str).unwrap_or("");
        if !matches!(
            kind,
            "file" | "symbol" | "test" | "command" | "artifact" | "url" | "message"
        ) || locator.trim().is_empty()
            || locator.len() > 2048
        {
            return Err("Evidence reference requires a supported kind and non-empty locator (max 2048 bytes)");
        }
        if let Some(label) = object.get("label") {
            if !label.is_string() || label.as_str().unwrap_or_default().len() > 256 {
                return Err("Evidence label must be a string of at most 256 bytes");
            }
        }
        if let Some(digest) = object.get("sha256") {
            let digest = digest.as_str().ok_or("Evidence sha256 must be a string")?;
            if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("Evidence sha256 must contain exactly 64 hexadecimal characters");
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct SendMessage {
    pub task_id: String,
    pub dispatch_id: String,
    pub lease_owner: String,
    pub lease_epoch: i64,
    pub sender_role: String,
    pub recipient_role: String,
    pub message_type: String,
    pub body: String,
    pub evidence_refs: Value,
}

pub async fn send_message(
    State(state): State<Arc<AppState>>,
    Path((project_id, run_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<SendMessage>,
) -> ApiResult {
    authorize(&headers)?;
    if input.task_id.trim().is_empty()
        || input.task_id.len() > 128
        || input.dispatch_id.trim().is_empty()
        || input.dispatch_id.len() > 128
        || input.lease_owner.trim().is_empty()
        || input.lease_owner.len() > 256
        || input.lease_epoch < 1
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid task or dispatch lease identity",
        ));
    }
    if !valid_role(&input.sender_role) || !valid_role(&input.recipient_role) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Unsupported sender or recipient role",
        ));
    }
    if !matches!(
        input.message_type.as_str(),
        "request" | "response" | "finding" | "decision" | "handoff" | "status"
    ) {
        return Err(err(StatusCode::BAD_REQUEST, "Unsupported message_type"));
    }
    if input.body.trim().is_empty() || input.body.len() > 16 * 1024 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Message body must contain 1 to 16384 bytes",
        ));
    }
    validate_evidence_refs(&input.evidence_refs)
        .map_err(|message| err(StatusCode::BAD_REQUEST, message))?;

    let mut tx = state
        .agent_db
        .begin()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let lease = sqlx::query(
        "SELECT d.agent_role,d.lease_epoch,d.lease_owner,d.lease_expires_at_unix,d.status,d.agent_run_id
         FROM agent_task_dispatches d
         JOIN project_tasks t ON t.id=d.task_id AND t.project_id=d.project_id
         JOIN agent_runs r ON r.id=? AND r.project_id=d.project_id
             AND r.status='running' AND r.cancel_requested_at_unix IS NULL
             AND t.status='in_progress'
         WHERE d.id=? AND d.project_id=? AND d.task_id=?"
    )
    .bind(&run_id).bind(&input.dispatch_id).bind(&project_id).bind(&input.task_id)
    .fetch_optional(&mut *tx).await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(lease) = lease else {
        return Err(err(
            StatusCode::NOT_FOUND,
            "Matching task dispatch/run was not found",
        ));
    };
    let lease_role: String = lease.get("agent_role");
    let lease_epoch: i64 = lease.get("lease_epoch");
    let lease_owner: String = lease.get("lease_owner");
    let expires: i64 = lease.get("lease_expires_at_unix");
    let status: String = lease.get("status");
    let linked_run: Option<String> = lease.get("agent_run_id");
    if linked_run.as_deref() != Some(run_id.as_str()) {
        return Err(err(
            StatusCode::CONFLICT,
            "Dispatch is not linked to this Agent Run",
        ));
    }
    if lease_role != input.sender_role {
        return Err(err(
            StatusCode::FORBIDDEN,
            "Sender role does not own this dispatch",
        ));
    }
    if status != "running"
        || lease_epoch != input.lease_epoch
        || lease_owner != input.lease_owner
        || expires < now_unix()
    {
        return Err(err(
            StatusCode::CONFLICT,
            "Dispatch lease expired or was reassigned; stale message rejected",
        ));
    }
    let sequence: i64 = sqlx::query_scalar(
        "INSERT INTO agent_inter_message_cursors(run_id,task_id,last_sequence)
         VALUES(?,?,1)
         ON CONFLICT(run_id,task_id) DO UPDATE
         SET last_sequence=last_sequence+1
         RETURNING last_sequence",
    )
    .bind(&run_id)
    .bind(&input.task_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let id = Uuid::new_v4().to_string();
    let created = now_unix();
    let refs_json = input.evidence_refs.to_string();
    sqlx::query(
        "INSERT INTO agent_inter_messages
         (id,project_id,run_id,task_id,dispatch_id,lease_epoch,sequence,sender_role,recipient_role,message_type,body,evidence_refs_json,created_at_unix)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)"
    )
    .bind(&id).bind(&project_id).bind(&run_id).bind(&input.task_id)
    .bind(&input.dispatch_id).bind(input.lease_epoch).bind(sequence)
    .bind(&input.sender_role).bind(&input.recipient_role).bind(&input.message_type)
    .bind(&input.body).bind(&refs_json).bind(created)
    .execute(&mut *tx).await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    crate::agent_control::record_event_in_transaction(
        &mut *tx, &project_id, "agent.message_published", Some(&id),
        json!({"run_id":run_id,"task_id":input.task_id,"sequence":sequence,
            "sender_role":input.sender_role,"recipient_role":input.recipient_role,
            "message_type":input.message_type,"dispatch_id":input.dispatch_id,
            "lease_epoch":input.lease_epoch,"evidence_ref_count":input.evidence_refs.as_array().map(Vec::len).unwrap_or(0)})
    ).await.map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    tx.commit()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(
        json!({"message_id":id,"project_id":project_id,"run_id":run_id,
        "task_id":input.task_id,"sequence":sequence,"status":"published",
        "immutable":true,"lease_fenced":true}),
    ))
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub task_id: Option<String>,
    /// Per-task sequence cursor, or the sequence component of a global cursor.
    pub after_sequence: Option<i64>,
    /// Global cursor components. Both must be supplied together.
    pub after_created_at: Option<i64>,
    pub after_task_id: Option<String>,
    pub limit: Option<i64>,
}

fn validate_list_cursor(query: &ListQuery) -> Result<(), &'static str> {
    if query.after_sequence.is_some_and(|value| value < 0) {
        return Err("after_sequence must not be negative");
    }
    if let Some(task_id) = query.task_id.as_deref() {
        if task_id.trim().is_empty() || task_id.len() > 128 {
            return Err("task_id is invalid");
        }
        if query.after_created_at.is_some() || query.after_task_id.is_some() {
            return Err("Task-scoped pagination accepts only after_sequence");
        }
        return Ok(());
    }
    match (query.after_created_at, query.after_task_id.as_deref(), query.after_sequence) {
        (None, None, None) => Ok(()),
        (Some(created_at), Some(task_id), Some(_))
            if created_at >= 0 && !task_id.trim().is_empty() && task_id.len() <= 128 =>
        {
            Ok(())
        }
        _ => Err("Global pagination requires after_created_at, after_task_id, and after_sequence"),
    }
}

pub async fn list_messages(
    State(state): State<Arc<AppState>>,
    Path((project_id, run_id)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> ApiResult {
    authorize(&headers)?;
    validate_list_cursor(&query)
        .map_err(|message| err(StatusCode::BAD_REQUEST, message))?;
    let limit = query.limit.unwrap_or(100).clamp(1, 200);
    let run_exists: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM agent_runs WHERE id=? AND project_id=?")
            .bind(&run_id)
            .bind(&project_id)
            .fetch_optional(&state.agent_db)
            .await
            .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if run_exists.is_none() {
        return Err(err(StatusCode::NOT_FOUND, "Agent Run not found"));
    }
    let rows = if let Some(task_id) = query.task_id.as_deref() {
        sqlx::query(
            "SELECT id,task_id,sequence,sender_role,recipient_role,message_type,body,evidence_refs_json,dispatch_id,lease_epoch,created_at_unix
             FROM agent_inter_messages WHERE project_id=? AND run_id=? AND task_id=? AND sequence>?
             ORDER BY sequence ASC LIMIT ?"
        ).bind(&project_id).bind(&run_id).bind(task_id)
         .bind(query.after_sequence.unwrap_or(0)).bind(limit + 1)
         .fetch_all(&state.agent_db).await
    } else {
        sqlx::query(
            "SELECT id,task_id,sequence,sender_role,recipient_role,message_type,body,evidence_refs_json,dispatch_id,lease_epoch,created_at_unix
             FROM agent_inter_messages
             WHERE project_id=? AND run_id=? AND (
                 ? IS NULL
                 OR created_at_unix>?
                 OR (created_at_unix=? AND task_id>?)
                 OR (created_at_unix=? AND task_id=? AND sequence>?)
             )
             ORDER BY created_at_unix ASC,task_id ASC,sequence ASC LIMIT ?"
        ).bind(&project_id).bind(&run_id)
         .bind(query.after_created_at).bind(query.after_created_at)
         .bind(query.after_created_at).bind(query.after_task_id.as_deref())
         .bind(query.after_created_at).bind(query.after_task_id.as_deref())
         .bind(query.after_sequence.unwrap_or(0)).bind(limit + 1)
         .fetch_all(&state.agent_db).await
    }.map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let has_more = rows.len() > limit as usize;
    let next_cursor = rows.get(limit.saturating_sub(1) as usize).map(|row| {
        if query.task_id.is_some() {
            json!({"after_sequence":row.get::<i64,_>("sequence")})
        } else {
            json!({
                "after_created_at":row.get::<i64,_>("created_at_unix"),
                "after_task_id":row.get::<String,_>("task_id"),
                "after_sequence":row.get::<i64,_>("sequence")
            })
        }
    });
    let rows = rows.into_iter().take(limit as usize).collect::<Vec<_>>();
    let messages: Vec<Value> = rows.into_iter().map(|row| {
        let encoded: String = row.get("evidence_refs_json");
        json!({
            "id":row.get::<String,_>("id"),"task_id":row.get::<String,_>("task_id"),
            "sequence":row.get::<i64,_>("sequence"),"sender_role":row.get::<String,_>("sender_role"),
            "recipient_role":row.get::<String,_>("recipient_role"),"message_type":row.get::<String,_>("message_type"),
            "body":row.get::<String,_>("body"),
            "evidence_refs":serde_json::from_str::<Value>(&encoded).unwrap_or(json!([])),
            "dispatch_id":row.get::<String,_>("dispatch_id"),"lease_epoch":row.get::<i64,_>("lease_epoch"),
            "created_at_unix":row.get::<i64,_>("created_at_unix")
        })
    }).collect();
    Ok(Json(
        json!({"project_id":project_id,"run_id":run_id,"messages":messages,
        "has_more":has_more,"next_cursor":if has_more { next_cursor } else { None },
        "append_only":true,"sequence_scope":"per_run_and_task","lease_fenced":true}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evidence_reference_validation_accepts_grounded_refs() {
        assert!(validate_evidence_refs(
            &json!([{"kind":"file","locator":"src/main.rs","sha256":"a".repeat(64)}])
        )
        .is_ok());
    }

    #[test]
    fn evidence_reference_validation_rejects_unknown_or_unbounded_refs() {
        assert!(validate_evidence_refs(&json!([{"kind":"secret","locator":"x"}])).is_err());
        let too_many = std::iter::repeat(json!({"kind":"file","locator":"x"}))
            .take(17)
            .collect::<Vec<_>>();
        assert!(validate_evidence_refs(&json!(too_many)).is_err());
    }

    #[test]
    fn evidence_reference_validation_rejects_invalid_digest() {
        assert!(validate_evidence_refs(
            &json!([{"kind":"file","locator":"src/lib.rs","sha256":"bad"}])
        )
        .is_err());
    }

    #[test]
    fn message_list_cursor_requires_complete_scope_specific_keys() {
        let first_page = ListQuery {
            task_id: None,
            after_sequence: None,
            after_created_at: None,
            after_task_id: None,
            limit: Some(100),
        };
        assert!(validate_list_cursor(&first_page).is_ok());

        let global_page = ListQuery {
            task_id: None,
            after_sequence: Some(4),
            after_created_at: Some(1_800_000_000),
            after_task_id: Some("task-a".into()),
            limit: Some(100),
        };
        assert!(validate_list_cursor(&global_page).is_ok());

        let partial_global_page = ListQuery {
            after_task_id: Some("task-a".into()),
            ..first_page
        };
        assert!(validate_list_cursor(&partial_global_page).is_err());

        let task_page = ListQuery {
            task_id: Some("task-a".into()),
            after_sequence: Some(4),
            after_created_at: None,
            after_task_id: None,
            limit: Some(100),
        };
        assert!(validate_list_cursor(&task_page).is_ok());

        let mixed_scope = ListQuery {
            after_created_at: Some(1_800_000_000),
            ..task_page
        };
        assert!(validate_list_cursor(&mixed_scope).is_err());
    }

    #[test]
    fn role_and_message_type_are_closed_sets() {
        assert!(valid_role("Reviewer"));
        assert!(!valid_role("Shell"));
        assert!(matches!(
            "finding",
            "request" | "response" | "finding" | "decision" | "handoff" | "status"
        ));
        assert!(!matches!(
            "execute",
            "request" | "response" | "finding" | "decision" | "handoff" | "status"
        ));
    }
}
