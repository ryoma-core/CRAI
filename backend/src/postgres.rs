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
    verify_postgres_foundation(&migration_pool, version).await?;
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

/// Verify the migrated PostgreSQL foundation before opening domain pools.
/// This is a fail-closed startup contract check, not a SQLite cutover check.
async fn verify_postgres_foundation(
    pool: &PgPool,
    migration_version: i64,
) -> Result<(), Box<dyn std::error::Error>> {
    const REQUIRED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    const REQUIRED_MIGRATION_VERSION: i64 = 81;
    if migration_version < REQUIRED_MIGRATION_VERSION {
        return Err(format!(
            "PostgreSQL migration version {migration_version} is below required version {REQUIRED_MIGRATION_VERSION} (latest required PostgreSQL domain and Outbox recovery schema)"
        )
        .into());
    }
    for schema in REQUIRED_SCHEMAS {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.schemata WHERE schema_name=$1)",
        )
        .bind(schema)
        .fetch_one(pool)
        .await?;
        if !exists {
            return Err(format!("required PostgreSQL schema is missing: {schema}").into());
        }
    }
    for (schema, table) in [
        ("runtime", "sqlite_source_catalog"),
        ("runtime", "sqlite_table_contract_reviews"),
        ("runtime", "migration_table_runs"),
        ("runtime", "sqlite_ddl_approvals"),
        ("runtime", "sqlite_contract_dependency_order"),
        ("user_domain", "conversations"),
        ("user_domain", "messages"),
        ("user_domain", "attachments"),
        ("agent", "navigation_source_catalog"),
        ("agent", "navigation_traces"),
        ("agent", "navigation_query_links"),
        ("agent", "cognitive_memory_nodes"),
        ("agent", "asset_projects"),
        ("agent", "asset_agents"),
        ("agent", "asset_game_project_directories"),
        ("agent", "asset_pairing_codes"),
        ("agent", "asset_agent_commands"),
        ("agent", "asset_directories"),
        ("agent", "asset_jobs"),
        ("agent", "asset_artifacts"),
        ("agent", "asset_promotions"),
        ("agent", "asset_conversation_messages"),
        ("agent", "agent_execution_spans"),
        ("agent", "agent_task_dispatches"),
        ("evidence", "query_executions"),
        ("evidence", "retrieval_runs"),
        ("evidence", "retrieval_channel_hits"),
        ("evidence", "retrieval_fallbacks"),
        ("runtime", "domain_migration_state"),
        ("runtime", "domain_outbox"),
        ("runtime", "domain_outbox_deliveries"),
        ("runtime", "domain_outbox_required_consumers"),
        ("runtime", "domain_outbox_recovery_audit"),
        ("runtime", "domain_cutover_audit"),
        ("runtime", "runtime_admission_limits"),
        ("runtime", "runtime_admission_waiters"),
        ("runtime", "runtime_admission_leases"),
        ("runtime", "agent_runtime_probe_health"),
        ("runtime", "agent_runtime_pool_leases"),
        ("agent", "agent_experience_revisions"),
        ("agent", "agent_experiences"),
        ("agent", "agent_experience_consolidations"),
        ("agent", "agent_experience_embedding_consolidations"),
        ("agent", "projects"),
        ("agent", "snapshots"),
        ("agent", "snapshot_blobs"),
        ("agent", "snapshot_files"),
        ("agent", "workspace_scan_runs"),
        ("agent", "workspace_files"),
        ("agent", "workspace_semantic_files"),
        ("agent", "project_tasks"),
        ("agent", "project_dag_schedulers"),
        ("agent", "agent_run_patch_batches"),
        ("agent", "project_patch_proposals"),
        ("agent", "project_patch_batches"),
        ("agent", "project_patch_batch_items"),
        ("agent", "project_patch_batch_rollbacks"),
        ("agent", "project_patch_events"),
        ("agent", "project_patch_locks"),
        ("agent", "project_permission_grants"),
        ("agent", "system_permission_grants"),
        ("agent", "system_permission_audit"),
        ("runtime", "cross_system_events"),
        ("runtime", "project_execution_audit"),
        ("runtime", "cross_system_projection_checkpoints"),
        ("runtime", "agent_runtime_pool_leases"),
        ("telemetry", "native_runtime_telemetry"),
        ("telemetry", "native_moe_layer_telemetry"),
        ("knowledge", "research_requests"),
        ("knowledge", "research_candidates"),
        ("knowledge", "sources"),
        ("knowledge", "source_versions"),
        ("knowledge", "artifacts"),
        ("knowledge", "artifact_terms"),
        ("knowledge", "claims"),
        ("knowledge", "acquisition_evaluation_datasets"),
        ("knowledge", "acquisition_evaluation_cases"),
        ("knowledge", "acquisition_evaluations"),
        ("agent", "cognitive_memory_relations"),
        ("agent", "knowledge_graph_entities"),
        ("agent", "knowledge_graph_entity_aliases"),
        ("agent", "knowledge_graph_relations"),
        ("agent", "asset_research_jobs"),
        ("agent", "asset_research_sources"),
        ("agent", "asset_research_claims"),
        ("agent", "asset_research_claim_reviews"),
        ("agent", "asset_research_claim_relations"),
        ("agent", "asset_design_briefs"),
        ("agent", "engineering_resource_policies"),
        ("agent", "engineering_resource_samples"),
        ("agent", "engineering_llm_request_metrics"),
        ("agent", "engineering_observability_events"),
        ("agent", "engineering_fault_injection_runs"),
        ("agent", "cognitive_experience_lifecycle_events"),
        ("agent", "cognitive_experience_evaluation_cursors"),
        ("agent", "acceptance_test_links"),
        ("agent", "compiler_checks"),
        ("agent", "agent_run_verification_checks"),
        ("user_domain", "working_memory_entries"),
        ("user_domain", "working_memory_retrieval_items"),
        ("user_domain", "cold_archives"),
        ("user_domain", "cold_archive_conversations"),
        ("user_domain", "cold_archive_terms"),
        ("agent", "independent_completion_judgements"),
        ("agent", "cognitive_profiles"),
        ("agent", "cognitive_experiences"),
        ("agent", "navigation_knowledge_chunk_terms"),
        ("agent", "navigation_generation_chunk_index_state"),
    ] {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.tables WHERE table_schema=$1 AND table_name=$2)",
        ).bind(schema).bind(table).fetch_one(pool).await?;
        if !exists {
            return Err(format!(
                "required PostgreSQL migration table is missing: {schema}.{table}"
            )
            .into());
        }
    }
    let unguarded:i64=sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM runtime.domain_write_guard_coverage()
         WHERE NOT row_guard OR NOT truncate_guard"
    ).fetch_one(pool).await?;
    if unguarded>0 {
        let sample:Vec<(String,String)>=sqlx::query_as(
            "SELECT schema_name,table_name FROM runtime.domain_write_guard_coverage()
             WHERE NOT row_guard OR NOT truncate_guard ORDER BY schema_name,table_name LIMIT 20"
        ).fetch_all(pool).await?;
        return Err(format!("PostgreSQL domain write guard coverage is incomplete: unguarded_tables={unguarded}, sample={sample:?}").into());
    }
    let pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::BIGINT FROM _sqlx_migrations WHERE success=false")
            .fetch_one(pool)
            .await?;
    if pending != 0 {
        return Err(format!("PostgreSQL has {pending} failed SQLx migration records").into());
    }
    Ok(())
}

/// Append an idempotent outbox event. Call this inside the same transaction
/// that mutates the owning aggregate to preserve the transactional outbox rule.
pub async fn pg_enqueue_domain_outbox(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    event_id: &str,
    domain: &str,
    aggregate_type: &str,
    aggregate_id: &str,
    event_type: &str,
    payload: &serde_json::Value,
    idempotency_key: &str,
    source_revision: i64,
) -> Result<bool, sqlx::Error> {
    // Durable Agent, Knowledge and Asset records remain in PostgreSQL.
    // These workers confirm the committed outbox event or perform the explicit
    // PostgreSQL archive side effect; they do not create permanent ES copies.
    let consumer = match domain {
        "agent" => Some("crai-postgres-agent-event-confirm-v1"),
        "knowledge" => Some("crai-postgres-knowledge-confirm-v1"),
        "asset" => Some("crai-postgres-asset-event-confirm-v1"),
        "evidence" => Some("crai-postgres-evidence-event-confirm-v1"),
        _ => None,
    };
    let required_consumer_count = if consumer.is_some() { 1_i32 } else { 0_i32 };
    let result = sqlx::query(
        "INSERT INTO runtime.domain_outbox
         (event_id,domain,aggregate_type,aggregate_id,event_type,schema_version,payload,idempotency_key,source_revision,required_consumer_count)
         VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9) ON CONFLICT(idempotency_key) DO NOTHING"
    ).bind(event_id).bind(domain).bind(aggregate_type).bind(aggregate_id)
     .bind(event_type).bind(payload).bind(idempotency_key).bind(source_revision)
     .bind(required_consumer_count)
     .execute(&mut **tx).await?;
    let inserted = result.rows_affected() == 1;
    if inserted {
        if let Some(consumer) = consumer {
            sqlx::query(
                "INSERT INTO runtime.domain_outbox_required_consumers(event_id,consumer)
                 VALUES($1,$2)"
            ).bind(event_id).bind(consumer).execute(&mut **tx).await?;
        }
    }
    Ok(inserted)
}

/// Lease ready outbox events without allowing two workers to claim the same row.
pub async fn pg_claim_domain_outbox(
    pool: &PgPool,
    domain: &str,
    worker: &str,
    limit: i64,
    lease_seconds: i64,
) -> Result<Vec<serde_json::Value>, sqlx::Error> {
    if domain.trim().is_empty() || worker.trim().is_empty() {
        return Err(sqlx::Error::Protocol("outbox domain and worker must be non-empty".into()));
    }
    let rows = sqlx::query_scalar::<_, serde_json::Value>(
        "WITH candidates AS (
            SELECT event_id FROM runtime.domain_outbox
            WHERE domain=$1 AND processed_at IS NULL AND dead_lettered_at IS NULL
              AND available_at <= now()
              AND (lease_expires_at IS NULL OR lease_expires_at <= now())
              AND attempt_count < max_attempts
            ORDER BY occurred_at,event_id
            FOR UPDATE SKIP LOCKED LIMIT $3
         )
         UPDATE runtime.domain_outbox AS event
         SET lease_owner=$2, lease_generation=lease_generation+1,
             lease_expires_at=now()+make_interval(secs => $4::INT),
             attempt_count=attempt_count+1
         FROM candidates WHERE event.event_id=candidates.event_id
         RETURNING jsonb_build_object(
           'event_id',event.event_id,'domain',event.domain,'aggregate_type',event.aggregate_type,
           'aggregate_id',event.aggregate_id,'event_type',event.event_type,
           'schema_version',event.schema_version,'payload',event.payload,
           'idempotency_key',event.idempotency_key,'source_revision',event.source_revision,
           'lease_generation',event.lease_generation,'required_consumer_count',event.required_consumer_count
         )",
    )
    .bind(domain).bind(worker).bind(limit.clamp(1, 250) as i32)
    .bind(lease_seconds.clamp(5, 3600) as i32)
    .fetch_all(pool).await?;
    Ok(rows)
}

/// Extend an outbox lease only while the exact owner/generation is still
/// current and unexpired. A stale worker cannot resurrect an expired lease.
pub async fn pg_renew_domain_outbox_lease(
    pool:&PgPool,
    event_id:&str,
    worker:&str,
    lease_generation:i64,
    lease_seconds:i64,
)->Result<bool,sqlx::Error>{
    if event_id.trim().is_empty() || worker.trim().is_empty() || lease_generation<1 {
        return Ok(false);
    }
    let updated=sqlx::query(
        "UPDATE runtime.domain_outbox
         SET lease_expires_at=now()+make_interval(secs => $4::INT)
         WHERE event_id=$1 AND lease_owner=$2 AND lease_generation=$3
           AND lease_expires_at>now() AND processed_at IS NULL AND dead_lettered_at IS NULL"
    ).bind(event_id).bind(worker).bind(lease_generation)
     .bind(lease_seconds.clamp(5,3600) as i32).execute(pool).await?;
    Ok(updated.rows_affected()==1)
}

/// Register the exact consumer set required to complete an outbox event.
/// Registration is immutable: replaying the same set is idempotent, while
/// attempting to replace it is rejected. Call before the event is claimed.
pub async fn pg_register_domain_outbox_consumers(
    pool: &PgPool,
    event_id: &str,
    consumers: &[String],
) -> Result<bool, String> {
    if event_id.trim().is_empty() || consumers.is_empty() || consumers.len() > 64 {
        return Err("Outbox consumer contract requires an event ID and 1..=64 consumers".into());
    }
    let mut normalized = consumers.iter().map(|v| v.trim().to_owned()).collect::<Vec<_>>();
    if normalized.iter().any(|v| v.is_empty() || v.len() > 128) {
        return Err("Outbox consumer identities must be non-empty and at most 128 bytes".into());
    }
    normalized.sort();
    normalized.dedup();
    if normalized.len() != consumers.len() {
        return Err("Outbox consumer contract contains duplicate identities".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let required: Option<i32> = sqlx::query_scalar(
        "SELECT required_consumer_count FROM runtime.domain_outbox
         WHERE event_id=$1 AND processed_at IS NULL AND dead_lettered_at IS NULL
           AND attempt_count=0 AND lease_owner IS NULL
         FOR UPDATE"
    ).bind(event_id).fetch_optional(&mut *tx).await.map_err(|e| e.to_string())?;
    let Some(required) = required else {
        return Err("Outbox event is missing, processed, or dead-lettered".into());
    };
    if required < 1 || required as usize != normalized.len() {
        return Err(format!(
            "Outbox consumer contract count mismatch: event requires {required}, supplied {}",
            normalized.len()
        ));
    }
    let existing: Vec<String> = sqlx::query_scalar(
        "SELECT consumer FROM runtime.domain_outbox_required_consumers
         WHERE event_id=$1 ORDER BY consumer"
    ).bind(event_id).fetch_all(&mut *tx).await.map_err(|e| e.to_string())?;
    if !existing.is_empty() {
        if existing == normalized {
            tx.commit().await.map_err(|e| e.to_string())?;
            return Ok(false);
        }
        return Err("Outbox consumer contract is immutable and already differs".into());
    }
    for consumer in &normalized {
        sqlx::query(
            "INSERT INTO runtime.domain_outbox_required_consumers(event_id,consumer)
             VALUES($1,$2)"
        ).bind(event_id).bind(consumer).execute(&mut *tx).await.map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}

/// Confirm that a claimed domain event is still the exact durable PostgreSQL
/// outbox record returned to the worker. No Elasticsearch projection is involved.
pub async fn pg_verify_domain_outbox_event(
    pool: &PgPool,
    event_id: &str,
    domain: &str,
    event_type: &str,
    payload: &serde_json::Value,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM runtime.domain_outbox
            WHERE event_id=$1 AND domain=$2 AND event_type=$3
              AND payload=$4::jsonb
        )"
    ).bind(event_id).bind(domain).bind(event_type).bind(payload)
     .fetch_one(pool).await
}

/// Acknowledge delivery only for the exact lease generation returned by claim.
pub async fn pg_ack_domain_outbox(
    pool: &PgPool,
    event_id: &str,
    worker: &str,
    lease_generation: i64,
    consumer: &str,
    result_digest: Option<&str>,
) -> Result<bool, sqlx::Error> {
    if consumer.trim().is_empty() { return Ok(false); }
    let mut tx = pool.begin().await?;
    let required: Option<i32> = sqlx::query_scalar(
        "SELECT required_consumer_count FROM runtime.domain_outbox
         WHERE event_id=$1 AND lease_owner=$2 AND lease_generation=$3
           AND processed_at IS NULL AND dead_lettered_at IS NULL
           AND lease_expires_at > now()
         FOR UPDATE"
    ).bind(event_id).bind(worker).bind(lease_generation)
      .fetch_optional(&mut *tx).await?;
    let Some(required) = required else { return Ok(false); };
    if required > 0 {
        let registered: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime.domain_outbox_required_consumers WHERE event_id=$1"
        ).bind(event_id).fetch_one(&mut *tx).await?;
        if registered != i64::from(required) {
            return Ok(false);
        }
        let is_required: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM runtime.domain_outbox_required_consumers
             WHERE event_id=$1 AND consumer=$2)"
        ).bind(event_id).bind(consumer).fetch_one(&mut *tx).await?;
        if !is_required {
            return Ok(false);
        }
    }
    let prior_digest: Option<Option<String>> = sqlx::query_scalar(
        "SELECT result_digest FROM runtime.domain_outbox_deliveries
         WHERE event_id=$1 AND consumer=$2 FOR UPDATE"
    ).bind(event_id).fetch_optional(&mut *tx).await?;
    if let Some(prior_digest) = prior_digest {
        if prior_digest.as_deref() != result_digest {
            return Err(sqlx::Error::Protocol(
                "Outbox consumer replay produced a different result digest".into()
            ));
        }
    } else {
        sqlx::query(
            "INSERT INTO runtime.domain_outbox_deliveries(event_id,consumer,result_digest)
             VALUES($1,$2,$3)"
        ).bind(event_id).bind(consumer).bind(result_digest)
          .execute(&mut *tx).await?;
    }
    let delivered: i64 = if required > 0 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime.domain_outbox_deliveries delivery
             JOIN runtime.domain_outbox_required_consumers required
               ON required.event_id=delivery.event_id AND required.consumer=delivery.consumer
             WHERE delivery.event_id=$1"
        ).bind(event_id).fetch_one(&mut *tx).await?
    } else {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime.domain_outbox_deliveries WHERE event_id=$1"
        ).bind(event_id).fetch_one(&mut *tx).await?
    };
    let complete=delivered >= i64::from(required);
    let updated=sqlx::query(
        "UPDATE runtime.domain_outbox SET
           processed_at=CASE WHEN $4 THEN now() ELSE NULL END,
           lease_owner=CASE WHEN $4 THEN NULL ELSE lease_owner END,
           lease_expires_at=CASE WHEN $4 THEN NULL ELSE lease_expires_at END
         WHERE event_id=$1 AND lease_owner=$2 AND lease_generation=$3
           AND lease_expires_at > now()
           AND processed_at IS NULL AND dead_lettered_at IS NULL"
    ).bind(event_id).bind(worker).bind(lease_generation).bind(complete)
      .execute(&mut *tx).await?;
    if updated.rows_affected()!=1 { return Ok(false); }
    tx.commit().await?;
    Ok(true)
}

/// Return operational counts for one domain's transactional outbox.
/// This is read-only and intentionally exposes dead letters and expired leases
/// rather than silently repairing or requeueing them.
pub async fn pg_domain_outbox_health_report(
    pool: &PgPool,
    domain: &str,
) -> Result<serde_json::Value, String> {
    if !matches!(domain, "user" | "agent" | "asset" | "runtime" | "evidence" | "knowledge" | "telemetry") {
        return Err("Invalid domain outbox health-report domain".into());
    }
    let row = sqlx::query(
        "SELECT
           COUNT(*) FILTER (WHERE processed_at IS NULL AND dead_lettered_at IS NULL)::bigint AS pending,
           COUNT(*) FILTER (WHERE processed_at IS NULL AND dead_lettered_at IS NULL AND available_at <= now() AND (lease_expires_at IS NULL OR lease_expires_at <= now()))::bigint AS ready,
           COUNT(*) FILTER (WHERE processed_at IS NULL AND dead_lettered_at IS NULL AND lease_expires_at > now())::bigint AS leased,
           COUNT(*) FILTER (WHERE processed_at IS NULL AND dead_lettered_at IS NULL AND lease_expires_at <= now() AND lease_owner IS NOT NULL)::bigint AS expired_leases,
           COUNT(*) FILTER (WHERE processed_at IS NULL AND dead_lettered_at IS NULL AND attempt_count >= max_attempts AND (lease_expires_at IS NULL OR lease_expires_at <= now()))::bigint AS exhausted_not_dead_lettered,
           COUNT(*) FILTER (WHERE dead_lettered_at IS NOT NULL)::bigint AS dead_lettered,
           COUNT(*) FILTER (WHERE processed_at IS NOT NULL)::bigint AS processed,
           COUNT(*) FILTER (WHERE processed_at IS NULL AND dead_lettered_at IS NULL AND required_consumer_count > 0)::bigint AS requiring_consumers
         FROM runtime.domain_outbox WHERE domain=$1"
    ).bind(domain).fetch_one(pool).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let pending: i64 = row.try_get("pending").map_err(|e|e.to_string())?;
    let ready: i64 = row.try_get("ready").map_err(|e|e.to_string())?;
    let leased: i64 = row.try_get("leased").map_err(|e|e.to_string())?;
    let expired_leases: i64 = row.try_get("expired_leases").map_err(|e|e.to_string())?;
    let exhausted: i64 = row.try_get("exhausted_not_dead_lettered").map_err(|e|e.to_string())?;
    let dead_lettered: i64 = row.try_get("dead_lettered").map_err(|e|e.to_string())?;
    let processed: i64 = row.try_get("processed").map_err(|e|e.to_string())?;
    let requiring_consumers: i64 = row.try_get("requiring_consumers").map_err(|e|e.to_string())?;
    let incomplete_deliveries: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM runtime.domain_outbox event
         WHERE event.domain=$1 AND event.required_consumer_count > 0
           AND (
             (SELECT COUNT(*) FROM runtime.domain_outbox_required_consumers required
              WHERE required.event_id=event.event_id) <> event.required_consumer_count
             OR
             (event.processed_at IS NOT NULL AND
               (SELECT COUNT(*) FROM runtime.domain_outbox_deliveries delivery
                JOIN runtime.domain_outbox_required_consumers required
                  ON required.event_id=delivery.event_id AND required.consumer=delivery.consumer
                WHERE delivery.event_id=event.event_id) <> event.required_consumer_count)
             OR
             (event.processed_at IS NULL AND
               (SELECT COUNT(*) FROM runtime.domain_outbox_deliveries delivery
                JOIN runtime.domain_outbox_required_consumers required
                  ON required.event_id=delivery.event_id AND required.consumer=delivery.consumer
                WHERE delivery.event_id=event.event_id) > event.required_consumer_count)
           )"
    ).bind(domain).fetch_one(pool).await.map_err(|e|e.to_string())?;
    let unexpected_deliveries: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM runtime.domain_outbox_deliveries delivery
         JOIN runtime.domain_outbox event ON event.event_id=delivery.event_id
         WHERE event.domain=$1 AND event.required_consumer_count > 0
           AND NOT EXISTS (
             SELECT 1 FROM runtime.domain_outbox_required_consumers required
             WHERE required.event_id=delivery.event_id AND required.consumer=delivery.consumer
           )"
    ).bind(domain).fetch_one(pool).await.map_err(|e|e.to_string())?;
    Ok(serde_json::json!({
        "domain":domain,
        "pending":pending,"ready":ready,"leased":leased,
        "expired_leases":expired_leases,
        "exhausted_not_dead_lettered":exhausted,
        "dead_lettered":dead_lettered,"processed":processed,
        "requiring_consumers":requiring_consumers,
        "incomplete_consumer_delivery":incomplete_deliveries,
        "unexpected_consumer_delivery":unexpected_deliveries,
        "requires_operator_attention":expired_leases>0 || exhausted>0 || dead_lettered>0 || incomplete_deliveries>0 || unexpected_deliveries>0
    }))
}

/// Require one cutover domain's outbox (including Asset events owned by
/// the Agent cutover) to be completely quiescent before freeze/approval.
async fn pg_assert_domain_outbox_quiescent(
    pool: &PgPool,
    domain: &str,
) -> Result<(), String> {
    let domains: &[&str] = match domain {
        "agent" => &["agent", "asset"],
        "user" | "runtime" | "evidence" | "knowledge" | "telemetry" => &[domain],
        _ => return Err(format!("Unsupported cutover outbox domain: {domain}")),
    };
    for outbox_domain in domains {
        let report = pg_domain_outbox_health_report(pool, outbox_domain).await?;
        let fields = [
            "pending",
            "leased",
            "expired_leases",
            "exhausted_not_dead_lettered",
            "dead_lettered",
            "incomplete_consumer_delivery",
            "unexpected_consumer_delivery",
        ];
        let mut nonzero = Vec::new();
        for field in fields {
            let count = report.get(field).and_then(serde_json::Value::as_i64).unwrap_or(-1);
            if count != 0 {
                nonzero.push(format!("{field}={count}"));
            }
        }
        if !nonzero.is_empty() {
            return Err(format!(
                "OUTBOX_NOT_QUIESCENT: cutover_domain={domain}, outbox_domain={outbox_domain}, {}",
                nonzero.join(", ")
            ));
        }
    }
    Ok(())
}

/// Fail-closed cutover gate for transactional outbox domains.
/// A domain is ready only when no pending, leased, expired, exhausted,
/// dead-lettered, incomplete, or unexpected deliveries remain.
pub async fn pg_assert_domain_outbox_cutover_ready(
    pool: &PgPool,
) -> Result<serde_json::Value, String> {
    let mut reports = Vec::new();
    let mut blocked = Vec::new();
    for domain in ["user", "agent", "asset", "runtime", "evidence", "knowledge", "telemetry"] {
        let report = pg_domain_outbox_health_report(pool, domain).await?;
        let pending = report.get("pending").and_then(serde_json::Value::as_i64).unwrap_or(-1);
        let leased = report.get("leased").and_then(serde_json::Value::as_i64).unwrap_or(-1);
        let expired = report.get("expired_leases").and_then(serde_json::Value::as_i64).unwrap_or(-1);
        let exhausted = report.get("exhausted_not_dead_lettered").and_then(serde_json::Value::as_i64).unwrap_or(-1);
        let dead = report.get("dead_lettered").and_then(serde_json::Value::as_i64).unwrap_or(-1);
        let incomplete = report.get("incomplete_consumer_delivery").and_then(serde_json::Value::as_i64).unwrap_or(-1);
        let unexpected = report.get("unexpected_consumer_delivery").and_then(serde_json::Value::as_i64).unwrap_or(-1);
        let ready = [pending, leased, expired, exhausted, dead, incomplete, unexpected].iter().all(|v| *v == 0);
        if !ready { blocked.push(domain); }
        reports.push(report);
    }
    Ok(serde_json::json!({
        "ready":blocked.is_empty(),
        "blocked_domains":blocked,
        "domains":reports
    }))
}

/// Release a failed delivery only when the caller still owns the exact lease generation.
pub async fn pg_nack_domain_outbox(
    pool: &PgPool,
    event_id: &str,
    worker: &str,
    lease_generation: i64,
    error: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE runtime.domain_outbox
         SET last_error=left($4,4000),
             dead_lettered_at=CASE WHEN attempt_count >= max_attempts THEN now() ELSE NULL END,
             available_at=CASE WHEN attempt_count >= max_attempts THEN available_at
                 ELSE now() + make_interval(secs => LEAST(3600, (5 * power(2, LEAST(attempt_count,9)))::INT)) END,
             lease_owner=NULL,lease_expires_at=NULL
         WHERE event_id=$1 AND lease_owner=$2 AND lease_generation=$3
           AND lease_expires_at > now()
           AND processed_at IS NULL AND dead_lettered_at IS NULL"
    ).bind(event_id).bind(worker).bind(lease_generation).bind(error)
      .execute(pool).await?;
    Ok(result.rows_affected() == 1)
}

/// Move expired events that exhausted their retry budget into dead-letter state.
/// This is safe to call periodically and is idempotent.
pub async fn pg_dead_letter_exhausted_domain_outbox(
    pool: &PgPool,
    limit: i64,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "WITH exhausted AS (
            SELECT event_id FROM runtime.domain_outbox
            WHERE processed_at IS NULL AND dead_lettered_at IS NULL
              AND attempt_count >= max_attempts
              AND (lease_expires_at IS NULL OR lease_expires_at <= now())
            ORDER BY occurred_at,event_id
            FOR UPDATE SKIP LOCKED LIMIT $1
         )
         UPDATE runtime.domain_outbox AS event
         SET dead_lettered_at=now(),lease_owner=NULL,lease_expires_at=NULL,
             last_error=COALESCE(last_error,'retry budget exhausted')
         FROM exhausted WHERE event.event_id=exhausted.event_id",
    )
    .bind(limit.clamp(1, 1000) as i32)
    .execute(pool)
    .await?;
    Ok(result.rows_affected())
}

/// Explicitly requeue a dead-letter event after operator review. The audit
/// reason is mandatory and recorded before the event becomes claimable again.
pub async fn pg_requeue_domain_outbox(
    pool: &PgPool,
    event_id: &str,
    actor: &str,
    reason: &str,
) -> Result<bool, sqlx::Error> {
    // Operator identity and rationale are part of the recovery audit contract.
    // Reject empty/oversized input before opening a transaction or changing state.
    if event_id.trim().is_empty()
        || actor.trim().is_empty()
        || actor.len() > 256
        || reason.trim().is_empty()
        || reason.len() > 4000
    {
        return Err(sqlx::Error::Protocol(
            "Outbox requeue requires event ID, operator identity, and a 1..=4000 byte reason (actor <=256 bytes)".into()
        ));
    }
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT domain,attempt_count FROM runtime.domain_outbox
         WHERE event_id=$1 AND dead_lettered_at IS NOT NULL FOR UPDATE"
    ).bind(event_id).fetch_optional(&mut *tx).await?;
    let Some(row) = row else {
        return Ok(false);
    };
    use sqlx::Row;
    let domain: String = row.try_get("domain")?;
    let prior_attempt_count: i32 = row.try_get("attempt_count")?;
    sqlx::query(
        "INSERT INTO runtime.domain_outbox_recovery_audit
         (event_id,domain,action,actor,reason,prior_attempt_count)
         VALUES($1,$2,'requeue',$3,$4,$5)",
    )
    .bind(event_id)
    .bind(&domain)
    .bind(actor)
    .bind(reason)
    .bind(prior_attempt_count)
    .execute(&mut *tx)
    .await?;
    let updated = sqlx::query(
        "UPDATE runtime.domain_outbox SET dead_lettered_at=NULL,attempt_count=0,
         available_at=now(),lease_owner=NULL,lease_expires_at=NULL,last_error=NULL
         WHERE event_id=$1 AND dead_lettered_at IS NOT NULL",
    )
    .bind(event_id)
    .execute(&mut *tx)
    .await?;
    if updated.rows_affected() != 1 {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

/// Explicit fail-closed gate. A domain cannot be switched until a verified
/// digest is present and the cutover approval was recorded by an operator.
pub async fn pg_assert_domain_cutover_ready(pool: &PgPool, domain: &str) -> Result<(), String> {
    let ready: bool = sqlx::query_scalar(
        "SELECT EXISTS(
           SELECT 1 FROM runtime.domain_migration_state
           WHERE domain=$1 AND status='cutover'
             AND source_digest IS NOT NULL AND source_digest=target_digest
             AND parity_verified_at IS NOT NULL AND cutover_approved_at IS NOT NULL
         )",
    )
    .bind(domain)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    if ready {
        Ok(())
    } else {
        Err(format!("CUTOVER_NOT_READY: domain={domain}"))
    }
}

/// Shared Runtime admission request, equivalent to the SQLite RuntimeManager
/// command. Priority uses the existing Background=0, Normal=1, Interactive=2.
#[derive(Debug, Clone)]
pub struct PgRuntimeAdmissionAttempt {
    pub endpoint_key: String,
    pub waiter_id: String,
    pub lease_id: String,
    pub limit: i32,
    pub priority: i32,
    pub now_unix: i64,
    pub waiter_expires_at_unix: i64,
    pub lease_expires_at_unix: i64,
}

/// Enqueue or refresh a Runtime admission waiter. This is deliberately separate
/// from slot acquisition so a caller can poll without losing queue position.
pub async fn pg_enqueue_runtime_admission_waiter(
    pool: &PgPool,
    waiter_id: &str,
    endpoint_key: &str,
    priority: i32,
    now_unix: i64,
    expires_at_unix: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO runtime.runtime_admission_waiters
         (waiter_id,endpoint_key,priority,enqueued_at_unix,expires_at_unix)
         VALUES($1,$2,$3,$4,$5)
         ON CONFLICT(waiter_id) DO UPDATE SET
           endpoint_key=EXCLUDED.endpoint_key,
           expires_at_unix=EXCLUDED.expires_at_unix",
    )
    .bind(waiter_id)
    .bind(endpoint_key)
    .bind(priority.clamp(0, 2))
    .bind(now_unix)
    .bind(expires_at_unix)
    .execute(pool)
    .await?;
    Ok(())
}

/// Atomically acquire one shared Runtime slot for the queue head.
/// PostgreSQL row locks serialize capacity changes and SKIP LOCKED is not used
/// for waiters because strict priority/aging order must be preserved.
pub async fn pg_runtime_admission_attempt(
    pool: &PgPool,
    command: &PgRuntimeAdmissionAttempt,
) -> Result<bool, String> {
    if command.limit < 1 || command.limit > 16 {
        return Err("Runtime admission limit must be between 1 and 16".into());
    }
    if command.priority < 0 || command.priority > 2 {
        return Err("Runtime admission priority must be between 0 and 2".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query("DELETE FROM runtime.runtime_admission_leases WHERE expires_at_unix <= $1")
        .bind(command.now_unix)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    sqlx::query("DELETE FROM runtime.runtime_admission_waiters WHERE expires_at_unix <= $1")
        .bind(command.now_unix)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;

    sqlx::query(
        "INSERT INTO runtime.runtime_admission_limits(endpoint_key,max_in_flight,updated_at_unix)
         VALUES($1,$2,$3) ON CONFLICT(endpoint_key) DO NOTHING",
    )
    .bind(&command.endpoint_key)
    .bind(command.limit)
    .bind(command.now_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;

    let persisted: i32 = sqlx::query_scalar(
        "SELECT max_in_flight FROM runtime.runtime_admission_limits
         WHERE endpoint_key=$1 FOR UPDATE",
    )
    .bind(&command.endpoint_key)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if persisted != command.limit {
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM runtime.runtime_admission_leases
             WHERE endpoint_key=$1 AND expires_at_unix>$2",
        )
        .bind(&command.endpoint_key)
        .bind(command.now_unix)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        if active > 0 {
            return Err(format!(
                "Runtime admission capacity mismatch: database={persisted}, process={}",
                command.limit
            ));
        }
        sqlx::query(
            "UPDATE runtime.runtime_admission_limits SET max_in_flight=$2,updated_at_unix=$3
             WHERE endpoint_key=$1",
        )
        .bind(&command.endpoint_key)
        .bind(command.limit)
        .bind(command.now_unix)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    }

    let queue_head: Option<String> = sqlx::query_scalar(
        "SELECT waiter_id FROM runtime.runtime_admission_waiters
         WHERE endpoint_key=$1
         ORDER BY LEAST(2,priority + GREATEST(0,$2-enqueued_at_unix)/30) DESC,
                  enqueued_at_unix,waiter_id
         LIMIT 1",
    )
    .bind(&command.endpoint_key)
    .bind(command.now_unix)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if queue_head.as_deref() != Some(command.waiter_id.as_str()) {
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }

    let acquired = sqlx::query(
        "INSERT INTO runtime.runtime_admission_leases
         (endpoint_key,slot_index,lease_id,expires_at_unix,created_at_unix)
         SELECT $1,slots.slot_index,$2,$3,$4
         FROM generate_series(0,$5 - 1) AS slots(slot_index)
         WHERE NOT EXISTS (
           SELECT 1 FROM runtime.runtime_admission_leases AS lease
           WHERE lease.endpoint_key=$1 AND lease.slot_index=slots.slot_index
         )
         ORDER BY slots.slot_index LIMIT 1
         ON CONFLICT(endpoint_key,slot_index) DO NOTHING",
    )
    .bind(&command.endpoint_key)
    .bind(&command.lease_id)
    .bind(command.lease_expires_at_unix)
    .bind(command.now_unix)
    .bind(command.limit)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;

    let owns_lease: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM runtime.runtime_admission_leases WHERE lease_id=$1)",
    )
    .bind(&command.lease_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if owns_lease {
        sqlx::query("DELETE FROM runtime.runtime_admission_waiters WHERE waiter_id=$1")
            .bind(&command.waiter_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(owns_lease && acquired.rows_affected() > 0)
}

/// Renew only a live lease. An expired lease cannot be resurrected by a late worker.
pub async fn pg_renew_runtime_admission_lease(
    pool: &PgPool,
    lease_id: &str,
    now_unix: i64,
    expires_at_unix: i64,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE runtime.runtime_admission_leases SET expires_at_unix=$3
         WHERE lease_id=$1 AND expires_at_unix>$2",
    )
    .bind(lease_id)
    .bind(now_unix)
    .bind(expires_at_unix)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Release a Runtime slot and its waiter entry idempotently.
pub async fn pg_release_runtime_admission_lease(
    pool: &PgPool,
    lease_id: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM runtime.runtime_admission_leases WHERE lease_id=$1")
        .bind(lease_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

/// PostgreSQL User-domain repository primitives. These remain opt-in until
/// call sites are migrated and data parity is verified.
#[derive(Debug, Clone, PartialEq, Eq)]
/// Fetch a durable Agent run by immutable run/project identity.
pub async fn pg_get_agent_run(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
) -> Result<Option<PgAgentRun>, sqlx::Error> {
    use sqlx::Row;
    let row = sqlx::query(
        r#"SELECT id,parent_execution_id,project_id,conversation_id,status,request_text,
           request_payload_json,initial_answer,tool_feedback_text,final_answer,actions_json,
           result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix
           FROM agent.agent_runs WHERE id=$1 AND project_id=$2"#,
    )
    .bind(run_id)
    .bind(project_id)
    .fetch_optional(pool)
    .await?;
    row.map(|r| {
        Ok(PgAgentRun {
            id: r.try_get("id")?,
            parent_execution_id: r.try_get("parent_execution_id")?,
            project_id: r.try_get("project_id")?,
            conversation_id: r.try_get("conversation_id")?,
            status: r.try_get("status")?,
            request_text: r.try_get("request_text")?,
            request_payload_json: r.try_get("request_payload_json")?,
            initial_answer: r.try_get("initial_answer")?,
            tool_feedback_text: r.try_get("tool_feedback_text")?,
            final_answer: r.try_get("final_answer")?,
            actions_json: r.try_get("actions_json")?,
            result_json: r.try_get("result_json")?,
            error_text: r.try_get("error_text")?,
            started_at_unix: r.try_get("started_at_unix")?,
            updated_at_unix: r.try_get("updated_at_unix")?,
            finished_at_unix: r.try_get("finished_at_unix")?,
        })
    })
    .transpose()
}

pub async fn pg_list_agent_role_states(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    limit: i64,
) -> Result<Vec<PgAgentRoleState>, sqlx::Error> {
    use sqlx::Row;
    let rows=sqlx::query(
        r#"SELECT run_id,project_id,role,stage,cycle,status,output_json,started_at_unix,updated_at_unix
           FROM agent.agent_run_role_states WHERE run_id=$1 AND project_id=$2
           ORDER BY updated_at_unix DESC,role,stage,cycle LIMIT $3"#
    ).bind(run_id).bind(project_id).bind(limit.clamp(1,1000)).fetch_all(pool).await?;
    rows.into_iter()
        .map(|r| {
            Ok(PgAgentRoleState {
                run_id: r.try_get("run_id")?,
                project_id: r.try_get("project_id")?,
                role: r.try_get("role")?,
                stage: r.try_get("stage")?,
                cycle: r.try_get("cycle")?,
                status: r.try_get("status")?,
                output_json: r.try_get("output_json")?,
                started_at_unix: r.try_get("started_at_unix")?,
                updated_at_unix: r.try_get("updated_at_unix")?,
            })
        })
        .collect()
}

pub async fn pg_list_agent_task_role_states(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    task_id: &str,
    limit: i64,
) -> Result<Vec<PgAgentRoleState>, sqlx::Error> {
    use sqlx::Row;
    let rows=sqlx::query(
        r#"SELECT run_id,project_id,role,stage,cycle,status,output_json,started_at_unix,updated_at_unix
           FROM agent.agent_task_role_states
           WHERE run_id=$1 AND project_id=$2 AND task_id=$3
           ORDER BY updated_at_unix DESC,role,stage,cycle LIMIT $4"#
    ).bind(run_id).bind(project_id).bind(task_id).bind(limit.clamp(1,1000))
     .fetch_all(pool).await?;
    rows.into_iter()
        .map(|r| {
            Ok(PgAgentRoleState {
                run_id: r.try_get("run_id")?,
                project_id: r.try_get("project_id")?,
                role: r.try_get("role")?,
                stage: r.try_get("stage")?,
                cycle: r.try_get("cycle")?,
                status: r.try_get("status")?,
                output_json: r.try_get("output_json")?,
                started_at_unix: r.try_get("started_at_unix")?,
                updated_at_unix: r.try_get("updated_at_unix")?,
            })
        })
        .collect()
}

pub async fn pg_list_agent_checkpoints(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    action_round: Option<i64>,
) -> Result<Vec<PgAgentCheckpoint>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,run_id,project_id,action_round,action_index,action_type,
           action_json,result_json,created_at_unix
           FROM agent.agent_run_checkpoints
           WHERE run_id=$1 AND project_id=$2 AND ($3::BIGINT IS NULL OR action_round=$3)
           ORDER BY action_round,action_index"#,
    )
    .bind(run_id)
    .bind(project_id)
    .bind(action_round)
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(PgAgentCheckpoint {
                id: r.try_get("id")?,
                run_id: r.try_get("run_id")?,
                project_id: r.try_get("project_id")?,
                action_round: r.try_get("action_round")?,
                action_index: r.try_get("action_index")?,
                action_type: r.try_get("action_type")?,
                action_json: r.try_get("action_json")?,
                result_json: r.try_get("result_json")?,
                created_at_unix: r.try_get("created_at_unix")?,
            })
        })
        .collect()
}

/// Task-scoped fenced role-state update. The dispatch lease check, run-level
/// role state and task-level role state are committed atomically.
pub async fn pg_save_fenced_agent_task_role_state(
    pool: &PgPool,
    state: &PgAgentRoleState,
    task_id: &str,
    dispatch_id: &str,
    lease_owner: &str,
    lease_epoch: i64,
) -> Result<bool, String> {
    if task_id.trim().is_empty()
        || dispatch_id.trim().is_empty()
        || lease_owner.trim().is_empty()
        || lease_epoch < 1
    {
        return Err("Incomplete Agent dispatch fence identity".into());
    }
    if !matches!(
        state.role.as_str(),
        "Architect" | "Developer" | "Reviewer" | "Tester"
    ) {
        return Err("Unsupported Agent role".into());
    }
    if !matches!(
        state.status.as_str(),
        "running" | "completed" | "warning" | "failed"
    ) {
        return Err("Unsupported Agent role state".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let guarded = sqlx::query(
        "UPDATE agent.agent_task_dispatches SET updated_at_unix=updated_at_unix
         WHERE id=$1 AND project_id=$2 AND task_id=$3 AND agent_run_id=$4
           AND status='running' AND lease_owner=$5 AND lease_epoch=$6
           AND lease_expires_at_unix>$7",
    )
    .bind(dispatch_id)
    .bind(&state.project_id)
    .bind(task_id)
    .bind(&state.run_id)
    .bind(lease_owner)
    .bind(lease_epoch)
    .bind(state.updated_at_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if guarded.rows_affected() != 1 {
        return Err(
            "Dispatch lease expired or reassigned; stale Agent role update rejected".into(),
        );
    }
    let task_valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent.project_tasks WHERE id=$1 AND project_id=$2)",
    )
    .bind(task_id)
    .bind(&state.project_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if !task_valid {
        return Err("Agent task does not belong to the requested project".into());
    }
    let run_state = sqlx::query(
        r#"INSERT INTO agent.agent_run_role_states
           (run_id,project_id,role,stage,cycle,status,output_json,revision,started_at_unix,updated_at_unix)
           SELECT $1,$2,$3,$4,$5,$6,$7,1,$8,$9
           WHERE EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)
           ON CONFLICT(run_id,role,stage,cycle) DO UPDATE SET
             status=EXCLUDED.status,output_json=EXCLUDED.output_json,
             revision=agent.agent_run_role_states.revision+1,
             updated_at_unix=EXCLUDED.updated_at_unix
           WHERE agent.agent_run_role_states.project_id=EXCLUDED.project_id"#
    ).bind(&state.run_id).bind(&state.project_id).bind(&state.role).bind(&state.stage)
     .bind(state.cycle).bind(&state.status).bind(&state.output_json)
     .bind(state.started_at_unix).bind(state.updated_at_unix)
     .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    if run_state.rows_affected() != 1 {
        return Err("Agent run/project identity mismatch while saving role state".into());
    }
    let task_state = sqlx::query(
        r#"INSERT INTO agent.agent_task_role_states
           (run_id,project_id,task_id,role,stage,cycle,status,output_json,revision,started_at_unix,updated_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,1,$9,$10)
           ON CONFLICT(run_id,task_id,role,stage,cycle) DO UPDATE SET
             status=EXCLUDED.status,output_json=EXCLUDED.output_json,
             revision=agent.agent_task_role_states.revision+1,
             updated_at_unix=EXCLUDED.updated_at_unix
           WHERE agent.agent_task_role_states.project_id=EXCLUDED.project_id"#
    ).bind(&state.run_id).bind(&state.project_id).bind(task_id).bind(&state.role)
     .bind(&state.stage).bind(state.cycle).bind(&state.status).bind(&state.output_json)
     .bind(state.started_at_unix).bind(state.updated_at_unix)
     .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    if task_state.rows_affected() != 1 {
        return Err("Agent task role-state ownership conflict".into());
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentInterMessage {
    pub id: String,
    pub project_id: String,
    pub run_id: String,
    pub task_id: String,
    pub dispatch_id: String,
    pub lease_epoch: i64,
    pub sequence: i64,
    pub sender_role: String,
    pub recipient_role: String,
    pub message_type: String,
    pub body: String,
    pub evidence_refs_json: serde_json::Value,
    pub created_at_unix: i64,
}
#[derive(Debug, Clone)]
pub struct PgAgentEvidenceAttestation {
    pub attestation_id: String,
    pub message_id: String,
    pub project_id: String,
    pub run_id: String,
    pub task_id: String,
    pub producer_role: String,
    pub artifact_locator: String,
    pub sha256: String,
    pub byte_length: i64,
    pub verified_at_unix: i64,
}

/// Allocate a task-local sequence and append a message under the current dispatch
/// lease fence. The cursor and message are committed atomically.
pub async fn pg_append_agent_inter_message(
    pool: &PgPool,
    message: &PgAgentInterMessage,
    lease_owner: &str,
) -> Result<i64, String> {
    if !matches!(
        message.sender_role.as_str(),
        "Architect" | "Developer" | "Reviewer" | "Tester"
    ) || !matches!(
        message.recipient_role.as_str(),
        "Architect" | "Developer" | "Reviewer" | "Tester"
    ) || !matches!(
        message.message_type.as_str(),
        "request" | "response" | "finding" | "decision" | "handoff" | "status"
    ) || lease_owner.trim().is_empty()
        || message.lease_epoch < 1
    {
        return Err("Invalid Agent message or dispatch fence".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let valid = sqlx::query(
        "SELECT id FROM agent.agent_task_dispatches WHERE id=$1 AND project_id=$2 AND task_id=$3
         AND agent_run_id=$4 AND status='running' AND lease_owner=$5 AND lease_epoch=$6
         AND lease_expires_at_unix>$7 FOR UPDATE",
    )
    .bind(&message.dispatch_id)
    .bind(&message.project_id)
    .bind(&message.task_id)
    .bind(&message.run_id)
    .bind(lease_owner)
    .bind(message.lease_epoch)
    .bind(message.created_at_unix)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if valid.is_none() {
        return Err("Stale or expired Agent dispatch cannot publish messages".into());
    }
    let sequence: i64 = sqlx::query_scalar(
        r#"INSERT INTO agent.agent_inter_message_cursors(run_id,task_id,last_sequence)
           VALUES($1,$2,1) ON CONFLICT(run_id,task_id) DO UPDATE
           SET last_sequence=agent.agent_inter_message_cursors.last_sequence+1
           RETURNING last_sequence"#,
    )
    .bind(&message.run_id)
    .bind(&message.task_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    sqlx::query(
        r#"INSERT INTO agent.agent_inter_messages
           (id,project_id,run_id,task_id,dispatch_id,lease_epoch,sequence,sender_role,
            recipient_role,message_type,body,evidence_refs_json,created_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)"#,
    )
    .bind(&message.id)
    .bind(&message.project_id)
    .bind(&message.run_id)
    .bind(&message.task_id)
    .bind(&message.dispatch_id)
    .bind(message.lease_epoch)
    .bind(sequence)
    .bind(&message.sender_role)
    .bind(&message.recipient_role)
    .bind(&message.message_type)
    .bind(&message.body)
    .bind(&message.evidence_refs_json)
    .bind(message.created_at_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(sequence)
}

/// Publish an Agent message and all verified producer attestations atomically.
/// The dispatch lease is locked and checked in the same transaction as the
/// sequence allocation, message insert, and evidence rows.
pub async fn pg_publish_agent_inter_message(
    pool: &PgPool,
    message: &PgAgentInterMessage,
    lease_owner: &str,
    attestations: &[PgAgentEvidenceAttestation],
) -> Result<i64, String> {
    if !matches!(
        message.sender_role.as_str(),
        "Architect" | "Developer" | "Reviewer" | "Tester"
    ) || !matches!(
        message.recipient_role.as_str(),
        "Architect" | "Developer" | "Reviewer" | "Tester"
    ) || !matches!(
        message.message_type.as_str(),
        "request" | "response" | "finding" | "decision" | "handoff" | "status"
    ) || lease_owner.trim().is_empty()
        || message.lease_epoch < 1
        || message.body.len() > 65536
        || attestations.len() > 256
    {
        return Err("Invalid Agent message publication contract".into());
    }
    for a in attestations {
        if a.message_id != message.id
            || a.project_id != message.project_id
            || a.run_id != message.run_id
            || a.task_id != message.task_id
            || a.producer_role != message.sender_role
            || a.artifact_locator.trim().is_empty()
            || a.byte_length < 0
            || a.sha256.len() != 64
            || !a.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("Invalid producer evidence attestation".into());
        }
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let valid = sqlx::query(
        "SELECT d.id FROM agent.agent_task_dispatches d
   JOIN agent.project_tasks t ON t.id=d.task_id AND t.project_id=d.project_id
   JOIN agent.agent_runs r ON r.id=d.agent_run_id AND r.project_id=d.project_id
   WHERE d.id=$1 AND d.project_id=$2 AND d.task_id=$3 AND d.agent_run_id=$4
    AND d.agent_role=$5 AND d.status='running' AND d.lease_owner=$6
    AND d.lease_epoch=$7 AND d.lease_expires_at_unix>$8
    AND t.status='in_progress' AND r.status='running' AND r.cancel_requested_at_unix IS NULL
   FOR UPDATE OF d",
    )
    .bind(&message.dispatch_id)
    .bind(&message.project_id)
    .bind(&message.task_id)
    .bind(&message.run_id)
    .bind(&message.sender_role)
    .bind(lease_owner)
    .bind(message.lease_epoch)
    .bind(message.created_at_unix)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if valid.is_none() {
        return Err("MESSAGE_LEASE_CONFLICT: stale or expired Agent dispatch".into());
    }
    let sequence:i64=sqlx::query_scalar(
  "INSERT INTO agent.agent_inter_message_cursors(run_id,task_id,last_sequence) VALUES($1,$2,1)
   ON CONFLICT(run_id,task_id) DO UPDATE SET last_sequence=agent.agent_inter_message_cursors.last_sequence+1
   RETURNING last_sequence"
 ).bind(&message.run_id).bind(&message.task_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    sqlx::query(
  "INSERT INTO agent.agent_inter_messages(id,project_id,run_id,task_id,dispatch_id,lease_epoch,sequence,sender_role,recipient_role,message_type,body,evidence_refs_json,created_at_unix)
   VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)"
 ).bind(&message.id).bind(&message.project_id).bind(&message.run_id).bind(&message.task_id)
  .bind(&message.dispatch_id).bind(message.lease_epoch).bind(sequence).bind(&message.sender_role)
  .bind(&message.recipient_role).bind(&message.message_type).bind(&message.body)
  .bind(&message.evidence_refs_json).bind(message.created_at_unix)
  .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    for a in attestations {
        sqlx::query(
   "INSERT INTO agent.agent_evidence_attestations(attestation_id,message_id,project_id,run_id,task_id,producer_role,artifact_locator,sha256,byte_length,verified_at_unix)
    VALUES($1,$2,$3,$4,$5,$6,$7,lower($8),$9,$10)"
  ).bind(&a.attestation_id).bind(&a.message_id).bind(&a.project_id).bind(&a.run_id)
   .bind(&a.task_id).bind(&a.producer_role).bind(&a.artifact_locator).bind(&a.sha256)
   .bind(a.byte_length).bind(a.verified_at_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    let event_id = uuid::Uuid::new_v4().to_string();
    let event_payload = serde_json::json!({
        "message_id": message.id,
        "project_id": message.project_id,
        "run_id": message.run_id,
        "task_id": message.task_id,
        "sequence": sequence,
        "sender_role": message.sender_role,
        "recipient_role": message.recipient_role,
        "message_type": message.message_type,
        "body": message.body,
        "evidence_refs_json": message.evidence_refs_json,
        "evidence_attested_count": attestations.len()
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &event_id,
        "agent",
        "agent_message",
        &message.id,
        "agent.message_published",
        &event_payload,
        &format!("agent.message_published:{}", message.id),
        sequence,
    ).await.map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(sequence)
}

pub async fn pg_list_agent_inter_messages(
    pool: &PgPool,
    project_id: &str,
    run_id: &str,
    task_id: &str,
    after_sequence: i64,
    limit: i64,
) -> Result<Vec<PgAgentInterMessage>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,project_id,run_id,task_id,dispatch_id,lease_epoch,sequence,sender_role,
           recipient_role,message_type,body,evidence_refs_json,created_at_unix
           FROM agent.agent_inter_messages WHERE project_id=$1 AND run_id=$2 AND task_id=$3
             AND sequence>$4 ORDER BY sequence LIMIT $5"#,
    )
    .bind(project_id)
    .bind(run_id)
    .bind(task_id)
    .bind(after_sequence.max(0))
    .bind(limit.clamp(1, 1000))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|r| {
            Ok(PgAgentInterMessage {
                id: r.try_get("id")?,
                project_id: r.try_get("project_id")?,
                run_id: r.try_get("run_id")?,
                task_id: r.try_get("task_id")?,
                dispatch_id: r.try_get("dispatch_id")?,
                lease_epoch: r.try_get("lease_epoch")?,
                sequence: r.try_get("sequence")?,
                sender_role: r.try_get("sender_role")?,
                recipient_role: r.try_get("recipient_role")?,
                message_type: r.try_get("message_type")?,
                body: r.try_get("body")?,
                evidence_refs_json: r.try_get("evidence_refs_json")?,
                created_at_unix: r.try_get("created_at_unix")?,
            })
        })
        .collect()
}

pub async fn pg_create_agent_evidence_attestation(
    pool: &PgPool,
    a: &PgAgentEvidenceAttestation,
) -> Result<bool, String> {
    if a.sha256.len() != 64
        || !a.sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || a.byte_length < 0
        || a.artifact_locator.trim().is_empty()
    {
        return Err("Invalid Agent evidence attestation digest, size, or locator".into());
    }
    let result=sqlx::query(
        r#"INSERT INTO agent.agent_evidence_attestations
           (attestation_id,message_id,project_id,run_id,task_id,producer_role,artifact_locator,sha256,byte_length,verified_at_unix)
           SELECT $1,$2,$3,$4,$5,$6,$7,lower($8),$9,$10
           WHERE EXISTS(SELECT 1 FROM agent.agent_inter_messages
             WHERE id=$2 AND project_id=$3 AND run_id=$4 AND task_id=$5 AND sender_role=$6)
           ON CONFLICT(attestation_id) DO NOTHING"#
    ).bind(&a.attestation_id).bind(&a.message_id).bind(&a.project_id).bind(&a.run_id)
     .bind(&a.task_id).bind(&a.producer_role).bind(&a.artifact_locator).bind(&a.sha256)
     .bind(a.byte_length).bind(a.verified_at_unix).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(result.rows_affected() == 1)
}

/// Claim a task dispatch. Expired active leases are fenced off before a new
/// epoch is issued. The partial unique index is the final concurrency guard.
/// Request cancellation without replaying or mutating Agent execution checkpoints.
/// The run flag and active dispatch fencing are committed with the outbox event.
/// Recover stale PostgreSQL Agent runs without replaying checkpoints or actions.
/// Each selected run, its dispatch fencing, and its recovery event are committed atomically.
/// Persist an Agent execution span only while its dispatch lease is current.
pub async fn pg_start_agent_execution_span(
    pool: &PgPool,
    span_id: &str,
    project_id: &str,
    task_id: &str,
    dispatch_id: &str,
    run_id: Option<&str>,
    span_kind: &str,
    agent_role: &str,
    lease_owner: &str,
    lease_epoch: i64,
    started_at_unix_ms: i64,
) -> Result<bool, String> {
    if [span_id,project_id,task_id,dispatch_id,span_kind,agent_role,lease_owner].iter().any(|v|v.trim().is_empty())
        || lease_epoch<1 || started_at_unix_ms<=0 {
        return Err("Invalid Agent execution span identity".into());
    }
    let result=sqlx::query(
        r#"INSERT INTO agent.agent_execution_spans
           (span_id,project_id,task_id,dispatch_id,agent_run_id,span_kind,agent_role,lease_owner,lease_epoch,status,started_at_unix_ms)
           SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,'running',$10
           WHERE EXISTS(
             SELECT 1 FROM agent.agent_task_dispatches
             WHERE id=$4 AND project_id=$2 AND task_id=$3 AND lease_owner=$8
               AND lease_epoch=$9 AND lease_expires_at_unix*1000 >= $10
               AND status IN ('claimed','running')
               AND ($5::text IS NULL OR agent_run_id=$5)
           )"#
    ).bind(span_id).bind(project_id).bind(task_id).bind(dispatch_id).bind(run_id)
      .bind(span_kind).bind(agent_role).bind(lease_owner).bind(lease_epoch).bind(started_at_unix_ms)
      .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(result.rows_affected()==1)
}

/// Finish an Agent execution span under its original dispatch fencing identity.
pub async fn pg_finish_agent_execution_span(
    pool: &PgPool,
    span_id: &str,
    dispatch_id: &str,
    lease_owner: &str,
    lease_epoch: i64,
    status: &str,
    failure_stage: Option<&str>,
    ended_at_unix_ms: i64,
) -> Result<bool, String> {
    if !matches!(status,"completed"|"failed"|"cancelled"|"interrupted")
        || [span_id,dispatch_id,lease_owner].iter().any(|v|v.trim().is_empty())
        || lease_epoch<1 || ended_at_unix_ms<=0 {
        return Err("Invalid Agent execution span finalization".into());
    }
    let result=sqlx::query(
        r#"UPDATE agent.agent_execution_spans s
           SET status=$6,ended_at_unix_ms=$5,
               duration_ms=GREATEST(0,$5-s.started_at_unix_ms),failure_stage=$7
           WHERE s.span_id=$1 AND s.dispatch_id=$2 AND s.lease_owner=$3
             AND s.lease_epoch=$4 AND s.status='running'
             AND EXISTS(SELECT 1 FROM agent.agent_task_dispatches d
               WHERE d.id=s.dispatch_id AND d.lease_owner=s.lease_owner
                 AND d.lease_epoch=s.lease_epoch
                 AND d.lease_expires_at_unix*1000 >= $5
                 AND d.status IN ('claimed','running','completed','failed','cancelled'))"#
    ).bind(span_id).bind(dispatch_id).bind(lease_owner).bind(lease_epoch)
      .bind(ended_at_unix_ms).bind(status).bind(failure_stage.map(|s|s.chars().take(128).collect::<String>()))
      .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(result.rows_affected()==1)
}

pub async fn pg_recover_stale_agent_runs(
    pool: &PgPool,
    project_id: &str,
    stale_before_unix: i64,
    now_unix: i64,
    limit: i64,
) -> Result<u64, String> {
    if project_id.trim().is_empty() || stale_before_unix > now_unix || limit <= 0 {
        return Err("Invalid Agent stale-recovery bounds".into());
    }
    const MESSAGE: &str = "Agent Run exceeded the execution window and recovery grace. Completed action checkpoints were preserved. No action was automatically replayed.";
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let rows = sqlx::query(
        "SELECT id,updated_at_unix FROM agent.agent_runs
         WHERE project_id=$1 AND status='running' AND updated_at_unix<=$2
           AND cancel_requested_at_unix IS NULL
         ORDER BY updated_at_unix,id LIMIT $3 FOR UPDATE SKIP LOCKED"
    )
    .bind(project_id).bind(stale_before_unix).bind(limit.clamp(1,500))
    .fetch_all(&mut *tx).await.map_err(|e| e.to_string())?;
    use sqlx::Row;
    let mut recovered = 0_u64;
    for row in rows {
        let run_id: String = row.try_get("id").map_err(|e| e.to_string())?;
        let last_updated: i64 = row.try_get("updated_at_unix").map_err(|e| e.to_string())?;
        let changed = sqlx::query(
            "UPDATE agent.agent_runs SET status='failed',
             error_text=CASE WHEN error_text IS NULL OR error_text='' THEN $3 ELSE error_text || E'\\n' || $3 END,
             updated_at_unix=$4,finished_at_unix=COALESCE(finished_at_unix,$4)
             WHERE id=$1 AND project_id=$2 AND status='running' AND updated_at_unix<=$5
               AND cancel_requested_at_unix IS NULL"
        )
        .bind(&run_id).bind(project_id).bind(MESSAGE).bind(now_unix).bind(stale_before_unix)
        .execute(&mut *tx).await.map_err(|e| e.to_string())?;
        if changed.rows_affected() != 1 { continue; }

        sqlx::query(
            "UPDATE agent.agent_execution_spans
             SET status='interrupted',ended_at_unix_ms=$3,
                 duration_ms=GREATEST(0,$3-started_at_unix_ms),
                 failure_stage='stale_agent_run_recovery'
             WHERE project_id=$1 AND agent_run_id=$2 AND status='running'"
        )
        .bind(project_id).bind(&run_id).bind(now_unix.saturating_mul(1_000))
        .execute(&mut *tx).await.map_err(|e| e.to_string())?;

        let dispatches = sqlx::query(
            "SELECT id,task_id,lease_epoch,attempt FROM agent.agent_task_dispatches
             WHERE project_id=$1 AND agent_run_id=$2 AND status IN ('claimed','running')
             FOR UPDATE"
        )
        .bind(project_id).bind(&run_id).fetch_all(&mut *tx)
        .await.map_err(|e| e.to_string())?;
        for dispatch in dispatches {
            let dispatch_id: String = dispatch.try_get("id").map_err(|e| e.to_string())?;
            let task_id: String = dispatch.try_get("task_id").map_err(|e| e.to_string())?;
            let epoch: i64 = dispatch.try_get("lease_epoch").map_err(|e| e.to_string())?;
            let attempt: i64 = dispatch.try_get("attempt").map_err(|e| e.to_string())?;
            let retry_after = now_unix.saturating_add(30_i64.saturating_mul(1_i64 << (attempt.saturating_sub(1).clamp(0,5) as u32)).min(900));
            sqlx::query(
                "UPDATE agent.agent_task_dispatches
                 SET status='failed',lease_epoch=lease_epoch+1,lease_expires_at_unix=$3,
                     retry_after_unix=$4,updated_at_unix=$3
                 WHERE id=$1 AND project_id=$2 AND status IN ('claimed','running')"
            )
            .bind(&dispatch_id).bind(project_id).bind(now_unix).bind(retry_after)
            .execute(&mut *tx).await.map_err(|e| e.to_string())?;
            sqlx::query(
                "UPDATE agent.project_tasks SET status='failed',updated_at=to_timestamp($3)
                 WHERE id=$1 AND project_id=$2 AND status='in_progress'"
            )
            .bind(&task_id).bind(project_id).bind(now_unix)
            .execute(&mut *tx).await.map_err(|e| e.to_string())?;
            let dispatch_payload = serde_json::json!({
                "dispatch_id":dispatch_id,"run_id":run_id,"project_id":project_id,
                "task_id":task_id,"previous_lease_epoch":epoch,
                "lease_epoch":epoch.saturating_add(1),"retry_after_unix":retry_after,
                "recovered_at_unix":now_unix
            });
            sqlx::query(
                "INSERT INTO runtime.domain_outbox
                 (event_id,domain,aggregate_type,aggregate_id,event_type,idempotency_key,source_revision,payload,occurred_at,available_at)
                 VALUES($1,'agent','agent_dispatch',$2,'agent.dispatch.stale_failed',$3,$4,$5,to_timestamp($4),to_timestamp($4))
                 ON CONFLICT(idempotency_key) DO NOTHING"
            )
            .bind(uuid::Uuid::new_v4().to_string()).bind(&dispatch_id)
            .bind(format!("agent.dispatch.stale_failed:{dispatch_id}:{epoch}"))
            .bind(now_unix).bind(dispatch_payload)
            .execute(&mut *tx).await.map_err(|e| e.to_string())?;
        }
        let payload = serde_json::json!({
            "run_id":run_id,"project_id":project_id,"last_updated_at_unix":last_updated,
            "recovered_at_unix":now_unix,"checkpoint_replay":false,
            "completed_checkpoints_preserved":true
        });
        sqlx::query(
            "INSERT INTO runtime.domain_outbox
             (event_id,domain,aggregate_type,aggregate_id,event_type,idempotency_key,source_revision,payload,occurred_at,available_at)
             VALUES($1,'agent','agent_run',$2,'agent.run.stale_recovered',$3,$4,$5,to_timestamp($4),to_timestamp($4))
             ON CONFLICT(idempotency_key) DO NOTHING"
        )
        .bind(uuid::Uuid::new_v4().to_string()).bind(&run_id)
        .bind(format!("agent.run.stale_recovered:{run_id}"))
        .bind(now_unix).bind(payload)
        .execute(&mut *tx).await.map_err(|e| e.to_string())?;
        recovered += 1;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(recovered)
}

/// Read the durable cancellation flag from the selected PostgreSQL Agent authority.
pub async fn pg_agent_run_cancel_requested(
    pool: &PgPool,
    project_id: &str,
    run_id: &str,
) -> Result<bool, String> {
    let requested: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT cancel_requested_at_unix FROM agent.agent_runs WHERE id=$1 AND project_id=$2"
    ).bind(run_id).bind(project_id).fetch_optional(pool).await.map_err(|e|e.to_string())?;
    requested.map(|value|value.is_some())
        .ok_or_else(||"Agent Run disappeared while checking cancellation".to_owned())
}

pub async fn pg_request_agent_run_cancel(
    pool:&PgPool,project_id:&str,run_id:&str,now_unix:i64
)->Result<(bool,String,Option<i64>),String>{
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let row=sqlx::query(
        "SELECT status,cancel_requested_at_unix FROM agent.agent_runs WHERE id=$1 AND project_id=$2 FOR UPDATE"
    ).bind(run_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let Some(row)=row else{return Err("AGENT_RUN_NOT_FOUND".into());};
    use sqlx::Row;
    let status:String=row.try_get("status").map_err(|e|e.to_string())?;
    let requested:Option<i64>=row.try_get("cancel_requested_at_unix").map_err(|e|e.to_string())?;
    if let Some(at)=requested{
        tx.commit().await.map_err(|e|e.to_string())?;
        return Ok((false,status,Some(at)));
    }
    if status!="running"{return Err("AGENT_RUN_NOT_CANCELLABLE".into());}
    let updated=sqlx::query(
        "UPDATE agent.agent_runs SET cancel_requested_at_unix=$3,updated_at_unix=$3 WHERE id=$1 AND project_id=$2 AND status='running' AND cancel_requested_at_unix IS NULL"
    ).bind(run_id).bind(project_id).bind(now_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if updated.rows_affected()!=1{return Err("AGENT_RUN_CANCEL_RACE".into());}
    // Keep the active dispatch lease intact until the worker finalizes. Marking
    // it cancelled here would invalidate the fencing token and prevent the
    // cancellation finalizer from committing its terminal state.
    let payload=serde_json::json!({"run_id":run_id,"project_id":project_id,"requested_at_unix":now_unix});
    sqlx::query(
        "INSERT INTO runtime.domain_outbox(event_id,domain,aggregate_type,aggregate_id,event_type,idempotency_key,source_revision,payload,occurred_at,available_at) VALUES($1,'agent','agent_run',$2,'agent.run.cancel_requested',$3,$4,$5,to_timestamp($4),to_timestamp($4)) ON CONFLICT(idempotency_key) DO NOTHING"
    ).bind(uuid::Uuid::new_v4().to_string()).bind(run_id).bind(format!("agent.run.cancel_requested:{run_id}:{now_unix}")).bind(now_unix).bind(payload)
    .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    crate::postgres_integrity::append_project_audit(
        &mut *tx,project_id,"agent_run.cancel_requested",Some(run_id),"local_user",
        serde_json::json!({"run_id":run_id,"requested_at_unix":now_unix}),now_unix
    ).await?;
    crate::postgres_integrity::append_cross_system_event(
        &mut *tx,project_id,
        crate::cross_system_ledger::EventIngestRequest {
            source:"agent".into(),event_type:"agent.run.cancel_requested".into(),
            external_event_id:format!("agent-run:{run_id}:cancel-requested:{now_unix}"),
            correlation_id:Some(run_id.to_owned()),actor:Some("local_user".into()),
            occurred_at_unix:Some(now_unix),
            payload:serde_json::json!({"run_id":run_id,"project_id":project_id,"requested_at_unix":now_unix}),
            evidence_refs:vec![format!("agent-run:{run_id}")],
        },now_unix
    ).await?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok((true,status,Some(now_unix)))
}

/// Claim a task dispatch and bind it to an existing Agent Run atomically.
pub async fn pg_claim_agent_task_dispatch_for_run(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    task_id: &str,
    run_id: &str,
    role: &str,
    lease_owner: &str,
    now_unix: i64,
    lease_expires_at_unix: i64,
) -> Result<Option<i64>, String> {
    if !matches!(role,"Architect"|"Developer"|"Reviewer"|"Tester")
        || dispatch_id.trim().is_empty() || project_id.trim().is_empty()
        || task_id.trim().is_empty() || run_id.trim().is_empty()
        || lease_owner.trim().is_empty() || lease_expires_at_unix<=now_unix {
        return Err("Invalid Agent dispatch claim".into());
    }
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let task_locked:Option<String>=sqlx::query_scalar(
        "SELECT id FROM agent.project_tasks WHERE id=$1 AND project_id=$2 FOR UPDATE"
    ).bind(task_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let run_valid:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2 AND status='running')"
    ).bind(run_id).bind(project_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    if task_locked.is_none() || !run_valid { return Ok(None); }
    sqlx::query(
        "UPDATE agent.agent_task_dispatches SET status='expired',updated_at_unix=$3,lease_expires_at_unix=$3
         WHERE project_id=$1 AND task_id=$2 AND status IN ('claimed','running') AND lease_expires_at_unix<=$3"
    ).bind(project_id).bind(task_id).bind(now_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let active:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent.agent_task_dispatches WHERE task_id=$1 AND status IN ('claimed','running'))"
    ).bind(task_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    if active { return Ok(None); }
    let prior_epoch:Option<i64>=sqlx::query_scalar(
        "SELECT MAX(lease_epoch) FROM agent.agent_task_dispatches WHERE project_id=$1 AND task_id=$2"
    ).bind(project_id).bind(task_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let epoch=prior_epoch.unwrap_or(0).saturating_add(1).max(1);
    sqlx::query(
        r#"INSERT INTO agent.agent_task_dispatches
           (id,project_id,task_id,agent_role,status,attempt,lease_epoch,lease_owner,
            lease_expires_at_unix,retry_after_unix,agent_run_id,created_at_unix,updated_at_unix)
           VALUES($1,$2,$3,$4,'claimed',1,$5,$6,$7,0,$8,$9,$9)"#
    ).bind(dispatch_id).bind(project_id).bind(task_id).bind(role)
      .bind(epoch).bind(lease_owner).bind(lease_expires_at_unix).bind(run_id).bind(now_unix)
      .execute(&mut *tx).await.map_err(|error|format!("Agent dispatch claim insert failed: {error}"))?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(Some(epoch))
}

pub async fn pg_claim_agent_task_dispatch(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    task_id: &str,
    role: &str,
    lease_owner: &str,
    now_unix: i64,
    lease_expires_at_unix: i64,
) -> Result<Option<i64>, String> {
    if !matches!(role, "Architect" | "Developer" | "Reviewer" | "Tester")
        || dispatch_id.trim().is_empty()
        || lease_owner.trim().is_empty()
        || lease_expires_at_unix <= now_unix
    {
        return Err("Invalid Agent dispatch claim".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let task_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent.project_tasks WHERE id=$1 AND project_id=$2 FOR UPDATE)",
    )
    .bind(task_id)
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if !task_exists {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE agent.agent_task_dispatches SET status='expired',updated_at_unix=$3
         WHERE project_id=$1 AND task_id=$2 AND status IN ('claimed','running')
           AND lease_expires_at_unix<=$3",
    )
    .bind(project_id)
    .bind(task_id)
    .bind(now_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let existing: Option<(i64, String)> = sqlx::query_as(
        "SELECT lease_epoch,lease_owner FROM agent.agent_task_dispatches
         WHERE project_id=$1 AND task_id=$2 AND status IN ('claimed','running') FOR UPDATE",
    )
    .bind(project_id)
    .bind(task_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if existing.is_some() {
        return Ok(None);
    }
    let prior_epoch:Option<i64>=sqlx::query_scalar(
        "SELECT MAX(lease_epoch) FROM agent.agent_task_dispatches WHERE project_id=$1 AND task_id=$2"
    ).bind(project_id).bind(task_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let epoch = prior_epoch.unwrap_or(0).saturating_add(1).max(1);
    sqlx::query(
        r#"INSERT INTO agent.agent_task_dispatches
           (id,project_id,task_id,agent_role,status,attempt,lease_epoch,lease_owner,
            lease_expires_at_unix,retry_after_unix,created_at_unix,updated_at_unix)
           VALUES($1,$2,$3,$4,'claimed',1,$5,$6,$7,0,$8,$8)"#,
    )
    .bind(dispatch_id)
    .bind(project_id)
    .bind(task_id)
    .bind(role)
    .bind(epoch)
    .bind(lease_owner)
    .bind(lease_expires_at_unix)
    .bind(now_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(Some(epoch))
}

/// Bind a claimed task dispatch to its Agent Run under the current lease fence.
/// The binding is write-once: retries with the same run are idempotent, reassignment is rejected.
pub async fn pg_bind_agent_dispatch_run(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    task_id: &str,
    run_id: &str,
    lease_owner: &str,
    lease_epoch: i64,
    now_unix: i64,
) -> Result<bool, String> {
    if dispatch_id.trim().is_empty() || project_id.trim().is_empty()
        || task_id.trim().is_empty() || run_id.trim().is_empty()
        || lease_owner.trim().is_empty() || lease_epoch < 1
    {
        return Err("Invalid Agent dispatch-to-run binding".into());
    }
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let run_valid:bool=sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)"
    ).bind(run_id).bind(project_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    if !run_valid { return Err("Agent Run does not belong to the dispatch project".into()); }
    let result=sqlx::query(
        r#"UPDATE agent.agent_task_dispatches SET agent_run_id=$4,updated_at_unix=$7
           WHERE id=$1 AND project_id=$2 AND task_id=$3 AND lease_owner=$5 AND lease_epoch=$6
             AND status IN ('claimed','running') AND lease_expires_at_unix>$7
             AND (agent_run_id IS NULL OR agent_run_id=$4)"#
    ).bind(dispatch_id).bind(project_id).bind(task_id).bind(run_id)
      .bind(lease_owner).bind(lease_epoch).bind(now_unix)
      .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if result.rows_affected()!=1 { return Ok(false); }
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(true)
}

pub async fn pg_transition_agent_dispatch(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    lease_owner: &str,
    lease_epoch: i64,
    expected_status: &str,
    next_status: &str,
    now_unix: i64,
    new_expiry: Option<i64>,
) -> Result<bool, String> {
    if !matches!(expected_status, "claimed" | "running")
        || !matches!(
            next_status,
            "running" | "completed" | "failed" | "cancelled" | "expired"
        )
        || lease_epoch < 1
        || (next_status == "running" && new_expiry.is_some_and(|expiry| expiry <= now_unix))
    {
        return Err("Invalid Agent dispatch state transition or lease expiry".into());
    }
    let result = sqlx::query(
        r#"UPDATE agent.agent_task_dispatches SET status=$6,updated_at_unix=$7,
           lease_expires_at_unix=COALESCE($8,lease_expires_at_unix)
           WHERE id=$1 AND project_id=$2 AND lease_owner=$3 AND lease_epoch=$4
             AND status=$5 AND lease_expires_at_unix>$7"#,
    )
    .bind(dispatch_id)
    .bind(project_id)
    .bind(lease_owner)
    .bind(lease_epoch)
    .bind(expected_status)
    .bind(next_status)
    .bind(now_unix)
    .bind(new_expiry)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() == 1)
}

/// Renew a running Agent dispatch lease using owner/epoch fencing.
pub async fn pg_renew_agent_dispatch_lease(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    lease_owner: &str,
    lease_epoch: i64,
    now_unix: i64,
    new_expiry_unix: i64,
) -> Result<bool, String> {
    if dispatch_id.trim().is_empty() || project_id.trim().is_empty()
        || lease_owner.trim().is_empty() || lease_epoch < 1
        || new_expiry_unix <= now_unix
    {
        return Err("Invalid Agent dispatch lease renewal".into());
    }
    let result=sqlx::query(
        r#"UPDATE agent.agent_task_dispatches
           SET lease_expires_at_unix=$5,updated_at_unix=$6
           WHERE id=$1 AND project_id=$2 AND lease_owner=$3 AND lease_epoch=$4
             AND status='running' AND lease_expires_at_unix>$6
             AND lease_expires_at_unix<$5"#
    ).bind(dispatch_id).bind(project_id).bind(lease_owner).bind(lease_epoch)
      .bind(new_expiry_unix).bind(now_unix)
      .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(result.rows_affected()==1)
}

/// Expire a bounded batch of leases without racing active workers.
pub async fn pg_expire_agent_dispatch_leases(
    pool: &PgPool,
    project_id: &str,
    now_unix: i64,
    limit: i64,
) -> Result<u64, String> {
    if project_id.trim().is_empty() || limit <= 0 {
        return Err("Invalid Agent dispatch expiry bounds".into());
    }
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let rows=sqlx::query(
        r#"SELECT id,task_id,agent_run_id,lease_epoch FROM agent.agent_task_dispatches
           WHERE project_id=$1 AND status IN ('claimed','running') AND lease_expires_at_unix<=$2
           ORDER BY lease_expires_at_unix,id FOR UPDATE SKIP LOCKED LIMIT $3"#
    ).bind(project_id).bind(now_unix).bind(limit.clamp(1,500))
      .fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let mut expired=0_u64;
    for row in rows {
        let dispatch_id:String=row.try_get("id").map_err(|e|e.to_string())?;
        let task_id:String=row.try_get("task_id").map_err(|e|e.to_string())?;
        let run_id:Option<String>=row.try_get("agent_run_id").map_err(|e|e.to_string())?;
        let epoch:i64=row.try_get("lease_epoch").map_err(|e|e.to_string())?;
        let changed=sqlx::query(
            "UPDATE agent.agent_task_dispatches SET status='expired',lease_expires_at_unix=$3,updated_at_unix=$3 WHERE id=$1 AND project_id=$2 AND status IN ('claimed','running') AND lease_expires_at_unix<=$3"
        ).bind(&dispatch_id).bind(project_id).bind(now_unix)
          .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if changed.rows_affected()!=1 { continue; }
        let payload=serde_json::json!({
            "dispatch_id":dispatch_id,"project_id":project_id,"task_id":task_id,
            "run_id":run_id,"lease_epoch":epoch,"expired_at_unix":now_unix
        });
        sqlx::query(
            "INSERT INTO runtime.domain_outbox(event_id,domain,aggregate_type,aggregate_id,event_type,idempotency_key,source_revision,payload,occurred_at,available_at) VALUES($1,'agent','agent_dispatch',$2,'agent.dispatch.expired',$3,$4,$5,to_timestamp($4),to_timestamp($4)) ON CONFLICT(idempotency_key) DO NOTHING"
        ).bind(uuid::Uuid::new_v4().to_string()).bind(&dispatch_id)
          .bind(format!("agent.dispatch.expired:{dispatch_id}:{epoch}"))
          .bind(now_unix).bind(payload)
          .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        expired+=1;
    }
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(expired)
}

pub async fn pg_record_agent_message_delivery(
    pool: &PgPool,
    id: &str,
    run_id: &str,
    task_id: &str,
    dispatch_id: &str,
    sender_role: &str,
    stage: &str,
    cycle: i64,
    status: &str,
    message_id: Option<&str>,
    now_unix: i64,
) -> Result<bool, String> {
    if cycle < 0
        || !matches!(
            sender_role,
            "Architect" | "Developer" | "Reviewer" | "Tester"
        )
        || stage.trim().is_empty()
        || status.trim().is_empty()
    {
        return Err("Invalid Agent message delivery identity".into());
    }
    let result = sqlx::query(
        r#"INSERT INTO agent.agent_inter_message_deliveries
           (id,run_id,task_id,dispatch_id,sender_role,stage,cycle,status,message_id,created_at_unix)
           SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10
           WHERE EXISTS(SELECT 1 FROM agent.agent_task_dispatches
             WHERE id=$4 AND task_id=$3 AND agent_run_id=$2)
           ON CONFLICT(run_id,task_id,dispatch_id,sender_role,stage,cycle,status) DO NOTHING"#,
    )
    .bind(id)
    .bind(run_id)
    .bind(task_id)
    .bind(dispatch_id)
    .bind(sender_role)
    .bind(stage)
    .bind(cycle)
    .bind(status)
    .bind(message_id)
    .bind(now_unix)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_record_agent_repair_outcome(pool:&PgPool,project_id:&str,run_id:&str,outcome:&str,summary:&str,evidence_json:&serde_json::Value,evidence_sha256:&str,repair_status:&str,now:i64)->Result<(),String>{
    if !matches!(outcome,"pending"|"unverified"|"awaiting_user_verification"|"verified_success"|"unresolved")
        || !matches!(repair_status,"active"|"awaiting_approval"|"awaiting_verification"|"verified_success"|"unresolved")
        || (evidence_sha256.len()!=64 || !evidence_sha256.bytes().all(|b|b.is_ascii_hexdigit())){
        return Err("Invalid Agent repair outcome evidence or lifecycle status".into());
    }
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    sqlx::query("UPDATE agent.agent_repair_runs SET status=$3,updated_at_unix=$4,last_error=$5,verification_evidence_json=$6,verification_evidence_sha256=$7 WHERE project_id=$1 AND run_id=$2")
        .bind(project_id).bind(run_id).bind(repair_status).bind(now)
        .bind(if outcome=="unresolved"{summary}else{""}).bind(evidence_json).bind(evidence_sha256)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if matches!(outcome,"pending"|"unverified"|"awaiting_user_verification"){
        tx.commit().await.map_err(|e|e.to_string())?;return Ok(());
    }
    use sqlx::Row;
    let rows=sqlx::query("SELECT attempt_id,failure_class,strategy_id,strategy_text FROM agent.agent_repair_strategy_attempts WHERE project_id=$1 AND run_id=$2 AND outcome='pending' FOR UPDATE")
        .bind(project_id).bind(run_id).fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
    for row in rows{
        let attempt_id:String=row.try_get("attempt_id").map_err(|e|e.to_string())?;
        let failure_class:String=row.try_get("failure_class").map_err(|e|e.to_string())?;
        let strategy_id:String=row.try_get("strategy_id").map_err(|e|e.to_string())?;
        let strategy_text:String=row.try_get("strategy_text").map_err(|e|e.to_string())?;
        let changed=sqlx::query("UPDATE agent.agent_repair_strategy_attempts SET outcome=$4,outcome_summary=$5,verification_evidence_json=$6,verification_evidence_sha256=$7,updated_at_unix=$8 WHERE attempt_id=$1 AND project_id=$2 AND run_id=$3 AND outcome='pending'")
            .bind(&attempt_id).bind(project_id).bind(run_id).bind(outcome).bind(summary).bind(evidence_json).bind(evidence_sha256).bind(now)
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if changed.rows_affected()!=1{continue;}
        sqlx::query("INSERT INTO agent.agent_repair_strategy_memory(project_id,failure_class,strategy_id,strategy_text,attempts,verified_successes,unresolved_count,last_outcome,last_summary,last_verified_run_id,last_verification_evidence_sha256,updated_at_unix) VALUES($1,$2,$3,$4,1,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(project_id,failure_class,strategy_id) DO UPDATE SET strategy_text=EXCLUDED.strategy_text,attempts=agent.agent_repair_strategy_memory.attempts+1,verified_successes=agent.agent_repair_strategy_memory.verified_successes+EXCLUDED.verified_successes,unresolved_count=agent.agent_repair_strategy_memory.unresolved_count+EXCLUDED.unresolved_count,last_outcome=EXCLUDED.last_outcome,last_summary=EXCLUDED.last_summary,last_verified_run_id=CASE WHEN EXCLUDED.verified_successes>0 THEN EXCLUDED.last_verified_run_id ELSE agent.agent_repair_strategy_memory.last_verified_run_id END,last_verification_evidence_sha256=CASE WHEN EXCLUDED.verified_successes>0 THEN EXCLUDED.last_verification_evidence_sha256 ELSE agent.agent_repair_strategy_memory.last_verification_evidence_sha256 END,updated_at_unix=EXCLUDED.updated_at_unix")
            .bind(project_id).bind(failure_class).bind(strategy_id).bind(strategy_text)
            .bind(if outcome=="verified_success"{1_i64}else{0_i64})
            .bind(if outcome=="unresolved"{1_i64}else{0_i64})
            .bind(outcome).bind(summary)
            .bind(if outcome=="verified_success"{Some(run_id)}else{None})
            .bind(if outcome=="verified_success"{evidence_sha256}else{""})
            .bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    let payload=serde_json::json!({"run_id":run_id,"outcome":outcome,"repair_status":repair_status,
        "evidence_sha256":evidence_sha256,"summary":summary});
    crate::postgres_integrity::append_project_audit(&mut *tx,project_id,"agent_repair.outcome_recorded",Some(run_id),"agent",payload.clone(),now).await?;
    crate::postgres_integrity::append_cross_system_event(&mut *tx,project_id,
        crate::cross_system_ledger::EventIngestRequest{source:"agent".into(),event_type:"agent.repair.outcome_recorded".into(),
            external_event_id:format!("agent-repair:{run_id}:outcome:{outcome}:{now}"),correlation_id:Some(run_id.into()),
            actor:Some("agent".into()),occurred_at_unix:Some(now),payload,evidence_refs:vec![format!("agent-run:{run_id}")]},now).await?;
    tx.commit().await.map_err(|e|e.to_string())
}

pub async fn pg_load_agent_repair_strategy_context(pool:&PgPool,project_id:&str,failure_class:&str)->String{
    use sqlx::Row;
    let rows=sqlx::query("SELECT strategy_id,attempts,verified_successes,unresolved_count,last_outcome,last_summary FROM agent.agent_repair_strategy_memory WHERE project_id=$1 AND failure_class=$2 ORDER BY verified_successes DESC,attempts DESC,updated_at_unix DESC LIMIT 5")
        .bind(project_id).bind(failure_class).fetch_all(pool).await;
    let Ok(rows)=rows else{return "No persisted repair strategy history is available.".into()};
    if rows.is_empty(){return "No prior project-specific outcome exists for this failure class.".into();}
    rows.iter().map(|r|format!("strategy={} attempts={} verified_successes={} unresolved={} last_outcome={} summary={}",
        r.get::<String,_>("strategy_id"),r.get::<i64,_>("attempts"),r.get::<i64,_>("verified_successes"),
        r.get::<i64,_>("unresolved_count"),r.get::<String,_>("last_outcome"),r.get::<String,_>("last_summary")))
        .collect::<Vec<_>>().join("\n")
}

pub async fn pg_claim_agent_repair_attempt(pool:&PgPool,project_id:&str,run_id:&str,error_fingerprint:&str,error_summary:&str,failure_class:&str,strategy_id:&str,strategy_text:&str,now:i64)->Result<bool,String>{
    if error_fingerprint.len()!=64 || !error_fingerprint.bytes().all(|b|b.is_ascii_hexdigit()) {return Err("Repair failure fingerprint must be a SHA-256 hex digest".into());}
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let run=sqlx::query("SELECT parent_execution_id FROM agent.agent_runs WHERE id=$1 AND project_id=$2 AND status='running' AND cancel_requested_at_unix IS NULL FOR UPDATE")
        .bind(run_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let Some(run)=run else{return Ok(false)};
    use sqlx::Row;
    let parent:Option<String>=run.try_get("parent_execution_id").map_err(|e|e.to_string())?;
    let count:i64=sqlx::query_scalar("SELECT COUNT(*) FROM agent.agent_run_repair_attempts WHERE project_id=$1 AND run_id=$2")
        .bind(project_id).bind(run_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    if count>=3{return Ok(false)}
    let duplicate:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent.agent_run_repair_attempts WHERE project_id=$1 AND run_id=$2 AND error_fingerprint=$3)")
        .bind(project_id).bind(run_id).bind(error_fingerprint).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    if duplicate{return Ok(false)}
    let attempt_id=uuid::Uuid::new_v4().to_string();
    let repair_id=uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO agent.agent_run_repair_attempts(id,project_id,run_id,parent_execution_id,attempt_number,error_fingerprint,error_summary,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(&attempt_id).bind(project_id).bind(run_id).bind(parent).bind(count+1).bind(error_fingerprint).bind(error_summary.chars().take(1200).collect::<String>()).bind(now)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    sqlx::query("INSERT INTO agent.agent_repair_runs(id,project_id,run_id,status,current_attempt_id,started_at_unix,updated_at_unix,last_error) VALUES($1,$2,$3,'active',$4,$5,$5,$6) ON CONFLICT(project_id,run_id) DO UPDATE SET status='active',current_attempt_id=EXCLUDED.current_attempt_id,updated_at_unix=EXCLUDED.updated_at_unix,last_error=EXCLUDED.last_error")
        .bind(repair_id).bind(project_id).bind(run_id).bind(&attempt_id).bind(now).bind(error_summary.chars().take(1200).collect::<String>())
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    sqlx::query("INSERT INTO agent.agent_repair_strategy_attempts(attempt_id,project_id,run_id,failure_class,strategy_id,strategy_text,outcome,outcome_summary,updated_at_unix) VALUES($1,$2,$3,$4,$5,$6,'pending',$7,$8)")
        .bind(&attempt_id).bind(project_id).bind(run_id).bind(failure_class).bind(strategy_id).bind(strategy_text).bind(error_summary.chars().take(1200).collect::<String>()).bind(now)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let payload=serde_json::json!({"run_id":run_id,"attempt_id":attempt_id,"attempt_number":count+1,
        "failure_class":failure_class,"strategy_id":strategy_id,"error_fingerprint":error_fingerprint});
    crate::postgres_integrity::append_project_audit(&mut *tx,project_id,"agent_repair.attempt_claimed",Some(run_id),"agent",payload.clone(),now).await?;
    crate::postgres_integrity::append_cross_system_event(&mut *tx,project_id,
        crate::cross_system_ledger::EventIngestRequest{source:"agent".into(),event_type:"agent.repair.attempt_claimed".into(),
            external_event_id:format!("agent-repair:{attempt_id}:claimed"),correlation_id:Some(run_id.into()),
            actor:Some("agent".into()),occurred_at_unix:Some(now),payload,evidence_refs:vec![format!("agent-run:{run_id}"),format!("agent-repair-attempt:{attempt_id}")]},now).await?;
    tx.commit().await.map_err(|e|e.to_string())?;Ok(true)
}

pub async fn pg_create_agent_repair_attempt(
    pool: &PgPool,
    id: &str,
    project_id: &str,
    run_id: &str,
    parent_execution_id: Option<&str>,
    attempt_number: i64,
    error_fingerprint: &str,
    error_summary: &str,
    now: i64,
) -> Result<bool, String> {
    if !(1..=3).contains(&attempt_number) || error_fingerprint.trim().is_empty() {
        return Err("Invalid Agent repair attempt".into());
    }
    let r=sqlx::query(
  r#"INSERT INTO agent.agent_run_repair_attempts
     (id,project_id,run_id,parent_execution_id,attempt_number,error_fingerprint,error_summary,created_at_unix)
     SELECT $1,$2,$3,$4,$5,$6,$7,$8 WHERE EXISTS(
       SELECT 1 FROM agent.agent_runs WHERE id=$3 AND project_id=$2)
     ON CONFLICT DO NOTHING"#
 ).bind(id).bind(project_id).bind(run_id).bind(parent_execution_id).bind(attempt_number)
  .bind(error_fingerprint).bind(error_summary).bind(now).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_upsert_agent_repair_lifecycle(
    pool: &PgPool,
    id: &str,
    project_id: &str,
    run_id: &str,
    status: &str,
    current_attempt_id: Option<&str>,
    now: i64,
    interrupted_at: Option<i64>,
    recovery_count: i64,
    last_error: &str,
    evidence_json: &serde_json::Value,
    evidence_sha256: &str,
) -> Result<bool, String> {
    if !matches!(
        status,
        "active"
            | "interrupted"
            | "awaiting_approval"
            | "awaiting_verification"
            | "verified_success"
            | "unresolved"
    ) || recovery_count < 0
        || (!evidence_sha256.is_empty()
            && (evidence_sha256.len() != 64
                || !evidence_sha256.bytes().all(|b| b.is_ascii_hexdigit())))
    {
        return Err("Invalid Agent repair lifecycle state".into());
    }
    let r=sqlx::query(
  r#"INSERT INTO agent.agent_repair_runs
     (id,project_id,run_id,status,current_attempt_id,started_at_unix,updated_at_unix,interrupted_at_unix,recovery_count,last_error,verification_evidence_json,verification_evidence_sha256)
     SELECT $1,$2,$3,$4,$5,$6,$6,$7,$8,$9,$10,$11
     WHERE EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$3 AND project_id=$2)
     ON CONFLICT(project_id,run_id) DO UPDATE SET status=EXCLUDED.status,
       current_attempt_id=EXCLUDED.current_attempt_id,updated_at_unix=EXCLUDED.updated_at_unix,
       interrupted_at_unix=EXCLUDED.interrupted_at_unix,recovery_count=EXCLUDED.recovery_count,
       last_error=EXCLUDED.last_error,verification_evidence_json=EXCLUDED.verification_evidence_json,
       verification_evidence_sha256=EXCLUDED.verification_evidence_sha256
     WHERE agent.agent_repair_runs.id=EXCLUDED.id"#
 ).bind(id).bind(project_id).bind(run_id).bind(status).bind(current_attempt_id).bind(now)
  .bind(interrupted_at).bind(recovery_count).bind(last_error).bind(evidence_json)
  .bind(evidence_sha256).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_load_agent_experience_snapshot(pool:&PgPool,project_id:&str)->Result<(i64,Vec<(String,String,String,String,f64,i64)>,Option<serde_json::Value>,Option<i64>),String>{
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let revision:i64=sqlx::query_scalar("SELECT COALESCE((SELECT revision FROM agent.agent_experience_revisions WHERE project_id=$1),0)")
        .bind(project_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let rows=sqlx::query("SELECT id,action_type,outcome,summary,confidence,created_at_unix FROM agent.agent_experiences WHERE project_id=$1 ORDER BY created_at_unix DESC,id DESC LIMIT 5000")
        .bind(project_id).fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let mut observations=Vec::with_capacity(rows.len());
    for row in rows {
        observations.push((row.try_get("id").map_err(|e|e.to_string())?,
            row.try_get("action_type").map_err(|e|e.to_string())?,
            row.try_get("outcome").map_err(|e|e.to_string())?,
            row.try_get("summary").map_err(|e|e.to_string())?,
            row.try_get("confidence").map_err(|e|e.to_string())?,
            row.try_get("created_at_unix").map_err(|e|e.to_string())?));
    }
    let cached=sqlx::query("SELECT source_revision,consolidated_json FROM agent.agent_experience_consolidations WHERE project_id=$1")
        .bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let (cached_revision,cached_json)=if let Some(row)=cached {
        (Some(row.try_get("source_revision").map_err(|e|e.to_string())?),
         Some(row.try_get("consolidated_json").map_err(|e|e.to_string())?))
    }else{(None,None)};
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok((revision,observations,cached_json,cached_revision))
}

pub async fn pg_record_agent_experience(
    pool: &PgPool,
    id: &str,
    project_id: &str,
    run_id: &str,
    action_type: &str,
    outcome: &str,
    summary: &str,
    confidence: f64,
    created_at: i64,
) -> Result<bool, String> {
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err("Invalid Agent experience confidence".into());
    }
    let r=sqlx::query(
  r#"INSERT INTO agent.agent_experiences(id,project_id,run_id,action_type,outcome,summary,confidence,created_at_unix)
     SELECT $1,$2,$3,$4,$5,$6,$7,$8 WHERE EXISTS(
       SELECT 1 FROM agent.agent_runs WHERE id=$3 AND project_id=$2)
     ON CONFLICT(id) DO UPDATE SET action_type=EXCLUDED.action_type,outcome=EXCLUDED.outcome,
       summary=EXCLUDED.summary,confidence=EXCLUDED.confidence,created_at_unix=EXCLUDED.created_at_unix
     WHERE agent.agent_experiences.project_id=EXCLUDED.project_id AND agent.agent_experiences.run_id=EXCLUDED.run_id"#
 ).bind(id).bind(project_id).bind(run_id).bind(action_type).bind(outcome)
  .bind(summary).bind(confidence).bind(created_at).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_save_agent_experience_consolidation(
    pool: &PgPool,
    project_id: &str,
    source_count: i64,
    source_digest: &str,
    consolidated_json: &serde_json::Value,
    consolidated_at: i64,
    source_revision: i64,
) -> Result<bool, String> {
    if source_count < 0
        || source_revision < 0
        || source_digest.len() != 64
        || !source_digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("Invalid Agent experience consolidation digest or revision".into());
    }
    let r = sqlx::query(
        r#"INSERT INTO agent.agent_experience_consolidations
     (project_id,source_count,source_digest,consolidated_json,consolidated_at_unix,source_revision)
     VALUES($1,$2,lower($3),$4,$5,$6)
     ON CONFLICT(project_id) DO UPDATE SET source_count=EXCLUDED.source_count,
       source_digest=EXCLUDED.source_digest,consolidated_json=EXCLUDED.consolidated_json,
       consolidated_at_unix=EXCLUDED.consolidated_at_unix,source_revision=EXCLUDED.source_revision
     WHERE agent.agent_experience_consolidations.source_revision<=EXCLUDED.source_revision"#,
    )
    .bind(project_id)
    .bind(source_count)
    .bind(source_digest)
    .bind(consolidated_json)
    .bind(consolidated_at)
    .bind(source_revision)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_upsert_agent_repair_strategy_attempt(
    pool: &PgPool,
    attempt_id: &str,
    project_id: &str,
    run_id: &str,
    failure_class: &str,
    strategy_id: &str,
    strategy_text: &str,
    outcome: &str,
    outcome_summary: &str,
    evidence_json: &serde_json::Value,
    evidence_sha256: &str,
    updated_at: i64,
) -> Result<bool, String> {
    if !matches!(
        outcome,
        "pending" | "verified_success" | "unresolved" | "awaiting_user_verification" | "unverified"
    ) || (!evidence_sha256.is_empty()
        && (evidence_sha256.len() != 64 || !evidence_sha256.bytes().all(|b| b.is_ascii_hexdigit())))
    {
        return Err("Invalid Agent repair strategy outcome or evidence digest".into());
    }
    let r=sqlx::query(
  r#"INSERT INTO agent.agent_repair_strategy_attempts
     (attempt_id,project_id,run_id,failure_class,strategy_id,strategy_text,outcome,outcome_summary,
      verification_evidence_json,verification_evidence_sha256,updated_at_unix)
     SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11
     WHERE EXISTS(SELECT 1 FROM agent.agent_run_repair_attempts WHERE id=$1 AND project_id=$2 AND run_id=$3)
     ON CONFLICT(attempt_id) DO UPDATE SET outcome=EXCLUDED.outcome,
       outcome_summary=EXCLUDED.outcome_summary,verification_evidence_json=EXCLUDED.verification_evidence_json,
       verification_evidence_sha256=EXCLUDED.verification_evidence_sha256,updated_at_unix=EXCLUDED.updated_at_unix
     WHERE agent.agent_repair_strategy_attempts.project_id=EXCLUDED.project_id
       AND agent.agent_repair_strategy_attempts.run_id=EXCLUDED.run_id"#
 ).bind(attempt_id).bind(project_id).bind(run_id).bind(failure_class).bind(strategy_id)
  .bind(strategy_text).bind(outcome).bind(outcome_summary).bind(evidence_json)
  .bind(evidence_sha256).bind(updated_at).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_update_agent_repair_strategy_memory(
    pool: &PgPool,
    project_id: &str,
    failure_class: &str,
    strategy_id: &str,
    strategy_text: &str,
    outcome: &str,
    summary: &str,
    verified_run_id: Option<&str>,
    evidence_sha256: &str,
    now: i64,
) -> Result<(), String> {
    if !matches!(
        outcome,
        "pending" | "verified_success" | "unresolved" | "awaiting_user_verification" | "unverified"
    ) || (!evidence_sha256.is_empty()
        && (evidence_sha256.len() != 64 || !evidence_sha256.bytes().all(|b| b.is_ascii_hexdigit())))
    {
        return Err("Invalid Agent strategy memory outcome or evidence digest".into());
    }
    sqlx::query(
  r#"INSERT INTO agent.agent_repair_strategy_memory
     (project_id,failure_class,strategy_id,strategy_text,attempts,verified_successes,unresolved_count,
      last_outcome,last_summary,last_verified_run_id,last_verification_evidence_sha256,updated_at_unix)
     VALUES($1,$2,$3,$4,1,CASE WHEN $5='verified_success' THEN 1 ELSE 0 END,
      CASE WHEN $5='unresolved' THEN 1 ELSE 0 END,$5,$6,
      CASE WHEN $5='verified_success' THEN $7 ELSE NULL END,$8,$9)
     ON CONFLICT(project_id,failure_class,strategy_id) DO UPDATE SET
      strategy_text=EXCLUDED.strategy_text,attempts=agent.agent_repair_strategy_memory.attempts+1,
      verified_successes=agent.agent_repair_strategy_memory.verified_successes+
        CASE WHEN EXCLUDED.last_outcome='verified_success' THEN 1 ELSE 0 END,
      unresolved_count=agent.agent_repair_strategy_memory.unresolved_count+
        CASE WHEN EXCLUDED.last_outcome='unresolved' THEN 1 ELSE 0 END,
      last_outcome=EXCLUDED.last_outcome,last_summary=EXCLUDED.last_summary,
      last_verified_run_id=COALESCE(EXCLUDED.last_verified_run_id,agent.agent_repair_strategy_memory.last_verified_run_id),
      last_verification_evidence_sha256=EXCLUDED.last_verification_evidence_sha256,
      updated_at_unix=EXCLUDED.updated_at_unix"#
 ).bind(project_id).bind(failure_class).bind(strategy_id).bind(strategy_text).bind(outcome)
  .bind(summary).bind(verified_run_id).bind(evidence_sha256).bind(now)
  .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(())
}

pub async fn pg_save_agent_experience_embedding_consolidation(
    pool: &PgPool,
    project_id: &str,
    source_digest: &str,
    model_id: &str,
    clusters_json: &serde_json::Value,
    created_at: i64,
) -> Result<bool, String> {
    if source_digest.len() != 64
        || !source_digest.bytes().all(|b| b.is_ascii_hexdigit())
        || model_id.trim().is_empty()
    {
        return Err("Invalid Agent embedding consolidation digest or model".into());
    }
    let r=sqlx::query(
  r#"INSERT INTO agent.agent_experience_embedding_consolidations
     (project_id,source_digest,model_id,clusters_json,created_at_unix)
     VALUES($1,lower($2),$3,$4,$5)
     ON CONFLICT(project_id) DO UPDATE SET source_digest=EXCLUDED.source_digest,
       model_id=EXCLUDED.model_id,clusters_json=EXCLUDED.clusters_json,created_at_unix=EXCLUDED.created_at_unix
     WHERE agent.agent_experience_embedding_consolidations.created_at_unix<=EXCLUDED.created_at_unix"#
 ).bind(project_id).bind(source_digest).bind(model_id).bind(clusters_json).bind(created_at)
  .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}

#[derive(Debug, Clone)]
pub struct PgOutboxEvent {
    pub id: String,
    pub project_id: String,
    pub aggregate_type: String,
    pub aggregate_id: String,
    pub event_type: String,
    pub idempotency_key: String,
    pub payload_json: serde_json::Value,
    pub available_at_unix: i64,
    pub created_at_unix: i64,
}
#[derive(Debug, Clone)]
pub struct PgClaimedOutboxEvent {
    pub id: String,
    pub project_id: String,
    pub aggregate_type: String,
    pub aggregate_id: String,
    pub event_type: String,
    pub payload_json: serde_json::Value,
    pub attempt_count: i64,
    pub lease_epoch: i64,
}
pub async fn pg_enqueue_agent_outbox_event(
    pool: &PgPool,
    e: &PgOutboxEvent,
) -> Result<bool, String> {
    if [
        e.aggregate_type.as_str(),
        e.aggregate_id.as_str(),
        e.event_type.as_str(),
        e.idempotency_key.as_str(),
    ]
    .iter()
    .any(|v| v.trim().is_empty())
    {
        return Err("Incomplete outbox event identity".into());
    }
    let r=sqlx::query("INSERT INTO agent.agent_outbox (id,project_id,aggregate_type,aggregate_id,event_type,idempotency_key,payload_json,status,available_at_unix,created_at_unix,updated_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,'pending',$8,$9,$9) ON CONFLICT(idempotency_key) DO NOTHING")
 .bind(&e.id).bind(&e.project_id).bind(&e.aggregate_type).bind(&e.aggregate_id).bind(&e.event_type).bind(&e.idempotency_key).bind(&e.payload_json).bind(e.available_at_unix).bind(e.created_at_unix).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_claim_agent_outbox_event(
    pool: &PgPool,
    worker_id: &str,
    now: i64,
    lease_ttl_secs: i64,
) -> Result<Option<PgClaimedOutboxEvent>, String> {
    if worker_id.trim().is_empty() || lease_ttl_secs <= 0 {
        return Err("Invalid outbox worker lease".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let row=sqlx::query("SELECT id,project_id,aggregate_type,aggregate_id,event_type,payload_json,attempt_count,lease_epoch FROM agent.agent_outbox WHERE (status='pending' AND available_at_unix<=$1) OR (status='processing' AND lease_expires_at_unix<=$1) ORDER BY available_at_unix,created_at_unix,id LIMIT 1 FOR UPDATE SKIP LOCKED")
 .bind(now).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let Some(row) = row else {
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(None);
    };
    use sqlx::Row;
    let id: String = row.try_get("id").map_err(|e| e.to_string())?;
    let epoch: i64 = row
        .try_get::<i64, _>("lease_epoch")
        .map_err(|e| e.to_string())?
        .saturating_add(1);
    let attempt: i64 = row
        .try_get::<i64, _>("attempt_count")
        .map_err(|e| e.to_string())?
        .saturating_add(1);
    sqlx::query("UPDATE agent.agent_outbox SET status='processing',attempt_count=$2,lease_owner=$3,lease_epoch=$4,lease_expires_at_unix=$5,updated_at_unix=$6 WHERE id=$1")
 .bind(&id).bind(attempt).bind(worker_id).bind(epoch).bind(now.saturating_add(lease_ttl_secs)).bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let event = PgClaimedOutboxEvent {
        id,
        project_id: row.try_get("project_id").map_err(|e| e.to_string())?,
        aggregate_type: row.try_get("aggregate_type").map_err(|e| e.to_string())?,
        aggregate_id: row.try_get("aggregate_id").map_err(|e| e.to_string())?,
        event_type: row.try_get("event_type").map_err(|e| e.to_string())?,
        payload_json: row.try_get("payload_json").map_err(|e| e.to_string())?,
        attempt_count: attempt,
        lease_epoch: epoch,
    };
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(Some(event))
}
pub async fn pg_finish_agent_outbox_event(
    pool: &PgPool,
    id: &str,
    worker_id: &str,
    epoch: i64,
    now: i64,
) -> Result<bool, String> {
    let r=sqlx::query("UPDATE agent.agent_outbox SET status='delivered',delivered_at_unix=$5,updated_at_unix=$5,lease_owner=NULL,lease_expires_at_unix=NULL WHERE id=$1 AND status='processing' AND lease_owner=$2 AND lease_epoch=$3 AND lease_expires_at_unix>$4")
 .bind(id).bind(worker_id).bind(epoch).bind(now).bind(now).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_retry_agent_outbox_event(
    pool: &PgPool,
    id: &str,
    worker_id: &str,
    epoch: i64,
    now: i64,
    available_at: i64,
    error: &str,
    max_attempts: i64,
) -> Result<bool, String> {
    if max_attempts < 1 {
        return Err("Outbox max attempts must be positive".into());
    }
    let r=sqlx::query("UPDATE agent.agent_outbox SET status=CASE WHEN attempt_count >= $7 THEN 'dead_letter' ELSE 'pending' END,available_at_unix=$5,last_error=$6,updated_at_unix=$5,lease_owner=NULL,lease_expires_at_unix=NULL WHERE id=$1 AND status='processing' AND lease_owner=$2 AND lease_epoch=$3 AND lease_expires_at_unix>$4")
 .bind(id).bind(worker_id).bind(epoch).bind(now).bind(available_at).bind(error).bind(max_attempts).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_link_agent_run_asset_job(
    pool: &PgPool,
    id: &str,
    project_id: &str,
    run_id: &str,
    action_key: &str,
    asset_project_id: &str,
    job_id: &str,
    created_at: i64,
) -> Result<bool, String> {
    let r=sqlx::query("INSERT INTO agent.agent_run_asset_jobs(id,project_id,run_id,action_key,asset_project_id,job_id,created_at_unix) SELECT $1,$2,$3,$4,$5,$6,$7 WHERE EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$3 AND project_id=$2) ON CONFLICT DO NOTHING")
 .bind(id).bind(project_id).bind(run_id).bind(action_key).bind(asset_project_id).bind(job_id).bind(created_at).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_create_asset_revision(
    pool: &PgPool,
    id: &str,
    asset_project_id: &str,
    parent_job_id: &str,
    job_type: &str,
    parent_title: &str,
    brief: &str,
    parameters_json: &str,
    target_project_id: Option<&str>,
    source_glb_sha256: &str,
    source_blend_available: bool,
    timestamp_unix: i64,
) -> Result<serde_json::Value, String> {
    if [id,asset_project_id,parent_job_id,job_type,parent_title,brief,source_glb_sha256]
        .iter().any(|value|value.trim().is_empty()) || timestamp_unix<0 {
        return Err("Invalid Asset revision request".into());
    }
    let parameters:serde_json::Value=serde_json::from_str(parameters_json)
        .map_err(|error|format!("Asset revision parameters are invalid JSON: {error}"))?;
    if !parameters.is_object() {
        return Err("Asset revision parameters must be a JSON object".into());
    }
    let mut tx=pool.begin().await.map_err(|error|error.to_string())?;
    let lock=sqlx::query("SELECT id FROM agent.asset_projects WHERE id=$1 FOR UPDATE")
        .bind(asset_project_id).fetch_optional(&mut *tx).await
        .map_err(|error|format!("ASSET_REVISION_PROJECT_LOCK_FAILED: {error}"))?;
    if lock.is_none(){return Err("ASSET_REVISION_PROJECT_NOT_FOUND".into());}
    let next_revision:i64=sqlx::query_scalar(
        "SELECT COALESCE(MAX(revision_number),0)+1 FROM agent.asset_jobs
         WHERE asset_project_id=$1 AND parent_job_id=$2"
    ).bind(asset_project_id).bind(parent_job_id).fetch_one(&mut *tx).await
      .map_err(|error|format!("ASSET_REVISION_NUMBER_ALLOCATION_FAILED: {error}"))?;
    let title=format!("{parent_title} · Revision {next_revision}").chars().take(120).collect::<String>();
    sqlx::query(
        "INSERT INTO agent.asset_jobs(
            id,asset_project_id,job_type,title,brief,parameters_json,status,priority,
            parent_job_id,revision_number,created_at_unix,updated_at_unix
         ) VALUES($1,$2,$3,$4,$5,$6,'awaiting_approval',50,$7,$8,$9,$9)"
    ).bind(id).bind(asset_project_id).bind(job_type).bind(&title).bind(brief)
     .bind(&parameters).bind(parent_job_id).bind(next_revision).bind(timestamp_unix)
     .execute(&mut *tx).await.map_err(|error|format!("ASSET_REVISION_JOB_INSERT_FAILED: {error}"))?;
    sqlx::query(
        "INSERT INTO agent.asset_conversation_messages(
            id,asset_project_id,job_id,role,content,created_at_unix
         ) VALUES($1,$2,$3,'user',$4,$5)"
    ).bind(uuid::Uuid::new_v4().to_string()).bind(asset_project_id).bind(id)
     .bind(brief).bind(timestamp_unix).execute(&mut *tx).await
     .map_err(|error|format!("ASSET_REVISION_MESSAGE_INSERT_FAILED: {error}"))?;
    let payload=serde_json::json!({
        "asset_project_id":asset_project_id,"job_id":id,
        "source_job_id":parent_job_id,"revision_number":next_revision,
        "source_glb_sha256":source_glb_sha256
    });
    if let Some(project_id)=target_project_id {
        crate::postgres_integrity::append_project_audit(
            &mut *tx,project_id,"asset.job.revision_created",Some(id),
            "asset-workspace",payload.clone(),timestamp_unix
        ).await?;
        crate::postgres_integrity::append_cross_system_event(
            &mut *tx,project_id,
            crate::cross_system_ledger::EventIngestRequest {
                source:"asset".into(),event_type:"asset.job.revision_created".into(),
                external_event_id:format!("{id}:revision_created"),
                correlation_id:Some(parent_job_id.to_owned()),
                actor:Some("asset-workspace".into()),occurred_at_unix:Some(timestamp_unix),
                payload:payload.clone(),
                evidence_refs:vec![format!("asset-job:{parent_job_id}"),format!("asset-job:{id}")],
            },timestamp_unix
        ).await?;
    }
    pg_enqueue_domain_outbox(
        &mut tx,&uuid::Uuid::new_v4().to_string(),"asset","asset_job_revision",
        id,"asset.job.revision_created",&payload,
        &format!("asset.job.revision_created:{id}"),timestamp_unix
    ).await.map_err(|error|error.to_string())?;
    tx.commit().await.map_err(|error|error.to_string())?;
    Ok(serde_json::json!({
        "id":id,"source_job_id":parent_job_id,"parent_job_id":parent_job_id,
        "revision_number":next_revision,"job_type":job_type,
        "source_glb":format!(".crai/jobs/{parent_job_id}/asset.glb"),
        "source_glb_sha256":source_glb_sha256,
        "source_blend_available":source_blend_available,
        "status":"awaiting_approval","requires_explicit_approval":true
    }))
}

pub async fn pg_create_or_retry_asset_promotion(
    pool: &PgPool,
    promotion_id: &str,
    command_id: &str,
    asset_project_id: &str,
    game_project_id: &str,
    job_id: &str,
    agent_id: &str,
    digest: &str,
    destination_relative_path: &str,
    artifact_url: &str,
    timestamp_unix: i64,
) -> Result<serde_json::Value, String> {
    if [promotion_id,command_id,asset_project_id,game_project_id,job_id,agent_id,digest,destination_relative_path,artifact_url]
        .iter().any(|value| value.trim().is_empty()) || timestamp_unix < 0 {
        return Err("Invalid Asset promotion request".into());
    }
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let parent_locked: Option<String> = sqlx::query_scalar(
        "SELECT id FROM agent.asset_jobs WHERE id=$1 AND asset_project_id=$2 FOR UPDATE"
    ).bind(job_id).bind(asset_project_id).fetch_optional(&mut *tx).await
      .map_err(|error| format!("ASSET_PROMOTION_JOB_LOCK_FAILED: {error}"))?;
    if parent_locked.is_none() { return Err("ASSET_PROMOTION_JOB_NOT_FOUND".into()); }
    let existing = sqlx::query(
        "SELECT id,status,sha256,destination_relative_path FROM agent.asset_promotions
         WHERE job_id=$1 AND game_project_id=$2 FOR UPDATE"
    ).bind(job_id).bind(game_project_id).fetch_optional(&mut *tx).await
        .map_err(|error| format!("ASSET_PROMOTION_LOOKUP_FAILED: {error}"))?;
    let (effective_id,effective_destination,was_retry) = if let Some(row)=existing {
        let id:String=row.get("id");
        let status:String=row.get("status");
        let existing_digest:String=row.get("sha256");
        let destination:String=row.get("destination_relative_path");
        if existing_digest != digest {
            return Err("ASSET_PROMOTION_CONFLICT: Existing promotion references a different GLB digest".into());
        }
        if status=="completed" {
            tx.commit().await.map_err(|error|error.to_string())?;
            return Ok(serde_json::json!({"promotion_id":id,"job_id":job_id,
                "game_project_id":game_project_id,"status":"completed",
                "destination_relative_path":destination,"sha256":digest,"idempotent_replay":true}));
        }
        if !matches!(status.as_str(),"queued"|"failed") {
            return Err("ASSET_PROMOTION_CONFLICT: Existing promotion has an unsupported state".into());
        }
        let pending:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM agent.asset_agent_commands
             WHERE agent_id=$1 AND command_type='promote_asset' AND status IN ('pending','running')
               AND payload_json->>'promotion_id'=$2)"
        ).bind(agent_id).bind(&id).fetch_one(&mut *tx).await
            .map_err(|error|format!("ASSET_PROMOTION_COMMAND_LOOKUP_FAILED: {error}"))?;
        if pending {
            tx.commit().await.map_err(|error|error.to_string())?;
            return Ok(serde_json::json!({"promotion_id":id,"job_id":job_id,
                "game_project_id":game_project_id,"status":"queued",
                "destination_relative_path":destination,"sha256":digest,"idempotent_replay":true}));
        }
        sqlx::query(
            "UPDATE agent.asset_promotions SET status='queued',error_text=NULL,updated_at_unix=$1
             WHERE id=$2 AND status IN ('queued','failed')"
        ).bind(timestamp_unix).bind(&id).execute(&mut *tx).await
            .map_err(|error|format!("ASSET_PROMOTION_RETRY_UPDATE_FAILED: {error}"))?;
        (id,destination,true)
    } else {
        sqlx::query(
            "INSERT INTO agent.asset_promotions(
                id,asset_project_id,game_project_id,job_id,agent_id,sha256,
                destination_relative_path,status,created_at_unix,updated_at_unix
             ) VALUES($1,$2,$3,$4,$5,$6,$7,'queued',$8,$8)"
        ).bind(promotion_id).bind(asset_project_id).bind(game_project_id).bind(job_id)
         .bind(agent_id).bind(digest).bind(destination_relative_path).bind(timestamp_unix)
         .execute(&mut *tx).await.map_err(|error|format!("ASSET_PROMOTION_INSERT_FAILED: {error}"))?;
        (promotion_id.to_owned(),destination_relative_path.to_owned(),false)
    };
    let payload=serde_json::json!({
        "promotion_id":effective_id,"game_project_id":game_project_id,
        "artifact_url":artifact_url,"sha256":digest,
        "destination_relative_path":effective_destination,"job_id":job_id
    });
    sqlx::query(
        "INSERT INTO agent.asset_agent_commands(
            id,asset_project_id,agent_id,command_type,payload_json,created_at_unix
         ) VALUES($1,$2,$3,'promote_asset',$4,$5)"
    ).bind(command_id).bind(asset_project_id).bind(agent_id).bind(&payload).bind(timestamp_unix)
     .execute(&mut *tx).await.map_err(|error|format!("ASSET_PROMOTION_COMMAND_INSERT_FAILED: {error}"))?;
    let event_type=if was_retry {"asset.promotion.retry_requested"} else {"asset.promotion.requested"};
    let audit_payload=serde_json::json!({
        "asset_project_id":asset_project_id,"promotion_id":effective_id,
        "job_id":job_id,"sha256":digest,
        "destination_relative_path":effective_destination,
        "agent_id":agent_id,"retry":was_retry
    });
    crate::postgres_integrity::append_project_audit(
        &mut *tx,game_project_id,event_type,Some(&effective_id),
        "asset-workspace",audit_payload.clone(),timestamp_unix
    ).await?;
    crate::postgres_integrity::append_cross_system_event(
        &mut *tx,game_project_id,
        crate::cross_system_ledger::EventIngestRequest {
            source:"asset".into(),event_type:event_type.to_owned(),
            external_event_id:if was_retry {
                format!("{effective_id}:retry:{command_id}")
            } else {
                format!("{effective_id}:requested")
            },
            correlation_id:Some(job_id.to_owned()),actor:Some("asset-workspace".into()),
            occurred_at_unix:Some(timestamp_unix),payload:audit_payload.clone(),
            evidence_refs:vec![format!("asset-job:{job_id}"),format!("asset-promotion:{effective_id}")],
        },timestamp_unix
    ).await?;
    pg_enqueue_domain_outbox(
        &mut tx,&uuid::Uuid::new_v4().to_string(),"asset","asset_promotion",
        &effective_id,event_type,&audit_payload,
        &format!("{event_type}:{effective_id}:{command_id}"),timestamp_unix
    ).await.map_err(|error|error.to_string())?;
    tx.commit().await.map_err(|error|error.to_string())?;
    Ok(serde_json::json!({
        "promotion_id":effective_id,"job_id":job_id,
        "game_project_id":game_project_id,"status":"queued",
        "destination_relative_path":effective_destination,"sha256":digest,
        "retry_scheduled":was_retry,"requires_explicit_user_action":true
    }))
}

pub async fn pg_revoke_asset_agent(
    pool: &PgPool,
    agent_id: &str,
    asset_project_id: &str,
    target_project_id: Option<&str>,
    timestamp_unix: i64,
) -> Result<serde_json::Value, String> {
    if agent_id.trim().is_empty() || asset_project_id.trim().is_empty() || timestamp_unix < 0 {
        return Err("Invalid Asset Agent revoke identity or timestamp".into());
    }
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let changed = sqlx::query(
        "UPDATE agent.asset_agents SET status='revoked'
         WHERE id=$1 AND asset_project_id=$2 AND status!='revoked'"
    ).bind(agent_id).bind(asset_project_id).execute(&mut *tx).await
        .map_err(|error| error.to_string())?;
    if changed.rows_affected() != 1 {
        return Err("ASSET_AGENT_REVOKE_CONFLICT: Agent not found or already revoked".into());
    }
    let released_jobs = sqlx::query(
        "UPDATE agent.asset_jobs SET status='queued',agent_id=NULL,updated_at_unix=$1
         WHERE agent_id=$2 AND status='running'"
    ).bind(timestamp_unix).bind(agent_id).execute(&mut *tx).await
        .map_err(|error| error.to_string())?.rows_affected();
    let failed_commands = sqlx::query(
        "UPDATE agent.asset_agent_commands
         SET status='failed',result_json=$1,completed_at_unix=$2
         WHERE agent_id=$3 AND status IN ('pending','running')"
    ).bind(serde_json::json!({"success":false,"error":"Agent was revoked before command completion"}))
     .bind(timestamp_unix).bind(agent_id).execute(&mut *tx).await
     .map_err(|error| error.to_string())?.rows_affected();
    let payload = serde_json::json!({
        "agent_id":agent_id,
        "asset_project_id":asset_project_id,
        "target_project_id":target_project_id,
        "status":"revoked",
        "released_jobs":released_jobs,
        "failed_commands":failed_commands,
        "timestamp_unix":timestamp_unix
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &uuid::Uuid::new_v4().to_string(),
        "asset",
        "asset_agent",
        agent_id,
        "asset.agent.revoked",
        &payload,
        &format!("asset.agent.revoked:{agent_id}:{timestamp_unix}"),
        timestamp_unix,
    ).await.map_err(|error| error.to_string())?;
    if let Some(project_id) = target_project_id {
        crate::postgres_integrity::append_project_audit(
            &mut *tx, project_id, "asset.agent.revoked", Some(agent_id),
            "asset-workspace", payload.clone(), timestamp_unix
        ).await?;
        crate::postgres_integrity::append_cross_system_event(
            &mut *tx,project_id,
            crate::cross_system_ledger::EventIngestRequest {
                source:"asset".into(),event_type:"asset.agent.revoked".into(),
                external_event_id:format!("{agent_id}:revoked:{timestamp_unix}"),
                correlation_id:Some(asset_project_id.to_owned()),
                actor:Some("asset-workspace".into()),occurred_at_unix:Some(timestamp_unix),
                payload:payload.clone(),evidence_refs:vec![format!("asset-agent:{agent_id}")],
            },timestamp_unix
        ).await?;
    }
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(serde_json::json!({
        "agent_id":agent_id,
        "status":"revoked",
        "released_jobs":released_jobs,
        "failed_commands":failed_commands
    }))
}

pub async fn pg_record_agent_arbitration_label(
    pool: &PgPool,
    id: &str,
    project_id: &str,
    run_id: &str,
    finding_id: &str,
    expected: &str,
    actual: &str,
    labeler: &str,
    rationale: &str,
    evidence: &serde_json::Value,
    created_at: i64,
) -> Result<bool, String> {
    if !["accept", "reject", "defer"].contains(&expected)
        || !["accept", "reject", "defer"].contains(&actual)
        || id.trim().is_empty() || project_id.trim().is_empty()
        || run_id.trim().is_empty() || finding_id.trim().is_empty()
        || labeler.trim().is_empty() || rationale.trim().is_empty()
        || !evidence.is_array() || evidence.as_array().is_some_and(|items| items.len() > 32)
    {
        return Err("Invalid arbitration label payload".into());
    }
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let result = sqlx::query(
        "INSERT INTO agent.agent_arbitration_labels(
            id,project_id,run_id,finding_id,expected_decision,actual_decision,
            labeler_id,rationale,evidence_refs_json,created_at_unix
         )
         SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10
         WHERE EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$3 AND project_id=$2)
         ON CONFLICT(id) DO NOTHING"
    )
    .bind(id).bind(project_id).bind(run_id).bind(finding_id).bind(expected)
    .bind(actual).bind(labeler).bind(rationale).bind(evidence).bind(created_at)
    .execute(&mut *tx).await.map_err(|error| error.to_string())?;
    let inserted = result.rows_affected() == 1;
    if inserted {
        let payload = serde_json::json!({
            "label_id": id,
            "project_id": project_id,
            "run_id": run_id,
            "finding_id": finding_id,
            "expected_decision": expected,
            "actual_decision": actual,
            "agreement": expected == actual,
            "labeler_id": labeler,
            "rationale": rationale,
            "evidence_refs": evidence,
            "created_at_unix": created_at
        });
        pg_enqueue_domain_outbox(
            &mut tx,
            &uuid::Uuid::new_v4().to_string(),
            "agent",
            "agent_arbitration_label",
            id,
            "agent.arbitration.human_label_submitted",
            &payload,
            &format!("agent.arbitration.human_label_submitted:{id}"),
            created_at,
        ).await.map_err(|error| error.to_string())?;
        crate::postgres_integrity::append_project_audit(
            &mut *tx,
            project_id,
            "agent.arbitration.human_label_submitted",
            Some(id),
            labeler,
            payload,
            created_at,
        ).await?;
    }
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(inserted)
}
#[derive(Debug, Clone)]
pub struct PgKnowledgeSource {
    pub id: String,
    pub canonical_url: String,
    pub title: Option<String>,
    pub publisher: Option<String>,
    pub domain: Option<String>,
    pub document_type: Option<String>,
    pub created_at_unix: i64,
}
#[derive(Debug, Clone)]
pub struct PgKnowledgeSourceVersion {
    pub id: String,
    pub source_id: String,
    pub research_request_id: Option<String>,
    pub predecessor_version_id: Option<String>,
    pub content_sha256: String,
    pub archive_relative_path: String,
    pub acquisition_status: String,
    pub acquired_at_unix: i64,
}
#[derive(Debug, Clone)]
pub struct PgKnowledgeArtifact {
    pub id: String,
    pub source_version_id: String,
    pub artifact_type: String,
    pub format: String,
    pub content: String,
    pub content_sha256: String,
    pub created_at_unix: i64,
}

/// Return Navigation's Knowledge item and chunk counts from the PostgreSQL
/// catalog. The catalog stores locators/metadata only; source payloads remain
/// in their owning Knowledge tables and immutable generation files.

/// Reconcile the Knowledge Item locator projection in PostgreSQL from the
/// immutable active-generation manifest. Chunk bodies remain in generation
/// files; this transaction only stores metadata and relative artifact locators.

/// Persist a Navigation trace, its optional execution link, and bounded source
/// locator projections atomically in the Agent PostgreSQL pool.
pub async fn pg_record_navigation_trace(
    pool: &PgPool,
    trace_id: &str,
    query_text: &str,
    project_id: Option<&str>,
    strategy: &serde_json::Value,
    refs: &serde_json::Value,
) -> Result<(), String> {
    let mut tx=pool.begin().await.map_err(|error|format!("Navigation trace transaction begin failed: {error}"))?;
    sqlx::query(
        "INSERT INTO agent.navigation_traces
         (id,query_text,project_id,strategy_json,result_refs_json)
         VALUES ($1,$2,$3,$4,$5)"
    ).bind(trace_id).bind(query_text).bind(project_id)
     .bind(strategy).bind(refs).execute(&mut *tx).await
     .map_err(|error|format!("Navigation trace insert failed: {error}"))?;
    if let Some(query_execution_id)=strategy.get("query_execution_id").and_then(serde_json::Value::as_str) {
        sqlx::query(
            "INSERT INTO agent.navigation_query_links
             (trace_id,query_execution_id,parent_execution_id,project_id)
             VALUES ($1,$2,$3,$4)"
        ).bind(trace_id).bind(query_execution_id)
         .bind(strategy.get("parent_execution_id").and_then(serde_json::Value::as_str))
         .bind(project_id).execute(&mut *tx).await
         .map_err(|error|format!("Navigation execution link insert failed: {error}"))?;
    }
    if let Some(items)=refs.as_array() {
        for item in items {
            let source_kind=item.get("source_kind").and_then(serde_json::Value::as_str).unwrap_or("");
            let source_id=item.get("source_id").and_then(serde_json::Value::as_str).unwrap_or("");
            if source_kind.is_empty() || source_id.is_empty() { continue; }
            sqlx::query(
                "INSERT INTO agent.navigation_source_catalog
                 (source_kind,namespace,native_id,project_id,display_label,metadata_json)
                 VALUES ($1,$2,$3,$4,$5,$6)
                 ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
                   project_id=EXCLUDED.project_id,display_label=EXCLUDED.display_label,
                   metadata_json=EXCLUDED.metadata_json,updated_at=now()"
            ).bind(source_kind)
             .bind(item.get("namespace").and_then(serde_json::Value::as_str).unwrap_or(""))
             .bind(source_id).bind(project_id)
             .bind(item.get("title").and_then(serde_json::Value::as_str).unwrap_or(""))
             .bind(item).execute(&mut *tx).await
             .map_err(|error|format!("Navigation source projection failed: {error}"))?;
        }
    }
    tx.commit().await.map_err(|error|format!("Navigation trace transaction commit failed: {error}"))
}

pub async fn pg_synchronize_knowledge_navigation_catalog(
    pool: &PgPool,
    knowledge_root: &std::path::Path,
) -> Result<serde_json::Value, String> {
    let generation_id=std::fs::read_to_string(
        knowledge_root.join("State").join("active-generation.txt")
    ).map_err(|error|format!("Active Knowledge Generation pointer is unavailable: {error}"))?
        .trim().to_owned();
    if generation_id.is_empty()
        || generation_id.contains('/')
        || generation_id.contains('\\')
        || generation_id=="." || generation_id==".." {
        return Err("Active Knowledge Generation ID is invalid".into());
    }
    let generation_dir=knowledge_root.join("Generations").join(&generation_id);
    let manifest_path=generation_dir.join("manifest.json");
    let manifest:serde_json::Value=serde_json::from_slice(
        &std::fs::read(&manifest_path).map_err(|error|format!("Knowledge manifest read failed: {error}"))?
    ).map_err(|error|format!("Knowledge manifest parse failed: {error}"))?;
    let documents=manifest.get("documents").and_then(serde_json::Value::as_object)
        .ok_or("Knowledge manifest has no documents map")?;
    let mut tx=pool.begin().await.map_err(|error|format!("Navigation catalog transaction begin failed: {error}"))?;
    let mut items=0i64;
    let mut chunks=0i64;
    let mut item_catalog_batch=Vec::<(String,String,String,serde_json::Value)>::with_capacity(500);
    let manifest_chunk_count=documents.values().map(|document|
        document.get("chunk_count").and_then(serde_json::Value::as_i64).unwrap_or(0)
    ).sum::<i64>();
    let indexed_chunk_count: Option<i64> = sqlx::query_scalar(
        "SELECT chunk_count FROM agent.navigation_generation_chunk_index_state WHERE generation_id=$1"
    ).bind(&generation_id).fetch_optional(&mut *tx).await
     .map_err(|error|format!("PostgreSQL Navigation Chunk index state lookup failed: {error}"))?;
    let rebuild_chunk_index=indexed_chunk_count!=Some(manifest_chunk_count);
    if rebuild_chunk_index {
        sqlx::query("DELETE FROM agent.navigation_knowledge_chunk_terms WHERE generation_id=$1")
            .bind(&generation_id).execute(&mut *tx).await
            .map_err(|error|format!("PostgreSQL Navigation Chunk index reset failed: {error}"))?;
    }
    let mut chunk_term_batch=Vec::<(String,String,i64,String)>::with_capacity(4_000);
    for (document_id,document) in documents {
        let source_path=document.get("source_path").and_then(serde_json::Value::as_str).unwrap_or("");
        let artifact=document.get("artifact").and_then(serde_json::Value::as_str).unwrap_or("");
        let expected=format!("documents/{document_id}.jsonl");
        if artifact!=expected {
            return Err(format!("Knowledge Item artifact locator mismatch for {document_id}"));
        }
        if !generation_dir.join(&expected).is_file() {
            return Err(format!("Knowledge Item artifact is missing for {document_id}"));
        }
        let chunk_count=document.get("chunk_count").and_then(serde_json::Value::as_i64).unwrap_or(0);
        if chunk_count<0 { return Err(format!("Negative Knowledge chunk count for {document_id}")); }
        let category=crate::navigation::navigation_document_category(source_path);
        let metadata=serde_json::json!({
            "document_id":document_id,"source_path":source_path,"category":category,
            "generation_id":generation_id,"chunk_count":chunk_count,
            "source_version":document.get("source_version"),
            "artifact":artifact,"artifact_size_bytes":document.get("artifact_size_bytes"),
            "size_bytes":document.get("size_bytes")
        });
        item_catalog_batch.push((generation_id.clone(),document_id.clone(),source_path.to_owned(),metadata));
        if item_catalog_batch.len()>=500 {
            pg_flush_navigation_item_catalog(&mut tx,&mut item_catalog_batch).await?;
        }
        items+=1;
        chunks=chunks.saturating_add(chunk_count);
        if rebuild_chunk_index {
            let artifact_path=generation_dir.join(&expected);
            let path_terms=crate::navigation::navigation_path_terms(source_path);
            let file=std::fs::File::open(&artifact_path)
                .map_err(|error|format!("Knowledge Item artifact open failed: {error}"))?;
            let mut reader=std::io::BufReader::new(file);
            let mut line=Vec::with_capacity(8192);
            let mut chunk_index=0i64;
            loop {
                use std::io::BufRead;
                line.clear();
                let read=reader.read_until(b'\n',&mut line)
                    .map_err(|error|format!("Knowledge Chunk index read failed: {error}"))?;
                if read==0 { break; }
                let chunk:serde_json::Value=serde_json::from_slice(&line)
                    .map_err(|error|format!("Knowledge Chunk index JSON is invalid: {error}"))?;
                let content=chunk.get("content").and_then(serde_json::Value::as_str).unwrap_or("");
                let mut terms=crate::navigation::navigation_query_terms(content)
                    .into_iter().take(16).collect::<std::collections::BTreeSet<_>>();
                terms.extend(path_terms.iter().cloned());
                for term in terms {
                    chunk_term_batch.push((generation_id.clone(),document_id.clone(),chunk_index,term));
                    if chunk_term_batch.len()>=4_000 {
                        pg_flush_navigation_chunk_terms(&mut tx,&mut chunk_term_batch).await?;
                    }
                }
                chunk_index=chunk_index.saturating_add(1);
            }
            if chunk_index!=chunk_count {
                return Err(format!("Knowledge Chunk index count mismatch for {document_id}: expected {chunk_count}, found {chunk_index}"));
            }
        }
    }
    pg_flush_navigation_item_catalog(&mut tx,&mut item_catalog_batch).await?;
    if rebuild_chunk_index {
        pg_flush_navigation_chunk_terms(&mut tx,&mut chunk_term_batch).await?;
        sqlx::query(
            "INSERT INTO agent.navigation_generation_chunk_index_state(generation_id,chunk_count)
             VALUES($1,$2) ON CONFLICT(generation_id) DO UPDATE SET
             chunk_count=EXCLUDED.chunk_count,indexed_at=now()"
        ).bind(&generation_id).bind(manifest_chunk_count).execute(&mut *tx).await
         .map_err(|error|format!("PostgreSQL Navigation Chunk index state update failed: {error}"))?;
    }
    sqlx::query("DELETE FROM agent.navigation_knowledge_chunk_terms WHERE generation_id<>$1")
        .bind(&generation_id).execute(&mut *tx).await
        .map_err(|error|format!("Stale PostgreSQL Navigation Chunk index cleanup failed: {error}"))?;
    sqlx::query("DELETE FROM agent.navigation_generation_chunk_index_state WHERE generation_id<>$1")
        .bind(&generation_id).execute(&mut *tx).await
        .map_err(|error|format!("Stale PostgreSQL Navigation Chunk index state cleanup failed: {error}"))?;
    sqlx::query(
        "DELETE FROM agent.navigation_source_catalog
         WHERE source_kind='knowledge_item' AND namespace<>$1"
    ).bind(&generation_id).execute(&mut *tx).await
     .map_err(|error|format!("Stale Knowledge Item PostgreSQL catalog cleanup failed: {error}"))?;
    sqlx::query(
        "DELETE FROM agent.navigation_source_catalog WHERE source_kind='knowledge_chunk'"
    ).execute(&mut *tx).await
     .map_err(|error|format!("Legacy Knowledge Chunk PostgreSQL catalog cleanup failed: {error}"))?;
    tx.commit().await.map_err(|error|format!("Navigation catalog transaction commit failed: {error}"))?;
    Ok(serde_json::json!({
        "generation_id":generation_id,"knowledge_items_indexed":items,
        "knowledge_chunks_available":chunks,"storage":"postgresql",
        "catalog_scope":"knowledge_item_locators_only"
    }))
}

async fn pg_flush_navigation_item_catalog(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rows: &mut Vec<(String,String,String,serde_json::Value)>,
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let batch=std::mem::take(rows);
    let mut query=sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "INSERT INTO agent.navigation_source_catalog
         (source_kind,namespace,native_id,project_id,display_label,metadata_json) "
    );
    query.push_values(batch.iter(),|mut values,row|{
        values.push_bind("knowledge_item")
            .push_bind(&row.0)
            .push_bind(&row.1)
            .push_bind(Option::<String>::None)
            .push_bind(&row.2)
            .push_bind(&row.3);
    });
    query.push(
        " ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
          display_label=EXCLUDED.display_label,
          metadata_json=EXCLUDED.metadata_json,
          updated_at=now()"
    );
    query.build().execute(&mut **tx).await
        .map_err(|error|format!("Knowledge Item PostgreSQL catalog batch upsert failed: {error}"))?;
    Ok(())
}

async fn pg_flush_navigation_chunk_terms(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    rows: &mut Vec<(String, String, i64, String)>,
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let batch = std::mem::take(rows);
    let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "INSERT INTO agent.navigation_knowledge_chunk_terms (generation_id,document_id,chunk_index,term) ",
    );
    query.push_values(batch.iter(), |mut values, row| {
        values.push_bind(&row.0).push_bind(&row.1).push_bind(row.2).push_bind(&row.3);
    });
    query.push(" ON CONFLICT DO NOTHING");
    query.build().execute(&mut **tx).await
        .map_err(|error| format!("PostgreSQL Navigation Chunk term batch insert failed: {error}"))?;
    Ok(())
}

pub async fn pg_search_knowledge_chunk_refs(
    pool: &PgPool,
    queries: Vec<String>,
    category: Option<String>,
    limit: usize,
) -> Result<Vec<crate::retriever::RankedChunkRef>, String> {
    let terms = crate::navigation::ordered_navigation_terms(
        &queries.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    if terms.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT t.document_id,t.chunk_index,COUNT(DISTINCT t.term)::BIGINT AS matched_terms
         FROM agent.navigation_knowledge_chunk_terms t
         JOIN agent.navigation_source_catalog c
           ON c.source_kind='knowledge_item'
          AND c.namespace=t.generation_id
          AND c.native_id=t.document_id
         WHERE t.term=ANY($1)
           AND ($2::TEXT IS NULL OR c.metadata_json->>'category'=$2)
         GROUP BY t.generation_id,t.document_id,t.chunk_index
         ORDER BY matched_terms DESC,t.document_id,t.chunk_index
         LIMIT $3",
    )
    .bind(&terms)
    .bind(category.as_deref().filter(|value| !value.trim().is_empty()))
    .bind(limit.min(100) as i64)
    .fetch_all(pool).await
    .map_err(|error| format!("PostgreSQL Knowledge Chunk term lookup failed: {error}"))?;
    use sqlx::Row;
    let mut results = Vec::with_capacity(rows.len());
    for row in rows {
        let document_id: String = row.try_get("document_id").map_err(|error| error.to_string())?;
        let chunk_index: i64 = row.try_get("chunk_index").map_err(|error| error.to_string())?;
        let matched_terms: i64 = row.try_get("matched_terms").map_err(|error| error.to_string())?;
        if chunk_index < 0 || document_id.len() != 64
            || !document_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        results.push(crate::retriever::RankedChunkRef {
            chunk_id: format!("{document_id}:{chunk_index}"),
            score: matched_terms as f64 / terms.len() as f64,
        });
    }
    Ok(results)
}

pub async fn pg_knowledge_navigation_index_status(
    pool: &PgPool,
) -> Result<(i64, i64), sqlx::Error> {
    let row = sqlx::query(
        "SELECT COUNT(*)::BIGINT AS indexed_items,
                COALESCE(SUM(
                    CASE
                      WHEN COALESCE(metadata_json->>'chunk_count','') ~ '^[0-9]+$'
                      THEN (metadata_json->>'chunk_count')::BIGINT
                      ELSE 0
                    END
                ),0)::BIGINT AS indexed_chunks
         FROM agent.navigation_source_catalog
         WHERE source_kind='knowledge_item'"
    ).fetch_one(pool).await?;
    Ok((
        sqlx::Row::get(&row,"indexed_items"),
        sqlx::Row::get(&row,"indexed_chunks"),
    ))
}

pub async fn pg_create_knowledge_research_request(
    pool: &PgPool,
    id: &str,
    query: &str,
    scope: &serde_json::Value,
    now: i64,
) -> Result<bool, String> {
    if id.trim().is_empty() || query.trim().is_empty() || query.len() > 16 * 1024 {
        return Err("Invalid Knowledge research request".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.research_requests(id,query,scope_json,status,created_at_unix,updated_at_unix) VALUES($1,$2,$3,'pending',$4,$4) ON CONFLICT(id) DO NOTHING")
 .bind(id).bind(query).bind(scope).bind(now).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_list_knowledge_research_requests(
    pool:&PgPool,limit:i64
)->Result<Vec<serde_json::Value>,String>{
    let rows=sqlx::query(
        "SELECT id,query,scope_json,status,error,created_at_unix,updated_at_unix
         FROM knowledge.research_requests ORDER BY updated_at_unix DESC,id DESC LIMIT $1"
    ).bind(limit.clamp(1,500)).fetch_all(pool).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    rows.into_iter().map(|r|Ok(serde_json::json!({
        "request_id":r.try_get::<String,_>("id").map_err(|e|e.to_string())?,
        "query":r.try_get::<String,_>("query").map_err(|e|e.to_string())?,
        "scope_json":r.try_get::<Option<serde_json::Value>,_>("scope_json").map_err(|e|e.to_string())?,
        "status":r.try_get::<String,_>("status").map_err(|e|e.to_string())?,
        "error":r.try_get::<Option<String>,_>("error").map_err(|e|e.to_string())?,
        "created_at_unix":r.try_get::<i64,_>("created_at_unix").map_err(|e|e.to_string())?,
        "updated_at_unix":r.try_get::<i64,_>("updated_at_unix").map_err(|e|e.to_string())?
    }))).collect()
}
pub async fn pg_list_knowledge_research_candidates(
    pool:&PgPool,request_id:&str,limit:i64
)->Result<Vec<serde_json::Value>,String>{
    let rows=sqlx::query(
        "SELECT id,title,canonical_url,domain,snippet,search_engine,published_at,relevance_score,status,created_at_unix
         FROM knowledge.research_candidates WHERE research_request_id=$1
         ORDER BY relevance_score DESC,created_at_unix DESC,id DESC LIMIT $2"
    ).bind(request_id).bind(limit.clamp(1,500)).fetch_all(pool).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    rows.into_iter().map(|r|Ok(serde_json::json!({
        "candidate_id":r.try_get::<String,_>("id").map_err(|e|e.to_string())?,
        "title":r.try_get::<String,_>("title").map_err(|e|e.to_string())?,
        "url":r.try_get::<String,_>("canonical_url").map_err(|e|e.to_string())?,
        "domain":r.try_get::<String,_>("domain").map_err(|e|e.to_string())?,
        "snippet":r.try_get::<Option<String>,_>("snippet").map_err(|e|e.to_string())?,
        "engine":r.try_get::<Option<String>,_>("search_engine").map_err(|e|e.to_string())?,
        "published_at":r.try_get::<Option<String>,_>("published_at").map_err(|e|e.to_string())?,
        "relevance_score":r.try_get::<i64,_>("relevance_score").map_err(|e|e.to_string())?,
        "status":r.try_get::<String,_>("status").map_err(|e|e.to_string())?,
        "created_at_unix":r.try_get::<i64,_>("created_at_unix").map_err(|e|e.to_string())?
    }))).collect()
}
pub async fn pg_transition_knowledge_research_request(
    pool: &PgPool,
    id: &str,
    expected: &str,
    next: &str,
    error: Option<&str>,
    now: i64,
) -> Result<bool, String> {
    if !matches!(expected, "pending" | "searching")
        || !matches!(next, "searching" | "completed" | "failed" | "cancelled")
    {
        return Err("Invalid Knowledge research request transition".into());
    }
    let r=sqlx::query("UPDATE knowledge.research_requests SET status=$3,error=$4,updated_at_unix=$5 WHERE id=$1 AND status=$2")
 .bind(id).bind(expected).bind(next).bind(error).bind(now).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_upsert_knowledge_research_candidate(
    pool: &PgPool,
    id: &str,
    request_id: Option<&str>,
    title: &str,
    url: &str,
    domain: &str,
    snippet: Option<&str>,
    search_engine: Option<&str>,
    published_at: Option<&str>,
    relevance_score: i64,
    status: &str,
    now: i64,
) -> Result<bool, String> {
    if title.trim().is_empty()
        || url.trim().is_empty()
        || domain.trim().is_empty()
        || !matches!(status, "discovered" | "selected" | "rejected" | "acquired")
    {
        return Err("Invalid Knowledge research candidate".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.research_candidates(id,research_request_id,title,canonical_url,domain,snippet,search_engine,published_at,relevance_score,status,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(research_request_id,canonical_url) DO UPDATE SET title=EXCLUDED.title,domain=EXCLUDED.domain,snippet=EXCLUDED.snippet,search_engine=EXCLUDED.search_engine,published_at=EXCLUDED.published_at,relevance_score=EXCLUDED.relevance_score,status=EXCLUDED.status")
 .bind(id).bind(request_id).bind(title).bind(url).bind(domain).bind(snippet).bind(search_engine).bind(published_at).bind(relevance_score).bind(status).bind(now)
 .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_upsert_knowledge_refresh_schedule(
    pool: &PgPool,
    source_id: &str,
    interval_seconds: i64,
    enabled: bool,
    next_refresh_at: i64,
    now: i64,
) -> Result<bool, String> {
    if !(3600..=2592000).contains(&interval_seconds) {
        return Err("Knowledge refresh interval is outside 1 hour to 30 days".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.refresh_schedules(source_id,interval_seconds,enabled,next_refresh_at_unix,failure_count,created_at_unix,updated_at_unix) VALUES($1,$2,$3,$4,0,$5,$5) ON CONFLICT(source_id) DO UPDATE SET interval_seconds=EXCLUDED.interval_seconds,enabled=EXCLUDED.enabled,next_refresh_at_unix=EXCLUDED.next_refresh_at_unix,updated_at_unix=EXCLUDED.updated_at_unix")
 .bind(source_id).bind(interval_seconds).bind(enabled).bind(next_refresh_at).bind(now)
 .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_list_due_knowledge_refresh_sources(
    pool: &PgPool,
    now: i64,
    limit: i64,
) -> Result<Vec<(String, i64, i64)>, sqlx::Error> {
    sqlx::query_as("SELECT source_id,interval_seconds,failure_count FROM knowledge.refresh_schedules WHERE enabled=TRUE AND next_refresh_at_unix<=$1 ORDER BY next_refresh_at_unix,source_id LIMIT $2")
 .bind(now).bind(limit.clamp(1,1000)).fetch_all(pool).await
}
/// Atomically claim due Knowledge refresh schedules with a fenced lease.
pub async fn pg_claim_due_knowledge_refresh_sources(
    pool:&PgPool,worker:&str,now:i64,limit:i64,lease_seconds:i64
)->Result<Vec<(String,i64,i64,i64)>,String>{
    if worker.trim().is_empty(){return Err("Knowledge refresh worker identity is empty".into());}
    sqlx::query_as(
      "WITH due AS (
         SELECT source_id FROM knowledge.refresh_schedules
         WHERE enabled=TRUE AND next_refresh_at_unix<=$1
           AND (lease_expires_at_unix IS NULL OR lease_expires_at_unix<=$1)
         ORDER BY next_refresh_at_unix,source_id
         FOR UPDATE SKIP LOCKED LIMIT $2
       )
       UPDATE knowledge.refresh_schedules AS schedule
       SET lease_owner=$3,lease_generation=schedule.lease_generation+1,
           lease_expires_at_unix=$1+$4,updated_at_unix=$1
       FROM due WHERE schedule.source_id=due.source_id
       RETURNING schedule.source_id,schedule.interval_seconds,schedule.failure_count,
                 schedule.lease_generation"
    ).bind(now).bind(limit.clamp(1,100) as i64).bind(worker)
     .bind(lease_seconds.clamp(30,7200)).fetch_all(pool).await.map_err(|e|e.to_string())
}
/// Extend a live refresh lease without changing its fencing generation.
pub async fn pg_heartbeat_knowledge_refresh_lease(
    pool: &PgPool,
    source_id: &str,
    worker: &str,
    generation: i64,
    now: i64,
    lease_seconds: i64,
) -> Result<bool, String> {
    if worker.trim().is_empty() {
        return Err("Knowledge refresh worker identity is empty".into());
    }
    let result = sqlx::query(
        "UPDATE knowledge.refresh_schedules
         SET lease_expires_at_unix=$5, updated_at_unix=$4
         WHERE source_id=$1 AND lease_owner=$2 AND lease_generation=$3
           AND lease_expires_at_unix>$4 AND enabled=TRUE"
    )
    .bind(source_id)
    .bind(worker)
    .bind(generation)
    .bind(now)
    .bind(now + lease_seconds.clamp(30, 7200))
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_finish_knowledge_refresh_lease(
    pool:&PgPool,source_id:&str,worker:&str,generation:i64,now:i64,
    error:Option<&str>
)->Result<bool,String>{
    let result=sqlx::query(
      "UPDATE knowledge.refresh_schedules SET
         last_refresh_at_unix=CASE WHEN $5 IS NULL THEN $4 ELSE last_refresh_at_unix END,
         last_error=CASE WHEN $5 IS NULL THEN NULL ELSE left($5,4000) END,
         failure_count=CASE WHEN $5 IS NULL THEN 0 ELSE LEAST(failure_count+1,16) END,
         next_refresh_at_unix=CASE WHEN $5 IS NULL THEN $4+interval_seconds
           ELSE $4+LEAST(21600,300*(1 << LEAST(failure_count,7))) END,
         lease_owner=NULL,lease_expires_at_unix=NULL,updated_at_unix=$4
       WHERE source_id=$1 AND lease_owner=$2 AND lease_generation=$3
         AND lease_expires_at_unix>$4"
    ).bind(source_id).bind(worker).bind(generation).bind(now).bind(error)
     .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(result.rows_affected()==1)
}
pub async fn pg_complete_knowledge_refresh(
    pool: &PgPool,
    source_id: &str,
    expected_next_refresh_at: i64,
    now: i64,
    error: Option<&str>,
) -> Result<bool, String> {
    let r=sqlx::query("UPDATE knowledge.refresh_schedules SET last_refresh_at_unix=$3,last_error=$4,failure_count=CASE WHEN $4 IS NULL THEN 0 ELSE failure_count+1 END,next_refresh_at_unix=CASE WHEN $4 IS NULL THEN $3+interval_seconds ELSE $3+LEAST(interval_seconds,3600)*LEAST(failure_count+1,24) END,updated_at_unix=$3 WHERE source_id=$1 AND next_refresh_at_unix=$2")
 .bind(source_id).bind(expected_next_refresh_at).bind(now).bind(error)
 .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_upsert_knowledge_source(
    pool: &PgPool,
    s: &PgKnowledgeSource,
) -> Result<bool, String> {
    let r=sqlx::query("INSERT INTO knowledge.sources(id,canonical_url,title,publisher,domain,document_type,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(canonical_url) DO UPDATE SET title=COALESCE(EXCLUDED.title,knowledge.sources.title),publisher=COALESCE(EXCLUDED.publisher,knowledge.sources.publisher),domain=COALESCE(EXCLUDED.domain,knowledge.sources.domain),document_type=COALESCE(EXCLUDED.document_type,knowledge.sources.document_type) WHERE knowledge.sources.id=EXCLUDED.id")
 .bind(&s.id).bind(&s.canonical_url).bind(&s.title).bind(&s.publisher).bind(&s.domain).bind(&s.document_type).bind(s.created_at_unix).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
#[derive(Debug, Clone)]
pub struct PgKnowledgeAcquisitionCommit {
    pub source: PgKnowledgeSource,
    pub version_id: String,
    pub research_request_id: Option<String>,
    pub version_label: Option<String>,
    pub published_at: Option<String>,
    pub updated_at: Option<String>,
    pub content_type: Option<String>,
    pub content_sha256: String,
    pub archive_relative_path: String,
    pub acquired_at_unix: i64,
    pub candidate_id: Option<String>,
}
/// Atomically publish acquired source metadata, request/candidate state, and an outbox event.
pub async fn pg_commit_knowledge_acquisition(
    pool: &PgPool,
    c: &PgKnowledgeAcquisitionCommit,
) -> Result<(String, String, bool), String> {
    if c.source.id.trim().is_empty()
        || c.source.canonical_url.trim().is_empty()
        || c.version_id.trim().is_empty()
        || c.archive_relative_path.trim().is_empty()
        || !valid_sha256(&c.content_sha256)
    {
        return Err("Invalid Knowledge acquisition commit contract".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    // Serialize creation for a canonical URL even when no source row exists yet.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(&c.source.canonical_url)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    let existing: Option<String> =
        sqlx::query_scalar("SELECT id FROM knowledge.sources WHERE canonical_url=$1 FOR UPDATE")
            .bind(&c.source.canonical_url)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    let source_id = existing.unwrap_or_else(|| c.source.id.clone());
    let source_write=sqlx::query(
  "INSERT INTO knowledge.sources(id,canonical_url,title,publisher,domain,document_type,created_at_unix)
   VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(canonical_url) DO UPDATE SET
   title=COALESCE(EXCLUDED.title,knowledge.sources.title),publisher=COALESCE(EXCLUDED.publisher,knowledge.sources.publisher),
   domain=COALESCE(EXCLUDED.domain,knowledge.sources.domain),document_type=COALESCE(EXCLUDED.document_type,knowledge.sources.document_type)
"
 ).bind(&source_id).bind(&c.source.canonical_url).bind(&c.source.title).bind(&c.source.publisher)
  .bind(&c.source.domain).bind(&c.source.document_type).bind(c.source.created_at_unix)
  .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if source_write.rows_affected() != 1 {
        return Err("KNOWLEDGE_SOURCE_IDENTITY_CONFLICT".into());
    }
    let predecessor:Option<String>=sqlx::query_scalar(
  "SELECT id FROM knowledge.source_versions WHERE source_id=$1 ORDER BY acquired_at_unix DESC,id DESC LIMIT 1"
 ).bind(&source_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let version=sqlx::query(
  "INSERT INTO knowledge.source_versions(id,source_id,research_request_id,predecessor_version_id,version_label,published_at,updated_at,acquired_at_unix,content_type,content_sha256,archive_relative_path,acquisition_status)
   VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,lower($10),$11,'complete') ON CONFLICT(source_id,content_sha256) DO NOTHING"
 ).bind(&c.version_id).bind(&source_id).bind(&c.research_request_id).bind(&predecessor)
  .bind(&c.version_label).bind(&c.published_at).bind(&c.updated_at).bind(c.acquired_at_unix)
  .bind(&c.content_type).bind(&c.content_sha256).bind(&c.archive_relative_path)
  .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let duplicate = version.rows_affected() == 0;
    let persisted_version = if duplicate {
        sqlx::query_scalar("SELECT id FROM knowledge.source_versions WHERE source_id=$1 AND content_sha256=lower($2)")
   .bind(&source_id).bind(&c.content_sha256).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?
    } else {
        c.version_id.clone()
    };
    if let Some(request_id) = c.research_request_id.as_deref() {
        let r=sqlx::query("UPDATE knowledge.research_requests SET status='completed',error=NULL,updated_at_unix=$2 WHERE id=$1 AND status IN ('pending','searching','completed')")
   .bind(request_id).bind(c.acquired_at_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if r.rows_affected() != 1 {
            return Err("KNOWLEDGE_REQUEST_CONFLICT: request missing or not completable".into());
        }
    }
    if let Some(candidate_id) = c.candidate_id.as_deref() {
        let r=sqlx::query("UPDATE knowledge.research_candidates SET status='acquired' WHERE id=$1 AND research_request_id IS NOT DISTINCT FROM $2 AND canonical_url=$3 AND status IN ('discovered','selected','acquired')")
   .bind(candidate_id).bind(&c.research_request_id).bind(&c.source.canonical_url)
   .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if r.rows_affected() != 1 {
            return Err("KNOWLEDGE_CANDIDATE_CONFLICT: candidate identity mismatch".into());
        }
    }
    if !duplicate {
        let event_id = uuid::Uuid::new_v4().to_string();
        let payload = serde_json::json!({
            "source_id": source_id,
            "source_version_id": persisted_version,
            "canonical_url": c.source.canonical_url,
            "title": c.source.title,
            "publisher": c.source.publisher,
            "domain": c.source.domain,
            "document_type": c.source.document_type,
            "sha256": c.content_sha256,
            "archive_relative_path": c.archive_relative_path,
            "acquired_at_unix": c.acquired_at_unix
        });
        let idempotency_key = format!("knowledge.source_acquired:{}:{}", source_id, persisted_version);
        pg_enqueue_domain_outbox(
            &mut tx,
            &event_id,
            "knowledge",
            "knowledge_source",
            &source_id,
            "knowledge.source_acquired",
            &payload,
            &idempotency_key,
            c.acquired_at_unix,
        ).await.map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok((source_id, persisted_version, duplicate))
}

/// Return the archive paths currently referenced by committed Knowledge source versions.
pub async fn pg_list_knowledge_archive_paths(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT archive_relative_path
         FROM knowledge.source_versions
         WHERE acquisition_status='complete'
         ORDER BY archive_relative_path"
    )
    .fetch_all(pool)
    .await
}

pub async fn pg_create_knowledge_source_version(
    pool: &PgPool,
    v: &PgKnowledgeSourceVersion,
) -> Result<bool, String> {
    if v.content_sha256.len() != 64
        || !v.content_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(
            v.acquisition_status.as_str(),
            "complete" | "partial" | "failed"
        )
    {
        return Err("Invalid Knowledge source version digest or status".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.source_versions(id,source_id,research_request_id,predecessor_version_id,acquired_at_unix,content_sha256,archive_relative_path,acquisition_status) VALUES($1,$2,$3,$4,$5,lower($6),$7,$8) ON CONFLICT(source_id,content_sha256) DO NOTHING")
 .bind(&v.id).bind(&v.source_id).bind(&v.research_request_id).bind(&v.predecessor_version_id).bind(v.acquired_at_unix).bind(&v.content_sha256).bind(&v.archive_relative_path).bind(&v.acquisition_status).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_create_knowledge_artifact(
    pool: &PgPool,
    a: &PgKnowledgeArtifact,
) -> Result<bool, String> {
    use sha2::Digest;
    if a.content_sha256.len() != 64
        || !a.content_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(
            a.artifact_type.as_str(),
            "extracted_text" | "structured_knowledge"
        )
    {
        return Err("Invalid Knowledge artifact type or digest".into());
    }
    let digest = format!("{:x}", sha2::Sha256::digest(a.content.as_bytes()));
    if !digest.eq_ignore_ascii_case(&a.content_sha256) {
        return Err("Knowledge artifact content SHA-256 does not match supplied digest".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.artifacts(id,source_version_id,artifact_type,format,content,content_sha256,created_at_unix) VALUES($1,$2,$3,$4,$5,lower($6),$7) ON CONFLICT(source_version_id,artifact_type,content_sha256) DO NOTHING")
 .bind(&a.id).bind(&a.source_version_id).bind(&a.artifact_type).bind(&a.format).bind(&a.content).bind(&a.content_sha256).bind(a.created_at_unix).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
#[derive(Debug, Clone)]
pub struct PgNativeRuntimeTelemetry {
    pub id: String,
    pub project_id: String,
    pub runtime_instance_id: String,
    pub model_fingerprint: String,
    pub process_id: i64,
    pub observed_at_unix_ms: i64,
    pub kv_capacity_bytes: Option<i64>,
    pub kv_used_bytes: Option<i64>,
    pub kv_occupied_cells: Option<i64>,
    pub kv_total_cells: Option<i64>,
    pub kv_type_k: Option<String>,
    pub kv_type_v: Option<String>,
    pub moe_cache_capacity_bytes: Option<i64>,
    pub moe_cache_resident_bytes: Option<i64>,
    pub moe_cache_hits: Option<i64>,
    pub moe_cache_misses: Option<i64>,
    pub moe_cache_evictions: Option<i64>,
    pub moe_cpu_fallbacks: Option<i64>,
    pub moe_transfer_bytes: Option<i64>,
    pub moe_transfer_duration_us: Option<i64>,
    pub moe_prefetch_hits: Option<i64>,
    pub moe_prefetch_misses: Option<i64>,
    pub created_at_unix: i64,
}
#[derive(Debug, Clone)]
pub struct PgNativeMoeLayerTelemetry {
    pub layer_index: i64,
    pub expert_count: i64,
    pub resident_expert_count: i64,
    pub invocation_count: i64,
    pub cache_hit_count: i64,
    pub cache_miss_count: i64,
    pub eviction_count: i64,
    pub transfer_bytes: i64,
    pub transfer_duration_us: i64,
    pub cpu_fallback_count: i64,
}
pub async fn pg_record_native_runtime_telemetry(
    pool: &PgPool,
    t: &PgNativeRuntimeTelemetry,
    layers: &[PgNativeMoeLayerTelemetry],
) -> Result<bool, String> {
    if t.project_id.trim().is_empty()
        || t.runtime_instance_id.trim().is_empty()
        || t.model_fingerprint.trim().is_empty()
        || t.process_id <= 0
        || t.observed_at_unix_ms <= 0
        || layers.len() > 256
        || [
            t.kv_capacity_bytes,
            t.kv_used_bytes,
            t.kv_occupied_cells,
            t.kv_total_cells,
            t.moe_cache_capacity_bytes,
            t.moe_cache_resident_bytes,
            t.moe_cache_hits,
            t.moe_cache_misses,
            t.moe_cache_evictions,
            t.moe_cpu_fallbacks,
            t.moe_transfer_bytes,
            t.moe_transfer_duration_us,
            t.moe_prefetch_hits,
            t.moe_prefetch_misses,
        ]
        .iter()
        .flatten()
        .any(|v| *v < 0)
        || t.kv_used_bytes
            .zip(t.kv_capacity_bytes)
            .is_some_and(|(u, c)| u < 0 || c < 0 || u > c)
        || t.kv_occupied_cells
            .zip(t.kv_total_cells)
            .is_some_and(|(u, c)| u < 0 || c < 0 || u > c)
        || t.moe_cache_resident_bytes
            .zip(t.moe_cache_capacity_bytes)
            .is_some_and(|(u, c)| u < 0 || c < 0 || u > c)
        || [
            t.moe_cache_hits,
            t.moe_cache_misses,
            t.moe_cache_evictions,
            t.moe_cpu_fallbacks,
            t.moe_transfer_bytes,
            t.moe_transfer_duration_us,
            t.moe_prefetch_hits,
            t.moe_prefetch_misses,
        ]
        .iter()
        .flatten()
        .any(|v| *v < 0)
    {
        return Err("Invalid native Runtime telemetry values".into());
    }
    let mut seen = std::collections::HashSet::new();
    if layers.iter().any(|l| {
        l.layer_index < 0
            || l.expert_count < 0
            || l.resident_expert_count < 0
            || l.resident_expert_count > l.expert_count
            || [
                l.invocation_count,
                l.cache_hit_count,
                l.cache_miss_count,
                l.eviction_count,
                l.transfer_bytes,
                l.transfer_duration_us,
                l.cpu_fallback_count,
            ]
            .iter()
            .any(|v| *v < 0)
            || !seen.insert(l.layer_index)
    }) {
        return Err("Invalid or duplicate MoE layer telemetry".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let r = sqlx::query(
        r#"INSERT INTO telemetry.native_runtime_telemetry
  (id,project_id,runtime_instance_id,model_fingerprint,process_id,observed_at_unix_ms,
   kv_capacity_bytes,kv_used_bytes,kv_occupied_cells,kv_total_cells,kv_type_k,kv_type_v,
   moe_cache_capacity_bytes,moe_cache_resident_bytes,moe_cache_hits,moe_cache_misses,
   moe_cache_evictions,moe_cpu_fallbacks,moe_transfer_bytes,moe_transfer_duration_us,
   moe_prefetch_hits,moe_prefetch_misses,layer_count,created_at_unix)
  VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24)
  ON CONFLICT(project_id,runtime_instance_id,observed_at_unix_ms) DO NOTHING"#,
    )
    .bind(&t.id)
    .bind(&t.project_id)
    .bind(&t.runtime_instance_id)
    .bind(&t.model_fingerprint)
    .bind(t.process_id)
    .bind(t.observed_at_unix_ms)
    .bind(t.kv_capacity_bytes)
    .bind(t.kv_used_bytes)
    .bind(t.kv_occupied_cells)
    .bind(t.kv_total_cells)
    .bind(&t.kv_type_k)
    .bind(&t.kv_type_v)
    .bind(t.moe_cache_capacity_bytes)
    .bind(t.moe_cache_resident_bytes)
    .bind(t.moe_cache_hits)
    .bind(t.moe_cache_misses)
    .bind(t.moe_cache_evictions)
    .bind(t.moe_cpu_fallbacks)
    .bind(t.moe_transfer_bytes)
    .bind(t.moe_transfer_duration_us)
    .bind(t.moe_prefetch_hits)
    .bind(t.moe_prefetch_misses)
    .bind(layers.len() as i64)
    .bind(t.created_at_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if r.rows_affected() == 0 {
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }
    for l in layers {
        sqlx::query("INSERT INTO telemetry.native_moe_layer_telemetry(telemetry_id,layer_index,expert_count,resident_expert_count,invocation_count,cache_hit_count,cache_miss_count,eviction_count,transfer_bytes,transfer_duration_us,cpu_fallback_count) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
   .bind(&t.id).bind(l.layer_index).bind(l.expert_count).bind(l.resident_expert_count)
   .bind(l.invocation_count).bind(l.cache_hit_count).bind(l.cache_miss_count).bind(l.eviction_count)
   .bind(l.transfer_bytes).bind(l.transfer_duration_us).bind(l.cpu_fallback_count)
   .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}

/// Import historical native Runtime telemetry from the Agent SQLite database.
/// The source must be quiesced for the duration of this operator-only operation.
pub async fn import_native_runtime_telemetry_from_sqlite(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<(u64, u64), String> {
    use sqlx::Row;
    let mut source = sqlite.begin().await.map_err(|e| e.to_string())?;
    let mut target = postgres.begin().await.map_err(|e| e.to_string())?;
    let mut samples = 0_u64;
    let mut layers = 0_u64;
    let mut offset = 0_i64;
    loop {
        let rows = sqlx::query(
            "SELECT id,project_id,runtime_instance_id,model_fingerprint,process_id,observed_at_unix_ms,
             kv_capacity_bytes,kv_used_bytes,kv_occupied_cells,kv_total_cells,kv_type_k,kv_type_v,
             moe_cache_capacity_bytes,moe_cache_resident_bytes,moe_cache_hits,moe_cache_misses,
             moe_cache_evictions,moe_cpu_fallbacks,moe_transfer_bytes,moe_transfer_duration_us,
             moe_prefetch_hits,moe_prefetch_misses,layer_count,created_at_unix
             FROM native_runtime_telemetry ORDER BY id LIMIT 500 OFFSET ?"
        ).bind(offset).fetch_all(&mut *source).await.map_err(|e| format!("SQLite native telemetry page: {e}"))?;
        if rows.is_empty() { break; }
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let project: String = row.try_get("project_id").map_err(|e| e.to_string())?;
            let runtime: String = row.try_get("runtime_instance_id").map_err(|e| e.to_string())?;
            let fingerprint: String = row.try_get("model_fingerprint").map_err(|e| e.to_string())?;
            let process: i64 = row.try_get("process_id").map_err(|e| e.to_string())?;
            let observed: i64 = row.try_get("observed_at_unix_ms").map_err(|e| e.to_string())?;
            let kv_capacity: Option<i64> = row.try_get("kv_capacity_bytes").map_err(|e| e.to_string())?;
            let kv_used: Option<i64> = row.try_get("kv_used_bytes").map_err(|e| e.to_string())?;
            let kv_occupied: Option<i64> = row.try_get("kv_occupied_cells").map_err(|e| e.to_string())?;
            let kv_total: Option<i64> = row.try_get("kv_total_cells").map_err(|e| e.to_string())?;
            let kv_k: Option<String> = row.try_get("kv_type_k").map_err(|e| e.to_string())?;
            let kv_v: Option<String> = row.try_get("kv_type_v").map_err(|e| e.to_string())?;
            let moe_capacity: Option<i64> = row.try_get("moe_cache_capacity_bytes").map_err(|e| e.to_string())?;
            let moe_resident: Option<i64> = row.try_get("moe_cache_resident_bytes").map_err(|e| e.to_string())?;
            let moe_hits: Option<i64> = row.try_get("moe_cache_hits").map_err(|e| e.to_string())?;
            let moe_misses: Option<i64> = row.try_get("moe_cache_misses").map_err(|e| e.to_string())?;
            let moe_evictions: Option<i64> = row.try_get("moe_cache_evictions").map_err(|e| e.to_string())?;
            let cpu_fallbacks: Option<i64> = row.try_get("moe_cpu_fallbacks").map_err(|e| e.to_string())?;
            let transfer_bytes: Option<i64> = row.try_get("moe_transfer_bytes").map_err(|e| e.to_string())?;
            let transfer_us: Option<i64> = row.try_get("moe_transfer_duration_us").map_err(|e| e.to_string())?;
            let prefetch_hits: Option<i64> = row.try_get("moe_prefetch_hits").map_err(|e| e.to_string())?;
            let prefetch_misses: Option<i64> = row.try_get("moe_prefetch_misses").map_err(|e| e.to_string())?;
            let layer_count: i64 = row.try_get("layer_count").map_err(|e| e.to_string())?;
            let created: i64 = row.try_get("created_at_unix").map_err(|e| e.to_string())?;
            let inserted = sqlx::query(
                "INSERT INTO telemetry.native_runtime_telemetry
                 (id,project_id,runtime_instance_id,model_fingerprint,process_id,observed_at_unix_ms,
                  kv_capacity_bytes,kv_used_bytes,kv_occupied_cells,kv_total_cells,kv_type_k,kv_type_v,
                  moe_cache_capacity_bytes,moe_cache_resident_bytes,moe_cache_hits,moe_cache_misses,
                  moe_cache_evictions,moe_cpu_fallbacks,moe_transfer_bytes,moe_transfer_duration_us,
                  moe_prefetch_hits,moe_prefetch_misses,layer_count,created_at_unix)
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24)
                 ON CONFLICT(id) DO UPDATE SET
                  project_id=EXCLUDED.project_id,runtime_instance_id=EXCLUDED.runtime_instance_id,
                  model_fingerprint=EXCLUDED.model_fingerprint,process_id=EXCLUDED.process_id,
                  observed_at_unix_ms=EXCLUDED.observed_at_unix_ms,kv_capacity_bytes=EXCLUDED.kv_capacity_bytes,
                  kv_used_bytes=EXCLUDED.kv_used_bytes,kv_occupied_cells=EXCLUDED.kv_occupied_cells,
                  kv_total_cells=EXCLUDED.kv_total_cells,kv_type_k=EXCLUDED.kv_type_k,kv_type_v=EXCLUDED.kv_type_v,
                  moe_cache_capacity_bytes=EXCLUDED.moe_cache_capacity_bytes,
                  moe_cache_resident_bytes=EXCLUDED.moe_cache_resident_bytes,moe_cache_hits=EXCLUDED.moe_cache_hits,
                  moe_cache_misses=EXCLUDED.moe_cache_misses,moe_cache_evictions=EXCLUDED.moe_cache_evictions,
                  moe_cpu_fallbacks=EXCLUDED.moe_cpu_fallbacks,moe_transfer_bytes=EXCLUDED.moe_transfer_bytes,
                  moe_transfer_duration_us=EXCLUDED.moe_transfer_duration_us,moe_prefetch_hits=EXCLUDED.moe_prefetch_hits,
                  moe_prefetch_misses=EXCLUDED.moe_prefetch_misses,layer_count=EXCLUDED.layer_count,
                  created_at_unix=EXCLUDED.created_at_unix
                 WHERE telemetry.native_runtime_telemetry.project_id=EXCLUDED.project_id
                   AND telemetry.native_runtime_telemetry.runtime_instance_id=EXCLUDED.runtime_instance_id
                   AND telemetry.native_runtime_telemetry.observed_at_unix_ms=EXCLUDED.observed_at_unix_ms"
            ).bind(&id).bind(&project).bind(&runtime).bind(&fingerprint).bind(process).bind(observed)
             .bind(kv_capacity).bind(kv_used).bind(kv_occupied).bind(kv_total).bind(kv_k).bind(kv_v)
             .bind(moe_capacity).bind(moe_resident).bind(moe_hits).bind(moe_misses).bind(moe_evictions)
             .bind(cpu_fallbacks).bind(transfer_bytes).bind(transfer_us).bind(prefetch_hits).bind(prefetch_misses)
             .bind(layer_count).bind(created).execute(&mut *target).await.map_err(|e| e.to_string())?;
            if inserted.rows_affected() == 0 {
                return Err(format!("TELEMETRY_IMPORT_IDENTITY_CONFLICT: id={id}"));
            }
            let layer_rows = sqlx::query(
                "SELECT layer_index,expert_count,resident_expert_count,invocation_count,cache_hit_count,
                 cache_miss_count,eviction_count,transfer_bytes,transfer_duration_us,cpu_fallback_count
                 FROM native_moe_layer_telemetry WHERE telemetry_id=? ORDER BY layer_index"
            ).bind(&id).fetch_all(&mut *source).await.map_err(|e| e.to_string())?;
            if layer_rows.len() as i64 != layer_count {
                return Err(format!("TELEMETRY_IMPORT_LAYER_COUNT_MISMATCH: id={id} declared={layer_count} actual={}", layer_rows.len()));
            }
            sqlx::query("DELETE FROM telemetry.native_moe_layer_telemetry WHERE telemetry_id=$1")
                .bind(&id).execute(&mut *target).await.map_err(|e| e.to_string())?;
            for layer in layer_rows {
                sqlx::query(
                    "INSERT INTO telemetry.native_moe_layer_telemetry
                     (telemetry_id,layer_index,expert_count,resident_expert_count,invocation_count,
                      cache_hit_count,cache_miss_count,eviction_count,transfer_bytes,transfer_duration_us,cpu_fallback_count)
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)"
                ).bind(&id)
                 .bind(layer.try_get::<i64,_>("layer_index").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("expert_count").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("resident_expert_count").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("invocation_count").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("cache_hit_count").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("cache_miss_count").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("eviction_count").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("transfer_bytes").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("transfer_duration_us").map_err(|e| e.to_string())?)
                 .bind(layer.try_get::<i64,_>("cpu_fallback_count").map_err(|e| e.to_string())?)
                 .execute(&mut *target).await.map_err(|e| e.to_string())?;
                layers += 1;
            }
            samples += 1;
        }
        offset += 500;
    }
    target.commit().await.map_err(|e| e.to_string())?;
    source.commit().await.map_err(|e| e.to_string())?;
    Ok((samples, layers))
}


/// Verify every native Runtime telemetry sample and layer payload after import.
pub async fn verify_native_runtime_telemetry_parity(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<Vec<String>, String> {
    use sqlx::Row;
    use std::collections::HashMap;
    let mut report = Vec::new();
    for (table, source_sql, target_sql) in [
        ("native_runtime_telemetry",
         "SELECT id,json_object('project_id',project_id,'runtime_instance_id',runtime_instance_id,'model_fingerprint',model_fingerprint,'process_id',process_id,'observed_at_unix_ms',observed_at_unix_ms,'kv_capacity_bytes',kv_capacity_bytes,'kv_used_bytes',kv_used_bytes,'kv_occupied_cells',kv_occupied_cells,'kv_total_cells',kv_total_cells,'kv_type_k',kv_type_k,'kv_type_v',kv_type_v,'moe_cache_capacity_bytes',moe_cache_capacity_bytes,'moe_cache_resident_bytes',moe_cache_resident_bytes,'moe_cache_hits',moe_cache_hits,'moe_cache_misses',moe_cache_misses,'moe_cache_evictions',moe_cache_evictions,'moe_cpu_fallbacks',moe_cpu_fallbacks,'moe_transfer_bytes',moe_transfer_bytes,'moe_transfer_duration_us',moe_transfer_duration_us,'moe_prefetch_hits',moe_prefetch_hits,'moe_prefetch_misses',moe_prefetch_misses,'layer_count',layer_count,'created_at_unix',created_at_unix) AS payload FROM native_runtime_telemetry ORDER BY id LIMIT 500 OFFSET ?",
         "SELECT id,jsonb_build_object('project_id',project_id,'runtime_instance_id',runtime_instance_id,'model_fingerprint',model_fingerprint,'process_id',process_id,'observed_at_unix_ms',observed_at_unix_ms,'kv_capacity_bytes',kv_capacity_bytes,'kv_used_bytes',kv_used_bytes,'kv_occupied_cells',kv_occupied_cells,'kv_total_cells',kv_total_cells,'kv_type_k',kv_type_k,'kv_type_v',kv_type_v,'moe_cache_capacity_bytes',moe_cache_capacity_bytes,'moe_cache_resident_bytes',moe_cache_resident_bytes,'moe_cache_hits',moe_cache_hits,'moe_cache_misses',moe_cache_misses,'moe_cache_evictions',moe_cache_evictions,'moe_cpu_fallbacks',moe_cpu_fallbacks,'moe_transfer_bytes',moe_transfer_bytes,'moe_transfer_duration_us',moe_transfer_duration_us,'moe_prefetch_hits',moe_prefetch_hits,'moe_prefetch_misses',moe_prefetch_misses,'layer_count',layer_count,'created_at_unix',created_at_unix) AS payload FROM telemetry.native_runtime_telemetry WHERE id = ANY($1)"),
        ("native_moe_layer_telemetry",
         "SELECT telemetry_id || ':' || layer_index AS id,json_object('expert_count',expert_count,'resident_expert_count',resident_expert_count,'invocation_count',invocation_count,'cache_hit_count',cache_hit_count,'cache_miss_count',cache_miss_count,'eviction_count',eviction_count,'transfer_bytes',transfer_bytes,'transfer_duration_us',transfer_duration_us,'cpu_fallback_count',cpu_fallback_count) AS payload FROM native_moe_layer_telemetry ORDER BY telemetry_id,layer_index LIMIT 500 OFFSET ?",
         "SELECT telemetry_id || ':' || layer_index::text AS id,jsonb_build_object('expert_count',expert_count,'resident_expert_count',resident_expert_count,'invocation_count',invocation_count,'cache_hit_count',cache_hit_count,'cache_miss_count',cache_miss_count,'eviction_count',eviction_count,'transfer_bytes',transfer_bytes,'transfer_duration_us',transfer_duration_us,'cpu_fallback_count',cpu_fallback_count) AS payload FROM telemetry.native_moe_layer_telemetry WHERE (telemetry_id || ':' || layer_index) = ANY($1)")
    ] {
        let mut offset = 0_i64;
        let mut verified = 0_i64;
        loop {
            let source_rows = sqlx::query(source_sql).bind(offset).fetch_all(sqlite).await
                .map_err(|e| format!("{table} source parity page: {e}"))?;
            if source_rows.is_empty() { break; }
            let mut ids = Vec::with_capacity(source_rows.len());
            let mut expected = HashMap::with_capacity(source_rows.len());
            for row in source_rows {
                let id: String = row.try_get("id").map_err(|e| e.to_string())?;
                let raw: String = row.try_get("payload").map_err(|e| e.to_string())?;
                let value: serde_json::Value = serde_json::from_str(&raw)
                    .map_err(|e| format!("{table} source JSON id={id}: {e}"))?;
                ids.push(id.clone());
                expected.insert(id, value);
            }
            let target_rows = sqlx::query(target_sql).bind(&ids).fetch_all(postgres).await
                .map_err(|e| format!("{table} target parity page: {e}"))?;
            let mut actual = HashMap::with_capacity(target_rows.len());
            for row in target_rows {
                let id: String = row.try_get("id").map_err(|e| e.to_string())?;
                let value: serde_json::Value = row.try_get("payload")
                    .map_err(|e| format!("{table} target JSON id={id}: {e}"))?;
                actual.insert(id, value);
            }
            for (id, value) in expected {
                let found = actual.remove(&id)
                    .ok_or_else(|| format!("POSTGRES_CONTENT_PARITY_FAILED: {table} missing id={id}"))?;
                if found != value {
                    return Err(format!("POSTGRES_CONTENT_PARITY_FAILED: {table} content mismatch id={id}"));
                }
                verified += 1;
            }
            if !actual.is_empty() {
                return Err(format!("POSTGRES_CONTENT_PARITY_FAILED: {table} contains unexpected rows"));
            }
            offset += 500;
        }
        report.push(format!("telemetry.{table}: content_verified={verified}"));
    }
    Ok(report)
}

#[derive(Debug,Clone)]
pub struct PgKnowledgeArtifactTerm {
    pub section_index:i64,
    pub term:String,
    pub term_frequency:i64,
}
#[derive(Debug,Clone)]
pub struct PgKnowledgeArtifactClaim {
    pub id:String,
    pub claim_text:String,
    pub evidence_reference:String,
}
/// Persist an artifact, its term index, and extracted claims as one PostgreSQL unit.
pub async fn pg_commit_knowledge_artifact(
    pool:&PgPool,
    artifact:&PgKnowledgeArtifact,
    terms:&[PgKnowledgeArtifactTerm],
    claims:&[PgKnowledgeArtifactClaim],
)->Result<String,String>{
    use sha2::Digest;
    if artifact.id.trim().is_empty()||artifact.source_version_id.trim().is_empty()
        ||artifact.content_sha256.len()!=64
        ||!artifact.content_sha256.bytes().all(|b|b.is_ascii_hexdigit())
        ||!matches!(artifact.artifact_type.as_str(),"extracted_text"|"structured_knowledge")
        ||terms.iter().any(|t|t.section_index<0||t.term.trim().is_empty()||t.term_frequency<=0)
        ||claims.iter().any(|c|c.id.trim().is_empty()||c.claim_text.trim().is_empty())
    {return Err("Invalid Knowledge artifact commit contract".into());}
    let digest=format!("{:x}",sha2::Sha256::digest(artifact.content.as_bytes()));
    if !digest.eq_ignore_ascii_case(&artifact.content_sha256){return Err("Knowledge artifact SHA-256 mismatch".into());}
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let inserted=sqlx::query(
      "INSERT INTO knowledge.artifacts(id,source_version_id,artifact_type,format,content,content_sha256,created_at_unix)
       VALUES($1,$2,$3,$4,$5,lower($6),$7) ON CONFLICT(source_version_id,artifact_type,content_sha256) DO NOTHING"
    ).bind(&artifact.id).bind(&artifact.source_version_id).bind(&artifact.artifact_type)
     .bind(&artifact.format).bind(&artifact.content).bind(&artifact.content_sha256).bind(artifact.created_at_unix)
     .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let persisted_id=if inserted.rows_affected()==1{artifact.id.clone()}else{
      sqlx::query_scalar::<_,String>(
       "SELECT id FROM knowledge.artifacts WHERE source_version_id=$1 AND artifact_type=$2 AND content_sha256=lower($3) FOR UPDATE"
      ).bind(&artifact.source_version_id).bind(&artifact.artifact_type).bind(&artifact.content_sha256)
       .fetch_one(&mut *tx).await.map_err(|e|e.to_string())?
    };
    for term in terms{
      sqlx::query("INSERT INTO knowledge.artifact_terms(artifact_id,section_index,term,term_frequency) VALUES($1,$2,$3,$4) ON CONFLICT(artifact_id,section_index,term) DO UPDATE SET term_frequency=GREATEST(knowledge.artifact_terms.term_frequency,EXCLUDED.term_frequency)")
       .bind(&persisted_id).bind(term.section_index).bind(&term.term).bind(term.term_frequency)
       .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    for claim in claims{
      sqlx::query("INSERT INTO knowledge.claims(id,artifact_id,claim_text,evidence_reference,validation_status,validation_notes,created_at_unix) VALUES($1,$2,$3,$4,'unverified','LLM extracted; exact quote matched source section. Independent validation remains required.',$5) ON CONFLICT(id) DO NOTHING")
       .bind(&claim.id).bind(&persisted_id).bind(&claim.claim_text).bind(&claim.evidence_reference).bind(artifact.created_at_unix)
       .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    let event_id=format!("knowledge-artifact:{persisted_id}:committed");
    let payload=serde_json::json!({
        "artifact_id":persisted_id,
        "source_version_id":artifact.source_version_id,
        "artifact_type":artifact.artifact_type,
        "content_sha256":artifact.content_sha256,
        "term_count":terms.len(),
        "claim_count":claims.len(),
        "created_at_unix":artifact.created_at_unix
    });
    pg_enqueue_domain_outbox(
        &mut tx,&event_id,"knowledge","artifact",&persisted_id,
        "knowledge.artifact.committed",&payload,&event_id,artifact.created_at_unix
    ).await.map_err(|e|format!("Knowledge artifact Outbox enqueue failed: {e}"))?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(persisted_id)
}
pub async fn pg_create_knowledge_claim(
    pool: &PgPool,
    id: &str,
    artifact_id: &str,
    claim_text: &str,
    evidence_reference: Option<&str>,
    created_at: i64,
) -> Result<bool, String> {
    if claim_text.trim().is_empty() {
        return Err("Knowledge claim text is empty".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.claims(id,artifact_id,claim_text,evidence_reference,validation_status,created_at_unix) VALUES($1,$2,$3,$4,'unverified',$5) ON CONFLICT(id) DO NOTHING")
 .bind(id).bind(artifact_id).bind(claim_text).bind(evidence_reference).bind(created_at)
 .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_record_knowledge_claim_review(
    pool: &PgPool,
    id: &str,
    claim_id: &str,
    reviewer: &str,
    assessment: &str,
    rationale: &str,
    evidence_quote: Option<&str>,
    created_at: i64,
) -> Result<bool, String> {
    if !["supported", "contradicted", "insufficient", "conflicted"].contains(&assessment)
        || reviewer.trim().is_empty()
        || rationale.trim().is_empty()
    {
        return Err("Invalid Knowledge claim review".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let r=sqlx::query("INSERT INTO knowledge.claim_reviews(id,claim_id,reviewer,assessment,rationale,evidence_quote,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(id) DO NOTHING")
 .bind(id).bind(claim_id).bind(reviewer).bind(assessment).bind(rationale).bind(evidence_quote).bind(created_at)
 .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected() == 0 {
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }
    let status = match assessment {
        "supported" => "verified",
        "contradicted" | "conflicted" => "conflicted",
        _ => "unverified",
    };
    sqlx::query("UPDATE knowledge.claims SET validation_status=$2,validation_notes=$3 WHERE id=$1")
        .bind(claim_id)
        .bind(status)
        .bind(rationale)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}
pub async fn pg_list_knowledge_claim_reviews(
    pool: &PgPool,
    claim_id: &str,
    limit: i64,
) -> Result<Vec<(String, String, String, String, Option<String>, i64)>, sqlx::Error> {
    sqlx::query_as("SELECT id,reviewer,assessment,rationale,evidence_quote,created_at_unix FROM knowledge.claim_reviews WHERE claim_id=$1 ORDER BY created_at_unix DESC,id DESC LIMIT $2")
 .bind(claim_id).bind(limit.clamp(1,1000)).fetch_all(pool).await
}
#[derive(Debug, Clone)]
pub struct PgDomainTableChecksum {
    pub domain: String,
    pub table_name: String,
    pub source_row_count: i64,
    pub target_row_count: i64,
    pub source_digest: String,
    pub target_digest: String,
    pub source_revision: i64,
    pub imported_revision: i64,
}
fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
/// Derive cutover required-table inventories exclusively from reviewed,
/// completed migration mappings whose source fingerprints match the latest
/// SQLite inventory. No table ownership or target mapping is inferred.
pub async fn pg_configure_reviewed_domain_cutover_requirements(
    pool: &PgPool,
    minimum_rollback_seconds: i64,
) -> Result<serde_json::Value, String> {
    if minimum_rollback_seconds < 3600 || minimum_rollback_seconds > 2_592_000 {
        return Err("Reviewed cutover requirements need a rollback window between 1 hour and 30 days".into());
    }
    let blocked = sqlx::query(
        "SELECT review.source_database,review.table_name,review.import_mode,
                run.status,catalog.schema_fingerprint
         FROM runtime.sqlite_table_contract_reviews review
         JOIN runtime.sqlite_source_catalog catalog
           ON catalog.source_database=review.source_database
          AND catalog.table_name=review.table_name
         LEFT JOIN runtime.migration_table_runs run
           ON run.source_database=review.source_database
          AND run.source_table=review.table_name
          AND run.source_fingerprint=catalog.schema_fingerprint
         WHERE review.ownership_status='reviewed'
           AND review.import_mode IN ('copy','rebuild')
           AND (run.migration_key IS NULL OR run.status<>'completed')
         ORDER BY review.source_database,review.table_name
         LIMIT 100"
    ).fetch_all(pool).await.map_err(|e|e.to_string())?;
    if !blocked.is_empty() {
        use sqlx::Row;
        let items: Vec<serde_json::Value> = blocked.into_iter().map(|row| {
            serde_json::json!({
                "source_database":row.try_get::<String,_>("source_database").unwrap_or_default(),
                "source_table":row.try_get::<String,_>("table_name").unwrap_or_default(),
                "import_mode":row.try_get::<String,_>("import_mode").unwrap_or_default(),
                "status":row.try_get::<Option<String>,_>("status").unwrap_or(None),
                "source_fingerprint":row.try_get::<String,_>("schema_fingerprint").unwrap_or_default()
            })
        }).collect();
        return Err(format!("REVIEWED_CUTOVER_MAPPINGS_INCOMPLETE: {}", serde_json::Value::Array(items)));
    }
    let rows = sqlx::query(
        "SELECT r.source_database,r.source_table,r.target_schema,r.target_table,r.status,
                r.source_fingerprint
         FROM runtime.migration_table_runs r
         JOIN runtime.sqlite_table_contract_reviews review
           ON review.source_database=r.source_database AND review.table_name=r.source_table
         JOIN runtime.sqlite_source_catalog catalog
           ON catalog.source_database=r.source_database
          AND catalog.table_name=r.source_table
          AND catalog.schema_fingerprint=r.source_fingerprint
         WHERE r.import_mode IN ('copy','rebuild')
           AND review.ownership_status='reviewed'
         ORDER BY r.target_schema,r.target_table,r.source_database,r.source_table"
    ).fetch_all(pool).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    if rows.is_empty() {
        return Err("REVIEWED_CUTOVER_INVENTORY_EMPTY".into());
    }
    let mut grouped: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    let mut targets = std::collections::BTreeSet::new();
    let mut source_mappings = Vec::with_capacity(rows.len());
    for row in rows {
        let source_database: String = row.try_get("source_database").map_err(|e|e.to_string())?;
        let source_table: String = row.try_get("source_table").map_err(|e|e.to_string())?;
        let schema: String = row.try_get("target_schema").map_err(|e|e.to_string())?;
        let target_table: String = row.try_get("target_table").map_err(|e|e.to_string())?;
        let status: String = row.try_get("status").map_err(|e|e.to_string())?;
        let domain = match schema.as_str() {
            "user_domain" => "user",
            "agent" => "agent",
            "runtime" => "runtime",
            "evidence" => "evidence",
            "knowledge" => "knowledge",
            "telemetry" => "telemetry",
            _ => return Err(format!("REVIEWED_CUTOVER_SCHEMA_UNSUPPORTED: {schema}")),
        };
        if !matches!(source_database.as_str(), "user" | "agent") {
            return Err(format!("REVIEWED_CUTOVER_SOURCE_UNSUPPORTED: {source_database}"));
        }
        if status != "completed" {
            return Err(format!("REVIEWED_CUTOVER_IMPORT_INCOMPLETE: {source_database}.{source_table} -> {schema}.{target_table} status={status}"));
        }
        if source_table.trim().is_empty() || target_table.trim().is_empty() {
            return Err("REVIEWED_CUTOVER_MAPPING_HAS_EMPTY_TABLE_NAME".into());
        }
        if !targets.insert((schema.clone(), target_table.clone())) {
            return Err(format!("REVIEWED_CUTOVER_DUPLICATE_TARGET: {schema}.{target_table}"));
        }
        grouped.entry(domain.to_owned()).or_default().insert(target_table.clone());
        source_mappings.push(serde_json::json!({
            "source_database":source_database,"source_table":source_table,
            "target_schema":schema,"target_table":target_table,"domain":domain
        }));
    }
    // Lock each existing domain state row before checking it. Freeze/cutover
    // updates use the same row, so the state cannot transition between this
    // validation and the atomic requirements write.
    let mut tx = pool.begin().await.map_err(|e| format!("Cutover requirement transaction start failed: {e}"))?;
    for (domain, tables) in &grouped {
        if tables.is_empty() || tables.len() > 512 {
            return Err(format!("REVIEWED_CUTOVER_TABLE_COUNT_INVALID: {domain}"));
        }
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM runtime.domain_migration_state WHERE domain=$1 FOR UPDATE"
        ).bind(domain).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
        if matches!(status.as_deref(), Some("frozen" | "cutover")) {
            return Err(format!("CUTOVER_REQUIREMENTS_IMMUTABLE_AFTER_FREEZE: {domain}"));
        }
    }
    let mut configured = Vec::with_capacity(grouped.len());
    for (domain, tables) in grouped {
        let required: Vec<String> = tables.into_iter().collect();
        let value = serde_json::Value::Array(
            required.iter().cloned().map(serde_json::Value::String).collect()
        );
        sqlx::query(
            "INSERT INTO runtime.domain_cutover_requirements
                (domain,required_tables,minimum_rollback_seconds)
             VALUES($1,$2,$3)
             ON CONFLICT(domain) DO UPDATE SET
                required_tables=EXCLUDED.required_tables,
                minimum_rollback_seconds=EXCLUDED.minimum_rollback_seconds,
                updated_at=now()"
        ).bind(&domain).bind(value).bind(minimum_rollback_seconds)
         .execute(&mut *tx).await
         .map_err(|e| format!("Cutover requirement update failed for {domain}: {e}"))?;
        configured.push(serde_json::json!({
            "domain":domain,"required_table_count":required.len(),
            "required_tables":required,"minimum_rollback_seconds":minimum_rollback_seconds
        }));
    }
    tx.commit().await.map_err(|e| format!("Cutover requirement transaction commit failed: {e}"))?;
    Ok(serde_json::json!({
        "configured_domain_count":configured.len(),
        "domains":configured,
        "reviewed_mappings":source_mappings,
        "note":"Inventories include only current-fingerprint reviewed mappings with completed imports; this does not approve freeze or cutover."
    }))
}

pub async fn pg_set_domain_cutover_requirements(
    pool: &PgPool,
    domain: &str,
    required_tables: &[String],
    minimum_rollback_seconds: i64,
) -> Result<(), String> {
    if !matches!(
        domain,
        "user" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) || required_tables.len() > 512
        || required_tables
            .iter()
            .any(|t| t.trim().is_empty() || t.len() > 256)
        || required_tables.iter().collect::<std::collections::BTreeSet<_>>().len() != required_tables.len()
        || minimum_rollback_seconds < 0
        || minimum_rollback_seconds > 2_592_000
    {
        return Err("Invalid domain cutover requirements".into());
    }
    let value = serde_json::Value::Array(
        required_tables
            .iter()
            .cloned()
            .map(serde_json::Value::String)
            .collect(),
    );
    sqlx::query("INSERT INTO runtime.domain_cutover_requirements(domain,required_tables,minimum_rollback_seconds) VALUES($1,$2,$3) ON CONFLICT(domain) DO UPDATE SET required_tables=EXCLUDED.required_tables,minimum_rollback_seconds=EXCLUDED.minimum_rollback_seconds,updated_at=now()")
  .bind(domain).bind(value).bind(minimum_rollback_seconds).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(())
}

/// Build table-level domain checksums from the immutable per-batch data
/// digests recorded only after source/target readback equality was verified.
/// This does not trust row counts alone: every committed batch digest is
/// included in order, together with its batch number and row count.
/// Recompute a live PostgreSQL table content digest from the current rows.
/// Rows are ordered by an explicit primary-key column list and encoded as
/// length-prefixed canonical JSONB text, so this is independent of import-ledger
/// claims and detects post-import target drift.
pub async fn pg_live_table_content_checksum(
    pool: &PgPool,
    schema: &str,
    table: &str,
    primary_key_columns: &[String],
) -> Result<(i64, String), String> {
    const ALLOWED_SCHEMAS: [&str; 6] =
        ["user_domain", "agent", "runtime", "evidence", "knowledge", "telemetry"];
    if !ALLOWED_SCHEMAS.contains(&schema)
        || table.trim().is_empty()
        || table.len() > 256
        || primary_key_columns.is_empty()
        || primary_key_columns.len() > 16
        || primary_key_columns.iter().any(|column| column.trim().is_empty() || column.len() > 256)
    {
        return Err("Invalid live table checksum identity".into());
    }
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns
         WHERE table_schema=$1 AND table_name=$2"
    ).bind(schema).bind(table).fetch_all(pool).await.map_err(|e|e.to_string())?;
    for key in primary_key_columns {
        if !columns.iter().any(|column| column == key) {
            return Err(format!("CHECKSUM_PRIMARY_KEY_COLUMN_MISSING: {schema}.{table}.{key}"));
        }
    }
    let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "SELECT to_jsonb(row_value)::text FROM "
    );
    query.push_identifier(schema).push(".").push_identifier(table)
        .push(" AS row_value ORDER BY ");
    for (index, key) in primary_key_columns.iter().enumerate() {
        if index > 0 { query.push(","); }
        query.push("row_value.").push_identifier(key);
    }
    let mut stream = query.build_query_scalar::<String>().fetch(pool);
    use futures_util::TryStreamExt;
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"CRAI-POSTGRES-LIVE-TABLE-CHECKSUM-V1");
    hasher.update(schema.as_bytes());
    hasher.update([0]);
    hasher.update(table.as_bytes());
    hasher.update([0]);
    for key in primary_key_columns {
        hasher.update(key.as_bytes());
        hasher.update([0]);
    }
    let mut row_count = 0_i64;
    while let Some(row_json) = stream.try_next().await.map_err(|e|e.to_string())? {
        let value: serde_json::Value = serde_json::from_str(&row_json)
            .map_err(|e| format!("CHECKSUM_JSON_PARSE_FAILED: {e}"))?;
        let canonical = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        hasher.update((canonical.len() as u64).to_be_bytes());
        hasher.update(canonical);
        row_count = row_count.checked_add(1)
            .ok_or_else(|| "CHECKSUM_ROW_COUNT_OVERFLOW".to_owned())?;
    }
    Ok((row_count, hex::encode(hasher.finalize())))
}

pub async fn pg_generate_domain_table_checksums(
    pool: &PgPool,
    domain: &str,
) -> Result<Vec<PgDomainTableChecksum>, String> {
    if !matches!(
        domain,
        "user" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) {
        return Err("Invalid checksum domain".into());
    }
    let schemas: &[&str] = match domain {
        "user" => &["user_domain"],
        "agent" => &["agent"],
        "runtime" => &["runtime"],
        "evidence" => &["evidence"],
        "knowledge" => &["knowledge"],
        "telemetry" => &["telemetry"],
        _ => unreachable!(),
    };
    let rows = sqlx::query(
        "SELECT r.migration_key,r.target_schema,r.target_table,r.status,r.rows_read,r.rows_written,
          r.source_fingerprint,l.batch_number,l.rows_read AS batch_rows,
          l.source_checksum_sha256,l.target_checksum_sha256,l.status AS batch_status
   FROM runtime.migration_table_runs r
   LEFT JOIN runtime.migration_batch_ledger l ON l.migration_key=r.migration_key
   WHERE r.target_schema=ANY($1) AND r.import_mode IN ('copy','rebuild')
   ORDER BY r.target_schema,r.target_table,l.batch_number",
    )
    .bind(schemas)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    use sha2::Digest;
    use sqlx::Row;
    let mut grouped: std::collections::BTreeMap<(String, String), Vec<sqlx::postgres::PgRow>> =
        std::collections::BTreeMap::new();
    for row in rows {
        let key = (
            row.try_get::<String, _>("target_schema")
                .map_err(|e| e.to_string())?,
            row.try_get::<String, _>("target_table")
                .map_err(|e| e.to_string())?,
        );
        grouped.entry(key).or_default().push(row);
    }
    let mut results = Vec::new();
    for ((schema, table), items) in grouped {
        let first = &items[0];
        let run_status: String = first.try_get("status").map_err(|e| e.to_string())?;
        if run_status != "completed" {
            return Err(format!(
                "DOMAIN_CHECKSUM_INCOMPLETE: {schema}.{table} import status is {run_status}"
            ));
        }
        let source_rows: i64 = first.try_get("rows_read").map_err(|e| e.to_string())?;
        let target_rows: i64 = first.try_get("rows_written").map_err(|e| e.to_string())?;
        let fingerprint: String = first
            .try_get("source_fingerprint")
            .map_err(|e| e.to_string())?;
        let mut hasher = sha2::Sha256::new();
        hasher.update(b"CRAI-DOMAIN-TABLE-BATCH-CHECKSUM-V1");
        hasher.update(schema.as_bytes());
        hasher.update([0]);
        hasher.update(table.as_bytes());
        hasher.update([0]);
        hasher.update(fingerprint.as_bytes());
        let mut batch_count = 0_i64;
        let mut batch_rows = 0_i64;
        for row in &items {
            let number: Option<i64> = row.try_get("batch_number").map_err(|e| e.to_string())?;
            let Some(number) = number else {
                continue;
            };
            let status: String = row.try_get("batch_status").map_err(|e| e.to_string())?;
            let source: Option<String> = row
                .try_get("source_checksum_sha256")
                .map_err(|e| e.to_string())?;
            let target: Option<String> = row
                .try_get("target_checksum_sha256")
                .map_err(|e| e.to_string())?;
            let count: i64 = row.try_get("batch_rows").map_err(|e| e.to_string())?;
            if status != "committed" && status != "validated" {
                return Err(format!(
                    "DOMAIN_CHECKSUM_INCOMPLETE: {schema}.{table} batch {number} status {status}"
                ));
            }
            let (Some(source), Some(target)) = (source, target) else {
                return Err(format!(
                    "DOMAIN_CHECKSUM_MISSING: {schema}.{table} batch {number} has no digest"
                ));
            };
            if source != target || !valid_sha256(&source) {
                return Err(format!(
                    "DOMAIN_CHECKSUM_MISMATCH: {schema}.{table} batch {number}"
                ));
            }
            hasher.update(number.to_be_bytes());
            hasher.update(count.to_be_bytes());
            hasher.update(source.as_bytes());
            batch_count += 1;
            batch_rows += count;
        }
        if batch_count == 0 || batch_rows != source_rows || source_rows != target_rows {
            return Err(format!("DOMAIN_CHECKSUM_INCOMPLETE: {schema}.{table} batches={batch_count} batch_rows={batch_rows} source_rows={source_rows} target_rows={target_rows}"));
        }
        let digest = hex::encode(hasher.finalize());
        let table_domain = domain.to_owned();
        let checksum = PgDomainTableChecksum {
            domain: table_domain,
            table_name: format!("{schema}.{table}"),
            source_row_count: source_rows,
            target_row_count: target_rows,
            source_digest: digest.clone(),
            target_digest: digest,
            source_revision: source_rows,
            imported_revision: target_rows,
        };
        pg_record_domain_table_checksum(pool, &checksum).await?;
        results.push(checksum);
    }
    if results.is_empty() {
        return Err(format!(
            "DOMAIN_CHECKSUM_EMPTY: no completed imported tables for {domain}"
        ));
    }
    Ok(results)
}

/// Compute both live sides using the same canonical row encoding, persist
/// the comparison, and return whether counts and digests are identical.
pub async fn pg_compare_and_record_live_table_checksum(
    sqlite_pool: &sqlx::SqlitePool,
    postgres_pool: &PgPool,
    domain: &str,
    target_schema: &str,
    table: &str,
    primary_key_columns: &[String],
    source_revision: i64,
) -> Result<PgDomainTableChecksum, String> {
    if !matches!(domain,"user"|"agent"|"runtime"|"evidence"|"knowledge"|"telemetry")
        || source_revision < 0 {
        return Err("Invalid live parity comparison identity".into());
    }
    let source_columns:Vec<String>=sqlx::query_scalar(
        "SELECT name FROM pragma_table_info(?) ORDER BY name"
    ).bind(table).fetch_all(sqlite_pool).await.map_err(|e|e.to_string())?;
    let target_columns:Vec<String>=sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns
         WHERE table_schema=$1 AND table_name=$2 ORDER BY column_name"
    ).bind(target_schema).bind(table).fetch_all(postgres_pool).await.map_err(|e|e.to_string())?;
    if source_columns.is_empty() || source_columns!=target_columns {
        return Err(format!("CHECKSUM_COLUMN_PARITY_FAILED: {target_schema}.{table} source={source_columns:?} target={target_columns:?}"));
    }
    let source_types:Vec<(String,String)>=sqlx::query_as(
        "SELECT name,upper(type) FROM pragma_table_info(?) ORDER BY cid"
    ).bind(table).fetch_all(sqlite_pool).await.map_err(|e|e.to_string())?;
    let target_types:Vec<(String,String)>=sqlx::query_as(
        "SELECT column_name,udt_name FROM information_schema.columns
         WHERE table_schema=$1 AND table_name=$2 ORDER BY ordinal_position"
    ).bind(target_schema).bind(table).fetch_all(postgres_pool).await.map_err(|e|e.to_string())?;
    if source_types.len()!=target_types.len() {
        return Err(format!("CHECKSUM_TYPE_PARITY_FAILED: {target_schema}.{table} column count differs"));
    }
    for ((source_name,declared),(target_name,udt)) in source_types.iter().zip(target_types.iter()) {
        if source_name!=target_name {
            return Err(format!("CHECKSUM_TYPE_PARITY_FAILED: {target_schema}.{table} column order differs"));
        }
        let source=declared.trim();
        let compatible=if source.contains("INT") {
            matches!(udt.as_str(),"int2"|"int4"|"int8")
        } else if source.contains("CHAR") || source.contains("CLOB") || source.contains("TEXT") || source.is_empty() {
            matches!(udt.as_str(),"text"|"varchar"|"bpchar")
        } else if source.contains("REAL") || source.contains("FLOA") || source.contains("DOUB") {
            udt=="float8"
        } else if source.contains("BLOB") {
            udt=="bytea"
        } else if source.contains("BOOL") {
            udt=="bool"
        } else {
            false
        };
        if !compatible {
            return Err(format!("CHECKSUM_TYPE_NORMALIZATION_UNSUPPORTED: {target_schema}.{table}.{source_name} SQLite={declared:?} PostgreSQL={udt:?}"));
        }
    }
    let source_primary_key:Vec<String>=sqlx::query_scalar(
        "SELECT name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk"
    ).bind(table).fetch_all(sqlite_pool).await.map_err(|e|e.to_string())?;
    let target_primary_key:Vec<String>=sqlx::query_scalar(
        "SELECT kcu.column_name
         FROM information_schema.table_constraints tc
         JOIN information_schema.key_column_usage kcu
           ON kcu.constraint_catalog=tc.constraint_catalog
          AND kcu.constraint_schema=tc.constraint_schema
          AND kcu.constraint_name=tc.constraint_name
          AND kcu.table_schema=tc.table_schema AND kcu.table_name=tc.table_name
         WHERE tc.constraint_type='PRIMARY KEY' AND tc.table_schema=$1 AND tc.table_name=$2
         ORDER BY kcu.ordinal_position"
    ).bind(target_schema).bind(table).fetch_all(postgres_pool).await.map_err(|e|e.to_string())?;
    if source_primary_key.is_empty() || source_primary_key!=target_primary_key {
        return Err(format!("CHECKSUM_PRIMARY_KEY_PARITY_FAILED: {target_schema}.{table} source={source_primary_key:?} target={target_primary_key:?}"));
    }
    let (source_row_count,source_digest)=crate::database::sqlite_live_table_content_checksum(
        sqlite_pool,target_schema,table,primary_key_columns
    ).await?;
    let (target_row_count,target_digest)=pg_live_table_content_checksum(
        postgres_pool,target_schema,table,primary_key_columns
    ).await?;
    let result=PgDomainTableChecksum{
        domain:domain.to_owned(),table_name:table.to_owned(),
        source_row_count,target_row_count,source_digest,target_digest,
        source_revision,imported_revision:source_revision,
    };
    let recorded=pg_record_domain_table_checksum(postgres_pool,&result).await?;
    if !recorded {
        return Err(format!("CHECKSUM_REVISION_NOT_ADVANCED: {domain}.{table} revision={source_revision}"));
    }
    Ok(result)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PgLiveParityTable {
    pub table_name: String,
    pub primary_key_columns: Vec<String>,
}

/// Compare an explicit, reviewed inventory of tables for one domain. The
/// inventory is supplied by the caller because SQLite split-file placement and
/// approved import mappings are deployment-specific. A domain is verified only
/// when every requested table was compared successfully at the same revision.
/// Run parity from the cutover gate's reviewed required-table inventory.
/// Primary-key order is discovered from SQLite metadata, never guessed from
/// table names. Every configured table must exist in both stores and have a PK.
/// Compare a reviewed SQLite -> PostgreSQL table mapping. Source and target
/// table names may differ, but columns and primary-key identity must currently
/// remain identical; unsupported rebuild transformations fail closed.
pub async fn pg_compare_and_record_mapped_live_table_checksum(
    sqlite_pool: &sqlx::SqlitePool,
    postgres_pool: &PgPool,
    domain: &str,
    target_schema: &str,
    source_table: &str,
    target_table: &str,
    source_revision: i64,
) -> Result<PgDomainTableChecksum, String> {
    let expected_domain = match target_schema {
        "user_domain" => "user",
        "agent" => "agent",
        "runtime" => "runtime",
        "evidence" => "evidence",
        "knowledge" => "knowledge",
        "telemetry" => "telemetry",
        _ => return Err(format!("MAPPED_CHECKSUM_SCHEMA_NOT_ALLOWED: {target_schema}")),
    };
    if domain != expected_domain || source_revision < 0
        || source_table.trim().is_empty() || source_table.len() > 256
        || target_table.trim().is_empty() || target_table.len() > 256 {
        return Err("Invalid mapped live parity comparison identity".into());
    }
    let source_columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_info(?) ORDER BY name"
    ).bind(source_table).fetch_all(sqlite_pool).await.map_err(|e|e.to_string())?;
    let target_columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns
         WHERE table_schema=$1 AND table_name=$2 ORDER BY column_name"
    ).bind(target_schema).bind(target_table).fetch_all(postgres_pool).await.map_err(|e|e.to_string())?;
    if source_columns.is_empty() || source_columns != target_columns {
        return Err(format!("MAPPED_CHECKSUM_COLUMN_PARITY_FAILED: {source_table} -> {target_schema}.{target_table} source={source_columns:?} target={target_columns:?}"));
    }
    let source_types: Vec<(String,String)> = sqlx::query_as(
        "SELECT name,upper(type) FROM pragma_table_info(?) ORDER BY name"
    ).bind(source_table).fetch_all(sqlite_pool).await.map_err(|e|e.to_string())?;
    let target_types: Vec<(String,String)> = sqlx::query_as(
        "SELECT column_name,udt_name FROM information_schema.columns
         WHERE table_schema=$1 AND table_name=$2 ORDER BY column_name"
    ).bind(target_schema).bind(target_table).fetch_all(postgres_pool).await.map_err(|e|e.to_string())?;
    if source_types.len() != target_types.len() {
        return Err(format!("MAPPED_CHECKSUM_TYPE_PARITY_FAILED: {source_table} -> {target_schema}.{target_table} column count differs"));
    }
    for ((source_name, declared), (target_name, udt)) in source_types.iter().zip(target_types.iter()) {
        if source_name != target_name {
            return Err(format!("MAPPED_CHECKSUM_COLUMN_ORDER_FAILED: {source_table} -> {target_schema}.{target_table}"));
        }
        let source = declared.trim();
        let compatible = if source.contains("INT") {
            matches!(udt.as_str(), "int2" | "int4" | "int8")
        } else if source.contains("CHAR") || source.contains("CLOB") || source.contains("TEXT") || source.is_empty() {
            matches!(udt.as_str(), "text" | "varchar" | "bpchar")
        } else if source.contains("REAL") || source.contains("FLOA") || source.contains("DOUB") {
            udt == "float8"
        } else if source.contains("BLOB") {
            udt == "bytea"
        } else if source.contains("BOOL") {
            udt == "bool"
        } else {
            false
        };
        if !compatible {
            return Err(format!("MAPPED_CHECKSUM_TYPE_NORMALIZATION_UNSUPPORTED: {source_table}.{source_name} SQLite={declared:?} PostgreSQL={udt:?}"));
        }
    }
    let primary_key_columns: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk"
    ).bind(source_table).fetch_all(sqlite_pool).await.map_err(|e|e.to_string())?;
    let target_primary_key: Vec<String> = sqlx::query_scalar(
        "SELECT kcu.column_name
         FROM information_schema.table_constraints tc
         JOIN information_schema.key_column_usage kcu
           ON kcu.constraint_catalog=tc.constraint_catalog
          AND kcu.constraint_schema=tc.constraint_schema
          AND kcu.constraint_name=tc.constraint_name
          AND kcu.table_schema=tc.table_schema AND kcu.table_name=tc.table_name
         WHERE tc.constraint_type='PRIMARY KEY' AND tc.table_schema=$1 AND tc.table_name=$2
         ORDER BY kcu.ordinal_position"
    ).bind(target_schema).bind(target_table).fetch_all(postgres_pool).await.map_err(|e|e.to_string())?;
    if primary_key_columns.is_empty() || primary_key_columns != target_primary_key {
        return Err(format!("MAPPED_CHECKSUM_PRIMARY_KEY_PARITY_FAILED: {source_table} -> {target_schema}.{target_table} source={primary_key_columns:?} target={target_primary_key:?}"));
    }
    let (source_row_count, source_digest) =
        crate::database::sqlite_live_mapped_table_content_checksum(
            sqlite_pool, target_schema, source_table, target_table, &primary_key_columns
        ).await?;
    let (target_row_count, target_digest) =
        pg_live_table_content_checksum(postgres_pool, target_schema, target_table, &primary_key_columns).await?;
    let result = PgDomainTableChecksum {
        domain: domain.to_owned(),
        table_name: target_table.to_owned(),
        source_row_count,
        target_row_count,
        source_digest,
        target_digest,
        source_revision,
        imported_revision: source_revision,
    };
    if !pg_record_domain_table_checksum(postgres_pool, &result).await? {
        return Err(format!("CHECKSUM_REVISION_NOT_ADVANCED: {domain}.{target_table} revision={source_revision}"));
    }
    Ok(result)
}

/// Compare all completed reviewed mappings for one SQLite source database.
/// Every selected migration run must be complete; partial/failed runs are
/// rejected rather than silently omitted from the parity inventory.
pub async fn pg_compare_reviewed_mapped_domain(
    sqlite_pool: &sqlx::SqlitePool,
    postgres_pool: &PgPool,
    source_database: &str,
    source_instance: &str,
    source_revision: i64,
) -> Result<serde_json::Value, String> {
    if !matches!(source_database, "user" | "agent")
        || source_instance.trim().is_empty() || source_revision < 0 {
        return Err("Invalid reviewed mapped domain parity request".into());
    }
    // Keep this API fail-closed even when called outside the startup operator
    // mode: comparing only the mappings that happen to exist must never hide
    // unreviewed source tables, missing target DDL, or stale/incomplete imports.
    let coverage = inspect_reviewed_sqlite_import_coverage(postgres_pool, source_database)
        .await.map_err(|error| format!(
            "REVIEWED_MAPPING_COVERAGE_INSPECTION_FAILED: {source_database}: {error}"
        ))?;
    let blocked_count = coverage["blocked_count"].as_u64().unwrap_or(u64::MAX);
    let ready_tables = coverage["ready"].as_array()
        .ok_or_else(|| format!("REVIEWED_MAPPING_COVERAGE_INVALID: {source_database}"))?;
    let incomplete_tables: Vec<String> = ready_tables.iter()
        .filter(|item| item["status"].as_str() != Some("completed"))
        .map(|item| item["table"].as_str().unwrap_or("<unknown>").to_owned())
        .collect();
    if blocked_count != 0 || !incomplete_tables.is_empty() {
        return Err(format!(
            "REVIEWED_MAPPING_COVERAGE_INCOMPLETE: source={source_database}, blocked_count={blocked_count}, non_completed_tables={incomplete_tables:?}"
        ));
    }
    let rows = sqlx::query(
        "SELECT r.target_schema,r.source_table,r.target_table,r.status
         FROM runtime.migration_table_runs r
         JOIN runtime.sqlite_table_contract_reviews review
           ON review.source_database=r.source_database AND review.table_name=r.source_table
         JOIN runtime.sqlite_source_catalog catalog
           ON catalog.source_database=r.source_database
          AND catalog.table_name=r.source_table
          AND catalog.schema_fingerprint=r.source_fingerprint
         WHERE r.source_database=$1 AND r.import_mode IN ('copy','rebuild')
           AND review.ownership_status='reviewed'
         ORDER BY r.target_schema,r.target_table"
    ).bind(source_database).fetch_all(postgres_pool).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    if rows.is_empty() {
        return Err(format!("REVIEWED_MAPPING_INVENTORY_EMPTY: {source_database}"));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut results = Vec::with_capacity(rows.len());
    let mut all_match = true;
    for row in rows {
        let schema: String = row.try_get("target_schema").map_err(|e|e.to_string())?;
        let source: String = row.try_get("source_table").map_err(|e|e.to_string())?;
        let target: String = row.try_get("target_table").map_err(|e|e.to_string())?;
        let status: String = row.try_get("status").map_err(|e|e.to_string())?;
        if status != "completed" {
            return Err(format!("REVIEWED_MAPPING_IMPORT_INCOMPLETE: {source_database}.{source} -> {schema}.{target} status={status}"));
        }
        let domain = match schema.as_str() {
            "user_domain" => "user",
            "agent" => "agent",
            "runtime" => "runtime",
            "evidence" => "evidence",
            "knowledge" => "knowledge",
            "telemetry" => "telemetry",
            _ => return Err(format!("REVIEWED_MAPPING_SCHEMA_UNSUPPORTED: {schema}")),
        };
        if !seen.insert((domain.to_owned(), target.clone())) {
            return Err(format!("DUPLICATE_REVIEWED_TARGET_MAPPING: {schema}.{target}"));
        }
        let comparison = pg_compare_and_record_mapped_live_table_checksum(
            sqlite_pool, postgres_pool, domain, &schema, &source, &target, source_revision
        ).await?;
        let matched = comparison.source_row_count == comparison.target_row_count
            && comparison.source_digest.eq_ignore_ascii_case(&comparison.target_digest);
        all_match &= matched;
        results.push(serde_json::json!({
            "domain": domain, "source_table": source, "target_schema": schema,
            "target_table": target, "source_rows": comparison.source_row_count,
            "target_rows": comparison.target_row_count, "source_sha256": comparison.source_digest,
            "target_sha256": comparison.target_digest, "matched": matched
        }));
    }
    Ok(serde_json::json!({
        "source_database": source_database, "source_instance": source_instance,
        "source_revision": source_revision, "mappings_compared": results.len(),
        "all_mappings_match": all_match, "mappings": results
    }))
}

pub async fn pg_compare_configured_live_domain(
    sqlite_pool:&sqlx::SqlitePool,
    postgres_pool:&PgPool,
    domain:&str,
    source_instance:&str,
    source_revision:i64,
)->Result<serde_json::Value,String>{
    if !matches!(domain,"user"|"agent"|"runtime"|"evidence"|"knowledge"|"telemetry")
        || source_instance.trim().is_empty() || source_revision<0 {
        return Err("Invalid configured live domain parity request".into());
    }
    let schema=match domain{
        "user"=>"user_domain","agent"=>"agent","runtime"=>"runtime",
        "evidence"=>"evidence","knowledge"=>"knowledge","telemetry"=>"telemetry",
        _=>unreachable!()
    };
    let required:Option<serde_json::Value>=sqlx::query_scalar(
        "SELECT required_tables FROM runtime.domain_cutover_requirements WHERE domain=$1"
    ).bind(domain).fetch_optional(postgres_pool).await.map_err(|e|e.to_string())?;
    let required=required.and_then(|v|v.as_array().cloned())
        .ok_or_else(||format!("DOMAIN_TABLE_INVENTORY_NOT_CONFIGURED: {domain}"))?;
    if required.is_empty() || required.len()>512 {
        return Err(format!("DOMAIN_TABLE_INVENTORY_EMPTY_OR_INVALID: {domain}"));
    }
    let mut tables=Vec::with_capacity(required.len());
    let mut seen=std::collections::BTreeSet::new();
    for value in required {
        let table=value.as_str().ok_or_else(||"Invalid required table entry".to_owned())?.to_owned();
        if !seen.insert(table.clone()) {return Err(format!("DUPLICATE_REQUIRED_TABLE: {table}"));}
        let keys:Vec<(i64,String)>=sqlx::query_as(
            "SELECT pk,name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk"
        ).bind(&table).fetch_all(sqlite_pool).await.map_err(|e|e.to_string())?;
        if keys.is_empty(){
            return Err(format!("PARITY_SOURCE_TABLE_OR_PRIMARY_KEY_MISSING: {table}"));
        }
        let primary_key_columns=keys.into_iter().map(|(_,name)|name).collect();
        tables.push(PgLiveParityTable{table_name:table,primary_key_columns});
    }
    pg_compare_live_domain_tables(
        sqlite_pool,postgres_pool,domain,schema,source_instance,source_revision,&tables
    ).await
}

pub async fn pg_compare_live_domain_tables(
    sqlite_pool: &sqlx::SqlitePool,
    postgres_pool: &PgPool,
    domain: &str,
    target_schema: &str,
    source_instance: &str,
    source_revision: i64,
    tables: &[PgLiveParityTable],
) -> Result<serde_json::Value, String> {
    if !matches!(domain,"user"|"agent"|"runtime"|"evidence"|"knowledge"|"telemetry")
        || source_instance.trim().is_empty()
        || source_revision < 0
        || tables.is_empty()
        || tables.len() > 512 {
        return Err("Invalid live domain parity request".into());
    }
    let expected_schema=match domain{
        "user"=>"user_domain","agent"=>"agent","runtime"=>"runtime",
        "evidence"=>"evidence","knowledge"=>"knowledge","telemetry"=>"telemetry",
        _=>unreachable!()
    };
    if target_schema!=expected_schema {
        return Err(format!("DOMAIN_SCHEMA_MISMATCH: {domain} expects {expected_schema}"));
    }
    let mut seen=std::collections::BTreeSet::new();
    let mut results=Vec::with_capacity(tables.len());
    let mut all_match=true;
    for table in tables {
        if !seen.insert(table.table_name.clone()) {
            return Err(format!("DUPLICATE_PARITY_TABLE: {}",table.table_name));
        }
        let comparison=pg_compare_and_record_live_table_checksum(
            sqlite_pool,postgres_pool,domain,target_schema,&table.table_name,
            &table.primary_key_columns,source_revision
        ).await?;
        let matched=comparison.source_row_count==comparison.target_row_count
            && comparison.source_digest.eq_ignore_ascii_case(&comparison.target_digest);
        all_match &= matched;
        results.push(serde_json::json!({
            "table":comparison.table_name,
            "source_rows":comparison.source_row_count,
            "target_rows":comparison.target_row_count,
            "source_sha256":comparison.source_digest,
            "target_sha256":comparison.target_digest,
            "matched":matched
        }));
    }
    let verified=if all_match{
        pg_verify_domain_content_parity(postgres_pool,domain,source_instance,source_revision).await?
    }else{false};
    Ok(serde_json::json!({
        "domain":domain,"schema":target_schema,"source_instance":source_instance,
        "source_revision":source_revision,"tables_compared":results.len(),
        "all_tables_match":all_match,"domain_parity_verified":verified,"tables":results
    }))
}

pub async fn pg_record_domain_table_checksum(
    pool: &PgPool,
    c: &PgDomainTableChecksum,
) -> Result<bool, String> {
    if !matches!(
        c.domain.as_str(),
        "user" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) || c.table_name.trim().is_empty()
        || c.table_name.len() > 256
        || c.source_row_count < 0
        || c.target_row_count < 0
        || c.source_revision < 0
        || c.imported_revision < 0
        || c.imported_revision > c.source_revision
        || !valid_sha256(&c.source_digest)
        || !valid_sha256(&c.target_digest)
    {
        return Err("Invalid domain/table checksum contract".into());
    }
    // Serialize checksum updates with Freeze/Cutover by locking the domain
    // state row first. Same-revision replacement is rejected: a revision is an
    // immutable snapshot identity, not a mutable label for changing content.
    let mut tx = pool.begin().await.map_err(|e| format!("Domain checksum transaction start failed: {e}"))?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM runtime.domain_migration_state WHERE domain=$1 FOR UPDATE"
    ).bind(&c.domain).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    if matches!(status.as_deref(), Some("frozen" | "cutover")) {
        return Err(format!("DOMAIN_CHECKSUM_WRITE_BLOCKED_AFTER_FREEZE: {}", c.domain));
    }
    let r=sqlx::query(
  r#"INSERT INTO runtime.domain_table_checksums
   (domain,table_name,source_row_count,target_row_count,source_digest,target_digest,source_revision,imported_revision)
   VALUES($1,$2,$3,$4,lower($5),lower($6),$7,$8)
   ON CONFLICT(domain,table_name) DO UPDATE SET
    source_row_count=EXCLUDED.source_row_count,target_row_count=EXCLUDED.target_row_count,
    source_digest=EXCLUDED.source_digest,target_digest=EXCLUDED.target_digest,
    source_revision=EXCLUDED.source_revision,imported_revision=EXCLUDED.imported_revision,verified_at=now()
   WHERE runtime.domain_table_checksums.source_revision<EXCLUDED.source_revision"#
 ).bind(&c.domain).bind(&c.table_name).bind(c.source_row_count).bind(c.target_row_count)
  .bind(&c.source_digest).bind(&c.target_digest).bind(c.source_revision).bind(c.imported_revision)
  .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|format!("Domain checksum transaction commit failed: {e}"))?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_verify_domain_content_parity(
    pool: &PgPool,
    domain: &str,
    source_instance: &str,
    source_revision: i64,
) -> Result<bool, String> {
    if !matches!(
        domain,
        "user" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) || source_instance.trim().is_empty()
        || source_revision < 0
    {
        return Err("Invalid domain parity identity".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let checks=sqlx::query(
  "SELECT COUNT(*)::bigint AS total,COUNT(*) FILTER(WHERE source_row_count=target_row_count AND source_digest=target_digest AND source_revision=$2 AND imported_revision=$2)::bigint AS matching FROM runtime.domain_table_checksums WHERE domain=$1"
 ).bind(domain).bind(source_revision).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let total: i64 = checks.try_get("total").map_err(|e| e.to_string())?;
    let matching: i64 = checks.try_get("matching").map_err(|e| e.to_string())?;
    let required: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT required_tables FROM runtime.domain_cutover_requirements WHERE domain=$1",
    )
    .bind(domain)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let required_name_list = required
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("CUTOVER_REQUIREMENTS_MISSING: domain={domain}"))?
        .iter()
        .map(|value| value.as_str().map(str::to_owned)
            .ok_or_else(|| format!("CUTOVER_REQUIREMENTS_INVALID: domain={domain}")))
        .collect::<Result<Vec<_>, _>>()?;
    let required_names: std::collections::BTreeSet<String> =
        required_name_list.iter().cloned().collect();
    if required_names.is_empty()
        || required_names.len() != required_name_list.len()
        || required_names.iter().any(|name| name.trim().is_empty())
    {
        return Err(format!("CUTOVER_REQUIREMENTS_EMPTY_DUPLICATE_OR_INVALID: domain={domain}"));
    }
    let required_count = required_names.len() as i64;
    let present_required:i64=sqlx::query_scalar(
  "SELECT COUNT(*)::bigint FROM runtime.domain_table_checksums c WHERE c.domain=$1 AND c.source_revision=$2 AND c.imported_revision=$2 AND c.source_row_count=c.target_row_count AND c.source_digest=c.target_digest AND c.table_name IN (SELECT jsonb_array_elements_text(required_tables) FROM runtime.domain_cutover_requirements WHERE domain=$1)"
 ).bind(domain).bind(source_revision).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    // Exact set equality is required: no missing required table and no extra
    // checksum table can silently widen or narrow the configured cutover scope.
    let ok = total == required_count && matching == total && present_required == required_count;
    sqlx::query(
  r#"INSERT INTO runtime.domain_migration_state(domain,source_instance,source_revision,imported_revision,source_row_count,target_row_count,source_digest,target_digest,parity_verified_at,status,updated_at)
   SELECT $1,$2,$3,$3,COALESCE(SUM(source_row_count),0),COALESCE(SUM(target_row_count),0),
    CASE WHEN $4 THEN string_agg(table_name||':'||source_digest,',' ORDER BY table_name) ELSE NULL END,
    CASE WHEN $4 THEN string_agg(table_name||':'||target_digest,',' ORDER BY table_name) ELSE NULL END,
    CASE WHEN $4 THEN now() ELSE NULL END,CASE WHEN $4 THEN 'parity_verified' ELSE 'parity_failed' END,now()
   FROM runtime.domain_table_checksums WHERE domain=$1 AND source_revision=$3 AND imported_revision=$3
   ON CONFLICT(domain) DO UPDATE SET source_instance=EXCLUDED.source_instance,source_revision=EXCLUDED.source_revision,
    imported_revision=EXCLUDED.imported_revision,source_row_count=EXCLUDED.source_row_count,target_row_count=EXCLUDED.target_row_count,
    source_digest=EXCLUDED.source_digest,target_digest=EXCLUDED.target_digest,parity_verified_at=EXCLUDED.parity_verified_at,
    status=EXCLUDED.status,updated_at=now()
   WHERE runtime.domain_migration_state.status NOT IN ('frozen','cutover')"#
 ).bind(domain).bind(source_instance).bind(source_revision).bind(ok).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(ok)
}

/// Return an operator-facing parity report, including missing required tables.
pub async fn pg_domain_parity_report(
    pool: &PgPool,
    domain: &str,
    source_revision: i64,
) -> Result<serde_json::Value, String> {
    if !matches!(domain,"user"|"agent"|"runtime"|"evidence"|"knowledge"|"telemetry")
        || source_revision < 0 {
        return Err("Invalid domain parity report identity".into());
    }
    let required: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT required_tables FROM runtime.domain_cutover_requirements WHERE domain=$1"
    ).bind(domain).fetch_optional(pool).await.map_err(|e|e.to_string())?;
    let required_names: Vec<String> = required.as_ref()
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("CUTOVER_REQUIREMENTS_MISSING: domain={domain}"))?
        .iter()
        .map(|value| value.as_str().map(str::to_owned)
            .ok_or_else(|| format!("CUTOVER_REQUIREMENTS_INVALID: domain={domain}")))
        .collect::<Result<Vec<_>, _>>()?;
    let required_set: std::collections::BTreeSet<String> = required_names.iter().cloned().collect();
    if required_set.is_empty()
        || required_set.len() != required_names.len()
        || required_set.iter().any(|name| name.trim().is_empty())
    {
        return Err(format!("CUTOVER_REQUIREMENTS_EMPTY_DUPLICATE_OR_INVALID: domain={domain}"));
    }
    let rows=sqlx::query(
        "SELECT table_name,source_row_count,target_row_count,source_digest,target_digest,
                source_revision,imported_revision
         FROM runtime.domain_table_checksums WHERE domain=$1 ORDER BY table_name"
    ).bind(domain).fetch_all(pool).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let mut tables=Vec::with_capacity(rows.len());
    let mut present=std::collections::BTreeSet::new();
    let mut matched=0_i64;
    for row in rows {
        let name:String=row.try_get("table_name").map_err(|e|e.to_string())?;
        let source_count:i64=row.try_get("source_row_count").map_err(|e|e.to_string())?;
        let target_count:i64=row.try_get("target_row_count").map_err(|e|e.to_string())?;
        let source_digest:String=row.try_get("source_digest").map_err(|e|e.to_string())?;
        let target_digest:String=row.try_get("target_digest").map_err(|e|e.to_string())?;
        let source_rev:i64=row.try_get("source_revision").map_err(|e|e.to_string())?;
        let imported_rev:i64=row.try_get("imported_revision").map_err(|e|e.to_string())?;
        let ok=source_count==target_count && source_digest==target_digest
            && source_rev==source_revision && imported_rev==source_revision;
        if ok { matched+=1; }
        present.insert(name.clone());
        tables.push(serde_json::json!({
            "table":name,"source_rows":source_count,"target_rows":target_count,
            "source_digest":source_digest,"target_digest":target_digest,
            "source_revision":source_rev,"imported_revision":imported_rev,"matched":ok
        }));
    }
    let missing:Vec<String>=required_set.iter().filter(|name|!present.contains(*name)).cloned().collect();
    let unexpected:Vec<String>=present.iter().filter(|name|!required_set.contains(*name)).cloned().collect();
    let total=tables.len() as i64;
    let required_count=required_set.len() as i64;
    let verified=total==required_count && matched==total
        && missing.is_empty() && unexpected.is_empty();
    Ok(serde_json::json!({
        "domain":domain,"source_revision":source_revision,
        "table_count":total,"matching_table_count":matched,
        "required_table_count":required_count,"missing_required_tables":missing,
        "unexpected_checksum_tables":unexpected,
        "verified":verified,"tables":tables
    }))
}

pub async fn pg_freeze_domain_writes(
    pool: &PgPool,
    domain: &str,
    actor: &str,
    reason: &str,
) -> Result<bool, String> {
    if actor.trim().is_empty() || reason.trim().is_empty() {
        return Err("Cutover freeze requires actor and reason".into());
    }
    if !matches!(domain,"user"|"agent"|"runtime"|"evidence"|"knowledge"|"telemetry") {
        return Err(format!("Unsupported cutover domain: {domain}"));
    }
    pg_assert_domain_outbox_quiescent(pool, domain).await?;
    let unguarded:i64=sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM runtime.domain_write_guard_coverage()
         WHERE schema_name=CASE $1
             WHEN 'user' THEN 'user_domain'
             ELSE $1
         END AND (NOT row_guard OR NOT truncate_guard)"
    ).bind(domain).fetch_one(pool).await.map_err(|e|e.to_string())?;
    if unguarded>0 {
        return Err(format!("Cannot freeze {domain}: {unguarded} tables lack row/TRUNCATE write guards"));
    }

    let mut tx = pool.begin().await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let state = sqlx::query(
        "SELECT status,source_revision,source_digest,target_digest
         FROM runtime.domain_migration_state WHERE domain=$1 FOR UPDATE"
    ).bind(domain).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let Some(state) = state else {
        return Err(format!("CUTOVER_DOMAIN_STATE_MISSING: {domain}"));
    };
    let status: String = state.try_get("status").map_err(|e|e.to_string())?;
    let source_revision: i64 = state.try_get("source_revision").map_err(|e|e.to_string())?;
    let state_source_digest: Option<String> = state.try_get("source_digest").map_err(|e|e.to_string())?;
    let state_target_digest: Option<String> = state.try_get("target_digest").map_err(|e|e.to_string())?;
    if status != "parity_verified" || source_revision <= 0 {
        return Err(format!("CUTOVER_PARITY_STATE_INVALID: domain={domain} status={status} revision={source_revision}"));
    }

    let required: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT required_tables FROM runtime.domain_cutover_requirements WHERE domain=$1"
    ).bind(domain).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let required_names: Vec<String> = required.as_ref()
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("CUTOVER_REQUIREMENTS_MISSING: domain={domain}"))?
        .iter()
        .map(|value| value.as_str().map(str::to_owned)
            .ok_or_else(|| format!("CUTOVER_REQUIREMENTS_INVALID: domain={domain}")))
        .collect::<Result<Vec<_>,_>>()?;
    let required_set: std::collections::BTreeSet<String> = required_names.iter().cloned().collect();
    if required_set.is_empty() || required_set.len()!=required_names.len()
        || required_set.iter().any(|name|name.trim().is_empty()) {
        return Err(format!("CUTOVER_REQUIREMENTS_EMPTY_DUPLICATE_OR_INVALID: domain={domain}"));
    }
    let required_json = serde_json::Value::Array(
        required_set.iter().cloned().map(serde_json::Value::String).collect()
    );
    let counts = sqlx::query(
        "SELECT COUNT(*)::BIGINT AS total,
                COUNT(*) FILTER (WHERE source_revision=$2 AND imported_revision=$2
                    AND source_row_count=target_row_count AND source_digest=target_digest
                    AND table_name IN (SELECT jsonb_array_elements_text($3::jsonb)))::BIGINT AS matched
         FROM runtime.domain_table_checksums WHERE domain=$1"
    ).bind(domain).bind(source_revision).bind(&required_json)
     .fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let total: i64 = counts.try_get("total").map_err(|e|e.to_string())?;
    let matched: i64 = counts.try_get("matched").map_err(|e|e.to_string())?;
    if total != required_set.len() as i64 || matched != total {
        return Err(format!("CUTOVER_LIVE_PARITY_FAILED: domain={domain} required={} checksum_rows={total} matching_rows={matched} revision={source_revision}", required_set.len()));
    }
    let aggregates = sqlx::query(
        "SELECT string_agg(table_name||':'||source_digest,',' ORDER BY table_name) AS source_digest,
                string_agg(table_name||':'||target_digest,',' ORDER BY table_name) AS target_digest
         FROM runtime.domain_table_checksums WHERE domain=$1 AND source_revision=$2
           AND imported_revision=$2 AND source_row_count=target_row_count
           AND source_digest=target_digest"
    ).bind(domain).bind(source_revision).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let current_source_digest: Option<String> = aggregates.try_get("source_digest").map_err(|e|e.to_string())?;
    let current_target_digest: Option<String> = aggregates.try_get("target_digest").map_err(|e|e.to_string())?;
    if current_source_digest.is_none() || current_source_digest != state_source_digest
        || current_target_digest != state_target_digest {
        return Err(format!("CUTOVER_AGGREGATE_DIGEST_STALE: domain={domain}; rerun full parity verification"));
    }

    let r=sqlx::query(
        "UPDATE runtime.domain_migration_state
         SET status='frozen',writes_frozen_at=now(),updated_at=now()
         WHERE domain=$1 AND status='parity_verified' AND source_revision=$2
           AND source_digest=$3 AND target_digest=$4"
    ).bind(domain).bind(source_revision).bind(&current_source_digest)
     .bind(&current_target_digest).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected()==1 {
        sqlx::query(
            "INSERT INTO runtime.domain_cutover_audit(domain,action,actor,reason,source_digest,target_digest)
             SELECT domain,'freeze',$2,$3,source_digest,target_digest
             FROM runtime.domain_migration_state WHERE domain=$1"
        ).bind(domain).bind(actor).bind(reason).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected()==1)
}

pub async fn pg_rollback_domain_cutover(
    pool: &PgPool,
    domain: &str,
    actor: &str,
    reason: &str,
) -> Result<bool, String> {
    if actor.trim().is_empty() || reason.trim().is_empty() {
        return Err("Rollback requires actor and reason".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let r=sqlx::query("UPDATE runtime.domain_migration_state SET status='rollback',updated_at=now() WHERE domain=$1 AND status='cutover' AND rollback_window_until>now()")
  .bind(domain).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected() == 1 {
        sqlx::query("INSERT INTO runtime.domain_cutover_audit(domain,action,actor,reason,source_digest,target_digest) SELECT domain,'rollback',$2,$3,source_digest,target_digest FROM runtime.domain_migration_state WHERE domain=$1")
   .bind(domain).bind(actor).bind(reason).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_approve_domain_cutover(
    pool: &PgPool,
    domain: &str,
    actor: &str,
    reason: &str,
    rollback_seconds: i64,
) -> Result<bool, String> {
    if actor.trim().is_empty() || reason.trim().is_empty()
        || rollback_seconds < 3600 || rollback_seconds > 2_592_000 {
        return Err("Cutover approval requires actor, reason and a 1-hour to 30-day rollback window".into());
    }
    if !matches!(domain,"user"|"agent"|"runtime"|"evidence"|"knowledge"|"telemetry") {
        return Err(format!("Unsupported cutover domain: {domain}"));
    }
    pg_assert_domain_outbox_quiescent(pool, domain).await?;
    let mut tx = pool.begin().await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let state = sqlx::query(
        "SELECT status,source_revision,source_digest,target_digest
         FROM runtime.domain_migration_state WHERE domain=$1 FOR UPDATE"
    ).bind(domain).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let Some(state) = state else {
        return Err(format!("CUTOVER_DOMAIN_STATE_MISSING: {domain}"));
    };
    let status: String = state.try_get("status").map_err(|e|e.to_string())?;
    let source_revision: i64 = state.try_get("source_revision").map_err(|e|e.to_string())?;
    let source_digest: Option<String> = state.try_get("source_digest").map_err(|e|e.to_string())?;
    let target_digest: Option<String> = state.try_get("target_digest").map_err(|e|e.to_string())?;
    if status != "frozen" || source_revision <= 0 || source_digest.is_none()
        || source_digest != target_digest {
        return Err(format!("CUTOVER_FROZEN_PARITY_STATE_INVALID: domain={domain} status={status} revision={source_revision}"));
    }
    let requirements = sqlx::query(
        "SELECT required_tables,minimum_rollback_seconds
         FROM runtime.domain_cutover_requirements WHERE domain=$1"
    ).bind(domain).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let Some(requirements) = requirements else {
        return Err(format!("CUTOVER_REQUIREMENTS_MISSING: domain={domain}"));
    };
    let required: serde_json::Value = requirements.try_get("required_tables").map_err(|e|e.to_string())?;
    let minimum_rollback_seconds: i64 = requirements.try_get("minimum_rollback_seconds").map_err(|e|e.to_string())?;
    if rollback_seconds < minimum_rollback_seconds {
        return Err(format!("CUTOVER_ROLLBACK_WINDOW_TOO_SHORT: domain={domain} requested={rollback_seconds} required={minimum_rollback_seconds}"));
    }
    let required_names: Vec<String> = required.as_array()
        .ok_or_else(|| format!("CUTOVER_REQUIREMENTS_INVALID: domain={domain}"))?
        .iter().map(|value| value.as_str().map(str::to_owned)
            .ok_or_else(|| format!("CUTOVER_REQUIREMENTS_INVALID: domain={domain}")))
        .collect::<Result<Vec<_>,_>>()?;
    let required_set: std::collections::BTreeSet<String> = required_names.iter().cloned().collect();
    if required_set.is_empty() || required_set.len()!=required_names.len()
        || required_set.iter().any(|name|name.trim().is_empty()) {
        return Err(format!("CUTOVER_REQUIREMENTS_EMPTY_DUPLICATE_OR_INVALID: domain={domain}"));
    }
    let required_json = serde_json::Value::Array(
        required_set.iter().cloned().map(serde_json::Value::String).collect()
    );
    let counts = sqlx::query(
        "SELECT COUNT(*)::BIGINT AS total,
                COUNT(*) FILTER (WHERE source_revision=$2 AND imported_revision=$2
                    AND source_row_count=target_row_count AND source_digest=target_digest
                    AND table_name IN (SELECT jsonb_array_elements_text($3::jsonb)))::BIGINT AS matched
         FROM runtime.domain_table_checksums WHERE domain=$1"
    ).bind(domain).bind(source_revision).bind(&required_json)
     .fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let total: i64 = counts.try_get("total").map_err(|e|e.to_string())?;
    let matched: i64 = counts.try_get("matched").map_err(|e|e.to_string())?;
    if total != required_set.len() as i64 || matched != total {
        return Err(format!("CUTOVER_APPROVAL_PARITY_FAILED: domain={domain} required={} checksum_rows={total} matching_rows={matched}",required_set.len()));
    }
    let aggregates = sqlx::query(
        "SELECT string_agg(table_name||':'||source_digest,',' ORDER BY table_name) AS source_digest,
                string_agg(table_name||':'||target_digest,',' ORDER BY table_name) AS target_digest
         FROM runtime.domain_table_checksums WHERE domain=$1 AND source_revision=$2
           AND imported_revision=$2 AND source_row_count=target_row_count
           AND source_digest=target_digest"
    ).bind(domain).bind(source_revision).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let current_source_digest: Option<String> = aggregates.try_get("source_digest").map_err(|e|e.to_string())?;
    let current_target_digest: Option<String> = aggregates.try_get("target_digest").map_err(|e|e.to_string())?;
    if current_source_digest != source_digest || current_target_digest != target_digest {
        return Err(format!("CUTOVER_APPROVAL_AGGREGATE_DIGEST_STALE: domain={domain}"));
    }
    let r=sqlx::query(
        "UPDATE runtime.domain_migration_state
         SET status='cutover',cutover_approved_at=now(),
             rollback_window_until=now()+($2::bigint*interval '1 second'),updated_at=now()
         WHERE domain=$1 AND status='frozen' AND writes_frozen_at IS NOT NULL
           AND source_revision=$3 AND source_digest=$4 AND target_digest=$5"
    ).bind(domain).bind(rollback_seconds).bind(source_revision)
     .bind(&source_digest).bind(&target_digest).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected()==1 {
        sqlx::query(
            "INSERT INTO runtime.domain_cutover_audit(domain,action,actor,reason,source_digest,target_digest)
             SELECT domain,'cutover',$2,$3,source_digest,target_digest
             FROM runtime.domain_migration_state WHERE domain=$1"
        ).bind(domain).bind(actor).bind(reason).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected()==1)
}

/// Durable Agent execution identity and lifecycle state.
#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentRun {
    pub id: String,
    pub parent_execution_id: Option<String>,
    pub project_id: String,
    pub conversation_id: Option<String>,
    pub status: String,
    pub request_text: String,
    pub request_payload_json: serde_json::Value,
    pub initial_answer: String,
    pub tool_feedback_text: String,
    pub final_answer: String,
    pub actions_json: serde_json::Value,
    pub result_json: serde_json::Value,
    pub error_text: Option<String>,
    pub started_at_unix: i64,
    pub updated_at_unix: i64,
    pub finished_at_unix: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentRoleState {
    pub run_id: String,
    pub project_id: String,
    pub role: String,
    pub stage: String,
    pub cycle: i64,
    pub status: String,
    pub output_json: serde_json::Value,
    pub started_at_unix: i64,
    pub updated_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentExecutionState {
    pub run_id: String,
    pub project_id: String,
    pub plan_json: serde_json::Value,
    pub current_stage: String,
    pub current_round: i64,
    pub current_action_index: i64,
    pub stage_budget_seconds: i64,
    pub stage_started_at_unix: i64,
    pub deadline_at_unix: i64,
    pub updated_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentCheckpoint {
    pub id: String,
    pub run_id: String,
    pub project_id: String,
    pub action_round: i64,
    pub action_index: i64,
    pub action_type: String,
    pub action_json: serde_json::Value,
    pub result_json: serde_json::Value,
    pub created_at_unix: i64,
}

/// Create a run once. A duplicate ID is an error, never an implicit overwrite.
pub async fn pg_create_agent_run(pool: &PgPool, run: &PgAgentRun) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO agent.agent_runs
           (id,parent_execution_id,project_id,conversation_id,status,request_text,
            request_payload_json,initial_answer,tool_feedback_text,final_answer,
            actions_json,result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)"#,
    )
    .bind(&run.id)
    .bind(&run.parent_execution_id)
    .bind(&run.project_id)
    .bind(&run.conversation_id)
    .bind(&run.status)
    .bind(&run.request_text)
    .bind(&run.request_payload_json)
    .bind(&run.initial_answer)
    .bind(&run.tool_feedback_text)
    .bind(&run.final_answer)
    .bind(&run.actions_json)
    .bind(&run.result_json)
    .bind(&run.error_text)
    .bind(run.started_at_unix)
    .bind(run.updated_at_unix)
    .bind(run.finished_at_unix)
    .execute(pool)
    .await?;
    Ok(())
}

/// Fenced binding for creating an Agent run from a claimed DAG dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgAgentRunDispatchBinding {
    pub dispatch_id: String,
    pub task_id: String,
    pub lease_owner: String,
    pub lease_epoch: i64,
}

/// Atomically create a run and execution state, consume its claimed dispatch lease,
/// and enqueue the start event. Any stale lease or insert failure rolls back all writes.
pub async fn pg_create_agent_run_with_dispatch(
    pool: &PgPool,
    run: &PgAgentRun,
    state: &PgAgentExecutionState,
    dispatch: &PgAgentRunDispatchBinding,
) -> Result<(), String> {
    if run.id != state.run_id || run.project_id != state.project_id {
        return Err("Agent run and execution-state identities do not match".into());
    }
    if run.status != "running" || state.stage_budget_seconds < 0
        || state.current_round < 0 || state.current_action_index < 0
        || state.deadline_at_unix < state.stage_started_at_unix
        || dispatch.dispatch_id.trim().is_empty()
        || dispatch.task_id.trim().is_empty()
        || dispatch.lease_owner.trim().is_empty()
        || dispatch.lease_epoch < 1
    {
        return Err("Initial Agent run or dispatch lease is invalid".into());
    }

    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    sqlx::query(
        r#"INSERT INTO agent.agent_runs
           (id,parent_execution_id,project_id,conversation_id,status,request_text,
            request_payload_json,initial_answer,tool_feedback_text,final_answer,
            actions_json,result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)"#,
    )
    .bind(&run.id).bind(&run.parent_execution_id).bind(&run.project_id)
    .bind(&run.conversation_id).bind(&run.status).bind(&run.request_text)
    .bind(&run.request_payload_json).bind(&run.initial_answer)
    .bind(&run.tool_feedback_text).bind(&run.final_answer).bind(&run.actions_json)
    .bind(&run.result_json).bind(&run.error_text).bind(run.started_at_unix)
    .bind(run.updated_at_unix).bind(run.finished_at_unix)
    .execute(&mut *tx).await.map_err(|error| error.to_string())?;

    sqlx::query(
        r#"INSERT INTO agent.agent_run_execution_state
           (run_id,project_id,plan_json,current_stage,current_round,current_action_index,
            stage_budget_seconds,stage_started_at_unix,deadline_at_unix,updated_at_unix,revision)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,1)"#,
    )
    .bind(&state.run_id).bind(&state.project_id).bind(&state.plan_json)
    .bind(&state.current_stage).bind(state.current_round).bind(state.current_action_index)
    .bind(state.stage_budget_seconds).bind(state.stage_started_at_unix)
    .bind(state.deadline_at_unix).bind(state.updated_at_unix)
    .execute(&mut *tx).await.map_err(|error| error.to_string())?;

    let linked = sqlx::query(
        r#"UPDATE agent.agent_task_dispatches
           SET status='running',agent_run_id=$4,lease_expires_at_unix=$10,updated_at_unix=$9
           WHERE id=$1 AND project_id=$2 AND task_id=$3
             AND status='claimed' AND agent_run_id IS NULL
             AND COALESCE(parent_execution_id,'')=COALESCE($5,'')
             AND lease_owner=$6 AND lease_epoch=$7 AND lease_expires_at_unix>$8
             AND EXISTS(
                 SELECT 1 FROM agent.project_tasks t
                 WHERE t.id=agent.agent_task_dispatches.task_id
                   AND t.project_id=agent.agent_task_dispatches.project_id
             )"#,
    )
    .bind(&dispatch.dispatch_id)
    .bind(&run.project_id)
    .bind(&dispatch.task_id)
    .bind(&run.id)
    .bind(&run.parent_execution_id)
    .bind(&dispatch.lease_owner)
    .bind(dispatch.lease_epoch)
    .bind(run.started_at_unix)
    .bind(run.updated_at_unix)
    .bind(state.deadline_at_unix.saturating_add(300))
    .execute(&mut *tx).await.map_err(|error| error.to_string())?;
    if linked.rows_affected() != 1 {
        return Err("CONFLICT: Agent dispatch lease expired, reassigned, or does not match the run".into());
    }

    let event_id = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::json!({
        "run_id": run.id,
        "project_id": run.project_id,
        "parent_execution_id": run.parent_execution_id,
        "conversation_id": run.conversation_id,
        "dispatch_id": dispatch.dispatch_id,
        "task_id": dispatch.task_id,
        "lease_owner": dispatch.lease_owner,
        "lease_epoch": dispatch.lease_epoch,
        "status": run.status,
        "started_at_unix": run.started_at_unix
    });
    pg_enqueue_domain_outbox(
        &mut tx, &event_id, "agent", "agent_run", &run.id,
        "agent.run.started", &payload,
        &format!("agent.run.started:{}", run.id),
        run.started_at_unix,
    ).await.map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|error| error.to_string())
}

/// Atomically create an Agent run, its execution state, and its start event.
pub async fn pg_create_agent_run_with_execution_state(
    pool: &PgPool,
    run: &PgAgentRun,
    state: &PgAgentExecutionState,
) -> Result<(), String> {
    if run.id != state.run_id || run.project_id != state.project_id {
        return Err("Agent run and execution-state identities do not match".into());
    }
    if run.status != "running" || state.stage_budget_seconds < 0
        || state.current_round < 0 || state.current_action_index < 0
        || state.deadline_at_unix < state.stage_started_at_unix
    {
        return Err("Initial Agent run execution state is invalid".into());
    }
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    sqlx::query(
        r#"INSERT INTO agent.agent_runs
           (id,parent_execution_id,project_id,conversation_id,status,request_text,
            request_payload_json,initial_answer,tool_feedback_text,final_answer,
            actions_json,result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)"#,
    )
    .bind(&run.id).bind(&run.parent_execution_id).bind(&run.project_id)
    .bind(&run.conversation_id).bind(&run.status).bind(&run.request_text)
    .bind(&run.request_payload_json).bind(&run.initial_answer)
    .bind(&run.tool_feedback_text).bind(&run.final_answer).bind(&run.actions_json)
    .bind(&run.result_json).bind(&run.error_text).bind(run.started_at_unix)
    .bind(run.updated_at_unix).bind(run.finished_at_unix)
    .execute(&mut *tx).await.map_err(|error| error.to_string())?;

    sqlx::query(
        r#"INSERT INTO agent.agent_run_execution_state
           (run_id,project_id,plan_json,current_stage,current_round,current_action_index,
            stage_budget_seconds,stage_started_at_unix,deadline_at_unix,updated_at_unix,revision)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,1)"#,
    )
    .bind(&state.run_id).bind(&state.project_id).bind(&state.plan_json)
    .bind(&state.current_stage).bind(state.current_round).bind(state.current_action_index)
    .bind(state.stage_budget_seconds).bind(state.stage_started_at_unix)
    .bind(state.deadline_at_unix).bind(state.updated_at_unix)
    .execute(&mut *tx).await.map_err(|error| error.to_string())?;

    let event_id = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::json!({
        "run_id": run.id,
        "project_id": run.project_id,
        "parent_execution_id": run.parent_execution_id,
        "conversation_id": run.conversation_id,
        "status": run.status,
        "started_at_unix": run.started_at_unix
    });
    pg_enqueue_domain_outbox(
        &mut tx, &event_id, "agent", "agent_run", &run.id,
        "agent.run.started", &payload,
        &format!("agent.run.started:{}", run.id),
        run.started_at_unix,
    ).await.map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|error| error.to_string())
}

/// Update lifecycle fields without allowing project/run identity reassignment.
pub async fn pg_update_agent_run_status(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    status: &str,
    updated_at_unix: i64,
    finished_at_unix: Option<i64>,
    error_text: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE agent.agent_runs SET status=$3,updated_at_unix=$4,
           finished_at_unix=$5,error_text=$6
           WHERE id=$1 AND project_id=$2"#,
    )
    .bind(run_id)
    .bind(project_id)
    .bind(status)
    .bind(updated_at_unix)
    .bind(finished_at_unix)
    .bind(error_text)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Persist revisioned specialist state. Existing run/project ownership is immutable.
pub async fn pg_save_agent_role_state(
    pool: &PgPool,
    state: &PgAgentRoleState,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"INSERT INTO agent.agent_run_role_states
           (run_id,project_id,role,stage,cycle,status,output_json,revision,started_at_unix,updated_at_unix)
           SELECT $1,$2,$3,$4,$5,$6,$7,1,$8,$9
           WHERE EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)
           ON CONFLICT(run_id,role,stage,cycle) DO UPDATE SET
             status=EXCLUDED.status,output_json=EXCLUDED.output_json,
             revision=agent.agent_run_role_states.revision+1,
             updated_at_unix=EXCLUDED.updated_at_unix
           WHERE agent.agent_run_role_states.project_id=EXCLUDED.project_id"#,
    ).bind(&state.run_id).bind(&state.project_id).bind(&state.role).bind(&state.stage)
     .bind(state.cycle).bind(&state.status).bind(&state.output_json)
     .bind(state.started_at_unix).bind(state.updated_at_unix).execute(pool).await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_save_agent_execution_state(
    pool: &PgPool,
    state: &PgAgentExecutionState,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"INSERT INTO agent.agent_run_execution_state
           (run_id,project_id,plan_json,current_stage,current_round,current_action_index,
            stage_budget_seconds,stage_started_at_unix,deadline_at_unix,updated_at_unix,revision)
           SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,1
           WHERE EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)
           ON CONFLICT(run_id) DO UPDATE SET
             current_stage=EXCLUDED.current_stage,current_round=EXCLUDED.current_round,
             current_action_index=EXCLUDED.current_action_index,
             stage_budget_seconds=CASE WHEN agent.agent_run_execution_state.current_stage<>EXCLUDED.current_stage
                 THEN EXCLUDED.stage_budget_seconds ELSE agent.agent_run_execution_state.stage_budget_seconds END,
             stage_started_at_unix=CASE WHEN agent.agent_run_execution_state.current_stage<>EXCLUDED.current_stage
                 THEN EXCLUDED.stage_started_at_unix ELSE agent.agent_run_execution_state.stage_started_at_unix END,
             deadline_at_unix=CASE WHEN agent.agent_run_execution_state.current_stage<>EXCLUDED.current_stage
                 THEN EXCLUDED.deadline_at_unix ELSE agent.agent_run_execution_state.deadline_at_unix END,
             updated_at_unix=EXCLUDED.updated_at_unix,
             revision=agent.agent_run_execution_state.revision+1
           WHERE agent.agent_run_execution_state.project_id=EXCLUDED.project_id"#,
    ).bind(&state.run_id).bind(&state.project_id).bind(&state.plan_json)
     .bind(&state.current_stage).bind(state.current_round).bind(state.current_action_index)
     .bind(state.stage_budget_seconds).bind(state.stage_started_at_unix)
     .bind(state.deadline_at_unix).bind(state.updated_at_unix).execute(pool).await?;
    Ok(result.rows_affected() == 1)
}

/// Atomically append an action checkpoint and advance its run/round projection.
/// Advance a persisted Agent round after the action loop has completed.
/// Set an Agent execution stage while fencing task-scoped runs against their lease.
/// Return the remaining Agent execution deadline using PostgreSQL as the selected authority.
pub async fn pg_agent_execution_stage_budget_remaining(
    pool: &PgPool,
    project_id: &str,
    run_id: &str,
    max_run_seconds: i64,
    now_unix: i64,
) -> Result<Option<i64>, String> {
    let deadline: Option<i64> = sqlx::query_scalar(
        r#"SELECT LEAST(s.deadline_at_unix,r.started_at_unix+$3)
           FROM agent.agent_run_execution_state s
           JOIN agent.agent_runs r ON r.id=s.run_id AND r.project_id=s.project_id
           WHERE s.run_id=$1 AND s.project_id=$2"#
    ).bind(run_id).bind(project_id).bind(max_run_seconds)
     .fetch_optional(pool).await.map_err(|e|e.to_string())?;
    Ok(deadline.map(|value|value.saturating_sub(now_unix)))
}

pub async fn pg_set_agent_execution_stage(
    pool: &PgPool,
    project_id: &str,
    run_id: &str,
    stage: &str,
    request_payload: &serde_json::Value,
    now_unix: i64,
    stage_budget_seconds: i64,
) -> Result<(), String> {
    if stage.trim().is_empty() || stage.len()>128 || stage_budget_seconds<0 {
        return Err("Invalid Agent execution stage".into());
    }
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    pg_guard_agent_dispatch_lease_tx(&mut tx,project_id,run_id,request_payload,now_unix).await?;
    let updated=sqlx::query(
        r#"UPDATE agent.agent_run_execution_state SET
           current_stage=$3,
           current_round=CASE WHEN $3='action_round_1' THEN 1 WHEN $3='action_round_2' THEN 2 ELSE current_round END,
           current_action_index=CASE WHEN $3 IN ('action_round_1','action_round_2') THEN 0 ELSE current_action_index END,
           stage_budget_seconds=CASE WHEN current_stage<>$3 THEN $4 ELSE stage_budget_seconds END,
           stage_started_at_unix=CASE WHEN current_stage<>$3 THEN $5 ELSE stage_started_at_unix END,
           deadline_at_unix=CASE WHEN current_stage<>$3 THEN $6 ELSE deadline_at_unix END,
           updated_at_unix=$5,revision=revision+1 WHERE run_id=$1 AND project_id=$2"#
    ).bind(run_id).bind(project_id).bind(stage).bind(stage_budget_seconds).bind(now_unix)
     .bind(now_unix.saturating_add(stage_budget_seconds))
     .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if updated.rows_affected()!=1 { return Err("Agent Run or execution state is missing".into()); }
    tx.commit().await.map_err(|e|e.to_string())
}

pub async fn pg_update_agent_round_progress(
    pool: &PgPool,
    project_id: &str,
    run_id: &str,
    action_round: i64,
    current_action_index: i64,
    complete_round: bool,
    request_payload: &serde_json::Value,
    updated_at_unix: i64,
) -> Result<(), String> {
    if !(1..=2).contains(&action_round) || current_action_index < 0 {
        return Err("Invalid Agent round progress".into());
    }
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    pg_guard_agent_dispatch_lease_tx(&mut tx,project_id,run_id,request_payload,updated_at_unix).await?;
    let round=sqlx::query(
        "UPDATE agent.agent_run_rounds SET status=CASE WHEN $5 THEN 'completed' ELSE 'running' END,
         updated_at_unix=$6 WHERE run_id=$1 AND project_id=$2 AND action_round=$3
         AND action_count >= $4"
    ).bind(run_id).bind(project_id).bind(action_round)
     .bind(current_action_index).bind(complete_round).bind(updated_at_unix)
     .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if round.rows_affected()!=1 {
        return Err("Agent round plan is missing or progress exceeds its action count".into());
    }
    if !complete_round {
        let state=sqlx::query(
            "UPDATE agent.agent_run_execution_state SET current_round=$3,current_action_index=$4,
             updated_at_unix=$5,revision=revision+1 WHERE run_id=$1 AND project_id=$2"
        ).bind(run_id).bind(project_id).bind(action_round).bind(current_action_index)
         .bind(updated_at_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if state.rows_affected()!=1 { return Err("Agent execution state is missing".into()); }
    }
    tx.commit().await.map_err(|e|e.to_string())
}

pub async fn pg_save_agent_checkpoint(
    pool: &PgPool,
    checkpoint: &PgAgentCheckpoint,
    actions_json: &serde_json::Value,
    result_json: &serde_json::Value,
    round_action_count: i64,
    request_payload: &serde_json::Value,
    updated_at_unix: i64,
    current_stage: &str,
    stage_budget_seconds: i64,
    stage_started_at_unix: i64,
    deadline_at_unix: i64,
) -> Result<bool, String> {
    if !(1..=2).contains(&checkpoint.action_round)
        || checkpoint.action_index < 0
        || !(1..=12).contains(&round_action_count)
        || checkpoint.action_index >= round_action_count
    {
        return Err("Invalid Agent checkpoint round, index, or action count".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    pg_guard_agent_dispatch_lease_tx(&mut tx,&checkpoint.project_id,&checkpoint.run_id,request_payload,updated_at_unix).await?;
    let run_status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM agent.agent_runs WHERE id=$1 AND project_id=$2 FOR UPDATE",
    )
    .bind(&checkpoint.run_id)
    .bind(&checkpoint.project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if run_status.as_deref() != Some("running") {
        return Ok(false);
    }
    let inserted = sqlx::query(
        r#"INSERT INTO agent.agent_run_checkpoints
           (id,run_id,project_id,action_round,action_index,action_type,action_json,result_json,created_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
           ON CONFLICT(run_id,action_round,action_index) DO NOTHING"#,
    ).bind(&checkpoint.id).bind(&checkpoint.run_id).bind(&checkpoint.project_id)
     .bind(checkpoint.action_round).bind(checkpoint.action_index).bind(&checkpoint.action_type)
     .bind(&checkpoint.action_json).bind(&checkpoint.result_json).bind(checkpoint.created_at_unix)
     .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    if inserted.rows_affected() == 0 {
        let existing: (String, serde_json::Value, serde_json::Value) = sqlx::query_as(
            "SELECT action_type,action_json,result_json FROM agent.agent_run_checkpoints
             WHERE run_id=$1 AND action_round=$2 AND action_index=$3",
        )
        .bind(&checkpoint.run_id)
        .bind(checkpoint.action_round)
        .bind(checkpoint.action_index)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        if existing.0 != checkpoint.action_type
            || existing.1 != checkpoint.action_json
            || existing.2 != checkpoint.result_json
        {
            return Err(
                "AGENT_CHECKPOINT_CONFLICT: action index already contains different data".into(),
            );
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE agent.agent_runs SET actions_json=$3,result_json=$4,updated_at_unix=$5
         WHERE id=$1 AND project_id=$2 AND status='running'",
    )
    .bind(&checkpoint.run_id)
    .bind(&checkpoint.project_id)
    .bind(actions_json)
    .bind(result_json)
    .bind(updated_at_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if updated.rows_affected() != 1 {
        return Err("Agent Run stopped accepting checkpoints before persistence completed".into());
    }
    let checkpoint_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent.agent_run_checkpoints WHERE run_id=$1 AND project_id=$2 AND action_round=$3",
    )
    .bind(&checkpoint.run_id)
    .bind(&checkpoint.project_id)
    .bind(checkpoint.action_round)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let round_status = if checkpoint_count >= round_action_count { "completed" } else { "running" };
    sqlx::query(
        r#"INSERT INTO agent.agent_run_rounds
           (run_id,project_id,action_round,actions_json,action_count,status,created_at_unix,updated_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8)
           ON CONFLICT(run_id,action_round) DO UPDATE SET
             actions_json=EXCLUDED.actions_json,
             action_count=EXCLUDED.action_count,
             status=EXCLUDED.status,
             updated_at_unix=EXCLUDED.updated_at_unix
           WHERE agent.agent_run_rounds.project_id=EXCLUDED.project_id"#,
    ).bind(&checkpoint.run_id).bind(&checkpoint.project_id).bind(checkpoint.action_round)
     .bind(actions_json).bind(round_action_count).bind(round_status)
     .bind(updated_at_unix).bind(updated_at_unix)
     .execute(&mut *tx).await.map_err(|e| e.to_string())?;

    let progress = sqlx::query(
        r#"UPDATE agent.agent_run_execution_state
           SET current_stage=$3,
               current_round=$4,
               current_action_index=$5,
               stage_budget_seconds=CASE WHEN current_stage=$3 THEN stage_budget_seconds ELSE $6 END,
               stage_started_at_unix=CASE WHEN current_stage=$3 THEN stage_started_at_unix ELSE $7 END,
               deadline_at_unix=CASE WHEN current_stage=$3 THEN deadline_at_unix ELSE $8 END,
               updated_at_unix=$9,
               revision=revision+1
           WHERE run_id=$1 AND project_id=$2"#,
    )
    .bind(&checkpoint.run_id)
    .bind(&checkpoint.project_id)
    .bind(current_stage)
    .bind(checkpoint.action_round)
    .bind(checkpoint.action_index + 1)
    .bind(stage_budget_seconds)
    .bind(stage_started_at_unix)
    .bind(deadline_at_unix)
    .bind(updated_at_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if progress.rows_affected() != 1 {
        return Err("Agent execution state is missing while saving checkpoint".into());
    }

    let event_id = uuid::Uuid::new_v4().to_string();
    let event_payload = serde_json::json!({
        "checkpoint_id": checkpoint.id,
        "run_id": checkpoint.run_id,
        "project_id": checkpoint.project_id,
        "action_round": checkpoint.action_round,
        "action_index": checkpoint.action_index,
        "action_type": checkpoint.action_type,
        "action": checkpoint.action_json,
        "result": checkpoint.result_json,
        "round_action_count": round_action_count,
        "round_status": round_status,
        "created_at_unix": checkpoint.created_at_unix
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &event_id,
        "agent",
        "agent_checkpoint",
        &checkpoint.id,
        "agent.action_checkpointed",
        &event_payload,
        &format!("agent.action_checkpointed:{}", checkpoint.id),
        updated_at_unix,
    ).await.map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}

/// Persist an immutable Agent action-round plan and publish it atomically.
/// Fence Agent DAG mutations against the authoritative PostgreSQL dispatch lease.
pub async fn pg_assert_agent_dispatch_lease(pool:&PgPool,project_id:&str,run_id:&str,request_payload:&serde_json::Value,now:i64)->Result<(),String>{
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    pg_guard_agent_dispatch_lease_tx(&mut tx,project_id,run_id,request_payload,now).await?;
    tx.commit().await.map_err(|e|e.to_string())
}

async fn pg_guard_agent_dispatch_lease_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project_id: &str,
    run_id: &str,
    request_payload: &serde_json::Value,
    now_unix: i64,
) -> Result<bool, String> {
    let dispatch_id=request_payload.get("crai_task_dispatch_id").and_then(serde_json::Value::as_str);
    let Some(dispatch_id)=dispatch_id else {
        let has_task_identity=["crai_task_id","crai_active_task_id"].iter().any(|key|
            request_payload.get(*key).and_then(serde_json::Value::as_str)
                .is_some_and(|value|!value.trim().is_empty()));
        if has_task_identity {
            return Err("Task-scoped Agent mutation is missing its PostgreSQL dispatch lease identity".into());
        }
        return Ok(false);
    };
    let task_id=request_payload.get("crai_task_id")
        .or_else(||request_payload.get("crai_active_task_id"))
        .and_then(serde_json::Value::as_str).filter(|value|!value.trim().is_empty())
        .ok_or_else(||"Agent dispatch lease guard has no task identity".to_string())?;
    let owner=request_payload.get("crai_task_lease_owner")
        .and_then(serde_json::Value::as_str).filter(|value|!value.trim().is_empty())
        .ok_or_else(||"Agent dispatch lease guard has no owner".to_string())?;
    let epoch=request_payload.get("crai_task_lease_epoch")
        .and_then(serde_json::Value::as_i64).filter(|value|*value>=1)
        .ok_or_else(||"Agent dispatch lease guard has no positive epoch".to_string())?;
    let valid:bool=sqlx::query_scalar(
        r#"SELECT EXISTS(
            SELECT 1 FROM agent.agent_task_dispatches
            WHERE id=$1 AND project_id=$2 AND task_id=$3 AND agent_run_id=$4
              AND status='running' AND lease_owner=$5 AND lease_epoch=$6
              AND lease_expires_at_unix>$7
            FOR UPDATE
        )"#
    ).bind(dispatch_id).bind(project_id).bind(task_id).bind(run_id)
      .bind(owner).bind(epoch).bind(now_unix)
      .fetch_one(&mut **tx).await.map_err(|error|error.to_string())?;
    if !valid {
        return Err("Dispatch lease expired or was reassigned; stale Agent mutation rejected".into());
    }
    Ok(true)
}

pub async fn pg_save_agent_round_plan(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    action_round: i64,
    round_actions: &serde_json::Value,
    all_actions: &serde_json::Value,
    tool_feedback: Option<&str>,
    request_payload: &serde_json::Value,
    updated_at_unix: i64,
) -> Result<bool, String> {
    let action_count = round_actions.as_array().map(|actions| actions.len()).unwrap_or(0);
    let total_count = all_actions.as_array().map(|actions| actions.len()).unwrap_or(0);
    if !(1..=2).contains(&action_round) || action_count == 0 || action_count > 12 || total_count > 12 {
        return Err("Invalid Agent action round or action budget".into());
    }
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    pg_guard_agent_dispatch_lease_tx(&mut tx,project_id,run_id,request_payload,updated_at_unix).await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM agent.agent_runs WHERE id=$1 AND project_id=$2 FOR UPDATE"
    ).bind(run_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    if status.as_deref() != Some("running") {
        return Ok(false);
    }
    let existing: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT actions_json FROM agent.agent_run_rounds WHERE run_id=$1 AND project_id=$2 AND action_round=$3"
    ).bind(run_id).bind(project_id).bind(action_round)
      .fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    if let Some(existing) = existing {
        if existing != *round_actions {
            return Err("Agent action round already has a different persisted plan".into());
        }
        tx.commit().await.map_err(|e|e.to_string())?;
        return Ok(false);
    }
    sqlx::query(
        r#"INSERT INTO agent.agent_run_rounds
           (run_id,project_id,action_round,actions_json,action_count,status,created_at_unix,updated_at_unix)
           VALUES($1,$2,$3,$4,$5,'planned',$6,$6)"#
    ).bind(run_id).bind(project_id).bind(action_round).bind(round_actions)
      .bind(action_count as i64).bind(updated_at_unix)
      .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let updated = sqlx::query(
        r#"UPDATE agent.agent_runs SET actions_json=$3,
             tool_feedback_text=COALESCE($4,tool_feedback_text),updated_at_unix=$5
           WHERE id=$1 AND project_id=$2 AND status='running'"#
    ).bind(run_id).bind(project_id).bind(all_actions).bind(tool_feedback).bind(updated_at_unix)
      .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if updated.rows_affected()!=1 { return Err("Agent Run stopped accepting a round plan".into()); }
    let progress = sqlx::query(
        r#"UPDATE agent.agent_run_execution_state
           SET plan_json=$3,current_round=$4,current_action_index=0,
               updated_at_unix=$5,revision=revision+1
           WHERE run_id=$1 AND project_id=$2"#
    ).bind(run_id).bind(project_id).bind(all_actions).bind(action_round).bind(updated_at_unix)
      .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if progress.rows_affected()!=1 {
        return Err("Agent execution state is missing while saving round plan".into());
    }
    let event_id=uuid::Uuid::new_v4().to_string();
    let payload=serde_json::json!({
        "run_id":run_id,"project_id":project_id,"action_round":action_round,
        "round_actions":round_actions,"all_actions":all_actions,
        "action_count":action_count,"tool_feedback":tool_feedback,
        "updated_at_unix":updated_at_unix
    });
    pg_enqueue_domain_outbox(
        &mut tx,&event_id,"agent","agent_round",run_id,
        "agent.round_planned",&payload,
        &format!("agent.round_planned:{run_id}:{action_round}"),
        updated_at_unix
    ).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(true)
}

/// Append repair actions to a completed second round without rewriting its checkpoints.
pub async fn pg_append_agent_round_two_actions(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    new_actions: &[serde_json::Value],
    all_actions: &serde_json::Value,
    tool_feedback: &str,
    request_payload: &serde_json::Value,
    updated_at_unix: i64,
) -> Result<serde_json::Value, String> {
    if new_actions.is_empty() || new_actions.len() > 12
        || all_actions.as_array().map(|actions| actions.len()).unwrap_or(usize::MAX) > 12
    {
        return Err("Additional Agent actions exceed the remaining run budget".into());
    }
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    pg_guard_agent_dispatch_lease_tx(&mut tx,project_id,run_id,request_payload,updated_at_unix).await?;
    let run_status:Option<String>=sqlx::query_scalar(
        "SELECT status FROM agent.agent_runs WHERE id=$1 AND project_id=$2 FOR UPDATE"
    ).bind(run_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    if run_status.as_deref()!=Some("running") { return Err("Agent Run is not accepting repair actions".into()); }
    let row=sqlx::query(
        "SELECT actions_json,action_count,status FROM agent.agent_run_rounds WHERE run_id=$1 AND project_id=$2 AND action_round=2 FOR UPDATE"
    ).bind(run_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?
      .ok_or_else(||"Agent Run has no second-round plan to extend".to_string())?;
    use sqlx::Row;
    let existing:serde_json::Value=row.try_get("actions_json").map_err(|e|e.to_string())?;
    let existing_count:i64=row.try_get("action_count").map_err(|e|e.to_string())?;
    let status:String=row.try_get("status").map_err(|e|e.to_string())?;
    if status!="completed" { return Err("Second-round actions must be fully checkpointed before extension".into()); }
    let mut combined=existing.as_array().cloned().ok_or_else(||"Persisted second-round plan is not an array".to_string())?;
    if combined.len() as i64 != existing_count {
        return Err("Persisted second-round action count does not match its plan".into());
    }
    combined.extend(new_actions.iter().cloned());
    let all_count=all_actions.as_array().map(|items|items.len()).unwrap_or(usize::MAX);
    if combined.len()>12 || all_count>12 || combined.len()>all_count {
        return Err("Extended Agent action plan exceeds the total action budget".into());
    }
    let combined_value=serde_json::Value::Array(combined);
    let updated=sqlx::query(
        "UPDATE agent.agent_runs SET actions_json=$3,tool_feedback_text=$4,updated_at_unix=$5 WHERE id=$1 AND project_id=$2 AND status='running'"
    ).bind(run_id).bind(project_id).bind(all_actions).bind(tool_feedback).bind(updated_at_unix)
      .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if updated.rows_affected()!=1 { return Err("Agent Run stopped accepting repair actions".into()); }
    let round=sqlx::query(
        "UPDATE agent.agent_run_rounds SET actions_json=$3,action_count=$4,status='planned',updated_at_unix=$5 WHERE run_id=$1 AND project_id=$2 AND action_round=2 AND status='completed'"
    ).bind(run_id).bind(project_id).bind(&combined_value)
      .bind(combined_value.as_array().map(|items|items.len()).unwrap_or(0) as i64)
      .bind(updated_at_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if round.rows_affected()!=1 { return Err("Second-round plan changed while extending it".into()); }
    let state=sqlx::query(
        "UPDATE agent.agent_run_execution_state SET plan_json=$3,current_round=2,current_action_index=$4,updated_at_unix=$5,revision=revision+1 WHERE run_id=$1 AND project_id=$2"
    ).bind(run_id).bind(project_id).bind(all_actions)
      .bind((combined_value.as_array().map(|items|items.len()).unwrap_or(1)-new_actions.len()) as i64)
      .bind(updated_at_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if state.rows_affected()!=1 { return Err("Agent execution state is missing while extending round two".into()); }
    let event_id=uuid::Uuid::new_v4().to_string();
    let payload=serde_json::json!({
        "run_id":run_id,"project_id":project_id,"action_round":2,
        "round_actions":combined_value,"all_actions":all_actions,
        "action_count":combined_value.as_array().map(|items|items.len()).unwrap_or(0),
        "tool_feedback":tool_feedback,"updated_at_unix":updated_at_unix
    });
    pg_enqueue_domain_outbox(
        &mut tx,&event_id,"agent","agent_round",run_id,
        "agent.round_planned",&payload,
        &format!("agent.round_extended:{run_id}:2:{}",payload["action_count"]),
        updated_at_unix
    ).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(serde_json::json!({"round_actions":combined_value,"all_actions":all_actions}))
}

/// Read the persisted execution cursor and checkpoints for safe resume decisions.
pub async fn pg_append_agent_round_two_actions(pool:&PgPool,project_id:&str,run_id:&str,new_actions:&serde_json::Value,all_actions:&serde_json::Value,tool_feedback:&str,request_payload:&serde_json::Value,now:i64)->Result<(serde_json::Value,serde_json::Value),String>{
    let additions=new_actions.as_array().ok_or_else(||"Additional Agent actions must be an array".to_owned())?;
    if additions.is_empty() || !all_actions.is_array(){return Err("Additional Agent actions are empty or malformed".into());}
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    if let Some(dispatch_id)=request_payload.get("crai_task_dispatch_id").and_then(|v|v.as_str()){
        let task_id=request_payload.get("crai_task_id").or_else(||request_payload.get("crai_active_task_id")).and_then(|v|v.as_str()).ok_or_else(||"Dispatch lease guard has no task identity".to_owned())?;
        let owner=request_payload.get("crai_task_lease_owner").and_then(|v|v.as_str()).ok_or_else(||"Dispatch lease guard has no owner".to_owned())?;
        let epoch=request_payload.get("crai_task_lease_epoch").and_then(|v|v.as_i64()).filter(|v|*v>=1).ok_or_else(||"Dispatch lease guard has no epoch".to_owned())?;
        let guarded=sqlx::query("UPDATE agent.agent_task_dispatches SET updated_at_unix=updated_at_unix WHERE id=$1 AND project_id=$2 AND task_id=$3 AND agent_run_id=$4 AND status='running' AND lease_owner=$5 AND lease_epoch=$6 AND lease_expires_at_unix>$7")
            .bind(dispatch_id).bind(project_id).bind(task_id).bind(run_id).bind(owner).bind(epoch).bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if guarded.rows_affected()!=1{return Err("Dispatch lease expired or was reassigned; stale DAG mutation rejected".into());}
    }
    let row=sqlx::query("SELECT actions_json,action_count,status FROM agent.agent_run_rounds WHERE run_id=$1 AND project_id=$2 AND action_round=2 FOR UPDATE")
        .bind(run_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?
        .ok_or_else(||"Agent Run has no second-round plan to extend".to_owned())?;
    use sqlx::Row;
    let mut combined_round:serde_json::Value=row.try_get("actions_json").map_err(|e|e.to_string())?;
    let expected:i64=row.try_get("action_count").map_err(|e|e.to_string())?;
    let state:String=row.try_get("status").map_err(|e|e.to_string())?;
    let round=combined_round.as_array_mut().ok_or_else(||"Persisted second-round action plan is malformed".to_owned())?;
    if state!="completed" || round.len() as i64!=expected{return Err("Second-round actions must be fully checkpointed before adding repair actions".into());}
    round.extend(additions.iter().cloned());
    if round.len()>12 || all_actions.as_array().map(Vec::len).unwrap_or(usize::MAX)>12{return Err("Extended Agent action plan exceeds the total action budget".into());}
    let mut combined_all=all_actions.clone();
    let all=combined_all.as_array_mut().ok_or_else(||"Combined Agent action plan is malformed".to_owned())?;
    all.extend(additions.iter().cloned());
    if all.len()>12{return Err("Extended Agent action plan exceeds the total action budget".into());}
    let updated=sqlx::query("UPDATE agent.agent_runs SET actions_json=$3,tool_feedback_text=$4,updated_at_unix=$5 WHERE id=$1 AND project_id=$2 AND status='running'")
        .bind(run_id).bind(project_id).bind(&combined_all).bind(tool_feedback).bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if updated.rows_affected()!=1{return Err("Agent Run stopped accepting additional repair actions".into());}
    sqlx::query("UPDATE agent.agent_run_rounds SET actions_json=$3,action_count=$4,status='planned',updated_at_unix=$5 WHERE run_id=$1 AND project_id=$2 AND action_round=2")
        .bind(run_id).bind(project_id).bind(&combined_round).bind(combined_round.as_array().map(Vec::len).unwrap_or(0) as i64).bind(now)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok((combined_round,combined_all))
}

pub async fn pg_persist_agent_round_plan(pool:&PgPool,project_id:&str,run_id:&str,action_round:i64,round_actions:&serde_json::Value,all_actions:&serde_json::Value,tool_feedback:Option<&str>,request_payload:&serde_json::Value,now:i64)->Result<(),String>{
    if !(1..=2).contains(&action_round) || !round_actions.as_array().is_some_and(|a|!a.is_empty()) || !all_actions.is_array(){return Err("Invalid Agent action round plan".into());}
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    if let Some(dispatch_id)=request_payload.get("crai_task_dispatch_id").and_then(|v|v.as_str()){
        let task_id=request_payload.get("crai_task_id").or_else(||request_payload.get("crai_active_task_id")).and_then(|v|v.as_str()).ok_or_else(||"Dispatch lease guard has no task identity".to_owned())?;
        let owner=request_payload.get("crai_task_lease_owner").and_then(|v|v.as_str()).ok_or_else(||"Dispatch lease guard has no owner".to_owned())?;
        let epoch=request_payload.get("crai_task_lease_epoch").and_then(|v|v.as_i64()).filter(|v|*v>=1).ok_or_else(||"Dispatch lease guard has no epoch".to_owned())?;
        let guarded=sqlx::query("UPDATE agent.agent_task_dispatches SET updated_at_unix=updated_at_unix WHERE id=$1 AND project_id=$2 AND task_id=$3 AND agent_run_id=$4 AND status='running' AND lease_owner=$5 AND lease_epoch=$6 AND lease_expires_at_unix>$7")
            .bind(dispatch_id).bind(project_id).bind(task_id).bind(run_id).bind(owner).bind(epoch).bind(now)
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if guarded.rows_affected()!=1{return Err("Dispatch lease expired or was reassigned; stale DAG mutation rejected".into());}
    }
    let updated=sqlx::query("UPDATE agent.agent_runs SET actions_json=$3,tool_feedback_text=COALESCE($4,tool_feedback_text),updated_at_unix=$5 WHERE id=$1 AND project_id=$2 AND status='running'")
        .bind(run_id).bind(project_id).bind(all_actions).bind(tool_feedback).bind(now)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if updated.rows_affected()!=1{return Err("Agent Run stopped accepting a new action round".into());}
    let existing:Option<serde_json::Value>=sqlx::query_scalar("SELECT actions_json FROM agent.agent_run_rounds WHERE run_id=$1 AND project_id=$2 AND action_round=$3")
        .bind(run_id).bind(project_id).bind(action_round).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    if existing.as_ref().is_some_and(|v|v!=round_actions){return Err("Agent action round already has a different persisted plan".into());}
    if existing.is_none(){
        sqlx::query("INSERT INTO agent.agent_run_rounds(run_id,project_id,action_round,actions_json,action_count,status,created_at_unix,updated_at_unix) VALUES($1,$2,$3,$4,$5,'planned',$6,$6)")
            .bind(run_id).bind(project_id).bind(action_round).bind(round_actions).bind(round_actions.as_array().map(Vec::len).unwrap_or(0) as i64).bind(now)
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e|e.to_string())
}

pub async fn pg_agent_run_rounds(pool:&PgPool,project_id:&str,run_id:&str)->Result<Vec<(i64,serde_json::Value,i64)>,String>{
    use sqlx::Row;
    let rows=sqlx::query("SELECT action_round,actions_json,action_count FROM agent.agent_run_rounds WHERE run_id=$1 AND project_id=$2 ORDER BY action_round")
        .bind(run_id).bind(project_id).fetch_all(pool).await.map_err(|e|e.to_string())?;
    rows.into_iter().map(|r|Ok((r.try_get("action_round").map_err(|e|e.to_string())?,
        r.try_get("actions_json").map_err(|e|e.to_string())?,r.try_get("action_count").map_err(|e|e.to_string())?))).collect()
}

pub async fn pg_fail_dispatch_after_resume_claim_miss(pool:&PgPool,project_id:&str,dispatch_id:&str,lease_owner:&str,lease_epoch:i64,now:i64)->Result<bool,String>{
    let changed=sqlx::query("UPDATE agent.agent_task_dispatches SET status='failed',lease_epoch=lease_epoch+1,lease_expires_at_unix=$6,updated_at_unix=$6,retry_after_unix=$7 WHERE id=$1 AND project_id=$2 AND status='running' AND lease_owner=$3 AND lease_epoch=$4 AND lease_expires_at_unix>$5")
        .bind(dispatch_id).bind(project_id).bind(lease_owner).bind(lease_epoch).bind(now).bind(now).bind(now.saturating_add(30))
        .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(changed.rows_affected()==1)
}

pub async fn pg_reacquire_agent_dispatch_for_resume(pool:&PgPool,project_id:&str,run_id:&str,dispatch_id:&str,recovery_owner:Option<&str>,now:i64)->Result<Option<(String,i64)>,String>{
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let owner=if let Some(owner)=recovery_owner {
        let epoch:Option<i64>=sqlx::query_scalar("SELECT lease_epoch FROM agent.agent_task_dispatches WHERE id=$1 AND project_id=$2 AND agent_run_id=$3 AND lease_owner=$4")
            .bind(dispatch_id).bind(project_id).bind(run_id).bind(owner).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
        let Some(epoch)=epoch else{return Ok(None)};
        let changed=sqlx::query("UPDATE agent.agent_task_dispatches SET status='running',lease_expires_at_unix=$7,updated_at_unix=$6 WHERE id=$1 AND project_id=$2 AND agent_run_id=$3 AND status='claimed' AND lease_owner=$4 AND lease_epoch=$5 AND lease_expires_at_unix>$6")
            .bind(dispatch_id).bind(project_id).bind(run_id).bind(owner).bind(epoch).bind(now).bind(now.saturating_add(7200))
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if changed.rows_affected()!=1{return Ok(None)}
        owner.to_owned()
    }else{
        let owner=format!("resume:{run_id}:{}",uuid::Uuid::new_v4());
        let changed=sqlx::query("UPDATE agent.agent_task_dispatches SET status='running',lease_owner=$4,lease_epoch=lease_epoch+1,lease_expires_at_unix=$5,updated_at_unix=$6 WHERE id=$1 AND project_id=$2 AND agent_run_id=$3 AND (status IN ('failed','awaiting_approval') OR (status='running' AND lease_expires_at_unix=9223372036854775807))")
            .bind(dispatch_id).bind(project_id).bind(run_id).bind(&owner).bind(now.saturating_add(7200)).bind(now)
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if changed.rows_affected()!=1{return Ok(None)}
        owner
    };
    let epoch:i64=sqlx::query_scalar("SELECT lease_epoch FROM agent.agent_task_dispatches WHERE id=$1 AND project_id=$2 AND agent_run_id=$3 AND lease_owner=$4")
        .bind(dispatch_id).bind(project_id).bind(run_id).bind(&owner).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    sqlx::query("UPDATE agent.project_tasks SET status='in_progress',updated_at=to_timestamp($3) WHERE id=(SELECT task_id FROM agent.agent_task_dispatches WHERE id=$1 AND project_id=$2) AND project_id=$2 AND status IN ('failed','in_progress')")
        .bind(dispatch_id).bind(project_id).bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(Some((owner,epoch)))
}

/// PostgreSQL-backed resume metadata helpers.
pub async fn pg_agent_repair_attempt_count(pool:&PgPool,project_id:&str,run_id:&str)->Result<i64,String>{
    sqlx::query_scalar("SELECT COUNT(*) FROM agent.agent_run_repair_attempts WHERE project_id=$1 AND run_id=$2")
        .bind(project_id).bind(run_id).fetch_one(pool).await.map_err(|e|e.to_string())
}

pub async fn pg_agent_run_patch_state(pool:&PgPool,project_id:&str,run_id:&str)->Result<(bool,bool,bool,bool),String>{
    let rows=sqlx::query(
        "SELECT b.status FROM agent.agent_run_patch_batches l
         JOIN agent.project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
         WHERE l.project_id=$1 AND l.run_id=$2"
    ).bind(project_id).bind(run_id).fetch_all(pool).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let mut pending=false;let mut applied=false;let mut rejected=false;
    for row in &rows {let status:String=row.try_get("status").map_err(|e|e.to_string())?;
        pending|=matches!(status.as_str(),"proposed"|"approved");applied|=status=="applied";rejected|=status=="rejected";}
    Ok((!rows.is_empty(),pending,applied,rejected))
}

pub async fn pg_agent_run_patch_summaries(pool:&PgPool,project_id:&str,run_id:&str)->Result<Vec<serde_json::Value>,String>{
    use sqlx::Row;
    let rows=sqlx::query(
        "SELECT b.id,b.title,b.status,b.file_count,b.total_bytes
         FROM agent.agent_run_patch_batches l
         JOIN agent.project_patch_batches b ON b.id=l.batch_id AND b.project_id=l.project_id
         WHERE l.project_id=$1 AND l.run_id=$2 ORDER BY l.created_at_unix"
    ).bind(project_id).bind(run_id).fetch_all(pool).await.map_err(|e|e.to_string())?;
    Ok(rows.into_iter().map(|r|serde_json::json!({"batch_id":r.get::<String,_>("id"),
        "title":r.get::<String,_>("title"),"status":r.get::<String,_>("status"),
        "file_count":r.get::<i64,_>("file_count"),"total_bytes":r.get::<i64,_>("total_bytes")})).collect())
}

pub async fn pg_claim_agent_run_resume(pool:&PgPool,project_id:&str,run_id:&str,repair_budget_exhausted:bool,now:i64)->Result<bool,String>{
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let updated=sqlx::query(
        "UPDATE agent.agent_runs SET status='running',error_text=NULL,finished_at_unix=NULL,updated_at_unix=$3
         WHERE id=$1 AND project_id=$2 AND status IN ('failed','awaiting_approval') AND cancel_requested_at_unix IS NULL"
    ).bind(run_id).bind(project_id).bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if updated.rows_affected()!=1{return Ok(false);}
    sqlx::query("UPDATE agent.agent_repair_runs SET status='active',updated_at_unix=$3 WHERE project_id=$1 AND run_id=$2 AND status IN ('interrupted','awaiting_approval')")
        .bind(project_id).bind(run_id).bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let payload=serde_json::json!({"run_id":run_id,"repair_budget_exhausted":repair_budget_exhausted});
    pg_enqueue_domain_outbox(&mut tx,&uuid::Uuid::new_v4().to_string(),"agent","agent_run",run_id,
        "agent.run.resumed",&payload,&format!("agent.run.resumed:{run_id}:{now}"),now).await?;
    crate::postgres_integrity::append_project_audit(&mut *tx,project_id,"agent_run.resumed",Some(run_id),"agent",payload.clone(),now).await?;
    crate::postgres_integrity::append_cross_system_event(&mut *tx,project_id,
        crate::cross_system_ledger::EventIngestRequest{source:"agent".into(),event_type:"agent.run.resumed".into(),
            external_event_id:format!("agent-run:{run_id}:resumed:{now}"),correlation_id:Some(run_id.into()),
            actor:Some("agent".into()),occurred_at_unix:Some(now),payload,evidence_refs:vec![format!("agent-run:{run_id}")]},now).await?;
    tx.commit().await.map_err(|e|e.to_string())?;Ok(true)
}

pub async fn pg_load_agent_resume_state(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
) -> Result<Option<(PgAgentExecutionState, Vec<PgAgentCheckpoint>)>, String> {
    use sqlx::Row;
    let row = sqlx::query(
        r#"SELECT run_id,project_id,plan_json,current_stage,current_round,current_action_index,
                  stage_budget_seconds,stage_started_at_unix,deadline_at_unix,updated_at_unix
           FROM agent.agent_run_execution_state
           WHERE run_id=$1 AND project_id=$2"#
    ).bind(run_id).bind(project_id).fetch_optional(pool).await.map_err(|e|e.to_string())?;
    let Some(row)=row else { return Ok(None); };
    let state=PgAgentExecutionState {
        run_id:row.try_get("run_id").map_err(|e|e.to_string())?,
        project_id:row.try_get("project_id").map_err(|e|e.to_string())?,
        plan_json:row.try_get("plan_json").map_err(|e|e.to_string())?,
        current_stage:row.try_get("current_stage").map_err(|e|e.to_string())?,
        current_round:row.try_get("current_round").map_err(|e|e.to_string())?,
        current_action_index:row.try_get("current_action_index").map_err(|e|e.to_string())?,
        stage_budget_seconds:row.try_get("stage_budget_seconds").map_err(|e|e.to_string())?,
        stage_started_at_unix:row.try_get("stage_started_at_unix").map_err(|e|e.to_string())?,
        deadline_at_unix:row.try_get("deadline_at_unix").map_err(|e|e.to_string())?,
        updated_at_unix:row.try_get("updated_at_unix").map_err(|e|e.to_string())?,
    };
    let checkpoints=pg_list_agent_checkpoints(pool,run_id,project_id,None,5000)
        .await.map_err(|e|e.to_string())?;
    Ok(Some((state,checkpoints)))
}

/// Load durable Agent action checkpoints in deterministic execution order.
pub async fn pg_list_agent_checkpoints(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    action_round: Option<i64>,
    limit: i64,
) -> Result<Vec<PgAgentCheckpoint>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,run_id,project_id,action_round,action_index,action_type,
                  action_json,result_json,created_at_unix
           FROM agent.agent_run_checkpoints
           WHERE run_id=$1 AND project_id=$2
             AND ($3::BIGINT IS NULL OR action_round=$3)
           ORDER BY action_round,action_index
           LIMIT $4"#,
    )
    .bind(run_id)
    .bind(project_id)
    .bind(action_round)
    .bind(limit.clamp(1, 5000))
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(|row| {
        Ok(PgAgentCheckpoint {
            id: row.try_get("id")?,
            run_id: row.try_get("run_id")?,
            project_id: row.try_get("project_id")?,
            action_round: row.try_get("action_round")?,
            action_index: row.try_get("action_index")?,
            action_type: row.try_get("action_type")?,
            action_json: row.try_get("action_json")?,
            result_json: row.try_get("result_json")?,
            created_at_unix: row.try_get("created_at_unix")?,
        })
    }).collect()
}

/// Finalize a running Agent Run and publish its terminal event atomically.
pub async fn pg_claim_agent_runtime_pool_lease(pool:&PgPool,runtime_url:&str,capacity:usize,ttl_secs:i64,now:i64)->Result<Option<String>,String>{
    let endpoint=runtime_url.trim_end_matches('/');
    let capacity=capacity.clamp(1,64) as i64;
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))").bind(endpoint)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    sqlx::query("DELETE FROM runtime.agent_runtime_pool_leases WHERE lease_expires_at_unix<=$1")
        .bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let active:i64=sqlx::query_scalar("SELECT COUNT(*) FROM runtime.agent_runtime_pool_leases WHERE runtime_url=$1 AND lease_expires_at_unix>$2")
        .bind(endpoint).bind(now).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    if active>=capacity {tx.commit().await.map_err(|e|e.to_string())?;return Ok(None);}
    let id=uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO runtime.agent_runtime_pool_leases(id,runtime_url,lease_expires_at_unix,created_at_unix) VALUES($1,$2,$3,$4)")
        .bind(&id).bind(endpoint).bind(now.saturating_add(ttl_secs.max(1))).bind(now)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(Some(id))
}

pub async fn pg_renew_agent_runtime_pool_lease(pool:&PgPool,lease_id:&str,now:i64,ttl_secs:i64)->Result<bool,String>{
    let changed=sqlx::query("UPDATE runtime.agent_runtime_pool_leases SET lease_expires_at_unix=$1 WHERE id=$2 AND lease_expires_at_unix>$3")
        .bind(now.saturating_add(ttl_secs.max(1))).bind(lease_id).bind(now).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(changed.rows_affected()==1)
}

pub async fn pg_release_agent_runtime_pool_lease(pool:&PgPool,lease_id:&str)->Result<(),String>{
    sqlx::query("DELETE FROM runtime.agent_runtime_pool_leases WHERE id=$1").bind(lease_id)
        .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(())
}

pub async fn pg_count_agent_runtime_pool_leases(pool:&PgPool,runtime_url:&str,now:i64)->Result<i64,String>{
    sqlx::query_scalar("SELECT COUNT(*) FROM runtime.agent_runtime_pool_leases WHERE runtime_url=$1 AND lease_expires_at_unix>$2")
        .bind(runtime_url.trim_end_matches('/')).bind(now).fetch_one(pool).await.map_err(|e|e.to_string())
}

pub async fn pg_record_agent_runtime_probe_health(pool:&PgPool,runtime_url:&str,succeeded:bool,now:i64)->Result<(),String>{
    let endpoint=runtime_url.trim_end_matches('/');
    sqlx::query("INSERT INTO runtime.agent_runtime_probe_health(runtime_url,consecutive_failures,open_until_unix,updated_at_unix,probe_lease_until_unix) VALUES($1,CASE WHEN $2 THEN 0 ELSE 1 END,NULL,$3,NULL) ON CONFLICT(runtime_url) DO UPDATE SET consecutive_failures=CASE WHEN $2 THEN 0 ELSE LEAST(255,runtime.agent_runtime_probe_health.consecutive_failures+1) END,open_until_unix=CASE WHEN $2 THEN NULL WHEN runtime.agent_runtime_probe_health.consecutive_failures+1>=3 THEN EXCLUDED.updated_at_unix+30 ELSE runtime.agent_runtime_probe_health.open_until_unix END,probe_lease_until_unix=NULL,updated_at_unix=EXCLUDED.updated_at_unix")
        .bind(endpoint).bind(succeeded).bind(now).execute(pool).await.map_err(|e|format!("Persist PostgreSQL Agent runtime probe health: {e}"))?;
    sqlx::query("DELETE FROM runtime.agent_runtime_probe_health WHERE runtime_url<>$1 AND runtime_url NOT IN (SELECT runtime_url FROM runtime.agent_runtime_probe_health ORDER BY updated_at_unix DESC,runtime_url LIMIT 127)")
        .bind(endpoint).execute(pool).await.map_err(|e|format!("Prune PostgreSQL Agent runtime probe health: {e}"))?;
    Ok(())
}

pub async fn pg_claim_agent_runtime_recovery_probe(pool:&PgPool,runtime_url:&str,now:i64,lease_until:i64)->Result<bool,String>{
    let changed=sqlx::query("UPDATE runtime.agent_runtime_probe_health SET probe_lease_until_unix=$1 WHERE runtime_url=$2 AND open_until_unix>$3 AND (probe_lease_until_unix IS NULL OR probe_lease_until_unix<=$3)")
        .bind(lease_until).bind(runtime_url.trim_end_matches('/')).bind(now).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(changed.rows_affected()==1)
}

pub async fn pg_list_agent_runtime_probe_health(pool:&PgPool)->Result<Vec<(String,Option<i64>)>,String>{
    use sqlx::Row;
    let rows=sqlx::query("SELECT runtime_url,open_until_unix FROM runtime.agent_runtime_probe_health")
        .fetch_all(pool).await.map_err(|e|e.to_string())?;
    rows.into_iter().map(|r|Ok((r.try_get("runtime_url").map_err(|e|e.to_string())?,r.try_get("open_until_unix").map_err(|e|e.to_string())?))).collect()
}

pub async fn pg_link_agent_run_span(pool:&PgPool,project_id:&str,run_id:&str,dispatch_id:&str,lease_owner:&str,lease_epoch:i64)->Result<bool,String>{
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let changed=sqlx::query("UPDATE agent.agent_execution_spans SET agent_run_id=$1 WHERE span_id=(SELECT span_id FROM agent.agent_execution_spans WHERE project_id=$2 AND dispatch_id=$3 AND lease_owner=$4 AND lease_epoch=$5 AND span_kind='agent_llm_invocation' AND agent_run_id IS NULL ORDER BY started_at_unix_ms DESC LIMIT 1 FOR UPDATE) AND agent_run_id IS NULL")
        .bind(run_id).bind(project_id).bind(dispatch_id).bind(lease_owner).bind(lease_epoch)
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(changed.rows_affected()==1)
}

pub async fn pg_finalize_agent_run(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    status: &str,
    final_answer: &str,
    actions_json: &serde_json::Value,
    result_json: &serde_json::Value,
    error_text: Option<&str>,
    finished_at_unix: i64,
    dispatch_lease: Option<&(String, String, i64)>,
) -> Result<(bool, bool), String> {
    if !matches!(status, "completed" | "awaiting_approval" | "awaiting_user_verification" | "failed") {
        return Err("Unsupported terminal Agent Run status".into());
    }
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    if let Some((dispatch_id, lease_owner, lease_epoch)) = dispatch_lease {
        let checked = sqlx::query(
            "UPDATE agent.agent_task_dispatches SET updated_at_unix=updated_at_unix
             WHERE id=$1 AND project_id=$2 AND agent_run_id=$3 AND status='running'
               AND lease_owner=$4 AND lease_epoch=$5 AND lease_expires_at_unix>$6"
        ).bind(dispatch_id).bind(project_id).bind(run_id).bind(lease_owner)
         .bind(*lease_epoch).bind(finished_at_unix).execute(&mut *tx).await
         .map_err(|e|e.to_string())?;
        if checked.rows_affected()!=1 {
            return Err("Task dispatch lease expired or was reassigned; stale Agent Run finalization rejected".into());
        }
    }
    let cancel_requested: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT cancel_requested_at_unix FROM agent.agent_runs
         WHERE id=$1 AND project_id=$2 AND status='running' FOR UPDATE"
    ).bind(run_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let cancel_requested = cancel_requested.ok_or_else(||"Agent Run stopped before finalization".to_owned())?;
    let cancelled=cancel_requested.is_some();
    let final_status=if cancelled {"failed"} else {status};
    let final_error=if cancelled {Some("Agent Run cancelled by user")} else {error_text};
    let final_answer=if cancelled {"Agent Run cancelled by user"} else {final_answer};
    let updated = sqlx::query(
        r#"UPDATE agent.agent_runs
           SET status=$3,final_answer=$4,actions_json=$5,result_json=$6,error_text=$7,
               updated_at_unix=$8,finished_at_unix=$8
           WHERE id=$1 AND project_id=$2 AND status='running'"#,
    )
    .bind(run_id).bind(project_id).bind(final_status).bind(final_answer)
    .bind(actions_json).bind(result_json).bind(final_error).bind(finished_at_unix)
    .execute(&mut *tx).await.map_err(|error| error.to_string())?;
    if updated.rows_affected() != 1 {
        tx.rollback().await.map_err(|error| error.to_string())?;
        return Ok((false, cancelled));
    }
    let parent_execution_id: Option<String> = sqlx::query_scalar(
        "SELECT parent_execution_id FROM agent.agent_runs WHERE id=$1 AND project_id=$2"
    ).bind(run_id).bind(project_id).fetch_one(&mut *tx).await
      .map_err(|error| error.to_string())?;
    if let Some((dispatch_id, lease_owner, lease_epoch)) = dispatch_lease {
        let dispatch_status=match final_status {
            "awaiting_approval"=>"running",
            "completed"|"awaiting_user_verification"=>"completed",
            "failed"=>"failed",
            _=>"running",
        };
        let changed=sqlx::query(
            "UPDATE agent.agent_task_dispatches SET status=$4,
             lease_expires_at_unix=CASE WHEN $4='running' THEN 9223372036854775807 ELSE lease_expires_at_unix END,
             updated_at_unix=$5 WHERE id=$1 AND project_id=$2 AND agent_run_id=$3
             AND status='running' AND lease_owner=$6 AND lease_epoch=$7"
        ).bind(dispatch_id).bind(project_id).bind(run_id).bind(dispatch_status)
         .bind(finished_at_unix).bind(lease_owner).bind(*lease_epoch)
         .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if changed.rows_affected()!=1 { return Err("Task dispatch fencing token changed during finalization".into()); }
        let task_status=match final_status {
            "failed"=>Some("failed"),
            "awaiting_user_verification"=>Some("implemented"),
            _=>None,
        };
        if let Some(task_status)=task_status {
            sqlx::query(
                "UPDATE agent.project_tasks SET status=$3,updated_at=to_timestamp($4)
                 WHERE id=(SELECT task_id FROM agent.agent_task_dispatches WHERE id=$1 AND project_id=$2)
                   AND project_id=$2 AND status='in_progress'"
            ).bind(dispatch_id).bind(project_id).bind(task_status).bind(finished_at_unix)
             .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        }
        let span_status=if cancelled {"cancelled"} else if final_status=="failed" {"failed"} else {"completed"};
        sqlx::query(
            "UPDATE agent.agent_execution_spans
             SET status=$4,ended_at_unix_ms=$5,
                 duration_ms=GREATEST(0,$5-started_at_unix_ms),
                 failure_stage=CASE WHEN $4 IN ('failed','cancelled','interrupted') THEN 'agent_run_finalization' ELSE failure_stage END
             WHERE project_id=$1 AND agent_run_id=$2 AND dispatch_id=$3 AND status='running'"
        ).bind(project_id).bind(run_id).bind(dispatch_id).bind(span_status)
         .bind(finished_at_unix.saturating_mul(1_000))
         .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    sqlx::query(
        "UPDATE agent.agent_run_execution_state SET current_stage=$3,stage_budget_seconds=0,
         stage_started_at_unix=$4,deadline_at_unix=$4,updated_at_unix=$4,revision=revision+1
         WHERE run_id=$1 AND project_id=$2"
    ).bind(run_id).bind(project_id).bind(if cancelled {"cancelled"} else {final_status})
     .bind(finished_at_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let event_id = uuid::Uuid::new_v4().to_string();
    let payload = serde_json::json!({
        "run_id": run_id,
        "project_id": project_id,
        "parent_execution_id": parent_execution_id,
        "status": final_status,
        "cancelled": cancelled,
        "final_answer": final_answer,
        "actions": actions_json,
        "results": result_json,
        "error": final_error,
        "finished_at_unix": finished_at_unix
    });
    pg_enqueue_domain_outbox(
        &mut tx, &event_id, "agent", "agent_run", run_id,
        "agent.run.finalized", &payload,
        &format!("agent.run.finalized:{run_id}"),
        finished_at_unix,
    ).await.map_err(|error| error.to_string())?;
    let action_count=actions_json.as_array().map(Vec::len).unwrap_or(0);
    let result_count=result_json.as_array().map(Vec::len).unwrap_or(0);
    crate::postgres_integrity::append_project_audit(
        &mut *tx,project_id,"agent_run.finalized",Some(run_id),"agent",
        serde_json::json!({"run_id":run_id,"status":final_status,"cancelled":cancelled,
            "action_count":action_count,"result_count":result_count}),finished_at_unix
    ).await?;
    crate::postgres_integrity::append_cross_system_event(
        &mut *tx,project_id,
        crate::cross_system_ledger::EventIngestRequest {
            source:"agent".into(),event_type:"agent.run.finalized".into(),
            external_event_id:format!("agent-run:{run_id}:finalized"),
            correlation_id:Some(run_id.to_owned()),actor:Some("agent".into()),
            occurred_at_unix:Some(finished_at_unix),payload:serde_json::json!({
                "run_id":run_id,"project_id":project_id,"status":final_status,
                "cancelled":cancelled,"action_count":action_count,"result_count":result_count
            }),evidence_refs:vec![format!("agent-run:{run_id}")],
        },finished_at_unix
    ).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok((true, cancelled))
}

pub struct PgConversation {
    pub id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub is_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgMessage {
    pub id: String,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub evidence_envelope_json: Option<serde_json::Value>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// PostgreSQL attachment metadata. File bytes remain in the configured
/// storage backend; this row records the durable ownership and locator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgAttachment {
    pub id: String,
    pub message_id: String,
    pub filename: String,
    pub file_path: String,
    pub mime_type: Option<String>,
}

pub async fn pg_update_conversation_title(
    pool: &PgPool,
    id: &str,
    title: &str,
) -> Result<bool, sqlx::Error> {
    let result =
        sqlx::query("UPDATE user_domain.conversations SET title=$2,updated_at=now() WHERE id=$1")
            .bind(id)
            .bind(title)
            .execute(pool)
            .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_create_attachment(
    pool: &PgPool,
    attachment: &PgAttachment,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO user_domain.attachments
           (id,message_id,filename,file_path,mime_type)
           VALUES ($1,$2,$3,$4,$5)"#,
    )
    .bind(&attachment.id)
    .bind(&attachment.message_id)
    .bind(&attachment.filename)
    .bind(&attachment.file_path)
    .bind(&attachment.mime_type)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn pg_list_attachments(
    pool: &PgPool,
    message_id: &str,
    limit: i64,
) -> Result<Vec<PgAttachment>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,message_id,filename,file_path,mime_type
           FROM user_domain.attachments
           WHERE message_id=$1
           ORDER BY created_at,id
           LIMIT $2"#,
    )
    .bind(message_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(PgAttachment {
                id: row.try_get("id")?,
                message_id: row.try_get("message_id")?,
                filename: row.try_get("filename")?,
                file_path: row.try_get("file_path")?,
                mime_type: row.try_get("mime_type")?,
            })
        })
        .collect()
}

pub async fn pg_delete_attachment(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM user_domain.attachments WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_create_conversation(
    pool: &PgPool,
    conversation: &PgConversation,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO user_domain.conversations
           (id,project_id,title,is_archived) VALUES ($1,$2,$3,$4)"#,
    )
    .bind(&conversation.id)
    .bind(&conversation.project_id)
    .bind(&conversation.title)
    .bind(conversation.is_archived)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn pg_get_conversation(
    pool: &PgPool,
    id: &str,
) -> Result<Option<PgConversation>, sqlx::Error> {
    use sqlx::Row;
    let row = sqlx::query(
        r#"SELECT id,project_id,title,is_archived
           FROM user_domain.conversations WHERE id=$1"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        Ok(PgConversation {
            id: row.try_get("id")?,
            project_id: row.try_get("project_id")?,
            title: row.try_get("title")?,
            is_archived: row.try_get("is_archived")?,
        })
    })
    .transpose()
}

pub async fn pg_list_conversations(
    pool: &PgPool,
    project_id: Option<&str>,
    include_archived: bool,
    limit: i64,
) -> Result<Vec<PgConversation>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,project_id,title,is_archived
           FROM user_domain.conversations
           WHERE ($1::TEXT IS NULL OR project_id=$1)
             AND ($2::BOOLEAN OR is_archived=FALSE)
           ORDER BY updated_at DESC,id
           LIMIT $3"#,
    )
    .bind(project_id)
    .bind(include_archived)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(PgConversation {
                id: row.try_get("id")?,
                project_id: row.try_get("project_id")?,
                title: row.try_get("title")?,
                is_archived: row.try_get("is_archived")?,
            })
        })
        .collect()
}

pub async fn pg_set_conversation_archived(pool:&PgPool,id:&str,archived:bool)->Result<bool,sqlx::Error>{
    let mut tx=pool.begin().await?;
    let result=sqlx::query(
        "UPDATE user_domain.conversations SET is_archived=$2,updated_at=now() WHERE id=$1 AND is_archived<>$2"
    ).bind(id).bind(archived).execute(&mut *tx).await?;
    let changed=result.rows_affected()==1;
    if changed{
        let event_id=uuid::Uuid::new_v4().to_string();
        let event_type=if archived{"user.conversation.archived"}else{"user.conversation.restored"};
        let payload=serde_json::json!({"conversation_id":id,"is_archived":archived});
        pg_enqueue_domain_outbox(
            &mut tx,&event_id,"user","conversation",id,event_type,&payload,&event_id,
            chrono::Utc::now().timestamp()
        ).await?;
    }
    tx.commit().await?;
    Ok(changed)
}
pub async fn pg_create_message(pool: &PgPool, message: &PgMessage) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO user_domain.messages
           (id,conversation_id,role,content,evidence_envelope_json,sequence_no)
           SELECT $1,$2,$3,$4,$5,COALESCE(MAX(sequence_no),0)+1
           FROM user_domain.messages WHERE conversation_id=$2"#,
    )
    .bind(&message.id)
    .bind(&message.conversation_id)
    .bind(&message.role)
    .bind(&message.content)
    .bind(&message.evidence_envelope_json)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn pg_list_messages(
    pool: &PgPool,
    conversation_id: &str,
    limit: i64,
) -> Result<Vec<PgMessage>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,conversation_id,role,content,evidence_envelope_json,created_at
           FROM user_domain.messages WHERE conversation_id=$1
           ORDER BY sequence_no,id LIMIT $2"#,
    )
    .bind(conversation_id)
    .bind(limit.clamp(1, 2000))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(PgMessage {
                id: row.try_get("id")?,
                conversation_id: row.try_get("conversation_id")?,
                role: row.try_get("role")?,
                content: row.try_get("content")?,
                evidence_envelope_json: row.try_get("evidence_envelope_json")?,
                created_at: row.try_get("created_at")?,
            })
        })
        .collect()
}

/// Import the SQLite User-domain tables into PostgreSQL without changing SQLite.
///
/// The operation is explicit and transactional. It preserves IDs, ownership,
/// archive flags, timestamps, evidence JSON and attachment metadata. Replays
/// update rows with matching ownership and reject ownership conflicts.
pub async fn import_user_domain_from_sqlite(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<(u64, u64, u64), String> {
    use sqlx::Row;

    let mut source_tx = sqlite.begin().await.map_err(|error| error.to_string())?;
    let mut tx = postgres.begin().await.map_err(|error| error.to_string())?;
    let mut counts = (0_u64, 0_u64, 0_u64);

    let mut offset = 0_i64;
    loop {
        let rows = sqlx::query(
            "SELECT id,project_id,title,is_archived,created_at,updated_at
             FROM conversations ORDER BY rowid LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(&mut *source_tx)
        .await
        .map_err(|error| error.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|error| error.to_string())?;
            let project: Option<String> = row
                .try_get("project_id")
                .map_err(|error| error.to_string())?;
            let title: String = row.try_get("title").map_err(|error| error.to_string())?;
            let archived: i64 = row
                .try_get("is_archived")
                .map_err(|error| error.to_string())?;
            let created: String = row
                .try_get("created_at")
                .map_err(|error| error.to_string())?;
            let updated: String = row
                .try_get("updated_at")
                .map_err(|error| error.to_string())?;
            let result = sqlx::query(
                r#"INSERT INTO user_domain.conversations
                   (id,project_id,title,is_archived,created_at,updated_at)
                   VALUES ($1,$2,$3,$4,$5::timestamptz,$6::timestamptz)
                   ON CONFLICT (id) DO UPDATE SET title=EXCLUDED.title,created_at=EXCLUDED.created_at,
                     is_archived=EXCLUDED.is_archived,updated_at=EXCLUDED.updated_at
                   WHERE user_domain.conversations.project_id
                     IS NOT DISTINCT FROM EXCLUDED.project_id"#,
            )
            .bind(id)
            .bind(project)
            .bind(title)
            .bind(archived != 0)
            .bind(created)
            .bind(updated)
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
            if result.rows_affected() == 0 {
                return Err("USER_IMPORT_CONVERSATION_OWNERSHIP_CONFLICT".into());
            }
            counts.0 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,conversation_id,role,content,evidence_envelope_json,created_at,
                    ROW_NUMBER() OVER (PARTITION BY conversation_id ORDER BY rowid) AS sequence_no
             FROM messages ORDER BY rowid LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(&mut *source_tx)
        .await
        .map_err(|error| error.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|error| error.to_string())?;
            let conversation: String = row
                .try_get("conversation_id")
                .map_err(|error| error.to_string())?;
            let role: String = row.try_get("role").map_err(|error| error.to_string())?;
            let content: String = row.try_get("content").map_err(|error| error.to_string())?;
            let raw: Option<String> = row
                .try_get("evidence_envelope_json")
                .map_err(|error| error.to_string())?;
            let envelope = raw
                .map(|value| {
                    serde_json::from_str::<serde_json::Value>(&value).map_err(|error| {
                        format!("invalid Evidence Envelope for message {id}: {error}")
                    })
                })
                .transpose()?;
            let created: String = row
                .try_get("created_at")
                .map_err(|error| error.to_string())?;
            let sequence_no: i64 = row
                .try_get("sequence_no")
                .map_err(|error| error.to_string())?;
            let result = sqlx::query(
                r#"INSERT INTO user_domain.messages
                   (id,conversation_id,role,content,evidence_envelope_json,created_at,sequence_no)
                   VALUES ($1,$2,$3,$4,$5,$6::timestamptz,$7)
                   ON CONFLICT (id) DO UPDATE SET role=EXCLUDED.role,
                     content=EXCLUDED.content,evidence_envelope_json=EXCLUDED.evidence_envelope_json,
                     created_at=EXCLUDED.created_at,sequence_no=EXCLUDED.sequence_no
                   WHERE user_domain.messages.conversation_id=EXCLUDED.conversation_id"#,
            ).bind(id).bind(conversation).bind(role).bind(content).bind(envelope)
             .bind(created).bind(sequence_no).execute(&mut *tx).await.map_err(|error| error.to_string())?;
            if result.rows_affected() == 0 {
                return Err("USER_IMPORT_MESSAGE_OWNERSHIP_CONFLICT".into());
            }
            counts.1 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,message_id,filename,file_path,mime_type,created_at
             FROM attachments ORDER BY rowid LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(&mut *source_tx)
        .await
        .map_err(|error| error.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|error| error.to_string())?;
            let message: String = row
                .try_get("message_id")
                .map_err(|error| error.to_string())?;
            let filename: String = row.try_get("filename").map_err(|error| error.to_string())?;
            let file_path: String = row
                .try_get("file_path")
                .map_err(|error| error.to_string())?;
            let mime: Option<String> = row
                .try_get("mime_type")
                .map_err(|error| error.to_string())?;
            let created: String = row
                .try_get("created_at")
                .map_err(|error| error.to_string())?;
            let result = sqlx::query(
                r#"INSERT INTO user_domain.attachments
                   (id,message_id,filename,file_path,mime_type,created_at)
                   VALUES ($1,$2,$3,$4,$5,$6::timestamptz)
                   ON CONFLICT (id) DO UPDATE SET filename=EXCLUDED.filename,
                     file_path=EXCLUDED.file_path,mime_type=EXCLUDED.mime_type,created_at=EXCLUDED.created_at
                   WHERE user_domain.attachments.message_id=EXCLUDED.message_id"#,
            )
            .bind(id)
            .bind(message)
            .bind(filename)
            .bind(file_path)
            .bind(mime)
            .bind(created)
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
            if result.rows_affected() == 0 {
                return Err("USER_IMPORT_ATTACHMENT_OWNERSHIP_CONFLICT".into());
            }
            counts.2 += 1;
        }
        offset += 500;
    }

    // Cold Archive catalog import is part of the User-domain transaction.
    // Payload files are immutable and remain at their existing archive_root paths.
    let archive_tables_exist: bool = sqlx::query_scalar(
        "SELECT COUNT(*)=3 FROM sqlite_master WHERE type='table' \
         AND name IN ('cold_archives','cold_archive_conversations','cold_archive_terms')",
    ).fetch_one(&mut *source_tx).await.map_err(|e| e.to_string())?;
    if archive_tables_exist {
        let mut archive_offset = 0_i64;
        loop {
            let rows = sqlx::query(
                "SELECT id,format_version,codec,relative_path,archive_sha256,payload_sha256, \
                 compressed_size_bytes,uncompressed_size_bytes,record_count,status,created_at \
                 FROM cold_archives ORDER BY id LIMIT 500 OFFSET ?",
            ).bind(archive_offset).fetch_all(&mut *source_tx).await.map_err(|e| e.to_string())?;
            if rows.is_empty() { break; }
            for row in rows {
                let id: String = row.try_get("id").map_err(|e| e.to_string())?;
                let format_version: i64 = row.try_get("format_version").map_err(|e| e.to_string())?;
                let codec: String = row.try_get("codec").map_err(|e| e.to_string())?;
                let relative_path: String = row.try_get("relative_path").map_err(|e| e.to_string())?;
                let archive_sha256: String = row.try_get("archive_sha256").map_err(|e| e.to_string())?;
                let payload_sha256: String = row.try_get("payload_sha256").map_err(|e| e.to_string())?;
                let compressed_size: i64 = row.try_get("compressed_size_bytes").map_err(|e| e.to_string())?;
                let uncompressed_size: i64 = row.try_get("uncompressed_size_bytes").map_err(|e| e.to_string())?;
                let record_count: i64 = row.try_get("record_count").map_err(|e| e.to_string())?;
                let status: String = row.try_get("status").map_err(|e| e.to_string())?;
                let created_at: String = row.try_get("created_at").map_err(|e| e.to_string())?;
                let result = sqlx::query(
                    "INSERT INTO user_domain.cold_archives \
                     (id,format_version,codec,relative_path,archive_sha256,payload_sha256,compressed_size_bytes,uncompressed_size_bytes,record_count,status,created_at) \
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11::timestamptz) \
                     ON CONFLICT(id) DO UPDATE SET format_version=EXCLUDED.format_version,codec=EXCLUDED.codec, \
                     archive_sha256=EXCLUDED.archive_sha256,payload_sha256=EXCLUDED.payload_sha256, \
                     compressed_size_bytes=EXCLUDED.compressed_size_bytes,uncompressed_size_bytes=EXCLUDED.uncompressed_size_bytes, \
                     record_count=EXCLUDED.record_count,status=EXCLUDED.status,created_at=EXCLUDED.created_at \
                     WHERE user_domain.cold_archives.relative_path=EXCLUDED.relative_path",
                ).bind(id).bind(format_version).bind(codec).bind(relative_path).bind(archive_sha256)
                 .bind(payload_sha256).bind(compressed_size).bind(uncompressed_size).bind(record_count)
                 .bind(status).bind(created_at).execute(&mut *tx).await.map_err(|e| e.to_string())?;
                if result.rows_affected() == 0 {
                    return Err("USER_IMPORT_COLD_ARCHIVE_PATH_CONFLICT".into());
                }
            }
            archive_offset += 500;
        }

        let mut archive_offset = 0_i64;
        loop {
            let rows = sqlx::query(
                "SELECT archive_id,conversation_id,title,created_at,updated_at,message_count,restored_at,is_archived \
                 FROM cold_archive_conversations ORDER BY archive_id,conversation_id LIMIT 500 OFFSET ?",
            ).bind(archive_offset).fetch_all(&mut *source_tx).await.map_err(|e| e.to_string())?;
            if rows.is_empty() { break; }
            for row in rows {
                let archive_id: String = row.try_get("archive_id").map_err(|e| e.to_string())?;
                let conversation_id: String = row.try_get("conversation_id").map_err(|e| e.to_string())?;
                let title: String = row.try_get("title").map_err(|e| e.to_string())?;
                let created_at: String = row.try_get("created_at").map_err(|e| e.to_string())?;
                let updated_at: String = row.try_get("updated_at").map_err(|e| e.to_string())?;
                let message_count: i64 = row.try_get("message_count").map_err(|e| e.to_string())?;
                let restored_at: Option<String> = row.try_get("restored_at").map_err(|e| e.to_string())?;
                let is_archived: i64 = row.try_get("is_archived").map_err(|e| e.to_string())?;
                let result = sqlx::query(
                    "INSERT INTO user_domain.cold_archive_conversations \
                     (archive_id,conversation_id,title,created_at,updated_at,message_count,restored_at,is_archived) \
                     VALUES($1,$2,$3,$4,$5,$6,$7::timestamptz,$8) \
                     ON CONFLICT(archive_id,conversation_id) DO UPDATE SET title=EXCLUDED.title, \
                     created_at=EXCLUDED.created_at,updated_at=EXCLUDED.updated_at,message_count=EXCLUDED.message_count, \
                     restored_at=EXCLUDED.restored_at,is_archived=EXCLUDED.is_archived \
                     WHERE user_domain.cold_archive_conversations.conversation_id=EXCLUDED.conversation_id",
                ).bind(archive_id).bind(conversation_id).bind(title).bind(created_at).bind(updated_at)
                 .bind(message_count).bind(restored_at).bind(is_archived != 0)
                 .execute(&mut *tx).await.map_err(|e| e.to_string())?;
                if result.rows_affected() == 0 {
                    return Err("USER_IMPORT_COLD_ARCHIVE_CONVERSATION_CONFLICT".into());
                }
            }
            archive_offset += 500;
        }

        let mut archive_offset = 0_i64;
        loop {
            let rows = sqlx::query(
                "SELECT archive_id,conversation_id,message_id,term \
                 FROM cold_archive_terms ORDER BY archive_id,message_id,term LIMIT 500 OFFSET ?",
            ).bind(archive_offset).fetch_all(&mut *source_tx).await.map_err(|e| e.to_string())?;
            if rows.is_empty() { break; }
            for row in rows {
                let archive_id: String = row.try_get("archive_id").map_err(|e| e.to_string())?;
                let conversation_id: String = row.try_get("conversation_id").map_err(|e| e.to_string())?;
                let message_id: String = row.try_get("message_id").map_err(|e| e.to_string())?;
                let term: String = row.try_get("term").map_err(|e| e.to_string())?;
                sqlx::query(
                    "INSERT INTO user_domain.cold_archive_terms(archive_id,conversation_id,message_id,term) \
                     VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING",
                ).bind(archive_id).bind(conversation_id).bind(message_id).bind(term)
                 .execute(&mut *tx).await.map_err(|e| e.to_string())?;
            }
            archive_offset += 500;
        }
    }

    tx.commit().await.map_err(|error| error.to_string())?;
    source_tx
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    Ok(counts)
}

/// Compare the complete Cold Archive catalog contents, not only table row counts.
/// Timestamps that cross SQLite/PostgreSQL types are normalized to Unix seconds.
pub async fn verify_cold_archive_catalog_parity(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<Vec<String>, String> {
    use sqlx::Row;
    let contracts = [
        (
            "cold_archives",
            "SELECT COALESCE(CAST(id AS TEXT),'<NULL>'),COALESCE(CAST(format_version AS TEXT),'<NULL>'), \
             COALESCE(codec,'<NULL>'),COALESCE(relative_path,'<NULL>'),COALESCE(archive_sha256,'<NULL>'), \
             COALESCE(payload_sha256,'<NULL>'),COALESCE(CAST(compressed_size_bytes AS TEXT),'<NULL>'), \
             COALESCE(CAST(uncompressed_size_bytes AS TEXT),'<NULL>'),COALESCE(CAST(record_count AS TEXT),'<NULL>'), \
             COALESCE(status,'<NULL>') FROM cold_archives ORDER BY id LIMIT 500 OFFSET ?",
            "SELECT COALESCE(id,'<NULL>'),COALESCE(format_version::text,'<NULL>'),COALESCE(codec,'<NULL>'), \
             COALESCE(relative_path,'<NULL>'),COALESCE(archive_sha256,'<NULL>'),COALESCE(payload_sha256,'<NULL>'), \
             COALESCE(compressed_size_bytes::text,'<NULL>'),COALESCE(uncompressed_size_bytes::text,'<NULL>'), \
             COALESCE(record_count::text,'<NULL>'),COALESCE(status,'<NULL>') \
             FROM user_domain.cold_archives ORDER BY id LIMIT 500 OFFSET $1",
        ),
        (
            "cold_archive_conversations",
            "SELECT COALESCE(archive_id,'<NULL>'),COALESCE(conversation_id,'<NULL>'),COALESCE(title,'<NULL>'), \
             COALESCE(created_at,'<NULL>'),COALESCE(updated_at,'<NULL>'),COALESCE(CAST(message_count AS TEXT),'<NULL>'), \
             COALESCE(CAST(strftime('%s',restored_at) AS TEXT),'<NULL>'), \
             CASE WHEN is_archived<>0 THEN 'true' ELSE 'false' END \
             FROM cold_archive_conversations ORDER BY archive_id,conversation_id LIMIT 500 OFFSET ?",
            "SELECT COALESCE(archive_id,'<NULL>'),COALESCE(conversation_id,'<NULL>'),COALESCE(title,'<NULL>'), \
             COALESCE(created_at,'<NULL>'),COALESCE(updated_at,'<NULL>'),COALESCE(message_count::text,'<NULL>'), \
             COALESCE(FLOOR(EXTRACT(EPOCH FROM restored_at))::BIGINT::text,'<NULL>'),is_archived::text \
             FROM user_domain.cold_archive_conversations ORDER BY archive_id,conversation_id LIMIT 500 OFFSET $1",
        ),
        (
            "cold_archive_terms",
            "SELECT COALESCE(archive_id,'<NULL>'),COALESCE(conversation_id,'<NULL>'), \
             COALESCE(message_id,'<NULL>'),COALESCE(term,'<NULL>') \
             FROM cold_archive_terms ORDER BY archive_id,message_id,term LIMIT 500 OFFSET ?",
            "SELECT COALESCE(archive_id,'<NULL>'),COALESCE(conversation_id,'<NULL>'), \
             COALESCE(message_id,'<NULL>'),COALESCE(term,'<NULL>') \
             FROM user_domain.cold_archive_terms ORDER BY archive_id,message_id,term LIMIT 500 OFFSET $1",
        ),
    ];
    let mut report = Vec::new();
    for (table, source_sql, target_sql) in contracts {
        let source_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?)",
        ).bind(table).fetch_one(sqlite).await.map_err(|e| e.to_string())?;
        let mut offset = 0_i64;
        loop {
            let source_rows = if source_exists {
                sqlx::query(source_sql).bind(offset).fetch_all(sqlite).await
                    .map_err(|e| format!("{table} SQLite checksum page: {e}"))?
            } else {
                Vec::new()
            };
            let target_rows = sqlx::query(target_sql).bind(offset).fetch_all(postgres).await
                .map_err(|e| format!("{table} PostgreSQL checksum page: {e}"))?;
            let source_values = source_rows.iter().map(|row| {
                (0..row.columns().len()).map(|index| row.try_get::<String,_>(index).map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>,_>>()
            }).collect::<Result<Vec<_>,_>>()?;
            let target_values = target_rows.iter().map(|row| {
                (0..row.columns().len()).map(|index| row.try_get::<String,_>(index).map_err(|e| e.to_string()))
                    .collect::<Result<Vec<_>,_>>()
            }).collect::<Result<Vec<_>,_>>()?;
            if source_values != target_values {
                return Err(format!("Cold Archive content parity failed for {table} at offset {offset}"));
            }
            if source_rows.len() < 500 { break; }
            offset += 500;
        }
        report.push(format!("{table}: content parity verified"));
    }
    Ok(report)
}

/// Import QueryExecution and RetrievalRun history, including child evidence rows,
/// from the same SQLite snapshot. SQLite remains untouched.
pub async fn import_evidence_from_sqlite(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<(u64, u64, u64, u64), String> {
    use sqlx::Row;
    let mut source = sqlite.begin().await.map_err(|e| e.to_string())?;
    let mut target = postgres.begin().await.map_err(|e| e.to_string())?;
    let mut counts = (0_u64, 0_u64, 0_u64, 0_u64);

    let mut offset = 0_i64;
    loop {
        let rows = sqlx::query(
            "SELECT id,parent_execution_id,schema_version,query_text,normalized_query,planner_version,
             normalizer_version,decomposed,planned_queries_json,project_id,status,outcome_json,message_id,
             created_at,completed_at,retrieval_started_at,retrieval_completed_at,generation_started_at,
             generation_completed_at,review_completed_at,backend_instance_id,owner_instance_id,
             owner_fencing_token,lease_expires_at
             FROM query_executions ORDER BY rowid LIMIT 500 OFFSET ?"
        ).bind(offset).fetch_all(&mut *source).await.map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let parent: Option<String> = row
                .try_get("parent_execution_id")
                .map_err(|e| e.to_string())?;
            let schema: String = row.try_get("schema_version").map_err(|e| e.to_string())?;
            let query: String = row.try_get("query_text").map_err(|e| e.to_string())?;
            let normalized: String = row.try_get("normalized_query").map_err(|e| e.to_string())?;
            let planner: String = row.try_get("planner_version").map_err(|e| e.to_string())?;
            let normalizer: String = row
                .try_get("normalizer_version")
                .map_err(|e| e.to_string())?;
            let decomposed: i64 = row.try_get("decomposed").map_err(|e| e.to_string())?;
            let planned: String = row
                .try_get("planned_queries_json")
                .map_err(|e| e.to_string())?;
            let planned: serde_json::Value = serde_json::from_str(&planned)
                .map_err(|e| format!("invalid planned_queries_json for {id}: {e}"))?;
            let project: Option<String> = row.try_get("project_id").map_err(|e| e.to_string())?;
            let status: String = row.try_get("status").map_err(|e| e.to_string())?;
            let outcome: Option<String> = row.try_get("outcome_json").map_err(|e| e.to_string())?;
            let outcome = outcome
                .map(|v| serde_json::from_str::<serde_json::Value>(&v).map_err(|e| e.to_string()))
                .transpose()?;
            let message: Option<String> = row.try_get("message_id").map_err(|e| e.to_string())?;
            let created: String = row.try_get("created_at").map_err(|e| e.to_string())?;
            let completed: Option<String> =
                row.try_get("completed_at").map_err(|e| e.to_string())?;
            let retrieval_started: Option<String> = row
                .try_get("retrieval_started_at")
                .map_err(|e| e.to_string())?;
            let retrieval_completed: Option<String> = row
                .try_get("retrieval_completed_at")
                .map_err(|e| e.to_string())?;
            let generation_started: Option<String> = row
                .try_get("generation_started_at")
                .map_err(|e| e.to_string())?;
            let generation_completed: Option<String> = row
                .try_get("generation_completed_at")
                .map_err(|e| e.to_string())?;
            let review_completed: Option<String> = row
                .try_get("review_completed_at")
                .map_err(|e| e.to_string())?;
            let backend: Option<String> = row
                .try_get("backend_instance_id")
                .map_err(|e| e.to_string())?;
            let owner: Option<String> = row
                .try_get("owner_instance_id")
                .map_err(|e| e.to_string())?;
            let fencing: i64 = row
                .try_get("owner_fencing_token")
                .map_err(|e| e.to_string())?;
            let lease: Option<String> =
                row.try_get("lease_expires_at").map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO evidence.query_executions
                 (id,parent_execution_id,schema_version,query_text,normalized_query,planner_version,normalizer_version,
                  decomposed,planned_queries_json,project_id,status,outcome_json,message_id,created_at,completed_at,
                  retrieval_started_at,retrieval_completed_at,generation_started_at,generation_completed_at,
                  review_completed_at,backend_instance_id,owner_instance_id,owner_fencing_token,lease_expires_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14::timestamptz,$15::timestamptz,
                  $16::timestamptz,$17::timestamptz,$18::timestamptz,$19::timestamptz,$20::timestamptz,$21,$22,$23,$24::timestamptz)
                 ON CONFLICT(id) DO UPDATE SET parent_execution_id=EXCLUDED.parent_execution_id,
                  schema_version=EXCLUDED.schema_version,query_text=EXCLUDED.query_text,normalized_query=EXCLUDED.normalized_query,
                  planner_version=EXCLUDED.planner_version,normalizer_version=EXCLUDED.normalizer_version,
                  decomposed=EXCLUDED.decomposed,planned_queries_json=EXCLUDED.planned_queries_json,
                  project_id=EXCLUDED.project_id,status=EXCLUDED.status,outcome_json=EXCLUDED.outcome_json,
                  message_id=EXCLUDED.message_id,created_at=EXCLUDED.created_at,completed_at=EXCLUDED.completed_at,
                  retrieval_started_at=EXCLUDED.retrieval_started_at,retrieval_completed_at=EXCLUDED.retrieval_completed_at,
                  generation_started_at=EXCLUDED.generation_started_at,generation_completed_at=EXCLUDED.generation_completed_at,
                  review_completed_at=EXCLUDED.review_completed_at,backend_instance_id=EXCLUDED.backend_instance_id,
                  owner_instance_id=EXCLUDED.owner_instance_id,owner_fencing_token=EXCLUDED.owner_fencing_token,
                  lease_expires_at=EXCLUDED.lease_expires_at",
            ).bind(id).bind(parent).bind(schema).bind(query).bind(normalized).bind(planner).bind(normalizer)
             .bind(decomposed != 0).bind(planned).bind(project).bind(status).bind(outcome).bind(message)
             .bind(created).bind(completed).bind(retrieval_started).bind(retrieval_completed).bind(generation_started)
             .bind(generation_completed).bind(review_completed).bind(backend).bind(owner).bind(fencing).bind(lease)
             .execute(&mut *target).await.map_err(|e| e.to_string())?;
            counts.0 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,parent_execution_id,query_execution_id,schema_version,generation_id,strategy,top_k,
             status,metadata_json,message_id,created_at FROM retrieval_runs ORDER BY rowid LIMIT 500 OFFSET ?"
        ).bind(offset).fetch_all(&mut *source).await.map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let parent: Option<String> = row
                .try_get("parent_execution_id")
                .map_err(|e| e.to_string())?;
            let execution: String = row
                .try_get("query_execution_id")
                .map_err(|e| e.to_string())?;
            let schema: String = row.try_get("schema_version").map_err(|e| e.to_string())?;
            let generation: Option<String> =
                row.try_get("generation_id").map_err(|e| e.to_string())?;
            let strategy: String = row.try_get("strategy").map_err(|e| e.to_string())?;
            let top_k: i64 = row.try_get("top_k").map_err(|e| e.to_string())?;
            let status: String = row.try_get("status").map_err(|e| e.to_string())?;
            let metadata: String = row.try_get("metadata_json").map_err(|e| e.to_string())?;
            let metadata: serde_json::Value = serde_json::from_str(&metadata)
                .map_err(|e| format!("invalid metadata_json for retrieval {id}: {e}"))?;
            let message: Option<String> = row.try_get("message_id").map_err(|e| e.to_string())?;
            let created: String = row.try_get("created_at").map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO evidence.retrieval_runs
                 (id,parent_execution_id,query_execution_id,schema_version,generation_id,strategy,top_k,status,metadata_json,message_id,created_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11::timestamptz)
                 ON CONFLICT(id) DO UPDATE SET parent_execution_id=EXCLUDED.parent_execution_id,
                 query_execution_id=EXCLUDED.query_execution_id,schema_version=EXCLUDED.schema_version,
                 generation_id=EXCLUDED.generation_id,strategy=EXCLUDED.strategy,top_k=EXCLUDED.top_k,
                 status=EXCLUDED.status,metadata_json=EXCLUDED.metadata_json,message_id=EXCLUDED.message_id,
                 created_at=EXCLUDED.created_at",
            ).bind(id).bind(parent).bind(execution).bind(schema).bind(generation).bind(strategy).bind(top_k)
             .bind(status).bind(metadata).bind(message).bind(created).execute(&mut *target).await.map_err(|e| e.to_string())?;
            counts.1 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,retrieval_run_id,query_index,channel,chunk_id,rank,score,distance
             FROM retrieval_channel_hits ORDER BY id LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(&mut *source)
        .await
        .map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: i64 = row.try_get("id").map_err(|e| e.to_string())?;
            let run: String = row.try_get("retrieval_run_id").map_err(|e| e.to_string())?;
            let query_index: i64 = row.try_get("query_index").map_err(|e| e.to_string())?;
            let channel: String = row.try_get("channel").map_err(|e| e.to_string())?;
            let chunk: String = row.try_get("chunk_id").map_err(|e| e.to_string())?;
            let rank: i64 = row.try_get("rank").map_err(|e| e.to_string())?;
            let score: Option<f64> = row.try_get("score").map_err(|e| e.to_string())?;
            let distance: Option<f64> = row.try_get("distance").map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO evidence.retrieval_channel_hits(id,retrieval_run_id,query_index,channel,chunk_id,rank,score,distance)
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(id) DO UPDATE SET
                 retrieval_run_id=EXCLUDED.retrieval_run_id,query_index=EXCLUDED.query_index,channel=EXCLUDED.channel,
                 chunk_id=EXCLUDED.chunk_id,rank=EXCLUDED.rank,score=EXCLUDED.score,distance=EXCLUDED.distance"
            ).bind(id).bind(run).bind(query_index).bind(channel).bind(chunk).bind(rank).bind(score).bind(distance)
             .execute(&mut *target).await.map_err(|e| e.to_string())?;
            counts.2 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,retrieval_run_id,reason,created_at FROM retrieval_fallbacks ORDER BY id LIMIT 500 OFFSET ?"
        ).bind(offset).fetch_all(&mut *source).await.map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: i64 = row.try_get("id").map_err(|e| e.to_string())?;
            let run: String = row.try_get("retrieval_run_id").map_err(|e| e.to_string())?;
            let reason: String = row.try_get("reason").map_err(|e| e.to_string())?;
            let created: String = row.try_get("created_at").map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO evidence.retrieval_fallbacks(id,retrieval_run_id,reason,created_at)
                 VALUES($1,$2,$3,$4::timestamptz) ON CONFLICT(id) DO UPDATE SET
                 retrieval_run_id=EXCLUDED.retrieval_run_id,reason=EXCLUDED.reason,created_at=EXCLUDED.created_at",
            )
            .bind(id)
            .bind(run)
            .bind(reason)
            .bind(created)
            .execute(&mut *target)
            .await
            .map_err(|e| e.to_string())?;
            counts.3 += 1;
        }
        offset += 500;
    }

    target.commit().await.map_err(|e| e.to_string())?;
    source.commit().await.map_err(|e| e.to_string())?;
    Ok(counts)
}

/// Import User-domain rows first, then Evidence history referencing those rows.
/// Each domain commits independently and is replay-safe; if Evidence import fails,
/// rerunning this operation safely replays the User-domain import before Evidence.
pub async fn import_user_and_evidence_from_sqlite(
    sqlite_user: &sqlx::SqlitePool,
    user_pool: &PgPool,
    evidence_pool: &PgPool,
) -> Result<((u64, u64, u64), (u64, u64, u64, u64)), String> {
    let user_counts = import_user_domain_from_sqlite(sqlite_user, user_pool).await?;
    let evidence_counts = import_evidence_from_sqlite(sqlite_user, evidence_pool).await?;
    Ok((user_counts, evidence_counts))
}

/// Read-only identity/count parity check for imported User and Evidence tables.
pub async fn verify_user_and_evidence_identity_parity(
    sqlite: &sqlx::SqlitePool,
    user_pool: &PgPool,
    evidence_pool: &PgPool,
) -> Result<Vec<String>, String> {
    use sqlx::Row;
    let tables = [
        ("conversations", "user_domain", "conversations"),
        ("messages", "user_domain", "messages"),
        ("attachments", "user_domain", "attachments"),
        ("query_executions", "evidence", "query_executions"),
        ("retrieval_runs", "evidence", "retrieval_runs"),
        (
            "retrieval_channel_hits",
            "evidence",
            "retrieval_channel_hits",
        ),
        ("retrieval_fallbacks", "evidence", "retrieval_fallbacks"),
    ];
    let mut report = Vec::with_capacity(tables.len());
    for (source_table, schema, target_table) in tables {
        let source_count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {source_table}"))
            .fetch_one(sqlite)
            .await
            .map_err(|e| format!("{source_table} source count: {e}"))?;
        let target = if schema == "user_domain" {
            user_pool
        } else {
            evidence_pool
        };
        let target_count: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*)::BIGINT FROM {schema}.{target_table}"
        ))
        .fetch_one(target)
        .await
        .map_err(|e| format!("{schema}.{target_table} target count: {e}"))?;
        let mut offset = 0_i64;
        let mut missing = 0_i64;
        loop {
            let rows = sqlx::query(&format!(
                "SELECT CAST(id AS TEXT) AS id FROM {source_table} ORDER BY id LIMIT 500 OFFSET ?"
            ))
            .bind(offset)
            .fetch_all(sqlite)
            .await
            .map_err(|e| format!("{source_table} source identities: {e}"))?;
            if rows.is_empty() {
                break;
            }
            let ids = rows
                .into_iter()
                .map(|row| row.try_get::<String, _>("id").map_err(|e| e.to_string()))
                .collect::<Result<Vec<_>, _>>()?;
            let present: Vec<String> = sqlx::query_scalar(&format!(
                "SELECT id::text FROM {schema}.{target_table} WHERE id::text = ANY($1)"
            ))
            .bind(&ids)
            .fetch_all(target)
            .await
            .map_err(|e| format!("{schema}.{target_table} target identities: {e}"))?;
            missing += ids.len() as i64 - present.len() as i64;
            offset += 500;
        }
        report.push(format!(
            "{schema}.{target_table}: source={source_count}, target={target_count}, missing_source_ids={missing}"
        ));
        if source_count != target_count || missing != 0 {
            return Err(format!("POSTGRES_PARITY_FAILED: {}", report.join("; ")));
        }
    }
    let user_report = verify_user_content_parity(sqlite, user_pool).await?;
    report.extend(user_report);
    let parent_report = verify_evidence_parent_content_parity(sqlite, evidence_pool).await?;
    report.extend(parent_report);
    let child_report = verify_evidence_child_content_parity(sqlite, evidence_pool).await?;
    report.extend(child_report);
    Ok(report)
}

/// Verify complete User-domain row payloads after import, not only row identities.
async fn verify_user_content_parity(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<Vec<String>, String> {
    use sqlx::Row;
    use std::collections::HashMap;

    let mut report = Vec::with_capacity(3);
    let mut offset = 0_i64;
    let mut verified = 0_i64;
    loop {
        let rows = sqlx::query(
            "SELECT id, json_object(
                'project_id', project_id,
                'title', title,
                'is_archived', json(CASE WHEN is_archived != 0 THEN 'true' ELSE 'false' END),
                'created_epoch', CAST(strftime('%s', created_at) AS INTEGER),
                'updated_epoch', CAST(strftime('%s', updated_at) AS INTEGER)
             ) AS payload
             FROM conversations ORDER BY id LIMIT 500 OFFSET ?",
        ).bind(offset).fetch_all(sqlite).await.map_err(|e| format!("conversations source page: {e}"))?;
        if rows.is_empty() { break; }
        let mut ids = Vec::with_capacity(rows.len());
        let mut source = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let raw: String = row.try_get("payload").map_err(|e| e.to_string())?;
            let value: serde_json::Value = serde_json::from_str(&raw).map_err(|e| format!("conversations source JSON id={id}: {e}"))?;
            ids.push(id.clone());
            source.insert(id, value);
        }
        let rows = sqlx::query(
            "SELECT id, jsonb_build_object(
                'project_id', project_id, 'title', title, 'is_archived', is_archived,
                'created_epoch', FLOOR(EXTRACT(EPOCH FROM created_at))::BIGINT,
                'updated_epoch', FLOOR(EXTRACT(EPOCH FROM updated_at))::BIGINT
             ) AS payload FROM user_domain.conversations WHERE id = ANY($1)",
        ).bind(&ids).fetch_all(postgres).await.map_err(|e| format!("conversations target page: {e}"))?;
        let mut target = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let value: serde_json::Value = row.try_get("payload").map_err(|e| format!("conversations target JSON id={id}: {e}"))?;
            target.insert(id, value);
        }
        for (id, expected) in source {
            let actual = target.remove(&id).ok_or_else(|| format!("POSTGRES_CONTENT_PARITY_FAILED: conversations missing id={id}"))?;
            if actual != expected { return Err(format!("POSTGRES_CONTENT_PARITY_FAILED: conversations content mismatch id={id}")); }
            verified += 1;
        }
        offset += 500;
    }
    report.push(format!("user_domain.conversations: content_verified={verified}"));

    offset = 0;
    verified = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id, json_object(
                'conversation_id', conversation_id, 'role', role, 'content', content,
                'evidence_envelope_json', CASE WHEN evidence_envelope_json IS NULL THEN NULL ELSE json(evidence_envelope_json) END,
                'created_epoch', CAST(strftime('%s', created_at) AS INTEGER),
                'sequence_no', ROW_NUMBER() OVER (PARTITION BY conversation_id ORDER BY rowid)
             ) AS payload
             FROM messages ORDER BY id LIMIT 500 OFFSET ?",
        ).bind(offset).fetch_all(sqlite).await.map_err(|e| format!("messages source page: {e}"))?;
        if rows.is_empty() { break; }
        let mut ids = Vec::with_capacity(rows.len());
        let mut source = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let raw: String = row.try_get("payload").map_err(|e| e.to_string())?;
            let value: serde_json::Value = serde_json::from_str(&raw).map_err(|e| format!("messages source JSON id={id}: {e}"))?;
            ids.push(id.clone());
            source.insert(id, value);
        }
        let rows = sqlx::query(
            "SELECT id, jsonb_build_object(
                'conversation_id', conversation_id, 'role', role, 'content', content,
                'evidence_envelope_json', evidence_envelope_json,
                'created_epoch', FLOOR(EXTRACT(EPOCH FROM created_at))::BIGINT,
                'sequence_no', sequence_no
             ) AS payload FROM user_domain.messages WHERE id = ANY($1)",
        ).bind(&ids).fetch_all(postgres).await.map_err(|e| format!("messages target page: {e}"))?;
        let mut target = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let value: serde_json::Value = row.try_get("payload").map_err(|e| format!("messages target JSON id={id}: {e}"))?;
            target.insert(id, value);
        }
        for (id, expected) in source {
            let actual = target.remove(&id).ok_or_else(|| format!("POSTGRES_CONTENT_PARITY_FAILED: messages missing id={id}"))?;
            if actual != expected { return Err(format!("POSTGRES_CONTENT_PARITY_FAILED: messages content mismatch id={id}")); }
            verified += 1;
        }
        offset += 500;
    }
    report.push(format!("user_domain.messages: content_verified={verified}"));

    offset = 0;
    verified = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id, json_object(
                'message_id', message_id, 'filename', filename, 'file_path', file_path,
                'mime_type', mime_type,
                'created_epoch', CAST(strftime('%s', created_at) AS INTEGER)
             ) AS payload
             FROM attachments ORDER BY id LIMIT 500 OFFSET ?",
        ).bind(offset).fetch_all(sqlite).await.map_err(|e| format!("attachments source page: {e}"))?;
        if rows.is_empty() { break; }
        let mut ids = Vec::with_capacity(rows.len());
        let mut source = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let raw: String = row.try_get("payload").map_err(|e| e.to_string())?;
            let value: serde_json::Value = serde_json::from_str(&raw).map_err(|e| format!("attachments source JSON id={id}: {e}"))?;
            ids.push(id.clone());
            source.insert(id, value);
        }
        let rows = sqlx::query(
            "SELECT id, jsonb_build_object(
                'message_id', message_id, 'filename', filename, 'file_path', file_path,
                'mime_type', mime_type, 'created_epoch', FLOOR(EXTRACT(EPOCH FROM created_at))::BIGINT
             ) AS payload FROM user_domain.attachments WHERE id = ANY($1)",
        ).bind(&ids).fetch_all(postgres).await.map_err(|e| format!("attachments target page: {e}"))?;
        let mut target = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let value: serde_json::Value = row.try_get("payload").map_err(|e| format!("attachments target JSON id={id}: {e}"))?;
            target.insert(id, value);
        }
        for (id, expected) in source {
            let actual = target.remove(&id).ok_or_else(|| format!("POSTGRES_CONTENT_PARITY_FAILED: attachments missing id={id}"))?;
            if actual != expected { return Err(format!("POSTGRES_CONTENT_PARITY_FAILED: attachments content mismatch id={id}")); }
            verified += 1;
        }
        offset += 500;
    }
    report.push(format!("user_domain.attachments: content_verified={verified}"));
    Ok(report)
}

/// Verify the complete parent Evidence payloads before an operator-controlled cutover.
/// SQLite timestamps are normalized to Unix seconds and JSON columns are parsed
/// into JSON values so PostgreSQL JSONB formatting does not affect parity.
async fn verify_evidence_parent_content_parity(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<Vec<String>, String> {
    use sqlx::Row;
    use std::collections::HashMap;

    let mut report = Vec::with_capacity(2);
    let mut offset = 0_i64;
    let mut verified = 0_i64;
    loop {
        let rows = sqlx::query(
            "SELECT id, json_object(
                'parent_execution_id', parent_execution_id,
                'schema_version', schema_version,
                'query_text', query_text,
                'normalized_query', normalized_query,
                'planner_version', planner_version,
                'normalizer_version', normalizer_version,
                'decomposed', json(CASE WHEN decomposed != 0 THEN 'true' ELSE 'false' END),
                'planned_queries_json', json(planned_queries_json),
                'project_id', project_id,
                'status', status,
                'outcome_json', CASE WHEN outcome_json IS NULL THEN NULL ELSE json(outcome_json) END,
                'message_id', message_id,
                'created_epoch', CAST(strftime('%s', created_at) AS INTEGER),
                'completed_epoch', CASE WHEN completed_at IS NULL THEN NULL ELSE CAST(strftime('%s', completed_at) AS INTEGER) END,
                'retrieval_started_epoch', CASE WHEN retrieval_started_at IS NULL THEN NULL ELSE CAST(strftime('%s', retrieval_started_at) AS INTEGER) END,
                'retrieval_completed_epoch', CASE WHEN retrieval_completed_at IS NULL THEN NULL ELSE CAST(strftime('%s', retrieval_completed_at) AS INTEGER) END,
                'generation_started_epoch', CASE WHEN generation_started_at IS NULL THEN NULL ELSE CAST(strftime('%s', generation_started_at) AS INTEGER) END,
                'generation_completed_epoch', CASE WHEN generation_completed_at IS NULL THEN NULL ELSE CAST(strftime('%s', generation_completed_at) AS INTEGER) END,
                'review_completed_epoch', CASE WHEN review_completed_at IS NULL THEN NULL ELSE CAST(strftime('%s', review_completed_at) AS INTEGER) END,
                'backend_instance_id', backend_instance_id,
                'owner_instance_id', owner_instance_id,
                'owner_fencing_token', owner_fencing_token,
                'lease_expires_epoch', CASE WHEN lease_expires_at IS NULL THEN NULL ELSE CAST(strftime('%s', lease_expires_at) AS INTEGER) END
             ) AS payload
             FROM query_executions ORDER BY id LIMIT 500 OFFSET ?",
        ).bind(offset).fetch_all(sqlite).await.map_err(|e| format!("query_executions source page: {e}"))?;
        if rows.is_empty() { break; }
        let mut ids = Vec::with_capacity(rows.len());
        let mut source = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let payload: String = row.try_get("payload").map_err(|e| e.to_string())?;
            let value: serde_json::Value = serde_json::from_str(&payload)
                .map_err(|e| format!("query_executions SQLite JSON id={id}: {e}"))?;
            ids.push(id.clone());
            source.insert(id, value);
        }
        let rows = sqlx::query(
            "SELECT id, jsonb_build_object(
                'parent_execution_id', parent_execution_id,
                'schema_version', schema_version,
                'query_text', query_text,
                'normalized_query', normalized_query,
                'planner_version', planner_version,
                'normalizer_version', normalizer_version,
                'decomposed', decomposed,
                'planned_queries_json', planned_queries_json,
                'project_id', project_id,
                'status', status,
                'outcome_json', outcome_json,
                'message_id', message_id,
                'created_epoch', FLOOR(EXTRACT(EPOCH FROM created_at))::BIGINT,
                'completed_epoch', CASE WHEN completed_at IS NULL THEN NULL ELSE FLOOR(EXTRACT(EPOCH FROM completed_at))::BIGINT END,
                'retrieval_started_epoch', CASE WHEN retrieval_started_at IS NULL THEN NULL ELSE FLOOR(EXTRACT(EPOCH FROM retrieval_started_at))::BIGINT END,
                'retrieval_completed_epoch', CASE WHEN retrieval_completed_at IS NULL THEN NULL ELSE FLOOR(EXTRACT(EPOCH FROM retrieval_completed_at))::BIGINT END,
                'generation_started_epoch', CASE WHEN generation_started_at IS NULL THEN NULL ELSE FLOOR(EXTRACT(EPOCH FROM generation_started_at))::BIGINT END,
                'generation_completed_epoch', CASE WHEN generation_completed_at IS NULL THEN NULL ELSE FLOOR(EXTRACT(EPOCH FROM generation_completed_at))::BIGINT END,
                'review_completed_epoch', CASE WHEN review_completed_at IS NULL THEN NULL ELSE FLOOR(EXTRACT(EPOCH FROM review_completed_at))::BIGINT END,
                'backend_instance_id', backend_instance_id,
                'owner_instance_id', owner_instance_id,
                'owner_fencing_token', owner_fencing_token,
                'lease_expires_epoch', CASE WHEN lease_expires_at IS NULL THEN NULL ELSE FLOOR(EXTRACT(EPOCH FROM lease_expires_at))::BIGINT END
             ) AS payload
             FROM evidence.query_executions WHERE id = ANY($1)",
        ).bind(&ids).fetch_all(postgres).await.map_err(|e| format!("query_executions target page: {e}"))?;
        let mut target = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let value: serde_json::Value = row.try_get("payload").map_err(|e| format!("query_executions PostgreSQL JSON id={id}: {e}"))?;
            target.insert(id, value);
        }
        for (id, expected) in source {
            let actual = target.remove(&id).ok_or_else(|| format!("POSTGRES_CONTENT_PARITY_FAILED: query_executions missing id={id}"))?;
            if actual != expected {
                return Err(format!("POSTGRES_CONTENT_PARITY_FAILED: query_executions content mismatch id={id}"));
            }
            verified += 1;
        }
        offset += 500;
    }
    report.push(format!("evidence.query_executions: content_verified={verified}"));

    offset = 0;
    verified = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id, json_object(
                'parent_execution_id', parent_execution_id,
                'query_execution_id', query_execution_id,
                'schema_version', schema_version,
                'generation_id', generation_id,
                'strategy', strategy,
                'top_k', top_k,
                'status', status,
                'metadata_json', json(metadata_json),
                'message_id', message_id,
                'created_epoch', CAST(strftime('%s', created_at) AS INTEGER)
             ) AS payload
             FROM retrieval_runs ORDER BY id LIMIT 500 OFFSET ?",
        ).bind(offset).fetch_all(sqlite).await.map_err(|e| format!("retrieval_runs source page: {e}"))?;
        if rows.is_empty() { break; }
        let mut ids = Vec::with_capacity(rows.len());
        let mut source = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let payload: String = row.try_get("payload").map_err(|e| e.to_string())?;
            let value: serde_json::Value = serde_json::from_str(&payload)
                .map_err(|e| format!("retrieval_runs SQLite JSON id={id}: {e}"))?;
            ids.push(id.clone());
            source.insert(id, value);
        }
        let rows = sqlx::query(
            "SELECT id, jsonb_build_object(
                'parent_execution_id', parent_execution_id,
                'query_execution_id', query_execution_id,
                'schema_version', schema_version,
                'generation_id', generation_id,
                'strategy', strategy,
                'top_k', top_k,
                'status', status,
                'metadata_json', metadata_json,
                'message_id', message_id,
                'created_epoch', FLOOR(EXTRACT(EPOCH FROM created_at))::BIGINT
             ) AS payload
             FROM evidence.retrieval_runs WHERE id = ANY($1)",
        ).bind(&ids).fetch_all(postgres).await.map_err(|e| format!("retrieval_runs target page: {e}"))?;
        let mut target = HashMap::with_capacity(rows.len());
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let value: serde_json::Value = row.try_get("payload").map_err(|e| format!("retrieval_runs PostgreSQL JSON id={id}: {e}"))?;
            target.insert(id, value);
        }
        for (id, expected) in source {
            let actual = target.remove(&id).ok_or_else(|| format!("POSTGRES_CONTENT_PARITY_FAILED: retrieval_runs missing id={id}"))?;
            if actual != expected {
                return Err(format!("POSTGRES_CONTENT_PARITY_FAILED: retrieval_runs content mismatch id={id}"));
            }
            verified += 1;
        }
        offset += 500;
    }
    report.push(format!("evidence.retrieval_runs: content_verified={verified}"));
    Ok(report)
}

/// Verify every Evidence child row's payload, not only its identity.
/// Timestamp values are compared at Unix-second precision to account for
/// SQLite text timestamps and PostgreSQL TIMESTAMPTZ representation.
async fn verify_evidence_child_content_parity(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<Vec<String>, String> {
    use sqlx::Row;
    use std::collections::HashMap;

    let mut report = Vec::with_capacity(2);
    let mut offset = 0_i64;
    let mut verified_hits = 0_i64;
    loop {
        let source_rows = sqlx::query(
            "SELECT id,retrieval_run_id,query_index,channel,chunk_id,rank,score,distance
             FROM retrieval_channel_hits ORDER BY id LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(sqlite)
        .await
        .map_err(|error| format!("retrieval_channel_hits source page: {error}"))?;
        if source_rows.is_empty() {
            break;
        }

        let mut source = Vec::with_capacity(source_rows.len());
        let mut ids = Vec::with_capacity(source_rows.len());
        for row in source_rows {
            let id: i64 = row.try_get("id").map_err(|e| e.to_string())?;
            ids.push(id);
            source.push((
                id,
                row.try_get::<String, _>("retrieval_run_id").map_err(|e| e.to_string())?,
                row.try_get::<i64, _>("query_index").map_err(|e| e.to_string())?,
                row.try_get::<String, _>("channel").map_err(|e| e.to_string())?,
                row.try_get::<String, _>("chunk_id").map_err(|e| e.to_string())?,
                row.try_get::<i64, _>("rank").map_err(|e| e.to_string())?,
                row.try_get::<Option<f64>, _>("score").map_err(|e| e.to_string())?,
                row.try_get::<Option<f64>, _>("distance").map_err(|e| e.to_string())?,
            ));
        }
        let target_rows = sqlx::query(
            "SELECT id,retrieval_run_id,query_index,channel,chunk_id,rank,score,distance
             FROM evidence.retrieval_channel_hits WHERE id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(postgres)
        .await
        .map_err(|error| format!("retrieval_channel_hits target page: {error}"))?;
        let mut target = HashMap::with_capacity(target_rows.len());
        for row in target_rows {
            let id: i64 = row.try_get("id").map_err(|e| e.to_string())?;
            target.insert(id, (
                row.try_get::<String, _>("retrieval_run_id").map_err(|e| e.to_string())?,
                row.try_get::<i32, _>("query_index").map_err(|e| e.to_string())? as i64,
                row.try_get::<String, _>("channel").map_err(|e| e.to_string())?,
                row.try_get::<String, _>("chunk_id").map_err(|e| e.to_string())?,
                row.try_get::<i32, _>("rank").map_err(|e| e.to_string())? as i64,
                row.try_get::<Option<f64>, _>("score").map_err(|e| e.to_string())?,
                row.try_get::<Option<f64>, _>("distance").map_err(|e| e.to_string())?,
            ));
        }
        for (id, run, query_index, channel, chunk, rank, score, distance) in source {
            let actual = target.remove(&id).ok_or_else(|| {
                format!("POSTGRES_CONTENT_PARITY_FAILED: retrieval_channel_hits missing id={id}")
            })?;
            if actual != (run, query_index, channel, chunk, rank, score, distance) {
                return Err(format!(
                    "POSTGRES_CONTENT_PARITY_FAILED: retrieval_channel_hits content mismatch id={id}"
                ));
            }
            verified_hits += 1;
        }
        offset += 500;
    }
    report.push(format!("evidence.retrieval_channel_hits: content_verified={verified_hits}"));

    offset = 0;
    let mut verified_fallbacks = 0_i64;
    loop {
        let source_rows = sqlx::query(
            "SELECT id,retrieval_run_id,reason,CAST(strftime('%s',created_at) AS INTEGER) AS created_epoch
             FROM retrieval_fallbacks ORDER BY id LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(sqlite)
        .await
        .map_err(|error| format!("retrieval_fallbacks source page: {error}"))?;
        if source_rows.is_empty() {
            break;
        }
        let mut source = Vec::with_capacity(source_rows.len());
        let mut ids = Vec::with_capacity(source_rows.len());
        for row in source_rows {
            let id: i64 = row.try_get("id").map_err(|e| e.to_string())?;
            ids.push(id);
            source.push((
                id,
                row.try_get::<String, _>("retrieval_run_id").map_err(|e| e.to_string())?,
                row.try_get::<String, _>("reason").map_err(|e| e.to_string())?,
                row.try_get::<Option<i64>, _>("created_epoch").map_err(|e| e.to_string())?,
            ));
        }
        let target_rows = sqlx::query(
            "SELECT id,retrieval_run_id,reason,FLOOR(EXTRACT(EPOCH FROM created_at))::BIGINT AS created_epoch
             FROM evidence.retrieval_fallbacks WHERE id = ANY($1)",
        )
        .bind(&ids)
        .fetch_all(postgres)
        .await
        .map_err(|error| format!("retrieval_fallbacks target page: {error}"))?;
        let mut target = HashMap::with_capacity(target_rows.len());
        for row in target_rows {
            let id: i64 = row.try_get("id").map_err(|e| e.to_string())?;
            target.insert(id, (
                row.try_get::<String, _>("retrieval_run_id").map_err(|e| e.to_string())?,
                row.try_get::<String, _>("reason").map_err(|e| e.to_string())?,
                row.try_get::<Option<i64>, _>("created_epoch").map_err(|e| e.to_string())?,
            ));
        }
        for (id, run, reason, created_epoch) in source {
            let actual = target.remove(&id).ok_or_else(|| {
                format!("POSTGRES_CONTENT_PARITY_FAILED: retrieval_fallbacks missing id={id}")
            })?;
            if actual != (run, reason, created_epoch) {
                return Err(format!(
                    "POSTGRES_CONTENT_PARITY_FAILED: retrieval_fallbacks content mismatch id={id}"
                ));
            }
            verified_fallbacks += 1;
        }
        offset += 500;
    }
    report.push(format!("evidence.retrieval_fallbacks: content_verified={verified_fallbacks}"));
    Ok(report)
}

/// Import User and Evidence domains, then require identity/count parity before
/// reporting success. This remains an explicit operator-invoked operation.
pub async fn import_and_verify_user_evidence(
    sqlite: &sqlx::SqlitePool,
    user_pool: &PgPool,
    evidence_pool: &PgPool,
) -> Result<((u64, u64, u64), (u64, u64, u64, u64), Vec<String>), String> {
    let imported = import_user_and_evidence_from_sqlite(sqlite, user_pool, evidence_pool).await?;
    let parity = verify_user_and_evidence_identity_parity(sqlite, user_pool, evidence_pool).await?;
    Ok((imported.0, imported.1, parity))
}

/// Atomically link a QueryExecution and its RetrievalRun to a persisted message.
/// Persist an interrupted/failed Evidence execution only while the caller
/// still owns the active fencing token. A stale request cannot overwrite a
/// newer owner's result.
pub async fn pg_fail_query_execution(
    pool: &PgPool,
    id: &str,
    outcome: &serde_json::Value,
    backend_instance_id: &str,
    owner_instance_id: &str,
    token: i64,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE evidence.query_executions
         SET status='failed',outcome_json=$1,planned_queries_json='[]'::jsonb,
             completed_at=now(),lease_expires_at=NULL
         WHERE id=$2 AND status IN ('planned','retrieved')
           AND backend_instance_id=$3 AND owner_instance_id=$4
           AND owner_fencing_token=$5",
    )
    .bind(outcome)
    .bind(id)
    .bind(backend_instance_id)
    .bind(owner_instance_id)
    .bind(token)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 {
        return Ok(false);
    }
    let event_id = format!("query-execution:{id}:failed");
    let payload = serde_json::json!({
        "query_execution_id": id,
        "status": "failed",
        "owner_fencing_token": token
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &event_id,
        "evidence",
        "query_execution",
        id,
        "evidence.query_execution.failed",
        &payload,
        &event_id,
        token,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn pg_update_retrieval_run_metadata(
    pool: &PgPool,
    retrieval_run_id: &str,
    query_execution_id: &str,
    metadata: &serde_json::Value,
) -> Result<bool, String> {
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let updated = sqlx::query(
        "UPDATE evidence.retrieval_runs
         SET metadata_json=$1
         WHERE id=$2 AND query_execution_id=$3",
    )
    .bind(metadata)
    .bind(retrieval_run_id)
    .bind(query_execution_id)
    .execute(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    if updated.rows_affected() != 1 {
        return Ok(false);
    }
    let event_id = format!("retrieval-run:{retrieval_run_id}:metadata-updated");
    let payload = serde_json::json!({
        "retrieval_run_id": retrieval_run_id,
        "query_execution_id": query_execution_id,
        "metadata_revision": "follow_up_v1"
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &event_id,
        "evidence",
        "retrieval_run",
        retrieval_run_id,
        "evidence.retrieval_run.metadata_updated",
        &payload,
        &event_id,
        1,
    )
    .await
    .map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(true)
}

/// Renew a fenced Studio DAG dispatch lease in PostgreSQL.
/// Atomically claim a failed Studio dispatch for checkpointed Agent Run recovery.
pub async fn pg_claim_recovery_agent_dispatch(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    expected_attempt: i64,
    worker_id: &str,
    now_unix: i64,
    lease_seconds: i64,
) -> Result<Option<(i64,String)>,String> {
    if dispatch_id.trim().is_empty() || project_id.trim().is_empty()
        || worker_id.trim().is_empty() || expected_attempt < 1 || lease_seconds <= 0
    {
        return Err("Invalid Agent dispatch recovery claim arguments".to_owned());
    }
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('crai-agent-dag-global-admission',0))")
        .execute(&mut *tx).await.map_err(|e|format!("DAG recovery admission lock failed: {e}"))?;
    let active:i64=sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent.agent_task_dispatches
         WHERE status IN ('claimed','running') AND lease_expires_at_unix >= $1
           AND lease_expires_at_unix < 9223372036854775807"
    ).bind(now_unix).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    if active >= 1 {
        tx.commit().await.map_err(|e|e.to_string())?;
        return Ok(None);
    }
    let owner=format!("{worker_id}:{}",uuid::Uuid::new_v4());
    let row=sqlx::query(
        "UPDATE agent.agent_task_dispatches AS dispatch
         SET status='claimed',attempt=attempt+1,lease_epoch=lease_epoch+1,
             lease_owner=$1,lease_expires_at_unix=$2,updated_at_unix=$3
         WHERE id=$4 AND project_id=$5 AND status='failed'
           AND agent_run_id IS NOT NULL AND attempt=$6 AND attempt<7
           AND retry_after_unix <= $3
           AND EXISTS (
             SELECT 1 FROM agent.project_dag_schedulers scheduler
             WHERE scheduler.project_id=dispatch.project_id AND scheduler.enabled=TRUE
           )
         RETURNING lease_epoch,agent_run_id,attempt",
    ).bind(&owner).bind(now_unix.saturating_add(lease_seconds)).bind(now_unix)
     .bind(dispatch_id).bind(project_id).bind(expected_attempt)
     .fetch_optional(&mut *tx).await.map_err(|e|format!("DAG recovery dispatch claim failed: {e}"))?;
    let result=if let Some(row)=row {
        use sqlx::Row;
        let epoch:i64=row.try_get("lease_epoch").map_err(|e|e.to_string())?;
        let run_id:String=row.try_get("agent_run_id").map_err(|e|e.to_string())?;
        let attempt:i64=row.try_get("attempt").map_err(|e|e.to_string())?;
        let event_id=uuid::Uuid::new_v4().to_string();
        let payload=serde_json::json!({
            "dispatch_id":dispatch_id,"agent_run_id":run_id,
            "attempt":attempt,"lease_epoch":epoch,"lease_owner":owner
        });
        pg_enqueue_domain_outbox(
            &mut tx,&event_id,"agent","agent_task_dispatch",dispatch_id,
            "agent_task.recovery_claimed",&payload,
            &format!("agent_task.recovery_claimed:{dispatch_id}:{epoch}"),epoch
        ).await.map_err(|e|format!("DAG recovery claim Outbox insert failed: {e}"))?;
        Some((epoch,run_id))
    } else { None };
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(result)
}

/// Fenced terminal failure for a newly dispatched Studio DAG task.
pub async fn pg_fail_agent_task_dispatch(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    task_id: &str,
    lease_owner: &str,
    lease_epoch: i64,
    now_unix: i64,
    http_status: u16,
    error_message: &str,
) -> Result<bool,String> {
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let updated=sqlx::query(
        "UPDATE agent.agent_task_dispatches SET status='failed',updated_at_unix=$1,
             retry_after_unix=$1 + LEAST(900,30 * (1::bigint << LEAST(GREATEST(attempt-1,0),5)))
         WHERE id=$2 AND project_id=$3 AND task_id=$4 AND lease_owner=$5 AND lease_epoch=$6
           AND status IN ('claimed','running') AND lease_expires_at_unix >= $1",
    ).bind(now_unix).bind(dispatch_id).bind(project_id).bind(task_id)
     .bind(lease_owner).bind(lease_epoch).execute(&mut *tx).await
     .map_err(|e|format!("DAG dispatch failure update failed: {e}"))?;
    if updated.rows_affected()!=1 {
        tx.commit().await.map_err(|e|e.to_string())?;
        return Ok(false);
    }
    let task_update=sqlx::query(
        "UPDATE agent.project_tasks SET status='failed',updated_at=now()
         WHERE id=$1 AND project_id=$2 AND status='in_progress'",
    ).bind(task_id).bind(project_id).execute(&mut *tx).await
     .map_err(|e|format!("DAG task failure update failed: {e}"))?;
    if task_update.rows_affected()!=1 {
        return Err("TASK_TRANSITION_CONFLICT: Project task was not in the expected in_progress state".to_owned());
    }
    let event_id=uuid::Uuid::new_v4().to_string();
    let payload=serde_json::json!({
        "dispatch_id":dispatch_id,"http_status":http_status,"error":error_message,
        "lease_epoch":lease_epoch
    });
    pg_enqueue_domain_outbox(
        &mut tx,&event_id,"agent","agent_task_dispatch",dispatch_id,
        "agent_task.dispatch_failed",&payload,
        &format!("agent_task.dispatch_failed:{dispatch_id}:{lease_epoch}"),lease_epoch
    ).await.map_err(|e|format!("DAG dispatch failure Outbox insert failed: {e}"))?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(true)
}

/// Fenced terminal failure for a Studio DAG recovery attempt.
pub async fn pg_fail_recovery_agent_dispatch(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    lease_owner: &str,
    lease_epoch: i64,
    now_unix: i64,
    error_message: &str,
) -> Result<bool,String> {
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let updated=sqlx::query(
        "UPDATE agent.agent_task_dispatches
         SET status='failed',lease_expires_at_unix=$1,updated_at_unix=$1,
             retry_after_unix=$1 + LEAST(900,30 * (1::bigint << LEAST(GREATEST(attempt-1,0),5)))
         WHERE id=$2 AND project_id=$3 AND lease_owner=$4 AND lease_epoch=$5
           AND status IN ('claimed','running') AND lease_expires_at_unix >= $1",
    ).bind(now_unix).bind(dispatch_id).bind(project_id).bind(lease_owner).bind(lease_epoch)
     .execute(&mut *tx).await.map_err(|e|format!("DAG recovery dispatch failure update failed: {e}"))?;
    if updated.rows_affected()!=1 {
        tx.commit().await.map_err(|e|e.to_string())?;
        return Ok(false);
    }
    let task_id:Option<String>=sqlx::query_scalar(
        "SELECT task_id FROM agent.agent_task_dispatches WHERE id=$1 AND project_id=$2"
    ).bind(dispatch_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    if let Some(task_id)=task_id {
        sqlx::query(
            "UPDATE agent.project_tasks SET status='failed',updated_at=now()
             WHERE id=$1 AND project_id=$2 AND status='in_progress'"
        ).bind(task_id).bind(project_id).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    let event_id=uuid::Uuid::new_v4().to_string();
    let payload=serde_json::json!({
        "dispatch_id":dispatch_id,"lease_epoch":lease_epoch,"error":error_message
    });
    pg_enqueue_domain_outbox(
        &mut tx,&event_id,"agent","agent_task_dispatch",dispatch_id,
        "agent_task.recovery_failed",&payload,
        &format!("agent_task.recovery_failed:{dispatch_id}:{lease_epoch}"),lease_epoch
    ).await.map_err(|e|format!("DAG recovery failure Outbox insert failed: {e}"))?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(true)
}

pub async fn pg_renew_agent_task_dispatch_lease(
    pool: &PgPool,
    dispatch_id: &str,
    project_id: &str,
    lease_owner: &str,
    lease_epoch: i64,
    now_unix: i64,
    renewed_until_unix: i64,
) -> Result<bool, String> {
    if dispatch_id.trim().is_empty()
        || project_id.trim().is_empty()
        || lease_owner.trim().is_empty()
        || lease_epoch < 1
        || renewed_until_unix < now_unix
    {
        return Err("Invalid Agent Task dispatch lease renewal arguments".to_owned());
    }
    let updated = sqlx::query(
        "UPDATE agent.agent_task_dispatches
         SET lease_expires_at_unix=GREATEST(lease_expires_at_unix,$1),
             updated_at_unix=$2
         WHERE id=$3 AND project_id=$4
           AND status IN ('claimed','running')
           AND lease_owner=$5 AND lease_epoch=$6
           AND lease_expires_at_unix >= $2",
    )
    .bind(renewed_until_unix)
    .bind(now_unix)
    .bind(dispatch_id)
    .bind(project_id)
    .bind(lease_owner)
    .bind(lease_epoch)
    .execute(pool)
    .await
    .map_err(|error| format!("PostgreSQL Agent Task dispatch lease renewal failed: {error}"))?;
    Ok(updated.rows_affected() == 1)
}

pub async fn pg_link_execution_records_to_message(
    pool: &PgPool,
    message_id: &str,
    query_execution_id: &str,
    retrieval_run_id: &str,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM evidence.retrieval_runs WHERE id=$1 AND query_execution_id=$2)"
    ).bind(retrieval_run_id).bind(query_execution_id).fetch_one(&mut *tx).await?;
    if !exists {
        return Ok(false);
    }
    let query_rows = sqlx::query(
        "UPDATE evidence.query_executions SET message_id=$1 WHERE id=$2 AND (message_id IS NULL OR message_id=$1)"
    ).bind(message_id).bind(query_execution_id).execute(&mut *tx).await?.rows_affected();
    if query_rows != 1 {
        return Ok(false);
    }
    let retrieval_rows = sqlx::query(
        "UPDATE evidence.retrieval_runs SET message_id=$1 WHERE id=$2 AND query_execution_id=$3 AND (message_id IS NULL OR message_id=$1)"
    ).bind(message_id).bind(retrieval_run_id).bind(query_execution_id).execute(&mut *tx).await?.rows_affected();
    if retrieval_rows != 1 {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

/// A message supplied to the atomic User-domain conversation save operation.
#[derive(Debug, Clone, PartialEq)]
pub struct PgSaveMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub evidence_envelope_json: Option<serde_json::Value>,
}

/// Persist a conversation and its supplied messages in one PostgreSQL transaction.
///
/// Existing conversation ownership is immutable. Message IDs are globally unique
/// and cannot be reassigned to another conversation. Messages omitted from the
/// input are retained, matching the current SQLite save contract.
pub async fn pg_save_conversation_with_evidence(
    pool: &PgPool,
    conversation: &PgConversation,
    messages: &[PgSaveMessage],
    evidence_links: &[(String, String, String)],
) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let conversation_write = sqlx::query(
        r#"INSERT INTO user_domain.conversations
           (id,project_id,title,is_archived)
           VALUES ($1,$2,$3,$4)
           ON CONFLICT (id) DO UPDATE SET
             title=EXCLUDED.title,
             is_archived=EXCLUDED.is_archived,
             updated_at=now()
           WHERE user_domain.conversations.project_id
                 IS NOT DISTINCT FROM EXCLUDED.project_id"#,
    )
    .bind(&conversation.id)
    .bind(&conversation.project_id)
    .bind(&conversation.title)
    .bind(conversation.is_archived)
    .execute(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    if conversation_write.rows_affected() != 1 {
        return Err(
            "CONVERSATION_PROJECT_CONFLICT: conversation ownership cannot be reassigned".into(),
        );
    }

    // Serialize message sequence allocation per conversation.
    sqlx::query("SELECT id FROM user_domain.conversations WHERE id=$1 FOR UPDATE")
        .bind(&conversation.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
    let sequence_base: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sequence_no),0) FROM user_domain.messages WHERE conversation_id=$1",
    )
    .bind(&conversation.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    for (index, message) in messages.iter().enumerate() {
        let sequence_no = sequence_base
            .checked_add(
                i64::try_from(index + 1).map_err(|_| "MESSAGE_SEQUENCE_OVERFLOW".to_owned())?,
            )
            .ok_or_else(|| "MESSAGE_SEQUENCE_OVERFLOW".to_owned())?;
        let write = sqlx::query(
            r#"INSERT INTO user_domain.messages
               (id,conversation_id,role,content,evidence_envelope_json,sequence_no)
               VALUES ($1,$2,$3,$4,$5,$6)
               ON CONFLICT (id) DO UPDATE SET
                 role=EXCLUDED.role,
                 content=EXCLUDED.content,
                 evidence_envelope_json=EXCLUDED.evidence_envelope_json,
                 sequence_no=EXCLUDED.sequence_no
               WHERE user_domain.messages.conversation_id=EXCLUDED.conversation_id"#,
        )
        .bind(&message.id)
        .bind(&conversation.id)
        .bind(&message.role)
        .bind(&message.content)
        .bind(&message.evidence_envelope_json)
        .bind(sequence_no)
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
        if write.rows_affected() == 0 {
            return Err(
                "MESSAGE_OWNER_CONFLICT: message ID belongs to another conversation".into(),
            );
        }
    }

    for (message_id, query_execution_id, retrieval_run_id) in evidence_links {
        let query_link=sqlx::query(
            "UPDATE evidence.query_executions SET message_id=$1 WHERE id=$2 AND (message_id IS NULL OR message_id=$1)"
        ).bind(message_id).bind(query_execution_id).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if query_link.rows_affected() != 1 {
            return Err("EVIDENCE_LINK_CONFLICT: QueryExecution is missing or already linked to another message".into());
        }
        let retrieval_link=sqlx::query(
            "UPDATE evidence.retrieval_runs SET message_id=$1 WHERE id=$2 AND query_execution_id=$3 AND (message_id IS NULL OR message_id=$1)"
        ).bind(message_id).bind(retrieval_run_id).bind(query_execution_id).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if retrieval_link.rows_affected() != 1 {
            return Err("EVIDENCE_LINK_CONFLICT: RetrievalRun is missing, mismatched, or already linked to another message".into());
        }
    }
    let event_id=uuid::Uuid::new_v4().to_string();
    let payload=serde_json::json!({
        "conversation_id":conversation.id,
        "project_id":conversation.project_id,
        "title":conversation.title,
        "is_archived":conversation.is_archived,
        "message_count":messages.len(),
        "evidence_link_count":evidence_links.len()
    });
    pg_enqueue_domain_outbox(
        &mut tx,&event_id,"user","conversation",&conversation.id,
        "user.conversation.saved",&payload,&event_id,chrono::Utc::now().timestamp()
    ).await.map_err(|error|error.to_string())?;
    tx.commit().await.map_err(|error| error.to_string())
}

pub async fn pg_save_conversation(
    pool: &PgPool,
    conversation: &PgConversation,
    messages: &[PgSaveMessage],
) -> Result<(), String> {
    pg_save_conversation_with_evidence(pool, conversation, messages, &[]).await
}

/// Archive-only User-domain listing. Ordering matches the SQLite archive API.
pub async fn pg_list_archives(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<(PgConversation, i64)>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT c.id,c.project_id,c.title,c.is_archived,
                  (SELECT COUNT(*)::BIGINT FROM user_domain.messages m
                   WHERE m.conversation_id=c.id) AS message_count
           FROM user_domain.conversations c
           WHERE c.is_archived=TRUE
           ORDER BY c.updated_at DESC,c.id
           LIMIT $1"#,
    )
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok((
                PgConversation {
                    id: row.try_get("id")?,
                    project_id: row.try_get("project_id")?,
                    title: row.try_get("title")?,
                    is_archived: row.try_get("is_archived")?,
                },
                row.try_get("message_count")?,
            ))
        })
        .collect()
}

/// Delete a personal conversation only. Project-owned conversations are protected.
pub async fn pg_delete_personal_conversation(pool:&PgPool,id:&str)->Result<bool,sqlx::Error>{
    let mut tx=pool.begin().await?;
    let result=sqlx::query(
        "DELETE FROM user_domain.conversations WHERE id=$1 AND project_id IS NULL"
    ).bind(id).execute(&mut *tx).await?;
    let changed=result.rows_affected()==1;
    if changed{
        let event_id=uuid::Uuid::new_v4().to_string();
        let payload=serde_json::json!({"conversation_id":id,"scope":"personal"});
        pg_enqueue_domain_outbox(
            &mut tx,&event_id,"user","conversation",id,
            "user.conversation.deleted",&payload,&event_id,chrono::Utc::now().timestamp()
        ).await?;
    }
    tx.commit().await?;
    Ok(changed)
}
pub async fn pg_restore_conversation(pool:&PgPool,id:&str)->Result<bool,sqlx::Error>{
    pg_set_conversation_archived(pool,id,false).await
}
pub async fn pg_delete_personal_archive(pool:&PgPool,id:&str)->Result<bool,sqlx::Error>{
    let mut tx=pool.begin().await?;
    let result=sqlx::query(
        "DELETE FROM user_domain.conversations
         WHERE id=$1 AND project_id IS NULL AND is_archived=TRUE"
    ).bind(id).execute(&mut *tx).await?;
    let changed=result.rows_affected()==1;
    if changed{
        let event_id=uuid::Uuid::new_v4().to_string();
        let payload=serde_json::json!({"conversation_id":id,"scope":"personal","archived":true});
        pg_enqueue_domain_outbox(
            &mut tx,&event_id,"user","conversation",id,
            "user.conversation.archive_deleted",&payload,&event_id,chrono::Utc::now().timestamp()
        ).await?;
    }
    tx.commit().await?;
    Ok(changed)
}
pub async fn pg_get_message(pool: &PgPool, id: &str) -> Result<Option<PgMessage>, sqlx::Error> {
    use sqlx::Row;
    let row = sqlx::query(
        r#"SELECT id,conversation_id,role,content,evidence_envelope_json
           FROM user_domain.messages WHERE id=$1"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        Ok(PgMessage {
            id: row.try_get("id")?,
            conversation_id: row.try_get("conversation_id")?,
            role: row.try_get("role")?,
            content: row.try_get("content")?,
            evidence_envelope_json: row.try_get("evidence_envelope_json")?,
        })
    })
    .transpose()
}

/// Lossless SQLite runtime value representation used by the PostgreSQL importer.
/// SQLite affinity is not a runtime type: each cell is decoded from its actual
/// storage class so NUMERIC columns do not silently coerce text or blobs.
#[derive(Debug, Clone, PartialEq)]
pub enum SqliteCell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqliteCell {
    pub fn from_row(row: &sqlx::sqlite::SqliteRow, index: usize) -> Result<Self, sqlx::Error> {
        use sqlx::ValueRef;
        let value = row.try_get_raw(index)?;
        if value.is_null() {
            return Ok(Self::Null);
        }
        match value.type_info().name().to_ascii_uppercase().as_str() {
            "INTEGER" => Ok(Self::Integer(row.try_get(index)?)),
            "REAL" => Ok(Self::Real(row.try_get(index)?)),
            "TEXT" => Ok(Self::Text(row.try_get(index)?)),
            "BLOB" => Ok(Self::Blob(row.try_get(index)?)),
            other => Err(sqlx::Error::Decode(
                format!("unsupported SQLite runtime storage class: {other}").into(),
            )),
        }
    }

    /// Stable, type-tagged bytes for deterministic batch hashing.
    pub fn append_canonical_bytes(&self, output: &mut Vec<u8>) {
        match self {
            Self::Null => output.push(0),
            Self::Integer(value) => {
                output.push(1);
                output.extend_from_slice(&value.to_be_bytes());
            }
            Self::Real(value) => {
                output.push(2);
                output.extend_from_slice(&value.to_bits().to_be_bytes());
            }
            Self::Text(value) => {
                output.push(3);
                let bytes = value.as_bytes();
                output.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
                output.extend_from_slice(bytes);
            }
            Self::Blob(value) => {
                output.push(4);
                output.extend_from_slice(&(value.len() as u64).to_be_bytes());
                output.extend_from_slice(value);
            }
        }
    }
}

/// SHA-256 over ordered, type-tagged SQLite rows. Each row is length-prefixed
/// and each cell carries a storage-class tag to avoid ambiguous concatenation.
pub fn sqlite_rows_checksum(rows: &[Vec<SqliteCell>]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"CRAI-SQLITE-ROWS-V1");
    hasher.update((rows.len() as u64).to_be_bytes());
    for row in rows {
        hasher.update((row.len() as u64).to_be_bytes());
        let mut encoded = Vec::new();
        for cell in row {
            cell.append_canonical_bytes(&mut encoded);
        }
        hasher.update((encoded.len() as u64).to_be_bytes());
        hasher.update(encoded);
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod sqlite_import_value_tests {
    use super::{sqlite_rows_checksum, SqliteCell};

    #[test]
    fn canonical_checksum_preserves_storage_class_and_boundaries() {
        let text = vec![vec![SqliteCell::Text("12".to_owned())]];
        let integer = vec![vec![SqliteCell::Integer(12)]];
        let split = vec![vec![
            SqliteCell::Text("1".to_owned()),
            SqliteCell::Text("2".to_owned()),
        ]];
        assert_ne!(sqlite_rows_checksum(&text), sqlite_rows_checksum(&integer));
        assert_ne!(sqlite_rows_checksum(&text), sqlite_rows_checksum(&split));
    }

    #[test]
    fn canonical_checksum_is_stable_for_identical_ordered_rows() {
        let rows = vec![
            vec![SqliteCell::Integer(7), SqliteCell::Null],
            vec![SqliteCell::Blob(vec![0, 1, 2]), SqliteCell::Real(1.5)],
        ];
        assert_eq!(sqlite_rows_checksum(&rows), sqlite_rows_checksum(&rows));
    }
}

/// Insert one typed SQLite batch into a reviewed PostgreSQL target table.
/// Identifiers are quoted by SQLx's PostgreSQL identifier builder. Values are
/// always bound parameters. Conflict updates make replay of a committed source
/// batch idempotent when the declared primary key is stable.
pub async fn write_typed_import_batch(
    pool: &PgPool,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
    rows: &[Vec<SqliteCell>],
) -> Result<u64, Box<dyn std::error::Error>> {
    use sqlx::QueryBuilder;

    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !ALLOWED_SCHEMAS.contains(&target_schema) {
        return Err(format!("unsupported target schema: {target_schema}").into());
    }
    if target_table.trim().is_empty() || columns.is_empty() || primary_key_columns.is_empty() {
        return Err("target table, columns, and primary key are required".into());
    }
    if rows.is_empty() {
        return Ok(0);
    }
    if columns.iter().any(|column| column.trim().is_empty())
        || primary_key_columns.iter().any(|key| !columns.contains(key))
    {
        return Err("invalid column or primary-key contract".into());
    }
    if rows.iter().any(|row| row.len() != columns.len()) {
        return Err("typed import row width does not match target column count".into());
    }
    if columns.len() > 60000 || rows.len().saturating_mul(columns.len()) > 60000 {
        return Err(
            "batch exceeds the conservative PostgreSQL bind-parameter budget; split the batch"
                .into(),
        );
    }
    let mut unique_columns = std::collections::HashSet::new();
    if columns.iter().any(|column| !unique_columns.insert(column)) {
        return Err("duplicate target column in import contract".into());
    }
    let mut unique_keys = std::collections::HashSet::new();
    if primary_key_columns
        .iter()
        .any(|key| !unique_keys.insert(key))
    {
        return Err("duplicate primary-key column in import contract".into());
    }

    let mut builder = QueryBuilder::<sqlx::Postgres>::new("INSERT INTO ");
    builder
        .push('"')
        .push(target_schema.replace('"', "\"\""))
        .push('"');
    builder
        .push(".")
        .push('"')
        .push(target_table.replace('"', "\"\""))
        .push('"');
    builder.push(" (");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder
            .push('"')
            .push(column.replace('"', "\"\""))
            .push('"');
    }
    builder.push(") VALUES ");

    builder.push_values(rows, |mut tuple, row| {
        for (index, cell) in row.iter().enumerate() {
            if index > 0 {
                tuple.push(", ");
            }
            match cell {
                SqliteCell::Null => {
                    tuple.push_bind(Option::<String>::None);
                }
                SqliteCell::Integer(value) => {
                    tuple.push_bind(*value);
                }
                SqliteCell::Real(value) => {
                    tuple.push_bind(*value);
                }
                SqliteCell::Text(value) => {
                    tuple.push_bind(value);
                }
                SqliteCell::Blob(value) => {
                    tuple.push_bind(value);
                }
            }
        }
    });

    builder.push(" ON CONFLICT (");
    for (index, key) in primary_key_columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push('"').push(key.replace('"', "\"\"")).push('"');
    }
    builder.push(") ");
    let updates = columns
        .iter()
        .filter(|column| !primary_key_columns.contains(column))
        .collect::<Vec<_>>();
    if updates.is_empty() {
        builder.push("DO NOTHING");
    } else {
        builder.push("DO UPDATE SET ");
        for (index, column) in updates.iter().enumerate() {
            if index > 0 {
                builder.push(", ");
            }
            builder
                .push('"')
                .push(column.replace('"', "\"\""))
                .push('"');
            builder.push(" = EXCLUDED.");
            builder
                .push('"')
                .push(column.replace('"', "\"\""))
                .push('"');
        }
    }

    let result = builder.build().execute(pool).await?;
    Ok(result.rows_affected())
}

/// Read a bounded SQLite batch in deterministic primary-key order.
/// Composite keys use a lexicographic seek predicate, avoiding OFFSET scans.
pub async fn fetch_sqlite_keyset_batch(
    pool: &sqlx::SqlitePool,
    source_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
    after_key: Option<&[SqliteCell]>,
    batch_size: usize,
) -> Result<Vec<Vec<SqliteCell>>, Box<dyn std::error::Error>> {
    use sqlx::QueryBuilder;

    if source_table.trim().is_empty() || columns.is_empty() || primary_key_columns.is_empty() {
        return Err("source table, selected columns, and primary key are required".into());
    }
    if batch_size == 0 || batch_size > 1000 {
        return Err("batch size must be between 1 and 1000".into());
    }
    if columns.iter().any(|column| column.trim().is_empty())
        || primary_key_columns.iter().any(|key| !columns.contains(key))
    {
        return Err("invalid SQLite column or primary-key contract".into());
    }
    if let Some(cursor) = after_key {
        if cursor.len() != primary_key_columns.len()
            || cursor.iter().any(|cell| matches!(cell, SqliteCell::Null))
        {
            return Err(
                "keyset cursor must contain one non-NULL value per primary-key column".into(),
            );
        }
    }

    let quote = |identifier: &str| format!("\"{}\"", identifier.replace('"', "\"\""));
    let mut builder = QueryBuilder::<sqlx::Sqlite>::new("SELECT ");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push(quote(column));
    }
    builder.push(" FROM ").push(quote(source_table));

    if let Some(cursor) = after_key {
        builder.push(" WHERE ");
        for key_index in 0..primary_key_columns.len() {
            if key_index > 0 {
                builder.push(" OR ");
            }
            builder.push("(");
            for equal_index in 0..key_index {
                if equal_index > 0 {
                    builder.push(" AND ");
                }
                builder
                    .push(quote(&primary_key_columns[equal_index]))
                    .push(" = ");
                push_sqlite_cell(&mut builder, &cursor[equal_index]);
            }
            if key_index > 0 {
                builder.push(" AND ");
            }
            builder
                .push(quote(&primary_key_columns[key_index]))
                .push(" > ");
            push_sqlite_cell(&mut builder, &cursor[key_index]);
            builder.push(")");
        }
    }

    builder.push(" ORDER BY ");
    for (index, key) in primary_key_columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push(quote(key)).push(" ASC");
    }
    builder.push(" LIMIT ").push_bind(batch_size as i64);

    let rows = builder.build().fetch_all(pool).await?;
    let mut batch = Vec::with_capacity(rows.len());
    for row in rows {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            values.push(SqliteCell::from_row(&row, index)?);
        }
        batch.push(values);
    }
    Ok(batch)
}

fn push_sqlite_cell<'args>(
    builder: &mut sqlx::QueryBuilder<'args, sqlx::Sqlite>,
    cell: &'args SqliteCell,
) {
    match cell {
        SqliteCell::Null => {
            builder.push_bind(Option::<String>::None);
        }
        SqliteCell::Integer(value) => {
            builder.push_bind(*value);
        }
        SqliteCell::Real(value) => {
            builder.push_bind(*value);
        }
        SqliteCell::Text(value) => {
            builder.push_bind(value);
        }
        SqliteCell::Blob(value) => {
            builder.push_bind(value);
        }
    }
}

/// Finalize a fully imported table. The state transition is guarded, then
/// structural and ledger parity evidence is recorded before completion.
pub async fn finalize_reviewed_sqlite_table_import(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    migration_key: &str,
    expected_foreign_key_count: usize,
) -> Result<bool, Box<dyn std::error::Error>> {
    use sqlx::Row;
    let row = sqlx::query(
        "SELECT source_table,target_schema,target_table,status FROM runtime.migration_table_runs WHERE migration_key=$1",
    ).bind(migration_key).fetch_one(postgres).await?;
    let source_table: String = row.try_get("source_table")?;
    let target_schema: String = row.try_get("target_schema")?;
    let target_table: String = row.try_get("target_table")?;
    let status: String = row.try_get("status")?;
    if status == "running" && !begin_import_validation(postgres, migration_key).await? {
        return Ok(false);
    }
    validate_import_table_structure(
        sqlite,
        postgres,
        migration_key,
        &source_table,
        &target_schema,
        &target_table,
        expected_foreign_key_count,
    )
    .await?;
    let source_database: String = sqlx::query_scalar(
        "SELECT source_database FROM runtime.migration_table_runs WHERE migration_key=$1",
    )
    .bind(migration_key)
    .fetch_one(postgres)
    .await?;
    let fk_mapping_passed = validate_import_foreign_key_mappings(
        sqlite,
        postgres,
        migration_key,
        &source_database,
        &source_table,
        &target_schema,
        &target_table,
    )
    .await?;
    if !fk_mapping_passed {
        return Ok(false);
    }
    complete_table_import(postgres, migration_key)
        .await
        .map_err(Into::into)
}

/// Durable cursor and counters loaded before resuming a table import.
#[derive(Debug, Clone)]
pub struct ImportCheckpoint {
    pub migration_key: String,
    pub source_database: String,
    pub source_table: String,
    pub target_schema: String,
    pub target_table: String,
    pub source_fingerprint: String,
    pub status: String,
    pub rows_read: i64,
    pub rows_written: i64,
    pub last_source_key: Option<serde_json::Value>,
    pub next_batch_number: i64,
}

/// Load a migration checkpoint and refuse to resume against a changed SQLite
/// schema contract. Completed/blocked/failed runs are returned to the caller
/// without silently changing their state.
pub async fn load_import_checkpoint(
    pool: &PgPool,
    migration_key: &str,
    expected_source_fingerprint: &str,
) -> Result<ImportCheckpoint, Box<dyn std::error::Error>> {
    use sqlx::Row;
    if migration_key.trim().is_empty() || expected_source_fingerprint.trim().is_empty() {
        return Err("migration key and source fingerprint are required".into());
    }
    let row = sqlx::query(
        r#"SELECT migration_key, source_database, source_table, target_schema,
                  target_table, source_fingerprint, status, rows_read, rows_written,
                  last_source_key
           FROM runtime.migration_table_runs
           WHERE migration_key=$1"#,
    )
    .bind(migration_key)
    .fetch_one(pool)
    .await?;
    let source_fingerprint: String = row.try_get("source_fingerprint")?;
    if source_fingerprint != expected_source_fingerprint {
        return Err("SQLite source schema fingerprint changed; import resume is blocked".into());
    }
    let next_batch_number: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(batch_number),0)+1 FROM runtime.migration_batch_ledger WHERE migration_key=$1",
    )
    .bind(migration_key)
    .fetch_one(pool)
    .await?;
    Ok(ImportCheckpoint {
        migration_key: row.try_get("migration_key")?,
        source_database: row.try_get("source_database")?,
        source_table: row.try_get("source_table")?,
        target_schema: row.try_get("target_schema")?,
        target_table: row.try_get("target_table")?,
        source_fingerprint,
        status: row.try_get("status")?,
        rows_read: row.try_get("rows_read")?,
        rows_written: row.try_get("rows_written")?,
        last_source_key: row
            .try_get::<Option<sqlx::types::Json<serde_json::Value>>, _>("last_source_key")?
            .map(|value| value.0),
        next_batch_number,
    })
}

/// Extract a composite cursor from the final row in a batch. The caller must
/// pass the selected-column layout and reviewed PK order from the source catalog.
pub fn sqlite_batch_last_key(
    rows: &[Vec<SqliteCell>],
    columns: &[String],
    primary_key_columns: &[String],
) -> Result<Option<Vec<SqliteCell>>, Box<dyn std::error::Error>> {
    if rows.is_empty() {
        return Ok(None);
    }
    let last = rows.last().expect("non-empty rows checked");
    let mut key = Vec::with_capacity(primary_key_columns.len());
    for column in primary_key_columns {
        let index = columns
            .iter()
            .position(|candidate| candidate == column)
            .ok_or_else(|| format!("primary-key column missing from selected columns: {column}"))?;
        let value = last
            .get(index)
            .ok_or_else(|| format!("row is missing selected column index {index}"))?;
        if matches!(value, SqliteCell::Null) {
            return Err(format!("primary-key column {column} contains NULL").into());
        }
        key.push(value.clone());
    }
    Ok(Some(key))
}

/// Encode a cursor as JSON for the durable checkpoint ledger without losing
/// SQLite storage-class distinctions.
pub fn sqlite_key_to_json(key: &[SqliteCell]) -> serde_json::Value {
    serde_json::Value::Array(
        key.iter()
            .map(|cell| match cell {
                SqliteCell::Null => serde_json::json!({"type":"null"}),
                SqliteCell::Integer(value) => serde_json::json!({"type":"integer","value":value}),
                SqliteCell::Real(value) => {
                    serde_json::json!({"type":"real","bits":value.to_bits()})
                }
                SqliteCell::Text(value) => serde_json::json!({"type":"text","value":value}),
                SqliteCell::Blob(value) => {
                    serde_json::json!({"type":"blob","hex":hex::encode(value)})
                }
            })
            .collect(),
    )
}

/// Read back exactly the rows addressed by the source batch primary keys.
/// The returned order follows the supplied key order, so canonical checksums
/// compare source and persisted target rows without depending on heap order.
pub async fn fetch_postgres_rows_by_source_keys(
    pool: &PgPool,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
    source_rows: &[Vec<SqliteCell>],
) -> Result<Vec<Vec<SqliteCell>>, Box<dyn std::error::Error>> {
    use sqlx::{QueryBuilder, Row, TypeInfo, ValueRef};
    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !ALLOWED_SCHEMAS.contains(&target_schema)
        || target_table.trim().is_empty()
        || columns.is_empty()
        || primary_key_columns.is_empty()
        || source_rows.iter().any(|row| row.len() != columns.len())
        || primary_key_columns.iter().any(|key| !columns.contains(key))
    {
        return Err("invalid PostgreSQL target readback contract".into());
    }
    if source_rows.is_empty() {
        return Ok(Vec::new());
    }
    if source_rows.len().saturating_mul(primary_key_columns.len()) > 60000 {
        return Err(
            "target readback exceeds the conservative PostgreSQL bind-parameter budget".into(),
        );
    }
    let key_indexes = primary_key_columns
        .iter()
        .map(|key| {
            columns
                .iter()
                .position(|column| column == key)
                .ok_or_else(|| format!("primary-key column missing: {key}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let quote = |value: &str| format!("\"{}\"", value.replace('"', "\"\""));
    let mut builder = QueryBuilder::<sqlx::Postgres>::new("SELECT ");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push(quote(column));
    }
    builder
        .push(" FROM ")
        .push(quote(target_schema))
        .push(".")
        .push(quote(target_table));
    builder.push(" WHERE ");
    for (row_index, row) in source_rows.iter().enumerate() {
        if row_index > 0 {
            builder.push(" OR ");
        }
        builder.push("(");
        for (key_index, column_index) in key_indexes.iter().enumerate() {
            if key_index > 0 {
                builder.push(" AND ");
            }
            builder.push(quote(&columns[*column_index])).push(" = ");
            match &row[*column_index] {
                SqliteCell::Null => {
                    return Err("NULL primary keys cannot be used for target readback".into())
                }
                SqliteCell::Integer(value) => {
                    builder.push_bind(*value);
                }
                SqliteCell::Real(value) => {
                    builder.push_bind(*value);
                }
                SqliteCell::Text(value) => {
                    builder.push_bind(value);
                }
                SqliteCell::Blob(value) => {
                    builder.push_bind(value);
                }
            }
        }
        builder.push(")");
    }
    let mut rows = builder.build().fetch_all(pool).await?;
    let mut decoded = Vec::with_capacity(rows.len());
    for row in rows.drain(..) {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            let raw = row.try_get_raw(index)?;
            if raw.is_null() {
                values.push(SqliteCell::Null);
                continue;
            }
            let kind = raw.type_info().name().to_ascii_lowercase();
            let cell = match kind.as_str() {
                "int2" | "int4" | "int8" => SqliteCell::Integer(row.try_get::<i64, _>(index)?),
                "float4" => SqliteCell::Real(row.try_get::<f32, _>(index)? as f64),
                "float8" | "numeric" => {
                    if kind == "numeric" {
                        return Err("NUMERIC target values require an explicit reviewed canonical conversion".into());
                    }
                    SqliteCell::Real(row.try_get::<f64, _>(index)?)
                }
                "text" | "varchar" | "bpchar" | "name" => SqliteCell::Text(row.try_get(index)?),
                "bytea" => SqliteCell::Blob(row.try_get(index)?),
                other => {
                    return Err(
                        format!("unsupported PostgreSQL target storage type: {other}").into(),
                    )
                }
            };
            values.push(cell);
        }
        decoded.push(values);
    }

    // Reorder by source key order. A missing or duplicate key is a hard parity failure.
    let mut ordered = Vec::with_capacity(source_rows.len());
    for source in source_rows {
        let matching = decoded
            .iter()
            .filter(|target| {
                key_indexes
                    .iter()
                    .all(|index| target[*index] == source[*index])
            })
            .collect::<Vec<_>>();
        if matching.len() != 1 {
            return Err(format!(
                "target readback expected one row for source key, found {}",
                matching.len()
            )
            .into());
        }
        ordered.push(matching[0].clone());
    }
    Ok(ordered)
}

/// Fail before the first write if the target table's column types or primary
/// key do not match the currently supported lossless readback contract.
pub async fn preflight_import_target_contract(
    pool: &PgPool,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    use sqlx::Row;
    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !ALLOWED_SCHEMAS.contains(&target_schema)
        || columns.is_empty()
        || primary_key_columns.is_empty()
    {
        return Err("invalid target preflight contract".into());
    }
    let rows = sqlx::query(
        r#"SELECT column_name,data_type,udt_name
           FROM information_schema.columns
           WHERE table_schema=$1 AND table_name=$2
           ORDER BY ordinal_position"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Err(format!("target table does not exist: {target_schema}.{target_table}").into());
    }
    let mut types = std::collections::HashMap::new();
    for row in rows {
        let name: String = row.try_get("column_name")?;
        let data_type: String = row.try_get("data_type")?;
        let udt_name: String = row.try_get("udt_name")?;
        let supported = matches!(
            udt_name.as_str(),
            "int2"
                | "int4"
                | "int8"
                | "float4"
                | "float8"
                | "text"
                | "varchar"
                | "bpchar"
                | "name"
                | "bytea"
        );
        if !supported {
            return Err(format!(
                "unsupported target type for {target_schema}.{target_table}.{name}: {data_type} ({udt_name}); import blocked before writes"
            ).into());
        }
        types.insert(name, udt_name);
    }
    for column in columns {
        if !types.contains_key(column) {
            return Err(format!(
                "target column is missing: {target_schema}.{target_table}.{column}"
            )
            .into());
        }
    }
    let pk_rows = sqlx::query(
        r#"SELECT kcu.column_name
           FROM information_schema.table_constraints tc
           JOIN information_schema.key_column_usage kcu
             ON kcu.constraint_catalog=tc.constraint_catalog
            AND kcu.constraint_schema=tc.constraint_schema
            AND kcu.constraint_name=tc.constraint_name
            AND kcu.table_name=tc.table_name
           WHERE tc.constraint_type='PRIMARY KEY'
             AND tc.table_schema=$1 AND tc.table_name=$2
           ORDER BY kcu.ordinal_position"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_all(pool)
    .await?;
    let actual_pk = pk_rows
        .iter()
        .map(|row| row.try_get::<String, _>("column_name"))
        .collect::<Result<Vec<_>, _>>()?;
    if actual_pk != primary_key_columns {
        return Err(format!(
            "target primary-key order mismatch: expected {:?}, found {:?}",
            primary_key_columns, actual_pk
        )
        .into());
    }
    Ok(())
}

/// Reject implicit SQLite-to-PostgreSQL coercions before a batch is written.
/// SQLite affinity is advisory, so compatibility is checked against each
/// decoded runtime storage class rather than only the declared column type.
pub async fn validate_import_batch_type_compatibility(
    pool: &PgPool,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    rows: &[Vec<SqliteCell>],
) -> Result<(), Box<dyn std::error::Error>> {
    use sqlx::Row;
    const TEXT_TYPES: [&str; 3] = ["text", "varchar", "bpchar"];
    let target_rows = sqlx::query(
        r#"SELECT column_name,udt_name
           FROM information_schema.columns
           WHERE table_schema=$1 AND table_name=$2"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_all(pool)
    .await?;
    let mut target_types = std::collections::HashMap::new();
    for row in target_rows {
        target_types.insert(
            row.try_get::<String, _>("column_name")?,
            row.try_get::<String, _>("udt_name")?,
        );
    }
    for (column_index, column) in columns.iter().enumerate() {
        let target_type = target_types.get(column).ok_or_else(|| {
            format!("target column is missing: {target_schema}.{target_table}.{column}")
        })?;
        for (row_index, row) in rows.iter().enumerate() {
            let cell = row
                .get(column_index)
                .ok_or("SQLite import row width does not match column contract")?;
            let compatible = match cell {
                SqliteCell::Null => true,
                SqliteCell::Integer(value) => match target_type.as_str() {
                    "int2" => i16::try_from(*value).is_ok(),
                    "int4" => i32::try_from(*value).is_ok(),
                    "int8" => true,
                    _ => false,
                },
                // SQLite REAL is an IEEE-754 f64. float4 would lose precision.
                SqliteCell::Real(_) => target_type == "float8",
                SqliteCell::Text(_) => TEXT_TYPES.contains(&target_type.as_str()),
                SqliteCell::Blob(_) => target_type == "bytea",
            };
            if !compatible {
                return Err(format!(
                    "lossy or unsupported SQLite value mapping at row {row_index}, column {column}: storage_class={} target_type={target_type}; batch rejected before writes",
                    match cell {
                        SqliteCell::Null => "NULL",
                        SqliteCell::Integer(_) => "INTEGER",
                        SqliteCell::Real(_) => "REAL",
                        SqliteCell::Text(_) => "TEXT",
                        SqliteCell::Blob(_) => "BLOB",
                    }
                ).into());
            }
        }
    }
    Ok(())
}

/// Import one reviewed SQLite table using keyset pagination, typed upsert,
/// target readback checksum verification, and durable batch checkpoints.
/// A crash after upsert but before checkpoint is safe to retry because the
/// target write is primary-key idempotent.
pub async fn import_reviewed_sqlite_table(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    migration_key: &str,
    source_fingerprint: &str,
    batch_size: usize,
) -> Result<u64, Box<dyn std::error::Error>> {
    use sqlx::Row;
    if batch_size == 0 || batch_size > 1000 {
        return Err("batch size must be between 1 and 1000".into());
    }
    let checkpoint = load_import_checkpoint(postgres, migration_key, source_fingerprint).await?;
    if checkpoint.status != "pending" && checkpoint.status != "running" {
        return Err(format!(
            "import run is not resumable from status {}",
            checkpoint.status
        )
        .into());
    }
    let contract = sqlx::query(
        r#"SELECT columns, primary_key_columns
           FROM runtime.sqlite_source_catalog
           WHERE source_database=$1 AND table_name=$2 AND schema_fingerprint=$3"#,
    )
    .bind(&checkpoint.source_database)
    .bind(&checkpoint.source_table)
    .bind(source_fingerprint)
    .fetch_one(postgres)
    .await?;
    let columns_json: sqlx::types::Json<serde_json::Value> = contract.try_get("columns")?;
    let pk_json: sqlx::types::Json<serde_json::Value> = contract.try_get("primary_key_columns")?;
    let columns = columns_json
        .0
        .as_array()
        .ok_or("catalog columns must be an array")?
        .iter()
        // Generated/hidden SQLite columns are not writable import targets.
        .filter(|item| {
            item.get("hidden")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)
                == 0
        })
        .map(|item| {
            item.get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or("catalog column has no name")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let primary_key_columns = pk_json
        .0
        .as_array()
        .ok_or("catalog PK must be an array")?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or("invalid catalog PK entry")
        })
        .collect::<Result<Vec<_>, _>>()?;
    if primary_key_columns.is_empty() {
        return Err("automatic import requires a reviewed non-empty primary key".into());
    }
    if primary_key_columns.iter().any(|key| !columns.contains(key)) {
        return Err("automatic import cannot write a generated/hidden primary-key column".into());
    }
    preflight_import_target_contract(
        postgres,
        &checkpoint.target_schema,
        &checkpoint.target_table,
        &columns,
        &primary_key_columns,
    )
    .await?;
    let cursor = checkpoint
        .last_source_key
        .as_ref()
        .map(sqlite_key_from_json)
        .transpose()?;
    let mut cursor = cursor;
    let mut batch_number = checkpoint.next_batch_number;
    let mut total_written = 0_u64;

    loop {
        let rows = fetch_sqlite_keyset_batch(
            sqlite,
            &checkpoint.source_table,
            &columns,
            &primary_key_columns,
            cursor.as_deref(),
            batch_size,
        )
        .await?;
        if rows.is_empty() {
            break;
        }
        validate_import_batch_type_compatibility(
            postgres,
            &checkpoint.target_schema,
            &checkpoint.target_table,
            &columns,
            &rows,
        )
        .await?;
        let source_checksum = sqlite_rows_checksum(&rows);
        write_typed_import_batch(
            postgres,
            &checkpoint.target_schema,
            &checkpoint.target_table,
            &columns,
            &primary_key_columns,
            &rows,
        )
        .await?;
        let target_rows = fetch_postgres_rows_by_source_keys(
            postgres,
            &checkpoint.target_schema,
            &checkpoint.target_table,
            &columns,
            &primary_key_columns,
            &rows,
        )
        .await?;
        let target_checksum = sqlite_rows_checksum(&target_rows);
        if source_checksum != target_checksum {
            return Err(format!("batch {batch_number} target readback checksum mismatch").into());
        }
        let first_key = sqlite_batch_first_key(&rows, &columns, &primary_key_columns)?;
        let last_key = sqlite_batch_last_key(&rows, &columns, &primary_key_columns)?
            .ok_or("non-empty batch did not produce a last key")?;
        let written = write_and_checkpoint_import_batch(
            postgres,
            migration_key,
            batch_number,
            &checkpoint.target_schema,
            &checkpoint.target_table,
            &columns,
            &primary_key_columns,
            &rows,
            Some(sqlite_key_to_json(&first_key)),
            Some(sqlite_key_to_json(&last_key)),
            &source_checksum,
            &target_checksum,
        )
        .await?;
        total_written += written;
        cursor = Some(last_key);
        batch_number += 1;
    }
    Ok(total_written)
}

pub fn sqlite_batch_first_key(
    rows: &[Vec<SqliteCell>],
    columns: &[String],
    primary_key_columns: &[String],
) -> Result<Vec<SqliteCell>, Box<dyn std::error::Error>> {
    let first = rows
        .first()
        .ok_or("cannot extract a key from an empty batch")?;
    let mut key = Vec::with_capacity(primary_key_columns.len());
    for column in primary_key_columns {
        let index = columns
            .iter()
            .position(|candidate| candidate == column)
            .ok_or_else(|| format!("primary-key column missing: {column}"))?;
        let value = first.get(index).ok_or("source row width mismatch")?;
        if matches!(value, SqliteCell::Null) {
            return Err(format!("primary-key column {column} contains NULL").into());
        }
        key.push(value.clone());
    }
    Ok(key)
}

/// Execute a batch insert and append its ledger/checkpoint in one PostgreSQL
/// transaction. The caller supplies a checksum computed from the exact ordered
/// source batch and the corresponding target batch. A mismatch aborts commit.
pub async fn write_and_checkpoint_import_batch(
    pool: &PgPool,
    migration_key: &str,
    batch_number: i64,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
    rows: &[Vec<SqliteCell>],
    first_source_key: Option<serde_json::Value>,
    last_source_key: Option<serde_json::Value>,
    source_checksum: &str,
    target_checksum: &str,
) -> Result<u64, Box<dyn std::error::Error>> {
    if source_checksum.is_empty()
        || target_checksum.is_empty()
        || source_checksum != target_checksum
    {
        return Err("source/target batch checksum mismatch; refusing to commit checkpoint".into());
    }
    if batch_number < 1 {
        return Err("batch number must be positive".into());
    }
    if rows.is_empty() {
        return Err("empty batches cannot advance an import checkpoint".into());
    }
    if target_schema.trim().is_empty()
        || target_table.trim().is_empty()
        || columns.is_empty()
        || primary_key_columns.is_empty()
        || rows.iter().any(|row| row.len() != columns.len())
        || columns.len().saturating_mul(rows.len()) > 60000
        || primary_key_columns.iter().any(|key| !columns.contains(key))
    {
        return Err("invalid or oversized transactional import batch contract".into());
    }
    let mut tx = pool.begin().await?;
    let run = sqlx::query(
        "SELECT status FROM runtime.migration_table_runs WHERE migration_key=$1 FOR UPDATE",
    )
    .bind(migration_key)
    .fetch_one(&mut *tx)
    .await?;
    use sqlx::Row;
    let status: String = run.try_get("status")?;
    if status != "pending" && status != "running" {
        return Err(format!("import run is not writable: {status}").into());
    }
    let expected: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(batch_number),0)+1 FROM runtime.migration_batch_ledger WHERE migration_key=$1",
    )
    .bind(migration_key)
    .fetch_one(&mut *tx)
    .await?;
    if batch_number != expected {
        return Err(format!("expected batch {expected}, received {batch_number}").into());
    }

    // The caller has already performed the idempotent upsert and verified
    // target readback. This transaction records only the durable ledger and
    // cursor, avoiding a second INSERT/UPDATE of every imported row.
    let rows_written = rows.len() as i64;
    sqlx::query(
        r#"INSERT INTO runtime.migration_batch_ledger
           (migration_key,batch_number,first_source_key,last_source_key,rows_read,rows_written,
            source_checksum_sha256,target_checksum_sha256,status)
           VALUES ($1,$2,$3,$4,$5,$5,$6,$7,'committed')"#,
    )
    .bind(migration_key)
    .bind(batch_number)
    .bind(first_source_key.map(sqlx::types::Json))
    .bind(last_source_key.map(sqlx::types::Json))
    .bind(rows_written)
    .bind(source_checksum)
    .bind(target_checksum)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"UPDATE runtime.migration_table_runs
           SET status='running', rows_read=rows_read+$2, rows_written=rows_written+$2,
               last_source_key=$3, started_at=COALESCE(started_at,now()), updated_at=now()
           WHERE migration_key=$1"#,
    )
    .bind(migration_key)
    .bind(rows_written)
    .bind(last_source_key.map(sqlx::types::Json))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows_written as u64)
}

/// Durable Elasticsearch projection event claimed by one worker lease.
#[derive(Debug, Clone)]
pub struct OutboxEvent {
    pub event_id: String,
    pub aggregate_type: String,
    pub aggregate_id: String,
    pub event_type: String,
    pub payload: serde_json::Value,
    pub attempt_count: i32,
}

/// Claim pending events without blocking other consumers. PostgreSQL row locks
/// and SKIP LOCKED ensure concurrent workers do not claim the same live lease.
pub async fn claim_outbox_events(
    pool: &PgPool,
    worker_id: &str,
    limit: i64,
    lease_seconds: i64,
) -> Result<Vec<OutboxEvent>, sqlx::Error> {
    use sqlx::Row;

    let worker_id = worker_id.trim();
    if worker_id.is_empty() {
        return Err(sqlx::Error::Protocol(
            "outbox worker_id must not be empty".into(),
        ));
    }
    let rows = sqlx::query(
        r#"WITH exhausted AS (
               UPDATE runtime.outbox_events
               SET dead_lettered_at = now(), lease_owner = NULL,
                   lease_expires_at = NULL,
                   last_error = COALESCE(last_error, 'lease expired after retry budget exhausted')
               WHERE processed_at IS NULL
                 AND dead_lettered_at IS NULL
                 AND attempt_count >= max_attempts
                 AND (lease_expires_at IS NULL OR lease_expires_at <= now())
               RETURNING event_id
           ), candidates AS (
               SELECT event_id
               FROM runtime.outbox_events
               WHERE processed_at IS NULL
                 AND dead_lettered_at IS NULL
                 AND attempt_count < max_attempts
                 AND available_at <= now()
                 AND (lease_expires_at IS NULL OR lease_expires_at <= now())
               ORDER BY available_at, created_at, event_id
               FOR UPDATE SKIP LOCKED
               LIMIT $1
           )
           UPDATE runtime.outbox_events AS event
           SET lease_owner = $2,
               lease_expires_at = now() + ($3 * interval '1 second'),
               attempt_count = event.attempt_count + 1,
               last_error = NULL
           FROM candidates
           WHERE event.event_id = candidates.event_id
           RETURNING event.event_id, event.aggregate_type, event.aggregate_id,
                     event.event_type, event.payload, event.attempt_count"#,
    )
    .bind(limit.clamp(1, 256))
    .bind(worker_id)
    .bind(lease_seconds.clamp(5, 900))
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|row| {
            Ok(OutboxEvent {
                event_id: row.try_get("event_id")?,
                aggregate_type: row.try_get("aggregate_type")?,
                aggregate_id: row.try_get("aggregate_id")?,
                event_type: row.try_get("event_type")?,
                payload: row.try_get("payload")?,
                attempt_count: row.try_get("attempt_count")?,
            })
        })
        .collect()
}

/// Mark an event complete only while the caller still owns its lease.
pub async fn acknowledge_outbox_event(
    pool: &PgPool,
    event_id: &str,
    worker_id: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE runtime.outbox_events
           SET processed_at = now(), lease_owner = NULL, lease_expires_at = NULL,
               last_error = NULL
           WHERE event_id = $1 AND lease_owner = $2 AND processed_at IS NULL
             AND dead_lettered_at IS NULL"#,
    )
    .bind(event_id)
    .bind(worker_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Schedule a retry with exponential backoff, or dead-letter an exhausted event.
pub async fn retry_outbox_event(
    pool: &PgPool,
    event_id: &str,
    worker_id: &str,
    error: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE runtime.outbox_events
           SET dead_lettered_at = CASE
                   WHEN attempt_count >= max_attempts THEN now()
                   ELSE NULL
               END,
               available_at = CASE
                   WHEN attempt_count >= max_attempts THEN available_at
                   ELSE now() + (LEAST(300, power(2, LEAST(attempt_count, 8))::double precision) * interval '1 second')
               END,
               lease_owner = NULL,
               lease_expires_at = NULL,
               last_error = left($3, 4000)
           WHERE event_id = $1 AND lease_owner = $2 AND processed_at IS NULL
             AND dead_lettered_at IS NULL"#,
    )
    .bind(event_id)
    .bind(worker_id)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Register a table import only when its ownership and import policy were
/// explicitly reviewed against the current source schema fingerprint.
pub async fn register_reviewed_table_import(
    pools: &PostgresPools,
    migration_key: &str,
    source_database: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
    import_mode: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if migration_key.trim().is_empty() || target_table.trim().is_empty() {
        return Err("migration key and target table must not be empty".into());
    }
    let row = sqlx::query(
        r#"SELECT c.schema_fingerprint, r.owner_schema, r.ownership_status, r.import_mode
           FROM runtime.sqlite_source_catalog c
           JOIN runtime.sqlite_table_contract_reviews r
             ON r.source_database = c.source_database AND r.table_name = c.table_name
           WHERE c.source_database = $1 AND c.table_name = $2"#,
    )
    .bind(source_database)
    .bind(source_table)
    .fetch_one(&pools.runtime)
    .await?;
    use sqlx::Row;
    let fingerprint: String = row.try_get("schema_fingerprint")?;
    let owner_schema: Option<String> = row.try_get("owner_schema")?;
    let ownership_status: String = row.try_get("ownership_status")?;
    let reviewed_mode: String = row.try_get("import_mode")?;
    if ownership_status != "reviewed"
        || owner_schema.as_deref() != Some(target_schema)
        || reviewed_mode != import_mode
        || import_mode == "undecided"
    {
        return Err(format!(
            "table import blocked: ownership/import policy review mismatch for {source_database}.{source_table}"
        ).into());
    }
    let result = sqlx::query(
        r#"INSERT INTO runtime.migration_table_runs
           (migration_key, source_database, source_table, target_schema, target_table,
            import_mode, status, source_fingerprint, started_at, updated_at)
           VALUES ($1,$2,$3,$4,$5,$6,'pending',$7,now(),now())
           ON CONFLICT (migration_key) DO UPDATE SET
             status = 'pending', last_error = NULL, updated_at = now()
           WHERE runtime.migration_table_runs.source_database = EXCLUDED.source_database
             AND runtime.migration_table_runs.source_table = EXCLUDED.source_table
             AND runtime.migration_table_runs.target_schema = EXCLUDED.target_schema
             AND runtime.migration_table_runs.target_table = EXCLUDED.target_table
             AND runtime.migration_table_runs.import_mode = EXCLUDED.import_mode
             AND runtime.migration_table_runs.source_fingerprint = EXCLUDED.source_fingerprint
             AND runtime.migration_table_runs.status IN ('pending','failed')"#,
    )
    .bind(migration_key)
    .bind(source_database)
    .bind(source_table)
    .bind(target_schema)
    .bind(target_table)
    .bind(import_mode)
    .bind(fingerprint)
    .execute(&pools.runtime)
    .await?;
    if result.rows_affected() != 1 {
        return Err(
            "migration key already exists with a different contract or non-resumable status".into(),
        );
    }
    Ok(())
}

/// Persist a committed batch and advance the table checkpoint atomically.
pub async fn record_import_batch(
    pool: &PgPool,
    migration_key: &str,
    batch_number: i64,
    first_source_key: Option<serde_json::Value>,
    last_source_key: Option<serde_json::Value>,
    rows_read: i64,
    rows_written: i64,
    source_checksum: Option<&str>,
    target_checksum: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    if batch_number < 1 || rows_read < 0 || rows_written < 0 || rows_read != rows_written {
        return Err("invalid import batch: batch number and row parity must be valid".into());
    }
    let mut tx = pool.begin().await?;
    let run = sqlx::query(
        "SELECT status FROM runtime.migration_table_runs WHERE migration_key = $1 FOR UPDATE",
    )
    .bind(migration_key)
    .fetch_one(&mut *tx)
    .await?;
    use sqlx::Row;
    let status: String = run.try_get("status")?;
    if status != "pending" && status != "running" {
        return Err(format!("cannot append import batch while run status is {status}").into());
    }
    let expected: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(batch_number), 0) + 1 FROM runtime.migration_batch_ledger WHERE migration_key = $1",
    )
    .bind(migration_key)
    .fetch_one(&mut *tx)
    .await?;
    if batch_number != expected {
        return Err(
            format!("non-sequential batch: expected {expected}, got {batch_number}").into(),
        );
    }
    sqlx::query(
        r#"INSERT INTO runtime.migration_batch_ledger
           (migration_key,batch_number,first_source_key,last_source_key,rows_read,rows_written,
            source_checksum_sha256,target_checksum_sha256,status)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'committed')"#,
    )
    .bind(migration_key)
    .bind(batch_number)
    .bind(first_source_key.map(sqlx::types::Json))
    .bind(last_source_key.as_ref().map(sqlx::types::Json))
    .bind(rows_read)
    .bind(rows_written)
    .bind(source_checksum)
    .bind(target_checksum)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"UPDATE runtime.migration_table_runs
           SET status='running', rows_read=rows_read+$2, rows_written=rows_written+$3,
               last_source_key=$4, started_at=COALESCE(started_at,now()), updated_at=now()
           WHERE migration_key=$1"#,
    )
    .bind(migration_key)
    .bind(rows_read)
    .bind(rows_written)
    .bind(last_source_key.map(sqlx::types::Json))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Decode the storage-class-preserving JSON cursor written by
/// `sqlite_key_to_json`. Malformed or unknown tags are rejected, never guessed.
pub fn sqlite_key_from_json(
    value: &serde_json::Value,
) -> Result<Vec<SqliteCell>, Box<dyn std::error::Error>> {
    let entries = value
        .as_array()
        .ok_or("SQLite cursor must be a JSON array")?;
    entries
        .iter()
        .map(|entry| {
            let kind = entry
                .get("type")
                .and_then(serde_json::Value::as_str)
                .ok_or("SQLite cursor cell is missing its type tag")?;
            match kind {
                "null" => Ok(SqliteCell::Null),
                "integer" => Ok(SqliteCell::Integer(
                    entry
                        .get("value")
                        .and_then(serde_json::Value::as_i64)
                        .ok_or("invalid integer cursor value")?,
                )),
                "real" => {
                    let bits = entry
                        .get("bits")
                        .and_then(serde_json::Value::as_u64)
                        .ok_or("invalid real cursor bits")?;
                    Ok(SqliteCell::Real(f64::from_bits(bits)))
                }
                "text" => Ok(SqliteCell::Text(
                    entry
                        .get("value")
                        .and_then(serde_json::Value::as_str)
                        .ok_or("invalid text cursor value")?
                        .to_owned(),
                )),
                "blob" => {
                    let encoded = entry
                        .get("hex")
                        .and_then(serde_json::Value::as_str)
                        .ok_or("invalid blob cursor value")?;
                    Ok(SqliteCell::Blob(hex::decode(encoded)?))
                }
                other => Err(format!("unsupported SQLite cursor cell type: {other}").into()),
            }
        })
        .collect()
}

/// Move a table import into validation only after all recorded batches have
/// matching row totals. This is a guarded state transition, not a parity pass.
pub async fn begin_import_validation(
    pool: &PgPool,
    migration_key: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE runtime.migration_table_runs
           SET status='validating', updated_at=now()
           WHERE migration_key=$1 AND status='running'
             AND rows_read=rows_written
             AND EXISTS (
                 SELECT 1 FROM runtime.migration_batch_ledger b
                 WHERE b.migration_key=runtime.migration_table_runs.migration_key
             )
             AND NOT EXISTS (
                 SELECT 1 FROM runtime.migration_batch_ledger b
                 WHERE b.migration_key=runtime.migration_table_runs.migration_key
                   AND b.status <> 'committed'
             )"#,
    )
    .bind(migration_key)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Persist a failure without discarding the last durable checkpoint. A failed
/// run can be inspected and explicitly re-registered after its cause is fixed.
pub async fn fail_import_run(
    pool: &PgPool,
    migration_key: &str,
    reason: &str,
) -> Result<bool, sqlx::Error> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(sqlx::Error::Protocol(
            "failure reason must not be empty".into(),
        ));
    }
    let result = sqlx::query(
        r#"UPDATE runtime.migration_table_runs
           SET status='failed', last_error=$2, updated_at=now()
           WHERE migration_key=$1 AND status IN ('pending','running','validating')"#,
    )
    .bind(migration_key)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Append a parity result. Results are immutable evidence, not overwritten state.
pub async fn record_import_validation(
    pool: &PgPool,
    migration_key: &str,
    validation_type: &str,
    status: &str,
    source_value: Option<serde_json::Value>,
    target_value: Option<serde_json::Value>,
    details: serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO runtime.migration_validation_results
           (migration_key,validation_type,status,source_value,target_value,details)
           VALUES ($1,$2,$3,$4,$5,$6)"#,
    )
    .bind(migration_key)
    .bind(validation_type)
    .bind(status)
    .bind(source_value.map(sqlx::types::Json))
    .bind(target_value.map(sqlx::types::Json))
    .bind(sqlx::types::Json(details))
    .execute(pool)
    .await?;
    Ok(())
}

/// Complete a table only when all mandatory parity validations passed.
pub async fn complete_table_import(
    pool: &PgPool,
    migration_key: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE runtime.migration_table_runs run
           SET status='completed', completed_at=now(), updated_at=now(), last_error=NULL
           WHERE run.migration_key=$1
             AND run.status IN ('running','validating')
             AND NOT EXISTS (
                 SELECT 1 FROM runtime.migration_validation_results v
                 WHERE v.migration_key=run.migration_key AND v.status <> 'passed'
             )
             AND NOT EXISTS (
                 SELECT required.validation_type
                 FROM (VALUES ('row_count'),('checksum'),('primary_key'),('foreign_key')) AS required(validation_type)
                 WHERE NOT EXISTS (
                     SELECT 1 FROM runtime.migration_validation_results v
                     WHERE v.migration_key=run.migration_key
                       AND v.validation_type=required.validation_type
                       AND v.status='passed'
                 )
             )
             AND run.rows_read=run.rows_written"#,
    )
    .bind(migration_key)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Compare source/target row counts and verify that the target has a primary-key
/// constraint and the expected number of foreign-key constraints. This is a
/// structural/count preflight, not a substitute for value-level checksum parity.
pub async fn validate_import_table_structure(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    migration_key: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
    expected_foreign_key_count: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    use sqlx::Row;
    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !ALLOWED_SCHEMAS.contains(&target_schema)
        || source_table.trim().is_empty()
        || target_table.trim().is_empty()
    {
        return Err("invalid source/target table identity".into());
    }
    let escaped_source = source_table.replace('"', "\"\"");
    let source_count_sql = format!("SELECT COUNT(*) AS row_count FROM \"{escaped_source}\"");
    let source_count: i64 = sqlx::query(&source_count_sql)
        .fetch_one(sqlite)
        .await?
        .try_get("row_count")?;
    let target_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables t WHERE t.table_schema=$1 AND t.table_name=$2",
    )
    .bind(target_schema).bind(target_table).fetch_one(postgres).await?;
    if target_count != 1 {
        return Err("target table does not exist in the reviewed schema".into());
    }
    let target_rows: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM \"{}\".\"{}\"",
        target_schema.replace('"', "\"\""),
        target_table.replace('"', "\"\"")
    ))
    .fetch_one(postgres)
    .await?;

    let primary_key_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM information_schema.table_constraints
           WHERE constraint_schema=$1 AND table_name=$2 AND constraint_type='PRIMARY KEY'"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_one(postgres)
    .await?;
    let foreign_key_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM information_schema.table_constraints
           WHERE constraint_schema=$1 AND table_name=$2 AND constraint_type='FOREIGN KEY'"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_one(postgres)
    .await?;

    let row_count_passed = source_count == target_rows;
    record_import_validation(
        postgres,
        migration_key,
        "row_count",
        if row_count_passed { "passed" } else { "failed" },
        Some(serde_json::json!(source_count)),
        Some(serde_json::json!(target_rows)),
        serde_json::json!({"check":"exact_table_row_count"}),
    )
    .await?;
    let primary_key_passed = primary_key_count == 1;
    record_import_validation(
        postgres,
        migration_key,
        "primary_key",
        if primary_key_passed {
            "passed"
        } else {
            "failed"
        },
        Some(serde_json::json!({"expected":"one primary key"})),
        Some(serde_json::json!({"constraint_count":primary_key_count})),
        serde_json::json!({"check":"target_primary_key_constraint_exists"}),
    )
    .await?;
    let foreign_key_passed = foreign_key_count as usize == expected_foreign_key_count;
    record_import_validation(
        postgres, migration_key, "foreign_key",
        if foreign_key_passed { "passed" } else { "failed" },
        Some(serde_json::json!({"expected_count":expected_foreign_key_count})),
        Some(serde_json::json!({"actual_count":foreign_key_count})),
        serde_json::json!({"check":"foreign_key_constraint_count_only","semantic_mapping_verified":false}),
    ).await?;
    // Each batch is checkpointed only after a target readback checksum match.
    // Verify that the durable ledger contains no missing/mismatching checksum.
    let (batch_count, mismatch_count, ledger_rows_read, ledger_rows_written): (i64, i64, i64, i64) =
        sqlx::query_as(
            r#"SELECT COUNT(*)::BIGINT,
                      COUNT(*) FILTER (
                          WHERE source_checksum_sha256 IS NULL
                             OR target_checksum_sha256 IS NULL
                             OR source_checksum_sha256 <> target_checksum_sha256
                      )::BIGINT,
                      COALESCE(SUM(rows_read),0)::BIGINT,
                      COALESCE(SUM(rows_written),0)::BIGINT
               FROM runtime.migration_batch_ledger
               WHERE migration_key=$1 AND status='committed'"#,
        )
        .bind(migration_key)
        .fetch_one(postgres)
        .await?;
    let checksum_passed = batch_count > 0
        && mismatch_count == 0
        && ledger_rows_read == source_count
        && ledger_rows_written == target_rows;
    record_import_validation(
        postgres, migration_key, "checksum",
        if checksum_passed { "passed" } else { "failed" },
        Some(serde_json::json!({"batches":batch_count,"rows":ledger_rows_read})),
        Some(serde_json::json!({"mismatches":mismatch_count,"rows":ledger_rows_written})),
        serde_json::json!({"check":"per_batch_target_readback_sha256","batch_level_value_comparison":true}),
    ).await?;
    Ok(())
}

/// Compare SQLite FK column mappings and actions against PostgreSQL constraints.
/// This checks semantic column pairs, referenced table/columns and update/delete
/// actions. Cross-schema target references are resolved through information_schema.
pub async fn validate_import_foreign_key_mappings(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    migration_key: &str,
    source_database: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    use sqlx::Row;
    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !matches!(source_database, "user" | "agent")
        || !ALLOWED_SCHEMAS.contains(&target_schema)
        || source_table.trim().is_empty()
        || target_table.trim().is_empty()
    {
        return Err("unsupported source/target table identity".into());
    }

    // Preserve SQLite FK identity and sequence. Flattening the rows without
    // these fields can make two different composite constraints look equal.
    let escaped = source_table.replace('"', "\"\"");
    let source_fk_rows = sqlx::query(&format!("PRAGMA foreign_key_list(\"{escaped}\")"))
        .fetch_all(sqlite)
        .await?;
    let mut source = Vec::with_capacity(source_fk_rows.len());
    for row in source_fk_rows {
        source.push((
            row.try_get::<i64, _>("id")?,
            row.try_get::<i64, _>("seq")?,
            row.try_get::<String, _>("from")?,
            row.try_get::<String, _>("table")?,
            row.try_get::<Option<String>, _>("to")?.unwrap_or_default(),
            normalize_fk_action(&row.try_get::<String, _>("on_update")?),
            normalize_fk_action(&row.try_get::<String, _>("on_delete")?),
        ));
    }

    // Read each PostgreSQL FK as ordered attribute pairs from pg_catalog.
    // pg_constraint.conkey/confkey are paired by WITH ORDINALITY, avoiding
    // the Cartesian product produced by joining information_schema C/U views.
    let target_rows = sqlx::query(
        r#"SELECT con.conname,
                  pair.ordinality::BIGINT AS sequence,
                  local_att.attname AS column_name,
                  ref_ns.nspname AS referenced_schema,
                  ref_rel.relname AS referenced_table,
                  ref_att.attname AS referenced_column,
                  CASE con.confupdtype
                    WHEN 'a' THEN 'NO ACTION' WHEN 'r' THEN 'RESTRICT'
                    WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL'
                    WHEN 'd' THEN 'SET DEFAULT' END AS update_rule,
                  CASE con.confdeltype
                    WHEN 'a' THEN 'NO ACTION' WHEN 'r' THEN 'RESTRICT'
                    WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL'
                    WHEN 'd' THEN 'SET DEFAULT' END AS delete_rule
           FROM pg_constraint con
           JOIN pg_class local_rel ON local_rel.oid=con.conrelid
           JOIN pg_namespace local_ns ON local_ns.oid=local_rel.relnamespace
           JOIN pg_class ref_rel ON ref_rel.oid=con.confrelid
           JOIN pg_namespace ref_ns ON ref_ns.oid=ref_rel.relnamespace
           CROSS JOIN LATERAL unnest(con.conkey,con.confkey)
             WITH ORDINALITY AS pair(local_attnum,ref_attnum,ordinality)
           JOIN pg_attribute local_att
             ON local_att.attrelid=local_rel.oid AND local_att.attnum=pair.local_attnum
           JOIN pg_attribute ref_att
             ON ref_att.attrelid=ref_rel.oid AND ref_att.attnum=pair.ref_attnum
           WHERE con.contype='f' AND local_ns.nspname=$1 AND local_rel.relname=$2
           ORDER BY con.conname,pair.ordinality"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_all(postgres)
    .await?;

    let mut target = Vec::with_capacity(target_rows.len());
    for row in target_rows {
        let referenced_schema: String = row.try_get("referenced_schema")?;
        let referenced_table: String = row.try_get("referenced_table")?;
        let target_source_name = sqlx::query_scalar::<_, Option<String>>(
            r#"SELECT c.table_name
               FROM runtime.sqlite_table_contract_reviews r
               JOIN runtime.sqlite_source_catalog c
                 ON c.source_database=r.source_database AND c.table_name=r.table_name
               WHERE r.source_database=$1 AND r.owner_schema=$2 AND c.table_name=$3
               LIMIT 1"#,
        )
        .bind(source_database)
        .bind(&referenced_schema)
        .bind(&referenced_table)
        .fetch_optional(postgres)
        .await?
        .flatten()
        .unwrap_or(referenced_table);
        // Constraint name is retained to keep composite groups distinct. The
        // source id is represented in the same slot after deterministic sort.
        target.push((
            row.try_get::<String, _>("conname")?,
            row.try_get::<i64, _>("sequence")?,
            row.try_get::<String, _>("column_name")?,
            target_source_name,
            row.try_get::<String, _>("referenced_column")?,
            normalize_fk_action(&row.try_get::<String, _>("update_rule")?),
            normalize_fk_action(&row.try_get::<String, _>("delete_rule")?),
        ));
    }
    type ForeignKeyPair = (i64, String, String, String, String, String);
    let mut source_groups = std::collections::BTreeMap::<i64, Vec<ForeignKeyPair>>::new();
    for (id, sequence, from, table, to, update, delete) in source {
        source_groups
            .entry(id)
            .or_default()
            .push((sequence, from, table, to, update, delete));
    }
    let mut target_groups = std::collections::BTreeMap::<String, Vec<ForeignKeyPair>>::new();
    for (constraint, sequence, column, table, referenced_column, update, delete) in target {
        target_groups.entry(constraint).or_default().push((
            sequence,
            column,
            table,
            referenced_column,
            update,
            delete,
        ));
    }
    let mut source_shapes = source_groups.into_values().collect::<Vec<_>>();
    let mut target_shapes = target_groups.into_values().collect::<Vec<_>>();
    for group in &mut source_shapes {
        group.sort();
    }
    for group in &mut target_shapes {
        group.sort();
    }
    source_shapes.sort();
    target_shapes.sort();
    let passed = source_shapes == target_shapes;

    record_import_validation(
        postgres, migration_key, "foreign_key",
        if passed { "passed" } else { "failed" },
        Some(serde_json::json!(source_shapes)),
        Some(serde_json::json!(target_shapes)),
        serde_json::json!({"check":"ordered_composite_fk_groups_pairs_and_actions","constraint_group_boundaries_preserved":true}),
    ).await?;
    Ok(passed)
}

fn normalize_fk_action(action: &str) -> String {
    match action.trim().to_ascii_uppercase().as_str() {
        "NO ACTION" => "NO ACTION".to_owned(),
        "RESTRICT" => "RESTRICT".to_owned(),
        "CASCADE" => "CASCADE".to_owned(),
        "SET NULL" => "SET NULL".to_owned(),
        "SET DEFAULT" => "SET DEFAULT".to_owned(),
        other => other.to_owned(),
    }
}

/// Generate a DDL candidate, record its exact SHA-256 and require an explicit
/// approval status before execution. This function never auto-approves DDL.
pub async fn register_sqlite_ddl_candidate(
    pool: &PgPool,
    source_database: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    use sha2::{Digest, Sha256};
    let ddl: String =
        sqlx::query_scalar("SELECT runtime.render_sqlite_table_ddl_candidate($1,$2,$3,$4)")
            .bind(source_database)
            .bind(source_table)
            .bind(target_schema)
            .bind(target_table)
            .fetch_one(pool)
            .await?;
    let digest = hex::encode(Sha256::digest(ddl.as_bytes()));
    sqlx::query(
        r#"INSERT INTO runtime.sqlite_ddl_approvals
           (source_database,source_table,target_schema,target_table,ddl_candidate,ddl_sha256,status)
           VALUES ($1,$2,$3,$4,$5,$6,'pending')
           ON CONFLICT (source_database,source_table,target_schema,target_table)
           DO UPDATE SET ddl_candidate=EXCLUDED.ddl_candidate, ddl_sha256=EXCLUDED.ddl_sha256,
                         status='pending', approved_by=NULL, approved_at=NULL, updated_at=now()"#,
    )
    .bind(source_database)
    .bind(source_table)
    .bind(target_schema)
    .bind(target_table)
    .bind(&ddl)
    .bind(&digest)
    .execute(pool)
    .await?;
    Ok(digest)
}

/// Execute only the exact DDL candidate whose checksum has been explicitly
/// approved in runtime.sqlite_ddl_approvals. DDL and status transition commit
/// together. This creates an empty target table; it does not import data.
pub async fn apply_approved_sqlite_ddl_candidate(
    pool: &PgPool,
    source_database: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
    expected_sha256: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    use sha2::{Digest, Sha256};
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r#"SELECT ddl_candidate,ddl_sha256,status
           FROM runtime.sqlite_ddl_approvals
           WHERE source_database=$1 AND source_table=$2
             AND target_schema=$3 AND target_table=$4
           FOR UPDATE"#,
    )
    .bind(source_database)
    .bind(source_table)
    .bind(target_schema)
    .bind(target_table)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    use sqlx::Row;
    let ddl: String = row.try_get("ddl_candidate")?;
    let stored_hash: String = row.try_get("ddl_sha256")?;
    let status: String = row.try_get("status")?;
    let actual_hash = hex::encode(Sha256::digest(ddl.as_bytes()));
    if status != "approved" || stored_hash != expected_sha256 || actual_hash != stored_hash {
        return Ok(false);
    }
    sqlx::query(&ddl).execute(&mut *tx).await?;
    let result = sqlx::query(
        r#"UPDATE runtime.sqlite_ddl_approvals
           SET status='applied', applied_at=now(), updated_at=now()
           WHERE source_database=$1 AND source_table=$2
             AND target_schema=$3 AND target_table=$4 AND status='approved'
             AND ddl_sha256=$5"#,
    )
    .bind(source_database)
    .bind(source_table)
    .bind(target_schema)
    .bind(target_table)
    .bind(expected_sha256)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err("DDL approval changed while applying candidate".into());
    }
    tx.commit().await?;
    Ok(true)
}

/// Import every explicitly reviewed and registered table for one source
/// database in dependency order. Tables without a reviewed copy/rebuild policy
/// are skipped, never inferred. Each table must already have an approved,
/// applied target DDL and a registered migration run.
pub async fn import_reviewed_database(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    source_database: &str,
    batch_size: usize,
) -> Result<Vec<(String, u64)>, Box<dyn std::error::Error>> {
    use sqlx::Row;
    if !matches!(source_database, "user" | "agent") {
        return Err("unsupported SQLite source database".into());
    }
    if batch_size == 0 || batch_size > 1000 {
        return Err("batch size must be between 1 and 1000".into());
    }
    let tables = sqlx::query(
        r#"SELECT c.table_name, c.schema_fingerprint, r.owner_schema, r.import_mode,
                  coalesce(fk.foreign_key_count,0)::BIGINT AS foreign_key_count,
                  run.migration_key, run.status,
                  d.creation_order
           FROM runtime.sqlite_source_catalog c
           JOIN runtime.sqlite_table_contract_reviews r
             ON r.source_database=c.source_database AND r.table_name=c.table_name
           JOIN runtime.sqlite_contract_dependency_order d
             ON d.source_database=c.source_database AND d.table_name=c.table_name
           LEFT JOIN (
               SELECT source_database,table_name,count(*) AS foreign_key_count
               FROM runtime.sqlite_contract_foreign_key_groups
               GROUP BY source_database,table_name
           ) fk ON fk.source_database=c.source_database AND fk.table_name=c.table_name
           JOIN runtime.migration_table_runs run
             ON run.source_database=c.source_database AND run.source_table=c.table_name
            AND run.source_fingerprint=c.schema_fingerprint
           WHERE c.source_database=$1
             AND r.ownership_status='reviewed'
             AND r.import_mode IN ('copy','rebuild')
             AND d.has_cycle=false
             AND run.status IN ('pending','running','validating')
           ORDER BY d.creation_order, c.table_name"#,
    )
    .bind(source_database)
    .fetch_all(postgres)
    .await?;

    let mut completed = Vec::with_capacity(tables.len());
    for row in tables {
        let table: String = row.try_get("table_name")?;
        let fingerprint: String = row.try_get("schema_fingerprint")?;
        let target_schema: String = row.try_get("owner_schema")?;
        let mode: String = row.try_get("import_mode")?;
        let fk_count: i64 = row.try_get("foreign_key_count")?;
        let migration_key: String = row.try_get("migration_key")?;
        let status: String = row.try_get("status")?;
        if status != "pending" && status != "running" && status != "validating" {
            continue;
        }
        let target_table_row = sqlx::query(
            "SELECT target_table FROM runtime.migration_table_runs WHERE migration_key=$1",
        )
        .bind(&migration_key)
        .fetch_one(postgres)
        .await?;
        let target_table: String = target_table_row.try_get("target_table")?;
        let target_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.tables WHERE table_schema=$1 AND table_name=$2)",
        ).bind(&target_schema).bind(&target_table).fetch_one(postgres).await?;
        if !target_exists {
            return Err(format!(
                "target DDL is not applied for reviewed table {source_database}.{table} -> {target_schema}.{target_table} ({mode})"
            ).into());
        }
        let written = if status == "validating" {
            0
        } else {
            import_reviewed_sqlite_table(sqlite, postgres, &migration_key, &fingerprint, batch_size)
                .await?
        };
        if !finalize_reviewed_sqlite_table_import(
            sqlite,
            postgres,
            &migration_key,
            fk_count as usize,
        )
        .await?
        {
            return Err(format!("table finalization failed for {source_database}.{table}").into());
        }
        completed.push((table, written));
    }
    Ok(completed)
}

/// Run the reviewed, dependency-ordered SQLite import for both source databases.
/// This function never creates target DDL or changes source data: every table must
/// already have an approved contract, dependency order, target migration, and
/// resumable import ledger entry.
pub async fn import_all_reviewed_sqlite_domains(
    pools: &PostgresPools,
    user_sqlite: &sqlx::SqlitePool,
    agent_sqlite: &sqlx::SqlitePool,
    batch_size: usize,
) -> Result<(Vec<(String, u64)>, Vec<(String, u64)>), Box<dyn std::error::Error>> {
    if batch_size == 0 || batch_size > 1000 {
        return Err("batch size must be between 1 and 1000".into());
    }
    let user = import_reviewed_database(user_sqlite, &pools.user, "user", batch_size).await?;
    let agent = import_reviewed_database(agent_sqlite, &pools.agent, "agent", batch_size).await?;
    // Empty results are valid when all reviewed imports are already complete.
    Ok((user, agent))
}

/// Report the review/import coverage before an operator starts a bulk import.
/// Tables without reviewed ownership, dependency order, or an import run are
/// reported as blocked rather than silently skipped.
pub async fn inspect_reviewed_sqlite_import_coverage(
    postgres: &PgPool,
    source_database: &str,
) -> Result<serde_json::Value, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.table_name,c.schema_fingerprint,
                r.ownership_status,r.import_mode,r.owner_schema,
                d.creation_order,d.has_cycle,
                run.status AS import_status,run.migration_key,run.target_table,
                CASE WHEN run.migration_key IS NULL THEN false
                     ELSE EXISTS(
                       SELECT 1 FROM information_schema.tables target
                       WHERE target.table_schema=r.owner_schema
                         AND target.table_name=run.target_table
                     )
                END AS target_ddl_applied
         FROM runtime.sqlite_source_catalog c
         LEFT JOIN runtime.sqlite_table_contract_reviews r
           ON r.source_database=c.source_database AND r.table_name=c.table_name
         LEFT JOIN runtime.sqlite_contract_dependency_order d
           ON d.source_database=c.source_database AND d.table_name=c.table_name
         LEFT JOIN runtime.migration_table_runs run
           ON run.source_database=c.source_database AND run.source_table=c.table_name
          AND run.source_fingerprint=c.schema_fingerprint
         WHERE c.source_database=$1 ORDER BY c.table_name",
    )
    .bind(source_database)
    .fetch_all(postgres)
    .await?;
    use sqlx::Row;
    let mut ready = Vec::new();
    let mut blocked = Vec::new();
    for row in rows {
        let table: String = row.try_get("table_name")?;
        let ownership: Option<String> = row.try_get("ownership_status")?;
        let mode: Option<String> = row.try_get("import_mode")?;
        let schema: Option<String> = row.try_get("owner_schema")?;
        let order: Option<i64> = row.try_get("creation_order")?;
        let cycle: Option<bool> = row.try_get("has_cycle")?;
        let status: Option<String> = row.try_get("import_status")?;
        let target_table: Option<String> = row.try_get("target_table")?;
        let target_ddl_applied: bool = row.try_get("target_ddl_applied")?;
        let reason = if ownership.as_deref() != Some("reviewed") {
            Some("ownership_not_reviewed")
        } else if !matches!(mode.as_deref(), Some("copy" | "rebuild")) {
            Some("import_mode_not_approved")
        } else if schema.is_none() {
            Some("target_schema_missing")
        } else if order.is_none() || cycle != Some(false) {
            Some("dependency_order_missing_or_cyclic")
        } else if status.is_none() {
            Some("migration_run_missing")
        } else if !matches!(
            status.as_deref(),
            Some("pending" | "running" | "validating" | "completed")
        ) {
            Some("migration_run_not_resumable")
        } else if !target_ddl_applied {
            Some("target_ddl_not_applied")
        } else {
            None
        };
        if let Some(reason) = reason {
            blocked.push(serde_json::json!({
                "table":table,"reason":reason,"status":status,
                "target_schema":schema,"target_table":target_table
            }));
        } else {
            ready.push(serde_json::json!({
                "table":table,"schema":schema,"target_table":target_table,
                "creation_order":order,"status":status
            }));
        }
    }
    Ok(serde_json::json!({
        "source_database":source_database,
        "ready_count":ready.len(),
        "blocked_count":blocked.len(),
        "ready":ready,
        "blocked":blocked
    }))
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
    // Publish one complete inventory generation atomically. If inspection fails,
    // the transaction rolls back and the previous catalog remains authoritative.
    let mut tx = postgres.begin().await?;
    let generation: i64 = sqlx::query_scalar(
        "INSERT INTO runtime.sqlite_inventory_runs (source_database, table_count, status) VALUES ($1, $2, 'running') RETURNING generation",
    )
    .bind(source_name)
    .bind(table_count as i64)
    .fetch_one(&mut *tx)
    .await?;

    for table_row in tables {
        let table_name: String = table_row.try_get("name")?;
        let escaped_table = table_name.replace('"', "\"\"");
        // table_xinfo includes generated/hidden columns that table_info omits.
        let pragma = format!("PRAGMA table_xinfo(\"{escaped_table}\")");
        let column_rows = sqlx::query(&pragma).fetch_all(sqlite).await?;
        let definition_row =
            sqlx::query("SELECT sql FROM sqlite_master WHERE type='table' AND name=?")
                .bind(&table_name)
                .fetch_one(sqlite)
                .await?;
        let table_definition: Option<String> = definition_row.try_get("sql")?;
        let table_options = sqlite_table_options(table_definition.as_deref());

        let mut columns = Vec::with_capacity(column_rows.len());
        let mut primary_key_columns = Vec::new();
        for column_row in column_rows {
            let name: String = column_row.try_get("name")?;
            let declared_type: String = column_row.try_get("type")?;
            let not_null: i64 = column_row.try_get("notnull")?;
            let primary_key_order: i64 = column_row.try_get("pk")?;
            let hidden: i64 = column_row.try_get("hidden")?;
            let default_value: Option<String> = column_row.try_get("dflt_value")?;
            columns.push(serde_json::json!({
                "name": name,
                "declared_type": declared_type,
                "not_null": not_null != 0,
                "default_value": default_value,
                "primary_key_order": primary_key_order,
                "hidden": hidden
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

        let escaped_table = table_name.replace('"', "\"\"");
        let foreign_key_sql = format!("PRAGMA foreign_key_list(\"{escaped_table}\")");
        let foreign_key_rows = sqlx::query(&foreign_key_sql).fetch_all(sqlite).await?;
        let mut foreign_keys = Vec::with_capacity(foreign_key_rows.len());
        for row in foreign_key_rows {
            foreign_keys.push(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "sequence": row.try_get::<i64, _>("seq")?,
                "referenced_table": row.try_get::<String, _>("table")?,
                "from_column": row.try_get::<String, _>("from")?,
                "to_column": row.try_get::<Option<String>, _>("to")?,
                "on_update": row.try_get::<String, _>("on_update")?,
                "on_delete": row.try_get::<String, _>("on_delete")?,
                "match": row.try_get::<String, _>("match")?
            }));
        }
        let foreign_keys_json = serde_json::to_value(foreign_keys)?;

        let index_list_sql = format!("PRAGMA index_list(\"{escaped_table}\")");
        let index_rows = sqlx::query(&index_list_sql).fetch_all(sqlite).await?;
        let mut indexes = Vec::with_capacity(index_rows.len());
        for index_row in index_rows {
            let index_name: String = index_row.try_get("name")?;
            let escaped_index = index_name.replace('"', "\"\"");
            let index_info_sql = format!("PRAGMA index_xinfo(\"{escaped_index}\")");
            let index_columns = sqlx::query(&index_info_sql).fetch_all(sqlite).await?;
            let mut indexed_columns = Vec::with_capacity(index_columns.len());
            for column in index_columns {
                indexed_columns.push(serde_json::json!({
                    "sequence": column.try_get::<i64, _>("seqno")?,
                    "column_id": column.try_get::<Option<i64>, _>("cid")?,
                    "column_name": column.try_get::<Option<String>, _>("name")?,
                    "descending": column.try_get::<i64, _>("desc")? != 0,
                    "collation": column.try_get::<Option<String>, _>("coll")?,
                    "is_key": column.try_get::<i64, _>("key")? != 0
                }));
            }
            let index_definition_row =
                sqlx::query("SELECT sql FROM sqlite_master WHERE type='index' AND name=?")
                    .bind(&index_name)
                    .fetch_one(sqlite)
                    .await?;
            let index_definition: Option<String> = index_definition_row.try_get("sql")?;
            indexes.push(serde_json::json!({
                "name": index_name,
                "unique": index_row.try_get::<i64, _>("unique")? != 0,
                "origin": index_row.try_get::<String, _>("origin")?,
                "partial": index_row.try_get::<i64, _>("partial")? != 0,
                "columns": indexed_columns,
                "definition": index_definition
            }));
        }
        let indexes_json = serde_json::to_value(indexes)?;
        let primary_key_json = serde_json::to_value(primary_key_columns)?;
        let fingerprint = {
            use sha2::{Digest, Sha256};
            let encoded = serde_json::to_vec(&serde_json::json!({
                "columns": columns_json,
                "primary_key": primary_key_json,
                "foreign_keys": foreign_keys_json,
                "indexes": indexes_json,
                "table_definition": table_definition.clone(),
                "table_options": table_options.clone()
            }))?;
            hex::encode(Sha256::digest(encoded))
        };

        sqlx::query(
            r#"INSERT INTO runtime.sqlite_source_catalog
               (source_database, table_name, columns, primary_key_columns, foreign_keys, indexes, table_definition, table_options, schema_fingerprint, inventory_generation, discovered_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())
               ON CONFLICT (source_database, table_name) DO UPDATE SET
                 columns = EXCLUDED.columns,
                 primary_key_columns = EXCLUDED.primary_key_columns,
                 foreign_keys = EXCLUDED.foreign_keys,
                 indexes = EXCLUDED.indexes,
                 table_definition = EXCLUDED.table_definition,
                 table_options = EXCLUDED.table_options,
                 schema_fingerprint = EXCLUDED.schema_fingerprint,
                 inventory_generation = EXCLUDED.inventory_generation,
                 discovered_at = EXCLUDED.discovered_at"#,
        )
        .bind(source_name)
        .bind(&table_name)
        .bind(sqlx::types::Json(columns_json))
        .bind(sqlx::types::Json(primary_key_json))
        .bind(sqlx::types::Json(foreign_keys_json))
        .bind(sqlx::types::Json(indexes_json))
        .bind(table_definition)
        .bind(sqlx::types::Json(table_options))
        .bind(fingerprint)
        .bind(generation)
        .execute(&mut *tx)
        .await?;
    }

    let objects = sqlx::query(
        "SELECT type, name, tbl_name, sql FROM sqlite_master WHERE type IN ('view', 'trigger') ORDER BY type, name",
    )
    .fetch_all(sqlite)
    .await?;
    for object in &objects {
        let object_type: String = object.try_get("type")?;
        let object_name: String = object.try_get("name")?;
        let table_name: String = object.try_get("tbl_name")?;
        let definition: Option<String> = object.try_get("sql")?;
        sqlx::query(
            r#"INSERT INTO runtime.sqlite_source_objects
               (source_database, object_type, object_name, table_name, definition, inventory_generation, discovered_at)
               VALUES ($1, $2, $3, $4, $5, $6, now())
               ON CONFLICT (source_database, object_type, object_name) DO UPDATE SET
                 table_name = EXCLUDED.table_name,
                 definition = EXCLUDED.definition,
                 inventory_generation = EXCLUDED.inventory_generation,
                 discovered_at = EXCLUDED.discovered_at"#,
        )
        .bind(source_name)
        .bind(object_type)
        .bind(object_name)
        .bind(table_name)
        .bind(definition)
        .bind(generation)
        .execute(&mut *tx)
        .await?;
    }

    // Remove catalog entries that disappeared from this source only after the
    // complete scan succeeded. This also handles dropped tables/views/triggers.
    sqlx::query(
        "DELETE FROM runtime.sqlite_source_catalog WHERE source_database = $1 AND inventory_generation IS DISTINCT FROM $2",
    )
    .bind(source_name)
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM runtime.sqlite_source_objects WHERE source_database = $1 AND inventory_generation IS DISTINCT FROM $2",
    )
    .bind(source_name)
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE runtime.sqlite_inventory_runs SET status = 'completed', completed_at = now() WHERE generation = $1",
    )
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    println!(
        "CRAI PostgreSQL migration inventory [{source_name}]: {} tables and {} views/triggers inspected",
        table_count,
        objects.len()
    );
    Ok(())
}

/// Parse SQLite's trailing table options independently of their order.
/// SQLite permits both "STRICT, WITHOUT ROWID" and "WITHOUT ROWID, STRICT".
fn sqlite_table_options(definition: Option<&str>) -> serde_json::Value {
    let suffix = definition
        .and_then(|sql| sql.rfind(')').map(|close| &sql[close + 1..]))
        .unwrap_or_default()
        .to_ascii_uppercase();
    let tokens = suffix
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let without_rowid = tokens.windows(2).any(|pair| pair == ["WITHOUT", "ROWID"]);
    let strict = tokens.iter().any(|token| *token == "STRICT");

    serde_json::json!({
        "without_rowid": without_rowid,
        "strict": strict
    })
}


/// Evidence execution creation with a monotonic fencing token scoped to the
/// execution row. All subsequent mutations must present this exact owner tuple.
pub async fn pg_create_query_execution(
    pool: &PgPool, id:&str, parent_execution_id:&str, query_text:&str,
    planner_version:&str, decomposed:bool, planned_queries:&[String],
    project_id:Option<&str>, backend_instance_id:&str, owner_instance_id:&str,
) -> Result<i64, sqlx::Error> {
    let normalized=query_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut tx=pool.begin().await?;
    // Serialize first creation/re-acquisition for this execution ID even when
    // no row exists yet (a row lock cannot protect the absent-row case).
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(id).execute(&mut *tx).await?;
    let token:i64=sqlx::query_scalar(
        "SELECT COALESCE(MAX(owner_fencing_token),0)+1 FROM evidence.query_executions WHERE id=$1"
    ).bind(id).fetch_one(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO evidence.query_executions
         (id,parent_execution_id,schema_version,query_text,normalized_query,planner_version,
          normalizer_version,decomposed,planned_queries_json,project_id,status,backend_instance_id,
          owner_instance_id,owner_fencing_token,lease_expires_at,retrieval_started_at)
         VALUES($1,$2,'cr-query-execution/1.0.0',$3,$4,$5,'whitespace-v1',$6,$7,$8,'planned',$9,$10,$11,
                now()+interval '300 seconds',now())"
    ).bind(id).bind(parent_execution_id).bind(query_text).bind(normalized).bind(planner_version)
     .bind(decomposed).bind(serde_json::to_value(planned_queries).unwrap_or(serde_json::json!([])))
     .bind(project_id).bind(backend_instance_id).bind(owner_instance_id).bind(token)
     .execute(&mut *tx).await?;
    let event_id = format!("query-execution:{id}:planned");
    let payload = serde_json::json!({
        "query_execution_id": id,
        "parent_execution_id": parent_execution_id,
        "project_id": project_id,
        "status": "planned",
        "planner_version": planner_version,
        "planned_query_count": planned_queries.len(),
        "owner_fencing_token": token
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &event_id,
        "evidence",
        "query_execution",
        id,
        "evidence.query_execution.planned",
        &payload,
        &event_id,
        token,
    )
    .await?;
    tx.commit().await?;
    Ok(token)
}

pub async fn pg_heartbeat_query_execution(
    pool:&PgPool,id:&str,backend_instance_id:&str,owner_instance_id:&str,token:i64
)->Result<bool,sqlx::Error>{
    let r=sqlx::query(
        "UPDATE evidence.query_executions SET lease_expires_at=now()+interval '300 seconds'
         WHERE id=$1 AND backend_instance_id=$2 AND owner_instance_id=$3
           AND owner_fencing_token=$4 AND status IN ('planned','retrieved') AND lease_expires_at>now()"
    ).bind(id).bind(backend_instance_id).bind(owner_instance_id).bind(token).execute(pool).await?;
    Ok(r.rows_affected()==1)
}

pub async fn pg_persist_retrieval_run(
    pool:&PgPool,id:&str,parent_execution_id:&str,query_execution_id:&str,
    generation_id:Option<&str>,strategy:&str,top_k:i64,metadata:&serde_json::Value,
    backend_instance_id:&str,owner_instance_id:&str,token:i64
)->Result<(),String>{
    if top_k<0 {return Err("Retrieval top_k cannot be negative".into());}
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let owned:Option<String>=sqlx::query_scalar(
        "SELECT id FROM evidence.query_executions
         WHERE id=$1 AND parent_execution_id=$2 AND status='planned'
           AND backend_instance_id=$3 AND owner_instance_id=$4 AND owner_fencing_token=$5
           AND lease_expires_at>now() FOR UPDATE"
    ).bind(query_execution_id).bind(parent_execution_id).bind(backend_instance_id)
     .bind(owner_instance_id).bind(token).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    if owned.is_none() {return Err("QUERY_EXECUTION_LEASE_LOST: retrieval persistence fenced".into());}
    sqlx::query(
        "INSERT INTO evidence.retrieval_runs
         (id,parent_execution_id,query_execution_id,schema_version,generation_id,strategy,top_k,status,metadata_json)
         VALUES($1,$2,$3,'cr-retrieval-run/1.0.0',$4,$5,$6,'completed',$7)"
    ).bind(id).bind(parent_execution_id).bind(query_execution_id).bind(generation_id)
     .bind(strategy).bind(top_k).bind(metadata).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if let Some(hits)=metadata.get("channel_hits").and_then(serde_json::Value::as_array){
        for hit in hits {
            sqlx::query(
                "INSERT INTO evidence.retrieval_channel_hits
                 (retrieval_run_id,query_index,channel,chunk_id,rank,score,distance)
                 VALUES($1,$2,$3,$4,$5,$6,$7)"
            ).bind(id).bind(hit.get("query_index").and_then(serde_json::Value::as_u64).unwrap_or(0) as i32)
             .bind(hit.get("channel").and_then(serde_json::Value::as_str).unwrap_or("unknown"))
             .bind(hit.get("chunk_id").and_then(serde_json::Value::as_str).unwrap_or(""))
             .bind(hit.get("rank").and_then(serde_json::Value::as_u64).unwrap_or(0) as i32)
             .bind(hit.get("score").and_then(serde_json::Value::as_f64))
             .bind(hit.get("distance").and_then(serde_json::Value::as_f64))
             .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        }
    }
    if let Some(reasons)=metadata.get("fallback_reasons").and_then(serde_json::Value::as_array){
        for reason in reasons.iter().filter_map(serde_json::Value::as_str){
            sqlx::query("INSERT INTO evidence.retrieval_fallbacks(retrieval_run_id,reason) VALUES($1,$2)")
             .bind(id).bind(reason).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        }
    }
    let r=sqlx::query(
        "UPDATE evidence.query_executions SET status='retrieved',retrieval_completed_at=now(),
         generation_started_at=now(),lease_expires_at=now()+interval '300 seconds'
         WHERE id=$1 AND parent_execution_id=$2 AND status='planned' AND backend_instance_id=$3
         AND owner_instance_id=$4 AND owner_fencing_token=$5 AND lease_expires_at>now()"
    ).bind(query_execution_id).bind(parent_execution_id).bind(backend_instance_id)
     .bind(owner_instance_id).bind(token).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected()!=1{return Err("QUERY_EXECUTION_LEASE_LOST: state transition fenced".into());}
    let event_id = format!("retrieval-run:{id}:completed");
    let payload = serde_json::json!({
        "retrieval_run_id": id,
        "query_execution_id": query_execution_id,
        "parent_execution_id": parent_execution_id,
        "generation_id": generation_id,
        "strategy": strategy,
        "top_k": top_k,
        "status": "completed"
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &event_id,
        "evidence",
        "retrieval_run",
        id,
        "evidence.retrieval_run.completed",
        &payload,
        &event_id,
        token,
    )
    .await
    .map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(())
}

pub async fn pg_complete_query_execution(
    pool: &PgPool,
    id: &str,
    outcome: &serde_json::Value,
    backend_instance_id: &str,
    owner_instance_id: &str,
    token: i64,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query(
        "UPDATE evidence.query_executions
         SET status='answered',outcome_json=$1,planned_queries_json='[]'::jsonb,
             generation_completed_at=COALESCE(generation_completed_at,now()),
             completed_at=now(),lease_expires_at=NULL
         WHERE id=$2 AND status='retrieved' AND backend_instance_id=$3
           AND owner_instance_id=$4 AND owner_fencing_token=$5
           AND lease_expires_at>now()",
    )
    .bind(outcome)
    .bind(id)
    .bind(backend_instance_id)
    .bind(owner_instance_id)
    .bind(token)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 {
        return Ok(false);
    }
    let event_id = format!("query-execution:{id}:answered");
    let payload = serde_json::json!({
        "query_execution_id": id,
        "status": "answered",
        "owner_fencing_token": token
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &event_id,
        "evidence",
        "query_execution",
        id,
        "evidence.query_execution.answered",
        &payload,
        &event_id,
        token,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn pg_link_execution_records_to_message(
    pool:&PgPool,message_id:&str,query_execution_id:&str,retrieval_run_id:&str
)->Result<bool,sqlx::Error>{
    let mut tx=pool.begin().await?;
    let r=sqlx::query(
        "UPDATE evidence.query_executions SET message_id=$1
         WHERE id=$2 AND (message_id IS NULL OR message_id=$1)
         AND EXISTS(SELECT 1 FROM user_domain.messages WHERE id=$1)"
    ).bind(message_id).bind(query_execution_id).execute(&mut *tx).await?;
    if r.rows_affected()!=1 {tx.rollback().await?;return Ok(false);}
    let r=sqlx::query(
        "UPDATE evidence.retrieval_runs SET message_id=$1
         WHERE id=$2 AND query_execution_id=$3 AND (message_id IS NULL OR message_id=$1)"
    ).bind(message_id).bind(retrieval_run_id).bind(query_execution_id).execute(&mut *tx).await?;
    if r.rows_affected()!=1 {tx.rollback().await?;return Ok(false);}
    let event_id = format!("query-execution:{query_execution_id}:message-linked:{message_id}");
    let payload = serde_json::json!({
        "query_execution_id": query_execution_id,
        "retrieval_run_id": retrieval_run_id,
        "message_id": message_id,
        "status": "linked"
    });
    pg_enqueue_domain_outbox(
        &mut tx,
        &event_id,
        "evidence",
        "query_execution",
        query_execution_id,
        "evidence.query_execution.message_linked",
        &payload,
        &event_id,
        1,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::sqlite_table_options;

    #[test]
    fn parses_strict_and_without_rowid_in_either_order() {
        let strict_first = sqlite_table_options(Some(
            "CREATE TABLE sample (id INTEGER PRIMARY KEY) STRICT, WITHOUT ROWID",
        ));
        assert_eq!(strict_first["strict"], true);
        assert_eq!(strict_first["without_rowid"], true);

        let without_rowid_first = sqlite_table_options(Some(
            "CREATE TABLE sample (id INTEGER PRIMARY KEY) WITHOUT ROWID, STRICT",
        ));
        assert_eq!(without_rowid_first["strict"], true);
        assert_eq!(without_rowid_first["without_rowid"], true);
    }

    #[test]
    fn does_not_detect_table_options_inside_column_definitions() {
        let options = sqlite_table_options(Some(
            "CREATE TABLE sample (strict TEXT, note TEXT DEFAULT 'WITHOUT ROWID')",
        ));
        assert_eq!(options["strict"], false);
        assert_eq!(options["without_rowid"], false);
    }

    #[test]
    fn handles_missing_table_definition() {
        let options = sqlite_table_options(None);
        assert_eq!(options["strict"], false);
        assert_eq!(options["without_rowid"], false);
    }
}

    pool:&PgPool,source_id:&str,worker:&str,generation:i64,now:i64,
    error:Option<&str>
)->Result<bool,String>{
    let result=sqlx::query(
      "UPDATE knowledge.refresh_schedules SET
         last_refresh_at_unix=CASE WHEN $5 IS NULL THEN $4 ELSE last_refresh_at_unix END,
         last_error=CASE WHEN $5 IS NULL THEN NULL ELSE left($5,4000) END,
         failure_count=CASE WHEN $5 IS NULL THEN 0 ELSE LEAST(failure_count+1,16) END,
         next_refresh_at_unix=CASE WHEN $5 IS NULL THEN $4+interval_seconds
           ELSE $4+LEAST(21600,300*(1 << LEAST(failure_count,7))) END,
         lease_owner=NULL,lease_expires_at_unix=NULL,updated_at_unix=$4
       WHERE source_id=$1 AND lease_owner=$2 AND lease_generation=$3
         AND lease_expires_at_unix>$4"
    ).bind(source_id).bind(worker).bind(generation).bind(now).bind(error)
     .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(result.rows_affected()==1)
}
pub async fn pg_complete_knowledge_refresh(
    pool: &PgPool,
    source_id: &str,
    expected_next_refresh_at: i64,
    now: i64,
    error: Option<&str>,
) -> Result<bool, String> {
    let r=sqlx::query("UPDATE knowledge.refresh_schedules SET last_refresh_at_unix=$3,last_error=$4,failure_count=CASE WHEN $4 IS NULL THEN 0 ELSE failure_count+1 END,next_refresh_at_unix=CASE WHEN $4 IS NULL THEN $3+interval_seconds ELSE $3+LEAST(interval_seconds,3600)*LEAST(failure_count+1,24) END,updated_at_unix=$3 WHERE source_id=$1 AND next_refresh_at_unix=$2")
 .bind(source_id).bind(expected_next_refresh_at).bind(now).bind(error)
 .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_upsert_knowledge_source(
    pool: &PgPool,
    s: &PgKnowledgeSource,
) -> Result<bool, String> {
    let r=sqlx::query("INSERT INTO knowledge.sources(id,canonical_url,title,publisher,domain,document_type,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(canonical_url) DO UPDATE SET title=COALESCE(EXCLUDED.title,knowledge.sources.title),publisher=COALESCE(EXCLUDED.publisher,knowledge.sources.publisher),domain=COALESCE(EXCLUDED.domain,knowledge.sources.domain),document_type=COALESCE(EXCLUDED.document_type,knowledge.sources.document_type) WHERE knowledge.sources.id=EXCLUDED.id")
 .bind(&s.id).bind(&s.canonical_url).bind(&s.title).bind(&s.publisher).bind(&s.domain).bind(&s.document_type).bind(s.created_at_unix).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
#[derive(Debug, Clone)]
pub struct PgKnowledgeAcquisitionCommit {
    pub source: PgKnowledgeSource,
    pub version_id: String,
    pub research_request_id: Option<String>,
    pub version_label: Option<String>,
    pub published_at: Option<String>,
    pub updated_at: Option<String>,
    pub content_type: Option<String>,
    pub content_sha256: String,
    pub archive_relative_path: String,
    pub acquired_at_unix: i64,
    pub candidate_id: Option<String>,
}
/// Atomically publish acquired source metadata, request/candidate state, and an outbox event.
pub async fn pg_commit_knowledge_acquisition(
    pool: &PgPool,
    c: &PgKnowledgeAcquisitionCommit,
) -> Result<(String, bool), String> {
    if c.source.id.trim().is_empty()
        || c.source.canonical_url.trim().is_empty()
        || c.version_id.trim().is_empty()
        || c.archive_relative_path.trim().is_empty()
        || !valid_sha256(&c.content_sha256)
    {
        return Err("Invalid Knowledge acquisition commit contract".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let existing: Option<String> =
        sqlx::query_scalar("SELECT id FROM knowledge.sources WHERE canonical_url=$1 FOR UPDATE")
            .bind(&c.source.canonical_url)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    let source_id = existing.unwrap_or_else(|| c.source.id.clone());
    let source_write=sqlx::query(
  "INSERT INTO knowledge.sources(id,canonical_url,title,publisher,domain,document_type,created_at_unix)
   VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(canonical_url) DO UPDATE SET
   title=COALESCE(EXCLUDED.title,knowledge.sources.title),publisher=COALESCE(EXCLUDED.publisher,knowledge.sources.publisher),
   domain=COALESCE(EXCLUDED.domain,knowledge.sources.domain),document_type=COALESCE(EXCLUDED.document_type,knowledge.sources.document_type)
   WHERE knowledge.sources.id=EXCLUDED.id"
 ).bind(&source_id).bind(&c.source.canonical_url).bind(&c.source.title).bind(&c.source.publisher)
  .bind(&c.source.domain).bind(&c.source.document_type).bind(c.source.created_at_unix)
  .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if source_write.rows_affected() != 1 {
        return Err("KNOWLEDGE_SOURCE_IDENTITY_CONFLICT".into());
    }
    let predecessor:Option<String>=sqlx::query_scalar(
  "SELECT id FROM knowledge.source_versions WHERE source_id=$1 ORDER BY acquired_at_unix DESC,id DESC LIMIT 1"
 ).bind(&source_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let version=sqlx::query(
  "INSERT INTO knowledge.source_versions(id,source_id,research_request_id,predecessor_version_id,version_label,published_at,updated_at,acquired_at_unix,content_type,content_sha256,archive_relative_path,acquisition_status)
   VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,lower($10),$11,'complete') ON CONFLICT(source_id,content_sha256) DO NOTHING"
 ).bind(&c.version_id).bind(&source_id).bind(&c.research_request_id).bind(&predecessor)
  .bind(&c.version_label).bind(&c.published_at).bind(&c.updated_at).bind(c.acquired_at_unix)
  .bind(&c.content_type).bind(&c.content_sha256).bind(&c.archive_relative_path)
  .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let duplicate = version.rows_affected() == 0;
    let persisted_version = if duplicate {
        sqlx::query_scalar("SELECT id FROM knowledge.source_versions WHERE source_id=$1 AND content_sha256=lower($2)")
   .bind(&source_id).bind(&c.content_sha256).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?
    } else {
        c.version_id.clone()
    };
    if let Some(request_id) = c.research_request_id.as_deref() {
        let r=sqlx::query("UPDATE knowledge.research_requests SET status='completed',error=NULL,updated_at_unix=$2 WHERE id=$1 AND status IN ('pending','searching','completed')")
   .bind(request_id).bind(c.acquired_at_unix).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if r.rows_affected() != 1 {
            return Err("KNOWLEDGE_REQUEST_CONFLICT: request missing or not completable".into());
        }
    }
    if let Some(candidate_id) = c.candidate_id.as_deref() {
        let r=sqlx::query("UPDATE knowledge.research_candidates SET status='acquired' WHERE id=$1 AND research_request_id IS NOT DISTINCT FROM $2 AND canonical_url=$3 AND status IN ('discovered','selected','acquired')")
   .bind(candidate_id).bind(&c.research_request_id).bind(&c.source.canonical_url)
   .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if r.rows_affected() != 1 {
            return Err("KNOWLEDGE_CANDIDATE_CONFLICT: candidate identity mismatch".into());
        }
    }
    if !duplicate {
        let event_id = uuid::Uuid::new_v4().to_string();
        let payload = serde_json::json!({"source_id":source_id,"source_version_id":persisted_version,
      "canonical_url":c.source.canonical_url,"sha256":c.content_sha256,"archive_relative_path":c.archive_relative_path});
        sqlx::query("INSERT INTO runtime.outbox_events(event_id,aggregate_type,aggregate_id,event_type,payload,available_at,created_at) VALUES($1,'knowledge_source',$2,'knowledge.source_acquired',$3,now(),now())")
          .bind(event_id).bind(&source_id).bind(payload).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok((persisted_version, duplicate))
}

pub async fn pg_create_knowledge_source_version(
    pool: &PgPool,
    v: &PgKnowledgeSourceVersion,
) -> Result<bool, String> {
    if v.content_sha256.len() != 64
        || !v.content_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(
            v.acquisition_status.as_str(),
            "complete" | "partial" | "failed"
        )
    {
        return Err("Invalid Knowledge source version digest or status".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.source_versions(id,source_id,research_request_id,predecessor_version_id,acquired_at_unix,content_sha256,archive_relative_path,acquisition_status) VALUES($1,$2,$3,$4,$5,lower($6),$7,$8) ON CONFLICT(source_id,content_sha256) DO NOTHING")
 .bind(&v.id).bind(&v.source_id).bind(&v.research_request_id).bind(&v.predecessor_version_id).bind(v.acquired_at_unix).bind(&v.content_sha256).bind(&v.archive_relative_path).bind(&v.acquisition_status).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_create_knowledge_artifact(
    pool: &PgPool,
    a: &PgKnowledgeArtifact,
) -> Result<bool, String> {
    use sha2::Digest;
    if a.content_sha256.len() != 64
        || !a.content_sha256.bytes().all(|b| b.is_ascii_hexdigit())
        || !matches!(
            a.artifact_type.as_str(),
            "extracted_text" | "structured_knowledge"
        )
    {
        return Err("Invalid Knowledge artifact type or digest".into());
    }
    let digest = format!("{:x}", sha2::Sha256::digest(a.content.as_bytes()));
    if !digest.eq_ignore_ascii_case(&a.content_sha256) {
        return Err("Knowledge artifact content SHA-256 does not match supplied digest".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.artifacts(id,source_version_id,artifact_type,format,content,content_sha256,created_at_unix) VALUES($1,$2,$3,$4,$5,lower($6),$7) ON CONFLICT(source_version_id,artifact_type,content_sha256) DO NOTHING")
 .bind(&a.id).bind(&a.source_version_id).bind(&a.artifact_type).bind(&a.format).bind(&a.content).bind(&a.content_sha256).bind(a.created_at_unix).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
#[derive(Debug, Clone)]
pub struct PgNativeRuntimeTelemetry {
    pub id: String,
    pub project_id: String,
    pub runtime_instance_id: String,
    pub model_fingerprint: String,
    pub process_id: i64,
    pub observed_at_unix_ms: i64,
    pub kv_capacity_bytes: Option<i64>,
    pub kv_used_bytes: Option<i64>,
    pub kv_occupied_cells: Option<i64>,
    pub kv_total_cells: Option<i64>,
    pub kv_type_k: Option<String>,
    pub kv_type_v: Option<String>,
    pub moe_cache_capacity_bytes: Option<i64>,
    pub moe_cache_resident_bytes: Option<i64>,
    pub moe_cache_hits: Option<i64>,
    pub moe_cache_misses: Option<i64>,
    pub moe_cache_evictions: Option<i64>,
    pub moe_cpu_fallbacks: Option<i64>,
    pub moe_transfer_bytes: Option<i64>,
    pub moe_transfer_duration_us: Option<i64>,
    pub moe_prefetch_hits: Option<i64>,
    pub moe_prefetch_misses: Option<i64>,
    pub created_at_unix: i64,
}
#[derive(Debug, Clone)]
pub struct PgNativeMoeLayerTelemetry {
    pub layer_index: i64,
    pub expert_count: i64,
    pub resident_expert_count: i64,
    pub invocation_count: i64,
    pub cache_hit_count: i64,
    pub cache_miss_count: i64,
    pub eviction_count: i64,
    pub transfer_bytes: i64,
    pub transfer_duration_us: i64,
    pub cpu_fallback_count: i64,
}
pub async fn pg_record_native_runtime_telemetry(
    pool: &PgPool,
    t: &PgNativeRuntimeTelemetry,
    layers: &[PgNativeMoeLayerTelemetry],
) -> Result<bool, String> {
    if t.project_id.trim().is_empty()
        || t.runtime_instance_id.trim().is_empty()
        || t.model_fingerprint.trim().is_empty()
        || t.process_id <= 0
        || t.observed_at_unix_ms <= 0
        || layers.len() > 256
        || [
            t.kv_capacity_bytes,
            t.kv_used_bytes,
            t.kv_occupied_cells,
            t.kv_total_cells,
            t.moe_cache_capacity_bytes,
            t.moe_cache_resident_bytes,
            t.moe_cache_hits,
            t.moe_cache_misses,
            t.moe_cache_evictions,
            t.moe_cpu_fallbacks,
            t.moe_transfer_bytes,
            t.moe_transfer_duration_us,
            t.moe_prefetch_hits,
            t.moe_prefetch_misses,
        ]
        .iter()
        .flatten()
        .any(|v| *v < 0)
        || t.kv_used_bytes
            .zip(t.kv_capacity_bytes)
            .is_some_and(|(u, c)| u < 0 || c < 0 || u > c)
        || t.kv_occupied_cells
            .zip(t.kv_total_cells)
            .is_some_and(|(u, c)| u < 0 || c < 0 || u > c)
        || t.moe_cache_resident_bytes
            .zip(t.moe_cache_capacity_bytes)
            .is_some_and(|(u, c)| u < 0 || c < 0 || u > c)
        || [
            t.moe_cache_hits,
            t.moe_cache_misses,
            t.moe_cache_evictions,
            t.moe_cpu_fallbacks,
            t.moe_transfer_bytes,
            t.moe_transfer_duration_us,
            t.moe_prefetch_hits,
            t.moe_prefetch_misses,
        ]
        .iter()
        .flatten()
        .any(|v| *v < 0)
    {
        return Err("Invalid native Runtime telemetry values".into());
    }
    let mut seen = std::collections::HashSet::new();
    if layers.iter().any(|l| {
        l.layer_index < 0
            || l.expert_count < 0
            || l.resident_expert_count < 0
            || l.resident_expert_count > l.expert_count
            || [
                l.invocation_count,
                l.cache_hit_count,
                l.cache_miss_count,
                l.eviction_count,
                l.transfer_bytes,
                l.transfer_duration_us,
                l.cpu_fallback_count,
            ]
            .iter()
            .any(|v| *v < 0)
            || !seen.insert(l.layer_index)
    }) {
        return Err("Invalid or duplicate MoE layer telemetry".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let r = sqlx::query(
        r#"INSERT INTO telemetry.native_runtime_telemetry
  (id,project_id,runtime_instance_id,model_fingerprint,process_id,observed_at_unix_ms,
   kv_capacity_bytes,kv_used_bytes,kv_occupied_cells,kv_total_cells,kv_type_k,kv_type_v,
   moe_cache_capacity_bytes,moe_cache_resident_bytes,moe_cache_hits,moe_cache_misses,
   moe_cache_evictions,moe_cpu_fallbacks,moe_transfer_bytes,moe_transfer_duration_us,
   moe_prefetch_hits,moe_prefetch_misses,layer_count,created_at_unix)
  VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24)
  ON CONFLICT(project_id,runtime_instance_id,observed_at_unix_ms) DO NOTHING"#,
    )
    .bind(&t.id)
    .bind(&t.project_id)
    .bind(&t.runtime_instance_id)
    .bind(&t.model_fingerprint)
    .bind(t.process_id)
    .bind(t.observed_at_unix_ms)
    .bind(t.kv_capacity_bytes)
    .bind(t.kv_used_bytes)
    .bind(t.kv_occupied_cells)
    .bind(t.kv_total_cells)
    .bind(&t.kv_type_k)
    .bind(&t.kv_type_v)
    .bind(t.moe_cache_capacity_bytes)
    .bind(t.moe_cache_resident_bytes)
    .bind(t.moe_cache_hits)
    .bind(t.moe_cache_misses)
    .bind(t.moe_cache_evictions)
    .bind(t.moe_cpu_fallbacks)
    .bind(t.moe_transfer_bytes)
    .bind(t.moe_transfer_duration_us)
    .bind(t.moe_prefetch_hits)
    .bind(t.moe_prefetch_misses)
    .bind(layers.len() as i64)
    .bind(t.created_at_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if r.rows_affected() == 0 {
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }
    for l in layers {
        sqlx::query("INSERT INTO telemetry.native_moe_layer_telemetry(telemetry_id,layer_index,expert_count,resident_expert_count,invocation_count,cache_hit_count,cache_miss_count,eviction_count,transfer_bytes,transfer_duration_us,cpu_fallback_count) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
   .bind(&t.id).bind(l.layer_index).bind(l.expert_count).bind(l.resident_expert_count)
   .bind(l.invocation_count).bind(l.cache_hit_count).bind(l.cache_miss_count).bind(l.eviction_count)
   .bind(l.transfer_bytes).bind(l.transfer_duration_us).bind(l.cpu_fallback_count)
   .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}
#[derive(Debug,Clone)]
pub struct PgKnowledgeArtifactTerm {
    pub section_index:i64,
    pub term:String,
    pub term_frequency:i64,
}
#[derive(Debug,Clone)]
pub struct PgKnowledgeArtifactClaim {
    pub id:String,
    pub claim_text:String,
    pub evidence_reference:String,
}
/// Persist an artifact, its term index, and extracted claims as one PostgreSQL unit.
pub async fn pg_commit_knowledge_artifact(
    pool:&PgPool,
    artifact:&PgKnowledgeArtifact,
    terms:&[PgKnowledgeArtifactTerm],
    claims:&[PgKnowledgeArtifactClaim],
)->Result<String,String>{
    use sha2::Digest;
    if artifact.id.trim().is_empty()||artifact.source_version_id.trim().is_empty()
        ||artifact.content_sha256.len()!=64
        ||!artifact.content_sha256.bytes().all(|b|b.is_ascii_hexdigit())
        ||!matches!(artifact.artifact_type.as_str(),"extracted_text"|"structured_knowledge")
        ||terms.iter().any(|t|t.section_index<0||t.term.trim().is_empty()||t.term_frequency<=0)
        ||claims.iter().any(|c|c.id.trim().is_empty()||c.claim_text.trim().is_empty())
    {return Err("Invalid Knowledge artifact commit contract".into());}
    let digest=format!("{:x}",sha2::Sha256::digest(artifact.content.as_bytes()));
    if !digest.eq_ignore_ascii_case(&artifact.content_sha256){return Err("Knowledge artifact SHA-256 mismatch".into());}
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let inserted=sqlx::query(
      "INSERT INTO knowledge.artifacts(id,source_version_id,artifact_type,format,content,content_sha256,created_at_unix)
       VALUES($1,$2,$3,$4,$5,lower($6),$7) ON CONFLICT(source_version_id,artifact_type,content_sha256) DO NOTHING"
    ).bind(&artifact.id).bind(&artifact.source_version_id).bind(&artifact.artifact_type)
     .bind(&artifact.format).bind(&artifact.content).bind(&artifact.content_sha256).bind(artifact.created_at_unix)
     .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    let persisted_id=if inserted.rows_affected()==1{artifact.id.clone()}else{
      sqlx::query_scalar::<_,String>(
       "SELECT id FROM knowledge.artifacts WHERE source_version_id=$1 AND artifact_type=$2 AND content_sha256=lower($3) FOR UPDATE"
      ).bind(&artifact.source_version_id).bind(&artifact.artifact_type).bind(&artifact.content_sha256)
       .fetch_one(&mut *tx).await.map_err(|e|e.to_string())?
    };
    for term in terms{
      sqlx::query("INSERT INTO knowledge.artifact_terms(artifact_id,section_index,term,term_frequency) VALUES($1,$2,$3,$4) ON CONFLICT(artifact_id,section_index,term) DO UPDATE SET term_frequency=GREATEST(knowledge.artifact_terms.term_frequency,EXCLUDED.term_frequency)")
       .bind(&persisted_id).bind(term.section_index).bind(&term.term).bind(term.term_frequency)
       .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    for claim in claims{
      sqlx::query("INSERT INTO knowledge.claims(id,artifact_id,claim_text,evidence_reference,validation_status,validation_notes,created_at_unix) VALUES($1,$2,$3,$4,'unverified','LLM extracted; exact quote matched source section. Independent validation remains required.',$5) ON CONFLICT(id) DO NOTHING")
       .bind(&claim.id).bind(&persisted_id).bind(&claim.claim_text).bind(&claim.evidence_reference).bind(artifact.created_at_unix)
       .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(persisted_id)
}
pub async fn pg_create_knowledge_claim(
    pool: &PgPool,
    id: &str,
    artifact_id: &str,
    claim_text: &str,
    evidence_reference: Option<&str>,
    created_at: i64,
) -> Result<bool, String> {
    if claim_text.trim().is_empty() {
        return Err("Knowledge claim text is empty".into());
    }
    let r=sqlx::query("INSERT INTO knowledge.claims(id,artifact_id,claim_text,evidence_reference,validation_status,created_at_unix) VALUES($1,$2,$3,$4,'unverified',$5) ON CONFLICT(id) DO NOTHING")
 .bind(id).bind(artifact_id).bind(claim_text).bind(evidence_reference).bind(created_at)
 .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}
pub async fn pg_record_knowledge_claim_review(
    pool: &PgPool,
    id: &str,
    claim_id: &str,
    reviewer: &str,
    assessment: &str,
    rationale: &str,
    evidence_quote: Option<&str>,
    created_at: i64,
) -> Result<bool, String> {
    if !["supported", "contradicted", "insufficient", "conflicted"].contains(&assessment)
        || reviewer.trim().is_empty()
        || rationale.trim().is_empty()
    {
        return Err("Invalid Knowledge claim review".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let r=sqlx::query("INSERT INTO knowledge.claim_reviews(id,claim_id,reviewer,assessment,rationale,evidence_quote,created_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(id) DO NOTHING")
 .bind(id).bind(claim_id).bind(reviewer).bind(assessment).bind(rationale).bind(evidence_quote).bind(created_at)
 .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected() == 0 {
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }
    let status = match assessment {
        "supported" => "verified",
        "contradicted" | "conflicted" => "conflicted",
        _ => "unverified",
    };
    sqlx::query("UPDATE knowledge.claims SET validation_status=$2,validation_notes=$3 WHERE id=$1")
        .bind(claim_id)
        .bind(status)
        .bind(rationale)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}
pub async fn pg_list_knowledge_claim_reviews(
    pool: &PgPool,
    claim_id: &str,
    limit: i64,
) -> Result<Vec<(String, String, String, String, Option<String>, i64)>, sqlx::Error> {
    sqlx::query_as("SELECT id,reviewer,assessment,rationale,evidence_quote,created_at_unix FROM knowledge.claim_reviews WHERE claim_id=$1 ORDER BY created_at_unix DESC,id DESC LIMIT $2")
 .bind(claim_id).bind(limit.clamp(1,1000)).fetch_all(pool).await
}
#[derive(Debug, Clone)]
pub struct PgDomainTableChecksum {
    pub domain: String,
    pub table_name: String,
    pub source_row_count: i64,
    pub target_row_count: i64,
    pub source_digest: String,
    pub target_digest: String,
    pub source_revision: i64,
    pub imported_revision: i64,
}
fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
pub async fn pg_set_domain_cutover_requirements(
    pool: &PgPool,
    domain: &str,
    required_tables: &[String],
    minimum_rollback_seconds: i64,
) -> Result<(), String> {
    if !matches!(
        domain,
        "user" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) || required_tables.len() > 512
        || required_tables
            .iter()
            .any(|t| t.trim().is_empty() || t.len() > 256)
        || minimum_rollback_seconds < 0
        || minimum_rollback_seconds > 2_592_000
    {
        return Err("Invalid domain cutover requirements".into());
    }
    let value = serde_json::Value::Array(
        required_tables
            .iter()
            .cloned()
            .map(serde_json::Value::String)
            .collect(),
    );
    sqlx::query("INSERT INTO runtime.domain_cutover_requirements(domain,required_tables,minimum_rollback_seconds) VALUES($1,$2,$3) ON CONFLICT(domain) DO UPDATE SET required_tables=EXCLUDED.required_tables,minimum_rollback_seconds=EXCLUDED.minimum_rollback_seconds,updated_at=now()")
  .bind(domain).bind(value).bind(minimum_rollback_seconds).execute(pool).await.map_err(|e|e.to_string())?;
    Ok(())
}

/// Build table-level domain checksums from the immutable per-batch data
/// digests recorded only after source/target readback equality was verified.
/// This does not trust row counts alone: every committed batch digest is
/// included in order, together with its batch number and row count.
pub async fn pg_generate_domain_table_checksums(
    pool: &PgPool,
    domain: &str,
) -> Result<Vec<PgDomainTableChecksum>, String> {
    if !matches!(
        domain,
        "user" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) {
        return Err("Invalid checksum domain".into());
    }
    let schemas: &[&str] = match domain {
        "user" => &["user_domain"],
        "agent" => &["agent"],
        "runtime" => &["runtime"],
        "evidence" => &["evidence"],
        "knowledge" => &["knowledge"],
        "telemetry" => &["telemetry"],
        _ => unreachable!(),
    };
    let rows = sqlx::query(
        "SELECT r.migration_key,r.target_schema,r.target_table,r.status,r.rows_read,r.rows_written,
          r.source_fingerprint,l.batch_number,l.rows_read AS batch_rows,
          l.source_checksum_sha256,l.target_checksum_sha256,l.status AS batch_status
   FROM runtime.migration_table_runs r
   LEFT JOIN runtime.migration_batch_ledger l ON l.migration_key=r.migration_key
   WHERE r.target_schema=ANY($1) AND r.import_mode IN ('copy','rebuild')
   ORDER BY r.target_schema,r.target_table,l.batch_number",
    )
    .bind(schemas)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    use sha2::Digest;
    use sqlx::Row;
    let mut grouped: std::collections::BTreeMap<(String, String), Vec<sqlx::postgres::PgRow>> =
        std::collections::BTreeMap::new();
    for row in rows {
        let key = (
            row.try_get::<String, _>("target_schema")
                .map_err(|e| e.to_string())?,
            row.try_get::<String, _>("target_table")
                .map_err(|e| e.to_string())?,
        );
        grouped.entry(key).or_default().push(row);
    }
    let mut results = Vec::new();
    for ((schema, table), items) in grouped {
        let first = &items[0];
        let run_status: String = first.try_get("status").map_err(|e| e.to_string())?;
        if run_status != "completed" {
            return Err(format!(
                "DOMAIN_CHECKSUM_INCOMPLETE: {schema}.{table} import status is {run_status}"
            ));
        }
        let source_rows: i64 = first.try_get("rows_read").map_err(|e| e.to_string())?;
        let target_rows: i64 = first.try_get("rows_written").map_err(|e| e.to_string())?;
        let fingerprint: String = first
            .try_get("source_fingerprint")
            .map_err(|e| e.to_string())?;
        let mut hasher = sha2::Sha256::new();
        hasher.update(b"CRAI-DOMAIN-TABLE-BATCH-CHECKSUM-V1");
        hasher.update(schema.as_bytes());
        hasher.update([0]);
        hasher.update(table.as_bytes());
        hasher.update([0]);
        hasher.update(fingerprint.as_bytes());
        let mut batch_count = 0_i64;
        let mut batch_rows = 0_i64;
        for row in &items {
            let number: Option<i64> = row.try_get("batch_number").map_err(|e| e.to_string())?;
            let Some(number) = number else {
                continue;
            };
            let status: String = row.try_get("batch_status").map_err(|e| e.to_string())?;
            let source: Option<String> = row
                .try_get("source_checksum_sha256")
                .map_err(|e| e.to_string())?;
            let target: Option<String> = row
                .try_get("target_checksum_sha256")
                .map_err(|e| e.to_string())?;
            let count: i64 = row.try_get("batch_rows").map_err(|e| e.to_string())?;
            if status != "committed" && status != "validated" {
                return Err(format!(
                    "DOMAIN_CHECKSUM_INCOMPLETE: {schema}.{table} batch {number} status {status}"
                ));
            }
            let (Some(source), Some(target)) = (source, target) else {
                return Err(format!(
                    "DOMAIN_CHECKSUM_MISSING: {schema}.{table} batch {number} has no digest"
                ));
            };
            if source != target || !valid_sha256(&source) {
                return Err(format!(
                    "DOMAIN_CHECKSUM_MISMATCH: {schema}.{table} batch {number}"
                ));
            }
            hasher.update(number.to_be_bytes());
            hasher.update(count.to_be_bytes());
            hasher.update(source.as_bytes());
            batch_count += 1;
            batch_rows += count;
        }
        if batch_count == 0 || batch_rows != source_rows || source_rows != target_rows {
            return Err(format!("DOMAIN_CHECKSUM_INCOMPLETE: {schema}.{table} batches={batch_count} batch_rows={batch_rows} source_rows={source_rows} target_rows={target_rows}"));
        }
        let digest = hex::encode(hasher.finalize());
        let table_domain = domain.to_owned();
        let checksum = PgDomainTableChecksum {
            domain: table_domain,
            table_name: format!("{schema}.{table}"),
            source_row_count: source_rows,
            target_row_count: target_rows,
            source_digest: digest.clone(),
            target_digest: digest,
            source_revision: source_rows,
            imported_revision: target_rows,
        };
        pg_record_domain_table_checksum(pool, &checksum).await?;
        results.push(checksum);
    }
    if results.is_empty() {
        return Err(format!(
            "DOMAIN_CHECKSUM_EMPTY: no completed imported tables for {domain}"
        ));
    }
    Ok(results)
}

pub async fn pg_record_domain_table_checksum(
    pool: &PgPool,
    c: &PgDomainTableChecksum,
) -> Result<bool, String> {
    if !matches!(
        c.domain.as_str(),
        "user" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) || c.table_name.trim().is_empty()
        || c.table_name.len() > 256
        || c.source_row_count < 0
        || c.target_row_count < 0
        || c.source_revision < 0
        || c.imported_revision < 0
        || c.imported_revision > c.source_revision
        || !valid_sha256(&c.source_digest)
        || !valid_sha256(&c.target_digest)
    {
        return Err("Invalid domain/table checksum contract".into());
    }
    let r=sqlx::query(
  r#"INSERT INTO runtime.domain_table_checksums
   (domain,table_name,source_row_count,target_row_count,source_digest,target_digest,source_revision,imported_revision)
   VALUES($1,$2,$3,$4,lower($5),lower($6),$7,$8)
   ON CONFLICT(domain,table_name) DO UPDATE SET
    source_row_count=EXCLUDED.source_row_count,target_row_count=EXCLUDED.target_row_count,
    source_digest=EXCLUDED.source_digest,target_digest=EXCLUDED.target_digest,
    source_revision=EXCLUDED.source_revision,imported_revision=EXCLUDED.imported_revision,verified_at=now()
   WHERE runtime.domain_table_checksums.source_revision<=EXCLUDED.source_revision"#
 ).bind(&c.domain).bind(&c.table_name).bind(c.source_row_count).bind(c.target_row_count)
  .bind(&c.source_digest).bind(&c.target_digest).bind(c.source_revision).bind(c.imported_revision)
  .execute(pool).await.map_err(|e|e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_verify_domain_content_parity(
    pool: &PgPool,
    domain: &str,
    source_instance: &str,
    source_revision: i64,
) -> Result<bool, String> {
    if !matches!(
        domain,
        "user" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) || source_instance.trim().is_empty()
        || source_revision < 0
    {
        return Err("Invalid domain parity identity".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let checks=sqlx::query(
  "SELECT COUNT(*)::bigint AS total,COUNT(*) FILTER(WHERE source_row_count=target_row_count AND source_digest=target_digest AND source_revision=$2 AND imported_revision=$2)::bigint AS matching FROM runtime.domain_table_checksums WHERE domain=$1"
 ).bind(domain).bind(source_revision).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    use sqlx::Row;
    let total: i64 = checks.try_get("total").map_err(|e| e.to_string())?;
    let matching: i64 = checks.try_get("matching").map_err(|e| e.to_string())?;
    let required: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT required_tables FROM runtime.domain_cutover_requirements WHERE domain=$1",
    )
    .bind(domain)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    let required_count = required
        .as_ref()
        .and_then(|v| v.as_array())
        .map_or(0, |v| v.len()) as i64;
    let present_required:i64=sqlx::query_scalar(
  "SELECT COUNT(*)::bigint FROM runtime.domain_table_checksums c WHERE c.domain=$1 AND c.source_revision=$2 AND c.imported_revision=$2 AND c.source_row_count=c.target_row_count AND c.source_digest=c.target_digest AND (NOT EXISTS(SELECT 1 FROM runtime.domain_cutover_requirements r WHERE r.domain=$1) OR c.table_name IN (SELECT jsonb_array_elements_text(required_tables) FROM runtime.domain_cutover_requirements WHERE domain=$1))"
 ).bind(domain).bind(source_revision).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let ok = total > 0 && matching == total && present_required >= required_count;
    sqlx::query(
  r#"INSERT INTO runtime.domain_migration_state(domain,source_instance,source_revision,imported_revision,source_row_count,target_row_count,source_digest,target_digest,parity_verified_at,status,updated_at)
   SELECT $1,$2,$3,$3,COALESCE(SUM(source_row_count),0),COALESCE(SUM(target_row_count),0),
    CASE WHEN $4 THEN string_agg(table_name||':'||source_digest,',' ORDER BY table_name) ELSE NULL END,
    CASE WHEN $4 THEN string_agg(table_name||':'||target_digest,',' ORDER BY table_name) ELSE NULL END,
    CASE WHEN $4 THEN now() ELSE NULL END,CASE WHEN $4 THEN 'parity_verified' ELSE 'parity_failed' END,now()
   FROM runtime.domain_table_checksums WHERE domain=$1 AND source_revision=$3 AND imported_revision=$3
   ON CONFLICT(domain) DO UPDATE SET source_instance=EXCLUDED.source_instance,source_revision=EXCLUDED.source_revision,
    imported_revision=EXCLUDED.imported_revision,source_row_count=EXCLUDED.source_row_count,target_row_count=EXCLUDED.target_row_count,
    source_digest=EXCLUDED.source_digest,target_digest=EXCLUDED.target_digest,parity_verified_at=EXCLUDED.parity_verified_at,
    status=EXCLUDED.status,updated_at=now()
   WHERE runtime.domain_migration_state.status NOT IN ('frozen','cutover')"#
 ).bind(domain).bind(source_instance).bind(source_revision).bind(ok).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(ok)
}

pub async fn pg_freeze_domain_writes(
    pool: &PgPool,
    domain: &str,
    actor: &str,
    reason: &str,
) -> Result<bool, String> {
    if actor.trim().is_empty() || reason.trim().is_empty() {
        return Err("Cutover freeze requires actor and reason".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let r=sqlx::query("UPDATE runtime.domain_migration_state SET status='frozen',writes_frozen_at=now(),updated_at=now() WHERE domain=$1 AND status='parity_verified' AND source_digest IS NOT NULL AND source_digest=target_digest")
  .bind(domain).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected() == 1 {
        sqlx::query("INSERT INTO runtime.domain_cutover_audit(domain,action,actor,reason,source_digest,target_digest) SELECT domain,'freeze',$2,$3,source_digest,target_digest FROM runtime.domain_migration_state WHERE domain=$1")
   .bind(domain).bind(actor).bind(reason).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_rollback_domain_cutover(
    pool: &PgPool,
    domain: &str,
    actor: &str,
    reason: &str,
) -> Result<bool, String> {
    if actor.trim().is_empty() || reason.trim().is_empty() {
        return Err("Rollback requires actor and reason".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let r=sqlx::query("UPDATE runtime.domain_migration_state SET status='rollback',updated_at=now() WHERE domain=$1 AND status='cutover' AND rollback_window_until>now()")
  .bind(domain).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected() == 1 {
        sqlx::query("INSERT INTO runtime.domain_cutover_audit(domain,action,actor,reason,source_digest,target_digest) SELECT domain,'rollback',$2,$3,source_digest,target_digest FROM runtime.domain_migration_state WHERE domain=$1")
   .bind(domain).bind(actor).bind(reason).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(r.rows_affected() == 1)
}

pub async fn pg_approve_domain_cutover(
    pool: &PgPool,
    domain: &str,
    actor: &str,
    reason: &str,
    rollback_seconds: i64,
) -> Result<bool, String> {
    if actor.trim().is_empty()
        || reason.trim().is_empty()
        || rollback_seconds < 3600
        || rollback_seconds > 2_592_000
    {
        return Err(
            "Cutover approval requires actor, reason and a 1-hour to 30-day rollback window".into(),
        );
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let r=sqlx::query("UPDATE runtime.domain_migration_state SET status='cutover',cutover_approved_at=now(),rollback_window_until=now()+($2::bigint*interval '1 second'),updated_at=now() WHERE domain=$1 AND status='frozen' AND writes_frozen_at IS NOT NULL AND source_digest=target_digest")
  .bind(domain).bind(rollback_seconds).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    if r.rows_affected() == 1 {
        sqlx::query("INSERT INTO runtime.domain_cutover_audit(domain,action,actor,reason,source_digest,target_digest) SELECT domain,'cutover',$2,$3,source_digest,target_digest FROM runtime.domain_migration_state WHERE domain=$1")
   .bind(domain).bind(actor).bind(reason).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(r.rows_affected() == 1)
}

/// Durable Agent execution identity and lifecycle state.
#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentRun {
    pub id: String,
    pub parent_execution_id: Option<String>,
    pub project_id: String,
    pub conversation_id: Option<String>,
    pub status: String,
    pub request_text: String,
    pub request_payload_json: serde_json::Value,
    pub initial_answer: String,
    pub tool_feedback_text: String,
    pub final_answer: String,
    pub actions_json: serde_json::Value,
    pub result_json: serde_json::Value,
    pub error_text: Option<String>,
    pub started_at_unix: i64,
    pub updated_at_unix: i64,
    pub finished_at_unix: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentRoleState {
    pub run_id: String,
    pub project_id: String,
    pub role: String,
    pub stage: String,
    pub cycle: i64,
    pub status: String,
    pub output_json: serde_json::Value,
    pub started_at_unix: i64,
    pub updated_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentExecutionState {
    pub run_id: String,
    pub project_id: String,
    pub plan_json: serde_json::Value,
    pub current_stage: String,
    pub current_round: i64,
    pub current_action_index: i64,
    pub stage_budget_seconds: i64,
    pub stage_started_at_unix: i64,
    pub deadline_at_unix: i64,
    pub updated_at_unix: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PgAgentCheckpoint {
    pub id: String,
    pub run_id: String,
    pub project_id: String,
    pub action_round: i64,
    pub action_index: i64,
    pub action_type: String,
    pub action_json: serde_json::Value,
    pub result_json: serde_json::Value,
    pub created_at_unix: i64,
}

/// Create a run once. A duplicate ID is an error, never an implicit overwrite.
pub async fn pg_create_agent_run(pool: &PgPool, run: &PgAgentRun) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO agent.agent_runs
           (id,parent_execution_id,project_id,conversation_id,status,request_text,
            request_payload_json,initial_answer,tool_feedback_text,final_answer,
            actions_json,result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)"#,
    )
    .bind(&run.id)
    .bind(&run.parent_execution_id)
    .bind(&run.project_id)
    .bind(&run.conversation_id)
    .bind(&run.status)
    .bind(&run.request_text)
    .bind(&run.request_payload_json)
    .bind(&run.initial_answer)
    .bind(&run.tool_feedback_text)
    .bind(&run.final_answer)
    .bind(&run.actions_json)
    .bind(&run.result_json)
    .bind(&run.error_text)
    .bind(run.started_at_unix)
    .bind(run.updated_at_unix)
    .bind(run.finished_at_unix)
    .execute(pool)
    .await?;
    Ok(())
}

/// Update lifecycle fields without allowing project/run identity reassignment.
pub async fn pg_update_agent_run_status(
    pool: &PgPool,
    run_id: &str,
    project_id: &str,
    status: &str,
    updated_at_unix: i64,
    finished_at_unix: Option<i64>,
    error_text: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE agent.agent_runs SET status=$3,updated_at_unix=$4,
           finished_at_unix=$5,error_text=$6
           WHERE id=$1 AND project_id=$2"#,
    )
    .bind(run_id)
    .bind(project_id)
    .bind(status)
    .bind(updated_at_unix)
    .bind(finished_at_unix)
    .bind(error_text)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Persist revisioned specialist state. Existing run/project ownership is immutable.
pub async fn pg_save_agent_role_state(
    pool: &PgPool,
    state: &PgAgentRoleState,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"INSERT INTO agent.agent_run_role_states
           (run_id,project_id,role,stage,cycle,status,output_json,revision,started_at_unix,updated_at_unix)
           SELECT $1,$2,$3,$4,$5,$6,$7,1,$8,$9
           WHERE EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)
           ON CONFLICT(run_id,role,stage,cycle) DO UPDATE SET
             status=EXCLUDED.status,output_json=EXCLUDED.output_json,
             revision=agent.agent_run_role_states.revision+1,
             updated_at_unix=EXCLUDED.updated_at_unix
           WHERE agent.agent_run_role_states.project_id=EXCLUDED.project_id"#,
    ).bind(&state.run_id).bind(&state.project_id).bind(&state.role).bind(&state.stage)
     .bind(state.cycle).bind(&state.status).bind(&state.output_json)
     .bind(state.started_at_unix).bind(state.updated_at_unix).execute(pool).await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_save_agent_execution_state(
    pool: &PgPool,
    state: &PgAgentExecutionState,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"INSERT INTO agent.agent_run_execution_state
           (run_id,project_id,plan_json,current_stage,current_round,current_action_index,
            stage_budget_seconds,stage_started_at_unix,deadline_at_unix,updated_at_unix,revision)
           SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,1
           WHERE EXISTS(SELECT 1 FROM agent.agent_runs WHERE id=$1 AND project_id=$2)
           ON CONFLICT(run_id) DO UPDATE SET
             current_stage=EXCLUDED.current_stage,current_round=EXCLUDED.current_round,
             current_action_index=EXCLUDED.current_action_index,
             stage_budget_seconds=CASE WHEN agent.agent_run_execution_state.current_stage<>EXCLUDED.current_stage
                 THEN EXCLUDED.stage_budget_seconds ELSE agent.agent_run_execution_state.stage_budget_seconds END,
             stage_started_at_unix=CASE WHEN agent.agent_run_execution_state.current_stage<>EXCLUDED.current_stage
                 THEN EXCLUDED.stage_started_at_unix ELSE agent.agent_run_execution_state.stage_started_at_unix END,
             deadline_at_unix=CASE WHEN agent.agent_run_execution_state.current_stage<>EXCLUDED.current_stage
                 THEN EXCLUDED.deadline_at_unix ELSE agent.agent_run_execution_state.deadline_at_unix END,
             updated_at_unix=EXCLUDED.updated_at_unix,
             revision=agent.agent_run_execution_state.revision+1
           WHERE agent.agent_run_execution_state.project_id=EXCLUDED.project_id"#,
    ).bind(&state.run_id).bind(&state.project_id).bind(&state.plan_json)
     .bind(&state.current_stage).bind(state.current_round).bind(state.current_action_index)
     .bind(state.stage_budget_seconds).bind(state.stage_started_at_unix)
     .bind(state.deadline_at_unix).bind(state.updated_at_unix).execute(pool).await?;
    Ok(result.rows_affected() == 1)
}

/// Atomically append an action checkpoint and advance its run/round projection.
pub async fn pg_save_agent_checkpoint(
    pool: &PgPool,
    checkpoint: &PgAgentCheckpoint,
    actions_json: &serde_json::Value,
    result_json: &serde_json::Value,
    round_action_count: i64,
    updated_at_unix: i64,
) -> Result<bool, String> {
    if !(1..=2).contains(&checkpoint.action_round)
        || checkpoint.action_index < 0
        || !(1..=12).contains(&round_action_count)
        || checkpoint.action_index >= round_action_count
    {
        return Err("Invalid Agent checkpoint round, index, or action count".into());
    }
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let run_status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM agent.agent_runs WHERE id=$1 AND project_id=$2 FOR UPDATE",
    )
    .bind(&checkpoint.run_id)
    .bind(&checkpoint.project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if run_status.as_deref() != Some("running") {
        return Ok(false);
    }
    let inserted = sqlx::query(
        r#"INSERT INTO agent.agent_run_checkpoints
           (id,run_id,project_id,action_round,action_index,action_type,action_json,result_json,created_at_unix)
           VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
           ON CONFLICT(run_id,action_round,action_index) DO NOTHING"#,
    ).bind(&checkpoint.id).bind(&checkpoint.run_id).bind(&checkpoint.project_id)
     .bind(checkpoint.action_round).bind(checkpoint.action_index).bind(&checkpoint.action_type)
     .bind(&checkpoint.action_json).bind(&checkpoint.result_json).bind(checkpoint.created_at_unix)
     .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    if inserted.rows_affected() == 0 {
        let existing: (String, serde_json::Value, serde_json::Value) = sqlx::query_as(
            "SELECT action_type,action_json,result_json FROM agent.agent_run_checkpoints
             WHERE run_id=$1 AND action_round=$2 AND action_index=$3",
        )
        .bind(&checkpoint.run_id)
        .bind(checkpoint.action_round)
        .bind(checkpoint.action_index)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        if existing.0 != checkpoint.action_type
            || existing.1 != checkpoint.action_json
            || existing.2 != checkpoint.result_json
        {
            return Err(
                "AGENT_CHECKPOINT_CONFLICT: action index already contains different data".into(),
            );
        }
        tx.commit().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }
    let updated = sqlx::query(
        "UPDATE agent.agent_runs SET actions_json=$3,result_json=$4,updated_at_unix=$5
         WHERE id=$1 AND project_id=$2 AND status='running'",
    )
    .bind(&checkpoint.run_id)
    .bind(&checkpoint.project_id)
    .bind(actions_json)
    .bind(result_json)
    .bind(updated_at_unix)
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    if updated.rows_affected() != 1 {
        return Err("Agent Run stopped accepting checkpoints before persistence completed".into());
    }
    sqlx::query(
        r#"INSERT INTO agent.agent_run_rounds
           (run_id,project_id,action_round,actions_json,action_count,status,created_at_unix,updated_at_unix)
           VALUES($1,$2,$3,$4,$5,CASE WHEN $6+1 >= $5 THEN 'completed' ELSE 'running' END,$7,$8)
           ON CONFLICT(run_id,action_round) DO UPDATE SET
             status=CASE WHEN $6+1 >= agent.agent_run_rounds.action_count THEN 'completed' ELSE 'running' END,
             updated_at_unix=EXCLUDED.updated_at_unix
           WHERE agent.agent_run_rounds.project_id=EXCLUDED.project_id"#,
    ).bind(&checkpoint.run_id).bind(&checkpoint.project_id).bind(checkpoint.action_round)
     .bind(actions_json).bind(round_action_count).bind(checkpoint.action_index)
     .bind(updated_at_unix).bind(updated_at_unix)
     .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}

pub struct PgConversation {
    pub id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub is_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgMessage {
    pub id: String,
    pub conversation_id: String,
    pub role: String,
    pub content: String,
    pub evidence_envelope_json: Option<serde_json::Value>,
}

/// PostgreSQL attachment metadata. File bytes remain in the configured
/// storage backend; this row records the durable ownership and locator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgAttachment {
    pub id: String,
    pub message_id: String,
    pub filename: String,
    pub file_path: String,
    pub mime_type: Option<String>,
}

pub async fn pg_update_conversation_title(
    pool: &PgPool,
    id: &str,
    title: &str,
) -> Result<bool, sqlx::Error> {
    let result =
        sqlx::query("UPDATE user_domain.conversations SET title=$2,updated_at=now() WHERE id=$1")
            .bind(id)
            .bind(title)
            .execute(pool)
            .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_create_attachment(
    pool: &PgPool,
    attachment: &PgAttachment,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO user_domain.attachments
           (id,message_id,filename,file_path,mime_type)
           VALUES ($1,$2,$3,$4,$5)"#,
    )
    .bind(&attachment.id)
    .bind(&attachment.message_id)
    .bind(&attachment.filename)
    .bind(&attachment.file_path)
    .bind(&attachment.mime_type)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn pg_list_attachments(
    pool: &PgPool,
    message_id: &str,
    limit: i64,
) -> Result<Vec<PgAttachment>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,message_id,filename,file_path,mime_type
           FROM user_domain.attachments
           WHERE message_id=$1
           ORDER BY created_at,id
           LIMIT $2"#,
    )
    .bind(message_id)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(PgAttachment {
                id: row.try_get("id")?,
                message_id: row.try_get("message_id")?,
                filename: row.try_get("filename")?,
                file_path: row.try_get("file_path")?,
                mime_type: row.try_get("mime_type")?,
            })
        })
        .collect()
}

pub async fn pg_delete_attachment(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query("DELETE FROM user_domain.attachments WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_create_conversation(
    pool: &PgPool,
    conversation: &PgConversation,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO user_domain.conversations
           (id,project_id,title,is_archived) VALUES ($1,$2,$3,$4)"#,
    )
    .bind(&conversation.id)
    .bind(&conversation.project_id)
    .bind(&conversation.title)
    .bind(conversation.is_archived)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn pg_get_conversation(
    pool: &PgPool,
    id: &str,
) -> Result<Option<PgConversation>, sqlx::Error> {
    use sqlx::Row;
    let row = sqlx::query(
        r#"SELECT id,project_id,title,is_archived
           FROM user_domain.conversations WHERE id=$1"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        Ok(PgConversation {
            id: row.try_get("id")?,
            project_id: row.try_get("project_id")?,
            title: row.try_get("title")?,
            is_archived: row.try_get("is_archived")?,
        })
    })
    .transpose()
}

pub async fn pg_list_conversations(
    pool: &PgPool,
    project_id: Option<&str>,
    include_archived: bool,
    limit: i64,
) -> Result<Vec<PgConversation>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,project_id,title,is_archived
           FROM user_domain.conversations
           WHERE ($1::TEXT IS NULL OR project_id=$1)
             AND ($2::BOOLEAN OR is_archived=FALSE)
           ORDER BY updated_at DESC,id
           LIMIT $3"#,
    )
    .bind(project_id)
    .bind(include_archived)
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(PgConversation {
                id: row.try_get("id")?,
                project_id: row.try_get("project_id")?,
                title: row.try_get("title")?,
                is_archived: row.try_get("is_archived")?,
            })
        })
        .collect()
}

pub async fn pg_set_conversation_archived(
    pool: &PgPool,
    id: &str,
    archived: bool,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE user_domain.conversations SET is_archived=$2,updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .bind(archived)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_create_message(pool: &PgPool, message: &PgMessage) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO user_domain.messages
           (id,conversation_id,role,content,evidence_envelope_json,sequence_no)
           SELECT $1,$2,$3,$4,$5,COALESCE(MAX(sequence_no),0)+1
           FROM user_domain.messages WHERE conversation_id=$2"#,
    )
    .bind(&message.id)
    .bind(&message.conversation_id)
    .bind(&message.role)
    .bind(&message.content)
    .bind(&message.evidence_envelope_json)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn pg_list_messages(
    pool: &PgPool,
    conversation_id: &str,
    limit: i64,
) -> Result<Vec<PgMessage>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT id,conversation_id,role,content,evidence_envelope_json
           FROM user_domain.messages WHERE conversation_id=$1
           ORDER BY sequence_no,id LIMIT $2"#,
    )
    .bind(conversation_id)
    .bind(limit.clamp(1, 2000))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(PgMessage {
                id: row.try_get("id")?,
                conversation_id: row.try_get("conversation_id")?,
                role: row.try_get("role")?,
                content: row.try_get("content")?,
                evidence_envelope_json: row.try_get("evidence_envelope_json")?,
            })
        })
        .collect()
}

/// Import the SQLite User-domain tables into PostgreSQL without changing SQLite.
///
/// The operation is explicit and transactional. It preserves IDs, ownership,
/// archive flags, timestamps, evidence JSON and attachment metadata. Replays
/// update rows with matching ownership and reject ownership conflicts.
pub async fn import_user_domain_from_sqlite(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<(u64, u64, u64), String> {
    use sqlx::Row;

    let mut source_tx = sqlite.begin().await.map_err(|error| error.to_string())?;
    let mut tx = postgres.begin().await.map_err(|error| error.to_string())?;
    let mut counts = (0_u64, 0_u64, 0_u64);

    let mut offset = 0_i64;
    loop {
        let rows = sqlx::query(
            "SELECT id,project_id,title,is_archived,created_at,updated_at
             FROM conversations ORDER BY rowid LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(&mut *source_tx)
        .await
        .map_err(|error| error.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|error| error.to_string())?;
            let project: Option<String> = row
                .try_get("project_id")
                .map_err(|error| error.to_string())?;
            let title: String = row.try_get("title").map_err(|error| error.to_string())?;
            let archived: i64 = row
                .try_get("is_archived")
                .map_err(|error| error.to_string())?;
            let created: String = row
                .try_get("created_at")
                .map_err(|error| error.to_string())?;
            let updated: String = row
                .try_get("updated_at")
                .map_err(|error| error.to_string())?;
            let result = sqlx::query(
                r#"INSERT INTO user_domain.conversations
                   (id,project_id,title,is_archived,created_at,updated_at)
                   VALUES ($1,$2,$3,$4,$5::timestamptz,$6::timestamptz)
                   ON CONFLICT (id) DO UPDATE SET title=EXCLUDED.title,
                     is_archived=EXCLUDED.is_archived,updated_at=EXCLUDED.updated_at
                   WHERE user_domain.conversations.project_id
                     IS NOT DISTINCT FROM EXCLUDED.project_id"#,
            )
            .bind(id)
            .bind(project)
            .bind(title)
            .bind(archived != 0)
            .bind(created)
            .bind(updated)
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
            if result.rows_affected() == 0 {
                return Err("USER_IMPORT_CONVERSATION_OWNERSHIP_CONFLICT".into());
            }
            counts.0 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,conversation_id,role,content,evidence_envelope_json,created_at,
                    ROW_NUMBER() OVER (PARTITION BY conversation_id ORDER BY rowid) AS sequence_no
             FROM messages ORDER BY rowid LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(&mut *source_tx)
        .await
        .map_err(|error| error.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|error| error.to_string())?;
            let conversation: String = row
                .try_get("conversation_id")
                .map_err(|error| error.to_string())?;
            let role: String = row.try_get("role").map_err(|error| error.to_string())?;
            let content: String = row.try_get("content").map_err(|error| error.to_string())?;
            let raw: Option<String> = row
                .try_get("evidence_envelope_json")
                .map_err(|error| error.to_string())?;
            let envelope = raw
                .map(|value| {
                    serde_json::from_str::<serde_json::Value>(&value).map_err(|error| {
                        format!("invalid Evidence Envelope for message {id}: {error}")
                    })
                })
                .transpose()?;
            let created: String = row
                .try_get("created_at")
                .map_err(|error| error.to_string())?;
            let sequence_no: i64 = row
                .try_get("sequence_no")
                .map_err(|error| error.to_string())?;
            let result = sqlx::query(
                r#"INSERT INTO user_domain.messages
                   (id,conversation_id,role,content,evidence_envelope_json,created_at,sequence_no)
                   VALUES ($1,$2,$3,$4,$5,$6::timestamptz,$7)
                   ON CONFLICT (id) DO UPDATE SET role=EXCLUDED.role,
                     content=EXCLUDED.content,evidence_envelope_json=EXCLUDED.evidence_envelope_json,
                     sequence_no=EXCLUDED.sequence_no
                   WHERE user_domain.messages.conversation_id=EXCLUDED.conversation_id"#,
            ).bind(id).bind(conversation).bind(role).bind(content).bind(envelope)
             .bind(created).bind(sequence_no).execute(&mut *tx).await.map_err(|error| error.to_string())?;
            if result.rows_affected() == 0 {
                return Err("USER_IMPORT_MESSAGE_OWNERSHIP_CONFLICT".into());
            }
            counts.1 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,message_id,filename,file_path,mime_type,created_at
             FROM attachments ORDER BY rowid LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(&mut *source_tx)
        .await
        .map_err(|error| error.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|error| error.to_string())?;
            let message: String = row
                .try_get("message_id")
                .map_err(|error| error.to_string())?;
            let filename: String = row.try_get("filename").map_err(|error| error.to_string())?;
            let file_path: String = row
                .try_get("file_path")
                .map_err(|error| error.to_string())?;
            let mime: Option<String> = row
                .try_get("mime_type")
                .map_err(|error| error.to_string())?;
            let created: String = row
                .try_get("created_at")
                .map_err(|error| error.to_string())?;
            let result = sqlx::query(
                r#"INSERT INTO user_domain.attachments
                   (id,message_id,filename,file_path,mime_type,created_at)
                   VALUES ($1,$2,$3,$4,$5,$6::timestamptz)
                   ON CONFLICT (id) DO UPDATE SET filename=EXCLUDED.filename,
                     file_path=EXCLUDED.file_path,mime_type=EXCLUDED.mime_type
                   WHERE user_domain.attachments.message_id=EXCLUDED.message_id"#,
            )
            .bind(id)
            .bind(message)
            .bind(filename)
            .bind(file_path)
            .bind(mime)
            .bind(created)
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
            if result.rows_affected() == 0 {
                return Err("USER_IMPORT_ATTACHMENT_OWNERSHIP_CONFLICT".into());
            }
            counts.2 += 1;
        }
        offset += 500;
    }

    tx.commit().await.map_err(|error| error.to_string())?;
    source_tx
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    Ok(counts)
}

/// Import QueryExecution and RetrievalRun history, including child evidence rows,
/// from the same SQLite snapshot. SQLite remains untouched.
pub async fn import_evidence_from_sqlite(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
) -> Result<(u64, u64, u64, u64), String> {
    use sqlx::Row;
    let mut source = sqlite.begin().await.map_err(|e| e.to_string())?;
    let mut target = postgres.begin().await.map_err(|e| e.to_string())?;
    let mut counts = (0_u64, 0_u64, 0_u64, 0_u64);

    let mut offset = 0_i64;
    loop {
        let rows = sqlx::query(
            "SELECT id,parent_execution_id,schema_version,query_text,normalized_query,planner_version,
             normalizer_version,decomposed,planned_queries_json,project_id,status,outcome_json,message_id,
             created_at,completed_at,retrieval_started_at,retrieval_completed_at,generation_started_at,
             generation_completed_at,review_completed_at,backend_instance_id,owner_instance_id,
             owner_fencing_token,lease_expires_at
             FROM query_executions ORDER BY rowid LIMIT 500 OFFSET ?"
        ).bind(offset).fetch_all(&mut *source).await.map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let parent: Option<String> = row
                .try_get("parent_execution_id")
                .map_err(|e| e.to_string())?;
            let schema: String = row.try_get("schema_version").map_err(|e| e.to_string())?;
            let query: String = row.try_get("query_text").map_err(|e| e.to_string())?;
            let normalized: String = row.try_get("normalized_query").map_err(|e| e.to_string())?;
            let planner: String = row.try_get("planner_version").map_err(|e| e.to_string())?;
            let normalizer: String = row
                .try_get("normalizer_version")
                .map_err(|e| e.to_string())?;
            let decomposed: i64 = row.try_get("decomposed").map_err(|e| e.to_string())?;
            let planned: String = row
                .try_get("planned_queries_json")
                .map_err(|e| e.to_string())?;
            let planned: serde_json::Value = serde_json::from_str(&planned)
                .map_err(|e| format!("invalid planned_queries_json for {id}: {e}"))?;
            let project: Option<String> = row.try_get("project_id").map_err(|e| e.to_string())?;
            let status: String = row.try_get("status").map_err(|e| e.to_string())?;
            let outcome: Option<String> = row.try_get("outcome_json").map_err(|e| e.to_string())?;
            let outcome = outcome
                .map(|v| serde_json::from_str::<serde_json::Value>(&v).map_err(|e| e.to_string()))
                .transpose()?;
            let message: Option<String> = row.try_get("message_id").map_err(|e| e.to_string())?;
            let created: String = row.try_get("created_at").map_err(|e| e.to_string())?;
            let completed: Option<String> =
                row.try_get("completed_at").map_err(|e| e.to_string())?;
            let retrieval_started: Option<String> = row
                .try_get("retrieval_started_at")
                .map_err(|e| e.to_string())?;
            let retrieval_completed: Option<String> = row
                .try_get("retrieval_completed_at")
                .map_err(|e| e.to_string())?;
            let generation_started: Option<String> = row
                .try_get("generation_started_at")
                .map_err(|e| e.to_string())?;
            let generation_completed: Option<String> = row
                .try_get("generation_completed_at")
                .map_err(|e| e.to_string())?;
            let review_completed: Option<String> = row
                .try_get("review_completed_at")
                .map_err(|e| e.to_string())?;
            let backend: Option<String> = row
                .try_get("backend_instance_id")
                .map_err(|e| e.to_string())?;
            let owner: Option<String> = row
                .try_get("owner_instance_id")
                .map_err(|e| e.to_string())?;
            let fencing: i64 = row
                .try_get("owner_fencing_token")
                .map_err(|e| e.to_string())?;
            let lease: Option<String> =
                row.try_get("lease_expires_at").map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO evidence.query_executions
                 (id,parent_execution_id,schema_version,query_text,normalized_query,planner_version,normalizer_version,
                  decomposed,planned_queries_json,project_id,status,outcome_json,message_id,created_at,completed_at,
                  retrieval_started_at,retrieval_completed_at,generation_started_at,generation_completed_at,
                  review_completed_at,backend_instance_id,owner_instance_id,owner_fencing_token,lease_expires_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14::timestamptz,$15::timestamptz,
                  $16::timestamptz,$17::timestamptz,$18::timestamptz,$19::timestamptz,$20::timestamptz,$21,$22,$23,$24::timestamptz)
                 ON CONFLICT(id) DO UPDATE SET parent_execution_id=EXCLUDED.parent_execution_id,
                  schema_version=EXCLUDED.schema_version,query_text=EXCLUDED.query_text,normalized_query=EXCLUDED.normalized_query,
                  planner_version=EXCLUDED.planner_version,normalizer_version=EXCLUDED.normalizer_version,
                  decomposed=EXCLUDED.decomposed,planned_queries_json=EXCLUDED.planned_queries_json,
                  project_id=EXCLUDED.project_id,status=EXCLUDED.status,outcome_json=EXCLUDED.outcome_json,
                  message_id=EXCLUDED.message_id,completed_at=EXCLUDED.completed_at,
                  retrieval_started_at=EXCLUDED.retrieval_started_at,retrieval_completed_at=EXCLUDED.retrieval_completed_at,
                  generation_started_at=EXCLUDED.generation_started_at,generation_completed_at=EXCLUDED.generation_completed_at,
                  review_completed_at=EXCLUDED.review_completed_at,backend_instance_id=EXCLUDED.backend_instance_id,
                  owner_instance_id=EXCLUDED.owner_instance_id,owner_fencing_token=EXCLUDED.owner_fencing_token,
                  lease_expires_at=EXCLUDED.lease_expires_at",
            ).bind(id).bind(parent).bind(schema).bind(query).bind(normalized).bind(planner).bind(normalizer)
             .bind(decomposed != 0).bind(planned).bind(project).bind(status).bind(outcome).bind(message)
             .bind(created).bind(completed).bind(retrieval_started).bind(retrieval_completed).bind(generation_started)
             .bind(generation_completed).bind(review_completed).bind(backend).bind(owner).bind(fencing).bind(lease)
             .execute(&mut *target).await.map_err(|e| e.to_string())?;
            counts.0 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,parent_execution_id,query_execution_id,schema_version,generation_id,strategy,top_k,
             status,metadata_json,message_id,created_at FROM retrieval_runs ORDER BY rowid LIMIT 500 OFFSET ?"
        ).bind(offset).fetch_all(&mut *source).await.map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: String = row.try_get("id").map_err(|e| e.to_string())?;
            let parent: Option<String> = row
                .try_get("parent_execution_id")
                .map_err(|e| e.to_string())?;
            let execution: String = row
                .try_get("query_execution_id")
                .map_err(|e| e.to_string())?;
            let schema: String = row.try_get("schema_version").map_err(|e| e.to_string())?;
            let generation: Option<String> =
                row.try_get("generation_id").map_err(|e| e.to_string())?;
            let strategy: String = row.try_get("strategy").map_err(|e| e.to_string())?;
            let top_k: i64 = row.try_get("top_k").map_err(|e| e.to_string())?;
            let status: String = row.try_get("status").map_err(|e| e.to_string())?;
            let metadata: String = row.try_get("metadata_json").map_err(|e| e.to_string())?;
            let metadata: serde_json::Value = serde_json::from_str(&metadata)
                .map_err(|e| format!("invalid metadata_json for retrieval {id}: {e}"))?;
            let message: Option<String> = row.try_get("message_id").map_err(|e| e.to_string())?;
            let created: String = row.try_get("created_at").map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO evidence.retrieval_runs
                 (id,parent_execution_id,query_execution_id,schema_version,generation_id,strategy,top_k,status,metadata_json,message_id,created_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11::timestamptz)
                 ON CONFLICT(id) DO UPDATE SET parent_execution_id=EXCLUDED.parent_execution_id,
                 query_execution_id=EXCLUDED.query_execution_id,schema_version=EXCLUDED.schema_version,
                 generation_id=EXCLUDED.generation_id,strategy=EXCLUDED.strategy,top_k=EXCLUDED.top_k,
                 status=EXCLUDED.status,metadata_json=EXCLUDED.metadata_json,message_id=EXCLUDED.message_id",
            ).bind(id).bind(parent).bind(execution).bind(schema).bind(generation).bind(strategy).bind(top_k)
             .bind(status).bind(metadata).bind(message).bind(created).execute(&mut *target).await.map_err(|e| e.to_string())?;
            counts.1 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,retrieval_run_id,query_index,channel,chunk_id,rank,score,distance
             FROM retrieval_channel_hits ORDER BY id LIMIT 500 OFFSET ?",
        )
        .bind(offset)
        .fetch_all(&mut *source)
        .await
        .map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: i64 = row.try_get("id").map_err(|e| e.to_string())?;
            let run: String = row.try_get("retrieval_run_id").map_err(|e| e.to_string())?;
            let query_index: i64 = row.try_get("query_index").map_err(|e| e.to_string())?;
            let channel: String = row.try_get("channel").map_err(|e| e.to_string())?;
            let chunk: String = row.try_get("chunk_id").map_err(|e| e.to_string())?;
            let rank: i64 = row.try_get("rank").map_err(|e| e.to_string())?;
            let score: Option<f64> = row.try_get("score").map_err(|e| e.to_string())?;
            let distance: Option<f64> = row.try_get("distance").map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO evidence.retrieval_channel_hits(id,retrieval_run_id,query_index,channel,chunk_id,rank,score,distance)
                 VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(id) DO UPDATE SET
                 retrieval_run_id=EXCLUDED.retrieval_run_id,query_index=EXCLUDED.query_index,channel=EXCLUDED.channel,
                 chunk_id=EXCLUDED.chunk_id,rank=EXCLUDED.rank,score=EXCLUDED.score,distance=EXCLUDED.distance"
            ).bind(id).bind(run).bind(query_index).bind(channel).bind(chunk).bind(rank).bind(score).bind(distance)
             .execute(&mut *target).await.map_err(|e| e.to_string())?;
            counts.2 += 1;
        }
        offset += 500;
    }

    offset = 0;
    loop {
        let rows = sqlx::query(
            "SELECT id,retrieval_run_id,reason,created_at FROM retrieval_fallbacks ORDER BY id LIMIT 500 OFFSET ?"
        ).bind(offset).fetch_all(&mut *source).await.map_err(|e| e.to_string())?;
        if rows.is_empty() {
            break;
        }
        for row in rows {
            let id: i64 = row.try_get("id").map_err(|e| e.to_string())?;
            let run: String = row.try_get("retrieval_run_id").map_err(|e| e.to_string())?;
            let reason: String = row.try_get("reason").map_err(|e| e.to_string())?;
            let created: String = row.try_get("created_at").map_err(|e| e.to_string())?;
            sqlx::query(
                "INSERT INTO evidence.retrieval_fallbacks(id,retrieval_run_id,reason,created_at)
                 VALUES($1,$2,$3,$4::timestamptz) ON CONFLICT(id) DO UPDATE SET
                 retrieval_run_id=EXCLUDED.retrieval_run_id,reason=EXCLUDED.reason",
            )
            .bind(id)
            .bind(run)
            .bind(reason)
            .bind(created)
            .execute(&mut *target)
            .await
            .map_err(|e| e.to_string())?;
            counts.3 += 1;
        }
        offset += 500;
    }

    target.commit().await.map_err(|e| e.to_string())?;
    source.commit().await.map_err(|e| e.to_string())?;
    Ok(counts)
}

/// Import User-domain rows first, then Evidence history referencing those rows.
/// Each domain commits independently and is replay-safe; if Evidence import fails,
/// rerunning this operation safely replays the User-domain import before Evidence.
pub async fn import_user_and_evidence_from_sqlite(
    sqlite_user: &sqlx::SqlitePool,
    user_pool: &PgPool,
    evidence_pool: &PgPool,
) -> Result<((u64, u64, u64), (u64, u64, u64, u64)), String> {
    let user_counts = import_user_domain_from_sqlite(sqlite_user, user_pool).await?;
    let evidence_counts = import_evidence_from_sqlite(sqlite_user, evidence_pool).await?;
    Ok((user_counts, evidence_counts))
}

/// Read-only identity/count parity check for imported User and Evidence tables.
pub async fn verify_user_and_evidence_identity_parity(
    sqlite: &sqlx::SqlitePool,
    user_pool: &PgPool,
    evidence_pool: &PgPool,
) -> Result<Vec<String>, String> {
    use sqlx::Row;
    let tables = [
        ("conversations", "user_domain", "conversations"),
        ("messages", "user_domain", "messages"),
        ("attachments", "user_domain", "attachments"),
        ("query_executions", "evidence", "query_executions"),
        ("retrieval_runs", "evidence", "retrieval_runs"),
        (
            "retrieval_channel_hits",
            "evidence",
            "retrieval_channel_hits",
        ),
        ("retrieval_fallbacks", "evidence", "retrieval_fallbacks"),
    ];
    let mut report = Vec::with_capacity(tables.len());
    for (source_table, schema, target_table) in tables {
        let source_count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {source_table}"))
            .fetch_one(sqlite)
            .await
            .map_err(|e| format!("{source_table} source count: {e}"))?;
        let target = if schema == "user_domain" {
            user_pool
        } else {
            evidence_pool
        };
        let target_count: i64 = sqlx::query_scalar(&format!(
            "SELECT COUNT(*)::BIGINT FROM {schema}.{target_table}"
        ))
        .fetch_one(target)
        .await
        .map_err(|e| format!("{schema}.{target_table} target count: {e}"))?;
        let mut offset = 0_i64;
        let mut missing = 0_i64;
        loop {
            let rows = sqlx::query(&format!(
                "SELECT CAST(id AS TEXT) AS id FROM {source_table} ORDER BY id LIMIT 500 OFFSET ?"
            ))
            .bind(offset)
            .fetch_all(sqlite)
            .await
            .map_err(|e| format!("{source_table} source identities: {e}"))?;
            if rows.is_empty() {
                break;
            }
            let ids = rows
                .into_iter()
                .map(|row| row.try_get::<String, _>("id").map_err(|e| e.to_string()))
                .collect::<Result<Vec<_>, _>>()?;
            let present: Vec<String> = sqlx::query_scalar(&format!(
                "SELECT id::text FROM {schema}.{target_table} WHERE id::text = ANY($1)"
            ))
            .bind(&ids)
            .fetch_all(target)
            .await
            .map_err(|e| format!("{schema}.{target_table} target identities: {e}"))?;
            missing += ids.len() as i64 - present.len() as i64;
            offset += 500;
        }
        report.push(format!(
            "{schema}.{target_table}: source={source_count}, target={target_count}, missing_source_ids={missing}"
        ));
        if source_count != target_count || missing != 0 {
            return Err(format!("POSTGRES_PARITY_FAILED: {}", report.join("; ")));
        }
    }
    Ok(report)
}

/// Import User and Evidence domains, then require identity/count parity before
/// reporting success. This remains an explicit operator-invoked operation.
pub async fn import_and_verify_user_evidence(
    sqlite: &sqlx::SqlitePool,
    user_pool: &PgPool,
    evidence_pool: &PgPool,
) -> Result<((u64, u64, u64), (u64, u64, u64, u64), Vec<String>), String> {
    let imported = import_user_and_evidence_from_sqlite(sqlite, user_pool, evidence_pool).await?;
    let parity = verify_user_and_evidence_identity_parity(sqlite, user_pool, evidence_pool).await?;
    Ok((imported.0, imported.1, parity))
}

/// Atomically link a QueryExecution and its RetrievalRun to a persisted message.
pub async fn pg_link_execution_records_to_message(
    pool: &PgPool,
    message_id: &str,
    query_execution_id: &str,
    retrieval_run_id: &str,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM evidence.retrieval_runs WHERE id=$1 AND query_execution_id=$2)"
    ).bind(retrieval_run_id).bind(query_execution_id).fetch_one(&mut *tx).await?;
    if !exists {
        return Ok(false);
    }
    let query_rows = sqlx::query(
        "UPDATE evidence.query_executions SET message_id=$1 WHERE id=$2 AND (message_id IS NULL OR message_id=$1)"
    ).bind(message_id).bind(query_execution_id).execute(&mut *tx).await?.rows_affected();
    if query_rows != 1 {
        return Ok(false);
    }
    let retrieval_rows = sqlx::query(
        "UPDATE evidence.retrieval_runs SET message_id=$1 WHERE id=$2 AND query_execution_id=$3 AND (message_id IS NULL OR message_id=$1)"
    ).bind(message_id).bind(retrieval_run_id).bind(query_execution_id).execute(&mut *tx).await?.rows_affected();
    if retrieval_rows != 1 {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

/// A message supplied to the atomic User-domain conversation save operation.
#[derive(Debug, Clone, PartialEq)]
pub struct PgSaveMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    pub evidence_envelope_json: Option<serde_json::Value>,
}

/// Persist a conversation and its supplied messages in one PostgreSQL transaction.
///
/// Existing conversation ownership is immutable. Message IDs are globally unique
/// and cannot be reassigned to another conversation. Messages omitted from the
/// input are retained, matching the current SQLite save contract.
pub async fn pg_save_conversation_with_evidence(
    pool: &PgPool,
    conversation: &PgConversation,
    messages: &[PgSaveMessage],
    evidence_links: &[(String, String, String)],
) -> Result<(), String> {
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    let conversation_write = sqlx::query(
        r#"INSERT INTO user_domain.conversations
           (id,project_id,title,is_archived)
           VALUES ($1,$2,$3,$4)
           ON CONFLICT (id) DO UPDATE SET
             title=EXCLUDED.title,
             is_archived=EXCLUDED.is_archived,
             updated_at=now()
           WHERE user_domain.conversations.project_id
                 IS NOT DISTINCT FROM EXCLUDED.project_id"#,
    )
    .bind(&conversation.id)
    .bind(&conversation.project_id)
    .bind(&conversation.title)
    .bind(conversation.is_archived)
    .execute(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    if conversation_write.rows_affected() != 1 {
        return Err(
            "CONVERSATION_PROJECT_CONFLICT: conversation ownership cannot be reassigned".into(),
        );
    }

    // Serialize message sequence allocation per conversation.
    sqlx::query("SELECT id FROM user_domain.conversations WHERE id=$1 FOR UPDATE")
        .bind(&conversation.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
    let sequence_base: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sequence_no),0) FROM user_domain.messages WHERE conversation_id=$1",
    )
    .bind(&conversation.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    for (index, message) in messages.iter().enumerate() {
        let sequence_no = sequence_base
            .checked_add(
                i64::try_from(index + 1).map_err(|_| "MESSAGE_SEQUENCE_OVERFLOW".to_owned())?,
            )
            .ok_or_else(|| "MESSAGE_SEQUENCE_OVERFLOW".to_owned())?;
        let write = sqlx::query(
            r#"INSERT INTO user_domain.messages
               (id,conversation_id,role,content,evidence_envelope_json,sequence_no)
               VALUES ($1,$2,$3,$4,$5,$6)
               ON CONFLICT (id) DO UPDATE SET
                 role=EXCLUDED.role,
                 content=EXCLUDED.content,
                 evidence_envelope_json=EXCLUDED.evidence_envelope_json,
                 sequence_no=EXCLUDED.sequence_no
               WHERE user_domain.messages.conversation_id=EXCLUDED.conversation_id"#,
        )
        .bind(&message.id)
        .bind(&conversation.id)
        .bind(&message.role)
        .bind(&message.content)
        .bind(&message.evidence_envelope_json)
        .bind(sequence_no)
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
        if write.rows_affected() == 0 {
            return Err(
                "MESSAGE_OWNER_CONFLICT: message ID belongs to another conversation".into(),
            );
        }
    }

    for (message_id, query_execution_id, retrieval_run_id) in evidence_links {
        let query_link=sqlx::query(
            "UPDATE evidence.query_executions SET message_id=$1 WHERE id=$2 AND (message_id IS NULL OR message_id=$1)"
        ).bind(message_id).bind(query_execution_id).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if query_link.rows_affected() != 1 {
            return Err("EVIDENCE_LINK_CONFLICT: QueryExecution is missing or already linked to another message".into());
        }
        let retrieval_link=sqlx::query(
            "UPDATE evidence.retrieval_runs SET message_id=$1 WHERE id=$2 AND query_execution_id=$3 AND (message_id IS NULL OR message_id=$1)"
        ).bind(message_id).bind(retrieval_run_id).bind(query_execution_id).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        if retrieval_link.rows_affected() != 1 {
            return Err("EVIDENCE_LINK_CONFLICT: RetrievalRun is missing, mismatched, or already linked to another message".into());
        }
    }
    tx.commit().await.map_err(|error| error.to_string())
}

pub async fn pg_save_conversation(
    pool: &PgPool,
    conversation: &PgConversation,
    messages: &[PgSaveMessage],
) -> Result<(), String> {
    pg_save_conversation_with_evidence(pool, conversation, messages, &[]).await
}

/// Archive-only User-domain listing. Ordering matches the SQLite archive API.
pub async fn pg_list_archives(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<(PgConversation, i64)>, sqlx::Error> {
    use sqlx::Row;
    let rows = sqlx::query(
        r#"SELECT c.id,c.project_id,c.title,c.is_archived,
                  (SELECT COUNT(*)::BIGINT FROM user_domain.messages m
                   WHERE m.conversation_id=c.id) AS message_count
           FROM user_domain.conversations c
           WHERE c.is_archived=TRUE
           ORDER BY c.updated_at DESC,c.id
           LIMIT $1"#,
    )
    .bind(limit.clamp(1, 500))
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok((
                PgConversation {
                    id: row.try_get("id")?,
                    project_id: row.try_get("project_id")?,
                    title: row.try_get("title")?,
                    is_archived: row.try_get("is_archived")?,
                },
                row.try_get("message_count")?,
            ))
        })
        .collect()
}

/// Delete a personal conversation only. Project-owned conversations are protected.
pub async fn pg_delete_personal_conversation(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    let result =
        sqlx::query("DELETE FROM user_domain.conversations WHERE id=$1 AND project_id IS NULL")
            .bind(id)
            .execute(pool)
            .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_restore_conversation(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE user_domain.conversations SET is_archived=FALSE,updated_at=now()
         WHERE id=$1 AND is_archived=TRUE",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Cascading foreign keys remove metadata only; external attachment bytes are untouched.
pub async fn pg_delete_personal_archive(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "DELETE FROM user_domain.conversations
         WHERE id=$1 AND project_id IS NULL AND is_archived=TRUE",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn pg_get_message(pool: &PgPool, id: &str) -> Result<Option<PgMessage>, sqlx::Error> {
    use sqlx::Row;
    let row = sqlx::query(
        r#"SELECT id,conversation_id,role,content,evidence_envelope_json
           FROM user_domain.messages WHERE id=$1"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        Ok(PgMessage {
            id: row.try_get("id")?,
            conversation_id: row.try_get("conversation_id")?,
            role: row.try_get("role")?,
            content: row.try_get("content")?,
            evidence_envelope_json: row.try_get("evidence_envelope_json")?,
        })
    })
    .transpose()
}

/// Lossless SQLite runtime value representation used by the PostgreSQL importer.
/// SQLite affinity is not a runtime type: each cell is decoded from its actual
/// storage class so NUMERIC columns do not silently coerce text or blobs.
#[derive(Debug, Clone, PartialEq)]
pub enum SqliteCell {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqliteCell {
    pub fn from_row(row: &sqlx::sqlite::SqliteRow, index: usize) -> Result<Self, sqlx::Error> {
        use sqlx::ValueRef;
        let value = row.try_get_raw(index)?;
        if value.is_null() {
            return Ok(Self::Null);
        }
        match value.type_info().name().to_ascii_uppercase().as_str() {
            "INTEGER" => Ok(Self::Integer(row.try_get(index)?)),
            "REAL" => Ok(Self::Real(row.try_get(index)?)),
            "TEXT" => Ok(Self::Text(row.try_get(index)?)),
            "BLOB" => Ok(Self::Blob(row.try_get(index)?)),
            other => Err(sqlx::Error::Decode(
                format!("unsupported SQLite runtime storage class: {other}").into(),
            )),
        }
    }

    /// Stable, type-tagged bytes for deterministic batch hashing.
    pub fn append_canonical_bytes(&self, output: &mut Vec<u8>) {
        match self {
            Self::Null => output.push(0),
            Self::Integer(value) => {
                output.push(1);
                output.extend_from_slice(&value.to_be_bytes());
            }
            Self::Real(value) => {
                output.push(2);
                output.extend_from_slice(&value.to_bits().to_be_bytes());
            }
            Self::Text(value) => {
                output.push(3);
                let bytes = value.as_bytes();
                output.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
                output.extend_from_slice(bytes);
            }
            Self::Blob(value) => {
                output.push(4);
                output.extend_from_slice(&(value.len() as u64).to_be_bytes());
                output.extend_from_slice(value);
            }
        }
    }
}

/// SHA-256 over ordered, type-tagged SQLite rows. Each row is length-prefixed
/// and each cell carries a storage-class tag to avoid ambiguous concatenation.
pub fn sqlite_rows_checksum(rows: &[Vec<SqliteCell>]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"CRAI-SQLITE-ROWS-V1");
    hasher.update((rows.len() as u64).to_be_bytes());
    for row in rows {
        hasher.update((row.len() as u64).to_be_bytes());
        let mut encoded = Vec::new();
        for cell in row {
            cell.append_canonical_bytes(&mut encoded);
        }
        hasher.update((encoded.len() as u64).to_be_bytes());
        hasher.update(encoded);
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod sqlite_import_value_tests {
    use super::{sqlite_rows_checksum, SqliteCell};

    #[test]
    fn canonical_checksum_preserves_storage_class_and_boundaries() {
        let text = vec![vec![SqliteCell::Text("12".to_owned())]];
        let integer = vec![vec![SqliteCell::Integer(12)]];
        let split = vec![vec![
            SqliteCell::Text("1".to_owned()),
            SqliteCell::Text("2".to_owned()),
        ]];
        assert_ne!(sqlite_rows_checksum(&text), sqlite_rows_checksum(&integer));
        assert_ne!(sqlite_rows_checksum(&text), sqlite_rows_checksum(&split));
    }

    #[test]
    fn canonical_checksum_is_stable_for_identical_ordered_rows() {
        let rows = vec![
            vec![SqliteCell::Integer(7), SqliteCell::Null],
            vec![SqliteCell::Blob(vec![0, 1, 2]), SqliteCell::Real(1.5)],
        ];
        assert_eq!(sqlite_rows_checksum(&rows), sqlite_rows_checksum(&rows));
    }
}

/// Insert one typed SQLite batch into a reviewed PostgreSQL target table.
/// Identifiers are quoted by SQLx's PostgreSQL identifier builder. Values are
/// always bound parameters. Conflict updates make replay of a committed source
/// batch idempotent when the declared primary key is stable.
pub async fn write_typed_import_batch(
    pool: &PgPool,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
    rows: &[Vec<SqliteCell>],
) -> Result<u64, Box<dyn std::error::Error>> {
    use sqlx::QueryBuilder;

    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !ALLOWED_SCHEMAS.contains(&target_schema) {
        return Err(format!("unsupported target schema: {target_schema}").into());
    }
    if target_table.trim().is_empty() || columns.is_empty() || primary_key_columns.is_empty() {
        return Err("target table, columns, and primary key are required".into());
    }
    if rows.is_empty() {
        return Ok(0);
    }
    if columns.iter().any(|column| column.trim().is_empty())
        || primary_key_columns.iter().any(|key| !columns.contains(key))
    {
        return Err("invalid column or primary-key contract".into());
    }
    if rows.iter().any(|row| row.len() != columns.len()) {
        return Err("typed import row width does not match target column count".into());
    }
    if columns.len() > 60000 || rows.len().saturating_mul(columns.len()) > 60000 {
        return Err(
            "batch exceeds the conservative PostgreSQL bind-parameter budget; split the batch"
                .into(),
        );
    }
    let mut unique_columns = std::collections::HashSet::new();
    if columns.iter().any(|column| !unique_columns.insert(column)) {
        return Err("duplicate target column in import contract".into());
    }
    let mut unique_keys = std::collections::HashSet::new();
    if primary_key_columns
        .iter()
        .any(|key| !unique_keys.insert(key))
    {
        return Err("duplicate primary-key column in import contract".into());
    }

    let mut builder = QueryBuilder::<sqlx::Postgres>::new("INSERT INTO ");
    builder
        .push('"')
        .push(target_schema.replace('"', "\"\""))
        .push('"');
    builder
        .push(".")
        .push('"')
        .push(target_table.replace('"', "\"\""))
        .push('"');
    builder.push(" (");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder
            .push('"')
            .push(column.replace('"', "\"\""))
            .push('"');
    }
    builder.push(") VALUES ");

    builder.push_values(rows, |mut tuple, row| {
        for (index, cell) in row.iter().enumerate() {
            if index > 0 {
                tuple.push(", ");
            }
            match cell {
                SqliteCell::Null => {
                    tuple.push_bind(Option::<String>::None);
                }
                SqliteCell::Integer(value) => {
                    tuple.push_bind(*value);
                }
                SqliteCell::Real(value) => {
                    tuple.push_bind(*value);
                }
                SqliteCell::Text(value) => {
                    tuple.push_bind(value);
                }
                SqliteCell::Blob(value) => {
                    tuple.push_bind(value);
                }
            }
        }
    });

    builder.push(" ON CONFLICT (");
    for (index, key) in primary_key_columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push('"').push(key.replace('"', "\"\"")).push('"');
    }
    builder.push(") ");
    let updates = columns
        .iter()
        .filter(|column| !primary_key_columns.contains(column))
        .collect::<Vec<_>>();
    if updates.is_empty() {
        builder.push("DO NOTHING");
    } else {
        builder.push("DO UPDATE SET ");
        for (index, column) in updates.iter().enumerate() {
            if index > 0 {
                builder.push(", ");
            }
            builder
                .push('"')
                .push(column.replace('"', "\"\""))
                .push('"');
            builder.push(" = EXCLUDED.");
            builder
                .push('"')
                .push(column.replace('"', "\"\""))
                .push('"');
        }
    }

    let result = builder.build().execute(pool).await?;
    Ok(result.rows_affected())
}

/// Read a bounded SQLite batch in deterministic primary-key order.
/// Composite keys use a lexicographic seek predicate, avoiding OFFSET scans.
pub async fn fetch_sqlite_keyset_batch(
    pool: &sqlx::SqlitePool,
    source_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
    after_key: Option<&[SqliteCell]>,
    batch_size: usize,
) -> Result<Vec<Vec<SqliteCell>>, Box<dyn std::error::Error>> {
    use sqlx::QueryBuilder;

    if source_table.trim().is_empty() || columns.is_empty() || primary_key_columns.is_empty() {
        return Err("source table, selected columns, and primary key are required".into());
    }
    if batch_size == 0 || batch_size > 1000 {
        return Err("batch size must be between 1 and 1000".into());
    }
    if columns.iter().any(|column| column.trim().is_empty())
        || primary_key_columns.iter().any(|key| !columns.contains(key))
    {
        return Err("invalid SQLite column or primary-key contract".into());
    }
    if let Some(cursor) = after_key {
        if cursor.len() != primary_key_columns.len()
            || cursor.iter().any(|cell| matches!(cell, SqliteCell::Null))
        {
            return Err(
                "keyset cursor must contain one non-NULL value per primary-key column".into(),
            );
        }
    }

    let quote = |identifier: &str| format!("\"{}\"", identifier.replace('"', "\"\""));
    let mut builder = QueryBuilder::<sqlx::Sqlite>::new("SELECT ");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push(quote(column));
    }
    builder.push(" FROM ").push(quote(source_table));

    if let Some(cursor) = after_key {
        builder.push(" WHERE ");
        for key_index in 0..primary_key_columns.len() {
            if key_index > 0 {
                builder.push(" OR ");
            }
            builder.push("(");
            for equal_index in 0..key_index {
                if equal_index > 0 {
                    builder.push(" AND ");
                }
                builder
                    .push(quote(&primary_key_columns[equal_index]))
                    .push(" = ");
                push_sqlite_cell(&mut builder, &cursor[equal_index]);
            }
            if key_index > 0 {
                builder.push(" AND ");
            }
            builder
                .push(quote(&primary_key_columns[key_index]))
                .push(" > ");
            push_sqlite_cell(&mut builder, &cursor[key_index]);
            builder.push(")");
        }
    }

    builder.push(" ORDER BY ");
    for (index, key) in primary_key_columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push(quote(key)).push(" ASC");
    }
    builder.push(" LIMIT ").push_bind(batch_size as i64);

    let rows = builder.build().fetch_all(pool).await?;
    let mut batch = Vec::with_capacity(rows.len());
    for row in rows {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            values.push(SqliteCell::from_row(&row, index)?);
        }
        batch.push(values);
    }
    Ok(batch)
}

fn push_sqlite_cell<'args>(
    builder: &mut sqlx::QueryBuilder<'args, sqlx::Sqlite>,
    cell: &'args SqliteCell,
) {
    match cell {
        SqliteCell::Null => {
            builder.push_bind(Option::<String>::None);
        }
        SqliteCell::Integer(value) => {
            builder.push_bind(*value);
        }
        SqliteCell::Real(value) => {
            builder.push_bind(*value);
        }
        SqliteCell::Text(value) => {
            builder.push_bind(value);
        }
        SqliteCell::Blob(value) => {
            builder.push_bind(value);
        }
    }
}

/// Finalize a fully imported table. The state transition is guarded, then
/// structural and ledger parity evidence is recorded before completion.
pub async fn finalize_reviewed_sqlite_table_import(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    migration_key: &str,
    expected_foreign_key_count: usize,
) -> Result<bool, Box<dyn std::error::Error>> {
    use sqlx::Row;
    let row = sqlx::query(
        "SELECT source_table,target_schema,target_table,status FROM runtime.migration_table_runs WHERE migration_key=$1",
    ).bind(migration_key).fetch_one(postgres).await?;
    let source_table: String = row.try_get("source_table")?;
    let target_schema: String = row.try_get("target_schema")?;
    let target_table: String = row.try_get("target_table")?;
    let status: String = row.try_get("status")?;
    if status == "running" && !begin_import_validation(postgres, migration_key).await? {
        return Ok(false);
    }
    validate_import_table_structure(
        sqlite,
        postgres,
        migration_key,
        &source_table,
        &target_schema,
        &target_table,
        expected_foreign_key_count,
    )
    .await?;
    let source_database: String = sqlx::query_scalar(
        "SELECT source_database FROM runtime.migration_table_runs WHERE migration_key=$1",
    )
    .bind(migration_key)
    .fetch_one(postgres)
    .await?;
    let fk_mapping_passed = validate_import_foreign_key_mappings(
        sqlite,
        postgres,
        migration_key,
        &source_database,
        &source_table,
        &target_schema,
        &target_table,
    )
    .await?;
    if !fk_mapping_passed {
        return Ok(false);
    }
    complete_table_import(postgres, migration_key)
        .await
        .map_err(Into::into)
}

/// Durable cursor and counters loaded before resuming a table import.
#[derive(Debug, Clone)]
pub struct ImportCheckpoint {
    pub migration_key: String,
    pub source_database: String,
    pub source_table: String,
    pub target_schema: String,
    pub target_table: String,
    pub source_fingerprint: String,
    pub status: String,
    pub rows_read: i64,
    pub rows_written: i64,
    pub last_source_key: Option<serde_json::Value>,
    pub next_batch_number: i64,
}

/// Load a migration checkpoint and refuse to resume against a changed SQLite
/// schema contract. Completed/blocked/failed runs are returned to the caller
/// without silently changing their state.
pub async fn load_import_checkpoint(
    pool: &PgPool,
    migration_key: &str,
    expected_source_fingerprint: &str,
) -> Result<ImportCheckpoint, Box<dyn std::error::Error>> {
    use sqlx::Row;
    if migration_key.trim().is_empty() || expected_source_fingerprint.trim().is_empty() {
        return Err("migration key and source fingerprint are required".into());
    }
    let row = sqlx::query(
        r#"SELECT migration_key, source_database, source_table, target_schema,
                  target_table, source_fingerprint, status, rows_read, rows_written,
                  last_source_key
           FROM runtime.migration_table_runs
           WHERE migration_key=$1"#,
    )
    .bind(migration_key)
    .fetch_one(pool)
    .await?;
    let source_fingerprint: String = row.try_get("source_fingerprint")?;
    if source_fingerprint != expected_source_fingerprint {
        return Err("SQLite source schema fingerprint changed; import resume is blocked".into());
    }
    let next_batch_number: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(batch_number),0)+1 FROM runtime.migration_batch_ledger WHERE migration_key=$1",
    )
    .bind(migration_key)
    .fetch_one(pool)
    .await?;
    Ok(ImportCheckpoint {
        migration_key: row.try_get("migration_key")?,
        source_database: row.try_get("source_database")?,
        source_table: row.try_get("source_table")?,
        target_schema: row.try_get("target_schema")?,
        target_table: row.try_get("target_table")?,
        source_fingerprint,
        status: row.try_get("status")?,
        rows_read: row.try_get("rows_read")?,
        rows_written: row.try_get("rows_written")?,
        last_source_key: row
            .try_get::<Option<sqlx::types::Json<serde_json::Value>>, _>("last_source_key")?
            .map(|value| value.0),
        next_batch_number,
    })
}

/// Extract a composite cursor from the final row in a batch. The caller must
/// pass the selected-column layout and reviewed PK order from the source catalog.
pub fn sqlite_batch_last_key(
    rows: &[Vec<SqliteCell>],
    columns: &[String],
    primary_key_columns: &[String],
) -> Result<Option<Vec<SqliteCell>>, Box<dyn std::error::Error>> {
    if rows.is_empty() {
        return Ok(None);
    }
    let last = rows.last().expect("non-empty rows checked");
    let mut key = Vec::with_capacity(primary_key_columns.len());
    for column in primary_key_columns {
        let index = columns
            .iter()
            .position(|candidate| candidate == column)
            .ok_or_else(|| format!("primary-key column missing from selected columns: {column}"))?;
        let value = last
            .get(index)
            .ok_or_else(|| format!("row is missing selected column index {index}"))?;
        if matches!(value, SqliteCell::Null) {
            return Err(format!("primary-key column {column} contains NULL").into());
        }
        key.push(value.clone());
    }
    Ok(Some(key))
}

/// Encode a cursor as JSON for the durable checkpoint ledger without losing
/// SQLite storage-class distinctions.
pub fn sqlite_key_to_json(key: &[SqliteCell]) -> serde_json::Value {
    serde_json::Value::Array(
        key.iter()
            .map(|cell| match cell {
                SqliteCell::Null => serde_json::json!({"type":"null"}),
                SqliteCell::Integer(value) => serde_json::json!({"type":"integer","value":value}),
                SqliteCell::Real(value) => {
                    serde_json::json!({"type":"real","bits":value.to_bits()})
                }
                SqliteCell::Text(value) => serde_json::json!({"type":"text","value":value}),
                SqliteCell::Blob(value) => {
                    serde_json::json!({"type":"blob","hex":hex::encode(value)})
                }
            })
            .collect(),
    )
}

/// Read back exactly the rows addressed by the source batch primary keys.
/// The returned order follows the supplied key order, so canonical checksums
/// compare source and persisted target rows without depending on heap order.
pub async fn fetch_postgres_rows_by_source_keys(
    pool: &PgPool,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
    source_rows: &[Vec<SqliteCell>],
) -> Result<Vec<Vec<SqliteCell>>, Box<dyn std::error::Error>> {
    use sqlx::{QueryBuilder, Row, TypeInfo, ValueRef};
    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !ALLOWED_SCHEMAS.contains(&target_schema)
        || target_table.trim().is_empty()
        || columns.is_empty()
        || primary_key_columns.is_empty()
        || source_rows.iter().any(|row| row.len() != columns.len())
        || primary_key_columns.iter().any(|key| !columns.contains(key))
    {
        return Err("invalid PostgreSQL target readback contract".into());
    }
    if source_rows.is_empty() {
        return Ok(Vec::new());
    }
    if source_rows.len().saturating_mul(primary_key_columns.len()) > 60000 {
        return Err(
            "target readback exceeds the conservative PostgreSQL bind-parameter budget".into(),
        );
    }
    let key_indexes = primary_key_columns
        .iter()
        .map(|key| {
            columns
                .iter()
                .position(|column| column == key)
                .ok_or_else(|| format!("primary-key column missing: {key}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let quote = |value: &str| format!("\"{}\"", value.replace('"', "\"\""));
    let mut builder = QueryBuilder::<sqlx::Postgres>::new("SELECT ");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            builder.push(", ");
        }
        builder.push(quote(column));
    }
    builder
        .push(" FROM ")
        .push(quote(target_schema))
        .push(".")
        .push(quote(target_table));
    builder.push(" WHERE ");
    for (row_index, row) in source_rows.iter().enumerate() {
        if row_index > 0 {
            builder.push(" OR ");
        }
        builder.push("(");
        for (key_index, column_index) in key_indexes.iter().enumerate() {
            if key_index > 0 {
                builder.push(" AND ");
            }
            builder.push(quote(&columns[*column_index])).push(" = ");
            match &row[*column_index] {
                SqliteCell::Null => {
                    return Err("NULL primary keys cannot be used for target readback".into())
                }
                SqliteCell::Integer(value) => {
                    builder.push_bind(*value);
                }
                SqliteCell::Real(value) => {
                    builder.push_bind(*value);
                }
                SqliteCell::Text(value) => {
                    builder.push_bind(value);
                }
                SqliteCell::Blob(value) => {
                    builder.push_bind(value);
                }
            }
        }
        builder.push(")");
    }
    let mut rows = builder.build().fetch_all(pool).await?;
    let mut decoded = Vec::with_capacity(rows.len());
    for row in rows.drain(..) {
        let mut values = Vec::with_capacity(columns.len());
        for index in 0..columns.len() {
            let raw = row.try_get_raw(index)?;
            if raw.is_null() {
                values.push(SqliteCell::Null);
                continue;
            }
            let kind = raw.type_info().name().to_ascii_lowercase();
            let cell = match kind.as_str() {
                "int2" | "int4" | "int8" => SqliteCell::Integer(row.try_get::<i64, _>(index)?),
                "float4" => SqliteCell::Real(row.try_get::<f32, _>(index)? as f64),
                "float8" | "numeric" => {
                    if kind == "numeric" {
                        return Err("NUMERIC target values require an explicit reviewed canonical conversion".into());
                    }
                    SqliteCell::Real(row.try_get::<f64, _>(index)?)
                }
                "text" | "varchar" | "bpchar" | "name" => SqliteCell::Text(row.try_get(index)?),
                "bytea" => SqliteCell::Blob(row.try_get(index)?),
                other => {
                    return Err(
                        format!("unsupported PostgreSQL target storage type: {other}").into(),
                    )
                }
            };
            values.push(cell);
        }
        decoded.push(values);
    }

    // Reorder by source key order. A missing or duplicate key is a hard parity failure.
    let mut ordered = Vec::with_capacity(source_rows.len());
    for source in source_rows {
        let matching = decoded
            .iter()
            .filter(|target| {
                key_indexes
                    .iter()
                    .all(|index| target[*index] == source[*index])
            })
            .collect::<Vec<_>>();
        if matching.len() != 1 {
            return Err(format!(
                "target readback expected one row for source key, found {}",
                matching.len()
            )
            .into());
        }
        ordered.push(matching[0].clone());
    }
    Ok(ordered)
}

/// Fail before the first write if the target table's column types or primary
/// key do not match the currently supported lossless readback contract.
pub async fn preflight_import_target_contract(
    pool: &PgPool,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
) -> Result<(), Box<dyn std::error::Error>> {
    use sqlx::Row;
    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !ALLOWED_SCHEMAS.contains(&target_schema)
        || columns.is_empty()
        || primary_key_columns.is_empty()
    {
        return Err("invalid target preflight contract".into());
    }
    let rows = sqlx::query(
        r#"SELECT column_name,data_type,udt_name
           FROM information_schema.columns
           WHERE table_schema=$1 AND table_name=$2
           ORDER BY ordinal_position"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Err(format!("target table does not exist: {target_schema}.{target_table}").into());
    }
    let mut types = std::collections::HashMap::new();
    for row in rows {
        let name: String = row.try_get("column_name")?;
        let data_type: String = row.try_get("data_type")?;
        let udt_name: String = row.try_get("udt_name")?;
        let supported = matches!(
            udt_name.as_str(),
            "int2"
                | "int4"
                | "int8"
                | "float4"
                | "float8"
                | "text"
                | "varchar"
                | "bpchar"
                | "name"
                | "bytea"
        );
        if !supported {
            return Err(format!(
                "unsupported target type for {target_schema}.{target_table}.{name}: {data_type} ({udt_name}); import blocked before writes"
            ).into());
        }
        types.insert(name, udt_name);
    }
    for column in columns {
        if !types.contains_key(column) {
            return Err(format!(
                "target column is missing: {target_schema}.{target_table}.{column}"
            )
            .into());
        }
    }
    let pk_rows = sqlx::query(
        r#"SELECT kcu.column_name
           FROM information_schema.table_constraints tc
           JOIN information_schema.key_column_usage kcu
             ON kcu.constraint_catalog=tc.constraint_catalog
            AND kcu.constraint_schema=tc.constraint_schema
            AND kcu.constraint_name=tc.constraint_name
            AND kcu.table_name=tc.table_name
           WHERE tc.constraint_type='PRIMARY KEY'
             AND tc.table_schema=$1 AND tc.table_name=$2
           ORDER BY kcu.ordinal_position"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_all(pool)
    .await?;
    let actual_pk = pk_rows
        .iter()
        .map(|row| row.try_get::<String, _>("column_name"))
        .collect::<Result<Vec<_>, _>>()?;
    if actual_pk != primary_key_columns {
        return Err(format!(
            "target primary-key order mismatch: expected {:?}, found {:?}",
            primary_key_columns, actual_pk
        )
        .into());
    }
    Ok(())
}

/// Reject implicit SQLite-to-PostgreSQL coercions before a batch is written.
/// SQLite affinity is advisory, so compatibility is checked against each
/// decoded runtime storage class rather than only the declared column type.
pub async fn validate_import_batch_type_compatibility(
    pool: &PgPool,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    rows: &[Vec<SqliteCell>],
) -> Result<(), Box<dyn std::error::Error>> {
    use sqlx::Row;
    const TEXT_TYPES: [&str; 3] = ["text", "varchar", "bpchar"];
    let target_rows = sqlx::query(
        r#"SELECT column_name,udt_name
           FROM information_schema.columns
           WHERE table_schema=$1 AND table_name=$2"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_all(pool)
    .await?;
    let mut target_types = std::collections::HashMap::new();
    for row in target_rows {
        target_types.insert(
            row.try_get::<String, _>("column_name")?,
            row.try_get::<String, _>("udt_name")?,
        );
    }
    for (column_index, column) in columns.iter().enumerate() {
        let target_type = target_types.get(column).ok_or_else(|| {
            format!("target column is missing: {target_schema}.{target_table}.{column}")
        })?;
        for (row_index, row) in rows.iter().enumerate() {
            let cell = row
                .get(column_index)
                .ok_or("SQLite import row width does not match column contract")?;
            let compatible = match cell {
                SqliteCell::Null => true,
                SqliteCell::Integer(value) => match target_type.as_str() {
                    "int2" => i16::try_from(*value).is_ok(),
                    "int4" => i32::try_from(*value).is_ok(),
                    "int8" => true,
                    _ => false,
                },
                // SQLite REAL is an IEEE-754 f64. float4 would lose precision.
                SqliteCell::Real(_) => target_type == "float8",
                SqliteCell::Text(_) => TEXT_TYPES.contains(&target_type.as_str()),
                SqliteCell::Blob(_) => target_type == "bytea",
            };
            if !compatible {
                return Err(format!(
                    "lossy or unsupported SQLite value mapping at row {row_index}, column {column}: storage_class={} target_type={target_type}; batch rejected before writes",
                    match cell {
                        SqliteCell::Null => "NULL",
                        SqliteCell::Integer(_) => "INTEGER",
                        SqliteCell::Real(_) => "REAL",
                        SqliteCell::Text(_) => "TEXT",
                        SqliteCell::Blob(_) => "BLOB",
                    }
                ).into());
            }
        }
    }
    Ok(())
}

/// Import one reviewed SQLite table using keyset pagination, typed upsert,
/// target readback checksum verification, and durable batch checkpoints.
/// A crash after upsert but before checkpoint is safe to retry because the
/// target write is primary-key idempotent.
pub async fn import_reviewed_sqlite_table(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    migration_key: &str,
    source_fingerprint: &str,
    batch_size: usize,
) -> Result<u64, Box<dyn std::error::Error>> {
    use sqlx::Row;
    if batch_size == 0 || batch_size > 1000 {
        return Err("batch size must be between 1 and 1000".into());
    }
    let checkpoint = load_import_checkpoint(postgres, migration_key, source_fingerprint).await?;
    if checkpoint.status != "pending" && checkpoint.status != "running" {
        return Err(format!(
            "import run is not resumable from status {}",
            checkpoint.status
        )
        .into());
    }
    let contract = sqlx::query(
        r#"SELECT columns, primary_key_columns
           FROM runtime.sqlite_source_catalog
           WHERE source_database=$1 AND table_name=$2 AND schema_fingerprint=$3"#,
    )
    .bind(&checkpoint.source_database)
    .bind(&checkpoint.source_table)
    .bind(source_fingerprint)
    .fetch_one(postgres)
    .await?;
    let columns_json: sqlx::types::Json<serde_json::Value> = contract.try_get("columns")?;
    let pk_json: sqlx::types::Json<serde_json::Value> = contract.try_get("primary_key_columns")?;
    let columns = columns_json
        .0
        .as_array()
        .ok_or("catalog columns must be an array")?
        .iter()
        // Generated/hidden SQLite columns are not writable import targets.
        .filter(|item| {
            item.get("hidden")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)
                == 0
        })
        .map(|item| {
            item.get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or("catalog column has no name")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let primary_key_columns = pk_json
        .0
        .as_array()
        .ok_or("catalog PK must be an array")?
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_owned)
                .ok_or("invalid catalog PK entry")
        })
        .collect::<Result<Vec<_>, _>>()?;
    if primary_key_columns.is_empty() {
        return Err("automatic import requires a reviewed non-empty primary key".into());
    }
    if primary_key_columns.iter().any(|key| !columns.contains(key)) {
        return Err("automatic import cannot write a generated/hidden primary-key column".into());
    }
    preflight_import_target_contract(
        postgres,
        &checkpoint.target_schema,
        &checkpoint.target_table,
        &columns,
        &primary_key_columns,
    )
    .await?;
    let cursor = checkpoint
        .last_source_key
        .as_ref()
        .map(sqlite_key_from_json)
        .transpose()?;
    let mut cursor = cursor;
    let mut batch_number = checkpoint.next_batch_number;
    let mut total_written = 0_u64;

    loop {
        let rows = fetch_sqlite_keyset_batch(
            sqlite,
            &checkpoint.source_table,
            &columns,
            &primary_key_columns,
            cursor.as_deref(),
            batch_size,
        )
        .await?;
        if rows.is_empty() {
            break;
        }
        validate_import_batch_type_compatibility(
            postgres,
            &checkpoint.target_schema,
            &checkpoint.target_table,
            &columns,
            &rows,
        )
        .await?;
        let source_checksum = sqlite_rows_checksum(&rows);
        write_typed_import_batch(
            postgres,
            &checkpoint.target_schema,
            &checkpoint.target_table,
            &columns,
            &primary_key_columns,
            &rows,
        )
        .await?;
        let target_rows = fetch_postgres_rows_by_source_keys(
            postgres,
            &checkpoint.target_schema,
            &checkpoint.target_table,
            &columns,
            &primary_key_columns,
            &rows,
        )
        .await?;
        let target_checksum = sqlite_rows_checksum(&target_rows);
        if source_checksum != target_checksum {
            return Err(format!("batch {batch_number} target readback checksum mismatch").into());
        }
        let first_key = sqlite_batch_first_key(&rows, &columns, &primary_key_columns)?;
        let last_key = sqlite_batch_last_key(&rows, &columns, &primary_key_columns)?
            .ok_or("non-empty batch did not produce a last key")?;
        let written = write_and_checkpoint_import_batch(
            postgres,
            migration_key,
            batch_number,
            &checkpoint.target_schema,
            &checkpoint.target_table,
            &columns,
            &primary_key_columns,
            &rows,
            Some(sqlite_key_to_json(&first_key)),
            Some(sqlite_key_to_json(&last_key)),
            &source_checksum,
            &target_checksum,
        )
        .await?;
        total_written += written;
        cursor = Some(last_key);
        batch_number += 1;
    }
    Ok(total_written)
}

pub fn sqlite_batch_first_key(
    rows: &[Vec<SqliteCell>],
    columns: &[String],
    primary_key_columns: &[String],
) -> Result<Vec<SqliteCell>, Box<dyn std::error::Error>> {
    let first = rows
        .first()
        .ok_or("cannot extract a key from an empty batch")?;
    let mut key = Vec::with_capacity(primary_key_columns.len());
    for column in primary_key_columns {
        let index = columns
            .iter()
            .position(|candidate| candidate == column)
            .ok_or_else(|| format!("primary-key column missing: {column}"))?;
        let value = first.get(index).ok_or("source row width mismatch")?;
        if matches!(value, SqliteCell::Null) {
            return Err(format!("primary-key column {column} contains NULL").into());
        }
        key.push(value.clone());
    }
    Ok(key)
}

/// Execute a batch insert and append its ledger/checkpoint in one PostgreSQL
/// transaction. The caller supplies a checksum computed from the exact ordered
/// source batch and the corresponding target batch. A mismatch aborts commit.
pub async fn write_and_checkpoint_import_batch(
    pool: &PgPool,
    migration_key: &str,
    batch_number: i64,
    target_schema: &str,
    target_table: &str,
    columns: &[String],
    primary_key_columns: &[String],
    rows: &[Vec<SqliteCell>],
    first_source_key: Option<serde_json::Value>,
    last_source_key: Option<serde_json::Value>,
    source_checksum: &str,
    target_checksum: &str,
) -> Result<u64, Box<dyn std::error::Error>> {
    if source_checksum.is_empty()
        || target_checksum.is_empty()
        || source_checksum != target_checksum
    {
        return Err("source/target batch checksum mismatch; refusing to commit checkpoint".into());
    }
    if batch_number < 1 {
        return Err("batch number must be positive".into());
    }
    if rows.is_empty() {
        return Err("empty batches cannot advance an import checkpoint".into());
    }
    if target_schema.trim().is_empty()
        || target_table.trim().is_empty()
        || columns.is_empty()
        || primary_key_columns.is_empty()
        || rows.iter().any(|row| row.len() != columns.len())
        || columns.len().saturating_mul(rows.len()) > 60000
        || primary_key_columns.iter().any(|key| !columns.contains(key))
    {
        return Err("invalid or oversized transactional import batch contract".into());
    }
    let mut tx = pool.begin().await?;
    let run = sqlx::query(
        "SELECT status FROM runtime.migration_table_runs WHERE migration_key=$1 FOR UPDATE",
    )
    .bind(migration_key)
    .fetch_one(&mut *tx)
    .await?;
    use sqlx::Row;
    let status: String = run.try_get("status")?;
    if status != "pending" && status != "running" {
        return Err(format!("import run is not writable: {status}").into());
    }
    let expected: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(batch_number),0)+1 FROM runtime.migration_batch_ledger WHERE migration_key=$1",
    )
    .bind(migration_key)
    .fetch_one(&mut *tx)
    .await?;
    if batch_number != expected {
        return Err(format!("expected batch {expected}, received {batch_number}").into());
    }

    // The caller has already performed the idempotent upsert and verified
    // target readback. This transaction records only the durable ledger and
    // cursor, avoiding a second INSERT/UPDATE of every imported row.
    let rows_written = rows.len() as i64;
    sqlx::query(
        r#"INSERT INTO runtime.migration_batch_ledger
           (migration_key,batch_number,first_source_key,last_source_key,rows_read,rows_written,
            source_checksum_sha256,target_checksum_sha256,status)
           VALUES ($1,$2,$3,$4,$5,$5,$6,$7,'committed')"#,
    )
    .bind(migration_key)
    .bind(batch_number)
    .bind(first_source_key.map(sqlx::types::Json))
    .bind(last_source_key.map(sqlx::types::Json))
    .bind(rows_written)
    .bind(source_checksum)
    .bind(target_checksum)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"UPDATE runtime.migration_table_runs
           SET status='running', rows_read=rows_read+$2, rows_written=rows_written+$2,
               last_source_key=$3, started_at=COALESCE(started_at,now()), updated_at=now()
           WHERE migration_key=$1"#,
    )
    .bind(migration_key)
    .bind(rows_written)
    .bind(last_source_key.map(sqlx::types::Json))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows_written as u64)
}

/// Durable Elasticsearch projection event claimed by one worker lease.
#[derive(Debug, Clone)]
pub struct OutboxEvent {
    pub event_id: String,
    pub aggregate_type: String,
    pub aggregate_id: String,
    pub event_type: String,
    pub payload: serde_json::Value,
    pub attempt_count: i32,
}

/// Claim pending events without blocking other consumers. PostgreSQL row locks
/// and SKIP LOCKED ensure concurrent workers do not claim the same live lease.
pub async fn claim_outbox_events(
    pool: &PgPool,
    worker_id: &str,
    limit: i64,
    lease_seconds: i64,
) -> Result<Vec<OutboxEvent>, sqlx::Error> {
    use sqlx::Row;

    let worker_id = worker_id.trim();
    if worker_id.is_empty() {
        return Err(sqlx::Error::Protocol(
            "outbox worker_id must not be empty".into(),
        ));
    }
    let rows = sqlx::query(
        r#"WITH exhausted AS (
               UPDATE runtime.outbox_events
               SET dead_lettered_at = now(), lease_owner = NULL,
                   lease_expires_at = NULL,
                   last_error = COALESCE(last_error, 'lease expired after retry budget exhausted')
               WHERE processed_at IS NULL
                 AND dead_lettered_at IS NULL
                 AND attempt_count >= max_attempts
                 AND (lease_expires_at IS NULL OR lease_expires_at <= now())
               RETURNING event_id
           ), candidates AS (
               SELECT event_id
               FROM runtime.outbox_events
               WHERE processed_at IS NULL
                 AND dead_lettered_at IS NULL
                 AND attempt_count < max_attempts
                 AND available_at <= now()
                 AND (lease_expires_at IS NULL OR lease_expires_at <= now())
               ORDER BY available_at, created_at, event_id
               FOR UPDATE SKIP LOCKED
               LIMIT $1
           )
           UPDATE runtime.outbox_events AS event
           SET lease_owner = $2,
               lease_expires_at = now() + ($3 * interval '1 second'),
               attempt_count = event.attempt_count + 1,
               last_error = NULL
           FROM candidates
           WHERE event.event_id = candidates.event_id
           RETURNING event.event_id, event.aggregate_type, event.aggregate_id,
                     event.event_type, event.payload, event.attempt_count"#,
    )
    .bind(limit.clamp(1, 256))
    .bind(worker_id)
    .bind(lease_seconds.clamp(5, 900))
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|row| {
            Ok(OutboxEvent {
                event_id: row.try_get("event_id")?,
                aggregate_type: row.try_get("aggregate_type")?,
                aggregate_id: row.try_get("aggregate_id")?,
                event_type: row.try_get("event_type")?,
                payload: row.try_get("payload")?,
                attempt_count: row.try_get("attempt_count")?,
            })
        })
        .collect()
}

/// Mark an event complete only while the caller still owns its lease.
pub async fn acknowledge_outbox_event(
    pool: &PgPool,
    event_id: &str,
    worker_id: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE runtime.outbox_events
           SET processed_at = now(), lease_owner = NULL, lease_expires_at = NULL,
               last_error = NULL
           WHERE event_id = $1 AND lease_owner = $2 AND processed_at IS NULL
             AND dead_lettered_at IS NULL"#,
    )
    .bind(event_id)
    .bind(worker_id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Schedule a retry with exponential backoff, or dead-letter an exhausted event.
pub async fn retry_outbox_event(
    pool: &PgPool,
    event_id: &str,
    worker_id: &str,
    error: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE runtime.outbox_events
           SET dead_lettered_at = CASE
                   WHEN attempt_count >= max_attempts THEN now()
                   ELSE NULL
               END,
               available_at = CASE
                   WHEN attempt_count >= max_attempts THEN available_at
                   ELSE now() + (LEAST(300, power(2, LEAST(attempt_count, 8))::double precision) * interval '1 second')
               END,
               lease_owner = NULL,
               lease_expires_at = NULL,
               last_error = left($3, 4000)
           WHERE event_id = $1 AND lease_owner = $2 AND processed_at IS NULL
             AND dead_lettered_at IS NULL"#,
    )
    .bind(event_id)
    .bind(worker_id)
    .bind(error)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Register a table import only when its ownership and import policy were
/// explicitly reviewed against the current source schema fingerprint.
pub async fn register_reviewed_table_import(
    pools: &PostgresPools,
    migration_key: &str,
    source_database: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
    import_mode: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if migration_key.trim().is_empty() || target_table.trim().is_empty() {
        return Err("migration key and target table must not be empty".into());
    }
    let row = sqlx::query(
        r#"SELECT c.schema_fingerprint, r.owner_schema, r.ownership_status, r.import_mode
           FROM runtime.sqlite_source_catalog c
           JOIN runtime.sqlite_table_contract_reviews r
             ON r.source_database = c.source_database AND r.table_name = c.table_name
           WHERE c.source_database = $1 AND c.table_name = $2"#,
    )
    .bind(source_database)
    .bind(source_table)
    .fetch_one(&pools.runtime)
    .await?;
    use sqlx::Row;
    let fingerprint: String = row.try_get("schema_fingerprint")?;
    let owner_schema: Option<String> = row.try_get("owner_schema")?;
    let ownership_status: String = row.try_get("ownership_status")?;
    let reviewed_mode: String = row.try_get("import_mode")?;
    if ownership_status != "reviewed"
        || owner_schema.as_deref() != Some(target_schema)
        || reviewed_mode != import_mode
        || import_mode == "undecided"
    {
        return Err(format!(
            "table import blocked: ownership/import policy review mismatch for {source_database}.{source_table}"
        ).into());
    }
    let result = sqlx::query(
        r#"INSERT INTO runtime.migration_table_runs
           (migration_key, source_database, source_table, target_schema, target_table,
            import_mode, status, source_fingerprint, started_at, updated_at)
           VALUES ($1,$2,$3,$4,$5,$6,'pending',$7,now(),now())
           ON CONFLICT (migration_key) DO UPDATE SET
             status = 'pending', last_error = NULL, updated_at = now()
           WHERE runtime.migration_table_runs.source_database = EXCLUDED.source_database
             AND runtime.migration_table_runs.source_table = EXCLUDED.source_table
             AND runtime.migration_table_runs.target_schema = EXCLUDED.target_schema
             AND runtime.migration_table_runs.target_table = EXCLUDED.target_table
             AND runtime.migration_table_runs.import_mode = EXCLUDED.import_mode
             AND runtime.migration_table_runs.source_fingerprint = EXCLUDED.source_fingerprint
             AND runtime.migration_table_runs.status IN ('pending','failed')"#,
    )
    .bind(migration_key)
    .bind(source_database)
    .bind(source_table)
    .bind(target_schema)
    .bind(target_table)
    .bind(import_mode)
    .bind(fingerprint)
    .execute(&pools.runtime)
    .await?;
    if result.rows_affected() != 1 {
        return Err(
            "migration key already exists with a different contract or non-resumable status".into(),
        );
    }
    Ok(())
}

/// Persist a committed batch and advance the table checkpoint atomically.
pub async fn record_import_batch(
    pool: &PgPool,
    migration_key: &str,
    batch_number: i64,
    first_source_key: Option<serde_json::Value>,
    last_source_key: Option<serde_json::Value>,
    rows_read: i64,
    rows_written: i64,
    source_checksum: Option<&str>,
    target_checksum: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    if batch_number < 1 || rows_read < 0 || rows_written < 0 || rows_read != rows_written {
        return Err("invalid import batch: batch number and row parity must be valid".into());
    }
    let mut tx = pool.begin().await?;
    let run = sqlx::query(
        "SELECT status FROM runtime.migration_table_runs WHERE migration_key = $1 FOR UPDATE",
    )
    .bind(migration_key)
    .fetch_one(&mut *tx)
    .await?;
    use sqlx::Row;
    let status: String = run.try_get("status")?;
    if status != "pending" && status != "running" {
        return Err(format!("cannot append import batch while run status is {status}").into());
    }
    let expected: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(batch_number), 0) + 1 FROM runtime.migration_batch_ledger WHERE migration_key = $1",
    )
    .bind(migration_key)
    .fetch_one(&mut *tx)
    .await?;
    if batch_number != expected {
        return Err(
            format!("non-sequential batch: expected {expected}, got {batch_number}").into(),
        );
    }
    sqlx::query(
        r#"INSERT INTO runtime.migration_batch_ledger
           (migration_key,batch_number,first_source_key,last_source_key,rows_read,rows_written,
            source_checksum_sha256,target_checksum_sha256,status)
           VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'committed')"#,
    )
    .bind(migration_key)
    .bind(batch_number)
    .bind(first_source_key.map(sqlx::types::Json))
    .bind(last_source_key.as_ref().map(sqlx::types::Json))
    .bind(rows_read)
    .bind(rows_written)
    .bind(source_checksum)
    .bind(target_checksum)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"UPDATE runtime.migration_table_runs
           SET status='running', rows_read=rows_read+$2, rows_written=rows_written+$3,
               last_source_key=$4, started_at=COALESCE(started_at,now()), updated_at=now()
           WHERE migration_key=$1"#,
    )
    .bind(migration_key)
    .bind(rows_read)
    .bind(rows_written)
    .bind(last_source_key.map(sqlx::types::Json))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Decode the storage-class-preserving JSON cursor written by
/// `sqlite_key_to_json`. Malformed or unknown tags are rejected, never guessed.
pub fn sqlite_key_from_json(
    value: &serde_json::Value,
) -> Result<Vec<SqliteCell>, Box<dyn std::error::Error>> {
    let entries = value
        .as_array()
        .ok_or("SQLite cursor must be a JSON array")?;
    entries
        .iter()
        .map(|entry| {
            let kind = entry
                .get("type")
                .and_then(serde_json::Value::as_str)
                .ok_or("SQLite cursor cell is missing its type tag")?;
            match kind {
                "null" => Ok(SqliteCell::Null),
                "integer" => Ok(SqliteCell::Integer(
                    entry
                        .get("value")
                        .and_then(serde_json::Value::as_i64)
                        .ok_or("invalid integer cursor value")?,
                )),
                "real" => {
                    let bits = entry
                        .get("bits")
                        .and_then(serde_json::Value::as_u64)
                        .ok_or("invalid real cursor bits")?;
                    Ok(SqliteCell::Real(f64::from_bits(bits)))
                }
                "text" => Ok(SqliteCell::Text(
                    entry
                        .get("value")
                        .and_then(serde_json::Value::as_str)
                        .ok_or("invalid text cursor value")?
                        .to_owned(),
                )),
                "blob" => {
                    let encoded = entry
                        .get("hex")
                        .and_then(serde_json::Value::as_str)
                        .ok_or("invalid blob cursor value")?;
                    Ok(SqliteCell::Blob(hex::decode(encoded)?))
                }
                other => Err(format!("unsupported SQLite cursor cell type: {other}").into()),
            }
        })
        .collect()
}

/// Move a table import into validation only after all recorded batches have
/// matching row totals. This is a guarded state transition, not a parity pass.
pub async fn begin_import_validation(
    pool: &PgPool,
    migration_key: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE runtime.migration_table_runs
           SET status='validating', updated_at=now()
           WHERE migration_key=$1 AND status='running'
             AND rows_read=rows_written
             AND EXISTS (
                 SELECT 1 FROM runtime.migration_batch_ledger b
                 WHERE b.migration_key=runtime.migration_table_runs.migration_key
             )
             AND NOT EXISTS (
                 SELECT 1 FROM runtime.migration_batch_ledger b
                 WHERE b.migration_key=runtime.migration_table_runs.migration_key
                   AND b.status <> 'committed'
             )"#,
    )
    .bind(migration_key)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Persist a failure without discarding the last durable checkpoint. A failed
/// run can be inspected and explicitly re-registered after its cause is fixed.
pub async fn fail_import_run(
    pool: &PgPool,
    migration_key: &str,
    reason: &str,
) -> Result<bool, sqlx::Error> {
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(sqlx::Error::Protocol(
            "failure reason must not be empty".into(),
        ));
    }
    let result = sqlx::query(
        r#"UPDATE runtime.migration_table_runs
           SET status='failed', last_error=$2, updated_at=now()
           WHERE migration_key=$1 AND status IN ('pending','running','validating')"#,
    )
    .bind(migration_key)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Append a parity result. Results are immutable evidence, not overwritten state.
pub async fn record_import_validation(
    pool: &PgPool,
    migration_key: &str,
    validation_type: &str,
    status: &str,
    source_value: Option<serde_json::Value>,
    target_value: Option<serde_json::Value>,
    details: serde_json::Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"INSERT INTO runtime.migration_validation_results
           (migration_key,validation_type,status,source_value,target_value,details)
           VALUES ($1,$2,$3,$4,$5,$6)"#,
    )
    .bind(migration_key)
    .bind(validation_type)
    .bind(status)
    .bind(source_value.map(sqlx::types::Json))
    .bind(target_value.map(sqlx::types::Json))
    .bind(sqlx::types::Json(details))
    .execute(pool)
    .await?;
    Ok(())
}

/// Complete a table only when all mandatory parity validations passed.
pub async fn complete_table_import(
    pool: &PgPool,
    migration_key: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        r#"UPDATE runtime.migration_table_runs run
           SET status='completed', completed_at=now(), updated_at=now(), last_error=NULL
           WHERE run.migration_key=$1
             AND run.status IN ('running','validating')
             AND NOT EXISTS (
                 SELECT 1 FROM runtime.migration_validation_results v
                 WHERE v.migration_key=run.migration_key AND v.status <> 'passed'
             )
             AND NOT EXISTS (
                 SELECT required.validation_type
                 FROM (VALUES ('row_count'),('checksum'),('primary_key'),('foreign_key')) AS required(validation_type)
                 WHERE NOT EXISTS (
                     SELECT 1 FROM runtime.migration_validation_results v
                     WHERE v.migration_key=run.migration_key
                       AND v.validation_type=required.validation_type
                       AND v.status='passed'
                 )
             )
             AND run.rows_read=run.rows_written"#,
    )
    .bind(migration_key)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

/// Compare source/target row counts and verify that the target has a primary-key
/// constraint and the expected number of foreign-key constraints. This is a
/// structural/count preflight, not a substitute for value-level checksum parity.
pub async fn validate_import_table_structure(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    migration_key: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
    expected_foreign_key_count: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    use sqlx::Row;
    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !ALLOWED_SCHEMAS.contains(&target_schema)
        || source_table.trim().is_empty()
        || target_table.trim().is_empty()
    {
        return Err("invalid source/target table identity".into());
    }
    let escaped_source = source_table.replace('"', "\"\"");
    let source_count_sql = format!("SELECT COUNT(*) AS row_count FROM \"{escaped_source}\"");
    let source_count: i64 = sqlx::query(&source_count_sql)
        .fetch_one(sqlite)
        .await?
        .try_get("row_count")?;
    let target_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables t WHERE t.table_schema=$1 AND t.table_name=$2",
    )
    .bind(target_schema).bind(target_table).fetch_one(postgres).await?;
    if target_count != 1 {
        return Err("target table does not exist in the reviewed schema".into());
    }
    let target_rows: i64 = sqlx::query_scalar(&format!(
        "SELECT COUNT(*) FROM \"{}\".\"{}\"",
        target_schema.replace('"', "\"\""),
        target_table.replace('"', "\"\"")
    ))
    .fetch_one(postgres)
    .await?;

    let primary_key_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM information_schema.table_constraints
           WHERE constraint_schema=$1 AND table_name=$2 AND constraint_type='PRIMARY KEY'"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_one(postgres)
    .await?;
    let foreign_key_count: i64 = sqlx::query_scalar(
        r#"SELECT COUNT(*) FROM information_schema.table_constraints
           WHERE constraint_schema=$1 AND table_name=$2 AND constraint_type='FOREIGN KEY'"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_one(postgres)
    .await?;

    let row_count_passed = source_count == target_rows;
    record_import_validation(
        postgres,
        migration_key,
        "row_count",
        if row_count_passed { "passed" } else { "failed" },
        Some(serde_json::json!(source_count)),
        Some(serde_json::json!(target_rows)),
        serde_json::json!({"check":"exact_table_row_count"}),
    )
    .await?;
    let primary_key_passed = primary_key_count == 1;
    record_import_validation(
        postgres,
        migration_key,
        "primary_key",
        if primary_key_passed {
            "passed"
        } else {
            "failed"
        },
        Some(serde_json::json!({"expected":"one primary key"})),
        Some(serde_json::json!({"constraint_count":primary_key_count})),
        serde_json::json!({"check":"target_primary_key_constraint_exists"}),
    )
    .await?;
    let foreign_key_passed = foreign_key_count as usize == expected_foreign_key_count;
    record_import_validation(
        postgres, migration_key, "foreign_key",
        if foreign_key_passed { "passed" } else { "failed" },
        Some(serde_json::json!({"expected_count":expected_foreign_key_count})),
        Some(serde_json::json!({"actual_count":foreign_key_count})),
        serde_json::json!({"check":"foreign_key_constraint_count_only","semantic_mapping_verified":false}),
    ).await?;
    // Each batch is checkpointed only after a target readback checksum match.
    // Verify that the durable ledger contains no missing/mismatching checksum.
    let (batch_count, mismatch_count, ledger_rows_read, ledger_rows_written): (i64, i64, i64, i64) =
        sqlx::query_as(
            r#"SELECT COUNT(*)::BIGINT,
                      COUNT(*) FILTER (
                          WHERE source_checksum_sha256 IS NULL
                             OR target_checksum_sha256 IS NULL
                             OR source_checksum_sha256 <> target_checksum_sha256
                      )::BIGINT,
                      COALESCE(SUM(rows_read),0)::BIGINT,
                      COALESCE(SUM(rows_written),0)::BIGINT
               FROM runtime.migration_batch_ledger
               WHERE migration_key=$1 AND status='committed'"#,
        )
        .bind(migration_key)
        .fetch_one(postgres)
        .await?;
    let checksum_passed = batch_count > 0
        && mismatch_count == 0
        && ledger_rows_read == source_count
        && ledger_rows_written == target_rows;
    record_import_validation(
        postgres, migration_key, "checksum",
        if checksum_passed { "passed" } else { "failed" },
        Some(serde_json::json!({"batches":batch_count,"rows":ledger_rows_read})),
        Some(serde_json::json!({"mismatches":mismatch_count,"rows":ledger_rows_written})),
        serde_json::json!({"check":"per_batch_target_readback_sha256","batch_level_value_comparison":true}),
    ).await?;
    Ok(())
}

/// Compare SQLite FK column mappings and actions against PostgreSQL constraints.
/// This checks semantic column pairs, referenced table/columns and update/delete
/// actions. Cross-schema target references are resolved through information_schema.
pub async fn validate_import_foreign_key_mappings(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    migration_key: &str,
    source_database: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    use sqlx::Row;
    const ALLOWED_SCHEMAS: [&str; 6] = [
        "user_domain",
        "agent",
        "runtime",
        "evidence",
        "knowledge",
        "telemetry",
    ];
    if !matches!(source_database, "user" | "agent")
        || !ALLOWED_SCHEMAS.contains(&target_schema)
        || source_table.trim().is_empty()
        || target_table.trim().is_empty()
    {
        return Err("unsupported source/target table identity".into());
    }

    // Preserve SQLite FK identity and sequence. Flattening the rows without
    // these fields can make two different composite constraints look equal.
    let escaped = source_table.replace('"', "\"\"");
    let source_fk_rows = sqlx::query(&format!("PRAGMA foreign_key_list(\"{escaped}\")"))
        .fetch_all(sqlite)
        .await?;
    let mut source = Vec::with_capacity(source_fk_rows.len());
    for row in source_fk_rows {
        source.push((
            row.try_get::<i64, _>("id")?,
            row.try_get::<i64, _>("seq")?,
            row.try_get::<String, _>("from")?,
            row.try_get::<String, _>("table")?,
            row.try_get::<Option<String>, _>("to")?.unwrap_or_default(),
            normalize_fk_action(&row.try_get::<String, _>("on_update")?),
            normalize_fk_action(&row.try_get::<String, _>("on_delete")?),
        ));
    }

    // Read each PostgreSQL FK as ordered attribute pairs from pg_catalog.
    // pg_constraint.conkey/confkey are paired by WITH ORDINALITY, avoiding
    // the Cartesian product produced by joining information_schema C/U views.
    let target_rows = sqlx::query(
        r#"SELECT con.conname,
                  pair.ordinality::BIGINT AS sequence,
                  local_att.attname AS column_name,
                  ref_ns.nspname AS referenced_schema,
                  ref_rel.relname AS referenced_table,
                  ref_att.attname AS referenced_column,
                  CASE con.confupdtype
                    WHEN 'a' THEN 'NO ACTION' WHEN 'r' THEN 'RESTRICT'
                    WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL'
                    WHEN 'd' THEN 'SET DEFAULT' END AS update_rule,
                  CASE con.confdeltype
                    WHEN 'a' THEN 'NO ACTION' WHEN 'r' THEN 'RESTRICT'
                    WHEN 'c' THEN 'CASCADE' WHEN 'n' THEN 'SET NULL'
                    WHEN 'd' THEN 'SET DEFAULT' END AS delete_rule
           FROM pg_constraint con
           JOIN pg_class local_rel ON local_rel.oid=con.conrelid
           JOIN pg_namespace local_ns ON local_ns.oid=local_rel.relnamespace
           JOIN pg_class ref_rel ON ref_rel.oid=con.confrelid
           JOIN pg_namespace ref_ns ON ref_ns.oid=ref_rel.relnamespace
           CROSS JOIN LATERAL unnest(con.conkey,con.confkey)
             WITH ORDINALITY AS pair(local_attnum,ref_attnum,ordinality)
           JOIN pg_attribute local_att
             ON local_att.attrelid=local_rel.oid AND local_att.attnum=pair.local_attnum
           JOIN pg_attribute ref_att
             ON ref_att.attrelid=ref_rel.oid AND ref_att.attnum=pair.ref_attnum
           WHERE con.contype='f' AND local_ns.nspname=$1 AND local_rel.relname=$2
           ORDER BY con.conname,pair.ordinality"#,
    )
    .bind(target_schema)
    .bind(target_table)
    .fetch_all(postgres)
    .await?;

    let mut target = Vec::with_capacity(target_rows.len());
    for row in target_rows {
        let referenced_schema: String = row.try_get("referenced_schema")?;
        let referenced_table: String = row.try_get("referenced_table")?;
        let target_source_name = sqlx::query_scalar::<_, Option<String>>(
            r#"SELECT c.table_name
               FROM runtime.sqlite_table_contract_reviews r
               JOIN runtime.sqlite_source_catalog c
                 ON c.source_database=r.source_database AND c.table_name=r.table_name
               WHERE r.source_database=$1 AND r.owner_schema=$2 AND c.table_name=$3
               LIMIT 1"#,
        )
        .bind(source_database)
        .bind(&referenced_schema)
        .bind(&referenced_table)
        .fetch_optional(postgres)
        .await?
        .flatten()
        .unwrap_or(referenced_table);
        // Constraint name is retained to keep composite groups distinct. The
        // source id is represented in the same slot after deterministic sort.
        target.push((
            row.try_get::<String, _>("conname")?,
            row.try_get::<i64, _>("sequence")?,
            row.try_get::<String, _>("column_name")?,
            target_source_name,
            row.try_get::<String, _>("referenced_column")?,
            normalize_fk_action(&row.try_get::<String, _>("update_rule")?),
            normalize_fk_action(&row.try_get::<String, _>("delete_rule")?),
        ));
    }
    type ForeignKeyPair = (i64, String, String, String, String, String);
    let mut source_groups = std::collections::BTreeMap::<i64, Vec<ForeignKeyPair>>::new();
    for (id, sequence, from, table, to, update, delete) in source {
        source_groups
            .entry(id)
            .or_default()
            .push((sequence, from, table, to, update, delete));
    }
    let mut target_groups = std::collections::BTreeMap::<String, Vec<ForeignKeyPair>>::new();
    for (constraint, sequence, column, table, referenced_column, update, delete) in target {
        target_groups.entry(constraint).or_default().push((
            sequence,
            column,
            table,
            referenced_column,
            update,
            delete,
        ));
    }
    let mut source_shapes = source_groups.into_values().collect::<Vec<_>>();
    let mut target_shapes = target_groups.into_values().collect::<Vec<_>>();
    for group in &mut source_shapes {
        group.sort();
    }
    for group in &mut target_shapes {
        group.sort();
    }
    source_shapes.sort();
    target_shapes.sort();
    let passed = source_shapes == target_shapes;

    record_import_validation(
        postgres, migration_key, "foreign_key",
        if passed { "passed" } else { "failed" },
        Some(serde_json::json!(source_shapes)),
        Some(serde_json::json!(target_shapes)),
        serde_json::json!({"check":"ordered_composite_fk_groups_pairs_and_actions","constraint_group_boundaries_preserved":true}),
    ).await?;
    Ok(passed)
}

fn normalize_fk_action(action: &str) -> String {
    match action.trim().to_ascii_uppercase().as_str() {
        "NO ACTION" => "NO ACTION".to_owned(),
        "RESTRICT" => "RESTRICT".to_owned(),
        "CASCADE" => "CASCADE".to_owned(),
        "SET NULL" => "SET NULL".to_owned(),
        "SET DEFAULT" => "SET DEFAULT".to_owned(),
        other => other.to_owned(),
    }
}

/// Generate a DDL candidate, record its exact SHA-256 and require an explicit
/// approval status before execution. This function never auto-approves DDL.
pub async fn register_sqlite_ddl_candidate(
    pool: &PgPool,
    source_database: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    use sha2::{Digest, Sha256};
    let ddl: String =
        sqlx::query_scalar("SELECT runtime.render_sqlite_table_ddl_candidate($1,$2,$3,$4)")
            .bind(source_database)
            .bind(source_table)
            .bind(target_schema)
            .bind(target_table)
            .fetch_one(pool)
            .await?;
    let digest = hex::encode(Sha256::digest(ddl.as_bytes()));
    sqlx::query(
        r#"INSERT INTO runtime.sqlite_ddl_approvals
           (source_database,source_table,target_schema,target_table,ddl_candidate,ddl_sha256,status)
           VALUES ($1,$2,$3,$4,$5,$6,'pending')
           ON CONFLICT (source_database,source_table,target_schema,target_table)
           DO UPDATE SET ddl_candidate=EXCLUDED.ddl_candidate, ddl_sha256=EXCLUDED.ddl_sha256,
                         status='pending', approved_by=NULL, approved_at=NULL, updated_at=now()"#,
    )
    .bind(source_database)
    .bind(source_table)
    .bind(target_schema)
    .bind(target_table)
    .bind(&ddl)
    .bind(&digest)
    .execute(pool)
    .await?;
    Ok(digest)
}

/// Execute only the exact DDL candidate whose checksum has been explicitly
/// approved in runtime.sqlite_ddl_approvals. DDL and status transition commit
/// together. This creates an empty target table; it does not import data.
pub async fn apply_approved_sqlite_ddl_candidate(
    pool: &PgPool,
    source_database: &str,
    source_table: &str,
    target_schema: &str,
    target_table: &str,
    expected_sha256: &str,
) -> Result<bool, Box<dyn std::error::Error>> {
    use sha2::{Digest, Sha256};
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        r#"SELECT ddl_candidate,ddl_sha256,status
           FROM runtime.sqlite_ddl_approvals
           WHERE source_database=$1 AND source_table=$2
             AND target_schema=$3 AND target_table=$4
           FOR UPDATE"#,
    )
    .bind(source_database)
    .bind(source_table)
    .bind(target_schema)
    .bind(target_table)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    use sqlx::Row;
    let ddl: String = row.try_get("ddl_candidate")?;
    let stored_hash: String = row.try_get("ddl_sha256")?;
    let status: String = row.try_get("status")?;
    let actual_hash = hex::encode(Sha256::digest(ddl.as_bytes()));
    if status != "approved" || stored_hash != expected_sha256 || actual_hash != stored_hash {
        return Ok(false);
    }
    sqlx::query(&ddl).execute(&mut *tx).await?;
    let result = sqlx::query(
        r#"UPDATE runtime.sqlite_ddl_approvals
           SET status='applied', applied_at=now(), updated_at=now()
           WHERE source_database=$1 AND source_table=$2
             AND target_schema=$3 AND target_table=$4 AND status='approved'
             AND ddl_sha256=$5"#,
    )
    .bind(source_database)
    .bind(source_table)
    .bind(target_schema)
    .bind(target_table)
    .bind(expected_sha256)
    .execute(&mut *tx)
    .await?;
    if result.rows_affected() != 1 {
        return Err("DDL approval changed while applying candidate".into());
    }
    tx.commit().await?;
    Ok(true)
}

/// Import every explicitly reviewed and registered table for one source
/// database in dependency order. Tables without a reviewed copy/rebuild policy
/// are skipped, never inferred. Each table must already have an approved,
/// applied target DDL and a registered migration run.
pub async fn import_reviewed_database(
    sqlite: &sqlx::SqlitePool,
    postgres: &PgPool,
    source_database: &str,
    batch_size: usize,
) -> Result<Vec<(String, u64)>, Box<dyn std::error::Error>> {
    use sqlx::Row;
    if !matches!(source_database, "user" | "agent") {
        return Err("unsupported SQLite source database".into());
    }
    if batch_size == 0 || batch_size > 1000 {
        return Err("batch size must be between 1 and 1000".into());
    }
    let tables = sqlx::query(
        r#"SELECT c.table_name, c.schema_fingerprint, r.owner_schema, r.import_mode,
                  coalesce(fk.foreign_key_count,0)::BIGINT AS foreign_key_count,
                  run.migration_key, run.status,
                  d.creation_order
           FROM runtime.sqlite_source_catalog c
           JOIN runtime.sqlite_table_contract_reviews r
             ON r.source_database=c.source_database AND r.table_name=c.table_name
           JOIN runtime.sqlite_contract_dependency_order d
             ON d.source_database=c.source_database AND d.table_name=c.table_name
           LEFT JOIN (
               SELECT source_database,table_name,count(*) AS foreign_key_count
               FROM runtime.sqlite_contract_foreign_key_groups
               GROUP BY source_database,table_name
           ) fk ON fk.source_database=c.source_database AND fk.table_name=c.table_name
           JOIN runtime.migration_table_runs run
             ON run.source_database=c.source_database AND run.source_table=c.table_name
            AND run.source_fingerprint=c.schema_fingerprint
           WHERE c.source_database=$1
             AND r.ownership_status='reviewed'
             AND r.import_mode IN ('copy','rebuild')
             AND d.has_cycle=false
             AND run.status IN ('pending','running','validating')
           ORDER BY d.creation_order, c.table_name"#,
    )
    .bind(source_database)
    .fetch_all(postgres)
    .await?;

    let mut completed = Vec::with_capacity(tables.len());
    for row in tables {
        let table: String = row.try_get("table_name")?;
        let fingerprint: String = row.try_get("schema_fingerprint")?;
        let target_schema: String = row.try_get("owner_schema")?;
        let mode: String = row.try_get("import_mode")?;
        let fk_count: i64 = row.try_get("foreign_key_count")?;
        let migration_key: String = row.try_get("migration_key")?;
        let status: String = row.try_get("status")?;
        if status != "pending" && status != "running" {
            continue;
        }
        let target_table_row = sqlx::query(
            "SELECT target_table FROM runtime.migration_table_runs WHERE migration_key=$1",
        )
        .bind(&migration_key)
        .fetch_one(postgres)
        .await?;
        let target_table: String = target_table_row.try_get("target_table")?;
        let target_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.tables WHERE table_schema=$1 AND table_name=$2)",
        ).bind(&target_schema).bind(&target_table).fetch_one(postgres).await?;
        if !target_exists {
            return Err(format!(
                "target DDL is not applied for reviewed table {source_database}.{table} -> {target_schema}.{target_table} ({mode})"
            ).into());
        }
        let written = if status == "validating" {
            0
        } else {
            import_reviewed_sqlite_table(sqlite, postgres, &migration_key, &fingerprint, batch_size)
                .await?
        };
        if !finalize_reviewed_sqlite_table_import(
            sqlite,
            postgres,
            &migration_key,
            fk_count as usize,
        )
        .await?
        {
            return Err(format!("table finalization failed for {source_database}.{table}").into());
        }
        completed.push((table, written));
    }
    Ok(completed)
}

/// Run the reviewed, dependency-ordered SQLite import for both source databases.
/// This function never creates target DDL or changes source data: every table must
/// already have an approved contract, dependency order, target migration, and
/// resumable import ledger entry.
pub async fn import_all_reviewed_sqlite_domains(
    pools: &PostgresPools,
    user_sqlite: &sqlx::SqlitePool,
    agent_sqlite: &sqlx::SqlitePool,
    batch_size: usize,
) -> Result<(Vec<(String, u64)>, Vec<(String, u64)>), Box<dyn std::error::Error>> {
    if batch_size == 0 || batch_size > 1000 {
        return Err("batch size must be between 1 and 1000".into());
    }
    let user = import_reviewed_database(user_sqlite, &pools.user, "user", batch_size).await?;
    let agent = import_reviewed_database(agent_sqlite, &pools.agent, "agent", batch_size).await?;
    // Empty results are valid when all reviewed imports are already complete.
    Ok((user, agent))
}

/// Report the review/import coverage before an operator starts a bulk import.
/// Tables without reviewed ownership, dependency order, or an import run are
/// reported as blocked rather than silently skipped.
pub async fn inspect_reviewed_sqlite_import_coverage(
    postgres: &PgPool,
    source_database: &str,
) -> Result<serde_json::Value, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.table_name,c.schema_fingerprint,
                r.ownership_status,r.import_mode,r.owner_schema,
                d.creation_order,d.has_cycle,
                run.status AS import_status,run.migration_key
         FROM runtime.sqlite_source_catalog c
         LEFT JOIN runtime.sqlite_table_contract_reviews r
           ON r.source_database=c.source_database AND r.table_name=c.table_name
         LEFT JOIN runtime.sqlite_contract_dependency_order d
           ON d.source_database=c.source_database AND d.table_name=c.table_name
         LEFT JOIN runtime.migration_table_runs run
           ON run.source_database=c.source_database AND run.source_table=c.table_name
          AND run.source_fingerprint=c.schema_fingerprint
         WHERE c.source_database=$1 ORDER BY c.table_name",
    )
    .bind(source_database)
    .fetch_all(postgres)
    .await?;
    use sqlx::Row;
    let mut ready = Vec::new();
    let mut blocked = Vec::new();
    for row in rows {
        let table: String = row.try_get("table_name")?;
        let ownership: Option<String> = row.try_get("ownership_status")?;
        let mode: Option<String> = row.try_get("import_mode")?;
        let schema: Option<String> = row.try_get("owner_schema")?;
        let order: Option<i64> = row.try_get("creation_order")?;
        let cycle: Option<bool> = row.try_get("has_cycle")?;
        let status: Option<String> = row.try_get("import_status")?;
        let reason = if ownership.as_deref() != Some("reviewed") {
            Some("ownership_not_reviewed")
        } else if !matches!(mode.as_deref(), Some("copy" | "rebuild")) {
            Some("import_mode_not_approved")
        } else if schema.is_none() {
            Some("target_schema_missing")
        } else if order.is_none() || cycle != Some(false) {
            Some("dependency_order_missing_or_cyclic")
        } else if status.is_none() {
            Some("migration_run_missing")
        } else if !matches!(
            status.as_deref(),
            Some("pending" | "running" | "validating" | "completed")
        ) {
            Some("migration_run_not_resumable")
        } else {
            None
        };
        if let Some(reason) = reason {
            blocked.push(serde_json::json!({"table":table,"reason":reason,"status":status}));
        } else {
            ready.push(serde_json::json!({"table":table,"schema":schema,"creation_order":order,"status":status}));
        }
    }
    Ok(serde_json::json!({
        "source_database":source_database,
        "ready_count":ready.len(),
        "blocked_count":blocked.len(),
        "ready":ready,
        "blocked":blocked
    }))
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
    // Publish one complete inventory generation atomically. If inspection fails,
    // the transaction rolls back and the previous catalog remains authoritative.
    let mut tx = postgres.begin().await?;
    let generation: i64 = sqlx::query_scalar(
        "INSERT INTO runtime.sqlite_inventory_runs (source_database, table_count, status) VALUES ($1, $2, 'running') RETURNING generation",
    )
    .bind(source_name)
    .bind(table_count as i64)
    .fetch_one(&mut *tx)
    .await?;

    for table_row in tables {
        let table_name: String = table_row.try_get("name")?;
        let escaped_table = table_name.replace('"', "\"\"");
        // table_xinfo includes generated/hidden columns that table_info omits.
        let pragma = format!("PRAGMA table_xinfo(\"{escaped_table}\")");
        let column_rows = sqlx::query(&pragma).fetch_all(sqlite).await?;
        let definition_row =
            sqlx::query("SELECT sql FROM sqlite_master WHERE type='table' AND name=?")
                .bind(&table_name)
                .fetch_one(sqlite)
                .await?;
        let table_definition: Option<String> = definition_row.try_get("sql")?;
        let table_options = sqlite_table_options(table_definition.as_deref());

        let mut columns = Vec::with_capacity(column_rows.len());
        let mut primary_key_columns = Vec::new();
        for column_row in column_rows {
            let name: String = column_row.try_get("name")?;
            let declared_type: String = column_row.try_get("type")?;
            let not_null: i64 = column_row.try_get("notnull")?;
            let primary_key_order: i64 = column_row.try_get("pk")?;
            let hidden: i64 = column_row.try_get("hidden")?;
            let default_value: Option<String> = column_row.try_get("dflt_value")?;
            columns.push(serde_json::json!({
                "name": name,
                "declared_type": declared_type,
                "not_null": not_null != 0,
                "default_value": default_value,
                "primary_key_order": primary_key_order,
                "hidden": hidden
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

        let escaped_table = table_name.replace('"', "\"\"");
        let foreign_key_sql = format!("PRAGMA foreign_key_list(\"{escaped_table}\")");
        let foreign_key_rows = sqlx::query(&foreign_key_sql).fetch_all(sqlite).await?;
        let mut foreign_keys = Vec::with_capacity(foreign_key_rows.len());
        for row in foreign_key_rows {
            foreign_keys.push(serde_json::json!({
                "id": row.try_get::<i64, _>("id")?,
                "sequence": row.try_get::<i64, _>("seq")?,
                "referenced_table": row.try_get::<String, _>("table")?,
                "from_column": row.try_get::<String, _>("from")?,
                "to_column": row.try_get::<Option<String>, _>("to")?,
                "on_update": row.try_get::<String, _>("on_update")?,
                "on_delete": row.try_get::<String, _>("on_delete")?,
                "match": row.try_get::<String, _>("match")?
            }));
        }
        let foreign_keys_json = serde_json::to_value(foreign_keys)?;

        let index_list_sql = format!("PRAGMA index_list(\"{escaped_table}\")");
        let index_rows = sqlx::query(&index_list_sql).fetch_all(sqlite).await?;
        let mut indexes = Vec::with_capacity(index_rows.len());
        for index_row in index_rows {
            let index_name: String = index_row.try_get("name")?;
            let escaped_index = index_name.replace('"', "\"\"");
            let index_info_sql = format!("PRAGMA index_xinfo(\"{escaped_index}\")");
            let index_columns = sqlx::query(&index_info_sql).fetch_all(sqlite).await?;
            let mut indexed_columns = Vec::with_capacity(index_columns.len());
            for column in index_columns {
                indexed_columns.push(serde_json::json!({
                    "sequence": column.try_get::<i64, _>("seqno")?,
                    "column_id": column.try_get::<Option<i64>, _>("cid")?,
                    "column_name": column.try_get::<Option<String>, _>("name")?,
                    "descending": column.try_get::<i64, _>("desc")? != 0,
                    "collation": column.try_get::<Option<String>, _>("coll")?,
                    "is_key": column.try_get::<i64, _>("key")? != 0
                }));
            }
            let index_definition_row =
                sqlx::query("SELECT sql FROM sqlite_master WHERE type='index' AND name=?")
                    .bind(&index_name)
                    .fetch_one(sqlite)
                    .await?;
            let index_definition: Option<String> = index_definition_row.try_get("sql")?;
            indexes.push(serde_json::json!({
                "name": index_name,
                "unique": index_row.try_get::<i64, _>("unique")? != 0,
                "origin": index_row.try_get::<String, _>("origin")?,
                "partial": index_row.try_get::<i64, _>("partial")? != 0,
                "columns": indexed_columns,
                "definition": index_definition
            }));
        }
        let indexes_json = serde_json::to_value(indexes)?;
        let primary_key_json = serde_json::to_value(primary_key_columns)?;
        let fingerprint = {
            use sha2::{Digest, Sha256};
            let encoded = serde_json::to_vec(&serde_json::json!({
                "columns": columns_json,
                "primary_key": primary_key_json,
                "foreign_keys": foreign_keys_json,
                "indexes": indexes_json,
                "table_definition": table_definition.clone(),
                "table_options": table_options.clone()
            }))?;
            hex::encode(Sha256::digest(encoded))
        };

        sqlx::query(
            r#"INSERT INTO runtime.sqlite_source_catalog
               (source_database, table_name, columns, primary_key_columns, foreign_keys, indexes, table_definition, table_options, schema_fingerprint, inventory_generation, discovered_at)
               VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now())
               ON CONFLICT (source_database, table_name) DO UPDATE SET
                 columns = EXCLUDED.columns,
                 primary_key_columns = EXCLUDED.primary_key_columns,
                 foreign_keys = EXCLUDED.foreign_keys,
                 indexes = EXCLUDED.indexes,
                 table_definition = EXCLUDED.table_definition,
                 table_options = EXCLUDED.table_options,
                 schema_fingerprint = EXCLUDED.schema_fingerprint,
                 inventory_generation = EXCLUDED.inventory_generation,
                 discovered_at = EXCLUDED.discovered_at"#,
        )
        .bind(source_name)
        .bind(&table_name)
        .bind(sqlx::types::Json(columns_json))
        .bind(sqlx::types::Json(primary_key_json))
        .bind(sqlx::types::Json(foreign_keys_json))
        .bind(sqlx::types::Json(indexes_json))
        .bind(table_definition)
        .bind(sqlx::types::Json(table_options))
        .bind(fingerprint)
        .bind(generation)
        .execute(&mut *tx)
        .await?;
    }

    let objects = sqlx::query(
        "SELECT type, name, tbl_name, sql FROM sqlite_master WHERE type IN ('view', 'trigger') ORDER BY type, name",
    )
    .fetch_all(sqlite)
    .await?;
    for object in &objects {
        let object_type: String = object.try_get("type")?;
        let object_name: String = object.try_get("name")?;
        let table_name: String = object.try_get("tbl_name")?;
        let definition: Option<String> = object.try_get("sql")?;
        sqlx::query(
            r#"INSERT INTO runtime.sqlite_source_objects
               (source_database, object_type, object_name, table_name, definition, inventory_generation, discovered_at)
               VALUES ($1, $2, $3, $4, $5, $6, now())
               ON CONFLICT (source_database, object_type, object_name) DO UPDATE SET
                 table_name = EXCLUDED.table_name,
                 definition = EXCLUDED.definition,
                 inventory_generation = EXCLUDED.inventory_generation,
                 discovered_at = EXCLUDED.discovered_at"#,
        )
        .bind(source_name)
        .bind(object_type)
        .bind(object_name)
        .bind(table_name)
        .bind(definition)
        .bind(generation)
        .execute(&mut *tx)
        .await?;
    }

    // Remove catalog entries that disappeared from this source only after the
    // complete scan succeeded. This also handles dropped tables/views/triggers.
    sqlx::query(
        "DELETE FROM runtime.sqlite_source_catalog WHERE source_database = $1 AND inventory_generation IS DISTINCT FROM $2",
    )
    .bind(source_name)
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM runtime.sqlite_source_objects WHERE source_database = $1 AND inventory_generation IS DISTINCT FROM $2",
    )
    .bind(source_name)
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE runtime.sqlite_inventory_runs SET status = 'completed', completed_at = now() WHERE generation = $1",
    )
    .bind(generation)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    println!(
        "CRAI PostgreSQL migration inventory [{source_name}]: {} tables and {} views/triggers inspected",
        table_count,
        objects.len()
    );
    Ok(())
}

/// Parse SQLite's trailing table options independently of their order.
/// SQLite permits both "STRICT, WITHOUT ROWID" and "WITHOUT ROWID, STRICT".
fn sqlite_table_options(definition: Option<&str>) -> serde_json::Value {
    let suffix = definition
        .and_then(|sql| sql.rfind(')').map(|close| &sql[close + 1..]))
        .unwrap_or_default()
        .to_ascii_uppercase();
    let tokens = suffix
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let without_rowid = tokens.windows(2).any(|pair| pair == ["WITHOUT", "ROWID"]);
    let strict = tokens.iter().any(|token| *token == "STRICT");

    serde_json::json!({
        "without_rowid": without_rowid,
        "strict": strict
    })
}

#[cfg(test)]
mod tests {
    use super::sqlite_table_options;

    #[test]
    fn parses_strict_and_without_rowid_in_either_order() {
        let strict_first = sqlite_table_options(Some(
            "CREATE TABLE sample (id INTEGER PRIMARY KEY) STRICT, WITHOUT ROWID",
        ));
        assert_eq!(strict_first["strict"], true);
        assert_eq!(strict_first["without_rowid"], true);

        let without_rowid_first = sqlite_table_options(Some(
            "CREATE TABLE sample (id INTEGER PRIMARY KEY) WITHOUT ROWID, STRICT",
        ));
        assert_eq!(without_rowid_first["strict"], true);
        assert_eq!(without_rowid_first["without_rowid"], true);
    }

    #[test]
    fn does_not_detect_table_options_inside_column_definitions() {
        let options = sqlite_table_options(Some(
            "CREATE TABLE sample (strict TEXT, note TEXT DEFAULT 'WITHOUT ROWID')",
        ));
        assert_eq!(options["strict"], false);
        assert_eq!(options["without_rowid"], false);
    }

    #[test]
    fn handles_missing_table_definition() {
        let options = sqlite_table_options(None);
        assert_eq!(options["strict"], false);
        assert_eq!(options["without_rowid"], false);
    }
}
