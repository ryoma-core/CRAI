use crate::AppState;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use std::{
    fs,
    io::{BufRead, BufReader},
    sync::Arc,
};
use uuid::Uuid;

const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;
const MAX_QUERY_BYTES: usize = 512;
const MAX_CHUNK_LOCATOR_BYTES: u64 = 4 * 1024 * 1024;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}

pub async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS navigation_traces (
            id TEXT PRIMARY KEY,
            query_text TEXT NOT NULL,
            project_id TEXT,
            strategy_json TEXT NOT NULL,
            result_refs_json TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_navigation_traces_project_time
            ON navigation_traces(project_id, created_at DESC);
        CREATE TABLE IF NOT EXISTS navigation_source_catalog (
            source_kind TEXT NOT NULL,
            namespace TEXT NOT NULL DEFAULT '',
            native_id TEXT NOT NULL,
            project_id TEXT,
            display_label TEXT NOT NULL DEFAULT '',
            metadata_json TEXT NOT NULL DEFAULT '{}',
            updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
            PRIMARY KEY(source_kind, namespace, native_id)
        );
        CREATE INDEX IF NOT EXISTS idx_navigation_catalog_project
            ON navigation_source_catalog(project_id, source_kind, updated_at DESC);
        CREATE TABLE IF NOT EXISTS navigation_knowledge_terms (
            generation_id TEXT NOT NULL,
            document_id TEXT NOT NULL,
            term TEXT NOT NULL,
            PRIMARY KEY(generation_id, document_id, term)
        );
        CREATE INDEX IF NOT EXISTS idx_navigation_knowledge_terms_lookup
            ON navigation_knowledge_terms(term, generation_id, document_id);
        CREATE TABLE IF NOT EXISTS navigation_knowledge_categories (
            generation_id TEXT NOT NULL,
            document_id TEXT NOT NULL,
            category TEXT NOT NULL,
            PRIMARY KEY(generation_id, document_id, category)
        );
        CREATE INDEX IF NOT EXISTS idx_navigation_knowledge_categories_lookup
            ON navigation_knowledge_categories(category, generation_id, document_id);
        CREATE TABLE IF NOT EXISTS navigation_generation_index_state (
            generation_id TEXT PRIMARY KEY,
            document_count INTEGER NOT NULL,
            indexed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS navigation_knowledge_chunk_terms (
            generation_id TEXT NOT NULL,
            document_id TEXT NOT NULL,
            chunk_index INTEGER NOT NULL,
            term TEXT NOT NULL,
            PRIMARY KEY(generation_id, document_id, chunk_index, term)
        );
        CREATE INDEX IF NOT EXISTS idx_navigation_chunk_terms_lookup
            ON navigation_knowledge_chunk_terms(term, generation_id, document_id, chunk_index);
        CREATE TABLE IF NOT EXISTS navigation_generation_chunk_index_state (
            generation_id TEXT PRIMARY KEY,
            chunk_count INTEGER NOT NULL,
            indexed_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE TABLE IF NOT EXISTS navigation_query_links (
            trace_id TEXT PRIMARY KEY REFERENCES navigation_traces(id) ON DELETE CASCADE,
            query_execution_id TEXT NOT NULL,
            parent_execution_id TEXT,
            project_id TEXT,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_navigation_query_links_parent
            ON navigation_query_links(parent_execution_id, query_execution_id, created_at);
        "#,
    )
    .execute(pool)
    .await?;

    // The former FTS5 table duplicated every Knowledge Chunk body in the Agent
    // DB. It is derived data, not a source of truth. Drop it best-effort; the
    // on-demand Item/Chunk locator path does not depend on it.
    if let Err(error) = sqlx::query("DROP TABLE IF EXISTS navigation_knowledge_fts")
        .execute(pool)
        .await
    {
        eprintln!("Legacy Navigation FTS cleanup deferred: {error}");
    }
    if let Err(error) =
        sqlx::query("DELETE FROM navigation_source_catalog WHERE source_kind='knowledge_chunk'")
            .execute(pool)
            .await
    {
        eprintln!("Legacy per-Chunk Navigation catalog cleanup deferred: {error}");
    }
    Ok(())
}

/// Reconcile the metadata-only Navigation catalog with the currently published
/// Knowledge Generation and the latest project/workspace/asset projections.
/// Source payloads remain in their owning stores; this table only stores locators.
#[cfg(test)]
pub async fn synchronize_catalog(
    pool: &SqlitePool,
    knowledge_root: &std::path::Path,
) -> Result<Value, String> {
    let writer =
        crate::sqlite_writer::SqliteWriteQueue::start(pool.clone(), "navigation-catalog-test")
            .await
            .map_err(|error| error.to_string())?;
    let result = synchronize_catalog_queued(&writer, knowledge_root).await;
    let shutdown = writer.shutdown().await;
    match (result, shutdown) {
        (Ok(value), Ok(_)) => Ok(value),
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error),
    }
}

pub async fn synchronize_catalog_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    knowledge_root: &std::path::Path,
) -> Result<Value, String> {
    let command = SynchronizeNavigationCatalogCommand {
        knowledge_root: knowledge_root.to_string_lossy().into_owned(),
    };
    let mut task = crate::workspace::workspace_writer_task("navigation.catalog.sync");
    // Catalog reconciliation streams the active Generation and may touch a
    // large metadata set; use a bounded long-running Writer deadline.
    task.deadline_at_unix_ms = task.created_at_unix_ms.saturating_add(15 * 60 * 1_000);
    let ticket = writer
        .submit_synchronize_navigation_catalog_task(&task, command)
        .await?;
    let result = ticket
        .wait()
        .await
        .map_err(|error| format!("Navigation catalog Writer task failed: {error}"))?;
    serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
        .map_err(|error| format!("Decode Navigation catalog Writer result: {error}"))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct SynchronizeNavigationCatalogCommand {
    pub knowledge_root: String,
}

async fn flush_navigation_knowledge_terms(
    connection: &mut sqlx::SqliteConnection,
    rows: &mut Vec<(String, String, String)>,
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let batch = std::mem::take(rows);
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "INSERT OR IGNORE INTO navigation_knowledge_terms (generation_id,document_id,term) ",
    );
    query.push_values(batch.iter(), |mut values, row| {
        values.push_bind(&row.0).push_bind(&row.1).push_bind(&row.2);
    });
    query
        .build()
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Knowledge term index batch insert failed: {error}"))?;
    Ok(())
}

async fn flush_navigation_chunk_terms(
    connection: &mut sqlx::SqliteConnection,
    rows: &mut Vec<(String, String, i64, String)>,
) -> Result<(), String> {
    if rows.is_empty() {
        return Ok(());
    }
    let batch = std::mem::take(rows);
    let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "INSERT OR IGNORE INTO navigation_knowledge_chunk_terms (generation_id,document_id,chunk_index,term) ",
    );
    query.push_values(batch.iter(), |mut values, row| {
        values
            .push_bind(&row.0)
            .push_bind(&row.1)
            .push_bind(row.2)
            .push_bind(&row.3);
    });
    query
        .build()
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Knowledge Chunk term index batch insert failed: {error}"))?;
    Ok(())
}

fn navigation_artifact_document_terms(
    artifact_path: &std::path::Path,
) -> Result<Vec<String>, String> {
    use std::io::BufRead;
    let file = fs::File::open(artifact_path)
        .map_err(|error| format!("Knowledge Item artifact open failed: {error}"))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::with_capacity(8192);
    let mut document_terms = std::collections::HashSet::<String>::new();
    loop {
        line.clear();
        let read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("Knowledge Item artifact read failed: {error}"))?;
        if read == 0 {
            break;
        }
        let chunk: Value = serde_json::from_slice(&line)
            .map_err(|error| format!("Knowledge Item artifact JSON is invalid: {error}"))?;
        let content = chunk.get("content").and_then(Value::as_str).unwrap_or("");
        for term in navigation_query_terms(content) {
            document_terms.insert(term);
            if document_terms.len() >= 4096 {
                break;
            }
        }
        if document_terms.len() >= 4096 {
            break;
        }
    }
    let mut document_terms = document_terms.into_iter().collect::<Vec<_>>();
    document_terms.sort();
    Ok(document_terms)
}

pub(crate) fn navigation_document_category(source_path: &str) -> String {
    std::path::Path::new(source_path)
        .components()
        .next()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "Unknown".to_string())
}

pub(crate) fn navigation_path_terms(source_path: &str) -> Vec<String> {
    let normalized = source_path
        .chars()
        .map(|character| {
            if matches!(character, '/' | '\\' | '.' | '_' | '-') {
                ' '
            } else {
                character
            }
        })
        .collect::<String>();
    navigation_query_terms(&normalized)
}

