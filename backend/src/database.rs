fn quote_sql_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('\"', "\"\""))
}

use serde_json::Value;
use sha2::Digest;
#[cfg(test)]
use sqlx::Connection;
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    Row, SqlitePool,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const MIN_SQLITE_POOL_CONNECTIONS: u32 = 1;
const MAX_SQLITE_POOL_CONNECTIONS: u32 = 32;

fn configured_pool_limit(value: Option<&str>, default: u32) -> u32 {
    value
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .filter(|value| (MIN_SQLITE_POOL_CONNECTIONS..=MAX_SQLITE_POOL_CONNECTIONS).contains(value))
        .unwrap_or(default)
}

async fn open_pool(path: &Path, max_connections: u32) -> Result<SqlitePool, sqlx::Error> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(sqlx::Error::Io)?;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));
    SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(max_connections)
        .acquire_timeout(Duration::from_secs(30))
        .connect_with(options)
        .await
}

pub fn spawn_writer_telemetry(
    user: crate::sqlite_writer::SqliteWriteQueue,
    agent: crate::sqlite_writer::SqliteWriteQueue,
) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.tick().await;
        loop {
            interval.tick().await;
            for (name, writer) in [("user", &user), ("agent", &agent)] {
                match writer.metrics().await {
                    Ok(metrics) => {
                        let acquire_avg = metrics
                            .acquire_total_micros
                            .checked_div(metrics.acquire_count)
                            .unwrap_or(0);
                        let query_avg = metrics
                            .query_total_micros
                            .checked_div(metrics.query_count)
                            .unwrap_or(0);
                        let transaction_avg = metrics
                            .transaction_total_micros
                            .checked_div(metrics.transaction_count)
                            .unwrap_or(0);
                        eprintln!(
                            "SQLite writer [{name}]: queued={}, capacity={}/{}, completed={}, failed={}, acquire_avg/max_us={}/{}, query_avg/max_us={}/{}, transaction_avg/max_us={}/{}, errors(pool_timeout/busy/locked/other)={}/{}/{}/{}",
                            metrics.queued_requests,
                            metrics.queue_capacity.saturating_sub(metrics.queue_available_slots),
                            metrics.queue_capacity,
                            metrics.completed_requests,
                            metrics.failed_requests,
                            acquire_avg,
                            metrics.acquire_max_micros,
                            query_avg,
                            metrics.query_max_micros,
                            transaction_avg,
                            metrics.transaction_max_micros,
                            metrics.pool_timeout_errors,
                            metrics.sqlite_busy_errors,
                            metrics.sqlite_locked_errors,
                            metrics.other_errors
                        );
                    }
                    Err(error) => {
                        eprintln!("SQLite writer telemetry [{name}] unavailable: {error}")
                    }
                }
            }
        }
    });
}

pub fn spawn_pool_telemetry(user: SqlitePool, agent: SqlitePool) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.tick().await;
        loop {
            interval.tick().await;
            for (name, pool) in [("user", &user), ("agent", &agent)] {
                let size = pool.size();
                let idle = pool.num_idle();
                let active = (size as usize).saturating_sub(idle);
                eprintln!(
                    "SQLite pool [{name}]: active={active}, idle={idle}, size={size}, max={}",
                    pool.options().get_max_connections()
                );
            }
        }
    });
}

