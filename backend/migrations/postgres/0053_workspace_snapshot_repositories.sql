-- PostgreSQL repositories for project metadata, workspace scans and content-addressed snapshots.
CREATE TABLE IF NOT EXISTS agent.projects (
 id TEXT PRIMARY KEY,
 name TEXT NOT NULL,
 description TEXT,
 root_path TEXT,
 created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_projects_updated ON agent.projects(updated_at DESC);

CREATE TABLE IF NOT EXISTS agent.snapshots (
 id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 name TEXT NOT NULL,
 description TEXT,
 root_path TEXT NOT NULL,
 created_at_unix BIGINT NOT NULL,
 file_count BIGINT NOT NULL CHECK(file_count>=0),
 total_bytes BIGINT NOT NULL CHECK(total_bytes>=0),
 manifest_sha256 TEXT NOT NULL CHECK(length(manifest_sha256)=64),
 manifest_json JSONB NOT NULL,
 status TEXT NOT NULL CHECK(status IN ('complete','failed','staging'))
);
CREATE INDEX IF NOT EXISTS idx_pg_snapshots_project_created
 ON agent.snapshots(project_id,created_at_unix DESC,id);
CREATE TABLE IF NOT EXISTS agent.snapshot_blobs (
 sha256 TEXT PRIMARY KEY CHECK(length(sha256)=64),
 size_bytes BIGINT NOT NULL CHECK(size_bytes>=0)
);
CREATE TABLE IF NOT EXISTS agent.snapshot_files (
 snapshot_id TEXT NOT NULL REFERENCES agent.snapshots(id) ON DELETE CASCADE,
 path TEXT NOT NULL,
 size_bytes BIGINT NOT NULL CHECK(size_bytes>=0),
 modified_unix BIGINT,
 blob_sha256 TEXT NOT NULL REFERENCES agent.snapshot_blobs(sha256) ON DELETE RESTRICT,
 PRIMARY KEY(snapshot_id,path)
);
CREATE INDEX IF NOT EXISTS idx_pg_snapshot_files_blob ON agent.snapshot_files(blob_sha256);

CREATE TABLE IF NOT EXISTS agent.workspace_scan_runs (
 id TEXT PRIMARY KEY,
 project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 root_path TEXT NOT NULL,
 scanned_at_unix BIGINT NOT NULL,
 total_files BIGINT NOT NULL CHECK(total_files>=0),
 total_bytes BIGINT NOT NULL CHECK(total_bytes>=0),
 hashed_files BIGINT NOT NULL CHECK(hashed_files>=0),
 skipped_hash_files BIGINT NOT NULL CHECK(skipped_hash_files>=0),
 scan_errors BIGINT NOT NULL CHECK(scan_errors>=0),
 truncated BOOLEAN NOT NULL DEFAULT FALSE,
 persistence_status TEXT NOT NULL CHECK(persistence_status IN ('staging','complete','failed'))
);
CREATE INDEX IF NOT EXISTS idx_pg_workspace_scan_latest
 ON agent.workspace_scan_runs(project_id,root_path,scanned_at_unix DESC,id);
CREATE TABLE IF NOT EXISTS agent.workspace_files (
 scan_id TEXT NOT NULL REFERENCES agent.workspace_scan_runs(id) ON DELETE CASCADE,
 path TEXT NOT NULL,
 extension TEXT,
 language TEXT,
 size_bytes BIGINT NOT NULL CHECK(size_bytes>=0),
 modified_unix BIGINT,
 sha256 TEXT,
 hash_skipped BOOLEAN NOT NULL DEFAULT TRUE,
 PRIMARY KEY(scan_id,path)
);
CREATE INDEX IF NOT EXISTS idx_pg_workspace_files_language ON agent.workspace_files(scan_id,language,path);
CREATE TABLE IF NOT EXISTS agent.workspace_semantic_files (
 scan_id TEXT NOT NULL REFERENCES agent.workspace_scan_runs(id) ON DELETE CASCADE,
 path TEXT NOT NULL,
 language TEXT NOT NULL,
 analysis_json JSONB,
 analysis_error TEXT,
 PRIMARY KEY(scan_id,path)
);

DO $$ DECLARE t TEXT; BEGIN
 FOREACH t IN ARRAY ARRAY[
  'projects','snapshots','snapshot_blobs','snapshot_files',
  'workspace_scan_runs','workspace_files','workspace_semantic_files'
 ] LOOP
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',t);
  EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',t);
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',t);
  EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',t);
 END LOOP;
END $$;
