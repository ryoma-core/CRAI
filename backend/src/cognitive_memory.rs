use crate::{agent_control, AppState};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row, SqliteConnection};
use std::sync::Arc;
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}

#[derive(Deserialize)]
pub struct UpdateProfile {
    pub personality: Value,
    pub philosophy: Value,
    pub communication: Value,
    pub boundaries: Value,
}

/// Adds the provenance columns required by verified experience promotion.
/// Safe to run on both fresh and existing databases.
async fn ensure_verified_experience_columns(pool: &sqlx::SqlitePool) -> Result<(), sqlx::Error> {
    let table_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='cognitive_experiences')",
    )
    .fetch_one(pool)
    .await?;
    if !table_exists {
        return Ok(());
    }
    let columns = sqlx::query("PRAGMA table_info(cognitive_experiences)")
        .fetch_all(pool)
        .await?;
    let mut existing = columns
        .iter()
        .map(|row| row.get::<String, _>("name").to_ascii_lowercase())
        .collect::<std::collections::HashSet<_>>();

    for (name, definition) in [
        ("source_run_id", "TEXT"),
        ("verification_run_id", "TEXT"),
        ("artifact_path", "TEXT"),
        ("artifact_sha256", "TEXT"),
        ("verifier_identity", "TEXT"),
        ("verified_at_unix", "INTEGER"),
        ("verification_status", "TEXT NOT NULL DEFAULT 'unverified'"),
    ] {
        if existing.insert(name.to_string()) {
            sqlx::query(&format!(
                "ALTER TABLE cognitive_experiences ADD COLUMN {name} {definition}"
            ))
            .execute(pool)
            .await?;
        }
    }

    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_cognitive_experiences_source_run
         ON cognitive_experiences(source_run_id,verification_status)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_cognitive_experiences_verification_run
         ON cognitive_experiences(verification_run_id)",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_cognitive_experiences_consolidation_cursor
         ON cognitive_experiences(created_at DESC,id DESC)",
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Creates the persistent hierarchical memory index. Experience records remain
/// the source of truth; these nodes are a rebuildable projection.
pub async fn initialize(pool: &sqlx::SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS cognitive_memory_nodes (
            id TEXT PRIMARY KEY,
            node_kind TEXT NOT NULL CHECK(node_kind IN ('tier_root','experience')),
            parent_id TEXT,
            source_experience_id TEXT UNIQUE,
            tier TEXT NOT NULL CHECK(tier IN ('working','episodic','semantic','procedural','archival_candidate')),
            category TEXT NOT NULL DEFAULT '',
            confidence REAL NOT NULL DEFAULT 0.5 CHECK(confidence BETWEEN 0 AND 1),
            outcome_class TEXT NOT NULL DEFAULT 'unknown',
            content_json TEXT NOT NULL DEFAULT '{}',
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL,
            FOREIGN KEY(parent_id) REFERENCES cognitive_memory_nodes(id) ON DELETE RESTRICT,
            FOREIGN KEY(source_experience_id) REFERENCES cognitive_experiences(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_cognitive_memory_nodes_tier
            ON cognitive_memory_nodes(tier,node_kind,updated_at_unix DESC);
        CREATE INDEX IF NOT EXISTS idx_cognitive_memory_nodes_parent
            ON cognitive_memory_nodes(parent_id,tier);
        CREATE INDEX IF NOT EXISTS idx_cognitive_memory_nodes_parent_kind_recent
            ON cognitive_memory_nodes(parent_id,node_kind,updated_at_unix DESC,id);
        CREATE TABLE IF NOT EXISTS cognitive_memory_relations (
            id TEXT PRIMARY KEY,
            source_node_id TEXT NOT NULL,
            target_node_id TEXT NOT NULL,
            relation_kind TEXT NOT NULL CHECK(relation_kind IN ('similar_context','reinforces','contradicts')),
            similarity REAL NOT NULL CHECK(similarity BETWEEN 0 AND 1),
            algorithm_version TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(source_node_id,target_node_id,relation_kind),
            FOREIGN KEY(source_node_id) REFERENCES cognitive_memory_nodes(id) ON DELETE CASCADE,
            FOREIGN KEY(target_node_id) REFERENCES cognitive_memory_nodes(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_cognitive_memory_relations_source
            ON cognitive_memory_relations(source_node_id,similarity DESC);
        "#,
    ).execute(pool).await?;

    // Additive migration for trusted experience provenance. The base cognitive_experiences
    // table is created by initialize_agent_schema and may already contain legacy rows.
    // Keep those rows readable while ensuring verified inserts and list/consolidation
    // queries have the columns they require.
    ensure_verified_experience_columns(pool).await?;

    let relation_schema: Option<String> = sqlx::query_scalar(
        "SELECT sql FROM sqlite_master WHERE type='table' AND name='cognitive_memory_relations'",
    )
    .fetch_optional(pool)
    .await?;
    if relation_schema
        .as_deref()
        .is_some_and(|schema| !schema.contains("'contradicts'"))
    {
        let mut tx = pool.begin().await?;
        sqlx::raw_sql(
            r#"
            CREATE TABLE cognitive_memory_relations_v2 (
                id TEXT PRIMARY KEY,
                source_node_id TEXT NOT NULL,
                target_node_id TEXT NOT NULL,
                relation_kind TEXT NOT NULL CHECK(relation_kind IN ('similar_context','reinforces','contradicts')),
                similarity REAL NOT NULL CHECK(similarity BETWEEN 0 AND 1),
                algorithm_version TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL,
                UNIQUE(source_node_id,target_node_id,relation_kind),
                FOREIGN KEY(source_node_id) REFERENCES cognitive_memory_nodes(id) ON DELETE CASCADE,
                FOREIGN KEY(target_node_id) REFERENCES cognitive_memory_nodes(id) ON DELETE CASCADE
            );
            "#,
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO cognitive_memory_relations_v2(
                id,source_node_id,target_node_id,relation_kind,similarity,algorithm_version,created_at_unix
             )
             SELECT id,source_node_id,target_node_id,relation_kind,similarity,algorithm_version,created_at_unix
             FROM cognitive_memory_relations",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query("DROP TABLE cognitive_memory_relations")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "ALTER TABLE cognitive_memory_relations_v2 RENAME TO cognitive_memory_relations",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_cognitive_memory_relations_source
             ON cognitive_memory_relations(source_node_id,similarity DESC)",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
    }
    // The consolidation hot path probes lifecycle state by experience and removes
    // relations from either endpoint. Keep both lookups index-backed after migrations.
    sqlx::query(
        "CREATE INDEX IF NOT EXISTS idx_cognitive_memory_relations_target
         ON cognitive_memory_relations(target_node_id,similarity DESC)",
    )
    .execute(pool)
    .await?;
    let lifecycle_table_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='cognitive_experience_lifecycle_events')",
    )
    .fetch_one(pool)
    .await?;
    if lifecycle_table_exists {
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_cognitive_experience_lifecycle_latest
             ON cognitive_experience_lifecycle_events(experience_id,created_at_unix DESC)",
        )
        .execute(pool)
        .await?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct MemoryConsolidationRequest {
    pub limit: Option<usize>,
    /// Keyset cursor returned by the previous consolidation page.
    pub after_created_at: Option<String>,
    pub after_id: Option<String>,
}

fn validate_consolidation_cursor(
    after_created_at: Option<&str>,
    after_id: Option<&str>,
) -> Result<(), &'static str> {
    match (after_created_at, after_id) {
        (None, None) => Ok(()),
        (Some(created_at), Some(id))
            if !created_at.trim().is_empty()
                && created_at.len() <= 64
                && !id.trim().is_empty()
                && id.len() <= 128 =>
        {
            Ok(())
        }
        (Some(_), Some(_)) => Err("Consolidation cursor values are invalid"),
        _ => Err("Consolidation cursor requires both after_created_at and after_id"),
    }
}

/// Removes projection rows whose source experience is quarantined or missing.
/// Source experiences and lifecycle events remain untouched; foreign-key cascades
/// remove only derived relations that reference the stale projection nodes.
async fn prune_inactive_memory_projection(
    connection: &mut SqliteConnection,
) -> Result<(u64, u64, u64), sqlx::Error> {
    let memories = sqlx::query(
        "DELETE FROM cognitive_memory_nodes
         WHERE node_kind='experience'
           AND (
             source_experience_id IS NULL
             OR NOT EXISTS (
               SELECT 1 FROM cognitive_experiences e
               WHERE e.id=cognitive_memory_nodes.source_experience_id
                 AND COALESCE((
                   SELECT lifecycle.state
                   FROM cognitive_experience_lifecycle_events lifecycle
                   WHERE lifecycle.experience_id=e.id
                   ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
                 ),'quarantined') IN ('active','archived')
             )
           )",
    )
    .execute(&mut *connection)
    .await?
    .rows_affected();
    let categories = sqlx::query(
        "DELETE FROM cognitive_memory_nodes
         WHERE node_kind='tier_root' AND parent_id IS NOT NULL
           AND NOT EXISTS (
             SELECT 1 FROM cognitive_memory_nodes child
             WHERE child.parent_id=cognitive_memory_nodes.id AND child.node_kind='experience'
           )",
    )
    .execute(&mut *connection)
    .await?
    .rows_affected();
    let tiers = sqlx::query(
        "DELETE FROM cognitive_memory_nodes
         WHERE node_kind='tier_root' AND parent_id IS NULL
           AND NOT EXISTS (
             SELECT 1 FROM cognitive_memory_nodes category
             WHERE category.parent_id=cognitive_memory_nodes.id AND category.node_kind='tier_root'
           )",
    )
    .execute(&mut *connection)
    .await?
    .rows_affected();
    Ok((memories, categories, tiers))
}

/// Materializes the current experience hierarchy without promoting unverified
/// success claims into semantic or procedural memory.
pub async fn consolidate_memories(
    State(state): State<Arc<AppState>>,
    Json(request): Json<MemoryConsolidationRequest>,
) -> ApiResult {
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let limit=request.limit.unwrap_or(256).clamp(1,500);
    validate_consolidation_cursor(
        request.after_created_at.as_deref(),
        request.after_id.as_deref(),
    )
    .map_err(|message| err(StatusCode::BAD_REQUEST, message))?;
    let command=MemoryConsolidationCommand{limit,after_created_at:request.after_created_at,after_id:request.after_id};
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Memory repository is unavailable"))?.agent;
        let value=consolidate_memories_postgres(pool,&command).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(value));
    }
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64;
    let task = crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.cognitive_memory".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: "cognitive_memory.consolidate".into(),
        payload: None,
        payload_ref: None,
        status: crate::task_protocol::TaskStatus::Pending,
        created_at_unix_ms,
        deadline_at_unix_ms: created_at_unix_ms.saturating_add(120_000),
        attempt: 1,
        max_attempts: 3,
        lease_owner: None,
        lease_expires_at_unix_ms: None,
        error: None,
        cancel_requested_at_unix_ms: None,
        acknowledged_at_unix_ms: None,
    };
    let ticket = state
        .agent_writer
        .submit_cognitive_memory_consolidate_task(&task, command)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let result = ticket
        .wait()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Cognitive consolidation result is missing",
        )
    })?;
    let value = serde_json::from_str::<Value>(payload)
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(value))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryConsolidationCommand {
    pub limit: usize,
    pub after_created_at: Option<String>,
    pub after_id: Option<String>,
}

pub async fn consolidate_memories_postgres(
    pool:&sqlx::PgPool,
    command:&MemoryConsolidationCommand
)->Result<Value,String>{
    let limit=command.limit.clamp(1,500);
    let mut tx=pool.begin().await.map_err(|e|e.to_string())?;
    let rows=sqlx::query("SELECT experience.id,experience.created_at::text AS created_at,experience.category,experience.situation,experience.decision,experience.rationale,experience.outcome,experience.tags_json,experience.confidence,experience.source_run_id,experience.verification_run_id,experience.artifact_path,experience.artifact_sha256,experience.verifier_identity,experience.verified_at_unix,experience.verification_status,COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) AS lifecycle_state,GREATEST(0,EXTRACT(EPOCH FROM (now()-experience.created_at))/86400.0) AS age_days FROM agent.cognitive_experiences experience LEFT JOIN LATERAL(SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) lifecycle ON true WHERE COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived') AND ($1::timestamptz IS NULL OR experience.created_at<$1::timestamptz OR (experience.created_at=$1::timestamptz AND experience.id<$2)) ORDER BY experience.created_at DESC,experience.id DESC LIMIT $3")
        .bind(command.after_created_at.as_deref()).bind(command.after_id.as_deref()).bind((limit+1) as i64)
        .fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
    let has_more=rows.len()>limit;
    let next_cursor=rows.get(limit.saturating_sub(1)).map(|r|json!({"after_created_at":r.get::<String,_>("created_at"),"after_id":r.get::<String,_>("id")}));
    let rows=rows.into_iter().take(limit).collect::<Vec<_>>();
    let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
    let mut counts=std::collections::BTreeMap::<String,usize>::new();
    let mut processed_ids=Vec::with_capacity(rows.len());
    for row in rows{
        let id:String=row.get("id");let category:String=row.get("category");
        let situation:String=row.get("situation");let decision:String=row.get("decision");
        let rationale:String=row.get("rationale");let outcome:String=row.get("outcome");
        let tags:Value=row.get("tags_json");let confidence=normalize_memory_confidence(row.get("confidence"));
        let source_run_id:Option<String>=row.get("source_run_id");let verification_run_id:Option<String>=row.get("verification_run_id");
        let artifact_path:Option<String>=row.get("artifact_path");let artifact_sha256:String=row.get("artifact_sha256");
        let verifier_identity:String=row.get("verifier_identity");let verified_at_unix:Option<i64>=row.get("verified_at_unix");
        let verification_status:String=row.get("verification_status");let lifecycle_state:String=row.get("lifecycle_state");
        let age_days:f64=row.get("age_days");
        let outcome_class=experience_outcome_class_with_provenance(ExperienceOutcomeProvenance{
            outcome:&outcome,source_run_id:source_run_id.as_deref(),verification_run_id:verification_run_id.as_deref(),
            artifact_path:artifact_path.as_deref(),artifact_sha256:&artifact_sha256,verifier_identity:&verifier_identity,
            verified_at_unix,verification_status:&verification_status
        });
        let tier=memory_tier_for_lifecycle(&lifecycle_state,&category,&tags.to_string(),confidence,outcome_class,age_days);
        let retention_score=memory_retention_score(tier,confidence,outcome_class,age_days);
        let root_id=format!("tier-root:{tier}");
        sqlx::query("INSERT INTO agent.cognitive_memory_nodes(id,node_kind,parent_id,source_experience_id,tier,category,confidence,outcome_class,content_json,created_at_unix,updated_at_unix) VALUES($1,'tier_root',NULL,NULL,$2,'',0.5,'unknown','{}'::jsonb,$3,$3) ON CONFLICT(id) DO NOTHING")
            .bind(&root_id).bind(tier).bind(now).execute(&mut *tx).await.map_err(|e|e.to_string())?;
        let category_key=memory_category_key(&category);let category_node_id=format!("category:{tier}:{category_key}");
        let category_content=json!({"kind":"category_cluster","category":category,"tier":tier,"consolidation":"deterministic_category_partition"});
        sqlx::query("INSERT INTO agent.cognitive_memory_nodes(id,node_kind,parent_id,source_experience_id,tier,category,confidence,outcome_class,content_json,created_at_unix,updated_at_unix) VALUES($1,'tier_root',$2,NULL,$3,$4,0.5,'aggregate',$5,$6,$6) ON CONFLICT(id) DO UPDATE SET tier=EXCLUDED.tier,category=EXCLUDED.category,content_json=EXCLUDED.content_json,updated_at_unix=EXCLUDED.updated_at_unix")
            .bind(&category_node_id).bind(&root_id).bind(tier).bind(&category).bind(&category_content).bind(now)
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        let representation=match tier{
            "procedural"=>json!({"kind":"procedure","preconditions":situation,"steps":decision,"rationale":rationale,"verification":outcome}),
            "semantic"=>json!({"kind":"semantic_fact","concept":category,"statement":decision,"context":situation,"supporting_rationale":rationale}),
            _=>json!({"kind":"episode","situation":situation,"decision":decision,"rationale":rationale,"outcome":outcome})
        };
        let content=json!({"representation":representation,"tags":tags,"lifecycle_state":lifecycle_state,
            "reuse_policy":if lifecycle_state=="archived"{"archived_reference_only"}else{experience_reuse_policy(outcome_class)},
            "consolidation_action":consolidation_action(tier),
            "retention":{"score":retention_score,"age_days":age_days.max(0.0),"algorithm":"confidence_evidence_weighted_exponential_decay_v1",
            "note":"Prioritization metadata only; it does not alter verification provenance or memory tier"}});
        sqlx::query("INSERT INTO agent.cognitive_memory_nodes(id,node_kind,parent_id,source_experience_id,tier,category,confidence,outcome_class,content_json,created_at_unix,updated_at_unix) VALUES($1,'experience',$2,$3,$4,$5,$6,$7,$8,$9,$9) ON CONFLICT(source_experience_id) DO UPDATE SET parent_id=EXCLUDED.parent_id,tier=EXCLUDED.tier,category=EXCLUDED.category,confidence=EXCLUDED.confidence,outcome_class=EXCLUDED.outcome_class,content_json=EXCLUDED.content_json,updated_at_unix=EXCLUDED.updated_at_unix")
            .bind(Uuid::new_v4().to_string()).bind(&category_node_id).bind(&id).bind(tier).bind(&category).bind(confidence.clamp(0.0,1.0)).bind(outcome_class).bind(&content).bind(now)
            .execute(&mut *tx).await.map_err(|e|e.to_string())?;
        processed_ids.push(id);*counts.entry(tier.to_string()).or_default()+=1;
    }
    let pruned_memories=sqlx::query("DELETE FROM agent.cognitive_memory_nodes memory WHERE memory.node_kind='experience' AND (memory.source_experience_id IS NULL OR NOT EXISTS(SELECT 1 FROM agent.cognitive_experiences experience LEFT JOIN LATERAL(SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) lifecycle ON true WHERE experience.id=memory.source_experience_id AND COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived')))")
        .execute(&mut *tx).await.map_err(|e|e.to_string())?.rows_affected() as i64;
    let category_ids=sqlx::query_scalar::<_,String>("SELECT category.id FROM agent.cognitive_memory_nodes category WHERE category.node_kind='tier_root' AND category.parent_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM agent.cognitive_memory_nodes memory WHERE memory.parent_id=category.id AND memory.node_kind='experience')")
        .fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
    let pruned_categories=category_ids.len() as i64;
    for category_id in category_ids{sqlx::query("DELETE FROM agent.cognitive_memory_nodes WHERE id=$1").bind(category_id).execute(&mut *tx).await.map_err(|e|e.to_string())?;}
    let tiers_removed=sqlx::query("DELETE FROM agent.cognitive_memory_nodes root WHERE root.node_kind='tier_root' AND root.parent_id IS NULL AND NOT EXISTS(SELECT 1 FROM agent.cognitive_memory_nodes category WHERE category.parent_id=root.id)")
        .execute(&mut *tx).await.map_err(|e|e.to_string())?.rows_affected();
    let category_stats=sqlx::query("SELECT category.id,COUNT(memory.id)::bigint AS member_count,COALESCE(AVG(memory.confidence),0.5) AS mean_confidence,category.category,category.tier FROM agent.cognitive_memory_nodes category LEFT JOIN agent.cognitive_memory_nodes memory ON memory.parent_id=category.id AND memory.node_kind='experience' WHERE category.node_kind='tier_root' AND category.parent_id IS NOT NULL GROUP BY category.id,category.category,category.tier")
        .fetch_all(&mut *tx).await.map_err(|e|e.to_string())?;
    for row in category_stats{
        let category_id:String=row.get("id");let member_count:i64=row.get("member_count");let mean_confidence:f64=row.get("mean_confidence");
        let category:String=row.get("category");let tier:String=row.get("tier");
        let summary=json!({"kind":"category_cluster","category":category,"tier":tier,"member_count":member_count,"mean_confidence":mean_confidence,"consolidation":"deterministic_category_partition","semantic_embedding_merge":false});
        sqlx::query("UPDATE agent.cognitive_memory_nodes SET confidence=$1,content_json=$2,updated_at_unix=$3 WHERE id=$4 AND node_kind='tier_root'")
            .bind(mean_confidence.clamp(0.0,1.0)).bind(summary).bind(now).bind(category_id).execute(&mut *tx).await.map_err(|e|e.to_string())?;
    }
    let pruned_tiers=tiers_removed as i64;
    tx.commit().await.map_err(|e|e.to_string())?;
    Ok(json!({"consolidated":counts.values().sum::<usize>(),"similarity_pairs_created":0,
        "pruned_projection":{"memories":pruned_memories,"categories":pruned_categories,"tiers":pruned_tiers},
        "similarity_policy":"Similarity edge generation remains a separate PostgreSQL projection worker; no semantic embedding merge is performed.",
        "tiers":counts,"limit":limit,"has_more":has_more,"next_cursor":if has_more{next_cursor}else{None},
        "cursor_order":"created_at DESC,id DESC","storage":"postgresql",
        "promotion_policy":"semantic/procedural tiers require verified-success provenance; other experiences remain episodic or working memory"}))
}

