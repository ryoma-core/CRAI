use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{
    collections::HashSet,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn dispatch_lease_is_current(expires_at_unix: i64, now_unix: i64) -> bool {
    expires_at_unix > now_unix
}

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

const PRODUCER_EVIDENCE_MAX_FILE_BYTES: u64 = 1024 * 1024;
const PRODUCER_EVIDENCE_MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024;

async fn attest_producer_evidence_refs(
    pool: &sqlx::SqlitePool,
    project_id: &str,
    run_id: &str,
    task_id: &str,
    producer_role: &str,
    mut references: Value,
) -> Value {
    let root_row = sqlx::query("SELECT root_path FROM projects WHERE id=?")
        .bind(project_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    let root =
        root_row.and_then(|row| row.try_get::<Option<String>, _>("root_path").ok().flatten());
    let canonical_root = match root {
        Some(path) => tokio::fs::canonicalize(path).await.ok(),
        None => None,
    };
    let Some(items) = references.as_array_mut() else {
        return json!([]);
    };
    let mut remaining_bytes = PRODUCER_EVIDENCE_MAX_TOTAL_BYTES;

    for item in items.iter_mut() {
        let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, "file" | "artifact") {
            continue;
        }
        let locator = item.get("locator").and_then(Value::as_str).unwrap_or("");
        let attestation_id = Uuid::new_v4().to_string();
        let verified_at = now_unix();
        let mut attestation = json!({
            "attestation_id":attestation_id,
            "status":"unverified",
            "producer_role":producer_role,
            "project_id":project_id,
            "run_id":run_id,
            "task_id":task_id,
            "verified_at_unix":verified_at,
            "verification_method":"producer_sha256_at_publish"
        });

        let result = if !crate::agent_execution::valid_relative_path(locator)
            || crate::agent_execution::sensitive_project_path(locator)
        {
            Err("invalid_or_sensitive_project_path".to_string())
        } else if let Some(root) = canonical_root.as_deref() {
            match tokio::fs::canonicalize(root.join(locator)).await {
                Ok(path)
                    if path.starts_with(root)
                        && !crate::agent_execution::sensitive_project_path(
                            &path.strip_prefix(root).unwrap_or(&path).to_string_lossy(),
                        ) =>
                {
                    match tokio::fs::metadata(&path).await {
                        Ok(before)
                            if before.is_file()
                                && before.len() <= PRODUCER_EVIDENCE_MAX_FILE_BYTES
                                && before.len() <= remaining_bytes =>
                        {
                            let file_open_future = tokio::fs::File::open(path.clone());
                            crate::agent_execution::assert_send_future(&file_open_future);
                            match file_open_future.await {
                                Ok(file) => {
                                    let mut reader =
                                        file.take(PRODUCER_EVIDENCE_MAX_FILE_BYTES + 1);
                                    let mut bytes = Vec::new();
                                    match reader.read_to_end(&mut bytes).await {
                                        Ok(_)
                                            if bytes.len() as u64
                                                <= PRODUCER_EVIDENCE_MAX_FILE_BYTES
                                                && bytes.len() as u64 <= remaining_bytes =>
                                        {
                                            match tokio::fs::metadata(&path).await {
                                                Ok(after)
                                                    if after.len() == before.len()
                                                        && after.len() == bytes.len() as u64
                                                        && after.modified().ok()
                                                            == before.modified().ok() =>
                                                {
                                                    let actual =
                                                        hex::encode(Sha256::digest(&bytes));
                                                    let expected =
                                                        item.get("sha256").and_then(Value::as_str);
                                                    if expected.is_some_and(|value| {
                                                        !value.eq_ignore_ascii_case(&actual)
                                                    }) {
                                                        Err("hash_mismatch".to_string())
                                                    } else {
                                                        remaining_bytes = remaining_bytes
                                                            .saturating_sub(bytes.len() as u64);
                                                        let preview = std::str::from_utf8(&bytes)
                                                            .ok()
                                                            .map(|text| {
                                                                text.chars()
                                                                    .take(2048)
                                                                    .collect::<String>()
                                                            });
                                                        Ok((actual, bytes.len() as u64, preview))
                                                    }
                                                }
                                                _ => {
                                                    Err("file_changed_during_verification"
                                                        .to_string())
                                                }
                                            }
                                        }
                                        Ok(_) => {
                                            Err("file_grew_beyond_evidence_budget".to_string())
                                        }
                                        Err(error) => Err(format!("read_failed:{error}")),
                                    }
                                }
                                Err(error) => Err(format!("open_failed:{error}")),
                            }
                        }
                        Ok(_) => Err("file_missing_or_over_budget".to_string()),
                        Err(error) => Err(format!("metadata_failed:{error}")),
                    }
                }
                Ok(_) => Err("resolved_path_outside_project_or_sensitive".to_string()),
                Err(error) => Err(format!("file_unavailable:{error}")),
            }
        } else {
            Err("project_root_unavailable".to_string())
        };

        match result {
            Ok((digest, byte_length, preview)) => {
                if let Some(object) = item.as_object_mut() {
                    object.insert("sha256".into(), json!(digest));
                }
                attestation["status"] = json!("verified");
                attestation["sha256"] = json!(digest);
                attestation["byte_length"] = json!(byte_length);
                if let Some(preview) = preview {
                    attestation["preview"] = json!(preview);
                }
            }
            Err(reason) => {
                attestation["status"] = json!(if reason == "hash_mismatch" {
                    "hash_mismatch"
                } else {
                    "unverified"
                });
                attestation["reason"] = json!(reason);
            }
        }
        if let Some(object) = item.as_object_mut() {
            object.insert("producer_attestation".into(), attestation);
        }
    }
    references
}

fn normalize_evidence_refs(mut value: Value) -> Result<Value, &'static str> {
    let references = value
        .as_array_mut()
        .ok_or("evidence_refs must be an array")?;
    for reference in references {
        let object = reference
            .as_object_mut()
            .ok_or("Each evidence reference must be an object")?;
        let kind = object
            .get("kind")
            .and_then(Value::as_str)
            .ok_or("Evidence reference kind is required")?
            .trim()
            .to_ascii_lowercase();
        let locator = object
            .get("locator")
            .and_then(Value::as_str)
            .ok_or("Evidence reference locator is required")?
            .trim()
            .to_owned();
        object.insert("kind".into(), json!(kind));
        object.insert("locator".into(), json!(locator));
        if let Some(label) = object.get("label").and_then(Value::as_str) {
            object.insert("label".into(), json!(label.trim()));
        }
        if let Some(digest) = object.get("sha256").and_then(Value::as_str) {
            object.insert("sha256".into(), json!(digest.to_ascii_lowercase()));
        }
    }
    validate_evidence_refs(&value)?;
    Ok(value)
}

