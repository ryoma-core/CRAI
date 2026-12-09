use serde_json::Value;
use sqlx::SqlitePool;
use std::time::Duration;
use tokio::time::{interval, MissedTickBehavior};

const MAX_WORKING_CONTEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_RETRIEVAL_ITEMS_PER_RUN: usize = 256;
const MAX_RETRIEVAL_BYTES_PER_RUN: i64 = 8 * 1024 * 1024;

pub async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    // Keep the legacy expiry columns so existing User DB files remain compatible.
    // They are not used for TTL expiry; explicit byte budgets bound each run.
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
            metadata_bytes INTEGER NOT NULL DEFAULT 0 CHECK(metadata_bytes >= 0),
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

    // Additive migration for existing temporary retrieval rows. The byte budget
    // includes metadata as well as content, including rows written by older builds.
    let mut migration = pool.begin_with("BEGIN IMMEDIATE").await?;
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_info('working_memory_retrieval_items')",
    )
    .fetch_all(&mut *migration)
    .await?;
    if !columns.iter().any(|column| column == "metadata_bytes") {
        sqlx::query(
            "ALTER TABLE working_memory_retrieval_items
             ADD COLUMN metadata_bytes INTEGER NOT NULL DEFAULT 0 CHECK(metadata_bytes >= 0)",
        )
        .execute(&mut *migration)
        .await?;
    }
    sqlx::query(
        "UPDATE working_memory_retrieval_items
         SET metadata_bytes=length(CAST(metadata_json AS BLOB))
         WHERE metadata_bytes=0",
    )
    .execute(&mut *migration)
    .await?;
    migration.commit().await?;
    Ok(())
}

