use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection, SqlitePool};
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
    record_event_in_transaction_as_owned(
        conn,
        project_id,
        event_type,
        resource_id,
        "local_user".to_owned(),
        details,
    )
    .await
}

pub async fn record_event_in_transaction_as_owned(
    conn: &mut SqliteConnection,
    project_id: String,
    event_type: String,
    resource_id: Option<String>,
    actor: String,
    details: Value,
) -> Result<(), sqlx::Error> {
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
    let event_hash = audit_event_hash_v2(AuditEventHashInput {
        id: &id,
        project_id: &project_id,
        event_type: &event_type,
        resource_id: resource_id.as_deref(),
        actor: &actor,
        previous_hash: previous.as_deref(),
        created_at_unix: created_at,
        details_json: &details_json,
    });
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
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    details: Value,
) -> impl std::future::Future<Output = Result<(), sqlx::Error>> + Send + 'a {
    record_event_in_transaction_owned(
        conn,
        project_id.to_owned(),
        event_type.to_owned(),
        resource_id.map(str::to_owned),
        details,
    )
}

pub fn record_event_in_transaction_as<'a>(
    conn: &'a mut SqliteConnection,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    actor: &str,
    details: Value,
) -> impl std::future::Future<Output = Result<(), sqlx::Error>> + Send + 'a {
    record_event_in_transaction_as_owned(
        conn,
        project_id.to_owned(),
        event_type.to_owned(),
        resource_id.map(str::to_owned),
        actor.to_owned(),
        details,
    )
}
struct AuditEventHashInput<'a> {
    id: &'a str,
    project_id: &'a str,
    event_type: &'a str,
    resource_id: Option<&'a str>,
    actor: &'a str,
    previous_hash: Option<&'a str>,
    created_at_unix: i64,
    details_json: &'a str,
}

fn audit_event_hash_v2(input: AuditEventHashInput<'_>) -> String {
    let AuditEventHashInput {
        id,
        project_id,
        event_type,
        resource_id,
        actor,
        previous_hash,
        created_at_unix,
        details_json,
    } = input;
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

#[cfg(test)]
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

#[cfg(test)]
fn append_audit<'a>(
    conn: &'a mut SqliteConnection,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    details: Value,
) -> impl std::future::Future<Output = Result<(), sqlx::Error>> + Send + 'a {
    append_audit_owned(
        conn,
        project_id.to_owned(),
        event_type.to_owned(),
        resource_id.map(str::to_owned),
        "local_user".to_owned(),
        details,
    )
}

#[cfg(test)]
fn append_audit_as<'a>(
    conn: &'a mut SqliteConnection,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    actor: &str,
    details: Value,
) -> impl std::future::Future<Output = Result<(), sqlx::Error>> + Send + 'a {
    append_audit_owned(
        conn,
        project_id.to_owned(),
        event_type.to_owned(),
        resource_id.map(str::to_owned),
        actor.trim().to_owned(),
        details,
    )
}

