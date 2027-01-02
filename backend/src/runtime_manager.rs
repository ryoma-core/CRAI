#[path = "runtime_budget.rs"]
mod runtime_budget;
#[path = "tiered_memory.rs"]
mod tiered_memory;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, SqlitePool};
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{watch, OnceCell, OwnedRwLockReadGuard, OwnedSemaphorePermit, RwLock, Semaphore};
use uuid::Uuid;

const PRIMARY_RECOVERY_PROBE_INTERVAL: Duration = Duration::from_secs(15);
const MODEL_STATUS_CACHE_TTL: Duration = Duration::from_millis(500);
const MODEL_STATUS_CACHE_CAPACITY: usize = 128;
const DEFAULT_RUNTIME_MAX_IN_FLIGHT: usize = 1;
const MAX_RUNTIME_MAX_IN_FLIGHT: usize = 16;
const DEFAULT_RUNTIME_QUEUE_TIMEOUT_SECS: u64 = 180;
const RUNTIME_ADMISSION_LEASE_TTL_SECS: i64 = 300;
const RUNTIME_ADMISSION_RENEW_INTERVAL_SECS: u64 = 60;
const RUNTIME_ADMISSION_POLL_INTERVAL_MS: u64 = 100;
#[cfg(test)]
const RUNTIME_ADMISSION_AGING_INTERVAL_SECS: i64 = 30;
#[cfg(test)]
const RUNTIME_ADMISSION_MAX_PRIORITY: i64 = 2;
const RESOURCE_PRESSURE_DEESCALATION_COOLDOWN_SECS: u64 = 30;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeAdmissionPriority {
    Background,
    Normal,
    Interactive,
}

impl RuntimeAdmissionPriority {
    fn as_i64(self) -> i64 {
        match self {
            Self::Background => 0,
            Self::Normal => 1,
            Self::Interactive => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeRequestClass {
    InteractiveChat,
    AgentExecution,
    KnowledgeProcessing,
    AssetAnalysis,
    BackgroundMaintenance,
}

impl RuntimeRequestClass {
    pub fn priority(self) -> RuntimeAdmissionPriority {
        match self {
            Self::InteractiveChat | Self::AssetAnalysis => RuntimeAdmissionPriority::Interactive,
            Self::AgentExecution | Self::KnowledgeProcessing => RuntimeAdmissionPriority::Normal,
            Self::BackgroundMaintenance => RuntimeAdmissionPriority::Background,
        }
    }
}

#[cfg(test)]
fn effective_runtime_admission_priority(
    priority: i64,
    enqueued_at_unix: i64,
    now_unix: i64,
) -> i64 {
    let waited = now_unix.saturating_sub(enqueued_at_unix).max(0);
    (priority + waited / RUNTIME_ADMISSION_AGING_INTERVAL_SECS)
        .clamp(0, RUNTIME_ADMISSION_MAX_PRIORITY)
}

fn runtime_max_in_flight_from(value: Option<&str>) -> usize {
    value
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|limit| (1..=MAX_RUNTIME_MAX_IN_FLIGHT).contains(limit))
        .unwrap_or(DEFAULT_RUNTIME_MAX_IN_FLIGHT)
}

fn runtime_queue_timeout_from(value: Option<&str>) -> Duration {
    let seconds = value
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|seconds| (1..=600).contains(seconds))
        .unwrap_or(DEFAULT_RUNTIME_QUEUE_TIMEOUT_SECS);
    Duration::from_secs(seconds)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuntimeProfile {
    General,
    Asset,
}

impl RuntimeProfile {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "general" => Ok(Self::General),
            "asset" => Ok(Self::Asset),
            _ => Err("profile must be 'general' or 'asset'".to_string()),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::Asset => "asset",
        }
    }
}

pub struct RuntimeLease {
    _guard: OwnedRwLockReadGuard<()>,
    _request_slot: OwnedSemaphorePermit,
    _distributed_admission: Option<DistributedAdmissionLease>,
    _postgres_distributed_admission: Option<PgDistributedAdmissionLease>,
    model_id: Option<String>,
    base_url: String,
    failover_transition: Option<&'static str>,
    queue_wait_ms: u64,
    _resource_admission: RuntimeResourceAdmission,
}

struct PgDistributedAdmissionLease {
    pool: PgPool,
    lease_id: String,
    stop: watch::Sender<bool>,
    lost: watch::Receiver<bool>,
}

impl Drop for PgDistributedAdmissionLease {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        let pool = self.pool.clone();
        let lease_id = self.lease_id.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = crate::postgres::pg_release_runtime_admission_lease(&pool, &lease_id).await;
            });
        }
    }
}

async fn acquire_postgres_distributed_admission(
    pool: &PgPool,
    endpoint_key: &str,
    limit: usize,
    timeout: Duration,
    priority: RuntimeAdmissionPriority,
) -> Result<PgDistributedAdmissionLease, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    let waiter_id = Uuid::new_v4().to_string();
    let enqueued_at = unix_time_seconds()?;
    let expires_at = enqueued_at
        .saturating_add(i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX))
        .saturating_add(30);
    crate::postgres::pg_enqueue_runtime_admission_waiter(
        pool,
        &waiter_id,
        endpoint_key,
        priority.as_i64() as i32,
        enqueued_at,
        expires_at,
    )
    .await
    .map_err(|e| format!("Register PostgreSQL Runtime admission waiter: {e}"))?;

    let acquisition = async {
        loop {
            let now = unix_time_seconds()?;
            let lease_id = Uuid::new_v4().to_string();
            let command = crate::postgres::PgRuntimeAdmissionAttempt {
                endpoint_key: endpoint_key.to_owned(),
                waiter_id: waiter_id.clone(),
                lease_id: lease_id.clone(),
                limit: i32::try_from(limit.clamp(1, MAX_RUNTIME_MAX_IN_FLIGHT))
                    .map_err(|e| e.to_string())?,
                priority: priority.as_i64() as i32,
                now_unix: now,
                waiter_expires_at_unix: expires_at,
                lease_expires_at_unix: now.saturating_add(RUNTIME_ADMISSION_LEASE_TTL_SECS),
            };
            if crate::postgres::pg_runtime_admission_attempt(pool, &command).await? {
                let (stop, mut stop_rx) = watch::channel(false);
                let (lost, lost_rx) = watch::channel(false);
                let renew_pool = pool.clone();
                let renew_id = lease_id.clone();
                let lost_signal = lost.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(RUNTIME_ADMISSION_RENEW_INTERVAL_SECS)) => {
                                let now = match unix_time_seconds() {
                                    Ok(now) => now,
                                    Err(_) => { let _ = lost_signal.send(true); break; }
                                };
                                let expires = now.saturating_add(RUNTIME_ADMISSION_LEASE_TTL_SECS);
                                match crate::postgres::pg_renew_runtime_admission_lease(
                                    &renew_pool, &renew_id, now, expires,
                                ).await {
                                    Ok(true) => {}
                                    Ok(false) | Err(_) => { let _ = lost_signal.send(true); break; }
                                }
                            }
                            changed = stop_rx.changed() => {
                                if changed.is_err() || *stop_rx.borrow() { break; }
                            }
                        }
                    }
                });
                return Ok(PgDistributedAdmissionLease { pool: pool.clone(), lease_id, stop, lost: lost_rx });
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "PostgreSQL Runtime admission queue timed out after {} seconds",
                    timeout.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(RUNTIME_ADMISSION_POLL_INTERVAL_MS)).await;
        }
    }.await;

    if acquisition.is_err() {
        let _ = sqlx::query("DELETE FROM runtime.runtime_admission_waiters WHERE waiter_id=$1")
            .bind(&waiter_id)
            .execute(pool)
            .await;
    }
    acquisition
}

struct RuntimeResourceAdmission {
    active: Arc<AtomicUsize>,
    last_latency_ms: Arc<AtomicU64>,
    started_at: Instant,
}

impl Drop for RuntimeResourceAdmission {
    fn drop(&mut self) {
        let elapsed = self.started_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.last_latency_ms.store(elapsed, Ordering::Release);
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

struct RuntimeQueueWaiter(Arc<AtomicUsize>);

impl Drop for RuntimeQueueWaiter {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl RuntimeLease {
    pub fn model_id(&self) -> Option<&str> {
        self.model_id.as_deref()
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn failover_transition(&self) -> Option<&'static str> {
        self.failover_transition
    }

    /// Time spent waiting for local/shared admission before runtime dispatch.
    pub fn queue_wait_ms(&self) -> u64 {
        self.queue_wait_ms
    }

    /// Reject dispatch when the cross-process admission slot was lost.
    pub fn ensure_admission_valid(&self) -> Result<(), String> {
        if self
            ._distributed_admission
            .as_ref()
            .is_some_and(|lease| *lease.lost.borrow())
            || self
                ._postgres_distributed_admission
                .as_ref()
                .is_some_and(|lease| *lease.lost.borrow())
        {
            return Err("Runtime admission lease was lost; refusing request dispatch".into());
        }
        Ok(())
    }
}

fn parse_model_status(status: &Value, model_id: &str) -> Result<String, String> {
    if status.get("failed").and_then(Value::as_bool) == Some(true) {
        let exit_code = status.get("exit_code").and_then(Value::as_i64);
        return Err(format!(
            "llama.cpp model '{}' failed to load (exit code: {:?})",
            model_id, exit_code
        ));
    }
    status
        .get("value")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "Model '{}' status has no value in llama.cpp /models response",
                model_id
            )
        })
}

fn parse_model_status_entry(status: Option<&Value>, model_id: &str) -> Result<String, String> {
    match status {
        Some(status) => parse_model_status(status, model_id),
        // Static llama-server instances expose the currently loaded model in /models
        // but do not include Router's nested status object. Presence in this list is
        // sufficient evidence that this model is already loaded; attempting the
        // Router-only /models/load operation would incorrectly return HTTP 404.
        None => Ok("loaded".to_string()),
    }
}

pub struct RuntimeManager {
    client: Client,
    base_url: String,
    admission_key: String,
    text_model_id: String,
    vision_model_id: String,
    failover_url: Option<String>,
    failover_text_model_id: Option<String>,
    gate: Arc<RwLock<()>>,
    request_slots: Arc<Semaphore>,
    max_in_flight: usize,
    adaptive_max_in_flight: AtomicUsize,
    resource_pressure_severity: AtomicUsize,
    resource_pressure_changed_unix: AtomicU64,
    resource_pressure_expires_unix: AtomicU64,
    active_admissions: Arc<AtomicUsize>,
    queued_requests: Arc<AtomicUsize>,
    last_lease_duration_ms: Arc<AtomicU64>,
    last_queue_wait_ms: AtomicU64,
    request_queue_timeout: Duration,
    admission_store: Option<SqlitePool>,
    postgres_admission_store: Option<PgPool>,
    admission_writer: Option<crate::sqlite_writer::SqliteWriteQueue>,
    admission_schema: OnceCell<()>,
    active_profile: RwLock<RuntimeProfile>,
    failover_active: AtomicBool,
    last_primary_probe: Mutex<Instant>,
    model_status_cache: Mutex<ModelStatusCache>,
    model_status_inflight: Mutex<HashMap<ModelStatusKey, SharedModelStatusCell>>,
    model_status_cache_epoch: AtomicU64,
    operation_timeout: Duration,
}

type ModelStatusKey = (String, String);
type SharedModelStatusCell = Arc<OnceCell<Result<String, String>>>;

struct CachedModelStatus {
    checked_at: Instant,
    status: String,
    last_used: u64,
}

struct ModelStatusCache {
    entries: HashMap<ModelStatusKey, CachedModelStatus>,
    access_clock: u64,
    capacity: usize,
}

impl ModelStatusCache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            access_clock: 0,
            capacity: capacity.max(1),
        }
    }

    fn next_access(&mut self) -> u64 {
        self.access_clock = self.access_clock.wrapping_add(1).max(1);
        self.access_clock
    }

    fn get(&mut self, key: &ModelStatusKey, now: Instant) -> Option<String> {
        let is_fresh = self
            .entries
            .get(key)
            .is_some_and(|entry| now.duration_since(entry.checked_at) < MODEL_STATUS_CACHE_TTL);
        if !is_fresh {
            self.entries.remove(key);
            return None;
        }
        let last_used = self.next_access();
        let entry = self.entries.get_mut(key)?;
        entry.last_used = last_used;
        Some(entry.status.clone())
    }

    fn insert(&mut self, key: ModelStatusKey, status: String, now: Instant) {
        self.entries
            .retain(|_, entry| now.duration_since(entry.checked_at) < MODEL_STATUS_CACHE_TTL);
        if !self.entries.contains_key(&key) && self.entries.len() >= self.capacity {
            if let Some(oldest_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            {
                self.entries.remove(&oldest_key);
            }
        }
        let last_used = self.next_access();
        self.entries.insert(
            key,
            CachedModelStatus {
                checked_at: now,
                status,
                last_used,
            },
        );
    }

    fn invalidate(&mut self, key: &ModelStatusKey) {
        self.entries.remove(key);
    }
}

struct DistributedAdmissionLease {
    pool: SqlitePool,
    writer: Option<crate::sqlite_writer::SqliteWriteQueue>,
    lease_id: String,
    stop: watch::Sender<bool>,
    lost: watch::Receiver<bool>,
}

impl DistributedAdmissionLease {
    #[cfg(test)]
    async fn release(&mut self) -> Result<(), String> {
        let _ = self.stop.send(true);
        sqlx::query("DELETE FROM runtime_admission_leases WHERE lease_id = ?")
            .bind(&self.lease_id)
            .execute(&self.pool)
            .await
            .map_err(|error| format!("Release shared runtime admission lease: {error}"))?;
        Ok(())
    }
}

impl Drop for DistributedAdmissionLease {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        let writer = self.writer.clone();
        let pool = self.pool.clone();
        #[cfg(not(test))]
        let _ = &pool;
        let lease_id = self.lease_id.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if let Some(writer) = writer {
                    let _ = writer.execute("runtime-admission-drop-lease", vec![
                        crate::sqlite_writer::WriteStatement::new(
                            "DELETE FROM runtime_admission_leases WHERE lease_id = ?",
                            vec![crate::sqlite_writer::SqliteValue::Text(lease_id)],
                        ),
                    ]).await;
                } else {
                    #[cfg(test)]
                    {
                        let _ = sqlx::query("DELETE FROM runtime_admission_leases WHERE lease_id = ?")
                            .bind(lease_id).execute(&pool).await;
                    }
                    #[cfg(not(test))]
                    {
                        eprintln!("Runtime admission lease drop had no SQLite Writer; TTL recovery will reclaim it");
                    }
                }
            });
        }
    }
}

