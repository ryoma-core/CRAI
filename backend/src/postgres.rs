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
            ("runtime", self.runtime.size() as usize, self.runtime.num_idle()),
            ("evidence", self.evidence.size() as usize, self.evidence.num_idle()),
            ("knowledge", self.knowledge.size() as usize, self.knowledge.num_idle()),
            ("telemetry", self.telemetry.size() as usize, self.telemetry.num_idle()),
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