#[cfg(test)]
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
    let event_hash = audit_event_hash_v2(AuditEventHashInput {
        id: &id,
        project_id: &project_id,
        event_type: &event_type,
        resource_id: resource_id.as_deref(),
        actor: &actor,
        previous_hash: previous.as_deref(),
        created_at_unix: created_at,
        details_json: &details_json,
    });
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
    use super::{audit_event_hash_v1, audit_event_hash_v2, AuditEventHashInput};

    #[test]
    fn v2_hash_binds_event_identity_actor_and_structured_fields() {
        let baseline = audit_event_hash_v2(AuditEventHashInput {
            id: "event-1",
            project_id: "project-1",
            event_type: "runtime.failover",
            resource_id: Some("model-a"),
            actor: "local_user",
            previous_hash: None,
            created_at_unix: 123,
            details_json: r#"{"status":"active"}"#,
        });
        assert_ne!(
            baseline,
            audit_event_hash_v2(AuditEventHashInput {
                id: "event-2",
                project_id: "project-1",
                event_type: "runtime.failover",
                resource_id: Some("model-a"),
                actor: "local_user",
                previous_hash: None,
                created_at_unix: 123,
                details_json: r#"{"status":"active"}"#,
            })
        );
        assert_ne!(
            baseline,
            audit_event_hash_v2(AuditEventHashInput {
                id: "event-1",
                project_id: "project-1",
                event_type: "runtime.failover",
                resource_id: Some("model-a"),
                actor: "agent",
                previous_hash: None,
                created_at_unix: 123,
                details_json: r#"{"status":"active"}"#,
            })
        );
        assert_ne!(
            baseline,
            audit_event_hash_v2(AuditEventHashInput {
                id: "event-1",
                project_id: "project-1",
                event_type: "runtime.failover",
                resource_id: Some("model-b"),
                actor: "local_user",
                previous_hash: None,
                created_at_unix: 123,
                details_json: r#"{"status":"active"}"#,
            })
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantCreateCommand {
    pub id: String,
    pub project_id: String,
    pub capability: String,
    pub resource_scope: String,
    pub expires_at_unix: i64,
    pub one_time: bool,
    pub created_at_unix: i64,
    pub code_execution_acknowledged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantRevokeCommand {
    pub project_id: String,
    pub grant_id: String,
    pub revoked_at_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionConsumeCommand {
    pub project_id: String,
    pub capability: String,
    pub resource: String,
}

pub async fn apply_grant_create_in_transaction(
    conn: &mut SqliteConnection,
    command: &GrantCreateCommand,
) -> Result<Value, String> {
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id=?")
        .bind(&command.project_id)
        .fetch_one(&mut *conn)
        .await
        .map_err(|error| format!("Grant project lookup failed: {error}"))?;
    if exists == 0 {
        return Err("PROJECT_NOT_FOUND: Project not found".into());
    }
    sqlx::query("INSERT INTO project_permission_grants(id,project_id,capability,resource_scope,expires_at_unix,one_time,created_at_unix) VALUES(?,?,?,?,?,?,?)")
        .bind(&command.id)
        .bind(&command.project_id)
        .bind(&command.capability)
        .bind(&command.resource_scope)
        .bind(command.expires_at_unix)
        .bind(if command.one_time { 1 } else { 0 })
        .bind(command.created_at_unix)
        .execute(&mut *conn)
        .await
        .map_err(|error| format!("Grant insert failed: {error}"))?;

    record_event_in_transaction_as(
        conn,
        &command.project_id,
        "permission.granted",
        Some(&command.id),
        "local_user",
        json!({
            "capability": command.capability,
            "resource_scope": command.resource_scope,
            "expires_at_unix": command.expires_at_unix,
            "one_time": command.one_time,
            "code_execution_acknowledged": command.code_execution_acknowledged
        }),
    )
    .await
    .map_err(|error| format!("Grant audit append failed: {error}"))?;

    crate::cross_system_ledger::append_trusted_event_in_transaction(
        conn,
        &command.project_id,
        crate::cross_system_ledger::EventIngestRequest {
            source: "policy".into(),
            event_type: "policy.permission.granted".into(),
            external_event_id: format!("permission-grant:{}:granted", command.id),
            correlation_id: Some(command.id.clone()),
            actor: Some("local_user".into()),
            occurred_at_unix: Some(command.created_at_unix),
            payload: json!({
                "grant_id": command.id,
                "capability": command.capability,
                "resource_scope": command.resource_scope,
                "expires_at_unix": command.expires_at_unix,
                "one_time": command.one_time,
                "code_execution_acknowledged": command.code_execution_acknowledged
            }),
            evidence_refs: vec![format!("permission-grant:{}", command.id)],
        },
        command.created_at_unix,
    )
    .await
    .map_err(|error| format!("Grant ledger append failed: {error}"))?;

    Ok(json!({ "grant_id": command.id }))
}

pub async fn apply_grant_revoke_in_transaction(
    conn: &mut SqliteConnection,
    command: &GrantRevokeCommand,
) -> Result<Value, String> {
    let result = sqlx::query("UPDATE project_permission_grants SET revoked_at_unix=? WHERE id=? AND project_id=? AND revoked_at_unix IS NULL")
        .bind(command.revoked_at_unix)
        .bind(&command.grant_id)
        .bind(&command.project_id)
        .execute(&mut *conn)
        .await
        .map_err(|error| format!("Grant revoke update failed: {error}"))?;
    if result.rows_affected() != 1 {
        return Err("GRANT_NOT_FOUND: Active permission grant not found".into());
    }

    record_event_in_transaction_as(
        conn,
        &command.project_id,
        "permission.revoked",
        Some(&command.grant_id),
        "local_user",
        json!({ "revoked_at_unix": command.revoked_at_unix }),
    )
    .await
    .map_err(|error| format!("Grant revoke audit append failed: {error}"))?;

    crate::cross_system_ledger::append_trusted_event_in_transaction(
        conn,
        &command.project_id,
        crate::cross_system_ledger::EventIngestRequest {
            source: "policy".into(),
            event_type: "policy.permission.revoked".into(),
            external_event_id: format!("permission-grant:{}:revoked", command.grant_id),
            correlation_id: Some(command.grant_id.clone()),
            actor: Some("local_user".into()),
            occurred_at_unix: Some(command.revoked_at_unix),
            payload: json!({
                "grant_id": command.grant_id,
                "revoked_at_unix": command.revoked_at_unix
            }),
            evidence_refs: vec![format!("permission-grant:{}", command.grant_id)],
        },
        command.revoked_at_unix,
    )
    .await
    .map_err(|error| format!("Grant revoke ledger append failed: {error}"))?;

    Ok(json!({ "grant_id": command.grant_id, "revoked": true }))
}

pub async fn apply_permission_consume_in_transaction(
    conn: &mut SqliteConnection,
    command: &PermissionConsumeCommand,
) -> Result<Value, String> {
    let consumed_at_unix = now();
    let row = sqlx::query("SELECT id,resource_scope,one_time FROM project_permission_grants WHERE project_id=? AND capability=? AND revoked_at_unix IS NULL AND (expires_at_unix IS NULL OR expires_at_unix>?) AND (one_time=0 OR consumed_at_unix IS NULL) AND (resource_scope='project' OR resource_scope=? OR (length(?)>length(resource_scope) AND substr(?,1,length(resource_scope)+1)=resource_scope || '/')) ORDER BY created_at_unix DESC LIMIT 1")
        .bind(&command.project_id)
        .bind(&command.capability)
        .bind(consumed_at_unix)
        .bind(&command.resource)
        .bind(&command.resource)
        .bind(&command.resource)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|error| format!("Permission grant lookup failed: {error}"))?;
    let Some(row) = row else {
        return Err(format!(
            "PERMISSION_DENIED: Permission denied: {} grant required",
            command.capability
        ));
    };
    let grant_id: String = row.get("id");
    let scope: String = row.get("resource_scope");
    let one_time: i64 = row.get("one_time");
    if !scope_matches(&scope, &command.resource) {
        return Err("PERMISSION_DENIED: Permission grant does not cover this resource".into());
    }
    if one_time != 0 {
        let updated = sqlx::query("UPDATE project_permission_grants SET consumed_at_unix=? WHERE id=? AND consumed_at_unix IS NULL AND revoked_at_unix IS NULL")
            .bind(consumed_at_unix)
            .bind(&grant_id)
            .execute(&mut *conn)
            .await
            .map_err(|error| format!("One-time permission consume failed: {error}"))?;
        if updated.rows_affected() != 1 {
            return Err("ONE_TIME_CONFLICT: One-time permission grant was already consumed".into());
        }
    }

    record_event_in_transaction_as(
        conn,
        &command.project_id,
        "permission.consumed",
        Some(&grant_id),
        "local_user",
        json!({
            "capability": command.capability,
            "resource": command.resource,
            "one_time": one_time != 0,
            "consumed_at_unix": consumed_at_unix
        }),
    )
    .await
    .map_err(|error| format!("Permission consume audit append failed: {error}"))?;

    if one_time != 0 {
        crate::cross_system_ledger::append_trusted_event_in_transaction(
            conn,
            &command.project_id,
            crate::cross_system_ledger::EventIngestRequest {
                source: "policy".into(),
                event_type: "policy.permission.consumed".into(),
                external_event_id: format!("permission-grant:{grant_id}:consumed"),
                correlation_id: Some(grant_id.clone()),
                actor: Some("policy-engine".into()),
                occurred_at_unix: Some(consumed_at_unix),
                payload: json!({
                    "grant_id": grant_id,
                    "capability": command.capability,
                    "resource": command.resource,
                    "one_time": true,
                    "consumed_at_unix": consumed_at_unix
                }),
                evidence_refs: vec![format!("permission-grant:{grant_id}")],
            },
            consumed_at_unix,
        )
        .await
        .map_err(|error| format!("Permission consume ledger append failed: {error}"))?;
    }

    Ok(json!({ "grant_id": grant_id, "consumed": one_time != 0 }))
}

fn control_writer_task(operation: &str) -> crate::task_protocol::TaskEnvelope {
    let created_at_unix_ms = now().saturating_mul(1000).max(1);
    let task_id = Uuid::new_v4().to_string();
    crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.agent_control".into(),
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

fn control_writer_api_error(error: String) -> (StatusCode, Json<Value>) {
    let mapped = [
        ("PROJECT_NOT_FOUND: ", StatusCode::NOT_FOUND),
        ("GRANT_NOT_FOUND: ", StatusCode::NOT_FOUND),
        ("PERMISSION_DENIED: ", StatusCode::FORBIDDEN),
        ("ONE_TIME_CONFLICT: ", StatusCode::CONFLICT),
        ("SYSTEM_GRANT_NOT_FOUND: ", StatusCode::NOT_FOUND),
        ("SYSTEM_PERMISSION_DENIED: ", StatusCode::FORBIDDEN),
        ("UNSUPPORTED_SYSTEM_CAPABILITY: ", StatusCode::BAD_REQUEST),
    ]
    .into_iter()
    .find_map(|(marker, status)| {
        error
            .find(marker)
            .map(|index| (status, error[index + marker.len()..].to_owned()))
    });
    match mapped {
        Some((status, message)) => err(status, message),
        None => err(StatusCode::INTERNAL_SERVER_ERROR, error),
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
    let grants: Vec<Value> = if let Some(pools) = state.postgres.as_ref() {
        let rows=sqlx::query(
            "SELECT id,capability,resource_scope,expires_at_unix,one_time,consumed_at_unix,revoked_at_unix,created_at_unix
             FROM agent.project_permission_grants WHERE project_id=$1 ORDER BY created_at_unix DESC LIMIT 200"
        ).bind(&project_id).fetch_all(&pools.agent).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        rows.into_iter().map(|r|{let capability:String=r.get("capability");json!({
            "id":r.get::<String,_>("id"),"capability":capability,"resource_scope":r.get::<String,_>("resource_scope"),
            "expires_at_unix":r.get::<Option<i64>,_>("expires_at_unix"),"one_time":r.get::<bool,_>("one_time"),
            "consumed_at_unix":r.get::<Option<i64>,_>("consumed_at_unix"),"revoked_at_unix":r.get::<Option<i64>,_>("revoked_at_unix"),
            "created_at_unix":r.get::<i64,_>("created_at_unix"),
            "warning":if capability=="process.execute"{Some(CODE_EXECUTION_WARNING)}else{None}
        })}).collect()
    } else {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL agent domain is required for permission grant reads",
        ));
    };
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
    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools
            .agent
            .begin()
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.projects WHERE id=$1)")
                .bind(&project_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        if !exists {
            return Err(err(StatusCode::NOT_FOUND, "Project not found"));
        }
        sqlx::query("INSERT INTO agent.project_permission_grants(id,project_id,capability,resource_scope,expires_at_unix,one_time,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7)")
            .bind(&id).bind(&project_id).bind(&p.capability).bind(scope).bind(expires)
            .bind(p.one_time.unwrap_or(false)).bind(created).execute(&mut *tx).await
            .map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        crate::postgres_integrity::append_project_audit(&mut *tx,&project_id,"permission.granted",Some(&id),"local_user",
            json!({"capability":p.capability,"resource_scope":scope,"expires_at_unix":expires,
                "one_time":p.one_time.unwrap_or(false),"code_execution_acknowledged":p.code_execution_acknowledged.unwrap_or(false)}),created)
            .await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        crate::postgres_integrity::append_cross_system_event(
            &mut *tx,
            &project_id,
            crate::cross_system_ledger::EventIngestRequest {
                source: "policy".into(),
                event_type: "policy.permission.granted".into(),
                external_event_id: format!("permission-grant:{id}:granted"),
                correlation_id: Some(id.clone()),
                actor: Some("local_user".into()),
                occurred_at_unix: Some(created),
                payload: json!({"grant_id":id,"capability":p.capability,"resource_scope":scope,
                    "expires_at_unix":expires,"one_time":p.one_time.unwrap_or(false),
                    "code_execution_acknowledged":p.code_execution_acknowledged.unwrap_or(false)}),
                evidence_refs: vec![format!("permission-grant:{id}")],
            },
            created,
        )
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        crate::postgres::pg_enqueue_domain_outbox(
            &mut tx,
            &Uuid::new_v4().to_string(),
            "agent",
            "project_permission_grant",
            &id,
            "agent.project_permission.granted",
            &json!({"grant_id":id,"project_id":project_id,"capability":p.capability,
                "resource_scope":scope,"expires_at_unix":expires,"one_time":p.one_time.unwrap_or(false)}),
            &format!("permission-grant:{id}:granted"),
            created,
        ).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        tx.commit()
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    } else {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL agent domain is required for permission grant creation",
        ));
    }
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
    let command = GrantRevokeCommand {
        project_id: project_id.clone(),
        grant_id: grant_id.clone(),
        revoked_at_unix: now(),
    };
    if let Some(pools) = state.postgres.as_ref() {
        let mut tx = pools
            .agent
            .begin()
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let changed=sqlx::query("UPDATE agent.project_permission_grants SET revoked_at_unix=$1 WHERE id=$2 AND project_id=$3 AND revoked_at_unix IS NULL")
            .bind(command.revoked_at_unix).bind(&grant_id).bind(&project_id).execute(&mut *tx).await
            .map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if changed.rows_affected() != 1 {
            return Err(err(
                StatusCode::NOT_FOUND,
                "Active permission grant not found",
            ));
        }
        crate::postgres_integrity::append_project_audit(
            &mut *tx,
            &project_id,
            "permission.revoked",
            Some(&grant_id),
            "local_user",
            json!({"revoked_at_unix":command.revoked_at_unix}),
            command.revoked_at_unix,
        )
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        crate::postgres_integrity::append_cross_system_event(
            &mut *tx,
            &project_id,
            crate::cross_system_ledger::EventIngestRequest {
                source: "policy".into(),
                event_type: "policy.permission.revoked".into(),
                external_event_id: format!("permission-grant:{grant_id}:revoked"),
                correlation_id: Some(grant_id.clone()),
                actor: Some("local_user".into()),
                occurred_at_unix: Some(command.revoked_at_unix),
                payload: json!({"grant_id":grant_id,"revoked_at_unix":command.revoked_at_unix}),
                evidence_refs: vec![format!("permission-grant:{grant_id}")],
            },
            command.revoked_at_unix,
        )
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        crate::postgres::pg_enqueue_domain_outbox(
            &mut tx,
            &Uuid::new_v4().to_string(),
            "agent",
            "project_permission_grant",
            &grant_id,
            "agent.project_permission.revoked",
            &json!({"grant_id":grant_id,"project_id":project_id,"revoked_at_unix":command.revoked_at_unix}),
            &format!("permission-grant:{grant_id}:revoked"),
            command.revoked_at_unix,
        ).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        tx.commit()
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    } else {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL agent domain is required for permission grant revocation",
        ));
    }
    Ok(Json(json!({"grant_id":grant_id,"revoked":true})))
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