pub(crate) async fn synchronize_navigation_catalog_in_writer_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: SynchronizeNavigationCatalogCommand,
) -> Result<Value, String> {
    let knowledge_root = std::path::PathBuf::from(command.knowledge_root);
    let generation_id =
        fs::read_to_string(knowledge_root.join("State").join("active-generation.txt"))
            .map_err(|error| {
                format!("Active Knowledge Generation pointer is unavailable: {error}")
            })?
            .trim()
            .to_string();
    if generation_id.is_empty()
        || generation_id.contains('/')
        || generation_id.contains('\\')
        || generation_id == "."
        || generation_id == ".."
    {
        return Err("Active Knowledge Generation ID is invalid".into());
    }

    let generation_dir = knowledge_root.join("Generations").join(&generation_id);
    let manifest_path = generation_dir.join("manifest.json");
    let manifest: Value = serde_json::from_slice(
        &fs::read(&manifest_path)
            .map_err(|error| format!("Knowledge manifest read failed: {error}"))?,
    )
    .map_err(|error| format!("Knowledge manifest parse failed: {error}"))?;
    let documents = manifest
        .get("documents")
        .and_then(Value::as_object)
        .ok_or("Knowledge manifest has no documents map")?;

    let mut projects_indexed = 0usize;
    let mut items_indexed = 0usize;
    let mut workspace_files_indexed = 0usize;
    let mut workspace_symbols_indexed = 0usize;
    let mut asset_projects_indexed = 0usize;
    let mut asset_jobs_indexed = 0usize;
    let mut asset_artifacts_indexed = 0usize;
    let mut research_jobs_indexed = 0usize;
    let document_count = documents.len() as i64;
    let indexed_document_count: Option<i64> = sqlx::query_scalar(
        "SELECT document_count FROM navigation_generation_index_state WHERE generation_id=?",
    )
    .bind(&generation_id)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| format!("Knowledge index state lookup failed: {error}"))?;
    let rebuild_document_indexes = indexed_document_count != Some(document_count);
    let indexed_chunk_count: Option<i64> = sqlx::query_scalar(
        "SELECT chunk_count FROM navigation_generation_chunk_index_state WHERE generation_id=?",
    )
    .bind(&generation_id)
    .fetch_optional(&mut *connection)
    .await
    .map_err(|error| format!("Knowledge Chunk index state lookup failed: {error}"))?;
    let manifest_chunk_count = documents
        .values()
        .map(|document| {
            document
                .get("chunk_count")
                .and_then(Value::as_i64)
                .unwrap_or(0)
        })
        .sum::<i64>();
    let rebuild_chunk_indexes = indexed_chunk_count != Some(manifest_chunk_count);
    let rebuild_indexes = rebuild_document_indexes || rebuild_chunk_indexes;
    let mut navigation_term_batch = Vec::<(String, String, String)>::with_capacity(512);
    let mut navigation_chunk_term_batch = Vec::<(String, String, i64, String)>::with_capacity(400);
    if rebuild_indexes {
        sqlx::query("DELETE FROM navigation_knowledge_terms WHERE generation_id=?")
            .bind(&generation_id)
            .execute(&mut *connection)
            .await
            .map_err(|error| format!("Active Generation term index reset failed: {error}"))?;
        sqlx::query("DELETE FROM navigation_knowledge_chunk_terms WHERE generation_id=?")
            .bind(&generation_id)
            .execute(&mut *connection)
            .await
            .map_err(|error| format!("Active Generation Chunk term index reset failed: {error}"))?;
        sqlx::query("DELETE FROM navigation_knowledge_categories WHERE generation_id=?")
            .bind(&generation_id)
            .execute(&mut *connection)
            .await
            .map_err(|error| format!("Active Generation category index reset failed: {error}"))?;
    }

    for (document_id, document) in documents {
        let source_path = document
            .get("source_path")
            .and_then(Value::as_str)
            .unwrap_or("");
        let category = navigation_document_category(source_path);
        let metadata = json!({
            "document_id": document_id,
            "source_path": source_path,
            "category": category,
            "generation_id": generation_id,
            "chunk_count": document.get("chunk_count"),
            "source_version": document.get("source_version"),
            "artifact": document.get("artifact"),
            "artifact_size_bytes": document.get("artifact_size_bytes"),
            "size_bytes": document.get("size_bytes")
        });
        sqlx::query(
            "INSERT INTO navigation_source_catalog
             (source_kind,namespace,native_id,project_id,display_label,metadata_json)
             VALUES ('knowledge_item',?,?,NULL,?,?)
             ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
               display_label=excluded.display_label,metadata_json=excluded.metadata_json,
               updated_at=CURRENT_TIMESTAMP",
        )
        .bind(&generation_id)
        .bind(document_id)
        .bind(source_path)
        .bind(metadata.to_string())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Knowledge Item catalog upsert failed: {error}"))?;
        if rebuild_indexes {
            let artifact_rel = document
                .get("artifact")
                .and_then(Value::as_str)
                .unwrap_or("");
            let expected_artifact = format!("documents/{document_id}.jsonl");
            if artifact_rel != expected_artifact {
                return Err(format!(
                    "Knowledge Item artifact locator mismatch for {document_id}"
                ));
            }
            let artifact_path = generation_dir.join(&expected_artifact);
            if !artifact_path.is_file() {
                return Err(format!(
                    "Knowledge Item artifact is missing for {document_id}"
                ));
            }
            let content_terms = if rebuild_document_indexes {
                navigation_artifact_document_terms(&artifact_path)?
            } else {
                Vec::new()
            };
            if rebuild_document_indexes {
                let mut document_terms = navigation_path_terms(source_path);
                document_terms.extend(content_terms);
                document_terms.sort();
                document_terms.dedup();
                for term in document_terms {
                    navigation_term_batch.push((generation_id.clone(), document_id.clone(), term));
                    if navigation_term_batch.len() >= 400 {
                        flush_navigation_knowledge_terms(connection, &mut navigation_term_batch)
                            .await?;
                    }
                }
                sqlx::query("INSERT OR IGNORE INTO navigation_knowledge_categories (generation_id,document_id,category) VALUES (?,?,?)")
                    .bind(&generation_id).bind(document_id).bind(&category)
                    .execute(&mut *connection).await
                    .map_err(|error| format!("Knowledge category index insert failed: {error}"))?;
            }
            if rebuild_chunk_indexes {
                let path_terms = navigation_path_terms(source_path);
                let file = fs::File::open(&artifact_path)
                    .map_err(|error| format!("Knowledge Item artifact open failed: {error}"))?;
                let mut reader = BufReader::new(file);
                let mut line = Vec::with_capacity(8192);
                let mut chunk_index = 0i64;
                loop {
                    use std::io::BufRead;
                    line.clear();
                    let read = reader
                        .read_until(b'\n', &mut line)
                        .map_err(|error| format!("Knowledge Chunk index read failed: {error}"))?;
                    if read == 0 {
                        break;
                    }
                    let chunk: Value = serde_json::from_slice(&line).map_err(|error| {
                        format!("Knowledge Chunk index JSON is invalid: {error}")
                    })?;
                    let content = chunk.get("content").and_then(Value::as_str).unwrap_or("");
                    for term in navigation_query_terms(content).iter().take(16) {
                        navigation_chunk_term_batch.push((
                            generation_id.clone(),
                            document_id.clone(),
                            chunk_index,
                            term.clone(),
                        ));
                        if navigation_chunk_term_batch.len() >= 200 {
                            flush_navigation_chunk_terms(
                                connection,
                                &mut navigation_chunk_term_batch,
                            )
                            .await?;
                        }
                    }
                    for term in &path_terms {
                        navigation_chunk_term_batch.push((
                            generation_id.clone(),
                            document_id.clone(),
                            chunk_index,
                            term.clone(),
                        ));
                        if navigation_chunk_term_batch.len() >= 200 {
                            flush_navigation_chunk_terms(
                                connection,
                                &mut navigation_chunk_term_batch,
                            )
                            .await?;
                        }
                    }
                    chunk_index = chunk_index.saturating_add(1);
                }
                let expected_chunks = document
                    .get("chunk_count")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                if chunk_index != expected_chunks {
                    return Err(format!(
                        "Knowledge Chunk index count mismatch for {document_id}"
                    ));
                }
            }
        }
        items_indexed += 1;
    }
    if rebuild_indexes {
        if rebuild_document_indexes {
            flush_navigation_knowledge_terms(connection, &mut navigation_term_batch).await?;
        }
        if rebuild_chunk_indexes {
            flush_navigation_chunk_terms(connection, &mut navigation_chunk_term_batch).await?;
            sqlx::query(
                "INSERT INTO navigation_generation_chunk_index_state (generation_id,chunk_count)
                 VALUES (?,?) ON CONFLICT(generation_id) DO UPDATE SET
                 chunk_count=excluded.chunk_count,indexed_at=CURRENT_TIMESTAMP",
            )
            .bind(&generation_id)
            .bind(manifest_chunk_count)
            .execute(&mut *connection)
            .await
            .map_err(|error| format!("Knowledge Chunk index state update failed: {error}"))?;
        }
    }
    if rebuild_document_indexes {
        sqlx::query(
            "INSERT INTO navigation_generation_index_state (generation_id,document_count)
             VALUES (?,?) ON CONFLICT(generation_id) DO UPDATE SET
             document_count=excluded.document_count,indexed_at=CURRENT_TIMESTAMP",
        )
        .bind(&generation_id)
        .bind(document_count)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Knowledge index state update failed: {error}"))?;
    }
    sqlx::query("DELETE FROM navigation_knowledge_terms WHERE generation_id<>?")
        .bind(&generation_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Stale Knowledge term index cleanup failed: {error}"))?;
    sqlx::query("DELETE FROM navigation_knowledge_chunk_terms WHERE generation_id<>?")
        .bind(&generation_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Stale Knowledge Chunk term index cleanup failed: {error}"))?;
    sqlx::query("DELETE FROM navigation_generation_chunk_index_state WHERE generation_id<>?")
        .bind(&generation_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Stale Knowledge Chunk index state cleanup failed: {error}"))?;
    sqlx::query("DELETE FROM navigation_knowledge_categories WHERE generation_id<>?")
        .bind(&generation_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Stale Knowledge category index cleanup failed: {error}"))?;

    // Knowledge is cataloged at Item granularity. Chunk bodies and per-Item
    // chunk numbers remain in immutable documents/{document_id}.jsonl files.
    // Do not scan the aggregate chunks.jsonl or duplicate its payload into SQLite.
    let chunks_indexed = documents
        .values()
        .map(|document| {
            document
                .get("chunk_count")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize
        })
        .sum::<usize>();

    // Remove legacy per-Chunk locator rows. Item records are now the sole
    // navigation entry point; chunk_index is resolved inside the selected Item.
    sqlx::query("DELETE FROM navigation_source_catalog WHERE source_kind='knowledge_chunk'")
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Legacy Knowledge Chunk catalog cleanup failed: {error}"))?;
    sqlx::query(
        "DELETE FROM navigation_source_catalog WHERE source_kind='knowledge_item' AND namespace<>?",
    )
    .bind(&generation_id)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Stale Knowledge Item catalog cleanup failed: {error}"))?;

    let projects = sqlx::query("SELECT id,name,description,root_path FROM projects")
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    for row in projects {
        let id: String = row.try_get("id").map_err(|error| error.to_string())?;
        let name: String = row.try_get("name").unwrap_or_default();
        let metadata = json!({
            "description": row.try_get::<Option<String>,_>("description").unwrap_or(None),
            "root_path": row.try_get::<Option<String>,_>("root_path").unwrap_or(None)
        });
        sqlx::query(
            "INSERT INTO navigation_source_catalog
             (source_kind,namespace,native_id,project_id,display_label,metadata_json)
             VALUES ('project','',?,?,?,?)
             ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
               project_id=excluded.project_id,display_label=excluded.display_label,
               metadata_json=excluded.metadata_json,updated_at=CURRENT_TIMESTAMP",
        )
        .bind(&id)
        .bind(&id)
        .bind(&name)
        .bind(metadata.to_string())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Project catalog upsert failed: {error}"))?;
        projects_indexed += 1;
    }

    let workspace_rows = sqlx::query(
        "SELECT s.project_id,s.id AS scan_id,f.path,f.language,f.analysis_json
         FROM workspace_scan_runs s
         JOIN workspace_semantic_files f ON f.scan_id=s.id
         WHERE s.persistence_status='complete' AND s.id=(
           SELECT latest.id FROM workspace_scan_runs latest
           WHERE latest.project_id=s.project_id AND latest.persistence_status='complete'
           ORDER BY latest.scanned_at_unix DESC,latest.rowid DESC LIMIT 1
         )",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| format!("Workspace catalog query failed: {error}"))?;
    for row in workspace_rows {
        let project_id: String = row
            .try_get("project_id")
            .map_err(|error| error.to_string())?;
        let scan_id: String = row.try_get("scan_id").map_err(|error| error.to_string())?;
        let path: String = row.try_get("path").map_err(|error| error.to_string())?;
        let language: String = row.try_get("language").unwrap_or_default();
        let metadata = json!({
            "scan_id": scan_id,
            "language": language
        });
        sqlx::query(
            "INSERT INTO navigation_source_catalog
             (source_kind,namespace,native_id,project_id,display_label,metadata_json)
             VALUES ('workspace_file',?,?,?, ?,?)
             ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
               project_id=excluded.project_id,display_label=excluded.display_label,
               metadata_json=excluded.metadata_json,updated_at=CURRENT_TIMESTAMP",
        )
        .bind(&scan_id)
        .bind(&path)
        .bind(&project_id)
        .bind(&path)
        .bind(metadata.to_string())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Workspace catalog upsert failed: {error}"))?;
        workspace_files_indexed += 1;

        if let Some(raw_analysis) = row
            .try_get::<Option<String>, _>("analysis_json")
            .unwrap_or(None)
        {
            if let Ok(analysis) = serde_json::from_str::<Value>(&raw_analysis) {
                if let Some(symbols) = analysis.get("symbols").and_then(Value::as_array) {
                    for symbol in symbols {
                        let qualified_name = symbol
                            .get("qualified_name")
                            .or_else(|| symbol.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if qualified_name.is_empty() {
                            continue;
                        }
                        let symbol_namespace = format!("{scan_id}|{path}");
                        let symbol_label = symbol
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or(qualified_name);
                        let symbol_metadata = json!({
                            "scan_id": scan_id, "path": path, "language": language,
                            "symbol": symbol
                        });
                        sqlx::query(
                            "INSERT INTO navigation_source_catalog
                             (source_kind,namespace,native_id,project_id,display_label,metadata_json)
                             VALUES ('workspace_symbol',?,?,?, ?,?)
                             ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
                               project_id=excluded.project_id,display_label=excluded.display_label,
                               metadata_json=excluded.metadata_json,updated_at=CURRENT_TIMESTAMP",
                        )
                        .bind(&symbol_namespace)
                        .bind(qualified_name)
                        .bind(&project_id)
                        .bind(symbol_label)
                        .bind(symbol_metadata.to_string())
                        .execute(&mut *connection)
                        .await
                        .map_err(|error| {
                            format!("Workspace Symbol catalog upsert failed: {error}")
                        })?;
                        workspace_symbols_indexed += 1;
                    }
                }
            }
        }
    }

    sqlx::query(
        "DELETE FROM navigation_source_catalog
         WHERE source_kind='workspace_file'
           AND NOT EXISTS (
             SELECT 1 FROM workspace_scan_runs s
             WHERE s.id=navigation_source_catalog.namespace
               AND s.project_id=navigation_source_catalog.project_id
               AND s.id=(SELECT latest.id FROM workspace_scan_runs latest
                         WHERE latest.project_id=s.project_id AND latest.persistence_status='complete'
                         ORDER BY latest.scanned_at_unix DESC,latest.rowid DESC LIMIT 1)
           )",
    )
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Stale Workspace File catalog cleanup failed: {error}"))?;
    sqlx::query(
        "DELETE FROM navigation_source_catalog
         WHERE source_kind='workspace_symbol'
           AND NOT EXISTS (
             SELECT 1 FROM workspace_scan_runs s
             WHERE s.id=substr(navigation_source_catalog.namespace,1,instr(navigation_source_catalog.namespace,'|')-1)
               AND s.persistence_status='complete'
               AND s.project_id=navigation_source_catalog.project_id
               AND s.id=(SELECT latest.id FROM workspace_scan_runs latest
                         WHERE latest.project_id=s.project_id AND latest.persistence_status='complete'
                         ORDER BY latest.scanned_at_unix DESC,latest.rowid DESC LIMIT 1)
           )",
    )
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("Stale Workspace Symbol catalog cleanup failed: {error}"))?;

    let asset_projects =
        sqlx::query("SELECT id,name,target_project_id,description FROM asset_projects")
            .fetch_all(&mut *connection)
            .await
            .map_err(|error| error.to_string())?;
    for row in asset_projects {
        let id: String = row.try_get("id").map_err(|error| error.to_string())?;
        let name: String = row.try_get("name").unwrap_or_default();
        let project_id: Option<String> = row.try_get("target_project_id").unwrap_or(None);
        let metadata = json!({
            "description": row.try_get::<Option<String>, _>("description").unwrap_or(None)
        });
        sqlx::query(
            "INSERT INTO navigation_source_catalog
             (source_kind,namespace,native_id,project_id,display_label,metadata_json)
             VALUES ('asset_project','',?,?,?,?)
             ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
               project_id=excluded.project_id,display_label=excluded.display_label,
               metadata_json=excluded.metadata_json,updated_at=CURRENT_TIMESTAMP",
        )
        .bind(&id)
        .bind(project_id)
        .bind(&name)
        .bind(metadata.to_string())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Asset Project catalog upsert failed: {error}"))?;
        asset_projects_indexed += 1;
    }

    let jobs = sqlx::query(
        "SELECT j.id,j.asset_project_id,j.title,j.job_type,j.status,p.target_project_id
         FROM asset_jobs j JOIN asset_projects p ON p.id=j.asset_project_id",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;
    for row in jobs {
        let id: String = row.try_get("id").map_err(|error| error.to_string())?;
        let namespace: String = row
            .try_get("asset_project_id")
            .map_err(|error| error.to_string())?;
        let project_id: Option<String> = row.try_get("target_project_id").unwrap_or(None);
        let title: String = row.try_get("title").unwrap_or_default();
        let metadata = json!({
            "job_type":row.try_get::<String,_>("job_type").unwrap_or_default(),
            "status":row.try_get::<String,_>("status").unwrap_or_default()
        });
        sqlx::query(
            "INSERT INTO navigation_source_catalog
             (source_kind,namespace,native_id,project_id,display_label,metadata_json)
             VALUES ('asset_job',?,?,?, ?,?)
             ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
               project_id=excluded.project_id,display_label=excluded.display_label,
               metadata_json=excluded.metadata_json,updated_at=CURRENT_TIMESTAMP",
        )
        .bind(&namespace)
        .bind(&id)
        .bind(project_id)
        .bind(&title)
        .bind(metadata.to_string())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Asset Job catalog upsert failed: {error}"))?;
        asset_jobs_indexed += 1;
    }

    let artifacts = sqlx::query(
        "SELECT a.id,a.asset_project_id,a.job_id,a.filename,a.content_type,a.size_bytes,a.created_at_unix,
                p.target_project_id
         FROM asset_artifacts a JOIN asset_projects p ON p.id=a.asset_project_id",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;
    for row in artifacts {
        let id: String = row.try_get("id").map_err(|error| error.to_string())?;
        let namespace: String = row
            .try_get("asset_project_id")
            .map_err(|error| error.to_string())?;
        let project_id: Option<String> = row.try_get("target_project_id").unwrap_or(None);
        let filename: String = row.try_get("filename").unwrap_or_default();
        let metadata = json!({
            "job_id":row.try_get::<String,_>("job_id").unwrap_or_default(),
            "content_type":row.try_get::<String,_>("content_type").unwrap_or_default(),
            "size_bytes":row.try_get::<i64,_>("size_bytes").unwrap_or_default(),
            "created_at_unix":row.try_get::<i64,_>("created_at_unix").unwrap_or_default()
        });
        sqlx::query(
            "INSERT INTO navigation_source_catalog
             (source_kind,namespace,native_id,project_id,display_label,metadata_json)
             VALUES ('asset_artifact',?,?,?, ?,?)
             ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
               project_id=excluded.project_id,display_label=excluded.display_label,
               metadata_json=excluded.metadata_json,updated_at=CURRENT_TIMESTAMP",
        )
        .bind(&namespace)
        .bind(&id)
        .bind(project_id)
        .bind(&filename)
        .bind(metadata.to_string())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Asset Artifact catalog upsert failed: {error}"))?;
        asset_artifacts_indexed += 1;
    }

    let research = sqlx::query(
        "SELECT r.id,r.asset_project_id,r.query,r.status,p.target_project_id
         FROM asset_research_jobs r JOIN asset_projects p ON p.id=r.asset_project_id",
    )
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;
    for row in research {
        let id: String = row.try_get("id").map_err(|error| error.to_string())?;
        let namespace: String = row
            .try_get("asset_project_id")
            .map_err(|error| error.to_string())?;
        let project_id: Option<String> = row.try_get("target_project_id").unwrap_or(None);
        let query_text: String = row.try_get("query").unwrap_or_default();
        let metadata = json!({
            "status": row.try_get::<String, _>("status").unwrap_or_default()
        });
        sqlx::query(
            "INSERT INTO navigation_source_catalog
             (source_kind,namespace,native_id,project_id,display_label,metadata_json)
             VALUES ('asset_research_job',?,?,?, ?,?)
             ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET
               project_id=excluded.project_id,display_label=excluded.display_label,
               metadata_json=excluded.metadata_json,updated_at=CURRENT_TIMESTAMP",
        )
        .bind(&namespace)
        .bind(&id)
        .bind(project_id)
        .bind(&query_text)
        .bind(metadata.to_string())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Asset Research catalog upsert failed: {error}"))?;
        research_jobs_indexed += 1;
    }

    for (source_kind, source_table) in [
        ("asset_job", "asset_jobs"),
        ("asset_research_job", "asset_research_jobs"),
        ("asset_artifact", "asset_artifacts"),
        ("asset_project", "asset_projects"),
        ("project", "projects"),
    ] {
        let cleanup = match source_table {
            "asset_jobs" => "DELETE FROM navigation_source_catalog WHERE source_kind=? AND NOT EXISTS (SELECT 1 FROM asset_jobs j WHERE j.id=native_id AND j.asset_project_id=namespace)",
            "asset_research_jobs" => "DELETE FROM navigation_source_catalog WHERE source_kind=? AND NOT EXISTS (SELECT 1 FROM asset_research_jobs j WHERE j.id=native_id AND j.asset_project_id=namespace)",
            "asset_artifacts" => "DELETE FROM navigation_source_catalog WHERE source_kind=? AND NOT EXISTS (SELECT 1 FROM asset_artifacts a WHERE a.id=native_id AND a.asset_project_id=namespace)",
            "asset_projects" => "DELETE FROM navigation_source_catalog WHERE source_kind=? AND NOT EXISTS (SELECT 1 FROM asset_projects p WHERE p.id=native_id)",
            _ => "DELETE FROM navigation_source_catalog WHERE source_kind=? AND NOT EXISTS (SELECT 1 FROM projects p WHERE p.id=native_id)",
        };
        sqlx::query(cleanup)
            .bind(source_kind)
            .execute(&mut *connection)
            .await
            .map_err(|error| format!("Stale {source_kind} catalog cleanup failed: {error}"))?;
    }
    Ok(json!({
        "success": true,
        "generation_id": generation_id,
        "projects_indexed": projects_indexed,
        "knowledge_items_indexed": items_indexed,
        "knowledge_chunks_available": chunks_indexed,
        "workspace_files_indexed": workspace_files_indexed,
        "workspace_symbols_indexed": workspace_symbols_indexed,
        "asset_projects_indexed": asset_projects_indexed,
        "asset_jobs_indexed": asset_jobs_indexed,
        "asset_artifacts_indexed": asset_artifacts_indexed,
        "asset_research_jobs_indexed": research_jobs_indexed,
        "catalog_mode": "incremental_upsert",
        "payload_policy": "metadata_and_locators_only"
    }))
}

#[cfg(test)]
async fn record_trace(
    pool: &SqlitePool,
    trace_id: &str,
    query_text: &str,
    project_id: Option<&str>,
    strategy: &Value,
    refs: &Value,
) -> Result<(), sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "INSERT INTO navigation_traces
         (id, query_text, project_id, strategy_json, result_refs_json)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(trace_id)
    .bind(query_text)
    .bind(project_id)
    .bind(strategy.to_string())
    .bind(refs.to_string())
    .execute(&mut *transaction)
    .await?;

    if let Some(query_execution_id) = strategy.get("query_execution_id").and_then(Value::as_str) {
        sqlx::query(
            "INSERT INTO navigation_query_links
             (trace_id, query_execution_id, parent_execution_id, project_id)
             VALUES (?, ?, ?, ?)",
        )
        .bind(trace_id)
        .bind(query_execution_id)
        .bind(strategy.get("parent_execution_id").and_then(Value::as_str))
        .bind(project_id)
        .execute(&mut *transaction)
        .await?;
    }

    if let Some(items) = refs.as_array() {
        for item in items {
            let source_kind = item
                .get("source_kind")
                .and_then(Value::as_str)
                .unwrap_or("");
            let source_id = item.get("source_id").and_then(Value::as_str).unwrap_or("");
            let namespace = item.get("namespace").and_then(Value::as_str).unwrap_or("");
            if source_kind.is_empty() || source_id.is_empty() {
                continue;
            }
            sqlx::query(
                "INSERT INTO navigation_source_catalog
                 (source_kind, namespace, native_id, project_id, display_label, metadata_json)
                 VALUES (?, ?, ?, ?, ?, ?)
                 ON CONFLICT(source_kind, namespace, native_id) DO UPDATE SET
                   project_id = excluded.project_id,
                   display_label = excluded.display_label,
                   metadata_json = excluded.metadata_json,
                   updated_at = CURRENT_TIMESTAMP",
            )
            .bind(source_kind)
            .bind(namespace)
            .bind(source_id)
            .bind(project_id)
            .bind(item.get("title").and_then(Value::as_str).unwrap_or(""))
            .bind(item.to_string())
            .execute(&mut *transaction)
            .await?;
        }
    }
    transaction.commit().await
}

/// Persist Navigation traces and bounded catalog projections through the
/// Agent DB single-writer. Trace/link creation is one atomic request; catalog
/// projections are idempotent batches so a large result set cannot monopolize
/// the writer queue or exceed its per-request statement limit.
async fn record_trace_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    postgres_pool: Option<&sqlx::PgPool>,
    trace_id: &str,
    query_text: &str,
    project_id: Option<&str>,
    strategy: &Value,
    refs: &Value,
) -> Result<(), String> {
    if let Some(pool)=postgres_pool {
        return crate::postgres::pg_record_navigation_trace(
            pool,trace_id,query_text,project_id,strategy,refs
        ).await;
    }
    use crate::sqlite_writer::{SqliteValue as V, WriteStatement as S};

    let mut statements = vec![S::new(
        "INSERT INTO navigation_traces (id,query_text,project_id,strategy_json,result_refs_json) VALUES (?,?,?,?,?)",
        vec![
            V::Text(trace_id.to_owned()),
            V::Text(query_text.to_owned()),
            project_id.map(|value| V::Text(value.to_owned())).unwrap_or(V::Null),
            V::Text(strategy.to_string()),
            V::Text(refs.to_string()),
        ],
    )];
    if let Some(query_execution_id) = strategy.get("query_execution_id").and_then(Value::as_str) {
        statements.push(S::new(
            "INSERT INTO navigation_query_links (trace_id,query_execution_id,parent_execution_id,project_id) VALUES (?,?,?,?)",
            vec![
                V::Text(trace_id.to_owned()),
                V::Text(query_execution_id.to_owned()),
                strategy.get("parent_execution_id").and_then(Value::as_str)
                    .map(|value| V::Text(value.to_owned())).unwrap_or(V::Null),
                project_id.map(|value| V::Text(value.to_owned())).unwrap_or(V::Null),
            ],
        ));
    }
    writer.execute("navigation-trace", statements).await?;

    if let Some(items) = refs.as_array() {
        for batch in items.chunks(30) {
            let mut catalog_statements = Vec::with_capacity(batch.len());
            for item in batch {
                let source_kind = item
                    .get("source_kind")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let source_id = item.get("source_id").and_then(Value::as_str).unwrap_or("");
                if source_kind.is_empty() || source_id.is_empty() {
                    continue;
                }
                catalog_statements.push(S::new(
                    "INSERT INTO navigation_source_catalog (source_kind,namespace,native_id,project_id,display_label,metadata_json) VALUES (?,?,?,?,?,?) ON CONFLICT(source_kind,namespace,native_id) DO UPDATE SET project_id=excluded.project_id,display_label=excluded.display_label,metadata_json=excluded.metadata_json,updated_at=CURRENT_TIMESTAMP",
                    vec![
                        V::Text(source_kind.to_owned()),
                        V::Text(item.get("namespace").and_then(Value::as_str).unwrap_or("").to_owned()),
                        V::Text(source_id.to_owned()),
                        project_id.map(|value| V::Text(value.to_owned())).unwrap_or(V::Null),
                        V::Text(item.get("title").and_then(Value::as_str).unwrap_or("").to_owned()),
                        V::Text(item.to_string()),
                    ],
                ));
            }
            if !catalog_statements.is_empty() {
                writer
                    .execute("navigation-catalog-projection", catalog_statements)
                    .await?;
            }
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub include_archived: bool,
    #[serde(default)]
    pub query_execution_id: Option<String>,
    #[serde(default)]
    pub parent_execution_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ResolveRequest {
    pub source_kind: String,
    pub source_id: String,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub conversation_id: Option<String>,
    #[serde(default)]
    pub generation_id: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
}

fn execution_scope_matches(
    execution_project: Option<&str>,
    execution_parent: Option<&str>,
    requested_project: Option<&str>,
    requested_parent: Option<&str>,
) -> bool {
    execution_project == requested_project && execution_parent == requested_parent
}

fn postgres_flag_enabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| {
        matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    })
}

fn postgres_navigation_enabled() -> bool {
    postgres_flag_enabled("CRAI_POSTGRES_KNOWLEDGE_WRITES")
}

fn postgres_user_reads_enabled() -> bool {
    // Once User writes are routed to PostgreSQL, reads must follow the same
    // authority even if the older explicit read switch was not set.
    postgres_flag_enabled("CRAI_POSTGRES_USER_READS")
        || postgres_flag_enabled("CRAI_POSTGRES_USER_WRITES")
}

fn postgres_evidence_reads_enabled() -> bool {
    postgres_flag_enabled("CRAI_POSTGRES_EVIDENCE_WRITES")
}

fn source_enabled(request: &SearchRequest, source: &str) -> bool {
    request.sources.is_empty()
        || request
            .sources
            .iter()
            .any(|item| item == source || item == "all")
}

fn like_pattern(query: &str) -> String {
    format!("%{}%", query.to_lowercase())
}

pub(crate) fn navigation_query_terms(query: &str) -> Vec<String> {
    // Preserve insertion priority: complete tokens are more discriminative than
    // character n-grams, and earlier query tokens carry the user's first intent.
    fn push_term(
        terms: &mut Vec<String>,
        seen: &mut std::collections::HashSet<String>,
        term: String,
    ) {
        if term.chars().count() > 1 && terms.len() < 32 && seen.insert(term.clone()) {
            terms.push(term);
        }
    }

    let mut terms = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for token in query.split_whitespace() {
        let normalized = token
            .chars()
            .filter(|character| character.is_alphanumeric())
            .collect::<String>()
            .to_lowercase();
        push_term(&mut terms, &mut seen, normalized.clone());

        // Korean technical queries are often written without whitespace between
        // morphemes. Add bounded character n-grams without evicting full tokens.
        let characters = normalized.chars().collect::<Vec<_>>();
        if characters.iter().any(|character| {
            matches!(*character as u32, 0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F)
        }) {
            for width in 2..=4.min(characters.len()) {
                for start in 0..=characters.len() - width {
                    if terms.len() >= 32 {
                        break;
                    }
                    push_term(
                        &mut terms,
                        &mut seen,
                        characters[start..start + width].iter().collect(),
                    );
                }
            }
        }
        if terms.len() >= 32 {
            break;
        }
    }
    terms
}

pub(crate) fn ordered_navigation_terms(queries: &[&str]) -> Vec<String> {
    // Preserve query order across translated/original query variants. Sorting
    // before truncation can evict later complete tokens and makes candidate
    // discovery depend on lexical order rather than user intent.
    let mut terms = Vec::new();
    let mut seen_terms = std::collections::HashSet::new();
    for term in queries
        .iter()
        .flat_map(|query| navigation_query_terms(query))
    {
        if seen_terms.insert(term.clone()) {
            terms.push(term);
            if terms.len() >= 64 {
                break;
            }
        }
    }
    terms
}

fn rank_hit(query: &str, hit: &Value) -> f64 {
    let query = query.to_lowercase();
    let title = hit
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let snippet = hit
        .get("snippet")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let source_path = hit
        .get("source_path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let category = hit
        .get("category")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let mut score = hit.get("score").and_then(Value::as_f64).unwrap_or(0.0);
    score += hit
        .get("confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .clamp(0.0, 1.0)
        * 1.5;
    if title == query {
        score += 8.0;
    } else if !title.is_empty() && title.contains(&query) {
        score += 5.0;
    }
    if !snippet.is_empty() && snippet.contains(&query) {
        score += 2.0;
    }
    if !source_path.is_empty() && source_path.contains(&query) {
        score += 1.5;
    }
    if !category.is_empty() && category.contains(&query) {
        score += 0.5;
    }
    let tokens = query
        .split_whitespace()
        .filter(|token| token.len() > 1)
        .collect::<Vec<_>>();
    if !tokens.is_empty() {
        let searchable = format!("{title} {snippet} {source_path} {category}");
        let matched = tokens
            .iter()
            .filter(|token| searchable.contains(*token))
            .count();
        score += (matched as f64 / tokens.len() as f64) * 2.0;
    }
    match hit.get("source_kind").and_then(Value::as_str).unwrap_or("") {
        "knowledge_chunk" => score += 0.5,
        "workspace_file" => score += 0.4,
        "agent_run" => score += 0.2,
        _ => {}
    }
    score
}

/// Search the SQLite Item catalog first, then inspect only those selected
/// Item artifacts. No corpus-wide BM25/FTS index or aggregate Chunk scan is
/// involved in interactive retrieval.
pub async fn search_knowledge_chunk_refs(
    pool: &SqlitePool,
    _knowledge_root: &std::path::Path,
    queries: Vec<String>,
    category: Option<String>,
    limit: usize,
) -> Result<Vec<crate::retriever::RankedChunkRef>, String> {
    let terms = ordered_navigation_terms(&queries.iter().map(String::as_str).collect::<Vec<_>>());
    if terms.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }

    // Chunk candidates are resolved entirely through the compact term index.
    // Chunk payloads are loaded later through the validated offset sidecar.
    let mut sql = String::from(
        "SELECT t.document_id,t.chunk_index,COUNT(DISTINCT t.term) AS matched_terms
         FROM navigation_knowledge_chunk_terms t
         JOIN navigation_source_catalog c
           ON c.source_kind='knowledge_item'
          AND c.namespace=t.generation_id
          AND c.native_id=t.document_id
         WHERE t.term IN (",
    );
    for index in 0..terms.len() {
        if index > 0 {
            sql.push(',');
        }
        sql.push('?');
    }
    sql.push(')');
    if category
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        sql.push_str(
            " AND EXISTS (
            SELECT 1 FROM navigation_knowledge_categories k
            WHERE k.generation_id=t.generation_id
              AND k.document_id=t.document_id AND k.category=?
        )",
        );
    }
    sql.push_str(
        " GROUP BY t.generation_id,t.document_id,t.chunk_index
          ORDER BY matched_terms DESC,t.document_id,t.chunk_index LIMIT ?",
    );
    let mut statement = sqlx::query(&sql);
    for term in &terms {
        statement = statement.bind(term);
    }
    if let Some(category) = category.as_deref().filter(|value| !value.trim().is_empty()) {
        statement = statement.bind(category.trim());
    }
    let rows = statement
        .bind(limit.min(MAX_LIMIT) as i64)
        .fetch_all(pool)
        .await
        .map_err(|error| format!("Knowledge Chunk term lookup failed: {error}"))?;

    let mut results = Vec::with_capacity(rows.len());
    for row in rows {
        let document_id: String = row
            .try_get("document_id")
            .map_err(|error| error.to_string())?;
        let chunk_index: i64 = row
            .try_get("chunk_index")
            .map_err(|error| error.to_string())?;
        let matched_terms: i64 = row
            .try_get("matched_terms")
            .map_err(|error| error.to_string())?;
        if chunk_index < 0
            || document_id.len() != 64
            || !document_id.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            continue;
        }
        let chunk_id = format!("{document_id}:{chunk_index}");
        let score = matched_terms as f64 / terms.len() as f64;
        results.push(crate::retriever::RankedChunkRef { chunk_id, score });
    }
    Ok(results)
}

fn parse_knowledge_chunk_reference(chunk_id: &str) -> Option<(String, usize)> {
    let (document_id, chunk_index) = chunk_id.rsplit_once(':')?;
    if document_id.len() != 64 || !document_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some((document_id.to_string(), chunk_index.parse().ok()?))
}

fn load_generation_chunks_by_indices(
    knowledge_root: &std::path::Path,
    generation_id: &str,
    document_id: &str,
    requested: &std::collections::BTreeSet<usize>,
    expected_chunk_count: usize,
    max_source_bytes: usize,
) -> Result<std::collections::BTreeMap<usize, Value>, String> {
    if requested.is_empty() {
        return Ok(std::collections::BTreeMap::new());
    }
    let generation_suffix = generation_id
        .strip_prefix("generation-")
        .ok_or_else(|| "invalid generation_id".to_string())?;
    if generation_suffix.len() != 64
        || !generation_suffix
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("invalid generation_id".into());
    }
    if document_id.len() != 64 || !document_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid document namespace".into());
    }

    let artifact_path = knowledge_root
        .join("Generations")
        .join(generation_id)
        .join("documents")
        .join(format!("{document_id}.jsonl"));
    let offsets_path = artifact_path.with_extension("offsets");
    let mut artifact = fs::File::open(&artifact_path)
        .map_err(|error| format!("Knowledge Item artifact open failed: {error}"))?;
    let mut found = std::collections::BTreeMap::new();

    // New generations have an O(1) Chunk index -> byte offset sidecar.
    // Older generations remain readable through the bounded sequential fallback.
    let offset_file = fs::File::open(&offsets_path).ok();
    let highest_requested = *requested
        .iter()
        .next_back()
        .expect("non-empty requested set");
    let artifact_len = artifact
        .metadata()
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let valid_offsets = offset_file
        .as_ref()
        .and_then(|file| file.metadata().ok())
        .is_some_and(|metadata| {
            metadata.len() % 8 == 0
                && metadata.len() / 8 == expected_chunk_count as u64
                && metadata.len() / 8 > highest_requested as u64
                && artifact_len > 0
        });
    if valid_offsets {
        use std::io::{Read, Seek, SeekFrom};
        let mut offsets_file = offset_file.expect("validated offset file");
        let offset_count = offsets_file
            .metadata()
            .map(|metadata| metadata.len() / 8)
            .unwrap_or(0);
        let mut line = Vec::with_capacity(8192);
        for index in requested {
            if *index as u64 >= offset_count {
                continue;
            }
            offsets_file
                .seek(SeekFrom::Start((*index as u64).saturating_mul(8)))
                .map_err(|error| format!("Chunk offset lookup failed: {error}"))?;
            let mut encoded_offset = [0u8; 8];
            offsets_file
                .read_exact(&mut encoded_offset)
                .map_err(|error| format!("Chunk offset read failed: {error}"))?;
            let offset = u64::from_le_bytes(encoded_offset);
            if offset >= artifact_len {
                return Err("Knowledge Chunk offset is outside the artifact".into());
            }
            if *index > 0 {
                offsets_file
                    .seek(SeekFrom::Start(((*index as u64) - 1).saturating_mul(8)))
                    .map_err(|error| format!("Previous Chunk offset lookup failed: {error}"))?;
                let mut previous_encoded = [0u8; 8];
                offsets_file
                    .read_exact(&mut previous_encoded)
                    .map_err(|error| format!("Previous Chunk offset read failed: {error}"))?;
                let previous = u64::from_le_bytes(previous_encoded);
                if offset <= previous {
                    return Err("Knowledge Chunk offsets are not strictly increasing".into());
                }
            }
            artifact
                .seek(SeekFrom::Start(offset))
                .map_err(|error| format!("Chunk artifact seek failed: {error}"))?;
            line.clear();
            let bytes_read = BufReader::new(&mut artifact)
                .read_until(b'\n', &mut line)
                .map_err(|error| format!("Knowledge Item Chunk read failed: {error}"))?;
            if bytes_read == 0
                || bytes_read > max_source_bytes.min(MAX_CHUNK_LOCATOR_BYTES as usize)
            {
                return Err("Knowledge Chunk exceeds the bounded read budget".into());
            }
            let chunk: Value = serde_json::from_slice(&line)
                .map_err(|error| format!("Knowledge Chunk JSON parse failed: {error}"))?;
            let expected_chunk_id = format!("{document_id}:{index}");
            if chunk.get("chunk_id").and_then(Value::as_str) != Some(expected_chunk_id.as_str())
                || chunk.get("document_id").and_then(Value::as_str) != Some(document_id)
                || chunk.get("chunk_index").and_then(Value::as_u64) != Some(*index as u64)
            {
                return Err("Knowledge Chunk Item/index identity mismatch".into());
            }
            found.insert(*index, chunk);
        }
        return Ok(found);
    }

    let mut reader = BufReader::new(artifact);
    let mut line = Vec::with_capacity(8192);
    let last = *requested
        .iter()
        .next_back()
        .expect("non-empty requested set");
    for current_index in 0..=last {
        line.clear();
        let bytes_read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("Knowledge Item Chunk read failed: {error}"))?;
        if bytes_read == 0 {
            break;
        }
        if !requested.contains(&current_index) {
            continue;
        }
        if bytes_read > max_source_bytes.min(MAX_CHUNK_LOCATOR_BYTES as usize) {
            return Err("Knowledge Chunk exceeds the bounded read budget".into());
        }
        let chunk: Value = serde_json::from_slice(&line)
            .map_err(|error| format!("Knowledge Chunk JSON parse failed: {error}"))?;
        let expected_chunk_id = format!("{document_id}:{current_index}");
        if chunk.get("chunk_id").and_then(Value::as_str) != Some(expected_chunk_id.as_str())
            || chunk.get("document_id").and_then(Value::as_str) != Some(document_id)
            || chunk.get("chunk_index").and_then(Value::as_u64) != Some(current_index as u64)
        {
            return Err("Knowledge Chunk Item/index identity mismatch".into());
        }
        found.insert(current_index, chunk);
    }
    Ok(found)
}

pub async fn load_knowledge_chunk_batch_bounded(
    pool: &SqlitePool,
    knowledge_root: &std::path::Path,
    refs: &[crate::retriever::RankedChunkRef],
    max_source_bytes: usize,
) -> Result<Vec<crate::retriever::RetrievedChunk>, String> {
    let mut document_ids = refs
        .iter()
        .filter_map(|reference| parse_knowledge_chunk_reference(&reference.chunk_id))
        .map(|(document_id, _)| document_id)
        .collect::<Vec<_>>();
    document_ids.sort();
    document_ids.dedup();

    // Resolve Item locators in bounded batches rather than one SQLite query per
    // Chunk reference. Keep the number of bind parameters below SQLite limits.
    let mut selected = Vec::with_capacity(refs.len());
    if !document_ids.is_empty() {
        const MAX_CATALOG_LOOKUP_IDS: usize = 900;
        let mut catalog = std::collections::HashMap::<String, (String, Value)>::new();

        for batch in document_ids.chunks(MAX_CATALOG_LOOKUP_IDS) {
            let placeholders = std::iter::repeat_n("?", batch.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT native_id,namespace,metadata_json FROM navigation_source_catalog
                 WHERE source_kind='knowledge_item' AND native_id IN ({placeholders})
                 AND updated_at=(SELECT MAX(latest.updated_at) FROM navigation_source_catalog latest
                     WHERE latest.source_kind='knowledge_item'
                       AND latest.native_id=navigation_source_catalog.native_id)"
            );
            let mut query = sqlx::query(&sql);
            for document_id in batch {
                query = query.bind(document_id);
            }
            for row in query
                .fetch_all(pool)
                .await
                .map_err(|error| error.to_string())?
            {
                let document_id: String = row
                    .try_get("native_id")
                    .map_err(|error| error.to_string())?;
                let generation_id: String = row
                    .try_get("namespace")
                    .map_err(|error| error.to_string())?;
                let metadata_raw: String = row
                    .try_get("metadata_json")
                    .map_err(|error| error.to_string())?;
                let metadata: Value = serde_json::from_str(&metadata_raw)
                    .map_err(|error| format!("Knowledge Item metadata is invalid: {error}"))?;
                catalog.insert(document_id, (generation_id, metadata));
            }
        }

        for reference in refs {
            let Some((document_id, chunk_index)) =
                parse_knowledge_chunk_reference(&reference.chunk_id)
            else {
                continue;
            };
            let Some((generation_id, metadata)) = catalog.get(&document_id) else {
                continue;
            };
            let expected_artifact = format!("documents/{document_id}.jsonl");
            if metadata.get("artifact").and_then(Value::as_str) != Some(expected_artifact.as_str())
            {
                continue;
            }
            let chunk_count = metadata
                .get("chunk_count")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            if chunk_index >= chunk_count {
                continue;
            }
            selected.push((
                reference.clone(),
                document_id,
                generation_id.clone(),
                chunk_index,
                chunk_count,
            ));
        }
    }

    let root = knowledge_root.to_path_buf();
    let reference_count = refs.len();
    tokio::task::spawn_blocking(move || {
        // Group references by immutable Item artifact so each JSONL file is
        // opened and scanned only once for the requested Chunk positions.
        let mut groups = std::collections::BTreeMap::<
            (String, String),
            Vec<(usize, usize, crate::retriever::RankedChunkRef)>,
        >::new();
        for (reference, document_id, generation_id, chunk_index, chunk_count) in selected {
            groups
                .entry((generation_id, document_id))
                .or_default()
                .push((chunk_index, chunk_count, reference));
        }

        let mut chunks = Vec::with_capacity(reference_count);
        for ((generation_id, document_id), mut references) in groups {
            references.sort_by_key(|(chunk_index, _, _)| *chunk_index);
            let indices = references
                .iter()
                .map(|(chunk_index, _, _)| *chunk_index)
                .collect::<std::collections::BTreeSet<_>>();
            let expected_chunk_count = references.first().map(|(_, count, _)| *count).unwrap_or(0);
            let values = load_generation_chunks_by_indices(
                &root,
                &generation_id,
                &document_id,
                &indices,
                expected_chunk_count,
                max_source_bytes,
            )?;

            for (chunk_index, _, reference) in references {
                let Some(value) = values.get(&chunk_index) else {
                    continue;
                };
                let content = value
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                chunks.push(crate::retriever::RetrievedChunk {
                    chunk_id: reference.chunk_id,
                    document_id: document_id.clone(),
                    source_path: value
                        .get("source_path")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    extension: value
                        .get("extension")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    category: value
                        .get("category")
                        .and_then(Value::as_str)
                        .unwrap_or("General")
                        .to_string(),
                    subcategory: value
                        .get("subcategory")
                        .and_then(Value::as_str)
                        .unwrap_or("Unclassified")
                        .to_string(),
                    source_size_bytes: value
                        .get("source_size_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(content.len() as u64),
                    chunk_index: value
                        .get("chunk_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize,
                    content,
                    score: reference.score,
                    generation_id: Some(generation_id.clone()),
                    source_sha256: value
                        .get("source_sha256")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                });
            }
        }
        Ok::<_, String>(chunks)
    })
    .await
    .map_err(|error| format!("Chunk batch reader task failed: {error}"))?
}

pub async fn load_knowledge_chunk_batch_bounded_postgres(
    pool: &sqlx::PgPool,
    knowledge_root: &std::path::Path,
    refs: &[crate::retriever::RankedChunkRef],
    max_source_bytes: usize,
) -> Result<Vec<crate::retriever::RetrievedChunk>, String> {
    let mut document_ids = refs.iter()
        .filter_map(|reference| parse_knowledge_chunk_reference(&reference.chunk_id))
        .map(|(document_id, _)| document_id)
        .collect::<Vec<_>>();
    document_ids.sort();
    document_ids.dedup();

    let mut selected = Vec::with_capacity(refs.len());
    if !document_ids.is_empty() {
        let rows = sqlx::query(
            "SELECT native_id,namespace,metadata_json
             FROM agent.navigation_source_catalog
             WHERE source_kind='knowledge_item' AND native_id=ANY($1)",
        )
        .bind(&document_ids)
        .fetch_all(pool).await
        .map_err(|error| format!("PostgreSQL Knowledge Item locator lookup failed: {error}"))?;
        let mut catalog = std::collections::HashMap::<String,(String,Value)>::new();
        for row in rows {
            let document_id: String = row.try_get("native_id").map_err(|e|e.to_string())?;
            let generation_id: String = row.try_get("namespace").map_err(|e|e.to_string())?;
            let metadata: Value = row.try_get("metadata_json").map_err(|e|e.to_string())?;
            catalog.insert(document_id,(generation_id,metadata));
        }
        for reference in refs {
            let Some((document_id,chunk_index))=parse_knowledge_chunk_reference(&reference.chunk_id) else { continue; };
            let Some((generation_id,metadata))=catalog.get(&document_id) else { continue; };
            let expected_artifact=format!("documents/{document_id}.jsonl");
            if metadata.get("artifact").and_then(Value::as_str)!=Some(expected_artifact.as_str()) { continue; }
            let chunk_count=metadata.get("chunk_count").and_then(Value::as_u64).unwrap_or(0) as usize;
            if chunk_index>=chunk_count { continue; }
            selected.push((reference.clone(),document_id,generation_id.clone(),chunk_index,chunk_count));
        }
    }

    let root=knowledge_root.to_path_buf();
    let reference_count=refs.len();
    tokio::task::spawn_blocking(move || {
        let mut groups=std::collections::BTreeMap::<
            (String,String),
            Vec<(usize,usize,crate::retriever::RankedChunkRef)>
        >::new();
        for (reference,document_id,generation_id,chunk_index,chunk_count) in selected {
            groups.entry((generation_id,document_id)).or_default()
                .push((chunk_index,chunk_count,reference));
        }
        let mut chunks=Vec::with_capacity(reference_count);
        for ((generation_id,document_id),mut references) in groups {
            references.sort_by_key(|(chunk_index,_,_)|*chunk_index);
            let indices=references.iter().map(|(chunk_index,_,_)|*chunk_index)
                .collect::<std::collections::BTreeSet<_>>();
            let expected_chunk_count=references.first().map(|(_,count,_)|*count).unwrap_or(0);
            let values=load_generation_chunks_by_indices(
                &root,&generation_id,&document_id,&indices,expected_chunk_count,max_source_bytes
            )?;
            for (chunk_index,_,reference) in references {
                let Some(value)=values.get(&chunk_index) else { continue; };
                let content=value.get("content").and_then(Value::as_str).unwrap_or_default().to_string();
                chunks.push(crate::retriever::RetrievedChunk {
                    chunk_id:reference.chunk_id,
                    document_id:document_id.clone(),
                    source_path:value.get("source_path").and_then(Value::as_str).unwrap_or_default().to_string(),
                    extension:value.get("extension").and_then(Value::as_str).unwrap_or_default().to_string(),
                    category:value.get("category").and_then(Value::as_str).unwrap_or("General").to_string(),
                    subcategory:value.get("subcategory").and_then(Value::as_str).unwrap_or("Unclassified").to_string(),
                    source_size_bytes:value.get("source_size_bytes").and_then(Value::as_u64).unwrap_or(content.len() as u64),
                    chunk_index:value.get("chunk_index").and_then(Value::as_u64).unwrap_or(0) as usize,
                    content,
                    score:reference.score,
                    generation_id:Some(generation_id.clone()),
                    source_sha256:value.get("source_sha256").and_then(Value::as_str).map(str::to_owned),
                });
            }
        }
        Ok::<_,String>(chunks)
    }).await.map_err(|error|format!("PostgreSQL Chunk batch reader task failed: {error}"))?
}

pub async fn search_knowledge_chunk_refs_for_state(
    state: &crate::AppState,
    queries: Vec<String>,
    category: Option<String>,
    limit: usize,
) -> Result<Vec<crate::retriever::RankedChunkRef>, String> {
    if postgres_navigation_enabled() {
        let pool = &state.postgres.as_ref()
            .ok_or_else(|| "PostgreSQL Navigation storage is enabled but unavailable".to_string())?.agent;
        crate::postgres::pg_search_knowledge_chunk_refs(pool, queries, category, limit).await
    } else {
        search_knowledge_chunk_refs(&state.agent_db, &state.knowledge_root, queries, category, limit).await
    }
}

pub async fn load_knowledge_chunk_batch_for_state(
    state: &crate::AppState,
    refs: &[crate::retriever::RankedChunkRef],
    max_source_bytes: usize,
) -> Result<Vec<crate::retriever::RetrievedChunk>, String> {
    if postgres_navigation_enabled() {
        let pool = &state.postgres.as_ref()
            .ok_or_else(|| "PostgreSQL Navigation storage is enabled but unavailable".to_string())?.agent;
        load_knowledge_chunk_batch_bounded_postgres(
            pool, &state.knowledge_root, refs, max_source_bytes,
        ).await
    } else {
        load_knowledge_chunk_batch_bounded(
            &state.agent_db, &state.knowledge_root, refs, max_source_bytes,
        ).await
    }
}

pub async fn search_for_agent(
    state: Arc<AppState>,
    request: SearchRequest,
) -> Result<Value, String> {
    match search(State(state), Json(request)).await {
        Ok(Json(value)) => Ok(value),
        Err((_, Json(value))) => Err(value
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("Navigation search failed")
            .to_string()),
    }
}

pub async fn search(
    State(state): State<Arc<AppState>>,
    Json(request): Json<SearchRequest>,
) -> ApiResult {
    let query = request.query.trim();
    if query.is_empty() || query.len() > MAX_QUERY_BYTES {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "query must contain 1..512 UTF-8 bytes",
        ));
    }
    if request
        .project_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty() || id.len() > 128)
    {
        return Err(error(StatusCode::BAD_REQUEST, "invalid project_id"));
    }
    if request
        .category
        .as_deref()
        .is_some_and(|category| category.trim().is_empty() || category.len() > 256)
    {
        return Err(error(StatusCode::BAD_REQUEST, "invalid category"));
    }
    if let Some(project_id) = request.project_id.as_deref() {
        crate::agent_control::require_permission(&state, project_id, "workspace.read", "project")
            .await?;
    }
    if let Some(query_execution_id) = request.query_execution_id.as_deref() {
        let postgres_evidence_enabled = postgres_evidence_reads_enabled();
        let (execution_project,execution_parent):(Option<String>,Option<String>)=if postgres_evidence_enabled {
            let pool=&state.postgres.as_ref().ok_or_else(||error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Evidence storage is enabled but unavailable"
            ))?.evidence;
            let row=sqlx::query(
                "SELECT project_id,parent_execution_id FROM evidence.query_executions WHERE id=$1"
            ).bind(query_execution_id).fetch_optional(pool).await
                .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
                .ok_or_else(||error(StatusCode::BAD_REQUEST,"query_execution_id does not exist"))?;
            (row.try_get("project_id").map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?,
             row.try_get("parent_execution_id").map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?)
        }else{
            let row=sqlx::query(
                "SELECT project_id,parent_execution_id FROM query_executions WHERE id=?"
            ).bind(query_execution_id).fetch_optional(&state.user_db).await
                .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
                .ok_or_else(||error(StatusCode::BAD_REQUEST,"query_execution_id does not exist"))?;
            (row.try_get("project_id").unwrap_or(None),row.try_get("parent_execution_id").unwrap_or(None))
        };
        if !execution_scope_matches(
            execution_project.as_deref(),
            execution_parent.as_deref(),
            request.project_id.as_deref(),
            request.parent_execution_id.as_deref(),
        ) {
            return Err(error(
                StatusCode::FORBIDDEN,
                "Navigation execution context does not match QueryExecution scope",
            ));
        }
    }
    let limit = request.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let pattern = like_pattern(query);
    let mut hits = Vec::<Value>::new();
    let mut searched = Vec::<String>::new();

    // User history remains owned by User DB. Project scoping is enforced in SQL.
    if source_enabled(&request, "conversation") {
        let postgres_user_reads = postgres_user_reads_enabled();
        if postgres_user_reads {
            let pool = &state.postgres.as_ref().ok_or_else(|| error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL User storage is enabled but unavailable",
            ))?.user;
            let rows = sqlx::query(
                "SELECT m.id AS message_id,m.conversation_id,m.role,m.content,
                        to_char(m.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                        c.title,c.project_id
                 FROM user_domain.messages m
                 JOIN user_domain.conversations c ON c.id=m.conversation_id
                 WHERE lower(m.content) LIKE $1
                   AND ($2::TEXT IS NULL OR c.project_id=$2)
                   AND ($3::BOOLEAN OR NOT c.is_archived)
                 ORDER BY m.created_at DESC,m.id DESC LIMIT $4",
            )
            .bind(&pattern)
            .bind(request.project_id.as_deref())
            .bind(request.include_archived)
            .bind(limit as i64)
            .fetch_all(pool).await.map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            searched.push("conversation".into());
            for row in rows {
                let content: String = row.try_get("content").unwrap_or_default();
                let conversation_id: String = row.try_get("conversation_id").unwrap_or_default();
                hits.push(json!({
                    "source_kind":"conversation",
                    "source_id":row.try_get::<String,_>("message_id").unwrap_or_default(),
                    "namespace":conversation_id,
                    "project_id":row.try_get::<Option<String>,_>("project_id").unwrap_or(None),
                    "title":row.try_get::<String,_>("title").unwrap_or_default(),
                    "role":row.try_get::<String,_>("role").unwrap_or_default(),
                    "created_at":row.try_get::<String,_>("created_at").unwrap_or_default(),
                    "snippet":content.chars().take(1200).collect::<String>(),
                    "locator":{"conversation_id":conversation_id}
                }));
            }
        } else {
            let rows = sqlx::query(
                "SELECT m.id AS message_id,m.conversation_id,m.role,m.content,m.created_at,c.title,c.project_id
                 FROM messages m JOIN conversations c ON c.id=m.conversation_id
                 WHERE lower(m.content) LIKE ? AND (? IS NULL OR c.project_id=?)
                   AND (?=1 OR c.is_archived=0)
                 ORDER BY m.created_at DESC LIMIT ?",
            )
            .bind(&pattern)
            .bind(request.project_id.as_deref())
            .bind(request.project_id.as_deref())
            .bind(request.include_archived as i64)
            .bind(limit as i64)
            .fetch_all(&state.user_db).await.map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            searched.push("conversation".into());
            for row in rows {
                let content: String = row.try_get("content").unwrap_or_default();
                let conversation_id: String = row.try_get("conversation_id").unwrap_or_default();
                hits.push(json!({
                    "source_kind":"conversation", "source_id":row.try_get::<String,_>("message_id").unwrap_or_default(),
                    "namespace":conversation_id,
                    "project_id":row.try_get::<Option<String>,_>("project_id").unwrap_or(None),
                    "title":row.try_get::<String,_>("title").unwrap_or_default(),
                    "role":row.try_get::<String,_>("role").unwrap_or_default(),
                    "created_at":row.try_get::<String,_>("created_at").unwrap_or_default(),
                    "snippet":content.chars().take(1200).collect::<String>(),
                    "locator":{"conversation_id":conversation_id}
                }));
            }
        }
    }

    if request.project_id.is_some() && source_enabled(&request, "agent_run") {
        let rows=if postgres_navigation_enabled() {
            let pool=&state.postgres.as_ref().ok_or_else(||error(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Agent storage is unavailable"))?.agent;
            sqlx::query("SELECT id,project_id,status,request_text,final_answer,started_at_unix FROM agent.agent_runs WHERE (lower(request_text) LIKE $1 OR lower(final_answer) LIKE $1) AND project_id=$2 ORDER BY updated_at_unix DESC LIMIT $3")
                .bind(&pattern).bind(request.project_id.as_deref().unwrap_or_default()).bind(limit as i64)
                .fetch_all(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        } else {
            sqlx::query("SELECT r.id,r.project_id,r.status,r.request_text,r.final_answer,r.started_at_unix FROM agent_runs r WHERE (lower(r.request_text) LIKE ? OR lower(r.final_answer) LIKE ?) AND r.project_id=? ORDER BY r.updated_at_unix DESC LIMIT ?")
                .bind(&pattern).bind(&pattern).bind(request.project_id.as_deref().unwrap_or_default()).bind(limit as i64)
                .fetch_all(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        };
        searched.push("agent_run".into());
        for row in rows {
            let request_text:String=row.try_get("request_text").unwrap_or_default();
            let answer:String=row.try_get("final_answer").unwrap_or_default();
            let snippet=if request_text.to_lowercase().contains(&query.to_lowercase()){request_text}else{answer};
            hits.push(json!({"source_kind":"agent_run","source_id":row.try_get::<String,_>("id").unwrap_or_default(),"project_id":row.try_get::<String,_>("project_id").unwrap_or_default(),"title":"","status":row.try_get::<String,_>("status").unwrap_or_default(),"created_at_unix":row.try_get::<i64,_>("started_at_unix").unwrap_or_default(),"snippet":snippet.chars().take(1200).collect::<String>()}));
        }
    }

    if source_enabled(&request, "cognitive_memory") {
        let rows = if postgres_navigation_enabled() {
            let pool=&state.postgres.as_ref().ok_or_else(||error(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Memory storage is unavailable"))?.agent;
            sqlx::query("SELECT id,tier,category,confidence,content_json,updated_at_unix FROM agent.cognitive_memory_nodes WHERE lower(content_json::text) LIKE $1 ORDER BY confidence DESC,updated_at_unix DESC LIMIT $2")
                .bind(&pattern).bind(limit as i64).fetch_all(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        } else {
            sqlx::query("SELECT n.id,n.tier,n.category,n.confidence,n.content_json,n.updated_at_unix FROM cognitive_memory_nodes n WHERE lower(n.content_json) LIKE ? ORDER BY n.confidence DESC,n.updated_at_unix DESC LIMIT ?")
                .bind(&pattern).bind(limit as i64).fetch_all(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        };
        searched.push("cognitive_memory".into());
        for row in rows {
            let content=if postgres_navigation_enabled() { row.try_get::<Value,_>("content_json").map(|v|v.to_string()).unwrap_or_default() } else { row.try_get::<String,_>("content_json").unwrap_or_default() };
            hits.push(json!({"source_kind":"cognitive_memory","source_id":row.try_get::<String,_>("id").unwrap_or_default(),"tier":row.try_get::<String,_>("tier").unwrap_or_default(),"category":row.try_get::<String,_>("category").unwrap_or_default(),"confidence":row.try_get::<f64,_>("confidence").unwrap_or(0.0),"updated_at_unix":row.try_get::<i64,_>("updated_at_unix").unwrap_or_default(),"snippet":content.chars().take(1200).collect::<String>()}));
        }
    }

    if source_enabled(&request, "project") {
        let rows=if postgres_navigation_enabled() {
            let pool=&state.postgres.as_ref().ok_or_else(||error(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Project catalog is unavailable"))?.agent;
            sqlx::query("SELECT id,name,description,root_path FROM agent.projects WHERE ($1::TEXT IS NULL OR id=$1) AND (lower(name) LIKE $2 OR lower(COALESCE(description,'')) LIKE $2) ORDER BY updated_at DESC LIMIT $3")
                .bind(request.project_id.as_deref()).bind(&pattern).bind(limit as i64)
                .fetch_all(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        } else {
            sqlx::query("SELECT id,name,description,root_path FROM projects WHERE id=? AND (lower(name) LIKE ? OR lower(COALESCE(description,'')) LIKE ?) ORDER BY updated_at DESC LIMIT ?")
                .bind(request.project_id.as_deref()).bind(&pattern).bind(&pattern).bind(limit as i64)
                .fetch_all(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        };
        searched.push("project".into());
        for row in rows {
            let id:String=row.try_get("id").unwrap_or_default();
            let name:String=row.try_get("name").unwrap_or_default();
            let description:Option<String>=row.try_get("description").unwrap_or(None);
            hits.push(json!({"source_kind":"project","source_id":id,"namespace":"","project_id":id,"title":name,"snippet":description.unwrap_or_default(),"root_path":row.try_get::<Option<String>,_>("root_path").unwrap_or(None)}));
        }
    }

    if source_enabled(&request, "knowledge_item") {
        let rows=if postgres_navigation_enabled() {
            let pool=&state.postgres.as_ref().ok_or_else(||error(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Navigation catalog is unavailable"))?.agent;
            sqlx::query("SELECT namespace,native_id,display_label,metadata_json FROM agent.navigation_source_catalog WHERE source_kind='knowledge_item' AND (lower(display_label) LIKE $1 OR lower(metadata_json->>'source_path') LIKE $1) ORDER BY updated_at DESC LIMIT $2")
                .bind(&pattern).bind(limit as i64).fetch_all(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        } else {
            sqlx::query("SELECT namespace,native_id,display_label,metadata_json FROM navigation_source_catalog WHERE source_kind='knowledge_item' AND (lower(display_label) LIKE ? OR lower(json_extract(metadata_json,'$.source_path')) LIKE ?) ORDER BY updated_at DESC LIMIT ?")
                .bind(&pattern).bind(&pattern).bind(limit as i64).fetch_all(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        };
        searched.push("knowledge_item".into());
        for row in rows {
            let metadata=if postgres_navigation_enabled(){row.try_get::<Value,_>("metadata_json").unwrap_or(Value::Null)}else{let raw:String=row.try_get("metadata_json").unwrap_or_default();serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null)};
            let namespace:String=row.try_get("namespace").unwrap_or_default();
            hits.push(json!({"source_kind":"knowledge_item","source_id":row.try_get::<String,_>("native_id").unwrap_or_default(),"namespace":namespace,"generation_id":namespace,"title":row.try_get::<String,_>("display_label").unwrap_or_default(),"source_path":metadata.get("source_path"),"snippet":metadata.get("source_path")}));
        }
    }

    if source_enabled(&request, "knowledge") {
        let ranked = if postgres_navigation_enabled() {
            let pool = &state.postgres.as_ref().ok_or_else(||error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Navigation storage is unavailable",
            ))?.agent;
            crate::postgres::pg_search_knowledge_chunk_refs(
                pool, vec![query.to_string()], request.category.clone(), limit,
            ).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        } else {
            search_knowledge_chunk_refs(
                &state.agent_db, &state.knowledge_root, vec![query.to_string()],
                request.category.clone(), limit,
            ).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        };
        searched.push("knowledge".into());
        for reference in ranked {
            let Some((document_id, chunk_index)) =
                parse_knowledge_chunk_reference(&reference.chunk_id)
            else {
                continue;
            };
            let (generation_id, source_path) = if postgres_navigation_enabled() {
                let pool = &state.postgres.as_ref().ok_or_else(||error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "PostgreSQL Navigation storage is unavailable",
                ))?.agent;
                let row = sqlx::query(
                    "SELECT namespace,display_label FROM agent.navigation_source_catalog
                     WHERE source_kind='knowledge_item' AND native_id=$1
                     ORDER BY updated_at DESC LIMIT 1",
                ).bind(&document_id).fetch_optional(pool).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                let Some(row)=row else { continue; };
                (row.try_get::<String,_>("namespace").unwrap_or_default(),
                 row.try_get::<String,_>("display_label").unwrap_or_default())
            } else {
                let row = sqlx::query(
                    "SELECT namespace,display_label FROM navigation_source_catalog
                     WHERE source_kind='knowledge_item' AND native_id=?
                     ORDER BY updated_at DESC LIMIT 1",
                ).bind(&document_id).fetch_optional(&state.agent_db).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                let Some(row)=row else { continue; };
                (row.try_get::<String,_>("namespace").unwrap_or_default(),
                 row.try_get::<String,_>("display_label").unwrap_or_default())
            };
            hits.push(json!({
                "source_kind":"knowledge_chunk",
                "source_id":reference.chunk_id,
                "namespace":document_id,
                "generation_id":generation_id,
                "source_path":source_path,
                "chunk_index":chunk_index,
                "score":reference.score,
                "locator":{
                    "artifact":format!("documents/{document_id}.jsonl"),
                    "generation_id":generation_id,
                    "document_id":document_id,
                    "chunk_index":chunk_index
                },
                "snippet":source_path
            }));
        }
    }

    if request.project_id.is_some() && source_enabled(&request, "workspace") {
        if postgres_navigation_enabled() {
            let pool = &state.postgres.as_ref().ok_or_else(|| error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Workspace storage is unavailable",
            ))?.agent;
            let latest_scan: Option<String> = sqlx::query_scalar(
                "SELECT id FROM agent.workspace_scan_runs
                 WHERE project_id=$1 AND persistence_status='complete'
                 ORDER BY scanned_at_unix DESC,id DESC LIMIT 1",
            )
            .bind(request.project_id.as_deref().unwrap_or(""))
            .fetch_optional(pool).await.map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            if let Some(scan_id) = latest_scan {
                let rows = sqlx::query(
                    "SELECT path,language,analysis_json FROM agent.workspace_semantic_files
                     WHERE scan_id=$1 AND lower(COALESCE(analysis_json::text,'')) LIKE $2
                     ORDER BY path LIMIT $3",
                )
                .bind(&scan_id).bind(&pattern).bind(limit as i64)
                .fetch_all(pool).await.map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                searched.push("workspace".into());
                for row in rows {
                    let analysis: Value = row.try_get("analysis_json").unwrap_or(Value::Null);
                    let analysis_text = analysis.to_string();
                    hits.push(json!({
                        "source_kind":"workspace_file",
                        "source_id":row.try_get::<String,_>("path").unwrap_or_default(),
                        "namespace":scan_id,
                        "language":row.try_get::<String,_>("language").unwrap_or_default(),
                        "snippet":analysis_text.chars().take(1200).collect::<String>(),
                        "locator":{"scan_id":scan_id}
                    }));
                }
            }
        } else {
            let latest_scan: Option<String> = sqlx::query_scalar(
                "SELECT id FROM workspace_scan_runs WHERE project_id=? AND persistence_status='complete' ORDER BY scanned_at_unix DESC LIMIT 1"
            )
            .bind(request.project_id.as_deref().unwrap_or(""))
            .fetch_optional(&state.agent_db).await.map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            if let Some(scan_id) = latest_scan {
                let rows = sqlx::query(
                    "SELECT path,language,analysis_json FROM workspace_semantic_files
                     WHERE scan_id=? AND lower(analysis_json) LIKE ?
                     ORDER BY path LIMIT ?",
                )
                .bind(&scan_id).bind(&pattern).bind(limit as i64)
                .fetch_all(&state.agent_db).await.map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                searched.push("workspace".into());
                for row in rows {
                    let analysis: String = row.try_get("analysis_json").unwrap_or_default();
                    hits.push(json!({
                        "source_kind":"workspace_file",
                        "source_id":row.try_get::<String,_>("path").unwrap_or_default(),
                        "namespace":scan_id,
                        "language":row.try_get::<String,_>("language").unwrap_or_default(),
                        "snippet":analysis.chars().take(1200).collect::<String>(),
                        "locator":{"scan_id":scan_id}
                    }));
                }
            }
        }
    }

    if request.project_id.is_some() && source_enabled(&request, "workspace_symbol") {
        let project_id = request.project_id.as_deref().unwrap_or_default();
        let symbol_result = crate::agent_execution::search_project_symbols(
            state.clone(),
            project_id.to_string(),
            query.to_string(),
            limit,
        )
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let scan_id = symbol_result
            .get("scan_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let items = symbol_result
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        searched.push("workspace_symbol".into());
        for item in items {
            let path = item.get("path").and_then(Value::as_str).unwrap_or_default();
            let symbol_id = item
                .get("qualified_name")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if symbol_id.is_empty() {
                continue;
            }
            hits.push(json!({
                "source_kind":"workspace_symbol",
                "source_id":symbol_id,
                "namespace":format!("{scan_id}|{path}"),
                "project_id":project_id,
                "title":symbol_id,
                "source_path":path,
                "language":item.get("language"),
                "snippet":item,
                "score":item.get("relevance_score")
            }));
        }
    }

    let search_assets = source_enabled(&request, "asset");
    let search_asset_artifacts = search_assets || source_enabled(&request, "asset_artifact");
    let search_asset_research = search_assets || source_enabled(&request, "asset_research");
    if request.project_id.is_some()
        && (search_assets || search_asset_artifacts || search_asset_research)
    {
        if postgres_navigation_enabled() {
            let pool = &state.postgres.as_ref().ok_or_else(||error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Asset storage is unavailable",
            ))?.agent;
            if search_assets {
                let rows = sqlx::query(
                    "SELECT j.id,j.asset_project_id,j.job_type,j.title,j.brief,j.status,j.result_json,
                            p.target_project_id
                     FROM agent.asset_jobs j JOIN agent.asset_projects p ON p.id=j.asset_project_id
                     WHERE (lower(j.title) LIKE $1 OR lower(j.brief) LIKE $1 OR lower(COALESCE(j.result_json::text,'')) LIKE $1)
                       AND ($2::TEXT IS NULL OR p.target_project_id=$2)
                     ORDER BY j.updated_at_unix DESC LIMIT $3",
                ).bind(&pattern).bind(request.project_id.as_deref()).bind(limit as i64)
                 .fetch_all(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                searched.push("asset".into());
                for row in rows {
                    let brief:String=row.try_get("brief").unwrap_or_default();
                    let result:Option<Value>=row.try_get("result_json").unwrap_or(None);
                    let result_text=result.map(|value|value.to_string()).unwrap_or_default();
                    let snippet=if brief.to_lowercase().contains(&query.to_lowercase()){brief}else{result_text};
                    hits.push(json!({
                        "source_kind":"asset_job",
                        "source_id":row.try_get::<String,_>("id").unwrap_or_default(),
                        "namespace":row.try_get::<String,_>("asset_project_id").unwrap_or_default(),
                        "project_id":row.try_get::<Option<String>,_>("target_project_id").unwrap_or(None),
                        "job_type":row.try_get::<String,_>("job_type").unwrap_or_default(),
                        "title":row.try_get::<String,_>("title").unwrap_or_default(),
                        "status":row.try_get::<String,_>("status").unwrap_or_default(),
                        "snippet":snippet.chars().take(1200).collect::<String>()
                    }));
                }
            }
            if search_asset_artifacts {
                let rows=sqlx::query(
                    "SELECT a.id,a.asset_project_id,a.job_id,a.filename,a.content_type,a.size_bytes,p.target_project_id
                     FROM agent.asset_artifacts a JOIN agent.asset_projects p ON p.id=a.asset_project_id
                     WHERE (lower(a.filename) LIKE $1 OR lower(a.content_type) LIKE $1)
                       AND ($2::TEXT IS NULL OR p.target_project_id=$2)
                     ORDER BY a.created_at_unix DESC LIMIT $3",
                ).bind(&pattern).bind(request.project_id.as_deref()).bind(limit as i64)
                 .fetch_all(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                for row in rows {
                    hits.push(json!({
                        "source_kind":"asset_artifact",
                        "source_id":row.try_get::<String,_>("id").unwrap_or_default(),
                        "namespace":row.try_get::<String,_>("asset_project_id").unwrap_or_default(),
                        "project_id":row.try_get::<Option<String>,_>("target_project_id").unwrap_or(None),
                        "job_id":row.try_get::<String,_>("job_id").unwrap_or_default(),
                        "title":row.try_get::<String,_>("filename").unwrap_or_default(),
                        "content_type":row.try_get::<String,_>("content_type").unwrap_or_default(),
                        "size_bytes":row.try_get::<i64,_>("size_bytes").unwrap_or_default()
                    }));
                }
            }
            if search_asset_research {
                let rows=sqlx::query(
                    "SELECT r.id,r.asset_project_id,r.query,r.status,r.error,r.created_at_unix,p.target_project_id
                     FROM agent.asset_research_jobs r JOIN agent.asset_projects p ON p.id=r.asset_project_id
                     WHERE lower(r.query) LIKE $1 AND ($2::TEXT IS NULL OR p.target_project_id=$2)
                     ORDER BY r.created_at_unix DESC LIMIT $3",
                ).bind(&pattern).bind(request.project_id.as_deref()).bind(limit as i64)
                 .fetch_all(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                searched.push("asset_research".into());
                for row in rows {
                    hits.push(json!({
                        "source_kind":"asset_research_job",
                        "source_id":row.try_get::<String,_>("id").unwrap_or_default(),
                        "namespace":row.try_get::<String,_>("asset_project_id").unwrap_or_default(),
                        "project_id":row.try_get::<Option<String>,_>("target_project_id").unwrap_or(None),
                        "query":row.try_get::<String,_>("query").unwrap_or_default(),
                        "status":row.try_get::<String,_>("status").unwrap_or_default(),
                        "error":row.try_get::<Option<String>,_>("error").unwrap_or(None),
                        "created_at_unix":row.try_get::<i64,_>("created_at_unix").unwrap_or_default()
                    }));
                }
            }
        } else {
            if search_assets {
                let rows = sqlx::query(
                    "SELECT j.id,j.asset_project_id,j.job_type,j.title,j.brief,j.status,j.result_json,
                            p.target_project_id
                     FROM asset_jobs j JOIN asset_projects p ON p.id=j.asset_project_id
                     WHERE (lower(j.title) LIKE ? OR lower(j.brief) LIKE ? OR lower(COALESCE(j.result_json,'')) LIKE ?)
                       AND (? IS NULL OR p.target_project_id=?)
                     ORDER BY j.updated_at_unix DESC LIMIT ?",
                )
                .bind(&pattern).bind(&pattern).bind(&pattern)
                .bind(request.project_id.as_deref()).bind(request.project_id.as_deref())
                .bind(limit as i64).fetch_all(&state.agent_db).await
                .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                searched.push("asset".into());
                for row in rows {
                    let brief:String=row.try_get("brief").unwrap_or_default();
                    let result:Option<String>=row.try_get("result_json").unwrap_or(None);
                    let snippet=if brief.to_lowercase().contains(&query.to_lowercase()){brief}else{result.unwrap_or_default()};
                    hits.push(json!({
                        "source_kind":"asset_job",
                        "source_id":row.try_get::<String,_>("id").unwrap_or_default(),
                        "namespace":row.try_get::<String,_>("asset_project_id").unwrap_or_default(),
                        "project_id":row.try_get::<Option<String>,_>("target_project_id").unwrap_or(None),
                        "job_type":row.try_get::<String,_>("job_type").unwrap_or_default(),
                        "title":row.try_get::<String,_>("title").unwrap_or_default(),
                        "status":row.try_get::<String,_>("status").unwrap_or_default(),
                        "snippet":snippet.chars().take(1200).collect::<String>()
                    }));
                }
            }
            if search_asset_artifacts {
                let rows=sqlx::query(
                    "SELECT a.id,a.asset_project_id,a.job_id,a.filename,a.content_type,a.size_bytes,p.target_project_id
                     FROM asset_artifacts a JOIN asset_projects p ON p.id=a.asset_project_id
                     WHERE (lower(a.filename) LIKE ? OR lower(a.content_type) LIKE ?)
                       AND (? IS NULL OR p.target_project_id=?)
                     ORDER BY a.created_at_unix DESC LIMIT ?",
                ).bind(&pattern).bind(&pattern).bind(request.project_id.as_deref())
                 .bind(request.project_id.as_deref()).bind(limit as i64).fetch_all(&state.agent_db).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                for row in rows {
                    hits.push(json!({
                        "source_kind":"asset_artifact",
                        "source_id":row.try_get::<String,_>("id").unwrap_or_default(),
                        "namespace":row.try_get::<String,_>("asset_project_id").unwrap_or_default(),
                        "project_id":row.try_get::<Option<String>,_>("target_project_id").unwrap_or(None),
                        "job_id":row.try_get::<String,_>("job_id").unwrap_or_default(),
                        "title":row.try_get::<String,_>("filename").unwrap_or_default(),
                        "content_type":row.try_get::<String,_>("content_type").unwrap_or_default(),
                        "size_bytes":row.try_get::<i64,_>("size_bytes").unwrap_or_default()
                    }));
                }
            }
            if search_asset_research {
                let rows=sqlx::query(
                    "SELECT r.id,r.asset_project_id,r.query,r.status,r.error,r.created_at_unix,p.target_project_id
                     FROM asset_research_jobs r JOIN asset_projects p ON p.id=r.asset_project_id
                     WHERE lower(r.query) LIKE ? AND (? IS NULL OR p.target_project_id=?)
                     ORDER BY r.created_at_unix DESC LIMIT ?",
                ).bind(&pattern).bind(request.project_id.as_deref()).bind(request.project_id.as_deref())
                 .bind(limit as i64).fetch_all(&state.agent_db).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                searched.push("asset_research".into());
                for row in rows {
                    hits.push(json!({
                        "source_kind":"asset_research_job",
                        "source_id":row.try_get::<String,_>("id").unwrap_or_default(),
                        "namespace":row.try_get::<String,_>("asset_project_id").unwrap_or_default(),
                        "project_id":row.try_get::<Option<String>,_>("target_project_id").unwrap_or(None),
                        "query":row.try_get::<String,_>("query").unwrap_or_default(),
                        "status":row.try_get::<String,_>("status").unwrap_or_default(),
                        "error":row.try_get::<Option<String>,_>("error").unwrap_or(None),
                        "created_at_unix":row.try_get::<i64,_>("created_at_unix").unwrap_or_default()
                    }));
                }
            }
        }
    }

    if source_enabled(&request, "archive")
        && request.project_id.is_none()
        && (request.include_archived || hits.len() < 2)
    {
        let archive_hits = crate::cold_archive::search_archives(
            state.user_db.clone(),
            state.archive_root.clone(),
            query.to_string(),
            8,
            Some(&state.user_writer),
        )
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        searched.push("archive".into());
        for hit in archive_hits.into_iter().take(limit) {
            hits.push(json!({
                "source_kind":"archive_message",
                "source_id":hit.message_id,
                "namespace":hit.archive_id,
                "conversation_id":hit.conversation_id,
                "title":hit.conversation_title,
                "role":hit.role,
                "created_at":hit.created_at,
                "score":hit.score,
                "snippet":hit.content.chars().take(1200).collect::<String>()
            }));
        }
    }

    // Rank all adapters together instead of returning results in adapter iteration order.
    for hit in &mut hits {
        let relevance_score = rank_hit(query, hit);
        if let Some(object) = hit.as_object_mut() {
            object.insert("relevance_score".into(), json!(relevance_score));
        }
    }
    hits.sort_by(|left, right| {
        right
            .get("relevance_score")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .total_cmp(
                &left
                    .get("relevance_score")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            )
            .then_with(|| {
                left.get("source_kind")
                    .and_then(Value::as_str)
                    .cmp(&right.get("source_kind").and_then(Value::as_str))
            })
            .then_with(|| {
                left.get("source_id")
                    .and_then(Value::as_str)
                    .cmp(&right.get("source_id").and_then(Value::as_str))
            })
    });
    hits.truncate(limit);

    // Catalog references are metadata only; source content is never copied here.
    let trace_id = Uuid::new_v4().to_string();
    let refs = Value::Array(hits.iter().map(|hit| json!({
        "source_kind":hit["source_kind"], "source_id":hit["source_id"], "namespace":hit["namespace"]
    })).collect());
    let strategy = json!({
        "searched_sources":searched,
        "archive_policy": if request.include_archived {"explicitly_enabled"} else {"active_only"},
        "knowledge_chunks":"hybrid_bm25_ann_adapter", "workspace":"latest_semantic_scan_adapter", "asset":"asset_job_catalog", "archive":"cold_archive_search_when_explicit",
        "ranking":"unified_relevance_and_source_confidence_v2",
        "query_execution_id":request.query_execution_id,
        "parent_execution_id":request.parent_execution_id
    });
    record_trace_queued(
        &state.agent_writer,
        if std::env::var("CRAI_POSTGRES_KNOWLEDGE_WRITES").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on")) {
            state.postgres.as_ref().map(|p| &p.agent)
        } else { None },
        &trace_id,
        query,
        request.project_id.as_deref(),
        &strategy,
        &refs,
    )
    .await
    .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut working_memory_stored = 0usize;
    if let Some(query_execution_id) = request.query_execution_id.as_deref() {
        let postgres_user_writes = postgres_user_reads_enabled();
        let active: bool = if postgres_user_writes {
            let pool = &state.postgres.as_ref().ok_or_else(||error(
                StatusCode::SERVICE_UNAVAILABLE,
                "PostgreSQL Working Memory storage is enabled but unavailable",
            ))?.user;
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM user_domain.working_memory_entries WHERE run_id=$1)")
                .bind(query_execution_id).fetch_one(pool).await
                .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        } else {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM working_memory_entries WHERE run_id=?)")
                .bind(query_execution_id).fetch_one(&state.user_db).await
                .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
        };
        if active {
            let evidence = hits
                .iter()
                .map(|hit| {
                    let source_kind = hit
                        .get("source_kind")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string();
                    let source_id = hit
                        .get("source_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let content = hit
                        .get("snippet")
                        .and_then(Value::as_str)
                        .or_else(|| hit.get("title").and_then(Value::as_str))
                        .unwrap_or_default()
                        .to_string();
                    let metadata = json!({
                        "trace_id":trace_id,
                        "namespace":hit.get("namespace"),
                        "project_id":hit.get("project_id"),
                        "generation_id":hit.get("generation_id"),
                        "source_path":hit.get("source_path"),
                        "relevance_score":hit.get("relevance_score"),
                        "score":hit.get("score")
                    });
                    crate::memory_lifecycle::RetrievalMemoryItem {
                        source_kind,
                        source_id,
                        content,
                        metadata,
                    }
                })
                .collect::<Vec<_>>();
            working_memory_stored = crate::memory_lifecycle::store_retrieval_items_queued(
                &state.user_writer,
                state.postgres.as_ref().map(|pools| &pools.user),
                query_execution_id.to_string(),
                evidence,
            )
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        }
    }

    if let Some(execution_id) = request.query_execution_id.as_deref() {
        let evidence_records = hits
            .iter()
            .filter_map(|hit| {
                let source_kind = hit.get("source_kind").and_then(Value::as_str)?;
                let source_id = hit.get("source_id").and_then(Value::as_str)?;
                if source_id.is_empty() {
                    return None;
                }
                let title = hit
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(source_kind);
                let content = hit
                    .get("snippet")
                    .and_then(Value::as_str)
                    .or_else(|| hit.get("title").and_then(Value::as_str))
                    .unwrap_or_default();
                Some(json!({
                    "record_kind": "retrieval_evidence",
                    "title": title,
                    "content": content,
                    "source_id": source_id,
                    "project_id": hit.get("project_id"),
                    "metadata": {
                        "trace_id": trace_id,
                        "source_kind": source_kind,
                        "namespace": hit.get("namespace"),
                        "generation_id": hit.get("generation_id"),
                        "source_path": hit.get("source_path"),
                        "relevance_score": hit.get("relevance_score"),
                        "score": hit.get("score")
                    }
                }))
            })
            .collect::<Vec<_>>();
        let relationships = evidence_records
            .iter()
            .map(|record| {
                json!({
                    "record_kind": "evidence_relationship",
                    "title": "Navigation trace references evidence",
                    "content": format!(
                        "{} -> {}:{}",
                        trace_id,
                        record.get("metadata")
                            .and_then(|metadata| metadata.get("source_kind"))
                            .and_then(Value::as_str)
                            .unwrap_or("unknown"),
                        record.get("source_id").and_then(Value::as_str).unwrap_or("")
                    ),
                    "source_id": trace_id,
                    "project_id": request.project_id,
                    "metadata": {
                        "trace_id": trace_id,
                        "target_source_id": record.get("source_id"),
                        "target_source_kind": record
                            .get("metadata")
                            .and_then(|metadata| metadata.get("source_kind")),
                        "relationship": "retrieved_by"
                    }
                })
            })
            .collect::<Vec<_>>();
        if !evidence_records.is_empty() {
            if let Err(error) = state
                .workspace_manager
                .index_for_execution(
                    crate::cognitive_workspace::WorkspaceIndex::Evidence,
                    execution_id,
                    evidence_records,
                )
                .await
            {
                eprintln!("Navigation evidence workspace staging skipped: {error}");
            }
        }
        if !relationships.is_empty() {
            if let Err(error) = state
                .workspace_manager
                .index_for_execution(
                    crate::cognitive_workspace::WorkspaceIndex::Relationships,
                    execution_id,
                    relationships,
                )
                .await
            {
                eprintln!("Navigation relationship workspace staging skipped: {error}");
            }
        }
    }

    Ok(Json(json!({
        "trace_id":trace_id,
        "query_execution_id":request.query_execution_id,
        "working_memory_stored":working_memory_stored,
        "query":query,
        "project_id":request.project_id,
        "count":hits.len(),
        "searched_sources":searched,
        "strategy":strategy,
        "results":hits
    })))
}

fn load_generation_chunk_by_index(
    knowledge_root: &std::path::Path,
    generation_id: &str,
    document_id: &str,
    chunk_index: usize,
    max_source_bytes: usize,
) -> Result<Option<Value>, String> {
    let generation_suffix = generation_id
        .strip_prefix("generation-")
        .ok_or_else(|| "invalid generation_id".to_string())?;
    if generation_suffix.len() != 64
        || !generation_suffix
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("invalid generation_id".into());
    }
    if document_id.len() != 64 || !document_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid document namespace".into());
    }

    // The caller must resolve the Item through the SQLite catalog first; its
    // generation and artifact fields are the authority for this bounded read.
    // Avoid reopening/parsing the full Generation manifest for every Chunk.
    let generation_dir = knowledge_root.join("Generations").join(generation_id);
    let artifact_path = generation_dir
        .join("documents")
        .join(format!("{document_id}.jsonl"));
    let file = fs::File::open(&artifact_path)
        .map_err(|error| format!("Knowledge Item artifact open failed: {error}"))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::with_capacity(8192);
    for current_index in 0..=chunk_index {
        line.clear();
        let bytes_read = reader
            .read_until(b'\n', &mut line)
            .map_err(|error| format!("Knowledge Item Chunk read failed: {error}"))?;
        if bytes_read == 0 {
            // A missing line is an absent Chunk, not a corrupt artifact.
            // The SQLite Item metadata bounds valid indices before batch loading.
            return Ok(None);
        }
        if bytes_read > max_source_bytes.min(MAX_CHUNK_LOCATOR_BYTES as usize) {
            return Err("Knowledge Chunk exceeds the bounded read budget".into());
        }
        if current_index != chunk_index {
            continue;
        }
        let chunk: Value = serde_json::from_slice(&line)
            .map_err(|error| format!("Knowledge Chunk JSON parse failed: {error}"))?;
        let expected_chunk_id = format!("{document_id}:{chunk_index}");
        if chunk.get("chunk_id").and_then(Value::as_str) != Some(expected_chunk_id.as_str())
            || chunk.get("document_id").and_then(Value::as_str) != Some(document_id)
            || chunk.get("chunk_index").and_then(Value::as_u64) != Some(chunk_index as u64)
        {
            return Err("Knowledge Chunk Item/index identity mismatch".into());
        }
        return Ok(Some(chunk));
    }
    Ok(None)
}

pub async fn resolve(
    State(state): State<Arc<AppState>>,
    Query(request): Query<ResolveRequest>,
) -> ApiResult {
    if request.source_id.trim().is_empty() || request.source_id.len() > 256 {
        return Err(error(StatusCode::BAD_REQUEST, "invalid source_id"));
    }
    if request
        .project_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty() || id.len() > 128)
    {
        return Err(error(StatusCode::BAD_REQUEST, "invalid project_id"));
    }
    if let Some(project_id) = request.project_id.as_deref() {
        crate::agent_control::require_permission(&state, project_id, "workspace.read", "project")
            .await?;
    }
    if request.source_kind == "project" {
        if request
            .project_id
            .as_deref()
            .is_some_and(|project_id| project_id != request.source_id)
        {
            return Err(error(
                StatusCode::FORBIDDEN,
                "Project resolution scope does not match source_id",
            ));
        }
        crate::agent_control::require_permission(
            &state,
            &request.source_id,
            "workspace.read",
            "project",
        )
        .await?;
    }
    if matches!(
        request.source_kind.as_str(),
        "agent_run"
            | "workspace_file"
            | "workspace_symbol"
            | "asset_job"
            | "asset_artifact"
            | "asset_research_job"
    ) && request.project_id.is_none()
    {
        return Err(error(
            StatusCode::BAD_REQUEST,
            "project-scoped source resolution requires project_id",
        ));
    }

    // User-domain ownership is independent of the Navigation/Knowledge
    // routing switch. Resolve conversations from PostgreSQL whenever User
    // reads or writes have moved, even while other Navigation domains remain
    // on their existing routing configuration.
    if request.source_kind == "conversation" && postgres_user_reads_enabled() {
        let pool = &state.postgres.as_ref().ok_or_else(|| error(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL User storage is enabled but unavailable",
        ))?.user;
        let row = sqlx::query(
            "SELECT m.id,m.conversation_id,m.role,m.content,
                    to_char(m.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                    c.project_id,c.title
             FROM user_domain.messages m
             JOIN user_domain.conversations c ON c.id=m.conversation_id
             WHERE m.id=$1 AND ($2::TEXT IS NULL OR c.project_id=$2)",
        )
        .bind(&request.source_id)
        .bind(request.project_id.as_deref())
        .fetch_optional(pool)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        return row.map(|r| Json(json!({
            "source_kind":"conversation","source_id":r.get::<String,_>("id"),
            "conversation_id":r.get::<String,_>("conversation_id"),
            "project_id":r.get::<Option<String>,_>("project_id"),
            "title":r.get::<String,_>("title"),"role":r.get::<String,_>("role"),
            "content":r.get::<String,_>("content"),"created_at":r.get::<String,_>("created_at")
        }))).ok_or_else(|| error(StatusCode::NOT_FOUND,"source reference not found in requested scope"));
    }

    let postgres_navigation = std::env::var("CRAI_POSTGRES_KNOWLEDGE_WRITES").is_ok_and(|value| {
        matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
    });
    if postgres_navigation {
        let pools=state.postgres.as_ref().ok_or_else(||error(
            StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Navigation storage is unavailable"
        ))?;
        let resolved=match request.source_kind.as_str() {
            "project" => {
                let row=sqlx::query(
                    "SELECT id,name,description,root_path,created_at,updated_at
                     FROM agent.projects WHERE id=$1"
                ).bind(&request.source_id).fetch_optional(&pools.agent).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"project","source_id":r.get::<String,_>("id"),
                    "name":r.get::<String,_>("name"),"description":r.get::<Option<String>,_>("description"),
                    "root_path":r.get::<Option<String>,_>("root_path"),
                    "created_at":r.get::<String,_>("created_at"),"updated_at":r.get::<String,_>("updated_at")
                }))
            }
            "asset_project" => {
                let row=sqlx::query(
                    "SELECT id,name,description,target_project_id FROM agent.asset_projects
                     WHERE id=$1 AND ($2::TEXT IS NULL OR target_project_id=$2)"
                ).bind(&request.source_id).bind(request.project_id.as_deref())
                 .fetch_optional(&pools.agent).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"asset_project","source_id":r.get::<String,_>("id"),
                    "name":r.get::<String,_>("name"),"description":r.get::<Option<String>,_>("description"),
                    "project_id":r.get::<Option<String>,_>("target_project_id")
                }))
            }
            "asset_job" => {
                let row=sqlx::query(
                    "SELECT j.id,j.asset_project_id,j.agent_id,j.job_type,j.title,j.brief,
                            j.parameters_json,j.status,j.priority,j.parent_job_id,j.revision_number,
                            j.result_json,j.created_at_unix,j.updated_at_unix,p.target_project_id
                     FROM agent.asset_jobs j JOIN agent.asset_projects p ON p.id=j.asset_project_id
                     WHERE j.id=$1 AND ($2::TEXT IS NULL OR p.target_project_id=$2)"
                ).bind(&request.source_id).bind(request.project_id.as_deref())
                 .fetch_optional(&pools.agent).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"asset_job","source_id":r.get::<String,_>("id"),
                    "asset_project_id":r.get::<String,_>("asset_project_id"),
                    "project_id":r.get::<Option<String>,_>("target_project_id"),
                    "agent_id":r.get::<Option<String>,_>("agent_id"),"job_type":r.get::<String,_>("job_type"),
                    "title":r.get::<String,_>("title"),"brief":r.get::<String,_>("brief"),
                    "parameters":r.get::<Value,_>("parameters_json"),"status":r.get::<String,_>("status"),
                    "priority":r.get::<i32,_>("priority"),"parent_job_id":r.get::<Option<String>,_>("parent_job_id"),
                    "revision_number":r.get::<i32,_>("revision_number"),"result":r.get::<Option<Value>,_>("result_json"),
                    "created_at_unix":r.get::<i64,_>("created_at_unix"),"updated_at_unix":r.get::<i64,_>("updated_at_unix")
                }))
            }
            "asset_artifact" => {
                let row=sqlx::query(
                    "SELECT a.id,a.asset_project_id,a.job_id,a.filename,a.content_type,a.size_bytes,
                            a.sha256,a.storage_path,a.created_at_unix,p.target_project_id
                     FROM agent.asset_artifacts a JOIN agent.asset_projects p ON p.id=a.asset_project_id
                     WHERE a.id=$1 AND ($2::TEXT IS NULL OR p.target_project_id=$2)"
                ).bind(&request.source_id).bind(request.project_id.as_deref())
                 .fetch_optional(&pools.agent).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"asset_artifact","source_id":r.get::<String,_>("id"),
                    "asset_project_id":r.get::<String,_>("asset_project_id"),
                    "project_id":r.get::<Option<String>,_>("target_project_id"),
                    "job_id":r.get::<String,_>("job_id"),"filename":r.get::<String,_>("filename"),
                    "content_type":r.get::<String,_>("content_type"),"size_bytes":r.get::<i64,_>("size_bytes"),
                    "sha256":r.get::<String,_>("sha256"),"storage_path":r.get::<String,_>("storage_path"),
                    "created_at_unix":r.get::<i64,_>("created_at_unix")
                }))
            }
            "asset_research_job" => {
                let row=sqlx::query(
                    "SELECT r.id,r.asset_project_id,r.query,r.status,r.error,r.created_at_unix,
                            r.started_at_unix,r.completed_at_unix,r.updated_at_unix,p.target_project_id
                     FROM agent.asset_research_jobs r JOIN agent.asset_projects p ON p.id=r.asset_project_id
                     WHERE r.id=$1 AND ($2::TEXT IS NULL OR p.target_project_id=$2)"
                ).bind(&request.source_id).bind(request.project_id.as_deref())
                 .fetch_optional(&pools.agent).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"asset_research_job","source_id":r.get::<String,_>("id"),
                    "asset_project_id":r.get::<String,_>("asset_project_id"),
                    "project_id":r.get::<Option<String>,_>("target_project_id"),
                    "query":r.get::<String,_>("query"),"status":r.get::<String,_>("status"),
                    "error":r.get::<Option<String>,_>("error"),
                    "created_at_unix":r.get::<i64,_>("created_at_unix"),
                    "started_at_unix":r.get::<Option<i64>,_>("started_at_unix"),
                    "completed_at_unix":r.get::<Option<i64>,_>("completed_at_unix"),
                    "updated_at_unix":r.get::<i64,_>("updated_at_unix")
                }))
            }
            "cognitive_memory" => {
                let row=sqlx::query(
                    "SELECT id,tier,category,confidence,content_json,updated_at_unix
                     FROM agent.cognitive_memory_nodes WHERE id=$1"
                ).bind(&request.source_id).fetch_optional(&pools.agent).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"cognitive_memory","source_id":r.get::<String,_>("id"),
                    "tier":r.get::<String,_>("tier"),"category":r.get::<String,_>("category"),
                    "confidence":r.get::<f64,_>("confidence"),"content":r.get::<Value,_>("content_json"),
                    "updated_at_unix":r.get::<i64,_>("updated_at_unix")
                }))
            }
            "workspace_file" => {
                let row=sqlx::query(
                    "SELECT f.path,f.language,f.analysis_json,s.project_id,s.root_path,s.scanned_at_unix
                     FROM agent.workspace_semantic_files f
                     JOIN agent.workspace_scan_runs s ON s.id=f.scan_id
                     WHERE f.scan_id=$1 AND f.path=$2 AND s.persistence_status='complete'
                       AND ($3::TEXT IS NULL OR s.project_id=$3)"
                ).bind(request.namespace.as_deref().unwrap_or(""))
                 .bind(&request.source_id).bind(request.project_id.as_deref())
                 .fetch_optional(&pools.agent).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"workspace_file","source_id":r.get::<String,_>("path"),
                    "scan_id":request.namespace,"project_id":r.get::<String,_>("project_id"),
                    "root_path":r.get::<String,_>("root_path"),"language":r.get::<String,_>("language"),
                    "analysis":r.get::<Option<Value>,_>("analysis_json"),
                    "scanned_at_unix":r.get::<i64,_>("scanned_at_unix")
                }))
            }
            "workspace_symbol" => {
                let Some((scan_id,path))=request.namespace.as_deref().and_then(|value|value.split_once('|'))
                else { return Err(error(StatusCode::BAD_REQUEST,"workspace_symbol resolution requires namespace=scan_id|path")); };
                let row=sqlx::query(
                    "SELECT f.analysis_json,s.project_id
                     FROM agent.workspace_semantic_files f
                     JOIN agent.workspace_scan_runs s ON s.id=f.scan_id
                     WHERE f.scan_id=$1 AND f.path=$2 AND s.persistence_status='complete'
                       AND ($3::TEXT IS NULL OR s.project_id=$3)"
                ).bind(scan_id).bind(path).bind(request.project_id.as_deref())
                 .fetch_optional(&pools.agent).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.and_then(|r|{
                    let analysis=r.try_get::<Option<Value>,_>("analysis_json").ok().flatten()?;
                    let symbol=analysis.get("symbols")?.as_array()?.iter().find(|symbol|
                        symbol.get("qualified_name").or_else(||symbol.get("name")).and_then(Value::as_str)==Some(request.source_id.as_str())
                    )?.clone();
                    Some(json!({
                        "source_kind":"workspace_symbol","source_id":request.source_id,
                        "namespace":request.namespace,"project_id":r.get::<String,_>("project_id"),
                        "path":path,"symbol":symbol
                    }))
                })
            }
            "conversation" => {
                let row=sqlx::query(
                    "SELECT m.id,m.conversation_id,m.role,m.content,
                            to_char(m.created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS created_at,
                            c.project_id,c.title
                     FROM user_domain.messages m
                     JOIN user_domain.conversations c ON c.id=m.conversation_id
                     WHERE m.id=$1 AND ($2::TEXT IS NULL OR c.project_id=$2)"
                ).bind(&request.source_id).bind(request.project_id.as_deref())
                 .fetch_optional(&pools.user).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"conversation","source_id":r.get::<String,_>("id"),
                    "conversation_id":r.get::<String,_>("conversation_id"),
                    "project_id":r.get::<Option<String>,_>("project_id"),
                    "title":r.get::<String,_>("title"),"role":r.get::<String,_>("role"),
                    "content":r.get::<String,_>("content"),"created_at":r.get::<String,_>("created_at")
                }))
            }
            "agent_run" => {
                let row=sqlx::query(
                    "SELECT id,project_id,status,request_text,final_answer,actions_json,result_json
                     FROM agent.agent_runs
                     WHERE id=$1 AND ($2::TEXT IS NULL OR project_id=$2)"
                ).bind(&request.source_id).bind(request.project_id.as_deref())
                 .fetch_optional(&pools.agent).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({
                    "source_kind":"agent_run","source_id":r.get::<String,_>("id"),
                    "project_id":r.get::<String,_>("project_id"),"status":r.get::<String,_>("status"),
                    "request_text":r.get::<String,_>("request_text"),"final_answer":r.get::<String,_>("final_answer"),
                    "actions":r.get::<Value,_>("actions_json"),"result":r.get::<Value,_>("result_json")
                }))
            }
            "knowledge_item" => {
                let generation_id=request.namespace.as_deref().or(request.generation_id.as_deref())
                    .ok_or_else(||error(StatusCode::BAD_REQUEST,"knowledge_item resolution requires namespace=generation_id"))?;
                let row=sqlx::query(
                    "SELECT metadata_json FROM agent.navigation_source_catalog
                     WHERE source_kind='knowledge_item' AND native_id=$1 AND namespace=$2"
                ).bind(&request.source_id).bind(generation_id)
                 .fetch_optional(&pools.agent).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                let Some(row)=row else { return Err(error(StatusCode::NOT_FOUND,"Knowledge Item is not in the PostgreSQL Navigation catalog")); };
                let metadata:Value=row.get("metadata_json");
                let manifest_path=state.knowledge_root.join("Generations").join(generation_id).join("manifest.json");
                let manifest:Value=serde_json::from_slice(&fs::read(&manifest_path)
                    .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?)
                    .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                let document=manifest.get("documents").and_then(|v|v.get(&request.source_id))
                    .ok_or_else(||error(StatusCode::NOT_FOUND,"Knowledge Item is absent from the active generation manifest"))?;
                let expected=format!("documents/{}.jsonl",request.source_id);
                if metadata.get("artifact").and_then(Value::as_str)!=Some(expected.as_str()) {
                    return Err(error(StatusCode::CONFLICT,"Knowledge Item artifact locator mismatch"));
                }
                Some(json!({"source_kind":"knowledge_item","source_id":request.source_id,
                    "namespace":generation_id,"generation_id":generation_id,"document":document}))
            }
            "knowledge_chunk" => {
                let (Some(document_id),Some(generation_id))=(request.namespace.as_deref(),request.generation_id.as_deref())
                else { return Err(error(StatusCode::BAD_REQUEST,"knowledge_chunk resolution requires namespace=document_id and generation_id")); };
                let Some((resolved_document_id,chunk_index))=parse_knowledge_chunk_reference(&request.source_id)
                else { return Err(error(StatusCode::BAD_REQUEST,"invalid Knowledge Chunk ID")); };
                if resolved_document_id!=document_id {
                    return Err(error(StatusCode::CONFLICT,"Knowledge Chunk ID does not belong to the requested Item"));
                }
                let row=sqlx::query(
                    "SELECT metadata_json FROM agent.navigation_source_catalog
                     WHERE source_kind='knowledge_item' AND native_id=$1 AND namespace=$2"
                ).bind(document_id).bind(generation_id).fetch_optional(&pools.agent).await
                 .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
                 .ok_or_else(||error(StatusCode::NOT_FOUND,"Knowledge Item is not in the PostgreSQL Navigation catalog"))?;
                let metadata:Value=row.get("metadata_json");
                let expected=format!("documents/{document_id}.jsonl");
                if metadata.get("artifact").and_then(Value::as_str)!=Some(expected.as_str()) {
                    return Err(error(StatusCode::CONFLICT,"Knowledge Item artifact locator mismatch"));
                }
                let chunk_count=metadata.get("chunk_count").and_then(Value::as_u64).unwrap_or(0) as usize;
                if chunk_index>=chunk_count { return Err(error(StatusCode::NOT_FOUND,"Knowledge Chunk index is outside the Item")); }
                load_generation_chunk_by_index(&state.knowledge_root,generation_id,document_id,chunk_index,MAX_CHUNK_LOCATOR_BYTES as usize)
                    .map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?
                    .map(|chunk|json!({"source_kind":"knowledge_chunk","source_id":request.source_id,
                        "namespace":document_id,"generation_id":generation_id,"source_path":chunk.get("source_path"),
                        "extension":chunk.get("extension"),"chunk_index":chunk.get("chunk_index"),
                        "content":chunk.get("content"),"chunk":chunk}))
            }
            _ => return Err(error(StatusCode::SERVICE_UNAVAILABLE,
                format!("PostgreSQL Navigation resolver is not implemented for source_kind={}",request.source_kind))),
        };
        return resolved.map(Json).ok_or_else(||error(StatusCode::NOT_FOUND,"source reference not found in requested scope"));
    }

    let result = match request.source_kind.as_str() {
        "project" => {
            if postgres_navigation_enabled() {
                let pool=&state.postgres.as_ref().ok_or_else(||error(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Project catalog is unavailable"))?.agent;
                let row=sqlx::query("SELECT id,name,description,root_path,created_at,updated_at FROM agent.projects WHERE id=$1")
                    .bind(&request.source_id).fetch_optional(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({"source_kind":"project","source_id":r.get::<String,_>("id"),"name":r.get::<String,_>("name"),"description":r.get::<Option<String>,_>("description"),"root_path":r.get::<Option<String>,_>("root_path"),"created_at":r.get::<String,_>("created_at"),"updated_at":r.get::<String,_>("updated_at")}))
            } else {
                let row=sqlx::query("SELECT id,name,description,root_path,created_at,updated_at FROM projects WHERE id=?")
                    .bind(&request.source_id).fetch_optional(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({"source_kind":"project","source_id":r.get::<String,_>("id"),"name":r.get::<String,_>("name"),"description":r.get::<Option<String>,_>("description"),"root_path":r.get::<Option<String>,_>("root_path"),"created_at":r.get::<String,_>("created_at"),"updated_at":r.get::<String,_>("updated_at")}))
            }
        }
        "asset_project" => {
            if postgres_navigation_enabled() {
                let pool=&state.postgres.as_ref().ok_or_else(||error(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Asset Project catalog is unavailable"))?.agent;
                let row=sqlx::query("SELECT id,name,description,target_project_id FROM agent.asset_projects WHERE id=$1 AND ($2::TEXT IS NULL OR target_project_id=$2)")
                    .bind(&request.source_id).bind(request.project_id.as_deref()).fetch_optional(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({"source_kind":"asset_project","source_id":r.get::<String,_>("id"),"name":r.get::<String,_>("name"),"description":r.get::<Option<String>,_>("description"),"project_id":r.get::<Option<String>,_>("target_project_id")}))
            } else {
                let row=sqlx::query("SELECT id,name,description,target_project_id FROM asset_projects WHERE id=? AND (? IS NULL OR target_project_id=?)")
                    .bind(&request.source_id).bind(request.project_id.as_deref()).bind(request.project_id.as_deref()).fetch_optional(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({"source_kind":"asset_project","source_id":r.get::<String,_>("id"),"name":r.get::<String,_>("name"),"description":r.get::<Option<String>,_>("description"),"project_id":r.get::<Option<String>,_>("target_project_id")}))
            }
        }
        "conversation" => {
            let row = sqlx::query(
                "SELECT m.id,m.conversation_id,m.role,m.content,m.created_at,c.project_id,c.title
                 FROM messages m JOIN conversations c ON c.id=m.conversation_id
                 WHERE m.id=? AND (? IS NULL OR c.project_id=?)",
            )
            .bind(&request.source_id)
            .bind(request.project_id.as_deref())
            .bind(request.project_id.as_deref())
            .fetch_optional(&state.user_db)
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            row.map(|r| json!({"source_kind":"conversation","source_id":r.get::<String,_>("id"),
                "conversation_id":r.get::<String,_>("conversation_id"),"project_id":r.get::<Option<String>,_>("project_id"),
                "title":r.get::<String,_>("title"),"role":r.get::<String,_>("role"),
                "content":r.get::<String,_>("content"),"created_at":r.get::<String,_>("created_at")}))
        }
        "agent_run" => {
            let row = sqlx::query(
                "SELECT id,project_id,status,request_text,final_answer,actions_json,result_json
                 FROM agent_runs WHERE id=? AND (? IS NULL OR project_id=?)",
            )
            .bind(&request.source_id)
            .bind(request.project_id.as_deref())
            .bind(request.project_id.as_deref())
            .fetch_optional(&state.agent_db)
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            row.map(|r| json!({"source_kind":"agent_run","source_id":r.get::<String,_>("id"),
                "project_id":r.get::<String,_>("project_id"),"status":r.get::<String,_>("status"),
                "request_text":r.get::<String,_>("request_text"),"final_answer":r.get::<String,_>("final_answer"),
                "actions":serde_json::from_str::<Value>(&r.get::<String,_>("actions_json")).unwrap_or(Value::Array(vec![])),
                "result":serde_json::from_str::<Value>(&r.get::<String,_>("result_json")).unwrap_or(Value::Array(vec![]))}))
        }
        "cognitive_memory" => {
            if postgres_navigation_enabled() {
                let pool=&state.postgres.as_ref().ok_or_else(||error(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Memory storage is unavailable"))?.agent;
                let row=sqlx::query("SELECT id,tier,category,confidence,content_json,updated_at_unix FROM agent.cognitive_memory_nodes WHERE id=$1")
                    .bind(&request.source_id).fetch_optional(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({"source_kind":"cognitive_memory","source_id":r.get::<String,_>("id"),"tier":r.get::<String,_>("tier"),"category":r.get::<String,_>("category"),"confidence":r.get::<f64,_>("confidence"),"content":r.get::<Value,_>("content_json"),"updated_at_unix":r.get::<i64,_>("updated_at_unix")}))
            } else {
                let row=sqlx::query("SELECT id,tier,category,confidence,content_json,updated_at_unix FROM cognitive_memory_nodes WHERE id=?")
                    .bind(&request.source_id).fetch_optional(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
                row.map(|r|json!({"source_kind":"cognitive_memory","source_id":r.get::<String,_>("id"),"tier":r.get::<String,_>("tier"),"category":r.get::<String,_>("category"),"confidence":r.get::<f64,_>("confidence"),"content":serde_json::from_str::<Value>(&r.get::<String,_>("content_json")).unwrap_or(Value::Null),"updated_at_unix":r.get::<i64,_>("updated_at_unix")}))
            }
        }
        "knowledge_item" => {
            let generation_id = request
                .namespace
                .as_deref()
                .or(request.generation_id.as_deref())
                .ok_or_else(|| {
                    error(
                        StatusCode::BAD_REQUEST,
                        "knowledge_item resolution requires namespace=generation_id",
                    )
                })?;
            let generation_suffix = generation_id
                .strip_prefix("generation-")
                .ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid generation_id"))?;
            if generation_suffix.len() != 64
                || !generation_suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(error(StatusCode::BAD_REQUEST, "invalid generation_id"));
            }
            let manifest_path = state
                .knowledge_root
                .join("Generations")
                .join(generation_id)
                .join("manifest.json");
            let manifest: Value = serde_json::from_slice(
                &fs::read(&manifest_path)
                    .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?,
            )
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            manifest
                .get("documents")
                .and_then(|documents| documents.get(&request.source_id))
                .map(|document| {
                    json!({
                        "source_kind":"knowledge_item","source_id":request.source_id,
                        "namespace":generation_id,"generation_id":generation_id,"document":document
                    })
                })
        }
        "knowledge_chunk" => {
            let (Some(document_id), Some(generation_id)) = (
                request.namespace.as_deref(),
                request.generation_id.as_deref(),
            ) else {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "knowledge_chunk resolution requires namespace=document_id and generation_id",
                ));
            };
            let Some((resolved_document_id, chunk_index)) =
                parse_knowledge_chunk_reference(&request.source_id)
            else {
                return Err(error(StatusCode::BAD_REQUEST, "invalid Knowledge Chunk ID"));
            };
            if resolved_document_id != document_id {
                return Err(error(
                    StatusCode::CONFLICT,
                    "Knowledge Chunk ID does not belong to the requested Item",
                ));
            }
            let catalog_row = sqlx::query(
                "SELECT namespace,metadata_json FROM navigation_source_catalog
                 WHERE source_kind='knowledge_item' AND native_id=? AND namespace=?",
            )
            .bind(document_id)
            .bind(generation_id)
            .fetch_optional(&state.agent_db)
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .ok_or_else(|| {
                error(
                    StatusCode::NOT_FOUND,
                    "Knowledge Item is not in the Navigation catalog",
                )
            })?;
            let metadata_json: String = catalog_row
                .try_get("metadata_json")
                .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let metadata: Value = serde_json::from_str(&metadata_json)
                .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            let expected_artifact = format!("documents/{document_id}.jsonl");
            if metadata.get("artifact").and_then(Value::as_str) != Some(expected_artifact.as_str())
            {
                return Err(error(
                    StatusCode::CONFLICT,
                    "Knowledge Item artifact locator mismatch",
                ));
            }
            let chunk_count = metadata
                .get("chunk_count")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            if chunk_index >= chunk_count {
                return Err(error(
                    StatusCode::NOT_FOUND,
                    "Knowledge Chunk index is outside the Item",
                ));
            }
            load_generation_chunk_by_index(
                &state.knowledge_root,
                generation_id,
                document_id,
                chunk_index,
                MAX_CHUNK_LOCATOR_BYTES as usize,
            )
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?
            .map(|chunk| {
                json!({
                    "source_kind":"knowledge_chunk",
                    "source_id":request.source_id,
                    "namespace":document_id,
                    "generation_id":generation_id,
                    "source_path":chunk.get("source_path"),
                    "extension":chunk.get("extension"),
                    "chunk_index":chunk.get("chunk_index"),
                    "content":chunk.get("content"),
                    "chunk":chunk
                })
            })
        }
        "workspace_symbol" => {
            let Some((scan_id, path)) = request
                .namespace
                .as_deref()
                .and_then(|value| value.split_once('|'))
            else {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "workspace_symbol resolution requires namespace=scan_id|path",
                ));
            };
            let row = sqlx::query(
                "SELECT f.analysis_json,s.project_id FROM workspace_semantic_files f
                 JOIN workspace_scan_runs s ON s.id=f.scan_id
                 WHERE f.scan_id=? AND f.path=? AND s.persistence_status='complete' AND (? IS NULL OR s.project_id=?)",
            )
            .bind(scan_id)
            .bind(path)
            .bind(request.project_id.as_deref())
            .bind(request.project_id.as_deref())
            .fetch_optional(&state.agent_db)
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            row.and_then(|row| {
                let raw: Option<String> = row.try_get("analysis_json").unwrap_or(None);
                let analysis = raw.and_then(|value| serde_json::from_str::<Value>(&value).ok())?;
                let symbol = analysis
                    .get("symbols")?
                    .as_array()?
                    .iter()
                    .find(|symbol| {
                        symbol
                            .get("qualified_name")
                            .or_else(|| symbol.get("name"))
                            .and_then(Value::as_str)
                            == Some(request.source_id.as_str())
                    })?
                    .clone();
                Some(json!({
                    "source_kind":"workspace_symbol","source_id":request.source_id,
                    "namespace":request.namespace,"project_id":row.get::<String,_>("project_id"),
                    "path":path,"symbol":symbol
                }))
            })
        }
        "workspace_file" => {
            let Some(scan_id) = request.namespace.as_deref() else {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "workspace_file resolution requires namespace=scan_id",
                ));
            };
            let row = sqlx::query(
                "SELECT f.path,f.language,f.analysis_json,f.analysis_error,s.project_id
                 FROM workspace_semantic_files f
                 JOIN workspace_scan_runs s ON s.id=f.scan_id
                 WHERE f.scan_id=? AND f.path=? AND s.persistence_status='complete' AND (? IS NULL OR s.project_id=?)",
            )
            .bind(scan_id)
            .bind(&request.source_id)
            .bind(request.project_id.as_deref())
            .bind(request.project_id.as_deref())
            .fetch_optional(&state.agent_db)
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            row.map(|r| {
                let raw: Option<String> = r.try_get("analysis_json").unwrap_or(None);
                json!({
                    "source_kind":"workspace_file",
                    "source_id":r.get::<String,_>("path"),
                    "namespace":scan_id,
                    "project_id":r.get::<String,_>("project_id"),
                    "language":r.get::<String,_>("language"),
                    "analysis":raw.and_then(|v| serde_json::from_str::<Value>(&v).ok()).unwrap_or(Value::Null),
                    "analysis_error":r.get::<Option<String>,_>("analysis_error")
                })
            })
        }
        "asset_artifact" => {
            let row = sqlx::query(
                "SELECT a.id,a.asset_project_id,a.job_id,a.filename,a.content_type,a.size_bytes,
                        a.created_at_unix,p.target_project_id
                 FROM asset_artifacts a JOIN asset_projects p ON p.id=a.asset_project_id
                 WHERE a.id=? AND (? IS NULL OR p.target_project_id=?)",
            )
            .bind(&request.source_id)
            .bind(request.project_id.as_deref())
            .bind(request.project_id.as_deref())
            .fetch_optional(&state.agent_db)
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
            row.map(|row| json!({
                "source_kind":"asset_artifact","source_id":row.get::<String,_>("id"),
                "asset_project_id":row.get::<String,_>("asset_project_id"),
                "project_id":row.get::<Option<String>,_>("target_project_id"),
                "job_id":row.get::<String,_>("job_id"),"filename":row.get::<String,_>("filename"),
                "content_type":row.get::<String,_>("content_type"),"size_bytes":row.get::<i64,_>("size_bytes"),
                "created_at_unix":row.get::<i64,_>("created_at_unix")
            }))
        }
        "asset_job" => {
            let row = sqlx::query(
                "SELECT j.id,j.asset_project_id,j.job_type,j.title,j.brief,j.status,j.result_json,p.target_project_id
                 FROM asset_jobs j JOIN asset_projects p ON p.id=j.asset_project_id
                 WHERE j.id=? AND (? IS NULL OR p.target_project_id=?)"
            )
            .bind(&request.source_id).bind(request.project_id.as_deref()).bind(request.project_id.as_deref())
            .fetch_optional(&state.agent_db).await.map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            row.map(|r| json!({
                "source_kind":"asset_job","source_id":r.get::<String,_>("id"),
                "asset_project_id":r.get::<String,_>("asset_project_id"),
                "project_id":r.get::<Option<String>,_>("target_project_id"),
                "job_type":r.get::<String,_>("job_type"),"title":r.get::<String,_>("title"),
                "brief":r.get::<String,_>("brief"),"status":r.get::<String,_>("status"),
                "result":r.get::<Option<String>,_>("result_json").and_then(|v|serde_json::from_str::<Value>(&v).ok())
            }))
        }
        "asset_research_job" => {
            let row = sqlx::query(
                "SELECT r.id,r.asset_project_id,r.query,r.status,r.error,r.created_at_unix,p.target_project_id
                 FROM asset_research_jobs r JOIN asset_projects p ON p.id=r.asset_project_id
                 WHERE r.id=? AND (? IS NULL OR p.target_project_id=?)"
            )
            .bind(&request.source_id).bind(request.project_id.as_deref()).bind(request.project_id.as_deref())
            .fetch_optional(&state.agent_db).await.map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            row.map(|r| {
                json!({
                    "source_kind":"asset_research_job","source_id":r.get::<String,_>("id"),
                    "asset_project_id":r.get::<String,_>("asset_project_id"),
                    "project_id":r.get::<Option<String>,_>("target_project_id"),
                    "query":r.get::<String,_>("query"),"status":r.get::<String,_>("status"),
                    "error":r.get::<Option<String>,_>("error"),
                    "created_at_unix":r.get::<i64,_>("created_at_unix")
                })
            })
        }
        "archive_message" => {
            let (Some(archive_id), Some(conversation_id)) = (
                request.namespace.as_deref(),
                request.conversation_id.as_deref(),
            ) else {
                return Err(error(
                    StatusCode::BAD_REQUEST,
                    "archive_message resolution requires namespace and conversation_id",
                ));
            };
            crate::cold_archive::resolve_archived_message(
                state.user_db.clone(),
                state.archive_root.clone(),
                archive_id.to_string(),
                conversation_id.to_string(),
                request.source_id.clone(),
                &state.user_writer,
            )
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        }
        _ => return Err(error(StatusCode::BAD_REQUEST, "unsupported source_kind")),
    };
    result.map(Json).ok_or_else(|| {
        error(
            StatusCode::NOT_FOUND,
            "source reference not found in requested scope",
        )
    })
}

