use serde_json::Value;
#[cfg(test)]
use sqlx::Connection;
use sqlx::SqlitePool;
use std::time::Duration;
use tokio::time::{interval, MissedTickBehavior};

pub async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    // Keep the expiry columns compatible with existing User DB files.
    // Queued writes enforce byte budgets and an explicit execution TTL.
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS working_memory_entries (
            run_id TEXT PRIMARY KEY,
            session_id TEXT,
            context_json TEXT NOT NULL,
            context_bytes INTEGER NOT NULL CHECK(context_bytes >= 0),
            created_at_unix INTEGER NOT NULL,
            expires_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_working_memory_session
            ON working_memory_entries(session_id, created_at_unix DESC);
        CREATE TABLE IF NOT EXISTS working_memory_retrieval_items (
            run_id TEXT NOT NULL REFERENCES working_memory_entries(run_id) ON DELETE CASCADE,
            source_kind TEXT NOT NULL,
            source_id TEXT NOT NULL,
            content TEXT NOT NULL,
            metadata_json TEXT NOT NULL DEFAULT '{}',
            content_bytes INTEGER NOT NULL CHECK(content_bytes >= 0),
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            PRIMARY KEY(run_id, source_kind, source_id)
        );
        CREATE INDEX IF NOT EXISTS idx_working_memory_retrieval_run
            ON working_memory_retrieval_items(run_id, created_at);
        DROP INDEX IF EXISTS idx_working_memory_expiry;
        "#,
    )
    .execute(pool)
    .await?;

    // Upgrade previously non-expiring Working Memory rows to the configured
    // TTL without touching their payloads or durable Knowledge records.
    sqlx::query(
        "UPDATE working_memory_entries
         SET expires_at_unix = created_at_unix + ?
         WHERE expires_at_unix = ?",
    )
    .bind(working_memory_ttl_seconds())
    .bind(i64::MAX)
    .execute(pool)
    .await?;

    Ok(())
}

#[cfg(test)]
pub async fn store_context(
    pool: SqlitePool,
    run_id: String,
    session_id: Option<String>,
    context: Value,
) -> Result<(), String> {
    let encoded = serde_json::to_string(&context).map_err(|error| error.to_string())?;
    let encoded_bytes = i64::try_from(encoded.len())
        .map_err(|_| "Working Memory context size exceeds SQLite integer range".to_string())?;
    let now = unix_time();
    let mut connection = pool.acquire().await.map_err(|error| error.to_string())?;
    sqlx::query(
        r#"
        INSERT INTO working_memory_entries
            (run_id, session_id, context_json, context_bytes, created_at_unix, expires_at_unix)
        VALUES (?, ?, ?, ?, ?, ?)
        ON CONFLICT(run_id) DO UPDATE SET
            session_id=excluded.session_id,
            context_json=excluded.context_json,
            context_bytes=excluded.context_bytes,
            expires_at_unix=excluded.expires_at_unix
        "#,
    )
    .bind(run_id)
    .bind(session_id)
    .bind(encoded)
    .bind(encoded_bytes)
    .bind(now)
    .bind(now.saturating_add(working_memory_ttl_seconds()))
    .execute(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;
    Ok(())
}

/// Hard byte budgets for ephemeral Working Memory. The global limit covers
/// context plus retrieved evidence; the per-run limit is the cache/workspace cap.
#[derive(Debug, Clone, Copy)]
struct WorkingMemoryBudget {
    global_bytes: i64,
    per_run_bytes: i64,
}

fn working_memory_ttl_seconds() -> i64 {
    std::env::var("CRAI_WORKING_MEMORY_TTL_SECS")
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| (60..=604_800).contains(value))
        .unwrap_or(6 * 60 * 60)
}

impl WorkingMemoryBudget {
    fn from_environment() -> Self {
        fn configured(name: &str, default: i64) -> i64 {
            std::env::var(name)
                .ok()
                .and_then(|value| value.parse::<i64>().ok())
                .filter(|value| *value > 0)
                .unwrap_or(default)
        }

        Self {
            global_bytes: configured("CRAI_WORKING_MEMORY_GLOBAL_BYTES", 256 * 1024 * 1024),
            per_run_bytes: configured("CRAI_WORKING_MEMORY_RUN_BYTES", 16 * 1024 * 1024),
        }
    }
}

