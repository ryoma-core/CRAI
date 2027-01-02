use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

use crate::{agent_control, AppState};

#[path = "cross_system_policy.rs"]
pub(crate) mod global_policy;

#[path = "postgres_integrity.rs"]
pub(crate) mod postgres_integrity;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

const MAX_EVENT_BYTES: usize = 64 * 1024;
const MAX_EVIDENCE_REFS: usize = 64;

#[derive(Debug, Deserialize, serde::Serialize, Clone)]
pub struct EventIngestRequest {
    pub source: String,
    pub event_type: String,
    pub external_event_id: String,
    #[serde(default)]
    pub correlation_id: Option<String>,
    #[serde(default)]
    pub actor: Option<String>,
    #[serde(default)]
    pub occurred_at_unix: Option<i64>,
    pub payload: Value,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Debug)]
struct ValidatedEvent {
    source: String,
    event_type: String,
    external_event_id: String,
    correlation_id: Option<String>,
    actor: String,
    occurred_at_unix: i64,
    occurred_at_explicit: bool,
    payload_json: String,
    evidence_refs_json: String,
    payload_sha256: String,
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn bounded_identifier(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn event_payload_sha256(payload_json: &str, evidence_refs_json: &str) -> String {
    let canonical = json!([payload_json, evidence_refs_json]).to_string();
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

fn validate_event(request: EventIngestRequest, now: i64) -> Result<ValidatedEvent, String> {
    let source = request.source.trim().to_ascii_lowercase();
    if !matches!(
        source.as_str(),
        "blender" | "game" | "ui" | "runtime" | "asset" | "agent" | "knowledge" | "policy"
    ) {
        return Err(
            "source must be one of blender, game, ui, runtime, asset, agent, knowledge, policy"
                .into(),
        );
    }
    let event_type = request.event_type.trim().to_string();
    if !bounded_identifier(&event_type, 128)
        || !event_type
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
    {
        return Err(
            "event_type must be 1..=128 ASCII letters, digits, '.', '_', ':', or '-'".into(),
        );
    }
    if !bounded_identifier(&request.external_event_id, 128) {
        return Err("external_event_id must contain 1..=128 printable bytes".into());
    }
    let correlation_id = request
        .correlation_id
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if correlation_id
        .as_deref()
        .is_some_and(|value| !bounded_identifier(value, 128))
    {
        return Err("correlation_id must contain at most 128 printable bytes".into());
    }
    let actor = request
        .actor
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| format!("external:{source}"));
    if !bounded_identifier(&actor, 128) {
        return Err("actor must contain 1..=128 printable bytes".into());
    }
    if !request.payload.is_object() {
        return Err("payload must be a JSON object".into());
    }
    // A causation_id points to an earlier event in this same project's ledger.
    // Normalize it before serialization so lookup, trace navigation and hashing
    // all use exactly the same identifier.
    let mut payload = request.payload;
    if let Some(causation_id) = causation_id_from_payload(&payload)? {
        payload["causation_id"] = Value::String(causation_id);
    }
    if request.evidence_refs.len() > MAX_EVIDENCE_REFS
        || request
            .evidence_refs
            .iter()
            .any(|value| !bounded_identifier(value, 256))
    {
        return Err(
            "evidence_refs must contain at most 64 non-empty identifiers of 256 bytes or fewer"
                .into(),
        );
    }
    let occurred_at_explicit = request.occurred_at_unix.is_some();
    let occurred_at_unix = request.occurred_at_unix.unwrap_or(now);
    if occurred_at_unix < 0 || occurred_at_unix > now.saturating_add(86_400) {
        return Err("occurred_at_unix is outside the accepted clock-skew window".into());
    }
    let payload_json = serde_json::to_string(&payload)
        .map_err(|error| format!("payload serialization failed: {error}"))?;
    let evidence_refs_json = serde_json::to_string(&request.evidence_refs)
        .map_err(|error| format!("evidence_refs serialization failed: {error}"))?;
    global_policy::evaluate_event_ingest(
        &source,
        &event_type,
        payload_json.len().saturating_add(evidence_refs_json.len()),
        request.evidence_refs.len(),
    )?;
    if payload_json.len().saturating_add(evidence_refs_json.len()) > MAX_EVENT_BYTES {
        return Err(format!(
            "event payload exceeds the {} byte limit",
            MAX_EVENT_BYTES
        ));
    }
    let payload_sha256 = event_payload_sha256(&payload_json, &evidence_refs_json);
    let producer_identity = global_policy::ProducerEventIdentity {
        source: source.clone(),
        external_event_id: request.external_event_id.trim().to_string(),
        event_type: event_type.clone(),
        payload_sha256: payload_sha256.clone(),
    };
    producer_identity.validate()?;
    Ok(ValidatedEvent {
        source,
        event_type,
        external_event_id: request.external_event_id.trim().to_string(),
        correlation_id,
        actor,
        occurred_at_unix,
        occurred_at_explicit,
        payload_json,
        evidence_refs_json,
        payload_sha256,
    })
}

fn causation_id_from_payload(payload: &Value) -> Result<Option<String>, String> {
    match payload.get("causation_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let value = value.trim();
            if !bounded_identifier(value, 128) {
                return Err("payload.causation_id must contain 1..=128 printable bytes".into());
            }
            Ok(Some(value.to_string()))
        }
        Some(_) => Err("payload.causation_id must be a string or null".into()),
    }
}

async fn validate_causation_parent(
    connection: &mut SqliteConnection,
    project_id: String,
    payload_json: String,
) -> Result<Option<String>, String> {
    let payload: Value = serde_json::from_str(&payload_json)
        .map_err(|error| format!("Causation payload parsing failed: {error}"))?;
    let Some(causation_id) = causation_id_from_payload(&payload)? else {
        return Ok(None);
    };
    let parent: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM cross_system_events WHERE project_id=? AND id=?")
            .bind(project_id)
            .bind(causation_id.clone())
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| format!("Causation parent lookup failed: {error}"))?;
    if parent.is_none() {
        return Err(
            "payload.causation_id must reference an existing event in the same project".into(),
        );
    }
    Ok(Some(causation_id))
}