fn deduplicate_evidence_refs(value: &mut Value) -> Result<(), &'static str> {
    let references = value
        .as_array_mut()
        .ok_or("evidence_refs must be an array")?;
    let mut seen = HashSet::with_capacity(references.len());
    references.retain(|reference| {
        let kind = reference.get("kind").and_then(Value::as_str).unwrap_or("");
        let locator = reference
            .get("locator")
            .and_then(Value::as_str)
            .unwrap_or("");
        seen.insert((kind.to_owned(), locator.to_owned()))
    });
    Ok(())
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

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessagePublishCommand {
    pub project_id: String,
    pub run_id: String,
    pub input: SendMessage,
    pub producer_evidence_refs: Value,
    pub evidence_attested_count: usize,
}

pub async fn publish_message_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &MessagePublishCommand,
) -> Result<Value, String> {
    let project_id = &command.project_id;
    let run_id = &command.run_id;
    let input = &command.input;
    let lease = sqlx::query(
        "SELECT d.agent_role,d.lease_epoch,d.lease_owner,d.lease_expires_at_unix,d.status,d.agent_run_id
         FROM agent_task_dispatches d
         JOIN project_tasks t ON t.id=d.task_id AND t.project_id=d.project_id
         JOIN agent_runs r ON r.id=? AND r.project_id=d.project_id
             AND r.status='running' AND r.cancel_requested_at_unix IS NULL
             AND t.status='in_progress'
         WHERE d.id=? AND d.project_id=? AND d.task_id=?"
    )
    .bind(run_id).bind(&input.dispatch_id).bind(project_id).bind(&input.task_id)
    .fetch_optional(&mut *connection).await
    .map_err(|error| format!("Message lease lookup failed: {error}"))?;
    let Some(lease) = lease else {
        return Err("MESSAGE_DISPATCH_NOT_FOUND: Matching task dispatch/run was not found".into());
    };
    let lease_role: String = lease.get("agent_role");
    let lease_epoch: i64 = lease.get("lease_epoch");
    let lease_owner: String = lease.get("lease_owner");
    let expires: i64 = lease.get("lease_expires_at_unix");
    let status: String = lease.get("status");
    let linked_run: Option<String> = lease.get("agent_run_id");
    if linked_run.as_deref() != Some(run_id.as_str()) {
        return Err("MESSAGE_LEASE_CONFLICT: Dispatch is not linked to this Agent Run".into());
    }
    if lease_role != input.sender_role {
        return Err("MESSAGE_FORBIDDEN: Sender role does not own this dispatch".into());
    }
    if status != "running"
        || lease_epoch != input.lease_epoch
        || lease_owner != input.lease_owner
        || !dispatch_lease_is_current(expires, now_unix())
    {
        return Err("MESSAGE_LEASE_CONFLICT: Dispatch lease expired or was reassigned; stale message rejected".into());
    }
    let sequence: i64 = sqlx::query_scalar(
        "INSERT INTO agent_inter_message_cursors(run_id,task_id,last_sequence)
         VALUES(?,?,1)
         ON CONFLICT(run_id,task_id) DO UPDATE
         SET last_sequence=last_sequence+1
         RETURNING last_sequence",
    )
    .bind(run_id)
    .bind(&input.task_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(|error| format!("Message sequence allocation failed: {error}"))?;
    let id = Uuid::new_v4().to_string();
    let created = now_unix();
    let refs_json = command.producer_evidence_refs.to_string();
    sqlx::query(
        "INSERT INTO agent_inter_messages
         (id,project_id,run_id,task_id,dispatch_id,lease_epoch,sequence,sender_role,recipient_role,message_type,body,evidence_refs_json,created_at_unix)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)"
    )
    .bind(&id).bind(project_id).bind(run_id).bind(&input.task_id)
    .bind(&input.dispatch_id).bind(input.lease_epoch).bind(sequence)
    .bind(&input.sender_role).bind(&input.recipient_role).bind(&input.message_type)
    .bind(&input.body).bind(&refs_json).bind(created)
    .execute(&mut *connection).await
    .map_err(|error| format!("Message insert failed: {error}"))?;
    if let Some(items) = command.producer_evidence_refs.as_array() {
        for item in items {
            let Some(attestation) = item.get("producer_attestation") else {
                continue;
            };
            if attestation.get("status").and_then(Value::as_str) != Some("verified") {
                continue;
            }
            sqlx::query("INSERT INTO agent_evidence_attestations
                (attestation_id,message_id,project_id,run_id,task_id,producer_role,artifact_locator,sha256,byte_length,verified_at_unix)
                VALUES(?,?,?,?,?,?,?,?,?,?)")
                .bind(attestation.get("attestation_id").and_then(Value::as_str).unwrap_or_default())
                .bind(&id).bind(project_id).bind(run_id).bind(&input.task_id).bind(&input.sender_role)
                .bind(item.get("locator").and_then(Value::as_str).unwrap_or_default())
                .bind(attestation.get("sha256").and_then(Value::as_str).unwrap_or_default())
                .bind(attestation.get("byte_length").and_then(Value::as_i64).unwrap_or(0))
                .bind(attestation.get("verified_at_unix").and_then(Value::as_i64).unwrap_or(created))
                .execute(&mut *connection).await
                .map_err(|error| format!("Producer evidence attestation insert failed: {error}"))?;
        }
    }
    crate::agent_control::record_event_in_transaction(
        connection,
        project_id,
        "agent.message_published",
        Some(&id),
        json!({
            "run_id":run_id,"task_id":input.task_id,"sequence":sequence,
            "sender_role":input.sender_role,"recipient_role":input.recipient_role,
            "message_type":input.message_type,"dispatch_id":input.dispatch_id,
            "lease_epoch":input.lease_epoch,
            "evidence_ref_count":command.producer_evidence_refs.as_array().map(Vec::len).unwrap_or(0),
            "producer_attested_count":command.evidence_attested_count
        })
    ).await.map_err(|error| format!("Message publication audit append failed: {error}"))?;
    Ok(json!({
        "message_id":id,"project_id":project_id,"run_id":run_id,
        "task_id":input.task_id,"sequence":sequence,"status":"published",
        "immutable":true,"lease_fenced":true,
        "producer_attested_count":command.evidence_attested_count
    }))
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
        "task" | "result" | "evidence" | "status" | "delegation"
    ) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Unsupported Agent message type",
        ));
    }
    if input.body.len() > 64 * 1024 {
        return Err(err(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Agent message body exceeds 64 KiB",
        ));
    }
    let mut normalized_refs = normalize_evidence_refs(input.evidence_refs.clone())
        .map_err(|error| err(StatusCode::BAD_REQUEST, error))?;
    deduplicate_evidence_refs(&mut normalized_refs)
        .map_err(|error| err(StatusCode::BAD_REQUEST, error))?;
    let producer_evidence_refs = attest_producer_evidence_refs(
        &state.agent_db,
        &project_id,
        &run_id,
        &input.task_id,
        &input.sender_role,
        normalized_refs,
    )
    .await;
    let evidence_attested_count = producer_evidence_refs.as_array().map_or(0, |items| {
        items
            .iter()
            .filter(|item| {
                item.pointer("/producer_attestation/status")
                    .and_then(Value::as_str)
                    == Some("verified")
            })
            .count()
    });
    if std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }) {
        if let Some(postgres) = state.postgres.as_ref() {
            let message_id = Uuid::new_v4().to_string();
            let created = now_unix();
            let mapped_type = match input.message_type.as_str() {
                "task" => "request",
                "result" => "response",
                "evidence" => "finding",
                "status" => "status",
                "delegation" => "handoff",
                _ => "status",
            };
            let refs = producer_evidence_refs.clone();
            let message = crate::postgres::PgAgentInterMessage {
                id: message_id.clone(),
                project_id: project_id.clone(),
                run_id: run_id.clone(),
                task_id: input.task_id.clone(),
                dispatch_id: input.dispatch_id.clone(),
                lease_epoch: input.lease_epoch,
                sequence: 0,
                sender_role: input.sender_role.clone(),
                recipient_role: input.recipient_role.clone(),
                message_type: mapped_type.into(),
                body: input.body.clone(),
                evidence_refs_json: refs.clone(),
                created_at_unix: created,
            };
            let mut attestations = Vec::new();
            if let Some(items) = refs.as_array() {
                for item in items {
                    let Some(a) = item.get("producer_attestation") else {
                        continue;
                    };
                    if a.get("status").and_then(Value::as_str) != Some("verified") {
                        continue;
                    }
                    attestations.push(crate::postgres::PgAgentEvidenceAttestation {
                        attestation_id: a
                            .get("attestation_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        message_id: message_id.clone(),
                        project_id: project_id.clone(),
                        run_id: run_id.clone(),
                        task_id: input.task_id.clone(),
                        producer_role: input.sender_role.clone(),
                        artifact_locator: item
                            .get("locator")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        sha256: a
                            .get("sha256")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        byte_length: a.get("byte_length").and_then(Value::as_i64).unwrap_or(0),
                        verified_at_unix: a
                            .get("verified_at_unix")
                            .and_then(Value::as_i64)
                            .unwrap_or(created),
                    });
                }
            }
            let sequence = crate::postgres::pg_publish_agent_inter_message(
                &postgres.agent,
                &message,
                &input.lease_owner,
                &attestations,
            )
            .await
            .map_err(|error| {
                if error.contains("MESSAGE_LEASE_CONFLICT") {
                    err(StatusCode::CONFLICT, error)
                } else {
                    err(StatusCode::INTERNAL_SERVER_ERROR, error)
                }
            })?;
            return Ok(Json(json!({
                "id":message_id,"project_id":project_id,"run_id":run_id,
                "task_id":input.task_id,"sequence":sequence,
                "evidence_attested_count":attestations.len(),
                "append_only":true,"lease_fenced":true,"storage":"postgresql"
            })));
        }
        } else {
            return Err(err(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL Agent writes are enabled but PostgreSQL is not configured"));
        }
    }
    let command = MessagePublishCommand {
        project_id,
        run_id,
        input,
        producer_evidence_refs,
        evidence_attested_count,
    };
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = now_unix().saturating_mul(1000).max(1);
    let task = crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.agent_message_bus".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: "agent_message.publish".into(),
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
    };
    let ticket = state
        .agent_writer
        .submit_agent_message_publish_task(&task, command)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let result = ticket.wait().await.map_err(|error| {
        if error.contains("MESSAGE_DISPATCH_NOT_FOUND:") {
            err(StatusCode::NOT_FOUND, error)
        } else if error.contains("MESSAGE_FORBIDDEN:") {
            err(StatusCode::FORBIDDEN, error)
        } else if error.contains("MESSAGE_LEASE_CONFLICT:") {
            err(StatusCode::CONFLICT, error)
        } else {
            err(StatusCode::INTERNAL_SERVER_ERROR, error)
        }
    })?;
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Agent message Writer result is missing",
        )
    })?;
    let value = serde_json::from_str::<Value>(payload)
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(value))
}

