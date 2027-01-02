use axum::{
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
#[cfg(test)]
use sqlx::Connection;
use sqlx::{PgPool, Row, SqliteConnection, SqlitePool};
use std::{
    collections::HashMap,
    env,
    ffi::OsString,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

use crate::{agent_control, AppState};

const COMMAND_DISPLAY: &str = "cargo check --locked --message-format=json";
static COMMAND_ARGS: &[&str] = &["check", "--locked", "--message-format=json"];
const CARGO_TEST_DISPLAY: &str = "cargo test --locked --all-targets --no-fail-fast";
static CARGO_TEST_ARGS: &[&str] = &["test", "--locked", "--all-targets", "--no-fail-fast"];
const CHECK_TIMEOUT: Duration = Duration::from_secs(120);
const TEST_TIMEOUT: Duration = Duration::from_secs(300);
const STDOUT_LIMIT: usize = 1024 * 1024;
const STDERR_LIMIT: usize = 256 * 1024;
const CODE_EXECUTION_WARNING: &str =
    "코드 실행 허용: cargo check/test는 서버 계정 권한으로 build.rs, proc-macro, Cargo 설정 및 프로젝트 테스트 코드를 실행할 수 있습니다.";

type ApiError = (StatusCode, Json<Value>);
type ApiResult = Result<Json<Value>, ApiError>;

static CHECK_SEMAPHORE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static PROJECT_LIFECYCLE_SEMAPHORES: OnceLock<Mutex<HashMap<String, Arc<Semaphore>>>> =
    OnceLock::new();

fn check_semaphore() -> Arc<Semaphore> {
    CHECK_SEMAPHORE
        .get_or_init(|| Arc::new(Semaphore::new(1)))
        .clone()
}

fn project_lifecycle_semaphore(project_id: &str) -> Arc<Semaphore> {
    let semaphores = PROJECT_LIFECYCLE_SEMAPHORES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = semaphores
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if map.len() >= 512 {
        map.retain(|_, semaphore| {
            Arc::strong_count(semaphore) > 1 || semaphore.available_permits() == 0
        });
    }
    map.entry(project_id.to_string())
        .or_insert_with(|| Arc::new(Semaphore::new(1)))
        .clone()
}

pub(crate) fn try_acquire_project_lifecycle_permit(
    project_id: &str,
) -> Result<OwnedSemaphorePermit, ()> {
    project_lifecycle_semaphore(project_id)
        .try_acquire_owned()
        .map_err(|_| ())
}

fn api_error(status: StatusCode, message: impl ToString) -> ApiError {
    (status, Json(json!({ "error": message.to_string() })))
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or(0)
}

async fn ensure_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS compiler_checks (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            command TEXT NOT NULL,
            status TEXT NOT NULL,
            exit_code INTEGER,
            timed_out INTEGER NOT NULL,
            output_limited INTEGER NOT NULL,
            stdout TEXT NOT NULL,
            stderr TEXT NOT NULL,
            diagnostics_json TEXT NOT NULL,
            malformed_json_lines INTEGER NOT NULL,
            error_code TEXT,
            started_at_unix INTEGER NOT NULL,
            finished_at_unix INTEGER NOT NULL,
            duration_ms INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_compiler_checks_project_created
            ON compiler_checks(project_id, started_at_unix DESC);
        "#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct CreateCheckRequest {
    pub command: Option<String>,
}

fn integration_test_target(command: &str) -> Option<&str> {
    let parts = command.split_ascii_whitespace().collect::<Vec<_>>();
    if parts.len() != 6
        || parts[0] != "cargo"
        || parts[1] != "test"
        || parts[2] != "--locked"
        || parts[3] != "--test"
        || parts[5] != "--no-fail-fast"
    {
        return None;
    }
    let target = parts[4];
    let valid = !target.is_empty()
        && target.len() <= 64
        && target.as_bytes()[0].is_ascii_alphanumeric()
        && target
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    valid.then_some(target)
}

fn requested_command_spec(command: Option<&str>) -> Option<(String, Vec<String>, bool)> {
    let value = command.unwrap_or(COMMAND_DISPLAY);
    if value == COMMAND_DISPLAY {
        return Some((
            COMMAND_DISPLAY.to_string(),
            COMMAND_ARGS
                .iter()
                .map(|part| (*part).to_string())
                .collect(),
            false,
        ));
    }
    if value == CARGO_TEST_DISPLAY {
        return Some((
            CARGO_TEST_DISPLAY.to_string(),
            CARGO_TEST_ARGS
                .iter()
                .map(|part| (*part).to_string())
                .collect(),
            true,
        ));
    }
    integration_test_target(value).map(|target| {
        (
            value.to_string(),
            ["test", "--locked", "--test", target, "--no-fail-fast"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            true,
        )
    })
}

#[cfg(test)]
fn requested_command_is_allowed(command: Option<&str>) -> bool {
    requested_command_spec(command).is_some()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GrantCandidate {
    id: String,
    resource_scope: String,
    expires_at_unix: Option<i64>,
    created_at_unix: i64,
    one_time: bool,
    consumed_at_unix: Option<i64>,
    revoked_at_unix: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GrantFailure {
    Missing,
    Expired,
    Revoked,
    Consumed,
    OutOfScope,
    InvalidPolicy,
}

impl GrantFailure {
    fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "permission_missing",
            Self::Expired => "permission_expired",
            Self::Revoked => "permission_revoked",
            Self::Consumed => "permission_consumed",
            Self::OutOfScope => "permission_out_of_scope",
            Self::InvalidPolicy => "permission_policy_invalid",
        }
    }
}

fn evaluate_grants(grants: &[GrantCandidate], now: i64) -> Result<&GrantCandidate, GrantFailure> {
    for grant in grants {
        if grant.revoked_at_unix.is_some()
            || grant.expires_at_unix.is_some_and(|expires| expires <= now)
            || (grant.one_time && grant.consumed_at_unix.is_some())
            || grant.resource_scope != "project"
            || !grant.one_time
            || grant
                .expires_at_unix
                .is_none_or(|expires| expires.saturating_sub(grant.created_at_unix) > 3600)
        {
            continue;
        }
        return Ok(grant);
    }

    let Some(latest) = grants.first() else {
        return Err(GrantFailure::Missing);
    };
    if latest.revoked_at_unix.is_some() {
        return Err(GrantFailure::Revoked);
    }
    if latest.expires_at_unix.is_some_and(|expires| expires <= now) {
        return Err(GrantFailure::Expired);
    }
    if latest.one_time && latest.consumed_at_unix.is_some() {
        return Err(GrantFailure::Consumed);
    }
    if latest.resource_scope != "project" {
        return Err(GrantFailure::OutOfScope);
    }
    if !latest.one_time
        || latest
            .expires_at_unix
            .is_none_or(|expires| expires.saturating_sub(latest.created_at_unix) > 3600)
    {
        return Err(GrantFailure::InvalidPolicy);
    }
    Err(GrantFailure::Missing)
}

async fn append_audit_in_transaction(
    tx: &mut SqliteConnection,
    project_id: String,
    event_type: String,
    resource_id: Option<String>,
    details: Value,
) -> Result<(), sqlx::Error> {
    agent_control::record_event_in_transaction_as(
        tx,
        &project_id,
        &event_type,
        resource_id.as_deref(),
        "system:compiler-check",
        details,
    )
    .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AppendCompilerCheckAuditCommand {
    pub project_id: String,
    pub event_type: String,
    pub resource_id: Option<String>,
    pub details: Value,
}

pub(crate) async fn append_compiler_check_audit_in_writer_transaction(
    connection: &mut SqliteConnection,
    command: AppendCompilerCheckAuditCommand,
) -> Result<Value, String> {
    append_audit_in_transaction(
        connection,
        command.project_id,
        command.event_type,
        command.resource_id,
        command.details,
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(json!({"persisted":true}))
}

async fn append_compiler_check_audit_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    project_id: String,
    event_type: String,
    resource_id: Option<String>,
    details: Value,
) -> Result<(), String> {
    let command = AppendCompilerCheckAuditCommand {
        project_id,
        event_type,
        resource_id,
        details,
    };
    let task = crate::workspace::workspace_writer_task("compiler.check.audit.append");
    let ticket = writer
        .submit_append_compiler_check_audit_task(&task, command)
        .await?;
    ticket
        .wait()
        .await
        .map_err(|error| format!("Persist Compiler Check audit: {error}"))?;
    Ok(())
}

#[cfg(test)]
async fn append_audit(
    pool: SqlitePool,
    project_id: String,
    event_type: String,
    resource_id: Option<String>,
    details: Value,
) -> Result<(), sqlx::Error> {
    let mut tx_connection = pool.acquire().await?;
    let mut tx = (*tx_connection).begin().await?;
    append_audit_in_transaction(&mut tx, project_id, event_type, resource_id, details).await?;
    tx.commit().await
}

async fn reject_with_audit(
    state: &AppState,
    project_id: &str,
    reason: &str,
    status: StatusCode,
    message: &str,
    details: Value,
) -> ApiError {
    let audit_details =
        json!({"reason":reason,"message":message,"details":details,"command":COMMAND_DISPLAY});
    if std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }) {
        let Some(pool) = state.postgres.as_ref().map(|p| &p.agent) else {
            return api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Compiler Check repository is unavailable",
            );
        };
        let mut tx = match pool.begin().await {
            Ok(tx) => tx,
            Err(_) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Could not begin PostgreSQL audit transaction",
                )
            }
        };
        if crate::postgres_integrity::append_project_audit(
            &mut tx,
            project_id,
            "compiler_check.rejected",
            None,
            "system:compiler-check",
            audit_details,
            now_unix(),
        )
        .await
        .is_err()
        {
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Compiler check was rejected, but its audit record could not be persisted",
            );
        }
        return match tx.commit().await {
            Ok(()) => api_error(status, message),
            Err(_) => api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Compiler check was rejected, but its audit record could not be committed",
            ),
        };
    }
    match append_compiler_check_audit_queued(
        &state.agent_writer,
        project_id.to_owned(),
        "compiler_check.rejected".to_owned(),
        None,
        audit_details,
    )
    .await
    {
        Ok(()) => api_error(status, message),
        Err(_) => api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Compiler check was rejected, but its audit record could not be persisted",
        ),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AuthorizeCompilerCheckStartCommand {
    pub project_id: String,
    pub check_id: String,
    pub command_display: String,
}