fn event_hash(
    id: &str,
    project_id: &str,
    event: &ValidatedEvent,
    previous_hash: Option<&str>,
    received_at_unix: i64,
) -> String {
    let canonical = json!([
        1,
        id,
        project_id,
        event.source,
        event.event_type,
        event.external_event_id,
        event.correlation_id,
        event.actor,
        event.occurred_at_unix,
        event.payload_json,
        event.evidence_refs_json,
        previous_hash.unwrap_or(""),
        received_at_unix
    ])
    .to_string();
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

/// Appends an event inside a caller-owned transaction after the caller has
/// authenticated and authorized the producer. This is used by trusted internal
/// producers such as the Asset Agent result handler.
pub fn append_trusted_event_in_transaction<'a>(
    connection: &'a mut SqliteConnection,
    project_id: &str,
    request: EventIngestRequest,
    received_at_unix: i64,
) -> impl std::future::Future<Output = Result<Value, String>> + Send + 'a {
    let project_id = project_id.to_owned();
    async move {
        let event = validate_event(request, received_at_unix)?;
        let existing = sqlx::query(
        "SELECT id,event_hash,event_type,correlation_id,actor,occurred_at_unix,payload_json,evidence_refs_json
         FROM cross_system_events
         WHERE project_id=? AND source=? AND external_event_id=?",
    )
    .bind(project_id.clone())
    .bind(event.source.clone())
    .bind(event.external_event_id.clone())
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| format!("Existing event lookup failed: {error}"))?;

        if let Some(row) = existing {
            let persisted_digest = event_payload_sha256(
                &row.get::<String, _>("payload_json"),
                &row.get::<String, _>("evidence_refs_json"),
            );
            let identity = global_policy::ProducerEventIdentity {
                source: event.source.clone(),
                external_event_id: event.external_event_id.clone(),
                event_type: event.event_type.clone(),
                payload_sha256: event.payload_sha256.clone(),
            };
            let payload_disposition =
                global_policy::classify_producer_event(&identity, Some(&persisted_digest))
                    .map_err(|error| format!("Producer adapter identity rejected: {error}"))?;
            let same_event = payload_disposition
                == global_policy::ProducerEventDisposition::Duplicate
                && row.get::<String, _>("event_type") == event.event_type
                && row.get::<Option<String>, _>("correlation_id") == event.correlation_id
                && row.get::<String, _>("actor") == event.actor
                && (!event.occurred_at_explicit
                    || row.get::<i64, _>("occurred_at_unix") == event.occurred_at_unix);
            if !same_event {
                return Err(
                    "external_event_id was already used for a different event payload".into(),
                );
            }
            return Ok(json!({
                "id":row.get::<String,_>("id"),
                "event_hash":row.get::<String,_>("event_hash"),
                "idempotent_replay":true
            }));
        }

        let causation_id =
            validate_causation_parent(connection, project_id.clone(), event.payload_json.clone())
                .await?;
        let previous_hash: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM cross_system_events WHERE project_id=? ORDER BY rowid DESC LIMIT 1",
    )
    .bind(project_id.to_owned())
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| format!("Previous event hash lookup failed: {error}"))?;
        let id = Uuid::new_v4().to_string();
        let hash = event_hash(
            &id,
            &project_id,
            &event,
            previous_hash.as_deref(),
            received_at_unix,
        );
        sqlx::query(
        "INSERT INTO cross_system_events(
            id,project_id,source,event_type,external_event_id,correlation_id,actor,
            occurred_at_unix,payload_json,evidence_refs_json,previous_hash,event_hash,received_at_unix
         ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(id.clone())
    .bind(project_id.to_owned())
    .bind(event.source.clone())
    .bind(event.event_type.clone())
    .bind(event.external_event_id.clone())
    .bind(event.correlation_id.clone())
    .bind(event.actor.clone())
    .bind(event.occurred_at_unix)
    .bind(event.payload_json.clone())
    .bind(event.evidence_refs_json.clone())
    .bind(previous_hash.clone())
    .bind(hash.clone())
    .bind(received_at_unix)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Cross-system event insert failed: {error}"))?;

        Ok(json!({
            "id":id,
            "event_hash":hash,
            "previous_hash":previous_hash,
            "causation_id":causation_id,
            "idempotent_replay":false
        }))
    }
}

fn collect_causal_ancestors(
    event_id: &str,
    parents: &BTreeMap<String, String>,
    events: &BTreeMap<String, Value>,
    max_depth: usize,
) -> (BTreeSet<String>, bool) {
    let mut selected = BTreeSet::<String>::new();
    let mut ancestor = event_id.to_string();
    let mut incomplete = false;
    for depth in 0..max_depth {
        if !selected.insert(ancestor.clone()) {
            incomplete = true;
            break;
        }
        let Some(parent) = parents.get(&ancestor) else {
            break;
        };
        if !events.contains_key(parent) {
            incomplete = true;
            break;
        }
        if depth + 1 == max_depth {
            incomplete = true;
            break;
        }
        ancestor = parent.clone();
    }
    (selected, incomplete)
}

fn collect_causal_descendants(
    event_id: &str,
    children: &BTreeMap<String, Vec<String>>,
    selected: &mut BTreeSet<String>,
    max_events: usize,
    max_depth: usize,
) -> bool {
    let mut incomplete = false;
    let mut queue = VecDeque::from([(event_id.to_string(), 0usize)]);
    while let Some((current, depth)) = queue.pop_front() {
        let Some(descendants) = children.get(&current) else {
            continue;
        };
        if depth >= max_depth {
            incomplete |= !descendants.is_empty();
            continue;
        }
        for child in descendants {
            if selected.contains(child) {
                continue;
            }
            if selected.len() >= max_events {
                incomplete = true;
                break;
            }
            if selected.insert(child.clone()) {
                queue.push_back((child.clone(), depth + 1));
            }
        }
    }
    incomplete
}

