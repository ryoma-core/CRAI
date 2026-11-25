use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::Path,
};

pub const ANN_ARTIFACT_SCHEMA_VERSION: u32 = 2;
pub const ANN_BACKEND_HNSW: &str = "hnsw";

/// Provenance contract for an ANN index. The graph/data payload is stored
/// separately; this manifest is the compatibility gate before loading it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnnArtifactManifest {
    pub schema_version: u32,
    pub backend: String,
    pub generation_id: String,
    pub embedding_model_id: String,
    pub dimensions: usize,
    pub vector_count: usize,
    /// SHA-256 of the exact source embeddings artifact, not the graph.
    pub source_embedding_sha256: String,
    /// SHA-256 checksums of the serialized HNSW graph and vector data payloads.
    pub graph_sha256: String,
    pub data_sha256: String,
    pub parameters: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnArtifactExpectation<'a> {
    pub backend: &'a str,
    pub generation_id: &'a str,
    pub embedding_model_id: &'a str,
    pub dimensions: usize,
    pub vector_count: usize,
    pub source_embedding_sha256: &'a str,
}

impl AnnArtifactManifest {
    pub fn validate(&self, expected: &AnnArtifactExpectation<'_>) -> Result<(), String> {
        if self.schema_version != ANN_ARTIFACT_SCHEMA_VERSION {
            return Err(format!(
                "ANN artifact schema mismatch: expected {}, got {}",
                ANN_ARTIFACT_SCHEMA_VERSION, self.schema_version
            ));
        }
        if self.backend != expected.backend {
            return Err(format!(
                "ANN backend mismatch: expected {}, got {}",
                expected.backend, self.backend
            ));
        }
        if self.generation_id != expected.generation_id {
            return Err("ANN artifact Generation ID mismatch".into());
        }
        if self.embedding_model_id != expected.embedding_model_id {
            return Err("ANN artifact Embedding Model ID mismatch".into());
        }
        if self.dimensions != expected.dimensions || self.dimensions == 0 {
            return Err(format!(
                "ANN artifact dimension mismatch: expected {}, got {}",
                expected.dimensions, self.dimensions
            ));
        }
        if self.vector_count != expected.vector_count || self.vector_count == 0 {
            return Err(format!(
                "ANN artifact vector count mismatch: expected {}, got {}",
                expected.vector_count, self.vector_count
            ));
        }
        if !is_sha256_hex(&self.source_embedding_sha256)
            || !is_sha256_hex(expected.source_embedding_sha256)
            || self.source_embedding_sha256 != expected.source_embedding_sha256
        {
            return Err(
                "ANN artifact source embedding fingerprint mismatch or invalid SHA-256".into(),
            );
        }
        if !is_sha256_hex(&self.graph_sha256) || !is_sha256_hex(&self.data_sha256) {
            return Err("ANN graph/data payload checksum is missing or invalid".into());
        }
        if self.parameters.is_empty() {
            return Err("ANN artifact parameters must be explicit and versioned".into());
        }
        Ok(())
    }

    /// Verifies graph and data payload bytes against the checksums stored in the manifest.
    pub fn verify_payloads(&self, graph_path: &Path, data_path: &Path) -> Result<(), String> {
        self.validate_shape()?;
        let graph_hash = sha256_file(graph_path)?;
        let data_hash = sha256_file(data_path)?;
        if graph_hash != self.graph_sha256 {
            return Err("ANN graph payload checksum mismatch".into());
        }
        if data_hash != self.data_sha256 {
            return Err("ANN data payload checksum mismatch".into());
        }
        Ok(())
    }

    /// Writes a new manifest atomically without replacing an existing artifact.
    /// Callers must build and validate graph payload files in a staging directory
    /// before publishing the containing artifact directory.
    pub fn write_new_atomic(&self, path: &Path) -> Result<(), String> {
        self.validate_shape()?;
        let parent = path
            .parent()
            .ok_or_else(|| "ANN manifest path has no parent".to_string())?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("ANN manifest parent creation failed: {error}"))?;
        if path.exists() {
            return Err(format!(
                "Refusing to overwrite existing ANN manifest: {}",
                path.display()
            ));
        }