#[cfg(test)]
async fn store_context_queued_with_budget(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    run_id: String,
    session_id: Option<String>,
    context: Value,
    budget: WorkingMemoryBudget,
) -> Result<(), String> {
    let encoded = serde_json::to_string(&context).map_err(|error| error.to_string())?;
    let encoded_bytes = i64::try_from(encoded.len())
        .map_err(|_| "Working Memory context size exceeds SQLite integer range".to_string())?;
    let now = unix_time();
    let result = writer
        .execute(
            "working-memory-store-context",
            vec![crate::sqlite_writer::WriteStatement::new(
                r#"INSERT INTO working_memory_entries
                   (run_id,session_id,context_json,context_bytes,created_at_unix,expires_at_unix)
                   SELECT ?,?,?,?,?,?
                   WHERE ? <= ?
                     AND (
                       COALESCE((SELECT SUM(content_bytes) FROM working_memory_retrieval_items WHERE run_id=?),0)
                       + ? <= ?
                     )
                     AND (
                       (SELECT COALESCE(SUM(context_bytes),0) FROM working_memory_entries)
                       + (SELECT COALESCE(SUM(content_bytes),0) FROM working_memory_retrieval_items)
                       - COALESCE((SELECT context_bytes FROM working_memory_entries WHERE run_id=?),0)
                       + ? <= ?
                     )
                   ON CONFLICT(run_id) DO UPDATE SET
                     session_id=excluded.session_id,
                     context_json=excluded.context_json,
                     context_bytes=excluded.context_bytes,
                     expires_at_unix=excluded.expires_at_unix"#,
                vec![
                    crate::sqlite_writer::SqliteValue::Text(run_id.clone()),
                    session_id.map(crate::sqlite_writer::SqliteValue::Text).unwrap_or(crate::sqlite_writer::SqliteValue::Null),
                    crate::sqlite_writer::SqliteValue::Text(encoded),
                    crate::sqlite_writer::SqliteValue::Integer(encoded_bytes),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                    crate::sqlite_writer::SqliteValue::Integer(
                        now.saturating_add(working_memory_ttl_seconds()),
                    ),
                    crate::sqlite_writer::SqliteValue::Integer(encoded_bytes),
                    crate::sqlite_writer::SqliteValue::Integer(budget.per_run_bytes),
                    crate::sqlite_writer::SqliteValue::Text(run_id.clone()),
                    crate::sqlite_writer::SqliteValue::Integer(encoded_bytes),
                    crate::sqlite_writer::SqliteValue::Integer(budget.per_run_bytes),
                    crate::sqlite_writer::SqliteValue::Text(run_id),
                    crate::sqlite_writer::SqliteValue::Integer(encoded_bytes),
                    crate::sqlite_writer::SqliteValue::Integer(budget.global_bytes),
                ],
            )],
        )
        .await?;
    if result.rows_affected != 1 {
        return Err(format!(
            "Working Memory budget exceeded (global={} bytes, per-run={} bytes)",
            budget.global_bytes, budget.per_run_bytes
        ));
    }
    Ok(())
}

/// Persist the ephemeral QueryExecution context in the User PostgreSQL domain.
pub async fn store_context_postgres(
    pool: &sqlx::PgPool,
    run_id: &str,
    session_id: Option<&str>,
    context: &Value,
) -> Result<(), String> {
    let encoded = serde_json::to_string(context).map_err(|e| e.to_string())?;
    let bytes = i64::try_from(encoded.len())
        .map_err(|_| "Working Memory context size exceeds PostgreSQL integer range".to_owned())?;
    let now = unix_time();
    let budget = WorkingMemoryBudget::from_environment();
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('crai-working-memory-global-budget'))")
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    let retrieval_bytes:i64=sqlx::query_scalar("SELECT COALESCE(SUM(content_bytes),0) FROM user_domain.working_memory_retrieval_items WHERE run_id=$1")
        .bind(run_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let old_context: i64 = sqlx::query_scalar(
        "SELECT COALESCE(context_bytes,0) FROM user_domain.working_memory_entries WHERE run_id=$1",
    )
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?
    .unwrap_or(0);
    if bytes.saturating_add(retrieval_bytes) > budget.per_run_bytes {
        return Err(format!(
            "Working Memory per-run budget exceeded (limit={} bytes)",
            budget.per_run_bytes
        ));
    }
    let global_context: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(context_bytes),0) FROM user_domain.working_memory_entries",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let global_retrieval: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(content_bytes),0) FROM user_domain.working_memory_retrieval_items",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if global_context
        .saturating_add(global_retrieval)
        .saturating_sub(old_context)
        .saturating_add(bytes)
        > budget.global_bytes
    {
        return Err(format!(
            "Working Memory global budget exceeded (limit={} bytes)",
            budget.global_bytes
        ));
    }
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM evidence.query_executions WHERE id=$1)")
            .bind(run_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    if !exists {
        return Err("Working Memory QueryExecution does not exist".into());
    }
    sqlx::query("INSERT INTO user_domain.working_memory_entries(run_id,session_id,context_json,context_bytes,created_at_unix,expires_at_unix) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(run_id) DO UPDATE SET session_id=EXCLUDED.session_id,context_json=EXCLUDED.context_json,context_bytes=EXCLUDED.context_bytes,expires_at_unix=EXCLUDED.expires_at_unix")
        .bind(run_id).bind(session_id).bind(serde_json::from_str::<Value>(&encoded).map_err(|e|e.to_string())?)
        .bind(bytes).bind(now).bind(now.saturating_add(working_memory_ttl_seconds()))
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(())
}