/// Returns a bounded causal neighborhood for one event. Parent edges are
/// read from the immutable causation_id field; child expansion is breadth-first
/// and cannot turn a trace request into an unbounded project-wide export.
pub async fn trace_event(
    State(state): State<Arc<AppState>>,
    Path((project_id, event_id)): Path<(String, String)>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    if !bounded_identifier(&event_id, 128) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"event_id must contain 1..=128 printable bytes"})),
        ));
    }

    const MAX_SCAN_EVENTS: i64 = 5000;
    const MAX_TRACE_EVENTS: usize = 200;
    const MAX_TRACE_DEPTH: usize = 32;
    let rows: Vec<(
        i64,
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        i64,
        String,
        String,
        Option<String>,
        String,
        i64,
    )> = if let Some(pools) = state.postgres.as_ref() {
        let rows = sqlx::query(
            "SELECT ledger_sequence AS ledger_rowid,id,source,event_type,external_event_id,
                    correlation_id,actor,occurred_at_unix,payload_json::text AS payload_json,
                    evidence_refs_json::text AS evidence_refs_json,previous_hash,event_hash,
                    received_at_unix
             FROM runtime.cross_system_events
             WHERE project_id=$1
             ORDER BY ledger_sequence DESC LIMIT $2",
        )
        .bind(&project_id)
        .bind(MAX_SCAN_EVENTS + 1)
        .fetch_all(&pools.runtime)
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":error.to_string()})),
            )
        })?;
        rows.into_iter()
            .map(|row| {
                (
                    row.get("ledger_rowid"),
                    row.get("id"),
                    row.get("source"),
                    row.get("event_type"),
                    row.get("external_event_id"),
                    row.get("correlation_id"),
                    row.get("actor"),
                    row.get("occurred_at_unix"),
                    row.get("payload_json"),
                    row.get("evidence_refs_json"),
                    row.get("previous_hash"),
                    row.get("event_hash"),
                    row.get("received_at_unix"),
                )
            })
            .collect()
    } else {
        let rows = sqlx::query(
            "SELECT rowid AS ledger_rowid,id,source,event_type,external_event_id,correlation_id,actor,
                    occurred_at_unix,payload_json,evidence_refs_json,previous_hash,event_hash,
                    received_at_unix
             FROM cross_system_events
             WHERE project_id=?
             ORDER BY rowid DESC LIMIT ?"
        )
        .bind(&project_id)
        .bind(MAX_SCAN_EVENTS + 1)
        .fetch_all(&state.agent_db)
        .await
        .map_err(|error| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":error.to_string()}))))?;
        rows.into_iter()
            .map(|row| {
                (
                    row.get("ledger_rowid"),
                    row.get("id"),
                    row.get("source"),
                    row.get("event_type"),
                    row.get("external_event_id"),
                    row.get("correlation_id"),
                    row.get("actor"),
                    row.get("occurred_at_unix"),
                    row.get("payload_json"),
                    row.get("evidence_refs_json"),
                    row.get("previous_hash"),
                    row.get("event_hash"),
                    row.get("received_at_unix"),
                )
            })
            .collect()
    };

    let scan_truncated = rows.len() as i64 > MAX_SCAN_EVENTS;
    let mut events = BTreeMap::<String, Value>::new();
    let mut event_order = BTreeMap::<String, i64>::new();
    let mut parents = BTreeMap::<String, String>::new();
    let mut children = BTreeMap::<String, Vec<String>>::new();
    for (
        ledger_rowid,
        id,
        source,
        event_type,
        external_event_id,
        correlation_id,
        actor,
        occurred_at_unix,
        payload_json,
        evidence_json,
        previous_hash,
        event_hash,
        received_at_unix,
    ) in rows.into_iter().take(MAX_SCAN_EVENTS as usize)
    {
        event_order.insert(id.clone(), ledger_rowid);
        let payload: Value = serde_json::from_str(&payload_json).unwrap_or(Value::Null);
        let evidence_refs: Value =
            serde_json::from_str(&evidence_json).unwrap_or(Value::Array(vec![]));
        if let Some(parent_id) = causation_id_from_payload(&payload).ok().flatten() {
            parents.insert(id.clone(), parent_id.clone());
            children.entry(parent_id).or_default().push(id.clone());
        }
        events.insert(
            id.clone(),
            json!({
                "id":id,
                "ledger_rowid":ledger_rowid,
                "source":source,
                "event_type":event_type,
                "external_event_id":external_event_id,
                "correlation_id":correlation_id,
                "actor":actor,
                "occurred_at_unix":occurred_at_unix,
                "received_at_unix":received_at_unix,
                "payload":payload,
                "evidence_refs":evidence_refs,
                "previous_hash":previous_hash,
                "event_hash":event_hash
            }),
        );
    }
    if !events.contains_key(&event_id) {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Cross-system event not found in this project"})),
        ));
    }

    // The scan is newest-first. Restore oldest-first child order before
    // applying the event budget so a busy parent does not hide its earliest
    // causal descendants merely because newer children were encountered first.
    let mut ordered_children = children;
    for descendants in ordered_children.values_mut() {
        descendants.sort_by_key(|id| event_order.get(id).copied().unwrap_or(i64::MAX));
    }
    let (mut selected, ancestry_incomplete) =
        collect_causal_ancestors(&event_id, &parents, &events, MAX_TRACE_DEPTH);
    let descendants_incomplete = collect_causal_descendants(
        &event_id,
        &ordered_children,
        &mut selected,
        MAX_TRACE_EVENTS,
        MAX_TRACE_DEPTH,
    );

    // A BTreeSet gives deterministic membership, not event chronology.
    // Restore the ledger's insertion order before presenting the causal trace.
    let selected_count = selected.len();
    let mut ordered_ids = selected.into_iter().collect::<Vec<_>>();
    ordered_ids.sort_by_key(|id| event_order.get(id).copied().unwrap_or(i64::MAX));
    let trace_events = ordered_ids
        .iter()
        .filter_map(|id| events.get(id).cloned())
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "project_id":project_id,
        "target_event_id":event_id,
        "events":trace_events,
        "event_count":selected_count,
        "scan_limit":MAX_SCAN_EVENTS,
        "scan_truncated":scan_truncated,
        "ancestry_incomplete":ancestry_incomplete,
        "descendants_incomplete":descendants_incomplete,
        "trace_limit":MAX_TRACE_EVENTS,
        "depth_limit":MAX_TRACE_DEPTH,
        "truncated":scan_truncated || ancestry_incomplete || descendants_incomplete || selected_count >= MAX_TRACE_EVENTS,
        "policy":"read_only_bounded_causal_neighborhood"
    })))
}