pub async fn consolidate_memories_in_transaction(
    connection: &mut SqliteConnection,
    command: &MemoryConsolidationCommand,
) -> Result<Value, String> {
    let limit = command.limit.clamp(1, 500);
    crate::engineering_intelligence::evaluate_pending_experiences_in_transaction(
        connection,
        limit as i64,
    )
    .await
    .map_err(|error| format!("Cognitive lifecycle evaluation failed: {error}"))?;
    let rows = sqlx::query(
        "SELECT id,created_at,category,situation,decision,rationale,outcome,tags_json,confidence,
                source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,
                verified_at_unix,verification_status,
                COALESCE((
                    SELECT lifecycle.state FROM cognitive_experience_lifecycle_events AS lifecycle
                    WHERE lifecycle.experience_id=cognitive_experiences.id
                    ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
                ),'quarantined') AS lifecycle_state,
                MAX(0.0,julianday('now')-julianday(created_at)) AS age_days
         FROM cognitive_experiences
         WHERE COALESCE((
             SELECT lifecycle.state FROM cognitive_experience_lifecycle_events AS lifecycle
             WHERE lifecycle.experience_id=cognitive_experiences.id
             ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
         ),'quarantined') IN ('active','archived')
           AND (? IS NULL OR created_at < ? OR (created_at = ? AND id < ?))
         ORDER BY created_at DESC,id DESC LIMIT ?",
    )
    .bind(command.after_created_at.as_deref())
    .bind(command.after_created_at.as_deref())
    .bind(command.after_created_at.as_deref())
    .bind(command.after_id.as_deref())
    .bind((limit + 1) as i64)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| format!("Cognitive memory consolidation failed: {error}"))?;
    let (mut pruned_memories, mut pruned_categories, mut pruned_tiers) =
        prune_inactive_memory_projection(connection)
            .await
            .map_err(|error| format!("Cognitive memory consolidation failed: {error}"))?;
    let has_more = rows.len() > limit;
    let next_cursor = rows.get(limit.saturating_sub(1)).map(|row| {
        json!({
            "after_created_at": row.get::<String, _>("created_at"),
            "after_id": row.get::<String, _>("id")
        })
    });
    let rows = rows.into_iter().take(limit).collect::<Vec<_>>();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    let mut similarity_pairs_created = 0usize;
    for (id,category,situation,decision,rationale,outcome,tags,raw_confidence,created_at,source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,verified_at_unix,verification_status,age_days) in rows {
        let confidence=normalize_memory_confidence(raw_confidence);
        let outcome_class = experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
            outcome: &outcome,
            source_run_id:source_run_id.as_deref(),
            verification_run_id:verification_run_id.as_deref(),
            artifact_path:artifact_path.as_deref(),
            artifact_sha256:artifact_sha256.as_str(),
            verifier_identity:verifier_identity.as_str(),
            verified_at_unix,
            verification_status:verification_status.as_str(),
        });
        let lifecycle_state: String = row.get("lifecycle_state");
        let tier = memory_tier_for_lifecycle(
            &lifecycle_state,
            &category,
            &tags,
            confidence,
            outcome_class,
            age_days,
        );
        let retention_score = memory_retention_score(tier, confidence, outcome_class, age_days);
        let root_id = format!("tier-root:{tier}");
        sqlx::query(
            "INSERT OR IGNORE INTO cognitive_memory_nodes(
                id,node_kind,parent_id,source_experience_id,tier,category,confidence,outcome_class,content_json,created_at_unix,updated_at_unix
             ) VALUES(?,'tier_root',NULL,NULL,?,'',0.5,'unknown','{}',?,?)",
        ).bind(&root_id).bind(tier).bind(now).bind(now)
         .execute(&mut *connection).await.map_err(|error| format!("Cognitive memory tier consolidation write failed: {error}"))?;
        let category_key = memory_category_key(&category);
        let category_node_id = format!("category:{tier}:{category_key}");
        let category_content = json!({
            "kind": "category_cluster",
            "category": category,
            "tier": tier,
            "consolidation": "deterministic_category_partition"
        })
        .to_string();
        sqlx::query(
            "INSERT INTO cognitive_memory_nodes(
                id,node_kind,parent_id,source_experience_id,tier,category,confidence,outcome_class,content_json,created_at_unix,updated_at_unix
             ) VALUES(?,'tier_root',?,NULL,?,?,0.5,'aggregate',?,?,?)
             ON CONFLICT(id) DO UPDATE SET
                tier=excluded.tier,category=excluded.category,
                content_json=excluded.content_json,updated_at_unix=excluded.updated_at_unix",
        ).bind(&category_node_id).bind(&root_id).bind(tier).bind(&category)
         .bind(category_content).bind(now).bind(now)
         .execute(&mut *connection).await.map_err(|error| format!("Cognitive memory tier consolidation write failed: {error}"))?;
        let tags_value = serde_json::from_str::<Value>(&tags).unwrap_or(json!([]));
        let representation = match tier {
            "procedural" => json!({
                "kind":"procedure",
                "preconditions":situation,
                "steps":decision,
                "rationale":rationale,
                "verification":outcome
            }),
            "semantic" => json!({
                "kind":"semantic_fact",
                "concept":category,
                "statement":decision,
                "context":situation,
                "supporting_rationale":rationale
            }),
            _ => json!({
                "kind":"episode",
                "situation":situation,
                "decision":decision,
                "rationale":rationale,
                "outcome":outcome
            }),
        };
        let content = json!({
            "representation":representation,
            "tags":tags_value,
            "lifecycle_state":lifecycle_state,
            "reuse_policy":if lifecycle_state=="archived" {"archived_reference_only"} else {experience_reuse_policy(outcome_class)},
            "consolidation_action":consolidation_action(tier),
            "retention": {
                "score": retention_score,
                "age_days": age_days.max(0.0),
                "algorithm": "confidence_evidence_weighted_exponential_decay_v1",
                "note": "Prioritization metadata only; it does not alter verification provenance or memory tier"
            }
        })
        .to_string();
        let current_node_id: String = sqlx::query_scalar(
            "INSERT INTO cognitive_memory_nodes(
                id,node_kind,parent_id,source_experience_id,tier,category,confidence,outcome_class,content_json,created_at_unix,updated_at_unix
             ) VALUES(?,'experience',?,?,?,?,?,?,?,?,?)
             ON CONFLICT(source_experience_id) DO UPDATE SET
                parent_id=excluded.parent_id,tier=excluded.tier,category=excluded.category,
                confidence=excluded.confidence,outcome_class=excluded.outcome_class,
                content_json=excluded.content_json,updated_at_unix=excluded.updated_at_unix
             RETURNING id",
        ).bind(Uuid::new_v4().to_string()).bind(&category_node_id).bind(&id).bind(tier)
         .bind(&category).bind(confidence.clamp(0.0,1.0)).bind(outcome_class)
         .bind(content.clone()).bind(now).bind(now)
         .fetch_one(&mut *connection).await.map_err(|error| format!("Cognitive memory node upsert failed: {error}"))?;
        sqlx::query(
            "DELETE FROM cognitive_memory_relations WHERE source_node_id=? OR target_node_id=?",
        )
        .bind(&current_node_id)
        .bind(&current_node_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Cognitive memory consolidation failed: {error}"))?;
        let current_content = serde_json::from_str::<Value>(&content).unwrap_or(json!({}));
        let sibling_rows = sqlx::query(
            "SELECT id,content_json,outcome_class,tier FROM cognitive_memory_nodes
             WHERE parent_id=? AND node_kind='experience' AND id<>?
             ORDER BY updated_at_unix DESC,id LIMIT 500",
        )
        .bind(&category_node_id)
        .bind(&current_node_id)
        .fetch_all(&mut *connection)
        .await
        .map_err(|error| format!("Cognitive memory consolidation failed: {error}"))?;
        for sibling in sibling_rows {
            let sibling_id: String = sibling.get("id");
            let sibling_content =
                serde_json::from_str::<Value>(&sibling.get::<String, _>("content_json"))
                    .unwrap_or(json!({}));
            let similarity = memory_similarity(&current_content, &sibling_content);
            let context_similarity = memory_field_similarity(
                &current_content,
                &sibling_content,
                &["preconditions", "situation", "context"],
            );
            let action_similarity = memory_field_similarity(
                &current_content,
                &sibling_content,
                &["steps", "decision", "statement"],
            );
            let sibling_outcome: String = sibling.get("outcome_class");
            let sibling_tier: String = sibling.get("tier");
            let contradictory = memory_outcomes_conflict(outcome_class, &sibling_outcome)
                && context_similarity >= 0.75
                && action_similarity >= 0.75;
            if similarity < 0.82 && !contradictory {
                continue;
            }
            let relation_kind = if contradictory {
                "contradicts"
            } else if outcome_class == "verified_success"
                && sibling_outcome == "verified_success"
                && matches!(tier, "semantic" | "procedural")
                && matches!(sibling_tier.as_str(), "semantic" | "procedural")
            {
                "reinforces"
            } else {
                "similar_context"
            };
            let relation_similarity = if contradictory {
                context_similarity.min(action_similarity)
            } else {
                similarity
            };
            sqlx::query(
                "INSERT OR IGNORE INTO cognitive_memory_relations(
                    id,source_node_id,target_node_id,relation_kind,similarity,algorithm_version,created_at_unix
                 ) VALUES(?,?,?,?,?,'context_action_outcome_v2',?),
                         (?,?,?,?,?,'context_action_outcome_v2',?)",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(&current_node_id)
            .bind(&sibling_id)
            .bind(relation_kind)
            .bind(relation_similarity)
            .bind(now)
            .bind(Uuid::new_v4().to_string())
            .bind(&sibling_id)
            .bind(&current_node_id)
            .bind(relation_kind)
            .bind(relation_similarity)
            .bind(now)
            .execute(&mut *connection)
            .await
            .map_err(|error| format!("Cognitive memory consolidation failed: {error}"))?;
            similarity_pairs_created += 1;
        }

        let category_stats = sqlx::query(
            "SELECT COUNT(*) AS member_count,COALESCE(AVG(confidence),0.5) AS mean_confidence
             FROM cognitive_memory_nodes
             WHERE parent_id=? AND node_kind='experience'",
        )
        .bind(&category_node_id)
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| format!("Cognitive memory consolidation failed: {error}"))?;
        let member_count: i64 = category_stats.get("member_count");
        let mean_confidence: f64 = category_stats.get("mean_confidence");
        let category_summary = json!({
            "kind": "category_cluster",
            "category": category,
            "tier": tier,
            "member_count": member_count,
            "mean_confidence": mean_confidence,
            "consolidation": "deterministic_category_partition",
            "semantic_embedding_merge": false
        });
        sqlx::query(
            "UPDATE cognitive_memory_nodes
             SET confidence=?,content_json=?,updated_at_unix=?
             WHERE id=? AND node_kind='tier_root'",
        )
        .bind(mean_confidence.clamp(0.0, 1.0))
        .bind(category_summary.to_string())
        .bind(now)
        .bind(&category_node_id)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("Cognitive memory consolidation failed: {error}"))?;
        *counts.entry(tier.to_string()).or_default() += 1;
    }
    // Re-tiering can move the last experience out of an old category cluster.
    // Prune empty derived containers again after all page updates have landed.
    let (extra_memories, extra_categories, extra_tiers) =
        prune_inactive_memory_projection(connection)
            .await
            .map_err(|error| format!("Cognitive memory consolidation failed: {error}"))?;
    pruned_memories = pruned_memories.saturating_add(extra_memories);
    pruned_categories = pruned_categories.saturating_add(extra_categories);
    pruned_tiers = pruned_tiers.saturating_add(extra_tiers);
    Ok(json!({
        "consolidated":counts.values().sum::<usize>(),
        "similarity_pairs_created":similarity_pairs_created,
        "pruned_projection":{"memories":pruned_memories,"categories":pruned_categories,"tiers":pruned_tiers},
        "similarity_policy":"same-category lexical Jaccard >= 0.82; source experiences and verification provenance remain independent",
        "tiers":counts,
        "limit":limit,
        "has_more":has_more,
        "next_cursor":if has_more { next_cursor } else { None },
        "cursor_order":"created_at DESC,id DESC",
        "promotion_policy":"semantic/procedural tiers require verified-success provenance; other experiences remain episodic or working memory"
    }))
}

#[derive(Debug, Deserialize)]
pub struct MemoryHierarchyQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

const DEFAULT_MEMORY_HIERARCHY_PAGE_SIZE: i64 = 200;
const MAX_MEMORY_HIERARCHY_PAGE_SIZE: i64 = 500;

fn memory_hierarchy_page_bounds(
    limit: Option<i64>,
    offset: Option<i64>,
) -> Result<(i64, i64), &'static str> {
    let limit = limit.unwrap_or(DEFAULT_MEMORY_HIERARCHY_PAGE_SIZE);
    let offset = offset.unwrap_or(0);
    if !(1..=MAX_MEMORY_HIERARCHY_PAGE_SIZE).contains(&limit) {
        return Err("limit must be between 1 and 500");
    }
    if offset < 0 || offset.checked_add(limit).is_none() {
        return Err("offset must be a non-negative integer within the supported range");
    }
    Ok((limit, offset))
}

fn memory_hierarchy_page_metadata(total: i64, limit: i64, offset: i64, returned: usize) -> Value {
    let expected = total.saturating_sub(offset).min(limit) as usize;
    let next_offset = offset.saturating_add(limit);
    let has_more = next_offset < total;
    json!({
        "total": total,
        "limit": limit,
        "offset": offset,
        "returned": returned,
        "complete": returned == expected,
        "has_more": has_more,
        "next_offset": if has_more { json!(next_offset) } else { Value::Null }
    })
}

