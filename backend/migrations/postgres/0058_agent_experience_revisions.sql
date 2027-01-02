CREATE TABLE IF NOT EXISTS agent.agent_experience_revisions (
    project_id TEXT PRIMARY KEY,
    revision BIGINT NOT NULL DEFAULT 0 CHECK (revision >= 0)
);
INSERT INTO agent.agent_experience_revisions(project_id,revision)
SELECT project_id,1 FROM agent.agent_experiences GROUP BY project_id
ON CONFLICT(project_id) DO NOTHING;
INSERT INTO agent.agent_experience_revisions(project_id,revision)
SELECT project_id,1 FROM agent.agent_experience_consolidations
ON CONFLICT(project_id) DO NOTHING;

CREATE OR REPLACE FUNCTION agent.bump_experience_revision() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE target_project TEXT;
BEGIN
    target_project := CASE WHEN TG_OP='DELETE' THEN OLD.project_id ELSE NEW.project_id END;
    INSERT INTO agent.agent_experience_revisions(project_id,revision)
    VALUES(target_project,1)
    ON CONFLICT(project_id) DO UPDATE SET revision=agent.agent_experience_revisions.revision+1;
    IF TG_OP='UPDATE' AND OLD.project_id<>NEW.project_id THEN
        INSERT INTO agent.agent_experience_revisions(project_id,revision)
        VALUES(OLD.project_id,1)
        ON CONFLICT(project_id) DO UPDATE SET revision=agent.agent_experience_revisions.revision+1;
    END IF;
    IF TG_OP='DELETE' THEN RETURN OLD; END IF;
    RETURN NEW;
END $$;
DROP TRIGGER IF EXISTS trg_agent_experience_revision_insert ON agent.agent_experiences;
CREATE TRIGGER trg_agent_experience_revision_insert AFTER INSERT ON agent.agent_experiences
FOR EACH ROW EXECUTE FUNCTION agent.bump_experience_revision();
DROP TRIGGER IF EXISTS trg_agent_experience_revision_update ON agent.agent_experiences;
CREATE TRIGGER trg_agent_experience_revision_update AFTER UPDATE ON agent.agent_experiences
FOR EACH ROW EXECUTE FUNCTION agent.bump_experience_revision();
DROP TRIGGER IF EXISTS trg_agent_experience_revision_delete ON agent.agent_experiences;
CREATE TRIGGER trg_agent_experience_revision_delete AFTER DELETE ON agent.agent_experiences
FOR EACH ROW EXECUTE FUNCTION agent.bump_experience_revision();

DO $$
DECLARE item TEXT;
BEGIN
    FOREACH item IN ARRAY ARRAY['agent_experiences','agent_experience_revisions','agent_experience_consolidations','agent_experience_embedding_consolidations']
    LOOP
        EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',item);
        EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',item);
        EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',item);
        EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',item);
    END LOOP;
END $$;
