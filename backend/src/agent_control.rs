use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Connection, Row, SqliteConnection, SqlitePool};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
fn control_token_matches(expected: &str, supplied: &str) -> bool {
    if !(32..=256).contains(&expected.len()) || supplied.len() != expected.len() {
        return false;
    }
    supplied
        .bytes()
        .zip(expected.bytes())
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}

pub(crate) fn require_control_auth(headers: &HeaderMap) -> Result<(), (StatusCode, Json<Value>)> {
    let expected = std::env::var("CRAI_CONTROL_TOKEN").unwrap_or_default();
    if !(32..=256).contains(&expected.len()) {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "Grant administration is disabled: configure CRAI_CONTROL_TOKEN (32-256 characters)",
        ));
    }
    let supplied = headers
        .get("x-crai-control-token")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !control_token_matches(&expected, supplied) {
        return Err(err(
            StatusCode::UNAUTHORIZED,
            "Valid CRAI control token required",
        ));
    }
    Ok(())
}

fn valid_capability(value: &str) -> bool {
    matches!(
        value,
        "workspace.read" | "workspace.write" | "process.execute"
    )
}

const CODE_EXECUTION_WARNING: &str = "코드 실행 허용: cargo check/test는 서버 계정 권한으로 build.rs, proc-macro, Cargo 설정 및 프로젝트 테스트 코드를 실행할 수 있습니다.";

fn code_execution_acknowledged(capability: &str, acknowledged: Option<bool>) -> bool {
    capability != "process.execute" || acknowledged == Some(true)
}

fn validate_grant_policy(
    capability: &str,
    scope: &str,
    ttl_seconds: i64,
    one_time: bool,
    acknowledged: Option<bool>,
) -> Result<(), &'static str> {
    if !valid_capability(capability) {
        return Err("Unsupported capability");
    }
    if !code_execution_acknowledged(capability, acknowledged) {
        return Err(CODE_EXECUTION_WARNING);
    }
    if capability == "process.execute" {
        if scope != "project" {
            return Err("process.execute grants must be project-scoped");
        }
        if !one_time {
            return Err("process.execute grants must be one-time");
        }
        if !(60..=3600).contains(&ttl_seconds) {
            return Err("process.execute grants must expire within 60 seconds to 1 hour");
        }
    }
    Ok(())
}

