-- Durable inter-role messaging and evidence attestations.
CREATE TABLE IF NOT EXISTS agent.agent_inter_messages (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    task_id TEXT NOT NULL REFERENCES agent.project_tasks(id) ON DELETE CASCADE,
    dispatch_id TEXT NOT NULL REFERENCES agent.agent_task_dispatches(id) ON DELETE CASCADE,
    lease_epoch BIGINT NOT NULL CHECK(lease_epoch >= 1),
    sequence BIGINT NOT NULL CHECK(sequence >= 1),
    sender_role TEXT NOT NULL CHECK(sender_role IN ('Architect','Developer','Reviewer','Tester')),
    recipient_role TEXT NOT NULL CHECK(recipient_role IN ('Architect','Developer','Reviewer','Tester')),
    message_type TEXT NOT NULL CHECK(message_type IN ('request','response','finding','decision','handoff','status')),
    body TEXT NOT NULL,
    evidence_refs_json JSONB NOT NULL DEFAULT '[]'::jsonb,
    created_at_unix BIGINT NOT NULL,
    UNIQUE(run_id,task_id,sequence)
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_inter_messages_task_sequence
    ON agent.agent_inter_messages(project_id,run_id,task_id,sequence);
CREATE INDEX IF NOT EXISTS idx_pg_agent_inter_messages_recipient
    ON agent.agent_inter_messages(project_id,run_id,recipient_role,created_at_unix DESC);

CREATE TABLE IF NOT EXISTS agent.agent_evidence_attestations (
    attestation_id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL REFERENCES agent.agent_inter_messages(id) ON DELETE CASCADE,
    project_id TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    task_id TEXT NOT NULL REFERENCES agent.project_tasks(id) ON DELETE CASCADE,
    producer_role TEXT NOT NULL CHECK(producer_role IN ('Architect','Developer','Reviewer','Tester')),
    artifact_locator TEXT NOT NULL,
    sha256 TEXT NOT NULL CHECK(length(sha256)=64),
    byte_length BIGINT NOT NULL CHECK(byte_length >= 0),
    verified_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_agent_evidence_attestations_scope
    ON agent.agent_evidence_attestations(project_id,run_id,task_id,producer_role,artifact_locator);

CREATE TABLE IF NOT EXISTS agent.agent_inter_message_cursors (
    run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    task_id TEXT NOT NULL REFERENCES agent.project_tasks(id) ON DELETE CASCADE,
    last_sequence BIGINT NOT NULL CHECK(last_sequence >= 0),
    PRIMARY KEY(run_id,task_id)
);
CREATE TABLE IF NOT EXISTS agent.agent_inter_message_deliveries (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES agent.agent_runs(id) ON DELETE CASCADE,
    task_id TEXT NOT NULL REFERENCES agent.project_tasks(id) ON DELETE CASCADE,
    dispatch_id TEXT NOT NULL REFERENCES agent.agent_task_dispatches(id) ON DELETE CASCADE,
    sender_role TEXT NOT NULL,
    stage TEXT NOT NULL,
    cycle BIGINT NOT NULL CHECK(cycle >= 0),
    status TEXT NOT NULL,
    message_id TEXT REFERENCES agent.agent_inter_messages(id) ON DELETE SET NULL,
    created_at_unix BIGINT NOT NULL,
    UNIQUE(run_id,task_id,dispatch_id,sender_role,stage,cycle,status)
);
