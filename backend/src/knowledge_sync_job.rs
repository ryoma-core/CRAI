use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncJobRecord {
    pub schema_version: u32,
    pub job_id: String,
    pub status: String,
    pub stage: String,
    pub pause_requested: bool,
    pub resumable: bool,
    pub started_at_unix: u64,
    pub updated_at_unix: u64,
    pub last_error: Option<String>,
    #[serde(default)]
    pub pause_reason: Option<String>,
}

fn validate_record(record: &SyncJobRecord) -> Result<(), String> {
    if record.schema_version != 1 {
        return Err(format!(
            "Unsupported Sync job state schema version: {}",
            record.schema_version
        ));
    }
    if Uuid::parse_str(&record.job_id).is_err() {
        return Err("Sync job state contains an invalid job_id".into());
    }
    if !matches!(
        record.status.as_str(),
        "running" | "interrupted" | "paused" | "failed" | "completed"
    ) {
        return Err("Sync job state contains an unsupported status".into());
    }
    if record.stage.trim().is_empty()
        || record.stage.len() > 128
        || record.stage.chars().any(char::is_control)
    {
        return Err("Sync job state contains an invalid stage".into());
    }
    if record
        .pause_reason
        .as_deref()
        .is_some_and(|reason| !matches!(reason, "operator" | "resource_pressure"))
    {
        return Err("Sync job state contains an unsupported pause reason".into());
    }
    Ok(())
}

#[derive(Clone)]
pub struct SyncJobManager {
    root: PathBuf,
    current: Arc<Mutex<Option<SyncJobRecord>>>,
}

impl SyncJobManager {
    pub fn open(knowledge_root: &Path) -> Result<Self, String> {
        let root = knowledge_root.join("State").join("SyncJobs");
        fs::create_dir_all(&root)
            .map_err(|error| format!("Sync job state directory creation failed: {error}"))?;
        let current_path = root.join("current.json");
        let mut current = if current_path.is_file() {
            let bytes = fs::read(&current_path)
                .map_err(|error| format!("Sync job state read failed: {error}"))?;
            let record = serde_json::from_slice::<SyncJobRecord>(&bytes)
                .map_err(|error| format!("Sync job state is invalid: {error}"))?;
            validate_record(&record)?;
            Some(record)
        } else {
            None
        };

        // A second Backend may start while another process still owns the
        // Knowledge build lock. Do not misclassify that live job as interrupted.
        // A missing/stale lock means the previous owner is gone and checkpoints
        // can be used to resume the persisted job.
        let active_build_owner = if current
            .as_ref()
            .is_some_and(|record| record.status == "running")
        {
            crate::pipeline::knowledge_build_lock_is_active(knowledge_root)?
        } else {
            false
        };
        if let Some(record) = current.as_mut() {
            if record.status == "running" && !active_build_owner {
                record.status = "interrupted".into();
                record.pause_requested = false;
                record.resumable = true;
                record.updated_at_unix = now_unix();
                append_event(
                    &root,
                    &json!({
                        "event": "recovered_after_backend_restart",
                        "job_id": record.job_id,
                        "stage": record.stage,
                        "at_unix": record.updated_at_unix
                    }),
                )?;
                write_record(&current_path, record)?;
            }
        }

        Ok(Self {
            root,
            current: Arc::new(Mutex::new(current)),
        })
    }

    pub fn begin(&self) -> Result<SyncJobRecord, String> {
        let mut guard = self
            .current
            .lock()
            .map_err(|_| "Sync job state lock poisoned".to_string())?;
        let mut record = match guard.as_ref() {
            Some(existing) if existing.status == "running" => {
                return Err(format!(
                    "Knowledge Sync job {} is already running",
                    existing.job_id
                ))
            }
            Some(existing)
                if existing.status == "paused"
                    || existing.status == "interrupted"
                    || (existing.status == "failed" && existing.resumable) =>
            {
                let mut resumed = existing.clone();
                resumed.status = "running".into();
                resumed.pause_requested = false;
                resumed.resumable = true;
                resumed.last_error = None;
                resumed.pause_reason = None;
                resumed.updated_at_unix = now_unix();
                resumed
            }
            _ => SyncJobRecord {
                schema_version: 1,
                job_id: Uuid::new_v4().to_string(),
                status: "running".into(),
                stage: "starting".into(),
                pause_requested: false,
                resumable: true,
                started_at_unix: now_unix(),
                updated_at_unix: now_unix(),
                last_error: None,
                pause_reason: None,
            },
        };
        record.status = "running".into();
        record.updated_at_unix = now_unix();
        self.persist_event(&json!({
            "event": "started_or_resumed",
            "job_id": record.job_id,
            "stage": record.stage,
            "at_unix": record.updated_at_unix
        }))?;
        self.persist(&record)?;
        *guard = Some(record.clone());
        Ok(record)
    }

