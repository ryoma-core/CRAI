-- Durable Navigation trace and execution-link records in the Agent domain.
CREATE TABLE IF NOT EXISTS agent.navigation_traces (
    id TEXT PRIMARY KEY,
    query_text TEXT NOT NULL,
    project_id TEXT,
    strategy_json JSONB NOT NULL DEFAULT '{}'::JSONB,
    result_refs_json JSONB NOT NULL DEFAULT '[]'::JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_navigation_traces_project_created
    ON agent.navigation_traces(project_id,created_at DESC);
CREATE TABLE IF NOT EXISTS agent.navigation_query_links (
    trace_id TEXT PRIMARY KEY REFERENCES agent.navigation_traces(id) ON DELETE CASCADE,
    query_execution_id TEXT NOT NULL,
    parent_execution_id TEXT,
    project_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_navigation_query_links_execution
    ON agent.navigation_query_links(query_execution_id);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.navigation_traces;
CREATE TRIGGER crai_domain_write_state_guard
    BEFORE INSERT OR UPDATE OR DELETE ON agent.navigation_traces
    FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.navigation_traces;
CREATE TRIGGER crai_domain_truncate_guard
    BEFORE TRUNCATE ON agent.navigation_traces
    FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.navigation_query_links;
CREATE TRIGGER crai_domain_write_state_guard
    BEFORE INSERT OR UPDATE OR DELETE ON agent.navigation_query_links
    FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.navigation_query_links;
CREATE TRIGGER crai_domain_truncate_guard
    BEFORE TRUNCATE ON agent.navigation_query_links
    FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