#[cfg(test)]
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

#[cfg(test)]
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
    let postgres = state.postgres.as_ref().map(|p| p.runtime.clone());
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
        let Some(pool) = postgres else {
            return Err(err(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL runtime domain is required for project audit writes",
            ));
        };
        let mut tx = pool
            .begin()
            .await
            .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        crate::postgres_integrity::append_project_audit(
            &mut tx,
            &project_id,
            &event_type,
            resource_id.as_deref(),
            &actor,
            details,
            now(),
        )
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        tx.commit()
            .await
            .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        Ok(())
    }
}

/// Prepare the audit-chain insert for inclusion in a larger atomic Writer request.
/// The prior hash is revalidated by the INSERT itself so callers can safely combine
/// this statement with their domain mutation.
pub async fn audit_event_write_statement(
    pool: &SqlitePool,
    project_id: &str,
    event_type: &str,
    resource_id: Option<&str>,
    actor: &str,
    details: Value,
) -> Result<crate::sqlite_writer::WriteStatement, String> {
    let actor = actor.trim();
    if actor.is_empty() || actor.len() > 128 {
        return Err("Audit actor must contain 1..=128 bytes".into());
    }
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM project_execution_audit WHERE project_id=? ORDER BY rowid DESC LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    let created_at = now();
    let id = Uuid::new_v4().to_string();
    let details_json = details.to_string();
    let event_hash = audit_event_hash_v2(AuditEventHashInput {
        id: &id,
        project_id,
        event_type,
        resource_id,
        actor,
        previous_hash: previous.as_deref(),
        created_at_unix: created_at,
        details_json: &details_json,
    });
    Ok(crate::sqlite_writer::WriteStatement::new(
        "INSERT INTO project_execution_audit(id,project_id,event_type,resource_id,actor,details_json,previous_hash,event_hash,created_at_unix) SELECT ?,?,?,?,?,?,?,?,? WHERE COALESCE((SELECT event_hash FROM project_execution_audit WHERE project_id=? ORDER BY rowid DESC LIMIT 1),'')=?",
        vec![
            crate::sqlite_writer::SqliteValue::Text(id),
            crate::sqlite_writer::SqliteValue::Text(project_id.to_owned()),
            crate::sqlite_writer::SqliteValue::Text(event_type.to_owned()),
            resource_id.map(|value| crate::sqlite_writer::SqliteValue::Text(value.to_owned()))
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            crate::sqlite_writer::SqliteValue::Text(actor.to_owned()),
            crate::sqlite_writer::SqliteValue::Text(details_json),
            previous.clone().map(crate::sqlite_writer::SqliteValue::Text)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            crate::sqlite_writer::SqliteValue::Text(event_hash),
            crate::sqlite_writer::SqliteValue::Integer(created_at),
            crate::sqlite_writer::SqliteValue::Text(project_id.to_owned()),
            crate::sqlite_writer::SqliteValue::Text(previous.unwrap_or_default()),
        ],
    ).expect_rows_affected(1))
}