fn scope_matches(scope: &str, resource: &str) -> bool {
    // Permission checks operate on normalized project-relative paths. Reject
    // traversal, drive-qualified, absolute, and backslash forms before applying
    // prefix semantics; otherwise "src/../secrets" could satisfy a "src" grant.
    if resource != "project" && !crate::patch_engine::valid_patch_path(resource) {
        return false;
    }
    if scope == "project" {
        return true;
    }
    if !crate::patch_engine::valid_patch_path(scope) {
        return false;
    }
    resource == scope
        || resource
            .strip_prefix(scope)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

#[cfg(test)]
mod capability_tests {
    use super::{code_execution_acknowledged, valid_capability};

    #[test]
    fn permission_scope_matching_respects_path_boundaries() {
        use super::scope_matches;

        assert!(scope_matches("project", "src/main.rs"));
        assert!(scope_matches("src", "src"));
        assert!(scope_matches("src", "src/main.rs"));
        assert!(scope_matches("src/lib", "src/lib/module.rs"));
        assert!(!scope_matches("src", "src-private/main.rs"));
        assert!(!scope_matches("src/lib", "src/library.rs"));
        assert!(!scope_matches("src/lib", "tests/main.rs"));
        assert!(!scope_matches("src/lib", "src"));
        assert!(!scope_matches("src", "src/../secrets.env"));
        assert!(!scope_matches("src", "src\\\\secrets.env"));
        assert!(!scope_matches("../", "secrets.env"));
        assert!(!scope_matches("src", "C:/secrets.env"));
        assert!(scope_matches("project", "src/main.rs"));
    }

    #[test]
    fn only_enforced_workspace_capabilities_can_be_granted() {
        assert!(valid_capability("workspace.read"));
        assert!(valid_capability("workspace.write"));
        assert!(valid_capability("process.execute"));
        assert!(!valid_capability("knowledge.acquire"));
        assert!(!code_execution_acknowledged("process.execute", None));
        assert!(!code_execution_acknowledged("process.execute", Some(false)));
        assert!(code_execution_acknowledged("process.execute", Some(true)));
        assert!(code_execution_acknowledged("workspace.read", None));
        assert!(!valid_capability("unknown"));
        assert!(
            super::validate_grant_policy("process.execute", "project", 300, true, Some(true))
                .is_ok()
        );
        assert!(
            super::validate_grant_policy("process.execute", "project", 300, false, Some(true))
                .is_err()
        );
        assert!(
            super::validate_grant_policy("process.execute", "src", 300, true, Some(true)).is_err()
        );
        assert!(
            super::validate_grant_policy("process.execute", "project", 3601, true, Some(true))
                .is_err()
        );
        assert!(
            super::validate_grant_policy("process.execute", "project", 300, true, None).is_err()
        );
    }

    #[test]
    fn resource_scopes_match_only_complete_path_prefixes() {
        assert!(super::scope_matches("project", "src/main.rs"));
        assert!(super::scope_matches("src", "src/main.rs"));
        assert!(super::scope_matches("src/main.rs", "src/main.rs"));
        assert!(!super::scope_matches("src", "src2/main.rs"));
        assert!(!super::scope_matches("src/main.rs", "src/lib.rs"));
    }
}
pub async fn record_event_in_transaction_owned(
    conn: &mut SqliteConnection,
    project_id: String,
    event_type: String,
    resource_id: Option<String>,
    details: Value,
) -> Result<(), sqlx::Error> {
    let actor = "local_user".to_owned();
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM project_execution_audit WHERE project_id = ? ORDER BY rowid DESC LIMIT 1"
    )
    .bind(project_id.clone())
    .fetch_optional(&mut *conn)
    .await?;
    let created_at = now();
    let id = Uuid::new_v4().to_string();
    let details_json = details.to_string();
    let event_hash = audit_event_hash_v2(
        &id,
        &project_id,
        &event_type,
        resource_id.as_deref(),
        &actor,
        previous.as_deref(),
        created_at,
        &details_json,
    );
    sqlx::query(
        "INSERT INTO project_execution_audit(id,project_id,event_type,resource_id,actor,details_json,previous_hash,event_hash,created_at_unix) VALUES(?,?,?,?,?,?,?,?,?)"
    )
    .bind(id)
    .bind(project_id)
    .bind(event_type)
    .bind(resource_id)
    .bind(actor)
    .bind(details_json)
    .bind(previous)
    .bind(event_hash)
    .bind(created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
pub fn record_event_in_transaction<'a>(
    conn: &'a mut SqliteConnection,
    project_id: &'a str,
    event_type: &'a str,
    resource_id: Option<&'a str>,
    details: Value,
) -> impl std::future::Future<Output = Result<(), sqlx::Error>> + Send + 'a {
    let project_id = project_id.to_owned();
    let event_type = event_type.to_owned();
    let resource_id = resource_id.map(str::to_owned);
    async move {
        record_event_in_transaction_owned(conn, project_id, event_type, resource_id, details).await
    }
}
pub async fn record_event_in_transaction_as(
    conn: &mut SqliteConnection,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    actor: &str,
    details: Value,
) -> Result<(), sqlx::Error> {
    let project_id = project_id.to_owned();
    let event_type = event_type.to_owned();
    let resource_id = resource_id.map(str::to_owned);
    let actor = actor.trim().to_owned();
    if actor.is_empty() || actor.len() > 128 {
        return Err(sqlx::Error::Protocol(
            "Audit actor must contain 1..=128 bytes".to_string(),
        ));
    }
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM project_execution_audit WHERE project_id = ? ORDER BY rowid DESC LIMIT 1"
    )
    .bind(project_id.clone())
    .fetch_optional(&mut *conn)
    .await?;
    let created_at = now();
    let id = Uuid::new_v4().to_string();
    let details_json = details.to_string();
    let event_hash = audit_event_hash_v2(
        &id,
        &project_id,
        &event_type,
        resource_id.as_deref(),
        &actor,
        previous.as_deref(),
        created_at,
        &details_json,
    );
    sqlx::query(
        "INSERT INTO project_execution_audit(id,project_id,event_type,resource_id,actor,details_json,previous_hash,event_hash,created_at_unix) VALUES(?,?,?,?,?,?,?,?,?)"
    )
    .bind(id)
    .bind(project_id)
    .bind(event_type)
    .bind(resource_id)
    .bind(actor)
    .bind(details_json)
    .bind(previous)
    .bind(event_hash)
    .bind(created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
fn audit_event_hash_v2(
    id: &str,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    actor: &str,
    previous_hash: Option<&str>,
    created_at_unix: i64,
    details_json: &str,
) -> String {
    let canonical = json!([
        2,
        id,
        project_id,
        event_type,
        resource_id.unwrap_or(""),
        actor,
        previous_hash.unwrap_or(""),
        created_at_unix,
        details_json
    ])
    .to_string();
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

fn audit_event_hash_v1(
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    previous_hash: Option<&str>,
    created_at_unix: i64,
    details_json: &str,
) -> String {
    let canonical = format!(
        "{}|{}|{}|{}|{}|{}",
        project_id,
        event_type,
        resource_id.unwrap_or(""),
        previous_hash.unwrap_or(""),
        created_at_unix,
        details_json
    );
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

async fn append_audit(
    conn: &mut SqliteConnection,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    details: Value,
) -> Result<(), sqlx::Error> {
    append_audit_owned(
        conn,
        project_id.to_owned(),
        event_type.to_owned(),
        resource_id.map(str::to_owned),
        "local_user".to_owned(),
        details,
    )
    .await
}

async fn append_audit_as(
    conn: &mut SqliteConnection,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    actor: &str,
    details: Value,
) -> Result<(), sqlx::Error> {
    append_audit_owned(
        conn,
        project_id.to_owned(),
        event_type.to_owned(),
        resource_id.map(str::to_owned),
        actor.trim().to_owned(),
        details,
    )
    .await
}

async fn append_audit_owned(
    conn: &mut SqliteConnection,
    project_id: String,
    event_type: String,
    resource_id: Option<String>,
    actor: String,
    details: Value,
) -> Result<(), sqlx::Error> {
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM project_execution_audit WHERE project_id = ? ORDER BY rowid DESC LIMIT 1"
    )
    .bind(project_id.clone())
    .fetch_optional(&mut *conn)
    .await?;
    let created_at = now();
    let id = Uuid::new_v4().to_string();
    let details_json = details.to_string();
    let event_hash = audit_event_hash_v2(
        &id,
        &project_id,
        &event_type,
        resource_id.as_deref(),
        &actor,
        previous.as_deref(),
        created_at,
        &details_json,
    );
    sqlx::query(
        "INSERT INTO project_execution_audit(id,project_id,event_type,resource_id,actor,details_json,previous_hash,event_hash,created_at_unix) VALUES(?,?,?,?,?,?,?,?,?)"
    )
    .bind(id)
    .bind(project_id)
    .bind(event_type)
    .bind(resource_id)
    .bind(actor)
    .bind(details_json)
    .bind(previous)
    .bind(event_hash)
    .bind(created_at)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod audit_hash_tests {
    use super::{audit_event_hash_v1, audit_event_hash_v2};

    #[test]
    fn v2_hash_binds_event_identity_actor_and_structured_fields() {
        let baseline = audit_event_hash_v2(
            "event-1",
            "project-1",
            "runtime.failover",
            Some("model-a"),
            "local_user",
            None,
            123,
            r#"{"status":"active"}"#,
        );
        assert_ne!(
            baseline,
            audit_event_hash_v2(
                "event-2",
                "project-1",
                "runtime.failover",
                Some("model-a"),
                "local_user",
                None,
                123,
                r#"{"status":"active"}"#,
            )
        );
        assert_ne!(
            baseline,
            audit_event_hash_v2(
                "event-1",
                "project-1",
                "runtime.failover",
                Some("model-a"),
                "agent",
                None,
                123,
                r#"{"status":"active"}"#,
            )
        );
        assert_ne!(
            baseline,
            audit_event_hash_v2(
                "event-1",
                "project-1",
                "runtime.failover",
                Some("model-b"),
                "local_user",
                None,
                123,
                r#"{"status":"active"}"#,
            )
        );
    }

    #[test]
    fn legacy_hash_remains_verifiable_for_existing_audit_rows() {
        let legacy = audit_event_hash_v1(
            "project-1",
            "runtime.failover",
            Some("model-a"),
            None,
            123,
            r#"{"status":"active"}"#,
        );
        assert_eq!(legacy.len(), 64);
    }
}

#[derive(Deserialize)]
pub struct CreateGrant {
    pub capability: String,
    pub resource_scope: Option<String>,
    pub expires_in_seconds: Option<i64>,
    pub one_time: Option<bool>,
    pub code_execution_acknowledged: Option<bool>,
}
pub async fn list_grants(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    let rows=sqlx::query("SELECT id,capability,resource_scope,expires_at_unix,one_time,consumed_at_unix,revoked_at_unix,created_at_unix FROM project_permission_grants WHERE project_id=? ORDER BY created_at_unix DESC LIMIT 200")
        .bind(&project_id).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let grants:Vec<Value>=rows.into_iter().map(|r|{
        let capability:String=r.get("capability");
        json!({
            "id":r.get::<String,_>("id"),"capability":capability,
            "resource_scope":r.get::<String,_>("resource_scope"),
            "expires_at_unix":r.get::<Option<i64>,_>("expires_at_unix"),
            "one_time":r.get::<i64,_>("one_time")!=0,
            "consumed_at_unix":r.get::<Option<i64>,_>("consumed_at_unix"),
            "revoked_at_unix":r.get::<Option<i64>,_>("revoked_at_unix"),
            "created_at_unix":r.get::<i64,_>("created_at_unix"),
            "warning":if capability == "process.execute" { Some(CODE_EXECUTION_WARNING) } else { None }
        })
    }).collect();
    Ok(Json(
        json!({"project_id":project_id,"grants":grants,"default_policy":"deny"}),
    ))
}
pub async fn create_grant(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    Json(p): Json<CreateGrant>,
) -> ApiResult {
    require_control_auth(&headers)?;
    let scope = p.resource_scope.as_deref().unwrap_or("project").trim();
    if scope != "project"
        && (scope.is_empty()
            || scope.starts_with('/')
            || scope.contains('\\')
            || scope.as_bytes().get(1) == Some(&b':')
            || scope.len() > 512
            || scope
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == ".."))
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "resource_scope must be project or a normalized relative path prefix",
        ));
    }
    let ttl = p.expires_in_seconds.unwrap_or(3600);
    if !(60..=2_592_000).contains(&ttl) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Grant expiry must be between 60 seconds and 30 days",
        ));
    }
    if let Err(message) = validate_grant_policy(
        &p.capability,
        scope,
        ttl,
        p.one_time.unwrap_or(false),
        p.code_execution_acknowledged,
    ) {
        return Err(err(StatusCode::BAD_REQUEST, message));
    }
    let id = Uuid::new_v4().to_string();
    let created = now();
    let expires = created + ttl;
    let mut tx = state
        .agent_db
        .begin()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id=?")
        .bind(&project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if exists == 0 {
        return Err(err(StatusCode::NOT_FOUND, "Project not found"));
    }
    sqlx::query("INSERT INTO project_permission_grants(id,project_id,capability,resource_scope,expires_at_unix,one_time,created_at_unix) VALUES(?,?,?,?,?,?,?)")
        .bind(&id).bind(&project_id).bind(&p.capability).bind(scope).bind(expires).bind(if p.one_time.unwrap_or(false){1}else{0}).bind(created)
        .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    append_audit(&mut tx,&project_id,"permission.granted",Some(&id),json!({"capability":p.capability,"resource_scope":scope,"expires_at_unix":expires,"one_time":p.one_time.unwrap_or(false),"code_execution_acknowledged":p.code_execution_acknowledged.unwrap_or(false)}))
        .await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    crate::cross_system_ledger::append_trusted_event_in_transaction(
        &mut *tx,
        &project_id,
        crate::cross_system_ledger::EventIngestRequest {
            source: "policy".into(),
            event_type: "policy.permission.granted".into(),
            external_event_id: format!("permission-grant:{id}:granted"),
            correlation_id: Some(id.clone()),
            actor: Some("local_user".into()),
            occurred_at_unix: Some(created),
            payload: json!({
                "grant_id": id,
                "capability": p.capability,
                "resource_scope": scope,
                "expires_at_unix": expires,
                "one_time": p.one_time.unwrap_or(false),
                "code_execution_acknowledged": p.code_execution_acknowledged.unwrap_or(false)
            }),
            evidence_refs: vec![format!("permission-grant:{id}")],
        },
        created,
    )
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    tx.commit()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        json!({"grant_id":id,"capability":p.capability,"resource_scope":scope,"expires_at_unix":expires,"one_time":p.one_time.unwrap_or(false),"warning":if p.capability == "process.execute" { Some(CODE_EXECUTION_WARNING) } else { None }}),
    ))
}
pub async fn revoke_grant(
    State(state): State<Arc<AppState>>,
    Path((project_id, grant_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    let mut tx = state
        .agent_db
        .begin()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let result=sqlx::query("UPDATE project_permission_grants SET revoked_at_unix=? WHERE id=? AND project_id=? AND revoked_at_unix IS NULL")
        .bind(now()).bind(&grant_id).bind(&project_id).execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    if result.rows_affected() != 1 {
        return Err(err(
            StatusCode::NOT_FOUND,
            "Active permission grant not found",
        ));
    }
    let revoked_at = now();
    append_audit(
        &mut tx,
        &project_id,
        "permission.revoked",
        Some(&grant_id),
        json!({"revoked_at_unix": revoked_at}),
    )
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    crate::cross_system_ledger::append_trusted_event_in_transaction(
        &mut *tx,
        &project_id,
        crate::cross_system_ledger::EventIngestRequest {
            source: "policy".into(),
            event_type: "policy.permission.revoked".into(),
            external_event_id: format!("permission-grant:{grant_id}:revoked"),
            correlation_id: Some(grant_id.clone()),
            actor: Some("local_user".into()),
            occurred_at_unix: Some(revoked_at),
            payload: json!({"grant_id": grant_id, "revoked_at_unix": revoked_at}),
            evidence_refs: vec![format!("permission-grant:{grant_id}")],
        },
        revoked_at,
    )
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    tx.commit()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(json!({"grant_id":grant_id,"revoked":true})))
}
pub async fn verify_audit(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    require_permission(&state, &project_id, "workspace.read", "project").await?;
    let rows = sqlx::query(
        "SELECT id,event_type,resource_id,actor,details_json,previous_hash,event_hash,created_at_unix
         FROM project_execution_audit WHERE project_id=? ORDER BY rowid ASC",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut expected_previous: Option<String> = None;
    let mut invalid_event: Option<String> = None;
    let mut legacy_unbound_events = 0usize;
    let mut v2_events = 0usize;
    for row in &rows {
        let id: String = row.get("id");
        let event_type: String = row.get("event_type");
        let resource_id: Option<String> = row.get("resource_id");
        let actor: String = row.get("actor");
        let details_json: String = row.get("details_json");
        let previous_hash: Option<String> = row.get("previous_hash");
        let event_hash: String = row.get("event_hash");
        let created_at: i64 = row.get("created_at_unix");
        let v2 = audit_event_hash_v2(
            &id,
            &project_id,
            &event_type,
            resource_id.as_deref(),
            &actor,
            expected_previous.as_deref(),
            created_at,
            &details_json,
        );
        if previous_hash != expected_previous {
            invalid_event = Some(id);
            break;
        }
        if event_hash == v2 {
            v2_events += 1;
        } else {
            let legacy = audit_event_hash_v1(
                &project_id,
                &event_type,
                resource_id.as_deref(),
                expected_previous.as_deref(),
                created_at,
                &details_json,
            );
            if event_hash == legacy {
                legacy_unbound_events += 1;
            } else {
                invalid_event = Some(id);
                break;
            }
        }
        expected_previous = Some(event_hash);
    }
    Ok(Json(
        json!({"project_id":project_id,"valid":invalid_event.is_none(),
        "checked_events":rows.len(),"first_invalid_event_id":invalid_event,
        "hash_versions":{"v2_identity_and_actor_bound":v2_events,"v1_legacy_unbound":legacy_unbound_events},
        "legacy_identity_actor_tamper_protection":"unavailable_for_pre_v2_events",
        "algorithm":"SHA-256 chained event digest; v2 hashes canonical JSON fields including event ID and actor"}),
    ))
}

pub fn record_event(
    state: &AppState,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    details: Value,
) -> impl std::future::Future<Output = Result<(), (StatusCode, Json<Value>)>> + Send + 'static {
    record_event_as(
        state,
        project_id,
        event_type,
        resource_id,
        "local_user",
        details,
    )
}

fn cross_system_source_for_audit_event(event_type: &str) -> Option<&'static str> {
    if event_type.starts_with("runtime.") {
        Some("runtime")
    } else if event_type.starts_with("knowledge.") || event_type.starts_with("query.") {
        Some("knowledge")
    } else if event_type.starts_with("agent.") {
        Some("agent")
    } else {
        None
    }
}