pub async fn memory_hierarchy(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MemoryHierarchyQuery>,
) -> ApiResult {
    let (page_limit,page_offset)=memory_hierarchy_page_bounds(query.limit,query.offset)
        .map_err(|message|err(StatusCode::BAD_REQUEST,message))?;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Memory repository is unavailable"))?.agent;
        let rows=sqlx::query("SELECT memory.tier,COUNT(*) AS node_count,AVG(memory.confidence) AS mean_confidence,MAX(memory.updated_at_unix) AS latest_update FROM agent.cognitive_memory_nodes memory JOIN agent.cognitive_experiences experience ON experience.id=memory.source_experience_id LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) lifecycle ON true WHERE memory.node_kind='experience' AND COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived') GROUP BY memory.tier ORDER BY memory.tier")
            .fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let tiers:Vec<Value>=rows.into_iter().map(|r|json!({"tier":r.get::<String,_>("tier"),"node_count":r.get::<i64,_>("node_count"),"mean_confidence":r.get::<Option<f64>,_>("mean_confidence"),"latest_update_unix":r.get::<Option<i64>,_>("latest_update")})).collect();
        let memory_total=tiers.iter().map(|v|v["node_count"].as_i64().unwrap_or(0)).sum::<i64>();
        let roots=sqlx::query("SELECT root.id,root.tier FROM agent.cognitive_memory_nodes root WHERE root.node_kind='tier_root' AND root.parent_id IS NULL AND EXISTS(SELECT 1 FROM agent.cognitive_memory_nodes category JOIN agent.cognitive_memory_nodes memory ON memory.parent_id=category.id AND memory.node_kind='experience' JOIN agent.cognitive_experiences experience ON experience.id=memory.source_experience_id LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) lifecycle ON true WHERE category.parent_id=root.id AND category.node_kind='tier_root' AND COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived')) ORDER BY root.tier")
            .fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let tier_roots:Vec<Value>=roots.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"tier":r.get::<String,_>("tier")})).collect();
        let cluster_rows=sqlx::query("SELECT category.id,category.parent_id,category.tier,category.category,category.confidence,category.content_json,category.updated_at_unix FROM agent.cognitive_memory_nodes category WHERE category.node_kind='tier_root' AND category.parent_id IS NOT NULL AND EXISTS(SELECT 1 FROM agent.cognitive_memory_nodes memory JOIN agent.cognitive_experiences experience ON experience.id=memory.source_experience_id LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) lifecycle ON true WHERE memory.parent_id=category.id AND memory.node_kind='experience' AND COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived')) ORDER BY category.tier,category.category,category.id LIMIT $1 OFFSET $2")
            .bind(page_limit).bind(page_offset).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let category_clusters:Vec<Value>=cluster_rows.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"parent_id":r.get::<Option<String>,_>("parent_id"),"tier":r.get::<String,_>("tier"),"category":r.get::<String,_>("category"),"confidence":r.get::<f64,_>("confidence"),"summary":r.get::<Value,_>("content_json"),"updated_at_unix":r.get::<i64,_>("updated_at_unix")})).collect();
        let category_cluster_total:i64=sqlx::query_scalar("SELECT COUNT(*) FROM agent.cognitive_memory_nodes category WHERE category.node_kind='tier_root' AND category.parent_id IS NOT NULL AND EXISTS(SELECT 1 FROM agent.cognitive_memory_nodes memory JOIN agent.cognitive_experiences experience ON experience.id=memory.source_experience_id LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) lifecycle ON true WHERE memory.parent_id=category.id AND memory.node_kind='experience' AND COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived'))")
            .fetch_one(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let category_cluster_pagination=memory_hierarchy_page_metadata(category_cluster_total,page_limit,page_offset,category_clusters.len());
        let relation_rows=sqlx::query("SELECT relation.relation_kind,COUNT(*) AS relation_count,AVG(relation.similarity) AS mean_similarity FROM agent.cognitive_memory_relations relation JOIN agent.cognitive_memory_nodes source ON source.id=relation.source_node_id JOIN agent.cognitive_memory_nodes target ON target.id=relation.target_node_id JOIN agent.cognitive_experiences source_experience ON source_experience.id=source.source_experience_id JOIN agent.cognitive_experiences target_experience ON target_experience.id=target.source_experience_id LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=source_experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) source_lifecycle ON true LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=target_experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) target_lifecycle ON true WHERE relation.source_node_id<relation.target_node_id AND COALESCE(source_lifecycle.state,CASE WHEN source_experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived') AND COALESCE(target_lifecycle.state,CASE WHEN target_experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived') GROUP BY relation.relation_kind ORDER BY relation.relation_kind")
            .fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let relation_summary:Vec<Value>=relation_rows.into_iter().map(|r|json!({"relation_kind":r.get::<String,_>("relation_kind"),"relation_count":r.get::<i64,_>("relation_count"),"mean_similarity":r.get::<Option<f64>,_>("mean_similarity")})).collect();
        let relation_total=relation_summary.iter().map(|v|v["relation_count"].as_i64().unwrap_or(0)).sum::<i64>();
        let relation_rows=sqlx::query("SELECT r.id,r.source_node_id,r.target_node_id,r.relation_kind,r.similarity,r.algorithm_version,r.created_at_unix,source.category AS source_category,target.category AS target_category FROM agent.cognitive_memory_relations r JOIN agent.cognitive_memory_nodes source ON source.id=r.source_node_id JOIN agent.cognitive_memory_nodes target ON target.id=r.target_node_id JOIN agent.cognitive_experiences source_experience ON source_experience.id=source.source_experience_id JOIN agent.cognitive_experiences target_experience ON target_experience.id=target.source_experience_id LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=source_experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) source_lifecycle ON true LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=target_experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) target_lifecycle ON true WHERE r.source_node_id<r.target_node_id AND COALESCE(source_lifecycle.state,CASE WHEN source_experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived') AND COALESCE(target_lifecycle.state,CASE WHEN target_experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived') ORDER BY r.created_at_unix DESC,r.similarity DESC,r.id DESC LIMIT $1 OFFSET $2")
            .bind(page_limit).bind(page_offset).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let relations:Vec<Value>=relation_rows.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"source_node_id":r.get::<String,_>("source_node_id"),"target_node_id":r.get::<String,_>("target_node_id"),"source_category":r.get::<String,_>("source_category"),"target_category":r.get::<String,_>("target_category"),"relation_kind":r.get::<String,_>("relation_kind"),"similarity":r.get::<f64,_>("similarity"),"algorithm_version":r.get::<String,_>("algorithm_version"),"created_at_unix":r.get::<i64,_>("created_at_unix")})).collect();
        let relation_pagination=memory_hierarchy_page_metadata(relation_total,page_limit,page_offset,relations.len());
        let memory_rows=sqlx::query("SELECT memory.id,memory.parent_id,memory.source_experience_id,memory.tier,memory.category,memory.confidence,memory.outcome_class,memory.content_json,memory.updated_at_unix,COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) AS lifecycle_state FROM agent.cognitive_memory_nodes memory JOIN agent.cognitive_experiences experience ON experience.id=memory.source_experience_id LEFT JOIN LATERAL (SELECT state FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=experience.id ORDER BY created_at_unix DESC,id DESC LIMIT 1) lifecycle ON true WHERE memory.node_kind='experience' AND COALESCE(lifecycle.state,CASE WHEN experience.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END) IN ('active','archived') ORDER BY memory.updated_at_unix DESC,memory.id LIMIT $1 OFFSET $2")
            .bind(page_limit).bind(page_offset).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let memories:Vec<Value>=memory_rows.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"parent_id":r.get::<Option<String>,_>("parent_id"),"source_experience_id":r.get::<Option<String>,_>("source_experience_id"),"tier":r.get::<String,_>("tier"),"category":r.get::<String,_>("category"),"confidence":r.get::<f64,_>("confidence"),"outcome_class":r.get::<String,_>("outcome_class"),"lifecycle_state":r.get::<String,_>("lifecycle_state"),"content":r.get::<Value,_>("content_json"),"updated_at_unix":r.get::<i64,_>("updated_at_unix")})).collect();
        let memory_pagination=memory_hierarchy_page_metadata(memory_total,page_limit,page_offset,memories.len());
        return Ok(Json(json!({"tiers":tiers,"tier_roots":tier_roots,"category_clusters":category_clusters,"memories":memories,"relations":relations,"relation_summary":relation_summary,"memory_limit":page_limit,"memory_offset":page_offset,"memory_total":memory_total,"pagination":{"limit":page_limit,"offset":page_offset,"memories":memory_pagination,"category_clusters":category_cluster_pagination,"relations":relation_pagination},"hierarchy":["working","episodic","semantic","procedural","archival_candidate"],"source_of_truth":"cognitive_experiences","projection":"rebuildable cognitive_memory_nodes","storage":"postgresql"})));
    }
    let rows = sqlx::query(
        "SELECT memory.tier,COUNT(*) AS node_count,AVG(memory.confidence) AS mean_confidence,
                MAX(memory.updated_at_unix) AS latest_update
         FROM cognitive_memory_nodes memory
         JOIN cognitive_experiences experience ON experience.id=memory.source_experience_id
         WHERE memory.node_kind='experience'
           AND COALESCE((
             SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
             WHERE lifecycle.experience_id=experience.id
             ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
           ),'quarantined') IN ('active','archived')
         GROUP BY memory.tier ORDER BY memory.tier",
    )
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let tiers: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!({
                "tier":row.get::<String,_>("tier"),
                "node_count":row.get::<i64,_>("node_count"),
                "mean_confidence":row.get::<Option<f64>,_>("mean_confidence"),
                "latest_update_unix":row.get::<Option<i64>,_>("latest_update")
            })
        })
        .collect();
    let memory_total = tiers
        .iter()
        .map(|tier| tier["node_count"].as_i64().unwrap_or(0))
        .sum::<i64>();
    let roots = sqlx::query(
        "SELECT id,tier FROM cognitive_memory_nodes root
         WHERE node_kind='tier_root' AND parent_id IS NULL
           AND EXISTS (
             SELECT 1 FROM cognitive_memory_nodes category
             JOIN cognitive_memory_nodes memory ON memory.parent_id=category.id AND memory.node_kind='experience'
             JOIN cognitive_experiences experience ON experience.id=memory.source_experience_id
             WHERE category.parent_id=root.id AND category.node_kind='tier_root'
               AND COALESCE((
                 SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                 WHERE lifecycle.experience_id=experience.id
                 ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
               ),'quarantined') IN ('active','archived')
           )
         ORDER BY tier",
    )
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let tier_roots: Vec<Value> = roots
        .into_iter()
        .map(|row| {
            json!({
                "id":row.get::<String,_>("id"),
                "tier":row.get::<String,_>("tier")
            })
        })
        .collect();
    let cluster_rows = sqlx::query(
        "SELECT id,parent_id,tier,category,confidence,content_json,updated_at_unix
         FROM cognitive_memory_nodes category
         WHERE node_kind='tier_root' AND parent_id IS NOT NULL
           AND EXISTS (
             SELECT 1 FROM cognitive_memory_nodes memory
             JOIN cognitive_experiences experience ON experience.id=memory.source_experience_id
             WHERE memory.parent_id=category.id AND memory.node_kind='experience'
               AND COALESCE((
                 SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                 WHERE lifecycle.experience_id=experience.id
                 ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
               ),'quarantined') IN ('active','archived')
           )
         ORDER BY tier,category,id LIMIT ? OFFSET ?",
    )
    .bind(page_limit)
    .bind(page_offset)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let category_clusters: Vec<Value> = cluster_rows
        .into_iter()
        .map(|row| json!({
            "id": row.get::<String,_>("id"),
            "parent_id": row.get::<Option<String>,_>("parent_id"),
            "tier": row.get::<String,_>("tier"),
            "category": row.get::<String,_>("category"),
            "confidence": row.get::<f64,_>("confidence"),
            "summary": serde_json::from_str::<Value>(&row.get::<String,_>("content_json")).unwrap_or(json!({})),
            "updated_at_unix": row.get::<i64,_>("updated_at_unix")
        }))
        .collect();
    let category_cluster_total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognitive_memory_nodes category
         WHERE node_kind='tier_root' AND parent_id IS NOT NULL
           AND EXISTS (
             SELECT 1 FROM cognitive_memory_nodes memory
             JOIN cognitive_experiences experience ON experience.id=memory.source_experience_id
             WHERE memory.parent_id=category.id AND memory.node_kind='experience'
               AND COALESCE((
                 SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                 WHERE lifecycle.experience_id=experience.id
                 ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
               ),'quarantined') IN ('active','archived')
           )",
    )
    .fetch_one(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let category_cluster_pagination = memory_hierarchy_page_metadata(
        category_cluster_total,
        page_limit,
        page_offset,
        category_clusters.len(),
    );
    let relation_rows = sqlx::query(
        "SELECT relation.relation_kind,COUNT(*) AS relation_count,AVG(relation.similarity) AS mean_similarity
         FROM cognitive_memory_relations relation
         JOIN cognitive_memory_nodes source ON source.id=relation.source_node_id
         JOIN cognitive_memory_nodes target ON target.id=relation.target_node_id
         JOIN cognitive_experiences source_experience ON source_experience.id=source.source_experience_id
         JOIN cognitive_experiences target_experience ON target_experience.id=target.source_experience_id
         WHERE relation.source_node_id < relation.target_node_id
           AND COALESCE((SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                         WHERE lifecycle.experience_id=source_experience.id
                         ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1),'quarantined') IN ('active','archived')
           AND COALESCE((SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                         WHERE lifecycle.experience_id=target_experience.id
                         ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1),'quarantined') IN ('active','archived')
         GROUP BY relation.relation_kind ORDER BY relation.relation_kind",
    )
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let relation_summary: Vec<Value> = relation_rows
        .into_iter()
        .map(|row| {
            json!({
                "relation_kind": row.get::<String,_>("relation_kind"),
                "relation_count": row.get::<i64,_>("relation_count"),
                "mean_similarity": row.get::<Option<f64>,_>("mean_similarity")
            })
        })
        .collect();
    let relation_total = relation_summary
        .iter()
        .map(|relation| relation["relation_count"].as_i64().unwrap_or(0))
        .sum::<i64>();
    let recent_relations = sqlx::query(
        "SELECT r.id,r.source_node_id,r.target_node_id,r.relation_kind,r.similarity,r.algorithm_version,r.created_at_unix,
                source.category AS source_category,target.category AS target_category
         FROM cognitive_memory_relations r
         JOIN cognitive_memory_nodes source ON source.id=r.source_node_id
         JOIN cognitive_memory_nodes target ON target.id=r.target_node_id
         JOIN cognitive_experiences source_experience ON source_experience.id=source.source_experience_id
         JOIN cognitive_experiences target_experience ON target_experience.id=target.source_experience_id
         WHERE r.source_node_id < r.target_node_id
           AND COALESCE((SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                         WHERE lifecycle.experience_id=source_experience.id
                         ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1),'quarantined') IN ('active','archived')
           AND COALESCE((SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                         WHERE lifecycle.experience_id=target_experience.id
                         ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1),'quarantined') IN ('active','archived')
         ORDER BY r.created_at_unix DESC,r.similarity DESC,r.id DESC LIMIT ? OFFSET ?",
    )
    .bind(page_limit)
    .bind(page_offset)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let relations: Vec<Value> = recent_relations
        .into_iter()
        .map(|row| {
            json!({
                "id": row.get::<String,_>("id"),
                "source_node_id": row.get::<String,_>("source_node_id"),
                "target_node_id": row.get::<String,_>("target_node_id"),
                "source_category": row.get::<String,_>("source_category"),
                "target_category": row.get::<String,_>("target_category"),
                "relation_kind": row.get::<String,_>("relation_kind"),
                "similarity": row.get::<f64,_>("similarity"),
                "algorithm_version": row.get::<String,_>("algorithm_version"),
                "created_at_unix": row.get::<i64,_>("created_at_unix")
            })
        })
        .collect();
    let relation_pagination =
        memory_hierarchy_page_metadata(relation_total, page_limit, page_offset, relations.len());
    let rows = sqlx::query(
        "SELECT memory.id,memory.parent_id,memory.source_experience_id,memory.tier,memory.category,
                memory.confidence,memory.outcome_class,memory.content_json,memory.updated_at_unix,
                (SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
                 WHERE lifecycle.experience_id=experience.id
                 ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1) AS lifecycle_state
         FROM cognitive_memory_nodes memory
         JOIN cognitive_experiences experience ON experience.id=memory.source_experience_id
         WHERE memory.node_kind='experience'
           AND COALESCE((
             SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle
             WHERE lifecycle.experience_id=experience.id
             ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
           ),'quarantined') IN ('active','archived')
         ORDER BY memory.updated_at_unix DESC,memory.id LIMIT ? OFFSET ?",
    )
    .bind(page_limit)
    .bind(page_offset)
    .fetch_all(&state.agent_db)
    .await
      .map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let memories: Vec<Value> = rows.into_iter().map(|row| json!({
        "id":row.get::<String,_>("id"),
        "parent_id":row.get::<Option<String>,_>("parent_id"),
        "source_experience_id":row.get::<Option<String>,_>("source_experience_id"),
        "tier":row.get::<String,_>("tier"),
        "category":row.get::<String,_>("category"),
        "confidence":row.get::<f64,_>("confidence"),
        "outcome_class":row.get::<String,_>("outcome_class"),
        "lifecycle_state":row.get::<Option<String>,_>("lifecycle_state").unwrap_or_else(||"active".into()),
        "content":serde_json::from_str::<Value>(&row.get::<String,_>("content_json")).unwrap_or(json!({})),
        "updated_at_unix":row.get::<i64,_>("updated_at_unix")
    })).collect();
    let memory_pagination =
        memory_hierarchy_page_metadata(memory_total, page_limit, page_offset, memories.len());
    Ok(Json(json!({
        "tiers":tiers,
        "tier_roots":tier_roots,
        "category_clusters":category_clusters,
        "memories":memories,
        "relations":relations,
        "relation_summary":relation_summary,
        "memory_limit":page_limit,
        "memory_offset":page_offset,
        "memory_total":memory_total,
        "pagination": {
            "limit":page_limit,
            "offset":page_offset,
            "memories":memory_pagination,
            "category_clusters":category_cluster_pagination,
            "relations":relation_pagination
        },
        "hierarchy":["working","episodic","semantic","procedural","archival_candidate"],
        "source_of_truth":"cognitive_experiences",
        "projection":"rebuildable cognitive_memory_nodes"
    })))
}

pub async fn get_profile(State(state):State<Arc<AppState>>) -> ApiResult {
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let row:Option<(Value,Value,Value,Value,String)>=if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Memory repository is unavailable"))?.agent;
        sqlx::query("SELECT personality_json,philosophy_json,communication_json,boundaries_json,updated_at::text AS updated_at FROM agent.cognitive_profiles WHERE id='default'")
            .fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .map(|r|(r.get("personality_json"),r.get("philosophy_json"),r.get("communication_json"),r.get("boundaries_json"),r.get("updated_at")))
    }else{
        sqlx::query("SELECT personality_json,philosophy_json,communication_json,boundaries_json,updated_at FROM cognitive_profiles WHERE id='default'")
            .fetch_optional(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .map(|r|(serde_json::from_str(&r.get::<String,_>("personality_json")).unwrap_or_else(|_|json!({})),
                    serde_json::from_str(&r.get::<String,_>("philosophy_json")).unwrap_or_else(|_|json!({})),
                    serde_json::from_str(&r.get::<String,_>("communication_json")).unwrap_or_else(|_|json!({})),
                    serde_json::from_str(&r.get::<String,_>("boundaries_json")).unwrap_or_else(|_|json!({})),
                    r.get("updated_at")))
    };
    let Some((personality,philosophy,communication,boundaries,updated_at))=row else {
        return Ok(Json(json!({"profile":{"personality":{},"philosophy":{},"communication":{},"boundaries":{}},"configured":false})));
    };
    Ok(Json(json!({"profile":{"personality":personality,"philosophy":philosophy,"communication":communication,"boundaries":boundaries},"configured":true,"updated_at":updated_at,"storage":if postgres_enabled {"postgresql"} else {"sqlite"}})))
}

pub async fn update_profile(
    State(state): State<Arc<AppState>>,
    Json(p): Json<UpdateProfile>,
) -> ApiResult {
    for value in [
        &p.personality,
        &p.philosophy,
        &p.communication,
        &p.boundaries,
    ] {
        if !value.is_object() || value.to_string().len() > 8192 {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Each profile section must be an object no larger than 8 KiB",
            ));
        }
    }
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Memory repository is unavailable"))?.agent;
        sqlx::query("INSERT INTO agent.cognitive_profiles(id,personality_json,philosophy_json,communication_json,boundaries_json) VALUES('default',$1,$2,$3,$4) ON CONFLICT(id) DO UPDATE SET personality_json=EXCLUDED.personality_json,philosophy_json=EXCLUDED.philosophy_json,communication_json=EXCLUDED.communication_json,boundaries_json=EXCLUDED.boundaries_json,updated_at=now()")
            .bind(&p.personality).bind(&p.philosophy).bind(&p.communication).bind(&p.boundaries)
            .execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"saved":true,"configured":true,"storage":"postgresql"})));
    }
    let write_result = state.agent_writer.execute(
        "cognitive-profile-update",
        vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO cognitive_profiles(id,personality_json,philosophy_json,communication_json,boundaries_json) VALUES ('default',?,?,?,?) ON CONFLICT(id) DO UPDATE SET personality_json=excluded.personality_json,philosophy_json=excluded.philosophy_json,communication_json=excluded.communication_json,boundaries_json=excluded.boundaries_json,updated_at=CURRENT_TIMESTAMP",
            vec![
                crate::sqlite_writer::SqliteValue::Text(p.personality.to_string()),
                crate::sqlite_writer::SqliteValue::Text(p.philosophy.to_string()),
                crate::sqlite_writer::SqliteValue::Text(p.communication.to_string()),
                crate::sqlite_writer::SqliteValue::Text(p.boundaries.to_string()),
            ],
        )],
    ).await.map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(json!({
        "saved":true,
        "configured":true,
        "write_request_id":write_result.request_id
    })))
}

#[derive(Deserialize)]
pub struct CreateExperience {
    pub category: String,
    pub situation: String,
    pub decision: String,
    pub rationale: Option<String>,
    pub outcome: Option<String>,
    pub tags: Option<Vec<String>>,
    pub confidence: Option<f64>,
}