pub async fn store_context(
    pool: &SqlitePool,
    run_id: &str,
    session_id: Option<&str>,
    context: &Value,
) -> Result<(), String> {
    let encoded = serde_json::to_string(context).map_err(|error| error.to_string())?;
    if encoded.len() > MAX_WORKING_CONTEXT_BYTES {
        return Err(format!(
            "Working Memory context exceeds the per-run limit of {MAX_WORKING_CONTEXT_BYTES} bytes"
        ));
    }
    let encoded_bytes = i64::try_from(encoded.len())
        .map_err(|_| "Working Memory context size exceeds SQLite integer range".to_string())?;
    let now = unix_time();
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
    .bind(i64::MAX)
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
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
pub async fn store_retrieval_items(
    pool: &SqlitePool,
    run_id: &str,
    items: &[RetrievalMemoryItem],
) -> Result<usize, String> {
    if items.is_empty() {
        return Ok(0);
    }

    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let mut stored = 0usize;
    let mut item_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM working_memory_retrieval_items WHERE run_id=?",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    let mut total_bytes: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(content_bytes + metadata_bytes),0) FROM working_memory_retrieval_items WHERE run_id=?",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;

    for item in items {
        if item.source_kind.trim().is_empty() || item.source_id.trim().is_empty() {
            return Err("Working Memory retrieval items require source_kind and source_id".into());
        }
        let metadata_json =
            serde_json::to_string(&item.metadata).map_err(|error| error.to_string())?;
        let content_bytes = i64::try_from(item.content.len())
            .map_err(|_| "Working Memory retrieval content exceeds SQLite integer range".to_string())?;
        let metadata_bytes = i64::try_from(metadata_json.len())
            .map_err(|_| "Working Memory retrieval metadata exceeds SQLite integer range".to_string())?;
        let item_bytes = content_bytes.saturating_add(metadata_bytes);
        let previous_bytes: Option<i64> = sqlx::query_scalar(
            "SELECT content_bytes + metadata_bytes FROM working_memory_retrieval_items
             WHERE run_id=? AND source_kind=? AND source_id=?",
        )
        .bind(run_id)
        .bind(&item.source_kind)
        .bind(&item.source_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
        if let Some(previous) = previous_bytes {
            total_bytes = total_bytes.saturating_sub(previous).saturating_add(item_bytes);
        } else {
            item_count = item_count.saturating_add(1);
            total_bytes = total_bytes.saturating_add(item_bytes);
        }
        if item_count > MAX_RETRIEVAL_ITEMS_PER_RUN as i64 {
            return Err(format!(
                "Working Memory retrieval items exceed the per-run limit of {MAX_RETRIEVAL_ITEMS_PER_RUN}"
            ));
        }
        if total_bytes > MAX_RETRIEVAL_BYTES_PER_RUN {
            return Err(format!(
                "Working Memory retrieval evidence exceeds the per-run limit of {MAX_RETRIEVAL_BYTES_PER_RUN} bytes"
            ));
        }
        sqlx::query(
            r#"INSERT INTO working_memory_retrieval_items
               (run_id, source_kind, source_id, content, metadata_json, content_bytes, metadata_bytes)
               VALUES (?, ?, ?, ?, ?, ?, ?)
               ON CONFLICT(run_id, source_kind, source_id) DO UPDATE SET
                 content=excluded.content,
                 metadata_json=excluded.metadata_json,
                 content_bytes=excluded.content_bytes,
                 metadata_bytes=excluded.metadata_bytes"#,
        )
        .bind(run_id)
        .bind(&item.source_kind)
        .bind(&item.source_id)
        .bind(&item.content)
        .bind(metadata_json)
        .bind(content_bytes)
        .bind(metadata_bytes)
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
        stored += 1;
    }
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(stored)
}

/// Read temporary evidence for recovery, diagnostics, or context reassembly.
/// This never mutates the durable source archive or Knowledge Generation.
pub async fn load_retrieval_items(
    pool: &SqlitePool,
    run_id: &str,
) -> Result<Vec<RetrievalMemoryItem>, String> {
    use sqlx::Row;

    let rows = sqlx::query(
        r#"SELECT source_kind, source_id, content, metadata_json
           FROM working_memory_retrieval_items
           WHERE run_id = ?
           ORDER BY created_at, source_kind, source_id"#,
    )
    .bind(run_id)
    .fetch_all(pool)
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
                content: row
                    .try_get("content")
                    .map_err(|error| error.to_string())?,
                metadata: serde_json::from_str(&metadata_json)
                    .map_err(|error| error.to_string())?,
            })
        })
        .collect()
}