/// Project-scoped workspace lookup used by every Agent role through the
/// common Navigation interface. It reads the latest semantic scan projection,
/// never performs an unrestricted filesystem walk.
pub async fn search_workspace(
    state: Arc<AppState>,
    project_id: &str,
    query: &str,
    limit: usize,
    query_execution_id: Option<String>,
    parent_execution_id: Option<String>,
) -> Result<Value, String> {
    let query = query.trim();
    if query.is_empty() || query.len() > 256 {
        return Err("workspace navigation query must contain 1..256 bytes".into());
    }
    let limit = limit.clamp(1, 100);
    crate::agent_control::require_permission(&state, project_id, "workspace.read", "project")
        .await
        .map_err(|(_, Json(value))| {
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Workspace access denied")
                .to_string()
        })?;

    if let Some(query_execution_id) = query_execution_id.as_deref() {
        let postgres_evidence_reads = postgres_evidence_reads_enabled();
        let (execution_project, execution_parent): (Option<String>, Option<String>) = if postgres_evidence_reads {
            let pool = &state.postgres.as_ref().ok_or_else(|| "PostgreSQL Evidence storage is enabled but unavailable".to_string())?.evidence;
            let row = sqlx::query("SELECT project_id,parent_execution_id FROM evidence.query_executions WHERE id=$1")
                .bind(query_execution_id).fetch_optional(pool).await.map_err(|error| error.to_string())?
                .ok_or_else(|| "query_execution_id does not exist".to_string())?;
            (row.try_get("project_id").map_err(|error| error.to_string())?,
             row.try_get("parent_execution_id").map_err(|error| error.to_string())?)
        } else {
            let row = sqlx::query("SELECT project_id,parent_execution_id FROM query_executions WHERE id=?")
                .bind(query_execution_id).fetch_optional(&state.user_db).await.map_err(|error| error.to_string())?
                .ok_or_else(|| "query_execution_id does not exist".to_string())?;
            (row.try_get("project_id").unwrap_or(None), row.try_get("parent_execution_id").unwrap_or(None))
        };
        if !execution_scope_matches(
            execution_project.as_deref(),
            execution_parent.as_deref(),
            Some(project_id),
            parent_execution_id.as_deref(),
        ) {
            return Err("Navigation execution context does not match QueryExecution scope".into());
        }
    }

    let mut result = crate::agent_execution::search_project_symbols(
        state.clone(),
        project_id.to_string(),
        query.to_string(),
        limit,
    )
    .await?;
    let scan_id = result
        .get("scan_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let items = result
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let refs = Value::Array(
        items
            .iter()
            .map(|item| {
                json!({
                    "source_kind":"workspace_symbol",
                    "source_id":item.get("qualified_name").or_else(|| item.get("name")),
                    "namespace":format!("{scan_id}|{}", item.get("path").and_then(Value::as_str).unwrap_or_default()),
                    "project_id":project_id,
                    "title":item.get("qualified_name").or_else(|| item.get("name")),
                    "snippet":item
                })
            })
            .collect(),
    );

    let trace_id = Uuid::new_v4().to_string();
    let strategy = json!({
        "adapter":"workspace_semantic_index",
        "ranking":"symbol_lexical_score_v1",
        "query_execution_id":query_execution_id,
        "parent_execution_id":parent_execution_id,
        "scan_id":scan_id
    });
    record_trace_queued(
        &state.agent_writer,
        if std::env::var("CRAI_POSTGRES_KNOWLEDGE_WRITES").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on")) {
            state.postgres.as_ref().map(|p| &p.agent)
        } else { None },
        &trace_id,
        query,
        Some(project_id),
        &strategy,
        &refs,
    )
    .await
    .map_err(|error| error.to_string())?;

    let mut working_memory_stored = 0usize;
    if let Some(query_execution_id) = query_execution_id.as_deref() {
        let postgres_user_writes = postgres_user_reads_enabled();
        let active: bool = if postgres_user_writes {
            let pool = &state.postgres.as_ref().ok_or_else(|| "PostgreSQL Working Memory storage is enabled but unavailable".to_string())?.user;
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM user_domain.working_memory_entries WHERE run_id=$1)")
                .bind(query_execution_id).fetch_one(pool).await.map_err(|error| error.to_string())?
        } else {
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM working_memory_entries WHERE run_id=?)")
                .bind(query_execution_id).fetch_one(&state.user_db).await.map_err(|error| error.to_string())?
        };
        if active {
            let evidence = items
                .iter()
                .map(|item| {
                    let source_id = item
                        .get("path")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let name = item
                        .get("qualified_name")
                        .or_else(|| item.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let content = format!("{name} in {source_id}");
                    crate::memory_lifecycle::RetrievalMemoryItem {
                        source_kind: "workspace_symbol".into(),
                        source_id: item
                            .get("qualified_name")
                            .or_else(|| item.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or(&source_id)
                            .to_string(),
                        content,
                        metadata: json!({
                            "trace_id":trace_id,
                            "scan_id":scan_id,
                            "path":source_id,
                            "project_id":project_id,
                            "language":item.get("language"),
                            "relevance_score":item.get("relevance_score")
                        }),
                    }
                })
                .collect::<Vec<_>>();
            working_memory_stored = crate::memory_lifecycle::store_retrieval_items_queued(
                &state.user_writer,
                state.postgres.as_ref().map(|pools| &pools.user),
                query_execution_id.to_string(),
                evidence,
            )
            .await
            .map_err(|error| error.to_string())?;
        }
    }

    if let Some(object) = result.as_object_mut() {
        object.insert("trace_id".into(), json!(trace_id));
        object.insert("query_execution_id".into(), json!(query_execution_id));
        object.insert("working_memory_stored".into(), json!(working_memory_stored));
        object.insert("navigation_source_refs".into(), refs);
    }
    Ok(result)
}

