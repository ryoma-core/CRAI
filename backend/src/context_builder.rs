pub struct CitationSource {
    pub id: String,
    pub chunk_id: String,
    pub document_id: String,
    pub source_path: String,
    pub chunk_index: usize,
    pub score: f64,
    pub provenance: crate::provenance::KnowledgeProvenance,
    #[serde(skip)]
    pub evidence_content: String,
}