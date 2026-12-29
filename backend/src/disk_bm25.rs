use crate::bm25::{
    is_explicit_identifier, is_query_stopword, normalize_phrase, tokenize, SearchResult,
};
use rusqlite::{params, Connection, OpenFlags};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Seek},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex, MutexGuard,
    },
};
use uuid::Uuid;

const SCHEMA_VERSION: &str = "4";
const K1: f64 = 1.5;
const B: f64 = 0.75;
const COVERAGE_WEIGHT: f64 = 2.0;
const EXACT_PHRASE_WEIGHT: f64 = 2.5;
const IDENTIFIER_WEIGHT: f64 = 2.0;
const RARE_TERM_WEIGHT: f64 = 0.35;
const QUERY_CONNECTION_COUNT: usize = 4;
const DEFAULT_BM25_CACHE_MIB: usize = 64;
const MIN_BM25_CACHE_MIB: usize = 8;
const MAX_BM25_CACHE_MIB: usize = 256;
const DEFAULT_BM25_BUILD_CACHE_MIB: usize = 512;
const MIN_BM25_BUILD_CACHE_MIB: usize = 128;
const MAX_BM25_BUILD_CACHE_MIB: usize = 2_048;

fn configured_bm25_cache_kib() -> i64 {
    bm25_cache_kib_from(std::env::var("CRAI_BM25_CACHE_MIB").ok().as_deref())
}

fn bm25_cache_kib_from(value: Option<&str>) -> i64 {
    let cache_mib = value
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_BM25_CACHE_MIB)
        .clamp(MIN_BM25_CACHE_MIB, MAX_BM25_CACHE_MIB);
    (cache_mib.saturating_mul(1024)) as i64
}

fn configured_bm25_build_cache_kib() -> i64 {
    bm25_build_cache_kib_from(std::env::var("CRAI_BM25_BUILD_CACHE_MIB").ok().as_deref())
}

fn bm25_build_cache_kib_from(value: Option<&str>) -> i64 {
    let cache_mib = value
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_BM25_BUILD_CACHE_MIB)
        .clamp(MIN_BM25_BUILD_CACHE_MIB, MAX_BM25_BUILD_CACHE_MIB);
    (cache_mib.saturating_mul(1024)) as i64
}

#[derive(Debug, Clone)]
pub struct ChunkMappingValidation {
    pub total: usize,
    pub matched: usize,
    pub unmatched: usize,
    pub duplicate: usize,
    pub sample_unmatched: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DiskChunkRecord {
    pub chunk_id: String,
    pub document_id: String,
    pub source_path: String,
    pub extension: String,
    pub source_size_bytes: u64,
    pub chunk_index: usize,
    pub category: String,
    pub subcategory: String,
    pub content: String,
}

#[derive(Debug, serde::Deserialize)]
struct ChunkSourceRecord {
    chunk_id: String,
    #[serde(default)]
    document_id: String,
    #[serde(default)]
    source_path: String,
    #[serde(default)]
    extension: String,
    #[serde(default)]
    source_size_bytes: u64,
    #[serde(default)]
    chunk_index: usize,
    #[serde(default)]
    category: String,
    #[serde(default)]
    subcategory: String,
    content: String,
}

fn classify_chunk_metadata(source_path: &str, extension: &str) -> (String, String) {
    let normalized = source_path.replace('\\', "/").to_ascii_lowercase();
    let extension = extension.trim_start_matches('.').to_ascii_lowercase();
    let mappings = [
        ("active_directory", "Identity", "Active Directory"),
        ("active-directory", "Identity", "Active Directory"),
        ("entra", "Identity", "Microsoft Entra ID"),
        ("windows", "Windows", "Operating Systems"),
        ("win32", "Windows", "Win32 API"),
        ("ntdll", "Windows", "Windows Internals"),
        ("kernel", "Systems", "Kernel"),
        ("linux", "Linux", "Operating Systems"),
        ("network", "Networking", "Network Engineering"),
        ("rust", "Rust", "Language"),
        ("bevy", "Game Development", "Bevy"),
        ("unreal", "Game Development", "Unreal Engine"),
        ("cpp", "C++", "Language"),
        ("c++", "C++", "Language"),
        ("security", "Security", "Security Engineering"),
    ];
    for (needle, category, subcategory) in mappings {
        if normalized.contains(needle) {
            return (category.to_string(), subcategory.to_string());
        }
    }
    let fallback = match extension.as_str() {
        "rs" => ("Rust", "Language"),
        "cpp" | "cc" | "cxx" | "h" | "hpp" => ("C++", "Language"),
        "ps1" | "psm1" => ("Windows", "PowerShell"),
        "py" => ("Python", "Language"),
        "toml" | "yaml" | "yml" | "json" => ("Configuration", "Structured Data"),
        "md" | "txt" => ("General", "Documentation"),
        _ => ("General", "Unclassified"),
    };
    (fallback.0.to_string(), fallback.1.to_string())
}

pub struct DiskBm25Index {
    connections: Vec<Mutex<Connection>>,
    next_connection: AtomicUsize,
    document_count: usize,
    chunk_count: usize,
    average_document_length: f64,
    #[cfg(test)]
    artifact_path: PathBuf,
    source_path: PathBuf,
}

impl DiskBm25Index {
    /// Generation directories are immutable after publication. Avoid full-file
    /// fingerprints and repeated source reads during index initialization.
    pub fn build_for_chunks(chunks_path: &Path) -> Result<Self, String> {
        let artifact_path = chunks_path
            .parent()
            .ok_or("Chunk source has no parent directory")?
            .join("bm25-v4.sqlite");
        let parent = artifact_path
            .parent()
            .ok_or("BM25 artifact has no parent")?;
        fs::create_dir_all(parent)
            .map_err(|e| format!("BM25 artifact directory create failed: {e}"))?;
        recover_stale_bm25_staging(parent, std::time::Duration::from_secs(7 * 24 * 60 * 60))?;
        if artifact_path.exists() {
            match Self::open_validated(&artifact_path, chunks_path) {
                Ok(index) => return Ok(index),
                Err(error) => {
                    let quarantine =
                        parent.join(format!(".bm25-unreadable-{}.sqlite", Uuid::new_v4()));
                    fs::rename(&artifact_path, &quarantine).map_err(|rename_error| format!("BM25 artifact open failed ({error}); quarantine failed: {rename_error}"))?;
                    eprintln!(
                        "Quarantined unreadable BM25 artifact at {}: {error}",
                        quarantine.display()
                    );
                }
            }
        }
        let staging = parent.join(format!(".bm25-{}.sqlite.tmp", Uuid::new_v4()));
        if let Err(error) = Self::build_staging(chunks_path, &staging) {
            let _ = fs::remove_file(&staging);
            return Err(error);
        }
        match fs::hard_link(&staging, &artifact_path) {
            Ok(()) => {
                let _ = fs::remove_file(&staging);
            }
            Err(_error) if artifact_path.exists() => {
                let _ = fs::remove_file(&staging);
            }
            Err(error) => {
                let _ = fs::remove_file(&staging);
                return Err(format!("BM25 artifact publication failed: {error}"));
            }
        }
        Self::open_validated(&artifact_path, chunks_path)
    }

