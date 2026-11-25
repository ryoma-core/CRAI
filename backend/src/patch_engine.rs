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
pub enum PatchError {
    InvalidPath,
    TooLarge,
    InvalidUtf8,
    StaleContent,
    InvalidProposal,
    ApprovalRequired,
}

impl std::fmt::Display for PatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for PatchError {}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

pub fn valid_patch_path(path: &str) -> bool {
    !path.trim().is_empty()
        && !path.contains('\\')
        && !path.contains('\0')
        && !path.starts_with('/')
        && path.as_bytes().get(1) != Some(&b':')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && std::path::Path::new(path).is_relative()
}

#[derive(Clone, Copy)]
enum DiffOp {
    Equal { old: usize, new: usize },
    Delete { old: usize, new_pos: usize },
    Insert { old_pos: usize, new: usize },
}

const MAX_DIFF_DIAGONALS: usize = 1_000_000;

fn coarse_diff_ops(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - suffix - 1] == new[new.len() - suffix - 1]
    {
        suffix += 1;
    }

    let mut ops = Vec::with_capacity(old.len() + new.len());
    for index in 0..prefix {
        ops.push(DiffOp::Equal {
            old: index,
            new: index,
        });
    }
    for index in prefix..(old.len() - suffix) {
        ops.push(DiffOp::Delete {
            old: index,
            new_pos: prefix,
        });
    }
    for index in prefix..(new.len() - suffix) {
        ops.push(DiffOp::Insert {
            old_pos: old.len() - suffix,
            new: index,
        });
    }
    for offset in 0..suffix {
        ops.push(DiffOp::Equal {
            old: old.len() - suffix + offset,
            new: new.len() - suffix + offset,
        });
    }
    ops
}

fn myers_diff_ops(old: &[&str], new: &[&str]) -> Vec<DiffOp> {
    let n = old.len() as isize;
    let m = new.len() as isize;
    let max_distance = old.len() + new.len();
    let offset = max_distance;
    let mut frontier = vec![-1isize; max_distance * 2 + 3];
    frontier[offset + 1] = 0;

    let mut trace = Vec::<Vec<isize>>::new();
    let mut distance = 0usize;
    let mut found = false;
    let mut work = 0usize;

    for d in 0..=max_distance {
        let d_signed = d as isize;
        let mut diagonal = -d_signed;
        while diagonal <= d_signed {
            work += 1;
            if work > MAX_DIFF_DIAGONALS {
                return coarse_diff_ops(old, new);
            }

            let index = (offset as isize + diagonal) as usize;
            let mut x = if diagonal == -d_signed
                || (diagonal != d_signed && frontier[index - 1] < frontier[index + 1])
            {
                frontier[index + 1]
            } else {
                frontier[index - 1] + 1
            };
            let mut y = x - diagonal;

            while x < n && y < m && old[x as usize] == new[y as usize] {
                x += 1;
                y += 1;
            }
            frontier[index] = x;

            if x >= n && y >= m {
                distance = d;
                found = true;
                break;
            }
            diagonal += 2;
        }

        trace.push(frontier[offset - d..=offset + d].to_vec());
        if found {
            break;
        }
    }

    let mut x = n;
    let mut y = m;
    let mut reversed = Vec::<DiffOp>::with_capacity(old.len() + new.len());

    for d in (1..=distance).rev() {
        let previous = &trace[d - 1];
        let previous_distance = (d - 1) as isize;
        let diagonal = x - y;
        let previous_diagonal = if diagonal == -(d as isize)
            || (diagonal != d as isize
                && previous[(diagonal - 1 + previous_distance) as usize]
                    < previous[(diagonal + 1 + previous_distance) as usize])
        {
            diagonal + 1
        } else {
            diagonal - 1
        };
        let previous_x = previous[(previous_diagonal + previous_distance) as usize];
        let previous_y = previous_x - previous_diagonal;

        while x > previous_x && y > previous_y {
            x -= 1;
            y -= 1;
            reversed.push(DiffOp::Equal {
                old: x as usize,
                new: y as usize,
            });
        }

        if x == previous_x {
            y -= 1;
            reversed.push(DiffOp::Insert {
                old_pos: x as usize,
                new: y as usize,
            });
        } else {
            x -= 1;
            reversed.push(DiffOp::Delete {
                old: x as usize,
                new_pos: y as usize,
            });
        }
    }

    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        reversed.push(DiffOp::Equal {
            old: x as usize,
            new: y as usize,
        });
    }
    while x > 0 {
        x -= 1;
        reversed.push(DiffOp::Delete {
            old: x as usize,
            new_pos: 0,
        });
    }
    while y > 0 {
        y -= 1;
        reversed.push(DiffOp::Insert {
            old_pos: 0,
            new: y as usize,
        });
    }

    reversed.reverse();
    reversed
}