fn audit_event_correlation_id(
    event_type: &str,
    project_id: &str,
    resource_id: Option<&str>,
    details: &Value,
) -> String {
    if event_type.starts_with("query.") {
        details
            .get("query_execution_id")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .or(resource_id)
            .unwrap_or(project_id)
            .to_string()
    } else {
        project_id.to_string()
    }
}

pub fn record_event_as(
    state: &AppState,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    actor: &str,
    details: Value,
) -> impl std::future::Future<Output = Result<(), (StatusCode, Json<Value>)>> + Send + 'static {
    // Own every value captured by the returned future. This keeps audit writes
    // Send + 'static when invoked from spawned Agent/DAG workers.
    let pool = state.agent_db.clone();
    let project_id = project_id.to_owned();
    let event_type = event_type.to_owned();
    let resource_id = resource_id.map(str::to_owned);
    let actor = actor.trim().to_owned();

    async move {
        if actor.is_empty() || actor.len() > 128 {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Audit actor must contain 1..=128 bytes",
            ));
        }
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        append_audit_as(
            &mut tx,
            &project_id,
            &event_type,
            resource_id.as_deref(),
            &actor,
            details.clone(),
        )
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        if let Some(source) = cross_system_source_for_audit_event(&event_type) {
            let payload = if details.is_object() {
                details
            } else {
                json!({"details": details})
            };
            crate::cross_system_ledger::append_trusted_event_in_transaction(
                &mut *tx,
                &project_id,
                crate::cross_system_ledger::EventIngestRequest {
                    source: source.into(),
                    event_type: event_type.clone(),
                    external_event_id: Uuid::new_v4().to_string(),
                    correlation_id: Some(audit_event_correlation_id(
                        &event_type,
                        &project_id,
                        resource_id.as_deref(),
                        &payload,
                    )),
                    actor: Some(actor),
                    occurred_at_unix: None,
                    payload,
                    evidence_refs: Vec::new(),
                },
                now(),
            )
            .await
            .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        }
        tx.commit()
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        Ok(())
    }
}

