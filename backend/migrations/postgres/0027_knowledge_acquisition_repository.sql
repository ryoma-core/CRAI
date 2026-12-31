-- Knowledge acquisition and evidence metadata repository foundation.
CREATE TABLE IF NOT EXISTS knowledge.research_requests (
 id TEXT PRIMARY KEY,query TEXT NOT NULL,scope_json JSONB,status TEXT NOT NULL DEFAULT 'pending'
 CHECK(status IN ('pending','searching','completed','failed','cancelled')),
 error TEXT,created_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_research_status ON knowledge.research_requests(status,updated_at_unix DESC);
CREATE TABLE IF NOT EXISTS knowledge.research_candidates (
 id TEXT PRIMARY KEY,research_request_id TEXT REFERENCES knowledge.research_requests(id) ON DELETE SET NULL,
 title TEXT NOT NULL,canonical_url TEXT NOT NULL,domain TEXT NOT NULL,snippet TEXT,search_engine TEXT,
 published_at TEXT,relevance_score BIGINT NOT NULL DEFAULT 0,
 status TEXT NOT NULL DEFAULT 'discovered' CHECK(status IN ('discovered','selected','rejected','acquired')),
 created_at_unix BIGINT NOT NULL,UNIQUE(research_request_id,canonical_url)
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_candidates_request ON knowledge.research_candidates(research_request_id,relevance_score DESC);
CREATE TABLE IF NOT EXISTS knowledge.sources (
 id TEXT PRIMARY KEY,canonical_url TEXT NOT NULL UNIQUE,title TEXT,publisher TEXT,domain TEXT,document_type TEXT,created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_sources_domain ON knowledge.sources(domain);
CREATE TABLE IF NOT EXISTS knowledge.source_versions (
 id TEXT PRIMARY KEY,source_id TEXT NOT NULL REFERENCES knowledge.sources(id) ON DELETE RESTRICT,
 research_request_id TEXT REFERENCES knowledge.research_requests(id) ON DELETE SET NULL,
 predecessor_version_id TEXT REFERENCES knowledge.source_versions(id) ON DELETE RESTRICT,
 version_label TEXT,published_at TEXT,updated_at TEXT,acquired_at_unix BIGINT NOT NULL,
 content_type TEXT,content_sha256 TEXT NOT NULL,archive_relative_path TEXT NOT NULL,
 acquisition_status TEXT NOT NULL CHECK(acquisition_status IN ('complete','partial','failed')),
 UNIQUE(source_id,content_sha256)
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_source_versions_source ON knowledge.source_versions(source_id,acquired_at_unix DESC);
CREATE TABLE IF NOT EXISTS knowledge.artifacts (
 id TEXT PRIMARY KEY,source_version_id TEXT NOT NULL REFERENCES knowledge.source_versions(id) ON DELETE RESTRICT,
 artifact_type TEXT NOT NULL CHECK(artifact_type IN ('extracted_text','structured_knowledge')),
 format TEXT NOT NULL,content TEXT NOT NULL,content_sha256 TEXT NOT NULL,created_at_unix BIGINT NOT NULL,
 UNIQUE(source_version_id,artifact_type,content_sha256)
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_artifacts_version ON knowledge.artifacts(source_version_id,artifact_type);
CREATE TABLE IF NOT EXISTS knowledge.artifact_terms (
 artifact_id TEXT NOT NULL REFERENCES knowledge.artifacts(id) ON DELETE CASCADE,
 section_index BIGINT NOT NULL,term TEXT NOT NULL,term_frequency BIGINT NOT NULL CHECK(term_frequency>0),
 PRIMARY KEY(artifact_id,section_index,term)
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_artifact_terms_term ON knowledge.artifact_terms(term,artifact_id);
CREATE TABLE IF NOT EXISTS knowledge.claims (
 id TEXT PRIMARY KEY,artifact_id TEXT NOT NULL REFERENCES knowledge.artifacts(id) ON DELETE RESTRICT,
 claim_text TEXT NOT NULL,evidence_reference TEXT,
 validation_status TEXT NOT NULL DEFAULT 'unverified' CHECK(validation_status IN ('unverified','verified','conflicted','rejected')),
 validation_notes TEXT,created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_claims_validation ON knowledge.claims(validation_status,created_at_unix DESC);
CREATE TABLE IF NOT EXISTS knowledge.claim_reviews (
 id TEXT PRIMARY KEY,claim_id TEXT NOT NULL REFERENCES knowledge.claims(id) ON DELETE RESTRICT,
 reviewer TEXT NOT NULL,assessment TEXT NOT NULL CHECK(assessment IN ('supported','contradicted','insufficient','conflicted')),
 rationale TEXT NOT NULL,evidence_quote TEXT,created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_claim_reviews_claim ON knowledge.claim_reviews(claim_id,created_at_unix DESC);
CREATE TABLE IF NOT EXISTS knowledge.acquisition_evaluation_datasets (
 id TEXT PRIMARY KEY,name TEXT NOT NULL,version TEXT NOT NULL,fingerprint TEXT NOT NULL,created_at_unix BIGINT NOT NULL,UNIQUE(name,version)
);
CREATE TABLE IF NOT EXISTS knowledge.acquisition_evaluation_cases (
 id TEXT PRIMARY KEY,dataset_id TEXT NOT NULL REFERENCES knowledge.acquisition_evaluation_datasets(id) ON DELETE CASCADE,
 case_key TEXT NOT NULL,section_index BIGINT NOT NULL,expected_quote TEXT NOT NULL,created_at_unix BIGINT NOT NULL,UNIQUE(dataset_id,case_key)
);
CREATE TABLE IF NOT EXISTS knowledge.acquisition_evaluations (
 id TEXT PRIMARY KEY,artifact_id TEXT NOT NULL REFERENCES knowledge.artifacts(id) ON DELETE RESTRICT,
 report_json JSONB NOT NULL,created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_evaluations_artifact ON knowledge.acquisition_evaluations(artifact_id,created_at_unix DESC);
CREATE TABLE IF NOT EXISTS knowledge.refresh_schedules (
 source_id TEXT PRIMARY KEY REFERENCES knowledge.sources(id) ON DELETE CASCADE,
 interval_seconds BIGINT NOT NULL CHECK(interval_seconds BETWEEN 3600 AND 2592000),
 enabled BOOLEAN NOT NULL DEFAULT TRUE,next_refresh_at_unix BIGINT NOT NULL,last_refresh_at_unix BIGINT,
 last_error TEXT,failure_count BIGINT NOT NULL DEFAULT 0 CHECK(failure_count>=0),
 created_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_knowledge_refresh_due ON knowledge.refresh_schedules(enabled,next_refresh_at_unix);
