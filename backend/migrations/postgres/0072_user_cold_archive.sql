-- PostgreSQL-owned Cold Archive catalog.
-- Compressed payloads remain immutable files under CRAI_ARCHIVE_ROOT; PostgreSQL
-- owns catalog metadata, conversation membership and lexical search terms.
CREATE TABLE IF NOT EXISTS user_domain.cold_archives (
    id TEXT PRIMARY KEY,
    format_version BIGINT NOT NULL,
    codec TEXT NOT NULL CHECK (codec = 'zstd'),
    relative_path TEXT NOT NULL UNIQUE,
    archive_sha256 TEXT NOT NULL CHECK (archive_sha256 ~ '^[0-9a-f]{64}$'),
    payload_sha256 TEXT NOT NULL CHECK (payload_sha256 ~ '^[0-9a-f]{64}$'),
    compressed_size_bytes BIGINT NOT NULL CHECK (compressed_size_bytes >= 0),
    uncompressed_size_bytes BIGINT NOT NULL CHECK (uncompressed_size_bytes >= 0),
    record_count BIGINT NOT NULL CHECK (record_count >= 0),
    status TEXT NOT NULL CHECK (status IN ('ready', 'corrupt')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS user_domain.cold_archive_conversations (
    archive_id TEXT NOT NULL REFERENCES user_domain.cold_archives(id) ON DELETE CASCADE,
    conversation_id TEXT NOT NULL,
    title TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    message_count BIGINT NOT NULL CHECK (message_count >= 0),
    restored_at TIMESTAMPTZ,
    is_archived BOOLEAN NOT NULL DEFAULT FALSE,
    PRIMARY KEY (archive_id, conversation_id),
    UNIQUE (conversation_id)
);
CREATE INDEX IF NOT EXISTS idx_pg_cold_archive_conversations_restore
    ON user_domain.cold_archive_conversations(restored_at, updated_at);
CREATE TABLE IF NOT EXISTS user_domain.cold_archive_terms (
    archive_id TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    message_id TEXT NOT NULL,
    term TEXT NOT NULL,
    PRIMARY KEY (archive_id, message_id, term),
    FOREIGN KEY (archive_id, conversation_id)
        REFERENCES user_domain.cold_archive_conversations(archive_id, conversation_id)
        ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_pg_cold_archive_terms_lookup
    ON user_domain.cold_archive_terms(term, archive_id, message_id);
DO $$
DECLARE target TEXT;
BEGIN
    FOREACH target IN ARRAY ARRAY[
        'user_domain.cold_archives',
        'user_domain.cold_archive_conversations',
        'user_domain.cold_archive_terms'
    ] LOOP
        EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON %s', target);
        EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON %s FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()', target);
        EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON %s', target);
        EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON %s FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()', target);
    END LOOP;
END $$;