pub async fn list_audit(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    require_permission(&state, &project_id, "workspace.read", "project").await?;
    let rows=sqlx::query("SELECT id,event_type,resource_id,actor,details_json,previous_hash,event_hash,created_at_unix FROM project_execution_audit WHERE project_id=? ORDER BY rowid DESC LIMIT 500")
        .bind(&project_id).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let events:Vec<Value>=rows.into_iter().map(|r|{let details:String=r.get("details_json");json!({
        "id":r.get::<String,_>("id"),"event_type":r.get::<String,_>("event_type"),
        "resource_id":r.get::<Option<String>,_>("resource_id"),"actor":r.get::<String,_>("actor"),
        "details":serde_json::from_str::<Value>(&details).unwrap_or(json!({})),
        "previous_hash":r.get::<Option<String>,_>("previous_hash"),"event_hash":r.get::<String,_>("event_hash"),
        "created_at_unix":r.get::<i64,_>("created_at_unix")
    })}).collect();
    Ok(Json(
        json!({"project_id":project_id,"events":events,"append_only":true,"hash_chain":"per-project SHA-256"}),
    ))
}

/// Enforces default-deny workspace write permission and appends its audit event
/// in the same transaction as one-time grant consumption.
pub fn require_permission(
    state: &AppState,
    project_id: &str,
    capability: &str,
    resource: &str,
) -> impl std::future::Future<Output = Result<(), (StatusCode, Json<Value>)>> + Send + 'static {
    let pool = state.agent_db.clone();
    let project_id = project_id.to_owned();
    let capability = capability.to_owned();
    let resource = resource.to_owned();
    async move { require_permission_with_pool(pool, project_id, capability, resource).await }
}

