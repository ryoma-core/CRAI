CREATE TABLE IF NOT EXISTS agent.asset_pairing_codes (
 code_hash TEXT PRIMARY KEY,
 asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 expires_at_unix BIGINT NOT NULL,
 created_at_unix BIGINT NOT NULL,
 consumed_at_unix BIGINT
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_pairing_project_expiry ON agent.asset_pairing_codes(asset_project_id,expires_at_unix);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.asset_pairing_codes;
CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.asset_pairing_codes FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.asset_pairing_codes;
CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.asset_pairing_codes FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
