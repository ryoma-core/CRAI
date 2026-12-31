-- First PostgreSQL-owned User-domain repository tables.
-- Existing SQLite data remains authoritative; this migration creates empty targets.
CREATE TABLE IF NOT EXISTS user_domain.conversations (
    id TEXT PRIMARY KEY,
    project_id TEXT,
    title TEXT NOT NULL,
    is_archived BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_conversations_project
    ON user_domain.conversations(project_id);
CREATE INDEX IF NOT EXISTS idx_pg_conversations_archived
    ON user_domain.conversations(is_archived);

CREATE TABLE IF NOT EXISTS user_domain.messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL REFERENCES user_domain.conversations(id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    evidence_envelope_json JSONB,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_messages_conversation
    ON user_domain.messages(conversation_id, created_at, id);

CREATE TABLE IF NOT EXISTS user_domain.attachments (
    id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES user_domain.messages(id) ON DELETE CASCADE,
    filename TEXT NOT NULL,
    file_path TEXT NOT NULL,
    mime_type TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS idx_pg_attachments_message
    ON user_domain.attachments(message_id, created_at, id);