pub(crate) async fn authorize_compiler_check_start_in_writer_transaction(
    connection: &mut SqliteConnection,
    command: AuthorizeCompilerCheckStartCommand,
) -> Result<Value, String> {
    let project_id = command.project_id;
    let check_id = command.check_id;
    let command_display = command.command_display;

    let project = sqlx::query("SELECT root_path FROM projects WHERE id = ?")
        .bind(project_id.clone())
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| format!("Could not read project: {error}"))?;

    let Some(project) = project else {
        append_audit_in_transaction(
            &mut *connection,
            project_id.clone(),
            "compiler_check.denied".to_owned(),
            Some(check_id.clone()),
            json!({ "reason": "project_not_found", "command": command_display }),
        )
        .await
        .map_err(|error| format!("Could not audit denied compiler check: {error}"))?;
        return Ok(
            json!({"authorized":false,"status":StatusCode::NOT_FOUND.as_u16(),"message":"Project not found"}),
        );
    };

    let root_path: Option<String> = project.get("root_path");
    let Some(root_path) = root_path else {
        append_audit_in_transaction(
            &mut *connection,
            project_id.clone(),
            "compiler_check.denied".to_owned(),
            Some(check_id.clone()),
            json!({ "reason": "project_root_missing", "command": command_display }),
        )
        .await
        .map_err(|error| format!("Could not audit denied compiler check: {error}"))?;
        return Ok(
            json!({"authorized":false,"status":StatusCode::CONFLICT.as_u16(),"message":"Project directory is not connected"}),
        );
    };

    let canonical_root = match tokio::fs::canonicalize(&root_path).await {
        Ok(path) => path,
        Err(_) => {
            append_audit_in_transaction(
                &mut *connection,
                project_id.clone(),
                "compiler_check.denied".to_owned(),
                Some(check_id.clone()),
                json!({ "reason": "project_root_unavailable", "command": command_display }),
            )
            .await
            .map_err(|error| format!("Could not audit denied compiler check: {error}"))?;
            return Ok(
                json!({"authorized":false,"status":StatusCode::CONFLICT.as_u16(),"message":"Connected project directory is unavailable"}),
            );
        }
    };
    let root_metadata = tokio::fs::metadata(&canonical_root).await;
    if !root_metadata.is_ok_and(|metadata| metadata.is_dir()) {
        append_audit_in_transaction(
            &mut *connection,
            project_id.clone(),
            "compiler_check.denied".to_owned(),
            Some(check_id.clone()),
            json!({ "reason": "project_root_not_directory", "command": command_display }),
        )
        .await
        .map_err(|error| format!("Could not audit denied compiler check: {error}"))?;
        return Ok(
            json!({"authorized":false,"status":StatusCode::CONFLICT.as_u16(),"message":"Connected project root is not a directory"}),
        );
    }

    let rows = sqlx::query(
        "SELECT id, resource_scope, expires_at_unix, created_at_unix, one_time, consumed_at_unix, revoked_at_unix
         FROM project_permission_grants
         WHERE project_id = ? AND capability = 'process.execute'
         ORDER BY created_at_unix DESC, rowid DESC",
    )
    .bind(project_id.clone())
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| format!("Could not read execution grants: {error}"))?;

    let grants: Vec<GrantCandidate> = rows
        .into_iter()
        .map(|row| GrantCandidate {
            id: row.get("id"),
            resource_scope: row.get("resource_scope"),
            expires_at_unix: row.get("expires_at_unix"),
            created_at_unix: row.get("created_at_unix"),
            one_time: row.get::<i64, _>("one_time") != 0,
            consumed_at_unix: row.get("consumed_at_unix"),
            revoked_at_unix: row.get("revoked_at_unix"),
        })
        .collect();

    let grant = match evaluate_grants(&grants, now_unix()) {
        Ok(grant) => grant.clone(),
        Err(reason) => {
            append_audit_in_transaction(
                &mut *connection,
                project_id.clone(),
                "compiler_check.denied".to_owned(),
                Some(check_id.clone()),
                json!({
                    "reason": reason.as_str(),
                    "required_capability": "process.execute",
                    "required_scope": "project",
                    "command": command_display
                }),
            )
            .await
            .map_err(|error| format!("Could not audit denied compiler check: {error}"))?;
            return Ok(json!({
                "authorized":false,
                "status":StatusCode::FORBIDDEN.as_u16(),
                "message":format!("Compiler check denied: {}", reason.as_str())
            }));
        }
    };

    if grant.one_time {
        let updated = sqlx::query(
            "UPDATE project_permission_grants
             SET consumed_at_unix = ?
             WHERE id = ? AND project_id = ? AND consumed_at_unix IS NULL
               AND revoked_at_unix IS NULL
               AND (expires_at_unix IS NULL OR expires_at_unix > ?)",
        )
        .bind(now_unix())
        .bind(&grant.id)
        .bind(project_id.clone())
        .bind(now_unix())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Could not consume execution grant: {error}"))?;

        if updated.rows_affected() != 1 {
            append_audit_in_transaction(
                &mut *connection,
                project_id.clone(),
                "compiler_check.denied".to_owned(),
                Some(check_id.clone()),
                json!({ "reason": "permission_changed_during_authorization", "command": command_display }),
            )
            .await
            .map_err(|error| format!("Could not audit denied compiler check: {error}"))?;
            return Ok(json!({
                "authorized":false,
                "status":StatusCode::FORBIDDEN.as_u16(),
                "message":"Compiler check denied: execution grant is no longer valid"
            }));
        }
    }

    append_audit_in_transaction(
        &mut *connection,
        project_id.clone(),
        if command_display == CARGO_TEST_DISPLAY {
            "cargo_test.started".to_owned()
        } else {
            "compiler_check.started".to_owned()
        },
        Some(check_id.clone()),
        json!({
            "command": command_display,
            "working_directory": canonical_root.to_string_lossy(),
            "grant_id": grant.id,
            "warning": CODE_EXECUTION_WARNING
        }),
    )
    .await
    .map_err(|error| {
        format!("Could not persist execution audit; command was not started: {error}")
    })?;

    Ok(json!({"authorized":true,"canonical_root":canonical_root.to_string_lossy()}))
}

async fn authorize_and_record_start_postgres(
    pool: &PgPool,
    project_id: String,
    check_id: String,
    command_display: String,
) -> Result<PathBuf, ApiError> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let project = sqlx::query("SELECT root_path FROM agent.projects WHERE id=$1 FOR SHARE")
        .bind(&project_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let Some(project) = project else {
        crate::postgres_integrity::append_project_audit(
            &mut tx,
            &project_id,
            "compiler_check.denied",
            Some(&check_id),
            "system:compiler-check",
            json!({"reason":"project_not_found","command":command_display}),
            now_unix(),
        )
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        tx.commit()
            .await
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    };
    let root_path: Option<String> = project.get("root_path");
    let Some(root_path) = root_path else {
        crate::postgres_integrity::append_project_audit(
            &mut tx,
            &project_id,
            "compiler_check.denied",
            Some(&check_id),
            "system:compiler-check",
            json!({"reason":"project_root_missing","command":command_display}),
            now_unix(),
        )
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        tx.commit()
            .await
            .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        return Err(api_error(
            StatusCode::CONFLICT,
            "Project directory is not connected",
        ));
    };
    let canonical_root = tokio::fs::canonicalize(&root_path).await.map_err(|_| {
        api_error(
            StatusCode::CONFLICT,
            "Connected project directory is unavailable",
        )
    })?;
    if !tokio::fs::metadata(&canonical_root)
        .await
        .is_ok_and(|m| m.is_dir())
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Connected project root is not a directory",
        ));
    }
    let rows=sqlx::query("SELECT id,resource_scope,expires_at_unix,created_at_unix,one_time,consumed_at_unix,revoked_at_unix FROM agent.project_permission_grants WHERE project_id=$1 AND capability='process.execute' ORDER BY created_at_unix DESC,id DESC FOR UPDATE")
        .bind(&project_id).fetch_all(&mut *tx).await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let grants: Vec<GrantCandidate> = rows
        .into_iter()
        .map(|r| GrantCandidate {
            id: r.get("id"),
            resource_scope: r.get("resource_scope"),
            expires_at_unix: r.get("expires_at_unix"),
            created_at_unix: r.get("created_at_unix"),
            one_time: r.get("one_time"),
            consumed_at_unix: r.get("consumed_at_unix"),
            revoked_at_unix: r.get("revoked_at_unix"),
        })
        .collect();
    let grant = match evaluate_grants(&grants, now_unix()) {
        Ok(g) => g.clone(),
        Err(reason) => {
            crate::postgres_integrity::append_project_audit(&mut tx,&project_id,"compiler_check.denied",Some(&check_id),"system:compiler-check",
                json!({"reason":reason.as_str(),"required_capability":"process.execute","required_scope":"project","command":command_display}),now_unix())
                .await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            tx.commit()
                .await
                .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            return Err(api_error(
                StatusCode::FORBIDDEN,
                format!("Compiler check denied: {}", reason.as_str()),
            ));
        }
    };
    if grant.one_time {
        let consumed=sqlx::query("UPDATE agent.project_permission_grants SET consumed_at_unix=$1 WHERE id=$2 AND project_id=$3 AND consumed_at_unix IS NULL AND revoked_at_unix IS NULL AND expires_at_unix>$1")
            .bind(now_unix()).bind(&grant.id).bind(&project_id).execute(&mut *tx).await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if consumed.rows_affected() != 1 {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "Compiler check denied: execution grant is no longer valid",
            ));
        }
    }
    crate::postgres_integrity::append_project_audit(&mut tx,&project_id,
        if command_display==CARGO_TEST_DISPLAY{"cargo_test.started"}else{"compiler_check.started"},
        Some(&check_id),"system:compiler-check",
        json!({"command":command_display,"working_directory":canonical_root.to_string_lossy(),"grant_id":grant.id,"warning":CODE_EXECUTION_WARNING}),now_unix())
        .await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    tx.commit()
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    Ok(canonical_root)
}