/// A retrieval result retained only for the lifetime of one QueryExecution.
/// The durable source remains the Knowledge Generation or Archive Catalog.
#[derive(Debug, Clone)]
pub struct RetrievalMemoryItem {
    pub source_kind: String,
    pub source_id: String,
    pub content: String,
    pub metadata: Value,
}

/// Attach retrieved evidence to the owning Working Memory run. The composite
/// key makes retries idempotent, while the FK guarantees release_run removes
/// every temporary evidence row for exactly that QueryExecution.
#[cfg(test)]
pub async fn store_retrieval_items(
    pool: SqlitePool,
    run_id: String,
    items: Vec<RetrievalMemoryItem>,
) -> Result<usize, String> {
    if items.is_empty() {
        return Ok(0);
    }

    let mut tx_connection = pool.acquire().await.map_err(|error| error.to_string())?;
    let mut tx = (*tx_connection)
        .begin()
        .await
        .map_err(|error| error.to_string())?;
    let mut stored = 0usize;

    for item in items {
        if item.source_kind.trim().is_empty() || item.source_id.trim().is_empty() {
            return Err("Working Memory retrieval items require source_kind and source_id".into());
        }

        let metadata_json =
            serde_json::to_string(&item.metadata).map_err(|error| error.to_string())?;
        let content_bytes = i64::try_from(item.content.len()).map_err(|_| {
            "Working Memory retrieval content exceeds SQLite integer range".to_string()
        })?;

        sqlx::query(
            r#"INSERT INTO working_memory_retrieval_items
               (run_id, source_kind, source_id, content, metadata_json, content_bytes)
               VALUES (?, ?, ?, ?, ?, ?)
               ON CONFLICT(run_id, source_kind, source_id) DO UPDATE SET
                 content=excluded.content,
                 metadata_json=excluded.metadata_json,
                 content_bytes=excluded.content_bytes"#,
        )
        .bind(run_id.clone())
        .bind(item.source_kind)
        .bind(item.source_id)
        .bind(item.content)
        .bind(metadata_json)
        .bind(content_bytes)
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
        stored += 1;
    }
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(stored)
}

/// Persist bounded Working Memory evidence through the User DB writer.
/// Requests are split into bounded atomic batches to keep queue latency predictable;
/// every batch remains idempotent on (run_id, source_kind, source_id).
#[cfg(not(test))]
pub async fn store_retrieval_items_queued(
    _writer: &crate::sqlite_writer::SqliteWriteQueue,
    postgres: Option<&sqlx::PgPool>,
    run_id: String,
    items: Vec<RetrievalMemoryItem>,
) -> Result<usize, String> {
    let pool =
        postgres.ok_or_else(|| "PostgreSQL Working Memory repository is unavailable".to_owned())?;
    store_retrieval_items_postgres(pool, &run_id, items).await
}

#[cfg(test)]
pub async fn store_retrieval_items_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    run_id: String,
    items: Vec<RetrievalMemoryItem>,
) -> Result<usize, String> {
    store_retrieval_items_queued_with_budget(
        writer,
        run_id,
        items,
        WorkingMemoryBudget::from_environment(),
    )
    .await
}

