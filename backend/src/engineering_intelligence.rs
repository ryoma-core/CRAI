use crate::{agent_control, AppState};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;
use sqlx::{Connection, PgPool, Row, SqliteConnection, SqlitePool};
use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn engineering_writer_task(operation: &str, timeout_ms: i64) -> crate::task_protocol::TaskEnvelope {
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Lifecycle repository is unavailable"))?.agent;
        let row=sqlx::query("SELECT category,outcome,confidence,verification_status,source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,verified_at_unix,GREATEST(0,EXTRACT(EPOCH FROM (now()-created_at))/86400.0)::double precision AS age_days FROM agent.cognitive_experiences WHERE id=$1")
            .bind(&experience_id).fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .ok_or_else(||err(StatusCode::NOT_FOUND,"Cognitive experience not found"))?;
        let category:String=row.get("category"); let outcome:String=row.get("outcome"); let confidence:f64=row.get("confidence");
        let verification_status:String=row.get("verification_status");
        let source_run:Option<String>=row.get("source_run_id"); let verification_run:Option<String>=row.get("verification_run_id");
        let artifact_path:Option<String>=row.get("artifact_path"); let artifact_hash:String=row.get("artifact_sha256");
        let verifier:String=row.get("verifier_identity"); let verified_at:Option<i64>=row.get("verified_at_unix");
        let age_days:f64=row.get("age_days");
        let provenance=crate::cognitive_memory::experience_provenance_is_valid(source_run.as_deref(),verification_run.as_deref(),artifact_path.as_deref(),&artifact_hash,&verifier,verified_at,&verification_status);
        let outcome_class=crate::cognitive_memory::experience_outcome_class_with_provenance(crate::cognitive_memory::ExperienceOutcomeProvenance{outcome:&outcome,source_run_id:source_run.as_deref(),verification_run_id:verification_run.as_deref(),artifact_path:artifact_path.as_deref(),artifact_sha256:&artifact_hash,verifier_identity:&verifier,verified_at_unix:verified_at,verification_status:&verification_status});
        let (next_state,reason)=classify_memory_lifecycle(outcome_class,confidence,age_days);
        let evidence=json!({"category":category,"outcome_class":outcome_class,"confidence":confidence,"verification_status":verification_status,"provenance_valid":provenance,"age_days":age_days});
        let id=Uuid::new_v4().to_string(); let now=now_unix();
        sqlx::query("INSERT INTO agent.cognitive_experience_lifecycle_events(id,experience_id,state,reason,evidence_json,evaluated_by,created_at_unix) VALUES($1,$2,$3,$4,$5,'crai-memory-lifecycle-policy/1',$6)")
            .bind(&id).bind(&experience_id).bind(next_state).bind(reason).bind(&evidence).bind(now)
            .execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"experience_id":experience_id,"state":next_state,"reason":reason,"evidence":evidence,"recorded":true,"storage":"postgresql","policy":"Evaluation never deletes memory."})));
    }
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = now_unix().saturating_mul(1000).max(1);
    crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.engineering_intelligence".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: operation.into(),
        payload: None,
        payload_ref: None,
        status: crate::task_protocol::TaskStatus::Pending,
        created_at_unix_ms,
        deadline_at_unix_ms: created_at_unix_ms.saturating_add(timeout_ms),
        attempt: 1,
        max_attempts: 3,
        lease_owner: None,
        lease_expires_at_unix_ms: None,
        error: None,
        cancel_requested_at_unix_ms: None,
        acknowledged_at_unix_ms: None,
    }
}

fn engineering_writer_error(error: String) -> (StatusCode, Json<Value>) {
    let mappings = [
        ("MAPPING_NOT_FOUND: ", StatusCode::NOT_FOUND),
        ("CHECK_NOT_FOUND: ", StatusCode::NOT_FOUND),
        ("RUN_NOT_FOUND: ", StatusCode::NOT_FOUND),
        ("EXPERIENCE_NOT_FOUND: ", StatusCode::NOT_FOUND),
        ("PATCH_FRESHNESS_CONFLICT: ", StatusCode::CONFLICT),
        ("MAPPING_CONFLICT: ", StatusCode::CONFLICT),
        ("RUN_STATE_CONFLICT: ", StatusCode::CONFLICT),
        ("UNSUPPORTED_MAPPING: ", StatusCode::NOT_IMPLEMENTED),
        ("CHECK_COMMAND_MISMATCH: ", StatusCode::BAD_REQUEST),
    ];
    let mapped = mappings.into_iter().find_map(|(marker, status)| {
        error
            .find(marker)
            .map(|index| (status, error[index + marker.len()..].to_owned()))
    });
    match mapped {
        Some((status, message)) => err(status, message),
        None => err(StatusCode::INTERNAL_SERVER_ERROR, error),
    }
}

fn err(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}
fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn bounded_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max
}

fn is_allowlisted_integration_test_ref(command: &str) -> bool {
    let parts = command.split_ascii_whitespace().collect::<Vec<_>>();
    if parts.len() != 6
        || parts[0] != "cargo"
        || parts[1] != "test"
        || parts[2] != "--locked"
        || parts[3] != "--test"
        || parts[5] != "--no-fail-fast"
    {
        return false;
    }
    let target = parts[4];
    !target.is_empty()
        && target.len() <= 64
        && target.as_bytes()[0].is_ascii_alphanumeric()
        && target
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Idempotent schema initialization for the five engineering-intelligence subsystems.
pub async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS engineering_resource_policies (
            project_id TEXT PRIMARY KEY,
            max_parallelism INTEGER NOT NULL DEFAULT 4 CHECK(max_parallelism BETWEEN 1 AND 4),
            cpu_threshold_percent REAL NOT NULL DEFAULT 85 CHECK(cpu_threshold_percent BETWEEN 1 AND 100),
            memory_threshold_percent REAL NOT NULL DEFAULT 85 CHECK(memory_threshold_percent BETWEEN 1 AND 100),
            gpu_memory_threshold_percent REAL NOT NULL DEFAULT 90 CHECK(gpu_memory_threshold_percent BETWEEN 1 AND 100),
            min_free_memory_mb INTEGER NOT NULL DEFAULT 1024 CHECK(min_free_memory_mb >= 128),
            updated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS engineering_resource_samples (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL,
            cpu_percent REAL NOT NULL CHECK(cpu_percent BETWEEN 0 AND 100),
            memory_percent REAL NOT NULL CHECK(memory_percent BETWEEN 0 AND 100),
            free_memory_mb INTEGER NOT NULL CHECK(free_memory_mb >= 0),
            gpu_memory_percent REAL CHECK(gpu_memory_percent BETWEEN 0 AND 100),
            active_jobs INTEGER NOT NULL DEFAULT 0 CHECK(active_jobs >= 0),
            gpu_utilization_percent REAL CHECK(gpu_utilization_percent BETWEEN 0 AND 100),
            gpu_memory_used_mb INTEGER CHECK(gpu_memory_used_mb >= 0),
            gpu_memory_total_mb INTEGER CHECK(gpu_memory_total_mb >= 0),
            disk_read_mb_s REAL CHECK(disk_read_mb_s >= 0),
            disk_write_mb_s REAL CHECK(disk_write_mb_s >= 0),
            disk_queue_length REAL CHECK(disk_queue_length >= 0),
            disk_latency_ms REAL CHECK(disk_latency_ms >= 0),
            network_rx_mb_s REAL CHECK(network_rx_mb_s >= 0),
            network_tx_mb_s REAL CHECK(network_tx_mb_s >= 0),
            network_utilization_percent REAL CHECK(network_utilization_percent BETWEEN 0 AND 100),
            process_cpu_percent REAL CHECK(process_cpu_percent >= 0),
            process_memory_mb INTEGER CHECK(process_memory_mb >= 0),
            agent_running INTEGER CHECK(agent_running >= 0),
            agent_queued INTEGER CHECK(agent_queued >= 0),
            llm_in_flight INTEGER CHECK(llm_in_flight >= 0),
            llm_queue_depth INTEGER CHECK(llm_queue_depth >= 0),
            llm_request_latency_ms REAL CHECK(llm_request_latency_ms >= 0),
            llm_ttft_ms REAL CHECK(llm_ttft_ms >= 0),
            llm_inference_latency_ms REAL CHECK(llm_inference_latency_ms >= 0),
            llm_queue_wait_ms REAL CHECK(llm_queue_wait_ms >= 0),
            agent_attribution_json TEXT,
            process_attribution_json TEXT,
            llm_lease_duration_ms REAL CHECK(llm_lease_duration_ms >= 0),
            llm_tokens_per_second REAL CHECK(llm_tokens_per_second >= 0),
            diagnosis_json TEXT NOT NULL DEFAULT '{}',
            source TEXT NOT NULL, observed_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_engineering_resource_samples_latest
            ON engineering_resource_samples(project_id, observed_at_unix DESC);
        CREATE INDEX IF NOT EXISTS idx_engineering_resource_samples_observed
            ON engineering_resource_samples(observed_at_unix DESC);
        CREATE TABLE IF NOT EXISTS engineering_llm_request_metrics (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, model_id TEXT,
            request_latency_ms REAL CHECK(request_latency_ms >= 0),
            inference_latency_ms REAL CHECK(inference_latency_ms >= 0),
            ttft_ms REAL CHECK(ttft_ms >= 0),
            tokens_per_second REAL CHECK(tokens_per_second >= 0),
            completion_tokens INTEGER CHECK(completion_tokens >= 0),
            queue_wait_ms REAL CHECK(queue_wait_ms >= 0),
            agent_role TEXT,
            task_id TEXT,
            dispatch_id TEXT,
            observed_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_engineering_llm_metrics_latest
            ON engineering_llm_request_metrics(project_id,observed_at_unix DESC);
        CREATE TABLE IF NOT EXISTS agent_execution_spans (
            span_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            dispatch_id TEXT NOT NULL,
            agent_run_id TEXT,
            span_kind TEXT NOT NULL DEFAULT 'agent_llm_invocation',
            agent_role TEXT NOT NULL,
            lease_owner TEXT NOT NULL,
            lease_epoch INTEGER NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('running','completed','failed','cancelled','interrupted')),
            started_at_unix_ms INTEGER NOT NULL,
            ended_at_unix_ms INTEGER,
            duration_ms INTEGER,
            failure_stage TEXT,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_execution_spans_dispatch
            ON agent_execution_spans(project_id,dispatch_id,started_at_unix_ms DESC);
        CREATE INDEX IF NOT EXISTS idx_agent_execution_spans_running
            ON agent_execution_spans(status,started_at_unix_ms);
        CREATE TABLE IF NOT EXISTS acceptance_test_links (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT NOT NULL,
            criterion_id TEXT NOT NULL, criterion_text TEXT NOT NULL,
            test_kind TEXT NOT NULL CHECK(test_kind IN ('cargo_test','compiler_check','integration_test','manual')),
            test_ref TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending'
                CHECK(status IN ('pending','passed','failed','stale')),
            compiler_check_id TEXT, evidence_json TEXT NOT NULL DEFAULT '{}',
            created_at_unix INTEGER NOT NULL, updated_at_unix INTEGER NOT NULL,
            UNIQUE(project_id,task_id,criterion_id,test_ref),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(task_id) REFERENCES project_tasks(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_acceptance_test_links_task
            ON acceptance_test_links(project_id,task_id,status);
        CREATE TABLE IF NOT EXISTS independent_completion_judgements (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, run_id TEXT NOT NULL,
            judge_identity TEXT NOT NULL, verdict TEXT NOT NULL
                CHECK(verdict IN ('approve','reject','defer')),
            rationale TEXT NOT NULL, evidence_json TEXT NOT NULL,
            input_sha256 TEXT NOT NULL, created_at_unix INTEGER NOT NULL,
            UNIQUE(project_id,run_id,judge_identity,input_sha256),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_completion_judgements_run
            ON independent_completion_judgements(project_id,run_id,created_at_unix DESC);
        CREATE TABLE IF NOT EXISTS cognitive_experience_lifecycle_events (
            id TEXT PRIMARY KEY, experience_id TEXT NOT NULL,
            state TEXT NOT NULL CHECK(state IN ('active','quarantined','archived')),
            reason TEXT NOT NULL, evidence_json TEXT NOT NULL,
            evaluated_by TEXT NOT NULL, created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(experience_id) REFERENCES cognitive_experiences(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_experience_lifecycle_latest
            ON cognitive_experience_lifecycle_events(experience_id,created_at_unix DESC);
        CREATE TABLE IF NOT EXISTS cognitive_experience_evaluation_cursors (
            experience_id TEXT PRIMARY KEY, last_evaluated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(experience_id) REFERENCES cognitive_experiences(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_experience_evaluation_due
            ON cognitive_experience_evaluation_cursors(last_evaluated_at_unix);
        CREATE TABLE IF NOT EXISTS engineering_observability_events (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, run_id TEXT, task_id TEXT,
            component TEXT NOT NULL, event_type TEXT NOT NULL,
            severity TEXT NOT NULL CHECK(severity IN ('debug','info','warning','error','critical')),
            duration_ms INTEGER, details_json TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_engineering_events_project_time
            ON engineering_observability_events(project_id,created_at_unix DESC);
        CREATE TABLE IF NOT EXISTS engineering_fault_injection_runs (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, scenario TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('planned','running','passed','failed','cancelled')),
            plan_json TEXT NOT NULL, result_json TEXT NOT NULL DEFAULT '{}',
            created_at_unix INTEGER NOT NULL, updated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_fault_injection_project
            ON engineering_fault_injection_runs(project_id,created_at_unix DESC);
        "#
    ).execute(pool).await?;
    // Additive resource telemetry migration. Older samples remain valid and
    // unknown extended metrics stay NULL rather than being fabricated as zero.
    let resource_columns = sqlx::query("PRAGMA table_info(engineering_resource_samples)")
        .fetch_all(pool)
        .await?;
    for (name, definition) in [
        ("gpu_utilization_percent", "REAL"),
        ("gpu_memory_used_mb", "INTEGER"),
        ("gpu_memory_total_mb", "INTEGER"),
        ("disk_read_mb_s", "REAL"),
        ("disk_write_mb_s", "REAL"),
        ("disk_queue_length", "REAL"),
        ("disk_latency_ms", "REAL"),
        ("network_rx_mb_s", "REAL"),
        ("network_tx_mb_s", "REAL"),
        ("network_utilization_percent", "REAL"),
        ("process_cpu_percent", "REAL"),
        ("process_memory_mb", "INTEGER"),
        ("agent_running", "INTEGER"),
        ("agent_queued", "INTEGER"),
        ("llm_in_flight", "INTEGER"),
        ("llm_queue_depth", "INTEGER"),
        ("llm_request_latency_ms", "REAL"),
        ("llm_ttft_ms", "REAL"),
        ("llm_inference_latency_ms", "REAL"),
        ("llm_queue_wait_ms", "REAL"),
        ("agent_attribution_json", "TEXT"),
        ("process_attribution_json", "TEXT"),
        ("llm_lease_duration_ms", "REAL"),
        ("llm_tokens_per_second", "REAL"),
        ("diagnosis_json", "TEXT NOT NULL DEFAULT '{}'"),
    ] {
        if !resource_columns
            .iter()
            .any(|row| row.get::<String, _>("name") == name)
        {
            sqlx::query(&format!(
                "ALTER TABLE engineering_resource_samples ADD COLUMN {name} {definition}"
            ))
            .execute(pool)
            .await?;
        }
    }
    let span_columns = sqlx::query("PRAGMA table_info(agent_execution_spans)")
        .fetch_all(pool)
        .await?;
    if !span_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "span_kind")
    {
        sqlx::query("ALTER TABLE agent_execution_spans ADD COLUMN span_kind TEXT NOT NULL DEFAULT 'agent_llm_invocation'")
            .execute(pool).await?;
    }
    // Additive request-level telemetry migration; older records remain NULL.
    let llm_columns = sqlx::query("PRAGMA table_info(engineering_llm_request_metrics)")
        .fetch_all(pool)
        .await?;
    for (name, definition) in [
        ("queue_wait_ms", "REAL"),
        ("agent_role", "TEXT"),
        ("task_id", "TEXT"),
        ("dispatch_id", "TEXT"),
    ] {
        if !llm_columns
            .iter()
            .any(|row| row.get::<String, _>("name") == name)
        {
            sqlx::query(&format!(
                "ALTER TABLE engineering_llm_request_metrics ADD COLUMN {name} {definition}"
            ))
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

pub(crate) struct AgentExecutionSpanStart {
    pub(crate) project_id: String,
    pub(crate) task_id: String,
    pub(crate) dispatch_id: String,
    pub(crate) agent_run_id: Option<String>,
    pub(crate) span_kind: String,
    pub(crate) agent_role: String,
    pub(crate) lease_owner: String,
    pub(crate) lease_epoch: i64,
}

pub async fn start_agent_execution_span_queued(
    writer:crate::sqlite_writer::SqliteWriteQueue,
    postgres:Option<&sqlx::PgPool>,
    request:AgentExecutionSpanStart,
)->Result<String,String>{
    let AgentExecutionSpanStart {
        project_id,
        task_id,
        dispatch_id,
        agent_run_id,
        span_kind,
        agent_role,
        lease_owner,
        lease_epoch,
    } = request;
    if !bounded_text(&project_id, 128)
        || !bounded_text(&task_id, 128)
        || !bounded_text(&dispatch_id, 128)
        || !bounded_text(&span_kind, 64)
        || !bounded_text(&agent_role, 64)
        || !bounded_text(&lease_owner, 256)
        || lease_epoch <= 0
    {
        return Err("Invalid Agent execution span identity".into());
    }
    let span_id=Uuid::new_v4().to_string();
    let now=now_unix();
    if std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on")){
        let pool=postgres.ok_or_else(||"PostgreSQL Agent Execution Span repository is unavailable".to_owned())?;
        let inserted=crate::postgres::pg_start_agent_execution_span(pool,&span_id,&project_id,&task_id,&dispatch_id,
            agent_run_id.as_deref(),&span_kind,&agent_role,&lease_owner,lease_epoch,now_unix_ms()).await?;
        return if inserted{Ok(span_id)}else{Err("Dispatch lease changed or expired before Agent span creation".into())};
    }
    writer
        .execute(
            "engineering.agent_span.start",
            vec![crate::sqlite_writer::WriteStatement::new(
                "INSERT INTO agent_execution_spans(
                span_id,project_id,task_id,dispatch_id,agent_run_id,span_kind,agent_role,
                lease_owner,lease_epoch,status,started_at_unix_ms
             )
             SELECT ?,?,?,?,?,?,?,?,?,'running',?
             WHERE EXISTS (
                SELECT 1 FROM agent_task_dispatches
                WHERE id=? AND project_id=? AND task_id=?
                  AND lease_owner=? AND lease_epoch=?
                  AND lease_expires_at_unix>=? AND status IN ('claimed','running')
                  AND (? IS NULL OR agent_run_id=?)
             )",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(span_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(task_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(dispatch_id.clone()),
                    agent_run_id
                        .clone()
                        .map(crate::sqlite_writer::SqliteValue::Text)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    crate::sqlite_writer::SqliteValue::Text(span_kind),
                    crate::sqlite_writer::SqliteValue::Text(agent_role),
                    crate::sqlite_writer::SqliteValue::Text(lease_owner.clone()),
                    crate::sqlite_writer::SqliteValue::Integer(lease_epoch),
                    crate::sqlite_writer::SqliteValue::Integer(now_unix_ms()),
                    crate::sqlite_writer::SqliteValue::Text(dispatch_id),
                    crate::sqlite_writer::SqliteValue::Text(project_id),
                    crate::sqlite_writer::SqliteValue::Text(task_id),
                    crate::sqlite_writer::SqliteValue::Text(lease_owner),
                    crate::sqlite_writer::SqliteValue::Integer(lease_epoch),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                    agent_run_id
                        .clone()
                        .map(crate::sqlite_writer::SqliteValue::Text)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    agent_run_id
                        .map(crate::sqlite_writer::SqliteValue::Text)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                ],
            )
            .expect_rows_affected(1)],
        )
        .await
        .map_err(|error| {
            if error.contains("expected 1 affected row(s), received 0") {
                "Dispatch lease changed or expired before Agent span creation".to_owned()
            } else {
                format!("Persist Agent execution span through Writer: {error}")
            }
        })?;
    Ok(span_id)
}

pub async fn finish_agent_execution_span_queued(
    writer:crate::sqlite_writer::SqliteWriteQueue,
    postgres:Option<&sqlx::PgPool>,
    span_id:String,
    dispatch_id: String,
    lease_owner: String,
    lease_epoch: i64,
    status: String,
    failure_stage: Option<String>,
) -> Result<bool, String> {
    if !matches!(
        status.as_str(),
        "completed" | "failed" | "cancelled" | "interrupted"
    ) {
        return Err("Invalid Agent execution span terminal status".into());
    }
    let now=now_unix_ms();
    if std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on")){
        let pool=postgres.ok_or_else(||"PostgreSQL Agent Execution Span repository is unavailable".to_owned())?;
        return crate::postgres::pg_finish_agent_execution_span(pool,&span_id,&dispatch_id,&lease_owner,lease_epoch,
            &status,failure_stage.as_deref(),now).await;
    }
    let result = writer
        .execute(
            "engineering.agent_span.finish",
            vec![crate::sqlite_writer::WriteStatement::new(
                "UPDATE agent_execution_spans
             SET status=?,ended_at_unix_ms=?,
                 duration_ms=MAX(0,?-started_at_unix_ms),failure_stage=?
             WHERE span_id=? AND dispatch_id=? AND lease_owner=? AND lease_epoch=?
               AND status='running'
               AND EXISTS (
                 SELECT 1 FROM agent_task_dispatches d
                 WHERE d.id=? AND d.lease_owner=? AND d.lease_epoch=?
                   AND d.lease_expires_at_unix>=?
                   AND d.status IN ('claimed','running','completed','failed','cancelled')
               )",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(status),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                    failure_stage
                        .map(|value| {
                            crate::sqlite_writer::SqliteValue::Text(
                                value.chars().take(128).collect::<String>(),
                            )
                        })
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    crate::sqlite_writer::SqliteValue::Text(span_id),
                    crate::sqlite_writer::SqliteValue::Text(dispatch_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(lease_owner.clone()),
                    crate::sqlite_writer::SqliteValue::Integer(lease_epoch),
                    crate::sqlite_writer::SqliteValue::Text(dispatch_id),
                    crate::sqlite_writer::SqliteValue::Text(lease_owner),
                    crate::sqlite_writer::SqliteValue::Integer(lease_epoch),
                    crate::sqlite_writer::SqliteValue::Integer(now_unix()),
                ],
            )],
        )
        .await?;
    Ok(result.rows_affected == 1)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)] // Test helper mirrors the persisted agent-span fields.
pub async fn start_agent_execution_span(
    pool: SqlitePool,
    project_id: String,
    task_id: String,
    dispatch_id: String,
    agent_run_id: Option<String>,
    span_kind: String,
    agent_role: String,
    lease_owner: String,
    lease_epoch: i64,
) -> Result<String, String> {
    let writer = crate::sqlite_writer::SqliteWriteQueue::start(pool, "agent-span-test")
        .await
        .map_err(|error| error.to_string())?;
    let result = start_agent_execution_span_queued(
        writer.clone(),
        None,
        AgentExecutionSpanStart {
            project_id,
            task_id,
            dispatch_id,
            agent_run_id,
            span_kind,
            agent_role,
            lease_owner,
            lease_epoch,
        },
    )
    .await;
    let shutdown = writer.shutdown().await;
    if let Err(error) = shutdown {
        return Err(match result {
            Ok(_) => format!("Agent span Writer shutdown failed: {error}"),
            Err(operation_error) => format!("{operation_error}; Writer shutdown failed: {error}"),
        });
    }
    result
}

#[cfg(test)]
pub async fn finish_agent_execution_span(
    pool: SqlitePool,
    span_id: String,
    dispatch_id: String,
    lease_owner: String,
    lease_epoch: i64,
    status: String,
    failure_stage: Option<String>,
) -> Result<bool, String> {
    let writer = crate::sqlite_writer::SqliteWriteQueue::start(pool, "agent-span-test")
        .await
        .map_err(|error| error.to_string())?;
    let result = finish_agent_execution_span_queued(
        writer.clone(),
        None,
        span_id,
        dispatch_id,
        lease_owner,
        lease_epoch,
        status,
        failure_stage,
    )
    .await;
    let shutdown = writer.shutdown().await;
    if let Err(error) = shutdown {
        return Err(match result {
            Ok(_) => format!("Agent span Writer shutdown failed: {error}"),
            Err(operation_error) => format!("{operation_error}; Writer shutdown failed: {error}"),
        });
    }
    result
}

#[derive(Deserialize)]
pub struct ResourcePolicyInput {
    max_parallelism: usize,
    cpu_threshold_percent: f64,
    memory_threshold_percent: f64,
    gpu_memory_threshold_percent: f64,
    min_free_memory_mb: i64,
}
pub async fn evaluate_pending_experiences_in_transaction(
    connection: &mut SqliteConnection,
    limit: i64,
) -> Result<usize, sqlx::Error> {
    let now = now_unix();
    let evaluation_cutoff = now.saturating_sub(24 * 60 * 60);
    let rows = sqlx::query(
        "SELECT e.id,e.category,e.outcome,e.confidence,e.created_at,e.verification_status,
                e.source_run_id,e.verification_run_id,e.artifact_path,e.artifact_sha256,
                e.verifier_identity,e.verified_at_unix,
                (SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                 WHERE lifecycle.experience_id=e.id
                 ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1) AS latest_state,
                MAX(0.0,julianday('now')-julianday(e.created_at)) AS age_days
         FROM cognitive_experiences e
         LEFT JOIN cognitive_experience_evaluation_cursors cursor ON cursor.experience_id=e.id
         WHERE (cursor.experience_id IS NULL OR cursor.last_evaluated_at_unix<=?)
           AND COALESCE((
             SELECT lifecycle.evaluated_by FROM cognitive_experience_lifecycle_events lifecycle
             WHERE lifecycle.experience_id=e.id
             ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
           ),'crai-memory-lifecycle-policy/1')='crai-memory-lifecycle-policy/1'
         ORDER BY COALESCE(cursor.last_evaluated_at_unix,0),e.created_at ASC,e.id LIMIT ?"
    )
    .bind(evaluation_cutoff)
    .bind(limit.clamp(1, 1000))
    .fetch_all(&mut *connection)
    .await?;
    let mut evaluated = 0usize;
    for row in rows {
        let experience_id: String = row.get("id");
        let category: String = row.get("category");
        let outcome: String = row.get("outcome");
        let confidence: f64 = row.get("confidence");
        let verification_status: String = row
            .try_get("verification_status")
            .unwrap_or_else(|_| "unverified".into());
        let source_run: Option<String> = row.try_get("source_run_id").ok().flatten();
        let verification_run: Option<String> = row.try_get("verification_run_id").ok().flatten();
        let artifact_path: Option<String> = row.try_get("artifact_path").ok().flatten();
        let artifact_hash: String = row.try_get("artifact_sha256").unwrap_or_default();
        let verifier: String = row.try_get("verifier_identity").unwrap_or_default();
        let verified_at: Option<i64> = row.try_get("verified_at_unix").ok().flatten();
        let provenance = crate::cognitive_memory::experience_provenance_is_valid(
            source_run.as_deref(),
            verification_run.as_deref(),
            artifact_path.as_deref(),
            &artifact_hash,
            &verifier,
            verified_at,
            &verification_status,
        );
        let outcome_class = crate::cognitive_memory::experience_outcome_class_with_provenance(
            crate::cognitive_memory::ExperienceOutcomeProvenance {
                outcome: &outcome,
                source_run_id: source_run.as_deref(),
                verification_run_id: verification_run.as_deref(),
                artifact_path: artifact_path.as_deref(),
                artifact_sha256: &artifact_hash,
                verifier_identity: &verifier,
                verified_at_unix: verified_at,
                verification_status: &verification_status,
            },
        );
        let age_days: f64 = row.try_get("age_days").unwrap_or(0.0);
        let (next_state, reason) = classify_memory_lifecycle(outcome_class, confidence, age_days);
        let latest_state: Option<String> = row.try_get("latest_state").ok().flatten();
        sqlx::query("INSERT INTO cognitive_experience_evaluation_cursors(experience_id,last_evaluated_at_unix) VALUES(?,?) ON CONFLICT(experience_id) DO UPDATE SET last_evaluated_at_unix=excluded.last_evaluated_at_unix")
            .bind(&experience_id).bind(now).execute(&mut *connection).await?;
        if latest_state.as_deref() == Some(next_state) {
            continue;
        }
        let evidence = json!({
            "category": category,
            "outcome_class": outcome_class,
            "confidence": confidence,
            "verification_status": verification_status,
            "provenance_valid": provenance,
            "age_days": age_days,
            "evaluation_trigger": "automatic_pending_memory_scan"
        });
        let id = Uuid::new_v4().to_string();
        let result = sqlx::query(
            "INSERT INTO cognitive_experience_lifecycle_events
             (id,experience_id,state,reason,evidence_json,evaluated_by,created_at_unix)
             SELECT ?,?,?,?,?, 'crai-memory-lifecycle-policy/1',?
             WHERE COALESCE((
                 SELECT state FROM cognitive_experience_lifecycle_events
                 WHERE experience_id=? ORDER BY created_at_unix DESC,rowid DESC LIMIT 1
             ),'')<>?",
        )
        .bind(id)
        .bind(&experience_id)
        .bind(next_state)
        .bind(reason)
        .bind(evidence.to_string())
        .bind(now)
        .bind(&experience_id)
        .bind(next_state)
        .execute(&mut *connection)
        .await?;
        evaluated += result.rows_affected() as usize;
    }
    Ok(evaluated)
}

/// Run lifecycle evaluation as a durable Writer task. The Writer owns the
/// transaction and the request journal records the terminal result.
pub async fn evaluate_pending_experiences_queued(
    _pool: &SqlitePool,
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    limit: i64,
) -> Result<usize, String> {
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = now_unix().saturating_mul(1000).max(1);
    let task = crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.cognitive_memory".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: "cognitive_memory.evaluate_pending".into(),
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
    let ticket = writer
        .submit_cognitive_memory_evaluate_task(&task, limit)
        .await?;
    let result = ticket.wait().await?;
    let payload = result
        .returned_text
        .as_deref()
        .ok_or_else(|| "Cognitive lifecycle Writer result is missing".to_string())?;
    let value: Value = serde_json::from_str(payload)
        .map_err(|error| format!("Cognitive lifecycle Writer result is invalid: {error}"))?;
    Ok(value.get("evaluated").and_then(Value::as_u64).unwrap_or(0) as usize)
}

/// Lifecycle evaluation is maintenance work, not part of the chat request path.
/// The cursor and due-work probe make each pass incremental and avoid repeated
/// full experience scans when no lifecycle work is pending.
pub fn spawn_experience_evaluation_worker(
    pool: SqlitePool,
    writer: crate::sqlite_writer::SqliteWriteQueue,
) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            match evaluate_pending_experiences_queued(&pool, &writer, 128).await {
                Ok(evaluated) if evaluated > 0 => {
                    eprintln!("Cognitive experience lifecycle worker evaluated {evaluated} experience(s).");
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("Cognitive experience lifecycle evaluation deferred: {error}");
                }
            }
        }
    });
}

pub async fn get_resource_policy(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let row:Option<(i64,f64,f64,f64,i64,i64)>=if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Engineering Intelligence repository is unavailable"))?.agent;
        sqlx::query("SELECT max_parallelism,cpu_threshold_percent,memory_threshold_percent,gpu_memory_threshold_percent,min_free_memory_mb,updated_at_unix FROM agent.engineering_resource_policies WHERE project_id=$1")
            .bind(&project_id).fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .map(|r|(r.get("max_parallelism"),r.get("cpu_threshold_percent"),r.get("memory_threshold_percent"),r.get("gpu_memory_threshold_percent"),r.get("min_free_memory_mb"),r.get("updated_at_unix")))
    }else{
        sqlx::query("SELECT max_parallelism,cpu_threshold_percent,memory_threshold_percent,gpu_memory_threshold_percent,min_free_memory_mb,updated_at_unix FROM engineering_resource_policies WHERE project_id=?")
            .bind(&project_id).fetch_optional(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .map(|r|(r.get("max_parallelism"),r.get("cpu_threshold_percent"),r.get("memory_threshold_percent"),r.get("gpu_memory_threshold_percent"),r.get("min_free_memory_mb"),r.get("updated_at_unix")))
    };
    if let Some((max_parallelism,cpu_threshold_percent,memory_threshold_percent,gpu_memory_threshold_percent,min_free_memory_mb,updated_at_unix))=row {
        Ok(Json(json!({"project_id":project_id,"configured":true,
            "max_parallelism":max_parallelism,
            "cpu_threshold_percent":cpu_threshold_percent,
            "memory_threshold_percent":memory_threshold_percent,
            "gpu_memory_threshold_percent":gpu_memory_threshold_percent,
            "min_free_memory_mb":min_free_memory_mb,
            "updated_at_unix":updated_at_unix})))
    } else {
        Ok(Json(
            json!({"project_id":project_id,"configured":false,"max_parallelism":4,
            "cpu_threshold_percent":85,"memory_threshold_percent":85,
            "gpu_memory_threshold_percent":90,"min_free_memory_mb":1024}),
        ))
    }
}
pub async fn update_resource_policy(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(p): Json<ResourcePolicyInput>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if !(1..=4).contains(&p.max_parallelism)
        || !p.cpu_threshold_percent.is_finite()
        || !(1.0..=100.0).contains(&p.cpu_threshold_percent)
        || !p.memory_threshold_percent.is_finite()
        || !(1.0..=100.0).contains(&p.memory_threshold_percent)
        || !p.gpu_memory_threshold_percent.is_finite()
        || !(1.0..=100.0).contains(&p.gpu_memory_threshold_percent)
        || !(128..=1_048_576).contains(&p.min_free_memory_mb)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Resource policy values are outside supported bounds",
        ));
    }
    let now = now_unix();
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Engineering Intelligence repository is unavailable"))?.agent;
        sqlx::query("INSERT INTO agent.engineering_resource_policies(project_id,max_parallelism,cpu_threshold_percent,memory_threshold_percent,gpu_memory_threshold_percent,min_free_memory_mb,updated_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(project_id) DO UPDATE SET max_parallelism=EXCLUDED.max_parallelism,cpu_threshold_percent=EXCLUDED.cpu_threshold_percent,memory_threshold_percent=EXCLUDED.memory_threshold_percent,gpu_memory_threshold_percent=EXCLUDED.gpu_memory_threshold_percent,min_free_memory_mb=EXCLUDED.min_free_memory_mb,updated_at_unix=EXCLUDED.updated_at_unix")
            .bind(&project_id).bind(p.max_parallelism as i64).bind(p.cpu_threshold_percent).bind(p.memory_threshold_percent).bind(p.gpu_memory_threshold_percent).bind(p.min_free_memory_mb).bind(now)
            .execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"project_id":project_id,"saved":true,"updated_at_unix":now,"storage":"postgresql"})));
    }
    state.agent_writer.execute(
        "engineering_intelligence.update_resource_policy",
        vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO engineering_resource_policies(project_id,max_parallelism,cpu_threshold_percent,memory_threshold_percent,gpu_memory_threshold_percent,min_free_memory_mb,updated_at_unix) VALUES(?,?,?,?,?,?,?) ON CONFLICT(project_id) DO UPDATE SET max_parallelism=excluded.max_parallelism,cpu_threshold_percent=excluded.cpu_threshold_percent,memory_threshold_percent=excluded.memory_threshold_percent,gpu_memory_threshold_percent=excluded.gpu_memory_threshold_percent,min_free_memory_mb=excluded.min_free_memory_mb,updated_at_unix=excluded.updated_at_unix",
            vec![
                crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                crate::sqlite_writer::SqliteValue::Integer(p.max_parallelism as i64),
                crate::sqlite_writer::SqliteValue::Real(p.cpu_threshold_percent),
                crate::sqlite_writer::SqliteValue::Real(p.memory_threshold_percent),
                crate::sqlite_writer::SqliteValue::Real(p.gpu_memory_threshold_percent),
                crate::sqlite_writer::SqliteValue::Integer(p.min_free_memory_mb),
                crate::sqlite_writer::SqliteValue::Integer(now),
            ],
        )],
    ).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    Ok(Json(
        json!({"project_id":project_id,"saved":true,"updated_at_unix":now}),
    ))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSampleInput {
    cpu_percent: f64,
    memory_percent: f64,
    free_memory_mb: i64,
    gpu_memory_percent: Option<f64>,
    active_jobs: Option<i64>,
    #[serde(default)]
    gpu_utilization_percent: Option<f64>,
    #[serde(default)]
    gpu_memory_used_mb: Option<i64>,
    #[serde(default)]
    gpu_memory_total_mb: Option<i64>,
    #[serde(default)]
    disk_read_mb_s: Option<f64>,
    #[serde(default)]
    disk_write_mb_s: Option<f64>,
    #[serde(default)]
    disk_queue_length: Option<f64>,
    #[serde(default)]
    disk_latency_ms: Option<f64>,
    #[serde(default)]
    network_rx_mb_s: Option<f64>,
    #[serde(default)]
    network_tx_mb_s: Option<f64>,
    #[serde(default)]
    network_utilization_percent: Option<f64>,
    #[serde(default)]
    process_cpu_percent: Option<f64>,
    #[serde(default)]
    process_memory_mb: Option<i64>,
    #[serde(default)]
    agent_running: Option<i64>,
    #[serde(default)]
    agent_queued: Option<i64>,
    #[serde(default)]
    llm_in_flight: Option<i64>,
    #[serde(default)]
    llm_queue_depth: Option<i64>,
    #[serde(default)]
    llm_request_latency_ms: Option<f64>,
    #[serde(default)]
    llm_ttft_ms: Option<f64>,
    #[serde(default)]
    llm_inference_latency_ms: Option<f64>,
    #[serde(default)]
    agent_attribution: Option<Value>,
    #[serde(default)]
    process_attribution: Option<Value>,
    #[serde(default)]
    llm_queue_wait_ms: Option<f64>,
    #[serde(default)]
    llm_lease_duration_ms: Option<f64>,
    #[serde(default)]
    llm_tokens_per_second: Option<f64>,
    source: String,
}
fn valid_agent_attribution(value: &Value) -> bool {
    let Some(agents) = value.as_object() else {
        return false;
    };
    if agents.is_empty() || agents.len() > 32 {
        return false;
    }
    agents.iter().all(|(agent, metrics)| {
        if !bounded_text(agent, 64) {
            return false;
        }
        let Some(metrics) = metrics.as_object() else {
            return false;
        };
        let mut found_metric = false;
        for field in ["cpu_percent", "memory_mb", "vram_mb"] {
            if let Some(value) = metrics.get(field) {
                let Some(number) = value.as_f64() else {
                    return false;
                };
                if !number.is_finite() || number < 0.0 || (field == "cpu_percent" && number > 100.0)
                {
                    return false;
                }
                found_metric = true;
            }
        }
        found_metric
    })
}