    pub fn set_stage(&self, stage: &str) -> Result<(), String> {
        if stage.trim().is_empty() || stage.len() > 128 || stage.chars().any(char::is_control) {
            return Err("Knowledge Sync stage must contain 1..=128 printable bytes".into());
        }
        let mut guard = self
            .current
            .lock()
            .map_err(|_| "Sync job state lock poisoned".to_string())?;
        let Some(existing) = guard.as_ref() else {
            return Ok(());
        };
        if existing.status != "running" {
            return Ok(());
        }
        let mut updated = existing.clone();
        updated.stage = stage.to_string();
        updated.updated_at_unix = now_unix();
        self.persist(&updated)?;
        *guard = Some(updated);
        Ok(())
    }

    pub fn pause_requested(&self) -> bool {
        self.current
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|record| record.pause_requested))
            .unwrap_or(false)
    }

    pub fn request_pause(&self) -> Result<SyncJobRecord, String> {
        self.request_pause_with_reason("operator")
    }

    pub fn request_pause_for_resource_pressure(&self) -> Result<SyncJobRecord, String> {
        self.request_pause_with_reason("resource_pressure")
    }

    fn request_pause_with_reason(&self, reason: &str) -> Result<SyncJobRecord, String> {
        let mut guard = self
            .current
            .lock()
            .map_err(|_| "Sync job state lock poisoned".to_string())?;
        let existing = guard.as_ref().ok_or("No Knowledge Sync job exists")?;
        if existing.status != "running" {
            return Err(format!("Cannot pause a job in '{}' state", existing.status));
        }
        let mut updated = existing.clone();
        updated.pause_requested = true;
        updated.pause_reason = Some(reason.to_string());
        updated.updated_at_unix = now_unix();
        self.persist_event(&json!({
            "event": "pause_requested",
            "reason": reason,
            "job_id": updated.job_id,
            "stage": updated.stage,
            "at_unix": updated.updated_at_unix
        }))?;
        self.persist(&updated)?;
        *guard = Some(updated.clone());
        Ok(updated)
    }

    pub fn mark_paused(&self) -> Result<(), String> {
        self.update(|record| {
            record.status = "paused".into();
            record.pause_requested = false;
            record.resumable = true;
            record.updated_at_unix = now_unix();
        })
    }

    pub fn complete(&self) -> Result<(), String> {
        self.update(|record| {
            record.status = "completed".into();
            record.stage = "completed".into();
            record.pause_requested = false;
            record.resumable = false;
            record.last_error = None;
            record.updated_at_unix = now_unix();
        })
    }

    pub fn fail(&self, error: &str) -> Result<(), String> {
        self.update(|record| {
            record.status = "failed".into();
            record.pause_requested = false;
            record.resumable = true;
            record.last_error = Some(error.to_string());
            record.updated_at_unix = now_unix();
        })
    }

    pub fn snapshot(&self) -> Result<Option<SyncJobRecord>, String> {
        self.current
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| "Sync job state lock poisoned".to_string())
    }

    fn update(&self, mutate: impl FnOnce(&mut SyncJobRecord)) -> Result<(), String> {
        let mut guard = self
            .current
            .lock()
            .map_err(|_| "Sync job state lock poisoned".to_string())?;
        let existing = guard.as_ref().ok_or("No Knowledge Sync job exists")?;
        let mut updated = existing.clone();
        mutate(&mut updated);
        self.persist(&updated)?;
        *guard = Some(updated);
        Ok(())
    }

    fn persist(&self, record: &SyncJobRecord) -> Result<(), String> {
        write_record(&self.root.join("current.json"), record)
    }

    fn persist_event(&self, event: &serde_json::Value) -> Result<(), String> {
        append_event(&self.root, event)
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn write_record(path: &Path, record: &SyncJobRecord) -> Result<(), String> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "Sync job state path has no valid file name".to_string())?;
    let temporary = path.with_file_name(format!(".{file_name}.{}.tmp", Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(record)
        .map_err(|error| format!("Sync job state serialization failed: {error}"))?;
    let write_result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| format!("Sync job temporary state creation failed: {error}"))?;
        file.write_all(&bytes)
            .and_then(|_| file.write_all(b"\n"))
            .and_then(|_| file.sync_all())
            .map_err(|error| format!("Sync job state durability write failed: {error}"))?;
        drop(file);
        fs::rename(&temporary, path)
            .map_err(|error| format!("Sync job state publication failed: {error}"))
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

fn append_event(root: &Path, event: &serde_json::Value) -> Result<(), String> {
    let path = root.join("events.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("Sync job event log open failed: {error}"))?;
    serde_json::to_writer(&mut file, event)
        .map_err(|error| format!("Sync job event serialization failed: {error}"))?;
    file.write_all(b"\n")
        .and_then(|_| file.flush())
        .and_then(|_| file.sync_all())
        .map_err(|error| format!("Sync job event durability write failed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);
    impl TestDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("crai-sync-job-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn open_rejects_unknown_or_malformed_persisted_job_state() {
        let temp = TestDirectory::new();
        let state_dir = temp.path().join("State").join("SyncJobs");
        fs::create_dir_all(&state_dir).unwrap();
        let state_path = state_dir.join("current.json");
        let mut record = SyncJobRecord {
            schema_version: 1,
            job_id: Uuid::new_v4().to_string(),
            status: "running".into(),
            stage: "embedding".into(),
            pause_requested: false,
            resumable: true,
            started_at_unix: 1,
            updated_at_unix: 1,
            last_error: None,
            pause_reason: None,
        };

        record.status = "unknown".into();
        fs::write(&state_path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(SyncJobManager::open(temp.path()).is_err());

        record.status = "running".into();
        record.schema_version = 2;
        fs::write(&state_path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(SyncJobManager::open(temp.path()).is_err());

        record.schema_version = 1;
        record.job_id = "not-a-uuid".into();
        fs::write(&state_path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(SyncJobManager::open(temp.path()).is_err());
    }

    #[test]
    fn concurrent_begin_calls_on_shared_manager_create_exactly_one_running_job() {
        let temp = TestDirectory::new();
        let manager = SyncJobManager::open(temp.path()).unwrap();
        let workers = (0..16)
            .map(|_| {
                let manager = manager.clone();
                std::thread::spawn(move || manager.begin().is_ok())
            })
            .collect::<Vec<_>>();
        let successful_begins = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|started| *started)
            .count();
        assert_eq!(successful_begins, 1);
        let snapshot = manager.snapshot().unwrap().unwrap();
        assert_eq!(snapshot.status, "running");
        assert!(snapshot.resumable);
    }

    #[test]
    fn second_backend_start_does_not_interrupt_job_with_live_build_lock() {
        let temp = TestDirectory::new();
        let manager = SyncJobManager::open(temp.path()).unwrap();
        let started = manager.begin().unwrap();
        manager.set_stage("embedding").unwrap();
        drop(manager);

        let state_dir = temp.path().join("State");
        fs::create_dir_all(&state_dir).unwrap();
        let lock = serde_json::json!({
            "pid": std::process::id(),
            "created_at_unix": now_unix(),
            "token": Uuid::new_v4().to_string()
        });
        fs::write(
            state_dir.join("knowledge-build.lock"),
            serde_json::to_vec(&lock).unwrap(),
        )
        .unwrap();

        let second_backend = SyncJobManager::open(temp.path()).unwrap();
        let snapshot = second_backend.snapshot().unwrap().unwrap();
        assert_eq!(snapshot.job_id, started.job_id);
        assert_eq!(snapshot.status, "running");
        assert_eq!(snapshot.stage, "embedding");
        assert!(second_backend.begin().is_err());
    }

    #[test]
    fn running_job_becomes_resumable_after_restart() {
        let temp = TestDirectory::new();
        let manager = SyncJobManager::open(temp.path()).unwrap();
        let first = manager.begin().unwrap();
        manager.set_stage("embedding").unwrap();
        drop(manager);

        let recovered = SyncJobManager::open(temp.path()).unwrap();
        let snapshot = recovered.snapshot().unwrap().unwrap();
        assert_eq!(snapshot.job_id, first.job_id);
        assert_eq!(snapshot.status, "interrupted");
        assert_eq!(snapshot.stage, "embedding");
        let resumed = recovered.begin().unwrap();
        assert_eq!(resumed.job_id, first.job_id);
        assert_eq!(resumed.status, "running");
    }

    #[test]
    fn failed_durable_transition_does_not_publish_unpersisted_memory_state() {
        let temp = TestDirectory::new();
        let manager = SyncJobManager::open(temp.path()).unwrap();
        manager.begin().unwrap();

        let state_path = temp
            .path()
            .join("State")
            .join("SyncJobs")
            .join("current.json");
        let backup_path = temp
            .path()
            .join("State")
            .join("SyncJobs")
            .join("current.json.backup");
        fs::rename(&state_path, &backup_path).unwrap();
        fs::create_dir(&state_path).unwrap();

        assert!(manager.set_stage("embedding").is_err());
        let after_stage_failure = manager.snapshot().unwrap().unwrap();
        assert_eq!(after_stage_failure.stage, "starting");

        assert!(manager.request_pause().is_err());
        let after_pause_failure = manager.snapshot().unwrap().unwrap();
        assert!(!after_pause_failure.pause_requested);
        assert_eq!(after_pause_failure.status, "running");

        fs::remove_dir(&state_path).unwrap();
        fs::rename(&backup_path, &state_path).unwrap();
    }

    #[test]
    fn resource_pressure_pause_reason_is_persisted_until_resume() {
        let temp = TestDirectory::new();
        let manager = SyncJobManager::open(temp.path()).unwrap();
        manager.begin().unwrap();
        let paused = manager.request_pause_for_resource_pressure().unwrap();
        assert_eq!(paused.pause_reason.as_deref(), Some("resource_pressure"));
        manager.mark_paused().unwrap();
        let snapshot = manager.snapshot().unwrap().unwrap();
        assert_eq!(snapshot.status, "paused");
        assert_eq!(snapshot.pause_reason.as_deref(), Some("resource_pressure"));
        let resumed = manager.begin().unwrap();
        assert_eq!(resumed.status, "running");
        assert_eq!(resumed.pause_reason, None);
    }

    #[test]
    fn cancelled_worker_failure_is_durable_and_resumes_same_job() {
        let temp = TestDirectory::new();
        let manager = SyncJobManager::open(temp.path()).unwrap();
        let started = manager.begin().unwrap();
        manager.set_stage("embedding").unwrap();

        manager.fail("Knowledge Sync worker was cancelled").unwrap();
        let failed = manager.snapshot().unwrap().unwrap();
        assert_eq!(failed.status, "failed");
        assert!(failed.resumable);
        assert_eq!(
            failed.last_error.as_deref(),
            Some("Knowledge Sync worker was cancelled")
        );

        drop(manager);
        let recovered = SyncJobManager::open(temp.path()).unwrap();
        let resumed = recovered.begin().unwrap();
        assert_eq!(resumed.job_id, started.job_id);
        assert_eq!(resumed.stage, "embedding");
        assert_eq!(resumed.status, "running");
        assert_eq!(resumed.last_error, None);
    }

    #[test]
    fn pause_request_is_durable_and_can_be_resumed() {
        let temp = TestDirectory::new();
        let manager = SyncJobManager::open(temp.path()).unwrap();
        let started = manager.begin().unwrap();
        manager.request_pause().unwrap();
        assert!(manager.pause_requested());
        manager.mark_paused().unwrap();
        let paused = manager.snapshot().unwrap().unwrap();
        assert_eq!(paused.status, "paused");
        let resumed = manager.begin().unwrap();
        assert_eq!(resumed.job_id, started.job_id);
        assert!(!resumed.pause_requested);
    }
}
