//! Bounded, per-database SQLite write queue.
//!
//! Only trusted backend code can construct write statements. SQL must be a
//! compile-time string; LLM/Agent supplied SQL is never accepted. Each request
//! is persisted to the target database before admission is acknowledged, then
//! all statements execute atomically with the terminal outbox state.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{sqlite::SqliteRow, Connection, Row, SqliteConnection, SqlitePool};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};
use tokio::{
    sync::{mpsc, oneshot, watch, Mutex, OwnedMutexGuard},
    task::JoinHandle,
};
use uuid::Uuid;

const DEFAULT_QUEUE_CAPACITY: usize = 256;
const MAX_STATEMENTS_PER_REQUEST: usize = 512;
const MAX_REQUEST_BYTES: usize = 1024 * 1024;

/// Root cause category for SQLite operation failures. Pool admission timeout is
/// deliberately distinct from SQLite's lock-contention result codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SqliteFailureClass {
    PoolTimeout,
    SqliteBusy,
    SqliteLocked,
    Other,
}

pub fn classify_sqlite_error(error: &sqlx::Error) -> SqliteFailureClass {
    match error {
        sqlx::Error::PoolTimedOut => SqliteFailureClass::PoolTimeout,
        sqlx::Error::Database(database) => {
            classify_sqlite_failure_code(database.code().as_deref(), database.message())
        }
        _ => SqliteFailureClass::Other,
    }
}