fn valid_process_attribution(value: &Value) -> bool {
    let Some(processes) = value.as_object() else {
        return false;
    };
    if processes.is_empty() || processes.len() > 64 {
        return false;
    }
    processes.iter().all(|(key, metrics)| {
        if !bounded_text(key, 96) {
            return false;
        }
        let Some(metrics) = metrics.as_object() else {
            return false;
        };
        let Some(pid) = metrics.get("pid").and_then(Value::as_u64) else {
            return false;
        };
        if pid == 0 || pid > u32::MAX as u64 {
            return false;
        }
        for field in ["cpu_percent", "memory_mb", "vram_mb"] {
            if let Some(value) = metrics.get(field) {
                let Some(number) = value.as_f64() else {
                    return false;
                };
                if !number.is_finite() || number < 0.0 || (field == "cpu_percent" && number > 100.0)
                {
                    return false;
                }
            }
        }
        true
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSampleRecordCommand {
    pub id: String,
    pub project_id: String,
    pub sample: ResourceSampleInput,
    pub observed_at_unix: i64,
}

pub async fn record_resource_sample_in_transaction(
    connection: &mut SqliteConnection,
    command: &ResourceSampleRecordCommand,
) -> Result<Value, String> {
    let mut p = command.sample.clone();
    let project_id = &command.project_id;
    let id = &command.id;
    let now = command.observed_at_unix;
    let active_dispatches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_task_dispatches
         WHERE project_id=? AND status IN ('claimed','running')
           AND lease_expires_at_unix>=?",
    )
    .bind(project_id)
    .bind(now)
    .fetch_one(&mut *connection)
    .await
    .map_err(|error| format!("Resource dispatch count failed: {error}"))?;
    let planned_tasks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_tasks WHERE project_id=? AND status='planned'",
    )
    .bind(project_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(|error| format!("Resource task backlog count failed: {error}"))?;
    p.active_jobs = Some(active_dispatches);
    p.agent_running = Some(active_dispatches);
    p.agent_queued = Some(planned_tasks);

    let previous_sample = sqlx::query(
        "SELECT diagnosis_json,observed_at_unix FROM engineering_resource_samples
         WHERE project_id=? ORDER BY observed_at_unix DESC,id DESC LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| format!("Previous resource sample lookup failed: {error}"))?;
    let previous_diagnosis = previous_sample.as_ref().and_then(|row| {
        let observed_at: i64 = row.get("observed_at_unix");
        (now.saturating_sub(observed_at) <= 120)
            .then(|| row.get::<String, _>("diagnosis_json"))
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    });
    let previous_severity = previous_diagnosis.as_ref().and_then(|value| {
        value
            .get("status")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let previous_components = previous_diagnosis
        .as_ref()
        .and_then(|value| value.get("bottlenecks").and_then(Value::as_array))
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("component")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let diagnosis = apply_resource_hysteresis(
        previous_diagnosis.as_ref(),
        &p,
        diagnose_resource_sample(&p),
    );
    let current_severity = diagnosis
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let current_components = diagnosis
        .get("bottlenecks")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.get("component")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let diagnosis_changed = previous_severity.as_deref() != Some(current_severity)
        || previous_components != current_components;
    if diagnosis_changed
        && (current_severity != "normal"
            || matches!(previous_severity.as_deref(), Some("warning" | "critical")))
    {
        let event_severity = match current_severity {
            "critical" => "critical",
            "warning" => "warning",
            _ => "info",
        };
        sqlx::query(
            "INSERT INTO engineering_observability_events(
                id,project_id,component,event_type,severity,duration_ms,details_json,created_at_unix
             ) VALUES(?,?,'resource_intelligence','bottleneck_state_changed',?,NULL,?,?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(project_id)
        .bind(event_severity)
        .bind(
            json!({
                "previous_severity":previous_severity,
                "current_severity":current_severity,
                "previous_bottlenecks":previous_components,
                "current_bottlenecks":current_components,
                "diagnosis":diagnosis.clone()
            })
            .to_string(),
        )
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Resource diagnosis event append failed: {error}"))?;
    }
    sqlx::query("INSERT INTO engineering_resource_samples(
        id,project_id,cpu_percent,memory_percent,free_memory_mb,gpu_memory_percent,active_jobs,
        gpu_utilization_percent,gpu_memory_used_mb,gpu_memory_total_mb,
        disk_read_mb_s,disk_write_mb_s,disk_queue_length,disk_latency_ms,
        network_rx_mb_s,network_tx_mb_s,network_utilization_percent,
        process_cpu_percent,process_memory_mb,agent_running,agent_queued,
        llm_in_flight,llm_queue_depth,llm_request_latency_ms,llm_ttft_ms,llm_inference_latency_ms,
        llm_queue_wait_ms,llm_lease_duration_ms,llm_tokens_per_second,agent_attribution_json,process_attribution_json,
        diagnosis_json,source,observed_at_unix
    ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(id).bind(project_id).bind(p.cpu_percent).bind(p.memory_percent).bind(p.free_memory_mb)
        .bind(p.gpu_memory_percent).bind(p.active_jobs.unwrap_or(0))
        .bind(p.gpu_utilization_percent).bind(p.gpu_memory_used_mb).bind(p.gpu_memory_total_mb)
        .bind(p.disk_read_mb_s).bind(p.disk_write_mb_s).bind(p.disk_queue_length).bind(p.disk_latency_ms)
        .bind(p.network_rx_mb_s).bind(p.network_tx_mb_s).bind(p.network_utilization_percent)
        .bind(p.process_cpu_percent).bind(p.process_memory_mb).bind(p.agent_running).bind(p.agent_queued)
        .bind(p.llm_in_flight).bind(p.llm_queue_depth).bind(p.llm_request_latency_ms)
        .bind(p.llm_ttft_ms).bind(p.llm_inference_latency_ms)
        .bind(p.llm_queue_wait_ms).bind(p.llm_lease_duration_ms).bind(p.llm_tokens_per_second)
        .bind(p.agent_attribution.as_ref().map(Value::to_string))
        .bind(p.process_attribution.as_ref().map(Value::to_string))
        .bind(diagnosis.to_string()).bind(p.source.trim()).bind(now)
        .execute(&mut *connection).await
        .map_err(|error| format!("Resource sample insert failed: {error}"))?;
    sqlx::query("DELETE FROM engineering_resource_samples WHERE project_id=? AND (observed_at_unix<? OR id NOT IN (SELECT id FROM engineering_resource_samples WHERE project_id=? ORDER BY observed_at_unix DESC,id DESC LIMIT 1000))")
        .bind(project_id).bind(now.saturating_sub(7*24*60*60)).bind(project_id)
        .execute(&mut *connection).await
        .map_err(|error| format!("Resource sample retention failed: {error}"))?;
    Ok(json!({ "id": id, "observed_at_unix": now, "diagnosis": diagnosis }))
}

pub async fn record_resource_sample(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    Json(p): Json<ResourceSampleInput>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if !p.cpu_percent.is_finite()
        || !(0.0..=100.0).contains(&p.cpu_percent)
        || !p.memory_percent.is_finite()
        || !(0.0..=100.0).contains(&p.memory_percent)
        || p.free_memory_mb < 0
        || p.gpu_memory_percent
            .is_some_and(|v| !v.is_finite() || !(0.0..=100.0).contains(&v))
        || p.active_jobs.unwrap_or(0) < 0
        || p.gpu_utilization_percent
            .is_some_and(|v| !v.is_finite() || !(0.0..=100.0).contains(&v))
        || p.gpu_memory_used_mb.is_some_and(|v| v < 0)
        || p.gpu_memory_total_mb.is_some_and(|v| v < 0)
        || p.gpu_memory_used_mb
            .zip(p.gpu_memory_total_mb)
            .is_some_and(|(used, total)| used > total || total == 0)
        || [
            p.disk_read_mb_s,
            p.disk_write_mb_s,
            p.disk_queue_length,
            p.disk_latency_ms,
            p.network_rx_mb_s,
            p.network_tx_mb_s,
            p.process_cpu_percent,
            p.llm_request_latency_ms,
            p.llm_ttft_ms,
            p.llm_inference_latency_ms,
            p.llm_queue_wait_ms,
            p.llm_lease_duration_ms,
            p.llm_tokens_per_second,
        ]
        .into_iter()
        .flatten()
        .any(|v| !v.is_finite() || v < 0.0)
        || p.network_utilization_percent
            .is_some_and(|v| !v.is_finite() || !(0.0..=100.0).contains(&v))
        || [
            p.process_memory_mb,
            p.agent_running,
            p.agent_queued,
            p.llm_in_flight,
            p.llm_queue_depth,
        ]
        .into_iter()
        .flatten()
        .any(|v| v < 0)
        || p.agent_attribution
            .as_ref()
            .is_some_and(|value| !valid_agent_attribution(value))
        || p.process_attribution
            .as_ref()
            .is_some_and(|value| !valid_process_attribution(value))
        || !bounded_text(&p.source, 64)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid resource telemetry sample",
        ));
    }
    let id=Uuid::new_v4().to_string();
    let now=now_unix();
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Engineering Intelligence repository is unavailable"))?.agent;
        let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let active:i64=sqlx::query_scalar("SELECT COUNT(*) FROM agent.agent_task_dispatches WHERE project_id=$1 AND status IN ('claimed','running') AND lease_expires_at_unix >= $2")
            .bind(&project_id).bind(now).fetch_one(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let planned:i64=sqlx::query_scalar("SELECT COUNT(*) FROM agent.project_tasks WHERE project_id=$1 AND status='planned'")
            .bind(&project_id).fetch_one(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let mut sample=p.clone(); sample.active_jobs=Some(active); sample.agent_running=Some(active); sample.agent_queued=Some(planned);
        let previous=sqlx::query("SELECT metrics_json,observed_at_unix FROM agent.engineering_resource_samples WHERE project_id=$1 ORDER BY observed_at_unix DESC,id DESC LIMIT 1")
            .bind(&project_id).fetch_optional(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let previous_diagnosis=previous.as_ref().and_then(|r|{
            let at:i64=r.get("observed_at_unix");
            if now.saturating_sub(at)>120{return None;}
            r.get::<Value,_>("metrics_json").get("diagnosis").cloned()
        });
        let previous_severity=previous_diagnosis.as_ref().and_then(|v|v.get("status").and_then(Value::as_str).map(str::to_owned));
        let previous_components=previous_diagnosis.as_ref().and_then(|v|v.get("bottlenecks").and_then(Value::as_array))
            .map(|items|items.iter().filter_map(|v|v.get("component").and_then(Value::as_str).map(str::to_owned)).collect::<Vec<_>>()).unwrap_or_default();
        let diagnosis=apply_resource_hysteresis(previous_diagnosis.as_ref(),&sample,diagnose_resource_sample(&sample));
        let current_severity=diagnosis.get("status").and_then(Value::as_str).unwrap_or("unknown");
        let current_components=diagnosis.get("bottlenecks").and_then(Value::as_array)
            .map(|items|items.iter().filter_map(|v|v.get("component").and_then(Value::as_str).map(str::to_owned)).collect::<Vec<_>>()).unwrap_or_default();
        let changed=previous_severity.as_deref()!=Some(current_severity)||previous_components!=current_components;
        if changed&&(current_severity!="normal"||matches!(previous_severity.as_deref(),Some("warning"|"critical"))){
            let severity=match current_severity{"critical"=>"critical","warning"=>"warning",_=>"info"};
            sqlx::query("INSERT INTO agent.engineering_observability_events(id,project_id,component,event_type,severity,details_json,created_at_unix) VALUES($1,$2,'resource_intelligence','bottleneck_state_changed',$3,$4,$5)")
                .bind(Uuid::new_v4().to_string()).bind(&project_id).bind(severity)
                .bind(json!({"previous_severity":previous_severity,"current_severity":current_severity,"previous_bottlenecks":previous_components,"current_bottlenecks":current_components,"diagnosis":diagnosis.clone()}))
                .bind(now).execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        }
        let mut metrics=serde_json::to_value(&sample).map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if let Some(object)=metrics.as_object_mut(){object.insert("diagnosis".into(),diagnosis.clone());}
        sqlx::query("INSERT INTO agent.engineering_resource_samples(id,project_id,cpu_percent,memory_percent,free_memory_mb,gpu_memory_percent,active_jobs,metrics_json,source,observed_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(&id).bind(&project_id).bind(sample.cpu_percent).bind(sample.memory_percent).bind(sample.free_memory_mb)
            .bind(sample.gpu_memory_percent).bind(sample.active_jobs.unwrap_or(0)).bind(&metrics).bind(sample.source.trim()).bind(now)
            .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        sqlx::query("DELETE FROM agent.engineering_resource_samples WHERE project_id=$1 AND (observed_at_unix<$2 OR id NOT IN (SELECT id FROM agent.engineering_resource_samples WHERE project_id=$1 ORDER BY observed_at_unix DESC,id DESC LIMIT 1000))")
            .bind(&project_id).bind(now.saturating_sub(7*24*60*60)).execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let recent:Vec<Value>=sqlx::query_scalar("SELECT DISTINCT ON(project_id) metrics_json->'diagnosis' FROM agent.engineering_resource_samples WHERE observed_at_unix >= $1 AND metrics_json->'diagnosis'->>'status' IN ('normal','warning','critical') ORDER BY project_id,observed_at_unix DESC,id DESC")
            .bind(now.saturating_sub(120)).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let mut global_severity="normal";
        for value in recent{
            match value.get("status").and_then(Value::as_str){
                Some("critical")=>{global_severity="critical";break;}
                Some("warning")=>global_severity="warning",
                _=>{}
            }
        }
        if diagnosis.get("status").and_then(Value::as_str)==Some(global_severity){
            state.runtime_manager.set_resource_pressure(global_severity);
        }
        let critical_indexing_pressure=global_severity=="critical"
            &&(sample.cpu_percent>=98.0||sample.memory_percent>=95.0||sample.free_memory_mb<512);
        let sync_snapshot=state.sync_jobs.snapshot().map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,format!("Read Knowledge Sync state: {e}")))?;
        let mut indexing_control=json!({"action":"none","reason":"resource_pressure_below_indexing_pause_threshold"});
        if critical_indexing_pressure{
            if sync_snapshot.as_ref().is_some_and(|job|job.status=="running"&&!job.pause_requested){
                indexing_control=match state.sync_jobs.request_pause_for_resource_pressure(){
                    Ok(job)=>json!({"action":"pause_requested","reason":"critical_cpu_or_host_memory_pressure","effective_at":"next_durable_stage_boundary","job_id":job.job_id}),
                    Err(error)=>json!({"action":"not_applied","reason":error})
                };
            }else if sync_snapshot.as_ref().is_some_and(|job|job.status=="running"&&job.pause_requested){
                indexing_control=json!({"action":"pause_already_requested","reason":"existing_pause_request_preserved"});
            }else{
                indexing_control=json!({"action":"not_applied","reason":"no_running_knowledge_sync_job"});
            }
        }else if sync_snapshot.as_ref().is_some_and(|job|job.status=="paused"&&job.pause_reason.as_deref()==Some("resource_pressure")){
            indexing_control=json!({"action":"resume_required","reason":"resource_pressure_recovered","automatic_resume":false,"resume_endpoint":"/api/knowledge/sync/resume"});
        }
        return Ok(Json(json!({"id":id,"recorded":true,"observed_at_unix":now,"diagnosis":diagnosis,
            "indexing_control":indexing_control,"retention":{"max_age_days":7,"max_samples_per_project":1000},"storage":"postgresql"})));
    }
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = now.saturating_mul(1000).max(1);
    let task = crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.engineering_intelligence".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: "engineering.resource_sample.record".into(),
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
    let command = ResourceSampleRecordCommand {
        id: id.clone(),
        project_id: project_id.clone(),
        sample: p.clone(),
        observed_at_unix: now,
    };
    let ticket = state
        .agent_writer
        .submit_resource_sample_record_task(&task, command)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let result = ticket
        .wait()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Resource sample Writer result is missing",
        )
    })?;
    let recorded = serde_json::from_str::<Value>(payload)
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let diagnosis = recorded.get("diagnosis").cloned().unwrap_or(json!({}));

    // Runtime admission is host-wide. Use the worst fresh diagnosis across
    // projects so a low-pressure sample from another project cannot clear a
    // critical host-level limit.
    let recent_diagnoses: Vec<String> = sqlx::query_scalar(
        "SELECT sample.diagnosis_json FROM engineering_resource_samples sample
         WHERE sample.observed_at_unix>=?
           AND json_extract(sample.diagnosis_json,'$.status') IN ('normal','warning','critical')
           AND sample.id=(
             SELECT latest.id FROM engineering_resource_samples latest
             WHERE latest.project_id=sample.project_id
               AND latest.observed_at_unix>=?
               AND json_extract(latest.diagnosis_json,'$.status') IN ('normal','warning','critical')
             ORDER BY latest.observed_at_unix DESC,latest.id DESC LIMIT 1
           )
         ORDER BY sample.project_id LIMIT 100",
    )
    .bind(now.saturating_sub(120))
    .bind(now.saturating_sub(120))
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut global_severity = "normal";
    for raw in recent_diagnoses {
        let status = serde_json::from_str::<Value>(&raw).ok().and_then(|value| {
            value
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        if status.as_deref() == Some("critical") {
            global_severity = "critical";
            break;
        }
        if status.as_deref() == Some("warning") {
            global_severity = "warning";
        }
    }
    // Only refresh the local pressure TTL when this sample itself is the
    // current host-wide severity. A healthy/partial sample from another project
    // must not keep an older project's pressure alive indefinitely.
    if diagnosis.get("status").and_then(Value::as_str) == Some(global_severity) {
        state.runtime_manager.set_resource_pressure(global_severity);
    }
    // Knowledge indexing has durable pause points after extraction, embedding,
    // and before retriever activation. Pause only for critical CPU/RAM pressure;
    // do not pause for GPU-only pressure or terminate an in-flight stage.
    let critical_indexing_pressure = global_severity == "critical"
        && (p.cpu_percent >= 98.0 || p.memory_percent >= 95.0 || p.free_memory_mb < 512);
    let sync_job_snapshot = state.sync_jobs.snapshot().map_err(|error| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Read Knowledge Sync state: {error}"),
        )
    })?;
    let mut indexing_control = json!({
        "action":"none",
        "reason":"resource_pressure_below_indexing_pause_threshold"
    });
    if critical_indexing_pressure {
        if sync_job_snapshot
            .as_ref()
            .is_some_and(|job| job.status == "running" && !job.pause_requested)
        {
            match state.sync_jobs.request_pause_for_resource_pressure() {
                Ok(job) => {
                    indexing_control = json!({
                        "action":"pause_requested",
                        "reason":"critical_cpu_or_host_memory_pressure",
                        "effective_at":"next_durable_stage_boundary",
                        "job_id":job.job_id
                    });
                }
                Err(error) => indexing_control = json!({"action":"not_applied","reason":error}),
            }
        } else if sync_job_snapshot
            .as_ref()
            .is_some_and(|job| job.status == "running" && job.pause_requested)
        {
            indexing_control = json!({
                "action":"pause_already_requested",
                "reason":"existing_pause_request_preserved"
            });
        } else {
            indexing_control = json!({
                "action":"not_applied",
                "reason":"no_running_knowledge_sync_job"
            });
        }
    } else if sync_job_snapshot.as_ref().is_some_and(|job| {
        job.status == "paused" && job.pause_reason.as_deref() == Some("resource_pressure")
    }) {
        indexing_control = json!({
            "action":"resume_required",
            "reason":"resource_pressure_recovered",
            "automatic_resume":false,
            "resume_endpoint":"/api/knowledge/sync/resume"
        });
    }

    Ok(Json(json!({
        "id":id,"recorded":true,"observed_at_unix":now,
        "diagnosis":diagnosis,
        "indexing_control":indexing_control,
        "retention":{"max_age_days":7,"max_samples_per_project":1000}
    })))
}
/// Keep an existing pressure decision until the corresponding signal falls
/// below a lower release threshold. Missing corroborating metrics fail closed.
fn resource_component_below_release(component: &str, p: &ResourceSampleInput) -> bool {
    let workload_active = p.active_jobs.unwrap_or(0) > 0
        || p.agent_queued.unwrap_or(0) > 0
        || p.llm_in_flight.unwrap_or(0) > 0
        || p.llm_queue_depth.unwrap_or(0) > 0;
    match component {
        "cpu_saturation" => {
            workload_active
                && (p.cpu_percent >= 85.0
                    || p.process_cpu_percent.is_some_and(|value| value >= 75.0))
        }
        "host_memory_pressure" => p.memory_percent >= 88.0 || p.free_memory_mb < 1280,
        "gpu_vram_pressure" => p.gpu_memory_percent.is_none_or(|value| value >= 85.0),
        "gpu_compute_saturation" => {
            workload_active && p.gpu_utilization_percent.is_none_or(|value| value >= 90.0)
        }
        "disk_io_contention" => {
            p.disk_queue_length.is_none_or(|value| value >= 3.0)
                && p.disk_latency_ms.is_none_or(|value| value >= 18.0)
        }
        "network_or_remote_runtime_path_pressure_suspected" => {
            p.network_utilization_percent
                .is_none_or(|value| value >= 75.0)
                && p.llm_lease_duration_ms.is_none_or(|value| value >= 2400.0)
        }
        "llm_queue_congestion" => {
            p.llm_queue_depth.is_none_or(|value| value > 0)
                && p.llm_queue_wait_ms.is_none_or(|value| value >= 750.0)
        }
        _ => false,
    }
}

fn apply_resource_hysteresis(
    previous: Option<&Value>,
    sample: &ResourceSampleInput,
    mut current: Value,
) -> Value {
    let Some(previous) = previous else {
        return current;
    };
    let previous_status = previous
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if !matches!(previous_status, "warning" | "critical") {
        return current;
    }
    let current_status = current
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let previous_findings = previous.get("bottlenecks").and_then(Value::as_array);
    let current_findings = current
        .get("bottlenecks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut retained = Vec::new();
    let mut retain_previous_critical = false;
    let mut merged = current_findings;
    for finding in previous_findings.into_iter().flatten() {
        let component = finding
            .get("component")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !resource_component_below_release(component, sample) {
            continue;
        }
        if finding.get("severity").and_then(Value::as_str) == Some("critical") {
            retain_previous_critical = true;
        }
        if let Some(existing) = merged
            .iter_mut()
            .find(|item| item.get("component").and_then(Value::as_str) == Some(component))
        {
            if finding.get("severity").and_then(Value::as_str) == Some("critical") {
                existing["severity"] = json!("critical");
            }
        } else {
            retained.push(finding.clone());
        }
    }
    if retained.is_empty() && !retain_previous_critical {
        return current;
    }
    let mut actions = current
        .get("recommended_actions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for finding in retained {
        let component = finding
            .get("component")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let action = match component {
            "cpu_saturation" => Some("reduce_agent_dispatch_parallelism"),
            "host_memory_pressure" => Some("defer_memory_intensive_agents_and_reduce_batch_sizes"),
            "gpu_vram_pressure" => {
                Some("serialize_gpu_work_and_consider_smaller_context_or_offload")
            }
            "gpu_compute_saturation" => Some("limit_llm_in_flight_requests"),
            "disk_io_contention" => Some("throttle_indexing_and_asset_io"),
            "network_or_remote_runtime_path_pressure_suspected" => {
                Some("reduce_remote_runtime_concurrency_and_apply_backoff")
            }
            "llm_queue_congestion" => Some("apply_llm_admission_control"),
            _ => None,
        };
        if let Some(action) = action {
            if !actions.iter().any(|value| value.as_str() == Some(action)) {
                actions.push(json!(action));
            }
        }
        merged.push(finding);
    }
    current["status"] = json!(if previous_status == "critical" && retain_previous_critical
        || current_status == "critical"
    {
        "critical"
    } else {
        "warning"
    });
    current["bottlenecks"] = Value::Array(merged);
    current["recommended_actions"] = Value::Array(actions);
    current["hysteresis"] = json!({
        "active":true,
        "reason":"pressure_retained_until_release_threshold",
        "previous_status":previous_status
    });
    current
}

/// Conservative rule-based diagnosis. Missing metrics remain unknown and
/// never count as healthy. A suspected bottleneck requires corroborating signals.
fn diagnose_resource_sample(p: &ResourceSampleInput) -> Value {
    let mut findings: Vec<Value> = Vec::new();
    let mut severity = "normal";
    let mut actions: Vec<&str> = Vec::new();
    let mut add = |name: &str, level: &str, evidence: Value, action: &'static str| {
        if level == "critical" {
            severity = "critical";
        } else if level == "warning" && severity != "critical" {
            severity = "warning";
        }
        findings.push(json!({"component":name,"severity":level,"evidence":evidence}));
        if !actions.contains(&action) {
            actions.push(action);
        }
    };

    let host_cpu_pressure = p.cpu_percent >= 90.0;
    let crai_process_cpu_pressure = p.process_cpu_percent.is_some_and(|value| value >= 80.0);
    if (host_cpu_pressure || crai_process_cpu_pressure)
        && (p.agent_queued.unwrap_or(0) > 0
            || p.active_jobs.unwrap_or(0) > 0
            || p.llm_in_flight.unwrap_or(0) > 0)
    {
        let level =
            if p.cpu_percent >= 97.0 || p.process_cpu_percent.is_some_and(|value| value >= 95.0) {
                "critical"
            } else {
                "warning"
            };
        add(
            "cpu_saturation",
            level,
            json!({
                "cpu_percent":p.cpu_percent,
                "process_cpu_percent":p.process_cpu_percent,
                "agent_queued":p.agent_queued,
                "active_jobs":p.active_jobs,
                "llm_in_flight":p.llm_in_flight
            }),
            "reduce_agent_dispatch_parallelism",
        );
    }
    if p.memory_percent >= 92.0 || p.free_memory_mb < 1024 {
        let level = if p.memory_percent >= 97.0 || p.free_memory_mb < 512 {
            "critical"
        } else {
            "warning"
        };
        add(
            "host_memory_pressure",
            level,
            json!({"memory_percent":p.memory_percent,"free_memory_mb":p.free_memory_mb}),
            "defer_memory_intensive_agents_and_reduce_batch_sizes",
        );
    }
    if p.gpu_memory_percent.is_some_and(|v| v >= 90.0) {
        let used = p.gpu_memory_used_mb;
        let total = p.gpu_memory_total_mb;
        let level = if p.gpu_memory_percent.unwrap_or(0.0) >= 97.0 {
            "critical"
        } else {
            "warning"
        };
        add(
            "gpu_vram_pressure",
            level,
            json!({"gpu_memory_percent":p.gpu_memory_percent,"gpu_memory_used_mb":used,"gpu_memory_total_mb":total}),
            "serialize_gpu_work_and_consider_smaller_context_or_offload",
        );
    }
    if p.gpu_utilization_percent.is_some_and(|v| v >= 95.0)
        && (p.llm_in_flight.unwrap_or(0) > 0 || p.llm_queue_depth.unwrap_or(0) > 0)
    {
        add(
            "gpu_compute_saturation",
            "warning",
            json!({"gpu_utilization_percent":p.gpu_utilization_percent,"llm_in_flight":p.llm_in_flight,"llm_queue_depth":p.llm_queue_depth}),
            "limit_llm_in_flight_requests",
        );
    }
    if p.disk_queue_length.is_some_and(|v| v >= 4.0) && p.disk_latency_ms.is_some_and(|v| v >= 25.0)
    {
        let level = if p.disk_queue_length.unwrap_or(0.0) >= 8.0
            && p.disk_latency_ms.unwrap_or(0.0) >= 50.0
        {
            "critical"
        } else {
            "warning"
        };
        add(
            "disk_io_contention",
            level,
            json!({"disk_queue_length":p.disk_queue_length,"disk_latency_ms":p.disk_latency_ms,"disk_read_mb_s":p.disk_read_mb_s,"disk_write_mb_s":p.disk_write_mb_s}),
            "throttle_indexing_and_asset_io",
        );
    }
    if p.network_utilization_percent.is_some_and(|v| v >= 85.0)
        && p.llm_lease_duration_ms.is_some_and(|v| v >= 3000.0)
    {
        let level = if p.network_utilization_percent.unwrap_or(0.0) >= 95.0
            && p.llm_lease_duration_ms.unwrap_or(0.0) >= 10000.0
        {
            "critical"
        } else {
            "warning"
        };
        add(
            "network_or_remote_runtime_path_pressure_suspected",
            level,
            json!({"network_utilization_percent":p.network_utilization_percent,"llm_runtime_lease_duration_ms":p.llm_lease_duration_ms}),
            "reduce_remote_runtime_concurrency_and_apply_backoff",
        );
    }
    if p.llm_queue_depth.unwrap_or(0) > 0 && p.llm_queue_wait_ms.is_some_and(|v| v >= 1000.0) {
        let level = if p.llm_queue_depth.unwrap_or(0) >= 4
            && p.llm_queue_wait_ms.unwrap_or(0.0) >= 5000.0
        {
            "critical"
        } else {
            "warning"
        };
        add(
            "llm_queue_congestion",
            level,
            json!({
                "llm_queue_depth":p.llm_queue_depth,
                "llm_queue_wait_ms":p.llm_queue_wait_ms,
                "llm_request_latency_ms":p.llm_request_latency_ms,
                "llm_ttft_ms":p.llm_ttft_ms,
                "llm_inference_latency_ms":p.llm_inference_latency_ms,
                "llm_tokens_per_second":p.llm_tokens_per_second
            }),
            "apply_llm_admission_control",
        );
    }

    let mut unknown_domains: Vec<&str> = Vec::new();
    if p.gpu_memory_percent.is_none() || p.gpu_utilization_percent.is_none() {
        unknown_domains.push("gpu");
    }
    if p.disk_queue_length.is_none()
        || (p.disk_queue_length.is_some_and(|queue| queue >= 4.0) && p.disk_latency_ms.is_none())
    {
        unknown_domains.push("disk");
    }
    if p.network_utilization_percent.is_none() {
        unknown_domains.push("network");
    }
    if p.llm_in_flight.is_none() || p.llm_queue_depth.is_none() || p.llm_queue_wait_ms.is_none() {
        unknown_domains.push("llm_admission");
    }
    if p.process_cpu_percent.is_none() || p.process_memory_mb.is_none() {
        unknown_domains.push("process_attribution");
    }
    if p.process_attribution.is_none() {
        unknown_domains.push("per_process_attribution");
    }
    if p.agent_running.is_none() || p.agent_queued.is_none() {
        unknown_domains.push("agent_backlog");
    }
    if findings.is_empty() && !unknown_domains.is_empty() {
        severity = "partial";
    }
    let confidence = if findings.is_empty() {
        0.0
    } else if findings.iter().any(|f| {
        f["component"] == "llm_queue_congestion"
            || f["component"] == "disk_io_contention"
            || f["component"] == "network_or_remote_runtime_path_pressure_suspected"
    }) {
        0.85
    } else {
        0.75
    };
    json!({
        "status":severity,
        "bottlenecks":findings,
        "recommended_actions":actions,
        "unknown_domains":unknown_domains,
        "confidence":confidence,
        "diagnostic_policy":"crai-resource-rules-v1",
        "limitations":[
            "Rule-based diagnosis is a hypothesis, not causal proof",
            "Missing metrics are unknown and are not interpreted as zero",
            "GPU and network counters may include processes unrelated to CRAI",
            "Network plus runtime lease duration is only a suspected remote-path bottleneck, not proof of network causality",
            "LLM inference latency and tokens-per-second require runtime/provider instrumentation"
        ]
    })
}

fn resource_capacity(
    requested: usize,
    policy_max: usize,
    sample: Option<(f64, f64, i64, Option<f64>, i64)>,
    thresholds: (f64, f64, f64, i64),
    now: i64,
    sample_time: Option<i64>,
) -> (usize, &'static str) {
    let base = requested.min(policy_max).min(4);
    let Some(sample) = sample else {
        return (base, "no_telemetry_policy_cap_only");
    };
    if sample_time.is_none_or(|t| now.saturating_sub(t) > 120 || t > now + 30) {
        return (base, "telemetry_stale_policy_cap_only");
    }
    let (cpu, memory, free, gpu, _active) = sample;
    let (cpu_limit, memory_limit, gpu_limit, min_free) = thresholds;
    let critical =
        cpu >= 95.0 || memory >= 97.0 || free < min_free / 2 || gpu.is_some_and(|v| v >= 98.0);
    let pressure = cpu >= cpu_limit
        || memory >= memory_limit
        || free < min_free
        || gpu.is_some_and(|v| v >= gpu_limit);
    if critical {
        (1, "critical_resource_pressure")
    } else if pressure {
        (
            base.min(base.div_ceil(2).max(1)),
            "resource_pressure_throttled",
        )
    } else {
        (base, "resources_within_policy")
    }
}
pub async fn effective_parallelism(
    pool: SqlitePool,
    project_id: String,
    requested: usize,
    now: i64,
) -> Result<(usize, &'static str), sqlx::Error> {
    let mut connection = pool.acquire().await?;
    let policy=sqlx::query("SELECT max_parallelism,cpu_threshold_percent,memory_threshold_percent,gpu_memory_threshold_percent,min_free_memory_mb FROM engineering_resource_policies WHERE project_id=?")
        .bind(project_id.clone()).fetch_optional(&mut *connection).await?;
    let Some(policy) = policy else {
        let latest = sqlx::query(
            "SELECT observed_at_unix,diagnosis_json FROM engineering_resource_samples
             WHERE project_id=?
               AND json_extract(diagnosis_json,'$.status') IN ('normal','warning','critical')
             ORDER BY observed_at_unix DESC,id DESC LIMIT 1",
        )
        .bind(project_id.clone())
        .fetch_optional(&mut *connection)
        .await?;
        if let Some(row) = latest {
            let observed: i64 = row.get("observed_at_unix");
            let fresh = now.saturating_sub(observed) <= 120 && observed <= now + 30;
            if fresh {
                let diagnosis =
                    serde_json::from_str::<Value>(&row.get::<String, _>("diagnosis_json"))
                        .unwrap_or(Value::Null);
                match diagnosis.get("status").and_then(Value::as_str) {
                    Some("critical") => return Ok((1, "critical_resource_bottleneck")),
                    Some("warning") => {
                        let base = requested.min(4);
                        return Ok((
                            base.min(base.div_ceil(2).max(1)),
                            "resource_bottleneck_throttled",
                        ));
                    }
                    _ => {}
                }
            }
        }
        return Ok((requested.min(4), "resource_policy_not_configured"));
    };
    let latest=sqlx::query("SELECT cpu_percent,memory_percent,free_memory_mb,gpu_memory_percent,active_jobs,observed_at_unix FROM engineering_resource_samples WHERE project_id=? ORDER BY observed_at_unix DESC,id DESC LIMIT 1")
        .bind(project_id.clone()).fetch_optional(&mut *connection).await?;
    let sample = latest.as_ref().map(|r| {
        (
            r.get("cpu_percent"),
            r.get("memory_percent"),
            r.get("free_memory_mb"),
            r.get("gpu_memory_percent"),
            r.get("active_jobs"),
        )
    });
    let sample_time = latest.as_ref().map(|r| r.get("observed_at_unix"));
    let (base_capacity, base_reason) = resource_capacity(
        requested,
        policy.get::<i64, _>("max_parallelism").max(1) as usize,
        sample,
        (
            policy.get("cpu_threshold_percent"),
            policy.get("memory_threshold_percent"),
            policy.get("gpu_memory_threshold_percent"),
            policy.get("min_free_memory_mb"),
        ),
        now,
        sample_time,
    );
    let diagnosis_latest = sqlx::query(
        "SELECT observed_at_unix,diagnosis_json FROM engineering_resource_samples
         WHERE project_id=?
           AND json_extract(diagnosis_json,'$.status') IN ('normal','warning','critical')
         ORDER BY observed_at_unix DESC,id DESC LIMIT 1",
    )
    .bind(project_id.clone())
    .fetch_optional(&mut *connection)
    .await?;
    let diagnosis_time = diagnosis_latest
        .as_ref()
        .map(|row| row.get::<i64, _>("observed_at_unix"));
    let diagnosis_fresh =
        diagnosis_time.is_some_and(|t| now.saturating_sub(t) <= 120 && t <= now + 30);
    let diagnosis = diagnosis_latest.as_ref().and_then(|row| {
        serde_json::from_str::<Value>(&row.get::<String, _>("diagnosis_json")).ok()
    });
    if diagnosis_fresh
        && diagnosis
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            == Some("critical")
    {
        return Ok((1, "critical_resource_bottleneck"));
    }
    if diagnosis_fresh
        && diagnosis
            .as_ref()
            .and_then(|v| v.get("status"))
            .and_then(Value::as_str)
            == Some("warning")
    {
        let policy_limit = requested
            .min(policy.get::<i64, _>("max_parallelism").max(1) as usize)
            .min(4);
        let diagnosis_limit = policy_limit.div_ceil(2).max(1);
        return Ok((
            base_capacity.min(diagnosis_limit),
            "resource_bottleneck_throttled",
        ));
    }
    Ok((base_capacity, base_reason))
}
pub async fn get_resource_samples(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Engineering Intelligence repository is unavailable"))?.agent;
        let rows=sqlx::query("SELECT id,observed_at_unix,cpu_percent,memory_percent,free_memory_mb,gpu_memory_percent,active_jobs,metrics_json,source FROM agent.engineering_resource_samples WHERE project_id=$1 ORDER BY observed_at_unix DESC,id DESC LIMIT 300")
            .bind(&project_id).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let samples:Vec<Value>=rows.into_iter().rev().map(|r|{
            let metrics:Value=r.get("metrics_json");
            let get=|key:&str|metrics.get(key).cloned().unwrap_or(Value::Null);
            json!({"id":r.get::<String,_>("id"),"observed_at_unix":r.get::<i64,_>("observed_at_unix"),
                "cpu_percent":r.get::<f64,_>("cpu_percent"),"memory_percent":r.get::<f64,_>("memory_percent"),
                "free_memory_mb":r.get::<i64,_>("free_memory_mb"),"gpu_memory_percent":r.get::<Option<f64>,_>("gpu_memory_percent"),
                "active_jobs":r.get::<i64,_>("active_jobs"),"source":r.get::<String,_>("source"),
                "gpu_utilization_percent":get("gpu_utilization_percent"),"gpu_memory_used_mb":get("gpu_memory_used_mb"),
                "gpu_memory_total_mb":get("gpu_memory_total_mb"),"disk_read_mb_s":get("disk_read_mb_s"),
                "disk_write_mb_s":get("disk_write_mb_s"),"disk_queue_length":get("disk_queue_length"),
                "disk_latency_ms":get("disk_latency_ms"),"network_rx_mb_s":get("network_rx_mb_s"),
                "network_tx_mb_s":get("network_tx_mb_s"),"network_utilization_percent":get("network_utilization_percent"),
                "process_cpu_percent":get("process_cpu_percent"),"process_memory_mb":get("process_memory_mb"),
                "agent_running":get("agent_running"),"agent_queued":get("agent_queued"),"llm_in_flight":get("llm_in_flight"),
                "llm_queue_depth":get("llm_queue_depth"),"llm_queue_wait_ms":get("llm_queue_wait_ms"),
                "llm_lease_duration_ms":get("llm_lease_duration_ms"),"llm_request_latency_ms":get("llm_request_latency_ms"),
                "llm_ttft_ms":get("llm_ttft_ms"),"llm_inference_latency_ms":get("llm_inference_latency_ms"),
                "llm_tokens_per_second":get("llm_tokens_per_second"),"agent_attribution":get("agent_attribution"),
                "diagnosis":get("diagnosis")})
        }).collect();
        return Ok(Json(json!({"project_id":project_id,"samples":samples,"storage":"postgresql"})));
    }
    let rows = sqlx::query(
        "SELECT * FROM (
            SELECT * FROM engineering_resource_samples
            WHERE project_id=?
            ORDER BY observed_at_unix DESC,id DESC
            LIMIT 300
         ) ORDER BY observed_at_unix ASC,id ASC",
    )
    .bind(project_id.clone())
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let samples = rows.into_iter().map(|row| {
        let raw: String = row.try_get("diagnosis_json").unwrap_or_else(|_| "{}".into());
        let diagnosis = serde_json::from_str::<Value>(&raw)
            .unwrap_or(json!({"status":"unknown","bottlenecks":[],"recommended_actions":[]}));
        json!({
            "id":row.get::<String,_>("id"),
            "observed_at_unix":row.get::<i64,_>("observed_at_unix"),
            "cpu_percent":row.get::<f64,_>("cpu_percent"),
            "memory_percent":row.get::<f64,_>("memory_percent"),
            "free_memory_mb":row.get::<i64,_>("free_memory_mb"),
            "gpu_utilization_percent":row.try_get::<Option<f64>,_>("gpu_utilization_percent").unwrap_or(None),
            "gpu_memory_percent":row.get::<Option<f64>,_>("gpu_memory_percent"),
            "gpu_memory_used_mb":row.try_get::<Option<i64>,_>("gpu_memory_used_mb").unwrap_or(None),
            "gpu_memory_total_mb":row.try_get::<Option<i64>,_>("gpu_memory_total_mb").unwrap_or(None),
            "disk_read_mb_s":row.try_get::<Option<f64>,_>("disk_read_mb_s").unwrap_or(None),
            "disk_write_mb_s":row.try_get::<Option<f64>,_>("disk_write_mb_s").unwrap_or(None),
            "disk_queue_length":row.try_get::<Option<f64>,_>("disk_queue_length").unwrap_or(None),
            "disk_latency_ms":row.try_get::<Option<f64>,_>("disk_latency_ms").unwrap_or(None),
            "network_rx_mb_s":row.try_get::<Option<f64>,_>("network_rx_mb_s").unwrap_or(None),
            "network_tx_mb_s":row.try_get::<Option<f64>,_>("network_tx_mb_s").unwrap_or(None),
            "network_utilization_percent":row.try_get::<Option<f64>,_>("network_utilization_percent").unwrap_or(None),
            "process_cpu_percent":row.try_get::<Option<f64>,_>("process_cpu_percent").unwrap_or(None),
            "process_memory_mb":row.try_get::<Option<i64>,_>("process_memory_mb").unwrap_or(None),
            "agent_running":row.try_get::<Option<i64>,_>("agent_running").unwrap_or(None),
            "agent_queued":row.try_get::<Option<i64>,_>("agent_queued").unwrap_or(None),
            "llm_in_flight":row.try_get::<Option<i64>,_>("llm_in_flight").unwrap_or(None),
            "llm_queue_depth":row.try_get::<Option<i64>,_>("llm_queue_depth").unwrap_or(None),
            "llm_queue_wait_ms":row.try_get::<Option<f64>,_>("llm_queue_wait_ms").unwrap_or(None),
            "llm_lease_duration_ms":row.try_get::<Option<f64>,_>("llm_lease_duration_ms").unwrap_or(None),
            "llm_request_latency_ms":row.try_get::<Option<f64>,_>("llm_request_latency_ms").unwrap_or(None),
            "llm_ttft_ms":row.try_get::<Option<f64>,_>("llm_ttft_ms").unwrap_or(None),
            "llm_inference_latency_ms":row.try_get::<Option<f64>,_>("llm_inference_latency_ms").unwrap_or(None),
            "llm_tokens_per_second":row.try_get::<Option<f64>,_>("llm_tokens_per_second").unwrap_or(None),
            "agent_attribution":row.try_get::<Option<String>,_>("agent_attribution_json").unwrap_or(None)
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
            "active_jobs":row.get::<i64,_>("active_jobs"),
            "source":row.get::<String,_>("source"),
            "diagnosis":diagnosis
        })
    }).collect::<Vec<_>>();
    Ok(Json(json!({
        "project_id":project_id,
        "sample_count":samples.len(),
        "limit":300,
        "samples":samples,
        "retention":{"max_age_days":7,"max_samples_per_project":1000}
    })))
}

