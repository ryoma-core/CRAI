use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use ignore::{DirEntry, WalkBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

use crate::agent_control;
use crate::AppState;

const MAX_FILES: usize = 50_000;
const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 5 * 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SnapshotFile {
    path: String,
    size_bytes: u64,
    modified_unix: Option<u64>,
    sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SnapshotManifest {
    version: u32,
    project_id: String,
    snapshot_id: String,
    root_path: String,
    created_at_unix: u64,
    files: Vec<SnapshotFile>,
}

#[derive(Debug, Deserialize)]
pub struct CreateSnapshotRequest {
    name: Option<String>,
    description: Option<String>,
}

fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": message.to_string() })))
}

fn storage_root() -> PathBuf {
    std::env::var_os("CRAI_STORAGE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            if cfg!(windows) {
                PathBuf::from(r"D:\RYOMA-AI\Data\AgentStorage")
            } else {
                PathBuf::from("/opt/crai/data/agent-storage")
            }
        })
}

fn should_visit(entry: &DirEntry) -> bool {
    let Some(file_type) = entry.file_type() else {
        return true;
    };
    if !file_type.is_dir() {
        return true;
    }
    let Some(name) = entry.file_name().to_str() else {
        return true;
    };
    !matches!(
        name.to_ascii_lowercase().as_str(),
        ".git"
            | ".crai"
            | "target"
            | "node_modules"
            | "build"
            | "dist"
            | ".venv"
            | "venv"
            | "__pycache__"
            | ".next"
            | ".turbo"
            | "coverage"
            | "backup"
    )
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn blob_path(root: &FsPath, hash: &str) -> Result<PathBuf, String> {
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("Invalid SHA-256 blob identifier".to_string());
    }
    Ok(root.join("Blobs").join(&hash[..2]).join(hash))
}

