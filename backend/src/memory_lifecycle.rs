use serde_json::Value;
use sqlx::{sqlite::SqlitePoolOptions, Row, SqlitePool};
use std::time::Duration;
use tokio::time::{interval, MissedTickBehavior};

const MAX_CONTEXT_BYTES: usize = 512 * 1024;
const DEFAULT_TTL_SECONDS: i64 = 30 * 60;
const CLEANUP_BATCH_SIZE: i64 = 500;

pub async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS working_memory_entries (
            run_id TEXT PRIMARY KEY,
            session_id TEXT,
            context_json TEXT NOT NULL,
            context_bytes INTEGER NOT NULL CHECK(context_bytes >= 0),
            created_at_unix INTEGER NOT NULL,
            expires_at_unix INTEGER NOT NULL,
            CHECK(expires_at_unix > created_at_unix)
        );
        CREATE INDEX IF NOT EXISTS idx_working_memory_expiry
            ON working_memory_entries(expires_at_unix);
        CREATE INDEX IF NOT EXISTS idx_working_memory_session
            ON working_memory_entries(session_id, created_at_unix DESC);
        "#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn store_context(
    pool: &SqlitePool,
    run_id: &str,
    session_id: Option<&str>,
    context: &Value,
) -> Result<(), String> {
    let encoded = serde_json::to_string(context).map_err(|error| error.to_string())?;
    if encoded.len() > MAX_CONTEXT_BYTES {
        return Err(format!(
            "working context exceeds the {} byte limit ({} bytes)",
            MAX_CONTEXT_BYTES,
            encoded.len()
        ));
    }

    let now = unix_time();
    let expires_at = now.saturating_add(DEFAULT_TTL_SECONDS);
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
    .bind(context_bytes(context))
    .bind(now)
    .bind(expires_at)
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(())
}

pub async fn release_run(pool: &SqlitePool, run_id: &str) -> Result<u64, sqlx::Error> {
    let result = sqlx::query("DELETE FROM working_memory_entries WHERE run_id = ?")
        .bind(run_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

pub async fn cleanup_expired(
    pool: &SqlitePool,
    now_unix: i64,
    limit: i64,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        r#"
        DELETE FROM working_memory_entries
        WHERE run_id IN (
            SELECT run_id
            FROM working_memory_entries
            WHERE expires_at_unix <= ?
            ORDER BY expires_at_unix ASC, run_id ASC
            LIMIT ?
        )
        "#,
    )
    .bind(now_unix)
    .bind(limit.clamp(1, CLEANUP_BATCH_SIZE))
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
            match cleanup_expired(&pool, unix_time(), CLEANUP_BATCH_SIZE).await {
                Ok(removed) if removed > 0 => {
                    eprintln!("Working Memory cleanup: removed {removed} expired run(s)");
                }
                Ok(_) => {}
                Err(error) => eprintln!("Working Memory cleanup deferred: {error}"),
            }
            // PASSIVE never blocks active readers/writers waiting for a stronger checkpoint.
            if let Err(error) = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
                .fetch_one(&pool)
                .await
            {
                eprintln!("Working Memory WAL checkpoint deferred: {error}");
            }
        }
    });
}

fn context_bytes(context: &Value) -> i64 {
    serde_json::to_vec(context)
        .map(|bytes| bytes.len() as i64)
        .unwrap_or_default()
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

    async fn test_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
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
        let run_id: String =
            sqlx::query("SELECT run_id FROM working_memory_entries")
                .fetch_one(&pool)
                .await
                .unwrap()
                .get("run_id");
        assert_eq!(run_id, "run-b");
    }

    #[tokio::test]
    async fn expiry_cleanup_is_bounded_and_preserves_live_entries() {
        let pool = test_pool().await;
        store_context(&pool, "expired", None, &json!({"context":"old"}))
            .await
            .unwrap();
        store_context(&pool, "live", None, &json!({"context":"new"}))
            .await
            .unwrap();
        sqlx::query("UPDATE working_memory_entries SET expires_at_unix=10 WHERE run_id='expired'")
            .execute(&pool)
            .await
            .unwrap();

        assert_eq!(cleanup_expired(&pool, 10, 10).await.unwrap(), 1);
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM working_memory_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 1);
    }

    #[tokio::test]
    async fn oversized_context_is_rejected_without_persisting_partial_data() {
        let pool = test_pool().await;
        let oversized = json!({"context":"x".repeat(MAX_CONTEXT_BYTES + 1)});
        assert!(store_context(&pool, "too-large", None, &oversized)
            .await
            .is_err());
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM working_memory_entries")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(remaining, 0);
    }
}