pub(crate) struct LlmRuntimeMetricsInput {
    pub(crate) project_id: String,
    pub(crate) model_id: Option<String>,
    pub(crate) request_latency_ms: Option<f64>,
    pub(crate) inference_latency_ms: Option<f64>,
    pub(crate) ttft_ms: Option<f64>,
    pub(crate) tokens_per_second: Option<f64>,
    pub(crate) completion_tokens: Option<i64>,
    pub(crate) queue_wait_ms: Option<f64>,
    pub(crate) agent_role: Option<String>,
    pub(crate) task_id: Option<String>,
    pub(crate) dispatch_id: Option<String>,
}

pub async fn record_llm_runtime_metrics_queued(
    writer: crate::sqlite_writer::SqliteWriteQueue,
    input: LlmRuntimeMetricsInput,
) -> Result<(), String> {
    let LlmRuntimeMetricsInput {
        project_id,
        model_id,
        request_latency_ms,
        inference_latency_ms,
        ttft_ms,
        tokens_per_second,
        completion_tokens,
        queue_wait_ms,
        agent_role,
        task_id,
        dispatch_id,
    } = input;
    let metrics = [
        request_latency_ms,
        inference_latency_ms,
        ttft_ms,
        tokens_per_second,
        queue_wait_ms,
    ];
    if metrics
        .into_iter()
        .flatten()
        .any(|value| !value.is_finite() || value < 0.0)
        || completion_tokens.is_some_and(|value| value < 0)
    {
        return Err("Invalid LLM runtime telemetry".into());
    }
    let now = now_unix();
    let id = Uuid::new_v4().to_string();
    writer.execute(
        "engineering.llm_request_metrics.record",
        vec![
            crate::sqlite_writer::WriteStatement::new(
                "INSERT INTO engineering_llm_request_metrics(
                    id,project_id,model_id,request_latency_ms,inference_latency_ms,
                    ttft_ms,tokens_per_second,completion_tokens,queue_wait_ms,agent_role,task_id,dispatch_id,observed_at_unix
                 ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(id),
                    crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                    model_id.map(|value| crate::sqlite_writer::SqliteValue::Text(
                        value.chars().take(128).collect::<String>()
                    )).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    request_latency_ms.map(crate::sqlite_writer::SqliteValue::Real)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    inference_latency_ms.map(crate::sqlite_writer::SqliteValue::Real)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    ttft_ms.map(crate::sqlite_writer::SqliteValue::Real)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    tokens_per_second.map(crate::sqlite_writer::SqliteValue::Real)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    completion_tokens.map(crate::sqlite_writer::SqliteValue::Integer)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    queue_wait_ms.map(crate::sqlite_writer::SqliteValue::Real)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    agent_role.map(|value| crate::sqlite_writer::SqliteValue::Text(
                        value.chars().take(64).collect::<String>()
                    )).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    task_id.map(|value| crate::sqlite_writer::SqliteValue::Text(
                        value.chars().take(128).collect::<String>()
                    )).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    dispatch_id.map(|value| crate::sqlite_writer::SqliteValue::Text(
                        value.chars().take(128).collect::<String>()
                    )).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                ],
            ).expect_rows_affected(1),
            crate::sqlite_writer::WriteStatement::new(
                "DELETE FROM engineering_llm_request_metrics
                 WHERE project_id=? AND (
                    observed_at_unix<?
                    OR id NOT IN (
                        SELECT id FROM engineering_llm_request_metrics
                        WHERE project_id=? ORDER BY observed_at_unix DESC,id DESC LIMIT 1000
                    )
                 )",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                    crate::sqlite_writer::SqliteValue::Integer(now.saturating_sub(7 * 24 * 60 * 60)),
                    crate::sqlite_writer::SqliteValue::Text(project_id),
                ],
            ),
        ],
    ).await.map_err(|error| format!("LLM runtime telemetry Writer transaction failed: {error}"))?;
    Ok(())
}

pub async fn record_llm_runtime_metrics_postgres(
    pool:&PgPool,input:LlmRuntimeMetricsInput
)->Result<(),String>{
    let metrics=[input.request_latency_ms,input.inference_latency_ms,input.ttft_ms,input.tokens_per_second,input.queue_wait_ms];
    if metrics.into_iter().flatten().any(|value|!value.is_finite()||value<0.0)||input.completion_tokens.is_some_and(|value|value<0){
        return Err("Invalid LLM runtime telemetry".into());
    }
    let now=now_unix();let id=Uuid::new_v4().to_string();
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    sqlx::query("INSERT INTO agent.engineering_llm_request_metrics(id,project_id,model_id,request_latency_ms,inference_latency_ms,ttft_ms,tokens_per_second,completion_tokens,queue_wait_ms,agent_role,task_id,dispatch_id,observed_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)")
        .bind(id).bind(&input.project_id).bind(input.model_id.map(|v|v.chars().take(128).collect::<String>()))
        .bind(input.request_latency_ms).bind(input.inference_latency_ms).bind(input.ttft_ms).bind(input.tokens_per_second)
        .bind(input.completion_tokens).bind(input.queue_wait_ms).bind(input.agent_role.map(|v|v.chars().take(64).collect::<String>()))
        .bind(input.task_id.map(|v|v.chars().take(128).collect::<String>()))
        .bind(input.dispatch_id.map(|v|v.chars().take(128).collect::<String>())).bind(now)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    sqlx::query("DELETE FROM agent.engineering_llm_request_metrics WHERE project_id=$1 AND (observed_at_unix<$2 OR id NOT IN(SELECT id FROM agent.engineering_llm_request_metrics WHERE project_id=$1 ORDER BY observed_at_unix DESC,id DESC LIMIT 1000))")
        .bind(&input.project_id).bind(now.saturating_sub(7*24*60*60)).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)] // Test helper mirrors the LLM telemetry record fields.
pub async fn record_llm_runtime_metrics(
    pool: SqlitePool,
    project_id: String,
    model_id: Option<String>,
    request_latency_ms: Option<f64>,
    inference_latency_ms: Option<f64>,
    ttft_ms: Option<f64>,
    tokens_per_second: Option<f64>,
    completion_tokens: Option<i64>,
    queue_wait_ms: Option<f64>,
    agent_role: Option<String>,
    task_id: Option<String>,
    dispatch_id: Option<String>,
) -> Result<(), String> {
    let writer = crate::sqlite_writer::SqliteWriteQueue::start(pool, "llm-metrics-test")
        .await
        .map_err(|error| error.to_string())?;
    let result = record_llm_runtime_metrics_queued(
        writer.clone(),
        LlmRuntimeMetricsInput {
            project_id,
            model_id,
            request_latency_ms,
            inference_latency_ms,
            ttft_ms,
            tokens_per_second,
            completion_tokens,
            queue_wait_ms,
            agent_role,
            task_id,
            dispatch_id,
        },
    )
    .await;
    let shutdown = writer.shutdown().await;
    if let Err(error) = shutdown {
        return Err(match result {
            Ok(()) => format!("LLM metrics Writer shutdown failed: {error}"),
            Err(operation_error) => format!("{operation_error}; Writer shutdown failed: {error}"),
        });
    }
    result
}