fn verify_blob(path: &FsPath, expected_hash: &str, expected_size: u64) -> Result<(), String> {
    let metadata =
        fs::metadata(path).map_err(|error| format!("Blob metadata read failed: {error}"))?;
    if !metadata.is_file() || metadata.len() != expected_size {
        return Err("Existing blob has an unexpected file type or size".to_string());
    }
    let mut file = File::open(path).map_err(|error| format!("Blob open failed: {error}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(|error| format!("Blob read failed: {error}"))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    let actual = hex::encode(hasher.finalize());
    if actual != expected_hash {
        return Err("Existing blob failed SHA-256 verification".to_string());
    }
    Ok(())
}

fn store_blob(source: &FsPath, root: &FsPath, expected_size: u64) -> Result<String, String> {
    let temp_dir = root.join(".tmp");
    fs::create_dir_all(&temp_dir)
        .map_err(|error| format!("Blob staging directory creation failed: {error}"))?;
    let temp_path = temp_dir.join(Uuid::new_v4().to_string());
    let mut input =
        File::open(source).map_err(|error| format!("Source file open failed: {error}"))?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|error| format!("Blob staging file creation failed: {error}"))?;

    let result = (|| {
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        let mut total = 0u64;
        loop {
            let count = input
                .read(&mut buffer)
                .map_err(|error| format!("Source read failed: {error}"))?;
            if count == 0 {
                break;
            }
            total = total.saturating_add(count as u64);
            if total > MAX_FILE_BYTES {
                return Err("File exceeded the Snapshot per-file size limit".to_string());
            }
            hasher.update(&buffer[..count]);
            output
                .write_all(&buffer[..count])
                .map_err(|error| format!("Blob write failed: {error}"))?;
        }
        output
            .sync_all()
            .map_err(|error| format!("Blob flush failed: {error}"))?;
        if total != expected_size {
            return Err("Source file changed while Snapshot was being created".to_string());
        }
        let hash = hex::encode(hasher.finalize());
        let destination = blob_path(root, &hash)?;
        let parent = destination
            .parent()
            .ok_or_else(|| "Invalid blob destination".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("Blob directory creation failed: {error}"))?;

        if destination.exists() {
            verify_blob(&destination, &hash, total)?;
        } else {
            match fs::hard_link(&temp_path, &destination) {
                Ok(()) => {}
                Err(_) if destination.exists() => verify_blob(&destination, &hash, total)?,
                Err(error) => return Err(format!("Blob finalization failed: {error}")),
            }
        }
        Ok(hash)
    })();

    let _ = fs::remove_file(&temp_path);
    result
}

fn build_snapshot(
    project_id: &str,
    snapshot_id: &str,
    root_path: &str,
    storage: &FsPath,
) -> Result<(SnapshotManifest, String, u64), String> {
    let root = fs::canonicalize(root_path)
        .map_err(|error| format!("Project directory unavailable: {error}"))?;
    if !root.is_dir() {
        return Err("Project root is not a directory".to_string());
    }

    let mut builder = WalkBuilder::new(&root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .ignore(true)
        .follow_links(false)
        .filter_entry(should_visit);

    let mut files = Vec::new();
    let mut total_bytes = 0u64;

    for item in builder.build() {
        let entry = item.map_err(|error| format!("Workspace traversal failed: {error}"))?;
        if entry.depth() == 0 {
            continue;
        }
        let Some(kind) = entry.file_type() else {
            return Err(format!(
                "Unable to determine file type: {}",
                entry.path().display()
            ));
        };
        if !kind.is_file() || kind.is_symlink() {
            continue;
        }
        if files.len() >= MAX_FILES {
            return Err("Workspace exceeds the Snapshot file-count limit".to_string());
        }

        let metadata_before = fs::metadata(entry.path())
            .map_err(|error| format!("File metadata read failed: {error}"))?;
        let size = metadata_before.len();
        if size > MAX_FILE_BYTES {
            return Err(format!(
                "File exceeds the Snapshot per-file limit: {}",
                entry.path().display()
            ));
        }
        total_bytes = total_bytes.saturating_add(size);
        if total_bytes > MAX_TOTAL_BYTES {
            return Err("Workspace exceeds the Snapshot total-size limit".to_string());
        }

        let relative = entry
            .path()
            .strip_prefix(&root)
            .map_err(|_| "Workspace entry escaped the project root".to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        if relative.is_empty()
            || relative.starts_with('/')
            || relative.split('/').any(|part| part == "..")
        {
            return Err("Unsafe relative path encountered during Snapshot".to_string());
        }

        let modified_unix = metadata_before
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs());

        let hash = store_blob(entry.path(), storage, size)?;
        let metadata_after = fs::metadata(entry.path())
            .map_err(|error| format!("File metadata recheck failed: {error}"))?;
        if metadata_after.len() != size
            || metadata_after.modified().ok() != metadata_before.modified().ok()
        {
            return Err(format!("File changed during Snapshot creation: {relative}"));
        }

        files.push(SnapshotFile {
            path: relative,
            size_bytes: size,
            modified_unix,
            sha256: hash,
        });
    }

    files.sort_by(|left, right| left.path.cmp(&right.path));
    let created_at_unix = unix_now();
    let manifest = SnapshotManifest {
        version: 1,
        project_id: project_id.to_string(),
        snapshot_id: snapshot_id.to_string(),
        root_path: root.to_string_lossy().to_string(),
        created_at_unix,
        files,
    };
    let serialized = serde_json::to_vec(&manifest)
        .map_err(|error| format!("Manifest serialization failed: {error}"))?;
    let manifest_hash = hex::encode(Sha256::digest(serialized));
    let total_bytes = manifest.files.iter().map(|file| file.size_bytes).sum();
    Ok((manifest, manifest_hash, total_bytes))
}

pub async fn create_snapshot(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(request): Json<CreateSnapshotRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    // Blob files are materialized before their DB references are committed.
    // Hold this lock through the DB commit so orphan cleanup cannot delete them
    // in the gap between filesystem creation and snapshot_files insertion.
    let _storage_guard = state.snapshot_storage_lock.lock().await;
    let project = sqlx::query("SELECT root_path, name FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_optional(&state.agent_db)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(project) = project else {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    };
    let root_path: Option<String> = project.get("root_path");
    let Some(root_path) = root_path else {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Project directory is not connected",
        ));
    };
    let project_name: String = project.get("name");

    let name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("{project_name} Snapshot"));
    if name.len() > 200 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Snapshot name must be 200 characters or fewer",
        ));
    }
    let description = request.description.filter(|value| !value.trim().is_empty());
    if description.as_ref().is_some_and(|value| value.len() > 2000) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Snapshot description must be 2000 characters or fewer",
        ));
    }

    let snapshot_id = Uuid::new_v4().to_string();
    let storage = storage_root();
    let build_id = snapshot_id.clone();
    let build_project = project_id.clone();
    let build_root = root_path.clone();
    let result = tokio::task::spawn_blocking(move || {
        fs::create_dir_all(&storage)
            .map_err(|error| format!("Storage directory creation failed: {error}"))?;
        build_snapshot(&build_project, &build_id, &build_root, &storage)
    })
    .await
    .map_err(|error| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Snapshot task failed: {error}"),
        )
    })?
    .map_err(|error| api_error(StatusCode::BAD_REQUEST, error))?;

    let (manifest, manifest_hash, total_bytes) = result;
    let manifest_json = serde_json::to_string(&manifest)
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let mut tx = state
        .agent_db
        .begin()
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    sqlx::query(
        "INSERT INTO snapshots (id, project_id, name, description, root_path, created_at_unix, file_count, total_bytes, manifest_sha256, manifest_json, status) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'complete')"
    )
    .bind(&snapshot_id).bind(&project_id).bind(&name).bind(&description)
    .bind(&manifest.root_path).bind(manifest.created_at_unix as i64)
    .bind(manifest.files.len() as i64).bind(total_bytes as i64).bind(&manifest_hash).bind(&manifest_json)
    .execute(&mut *tx).await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    for file in &manifest.files {
        sqlx::query(
            "INSERT INTO snapshot_blobs (sha256, size_bytes) VALUES (?, ?) ON CONFLICT(sha256) DO NOTHING"
        )
        .bind(&file.sha256).bind(file.size_bytes as i64)
        .execute(&mut *tx).await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

        sqlx::query(
            "INSERT INTO snapshot_files (snapshot_id, path, size_bytes, modified_unix, blob_sha256) VALUES (?, ?, ?, ?, ?)"
        )
        .bind(&snapshot_id).bind(&file.path).bind(file.size_bytes as i64)
        .bind(file.modified_unix.map(|value| value as i64)).bind(&file.sha256)
        .execute(&mut *tx).await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    }

    agent_control::record_event_in_transaction(
        &mut tx, &project_id, "snapshot.created", Some(&snapshot_id),
        json!({"name":name,"file_count":manifest.files.len(),"total_bytes":total_bytes,"manifest_sha256":manifest_hash}),
    ).await.map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, format!("Snapshot audit recording failed: {error}")))?;
    tx.commit()
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    Ok(Json(json!({
        "id": snapshot_id,
        "project_id": project_id,
        "name": name,
        "file_count": manifest.files.len(),
        "total_bytes": total_bytes,
        "manifest_sha256": manifest_hash,
        "status": "complete",
        "audit_recorded": true
    })))
}