    fn build_staging(chunks_path: &Path, staging: &Path) -> Result<(), String> {
        let build_started = std::time::Instant::now();
        let source_bytes = fs::metadata(chunks_path)
            .map_err(|error| format!("BM25 Chunk source metadata failed: {error}"))?
            .len();
        let mut connection = Connection::open(staging)
            .map_err(|e| format!("BM25 staging database open failed: {e}"))?;
        // This database is a private, disposable staging artifact. It is never
        // published until the complete transaction commits, the file is synced,
        // and the published artifact passes metadata validation. Avoid rollback
        // journal traffic on the source HDD; a crash can only abandon this
        // uniquely named staging file, never damage the active Generation.
        connection
            .pragma_update(None, "journal_mode", "OFF")
            .map_err(|e| format!("BM25 journal mode failed: {e}"))?;
        connection
            .pragma_update(None, "synchronous", "OFF")
            .map_err(|e| format!("BM25 synchronous mode failed: {e}"))?;
        connection
            .pragma_update(None, "temp_store", "MEMORY")
            .map_err(|e| format!("BM25 temp store configuration failed: {e}"))?;
        connection
            .pragma_update(None, "cache_size", -configured_bm25_build_cache_kib())
            .map_err(|e| format!("BM25 cache limit failed: {e}"))?;
        connection
            .execute_batch(
                "CREATE TABLE metadata(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE chunks(
               chunk_id TEXT PRIMARY KEY,
               source_offset INTEGER NOT NULL,
               source_length INTEGER NOT NULL,
               category TEXT NOT NULL DEFAULT 'General',
               subcategory TEXT NOT NULL DEFAULT 'Unclassified'
             );
             CREATE TABLE documents(
               document_id TEXT PRIMARY KEY,
               document_order INTEGER NOT NULL,
               document_length INTEGER NOT NULL,
               normalized_content TEXT NOT NULL,
               source_offset INTEGER NOT NULL,
               source_length INTEGER NOT NULL,
               category TEXT NOT NULL DEFAULT 'General',
               subcategory TEXT NOT NULL DEFAULT 'Unclassified'
             );
             CREATE TABLE postings(
               term TEXT NOT NULL,
               document_id TEXT NOT NULL,
               term_frequency INTEGER NOT NULL,
               PRIMARY KEY(term, document_id)
             ) WITHOUT ROWID;
             CREATE TABLE term_stats(term TEXT PRIMARY KEY, document_frequency INTEGER NOT NULL);
",
            )
            .map_err(|e| format!("BM25 schema creation failed: {e}"))?;

        let transaction = connection
            .transaction()
            .map_err(|e| format!("BM25 transaction begin failed: {e}"))?;
        let file =
            File::open(chunks_path).map_err(|e| format!("BM25 Chunk source open failed: {e}"))?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut line_number = 0usize;
        let mut total_documents = 0usize;
        let mut total_chunks = 0usize;
        let mut total_length = 0usize;
        let mut insert_chunk = transaction
            .prepare("INSERT INTO chunks(chunk_id,source_offset,source_length,category,subcategory) VALUES(?1,?2,?3,?4,?5)")
            .map_err(|e| format!("BM25 Chunk metadata statement failed: {e}"))?;
        let mut insert_document = transaction.prepare(
            "INSERT INTO documents(document_id,document_order,document_length,normalized_content,source_offset,source_length,category,subcategory) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)"
        ).map_err(|e| format!("BM25 document statement failed: {e}"))?;
        let mut insert_posting = transaction
            .prepare("INSERT INTO postings(term,document_id,term_frequency) VALUES(?1,?2,?3)")
            .map_err(|e| format!("BM25 posting statement failed: {e}"))?;

        loop {
            let source_offset = reader
                .stream_position()
                .map_err(|e| format!("BM25 source position failed: {e}"))?;
            line.clear();
            let bytes_read = reader
                .read_line(&mut line)
                .map_err(|e| format!("BM25 source read failed at line {}: {e}", line_number + 1))?;
            if bytes_read == 0 {
                break;
            }
            line_number += 1;
            if line.trim().is_empty() {
                continue;
            }

            let record: ChunkSourceRecord = serde_json::from_str(&line)
                .map_err(|e| format!("BM25 invalid Chunk JSON at line {line_number}: {e}"))?;
            let id = record.chunk_id.trim().to_string();
            let content = record.content.as_str();
            let (derived_category, derived_subcategory) =
                classify_chunk_metadata(&record.source_path, &record.extension);
            let category = if record.category.trim().is_empty() {
                derived_category
            } else {
                record.category.trim().to_string()
            };
            let subcategory = if record.subcategory.trim().is_empty() {
                derived_subcategory
            } else {
                record.subcategory.trim().to_string()
            };
            insert_chunk
                .execute(params![
                    id,
                    source_offset as i64,
                    bytes_read as i64,
                    category,
                    subcategory
                ])
                .map_err(|e| {
                    format!("BM25 Chunk metadata insert failed at line {line_number}: {e}")
                })?;
            total_chunks += 1;
            let tokens = tokenize(content);
            // Match Bm25Index::add_document_internal: documents with no tokens
            // are not indexed and must not affect N, average length, or RRF IDs.
            if tokens.is_empty() {
                continue;
            }
            // Token storage remains alive for this document, so the frequency
            // map can borrow its keys and avoid cloning every token occurrence.
            let mut frequencies = HashMap::<&str, usize>::new();
            for token in &tokens {
                *frequencies.entry(token.as_str()).or_default() += 1;
            }
            let length = tokens.len();
            insert_document
                .execute(params![
                    id,
                    total_documents as i64,
                    length as i64,
                    normalize_phrase(content),
                    source_offset as i64,
                    bytes_read as i64,
                    category,
                    subcategory
                ])
                .map_err(|e| format!("BM25 document insert failed at line {line_number}: {e}"))?;
            for (term, frequency) in frequencies {
                insert_posting
                    .execute(params![term, id, frequency as i64])
                    .map_err(|e| {
                        format!("BM25 posting insert failed at line {line_number}: {e}")
                    })?;
            }
            total_documents += 1;
            total_length += length;
            if total_documents.is_multiple_of(100_000) {
                eprintln!(
                    "Disk BM25 build progress: documents={total_documents}, source={}",
                    chunks_path.display()
                );
            }
        }
        drop(insert_chunk);
        drop(insert_document);
        drop(insert_posting);
        // Build secondary B-trees after the bulk load. Maintaining these indexes
        // for every inserted row causes random write amplification on HDDs.
        transaction
            .execute_batch(
                "CREATE INDEX chunks_category_subcategory_idx ON chunks(category,subcategory,chunk_id);
                 CREATE INDEX documents_category_subcategory_idx ON documents(category,subcategory,document_order);
                 CREATE INDEX postings_document_id_idx ON postings(document_id);
                 INSERT INTO term_stats(term,document_frequency)
                 SELECT term, COUNT(*) FROM postings GROUP BY term;",
            )
            .map_err(|e| format!("BM25 post-load index construction failed: {e}"))?;
        transaction
            .execute(
                "INSERT INTO metadata(key,value) VALUES('schema_version',?1)",
                [SCHEMA_VERSION],
            )
            .map_err(|e| format!("BM25 metadata schema write failed: {e}"))?;
        transaction
            .execute(
                "INSERT INTO metadata(key,value) VALUES('document_count',?1)",
                [total_documents.to_string()],
            )
            .map_err(|e| format!("BM25 metadata count write failed: {e}"))?;
        transaction
            .execute(
                "INSERT INTO metadata(key,value) VALUES('chunk_count',?1)",
                [total_chunks.to_string()],
            )
            .map_err(|e| format!("BM25 metadata Chunk count write failed: {e}"))?;
        transaction
            .execute(
                "INSERT INTO metadata(key,value) VALUES('total_document_length',?1)",
                [total_length.to_string()],
            )
            .map_err(|e| format!("BM25 metadata length write failed: {e}"))?;
        transaction
            .commit()
            .map_err(|e| format!("BM25 transaction commit failed: {e}"))?;
        connection
            .execute_batch("PRAGMA optimize;")
            .map_err(|e| format!("BM25 optimize failed: {e}"))?;
        drop(connection);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(staging)
            .map_err(|e| format!("BM25 staged artifact reopen failed: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("BM25 staged artifact sync failed: {e}"))?;
        eprintln!(
            "Disk BM25 build completed: chunks={}, documents={}, source_mib={:.1}, elapsed_secs={:.1}, build_cache_mib={}",
            total_chunks,
            total_documents,
            source_bytes as f64 / (1024.0 * 1024.0),
            build_started.elapsed().as_secs_f64(),
            configured_bm25_build_cache_kib() / 1024
        );
        Ok(())
    }

    fn open_query_connection(path: &Path) -> Result<Connection, String> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("BM25 query connection open failed: {e}"))?;
        connection
            .pragma_update(None, "temp_store", "FILE")
            .map_err(|e| format!("BM25 query temp-store configuration failed: {e}"))?;
        connection
            .pragma_update(None, "cache_size", -configured_bm25_cache_kib())
            .map_err(|e| format!("BM25 query cache setting failed: {e}"))?;
        connection
            .pragma_update(None, "mmap_size", 0i64)
            .map_err(|e| format!("BM25 mmap limit failed: {e}"))?;
        Ok(connection)
    }

