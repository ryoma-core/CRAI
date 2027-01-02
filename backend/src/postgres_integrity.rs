//! PostgreSQL-native append-only integrity ledgers.
//! Callers must pass a connection borrowed from their existing transaction.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::cross_system_ledger::{self, EventIngestRequest};

fn sha256_json(value: &Value) -> String {
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

fn event_hash(
    id: &str,
    project_id: &str,
    source: &str,
    event_type: &str,
    external_event_id: &str,
    correlation_id: Option<&str>,
    actor: &str,
    occurred_at_unix: i64,
    payload_json: &str,
    evidence_refs_json: &str,
    previous_hash: Option<&str>,
    received_at_unix: i64,
) -> String {
    let canonical = json!([
        1, id, project_id, source, event_type, external_event_id,
        correlation_id, actor, occurred_at_unix, payload_json,
        evidence_refs_json, previous_hash.unwrap_or(""), received_at_unix
    ]).to_string();
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

/// Append with project-scoped transaction advisory locking. The unique producer
/// identity and stored digest make retries idempotent and conflicting reuse fail.
pub async fn append_cross_system_event(
    conn: &mut PgConnection,
    project_id: &str,
    request: EventIngestRequest,
    received_at_unix: i64,
) -> Result<Value, String> {
    if project_id.trim().is_empty() || project_id.len() > 256 {
        return Err("project_id must contain 1..=256 bytes".into());
    }
    let source = request.source.trim().to_ascii_lowercase();
    if !matches!(source.as_str(), "blender" | "game" | "ui" | "runtime" | "asset" | "agent" | "knowledge" | "policy") {
        return Err("Unsupported cross-system event source".into());
    }
    let event_type = request.event_type.trim().to_owned();
    if event_type.is_empty() || event_type.len() > 128
        || !event_type.bytes().all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b)) {
        return Err("Invalid cross-system event type".into());
    }
    let external_event_id = request.external_event_id.trim().to_owned();
    if external_event_id.is_empty() || external_event_id.len() > 128
        || external_event_id.chars().any(char::is_control) {
        return Err("Invalid external_event_id".into());
    }
    if !request.payload.is_object() {
        return Err("Cross-system event payload must be a JSON object".into());
    }
    if request.evidence_refs.len() > 64 || request.evidence_refs.iter().any(|v| v.trim().is_empty() || v.len() > 256 || v.chars().any(char::is_control)) {
        return Err("Invalid cross-system evidence references".into());
    }
    let correlation_id = request.correlation_id.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    if correlation_id.as_deref().is_some_and(|v| v.len() > 128 || v.chars().any(char::is_control)) {
        return Err("Invalid correlation_id".into());
    }
    let actor = request.actor.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("external:{source}"));
    if actor.len() > 128 || actor.chars().any(char::is_control) {
        return Err("Invalid event actor".into());
    }
    if received_at_unix < 0 {
        return Err("received_at_unix must be non-negative".into());
    }
    let occurred_at_explicit = request.occurred_at_unix.is_some();
    let occurred_at_unix = request.occurred_at_unix.unwrap_or(received_at_unix);
    if occurred_at_unix < 0 || occurred_at_unix > received_at_unix.saturating_add(86_400) {
        return Err("occurred_at_unix is outside the accepted clock-skew window".into());
    }
    let mut payload = request.payload;
    let causation_id = match payload.get("causation_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(v)) if !v.trim().is_empty() && v.trim().len() <= 128 && !v.chars().any(char::is_control) => {
            let normalized = v.trim().to_owned();
            payload["causation_id"] = Value::String(normalized.clone());
            Some(normalized)
        }
        _ => return Err("payload.causation_id must be a bounded string or null".into()),
    };
    let payload_json = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let evidence_refs_json = serde_json::to_string(&request.evidence_refs).map_err(|e| e.to_string())?;
    let encoded_bytes = payload_json.len().saturating_add(evidence_refs_json.len());
    if encoded_bytes > 64 * 1024 {
        return Err("Cross-system event payload exceeds 64 KiB".into());
    }
    cross_system_ledger::global_policy::evaluate_event_ingest(
        &source, &event_type, encoded_bytes, request.evidence_refs.len()
    )?;
    let digest_input = json!([payload_json, evidence_refs_json]).to_string();
    let payload_sha256 = hex::encode(Sha256::digest(digest_input.as_bytes()));

    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("cross-system:{project_id}"))
        .execute(&mut *conn).await.map_err(|e| format!("Cross-system ledger lock failed: {e}"))?;

    let existing = sqlx::query(
        "SELECT id,event_hash,event_type,correlation_id,actor,occurred_at_unix,payload_sha256
         FROM runtime.cross_system_events
         WHERE project_id=$1 AND source=$2 AND external_event_id=$3"
    )
    .bind(project_id).bind(&source).bind(&external_event_id)
    .fetch_optional(&mut *conn).await
    .map_err(|e| format!("Cross-system idempotency lookup failed: {e}"))?;
    if let Some(row) = existing {
        use sqlx::Row;
        let same = row.get::<String,_>("payload_sha256") == payload_sha256
            && row.get::<String,_>("event_type") == event_type
            && row.get::<Option<String>,_>("correlation_id") == correlation_id
            && row.get::<String,_>("actor") == actor
            && (!occurred_at_explicit || row.get::<i64,_>("occurred_at_unix") == occurred_at_unix);
        if !same {
            return Err("external_event_id was already used for a different event payload".into());
        }
        return Ok(json!({"id":row.get::<String,_>("id"),"event_hash":row.get::<String,_>("event_hash"),"idempotent_replay":true}));
    }

    if let Some(parent_id) = causation_id.as_deref() {
        let parent: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM runtime.cross_system_events WHERE project_id=$1 AND id=$2"
        ).bind(project_id).bind(parent_id).fetch_optional(&mut *conn).await
            .map_err(|e| format!("Causation parent lookup failed: {e}"))?;
        if parent.is_none() {
            return Err("payload.causation_id must reference an existing event in the same project".into());
        }
    }
    let previous_hash: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM runtime.cross_system_events WHERE project_id=$1 ORDER BY ledger_sequence DESC LIMIT 1"
    ).bind(project_id).fetch_optional(&mut *conn).await
        .map_err(|e| format!("Previous cross-system hash lookup failed: {e}"))?;
    let id = Uuid::new_v4().to_string();
    let hash = event_hash(&id, project_id, &source, &event_type, &external_event_id,
        correlation_id.as_deref(), &actor, occurred_at_unix, &payload_json,
        &evidence_refs_json, previous_hash.as_deref(), received_at_unix);
    sqlx::query(
        "INSERT INTO runtime.cross_system_events(
            id,project_id,source,event_type,external_event_id,correlation_id,actor,
            occurred_at_unix,payload_json,evidence_refs_json,payload_sha256,
            payload_canonical_json,evidence_refs_canonical_json,
            previous_hash,event_hash,received_at_unix
         ) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9::jsonb,$10::jsonb,$11,$9,$10,$12,$13,$14)"
    )
    .bind(&id).bind(project_id).bind(&source).bind(&event_type).bind(&external_event_id)
    .bind(&correlation_id).bind(&actor).bind(occurred_at_unix).bind(&payload_json)
    .bind(&evidence_refs_json).bind(&payload_sha256).bind(&previous_hash).bind(&hash)
    .bind(received_at_unix).execute(&mut *conn).await
    .map_err(|e| format!("Cross-system event insert failed: {e}"))?;
    Ok(json!({"id":id,"event_hash":hash,"previous_hash":previous_hash,
        "causation_id":causation_id,"idempotent_replay":false}))
}