async fn get_resource_status_postgres(
    state:&AppState,pool:&PgPool,project_id:String
)->ApiResult{
    let now=now_unix();
    let latest=sqlx::query("SELECT id,cpu_percent,memory_percent,free_memory_mb,gpu_memory_percent,active_jobs,metrics_json,source,observed_at_unix FROM agent.engineering_resource_samples WHERE project_id=$1 ORDER BY observed_at_unix DESC,id DESC LIMIT 1")
        .bind(&project_id).fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let last_known_row=sqlx::query("SELECT metrics_json,observed_at_unix FROM agent.engineering_resource_samples WHERE project_id=$1 AND observed_at_unix>=$2 AND metrics_json->'diagnosis'->>'status' IN ('normal','warning','critical') ORDER BY observed_at_unix DESC,id DESC LIMIT 1")
        .bind(&project_id).bind(now.saturating_sub(120)).fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let last_known_diagnosis=last_known_row.and_then(|r|{
        let observed:i64=r.get("observed_at_unix");
        (observed<=now+30).then(||r.get::<Value,_>("metrics_json").get("diagnosis").cloned()).flatten()
    });
    let sample=latest.as_ref().map(|row|{
        let metrics:Value=row.get("metrics_json");
        let observed:i64=row.get("observed_at_unix");
        let age=now.saturating_sub(observed);
        let freshness=if observed>now+30{"future_timestamp"}else if age>120{"stale"}else{"fresh"};
        let raw=metrics.get("diagnosis").cloned().unwrap_or(json!({"status":"unknown","bottlenecks":[],"recommended_actions":[]}));
        let diagnosis=if freshness=="fresh"{raw}else{json!({"status":"unknown","bottlenecks":[],"recommended_actions":[],"reason":"telemetry_not_fresh"})};
        let get=|key:&str|metrics.get(key).cloned().unwrap_or(Value::Null);
        json!({"id":row.get::<String,_>("id"),"cpu_percent":row.get::<f64,_>("cpu_percent"),
            "memory_percent":row.get::<f64,_>("memory_percent"),"free_memory_mb":row.get::<i64,_>("free_memory_mb"),
            "gpu_memory_percent":row.get::<Option<f64>,_>("gpu_memory_percent"),"gpu_utilization_percent":get("gpu_utilization_percent"),
            "gpu_memory_used_mb":get("gpu_memory_used_mb"),"gpu_memory_total_mb":get("gpu_memory_total_mb"),
            "disk_read_mb_s":get("disk_read_mb_s"),"disk_write_mb_s":get("disk_write_mb_s"),"disk_queue_length":get("disk_queue_length"),
            "disk_latency_ms":get("disk_latency_ms"),"network_rx_mb_s":get("network_rx_mb_s"),"network_tx_mb_s":get("network_tx_mb_s"),
            "network_utilization_percent":get("network_utilization_percent"),"process_cpu_percent":get("process_cpu_percent"),
            "process_memory_mb":get("process_memory_mb"),"process_attribution":get("process_attribution"),
            "agent_running":get("agent_running"),"agent_queued":get("agent_queued"),"llm_in_flight":get("llm_in_flight"),
            "llm_queue_depth":get("llm_queue_depth"),"llm_request_latency_ms":get("llm_request_latency_ms"),
            "llm_ttft_ms":get("llm_ttft_ms"),"llm_inference_latency_ms":get("llm_inference_latency_ms"),
            "llm_queue_wait_ms":get("llm_queue_wait_ms"),"llm_lease_duration_ms":get("llm_lease_duration_ms"),
            "llm_tokens_per_second":get("llm_tokens_per_second"),"agent_attribution":get("agent_attribution"),
            "active_jobs":row.get::<i32,_>("active_jobs"),"source":row.get::<String,_>("source"),
            "observed_at_unix":observed,"age_seconds":age,"freshness":freshness,
            "last_known_diagnosis":last_known_diagnosis,"diagnosis":diagnosis})
    });
    let current_diagnosis=sample.as_ref().and_then(|v|v.get("diagnosis")).cloned().unwrap_or(json!({"status":"unknown","bottlenecks":[],"recommended_actions":[]}));
    let diagnosis=if current_diagnosis.get("status").and_then(Value::as_str)==Some("partial"){last_known_diagnosis.clone().unwrap_or(current_diagnosis)}else{current_diagnosis};
    let recent_diagnoses:Vec<Value>=sqlx::query_scalar("SELECT DISTINCT ON(project_id) metrics_json->'diagnosis' FROM agent.engineering_resource_samples WHERE observed_at_unix>=$1 AND metrics_json->'diagnosis'->>'status' IN ('normal','warning','critical') ORDER BY project_id,observed_at_unix DESC,id DESC")
        .bind(now.saturating_sub(120)).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let mut host_pressure_severity="normal";
    for value in recent_diagnoses{
        match value.get("status").and_then(Value::as_str){
            Some("critical")=>{host_pressure_severity="critical";break;}
            Some("warning")=>host_pressure_severity="warning",
            _=>{}
        }
    }
    let policy=sqlx::query("SELECT max_parallelism,cpu_threshold_percent,memory_threshold_percent,gpu_memory_threshold_percent,min_free_memory_mb FROM agent.engineering_resource_policies WHERE project_id=$1")
        .bind(&project_id).fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let sample_tuple=latest.as_ref().map(|r|(r.get::<f64,_>("cpu_percent"),r.get::<f64,_>("memory_percent"),
        r.get::<i64,_>("free_memory_mb"),r.get::<Option<f64>,_>("gpu_memory_percent"),r.get::<i32,_>("active_jobs") as i64));
    let sample_time=latest.as_ref().map(|r|r.get::<i64,_>("observed_at_unix"));
    let (mut capacity,mut reason)=if let Some(policy)=policy.as_ref(){
        resource_capacity(4,policy.get::<i32,_>("max_parallelism").max(1) as usize,sample_tuple,
            (policy.get("cpu_threshold_percent"),policy.get("memory_threshold_percent"),
             policy.get("gpu_memory_threshold_percent"),i64::from(policy.get::<i32,_>("min_free_memory_mb"))),now,sample_time)
    }else{(4,"resource_policy_not_configured")};
    match diagnosis.get("status").and_then(Value::as_str){
        Some("critical")=>{capacity=1;reason="critical_resource_bottleneck";}
        Some("warning")=>{capacity=capacity.min(capacity.div_ceil(2).max(1));reason="resource_bottleneck_throttled";}
        _=>{}
    }
    let llm_row=sqlx::query("SELECT model_id,request_latency_ms,inference_latency_ms,ttft_ms,tokens_per_second,completion_tokens,queue_wait_ms,agent_role,task_id,dispatch_id,observed_at_unix FROM agent.engineering_llm_request_metrics WHERE project_id=$1 ORDER BY observed_at_unix DESC,id DESC LIMIT 1")
        .bind(&project_id).fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let llm_telemetry=llm_row.as_ref().map(|r|json!({"model_id":r.get::<Option<String>,_>("model_id"),
        "request_latency_ms":r.get::<Option<f64>,_>("request_latency_ms"),"inference_latency_ms":r.get::<Option<f64>,_>("inference_latency_ms"),
        "ttft_ms":r.get::<Option<f64>,_>("ttft_ms"),"tokens_per_second":r.get::<Option<f64>,_>("tokens_per_second"),
        "completion_tokens":r.get::<Option<i64>,_>("completion_tokens"),"queue_wait_ms":r.get::<Option<f64>,_>("queue_wait_ms"),
        "agent_role":r.get::<Option<String>,_>("agent_role"),"task_id":r.get::<Option<String>,_>("task_id"),
        "dispatch_id":r.get::<Option<String>,_>("dispatch_id"),"observed_at_unix":r.get::<i64,_>("observed_at_unix"),
        "age_seconds":now.saturating_sub(r.get::<i64,_>("observed_at_unix"))})).unwrap_or(Value::Null);
    let recent_llm=sqlx::query("SELECT model_id,request_latency_ms,inference_latency_ms,ttft_ms,tokens_per_second,completion_tokens,queue_wait_ms,agent_role,task_id,dispatch_id,observed_at_unix FROM agent.engineering_llm_request_metrics WHERE project_id=$1 ORDER BY observed_at_unix DESC,id DESC LIMIT 100")
        .bind(&project_id).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?.into_iter().map(|r|json!({
            "model_id":r.get::<Option<String>,_>("model_id"),"request_latency_ms":r.get::<Option<f64>,_>("request_latency_ms"),
            "inference_latency_ms":r.get::<Option<f64>,_>("inference_latency_ms"),"ttft_ms":r.get::<Option<f64>,_>("ttft_ms"),
            "tokens_per_second":r.get::<Option<f64>,_>("tokens_per_second"),"completion_tokens":r.get::<Option<i64>,_>("completion_tokens"),
            "queue_wait_ms":r.get::<Option<f64>,_>("queue_wait_ms"),"agent_role":r.get::<Option<String>,_>("agent_role"),
            "task_id":r.get::<Option<String>,_>("task_id"),"dispatch_id":r.get::<Option<String>,_>("dispatch_id"),
            "observed_at_unix":r.get::<i64,_>("observed_at_unix")})).collect::<Vec<_>>();
    let spans=sqlx::query("SELECT span_id,task_id,dispatch_id,agent_run_id,span_kind,agent_role,lease_epoch,status,started_at_unix_ms,ended_at_unix_ms,duration_ms,failure_stage FROM agent.agent_execution_spans WHERE project_id=$1 ORDER BY started_at_unix_ms DESC LIMIT 100")
        .bind(&project_id).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?.into_iter().map(|r|json!({
            "span_id":r.get::<String,_>("span_id"),"task_id":r.get::<String,_>("task_id"),"dispatch_id":r.get::<String,_>("dispatch_id"),
            "agent_run_id":r.get::<Option<String>,_>("agent_run_id"),"span_kind":r.get::<String,_>("span_kind"),
            "agent_role":r.get::<String,_>("agent_role"),"lease_epoch":r.get::<i64,_>("lease_epoch"),"status":r.get::<String,_>("status"),
            "started_at_unix_ms":r.get::<i64,_>("started_at_unix_ms"),"ended_at_unix_ms":r.get::<Option<i64>,_>("ended_at_unix_ms"),
            "duration_ms":r.get::<Option<i64>,_>("duration_ms"),"failure_stage":r.get::<Option<String>,_>("failure_stage")})).collect::<Vec<_>>();
    let active_profile=state.runtime_manager.active_profile().await;
    let runtime_admission=state.runtime_manager.status_json(active_profile,None).get("request_admission").cloned().unwrap_or(Value::Null);
    let configured_llm_limit=runtime_admission.get("max_in_flight").and_then(Value::as_u64).unwrap_or(1);
    let host_effective_llm_limit=match host_pressure_severity{"critical"=>1,"warning"=>configured_llm_limit.div_ceil(2).max(1),_=>configured_llm_limit};
    let runtime_effective_llm_limit=runtime_admission.get("adaptive_max_in_flight").and_then(Value::as_u64).unwrap_or(configured_llm_limit);
    let recovery_verified=host_pressure_severity=="normal"&&host_effective_llm_limit==configured_llm_limit&&runtime_effective_llm_limit==configured_llm_limit;
    let configured_dag_limit=policy.as_ref().map(|p|p.get::<i32,_>("max_parallelism") as i64).unwrap_or(4);
    let mut applied_actions:Vec<&str>=Vec::new();
    if capacity<configured_dag_limit.max(1) as usize&&matches!(reason,"critical_resource_bottleneck"|"resource_bottleneck_throttled"|"critical_resource_pressure"|"resource_pressure_throttled"){applied_actions.push("reduce_dag_dispatch_parallelism");}
    if host_effective_llm_limit<configured_llm_limit{applied_actions.push("reduce_llm_admission_capacity");}
    Ok(Json(json!({"project_id":project_id,"latest_sample":sample,"bottleneck_diagnosis":diagnosis,
        "host_pressure_severity":host_pressure_severity,"host_effective_llm_admission_limit":host_effective_llm_limit,
        "runtime_admission":runtime_admission,"llm_telemetry":llm_telemetry,"recent_llm_requests":recent_llm,
        "recent_agent_execution_spans":spans,"recovery_verification":{"status":if recovery_verified{"restored"}else if host_pressure_severity=="normal"{"restoration_pending"}else{"pressure_active"},
            "verified":recovery_verified,"configured_llm_admission_limit":configured_llm_limit,"host_effective_llm_admission_limit":host_effective_llm_limit,
            "runtime_effective_llm_admission_limit":runtime_effective_llm_limit,"in_flight_requests_terminated":false},
        "orchestration":{"recommended_parallelism":capacity,"decision":reason,"applied_actions":applied_actions,
            "policy":"resource-pressure-adaptive-dag-and-llm-admission-v1",
            "automatic_scope":"DAG dispatch and new LLM request admission; in-flight requests are not terminated, model unload/context rewrite and process termination are not automatic"},
        "telemetry_note":"Samples are supplied by the local runtime/worker. Missing or stale telemetry never claims measured resource availability.","storage":"postgresql"})))
}

pub async fn get_resource_status(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    agent_control::require_permission(&state,&project_id,"workspace.read","project").await?;
    if postgres_enabled{
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Engineering Intelligence repository is unavailable"))?.agent;
        return get_resource_status_postgres(&state,pool,project_id).await;
    }
    let latest=sqlx::query("SELECT * FROM engineering_resource_samples WHERE project_id=? ORDER BY observed_at_unix DESC,id DESC LIMIT 1")
        .bind(&project_id).fetch_optional(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let now = now_unix();
    let (capacity, reason) =
        effective_parallelism(state.agent_db.clone(), project_id.clone(), 4, now)
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let last_known_row = sqlx::query(
        "SELECT diagnosis_json FROM engineering_resource_samples
         WHERE project_id=?
           AND observed_at_unix>=?
           AND json_extract(diagnosis_json,'$.status') IN ('normal','warning','critical')
         ORDER BY observed_at_unix DESC,id DESC LIMIT 1",
    )
    .bind(&project_id)
    .bind(now.saturating_sub(120))
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let last_known_diagnosis = last_known_row.and_then(|row| {
        serde_json::from_str::<Value>(&row.get::<String, _>("diagnosis_json")).ok()
    });
    let sample=latest.map(|r| {
        let diagnosis_raw: String = r.try_get("diagnosis_json").unwrap_or_else(|_| "{}".into());
        let last_diagnosis = serde_json::from_str::<Value>(&diagnosis_raw).unwrap_or(json!({"status":"unknown","bottlenecks":[],"recommended_actions":[]}));
        let observed_at: i64 = r.get("observed_at_unix");
        let age_seconds = now.saturating_sub(observed_at);
        let freshness = if observed_at > now + 30 { "future_timestamp" } else if age_seconds > 120 { "stale" } else { "fresh" };
        let diagnosis = if freshness == "fresh" { last_diagnosis.clone() } else {
            json!({"status":"unknown","bottlenecks":[],"recommended_actions":[],"reason":"telemetry_not_fresh"})
        };
        json!({
            "cpu_percent":r.get::<f64,_>("cpu_percent"),
            "memory_percent":r.get::<f64,_>("memory_percent"),
            "free_memory_mb":r.get::<i64,_>("free_memory_mb"),
            "gpu_memory_percent":r.get::<Option<f64>,_>("gpu_memory_percent"),
            "gpu_utilization_percent":r.try_get::<Option<f64>,_>("gpu_utilization_percent").unwrap_or(None),
            "gpu_memory_used_mb":r.try_get::<Option<i64>,_>("gpu_memory_used_mb").unwrap_or(None),
            "gpu_memory_total_mb":r.try_get::<Option<i64>,_>("gpu_memory_total_mb").unwrap_or(None),
            "disk_read_mb_s":r.try_get::<Option<f64>,_>("disk_read_mb_s").unwrap_or(None),
            "disk_write_mb_s":r.try_get::<Option<f64>,_>("disk_write_mb_s").unwrap_or(None),
            "disk_queue_length":r.try_get::<Option<f64>,_>("disk_queue_length").unwrap_or(None),
            "disk_latency_ms":r.try_get::<Option<f64>,_>("disk_latency_ms").unwrap_or(None),
            "network_rx_mb_s":r.try_get::<Option<f64>,_>("network_rx_mb_s").unwrap_or(None),
            "network_tx_mb_s":r.try_get::<Option<f64>,_>("network_tx_mb_s").unwrap_or(None),
            "network_utilization_percent":r.try_get::<Option<f64>,_>("network_utilization_percent").unwrap_or(None),
            "process_cpu_percent":r.try_get::<Option<f64>,_>("process_cpu_percent").unwrap_or(None),
            "process_memory_mb":r.try_get::<Option<i64>,_>("process_memory_mb").unwrap_or(None),
            "process_attribution":r.try_get::<Option<String>,_>("process_attribution_json").unwrap_or(None)
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
            "agent_running":r.try_get::<Option<i64>,_>("agent_running").unwrap_or(None),
            "agent_queued":r.try_get::<Option<i64>,_>("agent_queued").unwrap_or(None),
            "llm_in_flight":r.try_get::<Option<i64>,_>("llm_in_flight").unwrap_or(None),
            "llm_queue_depth":r.try_get::<Option<i64>,_>("llm_queue_depth").unwrap_or(None),
            "llm_request_latency_ms":r.try_get::<Option<f64>,_>("llm_request_latency_ms").unwrap_or(None),
            "llm_ttft_ms":r.try_get::<Option<f64>,_>("llm_ttft_ms").unwrap_or(None),
            "llm_inference_latency_ms":r.try_get::<Option<f64>,_>("llm_inference_latency_ms").unwrap_or(None),
            "agent_attribution":r.try_get::<Option<String>,_>("agent_attribution_json").unwrap_or(None)
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
            "llm_queue_wait_ms":r.try_get::<Option<f64>,_>("llm_queue_wait_ms").unwrap_or(None),
            "llm_lease_duration_ms":r.try_get::<Option<f64>,_>("llm_lease_duration_ms").unwrap_or(None),
            "llm_tokens_per_second":r.try_get::<Option<f64>,_>("llm_tokens_per_second").unwrap_or(None),
            "active_jobs":r.get::<i64,_>("active_jobs"),
            "source":r.get::<String,_>("source"),
            "observed_at_unix":observed_at,
            "age_seconds":age_seconds,
            "freshness":freshness,
            "last_known_diagnosis":last_known_diagnosis.clone(),
            "diagnosis":diagnosis
        })
    });
    let current_sample_diagnosis = sample
        .as_ref()
        .and_then(|v| v.get("diagnosis"))
        .cloned()
        .unwrap_or(json!({"status":"unknown","bottlenecks":[],"recommended_actions":[]}));
    let diagnosis = if current_sample_diagnosis
        .get("status")
        .and_then(Value::as_str)
        == Some("partial")
    {
        last_known_diagnosis
            .clone()
            .unwrap_or(current_sample_diagnosis)
    } else {
        current_sample_diagnosis
    };
    let recent_diagnoses: Vec<String> = sqlx::query_scalar(
        "SELECT sample.diagnosis_json FROM engineering_resource_samples sample
         WHERE sample.observed_at_unix>=?
           AND json_extract(sample.diagnosis_json,'$.status') IN ('normal','warning','critical')
           AND sample.id=(
             SELECT latest.id FROM engineering_resource_samples latest
             WHERE latest.project_id=sample.project_id
               AND latest.observed_at_unix>=?
               AND json_extract(latest.diagnosis_json,'$.status') IN ('normal','warning','critical')
             ORDER BY latest.observed_at_unix DESC,latest.id DESC LIMIT 1
           )",
    )
    .bind(now.saturating_sub(120))
    .bind(now.saturating_sub(120))
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut host_pressure_severity = "normal";
    for raw in recent_diagnoses {
        let status = serde_json::from_str::<Value>(&raw).ok().and_then(|value| {
            value
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        if status.as_deref() == Some("critical") {
            host_pressure_severity = "critical";
            break;
        }
        if status.as_deref() == Some("warning") {
            host_pressure_severity = "warning";
        }
    }
    let llm_telemetry_row = sqlx::query(
        "SELECT model_id,request_latency_ms,inference_latency_ms,ttft_ms,
                tokens_per_second,completion_tokens,queue_wait_ms,agent_role,task_id,dispatch_id,observed_at_unix
         FROM engineering_llm_request_metrics
         WHERE project_id=? ORDER BY observed_at_unix DESC,id DESC LIMIT 1",
    )
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let llm_telemetry = llm_telemetry_row.map(|row| {
        let observed_at: i64 = row.get("observed_at_unix");
        json!({
            "model_id":row.try_get::<Option<String>,_>("model_id").unwrap_or(None),
            "request_latency_ms":row.try_get::<Option<f64>,_>("request_latency_ms").unwrap_or(None),
            "inference_latency_ms":row.try_get::<Option<f64>,_>("inference_latency_ms").unwrap_or(None),
            "ttft_ms":row.try_get::<Option<f64>,_>("ttft_ms").unwrap_or(None),
            "tokens_per_second":row.try_get::<Option<f64>,_>("tokens_per_second").unwrap_or(None),
            "completion_tokens":row.try_get::<Option<i64>,_>("completion_tokens").unwrap_or(None),
            "queue_wait_ms":row.try_get::<Option<f64>,_>("queue_wait_ms").unwrap_or(None),
            "agent_role":row.try_get::<Option<String>,_>("agent_role").unwrap_or(None),
            "task_id":row.try_get::<Option<String>,_>("task_id").unwrap_or(None),
            "dispatch_id":row.try_get::<Option<String>,_>("dispatch_id").unwrap_or(None),
            "observed_at_unix":observed_at,
            "age_seconds":now.saturating_sub(observed_at)
        })
    }).unwrap_or(Value::Null);
    let recent_llm_requests = sqlx::query(
        "SELECT model_id,request_latency_ms,inference_latency_ms,ttft_ms,
                tokens_per_second,completion_tokens,queue_wait_ms,agent_role,task_id,dispatch_id,observed_at_unix
         FROM engineering_llm_request_metrics
         WHERE project_id=? ORDER BY observed_at_unix DESC,id DESC LIMIT 100",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?
    .into_iter()
    .map(|row| json!({
        "model_id":row.try_get::<Option<String>,_>("model_id").unwrap_or(None),
        "request_latency_ms":row.try_get::<Option<f64>,_>("request_latency_ms").unwrap_or(None),
        "inference_latency_ms":row.try_get::<Option<f64>,_>("inference_latency_ms").unwrap_or(None),
        "ttft_ms":row.try_get::<Option<f64>,_>("ttft_ms").unwrap_or(None),
        "tokens_per_second":row.try_get::<Option<f64>,_>("tokens_per_second").unwrap_or(None),
        "completion_tokens":row.try_get::<Option<i64>,_>("completion_tokens").unwrap_or(None),
        "queue_wait_ms":row.try_get::<Option<f64>,_>("queue_wait_ms").unwrap_or(None),
        "agent_role":row.try_get::<Option<String>,_>("agent_role").unwrap_or(None),
        "task_id":row.try_get::<Option<String>,_>("task_id").unwrap_or(None),
        "dispatch_id":row.try_get::<Option<String>,_>("dispatch_id").unwrap_or(None),
        "observed_at_unix":row.get::<i64,_>("observed_at_unix")
    }))
    .collect::<Vec<_>>();
    let recent_agent_spans = sqlx::query(
        "SELECT span_id,task_id,dispatch_id,agent_run_id,span_kind,agent_role,lease_epoch,status,
                started_at_unix_ms,ended_at_unix_ms,duration_ms,failure_stage
         FROM agent_execution_spans
         WHERE project_id=? ORDER BY started_at_unix_ms DESC LIMIT 100",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?
    .into_iter()
    .map(|row| {
        json!({
            "span_id":row.get::<String,_>("span_id"),
            "task_id":row.get::<String,_>("task_id"),
            "dispatch_id":row.get::<String,_>("dispatch_id"),
            "agent_run_id":row.try_get::<Option<String>,_>("agent_run_id").unwrap_or(None),
            "span_kind":row.get::<String,_>("span_kind"),
            "agent_role":row.get::<String,_>("agent_role"),
            "lease_epoch":row.get::<i64,_>("lease_epoch"),
            "status":row.get::<String,_>("status"),
            "started_at_unix_ms":row.get::<i64,_>("started_at_unix_ms"),
            "ended_at_unix_ms":row.try_get::<Option<i64>,_>("ended_at_unix_ms").unwrap_or(None),
            "duration_ms":row.try_get::<Option<i64>,_>("duration_ms").unwrap_or(None),
            "failure_stage":row.try_get::<Option<String>,_>("failure_stage").unwrap_or(None)
        })
    })
    .collect::<Vec<_>>();
    let active_profile = state.runtime_manager.active_profile().await;
    let runtime_admission = state
        .runtime_manager
        .status_json(active_profile, None)
        .get("request_admission")
        .cloned()
        .unwrap_or(Value::Null);
    let configured_llm_limit = runtime_admission
        .get("max_in_flight")
        .and_then(Value::as_u64)
        .unwrap_or(1);
    let host_effective_llm_limit = match host_pressure_severity {
        "critical" => 1,
        "warning" => configured_llm_limit.div_ceil(2).max(1),
        _ => configured_llm_limit,
    };
    let runtime_effective_llm_limit = runtime_admission
        .get("adaptive_max_in_flight")
        .and_then(Value::as_u64)
        .unwrap_or(configured_llm_limit);
    let recovery_verified = host_pressure_severity == "normal"
        && host_effective_llm_limit == configured_llm_limit
        && runtime_effective_llm_limit == configured_llm_limit;
    let configured_dag_limit: i64 = sqlx::query_scalar(
        "SELECT max_parallelism FROM engineering_resource_policies WHERE project_id=?",
    )
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .unwrap_or(4);
    let mut applied_actions: Vec<&str> = Vec::new();
    if capacity < configured_dag_limit.max(1) as usize
        && matches!(
            reason,
            "critical_resource_bottleneck"
                | "resource_bottleneck_throttled"
                | "critical_resource_pressure"
                | "resource_pressure_throttled"
        )
    {
        applied_actions.push("reduce_dag_dispatch_parallelism");
    }
    if host_effective_llm_limit < configured_llm_limit {
        applied_actions.push("reduce_llm_admission_capacity");
    }
    Ok(Json(json!({
        "project_id":project_id,
        "latest_sample":sample,
        "bottleneck_diagnosis":diagnosis,
        "host_pressure_severity":host_pressure_severity,
        "host_effective_llm_admission_limit":host_effective_llm_limit,
        "runtime_admission":runtime_admission,
        "llm_telemetry":llm_telemetry,
        "recent_llm_requests":recent_llm_requests,
        "recent_agent_execution_spans":recent_agent_spans,
        "recovery_verification":{
            "status":if recovery_verified {"restored"} else if host_pressure_severity == "normal" {"restoration_pending"} else {"pressure_active"},
            "verified":recovery_verified,
            "configured_llm_admission_limit":configured_llm_limit,
            "host_effective_llm_admission_limit":host_effective_llm_limit,
            "runtime_effective_llm_admission_limit":runtime_effective_llm_limit,
            "in_flight_requests_terminated":false
        },
        "orchestration":{
            "recommended_parallelism":capacity,
            "decision":reason,
            "applied_actions":applied_actions,
            "policy":"resource-pressure-adaptive-dag-and-llm-admission-v1",
            "automatic_scope":"DAG dispatch and new LLM request admission; in-flight requests are not terminated, model unload/context rewrite and process termination are not automatic"
        },
        "telemetry_note":"Samples are supplied by the local runtime/worker. Missing or stale telemetry never claims measured resource availability."
    })))
}

#[derive(Deserialize)]
pub struct AcceptanceLinkInput {
    criterion_id: String,
    criterion_text: String,
    test_kind: String,
    test_ref: String,
}
pub async fn create_acceptance_link(
    State(state): State<Arc<AppState>>,
    Path((project_id, task_id)): Path<(String, String)>,
    Json(p): Json<AcceptanceLinkInput>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if !bounded_text(&p.criterion_id, 128)
        || !bounded_text(&p.criterion_text, 2048)
        || !bounded_text(&p.test_ref, 512)
        || !matches!(
            p.test_kind.as_str(),
            "cargo_test" | "compiler_check" | "integration_test" | "manual"
        )
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid acceptance criterion or test mapping",
        ));
    }
    let required_test_ref = match p.test_kind.as_str() {
        "compiler_check" => Some(p.test_ref.trim() == "cargo check --locked --message-format=json"),
        "cargo_test" => {
            Some(p.test_ref.trim() == "cargo test --locked --all-targets --no-fail-fast")
        }
        "integration_test" => Some(is_allowlisted_integration_test_ref(p.test_ref.trim())),
        _ => None,
    };
    if required_test_ref == Some(false) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Compiler and Cargo test mappings must use an exact allowlisted command; integration tests may select one safe Cargo test target",
        ));
    }
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let id=Uuid::new_v4().to_string();
    let now=now_unix();
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Acceptance repository is unavailable"))?.agent;
        let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let exists:i64=sqlx::query_scalar("SELECT COUNT(*) FROM agent.project_tasks WHERE id=$1 AND project_id=$2")
            .bind(&task_id).bind(&project_id).fetch_one(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if exists==0{return Err(err(StatusCode::NOT_FOUND,"Task not found in project"));}
        sqlx::query("INSERT INTO agent.acceptance_test_links(id,project_id,task_id,criterion_id,criterion_text,test_kind,test_ref,status,created_at_unix,updated_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,$8)")
            .bind(&id).bind(&project_id).bind(&task_id).bind(p.criterion_id.trim()).bind(p.criterion_text.trim()).bind(&p.test_kind).bind(p.test_ref.trim()).bind(now)
            .execute(&mut *tx).await.map_err(|e|err(StatusCode::CONFLICT,e))?;
        crate::postgres_integrity::append_project_audit(&mut tx,&project_id,"acceptance.test_link_created",Some(&id),"agent_control",
            json!({"task_id":task_id,"criterion_id":p.criterion_id.trim(),"test_kind":p.test_kind,"test_ref":p.test_ref.trim()}),now)
            .await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"id":id,"task_id":task_id,"status":"pending","traceability":"criterion_linked_to_test","storage":"postgresql"})));
    }
    let exists:i64=sqlx::query_scalar("SELECT COUNT(*) FROM project_tasks WHERE id=? AND project_id=?")
        .bind(&task_id).bind(&project_id).fetch_one(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    if exists==0{return Err(err(StatusCode::NOT_FOUND,"Task not found in project"));}
    if let Err(e)=state.agent_writer.execute(
        "engineering_intelligence.create_acceptance_test_link",
        vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO acceptance_test_links(id,project_id,task_id,criterion_id,criterion_text,test_kind,test_ref,status,created_at_unix,updated_at_unix) VALUES(?,?,?,?,?,?,?,'pending',?,?)",
            vec![crate::sqlite_writer::SqliteValue::Text(id.clone()),crate::sqlite_writer::SqliteValue::Text(project_id.clone()),crate::sqlite_writer::SqliteValue::Text(task_id.clone()),crate::sqlite_writer::SqliteValue::Text(p.criterion_id.trim().to_owned()),crate::sqlite_writer::SqliteValue::Text(p.criterion_text.trim().to_owned()),crate::sqlite_writer::SqliteValue::Text(p.test_kind),crate::sqlite_writer::SqliteValue::Text(p.test_ref.trim().to_owned()),crate::sqlite_writer::SqliteValue::Integer(now),crate::sqlite_writer::SqliteValue::Integer(now)]
        )]
    ).await{return Err(err(StatusCode::CONFLICT,e));}
    Ok(Json(
        json!({"id":id,"task_id":task_id,"status":"pending","traceability":"criterion_linked_to_test"}),
    ))
}
pub async fn list_acceptance_links(
    State(state): State<Arc<AppState>>,
    Path((project_id, task_id)): Path<(String, String)>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let rows=if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Acceptance repository is unavailable"))?.agent;
        sqlx::query("SELECT id,criterion_id,criterion_text,test_kind,test_ref,status,compiler_check_id,evidence_json::text AS evidence_json,created_at_unix,updated_at_unix FROM agent.acceptance_test_links WHERE project_id=$1 AND task_id=$2 ORDER BY created_at_unix,id")
            .bind(&project_id).bind(&task_id).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
    }else{
        sqlx::query("SELECT id,criterion_id,criterion_text,test_kind,test_ref,status,compiler_check_id,evidence_json,created_at_unix,updated_at_unix FROM acceptance_test_links WHERE project_id=? AND task_id=? ORDER BY created_at_unix,id")
            .bind(&project_id).bind(&task_id).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
    };
    let items:Vec<Value>=rows.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"criterion_id":r.get::<String,_>("criterion_id"),
        "criterion_text":r.get::<String,_>("criterion_text"),"test_kind":r.get::<String,_>("test_kind"),"test_ref":r.get::<String,_>("test_ref"),
        "status":r.get::<String,_>("status"),"compiler_check_id":r.get::<Option<String>,_>("compiler_check_id"),
        "evidence":if postgres_enabled {r.get::<Value,_>("evidence_json")} else {serde_json::from_str::<Value>(&r.get::<String,_>("evidence_json")).unwrap_or(json!({}))},
        "created_at_unix":r.get::<i64,_>("created_at_unix"),"updated_at_unix":r.get::<i64,_>("updated_at_unix")})).collect();
    Ok(Json(
        json!({"project_id":project_id,"task_id":task_id,"items":items,"total":items.len()}),
    ))
}
#[derive(Deserialize)]
pub struct AcceptanceEvidenceInput {
    check_id: String,
}
#[derive(Deserialize)]
pub struct ManualAcceptanceEvidenceInput {
    passed: bool,
    operator_note: String,
    evidence_reference: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualAcceptanceEvidenceCommand {
    pub project_id: String,
    pub task_id: String,
    pub link_id: String,
    pub passed: bool,
    pub operator_note: String,
    pub evidence_reference: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AcceptanceEvidenceCommand {
    pub project_id: String,
    pub task_id: String,
    pub link_id: String,
    pub check_id: String,
}

pub async fn attach_acceptance_evidence_in_transaction(
    connection: &mut SqliteConnection,
    command: &AcceptanceEvidenceCommand,
) -> Result<Value, String> {
    let locked = sqlx::query("UPDATE acceptance_test_links SET updated_at_unix=updated_at_unix WHERE id=? AND project_id=? AND task_id=?")
        .bind(&command.link_id).bind(&command.project_id).bind(&command.task_id)
        .execute(&mut *connection).await
        .map_err(|error| format!("Acceptance mapping lock failed: {error}"))?;
    if locked.rows_affected() != 1 {
        return Err("MAPPING_NOT_FOUND: Acceptance-test mapping not found".into());
    }
    let link = sqlx::query("SELECT test_kind,test_ref FROM acceptance_test_links WHERE id=? AND project_id=? AND task_id=?")
        .bind(&command.link_id).bind(&command.project_id).bind(&command.task_id)
        .fetch_one(&mut *connection).await
        .map_err(|error| format!("Acceptance mapping lookup failed: {error}"))?;
    let test_kind: String = link.get("test_kind");
    let test_ref: String = link.get("test_ref");
    let expected_command=match test_kind.as_str(){
        "compiler_check"=>"cargo check --locked --message-format=json".to_owned(),
        "cargo_test"=>"cargo test --locked --all-targets --no-fail-fast".to_owned(),
        "integration_test" if is_allowlisted_integration_test_ref(&test_ref)=>test_ref.clone(),
        _=>return Err("UNSUPPORTED_MAPPING: This acceptance mapping requires a dedicated trusted evidence adapter".into())
    };
    if test_ref != expected_command {
        return Err(
            "MAPPING_CONFLICT: Acceptance mapping does not match its allowlisted test command"
                .into(),
        );
    }
    let check = sqlx::query("SELECT status,exit_code,timed_out,output_limited,command,started_at_unix FROM compiler_checks WHERE id=? AND project_id=?")
        .bind(&command.check_id).bind(&command.project_id)
        .fetch_optional(&mut *connection).await
        .map_err(|error| format!("Acceptance check lookup failed: {error}"))?
        .ok_or_else(|| "CHECK_NOT_FOUND: Compiler or Cargo Test execution not found".to_owned())?;
    let actual_command: String = check.get("command");
    if actual_command != expected_command {
        return Err(
            "CHECK_COMMAND_MISMATCH: Execution command does not match this acceptance mapping"
                .into(),
        );
    }
    let status: String = check.get("status");
    let exit: Option<i64> = check.get("exit_code");
    let timed: i64 = check.get("timed_out");
    let limited: i64 = check.get("output_limited");
    let started_at: i64 = check.get("started_at_unix");
    let latest_patch_at: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(CAST(strftime('%s',updated_at) AS INTEGER)) FROM project_patch_batches
         WHERE project_id=? AND task_id=? AND status='applied'",
    )
    .bind(&command.project_id)
    .bind(&command.task_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(|error| format!("Acceptance patch freshness lookup failed: {error}"))?;
    let evidence_is_fresh = acceptance_evidence_is_fresh(started_at, latest_patch_at);
    let check_succeeded = status == "succeeded" && exit == Some(0) && timed == 0 && limited == 0;
    let evidence_status = acceptance_evidence_status(check_succeeded, evidence_is_fresh);
    let evidence = json!({
        "check_id":command.check_id,
        "execution_kind":test_kind,
        "command":actual_command,
        "status":status,
        "exit_code":exit,
        "timed_out":timed!=0,
        "output_limited":limited!=0,
        "started_at_unix":started_at,
        "latest_applied_patch_at_unix":latest_patch_at,
        "fresh_after_latest_patch":evidence_is_fresh
    });
    let updated = sqlx::query("UPDATE acceptance_test_links SET status=?,compiler_check_id=?,evidence_json=?,updated_at_unix=? WHERE id=? AND project_id=? AND task_id=? AND test_kind=?")
        .bind(evidence_status).bind(&command.check_id).bind(evidence.to_string()).bind(now_unix())
        .bind(&command.link_id).bind(&command.project_id).bind(&command.task_id).bind(&test_kind)
        .execute(&mut *connection).await
        .map_err(|error| format!("Acceptance evidence update failed: {error}"))?;
    if updated.rows_affected() != 1 {
        return Err(
            "MAPPING_CONFLICT: Acceptance mapping changed while evidence was attached".into(),
        );
    }
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "acceptance.test_evidence_attached",
        Some(&command.link_id),
        json!({
            "task_id":command.task_id,
            "execution_kind":test_kind,
            "check_id":command.check_id,
            "status":evidence_status,
            "fresh_after_latest_patch":evidence_is_fresh
        }),
    )
    .await
    .map_err(|error| format!("Acceptance evidence audit append failed: {error}"))?;
    let linked_batches = sqlx::query_scalar::<_, String>(
        "SELECT id FROM project_patch_batches WHERE project_id=? AND task_id=? AND status='applied' ORDER BY created_at,id"
    )
    .bind(&command.project_id).bind(&command.task_id)
    .fetch_all(&mut *connection).await
    .map_err(|error| format!("Acceptance patch lineage lookup failed: {error}"))?;
    for batch_id in linked_batches {
        crate::semantic_repair_lineage::record_in_transaction(
            connection,
            &command.project_id,
            Some(&command.task_id),
            &batch_id,
            "verification_attached",
            "Acceptance test execution evidence attached to the task",
            json!({
                "acceptance_link_id":command.link_id,
                "check_id":command.check_id,
                "execution_kind":test_kind,
                "command":actual_command,
                "status":status,
                "evidence_status":evidence_status,
                "exit_code":exit,
                "fresh_after_latest_patch":evidence_is_fresh
            }),
        )
        .await
        .map_err(|error| format!("Acceptance lineage append failed: {error}"))?;
    }
    Ok(json!({
        "link_id":command.link_id,
        "execution_kind":test_kind,
        "status":evidence_status,
        "evidence":evidence
    }))
}

async fn attach_acceptance_evidence_postgres(
    pool:&PgPool,command:&AcceptanceEvidenceCommand
)->ApiResult{
    let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let link=sqlx::query("SELECT test_kind,test_ref FROM agent.acceptance_test_links WHERE id=$1 AND project_id=$2 AND task_id=$3 FOR UPDATE")
        .bind(&command.link_id).bind(&command.project_id).bind(&command.task_id).fetch_optional(&mut *tx).await
        .map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?.ok_or_else(||err(StatusCode::NOT_FOUND,"Acceptance-test mapping not found"))?;
    let test_kind:String=link.get("test_kind");let test_ref:String=link.get("test_ref");
    let expected_command=match test_kind.as_str(){
        "compiler_check"=>"cargo check --locked --message-format=json".to_owned(),
        "cargo_test"=>"cargo test --locked --all-targets --no-fail-fast".to_owned(),
        "integration_test" if is_allowlisted_integration_test_ref(&test_ref)=>test_ref.clone(),
        _=>return Err(err(StatusCode::BAD_REQUEST,"This acceptance mapping requires a dedicated trusted evidence adapter"))
    };
    if test_ref!=expected_command{return Err(err(StatusCode::CONFLICT,"Acceptance mapping does not match its allowlisted test command"));}
    let check=sqlx::query("SELECT status,exit_code,timed_out,output_limited,command,started_at_unix FROM agent.compiler_checks WHERE id=$1 AND project_id=$2")
        .bind(&command.check_id).bind(&command.project_id).fetch_optional(&mut *tx).await
        .map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?.ok_or_else(||err(StatusCode::NOT_FOUND,"Compiler or Cargo Test execution not found"))?;
    let actual_command:String=check.get("command");
    if actual_command!=expected_command{return Err(err(StatusCode::CONFLICT,"Execution command does not match this acceptance mapping"));}
    let status:String=check.get("status");let exit:Option<i64>=check.get("exit_code");
    let timed:bool=check.get("timed_out");let limited:bool=check.get("output_limited");let started_at:i64=check.get("started_at_unix");
    let latest_patch_at:Option<i64>=sqlx::query_scalar("SELECT MAX(EXTRACT(EPOCH FROM updated_at)::bigint) FROM agent.project_patch_batches WHERE project_id=$1 AND task_id=$2 AND status='applied'")
        .bind(&command.project_id).bind(&command.task_id).fetch_one(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let fresh=acceptance_evidence_is_fresh(started_at,latest_patch_at);
    let succeeded=status=="succeeded"&&exit==Some(0)&&!timed&&!limited;
    let evidence_status=acceptance_evidence_status(succeeded,fresh);
    let evidence=json!({"check_id":command.check_id,"execution_kind":test_kind,"command":actual_command,"status":status,
        "exit_code":exit,"timed_out":timed,"output_limited":limited,"started_at_unix":started_at,
        "latest_applied_patch_at_unix":latest_patch_at,"fresh_after_latest_patch":fresh});
    let updated=sqlx::query("UPDATE agent.acceptance_test_links SET status=$1,compiler_check_id=$2,evidence_json=$3,updated_at_unix=$4 WHERE id=$5 AND project_id=$6 AND task_id=$7 AND test_kind=$8")
        .bind(evidence_status).bind(&command.check_id).bind(&evidence).bind(now_unix())
        .bind(&command.link_id).bind(&command.project_id).bind(&command.task_id).bind(&test_kind)
        .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    if updated.rows_affected()!=1{return Err(err(StatusCode::CONFLICT,"Acceptance mapping changed while evidence was attached"));}
    let linked_batches=sqlx::query_scalar::<_,String>("SELECT id FROM agent.project_patch_batches WHERE project_id=$1 AND task_id=$2 AND status='applied' ORDER BY created_at,id")
        .bind(&command.project_id).bind(&command.task_id).fetch_all(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    crate::postgres_integrity::append_project_audit(&mut tx,&command.project_id,"acceptance.test_evidence_attached",Some(&command.link_id),"agent_control",
        json!({"task_id":command.task_id,"check_id":command.check_id,"execution_kind":test_kind,"status":evidence_status,
            "fresh_after_latest_patch":fresh,"linked_patch_batch_ids":linked_batches}),now_unix())
        .await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    Ok(Json(json!({"link_id":command.link_id,"execution_kind":test_kind,"status":evidence_status,"evidence":evidence,"storage":"postgresql"})))
}

pub async fn attach_acceptance_evidence(
    State(state): State<Arc<AppState>>,
    Path((project_id, task_id, link_id)): Path<(String, String, String)>,
    Json(p): Json<AcceptanceEvidenceInput>,
) -> ApiResult {
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    agent_control::require_permission(&state,&project_id,"workspace.write","project").await?;
    let command=AcceptanceEvidenceCommand{project_id,task_id,link_id,check_id:p.check_id};
    if postgres_enabled{
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Acceptance repository is unavailable"))?.agent;
        return attach_acceptance_evidence_postgres(pool,&command).await;
    }
    let task = engineering_writer_task("engineering.acceptance.evidence", 30_000);
    let ticket = state
        .agent_writer
        .submit_acceptance_evidence_task(&task, command)
        .await
        .map_err(engineering_writer_error)?;
    let result = ticket.wait().await.map_err(engineering_writer_error)?;
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Acceptance evidence Writer result is missing",
        )
    })?;
    let value = serde_json::from_str::<Value>(payload)
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(value))
}

