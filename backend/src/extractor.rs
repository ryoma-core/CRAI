use crate::source_filter;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{BufReader, Read, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use walkdir::WalkDir;

static JOB_STATUS: OnceLock<Mutex<ExtractJobStatus>> = OnceLock::new();
static CANCEL_REQUESTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Serialize)]
pub struct ExtractJobStatus {
    pub status: String,
    pub total_files: usize,
    pub processed_files: usize,
    pub extracted_files: usize,
    pub skipped_files: usize,
    pub failed_files: usize,
    pub total_characters: usize,
    pub current_file: Option<String>,
    pub output_path: Option<String>,
    pub error: Option<String>,
}

impl Default for ExtractJobStatus {
    fn default() -> Self {
        Self {
            status: "Idle".to_string(),
            total_files: 0,
            processed_files: 0,
            extracted_files: 0,
            skipped_files: 0,
            failed_files: 0,
            total_characters: 0,
            current_file: None,
            output_path: None,
            error: None,
        }
    }
}

#[derive(Serialize)]
pub struct ExtractRecord {
    pub path: String,
    pub extension: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub content: String,
}

#[derive(Default)]
struct ExtractSummary {
    processed_files: usize,
    extracted_files: usize,
    skipped_files: usize,
    failed_files: usize,
    total_characters: usize,
}

fn status_store() -> &'static Mutex<ExtractJobStatus> {
    JOB_STATUS.get_or_init(|| Mutex::new(ExtractJobStatus::default()))
}

pub fn job_status() -> ExtractJobStatus {
    status_store()
        .lock()
        .map(|status| status.clone())
        .unwrap_or_else(|_| ExtractJobStatus {
            status: "Failed".to_string(),
            error: Some("Job status lock poisoned".to_string()),
            ..Default::default()
        })
}

fn update_status<F>(update: F)
where
    F: FnOnce(&mut ExtractJobStatus),
{
    if let Ok(mut status) = status_store().lock() {
        update(&mut status);
    }
}

pub fn start_job(source: std::path::PathBuf, output: std::path::PathBuf) -> Result<(), String> {
    {
        let mut status = status_store()
            .lock()
            .map_err(|_| "Job status lock poisoned".to_string())?;

        if status.status == "Running" {
            return Err("An extraction job is already running".to_string());
        }

        CANCEL_REQUESTED.store(false, Ordering::Relaxed);
        *status = ExtractJobStatus {
            status: "Running".to_string(),
            ..Default::default()
        };
    }

    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || extract_knowledge(&source, &output)).await;

        match result {
            Ok(Ok(output_path)) => {
                update_status(|status| {
                    status.status = if CANCEL_REQUESTED.load(Ordering::Relaxed) {
                        "Cancelled".to_string()
                    } else {
                        "Completed".to_string()
                    };
                    status.output_path = Some(output_path);
                    status.current_file = None;
                });
            }
            Ok(Err(error)) => {
                update_status(|status| {
                    status.status = "Failed".to_string();
                    status.error = Some(error);
                    status.current_file = None;
                });
            }
            Err(error) => {
                update_status(|status| {
                    status.status = "Failed".to_string();
                    status.error = Some(format!("Extraction worker failed: {error}"));
                    status.current_file = None;
                });
            }
        }
    });

    Ok(())
}

pub fn cancel_job() -> Result<(), String> {
    let status = status_store()
        .lock()
        .map_err(|_| "Job status lock poisoned".to_string())?;

    if status.status != "Running" {
        return Err("No extraction job is running".to_string());
    }

    CANCEL_REQUESTED.store(true, Ordering::Relaxed);
    Ok(())
}

fn is_supported(extension: &str) -> bool {
    source_filter::is_supported_extension(extension)
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];

    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }

    Ok(hex::encode(hasher.finalize()))
}