fn audit_hash(
    id: &str, project_id: &str, event_type: &str, resource_id: Option<&str>,
    actor: &str, previous_hash: Option<&str>, created_at_unix: i64, details_json: &str
) -> String {
    let canonical = json!([2,id,project_id,event_type,resource_id.unwrap_or(""),
        actor,previous_hash.unwrap_or(""),created_at_unix,details_json]).to_string();
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

/// Append a project audit record with the same v2 hash contract as SQLite.
pub async fn append_project_audit(
    conn: &mut PgConnection,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    actor: &str,
    details: Value,
    created_at_unix: i64,
) -> Result<(), String> {
    if project_id.trim().is_empty() || event_type.trim().is_empty()
        || actor.trim().is_empty() || actor.len() > 128 || created_at_unix < 0 {
        return Err("Invalid project audit identity or timestamp".into());
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("project-audit:{project_id}"))
        .execute(&mut *conn).await.map_err(|e| format!("Project audit lock failed: {e}"))?;
    let previous_hash: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM runtime.project_execution_audit WHERE project_id=$1 ORDER BY ledger_sequence DESC LIMIT 1"
    ).bind(project_id).fetch_optional(&mut *conn).await
        .map_err(|e| format!("Previous project audit hash lookup failed: {e}"))?;
    let id = Uuid::new_v4().to_string();
    let details_json = details.to_string();
    let hash = audit_hash(&id, project_id, event_type, resource_id, actor,
        previous_hash.as_deref(), created_at_unix, &details_json);
    sqlx::query(
        "INSERT INTO runtime.project_execution_audit(
            id,project_id,event_type,resource_id,actor,details_json,details_canonical_json,
            previous_hash,event_hash,created_at_unix
         ) VALUES($1,$2,$3,$4,$5,$6::jsonb,$6,$7,$8,$9)"
    ).bind(id).bind(project_id).bind(event_type).bind(resource_id).bind(actor)
        .bind(details_json).bind(previous_hash).bind(hash).bind(created_at_unix)
        .execute(&mut *conn).await.map_err(|e| format!("Project audit insert failed: {e}"))?;
    Ok(())
}
