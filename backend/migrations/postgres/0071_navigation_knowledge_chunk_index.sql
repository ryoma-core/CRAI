-- Compact lexical candidate index for immutable Knowledge Item artifacts.
-- Chunk bodies remain in generation files; PostgreSQL stores only term locators.
CREATE TABLE IF NOT EXISTS agent.navigation_knowledge_chunk_terms (
    generation_id TEXT NOT NULL,
    document_id TEXT NOT NULL,
    chunk_index BIGINT NOT NULL CHECK (chunk_index >= 0),
    term TEXT NOT NULL,
    PRIMARY KEY (generation_id, document_id, chunk_index, term)
);
CREATE INDEX IF NOT EXISTS idx_pg_navigation_chunk_terms_lookup
    ON agent.navigation_knowledge_chunk_terms(term, generation_id, document_id, chunk_index);
CREATE TABLE IF NOT EXISTS agent.navigation_generation_chunk_index_state (
    generation_id TEXT PRIMARY KEY,
    chunk_count BIGINT NOT NULL CHECK (chunk_count >= 0),
    indexed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.navigation_knowledge_chunk_terms;
CREATE TRIGGER crai_domain_write_state_guard
    BEFORE INSERT OR UPDATE OR DELETE ON agent.navigation_knowledge_chunk_terms
    FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.navigation_knowledge_chunk_terms;
CREATE TRIGGER crai_domain_truncate_guard
    BEFORE TRUNCATE ON agent.navigation_knowledge_chunk_terms
    FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.navigation_generation_chunk_index_state;
CREATE TRIGGER crai_domain_write_state_guard
    BEFORE INSERT OR UPDATE OR DELETE ON agent.navigation_generation_chunk_index_state
    FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state();
DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.navigation_generation_chunk_index_state;
CREATE TRIGGER crai_domain_truncate_guard
    BEFORE TRUNCATE ON agent.navigation_generation_chunk_index_state
    FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state();