pub async fn attach_manual_acceptance_evidence_in_transaction(
    connection: &mut SqliteConnection,
    command: &ManualAcceptanceEvidenceCommand,
) -> Result<Value, String> {
    let locked = sqlx::query("UPDATE acceptance_test_links SET updated_at_unix=updated_at_unix WHERE id=? AND project_id=? AND task_id=? AND test_kind='manual'")
        .bind(&command.link_id).bind(&command.project_id).bind(&command.task_id)
        .execute(&mut *connection).await
        .map_err(|error| format!("Manual acceptance lock failed: {error}"))?;
    if locked.rows_affected() != 1 {
        return Err("MAPPING_NOT_FOUND: Manual acceptance mapping not found".into());
    }
    let link = sqlx::query("SELECT criterion_id FROM acceptance_test_links WHERE id=? AND project_id=? AND task_id=? AND test_kind='manual'")
        .bind(&command.link_id).bind(&command.project_id).bind(&command.task_id)
        .fetch_one(&mut *connection).await
        .map_err(|error| format!("Manual acceptance mapping lookup failed: {error}"))?;
    let criterion_id: String = link.get("criterion_id");
    let latest_patch_at: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(CAST(strftime('%s',updated_at) AS INTEGER)) FROM project_patch_batches
         WHERE project_id=? AND task_id=? AND status='applied'",
    )
    .bind(&command.project_id)
    .bind(&command.task_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(|error| format!("Manual acceptance patch lookup failed: {error}"))?;
    let now = now_unix();
    if latest_patch_at.is_some_and(|patched_at| now <= patched_at) {
        return Err("PATCH_FRESHNESS_CONFLICT: Manual attestation must occur after the latest applied patch".into());
    }
    let evidence = json!({
        "kind":"manual_attestation",
        "passed":command.passed,
        "operator":"control_operator",
        "operator_note":command.operator_note.trim(),
        "evidence_reference":command.evidence_reference.trim(),
        "attested_at_unix":now,
        "latest_applied_patch_at_unix":latest_patch_at,
        "fresh_after_latest_patch":true
    });
    let updated = sqlx::query(
        "UPDATE acceptance_test_links SET status=?,compiler_check_id=NULL,evidence_json=?,updated_at_unix=?
         WHERE id=? AND project_id=? AND task_id=? AND test_kind='manual'"
    )
    .bind(if command.passed { "passed" } else { "failed" })
    .bind(evidence.to_string()).bind(now)
    .bind(&command.link_id).bind(&command.project_id).bind(&command.task_id)
    .execute(&mut *connection).await
    .map_err(|error| format!("Manual acceptance update failed: {error}"))?;
    if updated.rows_affected() != 1 {
        return Err(
            "MAPPING_CONFLICT: Manual acceptance mapping changed during attestation".into(),
        );
    }
    agent_control::record_event_in_transaction(
        connection,
        &command.project_id,
        "acceptance.manual_evidence_attached",
        Some(&command.link_id),
        json!({
            "task_id":command.task_id,
            "criterion_id":criterion_id,
            "passed":command.passed,
            "operator":"control_operator",
            "evidence_reference":command.evidence_reference.trim()
        }),
    )
    .await
    .map_err(|error| format!("Manual acceptance audit append failed: {error}"))?;
    let linked_batches = sqlx::query_scalar::<_, String>(
        "SELECT id FROM project_patch_batches WHERE project_id=? AND task_id=? AND status='applied' ORDER BY created_at,id"
    )
    .bind(&command.project_id).bind(&command.task_id)
    .fetch_all(&mut *connection).await
    .map_err(|error| format!("Manual acceptance patch lineage lookup failed: {error}"))?;
    for batch_id in linked_batches {
        crate::semantic_repair_lineage::record_in_transaction(
            connection,
            &command.project_id,
            Some(&command.task_id),
            &batch_id,
            "verification_attached",
            "Manual acceptance attestation attached to the task",
            json!({
                "acceptance_link_id":command.link_id,
                "criterion_id":criterion_id,
                "passed":command.passed,
                "evidence_reference":command.evidence_reference.trim(),
                "operator":"control_operator"
            }),
        )
        .await
        .map_err(|error| format!("Manual acceptance lineage append failed: {error}"))?;
    }
    Ok(json!({
        "link_id":command.link_id,
        "status":if command.passed { "passed" } else { "failed" },
        "evidence":evidence,
        "attestation_required_control_token":true
    }))
}

pub async fn attach_manual_acceptance_evidence(
    State(state): State<Arc<AppState>>,
    Path((project_id, task_id, link_id)): Path<(String, String, String)>,
    headers: HeaderMap,
    Json(p): Json<ManualAcceptanceEvidenceInput>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if !bounded_text(&p.operator_note, 4096) || !bounded_text(&p.evidence_reference, 2048) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Manual attestation requires a bounded note and evidence reference",
        ));
    }
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Acceptance repository is unavailable"))?.agent;
        let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let link=sqlx::query("SELECT criterion_id FROM agent.acceptance_test_links WHERE id=$1 AND project_id=$2 AND task_id=$3 AND test_kind='manual' FOR UPDATE")
            .bind(&link_id).bind(&project_id).bind(&task_id).fetch_optional(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .ok_or_else(||err(StatusCode::NOT_FOUND,"Manual acceptance mapping not found"))?;
        let criterion_id:String=link.get("criterion_id");
        let latest_patch_at:Option<i64>=sqlx::query_scalar("SELECT MAX(EXTRACT(EPOCH FROM updated_at)::bigint) FROM agent.project_patch_batches WHERE project_id=$1 AND task_id=$2 AND status='applied'")
            .bind(&project_id).bind(&task_id).fetch_one(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let now=now_unix();
        if latest_patch_at.is_some_and(|patched_at|now<=patched_at){return Err(err(StatusCode::CONFLICT,"Manual attestation must occur after the latest applied patch"));}
        let evidence=json!({"kind":"manual_attestation","passed":p.passed,"operator":"control_operator",
            "operator_note":p.operator_note.trim(),"evidence_reference":p.evidence_reference.trim(),
            "attested_at_unix":now,"latest_applied_patch_at_unix":latest_patch_at,"fresh_after_latest_patch":true});
        let status=if p.passed{"passed"}else{"failed"};
        sqlx::query("UPDATE agent.acceptance_test_links SET status=$1,compiler_check_id=NULL,evidence_json=$2,updated_at_unix=$3 WHERE id=$4 AND project_id=$5 AND task_id=$6 AND test_kind='manual'")
            .bind(status).bind(&evidence).bind(now).bind(&link_id).bind(&project_id).bind(&task_id)
            .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        crate::postgres_integrity::append_project_audit(&mut tx,&project_id,"acceptance.manual_evidence_attached",Some(&link_id),"control_operator",
            json!({"task_id":task_id,"criterion_id":criterion_id,"passed":p.passed,"operator":"control_operator","evidence_reference":p.evidence_reference.trim()}),now)
            .await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"link_id":link_id,"status":status,"evidence":evidence,"attestation_required_control_token":true,"storage":"postgresql"})));
    }
    let command = ManualAcceptanceEvidenceCommand {
        project_id,
        task_id,
        link_id,
        passed: p.passed,
        operator_note: p.operator_note,
        evidence_reference: p.evidence_reference,
    };
    let task = engineering_writer_task("engineering.acceptance.manual_evidence", 30_000);
    let ticket = state
        .agent_writer
        .submit_manual_acceptance_evidence_task(&task, command)
        .await
        .map_err(engineering_writer_error)?;
    let result = ticket.wait().await.map_err(engineering_writer_error)?;
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Manual acceptance Writer result is missing",
        )
    })?;
    let value = serde_json::from_str::<Value>(payload)
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(value))
}

fn acceptance_evidence_status(check_succeeded: bool, evidence_is_fresh: bool) -> &'static str {
    if !evidence_is_fresh {
        "stale"
    } else if check_succeeded {
        "passed"
    } else {
        "failed"
    }
}

fn acceptance_evidence_is_fresh(started_at_unix: i64, latest_patch_at_unix: Option<i64>) -> bool {
    latest_patch_at_unix.is_none_or(|patched_at| started_at_unix > patched_at)
}

pub fn completion_judge_enforced_status(
    verdict: &str,
    _acceptance_link_count: usize,
) -> Option<&'static str> {
    if verdict == "approve" {
        None
    } else if verdict == "reject" {
        Some("failed")
    } else {
        // A dispatched task with no mapped acceptance evidence is incomplete,
        // not a legacy exemption. Callers decide whether the run is legacy.
        Some("awaiting_user_verification")
    }
}

fn independent_review_is_acceptable(review: Option<&Value>) -> bool {
    review.is_some_and(|value| {
        value.get("status").and_then(Value::as_str) == Some("evidence_consistent")
            && value
                .get("independent_runtime_consultation")
                .and_then(Value::as_bool)
                == Some(true)
            && value.get("write_actions_allowed").and_then(Value::as_bool) == Some(false)
    })
}

fn is_applied_patch_result(item: &Value) -> bool {
    item.get("type").and_then(Value::as_str) == Some("patch_lifecycle")
        && (matches!(
            item.get("status").and_then(Value::as_str),
            Some("applied" | "completed")
        ) || item.pointer("/result/applied").and_then(Value::as_bool) == Some(true)
            || item
                .pointer("/result/batches")
                .and_then(Value::as_array)
                .is_some_and(|batches| {
                    batches.iter().any(|batch| {
                        matches!(
                            batch.get("status").and_then(Value::as_str),
                            Some("applied" | "completed")
                        )
                    })
                }))
}

fn controlled_verification_reports_failure(verification: Option<&Value>) -> bool {
    verification.is_some_and(|value| {
        value.get("status").and_then(Value::as_str) == Some("failed")
            || value.get("passed").and_then(Value::as_bool) == Some(false)
            || value
                .get("exit_code")
                .and_then(Value::as_i64)
                .is_some_and(|code| code != 0)
            || value.get("timed_out").and_then(Value::as_bool) == Some(true)
            || value.get("output_limited").and_then(Value::as_bool) == Some(true)
    })
}

async fn controlled_verification_is_acceptable(
    tx: &mut SqliteConnection,
    project_id: String,
    run_id: String,
    verification: Option<Value>,
) -> Result<bool, sqlx::Error> {
    let Some(value) = verification.as_ref() else {
        return Ok(false);
    };
    if value.get("status").and_then(Value::as_str) != Some("succeeded")
        || value.get("passed").and_then(Value::as_bool) != Some(true)
        || value.get("exit_code").and_then(Value::as_i64) != Some(0)
        || value.get("timed_out").and_then(Value::as_bool) != Some(false)
        || value.get("output_limited").and_then(Value::as_bool) != Some(false)
    {
        return Ok(false);
    }
    let Some(check_id) = value
        .get("check_id")
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .map(str::to_owned)
    else {
        return Ok(false);
    };
    let check = sqlx::query(
        "SELECT c.status,c.exit_code,c.timed_out,c.output_limited,c.started_at_unix
         FROM compiler_checks c
         JOIN agent_run_verification_checks a ON a.check_id=c.id AND a.project_id=c.project_id
         WHERE c.id=? AND c.project_id=? AND a.run_id=?",
    )
    .bind(check_id)
    .bind(project_id.clone())
    .bind(&run_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(check) = check else { return Ok(false) };
    let status: String = check.get("status");
    let exit_code: Option<i64> = check.get("exit_code");
    let timed_out: i64 = check.get("timed_out");
    let output_limited: i64 = check.get("output_limited");
    let started_at: i64 = check.get("started_at_unix");
    let latest_patch_at: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(CAST(strftime('%s',updated_at) AS INTEGER))
         FROM project_patch_batches
         WHERE project_id=? AND task_id IN (
             SELECT DISTINCT task_id FROM agent_task_dispatches
             WHERE project_id=? AND agent_run_id=?
         ) AND status='applied'",
    )
    .bind(project_id.clone())
    .bind(project_id.clone())
    .bind(run_id.clone())
    .fetch_one(&mut *tx)
    .await?;
    Ok(status == "succeeded"
        && exit_code == Some(0)
        && timed_out == 0
        && output_limited == 0
        && latest_patch_at.is_none_or(|patched_at| started_at > patched_at))
}