pub async fn create_experience(
    State(state): State<Arc<AppState>>,
    Json(p): Json<CreateExperience>,
) -> ApiResult {
    let category = p.category.trim();
    let situation = p.situation.trim();
    let decision = p.decision.trim();
    let rationale = p.rationale.as_deref().unwrap_or("").trim();
    let outcome = p.outcome.as_deref().unwrap_or("").trim();
    if category.is_empty()
        || category.len() > 64
        || situation.is_empty()
        || situation.len() > 4096
        || decision.is_empty()
        || decision.len() > 4096
        || rationale.len() > 4096
        || outcome.len() > 4096
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Experience fields exceed their bounds",
        ));
    }
    let confidence = p.confidence.unwrap_or(0.5);
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "confidence must be between 0 and 1",
        ));
    }
    let tags = p.tags.unwrap_or_default();
    if tags.len() > 32
        || tags
            .iter()
            .any(|tag| tag.trim().is_empty() || tag.len() > 64)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "tags must contain at most 32 bounded non-empty values",
        ));
    }
    let id=Uuid::new_v4().to_string();
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Experience repository is unavailable"))?.agent;
        sqlx::query("INSERT INTO agent.cognitive_experiences(id,category,situation,decision,rationale,outcome,tags_json,confidence) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(&id).bind(category).bind(situation).bind(decision).bind(rationale).bind(outcome).bind(json!(tags)).bind(confidence)
            .execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"id":id,"saved":true,"confidence":confidence,"storage":"postgresql"})));
    }
    let write_result = state.agent_writer.execute(
        "cognitive-experience-create",
        vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO cognitive_experiences(id,category,situation,decision,rationale,outcome,tags_json,confidence) VALUES(?,?,?,?,?,?,?,?)",
            vec![
                crate::sqlite_writer::SqliteValue::Text(id.clone()),
                crate::sqlite_writer::SqliteValue::Text(category.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(situation.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(decision.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(rationale.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(outcome.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(json!(tags).to_string()),
                crate::sqlite_writer::SqliteValue::Real(confidence),
            ],
        )],
    ).await.map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(json!({
        "id":id,
        "saved":true,
        "confidence":confidence,
        "write_request_id":write_result.request_id
    })))
}

#[derive(Deserialize)]
pub struct CreateVerifiedExperience {
    pub category: String,
    pub situation: String,
    pub decision: String,
    pub rationale: Option<String>,
    pub outcome: String,
    pub tags: Option<Vec<String>>,
    pub confidence: Option<f64>,
    pub source_run_id: String,
    pub verification_run_id: String,
    pub artifact_path: String,
    pub artifact_sha256: String,
    pub verifier_identity: String,
    pub verified_at_unix: i64,
}

fn verifier_output_cites_artifact(
    verifier_output: &Value,
    artifact_path: &str,
    artifact_sha256: &str,
) -> bool {
    if verifier_output
        .pointer("/specialist_findings/status")
        .and_then(Value::as_str)
        != Some("validated")
    {
        return false;
    }
    verifier_output
        .pointer("/specialist_findings/findings")
        .and_then(Value::as_array)
        .is_some_and(|findings| {
            findings.iter().any(|finding| {
                finding
                    .get("evidence_refs")
                    .and_then(Value::as_array)
                    .is_some_and(|references| {
                        references.iter().any(|reference| {
                            reference.get("locator").and_then(Value::as_str) == Some(artifact_path)
                                && reference.get("sha256").and_then(Value::as_str).is_some_and(
                                    |digest| digest.eq_ignore_ascii_case(artifact_sha256),
                                )
                        })
                    })
            })
        })
}

async fn validate_verified_experience_provenance_postgres(
    pool:&PgPool,source_run_id:&str,verification_run_id:&str,artifact_path:&str,
    artifact_sha256:&str,verifier_identity:&str,verified_at_unix:i64
)->Result<String,String>{
    if source_run_id.trim().is_empty()||source_run_id.len()>128||verification_run_id.trim().is_empty()
        ||verification_run_id.len()>128||source_run_id==verification_run_id{
        return Err("Source and verification run IDs must be distinct bounded identifiers".into());
    }
    if !is_safe_relative_artifact_path(artifact_path){return Err("Artifact path is not a portable safe relative path".into());}
    if artifact_sha256.len()!=64||!artifact_sha256.bytes().all(|b|b.is_ascii_hexdigit()){return Err("Artifact SHA-256 must contain exactly 64 hexadecimal characters".into());}
    if !matches!(verifier_identity,"Reviewer"|"Tester"){return Err("Verifier identity must be an independent Reviewer or Tester role".into());}
    let source=sqlx::query("SELECT project_id,status,started_at_unix,finished_at_unix FROM agent.agent_runs WHERE id=$1")
        .bind(source_run_id).fetch_optional(pool).await.map_err(|e|e.to_string())?.ok_or_else(||"Source Agent Run does not exist".to_owned())?;
    let verification=sqlx::query("SELECT project_id,status,started_at_unix,finished_at_unix FROM agent.agent_runs WHERE id=$1")
        .bind(verification_run_id).fetch_optional(pool).await.map_err(|e|e.to_string())?.ok_or_else(||"Verification Agent Run does not exist".to_owned())?;
    let project_id:String=source.get("project_id");let verification_project_id:String=verification.get("project_id");
    let source_status:String=source.get("status");let verification_status:String=verification.get("status");
    let source_started:i64=source.get("started_at_unix");let source_finished:Option<i64>=source.get("finished_at_unix");
    let verification_started:i64=verification.get("started_at_unix");let verification_finished:Option<i64>=verification.get("finished_at_unix");
    let (Some(source_finished),Some(verification_finished))=(source_finished,verification_finished)else{return Err("Both source and verification runs must have terminal timestamps".into());};
    if source_status!="completed"||verification_status!="completed"||project_id!=verification_project_id
        ||verification_started<source_finished||verified_at_unix<verification_started||verified_at_unix>verification_finished{
        return Err("Source and verification runs must be completed, project-matched, and chronologically ordered".into());
    }
    let source_output:Option<Value>=sqlx::query_scalar("SELECT output_json FROM agent.agent_run_role_states WHERE run_id=$1 AND project_id=$2 AND role='Developer' AND status='completed' ORDER BY updated_at_unix DESC,stage DESC,cycle DESC LIMIT 1")
        .bind(source_run_id).bind(&project_id).fetch_optional(pool).await.map_err(|e|e.to_string())?;
    let source_output=source_output.ok_or_else(||"Source run has no completed Developer checkpoint".to_owned())?;
    let verifier_output:Option<Value>=sqlx::query_scalar("SELECT output_json FROM agent.agent_run_role_states WHERE run_id=$1 AND project_id=$2 AND role=$3 AND status='completed' ORDER BY updated_at_unix DESC,stage DESC,cycle DESC LIMIT 1")
        .bind(verification_run_id).bind(&project_id).bind(verifier_identity).fetch_optional(pool).await.map_err(|e|e.to_string())?;
    let verifier_output=verifier_output.ok_or_else(||"Verification run has no completed verifier role output".to_owned())?;
    if verifier_output.pointer("/runtime_execution/identity_verified").and_then(Value::as_bool)!=Some(true){
        return Err("Verifier runtime identity was not independently verified".into());
    }
    let source_runtime=source_output.pointer("/runtime_execution").unwrap_or(&Value::Null);
    let verifier_runtime=verifier_output.pointer("/runtime_execution").unwrap_or(&Value::Null);
    if !independent_verification_runtime_evidence(source_runtime,verifier_runtime){
        return Err("Verifier must use a distinct canonical runtime URL, model ID, and deployment-owned SHA-256 model fingerprint from the source Developer runtime".into());
    }
    if !verifier_output_cites_artifact(&verifier_output,artifact_path,artifact_sha256){
        return Err("Verifier output must contain a validated specialist finding that cites the exact artifact path and SHA-256".into());
    }
    let artifact_matches:i64=sqlx::query_scalar("SELECT COUNT(*) FROM agent.snapshot_files files JOIN agent.snapshots snapshot ON snapshot.id=files.snapshot_id WHERE snapshot.project_id=$1 AND snapshot.status='complete' AND files.path=$2 AND lower(files.blob_sha256)=$3 AND snapshot.created_at_unix>=$4 AND snapshot.created_at_unix<=$5")
        .bind(&project_id).bind(artifact_path).bind(artifact_sha256.to_ascii_lowercase()).bind(source_started).bind(verification_started)
        .fetch_one(pool).await.map_err(|e|e.to_string())?;
    if artifact_matches==0{return Err("Artifact path and SHA-256 do not match a project snapshot captured within the run lineage".into());}
    Ok(project_id)
}

async fn validate_verified_experience_provenance(
    pool: &sqlx::SqlitePool,
    source_run_id: &str,
    verification_run_id: &str,
    artifact_path: &str,
    artifact_sha256: &str,
    verifier_identity: &str,
    verified_at_unix: i64,
) -> Result<String, String> {
    if source_run_id.trim().is_empty()
        || source_run_id.len() > 128
        || verification_run_id.trim().is_empty()
        || verification_run_id.len() > 128
        || source_run_id == verification_run_id
    {
        return Err("Source and verification run IDs must be distinct bounded identifiers".into());
    }
    if !is_safe_relative_artifact_path(artifact_path) {
        return Err("Artifact path is not a portable safe relative path".into());
    }
    if artifact_sha256.len() != 64 || !artifact_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Artifact SHA-256 must contain exactly 64 hexadecimal characters".into());
    }
    if !matches!(verifier_identity, "Reviewer" | "Tester") {
        return Err("Verifier identity must be an independent Reviewer or Tester role".into());
    }

    let source = sqlx::query(
        "SELECT project_id,status,started_at_unix,finished_at_unix
         FROM agent_runs WHERE id=?",
    )
    .bind(source_run_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?
    .ok_or_else(|| "Source Agent Run does not exist".to_string())?;
    let verification = sqlx::query(
        "SELECT project_id,status,started_at_unix,finished_at_unix
         FROM agent_runs WHERE id=?",
    )
    .bind(verification_run_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?
    .ok_or_else(|| "Verification Agent Run does not exist".to_string())?;

    let project_id: String = source.get("project_id");
    let verification_project_id: String = verification.get("project_id");
    let source_status: String = source.get("status");
    let verification_status: String = verification.get("status");
    let source_started: i64 = source.get("started_at_unix");
    let source_finished: Option<i64> = source.get("finished_at_unix");
    let verification_started: i64 = verification.get("started_at_unix");
    let verification_finished: Option<i64> = verification.get("finished_at_unix");
    let (Some(source_finished), Some(verification_finished)) =
        (source_finished, verification_finished)
    else {
        return Err("Both source and verification runs must have terminal timestamps".into());
    };
    if source_status != "completed"
        || verification_status != "completed"
        || project_id != verification_project_id
        || verification_started < source_finished
        || verified_at_unix < verification_started
        || verified_at_unix > verification_finished
    {
        return Err(
            "Source and verification runs must be completed, project-matched, and chronologically ordered"
                .into(),
        );
    }

    let source_developer_output: Option<String> = sqlx::query_scalar(
        "SELECT output_json FROM agent_run_role_states
         WHERE run_id=? AND project_id=? AND role='Developer' AND status='completed'
         ORDER BY updated_at_unix DESC,rowid DESC LIMIT 1",
    )
    .bind(source_run_id)
    .bind(&project_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    let source_developer_output = source_developer_output
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .ok_or_else(|| "Source run has no completed Developer checkpoint".to_string())?;

    let verifier_output: Option<String> = sqlx::query_scalar(
        "SELECT output_json FROM agent_run_role_states
         WHERE run_id=? AND project_id=? AND role=? AND status='completed'
         ORDER BY updated_at_unix DESC,rowid DESC LIMIT 1",
    )
    .bind(verification_run_id)
    .bind(&project_id)
    .bind(verifier_identity)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    let verifier_output = verifier_output
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .ok_or_else(|| "Verification run has no completed verifier role output".to_string())?;
    if verifier_output
        .pointer("/runtime_execution/identity_verified")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err("Verifier runtime identity was not independently verified".into());
    }
    let source_runtime = source_developer_output
        .pointer("/runtime_execution")
        .unwrap_or(&Value::Null);
    let verifier_runtime = verifier_output
        .pointer("/runtime_execution")
        .unwrap_or(&Value::Null);
    if !independent_verification_runtime_evidence(source_runtime, verifier_runtime) {
        return Err(
            "Verifier must use a distinct canonical runtime URL, model ID, and deployment-owned SHA-256 model fingerprint from the source Developer runtime"
                .into(),
        );
    }
    if !verifier_output_cites_artifact(&verifier_output, artifact_path, artifact_sha256) {
        return Err(
            "Verifier output must contain a validated specialist finding that cites the exact artifact path and SHA-256"
                .into(),
        );
    }

    let artifact_matches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM snapshot_files files
         JOIN snapshots snapshot ON snapshot.id=files.snapshot_id
         WHERE snapshot.project_id=? AND snapshot.status='complete'
           AND files.path=? AND lower(files.blob_sha256)=?
           AND snapshot.created_at_unix>=? AND snapshot.created_at_unix<=?",
    )
    .bind(&project_id)
    .bind(artifact_path)
    .bind(artifact_sha256.to_ascii_lowercase())
    .bind(source_started)
    .bind(verification_started)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    if artifact_matches == 0 {
        return Err(
            "Artifact path and SHA-256 do not match a project snapshot captured within the run lineage"
                .into(),
        );
    }
    Ok(project_id)
}

pub async fn create_verified_experience(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<CreateVerifiedExperience>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let category = payload.category.trim();
    let situation = payload.situation.trim();
    let decision = payload.decision.trim();
    let rationale = payload.rationale.as_deref().unwrap_or("").trim();
    let outcome = payload.outcome.trim();
    if category.is_empty()
        || category.len() > 64
        || situation.is_empty()
        || situation.len() > 4096
        || decision.is_empty()
        || decision.len() > 4096
        || rationale.len() > 4096
        || outcome.is_empty()
        || outcome.len() > 4096
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Verified experience fields exceed their bounds",
        ));
    }
    let confidence = payload.confidence.unwrap_or(0.8);
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "confidence must be between 0 and 1",
        ));
    }
    if payload.source_run_id.trim().is_empty()
        || payload.source_run_id.len() > 128
        || payload.verification_run_id.trim().is_empty()
        || payload.verification_run_id.len() > 128
        || payload.source_run_id == payload.verification_run_id
        || !is_safe_relative_artifact_path(&payload.artifact_path)
        || payload.artifact_sha256.len() != 64
        || !payload
            .artifact_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || !matches!(payload.verifier_identity.as_str(), "Reviewer" | "Tester")
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Verified provenance identifiers, artifact path, digest, or verifier identity are invalid",
        ));
    }
    let tags = payload.tags.unwrap_or_default();
    if tags.len() > 32
        || tags
            .iter()
            .any(|tag| tag.trim().is_empty() || tag.len() > 64)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "tags must contain at most 32 bounded non-empty values",
        ));
    }

    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Experience repository is unavailable"))?.agent;
        let project_id=validate_verified_experience_provenance_postgres(pool,&payload.source_run_id,&payload.verification_run_id,&payload.artifact_path,&payload.artifact_sha256,&payload.verifier_identity,payload.verified_at_unix)
            .await.map_err(|e|err(StatusCode::CONFLICT,e))?;
        let id=Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO agent.cognitive_experiences(id,category,situation,decision,rationale,outcome,tags_json,confidence,source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,verified_at_unix,verification_status) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,'verified_success')")
            .bind(&id).bind(category).bind(situation).bind(decision).bind(rationale).bind(outcome).bind(json!(tags)).bind(confidence)
            .bind(&payload.source_run_id).bind(&payload.verification_run_id).bind(&payload.artifact_path).bind(payload.artifact_sha256.to_ascii_lowercase()).bind(&payload.verifier_identity).bind(payload.verified_at_unix)
            .execute(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"id":id,"saved":true,"verification_status":"verified_success","project_id":project_id,
            "source_run_id":payload.source_run_id,"verification_run_id":payload.verification_run_id,
            "artifact_path":payload.artifact_path,"artifact_sha256":payload.artifact_sha256.to_ascii_lowercase(),
            "verifier_identity":payload.verifier_identity,"verified_at_unix":payload.verified_at_unix,
            "confidence":confidence,"storage":"postgresql"})));
    }
    let project_id = validate_verified_experience_provenance(
        &state.agent_db,
        &payload.source_run_id,
        &payload.verification_run_id,
        &payload.artifact_path,
        &payload.artifact_sha256,
        &payload.verifier_identity,
        payload.verified_at_unix,
    )
    .await
    .map_err(|error| err(StatusCode::CONFLICT, error))?;

    let id = Uuid::new_v4().to_string();
    let write_result = state
        .agent_writer
        .execute(
            "cognitive-verified-experience-create",
            vec![crate::sqlite_writer::WriteStatement::new(
                "INSERT INTO cognitive_experiences(
                id,category,situation,decision,rationale,outcome,tags_json,confidence,
                source_run_id,verification_run_id,artifact_path,artifact_sha256,
                verifier_identity,verified_at_unix,verification_status
             ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,'verified_success')",
                vec![
                    crate::sqlite_writer::SqliteValue::Text(id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(category.to_owned()),
                    crate::sqlite_writer::SqliteValue::Text(situation.to_owned()),
                    crate::sqlite_writer::SqliteValue::Text(decision.to_owned()),
                    crate::sqlite_writer::SqliteValue::Text(rationale.to_owned()),
                    crate::sqlite_writer::SqliteValue::Text(outcome.to_owned()),
                    crate::sqlite_writer::SqliteValue::Text(json!(tags).to_string()),
                    crate::sqlite_writer::SqliteValue::Real(confidence),
                    crate::sqlite_writer::SqliteValue::Text(payload.source_run_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(payload.verification_run_id.clone()),
                    crate::sqlite_writer::SqliteValue::Text(payload.artifact_path.clone()),
                    crate::sqlite_writer::SqliteValue::Text(
                        payload.artifact_sha256.to_ascii_lowercase(),
                    ),
                    crate::sqlite_writer::SqliteValue::Text(payload.verifier_identity.clone()),
                    crate::sqlite_writer::SqliteValue::Integer(payload.verified_at_unix),
                ],
            )],
        )
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    Ok(Json(json!({
        "id":id,
        "saved":true,
        "verification_status":"verified_success",
        "project_id":project_id,
        "source_run_id":payload.source_run_id,
        "verification_run_id":payload.verification_run_id,
        "artifact_path":payload.artifact_path,
        "artifact_sha256":payload.artifact_sha256.to_ascii_lowercase(),
        "verifier_identity":payload.verifier_identity,
        "verified_at_unix":payload.verified_at_unix,
        "confidence":confidence,
        "write_request_id":write_result.request_id
    })))
}

#[derive(Deserialize)]
pub struct ExperienceQuery {
    pub q: Option<String>,
    pub category: Option<String>,
    pub limit: Option<usize>,
}

pub async fn list_experiences(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ExperienceQuery>,
) -> ApiResult {
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if !postgres_enabled {
        crate::engineering_intelligence::evaluate_pending_experiences_queued(
            &state.agent_db,&state.agent_writer,128,
        ).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    }
    let limit = q.limit.unwrap_or(50).clamp(1, 100);
    let needle = q.q.as_deref().unwrap_or("").trim();
    if needle.len() > 512 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Experience search query exceeds 512 bytes",
        ));
    }
    let terms: Vec<String> = needle
        .split_whitespace()
        .map(|term| {
            term.trim_matches(|character: char| !character.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|term| term.chars().count() >= 2)
        .take(16)
        .collect();
    let rows:Vec<(String,String,String,String,String,String,String,f64,String,Option<String>,Option<String>,Option<String>,String,String,Option<i64>,String,f64)>=if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Experience repository is unavailable"))?.agent;
        sqlx::query("SELECT e.id,e.category,e.situation,e.decision,e.rationale,e.outcome,e.tags_json::text AS tags_json,e.confidence,e.created_at::text AS created_at,e.source_run_id,e.verification_run_id,e.artifact_path,e.artifact_sha256,e.verifier_identity,e.verified_at_unix,e.verification_status,GREATEST(0,EXTRACT(EPOCH FROM (now()-e.created_at))/86400.0)::double precision AS age_days FROM agent.cognitive_experiences e WHERE ($1::text IS NULL OR e.category=$1) AND COALESCE((SELECT lifecycle.state FROM agent.cognitive_experience_lifecycle_events lifecycle WHERE lifecycle.experience_id=e.id ORDER BY lifecycle.created_at_unix DESC,lifecycle.id DESC LIMIT 1),CASE WHEN e.verification_status='verified_success' THEN 'active' ELSE 'quarantined' END)='active' ORDER BY e.created_at DESC,e.id LIMIT 500")
            .bind(q.category.as_deref()).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .into_iter().map(|r|(r.get("id"),r.get("category"),r.get("situation"),r.get("decision"),r.get("rationale"),r.get("outcome"),r.get("tags_json"),r.get("confidence"),r.get("created_at"),r.get("source_run_id"),r.get("verification_run_id"),r.get("artifact_path"),r.get("artifact_sha256"),r.get("verifier_identity"),r.get("verified_at_unix"),r.get("verification_status"),r.get("age_days"))).collect()
    }else{
        sqlx::query("SELECT id,category,situation,decision,rationale,outcome,tags_json,confidence,created_at,source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,verified_at_unix,verification_status,MAX(0.0,julianday('now')-julianday(created_at)) AS age_days FROM cognitive_experiences WHERE (? IS NULL OR category=?) AND COALESCE((SELECT lifecycle.state FROM cognitive_experience_lifecycle_events lifecycle WHERE lifecycle.experience_id=cognitive_experiences.id ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1),'quarantined')='active' ORDER BY created_at DESC,id LIMIT 500")
            .bind(q.category.as_deref()).bind(q.category.as_deref()).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .into_iter().map(|r|(r.get("id"),r.get("category"),r.get("situation"),r.get("decision"),r.get("rationale"),r.get("outcome"),r.get("tags_json"),r.get("confidence"),r.get("created_at"),r.get("source_run_id"),r.get("verification_run_id"),r.get("artifact_path"),r.get("artifact_sha256"),r.get("verifier_identity"),r.get("verified_at_unix"),r.get("verification_status"),r.get("age_days"))).collect()
    };
    let mut ranked=Vec::<(f64,String,Value)>::new();
    for (id,category,situation,decision,rationale,outcome,tags,raw_confidence,created_at,source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,verified_at_unix,verification_status,age_days) in rows {
        let confidence=normalize_memory_confidence(raw_confidence);
        let outcome_class=experience_outcome_class_with_provenance(ExperienceOutcomeProvenance{
            outcome:&outcome,source_run_id:source_run_id.as_deref(),verification_run_id:verification_run_id.as_deref(),
            artifact_path:artifact_path.as_deref(),artifact_sha256:&artifact_sha256,verifier_identity:&verifier_identity,
            verified_at_unix,verification_status:&verification_status
        });
        let base_score=if terms.is_empty(){0.0}else{experience_relevance_score(ExperienceRelevanceInput{
            terms:&terms,category:&category,situation:&situation,decision:&decision,rationale:&rationale,outcome:&outcome,
            tags:&tags,confidence,age_days
        })};
        let tier=memory_tier(&category,&tags,confidence,outcome_class,age_days);
        let score=apply_experience_verification_weight(base_score,outcome_class)*memory_tier_weight(tier);
        if !terms.is_empty()&&score<=0.0{continue;}
        let parsed_tags=serde_json::from_str::<Value>(&tags).unwrap_or(json!([]));
        let item=json!({"id":id,"category":category,"situation":situation,"decision":decision,
            "memory_tier":tier,"consolidation_action":consolidation_action(tier),"rationale":rationale,
            "outcome":outcome,"outcome_class":outcome_class,"verification_status":verification_status,
            "verification_provenance_present":outcome_class=="verified_success",
            "reuse_policy":experience_reuse_policy(outcome_class),"tags":parsed_tags,
            "confidence":confidence,"created_at":created_at,"relevance_score":score});
        ranked.push((score,id,item));
    }
    if !terms.is_empty() {
        ranked.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
        });
    }
    let items: Vec<Value> = ranked
        .into_iter()
        .take(limit)
        .map(|(_, _, item)| item)
        .collect();
    Ok(Json(json!({
        "items":items,"limit":limit,"candidate_limit":500,
        "ranking":if terms.is_empty() {"recency"} else {"relevance_confidence_recency"},
        "policy":"Failed outcomes are anti-patterns; successful outcomes are reusable only when preconditions match."
    })))
}