/// Persist retrieved evidence with the same per-run/global byte budgets as SQLite.
pub async fn store_retrieval_items_postgres(
    pool: &sqlx::PgPool,
    run_id: &str,
    items: Vec<RetrievalMemoryItem>,
) -> Result<usize, String> {
    if items.is_empty() {
        return Ok(0);
    }
    let budget = WorkingMemoryBudget::from_environment();
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('crai-working-memory-global-budget'))")
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    let context_bytes: Option<i64> = sqlx::query_scalar(
        "SELECT context_bytes FROM user_domain.working_memory_entries WHERE run_id=$1 FOR UPDATE",
    )
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let context_bytes = context_bytes
        .ok_or_else(|| "Working Memory QueryExecution context has not been created".to_owned())?;
    let existing_run_bytes:i64=sqlx::query_scalar("SELECT COALESCE(SUM(content_bytes),0) FROM user_domain.working_memory_retrieval_items WHERE run_id=$1")
        .bind(run_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let global_context: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(context_bytes),0) FROM user_domain.working_memory_entries",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let global_retrieval: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(content_bytes),0) FROM user_domain.working_memory_retrieval_items",
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let mut run_bytes = context_bytes.saturating_add(existing_run_bytes);
    let mut global_bytes = global_context.saturating_add(global_retrieval);
    let mut stored = 0usize;
    for item in items {
        if item.source_kind.trim().is_empty() || item.source_id.trim().is_empty() {
            return Err("Working Memory retrieval items require source_kind and source_id".into());
        }
        let metadata = serde_json::to_value(&item.metadata).map_err(|e| e.to_string())?;
        let bytes = i64::try_from(item.content.len()).map_err(|_| {
            "Working Memory retrieval content exceeds PostgreSQL integer range".to_owned()
        })?;
        let old:Option<i64>=sqlx::query_scalar("SELECT content_bytes FROM user_domain.working_memory_retrieval_items WHERE run_id=$1 AND source_kind=$2 AND source_id=$3")
            .bind(run_id).bind(&item.source_kind).bind(&item.source_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
        let delta = bytes - old.unwrap_or(0);
        if run_bytes.saturating_add(delta) > budget.per_run_bytes {
            return Err(format!(
                "Working Memory per-run budget exceeded (limit={} bytes)",
                budget.per_run_bytes
            ));
        }
        if global_bytes.saturating_add(delta) > budget.global_bytes {
            return Err(format!(
                "Working Memory global budget exceeded (limit={} bytes)",
                budget.global_bytes
            ));
        }
        sqlx::query("INSERT INTO user_domain.working_memory_retrieval_items(run_id,source_kind,source_id,content,metadata_json,content_bytes) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(run_id,source_kind,source_id) DO UPDATE SET content=EXCLUDED.content,metadata_json=EXCLUDED.metadata_json,content_bytes=EXCLUDED.content_bytes,created_at=now()")
            .bind(run_id).bind(&item.source_kind).bind(&item.source_id).bind(&item.content).bind(metadata).bind(bytes)
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        run_bytes = run_bytes.saturating_add(delta);
        global_bytes = global_bytes.saturating_add(delta);
        stored += 1;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(stored)
}

async fn store_retrieval_items_queued_with_budget(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    run_id: String,
    items: Vec<RetrievalMemoryItem>,
    budget: WorkingMemoryBudget,
) -> Result<usize, String> {
    const BATCH_SIZE: usize = 30;
    let mut stored = 0usize;
    for batch in items.chunks(BATCH_SIZE) {
        let statements = batch
            .iter()
            .map(|item| {
                if item.source_kind.trim().is_empty() || item.source_id.trim().is_empty() {
                    return Err(
                        "Working Memory retrieval items require source_kind and source_id"
                            .to_string(),
                    );
                }
                let metadata_json =
                    serde_json::to_string(&item.metadata).map_err(|error| error.to_string())?;
                let content_bytes = i64::try_from(item.content.len()).map_err(|_| {
                    "Working Memory retrieval content exceeds SQLite integer range".to_string()
                })?;
                Ok(crate::sqlite_writer::WriteStatement::new(
                    r#"INSERT INTO working_memory_retrieval_items
                       (run_id,source_kind,source_id,content,metadata_json,content_bytes)
                       SELECT ?,?,?,?,?,?
                       WHERE EXISTS (
                         SELECT 1 FROM working_memory_entries
                         WHERE run_id=?
                           AND context_bytes
                             + COALESCE((
                                 SELECT SUM(content_bytes) FROM working_memory_retrieval_items
                                 WHERE run_id=? AND NOT(source_kind=? AND source_id=?)
                               ),0)
                             + ? <= ?
                       )
                       AND (
                         (SELECT COALESCE(SUM(context_bytes),0) FROM working_memory_entries)
                         + (SELECT COALESCE(SUM(content_bytes),0) FROM working_memory_retrieval_items)
                         - COALESCE((
                             SELECT content_bytes FROM working_memory_retrieval_items
                             WHERE run_id=? AND source_kind=? AND source_id=?
                           ),0)
                         + ? <= ?
                       )
                       ON CONFLICT(run_id,source_kind,source_id) DO UPDATE SET
                         content=excluded.content,
                         metadata_json=excluded.metadata_json,
                         content_bytes=excluded.content_bytes"#,
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(run_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(item.source_kind.clone()),
                        crate::sqlite_writer::SqliteValue::Text(item.source_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(item.content.clone()),
                        crate::sqlite_writer::SqliteValue::Text(metadata_json),
                        crate::sqlite_writer::SqliteValue::Integer(content_bytes),
                        crate::sqlite_writer::SqliteValue::Text(run_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(run_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(item.source_kind.clone()),
                        crate::sqlite_writer::SqliteValue::Text(item.source_id.clone()),
                        crate::sqlite_writer::SqliteValue::Integer(content_bytes),
                        crate::sqlite_writer::SqliteValue::Integer(budget.per_run_bytes),
                        crate::sqlite_writer::SqliteValue::Text(run_id.clone()),
                        crate::sqlite_writer::SqliteValue::Text(item.source_kind.clone()),
                        crate::sqlite_writer::SqliteValue::Text(item.source_id.clone()),
                        crate::sqlite_writer::SqliteValue::Integer(content_bytes),
                        crate::sqlite_writer::SqliteValue::Integer(budget.global_bytes),
                    ],
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        if statements.is_empty() {
            continue;
        }
        let statements = statements
            .into_iter()
            .map(|statement| statement.expect_rows_affected(1))
            .collect();
        let result = writer
            .execute("working-memory-evidence", statements)
            .await
            .map_err(|error| {
                format!(
                    "Working Memory evidence batch rejected; check global/per-run budgets or storage health: {error}"
                )
            })?;
        stored = stored.saturating_add(result.rows_affected as usize);
    }
    Ok(stored)
}

/// Read temporary evidence for recovery, diagnostics, or context reassembly.
/// This never mutates the durable source archive or Knowledge Generation.
#[cfg(test)]
pub async fn load_retrieval_items(
    pool: &SqlitePool,
    run_id: &str,
) -> Result<Vec<RetrievalMemoryItem>, String> {
    use sqlx::Row;

    let mut connection = pool.acquire().await.map_err(|error| error.to_string())?;
    let rows = sqlx::query(
        r#"SELECT source_kind, source_id, content, metadata_json
           FROM working_memory_retrieval_items
           WHERE run_id = ?
           ORDER BY created_at, source_kind, source_id"#,
    )
    .bind(run_id)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;

    rows.into_iter()
        .map(|row| {
            let metadata_json: String = row
                .try_get("metadata_json")
                .map_err(|error| error.to_string())?;
            Ok(RetrievalMemoryItem {
                source_kind: row
                    .try_get("source_kind")
                    .map_err(|error| error.to_string())?,
                source_id: row
                    .try_get("source_id")
                    .map_err(|error| error.to_string())?,
                content: row.try_get("content").map_err(|error| error.to_string())?,
                metadata: serde_json::from_str(&metadata_json)
                    .map_err(|error| error.to_string())?,
            })
        })
        .collect()
}

/// Queue the terminal cleanup mutation through the User DB single-writer.
pub async fn release_run_queued(
    _writer: &crate::sqlite_writer::SqliteWriteQueue,
    run_id: String,
    postgres: Option<&sqlx::PgPool>,
) -> Result<u64, String> {
    let pool =
        postgres.ok_or_else(|| "PostgreSQL Working Memory repository is unavailable".to_owned())?;
    let result = sqlx::query("DELETE FROM user_domain.working_memory_entries WHERE run_id=$1")
        .bind(run_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(result.rows_affected())
}

/// Reconcile terminal QueryExecutions through the User DB single-writer.
#[cfg(not(test))]
pub async fn reconcile_terminal_runs_queued(
    _writer: &crate::sqlite_writer::SqliteWriteQueue,
    postgres: Option<&sqlx::PgPool>,
) -> Result<u64, String> {
    let pool =
        postgres.ok_or_else(|| "PostgreSQL Working Memory repository is unavailable".to_owned())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or_default();
    let result = sqlx::query(
        "DELETE FROM user_domain.working_memory_entries entry
         WHERE entry.expires_at_unix<=$1
            OR EXISTS(SELECT 1 FROM evidence.query_executions execution
                      WHERE execution.id=entry.run_id
                        AND execution.status IN ('answered','interrupted','failed'))",
    )
    .bind(now)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected())
}

#[cfg(test)]
pub async fn reconcile_terminal_runs_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    _postgres: Option<&sqlx::PgPool>,
) -> Result<u64, String> {
    let result = writer
        .execute(
            "working-memory-reconcile",
            vec![crate::sqlite_writer::WriteStatement::new(
                "DELETE FROM working_memory_entries
             WHERE expires_at_unix <= unixepoch()
                OR EXISTS (SELECT 1 FROM query_executions execution
                           WHERE execution.id=working_memory_entries.run_id
                             AND execution.status IN ('answered','interrupted','failed'))",
                vec![],
            )],
        )
        .await?;
    Ok(result.rows_affected)
}

pub fn spawn_cleanup_worker_postgres(pool: sqlx::PgPool) {
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(60));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
                .unwrap_or_default();
            let cleanup = sqlx::query(
                "DELETE FROM user_domain.working_memory_entries entry
                 WHERE entry.expires_at_unix <= $1
                    OR EXISTS (
                        SELECT 1 FROM evidence.query_executions execution
                        WHERE execution.id = entry.run_id
                          AND execution.status IN ('answered', 'interrupted', 'failed')
                    )",
            )
            .bind(now)
            .execute(&pool)
            .await;
            match cleanup {
                Ok(result) if result.rows_affected() > 0 => eprintln!(
                    "Working Memory PostgreSQL recovery reclaimed {} terminal/expired run(s).",
                    result.rows_affected()
                ),
                Ok(_) => {}
                Err(error) => eprintln!("Working Memory PostgreSQL cleanup deferred: {error}"),
            }
        }
    });
}

#[cfg(test)]
pub fn spawn_cleanup_worker_queued(
    writer: crate::sqlite_writer::SqliteWriteQueue,
    pool: SqlitePool,
    postgres: Option<sqlx::PgPool>,
) {
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(60));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let postgres_user_writes_enabled =
            std::env::var("CRAI_POSTGRES_USER_WRITES").is_ok_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            });
        if postgres_user_writes_enabled {
            if let Some(postgres_pool) = postgres {
                // PostgreSQL owns Working Memory only after the User write cutover.
                // Merely configuring a PostgreSQL pool must not disable SQLite cleanup.
                loop {
                    ticker.tick().await;
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
                        .unwrap_or_default();
                    let cleanup = sqlx::query(
                        "DELETE FROM user_domain.working_memory_entries entry
                         WHERE entry.expires_at_unix <= $1
                            OR EXISTS (
                                SELECT 1 FROM evidence.query_executions execution
                                WHERE execution.id = entry.run_id
                                  AND execution.status IN ('answered', 'interrupted', 'failed')
                            )",
                    )
                    .bind(now)
                    .execute(&postgres_pool)
                    .await;
                    match cleanup {
                        Ok(result) if result.rows_affected() > 0 => eprintln!(
                            "Working Memory PostgreSQL recovery reclaimed {} terminal/expired run(s).",
                            result.rows_affected()
                        ),
                        Ok(_) => {}
                        Err(error) => eprintln!("Working Memory PostgreSQL cleanup deferred: {error}"),
                    }
                }
            } else {
                eprintln!(
                    "Working Memory PostgreSQL cleanup unavailable while User writes are enabled."
                );
                return;
            }
        }
        loop {
            ticker.tick().await;
            match reconcile_terminal_runs_queued(&writer, None).await {
                Ok(reclaimed) if reclaimed > 0 => {
                    eprintln!("Working Memory recovery reclaimed {reclaimed} terminal run(s).");
                }
                Ok(_) => {}
                Err(error) => eprintln!("Working Memory recovery deferred: {error}"),
            }
            let checkpoint = match pool.acquire().await {
                Ok(mut connection) => {
                    sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
                        .fetch_one(&mut *connection)
                        .await
                }
                Err(error) => Err(error),
            };
            if let Err(error) = checkpoint {
                eprintln!("Working Memory WAL checkpoint deferred: {error}");
            }
        }
    });
}

