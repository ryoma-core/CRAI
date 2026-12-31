use sqlx::{postgres::PgPoolOptions, PgPool};
use std::{env, time::Duration};

/// Separate pools isolate bounded contexts while sharing one local PostgreSQL
/// database/cluster. Domain SQL must use schema-qualified table names.
#[derive(Clone)]
pub struct PostgresPools {
    pub user: PgPool,
    pub agent: PgPool,
    pub runtime: PgPool,
    pub evidence: PgPool,
    pub knowledge: PgPool,
    pub telemetry: PgPool,
}

impl PostgresPools {
    pub fn pool_limits(&self) -> [(&'static str, usize, usize); 6] {
        [
            ("user", self.user.size() as usize, self.user.num_idle()),
            ("agent", self.agent.size() as usize, self.agent.num_idle()),
            (
                "runtime",
                self.runtime.size() as usize,
                self.runtime.num_idle(),
            ),
            (
                "evidence",
                self.evidence.size() as usize,
                self.evidence.num_idle(),
            ),
            (
                "knowledge",
                self.knowledge.size() as usize,
                self.knowledge.num_idle(),
            ),
            (
                "telemetry",
                self.telemetry.size() as usize,
                self.telemetry.num_idle(),
            ),
        ]
    }
}

async fn open_pool(url: &str, env_name: &str, default_max: u32) -> Result<PgPool, sqlx::Error> {
    let max_connections = env::var(env_name)
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|value| (1..=32).contains(value))
        .unwrap_or(default_max);

    PgPoolOptions::new()
        .min_connections(1)
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(15))
        .idle_timeout(Duration::from_secs(300))
        .max_lifetime(Duration::from_secs(1800))
        .connect(url)
        .await
}

/// Connect to PostgreSQL and apply versioned migrations before opening domain pools.
/// No PostgreSQL connections are created unless CRAI_POSTGRES_URL is configured.
pub async fn connect_and_migrate_from_env(
) -> Result<Option<PostgresPools>, Box<dyn std::error::Error>> {
    let Some(url) = env::var("CRAI_POSTGRES_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    else {
        println!("CRAI PostgreSQL migration store: not configured; SQLite remains active.");
        return Ok(None);
    };

    let migration_pool = open_pool(&url, "CRAI_POSTGRES_MIGRATION_POOL_MAX", 2).await?;
    sqlx::migrate!("./migrations/postgres")
        .run(&migration_pool)
        .await?;
    let (version,): (i64,) =
        sqlx::query_as("SELECT COALESCE(MAX(version), 0)::BIGINT FROM _sqlx_migrations")
            .fetch_one(&migration_pool)
            .await?;
    migration_pool.close().await;

    let pools = PostgresPools {
        user: open_pool(&url, "CRAI_POSTGRES_USER_POOL_MAX", 4).await?,
        agent: open_pool(&url, "CRAI_POSTGRES_AGENT_POOL_MAX", 4).await?,
        runtime: open_pool(&url, "CRAI_POSTGRES_RUNTIME_POOL_MAX", 3).await?,
        evidence: open_pool(&url, "CRAI_POSTGRES_EVIDENCE_POOL_MAX", 2).await?,
        knowledge: open_pool(&url, "CRAI_POSTGRES_KNOWLEDGE_POOL_MAX", 2).await?,
        telemetry: open_pool(&url, "CRAI_POSTGRES_TELEMETRY_POOL_MAX", 1).await?,
    };

    println!(
        "CRAI PostgreSQL connected: migration_version={}, domain_pools=user/agent/runtime/evidence/knowledge/telemetry",
        version
    );
    for (name, size, idle) in pools.pool_limits() {
        println!(
            "CRAI PostgreSQL pool [{name}]: active={}, idle={idle}, size={size}",
            size.saturating_sub(idle)
        );
    }
    Ok(Some(pools))
}

/// Capture the current SQLite schema inventory in PostgreSQL without modifying
/// either SQLite source. Row counts are deliberately not collected at startup:
/// large knowledge/telemetry tables must not delay service availability.
pub async fn inventory_sqlite_schema(
    pools: &PostgresPools,
    user: &sqlx::SqlitePool,
    agent: &sqlx::SqlitePool,
) -> Result<(), Box<dyn std::error::Error>> {
    inventory_one_sqlite_database(&pools.runtime, "user", user).await?;
    inventory_one_sqlite_database(&pools.runtime, "agent", agent).await?;
    Ok(())
}

async fn inventory_one_sqlite_database(
    postgres: &PgPool,
    source_name: &str,
    sqlite: &sqlx::SqlitePool,
) -> Result<(), Box<dyn std::error::Error>> {
    use sqlx::Row;

    let tables = sqlx::query(
        "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )
    .fetch_all(sqlite)
    .await?;

    let table_count = tables.len();
    for table_row in tables {
        let table_name: String = table_row.try_get("name")?;
        let escaped_table = table_name.replace('"', "\"\"");
        let pragma = format!("PRAGMA table_info(\"{escaped_table}\")");
        let column_rows = sqlx::query(&pragma).fetch_all(sqlite).await?;

        let mut columns = Vec::with_capacity(column_rows.len());
        let mut primary_key_columns = Vec::new();
        for column_row in column_rows {
            let name: String = column_row.try_get("name")?;
            let declared_type: String = column_row.try_get("type")?;
            let not_null: i64 = column_row.try_get("notnull")?;
            let primary_key_order: i64 = column_row.try_get("pk")?;
            columns.push(serde_json::json!({
                "name": name,
                "declared_type": declared_type,
                "not_null": not_null != 0,
                "primary_key_order": primary_key_order
            }));
            if primary_key_order > 0 {
                primary_key_columns.push((primary_key_order, name));
            }
        }
        primary_key_columns.sort_by_key(|(order, _)| *order);
        let primary_key_columns = primary_key_columns
            .into_iter()
            .map(|(_, name)| name)
            .collect::<Vec<_>>();
        let columns_json = serde_json::to_value(columns)?;
        let primary_key_json = serde_json::to_value(primary_key_columns)?;
        let fingerprint = {
            use sha2::{Digest, Sha256};
            let encoded = serde_json::to_vec(&columns_json)?;
            hex::encode(Sha256::digest(encoded))
        };

        sqlx::query(
            r#"INSERT INTO runtime.sqlite_source_catalog
               (source_database, table_name, columns, primary_key_columns, schema_fingerprint, discovered_at)
               VALUES ($1, $2, $3, $4, $5, now())
               ON CONFLICT (source_database, table_name) DO UPDATE SET
                 columns = EXCLUDED.columns,
                 primary_key_columns = EXCLUDED.primary_key_columns,
                 schema_fingerprint = EXCLUDED.schema_fingerprint,
                 discovered_at = EXCLUDED.discovered_at"#,
        )
        .bind(source_name)
        .bind(&table_name)
        .bind(sqlx::types::Json(columns_json))
        .bind(sqlx::types::Json(primary_key_json))
        .bind(fingerprint)
        .execute(postgres)
        .await?;
    }

    println!(
        "CRAI PostgreSQL migration inventory [{source_name}]: {} SQLite tables inspected",
        table_count
    );
    Ok(())
}