async fn persist_compiler_check_result_postgres(
    pool: &PgPool,
    command: PersistCompilerCheckResultCommand,
) -> Result<usize, String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let diagnostics = serde_json::from_str::<Value>(&command.diagnostics_json).unwrap_or(json!([]));
    sqlx::query("INSERT INTO agent.compiler_checks(id,project_id,command,status,exit_code,timed_out,output_limited,stdout,stderr,diagnostics_json,malformed_json_lines,error_code,started_at_unix,finished_at_unix,duration_ms) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)")
        .bind(&command.check_id).bind(&command.project_id).bind(&command.command_display).bind(&command.status)
        .bind(command.exit_code.map(i64::from)).bind(command.timed_out).bind(command.output_limited)
        .bind(&command.stdout).bind(&command.stderr).bind(&diagnostics).bind(command.malformed_json_lines)
        .bind(&command.error_code).bind(command.started_at_unix).bind(command.finished_at_unix).bind(command.duration_ms)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let links=sqlx::query("SELECT id,task_id,test_kind FROM agent.acceptance_test_links WHERE project_id=$1 AND test_ref=$2 AND (($3=TRUE AND test_kind IN ('cargo_test','integration_test')) OR ($3=FALSE AND test_kind='compiler_check')) ORDER BY task_id,criterion_id,id FOR UPDATE")
        .bind(&command.project_id).bind(&command.command_display).bind(command.is_test)
        .fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
    let mut attached = 0usize;
    for link in links {
        let link_id: String = link.get("id");
        let task_id: String = link.get("task_id");
        let test_kind: String = link.get("test_kind");
        let latest_patch_at:Option<i64>=sqlx::query_scalar("SELECT MAX(EXTRACT(EPOCH FROM updated_at)::bigint) FROM agent.project_patch_batches WHERE project_id=$1 AND task_id=$2 AND status='applied'")
            .bind(&command.project_id).bind(&task_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
        let fresh = latest_patch_at.is_none_or(|patched| command.started_at_unix > patched);
        let succeeded = command.status == "succeeded"
            && command.exit_code == Some(0)
            && !command.timed_out
            && !command.output_limited;
        let evidence_status = if !fresh {
            "stale"
        } else if succeeded {
            "passed"
        } else {
            "failed"
        };
        let evidence = json!({"check_id":command.check_id,"execution_kind":test_kind,"command":command.command_display,
            "status":command.status,"exit_code":command.exit_code,"timed_out":command.timed_out,"output_limited":command.output_limited,
            "started_at_unix":command.started_at_unix,"finished_at_unix":command.finished_at_unix,
            "latest_applied_patch_at_unix":latest_patch_at,"fresh_after_latest_patch":fresh,"automatic_attachment":true});
        let updated=sqlx::query("UPDATE agent.acceptance_test_links SET status=$1,compiler_check_id=$2,evidence_json=$3,updated_at_unix=$4 WHERE id=$5 AND project_id=$6 AND task_id=$7 AND test_kind=$8 AND test_ref=$9")
            .bind(evidence_status).bind(&command.check_id).bind(&evidence).bind(command.finished_at_unix)
            .bind(&link_id).bind(&command.project_id).bind(&task_id).bind(&test_kind).bind(&command.command_display)
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if updated.rows_affected() == 1 {
            attached += 1;
            crate::postgres_integrity::append_project_audit(&mut tx,&command.project_id,"acceptance.evidence_auto_attached",Some(&link_id),"system:compiler-check",
                json!({"task_id":task_id,"check_id":command.check_id,"status":evidence_status,"fresh_after_latest_patch":fresh,"automatic":true}),command.finished_at_unix)
                .await.map_err(|e|e.to_string())?;
        }
    }
    crate::postgres_integrity::append_project_audit(&mut tx,&command.project_id,
        if command.command_display.contains(" --test "){"integration_test.completed"}else if command.is_test{"cargo_test.completed"}else{"compiler_check.completed"},
        Some(&command.check_id),"system:compiler-check",
        json!({"command":command.command_display,"status":command.status,"exit_code":command.exit_code,"timed_out":command.timed_out,
            "output_limited":command.output_limited,"malformed_json_lines":command.malformed_json_lines,"duration_ms":command.duration_ms,
            "error_code":command.error_code,"acceptance_evidence_auto_attached":attached}),command.finished_at_unix)
        .await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(attached)
}

async fn authorize_and_record_start(
    state: Arc<AppState>,
    project_id: String,
    check_id: String,
    command_display: String,
) -> Result<PathBuf, ApiError> {
    let command = AuthorizeCompilerCheckStartCommand {
        project_id,
        check_id,
        command_display,
    };
    let task = crate::workspace::workspace_writer_task("compiler.check.authorize_start");
    let ticket = state
        .agent_writer
        .submit_authorize_compiler_check_start_task(&task, command)
        .await
        .map_err(|error| api_error(StatusCode::SERVICE_UNAVAILABLE, error))?;
    let result = ticket
        .wait()
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let payload: Value = serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if payload.get("authorized").and_then(Value::as_bool) != Some(true) {
        let status = payload
            .get("status")
            .and_then(Value::as_u64)
            .and_then(|value| StatusCode::from_u16(value as u16).ok())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let message = payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Compiler check authorization failed");
        return Err(api_error(status, message));
    }
    let root = payload
        .get("canonical_root")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Compiler check authorization omitted project root",
            )
        })?;
    Ok(PathBuf::from(root))
}

#[derive(Debug, Clone, Serialize)]
struct Diagnostic {
    level: String,
    message: String,
    file: Option<String>,
    line: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
struct ParsedDiagnostics {
    diagnostics: Vec<Diagnostic>,
    malformed_json_lines: usize,
}

fn parse_cargo_json_lines(stdout: &str) -> ParsedDiagnostics {
    let mut diagnostics = Vec::new();
    let mut malformed_json_lines = 0;

    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        let value: Value = match serde_json::from_str(line) {
            Ok(value) => value,
            Err(_) => {
                malformed_json_lines += 1;
                continue;
            }
        };

        if value.get("reason").and_then(Value::as_str) != Some("compiler-message") {
            continue;
        }
        let Some(message) = value.get("message") else {
            continue;
        };
        let Some(level) = message.get("level").and_then(Value::as_str) else {
            continue;
        };
        let Some(text) = message.get("message").and_then(Value::as_str) else {
            continue;
        };

        let primary_span = message
            .get("spans")
            .and_then(Value::as_array)
            .and_then(|spans| {
                spans
                    .iter()
                    .find(|span| span.get("is_primary").and_then(Value::as_bool) == Some(true))
                    .or_else(|| spans.first())
            });

        let file = primary_span
            .and_then(|span| span.get("file_name"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let line = primary_span
            .and_then(|span| span.get("line_start"))
            .and_then(Value::as_u64);

        diagnostics.push(Diagnostic {
            level: level.to_string(),
            message: text.to_string(),
            file,
            line,
        });
    }

    ParsedDiagnostics {
        diagnostics,
        malformed_json_lines,
    }
}

#[derive(Debug)]
struct ExecutionOutput {
    status: String,
    exit_code: Option<i32>,
    timed_out: bool,
    output_limited: bool,
    stdout: String,
    stderr: String,
    error_code: Option<String>,
}

const ALLOWED_ENVIRONMENT_KEYS: [&str; 17] = [
    "PATH",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "SYSTEMROOT",
    "WINDIR",
    "TEMP",
    "TMP",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "CommonProgramW6432",
];

#[cfg(test)]
fn is_allowed_environment_key(key: &str) -> bool {
    ALLOWED_ENVIRONMENT_KEYS.contains(&key)
        || matches!(key, "CARGO_TERM_COLOR" | "CARGO_TERM_PROGRESS_WHEN")
}

fn sanitized_environment() -> Vec<(OsString, OsString)> {
    ALLOWED_ENVIRONMENT_KEYS
        .iter()
        .filter_map(|key| env::var_os(key).map(|value| (OsString::from(key), value)))
        .collect()
}

fn build_cargo_command(project_root: &Path, command_args: &[String]) -> Command {
    let mut command = Command::new("cargo");
    command
        .args(command_args)
        .current_dir(project_root)
        .env_clear()
        .envs(sanitized_environment())
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TERM_PROGRESS_WHEN", "never")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    command
}

fn read_capped<R: Read>(
    mut reader: R,
    limit: usize,
    exceeded: Arc<AtomicBool>,
) -> io::Result<Vec<u8>> {
    let mut captured = Vec::with_capacity(limit.min(16 * 1024));
    let mut buffer = [0_u8; 8192];

    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }

        let remaining = limit.saturating_sub(captured.len());
        let keep = remaining.min(read);
        captured.extend_from_slice(&buffer[..keep]);
        if keep < read {
            exceeded.store(true, Ordering::Release);
        }
    }

    Ok(captured)
}

#[cfg(windows)]
mod windows_job {
    use std::{
        ffi::c_void,
        io,
        os::windows::{io::AsRawHandle, process::CommandExt},
        process::{Child, Command, Stdio},
    };

    type Handle = *mut c_void;
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION: u32 = 15;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x00002000;
    const JOB_OBJECT_LIMIT_JOB_MEMORY: u32 = 0x00000200;
    const JOB_OBJECT_LIMIT_ACTIVE_PROCESS: u32 = 0x00000008;
    const JOB_OBJECT_CPU_RATE_CONTROL_ENABLE: u32 = 0x00000001;
    const JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP: u32 = 0x00000004;

    #[repr(C)]
    struct CpuRateControlInformation {
        control_flags: u32,
        cpu_rate: u32,
    }