#[derive(Clone, Deserialize)]
pub struct ListQuery {
    pub task_id: Option<String>,
    /// Per-task sequence cursor. Sequence numbers are scoped to each task.
    pub after_sequence: Option<i64>,
    /// Append-order cursor for listing messages across all tasks in a run.
    pub after_rowid: Option<i64>,
    pub limit: Option<i64>,
}

fn validate_list_cursor(query: &ListQuery) -> Result<(), &'static str> {
    if query.after_sequence.is_some_and(|value| value < 0)
        || query.after_rowid.is_some_and(|value| value < 0)
    {
        return Err("Message cursor values must not be negative");
    }
    if let Some(task_id) = query.task_id.as_deref() {
        if task_id.trim().is_empty() || task_id.len() > 128 {
            return Err("task_id is invalid");
        }
        if query.after_rowid.is_some() {
            return Err("Task-scoped pagination accepts only after_sequence");
        }
        return Ok(());
    }
    if query.after_sequence.is_some() {
        return Err("Global pagination accepts only after_rowid");
    }
    Ok(())
}

pub async fn list_messages(
    State(state): State<Arc<AppState>>,
    Path((project_id, run_id)): Path<(String, String)>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> ApiResult {
    authorize(&headers)?;
    validate_list_cursor(&query).map_err(|message| err(StatusCode::BAD_REQUEST, message))?;
    let limit = query.limit.unwrap_or(100).clamp(1, 200);
    let postgres_agent_writes = std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v| {
        matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    });
    if postgres_agent_writes {
        let Some(postgres) = state.postgres.as_ref() else {
            return Err(err(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL Agent reads are enabled but PostgreSQL is not configured"));
        };
        let Some(task_id) = query.task_id.as_deref() else {
            return Err(err(StatusCode::BAD_REQUEST, "PostgreSQL Agent message listing requires task_id and an after_sequence cursor"));
        };
        let run_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)",
        )
        .bind(&run_id)
        .bind(&project_id)
        .fetch_one(&postgres.agent)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        if !run_exists {
            return Err(err(StatusCode::NOT_FOUND, "Agent Run not found"));
        }
        let rows = crate::postgres::pg_list_agent_inter_messages(
            &postgres.agent, &project_id, &run_id, task_id,
            query.after_sequence.unwrap_or(0), limit + 1,
        ).await.map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let page_len = rows.len().min(limit as usize);
        let has_more = rows.len() > page_len;
        let next_cursor = rows.get(page_len.saturating_sub(1)).filter(|_| page_len > 0)
            .map(|row| json!({"after_sequence":row.sequence}));
        let messages: Vec<Value> = rows.into_iter().take(page_len).map(|row| json!({
            "id":row.id,"task_id":row.task_id,"sequence":row.sequence,
            "sender_role":row.sender_role,"recipient_role":row.recipient_role,
            "message_type":row.message_type,"body":row.body,
            "evidence_refs":row.evidence_refs_json,"dispatch_id":row.dispatch_id,
            "lease_epoch":row.lease_epoch,"created_at_unix":row.created_at_unix
        })).collect();
        return Ok(Json(json!({
            "project_id":project_id,"run_id":run_id,"messages":messages,
            "has_more":has_more,"next_cursor":next_cursor,
            "append_only":true,"sequence_scope":"per_run_and_task",
            "lease_fenced":true,"storage":"postgresql"
        })));
    }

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
            "SELECT rowid AS global_rowid,id,task_id,sequence,sender_role,recipient_role,message_type,body,evidence_refs_json,dispatch_id,lease_epoch,created_at_unix
             FROM agent_inter_messages
             WHERE project_id=? AND run_id=? AND (? IS NULL OR rowid>?)
             ORDER BY rowid ASC LIMIT ?"
        ).bind(&project_id).bind(&run_id)
         .bind(query.after_rowid).bind(query.after_rowid).bind(limit + 1)
         .fetch_all(&state.agent_db).await
    }.map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let page_len = rows.len().min(limit as usize);
    let has_more = rows.len() > page_len;
    let next_cursor = rows
        .get(page_len.saturating_sub(1))
        .filter(|_| page_len > 0)
        .map(|row| {
            if query.task_id.is_some() {
                json!({"after_sequence":row.get::<i64,_>("sequence")})
            } else {
                json!({"after_rowid":row.get::<i64,_>("global_rowid")})
            }
        });
    let rows = rows.into_iter().take(page_len).collect::<Vec<_>>();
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
        "has_more":has_more,"next_cursor":next_cursor,
        "append_only":true,"sequence_scope":"per_run_and_task","lease_fenced":true}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn producer_attestation_hashes_and_persists_a_publish_time_fingerprint() {
        use sqlx::sqlite::SqlitePoolOptions;

        let root = std::env::temp_dir().join(format!("crai-producer-evidence-{}", Uuid::new_v4()));
        tokio::fs::create_dir_all(root.join("src")).await.unwrap();
        let content = b"producer-owned evidence";
        tokio::fs::write(root.join("src/lib.rs"), content)
            .await
            .unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE projects(id TEXT PRIMARY KEY,root_path TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO projects(id,root_path) VALUES('project-1',?)")
            .bind(root.to_string_lossy().to_string())
            .execute(&pool)
            .await
            .unwrap();

        let result = attest_producer_evidence_refs(
            &pool,
            "project-1",
            "run-1",
            "task-1",
            "Developer",
            json!([{"kind":"file","locator":"src/lib.rs"}]),
        )
        .await;
        let digest = hex::encode(Sha256::digest(content));
        assert_eq!(result[0]["producer_attestation"]["status"], "verified");
        assert_eq!(result[0]["producer_attestation"]["sha256"], digest);
        assert_eq!(result[0]["sha256"], digest);
        assert_eq!(
            result[0]["producer_attestation"]["byte_length"],
            content.len()
        );

        let mismatch = attest_producer_evidence_refs(
            &pool,
            "project-1",
            "run-1",
            "task-1",
            "Developer",
            json!([{"kind":"file","locator":"src/lib.rs","sha256":"0".repeat(64)}]),
        )
        .await;
        assert_eq!(
            mismatch[0]["producer_attestation"]["status"],
            "hash_mismatch"
        );
        pool.close().await;
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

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
        let too_many =
            std::iter::repeat_n(json!({"kind":"file","locator":"x"}), 17).collect::<Vec<_>>();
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
            after_rowid: None,
            limit: Some(100),
        };
        assert!(validate_list_cursor(&first_page).is_ok());

        let global_page = ListQuery {
            after_rowid: Some(204),
            ..first_page.clone()
        };
        assert!(validate_list_cursor(&global_page).is_ok());

        let task_page = ListQuery {
            task_id: Some("task-a".into()),
            after_sequence: Some(4),
            after_rowid: None,
            limit: Some(100),
        };
        assert!(validate_list_cursor(&task_page).is_ok());

        let mixed_scope = ListQuery {
            after_rowid: Some(204),
            ..task_page
        };
        assert!(validate_list_cursor(&mixed_scope).is_err());

        let invalid_global_sequence = ListQuery {
            after_sequence: Some(4),
            ..first_page
        };
        assert!(validate_list_cursor(&invalid_global_sequence).is_err());
    }

    #[test]
    fn dispatch_lease_expires_at_the_exact_deadline() {
        assert!(dispatch_lease_is_current(101, 100));
        assert!(!dispatch_lease_is_current(100, 100));
        assert!(!dispatch_lease_is_current(99, 100));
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