fn extract_file(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    String::from_utf8(bytes).map_err(|error| {
        let utf8_error = error.utf8_error();
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "invalid UTF-8 at byte offset {} (error_len={:?})",
                utf8_error.valid_up_to(),
                utf8_error.error_len()
            ),
        )
    })
}

fn extract_knowledge(source_root: &Path, output_root: &Path) -> Result<String, String> {
    if !source_root.is_dir() {
        return Err(format!(
            "Knowledge source directory not found: {}",
            source_root.display()
        ));
    }

    // 1차 순회: 처리 대상 파일 수 계산
    let mut total_files = 0usize;

    for entry in WalkDir::new(source_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| source_filter::should_visit(entry, source_root))
    {
        if CANCEL_REQUESTED.load(Ordering::Relaxed) {
            return Ok(String::new());
        }

        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };

        if !entry.file_type().is_file() {
            continue;
        }

        let extension = entry
            .path()
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_lowercase();

        if is_supported(&extension) && !source_filter::is_metadata_path(entry.path()) {
            total_files += 1;
        }
    }

    update_status(|status| {
        status.total_files = total_files;
    });

    if CANCEL_REQUESTED.load(Ordering::Relaxed) {
        return Ok(String::new());
    }

    std::fs::create_dir_all(output_root)
        .map_err(|error| format!("Failed to create output directory: {error}"))?;

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?
        .as_secs();

    let output_path = output_root.join(format!("extracted-{timestamp}.jsonl"));

    let output =
        File::create(&output_path).map_err(|error| format!("Failed to create output: {error}"))?;

    let mut writer = std::io::BufWriter::new(output);
    let mut summary = ExtractSummary::default();

    // 2차 순회: 실제 추출
    for entry in WalkDir::new(source_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| source_filter::should_visit(entry, source_root))
    {
        if CANCEL_REQUESTED.load(Ordering::Relaxed) {
            break;
        }

        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                summary.failed_files += 1;
                continue;
            }
        };

        if !entry.file_type().is_file() {
            continue;
        }

        let path = entry.path();

        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_lowercase();

        if !is_supported(&extension) || source_filter::is_metadata_path(path) {
            summary.skipped_files += 1;
            continue;
        }

        summary.processed_files += 1;

        update_status(|status| {
            status.current_file = Some(path.to_string_lossy().to_string());
        });

        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                eprintln!(
                    "Knowledge extraction failed: path={} kind={:?} error={}",
                    path.display(),
                    error.kind(),
                    error
                );
                summary.failed_files += 1;
                update_counters(&summary);
                continue;
            }
        };

        let content = match extract_file(path) {
            Ok(content) => content,
            Err(_) => {
                summary.failed_files += 1;
                update_counters(&summary);
                continue;
            }
        };

        let sha256 = match hash_file(path) {
            Ok(hash) => hash,
            Err(_) => {
                summary.failed_files += 1;
                update_counters(&summary);
                continue;
            }
        };

        summary.total_characters += content.chars().count();

        let record = ExtractRecord {
            path: path.to_string_lossy().to_string(),
            extension,
            size_bytes: metadata.len(),
            sha256,
            content,
        };

        if let Err(error) = serde_json::to_writer(&mut writer, &record) {
            return Err(format!("Failed to serialize record: {error}"));
        }

        if let Err(error) = writer.write_all(b"\n") {
            return Err(format!("Failed to write record: {error}"));
        }

        summary.extracted_files += 1;
        update_counters(&summary);
    }

    writer
        .flush()
        .map_err(|error| format!("Failed to flush output: {error}"))?;

    update_status(|status| {
        status.current_file = None;
    });

    Ok(output_path.to_string_lossy().to_string())
}

fn update_counters(summary: &ExtractSummary) {
    update_status(|status| {
        status.processed_files = summary.processed_files;
        status.extracted_files = summary.extracted_files;
        status.skipped_files = summary.skipped_files;
        status.failed_files = summary.failed_files;
        status.total_characters = summary.total_characters;
    });
}