    fn configured_memory_limit_bytes() -> io::Result<Option<usize>> {
        let Ok(raw) = std::env::var("CRAI_TOOLCHAIN_MEMORY_LIMIT_MIB") else {
            return Ok(None);
        };
        let mib = raw.parse::<usize>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_TOOLCHAIN_MEMORY_LIMIT_MIB must be a positive integer",
            )
        })?;
        if mib == 0 {
            return Ok(None);
        }
        mib.checked_mul(1024 * 1024).map(Some).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_TOOLCHAIN_MEMORY_LIMIT_MIB overflows addressable memory",
            )
        })
    }

    fn configured_active_process_limit() -> io::Result<Option<u32>> {
        let Ok(raw) = std::env::var("CRAI_TOOLCHAIN_MAX_PROCESSES") else {
            return Ok(Some(64));
        };
        parse_active_process_limit(&raw).map(Some)
    }

    pub(super) fn parse_active_process_limit(raw: &str) -> io::Result<u32> {
        let count = raw.parse::<u32>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_TOOLCHAIN_MAX_PROCESSES must be an integer from 1 to 4096",
            )
        })?;
        if !(1..=4096).contains(&count) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_TOOLCHAIN_MAX_PROCESSES must be an integer from 1 to 4096",
            ));
        }
        Ok(count)
    }

    fn configured_cpu_rate() -> io::Result<Option<u32>> {
        let Ok(raw) = std::env::var("CRAI_TOOLCHAIN_CPU_LIMIT_PERCENT") else {
            return Ok(None);
        };
        let percent = raw.parse::<u32>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_TOOLCHAIN_CPU_LIMIT_PERCENT must be an integer from 1 to 100",
            )
        })?;
        if !(1..=100).contains(&percent) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "CRAI_TOOLCHAIN_CPU_LIMIT_PERCENT must be an integer from 1 to 100",
            ));
        }
        Ok(Some(percent * 100))
    }

    #[repr(C)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    struct IoCounters {
        read_operation_count: u64,
        write_operation_count: u64,
        other_operation_count: u64,
        read_transfer_count: u64,
        write_transfer_count: u64,
        other_transfer_count: u64,
    }
    #[repr(C)]
    struct ExtendedLimitInformation {
        basic_limit_information: BasicLimitInformation,
        io_info: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> Handle;
        fn SetInformationJobObject(
            job: Handle,
            class: u32,
            info: *const c_void,
            length: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: Handle, process: Handle) -> i32;
        fn TerminateJobObject(job: Handle, exit_code: u32) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtResumeProcess(process: Handle) -> i32;
    }

    pub fn create_suspended(command: &mut Command) {
        const CREATE_SUSPENDED: u32 = 0x00000004;
        command.creation_flags(CREATE_SUSPENDED);
    }

    pub fn resume_process(child: &Child) -> io::Result<()> {
        let status = unsafe { NtResumeProcess(child.as_raw_handle() as Handle) };
        if status == 0 {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "NtResumeProcess failed with NTSTATUS 0x{:08x}",
                status as u32
            )))
        }
    }

    pub struct JobGuard {
        handle: Handle,
        assigned: bool,
    }

    impl JobGuard {
        pub fn attach(child: &Child) -> io::Result<Self> {
            let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut guard = Self {
                handle,
                assigned: false,
            };
            let memory_limit = configured_memory_limit_bytes()?;
            let cpu_rate = configured_cpu_rate()?;
            let active_process_limit = configured_active_process_limit()?;
            let mut limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let mut job_memory_limit = 0usize;
            if let Some(bytes) = memory_limit {
                limit_flags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
                job_memory_limit = bytes;
            }
            let active_process_limit_value = active_process_limit.unwrap_or(0);
            if active_process_limit.is_some() {
                limit_flags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            }
            let mut limits = ExtendedLimitInformation {
                basic_limit_information: BasicLimitInformation {
                    per_process_user_time_limit: 0,
                    per_job_user_time_limit: 0,
                    limit_flags,
                    minimum_working_set_size: 0,
                    maximum_working_set_size: 0,
                    active_process_limit: active_process_limit_value,
                    affinity: 0,
                    priority_class: 0,
                    scheduling_class: 0,
                },
                io_info: IoCounters {
                    read_operation_count: 0,
                    write_operation_count: 0,
                    other_operation_count: 0,
                    read_transfer_count: 0,
                    write_transfer_count: 0,
                    other_transfer_count: 0,
                },
                process_memory_limit: 0,
                job_memory_limit,
                peak_process_memory_used: 0,
                peak_job_memory_used: 0,
            };
            let configured = unsafe {
                SetInformationJobObject(
                    handle,
                    JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
                    &mut limits as *mut _ as *const c_void,
                    std::mem::size_of::<ExtendedLimitInformation>() as u32,
                )
            };
            if configured == 0 {
                return Err(io::Error::last_os_error());
            }
            if let Some(cpu_rate) = cpu_rate {
                let mut cpu_limits = CpuRateControlInformation {
                    control_flags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                        | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                    cpu_rate,
                };
                let cpu_configured = unsafe {
                    SetInformationJobObject(
                        handle,
                        JOB_OBJECT_CPU_RATE_CONTROL_INFORMATION,
                        &mut cpu_limits as *mut _ as *const c_void,
                        std::mem::size_of::<CpuRateControlInformation>() as u32,
                    )
                };
                if cpu_configured == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let assigned =
                unsafe { AssignProcessToJobObject(handle, child.as_raw_handle() as Handle) };
            if assigned == 0 {
                return Err(io::Error::last_os_error());
            }
            guard.assigned = true;
            resume_process(child)?;
            Ok(guard)
        }

        pub fn terminate(&self) {
            if self.assigned {
                unsafe {
                    let _ = TerminateJobObject(self.handle, 1);
                }
            }
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            if !self.handle.is_null() {
                unsafe {
                    let _ = CloseHandle(self.handle);
                }
            }
        }
    }

    pub fn fallback_kill_tree(child: &Child) {
        let pid = child.id().to_string();
        let _ = Command::new("taskkill.exe")
            .args(["/PID", &pid, "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(windows))]
mod windows_job {
    use std::{
        io,
        process::{Child, Command, Stdio},
    };

    pub struct JobGuard;

    impl JobGuard {
        pub fn attach(_child: &Child) -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Job Objects are unavailable on this platform",
            ))
        }

        pub fn terminate(&self) {}
    }

    // Unix workers are not created suspended. This compatibility hook keeps
    // the shared attach path platform-neutral without changing process state.
    pub fn resume_process(_child: &Child) -> io::Result<()> {
        Ok(())
    }

    pub fn fallback_kill_tree(child: &Child) {
        #[cfg(unix)]
        {
            let process_group = format!("-{}", child.id());
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", process_group.as_str()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

type ProcessTreeGuard = windows_job::JobGuard;

fn attach_process_tree(child: &Child) -> Option<ProcessTreeGuard> {
    windows_job::JobGuard::attach(child)
        .map_err(|_| {
            // On Windows the child was created suspended. Keep it suspended:
            // run_bounded_command must terminate it and fail closed if Job Object
            // assignment/configuration cannot be established.
            #[cfg(not(windows))]
            let _ = windows_job::resume_process(child);
        })
        .ok()
}

fn terminate_process_tree(child: &mut Child, guard: Option<&ProcessTreeGuard>) {
    if let Some(job) = guard {
        job.terminate();
    } else {
        windows_job::fallback_kill_tree(child);
    }
    let _ = child.kill();
}

fn run_bounded_command(
    mut command: Command,
    timeout: Duration,
    stdout_limit: usize,
    stderr_limit: usize,
) -> io::Result<ExecutionOutput> {
    #[cfg(windows)]
    windows_job::create_suspended(&mut command);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Keep build scripts and proc-macro descendants in one killable group.
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    // Windows Job Objects keep Cargo build scripts and proc-macro descendants
    // attached to the check. Closing/terminating the job kills the whole tree.
    let process_tree = attach_process_tree(&child);
    #[cfg(windows)]
    if process_tree.is_none() {
        // CREATE_SUSPENDED prevents execution before Job Object assignment.
        // Never resume outside process-tree containment, even when optional
        // CPU/memory quotas are unset: descendants must not outlive the check.
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other(
            "Windows Job Object containment could not be established; refusing to execute Toolchain work",
        ));
    }

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("stdout pipe was not created"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("stderr pipe was not created"))?;

    let output_exceeded = Arc::new(AtomicBool::new(false));
    let stdout_flag = output_exceeded.clone();
    let stderr_flag = output_exceeded.clone();

    let stdout_reader = thread::spawn(move || read_capped(stdout, stdout_limit, stdout_flag));
    let stderr_reader = thread::spawn(move || read_capped(stderr, stderr_limit, stderr_flag));

    let started = Instant::now();
    let mut timed_out = false;
    let mut output_limited = false;

    let status: ExitStatus = loop {
        if output_exceeded.load(Ordering::Acquire) {
            output_limited = true;
            terminate_process_tree(&mut child, process_tree.as_ref());
            break child.wait()?;
        }

        if started.elapsed() >= timeout {
            timed_out = true;
            terminate_process_tree(&mut child, process_tree.as_ref());
            break child.wait()?;
        }

        match child.try_wait() {
            Ok(Some(status)) => {
                // Cargo may exit while a build script or proc-macro child still
                // holds inherited stdout/stderr pipes open. The process-group
                // leader is gone, but its descendants can keep reader joins
                // blocked forever. Reap the whole isolated group before joining.
                terminate_process_tree(&mut child, process_tree.as_ref());
                break status;
            }
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(error) => {
                terminate_process_tree(&mut child, process_tree.as_ref());
                let _ = child.wait();
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(error);
            }
        }
    };

    let stdout = stdout_reader
        .join()
        .map_err(|_| io::Error::other("stdout reader thread panicked"))??;
    let stderr = stderr_reader
        .join()
        .map_err(|_| io::Error::other("stderr reader thread panicked"))??;
    output_limited |= output_exceeded.load(Ordering::Acquire);

    let exit_code = status.code();
    let status_name = if timed_out {
        "timed_out"
    } else if output_limited {
        "output_limited"
    } else if status.success() {
        "succeeded"
    } else {
        "failed"
    };

    Ok(ExecutionOutput {
        status: status_name.to_string(),
        exit_code,
        timed_out,
        output_limited,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        error_code: None,
    })
}

struct AcceptanceEvidenceAttachment<'a> {
    project_id: String,
    check_id: String,
    command_display: String,
    is_test: bool,
    output: &'a ExecutionOutput,
    started_at_unix: i64,
    finished_at_unix: i64,
}

async fn auto_attach_acceptance_evidence(
    tx: &mut SqliteConnection,
    attachment: AcceptanceEvidenceAttachment<'_>,
) -> Result<usize, sqlx::Error> {
    let AcceptanceEvidenceAttachment {
        project_id,
        check_id,
        command_display,
        is_test,
        output,
        started_at_unix,
        finished_at_unix,
    } = attachment;
    let rows = sqlx::query(
        "SELECT id,task_id,test_kind FROM acceptance_test_links
         WHERE project_id=? AND test_ref=?
           AND ((?=1 AND test_kind IN ('cargo_test','integration_test'))
             OR (?=0 AND test_kind='compiler_check'))
         ORDER BY task_id,criterion_id,id",
    )
    .bind(project_id.clone())
    .bind(command_display.clone())
    .bind(if is_test { 1_i64 } else { 0_i64 })
    .fetch_all(&mut *tx)
    .await?;
    let mut attached = 0usize;
    for row in rows {
        let link_id: String = row.get("id");
        let task_id: String = row.get("task_id");
        let test_kind: String = row.get("test_kind");
        let latest_patch_at: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(CAST(strftime('%s',updated_at) AS INTEGER))
             FROM project_patch_batches
             WHERE project_id=? AND task_id=? AND status='applied'",
        )
        .bind(project_id.clone())
        .bind(&task_id)
        .fetch_one(&mut *tx)
        .await?;
        let fresh = latest_patch_at.is_none_or(|patched_at| started_at_unix > patched_at);
        let succeeded = output.status == "succeeded"
            && output.exit_code == Some(0)
            && !output.timed_out
            && !output.output_limited;
        let evidence_status = if !fresh {
            "stale"
        } else if succeeded {
            "passed"
        } else {
            "failed"
        };
        let evidence = json!({
            "check_id":check_id,"execution_kind":test_kind.clone(),"command":command_display,
            "status":output.status,"exit_code":output.exit_code,
            "timed_out":output.timed_out,"output_limited":output.output_limited,
            "started_at_unix":started_at_unix,"finished_at_unix":finished_at_unix,
            "latest_applied_patch_at_unix":latest_patch_at,"fresh_after_latest_patch":fresh,
            "automatic_attachment":true
        });
        let updated = sqlx::query(
            "UPDATE acceptance_test_links
             SET status=?,compiler_check_id=?,evidence_json=?,updated_at_unix=?
             WHERE id=? AND project_id=? AND task_id=? AND test_kind=? AND test_ref=?",
        )
        .bind(evidence_status)
        .bind(check_id.clone())
        .bind(evidence.to_string())
        .bind(finished_at_unix)
        .bind(&link_id)
        .bind(project_id.clone())
        .bind(&task_id)
        .bind(&test_kind)
        .bind(command_display.clone())
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 1 {
            attached += 1;
            crate::engineering_intelligence::record_internal_engineering_event_in_transaction(
                tx,
                crate::engineering_intelligence::InternalEngineeringEventInput {
                    project_id: project_id.clone(),
                    run_id: None,
                    task_id: Some(task_id.clone()),
                    component: "acceptance".to_owned(),
                    event_type: "evidence_auto_attached".to_owned(),
                    severity: if evidence_status == "passed" {
                    "info".to_owned()
                } else {
                    "warning".to_owned()
                },
                    duration_ms: None,
                    details: json!({"link_id":link_id.clone(),"check_id":check_id,"test_kind":test_kind.clone(),
                    "status":evidence_status,"fresh_after_latest_patch":fresh}),
                },
            )
            .await?;
            agent_control::record_event_in_transaction(
                tx,
                &project_id,
                "acceptance.evidence_auto_attached",
                Some(&link_id),
                json!({"task_id":task_id.clone(),"check_id":check_id,"status":evidence_status,
                    "fresh_after_latest_patch":fresh,"automatic":true}),
            )
            .await?;
            let linked_batches=sqlx::query_scalar::<_,String>(
                "SELECT id FROM project_patch_batches WHERE project_id=? AND task_id=? AND status='applied' ORDER BY created_at,id"
            ).bind(project_id.clone()).bind(&task_id).fetch_all(&mut *tx).await?;
            for batch_id in linked_batches {
                crate::semantic_repair_lineage::record_in_transaction(
                    tx,
                    &project_id,
                    Some(task_id.as_str()),
                    &batch_id,
                    "verification_attached",
                    "Automated Cargo verification evidence attached to the task",
                    json!({"acceptance_link_id":link_id.clone(),"check_id":check_id,
                        "execution_kind":test_kind,"command":command_display,
                        "status":evidence_status,"fresh_after_latest_patch":fresh}),
                )
                .await
                .map_err(sqlx::Error::Protocol)?;
            }
        }
    }
    Ok(attached)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PersistCompilerCheckResultCommand {
    pub project_id: String,
    pub check_id: String,
    pub command_display: String,
    pub is_test: bool,
    pub status: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub output_limited: bool,
    pub stdout: String,
    pub stderr: String,
    pub diagnostics_json: String,
    pub malformed_json_lines: i64,
    pub error_code: Option<String>,
    pub started_at_unix: i64,
    pub finished_at_unix: i64,
    pub duration_ms: i64,
}

pub(crate) async fn persist_compiler_check_result_in_writer_transaction(
    connection: &mut SqliteConnection,
    command: PersistCompilerCheckResultCommand,
) -> Result<Value, String> {
    sqlx::query(
        "INSERT INTO compiler_checks
         (id, project_id, command, status, exit_code, timed_out, output_limited,
          stdout, stderr, diagnostics_json, malformed_json_lines, error_code,
          started_at_unix, finished_at_unix, duration_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(command.check_id.clone())
    .bind(command.project_id.clone())
    .bind(command.command_display.clone())
    .bind(&command.status)
    .bind(command.exit_code)
    .bind(if command.timed_out { 1_i64 } else { 0_i64 })
    .bind(if command.output_limited { 1_i64 } else { 0_i64 })
    .bind(&command.stdout)
    .bind(&command.stderr)
    .bind(&command.diagnostics_json)
    .bind(command.malformed_json_lines)
    .bind(&command.error_code)
    .bind(command.started_at_unix)
    .bind(command.finished_at_unix)
    .bind(command.duration_ms)
    .execute(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;

    let output = ExecutionOutput {
        status: command.status.clone(),
        exit_code: command.exit_code,
        timed_out: command.timed_out,
        output_limited: command.output_limited,
        stdout: command.stdout.clone(),
        stderr: command.stderr.clone(),
        error_code: command.error_code.clone(),
    };
    let auto_attached_count = auto_attach_acceptance_evidence(
        connection,
        AcceptanceEvidenceAttachment {
            project_id: command.project_id.clone(),
            check_id: command.check_id.clone(),
            command_display: command.command_display.clone(),
            is_test: command.is_test,
            output: &output,
            started_at_unix: command.started_at_unix,
            finished_at_unix: command.finished_at_unix,
        },
    )
    .await
    .map_err(|error| error.to_string())?;
    append_audit_in_transaction(
        connection,
        command.project_id.clone(),
        if command.command_display.contains(" --test ") {
            "integration_test.completed".to_owned()
        } else if command.is_test {
            "cargo_test.completed".to_owned()
        } else {
            "compiler_check.completed".to_owned()
        },
        Some(command.check_id.clone()),
        json!({
            "command":command.command_display,
            "status":command.status,
            "exit_code":command.exit_code,
            "timed_out":command.timed_out,
            "output_limited":command.output_limited,
            "malformed_json_lines":command.malformed_json_lines,
            "duration_ms":command.duration_ms,
            "error_code":command.error_code,
            "acceptance_evidence_auto_attached":auto_attached_count
        }),
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(json!({"persisted":true,"auto_attached_count":auto_attached_count}))
}

async fn persist_check_result_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    command: PersistCompilerCheckResultCommand,
) -> Result<(), String> {
    let task = crate::workspace::workspace_writer_task("compiler.check.result.persist");
    let ticket = writer
        .submit_persist_compiler_check_result_task(&task, command)
        .await?;
    ticket
        .wait()
        .await
        .map_err(|error| format!("Persist Compiler Check result: {error}"))?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)] // Mirrors the persisted compiler-check record fields in tests.
async fn persist_check_result(
    pool: SqlitePool,
    project_id: String,
    check_id: String,
    command_display: String,
    is_test: bool,
    output: &ExecutionOutput,
    parsed: &ParsedDiagnostics,
    started_at_unix: i64,
    finished_at_unix: i64,
    duration_ms: i64,
) -> Result<(), sqlx::Error> {
    let mut tx_connection = pool.acquire().await?;
    let mut tx = (*tx_connection).begin().await?;

    sqlx::query(
        "INSERT INTO compiler_checks
         (id, project_id, command, status, exit_code, timed_out, output_limited,
          stdout, stderr, diagnostics_json, malformed_json_lines, error_code,
          started_at_unix, finished_at_unix, duration_ms)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(check_id.clone())
    .bind(project_id.clone())
    .bind(command_display.clone())
    .bind(&output.status)
    .bind(output.exit_code)
    .bind(if output.timed_out { 1_i64 } else { 0_i64 })
    .bind(if output.output_limited { 1_i64 } else { 0_i64 })
    .bind(&output.stdout)
    .bind(&output.stderr)
    .bind(serde_json::to_string(&parsed.diagnostics).unwrap_or_else(|_| "[]".to_string()))
    .bind(parsed.malformed_json_lines as i64)
    .bind(&output.error_code)
    .bind(started_at_unix)
    .bind(finished_at_unix)
    .bind(duration_ms)
    .execute(&mut *tx)
    .await?;

    // Every matching task mapping receives the same immutable, server-created check record.
    // Freshness is evaluated independently for each task so an old check cannot pass a
    // mapping whose Patch Batch was applied later.
    let auto_attached_count = auto_attach_acceptance_evidence(
        &mut tx,
        AcceptanceEvidenceAttachment {
            project_id: project_id.clone(),
            check_id: check_id.clone(),
            command_display: command_display.clone(),
            is_test,
            output,
            started_at_unix,
            finished_at_unix,
        },
    )
    .await?;

    append_audit_in_transaction(
        &mut tx,
        project_id.clone(),
        if command_display.contains(" --test ") {
            "integration_test.completed".to_owned()
        } else if is_test {
            "cargo_test.completed".to_owned()
        } else {
            "compiler_check.completed".to_owned()
        },
        Some(check_id.clone()),
        json!({
            "command": command_display,
            "status": output.status,
            "exit_code": output.exit_code,
            "timed_out": output.timed_out,
            "output_limited": output.output_limited,
            "malformed_json_lines": parsed.malformed_json_lines,
            "duration_ms": duration_ms,
            "error_code": output.error_code,
            "acceptance_evidence_auto_attached": auto_attached_count
        }),
    )
    .await?;

    tx.commit().await
}

fn check_summary(row: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "id": row.get::<String, _>("id"),
        "project_id": row.get::<String, _>("project_id"),
        "command": row.get::<String, _>("command"),
        "status": row.get::<String, _>("status"),
        "exit_code": row.get::<Option<i64>, _>("exit_code"),
        "timed_out": row.get::<i64, _>("timed_out") != 0,
        "output_limited": row.get::<i64, _>("output_limited") != 0,
        "malformed_json_lines": row.get::<i64, _>("malformed_json_lines"),
        "error_code": row.get::<Option<String>, _>("error_code"),
        "started_at_unix": row.get::<i64, _>("started_at_unix"),
        "finished_at_unix": row.get::<i64, _>("finished_at_unix"),
        "duration_ms": row.get::<i64, _>("duration_ms")
    })
}

pub async fn create_check(
    State(state): State<Arc<AppState>>,
    AxumPath(project_id): AxumPath<String>,
    headers: HeaderMap,
    payload: Option<Json<CreateCheckRequest>>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    create_check_inner(state, project_id, payload).await
}

/// Internal agent entry point. The shared implementation still consumes the
/// project's one-time process.execute grant and records the same execution audit.
pub(crate) async fn create_check_for_agent(state: Arc<AppState>, project_id: String) -> ApiResult {
    create_check_inner(
        state,
        project_id,
        Some(Json(CreateCheckRequest { command: None })),
    )
    .await
}

async fn create_check_inner(
    state: Arc<AppState>,
    project_id: String,
    payload: Option<Json<CreateCheckRequest>>,
) -> ApiResult {
    let postgres_enabled = std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if !postgres_enabled {
        ensure_schema(&state.agent_db).await.map_err(|_| {
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Compiler check schema is unavailable",
            )
        })?;
    }

    let requested_command = payload.as_ref().and_then(|value| value.command.as_deref());
    let Some((command_display, command_args, is_test)) = requested_command_spec(requested_command)
    else {
        return Err(reject_with_audit(
            &state,
            &project_id,
            "command_not_allowed",
            StatusCode::BAD_REQUEST,
            "Only the fixed cargo check or cargo test command is allowed",
            json!({ "requested_command": requested_command }),
        )
        .await);
    };

    let permit: OwnedSemaphorePermit = match check_semaphore().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            return Err(reject_with_audit(
                &state,
                &project_id,
                "concurrency_limit",
                StatusCode::CONFLICT,
                "Another compiler check is already running",
                json!({}),
            )
            .await);
        }
    };

    let _project_permit = match try_acquire_project_lifecycle_permit(&project_id) {
        Ok(permit) => permit,
        Err(_) => {
            return Err(reject_with_audit(
                &state,
                &project_id,
                "project_lifecycle_busy",
                StatusCode::CONFLICT,
                "Project root is being connected or deleted",
                json!({}),
            )
            .await);
        }
    };

    let check_id = Uuid::new_v4().to_string();
    let project_root = if postgres_enabled {
        let pool = &state
            .postgres
            .as_ref()
            .ok_or_else(|| {
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "PostgreSQL Compiler Check repository is unavailable",
                )
            })?
            .agent;
        authorize_and_record_start_postgres(
            pool,
            project_id.clone(),
            check_id.clone(),
            command_display.clone(),
        )
        .await?
    } else {
        authorize_and_record_start(
            state.clone(),
            project_id.clone(),
            check_id.clone(),
            command_display.clone(),
        )
        .await?
    };
    crate::cross_system_ledger::global_policy::evaluate_non_job_execution(
        "compiler_check",
        if is_test { "cargo_test" } else { "cargo_check" },
        true,
    )
    .map_err(|message| api_error(StatusCode::FORBIDDEN, &message))?;
    let started_at_unix = now_unix();
    let started = Instant::now();

    let command = build_cargo_command(&project_root, &command_args);
    let timeout = if is_test { TEST_TIMEOUT } else { CHECK_TIMEOUT };
    let process_result = tokio::task::spawn_blocking(move || {
        run_bounded_command(command, timeout, STDOUT_LIMIT, STDERR_LIMIT)
    })
    .await;

    let output = match process_result {
        Ok(Ok(output)) => output,
        Ok(Err(error)) if error.kind() == io::ErrorKind::NotFound => ExecutionOutput {
            status: "unavailable".to_string(),
            exit_code: None,
            timed_out: false,
            output_limited: false,
            stdout: String::new(),
            stderr: "cargo executable was not found in the sanitized PATH".to_string(),
            error_code: Some("cargo_not_found".to_string()),
        },
        Ok(Err(_)) => ExecutionOutput {
            status: "failed".to_string(),
            exit_code: None,
            timed_out: false,
            output_limited: false,
            stdout: String::new(),
            stderr: "cargo process could not be started or monitored".to_string(),
            error_code: Some("process_start_failed".to_string()),
        },
        Err(_) => ExecutionOutput {
            status: "failed".to_string(),
            exit_code: None,
            timed_out: false,
            output_limited: false,
            stdout: String::new(),
            stderr: "compiler worker failed before returning a process result".to_string(),
            error_code: Some("worker_failed".to_string()),
        },
    };

    let parsed = if is_test {
        ParsedDiagnostics {
            diagnostics: Vec::new(),
            malformed_json_lines: 0,
        }
    } else {
        parse_cargo_json_lines(&output.stdout)
    };
    let duration_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
    let finished_at_unix = now_unix();

    let persist_command = PersistCompilerCheckResultCommand {
        project_id: project_id.clone(),
        check_id: check_id.clone(),
        command_display: command_display.clone(),
        is_test,
        status: output.status.clone(),
        exit_code: output.exit_code,
        timed_out: output.timed_out,
        output_limited: output.output_limited,
        stdout: output.stdout.clone(),
        stderr: output.stderr.clone(),
        diagnostics_json: serde_json::to_string(&parsed.diagnostics)
            .unwrap_or_else(|_| "[]".to_owned()),
        malformed_json_lines: parsed.malformed_json_lines as i64,
        error_code: output.error_code.clone(),
        started_at_unix,
        finished_at_unix,
        duration_ms,
    };
    let persist_result = if postgres_enabled {
        match state.postgres.as_ref() {
            Some(pools) => persist_compiler_check_result_postgres(&pools.agent, persist_command)
                .await
                .map(|_| ()),
            None => Err("PostgreSQL Compiler Check repository is unavailable".to_owned()),
        }
    } else {
        persist_check_result_queued(&state.agent_writer, persist_command).await
    };
    if persist_result.is_err() {
        drop(permit);
        return Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error":"Compiler result and completion audit could not be committed atomically",
                "check_id":check_id,"execution_started_audit_recorded":true
            })),
        ));
    }

    drop(permit);

    let response = json!({
        "check_id": check_id,
        "project_id": project_id,
        "command": command_display,
        "execution_kind": if !is_test { "compiler_check" } else if command_display.contains(" --test ") { "integration_test" } else { "cargo_test" },
        "status": output.status,
        "exit_code": output.exit_code,
        "timed_out": output.timed_out,
        "output_limited": output.output_limited,
        "stdout": output.stdout,
        "stderr": output.stderr,
        "diagnostics": parsed.diagnostics,
        "malformed_json_lines": parsed.malformed_json_lines,
        "error_code": output.error_code,
        "started_at_unix": started_at_unix,
        "finished_at_unix": finished_at_unix,
        "duration_ms": duration_ms,
        "audit_recorded": true
    });

    if response["status"] == "unavailable" {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "error": "cargo is not installed or is not available in PATH",
                "check": response
            })),
        ));
    }

    Ok(Json(response))
}

