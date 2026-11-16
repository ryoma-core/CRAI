use crate::source_filter;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufReader, Read},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use walkdir::WalkDir;

#[derive(Serialize)]
pub struct ScanRecord {
    pub path: String,
    pub category: String,
    pub extension: String,
    pub file_type: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Serialize)]
pub struct ScanSummary {
    pub total_files: usize,
    pub total_bytes: u64,
    pub document_files: usize,
    pub code_files: usize,
    pub other_files: usize,
    pub duplicate_files: usize,
    pub categories: HashMap<String, usize>,
}

#[derive(Serialize)]
pub struct ScanResult {
    pub manifest_path: String,
    pub csv_path: String,
    pub summary_path: String,
    pub summary: ScanSummary,
}

fn classify(extension: &str) -> &'static str {
    match extension {
        "md" | "pdf" | "txt" | "adoc" | "html" | "rst" | "rtf" => "document",

        "rs" | "c" | "cpp" | "h" | "hpp" | "py" | "js" | "ts" | "tsx" | "jsx" | "go" | "java"
        | "cs" | "asm" | "s" | "ps1" | "sh" | "toml" | "yaml" | "yml" | "json" => "code",

        _ => "other",
    }
}

fn calculate_sha256(path: &Path) -> std::io::Result<String> {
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

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let temp_path = PathBuf::from(format!("{}.tmp", path.to_string_lossy()));

    {
        let file = File::create(&temp_path)
            .map_err(|e| format!("Failed to create temporary file: {e}"))?;

        serde_json::to_writer_pretty(file, value)
            .map_err(|e| format!("Failed to write JSON: {e}"))?;
    }

    fs::rename(&temp_path, path).map_err(|e| format!("Failed to replace JSON file: {e}"))?;

    Ok(())
}

pub fn scan_knowledge(source_root: &Path, catalog_root: &Path) -> Result<ScanResult, String> {
    if !source_root.is_dir() {
        return Err(format!(
            "Knowledge source directory not found: {}",
            source_root.display()
        ));
    }

    fs::create_dir_all(catalog_root)
        .map_err(|e| format!("Failed to create catalog directory: {e}"))?;

    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs();

    let mut records = Vec::new();
    let mut categories = HashMap::new();
    let mut hashes = HashMap::<String, usize>::new();

    let mut total_bytes = 0u64;
    let mut document_files = 0usize;
    let mut code_files = 0usize;

    let walker = WalkDir::new(source_root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| source_filter::should_visit(entry, source_root));

    for entry in walker {
        let entry = entry.map_err(|e| format!("Failed to traverse Knowledge directory: {e}"))?;

        if !entry.file_type().is_file() {
            continue;
        }

        let path = entry.path();

        let extension = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_lowercase();

        if !source_filter::is_catalog_extension(&extension) {
            continue;
        }

        let file_type = classify(&extension);

        // 문서와 소스 코드만 처리
        if file_type == "other" {
            continue;
        }

        let metadata = entry
            .metadata()
            .map_err(|e| format!("Failed to read metadata for {}: {e}", path.display()))?;

        let size_bytes = metadata.len();

        let category = path
            .strip_prefix(source_root)
            .ok()
            .and_then(|relative| relative.components().next())
            .map(|component| component.as_os_str().to_string_lossy().to_string())
            .unwrap_or_else(|| "Unknown".to_string());

        let sha256 = calculate_sha256(path)
            .map_err(|e| format!("Failed to hash {}: {e}", path.display()))?;

        *hashes.entry(sha256.clone()).or_insert(0) += 1;
        *categories.entry(category.clone()).or_insert(0) += 1;

        match file_type {
            "document" => document_files += 1,
            "code" => code_files += 1,
            _ => {}
        }

        total_bytes += size_bytes;

        records.push(ScanRecord {
            path: path.to_string_lossy().to_string(),
            category,
            extension,
            file_type: file_type.to_string(),
            size_bytes,
            sha256,
        });
    }

    let duplicate_files = hashes.values().map(|count| count.saturating_sub(1)).sum();

    let summary = ScanSummary {
        total_files: records.len(),
        total_bytes,
        document_files,
        code_files,
        other_files: 0,
        duplicate_files,
        categories,
    };

    let manifest_path = catalog_root.join(format!("manifest-{timestamp}.json"));

    let csv_path = catalog_root.join(format!("scan-results-{timestamp}.csv"));

    let summary_path = catalog_root.join(format!("scan-summary-{timestamp}.json"));

    // Manifest
    write_json_atomic(&manifest_path, &records)?;

    // CSV
    let temp_csv_path = PathBuf::from(format!("{}.tmp", csv_path.to_string_lossy()));

    {
        let mut writer = csv::Writer::from_path(&temp_csv_path)
            .map_err(|e| format!("Failed to create CSV: {e}"))?;

        for record in &records {
            writer
                .serialize(record)
                .map_err(|e| format!("Failed to write CSV record: {e}"))?;
        }

        writer
            .flush()
            .map_err(|e| format!("Failed to flush CSV: {e}"))?;
    }

    fs::rename(&temp_csv_path, &csv_path).map_err(|e| format!("Failed to replace CSV: {e}"))?;

    // Summary
    write_json_atomic(&summary_path, &summary)?;

    Ok(ScanResult {
        manifest_path: manifest_path.to_string_lossy().to_string(),
        csv_path: csv_path.to_string_lossy().to_string(),
        summary_path: summary_path.to_string_lossy().to_string(),
        summary,
    })
}
