use sqlx::{postgres::PgPoolOptions, PgPool};
use std::{env, time::Duration};

/// Connect to the local PostgreSQL instance and apply the versioned foundation
/// migrations. No connection is created unless CRAI_POSTGRES_URL is configured.
pub async fn connect_and_migrate_from_env() -> Result<Option<PgPool>, Box<dyn std::error::Error>> {
    let Some(url) = env::var("CRAI_POSTGRES_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    else {
        println!("CRAI PostgreSQL migration store: not configured; SQLite remains active.");
        return Ok(None);
    };

    let max_connections = env::var("CRAI_POSTGRES_MAX_CONNECTIONS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| (1..=64).contains(value))
        .unwrap_or(16);

    let pool = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(300))
        .max_lifetime(Duration::from_secs(1800))
        .connect(&url)
        .await?;

    sqlx::migrate!("./migrations/postgres").run(&pool).await?;

    let (version,): (i64,) =
        sqlx::query_as("SELECT COALESCE(MAX(version), 0)::BIGINT FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await?;

    println!(
        "CRAI PostgreSQL connected: max_connections={}, migration_version={}",
        max_connections, version
    );
    Ok(Some(pool))
}