type GenerationSummary = Option<(std::path::PathBuf, String, bool, usize, Option<String>)>;

pub async fn status(State(state): State<Arc<AppState>>) -> ApiResult {
    static GENERATION_SUMMARY: std::sync::OnceLock<tokio::sync::Mutex<GenerationSummary>> =
        std::sync::OnceLock::new();

    let (traces,catalog,knowledge_items):(i64,i64,i64)=if postgres_navigation_enabled() {
        let pool=&state.postgres.as_ref().ok_or_else(||error(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL Navigation storage is enabled but unavailable"
        ))?.agent;
        let row=sqlx::query(
            "SELECT
                (SELECT COUNT(*)::BIGINT FROM agent.navigation_traces) AS traces,
                COUNT(*)::BIGINT AS catalog,
                COALESCE(SUM(CASE WHEN source_kind='knowledge_item' THEN 1 ELSE 0 END),0)::BIGINT AS knowledge_items
             FROM agent.navigation_source_catalog"
        ).fetch_one(pool).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        (row.try_get("traces").map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?,
         row.try_get("catalog").map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?,
         row.try_get("knowledge_items").map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?)
    }else{
        let traces:i64=sqlx::query_scalar("SELECT COUNT(*) FROM navigation_traces")
            .fetch_one(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let (catalog,knowledge_items):(i64,i64)=sqlx::query_as(
            "SELECT COUNT(*),COALESCE(SUM(CASE WHEN source_kind='knowledge_item' THEN 1 ELSE 0 END),0)
             FROM navigation_source_catalog"
        ).fetch_one(&state.agent_db).await.map_err(|e|error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        (traces,catalog,knowledge_items)
    };

    let pointer_path = state
        .knowledge_root
        .join("State")
        .join("active-generation.txt");
    let pointer_result = tokio::fs::read_to_string(&pointer_path).await;
    let (generation_id, generation_manifest, generation_documents, generation_error) =
        match pointer_result {
            Ok(raw) => {
                let id = raw.trim().to_string();
                if id.is_empty() || id.contains('/') || id.contains('\\') || id == "." || id == ".."
                {
                    (
                        Some(id),
                        false,
                        0usize,
                        Some("active_generation_id_invalid".to_string()),
                    )
                } else {
                    let cache = GENERATION_SUMMARY.get_or_init(|| tokio::sync::Mutex::new(None));
                    let mut summary = cache.lock().await;
                    if let Some((cached_root, cached_id, valid, documents, cached_error)) =
                        summary.as_ref()
                    {
                        if cached_root == &state.knowledge_root && cached_id == &id {
                            (Some(id), *valid, *documents, cached_error.clone())
                        } else {
                            let manifest_path = state
                                .knowledge_root
                                .join("Generations")
                                .join(&id)
                                .join("manifest.json");
                            let result = match tokio::fs::read(&manifest_path).await {
                                Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                                    Ok(manifest) => {
                                        let documents = manifest
                                            .get("documents")
                                            .and_then(Value::as_object)
                                            .map_or(0, serde_json::Map::len);
                                        (true, documents, None)
                                    }
                                    Err(error) => (
                                        false,
                                        0,
                                        Some(format!(
                                            "active_generation_manifest_invalid: {error}"
                                        )),
                                    ),
                                },
                                Err(error) => (
                                    false,
                                    0,
                                    Some(format!(
                                        "active_generation_manifest_unavailable: {error}"
                                    )),
                                ),
                            };
                            *summary = Some((
                                state.knowledge_root.clone(),
                                id.clone(),
                                result.0,
                                result.1,
                                result.2.clone(),
                            ));
                            (Some(id), result.0, result.1, result.2)
                        }
                    } else {
                        let manifest_path = state
                            .knowledge_root
                            .join("Generations")
                            .join(&id)
                            .join("manifest.json");
                        let result = match tokio::fs::read(&manifest_path).await {
                            Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
                                Ok(manifest) => {
                                    let documents = manifest
                                        .get("documents")
                                        .and_then(Value::as_object)
                                        .map_or(0, serde_json::Map::len);
                                    (true, documents, None)
                                }
                                Err(error) => (
                                    false,
                                    0,
                                    Some(format!("active_generation_manifest_invalid: {error}")),
                                ),
                            },
                            Err(error) => (
                                false,
                                0,
                                Some(format!("active_generation_manifest_unavailable: {error}")),
                            ),
                        };
                        *summary = Some((
                            state.knowledge_root.clone(),
                            id.clone(),
                            result.0,
                            result.1,
                            result.2.clone(),
                        ));
                        (Some(id), result.0, result.1, result.2)
                    }
                }
            }
            Err(error) => (
                None,
                false,
                0,
                Some(format!("active_generation_pointer_unavailable: {error}")),
            ),
        };

    let active_generation_key = generation_id.as_deref().unwrap_or("");
    let (indexed_term_documents, indexed_category_documents, indexed_document_count, indexed_chunk_count):
        (i64, i64, Option<i64>, Option<i64>) = if postgres_navigation_enabled() {
        let pool = &state.postgres.as_ref().ok_or_else(|| error(
            StatusCode::SERVICE_UNAVAILABLE,
            "PostgreSQL Navigation storage is enabled but unavailable",
        ))?.agent;
        let (items, chunks) = crate::postgres::pg_knowledge_navigation_index_status(pool)
            .await
            .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let term_documents: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT document_id)::BIGINT
             FROM agent.navigation_knowledge_chunk_terms WHERE generation_id=$1",
        )
        .bind(active_generation_key)
        .fetch_one(pool)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        let category_documents: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT native_id)::BIGINT
             FROM agent.navigation_source_catalog
             WHERE source_kind='knowledge_item' AND namespace=$1
               AND metadata_json ? 'category'",
        )
        .bind(active_generation_key)
        .fetch_one(pool)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        (term_documents, category_documents, Some(items), Some(chunks))
    } else {
        sqlx::query_as(
            "SELECT
                (SELECT COUNT(DISTINCT document_id) FROM navigation_knowledge_terms WHERE generation_id=?),
                (SELECT COUNT(DISTINCT document_id) FROM navigation_knowledge_categories WHERE generation_id=?),
                (SELECT document_count FROM navigation_generation_index_state WHERE generation_id=?),
                (SELECT chunk_count FROM navigation_generation_chunk_index_state WHERE generation_id=?)",
        )
        .bind(active_generation_key)
        .bind(active_generation_key)
        .bind(active_generation_key)
        .bind(active_generation_key)
        .fetch_one(&state.agent_db)
        .await
        .map_err(|e| error(StatusCode::INTERNAL_SERVER_ERROR, e))?
    };

    let knowledge_catalog_status = if !generation_manifest {
        "unavailable"
    } else if knowledge_items != generation_documents as i64 {
        "out_of_sync"
    } else {
        "ready"
    };
    let status = if knowledge_catalog_status == "ready" {
        "ready"
    } else {
        "degraded"
    };

    Ok(Json(json!({
        "status": status,
        "catalog_database":if postgres_navigation_enabled() {"postgresql:agent"} else {"agent_db"},
        "source_databases":if postgres_navigation_enabled() {vec!["postgresql:user","postgresql:agent"]} else {vec!["user_db","agent_db"]},
        "trace_count":traces,
        "catalog_reference_count":catalog,
        "knowledge_item_count":knowledge_items,
        "knowledge_index_document_count":indexed_document_count,
        "knowledge_chunk_index_count":indexed_chunk_count,
        "knowledge_keyword_index_document_count":indexed_term_documents,
        "knowledge_category_index_document_count":indexed_category_documents,
        "knowledge_indexes_complete":indexed_document_count == Some(generation_documents as i64)
            && indexed_chunk_count.is_some()
            && indexed_term_documents == generation_documents as i64
            && indexed_category_documents == generation_documents as i64,
        "knowledge_catalog_status":knowledge_catalog_status,
        "knowledge_root":state.knowledge_root,
        "active_generation_id":generation_id,
        "active_generation_manifest_valid":generation_manifest,
        "active_generation_document_count":generation_documents,
        "knowledge_catalog_error":generation_error,
        "available_adapters":["conversation","agent_run","project_catalog","knowledge_item_catalog","knowledge_bm25_ann","workspace_file","workspace_symbol","asset_work","asset_artifact","asset_research","cognitive_memory","cold_archive"],
        "deferred_adapters":[]
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_path_terms_index_path_segments_and_korean_ngrams() {
        let terms = navigation_path_terms(r"src\navigation\검색엔진.rs");
        assert!(terms.iter().any(|term| term == "navigation"));
        assert!(terms.iter().any(|term| term == "검색엔진"));
        assert!(terms.iter().any(|term| term == "검색"));
    }

    use sqlx::sqlite::SqlitePoolOptions;

    #[test]
    fn knowledge_chunk_resolution_uses_exact_generation_and_document() {
        let root = std::env::temp_dir().join(format!("crai-navigation-{}", Uuid::new_v4()));
        let generation_id = format!("generation-{}", "b".repeat(64));
        let document_id = "a".repeat(64);
        let generation_dir = root.join("Generations").join(&generation_id);
        fs::create_dir_all(&generation_dir).unwrap();
        let manifest_json = format!(
            r#"{{"generation_id":"{generation_id}","documents":{{"{document_id}":{{"artifact":"documents/{document_id}.jsonl","chunk_count":1}}}}}}"#
        );
        fs::write(generation_dir.join("manifest.json"), manifest_json).unwrap();
        let chunk_id = format!("{document_id}:0");
        let chunk = json!({
            "chunk_id":chunk_id,
            "document_id":document_id,
            "chunk_index":0,
            "source_path":"src/lib.rs",
            "content":"fn main() {}"
        });
        let item_dir = generation_dir.join("documents");
        fs::create_dir_all(&item_dir).unwrap();
        fs::write(
            item_dir.join(format!("{document_id}.jsonl")),
            format!("{chunk}\n"),
        )
        .unwrap();

        let resolved = load_generation_chunk_by_index(
            &root,
            &generation_id,
            &document_id,
            0,
            MAX_CHUNK_LOCATOR_BYTES as usize,
        )
        .unwrap()
        .unwrap();
        assert_eq!(resolved["content"], "fn main() {}");
        assert!(load_generation_chunk_by_index(
            &root,
            &generation_id,
            &"c".repeat(64),
            0,
            MAX_CHUNK_LOCATOR_BYTES as usize
        )
        .is_err());
        assert!(load_generation_chunk_by_index(
            &root,
            "../outside",
            &document_id,
            0,
            MAX_CHUNK_LOCATOR_BYTES as usize
        )
        .is_err());
        assert!(load_generation_chunk_by_index(
            &root,
            &generation_id,
            &document_id,
            1,
            MAX_CHUNK_LOCATOR_BYTES as usize
        )
        .unwrap()
        .is_none());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn execution_scope_requires_exact_project_and_parent_match() {
        assert!(execution_scope_matches(
            Some("project-1"),
            Some("parent-1"),
            Some("project-1"),
            Some("parent-1"),
        ));
        assert!(!execution_scope_matches(
            Some("project-1"),
            Some("parent-1"),
            Some("project-1"),
            None,
        ));
        assert!(!execution_scope_matches(
            Some("project-1"),
            None,
            Some("project-1"),
            Some("parent-1"),
        ));
        assert!(!execution_scope_matches(
            Some("project-1"),
            Some("parent-1"),
            Some("project-2"),
            Some("parent-1"),
        ));
    }

    #[tokio::test]
    async fn synchronize_catalog_upserts_existing_sources_and_reconciles_stale_knowledge() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        initialize(&pool).await.unwrap();
        let legacy_fts_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='navigation_knowledge_fts'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(legacy_fts_tables, 0);
        sqlx::raw_sql(
            r#"
            CREATE TABLE projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT,
                root_path TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE workspace_scan_runs (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                scanned_at_unix INTEGER NOT NULL,
                persistence_status TEXT NOT NULL DEFAULT 'complete'
            );
            CREATE TABLE workspace_semantic_files (
                scan_id TEXT NOT NULL,
                path TEXT NOT NULL,
                language TEXT NOT NULL,
                analysis_json TEXT
            );
            CREATE TABLE asset_projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                description TEXT,
                target_project_id TEXT
            );
            CREATE TABLE asset_jobs (
                id TEXT PRIMARY KEY,
                asset_project_id TEXT NOT NULL,
                title TEXT NOT NULL,
                job_type TEXT NOT NULL,
                status TEXT NOT NULL
            );
            CREATE TABLE asset_research_jobs (
                id TEXT PRIMARY KEY,
                asset_project_id TEXT NOT NULL,
                query TEXT NOT NULL,
                status TEXT NOT NULL
            );
            CREATE TABLE asset_artifacts (
                id TEXT PRIMARY KEY,
                asset_project_id TEXT NOT NULL,
                job_id TEXT NOT NULL,
                filename TEXT NOT NULL,
                content_type TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                created_at_unix INTEGER NOT NULL
            );
            "#,
        )
        .execute(&pool)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO projects (id,name,description,root_path,created_at,updated_at)
             VALUES ('project-1','CRAI','Project fixture','C:/work/CRAI','now','now')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workspace_scan_runs (id,project_id,scanned_at_unix)
             VALUES ('scan-1','project-1',100)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workspace_semantic_files (scan_id,path,language,analysis_json)
             VALUES ('scan-1','src/lib.rs','rust',?)",
        )
        .bind(json!({"symbols":[{"name":"Widget","qualified_name":"crate::Widget"}]}).to_string())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO asset_projects (id,name,description,target_project_id)
             VALUES ('asset-project-1','Assets','Fixture assets','project-1')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO asset_jobs (id,asset_project_id,title,job_type,status)
             VALUES ('job-1','asset-project-1','Create Widget','model','completed')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO asset_research_jobs (id,asset_project_id,query,status)
             VALUES ('research-1','asset-project-1','Widget research','completed')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO asset_artifacts
             (id,asset_project_id,job_id,filename,content_type,size_bytes,created_at_unix)
             VALUES ('artifact-1','asset-project-1','job-1','widget.glb','model/gltf-binary',128,100)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let root = std::env::temp_dir().join(format!("crai-navigation-sync-{}", Uuid::new_v4()));
        let generation_id = format!("generation-{}", "a".repeat(64));
        let document_id = "b".repeat(64);
        let generation_dir = root.join("Generations").join(&generation_id);
        fs::create_dir_all(&generation_dir).unwrap();
        fs::create_dir_all(root.join("State")).unwrap();
        let mut documents = serde_json::Map::new();
        documents.insert(
            document_id.clone(),
            json!({
                "source_path":"docs/readme.md",
                "chunk_count":1,
                "source_version":"source-v1",
                "artifact":format!("documents/{document_id}.jsonl"),
                "artifact_size_bytes":0,
                "size_bytes":24
            }),
        );
        fs::write(
            generation_dir.join("manifest.json"),
            json!({"generation_id":generation_id,"documents":documents}).to_string(),
        )
        .unwrap();
        let chunk = json!({
            "chunk_id":format!("{document_id}:0"),
            "document_id":document_id,
            "chunk_index":0,
            "source_path":"docs/readme.md",
            "content":"Navigation fixture content"
        });
        fs::create_dir_all(generation_dir.join("documents")).unwrap();
        fs::write(
            generation_dir
                .join("documents")
                .join(format!("{document_id}.jsonl")),
            format!("{chunk}\n"),
        )
        .unwrap();
        fs::write(
            root.join("State").join("active-generation.txt"),
            &generation_id,
        )
        .unwrap();

        let first = synchronize_catalog(&pool, &root).await.unwrap();
        assert_eq!(first["projects_indexed"], 1);
        assert_eq!(first["knowledge_items_indexed"], 1);
        assert_eq!(first["knowledge_chunks_available"], 1);
        let item_metadata: String = sqlx::query_scalar(
            "SELECT metadata_json FROM navigation_source_catalog
             WHERE source_kind='knowledge_item' AND native_id=?",
        )
        .bind(&document_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let item_metadata: Value = serde_json::from_str(&item_metadata).unwrap();
        assert_eq!(
            item_metadata["artifact"],
            format!("documents/{document_id}.jsonl")
        );
        assert_eq!(item_metadata["category"], "docs");
        let category_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM navigation_knowledge_categories
             WHERE generation_id=? AND document_id=? AND category='docs'",
        )
        .bind(&generation_id)
        .bind(&document_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(category_rows, 1);
        let legacy_chunk_rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM navigation_source_catalog WHERE source_kind='knowledge_chunk'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(legacy_chunk_rows, 0);
        let ranked = search_knowledge_chunk_refs(
            &pool,
            &root,
            vec!["docs Navigation fixture".into()],
            None,
            5,
        )
        .await
        .unwrap();
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].chunk_id, format!("{document_id}:0"));
        let content_only =
            search_knowledge_chunk_refs(&pool, &root, vec!["fixture".into()], None, 5)
                .await
                .unwrap();
        assert_eq!(
            content_only.len(),
            1,
            "document body terms must find the item"
        );
        let category_filtered = search_knowledge_chunk_refs(
            &pool,
            &root,
            vec!["fixture".into()],
            Some("docs".into()),
            5,
        )
        .await
        .unwrap();
        assert_eq!(category_filtered.len(), 1);
        let category_miss = search_knowledge_chunk_refs(
            &pool,
            &root,
            vec!["fixture".into()],
            Some("other".into()),
            5,
        )
        .await
        .unwrap();
        assert!(category_miss.is_empty());
        let loaded = load_knowledge_chunk_batch_bounded(
            &pool,
            &root,
            &ranked,
            crate::retriever::MAX_WORKSPACE_CHUNK_SOURCE_BYTES,
        )
        .await
        .unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].content, "Navigation fixture content");
        assert_eq!(first["workspace_files_indexed"], 1);
        assert_eq!(first["workspace_symbols_indexed"], 1);
        assert_eq!(first["asset_projects_indexed"], 1);
        assert_eq!(first["asset_jobs_indexed"], 1);
        assert_eq!(first["asset_artifacts_indexed"], 1);
        assert_eq!(first["asset_research_jobs_indexed"], 1);

        let repeated = synchronize_catalog(&pool, &root).await.unwrap();
        assert_eq!(repeated["knowledge_chunks_available"], 1);
        let catalog_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM navigation_source_catalog")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(catalog_count, 8);

        // A newer Workspace scan replaces the previous file/symbol projection,
        // while deleted Asset Artifacts disappear from the catalog.
        sqlx::query(
            "INSERT INTO workspace_scan_runs (id,project_id,scanned_at_unix)
             VALUES ('scan-2','project-1',200)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workspace_semantic_files (scan_id,path,language,analysis_json)
             VALUES ('scan-2','src/new.rs','rust',?)",
        )
        .bind(
            json!({"symbols":[{"name":"NewWidget","qualified_name":"crate::NewWidget"}]})
                .to_string(),
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("DELETE FROM asset_artifacts WHERE id='artifact-1'")
            .execute(&pool)
            .await
            .unwrap();

        let refreshed = synchronize_catalog(&pool, &root).await.unwrap();
        assert_eq!(refreshed["workspace_files_indexed"], 1);
        assert_eq!(refreshed["workspace_symbols_indexed"], 1);
        assert_eq!(refreshed["asset_artifacts_indexed"], 0);
        let stale_workspace_refs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM navigation_source_catalog
             WHERE source_kind IN ('workspace_file','workspace_symbol')
               AND namespace LIKE 'scan-1%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stale_workspace_refs, 0);
        let current_workspace_refs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM navigation_source_catalog
             WHERE source_kind='workspace_file' AND namespace='scan-2'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(current_workspace_refs, 1);
        let stale_asset_refs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM navigation_source_catalog
             WHERE source_kind='asset_artifact' AND native_id='artifact-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stale_asset_refs, 0);

        let next_generation = format!("generation-{}", "c".repeat(64));
        let next_generation_dir = root.join("Generations").join(&next_generation);
        fs::create_dir_all(&next_generation_dir).unwrap();
        fs::write(
            next_generation_dir.join("manifest.json"),
            json!({"generation_id":next_generation,"documents":{}}).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("State").join("active-generation.txt"),
            &next_generation,
        )
        .unwrap();

        let reconciled = synchronize_catalog(&pool, &root).await.unwrap();
        assert_eq!(reconciled["knowledge_items_indexed"], 0);
        assert_eq!(reconciled["knowledge_chunks_available"], 0);
        let stale_knowledge_refs: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM navigation_source_catalog
             WHERE source_kind IN ('knowledge_item','knowledge_chunk')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stale_knowledge_refs, 0);

        pool.close().await;
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn search_pattern_is_case_insensitive_substring() {
        assert_eq!(like_pattern("Rust Internals"), "%rust internals%");
    }

    #[test]
    fn unified_ranking_prefers_exact_title_and_semantic_confidence() {
        let exact = json!({
            "source_kind":"agent_run",
            "title":"Rust Internals",
            "snippet":"A related implementation note"
        });
        let partial = json!({
            "source_kind":"agent_run",
            "title":"Engineering notes",
            "snippet":"Rust Internals are discussed here"
        });
        let memory = json!({
            "source_kind":"cognitive_memory",
            "title":"Engineering notes",
            "snippet":"Related",
            "confidence":0.95
        });
        assert!(rank_hit("Rust Internals", &exact) > rank_hit("Rust Internals", &partial));
        assert!(rank_hit("Rust Internals", &memory) > 0.0);
    }

    #[test]
    fn korean_navigation_terms_match_compounds_without_whitespace() {
        let terms = navigation_query_terms("인증실패원인");
        assert!(terms.contains(&"인증실패".to_string()));
        assert!(terms.contains(&"실패원인".to_string()));
        assert!(terms.contains(&"인증".to_string()));
        assert!(terms.len() <= 32);
    }

    #[test]
    fn latin_navigation_terms_remain_whole_and_deduplicated() {
        let terms = navigation_query_terms("Kerberos Kerberos LDAP");
        assert_eq!(terms, vec!["kerberos".to_string(), "ldap".to_string()]);
    }

    #[test]
    fn multi_query_term_limit_preserves_query_priority() {
        let first = "인증실패원인".repeat(8);
        let terms = ordered_navigation_terms(&[first.as_str(), "LDAP Kerberos"]);
        assert!(terms.len() <= 64);
        assert!(terms.contains(&"ldap".to_string()));
        assert!(terms.contains(&"kerberos".to_string()));
    }

    #[test]
    fn navigation_term_limit_preserves_later_complete_query_tokens() {
        let query = format!("{} LDAP", "인증실패원인".repeat(8));
        let terms = navigation_query_terms(&query);
        assert!(terms.len() <= 32);
        assert!(terms.contains(&"ldap".to_string()));
        assert_eq!(terms.first().map(String::as_str), Some("인증실패원인인증실패원인인증실패원인인증실패원인인증실패원인인증실패원인인증실패원인인증실패원인"));
    }

    #[test]
    fn source_filter_defaults_to_all_adapters() {
        let request = SearchRequest {
            query: "navigation".into(),
            project_id: None,
            category: None,
            sources: Vec::new(),
            limit: None,
            include_archived: false,
            query_execution_id: None,
            parent_execution_id: None,
        };
        assert!(source_enabled(&request, "conversation"));
        assert!(source_enabled(&request, "knowledge"));
    }

    #[test]
    fn asset_research_can_be_selected_without_asset_jobs() {
        let request = SearchRequest {
            query: "asset research".into(),
            project_id: Some("project-1".into()),
            category: None,
            sources: vec!["asset_research".into()],
            limit: None,
            include_archived: false,
            query_execution_id: None,
            parent_execution_id: None,
        };
        assert!(!source_enabled(&request, "asset"));
        assert!(source_enabled(&request, "asset_research"));
    }

    #[tokio::test]
    async fn navigation_catalog_and_trace_are_persisted_without_source_copies() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        initialize(&pool).await.unwrap();
        let refs = json!([{
            "source_kind":"agent_run",
            "source_id":"run-1",
            "namespace":"",
            "title":"Example run"
        }]);
        record_trace(
            &pool,
            "trace-1",
            "find example",
            Some("project-1"),
            &json!({
                "searched_sources":["agent_run"],
                "query_execution_id":"query-1",
                "parent_execution_id":"parent-1"
            }),
            &refs,
        )
        .await
        .unwrap();
        let trace_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM navigation_traces")
            .fetch_one(&pool)
            .await
            .unwrap();
        let catalog_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM navigation_source_catalog")
                .fetch_one(&pool)
                .await
                .unwrap();
        let native_id: String = sqlx::query_scalar(
            "SELECT native_id FROM navigation_source_catalog WHERE source_kind='agent_run'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let linked_query: String = sqlx::query_scalar(
            "SELECT query_execution_id FROM navigation_query_links WHERE trace_id='trace-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let linked_parent: Option<String> = sqlx::query_scalar(
            "SELECT parent_execution_id FROM navigation_query_links WHERE trace_id='trace-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(trace_count, 1);
        assert_eq!(catalog_count, 1);
        assert_eq!(native_id, "run-1");
        assert_eq!(linked_query, "query-1");
        assert_eq!(linked_parent.as_deref(), Some("parent-1"));
        pool.close().await;
    }
}
