use reqwest::Url;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    net::IpAddr,
    path::{Path, PathBuf},
};
use uuid::Uuid;

pub const MAX_SOURCE_BYTES: usize = 25 * 1024 * 1024;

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
            return Err("Private, loopback, link-local, or reserved IP addresses are not allowed".to_string());
        }
    }

    Ok(url)
}

fn is_non_public_address(address: IpAddr) -> bool {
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
                || (ip.octets()[0] == 198 && (18..=19).contains(&ip.octets()[1]))
        }
        IpAddr::V6(ip) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                || ip.to_ipv4_mapped().is_some_and(|mapped| is_non_public_address(IpAddr::V4(mapped)))
        }
    }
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
        return Err(format!("Source document exceeds the {MAX_SOURCE_BYTES}-byte limit"));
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
                Err(error) => Err(format!("Immutable archive entry could not be published: {error}")),
            }
        })();
        let _ = fs::remove_file(&temporary);
        write_result?;
    }

    Ok(ArchivedSource {
        sha256: digest,
        relative_path: relative_path.to_string_lossy().replace('\\\\', "/"),
        size_bytes: bytes.len(),
        content_type: content_type.to_string(),
    })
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
            "https://[::1]/doc",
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
        let first = store_original(&temp.0, &source_id, b"official document", "text/plain").unwrap();
        let second = store_original(&temp.0, &source_id, b"official document", "text/plain").unwrap();

        assert_eq!(first, second);
        assert_eq!(fs::read(temp.0.join(&first.relative_path)).unwrap(), b"official document");
    }

    #[test]
    fn original_archive_rejects_invalid_ids_and_oversized_payloads() {
        let temp = TempDir::new();
        assert!(store_original(&temp.0, "../escape", b"data", "text/plain").is_err());
        assert!(store_original(&temp.0, &Uuid::new_v4().to_string(), &vec![0; MAX_SOURCE_BYTES + 1], "application/octet-stream").is_err());
    }
}
