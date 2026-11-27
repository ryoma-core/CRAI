use serde::Serialize;
use sha2::{Digest, Sha256};

/// Source lineage available at retrieval time.
///
/// Generation and source-content hashes remain optional because the current
/// retrieval record does not carry those values. Missing lineage is explicit,
/// never inferred from a path or chunk identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KnowledgeProvenance {
    pub schema_version: u32,
    pub provenance_id: String,
    pub document_id: String,
    pub source_path: String,
    pub chunk_id: String,
    pub chunk_index: usize,
    pub chunk_content_sha256: String,
    pub generation_id: Option<String>,
    pub source_sha256: Option<String>,
    pub completeness: ProvenanceCompleteness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceCompleteness {
    ChunkLocatorOnly,
}

impl KnowledgeProvenance {
    pub fn from_retrieved_chunk(
        document_id: &str,
        source_path: &str,
        chunk_id: &str,
        chunk_index: usize,
        chunk_content: &str,
    ) -> Self {
        let chunk_content_sha256 = hex::encode(Sha256::digest(chunk_content.as_bytes()));
        let identity = format!(
            "cr-provenance-v1\0{document_id}\0{source_path}\0{chunk_id}\0{chunk_index}\0{chunk_content_sha256}"
        );
        let provenance_id = hex::encode(Sha256::digest(identity.as_bytes()));

        Self {
            schema_version: 1,
            provenance_id,
            document_id: document_id.to_owned(),
            source_path: source_path.to_owned(),
            chunk_id: chunk_id.to_owned(),
            chunk_index,
            chunk_content_sha256,
            generation_id: None,
            source_sha256: None,
            completeness: ProvenanceCompleteness::ChunkLocatorOnly,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provenance_id_is_stable_for_the_same_retrieved_chunk() {
        let first = KnowledgeProvenance::from_retrieved_chunk(
            "doc-1", "Rust/ownership.md", "chunk-1", 0, "ownership and borrowing",
        );
        let second = KnowledgeProvenance::from_retrieved_chunk(
            "doc-1", "Rust/ownership.md", "chunk-1", 0, "ownership and borrowing",
        );

        assert_eq!(first, second);
        assert_eq!(first.provenance_id.len(), 64);
    }

    #[test]
    fn provenance_id_changes_when_chunk_content_changes() {
        let first = KnowledgeProvenance::from_retrieved_chunk(
            "doc-1", "Rust/ownership.md", "chunk-1", 0, "old content",
        );
        let second = KnowledgeProvenance::from_retrieved_chunk(
            "doc-1", "Rust/ownership.md", "chunk-1", 0, "new content",
        );

        assert_ne!(first.provenance_id, second.provenance_id);
        assert_ne!(first.chunk_content_sha256, second.chunk_content_sha256);
    }

    #[test]
    fn unavailable_source_and_generation_metadata_are_not_invented() {
        let provenance = KnowledgeProvenance::from_retrieved_chunk(
            "doc-1", "Rust/ownership.md", "chunk-1", 0, "content",
        );

        assert_eq!(provenance.generation_id, None);
        assert_eq!(provenance.source_sha256, None);
        assert_eq!(provenance.completeness, ProvenanceCompleteness::ChunkLocatorOnly);
    }
}
