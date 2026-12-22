//! Bounded, request-scoped temporary evidence storage.
//!
//! The in-memory tier uses ordinary process allocations. Windows owns virtual-memory
//! paging and Pagefile policy; this module never tries to manage Pagefile.sys directly.
//! When the configured RAM budget is unavailable, payloads may be streamed to an
//! explicitly configured spill directory instead of being retained in the heap.

use std::borrow::Cow;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_SPILL_FILE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkingSetTier {
    ActiveRequests,
    BufferCount,
    BufferSize,
    RequestMemory,
    GlobalMemory,
    RequestSpill,
    GlobalSpill,
}

#[derive(Debug)]
pub enum WorkingSetError {
    CapacityExceeded {
        tier: WorkingSetTier,
        requested_bytes: u64,
        available_bytes: u64,
    },
    SpillDisabled,
    BufferNotFound(u64),
    ArithmeticOverflow,
    CorruptSpill {
        expected_bytes: u64,
        actual_bytes: u64,
    },
    Io(io::Error),
}

impl std::fmt::Display for WorkingSetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CapacityExceeded { tier, requested_bytes, available_bytes } => write!(
                f,
                "{tier:?} capacity exceeded: requested {requested_bytes} bytes, {available_bytes} available"
            ),
            Self::SpillDisabled => f.write_str("spill storage is not configured"),
            Self::BufferNotFound(id) => write!(f, "working-set buffer {id} was not found"),
            Self::ArithmeticOverflow => f.write_str("working-set accounting overflow"),
            Self::CorruptSpill { expected_bytes, actual_bytes } => write!(
                f,
                "spill length mismatch: expected {expected_bytes} bytes, read {actual_bytes}"
            ),
            Self::Io(error) => write!(f, "working-set I/O error: {error}"),
        }
    }
}

impl std::error::Error for WorkingSetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for WorkingSetError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[derive(Clone, Debug)]
pub struct WorkingSetConfig {
    pub max_active_requests: usize,
    pub max_buffers_per_request: usize,
    pub max_buffer_bytes: u64,
    pub max_request_memory_bytes: u64,
    pub max_total_memory_bytes: u64,
    pub max_request_spill_bytes: u64,
    pub max_total_spill_bytes: u64,
    /// Spill is disabled when this is None. Use a dedicated, user-private CRAI temp
    /// directory; this module does not change or verify Windows ACLs.
    pub spill_directory: Option<PathBuf>,
}