        let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let bytes = serde_json::to_vec_pretty(self)
                .map_err(|error| format!("ANN manifest serialization failed: {error}"))?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|error| format!("ANN manifest temp creation failed: {error}"))?;
            file.write_all(&bytes)
                .map_err(|error| format!("ANN manifest write failed: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("ANN manifest sync failed: {error}"))?;
            fs::hard_link(&temp, path)
                .map_err(|error| format!("ANN manifest no-clobber publish failed: {error}"))?;
            fs::remove_file(&temp)
                .map_err(|error| format!("ANN manifest temp cleanup failed: {error}"))?;
            Ok::<(), String>(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    fn validate_shape(&self) -> Result<(), String> {
        if self.schema_version != ANN_ARTIFACT_SCHEMA_VERSION
            || self.backend.trim().is_empty()
            || self.generation_id.trim().is_empty()
            || self.embedding_model_id.trim().is_empty()
            || self.dimensions == 0
            || self.vector_count == 0
            || !is_sha256_hex(&self.source_embedding_sha256)
            || !is_sha256_hex(&self.graph_sha256)
            || !is_sha256_hex(&self.data_sha256)
            || self.parameters.is_empty()
        {
            return Err("ANN manifest contains missing or invalid provenance fields".into());
        }
        Ok(())
    }
}

/// Atomically publishes a complete staged artifact directory without replacing
/// an existing immutable artifact. The staging directory must be a sibling of
/// destination so rename stays on one filesystem.
pub fn publish_staged_directory(staging: &Path, destination: &Path) -> Result<(), String> {
    if !staging.is_dir() {
        return Err(format!(
            "ANN staging directory does not exist: {}",
            staging.display()
        ));
    }
    if destination.exists() {
        return Err(format!(
            "Refusing to replace immutable ANN artifact: {}",
            destination.display()
        ));
    }
    let staging_parent = staging
        .parent()
        .ok_or_else(|| "ANN staging path has no parent".to_string())?;
    let destination_parent = destination
        .parent()
        .ok_or_else(|| "ANN destination path has no parent".to_string())?;
    if staging_parent != destination_parent {
        return Err("ANN staging and destination directories must share the same parent for atomic publication".into());
    }
    let manifest_path = staging.join("manifest.json");
    let manifest: AnnArtifactManifest = serde_json::from_slice(
        &fs::read(&manifest_path)
            .map_err(|error| format!("ANN staged manifest read failed: {error}"))?,
    )
    .map_err(|error| format!("ANN staged manifest parse failed: {error}"))?;
    let graph_path = staging.join("index.hnsw.graph");
    let data_path = staging.join("index.hnsw.data");
    manifest.verify_payloads(&graph_path, &data_path)?;
    fs::rename(staging, destination)
        .map_err(|error| format!("ANN artifact directory atomic publish failed: {error}"))?;
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path)
        .map_err(|error| format!("ANN payload open failed ({}): {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("ANN payload read failed ({}): {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> AnnArtifactManifest {
        AnnArtifactManifest {
            schema_version: ANN_ARTIFACT_SCHEMA_VERSION,
            backend: ANN_BACKEND_HNSW.into(),
            generation_id: "generation-42".into(),
            embedding_model_id: "embedding-model-v1".into(),
            dimensions: 3,
            vector_count: 2,
            source_embedding_sha256: "a".repeat(64),
            graph_sha256: "b".repeat(64),
            data_sha256: "c".repeat(64),
            parameters: BTreeMap::from([
                ("m".into(), "16".into()),
                ("ef_construction".into(), "200".into()),
                ("seed".into(), "42".into()),
            ]),
        }
    }

    const SOURCE_HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SOURCE_HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn expected<'a>() -> AnnArtifactExpectation<'a> {
        AnnArtifactExpectation {
            backend: ANN_BACKEND_HNSW,
            generation_id: "generation-42",
            embedding_model_id: "embedding-model-v1",
            dimensions: 3,
            vector_count: 2,
            source_embedding_sha256: SOURCE_HASH_A,
        }
    }

    #[test]
    fn accepts_matching_generation_model_dimensions_and_fingerprint() {
        assert!(manifest().validate(&expected()).is_ok());
    }

    #[test]
    fn rejects_stale_generation_model_dimensions_count_and_fingerprint() {
        let mut m = manifest();
        let mut e = expected();
        e.generation_id = "old-generation";
        assert!(m.validate(&e).is_err());
        e.generation_id = "generation-42";
        e.embedding_model_id = "other-model";
        assert!(m.validate(&e).is_err());
        e.embedding_model_id = "embedding-model-v1";
        e.dimensions = 4;
        assert!(m.validate(&e).is_err());
        e.dimensions = 3;
        e.vector_count = 3;
        assert!(m.validate(&e).is_err());
        e.vector_count = 2;
        e.source_embedding_sha256 = SOURCE_HASH_B;
        assert!(m.validate(&e).is_err());
        m.schema_version += 1;
        assert!(m.validate(&expected()).is_err());
    }

    #[test]
    fn rejects_manifest_without_parameters_or_valid_fingerprint() {
        let mut m = manifest();
        m.parameters.clear();
        assert!(m.validate_shape().is_err());
        m = manifest();
        m.source_embedding_sha256 = "not-a-hash".into();
        assert!(m.validate_shape().is_err());
        m = manifest();
        m.graph_sha256 = "bad".into();
        assert!(m.validate_shape().is_err());
    }

    #[test]
    fn verifies_graph_and_data_payload_checksums() {
        let root = std::env::temp_dir().join(format!("crai-ann-payload-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let graph = root.join("graph.bin");
        let data = root.join("data.bin");
        fs::write(&graph, b"graph-payload").unwrap();
        fs::write(&data, b"data-payload").unwrap();
        let mut m = manifest();
        m.graph_sha256 = sha256_file(&graph).unwrap();
        m.data_sha256 = sha256_file(&data).unwrap();
        assert!(m.verify_payloads(&graph, &data).is_ok());
        fs::write(&data, b"tampered-data").unwrap();
        assert!(m.verify_payloads(&graph, &data).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn writes_new_manifest_without_overwriting_existing_one() {
        let root = std::env::temp_dir().join(format!("crai-ann-manifest-{}", uuid::Uuid::new_v4()));
        let path = root.join("manifest.json");
        let m = manifest();
        m.write_new_atomic(&path).unwrap();
        let loaded: AnnArtifactManifest =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(loaded, m);
        assert!(m.write_new_atomic(&path).is_err());
        let _ = fs::remove_dir_all(root);
    }
}
