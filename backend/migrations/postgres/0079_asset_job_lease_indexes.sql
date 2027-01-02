-- Asset Job lease/admission indexes. These are non-authoritative accelerators;
-- PostgreSQL rows remain the only source of truth for Job lifecycle state.
BEGIN;

CREATE INDEX IF NOT EXISTS idx_pg_asset_jobs_active_lease
    ON agent.asset_jobs(updated_at_unix,id)
    WHERE status='running';

CREATE INDEX IF NOT EXISTS idx_pg_asset_jobs_agent_lease
    ON agent.asset_jobs(agent_id,updated_at_unix,id)
    WHERE status='running';

CREATE INDEX IF NOT EXISTS idx_pg_asset_promotions_agent_status
    ON agent.asset_promotions(agent_id,status,updated_at_unix DESC);

COMMIT;