#[derive(Debug, Deserialize)]
pub struct ExpectedProducerEvent {
    pub external_event_id: String,
    #[serde(default)]
    pub event_type: Option<String>,
    #[serde(default)]
    pub payload_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EventReconciliationRequest {
    pub source: String,
    #[serde(default)]
    pub expected_external_event_ids: Vec<String>,
    /// Strong producer contract. When supplied, the ledger entry must match
    /// the producer's event type and/or canonical payload digest, not just its ID.
    #[serde(default)]
    pub expected_events: Vec<ExpectedProducerEvent>,
}

fn validate_reconciliation_request(
    request: EventReconciliationRequest,
) -> Result<(String, Vec<ExpectedProducerEvent>), String> {
    let source = request.source.trim().to_ascii_lowercase();
    if !matches!(
        source.as_str(),
        "blender" | "game" | "ui" | "runtime" | "asset" | "agent" | "knowledge" | "policy"
    ) {
        return Err("source is not a supported event producer".into());
    }
    let total = request.expected_external_event_ids.len() + request.expected_events.len();
    if total == 0 || total > 500 {
        return Err("Provide between 1 and 500 expected event identifiers".into());
    }
    let mut unique = BTreeSet::new();
    let mut expected = Vec::with_capacity(total);
    for external_id in request.expected_external_event_ids {
        let external_id = external_id.trim().to_string();
        if !bounded_identifier(&external_id, 128) {
            return Err("external event identifiers must contain 1..=128 printable bytes".into());
        }
        if !unique.insert(external_id.clone()) {
            return Err("expected event identifiers must not contain duplicates".into());
        }
        expected.push(ExpectedProducerEvent {
            external_event_id: external_id,
            event_type: None,
            payload_sha256: None,
        });
    }
    for mut event in request.expected_events {
        event.external_event_id = event.external_event_id.trim().to_string();
        if !bounded_identifier(&event.external_event_id, 128)
            || !unique.insert(event.external_event_id.clone())
        {
            return Err("expected event identifiers must be valid and unique".into());
        }
        if event.event_type.as_deref().is_some_and(|value| {
            !bounded_identifier(value.trim(), 128)
                || !value
                    .trim()
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
        }) {
            return Err(
                "expected event_type must use the supported bounded event type syntax".into(),
            );
        }
        event.event_type = event.event_type.map(|value| value.trim().to_string());
        event.payload_sha256 = event.payload_sha256.map(|value| value.to_ascii_lowercase());
        expected.push(event);
    }
    Ok((source, expected))
}

fn reconciliation_mismatch(
    expected: &ExpectedProducerEvent,
    actual_event_type: &str,
) -> Option<Value> {
    let event_type_mismatch = expected
        .event_type
        .as_deref()
        .is_some_and(|value| value != actual_event_type);
    event_type_mismatch.then(|| {
        json!({
            "external_event_id":expected.external_event_id,
            "expected_event_type":expected.event_type,
            "actual_event_type":actual_event_type,
            "event_type_mismatch":event_type_mismatch
        })
    })
}

/// Compares a producer's expected event IDs with the append-only project ledger.
/// This is read-only and never creates, repairs, or deletes ledger events.
pub async fn reconcile_events(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<EventReconciliationRequest>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let (source, expected_events) =
        validate_reconciliation_request(request).map_err(|message| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"error":message})),
            )
        })?;
    let rows: Vec<(String, String, String, String, String)> =
        if let Some(pools) = state.postgres.as_ref() {
            let placeholders = (1..=expected_events.len())
                .map(|i| format!("${}", i + 2))
                .collect::<Vec<_>>()
                .join(",");
            let statement = format!(
                "SELECT external_event_id,id,event_hash,event_type,payload_sha256
                 FROM runtime.cross_system_events
                 WHERE project_id=$1 AND source=$2 AND external_event_id IN ({placeholders})
                 ORDER BY external_event_id"
            );
            let mut query = sqlx::query(&statement).bind(&project_id).bind(&source);
            for expected in &expected_events {
                query = query.bind(&expected.external_event_id);
            }
            query
                .fetch_all(&pools.runtime)
                .await
                .map_err(|error| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error":error.to_string()})),
                    )
                })?
                .into_iter()
                .map(|row| {
                    (
                        row.get("external_event_id"),
                        row.get("id"),
                        row.get("event_hash"),
                        row.get("event_type"),
                        row.get("payload_sha256"),
                    )
                })
                .collect()
        } else {
            let placeholders = vec!["?"; expected_events.len()].join(",");
            let statement = format!(
                "SELECT external_event_id,id,event_hash,event_type,payload_json,evidence_refs_json
                 FROM cross_system_events
                 WHERE project_id=? AND source=? AND external_event_id IN ({placeholders})
                 ORDER BY external_event_id"
            );
            let mut query = sqlx::query(&statement).bind(&project_id).bind(&source);
            for expected in &expected_events {
                query = query.bind(&expected.external_event_id);
            }
            query
                .fetch_all(&state.agent_db)
                .await
                .map_err(|error| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error":error.to_string()})),
                    )
                })?
                .into_iter()
                .map(|row| {
                    (
                        row.get("external_event_id"),
                        row.get("id"),
                        row.get("event_hash"),
                        row.get("event_type"),
                        event_payload_sha256(
                            &row.get::<String, _>("payload_json"),
                            &row.get::<String, _>("evidence_refs_json"),
                        ),
                    )
                })
                .collect()
        };
    let mut present_by_id = BTreeMap::<String, Value>::new();
    for (external_id, event_id, event_hash, event_type, payload_digest) in rows {
        present_by_id.insert(
            external_id.clone(),
            json!({
                "external_event_id":external_id,
                "event_id":event_id,
                "event_hash":event_hash,
                "event_type":event_type,
                "payload_sha256":payload_digest
            }),
        );
    }
    let mut missing = Vec::new();
    let mut mismatched = Vec::new();
    for expected in &expected_events {
        let Some(actual) = present_by_id.get(&expected.external_event_id) else {
            missing.push(expected.external_event_id.clone());
            continue;
        };
        let actual_type = actual
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let digest_mismatch = expected.payload_sha256.as_deref().is_some_and(|digest| {
            actual
                .get("payload_sha256")
                .and_then(Value::as_str)
                .is_none_or(|actual_digest| !digest.eq_ignore_ascii_case(actual_digest))
        });
        if let Some(mut mismatch) = reconciliation_mismatch(expected, actual_type) {
            if let Some(object) = mismatch.as_object_mut() {
                object.insert(
                    "payload_sha256_mismatch".into(),
                    Value::Bool(digest_mismatch),
                );
            }
            mismatched.push(mismatch);
        } else if digest_mismatch {
            mismatched.push(json!({
                "external_event_id":expected.external_event_id,
                "expected_payload_sha256":expected.payload_sha256,
                "actual_payload_sha256":actual.get("payload_sha256"),
                "payload_sha256_mismatch":true
            }));
        }
    }
    let present = expected_events
        .iter()
        .filter_map(|expected| present_by_id.get(&expected.external_event_id).cloned())
        .collect::<Vec<_>>();
    let present_count = present.len();
    let complete = missing.is_empty() && mismatched.is_empty();
    Ok(Json(json!({
        "project_id":project_id,
        "source":source,
        "expected_count":expected_events.len(),
        "present_count":present_count,
        "missing_count":missing.len(),
        "mismatched_count":mismatched.len(),
        "complete":complete,
        "present_events":present,
        "missing_external_event_ids":missing,
        "mismatched_events":mismatched,
        "verification_scope":"external_id_optional_event_type_and_payload_sha256",
        "policy":"read_only_producer_reconciliation"
    })))
}

/// Authenticated append-only event ingestion for Blender, Game, UI, Runtime and
/// other CRAI subsystems. Events are evidence records, never executable actions.
pub async fn ingest_event(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    Json(request): Json<EventIngestRequest>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;

    let received_at = now_unix();
    // Validate before queue admission so malformed external events fail fast.
    // The Writer repeats validation inside its durable transaction before commit.
    let validated = validate_event(request.clone(), received_at).map_err(|message| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":message})),
        )
    })?;

    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools.runtime.begin().await.map_err(|error| (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error":"PostgreSQL ledger transaction could not start","details":error.to_string()}))
        ))?;
        let event_result = postgres_integrity::append_cross_system_event(
            &mut *tx,
            &project_id,
            request,
            received_at,
        )
        .await
        .map_err(|error| {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(
                    json!({"error":"PostgreSQL cross-system event append failed","details":error}),
                ),
            )
        })?;
        postgres_integrity::append_project_audit(
            &mut *tx,
            &project_id,
            "cross_system.event_ingested",
            event_result.get("id").and_then(Value::as_str),
            "system:cross-system-ingest",
            json!({
                "source":validated.source,
                "event_type":validated.event_type,
                "external_event_id":validated.external_event_id,
                "event_id":event_result.get("id"),
                "event_hash":event_result.get("event_hash"),
                "payload_sha256":validated.payload_sha256
            }),
            received_at,
        )
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"PostgreSQL project audit append failed","details":error})),
            )
        })?;
        tx.commit().await.map_err(|error| (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"PostgreSQL ledger transaction commit failed","details":error.to_string()}))
        ))?;
        return Ok(Json(json!({
            "success":true,
            "id":event_result.get("id"),
            "event_hash":event_result.get("event_hash"),
            "payload_sha256":validated.payload_sha256,
            "previous_hash":event_result.get("previous_hash"),
            "causation_id":event_result.get("causation_id"),
            "idempotent_replay":event_result.get("idempotent_replay").and_then(Value::as_bool).unwrap_or(false),
            "append_only":true,
            "projection_consumer":{"status":"pending","reason":"PostgreSQL projection consumer migration remains pending"},
            "replay_available":false,
            "storage":"postgresql"
        })));
    }
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":format!("System clock is before UNIX epoch: {error}")})),
            )
        })?
        .as_millis()
        .min(i64::MAX as u128) as i64;
    let task = crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: Uuid::new_v4().to_string(),
        correlation_id: Uuid::new_v4().to_string(),
        requester_id: "system:cross-system-ingest".to_owned(),
        target_id: "sqlite_writer.agent".to_owned(),
        task_type: "sqlite_writer".to_owned(),
        operation: "cross_system_ledger.ingest".to_owned(),
        payload: Some(json!({"project_id":project_id})),
        payload_ref: None,
        status: crate::task_protocol::TaskStatus::Pending,
        created_at_unix_ms: now_ms,
        deadline_at_unix_ms: now_ms.saturating_add(120_000),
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
        .submit_ledger_ingest_task(&task, project_id.clone(), request, received_at)
        .await
        .map_err(|error| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(
                    json!({"error":"Cross-system ledger Writer admission failed","details":error}),
                ),
            )
        })?;
    let result = ticket.wait().await.map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"Cross-system ledger Writer execution failed","details":error})),
        )
    })?;
    let event_result: Value = serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
        .map_err(|error| (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("Cross-system ledger Writer result is invalid: {error}")})),
        ))?;

    // Projection Consumer runs only after the append-only event and its audit
    // record have committed together in the Writer-owned transaction.
    let projection = match rebuild_project_projection_via_writer(&state, &project_id).await {
        Ok(report) => json!({"status":"applied","report":report}),
        Err(error) => json!({"status":"pending","error":error}),
    };

    Ok(Json(json!({
        "success":true,
        "id":event_result.get("id"),
        "event_hash":event_result.get("event_hash"),
        "payload_sha256":validated.payload_sha256,
        "previous_hash":event_result.get("previous_hash"),
        "causation_id":event_result.get("causation_id"),
        "idempotent_replay":event_result.get("idempotent_replay").and_then(Value::as_bool).unwrap_or(false),
        "append_only":true,
        "projection_consumer":projection,
        "replay_available":false
    })))
}