impl Default for WorkingSetConfig {
    fn default() -> Self {
        Self {
            max_active_requests: 32,
            max_buffers_per_request: 256,
            max_buffer_bytes: 64 * 1024 * 1024,
            max_request_memory_bytes: 128 * 1024 * 1024,
            max_total_memory_bytes: 512 * 1024 * 1024,
            max_request_spill_bytes: 512 * 1024 * 1024,
            max_total_spill_bytes: 2 * 1024 * 1024 * 1024,
            spill_directory: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WorkingSetSnapshot {
    pub active_requests: usize,
    pub memory_reserved_bytes: u64,
    pub spill_reserved_bytes: u64,
    /// Bytes whose files could not be removed during request teardown. They remain
    /// charged to the spill quota so a cleanup failure cannot silently overcommit it.
    pub orphaned_spill_bytes: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BufferStorage {
    Memory,
    Spill,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BufferDescriptor {
    pub id: u64,
    pub len_bytes: u64,
    pub storage: BufferStorage,
}

#[derive(Debug)]
struct ManagerState {
    active_requests: usize,
    memory_reserved_bytes: u64,
    spill_reserved_bytes: u64,
    orphaned_spill_bytes: u64,
    next_request_id: u64,
}

#[derive(Debug)]
struct Inner {
    config: WorkingSetConfig,
    state: Mutex<ManagerState>,
}

#[derive(Clone, Debug)]
pub struct WorkingSetManager {
    inner: Arc<Inner>,
}

impl WorkingSetManager {
    pub fn new(config: WorkingSetConfig) -> Result<Self, WorkingSetError> {
        if config.max_active_requests == 0
            || config.max_buffers_per_request == 0
            || config.max_buffer_bytes == 0
            || config.max_total_memory_bytes == 0
            || config.max_total_spill_bytes == 0 && config.spill_directory.is_some()
        {
            return Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::BufferSize,
                requested_bytes: 1,
                available_bytes: 0,
            });
        }
        if config.max_request_memory_bytes > config.max_total_memory_bytes
            || config.max_request_spill_bytes > config.max_total_spill_bytes
        {
            return Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::GlobalMemory,
                requested_bytes: config.max_request_memory_bytes,
                available_bytes: config.max_total_memory_bytes,
            });
        }

        Ok(Self {
            inner: Arc::new(Inner {
                config,
                state: Mutex::new(ManagerState {
                    active_requests: 0,
                    memory_reserved_bytes: 0,
                    spill_reserved_bytes: 0,
                    orphaned_spill_bytes: 0,
                    next_request_id: 1,
                }),
            }),
        })
    }

    pub fn begin_request(&self) -> Result<RequestWorkingSet, WorkingSetError> {
        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.active_requests >= self.inner.config.max_active_requests {
            return Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::ActiveRequests,
                requested_bytes: 1,
                available_bytes: 0,
            });
        }
        let request_id = state.next_request_id;
        state.next_request_id = state
            .next_request_id
            .checked_add(1)
            .ok_or(WorkingSetError::ArithmeticOverflow)?;
        state.active_requests += 1;
        drop(state);

        Ok(RequestWorkingSet {
            inner: Arc::clone(&self.inner),
            request_id,
            next_buffer_id: 1,
            memory_used_bytes: 0,
            spill_used_bytes: 0,
            buffers: Vec::new(),
            closed: false,
        })
    }

    pub fn snapshot(&self) -> WorkingSetSnapshot {
        let state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        WorkingSetSnapshot {
            active_requests: state.active_requests,
            memory_reserved_bytes: state.memory_reserved_bytes,
            spill_reserved_bytes: state.spill_reserved_bytes,
            orphaned_spill_bytes: state.orphaned_spill_bytes,
        }
    }
}

#[derive(Debug)]
enum BufferData {
    Memory(Vec<u8>),
    Spill(PathBuf),
}

#[derive(Debug)]
struct StoredBuffer {
    descriptor: BufferDescriptor,
    data: BufferData,
}

#[derive(Debug)]
pub struct RequestWorkingSet {
    inner: Arc<Inner>,
    request_id: u64,
    next_buffer_id: u64,
    memory_used_bytes: u64,
    spill_used_bytes: u64,
    buffers: Vec<StoredBuffer>,
    closed: bool,
}

impl RequestWorkingSet {
    pub fn request_id(&self) -> u64 {
        self.request_id
    }

    pub fn buffers(&self) -> impl Iterator<Item = &BufferDescriptor> {
        self.buffers.iter().map(|buffer| &buffer.descriptor)
    }

    /// Stores a borrowed payload, copying it only after a RAM reservation succeeds.
    /// If RAM quotas are exhausted, the bytes are streamed to the configured spill tier.
    pub fn store_bytes(&mut self, bytes: &[u8]) -> Result<BufferDescriptor, WorkingSetError> {
        self.store_payload(Cow::Borrowed(bytes))
    }

    /// Stores an owned payload without copying it when it fits in RAM.
    /// If it must spill, the owned allocation is released after the file write.
    pub fn store_vec(&mut self, bytes: Vec<u8>) -> Result<BufferDescriptor, WorkingSetError> {
        self.store_payload(Cow::Owned(bytes))
    }

