-- Correct lifecycle ownership: Cognitive Memory lifecycle rows reference
-- cognitive_experiences, not Agent execution experiences.
ALTER TABLE agent.cognitive_experience_lifecycle_events
 DROP CONSTRAINT IF EXISTS cognitive_experience_lifecycle_events_experience_id_fkey;
ALTER TABLE agent.cognitive_experience_lifecycle_events
 ADD CONSTRAINT cognitive_experience_lifecycle_events_experience_id_fkey
 FOREIGN KEY(experience_id) REFERENCES agent.cognitive_experiences(id) ON DELETE CASCADE NOT VALID;
ALTER TABLE agent.cognitive_experience_evaluation_cursors
 DROP CONSTRAINT IF EXISTS cognitive_experience_evaluation_cursors_experience_id_fkey;
ALTER TABLE agent.cognitive_experience_evaluation_cursors
 ADD CONSTRAINT cognitive_experience_evaluation_cursors_experience_id_fkey
 FOREIGN KEY(experience_id) REFERENCES agent.cognitive_experiences(id) ON DELETE CASCADE;
