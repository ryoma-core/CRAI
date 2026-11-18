use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    Row, SqlitePool,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

async fn open_pool(path: &Path) -> Result<SqlitePool, sqlx::Error> {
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
        .max_connections(1)
        .connect_with(options)
        .await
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
    Ok(())
}

async fn initialize_agent_schema(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS projects (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            description TEXT,
            root_path TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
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
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY,
            applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        "#,
    )
    .execute(pool)
    .await?;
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
    let user = open_pool(&user_file).await?;
    let agent = open_pool(&agent_file).await?;
    initialize_user_schema(&user).await?;
    initialize_agent_schema(&agent).await?;
    if let Some(legacy) = legacy_path {
        let legacy_file = PathBuf::from(legacy);
        if legacy_file != user_file && legacy_file != agent_file {
            import_legacy_user(&user, &legacy_file).await?;
            import_legacy_agent(&agent, &legacy_file).await?;
        }
    }
    Ok(DatabasePools { user, agent })
}