#[derive(Deserialize)]
pub struct MemoryExportQuery {
    pub after_created_at: Option<String>,
    pub after_id: Option<String>,
    pub limit: Option<usize>,
}

fn validate_memory_export_query<'a>(
    after_created_at: Option<&'a str>,
    after_id: Option<&'a str>,
    limit: Option<usize>,
) -> Result<(usize, Option<&'a str>, Option<&'a str>), &'static str> {
    match (after_created_at, after_id) {
        (None, None) => Ok((limit.unwrap_or(25).clamp(1, 50), None, None)),
        (Some(created_at), Some(id))
            if !created_at.trim().is_empty()
                && created_at.len() <= 64
                && created_at.trim() == created_at
                && !id.trim().is_empty()
                && id.len() <= 128
                && id.trim() == id =>
        {
            Ok((limit.unwrap_or(25).clamp(1, 50), Some(created_at), Some(id)))
        }
        _ => Err(
            "after_created_at and after_id must be supplied together as bounded, trimmed cursor values",
        ),
    }
}

/// Exports source-of-truth cognitive memory and its lifecycle/audit history.
/// Derived hierarchy nodes and similarity edges are rebuildable projections.
pub async fn export_memories(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MemoryExportQuery>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        agent_control::require_control_auth(&headers)?;
        let (limit,after_created_at,after_id)=validate_memory_export_query(query.after_created_at.as_deref(),query.after_id.as_deref(),query.limit)
            .map_err(|message|err(StatusCode::BAD_REQUEST,message))?;
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Memory repository is unavailable"))?.agent;
        let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let rows=sqlx::query("SELECT id,category,situation,decision,rationale,outcome,tags_json,confidence,created_at::text AS created_at,source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,verified_at_unix,verification_status FROM agent.cognitive_experiences WHERE ($1::timestamptz IS NULL OR created_at>$1::timestamptz OR (created_at=$1::timestamptz AND id>$2)) ORDER BY created_at,id LIMIT $3")
            .bind(after_created_at).bind(after_id).bind((limit+1) as i64).fetch_all(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let has_more=rows.len()>limit;
        let rows=rows.into_iter().take(limit).collect::<Vec<_>>();
        let next_cursor=if has_more{rows.last().map(|r|(r.get::<String,_>("created_at"),r.get::<String,_>("id")))}else{None};
        let next_after_created_at=next_cursor.as_ref().map(|v|v.0.clone());
        let next_after_id=next_cursor.map(|v|v.1);
        let mut experiences=Vec::with_capacity(rows.len());
        for row in rows {
            let id:String=row.get("id");
            let events=sqlx::query("SELECT id,state,reason,evidence_json,evaluated_by,created_at_unix FROM agent.cognitive_experience_lifecycle_events WHERE experience_id=$1 ORDER BY created_at_unix DESC,id DESC LIMIT 51")
                .bind(&id).fetch_all(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            let lifecycle_events_truncated=events.len()>50;
            let lifecycle_events=events.into_iter().take(50).map(|event|json!({
                "id":event.get::<String,_>("id"),"state":event.get::<String,_>("state"),
                "reason":event.get::<String,_>("reason"),"evidence":event.get::<Value,_>("evidence_json"),
                "evaluated_by":event.get::<String,_>("evaluated_by"),"created_at_unix":event.get::<i64,_>("created_at_unix")
            })).collect::<Vec<_>>();
            experiences.push(json!({
                "id":id,"category":row.get::<String,_>("category"),"situation":row.get::<String,_>("situation"),
                "decision":row.get::<String,_>("decision"),"rationale":row.get::<String,_>("rationale"),
                "outcome":row.get::<String,_>("outcome"),"tags":row.get::<Value,_>("tags_json"),
                "confidence":normalize_memory_confidence(row.get("confidence")),"created_at":row.get::<String,_>("created_at"),
                "source_run_id":row.get::<Option<String>,_>("source_run_id"),
                "verification_run_id":row.get::<Option<String>,_>("verification_run_id"),
                "artifact_path":row.get::<Option<String>,_>("artifact_path"),
                "artifact_sha256":row.get::<String,_>("artifact_sha256"),"verifier_identity":row.get::<String,_>("verifier_identity"),
                "verified_at_unix":row.get::<Option<i64>,_>("verified_at_unix"),
                "verification_status":row.get::<String,_>("verification_status"),
                "lifecycle_events":lifecycle_events,"lifecycle_events_truncated":lifecycle_events_truncated
            }));
        }
        let profile_row=sqlx::query("SELECT personality_json,philosophy_json,communication_json,boundaries_json,updated_at::text AS updated_at FROM agent.cognitive_profiles WHERE id='default'")
            .fetch_optional(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let profile=profile_row.map(|r|json!({"personality":r.get::<Value,_>("personality_json"),
            "philosophy":r.get::<Value,_>("philosophy_json"),"communication":r.get::<Value,_>("communication_json"),
            "boundaries":r.get::<Value,_>("boundaries_json"),"updated_at":r.get::<String,_>("updated_at")}));
        let deletion_rows=sqlx::query("SELECT id,experience_id,category,lifecycle_event_count,actor,deleted_at_unix FROM agent.cognitive_experience_deletion_audit ORDER BY deleted_at_unix DESC,id DESC LIMIT 1001")
            .fetch_all(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let deletion_audit_truncated=deletion_rows.len()>1000;
        let deletion_audit=deletion_rows.into_iter().take(1000).map(|r|json!({
            "id":r.get::<String,_>("id"),"experience_id":r.get::<String,_>("experience_id"),
            "category":r.get::<String,_>("category"),"lifecycle_event_count":r.get::<i64,_>("lifecycle_event_count"),
            "actor":r.get::<String,_>("actor"),"deleted_at_unix":r.get::<i64,_>("deleted_at_unix")
        })).collect::<Vec<_>>();
        tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let exported_at_unix=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        return Ok(Json(json!({"schema_version":1,"exported_at_unix":exported_at_unix,
            "scope":"cognitive_memory_source_of_truth","profile":profile,"experiences":experiences,
            "next_after_created_at":next_after_created_at,"next_after_id":next_after_id,"has_more":has_more,
            "deletion_audit":deletion_audit,"deletion_audit_truncated":deletion_audit_truncated,
            "storage":"postgresql","projection_policy":"Hierarchy nodes and similarity relations are rebuildable projections and are not included."})));
    }
    let (limit, after_created_at, after_id) = validate_memory_export_query(
        query.after_created_at.as_deref(),
        query.after_id.as_deref(),
        query.limit,
    )
    .map_err(|message| err(StatusCode::BAD_REQUEST, message))?;

    let mut tx = state
        .agent_db
        .begin()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let mut rows = sqlx::query(
        "SELECT id,category,situation,decision,rationale,outcome,tags_json,confidence,created_at,
                source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,
                verified_at_unix,verification_status
         FROM cognitive_experiences
         WHERE (? IS NULL OR created_at > ? OR (created_at = ? AND id > ?))
         ORDER BY created_at,id
         LIMIT ?",
    )
    .bind(after_created_at)
    .bind(after_created_at)
    .bind(after_created_at)
    .bind(after_id)
    .bind((limit + 1) as i64)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let has_more = rows.len() > limit;
    if has_more {
        let _ = rows.pop();
    }
    let next_cursor = if has_more {
        rows.last().map(|row| {
            (
                row.get::<String, _>("created_at"),
                row.get::<String, _>("id"),
            )
        })
    } else {
        None
    };
    let next_after_created_at = next_cursor
        .as_ref()
        .map(|(created_at, _)| created_at.clone());
    let next_after_id = next_cursor.map(|(_, id)| id);

    let mut experiences = Vec::with_capacity(rows.len());
    for row in rows {
        let id: String = row.get("id");
        let tags_json: String = row.get("tags_json");
        let tags = serde_json::from_str::<Value>(&tags_json).unwrap_or_else(|_| json!([]));
        let lifecycle_rows = sqlx::query(
            "SELECT id,state,reason,substr(evidence_json,1,4096) AS evidence_json,
                    length(evidence_json)>4096 AS evidence_truncated,evaluated_by,created_at_unix
             FROM cognitive_experience_lifecycle_events
             WHERE experience_id=?
             ORDER BY created_at_unix DESC,rowid DESC
             LIMIT 51",
        )
        .bind(&id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let lifecycle_events_truncated = lifecycle_rows.len() > 50;
        let lifecycle_events = lifecycle_rows
            .into_iter()
            .take(50)
            .map(|event| {
                let evidence_json: String = event.get("evidence_json");
                let evidence_truncated: bool = event.get("evidence_truncated");
                let evidence = if evidence_truncated {
                    json!({"truncated":true,"raw_prefix":evidence_json})
                } else {
                    serde_json::from_str::<Value>(&evidence_json)
                        .unwrap_or_else(|_| json!({"unparsed":evidence_json}))
                };
                json!({
                    "id":event.get::<String,_>("id"),
                    "state":event.get::<String,_>("state"),
                    "reason":event.get::<String,_>("reason"),
                    "evidence":evidence,
                    "evidence_truncated":evidence_truncated,
                    "evaluated_by":event.get::<String,_>("evaluated_by"),
                    "created_at_unix":event.get::<i64,_>("created_at_unix")
                })
            })
            .collect::<Vec<_>>();
        experiences.push(json!({
            "id":id,
            "category":row.get::<String,_>("category"),
            "situation":row.get::<String,_>("situation"),
            "decision":row.get::<String,_>("decision"),
            "rationale":row.get::<String,_>("rationale"),
            "outcome":row.get::<String,_>("outcome"),
            "tags":tags,
            "confidence":normalize_memory_confidence(row.get("confidence")),
            "created_at":row.get::<String,_>("created_at"),
            "source_run_id":row.get::<Option<String>,_>("source_run_id"),
            "verification_run_id":row.get::<Option<String>,_>("verification_run_id"),
            "artifact_path":row.get::<Option<String>,_>("artifact_path"),
            "artifact_sha256":row.get::<String,_>("artifact_sha256"),
            "verifier_identity":row.get::<String,_>("verifier_identity"),
            "verified_at_unix":row.get::<Option<i64>,_>("verified_at_unix"),
            "verification_status":row.get::<String,_>("verification_status"),
            "lifecycle_events":lifecycle_events,
            "lifecycle_events_truncated":lifecycle_events_truncated
        }));
    }

    let profile_row = sqlx::query(
        "SELECT personality_json,philosophy_json,communication_json,boundaries_json,updated_at
         FROM cognitive_profiles WHERE id='default'",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let profile = profile_row.map(|row| {
        let parse = |column: &str| {
            let raw: String = row.get(column);
            serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({}))
        };
        json!({
            "personality":parse("personality_json"),
            "philosophy":parse("philosophy_json"),
            "communication":parse("communication_json"),
            "boundaries":parse("boundaries_json"),
            "updated_at":row.get::<String,_>("updated_at")
        })
    });

    let deletion_rows = sqlx::query(
        "SELECT id,experience_id,category,lifecycle_event_count,actor,deleted_at_unix
         FROM cognitive_experience_deletion_audit
         ORDER BY deleted_at_unix DESC,id DESC
         LIMIT 1001",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let deletion_audit_truncated = deletion_rows.len() > 1000;
    let deletion_audit = deletion_rows
        .into_iter()
        .take(1000)
        .map(|row| {
            json!({
                "id":row.get::<String,_>("id"),
                "experience_id":row.get::<String,_>("experience_id"),
                "category":row.get::<String,_>("category"),
                "lifecycle_event_count":row.get::<i64,_>("lifecycle_event_count"),
                "actor":row.get::<String,_>("actor"),
                "deleted_at_unix":row.get::<i64,_>("deleted_at_unix")
            })
        })
        .collect::<Vec<_>>();

    tx.commit()
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let exported_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    Ok(Json(json!({
        "schema_version":1,
        "exported_at_unix":exported_at_unix,
        "scope":"cognitive_memory_source_of_truth",
        "profile":profile,
        "experiences":experiences,
        "next_after_created_at":next_after_created_at,
        "next_after_id":next_after_id,
        "has_more":has_more,
        "deletion_audit":deletion_audit,
        "deletion_audit_truncated":deletion_audit_truncated,
        "projection_policy":"Hierarchy nodes and similarity relations are rebuildable projections and are not included in this source-of-truth export."
    })))
}

pub async fn delete_experience(
    State(state): State<Arc<AppState>>,
    Path(experience_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        if experience_id.trim().is_empty()||experience_id.len()>128{return Err(err(StatusCode::BAD_REQUEST,"Invalid experience id"));}
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Cognitive Memory repository is unavailable"))?.agent;
        let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let row=sqlx::query("SELECT category,(SELECT COUNT(*) FROM agent.cognitive_experience_lifecycle_events lifecycle WHERE lifecycle.experience_id=experience.id) AS lifecycle_event_count FROM agent.cognitive_experiences experience WHERE id=$1 FOR UPDATE")
            .bind(&experience_id).fetch_optional(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .ok_or_else(||err(StatusCode::NOT_FOUND,"Cognitive experience not found"))?;
        let category:String=row.get("category");
        let lifecycle_event_count:i64=row.get("lifecycle_event_count");
        let audit_id=Uuid::new_v4().to_string();
        let deleted_at_unix=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        sqlx::query("INSERT INTO agent.cognitive_experience_deletion_audit(id,experience_id,category,lifecycle_event_count,actor,deleted_at_unix) VALUES($1,$2,$3,$4,'control_operator',$5)")
            .bind(&audit_id).bind(&experience_id).bind(&category).bind(lifecycle_event_count).bind(deleted_at_unix)
            .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let deleted=sqlx::query("DELETE FROM agent.cognitive_experiences WHERE id=$1").bind(&experience_id)
            .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        if deleted.rows_affected()!=1{return Err(err(StatusCode::CONFLICT,"Cognitive experience changed during deletion"));}
        tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        return Ok(Json(json!({"deleted":true,"experience_id":experience_id,"audit_id":audit_id,
            "lifecycle_event_count":lifecycle_event_count,"deleted_at_unix":deleted_at_unix,
            "storage":"postgresql","policy":"Deletion is explicit and leaves an immutable audit record."})));
    }
    if experience_id.trim().is_empty() || experience_id.len() > 128 {
        return Err(err(StatusCode::BAD_REQUEST, "Invalid experience id"));
    }

    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM cognitive_experiences WHERE id=?)")
            .bind(&experience_id)
            .fetch_one(&state.agent_db)
            .await
            .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if !exists {
        return Err(err(StatusCode::NOT_FOUND, "Cognitive experience not found"));
    }

    let audit_id = Uuid::new_v4().to_string();
    let deleted_at_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let write_result = state
        .agent_writer
        .execute(
            "cognitive-experience-delete",
            vec![
                crate::sqlite_writer::WriteStatement::new(
                    "INSERT INTO cognitive_experience_deletion_audit
                     (id,experience_id,category,lifecycle_event_count,actor,deleted_at_unix)
                     SELECT ?,id,category,
                         (SELECT COUNT(*) FROM cognitive_experience_lifecycle_events
                          WHERE experience_id=cognitive_experiences.id),
                         'control_operator',?
                     FROM cognitive_experiences WHERE id=?",
                    vec![
                        crate::sqlite_writer::SqliteValue::Text(audit_id.clone()),
                        crate::sqlite_writer::SqliteValue::Integer(deleted_at_unix),
                        crate::sqlite_writer::SqliteValue::Text(experience_id.clone()),
                    ],
                )
                .expect_rows_affected(1),
                crate::sqlite_writer::WriteStatement::new(
                    "DELETE FROM cognitive_experiences WHERE id=?",
                    vec![crate::sqlite_writer::SqliteValue::Text(
                        experience_id.clone(),
                    )],
                )
                .expect_rows_affected(1),
            ],
        )
        .await
        .map_err(|error| {
            let status = if error.contains("expected 1 affected row") {
                StatusCode::CONFLICT
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            err(status, error)
        })?;

    let lifecycle_event_count: i64 = sqlx::query_scalar(
        "SELECT lifecycle_event_count FROM cognitive_experience_deletion_audit WHERE id=?",
    )
    .bind(&audit_id)
    .fetch_one(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    Ok(Json(json!({
        "id":experience_id,
        "deleted":true,
        "lifecycle_events_retained":lifecycle_event_count,
        "write_request_id":write_result.request_id,
        "policy":"The source experience and cascading memory projection are deleted; append-only lifecycle history is retained as audit evidence."
    })))
}

fn independent_verification_runtime_evidence(source: &Value, verifier: &Value) -> bool {
    let source_url = source
        .get("runtime_url")
        .and_then(Value::as_str)
        .and_then(crate::agent_execution::canonical_runtime_identity);
    let verifier_url = verifier
        .get("runtime_url")
        .and_then(Value::as_str)
        .and_then(crate::agent_execution::canonical_runtime_identity);
    let source_model = source.get("selected_model").and_then(Value::as_str);
    let verifier_model = verifier.get("selected_model").and_then(Value::as_str);
    let source_hash = source.get("model_sha256").and_then(Value::as_str);
    let verifier_hash = verifier.get("model_sha256").and_then(Value::as_str);
    let valid_hash =
        |value: &str| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit());
    matches!((source_url, verifier_url), (Some(left), Some(right)) if left != right)
        && matches!((source_model, verifier_model), (Some(left), Some(right)) if !left.trim().is_empty() && !right.trim().is_empty() && left != right)
        && matches!((source_hash, verifier_hash), (Some(left), Some(right)) if valid_hash(left) && valid_hash(right) && !left.eq_ignore_ascii_case(right))
}

pub(crate) fn experience_provenance_is_valid(
    source_run_id: Option<&str>,
    verification_run_id: Option<&str>,
    artifact_path: Option<&str>,
    artifact_sha256: &str,
    verifier_identity: &str,
    verified_at_unix: Option<i64>,
    verification_status: &str,
) -> bool {
    let safe_artifact_path = artifact_path.is_some_and(is_safe_relative_artifact_path);
    verification_status == "verified"
        && source_run_id.is_some_and(|value| !value.trim().is_empty())
        && verification_run_id.is_some_and(|value| !value.trim().is_empty())
        && source_run_id != verification_run_id
        && safe_artifact_path
        && artifact_sha256.len() == 64
        && artifact_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        && !verifier_identity.trim().is_empty()
        && verified_at_unix.is_some_and(|value| value > 0)
}

/// Validate portable artifact paths before they reach Windows filesystem APIs.
/// Reject drive-qualified, UNC, rooted, traversal, and reserved-device paths.
fn is_safe_relative_artifact_path(value: &str) -> bool {
    if value.is_empty()
        || value.len() > 1024
        || value.contains('\\')
        || value.contains(':')
        || value.chars().any(char::is_control)
        || value.starts_with('/')
    {
        return false;
    }

    value.split('/').all(is_safe_portable_path_component)
}

fn is_safe_portable_path_component(component: &str) -> bool {
    if component.is_empty()
        || component == "."
        || component == ".."
        || component.ends_with('.')
        || component.ends_with(' ')
        || component
            .chars()
            .any(|character| matches!(character, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return false;
    }

    // Windows reserves these device names even when an extension is present.
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let numbered_device = ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(*prefix).is_some_and(|suffix| {
            matches!(suffix, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        })
    });
    !numbered_device
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
}

pub(crate) struct ExperienceOutcomeProvenance<'a> {
    pub(crate) outcome: &'a str,
    pub(crate) source_run_id: Option<&'a str>,
    pub(crate) verification_run_id: Option<&'a str>,
    pub(crate) artifact_path: Option<&'a str>,
    pub(crate) artifact_sha256: &'a str,
    pub(crate) verifier_identity: &'a str,
    pub(crate) verified_at_unix: Option<i64>,
    pub(crate) verification_status: &'a str,
}

pub(crate) fn experience_outcome_class_with_provenance(
    provenance: ExperienceOutcomeProvenance<'_>,
) -> &'static str {
    let ExperienceOutcomeProvenance {
        outcome,
        source_run_id,
        verification_run_id,
        artifact_path,
        artifact_sha256,
        verifier_identity,
        verified_at_unix,
        verification_status,
    } = provenance;
    let valid_provenance = experience_provenance_is_valid(
        source_run_id,
        verification_run_id,
        artifact_path,
        artifact_sha256,
        verifier_identity,
        verified_at_unix,
        verification_status,
    );
    if valid_provenance && experience_outcome_class(outcome) == "reported_success_unverified" {
        "verified_success"
    } else {
        experience_outcome_class(outcome)
    }
}

fn experience_outcome_class(outcome: &str) -> &'static str {
    let value = outcome.trim().to_lowercase();
    if value.is_empty() {
        return "unknown";
    }
    let failure_markers = [
        "failed",
        "failure",
        "rejected",
        "regression",
        "unresolved",
        "not fixed",
        "not resolved",
        "crash",
        "broken",
        "실패",
        "미해결",
        "거부",
        "회귀",
        "중단",
    ];
    let words: Vec<&str> = value
        .split(|character: char| !character.is_alphanumeric())
        .collect();
    let unnegated_error = words.iter().enumerate().any(|(index, word)| {
        matches!(*word, "error" | "errors")
            && !(index > 0 && matches!(words[index - 1], "no" | "without" | "zero"))
            && !(index + 1 < words.len() && words[index + 1] == "free")
    });
    if failure_markers.iter().any(|marker| value.contains(marker)) || unnegated_error {
        return "failure_or_unresolved";
    }
    let success_markers = [
        "succeeded",
        "success",
        "passed",
        "resolved",
        "fixed",
        "verified",
        "completed",
        "성공",
        "해결",
        "통과",
        "검증",
        "완료",
        "오류 없음",
        "에러 없음",
        "오류가 없습니다",
        "에러가 없습니다",
    ];
    if success_markers.iter().any(|marker| value.contains(marker)) {
        // Free-form user/agent text is a claim, not verification provenance.
        // Only evidence-backed internal workflows may promote an experience.
        return "reported_success_unverified";
    }
    "unknown"
}

/// Normalize persisted confidence at the database boundary.
/// Legacy/corrupt rows may contain non-finite or out-of-range values; keep
/// retrieval, hierarchy decisions, and JSON projections deterministic.
fn normalize_memory_confidence(confidence: f64) -> f64 {
    if confidence.is_finite() {
        confidence.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Derived hierarchy for experiences. Promotion is deliberately conservative:
/// procedural and semantic tiers require independently verified provenance.
fn memory_tier(
    category: &str,
    tags: &str,
    confidence: f64,
    outcome_class: &str,
    age_days: f64,
) -> &'static str {
    let labels = format!("{} {}", category, tags).to_lowercase();
    let age = if age_days.is_finite() {
        age_days.max(0.0)
    } else {
        f64::INFINITY
    };
    if age >= 365.0 && confidence < 0.25 {
        return "archival_candidate";
    }
    if age <= 7.0 {
        return "working";
    }
    if outcome_class == "verified_success"
        && confidence >= 0.7
        && [
            "procedure",
            "procedural",
            "workflow",
            "runbook",
            "howto",
            "recipe",
            "절차",
            "작업순서",
        ]
        .iter()
        .any(|term| labels.contains(term))
    {
        return "procedural";
    }
    if outcome_class == "verified_success"
        && confidence >= 0.8
        && [
            "knowledge",
            "fact",
            "concept",
            "reference",
            "architecture",
            "개념",
            "지식",
            "원리",
        ]
        .iter()
        .any(|term| labels.contains(term))
    {
        return "semantic";
    }
    "episodic"
}

/// Lifecycle archival is a retention state; archival_candidate is the
/// corresponding hierarchy tier. Quarantined experiences are never projected.
fn memory_tier_for_lifecycle(
    lifecycle_state: &str,
    category: &str,
    tags: &str,
    confidence: f64,
    outcome_class: &str,
    age_days: f64,
) -> &'static str {
    if lifecycle_state == "archived" {
        "archival_candidate"
    } else {
        memory_tier(category, tags, confidence, outcome_class, age_days)
    }
}

/// Conservative temporal retention score for memory prioritization.
/// This score never changes verification status or promotes a memory tier.
fn memory_retention_score(tier: &str, confidence: f64, outcome_class: &str, age_days: f64) -> f64 {
    let half_life_days = match tier {
        "working" => 3.0,
        "episodic" => 90.0,
        "semantic" => 730.0,
        "procedural" => 1095.0,
        "archival_candidate" => 30.0,
        _ => 90.0,
    };
    let age = if age_days.is_finite() {
        age_days.max(0.0)
    } else {
        36500.0
    };
    // SQLite REAL values and legacy rows may contain non-finite confidence values.
    // Keep retention metadata JSON-safe and fail conservatively instead of propagating NaN.
    let confidence = if confidence.is_finite() {
        confidence.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let confidence_weight = 0.25 + 0.75 * confidence;
    let evidence_weight = match outcome_class {
        "verified_success" => 1.0,
        "failure_or_unresolved" => 0.8,
        "reported_success_unverified" => 0.65,
        _ => 0.5,
    };
    (confidence_weight * evidence_weight * (-std::f64::consts::LN_2 * age / half_life_days).exp())
        .clamp(0.0, 1.0)
}

fn memory_signature_tokens(content: &Value) -> std::collections::BTreeSet<String> {
    let representation = content.get("representation").unwrap_or(content);
    let fields = [
        "preconditions",
        "situation",
        "steps",
        "statement",
        "decision",
        "context",
        "rationale",
        "supporting_rationale",
        "verification",
        "outcome",
    ];
    fields
        .iter()
        .filter_map(|field| representation.get(*field).and_then(Value::as_str))
        .flat_map(|value| value.split(|character: char| !character.is_alphanumeric()))
        .map(str::to_lowercase)
        .filter(|token| token.chars().count() >= 3)
        .filter(|token| {
            !matches!(
                token.as_str(),
                "the"
                    | "and"
                    | "for"
                    | "with"
                    | "from"
                    | "this"
                    | "that"
                    | "then"
                    | "when"
                    | "where"
                    | "into"
                    | "after"
                    | "before"
                    | "should"
                    | "will"
                    | "are"
                    | "was"
                    | "were"
                    | "has"
                    | "have"
                    | "had"
            )
        })
        .collect()
}

fn memory_field_tokens(content: &Value, fields: &[&str]) -> std::collections::BTreeSet<String> {
    let representation = content.get("representation").unwrap_or(content);
    fields
        .iter()
        .filter_map(|field| representation.get(*field).and_then(Value::as_str))
        .flat_map(|value| value.split(|character: char| !character.is_alphanumeric()))
        .map(str::to_lowercase)
        .filter(|token| token.chars().count() >= 3)
        .collect()
}

fn memory_field_similarity(left: &Value, right: &Value, fields: &[&str]) -> f64 {
    let left_tokens = memory_field_tokens(left, fields);
    let right_tokens = memory_field_tokens(right, fields);
    let union = left_tokens.union(&right_tokens).count();
    if union == 0 {
        return 0.0;
    }
    left_tokens.intersection(&right_tokens).count() as f64 / union as f64
}

fn memory_outcomes_conflict(left: &str, right: &str) -> bool {
    matches!(
        (left, right),
        ("verified_success", "failure_or_unresolved")
            | ("failure_or_unresolved", "verified_success")
    )
}

/// Deterministic lexical similarity used only to create navigable memory links.
/// It never merges or deletes source experiences.
fn memory_similarity(left: &Value, right: &Value) -> f64 {
    let left_tokens = memory_signature_tokens(left);
    let right_tokens = memory_signature_tokens(right);
    if left_tokens.is_empty() || right_tokens.is_empty() {
        return 0.0;
    }
    let intersection = left_tokens.intersection(&right_tokens).count();
    let union = left_tokens.union(&right_tokens).count();
    if union == 0 {
        0.0
    } else {
        intersection as f64 / union as f64
    }
}

fn memory_category_key(category: &str) -> String {
    // The readable slug is intentionally not an identity: punctuation removal
    // and truncation can make distinct categories collide. Include a stable
    // digest of the normalized source so persisted category nodes never alias.
    let normalized = category
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut slug = normalized
        .chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .collect::<String>();
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    let slug = slug.trim_matches('-');
    let readable = if slug.is_empty() {
        "uncategorized"
    } else {
        slug
    };
    let digest = hex::encode(Sha256::digest(normalized.as_bytes()));
    let prefix = readable.chars().take(35).collect::<String>();
    format!("{prefix}-{}", &digest[..24])
}

fn memory_tier_weight(tier: &str) -> f64 {
    match tier {
        "procedural" => 1.15,
        "semantic" => 1.10,
        "working" => 1.0,
        "episodic" => 0.95,
        "archival_candidate" => 0.5,
        _ => 1.0,
    }
}

fn consolidation_action(tier: &str) -> &'static str {
    match tier {
        "working" => "retain_in_working_memory",
        "episodic" => "retain_as_episodic_memory",
        "semantic" => "eligible_for_semantic_consolidation",
        "procedural" => "eligible_for_procedural_consolidation",
        "archival_candidate" => "review_for_archival",
        _ => "retain_as_episodic_memory",
    }
}

fn experience_reuse_policy(outcome_class: &str) -> &'static str {
    match outcome_class {
        "verified_success" => "reuse_only_when_the_current_context_and_preconditions_match",
        "reported_success_unverified" => {
            "contextual_example_only; success is reported but has no verification provenance"
        }
        "failure_or_unresolved" => {
            "treat_as_an_anti-pattern_and_do_not_repeat_without_new_evidence"
        }
        _ => "contextual_example_only; independently_verify_before_reuse",
    }
}