pub async fn require_permission_with_pool(
    pool: sqlx::SqlitePool,
    project_id: String,
    capability: String,
    resource: String,
) -> Result<(), (StatusCode, Json<Value>)> {
    let mut connection = pool
        .acquire()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut tx = (&mut *connection)
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let row=sqlx::query("SELECT id,resource_scope,one_time FROM project_permission_grants WHERE project_id=? AND capability=? AND revoked_at_unix IS NULL AND (expires_at_unix IS NULL OR expires_at_unix>?) AND (one_time=0 OR consumed_at_unix IS NULL) AND (resource_scope='project' OR resource_scope=? OR (length(?)>length(resource_scope) AND substr(?,1,length(resource_scope)+1)=resource_scope || '/')) ORDER BY created_at_unix DESC LIMIT 1")
        .bind(project_id.clone()).bind(capability.clone()).bind(now()).bind(resource.clone()).bind(resource.clone()).bind(resource.clone())
        .fetch_optional(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let Some(row) = row else {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!("Permission denied: {capability} grant required"),
        ));
    };
    let grant_id: String = row.get("id");
    let scope: String = row.get("resource_scope");
    let one_time: i64 = row.get("one_time");
    if !scope_matches(&scope, &resource) {
        return Err(err(
            StatusCode::FORBIDDEN,
            "Permission grant does not cover this resource",
        ));
    }
    let consumed_at = now();
    if one_time != 0 {
        let updated=sqlx::query("UPDATE project_permission_grants SET consumed_at_unix=? WHERE id=? AND consumed_at_unix IS NULL AND revoked_at_unix IS NULL")
            .bind(consumed_at).bind(grant_id.clone()).execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if updated.rows_affected() != 1 {
            return Err(err(
                StatusCode::CONFLICT,
                "One-time permission grant was already consumed",
            ));
        }
    }
    append_audit(
        &mut tx,
        &project_id,
        "permission.consumed",
        Some(&grant_id),
        json!({"capability":&capability,"resource":&resource,"one_time":one_time!=0,"consumed_at_unix":consumed_at}),
    )
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if one_time != 0 {
        crate::cross_system_ledger::append_trusted_event_in_transaction(
            &mut *tx,
            &project_id,
            crate::cross_system_ledger::EventIngestRequest {
                source: "policy".into(),
                event_type: "policy.permission.consumed".into(),
                external_event_id: format!("permission-grant:{grant_id}:consumed"),
                correlation_id: Some(grant_id.clone()),
                actor: Some("policy-engine".into()),
                occurred_at_unix: Some(consumed_at),
                payload: json!({
                    "grant_id": &grant_id,
                    "capability": &capability,
                    "resource": &resource,
                    "one_time": true,
                    "consumed_at_unix": consumed_at
                }),
                evidence_refs: vec![format!("permission-grant:{grant_id}")],
            },
            consumed_at,
        )
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    }
    tx.commit()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(())
}

#[cfg(test)]
mod control_auth_tests {
    use super::control_token_matches;

    #[test]
    fn control_token_requires_configured_length_and_exact_match() {
        let token = "crai-control-token-for-local-operator-2026";
        assert!(control_token_matches(token, token));
        assert!(!control_token_matches(
            token,
            "crai-control-token-for-local-operator-2025"
        ));
        assert!(!control_token_matches(token, "short"));
        assert!(!control_token_matches("short", "short"));
    }
}

#[cfg(test)]
mod cross_system_audit_mapping_tests {
    use super::cross_system_source_for_audit_event;