#[cfg(test)]
pub async fn release_run(pool: SqlitePool, run_id: String) -> Result<u64, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    let result = sqlx::query("DELETE FROM working_memory_entries WHERE run_id = ?")
        .bind(run_id)
        .execute(&mut *connection)
        .await?;
    Ok(result.rows_affected())
}

/// Reclaim expired Working Memory and rows whose authoritative QueryExecution
/// is terminal. TTL is a safety net for orphaned runs after an abrupt shutdown.
#[cfg(test)]
pub async fn reconcile_terminal_runs(pool: &SqlitePool) -> Result<u64, sqlx::Error> {
    let mut connection = pool.acquire().await?;
    let result = sqlx::query(
        r#"DELETE FROM working_memory_entries
           WHERE EXISTS (
               SELECT 1 FROM query_executions execution
               WHERE execution.id = working_memory_entries.run_id
                 AND execution.status IN ('answered', 'interrupted', 'failed')
           )"#,
    )
    .execute(&mut *connection)
    .await?;
    Ok(result.rows_affected())
}

#[cfg(test)]
fn unix_time() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sqlx::{sqlite::SqlitePoolOptions, Row};

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE query_executions (id TEXT PRIMARY KEY, status TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        initialize(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn queued_retrieval_evidence_is_idempotent_and_execution_scoped() {
        let pool = test_pool().await;
        store_context(
            pool.clone(),
            "run-a".to_owned(),
            Some("session-a".to_owned()),
            json!({"context":"a"}),
        )
        .await
        .unwrap();
        store_context(
            pool.clone(),
            "run-b".to_owned(),
            Some("session-a".to_owned()),
            json!({"context":"b"}),
        )
        .await
        .unwrap();
        let writer = crate::sqlite_writer::SqliteWriteQueue::start(pool.clone(), "test")
            .await
            .unwrap();
        let item = RetrievalMemoryItem {
            source_kind: "knowledge_chunk".into(),
            source_id: "chunk-queued".into(),
            content: "temporary evidence".into(),
            metadata: json!({"generation_id":"generation-test"}),
        };
        assert_eq!(
            store_retrieval_items_queued(&writer, "run-a".into(), vec![item.clone()])
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            store_retrieval_items_queued(&writer, "run-a".into(), vec![item])
                .await
                .unwrap(),
            1
        );
        let run_a = load_retrieval_items(&pool, "run-a").await.unwrap();
        let run_b = load_retrieval_items(&pool, "run-b").await.unwrap();
        assert_eq!(run_a.len(), 1);
        assert_eq!(run_a[0].content, "temporary evidence");
        assert!(run_b.is_empty());
        pool.close().await;
    }

    #[tokio::test]
    async fn run_release_removes_only_the_selected_working_context() {
        let pool = test_pool().await;
        store_context(
            pool.clone(),
            "run-a".to_owned(),
            Some("session-a".to_owned()),
            json!({"context":"a"}),
        )
        .await
        .unwrap();
        store_context(
            pool.clone(),
            "run-b".to_owned(),
            Some("session-a".to_owned()),
            json!({"context":"b"}),
        )
        .await
        .unwrap();

        assert_eq!(
            release_run(pool.clone(), "run-a".to_owned()).await.unwrap(),
            1
        );
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM working_memory_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 1);
        let run_id: String = sqlx::query("SELECT run_id FROM working_memory_entries")
            .fetch_one(&pool)
            .await
            .unwrap()
            .get("run_id");
        assert_eq!(run_id, "run-b");
    }

    #[tokio::test]
    async fn retrieval_evidence_is_scoped_to_and_released_with_its_run() {
        let pool = test_pool().await;
        store_context(
            pool.clone(),
            "run-a".to_owned(),
            Some("session-a".to_owned()),
            json!({"system_context":"a"}),
        )
        .await
        .unwrap();
        store_context(
            pool.clone(),
            "run-b".to_owned(),
            Some("session-a".to_owned()),
            json!({"system_context":"b"}),
        )
        .await
        .unwrap();

        let items = vec![RetrievalMemoryItem {
            source_kind: "knowledge_chunk".into(),
            source_id: "chunk-1".into(),
            content: "retrieved evidence".into(),
            metadata: json!({"generation_id":"gen-1","score":0.91}),
        }];
        assert_eq!(
            store_retrieval_items(pool.clone(), "run-a".to_owned(), items.clone())
                .await
                .unwrap(),
            1
        );
        assert_eq!(load_retrieval_items(&pool, "run-a").await.unwrap().len(), 1);
        assert!(load_retrieval_items(&pool, "run-b")
            .await
            .unwrap()
            .is_empty());

        assert_eq!(
            release_run(pool.clone(), "run-a".to_owned()).await.unwrap(),
            1
        );
        assert!(load_retrieval_items(&pool, "run-a")
            .await
            .unwrap()
            .is_empty());
        assert_eq!(load_retrieval_items(&pool, "run-b").await.unwrap().len(), 0);

        let remaining_runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM working_memory_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining_runs, 1);
    }

    #[tokio::test]
    async fn retrieval_evidence_upsert_is_idempotent() {
        let pool = test_pool().await;
        store_context(
            pool.clone(),
            "run-a".to_owned(),
            None,
            json!({"context":"a"}),
        )
        .await
        .unwrap();
        let item = RetrievalMemoryItem {
            source_kind: "archive_message".into(),
            source_id: "message-1".into(),
            content: "first".into(),
            metadata: json!({"archive_id":"archive-1"}),
        };
        store_retrieval_items(pool.clone(), "run-a".to_owned(), vec![item.clone()])
            .await
            .unwrap();
        let updated = RetrievalMemoryItem {
            content: "updated".into(),
            metadata: json!({"archive_id":"archive-1","verified":true}),
            ..item
        };
        store_retrieval_items(pool.clone(), "run-a".to_owned(), vec![updated.clone()])
            .await
            .unwrap();

        let loaded = load_retrieval_items(&pool, "run-a").await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].content, "updated");
        assert_eq!(loaded[0].metadata["verified"], true);
    }

    #[tokio::test]
    async fn terminal_execution_reconciliation_preserves_live_and_unmatched_runs() {
        let pool = test_pool().await;
        for run_id in [
            "answered-run",
            "interrupted-run",
            "failed-run",
            "planned-run",
            "retrieved-run",
            "unmatched-run",
        ] {
            store_context(pool.clone(), run_id.to_owned(), None, json!({"run":run_id}))
                .await
                .unwrap();
        }
        for (run_id, status) in [
            ("answered-run", "answered"),
            ("interrupted-run", "interrupted"),
            ("failed-run", "failed"),
            ("planned-run", "planned"),
            ("retrieved-run", "retrieved"),
        ] {
            sqlx::query("INSERT INTO query_executions(id,status) VALUES(?,?)")
                .bind(run_id)
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
        }

        assert_eq!(reconcile_terminal_runs(&pool).await.unwrap(), 3);
        assert_eq!(reconcile_terminal_runs(&pool).await.unwrap(), 0);

        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT run_id FROM working_memory_entries ORDER BY run_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            remaining,
            vec![
                "planned-run".to_string(),
                "retrieved-run".to_string(),
                "unmatched-run".to_string()
            ]
        );
    }

    #[tokio::test]
    async fn queued_cleanup_reclaims_expired_orphaned_working_memory() {
        let pool = test_pool().await;
        let writer = crate::sqlite_writer::SqliteWriteQueue::start(pool.clone(), "ttl-test")
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO working_memory_entries
             (run_id,session_id,context_json,context_bytes,created_at_unix,expires_at_unix)
             VALUES ('expired-orphan',NULL,'{}',2,1,1),
                   ('live-orphan',NULL,'{}',2,1,9223372036854775807)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let reclaimed = reconcile_terminal_runs_queued(&writer, None).await.unwrap();
        assert_eq!(reclaimed, 1);

        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT run_id FROM working_memory_entries ORDER BY run_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(remaining, vec!["live-orphan".to_string()]);
        writer.shutdown().await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    async fn queued_working_context_enforces_global_budget_atomically() {
        let pool = test_pool().await;
        let writer = crate::sqlite_writer::SqliteWriteQueue::start(pool.clone(), "budget-test")
            .await
            .unwrap();
        let budget = WorkingMemoryBudget {
            global_bytes: 10,
            per_run_bytes: 10,
        };

        store_context_queued_with_budget(
            &writer,
            "budget-run-a".to_owned(),
            None,
            json!({"x":1}),
            budget,
        )
        .await
        .unwrap();

        let rejected = store_context_queued_with_budget(
            &writer,
            "budget-run-b".to_owned(),
            None,
            json!({"y":2}),
            budget,
        )
        .await;
        assert!(rejected.is_err());

        let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM working_memory_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(runs, 1, "rejected contexts must not partially persist");
        pool.close().await;
    }

    #[tokio::test]
    async fn queued_retrieval_evidence_enforces_per_run_budget_and_rolls_back_batch() {
        let pool = test_pool().await;
        let writer = crate::sqlite_writer::SqliteWriteQueue::start(pool.clone(), "budget-test")
            .await
            .unwrap();
        store_context_queued_with_budget(
            &writer,
            "budget-run".to_owned(),
            None,
            json!({"x":1}),
            WorkingMemoryBudget {
                global_bytes: 1024,
                per_run_bytes: 64,
            },
        )
        .await
        .unwrap();

        let items = vec![
            RetrievalMemoryItem {
                source_kind: "knowledge_chunk".into(),
                source_id: "fits".into(),
                content: "small".into(),
                metadata: json!({}),
            },
            RetrievalMemoryItem {
                source_kind: "knowledge_chunk".into(),
                source_id: "exceeds".into(),
                content: "x".repeat(128),
                metadata: json!({}),
            },
        ];
        let result = store_retrieval_items_queued_with_budget(
            &writer,
            "budget-run".to_owned(),
            items,
            WorkingMemoryBudget {
                global_bytes: 1024,
                per_run_bytes: 64,
            },
        )
        .await;
        assert!(result.is_err());

        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM working_memory_retrieval_items WHERE run_id='budget-run'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 0, "an over-budget batch must roll back atomically");
        pool.close().await;
    }

    #[tokio::test]
    async fn working_context_accepts_large_payloads_without_a_per_run_quota() {
        let pool = test_pool().await;
        let large_context = json!({"context":"x".repeat(5 * 1024 * 1024)});
        store_context(
            pool.clone(),
            "large-run".to_owned(),
            None,
            large_context.clone(),
        )
        .await
        .unwrap();

        let stored_bytes: i64 = sqlx::query_scalar(
            "SELECT context_bytes FROM working_memory_entries WHERE run_id='large-run'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(stored_bytes > 4 * 1024 * 1024);
    }

    #[tokio::test]
    async fn retrieval_evidence_accepts_more_than_the_previous_item_and_byte_budgets() {
        let pool = test_pool().await;
        store_context(
            pool.clone(),
            "unbounded-run".to_owned(),
            None,
            json!({"context":"unbounded"}),
        )
        .await
        .unwrap();
        let items = (0..300)
            .map(|index| RetrievalMemoryItem {
                source_kind: "knowledge_chunk".into(),
                source_id: format!("chunk-{index}"),
                content: "evidence".repeat(4096),
                metadata: json!({"payload":"metadata".repeat(1024)}),
            })
            .collect::<Vec<_>>();

        assert_eq!(
            store_retrieval_items(pool.clone(), "unbounded-run".to_owned(), items)
                .await
                .unwrap(),
            300
        );
        let stored: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM working_memory_retrieval_items WHERE run_id='unbounded-run'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, 300);
    }

    #[tokio::test]
    async fn working_context_persists_large_payloads_without_time_based_expiry() {
        let pool = test_pool().await;
        let large_context = json!({"context":"x".repeat(1024 * 1024)});
        store_context(
            pool.clone(),
            "large-run".to_owned(),
            None,
            large_context.clone(),
        )
        .await
        .unwrap();

        let stored_bytes: i64 = sqlx::query_scalar(
            "SELECT context_bytes FROM working_memory_entries WHERE run_id = 'large-run'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(stored_bytes > 512 * 1024);

        // Even an old timestamp does not cause automatic deletion.
        sqlx::query(
            "UPDATE working_memory_entries SET created_at_unix=1, expires_at_unix=1 WHERE run_id='large-run'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM working_memory_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 1);
    }
}
