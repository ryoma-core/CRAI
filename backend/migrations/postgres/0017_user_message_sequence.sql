-- Preserve the original SQLite insertion order of messages.
-- Existing rows receive a deterministic initial order; the explicit importer
-- replaces it with SQLite rowid order during data migration.
ALTER TABLE user_domain.messages
    ADD COLUMN IF NOT EXISTS sequence_no BIGINT;

WITH ranked AS (
    SELECT id,
           ROW_NUMBER() OVER (
               PARTITION BY conversation_id
               ORDER BY created_at, id
           )::BIGINT AS sequence_no
    FROM user_domain.messages
)
UPDATE user_domain.messages AS message
SET sequence_no = ranked.sequence_no
FROM ranked
WHERE message.id = ranked.id
  AND message.sequence_no IS NULL;

ALTER TABLE user_domain.messages
    ALTER COLUMN sequence_no SET NOT NULL;

CREATE UNIQUE INDEX IF NOT EXISTS uq_pg_messages_conversation_sequence
    ON user_domain.messages(conversation_id, sequence_no);