    #[test]
    fn maps_runtime_knowledge_and_agent_audit_events_to_ledger_sources() {
        assert_eq!(
            cross_system_source_for_audit_event("runtime.failover.activated"),
            Some("runtime")
        );
        assert_eq!(
            cross_system_source_for_audit_event("knowledge.retrieval.completed"),
            Some("knowledge")
        );
        assert_eq!(
            cross_system_source_for_audit_event("agent.execution.completed"),
            Some("agent")
        );
        assert_eq!(
            cross_system_source_for_audit_event("asset.job.created"),
            None
        );
        assert_eq!(
            cross_system_source_for_audit_event("query.evidence.contract_validated"),
            Some("knowledge")
        );
    }

    #[test]
    fn query_audit_events_share_the_query_execution_correlation_id() {
        use super::audit_event_correlation_id;
        use serde_json::json;

        assert_eq!(
            audit_event_correlation_id(
                "query.evidence.contract_validated",
                "project-1",
                Some("query-resource"),
                &json!({"query_execution_id":"query-123"})
            ),
            "query-123"
        );
        assert_eq!(
            audit_event_correlation_id(
                "query.execution.planned",
                "project-1",
                Some("query-123"),
                &json!({})
            ),
            "query-123"
        );
        assert_eq!(
            audit_event_correlation_id(
                "agent.execution.completed",
                "project-1",
                Some("run-123"),
                &json!({"query_execution_id":"query-123"})
            ),
            "project-1"
        );
    }
}

#[cfg(test)]
mod audit_order_tests {
    use super::{append_audit, append_audit_as, audit_event_hash_v2};
    use serde_json::json;
    use sqlx::Connection;

    #[tokio::test]
    async fn audit_chain_uses_insertion_order_when_wall_clock_moves_backwards() {
        let mut conn = sqlx::SqliteConnection::connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE project_execution_audit (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                resource_id TEXT,
                actor TEXT NOT NULL,
                details_json TEXT NOT NULL,
                previous_hash TEXT,
                event_hash TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL
            )",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        let project_id = "audit-clock-project";
        let details = "{}";
        let first_hash = audit_event_hash_v2(
            "first", project_id, "first", None, "test", None, 200, details,
        );
        sqlx::query(
            "INSERT INTO project_execution_audit
             (id,project_id,event_type,resource_id,actor,details_json,previous_hash,event_hash,created_at_unix)
             VALUES('first',?,'first',NULL,'test',?,NULL,?,200)"
        )
        .bind(project_id)
        .bind(details)
        .bind(&first_hash)
        .execute(&mut conn)
        .await
        .unwrap();

        // The second event is inserted later, but its wall-clock timestamp is earlier.
        let second_hash = audit_event_hash_v2(
            "second",
            project_id,
            "second",
            None,
            "test",
            Some(&first_hash),
            100,
            details,
        );
        sqlx::query(
            "INSERT INTO project_execution_audit
             (id,project_id,event_type,resource_id,actor,details_json,previous_hash,event_hash,created_at_unix)
             VALUES('second',?,'second',NULL,'test',?,?,?,100)"
        )
        .bind(project_id)
        .bind(details)
        .bind(&first_hash)
        .bind(&second_hash)
        .execute(&mut conn)
        .await
        .unwrap();

        append_audit(&mut conn, project_id, "third", None, json!({}))
            .await
            .expect("append must chain from the most recently inserted event");

        let (previous,): (Option<String>,) = sqlx::query_as(
            "SELECT previous_hash FROM project_execution_audit
             WHERE project_id=? ORDER BY rowid DESC LIMIT 1",
        )
        .bind(project_id)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(previous.as_deref(), Some(second_hash.as_str()));

        let rows = sqlx::query(
            "SELECT id,event_type,actor,details_json,previous_hash,event_hash,created_at_unix
             FROM project_execution_audit WHERE project_id=? ORDER BY rowid ASC",
        )
        .bind(project_id)
        .fetch_all(&mut conn)
        .await
        .unwrap();
        let mut expected_previous: Option<String> = None;
        for row in rows {
            use sqlx::Row;
            let id: String = row.get("id");
            let event_type: String = row.get("event_type");
            let actor: String = row.get("actor");
            let details_json: String = row.get("details_json");
            let previous_hash: Option<String> = row.get("previous_hash");
            let stored_hash: String = row.get("event_hash");
            let created_at: i64 = row.get("created_at_unix");
            assert_eq!(previous_hash, expected_previous);
            let computed = audit_event_hash_v2(
                &id,
                project_id,
                &event_type,
                None,
                &actor,
                expected_previous.as_deref(),
                created_at,
                &details_json,
            );
            assert_eq!(stored_hash, computed);
            expected_previous = Some(stored_hash);
        }
    }

    #[tokio::test]
    async fn audit_actor_is_persisted_and_bound_into_v2_hash() {
        let mut conn = sqlx::SqliteConnection::connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE project_execution_audit (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                resource_id TEXT,
                actor TEXT NOT NULL,
                details_json TEXT NOT NULL,
                previous_hash TEXT,
                event_hash TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL
            )",
        )
        .execute(&mut conn)
        .await
        .unwrap();

        append_audit_as(
            &mut conn,
            "actor-project",
            "runtime.failover.activated",
            Some("fallback-model"),
            "system:runtime-manager",
            json!({"transition":"activated"}),
        )
        .await
        .unwrap();

        let row = sqlx::query(
            "SELECT id,actor,event_type,resource_id,details_json,previous_hash,event_hash,created_at_unix
             FROM project_execution_audit WHERE project_id='actor-project'",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        use sqlx::Row;
        let id: String = row.get("id");
        let actor: String = row.get("actor");
        let event_type: String = row.get("event_type");
        let resource_id: Option<String> = row.get("resource_id");
        let details: String = row.get("details_json");
        let previous: Option<String> = row.get("previous_hash");
        let hash: String = row.get("event_hash");
        let created_at: i64 = row.get("created_at_unix");

        assert_eq!(actor, "system:runtime-manager");
        assert_eq!(
            hash,
            audit_event_hash_v2(
                &id,
                "actor-project",
                &event_type,
                resource_id.as_deref(),
                &actor,
                previous.as_deref(),
                created_at,
                &details,
            )
        );
    }
}

