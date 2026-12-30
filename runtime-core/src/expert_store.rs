//! Connects verified Expert tensor byte ranges to bounded Windows file views.
//!
//! The manifest remains architecture-adapter supplied. This module never guesses tensor
//! names or extents; it only resolves a verified range and maps that one range on demand.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::expert_cache::ExpertId;
use crate::expert_weights::{ExpertWeightError, ExpertWeightManifest};
use crate::mapping::{MappedRegion, MappingError, WeightManager};

#[derive(Debug)]
pub enum ExpertWeightStoreError {
    Manifest(ExpertWeightError),
    Mapping(MappingError),
    FileSizeMismatch {
        manifest_bytes: u64,
        actual_bytes: u64,
    },
    UnknownTensor {
        expert: ExpertId,
        tensor_name: String,
    },
}

impl std::fmt::Display for ExpertWeightStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Manifest(error) => write!(f, "expert manifest error: {error}"),
            Self::Mapping(error) => write!(f, "expert weight mapping error: {error}"),
            Self::FileSizeMismatch { manifest_bytes, actual_bytes } => write!(
                f,
                "expert manifest file size mismatch: manifest has {manifest_bytes} bytes, file has {actual_bytes}"
            ),
            Self::UnknownTensor { expert, tensor_name } => write!(
                f,
                "tensor {tensor_name} is not registered for layer {}, expert {}",
                expert.layer_index, expert.expert_index
            ),
        }
    }
}

