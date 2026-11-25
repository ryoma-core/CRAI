use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

pub const ANN_QUERY_SET_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RelevanceLabelStatus {
    Unreviewed,
    Reviewed,
    Disputed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnnQueryCase {
    pub query_id: String,
    pub query: String,
    pub language: String,
    pub domain: String,
    /// "user_observed" or "synthetic". Synthetic examples must never be
    /// represented as real user history.
    pub origin: String,
    #[serde(default)]
    pub relevant_chunk_ids: Vec<String>,
    pub label_status: RelevanceLabelStatus,
    #[serde(default)]
    pub label_rationale: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnnQuerySet {
    pub schema_version: u32,
    pub dataset_id: String,
    pub generation_id: String,
    pub embedding_model_id: String,
    pub dimensions: usize,
    pub k: usize,
    pub cases: Vec<AnnQueryCase>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnnQuerySetExpectation<'a> {
    pub generation_id: &'a str,
    pub embedding_model_id: &'a str,
    pub dimensions: usize,
    pub available_chunk_ids: &'a HashSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnnQuerySetValidation {
    pub query_count: usize,
    pub reviewed_count: usize,
    pub disputed_count: usize,
    pub unreviewed_count: usize,
    pub relevance_ready: bool,
    pub fingerprint_sha256: String,
}

impl AnnQuerySet {
    /// Creates a deterministic, explicitly synthetic starter set. Runtime
    /// Generation/model/dimension values must be supplied by the caller.
    pub fn bootstrap_synthetic(
        generation_id: impl Into<String>,
        embedding_model_id: impl Into<String>,
        dimensions: usize,
        k: usize,
    ) -> Self {
        const STARTER_QUERIES: &[(&str, &str, &str, &str)] = &[
            ("windows-service-001", "Windows Service가 시작되지 않을 때 Service Control Manager 이벤트를 어떻게 분석하지?", "ko", "windows"),
            ("windows-service-002", "Explain the difference between a service process and a service host process.", "en", "windows"),
            ("windows-memory-001", "Windows에서 virtual address space와 physical memory의 관계를 설명해줘", "ko", "windows"),
            ("windows-kernel-001", "What happens during a Windows system call transition?", "en", "windows"),
            ("ad-replication-001", "repadmin /replsummary에서 fails가 증가할 때 확인할 순서는?", "ko", "active_directory"),
            ("ad-dns-001", "Active Directory의 _ldap._tcp SRV 레코드는 DC Locator에서 어떻게 사용돼?", "ko", "active_directory"),
            ("ad-kerberos-001", "Explain the Kerberos TGT and service ticket exchange in an AD domain.", "en", "active_directory"),
            ("ad-gc-001", "Global Catalog가 partial attribute set을 사용하는 이유는?", "ko", "active_directory"),
            ("ad-rmad-001", "Quest RMAD에서 authoritative restore와 non-authoritative restore의 차이는?", "ko", "active_directory"),
            ("entra-hybrid-001", "How does Entra Connect synchronize identities from on-premises Active Directory?", "en", "identity"),
            ("linux-memory-001", "Linux page cache와 buffer cache는 현재 커널에서 어떻게 구분돼?", "ko", "linux"),
            ("linux-oom-001", "How should I investigate a Linux OOM killer event from journalctl and kernel logs?", "en", "linux"),
            ("linux-process-001", "Linux에서 fork와 execve가 프로세스 생성 과정에서 맡는 역할은?", "ko", "linux"),
            ("linux-io-001", "Explain the difference between buffered I/O and direct I/O on Linux.", "en", "linux"),
            ("linux-network-001", "리눅스 TCP 연결이 SYN-SENT에서 멈출 때 확인할 항목은?", "ko", "network"),
            ("rust-ownership-001", "Rust에서 Vec의 소유권과 realloc 동작을 설명해줘", "ko", "rust"),
            ("rust-borrow-001", "Why can a mutable reference not coexist with other active references?", "en", "rust"),
            ("rust-async-001", "Rust async fn이 Future를 반환한다는 말의 의미와 poll 동작은?", "ko", "rust"),
            ("rust-trait-001", "Explain the difference between Send and Sync in Rust.", "en", "rust"),
            ("rust-error-001", "Rust에서 anyhow와 thiserror를 어떤 기준으로 선택해야 해?", "ko", "rust"),
            ("cpp-memory-001", "C++에서 std::unique_ptr와 shared_ptr의 소유권 모델 차이는?", "ko", "cpp"),
            ("cpp-allocator-001", "How do std::vector capacity growth and iterator invalidation work?", "en", "cpp"),
            ("cpp-atomic-001", "C++ memory_order_acquire와 memory_order_release의 동기화 관계는?", "ko", "cpp"),
            ("cpp-abi-001", "Explain C++ name mangling and ABI compatibility across compiler versions.", "en", "cpp"),
            ("cpp-raii-001", "RAII가 예외 안전성과 자원 수명 관리에 주는 이점은?", "ko", "cpp"),
            ("network-tcp-001", "TCP retransmission timeout은 어떤 방식으로 계산되고 조정돼?", "ko", "network"),
            ("network-dns-001", "What is the difference between recursive and iterative DNS resolution?", "en", "network"),
            ("network-tls-001", "TLS 1.3 handshake에서 인증서 검증은 어느 단계에서 수행돼?", "ko", "network"),
            ("network-socket-001", "Windows IOCP와 Linux epoll의 completion/event 모델 차이를 설명해줘", "ko", "network"),
            ("security-auth-001", "How do NTLM relay attacks differ from pass-the-hash?", "en", "security"),
            ("security-token-001", "Windows access token의 SID, privilege, integrity level은 어떻게 사용돼?", "ko", "security"),
            ("security-zero-001", "Explain the principle of least privilege with a Windows service example.", "en", "security"),
            ("graphics-gpu-001", "GPU에서 VRAM과 system RAM 사이의 데이터 이동 비용은 왜 큰가?", "ko", "graphics"),
            ("graphics-shader-001", "What is the difference between a vertex shader and a fragment shader?", "en", "graphics"),
            ("game-engine-001", "게임 엔진에서 ECS의 archetype storage는 어떻게 동작해?", "ko", "game_development"),
            ("game-network-001", "How do client-side prediction and server reconciliation reduce perceived latency?", "en", "game_development"),
            ("database-tx-001", "SQLite WAL mode에서 reader와 writer가 동시에 동작하는 원리는?", "ko", "database"),
            ("database-index-001", "Explain how a B-tree index reduces lookup complexity in a relational database.", "en", "database"),
            ("ambiguous-001", "token이란 무엇이고 시스템 문맥에 따라 어떤 의미로 달라져?", "ko", "ambiguous"),
            ("ambiguous-002", "What does generation mean in an AI knowledge pipeline versus an LLM response?", "en", "ambiguous"),
        ];

        Self {
            schema_version: ANN_QUERY_SET_SCHEMA_VERSION,
            dataset_id: format!("crai-ann-starter-40-{}", uuid::Uuid::new_v4()),
            generation_id: generation_id.into(),
            embedding_model_id: embedding_model_id.into(),
            dimensions,
            k,
            cases: STARTER_QUERIES
                .iter()
                .map(|(id, query, language, domain)| AnnQueryCase {
                    query_id: (*id).into(),
                    query: (*query).into(),
                    language: (*language).into(),
                    domain: (*domain).into(),
                    origin: "synthetic".into(),
                    relevant_chunk_ids: Vec::new(),
                    label_status: RelevanceLabelStatus::Unreviewed,
                    label_rationale: None,
                })
                .collect(),
        }
    }

    /// Persists a validated Query Set as a new immutable JSON artifact.
    /// Existing files are never overwritten.
    pub fn write_new_atomic(
        &self,
        path: &std::path::Path,
        expected: &AnnQuerySetExpectation<'_>,
    ) -> Result<AnnQuerySetValidation, String> {
        let validation = self.validate(expected)?;
        let parent = path
            .parent()
            .ok_or_else(|| "Query Set path has no parent".to_string())?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Query Set directory creation failed: {error}"))?;
        let temp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let result = (|| {
            let bytes = serde_json::to_vec_pretty(self)
                .map_err(|error| format!("Query Set serialization failed: {error}"))?;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|error| format!("Query Set temp creation failed: {error}"))?;
            use std::io::Write;
            file.write_all(&bytes)
                .map_err(|error| format!("Query Set write failed: {error}"))?;
            file.sync_all()
                .map_err(|error| format!("Query Set sync failed: {error}"))?;
            std::fs::hard_link(&temp, path)
                .map_err(|error| format!("Query Set no-clobber publish failed: {error}"))?;
            std::fs::remove_file(&temp)
                .map_err(|error| format!("Query Set temp cleanup failed: {error}"))?;
            Ok::<(), String>(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result?;
        Ok(validation)
    }

    /// Loads a Query Set and validates its provenance and labels before use.
    pub fn load_validated(
        path: &std::path::Path,
        expected: &AnnQuerySetExpectation<'_>,
    ) -> Result<(Self, AnnQuerySetValidation), String> {
        let bytes =
            std::fs::read(path).map_err(|error| format!("Query Set read failed: {error}"))?;
        let dataset: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Query Set parse failed: {error}"))?;
        let validation = dataset.validate(expected)?;
        Ok((dataset, validation))
    }

    pub fn validate(
        &self,
        expected: &AnnQuerySetExpectation<'_>,
    ) -> Result<AnnQuerySetValidation, String> {
        if self.schema_version != ANN_QUERY_SET_SCHEMA_VERSION {
            return Err(format!(
                "ANN Query Set schema mismatch: expected {}, got {}",
                ANN_QUERY_SET_SCHEMA_VERSION, self.schema_version
            ));
        }
        if self.dataset_id.trim().is_empty()
            || self.generation_id.trim().is_empty()
            || self.embedding_model_id.trim().is_empty()
        {
            return Err("ANN Query Set identity fields cannot be empty".into());
        }
        if self.generation_id != expected.generation_id {
            return Err("ANN Query Set Generation ID mismatch".into());
        }
        if self.embedding_model_id != expected.embedding_model_id {
            return Err("ANN Query Set Embedding Model ID mismatch".into());
        }
        if self.dimensions == 0 || self.dimensions != expected.dimensions {
            return Err("ANN Query Set embedding dimension mismatch".into());
        }
        if self.k == 0 || self.cases.is_empty() {
            return Err("ANN Query Set requires k > 0 and at least one query".into());
        }

        let mut seen_queries = HashSet::with_capacity(self.cases.len());
        let mut reviewed_count = 0;
        let mut disputed_count = 0;
        let mut unreviewed_count = 0;

        for case in &self.cases {
            if case.query_id.trim().is_empty() || !seen_queries.insert(case.query_id.as_str()) {
                return Err(format!(
                    "ANN Query Set contains an empty or duplicate query ID: '{}'",
                    case.query_id
                ));
            }
            if case.query.trim().is_empty()
                || case.language.trim().is_empty()
                || case.domain.trim().is_empty()
            {
                return Err(format!(
                    "ANN Query Set case '{}' has empty query metadata",
                    case.query_id
                ));
            }
            if case.origin != "user_observed"
                && case.origin != "synthetic"
                && case.origin != "corpus_curated"
            {
                return Err(format!(
                    "ANN Query Set case '{}' has unsupported origin '{}'",
                    case.query_id, case.origin
                ));
            }

            let mut seen_labels = HashSet::new();
            for chunk_id in &case.relevant_chunk_ids {
                if chunk_id.trim().is_empty() || !seen_labels.insert(chunk_id.as_str()) {
                    return Err(format!(
                        "ANN Query Set case '{}' has an empty or duplicate relevance label",
                        case.query_id
                    ));
                }
                if !expected.available_chunk_ids.contains(chunk_id) {
                    return Err(format!(
                        "ANN Query Set case '{}' references unknown Chunk ID '{}'",
                        case.query_id, chunk_id
                    ));
                }
            }

            match case.label_status {
                RelevanceLabelStatus::Unreviewed => {
                    unreviewed_count += 1;
                    if !case.relevant_chunk_ids.is_empty() {
                        return Err(format!(
                            "Unreviewed case '{}' cannot contain relevance labels",
                            case.query_id
                        ));
                    }
                }
                RelevanceLabelStatus::Reviewed => {
                    reviewed_count += 1;
                    if case.relevant_chunk_ids.is_empty()
                        || case
                            .label_rationale
                            .as_deref()
                            .unwrap_or("")
                            .trim()
                            .is_empty()
                    {
                        return Err(format!(
                            "Reviewed case '{}' requires relevant Chunk IDs and a rationale",
                            case.query_id
                        ));
                    }
                }
                RelevanceLabelStatus::Disputed => disputed_count += 1,
            }
        }

        let canonical = serde_json::to_vec(self)
            .map_err(|error| format!("ANN Query Set fingerprint serialization failed: {error}"))?;
        let fingerprint_sha256 = hex::encode(Sha256::digest(canonical));

        Ok(AnnQuerySetValidation {
            query_count: self.cases.len(),
            reviewed_count,
            disputed_count,
            unreviewed_count,
            relevance_ready: reviewed_count > 0 && disputed_count == 0 && unreviewed_count == 0,
            fingerprint_sha256,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expected() -> HashSet<String> {
        HashSet::from(["chunk-a".to_string(), "chunk-b".to_string()])
    }

    fn case(status: RelevanceLabelStatus) -> AnnQueryCase {
        AnnQueryCase {
            query_id: "q1".into(),
            query: "Rust ownership and borrowing".into(),
            language: "en".into(),
            domain: "rust".into(),
            origin: "synthetic".into(),
            relevant_chunk_ids: Vec::new(),
            label_status: status,
            label_rationale: None,
        }
    }

    fn dataset(case: AnnQueryCase) -> AnnQuerySet {
        AnnQuerySet {
            schema_version: ANN_QUERY_SET_SCHEMA_VERSION,
            dataset_id: "bootstrap-v1".into(),
            generation_id: "gen-1".into(),
            embedding_model_id: "embed-v1".into(),
            dimensions: 3,
            k: 10,
            cases: vec![case],
        }
    }

    #[test]
    fn synthetic_starter_contains_forty_unreviewed_queries() {
        let dataset = AnnQuerySet::bootstrap_synthetic("gen", "model", 3, 10);
        assert_eq!(dataset.cases.len(), 40);
        assert!(dataset.cases.iter().all(|case| {
            case.origin == "synthetic"
                && case.label_status == RelevanceLabelStatus::Unreviewed
                && case.relevant_chunk_ids.is_empty()
        }));
    }

    #[test]
    fn accepts_curator_authored_corpus_cases_as_a_distinct_origin() {
        let chunks = expected();
        let mut curated = case(RelevanceLabelStatus::Reviewed);
        curated.origin = "corpus_curated".into();
        curated.relevant_chunk_ids = vec!["chunk-a".into()];
        curated.label_rationale =
            Some("The active corpus chunk contains the exact implementation details.".into());
        let validation = dataset(curated)
            .validate(&AnnQuerySetExpectation {
                generation_id: "gen-1",
                embedding_model_id: "embed-v1",
                dimensions: 3,
                available_chunk_ids: &chunks,
            })
            .unwrap();
        assert_eq!(validation.reviewed_count, 1);
        assert!(validation.relevance_ready);
    }

    #[test]
    fn accepts_unlabeled_bootstrap_query_set_without_claiming_relevance_quality() {
        let chunks = expected();
        let result = dataset(case(RelevanceLabelStatus::Unreviewed))
            .validate(&AnnQuerySetExpectation {
                generation_id: "gen-1",
                embedding_model_id: "embed-v1",
                dimensions: 3,
                available_chunk_ids: &chunks,
            })
            .unwrap();
        assert_eq!(result.query_count, 1);
        assert_eq!(result.unreviewed_count, 1);
        assert!(!result.relevance_ready);
        assert_eq!(result.fingerprint_sha256.len(), 64);
    }

    #[test]
    fn reviewed_labels_require_existing_chunk_ids_and_rationale() {
        let chunks = expected();
        let mut reviewed = case(RelevanceLabelStatus::Reviewed);
        reviewed.relevant_chunk_ids = vec!["chunk-a".into()];
        reviewed.label_rationale = Some("Contains the ownership rule".into());
        assert!(dataset(reviewed.clone())
            .validate(&AnnQuerySetExpectation {
                generation_id: "gen-1",
                embedding_model_id: "embed-v1",
                dimensions: 3,
                available_chunk_ids: &chunks,
            })
            .is_ok());

        reviewed.relevant_chunk_ids = vec!["missing-chunk".into()];
        assert!(dataset(reviewed)
            .validate(&AnnQuerySetExpectation {
                generation_id: "gen-1",
                embedding_model_id: "embed-v1",
                dimensions: 3,
                available_chunk_ids: &chunks,
            })
            .is_err());
    }

    #[test]
    fn rejects_duplicate_query_ids_and_generation_or_model_mismatch() {
        let chunks = expected();
        let mut duplicate = dataset(case(RelevanceLabelStatus::Unreviewed));
        duplicate.cases.push(duplicate.cases[0].clone());
        assert!(duplicate
            .validate(&AnnQuerySetExpectation {
                generation_id: "gen-1",
                embedding_model_id: "embed-v1",
                dimensions: 3,
                available_chunk_ids: &chunks,
            })
            .is_err());

        let valid = dataset(case(RelevanceLabelStatus::Unreviewed));
        assert!(valid
            .validate(&AnnQuerySetExpectation {
                generation_id: "old-gen",
                embedding_model_id: "embed-v1",
                dimensions: 3,
                available_chunk_ids: &chunks,
            })
            .is_err());
        assert!(valid
            .validate(&AnnQuerySetExpectation {
                generation_id: "gen-1",
                embedding_model_id: "other-model",
                dimensions: 3,
                available_chunk_ids: &chunks,
            })
            .is_err());
    }
}