async fn shared_resource_admission_limit(pool: &SqlitePool, configured: usize) -> usize {
    let now = unix_time_seconds().unwrap_or(0);
    let rows = sqlx::query_scalar::<_, String>(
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
    .fetch_all(pool)
    .await;
    let Ok(rows) = rows else {
        return configured;
    };
    let mut severity = "normal";
    for raw in rows {
        let status = serde_json::from_str::<Value>(&raw).ok().and_then(|value| {
            value
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        match status.as_deref() {
            Some("critical") => {
                severity = "critical";
                break;
            }
            Some("warning") if severity != "critical" => severity = "warning",
            _ => {}
        }
    }
    let adaptive = match severity {
        "critical" => 1,
        "warning" => configured.div_ceil(2).max(1),
        _ => configured,
    };
    adaptive.min(configured).max(1)
}

fn unix_time_seconds() -> Result<i64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .map_err(|error| format!("System clock is before Unix epoch: {error}"))
}

async fn renew_distributed_admission_lease(
    pool: &SqlitePool,
    writer: Option<&crate::sqlite_writer::SqliteWriteQueue>,
    lease_id: &str,
    now_unix: i64,
    expires_at_unix: i64,
) -> Result<bool, String> {
    #[cfg(not(test))]
    let _ = pool;
    if let Some(writer) = writer {
        let result = writer.execute("runtime-admission-renew-lease", vec![
            crate::sqlite_writer::WriteStatement::new(
                "UPDATE runtime_admission_leases SET expires_at_unix = ? WHERE lease_id = ? AND expires_at_unix > ?",
                vec![
                    crate::sqlite_writer::SqliteValue::Integer(expires_at_unix),
                    crate::sqlite_writer::SqliteValue::Text(lease_id.to_owned()),
                    crate::sqlite_writer::SqliteValue::Integer(now_unix),
                ],
            ),
        ]).await?;
        Ok(result.rows_affected == 1)
    } else {
        #[cfg(test)]
        {
            let result = sqlx::query(
                "UPDATE runtime_admission_leases SET expires_at_unix = ? WHERE lease_id = ? AND expires_at_unix > ?",
            ).bind(expires_at_unix).bind(lease_id).bind(now_unix)
             .execute(pool).await
             .map_err(|error| format!("Renew shared runtime admission lease: {error}"))?;
            Ok(result.rows_affected() == 1)
        }
        #[cfg(not(test))]
        {
            Err("Runtime admission lease renewal requires the SQLite Writer queue".into())
        }
    }
}

#[cfg(test)]
async fn acquire_distributed_admission(
    pool: &SqlitePool,
    endpoint_key: &str,
    limit: usize,
    timeout: Duration,
    schema: &OnceCell<()>,
) -> Result<DistributedAdmissionLease, String> {
    acquire_distributed_admission_with_priority(
        pool,
        endpoint_key,
        limit,
        timeout,
        RuntimeAdmissionPriority::Normal,
        schema,
    )
    .await
}

#[cfg(test)]
async fn acquire_distributed_admission_with_priority(
    pool: &SqlitePool,
    endpoint_key: &str,
    limit: usize,
    timeout: Duration,
    priority: RuntimeAdmissionPriority,
    schema: &OnceCell<()>,
) -> Result<DistributedAdmissionLease, String> {
    acquire_distributed_admission_inner(pool, endpoint_key, limit, timeout, priority, schema, None)
        .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeAdmissionAttemptCommand {
    pub endpoint_key: String,
    pub waiter_id: String,
    pub lease_id: String,
    pub limit: usize,
}

pub async fn runtime_admission_attempt_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &RuntimeAdmissionAttemptCommand,
) -> Result<Value, String> {
    let endpoint_key = &command.endpoint_key;
    let waiter_id = &command.waiter_id;
    let lease_id = &command.lease_id;
    let limit = command.limit;
    let now = unix_time_seconds()?;
    sqlx::query("DELETE FROM runtime_admission_leases WHERE expires_at_unix <= ?")
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Expire stale runtime admission leases: {error}"))?;
    sqlx::query("DELETE FROM runtime_admission_waiters WHERE expires_at_unix <= ?")
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Expire stale runtime admission waiters: {error}"))?;
    let queue_head = sqlx::query_scalar::<_, String>(
                "SELECT waiter_id FROM runtime_admission_waiters
                 WHERE endpoint_key = ?
                 ORDER BY MIN(2, priority + CAST(MAX(0, ? - enqueued_at_unix) / 30 AS INTEGER)) DESC,
                          rowid ASC LIMIT 1",
            )
            .bind(endpoint_key)
            .bind(now)
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| format!("Read shared runtime admission queue head: {error}"))?;
    let is_queue_head = queue_head.as_deref() == Some(waiter_id.as_str());

    let persisted_limit = sqlx::query_scalar::<_, i64>(
        "SELECT max_in_flight FROM runtime_admission_limits WHERE endpoint_key = ?",
    )
    .bind(endpoint_key)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| format!("Read shared runtime admission capacity: {error}"))?;
    match persisted_limit {
        None => {
            sqlx::query(
                        "INSERT INTO runtime_admission_limits (endpoint_key,max_in_flight,updated_at_unix) VALUES(?,?,?)",
                    )
                    .bind(endpoint_key)
                    .bind(limit as i64)
                    .bind(now)
                    .execute(&mut *connection)
                    .await
                    .map_err(|error| format!("Persist shared runtime admission capacity: {error}"))?;
        }
        Some(existing) if existing != limit as i64 => {
            let active_leases = sqlx::query_scalar::<_, i64>(
                        "SELECT COUNT(*) FROM runtime_admission_leases WHERE endpoint_key = ? AND expires_at_unix > ?",
                    )
                    .bind(endpoint_key)
                    .bind(now)
                    .fetch_one(&mut *connection)
                    .await
                    .map_err(|error| format!("Count active shared runtime admission leases: {error}"))?;
            if active_leases > 0 {
                return Err(format!(
                            "Runtime admission capacity mismatch for the configured cluster: database={}, process={}; stop all Backend instances before changing CRAI_RUNTIME_MAX_IN_FLIGHT",
                            existing, limit
                        ));
            }
            sqlx::query(
                        "UPDATE runtime_admission_limits SET max_in_flight = ?, updated_at_unix = ? WHERE endpoint_key = ?",
                    )
                    .bind(limit as i64)
                    .bind(now)
                    .bind(endpoint_key)
                    .execute(&mut *connection)
                    .await
                    .map_err(|error| format!("Update shared runtime admission capacity: {error}"))?;
        }
        Some(_) => {}
    }

    let mut acquired = false;
    if is_queue_head {
        for slot_index in 0..limit {
            let result = sqlx::query(
                "INSERT OR IGNORE INTO runtime_admission_leases \
                         (endpoint_key,slot_index,lease_id,expires_at_unix,created_at_unix) \
                         VALUES(?,?,?,?,?)",
            )
            .bind(endpoint_key)
            .bind(slot_index as i64)
            .bind(lease_id)
            .bind(now.saturating_add(RUNTIME_ADMISSION_LEASE_TTL_SECS))
            .bind(now)
            .execute(&mut *connection)
            .await
            .map_err(|error| format!("Claim shared runtime admission slot: {error}"))?;
            if result.rows_affected() == 1 {
                acquired = true;
                break;
            }
        }
        if acquired {
            sqlx::query("DELETE FROM runtime_admission_waiters WHERE waiter_id = ?")
                .bind(waiter_id)
                .execute(&mut *connection)
                .await
                .map_err(|error| format!("Remove admitted runtime waiter: {error}"))?;
        }
    }

    Ok(json!({ "acquired": acquired }))
}

