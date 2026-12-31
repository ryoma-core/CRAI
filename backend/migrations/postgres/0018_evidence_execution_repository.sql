CREATE TABLE IF NOT EXISTS evidence.query_executions (
 id TEXT PRIMARY KEY, parent_execution_id TEXT, schema_version TEXT NOT NULL,
 query_text TEXT NOT NULL, normalized_query TEXT NOT NULL, planner_version TEXT NOT NULL,
 normalizer_version TEXT NOT NULL DEFAULT 'whitespace-v1', decomposed BOOLEAN NOT NULL DEFAULT FALSE,
 planned_queries_json JSONB NOT NULL, project_id TEXT, status TEXT NOT NULL DEFAULT 'planned',
 outcome_json JSONB, message_id TEXT REFERENCES user_domain.messages(id) ON DELETE SET NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(), completed_at TIMESTAMPTZ,
 retrieval_started_at TIMESTAMPTZ, retrieval_completed_at TIMESTAMPTZ,
 generation_started_at TIMESTAMPTZ, generation_completed_at TIMESTAMPTZ,
 review_completed_at TIMESTAMPTZ, backend_instance_id TEXT, owner_instance_id TEXT,
 owner_fencing_token BIGINT NOT NULL DEFAULT 0, lease_expires_at TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS idx_pg_query_executions_created ON evidence.query_executions(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_pg_query_executions_message ON evidence.query_executions(message_id);
CREATE INDEX IF NOT EXISTS idx_pg_query_executions_project ON evidence.query_executions(project_id,created_at DESC);
CREATE INDEX IF NOT EXISTS idx_pg_query_executions_parent ON evidence.query_executions(parent_execution_id,created_at DESC);
CREATE INDEX IF NOT EXISTS idx_pg_query_executions_lease ON evidence.query_executions(status,lease_expires_at);
CREATE TABLE IF NOT EXISTS evidence.retrieval_runs (
 id TEXT PRIMARY KEY, parent_execution_id TEXT,
 query_execution_id TEXT NOT NULL REFERENCES evidence.query_executions(id) ON DELETE CASCADE,
 schema_version TEXT NOT NULL, generation_id TEXT, strategy TEXT NOT NULL, top_k INTEGER NOT NULL,
 status TEXT NOT NULL DEFAULT 'completed', metadata_json JSONB NOT NULL,
 message_id TEXT REFERENCES user_domain.messages(id) ON DELETE SET NULL,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_retrieval_runs_created ON evidence.retrieval_runs(created_at DESC);
CREATE INDEX IF NOT EXISTS idx_pg_retrieval_runs_execution ON evidence.retrieval_runs(query_execution_id,created_at);
CREATE INDEX IF NOT EXISTS idx_pg_retrieval_runs_message ON evidence.retrieval_runs(message_id);
CREATE INDEX IF NOT EXISTS idx_pg_retrieval_runs_generation ON evidence.retrieval_runs(generation_id);
CREATE INDEX IF NOT EXISTS idx_pg_retrieval_runs_parent ON evidence.retrieval_runs(parent_execution_id,created_at DESC);
CREATE TABLE IF NOT EXISTS evidence.retrieval_channel_hits (
 id BIGINT PRIMARY KEY, retrieval_run_id TEXT NOT NULL REFERENCES evidence.retrieval_runs(id) ON DELETE CASCADE,
 query_index INTEGER NOT NULL, channel TEXT NOT NULL, chunk_id TEXT NOT NULL, rank INTEGER NOT NULL,
 score DOUBLE PRECISION, distance DOUBLE PRECISION,
 UNIQUE(retrieval_run_id,query_index,channel,chunk_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_retrieval_channel_hits_run ON evidence.retrieval_channel_hits(retrieval_run_id,query_index,channel,rank);
CREATE TABLE IF NOT EXISTS evidence.retrieval_fallbacks (
 id BIGINT PRIMARY KEY, retrieval_run_id TEXT NOT NULL REFERENCES evidence.retrieval_runs(id) ON DELETE CASCADE,
 reason TEXT NOT NULL, created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_retrieval_fallbacks_run ON evidence.retrieval_fallbacks(retrieval_run_id,created_at,id);