pub async fn record_completion_judgement_in_transaction(
    tx: &mut SqliteConnection,
    project_id: String,
    run_id: String,
    run_status: String,
    results: Value,
) -> Result<Value, sqlx::Error> {
    let task_ids:Vec<String>=sqlx::query_scalar(
        "SELECT DISTINCT task_id FROM agent_task_dispatches WHERE project_id=? AND agent_run_id=? ORDER BY task_id"
    ).bind(project_id.clone()).bind(run_id.clone()).fetch_all(&mut *tx).await?;
    let mut links = Vec::new();
    for task_id in &task_ids {
        let mut task_links = sqlx::query(
            "SELECT id,task_id,criterion_id,status,test_kind,test_ref,compiler_check_id
             FROM acceptance_test_links WHERE project_id=? AND task_id=? ORDER BY criterion_id,id",
        )
        .bind(project_id.clone())
        .bind(task_id.clone())
        .fetch_all(&mut *tx)
        .await?;
        links.append(&mut task_links);
    }
    let link_evidence:Vec<Value>=links.iter().map(|r|json!({"link_id":r.get::<String,_>("id"),
        "task_id":r.get::<String,_>("task_id"),"criterion_id":r.get::<String,_>("criterion_id"),
        "status":r.get::<String,_>("status"),"test_kind":r.get::<String,_>("test_kind"),"test_ref":r.get::<String,_>("test_ref"),
        "compiler_check_id":r.get::<Option<String>,_>("compiler_check_id")})).collect();
    // A run is not complete if even one dispatched task has no acceptance mapping.
    // Checking only the flattened link list would allow another task's passing
    // links to hide a completely unmapped dispatched task.
    let all_dispatched_tasks_mapped = !task_ids.is_empty()
        && task_ids.iter().all(|task_id| {
            links
                .iter()
                .any(|link| link.get::<String, _>("task_id").as_str() == task_id.as_str())
        });
    let items = results.as_array().cloned().unwrap_or_default();
    let latest_applied_patch_index = items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| is_applied_patch_result(item).then_some(index))
        .next_back();
    let review_index = items.iter().rposition(|v| {
        v.get("type").and_then(Value::as_str) == Some("independent_post_change_review")
    });
    let review = review_index.map(|index| &items[index]);
    let latest_applied_patch_at_unix: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(CAST(strftime('%s',updated_at) AS INTEGER))
         FROM project_patch_batches
         WHERE project_id=? AND task_id IN (
             SELECT DISTINCT task_id FROM agent_task_dispatches
             WHERE project_id=? AND agent_run_id=?
         ) AND status='applied'",
    )
    .bind(project_id.clone())
    .bind(project_id.clone())
    .bind(run_id.clone())
    .fetch_one(&mut *tx)
    .await?;
    let review_after_latest_patch = review_index.is_some_and(|index| {
        latest_applied_patch_index.is_none_or(|patch_index| index > patch_index)
            && review
                .and_then(|value| value.get("reviewed_at_unix"))
                .and_then(Value::as_i64)
                .is_some_and(|reviewed_at| {
                    latest_applied_patch_at_unix.is_none_or(|patched_at| reviewed_at > patched_at)
                })
    });
    let review_ok = review_after_latest_patch && independent_review_is_acceptable(review);
    let verification = items
        .iter()
        .rev()
        .find(|v| v.get("type").and_then(Value::as_str) == Some("controlled_verification"));
    let verification_ok = controlled_verification_is_acceptable(
        tx,
        project_id.clone(),
        run_id.clone(),
        verification.cloned(),
    )
    .await?;
    let verification_failed = controlled_verification_reports_failure(verification);
    let any_failed = links
        .iter()
        .any(|r| r.get::<String, _>("status") == "failed")
        || verification_failed;
    let all_links_passed = !links.is_empty()
        && links
            .iter()
            .all(|r| r.get::<String, _>("status") == "passed");
    let (verdict, rationale) = if any_failed
        || verification.is_some_and(|v| v.get("passed").and_then(Value::as_bool) == Some(false))
    {
        (
            "reject",
            "At least one mapped acceptance test or executable verification failed.",
        )
    } else if matches!(
        run_status.as_str(),
        "completed" | "awaiting_user_verification"
    ) && all_dispatched_tasks_mapped
        && all_links_passed
        && review_ok
        && verification_ok
    {
        ("approve","Every dispatched task has acceptance mappings; all mapped acceptance tests passed, executable verification passed, and an independent-runtime post-change review is evidence-consistent.")
    } else {
        ("defer","One or more dispatched tasks lack acceptance mappings, or required acceptance evidence, fresh executable verification, or independent-runtime review evidence is missing or incomplete.")
    };
    let evidence = json!({"task_ids":task_ids,"acceptance_links":link_evidence,"acceptance_link_count":links.len(),
        "all_dispatched_tasks_mapped":all_dispatched_tasks_mapped,
        "unmapped_dispatched_task_ids":task_ids.iter().filter(|task_id|
            !links.iter().any(|link|link.get::<String,_>("task_id").as_str()==task_id.as_str())).cloned().collect::<Vec<_>>(),
        "all_acceptance_links_passed":all_links_passed,"independent_review_present":review.is_some(),
        "independent_review_acceptable":review_ok,
        "independent_review_after_latest_patch":review_after_latest_patch,
        "independent_review_reviewed_at_unix":review.and_then(|v|v.get("reviewed_at_unix")).cloned().unwrap_or(Value::Null),
        "latest_applied_patch_at_unix":latest_applied_patch_at_unix,
        "independent_review_status":review.and_then(|v|v.get("status")).cloned().unwrap_or(Value::Null),
        "controlled_verification_present":verification.is_some(),"controlled_verification_passed":verification_ok,
        "controlled_verification_failed":verification_failed,
        "agent_run_status":run_status.clone()});
    let input = json!({
        "run_id": run_id.clone(),
        "results": results.clone(),
        "evidence": evidence.clone(),
    })
    .to_string();
    let input_sha256 = hex::encode(sha2::Sha256::digest(input.as_bytes()));
    let id = Uuid::new_v4().to_string();
    let now = now_unix();
    sqlx::query("INSERT INTO independent_completion_judgements(id,project_id,run_id,judge_identity,verdict,rationale,evidence_json,input_sha256,created_at_unix) VALUES(?,?,?,'crai-deterministic-evidence-judge/1',?,?,?,?,?) ON CONFLICT(project_id,run_id,judge_identity,input_sha256) DO NOTHING")
        .bind(&id)
        .bind(project_id.clone())
        .bind(run_id.clone())
        .bind(verdict)
        .bind(rationale)
        .bind(evidence.to_string())
        .bind(&input_sha256)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    record_internal_engineering_event_in_transaction(
        tx,
        InternalEngineeringEventInput {
            project_id: project_id.clone(),
            run_id: Some(run_id.clone()),
            task_id: None,
            component: "completion_judge".to_owned(),
            event_type: "judgement_recorded".to_owned(),
            severity: if verdict == "reject" {
            "warning".to_owned()
        } else {
            "info".to_owned()
        },
            duration_ms: None,
            details: json!({"verdict":verdict,"acceptance_link_count":links.len(),
            "dispatched_task_count":task_ids.len(),"review_acceptable":review_ok,
            "review_after_latest_patch":review_after_latest_patch,"controlled_verification_passed":verification_ok}),
        },
    ).await?;
    Ok(
        json!({"run_id":run_id.clone(),"verdict":verdict,"rationale":rationale,"evidence":evidence,
        "input_sha256":input_sha256,"judge_identity":"crai-deterministic-evidence-judge/1",
        "independent_of_agent_model":true,"recorded":true,
        "enforcement":"acceptance-mapped runs require approve; unmapped legacy runs retain the existing completion gate"}),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionJudgeCommand {
    pub project_id: String,
    pub run_id: String,
}

pub async fn run_completion_judge_in_transaction(
    connection: &mut SqliteConnection,
    command: &CompletionJudgeCommand,
) -> Result<Value, String> {
    let run = sqlx::query("SELECT status,result_json FROM agent_runs WHERE id=? AND project_id=?")
        .bind(&command.run_id)
        .bind(&command.project_id)
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| format!("Completion judgement run lookup failed: {error}"))?
        .ok_or_else(|| "RUN_NOT_FOUND: Agent Run not found".to_owned())?;
    let run_status: String = run.get("status");
    if run_status == "running" {
        return Err(
            "RUN_STATE_CONFLICT: Independent completion judgement requires a stopped Agent Run"
                .into(),
        );
    }
    let results: Value =
        serde_json::from_str(&run.get::<String, _>("result_json")).unwrap_or(json!([]));
    let mut judgement = record_completion_judgement_in_transaction(
        connection,
        command.project_id.clone(),
        command.run_id.clone(),
        run_status.clone(),
        results,
    )
    .await
    .map_err(|error| format!("Completion judgement evaluation failed: {error}"))?;
    let verdict = judgement
        .get("verdict")
        .and_then(Value::as_str)
        .unwrap_or("defer");
    let transition = if run_status == "awaiting_user_verification"
        && matches!(verdict, "approve" | "reject")
    {
        let next_status = if verdict == "approve" {
            "completed"
        } else {
            "failed"
        };
        let rationale = judgement
            .get("rationale")
            .and_then(Value::as_str)
            .unwrap_or("Independent completion evidence rejected the run.");
        let now = now_unix();
        let updated = sqlx::query(
            "UPDATE agent_runs SET status=?,error_text=?,updated_at_unix=?,finished_at_unix=?
             WHERE id=? AND project_id=? AND status='awaiting_user_verification'",
        )
        .bind(next_status)
        .bind(if verdict == "approve" {
            None
        } else {
            Some(rationale)
        })
        .bind(now)
        .bind(now)
        .bind(&command.run_id)
        .bind(&command.project_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Completion judgement run transition failed: {error}"))?;
        if updated.rows_affected() != 1 {
            return Err(
                "RUN_STATE_CONFLICT: Agent Run status changed during completion judgement".into(),
            );
        }
        let task_status = if verdict == "approve" {
            "completed"
        } else {
            "failed"
        };
        sqlx::query(
            "UPDATE project_tasks SET status=?,updated_at=CURRENT_TIMESTAMP
             WHERE project_id=? AND status='implemented'
               AND id IN (
                   SELECT DISTINCT task_id FROM agent_task_dispatches
                   WHERE project_id=? AND agent_run_id=? AND status='completed'
               )
               AND NOT EXISTS(
                   SELECT 1 FROM agent_task_dispatches active
                   WHERE active.project_id=project_tasks.project_id
                     AND active.task_id=project_tasks.id AND active.status IN ('claimed','running')
               )",
        )
        .bind(task_status)
        .bind(&command.project_id)
        .bind(&command.project_id)
        .bind(&command.run_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Completion judgement task transition failed: {error}"))?;
        sqlx::query(
            "UPDATE agent_run_execution_state SET current_stage=?,stage_budget_seconds=0,
             stage_started_at_unix=?,deadline_at_unix=?,updated_at_unix=?,revision=revision+1
             WHERE project_id=? AND run_id=?",
        )
        .bind(next_status)
        .bind(now)
        .bind(now)
        .bind(now)
        .bind(&command.project_id)
        .bind(&command.run_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Completion judgement execution-state update failed: {error}"))?;
        agent_control::record_event_in_transaction(
            connection,
            &command.project_id,
            "agent_run.completion_judge_transition",
            Some(&command.run_id),
            json!({
                "from":"awaiting_user_verification",
                "to":next_status,
                "verdict":verdict
            }),
        )
        .await
        .map_err(|error| format!("Completion judgement audit append failed: {error}"))?;
        Some(next_status)
    } else {
        None
    };
    if let Some(object) = judgement.as_object_mut() {
        object.insert(
            "run_status_transition".into(),
            transition.map(|value| json!(value)).unwrap_or(Value::Null),
        );
    }
    Ok(judgement)
}

async fn controlled_verification_is_acceptable_postgres(
    tx:&mut sqlx::Transaction<'_,sqlx::Postgres>,project_id:&str,run_id:&str,verification:Option<&Value>
)->Result<bool,sqlx::Error>{
    let Some(value)=verification else{return Ok(false)};
    if value.get("status").and_then(Value::as_str)!=Some("succeeded")
        || value.get("passed").and_then(Value::as_bool)!=Some(true)
        || value.get("exit_code").and_then(Value::as_i64)!=Some(0)
        || value.get("timed_out").and_then(Value::as_bool)!=Some(false)
        || value.get("output_limited").and_then(Value::as_bool)!=Some(false){return Ok(false);}
    let Some(check_id)=value.get("check_id").and_then(Value::as_str).filter(|v|!v.trim().is_empty()) else{return Ok(false)};
    let check=sqlx::query("SELECT c.status,c.exit_code,c.timed_out,c.output_limited,c.started_at_unix FROM agent.compiler_checks c JOIN agent.agent_run_verification_checks a ON a.check_id=c.id AND a.project_id=c.project_id WHERE c.id=$1 AND c.project_id=$2 AND a.run_id=$3")
        .bind(check_id).bind(project_id).bind(run_id).fetch_optional(&mut **tx).await?;
    let Some(check)=check else{return Ok(false)};
    let status:String=check.get("status");let exit_code:Option<i64>=check.get("exit_code");
    let timed_out:bool=check.get("timed_out");let output_limited:bool=check.get("output_limited");
    let started_at:i64=check.get("started_at_unix");
    let latest_patch_at:Option<i64>=sqlx::query_scalar("SELECT MAX(EXTRACT(EPOCH FROM batch.updated_at)::bigint) FROM agent.project_patch_batches batch WHERE batch.project_id=$1 AND batch.task_id IN (SELECT DISTINCT task_id FROM agent.agent_task_dispatches WHERE project_id=$1 AND agent_run_id=$2) AND batch.status='applied'")
        .bind(project_id).bind(run_id).fetch_one(&mut **tx).await?;
    Ok(status=="succeeded"&&exit_code==Some(0)&&!timed_out&&!output_limited&&latest_patch_at.is_none_or(|patched|started_at>patched))
}

async fn run_completion_judge_postgres(pool:&PgPool,command:&CompletionJudgeCommand)->ApiResult{
    let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let run=sqlx::query("SELECT status,result_json FROM agent.agent_runs WHERE id=$1 AND project_id=$2 FOR UPDATE")
        .bind(&command.run_id).bind(&command.project_id).fetch_optional(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
        .ok_or_else(||err(StatusCode::NOT_FOUND,"Agent Run not found"))?;
    let run_status:String=run.get("status");
    if run_status=="running"{return Err(err(StatusCode::CONFLICT,"Independent completion judgement requires a stopped Agent Run"));}
    let results:Value=run.get("result_json");
    let task_ids:Vec<String>=sqlx::query_scalar("SELECT DISTINCT task_id FROM agent.agent_task_dispatches WHERE project_id=$1 AND agent_run_id=$2 ORDER BY task_id")
        .bind(&command.project_id).bind(&command.run_id).fetch_all(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let links=sqlx::query("SELECT id,task_id,criterion_id,status,test_kind,test_ref,compiler_check_id FROM agent.acceptance_test_links WHERE project_id=$1 AND task_id=ANY($2::text[]) ORDER BY task_id,criterion_id,id")
        .bind(&command.project_id).bind(&task_ids).fetch_all(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let link_evidence:Vec<Value>=links.iter().map(|r|json!({"link_id":r.get::<String,_>("id"),"task_id":r.get::<String,_>("task_id"),
        "criterion_id":r.get::<String,_>("criterion_id"),"status":r.get::<String,_>("status"),"test_kind":r.get::<String,_>("test_kind"),
        "test_ref":r.get::<String,_>("test_ref"),"compiler_check_id":r.get::<Option<String>,_>("compiler_check_id")})).collect();
    let all_dispatched_tasks_mapped=!task_ids.is_empty()&&task_ids.iter().all(|task|links.iter().any(|link|link.get::<String,_>("task_id").as_str()==task.as_str()));
    let items=results.as_array().cloned().unwrap_or_default();
    let latest_patch_index=items.iter().enumerate().filter_map(|(index,item)|is_applied_patch_result(item).then_some(index)).next_back();
    let review_index=items.iter().rposition(|item|item.get("type").and_then(Value::as_str)==Some("independent_post_change_review"));
    let review=review_index.map(|index|&items[index]);
    let latest_patch_at:Option<i64>=sqlx::query_scalar("SELECT MAX(EXTRACT(EPOCH FROM updated_at)::bigint) FROM agent.project_patch_batches WHERE project_id=$1 AND task_id=ANY($2::text[]) AND status='applied'")
        .bind(&command.project_id).bind(&task_ids).fetch_one(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let review_after_patch=review_index.is_some_and(|index|latest_patch_index.is_none_or(|patch_index|index>patch_index)
        &&review.and_then(|v|v.get("reviewed_at_unix")).and_then(Value::as_i64).is_some_and(|reviewed|latest_patch_at.is_none_or(|patched|reviewed>patched)));
    let review_ok=review_after_patch&&independent_review_is_acceptable(review);
    let verification=items.iter().rev().find(|item|item.get("type").and_then(Value::as_str)==Some("controlled_verification"));
    let verification_ok=controlled_verification_is_acceptable_postgres(&mut tx,&command.project_id,&command.run_id,verification).await
        .map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let verification_failed=controlled_verification_reports_failure(verification);
    let any_failed=links.iter().any(|r|r.get::<String,_>("status")=="failed")||verification_failed;
    let all_passed=!links.is_empty()&&links.iter().all(|r|r.get::<String,_>("status")=="passed");
    let (verdict,rationale)=if any_failed||verification.is_some_and(|v|v.get("passed").and_then(Value::as_bool)==Some(false)){
        ("reject","At least one mapped acceptance test or executable verification failed.")
    }else if matches!(run_status.as_str(),"completed"|"awaiting_user_verification")&&all_dispatched_tasks_mapped&&all_passed&&review_ok&&verification_ok{
        ("approve","Every dispatched task has acceptance mappings; all mapped acceptance tests passed, executable verification passed, and an independent-runtime post-change review is evidence-consistent.")
    }else{("defer","One or more dispatched tasks lack acceptance mappings, or required acceptance evidence, fresh executable verification, or independent-runtime review evidence is missing or incomplete.")};
    let evidence=json!({"task_ids":task_ids,"acceptance_links":link_evidence,"acceptance_link_count":links.len(),
        "all_dispatched_tasks_mapped":all_dispatched_tasks_mapped,
        "unmapped_dispatched_task_ids":task_ids.iter().filter(|task|!links.iter().any(|link|link.get::<String,_>("task_id").as_str()==task.as_str())).cloned().collect::<Vec<_>>(),
        "all_acceptance_links_passed":all_passed,"independent_review_present":review.is_some(),"independent_review_acceptable":review_ok,
        "independent_review_after_latest_patch":review_after_patch,"independent_review_reviewed_at_unix":review.and_then(|v|v.get("reviewed_at_unix")).cloned().unwrap_or(Value::Null),
        "latest_applied_patch_at_unix":latest_patch_at,"independent_review_status":review.and_then(|v|v.get("status")).cloned().unwrap_or(Value::Null),
        "controlled_verification_present":verification.is_some(),"controlled_verification_passed":verification_ok,
        "controlled_verification_failed":verification_failed,"agent_run_status":run_status});
    let input=json!({"run_id":command.run_id,"results":results,"evidence":evidence});
    let input_sha256=hex::encode(sha2::Sha256::digest(input.to_string().as_bytes()));
    let id=Uuid::new_v4().to_string();let now=now_unix();
    sqlx::query("INSERT INTO agent.independent_completion_judgements(id,project_id,run_id,judge_identity,verdict,rationale,evidence_json,input_sha256,created_at_unix) VALUES($1,$2,$3,'crai-deterministic-evidence-judge/1',$4,$5,$6,$7,$8) ON CONFLICT(project_id,run_id,judge_identity,input_sha256) DO NOTHING")
        .bind(&id).bind(&command.project_id).bind(&command.run_id).bind(verdict).bind(rationale).bind(&evidence).bind(&input_sha256).bind(now)
        .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let transition=if run_status=="awaiting_user_verification"&&matches!(verdict,"approve"|"reject"){
        let next=if verdict=="approve"{"completed"}else{"failed"};
        let updated=sqlx::query("UPDATE agent.agent_runs SET status=$1,error_text=$2,updated_at_unix=$3,finished_at_unix=$3 WHERE id=$4 AND project_id=$5 AND status='awaiting_user_verification'")
            .bind(next).bind(if verdict=="approve"{None}else{Some(rationale)}).bind(now).bind(&command.run_id).bind(&command.project_id)
            .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if updated.rows_affected()!=1{return Err(err(StatusCode::CONFLICT,"Agent Run status changed during completion judgement"));}
        let task_status=if verdict=="approve"{"completed"}else{"failed"};
        sqlx::query("UPDATE agent.project_tasks task SET status=$1,updated_at=now() WHERE task.project_id=$2 AND task.status='implemented' AND task.id IN (SELECT DISTINCT dispatch.task_id FROM agent.agent_task_dispatches dispatch WHERE dispatch.project_id=$2 AND dispatch.agent_run_id=$3 AND dispatch.status='completed') AND NOT EXISTS(SELECT 1 FROM agent.agent_task_dispatches active WHERE active.project_id=task.project_id AND active.task_id=task.id AND active.status IN ('claimed','running'))")
            .bind(task_status).bind(&command.project_id).bind(&command.run_id).execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        sqlx::query("UPDATE agent.agent_run_execution_state SET current_stage=$1,stage_budget_seconds=0,stage_started_at_unix=$2,deadline_at_unix=$2,updated_at_unix=$2,revision=revision+1 WHERE project_id=$3 AND run_id=$4")
            .bind(next).bind(now).bind(&command.project_id).bind(&command.run_id).execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        crate::postgres_integrity::append_project_audit(&mut tx,&command.project_id,"agent_run.completion_judge_transition",Some(&command.run_id),"crai-deterministic-evidence-judge/1",
            json!({"from":"awaiting_user_verification","to":next,"verdict":verdict}),now).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        Some(next)
    }else{
        crate::postgres_integrity::append_project_audit(&mut tx,&command.project_id,"agent_run.completion_judged",Some(&command.run_id),"crai-deterministic-evidence-judge/1",
            json!({"verdict":verdict,"acceptance_link_count":links.len(),"review_acceptable":review_ok,"controlled_verification_passed":verification_ok}),now)
            .await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        None
    };
    tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    Ok(Json(json!({"run_id":command.run_id,"verdict":verdict,"rationale":rationale,"evidence":evidence,"input_sha256":input_sha256,
        "judge_identity":"crai-deterministic-evidence-judge/1","independent_of_agent_model":true,"recorded":true,
        "run_status_transition":transition,"storage":"postgresql",
        "enforcement":"acceptance-mapped runs require approve; unmapped legacy runs retain the existing completion gate"})))
}

pub async fn run_completion_judge(
    State(state): State<Arc<AppState>>,
    Path((project_id, run_id)): Path<(String, String)>,
) -> ApiResult {
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    agent_control::require_permission(&state,&project_id,"workspace.write","project").await?;
    let command=CompletionJudgeCommand{project_id,run_id};
    if postgres_enabled{
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Completion Judge repository is unavailable"))?.agent;
        return run_completion_judge_postgres(pool,&command).await;
    }
    let task = engineering_writer_task("engineering.completion_judge", 60_000);
    let ticket = state
        .agent_writer
        .submit_completion_judge_task(&task, command)
        .await
        .map_err(engineering_writer_error)?;
    let result = ticket.wait().await.map_err(engineering_writer_error)?;
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Completion judgement Writer result is missing",
        )
    })?;
    let value = serde_json::from_str::<Value>(payload)
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(value))
}

#[derive(Deserialize)]
pub struct MemoryLifecycleInput {
    state: String,
    reason: String,
    evidence: Value,
}
pub async fn update_memory_lifecycle(
    State(state): State<Arc<AppState>>,
    Path(experience_id): Path<String>,
    headers: HeaderMap,
    Json(p): Json<MemoryLifecycleInput>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    if !matches!(p.state.as_str(), "active" | "quarantined" | "archived")
        || !bounded_text(&p.reason, 2048)
        || p.evidence.to_string().len() > 8192
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid experience lifecycle transition",
        ));
    }
    let id=Uuid::new_v4().to_string();
    let now=now_unix();
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Lifecycle repository is unavailable"))?.agent;
        let inserted=sqlx::query("INSERT INTO agent.cognitive_experience_lifecycle_events(id,experience_id,state,reason,evidence_json,evaluated_by,created_at_unix) SELECT $1,$2,$3,$4,$5,'control_operator',$6 WHERE EXISTS(SELECT 1 FROM agent.cognitive_experiences WHERE id=$2)")
            .bind(&id).bind(&experience_id).bind(&p.state).bind(p.reason.trim()).bind(&p.evidence).bind(now)
            .execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if inserted.rows_affected()==0{return Err(err(StatusCode::NOT_FOUND,"Cognitive experience not found"));}
        return Ok(Json(json!({"id":id,"experience_id":experience_id,"state":p.state,"recorded":true,"storage":"postgresql","policy":"Lifecycle changes are append-only; archived memories are retained, not silently deleted."})));
    }
    state.agent_writer.execute(
        "cognitive-experience-lifecycle-append",
        vec![
            crate::sqlite_writer::WriteStatement::new(
                "INSERT INTO cognitive_experience_lifecycle_events(id,experience_id,state,reason,evidence_json,evaluated_by,created_at_unix) SELECT ?,?,?,?,?,?,? WHERE EXISTS(SELECT 1 FROM cognitive_experiences WHERE id=?)",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(experience_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(p.state.clone()),
                    crate::sqlite_writer::SqliteValue::Text(p.reason.trim().to_owned()),
                    crate::sqlite_writer::SqliteValue::Text(p.evidence.to_string()),
                    crate::sqlite_writer::SqliteValue::Text("control_operator".into()),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                    crate::sqlite_writer::SqliteValue::Text(experience_id.clone()),
                ],
            )
            .expect_rows_affected(1),
        ],
    )
    .await
    .map_err(|error| {
        let status = if error.contains("expected 1 affected row") {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        };
        err(status, error)
    })?;
    Ok(Json(
        json!({"id":id,"experience_id":experience_id,"state":p.state,"recorded":true,"policy":"Lifecycle changes are append-only; archived memories are retained, not silently deleted."}),
    ))
}
fn classify_memory_lifecycle(
    outcome_class: &str,
    confidence: f64,
    age_days: f64,
) -> (&'static str, &'static str) {
    if outcome_class == "failure_or_unresolved" {
        ("active","Failure experience is retained as an anti-pattern; it is not promoted as a successful recipe.")
    } else if outcome_class == "verified_success" && confidence >= 0.65 {
        (
            "active",
            "Verified success has independent provenance and sufficient confidence.",
        )
    } else if age_days > 365.0 && confidence < 0.35 {
        (
            "archived",
            "Low-confidence experience is older than the retention review horizon.",
        )
    } else if outcome_class == "reported_success_unverified" {
        (
            "quarantined",
            "Success is reported without sufficient independent verification provenance.",
        )
    } else {
        (
            "quarantined",
            "Outcome or provenance is insufficient for automatic promotion.",
        )
    }
}

pub async fn evaluate_memory_lifecycle_in_transaction(
    connection: &mut SqliteConnection,
    experience_id: &str,
) -> Result<Value, String> {
    let row=sqlx::query("SELECT category,outcome,confidence,verification_status,source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,verified_at_unix,created_at FROM cognitive_experiences WHERE id=?")
        .bind(experience_id).fetch_optional(&mut *connection).await.map_err(|error| format!("Memory lifecycle evaluation failed: {error}"))?
         .ok_or_else(|| "EXPERIENCE_NOT_FOUND: Cognitive experience not found".to_owned())?;
    let category: String = row.get("category");
    let outcome: String = row.get("outcome");
    let confidence: f64 = row.get("confidence");
    let verification_status: String = row
        .try_get("verification_status")
        .unwrap_or_else(|_| "unverified".into());
    let source_run: Option<String> = row.try_get("source_run_id").ok().flatten();
    let verification_run: Option<String> = row.try_get("verification_run_id").ok().flatten();
    let artifact_path: Option<String> = row.try_get("artifact_path").ok().flatten();
    let artifact_hash: String = row.try_get("artifact_sha256").unwrap_or_default();
    let verifier: String = row.try_get("verifier_identity").unwrap_or_default();
    let verified_at: Option<i64> = row.try_get("verified_at_unix").ok().flatten();
    let provenance = crate::cognitive_memory::experience_provenance_is_valid(
        source_run.as_deref(),
        verification_run.as_deref(),
        artifact_path.as_deref(),
        &artifact_hash,
        &verifier,
        verified_at,
        &verification_status,
    );
    let outcome_class = crate::cognitive_memory::experience_outcome_class_with_provenance(
        crate::cognitive_memory::ExperienceOutcomeProvenance {
            outcome: &outcome,
            source_run_id: source_run.as_deref(),
            verification_run_id: verification_run.as_deref(),
            artifact_path: artifact_path.as_deref(),
            artifact_sha256: &artifact_hash,
            verifier_identity: &verifier,
            verified_at_unix: verified_at,
            verification_status: &verification_status,
        },
    );
    let age_days: f64 = sqlx::query_scalar("SELECT MAX(0.0,julianday('now')-julianday(?))")
        .bind(row.get::<String, _>("created_at"))
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| format!("Memory lifecycle evaluation failed: {error}"))?;
    let (next_state, reason) = classify_memory_lifecycle(outcome_class, confidence, age_days);
    let evidence = json!({"category":category,"outcome_class":outcome_class,
        "confidence":confidence,"verification_status":verification_status,"provenance_valid":provenance,"age_days":age_days});
    let id = Uuid::new_v4().to_string();
    let now = now_unix();
    sqlx::query("INSERT INTO cognitive_experience_lifecycle_events(id,experience_id,state,reason,evidence_json,evaluated_by,created_at_unix) VALUES(?,?,?,?,?,'crai-memory-lifecycle-policy/1',?)")
         .bind(&id).bind(experience_id).bind(next_state).bind(reason).bind(evidence.to_string()).bind(now)
        .execute(&mut *connection).await.map_err(|error| format!("Memory lifecycle evaluation failed: {error}"))?;

    Ok(json!({
        "experience_id": experience_id,
        "state": next_state,
        "reason": reason,
        "evidence": evidence,
        "recorded": true,
        "policy": "Evaluation never deletes memory. Quarantine and archive are reversible lifecycle states."
    }))
}

pub async fn evaluate_memory_lifecycle(
    State(state): State<Arc<AppState>>,
    Path(experience_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = now_unix().saturating_mul(1000).max(1);
    let task = crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.engineering_intelligence".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: "cognitive_memory.evaluate_one".into(),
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
        .submit_cognitive_memory_evaluate_one_task(&task, experience_id)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let result = ticket.wait().await.map_err(|error| {
        if error.contains("EXPERIENCE_NOT_FOUND:") {
            err(StatusCode::NOT_FOUND, error)
        } else {
            err(StatusCode::INTERNAL_SERVER_ERROR, error)
        }
    })?;
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Memory lifecycle result is missing",
        )
    })?;
    let value = serde_json::from_str::<Value>(payload)
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(value))
}

pub async fn memory_lifecycle_status(
    State(state): State<Arc<AppState>>,
    Path(experience_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Lifecycle repository is unavailable"))?.agent;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.cognitive_experiences WHERE id=$1)").bind(&experience_id).fetch_one(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if !exists{return Err(err(StatusCode::NOT_FOUND,"Cognitive experience not found"));}
        let row=sqlx::query("SELECT state,reason,evidence_json,evaluated_by,created_at_unix FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=$1 ORDER BY created_at_unix DESC,id DESC LIMIT 1")
            .bind(&experience_id).fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(match row {Some(r)=>json!({"experience_id":experience_id,"state":r.get::<String,_>("state"),"reason":r.get::<String,_>("reason"),"evidence":r.get::<Value,_>("evidence_json"),"evaluated_by":r.get::<String,_>("evaluated_by"),"updated_at_unix":r.get::<i64,_>("created_at_unix")}),None=>json!({"experience_id":experience_id,"state":"quarantined","lifecycle_recorded":false,"reason":"No lifecycle evaluation is available; the experience is excluded from retrieval."})}));
    }
    let exists: i64 =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM cognitive_experiences WHERE id=?)")
            .bind(&experience_id).fetch_one(&state.agent_db).await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if exists != 1 {
        return Err(err(StatusCode::NOT_FOUND, "Cognitive experience not found"));
    }
    evaluate_pending_experiences_queued(&state.agent_db, &state.agent_writer, 1000)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let row=sqlx::query("SELECT state,reason,evidence_json,evaluated_by,created_at_unix FROM cognitive_experience_lifecycle_events WHERE experience_id=? ORDER BY created_at_unix DESC,id DESC LIMIT 1")
        .bind(&experience_id).fetch_optional(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    Ok(Json(match row {
        Some(r) => {
            json!({"experience_id":experience_id,"state":r.get::<String,_>("state"),"reason":r.get::<String,_>("reason"),
        "evidence":serde_json::from_str::<Value>(&r.get::<String,_>("evidence_json")).unwrap_or(json!({})),"evaluated_by":r.get::<String,_>("evaluated_by"),"updated_at_unix":r.get::<i64,_>("created_at_unix")})
        }
        None => {
            json!({"experience_id":experience_id,"state":"quarantined","lifecycle_recorded":false,
            "reason":"No lifecycle evaluation is available; the experience is excluded from retrieval."})
        }
    }))
}

#[derive(Deserialize)]
pub struct EngineeringEventInput {
    run_id: Option<String>,
    task_id: Option<String>,
    component: String,
    event_type: String,
    severity: String,
    duration_ms: Option<i64>,
    details: Value,
}

async fn validate_observability_context(
    pool: SqlitePool,
    project_id: String,
    run_id: Option<String>,
    task_id: Option<String>,
) -> Result<(), String> {
    let mut connection = pool.acquire().await.map_err(|error| error.to_string())?;
    if let Some(run_id) = run_id.as_deref() {
        let exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_runs WHERE id=? AND project_id=?)",
        )
        .bind(run_id)
        .bind(project_id.clone())
        .fetch_one(&mut *connection)
        .await
        .map_err(|e| e.to_string())?;
        if exists != 1 {
            return Err("Observability run_id does not belong to this project".into());
        }
    }
    if let Some(task_id) = task_id.as_deref() {
        let exists: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_tasks WHERE id=? AND project_id=?)",
        )
        .bind(task_id)
        .bind(project_id.clone())
        .fetch_one(&mut *connection)
        .await
        .map_err(|e| e.to_string())?;
        if exists != 1 {
            return Err("Observability task_id does not belong to this project".into());
        }
    }
    if let (Some(run_id), Some(task_id)) = (run_id, task_id) {
        let linked:i64=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent_task_dispatches WHERE project_id=? AND agent_run_id=? AND task_id=?)"
        ).bind(project_id.clone()).bind(run_id.clone()).bind(task_id.clone()).fetch_one(&mut *connection).await.map_err(|e|e.to_string())?;
        if linked != 1 {
            return Err("Observability task_id is not dispatched by the supplied run_id".into());
        }
    }
    Ok(())
}

pub(crate) struct InternalEngineeringEventInput {
    pub(crate) project_id: String,
    pub(crate) run_id: Option<String>,
    pub(crate) task_id: Option<String>,
    pub(crate) component: String,
    pub(crate) event_type: String,
    pub(crate) severity: String,
    pub(crate) duration_ms: Option<i64>,
    pub(crate) details: Value,
}

pub async fn record_internal_engineering_event_in_transaction(
    tx: &mut SqliteConnection,
    input: InternalEngineeringEventInput,
) -> Result<(), sqlx::Error> {
    let InternalEngineeringEventInput {
        project_id,
        run_id,
        task_id,
        component,
        event_type,
        severity,
        duration_ms,
        details,
    } = input;
    if !bounded_text(&component, 64)
        || !bounded_text(&event_type, 128)
        || !matches!(
            severity.as_str(),
            "debug" | "info" | "warning" | "error" | "critical"
        )
        || duration_ms.is_some_and(|value| value < 0)
        || details.to_string().len() > 16 * 1024
    {
        return Err(sqlx::Error::Protocol(
            "Invalid internal engineering observability event".into(),
        ));
    }
    sqlx::query("INSERT INTO engineering_observability_events
        (id,project_id,run_id,task_id,component,event_type,severity,duration_ms,details_json,created_at_unix)
        VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(Uuid::new_v4().to_string()).bind(project_id).bind(run_id).bind(task_id)
        .bind(component).bind(event_type).bind(severity).bind(duration_ms)
        .bind(details.to_string()).bind(now_unix()).execute(&mut *tx).await?;
    Ok(())
}

pub(crate) struct AgentRuntimeEventInput {
    pub(crate) project_id: String,
    pub(crate) run_id: String,
    pub(crate) task_id: Option<String>,
    pub(crate) role: String,
    pub(crate) event_type: String,
    pub(crate) severity: String,
    pub(crate) duration_ms: Option<i64>,
    pub(crate) details: Value,
}

pub async fn record_agent_runtime_event(
    pool:SqlitePool,
    writer:&crate::sqlite_writer::SqliteWriteQueue,
    postgres:Option<&crate::postgres::PostgresPools>,
    input:AgentRuntimeEventInput,
)->Result<(),String>{
    let AgentRuntimeEventInput {
        project_id,
        run_id,
        task_id,
        role,
        event_type,
        severity,
        duration_ms,
        details,
    } = input;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled{
        let pg=postgres.ok_or_else(||"PostgreSQL Engineering Intelligence repository is unavailable".to_owned())?;
        let run_exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)")
            .bind(&run_id).bind(&project_id).fetch_one(&pg.agent).await.map_err(|e|e.to_string())?;
        if !run_exists{return Err("Agent runtime observability run does not belong to this project".into());}
        if let Some(task_id)=task_id.as_deref(){
            let linked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.agent_task_dispatches WHERE project_id=$1 AND agent_run_id=$2 AND task_id=$3)")
                .bind(&project_id).bind(&run_id).bind(task_id).fetch_one(&pg.agent).await.map_err(|e|e.to_string())?;
            if !linked{return Err("Agent runtime observability task is not dispatched by the supplied run".into());}
        }
    }else{
        validate_observability_context(pool,project_id.clone(),Some(run_id.clone()),task_id.clone()).await?;
    }
    if !matches!(
        role.as_str(),
        "Architect" | "Developer" | "Reviewer" | "Tester" | "AssetAgent"
    ) || !matches!(
        event_type.as_str(),
        "request_started" | "request_completed" | "request_failed"
    ) || !matches!(severity.as_str(), "info" | "warning" | "error")
        || duration_ms.is_some_and(|value| value < 0)
        || details.to_string().len() > 16 * 1024
    {
        return Err("Invalid internal Agent runtime observability event".into());
    }
    if postgres_enabled{
        let pg=postgres.ok_or_else(||"PostgreSQL Engineering Intelligence repository is unavailable".to_owned())?;
        sqlx::query("INSERT INTO agent.engineering_observability_events(id,project_id,run_id,task_id,component,event_type,severity,duration_ms,details_json,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(Uuid::new_v4().to_string()).bind(&project_id).bind(&run_id).bind(&task_id)
            .bind(format!("agent_runtime.{role}")).bind(&event_type).bind(&severity).bind(duration_ms).bind(&details).bind(now_unix())
            .execute(&pg.agent).await.map_err(|e|format!("Agent runtime observability PostgreSQL insert failed: {e}"))?;
        return Ok(());
    }
    writer
        .execute(
            "engineering.agent_runtime_event.record",
            vec![crate::sqlite_writer::WriteStatement::new(
                "INSERT INTO engineering_observability_events(
                id,project_id,run_id,task_id,component,event_type,severity,
                duration_ms,details_json,created_at_unix
             ) VALUES(?,?,?,?,?,?,?,?,?,?)",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(Uuid::new_v4().to_string()),
                    crate::sqlite_writer::SqliteValue::Text(project_id),
                    crate::sqlite_writer::SqliteValue::Text(run_id),
                    task_id
                        .map(crate::sqlite_writer::SqliteValue::Text)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    crate::sqlite_writer::SqliteValue::Text(format!("agent_runtime.{role}")),
                    crate::sqlite_writer::SqliteValue::Text(event_type),
                    crate::sqlite_writer::SqliteValue::Text(severity),
                    duration_ms
                        .map(crate::sqlite_writer::SqliteValue::Integer)
                        .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    crate::sqlite_writer::SqliteValue::Text(details.to_string()),
                    crate::sqlite_writer::SqliteValue::Integer(now_unix()),
                ],
            )
            .expect_rows_affected(1)],
        )
        .await
        .map_err(|error| format!("Agent runtime observability Writer failed: {error}"))?;
    Ok(())
}