fn system_permission_audit_hash(
    id: &str,
    grant_id: &str,
    event_type: &str,
    actor: &str,
    previous_hash: Option<&str>,
    created_at_unix: i64,
    details_json: &str,
) -> String {
    let canonical = json!([
        1,
        id,
        grant_id,
        event_type,
        actor,
        previous_hash.unwrap_or(""),
        created_at_unix,
        details_json
    ])
    .to_string();
    hex::encode(Sha256::digest(canonical.as_bytes()))
}

async fn append_system_permission_audit(
    conn: &mut SqliteConnection,
    grant_id: &str,
    event_type: &str,
    actor: &str,
    details: Value,
    created_at_unix: i64,
) -> Result<(), sqlx::Error> {
    let grant_id = grant_id.to_owned();
    let event_type = event_type.to_owned();
    let actor = actor.to_owned();
    let previous_hash: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM system_permission_audit ORDER BY rowid DESC LIMIT 1",
    )
    .fetch_optional(&mut *conn)
    .await?;
    let id = Uuid::new_v4().to_string();
    let details_json = details.to_string();
    let event_hash = system_permission_audit_hash(
        &id,
        &grant_id,
        &event_type,
        &actor,
        previous_hash.as_deref(),
        created_at_unix,
        &details_json,
    );
    sqlx::query(
        "INSERT INTO system_permission_audit
         (id,grant_id,event_type,actor,details_json,previous_hash,event_hash,created_at_unix)
         VALUES(?,?,?,?,?,?,?,?)",
    )
    .bind(id)
    .bind(grant_id.clone())
    .bind(event_type.clone())
    .bind(actor.clone())
    .bind(details_json)
    .bind(previous_hash)
    .bind(event_hash)
    .bind(created_at_unix)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

// Global capability enforcement for shared Knowledge acquisition APIs. These
// grants are intentionally separate from project grants because acquisition
// records do not currently carry a project_id.
#[derive(Deserialize)]
pub struct CreateSystemGrant {
    pub capability: String,
    pub expires_in_seconds: Option<i64>,
}

pub fn require_system_permission(
    state: &AppState,
    capability: &str,
) -> impl std::future::Future<Output = Result<(), (StatusCode, Json<Value>)>> + Send + 'static {
    let pool = state.agent_db.clone();
    let capability = capability.to_owned();
    async move { require_system_permission_with_pool(pool, capability).await }
}

async fn require_system_permission_with_pool(
    pool: SqlitePool,
    capability: String,
) -> Result<(), (StatusCode, Json<Value>)> {
    if capability != "knowledge.acquire" {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Unsupported system capability",
        ));
    }
    let mut connection = pool
        .acquire()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *connection)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let result: Result<(), (StatusCode, Json<Value>)> = async {
        let grant_id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM system_permission_grants
             WHERE capability=? AND revoked_at_unix IS NULL AND expires_at_unix>?
             ORDER BY created_at_unix DESC LIMIT 1",
        )
        .bind(capability.clone())
        .bind(now())
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let Some(grant_id) = grant_id else {
            return Err(err(
                StatusCode::FORBIDDEN,
                "Permission denied: an active system knowledge.acquire grant is required",
            ));
        };

        let created_at = now();
        let previous_hash: Option<String> = sqlx::query_scalar(
            "SELECT event_hash FROM system_permission_audit ORDER BY rowid DESC LIMIT 1",
        )
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let audit_id = Uuid::new_v4().to_string();
        let details_json = json!({"capability":capability}).to_string();
        let audit_hash = system_permission_audit_hash(
            &audit_id,
            &grant_id,
            "used",
            "local_runtime",
            previous_hash.as_deref(),
            created_at,
            &details_json,
        );
        sqlx::query(
            "INSERT INTO system_permission_audit
             (id,grant_id,event_type,actor,details_json,previous_hash,event_hash,created_at_unix)
             VALUES(?,?,?,?,?,?,?,?)",
        )
        .bind(audit_id)
        .bind(grant_id)
        .bind("used".to_owned())
        .bind("local_runtime".to_owned())
        .bind(details_json)
        .bind(previous_hash)
        .bind(audit_hash)
        .bind(created_at)
        .execute(&mut *connection)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            if let Err(error) = sqlx::query("COMMIT").execute(&mut *connection).await {
                let _ = sqlx::query("ROLLBACK").execute(&mut *connection).await;
                Err(err(StatusCode::INTERNAL_SERVER_ERROR, error))
            } else {
                Ok(())
            }
        }
        Err(error) => {
            let _ = sqlx::query("ROLLBACK").execute(&mut *connection).await;
            Err(error)
        }
    }
}

pub async fn list_system_grants(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    let rows = sqlx::query(
        "SELECT id,capability,expires_at_unix,revoked_at_unix,created_at_unix
         FROM system_permission_grants ORDER BY created_at_unix DESC LIMIT 100",
    )
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let grants: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.get::<String,_>("id"),
                "capability": r.get::<String,_>("capability"),
                "expires_at_unix": r.get::<i64,_>("expires_at_unix"),
                "revoked_at_unix": r.get::<Option<i64>,_>("revoked_at_unix"),
                "created_at_unix": r.get::<i64,_>("created_at_unix")
            })
        })
        .collect();
    Ok(Json(json!({"grants":grants,"default_policy":"deny"})))
}

