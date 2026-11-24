use crate::bm25::{is_explicit_identifier, is_query_stopword, normalize_phrase, tokenize, SearchResult};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

const SCHEMA_VERSION: &str = "1";
const K1: f64 = 1.5;
const B: f64 = 0.75;
const COVERAGE_WEIGHT: f64 = 2.0;
const EXACT_PHRASE_WEIGHT: f64 = 2.5;
const IDENTIFIER_WEIGHT: f64 = 2.0;
const RARE_TERM_WEIGHT: f64 = 0.35;

#[derive(Debug)]
pub struct DiskBm25Index {
    connection: Mutex<Connection>,
    document_count: usize,
    average_document_length: f64,
    artifact_path: PathBuf,
}

impl DiskBm25Index {
    /// Builds an immutable SQLite lexical index beside the source JSONL.
    /// A content fingerprint is part of the artifact name, so a generation
    /// rebuild never overwrites an index belonging to another source revision.
    pub fn build_for_chunks(chunks_path: &Path) -> Result<Self, String> {
        let source_hash = sha256_file(chunks_path)?;
        let file_name = format!("bm25-{source_hash}.sqlite");
        let artifact_path = chunks_path.parent()
            .ok_or("Chunk source has no parent directory")?
            .join(file_name);

        if artifact_path.exists() {
            return Self::open_validated(&artifact_path, &source_hash);
        }

        let parent = artifact_path.parent().ok_or("BM25 artifact has no parent")?;
        fs::create_dir_all(parent).map_err(|e| format!("BM25 artifact directory create failed: {e}"))?;
        let staging = parent.join(format!(".bm25-{}.sqlite.tmp", Uuid::new_v4()));
        let result = Self::build_staging(chunks_path, &staging, &source_hash);
        if let Err(error) = result {
            let _ = fs::remove_file(&staging);
            return Err(error);
        }
        // Hard-link publication is no-clobber and atomic on the same volume.
        match fs::hard_link(&staging, &artifact_path) {
            Ok(()) => { let _ = fs::remove_file(&staging); }
            Err(error) if artifact_path.exists() => { let _ = fs::remove_file(&staging); }
            Err(error) => {
                let _ = fs::remove_file(&staging);
                return Err(format!("BM25 artifact publication failed: {error}"));
            }
        }
        Self::open_validated(&artifact_path, &source_hash)
    }

    fn build_staging(chunks_path: &Path, staging: &Path, source_hash: &str) -> Result<(), String> {
        let mut connection = Connection::open(staging)
            .map_err(|e| format!("BM25 staging database open failed: {e}"))?;
        connection.pragma_update(None, "journal_mode", "DELETE")
            .map_err(|e| format!("BM25 journal mode failed: {e}"))?;
        connection.pragma_update(None, "synchronous", "FULL")
            .map_err(|e| format!("BM25 synchronous mode failed: {e}"))?;
        connection.pragma_update(None, "temp_store", "FILE")
            .map_err(|e| format!("BM25 temp store configuration failed: {e}"))?;
        connection.pragma_update(None, "cache_size", -8192i64)
            .map_err(|e| format!("BM25 cache limit failed: {e}"))?;
        connection.execute_batch(
            "CREATE TABLE metadata(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE documents(
               document_id TEXT PRIMARY KEY,
               document_length INTEGER NOT NULL,
               normalized_content TEXT NOT NULL
             );
             CREATE TABLE postings(
               term TEXT NOT NULL,
               document_id TEXT NOT NULL,
               term_frequency INTEGER NOT NULL,
               PRIMARY KEY(term, document_id)
             ) WITHOUT ROWID;
             CREATE TABLE term_stats(term TEXT PRIMARY KEY, document_frequency INTEGER NOT NULL);
             CREATE INDEX postings_document_id_idx ON postings(document_id);"
        ).map_err(|e| format!("BM25 schema creation failed: {e}"))?;