pub async fn list_audit(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    require_permission(&state, &project_id, "workspace.read", "project").await?;
    if let Some(pools) = state.postgres.as_ref() {
        let rows = sqlx::query(
            "SELECT id,event_type,resource_id,actor,details_json::text AS details_json,
                    previous_hash,event_hash,created_at_unix
             FROM runtime.project_execution_audit
             WHERE project_id=$1 ORDER BY ledger_sequence DESC LIMIT 500",
        )
        .bind(&project_id)
        .fetch_all(&pools.runtime)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let events: Vec<Value> = rows
            .into_iter()
            .map(|row| {
                let details: String = row.get("details_json");
                json!({
                    "id":row.get::<String,_>("id"),
                    "event_type":row.get::<String,_>("event_type"),
                    "resource_id":row.get::<Option<String>,_>("resource_id"),
                    "actor":row.get::<String,_>("actor"),
                    "details":serde_json::from_str::<Value>(&details).unwrap_or(json!({})),
                    "previous_hash":row.get::<Option<String>,_>("previous_hash"),
                    "event_hash":row.get::<String,_>("event_hash"),
                    "created_at_unix":row.get::<i64,_>("created_at_unix")
                })
            })
            .collect();
        return Ok(Json(json!({
            "project_id":project_id,"events":events,"append_only":true,
            "hash_chain":"per-project SHA-256","storage":"postgresql"
        })));
    }
    Err(err(
        StatusCode::SERVICE_UNAVAILABLE,
        "PostgreSQL runtime domain is required for audit reads",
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
    let postgres = state.postgres.as_ref().map(|p| p.agent.clone());
    let command = PermissionConsumeCommand {
        project_id: project_id.to_owned(),
        capability: capability.to_owned(),
        resource: resource.to_owned(),
    };
    async move {
        if let Some(pool) = postgres {
            let consumed_at = now();
            let mut tx = pool
                .begin()
                .await
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let row = sqlx::query(
                "SELECT id,resource_scope,one_time FROM agent.project_permission_grants
                 WHERE project_id=$1 AND capability=$2 AND revoked_at_unix IS NULL
                   AND (expires_at_unix IS NULL OR expires_at_unix>$3)
                   AND (NOT one_time OR consumed_at_unix IS NULL)
                 ORDER BY created_at_unix DESC,id FOR UPDATE",
            )
            .bind(&command.project_id)
            .bind(&command.capability)
            .bind(consumed_at)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let selected = row.into_iter().find(|r| {
                scope_matches(
                    r.get::<String, _>("resource_scope").as_str(),
                    &command.resource,
                )
            });
            let Some(row) = selected else {
                return Err(err(
                    StatusCode::FORBIDDEN,
                    format!("Permission denied: {} grant required", command.capability),
                ));
            };
            let grant_id: String = row.get("id");
            let scope: String = row.get("resource_scope");
            let one_time: bool = row.get("one_time");
            if !scope_matches(&scope, &command.resource) {
                return Err(err(
                    StatusCode::FORBIDDEN,
                    "Permission grant does not cover this resource",
                ));
            }
            if one_time {
                let updated=sqlx::query("UPDATE agent.project_permission_grants SET consumed_at_unix=$1 WHERE id=$2 AND consumed_at_unix IS NULL AND revoked_at_unix IS NULL")
                    .bind(consumed_at).bind(&grant_id).execute(&mut *tx).await
                    .map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                if updated.rows_affected() != 1 {
                    return Err(err(
                        StatusCode::CONFLICT,
                        "One-time permission grant was already consumed",
                    ));
                }
            }
            crate::postgres_integrity::append_project_audit(&mut *tx,&command.project_id,"permission.consumed",Some(&grant_id),"local_user",
                json!({"capability":command.capability,"resource":command.resource,"one_time":one_time,"consumed_at_unix":consumed_at}),consumed_at)
                .await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            if one_time {
                crate::postgres_integrity::append_cross_system_event(&mut *tx,&command.project_id,
                    crate::cross_system_ledger::EventIngestRequest {
                        source:"policy".into(),event_type:"policy.permission.consumed".into(),
                        external_event_id:format!("permission-grant:{grant_id}:consumed"),correlation_id:Some(grant_id.clone()),
                        actor:Some("policy-engine".into()),occurred_at_unix:Some(consumed_at),
                        payload:json!({"grant_id":grant_id,"capability":command.capability,
                            "resource":command.resource,"one_time":true,"consumed_at_unix":consumed_at}),
                        evidence_refs:vec![format!("permission-grant:{grant_id}")],
                    },consumed_at).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            }
            if one_time {
                crate::postgres::pg_enqueue_domain_outbox(
                    &mut tx,
                    &Uuid::new_v4().to_string(),
                    "agent",
                    "project_permission_grant",
                    &grant_id,
                    "agent.project_permission.consumed",
                    &json!({"grant_id":grant_id,"project_id":command.project_id,
                            "capability":command.capability,"resource":command.resource,
                            "consumed_at_unix":consumed_at}),
                    &format!("permission-grant:{grant_id}:consumed"),
                    consumed_at,
                )
                .await
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            }
            tx.commit()
                .await
                .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            return Ok(());
        }
        Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL agent domain is required for permission checks",
        ))
    }
}

