-- PostgreSQL repositories for the remaining first-wave domains.
-- Source rows are retained in their owning domain; JSONB is used for bounded
-- structured metadata while searchable/relational keys remain first-class.

CREATE TABLE IF NOT EXISTS agent.cognitive_memory_relations (
 id TEXT PRIMARY KEY,
 source_node_id TEXT NOT NULL REFERENCES agent.cognitive_memory_nodes(id) ON DELETE CASCADE,
 target_node_id TEXT NOT NULL REFERENCES agent.cognitive_memory_nodes(id) ON DELETE CASCADE,
 relation_kind TEXT NOT NULL CHECK(relation_kind IN ('similar_context','reinforces','contradicts')),
 similarity DOUBLE PRECISION NOT NULL CHECK(similarity BETWEEN 0 AND 1),
 algorithm_version TEXT NOT NULL,
 created_at_unix BIGINT NOT NULL,
 UNIQUE(source_node_id,target_node_id,relation_kind)
);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_relations_source
 ON agent.cognitive_memory_relations(source_node_id,similarity DESC);
CREATE INDEX IF NOT EXISTS idx_pg_cognitive_relations_target
 ON agent.cognitive_memory_relations(target_node_id,similarity DESC);

CREATE TABLE IF NOT EXISTS agent.knowledge_graph_entities (
 id TEXT PRIMARY KEY,entity_type TEXT NOT NULL,canonical_name TEXT NOT NULL,
 canonical_key TEXT NOT NULL,identity_key TEXT NOT NULL UNIQUE,
 aliases_json JSONB NOT NULL DEFAULT '[]'::jsonb,
 created_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_kg_entities_type ON agent.knowledge_graph_entities(entity_type,canonical_key);
CREATE TABLE IF NOT EXISTS agent.knowledge_graph_entity_aliases (
 entity_id TEXT NOT NULL REFERENCES agent.knowledge_graph_entities(id) ON DELETE CASCADE,
 entity_type TEXT NOT NULL,alias TEXT NOT NULL,alias_key TEXT NOT NULL,created_at_unix BIGINT NOT NULL,
 PRIMARY KEY(entity_id,alias_key)
);
CREATE INDEX IF NOT EXISTS idx_pg_kg_alias_lookup ON agent.knowledge_graph_entity_aliases(entity_type,alias_key,entity_id);
CREATE TABLE IF NOT EXISTS agent.knowledge_graph_relations (
 id TEXT PRIMARY KEY,
 subject_entity_id TEXT NOT NULL REFERENCES agent.knowledge_graph_entities(id) ON DELETE RESTRICT,
 predicate TEXT NOT NULL,
 object_entity_id TEXT NOT NULL REFERENCES agent.knowledge_graph_entities(id) ON DELETE RESTRICT,
 source_claim_id TEXT NOT NULL REFERENCES knowledge.claims(id) ON DELETE RESTRICT,
 extraction_confidence DOUBLE PRECISION NOT NULL CHECK(extraction_confidence BETWEEN 0 AND 1),
 confidence DOUBLE PRECISION NOT NULL CHECK(confidence BETWEEN 0 AND 1),
 valid_from_unix BIGINT NOT NULL,valid_to_unix BIGINT,
 observed_at_unix BIGINT NOT NULL,
 UNIQUE(subject_entity_id,predicate,object_entity_id,source_claim_id,valid_from_unix),
 CHECK(valid_to_unix IS NULL OR valid_to_unix>=valid_from_unix)
);
CREATE INDEX IF NOT EXISTS idx_pg_kg_rel_subject ON agent.knowledge_graph_relations(subject_entity_id,valid_from_unix,valid_to_unix);
CREATE INDEX IF NOT EXISTS idx_pg_kg_rel_object ON agent.knowledge_graph_relations(object_entity_id,valid_from_unix,valid_to_unix);
CREATE INDEX IF NOT EXISTS idx_pg_kg_rel_claim ON agent.knowledge_graph_relations(source_claim_id);

CREATE TABLE IF NOT EXISTS agent.asset_research_jobs (
 id TEXT PRIMARY KEY,asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 query TEXT NOT NULL,parent_job_id TEXT REFERENCES agent.asset_research_jobs(id) ON DELETE SET NULL,
 status TEXT NOT NULL CHECK(status IN ('queued','running','cancel_requested','succeeded','failed','cancelled','interrupted')),
 error TEXT,created_at_unix BIGINT NOT NULL,started_at_unix BIGINT,completed_at_unix BIGINT,updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_research_jobs_project ON agent.asset_research_jobs(asset_project_id,created_at_unix DESC,id);
CREATE TABLE IF NOT EXISTS agent.asset_research_sources (
 id TEXT PRIMARY KEY,research_job_id TEXT NOT NULL REFERENCES agent.asset_research_jobs(id) ON DELETE CASCADE,
 provider TEXT NOT NULL,title TEXT NOT NULL,source_url TEXT NOT NULL,excerpt TEXT NOT NULL,license TEXT NOT NULL,
 sha256 TEXT NOT NULL CHECK(length(sha256)=64),retrieved_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_research_sources_job ON agent.asset_research_sources(research_job_id,retrieved_at_unix,id);
CREATE TABLE IF NOT EXISTS agent.asset_research_claims (
 id TEXT PRIMARY KEY,research_job_id TEXT NOT NULL REFERENCES agent.asset_research_jobs(id) ON DELETE CASCADE,
 source_id TEXT NOT NULL REFERENCES agent.asset_research_sources(id) ON DELETE CASCADE,
 source_sha256 TEXT NOT NULL CHECK(length(source_sha256)=64),claim_text TEXT NOT NULL,evidence_quote TEXT NOT NULL,
 normalized_text TEXT NOT NULL,subject TEXT,predicate TEXT,object TEXT,
 structure_status TEXT NOT NULL DEFAULT 'unparsed' CHECK(structure_status IN ('heuristic_svo_v1','unparsed')),
 polarity INTEGER NOT NULL CHECK(polarity IN (-1,1)),extraction_method TEXT NOT NULL,
 validation_status TEXT NOT NULL CHECK(validation_status IN ('unverified','potential_conflict','supported','contradicted','dismissed')),
 created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_research_claims_job ON agent.asset_research_claims(research_job_id,validation_status,created_at_unix,id);
CREATE INDEX IF NOT EXISTS idx_pg_asset_research_claims_conflict ON agent.asset_research_claims(research_job_id,normalized_text,polarity);
CREATE TABLE IF NOT EXISTS agent.asset_research_claim_reviews (
 id TEXT PRIMARY KEY,claim_id TEXT NOT NULL REFERENCES agent.asset_research_claims(id) ON DELETE CASCADE,
 reviewer TEXT NOT NULL,disposition TEXT NOT NULL CHECK(disposition IN ('supported','contradicted','dismissed')),
 rationale TEXT NOT NULL,evidence_sha256 TEXT NOT NULL DEFAULT '' CHECK(length(evidence_sha256) IN (0,64)),created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_research_reviews_claim ON agent.asset_research_claim_reviews(claim_id,created_at_unix,id);
CREATE TABLE IF NOT EXISTS agent.asset_research_claim_relations (
 id TEXT PRIMARY KEY,research_job_id TEXT NOT NULL REFERENCES agent.asset_research_jobs(id) ON DELETE CASCADE,
 left_claim_id TEXT NOT NULL REFERENCES agent.asset_research_claims(id) ON DELETE CASCADE,
 right_claim_id TEXT NOT NULL REFERENCES agent.asset_research_claims(id) ON DELETE CASCADE,
 relation_type TEXT NOT NULL CHECK(relation_type IN ('potential_entailment','potential_contradiction','related')),
 relation_direction TEXT NOT NULL DEFAULT 'undirected' CHECK(relation_direction IN ('undirected','left_entails_right','right_entails_left','mutual')),
 confidence DOUBLE PRECISION NOT NULL CHECK(confidence BETWEEN 0 AND 1),
 analysis_method TEXT NOT NULL,rationale TEXT NOT NULL,created_at_unix BIGINT NOT NULL,
 UNIQUE(left_claim_id,right_claim_id,analysis_method)
);
CREATE INDEX IF NOT EXISTS idx_pg_asset_research_relations_job ON agent.asset_research_claim_relations(research_job_id,relation_type,confidence DESC);
CREATE TABLE IF NOT EXISTS agent.asset_design_briefs (
 id TEXT PRIMARY KEY,research_job_id TEXT NOT NULL UNIQUE REFERENCES agent.asset_research_jobs(id) ON DELETE CASCADE,
 asset_project_id TEXT NOT NULL REFERENCES agent.asset_projects(id) ON DELETE CASCADE,
 content TEXT NOT NULL,status TEXT NOT NULL CHECK(status IN ('draft','approved')),
 content_sha256 TEXT NOT NULL CHECK(length(content_sha256)=64),
 created_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL,approved_at_unix BIGINT
);

CREATE TABLE IF NOT EXISTS agent.engineering_resource_policies (
 project_id TEXT PRIMARY KEY REFERENCES agent.projects(id) ON DELETE CASCADE,
 max_parallelism INTEGER NOT NULL DEFAULT 4 CHECK(max_parallelism BETWEEN 1 AND 4),
 cpu_threshold_percent DOUBLE PRECISION NOT NULL DEFAULT 85 CHECK(cpu_threshold_percent BETWEEN 1 AND 100),
 memory_threshold_percent DOUBLE PRECISION NOT NULL DEFAULT 85 CHECK(memory_threshold_percent BETWEEN 1 AND 100),
 gpu_memory_threshold_percent DOUBLE PRECISION NOT NULL DEFAULT 90 CHECK(gpu_memory_threshold_percent BETWEEN 1 AND 100),
 min_free_memory_mb INTEGER NOT NULL DEFAULT 1024 CHECK(min_free_memory_mb>=128),
 updated_at_unix BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS agent.engineering_resource_samples (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 cpu_percent DOUBLE PRECISION NOT NULL CHECK(cpu_percent BETWEEN 0 AND 100),
 memory_percent DOUBLE PRECISION NOT NULL CHECK(memory_percent BETWEEN 0 AND 100),
 free_memory_mb BIGINT NOT NULL CHECK(free_memory_mb>=0),
 gpu_memory_percent DOUBLE PRECISION,active_jobs INTEGER NOT NULL DEFAULT 0 CHECK(active_jobs>=0),
 metrics_json JSONB NOT NULL DEFAULT '{}'::jsonb,source TEXT NOT NULL,observed_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_engineering_resource_latest ON agent.engineering_resource_samples(project_id,observed_at_unix DESC);
CREATE TABLE IF NOT EXISTS agent.engineering_llm_request_metrics (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 model_id TEXT,request_latency_ms DOUBLE PRECISION,inference_latency_ms DOUBLE PRECISION,
 ttft_ms DOUBLE PRECISION,tokens_per_second DOUBLE PRECISION,completion_tokens BIGINT,
 queue_wait_ms DOUBLE PRECISION,agent_role TEXT,task_id TEXT,dispatch_id TEXT,observed_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_engineering_llm_latest ON agent.engineering_llm_request_metrics(project_id,observed_at_unix DESC);
CREATE TABLE IF NOT EXISTS agent.engineering_observability_events (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 run_id TEXT,task_id TEXT,component TEXT NOT NULL,event_type TEXT NOT NULL,
 severity TEXT NOT NULL CHECK(severity IN ('debug','info','warning','error','critical')),
 duration_ms BIGINT,details_json JSONB NOT NULL DEFAULT '{}'::jsonb,created_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_engineering_events_project_time ON agent.engineering_observability_events(project_id,created_at_unix DESC);
CREATE TABLE IF NOT EXISTS agent.engineering_fault_injection_runs (
 id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES agent.projects(id) ON DELETE CASCADE,
 scenario TEXT NOT NULL,status TEXT NOT NULL CHECK(status IN ('planned','running','passed','failed','cancelled')),
 plan_json JSONB NOT NULL,result_json JSONB NOT NULL DEFAULT '{}'::jsonb,
 created_at_unix BIGINT NOT NULL,updated_at_unix BIGINT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pg_engineering_fault_project ON agent.engineering_fault_injection_runs(project_id,created_at_unix DESC);

DO $$
DECLARE item TEXT;
BEGIN
 FOREACH item IN ARRAY ARRAY[
 'cognitive_memory_relations','knowledge_graph_entities','knowledge_graph_entity_aliases',
 'knowledge_graph_relations','asset_research_jobs','asset_research_sources','asset_research_claims',
 'asset_research_claim_reviews','asset_research_claim_relations','asset_design_briefs',
 'engineering_resource_policies','engineering_resource_samples','engineering_llm_request_metrics',
 'engineering_observability_events','engineering_fault_injection_runs'
 ] LOOP
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_write_state_guard ON agent.%I',item);
  EXECUTE format('CREATE TRIGGER crai_domain_write_state_guard BEFORE INSERT OR UPDATE OR DELETE ON agent.%I FOR EACH ROW EXECUTE FUNCTION runtime.enforce_domain_write_state()',item);
  EXECUTE format('DROP TRIGGER IF EXISTS crai_domain_truncate_guard ON agent.%I',item);
  EXECUTE format('CREATE TRIGGER crai_domain_truncate_guard BEFORE TRUNCATE ON agent.%I FOR EACH STATEMENT EXECUTE FUNCTION runtime.enforce_domain_truncate_state()',item);
 END LOOP;
END $$;