async fn acquire_distributed_admission_inner(
    pool: &SqlitePool,
    endpoint_key: &str,
    limit: usize,
    timeout: Duration,
    priority: RuntimeAdmissionPriority,
    schema: &OnceCell<()>,
    writer: Option<crate::sqlite_writer::SqliteWriteQueue>,
) -> Result<DistributedAdmissionLease, String> {
    schema
        .get_or_try_init(|| async {
            if let Some(writer) = writer.as_ref() {
                writer.execute("runtime-admission-create-leases", vec![crate::sqlite_writer::WriteStatement::new(
                    r#"CREATE TABLE IF NOT EXISTS runtime_admission_leases (
                        endpoint_key TEXT NOT NULL, slot_index INTEGER NOT NULL, lease_id TEXT NOT NULL UNIQUE,
                        expires_at_unix INTEGER NOT NULL, created_at_unix INTEGER NOT NULL,
                        PRIMARY KEY(endpoint_key, slot_index)
                    )"#, vec![]
                )]).await?;
            } else {
                #[cfg(test)]
                {
                    sqlx::query(r#"CREATE TABLE IF NOT EXISTS runtime_admission_leases (
                        endpoint_key TEXT NOT NULL, slot_index INTEGER NOT NULL, lease_id TEXT NOT NULL UNIQUE,
                        expires_at_unix INTEGER NOT NULL, created_at_unix INTEGER NOT NULL,
                        PRIMARY KEY(endpoint_key, slot_index)
                    )"#).execute(pool).await.map_err(|error| format!("Initialize shared runtime admission table: {error}"))?;
                }
                #[cfg(not(test))]
                {
                    return Err("Runtime admission schema creation requires the SQLite Writer queue".into());
                }
            }
            if let Some(writer) = writer.as_ref() {
                writer.execute("runtime-admission-create-limits", vec![crate::sqlite_writer::WriteStatement::new(
                    r#"CREATE TABLE IF NOT EXISTS runtime_admission_limits (
                        endpoint_key TEXT PRIMARY KEY, max_in_flight INTEGER NOT NULL CHECK(max_in_flight BETWEEN 1 AND 16),
                        updated_at_unix INTEGER NOT NULL
                    )"#, vec![]
                )]).await?;
            } else {
                #[cfg(test)]
                {
                    sqlx::query(r#"CREATE TABLE IF NOT EXISTS runtime_admission_limits (
                        endpoint_key TEXT PRIMARY KEY, max_in_flight INTEGER NOT NULL CHECK(max_in_flight BETWEEN 1 AND 16),
                        updated_at_unix INTEGER NOT NULL
                    )"#).execute(pool).await.map_err(|error| format!("Initialize shared runtime admission limits: {error}"))?;
                }
                #[cfg(not(test))]
                {
                    return Err("Runtime admission schema creation requires the SQLite Writer queue".into());
                }
            }
            if let Some(writer) = writer.as_ref() {
                writer.execute("runtime-admission-create-waiters", vec![crate::sqlite_writer::WriteStatement::new(
                    r#"CREATE TABLE IF NOT EXISTS runtime_admission_waiters (
                        waiter_id TEXT PRIMARY KEY, endpoint_key TEXT NOT NULL, expires_at_unix INTEGER NOT NULL,
                        priority INTEGER NOT NULL DEFAULT 1, enqueued_at_unix INTEGER NOT NULL DEFAULT 0
                    )"#, vec![]
                )]).await?;
            } else {
                #[cfg(test)]
                {
                    sqlx::query(r#"CREATE TABLE IF NOT EXISTS runtime_admission_waiters (
                        waiter_id TEXT PRIMARY KEY, endpoint_key TEXT NOT NULL, expires_at_unix INTEGER NOT NULL,
                        priority INTEGER NOT NULL DEFAULT 1, enqueued_at_unix INTEGER NOT NULL DEFAULT 0
                    )"#).execute(pool).await.map_err(|error| format!("Initialize shared runtime admission wait queue: {error}"))?;
                }
                #[cfg(not(test))]
                {
                    return Err("Runtime admission schema creation requires the SQLite Writer queue".into());
                }
            }

            // CREATE TABLE IF NOT EXISTS does not evolve an existing database.
            // Add columns in place so existing FIFO waiters remain valid.
            let columns = sqlx::query_scalar::<_, String>(
                "SELECT name FROM pragma_table_info('runtime_admission_waiters')",
            ).fetch_all(pool).await
                .map_err(|error| format!("Inspect shared runtime admission wait queue schema: {error}"))?;
            let add_priority = !columns.iter().any(|column| column == "priority");
            let add_enqueue_time = !columns.iter().any(|column| column == "enqueued_at_unix");
            if add_priority || add_enqueue_time {
                if let Some(writer) = writer.as_ref() {
                    let mut statements = Vec::new();
                    if add_priority {
                        statements.push(crate::sqlite_writer::WriteStatement::new(
                            "ALTER TABLE runtime_admission_waiters ADD COLUMN priority INTEGER NOT NULL DEFAULT 1",
                            vec![],
                        ));
                    }
                    if add_enqueue_time {
                        statements.push(crate::sqlite_writer::WriteStatement::new(
                            "ALTER TABLE runtime_admission_waiters ADD COLUMN enqueued_at_unix INTEGER NOT NULL DEFAULT 0",
                            vec![],
                        ));
                        let migration_now = unix_time_seconds()?;
                        statements.push(crate::sqlite_writer::WriteStatement::new(
                            "UPDATE runtime_admission_waiters SET enqueued_at_unix = ? WHERE enqueued_at_unix = 0",
                            vec![crate::sqlite_writer::SqliteValue::Integer(migration_now)],
                        ));
                    }
                    writer.execute("runtime-admission-migrate-waiters", statements).await?;
                } else {
                    #[cfg(test)]
                    {
                        let mut migration = pool.begin_with("BEGIN IMMEDIATE").await
                            .map_err(|error| format!("Begin runtime admission schema migration: {error}"))?;
                        if add_priority {
                            sqlx::query("ALTER TABLE runtime_admission_waiters ADD COLUMN priority INTEGER NOT NULL DEFAULT 1")
                                .execute(&mut *migration).await
                                .map_err(|error| format!("Migrate runtime admission priority: {error}"))?;
                        }
                        if add_enqueue_time {
                            sqlx::query("ALTER TABLE runtime_admission_waiters ADD COLUMN enqueued_at_unix INTEGER NOT NULL DEFAULT 0")
                                .execute(&mut *migration).await
                                .map_err(|error| format!("Migrate runtime admission enqueue time: {error}"))?;
                            let migration_now = unix_time_seconds()?;
                            sqlx::query("UPDATE runtime_admission_waiters SET enqueued_at_unix = ? WHERE enqueued_at_unix = 0")
                                .bind(migration_now).execute(&mut *migration).await
                                .map_err(|error| format!("Backfill runtime admission enqueue time: {error}"))?;
                        }
                        migration.commit().await
                            .map_err(|error| format!("Commit runtime admission schema migration: {error}"))?;
                    }
                    #[cfg(not(test))]
                    {
                        return Err("Runtime admission schema migration requires the SQLite Writer queue".into());
                    }
                }
            }
            Ok::<(), String>(())
        })
        .await?;

    let deadline = tokio::time::Instant::now() + timeout;
    let waiter_id = Uuid::new_v4().to_string();
    let timeout_seconds = i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX);
    let enqueued_at_unix = unix_time_seconds()?;
    let waiter_expires_at = enqueued_at_unix
        .saturating_add(timeout_seconds)
        .saturating_add(30);
    if let Some(writer) = writer.as_ref() {
        writer.execute("runtime-admission-register-waiter", vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO runtime_admission_waiters (waiter_id,endpoint_key,expires_at_unix,priority,enqueued_at_unix) VALUES(?,?,?,?,?)",
            vec![
                crate::sqlite_writer::SqliteValue::Text(waiter_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(endpoint_key.to_owned()),
                crate::sqlite_writer::SqliteValue::Integer(waiter_expires_at),
                crate::sqlite_writer::SqliteValue::Integer(priority.as_i64()),
                crate::sqlite_writer::SqliteValue::Integer(enqueued_at_unix),
            ],
        )]).await?;
    } else {
        #[cfg(test)]
        {
            sqlx::query("INSERT INTO runtime_admission_waiters (waiter_id,endpoint_key,expires_at_unix,priority,enqueued_at_unix) VALUES(?,?,?,?,?)")
                .bind(&waiter_id).bind(endpoint_key).bind(waiter_expires_at)
                .bind(priority.as_i64()).bind(enqueued_at_unix).execute(pool).await
                .map_err(|error| format!("Register shared runtime admission waiter: {error}"))?;
        }
        #[cfg(not(test))]
        {
            return Err(
                "Runtime admission waiter registration requires the SQLite Writer queue".into(),
            );
        }
    }
    let acquisition = async {
        loop {
            let now = unix_time_seconds()?;
            let lease_id = Uuid::new_v4().to_string();
            let acquired = if let Some(writer) = writer.as_ref() {
                let command = RuntimeAdmissionAttemptCommand {
                    endpoint_key: endpoint_key.to_owned(),
                    waiter_id: waiter_id.clone(),
                    lease_id: lease_id.clone(),
                    limit,
                };
                let task_id = Uuid::new_v4().to_string();
                let created_at_unix_ms = now.saturating_mul(1000).max(1);
                let task = crate::task_protocol::TaskEnvelope {
                    protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
                    task_id: task_id.clone(),
                    correlation_id: task_id,
                    requester_id: "backend.runtime_manager".into(),
                    target_id: "sqlite_writer.agent".into(),
                    task_type: "sqlite_writer".into(),
                    operation: "runtime.admission.attempt".into(),
                    payload: None,
                    payload_ref: None,
                    status: crate::task_protocol::TaskStatus::Pending,
                    created_at_unix_ms,
                    deadline_at_unix_ms: created_at_unix_ms.saturating_add(10_000),
                    attempt: 1,
                    max_attempts: 3,
                    lease_owner: None,
                    lease_expires_at_unix_ms: None,
                    error: None,
                    cancel_requested_at_unix_ms: None,
                    acknowledged_at_unix_ms: None,
                };
                let ticket = writer.submit_runtime_admission_attempt_task(&task, command).await?;
                let result = ticket.wait().await?;
                let payload = result.returned_text.as_deref()
                    .ok_or_else(|| "Runtime admission Writer result is missing".to_string())?;
                let value = serde_json::from_str::<Value>(payload)
                    .map_err(|error| format!("Runtime admission Writer result is invalid: {error}"))?;
                value.get("acquired").and_then(Value::as_bool).unwrap_or(false)
            } else {
                #[cfg(test)]
                {
                let _transaction_writer_guard = if let Some(writer) = writer.as_ref() { Some(writer.lock_transaction().await) } else { None };
                let mut transaction = pool
                    .begin_with("BEGIN IMMEDIATE")
                    .await
                    .map_err(|error| format!("Begin shared runtime admission transaction: {error}"))?;
                sqlx::query("DELETE FROM runtime_admission_leases WHERE expires_at_unix <= ?")
                    .bind(now)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| format!("Expire stale runtime admission leases: {error}"))?;
                sqlx::query("DELETE FROM runtime_admission_waiters WHERE expires_at_unix <= ?")
                    .bind(now)
                    .execute(&mut *transaction)
                    .await
                    .map_err(|error| format!("Expire stale runtime admission waiters: {error}"))?;
                let queue_head = sqlx::query_scalar::<_, String>(
                    "SELECT waiter_id FROM runtime_admission_waiters
                     WHERE endpoint_key = ?
                     ORDER BY MIN(2, priority + CAST(MAX(0, ? - enqueued_at_unix) / 30 AS INTEGER)) DESC,
                              rowid ASC LIMIT 1",
                )
                .bind(endpoint_key)
                .bind(now)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| format!("Read shared runtime admission queue head: {error}"))?;
                let is_queue_head = queue_head.as_deref() == Some(waiter_id.as_str());

                let persisted_limit = sqlx::query_scalar::<_, i64>(
                    "SELECT max_in_flight FROM runtime_admission_limits WHERE endpoint_key = ?",
                )
                .bind(endpoint_key)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| format!("Read shared runtime admission capacity: {error}"))?;
                match persisted_limit {
                    None => {
                        sqlx::query(
                            "INSERT INTO runtime_admission_limits (endpoint_key,max_in_flight,updated_at_unix) VALUES(?,?,?)",
                        )
                        .bind(endpoint_key)
                        .bind(limit as i64)
                        .bind(now)
                        .execute(&mut *transaction)
                        .await
                        .map_err(|error| format!("Persist shared runtime admission capacity: {error}"))?;
                    }
                    Some(existing) if existing != limit as i64 => {
                        let active_leases = sqlx::query_scalar::<_, i64>(
                            "SELECT COUNT(*) FROM runtime_admission_leases WHERE endpoint_key = ? AND expires_at_unix > ?",
                        )
                        .bind(endpoint_key)
                        .bind(now)
                        .fetch_one(&mut *transaction)
                        .await
                        .map_err(|error| format!("Count active shared runtime admission leases: {error}"))?;
                        if active_leases > 0 {
                            return Err(format!(
                                "Runtime admission capacity mismatch for the configured cluster: database={}, process={}; stop all Backend instances before changing CRAI_RUNTIME_MAX_IN_FLIGHT",
                                existing, limit
                            ));
                        }
                        sqlx::query(
                            "UPDATE runtime_admission_limits SET max_in_flight = ?, updated_at_unix = ? WHERE endpoint_key = ?",
                        )
                        .bind(limit as i64)
                        .bind(now)
                        .bind(endpoint_key)
                        .execute(&mut *transaction)
                        .await
                        .map_err(|error| format!("Update shared runtime admission capacity: {error}"))?;
                    }
                    Some(_) => {}
                }

                let mut acquired = false;
                if is_queue_head {
                    for slot_index in 0..limit {
                        let result = sqlx::query(
                            "INSERT OR IGNORE INTO runtime_admission_leases \
                             (endpoint_key,slot_index,lease_id,expires_at_unix,created_at_unix) \
                             VALUES(?,?,?,?,?)",
                        )
                        .bind(endpoint_key)
                        .bind(slot_index as i64)
                        .bind(&lease_id)
                        .bind(now.saturating_add(RUNTIME_ADMISSION_LEASE_TTL_SECS))
                        .bind(now)
                        .execute(&mut *transaction)
                        .await
                        .map_err(|error| format!("Claim shared runtime admission slot: {error}"))?;
                        if result.rows_affected() == 1 {
                            acquired = true;
                            break;
                        }
                    }
                    if acquired {
                        sqlx::query("DELETE FROM runtime_admission_waiters WHERE waiter_id = ?")
                            .bind(&waiter_id)
                            .execute(&mut *transaction)
                            .await
                            .map_err(|error| format!("Remove admitted runtime waiter: {error}"))?;
                    }
                }
                transaction
                    .commit()
                    .await
                    .map_err(|error| format!("Commit shared runtime admission slot: {error}"))?;
                acquired
                }
                #[cfg(not(test))]
                {
                    return Err("Runtime admission requires the SQLite Writer queue".into());
                }
            };

            if acquired {
                let (stop, mut stop_rx) = watch::channel(false);
                let (lost, lost_rx) = watch::channel(false);
                let renew_pool = pool.clone();
                let renew_writer = writer.clone();
                let renew_lease_id = lease_id.clone();
                let lost_signal = lost.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_secs(RUNTIME_ADMISSION_RENEW_INTERVAL_SECS)) => {
                                let expires_at = match unix_time_seconds() {
                                    Ok(now) => now.saturating_add(RUNTIME_ADMISSION_LEASE_TTL_SECS),
                                    Err(_) => {
                                        let _ = lost_signal.send(true);
                                        break;
                                    }
                                };
                                // Renewal is fenced by the current expiry. An owner that
                                // wakes after expiry must not resurrect a slot that another
                                // Backend may already have reclaimed.
                                let now = expires_at - RUNTIME_ADMISSION_LEASE_TTL_SECS;
                                match renew_distributed_admission_lease(
                                    &renew_pool,
                                    renew_writer.as_ref(),
                                    &renew_lease_id,
                                    now,
                                    expires_at,
                                ).await {
                                    Ok(true) => {}
                                    Ok(false) | Err(_) => {
                                        let _ = lost_signal.send(true);
                                        break;
                                    },
                                }
                            }
                            changed = stop_rx.changed() => {
                                if changed.is_err() || *stop_rx.borrow() { break; }
                            }
                        }
                    }
                });
                return Ok(DistributedAdmissionLease {
                    pool: pool.clone(),
                    writer: writer.clone(),
                    lease_id,
                    stop,
                    lost: lost_rx,
                });
            }

            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "Shared runtime admission queue is full; no cross-process slot became available within {} seconds",
                    timeout.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(RUNTIME_ADMISSION_POLL_INTERVAL_MS)).await;
        }
    }.await;

    match acquisition {
        Ok(lease) => Ok(lease),
        Err(error) => {
            if let Some(writer) = writer.as_ref() {
                writer
                    .execute(
                        "runtime-admission-cleanup-waiter",
                        vec![crate::sqlite_writer::WriteStatement::new(
                            "DELETE FROM runtime_admission_waiters WHERE waiter_id = ?",
                            vec![crate::sqlite_writer::SqliteValue::Text(waiter_id.clone())],
                        )],
                    )
                    .await
                    .map_err(|cleanup_error| {
                        format!(
                            "{error}; failed to remove runtime admission waiter: {cleanup_error}"
                        )
                    })?;
            } else {
                #[cfg(test)]
                {
                    sqlx::query("DELETE FROM runtime_admission_waiters WHERE waiter_id = ?")
                        .bind(&waiter_id).execute(pool).await.map_err(|cleanup_error| {
                            format!("{error}; failed to remove runtime admission waiter: {cleanup_error}")
                        })?;
                }
                #[cfg(not(test))]
                {
                    return Err(format!("{error}; runtime admission waiter cleanup requires the SQLite Writer queue"));
                }
            }
            Err(error)
        }
    }
}

impl RuntimeManager {
    #[cfg(test)]
    pub fn new(
        client: Client,
        base_url: String,
        text_model_id: String,
        vision_model_id: String,
    ) -> Self {
        Self::new_inner(client, base_url, text_model_id, vision_model_id, None, None)
    }

    pub fn new_with_admission_store(
        client: Client,
        base_url: String,
        text_model_id: String,
        vision_model_id: String,
        admission_store: SqlitePool,
        admission_writer: crate::sqlite_writer::SqliteWriteQueue,
    ) -> Self {
        Self::new_inner(
            client,
            base_url,
            text_model_id,
            vision_model_id,
            Some(admission_store),
            Some(admission_writer),
        )
    }

    /// Configure PostgreSQL as the authoritative cross-process Runtime admission
    /// store. SQLite remains available for legacy/test construction only.
    pub fn new_with_postgres_admission_store(
        client: Client,
        base_url: String,
        text_model_id: String,
        vision_model_id: String,
        admission_store: SqlitePool,
        admission_writer: crate::sqlite_writer::SqliteWriteQueue,
        postgres_admission_store: PgPool,
    ) -> Self {
        let mut manager = Self::new_with_admission_store(
            client,
            base_url,
            text_model_id,
            vision_model_id,
            admission_store,
            admission_writer,
        );
        manager.postgres_admission_store = Some(postgres_admission_store);
        manager
    }

    /// Production constructor: PostgreSQL is the only shared admission authority.
    /// No SQLite pool or writer is created or retained by the Runtime manager.
    pub fn new_with_required_postgres_admission_store(
        client: Client,
        base_url: String,
        text_model_id: String,
        vision_model_id: String,
        postgres_admission_store: PgPool,
    ) -> Self {
        let mut manager =
            Self::new_inner(client, base_url, text_model_id, vision_model_id, None, None);
        manager.postgres_admission_store = Some(postgres_admission_store);
        manager
    }

    pub fn new_with_optional_postgres_admission_store(
        client: Client,
        base_url: String,
        text_model_id: String,
        vision_model_id: String,
        admission_store: SqlitePool,
        admission_writer: crate::sqlite_writer::SqliteWriteQueue,
        postgres_admission_store: Option<PgPool>,
    ) -> Self {
        let mut manager = Self::new_with_admission_store(
            client,
            base_url,
            text_model_id,
            vision_model_id,
            admission_store,
            admission_writer,
        );
        manager.postgres_admission_store = postgres_admission_store;
        manager
    }