#[cfg(test)]
mod control_writer_contract_tests {
    use super::{control_writer_api_error, control_writer_task};
    use axum::http::StatusCode;

    #[test]
    fn wrapped_writer_domain_errors_preserve_http_status_codes() {
        let (status, _) = control_writer_api_error(
            "SQLite Writer typed operation task-1 failed: PROJECT_NOT_FOUND: Project not found"
                .into(),
        );
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _) = control_writer_api_error(
            "SQLite Writer typed operation task-2 failed: PERMISSION_DENIED: Permission denied"
                .into(),
        );
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, _) = control_writer_api_error(
            "SQLite Writer typed operation task-3 failed: GRANT_NOT_FOUND: Active permission grant not found".into()
        );
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, _) = control_writer_api_error(
            "SQLite Writer typed operation task-4 failed: ONE_TIME_CONFLICT: Grant already consumed".into()
        );
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[test]
    fn agent_control_writer_tasks_use_the_shared_sqlite_writer_contract() {
        let task = control_writer_task("agent_control.permission.consume");
        assert!(task.validate().is_ok());
        assert_eq!(task.task_type, "sqlite_writer");
        assert_eq!(task.target_id, "sqlite_writer.agent");
        assert_eq!(task.operation, "agent_control.permission.consume");
        assert_eq!(task.status, crate::task_protocol::TaskStatus::Pending);
    }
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
    use super::{append_audit, append_audit_as, audit_event_hash_v2, AuditEventHashInput};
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
        let first_hash = audit_event_hash_v2(AuditEventHashInput {
            id: "first",
            project_id,
            event_type: "first",
            resource_id: None,
            actor: "test",
            previous_hash: None,
            created_at_unix: 200,
            details_json: details,
        });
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
        let second_hash = audit_event_hash_v2(AuditEventHashInput {
            id: "second",
            project_id,
            event_type: "second",
            resource_id: None,
            actor: "test",
            previous_hash: Some(&first_hash),
            created_at_unix: 100,
            details_json: details,
        });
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
            let computed = audit_event_hash_v2(AuditEventHashInput {
                id: &id,
                project_id,
                event_type: &event_type,
                resource_id: None,
                actor: &actor,
                previous_hash: expected_previous.as_deref(),
                created_at_unix: created_at,
                details_json: &details_json,
            });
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
            audit_event_hash_v2(AuditEventHashInput {
                id: &id,
                project_id: "actor-project",
                event_type: &event_type,
                resource_id: resource_id.as_deref(),
                actor: &actor,
                previous_hash: previous.as_deref(),
                created_at_unix: created_at,
                details_json: &details,
            })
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