pub async fn list_snapshots(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Vec<Value>>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let rows = sqlx::query(
        "SELECT id, project_id, name, description, root_path, created_at_unix, file_count, total_bytes, manifest_sha256, status FROM snapshots WHERE project_id = ? ORDER BY created_at_unix DESC"
    )
    .bind(&project_id).fetch_all(&state.agent_db).await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let items = rows
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String, _>("id"),
                "project_id": row.get::<String, _>("project_id"),
                "name": row.get::<String, _>("name"),
                "description": row.get::<Option<String>, _>("description"),
                "root_path": row.get::<String, _>("root_path"),
                "created_at_unix": row.get::<i64, _>("created_at_unix"),
                "file_count": row.get::<i64, _>("file_count"),
                "total_bytes": row.get::<i64, _>("total_bytes"),
                "manifest_sha256": row.get::<String, _>("manifest_sha256"),
                "status": row.get::<String, _>("status")
            })
        })
        .collect();
    Ok(Json(items))
}

pub async fn get_snapshot(
    State(state): State<Arc<AppState>>,
    Path((project_id, snapshot_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let snapshot = sqlx::query(
        "SELECT id, project_id, name, description, root_path, created_at_unix, file_count, total_bytes, manifest_sha256, status FROM snapshots WHERE id = ? AND project_id = ?"
    )
    .bind(&snapshot_id).bind(&project_id).fetch_optional(&state.agent_db).await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(snapshot) = snapshot else {
        return Err(api_error(StatusCode::NOT_FOUND, "Snapshot not found"));
    };
    let rows = sqlx::query(
        "SELECT path, size_bytes, modified_unix, blob_sha256 FROM snapshot_files WHERE snapshot_id = ? ORDER BY path"
    )
    .bind(&snapshot_id).fetch_all(&state.agent_db).await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let files: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "path": row.get::<String, _>("path"),
                "size_bytes": row.get::<i64, _>("size_bytes"),
                "modified_unix": row.get::<Option<i64>, _>("modified_unix"),
                "sha256": row.get::<String, _>("blob_sha256")
            })
        })
        .collect();
    Ok(Json(json!({
        "snapshot": {
            "id": snapshot.get::<String, _>("id"),
            "project_id": snapshot.get::<String, _>("project_id"),
            "name": snapshot.get::<String, _>("name"),
            "description": snapshot.get::<Option<String>, _>("description"),
            "root_path": snapshot.get::<String, _>("root_path"),
            "created_at_unix": snapshot.get::<i64, _>("created_at_unix"),
            "file_count": snapshot.get::<i64, _>("file_count"),
            "total_bytes": snapshot.get::<i64, _>("total_bytes"),
            "manifest_sha256": snapshot.get::<String, _>("manifest_sha256"),
            "status": snapshot.get::<String, _>("status")
        },
        "files": files
    })))
}

