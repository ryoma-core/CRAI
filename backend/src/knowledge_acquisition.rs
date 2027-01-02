use reqwest::Url;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use uuid::Uuid;

pub const MAX_SOURCE_BYTES: usize = 25 * 1024 * 1024;
const SOURCE_FETCH_QUEUE_TIMEOUT: Duration = Duration::from_secs(15);
static SOURCE_FETCH_LIMITER: OnceLock<Arc<Semaphore>> = OnceLock::new();

fn source_fetch_limit_from(value: Option<&str>) -> usize {
    value
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|limit| (1..=8).contains(limit))
        .unwrap_or(2)
}

fn source_fetch_limiter() -> &'static Arc<Semaphore> {
    SOURCE_FETCH_LIMITER.get_or_init(|| {
        let limit = source_fetch_limit_from(
            std::env::var("CRAI_KNOWLEDGE_ACQUISITION_CONCURRENCY")
                .ok()
                .as_deref(),
        );
        Arc::new(Semaphore::new(limit))
    })
}

/// Bounds concurrent outbound source fetches and their in-memory response buffers.
/// The owned permit is held by the caller until the fetch/archive stage completes.
pub async fn acquire_source_fetch_permit() -> Result<OwnedSemaphorePermit, String> {
    tokio::time::timeout(
        SOURCE_FETCH_QUEUE_TIMEOUT,
        Arc::clone(source_fetch_limiter()).acquire_owned(),
    )
    .await
    .map_err(|_| {
        "Source acquisition capacity is busy; retry after the current fetches complete".to_string()
    })?
    .map_err(|_| "Source acquisition limiter is unavailable".to_string())
}

#[cfg(test)]
mod source_fetch_limit_tests {
    use super::source_fetch_limit_from;