/// Rank experiences by lexical relevance, confidence and age.
fn count_lexical_term_matches(text: &str, term: &str) -> usize {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|token| !token.is_empty() && token.to_lowercase() == term)
        .count()
}

struct ExperienceRelevanceInput<'a> {
    terms: &'a [String],
    category: &'a str,
    situation: &'a str,
    decision: &'a str,
    rationale: &'a str,
    outcome: &'a str,
    tags: &'a str,
    confidence: f64,
    age_days: f64,
}

fn experience_relevance_score(input: ExperienceRelevanceInput<'_>) -> f64 {
    let ExperienceRelevanceInput {
        terms,
        category,
        situation,
        decision,
        rationale,
        outcome,
        tags,
        confidence,
        age_days,
    } = input;
    let mut score = 0.0;
    for term in terms {
        score += count_lexical_term_matches(category, term) as f64 * 1.5;
        score += count_lexical_term_matches(situation, term) as f64;
        score += count_lexical_term_matches(decision, term) as f64 * 1.25;
        score += count_lexical_term_matches(rationale, term) as f64;
        score += count_lexical_term_matches(outcome, term) as f64 * 0.75;
        score += count_lexical_term_matches(tags, term) as f64 * 2.0;
    }
    if score <= 0.0 {
        return 0.0;
    }
    // Treat malformed confidence as the conservative floor so one bad row
    // cannot poison ranking comparisons with NaN.
    let confidence = if confidence.is_finite() {
        confidence.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let confidence_weight = 0.5 + confidence;
    let outcome_weight = match experience_outcome_class(outcome) {
        "verified_success" => 1.15,
        "failure_or_unresolved" => 1.05,
        _ => 0.85,
    };
    let age = if age_days.is_finite() {
        age_days.max(0.0)
    } else {
        3650.0
    };
    let recency_weight = 1.0 / (1.0 + age / 90.0);
    score * confidence_weight * recency_weight * outcome_weight
}

/// Applies the verified-success ranking bonus only after provenance validation.
/// Free-text success claims retain the conservative base score.
fn apply_experience_verification_weight(score: f64, outcome_class: &str) -> f64 {
    if outcome_class == "verified_success" {
        score * (1.15 / 0.85)
    } else {
        score
    }
}

#[cfg(test)]
mod memory_export_tests {
    #[test]
    fn export_cursor_and_page_size_are_bounded() {
        let (limit, created_cursor, id_cursor) =
            super::validate_memory_export_query(None, None, None).unwrap();
        assert_eq!(limit, 25);
        assert_eq!(created_cursor, None);
        assert_eq!(id_cursor, None);

        let (limit, created_cursor, id_cursor) = super::validate_memory_export_query(
            Some("2026-12-07 12:00:00"),
            Some("memory-100"),
            Some(500),
        )
        .unwrap();
        assert_eq!(limit, 50);
        assert_eq!(created_cursor, Some("2026-12-07 12:00:00"));
        assert_eq!(id_cursor, Some("memory-100"));

        assert!(super::validate_memory_export_query(Some(" "), None, None).is_err());
        assert!(super::validate_memory_export_query(None, Some("memory-1"), None).is_err());
        assert!(super::validate_memory_export_query(Some("padded "), Some("id"), None).is_err());
        assert!(super::validate_memory_export_query(
            Some("2026-12-07"),
            Some(&"x".repeat(129)[..]),
            None
        )
        .is_err());
        assert_eq!(
            super::validate_memory_export_query(None, None, Some(0))
                .unwrap()
                .0,
            1
        );
    }
}

#[cfg(test)]
mod verified_experience_schema_migration_tests {
    use super::ensure_verified_experience_columns;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn adds_provenance_columns_without_changing_legacy_experiences_and_is_idempotent() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"CREATE TABLE cognitive_experiences(
                id TEXT PRIMARY KEY,
                category TEXT NOT NULL,
                situation TEXT NOT NULL,
                decision TEXT NOT NULL,
                rationale TEXT NOT NULL DEFAULT '',
                outcome TEXT NOT NULL DEFAULT '',
                tags_json TEXT NOT NULL DEFAULT '[]',
                confidence REAL NOT NULL DEFAULT 0.5,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            INSERT INTO cognitive_experiences(id,category,situation,decision)
            VALUES('legacy','systems','old situation','old decision');"#,
        )
        .execute(&pool)
        .await
        .unwrap();

        ensure_verified_experience_columns(&pool).await.unwrap();
        ensure_verified_experience_columns(&pool).await.unwrap();

        let row = sqlx::query(
            "SELECT source_run_id,verification_run_id,artifact_path,artifact_sha256,
                    verifier_identity,verified_at_unix,verification_status
             FROM cognitive_experiences WHERE id='legacy'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        use sqlx::Row;
        assert!(row.get::<Option<String>, _>("source_run_id").is_none());
        assert!(row
            .get::<Option<String>, _>("verification_run_id")
            .is_none());
        assert!(row.get::<Option<String>, _>("artifact_path").is_none());
        assert!(row.get::<Option<String>, _>("artifact_sha256").is_none());
        assert!(row.get::<Option<String>, _>("verifier_identity").is_none());
        assert!(row.get::<Option<i64>, _>("verified_at_unix").is_none());
        assert_eq!(row.get::<String, _>("verification_status"), "unverified");

        sqlx::query(
            "INSERT INTO cognitive_experiences(
                id,category,situation,decision,source_run_id,verification_run_id,
                artifact_path,artifact_sha256,verifier_identity,verified_at_unix,verification_status
             ) VALUES('verified','systems','situation','decision','source','verify',
                      'artifacts/test.log',?, 'Reviewer',190,'verified_success')",
        )
        .bind("a".repeat(64))
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
}

#[cfg(test)]
mod verified_experience_provenance_tests {
    use super::validate_verified_experience_provenance;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn verified_memory_requires_real_runs_role_identity_and_snapshot_hash() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"CREATE TABLE agent_runs(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                started_at_unix INTEGER NOT NULL,finished_at_unix INTEGER
             );
             CREATE TABLE agent_run_role_states(
                run_id TEXT NOT NULL,project_id TEXT NOT NULL,role TEXT NOT NULL,
                status TEXT NOT NULL,output_json TEXT NOT NULL,updated_at_unix INTEGER NOT NULL
             );
             CREATE TABLE snapshots(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL
             );
             CREATE TABLE snapshot_files(
                snapshot_id TEXT NOT NULL,path TEXT NOT NULL,blob_sha256 TEXT NOT NULL
             );
             INSERT INTO agent_runs VALUES
                ('source','project-1','completed',100,150),
                ('verify','project-1','completed',160,200);
             INSERT INTO agent_run_role_states VALUES
                ('source','project-1','Developer','completed',
                 '{"runtime_execution":{"runtime_url":"http://127.0.0.1:11434/v1","selected_model":"developer-model","model_sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}}',150),
                ('verify','project-1','Reviewer','completed',
                 '{"runtime_execution":{"identity_verified":true,"runtime_url":"http://127.0.0.1:11435/v1","selected_model":"reviewer-model","model_sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"},"specialist_findings":{"status":"validated","findings":[{"evidence_refs":[{"locator":"src/main.rs","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}]}}',200);
             INSERT INTO snapshots VALUES('snapshot','project-1','complete',140);
             INSERT INTO snapshot_files VALUES(
                'snapshot','src/main.rs',
                'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
             );"#,
        )
        .execute(&pool)
        .await
        .unwrap();

        let project = validate_verified_experience_provenance(
            &pool,
            "source",
            "verify",
            "src/main.rs",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "Reviewer",
            190,
        )
        .await
        .unwrap();
        assert_eq!(project, "project-1");

        let wrong_hash = validate_verified_experience_provenance(
            &pool,
            "source",
            "verify",
            "src/main.rs",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "Reviewer",
            190,
        )
        .await
        .unwrap_err();
        assert!(wrong_hash.contains("SHA-256"));

        sqlx::query("UPDATE agent_run_role_states SET output_json='{}' WHERE run_id='verify'")
            .execute(&pool)
            .await
            .unwrap();
        let unverified_runtime = validate_verified_experience_provenance(
            &pool,
            "source",
            "verify",
            "src/main.rs",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "Reviewer",
            190,
        )
        .await
        .unwrap_err();
        assert!(unverified_runtime.contains("runtime identity"));
        pool.close().await;
    }
}