pub async fn verify_snapshot(
    State(state): State<Arc<AppState>>,
    Path((project_id, snapshot_id)): Path<(String, String)>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let _storage_guard = state.snapshot_storage_lock.lock().await;
    let snapshot = sqlx::query(
        "SELECT manifest_sha256, manifest_json FROM snapshots WHERE id = ? AND project_id = ? AND status = 'complete'",
    )
    .bind(&snapshot_id)
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(snapshot) = snapshot else {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Complete Snapshot not found",
        ));
    };
    let expected_manifest_hash: String = snapshot.get("manifest_sha256");
    let manifest_json: Option<String> = snapshot.get("manifest_json");
    let rows = sqlx::query("SELECT path, size_bytes, blob_sha256 FROM snapshot_files WHERE snapshot_id = ? ORDER BY path")
        .bind(&snapshot_id).fetch_all(&state.agent_db).await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let expected_project_id = project_id.clone();
    let expected_snapshot_id = snapshot_id.clone();
    let storage = storage_root();
    let checks = tokio::task::spawn_blocking(move || {
        let mut verified = 0usize;
        let mut failures = Vec::new();
        let Some(manifest_json) = manifest_json else {
            failures.push(json!({ "error": "Snapshot manifest is missing; this legacy snapshot cannot be fully verified" }));
            return (verified, failures);
        };
        let actual_manifest_hash = hex::encode(Sha256::digest(manifest_json.as_bytes()));
        if actual_manifest_hash != expected_manifest_hash {
            failures.push(json!({
                "error": "Snapshot manifest SHA-256 mismatch",
                "expected": expected_manifest_hash,
                "actual": actual_manifest_hash
            }));
            return (verified, failures);
        }
        let manifest: SnapshotManifest = match serde_json::from_str(&manifest_json) {
            Ok(manifest) => manifest,
            Err(error) => {
                failures.push(json!({ "error": format!("Snapshot manifest is invalid JSON: {error}") }));
                return (verified, failures);
            }
        };
        if manifest.version != 1
            || manifest.project_id != expected_project_id
            || manifest.snapshot_id != expected_snapshot_id
        {
            failures.push(json!({
                "error": "Snapshot manifest version or identity does not match the requested Snapshot",
                "version": manifest.version,
                "project_id": manifest.project_id.as_str(),
                "snapshot_id": manifest.snapshot_id.as_str()
            }));
            return (verified, failures);
        }
        let mut manifest_files = manifest.files.clone();
        manifest_files.sort_by(|left, right| left.path.cmp(&right.path));
        if manifest_files.windows(2).any(|pair| pair[0].path == pair[1].path) {
            failures.push(json!({ "error": "Snapshot manifest contains duplicate paths" }));
            return (verified, failures);
        }
        for file in &manifest_files {
            if let Err(error) = safe_relative_path(&file.path) {
                failures.push(json!({ "path": file.path, "error": error }));
                return (verified, failures);
            }
        }
        if manifest_files.len() != rows.len() {
            failures.push(json!({
                "error": "Snapshot manifest file count does not match database metadata",
                "manifest_files": manifest_files.len(),
                "database_files": rows.len()
            }));
            return (verified, failures);
        }
        for (manifest_file, row) in manifest_files.iter().zip(rows.iter()) {
            let path: String = row.get("path");
            let size: i64 = row.get("size_bytes");
            let hash: String = row.get("blob_sha256");
            if manifest_file.path != path
                || manifest_file.size_bytes != size.max(0) as u64
                || manifest_file.sha256 != hash
            {
                failures.push(json!({
                    "path": path,
                    "error": "Manifest entry does not match database metadata"
                }));
                continue;
            }
            match blob_path(&storage, &hash).and_then(|path_on_disk| {
                verify_blob(&path_on_disk, &hash, size.max(0) as u64)?;
                Ok(())
            }) {
                Ok(()) => verified += 1,
                Err(error) => failures.push(json!({ "path": path, "sha256": hash, "error": error })),
            }
        }
        (verified, failures)
    })
    .await
    .map_err(|error| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Verification task failed: {error}"),
        )
    })?;

    Ok(Json(json!({
        "snapshot_id": snapshot_id,
        "verified_files": checks.0,
        "failed_files": checks.1.len(),
        "valid": checks.1.is_empty(),
        "failures": checks.1
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("crai-snapshot-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).expect("create test directory");
            Self(path)
        }

        fn path(&self) -> &FsPath {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn store_blob_creates_content_addressed_blob() {
        let temp = TestDir::new();
        let source = temp.path().join("source.bin");
        let storage = temp.path().join("storage");
        let payload = b"CRAI snapshot payload";
        fs::write(&source, payload).expect("write source");

        let hash = store_blob(&source, &storage, payload.len() as u64).expect("store blob");
        let destination = blob_path(&storage, &hash).expect("blob path");

        assert_eq!(hash, hex::encode(Sha256::digest(payload)));
        assert_eq!(fs::read(&destination).expect("read blob"), payload);
        verify_blob(&destination, &hash, payload.len() as u64).expect("verify blob");
    }

    #[test]
    fn store_blob_deduplicates_identical_content() {
        let temp = TestDir::new();
        let first = temp.path().join("first.bin");
        let second = temp.path().join("second.bin");
        let storage = temp.path().join("storage");
        let payload = b"same content";

        fs::write(&first, payload).expect("write first source");
        fs::write(&second, payload).expect("write second source");

        let first_hash =
            store_blob(&first, &storage, payload.len() as u64).expect("store first blob");
        let second_hash =
            store_blob(&second, &storage, payload.len() as u64).expect("store second blob");

        assert_eq!(first_hash, second_hash);
        let blob = blob_path(&storage, &first_hash).expect("blob path");
        verify_blob(&blob, &first_hash, payload.len() as u64).expect("verify deduplicated blob");
    }

    #[test]
    fn verify_blob_detects_corrupted_content() {
        let temp = TestDir::new();
        let blob = temp.path().join("blob");
        let original = b"original";
        let hash = hex::encode(Sha256::digest(original));
        fs::write(&blob, original).expect("write blob");

        let mut file = OpenOptions::new()
            .append(true)
            .open(&blob)
            .expect("open blob");
        file.write_all(b"-corruption").expect("corrupt blob");

        assert!(verify_blob(&blob, &hash, original.len() as u64).is_err());
    }

    #[test]
    fn blob_path_rejects_invalid_hashes() {
        let temp = TestDir::new();
        assert!(blob_path(temp.path(), "../escape").is_err());
        assert!(blob_path(temp.path(), "not-a-sha256").is_err());
        assert!(blob_path(temp.path(), &"g".repeat(64)).is_err());
    }

    #[test]
    fn manifest_hash_detects_serialized_content_changes() {
        let manifest = SnapshotManifest {
            version: 1,
            project_id: "project-1".to_string(),
            snapshot_id: "snapshot-1".to_string(),
            root_path: "/workspace".to_string(),
            created_at_unix: 1_800_000_000,
            files: vec![SnapshotFile {
                path: "src/main.rs".to_string(),
                size_bytes: 4,
                modified_unix: Some(1_800_000_000),
                sha256: hex::encode(Sha256::digest(b"code")),
            }],
        };

        let serialized = serde_json::to_vec(&manifest).expect("serialize manifest");
        let expected = hex::encode(Sha256::digest(&serialized));
        let decoded: SnapshotManifest =
            serde_json::from_slice(&serialized).expect("deserialize manifest");
        assert_eq!(decoded, manifest);

        let mut tampered = decoded;
        tampered.files[0].size_bytes += 1;
        let tampered_json = serde_json::to_vec(&tampered).expect("serialize tampered manifest");
        let actual = hex::encode(Sha256::digest(&tampered_json));
        assert_ne!(actual, expected);
    }

    #[test]
    fn safe_relative_path_rejects_parent_and_absolute_paths() {
        assert!(safe_relative_path("../outside.txt").is_err());
        assert!(safe_relative_path("").is_err());
        assert!(safe_relative_path("/absolute/path").is_err());
        assert!(safe_relative_path("src/main.rs").is_ok());
    }

    #[test]
    fn rollback_restores_original_when_replacement_was_never_placed() {
        let temp = TestDir::new();
        let target = temp.path().join("project/file.txt");
        let backup = temp.path().join("backup/file.txt");
        fs::create_dir_all(target.parent().unwrap()).expect("create target directory");
        fs::create_dir_all(backup.parent().unwrap()).expect("create backup directory");
        fs::write(&backup, b"original").expect("write backed-up original");

        let entries = vec![RestoreEntry {
            target: target.clone(),
            backup: Some(backup.clone()),
            placed: false,
        }];

        let failures = rollback_restore(&entries);
        assert!(failures.is_empty());
        assert_eq!(
            fs::read(&target).expect("read restored original"),
            b"original"
        );
        assert!(!backup.exists());
    }

    #[test]
    fn rollback_keeps_backup_when_original_cannot_be_restored() {
        let temp = TestDir::new();
        let target = temp.path().join("project");
        let backup = temp.path().join("backup/file.txt");
        fs::create_dir_all(&target).expect("create conflicting target directory");
        fs::create_dir_all(backup.parent().unwrap()).expect("create backup directory");
        fs::write(&backup, b"original").expect("write backed-up original");

        let entries = vec![RestoreEntry {
            target: target.clone(),
            backup: Some(backup.clone()),
            placed: false,
        }];

        let failures = rollback_restore(&entries);
        assert_eq!(failures.len(), 1);
        assert!(
            backup.exists(),
            "backup must remain available for manual recovery"
        );
    }

    #[test]
    fn restore_preflight_rejects_corrupt_blob_without_modifying_project() {
        let temp = TestDir::new();
        let root = temp.path().join("project");
        let storage = temp.path().join("storage");
        fs::create_dir_all(&root).expect("create project");
        fs::write(root.join("a.txt"), b"original-a").expect("write original a");
        fs::write(root.join("b.txt"), b"original-b").expect("write original b");

        let first_source = temp.path().join("snapshot-a.txt");
        let second_source = temp.path().join("snapshot-b.txt");
        fs::write(&first_source, b"snapshot-a").expect("write snapshot a");
        fs::write(&second_source, b"snapshot-b").expect("write snapshot b");

        let first_hash = store_blob(&first_source, &storage, 10).expect("store blob a");
        let second_hash = store_blob(&second_source, &storage, 10).expect("store blob b");
        let second_blob = blob_path(&storage, &second_hash).expect("blob b path");
        fs::write(&second_blob, b"tampered").expect("corrupt blob b");

        let files = vec![
            SnapshotFile {
                path: "a.txt".to_string(),
                size_bytes: 10,
                modified_unix: None,
                sha256: first_hash,
            },
            SnapshotFile {
                path: "b.txt".to_string(),
                size_bytes: 10,
                modified_unix: None,
                sha256: second_hash,
            },
        ];

        let result = restore_snapshot_files(root.to_str().unwrap(), &storage, &files);

        assert!(result.is_err(), "corrupt blob must abort Restore");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"original-a");
        assert_eq!(fs::read(root.join("b.txt")).unwrap(), b"original-b");
    }

    #[test]
    fn restore_rolls_back_earlier_files_when_a_later_target_is_invalid() {
        let temp = TestDir::new();
        let root = temp.path().join("project");
        let storage = temp.path().join("storage");
        fs::create_dir_all(&root).expect("create project");
        fs::write(root.join("a.txt"), b"original-a").expect("write original a");
        fs::write(root.join("blocked"), b"not-a-directory").expect("write blocking file");

        let first_source = temp.path().join("snapshot-a.txt");
        let second_source = temp.path().join("snapshot-child.txt");
        fs::write(&first_source, b"snapshot-a").expect("write snapshot a");
        fs::write(&second_source, b"snapshot-child").expect("write snapshot child");

        let first_hash = store_blob(&first_source, &storage, 10).expect("store blob a");
        let second_hash = store_blob(&second_source, &storage, 14).expect("store blob child");
        let files = vec![
            SnapshotFile {
                path: "a.txt".to_string(),
                size_bytes: 10,
                modified_unix: None,
                sha256: first_hash,
            },
            SnapshotFile {
                path: "blocked/child.txt".to_string(),
                size_bytes: 14,
                modified_unix: None,
                sha256: second_hash,
            },
        ];

        let result = restore_snapshot_files(root.to_str().unwrap(), &storage, &files);

        assert!(result.is_err(), "invalid later target must fail Restore");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"original-a");
        assert_eq!(fs::read(root.join("blocked")).unwrap(), b"not-a-directory");
    }

    #[test]
    fn restore_overlay_preserves_untracked_files_and_backs_up_overwritten_files() {
        let temp = TestDir::new();
        let root = temp.path().join("project");
        let storage = temp.path().join("storage");
        fs::create_dir_all(root.join("src")).expect("create project");
        fs::write(root.join("src/main.rs"), b"current").expect("write current file");
        fs::write(root.join("untracked.txt"), b"keep me").expect("write untracked file");

        let source = temp.path().join("snapshot-main.rs");
        fs::write(&source, b"snapshot").expect("write snapshot source");
        let hash = store_blob(&source, &storage, 8).expect("store snapshot blob");
        let files = vec![SnapshotFile {
            path: "src/main.rs".to_string(),
            size_bytes: 8,
            modified_unix: None,
            sha256: hash,
        }];

        let (count, backup) =
            restore_snapshot_files(root.to_str().unwrap(), &storage, &files).expect("restore");
        assert_eq!(count, 1);
        assert_eq!(fs::read(root.join("src/main.rs")).unwrap(), b"snapshot");
        assert_eq!(fs::read(root.join("untracked.txt")).unwrap(), b"keep me");
        assert_eq!(fs::read(backup.join("src/main.rs")).unwrap(), b"current");
    }
}

#[derive(Debug, Deserialize)]
pub struct RestoreSnapshotRequest {
    confirm: bool,
}

fn safe_relative_path(value: &str) -> Result<PathBuf, String> {
    let path = FsPath::new(value);
    if value.is_empty()
        || path.is_absolute()
        || value.contains('\0')
        || path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(format!("Unsafe Snapshot path: {value}"));
    }
    Ok(path.to_path_buf())
}

fn check_restore_path(root: &FsPath, target: &FsPath) -> Result<(), String> {
    let relative = target
        .strip_prefix(root)
        .map_err(|_| "Restore target escaped project root".to_string())?;
    let mut current = root.to_path_buf();
    let components: Vec<_> = relative.components().collect();

    for (index, component) in components.iter().enumerate() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!("Restore refuses symlink: {}", current.display()));
            }
            Ok(metadata) if index + 1 < components.len() && !metadata.is_dir() => {
                return Err(format!(
                    "Restore parent is not a directory: {}",
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("Restore path inspection failed: {error}"));
            }
        }
    }
    Ok(())
}