        let transaction = connection.transaction()
            .map_err(|e| format!("BM25 transaction begin failed: {e}"))?;
        let file = File::open(chunks_path)
            .map_err(|e| format!("BM25 Chunk source open failed: {e}"))?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut line_number = 0usize;
        let mut total_documents = 0usize;
        let mut total_length = 0usize;
        let mut insert_document = transaction.prepare(
            "INSERT INTO documents(document_id,document_length,normalized_content) VALUES(?1,?2,?3)"
        ).map_err(|e| format!("BM25 document statement failed: {e}"))?;
        let mut insert_posting = transaction.prepare(
            "INSERT INTO postings(term,document_id,term_frequency) VALUES(?1,?2,?3)"
        ).map_err(|e| format!("BM25 posting statement failed: {e}"))?;
        let mut insert_term = transaction.prepare(
            "INSERT INTO term_stats(term,document_frequency) VALUES(?1,1)
             ON CONFLICT(term) DO UPDATE SET document_frequency=document_frequency+1"
        ).map_err(|e| format!("BM25 term-stat statement failed: {e}"))?;

        loop {
            line.clear();
            if reader.read_line(&mut line)
                .map_err(|e| format!("BM25 source read failed at line {}: {e}", line_number + 1))? == 0 {
                break;
            }
            line_number += 1;
            if line.trim().is_empty() { continue; }

            let value: serde_json::Value = serde_json::from_str(&line)
                .map_err(|e| format!("BM25 invalid Chunk JSON at line {line_number}: {e}"))?;
            let id = value.get("chunk_id").and_then(|v| v.as_str())
                .ok_or_else(|| format!("BM25 Chunk ID missing at line {line_number}"))?
                .split_whitespace().collect::<Vec<_>>().join(" ");
            let content = value.get("content").and_then(|v| v.as_str())
                .ok_or_else(|| format!("BM25 Chunk content missing at line {line_number}"))?;
            let tokens = tokenize(content);
            if tokens.is_empty() { continue; }
            let mut frequencies = HashMap::<String, usize>::new();
            for token in tokens.iter() { *frequencies.entry(token.clone()).or_default() += 1; }
            let length = tokens.len();
            insert_document.execute(params![id, length as i64, normalize_phrase(content)])
                .map_err(|e| format!("BM25 document insert failed at line {line_number}: {e}"))?;
            for (term, frequency) in frequencies {
                insert_posting.execute(params![term, id, frequency as i64])
                    .map_err(|e| format!("BM25 posting insert failed at line {line_number}: {e}"))?;
                insert_term.execute(params![term])
                    .map_err(|e| format!("BM25 term-stat insert failed at line {line_number}: {e}"))?;
            }
            total_documents += 1;
            total_length += length;
            if total_documents % 100_000 == 0 {
                eprintln!("Disk BM25 build progress: documents={total_documents}, source={}", chunks_path.display());
            }
        }
        drop(insert_document);
        drop(insert_posting);
        drop(insert_term);
        transaction.execute("INSERT INTO metadata(key,value) VALUES('schema_version',?1)", [SCHEMA_VERSION])
            .map_err(|e| format!("BM25 metadata schema write failed: {e}"))?;
        transaction.execute("INSERT INTO metadata(key,value) VALUES('source_sha256',?1)", [source_hash])
            .map_err(|e| format!("BM25 metadata fingerprint write failed: {e}"))?;
        transaction.execute("INSERT INTO metadata(key,value) VALUES('document_count',?1)", [total_documents.to_string()])
            .map_err(|e| format!("BM25 metadata count write failed: {e}"))?;
        transaction.execute("INSERT INTO metadata(key,value) VALUES('total_document_length',?1)", [total_length.to_string()])
            .map_err(|e| format!("BM25 metadata length write failed: {e}"))?;
        transaction.commit().map_err(|e| format!("BM25 transaction commit failed: {e}"))?;
        connection.execute_batch("PRAGMA optimize;").map_err(|e| format!("BM25 optimize failed: {e}"))?;
        drop(connection);
        let file = OpenOptions::new().read(true).open(staging)
            .map_err(|e| format!("BM25 staged artifact reopen failed: {e}"))?;
        file.sync_all().map_err(|e| format!("BM25 staged artifact sync failed: {e}"))?;
        Ok(())
    }

    fn open_validated(path: &Path, source_hash: &str) -> Result<Self, String> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|e| format!("BM25 artifact open failed: {e}"))?;
        let read_meta = |key: &str| -> Result<String, String> {
            connection.query_row("SELECT value FROM metadata WHERE key=?1", [key], |row| row.get(0))
                .map_err(|e| format!("BM25 metadata '{key}' unavailable: {e}"))
        };
        if read_meta("schema_version")? != SCHEMA_VERSION || read_meta("source_sha256")? != source_hash {
            return Err("BM25 artifact schema or source fingerprint mismatch".into());
        }
        let document_count = read_meta("document_count")?.parse::<usize>()
            .map_err(|e| format!("BM25 document count invalid: {e}"))?;
        let total_length = read_meta("total_document_length")?.parse::<usize>()
            .map_err(|e| format!("BM25 total document length invalid: {e}"))?;
        let average_document_length = if document_count == 0 { 0.0 } else { total_length as f64 / document_count as f64 };
        Ok(Self { connection: Mutex::new(connection), document_count, average_document_length, artifact_path: path.to_path_buf() })
    }

    pub fn artifact_path(&self) -> &Path { &self.artifact_path }
    pub fn document_count(&self) -> usize { self.document_count }

    pub fn search(&self, query: &str, top_k: usize) -> Vec<SearchResult> {
        if self.document_count == 0 || top_k == 0 || query.trim().is_empty() { return Vec::new(); }
        let mut query_terms = HashMap::<String, usize>::new();
        for token in tokenize(query) {
            if !is_query_stopword(&token) { *query_terms.entry(token).or_default() += 1; }
        }
        if query_terms.is_empty() { return Vec::new(); }
        let query_term_count = query_terms.len() as f64;
        let normalized_query = normalize_phrase(query);
        let explicit_identifiers: HashSet<String> = query_terms.keys()
            .filter(|term| is_explicit_identifier(term)).cloned().collect();
        let connection = match self.connection.lock() { Ok(c) => c, Err(_) => return Vec::new() };
        let mut candidates = HashMap::<String, HashMap<String, usize>>::new();
        let mut dfs = HashMap::<String, usize>::new();

        for term in query_terms.keys() {
            let df = connection.query_row(
                "SELECT document_frequency FROM term_stats WHERE term=?1", [term],
                |row| row.get::<_, i64>(0)
            ).optional().ok().flatten().unwrap_or(0).max(0) as usize;
            dfs.insert(term.clone(), df);
            let mut statement = match connection.prepare("SELECT document_id,term_frequency FROM postings WHERE term=?1") {
                Ok(s) => s, Err(_) => return Vec::new()
            };
            let rows = match statement.query_map([term], |row| Ok((row.get::<_,String>(0)?, row.get::<_,i64>(1)?))) {
                Ok(r) => r, Err(_) => return Vec::new()
            };
            for row in rows {
                if let Ok((id, tf)) = row {
                    candidates.entry(id).or_default().insert(term.clone(), tf.max(0) as usize);
                }
            }
        }

        let mut results = Vec::with_capacity(candidates.len());
        for (document_id, frequencies) in candidates {
            let (document_length, normalized_content): (i64, String) = match connection.query_row(
                "SELECT document_length,normalized_content FROM documents WHERE document_id=?1",
                [&document_id], |row| Ok((row.get(0)?,row.get(1)?))
            ) { Ok(value) => value, Err(_) => continue };
            let mut score = 0.0;
            let mut matched_terms = 0usize;
            let mut matched_identifiers = 0usize;
            for (term, query_frequency) in &query_terms {
                let tf = frequencies.get(term).copied().unwrap_or(0);
                if tf == 0 { continue; }
                matched_terms += 1;
                if explicit_identifiers.contains(term) { matched_identifiers += 1; }
                let df = dfs.get(term).copied().unwrap_or(0) as f64;
                let idf = (1.0 + (self.document_count as f64 - df + 0.5) / (df + 0.5)).ln();
                let tf = tf as f64;
                let ratio = if self.average_document_length > 0.0 { document_length as f64 / self.average_document_length } else { 0.0 };
                let denominator = tf + K1 * (1.0 - B + B * ratio);
                let bm25 = if denominator > 0.0 { idf * (tf * (K1 + 1.0)) / denominator } else { 0.0 };
                let query_weight = 1.0 + ((*query_frequency as f64 - 1.0).min(2.0) * 0.15);
                score += bm25 * query_weight;
                if df > 0.0 && (df as usize) <= (self.document_count / 100).max(2) {
                    score += idf * RARE_TERM_WEIGHT;
                }
            }
            if matched_terms == 0 { continue; }
            score += (matched_terms as f64 / query_term_count) * COVERAGE_WEIGHT;
            if !explicit_identifiers.is_empty() {
                score += (matched_identifiers as f64 / explicit_identifiers.len() as f64) * IDENTIFIER_WEIGHT;
            }
            if normalized_query.len() >= 3 && normalized_content.contains(&normalized_query) {
                score += EXACT_PHRASE_WEIGHT;
            }
            if score.is_finite() && score > 0.0 {
                results.push(SearchResult { document_id, content: String::new(), score });
            }
        }
        results.sort_by(|a,b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        results.truncate(top_k);
        results
    }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("BM25 source open failed: {e}"))?;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 1024 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|e| format!("BM25 source hash failed: {e}"))?;
        if count == 0 { break; }
        hash.update(&buffer[..count]);
    }
    Ok(hex::encode(hash.finalize()))
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::bm25::{Bm25Document, Bm25Index};
    use std::io::Write;

    fn sample_records() -> Vec<(String, String)> {
        vec![
            ("ko".into(), "윈도우 커널 모드와 유저 모드 사이의 시스템 콜 전환".into()),
            ("api".into(), "NtQuerySystemInformation retrieves system information".into()),
            ("rust".into(), "Rust ownership borrowing lifetime memory safety".into()),
            ("identifier".into(), "CamelCaseToken and snake_case_value".into()),
            ("mixed".into(), "Windows 커널 드라이버와 NtQuerySystemInformation".into()),
        ]
    }

    #[test]
    fn disk_bm25_matches_in_memory_scores_and_order() {
        let root = std::env::temp_dir().join(format!("crai-disk-bm25-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        let mut file = File::create(&source).unwrap();
        let records = sample_records();
        for (id, content) in &records {
            writeln!(file, "{}", serde_json::json!({"chunk_id": id, "content": content})).unwrap();
        }
        drop(file);

        let disk = DiskBm25Index::build_for_chunks(&source).unwrap();
        let mut memory = Bm25Index::new();
        memory.add_documents(records.iter().map(|(id, content)| Bm25Document {
            id: id.clone(), content: content.clone()
        }).collect());

        for query in ["윈도우 커널", "NtQuerySystemInformation", "CamelCaseToken", "snake_case_value", "커널 드라이버"] {
            let expected = memory.search(query, 5);
            let actual = disk.search(query, 5);
            assert_eq!(actual.iter().map(|r| &r.document_id).collect::<Vec<_>>(),
                       expected.iter().map(|r| &r.document_id).collect::<Vec<_>>(), "query={query}");
            assert_eq!(actual.len(), expected.len());
            for (left, right) in actual.iter().zip(expected.iter()) {
                assert!((left.score - right.score).abs() < 1e-9, "query={query}, id={}", left.document_id);
            }
        }
        drop(disk);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn artifact_is_reused_for_unchanged_source() {
        let root = std::env::temp_dir().join(format!("crai-disk-bm25-reuse-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let source = root.join("chunks.jsonl");
        fs::write(&source, "{\"chunk_id\":\"one\",\"content\":\"Rust ownership lifetime\"}\n").unwrap();
        let first = DiskBm25Index::build_for_chunks(&source).unwrap();
        let path = first.artifact_path().to_path_buf();
        drop(first);
        let second = DiskBm25Index::build_for_chunks(&source).unwrap();
        assert_eq!(second.artifact_path(), path);
        drop(second);
        fs::remove_dir_all(root).unwrap();
    }
}