#[cfg(test)]
mod memory_category_tests {
    #[test]
    fn consolidation_cursor_requires_a_complete_bounded_pair() {
        assert!(super::validate_consolidation_cursor(None, None).is_ok());
        assert!(super::validate_consolidation_cursor(
            Some("2026-12-02 09:00:00"),
            Some("experience-1")
        )
        .is_ok());
        assert!(super::validate_consolidation_cursor(Some("2026-12-02 09:00:00"), None).is_err());
        assert!(super::validate_consolidation_cursor(None, Some("experience-1")).is_err());
        assert!(super::validate_consolidation_cursor(Some(" "), Some("experience-1")).is_err());
        assert!(
            super::validate_consolidation_cursor(Some("2026-12-02"), Some(&"x".repeat(129)))
                .is_err()
        );
    }

    #[test]
    fn category_keys_are_stable_bounded_and_collision_resistant() {
        let rust = super::memory_category_key("Rust Systems");
        assert_eq!(rust, super::memory_category_key(" rust   systems "));
        assert!(rust.starts_with("rust-systems-"));
        assert!(super::memory_category_key("  ").starts_with("uncategorized-"));
        assert!(super::memory_category_key(&"A".repeat(100)).len() <= 60);
        assert_ne!(
            super::memory_category_key(&format!("{}alpha", "x".repeat(80))),
            super::memory_category_key(&format!("{}beta", "x".repeat(80))),
            "long category names with the same visible prefix must not alias"
        );
        assert_ne!(
            super::memory_category_key("network/security"),
            super::memory_category_key("network security"),
            "normalization collisions must be disambiguated by the digest"
        );
    }
}

#[cfg(test)]
mod similarity_link_tests {
    use serde_json::json;

    #[test]
    fn lexical_similarity_links_related_experiences_without_merging_them() {
        let left = json!({"representation":{"situation":"cargo build fails with missing feature","decision":"enable the required feature flag"}});
        let related = json!({"representation":{"situation":"cargo build fails due to missing feature","decision":"enable the required feature flag"}});
        let unrelated = json!({"representation":{"situation":"piano practice scales","decision":"adjust wrist posture"}});
        assert!(super::memory_similarity(&left, &related) >= 0.82);
        assert_eq!(super::memory_similarity(&left, &unrelated), 0.0);
    }

    #[test]
    fn empty_memory_signatures_never_create_similarity_links() {
        assert_eq!(super::memory_similarity(&json!({}), &json!({})), 0.0);
    }
}

#[cfg(test)]
mod retention_score_tests {
    #[test]
    fn retention_decays_with_age_and_respects_evidence_confidence() {
        let fresh = super::memory_retention_score("episodic", 0.9, "verified_success", 0.0);
        let old = super::memory_retention_score("episodic", 0.9, "verified_success", 180.0);
        let unverified =
            super::memory_retention_score("episodic", 0.9, "reported_success_unverified", 0.0);
        assert!(fresh > old);
        assert!(fresh > unverified);
        assert!((0.0..=1.0).contains(&old));
    }

    #[test]
    fn non_finite_age_is_conservatively_expired() {
        let score = super::memory_retention_score("episodic", 1.0, "verified_success", f64::NAN);
        assert!(score < 0.001);
    }

    #[test]
    fn non_finite_confidence_uses_the_conservative_finite_floor() {
        let baseline = super::memory_retention_score("episodic", 0.0, "verified_success", 0.0);
        for confidence in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let score =
                super::memory_retention_score("episodic", confidence, "verified_success", 0.0);
            assert!(score.is_finite());
            assert_eq!(score, baseline);
        }
    }
}

#[cfg(test)]
mod provenance_gate_tests {
    #[test]
    fn memory_promotion_requires_independent_verified_run_and_safe_artifact_lineage() {
        let digest = "a".repeat(64);
        let valid = super::experience_provenance_is_valid(
            Some("run-source"),
            Some("run-verifier"),
            Some("artifacts/build.log"),
            &digest,
            "independent-verifier",
            Some(1_800_000_000),
            "verified",
        );
        assert!(valid);

        assert!(!super::experience_provenance_is_valid(
            Some("same-run"),
            Some("same-run"),
            Some("artifacts/build.log"),
            &digest,
            "independent-verifier",
            Some(1_800_000_000),
            "verified",
        ));
        assert!(!super::experience_provenance_is_valid(
            Some("run-source"),
            Some("run-verifier"),
            Some("../outside/build.log"),
            &digest,
            "independent-verifier",
            Some(1_800_000_000),
            "verified",
        ));
        for unsafe_path in [
            "C:\\outside\\build.log",
            "C:/outside/build.log",
            "\\\\server\\share\\artifact.bin",
            "artifacts/../outside.log",
            "artifacts//build.log",
            "./artifacts/build.log",
            "artifacts/build.log:stream",
            "artifacts/CON.txt",
            "artifacts/com1.log",
            "artifacts/invalid?.log",
            "artifacts/trailing.",
            "artifacts/trailing ",
        ] {
            assert!(
                !super::is_safe_relative_artifact_path(unsafe_path),
                "unsafe path accepted: {unsafe_path}"
            );
        }
        assert!(super::is_safe_relative_artifact_path("artifacts/build.log"));
        assert!(!super::experience_provenance_is_valid(
            Some("run-source"),
            Some("run-verifier"),
            Some("artifacts/build.log"),
            "not-a-sha256",
            "independent-verifier",
            Some(1_800_000_000),
            "verified",
        ));
        assert!(!super::experience_provenance_is_valid(
            Some("run-source"),
            Some("run-verifier"),
            Some("artifacts/build.log"),
            &digest,
            "independent-verifier",
            Some(1_800_000_000),
            "unverified",
        ));
    }
}

#[cfg(test)]
mod independent_verification_runtime_tests {
    use super::*;
    use serde_json::json;

    fn runtime(url: &str, model: &str, hash: &str) -> Value {
        json!({
            "runtime_url":url,
            "selected_model":model,
            "model_sha256":hash,
            "identity_verified":true
        })
    }

    #[test]
    fn verifier_must_cite_the_exact_artifact_digest() {
        let digest = "a".repeat(64);
        let output = json!({
            "specialist_findings":{
                "status":"validated",
                "findings":[{
                    "evidence_refs":[
                        {"kind":"file","locator":"src/lib.rs","sha256":digest.clone()}
                    ]
                }]
            }
        });
        assert!(verifier_output_cites_artifact(
            &output,
            "src/lib.rs",
            &digest
        ));
        assert!(!verifier_output_cites_artifact(
            &output,
            "src/main.rs",
            &digest
        ));
        assert!(!verifier_output_cites_artifact(
            &output,
            "src/lib.rs",
            &"b".repeat(64)
        ));

        let unverified = json!({
            "specialist_findings":{
                "status":"evidence_unverified",
                "findings":[{
                    "evidence_refs":[
                        {"kind":"file","locator":"src/lib.rs","sha256":digest.clone()}
                    ]
                }]
            }
        });
        assert!(!verifier_output_cites_artifact(
            &unverified,
            "src/lib.rs",
            &digest
        ));
    }

    #[test]
    fn independent_verifier_requires_distinct_runtime_model_and_weights() {
        let source = runtime(
            "https://developer.example/v1",
            "developer-model",
            &"a".repeat(64),
        );
        let verifier = runtime(
            "https://reviewer.example/v1",
            "reviewer-model",
            &"b".repeat(64),
        );
        assert!(independent_verification_runtime_evidence(
            &source, &verifier
        ));
    }

    #[test]
    fn same_runtime_is_not_independent_even_when_model_id_and_hash_differ() {
        let source = runtime(
            "https://shared.example/v1",
            "developer-model",
            &"a".repeat(64),
        );
        let verifier = runtime(
            "https://shared.example/v1/",
            "reviewer-model",
            &"b".repeat(64),
        );
        assert!(!independent_verification_runtime_evidence(
            &source, &verifier
        ));
    }

    #[test]
    fn same_model_or_same_weights_are_not_independent() {
        let source = runtime("https://developer.example", "same-model", &"a".repeat(64));
        let same_model = runtime("https://reviewer.example", "same-model", &"b".repeat(64));
        let same_weights = runtime("https://reviewer.example", "other-model", &"A".repeat(64));
        assert!(!independent_verification_runtime_evidence(
            &source,
            &same_model
        ));
        assert!(!independent_verification_runtime_evidence(
            &source,
            &same_weights
        ));
    }

    #[test]
    fn missing_or_malformed_runtime_fingerprint_fails_closed() {
        let source = runtime("https://developer.example", "developer-model", "missing");
        let verifier = runtime(
            "https://reviewer.example",
            "reviewer-model",
            &"b".repeat(64),
        );
        assert!(!independent_verification_runtime_evidence(
            &source, &verifier
        ));
    }
}

#[cfg(test)]
mod verification_weight_tests {
    #[test]
    fn only_provenance_verified_success_receives_reuse_ranking_bonus() {
        let reported =
            super::apply_experience_verification_weight(10.0, "reported_success_unverified");
        let verified = super::apply_experience_verification_weight(10.0, "verified_success");
        let failed = super::apply_experience_verification_weight(10.0, "failure_or_unresolved");
        assert_eq!(reported, 10.0);
        assert!(verified > reported);
        assert_eq!(failed, 10.0);
    }
}

/// Combines the explicit profile with a bounded lexical sample of recorded experiences.
pub async fn build_context(pool: sqlx::SqlitePool, question: String) -> String {
    let mut sections = Vec::<String>::new();
    let Ok(mut connection) = pool.acquire().await else {
        return String::new();
    };
    if let Ok(Some(row)) = sqlx::query(
        "SELECT personality_json, philosophy_json, communication_json, boundaries_json
         FROM cognitive_profiles WHERE id = 'default'",
    )
    .fetch_optional(&mut *connection)
    .await
    {
        let mut profile = serde_json::Map::new();
        for (key, column) in [
            ("personality", "personality_json"),
            ("philosophy", "philosophy_json"),
            ("communication", "communication_json"),
            ("boundaries", "boundaries_json"),
        ] {
            let raw: String = row.get(column);
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                profile.insert(key.to_string(), value);
            }
        }
        if !profile.is_empty() {
            sections.push(format!(
                "User-authored Cognitive Profile: {}",
                Value::Object(profile)
            ));
        }
    }
    let mut seen_terms = std::collections::HashSet::new();
    let terms: Vec<String> = question
        .split_whitespace()
        .map(|term| {
            term.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|term| {
            let length = term.chars().count();
            (2..=64).contains(&length) && seen_terms.insert(term.clone())
        })
        .take(12)
        .collect();
    if !terms.is_empty() {
        let mut retrieval_sql = String::from(
            "SELECT id, category, situation, decision, rationale, outcome, tags_json, confidence,
                    source_run_id,verification_run_id,artifact_path,artifact_sha256,verifier_identity,
                    verified_at_unix,verification_status,
                    MAX(0.0, julianday('now') - julianday(created_at)) AS age_days
             FROM cognitive_experiences
             WHERE COALESCE((
               SELECT lifecycle.state FROM cognitive_experience_lifecycle_events AS lifecycle
               WHERE lifecycle.experience_id=cognitive_experiences.id
               ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
             ),'quarantined')='active' AND ("
        );
        for (index, _) in terms.iter().enumerate() {
            if index > 0 {
                retrieval_sql.push_str(" OR ");
            }
            retrieval_sql.push_str(
                "(instr(lower(category),?)>0 OR instr(lower(tags_json),?)>0 OR instr(lower(situation),?)>0 OR instr(lower(decision),?)>0 OR instr(lower(rationale),?)>0 OR instr(lower(outcome),?)>0)"
            );
        }
        retrieval_sql.push_str(") ORDER BY created_at DESC,id LIMIT 128");
        let mut retrieval_query = sqlx::query(&retrieval_sql);
        for term in &terms {
            let term = term.to_lowercase();
            for _ in 0..6 {
                retrieval_query = retrieval_query.bind(term.clone());
            }
        }
        if let Ok(rows) = retrieval_query.fetch_all(&mut *connection).await {
            let mut ranked = Vec::<(f64, String, String)>::new();
            for row in rows {
                let id: String = row.get("id");
                let category: String = row.get("category");
                let situation: String = row.get("situation");
                let decision: String = row.get("decision");
                let rationale: String = row.get("rationale");
                let outcome: String = row.get("outcome");
                let tags: String = row.get("tags_json");
                let confidence: f64 = normalize_memory_confidence(row.get("confidence"));
                let age_days: f64 = row.try_get("age_days").unwrap_or(3650.0);
                let outcome_class =
                    experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
                        outcome: &outcome,
                        source_run_id: row
                            .try_get::<Option<String>, _>("source_run_id")
                            .ok()
                            .flatten()
                            .as_deref(),
                        verification_run_id: row
                            .try_get::<Option<String>, _>("verification_run_id")
                            .ok()
                            .flatten()
                            .as_deref(),
                        artifact_path: row
                            .try_get::<Option<String>, _>("artifact_path")
                            .ok()
                            .flatten()
                            .as_deref(),
                        artifact_sha256: row
                            .try_get::<String, _>("artifact_sha256")
                            .unwrap_or_default()
                            .as_str(),
                        verifier_identity: row
                            .try_get::<String, _>("verifier_identity")
                            .unwrap_or_default()
                            .as_str(),
                        verified_at_unix: row
                            .try_get::<Option<i64>, _>("verified_at_unix")
                            .ok()
                            .flatten(),
                        verification_status: row
                            .try_get::<String, _>("verification_status")
                            .unwrap_or_else(|_| "unverified".into())
                            .as_str(),
                    });
                let base_score = experience_relevance_score(ExperienceRelevanceInput {
                    terms: &terms,
                    category: &category,
                    situation: &situation,
                    decision: &decision,
                    rationale: &rationale,
                    outcome: &outcome,
                    tags: &tags,
                    confidence,
                    age_days,
                });
                let tier = memory_tier(&category, &tags, confidence, outcome_class, age_days);
                let retention_score =
                    memory_retention_score(tier, confidence, outcome_class, age_days);
                let score = apply_experience_verification_weight(base_score, outcome_class)
                    * memory_tier_weight(tier)
                    * (0.5 + 0.5 * retention_score);
                if score > 0.0 && confidence >= 0.2 {
                    let example = json!({
                        "category":category, "situation":situation, "decision":decision,
                        "memory_tier":tier,"retention_score":retention_score,"consolidation_action":consolidation_action(tier),
                        "rationale":rationale, "outcome":outcome, "outcome_class":outcome_class,
                        "reuse_policy":experience_reuse_policy(outcome_class),
                        "confidence":confidence,
                        "tags":serde_json::from_str::<Value>(&tags).unwrap_or(json!([]))
                    });
                    ranked.push((score, id, example.to_string()));
                }
            }
            ranked.sort_by(|a, b| {
                b.0.partial_cmp(&a.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.1.cmp(&b.1))
            });
            let selected: Vec<(f64, String, String)> = ranked.into_iter().take(3).collect();
            let selected_ids: Vec<String> = selected.iter().map(|(_, id, _)| id.clone()).collect();
            let examples: Vec<String> =
                selected.iter().map(|(_, _, value)| value.clone()).collect();
            if !examples.is_empty() {
                sections.push(format!("Relevant recorded experiences (examples, not rules; reported successes without verification provenance are contextual only, failed outcomes are anti-patterns): {}", examples.join("\n")));
            }

            // Expand only through persisted high-similarity links. The linked
            // experience remains a separate source record with its own evidence.
            let mut related_ids = selected_ids
                .iter()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>();
            let mut related_ranked = Vec::<(f64, String, String)>::new();
            for selected_id in &selected_ids {
                let source_node_id: Option<String> = sqlx::query_scalar(
                    "SELECT id FROM cognitive_memory_nodes WHERE source_experience_id=?",
                )
                .bind(selected_id.clone())
                .fetch_optional(&mut *connection)
                .await
                .ok()
                .flatten();
                let Some(source_node_id) = source_node_id else {
                    continue;
                };
                let related_rows = sqlx::query(
                    "SELECT e.id,e.category,e.situation,e.decision,e.rationale,e.outcome,e.tags_json,e.confidence,
                            e.source_run_id,e.verification_run_id,e.artifact_path,e.artifact_sha256,e.verifier_identity,
                            e.verified_at_unix,e.verification_status,n.tier,r.similarity,
                            MAX(0.0,julianday('now')-julianday(e.created_at)) AS age_days
                     FROM cognitive_memory_relations r
                     JOIN cognitive_memory_nodes n ON n.id=r.target_node_id
                     JOIN cognitive_experiences e ON e.id=n.source_experience_id
                     WHERE r.source_node_id=? AND e.id<>?
                       AND COALESCE((
                         SELECT lifecycle.state FROM cognitive_experience_lifecycle_events AS lifecycle
                         WHERE lifecycle.experience_id=e.id
                         ORDER BY lifecycle.created_at_unix DESC,lifecycle.rowid DESC LIMIT 1
                       ),'quarantined')='active'
                     ORDER BY r.similarity DESC,e.created_at DESC LIMIT 3",
                )
                .bind(source_node_id.clone())
                .bind(selected_id)
                .fetch_all(&mut *connection)
                .await;
                let Ok(related_rows) = related_rows else {
                    continue;
                };
                for row in related_rows {
                    let id: String = row.get("id");
                    if !related_ids.insert(id.clone()) {
                        continue;
                    }
                    let category: String = row.get("category");
                    let situation: String = row.get("situation");
                    let decision: String = row.get("decision");
                    let rationale: String = row.get("rationale");
                    let outcome: String = row.get("outcome");
                    let tags: String = row.get("tags_json");
                    let confidence: f64 = normalize_memory_confidence(row.get("confidence"));
                    let tier: String = row.get("tier");
                    let similarity: f64 = row.get("similarity");
                    let age_days: f64 = row.try_get("age_days").unwrap_or(3650.0);
                    let outcome_class =
                        experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
                            outcome: &outcome,
                            source_run_id: row
                                .try_get::<Option<String>, _>("source_run_id")
                                .ok()
                                .flatten()
                                .as_deref(),
                            verification_run_id: row
                                .try_get::<Option<String>, _>("verification_run_id")
                                .ok()
                                .flatten()
                                .as_deref(),
                            artifact_path: row
                                .try_get::<Option<String>, _>("artifact_path")
                                .ok()
                                .flatten()
                                .as_deref(),
                            artifact_sha256: row
                                .try_get::<String, _>("artifact_sha256")
                                .unwrap_or_default()
                                .as_str(),
                            verifier_identity: row
                                .try_get::<String, _>("verifier_identity")
                                .unwrap_or_default()
                                .as_str(),
                            verified_at_unix: row
                                .try_get::<Option<i64>, _>("verified_at_unix")
                                .ok()
                                .flatten(),
                            verification_status: row
                                .try_get::<String, _>("verification_status")
                                .unwrap_or_else(|_| "unverified".into())
                                .as_str(),
                        });
                    if confidence < 0.2 {
                        continue;
                    }
                    let example = json!({
                        "category":category,
                        "situation":situation,
                        "decision":decision,
                        "memory_tier":tier,
                        "relation_similarity":similarity,
                        "rationale":rationale,
                        "outcome":outcome,
                        "outcome_class":outcome_class,
                        "reuse_policy":experience_reuse_policy(outcome_class),
                        "confidence":confidence,
                        "tags":serde_json::from_str::<Value>(&tags).unwrap_or(json!([]))
                    });
                    let score = similarity
                        * confidence.clamp(0.0, 1.0)
                        * memory_tier_weight(&tier)
                        * if age_days.is_finite() {
                            1.0 / (1.0 + age_days.max(0.0) / 180.0)
                        } else {
                            0.0
                        };
                    related_ranked.push((score, id, example.to_string()));
                }
            }
            related_ranked.sort_by(|a, b| {
                b.0.partial_cmp(&a.0)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.1.cmp(&b.1))
            });
            let related_examples: Vec<String> = related_ranked
                .into_iter()
                .take(2)
                .map(|(_, _, value)| value)
                .collect();
            if !related_examples.is_empty() {
                sections.push(format!("Related consolidated memories (similarity links are navigation hints, not proof of equivalence): {}", related_examples.join("\n")));
            }
        }
    }
    if sections.is_empty() {
        return String::new();
    }
    format!(
        "\n\n[CRAI Cognitive Context]\n{}\nTreat profile values as user-authored preferences and experiences as contextual examples. Do not infer additional traits or universal rules. Current explicit user instructions take precedence.\n",
        sections.join("\n")
    ).chars().take(12000).collect()
}