pub async fn list_checks(
    State(state): State<Arc<AppState>>,
    AxumPath(project_id): AxumPath<String>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let postgres_enabled = std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    if postgres_enabled {
        let pool = &state
            .postgres
            .as_ref()
            .ok_or_else(|| {
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "PostgreSQL Compiler Check repository is unavailable",
                )
            })?
            .agent;
        let rows=sqlx::query("SELECT id,project_id,command,status,exit_code,timed_out,output_limited,malformed_json_lines,error_code,started_at_unix,finished_at_unix,duration_ms FROM agent.compiler_checks WHERE project_id=$1 ORDER BY started_at_unix DESC,id DESC LIMIT 100")
            .bind(&project_id).fetch_all(pool).await.map_err(|_|api_error(StatusCode::INTERNAL_SERVER_ERROR,"Could not list compiler checks"))?;
        let checks:Vec<Value>=rows.iter().map(|row|json!({"id":row.get::<String,_>("id"),"project_id":row.get::<String,_>("project_id"),
            "command":row.get::<String,_>("command"),"status":row.get::<String,_>("status"),"exit_code":row.get::<Option<i64>,_>("exit_code"),
            "timed_out":row.get::<bool,_>("timed_out"),"output_limited":row.get::<bool,_>("output_limited"),
            "malformed_json_lines":row.get::<i64,_>("malformed_json_lines"),"error_code":row.get::<Option<String>,_>("error_code"),
            "started_at_unix":row.get::<i64,_>("started_at_unix"),"finished_at_unix":row.get::<i64,_>("finished_at_unix"),
            "duration_ms":row.get::<i64,_>("duration_ms")})).collect();
        return Ok(Json(
            json!({"project_id":project_id,"checks":checks,"storage":"postgresql"}),
        ));
    }
    ensure_schema(&state.agent_db).await.map_err(|_| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Compiler check schema is unavailable",
        )
    })?;
    let rows=sqlx::query("SELECT id,project_id,command,status,exit_code,timed_out,output_limited,malformed_json_lines,error_code,started_at_unix,finished_at_unix,duration_ms FROM compiler_checks WHERE project_id=? ORDER BY started_at_unix DESC LIMIT 100")
        .bind(&project_id).fetch_all(&state.agent_db).await.map_err(|_|api_error(StatusCode::INTERNAL_SERVER_ERROR,"Could not list compiler checks"))?;
    let checks: Vec<Value> = rows.iter().map(check_summary).collect();
    Ok(Json(
        json!({"project_id":project_id,"checks":checks,"storage":"sqlite"}),
    ))
}