    fn acquire_connection(&self) -> Result<MutexGuard<'_, Connection>, String> {
        if self.connections.is_empty() {
            return Err("BM25 query connection pool is empty".into());
        }
        let start = self.next_connection.fetch_add(1, Ordering::Relaxed);
        let index = start % self.connections.len();
        self.connections[index]
            .lock()
            .map_err(|_| "BM25 query connection lock poisoned".to_string())
    }

    fn open_validated(path: &Path, source_path: &Path) -> Result<Self, String> {
        let connection = Self::open_query_connection(path)?;
        let read_meta = |key: &str| -> Result<String, String> {
            connection
                .query_row("SELECT value FROM metadata WHERE key=?1", [key], |row| {
                    row.get(0)
                })
                .map_err(|e| format!("BM25 metadata '{key}' unavailable: {e}"))
        };
        if read_meta("schema_version")? != SCHEMA_VERSION {
            return Err("BM25 artifact schema mismatch".into());
        }
        let document_count = read_meta("document_count")?
            .parse::<usize>()
            .map_err(|e| format!("BM25 document count invalid: {e}"))?;
        let total_length = read_meta("total_document_length")?
            .parse::<usize>()
            .map_err(|e| format!("BM25 total document length invalid: {e}"))?;
        let chunk_count = read_meta("chunk_count")?
            .parse::<usize>()
            .map_err(|e| format!("BM25 Chunk count invalid: {e}"))?;
        let average_document_length = if document_count == 0 {
            0.0
        } else {
            total_length as f64 / document_count as f64
        };
        let mut connections = Vec::with_capacity(QUERY_CONNECTION_COUNT);
        connections.push(Mutex::new(connection));
        for _ in 1..QUERY_CONNECTION_COUNT {
            connections.push(Mutex::new(Self::open_query_connection(path)?));
        }
        eprintln!(
            "Disk BM25 query pool ready: {} read-only SQLite connections",
            connections.len()
        );
        Ok(Self {
            connections,
            next_connection: AtomicUsize::new(0),
            document_count,
            chunk_count,
            average_document_length,
            #[cfg(test)]
            artifact_path: path.to_path_buf(),
            source_path: source_path.to_path_buf(),
        })
    }

    #[cfg(test)]
    pub fn artifact_path(&self) -> &Path {
        &self.artifact_path
    }
    #[cfg(test)]
    pub fn document_count(&self) -> usize {
        self.document_count
    }
    pub fn chunk_count(&self) -> usize {
        self.chunk_count
    }

    pub fn contains_chunk_id(&self, chunk_id: &str) -> bool {
        let Ok(connection) = self.acquire_connection() else {
            return false;
        };
        connection
            .query_row(
                "SELECT 1 FROM chunks WHERE chunk_id=?1 LIMIT 1",
                [chunk_id],
                |_| Ok(()),
            )
            .is_ok()
    }

    /// Validates a bounded batch of ANN candidate IDs with one SQLite query
    /// per batch instead of acquiring a connection and issuing one query per ID.
    pub fn contains_chunk_ids(&self, chunk_ids: &[&str]) -> HashSet<String> {
        const LOOKUP_BATCH_SIZE: usize = 500;

        let mut found = HashSet::with_capacity(chunk_ids.len());
        if chunk_ids.is_empty() {
            return found;
        }
        let Ok(connection) = self.acquire_connection() else {
            return found;
        };

        for batch in chunk_ids.chunks(LOOKUP_BATCH_SIZE) {
            let placeholders = (1..=batch.len())
                .map(|index| format!("?{index}"))
                .collect::<Vec<_>>()
                .join(",");
            let query = format!("SELECT chunk_id FROM chunks WHERE chunk_id IN ({placeholders})");
            let mut statement = match connection.prepare(&query) {
                Ok(statement) => statement,
                Err(error) => {
                    eprintln!("BM25 batch Chunk ID validation prepare failed: {error}");
                    continue;
                }
            };
            let rows = match statement
                .query_map(rusqlite::params_from_iter(batch.iter().copied()), |row| {
                    row.get::<_, String>(0)
                }) {
                Ok(rows) => rows,
                Err(error) => {
                    eprintln!("BM25 batch Chunk ID validation query failed: {error}");
                    continue;
                }
            };
            for row in rows {
                match row {
                    Ok(chunk_id) => {
                        found.insert(chunk_id);
                    }
                    Err(error) => {
                        eprintln!("BM25 batch Chunk ID validation row failed: {error}");
                        break;
                    }
                }
            }
        }
        found
    }

    /// Verifies every ANN Chunk ID against the disk-backed BM25 document table.
    /// The temporary mapping table is file-backed, so validation does not retain
    /// millions of IDs in a process-sized HashSet.
    pub fn validate_chunk_mapping(
        &self,
        mapping_path: &Path,
    ) -> Result<ChunkMappingValidation, String> {
        let mut connection = self.connections[0]
            .lock()
            .map_err(|_| "BM25 validation connection lock poisoned".to_string())?;
        connection
            .execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS ann_mapping_validation(chunk_id TEXT NOT NULL);
             DELETE FROM temp.ann_mapping_validation;",
            )
            .map_err(|e| format!("ANN mapping validation table initialization failed: {e}"))?;

        let transaction = connection
            .transaction()
            .map_err(|e| format!("ANN mapping validation transaction failed: {e}"))?;
        let file = File::open(mapping_path)
            .map_err(|e| format!("ANN Chunk ID mapping open failed: {e}"))?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut line_number = 0usize;
        let mut total = 0usize;
        {
            let mut insert = transaction
                .prepare("INSERT INTO temp.ann_mapping_validation(chunk_id) VALUES(?1)")
                .map_err(|e| format!("ANN mapping validation insert preparation failed: {e}"))?;
            loop {
                line.clear();
                if reader
                    .read_line(&mut line)
                    .map_err(|e| format!("ANN mapping validation read failed: {e}"))?
                    == 0
                {
                    break;
                }
                line_number += 1;
                if line.trim().is_empty() {
                    continue;
                }
                let chunk_id: String = serde_json::from_str(&line).map_err(|e| {
                    format!("ANN Chunk ID mapping JSON invalid at line {line_number}: {e}")
                })?;
                insert.execute([chunk_id.trim()]).map_err(|e| {
                    format!("ANN Chunk ID mapping insert failed at line {line_number}: {e}")
                })?;
                total += 1;
            }
        }
        transaction
            .commit()
            .map_err(|e| format!("ANN mapping validation commit failed: {e}"))?;

        let matched: usize = connection
            .query_row(
                "SELECT COUNT(*) FROM temp.ann_mapping_validation a
             INNER JOIN main.chunks c ON c.chunk_id = a.chunk_id",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|e| format!("ANN mapping membership query failed: {e}"))?
            .max(0) as usize;
        let duplicate: usize = connection
            .query_row(
                "SELECT COUNT(*) - COUNT(DISTINCT chunk_id) FROM temp.ann_mapping_validation",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(|e| format!("ANN mapping duplicate check failed: {e}"))?
            .max(0) as usize;
        let mut sample_unmatched = Vec::new();
        {
            let mut statement = connection
                .prepare(
                    "SELECT DISTINCT a.chunk_id FROM temp.ann_mapping_validation a
                 LEFT JOIN main.chunks c ON c.chunk_id = a.chunk_id
                 WHERE c.chunk_id IS NULL LIMIT 20",
                )
                .map_err(|e| format!("ANN mapping diagnostics query preparation failed: {e}"))?;
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| format!("ANN mapping diagnostics query failed: {e}"))?;
            for row in rows {
                sample_unmatched
                    .push(row.map_err(|e| format!("ANN mapping diagnostic read failed: {e}"))?);
            }
        }
        Ok(ChunkMappingValidation {
            total,
            matched,
            unmatched: total.saturating_sub(matched),
            duplicate,
            sample_unmatched,
        })
    }

    /// Resolves only one selected Chunk body from its original JSONL byte range.
    pub fn load_chunk(&self, chunk_id: &str) -> Option<DiskChunkRecord> {
        let (offset, length): (i64, i64) = {
            let connection = self.acquire_connection().ok()?;
            connection
                .query_row(
                    "SELECT source_offset,source_length FROM chunks WHERE chunk_id=?1",
                    [chunk_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .ok()?
        };
        if offset < 0 || length <= 0 {
            return None;
        }
        let mut file = File::open(&self.source_path).ok()?;
        file.seek(std::io::SeekFrom::Start(offset as u64)).ok()?;
        let mut line = String::with_capacity((length as usize).min(1024 * 1024));
        file.take(length as u64).read_to_string(&mut line).ok()?;
        let record: ChunkSourceRecord = serde_json::from_str(&line).ok()?;
        let (derived_category, derived_subcategory) =
            classify_chunk_metadata(&record.source_path, &record.extension);
        let category = if record.category.trim().is_empty() {
            derived_category
        } else {
            record.category.trim().to_string()
        };
        let subcategory = if record.subcategory.trim().is_empty() {
            derived_subcategory
        } else {
            record.subcategory.trim().to_string()
        };
        // The source generation is immutable by contract, but verify the
        // requested identity again at the lazy-read boundary. If an operator
        // replaced or truncated chunks.jsonl while this Retriever was alive,
        // never return a different record that happens to occupy the old byte
        // range.
        if record.chunk_id.trim() != chunk_id {
            return None;
        }
        Some(DiskChunkRecord {
            chunk_id: record.chunk_id.trim().to_string(),
            document_id: record.document_id,
            source_path: record.source_path,
            extension: record.extension,
            source_size_bytes: record.source_size_bytes,
            chunk_index: record.chunk_index,
            category,
            subcategory,
            content: record.content,
        })
    }

    /// Resolves selected Chunk bodies using one SQLite metadata lookup and
    /// one open source-file handle, preserving caller order.
    pub fn load_chunks(&self, chunk_ids: &[&str]) -> Vec<DiskChunkRecord> {
        self.load_chunks_with_limit(chunk_ids, None)
    }

    /// Resolves a caller-bounded set of Chunk bodies, skipping source lines
    /// above the supplied byte ceiling before allocating their content.
    pub fn load_chunks_bounded(
        &self,
        chunk_ids: &[&str],
        max_source_bytes: usize,
    ) -> Vec<DiskChunkRecord> {
        self.load_chunks_with_limit(chunk_ids, Some(max_source_bytes))
    }

    fn load_chunks_with_limit(
        &self,
        chunk_ids: &[&str],
        max_source_bytes: Option<usize>,
    ) -> Vec<DiskChunkRecord> {
        const LOOKUP_BATCH_SIZE: usize = 400;

        if chunk_ids.is_empty() {
            return Vec::new();
        }
        let Ok(connection) = self.acquire_connection() else {
            return Vec::new();
        };
        let mut locations =
            HashMap::<String, (i64, i64, String, String)>::with_capacity(chunk_ids.len());
        for batch in chunk_ids.chunks(LOOKUP_BATCH_SIZE) {
            let placeholders = (1..=batch.len())
                .map(|index| format!("?{index}"))
                .collect::<Vec<_>>()
                .join(",");
            let query = format!(
                "SELECT chunk_id,source_offset,source_length,category,subcategory FROM chunks WHERE chunk_id IN ({placeholders})"
            );
            let mut statement = match connection.prepare(&query) {
                Ok(statement) => statement,
                Err(error) => {
                    eprintln!("BM25 Chunk batch lookup prepare failed: {error}");
                    continue;
                }
            };
            let rows = match statement.query_map(
                rusqlite::params_from_iter(batch.iter().copied()),
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            ) {
                Ok(rows) => rows,
                Err(error) => {
                    eprintln!("BM25 Chunk batch lookup failed: {error}");
                    continue;
                }
            };
            for row in rows {
                match row {
                    Ok((chunk_id, offset, length, category, subcategory)) => {
                        locations.insert(chunk_id, (offset, length, category, subcategory));
                    }
                    Err(error) => {
                        eprintln!("BM25 Chunk batch lookup row failed: {error}");
                        break;
                    }
                }
            }
        }
        drop(connection);

        let mut file = match File::open(&self.source_path) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("BM25 Chunk source open failed: {error}");
                return Vec::new();
            }
        };
        let mut records = Vec::with_capacity(chunk_ids.len());
        for chunk_id in chunk_ids {
            let Some((offset, length, stored_category, stored_subcategory)) =
                locations.get(*chunk_id)
            else {
                continue;
            };
            if *offset < 0 || *length <= 0 {
                continue;
            }
            if let Some(max_bytes) =
                max_source_bytes.filter(|max_bytes| *length as u64 > *max_bytes as u64)
            {
                eprintln!(
                    "Skipped oversized Chunk body during bounded batch read: {chunk_id} ({length} bytes; limit {max_bytes})"
                );
                continue;
            }
            if file.seek(std::io::SeekFrom::Start(*offset as u64)).is_err() {
                continue;
            }
            let mut line = String::with_capacity((*length as usize).min(1024 * 1024));
            if (&mut file)
                .take(*length as u64)
                .read_to_string(&mut line)
                .is_err()
            {
                continue;
            }
            let Ok(record) = serde_json::from_str::<ChunkSourceRecord>(&line) else {
                continue;
            };
            if record.chunk_id.trim() != *chunk_id {
                continue;
            }
            let (derived_category, derived_subcategory) =
                classify_chunk_metadata(&record.source_path, &record.extension);
            let category = if stored_category.trim().is_empty() {
                if record.category.trim().is_empty() {
                    derived_category
                } else {
                    record.category.trim().to_string()
                }
            } else {
                stored_category.clone()
            };
            let subcategory = if stored_subcategory.trim().is_empty() {
                if record.subcategory.trim().is_empty() {
                    derived_subcategory
                } else {
                    record.subcategory.trim().to_string()
                }
            } else {
                stored_subcategory.clone()
            };
            records.push(DiskChunkRecord {
                chunk_id: record.chunk_id.trim().to_string(),
                document_id: record.document_id,
                source_path: record.source_path,
                extension: record.extension,
                source_size_bytes: record.source_size_bytes,
                chunk_index: record.chunk_index,
                category,
                subcategory,
                content: record.content,
            });
        }
        records
    }

    pub fn search(&self, query: &str, top_k: usize) -> Vec<SearchResult> {
        self.search_filtered(query, top_k, None, None)
    }

    /// Execute independent lexical queries concurrently, bounded by the
    /// number of read-only SQLite connections. Results retain input order.
    pub fn search_many(&self, queries: &[String], top_k: usize) -> Vec<Vec<SearchResult>> {
        queries
            .chunks(QUERY_CONNECTION_COUNT)
            .flat_map(|batch| {
                std::thread::scope(|scope| {
                    let handles = batch
                        .iter()
                        .map(|query| scope.spawn(move || self.search(query, top_k)))
                        .collect::<Vec<_>>();
                    handles
                        .into_iter()
                        .map(|handle| handle.join().unwrap_or_default())
                        .collect::<Vec<_>>()
                })
            })
            .collect()
    }

    pub fn search_in_category(
        &self,
        query: &str,
        top_k: usize,
        category: &str,
        subcategory: Option<&str>,
    ) -> Vec<SearchResult> {
        self.search_filtered(query, top_k, Some(category), subcategory)
    }

    fn search_filtered(
        &self,
        query: &str,
        top_k: usize,
        category: Option<&str>,
        subcategory: Option<&str>,
    ) -> Vec<SearchResult> {
        if self.document_count == 0 || top_k == 0 || query.trim().is_empty() {
            return Vec::new();
        }
        let mut query_terms = HashMap::<String, usize>::new();
        for token in tokenize(query) {
            if !is_query_stopword(&token) {
                *query_terms.entry(token).or_default() += 1;
            }
        }
        if query_terms.is_empty() {
            return Vec::new();
        }

        let query_term_count = query_terms.len() as f64;
        let normalized_query = normalize_phrase(query);
        let explicit_identifier_count = query_terms
            .keys()
            .filter(|term| is_explicit_identifier(term))
            .count();
        let rare_threshold = (self.document_count / 100).max(2) as i64;
        // Keep one stable term order for both the batched statistics lookup and
        // the scoring VALUES relation. Build the lookup SQL before acquiring a
        // connection so formatting and allocation do not extend its lock hold.
        let query_term_entries = query_terms.iter().collect::<Vec<_>>();
        let stats_rows = (1..=query_term_entries.len())
            .map(|index| format!("({},?{})", index - 1, index))
            .collect::<Vec<_>>();
        let stats_sql = format!(
            "WITH query_terms(ordinal,term) AS (VALUES {}) \
             SELECT COALESCE(stats.document_frequency,0) \
             FROM query_terms q \
             LEFT JOIN term_stats stats ON stats.term=q.term \
             ORDER BY q.ordinal",
            stats_rows.join(",")
        );
        let connection = match self.acquire_connection() {
            Ok(c) => c,
            Err(error) => {
                eprintln!("{error}");
                return Vec::new();
            }
        };

        // Build a compact VALUES relation for the query terms. SQLite joins
        // each term against its on-disk Posting list and performs scoring,
        // sorting and LIMIT on disk. Candidate document IDs are never collected
        // into a process-sized HashMap.
        let mut stats_statement = match connection.prepare(&stats_sql) {
            Ok(statement) => statement,
            Err(error) => {
                eprintln!("Disk BM25 term-stat query preparation failed: {error}");
                return Vec::new();
            }
        };
        let document_frequencies = match stats_statement
            .query_map(
                rusqlite::params_from_iter(
                    query_term_entries.iter().map(|(term, _)| term.as_str()),
                ),
                |row| row.get::<_, i64>(0),
            )
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
        {
            Ok(frequencies) if frequencies.len() == query_term_entries.len() => frequencies,
            Ok(frequencies) => {
                eprintln!(
                    "Disk BM25 term-stat count mismatch: expected {}, received {}",
                    query_term_entries.len(),
                    frequencies.len()
                );
                return Vec::new();
            }
            Err(error) => {
                eprintln!("Disk BM25 term-stat query failed: {error}");
                return Vec::new();
            }
        };
        drop(stats_statement);

        let mut values = Vec::<rusqlite::types::Value>::with_capacity(query_terms.len() * 5 + 16);
        let mut value_rows = Vec::with_capacity(query_terms.len());
        for ((term, frequency), df) in query_term_entries.into_iter().zip(document_frequencies) {
            let df = df.max(0) as usize;
            let total = self.document_count as f64;
            let idf = if total > 0.0 {
                (1.0 + (total - df as f64 + 0.5) / (df as f64 + 0.5)).ln()
            } else {
                0.0
            };
            values.push(rusqlite::types::Value::Text(term.clone()));
            values.push(rusqlite::types::Value::Integer(*frequency as i64));
            values.push(rusqlite::types::Value::Real(idf));
            values.push(rusqlite::types::Value::Integer(
                if is_explicit_identifier(term) { 1 } else { 0 },
            ));
            values.push(rusqlite::types::Value::Integer(df as i64));
            let base = values.len() - 5;
            value_rows.push(format!(
                "(?{},?{},?{},?{},?{})",
                base + 1,
                base + 2,
                base + 3,
                base + 4,
                base + 5
            ));
        }

        let mut category_filter_sql = String::new();
        let mut category_filter_values = Vec::<rusqlite::types::Value>::new();
        if let Some(category) = category.filter(|value| !value.trim().is_empty()) {
            category_filter_sql.push_str(" AND d.category = ?");
            category_filter_values.push(rusqlite::types::Value::Text(category.trim().to_string()));
        }
        if let Some(subcategory) = subcategory.filter(|value| !value.trim().is_empty()) {
            category_filter_sql.push_str(" AND d.subcategory = ?");
            category_filter_values
                .push(rusqlite::types::Value::Text(subcategory.trim().to_string()));
        }
        let query_sql = format!(
            "WITH query_terms(term,query_frequency,idf,is_identifier,document_frequency) AS (VALUES {}),
             scored AS (
               SELECT d.document_id, d.document_order,
                 SUM(
                   q.idf * ((p.term_frequency * ?) /
                     (p.term_frequency + ? * (1.0 - ? + ? * (d.document_length / ?)))) *
                     (1.0 + (CASE WHEN q.query_frequency - 1 > 2 THEN 2 ELSE q.query_frequency - 1 END) * 0.15)
                   + CASE WHEN q.document_frequency <= ? THEN q.idf * ? ELSE 0.0 END
                 ) AS base_score,
                 COUNT(*) AS matched_terms,
                 SUM(q.is_identifier) AS matched_identifiers,
                 MAX(CASE WHEN ? <> '' AND instr(d.normalized_content, ?) > 0 THEN 1 ELSE 0 END) AS phrase_match
               FROM postings p
               JOIN query_terms q ON q.term = p.term
               JOIN documents d ON d.document_id = p.document_id
               WHERE 1=1 {}
               GROUP BY d.document_id, d.document_order
             )
             SELECT document_id,
               base_score + (matched_terms / ?) * ?
                 + CASE WHEN ? > 0 THEN (matched_identifiers / ?) * ? ELSE 0.0 END
                 + phrase_match * ?
             FROM scored
             WHERE base_score > 0.0
             ORDER BY 2 DESC, document_order ASC
             LIMIT ?",
            value_rows.join(","),
            category_filter_sql
        );
        // Placeholder order follows the SQL text: CTE terms, the scored CTE's
        // SELECT expressions, category predicates in its WHERE clause, then
        // the outer SELECT scoring expressions and LIMIT.
        values.extend([
            rusqlite::types::Value::Real(K1 + 1.0),
            rusqlite::types::Value::Real(K1),
            rusqlite::types::Value::Real(B),
            rusqlite::types::Value::Real(B),
            rusqlite::types::Value::Real(self.average_document_length.max(1.0)),
            rusqlite::types::Value::Integer(rare_threshold),
            rusqlite::types::Value::Real(RARE_TERM_WEIGHT),
            rusqlite::types::Value::Text(if normalized_query.len() >= 3 {
                normalized_query.clone()
            } else {
                String::new()
            }),
            rusqlite::types::Value::Text(normalized_query),
        ]);
        values.extend(category_filter_values);
        values.extend([
            rusqlite::types::Value::Real(query_term_count),
            rusqlite::types::Value::Real(COVERAGE_WEIGHT),
            rusqlite::types::Value::Integer(explicit_identifier_count as i64),
            rusqlite::types::Value::Real(explicit_identifier_count.max(1) as f64),
            rusqlite::types::Value::Real(IDENTIFIER_WEIGHT),
            rusqlite::types::Value::Real(EXACT_PHRASE_WEIGHT),
            rusqlite::types::Value::Integer(top_k.min(i64::MAX as usize) as i64),
        ]);

        let mut statement = match connection.prepare(&query_sql) {
            Ok(statement) => statement,
            Err(error) => {
                eprintln!("Disk BM25 query preparation failed: {error}");
                return Vec::new();
            }
        };
        let rows = match statement.query_map(rusqlite::params_from_iter(values.iter()), |row| {
            Ok(SearchResult {
                document_id: row.get(0)?,
                score: row.get(1)?,
            })
        }) {
            Ok(rows) => rows,
            Err(error) => {
                eprintln!("Disk BM25 query failed: {error}");
                return Vec::new();
            }
        };
        rows.filter_map(Result::ok)
            .filter(|result| result.score.is_finite() && result.score > 0.0)
            .collect()
    }
}