fn unified_diff(path: &str, before: &str, after: &str) -> String {
    let old: Vec<&str> = if before.is_empty() {
        Vec::new()
    } else {
        before.split_inclusive('\n').collect()
    };
    let new: Vec<&str> = if after.is_empty() {
        Vec::new()
    } else {
        after.split_inclusive('\n').collect()
    };

    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    let ops = myers_diff_ops(&old, &new);
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(index, op)| {
            if matches!(op, DiffOp::Equal { .. }) {
                None
            } else {
                Some(index)
            }
        })
        .collect();

    if changed.is_empty() {
        return out;
    }

    let mut groups = Vec::<(usize, usize)>::new();
    let mut first = changed[0];
    let mut last = changed[0];
    for index in changed.into_iter().skip(1) {
        if index - last <= 7 {
            last = index;
        } else {
            groups.push((first, last));
            first = index;
            last = index;
        }
    }
    groups.push((first, last));

    for (first_change, last_change) in groups {
        let start = first_change.saturating_sub(3);
        let end = (last_change + 4).min(ops.len());
        let old_position = match ops[start] {
            DiffOp::Equal { old, .. } | DiffOp::Delete { old, .. } => old,
            DiffOp::Insert { old_pos, .. } => old_pos,
        };
        let new_position = match ops[start] {
            DiffOp::Equal { new, .. } | DiffOp::Insert { new, .. } => new,
            DiffOp::Delete { new_pos, .. } => new_pos,
        };
        let hunk = &ops[start..end];
        let old_count = hunk
            .iter()
            .filter(|op| !matches!(op, DiffOp::Insert { .. }))
            .count();
        let new_count = hunk
            .iter()
            .filter(|op| !matches!(op, DiffOp::Delete { .. }))
            .count();
        let old_start = if old_count == 0 {
            old_position
        } else {
            old_position + 1
        };
        let new_start = if new_count == 0 {
            new_position
        } else {
            new_position + 1
        };

        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));

        for op in hunk {
            let (prefix, line) = match *op {
                DiffOp::Equal { old: old_index, .. } => (' ', old[old_index]),
                DiffOp::Delete { old: old_index, .. } => ('-', old[old_index]),
                DiffOp::Insert { new: new_index, .. } => ('+', new[new_index]),
            };
            out.push(prefix);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }

    out
}
pub fn create_proposal(
    path: &str,
    current: &[u8],
    proposed: &[u8],
) -> Result<PatchProposal, PatchError> {
    if !valid_patch_path(path) {
        return Err(PatchError::InvalidPath);
    }
    if current.len() > MAX_PATCH_BYTES || proposed.len() > MAX_PATCH_BYTES {
        return Err(PatchError::TooLarge);
    }
    let original_content = std::str::from_utf8(current).map_err(|_| PatchError::InvalidUtf8)?;
    let proposed_content = std::str::from_utf8(proposed).map_err(|_| PatchError::InvalidUtf8)?;
    Ok(PatchProposal {
        path: path.to_string(),
        expected_sha256: sha256_hex(current),
        proposed_sha256: sha256_hex(proposed),
        original_content: original_content.to_string(),
        proposed_content: proposed_content.to_string(),
        unified_diff: unified_diff(path, original_content, proposed_content),
    })
}