pub async fn release_run(pool: &SqlitePool, run_id: &str) -> Result<u64, sqlx::Error> {
    let result = sqlx::query("DELETE FROM working_memory_entries WHERE run_id = ?")
        .bind(run_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

/// Reclaim only Working Memory whose authoritative QueryExecution is terminal.
/// Live executions and rows without a matching QueryExecution are preserved:
/// this is state-based crash recovery, not a time-based TTL policy.
pub async fn reconcile_terminal_runs(pool: &SqlitePool) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        r#"DELETE FROM working_memory_entries
           WHERE EXISTS (
               SELECT 1 FROM query_executions execution
               WHERE execution.id = working_memory_entries.run_id
                 AND execution.status IN ('answered', 'interrupted', 'failed')
           )"#,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

pub fn spawn_cleanup_worker(pool: SqlitePool) {
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(60));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            match reconcile_terminal_runs(&pool).await {
                Ok(reclaimed) if reclaimed > 0 => {
                    eprintln!("Working Memory recovery reclaimed {reclaimed} terminal run(s).");
                }
                Ok(_) => {}
                Err(error) => {
                    eprintln!("Working Memory recovery deferred: {error}");
                }
            }
            if let Err(error) = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
                .fetch_one(&pool)
                .await
            {
                eprintln!("Working Memory WAL checkpoint deferred: {error}");
            }
        }
    });
}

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
        sqlx::query(
            "CREATE TABLE query_executions (id TEXT PRIMARY KEY, status TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        initialize(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn run_release_removes_only_the_selected_working_context() {
        let pool = test_pool().await;
        store_context(&pool, "run-a", Some("session-a"), &json!({"context":"a"}))
            .await
            .unwrap();
        store_context(&pool, "run-b", Some("session-a"), &json!({"context":"b"}))
            .await
            .unwrap();

        assert_eq!(release_run(&pool, "run-a").await.unwrap(), 1);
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
            &pool,
            "run-a",
            Some("session-a"),
            &json!({"system_context":"a"}),
        )
        .await
            .unwrap();
        store_context(
            &pool,
            "run-b",
            Some("session-a"),
            &json!({"system_context":"b"}),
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
            store_retrieval_items(&pool, "run-a", &items).await.unwrap(),
            1
        );
        assert_eq!(load_retrieval_items(&pool, "run-a").await.unwrap().len(), 1);
        assert!(load_retrieval_items(&pool, "run-b").await.unwrap().is_empty());

        assert_eq!(release_run(&pool, "run-a").await.unwrap(), 1);
        assert!(load_retrieval_items(&pool, "run-a").await.unwrap().is_empty());
        assert_eq!(load_retrieval_items(&pool, "run-b").await.unwrap().len(), 0);

        let remaining_runs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM working_memory_entries")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(remaining_runs, 1);
    }

    #[tokio::test]
    async fn retrieval_evidence_upsert_is_idempotent() {
        let pool = test_pool().await;
        store_context(&pool, "run-a", None, &json!({"context":"a"}))
            .await
            .unwrap();
        let item = RetrievalMemoryItem {
            source_kind: "archive_message".into(),
            source_id: "message-1".into(),
            content: "first".into(),
            metadata: json!({"archive_id":"archive-1"}),
        };
        store_retrieval_items(&pool, "run-a", std::slice::from_ref(&item))
            .await
            .unwrap();
        let updated = RetrievalMemoryItem {
            content: "updated".into(),
            metadata: json!({"archive_id":"archive-1","verified":true}),
            ..item
        };
        store_retrieval_items(&pool, "run-a", std::slice::from_ref(&updated))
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
        for run_id in ["answered-run", "interrupted-run", "failed-run", "planned-run", "retrieved-run", "unmatched-run"] {
            store_context(&pool, run_id, None, &json!({"run":run_id}))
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

        let remaining: Vec<String> = sqlx::query_scalar(
            "SELECT run_id FROM working_memory_entries ORDER BY run_id",
        )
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
    async fn oversized_working_context_is_rejected_without_persistence() {
        let pool = test_pool().await;
        let oversized = json!({"context":"x".repeat(MAX_WORKING_CONTEXT_BYTES + 1)});
        let error = store_context(&pool, "oversized-run", None, &oversized)
            .await
            .unwrap_err();
        assert!(error.contains("per-run limit"));

        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM working_memory_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[tokio::test]
    async fn retrieval_item_count_budget_rolls_back_the_complete_batch() {
        let pool = test_pool().await;
        store_context(&pool, "bounded-run", None, &json!({"context":"bounded"}))
            .await
            .unwrap();
        let items = (0..=MAX_RETRIEVAL_ITEMS_PER_RUN)
            .map(|index| RetrievalMemoryItem {
                source_kind: "knowledge_chunk".into(),
                source_id: format!("chunk-{index}"),
                content: "evidence".into(),
                metadata: json!({}),
            })
            .collect::<Vec<_>>();

        let error = store_retrieval_items(&pool, "bounded-run", &items)
            .await
            .unwrap_err();
        assert!(error.contains("per-run limit"));

        let stored: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM working_memory_retrieval_items WHERE run_id='bounded-run'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, 0, "budget rejection must roll back all item writes");
    }

    #[tokio::test]
    async fn working_context_respects_byte_budget_without_time_based_expiry() {
        let pool = test_pool().await;
        let large_context = json!({"context":"x".repeat(1024 * 1024)});
        store_context(&pool, "large-run", None, &large_context)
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
