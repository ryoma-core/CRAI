use serde::Serialize;
use sha2::{Digest, Sha256};

pub const MAX_PATCH_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct PatchProposal {
    pub path: String,
    pub expected_sha256: String,
    pub proposed_sha256: String,
    pub original_content: String,
    pub proposed_content: String,
    pub unified_diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchError { InvalidPath, TooLarge, InvalidUtf8, StaleContent, InvalidProposal, ApprovalRequired }

impl std::fmt::Display for PatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { write!(f, "{self:?}") }
}
impl std::error::Error for PatchError {}

pub fn sha256_hex(bytes: &[u8]) -> String { hex::encode(Sha256::digest(bytes)) }

pub fn valid_patch_path(path: &str) -> bool {
    !path.trim().is_empty()
        && !path.contains('\\')
        && !path.contains('\0')
        && path.as_bytes().get(1) != Some(&b':')
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && std::path::Path::new(path).is_relative()
}

fn unified_diff(path: &str, before: &str, after: &str) -> String {
    let old: Vec<&str> = if before.is_empty() { Vec::new() } else { before.split_inclusive('\n').collect() };
    let new: Vec<&str> = if after.is_empty() { Vec::new() } else { after.split_inclusive('\n').collect() };
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    if old == new {
        return out;
    }
    let old_start = if old.is_empty() { 0 } else { 1 };
    let new_start = if new.is_empty() { 0 } else { 1 };
    out.push_str(&format!(
        "@@ -{old_start},{} +{new_start},{} @@\n",
        old.len(),
        new.len()
    ));
    for line in old {
        out.push('-');
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    }
    for line in new {
        out.push('+');
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    }
    out
}

pub fn create_proposal(path: &str, current: &[u8], proposed: &[u8]) -> Result<PatchProposal, PatchError> {
    if !valid_patch_path(path) { return Err(PatchError::InvalidPath); }
    if current.len() > MAX_PATCH_BYTES || proposed.len() > MAX_PATCH_BYTES { return Err(PatchError::TooLarge); }
    let original_content = std::str::from_utf8(current).map_err(|_| PatchError::InvalidUtf8)?;
    let proposed_content = std::str::from_utf8(proposed).map_err(|_| PatchError::InvalidUtf8)?;
    Ok(PatchProposal {
        path: path.to_string(), expected_sha256: sha256_hex(current), proposed_sha256: sha256_hex(proposed),
        original_content: original_content.to_string(), proposed_content: proposed_content.to_string(),
        unified_diff: unified_diff(path, original_content, proposed_content),
    })
}

/// Produces bytes only after explicit approval and an optimistic hash check.
pub fn approved_patch_bytes(proposal: &PatchProposal, current: &[u8], explicitly_approved: bool) -> Result<Vec<u8>, PatchError> {
    if !explicitly_approved { return Err(PatchError::ApprovalRequired); }
    if sha256_hex(current) != proposal.expected_sha256 { return Err(PatchError::StaleContent); }
    if sha256_hex(proposal.original_content.as_bytes()) != proposal.expected_sha256
        || sha256_hex(proposal.proposed_content.as_bytes()) != proposal.proposed_sha256 {
        return Err(PatchError::InvalidProposal);
    }
    Ok(proposal.proposed_content.as_bytes().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proposal_contains_hashes_and_diff() {
        let p = create_proposal("src/lib.rs", b"fn old() {}\n", b"fn new() {}\n").unwrap();
        assert_eq!(p.expected_sha256, sha256_hex(b"fn old() {}\n"));
        assert!(p.unified_diff.contains("--- a/src/lib.rs"));
        assert!(p.unified_diff.contains("-fn old() {}"));
        assert!(p.unified_diff.contains("+fn new() {}"));
    }
    #[test]
    fn unified_diff_uses_zero_based_empty_file_ranges() {
        let added = create_proposal("src/new.rs", b"", b"fn main() {}\n").unwrap();
        assert!(added.unified_diff.contains("@@ -0,0 +1,1 @@"));
        let removed = create_proposal("src/removed.rs", b"old\n", b"").unwrap();
        assert!(removed.unified_diff.contains("@@ -1,1 +0,0 @@"));
    }

    #[test]
    fn unified_diff_preserves_missing_final_newline() {
        let proposal = create_proposal("src/no-newline.rs", b"old", b"new").unwrap();
        assert!(proposal.unified_diff.contains("-old\n\\ No newline at end of file"));
        assert!(proposal.unified_diff.contains("+new\n\\ No newline at end of file"));
    }

    #[test]
    fn stale_hash_is_rejected_before_patch_bytes_are_produced() {
        let proposal = create_proposal("src/lib.rs", b"original", b"proposed").unwrap();
        let stale_result = approved_patch_bytes(&proposal, b"changed externally", true);
        assert_eq!(stale_result, Err(PatchError::StaleContent));
    }

    #[test]
    fn approval_and_hash_are_required() {
        let p = create_proposal("src/lib.rs", b"old", b"new").unwrap();
        assert_eq!(approved_patch_bytes(&p, b"old", false), Err(PatchError::ApprovalRequired));
        assert_eq!(approved_patch_bytes(&p, b"changed", true), Err(PatchError::StaleContent));
        assert_eq!(approved_patch_bytes(&p, b"old", true).unwrap(), b"new");
        let mut tampered = p.clone();
        tampered.proposed_content = "tampered".to_string();
        assert_eq!(approved_patch_bytes(&tampered, b"old", true), Err(PatchError::InvalidProposal));
    }
    #[test]
    fn rejects_unsafe_paths_and_large_payloads() {
        assert!(!valid_patch_path("../outside"));
        assert!(!valid_patch_path("C:/outside"));
        assert!(!valid_patch_path("src\\file.rs"));
        assert!(!valid_patch_path("."));
        assert!(!valid_patch_path("src/./file.rs"));
        assert!(!valid_patch_path("src//file.rs"));
        assert_eq!(create_proposal("src/file.rs", &vec![0; MAX_PATCH_BYTES + 1], b"x").unwrap_err(), PatchError::TooLarge);
    }
}