async fn append_system_permission_audit_postgres(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant_id: &str,
    event_type: &str,
    actor: &str,
    details: Value,
    created_at_unix: i64,
) -> Result<(), String> {
    if grant_id.trim().is_empty()
        || actor.trim().is_empty()
        || actor.len() > 128
        || created_at_unix < 0
    {
        return Err("Invalid system permission audit identity or timestamp".into());
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('system-permission-audit', 0))")
        .execute(&mut **tx)
        .await
        .map_err(|error| format!("System permission audit lock failed: {error}"))?;
    let previous_hash: Option<String> = sqlx::query_scalar(
        "SELECT event_hash FROM agent.system_permission_audit ORDER BY ledger_sequence DESC LIMIT 1",
    )
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| format!("System permission audit head lookup failed: {error}"))?;
    let id = Uuid::new_v4().to_string();
    let details_canonical_json = details.to_string();
    let event_hash = system_permission_audit_hash(
        &id,
        grant_id,
        event_type,
        actor,
        previous_hash.as_deref(),
        created_at_unix,
        &details_canonical_json,
    );
    sqlx::query(
        "INSERT INTO agent.system_permission_audit
         (id,grant_id,event_type,actor,details_json,details_canonical_json,
          previous_hash,event_hash,created_at_unix)
         VALUES($1,$2,$3,$4,$5::jsonb,$6,$7,$8,$9)",
    )
    .bind(id)
    .bind(grant_id)
    .bind(event_type)
    .bind(actor)
    .bind(&details_canonical_json)
    .bind(&details_canonical_json)
    .bind(previous_hash)
    .bind(event_hash)
    .bind(created_at_unix)
    .execute(&mut **tx)
    .await
    .map_err(|error| format!("System permission audit append failed: {error}"))?;
    Ok(())
}

