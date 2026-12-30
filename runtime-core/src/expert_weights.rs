use std::collections::{HashMap, HashSet};

use crate::expert_cache::ExpertId;

/// A verified byte range for one tensor belonging to a layer-scoped MoE expert.
/// Offsets are absolute file offsets, such as GgufTensorInfo::absolute_offset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpertTensorRange {
    pub tensor_name: String,
    pub offset: u64,
    pub byte_len: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpertWeightDescriptor {
    pub expert: ExpertId,
    pub tensors: Vec<ExpertTensorRange>,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExpertWeightError {
    ZeroFileSize,
    EmptyTensorName,
    EmptyExpert(ExpertId),
    ZeroTensorBytes(String),
    DuplicateExpert(ExpertId),
    DuplicateTensorName {
        expert: ExpertId,
        tensor_name: String,
    },
    UnknownExpert(ExpertId),
    TensorOutOfBounds {
        tensor_name: String,
        offset: u64,
        byte_len: u64,
        file_size: u64,
    },
    ArithmeticOverflow,
}
impl std::fmt::Display for ExpertWeightError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ZeroFileSize => f.write_str("weight file size must be non-zero"),
            Self::EmptyTensorName => f.write_str("expert tensor name must not be empty"),
            Self::EmptyExpert(id) => write!(
                f,
                "expert has no tensor ranges: layer {}, expert {}",
                id.layer_index, id.expert_index
            ),
            Self::ZeroTensorBytes(name) => {
                write!(f, "expert tensor has zero or unknown byte length: {name}")
            }
            Self::DuplicateExpert(id) => write!(
                f,
                "expert weight descriptor already exists: layer {}, expert {}",
                id.layer_index, id.expert_index
            ),
            Self::DuplicateTensorName {
                expert,
                tensor_name,
            } => write!(
                f,
                "duplicate tensor {tensor_name} for layer {}, expert {}",
                expert.layer_index, expert.expert_index
            ),
            Self::UnknownExpert(id) => write!(
                f,
                "expert weight descriptor not found: layer {}, expert {}",
                id.layer_index, id.expert_index
            ),
            Self::TensorOutOfBounds {
                tensor_name,
                offset,
                byte_len,
                file_size,
            } => write!(
                f,
                "tensor {tensor_name} range [{offset}, {}) exceeds weight file size {file_size}",
                offset.saturating_add(*byte_len)
            ),
            Self::ArithmeticOverflow => f.write_str("expert tensor range arithmetic overflow"),
        }
    }
}
impl std::error::Error for ExpertWeightError {}

/// Immutable inventory of expert tensor ranges in one model weight file.
/// It does not infer tensor naming conventions; a verified model adapter supplies the mapping.
#[derive(Clone, Debug)]
pub struct ExpertWeightManifest {
    file_size: u64,
    experts: HashMap<ExpertId, ExpertWeightDescriptor>,
}
impl ExpertWeightManifest {
    pub fn new(file_size: u64) -> Result<Self, ExpertWeightError> {
        if file_size == 0 {
            return Err(ExpertWeightError::ZeroFileSize);
        }
        Ok(Self {
            file_size,
            experts: HashMap::new(),
        })
    }

    pub fn register(
        &mut self,
        expert: ExpertId,
        tensors: Vec<ExpertTensorRange>,
    ) -> Result<(), ExpertWeightError> {
        if self.experts.contains_key(&expert) {
            return Err(ExpertWeightError::DuplicateExpert(expert));
        }
        if tensors.is_empty() {
            return Err(ExpertWeightError::EmptyExpert(expert));
        }

        let mut names = HashSet::with_capacity(tensors.len());
        let mut total_bytes = 0u64;
        for tensor in &tensors {
            if tensor.tensor_name.trim().is_empty() {
                return Err(ExpertWeightError::EmptyTensorName);
            }
            if tensor.byte_len == 0 {
                return Err(ExpertWeightError::ZeroTensorBytes(
                    tensor.tensor_name.clone(),
                ));
            }
            if !names.insert(tensor.tensor_name.clone()) {
                return Err(ExpertWeightError::DuplicateTensorName {
                    expert,
                    tensor_name: tensor.tensor_name.clone(),
                });
            }
            let end = tensor
                .offset
                .checked_add(tensor.byte_len)
                .ok_or(ExpertWeightError::ArithmeticOverflow)?;
            if end > self.file_size {
                return Err(ExpertWeightError::TensorOutOfBounds {
                    tensor_name: tensor.tensor_name.clone(),
                    offset: tensor.offset,
                    byte_len: tensor.byte_len,
                    file_size: self.file_size,
                });
            }
            total_bytes = total_bytes
                .checked_add(tensor.byte_len)
                .ok_or(ExpertWeightError::ArithmeticOverflow)?;
        }

        self.experts.insert(
            expert,
            ExpertWeightDescriptor {
                expert,
                tensors,
                total_bytes,
            },
        );
        Ok(())
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }
    pub fn expert(&self, id: ExpertId) -> Result<&ExpertWeightDescriptor, ExpertWeightError> {
        self.experts
            .get(&id)
            .ok_or(ExpertWeightError::UnknownExpert(id))
    }
    pub fn expert_ids(&self) -> Vec<ExpertId> {
        let mut ids: Vec<_> = self.experts.keys().copied().collect();
        ids.sort_unstable();
        ids
    }
    pub fn expert_count(&self) -> usize {
        self.experts.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(name: &str, offset: u64, byte_len: u64) -> ExpertTensorRange {
        ExpertTensorRange {
            tensor_name: name.to_owned(),
            offset,
            byte_len,
        }
    }

    #[test]
    fn registers_layer_scoped_expert_tensor_ranges() {
        let mut manifest = ExpertWeightManifest::new(1024).unwrap();
        let a = ExpertId::new(0, 2);
        let b = ExpertId::new(1, 2);
        manifest
            .register(
                a,
                vec![
                    range("blk.0.experts.2.up", 128, 256),
                    range("blk.0.experts.2.down", 384, 128),
                ],
            )
            .unwrap();
        manifest
            .register(b, vec![range("blk.1.experts.2.up", 512, 256)])
            .unwrap();
        assert_eq!(manifest.expert_count(), 2);
        assert_eq!(manifest.expert(a).unwrap().total_bytes, 384);
        assert_ne!(manifest.expert_ids()[0], manifest.expert_ids()[1]);
    }

    #[test]
    fn rejects_ranges_outside_file() {
        let mut manifest = ExpertWeightManifest::new(100).unwrap();
        let result = manifest.register(ExpertId::new(0, 0), vec![range("expert", 90, 20)]);
        assert!(matches!(
            result,
            Err(ExpertWeightError::TensorOutOfBounds { .. })
        ));
    }

    #[test]
    fn rejects_unknown_tensor_extent() {
        let mut manifest = ExpertWeightManifest::new(100).unwrap();
        assert_eq!(
            manifest.register(ExpertId::new(0, 0), vec![range("unknown", 0, 0)]),
            Err(ExpertWeightError::ZeroTensorBytes("unknown".to_owned()))
        );
    }

    #[test]
    fn rejects_duplicate_tensor_names_within_expert() {
        let mut manifest = ExpertWeightManifest::new(100).unwrap();
        let result = manifest.register(
            ExpertId::new(0, 0),
            vec![range("same", 0, 10), range("same", 20, 10)],
        );
        assert!(matches!(
            result,
            Err(ExpertWeightError::DuplicateTensorName { .. })
        ));
    }
}