    fn new_inner(
        client: Client,
        base_url: String,
        text_model_id: String,
        vision_model_id: String,
        admission_store: Option<SqlitePool>,
        admission_writer: Option<crate::sqlite_writer::SqliteWriteQueue>,
    ) -> Self {
        let base_url = base_url.trim_end_matches('/').to_string();
        let text_model_id = text_model_id.trim().to_string();
        let configured_vision_model_id = vision_model_id.trim().to_string();
        let vision_model_id = if configured_vision_model_id.is_empty() {
            text_model_id.clone()
        } else {
            configured_vision_model_id
        };
        let admission_key = std::env::var("CRAI_RUNTIME_ADMISSION_KEY")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| base_url.clone());
        Self {
            client,
            base_url,
            admission_key,
            text_model_id,
            vision_model_id,
            failover_url: std::env::var("CRAI_RUNTIME_FAILOVER_URL")
                .ok()
                .map(|value| value.trim_end_matches('/').to_string())
                .filter(|value| !value.is_empty()),
            failover_text_model_id: std::env::var("CRAI_RUNTIME_FAILOVER_TEXT_MODEL_ID")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            gate: Arc::new(RwLock::new(())),
            request_slots: {
                let max_in_flight = runtime_max_in_flight_from(
                    std::env::var("CRAI_RUNTIME_MAX_IN_FLIGHT").ok().as_deref(),
                );
                Arc::new(Semaphore::new(max_in_flight))
            },
            max_in_flight: runtime_max_in_flight_from(
                std::env::var("CRAI_RUNTIME_MAX_IN_FLIGHT").ok().as_deref(),
            ),
            adaptive_max_in_flight: AtomicUsize::new(runtime_max_in_flight_from(
                std::env::var("CRAI_RUNTIME_MAX_IN_FLIGHT").ok().as_deref(),
            )),
            resource_pressure_severity: AtomicUsize::new(0),
            resource_pressure_changed_unix: AtomicU64::new(0),
            resource_pressure_expires_unix: AtomicU64::new(0),
            active_admissions: Arc::new(AtomicUsize::new(0)),
            queued_requests: Arc::new(AtomicUsize::new(0)),
            last_lease_duration_ms: Arc::new(AtomicU64::new(0)),
            last_queue_wait_ms: AtomicU64::new(0),
            request_queue_timeout: runtime_queue_timeout_from(
                std::env::var("CRAI_RUNTIME_QUEUE_TIMEOUT_SECS")
                    .ok()
                    .as_deref(),
            ),
            admission_store,
            postgres_admission_store: None,
            admission_writer,
            admission_schema: OnceCell::new(),
            active_profile: RwLock::new(RuntimeProfile::General),
            failover_active: AtomicBool::new(false),
            last_primary_probe: Mutex::new(
                Instant::now()
                    .checked_sub(PRIMARY_RECOVERY_PROBE_INTERVAL)
                    .unwrap_or_else(Instant::now),
            ),
            model_status_cache: Mutex::new(ModelStatusCache::new(MODEL_STATUS_CACHE_CAPACITY)),
            model_status_inflight: Mutex::new(HashMap::new()),
            model_status_cache_epoch: AtomicU64::new(0),
            operation_timeout: Duration::from_secs(180),
        }
    }

    fn effective_in_flight_limit(&self) -> usize {
        let now = unix_time_seconds().unwrap_or(0).max(0) as u64;
        let expires = self.resource_pressure_expires_unix.load(Ordering::Acquire);
        if expires > now {
            self.adaptive_max_in_flight
                .load(Ordering::Acquire)
                .clamp(1, self.max_in_flight)
        } else {
            self.max_in_flight
        }
    }

    /// Apply a short-lived resource-pressure limit. Existing requests are never
    /// terminated; the lower limit only gates new admissions.
    pub fn set_resource_pressure(&self, severity: &str) {
        let (severity_rank, limit) = match severity {
            "critical" => (2, 1),
            "warning" => (1, self.max_in_flight.div_ceil(2).max(1)),
            "normal" => (0, self.max_in_flight),
            // Partial telemetry must not clear a known pressure state, nor
            // extend it forever. The previous decision expires on its own.
            _ => return,
        };
        let now = unix_time_seconds().unwrap_or(0).max(0) as u64;
        let expires = self.resource_pressure_expires_unix.load(Ordering::Acquire);
        let current_rank = if expires > now {
            self.resource_pressure_severity.load(Ordering::Acquire)
        } else {
            0
        };
        let changed_at = self.resource_pressure_changed_unix.load(Ordering::Acquire);
        let deescalating = severity_rank < current_rank;
        if deescalating
            && now.saturating_sub(changed_at) < RESOURCE_PRESSURE_DEESCALATION_COOLDOWN_SECS
        {
            return;
        }
        if severity_rank != current_rank {
            self.resource_pressure_severity
                .store(severity_rank, Ordering::Release);
            self.resource_pressure_changed_unix
                .store(now, Ordering::Release);
        }
        // Re-apply the effective cap even after the previous TTL expired. The
        // severity rank may already be normal while the cached adaptive value
        // still contains the expired warning/critical limit.
        self.adaptive_max_in_flight.store(limit, Ordering::Release);
        self.resource_pressure_expires_unix
            .store(now.saturating_add(120), Ordering::Release);
    }

    async fn acquire_resource_admission(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<RuntimeResourceAdmission, String> {
        loop {
            let limit = self.effective_in_flight_limit();
            let active = self.active_admissions.load(Ordering::Acquire);
            if active < limit
                && self
                    .active_admissions
                    .compare_exchange(active, active + 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                if self.active_admissions.load(Ordering::Acquire)
                    <= self.effective_in_flight_limit()
                {
                    return Ok(RuntimeResourceAdmission {
                        active: self.active_admissions.clone(),
                        last_latency_ms: self.last_lease_duration_ms.clone(),
                        started_at: Instant::now(),
                    });
                }
                self.active_admissions.fetch_sub(1, Ordering::AcqRel);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "Runtime resource admission timed out after {} seconds",
                    self.request_queue_timeout.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Throttle primary health probes while failover is active. A failed primary
    /// must not add a network timeout to every user request, but recovery remains
    /// discoverable at a bounded interval.
    fn should_probe_primary(&self) -> bool {
        let now = Instant::now();
        let Ok(mut last_probe) = self.last_primary_probe.lock() else {
            // A poisoned bookkeeping mutex must not permanently disable recovery.
            return true;
        };
        if now.duration_since(*last_probe) < PRIMARY_RECOVERY_PROBE_INTERVAL {
            return false;
        }
        *last_probe = now;
        true
    }

    fn mark_primary_probe(&self) {
        if let Ok(mut last_probe) = self.last_primary_probe.lock() {
            *last_probe = Instant::now();
        }
    }

    fn model_id(&self, profile: RuntimeProfile) -> Option<&str> {
        let value = match profile {
            RuntimeProfile::General => &self.text_model_id,
            RuntimeProfile::Asset => &self.vision_model_id,
        };
        if value.is_empty() {
            None
        } else {
            Some(value.as_str())
        }
    }

    pub fn with_model(&self, mut payload: Value, lease: &RuntimeLease) -> Value {
        if let Some(model_id) = lease.model_id() {
            payload["model"] = json!(model_id);
        }
        payload
    }

    pub fn model_id_for_profile(&self, profile: RuntimeProfile) -> Option<&str> {
        self.model_id(profile)
    }

    pub async fn active_profile(&self) -> RuntimeProfile {
        *self.active_profile.read().await
    }

    fn model_weights_mib_for_profile(&self, profile: RuntimeProfile) -> Option<u64> {
        let key = match profile {
            RuntimeProfile::General => "CRAI_TEXT_MODEL_WEIGHTS_MIB",
            RuntimeProfile::Asset
                if self.model_id(RuntimeProfile::Asset)
                    == self.model_id(RuntimeProfile::General) =>
            {
                "CRAI_TEXT_MODEL_WEIGHTS_MIB"
            }
            RuntimeProfile::Asset => "CRAI_VISION_MODEL_WEIGHTS_MIB",
        };
        std::env::var(key)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
    }

    fn moe_cache_mib_for_profile(&self, profile: RuntimeProfile) -> u64 {
        let key = match profile {
            RuntimeProfile::General => "CRAI_TEXT_MOE_CACHE_MIB",
            RuntimeProfile::Asset
                if self.model_id(RuntimeProfile::Asset)
                    == self.model_id(RuntimeProfile::General) =>
            {
                "CRAI_TEXT_MOE_CACHE_MIB"
            }
            RuntimeProfile::Asset => "CRAI_VISION_MOE_CACHE_MIB",
        };
        std::env::var(key)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0)
    }

    pub fn status_json(&self, profile: RuntimeProfile, live_free_vram_mib: Option<u64>) -> Value {
        let model_weights_mib = self.model_weights_mib_for_profile(profile);
        let resource_budget =
            runtime_budget::RuntimeBudget::from_environment_with_live_vram_and_weights(
                live_free_vram_mib,
                model_weights_mib,
                Some(self.moe_cache_mib_for_profile(profile)),
            );
        let tiered_memory_plan = tiered_memory::TieredMemoryPlan::calculate(
            tiered_memory::TieredMemoryConfig::from_environment(
                live_free_vram_mib,
                resource_budget.kv_cache_mib(),
                resource_budget.compute_buffer_mib(),
                resource_budget.moe_cache_mib(),
                model_weights_mib,
            ),
        );
        json!({
            "resource_budget": resource_budget.as_json(),
            "tiered_memory_plan": tiered_memory_plan.as_json(),
            "active_profile": profile.as_str(),
            "router_url": self.base_url,
            "failover_configured": self.failover_url.is_some() && self.failover_text_model_id.is_some(),
            "failover_active": self.failover_active.load(Ordering::Acquire),
            "failover_router_url": self.failover_url,
            "failover_text_model_id": self.failover_text_model_id,
            "failover_text_model_configured": self.failover_text_model_id.is_some(),
            "text_model_configured": !self.text_model_id.is_empty(),
            "vision_model_configured": !self.vision_model_id.is_empty(),
            "text_model_id": if self.text_model_id.is_empty() { Value::Null } else { json!(self.text_model_id) },
            "vision_model_id": if self.vision_model_id.is_empty() { Value::Null } else { json!(self.vision_model_id) },
            "switching_supported": !self.text_model_id.is_empty() && !self.vision_model_id.is_empty(),
            "request_admission": {
                "max_in_flight": self.max_in_flight,
                "adaptive_max_in_flight": self.effective_in_flight_limit(),
                "available_slots": self.request_slots.available_permits(),
                "active_requests": self.active_admissions.load(Ordering::Acquire),
                "queued_requests": self.queued_requests.load(Ordering::Acquire),
                "last_runtime_lease_duration_ms": self.last_lease_duration_ms.load(Ordering::Acquire),
                "last_queue_wait_ms": self.last_queue_wait_ms.load(Ordering::Acquire),
                "queue_timeout_seconds": self.request_queue_timeout.as_secs(),
                "policy": if self.postgres_admission_store.is_some() { "local_semaphore_plus_shared_postgres_priority_aging_lease" } else { "unavailable_postgresql_admission_required" },
                "scope": if self.postgres_admission_store.is_some() { "shared_postgres_across_backend_processes" } else { "unavailable" }
            }
        })
    }

    #[cfg(test)]
    pub async fn lease(
        self: &Arc<Self>,
        requested: RuntimeProfile,
    ) -> Result<RuntimeLease, String> {
        self.lease_with_priority(requested, RuntimeAdmissionPriority::Normal)
            .await
    }

    pub async fn lease_for_request(
        self: &Arc<Self>,
        requested: RuntimeProfile,
        request_class: RuntimeRequestClass,
    ) -> Result<RuntimeLease, String> {
        self.lease_with_priority(requested, request_class.priority())
            .await
    }

    pub async fn lease_with_priority(
        self: &Arc<Self>,
        requested: RuntimeProfile,
        priority: RuntimeAdmissionPriority,
    ) -> Result<RuntimeLease, String> {
        // Enqueue before the local semaphore so same-process requests are visible
        // to the shared priority scheduler instead of being hidden behind FIFO.
        let queue_deadline = tokio::time::Instant::now() + self.request_queue_timeout;
        let queue_started = Instant::now();
        self.queued_requests.fetch_add(1, Ordering::AcqRel);
        let queue_waiter = RuntimeQueueWaiter(self.queued_requests.clone());
        let postgres_distributed_admission =
            if let Some(pool) = self.postgres_admission_store.as_ref() {
                let local_limit = self.effective_in_flight_limit();
                Some(
                    acquire_postgres_distributed_admission(
                        pool,
                        &self.admission_key,
                        local_limit,
                        queue_deadline.saturating_duration_since(tokio::time::Instant::now()),
                        priority,
                    )
                    .await?,
                )
            } else {
                None
            };
        let distributed_admission: Option<DistributedAdmissionLease> = {
            #[cfg(test)]
            {
                if postgres_distributed_admission.is_none() {
                    if let Some(pool) = self.admission_store.as_ref() {
                        let writer = self.admission_writer.as_ref().ok_or_else(|| {
                            "Shared runtime admission requires the Agent DB SQLite writer"
                                .to_string()
                        })?;
                        let local_limit = self.effective_in_flight_limit();
                        let shared_limit =
                            shared_resource_admission_limit(pool, self.max_in_flight).await;
                        Some(
                            acquire_distributed_admission_inner(
                                pool,
                                &self.admission_key,
                                local_limit.min(shared_limit),
                                queue_deadline
                                    .saturating_duration_since(tokio::time::Instant::now()),
                                priority,
                                &self.admission_schema,
                                Some(writer.clone()),
                            )
                            .await?,
                        )
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            #[cfg(not(test))]
            {
                if postgres_distributed_admission.is_none() {
                    return Err("PostgreSQL Runtime admission store is unavailable; SQLite fallback is disabled".to_owned());
                }
                None
            }
        };
        let resource_admission = self.acquire_resource_admission(queue_deadline).await?;
        let request_slot =
            tokio::time::timeout_at(queue_deadline, self.request_slots.clone().acquire_owned())
                .await
                .map_err(|_| {
                    format!(
                        "Runtime request queue is full; admission timed out after {} seconds",
                        self.request_queue_timeout.as_secs()
                    )
                })?
                .map_err(|_| "Runtime request admission is unavailable".to_string())?;
        let admission_wait_ms = queue_started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.last_queue_wait_ms
            .store(admission_wait_ms, Ordering::Release);
        if admission_wait_ms >= 50 {
            eprintln!(
                "CRAI runtime admission: profile={}, priority={:?}, queue_wait_ms={}, active_requests={}, queued_requests={}, max_in_flight={}, shared_admission={}",
                requested.as_str(),
                priority,
                admission_wait_ms,
                self.active_admissions.load(Ordering::Acquire),
                self.queued_requests.load(Ordering::Acquire).saturating_sub(1),
                self.effective_in_flight_limit(),
                self.postgres_admission_store.is_some()
            );
        }
        drop(queue_waiter);
        let mut request_slot = Some(request_slot);

        loop {
            let guard = self.gate.clone().read_owned().await;
            let active = *self.active_profile.read().await;
            let model_id = self.model_id(requested).map(str::to_string);

            if model_id.is_none() {
                if active == requested {
                    if distributed_admission
                        .as_ref()
                        .is_some_and(|lease| *lease.lost.borrow())
                        || postgres_distributed_admission
                            .as_ref()
                            .is_some_and(|lease| *lease.lost.borrow())
                    {
                        return Err("Runtime admission lease was lost before dispatch".into());
                    }
                    return Ok(RuntimeLease {
                        _guard: guard,
                        _request_slot: request_slot
                            .take()
                            .expect("runtime request slot must be present"),
                        _distributed_admission: distributed_admission,
                        _postgres_distributed_admission: postgres_distributed_admission,
                        _resource_admission: resource_admission,
                        model_id: None,
                        base_url: self.base_url.clone(),
                        failover_transition: None,
                        queue_wait_ms: admission_wait_ms,
                    });
                }
                drop(guard);
                return Err(format!(
                    "No model ID is configured for the '{}' runtime profile",
                    requested.as_str()
                ));
            }

            let model_id = model_id.expect("checked above");
            let failover_active = self.failover_active.load(Ordering::Acquire);
            let probe_primary = requested != RuntimeProfile::General
                || !failover_active
                || self.should_probe_primary();
            let model_loaded = if probe_primary {
                // A recovery probe must bypass the short-lived status cache. The
                // primary may have recovered since the last failed health check.
                if requested == RuntimeProfile::General && failover_active {
                    self.invalidate_model_status_at(&self.base_url, &model_id);
                }
                self.model_is_loaded(&model_id).await.unwrap_or(false)
            } else {
                false
            };
            if active == requested && model_loaded {
                if distributed_admission
                    .as_ref()
                    .is_some_and(|lease| *lease.lost.borrow())
                    || postgres_distributed_admission
                        .as_ref()
                        .is_some_and(|lease| *lease.lost.borrow())
                {
                    return Err("Runtime admission lease was lost before dispatch".into());
                }
                let recovered = requested == RuntimeProfile::General
                    && self.failover_active.swap(false, Ordering::AcqRel);
                return Ok(RuntimeLease {
                    _guard: guard,
                    _request_slot: request_slot
                        .take()
                        .expect("runtime request slot must be present"),
                    _distributed_admission: distributed_admission,
                    _postgres_distributed_admission: postgres_distributed_admission,
                    _resource_admission: resource_admission,
                    model_id: Some(model_id),
                    base_url: self.base_url.clone(),
                    failover_transition: if recovered { Some("recovered") } else { None },
                    queue_wait_ms: admission_wait_ms,
                });
            }

            drop(guard);
            if requested == RuntimeProfile::General {
                if let (Some(failover_url), Some(failover_model)) = (
                    self.failover_url.as_deref(),
                    self.failover_text_model_id.as_deref(),
                ) {
                    // The healthy failover path is read-only. Do not serialize every
                    // request behind an exclusive router-management lock merely to
                    // confirm that the fallback model remains loaded.
                    if self.failover_active.load(Ordering::Acquire)
                        && self
                            .model_is_loaded_at(failover_url, failover_model)
                            .await
                            .unwrap_or(false)
                    {
                        let fallback_guard = self.gate.clone().read_owned().await;
                        if self.failover_active.load(Ordering::Acquire) {
                            if distributed_admission
                                .as_ref()
                                .is_some_and(|lease| *lease.lost.borrow())
                            {
                                return Err(
                                    "Runtime admission lease was lost before dispatch".into()
                                );
                            }
                            return Ok(RuntimeLease {
                                _guard: fallback_guard,
                                _request_slot: request_slot
                                    .take()
                                    .expect("runtime request slot must be present"),
                                _distributed_admission: distributed_admission,
                                _postgres_distributed_admission: postgres_distributed_admission,
                                _resource_admission: resource_admission,
                                model_id: Some(failover_model.to_string()),
                                base_url: failover_url.to_string(),
                                failover_transition: None,
                                queue_wait_ms: admission_wait_ms,
                            });
                        }
                        drop(fallback_guard);
                    }

                    // Only take the exclusive gate when the fallback needs recovery
                    // or when failover is being activated for the first time.
                    let failover_write_guard = self.gate.clone().write_owned().await;
                    // A concurrent request may have recovered the primary while this
                    // request was checking the fallback. Re-evaluate the routing state
                    // after obtaining the exclusive gate instead of resurrecting stale
                    // failover state.
                    if failover_active && !self.failover_active.load(Ordering::Acquire) {
                        drop(failover_write_guard);
                        continue;
                    }
                    let failover_ready =
                        match self.model_is_loaded_at(failover_url, failover_model).await {
                            Ok(true) => true,
                            Ok(false) => self
                                .load_model_at(failover_url, failover_model)
                                .await
                                .is_ok(),
                            Err(_) => self
                                .load_model_at(failover_url, failover_model)
                                .await
                                .is_ok(),
                        };

                    // The primary may recover while the fallback is being checked
                    // or loaded. Re-probe it while holding the exclusive gate, then
                    // publish the failover state before releasing that gate. This
                    // prevents a waiting lease from recovering the primary between
                    // the final check and a stale failover_active store.
                    // The primary can recover while the fallback router is being
                    // checked or loaded. Bypass any earlier negative cache entry before
                    // making the final routing decision under the exclusive gate.
                    self.invalidate_model_status_at(&self.base_url, &model_id);
                    if self.model_is_loaded(&model_id).await.unwrap_or(false) {
                        self.failover_active.store(false, Ordering::Release);
                        self.mark_primary_probe();
                        drop(failover_write_guard);
                        continue;
                    }

                    if failover_ready {
                        let activated = !self.failover_active.swap(true, Ordering::AcqRel);
                        if activated {
                            // The failed primary probe that led here starts the
                            // recovery cooldown; the very next request must not
                            // repeat the same slow failure path.
                            self.mark_primary_probe();
                        }
                        drop(failover_write_guard);
                        let fallback_guard = self.gate.clone().read_owned().await;
                        if distributed_admission
                            .as_ref()
                            .is_some_and(|lease| *lease.lost.borrow())
                        {
                            return Err("Runtime admission lease was lost before dispatch".into());
                        }
                        return Ok(RuntimeLease {
                            _guard: fallback_guard,
                            _request_slot: request_slot
                                .take()
                                .expect("runtime request slot must be present"),
                            _distributed_admission: distributed_admission,
                            _postgres_distributed_admission: postgres_distributed_admission,
                            _resource_admission: resource_admission,
                            model_id: Some(failover_model.to_string()),
                            base_url: failover_url.to_string(),
                            failover_transition: if activated { Some("activated") } else { None },
                            queue_wait_ms: admission_wait_ms,
                        });
                    }
                    drop(failover_write_guard);
                }
            }
            self.switch_to(requested).await?;
        }
    }

    pub async fn switch_to(&self, requested: RuntimeProfile) -> Result<Value, String> {
        let _exclusive = self.gate.clone().write_owned().await;
        let previous = *self.active_profile.read().await;
        let target_model = self
            .model_id(requested)
            .ok_or_else(|| {
                format!(
                    "No model ID is configured for the '{}' runtime profile",
                    requested.as_str()
                )
            })?
            .to_string();
        let previous_model = self.model_id(previous).map(str::to_string);

        let same_model_loaded = previous_model.as_deref() == Some(target_model.as_str())
            && self.model_is_loaded(&target_model).await.unwrap_or(false);
        if same_model_loaded {
            *self.active_profile.write().await = requested;
            self.failover_active.store(false, Ordering::Release);
            return Ok(json!({
                "active_profile": requested.as_str(),
                "model_id": target_model,
                "previous_profile": previous.as_str(),
                "changed": previous != requested,
                "model_reused": true,
                "status": "ready"
            }));
        }

        if let Some(old_model) = previous_model.as_deref() {
            let old_model_loaded = self.model_is_loaded(old_model).await.unwrap_or(false);
            if old_model != target_model && old_model_loaded {
                self.unload_model(old_model).await?;
            }
        }

        if let Err(load_error) = self.load_model(&target_model).await {
            let rollback = if let Some(old_model) = previous_model.as_deref() {
                if old_model != target_model {
                    self.load_model(old_model).await
                } else {
                    Ok(())
                }
            } else {
                Ok(())
            };

            let rollback_status = if rollback.is_ok() {
                "restored"
            } else {
                "failed"
            };
            return Err(format!(
                "Failed to load '{}' model: {}. Previous profile '{}' rollback: {}",
                target_model,
                load_error,
                previous.as_str(),
                rollback_status
            ));
        }

        *self.active_profile.write().await = requested;
        self.failover_active.store(false, Ordering::Release);
        Ok(json!({
            "active_profile": requested.as_str(),
            "model_id": target_model,
            "previous_profile": previous.as_str(),
            "changed": previous != requested,
            "status": "ready"
        }))
    }

    async fn model_status_at(&self, base_url: &str, model_id: &str) -> Result<String, String> {
        let cache_key = (base_url.to_string(), model_id.to_string());
        let cache_epoch = self.model_status_cache_epoch.load(Ordering::Acquire);
        if let Ok(mut cache) = self.model_status_cache.lock() {
            if let Some(status) = cache.get(&cache_key, Instant::now()) {
                return Ok(status);
            }
        }

        // Concurrent callers for the same router/model share one /models
        // request. Failed lookups are shared only among current waiters.
        let shared = self
            .model_status_inflight
            .lock()
            .ok()
            .map(|mut inflight| {
                inflight
                    .entry(cache_key.clone())
                    .or_insert_with(|| Arc::new(OnceCell::new()))
                    .clone()
            })
            .unwrap_or_else(|| Arc::new(OnceCell::new()));

        let result = shared
            .get_or_init(|| async { self.fetch_model_status_at(base_url, model_id).await })
            .await
            .clone();

        if let Ok(status) = &result {
            if self.model_status_cache_epoch.load(Ordering::Acquire) == cache_epoch {
                if let Ok(mut cache) = self.model_status_cache.lock() {
                    cache.insert(cache_key.clone(), status.clone(), Instant::now());
                }
            }
        }
        if let Ok(mut inflight) = self.model_status_inflight.lock() {
            if inflight
                .get(&cache_key)
                .is_some_and(|current| Arc::ptr_eq(current, &shared))
            {
                inflight.remove(&cache_key);
            }
        }
        result
    }

    async fn resolve_model_id_at(&self, base_url: &str, requested: &str) -> Result<String, String> {
        let response = self
            .client
            .get(format!("{base_url}/models"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| format!("llama.cpp router /models request failed while resolving '{requested}': {error}"))?;
        if !response.status().is_success() {
            return Err(format!(
                "llama.cpp router /models returned HTTP {} while resolving model '{}'",
                response.status(),
                requested
            ));
        }
        let body = response.json::<Value>().await.map_err(|error| {
            format!("Invalid llama.cpp /models response while resolving '{requested}': {error}")
        })?;
        let models = body
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| "llama.cpp /models response has no data array".to_string())?;
        let normalize = |value: &str| {
            value
                .trim()
                .trim_matches('"')
                .replace('\\', "/")
                .trim_end_matches('/')
                .to_ascii_lowercase()
        };
        let wanted = normalize(requested);
        let exact_id = models.iter().find(|item| {
            item.get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| normalize(id) == wanted)
        });
        let exact_path = models.iter().find(|item| {
            item.get("path")
                .and_then(Value::as_str)
                .is_some_and(|path| normalize(path) == wanted)
        });
        let exact_name = models.iter().find(|item| {
            item.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| normalize(name) == wanted)
        });
        // Some llama.cpp Router versions expose only a directory-based model ID
        // (for example "Qwen4-35B-A3B") and omit the absolute GGUF path. In that
        // case resolve the configured first-shard path by its parent directory.
        let requested_file = wanted.rsplit('/').next().unwrap_or(wanted.as_str());
        let requested_directory = wanted
            .rsplit_once('/')
            .map(|(parent, _)| parent.rsplit('/').next().unwrap_or(parent))
            .unwrap_or("");
        let directory_id = models.iter().find(|item| {
            item.get("id").and_then(Value::as_str).is_some_and(|id| {
                !requested_directory.is_empty() && normalize(id) == requested_directory
            })
        });
        let file_name = models.iter().find(|item| {
            item.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| normalize(name) == requested_file)
        });
        // Static llama-server reports the loaded GGUF path as the model ID.
        // CRAI profiles commonly use the model directory name as a stable
        // friendly ID, so accept that exact parent-directory alias as well.
        let directory_alias = models.iter().find(|item| {
            ["id", "path", "name"].iter().any(|field| {
                item.get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| {
                        let normalized = normalize(value);
                        normalized
                            .rsplit_once('/')
                            .map(|(parent, _)| {
                                parent.rsplit('/').next().unwrap_or(parent) == wanted
                            })
                            .unwrap_or(false)
                    })
            })
        });
        let entry = exact_id
            .or(exact_path)
            .or(exact_name)
            .or(directory_id)
            .or(file_name)
            .or(directory_alias)
            .ok_or_else(|| {
                let available = models
                    .iter()
                    .filter_map(|item| item.get("id").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "Model '{}' was not discovered by llama.cpp router. Discovered model IDs: [{}]",
                    requested, available
                )
            })?;
        entry
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                format!(
                    "llama.cpp /models entry matching '{}' has no string id",
                    requested
                )
            })
    }

    async fn fetch_model_status_at(
        &self,
        base_url: &str,
        model_id: &str,
    ) -> Result<String, String> {
        let response = self
            .client
            .get(format!("{base_url}/models"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| format!("llama.cpp router /models request failed: {error}"))?;

        if !response.status().is_success() {
            return Err(format!(
                "llama.cpp router /models returned HTTP {}",
                response.status()
            ));
        }

        let body = response
            .json::<Value>()
            .await
            .map_err(|error| format!("Invalid llama.cpp /models response: {error}"))?;
        let canonical_id = self.resolve_model_id_at(base_url, model_id).await?;
        let entry = body
            .get("data")
            .and_then(Value::as_array)
            .and_then(|models| {
                models.iter().find(|item| {
                    item.get("id").and_then(Value::as_str) == Some(canonical_id.as_str())
                })
            });
        let Some(entry) = entry else {
            return Err(format!(
                "Canonical model ID '{}' resolved from '{}' was not present in the llama.cpp /models response",
                canonical_id, model_id
            ));
        };
        parse_model_status_entry(entry.get("status"), model_id)
    }

    fn invalidate_model_status_at(&self, base_url: &str, model_id: &str) {
        let cache_key = (base_url.to_string(), model_id.to_string());
        self.model_status_cache_epoch.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut cache) = self.model_status_cache.lock() {
            cache.invalidate(&cache_key);
        }
        if let Ok(mut inflight) = self.model_status_inflight.lock() {
            inflight.remove(&cache_key);
        }
    }

    async fn model_is_loaded(&self, model_id: &str) -> Result<bool, String> {
        self.model_is_loaded_at(&self.base_url, model_id).await
    }

    async fn model_is_loaded_at(&self, base_url: &str, model_id: &str) -> Result<bool, String> {
        Ok(self.model_status_at(base_url, model_id).await? == "loaded")
    }

    async fn wait_for_model_state(&self, model_id: &str, loaded: bool) -> Result<(), String> {
        self.wait_for_model_state_at(&self.base_url, model_id, loaded)
            .await
    }

    async fn wait_for_model_state_at(
        &self,
        base_url: &str,
        model_id: &str,
        loaded: bool,
    ) -> Result<(), String> {
        let deadline = tokio::time::Instant::now() + self.operation_timeout;
        loop {
            let status = self.model_status_at(base_url, model_id).await?;
            if loaded && status == "loaded" {
                return Ok(());
            }
            if !loaded && matches!(status.as_str(), "unloaded" | "sleeping") {
                return Ok(());
            }
            if status == "incomplete" {
                return Err(format!(
                    "llama.cpp model '{}' is incomplete on disk",
                    model_id
                ));
            }
            if status == "failed" {
                return Err(format!(
                    "llama.cpp reported model '{}' in failed state",
                    model_id
                ));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "Timed out waiting for model '{}' to become {} (last state: {})",
                    model_id,
                    if loaded { "loaded" } else { "unloaded" },
                    status
                ));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    async fn load_model(&self, model_id: &str) -> Result<(), String> {
        self.load_model_at(&self.base_url, model_id).await
    }

    async fn load_model_at(&self, base_url: &str, model_id: &str) -> Result<(), String> {
        // A failed/partial load request can still change router state; invalidate
        // before the side effect so no cached status can mask that transition.
        self.invalidate_model_status_at(base_url, model_id);
        let canonical_id = self.resolve_model_id_at(base_url, model_id).await?;
        let response = self
            .client
            .post(format!("{base_url}/models/load"))
            .json(&json!({ "model": canonical_id }))
            .timeout(self.operation_timeout)
            .send()
            .await
            .map_err(|error| format!("llama.cpp model load request failed: {error}"))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!(
                "llama.cpp /models/load returned HTTP {status}: {}",
                body.chars().take(500).collect::<String>()
            ));
        }
        self.wait_for_model_state_at(base_url, model_id, true).await
    }

    async fn unload_model(&self, model_id: &str) -> Result<(), String> {
        self.invalidate_model_status_at(&self.base_url, model_id);
        let canonical_id = self.resolve_model_id_at(&self.base_url, model_id).await?;
        let response = self
            .client
            .post(format!("{}/models/unload", self.base_url))
            .json(&json!({ "model": canonical_id }))
            .timeout(self.operation_timeout)
            .send()
            .await
            .map_err(|error| format!("llama.cpp model unload request failed: {error}"))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(format!(
                "llama.cpp /models/unload returned HTTP {status}: {}",
                body.chars().take(500).collect::<String>()
            ));
        }
        self.wait_for_model_state(model_id, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::{
        parse_model_status, runtime_max_in_flight_from, runtime_queue_timeout_from, RuntimeProfile,
    };
    use serde_json::json;

    #[test]
    fn model_status_cache_enforces_lru_capacity_and_refreshes_recency() {
        let mut cache = super::ModelStatusCache::new(2);
        let now = Instant::now();
        let first = ("http://runtime.test".to_string(), "model-a".to_string());
        let second = ("http://runtime.test".to_string(), "model-b".to_string());
        let third = ("http://runtime.test".to_string(), "model-c".to_string());

        cache.insert(first.clone(), "loaded".into(), now);
        cache.insert(second.clone(), "unloaded".into(), now);
        assert_eq!(cache.get(&first, now), Some("loaded".into()));
        cache.insert(third.clone(), "loaded".into(), now);

        assert_eq!(cache.get(&first, now), Some("loaded".into()));
        assert_eq!(cache.get(&third, now), Some("loaded".into()));
        assert_eq!(cache.get(&second, now), None);
        assert_eq!(cache.entries.len(), 2);
    }

    #[test]
    fn model_status_cache_expires_entries_by_ttl() {
        let mut cache = super::ModelStatusCache::new(4);
        let now = Instant::now();
        let key = ("http://runtime.test".to_string(), "model-a".to_string());
        cache.insert(key.clone(), "loaded".into(), now);

        assert_eq!(cache.get(&key, now + super::MODEL_STATUS_CACHE_TTL), None);
        assert!(cache.entries.is_empty());
    }

    #[tokio::test]
    async fn sqlite_admission_slots_are_shared_between_backend_instances() {
        use super::acquire_distributed_admission;
        use sqlx::sqlite::SqlitePoolOptions;
        use tokio::sync::OnceCell;

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let first_schema = OnceCell::new();
        let second_schema = OnceCell::new();
        let mut first = acquire_distributed_admission(
            &pool,
            "http://runtime.test|",
            1,
            Duration::from_secs(2),
            &first_schema,
        )
        .await
        .unwrap();

        let capacity_mismatch = acquire_distributed_admission(
            &pool,
            "http://runtime.test|",
            2,
            Duration::from_secs(1),
            &second_schema,
        )
        .await;
        assert!(matches!(
            capacity_mismatch,
            Err(error) if error.contains("capacity mismatch")
        ));
        let stale_waiters: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime_admission_waiters WHERE endpoint_key = ?",
        )
        .bind("http://runtime.test|")
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            stale_waiters, 0,
            "a rejected capacity-mismatch request must not remain at the queue head"
        );

        let second_pool = pool.clone();
        let mut second = tokio::spawn(async move {
            acquire_distributed_admission(
                &second_pool,
                "http://runtime.test|",
                1,
                Duration::from_secs(5),
                &second_schema,
            )
            .await
        });
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut second)
                .await
                .is_err(),
            "a second Backend instance must not exceed the shared endpoint capacity"
        );

        first.release().await.unwrap();
        let second_lease = tokio::time::timeout(Duration::from_secs(5), second)
            .await
            .expect("the second Backend should acquire the explicitly released shared slot")
            .expect("the second admission task should not panic")
            .unwrap();
        drop(second_lease);

        let now = super::unix_time_seconds().unwrap();
        sqlx::query(
            "INSERT INTO runtime_admission_leases (endpoint_key,slot_index,lease_id,expires_at_unix,created_at_unix) VALUES(?,?,?,?,?)",
        )
        .bind("stale-endpoint")
        .bind(0i64)
        .bind("crashed-backend-lease")
        .bind(now - 1)
        .bind(now - 301)
        .execute(&pool)
        .await
        .unwrap();
        let recovered = acquire_distributed_admission(
            &pool,
            "stale-endpoint",
            1,
            Duration::from_secs(1),
            &first_schema,
        )
        .await
        .expect("expired lease from a crashed Backend must be reclaimed");
        drop(recovered);
        pool.close().await;
    }

    #[tokio::test]
    async fn shared_runtime_admission_waiters_are_served_in_fifo_order() {
        use super::acquire_distributed_admission;
        use sqlx::sqlite::SqlitePoolOptions;
        use tokio::sync::OnceCell;

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let first_schema = OnceCell::new();
        let first = acquire_distributed_admission(
            &pool,
            "fifo-runtime",
            1,
            Duration::from_secs(5),
            &first_schema,
        )
        .await
        .unwrap();

        async fn wait_for_waiters(pool: &sqlx::SqlitePool, expected: i64) {
            for _ in 0..200 {
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM runtime_admission_waiters WHERE endpoint_key='fifo-runtime'",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                if count == expected {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("runtime admission queue did not reach {expected} waiters");
        }

        let order = Arc::new(Mutex::new(Vec::<String>::new()));
        let second_pool = pool.clone();
        let second_order = order.clone();
        let mut second = tokio::spawn(async move {
            let schema = OnceCell::new();
            let lease = acquire_distributed_admission(
                &second_pool,
                "fifo-runtime",
                1,
                Duration::from_secs(5),
                &schema,
            )
            .await?;
            second_order.lock().unwrap().push("second".to_string());
            Ok::<_, String>(lease)
        });
        wait_for_waiters(&pool, 1).await;

        let third_pool = pool.clone();
        let third_order = order.clone();
        let mut third = tokio::spawn(async move {
            let schema = OnceCell::new();
            let lease = acquire_distributed_admission(
                &third_pool,
                "fifo-runtime",
                1,
                Duration::from_secs(5),
                &schema,
            )
            .await?;
            third_order.lock().unwrap().push("third".to_string());
            Ok::<_, String>(lease)
        });
        wait_for_waiters(&pool, 2).await;

        drop(first);
        let second_lease = tokio::time::timeout(Duration::from_secs(2), &mut second)
            .await
            .expect("the first queued waiter should acquire the released slot")
            .expect("second waiter task should not panic")
            .unwrap();
        assert_eq!(
            order
                .lock()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["second"]
        );

        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut third)
                .await
                .is_err(),
            "the third waiter must not bypass the second while its lease is held"
        );
        drop(second_lease);

        let third_lease = tokio::time::timeout(Duration::from_secs(2), third)
            .await
            .expect("the third waiter should acquire after the second releases")
            .expect("third waiter task should not panic")
            .unwrap();
        assert_eq!(
            order
                .lock()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["second", "third"]
        );
        drop(third_lease);
        pool.close().await;
    }

    #[tokio::test]
    async fn expired_or_replaced_admission_lease_cannot_be_resurrected() {
        use super::renew_distributed_admission_lease;
        use sqlx::sqlite::SqlitePoolOptions;

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE runtime_admission_leases (
                endpoint_key TEXT NOT NULL,
                slot_index INTEGER NOT NULL,
                lease_id TEXT NOT NULL UNIQUE,
                expires_at_unix INTEGER NOT NULL,
                created_at_unix INTEGER NOT NULL,
                PRIMARY KEY(endpoint_key, slot_index)
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO runtime_admission_leases
             (endpoint_key,slot_index,lease_id,expires_at_unix,created_at_unix)
             VALUES('runtime',0,'expired-owner',99,0)",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert!(
            !renew_distributed_admission_lease(&pool, None, "expired-owner", 100, 400)
                .await
                .unwrap()
        );

        sqlx::query("DELETE FROM runtime_admission_leases WHERE lease_id='expired-owner'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO runtime_admission_leases
             (endpoint_key,slot_index,lease_id,expires_at_unix,created_at_unix)
             VALUES('runtime',0,'replacement-owner',300,100)",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert!(
            !renew_distributed_admission_lease(&pool, None, "expired-owner", 101, 401)
                .await
                .unwrap()
        );
        assert!(
            renew_distributed_admission_lease(&pool, None, "replacement-owner", 101, 401)
                .await
                .unwrap()
        );
        let expiry: i64 = sqlx::query_scalar(
            "SELECT expires_at_unix FROM runtime_admission_leases WHERE lease_id='replacement-owner'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(expiry, 401);
        pool.close().await;
    }

    #[test]
    fn runtime_request_classes_map_to_expected_admission_priorities() {
        use super::{RuntimeAdmissionPriority, RuntimeRequestClass};
        assert_eq!(
            RuntimeRequestClass::InteractiveChat.priority(),
            RuntimeAdmissionPriority::Interactive
        );
        assert_eq!(
            RuntimeRequestClass::AssetAnalysis.priority(),
            RuntimeAdmissionPriority::Interactive
        );
        assert_eq!(
            RuntimeRequestClass::AgentExecution.priority(),
            RuntimeAdmissionPriority::Normal
        );
        assert_eq!(
            RuntimeRequestClass::KnowledgeProcessing.priority(),
            RuntimeAdmissionPriority::Normal
        );
        assert_eq!(
            RuntimeRequestClass::BackgroundMaintenance.priority(),
            RuntimeAdmissionPriority::Background
        );
    }

    #[test]
    fn runtime_admission_priority_aging_is_bounded_and_promotes_waiters() {
        use super::{effective_runtime_admission_priority, RuntimeAdmissionPriority};
        let now = 10_000;
        assert_eq!(
            effective_runtime_admission_priority(
                RuntimeAdmissionPriority::Background.as_i64(),
                now,
                now
            ),
            0
        );
        assert_eq!(
            effective_runtime_admission_priority(
                RuntimeAdmissionPriority::Normal.as_i64(),
                now,
                now
            ),
            1
        );
        assert_eq!(
            effective_runtime_admission_priority(
                RuntimeAdmissionPriority::Interactive.as_i64(),
                now,
                now
            ),
            2
        );
        assert_eq!(effective_runtime_admission_priority(0, now, now + 30), 1);
        assert_eq!(effective_runtime_admission_priority(0, now, now + 60), 2);
        assert_eq!(effective_runtime_admission_priority(0, now, now + 600), 2);
        assert_eq!(effective_runtime_admission_priority(2, now, now - 60), 2);
    }

    #[tokio::test]
    async fn shared_runtime_admission_priority_precedes_fifo_and_aging_prevents_starvation() {
        use super::{effective_runtime_admission_priority, RuntimeAdmissionPriority};
        use sqlx::sqlite::SqlitePoolOptions;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE runtime_admission_waiters (waiter_id TEXT PRIMARY KEY, endpoint_key TEXT NOT NULL, expires_at_unix INTEGER NOT NULL, priority INTEGER NOT NULL DEFAULT 1, enqueued_at_unix INTEGER NOT NULL DEFAULT 0)")
            .execute(&pool).await.unwrap();
        let now = super::unix_time_seconds().unwrap();
        sqlx::query("INSERT INTO runtime_admission_waiters (waiter_id,endpoint_key,expires_at_unix,priority,enqueued_at_unix) VALUES ('old-background','runtime',?,0,?)")
            .bind(now + 300).bind(now).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO runtime_admission_waiters (waiter_id,endpoint_key,expires_at_unix,priority,enqueued_at_unix) VALUES ('new-interactive','runtime',?,2,?)")
            .bind(now + 300).bind(now).execute(&pool).await.unwrap();
        async fn queue_head(pool: &sqlx::SqlitePool, at: i64) -> String {
            sqlx::query_scalar::<_, String>("SELECT waiter_id FROM runtime_admission_waiters WHERE endpoint_key = ? ORDER BY MIN(2, priority + CAST(MAX(0, ? - enqueued_at_unix) / 30 AS INTEGER)) DESC, rowid ASC LIMIT 1")
                .bind("runtime").bind(at).fetch_one(pool).await.unwrap()
        }
        assert_eq!(
            queue_head(&pool, now).await,
            "new-interactive",
            "a fresh interactive request must outrank fresh background work"
        );
        assert_eq!(
            queue_head(&pool, now + 30).await,
            "new-interactive",
            "one aging interval must not let background work jump two priority levels"
        );
        assert_eq!(
            queue_head(&pool, now + 60).await,
            "old-background",
            "background work must reach the interactive tier and win the FIFO tie"
        );
        assert_eq!(
            effective_runtime_admission_priority(0, now, now + 60),
            effective_runtime_admission_priority(2, now, now + 60)
        );
        assert_eq!(RuntimeAdmissionPriority::Normal.as_i64(), 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn independent_backend_pools_preserve_priority_order_on_shared_sqlite() {
        use super::{acquire_distributed_admission_with_priority, RuntimeAdmissionPriority};
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::path::PathBuf;
        use tokio::sync::OnceCell;

        let database_path: PathBuf = std::env::temp_dir().join(format!(
            "crai-runtime-admission-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let options = || {
            SqliteConnectOptions::new()
                .filename(&database_path)
                .create_if_missing(true)
                .busy_timeout(Duration::from_secs(5))
        };
        let backend_a = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options())
            .await
            .unwrap();
        let backend_b = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options())
            .await
            .unwrap();
        let schema_a = OnceCell::new();
        let mut initial = acquire_distributed_admission_with_priority(
            &backend_a,
            "shared-runtime",
            1,
            Duration::from_secs(5),
            RuntimeAdmissionPriority::Normal,
            &schema_a,
        )
        .await
        .unwrap();

        async fn wait_for_queue(pool: &sqlx::SqlitePool, expected: i64) {
            for _ in 0..300 {
                let count: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM runtime_admission_waiters WHERE endpoint_key='shared-runtime'",
                ).fetch_one(pool).await.unwrap();
                if count == expected {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("shared SQLite queue did not reach {expected} waiters");
        }

        let background_pool = backend_b.clone();
        let mut background = tokio::spawn(async move {
            let schema = OnceCell::new();
            acquire_distributed_admission_with_priority(
                &background_pool,
                "shared-runtime",
                1,
                Duration::from_secs(5),
                RuntimeAdmissionPriority::Background,
                &schema,
            )
            .await
        });
        wait_for_queue(&backend_a, 1).await;

        let interactive_pool = backend_a.clone();
        let mut interactive = tokio::spawn(async move {
            let schema = OnceCell::new();
            acquire_distributed_admission_with_priority(
                &interactive_pool,
                "shared-runtime",
                1,
                Duration::from_secs(5),
                RuntimeAdmissionPriority::Interactive,
                &schema,
            )
            .await
        });
        wait_for_queue(&backend_b, 2).await;

        initial.release().await.unwrap();
        let interactive_lease = tokio::time::timeout(Duration::from_secs(3), &mut interactive)
            .await
            .expect("interactive request should be admitted first")
            .expect("interactive admission task should not panic")
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(150), &mut background)
                .await
                .is_err(),
            "background request must not bypass an admitted interactive lease"
        );
        drop(interactive_lease);

        let background_lease = tokio::time::timeout(Duration::from_secs(3), background)
            .await
            .expect("background request should proceed after interactive lease release")
            .expect("background admission task should not panic")
            .unwrap();
        drop(background_lease);
        backend_a.close().await;
        backend_b.close().await;
        let _ = std::fs::remove_file(&database_path);
    }

    // Child-process fixture invoked by the parent tests below. It is ignored
    // during ordinary test runs and starts only with explicit private env vars.
    #[tokio::test]
    #[ignore = "spawned by runtime_admission_uses_real_os_processes"]
    async fn runtime_admission_process_child() {
        use super::{
            acquire_distributed_admission, acquire_distributed_admission_with_priority,
            RuntimeAdmissionPriority,
        };
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::{env, fs, path::PathBuf};
        use tokio::sync::OnceCell;

        let Some(mode) = env::var("CRAI_RUNTIME_PROCESS_TEST_MODE").ok() else {
            return;
        };
        let database_path = PathBuf::from(env::var("CRAI_RUNTIME_PROCESS_TEST_DB").unwrap());
        let acquired_path = PathBuf::from(env::var("CRAI_RUNTIME_PROCESS_TEST_ACQUIRED").unwrap());
        let endpoint = env::var("CRAI_RUNTIME_PROCESS_TEST_ENDPOINT").unwrap();
        let options = SqliteConnectOptions::new()
            .filename(&database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .unwrap();
        let schema = OnceCell::new();

        let mut lease = match mode.as_str() {
            "background" | "interactive" => {
                let priority = if mode == "interactive" {
                    RuntimeAdmissionPriority::Interactive
                } else {
                    RuntimeAdmissionPriority::Background
                };
                acquire_distributed_admission_with_priority(
                    &pool,
                    &endpoint,
                    1,
                    Duration::from_secs(20),
                    priority,
                    &schema,
                )
                .await
                .unwrap()
            }
            "hold" | "recover" => {
                acquire_distributed_admission(&pool, &endpoint, 1, Duration::from_secs(20), &schema)
                    .await
                    .unwrap()
            }
            other => panic!("unsupported process fixture mode: {other}"),
        };

        fs::write(&acquired_path, format!("pid={}", std::process::id())).unwrap();
        // "hold" intentionally remains alive until its parent kills the process.
        // Other modes release the lease synchronously before closing SQLite so
        // the next process never depends on best-effort Drop cleanup.
        if mode == "hold" {
            std::future::pending::<()>().await;
        }
        if mode != "recover" {
            let release_path =
                PathBuf::from(env::var("CRAI_RUNTIME_PROCESS_TEST_RELEASE").unwrap());
            while !release_path.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        lease
            .release()
            .await
            .expect("release child-process admission lease");
        pool.close().await;
    }

    async fn wait_for_process_file(path: &std::path::Path) {
        for _ in 0..500 {
            if path.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "timed out waiting for process fixture file: {}",
            path.display()
        );
    }

    async fn wait_for_process_waiters(pool: &sqlx::SqlitePool, endpoint: &str, expected: i64) {
        for _ in 0..500 {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM runtime_admission_waiters WHERE endpoint_key=?",
            )
            .bind(endpoint)
            .fetch_one(pool)
            .await
            .unwrap();
            if count == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {expected} process waiters on {endpoint}");
    }

    fn spawn_runtime_admission_child(
        mode: &str,
        database_path: &std::path::Path,
        endpoint: &str,
        acquired_path: &std::path::Path,
        release_path: Option<&std::path::Path>,
    ) -> std::process::Child {
        use std::process::{Command, Stdio};
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg("runtime_manager::tests::runtime_admission_process_child")
            .arg("--ignored")
            .arg("--nocapture")
            .env("CRAI_RUNTIME_PROCESS_TEST_MODE", mode)
            .env("CRAI_RUNTIME_PROCESS_TEST_DB", database_path)
            .env("CRAI_RUNTIME_PROCESS_TEST_ENDPOINT", endpoint)
            .env("CRAI_RUNTIME_PROCESS_TEST_ACQUIRED", acquired_path)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        if let Some(release) = release_path {
            command.env("CRAI_RUNTIME_PROCESS_TEST_RELEASE", release);
        }
        command.spawn().unwrap()
    }

    async fn wait_for_child_exit(child: &mut std::process::Child) {
        for _ in 0..500 {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "runtime child process failed: {status}");
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("runtime child process did not exit after release");
    }

    #[tokio::test]
    async fn runtime_admission_priority_is_enforced_across_real_os_processes() {
        use super::acquire_distributed_admission;
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::path::PathBuf;
        use tokio::sync::OnceCell;

        let database_path: PathBuf = std::env::temp_dir().join(format!(
            "crai-runtime-process-priority-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let options = SqliteConnectOptions::new()
            .filename(&database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options)
            .await
            .unwrap();
        let schema = OnceCell::new();
        let endpoint = format!("process-priority-{}", uuid::Uuid::new_v4());
        let mut initial =
            acquire_distributed_admission(&pool, &endpoint, 1, Duration::from_secs(20), &schema)
                .await
                .unwrap();

        let background_acquired = database_path.with_extension("background.acquired");
        let background_release = database_path.with_extension("background.release");
        let interactive_acquired = database_path.with_extension("interactive.acquired");
        let interactive_release = database_path.with_extension("interactive.release");
        let mut background = spawn_runtime_admission_child(
            "background",
            &database_path,
            &endpoint,
            &background_acquired,
            Some(&background_release),
        );
        wait_for_process_waiters(&pool, &endpoint, 1).await;
        let mut interactive = spawn_runtime_admission_child(
            "interactive",
            &database_path,
            &endpoint,
            &interactive_acquired,
            Some(&interactive_release),
        );
        wait_for_process_waiters(&pool, &endpoint, 2).await;

        initial.release().await.unwrap();
        wait_for_process_file(&interactive_acquired).await;
        assert!(
            !background_acquired.exists(),
            "Interactive work in a separate OS process must precede Background"
        );
        std::fs::write(&interactive_release, "release").unwrap();
        wait_for_child_exit(&mut interactive).await;
        wait_for_process_file(&background_acquired).await;
        std::fs::write(&background_release, "release").unwrap();
        wait_for_child_exit(&mut background).await;

        pool.close().await;
        for path in [
            database_path,
            background_acquired,
            background_release,
            interactive_acquired,
            interactive_release,
        ] {
            let _ = std::fs::remove_file(path);
        }
    }

    #[tokio::test]
    async fn runtime_admission_recovers_after_real_owner_process_termination() {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::path::PathBuf;

        let database_path: PathBuf = std::env::temp_dir().join(format!(
            "crai-runtime-process-crash-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let options = SqliteConnectOptions::new()
            .filename(&database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(10));
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options)
            .await
            .unwrap();
        let endpoint = format!("process-crash-{}", uuid::Uuid::new_v4());
        let owner_acquired = database_path.with_extension("owner.acquired");
        let recovery_acquired = database_path.with_extension("recovery.acquired");
        let mut owner =
            spawn_runtime_admission_child("hold", &database_path, &endpoint, &owner_acquired, None);
        wait_for_process_file(&owner_acquired).await;
        owner.kill().unwrap();
        let owner_status = owner.wait().unwrap();
        assert!(
            !owner_status.success(),
            "owner fixture must be forcibly terminated"
        );

        // A killed process cannot execute Drop. Expire the persisted lease
        // deterministically, then prove a new OS process can acquire the slot.
        sqlx::query("UPDATE runtime_admission_leases SET expires_at_unix=? WHERE endpoint_key=?")
            .bind(super::unix_time_seconds().unwrap() - 1)
            .bind(&endpoint)
            .execute(&pool)
            .await
            .unwrap();

        let mut recovery = spawn_runtime_admission_child(
            "recover",
            &database_path,
            &endpoint,
            &recovery_acquired,
            None,
        );
        wait_for_process_file(&recovery_acquired).await;
        wait_for_child_exit(&mut recovery).await;
        let stale_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime_admission_leases WHERE endpoint_key=? AND expires_at_unix < ?",
        ).bind(&endpoint).bind(super::unix_time_seconds().unwrap())
            .fetch_one(&pool).await.unwrap();
        assert_eq!(
            stale_count, 0,
            "expired lease from killed OS process must be reclaimed"
        );

        pool.close().await;
        for path in [database_path, owner_acquired, recovery_acquired] {
            let _ = std::fs::remove_file(path);
        }
    }

    #[tokio::test]
    async fn expired_lease_from_restarted_backend_is_reclaimed_across_pools() {
        use super::acquire_distributed_admission;
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::path::PathBuf;
        use tokio::sync::OnceCell;

        let database_path: PathBuf = std::env::temp_dir().join(format!(
            "crai-runtime-recovery-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let options = SqliteConnectOptions::new()
            .filename(&database_path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let crashed_backend = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        let now = super::unix_time_seconds().unwrap();
        sqlx::query(
            "CREATE TABLE runtime_admission_leases (endpoint_key TEXT NOT NULL, slot_index INTEGER NOT NULL, lease_id TEXT NOT NULL UNIQUE, expires_at_unix INTEGER NOT NULL, created_at_unix INTEGER NOT NULL, PRIMARY KEY(endpoint_key,slot_index))",
        ).execute(&crashed_backend).await.unwrap();
        sqlx::query(
            "INSERT INTO runtime_admission_leases (endpoint_key,slot_index,lease_id,expires_at_unix,created_at_unix) VALUES('restarted-runtime',0,'crashed-backend-owner',?,?)",
        ).bind(now - 1).bind(now - 301).execute(&crashed_backend).await.unwrap();
        crashed_backend.close().await;

        let restarted_backend = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options)
            .await
            .unwrap();
        let schema = OnceCell::new();
        let recovered = acquire_distributed_admission(
            &restarted_backend,
            "restarted-runtime",
            1,
            Duration::from_secs(2),
            &schema,
        )
        .await
        .expect("a restarted Backend must reclaim an expired persisted lease");
        let old_owner: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime_admission_leases WHERE lease_id='crashed-backend-owner'",
        )
        .fetch_one(&restarted_backend)
        .await
        .unwrap();
        assert_eq!(
            old_owner, 0,
            "expired ownership from the crashed Backend must be removed"
        );
        drop(recovered);
        restarted_backend.close().await;
        let _ = std::fs::remove_file(&database_path);
    }

    #[tokio::test]
    async fn legacy_fifo_waiter_schema_is_migrated_without_losing_waiters() {
        use sqlx::sqlite::SqlitePoolOptions;
        use tokio::sync::OnceCell;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE runtime_admission_waiters (waiter_id TEXT PRIMARY KEY, endpoint_key TEXT NOT NULL, expires_at_unix INTEGER NOT NULL)")
            .execute(&pool).await.unwrap();
        let now = super::unix_time_seconds().unwrap();
        sqlx::query("INSERT INTO runtime_admission_waiters (waiter_id,endpoint_key,expires_at_unix) VALUES ('legacy-waiter','legacy-endpoint',?)")
            .bind(now + 300).execute(&pool).await.unwrap();
        let schema = OnceCell::new();
        let lease = super::acquire_distributed_admission(
            &pool,
            "fresh-endpoint",
            1,
            Duration::from_secs(1),
            &schema,
        )
        .await
        .unwrap();
        drop(lease);
        let columns = sqlx::query_scalar::<_, String>(
            "SELECT name FROM pragma_table_info('runtime_admission_waiters')",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(columns.iter().any(|column| column == "priority"));
        assert!(columns.iter().any(|column| column == "enqueued_at_unix"));
        let preserved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime_admission_waiters WHERE waiter_id='legacy-waiter'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            preserved, 1,
            "an existing unexpired FIFO waiter must survive the additive migration"
        );
        pool.close().await;
    }

    #[test]
    fn runtime_admission_configuration_is_bounded() {
        assert_eq!(runtime_max_in_flight_from(None), 1);
        assert_eq!(runtime_max_in_flight_from(Some("4")), 4);
        assert_eq!(runtime_max_in_flight_from(Some("0")), 1);
        assert_eq!(runtime_max_in_flight_from(Some("17")), 1);
        assert_eq!(runtime_max_in_flight_from(Some("invalid")), 1);
        assert_eq!(runtime_queue_timeout_from(None), Duration::from_secs(180));
        assert_eq!(
            runtime_queue_timeout_from(Some("30")),
            Duration::from_secs(30)
        );
        assert_eq!(
            runtime_queue_timeout_from(Some("0")),
            Duration::from_secs(180)
        );
        assert_eq!(
            runtime_queue_timeout_from(Some("601")),
            Duration::from_secs(180)
        );
    }

    #[test]
    fn parses_only_supported_runtime_profiles() {
        assert_eq!(
            RuntimeProfile::parse("general").unwrap(),
            RuntimeProfile::General
        );
        assert_eq!(
            RuntimeProfile::parse("ASSET").unwrap(),
            RuntimeProfile::Asset
        );
        assert!(RuntimeProfile::parse("chat").is_err());
    }

    #[test]
    fn exposes_stable_profile_names() {
        assert_eq!(RuntimeProfile::General.as_str(), "general");
        assert_eq!(RuntimeProfile::Asset.as_str(), "asset");
    }

    #[test]
    fn parses_nested_router_model_status() {
        assert_eq!(
            parse_model_status(&json!({ "value": "loaded" }), "model-a").unwrap(),
            "loaded"
        );
        assert_eq!(
            parse_model_status(&json!({ "value": "sleeping" }), "model-a").unwrap(),
            "sleeping"
        );
    }

    #[test]
    fn treats_listed_static_server_model_without_status_as_loaded() {
        assert_eq!(
            super::parse_model_status_entry(None, "model-a").unwrap(),
            "loaded"
        );
        assert_eq!(
            super::parse_model_status_entry(Some(&json!({ "value": "unloaded" })), "model-a")
                .unwrap(),
            "unloaded"
        );
    }

    use super::{RuntimeManager, PRIMARY_RECOVERY_PROBE_INTERVAL};
    use axum::{
        extract::State,
        http::StatusCode,
        routing::{get, post},
        Json, Router,
    };
    use reqwest::Client;
    use serde_json::Value;
    use std::{
        collections::HashSet,
        net::SocketAddr,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct MockRouterState {
        loaded: Arc<Mutex<HashSet<String>>>,
        fail_load: Option<String>,
        models_delay: Duration,
    }

    async fn mock_models(State(state): State<MockRouterState>) -> Json<Value> {
        if !state.models_delay.is_zero() {
            tokio::time::sleep(state.models_delay).await;
        }
        let loaded = state.loaded.lock().unwrap();
        let mut model_ids = HashSet::from(["text-model".to_string(), "vision-model".to_string()]);
        model_ids.extend(loaded.iter().cloned());
        let data = model_ids
            .into_iter()
            .map(|id| {
                let status = if loaded.contains(&id) {
                    "loaded"
                } else {
                    "unloaded"
                };
                json!({"id": id, "status": {"value": status}})
            })
            .collect::<Vec<_>>();
        Json(json!({"data": data}))
    }

    async fn mock_load(
        State(state): State<MockRouterState>,
        Json(payload): Json<Value>,
    ) -> StatusCode {
        let Some(model) = payload.get("model").and_then(Value::as_str) else {
            return StatusCode::BAD_REQUEST;
        };
        if state.fail_load.as_deref() == Some(model) {
            return StatusCode::INTERNAL_SERVER_ERROR;
        }
        state.loaded.lock().unwrap().insert(model.to_string());
        StatusCode::OK
    }

    async fn mock_unload(
        State(state): State<MockRouterState>,
        Json(payload): Json<Value>,
    ) -> StatusCode {
        let Some(model) = payload.get("model").and_then(Value::as_str) else {
            return StatusCode::BAD_REQUEST;
        };
        state.loaded.lock().unwrap().remove(model);
        StatusCode::OK
    }

    async fn start_mock_router(
        fail_load: Option<&str>,
    ) -> (
        String,
        tokio::task::JoinHandle<()>,
        Arc<Mutex<HashSet<String>>>,
    ) {
        start_mock_router_with_delay(fail_load, Duration::ZERO).await
    }

    async fn start_mock_router_with_delay(
        fail_load: Option<&str>,
        models_delay: Duration,
    ) -> (
        String,
        tokio::task::JoinHandle<()>,
        Arc<Mutex<HashSet<String>>>,
    ) {
        let loaded = Arc::new(Mutex::new(HashSet::from(["text-model".to_string()])));
        let state = MockRouterState {
            loaded: loaded.clone(),
            fail_load: fail_load.map(str::to_string),
            models_delay,
        };
        let app = Router::new()
            .route("/models", get(mock_models))
            .route("/models/load", post(mock_load))
            .route("/models/unload", post(mock_unload))
            .with_state(state);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address: SocketAddr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{address}"), task, loaded)
    }

    #[test]
    fn primary_recovery_probe_is_throttled_and_can_be_rearmed() {
        let manager = RuntimeManager::new(
            Client::new(),
            "http://127.0.0.1:1".into(),
            "primary-text-model".into(),
            "vision-model".into(),
        );
        assert!(manager.should_probe_primary());
        assert!(!manager.should_probe_primary());
        manager.mark_primary_probe();
        assert!(!manager.should_probe_primary());
    }

    #[tokio::test]
    async fn general_lease_uses_loaded_failover_runtime_when_primary_is_unreachable() {
        let (fallback_url, server, _) = start_mock_router(None).await;
        let mut manager = Arc::new(RuntimeManager::new(
            Client::new(),
            "http://127.0.0.1:1".into(),
            "primary-text-model".into(),
            "vision-model".into(),
        ));
        let manager_config = Arc::get_mut(&mut manager).unwrap();
        manager_config.failover_url = Some(fallback_url.clone());
        manager_config.failover_text_model_id = Some("text-model".into());

        let lease = manager.lease(RuntimeProfile::General).await.unwrap();
        assert_eq!(lease.base_url(), fallback_url);
        assert_eq!(lease.model_id(), Some("text-model"));
        server.abort();
    }

    #[tokio::test]
    async fn failover_transition_is_emitted_once_and_primary_recovery_is_detected() {
        let (primary_url, primary_server, primary_loaded) = start_mock_router(None).await;
        let (fallback_url, fallback_server, _) = start_mock_router(None).await;
        let mut manager = Arc::new(RuntimeManager::new(
            Client::new(),
            primary_url.clone(),
            "primary-text-model".into(),
            "vision-model".into(),
        ));
        let config = Arc::get_mut(&mut manager).unwrap();
        config.failover_url = Some(fallback_url);
        config.failover_text_model_id = Some("text-model".into());

        let first = manager.lease(RuntimeProfile::General).await.unwrap();
        assert_eq!(first.failover_transition(), Some("activated"));
        assert_eq!(
            manager.status_json(RuntimeProfile::General, None)["failover_active"],
            true
        );
        drop(first);

        let steady = manager.lease(RuntimeProfile::General).await.unwrap();
        assert_eq!(steady.failover_transition(), None);
        drop(steady);

        primary_loaded
            .lock()
            .unwrap()
            .insert("primary-text-model".into());
        // Recovery probes are intentionally throttled while failover is active.
        // Advance the probe deadline so this test verifies recovery, not the cooldown.
        *manager.last_primary_probe.lock().unwrap() = Instant::now()
            .checked_sub(PRIMARY_RECOVERY_PROBE_INTERVAL)
            .unwrap();
        let recovered = manager.lease(RuntimeProfile::General).await.unwrap();
        assert_eq!(recovered.base_url(), primary_url);
        assert_eq!(recovered.failover_transition(), Some("recovered"));
        assert_eq!(
            manager.status_json(RuntimeProfile::General, None)["failover_active"],
            false
        );

        primary_server.abort();
        fallback_server.abort();
    }

    #[tokio::test]
    async fn primary_recovery_during_fallback_check_prevents_stale_activation() {
        let (primary_url, primary_server, primary_loaded) = start_mock_router(None).await;
        let (fallback_url, fallback_server, _) =
            start_mock_router_with_delay(None, Duration::from_millis(250)).await;
        primary_loaded.lock().unwrap().remove("text-model");

        let mut manager = Arc::new(RuntimeManager::new(
            Client::new(),
            primary_url.clone(),
            "primary-text-model".into(),
            "vision-model".into(),
        ));
        let config = Arc::get_mut(&mut manager).unwrap();
        config.failover_url = Some(fallback_url);
        config.failover_text_model_id = Some("text-model".into());

        let lease_manager = manager.clone();
        let lease = tokio::spawn(async move { lease_manager.lease(RuntimeProfile::General).await });
        tokio::time::sleep(Duration::from_millis(75)).await;
        primary_loaded
            .lock()
            .unwrap()
            .insert("primary-text-model".into());

        let lease = tokio::time::timeout(Duration::from_secs(3), lease)
            .await
            .expect("lease should finish")
            .expect("lease task should not panic")
            .unwrap();
        assert_eq!(lease.base_url(), primary_url);
        assert_eq!(lease.model_id(), Some("primary-text-model"));
        assert_eq!(
            manager.status_json(RuntimeProfile::General, None)["failover_active"],
            false
        );

        drop(lease);
        primary_server.abort();
        fallback_server.abort();
    }

    #[tokio::test]
    async fn active_lease_drains_before_profile_switch() {
        let (url, server, _) = start_mock_router(None).await;
        let manager = Arc::new(RuntimeManager::new(
            Client::new(),
            url,
            "text-model".into(),
            "vision-model".into(),
        ));

        let lease = manager.lease(RuntimeProfile::General).await.unwrap();
        let switching_manager = manager.clone();
        let mut switch =
            tokio::spawn(async move { switching_manager.switch_to(RuntimeProfile::Asset).await });

        assert!(tokio::time::timeout(Duration::from_millis(75), &mut switch)
            .await
            .is_err());
        assert_eq!(manager.active_profile().await, RuntimeProfile::General);

        drop(lease);
        let result = tokio::time::timeout(Duration::from_secs(3), switch)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result["active_profile"], "asset");
        assert_eq!(manager.active_profile().await, RuntimeProfile::Asset);
        server.abort();
    }

    #[tokio::test]
    async fn failed_target_load_keeps_previous_profile_after_rollback() {
        let (url, server, _) = start_mock_router(Some("vision-model")).await;
        let manager = RuntimeManager::new(
            Client::new(),
            url,
            "text-model".into(),
            "vision-model".into(),
        );

        let error = manager.switch_to(RuntimeProfile::Asset).await.unwrap_err();
        assert!(error.contains("rollback: restored"));
        assert_eq!(manager.active_profile().await, RuntimeProfile::General);
        server.abort();
    }

    #[test]
    fn asset_profile_defaults_to_primary_model_when_vision_model_is_unset() {
        let manager = RuntimeManager::new(
            Client::new(),
            "http://127.0.0.1:1".into(),
            "qwen4-unified".into(),
            String::new(),
        );

        assert_eq!(
            manager.model_id_for_profile(RuntimeProfile::General),
            Some("qwen4-unified")
        );
        assert_eq!(
            manager.model_id_for_profile(RuntimeProfile::Asset),
            Some("qwen4-unified")
        );

        let status = manager.status_json(RuntimeProfile::Asset, None);
        assert_eq!(status["vision_model_configured"], true);
        assert_eq!(status["vision_model_id"], "qwen4-unified");
        assert_eq!(status["switching_supported"], true);
    }

    #[tokio::test]
    async fn switching_profiles_reuses_the_loaded_unified_model() {
        let (url, server, _) = start_mock_router(None).await;
        let manager = RuntimeManager::new(Client::new(), url, "text-model".into(), String::new());

        let result = manager.switch_to(RuntimeProfile::Asset).await.unwrap();
        assert_eq!(result["active_profile"], "asset");
        assert_eq!(result["model_id"], "text-model");
        assert_eq!(result["model_reused"], true);
        assert_eq!(manager.active_profile().await, RuntimeProfile::Asset);

        server.abort();
    }

    #[test]
    fn explicitly_configured_vision_model_remains_supported() {
        let manager = RuntimeManager::new(
            Client::new(),
            "http://127.0.0.1:1".into(),
            "text-model".into(),
            "legacy-vision-model".into(),
        );
        assert_eq!(
            manager.model_id_for_profile(RuntimeProfile::General),
            Some("text-model")
        );
        assert_eq!(
            manager.model_id_for_profile(RuntimeProfile::Asset),
            Some("legacy-vision-model")
        );
    }

    #[test]
    fn rejects_failed_router_model_status() {
        let error = parse_model_status(
            &json!({ "value": "unloaded", "failed": true, "exit_code": 1 }),
            "model-a",
        )
        .unwrap_err();
        assert!(error.contains("failed to load"));
    }
}

#[cfg(test)]
mod resource_admission_tests {
    use super::*;

    #[tokio::test]
    async fn shared_admission_uses_worst_fresh_project_pressure() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE engineering_resource_samples(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,
                observed_at_unix INTEGER NOT NULL,diagnosis_json TEXT NOT NULL
             )",
        )
        .execute(&pool)
        .await
        .unwrap();
        let now = unix_time_seconds().unwrap();
        sqlx::query(r#"INSERT INTO engineering_resource_samples VALUES('a','project-a',?,'{"status":"warning"}')"#)
            .bind(now).execute(&pool).await.unwrap();
        sqlx::query(r#"INSERT INTO engineering_resource_samples VALUES('b','project-b',?,'{"status":"critical"}')"#)
            .bind(now).execute(&pool).await.unwrap();
        assert_eq!(shared_resource_admission_limit(&pool, 4).await, 1);

        // A newer partial sample must not erase the last known critical state.
        sqlx::query(r#"INSERT INTO engineering_resource_samples VALUES('b-partial','project-b',?,'{"status":"partial"}')"#)
            .bind(now + 1).execute(&pool).await.unwrap();
        assert_eq!(shared_resource_admission_limit(&pool, 4).await, 1);

        sqlx::query(r#"INSERT INTO engineering_resource_samples VALUES('a2','project-a',?,'{"status":"normal"}')"#)
            .bind(now + 1).execute(&pool).await.unwrap();
        sqlx::query(r#"INSERT INTO engineering_resource_samples VALUES('b2','project-b',?,'{"status":"warning"}')"#)
            .bind(now + 1).execute(&pool).await.unwrap();
        assert_eq!(shared_resource_admission_limit(&pool, 4).await, 2);

        sqlx::query("UPDATE engineering_resource_samples SET observed_at_unix=?")
            .bind(now - 180)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(shared_resource_admission_limit(&pool, 4).await, 4);
    }

    #[test]
    fn resource_pressure_temporarily_reduces_new_llm_admissions() {
        let manager = RuntimeManager::new(
            Client::new(),
            "http://127.0.0.1:8080".into(),
            "test-model".into(),
            "test-vision".into(),
        );
        let maximum = manager.max_in_flight;
        manager.set_resource_pressure("critical");
        assert_eq!(manager.effective_in_flight_limit(), 1);
        manager.set_resource_pressure("partial");
        assert_eq!(manager.effective_in_flight_limit(), 1);
        manager.set_resource_pressure("warning");
        assert_eq!(
            manager.effective_in_flight_limit(),
            1,
            "critical-to-warning transition is held during cooldown"
        );
        manager
            .resource_pressure_changed_unix
            .store(1, Ordering::Release);
        manager.set_resource_pressure("warning");
        assert_eq!(
            manager.effective_in_flight_limit(),
            maximum.div_ceil(2).max(1)
        );
        manager.set_resource_pressure("normal");
        assert_eq!(
            manager.effective_in_flight_limit(),
            maximum.div_ceil(2).max(1),
            "warning-to-normal transition is held during cooldown"
        );
        manager
            .resource_pressure_changed_unix
            .store(1, Ordering::Release);
        manager.set_resource_pressure("normal");
        assert_eq!(manager.effective_in_flight_limit(), maximum);
        manager
            .resource_pressure_expires_unix
            .store(1, Ordering::Release);
        assert_eq!(manager.effective_in_flight_limit(), maximum);
    }
}