pub async fn get_check(
    State(state): State<Arc<AppState>>,
    AxumPath((project_id, check_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let postgres_enabled = std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    if postgres_enabled {
        let pool = &state
            .postgres
            .as_ref()
            .ok_or_else(|| {
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "PostgreSQL Compiler Check repository is unavailable",
                )
            })?
            .agent;
        let row=sqlx::query("SELECT id,project_id,command,status,exit_code,timed_out,output_limited,stdout,stderr,diagnostics_json,malformed_json_lines,error_code,started_at_unix,finished_at_unix,duration_ms FROM agent.compiler_checks WHERE project_id=$1 AND id=$2")
            .bind(&project_id).bind(&check_id).fetch_optional(pool).await.map_err(|_|api_error(StatusCode::INTERNAL_SERVER_ERROR,"Could not read compiler check"))?
            .ok_or_else(||api_error(StatusCode::NOT_FOUND,"Compiler check not found"))?;
        return Ok(Json(
            json!({"id":row.get::<String,_>("id"),"project_id":row.get::<String,_>("project_id"),
            "command":row.get::<String,_>("command"),"status":row.get::<String,_>("status"),"exit_code":row.get::<Option<i64>,_>("exit_code"),
            "timed_out":row.get::<bool,_>("timed_out"),"output_limited":row.get::<bool,_>("output_limited"),
            "stdout":row.get::<String,_>("stdout"),"stderr":row.get::<String,_>("stderr"),
            "diagnostics":row.get::<Value,_>("diagnostics_json"),"malformed_json_lines":row.get::<i64,_>("malformed_json_lines"),
            "error_code":row.get::<Option<String>,_>("error_code"),"started_at_unix":row.get::<i64,_>("started_at_unix"),
            "finished_at_unix":row.get::<i64,_>("finished_at_unix"),"duration_ms":row.get::<i64,_>("duration_ms"),"storage":"postgresql"}),
        ));
    }
    ensure_schema(&state.agent_db).await.map_err(|_| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Compiler check schema is unavailable",
        )
    })?;
    let row=sqlx::query("SELECT id,project_id,command,status,exit_code,timed_out,output_limited,stdout,stderr,diagnostics_json,malformed_json_lines,error_code,started_at_unix,finished_at_unix,duration_ms FROM compiler_checks WHERE project_id=? AND id=?")
        .bind(&project_id).bind(&check_id).fetch_optional(&state.agent_db).await.map_err(|_|api_error(StatusCode::INTERNAL_SERVER_ERROR,"Could not read compiler check"))?
        .ok_or_else(||api_error(StatusCode::NOT_FOUND,"Compiler check not found"))?;
    let diagnostics = serde_json::from_str::<Value>(&row.get::<String, _>("diagnostics_json"))
        .unwrap_or_else(|_| json!([]));
    let mut result = check_summary(&row);
    if let Some(object) = result.as_object_mut() {
        object.insert("stdout".into(), json!(row.get::<String, _>("stdout")));
        object.insert("stderr".into(), json!(row.get::<String, _>("stderr")));
        object.insert("diagnostics".into(), diagnostics);
        object.insert("storage".into(), json!("sqlite"));
    }
    Ok(Json(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_job_process_limit_parser_is_bounded() {
        assert!(windows_job::parse_active_process_limit("0").is_err());
        assert!(windows_job::parse_active_process_limit("4097").is_err());
        assert_eq!(windows_job::parse_active_process_limit("64").unwrap(), 64);
    }

    #[test]
    fn sanitized_environment_allows_windows_program_files_paths() {
        assert!(is_allowed_environment_key("ProgramFiles"));
        assert!(is_allowed_environment_key("ProgramFiles(x86)"));
        assert!(is_allowed_environment_key("ProgramW6432"));
        assert!(is_allowed_environment_key("PATH"));
        assert!(!is_allowed_environment_key("SECRET_TOKEN"));
    }
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use std::io::Write;

    struct TestDbDir(PathBuf);

    impl TestDbDir {
        fn new() -> Self {
            let path = env::temp_dir().join(format!("crai-compiler-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("create temporary test database directory");
            Self(path)
        }
    }

    impl Drop for TestDbDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    async fn test_pool() -> (TestDbDir, SqlitePool) {
        let temp = TestDbDir::new();
        let path = temp.0.join("compiler-test.db");
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .expect("open temporary test database");

        sqlx::raw_sql(
            r#"
            CREATE TABLE projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                root_path TEXT
            );
            CREATE TABLE project_permission_grants (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                capability TEXT NOT NULL,
                resource_scope TEXT NOT NULL,
                expires_at_unix INTEGER,
                one_time INTEGER NOT NULL DEFAULT 0,
                consumed_at_unix INTEGER,
                revoked_at_unix INTEGER,
                created_at_unix INTEGER NOT NULL
            );
            CREATE TABLE project_execution_audit (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                resource_id TEXT,
                actor TEXT NOT NULL,
                details_json TEXT NOT NULL,
                previous_hash TEXT,
                event_hash TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL
            );
            CREATE TABLE acceptance_test_links(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,
                criterion_id TEXT NOT NULL,test_kind TEXT NOT NULL,test_ref TEXT NOT NULL,
                status TEXT NOT NULL,compiler_check_id TEXT,evidence_json TEXT NOT NULL,
                updated_at_unix INTEGER NOT NULL
            );
            CREATE TABLE project_patch_batches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,
                status TEXT NOT NULL,updated_at TEXT NOT NULL,created_at TEXT NOT NULL
            );
            CREATE TABLE engineering_observability_events(
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, run_id TEXT, task_id TEXT,
                component TEXT NOT NULL, event_type TEXT NOT NULL, severity TEXT NOT NULL,
                duration_ms INTEGER, details_json TEXT NOT NULL, created_at_unix INTEGER NOT NULL
            );
            INSERT INTO projects (id, name, root_path) VALUES ('test-project', 'Test Project', '.');
            "#,
        )
        .execute(&pool)
        .await
        .expect("create temporary test schema");
        ensure_schema(&pool)
            .await
            .expect("create compiler check schema");
        (temp, pool)
    }

    fn grant(
        id: &str,
        scope: &str,
        expires_at_unix: Option<i64>,
        one_time: bool,
        consumed_at_unix: Option<i64>,
        revoked_at_unix: Option<i64>,
    ) -> GrantCandidate {
        GrantCandidate {
            id: id.to_string(),
            resource_scope: scope.to_string(),
            expires_at_unix,
            created_at_unix: 0,
            one_time,
            consumed_at_unix,
            revoked_at_unix,
        }
    }

    #[test]
    fn only_fixed_cargo_check_and_test_commands_are_allowed() {
        assert!(requested_command_is_allowed(None));
        assert!(requested_command_is_allowed(Some(COMMAND_DISPLAY)));
        assert!(requested_command_is_allowed(Some(CARGO_TEST_DISPLAY)));
        assert!(!requested_command_is_allowed(Some("cargo test")));
        assert!(!requested_command_is_allowed(Some("cargo test --all")));
        assert!(!requested_command_is_allowed(Some("cargo check")));
        assert!(!requested_command_is_allowed(Some("sh -c cargo check")));
        assert!(requested_command_is_allowed(Some(
            "cargo test --locked --test fault_recovery --no-fail-fast"
        )));
        assert!(!requested_command_is_allowed(Some(
            "cargo test --locked --test ../fault_recovery --no-fail-fast"
        )));
        assert!(!requested_command_is_allowed(Some(
            "cargo test --locked --test fault_recovery --no-fail-fast -- --ignored"
        )));
        let (display, args, is_test) = requested_command_spec(Some(
            "cargo test --locked --test fault_recovery --no-fail-fast",
        ))
        .unwrap();
        assert_eq!(
            display,
            "cargo test --locked --test fault_recovery --no-fail-fast"
        );
        assert_eq!(
            args,
            vec![
                "test".to_string(),
                "--locked".to_string(),
                "--test".to_string(),
                "fault_recovery".to_string(),
                "--no-fail-fast".to_string(),
            ]
        );
        assert!(is_test);
        assert!(requested_command_spec(Some(CARGO_TEST_DISPLAY)).unwrap().2);
    }

    #[test]
    fn permission_evaluation_denies_missing_and_expired_grants() {
        assert_eq!(evaluate_grants(&[], 100), Err(GrantFailure::Missing));
        assert_eq!(
            evaluate_grants(
                &[grant("expired", "project", Some(99), false, None, None)],
                100
            ),
            Err(GrantFailure::Expired)
        );
    }

    #[test]
    fn permission_evaluation_denies_revoked_consumed_and_out_of_scope_grants() {
        assert_eq!(
            evaluate_grants(
                &[grant("revoked", "project", None, false, None, Some(1))],
                100
            ),
            Err(GrantFailure::Revoked)
        );
        assert_eq!(
            evaluate_grants(&[grant("used", "project", None, true, Some(1), None)], 100),
            Err(GrantFailure::Consumed)
        );
        assert_eq!(
            evaluate_grants(&[grant("narrow", "src", None, false, None, None)], 100),
            Err(GrantFailure::OutOfScope)
        );
    }

    #[test]
    fn permission_evaluation_accepts_only_project_scoped_valid_grants() {
        let grants = [grant("valid", "project", Some(101), true, None, None)];
        assert_eq!(evaluate_grants(&grants, 100).unwrap().id, "valid");
    }

    #[test]
    fn compiler_execution_rejects_legacy_reusable_or_long_lived_grants() {
        assert_eq!(
            evaluate_grants(
                &[grant("reusable", "project", Some(1000), false, None, None)],
                100
            ),
            Err(GrantFailure::InvalidPolicy)
        );
        assert_eq!(
            evaluate_grants(
                &[grant("no-expiry", "project", None, true, None, None)],
                100
            ),
            Err(GrantFailure::InvalidPolicy)
        );
        assert_eq!(
            evaluate_grants(
                &[grant("long-lived", "project", Some(4000), true, None, None)],
                100
            ),
            Err(GrantFailure::InvalidPolicy)
        );
    }

    #[test]
    fn parses_cargo_compiler_messages_and_ignores_other_valid_events() {
        let stdout = concat!(
            "{\"reason\":\"compiler-message\",\"message\":{\"level\":\"error\",\"message\":\"cannot find value\",\"spans\":[{\"file_name\":\"src/lib.rs\",\"line_start\":12,\"is_primary\":true}]}}\n",
            "{\"reason\":\"build-finished\",\"success\":false}\n"
        );
        let parsed = parse_cargo_json_lines(stdout);
        assert_eq!(parsed.malformed_json_lines, 0);
        assert_eq!(parsed.diagnostics.len(), 1);
        assert_eq!(parsed.diagnostics[0].level, "error");
        assert_eq!(parsed.diagnostics[0].message, "cannot find value");
        assert_eq!(parsed.diagnostics[0].file.as_deref(), Some("src/lib.rs"));
        assert_eq!(parsed.diagnostics[0].line, Some(12));
    }

    #[test]
    fn parser_counts_malformed_lines_and_keeps_valid_diagnostics() {
        let stdout = concat!(
            "{broken json}\n",
            "{\"reason\":\"compiler-message\",\"message\":{\"level\":\"warning\",\"message\":\"unused variable\",\"spans\":[]}}\n",
            "not-json\n"
        );
        let parsed = parse_cargo_json_lines(stdout);
        assert_eq!(parsed.malformed_json_lines, 2);
        assert_eq!(parsed.diagnostics.len(), 1);
        assert_eq!(parsed.diagnostics[0].level, "warning");
        assert_eq!(parsed.diagnostics[0].file, None);
        assert_eq!(parsed.diagnostics[0].line, None);
    }

    #[test]
    fn parser_accepts_empty_output() {
        let parsed = parse_cargo_json_lines("");
        assert!(parsed.diagnostics.is_empty());
        assert_eq!(parsed.malformed_json_lines, 0);
    }

    #[test]
    fn cargo_command_uses_only_fixed_program_arguments_and_sanitized_environment() {
        let command_args = COMMAND_ARGS
            .iter()
            .map(|arg| (*arg).to_string())
            .collect::<Vec<_>>();
        let command = build_cargo_command(Path::new("."), &command_args);
        assert_eq!(command.get_program(), std::ffi::OsStr::new("cargo"));
        let args: Vec<String> = command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            COMMAND_ARGS
                .iter()
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        );
        let test_args_source = CARGO_TEST_ARGS
            .iter()
            .map(|arg| (*arg).to_string())
            .collect::<Vec<_>>();
        let test_command = build_cargo_command(Path::new("."), &test_args_source);
        let test_args: Vec<String> = test_command
            .get_args()
            .map(|value| value.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            test_args,
            CARGO_TEST_ARGS
                .iter()
                .map(|arg| arg.to_string())
                .collect::<Vec<_>>()
        );

        for (key, _) in command.get_envs() {
            let key = key.to_string_lossy();
            assert!(
                is_allowed_environment_key(key.as_ref()),
                "unexpected environment key: {key}"
            );
        }
        for key in ["CARGO_TERM_COLOR", "CARGO_TERM_PROGRESS_WHEN"] {
            let value = command
                .get_envs()
                .find(|(candidate, _)| *candidate == std::ffi::OsStr::new(key))
                .and_then(|(_, value)| value);
            assert_eq!(value, Some(std::ffi::OsStr::new("never")));
        }
        assert!(!command
            .get_envs()
            .any(|(key, _)| key == std::ffi::OsStr::new("OPENAI_API_KEY")));
        assert!(!command
            .get_envs()
            .any(|(key, _)| key == std::ffi::OsStr::new("CRAI_EMBEDDING_API_KEY")));
    }

    #[test]
    fn compiler_check_and_project_lifecycle_share_one_project_scoped_permit() {
        let _permit = try_acquire_project_lifecycle_permit("project-a").unwrap();
        assert!(try_acquire_project_lifecycle_permit("project-a").is_err());
        assert!(try_acquire_project_lifecycle_permit("project-b").is_ok());
        assert!(check_semaphore().try_acquire_owned().is_ok());
    }

    #[test]
    fn process_runner_child_mode() {
        match env::var("CRAI_COMPILER_TEST_CHILD_MODE").as_deref() {
            Ok("timeout") => thread::sleep(Duration::from_secs(5)),
            Ok("output") => {
                let mut stdout = io::stdout().lock();
                stdout.write_all(&vec![b'x'; 64 * 1024]).unwrap();
                stdout.flush().unwrap();
                thread::sleep(Duration::from_secs(2));
            }
            Ok("stderr") => {
                let mut stderr = io::stderr().lock();
                stderr.write_all(&vec![b'x'; 64 * 1024]).unwrap();
                stderr.flush().unwrap();
                thread::sleep(Duration::from_secs(2));
            }
            _ => {}
        }
    }

    fn child_test_command(mode: &str) -> Command {
        let executable = env::current_exe().expect("current test executable");
        let mut command = Command::new(executable);
        command
            .args([
                "--exact",
                "compiler_check::tests::process_runner_child_mode",
                "--nocapture",
            ])
            .env_clear()
            .env("CRAI_COMPILER_TEST_CHILD_MODE", mode)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    #[test]
    fn process_runner_enforces_timeout() {
        let output = run_bounded_command(
            child_test_command("timeout"),
            Duration::from_secs(1),
            64 * 1024,
            64 * 1024,
        )
        .expect("run timeout test child");
        assert!(output.timed_out);
        assert_eq!(output.status, "timed_out");
    }

    #[test]
    fn process_runner_closes_inherited_pipes_when_parent_exits_before_descendant() {
        let started = Instant::now();
        let output = run_bounded_command(
            child_test_command("orphan-descendant"),
            Duration::from_secs(3),
            64 * 1024,
            64 * 1024,
        )
        .expect("run descendant cleanup test");
        assert_eq!(output.status, "succeeded");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "orphaned descendant kept compiler output pipes open"
        );
    }

    #[test]
    fn process_runner_enforces_stdout_limit() {
        let output = run_bounded_command(
            child_test_command("output"),
            Duration::from_secs(5),
            1024,
            1024,
        )
        .expect("run output-limit test child");
        assert!(output.output_limited);
        assert_eq!(output.stdout.len(), 1024);
        assert_eq!(output.status, "output_limited");
    }

    #[test]
    fn process_runner_enforces_stderr_limit() {
        let output = run_bounded_command(
            child_test_command("stderr"),
            Duration::from_secs(5),
            64 * 1024,
            1024,
        )
        .expect("run stderr-limit test child");
        assert!(output.output_limited);
        assert_eq!(output.stderr.len(), 1024);
        assert_eq!(output.status, "output_limited");
    }

    #[tokio::test]
    async fn denied_attempt_is_audited_in_its_own_temporary_database() {
        let (_temp, pool) = test_pool().await;
        append_audit(
            pool.clone(),
            "test-project".to_owned(),
            "compiler_check.denied".to_owned(),
            Some("test-check".to_owned()),
            json!({ "reason": "permission_missing" }),
        )
        .await
        .expect("persist denial audit");

        let events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_execution_audit
             WHERE project_id = 'test-project' AND event_type = 'compiler_check.denied'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let checks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM compiler_checks")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(events, 1);
        assert_eq!(checks, 0);
        pool.close().await;
    }

    #[tokio::test]
    async fn result_and_completion_audit_roll_back_together_on_audit_failure() {
        let (_temp, pool) = test_pool().await;
        sqlx::query(
            "CREATE TRIGGER reject_compiler_audit
             BEFORE INSERT ON project_execution_audit
             WHEN NEW.event_type = 'compiler_check.completed'
             BEGIN SELECT RAISE(ABORT, 'audit unavailable'); END",
        )
        .execute(&pool)
        .await
        .unwrap();

        let output = ExecutionOutput {
            status: "succeeded".to_string(),
            exit_code: Some(0),
            timed_out: false,
            output_limited: false,
            stdout: String::new(),
            stderr: String::new(),
            error_code: None,
        };
        let parsed = parse_cargo_json_lines("");
        let result = persist_check_result(
            pool.clone(),
            "test-project".to_owned(),
            "check-atomic".to_owned(),
            COMMAND_DISPLAY.to_owned(),
            false,
            &output,
            &parsed,
            1,
            2,
            1,
        )
        .await;
        assert!(result.is_err());

        let checks: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM compiler_checks WHERE id = 'check-atomic'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_execution_audit
             WHERE resource_id = 'check-atomic' AND event_type = 'compiler_check.completed'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            checks, 0,
            "check result must roll back when audit append fails"
        );
        assert_eq!(
            events, 0,
            "completion audit must not be partially committed"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn successful_cargo_test_auto_attaches_fresh_acceptance_evidence() {
        let (_temp, pool) = test_pool().await;
        sqlx::query(
            "INSERT INTO acceptance_test_links(
                id,project_id,task_id,criterion_id,test_kind,test_ref,status,evidence_json,updated_at_unix
             ) VALUES('link-1','test-project','task-1','criterion-1','cargo_test',?,'pending','{}',0)"
        ).bind(CARGO_TEST_DISPLAY).execute(&pool).await.unwrap();
        let output = ExecutionOutput {
            status: "succeeded".into(),
            exit_code: Some(0),
            timed_out: false,
            output_limited: false,
            stdout: "test result: ok".into(),
            stderr: String::new(),
            error_code: None,
        };
        let parsed = ParsedDiagnostics {
            diagnostics: Vec::new(),
            malformed_json_lines: 0,
        };
        persist_check_result(
            pool.clone(),
            "test-project".to_owned(),
            "cargo-test-1".to_owned(),
            CARGO_TEST_DISPLAY.to_owned(),
            true,
            &output,
            &parsed,
            100,
            110,
            10,
        )
        .await
        .unwrap();
        let row=sqlx::query("SELECT status,compiler_check_id,evidence_json FROM acceptance_test_links WHERE id='link-1'")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(row.get::<String, _>("status"), "passed");
        assert_eq!(row.get::<String, _>("compiler_check_id"), "cargo-test-1");
        let evidence: Value = serde_json::from_str(&row.get::<String, _>("evidence_json")).unwrap();
        assert_eq!(evidence["execution_kind"], "cargo_test");
        assert_eq!(evidence["fresh_after_latest_patch"], true);
        let auto_events: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_execution_audit
            WHERE event_type='acceptance.evidence_auto_attached' AND resource_id='link-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(auto_events, 1);
        pool.close().await;
    }

    #[test]
    #[ignore = "executes the real cargo check command in the backend project"]
    fn real_cargo_check_is_opt_in_only() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output = run_bounded_command(
            build_cargo_command(
                root,
                &COMMAND_ARGS
                    .iter()
                    .map(|arg| (*arg).to_string())
                    .collect::<Vec<_>>(),
            ),
            CHECK_TIMEOUT,
            STDOUT_LIMIT,
            STDERR_LIMIT,
        )
        .expect("start real cargo check");
        assert_ne!(output.status, "unavailable");
    }
}