pub async fn list_system_permission_audit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    let rows = sqlx::query(
        "SELECT id,grant_id,event_type,actor,details_json,previous_hash,event_hash,created_at_unix
         FROM system_permission_audit ORDER BY rowid DESC LIMIT 500",
    )
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let events: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let details: String = r.get("details_json");
            json!({
                "id": r.get::<String,_>("id"),
                "grant_id": r.get::<String,_>("grant_id"),
                "event_type": r.get::<String,_>("event_type"),
                "actor": r.get::<String,_>("actor"),
                "details": serde_json::from_str::<Value>(&details).unwrap_or(json!({})),
                "previous_hash": r.get::<Option<String>,_>("previous_hash"),
                "event_hash": r.get::<String,_>("event_hash"),
                "created_at_unix": r.get::<i64,_>("created_at_unix")
            })
        })
        .collect();
    Ok(Json(json!({"events":events,"limit":500})))
}

pub async fn verify_system_permission_audit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    let rows = sqlx::query(
        "SELECT id,grant_id,event_type,actor,details_json,previous_hash,event_hash,created_at_unix
         FROM system_permission_audit ORDER BY rowid ASC",
    )
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut expected_previous: Option<String> = None;
    let mut invalid_event: Option<String> = None;
    for row in &rows {
        let id: String = row.get("id");
        let grant_id: String = row.get("grant_id");
        let event_type: String = row.get("event_type");
        let actor: String = row.get("actor");
        let details_json: String = row.get("details_json");
        let previous_hash: Option<String> = row.get("previous_hash");
        let event_hash: String = row.get("event_hash");
        let created_at_unix: i64 = row.get("created_at_unix");
        if previous_hash != expected_previous {
            invalid_event = Some(id);
            break;
        }
        let expected_hash = system_permission_audit_hash(
            &id,
            &grant_id,
            &event_type,
            &actor,
            expected_previous.as_deref(),
            created_at_unix,
            &details_json,
        );
        if event_hash != expected_hash {
            invalid_event = Some(id);
            break;
        }
        expected_previous = Some(event_hash);
    }
    Ok(Json(json!({
        "valid": invalid_event.is_none(),
        "checked_events": rows.len(),
        "first_invalid_event_id": invalid_event,
        "hash_chain": "SHA-256, event identity and actor bound",
        "append_only": true
    })))
}

pub async fn create_system_grant(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(request): Json<CreateSystemGrant>,
) -> ApiResult {
    require_control_auth(&headers)?;
    if request.capability != "knowledge.acquire" {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Only knowledge.acquire is supported for system grants",
        ));
    }
    let ttl = request.expires_in_seconds.unwrap_or(86_400);
    if !(60..=2_592_000).contains(&ttl) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "System grant expiry must be between 60 seconds and 30 days",
        ));
    }
    let created = now();
    let expires = created.saturating_add(ttl);
    let id = Uuid::new_v4().to_string();
    let mut tx = state
        .agent_db
        .begin()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    sqlx::query(
        "INSERT INTO system_permission_grants(id,capability,expires_at_unix,created_at_unix)
         VALUES(?,?,?,?)",
    )
    .bind(&id)
    .bind(&request.capability)
    .bind(expires)
    .bind(created)
    .execute(&mut *tx)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    append_system_permission_audit(
        &mut *tx,
        &id,
        "granted",
        "local_user",
        json!({"capability":request.capability,"expires_at_unix":expires}),
        created,
    )
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    tx.commit()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        json!({"grant_id":id,"capability":request.capability,"expires_at_unix":expires}),
    ))
}

pub async fn revoke_system_grant(
    State(state): State<Arc<AppState>>,
    Path(grant_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    let revoked = now();
    let mut tx = state
        .agent_db
        .begin()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let result = sqlx::query(
        "UPDATE system_permission_grants SET revoked_at_unix=?
         WHERE id=? AND revoked_at_unix IS NULL",
    )
    .bind(revoked)
    .bind(&grant_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if result.rows_affected() != 1 {
        return Err(err(
            StatusCode::NOT_FOUND,
            "Active system permission grant not found",
        ));
    }
    append_system_permission_audit(
        &mut *tx,
        &grant_id,
        "revoked",
        "local_user",
        json!({"revoked_at_unix":revoked}),
        revoked,
    )
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    tx.commit()
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(Json(
        json!({"grant_id":grant_id,"revoked":true,"revoked_at_unix":revoked}),
    ))
}

#[cfg(test)]
mod system_permission_audit_hash_tests {
    use super::system_permission_audit_hash;

    #[test]
    fn system_audit_hash_binds_identity_actor_and_predecessor() {
        let baseline = system_permission_audit_hash(
            "event-1",
            "grant-1",
            "used",
            "local_runtime",
            None,
            123,
            r#"{"capability":"knowledge.acquire"}"#,
        );
        assert_eq!(baseline.len(), 64);
        assert_ne!(
            baseline,
            system_permission_audit_hash(
                "event-2",
                "grant-1",
                "used",
                "local_runtime",
                None,
                123,
                r#"{"capability":"knowledge.acquire"}"#
            )
        );
        assert_ne!(
            baseline,
            system_permission_audit_hash(
                "event-1",
                "grant-1",
                "used",
                "local_user",
                None,
                123,
                r#"{"capability":"knowledge.acquire"}"#
            )
        );
        assert_ne!(
            baseline,
            system_permission_audit_hash(
                "event-1",
                "grant-1",
                "used",
                "local_runtime",
                Some("previous"),
                123,
                r#"{"capability":"knowledge.acquire"}"#
            )
        );
        assert_ne!(
            baseline,
            system_permission_audit_hash(
                "event-1",
                "grant-1",
                "used",
                "local_runtime",
                None,
                124,
                r#"{"capability":"knowledge.acquire"}"#
            )
        );
        assert_ne!(
            baseline,
            system_permission_audit_hash(
                "event-1",
                "grant-1",
                "used",
                "local_runtime",
                None,
                123,
                r#"{"capability":"workspace.write"}"#
            )
        );
    }
}