async fn initialize_user_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS conversations (
            id TEXT PRIMARY KEY,
            project_id TEXT,
            title TEXT NOT NULL,
            is_archived INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS messages (
            id TEXT PRIMARY KEY,
            conversation_id TEXT NOT NULL,
            role TEXT NOT NULL,
            content TEXT NOT NULL,
            evidence_envelope_json TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(conversation_id) REFERENCES conversations(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS attachments (
            id TEXT PRIMARY KEY,
            message_id TEXT NOT NULL,
            filename TEXT NOT NULL,
            file_path TEXT NOT NULL,
            mime_type TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(message_id) REFERENCES messages(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_conversations_project ON conversations(project_id);
        CREATE INDEX IF NOT EXISTS idx_conversations_archived ON conversations(is_archived);
        CREATE INDEX IF NOT EXISTS idx_messages_conversation ON messages(conversation_id);

        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        "#,
    )
    .execute(pool)
    .await?;

    // Additive migration: preserve all existing Conversation Messages while
    // adding an optional Evidence Envelope column for newly saved assistant turns.
    let message_columns = sqlx::query("PRAGMA table_info(messages)")
        .fetch_all(pool)
        .await?;
    let has_evidence_envelope = message_columns.iter().any(|row| {
        row.get::<String, _>("name")
            .eq_ignore_ascii_case("evidence_envelope_json")
    });
    if !has_evidence_envelope {
        sqlx::query("ALTER TABLE messages ADD COLUMN evidence_envelope_json TEXT")
            .execute(pool)
            .await?;
    }
    // Version 2 records the additive Evidence Envelope migration independently
    // from the later QueryExecution/Retrieval schema migration (version 3).
    sqlx::query("INSERT OR IGNORE INTO schema_migrations(version) VALUES(2)")
        .execute(pool)
        .await?;
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS query_executions (
            id TEXT PRIMARY KEY,
            parent_execution_id TEXT,
            schema_version TEXT NOT NULL,
            query_text TEXT NOT NULL,
            normalized_query TEXT NOT NULL,
            planner_version TEXT NOT NULL,
            decomposed INTEGER NOT NULL DEFAULT 0,
            planned_queries_json TEXT NOT NULL,
            project_id TEXT,
            status TEXT NOT NULL DEFAULT 'planned',
            outcome_json TEXT,
            message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            completed_at TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_query_executions_created ON query_executions(created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_query_executions_message ON query_executions(message_id);
        CREATE INDEX IF NOT EXISTS idx_query_executions_project ON query_executions(project_id, created_at DESC);

        CREATE TABLE IF NOT EXISTS retrieval_runs (
            id TEXT PRIMARY KEY,
            parent_execution_id TEXT,
            query_execution_id TEXT NOT NULL REFERENCES query_executions(id) ON DELETE CASCADE,
            schema_version TEXT NOT NULL,
            generation_id TEXT,
            strategy TEXT NOT NULL,
            top_k INTEGER NOT NULL,
            status TEXT NOT NULL DEFAULT 'completed',
            metadata_json TEXT NOT NULL,
            message_id TEXT REFERENCES messages(id) ON DELETE SET NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_retrieval_runs_created ON retrieval_runs(created_at DESC);
        CREATE INDEX IF NOT EXISTS idx_retrieval_runs_query_execution ON retrieval_runs(query_execution_id, created_at);
        CREATE INDEX IF NOT EXISTS idx_retrieval_runs_message ON retrieval_runs(message_id);
        CREATE INDEX IF NOT EXISTS idx_retrieval_runs_generation ON retrieval_runs(generation_id);

        CREATE TABLE IF NOT EXISTS retrieval_channel_hits (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            retrieval_run_id TEXT NOT NULL REFERENCES retrieval_runs(id) ON DELETE CASCADE,
            query_index INTEGER NOT NULL,
            channel TEXT NOT NULL,
            chunk_id TEXT NOT NULL,
            rank INTEGER NOT NULL,
            score REAL,
            distance REAL,
            UNIQUE(retrieval_run_id, query_index, channel, chunk_id)
        );
        CREATE INDEX IF NOT EXISTS idx_retrieval_channel_hits_run ON retrieval_channel_hits(retrieval_run_id, query_index, channel, rank);

        CREATE TABLE IF NOT EXISTS retrieval_fallbacks (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            retrieval_run_id TEXT NOT NULL REFERENCES retrieval_runs(id) ON DELETE CASCADE,
            reason TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_retrieval_fallbacks_run ON retrieval_fallbacks(retrieval_run_id);
        "#,
    )
    .execute(pool)
    .await?;
    sqlx::query("INSERT OR IGNORE INTO schema_migrations(version) VALUES(3)")
        .execute(pool)
        .await?;
    // Additive QueryExecution lifecycle migration. Existing rows and evidence remain intact.
    let execution_columns = sqlx::query("PRAGMA table_info(query_executions)")
        .fetch_all(pool)
        .await?;
    let mut existing_columns = execution_columns
        .iter()
        .map(|row| row.get::<String, _>("name").to_ascii_lowercase())
        .collect::<std::collections::HashSet<_>>();
    for (name, definition) in [
        (
            "normalizer_version",
            "TEXT NOT NULL DEFAULT 'whitespace-v1'",
        ),
        ("retrieval_started_at", "TEXT"),
        ("retrieval_completed_at", "TEXT"),
        ("generation_started_at", "TEXT"),
        ("generation_completed_at", "TEXT"),
        ("review_completed_at", "TEXT"),
        ("backend_instance_id", "TEXT"),
        ("owner_instance_id", "TEXT"),
        ("owner_fencing_token", "INTEGER NOT NULL DEFAULT 0"),
        ("lease_expires_at", "TEXT"),
    ] {
        if existing_columns.insert(name.to_string()) {
            sqlx::query(&format!(
                "ALTER TABLE query_executions ADD COLUMN {name} {definition}"
            ))
            .execute(pool)
            .await?;
        }
    }
    sqlx::query("CREATE INDEX IF NOT EXISTS idx_query_executions_lease ON query_executions(status, lease_expires_at)")
        .execute(pool)
        .await?;
    sqlx::query("INSERT OR IGNORE INTO schema_migrations(version) VALUES(4)")
        .execute(pool)
        .await?;
    // Version 5 adds a shared parent correlation ID without changing the
    // existing QueryExecution and RetrievalRun child identities.
    for (table, column) in [
        ("query_executions", "parent_execution_id"),
        ("retrieval_runs", "parent_execution_id"),
    ] {
        let columns = sqlx::query(&format!("PRAGMA table_info({table})"))
            .fetch_all(pool)
            .await?;
        if !columns
            .iter()
            .any(|row| row.get::<String, _>("name").eq_ignore_ascii_case(column))
        {
            sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))
                .execute(pool)
                .await?;
        }
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_query_executions_parent ON query_executions(parent_execution_id, created_at DESC)"
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_retrieval_runs_parent ON retrieval_runs(parent_execution_id, created_at DESC)"
    )
    .execute(pool)
    .await?;
    sqlx::query("INSERT OR IGNORE INTO schema_migrations(version) VALUES(5)")
        .execute(pool)
        .await?;
    // Recover only executions whose explicit lease expired. A different live
    // Backend instance may be using this same SQLite database.
    sqlx::query(
        r#"UPDATE query_executions
           SET status='interrupted',
               outcome_json=COALESCE(outcome_json, '{"reason":"execution_lease_expired"}'),
               completed_at=CURRENT_TIMESTAMP
           WHERE status IN ('planned', 'retrieved')
             AND lease_expires_at IS NOT NULL
             AND lease_expires_at <= CURRENT_TIMESTAMP"#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Ensure the revision columns exist immediately after the base Agent schema is
/// created. Keep this migration adjacent to table creation so no later startup
/// initializer can observe a legacy asset_jobs layout.
async fn ensure_asset_job_revision_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let columns = sqlx::query("PRAGMA table_info(asset_jobs)")
        .fetch_all(pool)
        .await?;
    for (column, definition) in [
        (
            "priority",
            "INTEGER NOT NULL DEFAULT 50 CHECK(priority BETWEEN 0 AND 100)",
        ),
        ("parent_job_id", "TEXT"),
        (
            "revision_number",
            "INTEGER NOT NULL DEFAULT 0 CHECK(revision_number >= 0)",
        ),
    ] {
        if !columns
            .iter()
            .any(|row| row.get::<String, _>("name").eq_ignore_ascii_case(column))
        {
            let statement = format!("ALTER TABLE asset_jobs ADD COLUMN {column} {definition}");
            sqlx::query(&statement).execute(pool).await?;
            eprintln!("SQLite Agent schema migration: asset_jobs.{column} added");
        }
    }

    let verified = sqlx::query("PRAGMA table_info(asset_jobs)")
        .fetch_all(pool)
        .await?;
    for required in ["priority", "parent_job_id", "revision_number"] {
        if !verified
            .iter()
            .any(|row| row.get::<String, _>("name").eq_ignore_ascii_case(required))
        {
            return Err(sqlx::Error::Protocol(format!(
                "Agent DB schema migration incomplete: asset_jobs.{required} is missing"
            )));
        }
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_asset_jobs_parent_revision
         ON asset_jobs(asset_project_id,parent_job_id,revision_number DESC)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_asset_jobs_queue_priority
         ON asset_jobs(status,priority DESC,created_at_unix ASC)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

async fn initialize_agent_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS asset_projects (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            description TEXT,
            target_project_id TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS asset_pairing_codes (
            code_hash TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            expires_at_unix INTEGER NOT NULL,
            consumed_at_unix INTEGER,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS asset_agents (
            id TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            name TEXT NOT NULL,
            os TEXT NOT NULL,
            token_hash TEXT NOT NULL UNIQUE,
            blender_path TEXT,
            blender_version TEXT,
            status TEXT NOT NULL DEFAULT 'paired',
            last_seen_unix INTEGER,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_asset_agents_project ON asset_agents(asset_project_id);
        CREATE TABLE IF NOT EXISTS asset_directories (
            id TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            display_label TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE,
            FOREIGN KEY(agent_id) REFERENCES asset_agents(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS asset_agent_commands (
            id TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            command_type TEXT NOT NULL,
            payload_json TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'pending',
            result_json TEXT,
            created_at_unix INTEGER NOT NULL,
            claimed_at_unix INTEGER,
            claim_epoch INTEGER NOT NULL DEFAULT 0 CHECK(claim_epoch >= 0),
            completed_at_unix INTEGER,
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE,
            FOREIGN KEY(agent_id) REFERENCES asset_agents(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_asset_agent_commands_pending ON asset_agent_commands(agent_id, status, created_at_unix);
        CREATE TABLE IF NOT EXISTS asset_game_project_directories (
            id TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            game_project_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            display_label TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(asset_project_id,game_project_id),
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE,
            FOREIGN KEY(agent_id) REFERENCES asset_agents(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS asset_jobs (
            id TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            agent_id TEXT,
            job_type TEXT NOT NULL,
            title TEXT NOT NULL,
            brief TEXT NOT NULL,
            parameters_json TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('awaiting_approval','queued','running','succeeded','failed','cancelled')),
            priority INTEGER NOT NULL DEFAULT 50 CHECK(priority BETWEEN 0 AND 100),
            parent_job_id TEXT,
            revision_number INTEGER NOT NULL DEFAULT 0 CHECK(revision_number >= 0),
            result_json TEXT,
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE,
            FOREIGN KEY(agent_id) REFERENCES asset_agents(id) ON DELETE SET NULL
        );
        CREATE INDEX IF NOT EXISTS idx_asset_jobs_queue ON asset_jobs(status, created_at_unix);
        CREATE INDEX IF NOT EXISTS idx_asset_jobs_project_queue
            ON asset_jobs(asset_project_id,status,created_at_unix,id);
        CREATE TABLE IF NOT EXISTS asset_conversation_messages (
            id TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            job_id TEXT,
            role TEXT NOT NULL CHECK(role IN ('user','assistant','system')),
            content TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE,
            FOREIGN KEY(job_id) REFERENCES asset_jobs(id) ON DELETE SET NULL
        );
        CREATE INDEX IF NOT EXISTS idx_asset_conversation_project
            ON asset_conversation_messages(asset_project_id, created_at_unix, id);
        CREATE TABLE IF NOT EXISTS asset_artifacts (
            id TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            job_id TEXT NOT NULL,
            filename TEXT NOT NULL,
            content_type TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            sha256 TEXT NOT NULL,
            storage_path TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(job_id, filename),
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_asset_artifacts_job ON asset_artifacts(job_id);
        CREATE TABLE IF NOT EXISTS asset_promotions (
            id TEXT PRIMARY KEY,
            asset_project_id TEXT NOT NULL,
            game_project_id TEXT NOT NULL,
            job_id TEXT NOT NULL,
            agent_id TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            destination_relative_path TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('queued','completed','failed')),
            error_text TEXT,
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            UNIQUE(job_id,game_project_id),
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE,
            FOREIGN KEY(job_id) REFERENCES asset_jobs(id) ON DELETE CASCADE,
            FOREIGN KEY(agent_id) REFERENCES asset_agents(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_asset_promotions_project
            ON asset_promotions(asset_project_id,created_at_unix DESC);

        CREATE TABLE IF NOT EXISTS projects (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            description TEXT,
            root_path TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );

        CREATE TABLE IF NOT EXISTS agent_runs (
            id TEXT PRIMARY KEY,
            parent_execution_id TEXT,
            project_id TEXT NOT NULL,
            conversation_id TEXT,
            status TEXT NOT NULL CHECK(status IN ('running','completed','awaiting_approval','awaiting_user_verification','failed')),
            request_text TEXT NOT NULL,
            request_payload_json TEXT NOT NULL DEFAULT '{}',
            initial_answer TEXT NOT NULL DEFAULT '',
            tool_feedback_text TEXT NOT NULL DEFAULT '',
            final_answer TEXT NOT NULL DEFAULT '',
            actions_json TEXT NOT NULL DEFAULT '[]',
            result_json TEXT NOT NULL DEFAULT '[]',
            error_text TEXT,
            started_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            finished_at_unix INTEGER,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_runs_project_started
            ON agent_runs(project_id, started_at_unix DESC);

        -- Durable per-role state lets a resumed run distinguish completed specialist
        -- work from work that was interrupted or returned only as transient context.
        CREATE TABLE IF NOT EXISTS agent_run_role_states (
            run_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            role TEXT NOT NULL CHECK(role IN ('Architect','Developer','Reviewer','Tester')),
            stage TEXT NOT NULL,
            cycle INTEGER NOT NULL DEFAULT 0 CHECK(cycle >= 0),
            status TEXT NOT NULL CHECK(status IN ('running','completed','warning','failed')),
            output_json TEXT NOT NULL DEFAULT '{}',
            revision INTEGER NOT NULL DEFAULT 1 CHECK(revision >= 1),
            started_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            PRIMARY KEY(run_id,role,stage,cycle),
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_role_states_project
            ON agent_run_role_states(project_id,run_id,updated_at_unix DESC);
        CREATE INDEX IF NOT EXISTS idx_agent_run_role_states_role_status
            ON agent_run_role_states(project_id,run_id,role,status,updated_at_unix DESC);

        -- Human adjudication labels provide ground truth for persisted arbitration decisions.
        CREATE TABLE IF NOT EXISTS agent_arbitration_labels (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            finding_id TEXT NOT NULL,
            expected_decision TEXT NOT NULL CHECK(expected_decision IN ('accept','reject','defer')),
            actual_decision TEXT NOT NULL CHECK(actual_decision IN ('accept','reject','defer')),
            labeler_id TEXT NOT NULL,
            rationale TEXT NOT NULL,
            evidence_refs_json TEXT NOT NULL DEFAULT '[]',
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_arbitration_labels_project_time
            ON agent_arbitration_labels(project_id,created_at_unix DESC);
        CREATE INDEX IF NOT EXISTS idx_agent_arbitration_labels_finding
            ON agent_arbitration_labels(project_id,run_id,finding_id,labeler_id,created_at_unix DESC);

        -- Durable DAG dispatch leases. A task can have only one active lease,
        -- while completed/failed attempts remain available for audit and recovery.
        CREATE TABLE IF NOT EXISTS agent_task_dispatches (
            id TEXT PRIMARY KEY,
            parent_execution_id TEXT,
            project_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            agent_role TEXT NOT NULL CHECK(agent_role IN ('Architect','Developer','Reviewer','Tester')),
            status TEXT NOT NULL CHECK(status IN ('claimed','running','completed','failed','cancelled','expired')),
            attempt INTEGER NOT NULL DEFAULT 1 CHECK(attempt >= 1),
            lease_epoch INTEGER NOT NULL DEFAULT 1 CHECK(lease_epoch >= 1),
            lease_owner TEXT NOT NULL,
            lease_expires_at_unix INTEGER NOT NULL,
            retry_after_unix INTEGER NOT NULL DEFAULT 0,
            agent_run_id TEXT,
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(task_id) REFERENCES project_tasks(id) ON DELETE CASCADE,
            FOREIGN KEY(agent_run_id) REFERENCES agent_runs(id) ON DELETE SET NULL
        );
        CREATE INDEX IF NOT EXISTS idx_agent_task_dispatches_project
            ON agent_task_dispatches(project_id,status,updated_at_unix DESC);

        CREATE TABLE IF NOT EXISTS agent_project_dag_schedulers (
            project_id TEXT PRIMARY KEY,
            enabled INTEGER NOT NULL DEFAULT 0 CHECK(enabled IN (0,1)),
            max_parallelism INTEGER NOT NULL DEFAULT 3 CHECK(max_parallelism BETWEEN 1 AND 4),
            worker_id TEXT NOT NULL DEFAULT '',
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE UNIQUE INDEX IF NOT EXISTS idx_agent_task_dispatches_active_task
            ON agent_task_dispatches(task_id) WHERE status IN ('claimed','running');
        CREATE INDEX IF NOT EXISTS idx_agent_task_dispatches_lease_expiry
            ON agent_task_dispatches(project_id,lease_expires_at_unix,created_at_unix,id)
            WHERE status IN ('claimed','running');
        CREATE INDEX IF NOT EXISTS idx_agent_task_dispatches_retry_due
            ON agent_task_dispatches(project_id,retry_after_unix)
            WHERE status='failed' AND agent_run_id IS NOT NULL AND attempt<7;

        CREATE TABLE IF NOT EXISTS agent_task_role_states (
            run_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            role TEXT NOT NULL CHECK(role IN ('Architect','Developer','Reviewer','Tester')),
            stage TEXT NOT NULL,
            cycle INTEGER NOT NULL DEFAULT 0 CHECK(cycle >= 0),
            status TEXT NOT NULL CHECK(status IN ('running','completed','warning','failed')),
            output_json TEXT NOT NULL DEFAULT '{}',
            revision INTEGER NOT NULL DEFAULT 1 CHECK(revision >= 1),
            started_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            PRIMARY KEY(run_id,task_id,role,stage,cycle),
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(task_id) REFERENCES project_tasks(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_task_role_states_task
            ON agent_task_role_states(project_id,task_id,updated_at_unix DESC);

        -- Durable orchestration cursor. This is additive so existing run history
        -- and legacy two-round records remain readable during the transition.
        -- Immutable, task-scoped messages shared between agent roles. Sequence numbers
        -- are allocated under the same write transaction as the fenced insert.
        CREATE TABLE IF NOT EXISTS agent_inter_messages (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            task_id TEXT NOT NULL,
            dispatch_id TEXT NOT NULL,
            lease_epoch INTEGER NOT NULL CHECK(lease_epoch >= 1),
            sequence INTEGER NOT NULL CHECK(sequence >= 1),
            sender_role TEXT NOT NULL CHECK(sender_role IN ('Architect','Developer','Reviewer','Tester')),
            recipient_role TEXT NOT NULL CHECK(recipient_role IN ('Architect','Developer','Reviewer','Tester')),
            message_type TEXT NOT NULL CHECK(message_type IN ('request','response','finding','decision','handoff','status')),
            body TEXT NOT NULL,
            evidence_refs_json TEXT NOT NULL DEFAULT '[]',
            created_at_unix INTEGER NOT NULL,
            UNIQUE(run_id,task_id,sequence),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(task_id) REFERENCES project_tasks(id) ON DELETE CASCADE,
            FOREIGN KEY(dispatch_id) REFERENCES agent_task_dispatches(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_inter_messages_task_sequence
            ON agent_inter_messages(project_id,run_id,task_id,sequence);
        CREATE INDEX IF NOT EXISTS idx_agent_inter_messages_recipient
            ON agent_inter_messages(project_id,run_id,recipient_role,created_at_unix DESC);
        CREATE TABLE IF NOT EXISTS agent_evidence_attestations (
            attestation_id TEXT PRIMARY KEY, message_id TEXT NOT NULL, project_id TEXT NOT NULL,
            run_id TEXT NOT NULL, task_id TEXT NOT NULL,
            producer_role TEXT NOT NULL CHECK(producer_role IN ('Architect','Developer','Reviewer','Tester')),
            artifact_locator TEXT NOT NULL, sha256 TEXT NOT NULL CHECK(length(sha256)=64),
            byte_length INTEGER NOT NULL CHECK(byte_length >= 0), verified_at_unix INTEGER NOT NULL,
            FOREIGN KEY(message_id) REFERENCES agent_inter_messages(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(task_id) REFERENCES project_tasks(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_evidence_attestations_scope
            ON agent_evidence_attestations(project_id,run_id,task_id,producer_role,artifact_locator);
        CREATE TABLE IF NOT EXISTS agent_inter_message_cursors (
            run_id TEXT NOT NULL, task_id TEXT NOT NULL,
            last_sequence INTEGER NOT NULL CHECK(last_sequence >= 0),
            PRIMARY KEY(run_id,task_id),
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(task_id) REFERENCES project_tasks(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS agent_inter_message_deliveries (
            id TEXT PRIMARY KEY, run_id TEXT NOT NULL, task_id TEXT NOT NULL,
            dispatch_id TEXT NOT NULL, sender_role TEXT NOT NULL, stage TEXT NOT NULL,
            cycle INTEGER NOT NULL CHECK(cycle >= 0), status TEXT NOT NULL,
            message_id TEXT, created_at_unix INTEGER NOT NULL,
            UNIQUE(run_id,task_id,dispatch_id,sender_role,stage,cycle,status),
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(task_id) REFERENCES project_tasks(id) ON DELETE CASCADE,
            FOREIGN KEY(dispatch_id) REFERENCES agent_task_dispatches(id) ON DELETE CASCADE,
            FOREIGN KEY(message_id) REFERENCES agent_inter_messages(id) ON DELETE SET NULL
        );

        CREATE TABLE IF NOT EXISTS agent_run_execution_state (
            run_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            plan_json TEXT NOT NULL,
            current_stage TEXT NOT NULL,
            current_round INTEGER NOT NULL DEFAULT 0 CHECK(current_round >= 0),
            current_action_index INTEGER NOT NULL DEFAULT 0 CHECK(current_action_index >= 0),
            stage_budget_seconds INTEGER NOT NULL CHECK(stage_budget_seconds >= 0),
            stage_started_at_unix INTEGER NOT NULL,
            deadline_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            revision INTEGER NOT NULL DEFAULT 1 CHECK(revision >= 1),
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_execution_state_project
            ON agent_run_execution_state(project_id, current_stage, updated_at_unix DESC);

        -- Legacy Toolchain Job idempotency ledger; existing mappings are copied into the shared job ledger during initialization.
        CREATE TABLE IF NOT EXISTS agent_run_toolchain_jobs (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            action_key TEXT NOT NULL,
            asset_project_id TEXT NOT NULL,
            job_id TEXT NOT NULL UNIQUE,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(project_id,run_id,action_key),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE,
            FOREIGN KEY(job_id) REFERENCES asset_jobs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_toolchain_jobs_run
            ON agent_run_toolchain_jobs(project_id,run_id);

        -- Shared idempotency ledger for approval-gated Asset and Toolchain Jobs.
        -- job_id intentionally has no FK so a deleted job cannot erase the retry tombstone.
        CREATE TABLE IF NOT EXISTS agent_run_asset_jobs (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            action_key TEXT NOT NULL,
            asset_project_id TEXT NOT NULL,
            job_id TEXT NOT NULL UNIQUE,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(project_id,run_id,action_key),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(asset_project_id) REFERENCES asset_projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_asset_jobs_run
            ON agent_run_asset_jobs(project_id,run_id);

        -- Migrate legacy Toolchain Job idempotency mappings into the durable shared job ledger.
        INSERT OR IGNORE INTO agent_run_asset_jobs
            (id,project_id,run_id,action_key,asset_project_id,job_id,created_at_unix)
        SELECT 'migrated-toolchain-' || id,project_id,run_id,action_key,
               asset_project_id,job_id,created_at_unix
        FROM agent_run_toolchain_jobs;

        -- Bounded repair history with one attempt per distinct failure fingerprint.
        CREATE TABLE IF NOT EXISTS agent_run_repair_attempts (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            parent_execution_id TEXT,
            attempt_number INTEGER NOT NULL CHECK(attempt_number BETWEEN 1 AND 3),
            error_fingerprint TEXT NOT NULL,
            error_summary TEXT NOT NULL DEFAULT '',
            created_at_unix INTEGER NOT NULL,
            UNIQUE(project_id,run_id,attempt_number),
            UNIQUE(project_id,run_id,error_fingerprint),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_repair_attempts_run
            ON agent_run_repair_attempts(project_id,run_id,attempt_number);

        -- One durable lifecycle record groups the bounded repair attempts for an Agent Run.
        -- "active" is converted to "interrupted" on process startup; recovery is explicit
        -- and never silently replays a patch or toolchain job.
        CREATE TABLE IF NOT EXISTS agent_repair_runs (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'active'
                CHECK(status IN ('active','interrupted','awaiting_approval','awaiting_verification','verified_success','unresolved')),
            current_attempt_id TEXT,
            started_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            interrupted_at_unix INTEGER,
            recovery_count INTEGER NOT NULL DEFAULT 0 CHECK(recovery_count >= 0),
            last_error TEXT NOT NULL DEFAULT '',
            verification_evidence_json TEXT NOT NULL DEFAULT '[]',
            verification_evidence_sha256 TEXT NOT NULL DEFAULT '',
            UNIQUE(project_id,run_id),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(current_attempt_id) REFERENCES agent_run_repair_attempts(id) ON DELETE SET NULL
        );
        CREATE INDEX IF NOT EXISTS idx_agent_repair_runs_status
            ON agent_repair_runs(status,updated_at_unix);

        CREATE TABLE IF NOT EXISTS agent_repair_strategy_attempts (
            attempt_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            failure_class TEXT NOT NULL,
            strategy_id TEXT NOT NULL,
            strategy_text TEXT NOT NULL,
            outcome TEXT NOT NULL DEFAULT 'pending'
                CHECK(outcome IN ('pending','verified_success','unresolved','awaiting_user_verification','unverified')),
            outcome_summary TEXT NOT NULL DEFAULT '',
            verification_evidence_json TEXT NOT NULL DEFAULT '[]',
            verification_evidence_sha256 TEXT NOT NULL DEFAULT '',
            updated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(attempt_id) REFERENCES agent_run_repair_attempts(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_repair_strategy_attempts_history
            ON agent_repair_strategy_attempts(project_id,failure_class,outcome,updated_at_unix DESC);

        CREATE TABLE IF NOT EXISTS agent_repair_strategy_memory (
            project_id TEXT NOT NULL,
            failure_class TEXT NOT NULL,
            strategy_id TEXT NOT NULL,
            strategy_text TEXT NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
            verified_successes INTEGER NOT NULL DEFAULT 0 CHECK(verified_successes >= 0),
            unresolved_count INTEGER NOT NULL DEFAULT 0 CHECK(unresolved_count >= 0),
            last_outcome TEXT NOT NULL DEFAULT 'pending',
            last_summary TEXT NOT NULL DEFAULT '',
            last_verified_run_id TEXT,
            last_verification_evidence_sha256 TEXT NOT NULL DEFAULT '',
            updated_at_unix INTEGER NOT NULL,
            PRIMARY KEY(project_id,failure_class,strategy_id),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );

        CREATE TABLE IF NOT EXISTS agent_run_checkpoints (
            id TEXT PRIMARY KEY,
            run_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            action_round INTEGER NOT NULL CHECK(action_round IN (1,2)),
            action_index INTEGER NOT NULL CHECK(action_index >= 0),
            action_type TEXT NOT NULL,
            action_json TEXT NOT NULL,
            result_json TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(run_id, action_round, action_index),
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_checkpoints_run
            ON agent_run_checkpoints(project_id, run_id, action_round, action_index);

        CREATE TABLE IF NOT EXISTS agent_run_rounds (
            run_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            action_round INTEGER NOT NULL CHECK(action_round IN (1,2)),
            actions_json TEXT NOT NULL,
            action_count INTEGER NOT NULL CHECK(action_count BETWEEN 1 AND 12),
            status TEXT NOT NULL CHECK(status IN ('planned','running','completed')),
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            PRIMARY KEY(run_id,action_round),
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_rounds_project
            ON agent_run_rounds(project_id,run_id,action_round);

        CREATE TABLE IF NOT EXISTS agent_run_verification_checks (
            check_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            attached_at_unix INTEGER NOT NULL,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_verification_checks_run
            ON agent_run_verification_checks(project_id,run_id,attached_at_unix);

        CREATE TABLE IF NOT EXISTS agent_run_patch_batches (
            run_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            batch_id TEXT NOT NULL,
            action_round INTEGER NOT NULL CHECK(action_round IN (1,2)),
            action_index INTEGER NOT NULL CHECK(action_index >= 0),
            created_at_unix INTEGER NOT NULL,
            PRIMARY KEY(run_id,batch_id),
            UNIQUE(batch_id),
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(batch_id) REFERENCES project_patch_batches(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_run_patch_batches_run
            ON agent_run_patch_batches(project_id,run_id);

        CREATE TABLE IF NOT EXISTS agent_experiences (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            run_id TEXT NOT NULL,
            action_type TEXT NOT NULL,
            outcome TEXT NOT NULL,
            summary TEXT NOT NULL,
            confidence REAL NOT NULL DEFAULT 0.5 CHECK(confidence >= 0 AND confidence <= 1),
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(run_id) REFERENCES agent_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_agent_experiences_project_created
            ON agent_experiences(project_id, created_at_unix DESC);
        CREATE TABLE IF NOT EXISTS agent_experience_consolidations (
            project_id TEXT PRIMARY KEY,
            source_count INTEGER NOT NULL CHECK(source_count >= 0),
            source_digest TEXT NOT NULL CHECK(length(source_digest)=64),
            consolidated_json TEXT NOT NULL,
            consolidated_at_unix INTEGER NOT NULL,
            source_revision INTEGER NOT NULL DEFAULT 0 CHECK(source_revision >= 0),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS agent_experience_embedding_consolidations (
            project_id TEXT PRIMARY KEY,
            source_digest TEXT NOT NULL CHECK(length(source_digest)=64),
            model_id TEXT NOT NULL,
            clusters_json TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        -- Global capabilities are separate from project grants because acquisition APIs
        -- currently operate on a shared Knowledge workspace rather than a project resource.
        CREATE TABLE IF NOT EXISTS system_permission_grants (
            id TEXT PRIMARY KEY,
            capability TEXT NOT NULL CHECK(capability IN ('knowledge.acquire')),
            expires_at_unix INTEGER NOT NULL,
            revoked_at_unix INTEGER,
            created_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_system_permission_grants_active
            ON system_permission_grants(capability, revoked_at_unix, expires_at_unix);
        CREATE TABLE IF NOT EXISTS system_permission_audit (
            id TEXT PRIMARY KEY,
            grant_id TEXT NOT NULL,
            event_type TEXT NOT NULL CHECK(event_type IN ('granted','used','revoked')),
            actor TEXT NOT NULL,
            details_json TEXT NOT NULL,
            previous_hash TEXT,
            event_hash TEXT,
            created_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_system_permission_audit_created
            ON system_permission_audit(created_at_unix DESC);
        -- Project permissions belong to the Agent DB with projects, not the User DB.
        CREATE TABLE IF NOT EXISTS project_permission_grants (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            capability TEXT NOT NULL CHECK(capability IN ('workspace.read','workspace.write','process.execute','knowledge.acquire')),
            resource_scope TEXT NOT NULL DEFAULT 'project',
            expires_at_unix INTEGER,
            one_time INTEGER NOT NULL DEFAULT 0 CHECK(one_time IN (0,1)),
            consumed_at_unix INTEGER,
            revoked_at_unix INTEGER,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_project_permission_grants_active
            ON project_permission_grants(project_id, capability, revoked_at_unix, expires_at_unix);
        -- Keep audit history independent of project-row deletion and prohibit mutation.
        CREATE TABLE IF NOT EXISTS project_execution_audit (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            event_type TEXT NOT NULL,
            resource_id TEXT,
            actor TEXT NOT NULL,
            details_json TEXT NOT NULL,
            previous_hash TEXT,
            event_hash TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_project_execution_audit_chain
            ON project_execution_audit(project_id, created_at_unix);
        -- External Blender/Game/UI/Runtime producers append evidence only; commands are never replayed.
        CREATE TABLE IF NOT EXISTS cross_system_events (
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
            UNIQUE(project_id, source, external_event_id)
        );
        CREATE INDEX IF NOT EXISTS idx_cross_system_events_project_time
            ON cross_system_events(project_id, occurred_at_unix DESC, received_at_unix DESC);
        -- A project-only index is ordered by rowid after its key, matching the
        -- append-order keyset scan used by ledger verification.
        CREATE INDEX IF NOT EXISTS idx_cross_system_events_project_sequence
            ON cross_system_events(project_id);
        CREATE INDEX IF NOT EXISTS idx_cross_system_events_correlation
            ON cross_system_events(project_id, correlation_id);
        CREATE TABLE IF NOT EXISTS cross_system_projection_checkpoints (
            project_id TEXT PRIMARY KEY, schema_version INTEGER NOT NULL, last_rowid INTEGER NOT NULL,
            head_hash TEXT, source_counts_json TEXT NOT NULL, event_type_counts_json TEXT NOT NULL,
            checkpoint_hash TEXT NOT NULL, updated_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_cross_system_projection_updated
            ON cross_system_projection_checkpoints(updated_at_unix);
        CREATE TRIGGER IF NOT EXISTS trg_cross_system_events_no_update
        BEFORE UPDATE ON cross_system_events
        BEGIN
            SELECT RAISE(ABORT, 'cross_system_events is append-only');
        END;
        CREATE TRIGGER IF NOT EXISTS trg_cross_system_events_no_delete
        BEFORE DELETE ON cross_system_events
        BEGIN
            SELECT RAISE(ABORT, 'cross_system_events is append-only');
        END;
        CREATE TRIGGER IF NOT EXISTS trg_project_execution_audit_no_update
        BEFORE UPDATE ON project_execution_audit
        BEGIN
            SELECT RAISE(ABORT, 'project_execution_audit is append-only');
        END;
        CREATE TRIGGER IF NOT EXISTS trg_project_execution_audit_no_delete
        BEFORE DELETE ON project_execution_audit
        BEGIN
            SELECT RAISE(ABORT, 'project_execution_audit is append-only');
        END;
        CREATE TABLE IF NOT EXISTS project_patch_proposals (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            path TEXT NOT NULL,
            expected_sha256 TEXT NOT NULL,
            proposed_sha256 TEXT NOT NULL,
            original_content TEXT NOT NULL,
            proposed_content TEXT NOT NULL,
            unified_diff TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('proposed', 'approved', 'applied', 'rejected', 'rolled_back')),
            applied_sha256 TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_project_patch_proposals_project
            ON project_patch_proposals(project_id, created_at DESC);
        CREATE TABLE IF NOT EXISTS project_patch_batches (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            task_id TEXT,
            title TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('proposed', 'approved', 'applied', 'rejected')),
            file_count INTEGER NOT NULL CHECK(file_count BETWEEN 1 AND 20),
            total_bytes INTEGER NOT NULL CHECK(total_bytes BETWEEN 0 AND 5242880),
            agent_action_key TEXT,
            agent_action_hash TEXT,
            impact_analysis_json TEXT NOT NULL DEFAULT '{}',
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(task_id) REFERENCES project_tasks(id) ON DELETE SET NULL
        );
        CREATE INDEX IF NOT EXISTS idx_project_patch_batches_project
            ON project_patch_batches(project_id, created_at DESC);
        CREATE TABLE IF NOT EXISTS project_patch_batch_rollbacks (
            batch_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            status TEXT NOT NULL CHECK(status IN ('rolled_back')),
            files_json TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(batch_id) REFERENCES project_patch_batches(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );


        CREATE TABLE IF NOT EXISTS semantic_repair_lineage_cursors (
            project_id TEXT NOT NULL, repair_id TEXT NOT NULL,
            last_sequence INTEGER NOT NULL CHECK(last_sequence >= 0),
            PRIMARY KEY(project_id,repair_id),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS semantic_repair_lineage (
            id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT,
            patch_batch_id TEXT NOT NULL, repair_id TEXT NOT NULL, parent_event_id TEXT,
            sequence INTEGER NOT NULL CHECK(sequence >= 1),
            event_type TEXT NOT NULL CHECK(event_type IN ('proposed','approved','applied','rolled_back','verification_attached')),
            summary TEXT NOT NULL, metadata_json TEXT NOT NULL DEFAULT '{}', created_at_unix INTEGER NOT NULL,
            UNIQUE(project_id,repair_id,sequence),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(patch_batch_id) REFERENCES project_patch_batches(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_semantic_repair_lineage_project
            ON semantic_repair_lineage(project_id,repair_id,sequence);
        CREATE TRIGGER IF NOT EXISTS trg_semantic_repair_lineage_no_update
        BEFORE UPDATE ON semantic_repair_lineage BEGIN
            SELECT RAISE(ABORT,'semantic repair lineage is append-only');
        END;
        CREATE TRIGGER IF NOT EXISTS trg_semantic_repair_lineage_no_delete
        BEFORE DELETE ON semantic_repair_lineage BEGIN
            SELECT RAISE(ABORT,'semantic repair lineage retention is immutable');
        END;
        CREATE TABLE IF NOT EXISTS project_patch_batch_items (
            batch_id TEXT NOT NULL,
            proposal_id TEXT NOT NULL UNIQUE,
            ordinal INTEGER NOT NULL,
            PRIMARY KEY(batch_id, proposal_id),
            UNIQUE(batch_id, ordinal),
            FOREIGN KEY(batch_id) REFERENCES project_patch_batches(id) ON DELETE CASCADE,
            FOREIGN KEY(proposal_id) REFERENCES project_patch_proposals(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS project_patch_events (
            id TEXT PRIMARY KEY,
            proposal_id TEXT NOT NULL,
            project_id TEXT NOT NULL,
            event_type TEXT NOT NULL,
            from_status TEXT,
            to_status TEXT NOT NULL,
            actor TEXT NOT NULL DEFAULT 'user',
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(proposal_id) REFERENCES project_patch_proposals(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_project_patch_events_proposal
            ON project_patch_events(proposal_id, created_at ASC);
        CREATE TRIGGER IF NOT EXISTS trg_project_patch_created
        AFTER INSERT ON project_patch_proposals
        BEGIN
            INSERT INTO project_patch_events
                (id, proposal_id, project_id, event_type, from_status, to_status, actor)
            VALUES
                (lower(hex(randomblob(16))), NEW.id, NEW.project_id, 'created', NULL, NEW.status, 'api_client');
        END;
        CREATE TRIGGER IF NOT EXISTS trg_project_patch_status_changed
        AFTER UPDATE OF status ON project_patch_proposals
        WHEN OLD.status <> NEW.status
        BEGIN
            INSERT INTO project_patch_events
                (id, proposal_id, project_id, event_type, from_status, to_status, actor)
            VALUES
                (lower(hex(randomblob(16))), NEW.id, NEW.project_id, NEW.status, OLD.status, NEW.status, 'api_client');
        END;
        CREATE TABLE IF NOT EXISTS project_patch_locks (
            proposal_id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            operation TEXT NOT NULL CHECK(operation IN ('apply', 'rollback')),
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(proposal_id) REFERENCES project_patch_proposals(id) ON DELETE CASCADE,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE TABLE IF NOT EXISTS workspace_scan_runs (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            root_path TEXT NOT NULL,
            scanned_at_unix INTEGER NOT NULL,
            total_files INTEGER NOT NULL,
            total_bytes INTEGER NOT NULL,
            hashed_files INTEGER NOT NULL,
            skipped_hash_files INTEGER NOT NULL,
            scan_errors INTEGER NOT NULL,
            truncated INTEGER NOT NULL DEFAULT 0,
            persistence_status TEXT NOT NULL DEFAULT 'complete'
                CHECK(persistence_status IN ('staging','complete')),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_workspace_scan_runs_project
            ON workspace_scan_runs(project_id, scanned_at_unix DESC);
        CREATE TABLE IF NOT EXISTS workspace_files (
            scan_id TEXT NOT NULL,
            path TEXT NOT NULL,
            extension TEXT,
            size_bytes INTEGER NOT NULL,
            modified_unix INTEGER,
            sha256 TEXT,
            hash_skipped INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY(scan_id, path),
            FOREIGN KEY(scan_id) REFERENCES workspace_scan_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_workspace_files_scan ON workspace_files(scan_id);
        CREATE TABLE IF NOT EXISTS workspace_semantic_files (
            scan_id TEXT NOT NULL,
            path TEXT NOT NULL,
            language TEXT NOT NULL,
            analysis_json TEXT,
            analysis_error TEXT,
            PRIMARY KEY(scan_id, path),
            FOREIGN KEY(scan_id) REFERENCES workspace_scan_runs(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_workspace_semantic_files_scan
            ON workspace_semantic_files(scan_id, path);
        CREATE TABLE IF NOT EXISTS snapshot_blobs (
            sha256 TEXT PRIMARY KEY,
            size_bytes INTEGER NOT NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS snapshots (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            name TEXT NOT NULL,
            description TEXT,
            root_path TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            file_count INTEGER NOT NULL,
            total_bytes INTEGER NOT NULL,
            manifest_sha256 TEXT NOT NULL,
            manifest_json TEXT,
            status TEXT NOT NULL CHECK(status IN ('complete')),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_snapshots_project
            ON snapshots(project_id, created_at_unix DESC);
        CREATE TABLE IF NOT EXISTS snapshot_files (
            snapshot_id TEXT NOT NULL,
            path TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            modified_unix INTEGER,
            blob_sha256 TEXT NOT NULL,
            PRIMARY KEY(snapshot_id, path),
            FOREIGN KEY(snapshot_id) REFERENCES snapshots(id) ON DELETE CASCADE,
            FOREIGN KEY(blob_sha256) REFERENCES snapshot_blobs(sha256)
        );
        CREATE INDEX IF NOT EXISTS idx_snapshot_files_blob ON snapshot_files(blob_sha256);
        CREATE TABLE IF NOT EXISTS project_memory (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            memory_type TEXT NOT NULL,
            memory_key TEXT NOT NULL,
            content_json TEXT NOT NULL,
            source_scan_id TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            UNIQUE(project_id, memory_type, memory_key),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(source_scan_id) REFERENCES workspace_scan_runs(id) ON DELETE SET NULL
        );
        CREATE INDEX IF NOT EXISTS idx_project_memory_project_updated
            ON project_memory(project_id, updated_at DESC);
        CREATE TABLE IF NOT EXISTS project_tasks (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            title TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'planned',
            details_json TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_project_tasks_project_updated
            ON project_tasks(project_id, updated_at DESC);

        -- Immutable snapshots of accepted task-graph revisions. Task rows remain
        -- authoritative for current lifecycle state; snapshots provide plan lineage.
        CREATE TABLE IF NOT EXISTS agent_project_plan_revisions (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            revision INTEGER NOT NULL CHECK(revision >= 1),
            base_revision INTEGER NOT NULL CHECK(base_revision >= 0),
            trigger_task_id TEXT,
            reason TEXT NOT NULL,
            plan_json TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(project_id, revision),
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(trigger_task_id) REFERENCES project_tasks(id) ON DELETE SET NULL
        );
        CREATE INDEX IF NOT EXISTS idx_agent_project_plan_revisions_project
            ON agent_project_plan_revisions(project_id, revision DESC);
        CREATE TABLE IF NOT EXISTS project_file_changes (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            scan_id TEXT,
            path TEXT NOT NULL,
            change_type TEXT NOT NULL,
            before_sha256 TEXT,
            after_sha256 TEXT,
            origin TEXT NOT NULL DEFAULT 'external',
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE CASCADE,
            FOREIGN KEY(scan_id) REFERENCES workspace_scan_runs(id) ON DELETE SET NULL
        );
        CREATE INDEX IF NOT EXISTS idx_project_file_changes_project
            ON project_file_changes(project_id, created_at DESC);

        -- On-demand knowledge acquisition is isolated from the primary corpus.
        -- Originals are represented by immutable, content-addressed versions.
        CREATE TABLE IF NOT EXISTS knowledge_research_requests (
            id TEXT PRIMARY KEY,
            query TEXT NOT NULL,
            scope_json TEXT,
            status TEXT NOT NULL DEFAULT 'pending'
                CHECK(status IN ('pending', 'searching', 'completed', 'failed', 'cancelled')),
            error TEXT,
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_research_requests_status
            ON knowledge_research_requests(status, updated_at_unix DESC);

        CREATE TABLE IF NOT EXISTS knowledge_research_candidates (
            id TEXT PRIMARY KEY,
            research_request_id TEXT,
            title TEXT NOT NULL,
            canonical_url TEXT NOT NULL,
            domain TEXT NOT NULL,
            snippet TEXT,
            search_engine TEXT,
            published_at TEXT,
            relevance_score INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'discovered'
                CHECK(status IN ('discovered', 'selected', 'rejected', 'acquired')),
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(research_request_id) REFERENCES knowledge_research_requests(id) ON DELETE SET NULL,
            UNIQUE(research_request_id, canonical_url)
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_research_candidates_request
            ON knowledge_research_candidates(research_request_id, relevance_score DESC);

        CREATE TABLE IF NOT EXISTS knowledge_sources (
            id TEXT PRIMARY KEY,
            canonical_url TEXT NOT NULL,
            title TEXT,
            publisher TEXT,
            domain TEXT,
            document_type TEXT,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(canonical_url)
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_sources_domain
            ON knowledge_sources(domain);

        CREATE TABLE IF NOT EXISTS knowledge_source_versions (
            id TEXT PRIMARY KEY,
            source_id TEXT NOT NULL,
            research_request_id TEXT,
            predecessor_version_id TEXT,
            version_label TEXT,
            published_at TEXT,
            updated_at TEXT,
            acquired_at_unix INTEGER NOT NULL,
            content_type TEXT,
            content_sha256 TEXT NOT NULL,
            archive_relative_path TEXT NOT NULL,
            acquisition_status TEXT NOT NULL
                CHECK(acquisition_status IN ('complete', 'partial', 'failed')),
            FOREIGN KEY(source_id) REFERENCES knowledge_sources(id) ON DELETE RESTRICT,
            FOREIGN KEY(research_request_id) REFERENCES knowledge_research_requests(id) ON DELETE SET NULL,
            FOREIGN KEY(predecessor_version_id) REFERENCES knowledge_source_versions(id) ON DELETE RESTRICT,
            UNIQUE(source_id, content_sha256)
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_source_versions_source
            ON knowledge_source_versions(source_id, acquired_at_unix DESC);

        CREATE TABLE IF NOT EXISTS knowledge_artifacts (
            id TEXT PRIMARY KEY,
            source_version_id TEXT NOT NULL,
            artifact_type TEXT NOT NULL
                CHECK(artifact_type IN ('extracted_text', 'structured_knowledge')),
            format TEXT NOT NULL,
            content TEXT NOT NULL,
            content_sha256 TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(source_version_id) REFERENCES knowledge_source_versions(id) ON DELETE RESTRICT,
            UNIQUE(source_version_id, artifact_type, content_sha256)
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_artifacts_version
            ON knowledge_artifacts(source_version_id, artifact_type);

        CREATE TABLE IF NOT EXISTS knowledge_artifact_terms (
            artifact_id TEXT NOT NULL,
            section_index INTEGER NOT NULL,
            term TEXT NOT NULL,
            term_frequency INTEGER NOT NULL CHECK(term_frequency > 0),
            PRIMARY KEY(artifact_id, section_index, term),
            FOREIGN KEY(artifact_id) REFERENCES knowledge_artifacts(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_artifact_terms_term
            ON knowledge_artifact_terms(term, artifact_id);

        CREATE TABLE IF NOT EXISTS knowledge_claims (
            id TEXT PRIMARY KEY,
            artifact_id TEXT NOT NULL,
            claim_text TEXT NOT NULL,
            evidence_reference TEXT,
            validation_status TEXT NOT NULL DEFAULT 'unverified'
                CHECK(validation_status IN ('unverified', 'verified', 'conflicted', 'rejected')),
            validation_notes TEXT,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(artifact_id) REFERENCES knowledge_artifacts(id) ON DELETE RESTRICT
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_claims_validation
            ON knowledge_claims(validation_status, created_at_unix DESC);

        CREATE TABLE IF NOT EXISTS knowledge_claim_reviews (
            id TEXT PRIMARY KEY,
            claim_id TEXT NOT NULL,
            reviewer TEXT NOT NULL,
            assessment TEXT NOT NULL
                CHECK(assessment IN ('supported', 'contradicted', 'insufficient', 'conflicted')),
            rationale TEXT NOT NULL,
            evidence_quote TEXT,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(claim_id) REFERENCES knowledge_claims(id) ON DELETE RESTRICT
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_claim_reviews_claim
            ON knowledge_claim_reviews(claim_id, created_at_unix DESC);

        CREATE TABLE IF NOT EXISTS knowledge_acquisition_evaluation_datasets (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            version TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(name, version)
        );
        CREATE TABLE IF NOT EXISTS knowledge_acquisition_evaluation_cases (
            id TEXT PRIMARY KEY,
            dataset_id TEXT NOT NULL,
            case_key TEXT NOT NULL,
            section_index INTEGER NOT NULL,
            expected_quote TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(dataset_id) REFERENCES knowledge_acquisition_evaluation_datasets(id) ON DELETE CASCADE,
            UNIQUE(dataset_id, case_key)
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_acquisition_eval_cases_dataset
            ON knowledge_acquisition_evaluation_cases(dataset_id, case_key);

        CREATE TABLE IF NOT EXISTS knowledge_acquisition_evaluations (
            id TEXT PRIMARY KEY,
            artifact_id TEXT NOT NULL,
            report_json TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            FOREIGN KEY(artifact_id) REFERENCES knowledge_artifacts(id) ON DELETE RESTRICT
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_acquisition_evaluations_artifact
            ON knowledge_acquisition_evaluations(artifact_id, created_at_unix DESC);

        CREATE TABLE IF NOT EXISTS knowledge_refresh_schedules (
            source_id TEXT PRIMARY KEY,
            interval_seconds INTEGER NOT NULL CHECK(interval_seconds >= 3600 AND interval_seconds <= 2592000),
            enabled INTEGER NOT NULL DEFAULT 1 CHECK(enabled IN (0, 1)),
            next_refresh_at_unix INTEGER NOT NULL,
            last_refresh_at_unix INTEGER,
            last_error TEXT,
            failure_count INTEGER NOT NULL DEFAULT 0 CHECK(failure_count >= 0),
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(source_id) REFERENCES knowledge_sources(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_refresh_schedules_due
            ON knowledge_refresh_schedules(enabled, next_refresh_at_unix);

        CREATE TABLE IF NOT EXISTS agent_runtime_probe_health (
            runtime_url TEXT PRIMARY KEY,
            consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK(consecutive_failures >= 0),
            open_until_unix INTEGER,
            updated_at_unix INTEGER NOT NULL,
            probe_lease_until_unix INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_agent_runtime_probe_health_updated
            ON agent_runtime_probe_health(updated_at_unix DESC);
         CREATE TABLE IF NOT EXISTS agent_runtime_pool_leases (
             id TEXT PRIMARY KEY,
             runtime_url TEXT NOT NULL,
             lease_expires_at_unix INTEGER NOT NULL,
             created_at_unix INTEGER NOT NULL
         );
         CREATE INDEX IF NOT EXISTS idx_agent_runtime_pool_leases_endpoint
             ON agent_runtime_pool_leases(runtime_url,lease_expires_at_unix);
        CREATE TABLE IF NOT EXISTS cognitive_profiles (
            id TEXT PRIMARY KEY CHECK(id = 'default'),
            personality_json TEXT NOT NULL DEFAULT '{}',
            philosophy_json TEXT NOT NULL DEFAULT '{}',
            communication_json TEXT NOT NULL DEFAULT '{}',
            boundaries_json TEXT NOT NULL DEFAULT '{}',
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS cognitive_experiences (
            id TEXT PRIMARY KEY,
            category TEXT NOT NULL,
            situation TEXT NOT NULL,
            decision TEXT NOT NULL,
            rationale TEXT NOT NULL DEFAULT '',
            outcome TEXT NOT NULL DEFAULT '',
            tags_json TEXT NOT NULL DEFAULT '[]',
            confidence REAL NOT NULL DEFAULT 0.5 CHECK(confidence >= 0 AND confidence <= 1),
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_cognitive_experiences_created
            ON cognitive_experiences(created_at DESC, category);
        CREATE TABLE IF NOT EXISTS cognitive_experience_deletion_audit (
            id TEXT PRIMARY KEY,
            experience_id TEXT NOT NULL,
            category TEXT NOT NULL,
            lifecycle_event_count INTEGER NOT NULL CHECK(lifecycle_event_count >= 0),
            actor TEXT NOT NULL,
            deleted_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_cognitive_experience_deletion_audit_deleted
            ON cognitive_experience_deletion_audit(deleted_at_unix DESC);
        CREATE TRIGGER IF NOT EXISTS trg_cognitive_experience_deletion_audit_no_update
        BEFORE UPDATE ON cognitive_experience_deletion_audit
        BEGIN SELECT RAISE(ABORT,'cognitive experience deletion audit is append-only'); END;
        CREATE TRIGGER IF NOT EXISTS trg_cognitive_experience_deletion_audit_no_delete
        BEFORE DELETE ON cognitive_experience_deletion_audit
        BEGIN SELECT RAISE(ABORT,'cognitive experience deletion audit is append-only'); END;

        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        "#,
    )
    .execute(pool)
    .await?;

    // Upgrade legacy asset_jobs tables before any subsequent startup initializer
    // can issue queries that reference revision metadata.
    ensure_asset_job_revision_schema(pool).await?;

    // A Workspace scan is published only after every bounded Writer batch has
    // committed. Existing scans predate this marker and are treated as complete.
    let workspace_scan_columns = sqlx::query("PRAGMA table_info(workspace_scan_runs)")
        .fetch_all(pool)
        .await?;
    if !workspace_scan_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "persistence_status")
    {
        sqlx::query(
            "ALTER TABLE workspace_scan_runs
             ADD COLUMN persistence_status TEXT NOT NULL DEFAULT 'complete'
             CHECK(persistence_status IN ('staging','complete'))",
        )
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_workspace_scan_runs_published
         ON workspace_scan_runs(project_id,persistence_status,scanned_at_unix DESC)",
    )
    .execute(pool)
    .await?;

    // Parent Execution correlation spans the independent User and Agent
    // databases through opaque IDs, never cross-database foreign keys.
    for (table, column) in [
        ("agent_runs", "parent_execution_id"),
        ("agent_task_dispatches", "parent_execution_id"),
        ("agent_run_repair_attempts", "parent_execution_id"),
        ("semantic_repair_lineage", "parent_execution_id"),
    ] {
        let columns = sqlx::query(&format!("PRAGMA table_info({table})"))
            .fetch_all(pool)
            .await?;
        if !columns
            .iter()
            .any(|row| row.get::<String, _>("name").eq_ignore_ascii_case(column))
        {
            sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))
                .execute(pool)
                .await?;
        }
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_agent_runs_parent ON agent_runs(parent_execution_id,started_at_unix DESC)"
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_agent_dispatches_parent ON agent_task_dispatches(parent_execution_id,created_at_unix DESC)"
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_semantic_repair_lineage_parent ON semantic_repair_lineage(parent_execution_id,created_at_unix)"
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_agent_repair_attempts_parent ON agent_run_repair_attempts(parent_execution_id,created_at_unix)"
    )
    .execute(pool)
    .await?;
    // Preserve a stable correlation identity for pre-migration dispatches.
    // These legacy IDs are deterministic and do not imply a Chat QueryExecution.
    sqlx::query(
        "UPDATE agent_task_dispatches
         SET parent_execution_id='legacy-dispatch:' || id
         WHERE parent_execution_id IS NULL",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE agent_runs
         SET parent_execution_id=(
             SELECT d.parent_execution_id FROM agent_task_dispatches d
             WHERE d.agent_run_id=agent_runs.id AND d.project_id=agent_runs.project_id
             ORDER BY d.created_at_unix DESC,d.id DESC LIMIT 1
         )
         WHERE parent_execution_id IS NULL
           AND EXISTS (
             SELECT 1 FROM agent_task_dispatches d
             WHERE d.agent_run_id=agent_runs.id AND d.project_id=agent_runs.project_id
           )",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE agent_run_repair_attempts
         SET parent_execution_id=(
             SELECT r.parent_execution_id FROM agent_runs r
             WHERE r.id=agent_run_repair_attempts.run_id
               AND r.project_id=agent_run_repair_attempts.project_id
         )
         WHERE parent_execution_id IS NULL
           AND EXISTS (
             SELECT 1 FROM agent_runs r
             WHERE r.id=agent_run_repair_attempts.run_id
               AND r.project_id=agent_run_repair_attempts.project_id
               AND r.parent_execution_id IS NOT NULL
           )",
    )
    .execute(pool)
    .await?;

    let runtime_probe_columns = sqlx::query("PRAGMA table_info(agent_runtime_probe_health)")
        .fetch_all(pool)
        .await?;
    if !runtime_probe_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "probe_lease_until_unix")
    {
        sqlx::query(
            "ALTER TABLE agent_runtime_probe_health ADD COLUMN probe_lease_until_unix INTEGER",
        )
        .execute(pool)
        .await?;
    }

    let command_columns = sqlx::query("PRAGMA table_info(asset_agent_commands)")
        .fetch_all(pool)
        .await?;
    if !command_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "claimed_at_unix")
    {
        sqlx::query("ALTER TABLE asset_agent_commands ADD COLUMN claimed_at_unix INTEGER")
            .execute(pool)
            .await?;
        // Give commands already running during an upgrade a fresh recovery
        // window. Their original creation time is not a lease timestamp.
        sqlx::query(
            "UPDATE asset_agent_commands SET claimed_at_unix=CAST(strftime('%s','now') AS INTEGER)
             WHERE status='running' AND claimed_at_unix IS NULL",
        )
        .execute(pool)
        .await?;
    }
    let has_claim_epoch = command_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "claim_epoch");
    if !has_claim_epoch {
        sqlx::query("ALTER TABLE asset_agent_commands ADD COLUMN claim_epoch INTEGER NOT NULL DEFAULT 0 CHECK(claim_epoch >= 0)")
            .execute(pool).await?;
    }
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_asset_agent_commands_claim_lease
         ON asset_agent_commands(agent_id,status,claimed_at_unix)",
    )
    .execute(pool)
    .await?;

    for (table, columns) in [
        (
            "agent_repair_strategy_attempts",
            &[
                ("verification_evidence_json", "TEXT NOT NULL DEFAULT '[]'"),
                ("verification_evidence_sha256", "TEXT NOT NULL DEFAULT ''"),
            ][..],
        ),
        (
            "agent_repair_strategy_memory",
            &[
                ("last_verified_run_id", "TEXT"),
                (
                    "last_verification_evidence_sha256",
                    "TEXT NOT NULL DEFAULT ''",
                ),
            ][..],
        ),
        // Historical cognitive experiences remain unverified. Provenance is
        // populated only by trusted internal promotion workflows.
        (
            "cognitive_experiences",
            &[
                ("source_run_id", "TEXT"),
                ("verification_run_id", "TEXT"),
                ("artifact_path", "TEXT"),
                ("artifact_sha256", "TEXT NOT NULL DEFAULT ''"),
                ("verifier_identity", "TEXT NOT NULL DEFAULT ''"),
                ("verified_at_unix", "INTEGER"),
                ("verification_status", "TEXT NOT NULL DEFAULT 'unverified'"),
            ][..],
        ),
    ] {
        let existing = sqlx::query(&format!("PRAGMA table_info({table})"))
            .fetch_all(pool)
            .await?;
        for (column, definition) in columns {
            if !existing
                .iter()
                .any(|row| row.get::<String, _>("name") == *column)
            {
                let statement = format!("ALTER TABLE {table} ADD COLUMN {column} {definition}");
                sqlx::query(&statement).execute(pool).await?;
            }
        }
    }

    let asset_job_columns = sqlx::query("PRAGMA table_info(asset_jobs)")
        .fetch_all(pool)
        .await?;
    for (column, definition) in [
        (
            "priority",
            "INTEGER NOT NULL DEFAULT 50 CHECK(priority BETWEEN 0 AND 100)",
        ),
        ("parent_job_id", "TEXT"),
        (
            "revision_number",
            "INTEGER NOT NULL DEFAULT 0 CHECK(revision_number >= 0)",
        ),
    ] {
        if !asset_job_columns
            .iter()
            .any(|row| row.get::<String, _>("name") == column)
        {
            let statement = format!("ALTER TABLE asset_jobs ADD COLUMN {column} {definition}");
            sqlx::query(&statement).execute(pool).await?;
        }
    }
    // Create this index only after additive migrations have ensured that legacy
    // asset_jobs tables contain parent_job_id and revision_number.
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_asset_jobs_parent_revision
         ON asset_jobs(asset_project_id,parent_job_id,revision_number DESC)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_asset_jobs_queue_priority
         ON asset_jobs(status,priority DESC,created_at_unix ASC)",
    )
    .execute(pool)
    .await?;

    let dispatch_columns = sqlx::query("PRAGMA table_info(agent_task_dispatches)")
        .fetch_all(pool)
        .await?;
    let has_retry_after = dispatch_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "retry_after_unix");
    if !has_retry_after {
        sqlx::query("ALTER TABLE agent_task_dispatches ADD COLUMN retry_after_unix INTEGER NOT NULL DEFAULT 0")
            .execute(pool).await?;
    }
    let has_lease_epoch = dispatch_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "lease_epoch");
    if !has_lease_epoch {
        sqlx::query("ALTER TABLE agent_task_dispatches ADD COLUMN lease_epoch INTEGER NOT NULL DEFAULT 1 CHECK(lease_epoch >= 1)")
            .execute(pool).await?;
    }

    // Retry eligibility is part of the index predicate. Rebuild this index so
    // databases upgraded from the previous three-attempt policy also include
    // all dispatches covered by the six-retry exponential backoff budget.
    sqlx::query("DROP INDEX IF EXISTS idx_agent_task_dispatches_retry_due")
        .execute(pool)
        .await?;
    // These partial indexes keep the scheduler's periodic recovery scans bounded
    // as completed dispatch history grows. They are created after legacy-column
    // migrations so older databases can be upgraded safely.
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_agent_task_dispatches_retry_due
         ON agent_task_dispatches(retry_after_unix,updated_at_unix)
         WHERE status='failed' AND agent_run_id IS NOT NULL AND attempt<7",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_agent_task_dispatches_active_lease
         ON agent_task_dispatches(project_id,lease_expires_at_unix)
         WHERE status IN ('claimed','running')",
    )
    .execute(pool)
    .await?;

    let patch_batch_columns = sqlx::query("PRAGMA table_info(project_patch_batches)")
        .fetch_all(pool)
        .await?;
    let has_action_key = patch_batch_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "agent_action_key");
    let has_action_hash = patch_batch_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "agent_action_hash");
    let has_impact_analysis = patch_batch_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "impact_analysis_json");
    if !has_action_key {
        sqlx::query("ALTER TABLE project_patch_batches ADD COLUMN agent_action_key TEXT")
            .execute(pool)
            .await?;
    }
    if !has_action_hash {
        sqlx::query("ALTER TABLE project_patch_batches ADD COLUMN agent_action_hash TEXT")
            .execute(pool)
            .await?;
    }
    if !has_impact_analysis {
        sqlx::query("ALTER TABLE project_patch_batches ADD COLUMN impact_analysis_json TEXT NOT NULL DEFAULT '{}'")
            .execute(pool).await?;
    }
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_project_patch_batches_agent_action_key
         ON project_patch_batches(project_id,agent_action_key) WHERE agent_action_key IS NOT NULL",
    )
    .execute(pool)
    .await?;

    let agent_run_columns = sqlx::query("PRAGMA table_info(agent_runs)")
        .fetch_all(pool)
        .await?;
    for (column, definition) in [
        ("request_payload_json", "TEXT NOT NULL DEFAULT '{}'"),
        ("initial_answer", "TEXT NOT NULL DEFAULT ''"),
        ("tool_feedback_text", "TEXT NOT NULL DEFAULT ''"),
        ("final_answer", "TEXT NOT NULL DEFAULT ''"),
        (
            "repair_attempted",
            "INTEGER NOT NULL DEFAULT 0 CHECK(repair_attempted IN (0,1))",
        ),
        ("cancel_requested_at_unix", "INTEGER"),
    ] {
        let exists = agent_run_columns
            .iter()
            .any(|row| row.get::<String, _>("name") == column);
        if !exists {
            let statement = format!("ALTER TABLE agent_runs ADD COLUMN {column} {definition}");
            sqlx::query(&statement).execute(pool).await?;
        }
    }

    // Preserve historical one-shot repair markers after the compatibility
    // migration has guaranteed that the column exists.
    sqlx::query(
        "INSERT OR IGNORE INTO agent_run_repair_attempts
         (id,project_id,run_id,attempt_number,error_fingerprint,error_summary,created_at_unix)
         SELECT 'legacy-repair-' || id,project_id,id,1,'legacy-single-use',
                'Migrated from the historical single-use repair marker',updated_at_unix
         FROM agent_runs WHERE repair_attempted=1",
    )
    .execute(pool)
    .await?;

    // Backfill historical verification links once before the API starts
    // enforcing one-check-per-run. The migration marker and data writes share
    // a transaction so startup retries cannot observe a partially applied backfill.
    const VERIFICATION_LINK_MIGRATION: i64 = 2026112101;
    let mut migration_tx = pool.begin().await?;
    let migration_claim = sqlx::query("INSERT OR IGNORE INTO schema_migrations(version) VALUES(?)")
        .bind(VERIFICATION_LINK_MIGRATION)
        .execute(&mut *migration_tx)
        .await?;
    if migration_claim.rows_affected() == 1 {
        let historical_runs = sqlx::query(
            "SELECT id,project_id,result_json,updated_at_unix
             FROM agent_runs ORDER BY started_at_unix,id",
        )
        .fetch_all(&mut *migration_tx)
        .await?;
        for row in historical_runs {
            let run_id: String = row.get("id");
            let project_id: String = row.get("project_id");
            let result_json: String = row.get("result_json");
            let attached_at: i64 = row.get("updated_at_unix");
            let Ok(serde_json::Value::Array(items)) =
                serde_json::from_str::<serde_json::Value>(&result_json)
            else {
                continue;
            };
            for item in items {
                if item.get("type").and_then(serde_json::Value::as_str)
                    != Some("controlled_verification")
                {
                    continue;
                }
                let Some(check_id) = item.get("check_id").and_then(serde_json::Value::as_str)
                else {
                    continue;
                };
                if check_id.trim().is_empty() || check_id.len() > 128 {
                    continue;
                }
                sqlx::query(
                    "INSERT OR IGNORE INTO agent_run_verification_checks
                     (check_id,project_id,run_id,attached_at_unix) VALUES(?,?,?,?)",
                )
                .bind(check_id)
                .bind(&project_id)
                .bind(&run_id)
                .bind(attached_at)
                .execute(&mut *migration_tx)
                .await?;
            }
        }
    }
    migration_tx.commit().await?;

    // Upgrade the system capability audit log to a verifiable append-only chain.
    // Existing rows are chained in SQLite rowid order once; no grant or audit data is discarded.
    let system_audit_columns = sqlx::query("PRAGMA table_info(system_permission_audit)")
        .fetch_all(pool)
        .await?;
    let has_previous_hash = system_audit_columns.iter().any(|row| {
        row.try_get::<String, _>("name")
            .is_ok_and(|name| name == "previous_hash")
    });
    let has_event_hash = system_audit_columns.iter().any(|row| {
        row.try_get::<String, _>("name")
            .is_ok_and(|name| name == "event_hash")
    });
    let needs_chain_migration = !has_previous_hash || !has_event_hash;
    if !has_previous_hash {
        sqlx::query("ALTER TABLE system_permission_audit ADD COLUMN previous_hash TEXT")
            .execute(pool)
            .await?;
    }
    if !has_event_hash {
        sqlx::query("ALTER TABLE system_permission_audit ADD COLUMN event_hash TEXT")
            .execute(pool)
            .await?;
    }
    if needs_chain_migration {
        let mut tx = pool.begin().await?;
        let rows = sqlx::query(
            "SELECT id,grant_id,event_type,actor,details_json,created_at_unix
             FROM system_permission_audit ORDER BY rowid ASC",
        )
        .fetch_all(&mut *tx)
        .await?;
        let mut previous_hash: Option<String> = None;
        for row in rows {
            let id: String = row.try_get("id")?;
            let grant_id: String = row.try_get("grant_id")?;
            let event_type: String = row.try_get("event_type")?;
            let actor: String = row.try_get("actor")?;
            let details_json: String = row.try_get("details_json")?;
            let created_at_unix: i64 = row.try_get("created_at_unix")?;
            let canonical = serde_json::json!([
                1,
                id,
                grant_id,
                event_type,
                actor,
                previous_hash.as_deref().unwrap_or(""),
                created_at_unix,
                details_json
            ])
            .to_string();
            let event_hash = hex::encode(sha2::Sha256::digest(canonical.as_bytes()));
            sqlx::query(
                "UPDATE system_permission_audit SET previous_hash=?,event_hash=? WHERE id=?",
            )
            .bind(&previous_hash)
            .bind(&event_hash)
            .bind(&id)
            .execute(&mut *tx)
            .await?;
            previous_hash = Some(event_hash);
        }
        tx.commit().await?;
    }
    sqlx::raw_sql(
        "CREATE TRIGGER IF NOT EXISTS trg_system_permission_audit_no_update
         BEFORE UPDATE ON system_permission_audit
         BEGIN SELECT RAISE(ABORT, 'system_permission_audit is append-only'); END;
         CREATE TRIGGER IF NOT EXISTS trg_system_permission_audit_no_delete
         BEFORE DELETE ON system_permission_audit
         BEGIN SELECT RAISE(ABORT, 'system_permission_audit is append-only'); END;",
    )
    .execute(pool)
    .await?;

    // Additive migration for scheduled Knowledge refresh retry state. Existing
    // schedules retain their timestamps/errors and begin with zero failures.
    let refresh_columns = sqlx::query("PRAGMA table_info(knowledge_refresh_schedules)")
        .fetch_all(pool)
        .await?;
    let has_failure_count = refresh_columns.iter().any(|row| {
        row.try_get::<String, _>("name")
            .is_ok_and(|name| name == "failure_count")
    });
    if !has_failure_count {
        sqlx::query(
            "ALTER TABLE knowledge_refresh_schedules
             ADD COLUMN failure_count INTEGER NOT NULL DEFAULT 0 CHECK(failure_count >= 0)",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

// Legacy crai.db is read-only during migration. INSERT OR IGNORE makes startup
// retries safe; the legacy database is never modified or removed.
async fn import_legacy_user(pool: &SqlitePool, legacy: &Path) -> Result<(), sqlx::Error> {
    if !legacy.is_file() {
        return Ok(());
    }
    let mut conn = pool.acquire().await?;
    sqlx::query("ATTACH DATABASE ? AS legacy")
        .bind(legacy.to_string_lossy().to_string())
        .execute(&mut *conn)
        .await?;
    let result = async {
        sqlx::query("INSERT OR IGNORE INTO conversations(id, project_id, title, is_archived, created_at, updated_at) SELECT id, project_id, title, is_archived, created_at, updated_at FROM legacy.conversations")
            .execute(&mut *conn).await?;
        sqlx::query("INSERT OR IGNORE INTO messages(id, conversation_id, role, content, created_at) SELECT id, conversation_id, role, content, created_at FROM legacy.messages")
            .execute(&mut *conn).await?;
        sqlx::query("INSERT OR IGNORE INTO attachments(id, message_id, filename, file_path, mime_type, created_at) SELECT id, message_id, filename, file_path, mime_type, created_at FROM legacy.attachments")
            .execute(&mut *conn).await?;
        Ok::<(), sqlx::Error>(())
    }.await;
    let detach = sqlx::query("DETACH DATABASE legacy")
        .execute(&mut *conn)
        .await;
    result?;
    detach?;
    Ok(())
}

async fn legacy_has_column(
    conn: &mut sqlx::pool::PoolConnection<sqlx::Sqlite>,
    table: &str,
    column: &str,
) -> Result<bool, sqlx::Error> {
    let pragma = format!("PRAGMA legacy.table_info({table})");
    let rows = sqlx::query(&pragma).fetch_all(&mut **conn).await?;
    Ok(rows
        .iter()
        .any(|row| row.get::<String, _>("name").eq_ignore_ascii_case(column)))
}

async fn migrate_agent_execution_data(
    agent_pool: &SqlitePool,
    source_database: &Path,
) -> Result<(u64, u64), sqlx::Error> {
    if !source_database.is_file() {
        return Ok((0, 0));
    }
    let mut conn = agent_pool.acquire().await?;
    sqlx::query("ATTACH DATABASE ? AS prior_user")
        .bind(source_database.to_string_lossy().to_string())
        .execute(&mut *conn)
        .await?;
    let result = async {
        let has_runs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM prior_user.sqlite_master WHERE type='table' AND name='agent_runs'"
        ).fetch_one(&mut *conn).await?;
        if has_runs == 0 { return Ok::<(u64,u64),sqlx::Error>((0,0)); }

        let runs = sqlx::query(
            "INSERT OR IGNORE INTO agent_runs
             (id,project_id,conversation_id,status,request_text,actions_json,result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix)
             SELECT id,project_id,conversation_id,status,request_text,actions_json,result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix
             FROM prior_user.agent_runs WHERE project_id IN (SELECT id FROM projects)"
        ).execute(&mut *conn).await?.rows_affected();

        let has_experiences: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM prior_user.sqlite_master WHERE type='table' AND name='agent_experiences'"
        ).fetch_one(&mut *conn).await?;
        let experiences = if has_experiences > 0 {
            sqlx::query(
                "INSERT OR IGNORE INTO agent_experiences
                 (id,project_id,run_id,action_type,outcome,summary,confidence,created_at_unix)
                 SELECT id,project_id,run_id,action_type,outcome,summary,confidence,created_at_unix
                 FROM prior_user.agent_experiences
                 WHERE project_id IN (SELECT id FROM projects) AND run_id IN (SELECT id FROM agent_runs)"
            ).execute(&mut *conn).await?.rows_affected()
        } else { 0 };
        Ok((runs,experiences))
    }.await;
    let detach = sqlx::query("DETACH DATABASE prior_user")
        .execute(&mut *conn)
        .await;
    let migrated = result?;
    detach?;
    Ok(migrated)
}

async fn import_legacy_agent(pool: &SqlitePool, legacy: &Path) -> Result<(), sqlx::Error> {
    if !legacy.is_file() {
        return Ok(());
    }
    let mut conn = pool.acquire().await?;
    sqlx::query("ATTACH DATABASE ? AS legacy")
        .bind(legacy.to_string_lossy().to_string())
        .execute(&mut *conn)
        .await?;

    let result = async {
        let has_root_path = legacy_has_column(&mut conn, "projects", "root_path").await?;
        let project_root = if has_root_path { "root_path" } else { "NULL" };
        let projects_sql = format!(
            "INSERT OR IGNORE INTO projects (id, name, description, root_path, created_at, updated_at)
             SELECT id, name, description, {project_root}, created_at, updated_at FROM legacy.projects"
        );
        sqlx::query(&projects_sql).execute(&mut *conn).await?;

        let has_agent_runs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM legacy.sqlite_master WHERE type='table' AND name='agent_runs'"
        ).fetch_one(&mut *conn).await?;
        if has_agent_runs > 0 {
            sqlx::query(
                "INSERT OR IGNORE INTO agent_runs
                 (id,project_id,conversation_id,status,request_text,actions_json,result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix)
                 SELECT id,project_id,conversation_id,status,request_text,actions_json,result_json,error_text,started_at_unix,updated_at_unix,finished_at_unix
                 FROM legacy.agent_runs WHERE project_id IN (SELECT id FROM projects)"
            ).execute(&mut *conn).await?;
            let has_experiences: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM legacy.sqlite_master WHERE type='table' AND name='agent_experiences'"
            ).fetch_one(&mut *conn).await?;
            if has_experiences > 0 {
                sqlx::query(
                    "INSERT OR IGNORE INTO agent_experiences
                     (id,project_id,run_id,action_type,outcome,summary,confidence,created_at_unix)
                     SELECT id,project_id,run_id,action_type,outcome,summary,confidence,created_at_unix
                     FROM legacy.agent_experiences
                     WHERE project_id IN (SELECT id FROM projects) AND run_id IN (SELECT id FROM agent_runs)"
                ).execute(&mut *conn).await?;
            }
        }

        for statement in [
            "INSERT OR IGNORE INTO workspace_scan_runs (id, project_id, root_path, scanned_at_unix, total_files, total_bytes, hashed_files, skipped_hash_files, scan_errors, truncated) SELECT id, project_id, root_path, scanned_at_unix, total_files, total_bytes, hashed_files, skipped_hash_files, scan_errors, truncated FROM legacy.workspace_scan_runs",
            "INSERT OR IGNORE INTO workspace_files (scan_id, path, extension, size_bytes, modified_unix, sha256, hash_skipped) SELECT scan_id, path, extension, size_bytes, modified_unix, sha256, hash_skipped FROM legacy.workspace_files",
            "INSERT OR IGNORE INTO snapshot_blobs (sha256, size_bytes, created_at) SELECT sha256, size_bytes, created_at FROM legacy.snapshot_blobs",
        ] {
            sqlx::query(statement).execute(&mut *conn).await?;
        }

        let has_manifest_json = legacy_has_column(&mut conn, "snapshots", "manifest_json").await?;
        let manifest = if has_manifest_json { "manifest_json" } else { "NULL" };
        let snapshots_sql = format!(
            "INSERT OR IGNORE INTO snapshots
             (id, project_id, name, description, root_path, created_at_unix, file_count, total_bytes, manifest_sha256, manifest_json, status)
             SELECT id, project_id, name, description, root_path, created_at_unix, file_count, total_bytes, manifest_sha256, {manifest}, status
             FROM legacy.snapshots"
        );
        sqlx::query(&snapshots_sql).execute(&mut *conn).await?;

        sqlx::query(
            "INSERT OR IGNORE INTO snapshot_files
             (snapshot_id, path, size_bytes, modified_unix, blob_sha256)
             SELECT snapshot_id, path, size_bytes, modified_unix, blob_sha256 FROM legacy.snapshot_files"
        )
        .execute(&mut *conn)
        .await?;
        Ok::<(), sqlx::Error>(())
    }
    .await;

    let detach = sqlx::query("DETACH DATABASE legacy")
        .execute(&mut *conn)
        .await;
    result?;
    detach?;
    Ok(())
}

/// Compute a live SQLite source-table checksum using the same row-boundary
/// framing as the PostgreSQL target checksum. SQLite JSON is parsed into
/// serde_json's ordered map representation before hashing to normalize keys.
pub async fn sqlite_live_table_content_checksum(
    pool: &SqlitePool,
    target_schema: &str,
    table: &str,
    primary_key_columns: &[String],
) -> Result<(i64, String), String> {
    if !matches!(
        target_schema,
        "user_domain" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) || table.trim().is_empty()
        || table.len() > 256
        || primary_key_columns.is_empty()
        || primary_key_columns.len() > 16
        || primary_key_columns
            .iter()
            .any(|key| key.trim().is_empty() || key.len() > 256)
    {
        return Err("Invalid SQLite live table checksum identity".into());
    }
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?) ORDER BY cid")
            .bind(table)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    if columns.is_empty() {
        return Err(format!("CHECKSUM_SOURCE_TABLE_MISSING: {table}"));
    }
    for key in primary_key_columns {
        if !columns.iter().any(|column| column == key) {
            return Err(format!(
                "CHECKSUM_PRIMARY_KEY_COLUMN_MISSING: {table}.{key}"
            ));
        }
    }
    let actual_primary_key: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk")
            .bind(table)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    if actual_primary_key != primary_key_columns {
        return Err(format!("CHECKSUM_PRIMARY_KEY_ORDER_MISMATCH: {table} requested={primary_key_columns:?} actual={actual_primary_key:?}"));
    }
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new("SELECT json_object(");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            query.push(",");
        }
        query
            .push_bind(column)
            .push(",CASE WHEN typeof(")
            .push(&quote_sql_identifier(column))
            .push(")='blob' THEN char(92)||'x'||hex(")
            .push(&quote_sql_identifier(column))
            .push(") ELSE ")
            .push(&quote_sql_identifier(column))
            .push(" END");
    }
    query
        .push(") FROM ")
        .push(&quote_sql_identifier(table))
        .push(" ORDER BY ");
    for (index, key) in primary_key_columns.iter().enumerate() {
        if index > 0 {
            query.push(",");
        }
        query.push(&quote_sql_identifier(key));
    }
    let rows: Vec<String> = query
        .build_query_scalar()
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"CRAI-POSTGRES-LIVE-TABLE-CHECKSUM-V1");
    hasher.update(target_schema.as_bytes());
    hasher.update([0]);
    hasher.update(table.as_bytes());
    hasher.update([0]);
    for key in primary_key_columns {
        hasher.update(key.as_bytes());
        hasher.update([0]);
    }
    for row in &rows {
        let value: serde_json::Value =
            serde_json::from_str(row).map_err(|e| format!("CHECKSUM_JSON_PARSE_FAILED: {e}"))?;
        let canonical = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        hasher.update((canonical.len() as u64).to_be_bytes());
        hasher.update(canonical);
    }
    Ok((rows.len() as i64, hex::encode(hasher.finalize())))
}

/// Compute a SQLite source checksum using the PostgreSQL target identity.
/// This allows reviewed imports to rename a source table without weakening the
/// checksum domain separator or pretending the source table has the target name.
pub async fn sqlite_live_mapped_table_content_checksum(
    pool: &SqlitePool,
    target_schema: &str,
    source_table: &str,
    target_table: &str,
    primary_key_columns: &[String],
) -> Result<(i64, String), String> {
    if !matches!(
        target_schema,
        "user_domain" | "agent" | "runtime" | "evidence" | "knowledge" | "telemetry"
    ) || source_table.trim().is_empty()
        || source_table.len() > 256
        || target_table.trim().is_empty()
        || target_table.len() > 256
        || primary_key_columns.is_empty()
        || primary_key_columns.len() > 16
        || primary_key_columns
            .iter()
            .any(|key| key.trim().is_empty() || key.len() > 256)
    {
        return Err("Invalid SQLite mapped live table checksum identity".into());
    }
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?) ORDER BY cid")
            .bind(source_table)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    if columns.is_empty() {
        return Err(format!("CHECKSUM_SOURCE_TABLE_MISSING: {source_table}"));
    }
    for key in primary_key_columns {
        if !columns.iter().any(|column| column == key) {
            return Err(format!(
                "CHECKSUM_PRIMARY_KEY_COLUMN_MISSING: {source_table}.{key}"
            ));
        }
    }
    let actual_primary_key: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?) WHERE pk>0 ORDER BY pk")
            .bind(source_table)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    if actual_primary_key != primary_key_columns {
        return Err(format!("CHECKSUM_PRIMARY_KEY_ORDER_MISMATCH: {source_table} requested={primary_key_columns:?} actual={actual_primary_key:?}"));
    }
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new("SELECT json_object(");
    for (index, column) in columns.iter().enumerate() {
        if index > 0 {
            query.push(",");
        }
        query
            .push_bind(column)
            .push(",CASE WHEN typeof(")
            .push(&quote_sql_identifier(column))
            .push(")='blob' THEN char(92)||'x'||hex(")
            .push(&quote_sql_identifier(column))
            .push(") ELSE ")
            .push(&quote_sql_identifier(column))
            .push(" END");
    }
    query
        .push(") FROM ")
        .push(&quote_sql_identifier(source_table))
        .push(" ORDER BY ");
    for (index, key) in primary_key_columns.iter().enumerate() {
        if index > 0 {
            query.push(",");
        }
        query.push(&quote_sql_identifier(key));
    }
    let rows: Vec<String> = query
        .build_query_scalar()
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"CRAI-POSTGRES-LIVE-TABLE-CHECKSUM-V1");
    hasher.update(target_schema.as_bytes());
    hasher.update([0]);
    hasher.update(target_table.as_bytes());
    hasher.update([0]);
    for key in primary_key_columns {
        hasher.update(key.as_bytes());
        hasher.update([0]);
    }
    for row in &rows {
        let value: serde_json::Value =
            serde_json::from_str(row).map_err(|e| format!("CHECKSUM_JSON_PARSE_FAILED: {e}"))?;
        let canonical = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        hasher.update((canonical.len() as u64).to_be_bytes());
        hasher.update(canonical);
    }
    Ok((rows.len() as i64, hex::encode(hasher.finalize())))
}

pub struct DatabasePools {
    pub user: SqlitePool,
    pub agent: SqlitePool,
}

pub async fn initialize_split(
    user_path: &str,
    agent_path: &str,
    legacy_path: Option<&str>,
) -> Result<DatabasePools, sqlx::Error> {
    let user_file = PathBuf::from(user_path);
    let agent_file = PathBuf::from(agent_path);
    // User traffic is interactive; Agent DB also serves background workers.
    // Keep both pools bounded and independently tunable. SQLite still serializes
    // writers per database file, while WAL permits concurrent readers.
    let user_limit = configured_pool_limit(
        std::env::var("CRAI_USER_DB_MAX_CONNECTIONS")
            .ok()
            .as_deref(),
        4,
    );
    let agent_limit = configured_pool_limit(
        std::env::var("CRAI_AGENT_DB_MAX_CONNECTIONS")
            .ok()
            .as_deref(),
        12,
    );
    let user = open_pool(&user_file, user_limit).await?;
    let agent = open_pool(&agent_file, agent_limit).await?;
    eprintln!(
        "SQLite pools initialized: user max_connections={user_limit}, agent max_connections={agent_limit}"
    );

    let user_canonical = std::fs::canonicalize(&user_file).map_err(sqlx::Error::Io)?;
    let agent_canonical = std::fs::canonicalize(&agent_file).map_err(sqlx::Error::Io)?;
    if user_canonical == agent_canonical {
        user.close().await;
        agent.close().await;
        return Err(sqlx::Error::Configuration(Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "User and Agent databases must use different files",
        ))));
    }

    initialize_user_schema(&user).await?;
    initialize_agent_schema(&agent).await?;

    // A process restart must not leave a Repair Run looking live. Mark it interrupted
    // and retain its evidence so an operator can inspect/resume it without replaying
    // side effects automatically.
    let recovery_now = sqlx::query_scalar::<_, i64>("SELECT CAST(strftime('%s','now') AS INTEGER)")
        .fetch_one(&agent)
        .await?;
    sqlx::query(
        "UPDATE agent_repair_runs
         SET status='interrupted',interrupted_at_unix=?,updated_at_unix=?,
             recovery_count=recovery_count+1,
             last_error=CASE WHEN last_error='' THEN 'Backend restarted while repair was active' ELSE last_error END
         WHERE status='active'",
    )
    .bind(recovery_now)
    .bind(recovery_now)
    .execute(&agent)
    .await?;

    if let Some(legacy) = legacy_path {
        let legacy_file = PathBuf::from(legacy);
        if legacy_file.is_file() {
            let legacy_canonical = std::fs::canonicalize(&legacy_file).map_err(sqlx::Error::Io)?;
            if legacy_canonical == user_canonical || legacy_canonical == agent_canonical {
                user.close().await;
                agent.close().await;
                return Err(sqlx::Error::Configuration(Box::new(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Legacy database must remain separate from User and Agent databases",
                ))));
            }
            import_legacy_user(&user, &legacy_file).await?;
            import_legacy_agent(&agent, &legacy_file).await?;
        }
    }

    // Projects live in the Agent DB; project conversation archive entries live in the User DB.
    // Read and write through their respective pools because the databases are intentionally separate.
    let projects = sqlx::query("SELECT id, name FROM projects")
        .fetch_all(&agent)
        .await?;
    for project in projects {
        let project_id: String = project.try_get("id")?;
        let project_name: String = project.try_get("name")?;
        sqlx::query(
            "INSERT OR IGNORE INTO conversations (id, project_id, title, is_archived)
             VALUES (?, ?, ?, 1)",
        )
        .bind(format!("project-{project_id}"))
        .bind(&project_id)
        .bind(format!("{project_name} 프로젝트"))
        .execute(&user)
        .await?;
    }

    let (migrated_runs, migrated_experiences) =
        migrate_agent_execution_data(&agent, &user_file).await?;
    if migrated_runs > 0 || migrated_experiences > 0 {
        println!("Migrated Agent execution history: {migrated_runs} runs, {migrated_experiences} experiences");
    }

    Ok(DatabasePools { user, agent })
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)] // Test helper mirrors the query-execution persistence schema.
pub async fn create_query_execution(
    pool: SqlitePool,
    id: String,
    parent_execution_id: String,
    query_text: String,
    planner_version: String,
    decomposed: bool,
    planned_queries: Vec<String>,
    project_id: Option<String>,
    backend_instance_id: String,
    owner_instance_id: String,
) -> Result<i64, sqlx::Error> {
    let normalized_query = query_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut connection = pool.acquire().await?;
    let result = sqlx::query(
            r#"INSERT INTO query_executions
               (id, parent_execution_id, schema_version, query_text, normalized_query, planner_version, normalizer_version,
                decomposed, planned_queries_json, project_id, status, backend_instance_id,
                owner_instance_id, owner_fencing_token, lease_expires_at, retrieval_started_at)
               VALUES (?, ?, 'cr-query-execution/1.0.0', ?, ?, ?, 'whitespace-v1', ?, ?, ?, 'planned', ?, ?,
                 (SELECT COALESCE(MAX(owner_fencing_token), 0) + 1 FROM query_executions),
                 datetime('now', '+300 seconds'), CURRENT_TIMESTAMP)"#,
        )
        .bind(id.clone())
        .bind(parent_execution_id.clone())
        .bind(query_text.clone())
        .bind(normalized_query.clone())
        .bind(planner_version.clone())
        .bind(decomposed)
        .bind(serde_json::to_string(&planned_queries).unwrap_or_else(|_| "[]".to_string()))
        .bind(project_id.clone())
        .bind(backend_instance_id.clone())
        .bind(owner_instance_id.clone())
        .execute(&mut *connection)
        .await?;
    let _ = result;
    let token: i64 =
        sqlx::query_scalar("SELECT owner_fencing_token FROM query_executions WHERE id = ?")
            .bind(id.clone())
            .fetch_one(&mut *connection)
            .await?;
    Ok(token)
}

/// Create a QueryExecution through the User DB single-writer. The
/// fencing token is returned by SQLite inside the same writer transaction.
pub struct CreateQueryExecutionInput {
    pub id: String,
    pub parent_execution_id: String,
    pub query_text: String,
    pub planner_version: String,
    pub decomposed: bool,
    pub planned_queries: Vec<String>,
    pub project_id: Option<String>,
    pub backend_instance_id: String,
    pub owner_instance_id: String,
}

pub async fn create_query_execution_queued(
    writer: crate::sqlite_writer::SqliteWriteQueue,
    input: CreateQueryExecutionInput,
) -> Result<i64, String> {
    let CreateQueryExecutionInput {
        id,
        parent_execution_id,
        query_text,
        planner_version,
        decomposed,
        planned_queries,
        project_id,
        backend_instance_id,
        owner_instance_id,
    } = input;
    use crate::sqlite_writer::{SqliteValue as V, WriteStatement as S};
    let normalized_query = query_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let statement = S::new(
        r#"INSERT INTO query_executions
           (id, parent_execution_id, schema_version, query_text, normalized_query, planner_version, normalizer_version,
            decomposed, planned_queries_json, project_id, status, backend_instance_id,
            owner_instance_id, owner_fencing_token, lease_expires_at, retrieval_started_at)
           VALUES (?, ?, 'cr-query-execution/1.0.0', ?, ?, ?, 'whitespace-v1', ?, ?, ?, 'planned', ?, ?,
             (SELECT COALESCE(MAX(owner_fencing_token), 0) + 1 FROM query_executions),
             datetime('now', '+300 seconds'), CURRENT_TIMESTAMP)
           RETURNING owner_fencing_token"#,
        vec![
            V::Text(id),
            V::Text(parent_execution_id),
            V::Text(query_text),
            V::Text(normalized_query),
            V::Text(planner_version),
            V::Integer(decomposed as i64),
            V::Text(serde_json::to_string(&planned_queries).unwrap_or_else(|_| "[]".to_string())),
            project_id.map(V::Text).unwrap_or(V::Null),
            V::Text(backend_instance_id),
            V::Text(owner_instance_id),
        ],
    )
    .returning_integer()
    .expect_rows_affected(1);
    let result = writer
        .execute("query-execution-create", vec![statement])
        .await?;
    result
        .returned_integer
        .ok_or_else(|| "QueryExecution writer did not return its fencing token".to_string())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)] // Test helper mirrors the retrieval-run persistence schema.
pub async fn persist_retrieval_run(
    pool: SqlitePool,
    id: String,
    parent_execution_id: String,
    query_execution_id: String,
    generation_id: Option<String>,
    strategy: String,
    top_k: usize,
    metadata: Value,
    backend_instance_id: String,
    owner_instance_id: String,
    fencing_token: i64,
) -> Result<(), sqlx::Error> {
    let mut connection = pool.acquire().await?;
    let mut tx = (*connection).begin().await?;
    sqlx::query(
            r#"INSERT INTO retrieval_runs
               (id, parent_execution_id, query_execution_id, schema_version, generation_id, strategy,
                top_k, status, metadata_json)
               VALUES (?, ?, ?, 'cr-retrieval-run/1.0.0', ?, ?, ?, 'completed', ?)"#,
        )
        .bind(id.clone())
        .bind(parent_execution_id.clone())
        .bind(query_execution_id.clone())
        .bind(generation_id.clone())
        .bind(strategy.clone())
        .bind(top_k as i64)
        .bind(metadata.to_string())
        .execute(&mut *tx)
        .await?;

    if let Some(hits) = metadata.get("channel_hits").and_then(Value::as_array) {
        for hit in hits {
            sqlx::query(
                r#"INSERT OR IGNORE INTO retrieval_channel_hits
                       (retrieval_run_id, query_index, channel, chunk_id, rank, score, distance)
                       VALUES (?, ?, ?, ?, ?, ?, ?)"#,
            )
            .bind(id.clone())
            .bind(hit.get("query_index").and_then(Value::as_u64).unwrap_or(0) as i64)
            .bind(
                hit.get("channel")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned(),
            )
            .bind(
                hit.get("chunk_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
            )
            .bind(hit.get("rank").and_then(Value::as_u64).unwrap_or(0) as i64)
            .bind(hit.get("score").and_then(Value::as_f64))
            .bind(hit.get("distance").and_then(Value::as_f64))
            .execute(&mut *tx)
            .await?;
        }
    }
    if let Some(reasons) = metadata.get("fallback_reasons").and_then(Value::as_array) {
        for reason in reasons.iter().filter_map(Value::as_str).map(str::to_owned) {
            sqlx::query("INSERT INTO retrieval_fallbacks (retrieval_run_id, reason) VALUES (?, ?)")
                .bind(id.clone())
                .bind(reason)
                .execute(&mut *tx)
                .await?;
        }
    }
    let transitioned = sqlx::query(
            "UPDATE query_executions SET status='retrieved', retrieval_completed_at=CURRENT_TIMESTAMP, generation_started_at=CURRENT_TIMESTAMP, lease_expires_at=datetime('now', '+300 seconds') WHERE id=? AND parent_execution_id=? AND status='planned' AND backend_instance_id=? AND owner_instance_id=? AND owner_fencing_token=? AND lease_expires_at > CURRENT_TIMESTAMP",
        )
        .bind(query_execution_id.clone())
        .bind(parent_execution_id.clone())
        .bind(backend_instance_id.clone())
        .bind(owner_instance_id.clone())
        .bind(fencing_token)
        .execute(&mut *tx)
        .await?;
    if transitioned.rows_affected() != 1 {
        return Err(sqlx::Error::RowNotFound);
    }
    tx.commit().await?;
    Ok(())
}

/// Persist a retrieval run, its channel/fallback diagnostics, and the
/// QueryExecution state transition as one bounded User DB writer request.
pub struct PersistRetrievalRunInput {
    pub id: String,
    pub parent_execution_id: String,
    pub query_execution_id: String,
    pub generation_id: Option<String>,
    pub strategy: String,
    pub top_k: usize,
    pub metadata: Value,
    pub backend_instance_id: String,
    pub owner_instance_id: String,
    pub fencing_token: i64,
}

pub async fn persist_retrieval_run_queued(
    writer: crate::sqlite_writer::SqliteWriteQueue,
    input: PersistRetrievalRunInput,
) -> Result<(), String> {
    let PersistRetrievalRunInput {
        id,
        parent_execution_id,
        query_execution_id,
        generation_id,
        strategy,
        top_k,
        metadata,
        backend_instance_id,
        owner_instance_id,
        fencing_token,
    } = input;
    use crate::sqlite_writer::{SqliteValue as V, WriteStatement as S};
    let channel_hits = metadata
        .get("channel_hits")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let fallback_reasons = metadata
        .get("fallback_reasons")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let statements = vec![
        S::new(
            r#"INSERT INTO retrieval_runs
               (id, parent_execution_id, query_execution_id, schema_version, generation_id, strategy, top_k, status, metadata_json)
               VALUES (?, ?, ?, 'cr-retrieval-run/1.0.0', ?, ?, ?, 'completed', ?)"#,
            vec![
                V::Text(id.clone()),
                V::Text(parent_execution_id.clone()),
                V::Text(query_execution_id.clone()),
                generation_id.map(V::Text).unwrap_or(V::Null),
                V::Text(strategy),
                V::Integer(top_k as i64),
                V::Text(metadata.to_string()),
            ],
        ),
        S::new(
            r#"INSERT OR IGNORE INTO retrieval_channel_hits
               (retrieval_run_id, query_index, channel, chunk_id, rank, score, distance)
               SELECT ?, CAST(json_extract(value,'$.query_index') AS INTEGER),
                      COALESCE(json_extract(value,'$.channel'),'unknown'),
                      COALESCE(json_extract(value,'$.chunk_id'),''),
                      CAST(json_extract(value,'$.rank') AS INTEGER),
                      json_extract(value,'$.score'), json_extract(value,'$.distance')
               FROM json_each(?)"#,
            vec![
                V::Text(id.clone()),
                V::Text(Value::Array(channel_hits).to_string()),
            ],
        ),
        S::new(
            "INSERT INTO retrieval_fallbacks (retrieval_run_id, reason) SELECT ?, value FROM json_each(?)",
            vec![
                V::Text(id.clone()),
                V::Text(Value::Array(fallback_reasons).to_string()),
            ],
        ),
        S::new(
            "UPDATE query_executions SET status='retrieved', retrieval_completed_at=CURRENT_TIMESTAMP, generation_started_at=CURRENT_TIMESTAMP, lease_expires_at=datetime('now', '+300 seconds') WHERE id=? AND parent_execution_id=? AND status='planned' AND backend_instance_id=? AND owner_instance_id=? AND owner_fencing_token=? AND lease_expires_at > CURRENT_TIMESTAMP",
            vec![
                V::Text(query_execution_id.clone()),
                V::Text(parent_execution_id),
                V::Text(backend_instance_id.clone()),
                V::Text(owner_instance_id.clone()),
                V::Integer(fencing_token),
            ],
        )
        .expect_rows_affected(1),
    ];
    writer
        .execute("retrieval-run-persist", statements)
        .await
        .map_err(|error| {
            format!(
                "RetrievalRun persistence transaction failed: retrieval_run_id={id}, query_execution_id={query_execution_id}, channel_hits={}, fallback_reasons={}, backend_instance_id={}, owner_instance_id={}, fencing_token={fencing_token}: {error}",
                metadata
                    .get("channel_hits")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
                metadata
                    .get("fallback_reasons")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len),
                backend_instance_id,
                owner_instance_id,
            )
        })?;
    Ok(())
}

pub async fn link_execution_records_to_message(
    connection: &mut sqlx::SqliteConnection,
    message_id: &str,
    query_execution_id: &str,
    retrieval_run_id: &str,
) -> Result<bool, sqlx::Error> {
    let query_exists: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM query_executions WHERE id = ?")
            .bind(query_execution_id)
            .fetch_one(&mut *connection)
            .await?;
    let retrieval_matches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM retrieval_runs WHERE id = ? AND query_execution_id = ?",
    )
    .bind(retrieval_run_id)
    .bind(query_execution_id)
    .fetch_one(&mut *connection)
    .await?;
    if query_exists != 1 || retrieval_matches != 1 {
        return Ok(false);
    }
    let execution_link = sqlx::query(
        "UPDATE query_executions SET message_id = ? WHERE id = ? AND (message_id IS NULL OR message_id = ?)",
    )
    .bind(message_id)
    .bind(query_execution_id)
    .bind(message_id)
    .execute(&mut *connection)
    .await?;
    if execution_link.rows_affected() != 1 {
        return Ok(false);
    }
    let retrieval_link = sqlx::query(
        "UPDATE retrieval_runs SET message_id = ? WHERE id = ? AND query_execution_id = ? AND (message_id IS NULL OR message_id = ?)",
    )
    .bind(message_id)
    .bind(retrieval_run_id)
    .bind(query_execution_id)
    .bind(message_id)
    .execute(&mut *connection)
    .await?;
    Ok(retrieval_link.rows_affected() == 1)
}

pub async fn complete_query_execution(
    writer: crate::sqlite_writer::SqliteWriteQueue,
    id: String,
    outcome: Value,
    backend_instance_id: String,
    owner_instance_id: String,
    fencing_token: i64,
) -> Result<crate::sqlite_writer::WriteResult, String> {
    writer
        .execute(
            "query-execution-complete",
            vec![crate::sqlite_writer::WriteStatement::new(
                "UPDATE query_executions
                 SET status='answered', outcome_json=?, planned_queries_json='[]',
                     generation_completed_at=COALESCE(generation_completed_at,CURRENT_TIMESTAMP),
                     completed_at=CURRENT_TIMESTAMP, lease_expires_at=NULL
                 WHERE id=? AND status='retrieved' AND backend_instance_id=?
                   AND owner_instance_id=? AND owner_fencing_token=?
                   AND lease_expires_at > CURRENT_TIMESTAMP",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(outcome.to_string()),
                    crate::sqlite_writer::SqliteValue::Text(id),
                    crate::sqlite_writer::SqliteValue::Text(backend_instance_id),
                    crate::sqlite_writer::SqliteValue::Text(owner_instance_id),
                    crate::sqlite_writer::SqliteValue::Integer(fencing_token),
                ],
            )
            .expect_rows_affected(1)],
        )
        .await
}

/// Owns a QueryExecution lease. Heartbeats extend the lease while this request
/// is alive; every state mutation is fenced by owner ID and token.
pub struct QueryExecutionGuard {
    writer: Option<crate::sqlite_writer::SqliteWriteQueue>,
    postgres_pool: Option<sqlx::PgPool>,
    id: String,
    backend_instance_id: String,
    owner_instance_id: String,
    fencing_token: i64,
    armed: bool,
    heartbeat: Option<tokio::task::JoinHandle<()>>,
}

impl QueryExecutionGuard {
    pub fn new(
        writer: &crate::sqlite_writer::SqliteWriteQueue,
        id: impl Into<String>,
        backend_instance_id: impl Into<String>,
        owner_instance_id: impl Into<String>,
        fencing_token: i64,
    ) -> Self {
        let id = id.into();
        let backend_instance_id = backend_instance_id.into();
        let owner_instance_id = owner_instance_id.into();
        let heartbeat_writer = writer.clone();
        let heartbeat_id = id.clone();
        let heartbeat_backend = backend_instance_id.clone();
        let heartbeat_owner = owner_instance_id.clone();
        let heartbeat = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            interval.tick().await;
            loop {
                interval.tick().await;
                let result = heartbeat_writer
                    .execute(
                        "query-execution-heartbeat",
                        vec![crate::sqlite_writer::WriteStatement::new(
                        "UPDATE query_executions SET lease_expires_at=datetime('now','+300 seconds')
                         WHERE id=? AND backend_instance_id=? AND owner_instance_id=?
                           AND owner_fencing_token=? AND status IN ('planned','retrieved')
                           AND lease_expires_at>CURRENT_TIMESTAMP",
                        vec![
                            crate::sqlite_writer::SqliteValue::Text(heartbeat_id.clone()),
                            crate::sqlite_writer::SqliteValue::Text(heartbeat_backend.clone()),
                            crate::sqlite_writer::SqliteValue::Text(heartbeat_owner.clone()),
                            crate::sqlite_writer::SqliteValue::Integer(fencing_token),
                        ],
                    ).expect_rows_affected(1)],
                    )
                    .await;
                match result {
                    Ok(_) => {}
                    Err(error) if error.contains("expected 1 affected row") => {
                        eprintln!("QueryExecution lease lost for {heartbeat_id}; owner fencing stopped heartbeat");
                        break;
                    }
                    Err(error) => {
                        eprintln!("QueryExecution heartbeat failed for {heartbeat_id}: {error}")
                    }
                }
            }
        });
        Self {
            writer: Some(writer.clone()),
            postgres_pool: None,
            id,
            backend_instance_id,
            owner_instance_id,
            fencing_token,
            armed: true,
            heartbeat: Some(heartbeat),
        }
    }

    pub fn new_postgres(
        pool: &sqlx::PgPool,
        id: impl Into<String>,
        backend_instance_id: impl Into<String>,
        owner_instance_id: impl Into<String>,
        fencing_token: i64,
    ) -> Self {
        let id = id.into();
        let backend_instance_id = backend_instance_id.into();
        let owner_instance_id = owner_instance_id.into();
        let heartbeat_pool = pool.clone();
        let heartbeat_id = id.clone();
        let heartbeat_backend = backend_instance_id.clone();
        let heartbeat_owner = owner_instance_id.clone();
        let heartbeat = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(15));
            interval.tick().await;
            loop {
                interval.tick().await;
                match crate::postgres::pg_heartbeat_query_execution(
                    &heartbeat_pool,
                    &heartbeat_id,
                    &heartbeat_backend,
                    &heartbeat_owner,
                    fencing_token,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        eprintln!("PostgreSQL QueryExecution lease lost for {heartbeat_id}");
                        break;
                    }
                    Err(error) => eprintln!(
                        "PostgreSQL QueryExecution heartbeat failed for {heartbeat_id}: {error}"
                    ),
                }
            }
        });
        Self {
            writer: None,
            postgres_pool: Some(pool.clone()),
            id,
            backend_instance_id,
            owner_instance_id,
            fencing_token,
            armed: true,
            heartbeat: Some(heartbeat),
        }
    }

    pub fn owner_instance_id(&self) -> &str {
        &self.owner_instance_id
    }
    pub fn fencing_token(&self) -> i64 {
        self.fencing_token
    }
    pub fn disarm(&mut self) {
        self.armed = false;
        if let Some(task) = self.heartbeat.take() {
            task.abort();
        }
    }
}

impl Drop for QueryExecutionGuard {
    fn drop(&mut self) {
        if let Some(task) = self.heartbeat.take() {
            task.abort();
        }
        if !self.armed {
            return;
        }
        let id = self.id.clone();
        let backend = self.backend_instance_id.clone();
        let owner = self.owner_instance_id.clone();
        let token = self.fencing_token;
        if let Some(pool) = self.postgres_pool.clone() {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let outcome = serde_json::json!({
                        "failure_stage":"chat_request",
                        "failure_reason":"request exited before QueryExecution was finalized",
                        "retryable":true
                    });
                    if let Err(error) = crate::postgres::pg_fail_query_execution(
                        &pool, &id, &outcome, &backend, &owner, token,
                    )
                    .await
                    {
                        eprintln!(
                            "Failed to persist PostgreSQL QueryExecution failure for {id}: {error}"
                        );
                    }
                });
            }
            return;
        }
        let Some(writer) = self.writer.clone() else {
            return;
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move{
                let outcome=serde_json::json!({
                    "failure_stage":"chat_request",
                    "failure_reason":"request exited before QueryExecution was finalized",
                    "retryable":true
                });
                if let Err(error)=writer.execute(
                    "query-execution-failure",
                    vec![crate::sqlite_writer::WriteStatement::new(
                        "UPDATE query_executions SET status='failed',outcome_json=?,planned_queries_json='[]',
                         completed_at=CURRENT_TIMESTAMP,lease_expires_at=NULL
                         WHERE id=? AND backend_instance_id=? AND owner_instance_id=?
                           AND owner_fencing_token=? AND status IN ('planned','retrieved')",
                        vec![
                            crate::sqlite_writer::SqliteValue::Text(outcome.to_string()),
                            crate::sqlite_writer::SqliteValue::Text(id.clone()),
                            crate::sqlite_writer::SqliteValue::Text(backend.clone()),
                            crate::sqlite_writer::SqliteValue::Text(owner.clone()),
                            crate::sqlite_writer::SqliteValue::Integer(token),
                        ],
                    )],
                ).await{
                    eprintln!("Failed to persist QueryExecution failure state for {id}: {error}");
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_pool_limit_is_bounded_and_falls_back_safely() {
        assert_eq!(configured_pool_limit(Some("8"), 4), 8);
        assert_eq!(configured_pool_limit(Some("1"), 4), 1);
        assert_eq!(configured_pool_limit(Some("0"), 4), 4);
        assert_eq!(configured_pool_limit(Some("33"), 4), 4);
        assert_eq!(configured_pool_limit(Some("invalid"), 4), 4);
        assert_eq!(configured_pool_limit(None, 6), 6);
    }
    use sqlx::sqlite::SqlitePoolOptions;
    use uuid::Uuid;

    struct TestDatabaseDir(PathBuf);

    impl TestDatabaseDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("crai-db-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("create temporary database directory");
            Self(path)
        }
    }

    impl Drop for TestDatabaseDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn file_backed_pools_enable_wal_and_busy_timeout() {
        let temp = TestDatabaseDir::new();
        let path = temp.0.join("wal-verification.db");
        let pool = open_pool(&path, 2)
            .await
            .expect("open file-backed SQLite pool");

        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&pool)
            .await
            .expect("read journal mode");
        let busy_timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
            .fetch_one(&pool)
            .await
            .expect("read busy timeout");

        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        assert_eq!(busy_timeout, 5_000);
        pool.close().await;
        assert!(
            path.exists(),
            "database file should remain after pool shutdown"
        );
    }

    #[tokio::test]
    async fn query_execution_and_retrieval_run_are_independently_persisted_and_linked() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");
        let databases = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("initialize split databases");

        let user_writer =
            crate::sqlite_writer::SqliteWriteQueue::start(databases.user.clone(), "test-user")
                .await
                .expect("initialize User DB writer");

        let planned = vec!["Rust ownership".to_string(), "borrow checker".to_string()];
        let fencing_token = create_query_execution_queued(
            user_writer.clone(),
            CreateQueryExecutionInput {
                id: "qe-1".to_owned(),
                parent_execution_id: "parent-chat-1".to_owned(),
                query_text: "Explain Rust ownership".to_owned(),
                planner_version: "query-planner/1".to_owned(),
                decomposed: true,
                planned_queries: planned.clone(),
                project_id: None,
                backend_instance_id: "backend-test-instance".to_owned(),
                owner_instance_id: "execution-owner-1".to_owned(),
            },
        )
        .await
        .expect("persist QueryExecution through the production User DB writer");
        let normalized_query: String =
            sqlx::query_scalar("SELECT normalized_query FROM query_executions WHERE id='qe-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        assert_eq!(normalized_query, "Explain Rust ownership");
        let normalizer_version: String =
            sqlx::query_scalar("SELECT normalizer_version FROM query_executions WHERE id='qe-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        assert_eq!(normalizer_version, "whitespace-v1");

        let channel_hits = (0..12usize)
            .flat_map(|query_index| {
                ["bm25", "ann_hnsw", "ann_elasticsearch", "ann_hnsw_secondary"]
                    .into_iter()
                    .enumerate()
                    .flat_map(move |(channel_index, channel)| {
                        (1..=32usize).map(move |rank| {
                            serde_json::json!({
                                "query_index": query_index,
                                "channel": channel,
                                "chunk_id": format!("{:064x}", query_index * 10_000 + channel_index * 100 + rank),
                                "rank": rank,
                                "score": rank as f64,
                                "distance": null
                            })
                        })
                    })
            })
            .collect::<Vec<_>>();
        let metadata = serde_json::json!({
            "schema": "cr-retrieval-run/1.0.0",
            "strategy": "multi_query_hybrid_rrf",
            "channel_hits": channel_hits,
            "fallback_reasons": ["ANN unavailable"]
        });
        persist_retrieval_run_queued(
            user_writer.clone(),
            PersistRetrievalRunInput {
                id: "rr-1".to_owned(),
                parent_execution_id: "parent-chat-1".to_owned(),
                query_execution_id: "qe-1".to_owned(),
                generation_id: Some("generation-1".to_owned()),
                strategy: "multi_query_hybrid_rrf".to_owned(),
                top_k: 20,
                metadata: metadata.clone(),
                backend_instance_id: "backend-test-instance".to_owned(),
                owner_instance_id: "execution-owner-1".to_owned(),
                fencing_token,
            },
        )
        .await
        .expect("persist RetrievalRun through the production User DB writer");

        let query_status: String =
            sqlx::query_scalar("SELECT status FROM query_executions WHERE id='qe-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        assert_eq!(query_status, "retrieved");
        let query_parent: String =
            sqlx::query_scalar("SELECT parent_execution_id FROM query_executions WHERE id='qe-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        let retrieval_parent: String =
            sqlx::query_scalar("SELECT parent_execution_id FROM retrieval_runs WHERE id='rr-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        assert_eq!(query_parent, "parent-chat-1");
        assert_eq!(retrieval_parent, query_parent);

        let mismatch_token = create_query_execution(
            databases.user.clone(),
            "qe-parent-mismatch".to_owned(),
            "parent-correct".to_owned(),
            "mismatched parent test".to_owned(),
            "query-planner/1.0.0".to_owned(),
            false,
            vec!["mismatched parent test".to_owned()],
            None,
            "backend-test-instance".to_owned(),
            "execution-owner-mismatch".to_owned(),
        )
        .await
        .unwrap();
        let mismatch_result = persist_retrieval_run(
            databases.user.clone(),
            "rr-parent-mismatch".to_owned(),
            "parent-wrong".to_owned(),
            "qe-parent-mismatch".to_owned(),
            None,
            "multi_query_hybrid_rrf".to_owned(),
            5,
            serde_json::json!({"channel_hits":[],"fallback_reasons":[]}),
            "backend-test-instance".to_owned(),
            "execution-owner-mismatch".to_owned(),
            mismatch_token,
        )
        .await;
        assert!(mismatch_result.is_err());
        let mismatch_retrieval_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM retrieval_runs WHERE id='rr-parent-mismatch'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        let mismatch_query_status: String =
            sqlx::query_scalar("SELECT status FROM query_executions WHERE id='qe-parent-mismatch'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        assert_eq!(mismatch_retrieval_count, 0);
        assert_eq!(mismatch_query_status, "planned");

        complete_query_execution(
            user_writer.clone(),
            "qe-1".to_owned(),
            serde_json::json!({ "answer_gate": "accepted" }),
            "backend-test-instance".to_owned(),
            "execution-owner-1".to_owned(),
            fencing_token,
        )
        .await
        .unwrap();
        let completed_status: String =
            sqlx::query_scalar("SELECT status FROM query_executions WHERE id='qe-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        assert_eq!(completed_status, "answered");

        sqlx::query("INSERT INTO conversations(id,title) VALUES('conversation-1','Test')")
            .execute(&databases.user)
            .await
            .unwrap();
        let mut tx = databases.user.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO messages(id,conversation_id,role,content) VALUES('message-1','conversation-1','assistant','answer')",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        let linked = link_execution_records_to_message(&mut tx, "message-1", "qe-1", "rr-1")
            .await
            .unwrap();
        assert!(
            linked,
            "both execution records should link to the assistant message"
        );

        // A conversation snapshot save updates the same stable Message ID rather
        // than deleting it. The FK anchor must remain attached to Message A.
        let upserted = sqlx::query(
            "INSERT INTO messages(id,conversation_id,role,content) VALUES('message-1','conversation-1','assistant','updated answer') ON CONFLICT(id) DO UPDATE SET content=excluded.content WHERE messages.conversation_id=excluded.conversation_id"
        ).execute(&mut *tx).await.unwrap();
        assert_eq!(upserted.rows_affected(), 1);
        let stable_link: Option<String> =
            sqlx::query_scalar("SELECT message_id FROM query_executions WHERE id='qe-1'")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(stable_link.as_deref(), Some("message-1"));

        sqlx::query("INSERT INTO messages(id,conversation_id,role,content) VALUES('message-2','conversation-1','assistant','duplicate link')")
            .execute(&mut *tx).await.unwrap();
        let relinked = link_execution_records_to_message(&mut tx, "message-2", "qe-1", "rr-1")
            .await
            .unwrap();
        assert!(
            !relinked,
            "an execution record must not be silently reassigned to another message"
        );
        tx.commit().await.unwrap();

        let qe_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM query_executions WHERE id='qe-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        let rr_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM retrieval_runs WHERE id='rr-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        let hit_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM retrieval_channel_hits WHERE retrieval_run_id='rr-1'",
        )
        .fetch_one(&databases.user)
        .await
        .unwrap();
        let fallback_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM retrieval_fallbacks WHERE retrieval_run_id='rr-1'",
        )
        .fetch_one(&databases.user)
        .await
        .unwrap();
        assert_eq!(
            (qe_count, rr_count, hit_count, fallback_count),
            (1, 1, 1_536, 1),
            "the production writer must accept a bounded multi-query, multi-channel trace below its 1 MiB request limit"
        );

        sqlx::query("DELETE FROM messages WHERE id='message-1'")
            .execute(&databases.user)
            .await
            .unwrap();
        let detached_message: Option<String> =
            sqlx::query_scalar("SELECT message_id FROM query_executions WHERE id='qe-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        let retained_run: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM retrieval_runs WHERE id='rr-1'")
                .fetch_one(&databases.user)
                .await
                .unwrap();
        assert_eq!(detached_message, None);
        assert_eq!(
            retained_run, 1,
            "execution records must survive message deletion"
        );

        databases.user.close().await;
        databases.agent.close().await;
    }

    #[tokio::test]
    async fn evidence_envelope_column_migrates_existing_messages_without_data_loss() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");
        let legacy_user = open_pool(&user_path, 4).await.expect("open legacy User DB");
        sqlx::raw_sql(
            r#"
            CREATE TABLE conversations (
                id TEXT PRIMARY KEY, project_id TEXT, title TEXT NOT NULL,
                is_archived INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE messages (
                id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL,
                role TEXT NOT NULL, content TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            INSERT INTO conversations(id,title) VALUES ('conversation-1','Existing');
            INSERT INTO messages(id,conversation_id,role,content)
                VALUES ('message-1','conversation-1','assistant','legacy answer');
            "#,
        )
        .execute(&legacy_user)
        .await
        .expect("seed legacy conversation schema");
        legacy_user.close().await;

        let databases = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("run additive User DB migration");

        let content: String =
            sqlx::query_scalar("SELECT content FROM messages WHERE id='message-1'")
                .fetch_one(&databases.user)
                .await
                .expect("read preserved message");
        let envelope: Option<String> =
            sqlx::query_scalar("SELECT evidence_envelope_json FROM messages WHERE id='message-1'")
                .fetch_one(&databases.user)
                .await
                .expect("read newly added Evidence Envelope column");
        let migration_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM schema_migrations WHERE version=2")
                .fetch_one(&databases.user)
                .await
                .expect("read migration marker");

        assert_eq!(content, "legacy answer");
        assert_eq!(envelope, None);
        assert_eq!(migration_count, 1);

        databases.user.close().await;
        databases.agent.close().await;
    }

    #[tokio::test]
    async fn startup_marks_incomplete_query_executions_as_interrupted() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");
        let first = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("initialize User DB");
        create_query_execution(
            first.user.clone(),
            "qe-interrupted".to_owned(),
            "parent-interrupted-1".to_owned(),
            "test interrupted query".to_owned(),
            "query-planner/1.0.0".to_owned(),
            false,
            vec!["test interrupted query".to_string()],
            None,
            "backend-test-instance".to_owned(),
            "execution-owner-1".to_owned(),
        )
        .await
        .unwrap();
        // Starting another Backend against the same DB must not interrupt a
        // still-leased execution owned by the first instance.
        let second = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("initialize second Backend instance");
        let live_status: String =
            sqlx::query_scalar("SELECT status FROM query_executions WHERE id='qe-interrupted'")
                .fetch_one(&second.user)
                .await
                .unwrap();
        assert_eq!(
            live_status, "planned",
            "a live foreign lease must not be recovered"
        );
        second.user.close().await;
        second.agent.close().await;

        sqlx::query("UPDATE query_executions SET lease_expires_at=datetime('now', '-1 seconds') WHERE id='qe-interrupted'")
            .execute(&first.user).await.unwrap();
        first.user.close().await;
        first.agent.close().await;

        let restarted = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("restart User DB");
        let status: String =
            sqlx::query_scalar("SELECT status FROM query_executions WHERE id='qe-interrupted'")
                .fetch_one(&restarted.user)
                .await
                .unwrap();
        let outcome: String = sqlx::query_scalar(
            "SELECT outcome_json FROM query_executions WHERE id='qe-interrupted'",
        )
        .fetch_one(&restarted.user)
        .await
        .unwrap();
        assert_eq!(status, "interrupted");
        assert!(outcome.contains("execution_lease_expired"));
        restarted.user.close().await;
        restarted.agent.close().await;
    }

    #[tokio::test]
    async fn acquisition_schema_is_created_only_in_agent_database() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");
        let databases = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("initialize split databases");

        for table in [
            "knowledge_research_requests",
            "knowledge_research_candidates",
            "knowledge_sources",
            "knowledge_source_versions",
            "knowledge_artifacts",
            "knowledge_claims",
            "knowledge_artifact_terms",
            "knowledge_acquisition_evaluations",
            "knowledge_acquisition_evaluation_datasets",
            "knowledge_acquisition_evaluation_cases",
            "knowledge_claim_reviews",
        ] {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&databases.agent)
            .await
            .expect("query Agent schema");
            assert_eq!(count, 1, "missing Agent table {table}");

            let user_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&databases.user)
            .await
            .expect("query User schema");
            assert_eq!(
                user_count, 0,
                "acquisition table {table} leaked into User DB"
            );
        }

        databases.user.close().await;
        databases.agent.close().await;
    }

    #[tokio::test]
    async fn cognitive_schema_is_created_only_in_agent_database() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");
        let databases = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("initialize split databases");

        let action_key_index: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_project_patch_batches_agent_action_key'"
        ).fetch_one(&databases.agent).await.expect("query patch idempotency index");
        assert_eq!(
            action_key_index, 1,
            "Agent DB must enforce unique action idempotency keys"
        );

        let patch_link_agent_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='agent_run_patch_batches'"
        ).fetch_one(&databases.agent).await.expect("query Agent Run Patch Batch link table");
        let patch_link_user_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='agent_run_patch_batches'"
        ).fetch_one(&databases.user).await.expect("query User Run Patch Batch link table");
        assert_eq!(patch_link_agent_count, 1);
        assert_eq!(patch_link_user_count, 0);

        let checkpoint_agent_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='agent_run_checkpoints'"
        ).fetch_one(&databases.agent).await.expect("query Agent Run checkpoint table");
        let checkpoint_user_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='agent_run_checkpoints'"
        ).fetch_one(&databases.user).await.expect("query User Run checkpoint table");
        assert_eq!(
            checkpoint_agent_count, 1,
            "Agent DB must own Agent Run checkpoints"
        );
        assert_eq!(
            checkpoint_user_count, 0,
            "Agent Run checkpoints must not be created in User DB"
        );

        for table in ["cognitive_profiles", "cognitive_experiences"] {
            let agent_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&databases.agent)
            .await
            .expect("query Agent schema");
            assert_eq!(agent_count, 1, "missing Agent table {table}");

            let user_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&databases.user)
            .await
            .expect("query User schema");
            assert_eq!(user_count, 0, "Cognitive table {table} leaked into User DB");
        }

        databases.user.close().await;
        databases.agent.close().await;
    }

    #[tokio::test]
    async fn legacy_import_is_idempotent_and_supports_older_columns() {
        let temp = TestDatabaseDir::new();
        let legacy_path = temp.0.join("crai.db");
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");

        let legacy_options = SqliteConnectOptions::new()
            .filename(&legacy_path)
            .create_if_missing(true)
            .foreign_keys(true);
        let legacy = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(legacy_options)
            .await
            .expect("open legacy database");

        sqlx::raw_sql(
            r#"
            CREATE TABLE projects (
                id TEXT PRIMARY KEY, name TEXT NOT NULL, description TEXT,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE conversations (
                id TEXT PRIMARY KEY, project_id TEXT, title TEXT NOT NULL,
                is_archived INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE messages (
                id TEXT PRIMARY KEY, conversation_id TEXT NOT NULL,
                role TEXT NOT NULL, content TEXT NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE attachments (
                id TEXT PRIMARY KEY, message_id TEXT NOT NULL,
                filename TEXT NOT NULL, file_path TEXT NOT NULL, mime_type TEXT,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE agent_runs (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, conversation_id TEXT,
                status TEXT NOT NULL, request_text TEXT NOT NULL,
                actions_json TEXT NOT NULL DEFAULT '[]', result_json TEXT NOT NULL DEFAULT '[]',
                error_text TEXT, started_at_unix INTEGER NOT NULL,
                updated_at_unix INTEGER NOT NULL, finished_at_unix INTEGER
            );
            CREATE TABLE agent_experiences (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, run_id TEXT NOT NULL,
                action_type TEXT NOT NULL, outcome TEXT NOT NULL, summary TEXT NOT NULL,
                confidence REAL NOT NULL DEFAULT 0.5, created_at_unix INTEGER NOT NULL
            );
            CREATE TABLE workspace_scan_runs (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, root_path TEXT NOT NULL,
                scanned_at_unix INTEGER NOT NULL, total_files INTEGER NOT NULL,
                total_bytes INTEGER NOT NULL, hashed_files INTEGER NOT NULL,
                skipped_hash_files INTEGER NOT NULL, scan_errors INTEGER NOT NULL,
                truncated INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE workspace_files (
                scan_id TEXT NOT NULL, path TEXT NOT NULL, extension TEXT,
                size_bytes INTEGER NOT NULL, modified_unix INTEGER, sha256 TEXT,
                hash_skipped INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(scan_id, path)
            );
            CREATE TABLE snapshot_blobs (
                sha256 TEXT PRIMARY KEY, size_bytes INTEGER NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE snapshots (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, name TEXT NOT NULL,
                description TEXT, root_path TEXT NOT NULL, created_at_unix INTEGER NOT NULL,
                file_count INTEGER NOT NULL, total_bytes INTEGER NOT NULL,
                manifest_sha256 TEXT NOT NULL, status TEXT NOT NULL
            );
            CREATE TABLE snapshot_files (
                snapshot_id TEXT NOT NULL, path TEXT NOT NULL, size_bytes INTEGER NOT NULL,
                modified_unix INTEGER, blob_sha256 TEXT NOT NULL,
                PRIMARY KEY(snapshot_id, path)
            );
            INSERT INTO projects(id, name, description) VALUES ('p1', 'Legacy Project', NULL);
            INSERT INTO conversations(id, project_id, title) VALUES ('c1', 'p1', 'Legacy Conversation');
            INSERT INTO messages(id, conversation_id, role, content) VALUES ('m1', 'c1', 'user', 'hello');
            INSERT INTO agent_runs(
                id,project_id,conversation_id,status,request_text,actions_json,result_json,
                started_at_unix,updated_at_unix,finished_at_unix
            ) VALUES ('run-1','p1','c1','completed','inspect project','[]','[]',10,11,11);
            INSERT INTO agent_experiences(
                id,project_id,run_id,action_type,outcome,summary,confidence,created_at_unix
            ) VALUES ('experience-1','p1','run-1','inspect_project_file','completed','Read src/main.rs',0.7,11);
            INSERT INTO snapshots(
                id, project_id, name, root_path, created_at_unix, file_count,
                total_bytes, manifest_sha256, status
            ) VALUES ('s1', 'p1', 'Legacy Snapshot', '/tmp/project', 1, 0, 0, 'legacy-hash', 'complete');
            "#,
        )
        .execute(&legacy)
        .await
        .expect("create and seed legacy schema");

        let imported = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            Some(legacy_path.to_str().unwrap()),
        )
        .await
        .expect("import legacy data");

        let project_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects")
            .fetch_one(&imported.agent)
            .await
            .unwrap();
        let root_path: Option<String> =
            sqlx::query_scalar("SELECT root_path FROM projects WHERE id = 'p1'")
                .fetch_one(&imported.agent)
                .await
                .unwrap();
        let manifest: Option<String> =
            sqlx::query_scalar("SELECT manifest_json FROM snapshots WHERE id = 's1'")
                .fetch_one(&imported.agent)
                .await
                .unwrap();
        let message_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE id = 'm1'")
                .fetch_one(&imported.user)
                .await
                .unwrap();

        assert_eq!(project_count, 1);
        assert_eq!(root_path, None);
        assert_eq!(manifest, None);
        assert_eq!(message_count, 1);
        let imported_runs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs WHERE id='run-1'")
                .fetch_one(&imported.agent)
                .await
                .unwrap();
        let imported_experiences: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_experiences WHERE id='experience-1'")
                .fetch_one(&imported.agent)
                .await
                .unwrap();
        let user_agent_run_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('agent_runs','agent_experiences')"
        ).fetch_one(&imported.user).await.unwrap();
        assert_eq!(
            imported_runs, 1,
            "legacy Agent Run must migrate into Agent DB"
        );
        assert_eq!(
            imported_experiences, 1,
            "legacy experiences must migrate with their run"
        );
        assert_eq!(
            user_agent_run_tables, 0,
            "Agent execution tables must not be created in User DB"
        );

        imported.user.close().await;
        imported.agent.close().await;

        let second = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            Some(legacy_path.to_str().unwrap()),
        )
        .await
        .expect("repeat import");
        let repeated_projects: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects")
            .fetch_one(&second.agent)
            .await
            .unwrap();
        let repeated_messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&second.user)
            .await
            .unwrap();
        assert_eq!(repeated_projects, 1);
        assert_eq!(repeated_messages, 1);
        let repeated_runs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs WHERE id='run-1'")
                .fetch_one(&second.agent)
                .await
                .unwrap();
        let repeated_experiences: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_experiences WHERE id='experience-1'")
                .fetch_one(&second.agent)
                .await
                .unwrap();
        assert_eq!(repeated_runs, 1, "Agent Run migration must be idempotent");
        assert_eq!(
            repeated_experiences, 1,
            "Experience migration must be idempotent"
        );

        let legacy_projects: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects")
            .fetch_one(&legacy)
            .await
            .unwrap();
        assert_eq!(legacy_projects, 1, "legacy source must remain intact");
        second.user.close().await;
        second.agent.close().await;
        legacy.close().await;
    }
    #[tokio::test]
    async fn prior_split_user_database_agent_runs_migrate_idempotently() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");

        let old_user = open_pool(&user_path, 4).await.expect("open prior User DB");
        sqlx::raw_sql(
            r#"
            CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT NOT NULL);
            CREATE TABLE agent_runs (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, conversation_id TEXT,
                status TEXT NOT NULL, request_text TEXT NOT NULL,
                actions_json TEXT NOT NULL, result_json TEXT NOT NULL, error_text TEXT,
                started_at_unix INTEGER NOT NULL, updated_at_unix INTEGER NOT NULL,
                finished_at_unix INTEGER
            );
            CREATE TABLE agent_experiences (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, run_id TEXT NOT NULL,
                action_type TEXT NOT NULL, outcome TEXT NOT NULL, summary TEXT NOT NULL,
                confidence REAL NOT NULL, created_at_unix INTEGER NOT NULL
            );
            INSERT INTO projects(id,name) VALUES ('prior-project','Prior Project');
            INSERT INTO agent_runs(
                id,project_id,status,request_text,actions_json,result_json,
                started_at_unix,updated_at_unix,finished_at_unix
            ) VALUES ('prior-run','prior-project','completed','prior request','[]','[]',1,2,2);
            INSERT INTO agent_experiences(
                id,project_id,run_id,action_type,outcome,summary,confidence,created_at_unix
            ) VALUES ('prior-experience','prior-project','prior-run','search_project','completed','Prior observation',0.6,2);
            "#
        ).execute(&old_user).await.expect("seed previous split User DB");
        old_user.close().await;

        let old_agent = open_pool(&agent_path, 6)
            .await
            .expect("open prior Agent DB");
        initialize_agent_schema(&old_agent)
            .await
            .expect("initialize Agent schema");
        sqlx::query("INSERT INTO projects(id,name) VALUES ('prior-project','Prior Project')")
            .execute(&old_agent)
            .await
            .expect("seed project in Agent DB");
        old_agent.close().await;

        let migrated = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("migrate prior split database");
        let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs WHERE id='prior-run'")
            .fetch_one(&migrated.agent)
            .await
            .unwrap();
        let experiences: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_experiences WHERE id='prior-experience'",
        )
        .fetch_one(&migrated.agent)
        .await
        .unwrap();
        let user_run_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('agent_runs','agent_experiences')"
        ).fetch_one(&migrated.user).await.unwrap();
        assert_eq!(runs, 1);
        assert_eq!(experiences, 1);
        assert_eq!(
            user_run_tables, 2,
            "legacy User DB copies remain untouched as a rollback source"
        );

        migrated.user.close().await;
        migrated.agent.close().await;
        let reopened = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("reopen migrated databases");
        let repeated_runs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM agent_runs WHERE id='prior-run'")
                .fetch_one(&reopened.agent)
                .await
                .unwrap();
        let repeated_experiences: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_experiences WHERE id='prior-experience'",
        )
        .fetch_one(&reopened.agent)
        .await
        .unwrap();
        assert_eq!(repeated_runs, 1, "prior split migration must be idempotent");
        assert_eq!(
            repeated_experiences, 1,
            "prior experience migration must be idempotent"
        );
        reopened.user.close().await;
        reopened.agent.close().await;
    }

    #[tokio::test]
    async fn existing_patch_batch_schema_adds_agent_idempotency_columns() {
        let temp = TestDatabaseDir::new();
        let agent_path = temp.0.join("old_agent.db");
        let agent = open_pool(&agent_path, 6)
            .await
            .expect("open prior Agent DB");
        sqlx::raw_sql(
            r#"
            CREATE TABLE projects (
                id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT,root_path TEXT,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE project_patch_batches (
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,task_id TEXT,title TEXT NOT NULL,
                status TEXT NOT NULL,file_count INTEGER NOT NULL,total_bytes INTEGER NOT NULL,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE agent_runs (
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,conversation_id TEXT,status TEXT NOT NULL,
                request_text TEXT NOT NULL,actions_json TEXT NOT NULL DEFAULT '[]',
                result_json TEXT NOT NULL DEFAULT '[]',error_text TEXT,
                started_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL,finished_at_unix INTEGER
            );
            INSERT INTO projects(id,name) VALUES('legacy-check-project','Legacy check');
            INSERT INTO agent_runs(id,project_id,status,request_text,result_json,started_at_unix,updated_at_unix)
            VALUES('legacy-check-run','legacy-check-project','completed','legacy',
                '[{"type":"controlled_verification","check_id":"legacy-check-id"}]',100,200);
            "#
        ).execute(&agent).await.expect("create prior Agent schema");
        initialize_agent_schema(&agent)
            .await
            .expect("upgrade Agent schema");

        for column in ["agent_action_key", "agent_action_hash"] {
            let exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pragma_table_info('project_patch_batches') WHERE name=?",
            )
            .bind(column)
            .fetch_one(&agent)
            .await
            .unwrap();
            assert_eq!(exists, 1, "missing migrated Patch Batch column {column}");
        }
        let index_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_project_patch_batches_agent_action_key'"
        ).fetch_one(&agent).await.unwrap();
        assert_eq!(index_exists, 1);
        for column in [
            "request_payload_json",
            "initial_answer",
            "tool_feedback_text",
            "final_answer",
            "repair_attempted",
            "cancel_requested_at_unix",
        ] {
            let exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pragma_table_info('agent_runs') WHERE name=?",
            )
            .bind(column)
            .fetch_one(&agent)
            .await
            .unwrap();
            assert_eq!(exists, 1, "missing migrated Agent Run column {column}");
        }
        let round_table: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='agent_run_rounds'",
        )
        .fetch_one(&agent)
        .await
        .unwrap();
        assert_eq!(round_table, 1);
        let verification_links: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='agent_run_verification_checks'"
        ).fetch_one(&agent).await.unwrap();
        assert_eq!(verification_links, 1);
        let legacy_link: Option<String> = sqlx::query_scalar(
            "SELECT run_id FROM agent_run_verification_checks WHERE check_id='legacy-check-id'",
        )
        .fetch_optional(&agent)
        .await
        .unwrap();
        assert_eq!(legacy_link.as_deref(), Some("legacy-check-run"));
        initialize_agent_schema(&agent)
            .await
            .expect("repeat Agent schema initialization");
        let legacy_link_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_run_verification_checks WHERE check_id='legacy-check-id'",
        )
        .fetch_one(&agent)
        .await
        .unwrap();
        assert_eq!(
            legacy_link_count, 1,
            "verification-link migration must be idempotent"
        );
        agent.close().await;
    }

    #[tokio::test]
    async fn execution_audit_schema_is_agent_only_and_append_only() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");
        let databases = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("initialize split databases");

        let agent_table_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'project_execution_audit'",
        )
        .fetch_one(&databases.agent)
        .await
        .expect("query Agent audit schema");
        let user_table_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'project_execution_audit'",
        )
        .fetch_one(&databases.user)
        .await
        .expect("query User audit schema");
        assert_eq!(
            agent_table_count, 1,
            "Agent DB must provision the audit table"
        );
        assert_eq!(
            user_table_count, 0,
            "audit history must not leak into User DB"
        );

        sqlx::query("INSERT INTO projects (id, name) VALUES ('audit-project', 'Audit Project')")
            .execute(&databases.agent)
            .await
            .expect("insert audit project");
        sqlx::query(
            r#"
            INSERT INTO project_execution_audit
                (id, project_id, event_type, resource_id, actor, details_json, previous_hash, event_hash, created_at_unix)
            VALUES
                ('audit-1', 'audit-project', 'patch.proposed', 'patch-1', 'test', '{}', NULL, 'hash-1', 1)
            "#,
        )
        .execute(&databases.agent)
        .await
        .expect("append audit event");

        let update = sqlx::query(
            "UPDATE project_execution_audit SET details_json = '{}' WHERE id = 'audit-1'",
        )
        .execute(&databases.agent)
        .await;
        assert!(update.is_err(), "audit events must reject UPDATE");

        let delete = sqlx::query("DELETE FROM project_execution_audit WHERE id = 'audit-1'")
            .execute(&databases.agent)
            .await;
        assert!(delete.is_err(), "audit events must reject DELETE");

        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM project_execution_audit WHERE id = 'audit-1'")
                .fetch_one(&databases.agent)
                .await
                .expect("verify immutable audit event");
        assert_eq!(count, 1, "failed mutations must preserve the audit event");

        databases.user.close().await;
        databases.agent.close().await;
    }

    #[tokio::test]
    async fn startup_recovers_active_repair_run_as_interrupted_without_replaying_it() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");
        let first = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO projects(id,name) VALUES('repair-recovery-project','Repair recovery')",
        )
        .execute(&first.agent)
        .await
        .unwrap();
        let now: i64 = sqlx::query_scalar("SELECT CAST(strftime('%s','now') AS INTEGER)")
            .fetch_one(&first.agent)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO agent_runs(id,project_id,status,request_text,started_at_unix,updated_at_unix)
             VALUES('repair-recovery-run','repair-recovery-project','running','repair recovery',?,?)",
        )
        .bind(now)
        .bind(now)
        .execute(&first.agent)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_run_repair_attempts
             (id,project_id,run_id,attempt_number,error_fingerprint,error_summary,created_at_unix)
             VALUES('repair-recovery-attempt','repair-recovery-project','repair-recovery-run',1,?,'simulated failure',?)",
        )
        .bind("a".repeat(64))
        .bind(now)
        .execute(&first.agent)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_repair_runs
             (id,project_id,run_id,status,current_attempt_id,started_at_unix,updated_at_unix)
             VALUES('repair-recovery-record','repair-recovery-project','repair-recovery-run','active','repair-recovery-attempt',?,?)",
        )
        .bind(now)
        .bind(now)
        .execute(&first.agent)
        .await
        .unwrap();
        first.user.close().await;
        first.agent.close().await;

        let recovered = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .unwrap();
        let row = sqlx::query(
            "SELECT status,recovery_count,current_attempt_id,last_error
             FROM agent_repair_runs WHERE id='repair-recovery-record'",
        )
        .fetch_one(&recovered.agent)
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>("status"), "interrupted");
        assert_eq!(row.get::<i64, _>("recovery_count"), 1);
        assert_eq!(
            row.get::<String, _>("current_attempt_id"),
            "repair-recovery-attempt"
        );
        assert!(row.get::<String, _>("last_error").contains("restarted"));
        let attempt_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_run_repair_attempts WHERE run_id='repair-recovery-run'",
        )
        .fetch_one(&recovered.agent)
        .await
        .unwrap();
        assert_eq!(
            attempt_count, 1,
            "startup must not replay or duplicate repair attempts"
        );
        recovered.user.close().await;
        recovered.agent.close().await;
    }

    #[tokio::test]
    async fn scheduler_dispatch_partial_indexes_are_created() {
        let temp = TestDatabaseDir::new();
        let user_path = temp.0.join("crai_user.db");
        let agent_path = temp.0.join("crai_agent.db");
        let databases = initialize_split(
            user_path.to_str().unwrap(),
            agent_path.to_str().unwrap(),
            None,
        )
        .await
        .expect("initialize split databases");

        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master
             WHERE type='index'
               AND name IN (
                 'idx_agent_task_dispatches_retry_due',
                 'idx_agent_task_dispatches_active_lease'
               )
             ORDER BY name",
        )
        .fetch_all(&databases.agent)
        .await
        .expect("read scheduler dispatch indexes");

        assert_eq!(
            indexes,
            vec![
                "idx_agent_task_dispatches_active_lease".to_string(),
                "idx_agent_task_dispatches_retry_due".to_string(),
            ]
        );
        databases.user.close().await;
        databases.agent.close().await;
    }
}
