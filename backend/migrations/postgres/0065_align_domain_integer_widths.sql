-- Align integer widths with the Rust i64 repository models.
ALTER TABLE agent.asset_research_claims
 ALTER COLUMN polarity TYPE BIGINT USING polarity::BIGINT;
ALTER TABLE agent.engineering_resource_policies
 ALTER COLUMN max_parallelism TYPE BIGINT USING max_parallelism::BIGINT;
ALTER TABLE agent.engineering_resource_samples
 ALTER COLUMN active_jobs TYPE BIGINT USING active_jobs::BIGINT;