/// Produces bytes only after explicit approval and an optimistic hash check.
pub fn approved_patch_bytes(
    proposal: &PatchProposal,
    current: &[u8],
    explicitly_approved: bool,
) -> Result<Vec<u8>, PatchError> {
    if !explicitly_approved {
        return Err(PatchError::ApprovalRequired);
    }
    if sha256_hex(current) != proposal.expected_sha256 {
        return Err(PatchError::StaleContent);
    }
    if sha256_hex(proposal.original_content.as_bytes()) != proposal.expected_sha256
        || sha256_hex(proposal.proposed_content.as_bytes()) != proposal.proposed_sha256
    {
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
    fn unified_diff_emits_separate_hunks_for_distant_changes() {
        let before =
            "one\nkeep-a\nkeep-b\nkeep-c\nkeep-d\nkeep-e\nkeep-f\nkeep-g\nkeep-h\nkeep-i\nten\n";
        let after =
            "ONE\nkeep-a\nkeep-b\nkeep-c\nkeep-d\nkeep-e\nkeep-f\nkeep-g\nkeep-h\nkeep-i\nTEN\n";
        let proposal =
            create_proposal("src/large.rs", before.as_bytes(), after.as_bytes()).unwrap();
        let hunks = proposal.unified_diff.matches("@@ ").count();
        assert_eq!(
            hunks, 2,
            "distant edits should remain separate reviewable hunks"
        );
        assert!(proposal.unified_diff.contains("-one\n"));
        assert!(proposal.unified_diff.contains("+ONE\n"));
        assert!(proposal.unified_diff.contains("-ten\n"));
        assert!(proposal.unified_diff.contains("+TEN\n"));
        assert!(proposal.unified_diff.contains(" keep-b\n"));
    }

    #[test]
    fn unified_diff_keeps_unchanged_context_without_replacing_the_whole_file() {
        let before = "line-1\nline-2\nline-3\nline-4\nline-5\nline-6\nline-7\nline-8\n";
        let after = "line-1\nline-2\nline-3\nchanged\nline-5\nline-6\nline-7\nline-8\n";
        let proposal =
            create_proposal("src/context.rs", before.as_bytes(), after.as_bytes()).unwrap();
        assert!(proposal.unified_diff.contains(" line-2\n"));
        assert!(proposal.unified_diff.contains(" line-5\n"));
        assert!(!proposal.unified_diff.contains("-line-1\n"));
        assert!(!proposal.unified_diff.contains("+line-8\n"));
        assert_eq!(proposal.unified_diff.matches("@@ ").count(), 1);
    }

    #[test]
    fn valid_patch_path_rejects_posix_absolute_paths() {
        assert!(!valid_patch_path("/etc/passwd"));
        assert!(!valid_patch_path("/tmp/outside.rs"));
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
        assert!(proposal
            .unified_diff
            .contains("-old\n\\ No newline at end of file"));
        assert!(proposal
            .unified_diff
            .contains("+new\n\\ No newline at end of file"));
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
        assert_eq!(
            approved_patch_bytes(&p, b"old", false),
            Err(PatchError::ApprovalRequired)
        );
        assert_eq!(
            approved_patch_bytes(&p, b"changed", true),
            Err(PatchError::StaleContent)
        );
        assert_eq!(approved_patch_bytes(&p, b"old", true).unwrap(), b"new");
        let mut tampered = p.clone();
        tampered.proposed_content = "tampered".to_string();
        assert_eq!(
            approved_patch_bytes(&tampered, b"old", true),
            Err(PatchError::InvalidProposal)
        );
    }
    #[test]
    fn rejects_unsafe_paths_and_large_payloads() {
        assert!(!valid_patch_path("../outside"));
        assert!(!valid_patch_path("C:/outside"));
        assert!(!valid_patch_path("src\\file.rs"));
        assert!(!valid_patch_path("."));
        assert!(!valid_patch_path("src/./file.rs"));
        assert!(!valid_patch_path("src//file.rs"));
        assert_eq!(
            create_proposal("src/file.rs", &vec![0; MAX_PATCH_BYTES + 1], b"x").unwrap_err(),
            PatchError::TooLarge
        );
    }
}
