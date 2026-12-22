//! Windows read-only, windowed memory mapping for large model weight files.
//! A file owns a section handle; each region owns one aligned view. Regions retain the
//! section/file lifetime and unmap their view when the final clone is dropped.

#[cfg(windows)]
mod windows {
    use std::{
        collections::HashMap,
        ffi::c_void,
        fs::{File, OpenOptions},
        io,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::{Path, PathBuf},
        ptr::{self, NonNull},
        slice,
        sync::{Arc, Mutex},
    };

    const PAGE_READONLY: u32 = 0x02;
    const FILE_MAP_READ: u32 = 0x0004;
    const FILE_SHARE_READ: u32 = 0x00000001;

    #[repr(C)]
    struct SystemInfo {
        processor_architecture: u16,
        reserved: u16,
        page_size: u32,
        minimum_application_address: *mut c_void,
        maximum_application_address: *mut c_void,
        active_processor_mask: usize,
        number_of_processors: u32,
        processor_type: u32,
        allocation_granularity: u32,
        processor_level: u16,
        processor_revision: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            file: *mut c_void,
            attributes: *mut c_void,
            protect: u32,
            maximum_size_high: u32,
            maximum_size_low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            mapping: *mut c_void,
            access: u32,
            file_offset_high: u32,
            file_offset_low: u32,
            bytes_to_map: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(address: *const c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn GetLastError() -> u32;
        fn GetSystemInfo(info: *mut SystemInfo);
    }

    #[derive(Debug)]
    pub enum MappingError {
        Io(io::Error),
        EmptyFile,
        EmptyRegion,
        RegionTooLarge,
        ApiFailure {
            operation: &'static str,
            code: u32,
        },
        UnknownMapping(PathBuf),
        RegionOutOfBounds {
            offset: u64,
            length: u64,
            file_size: u64,
        },
        ArithmeticOverflow,
        InvalidSystemInfo,
    }