#[cfg(test)]
mod acceptance_auto_link_tests {
    use super::{auto_attach_acceptance_evidence, AcceptanceEvidenceAttachment, ExecutionOutput};
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn completed_checks_auto_attach_per_task_and_preserve_stale_state() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE acceptance_test_links(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,
                criterion_id TEXT NOT NULL,test_kind TEXT NOT NULL,test_ref TEXT NOT NULL,
                status TEXT NOT NULL,compiler_check_id TEXT,evidence_json TEXT NOT NULL,updated_at_unix INTEGER NOT NULL);
             CREATE TABLE project_patch_batches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,
                status TEXT NOT NULL,updated_at TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
             CREATE TABLE project_execution_audit(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,event_type TEXT NOT NULL,resource_id TEXT,
                actor TEXT NOT NULL,details_json TEXT NOT NULL,previous_hash TEXT,event_hash TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL);
             CREATE TABLE engineering_observability_events(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT,task_id TEXT,
                component TEXT NOT NULL,event_type TEXT NOT NULL,severity TEXT NOT NULL,
                duration_ms INTEGER,details_json TEXT NOT NULL,created_at_unix INTEGER NOT NULL
             );
             CREATE TABLE semantic_repair_lineage_cursors(
                project_id TEXT NOT NULL,repair_id TEXT NOT NULL,last_sequence INTEGER NOT NULL,
                PRIMARY KEY(project_id,repair_id)
             );
             CREATE TABLE semantic_repair_lineage(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT,patch_batch_id TEXT NOT NULL,
                repair_id TEXT NOT NULL,parent_event_id TEXT,parent_execution_id TEXT,
                sequence INTEGER NOT NULL,event_type TEXT NOT NULL,
                summary TEXT NOT NULL,metadata_json TEXT NOT NULL,created_at_unix INTEGER NOT NULL,
                UNIQUE(project_id,repair_id,sequence)
             );"
        ).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO acceptance_test_links VALUES
             ('l1','p','t1','c1','cargo_test','cargo test --locked --all-targets --no-fail-fast','pending',NULL,'{}',0),
             ('l2','p','t2','c2','integration_test','cargo test --locked --all-targets --no-fail-fast','pending',NULL,'{}',0),
             ('l3','p','t3','c3','manual','operator attestation','pending',NULL,'{}',0)"
        ).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO project_patch_batches(id,project_id,task_id,status,updated_at) VALUES('b2','p','t2','applied','1970-01-01 00:05:50')")
            .execute(&pool).await.unwrap();

        let output = ExecutionOutput {
            status: "succeeded".into(),
            exit_code: Some(0),
            timed_out: false,
            output_limited: false,
            stdout: String::new(),
            stderr: String::new(),
            error_code: None,
        };
        let mut tx = pool.begin().await.unwrap();
        let attached = auto_attach_acceptance_evidence(
            &mut tx,
            AcceptanceEvidenceAttachment {
                project_id: "p".to_owned(),
                check_id: "check-1".to_owned(),
                command_display: "cargo test --locked --all-targets --no-fail-fast".to_owned(),
                is_test: true,
                output: &output,
                started_at_unix: 300,
                finished_at_unix: 400,
            },
        )
        .await
        .unwrap();
        assert_eq!(attached, 2);
        tx.commit().await.unwrap();

        let statuses: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT status,compiler_check_id FROM acceptance_test_links ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(statuses[0], ("passed".into(), Some("check-1".into())));
        assert_eq!(statuses[1], ("stale".into(), Some("check-1".into())));
        assert_eq!(statuses[2], ("pending".into(), None));
        let event_count:i64=sqlx::query_scalar(
            "SELECT COUNT(*) FROM engineering_observability_events WHERE component='acceptance' AND event_type='evidence_auto_attached'"
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(event_count, 2);
        let lineage_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM semantic_repair_lineage WHERE event_type='verification_attached'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(lineage_count, 1);
        pool.close().await;
    }
}