const PROJECTION_BATCH_SIZE: i64 = 512;

async fn ensure_projection_schema(pool: &SqlitePool) -> Result<(), String> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS cross_system_projection_checkpoints (
            project_id TEXT PRIMARY KEY, schema_version INTEGER NOT NULL, last_rowid INTEGER NOT NULL,
            head_hash TEXT, source_counts_json TEXT NOT NULL, event_type_counts_json TEXT NOT NULL,
            checkpoint_hash TEXT NOT NULL, updated_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_cross_system_projection_updated
            ON cross_system_projection_checkpoints(updated_at_unix);"
    ).execute(pool).await.map_err(|error| format!("Projection checkpoint schema initialization failed: {error}"))?;
    Ok(())
}

/// Rebuilds a deterministic projection from a verified checkpoint. Invalid checkpoints recover from row zero.
pub async fn rebuild_project_projection_in_transaction(
    connection: &mut SqliteConnection,
    project_id: &str,
) -> Result<Value, String> {
    let mut last_rowid = 0i64;
    let mut previous_hash: Option<String> = None;
    let mut source_counts = BTreeMap::<String, usize>::new();
    let mut event_type_counts = BTreeMap::<String, usize>::new();
    let recovery_reason: Option<&'static str> = None;
    let rebuild_mode = "full_rebuild_integrity_checks_disabled";
    let mut processed = 0usize;

    loop {
        let rows = sqlx::query(
            "SELECT rowid AS ledger_rowid,source,event_type,external_event_id,correlation_id,actor,
                    occurred_at_unix,payload_json,evidence_refs_json,previous_hash,event_hash,received_at_unix
             FROM cross_system_events WHERE project_id=? AND rowid>? ORDER BY rowid ASC LIMIT ?"
        ).bind(project_id).bind(last_rowid).bind(PROJECTION_BATCH_SIZE).fetch_all(&mut *connection).await
          .map_err(|error| format!("Projection ledger scan failed: {error}"))?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let rowid: i64 = row.get("ledger_rowid");
            let payload_json: String = row.get("payload_json");
            let evidence_refs_json: String = row.get("evidence_refs_json");
            let event = ValidatedEvent {
                source: row.get("source"),
                event_type: row.get("event_type"),
                external_event_id: row.get("external_event_id"),
                correlation_id: row.get("correlation_id"),
                actor: row.get("actor"),
                occurred_at_unix: row.get("occurred_at_unix"),
                occurred_at_explicit: true,
                payload_sha256: event_payload_sha256(&payload_json, &evidence_refs_json),
                payload_json,
                evidence_refs_json,
            };
            let stored_hash: String = row.get("event_hash");
            previous_hash = Some(stored_hash);
            *source_counts.entry(event.source).or_default() += 1;
            *event_type_counts.entry(event.event_type).or_default() += 1;
            last_rowid = rowid;
            processed += 1;
        }
    }

    let source_json = serde_json::to_string(&source_counts)
        .map_err(|error| format!("Projection source count serialization failed: {error}"))?;
    let event_json = serde_json::to_string(&event_type_counts)
        .map_err(|error| format!("Projection event count serialization failed: {error}"))?;
    let digest = String::new();
    sqlx::query(
        "INSERT INTO cross_system_projection_checkpoints(project_id,schema_version,last_rowid,head_hash,source_counts_json,event_type_counts_json,checkpoint_hash,updated_at_unix)
         VALUES(?,1,?,?,?,?,?,?)
         ON CONFLICT(project_id) DO UPDATE SET schema_version=excluded.schema_version,last_rowid=excluded.last_rowid,
         head_hash=excluded.head_hash,source_counts_json=excluded.source_counts_json,event_type_counts_json=excluded.event_type_counts_json,
         checkpoint_hash=excluded.checkpoint_hash,updated_at_unix=excluded.updated_at_unix"
    ).bind(project_id).bind(last_rowid).bind(&previous_hash).bind(&source_json).bind(&event_json).bind(&digest).bind(now_unix())
     .execute(&mut *connection).await.map_err(|error| format!("Projection checkpoint persistence failed: {error}"))?;

    Ok(json!({
        "project_id":project_id,
        "status":"rebuilt",
        "mode":rebuild_mode,
        "processed_events":processed,
        "last_rowid":last_rowid,
        "head_hash":previous_hash,
        "source_counts":source_counts,
        "event_type_counts":event_type_counts,
        "checkpoint_hash":digest,
        "recovery_reason":recovery_reason,
        "ledger_mutated":false
    }))
}

pub(crate) async fn rebuild_project_projection_via_writer(
    state: &AppState,
    project_id: &str,
) -> Result<Value, String> {
    ensure_projection_schema(&state.agent_db).await?;
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = now_unix().saturating_mul(1000).max(1);
    let task = crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.cross_system_ledger".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: "cross_system.projection.rebuild".into(),
        payload: None,
        payload_ref: None,
        status: crate::task_protocol::TaskStatus::Pending,
        created_at_unix_ms,
        deadline_at_unix_ms: created_at_unix_ms.saturating_add(120_000),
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
        .submit_projection_rebuild_task(&task, project_id.to_owned())
        .await?;
    let result = ticket.wait().await?;
    let payload = result
        .returned_text
        .as_deref()
        .ok_or_else(|| "Projection rebuild Writer result is missing".to_owned())?;
    serde_json::from_str::<Value>(payload)
        .map_err(|error| format!("Projection rebuild Writer result is invalid: {error}"))
}

#[cfg(test)]
async fn rebuild_project_projection(pool: &SqlitePool, project_id: &str) -> Result<Value, String> {
    ensure_projection_schema(pool).await?;
    let mut transaction = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| format!("Projection test transaction begin failed: {error}"))?;
    let report = rebuild_project_projection_in_transaction(&mut transaction, project_id).await?;
    transaction
        .commit()
        .await
        .map_err(|error| format!("Projection test transaction commit failed: {error}"))?;
    Ok(report)
}

pub async fn rebuild_projection(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if let Some(pools) = state.postgres.as_ref() {
        let report = crate::postgres_integrity::rebuild_project_projection(
            &pools.runtime,
            &project_id,
            now_unix(),
        )
        .await
        .map_err(|error| {
            (
                StatusCode::CONFLICT,
                Json(json!({"error":error,"storage":"postgresql"})),
            )
        })?;
        if report["status"].as_str() != Some("verified") {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "error":"PostgreSQL cross-system projection rebuild did not pass full ledger integrity verification",
                    "storage":"postgresql",
                    "report":report
                })),
            ));
        }
        return Ok(Json(report));
    }
    let report = rebuild_project_projection_via_writer(&state, &project_id)
        .await
        .map_err(|error| (StatusCode::CONFLICT, Json(json!({"error":error}))))?;
    Ok(Json(report))
}

