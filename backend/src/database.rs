use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions},
    Row, SqlitePool,
};
use std::{path::Path, time::Duration};

pub async fn initialize(path: &str) -> Result<SqlitePool, sqlx::Error> {
    let db_path = Path::new(path);

    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(sqlx::Error::Io)?;
    }

    let options = SqliteConnectOptions::new()
        .filename(db_path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .busy_timeout(Duration::from_secs(5));

    let pool = SqlitePoolOptions::new()
        .max_connections(5)
        .connect_with(options)
        .await?;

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

        CREATE TABLE IF NOT EXISTS conversations (
            id TEXT PRIMARY KEY,
            project_id TEXT,
            title TEXT NOT NULL,
            is_archived INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            FOREIGN KEY(project_id) REFERENCES projects(id) ON DELETE SET NULL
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

        CREATE INDEX IF NOT EXISTS idx_conversations_project
            ON conversations(project_id);

        CREATE INDEX IF NOT EXISTS idx_conversations_archived
            ON conversations(is_archived);

        CREATE INDEX IF NOT EXISTS idx_messages_conversation
            ON messages(conversation_id);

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

        CREATE INDEX IF NOT EXISTS idx_workspace_files_scan
            ON workspace_files(scan_id);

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

        CREATE INDEX IF NOT EXISTS idx_snapshot_files_blob
            ON snapshot_files(blob_sha256);
        "#,
    )
    .execute(&pool)
    .await?;

    // Migrate existing databases without deleting project data.
    let project_columns = sqlx::query("PRAGMA table_info(projects)")
        .fetch_all(&pool)
        .await?;

    let has_root_path = project_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "root_path");

    if !has_root_path {
        sqlx::query("ALTER TABLE projects ADD COLUMN root_path TEXT")
            .execute(&pool)
            .await?;
    }

    let snapshot_columns = sqlx::query("PRAGMA table_info(snapshots)")
        .fetch_all(&pool)
        .await?;

    let has_manifest_json = snapshot_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "manifest_json");

    if !has_manifest_json {
        sqlx::query("ALTER TABLE snapshots ADD COLUMN manifest_json TEXT")
            .execute(&pool)
            .await?;
    }

    Ok(pool)
}
