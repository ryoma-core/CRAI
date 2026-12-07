use serde_json::Value;
use sqlx::SqlitePool;
use std::time::Duration;
use tokio::time::{interval, MissedTickBehavior};

pub async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    // Keep the legacy expiry columns so existing User DB files remain compatible.
    // They are no longer used to expire or limit Working Memory.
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
        DROP INDEX IF EXISTS idx_working_memory_expiry;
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
    let encoded_bytes = i64::try_from(encoded.len()).unwrap_or(i64::MAX);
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

pub async fn release_run(pool: &SqlitePool, run_id: &str) -> Result<u64, sqlx::Error> {
    let result = sqlx::query("DELETE FROM working_memory_entries WHERE run_id = ?")
        .bind(run_id)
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
            // This worker only checkpoints SQLite WAL. It never expires or deletes
            // Working Memory; each run is removed by release_run after its answer
            // has been persisted successfully.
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
    async fn working_context_has_no_size_or_time_expiry_limit() {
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