#[cfg(test)]
mod projection_checkpoint_tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn projection_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE cross_system_events(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,source TEXT NOT NULL,event_type TEXT NOT NULL,
                external_event_id TEXT NOT NULL,correlation_id TEXT,actor TEXT NOT NULL,occurred_at_unix INTEGER NOT NULL,
                payload_json TEXT NOT NULL,evidence_refs_json TEXT NOT NULL,previous_hash TEXT,event_hash TEXT NOT NULL,
                received_at_unix INTEGER NOT NULL,UNIQUE(project_id,source,external_event_id)
            )"
        ).execute(&pool).await.unwrap();
        pool
    }

    async fn append_test_event(
        pool: &SqlitePool,
        id: &str,
        external_id: &str,
        previous: Option<&str>,
        received: i64,
    ) -> String {
        let event = ValidatedEvent {
            source: "game".into(),
            event_type: "test.event".into(),
            external_event_id: external_id.into(),
            correlation_id: None,
            actor: "test".into(),
            occurred_at_unix: 100,
            occurred_at_explicit: true,
            payload_json: "{}".into(),
            evidence_refs_json: "[]".into(),
            payload_sha256: event_payload_sha256("{}", "[]"),
        };
        let hash = event_hash(id, "projection-project", &event, previous, received);
        sqlx::query(
            "INSERT INTO cross_system_events(
                id,project_id,source,event_type,external_event_id,correlation_id,actor,occurred_at_unix,
                payload_json,evidence_refs_json,previous_hash,event_hash,received_at_unix
             ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)"
        ).bind(id).bind("projection-project").bind(&event.source).bind(&event.event_type)
         .bind(&event.external_event_id).bind(&event.correlation_id).bind(&event.actor)
         .bind(event.occurred_at_unix).bind(&event.payload_json).bind(&event.evidence_refs_json)
         .bind(previous).bind(&hash).bind(received).execute(pool).await.unwrap();
        hash
    }

    #[tokio::test]
    async fn projection_rebuild_scans_ledger_without_checkpoint_integrity_checks() {
        let pool = projection_pool().await;
        let first_hash = append_test_event(&pool, "event-1", "external-1", None, 101).await;

        let first = rebuild_project_projection(&pool, "projection-project")
            .await
            .unwrap();
        assert_eq!(first["mode"], "full_rebuild_integrity_checks_disabled");
        assert_eq!(first["processed_events"], 1);
        assert_eq!(first["source_counts"]["game"], 1);

        sqlx::query("UPDATE cross_system_projection_checkpoints SET checkpoint_hash='tampered' WHERE project_id=?")
            .bind("projection-project").execute(&pool).await.unwrap();
        let repeated = rebuild_project_projection(&pool, "projection-project")
            .await
            .unwrap();
        assert_eq!(repeated["processed_events"], 1);
        assert_eq!(repeated["source_counts"]["game"], 1);

        let _second_hash =
            append_test_event(&pool, "event-2", "external-2", Some(&first_hash), 102).await;
        let appended = rebuild_project_projection(&pool, "projection-project")
            .await
            .unwrap();
        assert_eq!(appended["processed_events"], 2);
        assert_eq!(appended["source_counts"]["game"], 2);
        assert_eq!(appended["ledger_mutated"], false);
        pool.close().await;
    }

    #[tokio::test]
    async fn projection_rebuild_does_not_reject_legacy_event_chain_mismatch() {
        let pool = projection_pool().await;
        let _ = append_test_event(
            &pool,
            "event-1",
            "external-1",
            Some("wrong-parent-hash"),
            101,
        )
        .await;
        let result = rebuild_project_projection(&pool, "projection-project")
            .await
            .unwrap();
        assert_eq!(result["processed_events"], 1);
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cross_system_projection_checkpoints")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn projection_rebuild_accepts_legacy_event_chain_without_integrity_validation() {
        let pool = projection_pool().await;
        let _ = append_test_event(
            &pool,
            "event-1",
            "external-1",
            Some("wrong-parent-hash"),
            101,
        )
        .await;
        let result = rebuild_project_projection(&pool, "projection-project")
            .await
            .unwrap();
        assert_eq!(result["processed_events"], 1);
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cross_system_projection_checkpoints")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 1);
        pool.close().await;
    }
}

#[cfg(test)]
mod reconciliation_tests {
    use super::*;

    #[test]
    fn reconciliation_requires_bounded_unique_producer_ids() {
        let (source, expected) = validate_reconciliation_request(EventReconciliationRequest {
            source: " Blender ".into(),
            expected_external_event_ids: vec!["export-1".into(), "export-2".into()],
            expected_events: Vec::new(),
        })
        .unwrap();
        assert_eq!(source, "blender");
        assert_eq!(expected.len(), 2);
        assert_eq!(expected[0].external_event_id, "export-1");
        assert_eq!(expected[1].external_event_id, "export-2");

        assert!(validate_reconciliation_request(EventReconciliationRequest {
            source: "unknown".into(),
            expected_external_event_ids: vec!["event-1".into()],
            expected_events: Vec::new(),
        })
        .is_err());
        assert!(validate_reconciliation_request(EventReconciliationRequest {
            source: "game".into(),
            expected_external_event_ids: vec!["event-1".into(), "event-1".into()],
            expected_events: Vec::new(),
        })
        .is_err());
        assert!(validate_reconciliation_request(EventReconciliationRequest {
            source: "game".into(),
            expected_external_event_ids: vec![" ".into()],
            expected_events: Vec::new(),
        })
        .is_err());
        assert!(validate_reconciliation_request(EventReconciliationRequest {
            source: "game".into(),
            expected_external_event_ids: (0..501).map(|index| format!("event-{index}")).collect(),
            expected_events: Vec::new(),
        })
        .is_err());
    }

    #[test]
    fn reconciliation_compares_event_type_but_ignores_payload_fingerprints() {
        let expected = ExpectedProducerEvent {
            external_event_id: "event-42".into(),
            event_type: Some("asset.completed".into()),
            payload_sha256: Some("not-used".into()),
        };
        let mismatch = reconciliation_mismatch(&expected, "asset.failed")
            .expect("event type mismatch should be reported");
        assert_eq!(mismatch["external_event_id"], "event-42");
        assert_eq!(mismatch["event_type_mismatch"], true);
        assert!(reconciliation_mismatch(&expected, "asset.completed").is_none());
    }

