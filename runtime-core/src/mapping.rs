//! Windows read-only memory mapping for large model weight files.
//! The mapping owns its file and section handles. Regions keep the mapping alive.

#[cfg(windows)]
mod windows {
    use std::{
        ffi::c_void,
        fs::{File, OpenOptions},
        io,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        path::{Path, PathBuf},
        ptr::{self, NonNull},
        slice,
        sync::{Arc, Mutex},
        collections::HashMap,
    };

    const PAGE_READONLY: u32 = 0x02;
    const FILE_MAP_READ: u32 = 0x0004;
    const FILE_SHARE_READ: u32 = 0x00000001;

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
    }

    #[derive(Debug)]
    pub enum MappingError {
        Io(io::Error),
        EmptyFile,
        FileTooLarge,
        ApiFailure { operation: &'static str, code: u32 },
        UnknownMapping(PathBuf),
        RegionOutOfBounds { offset: u64, length: u64, file_size: u64 },
        ArithmeticOverflow,
    }
    impl std::fmt::Display for MappingError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Io(error) => write!(f, "weight file I/O error: {error}"),
                Self::EmptyFile => f.write_str("cannot map an empty model file"),
                Self::FileTooLarge => f.write_str("model file exceeds the process addressable slice size"),
                Self::ApiFailure { operation, code } => write!(f, "Windows {operation} failed with error {code}"),
                Self::UnknownMapping(path) => write!(f, "model file is not mapped: {}", path.display()),
                Self::RegionOutOfBounds { offset, length, file_size } => write!(f, "mapped region [{offset}, {}) exceeds file size {file_size}", offset.saturating_add(*length)),
                Self::ArithmeticOverflow => f.write_str("mapped region arithmetic overflow"),
            }
        }
    }
    impl std::error::Error for MappingError {}
    impl From<io::Error> for MappingError {
        fn from(value: io::Error) -> Self { Self::Io(value) }
    }

    pub struct MappedFile {
        path: PathBuf,
        _file: File,
        mapping: NonNull<c_void>,
        view: NonNull<u8>,
        len: usize,
    }

    // The view is read-only; sharing permits other readers but denies write/delete opens.
    // The mapping can therefore be shared for immutable reads across worker threads.
    unsafe impl Send for MappedFile {}
    unsafe impl Sync for MappedFile {}

    impl std::fmt::Debug for MappedFile {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("MappedFile").field("path", &self.path).field("len", &self.len).finish()
        }
    }

    impl MappedFile {
        pub fn open(path: impl AsRef<Path>) -> Result<Self, MappingError> {
            let path = path.as_ref().canonicalize()?;
            // Permit concurrent read-only consumers (including a separate inference backend),
            // while denying write/delete opens that could invalidate the mapped view.
            let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path)?;
            let file_len = file.metadata()?.len();
            if file_len == 0 { return Err(MappingError::EmptyFile); }
            let len = usize::try_from(file_len).map_err(|_| MappingError::FileTooLarge)?;
            if len > isize::MAX as usize { return Err(MappingError::FileTooLarge); }

            // SAFETY: file is a valid open read-only handle; mapping uses PAGE_READONLY.
            let raw_mapping = unsafe {
                CreateFileMappingW(file.as_raw_handle() as *mut c_void, ptr::null_mut(), PAGE_READONLY, 0, 0, ptr::null())
            };
            let mapping = NonNull::new(raw_mapping).ok_or(MappingError::ApiFailure {
                operation: "CreateFileMappingW", code: unsafe { GetLastError() },
            })?;

            // SAFETY: mapping is a valid section handle and the view is read-only.
            let raw_view = unsafe { MapViewOfFile(mapping.as_ptr(), FILE_MAP_READ, 0, 0, 0) };
            let Some(view) = NonNull::new(raw_view.cast::<u8>()) else {
                let code = unsafe { GetLastError() };
                unsafe { CloseHandle(mapping.as_ptr()); }
                return Err(MappingError::ApiFailure { operation: "MapViewOfFile", code });
            };

            Ok(Self { path, _file: file, mapping, view, len })
        }

        pub fn path(&self) -> &Path { &self.path }
        pub fn len(&self) -> usize { self.len }
        pub fn is_empty(&self) -> bool { self.len == 0 }

        /// Returns an immutable view whose lifetime is bounded by this mapping owner.
        pub fn as_slice(&self) -> &[u8] {
            // SAFETY: view points to len bytes mapped read-only; the mapping remains owned by self.
            unsafe { slice::from_raw_parts(self.view.as_ptr(), self.len) }
        }
    }

    impl Drop for MappedFile {
        fn drop(&mut self) {
            // SAFETY: these handles were created by this object and are released exactly once.
            unsafe {
                UnmapViewOfFile(self.view.as_ptr().cast::<c_void>());
                CloseHandle(self.mapping.as_ptr());
            }

        }
    }

    #[derive(Clone, Debug)]
    pub struct MappedRegion {
        file: Arc<MappedFile>,
        offset: usize,
        len: usize,
    }
    impl MappedRegion {
        pub fn as_slice(&self) -> &[u8] {
            &self.file.as_slice()[self.offset..self.offset + self.len]
        }
        pub fn len(&self) -> usize { self.len }
        pub fn is_empty(&self) -> bool { self.len == 0 }
        pub fn file(&self) -> &MappedFile { &self.file }
    }

    #[derive(Default)]
    pub struct WeightManager {
        files: Mutex<HashMap<PathBuf, Arc<MappedFile>>>,
    }
    impl std::fmt::Debug for WeightManager {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("WeightManager").field("snapshot", &self.snapshot()).finish()
        }
    }

    #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
    pub struct WeightManagerSnapshot { pub mapped_files: usize, pub mapped_bytes: u64 }

    impl WeightManager {
        pub fn new() -> Self { Self::default() }

        pub fn map_file(&self, path: impl AsRef<Path>) -> Result<Arc<MappedFile>, MappingError> {
            let canonical = path.as_ref().canonicalize()?;
            // Serialize creation so one canonical path has one manager-owned mapping.
            let mut files = self.files.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(existing) = files.get(&canonical).cloned() {
                return Ok(existing);
            }
            let mapped = Arc::new(MappedFile::open(&canonical)?);
            files.insert(canonical, mapped.clone());
            Ok(mapped)
        }

        pub fn region(&self, path: impl AsRef<Path>, offset: u64, length: u64) -> Result<MappedRegion, MappingError> {
            let canonical = path.as_ref().canonicalize()?;
            let file = self.files.lock().unwrap_or_else(|p| p.into_inner())
                .get(&canonical).cloned().ok_or_else(|| MappingError::UnknownMapping(canonical.clone()))?;
            let end = offset.checked_add(length).ok_or(MappingError::ArithmeticOverflow)?;
            if end > file.len() as u64 {
                return Err(MappingError::RegionOutOfBounds { offset, length, file_size: file.len() as u64 });
            }
            let offset = usize::try_from(offset).map_err(|_| MappingError::FileTooLarge)?;
            let len = usize::try_from(length).map_err(|_| MappingError::FileTooLarge)?;
            Ok(MappedRegion { file, offset, len })
        }

        /// Removes the manager's reference. Existing regions keep the mapping alive.
        pub fn unmap_file(&self, path: impl AsRef<Path>) -> Result<bool, MappingError> {
            let canonical = path.as_ref().canonicalize()?;
            Ok(self.files.lock().unwrap_or_else(|p| p.into_inner()).remove(&canonical).is_some())
        }

        pub fn snapshot(&self) -> WeightManagerSnapshot {
            let files = self.files.lock().unwrap_or_else(|p| p.into_inner());
            WeightManagerSnapshot {
                mapped_files: files.len(),
                mapped_bytes: files.values().fold(0u64, |total, file| total.saturating_add(file.len() as u64)),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{fs, sync::atomic::{AtomicU64, Ordering}};

        static NEXT_FILE: AtomicU64 = AtomicU64::new(1);

        fn temp_file() -> PathBuf {
            let path = std::env::temp_dir().join(format!("crazy-ai-map-{}-{}.bin", std::process::id(), NEXT_FILE.fetch_add(1, Ordering::Relaxed)));
            fs::write(&path, b"0123456789abcdef").unwrap();
            path
        }

        #[test]
        fn mapped_region_is_zero_copy_and_keeps_mapping_alive() {
            let path = temp_file();
            let manager = WeightManager::new();
            let mapped = manager.map_file(&path).unwrap();
            let region = manager.region(&path, 4, 4).unwrap();
            assert_eq!(region.as_slice(), b"4567");
            manager.unmap_file(&path).unwrap();
            assert_eq!(region.as_slice(), b"4567");
            assert_eq!(manager.snapshot().mapped_files, 0);
            drop(region);
            drop(mapped);
            fs::remove_file(path).unwrap();
        }

        #[test]
        fn mapping_allows_other_readers_but_denies_writers() {
            let path = temp_file();
            let manager = WeightManager::new();
            manager.map_file(&path).unwrap();

            let reader = OpenOptions::new().read(true).open(&path);
            assert!(reader.is_ok(), "concurrent read-only access should be allowed");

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
            assert!(matches!(manager.region(&path, 12, 8), Err(MappingError::RegionOutOfBounds { .. })));
            manager.unmap_file(&path).unwrap();
            fs::remove_file(path).unwrap();
        }
    }
}

#[cfg(windows)]
pub use windows::{MappedFile, MappedRegion, MappingError, WeightManager, WeightManagerSnapshot};
