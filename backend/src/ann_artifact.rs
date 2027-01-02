use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

pub const ANN_ARTIFACT_SCHEMA_VERSION: u32 = 3;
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
    /// SHA-256 of the exact ordered source embedding JSONL bytes used to build the graph.
    /// Required compatibility fingerprint; legacy artifacts without it are rejected.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_embedding_sha256: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub graph_sha256: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub data_sha256: String,
    /// SHA-256 over every immutable payload file in this artifact generation.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub artifact_payload_sha256: String,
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

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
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
        if !is_sha256_hex(&self.source_embedding_sha256) {
            return Err("ANN artifact source embedding fingerprint is missing or malformed".into());
        }
        if !is_sha256_hex(expected.source_embedding_sha256) {
            return Err("Expected source embedding fingerprint is missing or malformed".into());
        }
        if !self
            .source_embedding_sha256
            .eq_ignore_ascii_case(expected.source_embedding_sha256)
        {
            return Err("ANN artifact source embedding fingerprint mismatch".into());
        }
        if !is_sha256_hex(&self.artifact_payload_sha256) {
            return Err("ANN artifact payload checksum is missing or malformed".into());
        }
        if self.parameters.is_empty() {
            return Err("ANN artifact parameters must be explicit and versioned".into());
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
            || !is_sha256_hex(&self.artifact_payload_sha256)
            || self.parameters.is_empty()
        {
            return Err("ANN manifest contains missing or invalid provenance fields".into());
        }
        Ok(())
    }
}

/// Hash all immutable artifact payload files in deterministic relative-path
/// order. The manifest is excluded to avoid a self-referential checksum.
pub fn artifact_payload_sha256(artifact_path: &Path) -> Result<String, String> {
    use sha2::Digest;
    use std::io::Read;

    fn collect(directory: &Path, files: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
        let entries = fs::read_dir(directory)
            .map_err(|error| format!("ANN payload directory read failed: {error}"))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("ANN payload entry read failed: {error}"))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|error| format!("ANN payload file type read failed: {error}"))?;
            if kind.is_dir() {
                collect(&path, files)?;
            } else if kind.is_file()
                && path.file_name().and_then(|name| name.to_str()) != Some("manifest.json")
            {
                files.push(path);
            } else if kind.is_symlink() {
                return Err("ANN artifact payload must not contain symbolic links".into());
            }
        }
        Ok(())
    }

    let mut files = Vec::new();
    collect(artifact_path, &mut files)?;
    files.sort_by(|left, right| {
        left.strip_prefix(artifact_path)
            .unwrap_or(left)
            .to_string_lossy()
            .cmp(
                &right
                    .strip_prefix(artifact_path)
                    .unwrap_or(right)
                    .to_string_lossy(),
            )
    });
    if files.is_empty() {
        return Err("ANN artifact contains no payload files".into());
    }
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"CRAI-ANN-ARTIFACT-PAYLOAD-V1");
    for path in files {
        let relative = path
            .strip_prefix(artifact_path)
            .map_err(|error| format!("ANN payload path is outside artifact: {error}"))?
            .to_string_lossy()
            .replace('\\', "/");
        let relative_bytes = relative.as_bytes();
        hasher.update((relative_bytes.len() as u64).to_le_bytes());
        hasher.update(relative_bytes);
        let mut file = fs::File::open(&path)
            .map_err(|error| format!("ANN payload file open failed: {error}"))?;
        let mut buffer = [0u8; 1024 * 1024];
        loop {
            let read = file
                .read(&mut buffer)
                .map_err(|error| format!("ANN payload file read failed: {error}"))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn validate_artifact_payload(
    artifact_path: &Path,
    manifest: &AnnArtifactManifest,
) -> Result<(), String> {
    let actual = artifact_payload_sha256(artifact_path)?;
    if !actual.eq_ignore_ascii_case(&manifest.artifact_payload_sha256) {
        return Err("ANN artifact payload checksum mismatch".into());
    }
    Ok(())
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
    fs::rename(staging, destination)
        .map_err(|error| format!("ANN artifact directory atomic publish failed: {error}"))?;
    Ok(())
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
            artifact_payload_sha256: "d".repeat(64),
            parameters: BTreeMap::from([
                ("m".into(), "16".into()),
                ("ef_construction".into(), "200".into()),
                ("seed".into(), "42".into()),
            ]),
        }
    }

    const SOURCE_HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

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
    fn accepts_matching_generation_model_dimensions_without_corpus_fingerprint() {
        assert!(manifest().validate(&expected()).is_ok());
    }

    #[test]
    fn rejects_stale_generation_model_dimensions_and_count() {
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
        m.schema_version += 1;
        assert!(m.validate(&expected()).is_err());
    }

    #[test]
    fn rejects_legacy_manifests_without_source_fingerprint() {
        let mut m = manifest();
        m.source_embedding_sha256.clear();
        m.graph_sha256.clear();
        m.data_sha256.clear();
        assert!(m.validate_shape().is_err());
        assert!(m.validate(&expected()).is_err());
        m.source_embedding_sha256 = "not-a-checksum".into();
        assert!(m.validate_shape().is_err());
        m.source_embedding_sha256 = "a".repeat(64);
        m.graph_sha256 = "not-a-checksum".into();
        m.data_sha256 = "also-not-a-checksum".into();
        assert!(m.validate(&expected()).is_ok());
        m.parameters.clear();
        assert!(m.validate_shape().is_err());
    }

    #[test]
    fn detects_payload_tampering() {
        let root = std::env::temp_dir().join(format!("crai-ann-payload-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let payload = root.join("index.payload");
        fs::write(&payload, b"original payload").unwrap();
        let mut m = manifest();
        m.artifact_payload_sha256 = artifact_payload_sha256(&root).unwrap();
        validate_artifact_payload(&root, &m).unwrap();
        fs::write(&payload, b"tampered payload").unwrap();
        assert!(validate_artifact_payload(&root, &m).is_err());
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