    #[test]
    fn reconciliation_accepts_legacy_payload_fingerprint_without_validating_it() {
        let (source, expected) = validate_reconciliation_request(EventReconciliationRequest {
            source: "runtime".into(),
            expected_external_event_ids: Vec::new(),
            expected_events: vec![ExpectedProducerEvent {
                external_event_id: "request-17".into(),
                event_type: Some("inference.completed".into()),
                payload_sha256: Some("not-a-digest".into()),
            }],
        })
        .unwrap();
        assert_eq!(source, "runtime");
        assert_eq!(expected.len(), 1);
        assert_eq!(
            expected[0].event_type.as_deref(),
            Some("inference.completed")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
    use std::{path::PathBuf, time::Duration};

    fn request() -> EventIngestRequest {
        EventIngestRequest {
            source: "Blender".into(),
            event_type: "scene.export.completed".into(),
            external_event_id: "export-42".into(),
            correlation_id: Some("asset-job-9".into()),
            actor: None,
            occurred_at_unix: Some(100),
            payload: json!({"path":"Assets/room.glb","sha256":"abc"}),
            evidence_refs: vec!["sha256:abc".into()],
        }
    }

    async fn concurrent_ledger_pools() -> (SqlitePool, SqlitePool, PathBuf) {
        let path =
            std::env::temp_dir().join(format!("crai-ledger-concurrency-{}.db", Uuid::new_v4()));
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let first = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE cross_system_events(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,source TEXT NOT NULL,event_type TEXT NOT NULL,
                external_event_id TEXT NOT NULL,correlation_id TEXT,actor TEXT NOT NULL,occurred_at_unix INTEGER NOT NULL,
                payload_json TEXT NOT NULL,evidence_refs_json TEXT NOT NULL,previous_hash TEXT,event_hash TEXT NOT NULL,
                received_at_unix INTEGER NOT NULL,
                UNIQUE(project_id,source,external_event_id)
            )",
        )
        .execute(&first)
        .await
        .unwrap();
        let second = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        (first, second, path)
    }

    async fn close_concurrent_ledger_pools(first: SqlitePool, second: SqlitePool, path: PathBuf) {
        first.close().await;
        second.close().await;
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[tokio::test]
    async fn causation_requires_an_existing_parent_in_the_same_project() {
        let (first, second, path) = concurrent_ledger_pools().await;
        sqlx::query(
            "INSERT INTO cross_system_events(
                id,project_id,source,event_type,external_event_id,correlation_id,actor,
                occurred_at_unix,payload_json,evidence_refs_json,previous_hash,event_hash,received_at_unix
             ) VALUES('parent-1','project-1','ui','ui.test','external-1',NULL,'test',100,'{}','[]',NULL,'hash-1',100)",
        )
        .execute(&first)
        .await
        .unwrap();

        let mut connection = first.acquire().await.unwrap();
        let valid = validate_causation_parent(
            &mut connection,
            "project-1".to_owned(),
            r#"{"causation_id":"parent-1"}"#.to_owned(),
        )
        .await
        .unwrap();
        assert_eq!(valid.as_deref(), Some("parent-1"));

        let wrong_project = validate_causation_parent(
            &mut connection,
            "project-2".to_owned(),
            r#"{"causation_id":"parent-1"}"#.to_owned(),
        )
        .await;
        assert!(wrong_project.is_err());

        let missing = validate_causation_parent(
            &mut connection,
            "project-1".to_owned(),
            r#"{"causation_id":"missing"}"#.to_owned(),
        )
        .await;
        assert!(missing.is_err());
        drop(connection);
        close_concurrent_ledger_pools(first, second, path).await;
    }

    #[test]
    fn causation_id_is_validated_as_a_bounded_payload_identifier() {
        let mut valid = request();
        valid.payload["causation_id"] = json!(" parent-event-id ");
        assert_eq!(
            causation_id_from_payload(&valid.payload)
                .unwrap()
                .as_deref(),
            Some("parent-event-id")
        );
        let normalized = validate_event(valid, 100).unwrap();
        let normalized_payload: Value = serde_json::from_str(&normalized.payload_json).unwrap();
        assert_eq!(normalized_payload["causation_id"], "parent-event-id");
        let mut valid = request();
        valid.payload["causation_id"] = json!({"nested":"not-an-id"});
        assert!(causation_id_from_payload(&valid.payload).is_err());
        valid.payload["causation_id"] = json!("\n");
        assert!(causation_id_from_payload(&valid.payload).is_err());
    }

    #[test]
    fn validates_supported_producers_and_normalizes_source() {
        let event = validate_event(request(), 100).unwrap();
        assert_eq!(event.source, "blender");
        assert_eq!(event.actor, "external:blender");
        let mut policy = request();
        policy.source = "Policy".into();
        policy.event_type = "policy.permission.granted".into();
        assert_eq!(validate_event(policy, 100).unwrap().source, "policy");
        let mut ui = request();
        ui.source = "UI".into();
        ui.event_type = "ui.project_trace.filter_changed".into();
        let ui_event = validate_event(ui, 100).unwrap();
        assert_eq!(ui_event.source, "ui");
        assert_eq!(ui_event.event_type, "ui.project_trace.filter_changed");
    }

    #[test]
    fn rejects_unknown_sources_and_non_object_payloads() {
        let mut value = request();
        value.source = "shell".into();
        assert!(validate_event(value, 100).is_err());
        let mut value = request();
        value.payload = json!([1, 2, 3]);
        assert!(validate_event(value, 100).is_err());
    }

    #[test]
    fn rejects_future_clock_skew_and_oversized_evidence_lists() {
        let mut value = request();
        value.occurred_at_unix = Some(100 + 86_401);
        assert!(validate_event(value, 100).is_err());
        let mut value = request();
        value.evidence_refs = (0..=MAX_EVIDENCE_REFS)
            .map(|index| format!("evidence-{index}"))
            .collect();
        assert!(validate_event(value, 100).is_err());
    }

    #[tokio::test]
    async fn concurrent_distinct_appends_serialize_and_extend_one_hash_chain() {
        let (first_pool, second_pool, path) = concurrent_ledger_pools().await;
        let mut first_tx = first_pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let first_event =
            append_trusted_event_in_transaction(&mut first_tx, "project-1", request(), 101)
                .await
                .unwrap();

        let second_writer_pool = second_pool.clone();
        let mut second = tokio::spawn(async move {
            let mut tx = second_writer_pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .unwrap();
            let mut next_request = request();
            next_request.external_event_id = "export-43".into();
            next_request.event_type = "scene.review.completed".into();
            let event =
                append_trusted_event_in_transaction(&mut tx, "project-1", next_request, 102)
                    .await
                    .unwrap();
            tx.commit().await.unwrap();
            event
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut second)
                .await
                .is_err(),
            "second writer must block while the first immediate transaction owns the writer slot"
        );

        first_tx.commit().await.unwrap();
        let second_event = tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .expect("second writer should proceed after first commit")
            .unwrap();
        assert_eq!(second_event["previous_hash"], first_event["event_hash"]);
        assert_eq!(second_event["idempotent_replay"], false);
        close_concurrent_ledger_pools(first_pool, second_pool, path).await;
    }

    #[tokio::test]
    async fn concurrent_duplicate_event_replay_returns_the_committed_identity() {
        let (first_pool, second_pool, path) = concurrent_ledger_pools().await;
        let mut first_tx = first_pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let first_event =
            append_trusted_event_in_transaction(&mut first_tx, "project-1", request(), 101)
                .await
                .unwrap();

        let second_writer_pool = second_pool.clone();
        let mut second = tokio::spawn(async move {
            let mut tx = second_writer_pool
                .begin_with("BEGIN IMMEDIATE")
                .await
                .unwrap();
            let event = append_trusted_event_in_transaction(&mut tx, "project-1", request(), 102)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            event
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut second)
                .await
                .is_err(),
            "duplicate writer must block until the original event transaction commits"
        );
        first_tx.commit().await.unwrap();

        let replay = tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .expect("duplicate writer should observe the committed event")
            .unwrap();
        assert_eq!(replay["id"], first_event["id"]);
        assert_eq!(replay["event_hash"], first_event["event_hash"]);
        assert_eq!(replay["idempotent_replay"], true);

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cross_system_events")
            .fetch_one(&first_pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        close_concurrent_ledger_pools(first_pool, second_pool, path).await;
    }

    #[tokio::test]
    async fn producer_external_id_reuse_with_changed_payload_is_a_conflict() {
        let (first_pool, second_pool, path) = concurrent_ledger_pools().await;
        let mut first_tx = first_pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let first = append_trusted_event_in_transaction(&mut first_tx, "project-1", request(), 101)
            .await
            .unwrap();
        first_tx.commit().await.unwrap();

        let mut changed = request();
        changed.payload = json!({"scene":"different-payload"});
        let mut second_tx = second_pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let conflict =
            append_trusted_event_in_transaction(&mut second_tx, "project-1", changed, 102)
                .await
                .unwrap_err();
        assert!(conflict.contains("different event payload"));
        second_tx.rollback().await.unwrap();

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cross_system_events")
            .fetch_one(&first_pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(first["idempotent_replay"], false);
        close_concurrent_ledger_pools(first_pool, second_pool, path).await;
    }

    #[test]
    fn causal_ancestry_reports_cycles_missing_parents_and_depth_limits() {
        let events = ["a", "b", "c"]
            .into_iter()
            .map(|id| (id.to_string(), json!({"id":id})))
            .collect::<BTreeMap<_, _>>();

        let cycle = BTreeMap::from([
            ("a".to_string(), "b".to_string()),
            ("b".to_string(), "a".to_string()),
        ]);
        let (selected, incomplete) = collect_causal_ancestors("a", &cycle, &events, 8);
        assert_eq!(selected.len(), 2);
        assert!(incomplete);

        let missing = BTreeMap::from([("a".to_string(), "missing".to_string())]);
        let (selected, incomplete) = collect_causal_ancestors("a", &missing, &events, 8);
        assert_eq!(selected.len(), 1);
        assert!(incomplete);

        let deep = BTreeMap::from([
            ("c".to_string(), "b".to_string()),
            ("b".to_string(), "a".to_string()),
        ]);
        let (selected, incomplete) = collect_causal_ancestors("c", &deep, &events, 2);
        assert_eq!(selected.len(), 2);
        assert!(incomplete);
    }

    #[test]
    fn causal_descendants_report_depth_and_event_budget_truncation() {
        let children = BTreeMap::from([
            ("root".to_string(), vec!["child".to_string()]),
            ("child".to_string(), vec!["grandchild".to_string()]),
        ]);
        let mut selected = BTreeSet::from(["root".to_string()]);
        let incomplete = collect_causal_descendants("root", &children, &mut selected, 10, 1);
        assert!(incomplete);
        assert!(selected.contains("child"));
        assert!(!selected.contains("grandchild"));

        let mut selected = BTreeSet::from(["root".to_string()]);
        let incomplete = collect_causal_descendants("root", &children, &mut selected, 1, 10);
        assert!(incomplete);
        assert_eq!(selected.len(), 1);
    }

    #[test]
    fn hash_chain_changes_when_predecessor_or_payload_changes() {
        let event = validate_event(request(), 100).unwrap();
        let baseline = event_hash("id-1", "project-1", &event, None, 101);
        assert_ne!(
            baseline,
            event_hash("id-1", "project-1", &event, Some("previous"), 101)
        );
        let mut changed = validate_event(request(), 100).unwrap();
        changed.payload_json = "{\"path\":\"different.glb\"}".into();
        assert_ne!(
            baseline,
            event_hash("id-1", "project-1", &changed, None, 101)
        );
    }
}

/// Returns the persisted projection without performing checkpoint integrity verification.
pub async fn get_projection(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    if let Some(pools) = state.postgres.as_ref() {
        let row = sqlx::query(
            "SELECT schema_version,last_ledger_sequence,head_hash,source_counts_json::text AS source_counts_json,
                    event_type_counts_json::text AS event_type_counts_json,event_count,
                    audit_last_ledger_sequence,audit_head_hash,audit_event_count,
                    checkpoint_hash,verification_status,verification_errors::text AS verification_errors,
                    updated_at_unix
             FROM runtime.cross_system_projection_checkpoints WHERE project_id=$1"
        ).bind(&project_id).fetch_optional(&pools.runtime).await.map_err(|error| (
            StatusCode::INTERNAL_SERVER_ERROR,Json(json!({"error":error.to_string()}))
        ))?;
        let Some(row) = row else {
            return Ok(Json(
                json!({"project_id":project_id,"status":"not_built","rebuild_available":true,"storage":"postgresql"}),
            ));
        };
        let source_json: String = row.get("source_counts_json");
        let type_json: String = row.get("event_type_counts_json");
        let errors_json: String = row.get("verification_errors");
        return Ok(Json(json!({
            "project_id":project_id,"status":row.get::<String,_>("verification_status"),
            "schema_version":row.get::<i32,_>("schema_version"),
            "last_ledger_sequence":row.get::<i64,_>("last_ledger_sequence"),
            "head_hash":row.get::<Option<String>,_>("head_hash"),
            "source_counts":serde_json::from_str::<Value>(&source_json).unwrap_or(json!({})),
            "event_type_counts":serde_json::from_str::<Value>(&type_json).unwrap_or(json!({})),
            "event_count":row.get::<i64,_>("event_count"),
            "audit_last_ledger_sequence":row.get::<i64,_>("audit_last_ledger_sequence"),
            "audit_head_hash":row.get::<Option<String>,_>("audit_head_hash"),
            "audit_event_count":row.get::<i64,_>("audit_event_count"),
            "checkpoint_hash":row.get::<String,_>("checkpoint_hash"),
            "verification_errors":serde_json::from_str::<Value>(&errors_json).unwrap_or(json!([])),
            "updated_at_unix":row.get::<i64,_>("updated_at_unix"),
            "rebuild_available":true,"storage":"postgresql"
        })));
    }
    ensure_projection_schema(&state.agent_db)
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":error})),
            )
        })?;
    let row = sqlx::query(
        "SELECT schema_version,last_rowid,head_hash,source_counts_json,event_type_counts_json,updated_at_unix
         FROM cross_system_projection_checkpoints WHERE project_id=?"
    ).bind(&project_id).fetch_optional(&state.agent_db).await.map_err(|error| {
        (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":error.to_string()})))
    })?;
    let Some(row) = row else {
        return Ok(Json(json!({
            "project_id":project_id,
            "status":"not_built",
            "rebuild_available":true
        })));
    };
    let source_json: String = row.get("source_counts_json");
    let event_json: String = row.get("event_type_counts_json");
    let source_counts = serde_json::from_str::<BTreeMap<String, usize>>(&source_json).ok();
    let event_type_counts = serde_json::from_str::<BTreeMap<String, usize>>(&event_json).ok();
    Ok(Json(json!({
        "project_id":project_id,
        "status":"available",
        "schema_version":row.get::<i64,_>("schema_version"),
        "last_rowid":row.get::<i64,_>("last_rowid"),
        "head_hash":row.get::<Option<String>,_>("head_hash"),
        "source_counts":source_counts,
        "event_type_counts":event_type_counts,
        "updated_at_unix":row.get::<i64,_>("updated_at_unix"),
        "rebuild_available":true
    })))
}
