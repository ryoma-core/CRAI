use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GgufLimits {
    pub max_tensors: u64,
    pub max_metadata_entries: u64,
    pub max_string_bytes: u64,
    pub max_array_items: u64,
    pub max_header_bytes: u64,
    pub max_dimensions: u32,
    pub max_nesting_depth: u32,
}
impl Default for GgufLimits {
    fn default() -> Self {
        Self {
            max_tensors: 1_000_000,
            max_metadata_entries: 1_000_000,
            max_string_bytes: 16 * 1024 * 1024,
            max_array_items: 16_000_000,
            max_header_bytes: 512 * 1024 * 1024,
            max_dimensions: 8,
            max_nesting_depth: 8,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum GgufValue {
    U64(u64),
    I64(i64),
    F64(f64),
    Bool(bool),
    String(String),
    ArraySummary { element_type: u32, count: u64 },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GgufTensorInfo {
    pub name: String,
    pub dimensions: Vec<u64>,
    pub ggml_type: u32,
    pub relative_offset: u64,
    pub absolute_offset: u64,
    pub byte_len: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GgufModelDescriptor {
    pub architecture: String,
    pub model_name: Option<String>,
    pub context_length: Option<u64>,
    pub block_count: Option<u64>,
    pub embedding_length: Option<u64>,
    pub attention_head_count: Option<u64>,
    pub kv_head_count: Option<u64>,
    pub expert_count: Option<u64>,
    pub experts_used_per_token: Option<u64>,
    pub expert_feed_forward_length: Option<u64>,
    pub mtp_predict_layers: Option<u64>,
    pub file_type: Option<u64>,
    pub quantization_version: Option<u64>,
    pub tensor_count: usize,
    pub known_tensor_bytes: u64,
    pub unknown_tensor_types: Vec<u32>,
}
impl GgufModelDescriptor {
    pub fn is_moe(&self) -> bool {
        self.expert_count.unwrap_or(0) > 0
    }
    pub fn has_mtp_metadata(&self) -> bool {
        self.mtp_predict_layers.unwrap_or(0) > 0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GgufDescriptorError {
    MissingArchitecture,
    InvalidMetadataType(String),
    InvalidMetadataValue(String),
    InvalidExpertConfiguration,
    ArithmeticOverflow,
}
impl std::fmt::Display for GgufDescriptorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingArchitecture => {
                f.write_str("GGUF general.architecture metadata is missing")
            }
            Self::InvalidMetadataType(key) => {
                write!(f, "GGUF metadata has an unexpected type: {key}")
            }
            Self::InvalidMetadataValue(key) => {
                write!(f, "GGUF metadata has an invalid value: {key}")
            }
            Self::InvalidExpertConfiguration => {
                f.write_str("GGUF expert_count/expert_used_count configuration is inconsistent")
            }
            Self::ArithmeticOverflow => f.write_str("GGUF descriptor arithmetic overflow"),
        }
    }
}
impl std::error::Error for GgufDescriptorError {}

#[derive(Clone, Debug, PartialEq)]
pub struct GgufFile {
    pub version: u32,
    pub metadata: HashMap<String, GgufValue>,
    pub tensors: Vec<GgufTensorInfo>,
    pub alignment: u32,
    pub data_offset: u64,
    pub file_size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GgufError {
    Io(String),
    InvalidMagic,
    UnsupportedVersion(u32),
    LimitExceeded(&'static str),
    InvalidUtf8,
    InvalidValueType(u32),
    InvalidBoolean(u8),
    InvalidAlignment(u64),
    InvalidDimensionCount(u32),
    ZeroDimension(String),
    DuplicateMetadataKey(String),
    DuplicateTensorName(String),
    ArithmeticOverflow,
    HeaderOutOfBounds,
    TensorOffsetOutOfBounds {
        name: String,
        offset: u64,
    },
    TensorExtentOutOfBounds {
        name: String,
        offset: u64,
        length: u64,
    },
    OverlappingTensorExtents {
        first: String,
        second: String,
    },
    InvalidTensorAlignment {
        name: String,
        offset: u64,
        alignment: u32,
    },
    InvalidTensorShape {
        name: String,
        first_dimension: u64,
        block_size: u64,
    },
}
impl std::fmt::Display for GgufError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(f, "GGUF I/O error: {message}"),
            Self::InvalidMagic => f.write_str("invalid GGUF magic"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported GGUF version: {version}"),
            Self::LimitExceeded(name) => write!(f, "GGUF safety limit exceeded: {name}"),
            Self::InvalidUtf8 => f.write_str("GGUF string is not valid UTF-8"),
            Self::InvalidValueType(kind) => write!(f, "unknown GGUF metadata value type: {kind}"),
            Self::InvalidBoolean(value) => write!(f, "invalid GGUF boolean value: {value}"),
            Self::InvalidAlignment(value) => write!(f, "invalid GGUF data alignment: {value}"),
            Self::InvalidDimensionCount(count) => write!(f, "invalid GGUF tensor dimension count: {count}"),
            Self::ZeroDimension(name) => write!(f, "tensor {name} has a zero dimension"),
            Self::DuplicateMetadataKey(key) => write!(f, "duplicate GGUF metadata key: {key}"),
            Self::DuplicateTensorName(name) => write!(f, "duplicate GGUF tensor name: {name}"),
            Self::ArithmeticOverflow => f.write_str("GGUF offset arithmetic overflow"),
            Self::HeaderOutOfBounds => f.write_str("GGUF header or tensor directory exceeds file bounds"),
            Self::TensorOffsetOutOfBounds { name, offset } => write!(f, "tensor {name} offset {offset} is outside GGUF data section"),
            Self::TensorExtentOutOfBounds { name, offset, length } => write!(f, "tensor {name} range [{offset}, {}) exceeds GGUF data section", offset.saturating_add(*length)),
            Self::OverlappingTensorExtents { first, second } => write!(f, "tensor payloads overlap: {first} and {second}"),
            Self::InvalidTensorAlignment { name, offset, alignment } => write!(f, "tensor {name} offset {offset} is not aligned to {alignment} bytes"),
            Self::InvalidTensorShape { name, first_dimension, block_size } => write!(f, "tensor {name} first dimension {first_dimension} is not divisible by quantization block size {block_size}"),
        }
    }
}
impl std::error::Error for GgufError {}

impl GgufFile {
    /// Extracts architecture-specific metadata without guessing missing fields from model names.
    pub fn model_descriptor(&self) -> Result<GgufModelDescriptor, GgufDescriptorError> {
        let architecture = metadata_string(&self.metadata, "general.architecture")?
            .filter(|value| !value.trim().is_empty())
            .ok_or(GgufDescriptorError::MissingArchitecture)?;
        let key = |suffix: &str| format!("{architecture}.{suffix}");
        let context_length = metadata_u64(&self.metadata, &key("context_length"))?;
        let block_count = metadata_u64(&self.metadata, &key("block_count"))?;
        let embedding_length = metadata_u64(&self.metadata, &key("embedding_length"))?;
        let attention_head_count = metadata_u64(&self.metadata, &key("attention.head_count"))?;
        let kv_head_count = metadata_u64(&self.metadata, &key("attention.head_count_kv"))?;
        let expert_count = metadata_u64(&self.metadata, &key("expert_count"))?;
        let experts_used_per_token = metadata_u64(&self.metadata, &key("expert_used_count"))?;
        let expert_feed_forward_length =
            metadata_u64(&self.metadata, &key("expert_feed_forward_length"))?;
        let mtp_predict_layers = metadata_u64(&self.metadata, &key("nextn_predict_layers"))?;
        if context_length == Some(0) || block_count == Some(0) || embedding_length == Some(0) {
            return Err(GgufDescriptorError::InvalidMetadataValue(architecture));
        }
        if expert_count == Some(0)
            || matches!((expert_count, experts_used_per_token), (Some(count), Some(used)) if used > count)
            || matches!((expert_count, experts_used_per_token), (None, Some(_)))
        {
            return Err(GgufDescriptorError::InvalidExpertConfiguration);
        }

        let known_tensor_bytes =
            self.tensors
                .iter()
                .try_fold(0u64, |total, tensor| match tensor.byte_len {
                    Some(bytes) => total
                        .checked_add(bytes)
                        .ok_or(GgufDescriptorError::ArithmeticOverflow),
                    None => Ok(total),
                })?;
        let mut unknown_tensor_types: Vec<u32> = self
            .tensors
            .iter()
            .filter(|tensor| tensor.byte_len.is_none())
            .map(|tensor| tensor.ggml_type)
            .collect();
        unknown_tensor_types.sort_unstable();
        unknown_tensor_types.dedup();

        Ok(GgufModelDescriptor {
            architecture,
            model_name: metadata_string(&self.metadata, "general.name")?,
            context_length,
            block_count,
            embedding_length,
            attention_head_count,
            kv_head_count,
            expert_count,
            experts_used_per_token,
            expert_feed_forward_length,
            mtp_predict_layers,
            file_type: metadata_u64(&self.metadata, "general.file_type")?,
            quantization_version: metadata_u64(&self.metadata, "general.quantization_version")?,
            tensor_count: self.tensors.len(),
            known_tensor_bytes,
            unknown_tensor_types,
        })
    }

    /// Parses GGUF metadata and tensor descriptors without reading tensor payloads.
    /// This is a bounded metadata reader, not a weight loader or mmap implementation.
    pub fn parse<R: Read + Seek>(reader: &mut R, limits: GgufLimits) -> Result<Self, GgufError> {
        let file_size = reader.seek(SeekFrom::End(0)).map_err(io_error)?;
        reader.seek(SeekFrom::Start(0)).map_err(io_error)?;

        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic).map_err(io_error)?;
        if &magic != b"GGUF" {
            return Err(GgufError::InvalidMagic);
        }

        let version = read_u32(reader)?;
        if !(2..=3).contains(&version) {
            return Err(GgufError::UnsupportedVersion(version));
        }
        let tensor_count = read_u64(reader)?;
        let metadata_count = read_u64(reader)?;
        if tensor_count > limits.max_tensors {
            return Err(GgufError::LimitExceeded("tensor count"));
        }
        if metadata_count > limits.max_metadata_entries {
            return Err(GgufError::LimitExceeded("metadata entry count"));
        }

        let header_start = reader.stream_position().map_err(io_error)?;
        let metadata_capacity =
            usize::try_from(metadata_count).map_err(|_| GgufError::ArithmeticOverflow)?;
        let mut metadata = HashMap::with_capacity(metadata_capacity);
        for _ in 0..metadata_count {
            let key = read_string(reader, limits.max_string_bytes)?;
            let value_type = read_u32(reader)?;
            let value = read_value(reader, value_type, limits, 0)?;
            if metadata.insert(key.clone(), value).is_some() {
                return Err(GgufError::DuplicateMetadataKey(key));
            }
            check_header_limit(reader, header_start, limits.max_header_bytes)?;
        }

        let tensor_capacity =
            usize::try_from(tensor_count).map_err(|_| GgufError::ArithmeticOverflow)?;
        let mut tensors = Vec::with_capacity(tensor_capacity);
        let mut names = std::collections::HashSet::with_capacity(tensor_capacity);
        for _ in 0..tensor_count {
            let name = read_string(reader, limits.max_string_bytes)?;
            if !names.insert(name.clone()) {
                return Err(GgufError::DuplicateTensorName(name));
            }
            let dimension_count = read_u32(reader)?;
            if dimension_count == 0 || dimension_count > limits.max_dimensions {
                return Err(GgufError::InvalidDimensionCount(dimension_count));
            }
            let dimension_capacity =
                usize::try_from(dimension_count).map_err(|_| GgufError::ArithmeticOverflow)?;
            let mut dimensions = Vec::with_capacity(dimension_capacity);
            for _ in 0..dimension_count {
                let dimension = read_u64(reader)?;
                if dimension == 0 {
                    return Err(GgufError::ZeroDimension(name));
                }
                dimensions.push(dimension);
            }
            let ggml_type = read_u32(reader)?;
            let relative_offset = read_u64(reader)?;
            let byte_len = ggml_tensor_byte_len(ggml_type, &dimensions, &name)?;
            tensors.push(GgufTensorInfo {
                name,
                dimensions,
                ggml_type,
                relative_offset,
                absolute_offset: 0,
                byte_len,
            });
            check_header_limit(reader, header_start, limits.max_header_bytes)?;
        }

        let header_end = reader.stream_position().map_err(io_error)?;
        if header_end > file_size
            || header_end.saturating_sub(header_start) > limits.max_header_bytes
        {
            return Err(GgufError::HeaderOutOfBounds);
        }

        let alignment = match metadata.get("general.alignment") {
            Some(value) => value_as_u64(value).ok_or(GgufError::InvalidAlignment(0))?,
            None => 32,
        };
        if alignment == 0 || alignment > u32::MAX as u64 || !alignment.is_power_of_two() {
            return Err(GgufError::InvalidAlignment(alignment));
        }
        let alignment_u32 = alignment as u32;
        let data_offset = align_up(header_end, alignment)?;
        if data_offset > file_size {
            return Err(GgufError::HeaderOutOfBounds);
        }

        let data_len = file_size - data_offset;
        for tensor in &mut tensors {
            if tensor.relative_offset % u64::from(alignment_u32) != 0 {
                return Err(GgufError::InvalidTensorAlignment {
                    name: tensor.name.clone(),
                    offset: tensor.relative_offset,
                    alignment: alignment_u32,
                });
            }
            if tensor.relative_offset >= data_len {
                return Err(GgufError::TensorOffsetOutOfBounds {
                    name: tensor.name.clone(),
                    offset: tensor.relative_offset,
                });
            }
            if let Some(byte_len) = tensor.byte_len {
                let tensor_end = tensor
                    .relative_offset
                    .checked_add(byte_len)
                    .ok_or(GgufError::ArithmeticOverflow)?;
                if tensor_end > data_len {
                    return Err(GgufError::TensorExtentOutOfBounds {
                        name: tensor.name.clone(),
                        offset: tensor.relative_offset,
                        length: byte_len,
                    });
                }
            }
            tensor.absolute_offset = data_offset
                .checked_add(tensor.relative_offset)
                .ok_or(GgufError::ArithmeticOverflow)?;
            if tensor.absolute_offset > file_size {
                return Err(GgufError::TensorOffsetOutOfBounds {
                    name: tensor.name.clone(),
                    offset: tensor.relative_offset,
                });
            }
        }

        // Known tensor extents must not alias one another. GGUF offsets are
        // relative to the data section, so compare ranges in that coordinate space.
        let mut extents: Vec<(&str, u64, u64)> = tensors
            .iter()
            .filter_map(|tensor| {
                tensor
                    .byte_len
                    .map(|length| (tensor.name.as_str(), tensor.relative_offset, length))
            })
            .collect();
        extents.sort_unstable_by_key(|(_, offset, _)| *offset);
        for pair in extents.windows(2) {
            let (first_name, first_offset, first_len) = pair[0];
            let (second_name, second_offset, _) = pair[1];
            let first_end = first_offset
                .checked_add(first_len)
                .ok_or(GgufError::ArithmeticOverflow)?;
            if first_end > second_offset {
                return Err(GgufError::OverlappingTensorExtents {
                    first: first_name.to_owned(),
                    second: second_name.to_owned(),
                });
            }
        }

        Ok(Self {
            version,
            metadata,
            tensors,
            alignment: alignment_u32,
            data_offset,
            file_size,
        })
    }
}

/// GGML block size and encoded byte size for formats whose layout is known here.
/// The initial table is checked against ggml-org/llama.cpp commit
/// f76d439510885e6a3eff9a8cb58a05a58db589c4. Unknown/newer formats return None.
pub fn ggml_type_layout(ggml_type: u32) -> Option<(u64, u64)> {
    Some(match ggml_type {
        0 => (1, 4),
        1 => (1, 2),
        2 => (32, 18),
        3 => (32, 20),
        6 => (32, 22),
        7 => (32, 24),
        8 => (32, 34),
        9 => (32, 40),
        10 => (256, 84),
        11 => (256, 110),
        12 => (256, 144),
        13 => (256, 176),
        14 => (256, 210),
        15 => (256, 292),
        16 => (256, 66),
        17 => (256, 74),
        18 => (256, 98),
        19 => (256, 50),
        20 => (32, 18),
        21 => (256, 110),
        22 => (256, 82),
        23 => (256, 136),
        24 => (1, 1),
        25 => (1, 2),
        26 => (1, 4),
        27 => (1, 8),
        28 => (1, 8),
        29 => (256, 56),
        30 => (1, 2),
        34 => (256, 54),
        35 => (256, 66),
        43 => (1, 1),
        _ => return None,
    })
}

fn ggml_tensor_byte_len(
    ggml_type: u32,
    dimensions: &[u64],
    name: &str,
) -> Result<Option<u64>, GgufError> {
    let Some((block_size, type_size)) = ggml_type_layout(ggml_type) else {
        return Ok(None);
    };
    let first_dimension = *dimensions
        .first()
        .ok_or(GgufError::InvalidDimensionCount(0))?;
    if first_dimension % block_size != 0 {
        return Err(GgufError::InvalidTensorShape {
            name: name.to_owned(),
            first_dimension,
            block_size,
        });
    }
    let row_bytes = (first_dimension / block_size)
        .checked_mul(type_size)
        .ok_or(GgufError::ArithmeticOverflow)?;
    let rows = dimensions
        .iter()
        .skip(1)
        .try_fold(1u64, |total, dimension| {
            total
                .checked_mul(*dimension)
                .ok_or(GgufError::ArithmeticOverflow)
        })?;
    Ok(Some(
        row_bytes
            .checked_mul(rows)
            .ok_or(GgufError::ArithmeticOverflow)?,
    ))
}

fn metadata_string(
    metadata: &HashMap<String, GgufValue>,
    key: &str,
) -> Result<Option<String>, GgufDescriptorError> {
    match metadata.get(key) {
        None => Ok(None),
        Some(GgufValue::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(GgufDescriptorError::InvalidMetadataType(key.to_owned())),
    }
}

fn metadata_u64(
    metadata: &HashMap<String, GgufValue>,
    key: &str,
) -> Result<Option<u64>, GgufDescriptorError> {
    match metadata.get(key) {
        None => Ok(None),
        Some(value) => value_as_u64(value)
            .map(Some)
            .ok_or_else(|| GgufDescriptorError::InvalidMetadataType(key.to_owned())),
    }
}

fn value_as_u64(value: &GgufValue) -> Option<u64> {
    match value {
        GgufValue::U64(value) => Some(*value),
        GgufValue::I64(value) if *value >= 0 => Some(*value as u64),
        _ => None,
    }
}
fn io_error(error: std::io::Error) -> GgufError {
    GgufError::Io(error.to_string())
}
fn read_u8<R: Read>(reader: &mut R) -> Result<u8, GgufError> {
    let mut b = [0u8; 1];
    reader.read_exact(&mut b).map_err(io_error)?;
    Ok(b[0])
}
fn read_u16<R: Read>(reader: &mut R) -> Result<u16, GgufError> {
    let mut b = [0u8; 2];
    reader.read_exact(&mut b).map_err(io_error)?;
    Ok(u16::from_le_bytes(b))
}
fn read_u32<R: Read>(reader: &mut R) -> Result<u32, GgufError> {
    let mut b = [0u8; 4];
    reader.read_exact(&mut b).map_err(io_error)?;
    Ok(u32::from_le_bytes(b))
}
fn read_u64<R: Read>(reader: &mut R) -> Result<u64, GgufError> {
    let mut b = [0u8; 8];
    reader.read_exact(&mut b).map_err(io_error)?;
    Ok(u64::from_le_bytes(b))
}
fn read_string<R: Read>(reader: &mut R, max_bytes: u64) -> Result<String, GgufError> {
    let len = read_u64(reader)?;
    if len > max_bytes {
        return Err(GgufError::LimitExceeded("string length"));
    }
    let size = usize::try_from(len).map_err(|_| GgufError::ArithmeticOverflow)?;
    let mut bytes = vec![0u8; size];
    reader.read_exact(&mut bytes).map_err(io_error)?;
    String::from_utf8(bytes).map_err(|_| GgufError::InvalidUtf8)
}
fn skip_string<R: Read + Seek>(reader: &mut R, max_bytes: u64) -> Result<(), GgufError> {
    let len = read_u64(reader)?;
    if len > max_bytes {
        return Err(GgufError::LimitExceeded("string length"));
    }
    reader
        .seek(SeekFrom::Current(
            i64::try_from(len).map_err(|_| GgufError::ArithmeticOverflow)?,
        ))
        .map_err(io_error)?;
    Ok(())
}
fn read_value<R: Read + Seek>(
    reader: &mut R,
    kind: u32,
    limits: GgufLimits,
    depth: u32,
) -> Result<GgufValue, GgufError> {
    match kind {
        0 => Ok(GgufValue::U64(read_u8(reader)? as u64)),
        1 => Ok(GgufValue::I64(read_u8(reader)? as i8 as i64)),
        2 => Ok(GgufValue::U64(read_u16(reader)? as u64)),
        3 => Ok(GgufValue::I64(read_u16(reader)? as i16 as i64)),
        4 => Ok(GgufValue::U64(read_u32(reader)? as u64)),
        5 => Ok(GgufValue::I64(read_u32(reader)? as i32 as i64)),
        6 => Ok(GgufValue::F64(f32::from_bits(read_u32(reader)?) as f64)),
        7 => {
            let value = read_u8(reader)?;
            match value {
                0 => Ok(GgufValue::Bool(false)),
                1 => Ok(GgufValue::Bool(true)),
                other => Err(GgufError::InvalidBoolean(other)),
            }
        }
        8 => Ok(GgufValue::String(read_string(
            reader,
            limits.max_string_bytes,
        )?)),
        9 => {
            if depth >= limits.max_nesting_depth {
                return Err(GgufError::LimitExceeded("array nesting depth"));
            }
            let element_type = read_u32(reader)?;
            let count = read_u64(reader)?;
            if count > limits.max_array_items {
                return Err(GgufError::LimitExceeded("array item count"));
            }
            let array_start = reader.stream_position().map_err(io_error)?;
            for _ in 0..count {
                skip_value(reader, element_type, limits, depth + 1)?;
                check_header_limit(reader, array_start, limits.max_header_bytes)?;
            }
            Ok(GgufValue::ArraySummary {
                element_type,
                count,
            })
        }
        10 => Ok(GgufValue::U64(read_u64(reader)?)),
        11 => Ok(GgufValue::I64(read_u64(reader)? as i64)),
        12 => Ok(GgufValue::F64(f64::from_bits(read_u64(reader)?))),
        other => Err(GgufError::InvalidValueType(other)),
    }
}
fn skip_value<R: Read + Seek>(
    reader: &mut R,
    kind: u32,
    limits: GgufLimits,
    depth: u32,
) -> Result<(), GgufError> {
    match kind {
        0 | 1 | 7 => {
            let value = read_u8(reader)?;
            if kind == 7 && value > 1 {
                return Err(GgufError::InvalidBoolean(value));
            }
        }
        2 | 3 => {
            read_u16(reader)?;
        }
        4..=6 => {
            read_u32(reader)?;
        }
        8 => skip_string(reader, limits.max_string_bytes)?,
        9 => {
            if depth >= limits.max_nesting_depth {
                return Err(GgufError::LimitExceeded("array nesting depth"));
            }
            let element_type = read_u32(reader)?;
            let count = read_u64(reader)?;
            if count > limits.max_array_items {
                return Err(GgufError::LimitExceeded("array item count"));
            }
            let array_start = reader.stream_position().map_err(io_error)?;
            for _ in 0..count {
                skip_value(reader, element_type, limits, depth + 1)?;
                check_header_limit(reader, array_start, limits.max_header_bytes)?;
            }
        }
        10..=12 => {
            read_u64(reader)?;
        }
        other => return Err(GgufError::InvalidValueType(other)),
    }
    Ok(())
}
fn check_header_limit<R: Seek>(reader: &mut R, start: u64, limit: u64) -> Result<(), GgufError> {
    let position = reader.stream_position().map_err(io_error)?;
    if position.saturating_sub(start) > limit {
        return Err(GgufError::LimitExceeded("header bytes"));
    }
    Ok(())
}
fn align_up(value: u64, alignment: u64) -> Result<u64, GgufError> {
    let rounded = value
        .checked_add(alignment - 1)
        .ok_or(GgufError::ArithmeticOverflow)?;
    Ok((rounded / alignment) * alignment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn push_u32(data: &mut Vec<u8>, value: u32) {
        data.extend_from_slice(&value.to_le_bytes());
    }
    fn push_u64(data: &mut Vec<u8>, value: u64) {
        data.extend_from_slice(&value.to_le_bytes());
    }
    fn push_string(data: &mut Vec<u8>, value: &str) {
        push_u64(data, value.len() as u64);
        data.extend_from_slice(value.as_bytes());
    }
    fn minimal_file(relative_offset: u64) -> Vec<u8> {
        let mut data = b"GGUF".to_vec();
        push_u32(&mut data, 3);
        push_u64(&mut data, 1);
        push_u64(&mut data, 1);
        push_string(&mut data, "general.alignment");
        push_u32(&mut data, 4);
        push_u32(&mut data, 32);
        push_string(&mut data, "blk.0.attn_q.weight");
        push_u32(&mut data, 2);
        push_u64(&mut data, 2);
        push_u64(&mut data, 2);
        push_u32(&mut data, 0);
        push_u64(&mut data, relative_offset);
        while !data.len().is_multiple_of(32) {
            data.push(0);
        }
        data.extend_from_slice(&[0u8; 16]);
        data
    }

    #[test]
    fn parses_header_and_tensor_offsets_without_reading_payload() {
        let bytes = minimal_file(0);
        let parsed = GgufFile::parse(&mut Cursor::new(bytes), GgufLimits::default()).unwrap();
        assert_eq!(parsed.version, 3);
        assert_eq!(parsed.alignment, 32);
        assert_eq!(parsed.tensors.len(), 1);
        assert_eq!(parsed.tensors[0].dimensions, vec![2, 2]);
        assert_eq!(parsed.tensors[0].absolute_offset, parsed.data_offset);
    }

    #[test]
    fn rejects_tensor_offsets_outside_data_section() {
        let bytes = minimal_file(4096);
        assert!(matches!(
            GgufFile::parse(&mut Cursor::new(bytes), GgufLimits::default()),
            Err(GgufError::TensorOffsetOutOfBounds { .. })
        ));
    }

    #[test]
    fn extracts_moe_model_capabilities_from_architecture_metadata() {
        let mut data = b"GGUF".to_vec();
        push_u32(&mut data, 3);
        push_u64(&mut data, 1);
        push_u64(&mut data, 9);
        push_string(&mut data, "general.alignment");
        push_u32(&mut data, 4);
        push_u32(&mut data, 32);
        push_string(&mut data, "general.architecture");
        push_u32(&mut data, 8);
        push_string(&mut data, "qwen3");
        push_string(&mut data, "general.name");
        push_u32(&mut data, 8);
        push_string(&mut data, "Qwen3-MoE");
        for (key, value) in [
            ("qwen3.context_length", 131072),
            ("qwen3.block_count", 48),
            ("qwen3.embedding_length", 4096),
            ("qwen3.expert_count", 256),
            ("qwen3.expert_used_count", 8),
            ("qwen3.nextn_predict_layers", 1),
        ] {
            push_string(&mut data, key);
            push_u32(&mut data, 4);
            push_u32(&mut data, value);
        }
        push_string(&mut data, "weight");
        push_u32(&mut data, 1);
        push_u64(&mut data, 1);
        push_u32(&mut data, 0);
        push_u64(&mut data, 0);
        while !data.len().is_multiple_of(32) {
            data.push(0);
        }
        data.extend_from_slice(&[0u8; 4]);

        let file = GgufFile::parse(&mut Cursor::new(data), GgufLimits::default()).unwrap();
        let descriptor = file.model_descriptor().unwrap();
        assert_eq!(descriptor.architecture, "qwen3");
        assert_eq!(descriptor.model_name.as_deref(), Some("Qwen3-MoE"));
        assert_eq!(descriptor.context_length, Some(131072));
        assert_eq!(descriptor.expert_count, Some(256));
        assert_eq!(descriptor.experts_used_per_token, Some(8));
        assert!(descriptor.is_moe());
        assert!(descriptor.has_mtp_metadata());
    }

    #[test]
    fn computes_quantized_tensor_byte_extent() {
        let mut data = b"GGUF".to_vec();
        push_u32(&mut data, 3);
        push_u64(&mut data, 1);
        push_u64(&mut data, 0);
        push_string(&mut data, "blk.0.weight");
        push_u32(&mut data, 1);
        push_u64(&mut data, 32);
        push_u32(&mut data, 2);
        push_u64(&mut data, 0);
        while !data.len().is_multiple_of(32) {
            data.push(0);
        }
        data.extend_from_slice(&[0u8; 18]);
        let parsed = GgufFile::parse(&mut Cursor::new(data), GgufLimits::default()).unwrap();
        assert_eq!(parsed.tensors[0].byte_len, Some(18));
    }

    #[test]
    fn rejects_overlapping_known_tensor_payloads() {
        let mut data = b"GGUF".to_vec();
        push_u32(&mut data, 3);
        push_u64(&mut data, 2);
        push_u64(&mut data, 0);
        for name in ["tensor_a", "tensor_b"] {
            push_string(&mut data, name);
            push_u32(&mut data, 1);
            push_u64(&mut data, 32);
            push_u32(&mut data, 2);
            push_u64(&mut data, 0);
        }
        while !data.len().is_multiple_of(32) {
            data.push(0);
        }
        data.extend_from_slice(&[0u8; 18]);
        assert!(matches!(
            GgufFile::parse(&mut Cursor::new(data), GgufLimits::default()),
            Err(GgufError::OverlappingTensorExtents { .. })
        ));
    }

    #[test]
    fn rejects_tensor_payload_shorter_than_quantized_extent() {
        let mut data = b"GGUF".to_vec();
        push_u32(&mut data, 3);
        push_u64(&mut data, 1);
        push_u64(&mut data, 0);
        push_string(&mut data, "blk.0.weight");
        push_u32(&mut data, 1);
        push_u64(&mut data, 32);
        push_u32(&mut data, 2);
        push_u64(&mut data, 0);
        while !data.len().is_multiple_of(32) {
            data.push(0);
        }
        data.extend_from_slice(&[0u8; 17]);
        assert!(matches!(
            GgufFile::parse(&mut Cursor::new(data), GgufLimits::default()),
            Err(GgufError::TensorExtentOutOfBounds { .. })
        ));
    }

    #[test]
    fn unknown_quantization_layout_is_not_guessed() {
        assert_eq!(ggml_type_layout(143), None);
    }

    #[test]
    fn rejects_invalid_magic() {
        assert_eq!(
            GgufFile::parse(&mut Cursor::new(vec![0u8; 32]), GgufLimits::default()).unwrap_err(),
            GgufError::InvalidMagic
        );
    }

    #[test]
    fn rejects_excessive_tensor_count_before_allocating() {
        let mut bytes = b"GGUF".to_vec();
        push_u32(&mut bytes, 3);
        push_u64(&mut bytes, 10);
        push_u64(&mut bytes, 0);
        let limits = GgufLimits {
            max_tensors: 2,
            ..GgufLimits::default()
        };
        assert_eq!(
            GgufFile::parse(&mut Cursor::new(bytes), limits).unwrap_err(),
            GgufError::LimitExceeded("tensor count")
        );
    }
}
