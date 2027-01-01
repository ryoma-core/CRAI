-- PostgreSQL-backed Navigation source locator catalog.
-- Payloads remain in owning domain tables; this table is a rebuildable projection.
CREATE TABLE IF NOT EXISTS agent.navigation_source_catalog (
    source_kind TEXT NOT NULL,
    namespace TEXT NOT NULL DEFAULT '',
    native_id TEXT NOT NULL,
    project_id TEXT,
    display_label TEXT NOT NULL DEFAULT '',
    metadata_json JSONB NOT NULL DEFAULT '{}'::JSONB,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY(source_kind,namespace,native_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_navigation_catalog_project
    ON agent.navigation_source_catalog(project_id,source_kind,updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_pg_navigation_catalog_kind
    ON agent.navigation_source_catalog(source_kind,updated_at DESC);

-- Migration 0039 runs after the original guard-install migrations, so attach
-- both write guards explicitly to this newly created domain table.
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.navigation_source_catalog;
CREATE TRIGGER crai_domain_write_state_guard
    BEFORE INSERT OR UPDATE OR DELETE ON agent.navigation_source_catalog
    FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();

DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.navigation_source_catalog;
CREATE TRIGGER crai_domain_truncate_guard
    BEFORE TRUNCATE ON agent.navigation_source_catalog
    FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