/// Removes only abandoned private SQLite staging files older than the
/// recovery horizon. Published BM25 databases are never touched.
pub fn recover_stale_bm25_staging(
    artifact_root: &Path,
    max_age: std::time::Duration,
) -> Result<usize, String> {
    if !artifact_root.is_dir() {
        return Ok(0);
    }
    let mut recovered = 0usize;
    for entry in fs::read_dir(artifact_root)
        .map_err(|error| format!("BM25 recovery scan failed: {error}"))?
    {
        let entry = entry.map_err(|error| format!("BM25 recovery entry failed: {error}"))?;
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(".bm25-") || !name.ends_with(".sqlite.tmp") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .map_err(|error| format!("BM25 staging timestamp unavailable: {error}"))?;
        if modified.elapsed().unwrap_or_default() < max_age {
            continue;
        }
        fs::remove_file(entry.path())
            .map_err(|error| format!("Stale BM25 staging cleanup failed: {error}"))?;
        recovered += 1;
    }
    Ok(recovered)
}

#[cfg(test)]
mod tests {
    #[test]
    fn bm25_cache_budget_is_bounded_and_configurable() {
        assert_eq!(super::bm25_cache_kib_from(None), 64 * 1024);
        assert_eq!(super::bm25_cache_kib_from(Some("1")), 8 * 1024);
        assert_eq!(super::bm25_cache_kib_from(Some("1024")), 256 * 1024);
        assert_eq!(super::bm25_cache_kib_from(Some("invalid")), 64 * 1024);
    }

