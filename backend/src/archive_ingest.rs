use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Component, Path, PathBuf},
    process::Command,
};

#[derive(Debug, Default)]
pub struct ArchiveIngestStats {
    pub archives_seen: usize,
    pub archives_extracted: usize,
    pub archives_skipped: usize,
    pub files_written: usize,
    pub files_replaced: usize,
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("Cannot read archive {}: {error}", path.display()))?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

fn safe_archive_entry(name: &str) -> Result<PathBuf, String> {
    if name.trim().is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.contains(':')
    {
        return Err(format!("Unsafe ZIP entry path: {name:?}"));
    }

    // ZIP paths conventionally use '/', but reject Windows traversal forms too.
    let normalized = name.replace('\\', "/");
    let path = Path::new(&normalized);
    if path.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(format!("Unsafe ZIP entry path: {name:?}"));
    }

    Ok(path.to_path_buf())
}

#[cfg(windows)]
fn list_archive_entries(archive: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("tar")
        .arg("-tf")
        .arg(archive)
        .output()
        .map_err(|error| format!("Windows tar.exe is required to inspect ZIP archives: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Cannot list ZIP archive {}: {}",
            archive.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

#[cfg(not(windows))]
fn list_archive_entries(archive: &Path) -> Result<Vec<String>, String> {
    let output = Command::new("unzip")
        .arg("-Z1")
        .arg(archive)
        .output()
        .map_err(|error| format!("unzip is required to inspect ZIP archives: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "Cannot list ZIP archive {}: {}",
            archive.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

#[cfg(windows)]
fn extract_archive(archive: &Path, destination: &Path) -> Result<(), String> {
    let output = Command::new("tar")
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(destination)
        .output()
        .map_err(|error| format!("Cannot start Windows tar.exe: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ZIP extraction failed for {}: {}",
            archive.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn extract_archive(archive: &Path, destination: &Path) -> Result<(), String> {
    let output = Command::new("unzip")
        .arg("-qq")
        .arg(archive)
        .arg("-d")
        .arg(destination)
        .output()
        .map_err(|error| format!("Cannot start unzip: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "ZIP extraction failed for {}: {}",
            archive.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

/// Extract ZIP files placed directly in Knowledge/ into Knowledge/Sources.
/// Existing files with the same relative path are replaced; unrelated files and
/// directories are preserved. ZIP files are retained as the original archive.
pub fn ingest_root_archives(
    knowledge_root: &Path,
    source_root: &Path,
) -> Result<ArchiveIngestStats, String> {
    let mut archives = fs::read_dir(knowledge_root)
        .map_err(|error| format!("Knowledge root read failed: {error}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
        })
        .collect::<Vec<_>>();
    archives.sort();

    let state_root = knowledge_root.join("State").join("ArchiveIngest");
    fs::create_dir_all(&state_root)
        .map_err(|error| format!("Archive state directory creation failed: {error}"))?;
    fs::create_dir_all(source_root)
        .map_err(|error| format!("Knowledge source directory creation failed: {error}"))?;

    let mut stats = ArchiveIngestStats {
        archives_seen: archives.len(),
        ..Default::default()
    };

    for archive in archives {
        let archive_hash = sha256_file(&archive)?;
        let archive_name = archive
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("Invalid archive filename: {}", archive.display()))?;
        let key = hex::encode(Sha256::digest(archive_name.to_lowercase().as_bytes()));
        let marker = state_root.join(format!("{key}.sha256"));

        if fs::read_to_string(&marker)
            .map(|value| value.trim() == archive_hash)
            .unwrap_or(false)
        {
            stats.archives_skipped += 1;
            continue;
        }

        let entries = list_archive_entries(&archive)?;
        for entry in &entries {
            safe_archive_entry(entry)?;
        }

        let staging = state_root.join(format!(".staging-{key}-{archive_hash}"));
        if staging.exists() {
            fs::remove_dir_all(&staging).map_err(|error| {
                format!(
                    "Stale archive staging cleanup failed for {}: {error}",
                    staging.display()
                )
            })?;
        }
        fs::create_dir_all(&staging)
            .map_err(|error| format!("Archive staging creation failed: {error}"))?;

        if let Err(error) = extract_archive(&archive, &staging) {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }

        let mut staged_files = Vec::new();
        for entry in walkdir::WalkDir::new(&staging).follow_links(false) {
            let entry = entry.map_err(|error| format!("Archive staging scan failed: {error}"))?;
            if entry.file_type().is_symlink() {
                let _ = fs::remove_dir_all(&staging);
                return Err(format!(
                    "ZIP symlink entries are not allowed: {}",
                    entry.path().display()
                ));
            }
            if entry.file_type().is_file() {
                let relative = entry
                    .path()
                    .strip_prefix(&staging)
                    .map_err(|error| error.to_string())?
                    .to_path_buf();
                safe_archive_entry(&relative.to_string_lossy())?;
                staged_files.push((entry.path().to_path_buf(), relative));
            }
        }
        staged_files.sort_by(|left, right| left.1.cmp(&right.1));

        let mut archive_written = 0usize;
        let mut archive_replaced = 0usize;
        for (staged_file, relative) in staged_files {
            let destination = source_root.join(&relative);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    format!(
                        "Archive destination directory creation failed for {}: {error}",
                        parent.display()
                    )
                })?;
            }
            if let Ok(metadata) = fs::symlink_metadata(&destination) {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    let _ = fs::remove_dir_all(&staging);
                    return Err(format!(
                        "Archive file conflicts with a non-regular destination: {}",
                        destination.display()
                    ));
                }
                archive_replaced += 1;
            }
            fs::copy(&staged_file, &destination).map_err(|error| {
                format!(
                    "Archive file publication failed: {} -> {}: {error}",
                    staged_file.display(),
                    destination.display()
                )
            })?;
            archive_written += 1;
        }

        fs::write(&marker, format!("{archive_hash}\n"))
            .map_err(|error| format!("Archive completion marker write failed: {error}"))?;
        fs::remove_dir_all(&staging)
            .map_err(|error| format!("Archive staging cleanup failed: {error}"))?;

        stats.archives_extracted += 1;
        stats.files_written += archive_written;
        stats.files_replaced += archive_replaced;
        eprintln!(
            "Knowledge ZIP ingested: archive={} files={} replaced={}",
            archive_name, archive_written, archive_replaced
        );
    }

    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zip_path_traversal_and_absolute_paths() {
        for path in [
            "../escape.txt",
            "a/../../escape.txt",
            "/rooted.txt",
            r"..\escape.txt",
            r"C:\escape.txt",
        ] {
            assert!(
                safe_archive_entry(path).is_err(),
                "accepted unsafe path: {path}"
            );
        }
    }

    #[test]
    fn accepts_normal_relative_zip_paths() {
        assert_eq!(
            safe_archive_entry("Blender/manual/index.md").unwrap(),
            PathBuf::from("Blender/manual/index.md")
        );
        assert_eq!(
            safe_archive_entry("README.md").unwrap(),
            PathBuf::from("README.md")
        );
    }
}