    fn store_payload(&mut self, bytes: Cow<'_, [u8]>) -> Result<BufferDescriptor, WorkingSetError> {
        let len = u64::try_from(bytes.len()).map_err(|_| WorkingSetError::ArithmeticOverflow)?;
        if len > self.inner.config.max_buffer_bytes {
            return Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::BufferSize,
                requested_bytes: len,
                available_bytes: self.inner.config.max_buffer_bytes,
            });
        }
        if self.buffers.len() >= self.inner.config.max_buffers_per_request {
            return Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::BufferCount,
                requested_bytes: 1,
                available_bytes: 0,
            });
        }
        let id = self.next_buffer_id;
        self.next_buffer_id = self
            .next_buffer_id
            .checked_add(1)
            .ok_or(WorkingSetError::ArithmeticOverflow)?;

        match self.try_reserve_memory(len) {
            Ok(()) => {
                let descriptor = BufferDescriptor {
                    id,
                    len_bytes: len,
                    storage: BufferStorage::Memory,
                };
                self.buffers.push(StoredBuffer {
                    descriptor,
                    data: BufferData::Memory(bytes.into_owned()),
                });
                return Ok(descriptor);
            }
            Err(WorkingSetError::CapacityExceeded { .. }) => {}
            Err(error) => return Err(error),
        }

        self.store_spill(id, bytes.as_ref(), len)
    }

    /// Streams a stored payload to the caller without materializing a second full copy.
    pub fn copy_to<W: Write>(&self, id: u64, output: &mut W) -> Result<u64, WorkingSetError> {
        let buffer = self
            .buffers
            .iter()
            .find(|buffer| buffer.descriptor.id == id)
            .ok_or(WorkingSetError::BufferNotFound(id))?;

        match &buffer.data {
            BufferData::Memory(bytes) => {
                output.write_all(bytes)?;
                Ok(bytes.len() as u64)
            }
            BufferData::Spill(path) => {
                let mut input = File::open(path)?;
                let copied = io::copy(&mut input, output)?;
                if copied != buffer.descriptor.len_bytes {
                    return Err(WorkingSetError::CorruptSpill {
                        expected_bytes: buffer.descriptor.len_bytes,
                        actual_bytes: copied,
                    });
                }
                Ok(copied)
            }
        }
    }

    pub fn finish(mut self) {
        self.cleanup();
    }

    fn try_reserve_memory(&mut self, bytes: u64) -> Result<(), WorkingSetError> {
        let request_available = self
            .inner
            .config
            .max_request_memory_bytes
            .saturating_sub(self.memory_used_bytes);
        if bytes > request_available {
            return Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::RequestMemory,
                requested_bytes: bytes,
                available_bytes: request_available,
            });
        }

        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        let available = self
            .inner
            .config
            .max_total_memory_bytes
            .saturating_sub(state.memory_reserved_bytes);
        if bytes > available {
            return Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::GlobalMemory,
                requested_bytes: bytes,
                available_bytes: available,
            });
        }
        let next_global = state
            .memory_reserved_bytes
            .checked_add(bytes)
            .ok_or(WorkingSetError::ArithmeticOverflow)?;
        let next_request = self
            .memory_used_bytes
            .checked_add(bytes)
            .ok_or(WorkingSetError::ArithmeticOverflow)?;
        state.memory_reserved_bytes = next_global;
        self.memory_used_bytes = next_request;
        Ok(())
    }

    fn store_spill(
        &mut self,
        id: u64,
        bytes: &[u8],
        len: u64,
    ) -> Result<BufferDescriptor, WorkingSetError> {
        let root = self
            .inner
            .config
            .spill_directory
            .as_ref()
            .ok_or(WorkingSetError::SpillDisabled)?
            .clone();

        let request_available = self
            .inner
            .config
            .max_request_spill_bytes
            .saturating_sub(self.spill_used_bytes);
        if len > request_available {
            return Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::RequestSpill,
                requested_bytes: len,
                available_bytes: request_available,
            });
        }

        {
            let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            let available = self
                .inner
                .config
                .max_total_spill_bytes
                .saturating_sub(state.spill_reserved_bytes);
            if len > available {
                return Err(WorkingSetError::CapacityExceeded {
                    tier: WorkingSetTier::GlobalSpill,
                    requested_bytes: len,
                    available_bytes: available,
                });
            }
            state.spill_reserved_bytes = state
                .spill_reserved_bytes
                .checked_add(len)
                .ok_or(WorkingSetError::ArithmeticOverflow)?;
        }
        let spill_id = NEXT_SPILL_FILE_ID
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| {
                let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
                state.spill_reserved_bytes = state.spill_reserved_bytes.saturating_sub(len);
                WorkingSetError::ArithmeticOverflow
            })?;

        let path = root.join(format!(
            "request-{}-buffer-{}-spill-{}.tmp",
            self.request_id, id, spill_id
        ));
        let mut created_by_request = false;
        let write_result = (|| -> io::Result<()> {
            fs::create_dir_all(&root)?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            created_by_request = true;
            file.write_all(bytes)?;
            file.flush()?;
            Ok(())
        })();

        if let Err(error) = write_result {
            // Never remove a path when create_new failed: it may belong to another
            // request or be a stale file left by an earlier process.
            let cleanup_succeeded = if created_by_request {
                match fs::remove_file(&path) {
                    Ok(()) => true,
                    Err(remove_error) if remove_error.kind() == io::ErrorKind::NotFound => true,
                    Err(_) => false,
                }
            } else {
                true
            };
            let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
            if cleanup_succeeded {
                state.spill_reserved_bytes = state.spill_reserved_bytes.saturating_sub(len);
            } else {
                state.orphaned_spill_bytes = state.orphaned_spill_bytes.saturating_add(len);
            }
            return Err(WorkingSetError::Io(error));
        }

        self.spill_used_bytes = self
            .spill_used_bytes
            .checked_add(len)
            .ok_or(WorkingSetError::ArithmeticOverflow)?;
        let descriptor = BufferDescriptor {
            id,
            len_bytes: len,
            storage: BufferStorage::Spill,
        };
        self.buffers.push(StoredBuffer {
            descriptor,
            data: BufferData::Spill(path),
        });
        Ok(descriptor)
    }

    fn cleanup(&mut self) {
        if self.closed {
            return;
        }

        let mut removed_spill_bytes = 0u64;
        let mut orphaned_spill_bytes = 0u64;
        for buffer in &self.buffers {
            if let BufferData::Spill(path) = &buffer.data {
                match fs::remove_file(path) {
                    Ok(()) => {
                        removed_spill_bytes =
                            removed_spill_bytes.saturating_add(buffer.descriptor.len_bytes)
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        removed_spill_bytes =
                            removed_spill_bytes.saturating_add(buffer.descriptor.len_bytes)
                    }
                    Err(_) => {
                        orphaned_spill_bytes =
                            orphaned_spill_bytes.saturating_add(buffer.descriptor.len_bytes)
                    }
                }
            }
        }

        // Drop owned RAM before making its quota available to another request.
        self.buffers.clear();
        let mut state = self.inner.state.lock().unwrap_or_else(|p| p.into_inner());
        state.memory_reserved_bytes = state
            .memory_reserved_bytes
            .saturating_sub(self.memory_used_bytes);
        state.spill_reserved_bytes = state
            .spill_reserved_bytes
            .saturating_sub(removed_spill_bytes);
        state.orphaned_spill_bytes = state
            .orphaned_spill_bytes
            .saturating_add(orphaned_spill_bytes);
        state.active_requests = state.active_requests.saturating_sub(1);
        self.closed = true;
    }
}