#[derive(Debug)]
struct RestoreEntry {
    target: PathBuf,
    backup: Option<PathBuf>,
    placed: bool,
}

fn rollback_restore(applied: &[RestoreEntry]) -> Vec<String> {
    let mut failures = Vec::new();

    for entry in applied.iter().rev() {
        if entry.placed {
            if let Err(error) = fs::remove_file(&entry.target) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    failures.push(format!(
                        "Could not remove restored file {}: {error}",
                        entry.target.display()
                    ));
                    continue;
                }
            }
        }

        if let Some(backup_path) = &entry.backup {
            if let Err(error) = fs::rename(backup_path, &entry.target) {
                failures.push(format!(
                    "Could not restore original file {} from {}: {error}",
                    entry.target.display(),
                    backup_path.display()
                ));
            }
        }
    }

    failures
}

fn restore_snapshot_files(
    root_path: &str,
    storage: &FsPath,
    files: &[SnapshotFile],
) -> Result<(usize, PathBuf), String> {
    if files.len() > MAX_FILES {
        return Err("Snapshot exceeds Restore file-count limit".to_string());
    }

    let root = fs::canonicalize(root_path)
        .map_err(|error| format!("Project directory unavailable: {error}"))?;
    if !root.is_dir() {
        return Err("Project root is not a directory".to_string());
    }

    let parent = root
        .parent()
        .ok_or_else(|| "Project root has no safe parent".to_string())?;
    let restore_id = Uuid::new_v4();
    let staging = parent.join(format!(".crai-restore-staging-{restore_id}"));
    let backup = parent.join(format!(".crai-restore-backup-{restore_id}"));

    fs::create_dir(&staging).map_err(|error| format!("Staging creation failed: {error}"))?;
    if let Err(error) = fs::create_dir(&backup) {
        let _ = fs::remove_dir_all(&staging);
        return Err(format!("Backup creation failed: {error}"));
    }

    let mut staged = Vec::with_capacity(files.len());
    let mut total_bytes = 0u64;

    let stage_result = (|| {
        for file in files {
            let relative = safe_relative_path(&file.path)?;
            total_bytes = total_bytes.saturating_add(file.size_bytes);
            if total_bytes > MAX_TOTAL_BYTES {
                return Err("Snapshot exceeds Restore size limit".to_string());
            }

            let blob = blob_path(storage, &file.sha256)?;
            verify_blob(&blob, &file.sha256, file.size_bytes)?;

            let staged_file = staging.join(&relative);
            fs::create_dir_all(
                staged_file
                    .parent()
                    .ok_or_else(|| "Invalid staging path".to_string())?,
            )
            .map_err(|error| format!("Staging directory creation failed: {error}"))?;

            let mut input =
                File::open(&blob).map_err(|error| format!("Blob open failed: {error}"))?;
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&staged_file)
                .map_err(|error| format!("Staging file creation failed: {error}"))?;
            std::io::copy(&mut input, &mut output)
                .map_err(|error| format!("Staging copy failed: {error}"))?;
            output
                .sync_all()
                .map_err(|error| format!("Staging flush failed: {error}"))?;
            staged.push((relative, staged_file));
        }
        Ok(())
    })();

    if let Err(error) = stage_result {
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_dir_all(&backup);
        return Err(error);
    }

    let mut applied: Vec<RestoreEntry> = Vec::new();
    let apply_result = (|| {
        for (relative, staged_file) in &staged {
            let target = root.join(relative);
            check_restore_path(&root, &target)?;

            let target_parent = target
                .parent()
                .ok_or_else(|| "Invalid restore target".to_string())?;
            fs::create_dir_all(target_parent)
                .map_err(|error| format!("Target directory creation failed: {error}"))?;
            check_restore_path(&root, &target)?;

            let saved = match fs::symlink_metadata(&target) {
                Ok(metadata) => {
                    if !metadata.is_file() || metadata.file_type().is_symlink() {
                        return Err(format!(
                            "Restore target is not a regular file: {}",
                            target.display()
                        ));
                    }

                    let backup_file = backup.join(relative);
                    fs::create_dir_all(
                        backup_file
                            .parent()
                            .ok_or_else(|| "Invalid backup path".to_string())?,
                    )
                    .map_err(|error| format!("Backup directory creation failed: {error}"))?;
                    fs::rename(&target, &backup_file)
                        .map_err(|error| format!("Existing file backup failed: {error}"))?;
                    Some(backup_file)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(format!("Target inspection failed: {error}"));
                }
            };

            // Record the transaction immediately after the original is backed up,
            // before attempting to place the replacement file.
            let entry_index = applied.len();
            applied.push(RestoreEntry {
                target: target.clone(),
                backup: saved,
                placed: false,
            });

            fs::rename(staged_file, &target)
                .map_err(|error| format!("Restore placement failed: {error}"))?;
            applied[entry_index].placed = true;
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&staging);
    if let Err(error) = apply_result {
        let rollback_failures = rollback_restore(&applied);
        if rollback_failures.is_empty() {
            let _ = fs::remove_dir_all(&backup);
            return Err(error);
        }

        return Err(format!(
            "{error}; rollback incomplete, original files retained where possible in {}: {}",
            backup.display(),
            rollback_failures.join("; ")
        ));
    }

    Ok((staged.len(), backup))
}

pub async fn restore_snapshot(
    State(state): State<Arc<AppState>>,
    Path((project_id, snapshot_id)): Path<(String, String)>,
    Json(request): Json<RestoreSnapshotRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    // Keep referenced blobs alive until the restore has finished reading them.
    let _storage_guard = state.snapshot_storage_lock.lock().await;
    if !request.confirm {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Restore requires confirm=true",
        ));
    }

    let project = sqlx::query("SELECT root_path FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_optional(&state.agent_db)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(project) = project else {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    };

    let root_path: Option<String> = project.get("root_path");
    let Some(root_path) = root_path else {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Project directory is not connected",
        ));
    };

    let snapshot = sqlx::query(
        "SELECT root_path, manifest_sha256, manifest_json FROM snapshots WHERE id = ? AND project_id = ? AND status = 'complete'",
    )
    .bind(&snapshot_id)
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let Some(snapshot) = snapshot else {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "Complete Snapshot not found",
        ));
    };

    let snapshot_root: String = snapshot.get("root_path");
    let manifest_hash: String = snapshot.get("manifest_sha256");
    let manifest_json: Option<String> = snapshot.get("manifest_json");
    let Some(manifest_json) = manifest_json else {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Snapshot manifest is missing",
        ));
    };

    if hex::encode(Sha256::digest(manifest_json.as_bytes())) != manifest_hash {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Snapshot manifest SHA-256 mismatch",
        ));
    }

    let manifest: SnapshotManifest = serde_json::from_str(&manifest_json).map_err(|error| {
        api_error(
            StatusCode::CONFLICT,
            format!("Invalid Snapshot manifest: {error}"),
        )
    })?;
    let canonical_root = fs::canonicalize(&root_path).map_err(|error| {
        api_error(
            StatusCode::CONFLICT,
            format!("Project directory unavailable: {error}"),
        )
    })?;
    let manifest_root = fs::canonicalize(&snapshot_root).map_err(|error| {
        api_error(
            StatusCode::CONFLICT,
            format!("Snapshot root unavailable: {error}"),
        )
    })?;

    if canonical_root != manifest_root
        || manifest.project_id != project_id
        || manifest.snapshot_id != snapshot_id
        || manifest.root_path != manifest_root.to_string_lossy()
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Snapshot identity or project root does not match",
        ));
    }

    let rows = sqlx::query(
        "SELECT path, size_bytes, modified_unix, blob_sha256 FROM snapshot_files WHERE snapshot_id = ? ORDER BY path",
    )
    .bind(&snapshot_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let db_files: Vec<SnapshotFile> = rows
        .into_iter()
        .map(|row| SnapshotFile {
            path: row.get("path"),
            size_bytes: row.get::<i64, _>("size_bytes").max(0) as u64,
            modified_unix: row
                .get::<Option<i64>, _>("modified_unix")
                .map(|value| value.max(0) as u64),
            sha256: row.get("blob_sha256"),
        })
        .collect();

    if manifest.version != 1 {
        return Err(api_error(
            StatusCode::CONFLICT,
            format!(
                "Unsupported Snapshot manifest version: {}",
                manifest.version
            ),
        ));
    }
    if manifest.files.len() > MAX_FILES {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Snapshot manifest exceeds the restore file-count limit",
        ));
    }
    let mut manifest_files = manifest.files.clone();
    manifest_files.sort_by(|left, right| left.path.cmp(&right.path));
    if manifest_files
        .windows(2)
        .any(|pair| pair[0].path == pair[1].path)
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Snapshot manifest contains duplicate paths",
        ));
    }
    for file in &manifest_files {
        safe_relative_path(&file.path).map_err(|error| api_error(StatusCode::CONFLICT, error))?;
    }
    if manifest_files != db_files {
        return Err(api_error(
            StatusCode::CONFLICT,
            "Snapshot manifest does not match database metadata",
        ));
    }

    let storage = storage_root();
    let restore_root = root_path.clone();
    let (restored_files, backup_path) = tokio::task::spawn_blocking(move || {
        restore_snapshot_files(&restore_root, &storage, &db_files)
    })
    .await
    .map_err(|error| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Restore task failed: {error}"),
        )
    })?
    .map_err(|error| api_error(StatusCode::CONFLICT, error))?;

    let audit_recorded = agent_control::record_event(
        &state,
        &project_id,
        "snapshot.restored",
        Some(&snapshot_id),
        json!({"restored_files":restored_files,"mode":"overlay","preserved_untracked_files":true}),
    )
    .await
    .is_ok();
    Ok(Json(json!({
        "success": true,
        "snapshot_id": snapshot_id,
        "restored_files": restored_files,
        "audit_recorded": audit_recorded,
        "mode": "overlay",
        "preserved_untracked_files": true,
        "backup_path": backup_path,
        "message": "Snapshot files restored. Files absent from the Snapshot were left unchanged."
    })))
}

