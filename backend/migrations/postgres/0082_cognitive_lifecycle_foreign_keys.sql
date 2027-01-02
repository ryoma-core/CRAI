-- Cognitive Memory lifecycle rows belong to agent.cognitive_experiences.
-- Migration 0061 originally referenced agent.agent_experiences, while the
-- PostgreSQL lifecycle worker and the Cognitive Memory repository operate on
-- agent.cognitive_experiences. Refuse to repoint the constraints if existing
-- lifecycle records would become orphaned.
DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM agent.cognitive_experience_lifecycle_events event
        LEFT JOIN agent.cognitive_experiences experience ON experience.id = event.experience_id
        WHERE experience.id IS NULL
    ) THEN
        RAISE EXCEPTION
            'Cognitive lifecycle migration blocked: lifecycle events reference IDs absent from agent.cognitive_experiences; reconcile legacy identities before retrying';
    END IF;

    IF EXISTS (
        SELECT 1
        FROM agent.cognitive_experience_evaluation_cursors cursor
        LEFT JOIN agent.cognitive_experiences experience ON experience.id = cursor.experience_id
        WHERE experience.id IS NULL
    ) THEN
        RAISE EXCEPTION
            'Cognitive lifecycle migration blocked: evaluation cursors reference IDs absent from agent.cognitive_experiences; reconcile legacy identities before retrying';
    END IF;
END $$;

ALTER TABLE agent.cognitive_experience_lifecycle_events
    DROP CONSTRAINT IF EXISTS cognitive_experience_lifecycle_events_experience_id_fkey;
ALTER TABLE agent.cognitive_experience_lifecycle_events
    ADD CONSTRAINT cognitive_experience_lifecycle_events_experience_id_fkey
    FOREIGN KEY (experience_id)
    REFERENCES agent.cognitive_experiences(id)
    ON DELETE CASCADE;

ALTER TABLE agent.cognitive_experience_evaluation_cursors
    DROP CONSTRAINT IF EXISTS cognitive_experience_evaluation_cursors_experience_id_fkey;
ALTER TABLE agent.cognitive_experience_evaluation_cursors
    ADD CONSTRAINT cognitive_experience_evaluation_cursors_experience_id_fkey
    FOREIGN KEY (experience_id)
    REFERENCES agent.cognitive_experiences(id)
    ON DELETE CASCADE;

CREATE INDEX IF NOT EXISTS idx_pg_cognitive_experience_lifecycle_latest
    ON agent.cognitive_experience_lifecycle_events(experience_id, created_at_unix DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_pg_cognitive_experience_evaluation_due
    ON agent.cognitive_experience_evaluation_cursors(last_evaluated_at_unix);