pub async fn record_engineering_event(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(p): Json<EngineeringEventInput>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if !bounded_text(&p.component, 64)
        || !bounded_text(&p.event_type, 128)
        || !matches!(
            p.severity.as_str(),
            "debug" | "info" | "warning" | "error" | "critical"
        )
        || p.duration_ms.is_some_and(|v| v < 0)
        || p.details.to_string().len() > 16 * 1024
    {
        return Err(err(StatusCode::BAD_REQUEST, "Invalid observability event"));
    }
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let id=Uuid::new_v4().to_string();
    let now=now_unix();
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Engineering Intelligence repository is unavailable"))?.agent;
        if let Some(run_id)=p.run_id.as_deref(){
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)").bind(run_id).bind(&project_id).fetch_one(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            if !exists{return Err(err(StatusCode::BAD_REQUEST,"Observability run_id does not belong to this project"));}
        }
        if let Some(task_id)=p.task_id.as_deref(){
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.project_tasks WHERE id=$1 AND project_id=$2)").bind(task_id).bind(&project_id).fetch_one(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            if !exists{return Err(err(StatusCode::BAD_REQUEST,"Observability task_id does not belong to this project"));}
        }
        if let (Some(run_id),Some(task_id))=(p.run_id.as_deref(),p.task_id.as_deref()){
            let linked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.agent_task_dispatches WHERE project_id=$1 AND agent_run_id=$2 AND task_id=$3)").bind(&project_id).bind(run_id).bind(task_id).fetch_one(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            if !linked{return Err(err(StatusCode::BAD_REQUEST,"Observability task_id is not dispatched by the supplied run_id"));}
        }
        sqlx::query("INSERT INTO agent.engineering_observability_events(id,project_id,run_id,task_id,component,event_type,severity,duration_ms,details_json,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(&id).bind(&project_id).bind(&p.run_id).bind(&p.task_id).bind(p.component.trim()).bind(p.event_type.trim()).bind(&p.severity).bind(p.duration_ms).bind(&p.details).bind(now)
            .execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"id":id,"recorded":true,"created_at_unix":now,"storage":"postgresql"})));
    }
    validate_observability_context(state.agent_db.clone(),project_id.clone(),p.run_id.clone(),p.task_id.clone())
        .await.map_err(|message|err(StatusCode::BAD_REQUEST,message))?;
    state.agent_writer.execute(
        "engineering_intelligence.record_observability_event",
        vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO engineering_observability_events(id,project_id,run_id,task_id,component,event_type,severity,duration_ms,details_json,created_at_unix) VALUES(?,?,?,?,?,?,?,?,?,?)",
            vec![
                crate::sqlite_writer::SqliteValue::Text(id.clone()),
                crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                p.run_id.map(crate::sqlite_writer::SqliteValue::Text).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                p.task_id.map(crate::sqlite_writer::SqliteValue::Text).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                crate::sqlite_writer::SqliteValue::Text(p.component.trim().to_owned()),
                crate::sqlite_writer::SqliteValue::Text(p.event_type.trim().to_owned()),
                crate::sqlite_writer::SqliteValue::Text(p.severity.clone()),
                p.duration_ms.map(crate::sqlite_writer::SqliteValue::Integer).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                crate::sqlite_writer::SqliteValue::Text(p.details.to_string()),
                crate::sqlite_writer::SqliteValue::Integer(now),
            ],
        )],
    ).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    Ok(Json(json!({"id":id,"recorded":true,"created_at_unix":now})))
}

pub async fn record_scheduler_observation(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    project_id: String,
    requested: usize,
    effective: usize,
    decision: String,
    claimed: usize,
    now: i64,
) -> Result<(), String> {
    let id = Uuid::new_v4().to_string();
    let severity = if decision == "critical_resource_pressure" {
        "warning"
    } else {
        "info"
    };
    let details = json!({"requested_parallelism":requested,"effective_parallelism":effective,"resource_decision":decision,"claimed_count":claimed});
    writer.execute(
        "resource-scheduler-observation",
        vec![
            crate::sqlite_writer::WriteStatement::new(
                "INSERT INTO engineering_observability_events(id,project_id,component,event_type,severity,details_json,created_at_unix) VALUES(?,?,'resource_scheduler','dispatch_capacity_decided',?,?,?)",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(id),
                    crate::sqlite_writer::SqliteValue::Text(project_id),
                    crate::sqlite_writer::SqliteValue::Text(severity.into()),
                    crate::sqlite_writer::SqliteValue::Text(details.to_string()),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                ],
            )
            .expect_rows_affected(1),
        ],
    )
    .await
    .map(|_| ())
}

#[derive(Deserialize)]
pub struct EventQuery {
    limit: Option<usize>,
    severity: Option<String>,
}
pub async fn list_engineering_events(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(q): Query<EventQuery>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    if q.severity
        .as_deref()
        .is_some_and(|s| !matches!(s, "debug" | "info" | "warning" | "error" | "critical"))
    {
        return Err(err(StatusCode::BAD_REQUEST, "Invalid severity filter"));
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 500) as i64;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let rows=if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Engineering Intelligence repository is unavailable"))?.agent;
        sqlx::query("SELECT id,run_id,task_id,component,event_type,severity,duration_ms,details_json::text AS details_json,created_at_unix FROM agent.engineering_observability_events WHERE project_id=$1 AND ($2::text IS NULL OR severity=$2) ORDER BY created_at_unix DESC,id DESC LIMIT $3")
            .bind(&project_id).bind(q.severity.as_deref()).bind(limit).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
    }else{
        sqlx::query("SELECT id,run_id,task_id,component,event_type,severity,duration_ms,details_json,created_at_unix FROM engineering_observability_events WHERE project_id=? AND (? IS NULL OR severity=?) ORDER BY created_at_unix DESC,id DESC LIMIT ?")
            .bind(&project_id).bind(q.severity.as_deref()).bind(q.severity.as_deref()).bind(limit).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
    };
    let items:Vec<Value>=rows.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"run_id":r.get::<Option<String>,_>("run_id"),"task_id":r.get::<Option<String>,_>("task_id"),
        "component":r.get::<String,_>("component"),"event_type":r.get::<String,_>("event_type"),"severity":r.get::<String,_>("severity"),
        "duration_ms":r.get::<Option<i64>,_>("duration_ms"),"details":if postgres_enabled {r.get::<Value,_>("details_json")} else {serde_json::from_str::<Value>(&r.get::<String,_>("details_json")).unwrap_or(json!({}))},"created_at_unix":r.get::<i64,_>("created_at_unix")})).collect();
    Ok(Json(
        json!({"project_id":project_id,"items":items,"limit":limit}),
    ))
}

#[derive(Deserialize)]
pub struct FaultPlanInput {
    scenario: String,
    parameters: Value,
}
const FAULT_SCENARIOS: &[&str] = &[
    "worker_crash_before_commit",
    "lease_expiry_during_execution",
    "lease_reclaim_fences_old_worker",
    "duplicate_message_delivery",
    "stale_evidence_after_patch",
    "memory_verification_mismatch",
    "repair_lineage_delete_rejected",
];

async fn execute_fault_scenario(scenario: &str) -> Result<Value, String> {
    match scenario {
        "worker_crash_before_commit" => {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .map_err(|e| e.to_string())?;
            sqlx::query("CREATE TABLE durable_state(id INTEGER PRIMARY KEY,value TEXT NOT NULL)")
                .execute(&pool)
                .await
                .map_err(|e| e.to_string())?;
            let mut tx_connection = pool.acquire().await.map_err(|e| e.to_string())?;
            let mut tx = (*tx_connection).begin().await.map_err(|e| e.to_string())?;
            sqlx::query("INSERT INTO durable_state(value) VALUES('uncommitted')")
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            tx.rollback().await.map_err(|e| e.to_string())?;
            // Return the single pooled connection before acquiring through the pool again.
            drop(tx_connection);
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM durable_state")
                .fetch_one(&pool)
                .await
                .map_err(|e| e.to_string())?;
            Ok(
                json!({"invariant":"uncommitted_work_is_not_visible_after_crash_rollback","observed_rows":count,"passed":count==0}),
            )
        }
        "duplicate_message_delivery" => {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .map_err(|e| e.to_string())?;
            sqlx::query("CREATE TABLE deliveries(delivery_key TEXT PRIMARY KEY)")
                .execute(&pool)
                .await
                .map_err(|e| e.to_string())?;
            for _ in 0..2 {
                sqlx::query("INSERT INTO deliveries(delivery_key) VALUES('run/task/dispatch/Developer') ON CONFLICT(delivery_key) DO NOTHING").execute(&pool).await.map_err(|e|e.to_string())?;
            }
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM deliveries")
                .fetch_one(&pool)
                .await
                .map_err(|e| e.to_string())?;
            Ok(
                json!({"invariant":"idempotency_key_prevents_duplicate_delivery","observed_rows":count,"passed":count==1}),
            )
        }
        "lease_expiry_during_execution" => {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .map_err(|e| e.to_string())?;
            sqlx::query("CREATE TABLE agent_task_dispatches(id TEXT PRIMARY KEY,project_id TEXT,status TEXT,lease_owner TEXT,lease_epoch INTEGER,lease_expires_at_unix INTEGER)")
                .execute(&pool).await.map_err(|e|e.to_string())?;
            sqlx::query(
                "INSERT INTO agent_task_dispatches VALUES('d1','p','running','old-worker',7,999)",
            )
            .execute(&pool)
            .await
            .map_err(|e| e.to_string())?;
            let accepted=sqlx::query("UPDATE agent_task_dispatches SET status='completed' WHERE id='d1' AND project_id='p' AND status='running' AND lease_owner='old-worker' AND lease_epoch=7 AND lease_expires_at_unix>=1000")
                .execute(&pool).await.map_err(|e|e.to_string())?.rows_affected()==1;
            let epoch: i64 =
                sqlx::query_scalar("SELECT lease_epoch FROM agent_task_dispatches WHERE id='d1'")
                    .fetch_one(&pool)
                    .await
                    .map_err(|e| e.to_string())?;
            Ok(
                json!({"invariant":"expired_or_stale_lease_is_rejected","stale_worker_update_accepted":accepted,"lease_epoch":epoch,"passed":!accepted&&epoch==7}),
            )
        }
        "lease_reclaim_fences_old_worker" => {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .map_err(|e| e.to_string())?;
            sqlx::query(
                "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                lease_expires_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL
            )",
            )
            .execute(&pool)
            .await
            .map_err(|e| e.to_string())?;
            sqlx::query("INSERT INTO agent_task_dispatches VALUES('d1','p','running','worker-old',7,999,900)")
                .execute(&pool).await.map_err(|e|e.to_string())?;
            let reclaimed = sqlx::query(
                "UPDATE agent_task_dispatches
                 SET lease_owner='worker-new',lease_epoch=lease_epoch+1,
                     lease_expires_at_unix=2000,updated_at_unix=1000
                 WHERE id='d1' AND project_id='p' AND status='running'
                   AND lease_owner='worker-old' AND lease_epoch=7
                   AND lease_expires_at_unix<1000",
            )
            .execute(&pool)
            .await
            .map_err(|e| e.to_string())?
            .rows_affected()
                == 1;
            let stale_finalize = sqlx::query(
                "UPDATE agent_task_dispatches SET status='completed'
                 WHERE id='d1' AND project_id='p' AND status='running'
                   AND lease_owner='worker-old' AND lease_epoch=7
                   AND lease_expires_at_unix>=1000",
            )
            .execute(&pool)
            .await
            .map_err(|e| e.to_string())?
            .rows_affected()
                == 1;
            let current_finalize = sqlx::query(
                "UPDATE agent_task_dispatches SET status='completed'
                 WHERE id='d1' AND project_id='p' AND status='running'
                   AND lease_owner='worker-new' AND lease_epoch=8
                   AND lease_expires_at_unix>=1000",
            )
            .execute(&pool)
            .await
            .map_err(|e| e.to_string())?
            .rows_affected()
                == 1;
            let epoch: i64 =
                sqlx::query_scalar("SELECT lease_epoch FROM agent_task_dispatches WHERE id='d1'")
                    .fetch_one(&pool)
                    .await
                    .map_err(|e| e.to_string())?;
            let status: String =
                sqlx::query_scalar("SELECT status FROM agent_task_dispatches WHERE id='d1'")
                    .fetch_one(&pool)
                    .await
                    .map_err(|e| e.to_string())?;
            Ok(json!({"invariant":"reclaimed_lease_fences_previous_worker",
                "reclaimed":reclaimed,"stale_worker_finalize_accepted":stale_finalize,
                "current_worker_finalize_accepted":current_finalize,"lease_epoch":epoch,
                "status":status,"passed":reclaimed&&!stale_finalize&&current_finalize&&epoch==8&&status=="completed"}))
        }
        "stale_evidence_after_patch" => {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .map_err(|e| e.to_string())?;
            sqlx::raw_sql("CREATE TABLE compiler_checks(id TEXT,project_id TEXT,status TEXT,exit_code INTEGER,timed_out INTEGER,output_limited INTEGER,started_at_unix INTEGER);
                CREATE TABLE agent_run_verification_checks(check_id TEXT,project_id TEXT,run_id TEXT,attached_at_unix INTEGER);
                CREATE TABLE project_patch_batches(id TEXT,project_id TEXT,task_id TEXT,status TEXT,updated_at TEXT);
                CREATE TABLE agent_task_dispatches(project_id TEXT,agent_run_id TEXT,task_id TEXT);
                INSERT INTO compiler_checks VALUES('c1','p','succeeded',0,0,0,199);
                INSERT INTO agent_run_verification_checks VALUES('c1','p','r',201);
                INSERT INTO project_patch_batches VALUES('b1','p','t','applied','1970-01-01 00:03:20');
                INSERT INTO agent_task_dispatches VALUES('p','r','t');")
                .execute(&pool).await.map_err(|e|e.to_string())?;
            let claim = json!({"status":"succeeded","passed":true,"exit_code":0,"timed_out":false,"output_limited":false,"check_id":"c1"});
            let mut tx_connection = pool.acquire().await.map_err(|e| e.to_string())?;
            let mut tx = (*tx_connection).begin().await.map_err(|e| e.to_string())?;
            let accepted = controlled_verification_is_acceptable(
                &mut tx,
                "p".to_owned(),
                "r".to_owned(),
                Some(claim.clone()),
            )
            .await
            .map_err(|e| e.to_string())?;
            tx.rollback().await.map_err(|e| e.to_string())?;
            Ok(
                json!({"invariant":"verification_must_postdate_latest_patch","stale_verification_accepted":accepted,"passed":!accepted}),
            )
        }
        "memory_verification_mismatch" => {
            let provenance_valid = crate::cognitive_memory::experience_provenance_is_valid(
                Some("run-a"),
                Some("run-a"),
                Some("src/lib.rs"),
                &"a".repeat(64),
                "test-runner",
                Some(100),
                "verified",
            );
            Ok(
                json!({"invariant":"memory_verifier_must_be_independent_from_source_run","provenance_valid":provenance_valid,"passed":!provenance_valid}),
            )
        }
        "repair_lineage_delete_rejected" => {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await
                .map_err(|e| e.to_string())?;
            sqlx::raw_sql("CREATE TABLE semantic_repair_lineage(id TEXT PRIMARY KEY,summary TEXT NOT NULL);
                CREATE TRIGGER trg_semantic_repair_lineage_no_delete BEFORE DELETE ON semantic_repair_lineage
                BEGIN SELECT RAISE(ABORT,'semantic repair lineage retention is immutable'); END;
                INSERT INTO semantic_repair_lineage VALUES('lineage-1','retained evidence');")
                .execute(&pool).await.map_err(|e|e.to_string())?;
            let delete_accepted =
                sqlx::query("DELETE FROM semantic_repair_lineage WHERE id='lineage-1'")
                    .execute(&pool)
                    .await
                    .is_ok();
            let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM semantic_repair_lineage")
                .fetch_one(&pool)
                .await
                .map_err(|e| e.to_string())?;
            Ok(
                json!({"invariant":"repair_lineage_cannot_be_deleted","delete_accepted":delete_accepted,"remaining_rows":remaining,"passed":!delete_accepted&&remaining==1}),
            )
        }
        _ => Err("Unsupported fault scenario".into()),
    }
}
pub async fn run_fault_injection_plan(
    State(state): State<Arc<AppState>>,
    Path((project_id, plan_id)): Path<(String, String)>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let enabled = std::env::var("CRAI_FAULT_INJECTION_ENABLED")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"));
    if !enabled {
        return Err(err(StatusCode::FORBIDDEN,"Fault-injection execution is disabled. Set CRAI_FAULT_INJECTION_ENABLED=1 only in a local test environment."));
    }
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Fault Injection repository is unavailable"))?.agent;
        let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let row=sqlx::query("UPDATE agent.engineering_fault_injection_runs SET status='running',updated_at_unix=$1 WHERE id=$2 AND project_id=$3 AND status='planned' RETURNING scenario")
            .bind(now_unix()).bind(&plan_id).bind(&project_id).fetch_optional(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .ok_or_else(||err(StatusCode::CONFLICT,"Only a planned fault-injection scenario can be executed"))?;
        let scenario:String=row.get("scenario");
        tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let result=execute_fault_scenario(&scenario).await;
        let (final_status,result_json)=match result{Ok(value)=>{let passed=value.get("passed").and_then(Value::as_bool)==Some(true);(if passed{"passed"}else{"failed"},value)},Err(error)=>("failed",json!({"error":error,"passed":false}))};
        let updated=sqlx::query("UPDATE agent.engineering_fault_injection_runs SET status=$1,result_json=$2,updated_at_unix=$3 WHERE id=$4 AND project_id=$5 AND status='running'")
            .bind(final_status).bind(&result_json).bind(now_unix()).bind(&plan_id).bind(&project_id).execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if updated.rows_affected()!=1{return Err(err(StatusCode::CONFLICT,"Fault-injection result could not be committed"));}
        return Ok(Json(json!({"id":plan_id,"scenario":scenario,"status":final_status,"result":result_json,"storage":"postgresql","execution_scope":"isolated_in_memory_fixture; production workers, leases and project data were not modified"})));
    }
    let row = sqlx::query(
        "SELECT scenario,status FROM engineering_fault_injection_runs WHERE id=? AND project_id=?",
    )
    .bind(&plan_id)
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?
    .ok_or_else(|| err(StatusCode::NOT_FOUND, "Fault-injection plan not found"))?;
    let scenario: String = row.get("scenario");
    let status: String = row.get("status");
    if status != "planned" {
        return Err(err(
            StatusCode::CONFLICT,
            "Only a planned fault-injection scenario can be executed",
        ));
    }
    let now = now_unix();
    let claimed=state.agent_writer.execute(
        "engineering_intelligence.claim_fault_injection",
        vec![crate::sqlite_writer::WriteStatement::new(
            "UPDATE engineering_fault_injection_runs SET status='running',updated_at_unix=? WHERE id=? AND project_id=? AND status='planned'",
            vec![
                crate::sqlite_writer::SqliteValue::Integer(now),
                crate::sqlite_writer::SqliteValue::Text(plan_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
            ],
        )],
    ).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    if claimed.rows_affected != 1 {
        return Err(err(
            StatusCode::CONFLICT,
            "Fault-injection plan was concurrently claimed",
        ));
    }
    let result = execute_fault_scenario(&scenario).await;
    let (final_status, result_json) = match result {
        Ok(value) => {
            let passed = value.get("passed").and_then(Value::as_bool) == Some(true);
            (if passed { "passed" } else { "failed" }, value)
        }
        Err(error) => ("failed", json!({"error":error,"passed":false})),
    };
    state.agent_writer.execute(
        "engineering_intelligence.complete_fault_injection",
        vec![crate::sqlite_writer::WriteStatement::new(
            "UPDATE engineering_fault_injection_runs SET status=?,result_json=?,updated_at_unix=? WHERE id=? AND project_id=? AND status='running'",
            vec![
                crate::sqlite_writer::SqliteValue::Text(final_status.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(result_json.to_string()),
                crate::sqlite_writer::SqliteValue::Integer(now_unix()),
                crate::sqlite_writer::SqliteValue::Text(plan_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
            ],
        )],
    ).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    Ok(Json(
        json!({"id":plan_id,"scenario":scenario,"status":final_status,"result":result_json,
        "execution_scope":"isolated_in_memory_fixture; production workers, leases and project data were not modified"}),
    ))
}

pub async fn plan_fault_injection(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(p): Json<FaultPlanInput>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if !FAULT_SCENARIOS.contains(&p.scenario.as_str()) || p.parameters.to_string().len() > 8192 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Unsupported fault scenario or oversized parameters",
        ));
    }
    let id = Uuid::new_v4().to_string();
    let now = now_unix();
    let plan=json!({"scenario":p.scenario,"parameters":p.parameters,"execution_mode":"plan_only","requires_explicit_local_harness_enablement":true});
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Fault Injection repository is unavailable"))?.agent;
        sqlx::query("INSERT INTO agent.engineering_fault_injection_runs(id,project_id,scenario,status,plan_json,result_json,created_at_unix,updated_at_unix) VALUES($1,$2,$3,'planned',$4,'{}'::jsonb,$5,$5)")
            .bind(&id).bind(&project_id).bind(&p.scenario).bind(&plan).bind(now)
            .execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"id":id,"status":"planned","plan":plan,"storage":"postgresql","warning":"Plan only. Execution requires explicit local harness enablement and does not mutate production workers or leases."})));
    }
    state.agent_writer.execute(
        "engineering_intelligence.plan_fault_injection",
        vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO engineering_fault_injection_runs(id,project_id,scenario,status,plan_json,result_json,created_at_unix,updated_at_unix) VALUES(?,?,?,'planned',?,'{}',?,?)",
            vec![
                crate::sqlite_writer::SqliteValue::Text(id.clone()),
                crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(p.scenario.clone()),
                crate::sqlite_writer::SqliteValue::Text(plan.to_string()),
                crate::sqlite_writer::SqliteValue::Integer(now),
                crate::sqlite_writer::SqliteValue::Integer(now),
            ],
        )],
    ).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    Ok(Json(
        json!({"id":id,"status":"planned","plan":plan,"warning":"This endpoint records a test plan only. It does not kill workers, alter leases, or mutate production execution."}),
    ))
}