/// Remove content-addressed Snapshot blobs that are no longer referenced by any
/// Snapshot. Database rows are deleted only after the corresponding file has
/// been removed (or confirmed absent), so an interrupted cleanup is retryable.
/// Remove finalized blob files that have no metadata row. This repairs the
/// crash window where a blob was written successfully but the Snapshot DB
/// transaction never committed. Call only during startup or while holding the
/// AppState Snapshot storage lock.
pub async fn collect_unregistered_blob_files(pool: &sqlx::SqlitePool) -> Result<u64, String> {
    let root = storage_root().join("Blobs");
    if !root.exists() {
        return Ok(0);
    }
    let mut conn = pool.acquire().await.map_err(|error| error.to_string())?;
    let mut pending = vec![root];
    let mut removed = 0u64;
    while let Some(directory) = pending.pop() {
        let entries = fs::read_dir(&directory)
            .map_err(|error| format!("Blob directory read failed: {error}"))?;
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let file_type = entry.file_type().map_err(|error| error.to_string())?;
            if file_type.is_dir() {
                pending.push(entry.path());
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Some(hash) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            let registered = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM snapshot_blobs WHERE sha256 = ?",
            )
            .bind(&hash)
            .fetch_one(&mut *conn)
            .await
            .map_err(|error| error.to_string())?;
            if registered == 0 {
                fs::remove_file(entry.path())
                    .map_err(|error| format!("Unregistered blob removal failed: {error}"))?;
                removed = removed.saturating_add(1);
            }
        }
    }
    Ok(removed)
}