impl std::error::Error for ExpertWeightStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Manifest(error) => Some(error),
            Self::Mapping(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ExpertWeightError> for ExpertWeightStoreError {
    fn from(value: ExpertWeightError) -> Self {
        Self::Manifest(value)
    }
}

impl From<MappingError> for ExpertWeightStoreError {
    fn from(value: MappingError) -> Self {
        Self::Mapping(value)
    }
}

/// One tensor view. The underlying Windows view and section remain alive while this
/// value or any clone of its MappedRegion exists.
#[derive(Clone, Debug)]
pub struct MappedExpertTensor {
    pub expert: ExpertId,
    pub tensor_name: String,
    pub file_offset: u64,
    region: MappedRegion,
}

impl MappedExpertTensor {
    pub fn as_bytes(&self) -> &[u8] {
        self.region.as_slice()
    }

    pub fn len(&self) -> usize {
        self.region.len()
    }

    pub fn is_empty(&self) -> bool {
        self.region.is_empty()
    }

    pub fn mapped_view_len(&self) -> usize {
        self.region.mapped_view_len()
    }

    pub fn region(&self) -> &MappedRegion {
        &self.region
    }
}

/// Read-only bridge between a verified ExpertWeightManifest and WeightManager.
///
/// Only one tensor range is mapped per call. Callers should release each returned
/// tensor view after staging/consumption instead of mapping every tensor for an
/// entire Expert at once. This keeps virtual views and their lifetimes bounded.
#[derive(Debug)]
pub struct ExpertWeightReader {
    path: PathBuf,
    manager: Arc<WeightManager>,
    manifest: Arc<ExpertWeightManifest>,
}

impl ExpertWeightReader {
    pub fn open(
        path: impl AsRef<Path>,
        manifest: ExpertWeightManifest,
    ) -> Result<Self, ExpertWeightStoreError> {
        let path = path.as_ref().canonicalize().map_err(MappingError::from)?;
        let manager = Arc::new(WeightManager::new());
        Self::with_manager(path, manifest, manager)
    }

    pub fn with_manager(
        path: impl AsRef<Path>,
        manifest: ExpertWeightManifest,
        manager: Arc<WeightManager>,
    ) -> Result<Self, ExpertWeightStoreError> {
        let path = path.as_ref().canonicalize().map_err(MappingError::from)?;
        let mapped = manager.map_file(&path)?;
        let actual_bytes = mapped.len();
        if actual_bytes != manifest.file_size() {
            return Err(ExpertWeightStoreError::FileSizeMismatch {
                manifest_bytes: manifest.file_size(),
                actual_bytes,
            });
        }
        drop(mapped);

        Ok(Self {
            path,
            manager,
            manifest: Arc::new(manifest),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn manifest(&self) -> &ExpertWeightManifest {
        &self.manifest
    }

    /// Resolves the exact manifest entry and maps only that tensor's byte range.
    pub fn map_tensor(
        &self,
        expert: ExpertId,
        tensor_name: &str,
    ) -> Result<MappedExpertTensor, ExpertWeightStoreError> {
        let descriptor = self.manifest.expert(expert)?;
        let tensor = descriptor
            .tensors
            .iter()
            .find(|tensor| tensor.tensor_name == tensor_name)
            .ok_or_else(|| ExpertWeightStoreError::UnknownTensor {
                expert,
                tensor_name: tensor_name.to_owned(),
            })?;

        let region = self
            .manager
            .region(&self.path, tensor.offset, tensor.byte_len)?;
        Ok(MappedExpertTensor {
            expert,
            tensor_name: tensor.tensor_name.clone(),
            file_offset: tensor.offset,
            region,
        })
    }

    /// Drops the manager's mapping reference. Existing tensor views remain valid until
    /// their final clone is dropped; a later map_tensor call reopens the file mapping.
    pub fn release_file_mapping(&self) -> Result<bool, ExpertWeightStoreError> {
        Ok(self.manager.unmap_file(&self.path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expert_weights::ExpertTensorRange;
    use std::fs;

    fn temp_file() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "crazy-ai-expert-store-{}-{}.bin",
            std::process::id(),
            NEXT_FILE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::write(&path, b"0123456789abcdefghijklmnop").unwrap();
        path
    }

    static NEXT_FILE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    fn manifest(file_size: u64) -> ExpertWeightManifest {
        let mut manifest = ExpertWeightManifest::new(file_size).unwrap();
        manifest
            .register(
                ExpertId::new(2, 5),
                vec![
                    ExpertTensorRange {
                        tensor_name: "blk.2.experts.5.up".into(),
                        offset: 4,
                        byte_len: 6,
                    },
                    ExpertTensorRange {
                        tensor_name: "blk.2.experts.5.down".into(),
                        offset: 12,
                        byte_len: 5,
                    },
                ],
            )
            .unwrap();
        manifest
    }

    #[test]
    fn maps_only_the_requested_manifest_tensor() {
        let path = temp_file();
        let reader = ExpertWeightReader::open(&path, manifest(26)).unwrap();
        let tensor = reader
            .map_tensor(ExpertId::new(2, 5), "blk.2.experts.5.down")
            .unwrap();

        assert_eq!(tensor.file_offset, 12);
        assert_eq!(tensor.as_bytes(), b"cdefg");
        assert_eq!(tensor.len(), 5);

        reader.release_file_mapping().unwrap();
        assert_eq!(tensor.as_bytes(), b"cdefg");
        drop(tensor);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_manifest_for_a_different_file_size() {
        let path = temp_file();
        let result = ExpertWeightReader::open(&path, manifest(25));
        assert!(matches!(
            result,
            Err(ExpertWeightStoreError::FileSizeMismatch {
                manifest_bytes: 25,
                actual_bytes: 26
            })
        ));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_tensor_names_not_in_the_expert_descriptor() {
        let path = temp_file();
        let reader = ExpertWeightReader::open(&path, manifest(26)).unwrap();
        assert!(matches!(
            reader.map_tensor(ExpertId::new(2, 5), "not-registered"),
            Err(ExpertWeightStoreError::UnknownTensor { .. })
        ));
        reader.release_file_mapping().unwrap();
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_unknown_expert_identity() {
        let path = temp_file();
        let reader = ExpertWeightReader::open(&path, manifest(26)).unwrap();
        assert!(matches!(
            reader.map_tensor(ExpertId::new(9, 5), "blk.2.experts.5.up"),
            Err(ExpertWeightStoreError::Manifest(
                ExpertWeightError::UnknownExpert(_)
            ))
        ));
        reader.release_file_mapping().unwrap();
        fs::remove_file(path).unwrap();
    }
}