impl Drop for RequestWorkingSet {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_config(spill_directory: Option<PathBuf>) -> WorkingSetConfig {
        WorkingSetConfig {
            max_active_requests: 2,
            max_buffers_per_request: 4,
            max_buffer_bytes: 64,
            max_request_memory_bytes: 8,
            max_total_memory_bytes: 12,
            max_request_spill_bytes: 64,
            max_total_spill_bytes: 128,
            spill_directory,
        }
    }

    fn unique_temp_dir() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "crai-working-set-test-{}-{nonce}",
            std::process::id()
        ))
    }

    #[test]
    fn request_memory_is_bounded_and_released_on_drop() {
        let manager = WorkingSetManager::new(test_config(None)).unwrap();
        {
            let mut request = manager.begin_request().unwrap();
            let descriptor = request.store_bytes(b"12345678").unwrap();
            assert_eq!(descriptor.storage, BufferStorage::Memory);
            assert!(request.store_bytes(b"x").is_err());
            assert_eq!(manager.snapshot().memory_reserved_bytes, 8);
        }
        assert_eq!(manager.snapshot().memory_reserved_bytes, 0);
        assert_eq!(manager.snapshot().active_requests, 0);
    }

    #[test]
    fn spills_when_ram_quota_is_exhausted_and_cleans_up() {
        let root = unique_temp_dir();
        let manager = WorkingSetManager::new(test_config(Some(root.clone()))).unwrap();
        {
            let mut request = manager.begin_request().unwrap();
            let memory = request.store_bytes(b"12345678").unwrap();
            let spill = request.store_bytes(b"spill-data").unwrap();
            assert_eq!(memory.storage, BufferStorage::Memory);
            assert_eq!(spill.storage, BufferStorage::Spill);
            let mut output = Cursor::new(Vec::new());
            assert_eq!(request.copy_to(spill.id, &mut output).unwrap(), 10);
            assert_eq!(output.into_inner(), b"spill-data");
            assert_eq!(manager.snapshot().spill_reserved_bytes, 10);
        }
        assert_eq!(manager.snapshot().spill_reserved_bytes, 0);
        assert_eq!(manager.snapshot().active_requests, 0);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn separate_managers_do_not_collide_in_a_shared_spill_directory() {
        let root = unique_temp_dir();
        let first_manager = WorkingSetManager::new(test_config(Some(root.clone()))).unwrap();
        let second_manager = WorkingSetManager::new(test_config(Some(root.clone()))).unwrap();
        let mut first = first_manager.begin_request().unwrap();
        let mut second = second_manager.begin_request().unwrap();
        let first_buffer = first.store_bytes(b"first spill").unwrap();
        let second_buffer = second.store_bytes(b"other spill").unwrap();
        assert_eq!(first_buffer.storage, BufferStorage::Spill);
        assert_eq!(second_buffer.storage, BufferStorage::Spill);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        drop(first);
        drop(second);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn owned_payload_is_accepted_without_changing_its_contents() {
        let mut config = test_config(None);
        config.max_request_memory_bytes = 16;
        config.max_total_memory_bytes = 16;
        let manager = WorkingSetManager::new(config).unwrap();
        let mut request = manager.begin_request().unwrap();
        let descriptor = request.store_vec(b"owned-buffer".to_vec()).unwrap();
        assert_eq!(descriptor.storage, BufferStorage::Memory);
        let mut output = Cursor::new(Vec::new());
        assert_eq!(request.copy_to(descriptor.id, &mut output).unwrap(), 12);
        assert_eq!(output.into_inner(), b"owned-buffer");
    }

    #[test]
    fn active_request_limit_is_enforced() {
        let manager = WorkingSetManager::new(test_config(None)).unwrap();
        let _first = manager.begin_request().unwrap();
        let _second = manager.begin_request().unwrap();
        assert!(matches!(
            manager.begin_request(),
            Err(WorkingSetError::CapacityExceeded {
                tier: WorkingSetTier::ActiveRequests,
                ..
            })
        ));
    }

    #[test]
    fn global_memory_quota_is_shared_across_requests() {
        let manager = WorkingSetManager::new(test_config(None)).unwrap();
        let mut first = manager.begin_request().unwrap();
        let mut second = manager.begin_request().unwrap();
        first.store_bytes(b"12345678").unwrap();
        second.store_bytes(b"1234").unwrap();
        assert_eq!(manager.snapshot().memory_reserved_bytes, 12);
        assert!(second.store_bytes(b"x").is_err());
    }
}