#[cfg(test)]
async fn evaluate_pending_experiences(pool: &SqlitePool, limit: i64) -> Result<usize, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    let evaluated = evaluate_pending_experiences_in_transaction(&mut transaction, limit).await?;
    transaction.commit().await?;
    Ok(evaluated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_scheduler_throttles_under_pressure_and_ignores_stale_samples() {
        let sample = Some((92.0, 60.0, 4096, None, 2));
        let (capacity, reason) =
            resource_capacity(4, 4, sample, (85.0, 85.0, 90.0, 1024), 1000, Some(990));
        assert_eq!(capacity, 2);
        assert_eq!(reason, "resource_pressure_throttled");
        let (capacity, reason) =
            resource_capacity(4, 4, sample, (85.0, 85.0, 90.0, 1024), 1200, Some(990));
        assert_eq!(capacity, 4);
        assert_eq!(reason, "telemetry_stale_policy_cap_only");
    }
    #[test]
    fn critical_resource_pressure_serializes_agent_dispatch() {
        let (capacity, reason) = resource_capacity(
            4,
            4,
            Some((99.0, 98.0, 128, Some(99.0), 4)),
            (85.0, 85.0, 90.0, 1024),
            1000,
            Some(999),
        );
        assert_eq!(capacity, 1);
        assert_eq!(reason, "critical_resource_pressure");
    }
    #[tokio::test]
    async fn effective_parallelism_uses_latest_persisted_policy_and_telemetry() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE engineering_resource_policies(
            project_id TEXT PRIMARY KEY,max_parallelism INTEGER NOT NULL,
            cpu_threshold_percent REAL NOT NULL,memory_threshold_percent REAL NOT NULL,
            gpu_memory_threshold_percent REAL NOT NULL,min_free_memory_mb INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE engineering_resource_samples(
            id TEXT PRIMARY KEY,project_id TEXT NOT NULL,cpu_percent REAL NOT NULL,
            memory_percent REAL NOT NULL,free_memory_mb INTEGER NOT NULL,
            gpu_memory_percent REAL,active_jobs INTEGER NOT NULL,source TEXT NOT NULL,
            observed_at_unix INTEGER NOT NULL,diagnosis_json TEXT NOT NULL DEFAULT '{}')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO engineering_resource_policies VALUES('p',4,85,85,90,1024,1)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO engineering_resource_samples(
                id,project_id,cpu_percent,memory_percent,free_memory_mb,gpu_memory_percent,
                active_jobs,source,observed_at_unix
             ) VALUES('old','p',99,99,128,99,4,'test',900)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO engineering_resource_samples(
                id,project_id,cpu_percent,memory_percent,free_memory_mb,gpu_memory_percent,
                active_jobs,source,observed_at_unix
             ) VALUES('latest','p',40,60,8192,NULL,1,'test',990)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (capacity, reason) = effective_parallelism(pool.clone(), "p".to_owned(), 4, 1000)
            .await
            .unwrap();
        assert_eq!(capacity, 4);
        assert_eq!(reason, "resources_within_policy");
        sqlx::query(
            "INSERT INTO engineering_resource_samples(
                id,project_id,cpu_percent,memory_percent,free_memory_mb,gpu_memory_percent,
                active_jobs,source,observed_at_unix
             ) VALUES('critical','p',99,60,8192,NULL,1,'test',1001)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (capacity, reason) = effective_parallelism(pool.clone(), "p".to_owned(), 4, 1001)
            .await
            .unwrap();
        assert_eq!(capacity, 1);
        assert_eq!(reason, "critical_resource_pressure");
        let (capacity, reason) = effective_parallelism(pool.clone(), "p".to_owned(), 4, 1202)
            .await
            .unwrap();
        assert_eq!(capacity, 4);
        assert_eq!(reason, "telemetry_stale_policy_cap_only");
        let (capacity, reason) = effective_parallelism(pool.clone(), "missing".to_owned(), 8, 1001)
            .await
            .unwrap();
        assert_eq!(capacity, 4);
        assert_eq!(reason, "resource_policy_not_configured");
    }

    #[tokio::test]
    async fn agent_execution_span_finalization_is_fenced_by_dispatch_lease_epoch() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE agent_execution_spans(
                span_id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,
                dispatch_id TEXT NOT NULL,agent_run_id TEXT,span_kind TEXT NOT NULL,agent_role TEXT NOT NULL,
                lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                status TEXT NOT NULL,started_at_unix_ms INTEGER NOT NULL,
                ended_at_unix_ms INTEGER,duration_ms INTEGER,failure_stage TEXT)"
        ).execute(&pool).await.unwrap();
        sqlx::query(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,
                status TEXT NOT NULL,lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                lease_expires_at_unix INTEGER NOT NULL,agent_run_id TEXT)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_task_dispatches (id,project_id,task_id,status,lease_owner,lease_epoch,lease_expires_at_unix,agent_run_id) VALUES('dispatch-1','p','task-1','claimed','worker-a',7,9999999999,'run-1')"
        ).execute(&pool).await.unwrap();
        let span = start_agent_execution_span(
            pool.clone(),
            "p".to_owned(),
            "task-1".to_owned(),
            "dispatch-1".to_owned(),
            Some("run-1".to_owned()),
            "agent_orchestration".to_owned(),
            "Developer".to_owned(),
            "worker-a".to_owned(),
            7,
        )
        .await
        .unwrap();
        let stale = finish_agent_execution_span(
            pool.clone(),
            span.clone(),
            "dispatch-1".to_owned(),
            "worker-a".to_owned(),
            6,
            "completed".to_owned(),
            None,
        )
        .await
        .unwrap();
        assert!(!stale);
        sqlx::query(
            "UPDATE agent_task_dispatches SET lease_owner='worker-b',lease_epoch=8 WHERE id='dispatch-1'"
        ).execute(&pool).await.unwrap();
        let reclaimed = finish_agent_execution_span(
            pool.clone(),
            span.clone(),
            "dispatch-1".to_owned(),
            "worker-a".to_owned(),
            7,
            "completed".to_owned(),
            None,
        )
        .await
        .unwrap();
        assert!(!reclaimed);
        sqlx::query(
            "UPDATE agent_task_dispatches SET lease_owner='worker-a',lease_epoch=7,status='completed' WHERE id='dispatch-1'"
        ).execute(&pool).await.unwrap();
        let row = sqlx::query(
            "SELECT status,ended_at_unix_ms FROM agent_execution_spans WHERE span_id=?",
        )
        .bind(&span)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>("status"), "running");
        assert_eq!(row.get::<Option<i64>, _>("ended_at_unix_ms"), None);
        let current = finish_agent_execution_span(
            pool.clone(),
            span.clone(),
            "dispatch-1".to_owned(),
            "worker-a".to_owned(),
            7,
            "completed".to_owned(),
            None,
        )
        .await
        .unwrap();
        assert!(current);
        let row =
            sqlx::query("SELECT status,duration_ms FROM agent_execution_spans WHERE span_id=?")
                .bind(&span)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row.get::<String, _>("status"), "completed");
        assert!(row.get::<i64, _>("duration_ms") >= 0);
    }

    #[test]
    fn stale_acceptance_evidence_is_not_misclassified_as_a_test_failure() {
        assert_eq!(acceptance_evidence_status(true, false), "stale");
        assert_eq!(acceptance_evidence_status(false, true), "failed");
        assert_eq!(acceptance_evidence_status(true, true), "passed");
    }
    #[test]
    fn acceptance_evidence_must_start_strictly_after_latest_patch() {
        assert!(acceptance_evidence_is_fresh(101, Some(100)));
        assert!(!acceptance_evidence_is_fresh(100, Some(100)));
        assert!(!acceptance_evidence_is_fresh(99, Some(100)));
        assert!(acceptance_evidence_is_fresh(99, None));
    }
    #[test]
    fn completion_judge_enforces_explicit_acceptance_mappings_without_breaking_unmapped_legacy_runs(
    ) {
        assert_eq!(completion_judge_enforced_status("approve", 2), None);
        assert_eq!(
            completion_judge_enforced_status("reject", 2),
            Some("failed")
        );
        assert_eq!(
            completion_judge_enforced_status("defer", 2),
            Some("awaiting_user_verification")
        );
        assert_eq!(
            completion_judge_enforced_status("defer", 0),
            Some("awaiting_user_verification")
        );
    }
    #[tokio::test]
    async fn completion_judge_checks_acceptance_links_for_every_dispatched_task() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,agent_run_id TEXT NOT NULL,
                task_id TEXT NOT NULL,updated_at_unix INTEGER NOT NULL);
             CREATE TABLE acceptance_test_links(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,
                criterion_id TEXT NOT NULL,status TEXT NOT NULL,test_kind TEXT NOT NULL,
                test_ref TEXT NOT NULL,compiler_check_id TEXT);
             CREATE TABLE independent_completion_judgements(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL,
                judge_identity TEXT NOT NULL,verdict TEXT NOT NULL,rationale TEXT NOT NULL,
                evidence_json TEXT NOT NULL,input_sha256 TEXT NOT NULL,created_at_unix INTEGER NOT NULL,
                UNIQUE(project_id,run_id,judge_identity,input_sha256));
             CREATE TABLE compiler_checks(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,exit_code INTEGER,
                timed_out INTEGER NOT NULL,output_limited INTEGER NOT NULL,started_at_unix INTEGER NOT NULL);
             CREATE TABLE agent_run_verification_checks(
                check_id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL,attached_at_unix INTEGER NOT NULL);
             CREATE TABLE project_patch_batches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,status TEXT NOT NULL,updated_at TEXT NOT NULL);
              CREATE TABLE engineering_observability_events(
                 id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT,task_id TEXT,
                 component TEXT NOT NULL,event_type TEXT NOT NULL,severity TEXT NOT NULL,
                 duration_ms INTEGER,details_json TEXT NOT NULL,created_at_unix INTEGER NOT NULL);"
        ).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO agent_task_dispatches VALUES('d1','p','r','t1',1),('d2','p','r','t2',2)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO acceptance_test_links VALUES('l1','p','t1','c1','passed','cargo_test','cargo test --locked --all-targets --no-fail-fast',NULL),('l2','p','t2','c2','failed','manual','operator attestation',NULL)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO compiler_checks VALUES('check-1','p','succeeded',0,0,0,300)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_run_verification_checks VALUES('check-1','p','r',301)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO project_patch_batches VALUES('patch-1','p','t1','applied','1970-01-01 00:03:20')")
            .execute(&pool).await.unwrap();
        let results = json!([
            {"type":"independent_post_change_review","status":"evidence_consistent",
             "independent_runtime_consultation":true,"write_actions_allowed":false,"reviewed_at_unix":250},
            {"type":"controlled_verification","check_id":"check-1","status":"succeeded",
             "passed":true,"exit_code":0,"timed_out":false,"output_limited":false}
        ]);
        let mut tx = pool.begin().await.unwrap();
        let judgement = record_completion_judgement_in_transaction(
            &mut tx,
            "p".to_owned(),
            "r".to_owned(),
            "completed".to_owned(),
            results.clone(),
        )
        .await
        .unwrap();
        assert_eq!(judgement["verdict"], "reject");
        assert_eq!(judgement["evidence"]["acceptance_link_count"], 2);
        assert_eq!(
            judgement["evidence"]["task_ids"].as_array().unwrap().len(),
            2
        );
        sqlx::query("UPDATE acceptance_test_links SET status='passed' WHERE id='l2'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let stale_review = json!([
            results[0].clone(),
            {"type":"patch_lifecycle","status":"applied"},
            results[1].clone()
        ]);
        let deferred = record_completion_judgement_in_transaction(
            &mut tx,
            "p".to_owned(),
            "r".to_owned(),
            "awaiting_user_verification".to_owned(),
            stale_review.clone(),
        )
        .await
        .unwrap();
        assert_eq!(deferred["verdict"], "defer");
        assert_eq!(
            deferred["evidence"]["independent_review_after_latest_patch"],
            false
        );
        let fresh_review = json!([
            {"type":"patch_lifecycle","status":"applied"},
            results[0].clone(),
            results[1].clone()
        ]);
        let approved = record_completion_judgement_in_transaction(
            &mut tx,
            "p".to_owned(),
            "r".to_owned(),
            "awaiting_user_verification".to_owned(),
            fresh_review.clone(),
        )
        .await
        .unwrap();
        assert_eq!(approved["verdict"], "approve");
        // A passing link on t1 must not mask t2 having no acceptance mapping.
        sqlx::query("DELETE FROM acceptance_test_links WHERE id='l2'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let unmapped_task = record_completion_judgement_in_transaction(
            &mut tx,
            "p".to_owned(),
            "r".to_owned(),
            "awaiting_user_verification".to_owned(),
            fresh_review.clone(),
        )
        .await
        .unwrap();
        assert_eq!(unmapped_task["verdict"], "defer");
        assert_eq!(
            unmapped_task["evidence"]["all_dispatched_tasks_mapped"],
            false
        );
        assert_eq!(
            unmapped_task["evidence"]["unmapped_dispatched_task_ids"][0],
            "t2"
        );
        sqlx::query("INSERT INTO acceptance_test_links VALUES('l2','p','t2','c2','passed','manual','operator attestation',NULL)")
            .execute(&mut *tx).await.unwrap();
        let failed_verification = json!([
            {"type":"patch_lifecycle","status":"applied"},
            results[0].clone(),
            {"type":"controlled_verification","check_id":"check-1","status":"failed",
             "passed":true,"exit_code":1,"timed_out":false,"output_limited":false}
        ]);
        let rejected = record_completion_judgement_in_transaction(
            &mut tx,
            "p".to_owned(),
            "r".to_owned(),
            "awaiting_user_verification".to_owned(),
            failed_verification.clone(),
        )
        .await
        .unwrap();
        assert_eq!(rejected["verdict"], "reject");
        let judge_events:i64=sqlx::query_scalar(
            "SELECT COUNT(*) FROM engineering_observability_events WHERE component='completion_judge'"
        ).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(judge_events, 5);
        tx.commit().await.unwrap();
    }

    #[test]
    fn completion_judge_rejects_sequential_or_unfenced_review() {
        let sequential = json!({"status":"evidence_consistent","independent_runtime_consultation":false,"write_actions_allowed":false});
        assert!(!independent_review_is_acceptable(Some(&sequential)));
        let writable = json!({"status":"evidence_consistent","independent_runtime_consultation":true,"write_actions_allowed":true});
        assert!(!independent_review_is_acceptable(Some(&writable)));
        let independent = json!({"status":"evidence_consistent","independent_runtime_consultation":true,"write_actions_allowed":false});
        assert!(independent_review_is_acceptable(Some(&independent)));
        assert!(!independent_review_is_acceptable(None));
    }
    #[test]
    fn memory_lifecycle_classifier_requires_provenance_and_preserves_failure_anti_patterns() {
        assert_eq!(
            classify_memory_lifecycle("verified_success", 0.65, 1.0).0,
            "active"
        );
        assert_eq!(
            classify_memory_lifecycle("verified_success", 0.64, 1.0).0,
            "quarantined"
        );
        assert_eq!(
            classify_memory_lifecycle("failure_or_unresolved", 0.9, 500.0).0,
            "active"
        );
        assert_eq!(
            classify_memory_lifecycle("unknown", 0.2, 500.0).0,
            "archived"
        );
        assert_eq!(
            classify_memory_lifecycle("reported_success_unverified", 0.9, 1.0).0,
            "quarantined"
        );
        assert_eq!(
            classify_memory_lifecycle("unknown", 0.9, 1.0).0,
            "quarantined"
        );
        assert!(
            classify_memory_lifecycle("failure_or_unresolved", 0.95, 1.0)
                .1
                .contains("anti-pattern")
        );
    }
    #[tokio::test]
    async fn pending_memory_scan_quarantines_unverified_success_and_preserves_failures() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE cognitive_experiences(
                id TEXT PRIMARY KEY,category TEXT NOT NULL,outcome TEXT NOT NULL,confidence REAL NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,verification_status TEXT NOT NULL DEFAULT 'unverified',
                source_run_id TEXT,verification_run_id TEXT,artifact_path TEXT,artifact_sha256 TEXT,
                verifier_identity TEXT,verified_at_unix INTEGER);
             CREATE TABLE cognitive_experience_lifecycle_events(
                id TEXT PRIMARY KEY,experience_id TEXT NOT NULL,state TEXT NOT NULL,reason TEXT NOT NULL,
                evidence_json TEXT NOT NULL,evaluated_by TEXT NOT NULL,created_at_unix INTEGER NOT NULL);
             CREATE TABLE cognitive_experience_evaluation_cursors(
                experience_id TEXT PRIMARY KEY,last_evaluated_at_unix INTEGER NOT NULL);"
        ).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO cognitive_experiences(id,category,outcome,confidence) VALUES
            ('success','engineering','success',0.9),
            ('failure','engineering','failed',0.9),
            ('unknown','engineering','unknown',0.2),
            ('aging','engineering','unknown',0.2)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE cognitive_experiences SET created_at=datetime('now','-400 days') WHERE id='unknown'")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO cognitive_experiences(
            id,category,outcome,confidence,verification_status,source_run_id,verification_run_id,
            artifact_path,artifact_sha256,verifier_identity,verified_at_unix
        ) VALUES('verified','engineering','success',0.9,'verified','run-a','run-b','src/lib.rs',?, 'test-runner',1)")
            .bind("a".repeat(64)).execute(&pool).await.unwrap();

        assert_eq!(evaluate_pending_experiences(&pool, 100).await.unwrap(), 5);
        let states=sqlx::query("SELECT experience_id,state FROM cognitive_experience_lifecycle_events ORDER BY experience_id")
            .fetch_all(&pool).await.unwrap();
        let state_map: std::collections::HashMap<String, String> = states
            .into_iter()
            .map(|row| (row.get("experience_id"), row.get("state")))
            .collect();
        assert_eq!(
            state_map.get("success").map(String::as_str),
            Some("quarantined")
        );
        assert_eq!(state_map.get("failure").map(String::as_str), Some("active"));
        assert_eq!(
            state_map.get("unknown").map(String::as_str),
            Some("archived")
        );
        assert_eq!(
            state_map.get("verified").map(String::as_str),
            Some("active")
        );
        assert_eq!(
            state_map.get("aging").map(String::as_str),
            Some("quarantined")
        );
        sqlx::query("UPDATE cognitive_experiences SET created_at=datetime('now','-400 days') WHERE id='aging'")
            .execute(&pool).await.unwrap();
        sqlx::query("UPDATE cognitive_experience_evaluation_cursors SET last_evaluated_at_unix=0 WHERE experience_id='aging'")
            .execute(&pool).await.unwrap();
        assert_eq!(evaluate_pending_experiences(&pool, 100).await.unwrap(), 1);
        let transitioned:String=sqlx::query_scalar("SELECT state FROM cognitive_experience_lifecycle_events WHERE experience_id='aging' ORDER BY created_at_unix DESC,rowid DESC LIMIT 1")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(transitioned, "archived");
        assert_eq!(evaluate_pending_experiences(&pool, 100).await.unwrap(), 0);
    }

    #[test]
    fn fault_injection_catalog_is_allowlisted() {
        assert!(FAULT_SCENARIOS.contains(&"worker_crash_before_commit"));
        assert!(FAULT_SCENARIOS.contains(&"repair_lineage_delete_rejected"));
        assert!(FAULT_SCENARIOS.contains(&"lease_reclaim_fences_old_worker"));
        assert!(!FAULT_SCENARIOS.contains(&"arbitrary_shell_command"));
    }
    #[tokio::test]
    async fn every_fault_scenario_preserves_its_expected_invariant() {
        for scenario in FAULT_SCENARIOS {
            let result = execute_fault_scenario(scenario)
                .await
                .expect("scenario fixture should execute");
            assert_eq!(
                result.get("passed").and_then(Value::as_bool),
                Some(true),
                "{scenario}: {result}"
            );
        }
    }
}

#[cfg(test)]
mod controlled_verification_provenance_tests {
    use super::controlled_verification_is_acceptable;
    use serde_json::json;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn completion_verification_requires_a_check_attached_to_the_same_run() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE compiler_checks(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,exit_code INTEGER,
                timed_out INTEGER NOT NULL,output_limited INTEGER NOT NULL,started_at_unix INTEGER NOT NULL);
             CREATE TABLE agent_run_verification_checks(
                check_id TEXT PRIMARY KEY,project_id TEXT NOT NULL,run_id TEXT NOT NULL,attached_at_unix INTEGER NOT NULL);
             CREATE TABLE project_patch_batches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT NOT NULL,status TEXT NOT NULL,updated_at TEXT NOT NULL);
             CREATE TABLE agent_task_dispatches(
                project_id TEXT NOT NULL,agent_run_id TEXT NOT NULL,task_id TEXT NOT NULL);"
        ).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO compiler_checks VALUES('check-1','p','succeeded',0,0,0,300)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_task_dispatches VALUES('p','run-1','task-1')")
            .execute(&pool)
            .await
            .unwrap();
        let claim = json!({"type":"controlled_verification","check_id":"check-1","status":"succeeded",
            "passed":true,"exit_code":0,"timed_out":false,"output_limited":false});
        let mut tx = pool.begin().await.unwrap();
        assert!(!controlled_verification_is_acceptable(
            &mut tx,
            "p".to_owned(),
            "run-1".to_owned(),
            Some(claim.clone()),
        )
        .await
        .unwrap());
        sqlx::query(
            "INSERT INTO agent_run_verification_checks VALUES('check-1','p','another-run',301)",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(!controlled_verification_is_acceptable(
            &mut tx,
            "p".to_owned(),
            "run-1".to_owned(),
            Some(claim.clone()),
        )
        .await
        .unwrap());
        sqlx::query(
            "UPDATE agent_run_verification_checks SET run_id='run-1' WHERE check_id='check-1'",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        assert!(controlled_verification_is_acceptable(
            &mut tx,
            "p".to_owned(),
            "run-1".to_owned(),
            Some(claim.clone()),
        )
        .await
        .unwrap());
        tx.commit().await.unwrap();
    }
}

#[cfg(test)]
mod observability_provenance_tests {
    use super::validate_observability_context;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn observability_context_must_match_project_and_dispatch() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_runs(id TEXT,project_id TEXT);
             CREATE TABLE project_tasks(id TEXT,project_id TEXT);
             CREATE TABLE agent_task_dispatches(project_id TEXT,agent_run_id TEXT,task_id TEXT);
             INSERT INTO agent_runs VALUES('r1','p1'),('r2','p2');
             INSERT INTO project_tasks VALUES('t1','p1'),('t2','p2');
             INSERT INTO agent_task_dispatches VALUES('p1','r1','t1');",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert!(validate_observability_context(
            pool.clone(),
            "p1".to_owned(),
            Some("r1".to_owned()),
            Some("t1".to_owned())
        )
        .await
        .is_ok());
        assert!(validate_observability_context(
            pool.clone(),
            "p1".to_owned(),
            Some("r1".to_owned()),
            None
        )
        .await
        .is_ok());
        assert!(validate_observability_context(
            pool.clone(),
            "p1".to_owned(),
            None,
            Some("t1".to_owned())
        )
        .await
        .is_ok());
        assert!(validate_observability_context(
            pool.clone(),
            "p1".to_owned(),
            Some("r2".to_owned()),
            None
        )
        .await
        .is_err());
        assert!(validate_observability_context(
            pool.clone(),
            "p1".to_owned(),
            None,
            Some("t2".to_owned())
        )
        .await
        .is_err());
        assert!(validate_observability_context(
            pool.clone(),
            "p1".to_owned(),
            Some("r1".to_owned()),
            Some("t2".to_owned())
        )
        .await
        .is_err());
        assert!(validate_observability_context(
            pool.clone(),
            "p1".to_owned(),
            Some("r1".to_owned()),
            Some("t1".to_owned())
        )
        .await
        .is_ok());
    }
}

#[cfg(test)]
mod agent_runtime_observability_tests {
    use super::{record_agent_runtime_event, AgentRuntimeEventInput};
    use serde_json::json;
    use sqlx::{sqlite::SqlitePoolOptions, Row};

    #[tokio::test]
    async fn role_runtime_events_are_linked_to_the_dispatched_task() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_runs(id TEXT,project_id TEXT);
             CREATE TABLE project_tasks(id TEXT,project_id TEXT);
             CREATE TABLE agent_task_dispatches(project_id TEXT,agent_run_id TEXT,task_id TEXT);
             CREATE TABLE engineering_observability_events(
                id TEXT PRIMARY KEY,project_id TEXT,run_id TEXT,task_id TEXT,component TEXT,
                event_type TEXT,severity TEXT,duration_ms INTEGER,details_json TEXT,created_at_unix INTEGER);
             INSERT INTO agent_runs VALUES('run-1','p1');
             INSERT INTO project_tasks VALUES('task-1','p1');
             INSERT INTO agent_task_dispatches VALUES('p1','run-1','task-1');"
        ).execute(&pool).await.unwrap();

        let writer = crate::sqlite_writer::SqliteWriteQueue::start(
            pool.clone(),
            "engineering-observability-test",
        )
        .await
        .unwrap();
        record_agent_runtime_event(
            pool.clone(),
            &writer,
            AgentRuntimeEventInput {
                project_id: "p1".to_owned(),
                run_id: "run-1".to_owned(),
                task_id: Some("task-1".to_owned()),
                role: "Reviewer".to_owned(),
                event_type: "request_started".to_owned(),
                severity: "info".to_owned(),
                duration_ms: None,
                details: json!({"model":"reviewer-model"}),
            },
        )
        .await
        .unwrap();
        record_agent_runtime_event(
            pool.clone(),
            &writer,
            AgentRuntimeEventInput {
                project_id: "p1".to_owned(),
                run_id: "run-1".to_owned(),
                task_id: Some("task-1".to_owned()),
                role: "Reviewer".to_owned(),
                event_type: "request_completed".to_owned(),
                severity: "info".to_owned(),
                duration_ms: Some(1250),
                details: json!({"http_status":200}),
            },
        )
        .await
        .unwrap();

        let rows=sqlx::query("SELECT component,event_type,duration_ms FROM engineering_observability_events ORDER BY created_at_unix,rowid")
            .fetch_all(&pool).await.unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].get::<String, _>("component"),
            "agent_runtime.Reviewer"
        );
        assert_eq!(rows[0].get::<String, _>("event_type"), "request_started");
        assert_eq!(rows[1].get::<String, _>("event_type"), "request_completed");
        assert_eq!(rows[1].get::<Option<i64>, _>("duration_ms"), Some(1250));

        assert!(record_agent_runtime_event(
            pool.clone(),
            &writer,
            AgentRuntimeEventInput {
                project_id: "p1".to_owned(),
                run_id: "run-1".to_owned(),
                task_id: Some("task-foreign".to_owned()),
                role: "Reviewer".to_owned(),
                event_type: "request_completed".to_owned(),
                severity: "info".to_owned(),
                duration_ms: Some(1),
                details: json!({}),
            },
        )
        .await
        .is_err());
        writer.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod integration_test_target_tests {
    use super::is_allowlisted_integration_test_ref;

    #[test]
    fn accepts_only_one_bounded_cargo_integration_test_target() {
        assert!(is_allowlisted_integration_test_ref(
            "cargo test --locked --test fault_recovery --no-fail-fast"
        ));
        assert!(!is_allowlisted_integration_test_ref(
            "cargo test --locked --test ../fault_recovery --no-fail-fast"
        ));
        assert!(!is_allowlisted_integration_test_ref(
            "cargo test --locked --test fault_recovery --no-fail-fast -- --ignored"
        ));
        assert!(!is_allowlisted_integration_test_ref(
            "cargo test --test fault_recovery --no-fail-fast"
        ));
        assert!(!is_allowlisted_integration_test_ref(
            "sh -c cargo test --locked --test fault_recovery --no-fail-fast"
        ));
    }
}

#[cfg(test)]
mod resource_intelligence_tests {
    use super::*;

    fn sample() -> ResourceSampleInput {
        ResourceSampleInput {
            cpu_percent: 35.0,
            memory_percent: 55.0,
            free_memory_mb: 8192,
            gpu_memory_percent: None,
            active_jobs: Some(0),
            gpu_utilization_percent: None,
            gpu_memory_used_mb: None,
            gpu_memory_total_mb: None,
            disk_read_mb_s: None,
            disk_write_mb_s: None,
            disk_queue_length: None,
            disk_latency_ms: None,
            network_rx_mb_s: None,
            network_tx_mb_s: None,
            network_utilization_percent: None,
            process_cpu_percent: None,
            process_memory_mb: None,
            agent_running: None,
            agent_queued: None,
            llm_in_flight: None,
            llm_queue_depth: None,
            llm_request_latency_ms: None,
            llm_ttft_ms: None,
            llm_inference_latency_ms: None,
            agent_attribution: None,
            process_attribution: None,
            llm_queue_wait_ms: None,
            llm_lease_duration_ms: None,
            llm_tokens_per_second: None,
            source: "unit-test".into(),
        }
    }

    #[test]
    fn cpu_is_only_a_dispatch_bottleneck_when_work_is_waiting() {
        let mut input = sample();
        input.cpu_percent = 98.0;
        assert_eq!(diagnose_resource_sample(&input)["status"], "partial");
        input.active_jobs = Some(1);
        assert_eq!(diagnose_resource_sample(&input)["status"], "critical");
        input.active_jobs = Some(0);
        input.agent_queued = Some(2);
        let diagnosis = diagnose_resource_sample(&input);
        assert_eq!(diagnosis["status"], "critical");
        assert_eq!(diagnosis["bottlenecks"][0]["component"], "cpu_saturation");
        assert!(diagnosis["recommended_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("reduce_agent_dispatch_parallelism")));
    }

    #[test]
    fn process_cpu_pressure_is_correlated_with_active_agent_work() {
        let mut input = sample();
        input.process_cpu_percent = Some(92.0);
        assert_eq!(diagnose_resource_sample(&input)["status"], "partial");
        input.active_jobs = Some(1);
        let diagnosis = diagnose_resource_sample(&input);
        assert_eq!(diagnosis["status"], "warning");
        assert_eq!(diagnosis["bottlenecks"][0]["component"], "cpu_saturation");
    }

    #[test]
    fn gpu_memory_and_compute_pressure_are_distinguished() {
        let mut input = sample();
        input.gpu_memory_percent = Some(98.0);
        input.gpu_utilization_percent = Some(99.0);
        input.llm_in_flight = Some(1);
        let diagnosis = diagnose_resource_sample(&input);
        let components = diagnosis["bottlenecks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["component"].as_str())
            .collect::<Vec<_>>();
        assert!(components.contains(&"gpu_vram_pressure"));
        assert!(components.contains(&"gpu_compute_saturation"));
        assert_eq!(diagnosis["status"], "critical");
    }

    #[test]
    fn disk_and_network_require_correlated_latency_and_pressure() {
        let mut input = sample();
        input.disk_queue_length = Some(8.0);
        input.disk_latency_ms = Some(60.0);
        input.network_utilization_percent = Some(97.0);
        input.llm_lease_duration_ms = Some(12000.0);
        let diagnosis = diagnose_resource_sample(&input);
        let components = diagnosis["bottlenecks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["component"].as_str())
            .collect::<Vec<_>>();
        assert!(components.contains(&"disk_io_contention"));
        assert!(components.contains(&"network_or_remote_runtime_path_pressure_suspected"));
        assert!(!components.contains(&"llm_queue_congestion"));
    }

    #[test]
    fn llm_queue_wait_is_a_bottleneck_signal() {
        let mut input = sample();
        input.llm_queue_depth = Some(2);
        input.llm_queue_wait_ms = Some(1500.0);
        let warning = diagnose_resource_sample(&input);
        assert_eq!(warning["status"], "warning");
        assert_eq!(
            warning["bottlenecks"][0]["component"],
            "llm_queue_congestion"
        );

        input.llm_queue_depth = Some(5);
        input.llm_queue_wait_ms = Some(6000.0);
        let critical = diagnose_resource_sample(&input);
        assert_eq!(critical["status"], "critical");
    }

    #[test]
    fn resource_hysteresis_holds_warning_until_release_threshold() {
        let mut input = sample();
        input.cpu_percent = 88.0;
        input.active_jobs = Some(1);
        let previous = json!({
            "status":"warning",
            "bottlenecks":[{
                "component":"cpu_saturation",
                "severity":"warning",
                "evidence":{"cpu_percent":93.0}
            }],
            "recommended_actions":["reduce_agent_dispatch_parallelism"]
        });
        let current = diagnose_resource_sample(&input);
        let held = apply_resource_hysteresis(Some(&previous), &input, current);
        assert_eq!(held["status"], "warning");
        assert_eq!(held["hysteresis"]["active"], true);

        input.cpu_percent = 80.0;
        let released =
            apply_resource_hysteresis(Some(&previous), &input, diagnose_resource_sample(&input));
        assert_ne!(released["status"], "warning");
    }

    #[test]
    fn agent_attribution_requires_bounded_numeric_per_agent_metrics() {
        assert!(valid_agent_attribution(&json!({
            "developer":{"cpu_percent":42.5,"memory_mb":512,"vram_mb":0}
        })));
        assert!(!valid_agent_attribution(&json!({
            "developer":{"cpu_percent":140.0}
        })));
        assert!(!valid_agent_attribution(&json!({
            "developer":{"cpu_percent":"high"}
        })));
        assert!(!valid_agent_attribution(&json!({})));
    }

    #[tokio::test]
    async fn llm_request_metrics_persist_queue_wait_and_verified_agent_identity() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE projects(id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO projects(id) VALUES('project-a')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE engineering_llm_request_metrics(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,model_id TEXT,
                request_latency_ms REAL,inference_latency_ms REAL,ttft_ms REAL,
                tokens_per_second REAL,completion_tokens INTEGER,queue_wait_ms REAL,
                agent_role TEXT,task_id TEXT,dispatch_id TEXT,observed_at_unix INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();

        record_llm_runtime_metrics(
            pool.clone(),
            "project-a".to_owned(),
            Some("qwen-local".to_owned()),
            Some(1200.0),
            Some(900.0),
            None,
            Some(42.0),
            Some(38),
            Some(125.0),
            Some("reviewer".to_owned()),
            Some("task-17".to_owned()),
            Some("dispatch-23".to_owned()),
        )
        .await
        .unwrap();

        let row = sqlx::query(
            "SELECT queue_wait_ms,agent_role,task_id,dispatch_id
             FROM engineering_llm_request_metrics WHERE project_id='project-a'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row.get::<f64, _>("queue_wait_ms"), 125.0);
        assert_eq!(row.get::<String, _>("agent_role"), "reviewer");
        assert_eq!(row.get::<String, _>("task_id"), "task-17");
        assert_eq!(row.get::<String, _>("dispatch_id"), "dispatch-23");
        pool.close().await;
    }

    #[test]
    fn process_attribution_accepts_per_process_cpu_ram_and_vram() {
        assert!(valid_process_attribution(&json!({
            "llama-server:4242":{
                "pid":4242,
                "cpu_percent":37.5,
                "memory_mb":8192.0,
                "vram_mb":6144.0
            }
        })));
    }

    #[test]
    fn process_attribution_rejects_invalid_pid_and_out_of_range_cpu() {
        assert!(!valid_process_attribution(&json!({
            "llama-server:0":{"pid":0,"memory_mb":1024.0}
        })));
        assert!(!valid_process_attribution(&json!({
            "llama-server:4242":{"pid":4242,"cpu_percent":101.0}
        })));
        assert!(!valid_process_attribution(&json!({})));
    }

    #[test]
    fn missing_extended_metrics_are_unknown_not_zero_pressure() {
        let diagnosis = diagnose_resource_sample(&sample());
        assert_eq!(diagnosis["status"], "partial");
        assert_eq!(diagnosis["bottlenecks"].as_array().unwrap().len(), 0);
        assert!(diagnosis["limitations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item
                .as_str()
                .unwrap_or_default()
                .contains("Missing metrics are unknown")));
    }

    #[test]
    fn llm_queue_pressure_recommends_admission_control() {
        let mut input = sample();
        input.llm_queue_depth = Some(5);
        input.llm_queue_wait_ms = Some(6000.0);
        let diagnosis = diagnose_resource_sample(&input);
        assert_eq!(diagnosis["status"], "critical");
        assert!(diagnosis["recommended_actions"]
            .as_array()
            .unwrap()
            .contains(&json!("apply_llm_admission_control")));
    }
}

#[cfg(test)]
mod agent_span_run_identity_tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn span_creation_rejects_dispatch_bound_to_another_run() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT NOT NULL,
                agent_run_id TEXT, status TEXT NOT NULL, lease_owner TEXT NOT NULL,
                lease_epoch INTEGER NOT NULL, lease_expires_at_unix INTEGER NOT NULL
            );
            CREATE TABLE agent_execution_spans(
                span_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT NOT NULL,
                dispatch_id TEXT NOT NULL, agent_run_id TEXT, span_kind TEXT NOT NULL,
                agent_role TEXT NOT NULL, lease_owner TEXT NOT NULL, lease_epoch INTEGER NOT NULL,
                status TEXT NOT NULL, started_at_unix_ms INTEGER NOT NULL
            );
            INSERT INTO agent_task_dispatches
                (id,project_id,task_id,agent_run_id,status,lease_owner,lease_epoch,lease_expires_at_unix)
            VALUES('dispatch-1','project-1','task-1','run-expected','running','worker-1',7,4102444800);",
        )
        .execute(&pool)
        .await
        .unwrap();

        let rejected = start_agent_execution_span(
            pool.clone(),
            "project-1".to_owned(),
            "task-1".to_owned(),
            "dispatch-1".to_owned(),
            Some("run-attacker".to_owned()),
            "agent_orchestration".to_owned(),
            "Developer".to_owned(),
            "worker-1".to_owned(),
            7,
        )
        .await;
        assert!(rejected.is_err());

        let created = start_agent_execution_span(
            pool.clone(),
            "project-1".to_owned(),
            "task-1".to_owned(),
            "dispatch-1".to_owned(),
            Some("run-expected".to_owned()),
            "agent_orchestration".to_owned(),
            "Developer".to_owned(),
            "worker-1".to_owned(),
            7,
        )
        .await
        .unwrap();
        let persisted_run: String =
            sqlx::query_scalar("SELECT agent_run_id FROM agent_execution_spans WHERE span_id=?")
                .bind(created)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(persisted_run, "run-expected");
    }
}