/// Classify SQLite primary and extended result codes. SQLite extended codes
/// retain the primary result in the low eight bits (BUSY=5, LOCKED=6).
pub fn classify_sqlite_failure_code(code: Option<&str>, message: &str) -> SqliteFailureClass {
    let normalized = code.unwrap_or_default().trim().to_ascii_uppercase();
    let primary = normalized.parse::<i32>().ok().map(|value| value & 0xff);
    if primary == Some(5) || normalized.contains("SQLITE_BUSY") {
        return SqliteFailureClass::SqliteBusy;
    }
    if primary == Some(6) || normalized.contains("SQLITE_LOCKED") {
        return SqliteFailureClass::SqliteLocked;
    }
    let message = message.to_ascii_lowercase();
    if message.contains("database table is locked") || message.contains("database schema is locked")
    {
        SqliteFailureClass::SqliteLocked
    } else if message.contains("database is busy") || message.contains("database is locked") {
        SqliteFailureClass::SqliteBusy
    } else {
        SqliteFailureClass::Other
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum SqliteValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
    /// Bind the text returned by the preceding RETURNING statement in this
    /// same atomic writer request.
    PreviousText,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteStatement {
    // Keep the SQL and bind payload private. Callers must use new(), whose
    // &'static str parameter restricts statements to trusted compiled-in SQL.
    sql: String,
    binds: Vec<SqliteValue>,
    #[serde(default)]
    expected_rows_affected: Option<u64>,
    #[serde(default)]
    returning_integer: bool,
    #[serde(default)]
    returning_text: bool,
}

impl WriteStatement {
    /// Construct a statement from a trusted, compile-time SQL literal.
    pub fn new(sql: &'static str, binds: Vec<SqliteValue>) -> Self {
        Self {
            sql: sql.to_owned(),
            binds,
            expected_rows_affected: None,
            returning_integer: false,
            returning_text: false,
        }
    }

    /// Fetch the first returned column as an integer from an INSERT/UPDATE
    /// RETURNING statement. This keeps generated fencing tokens inside the
    /// serialized writer transaction instead of performing a direct pool read.
    pub fn returning_integer(mut self) -> Self {
        self.returning_integer = true;
        self
    }

    /// Fetch the first returned column as text and make it available to
    /// subsequent statements through SqliteValue::PreviousText.
    pub fn returning_text(mut self) -> Self {
        self.returning_text = true;
        self
    }

    pub fn expect_rows_affected(mut self, expected: u64) -> Self {
        self.expected_rows_affected = Some(expected);
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteRequestStatus {
    pub request_id: String,
    pub status: String,
    pub result: Option<WriteResult>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteResult {
    pub request_id: String,
    pub statements_executed: usize,
    pub rows_affected: u64,
    pub last_insert_rowid: i64,
    #[serde(default)]
    pub returned_integer: Option<i64>,
    #[serde(default)]
    pub returned_text: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SqliteWriterMetrics {
    pub database_name: String,
    pub queue_capacity: usize,
    pub queue_available_slots: usize,
    pub queued_requests: i64,
    pub completed_requests: i64,
    pub failed_requests: i64,
    pub pool_active_connections: usize,
    pub pool_idle_connections: usize,
    pub pool_max_connections: u32,
    pub acquire_count: u64,
    pub acquire_total_micros: u64,
    pub acquire_max_micros: u64,
    pub query_count: u64,
    pub query_total_micros: u64,
    pub query_max_micros: u64,
    pub transaction_count: u64,
    pub transaction_total_micros: u64,
    pub transaction_max_micros: u64,
    pub pool_timeout_errors: u64,
    pub sqlite_busy_errors: u64,
    pub sqlite_locked_errors: u64,
    pub other_errors: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedRequest {
    request_id: String,
    requester: String,
    statements: Vec<WriteStatement>,
    #[serde(default)]
    operation: Option<WriterOperation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum WriterOperation {
    CrossSystemLedgerAppend {
        project_id: String,
        request: crate::cross_system_ledger::EventIngestRequest,
        received_at_unix: i64,
    },
    CrossSystemLedgerIngest {
        project_id: String,
        request: crate::cross_system_ledger::EventIngestRequest,
        received_at_unix: i64,
    },
    AgentControlGrantCreate {
        command: crate::agent_control::GrantCreateCommand,
    },
    AgentControlGrantRevoke {
        command: crate::agent_control::GrantRevokeCommand,
    },
    AgentControlPermissionConsume {
        command: crate::agent_control::PermissionConsumeCommand,
    },
    AgentControlSystemGrantCreate {
        command: crate::agent_control::SystemGrantCreateCommand,
    },
    AgentControlSystemGrantRevoke {
        command: crate::agent_control::SystemGrantRevokeCommand,
    },
    AgentControlSystemPermissionConsume {
        command: crate::agent_control::SystemPermissionConsumeCommand,
    },
    CognitiveMemoryEvaluatePending {
        limit: i64,
    },
    CognitiveMemoryConsolidate {
        command: crate::cognitive_memory::MemoryConsolidationCommand,
    },
    CognitiveMemoryEvaluateOne {
        experience_id: String,
    },
    EngineeringResourceSampleRecord {
        command: crate::engineering_intelligence::ResourceSampleRecordCommand,
    },
    EngineeringManualAcceptanceEvidence {
        command: crate::engineering_intelligence::ManualAcceptanceEvidenceCommand,
    },
    EngineeringAcceptanceEvidence {
        command: crate::engineering_intelligence::AcceptanceEvidenceCommand,
    },
    EngineeringCompletionJudge {
        command: crate::engineering_intelligence::CompletionJudgeCommand,
    },
    StudioDispatchFailure {
        command: crate::studio_workflow::DispatchFailureCommand,
    },
    StudioRecoveryFailure {
        command: crate::studio_workflow::RecoveryFailureCommand,
    },
    StudioDagClaim {
        command: crate::studio_workflow::DagClaimCommand,
    },
    CrossSystemProjectionRebuild {
        project_id: String,
    },
    AgentMessagePublish {
        command: crate::agent_message_bus::MessagePublishCommand,
    },
    RuntimeAdmissionAttempt {
        command: crate::runtime_manager::RuntimeAdmissionAttemptCommand,
    },
    WorkspacePatchProposalCreate {
        command: crate::workspace::PatchProposalCreateCommand,
    },
    WorkspacePatchProposalApprove {
        command: crate::workspace::PatchProposalApproveCommand,
    },
    WorkspacePatchProposalReject {
        command: crate::workspace::PatchProposalRejectCommand,
    },
    WorkspaceSaveConversation {
        command: crate::workspace::SaveConversationCommand,
    },
    WorkspaceScheduleProjectTask {
        command: crate::workspace::ScheduleProjectTaskCommand,
    },
    WorkspaceRecoverPatchLock {
        command: crate::workspace::RecoverPatchLockCommand,
    },
    WorkspacePatchProposalApply {
        command: crate::workspace::PatchProposalApplyCommand,
    },
    WorkspacePatchProposalRollback {
        command: crate::workspace::PatchProposalRollbackCommand,
    },
    WorkspacePatchBatchApprove {
        command: crate::workspace::PatchBatchApproveCommand,
    },
    WorkspacePatchBatchApply {
        command: crate::workspace::PatchBatchApplyCommand,
    },
    WorkspacePatchBatchRollback {
        command: crate::workspace::PatchBatchRollbackCommand,
    },
    AssetJobCancel {
        command: crate::asset::CancelAssetJobCommand,
    },
    AssetJobPriorityUpdate {
        command: crate::asset::UpdateAssetJobPriorityCommand,
    },
    AssetJobApprove {
        command: crate::asset::ApproveAssetJobCommand,
    },
    AssetAgentCommandClaim {
        command: crate::asset::ClaimAssetAgentCommand,
    },
    AssetJobClaim {
        command: crate::asset::ClaimAssetJobCommand,
    },
    AssetAgentRevoke {
        command: crate::asset::RevokeAssetAgentCommand,
    },
    AssetAgentEnroll {
        command: crate::asset::EnrollAssetAgentCommand,
    },
    AssetAgentCommandComplete {
        command: crate::asset::CompleteAssetAgentCommand,
    },
    AssetRevisionCreate {
        command: crate::asset::CreateAssetRevisionCommand,
    },
    AssetJobCreate {
        command: crate::asset::CreateAssetJobCommand,
    },
    AssetArtifactUpload {
        command: crate::asset::UploadAssetArtifactCommand,
    },
    AssetPromotionRequest {
        command: crate::asset::CreateOrRetryAssetPromotionCommand,
    },
    AssetJobResultReport {
        command: crate::asset::ReportAssetJobResultCommand,
    },
    AgentRoleStatePersist {
        command: crate::agent_execution::PersistAgentRoleStateCommand,
    },
    AgentExecutionStageSet {
        command: crate::agent_execution::SetAgentExecutionStageCommand,
    },
    AgentRoundPlanPersist {
        command: crate::agent_execution::PersistAgentRoundPlanCommand,
    },
    AgentRoundTwoActionsAppend {
        command: crate::agent_execution::AppendAgentRoundTwoActionsCommand,
    },
    AgentActionCheckpointPersist {
        command: crate::agent_execution::PersistAgentActionCheckpointCommand,
    },
    AgentRepairOutcomesRecord {
        command: crate::agent_execution::RecordRepairStrategyOutcomesCommand,
    },
    AgentRepairAttemptClaim {
        command: crate::agent_execution::ClaimAgentRepairAttemptCommand,
    },
    AgentDispatchLeaseAssert {
        command: crate::agent_execution::AssertAgentDispatchLeaseCommand,
    },
    AgentRunResumeClaim {
        command: crate::agent_execution::ClaimAgentRunResumeCommand,
    },
    AgentRunCancelRequest {
        command: crate::agent_execution::RequestAgentRunCancelCommand,
    },
    AgentResumeFailureCleanup {
        command: crate::agent_execution::FailDispatchAfterResumeClaimMissCommand,
    },
    AgentRunFeedbackPersist {
        command: crate::agent_execution::PersistAgentRunFeedbackCommand,
    },
    AgentRunFinalize {
        command: crate::agent_execution::FinalizeAgentRunCommand,
    },
    AgentRunVerificationAttach {
        command: crate::agent_execution::AttachAgentRunVerificationCommand,
    },
    AgentRoundProgressPersist {
        command: crate::agent_execution::UpdateAgentRoundProgressCommand,
    },
    AgentDispatchResumeReacquire {
        command: crate::agent_execution::ReacquireAgentDispatchForResumeCommand,
    },
    AgentStaleRunsRecover {
        command: crate::agent_execution::RecoverStaleAgentRunsCommand,
    },
    AgentRunAssetJobCreate {
        command: crate::agent_execution::CreateAgentRunAssetJobCommand,
    },
    AgentRunCreate {
        command: crate::agent_execution::CreateAgentRunCommand,
    },
    AgentRunSpanLink {
        command: crate::agent_execution::LinkAgentRunSpanCommand,
    },
    RuntimeProbeHealthPersist {
        command: crate::agent_execution::RecordRuntimeProbeHealthCommand,
    },
    RuntimeRecoveryProbeClaim {
        command: crate::agent_execution::ClaimRuntimeRecoveryProbeCommand,
    },
    AgentExperienceConsolidationRefresh {
        command: crate::agent_execution::RefreshProjectExperienceConsolidationCommand,
    },
    AgentExperienceEmbeddingCachePersist {
        command: crate::agent_execution::PersistExperienceEmbeddingConsolidationCommand,
    },
    AgentArbitrationLabelSubmit {
        command: crate::agent_execution::SubmitAgentArbitrationLabelCommand,
    },
    AgentActionExperiencesPersist {
        command: crate::agent_execution::PersistAgentActionExperiencesCommand,
    },
    NavigationCatalogSync {
        command: crate::navigation::SynchronizeNavigationCatalogCommand,
    },
    WorkspaceProjectDelete {
        command: crate::workspace::DeleteProjectCommand,
    },
    CompilerCheckResultPersist {
        command: crate::compiler_check::PersistCompilerCheckResultCommand,
    },
    CompilerCheckAuditAppend {
        command: crate::compiler_check::AppendCompilerCheckAuditCommand,
    },
    CompilerCheckAuthorizeStart {
        command: crate::compiler_check::AuthorizeCompilerCheckStartCommand,
    },
    KnowledgeGraphIngest {
        command: crate::knowledge_graph::IngestKnowledgeGraphCommand,
    },
    ProjectPlanReplan {
        command: crate::adaptive_replanning::ReplanProjectCommand,
    },
    WorkspacePatchBatchCreate {
        command: crate::workspace::PatchBatchCreateCommand,
    },
}

#[derive(Default)]
struct WriterTiming {
    acquire_count: AtomicU64,
    acquire_total_micros: AtomicU64,
    acquire_max_micros: AtomicU64,
    query_count: AtomicU64,
    query_total_micros: AtomicU64,
    query_max_micros: AtomicU64,
    transaction_count: AtomicU64,
    transaction_total_micros: AtomicU64,
    transaction_max_micros: AtomicU64,
    pool_timeout_errors: AtomicU64,
    sqlite_busy_errors: AtomicU64,
    sqlite_locked_errors: AtomicU64,
    other_errors: AtomicU64,
}

impl WriterTiming {
    fn record(count: &AtomicU64, total: &AtomicU64, max: &AtomicU64, elapsed: std::time::Duration) {
        let micros = elapsed.as_micros().min(u64::MAX as u128) as u64;
        count.fetch_add(1, Ordering::Relaxed);
        total.fetch_add(micros, Ordering::Relaxed);
        max.fetch_max(micros, Ordering::Relaxed);
    }

    fn record_acquire(&self, elapsed: std::time::Duration) {
        Self::record(
            &self.acquire_count,
            &self.acquire_total_micros,
            &self.acquire_max_micros,
            elapsed,
        );
    }

    fn record_query(&self, elapsed: std::time::Duration) {
        Self::record(
            &self.query_count,
            &self.query_total_micros,
            &self.query_max_micros,
            elapsed,
        );
    }

    fn record_transaction(&self, elapsed: std::time::Duration) {
        Self::record(
            &self.transaction_count,
            &self.transaction_total_micros,
            &self.transaction_max_micros,
            elapsed,
        );
    }

    fn record_failure(&self, error: &sqlx::Error) {
        let counter = match classify_sqlite_error(error) {
            SqliteFailureClass::PoolTimeout => &self.pool_timeout_errors,
            SqliteFailureClass::SqliteBusy => &self.sqlite_busy_errors,
            SqliteFailureClass::SqliteLocked => &self.sqlite_locked_errors,
            SqliteFailureClass::Other => &self.other_errors,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

struct Enqueue {
    request: PersistedRequest,
    enqueued_at: Instant,
    accepted: oneshot::Sender<Result<(), String>>,
    completed: oneshot::Sender<Result<WriteResult, String>>,
}

const WRITER_ADMISSION_BATCH_MAX: usize = 8;

/// Persist several durable admission records in one short transaction. Business
/// requests are still executed independently, so a failed request cannot roll
/// back or contaminate another request's business transaction.
async fn persist_admission_batch(
    pool: &SqlitePool,
    batch: &[(String, String, String, String)],
    timing: &WriterTiming,
) -> Result<Vec<bool>, sqlx::Error> {
    let acquire_started = Instant::now();
    let mut connection = pool.acquire().await?;
    timing.record_acquire(acquire_started.elapsed());
    let mut transaction = connection.begin().await?;
    let mut inserted = Vec::with_capacity(batch.len());
    for (request_id, requester, encoded, intent_sha256) in batch {
        let query_started = Instant::now();
        let result = sqlx::query(
            "INSERT OR IGNORE INTO crai_write_requests(request_id,requester,statements_json,intent_sha256,status) VALUES(?,?,?,?, 'queued')",
        )
        .bind(request_id)
        .bind(requester)
        .bind(encoded)
        .bind(intent_sha256)
        .execute(&mut *transaction)
        .await;
        timing.record_query(query_started.elapsed());
        inserted.push(result?.rows_affected() > 0);
    }
    transaction.commit().await?;
    Ok(inserted)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriterLane {
    Critical,
    Interactive,
    Background,
    Bulk,
}

fn writer_lane(requester: &str) -> WriterLane {
    if matches!(
        requester,
        "query-execution-heartbeat" | "retrieval-run-persist" | "query-execution-failure"
    ) || requester.contains("lease-fencing")
    {
        WriterLane::Critical
    } else if [
        "bulk",
        "batch",
        "import",
        "rebuild",
        "generation",
        "index",
        "sync",
    ]
    .iter()
    .any(|part| requester.contains(part))
    {
        WriterLane::Bulk
    } else if requester.starts_with("chat-")
        || requester.starts_with("message-")
        || requester.starts_with("conversation-")
        || requester.starts_with("user-")
        || requester == "agent-message-publish"
    {
        WriterLane::Interactive
    } else {
        WriterLane::Background
    }
}

fn writer_lane_name(requester: &str) -> &'static str {
    match writer_lane(requester) {
        WriterLane::Critical => "critical",
        WriterLane::Interactive => "interactive",
        WriterLane::Background => "background",
        WriterLane::Bulk => "bulk",
    }
}

fn writer_lane_capacities(configured: usize) -> [usize; 4] {
    let capacity = configured.clamp(4, 4096);
    let critical = (capacity / 8).max(1);
    let interactive = (capacity / 4).max(1);
    let background = (capacity * 3 / 8).max(1);
    [
        critical,
        interactive,
        background,
        capacity - critical - interactive - background,
    ]
}

fn writer_transaction_warning_threshold() -> std::time::Duration {
    let millis = std::env::var("CRAI_SQLITE_WRITER_WARN_TRANSACTION_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(100);
    std::time::Duration::from_millis(millis)
}

#[derive(Clone)]
pub struct SqliteWriteQueue {
    critical_sender: mpsc::Sender<Enqueue>,
    interactive_sender: mpsc::Sender<Enqueue>,
    background_sender: mpsc::Sender<Enqueue>,
    bulk_sender: mpsc::Sender<Enqueue>,
    database_name: Arc<str>,
    pool: SqlitePool,
    write_lock: Arc<Mutex<()>>,
    admission_lock: Arc<Mutex<()>>,
    accepting: Arc<AtomicBool>,
    timing: Arc<WriterTiming>,
    shutdown_signal: watch::Sender<bool>,
    worker: Arc<Mutex<Option<JoinHandle<()>>>>,
}

pub struct WriteTicket {
    request_id: String,
    completed: oneshot::Receiver<Result<WriteResult, String>>,
}

/// Coordinates the two authoritative SQLite write queues used by CRAI.
/// Freeze is fail-closed: if either queue fails to drain, both remain frozen.
#[derive(Clone)]
pub struct SqliteDomainWriteFreeze {
    user: SqliteWriteQueue,
    agent: SqliteWriteQueue,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SqliteDomainFreezeReport {
    pub user_checkpoint: (i64, i64, i64),
    pub agent_checkpoint: (i64, i64, i64),
    pub user_accepting: bool,
    pub agent_accepting: bool,
}

impl SqliteDomainWriteFreeze {
    pub fn new(user: SqliteWriteQueue, agent: SqliteWriteQueue) -> Self {
        Self { user, agent }
    }

    pub async fn freeze_and_drain(
        &self,
        reason: &str,
        timeout: std::time::Duration,
    ) -> Result<SqliteDomainFreezeReport, String> {
        if reason.trim().is_empty() {
            return Err("SQLite domain freeze requires a reason".into());
        }
        // Close both admission gates before waiting on either queue. This avoids
        // accepting new writes in one domain while the other domain is draining.
        self.user.freeze_admission(reason).await?;
        if let Err(error) = self.agent.freeze_admission(reason).await {
            return Err(format!(
                "Agent SQLite admission freeze failed; User remains frozen: {error}"
            ));
        }
        let started = tokio::time::Instant::now();
        let user_checkpoint = self.user.freeze_and_drain(reason, timeout).await?;
        let elapsed = started.elapsed();
        let remaining = timeout.saturating_sub(elapsed);
        let agent_checkpoint = self.agent.freeze_and_drain(reason, remaining).await?;
        Ok(SqliteDomainFreezeReport {
            user_checkpoint,
            agent_checkpoint,
            user_accepting: self.user.is_accepting(),
            agent_accepting: self.agent.is_accepting(),
        })
    }

    /// Resume both queues for a controlled rollback. If one resume fails, both
    /// are re-frozen to avoid a split-brain admission state.
    pub async fn resume_for_rollback(&self, reason: &str) -> Result<(), String> {
        self.user.resume_admission(reason).await?;
        if let Err(error) = self.agent.resume_admission(reason).await {
            let _ = self
                .user
                .freeze_admission("rollback resume failed; restoring fail-closed state")
                .await;
            return Err(format!(
                "Agent SQLite admission resume failed; User re-frozen: {error}"
            ));
        }
        Ok(())
    }

    pub fn status(&self) -> (bool, bool) {
        (self.user.is_accepting(), self.agent.is_accepting())
    }
}

/// Holds the cross-path writer serialization lock and records the duration of
/// direct multi-statement transactions coordinated with the queue.
pub struct WriterTransactionGuard {
    _guard: OwnedMutexGuard<()>,
    timing: Arc<WriterTiming>,
    started: Instant,
}

impl Drop for WriterTransactionGuard {
    fn drop(&mut self) {
        self.timing.record_transaction(self.started.elapsed());
    }
}

impl WriteTicket {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub async fn wait(self) -> Result<WriteResult, String> {
        self.completed.await.map_err(|_| {
            format!(
                "SQLite writer stopped before completing request {}",
                self.request_id
            )
        })?
    }
}

impl SqliteWriteQueue {
    pub async fn start(
        pool: SqlitePool,
        database_name: impl Into<Arc<str>>,
    ) -> Result<Self, sqlx::Error> {
        let capacity = std::env::var("CRAI_SQLITE_WRITE_QUEUE_CAPACITY")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|value| (1..=4096).contains(value))
            .unwrap_or(DEFAULT_QUEUE_CAPACITY);
        Self::start_with_capacity(pool, database_name, capacity).await
    }

    async fn start_with_capacity(
        pool: SqlitePool,
        database_name: impl Into<Arc<str>>,
        capacity: usize,
    ) -> Result<Self, sqlx::Error> {
        // Four bounded lanes share one aggregate capacity.
        let capacity = capacity.clamp(4, 4096);
        sqlx::raw_sql(
            r#"
            CREATE TABLE IF NOT EXISTS crai_write_requests (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                request_id TEXT NOT NULL UNIQUE,
                requester TEXT NOT NULL,
                statements_json TEXT NOT NULL,
                status TEXT NOT NULL CHECK(status IN ('queued','completed','failed')),
                result_json TEXT,
                error_text TEXT,
                intent_sha256 TEXT,
                created_at_unix INTEGER NOT NULL DEFAULT (unixepoch()),
                completed_at_unix INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_crai_write_requests_pending
                ON crai_write_requests(status, sequence);
            "#,
        )
        .execute(&pool)
        .await?;

        // Upgrade existing writer journals without dropping or rewriting any
        // durable request records. The fingerprint permits idempotency checks
        // after the bounded SQL/payload body has been discarded on completion.
        let columns = sqlx::query("PRAGMA table_info(crai_write_requests)")
            .fetch_all(&pool)
            .await?;
        let has_intent_fingerprint = columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "intent_sha256")
        });
        if !has_intent_fingerprint {
            sqlx::query("ALTER TABLE crai_write_requests ADD COLUMN intent_sha256 TEXT")
                .execute(&pool)
                .await?;
        }
        // Preserve retry identity for requests admitted by older builds before
        // their queued payloads are replayed by the recovery worker.
        let pending_rows = sqlx::query(
            "SELECT request_id,statements_json FROM crai_write_requests
             WHERE status='queued' AND intent_sha256 IS NULL",
        )
        .fetch_all(&pool)
        .await?;
        for row in pending_rows {
            let request_id: String = row.try_get("request_id")?;
            let encoded: String = row.try_get("statements_json")?;
            let fingerprint = hex::encode(Sha256::digest(encoded.as_bytes()));
            sqlx::query(
                "UPDATE crai_write_requests SET intent_sha256=? WHERE request_id=? AND intent_sha256 IS NULL"
            ).bind(fingerprint).bind(request_id).execute(&pool).await?;
        }

        let [critical_capacity, interactive_capacity, background_capacity, bulk_capacity] =
            writer_lane_capacities(capacity);
        let (critical_sender, mut critical_receiver) = mpsc::channel::<Enqueue>(critical_capacity);
        let (interactive_sender, mut interactive_receiver) =
            mpsc::channel::<Enqueue>(interactive_capacity);
        let (background_sender, mut background_receiver) =
            mpsc::channel::<Enqueue>(background_capacity);
        let (bulk_sender, mut bulk_receiver) = mpsc::channel::<Enqueue>(bulk_capacity);
        let (shutdown_signal, mut shutdown_receiver) = watch::channel(false);
        let worker_pool = pool.clone();
        let write_lock = Arc::new(Mutex::new(()));
        let admission_lock = Arc::new(Mutex::new(()));
        let accepting = Arc::new(AtomicBool::new(true));
        let worker_write_lock = write_lock.clone();
        let timing = Arc::new(WriterTiming::default());
        let worker_timing = timing.clone();
        let worker = tokio::spawn(async move {
            // Recover requests accepted before a prior process terminated.
            let pending = load_pending(&worker_pool).await;
            match pending {
                Ok(requests) => {
                    for request in requests {
                        let _write_guard = worker_write_lock.clone().lock_owned().await;
                        if let Err(error) =
                            process_request(&worker_pool, &request, &worker_timing).await
                        {
                            eprintln!(
                                "SQLite writer recovery failed for {}: {error}",
                                request.request_id
                            );
                        }
                    }
                }
                Err(error) => eprintln!("SQLite writer could not load pending requests: {error}"),
            }

            // Terminal journal pruning is maintenance work, not part of every
            // user write. Batch it to avoid an extra DELETE transaction per request.
            let mut writes_since_prune = 0usize;
            let mut shutting_down = false;
            loop {
                let envelope = if shutting_down {
                    tokio::select! {
                        biased;
                        envelope = critical_receiver.recv(), if !critical_receiver.is_empty() => envelope,
                        envelope = interactive_receiver.recv(), if !interactive_receiver.is_empty() => envelope,
                        envelope = background_receiver.recv(), if !background_receiver.is_empty() => envelope,
                        envelope = bulk_receiver.recv(), if !bulk_receiver.is_empty() => envelope,
                        else => None,
                    }
                } else {
                    // Use one receive future per lane. Tokio's unbiased select
                    // provides fair polling without creating duplicate mutable
                    // borrows of the same receiver (which fails Rust E0499).
                    tokio::select! {
                        changed = shutdown_receiver.changed() => {
                            if changed.is_err() || *shutdown_receiver.borrow() {
                                critical_receiver.close();
                                interactive_receiver.close();
                                background_receiver.close();
                                bulk_receiver.close();
                                shutting_down = true;
                            }
                            None
                        }
                        envelope = critical_receiver.recv() => envelope,
                        envelope = interactive_receiver.recv() => envelope,
                        envelope = background_receiver.recv() => envelope,
                        envelope = bulk_receiver.recv() => envelope,
                    }
                };
                let Some(envelope) = envelope else {
                    if shutting_down
                        && critical_receiver.is_empty()
                        && interactive_receiver.is_empty()
                        && background_receiver.is_empty()
                        && bulk_receiver.is_empty()
                    {
                        break;
                    }
                    if !shutting_down
                        && critical_receiver.is_closed()
                        && interactive_receiver.is_closed()
                        && background_receiver.is_closed()
                        && bulk_receiver.is_closed()
                    {
                        break;
                    }
                    continue;
                };

                // Collect a small burst from all lanes. The first request has
                // already been selected by the weighted scheduler; try_recv
                // never waits and therefore cannot stall shutdown or admission.
                let mut envelopes = vec![envelope];
                while envelopes.len() < WRITER_ADMISSION_BATCH_MAX {
                    let next = critical_receiver
                        .try_recv()
                        .ok()
                        .or_else(|| interactive_receiver.try_recv().ok())
                        .or_else(|| background_receiver.try_recv().ok())
                        .or_else(|| bulk_receiver.try_recv().ok());
                    match next {
                        Some(next) => envelopes.push(next),
                        None => break,
                    }
                }

                let mut prepared = Vec::with_capacity(envelopes.len());
                for envelope in envelopes {
                    let queue_wait = envelope.enqueued_at.elapsed();
                    if queue_wait >= std::time::Duration::from_millis(50) {
                        eprintln!(
                            "CRAI SQLite writer queue wait: lane={}, requester={}, request_id={}, queue_wait_ms={}",
                            writer_lane_name(&envelope.request.requester),
                            envelope.request.requester,
                            envelope.request.request_id,
                            queue_wait.as_millis()
                        );
                    }
                    let encoded = match serde_json::to_string(&envelope.request) {
                        Ok(value) if value.len() <= MAX_REQUEST_BYTES => value,
                        Ok(_) => {
                            let message =
                                "SQLite write request exceeds the 1 MiB limit".to_string();
                            let _ = envelope.accepted.send(Err(message.clone()));
                            let _ = envelope.completed.send(Err(message));
                            continue;
                        }
                        Err(error) => {
                            let message =
                                format!("SQLite write request serialization failed: {error}");
                            let _ = envelope.accepted.send(Err(message.clone()));
                            let _ = envelope.completed.send(Err(message));
                            continue;
                        }
                    };
                    let intent_sha256 = hex::encode(Sha256::digest(encoded.as_bytes()));
                    prepared.push((envelope, encoded, intent_sha256));
                }
                if prepared.is_empty() {
                    continue;
                }

                let admission_rows = prepared
                    .iter()
                    .map(|(envelope, encoded, intent)| {
                        (
                            envelope.request.request_id.clone(),
                            envelope.request.requester.clone(),
                            encoded.clone(),
                            intent.clone(),
                        )
                    })
                    .collect::<Vec<_>>();
                let mut admission_attempt = 0usize;
                let inserted = loop {
                    match persist_admission_batch(&worker_pool, &admission_rows, &worker_timing)
                        .await
                    {
                        Ok(rows) => break Ok(rows),
                        Err(error) => {
                            worker_timing.record_failure(&error);
                            let retryable = matches!(
                                classify_sqlite_error(&error),
                                SqliteFailureClass::PoolTimeout
                                    | SqliteFailureClass::SqliteBusy
                                    | SqliteFailureClass::SqliteLocked
                            );
                            if retryable && admission_attempt < SQLITE_CONTENTION_RETRY_LIMIT {
                                let delay_ms =
                                    20u64.saturating_mul(1u64 << admission_attempt.min(4));
                                admission_attempt += 1;
                                tokio::time::sleep(std::time::Duration::from_millis(delay_ms))
                                    .await;
                                continue;
                            }
                            break Err(error);
                        }
                    }
                };

                let inserted = match inserted {
                    Ok(rows) => rows,
                    Err(error) => {
                        let message = format!(
                            "SQLite write batch admission failed after {} contention retries (batch_size={}): {error}",
                            admission_attempt, prepared.len()
                        );
                        for (envelope, _, _) in prepared {
                            let _ = envelope.accepted.send(Err(message.clone()));
                            let _ = envelope.completed.send(Err(message.clone()));
                        }
                        continue;
                    }
                };

                for ((envelope, encoded, intent_sha256), was_inserted) in
                    prepared.into_iter().zip(inserted)
                {
                    if !was_inserted {
                        // A duplicate durable ID is never re-executed. Resolve
                        // the previously recorded terminal result exactly as in
                        // the single-request path.
                        let existing = sqlx::query(
                            "SELECT requester,statements_json,intent_sha256,status,result_json,error_text FROM crai_write_requests WHERE request_id=?",
                        )
                        .bind(&envelope.request.request_id)
                        .fetch_optional(&worker_pool)
                        .await;
                        let duplicate_result = match existing {
                            Ok(Some(row)) => {
                                let existing_requester: String =
                                    row.try_get("requester").unwrap_or_default();
                                let existing_statements: String =
                                    row.try_get("statements_json").unwrap_or_default();
                                let existing_intent: Option<String> =
                                    row.try_get("intent_sha256").unwrap_or(None);
                                if existing_requester != envelope.request.requester
                                    || existing_intent
                                        .as_deref()
                                        .is_some_and(|value| value != intent_sha256.as_str())
                                    || (existing_intent.is_none() && existing_statements != encoded)
                                {
                                    Err("SQLite request ID is already bound to a different write intent".into())
                                } else {
                                    let status: String = row.try_get("status").unwrap_or_default();
                                    let result_json: Option<String> =
                                        row.try_get("result_json").unwrap_or(None);
                                    let error_text: Option<String> =
                                        row.try_get("error_text").unwrap_or(None);
                                    match status.as_str() {
                                        "completed" => result_json
                                            .ok_or_else(|| "Completed SQLite request has no result payload".to_string())
                                            .and_then(|value| serde_json::from_str::<WriteResult>(&value).map_err(|error| error.to_string())),
                                        "failed" => Err(error_text.unwrap_or_else(|| "Previous SQLite request failed".into())),
                                        _ => Err("SQLite request with this ID is already pending in another writer".into()),
                                    }
                                }
                            }
                            Ok(None) => {
                                Err("SQLite duplicate request record disappeared during lookup"
                                    .into())
                            }
                            Err(error) => {
                                Err(format!("SQLite duplicate request lookup failed: {error}"))
                            }
                        };
                        let _ = envelope.accepted.send(Ok(()));
                        let _ = envelope.completed.send(duplicate_result);
                        continue;
                    }

                    let _ = envelope.accepted.send(Ok(()));
                    let lock_wait_started = Instant::now();
                    let _write_guard = worker_write_lock.clone().lock_owned().await;
                    let write_lock_wait = lock_wait_started.elapsed();
                    let execution_started = Instant::now();
                    let result =
                        process_request(&worker_pool, &envelope.request, &worker_timing).await;
                    let execution_elapsed = execution_started.elapsed();
                    let transaction_warning_threshold = writer_transaction_warning_threshold();
                    if write_lock_wait >= std::time::Duration::from_millis(50)
                        || execution_elapsed >= transaction_warning_threshold
                    {
                        eprintln!(
                            "CRAI SQLite writer execution: lane={}, requester={}, request_id={}, statements={}, payload_bytes={}, lock_wait_ms={}, execution_ms={}, transaction_budget_ms={}, outcome={}",
                            writer_lane_name(&envelope.request.requester),
                            envelope.request.requester,
                            envelope.request.request_id,
                            envelope.request.statements.len(),
                            encoded.len(),
                            write_lock_wait.as_millis(),
                            execution_elapsed.as_millis(),
                            transaction_warning_threshold.as_millis(),
                            if result.is_ok() { "completed" } else { "failed" }
                        );
                    }
                    writes_since_prune = writes_since_prune.saturating_add(1);
                    if writes_since_prune >= 128 {
                        if let Err(error) = prune_terminal_requests(&worker_pool).await {
                            eprintln!(
                                "SQLite writer could not prune terminal request history: {error}"
                            );
                        }
                        writes_since_prune = 0;
                    }
                    let _ = envelope.completed.send(result);
                }
            }
        });

        Ok(Self {
            critical_sender,
            interactive_sender,
            background_sender,
            bulk_sender,
            database_name: database_name.into(),
            pool,
            write_lock,
            admission_lock,
            accepting,
            timing,
            shutdown_signal,
            worker: Arc::new(Mutex::new(Some(worker))),
        })
    }

    pub fn database_name(&self) -> &str {
        &self.database_name
    }

    /// Atomically stop new SQLite write admission. The admission mutex makes
    /// this a barrier against callers already waiting to enqueue: once this
    /// returns, every earlier caller has either durably entered the journal or
    /// failed, and every later caller is rejected before queue insertion.
    /// Requests already admitted remain durable and are drained by the worker.
    pub async fn freeze_admission(&self, reason: &str) -> Result<(), String> {
        if reason.trim().is_empty() {
            return Err("SQLite write freeze requires a reason".into());
        }
        let _barrier = self.admission_lock.lock().await;
        self.accepting.store(false, Ordering::Release);
        eprintln!(
            "CRAI SQLite writer admission frozen: database={}, reason={}",
            self.database_name, reason
        );
        Ok(())
    }

    /// Re-open admission only for an explicitly coordinated rollback/resume.
    pub async fn resume_admission(&self, reason: &str) -> Result<(), String> {
        if reason.trim().is_empty() {
            return Err("SQLite write admission resume requires a reason".into());
        }
        let _barrier = self.admission_lock.lock().await;
        if self.shutdown_signal.borrow().to_owned() {
            return Err("Cannot resume a SQLite writer after shutdown has started".into());
        }
        self.accepting.store(true, Ordering::Release);
        eprintln!(
            "CRAI SQLite writer admission resumed: database={}, reason={}",
            self.database_name, reason
        );
        Ok(())
    }

    pub fn is_accepting(&self) -> bool {
        self.accepting.load(Ordering::Acquire)
    }

    /// Freeze new admission, wait until every durably admitted request reaches
    /// a terminal journal state, then checkpoint WAL. A timeout leaves
    /// admission frozen so the caller can investigate without accepting writes.
    pub async fn freeze_and_drain(
        &self,
        reason: &str,
        timeout: std::time::Duration,
    ) -> Result<(i64, i64, i64), String> {
        self.freeze_admission(reason).await?;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let pending: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM crai_write_requests WHERE status='queued'",
            )
            .fetch_one(&self.pool)
            .await
            .map_err(|e| {
                format!(
                    "SQLite writer drain status query failed for {}: {e}",
                    self.database_name
                )
            })?;
            if pending == 0 {
                return self.checkpoint_wal_direct().await;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "SQLite writer drain timed out for {} with {pending} queued requests; admission remains frozen",
                    self.database_name
                ));
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    }

    /// Coordinate a direct, multi-statement transaction with queued writes.
    /// The returned fair Tokio mutex guard must be held until that transaction
    /// commits or rolls back. Do not call this from inside a queued operation.
    pub async fn lock_transaction(&self) -> WriterTransactionGuard {
        let guard = self.write_lock.clone().lock_owned().await;
        WriterTransactionGuard {
            _guard: guard,
            timing: self.timing.clone(),
            started: Instant::now(),
        }
    }

    /// Stop accepting writes, drain all requests already admitted to the
    /// bounded queue, wait for the worker to exit, and checkpoint the WAL.
    /// The caller closes the shared SqlitePool after this method succeeds.
    pub async fn shutdown(&self) -> Result<(i64, i64, i64), String> {
        self.shutdown_signal.send_replace(true);
        if let Some(worker) = self.worker.lock().await.take() {
            worker
                .await
                .map_err(|error| format!("SQLite writer worker join failed: {error}"))?;
        }
        self.checkpoint_wal_direct().await
    }

    /// Drain all writes admitted before this call, then checkpoint the WAL
    /// outside a transaction. A non-zero SQLite busy result is surfaced so
    /// shutdown code cannot mistake a partial checkpoint for a clean close.
    pub async fn checkpoint_wal(&self) -> Result<(i64, i64, i64), String> {
        self.execute(
            "sqlite.wal_checkpoint_barrier",
            vec![WriteStatement::new("SELECT 1", Vec::new())],
        )
        .await
        .map_err(|error| format!("SQLite writer barrier failed before WAL checkpoint: {error}"))?;

        self.checkpoint_wal_direct().await
    }

    async fn checkpoint_wal_direct(&self) -> Result<(i64, i64, i64), String> {
        let acquire_started = Instant::now();
        let mut connection =
            self.pool.acquire().await.map_err(|error| {
                format!("SQLite WAL checkpoint connection acquire failed: {error}")
            })?;
        self.timing.record_acquire(acquire_started.elapsed());

        let query_started = Instant::now();
        let row = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&mut *connection)
            .await
            .map_err(|error| format!("SQLite WAL checkpoint failed: {error}"))?;
        self.timing.record_query(query_started.elapsed());

        let busy: i64 = row.try_get(0).map_err(|error| error.to_string())?;
        let log_frames: i64 = row.try_get(1).map_err(|error| error.to_string())?;
        let checkpointed_frames: i64 = row.try_get(2).map_err(|error| error.to_string())?;
        if busy != 0 {
            return Err(format!(
                "SQLite WAL checkpoint remained busy: busy={busy}, log_frames={log_frames}, checkpointed_frames={checkpointed_frames}"
            ));
        }
        Ok((busy, log_frames, checkpointed_frames))
    }

    /// Snapshot queue journal and SQLx pool pressure without exposing SQL payloads.
    pub async fn metrics(&self) -> Result<SqliteWriterMetrics, String> {
        let row = sqlx::query(
            "SELECT
                COALESCE(SUM(CASE WHEN status='queued' THEN 1 ELSE 0 END),0) AS queued,
                COALESCE(SUM(CASE WHEN status='completed' THEN 1 ELSE 0 END),0) AS completed,
                COALESCE(SUM(CASE WHEN status='failed' THEN 1 ELSE 0 END),0) AS failed
             FROM crai_write_requests",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|error| format!("SQLite writer metrics query failed: {error}"))?;
        let size = self.pool.size();
        let idle = self.pool.num_idle();
        Ok(SqliteWriterMetrics {
            database_name: self.database_name.to_string(),
            queue_capacity: self.critical_sender.max_capacity()
                + self.interactive_sender.max_capacity()
                + self.background_sender.max_capacity()
                + self.bulk_sender.max_capacity(),
            queue_available_slots: self.critical_sender.capacity()
                + self.interactive_sender.capacity()
                + self.background_sender.capacity()
                + self.bulk_sender.capacity(),
            queued_requests: row.try_get("queued").map_err(|error| error.to_string())?,
            completed_requests: row
                .try_get("completed")
                .map_err(|error| error.to_string())?,
            failed_requests: row.try_get("failed").map_err(|error| error.to_string())?,
            pool_active_connections: (size as usize).saturating_sub(idle),
            pool_idle_connections: idle,
            pool_max_connections: self.pool.options().get_max_connections(),
            acquire_count: self.timing.acquire_count.load(Ordering::Relaxed),
            acquire_total_micros: self.timing.acquire_total_micros.load(Ordering::Relaxed),
            acquire_max_micros: self.timing.acquire_max_micros.load(Ordering::Relaxed),
            query_count: self.timing.query_count.load(Ordering::Relaxed),
            query_total_micros: self.timing.query_total_micros.load(Ordering::Relaxed),
            query_max_micros: self.timing.query_max_micros.load(Ordering::Relaxed),
            transaction_count: self.timing.transaction_count.load(Ordering::Relaxed),
            transaction_total_micros: self.timing.transaction_total_micros.load(Ordering::Relaxed),
            transaction_max_micros: self.timing.transaction_max_micros.load(Ordering::Relaxed),
            pool_timeout_errors: self.timing.pool_timeout_errors.load(Ordering::Relaxed),
            sqlite_busy_errors: self.timing.sqlite_busy_errors.load(Ordering::Relaxed),
            sqlite_locked_errors: self.timing.sqlite_locked_errors.load(Ordering::Relaxed),
            other_errors: self.timing.other_errors.load(Ordering::Relaxed),
        })
    }

    /// Retrieve a request's durable outcome after a caller disconnects or a
    /// process restart. Terminal records are retained for a bounded period.
    pub async fn status(&self, request_id: &str) -> Result<Option<WriteRequestStatus>, String> {
        let row = sqlx::query(
            "SELECT status,result_json,error_text FROM crai_write_requests WHERE request_id=?",
        )
        .bind(request_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|error| error.to_string())?;
        row.map(|row| {
            let result_json: Option<String> = row
                .try_get("result_json")
                .map_err(|error| error.to_string())?;
            let error: Option<String> = row
                .try_get("error_text")
                .map_err(|error| error.to_string())?;
            Ok(WriteRequestStatus {
                request_id: request_id.to_owned(),
                status: row.try_get("status").map_err(|error| error.to_string())?,
                result: result_json
                    .map(|value| serde_json::from_str(&value).map_err(|error| error.to_string()))
                    .transpose()?,
                error,
            })
        })
        .transpose()
    }

    /// Persists admission before returning the ticket. Sending to a full
    /// bounded channel waits, providing backpressure instead of dropping work.
    /// Generate an operation ID before attempting admission. Callers that may be
    /// cancelled while awaiting admission can retain this ID and query status().
    pub fn new_request_id() -> String {
        Uuid::new_v4().to_string()
    }

    pub async fn submit(
        &self,
        requester: impl Into<String>,
        statements: Vec<WriteStatement>,
    ) -> Result<WriteTicket, String> {
        self.submit_with_request_id(Self::new_request_id(), requester, statements)
            .await
    }

    /// Enqueue a durable request and wait for the worker's journal-admission
    /// acknowledgement. Task callers provide a deadline so a saturated queue
    /// cannot hold the caller beyond its Task Envelope lifetime.
    async fn enqueue_persisted_request(
        &self,
        request: PersistedRequest,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<WriteTicket, String> {
        let admission_started = std::time::Instant::now();
        let _admission_guard = self.admission_lock.lock().await;
        if !self.accepting.load(Ordering::Acquire) {
            return Err(format!(
                "SQLite writer admission is frozen for database {}",
                self.database_name
            ));
        }
        let request_id = request.request_id.clone();
        let requester = request.requester.clone();
        let statement_count = request.statements.len();
        let encoded = serde_json::to_vec(&request)
            .map_err(|error| format!("SQLite write request serialization failed: {error}"))?;
        if encoded.len() > MAX_REQUEST_BYTES {
            return Err(format!(
                "SQLite write request exceeds the 1 MiB limit: request_bytes={}, limit_bytes={MAX_REQUEST_BYTES}",
                encoded.len()
            ));
        }
        let (accepted_tx, accepted_rx) = oneshot::channel();
        let (completed_tx, completed_rx) = oneshot::channel();
        let envelope = Enqueue {
            request,
            enqueued_at: Instant::now(),
            accepted: accepted_tx,
            completed: completed_tx,
        };
        let enqueue = match writer_lane(&requester) {
            WriterLane::Critical => self.critical_sender.send(envelope),
            WriterLane::Interactive => self.interactive_sender.send(envelope),
            WriterLane::Background => self.background_sender.send(envelope),
            WriterLane::Bulk => self.bulk_sender.send(envelope),
        };
        if let Some(deadline) = deadline {
            tokio::time::timeout_at(deadline, enqueue)
                .await
                .map_err(|_| format!("SQLite Writer task {request_id} deadline expired while waiting for queue capacity"))?
                .map_err(|_| "SQLite writer queue is unavailable".to_string())?;
            tokio::time::timeout_at(deadline, accepted_rx)
                .await
                .map_err(|_| format!("SQLite Writer task {request_id} deadline expired while awaiting durable admission; reconcile by task ID"))?
                .map_err(|_| "SQLite writer stopped before acknowledging admission".to_string())??;
        } else {
            enqueue
                .await
                .map_err(|_| "SQLite writer queue is unavailable".to_string())?;
            accepted_rx.await.map_err(|_| {
                "SQLite writer stopped before acknowledging admission".to_string()
            })??;
        }
        let admission_elapsed_ms = admission_started.elapsed().as_millis();
        if admission_elapsed_ms >= 50 {
            eprintln!(
                "CRAI SQLite writer admission: lane={}, requester={}, statements={}, admission_elapsed_ms={}, deadline_bounded={}",
                writer_lane_name(&requester),
                requester,
                statement_count,
                admission_elapsed_ms,
                deadline.is_some()
            );
        }
        Ok(WriteTicket {
            request_id,
            completed: completed_rx,
        })
    }

    /// Submit with a caller-owned ID so cancellation cannot make an admitted
    /// request untraceable. Reuse the same ID only when retrying the same intent.
    pub(crate) async fn submit_with_request_id(
        &self,
        request_id: impl Into<String>,
        requester: impl Into<String>,
        statements: Vec<WriteStatement>,
    ) -> Result<WriteTicket, String> {
        if statements.is_empty() || statements.len() > MAX_STATEMENTS_PER_REQUEST {
            return Err(format!(
                "SQLite write request must contain 1..={MAX_STATEMENTS_PER_REQUEST} statements"
            ));
        }
        if statements
            .iter()
            .any(|statement| statement.returning_integer)
            && statements.iter().any(|statement| statement.returning_text)
        {
            return Err(
                "SQLite write request cannot mix integer and text RETURNING statements".into(),
            );
        }
        if statements
            .iter()
            .filter(|statement| statement.returning_integer)
            .count()
            > 1
        {
            return Err("SQLite write request may return at most one integer value".into());
        }
        let mut previous_text_available = false;
        for statement in &statements {
            if statement
                .binds
                .iter()
                .any(|value| matches!(value, SqliteValue::PreviousText))
                && !previous_text_available
            {
                return Err(
                    "SQLite PreviousText bind requires an earlier RETURNING text statement".into(),
                );
            }
            previous_text_available |= statement.returning_text;
        }
        if statements.iter().any(|statement| {
            statement.sql.trim().is_empty()
                || statement.sql.len() > 16 * 1024
                || statement.sql.contains(';')
        }) {
            return Err("SQLite write statements must be single, bounded SQL statements".into());
        }

        let request_id = request_id.into();
        if request_id.trim().is_empty() || request_id.len() > 128 {
            return Err("SQLite write request ID must contain 1..=128 bytes".into());
        }
        let requester = requester.into();
        if requester.trim().is_empty() || requester.len() > 128 {
            return Err("SQLite write requester must contain 1..=128 bytes".into());
        }

        let request = PersistedRequest {
            request_id,
            requester,
            statements,
            operation: None,
        };
        self.enqueue_persisted_request(request, None).await
    }

    /// Admit a trusted SQLite write under the shared versioned Task Protocol.
    /// The task ID is the durable writer request ID, so callers can correlate
    /// admission, completion, and recovery using one identity. SQL statements
    /// remain compile-time trusted values and are never accepted from payload.
    pub(crate) async fn submit_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        statements: Vec<WriteStatement>,
    ) -> Result<WriteTicket, String> {
        task.validate()
            .map_err(|error| format!("Invalid SQLite task envelope: {error}"))?;
        if task.status != crate::task_protocol::TaskStatus::Pending {
            return Err("SQLite writer accepts only pending tasks".into());
        }
        let now_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
            .as_millis()
            .min(i64::MAX as u128) as i64;
        if task.is_deadline_expired(now_unix_ms) {
            return Err(format!("SQLite task {} deadline has expired", task.task_id));
        }
        let admission_deadline = tokio::time::Instant::now()
            + std::time::Duration::from_millis((task.deadline_at_unix_ms - now_unix_ms) as u64);
        let request = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements,
            operation: None,
        };
        self.enqueue_persisted_request(request, Some(admission_deadline))
            .await
    }

    /// Submit an authenticated external ledger ingest. The event and its
    /// execution-audit record are committed atomically by the Writer.
    pub(crate) async fn submit_ledger_ingest_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        project_id: impl Into<String>,
        request: crate::cross_system_ledger::EventIngestRequest,
        received_at_unix: i64,
    ) -> Result<WriteTicket, String> {
        task.validate()
            .map_err(|error| format!("Invalid SQLite task envelope: {error}"))?;
        if task.task_type != "sqlite_writer"
            || task.target_id != "sqlite_writer.agent"
            || task.operation != "cross_system_ledger.ingest"
            || task.status != crate::task_protocol::TaskStatus::Pending
        {
            return Err("Invalid cross-system ledger ingest Writer task contract".into());
        }
        let now_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
            .as_millis()
            .min(i64::MAX as u128) as i64;
        if task.is_deadline_expired(now_unix_ms) {
            return Err(format!("SQLite task {} deadline has expired", task.task_id));
        }
        let admission_deadline = tokio::time::Instant::now()
            + std::time::Duration::from_millis((task.deadline_at_unix_ms - now_unix_ms) as u64);
        let project_id = project_id.into();
        if project_id.trim().is_empty() || project_id.len() > 128 {
            return Err("Ledger project ID must contain 1..=128 bytes".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CrossSystemLedgerIngest {
                project_id,
                request,
                received_at_unix,
            }),
        };
        self.enqueue_persisted_request(persisted, Some(admission_deadline))
            .await
    }

    /// Submit the trusted cross-system ledger append as a typed durable
    /// Writer operation. Validation, previous-hash lookup, idempotency check,
    /// insert and journal completion execute inside the Writer transaction.
    pub(crate) async fn submit_ledger_event_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        project_id: impl Into<String>,
        request: crate::cross_system_ledger::EventIngestRequest,
        received_at_unix: i64,
    ) -> Result<WriteTicket, String> {
        task.validate()
            .map_err(|error| format!("Invalid SQLite task envelope: {error}"))?;
        if task.task_type != "sqlite_writer"
            || task.target_id != "sqlite_writer.agent"
            || task.operation != "cross_system_ledger.append"
            || task.status != crate::task_protocol::TaskStatus::Pending
        {
            return Err("Invalid cross-system ledger Writer task contract".into());
        }
        let now_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
            .as_millis()
            .min(i64::MAX as u128) as i64;
        if task.is_deadline_expired(now_unix_ms) {
            return Err(format!("SQLite task {} deadline has expired", task.task_id));
        }
        let admission_deadline = tokio::time::Instant::now()
            + std::time::Duration::from_millis((task.deadline_at_unix_ms - now_unix_ms) as u64);
        let project_id = project_id.into();
        if project_id.trim().is_empty() || project_id.len() > 128 {
            return Err("Ledger project ID must contain 1..=128 bytes".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CrossSystemLedgerAppend {
                project_id,
                request,
                received_at_unix,
            }),
        };
        self.enqueue_persisted_request(persisted, Some(admission_deadline))
            .await
    }

    pub(crate) async fn submit_agent_control_grant_create_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_control::GrantCreateCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent_control.grant.create")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentControlGrantCreate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_agent_control_grant_revoke_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_control::GrantRevokeCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent_control.grant.revoke")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentControlGrantRevoke { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_agent_control_permission_consume_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_control::PermissionConsumeCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent_control.permission.consume")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentControlPermissionConsume { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_agent_control_system_grant_create_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_control::SystemGrantCreateCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent_control.system.grant.create")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentControlSystemGrantCreate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_agent_control_system_grant_revoke_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_control::SystemGrantRevokeCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent_control.system.grant.revoke")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentControlSystemGrantRevoke { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_agent_control_system_permission_consume_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_control::SystemPermissionConsumeCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent_control.system.permission.consume")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentControlSystemPermissionConsume { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_cognitive_memory_evaluate_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        limit: i64,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "cognitive_memory.evaluate_pending")?;
        if !(1..=1000).contains(&limit) {
            return Err("Cognitive lifecycle evaluation limit must be between 1 and 1000".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CognitiveMemoryEvaluatePending { limit }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_cognitive_memory_consolidate_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::cognitive_memory::MemoryConsolidationCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "cognitive_memory.consolidate")?;
        if !(1..=500).contains(&command.limit) {
            return Err("Cognitive consolidation limit must be between 1 and 500".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CognitiveMemoryConsolidate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_cognitive_memory_evaluate_one_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        experience_id: impl Into<String>,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "cognitive_memory.evaluate_one")?;
        let experience_id = experience_id.into();
        if experience_id.trim().is_empty() || experience_id.len() > 128 {
            return Err("Invalid cognitive experience ID".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CognitiveMemoryEvaluateOne { experience_id }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_resource_sample_record_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::engineering_intelligence::ResourceSampleRecordCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "engineering.resource_sample.record")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::EngineeringResourceSampleRecord { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_manual_acceptance_evidence_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::engineering_intelligence::ManualAcceptanceEvidenceCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "engineering.acceptance.manual_evidence")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::EngineeringManualAcceptanceEvidence { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_acceptance_evidence_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::engineering_intelligence::AcceptanceEvidenceCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "engineering.acceptance.evidence")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::EngineeringAcceptanceEvidence { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_completion_judge_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::engineering_intelligence::CompletionJudgeCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "engineering.completion_judge")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::EngineeringCompletionJudge { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_studio_dispatch_failure_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::studio_workflow::DispatchFailureCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "studio_workflow.dispatch_failure")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::StudioDispatchFailure { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_studio_recovery_failure_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::studio_workflow::RecoveryFailureCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "studio_workflow.recovery_failure")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::StudioRecoveryFailure { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_studio_dag_claim_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::studio_workflow::DagClaimCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "studio_workflow.claim_ready_tasks")?;
        if !(1..=4).contains(&command.requested) || command.resource_parallelism > 4 {
            return Err("Invalid DAG claim parallelism".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::StudioDagClaim { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_projection_rebuild_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        project_id: impl Into<String>,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "cross_system.projection.rebuild")?;
        let project_id = project_id.into();
        if project_id.trim().is_empty() || project_id.len() > 128 {
            return Err("Invalid projection rebuild project ID".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CrossSystemProjectionRebuild { project_id }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_agent_message_publish_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_message_bus::MessagePublishCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent_message.publish")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentMessagePublish { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_runtime_admission_attempt_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::runtime_manager::RuntimeAdmissionAttemptCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "runtime.admission.attempt")?;
        if command.endpoint_key.trim().is_empty()
            || command.endpoint_key.len() > 256
            || command.waiter_id.trim().is_empty()
            || command.lease_id.trim().is_empty()
            || !(1..=256).contains(&command.limit)
        {
            return Err("Invalid runtime admission attempt command".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::RuntimeAdmissionAttempt { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_proposal_create_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchProposalCreateCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_proposal.create")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchProposalCreate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_proposal_approve_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchProposalApproveCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_proposal.approve")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchProposalApprove { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_proposal_reject_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchProposalRejectCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_proposal.reject")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchProposalReject { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_save_conversation_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::SaveConversationCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.conversation.save")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspaceSaveConversation { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_schedule_project_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::ScheduleProjectTaskCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.task.schedule")?;
        if !(1..=5).contains(&command.priority) || command.dependencies.len() > 100 {
            return Err("Invalid project task schedule command".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspaceScheduleProjectTask { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_recover_patch_lock_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::RecoverPatchLockCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_lock.recover")?;
        if !matches!(
            command.outcome.as_str(),
            "released_without_file_change" | "reconciled_applied" | "released_terminal_proposal"
        ) {
            return Err("Invalid patch lock recovery outcome".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspaceRecoverPatchLock { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_proposal_apply_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchProposalApplyCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_proposal.apply")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchProposalApply { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_proposal_rollback_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchProposalRollbackCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_proposal.rollback")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchProposalRollback { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_batch_approve_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchBatchApproveCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_batch.approve")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchBatchApprove { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_batch_apply_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchBatchApplyCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_batch.apply")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchBatchApply { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_batch_rollback_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchBatchRollbackCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_batch.rollback")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchBatchRollback { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_persist_agent_run_feedback_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::PersistAgentRunFeedbackCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.feedback.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRunFeedbackPersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_finalize_agent_run_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::FinalizeAgentRunCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.finalize")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRunFinalize { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_attach_agent_run_verification_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::AttachAgentRunVerificationCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.verification.attach")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRunVerificationAttach { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_update_agent_round_progress_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::UpdateAgentRoundProgressCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.round.progress.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRoundProgressPersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_reacquire_agent_dispatch_for_resume_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::ReacquireAgentDispatchForResumeCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.dispatch.resume.reacquire")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentDispatchResumeReacquire { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_recover_stale_agent_runs_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::RecoverStaleAgentRunsCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.stale.recover")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentStaleRunsRecover { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_create_agent_run_asset_job_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::CreateAgentRunAssetJobCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.asset_job.create")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRunAssetJobCreate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_create_agent_run_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::CreateAgentRunCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.create")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRunCreate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_link_agent_run_span_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::LinkAgentRunSpanCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.span.link")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRunSpanLink { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_record_runtime_probe_health_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::RecordRuntimeProbeHealthCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.runtime_probe.health.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::RuntimeProbeHealthPersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_claim_runtime_recovery_probe_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::ClaimRuntimeRecoveryProbeCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.runtime_probe.recovery.claim")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::RuntimeRecoveryProbeClaim { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_refresh_project_experience_consolidation_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::RefreshProjectExperienceConsolidationCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.experience.consolidation.refresh")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentExperienceConsolidationRefresh { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_persist_experience_embedding_consolidation_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::PersistExperienceEmbeddingConsolidationCommand,
    ) -> Result<WriteTicket, String> {
        let deadline =
            validate_typed_writer_task(task, "agent.experience.embedding_cache.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentExperienceEmbeddingCachePersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_agent_arbitration_label_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::SubmitAgentArbitrationLabelCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.arbitration.label.submit")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentArbitrationLabelSubmit { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_persist_agent_action_experiences_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::PersistAgentActionExperiencesCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.action.experiences.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentActionExperiencesPersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_synchronize_navigation_catalog_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::navigation::SynchronizeNavigationCatalogCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "navigation.catalog.sync")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::NavigationCatalogSync { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_delete_project_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::DeleteProjectCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.project.delete")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspaceProjectDelete { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_persist_compiler_check_result_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::compiler_check::PersistCompilerCheckResultCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "compiler.check.result.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CompilerCheckResultPersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_append_compiler_check_audit_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::compiler_check::AppendCompilerCheckAuditCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "compiler.check.audit.append")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CompilerCheckAuditAppend { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_authorize_compiler_check_start_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::compiler_check::AuthorizeCompilerCheckStartCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "compiler.check.authorize_start")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::CompilerCheckAuthorizeStart { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_ingest_knowledge_graph_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::knowledge_graph::IngestKnowledgeGraphCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "knowledge_graph.ingest")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::KnowledgeGraphIngest { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_replan_project_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::adaptive_replanning::ReplanProjectCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "project.plan.replan")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::ProjectPlanReplan { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_fail_dispatch_after_resume_claim_miss_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::FailDispatchAfterResumeClaimMissCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.resume_failure.cleanup")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentResumeFailureCleanup { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_claim_agent_run_resume_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::ClaimAgentRunResumeCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.resume.claim")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRunResumeClaim { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_request_agent_run_cancel_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::RequestAgentRunCancelCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.run.cancel.request")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRunCancelRequest { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_assert_agent_dispatch_lease_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::AssertAgentDispatchLeaseCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.dispatch_lease.assert")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentDispatchLeaseAssert { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_claim_agent_repair_attempt_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::ClaimAgentRepairAttemptCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.repair.attempt.claim")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRepairAttemptClaim { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_record_repair_strategy_outcomes_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::RecordRepairStrategyOutcomesCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.repair.outcomes.record")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRepairOutcomesRecord { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_persist_agent_action_checkpoint_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::PersistAgentActionCheckpointCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.action_checkpoint.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentActionCheckpointPersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_persist_agent_round_plan_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::PersistAgentRoundPlanCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.round_plan.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRoundPlanPersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_append_agent_round_two_actions_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::AppendAgentRoundTwoActionsCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.round_two_actions.append")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRoundTwoActionsAppend { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_set_agent_execution_stage_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::SetAgentExecutionStageCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.execution.stage.set")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentExecutionStageSet { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_persist_agent_role_state_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::agent_execution::PersistAgentRoleStateCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "agent.role_state.persist")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AgentRoleStatePersist { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_report_asset_job_result_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::ReportAssetJobResultCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.job.result.report")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetJobResultReport { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_create_or_retry_asset_promotion_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::CreateOrRetryAssetPromotionCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.promotion.request")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetPromotionRequest { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_upload_asset_artifact_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::UploadAssetArtifactCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.artifact.upload")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetArtifactUpload { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_create_asset_job_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::CreateAssetJobCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.job.create")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetJobCreate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_create_asset_revision_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::CreateAssetRevisionCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.revision.create")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetRevisionCreate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_complete_asset_agent_command_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::CompleteAssetAgentCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.agent.command.complete")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetAgentCommandComplete { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_enroll_asset_agent_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::EnrollAssetAgentCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.agent.enroll")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetAgentEnroll { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_revoke_asset_agent_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::RevokeAssetAgentCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.agent.revoke")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetAgentRevoke { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_claim_asset_job_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::ClaimAssetJobCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.agent.job.claim")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetJobClaim { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_claim_asset_agent_command_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::ClaimAssetAgentCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.agent.command.claim")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetAgentCommandClaim { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_approve_asset_job_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::ApproveAssetJobCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.job.approve")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetJobApprove { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_update_asset_job_priority_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::UpdateAssetJobPriorityCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.job.priority.update")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetJobPriorityUpdate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_cancel_asset_job_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::asset::CancelAssetJobCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "asset.job.cancel")?;
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::AssetJobCancel { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub(crate) async fn submit_patch_batch_create_task(
        &self,
        task: &crate::task_protocol::TaskEnvelope,
        command: crate::workspace::PatchBatchCreateCommand,
    ) -> Result<WriteTicket, String> {
        let deadline = validate_typed_writer_task(task, "workspace.patch_batch.create")?;
        if command.proposals.is_empty()
            || command.proposals.len() > 20
            || command.file_count != command.proposals.len()
            || command.total_bytes > 5 * 1024 * 1024
        {
            return Err("Invalid Patch Batch create command".into());
        }
        let persisted = PersistedRequest {
            request_id: task.task_id.clone(),
            requester: task.requester_id.clone(),
            statements: Vec::new(),
            operation: Some(WriterOperation::WorkspacePatchBatchCreate { command }),
        };
        self.enqueue_persisted_request(persisted, Some(deadline))
            .await
    }

    pub async fn execute(
        &self,
        requester: impl Into<String>,
        statements: Vec<WriteStatement>,
    ) -> Result<WriteResult, String> {
        self.submit(requester, statements).await?.wait().await
    }
}

fn validate_typed_writer_task(
    task: &crate::task_protocol::TaskEnvelope,
    expected_operation: &str,
) -> Result<tokio::time::Instant, String> {
    task.validate()
        .map_err(|error| format!("Invalid SQLite Writer task envelope: {error}"))?;
    if task.task_type != "sqlite_writer"
        || !matches!(
            task.target_id.as_str(),
            "sqlite_writer.agent" | "sqlite_writer.user"
        )
        || task.operation != expected_operation
        || task.status != crate::task_protocol::TaskStatus::Pending
    {
        return Err(format!(
            "Invalid SQLite Writer task contract for {expected_operation}"
        ));
    }
    let now_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
        .as_millis()
        .min(i64::MAX as u128) as i64;
    if task.is_deadline_expired(now_unix_ms) {
        return Err(format!("SQLite task {} deadline has expired", task.task_id));
    }
    Ok(tokio::time::Instant::now()
        + std::time::Duration::from_millis((task.deadline_at_unix_ms - now_unix_ms) as u64))
}

async fn load_pending(pool: &SqlitePool) -> Result<Vec<PersistedRequest>, sqlx::Error> {
    // Restore lease-sensitive operations before background work after a crash.
    // FIFO ordering is preserved within each priority class.
    let rows: Vec<SqliteRow> = sqlx::query(
        "SELECT request_id,requester,statements_json
         FROM crai_write_requests
         WHERE status='queued'
         ORDER BY CASE
             WHEN requester IN (
                 'query-execution-heartbeat',
                 'retrieval-run-persist',
                 'query-execution-failure'
             ) OR requester LIKE '%lease-fencing%' THEN 0
             ELSE 1
         END, sequence",
    )
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            let encoded: String = row.try_get("statements_json")?;
            let mut request: PersistedRequest = serde_json::from_str(&encoded)
                .map_err(|error| sqlx::Error::Decode(Box::new(error)))?;
            request.request_id = row.try_get("request_id")?;
            request.requester = row.try_get("requester")?;
            Ok(request)
        })
        .collect()
}

const SQLITE_CONTENTION_RETRY_LIMIT: usize = 5;

/// Retry a whole durable write transaction only when SQLite guarantees that
/// the failed transaction did not commit. The request journal remains queued
/// until a terminal result is committed with the business writes.
async fn process_request(
    pool: &SqlitePool,
    request: &PersistedRequest,
    timing: &WriterTiming,
) -> Result<WriteResult, String> {
    for attempt in 0..=SQLITE_CONTENTION_RETRY_LIMIT {
        match process_request_once(pool, request, timing).await {
            Ok(result) => return Ok(result),
            Err(error) if error.starts_with("SQLITE_RETRYABLE:") => {
                let detail = error.trim_start_matches("SQLITE_RETRYABLE:").trim();
                if attempt == SQLITE_CONTENTION_RETRY_LIMIT {
                    let failure = format!(
                        "SQLite write request {} exhausted {} contention retries: {}",
                        request.request_id, SQLITE_CONTENTION_RETRY_LIMIT, detail
                    );
                    let mut connection = pool.acquire().await.map_err(|acquire_error| {
                        format!("{failure}; could not persist terminal failure: {acquire_error}")
                    })?;
                    mark_failed(&mut connection, &request.request_id, &failure).await?;
                    return Err(failure);
                }
                let delay_ms = 20u64.saturating_mul(1u64 << attempt.min(4));
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("bounded SQLite contention retry loop always returns")
}

async fn process_request_once(
    pool: &SqlitePool,
    request: &PersistedRequest,
    timing: &WriterTiming,
) -> Result<WriteResult, String> {
    let acquire_started = Instant::now();
    let mut connection = match pool.acquire().await {
        Ok(connection) => connection,
        Err(error) => {
            timing.record_failure(&error);
            let message = format!("SQLite writer connection acquire failed: {error}");
            return if matches!(
                classify_sqlite_error(&error),
                SqliteFailureClass::PoolTimeout | SqliteFailureClass::SqliteBusy
            ) {
                Err(format!("SQLITE_RETRYABLE: {message}"))
            } else {
                Err(message)
            };
        }
    };
    timing.record_acquire(acquire_started.elapsed());
    let transaction_started = Instant::now();
    let mut transaction = match connection.begin().await {
        Ok(transaction) => transaction,
        Err(error) => {
            timing.record_transaction(transaction_started.elapsed());
            timing.record_failure(&error);
            let message = format!("SQLite writer transaction begin failed: {error}");
            return if matches!(
                classify_sqlite_error(&error),
                SqliteFailureClass::PoolTimeout
                    | SqliteFailureClass::SqliteBusy
                    | SqliteFailureClass::SqliteLocked
            ) {
                Err(format!("SQLITE_RETRYABLE: {message}"))
            } else {
                Err(message)
            };
        }
    };
    if let Some(operation) = request.operation.as_ref() {
        let operation_result = match operation {
            WriterOperation::CrossSystemLedgerAppend {
                project_id,
                request: event_request,
                received_at_unix,
            } => crate::cross_system_ledger::append_trusted_event_in_transaction(
                &mut transaction,
                project_id,
                event_request.clone(),
                *received_at_unix,
            ).await,
            WriterOperation::CrossSystemLedgerIngest {
                project_id,
                request: event_request,
                received_at_unix,
            } => async {
                let actor = event_request.actor.as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!(
                        "external:{}",
                        event_request.source.trim().to_ascii_lowercase()
                    ));
                let appended = crate::cross_system_ledger::append_trusted_event_in_transaction(
                    &mut transaction,
                    project_id,
                    event_request.clone(),
                    *received_at_unix,
                ).await?;
                if !appended.get("idempotent_replay").and_then(serde_json::Value::as_bool).unwrap_or(false) {
                    crate::agent_control::record_event_in_transaction_as(
                        &mut transaction,
                        project_id,
                        "cross_system.event_ingested",
                        appended.get("id").and_then(serde_json::Value::as_str),
                        &actor,
                        serde_json::json!({
                            "source": event_request.source,
                            "event_type": event_request.event_type,
                            "external_event_id": event_request.external_event_id,
                            "correlation_id": event_request.correlation_id,
                            "causation_id": appended.get("causation_id"),
                            "event_hash": appended.get("event_hash"),
                            "evidence_count": event_request.evidence_refs.len()
                        }),
                    ).await.map_err(|error| format!("Cross-system ingest audit append failed: {error}"))?;
                }
                Ok(appended)
            }.await,
            WriterOperation::AgentControlGrantCreate { command } =>
                crate::agent_control::apply_grant_create_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentControlGrantRevoke { command } =>
                crate::agent_control::apply_grant_revoke_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentControlPermissionConsume { command } =>
                crate::agent_control::apply_permission_consume_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentControlSystemGrantCreate { command } =>
                crate::agent_control::apply_system_grant_create_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentControlSystemGrantRevoke { command } =>
                crate::agent_control::apply_system_grant_revoke_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentControlSystemPermissionConsume { command } =>
                crate::agent_control::apply_system_permission_consume_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::CognitiveMemoryEvaluatePending { limit } => {
                crate::engineering_intelligence::evaluate_pending_experiences_in_transaction(
                    &mut transaction, *limit
                ).await.map(|evaluated| serde_json::json!({ "evaluated": evaluated }))
                    .map_err(|error| format!("Cognitive lifecycle evaluation failed: {error}"))
            },
            WriterOperation::CognitiveMemoryConsolidate { command } =>
                crate::cognitive_memory::consolidate_memories_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::CognitiveMemoryEvaluateOne { experience_id } =>
                crate::engineering_intelligence::evaluate_memory_lifecycle_in_transaction(
                    &mut transaction, experience_id
                ).await,
            WriterOperation::EngineeringResourceSampleRecord { command } =>
                crate::engineering_intelligence::record_resource_sample_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::EngineeringManualAcceptanceEvidence { command } =>
                crate::engineering_intelligence::attach_manual_acceptance_evidence_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::EngineeringAcceptanceEvidence { command } =>
                crate::engineering_intelligence::attach_acceptance_evidence_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::EngineeringCompletionJudge { command } =>
                crate::engineering_intelligence::run_completion_judge_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::StudioDispatchFailure { command } =>
                crate::studio_workflow::fail_dispatch_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::StudioRecoveryFailure { command } =>
                crate::studio_workflow::fail_recovered_dispatch_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::StudioDagClaim { command } =>
                crate::studio_workflow::claim_ready_tasks_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::CrossSystemProjectionRebuild { project_id } =>
                crate::cross_system_ledger::rebuild_project_projection_in_transaction(
                    &mut transaction, project_id
                ).await,
            WriterOperation::AgentMessagePublish { command } =>
                crate::agent_message_bus::publish_message_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::RuntimeAdmissionAttempt { command } =>
                crate::runtime_manager::runtime_admission_attempt_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchProposalCreate { command } =>
                crate::workspace::create_patch_proposal_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchProposalApprove { command } =>
                crate::workspace::approve_patch_proposal_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchProposalReject { command } =>
                crate::workspace::reject_patch_proposal_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspaceSaveConversation { command } =>
                crate::workspace::save_conversation_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspaceScheduleProjectTask { command } =>
                crate::workspace::schedule_project_task_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspaceRecoverPatchLock { command } =>
                crate::workspace::recover_patch_lock_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchProposalApply { command } =>
                crate::workspace::apply_patch_proposal_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchProposalRollback { command } =>
                crate::workspace::rollback_patch_proposal_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchBatchApprove { command } =>
                crate::workspace::approve_patch_batch_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchBatchApply { command } =>
                crate::workspace::apply_patch_batch_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchBatchRollback { command } =>
                crate::workspace::rollback_patch_batch_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetJobCancel { command } =>
                crate::asset::cancel_asset_job_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetJobPriorityUpdate { command } =>
                crate::asset::update_asset_job_priority_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetJobApprove { command } =>
                crate::asset::approve_asset_job_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetAgentCommandClaim { command } =>
                crate::asset::claim_asset_agent_command_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetJobClaim { command } =>
                crate::asset::claim_asset_job_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetAgentRevoke { command } =>
                crate::asset::revoke_asset_agent_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetAgentCommandComplete { command } =>
                crate::asset::complete_asset_agent_command_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetRevisionCreate { command } =>
                crate::asset::create_asset_revision_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetJobCreate { command } =>
                crate::asset::create_asset_job_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetArtifactUpload { command } =>
                crate::asset::upload_asset_artifact_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetPromotionRequest { command } =>
                crate::asset::create_or_retry_asset_promotion_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AssetJobResultReport { command } =>
                crate::asset::report_asset_job_result_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRoleStatePersist { command } =>
                crate::agent_execution::persist_agent_role_state_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentExecutionStageSet { command } =>
                crate::agent_execution::set_agent_execution_stage_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRoundPlanPersist { command } =>
                crate::agent_execution::persist_agent_round_plan_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRoundTwoActionsAppend { command } =>
                crate::agent_execution::append_agent_round_two_actions_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentActionCheckpointPersist { command } =>
                crate::agent_execution::persist_agent_action_checkpoint_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRepairOutcomesRecord { command } =>
                crate::agent_execution::record_repair_strategy_outcomes_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRepairAttemptClaim { command } =>
                crate::agent_execution::claim_agent_repair_attempt_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentDispatchLeaseAssert { command } =>
                crate::agent_execution::assert_agent_dispatch_lease_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRunResumeClaim { command } =>
                crate::agent_execution::claim_agent_run_resume_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRunCancelRequest { command } =>
                crate::agent_execution::request_agent_run_cancel_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentResumeFailureCleanup { command } =>
                crate::agent_execution::fail_dispatch_after_resume_claim_miss_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRunFeedbackPersist { command } =>
                crate::agent_execution::persist_agent_run_feedback_in_writer_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::AgentRunFinalize { command } =>
                crate::agent_execution::finalize_agent_run_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentRunVerificationAttach { command } =>
                crate::agent_execution::attach_agent_run_verification_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentRoundProgressPersist { command } =>
                crate::agent_execution::update_agent_round_progress_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentDispatchResumeReacquire { command } =>
                crate::agent_execution::reacquire_agent_dispatch_for_resume_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentStaleRunsRecover { command } =>
                crate::agent_execution::recover_stale_agent_runs_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentRunAssetJobCreate { command } =>
                crate::agent_execution::create_agent_run_asset_job_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentRunCreate { command } =>
                crate::agent_execution::create_agent_run_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentRunSpanLink { command } =>
                crate::agent_execution::link_agent_run_span_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::RuntimeProbeHealthPersist { command } =>
                crate::agent_execution::record_runtime_probe_health_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::RuntimeRecoveryProbeClaim { command } =>
                crate::agent_execution::claim_runtime_recovery_probe_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentExperienceConsolidationRefresh { command } =>
                crate::agent_execution::refresh_project_experience_consolidation_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentExperienceEmbeddingCachePersist { command } =>
                crate::agent_execution::persist_experience_embedding_consolidation_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentArbitrationLabelSubmit { command } =>
                crate::agent_execution::submit_agent_arbitration_label_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AgentActionExperiencesPersist { command } =>
                crate::agent_execution::persist_agent_action_experiences_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::NavigationCatalogSync { command } =>
                crate::navigation::synchronize_navigation_catalog_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::WorkspaceProjectDelete { command } =>
                crate::workspace::delete_project_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::CompilerCheckResultPersist { command } =>
                crate::compiler_check::persist_compiler_check_result_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::CompilerCheckAuditAppend { command } =>
                crate::compiler_check::append_compiler_check_audit_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::CompilerCheckAuthorizeStart { command } =>
                crate::compiler_check::authorize_compiler_check_start_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::KnowledgeGraphIngest { command } =>
                crate::knowledge_graph::ingest_knowledge_graph_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::ProjectPlanReplan { command } =>
                crate::adaptive_replanning::replan_project_in_writer_transaction(
                    &mut transaction, command.clone()
                ).await,
            WriterOperation::AssetAgentEnroll { command } =>
                crate::asset::enroll_asset_agent_in_transaction(
                    &mut transaction, command
                ).await,
            WriterOperation::WorkspacePatchBatchCreate { command } =>
                crate::workspace::create_patch_batch_in_transaction(
                    &mut transaction, command
                ).await,
        };
        let event_result = match operation_result {
            Ok(value) => value,
            Err(error) => {
                let normalized_error = error.to_ascii_lowercase();
                let retryable = normalized_error.contains("database is locked")
                    || normalized_error.contains("database table is locked")
                    || normalized_error.contains("database schema is locked")
                    || normalized_error.contains("database is busy")
                    || normalized_error.contains("sqlite_busy")
                    || normalized_error.contains("sqlite_locked");
                let message = format!(
                    "SQLite Writer typed operation {} failed: {error}",
                    request.request_id
                );
                transaction
                    .rollback()
                    .await
                    .map_err(|rollback| format!("{message}; rollback also failed: {rollback}"))?;
                if retryable {
                    return Err(format!("SQLITE_RETRYABLE: {message}"));
                }
                mark_failed(&mut connection, &request.request_id, &message).await?;
                return Err(message);
            }
        };
        let rows_affected = if event_result
            .get("idempotent_replay")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
        {
            0
        } else {
            1
        };
        let result = WriteResult {
            request_id: request.request_id.clone(),
            statements_executed: 1,
            rows_affected,
            last_insert_rowid: 0,
            returned_integer: None,
            returned_text: Some(
                serde_json::to_string(&event_result).map_err(|error| error.to_string())?,
            ),
        };
        let encoded = serde_json::to_string(&result).map_err(|error| error.to_string())?;
        sqlx::query(
            "UPDATE crai_write_requests SET status='completed',statements_json='[]',result_json=?,completed_at_unix=unixepoch() WHERE request_id=? AND status='queued'",
        )
        .bind(encoded)
        .bind(&request.request_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?;
        transaction
            .commit()
            .await
            .map_err(|error| error.to_string())?;
        timing.record_transaction(transaction_started.elapsed());
        return Ok(result);
    }

    let mut rows_affected = 0u64;
    let mut last_insert_rowid = 0i64;
    let mut returned_integer_value = None;
    let mut returned_text_value: Option<String> = None;

    for (statement_index, statement) in request.statements.iter().enumerate() {
        let mut query = sqlx::query(&statement.sql);
        for value in &statement.binds {
            query = match value {
                SqliteValue::Null => query.bind(Option::<String>::None),
                SqliteValue::Integer(value) => query.bind(*value),
                SqliteValue::Real(value) => query.bind(*value),
                SqliteValue::Text(value) => query.bind(value.clone()),
                SqliteValue::Blob(value) => query.bind(value.clone()),
                SqliteValue::PreviousText => match returned_text_value.clone() {
                    Some(value) => query.bind(value),
                    None => {
                        let message = format!(
                            "SQLite write request {} referenced missing prior RETURNING text",
                            request.request_id
                        );
                        transaction.rollback().await.map_err(|rollback| {
                            format!("{message}; rollback also failed: {rollback}")
                        })?;
                        mark_failed(&mut connection, &request.request_id, &message).await?;
                        return Err(message);
                    }
                },
            };
        }
        let query_started = Instant::now();
        let execution = if statement.returning_integer {
            query
                .fetch_one(&mut *transaction)
                .await
                .and_then(|row| row.try_get::<i64, _>(0))
                .map(|value| (1u64, 0i64, Some(value), None))
        } else if statement.returning_text {
            query
                .fetch_one(&mut *transaction)
                .await
                .and_then(|row| row.try_get::<String, _>(0))
                .map(|value| (1u64, 0i64, None, Some(value)))
        } else {
            query.execute(&mut *transaction).await.map(|result| {
                (
                    result.rows_affected(),
                    result.last_insert_rowid(),
                    None,
                    None,
                )
            })
        };
        timing.record_query(query_started.elapsed());
        let (affected, inserted_rowid, returned_integer, returned_text) = match execution {
            Ok(result) => result,
            Err(error) => {
                timing.record_failure(&error);
                let message = format!(
                    "SQLite write request {} failed: {error}",
                    request.request_id
                );
                transaction
                    .rollback()
                    .await
                    .map_err(|rollback| format!("{message}; rollback also failed: {rollback}"))?;
                if matches!(
                    classify_sqlite_error(&error),
                    SqliteFailureClass::PoolTimeout
                        | SqliteFailureClass::SqliteBusy
                        | SqliteFailureClass::SqliteLocked
                ) {
                    return Err(format!("SQLITE_RETRYABLE: {message}"));
                }
                mark_failed(&mut connection, &request.request_id, &message).await?;
                return Err(message);
            }
        };
        if statement
            .expected_rows_affected
            .is_some_and(|expected| affected != expected)
        {
            let expected = statement.expected_rows_affected.unwrap_or_default();
            let message = format!(
                "SQLite write request {} from requester '{}' statement_index={} expected {expected} affected row(s), received {}; transaction rolled back",
                request.request_id,
                request.requester,
                statement_index,
                affected
            );
            transaction
                .rollback()
                .await
                .map_err(|rollback| format!("{message}; rollback also failed: {rollback}"))?;
            mark_failed(&mut connection, &request.request_id, &message).await?;
            return Err(message);
        }
        rows_affected = rows_affected.saturating_add(affected);
        last_insert_rowid = inserted_rowid;
        if returned_integer.is_some() {
            returned_integer_value = returned_integer;
        }
        if returned_text.is_some() {
            returned_text_value = returned_text;
        }
    }

    let result = WriteResult {
        request_id: request.request_id.clone(),
        statements_executed: request.statements.len(),
        rows_affected,
        last_insert_rowid,
        returned_integer: returned_integer_value,
        returned_text: returned_text_value,
    };
    let encoded = serde_json::to_string(&result).map_err(|error| error.to_string())?;
    sqlx::query(
        "UPDATE crai_write_requests SET status='completed',statements_json='[]',result_json=?,completed_at_unix=unixepoch() WHERE request_id=? AND status='queued'",
    )
    .bind(encoded)
    .bind(&request.request_id)
    .execute(&mut *transaction)
    .await
    .map_err(|error| error.to_string())?;
    transaction
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    timing.record_transaction(transaction_started.elapsed());
    Ok(result)
}

async fn prune_terminal_requests(pool: &SqlitePool) -> Result<(), String> {
    sqlx::query(
        "DELETE FROM crai_write_requests
         WHERE status IN ('completed','failed')
           AND (
             completed_at_unix < unixepoch() - 604800
             OR sequence NOT IN (
               SELECT sequence FROM crai_write_requests
               WHERE status IN ('completed','failed')
               ORDER BY sequence DESC LIMIT 10000
             )
           )",
    )
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(())
}

async fn mark_failed(
    connection: &mut SqliteConnection,
    request_id: &str,
    error: &str,
) -> Result<(), String> {
    sqlx::query(
        "UPDATE crai_write_requests SET status='failed',statements_json='[]',error_text=?,completed_at_unix=unixepoch() WHERE request_id=? AND status='queued'",
    )
    .bind(error.chars().take(2048).collect::<String>())
    .bind(request_id)
    .execute(connection)
    .await
    .map_err(|failure| failure.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn queue() -> (SqlitePool, SqliteWriteQueue) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE queue_test(id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let writer = SqliteWriteQueue::start(pool.clone(), "test").await.unwrap();
        (pool, writer)
    }

    fn task_envelope(task_id: &str, deadline_offset_ms: i64) -> crate::task_protocol::TaskEnvelope {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        crate::task_protocol::TaskEnvelope {
            protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.into(),
            task_id: task_id.into(),
            correlation_id: format!("correlation-{task_id}"),
            requester_id: "agent-test".into(),
            target_id: "sqlite:test".into(),
            task_type: "database_write".into(),
            operation: "insert".into(),
            payload: None,
            payload_ref: None,
            status: crate::task_protocol::TaskStatus::Pending,
            created_at_unix_ms: now,
            deadline_at_unix_ms: now.saturating_add(deadline_offset_ms),
            attempt: 1,
            max_attempts: 3,
            lease_owner: None,
            lease_expires_at_unix_ms: None,
            error: None,
            cancel_requested_at_unix_ms: None,
            acknowledged_at_unix_ms: None,
        }
    }

    #[tokio::test]
    async fn durable_admission_batch_is_atomic_and_idempotent() {
        let (pool, writer) = queue().await;
        let first = (
            "batch-first".to_string(),
            "batch-test".to_string(),
            r#"{"request_id":"batch-first","value":"one"}"#.to_string(),
            "intent-one".to_string(),
        );
        let second = (
            "batch-second".to_string(),
            "batch-test".to_string(),
            r#"{"request_id":"batch-second","value":"two"}"#.to_string(),
            "intent-two".to_string(),
        );
        let batch = vec![first.clone(), second.clone()];
        let inserted = persist_admission_batch(&pool, &batch, &WriterTiming::default())
            .await
            .unwrap();
        assert_eq!(inserted, vec![true, true]);

        let repeated = persist_admission_batch(&pool, &batch, &WriterTiming::default())
            .await
            .unwrap();
        assert_eq!(repeated, vec![false, false]);

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM crai_write_requests WHERE request_id IN ('batch-first','batch-second')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 2);

        writer.shutdown().await.unwrap();
        pool.close().await;
    }

    #[test]
    fn writer_lanes_classify_operations_by_priority() {
        assert_eq!(
            writer_lane("query-execution-heartbeat"),
            WriterLane::Critical
        );
        assert_eq!(writer_lane("retrieval-run-persist"), WriterLane::Critical);
        assert_eq!(writer_lane("query-execution-failure"), WriterLane::Critical);
        assert_eq!(
            writer_lane("working-memory-reconcile"),
            WriterLane::Background
        );
        assert_eq!(
            writer_lane("dag-worker-deactivate-idle-schedulers"),
            WriterLane::Background
        );
        assert_eq!(
            writer_lane("agent-message-publish"),
            WriterLane::Interactive
        );
        assert_eq!(writer_lane("knowledge-bulk-import"), WriterLane::Bulk);
    }

    #[test]
    fn writer_lane_capacities_preserve_configured_aggregate() {
        for configured in [0, 1, 2, 3, 4, 5, 8, 64, 256, 4096, 8192] {
            let lanes = writer_lane_capacities(configured);
            let expected = configured.clamp(4, 4096);
            assert!(lanes.iter().all(|capacity| *capacity > 0));
            assert_eq!(lanes.iter().sum::<usize>(), expected);
        }
    }

    #[tokio::test]
    async fn typed_ledger_writer_operation_is_atomic_and_idempotent() {
        let (pool, writer) = queue().await;
        sqlx::raw_sql(
            "CREATE TABLE cross_system_events(
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                source TEXT NOT NULL,
                event_type TEXT NOT NULL,
                external_event_id TEXT NOT NULL,
                correlation_id TEXT,
                actor TEXT NOT NULL,
                occurred_at_unix INTEGER NOT NULL,
                payload_json TEXT NOT NULL,
                evidence_refs_json TEXT NOT NULL,
                previous_hash TEXT,
                event_hash TEXT NOT NULL,
                received_at_unix INTEGER NOT NULL,
                UNIQUE(project_id,source,external_event_id)
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE project_execution_audit(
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
        .execute(&pool)
        .await
        .unwrap();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let event = crate::cross_system_ledger::EventIngestRequest {
            source: "knowledge".into(),
            event_type: "knowledge.query_execution.planned".into(),
            external_event_id: "query-execution-typed-writer".into(),
            correlation_id: Some("parent-typed-writer".into()),
            actor: Some("system:test".into()),
            occurred_at_unix: Some(now),
            payload: serde_json::json!({"query_execution_id":"query-execution-typed-writer"}),
            evidence_refs: vec!["query-execution-typed-writer".into()],
        };

        let mut first_task = task_envelope("ledger-task-first", 60_000);
        first_task.task_type = "sqlite_writer".into();
        first_task.target_id = "sqlite_writer.agent".into();
        first_task.operation = "cross_system_ledger.append".into();
        let first = writer
            .submit_ledger_event_task(&first_task, "project-typed-writer", event.clone(), now)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let first_event: serde_json::Value =
            serde_json::from_str(first.returned_text.as_deref().unwrap()).unwrap();
        assert_eq!(first.rows_affected, 1);
        assert_eq!(first_event["idempotent_replay"], false);

        let mut replay_task = task_envelope("ledger-task-replay", 60_000);
        replay_task.task_type = "sqlite_writer".into();
        replay_task.target_id = "sqlite_writer.agent".into();
        replay_task.operation = "cross_system_ledger.append".into();
        let replay = writer
            .submit_ledger_event_task(&replay_task, "project-typed-writer", event, now)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let replay_event: serde_json::Value =
            serde_json::from_str(replay.returned_text.as_deref().unwrap()).unwrap();
        assert_eq!(replay.rows_affected, 0);
        assert_eq!(replay_event["idempotent_replay"], true);
        assert_eq!(replay_event["id"], first_event["id"]);

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cross_system_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let first_status = writer.status("ledger-task-first").await.unwrap().unwrap();
        assert_eq!(first_status.status, "completed");
        let replay_status = writer.status("ledger-task-replay").await.unwrap().unwrap();
        assert_eq!(replay_status.status, "completed");

        let ingest_event = crate::cross_system_ledger::EventIngestRequest {
            source: "knowledge".into(),
            event_type: "knowledge.retrieval.completed".into(),
            external_event_id: "retrieval-ingest-typed-writer".into(),
            correlation_id: Some("parent-typed-writer".into()),
            actor: Some("system:test-ingest".into()),
            occurred_at_unix: Some(now),
            payload: serde_json::json!({"retrieval_run_id":"retrieval-ingest-typed-writer"}),
            evidence_refs: vec!["retrieval-ingest-typed-writer".into()],
        };
        let mut ingest_task = task_envelope("ledger-ingest-task", 60_000);
        ingest_task.task_type = "sqlite_writer".into();
        ingest_task.target_id = "sqlite_writer.agent".into();
        ingest_task.operation = "cross_system_ledger.ingest".into();
        writer
            .submit_ledger_ingest_task(
                &ingest_task,
                "project-typed-writer",
                ingest_event.clone(),
                now,
            )
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();

        let mut ingest_replay_task = task_envelope("ledger-ingest-replay", 60_000);
        ingest_replay_task.task_type = "sqlite_writer".into();
        ingest_replay_task.target_id = "sqlite_writer.agent".into();
        ingest_replay_task.operation = "cross_system_ledger.ingest".into();
        writer
            .submit_ledger_ingest_task(
                &ingest_replay_task,
                "project-typed-writer",
                ingest_event,
                now,
            )
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();

        let audit_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM project_execution_audit WHERE event_type='cross_system.event_ingested'"
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(
            audit_count, 1,
            "event replay must not append duplicate audit events"
        );
        pool.close().await;
    }

    #[test]
    fn sqlite_failure_classifier_separates_pool_busy_and_locked() {
        assert_eq!(
            classify_sqlite_error(&sqlx::Error::PoolTimedOut),
            SqliteFailureClass::PoolTimeout
        );
        assert_eq!(
            classify_sqlite_failure_code(None, "pool acquire timed out"),
            SqliteFailureClass::Other
        );
        assert_eq!(
            classify_sqlite_failure_code(Some("5"), "database is busy"),
            SqliteFailureClass::SqliteBusy
        );
        assert_eq!(
            classify_sqlite_failure_code(Some("261"), "extended busy code"),
            SqliteFailureClass::SqliteBusy,
            "extended BUSY codes must preserve the primary code"
        );
        assert_eq!(
            classify_sqlite_failure_code(Some("6"), "database table is locked"),
            SqliteFailureClass::SqliteLocked
        );
        assert_eq!(
            classify_sqlite_failure_code(None, "database table is locked"),
            SqliteFailureClass::SqliteLocked,
            "message fallback must test the more specific LOCKED case before generic locked text"
        );
        assert_eq!(
            classify_sqlite_failure_code(Some("SQLITE_LOCKED_SHAREDCACHE"), "shared cache"),
            SqliteFailureClass::SqliteLocked
        );
        assert_eq!(
            classify_sqlite_failure_code(Some("1"), "no such table"),
            SqliteFailureClass::Other
        );
    }

    #[tokio::test]
    async fn task_protocol_submission_uses_task_id_and_enforces_deadline() {
        let (pool, writer) = queue().await;
        let task = task_envelope("protocol-write-1", 30_000);
        let ticket = writer
            .submit_task(
                &task,
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("protocol".into())],
                )],
            )
            .await
            .unwrap();
        assert_eq!(ticket.request_id(), "protocol-write-1");
        ticket.wait().await.unwrap();

        let value: String = sqlx::query_scalar("SELECT value FROM queue_test WHERE id=1")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(value, "protocol");
        let mut expired = task_envelope("protocol-write-expired", 1);
        expired.created_at_unix_ms -= 10_000;
        expired.deadline_at_unix_ms = expired.created_at_unix_ms + 9_999;
        let expired_result = writer
            .submit_task(
                &expired,
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("must-not-write".into())],
                )],
            )
            .await;
        assert!(matches!(expired_result, Err(error) if error.contains("deadline has expired")));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn writer_initializes_application_owned_journal_schema() {
        let (pool, _writer) = queue().await;
        let objects: Vec<(String, String)> = sqlx::query_as(
            "SELECT type, name FROM sqlite_master WHERE name LIKE '%write_requests%' ORDER BY type, name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(objects
            .iter()
            .any(|(kind, name)| { kind == "table" && name == "crai_write_requests" }));
        assert!(objects
            .iter()
            .any(|(kind, name)| { kind == "index" && name == "idx_crai_write_requests_pending" }));
        // SQLite creates an internal sqlite_autoindex_* entry for the
        // journal table's UNIQUE request_id constraint. That is expected and
        // is not an application-owned schema object.
        assert!(!objects.iter().any(|(kind, name)| {
            !name.starts_with("sqlite_autoindex_")
                && name.starts_with("sqlite_")
                && (kind == "table" || kind == "index")
        }));
        pool.close().await;
    }

    #[tokio::test]
    async fn duplicate_request_id_returns_original_result_without_reexecuting() {
        let (pool, writer) = queue().await;
        let statements = vec![WriteStatement::new(
            "INSERT INTO queue_test(value) VALUES(?)",
            vec![SqliteValue::Text("exactly-once".into())],
        )];
        let first = writer
            .submit_with_request_id("stable-request-1", "retry-test", statements.clone())
            .await
            .unwrap();
        let first_result = first.wait().await.unwrap();
        let duplicate = writer
            .submit_with_request_id("stable-request-1", "retry-test", statements)
            .await
            .unwrap();
        let duplicate_result = duplicate.wait().await.unwrap();

        assert_eq!(first_result.request_id, duplicate_result.request_id);
        assert_eq!(first_result.rows_affected, duplicate_result.rows_affected);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            count, 1,
            "a duplicate request ID must not execute its SQL twice"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn duplicate_request_id_rejects_a_different_write_intent() {
        let (pool, writer) = queue().await;
        let first = writer
            .submit_with_request_id(
                "stable-request-conflict",
                "retry-test",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("original-intent".into())],
                )],
            )
            .await
            .unwrap();
        first.wait().await.unwrap();

        let conflicting = writer
            .submit_with_request_id(
                "stable-request-conflict",
                "retry-test",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("different-intent".into())],
                )],
            )
            .await
            .unwrap();
        let error = conflicting.wait().await.unwrap_err();
        assert!(error.contains("different write intent"));

        let values: Vec<String> = sqlx::query_scalar("SELECT value FROM queue_test ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(values, vec!["original-intent"]);
        pool.close().await;
    }

    #[tokio::test]
    async fn startup_recovers_durable_queued_requests() {
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE queue_test(id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"
            CREATE TABLE crai_write_requests (
                sequence INTEGER PRIMARY KEY AUTOINCREMENT,
                request_id TEXT NOT NULL UNIQUE,
                requester TEXT NOT NULL,
                statements_json TEXT NOT NULL,
                status TEXT NOT NULL CHECK(status IN ('queued','completed','failed')),
                result_json TEXT,
                error_text TEXT,
                created_at_unix INTEGER NOT NULL DEFAULT (unixepoch()),
                completed_at_unix INTEGER
            );
            CREATE INDEX idx_crai_write_requests_pending
                ON crai_write_requests(status, sequence);
            "#,
        )
        .execute(&pool)
        .await
        .unwrap();

        let request_id = Uuid::new_v4().to_string();
        let persisted = PersistedRequest {
            request_id: request_id.clone(),
            requester: "crash-recovery-test".into(),
            statements: vec![WriteStatement::new(
                "INSERT INTO queue_test(value) VALUES(?)",
                vec![SqliteValue::Text("recovered".into())],
            )],
            operation: None,
        };
        sqlx::query(
            "INSERT INTO crai_write_requests(request_id,requester,statements_json,status) VALUES(?,?,?,'queued')",
        )
        .bind(&request_id)
        .bind(&persisted.requester)
        .bind(serde_json::to_string(&persisted).unwrap())
        .execute(&pool)
        .await
        .unwrap();

        let writer = SqliteWriteQueue::start(pool.clone(), "recovery-test")
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if let Some(status) = writer.status(&request_id).await.unwrap() {
                if status.status == "completed" {
                    break;
                }
                assert_ne!(
                    status.status, "failed",
                    "recovered request failed: {:?}",
                    status.error
                );
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "queued request was not recovered"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let value: String = sqlx::query_scalar("SELECT value FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(value, "recovered");
        pool.close().await;
    }

    #[tokio::test]
    async fn queued_writes_wait_for_direct_transaction_guard() {
        let (pool, writer) = queue().await;
        let guard = writer.lock_transaction().await;
        let ticket = writer
            .submit(
                "guard-coordination",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("after-guard".into())],
                )],
            )
            .await
            .unwrap();

        let status = writer.status(ticket.request_id()).await.unwrap().unwrap();
        assert_eq!(status.status, "queued");
        let request_id = ticket.request_id().to_owned();
        drop(guard);
        ticket.wait().await.unwrap();

        let status = writer.status(&request_id).await.unwrap().unwrap();
        assert_eq!(status.status, "completed");
        pool.close().await;
    }

    #[tokio::test]
    async fn requests_are_processed_in_fifo_admission_order() {
        let (pool, writer) = queue().await;
        let mut tickets = Vec::new();
        for value in ["first", "second", "third"] {
            tickets.push(
                writer
                    .submit(
                        "fifo-test",
                        vec![WriteStatement::new(
                            "INSERT INTO queue_test(value) VALUES(?)",
                            vec![SqliteValue::Text(value.into())],
                        )],
                    )
                    .await
                    .unwrap(),
            );
        }
        for ticket in tickets {
            ticket.wait().await.unwrap();
        }
        let values: Vec<String> = sqlx::query_scalar("SELECT value FROM queue_test ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(values, vec!["first", "second", "third"]);
        pool.close().await;
    }

    #[tokio::test]
    async fn multi_statement_failure_rolls_back_and_status_is_queryable() {
        let (pool, writer) = queue().await;
        let ticket = writer
            .submit(
                "atomicity-test",
                vec![
                    WriteStatement::new(
                        "INSERT INTO queue_test(value) VALUES(?)",
                        vec![SqliteValue::Text("must-rollback".into())],
                    ),
                    WriteStatement::new(
                        "INSERT INTO missing_table(value) VALUES(?)",
                        vec![SqliteValue::Text("failure".into())],
                    ),
                ],
            )
            .await
            .unwrap();
        let request_id = ticket.request_id().to_owned();
        assert!(ticket.wait().await.is_err());

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "the whole request must roll back atomically");

        let status = writer.status(&request_id).await.unwrap().unwrap();
        assert_eq!(status.status, "failed");
        assert!(status.error.is_some());
        pool.close().await;
    }

    #[tokio::test]
    async fn writer_returns_integer_from_returning_statement() {
        let (pool, writer) = queue().await;
        let result = writer
            .execute(
                "returning-test",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?) RETURNING id",
                    vec![SqliteValue::Text("generated-id".into())],
                )
                .returning_integer()
                .expect_rows_affected(1)],
            )
            .await
            .unwrap();
        assert_eq!(result.returned_integer, Some(1));
        assert_eq!(result.rows_affected, 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn writer_chains_returned_text_inside_one_atomic_transaction() {
        let (pool, writer) = queue().await;
        sqlx::query(
            "CREATE TABLE writer_chain_sources(id TEXT PRIMARY KEY, canonical_url TEXT UNIQUE)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("CREATE TABLE writer_chain_versions(id TEXT PRIMARY KEY, source_id TEXT NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();

        let result = writer
            .execute(
                "chained-returning-text",
                vec![
                    WriteStatement::new(
                        "INSERT INTO writer_chain_sources(id,canonical_url) VALUES(?,?) ON CONFLICT(canonical_url) DO UPDATE SET canonical_url=excluded.canonical_url RETURNING id",
                        vec![
                            SqliteValue::Text("source-1".into()),
                            SqliteValue::Text("https://example.test/source".into()),
                        ],
                    )
                    .returning_text(),
                    WriteStatement::new(
                        "INSERT INTO writer_chain_versions(id,source_id,payload) VALUES(?,?,?) RETURNING source_id || '|' || id",
                        vec![
                            SqliteValue::Text("version-1".into()),
                            SqliteValue::PreviousText,
                            SqliteValue::Text("archived".into()),
                        ],
                    )
                    .returning_text()
                    .expect_rows_affected(1),
                ],
            )
            .await
            .unwrap();

        assert_eq!(result.returned_text.as_deref(), Some("source-1|version-1"));
        let source_id: String =
            sqlx::query_scalar("SELECT source_id FROM writer_chain_versions WHERE id='version-1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(source_id, "source-1");
        pool.close().await;
    }

    #[tokio::test]
    async fn metrics_report_queue_and_pool_pressure_without_sql_payloads() {
        let (pool, writer) = queue().await;
        writer
            .execute(
                "metrics-success",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("visible".into())],
                )],
            )
            .await
            .unwrap();
        let failed = writer
            .execute(
                "metrics-failure",
                vec![WriteStatement::new(
                    "INSERT INTO missing_table(value) VALUES(?)",
                    vec![SqliteValue::Text("not-visible".into())],
                )],
            )
            .await;
        assert!(failed.is_err());

        let metrics = writer.metrics().await.unwrap();
        assert_eq!(metrics.database_name, "test");
        assert_eq!(metrics.queued_requests, 0);
        assert_eq!(metrics.completed_requests, 1);
        assert_eq!(metrics.failed_requests, 1);
        assert_eq!(metrics.queue_capacity, DEFAULT_QUEUE_CAPACITY);
        assert!(metrics.queue_available_slots <= metrics.queue_capacity);
        assert!(metrics.pool_max_connections >= 1);
        pool.close().await;
    }

    #[tokio::test]
    async fn completed_request_idempotency_survives_payload_discard() {
        let (pool, writer) = queue().await;
        let request_id = "stable-intent-retry";
        let statements = vec![WriteStatement::new(
            "INSERT INTO queue_test(value) VALUES(?)",
            vec![SqliteValue::Text("exactly-once".into())],
        )];
        let first = writer
            .submit_with_request_id(request_id, "idempotency-test", statements.clone())
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        let replay = writer
            .submit_with_request_id(request_id, "idempotency-test", statements)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();

        assert_eq!(first.request_id, replay.request_id);
        assert_eq!(first.rows_affected, replay.rows_affected);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            count, 1,
            "a replayed durable request must not execute twice"
        );
        let stored_payload: String = sqlx::query_scalar(
            "SELECT statements_json FROM crai_write_requests WHERE request_id=?",
        )
        .bind(request_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored_payload, "[]", "executed SQL body remains discarded");
        let fingerprint: Option<String> =
            sqlx::query_scalar("SELECT intent_sha256 FROM crai_write_requests WHERE request_id=?")
                .bind(request_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(fingerprint.is_some_and(|value| value.len() == 64));
        pool.close().await;
    }

    #[tokio::test]
    async fn completed_request_status_survives_ticket_consumption() {
        let (pool, writer) = queue().await;
        let ticket = writer
            .submit(
                "status-test",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("durable".into())],
                )],
            )
            .await
            .unwrap();
        let request_id = ticket.request_id().to_owned();
        ticket.wait().await.unwrap();

        let status = writer.status(&request_id).await.unwrap().unwrap();
        assert_eq!(status.status, "completed");
        assert_eq!(status.result.unwrap().rows_affected, 1);
        let stored_payload: String = sqlx::query_scalar(
            "SELECT statements_json FROM crai_write_requests WHERE request_id=?",
        )
        .bind(&request_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            stored_payload, "[]",
            "executed SQL payload must be discarded"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn expected_row_count_mismatch_rolls_back_request() {
        let (pool, writer) = queue().await;
        let failed = writer
            .execute(
                "row-count-guard",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("guarded".into())],
                )
                .expect_rows_affected(2)],
            )
            .await;
        assert!(failed.unwrap_err().contains("expected 2 affected row(s)"));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        pool.close().await;
    }

    #[tokio::test]
    async fn failed_request_is_reported_and_does_not_stop_later_requests() {
        let (pool, writer) = queue().await;
        let failed = writer
            .execute(
                "failure-test",
                vec![WriteStatement::new(
                    "INSERT INTO missing_table(value) VALUES(?)",
                    vec![SqliteValue::Text("bad".into())],
                )],
            )
            .await;
        assert!(failed.is_err());

        writer
            .execute(
                "failure-test",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("after-error".into())],
                )],
            )
            .await
            .unwrap();

        let value: String = sqlx::query_scalar("SELECT value FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(value, "after-error");
        let status: String =
            sqlx::query_scalar("SELECT status FROM crai_write_requests ORDER BY sequence LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status, "failed");
        pool.close().await;
    }

    #[tokio::test]
    async fn caller_owned_request_id_survives_waiter_cancellation() {
        let (pool, writer) = queue().await;
        let request_id = "caller-owned-request-1".to_string();
        let guard = writer.lock_transaction().await;
        let ticket = writer
            .submit_with_request_id(
                request_id.clone(),
                "cancellation-test",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("durable-after-cancel".into())],
                )],
            )
            .await
            .unwrap();

        assert_eq!(ticket.request_id(), request_id);
        drop(ticket);

        let queued = writer.status(&request_id).await.unwrap().unwrap();
        assert_eq!(queued.status, "queued");
        drop(guard);

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            let status = writer.status(&request_id).await.unwrap().unwrap();
            if status.status == "completed" {
                break;
            }
            assert_ne!(
                status.status, "failed",
                "request failed: {:?}",
                status.error
            );
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let value: String = sqlx::query_scalar("SELECT value FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(value, "durable-after-cancel");
        pool.close().await;
    }

    #[tokio::test]
    async fn transient_external_write_lock_is_retried_without_duplicate_execution() {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode};
        use std::time::Duration;

        let path =
            std::env::temp_dir().join(format!("crai-sqlite-contention-{}.db", Uuid::new_v4()));
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_millis(40));
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options.clone())
            .await
            .unwrap();
        let blocker_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE queue_test(id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let writer = SqliteWriteQueue::start(pool.clone(), "contention-test")
            .await
            .unwrap();

        // Hold the writer serialization guard so the request journal can be
        // admitted before a second process-like pool takes SQLite's write lock.
        let writer_guard = writer.lock_transaction().await;
        let ticket = writer
            .submit(
                "contention-retry-test",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("once".into())],
                )],
            )
            .await
            .unwrap();
        let mut blocker = blocker_pool.begin().await.unwrap();
        sqlx::query("INSERT INTO queue_test(value) VALUES('blocker')")
            .execute(&mut *blocker)
            .await
            .unwrap();
        drop(writer_guard);

        tokio::time::sleep(Duration::from_millis(180)).await;
        blocker.commit().await.unwrap();

        tokio::time::timeout(Duration::from_secs(3), ticket.wait())
            .await
            .expect("writer should recover after external lock is released")
            .unwrap();
        let metrics = writer.metrics().await.unwrap();
        assert!(
            metrics.sqlite_busy_errors > 0,
            "the test must observe at least one real SQLite BUSY retry"
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue_test WHERE value='once'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1, "retry must not duplicate the committed write");

        writer.shutdown().await.unwrap();
        pool.close().await;
        blocker_pool.close().await;
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
    }

    #[tokio::test]
    async fn shutdown_stops_admission_drains_queue_and_checkpoints_wal() {
        let (pool, writer) = queue().await;
        let mut tickets = Vec::new();
        for index in 0..8 {
            tickets.push(
                writer
                    .submit(
                        "shutdown-drain",
                        vec![WriteStatement::new(
                            "INSERT INTO queue_test(value) VALUES(?)",
                            vec![SqliteValue::Text(format!("shutdown-{index}"))],
                        )],
                    )
                    .await
                    .unwrap(),
            );
        }

        let checkpoint = writer.shutdown().await.unwrap();
        assert_eq!(checkpoint.0, 0);
        for ticket in tickets {
            ticket.wait().await.unwrap();
        }

        let rejected = writer
            .execute(
                "after-shutdown",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("must-not-write".into())],
                )],
            )
            .await;
        assert!(rejected.is_err());

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 8);
        pool.close().await;
    }

    #[tokio::test]
    async fn concurrent_writer_soak_preserves_successes_after_injected_failures() {
        let (pool, writer) = queue().await;
        let producer_count = 8usize;
        let requests_per_producer = 30usize;
        let mut producers = Vec::with_capacity(producer_count);

        for producer in 0..producer_count {
            let writer = writer.clone();
            producers.push(tokio::spawn(async move {
                let mut successful = 0usize;
                let mut failed = 0usize;
                for sequence in 0..requests_per_producer {
                    let request = if sequence % 11 == 0 {
                        writer
                            .execute(
                                "concurrent-soak-injected-failure",
                                vec![WriteStatement::new(
                                    "INSERT INTO missing_soak_table(value) VALUES(?)",
                                    vec![SqliteValue::Text(format!("{producer}:{sequence}"))],
                                )],
                            )
                            .await
                    } else {
                        writer
                            .execute(
                                "concurrent-soak-success",
                                vec![WriteStatement::new(
                                    "INSERT INTO queue_test(value) VALUES(?)",
                                    vec![SqliteValue::Text(format!("{producer}:{sequence}"))],
                                )],
                            )
                            .await
                    };
                    match request {
                        Ok(_) => successful += 1,
                        Err(_) if sequence % 11 == 0 => failed += 1,
                        Err(error) => panic!("unexpected concurrent writer failure: {error}"),
                    }
                }
                (successful, failed)
            }));
        }

        let mut successful = 0usize;
        let mut failed = 0usize;
        for producer in producers {
            let (producer_successful, producer_failed) = producer.await.unwrap();
            successful += producer_successful;
            failed += producer_failed;
        }

        let expected_failures = producer_count * 3;
        let expected_successes = producer_count * (requests_per_producer - 3);
        assert_eq!(failed, expected_failures);
        assert_eq!(successful, expected_successes);

        let persisted_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM queue_test")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(persisted_rows, expected_successes as i64);

        let metrics = writer.metrics().await.unwrap();
        assert_eq!(metrics.completed_requests, expected_successes as i64);
        assert_eq!(metrics.failed_requests, expected_failures as i64);
        assert_eq!(
            metrics.completed_requests + metrics.failed_requests,
            (producer_count * requests_per_producer) as i64,
            "every admitted request must reach a terminal state"
        );
        pool.close().await;
    }

    /// Manually run the long-duration SQLite load/recovery harness on Windows with:
    /// CRAI_RUN_LONG_SQLITE_SOAK=1 and optional CRAI_SQLITE_SOAK_DURATION_SECS.
    #[tokio::test]
    #[ignore = "long-running Windows soak harness; run after implementation is complete"]
    async fn long_duration_bounded_writer_soak_survives_restart_and_injected_failures() {
        assert_eq!(
            std::env::var("CRAI_RUN_LONG_SQLITE_SOAK").as_deref(),
            Ok("1"),
            "set CRAI_RUN_LONG_SQLITE_SOAK=1 before running this ignored soak test"
        );
        let duration_secs = std::env::var("CRAI_SQLITE_SOAK_DURATION_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(600)
            .clamp(60, 86_400);
        let path = std::env::temp_dir().join(format!("crai-writer-soak-{}.db", Uuid::new_v4()));
        let phase_duration = std::time::Duration::from_secs(duration_secs.div_ceil(2));
        let mut expected_rows = 0i64;
        let mut total_failures = 0usize;

        for phase in 0..2 {
            let options = sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                .busy_timeout(std::time::Duration::from_secs(5));
            let pool = SqlitePoolOptions::new()
                .max_connections(8)
                .acquire_timeout(std::time::Duration::from_secs(10))
                .connect_with(options)
                .await
                .unwrap();
            if phase == 0 {
                sqlx::query("CREATE TABLE soak_rows(id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let writer = SqliteWriteQueue::start_with_capacity(
                pool.clone(),
                format!("long-soak-{phase}"),
                8,
            )
            .await
            .unwrap();
            let deadline = tokio::time::Instant::now() + phase_duration;
            let mut producers = Vec::new();
            for producer in 0..16usize {
                let writer = writer.clone();
                producers.push(tokio::spawn(async move {
                    let mut sequence = 0usize;
                    let mut inserted = 0usize;
                    let mut failures = 0usize;
                    while tokio::time::Instant::now() < deadline {
                        let inject_failure = sequence.is_multiple_of(31);
                        let (sql, value) = if inject_failure {
                            (
                                "INSERT INTO missing_soak_table(value) VALUES(?)",
                                format!("{phase}:{producer}:{sequence}"),
                            )
                        } else {
                            (
                                "INSERT INTO soak_rows(value) VALUES(?)",
                                format!("{phase}:{producer}:{sequence}"),
                            )
                        };
                        let result = writer
                            .execute(
                                format!("long-soak-{phase}-{producer}"),
                                vec![WriteStatement::new(sql, vec![SqliteValue::Text(value)])],
                            )
                            .await;
                        match (inject_failure, result) {
                            (false, Ok(_)) => inserted += 1,
                            (true, Err(_)) => failures += 1,
                            (_, Err(error)) => panic!("unexpected long-soak failure: {error}"),
                            (true, Ok(_)) => panic!("injected invalid SQL unexpectedly succeeded"),
                        }
                        sequence += 1;
                    }
                    (inserted, failures)
                }));
            }

            let mut phase_inserted = 0usize;
            let mut phase_failures = 0usize;
            for producer in producers {
                let (inserted, failures) = producer.await.unwrap();
                phase_inserted += inserted;
                phase_failures += failures;
            }
            expected_rows += phase_inserted as i64;
            total_failures += phase_failures;

            let actual_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM soak_rows")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(actual_rows, expected_rows);
            let metrics = writer.metrics().await.unwrap();
            assert_eq!(metrics.queue_capacity, 8);
            assert!(metrics.queue_available_slots <= metrics.queue_capacity);
            assert!(metrics.completed_requests >= phase_inserted as i64);

            writer.shutdown().await.unwrap();
            pool.close().await;
        }

        assert!(
            total_failures > 0,
            "the soak must exercise injected write failures"
        );
        for suffix in ["", "-wal", "-shm"] {
            let file = std::path::PathBuf::from(format!("{}{suffix}", path.display()));
            let _ = std::fs::remove_file(file);
        }
    }

    #[tokio::test]
    async fn bounded_queue_applies_backpressure_without_dropping_requests() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE queue_test(id INTEGER PRIMARY KEY, value TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let writer = SqliteWriteQueue::start_with_capacity(pool.clone(), "bounded-test", 1)
            .await
            .unwrap();

        let guard = writer.lock_transaction().await;
        let first = writer
            .submit_with_request_id(
                "bounded-1",
                "backpressure-test",
                vec![WriteStatement::new(
                    "INSERT INTO queue_test(value) VALUES(?)",
                    vec![SqliteValue::Text("first".into())],
                )],
            )
            .await
            .unwrap();

        let second_writer = writer.clone();
        let second = tokio::spawn(async move {
            second_writer
                .execute(
                    "backpressure-test",
                    vec![WriteStatement::new(
                        "INSERT INTO queue_test(value) VALUES(?)",
                        vec![SqliteValue::Text("second".into())],
                    )],
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !second.is_finished(),
            "second request should wait for the worker"
        );

        let third_writer = writer.clone();
        let third = tokio::spawn(async move {
            third_writer
                .execute(
                    "backpressure-test",
                    vec![WriteStatement::new(
                        "INSERT INTO queue_test(value) VALUES(?)",
                        vec![SqliteValue::Text("third".into())],
                    )],
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(
            !third.is_finished(),
            "full bounded queue must apply backpressure"
        );

        drop(guard);
        first.wait().await.unwrap();
        second.await.unwrap().unwrap();
        third.await.unwrap().unwrap();

        let values: Vec<String> = sqlx::query_scalar("SELECT value FROM queue_test ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(values, vec!["first", "second", "third"]);
        pool.close().await;
    }
}