async fn enqueue_system_permission_outbox(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    grant_id: &str,
    event_type: &str,
    payload: Value,
    source_revision: i64,
) -> Result<(), sqlx::Error> {
    let event_id = Uuid::new_v4().to_string();
    crate::postgres::pg_enqueue_domain_outbox(
        tx,
        &event_id,
        "agent",
        "system_permission_grant",
        grant_id,
        event_type,
        &payload,
        &format!("system-permission:{event_id}"),
        source_revision,
    )
    .await?;
    Ok(())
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemGrantCreateCommand {
    pub id: String,
    pub capability: String,
    pub expires_at_unix: i64,
    pub created_at_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemGrantRevokeCommand {
    pub grant_id: String,
    pub revoked_at_unix: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemPermissionConsumeCommand {
    pub capability: String,
}

pub async fn apply_system_grant_create_in_transaction(
    conn: &mut SqliteConnection,
    command: &SystemGrantCreateCommand,
) -> Result<Value, String> {
    sqlx::query(
        "INSERT INTO system_permission_grants(id,capability,expires_at_unix,created_at_unix)
         VALUES(?,?,?,?)",
    )
    .bind(&command.id)
    .bind(&command.capability)
    .bind(command.expires_at_unix)
    .bind(command.created_at_unix)
    .execute(&mut *conn)
    .await
    .map_err(|error| format!("System grant insert failed: {error}"))?;
    append_system_permission_audit(
        conn,
        &command.id,
        "granted",
        "local_user",
        json!({
            "capability": command.capability,
            "expires_at_unix": command.expires_at_unix
        }),
        command.created_at_unix,
    )
    .await
    .map_err(|error| format!("System grant audit append failed: {error}"))?;
    Ok(json!({ "grant_id": command.id }))
}

pub async fn apply_system_grant_revoke_in_transaction(
    conn: &mut SqliteConnection,
    command: &SystemGrantRevokeCommand,
) -> Result<Value, String> {
    let result = sqlx::query(
        "UPDATE system_permission_grants SET revoked_at_unix=?
         WHERE id=? AND revoked_at_unix IS NULL",
    )
    .bind(command.revoked_at_unix)
    .bind(&command.grant_id)
    .execute(&mut *conn)
    .await
    .map_err(|error| format!("System grant revoke update failed: {error}"))?;
    if result.rows_affected() != 1 {
        return Err("SYSTEM_GRANT_NOT_FOUND: Active system permission grant not found".into());
    }
    append_system_permission_audit(
        conn,
        &command.grant_id,
        "revoked",
        "local_user",
        json!({ "revoked_at_unix": command.revoked_at_unix }),
        command.revoked_at_unix,
    )
    .await
    .map_err(|error| format!("System grant revoke audit append failed: {error}"))?;
    Ok(json!({ "grant_id": command.grant_id, "revoked": true }))
}

pub async fn apply_system_permission_consume_in_transaction(
    conn: &mut SqliteConnection,
    command: &SystemPermissionConsumeCommand,
) -> Result<Value, String> {
    if command.capability != "knowledge.acquire" {
        return Err("UNSUPPORTED_SYSTEM_CAPABILITY: Unsupported system capability".into());
    }
    let used_at_unix = now();
    let grant_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM system_permission_grants
         WHERE capability=? AND revoked_at_unix IS NULL AND expires_at_unix>?
         ORDER BY created_at_unix DESC LIMIT 1",
    )
    .bind(&command.capability)
    .bind(used_at_unix)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|error| format!("System grant lookup failed: {error}"))?;
    let Some(grant_id) = grant_id else {
        return Err("SYSTEM_PERMISSION_DENIED: Permission denied: an active system knowledge.acquire grant is required".into());
    };
    append_system_permission_audit(
        conn,
        &grant_id,
        "used",
        "local_runtime",
        json!({ "capability": command.capability }),
        used_at_unix,
    )
    .await
    .map_err(|error| format!("System permission audit append failed: {error}"))?;
    Ok(json!({ "grant_id": grant_id, "used": true }))
}

#[derive(Deserialize)]
pub struct CreateSystemGrant {
    pub capability: String,
    pub expires_in_seconds: Option<i64>,
}

pub fn require_system_permission(
    state: &AppState,
    capability: &str,
) -> impl std::future::Future<Output = Result<(), (StatusCode, Json<Value>)>> + Send + 'static {
    let postgres = state.postgres.as_ref().map(|p| p.agent.clone());
    let capability = capability.to_owned();
    async move {
        if capability != "knowledge.acquire" {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Unsupported system capability",
            ));
        }
        let Some(pool) = postgres else {
            return Err(err(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL agent domain is required for system permission checks",
            ));
        };
        let used_at_unix = now();
        let mut tx = pool
            .begin()
            .await
            .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let grant_id: Option<String> = sqlx::query_scalar(
            "SELECT id FROM agent.system_permission_grants
             WHERE capability=$1 AND revoked_at_unix IS NULL AND expires_at_unix>$2
             ORDER BY created_at_unix DESC,id
             LIMIT 1 FOR UPDATE",
        )
        .bind(&capability)
        .bind(used_at_unix)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let Some(grant_id) = grant_id else {
            return Err(err(
                StatusCode::FORBIDDEN,
                "Permission denied: an active system knowledge.acquire grant is required",
            ));
        };
        append_system_permission_audit_postgres(
            &mut tx,
            &grant_id,
            "used",
            "local_runtime",
            json!({"capability":capability,"used_at_unix":used_at_unix}),
            used_at_unix,
        )
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        enqueue_system_permission_outbox(
            &mut tx,
            &grant_id,
            "system.permission.used",
            json!({"grant_id":grant_id,"capability":capability,"used_at_unix":used_at_unix}),
            used_at_unix,
        )
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        tx.commit()
            .await
            .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        Ok(())
    }
}