    #[test]
    fn source_fetch_concurrency_is_bounded_and_has_a_safe_default() {
        assert_eq!(source_fetch_limit_from(None), 2);
        assert_eq!(source_fetch_limit_from(Some("4")), 4);
        assert_eq!(source_fetch_limit_from(Some("0")), 2);
        assert_eq!(source_fetch_limit_from(Some("9")), 2);
        assert_eq!(source_fetch_limit_from(Some("invalid")), 2);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedSource {
    pub sha256: String,
    pub relative_path: String,
    pub size_bytes: usize,
    pub content_type: String,
}

pub fn validate_source_url(input: &str) -> Result<Url, String> {
    let url = Url::parse(input.trim()).map_err(|error| format!("Invalid source URL: {error}"))?;
    if url.scheme() != "https" {
        return Err("Only HTTPS source URLs are allowed".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Source URLs must not contain credentials".to_string());
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err("Only the default HTTPS port (443) is allowed".to_string());
    }
    if url.fragment().is_some() {
        return Err("Source URLs must not contain fragments".to_string());
    }

    let host = url
        .host_str()
        .ok_or_else(|| "Source URL must contain a hostname".to_string())?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    let host_for_ip = host.trim_start_matches('[').trim_end_matches(']');

    if host.is_empty()
        || host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || !host.contains('.')
    {
        return Err("Local or single-label hostnames are not allowed".to_string());
    }

    if let Ok(address) = host_for_ip.parse::<IpAddr>() {
        if is_non_public_address(address) {
            return Err(
                "Private, loopback, link-local, or reserved IP addresses are not allowed"
                    .to_string(),
            );
        }
    }

    Ok(url)
}

pub(crate) fn is_non_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => {
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || ip.octets()[0] == 0
                || ip.octets()[0] >= 224
                || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]))
                // 192.0.0.0/24 is an IETF protocol-assignment block, not a
                // general-purpose public destination. Reject the whole block
                // rather than maintaining exceptions for individual anycast IPs.
                || (ip.octets()[0] == 192
                    && ((ip.octets()[1] == 0 && (ip.octets()[2] == 0 || ip.octets()[2] == 2))
                        || (ip.octets()[1] == 88 && ip.octets()[2] == 99)))
                || (ip.octets()[0] == 198
                    && ((18..=19).contains(&ip.octets()[1])
                        || (ip.octets()[1] == 51 && ip.octets()[2] == 100)))
                || (ip.octets()[0] == 203 && ip.octets()[1] == 0 && ip.octets()[2] == 113)
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                || (ip.segments()[0] & 0xe000) != 0x2000
                || (ip.segments()[0] == 0x2001 && ip.segments()[1] == 0x0db8)
                || (ip.segments()[0] == 0x2001
                    && (ip.segments()[1] == 0x0002
                        || (matches!(ip.segments()[1], 0x0010 | 0x0020)
                            && ip.segments()[2] & 0xfff0 == 0)))
                || (ip.segments()[0] == 0x0064 && ip.segments()[1] == 0xff9b)
                || ip
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| is_non_public_address(IpAddr::V4(mapped)))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedSource {
    pub canonical_url: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

pub async fn fetch_source(input: &str) -> Result<FetchedSource, String> {
    let url = validate_source_url(input)?;
    let host = url
        .host_str()
        .ok_or_else(|| "Source URL must contain a hostname".to_string())?
        .trim_start_matches('[')
        .trim_end_matches(']');
    let port = url.port().unwrap_or(443);

    let addresses: Vec<SocketAddr> = if let Ok(address) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(address, port)]
    } else {
        tokio::net::lookup_host((host, port))
            .await
            .map_err(|error| format!("Source hostname could not be resolved: {error}"))?
            .collect()
    };
    if addresses.is_empty() {
        return Err("Source hostname resolved to no addresses".to_string());
    }
    if addresses
        .iter()
        .any(|address| is_non_public_address(address.ip()))
    {
        return Err(
            "Source hostname resolves to a private, loopback, link-local, or reserved address"
                .to_string(),
        );
    }

    // Pin the validated DNS answers into this client to prevent a second,
    // attacker-controlled DNS resolution between validation and connection.
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .connect_timeout(Duration::from_secs(8))
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|error| format!("Source HTTP client could not be initialized: {error}"))?;

    let response = client
        .get(url.clone())
        .header(
            reqwest::header::USER_AGENT,
            "CRAI-Knowledge-Acquisition/1.0",
        )
        .send()
        .await
        .map_err(|error| format!("Source request failed: {error}"))?;

    if !response.status().is_success() {
        return Err(format!("Source server returned HTTP {}", response.status()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_SOURCE_BYTES as u64)
    {
        return Err(format!(
            "Source document exceeds the {MAX_SOURCE_BYTES}-byte limit"
        ));
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let mut response = response;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Source response body could not be read: {error}"))?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_SOURCE_BYTES {
            return Err(format!(
                "Source document exceeds the {MAX_SOURCE_BYTES}-byte limit"
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err("Source server returned an empty document".to_string());
    }

    Ok(FetchedSource {
        canonical_url: url.to_string(),
        content_type,
        bytes,
    })
}

pub fn store_original(
    archive_root: &Path,
    source_id: &str,
    bytes: &[u8],
    content_type: &str,
) -> Result<ArchivedSource, String> {
    let source_id = Uuid::parse_str(source_id)
        .map_err(|_| "source_id must be a UUID".to_string())?
        .to_string();
    if bytes.is_empty() {
        return Err("Source document is empty".to_string());
    }
    if bytes.len() > MAX_SOURCE_BYTES {
        return Err(format!(
            "Source document exceeds the {MAX_SOURCE_BYTES}-byte limit"
        ));
    }

    let digest = hex::encode(Sha256::digest(bytes));
    let relative_path = PathBuf::from("sources")
        .join(&source_id)
        .join(format!("{digest}.bin"));
    let target = archive_root.join(&relative_path);
    let parent = target
        .parent()
        .ok_or_else(|| "Archive target has no parent directory".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Archive directory could not be created: {error}"))?;

    if target.exists() {
        verify_existing(&target, &digest)?;
    } else {
        let temporary = parent.join(format!(".{}.{}.tmp", digest, Uuid::new_v4()));
        let write_result = (|| -> Result<(), String> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|error| format!("Archive temporary file could not be created: {error}"))?;
            file.write_all(bytes)
                .map_err(|error| format!("Archive content could not be written: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("Archive content could not be synchronized: {error}"))?;
            match fs::hard_link(&temporary, &target) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    verify_existing(&target, &digest)
                }
                Err(error) => Err(format!(
                    "Immutable archive entry could not be published: {error}"
                )),
            }
        })();
        let _ = fs::remove_file(&temporary);
        write_result?;
    }

    Ok(ArchivedSource {
        sha256: digest,
        relative_path: relative_path.to_string_lossy().replace('\\', "/"),
        size_bytes: bytes.len(),
        content_type: content_type.to_string(),
    })
}

/// Read-only archive inventory. It never deletes or moves files: candidates may
/// be recent writes whose PostgreSQL transaction has not committed yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveInventoryReport {
    pub referenced_files: usize,
    pub present_referenced_files: usize,
    pub missing_referenced_files: Vec<String>,
    pub unreferenced_files: Vec<String>,
    pub unreferenced_bytes: u64,
    pub ignored_entries: usize,
}

pub fn inspect_archive_inventory(
    archive_root: &Path,
    referenced_paths: &[String],
) -> Result<ArchiveInventoryReport, String> {
    let root = archive_root
        .canonicalize()
        .map_err(|error| format!("Archive root could not be opened: {error}"))?;
    let mut referenced = std::collections::HashSet::new();
    for value in referenced_paths {
        let relative = Path::new(value);
        if relative.is_absolute()
            || relative
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
            || !value.starts_with("sources/")
            || !value.ends_with(".bin")
        {
            return Err(format!(
                "Unsafe or unsupported referenced archive path: {value}"
            ));
        }
        referenced.insert(value.replace('\\', "/"));
    }

    let mut report = ArchiveInventoryReport {
        referenced_files: referenced.len(),
        present_referenced_files: 0,
        missing_referenced_files: Vec::new(),
        unreferenced_files: Vec::new(),
        unreferenced_bytes: 0,
        ignored_entries: 0,
    };
    for relative in &referenced {
        match root.join(relative).metadata() {
            Ok(metadata) if metadata.is_file() => report.present_referenced_files += 1,
            _ => report.missing_referenced_files.push(relative.clone()),
        }
    }

    let sources = root.join("sources");
    if !sources.exists() {
        report.missing_referenced_files.sort();
        return Ok(report);
    }
    let source_root = sources
        .canonicalize()
        .map_err(|error| format!("Archive sources directory could not be opened: {error}"))?;
    if !source_root.starts_with(&root) {
        return Err("Archive sources directory escapes configured root".into());
    }
    for directory in fs::read_dir(&source_root)
        .map_err(|error| format!("Archive sources directory could not be read: {error}"))?
    {
        let directory =
            directory.map_err(|error| format!("Archive entry could not be read: {error}"))?;
        let file_type = directory
            .file_type()
            .map_err(|error| format!("Archive entry type could not be read: {error}"))?;
        if !file_type.is_dir() || file_type.is_symlink() {
            report.ignored_entries += 1;
            continue;
        }
        let canonical_dir = match directory.path().canonicalize() {
            Ok(path) if path.starts_with(&source_root) => path,
            _ => {
                report.ignored_entries += 1;
                continue;
            }
        };
        for entry in fs::read_dir(canonical_dir)
            .map_err(|error| format!("Archive source directory could not be read: {error}"))?
        {
            let entry =
                entry.map_err(|error| format!("Archive file entry could not be read: {error}"))?;
            let kind = entry
                .file_type()
                .map_err(|error| format!("Archive file type could not be read: {error}"))?;
            if !kind.is_file()
                || kind.is_symlink()
                || entry.path().extension().and_then(|x| x.to_str()) != Some("bin")
            {
                report.ignored_entries += 1;
                continue;
            }
            let canonical_file = entry
                .path()
                .canonicalize()
                .map_err(|error| format!("Archive file could not be canonicalized: {error}"))?;
            if !canonical_file.starts_with(&source_root) {
                report.ignored_entries += 1;
                continue;
            }
            let relative = canonical_file
                .strip_prefix(&root)
                .map_err(|_| "Archive file escaped configured root".to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            if !referenced.contains(&relative) {
                let size = entry
                    .metadata()
                    .map_err(|error| format!("Archive file metadata could not be read: {error}"))?
                    .len();
                report.unreferenced_bytes = report.unreferenced_bytes.saturating_add(size);
                report.unreferenced_files.push(relative);
            }
        }
    }
    report.missing_referenced_files.sort();
    report.unreferenced_files.sort();
    Ok(report)
}

fn verify_existing(path: &Path, expected_sha256: &str) -> Result<(), String> {
    let existing = fs::read(path)
        .map_err(|error| format!("Existing archive entry could not be read: {error}"))?;
    let actual = hex::encode(Sha256::digest(&existing));
    if actual != expected_sha256 {
        return Err("Existing archive entry failed its content-hash verification".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("crai-acquisition-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn source_url_validation_rejects_unsafe_destinations() {
        for url in [
            "http://example.com/doc",
            "https://localhost/doc",
            "https://dc01.internal/doc",
            "https://127.0.0.1/doc",
            "https://10.0.0.5/doc",
            "https://169.254.169.254/latest/meta-data",
            "https://192.0.0.1/doc",
            "https://192.0.2.10/doc",
            "https://198.51.100.10/doc",
            "https://[2001:10::1]/doc",
            "https://[2001:20::1]/doc",
            "https://203.0.113.10/doc",
            "https://[::1]/doc",
            "https://[2001:db8::1]/doc",
            "https://user:pass@example.com/doc",
            "https://example.com:8443/doc",
        ] {
            assert!(validate_source_url(url).is_err(), "accepted {url}");
        }
    }

    #[test]
    fn source_url_validation_accepts_public_https_url() {
        let url = validate_source_url("https://docs.example.org/reference").unwrap();
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("docs.example.org"));
    }

    #[test]
    fn original_archive_is_content_addressed_and_idempotent() {
        let temp = TempDir::new();
        let source_id = Uuid::new_v4().to_string();
        let first =
            store_original(&temp.0, &source_id, b"official document", "text/plain").unwrap();
        let second =
            store_original(&temp.0, &source_id, b"official document", "text/plain").unwrap();

        assert_eq!(first, second);
        assert_eq!(
            fs::read(temp.0.join(&first.relative_path)).unwrap(),
            b"official document"
        );
    }

    #[test]
    fn original_archive_detects_tampered_existing_content() {
        let temp = TempDir::new();
        let source_id = Uuid::new_v4().to_string();
        let archived = store_original(&temp.0, &source_id, b"original", "text/plain").unwrap();
        let path = temp.0.join(&archived.relative_path);
        fs::write(&path, b"tampered").unwrap();
        assert!(store_original(&temp.0, &source_id, b"original", "text/plain").is_err());
    }

    #[test]
    fn original_archive_rejects_invalid_ids_and_oversized_payloads() {
        let temp = TempDir::new();
        assert!(store_original(&temp.0, "../escape", b"data", "text/plain").is_err());
        assert!(store_original(
            &temp.0,
            &Uuid::new_v4().to_string(),
            &vec![0; MAX_SOURCE_BYTES + 1],
            "application/octet-stream"
        )
        .is_err());
    }
    #[test]
    fn archive_inventory_reports_orphans_and_missing_references_without_mutation() {
        let temp = TempDir::new();
        let source_id = Uuid::new_v4().to_string();
        let referenced = store_original(&temp.0, &source_id, b"referenced", "text/plain").unwrap();
        let orphan = store_original(
            &temp.0,
            &Uuid::new_v4().to_string(),
            b"orphan",
            "text/plain",
        )
        .unwrap();
        let missing = format!("sources/{}/{}.bin", Uuid::new_v4(), "a".repeat(64));
        let report = inspect_archive_inventory(
            &temp.0,
            &[referenced.relative_path.clone(), missing.clone()],
        )
        .unwrap();
        assert_eq!(report.referenced_files, 2);
        assert_eq!(report.present_referenced_files, 1);
        assert_eq!(report.missing_referenced_files, vec![missing]);
        assert_eq!(
            report.unreferenced_files,
            vec![orphan.relative_path.clone()]
        );
        assert_eq!(report.unreferenced_bytes, 6);
        assert!(temp.0.join(orphan.relative_path).exists());
    }

    #[test]
    fn archive_inventory_rejects_unsafe_database_paths() {
        let temp = TempDir::new();
        assert!(inspect_archive_inventory(&temp.0, &["../outside.bin".into()]).is_err());
        assert!(inspect_archive_inventory(&temp.0, &["sources/../../outside.bin".into()]).is_err());
    }
}