    #[test]
    fn bm25_build_cache_budget_is_bounded_and_configurable() {
        assert_eq!(super::bm25_build_cache_kib_from(None), 512 * 1024);
        assert_eq!(super::bm25_build_cache_kib_from(Some("1")), 128 * 1024);
        assert_eq!(super::bm25_build_cache_kib_from(Some("1024")), 1024 * 1024);
        assert_eq!(super::bm25_build_cache_kib_from(Some("8192")), 2048 * 1024);
        assert_eq!(
            super::bm25_build_cache_kib_from(Some("invalid")),
            512 * 1024
        );
    }
    use super::*;
    use crate::bm25::{Bm25Document, Bm25Index};
    use std::io::Write;

    fn sample_records() -> Vec<(String, String)> {
        vec![
            (
                "ko".into(),
                "윈도우 커널 모드와 유저 모드 사이의 시스템 콜 전환".into(),
            ),
            (
                "api".into(),
                "NtQuerySystemInformation retrieves system information".into(),
            ),
            (
                "rust".into(),
                "Rust ownership borrowing lifetime memory safety".into(),
            ),
            (
                "identifier".into(),
                "CamelCaseToken and snake_case_value".into(),
            ),
            (
                "mixed".into(),
                "Windows 커널 드라이버와 NtQuerySystemInformation".into(),
            ),
            ("empty".into(), "  \n\t ".into()),
        ]
    }