pub async fn collect_orphaned_blobs(pool: &sqlx::SqlitePool) -> Result<u64, String> {
    // Keep the single Agent DB connection for the entire select/delete sequence.
    // This serializes cleanup against snapshot creation on this pool and prevents
    // deleting a blob after a concurrent request has attached a new reference.
    let mut conn = pool.acquire().await.map_err(|error| error.to_string())?;
    let rows = sqlx::query(
        "SELECT sha256 FROM snapshot_blobs
         WHERE NOT EXISTS (
             SELECT 1 FROM snapshot_files WHERE snapshot_files.blob_sha256 = snapshot_blobs.sha256
         )",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|error| error.to_string())?;
    let storage = storage_root();
    let mut reclaimed = 0u64;
    for row in rows {
        let hash: String = row.get("sha256");
        let path = blob_path(&storage, &hash)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Failed to remove orphaned Snapshot blob {hash}: {error}"
                ));
            }
        }
        sqlx::query(
            "DELETE FROM snapshot_blobs WHERE sha256 = ?
             AND NOT EXISTS (SELECT 1 FROM snapshot_files WHERE blob_sha256 = ?)",
        )
        .bind(&hash)
        .bind(&hash)
        .execute(&mut *conn)
        .await
        .map_err(|error| error.to_string())?;
        reclaimed = reclaimed.saturating_add(1);
    }
    Ok(reclaimed)
}