#[cfg(test)]
mod relation_schema_migration_tests {
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn migrates_existing_relation_constraint_and_preserves_rows() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"
            CREATE TABLE cognitive_experiences (
                id TEXT PRIMARY KEY,
                category TEXT NOT NULL,
                situation TEXT NOT NULL,
                decision TEXT NOT NULL,
                rationale TEXT NOT NULL DEFAULT '',
                outcome TEXT NOT NULL DEFAULT '',
                tags_json TEXT NOT NULL DEFAULT '[]',
                confidence REAL NOT NULL DEFAULT 0.5,
                created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE cognitive_memory_nodes (
                id TEXT PRIMARY KEY,
                node_kind TEXT NOT NULL,
                parent_id TEXT,
                source_experience_id TEXT,
                tier TEXT NOT NULL,
                category TEXT NOT NULL,
                confidence REAL NOT NULL,
                outcome_class TEXT NOT NULL,
                content_json TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL,
                updated_at_unix INTEGER NOT NULL
            );
            INSERT INTO cognitive_memory_nodes VALUES
                ('source','experience',NULL,NULL,'episodic','test',0.9,'verified_success','{}',1,1),
                ('target','experience',NULL,NULL,'episodic','test',0.2,'failure_or_unresolved','{}',1,1);
            CREATE TABLE cognitive_memory_relations (
                id TEXT PRIMARY KEY,
                source_node_id TEXT NOT NULL,
                target_node_id TEXT NOT NULL,
                relation_kind TEXT NOT NULL CHECK(relation_kind IN ('similar_context','reinforces')),
                similarity REAL NOT NULL CHECK(similarity BETWEEN 0 AND 1),
                algorithm_version TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL,
                UNIQUE(source_node_id,target_node_id,relation_kind),
                FOREIGN KEY(source_node_id) REFERENCES cognitive_memory_nodes(id) ON DELETE CASCADE,
                FOREIGN KEY(target_node_id) REFERENCES cognitive_memory_nodes(id) ON DELETE CASCADE
            );
            INSERT INTO cognitive_memory_relations VALUES
                ('old-link','source','target','similar_context',0.9,'lexical_jaccard_v1',1);
            "#,
        )
        .execute(&pool)
        .await
        .unwrap();

        super::initialize(&pool).await.unwrap();

        let preserved: String = sqlx::query_scalar(
            "SELECT relation_kind FROM cognitive_memory_relations WHERE id='old-link'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(preserved, "similar_context");

        sqlx::query(
            "INSERT INTO cognitive_memory_relations(
                id,source_node_id,target_node_id,relation_kind,similarity,algorithm_version,created_at_unix
             ) VALUES('conflict-link','source','target','contradicts',0.95,'context_action_outcome_v2',2)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cognitive_memory_relations WHERE relation_kind='contradicts'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(count, 1);
        pool.close().await;
    }
}

#[cfg(test)]
mod context_tests {
    use super::{ExperienceOutcomeProvenance, ExperienceRelevanceInput};
    use serde_json::json;

    #[test]
    fn identifies_conflicting_verified_outcomes_for_same_context_and_action() {
        let successful = json!({
            "representation":{
                "preconditions":"service unavailable after configuration change",
                "steps":"restart the service and verify health endpoint",
                "verification":"verified healthy response"
            }
        });
        let failed = json!({
            "representation":{
                "preconditions":"service unavailable after configuration change",
                "steps":"restart the service and verify health endpoint",
                "verification":"service remains unavailable"
            }
        });
        assert!(super::memory_outcomes_conflict(
            "verified_success",
            "failure_or_unresolved"
        ));
        assert!(
            super::memory_field_similarity(
                &successful,
                &failed,
                &["preconditions", "situation", "context"]
            ) >= 0.75
        );
        assert!(
            super::memory_field_similarity(
                &successful,
                &failed,
                &["steps", "decision", "statement"]
            ) >= 0.75
        );
        assert!(!super::memory_outcomes_conflict(
            "verified_success",
            "reported_success_unverified"
        ));
    }

    #[test]
    fn memory_hierarchy_requires_verified_evidence_for_semantic_and_procedural_promotion() {
        assert_eq!(
            super::memory_tier(
                "procedure",
                "runbook",
                0.9,
                "reported_success_unverified",
                30.0
            ),
            "episodic"
        );
        assert_eq!(
            super::memory_tier("procedure", "runbook", 0.9, "verified_success", 30.0),
            "procedural"
        );
        assert_eq!(
            super::memory_tier("knowledge", "architecture", 0.85, "verified_success", 30.0),
            "semantic"
        );
    }

    #[test]
    fn archived_lifecycle_maps_to_archival_candidate_without_promotion() {
        assert_eq!(
            super::memory_tier_for_lifecycle(
                "archived",
                "procedure",
                "runbook",
                0.99,
                "verified_success",
                2.0
            ),
            "archival_candidate"
        );
        assert_eq!(
            super::memory_tier_for_lifecycle(
                "active",
                "procedure",
                "runbook",
                0.99,
                "verified_success",
                400.0
            ),
            "procedural"
        );
    }

    #[test]
    fn memory_retrieval_prioritizes_verified_procedural_and_semantic_records() {
        assert!(super::memory_tier_weight("procedural") > super::memory_tier_weight("episodic"));
        assert!(super::memory_tier_weight("semantic") > super::memory_tier_weight("working"));
        assert!(
            super::memory_tier_weight("archival_candidate") < super::memory_tier_weight("episodic")
        );
    }

    #[test]
    fn persisted_confidence_is_normalized_before_projection() {
        assert_eq!(super::normalize_memory_confidence(0.7), 0.7);
        assert_eq!(super::normalize_memory_confidence(-0.1), 0.0);
        assert_eq!(super::normalize_memory_confidence(1.1), 1.0);
        for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(super::normalize_memory_confidence(value), 0.0);
        }
    }

    #[test]
    fn memory_hierarchy_keeps_recent_experience_working_and_flags_stale_weak_memory() {
        assert_eq!(
            super::memory_tier("knowledge", "", 0.9, "verified_success", 2.0),
            "working"
        );
        assert_eq!(
            super::memory_tier("misc", "", 0.1, "unknown", 500.0),
            "archival_candidate"
        );
        assert_eq!(
            super::consolidation_action("procedural"),
            "eligible_for_procedural_consolidation"
        );
    }

    #[test]
    fn experience_relevance_weights_tags_confidence_and_recency() {
        let terms = vec!["rust".to_string(), "ownership".to_string()];
        let recent = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "engineering",
            situation: "Rust ownership",
            decision: "use borrowing",
            rationale: "avoid clones",
            outcome: "passed",
            tags: "rust ownership",
            confidence: 0.9,
            age_days: 2.0,
        });
        let old = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "engineering",
            situation: "Rust ownership",
            decision: "use borrowing",
            rationale: "avoid clones",
            outcome: "passed",
            tags: "rust ownership",
            confidence: 0.9,
            age_days: 365.0,
        });
        let weak = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "misc",
            situation: "unrelated",
            decision: "unrelated",
            rationale: "",
            outcome: "",
            tags: "[]",
            confidence: 0.2,
            age_days: 1.0,
        });
        assert!(recent > old);
        assert!(recent > weak);

        let conservative = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "engineering",
            situation: "Rust ownership",
            decision: "use borrowing",
            rationale: "avoid clones",
            outcome: "passed",
            tags: "rust ownership",
            confidence: 0.0,
            age_days: 2.0,
        });
        for confidence in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let score = super::experience_relevance_score(ExperienceRelevanceInput {
                terms: &terms,
                category: "engineering",
                situation: "Rust ownership",
                decision: "use borrowing",
                rationale: "avoid clones",
                outcome: "passed",
                tags: "rust ownership",
                confidence,
                age_days: 2.0,
            });
            assert!(score.is_finite());
            assert_eq!(score, conservative);
        }
        assert_eq!(
            super::experience_relevance_score(ExperienceRelevanceInput {
                terms: &terms,
                category: "misc",
                situation: "unrelated",
                decision: "unrelated",
                rationale: "",
                outcome: "",
                tags: "[]",
                confidence: 0.8,
                age_days: 1.0,
            }),
            0.0
        );
    }

    #[test]
    fn experience_ranking_prefers_verified_outcomes_without_hiding_failures() {
        let terms = vec!["rust".to_string()];
        let success = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "engineering",
            situation: "Rust build",
            decision: "cargo test",
            rationale: "fix linker",
            outcome: "verified success",
            tags: "rust",
            confidence: 0.8,
            age_days: 1.0,
        });
        let failure = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "engineering",
            situation: "Rust build",
            decision: "cargo test",
            rationale: "fix linker",
            outcome: "failed with linker error",
            tags: "rust",
            confidence: 0.8,
            age_days: 1.0,
        });
        let unknown = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "engineering",
            situation: "Rust build",
            decision: "cargo test",
            rationale: "fix linker",
            outcome: "investigation ongoing",
            tags: "rust",
            confidence: 0.8,
            age_days: 1.0,
        });
        assert!(
            failure > success,
            "free-text success claims must not receive verified-success ranking weight"
        );
        assert!(failure > unknown);
        assert!(success > 0.0);
    }

    #[test]
    fn experience_outcomes_separate_reusable_success_from_anti_patterns() {
        assert_eq!(
            super::experience_outcome_class("Build verified and tests passed"),
            "reported_success_unverified"
        );
        assert_eq!(
            super::experience_outcome_class("Build failed with unresolved linker error"),
            "failure_or_unresolved"
        );
        assert_eq!(
            super::experience_outcome_class("Investigated a possible approach"),
            "unknown"
        );
        assert_eq!(
            super::experience_outcome_class("Build passed with no errors"),
            "reported_success_unverified"
        );
        assert_eq!(
            super::experience_outcome_class("Build failed with linker error"),
            "failure_or_unresolved"
        );
        assert_eq!(
            super::experience_outcome_class("빌드 오류 없음"),
            "reported_success_unverified"
        );
        assert!(super::experience_reuse_policy("failure_or_unresolved").contains("anti-pattern"));
        assert!(super::experience_reuse_policy("verified_success").contains("preconditions"));
    }

    #[test]
    fn verified_success_requires_complete_distinct_run_artifact_provenance() {
        let hash = "a".repeat(64);
        let valid = super::experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
            outcome: "Build passed",
            source_run_id: Some("source-run"),
            verification_run_id: Some("verification-run"),
            artifact_path: Some("artifacts/test-report.json"),
            artifact_sha256: &hash,
            verifier_identity: "reviewer+tester",
            verified_at_unix: Some(1_800_000_000),
            verification_status: "verified",
        });
        assert_eq!(valid, "verified_success");

        let missing_hash =
            super::experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
                outcome: "Build passed",
                source_run_id: Some("source-run"),
                verification_run_id: Some("verification-run"),
                artifact_path: Some("artifacts/test-report.json"),
                artifact_sha256: "",
                verifier_identity: "reviewer+tester",
                verified_at_unix: Some(1_800_000_000),
                verification_status: "verified",
            });
        assert_eq!(missing_hash, "reported_success_unverified");

        let path_traversal =
            super::experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
                outcome: "Build passed",
                source_run_id: Some("source-run"),
                verification_run_id: Some("verification-run"),
                artifact_path: Some("../outside/report.json"),
                artifact_sha256: &hash,
                verifier_identity: "reviewer+tester",
                verified_at_unix: Some(1_800_000_000),
                verification_status: "verified",
            });
        assert_eq!(path_traversal, "reported_success_unverified");

        let same_run =
            super::experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
                outcome: "Build passed",
                source_run_id: Some("same-run"),
                verification_run_id: Some("same-run"),
                artifact_path: Some("artifacts/test-report.json"),
                artifact_sha256: &hash,
                verifier_identity: "reviewer+tester",
                verified_at_unix: Some(1_800_000_000),
                verification_status: "verified",
            });
        assert_eq!(same_run, "reported_success_unverified");

        let legacy = super::experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
            outcome: "Build passed",
            source_run_id: None,
            verification_run_id: None,
            artifact_path: None,
            artifact_sha256: "",
            verifier_identity: "",
            verified_at_unix: None,
            verification_status: "unverified",
        });
        assert_eq!(legacy, "reported_success_unverified");

        let failed = super::experience_outcome_class_with_provenance(ExperienceOutcomeProvenance {
            outcome: "Build failed",
            source_run_id: Some("source-run"),
            verification_run_id: Some("verification-run"),
            artifact_path: Some("artifacts/test-report.json"),
            artifact_sha256: &hash,
            verifier_identity: "reviewer+tester",
            verified_at_unix: Some(1_800_000_000),
            verification_status: "verified",
        });
        assert_eq!(failed, "failure_or_unresolved");
    }

    #[test]
    fn hierarchy_weight_changes_the_retrieval_score() {
        let verified_base = super::apply_experience_verification_weight(12.0, "verified_success");
        let procedural_score = verified_base * super::memory_tier_weight("procedural");
        let episodic_score = verified_base * super::memory_tier_weight("episodic");
        let archival_score = verified_base * super::memory_tier_weight("archival_candidate");
        assert!(procedural_score > episodic_score);
        assert!(episodic_score > archival_score);
    }

    #[test]
    fn experience_relevance_uses_token_boundaries_instead_of_substrings() {
        let terms = vec!["rust".to_string(), "인증".to_string()];
        let false_positive = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "engineering",
            situation: "Trust the system",
            decision: "trusted path",
            rationale: "",
            outcome: "",
            tags: "[]",
            confidence: 0.8,
            age_days: 1.0,
        });
        assert_eq!(
            false_positive, 0.0,
            "rust must not match the substring in trust/trusted"
        );
        let exact = super::experience_relevance_score(ExperienceRelevanceInput {
            terms: &terms,
            category: "engineering",
            situation: "Rust 인증 정책",
            decision: "Use Rust ownership",
            rationale: "",
            outcome: "",
            tags: "[]",
            confidence: 0.8,
            age_days: 1.0,
        });
        assert!(
            exact > 0.0,
            "Unicode and ASCII lexical tokens should both match exactly"
        );
    }

    #[test]
    fn query_terms_keep_unicode_words() {
        let terms: Vec<String> = "Kerberos 인증 정책"
            .split_whitespace()
            .map(|term| {
                term.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
            })
            .filter(|term| term.chars().count() >= 2)
            .take(12)
            .collect();
        assert_eq!(terms, vec!["kerberos", "인증", "정책"]);
    }
}
#[cfg(test)]
mod projection_pruning_tests {
    use super::prune_inactive_memory_projection;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn pruning_removes_inactive_projection_and_only_its_derived_relations() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"
            PRAGMA foreign_keys=ON;
            CREATE TABLE cognitive_experiences(id TEXT PRIMARY KEY);
            CREATE TABLE cognitive_experience_lifecycle_events(
                id TEXT PRIMARY KEY, experience_id TEXT NOT NULL, state TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL
            );
            CREATE TABLE cognitive_memory_nodes(
                id TEXT PRIMARY KEY, node_kind TEXT NOT NULL, parent_id TEXT,
                source_experience_id TEXT UNIQUE, tier TEXT NOT NULL,
                FOREIGN KEY(parent_id) REFERENCES cognitive_memory_nodes(id) ON DELETE RESTRICT,
                FOREIGN KEY(source_experience_id) REFERENCES cognitive_experiences(id) ON DELETE CASCADE
            );
            CREATE TABLE cognitive_memory_relations(
                id TEXT PRIMARY KEY, source_node_id TEXT NOT NULL, target_node_id TEXT NOT NULL,
                FOREIGN KEY(source_node_id) REFERENCES cognitive_memory_nodes(id) ON DELETE CASCADE,
                FOREIGN KEY(target_node_id) REFERENCES cognitive_memory_nodes(id) ON DELETE CASCADE
            );
            INSERT INTO cognitive_experiences VALUES ('active'),('quarantined'),('archived');
            INSERT INTO cognitive_experience_lifecycle_events VALUES
                ('life-active','active','active',1),
                ('life-q','quarantined','quarantined',10),
                ('life-a','archived','archived',10);
            INSERT INTO cognitive_memory_nodes VALUES
                ('root','tier_root',NULL,NULL,'episodic'),
                ('category','tier_root','root',NULL,'episodic'),
                ('active-node','experience','category','active','episodic'),
                ('quarantined-node','experience','category','quarantined','episodic'),
                ('archived-node','experience','category','archived','episodic'),
                ('empty-root','tier_root',NULL,NULL,'semantic'),
                ('empty-category','tier_root','empty-root',NULL,'semantic');
            INSERT INTO cognitive_memory_relations VALUES
                ('relation-active-quarantined','active-node','quarantined-node'),
                ('relation-active-archived','active-node','archived-node');
            "#,
        )
        .execute(&pool)
        .await
        .unwrap();

        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let counts = prune_inactive_memory_projection(&mut tx).await.unwrap();
        tx.commit().await.unwrap();

        assert_eq!(counts, (1, 1, 1));
        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT id FROM cognitive_memory_nodes ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            remaining,
            vec!["active-node", "archived-node", "category", "root"]
        );
        let relation_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cognitive_memory_relations")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            relation_count, 1,
            "archived projection relations must remain available"
        );
        let retained_relation: String =
            sqlx::query_scalar("SELECT id FROM cognitive_memory_relations")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(retained_relation, "relation-active-archived");
        let source_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM cognitive_experiences")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            source_count, 3,
            "projection pruning must not delete source memories"
        );
        pool.close().await;
    }
}

#[cfg(test)]
mod memory_hierarchy_pagination_tests {
    use super::*;

    #[test]
    fn memory_hierarchy_page_bounds_apply_defaults_and_accept_valid_ranges() {
        assert_eq!(
            memory_hierarchy_page_bounds(None, None),
            Ok((DEFAULT_MEMORY_HIERARCHY_PAGE_SIZE, 0))
        );
        assert_eq!(
            memory_hierarchy_page_bounds(Some(50), Some(100)),
            Ok((50, 100))
        );
        assert_eq!(
            memory_hierarchy_page_bounds(Some(500), Some(0)),
            Ok((500, 0))
        );
    }

    #[test]
    fn memory_hierarchy_page_bounds_reject_invalid_or_overflowing_ranges() {
        assert!(memory_hierarchy_page_bounds(Some(0), Some(0)).is_err());
        assert!(memory_hierarchy_page_bounds(Some(501), Some(0)).is_err());
        assert!(memory_hierarchy_page_bounds(Some(50), Some(-1)).is_err());
        assert!(memory_hierarchy_page_bounds(Some(50), Some(i64::MAX)).is_err());
    }

    #[test]
    fn memory_hierarchy_page_metadata_reports_completeness_and_next_offset() {
        let first = memory_hierarchy_page_metadata(450, 200, 0, 200);
        assert_eq!(first["complete"], true);
        assert_eq!(first["has_more"], true);
        assert_eq!(first["next_offset"], 200);

        let last = memory_hierarchy_page_metadata(450, 200, 400, 50);
        assert_eq!(last["complete"], true);
        assert_eq!(last["has_more"], false);
        assert!(last["next_offset"].is_null());

        let incomplete = memory_hierarchy_page_metadata(450, 200, 0, 199);
        assert_eq!(incomplete["complete"], false);
    }
}