pub async fn list_system_grants(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    let Some(pools) = state.postgres.as_ref() else {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL agent domain is required for system permission grant reads",
        ));
    };
    let rows = sqlx::query(
        "SELECT id,capability,expires_at_unix,revoked_at_unix,created_at_unix
         FROM agent.system_permission_grants
         ORDER BY created_at_unix DESC,id DESC LIMIT 100",
    )
    .fetch_all(&pools.agent)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let grants: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String,_>("id"),
                "capability": row.get::<String,_>("capability"),
                "expires_at_unix": row.get::<i64,_>("expires_at_unix"),
                "revoked_at_unix": row.get::<Option<i64>,_>("revoked_at_unix"),
                "created_at_unix": row.get::<i64,_>("created_at_unix")
            })
        })
        .collect();
    Ok(Json(
        json!({"grants":grants,"default_policy":"deny","storage":"postgresql"}),
    ))
}

pub async fn list_system_permission_audit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult {
    require_control_auth(&headers)?;
    let Some(pools) = state.postgres.as_ref() else {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL agent domain is required for system permission audit reads",
        ));
    };
    let rows = sqlx::query(
        "SELECT id,grant_id,event_type,actor,details_json::text AS details_json,
                previous_hash,event_hash,created_at_unix
         FROM agent.system_permission_audit
         ORDER BY ledger_sequence DESC LIMIT 500",
    )
    .fetch_all(&pools.agent)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let events: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let details: String = row.get("details_json");
            json!({
                "id": row.get::<String,_>("id"),
                "grant_id": row.get::<String,_>("grant_id"),
                "event_type": row.get::<String,_>("event_type"),
                "actor": row.get::<String,_>("actor"),
                "details": serde_json::from_str::<Value>(&details).unwrap_or(json!({})),
                "previous_hash": row.get::<Option<String>,_>("previous_hash"),
                "event_hash": row.get::<String,_>("event_hash"),
                "created_at_unix": row.get::<i64,_>("created_at_unix")
            })
        })
        .collect();
    Ok(Json(
        json!({"events":events,"limit":500,"storage":"postgresql"}),
    ))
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
    let Some(pools) = state.postgres.as_ref() else {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL agent domain is required for system permission grant creation",
        ));
    };
    let created = now();
    let expires = created.saturating_add(ttl);
    let id = Uuid::new_v4().to_string();
    let mut tx = pools
        .agent
        .begin()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    sqlx::query(
        "INSERT INTO agent.system_permission_grants
         (id,capability,expires_at_unix,created_at_unix)
         VALUES($1,$2,$3,$4)",
    )
    .bind(&id)
    .bind(&request.capability)
    .bind(expires)
    .bind(created)
    .execute(&mut *tx)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    append_system_permission_audit_postgres(
        &mut tx,
        &id,
        "granted",
        "local_user",
        json!({"capability":request.capability,"expires_at_unix":expires}),
        created,
    )
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    enqueue_system_permission_outbox(
        &mut tx,
        &id,
        "system.permission.granted",
        json!({"grant_id":id,"capability":request.capability,"expires_at_unix":expires}),
        created,
    )
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    tx.commit()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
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
    let Some(pools) = state.postgres.as_ref() else {
        return Err(err(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL agent domain is required for system permission grant revocation",
        ));
    };
    let revoked = now();
    let mut tx = pools
        .agent
        .begin()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let changed = sqlx::query(
        "UPDATE agent.system_permission_grants
         SET revoked_at_unix=$1
         WHERE id=$2 AND revoked_at_unix IS NULL",
    )
    .bind(revoked)
    .bind(&grant_id)
    .execute(&mut *tx)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if changed.rows_affected() != 1 {
        return Err(err(
            StatusCode::NOT_FOUND,
            "Active system permission grant not found",
        ));
    }
    append_system_permission_audit_postgres(
        &mut tx,
        &grant_id,
        "revoked",
        "local_user",
        json!({"revoked_at_unix":revoked}),
        revoked,
    )
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    enqueue_system_permission_outbox(
        &mut tx,
        &grant_id,
        "system.permission.revoked",
        json!({"grant_id":grant_id,"revoked_at_unix":revoked}),
        revoked,
    )
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    tx.commit()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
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