    impl std::fmt::Display for MappingError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Io(error) => write!(f, "weight file I/O error: {error}"),
                Self::EmptyFile => f.write_str("cannot map an empty model file"),
                Self::EmptyRegion => f.write_str("cannot create a zero-length mapped region"),
                Self::RegionTooLarge => {
                    f.write_str("requested mapped window exceeds the process slice limit")
                }
                Self::ApiFailure { operation, code } => {
                    write!(f, "Windows {operation} failed with error {code}")
                }
                Self::UnknownMapping(path) => {
                    write!(f, "model file is not mapped: {}", path.display())
                }
                Self::RegionOutOfBounds {
                    offset,
                    length,
                    file_size,
                } => write!(
                    f,
                    "mapped region [{offset}, {}) exceeds file size {file_size}",
                    offset.saturating_add(*length)
                ),
                Self::ArithmeticOverflow => f.write_str("mapped region arithmetic overflow"),
                Self::InvalidSystemInfo => {
                    f.write_str("Windows returned an invalid allocation granularity")
                }
            }
        }
    }

    impl std::error::Error for MappingError {}

    impl From<io::Error> for MappingError {
        fn from(value: io::Error) -> Self {
            Self::Io(value)
        }
    }

    pub struct MappedFile {
        path: PathBuf,
        _file: File,
        mapping: NonNull<c_void>,
        len: u64,
    }

    // The section is read-only and the backing file denies write/delete opens.
    unsafe impl Send for MappedFile {}
    unsafe impl Sync for MappedFile {}

    impl std::fmt::Debug for MappedFile {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("MappedFile")
                .field("path", &self.path)
                .field("len", &self.len)
                .finish()
        }
    }

    impl MappedFile {
        pub fn open(path: impl AsRef<Path>) -> Result<Self, MappingError> {
            let path = path.as_ref().canonicalize()?;
            // Permit concurrent read-only consumers while denying write/delete opens.
            let file = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(&path)?;
            let len = file.metadata()?.len();
            if len == 0 {
                return Err(MappingError::EmptyFile);
            }

            // SAFETY: file is a valid open read-only handle; PAGE_READONLY creates a read-only section.
            let raw_mapping = unsafe {
                CreateFileMappingW(
                    file.as_raw_handle() as *mut c_void,
                    ptr::null_mut(),
                    PAGE_READONLY,
                    0,
                    0,
                    ptr::null(),
                )
            };
            let mapping = NonNull::new(raw_mapping).ok_or(MappingError::ApiFailure {
                operation: "CreateFileMappingW",
                code: unsafe { GetLastError() },
            })?;

            Ok(Self {
                path,
                _file: file,
                mapping,
                len,
            })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn len(&self) -> u64 {
            self.len
        }

        pub fn is_empty(&self) -> bool {
            self.len == 0
        }

        fn map_region(
            self: &Arc<Self>,
            offset: u64,
            length: u64,
        ) -> Result<MappedRegion, MappingError> {
            if length == 0 {
                return Err(MappingError::EmptyRegion);
            }
            let end = offset
                .checked_add(length)
                .ok_or(MappingError::ArithmeticOverflow)?;
            if end > self.len {
                return Err(MappingError::RegionOutOfBounds {
                    offset,
                    length,
                    file_size: self.len,
                });
            }

            let mut system_info = std::mem::MaybeUninit::<SystemInfo>::uninit();
            // SAFETY: GetSystemInfo writes one SYSTEM_INFO structure to the provided pointer.
            unsafe { GetSystemInfo(system_info.as_mut_ptr()) };
            // SAFETY: GetSystemInfo initialized the structure.
            let allocation_granularity =
                unsafe { system_info.assume_init().allocation_granularity as u64 };
            if allocation_granularity == 0 || !allocation_granularity.is_power_of_two() {
                return Err(MappingError::InvalidSystemInfo);
            }

            let aligned_offset = offset - (offset % allocation_granularity);
            let delta = usize::try_from(offset - aligned_offset)
                .map_err(|_| MappingError::RegionTooLarge)?;
            let requested_len =
                usize::try_from(length).map_err(|_| MappingError::RegionTooLarge)?;
            let view_len = delta
                .checked_add(requested_len)
                .filter(|size| *size <= isize::MAX as usize)
                .ok_or(MappingError::RegionTooLarge)?;

            let high = (aligned_offset >> 32) as u32;
            let low = (aligned_offset & 0xffff_ffff) as u32;
            // SAFETY: offset is aligned to the OS allocation granularity, the range was
            // checked against the immutable file length, and the section is read-only.
            let raw_view =
                unsafe { MapViewOfFile(self.mapping.as_ptr(), FILE_MAP_READ, high, low, view_len) };
            let view = NonNull::new(raw_view.cast::<u8>()).ok_or(MappingError::ApiFailure {
                operation: "MapViewOfFile",
                code: unsafe { GetLastError() },
            })?;

            let mapped_view = Arc::new(MappedView {
                _file: Arc::clone(self),
                view,
                mapped_len: view_len,
            });
            Ok(MappedRegion {
                view: mapped_view,
                delta,
                len: requested_len,
            })
        }
    }

    impl Drop for MappedFile {
        fn drop(&mut self) {
            // SAFETY: this section handle was created by this object and is released once.
            unsafe {
                CloseHandle(self.mapping.as_ptr());
            }
        }
    }

    struct MappedView {
        // Keep the section and file alive until the view has been unmapped.
        _file: Arc<MappedFile>,
        view: NonNull<u8>,
        mapped_len: usize,
    }

    unsafe impl Send for MappedView {}
    unsafe impl Sync for MappedView {}

    impl Drop for MappedView {
        fn drop(&mut self) {
            // SAFETY: view is the base address returned by MapViewOfFile and is released once.
            unsafe {
                UnmapViewOfFile(self.view.as_ptr().cast::<c_void>());
            }
        }
    }

    #[derive(Clone)]
    pub struct MappedRegion {
        view: Arc<MappedView>,
        delta: usize,
        len: usize,
    }

    impl std::fmt::Debug for MappedRegion {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("MappedRegion")
                .field("offset_within_view", &self.delta)
                .field("len", &self.len)
                .finish()
        }
    }

    impl MappedRegion {
        pub fn as_slice(&self) -> &[u8] {
            // SAFETY: delta + len was checked before mapping and lies within the owned view.
            unsafe { slice::from_raw_parts(self.view.view.as_ptr().add(self.delta), self.len) }
        }

        pub fn len(&self) -> usize {
            self.len
        }

        pub fn is_empty(&self) -> bool {
            self.len == 0
        }

        pub fn file(&self) -> &MappedFile {
            &self.view._file
        }

        pub fn mapped_view_len(&self) -> usize {
            self.view.mapped_len
        }
    }

    #[derive(Default)]
    pub struct WeightManager {
        files: Mutex<HashMap<PathBuf, Arc<MappedFile>>>,
    }

    impl std::fmt::Debug for WeightManager {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WeightManager")
                .field("snapshot", &self.snapshot())
                .finish()
        }
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct WeightManagerSnapshot {
        pub mapped_files: usize,
        /// Total backing-file bytes registered with the manager, not resident RAM.
        pub mapped_bytes: u64,
    }

    impl WeightManager {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn map_file(&self, path: impl AsRef<Path>) -> Result<Arc<MappedFile>, MappingError> {
            let canonical = path.as_ref().canonicalize()?;
            let mut files = self.files.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = files.get(&canonical).cloned() {
                return Ok(existing);
            }
            let mapped = Arc::new(MappedFile::open(&canonical)?);
            files.insert(canonical, mapped.clone());
            Ok(mapped)
        }

        /// Maps only the requested byte range. Windows aligns the underlying view to
        /// its allocation granularity; the returned slice starts at the exact requested byte.
        pub fn region(
            &self,
            path: impl AsRef<Path>,
            offset: u64,
            length: u64,
        ) -> Result<MappedRegion, MappingError> {
            let canonical = path.as_ref().canonicalize()?;
            let file = self
                .files
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&canonical)
                .cloned()
                .ok_or_else(|| MappingError::UnknownMapping(canonical.clone()))?;
            file.map_region(offset, length)
        }

        /// Removes the manager's reference. Existing regions keep their file, section,
        /// and individual mapped view alive until their final clone is dropped.
        pub fn unmap_file(&self, path: impl AsRef<Path>) -> Result<bool, MappingError> {
            let canonical = path.as_ref().canonicalize()?;
            Ok(self
                .files
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&canonical)
                .is_some())
        }

        pub fn snapshot(&self) -> WeightManagerSnapshot {
            let files = self.files.lock().unwrap_or_else(|p| p.into_inner());
            WeightManagerSnapshot {
                mapped_files: files.len(),
                mapped_bytes: files
                    .values()
                    .fold(0u64, |total, file| total.saturating_add(file.len())),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{
            fs,
            sync::atomic::{AtomicU64, Ordering},
        };

        static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

        fn temp_file() -> PathBuf {
            let path = std::env::temp_dir().join(format!(
                "crazy-ai-map-{}-{}.bin",
                std::process::id(),
                NEXT_FILE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::write(&path, b"0123456789abcdef").unwrap();
            path
        }

        #[test]
        fn mapped_region_is_windowed_zero_copy_and_keeps_mapping_alive() {
            let path = temp_file();
            let manager = WeightManager::new();
            let mapped = manager.map_file(&path).unwrap();
            let region = manager.region(&path, 4, 4).unwrap();
            assert_eq!(region.as_slice(), b"4567");
            assert_eq!(region.len(), 4);
            assert!(region.mapped_view_len() >= region.len());
            manager.unmap_file(&path).unwrap();
            assert_eq!(region.as_slice(), b"4567");
            assert_eq!(manager.snapshot().mapped_files, 0);
            drop(region);
            drop(mapped);
            fs::remove_file(path).unwrap();
        }

        #[test]
        fn unaligned_offsets_return_the_exact_requested_bytes() {
            let path = temp_file();
            let manager = WeightManager::new();
            manager.map_file(&path).unwrap();
            let region = manager.region(&path, 3, 7).unwrap();
            assert_eq!(region.as_slice(), b"3456789");
            manager.unmap_file(&path).unwrap();
            drop(region);
            fs::remove_file(path).unwrap();
        }

        #[test]
        fn mapping_allows_other_readers_but_denies_writers() {
            let path = temp_file();
            let manager = WeightManager::new();
            manager.map_file(&path).unwrap();

            let reader = OpenOptions::new().read(true).open(&path);
            assert!(
                reader.is_ok(),
                "concurrent read-only access should be allowed"
            );

            let writer = OpenOptions::new().write(true).open(&path);
            assert!(writer.is_err(), "write access must be denied while mapped");

            drop(reader);
            manager.unmap_file(&path).unwrap();
            fs::remove_file(path).unwrap();
        }

        #[test]
        fn region_bounds_are_checked() {
            let path = temp_file();
            let manager = WeightManager::new();
            manager.map_file(&path).unwrap();
            assert!(matches!(
                manager.region(&path, 12, 8),
                Err(MappingError::RegionOutOfBounds { .. })
            ));
            manager.unmap_file(&path).unwrap();
            fs::remove_file(path).unwrap();
        }

        #[test]
        fn zero_length_regions_are_rejected() {
            let path = temp_file();
            let manager = WeightManager::new();
            manager.map_file(&path).unwrap();
            assert!(matches!(
                manager.region(&path, 0, 0),
                Err(MappingError::EmptyRegion)
            ));
            manager.unmap_file(&path).unwrap();
            fs::remove_file(path).unwrap();
        }
    }
}

#[cfg(windows)]
pub use windows::{MappedFile, MappedRegion, MappingError, WeightManager, WeightManagerSnapshot};