    #[test]
    fn disk_chunk_batch_load_preserves_requested_order_and_content() {
        let root = std::env::temp_dir().join(format!("crai-disk-chunk-batch-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        let mut file = File::create(&source).unwrap();
        for (id, content) in [
            ("first", "first bounded payload".to_string()),
            ("second", "second bounded payload".to_string()),
            ("third", "third bounded payload".to_string()),
            ("oversized", "x".repeat(224 * 1024 + 1)),
        ] {
            writeln!(
                file,
                "{}",
                serde_json::json!({
                    "chunk_id": id,
                    "document_id": format!("doc-{id}"),
                    "source_path": format!("docs/{id}.md"),
                    "extension": "md",
                    "source_size_bytes": content.len(),
                    "chunk_index": 0,
                    "content": content
                })
            )
            .unwrap();
        }
        drop(file);

        let index = DiskBm25Index::build_for_chunks(&source).unwrap();
        let loaded =
            index.load_chunks_bounded(&["third", "oversized", "first", "missing"], 224 * 1024);
        assert_eq!(
            loaded
                .iter()
                .map(|record| record.chunk_id.as_str())
                .collect::<Vec<_>>(),
            vec!["third", "first"]
        );
        assert_eq!(loaded[0].content, "third bounded payload");
        assert_eq!(loaded[1].document_id, "doc-first");

        // The legacy retrieval API remains unrestricted; only Workspace
        // ingestion opts into the explicit source-line byte ceiling.
        let legacy = index.load_chunks(&["oversized"]);
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].content.len(), 224 * 1024 + 1);

        drop(index);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disk_bm25_matches_in_memory_scores_and_order() {
        let root = std::env::temp_dir().join(format!("crai-disk-bm25-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        let mut file = File::create(&source).unwrap();
        let records = sample_records();
        for (id, content) in &records {
            writeln!(
                file,
                "{}",
                serde_json::json!({"chunk_id": id, "content": content})
            )
            .unwrap();
        }
        drop(file);

        let disk = DiskBm25Index::build_for_chunks(&source).unwrap();
        let mut memory = Bm25Index::new();
        memory.add_documents(
            records
                .iter()
                .map(|(id, content)| Bm25Document {
                    id: id.clone(),
                    content: content.clone().into(),
                })
                .collect(),
        );

        assert_eq!(disk.document_count(), memory.document_count());
        assert_eq!(disk.chunk_count(), records.len());
        let loaded = disk.load_chunk("ko").expect("lazy Chunk lookup");
        assert_eq!(loaded.content, records[0].1);
        assert_eq!(loaded.chunk_id, "ko");
        assert_eq!(disk.load_chunk("empty").unwrap().content, "  \n\t ");

        for query in [
            "윈도우 커널",
            "NtQuerySystemInformation",
            "CamelCaseToken",
            "snake_case_value",
            "커널 드라이버",
            "Rust Rust ownership",
            "Windows 커널 드라이버와 NtQuerySystemInformation",
        ] {
            let expected = memory.search(query, 5);
            let actual = disk.search(query, 5);
            assert_eq!(
                actual.iter().map(|r| &r.document_id).collect::<Vec<_>>(),
                expected.iter().map(|r| &r.document_id).collect::<Vec<_>>(),
                "query={query}"
            );
            assert_eq!(actual.len(), expected.len());
            for (left, right) in actual.iter().zip(expected.iter()) {
                assert!(
                    (left.score - right.score).abs() < 1e-9,
                    "query={query}, id={}",
                    left.document_id
                );
            }
        }
        drop(disk);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disk_bm25_matches_in_memory_order_and_scores_across_ten_thousand_chunks() {
        let root = std::env::temp_dir().join(format!("crai-bm25-scale-parity-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        let mut file = File::create(&source).unwrap();
        let mut documents = Vec::with_capacity(10_000);
        for index in 0..10_000usize {
            let content = match index % 5 {
                0 => format!("Windows kernel NtQuerySystemInformation system call group-{index}"),
                1 => format!("Rust ownership borrowing lifetime snake_case_value group-{index}"),
                2 => format!("Active Directory Kerberos replication Global Catalog group-{index}"),
                3 => format!("리눅스 커널 메모리 페이지 캐시 시스템 콜 group-{index}"),
                _ => format!("C++ std::vector allocator memory_order_acquire group-{index}"),
            };
            let id = format!("scale-{index:05}");
            writeln!(
                file,
                "{}",
                serde_json::json!({"chunk_id": id, "content": content})
            )
            .unwrap();
            documents.push(Bm25Document {
                id,
                content: content.into(),
            });
        }
        drop(file);

        let disk = DiskBm25Index::build_for_chunks(&source).unwrap();
        let mut memory = Bm25Index::new();
        memory.add_documents(documents);
        assert_eq!(disk.document_count(), memory.document_count());
        assert_eq!(disk.chunk_count(), 10_000);

        for query in [
            "NtQuerySystemInformation Windows kernel",
            "Rust ownership snake_case_value",
            "Active Directory Kerberos Global Catalog",
            "리눅스 커널 메모리 페이지 캐시",
            "C++ std::vector memory_order_acquire",
            "kernel kernel memory",
        ] {
            let expected = memory.search(query, 25);
            let actual = disk.search(query, 25);
            assert_eq!(
                actual
                    .iter()
                    .map(|result| &result.document_id)
                    .collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|result| &result.document_id)
                    .collect::<Vec<_>>(),
                "10k Chunk parity order mismatch for query={query}"
            );
            assert_eq!(actual.len(), expected.len());
            for (left, right) in actual.iter().zip(expected.iter()) {
                assert!(
                    (left.score - right.score).abs() < 1e-9,
                    "10k Chunk parity score mismatch for query={query}, id={}",
                    left.document_id
                );
            }
        }

        drop(disk);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_removes_only_abandoned_sqlite_staging_files() {
        let root = std::env::temp_dir().join(format!("crai-bm25-recovery-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let staging = root.join(".bm25-abandoned.sqlite.tmp");
        let published = root.join("bm25-v3-published.sqlite");
        fs::write(&staging, "partial").unwrap();
        fs::write(&published, "published").unwrap();

        assert_eq!(
            recover_stale_bm25_staging(&root, std::time::Duration::ZERO).unwrap(),
            1
        );
        assert!(!staging.exists());
        assert!(published.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ann_mapping_validation_is_streamed_and_reports_missing_ids() {
        let root = std::env::temp_dir().join(format!("crai-ann-map-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        let mut file = File::create(&source).unwrap();
        for (id, content) in sample_records() {
            writeln!(
                file,
                "{}",
                serde_json::json!({"chunk_id": id, "content": content})
            )
            .unwrap();
        }
        drop(file);
        let mapping = root.join("chunk_ids.jsonl");
        fs::write(&mapping, "\"ko\"\n\"missing-chunk\"\n\"ko\"\n").unwrap();

        let index = DiskBm25Index::build_for_chunks(&source).unwrap();
        let report = index.validate_chunk_mapping(&mapping).unwrap();
        assert_eq!(report.total, 3);
        assert_eq!(report.matched, 2);
        assert_eq!(report.unmatched, 1);
        assert_eq!(report.duplicate, 1);
        assert_eq!(report.sample_unmatched, vec!["missing-chunk"]);

        drop(index);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn disk_bm25_connection_pool_serves_concurrent_readers_without_losing_results() {
        let root = std::env::temp_dir().join(format!("crai-bm25-concurrency-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        let mut file = File::create(&source).unwrap();
        for (id, content) in sample_records() {
            writeln!(
                file,
                "{}",
                serde_json::json!({"chunk_id": id, "content": content})
            )
            .unwrap();
        }
        drop(file);
        let index = std::sync::Arc::new(DiskBm25Index::build_for_chunks(&source).unwrap());
        assert_eq!(index.connections.len(), QUERY_CONNECTION_COUNT);
        let mut workers = Vec::new();
        for _ in 0..8 {
            let index = index.clone();
            workers.push(std::thread::spawn(move || {
                for _ in 0..25 {
                    let results = index.search("커널 드라이버", 3);
                    assert!(!results.is_empty());
                    assert!(index.load_chunk(&results[0].document_id).is_some());
                }
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }
        drop(index);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn corrupt_artifact_is_preserved_and_rebuilt() {
        let root = std::env::temp_dir().join(format!("crai-bm25-corrupt-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        fs::write(
            &source,
            "{\"chunk_id\":\"one\",\"content\":\"Rust ownership lifetime\"}\n",
        )
        .unwrap();
        let first = DiskBm25Index::build_for_chunks(&source).unwrap();
        let artifact = first.artifact_path().to_path_buf();
        drop(first);
        fs::write(&artifact, b"corrupt sqlite bytes").unwrap();

        let rebuilt = DiskBm25Index::build_for_chunks(&source).unwrap();
        assert_eq!(rebuilt.document_count(), 1);
        assert!(rebuilt.artifact_path().is_file());
        let quarantined = fs::read_dir(&root)
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".bm25-unreadable-")
            });
        assert!(
            quarantined,
            "corrupt immutable artifact must be retained for diagnosis"
        );

        drop(rebuilt);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn artifact_is_reused_for_unchanged_source() {
        let root = std::env::temp_dir().join(format!("crai-disk-bm25-reuse-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        fs::write(
            &source,
            "{\"chunk_id\":\"one\",\"content\":\"Rust ownership lifetime\"}\n",
        )
        .unwrap();
        let first = DiskBm25Index::build_for_chunks(&source).unwrap();
        let path = first.artifact_path().to_path_buf();
        drop(first);
        let second = DiskBm25Index::build_for_chunks(&source).unwrap();
        assert_eq!(second.artifact_path(), path);
        drop(second);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lazy_chunk_offsets_are_byte_exact_for_utf8_crlf_and_unterminated_tail() {
        let root = std::env::temp_dir().join(format!("crai-bm25-byte-offset-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");

        let first = serde_json::json!({
            "chunk_id": "korean",
            "document_id": "doc-ko",
            "source_path": "한국어/문서.md",
            "extension": "md",
            "source_size_bytes": 128,
            "chunk_index": 0,
            "content": "한국어 문장과 UTF-8 멀티바이트 오프셋 검증"
        })
        .to_string();
        let second = serde_json::json!({
            "chunk_id": "identifier",
            "document_id": "doc-code",
            "source_path": "src/kernel.rs",
            "extension": "rs",
            "source_size_bytes": 64,
            "chunk_index": 0,
            "content": "NtQuerySystemInformation and snake_case_value"
        })
        .to_string();

        // Force the second record beyond the 2 MiB boundary so the test
        // exercises offsets larger than BufReader's internal buffer. The
        // whitespace-only preamble is validly ignored by the JSONL loader.
        let mut bytes = vec![b' '; 2 * 1024 * 1024];
        bytes.extend_from_slice(b"\n");
        // Deliberately mix CRLF and a final line without a newline. Offsets
        // must be measured in bytes, not Unicode scalar values or characters.
        bytes.extend_from_slice(first.as_bytes());
        bytes.extend_from_slice(b"\r\n");
        let second_offset = bytes.len();
        assert!(second_offset > 2 * 1024 * 1024);
        bytes.extend_from_slice(second.as_bytes());
        fs::write(&source, &bytes).unwrap();

        let index = DiskBm25Index::build_for_chunks(&source).unwrap();
        assert_eq!(
            index.load_chunk("korean").unwrap().content,
            "한국어 문장과 UTF-8 멀티바이트 오프셋 검증"
        );
        assert_eq!(
            index.load_chunk("identifier").unwrap().content,
            "NtQuerySystemInformation and snake_case_value"
        );

        // Mutating a line in place must not make an old offset silently return
        // a different Chunk under the requested ID.
        let replacement = serde_json::json!({
            "chunk_id": "different-id",
            "content": "replacement"
        })
        .to_string();
        let mut changed = bytes;
        changed.truncate(second_offset);
        changed.extend_from_slice(replacement.as_bytes());
        fs::write(&source, changed).unwrap();
        assert!(index.load_chunk("identifier").is_none());

        drop(index);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn category_metadata_is_indexed_and_filtered_search_is_scoped() {
        let root = std::env::temp_dir().join(format!("crai-disk-bm25-category-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        let mut file = File::create(&source).unwrap();
        for (id, category, subcategory, content) in [
            (
                "rust",
                "Rust",
                "Ownership",
                "Rust ownership borrowing lifetime",
            ),
            (
                "windows",
                "Windows",
                "Process",
                "Windows process handle memory",
            ),
            ("rust-async", "Rust", "Async", "Rust async runtime future"),
        ] {
            writeln!(file, "{}", serde_json::json!({
                "chunk_id": id, "category": category, "subcategory": subcategory, "content": content
            })).unwrap();
        }
        drop(file);
        let index = DiskBm25Index::build_for_chunks(&source).unwrap();
        let rust = index.search_in_category("Rust ownership", 10, "Rust", Some("Ownership"));
        assert_eq!(
            rust.iter()
                .map(|hit| hit.document_id.as_str())
                .collect::<Vec<_>>(),
            vec!["rust"]
        );
        let windows = index.search_in_category("Windows process", 10, "Windows", None);
        assert_eq!(
            windows
                .iter()
                .map(|hit| hit.document_id.as_str())
                .collect::<Vec<_>>(),
            vec!["windows"]
        );
        let metadata = index.load_chunk("rust").unwrap();
        assert_eq!(metadata.category, "Rust");
        assert_eq!(metadata.subcategory, "Ownership");
        let connection = index.acquire_connection().unwrap();
        let index_exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='index' AND name='documents_category_subcategory_idx')",
            [], |row| row.get(0)
        ).unwrap();
        assert!(index_exists);
        drop(connection);
        drop(index);
        fs::remove_dir_all(root).unwrap();
    }
}
