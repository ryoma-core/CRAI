use crate::AppState;
use axum::{
    extract::{Query, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Digest;
use sqlx::{PgConnection, Row, SqliteConnection, SqlitePool};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}
fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn canonical_key(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn bounded_graph_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_bytes && !value.chars().any(char::is_control)
}

/// Character-level normalized similarity for candidate discovery only.
/// Fuzzy matches are never promoted to canonical identity automatically.
fn normalized_similarity(left: &str, right: &str) -> f64 {
    let left = left.chars().collect::<Vec<_>>();
    let right = right.chars().collect::<Vec<_>>();
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let mut previous = (0..=right.len()).collect::<Vec<usize>>();
    let mut current = vec![0usize; right.len() + 1];
    for (i, left_char) in left.iter().enumerate() {
        current[0] = i + 1;
        for (j, right_char) in right.iter().enumerate() {
            let substitution = previous[j] + if left_char == right_char { 0 } else { 1 };
            current[j + 1] = (previous[j + 1] + 1).min(current[j] + 1).min(substitution);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    let distance = previous[right.len()];
    1.0 - distance as f64 / left.len().max(right.len()) as f64
}
fn evidence_factor(status: &str) -> Option<f64> {
    match status {
        "verified" => Some(1.0),
        "unverified" => Some(0.5),
        "conflicted" => Some(0.25),
        "rejected" => None,
        _ => None,
    }
}
fn valid_temporal_interval(from: i64, to: Option<i64>) -> bool {
    to.is_none_or(|end| end >= from)
}

/// Idempotent, additive schema for an evidence-backed temporal knowledge graph.
pub async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(
        r#"
        CREATE TABLE IF NOT EXISTS knowledge_graph_entities (
            id TEXT PRIMARY KEY,
            entity_type TEXT NOT NULL,
            canonical_name TEXT NOT NULL,
            canonical_key TEXT NOT NULL,
            identity_key TEXT NOT NULL UNIQUE,
            aliases_json TEXT NOT NULL DEFAULT '[]',
            created_at_unix INTEGER NOT NULL,
            updated_at_unix INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS knowledge_graph_migrations (
            name TEXT PRIMARY KEY,
            applied_at_unix INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_graph_entities_type
            ON knowledge_graph_entities(entity_type, canonical_key);
        CREATE TABLE IF NOT EXISTS knowledge_graph_entity_aliases (
            entity_id TEXT NOT NULL,
            entity_type TEXT NOT NULL,
            alias TEXT NOT NULL,
            alias_key TEXT NOT NULL,
            created_at_unix INTEGER NOT NULL,
            PRIMARY KEY(entity_id, alias_key),
            FOREIGN KEY(entity_id) REFERENCES knowledge_graph_entities(id) ON DELETE CASCADE
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_graph_entity_alias_lookup
            ON knowledge_graph_entity_aliases(entity_type, alias_key, entity_id);
        CREATE TABLE IF NOT EXISTS knowledge_graph_relations (
            id TEXT PRIMARY KEY,
            subject_entity_id TEXT NOT NULL,
            predicate TEXT NOT NULL,
            object_entity_id TEXT NOT NULL,
            source_claim_id TEXT NOT NULL,
            extraction_confidence REAL NOT NULL CHECK(extraction_confidence BETWEEN 0 AND 1),
            confidence REAL NOT NULL CHECK(confidence BETWEEN 0 AND 1),
            valid_from_unix INTEGER NOT NULL,
            valid_to_unix INTEGER,
            observed_at_unix INTEGER NOT NULL,
            FOREIGN KEY(subject_entity_id) REFERENCES knowledge_graph_entities(id) ON DELETE RESTRICT,
            FOREIGN KEY(object_entity_id) REFERENCES knowledge_graph_entities(id) ON DELETE RESTRICT,
            FOREIGN KEY(source_claim_id) REFERENCES knowledge_claims(id) ON DELETE RESTRICT,
            UNIQUE(subject_entity_id,predicate,object_entity_id,source_claim_id,valid_from_unix),
            CHECK(valid_to_unix IS NULL OR valid_to_unix >= valid_from_unix)
        );
        CREATE INDEX IF NOT EXISTS idx_knowledge_graph_relations_subject
            ON knowledge_graph_relations(subject_entity_id,valid_from_unix,valid_to_unix);
        CREATE INDEX IF NOT EXISTS idx_knowledge_graph_relations_object
            ON knowledge_graph_relations(object_entity_id,valid_from_unix,valid_to_unix);
        CREATE INDEX IF NOT EXISTS idx_knowledge_graph_relations_claim
            ON knowledge_graph_relations(source_claim_id);
        "#,
    ).execute(pool).await?;
    let columns = sqlx::query("PRAGMA table_info(knowledge_graph_entities)")
        .fetch_all(pool)
        .await?;
    let has_identity_key = columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "identity_key");
    if !has_identity_key {
        sqlx::query(
            "ALTER TABLE knowledge_graph_entities ADD COLUMN identity_key TEXT NOT NULL DEFAULT ''",
        )
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "UPDATE knowledge_graph_entities SET identity_key='legacy:' || id WHERE identity_key=''",
    )
    .execute(pool)
    .await?;
    sqlx::query(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_knowledge_graph_entities_identity ON knowledge_graph_entities(identity_key)",
    ).execute(pool).await?;

    // The legacy JSON alias backfill is a one-time migration. Avoid scanning every
    // entity on each backend restart, and keep the marker atomic with the backfill.
    let backfill_applied: bool = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM knowledge_graph_migrations
            WHERE name='entity_alias_json_backfill_v1'
         )",
    )
    .fetch_one(pool)
    .await?;
    if !backfill_applied {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let already_applied: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM knowledge_graph_migrations
                WHERE name='entity_alias_json_backfill_v1'
             )",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !already_applied {
            let legacy_entities = sqlx::query(
                "SELECT id,entity_type,canonical_name,aliases_json FROM knowledge_graph_entities",
            )
            .fetch_all(&mut *tx)
            .await?;
            for row in legacy_entities {
                let entity_id: String = row.get("id");
                let entity_type: String = row.get("entity_type");
                let canonical_name: String = row.get("canonical_name");
                let aliases: Vec<String> =
                    serde_json::from_str(&row.get::<String, _>("aliases_json")).unwrap_or_default();
                for alias in aliases {
                    let alias = alias.trim();
                    let alias_key = canonical_key(alias);
                    if alias_key.is_empty() || alias_key == canonical_key(&canonical_name) {
                        continue;
                    }
                    sqlx::query(
                        "INSERT OR IGNORE INTO knowledge_graph_entity_aliases
                         (entity_id,entity_type,alias,alias_key,created_at_unix) VALUES(?,?,?,?,?)",
                    )
                    .bind(&entity_id)
                    .bind(&entity_type)
                    .bind(alias)
                    .bind(&alias_key)
                    .bind(now_unix())
                    .execute(&mut *tx)
                    .await?;
                }
            }
            sqlx::query(
                "INSERT INTO knowledge_graph_migrations(name,applied_at_unix)
                 VALUES('entity_alias_json_backfill_v1',?)",
            )
            .bind(now_unix())
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GraphEntityInput {
    pub name: String,
    pub entity_type: String,
    pub identity_key: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GraphRelationInput {
    pub subject_identity_key: String,
    pub predicate: String,
    pub object_identity_key: String,
    pub source_claim_id: String,
    pub extraction_confidence: f64,
    pub valid_from_unix: Option<i64>,
    pub valid_to_unix: Option<i64>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GraphIngestRequest {
    pub entities: Vec<GraphEntityInput>,
    pub relations: Vec<GraphRelationInput>,
}

async fn ensure_entity(
    conn: &mut SqliteConnection,
    input: &GraphEntityInput,
    now: i64,
) -> Result<String, String> {
    let name = input.name.trim();
    let entity_type = input.entity_type.trim().to_lowercase();
    let key = canonical_key(name);
    let identity_key = input.identity_key.trim();
    if !bounded_graph_text(name, 256)
        || key.is_empty()
        || !bounded_graph_text(identity_key, 512)
        || !bounded_graph_text(&entity_type, 64)
        || input.aliases.len() > 32
        || input
            .aliases
            .iter()
            .any(|value| !bounded_graph_text(value, 256))
    {
        return Err("Entity name, type, or aliases exceed validation bounds".into());
    }
    let existing = sqlx::query(
        "SELECT entity_type,canonical_name,aliases_json
         FROM knowledge_graph_entities WHERE identity_key=?",
    )
    .bind(identity_key)
    .fetch_optional(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    if existing
        .as_ref()
        .is_some_and(|row| row.get::<String, _>("entity_type") != entity_type)
    {
        return Err("An identity_key cannot be reassigned to a different entity_type".into());
    }
    let existing_name = existing
        .as_ref()
        .map(|row| row.get::<String, _>("canonical_name"));
    let existing_aliases = existing
        .as_ref()
        .map(|row| row.get::<String, _>("aliases_json"));
    let mut alias_set = std::collections::BTreeSet::<String>::new();
    for alias in input.aliases.iter().map(|value| value.trim()) {
        alias_set.insert(alias.to_string());
    }
    if let Some(previous_name) = existing_name {
        if canonical_key(&previous_name) != key {
            alias_set.insert(previous_name);
        }
    }
    if let Some(raw) = existing_aliases.as_deref() {
        if let Ok(previous) = serde_json::from_str::<Vec<String>>(raw) {
            alias_set.extend(previous.into_iter().filter(|value| {
                !value.trim().is_empty() && value.len() <= 256 && canonical_key(value) != key
            }));
        }
    }
    if alias_set.len() > 64 {
        return Err("An entity may retain at most 64 aliases".into());
    }
    let aliases = alias_set.into_iter().collect::<Vec<_>>();
    let aliases_json = json!(aliases).to_string();
    let aliases_changed = existing_aliases.as_deref() != Some(aliases_json.as_str());
    let entity_id: String = sqlx::query_scalar(
        "INSERT INTO knowledge_graph_entities(id,entity_type,canonical_name,canonical_key,identity_key,aliases_json,created_at_unix,updated_at_unix)
         VALUES(?,?,?,?,?,?,?,?)
         ON CONFLICT(identity_key) DO UPDATE SET
           canonical_name=excluded.canonical_name,
           canonical_key=excluded.canonical_key, aliases_json=excluded.aliases_json,
           updated_at_unix=excluded.updated_at_unix
         RETURNING id",
    )
    .bind(Uuid::new_v4().to_string()).bind(&entity_type).bind(name).bind(&key).bind(identity_key)
    .bind(&aliases_json).bind(now).bind(now)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| e.to_string())?;
    if aliases_changed {
        sqlx::query("DELETE FROM knowledge_graph_entity_aliases WHERE entity_id=?")
            .bind(&entity_id)
            .execute(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
        for alias in &aliases {
            let alias_key = canonical_key(alias);
            if alias_key.is_empty() || alias_key == key {
                continue;
            }
            sqlx::query(
                "INSERT OR IGNORE INTO knowledge_graph_entity_aliases
                 (entity_id,entity_type,alias,alias_key,created_at_unix) VALUES(?,?,?,?,?)",
            )
            .bind(&entity_id)
            .bind(&entity_type)
            .bind(alias)
            .bind(&alias_key)
            .bind(now)
            .execute(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
        }
    }
    Ok(entity_id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct IngestKnowledgeGraphCommand {
    pub request: GraphIngestRequest,
    pub now_unix: i64,
}

pub(crate) async fn ingest_knowledge_graph_in_writer_transaction(
    connection: &mut SqliteConnection,
    command: IngestKnowledgeGraphCommand,
) -> Result<Value, String> {
    let request = command.request;
    let now = command.now_unix;
    if request.entities.is_empty()
        || request.entities.len() > 256
        || request.relations.is_empty()
        || request.relations.len() > 512
    {
        return Err(
            "BAD_REQUEST: Graph ingest requires 1..=256 entities and 1..=512 relations".into(),
        );
    }
    let mut entity_ids = std::collections::HashMap::<String, String>::new();
    for entity in &request.entities {
        let id = ensure_entity(&mut *connection, entity, now)
            .await
            .map_err(|error| format!("BAD_REQUEST: {error}"))?;
        entity_ids.insert(entity.identity_key.trim().to_string(), id);
    }
    let mut inserted = 0usize;
    for relation in &request.relations {
        let subject_id = entity_ids
            .get(relation.subject_identity_key.trim())
            .ok_or_else(|| {
                format!(
                    "BAD_REQUEST: Unknown subject entity key: {}",
                    relation.subject_identity_key
                )
            })?;
        let object_id = entity_ids
            .get(relation.object_identity_key.trim())
            .ok_or_else(|| {
                format!(
                    "BAD_REQUEST: Unknown object entity key: {}",
                    relation.object_identity_key
                )
            })?;
        let predicate = relation.predicate.trim().to_lowercase();
        if !bounded_graph_text(&predicate, 128)
            || relation.source_claim_id.trim().is_empty()
            || relation.source_claim_id.len() > 256
            || relation.source_claim_id.chars().any(char::is_control)
            || !relation.extraction_confidence.is_finite()
            || !(0.0..=1.0).contains(&relation.extraction_confidence)
        {
            return Err("BAD_REQUEST: Relation predicate, source claim, or extraction confidence is invalid".into());
        }
        let from = relation.valid_from_unix.unwrap_or(now);
        if !valid_temporal_interval(from, relation.valid_to_unix) {
            return Err(
                "BAD_REQUEST: Relation valid_to_unix must not precede valid_from_unix".into(),
            );
        }
        let claim = sqlx::query("SELECT validation_status FROM knowledge_claims WHERE id=?")
            .bind(relation.source_claim_id.trim())
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| format!("Could not read source claim: {error}"))?
            .ok_or_else(|| {
                format!(
                    "BAD_REQUEST: Source claim not found: {}",
                    relation.source_claim_id
                )
            })?;
        let status: String = claim.get("validation_status");
        let factor = evidence_factor(&status).ok_or_else(|| {
            "CONFLICT: Rejected or unsupported claims cannot support graph relations".to_string()
        })?;
        let confidence = (relation.extraction_confidence * factor).clamp(0.0, 1.0);
        let result = sqlx::query(
            "INSERT INTO knowledge_graph_relations(
                id,subject_entity_id,predicate,object_entity_id,source_claim_id,
                extraction_confidence,confidence,valid_from_unix,valid_to_unix,observed_at_unix
             ) VALUES(?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(subject_entity_id,predicate,object_entity_id,source_claim_id,valid_from_unix)
             DO UPDATE SET
                valid_to_unix=COALESCE(excluded.valid_to_unix,knowledge_graph_relations.valid_to_unix),
                extraction_confidence=excluded.extraction_confidence,
                confidence=excluded.confidence",
        )
        .bind(Uuid::new_v4().to_string()).bind(subject_id).bind(predicate).bind(object_id)
        .bind(&relation.source_claim_id).bind(relation.extraction_confidence).bind(confidence)
        .bind(from).bind(relation.valid_to_unix).bind(now)
        .execute(&mut *connection).await.map_err(|error| error.to_string())?;
        inserted += result.rows_affected() as usize;
    }
    Ok(json!({
        "written_relations": inserted,
        "entity_count": entity_ids.len(),
        "identity_policy": "caller-supplied stable identity_key; display-name equality never merges entities",
        "confidence_policy": "extraction_confidence multiplied by claim-validation factor",
        "temporal_policy": "valid-time interval plus immutable observed-at timestamp"
    }))
}

async fn ingest_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    request: GraphIngestRequest,
) -> Result<Value, String> {
    let command = IngestKnowledgeGraphCommand {
        request,
        now_unix: now_unix(),
    };
    let task = crate::workspace::workspace_writer_task("knowledge_graph.ingest");
    let ticket = writer
        .submit_ingest_knowledge_graph_task(&task, command)
        .await?;
    let result = ticket
        .wait()
        .await
        .map_err(|error| format!("Knowledge Graph ingest: {error}"))?;
    serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
        .map_err(|error| format!("Decode Knowledge Graph ingest result: {error}"))
}

async fn ensure_entity_postgres(conn:&mut PgConnection,input:&GraphEntityInput,now:i64)->Result<String,String>{
    let name=input.name.trim(); let entity_type=input.entity_type.trim().to_lowercase();
    let key=canonical_key(name); let identity_key=input.identity_key.trim();
    if !bounded_graph_text(name,256)||key.is_empty()||!bounded_graph_text(identity_key,512)||!bounded_graph_text(&entity_type,64)
        ||input.aliases.len()>32||input.aliases.iter().any(|v|!bounded_graph_text(v,256)){
        return Err("Entity name, type, or aliases exceed validation bounds".into());
    }
    let existing=sqlx::query("SELECT entity_type,canonical_name,aliases_json::text AS aliases_json FROM agent.knowledge_graph_entities WHERE identity_key=$1 FOR UPDATE")
        .bind(identity_key).fetch_optional(&mut *conn).await.map_err(|e|e.to_string())?;
    if existing.as_ref().is_some_and(|r|r.get::<String,_>("entity_type")!=entity_type){
        return Err("An identity_key cannot be reassigned to a different entity_type".into());
    }
    let previous_name=existing.as_ref().map(|r|r.get::<String,_>("canonical_name"));
    let previous_aliases=existing.as_ref().map(|r|r.get::<String,_>("aliases_json"));
    let mut alias_set=BTreeSet::<String>::new();
    alias_set.extend(input.aliases.iter().map(|v|v.trim().to_owned()));
    if let Some(old)=previous_name{if canonical_key(&old)!=key{alias_set.insert(old);}}
    if let Some(raw)=previous_aliases.as_deref(){if let Ok(old)=serde_json::from_str::<Vec<String>>(raw){alias_set.extend(old.into_iter().filter(|v|!v.trim().is_empty()&&v.len()<=256&&canonical_key(v)!=key));}}
    if alias_set.len()>64{return Err("An entity may retain at most 64 aliases".into());}
    let aliases=alias_set.into_iter().collect::<Vec<_>>();
    let aliases_json=json!(aliases);
    let aliases_raw=aliases_json.to_string();
    let changed=previous_aliases.as_deref()!=Some(aliases_raw.as_str());
    let id:String=sqlx::query_scalar("INSERT INTO agent.knowledge_graph_entities(id,entity_type,canonical_name,canonical_key,identity_key,aliases_json,created_at_unix,updated_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,$7) ON CONFLICT(identity_key) DO UPDATE SET canonical_name=EXCLUDED.canonical_name,canonical_key=EXCLUDED.canonical_key,aliases_json=EXCLUDED.aliases_json,updated_at_unix=EXCLUDED.updated_at_unix RETURNING id")
        .bind(Uuid::new_v4().to_string()).bind(&entity_type).bind(name).bind(&key).bind(identity_key).bind(&aliases_json).bind(now)
        .fetch_one(&mut *conn).await.map_err(|e|e.to_string())?;
    if changed{
        sqlx::query("DELETE FROM agent.knowledge_graph_entity_aliases WHERE entity_id=$1").bind(&id).execute(&mut *conn).await.map_err(|e|e.to_string())?;
        for alias in aliases{
            let alias_key=canonical_key(&alias); if alias_key.is_empty()||alias_key==key{continue;}
            sqlx::query("INSERT INTO agent.knowledge_graph_entity_aliases(entity_id,entity_type,alias,alias_key,created_at_unix) VALUES($1,$2,$3,$4,$5) ON CONFLICT(entity_id,alias_key) DO NOTHING")
                .bind(&id).bind(&entity_type).bind(&alias).bind(alias_key).bind(now).execute(&mut *conn).await.map_err(|e|e.to_string())?;
        }
    }
    Ok(id)
}

pub async fn ingest(
    State(state): State<Arc<AppState>>,
    Json(request): Json<GraphIngestRequest>,
) -> ApiResult {
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let result=if postgres_enabled {
        if request.entities.is_empty()||request.entities.len()>256||request.relations.is_empty()||request.relations.len()>512{
            return Err(err(StatusCode::BAD_REQUEST,"Graph ingest requires 1..=256 entities and 1..=512 relations"));
        }
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent;
        let mut tx=pool.begin().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let now=now_unix(); let mut ids=std::collections::HashMap::<String,String>::new();
        for entity in &request.entities {
            let id=ensure_entity_postgres(&mut tx,entity,now).await.map_err(|e|err(StatusCode::BAD_REQUEST,e))?;
            ids.insert(entity.identity_key.trim().to_owned(),id);
        }
        let mut inserted=0usize;
        for relation in &request.relations {
            let subject=ids.get(relation.subject_identity_key.trim()).ok_or_else(||err(StatusCode::BAD_REQUEST,format!("Unknown subject entity key: {}",relation.subject_identity_key)))?;
            let object=ids.get(relation.object_identity_key.trim()).ok_or_else(||err(StatusCode::BAD_REQUEST,format!("Unknown object entity key: {}",relation.object_identity_key)))?;
            let predicate=relation.predicate.trim().to_lowercase();
            if !bounded_graph_text(&predicate,128)||relation.source_claim_id.trim().is_empty()||relation.source_claim_id.len()>256||relation.source_claim_id.chars().any(char::is_control)||!relation.extraction_confidence.is_finite()||!(0.0..=1.0).contains(&relation.extraction_confidence){
                return Err(err(StatusCode::BAD_REQUEST,"Relation predicate, source claim, or extraction confidence is invalid"));
            }
            let from=relation.valid_from_unix.unwrap_or(now);
            if !valid_temporal_interval(from,relation.valid_to_unix){return Err(err(StatusCode::BAD_REQUEST,"Relation valid_to_unix must not precede valid_from_unix"));}
            let claim=sqlx::query("SELECT validation_status FROM knowledge.claims WHERE id=$1").bind(relation.source_claim_id.trim()).fetch_optional(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?.ok_or_else(||err(StatusCode::BAD_REQUEST,format!("Source claim not found: {}",relation.source_claim_id)))?;
            let status:String=claim.get("validation_status");
            let factor=evidence_factor(&status).ok_or_else(||err(StatusCode::CONFLICT,"Rejected or unsupported claims cannot support graph relations"))?;
            let confidence=(relation.extraction_confidence*factor).clamp(0.0,1.0);
            let affected=sqlx::query("INSERT INTO agent.knowledge_graph_relations(id,subject_entity_id,predicate,object_entity_id,source_claim_id,extraction_confidence,confidence,valid_from_unix,valid_to_unix,observed_at_unix) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) ON CONFLICT(subject_entity_id,predicate,object_entity_id,source_claim_id,valid_from_unix) DO UPDATE SET valid_to_unix=COALESCE(EXCLUDED.valid_to_unix,agent.knowledge_graph_relations.valid_to_unix),extraction_confidence=EXCLUDED.extraction_confidence,confidence=EXCLUDED.confidence")
                .bind(Uuid::new_v4().to_string()).bind(subject).bind(predicate).bind(object).bind(&relation.source_claim_id).bind(relation.extraction_confidence).bind(confidence).bind(from).bind(relation.valid_to_unix).bind(now)
                .execute(&mut *tx).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
            inserted+=affected.rows_affected() as usize;
        }
        tx.commit().await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        json!({"written_relations":inserted,"entity_count":ids.len(),"storage":"postgresql","identity_policy":"caller-supplied stable identity_key; display-name equality never merges entities","confidence_policy":"extraction_confidence multiplied by claim-validation factor","temporal_policy":"valid-time interval plus immutable observed-at timestamp"})
    }else{
        ingest_queued(&state.agent_writer,request).await.map_err(|error| {
            let (status, message) = if let Some(message) = error.strip_prefix("BAD_REQUEST: ") {
                (StatusCode::BAD_REQUEST, message.to_owned())
            } else if let Some(message) = error.strip_prefix("CONFLICT: ") {
                (StatusCode::CONFLICT, message.to_owned())
            } else {
                (StatusCode::INTERNAL_SERVER_ERROR, error)
            };
            err(status, message)
        })?
    };
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
pub struct EntityResolveQuery {
    pub name: String,
    pub entity_type: Option<String>,
    #[serde(default)]
    pub fuzzy: bool,
}

pub async fn resolve_entity(
    State(state): State<Arc<AppState>>,
    Query(query): Query<EntityResolveQuery>,
) -> ApiResult {
    let requested = canonical_key(&query.name);
    if requested.is_empty()
        || query.name.len() > 256
        || query
            .entity_type
            .as_deref()
            .is_some_and(|value| value.trim().is_empty() || value.len() > 64)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Entity name or type is invalid",
        ));
    }
    let entity_type = query
        .entity_type
        .as_deref()
        .map(|value| value.trim().to_lowercase());

    // Exact canonical and alias lookups are indexed and are not subject to the
    // bounded fuzzy-discovery window.
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|value|matches!(value.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let (canonical_rows,alias_rows):(Vec<(String,String,String,String)>,Vec<(String,String,String,String)>)=if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent;
        let canonical=sqlx::query("SELECT id,entity_type,canonical_name,identity_key FROM agent.knowledge_graph_entities WHERE canonical_key=$1 AND ($2::text IS NULL OR entity_type=$2) ORDER BY entity_type,id")
            .bind(&requested).bind(entity_type.as_deref()).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .into_iter().map(|r|(r.get("id"),r.get("entity_type"),r.get("canonical_name"),r.get("identity_key"))).collect();
        let aliases=sqlx::query("SELECT e.id,e.entity_type,e.canonical_name,e.identity_key FROM agent.knowledge_graph_entity_aliases a JOIN agent.knowledge_graph_entities e ON e.id=a.entity_id WHERE a.alias_key=$1 AND ($2::text IS NULL OR a.entity_type=$2) ORDER BY e.entity_type,e.id")
            .bind(&requested).bind(entity_type.as_deref()).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .into_iter().map(|r|(r.get("id"),r.get("entity_type"),r.get("canonical_name"),r.get("identity_key"))).collect();
        (canonical,aliases)
    }else{
        let canonical=sqlx::query("SELECT id,entity_type,canonical_name,identity_key FROM knowledge_graph_entities WHERE canonical_key=? AND (? IS NULL OR entity_type=?) ORDER BY entity_type,id")
            .bind(&requested).bind(entity_type.as_deref()).bind(entity_type.as_deref()).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .into_iter().map(|r|(r.get("id"),r.get("entity_type"),r.get("canonical_name"),r.get("identity_key"))).collect();
        let aliases=sqlx::query("SELECT e.id,e.entity_type,e.canonical_name,e.identity_key FROM knowledge_graph_entity_aliases a JOIN knowledge_graph_entities e ON e.id=a.entity_id WHERE a.alias_key=? AND (? IS NULL OR a.entity_type=?) ORDER BY e.entity_type,e.id")
            .bind(&requested).bind(entity_type.as_deref()).bind(entity_type.as_deref()).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
            .into_iter().map(|r|(r.get("id"),r.get("entity_type"),r.get("canonical_name"),r.get("identity_key"))).collect();
        (canonical,aliases)
    };
    let mut matches_by_id = BTreeMap::<String, Value>::new();
    for (id,entity_type,name,identity_key) in canonical_rows {
        matches_by_id.insert(
            id.clone(),
            json!({
                "id":id,
                "entity_type":entity_type,
                "name":name,
                "identity_key":identity_key,
                "matched_by":"canonical_name"
            }),
        );
    }
    for (id,entity_type,name,identity_key) in alias_rows {
        matches_by_id.entry(id.clone()).or_insert_with(|| {
            json!({
                "id":id,
                "entity_type":entity_type,
                "name":name,
                "identity_key":identity_key,
                "matched_by":"alias"
            })
        });
    }
    let matches = matches_by_id.into_values().collect::<Vec<_>>();

    let mut fuzzy_candidates = Vec::<(f64, Value)>::new();
    let mut scan_truncated = false;
    if query.fuzzy && matches.is_empty() {
        let rows:Vec<(String,String,String,String,String)>=if postgres_enabled {
            let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent;
            sqlx::query("SELECT id,entity_type,canonical_name,identity_key,aliases_json::text AS aliases_json FROM agent.knowledge_graph_entities WHERE ($1::text IS NULL OR entity_type=$1) ORDER BY entity_type,canonical_key LIMIT 2001")
                .bind(entity_type.as_deref()).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
                .into_iter().map(|r|(r.get("id"),r.get("entity_type"),r.get("canonical_name"),r.get("identity_key"),r.get("aliases_json"))).collect()
        }else{
            sqlx::query("SELECT id,entity_type,canonical_name,identity_key,aliases_json FROM knowledge_graph_entities WHERE (? IS NULL OR entity_type=?) ORDER BY entity_type,canonical_key LIMIT 2001")
                .bind(entity_type.as_deref()).bind(entity_type.as_deref()).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
                .into_iter().map(|r|(r.get("id"),r.get("entity_type"),r.get("canonical_name"),r.get("identity_key"),r.get("aliases_json"))).collect()
        };
        scan_truncated=rows.len()>2000;
        for (id,entity_type,name,identity_key,aliases_json) in rows.into_iter().take(2000) {
            let aliases:Vec<String>=serde_json::from_str(&aliases_json).unwrap_or_default();
            let best_score = std::iter::once(&name)
                .chain(aliases.iter())
                .map(|candidate| normalized_similarity(&requested, &canonical_key(candidate)))
                .fold(0.0_f64, f64::max);
            if best_score >= 0.82 {
                fuzzy_candidates.push((
                    best_score,
                    json!({
                        "id":id,
                        "entity_type":entity_type,
                        "name":name,
                        "identity_key":identity_key,
                        "similarity":(best_score * 1000.0).round() / 1000.0,
                        "matched_by":"fuzzy_candidate"
                    }),
                ));
            }
        }
        fuzzy_candidates.sort_by(|left, right| right.0.total_cmp(&left.0));
        fuzzy_candidates.truncate(10);
    }

    let status = if !matches.is_empty() {
        if matches.len() == 1 {
            "resolved"
        } else {
            "ambiguous"
        }
    } else if scan_truncated {
        "incomplete"
    } else if query.fuzzy && !fuzzy_candidates.is_empty() {
        "fuzzy_candidates"
    } else {
        "unresolved"
    };
    Ok(Json(json!({
        "status":status,
        "query":query.name,
        "entity_type":entity_type,
        "matches":matches,
        "fuzzy_candidates":fuzzy_candidates.into_iter().map(|(_,candidate)| candidate).collect::<Vec<_>>(),
        "fuzzy_enabled":query.fuzzy,
        "exact_lookup":"indexed_canonical_and_alias",
        "fuzzy_scan_limit":2000,
        "scan_truncated":scan_truncated,
        "policy":"Exact canonical-name/alias matches are indexed and authoritative regardless of graph size. Fuzzy matches are bounded ranked suggestions only and never merge or resolve identities automatically; incomplete fuzzy scans are not definitive."
    })))
}

#[derive(Debug, Deserialize)]
pub struct GraphConfidenceLabel {
    pub relation_id: String,
    pub observed_correct: bool,
}

#[derive(Debug, Deserialize)]
pub struct GraphConfidenceEvaluationRequest {
    pub cases: Vec<GraphConfidenceLabel>,
    pub bins: Option<usize>,
}

/// Evaluates stored graph confidence weights against operator-supplied
/// correctness labels. This is diagnostic only: it never mutates graph weights.
pub async fn evaluate_confidence_calibration(
    State(state): State<Arc<AppState>>,
    Json(request): Json<GraphConfidenceEvaluationRequest>,
) -> ApiResult {
    if request.cases.is_empty() || request.cases.len() > 500 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Confidence evaluation requires between 1 and 500 labeled relations",
        ));
    }
    let bin_count = request.bins.unwrap_or(10);
    if !(2..=20).contains(&bin_count) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Confidence calibration bins must be between 2 and 20",
        ));
    }

    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let postgres_pool=if postgres_enabled{Some(&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent)}else{None};
    let mut seen = BTreeSet::new();
    let mut samples = Vec::with_capacity(request.cases.len());
    let mut provenance = Vec::with_capacity(request.cases.len());
    for case in request.cases {
        let relation_id = case.relation_id.trim();
        if relation_id.is_empty()
            || relation_id.len() > 256
            || relation_id.chars().any(char::is_control)
            || !seen.insert(relation_id.to_string())
        {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Relation IDs must be non-empty, bounded, and unique",
            ));
        }
        let row=if let Some(pool)=postgres_pool {
            sqlx::query("SELECT r.confidence,c.validation_status FROM agent.knowledge_graph_relations r JOIN knowledge.claims c ON c.id=r.source_claim_id WHERE r.id=$1")
                .bind(relation_id).fetch_optional(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
        }else{
            sqlx::query("SELECT r.confidence,c.validation_status FROM knowledge_graph_relations r JOIN knowledge_claims c ON c.id=r.source_claim_id WHERE r.id=?")
                .bind(relation_id).fetch_optional(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
        }.ok_or_else(||err(StatusCode::NOT_FOUND,format!("Knowledge graph relation not found: {relation_id}")))?;
        let confidence: f64 = row.get("confidence");
        if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
            return Err(err(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Stored relation confidence is invalid: {relation_id}"),
            ));
        }
        let claim_status: String = row.get("validation_status");
        provenance.push(json!({
            "relation_id": relation_id,
            "claim_validation_status": claim_status,
            "confidence": confidence,
            "observed_correct": case.observed_correct
        }));
        samples.push((confidence, case.observed_correct));
    }

    let report = calculate_confidence_calibration(&samples, bin_count)
        .map_err(|message| err(StatusCode::BAD_REQUEST, message))?;
    let fingerprint = hex::encode(sha2::Sha256::digest(
        serde_json::to_vec(&provenance).unwrap_or_default(),
    ));
    Ok(Json(json!({
        "format": "crai-graph-confidence-calibration-v1",
        "evaluation_fingerprint": fingerprint,
        "score_semantics": "policy_weight_not_calibrated_probability",
        "calibration_status": if samples.len() < 30 { "insufficient_sample" } else { "diagnostic_estimate" },
        "sample_count": samples.len(),
        "report": report,
        "cases": provenance,
        "limitations": [
            "Labels are operator-supplied and are not an automatically verified ground truth",
            "Metrics describe the supplied sample and do not establish population calibration",
            "This endpoint does not modify relation confidence or claim validation status",
            "Confidence weights remain policy weights until an independently reviewed calibration procedure is approved"
        ]
    })))
}

fn calculate_confidence_calibration(
    samples: &[(f64, bool)],
    bin_count: usize,
) -> Result<Value, String> {
    if samples.is_empty() || samples.len() > 500 {
        return Err("Calibration sample count must be between 1 and 500".to_string());
    }
    if !(2..=20).contains(&bin_count) {
        return Err("Calibration bin count must be between 2 and 20".to_string());
    }
    if samples
        .iter()
        .any(|(confidence, _)| !confidence.is_finite() || !(0.0..=1.0).contains(confidence))
    {
        return Err("Confidence values must be finite numbers between 0 and 1".to_string());
    }

    let mut bins = (0..bin_count)
        .map(|_| (0usize, 0usize, 0.0f64))
        .collect::<Vec<_>>();
    let mut brier_sum = 0.0;
    let mut log_loss_sum = 0.0;
    for (confidence, observed_correct) in samples {
        let outcome = if *observed_correct { 1.0 } else { 0.0 };
        let score = *confidence;
        let probability = score.clamp(1e-6, 1.0 - 1e-6);
        brier_sum += (score - outcome).powi(2);
        log_loss_sum -= outcome * probability.ln() + (1.0 - outcome) * (1.0 - probability).ln();
        let index = ((*confidence * bin_count as f64).floor() as usize).min(bin_count - 1);
        bins[index].0 += 1;
        if *observed_correct {
            bins[index].1 += 1;
        }
        bins[index].2 += confidence;
    }

    let sample_count = samples.len();
    let mut expected_calibration_error = 0.0;
    let reliability_bins = bins
        .into_iter()
        .enumerate()
        .map(|(index, (count, correct, confidence_sum))| {
            if count == 0 {
                return json!({
                    "bin": index, "lower_bound": index as f64 / bin_count as f64,
                    "upper_bound": (index + 1) as f64 / bin_count as f64,
                    "count": 0, "mean_confidence": null, "observed_accuracy": null,
                    "absolute_calibration_error": null
                });
            }
            let mean_confidence = confidence_sum / count as f64;
            let observed_accuracy = correct as f64 / count as f64;
            let absolute_error = (mean_confidence - observed_accuracy).abs();
            expected_calibration_error += count as f64 / sample_count as f64 * absolute_error;
            json!({
                "bin": index, "lower_bound": index as f64 / bin_count as f64,
                "upper_bound": (index + 1) as f64 / bin_count as f64,
                "count": count, "mean_confidence": mean_confidence,
                "observed_accuracy": observed_accuracy,
                "absolute_calibration_error": absolute_error
            })
        })
        .collect::<Vec<_>>();

    Ok(json!({
        "brier_score": brier_sum / sample_count as f64,
        "log_loss": log_loss_sum / sample_count as f64,
        "expected_calibration_error": expected_calibration_error,
        "bin_count": bin_count,
        "reliability_bins": reliability_bins
    }))
}

#[derive(Debug, Deserialize)]
pub struct GraphConflictEvaluationRequest {
    pub exclusive_predicates: Vec<String>,
    pub as_of_unix: Option<i64>,
}

#[derive(Debug, Clone)]
struct GraphConflictAssertion {
    relation_id: String,
    subject_id: String,
    subject_name: String,
    predicate: String,
    object_id: String,
    object_name: String,
    source_claim_id: String,
    claim_validation_status: String,
    valid_from_unix: i64,
    valid_to_unix: Option<i64>,
}

fn temporal_intervals_overlap(
    left_from: i64,
    left_to: Option<i64>,
    right_from: i64,
    right_to: Option<i64>,
) -> bool {
    left_from <= right_to.unwrap_or(i64::MAX) && right_from <= left_to.unwrap_or(i64::MAX)
}

/// Candidate contradiction detection is restricted to predicates explicitly
/// declared mutually exclusive by the operator. Different objects alone are
/// not sufficient evidence of a contradiction.
fn find_temporal_relation_conflicts(
    assertions: &[GraphConflictAssertion],
    exclusive_predicates: &BTreeSet<String>,
) -> Vec<Value> {
    let mut conflicts = Vec::new();
    for left_index in 0..assertions.len() {
        let left = &assertions[left_index];
        if !exclusive_predicates.contains(&left.predicate) {
            continue;
        }
        for right in assertions.iter().skip(left_index + 1) {
            if left.subject_id != right.subject_id
                || left.predicate != right.predicate
                || left.object_id == right.object_id
                || !temporal_intervals_overlap(
                    left.valid_from_unix,
                    left.valid_to_unix,
                    right.valid_from_unix,
                    right.valid_to_unix,
                )
            {
                continue;
            }
            let overlap_from = left.valid_from_unix.max(right.valid_from_unix);
            let overlap_to = match (left.valid_to_unix, right.valid_to_unix) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            conflicts.push(json!({
                "subject_entity_id": left.subject_id,
                "subject_name": left.subject_name,
                "predicate": left.predicate,
                "left": {
                    "relation_id": left.relation_id,
                    "object_entity_id": left.object_id,
                    "object_name": left.object_name,
                    "source_claim_id": left.source_claim_id,
                    "claim_validation_status": left.claim_validation_status,
                    "valid_from_unix": left.valid_from_unix,
                    "valid_to_unix": left.valid_to_unix
                },
                "right": {
                    "relation_id": right.relation_id,
                    "object_entity_id": right.object_id,
                    "object_name": right.object_name,
                    "source_claim_id": right.source_claim_id,
                    "claim_validation_status": right.claim_validation_status,
                    "valid_from_unix": right.valid_from_unix,
                    "valid_to_unix": right.valid_to_unix
                },
                "overlap": {
                    "valid_from_unix": overlap_from,
                    "valid_to_unix": overlap_to
                },
                "classification": "candidate_conflict_requires_review"
            }));
        }
    }
    conflicts.sort_by(|left, right| {
        left["subject_entity_id"]
            .as_str()
            .cmp(&right["subject_entity_id"].as_str())
            .then_with(|| left["predicate"].as_str().cmp(&right["predicate"].as_str()))
            .then_with(|| {
                left["left"]["relation_id"]
                    .as_str()
                    .cmp(&right["left"]["relation_id"].as_str())
            })
            .then_with(|| {
                left["right"]["relation_id"]
                    .as_str()
                    .cmp(&right["right"]["relation_id"].as_str())
            })
    });
    conflicts
}

/// Finds overlapping, mutually exclusive relation assertions without changing
/// claim state. Historical non-overlapping versions are intentionally not conflicts.
pub async fn evaluate_graph_conflicts(
    State(state): State<Arc<AppState>>,
    Json(request): Json<GraphConflictEvaluationRequest>,
) -> ApiResult {
    const MAX_PREDICATES: usize = 32;
    const MAX_ASSERTIONS: usize = 2_000;
    if request.exclusive_predicates.is_empty()
        || request.exclusive_predicates.len() > MAX_PREDICATES
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Supply between 1 and 32 explicitly exclusive predicates",
        ));
    }
    let mut predicates = BTreeSet::new();
    for predicate in request.exclusive_predicates {
        let predicate = predicate.trim().to_string();
        if !bounded_graph_text(&predicate, 128) || !predicates.insert(predicate) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "Exclusive predicates must be non-empty, bounded, and unique",
            ));
        }
    }

    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let postgres_pool=if postgres_enabled{Some(&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent)}else{None};
    let mut assertions = Vec::new();
    let mut truncated = false;
    for predicate in &predicates {
        let remaining = MAX_ASSERTIONS.saturating_sub(assertions.len());
        if remaining == 0 {
            truncated = true;
            break;
        }
        let limit = (remaining + 1) as i64;
        let rows=if let Some(pool)=postgres_pool {
            sqlx::query("SELECT r.id,r.subject_entity_id,subject.canonical_name AS subject_name,r.predicate,r.object_entity_id,object.canonical_name AS object_name,r.source_claim_id,r.valid_from_unix,r.valid_to_unix,c.validation_status FROM agent.knowledge_graph_relations r JOIN agent.knowledge_graph_entities subject ON subject.id=r.subject_entity_id JOIN agent.knowledge_graph_entities object ON object.id=r.object_entity_id JOIN knowledge.claims c ON c.id=r.source_claim_id WHERE r.predicate=$1 AND c.validation_status IN ('verified','unverified','conflicted') AND ($2::bigint IS NULL OR (r.valid_from_unix<=$2 AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=$2))) ORDER BY r.subject_entity_id,r.valid_from_unix,r.id LIMIT $3")
                .bind(predicate).bind(request.as_of_unix).bind(limit).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
        }else{
            sqlx::query("SELECT r.id,r.subject_entity_id,subject.canonical_name AS subject_name,r.predicate,r.object_entity_id,object.canonical_name AS object_name,r.source_claim_id,r.valid_from_unix,r.valid_to_unix,c.validation_status FROM knowledge_graph_relations r JOIN knowledge_graph_entities subject ON subject.id=r.subject_entity_id JOIN knowledge_graph_entities object ON object.id=r.object_entity_id JOIN knowledge_claims c ON c.id=r.source_claim_id WHERE r.predicate=? AND c.validation_status IN ('verified','unverified','conflicted') AND (? IS NULL OR (r.valid_from_unix<=? AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=?))) ORDER BY r.subject_entity_id,r.valid_from_unix,r.id LIMIT ?")
                .bind(predicate).bind(request.as_of_unix).bind(request.as_of_unix).bind(request.as_of_unix).bind(limit)
                .fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
        };
        if rows.len() > remaining {
            truncated = true;
        }
        for row in rows.into_iter().take(remaining) {
            assertions.push(GraphConflictAssertion {
                relation_id: row.get("id"),
                subject_id: row.get("subject_entity_id"),
                subject_name: row.get("subject_name"),
                predicate: row.get("predicate"),
                object_id: row.get("object_entity_id"),
                object_name: row.get("object_name"),
                source_claim_id: row.get("source_claim_id"),
                claim_validation_status: row.get("validation_status"),
                valid_from_unix: row.get("valid_from_unix"),
                valid_to_unix: row.get("valid_to_unix"),
            });
        }
        if truncated {
            break;
        }
    }

    let conflicts = find_temporal_relation_conflicts(&assertions, &predicates);
    Ok(Json(json!({
        "format": "crai-graph-conflict-evaluation-v1",
        "status": if truncated { "partial" } else { "complete" },
        "as_of_unix": request.as_of_unix,
        "exclusive_predicates": predicates,
        "scanned_assertion_count": assertions.len(),
        "candidate_conflict_count": conflicts.len(),
        "candidate_conflicts": conflicts,
        "truncated": truncated,
        "policy": "Only operator-declared mutually exclusive predicates are compared. Valid-time intervals must overlap. Results are candidates for human review and never mutate claims."
    })))
}

#[derive(Debug, Deserialize)]
pub struct KnowledgeGapRequest {
    pub entity_ids: Vec<String>,
    pub required_predicates: Vec<String>,
    pub as_of_unix: Option<i64>,
}

fn classify_knowledge_gap(assertions: &[(String, String)]) -> &'static str {
    if assertions.is_empty() {
        return "missing";
    }
    let distinct_objects = assertions
        .iter()
        .map(|(object_id, _)| object_id)
        .collect::<BTreeSet<_>>();
    if distinct_objects.len() > 1 || assertions.iter().any(|(_, status)| status == "conflicted") {
        return "conflicted";
    }
    if assertions.iter().any(|(_, status)| status == "verified") {
        "supported"
    } else {
        "unverified"
    }
}

/// Read-only coverage analysis for explicitly requested entity/predicate pairs.
/// "missing" means no eligible assertion is stored, not that the proposition is false.
pub async fn analyze_knowledge_gaps(
    State(state): State<Arc<AppState>>,
    Json(request): Json<KnowledgeGapRequest>,
) -> ApiResult {
    const MAX_ENTITIES: usize = 100;
    const MAX_PREDICATES: usize = 32;
    const MAX_ASSERTIONS: i64 = 5_000;

    if request.entity_ids.is_empty()
        || request.entity_ids.len() > MAX_ENTITIES
        || request.required_predicates.is_empty()
        || request.required_predicates.len() > MAX_PREDICATES
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Supply 1..=100 entity_ids and 1..=32 required_predicates",
        ));
    }

    let as_of = request.as_of_unix.unwrap_or_else(now_unix);
    let mut entity_ids = BTreeSet::new();
    for id in request.entity_ids {
        let id = id.trim().to_string();
        if !bounded_graph_text(&id, 128) || !entity_ids.insert(id) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "entity_ids must be unique, non-empty, and at most 128 bytes",
            ));
        }
    }
    let mut predicates = BTreeSet::new();
    for predicate in request.required_predicates {
        let predicate = predicate.trim().to_string();
        if !bounded_graph_text(&predicate, 128) || !predicates.insert(predicate) {
            return Err(err(
                StatusCode::BAD_REQUEST,
                "required_predicates must be unique, non-empty, and at most 128 bytes",
            ));
        }
    }

    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent;
        let ids=entity_ids.iter().cloned().collect::<Vec<_>>();
        let required=predicates.iter().cloned().collect::<Vec<_>>();
        let known_rows=sqlx::query("SELECT id FROM agent.knowledge_graph_entities WHERE id=ANY($1::text[])")
            .bind(&ids).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let known_entities=known_rows.into_iter().map(|r|r.get::<String,_>("id")).collect::<BTreeSet<_>>();
        let rows=if known_entities.is_empty(){Vec::new()}else{
            let known=known_entities.iter().cloned().collect::<Vec<_>>();
            sqlx::query("SELECT r.subject_entity_id,r.predicate,r.object_entity_id,c.validation_status FROM agent.knowledge_graph_relations r JOIN knowledge.claims c ON c.id=r.source_claim_id WHERE r.subject_entity_id=ANY($1::text[]) AND r.predicate=ANY($2::text[]) AND c.validation_status IN ('verified','unverified','conflicted') AND r.valid_from_unix<=$3 AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=$3) ORDER BY r.subject_entity_id,r.predicate,r.id LIMIT $4")
                .bind(&known).bind(&required).bind(as_of).bind(MAX_ASSERTIONS+1).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
        };
        let truncated=rows.len() as i64>MAX_ASSERTIONS;
        let mut grouped=BTreeMap::<(String,String),Vec<(String,String)>>::new();
        for row in rows.into_iter().take(MAX_ASSERTIONS as usize){
            let key=(row.get::<String,_>("subject_entity_id"),row.get::<String,_>("predicate"));
            grouped.entry(key).or_default().push((row.get::<String,_>("object_entity_id"),row.get::<String,_>("validation_status")));
        }
        let mut results=Vec::with_capacity(entity_ids.len()*predicates.len());
        for entity_id in &entity_ids{for predicate in &predicates{
            let known=known_entities.contains(entity_id);
            let assertions=grouped.get(&(entity_id.clone(),predicate.clone())).cloned().unwrap_or_default();
            let observed_status=if known{Some(classify_knowledge_gap(&assertions))}else{None};
            results.push(json!({"entity_id":entity_id,"predicate":predicate,
                "status":if !known{"unknown_entity"}else if truncated{"partial"}else{observed_status.unwrap_or("missing")},
                "observed_status":observed_status,"assertion_count":assertions.len(),
                "distinct_object_count":assertions.iter().map(|(object,_)|object).collect::<BTreeSet<_>>().len()}));
        }}
        return Ok(Json(json!({"format":"crai-knowledge-gap-analysis-v1","status":if truncated{"partial"}else{"complete"},
            "as_of_unix":as_of,"entity_count":entity_ids.len(),"known_entity_count":known_entities.len(),
            "predicate_count":predicates.len(),"scanned_assertion_count":grouped.values().map(Vec::len).sum::<usize>(),
            "assertion_limit":MAX_ASSERTIONS,"truncated":truncated,"results":results,
            "storage":"postgresql","policy":"Missing means no eligible assertion is stored, not that the proposition is false."})));
    }

    let mut known_builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT id FROM knowledge_graph_entities WHERE id IN (",
    );
    {
        let mut separated = known_builder.separated(",");
        for id in &entity_ids {
            separated.push_bind(id);
        }
    }
    known_builder.push(")");
    let known_rows = known_builder
        .build()
        .fetch_all(&state.agent_db)
        .await
        .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let known_entities = known_rows
        .into_iter()
        .map(|row| row.get::<String, _>("id"))
        .collect::<BTreeSet<_>>();

    let mut assertion_builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT r.subject_entity_id,r.predicate,r.object_entity_id,c.validation_status
         FROM knowledge_graph_relations r
         JOIN knowledge_claims c ON c.id=r.source_claim_id
         WHERE r.subject_entity_id IN (",
    );
    {
        let mut separated = assertion_builder.separated(",");
        for id in &known_entities {
            separated.push_bind(id);
        }
    }
    assertion_builder.push(") AND r.predicate IN (");
    {
        let mut separated = assertion_builder.separated(",");
        for predicate in &predicates {
            separated.push_bind(predicate);
        }
    }
    assertion_builder
        .push(") AND c.validation_status IN ('verified','unverified','conflicted')")
        .push(" AND (");
    assertion_builder
        .push("(r.valid_from_unix <= ")
        .push_bind(as_of)
        .push(" AND (r.valid_to_unix IS NULL OR r.valid_to_unix >= ")
        .push_bind(as_of)
        .push("))");
    assertion_builder
        .push(") ORDER BY r.subject_entity_id,r.predicate,r.id LIMIT ")
        .push_bind(MAX_ASSERTIONS + 1);

    let rows = if known_entities.is_empty() {
        Vec::new()
    } else {
        assertion_builder
            .build()
            .fetch_all(&state.agent_db)
            .await
            .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?
    };
    let truncated = rows.len() as i64 > MAX_ASSERTIONS;
    let mut grouped = BTreeMap::<(String, String), Vec<(String, String)>>::new();
    for row in rows.into_iter().take(MAX_ASSERTIONS as usize) {
        let key = (
            row.get::<String, _>("subject_entity_id"),
            row.get::<String, _>("predicate"),
        );
        grouped.entry(key).or_default().push((
            row.get::<String, _>("object_entity_id"),
            row.get::<String, _>("validation_status"),
        ));
    }

    let mut results = Vec::with_capacity(entity_ids.len() * predicates.len());
    for entity_id in &entity_ids {
        for predicate in &predicates {
            let known = known_entities.contains(entity_id);
            let assertions = grouped
                .get(&(entity_id.clone(), predicate.clone()))
                .cloned()
                .unwrap_or_default();
            let observed_status = if known {
                Some(classify_knowledge_gap(&assertions))
            } else {
                None
            };
            results.push(json!({
                "entity_id": entity_id,
                "predicate": predicate,
                "status": if !known { "unknown_entity" } else if truncated { "partial" } else { observed_status.unwrap_or("missing") },
                "observed_status": observed_status,
                "assertion_count": assertions.len(),
                "distinct_object_count": assertions.iter().map(|(object, _)| object).collect::<BTreeSet<_>>().len()
            }));
        }
    }

    Ok(Json(json!({
        "format": "crai-knowledge-gap-analysis-v1",
        "status": if truncated { "partial" } else { "complete" },
        "as_of_unix": as_of,
        "entity_count": entity_ids.len(),
        "known_entity_count": known_entities.len(),
        "predicate_count": predicates.len(),
        "scanned_assertion_count": grouped.values().map(Vec::len).sum::<usize>(),
        "assertion_limit": MAX_ASSERTIONS,
        "truncated": truncated,
        "results": results,
        "semantics": "supported means at least one verified assertion and no detected conflict; unverified means eligible assertions exist but none are verified; conflicted means competing object values or a conflicted source claim; missing means no eligible stored assertion exists and does not mean false in reality; unknown_entity means the entity ID is not stored. A partial response must not be interpreted as a complete absence or conflict assessment."
    })))
}

#[derive(Debug, Deserialize)]
pub struct CounterfactualImpactRequest {
    pub source_claim_id: String,
    pub as_of_unix: Option<i64>,
    pub max_depth: Option<usize>,
}

#[derive(Clone)]
struct CounterfactualEdge {
    id: String,
    subject_id: String,
    subject_name: String,
    predicate: String,
    object_id: String,
    object_name: String,
    source_claim_id: String,
}

fn build_counterfactual_impact_paths(
    removed_edges: &[CounterfactualEdge],
    remaining_edges: &[CounterfactualEdge],
    max_depth: usize,
    max_nodes: usize,
    max_paths: usize,
) -> (Vec<Value>, Vec<&'static str>) {
    let mut adjacency = BTreeMap::<String, Vec<usize>>::new();
    for (index, edge) in remaining_edges.iter().enumerate() {
        adjacency
            .entry(edge.subject_id.clone())
            .or_default()
            .push(index);
    }

    let mut results = Vec::new();
    let mut truncation_reasons = BTreeSet::new();
    for removed in removed_edges {
        let initial_visited =
            BTreeSet::from([removed.subject_id.clone(), removed.object_id.clone()]);
        let mut queue = VecDeque::from([(
            removed.object_id.clone(),
            vec![removed.subject_name.clone(), removed.object_name.clone()],
            Vec::<Value>::new(),
            1usize,
            initial_visited,
        )]);
        while let Some((current_id, node_names, downstream_edges, depth, visited_path)) =
            queue.pop_front()
        {
            if depth > max_depth {
                continue;
            }
            let Some(outgoing) = adjacency.get(&current_id) else {
                continue;
            };
            for edge_index in outgoing {
                let edge = &remaining_edges[*edge_index];
                if visited_path.contains(&edge.object_id) {
                    continue;
                }
                if visited_path.len() >= max_nodes {
                    truncation_reasons.insert("max_nodes_per_path");
                    continue;
                }
                if results.len() >= max_paths {
                    truncation_reasons.insert("max_paths");
                    break;
                }

                let mut next_visited = visited_path.clone();
                next_visited.insert(edge.object_id.clone());
                let mut next_nodes = node_names.clone();
                next_nodes.push(edge.object_name.clone());
                let mut next_edges = downstream_edges.clone();
                next_edges.push(json!({
                    "relation_id": edge.id,
                    "subject": edge.subject_name,
                    "predicate": edge.predicate,
                    "object": edge.object_name,
                    "source_claim_id": edge.source_claim_id
                }));
                results.push(json!({
                    "invalidated_relation": {
                        "relation_id": removed.id,
                        "subject": removed.subject_name,
                        "predicate": removed.predicate,
                        "object": removed.object_name,
                        "source_claim_id": removed.source_claim_id
                    },
                    "path_nodes": next_nodes,
                    "remaining_path_edges": next_edges,
                    "downstream_depth": depth
                }));
                queue.push_back((
                    edge.object_id.clone(),
                    next_nodes,
                    next_edges,
                    depth + 1,
                    next_visited,
                ));
            }
        }
    }
    (results, truncation_reasons.into_iter().collect())
}

/// Reports graph paths whose evidence chain begins with relations backed by a
/// selected claim. This is dependency-impact analysis, not causal inference.
pub async fn analyze_counterfactual_impact(
    State(state): State<Arc<AppState>>,
    Json(request): Json<CounterfactualImpactRequest>,
) -> ApiResult {
    const MAX_EDGE_SCAN: i64 = 5_000;
    const MAX_NODES: usize = 200;
    const MAX_PATHS: usize = 500;
    let source_claim_id = request.source_claim_id.trim();
    if !bounded_graph_text(source_claim_id, 128) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "source_claim_id must be non-empty and at most 128 bytes",
        ));
    }
    let max_depth = request.max_depth.unwrap_or(3);
    if !(1..=4).contains(&max_depth) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "max_depth must be between 1 and 4",
        ));
    }
    let as_of = request.as_of_unix.unwrap_or_else(now_unix);
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let postgres_pool=if postgres_enabled{Some(&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent)}else{None};
    let removed_rows=if let Some(pool)=postgres_pool {
        sqlx::query("SELECT r.id,r.subject_entity_id,subject.canonical_name AS subject_name,r.predicate,r.object_entity_id,object.canonical_name AS object_name,r.source_claim_id FROM agent.knowledge_graph_relations r JOIN agent.knowledge_graph_entities subject ON subject.id=r.subject_entity_id JOIN agent.knowledge_graph_entities object ON object.id=r.object_entity_id WHERE r.source_claim_id=$1 AND r.valid_from_unix<=$2 AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=$2) ORDER BY r.id LIMIT $3")
            .bind(source_claim_id).bind(as_of).bind(MAX_EDGE_SCAN+1).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
    }else{
        sqlx::query("SELECT r.id,r.subject_entity_id,subject.canonical_name AS subject_name,r.predicate,r.object_entity_id,object.canonical_name AS object_name,r.source_claim_id FROM knowledge_graph_relations r JOIN knowledge_graph_entities subject ON subject.id=r.subject_entity_id JOIN knowledge_graph_entities object ON object.id=r.object_entity_id WHERE r.source_claim_id=? AND r.valid_from_unix<=? AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=?) ORDER BY r.id LIMIT ?")
            .bind(source_claim_id).bind(as_of).bind(as_of).bind(MAX_EDGE_SCAN+1).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
    };
    if removed_rows.is_empty() {
        return Err(err(
            StatusCode::NOT_FOUND,
            "No active graph relations were found for source_claim_id",
        ));
    }
    let removed_truncated = removed_rows.len() as i64 > MAX_EDGE_SCAN;
    let removed_edges = removed_rows
        .into_iter()
        .take(MAX_EDGE_SCAN as usize)
        .map(|row| CounterfactualEdge {
            id: row.get("id"),
            subject_id: row.get("subject_entity_id"),
            subject_name: row.get("subject_name"),
            predicate: row.get("predicate"),
            object_id: row.get("object_entity_id"),
            object_name: row.get("object_name"),
            source_claim_id: row.get("source_claim_id"),
        })
        .collect::<Vec<_>>();

    let remaining_rows=if let Some(pool)=postgres_pool {
        sqlx::query("SELECT r.id,r.subject_entity_id,subject.canonical_name AS subject_name,r.predicate,r.object_entity_id,object.canonical_name AS object_name,r.source_claim_id FROM agent.knowledge_graph_relations r JOIN agent.knowledge_graph_entities subject ON subject.id=r.subject_entity_id JOIN agent.knowledge_graph_entities object ON object.id=r.object_entity_id JOIN knowledge.claims c ON c.id=r.source_claim_id WHERE r.source_claim_id<>$1 AND r.valid_from_unix<=$2 AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=$2) AND c.validation_status IN ('verified','unverified','conflicted') ORDER BY r.id LIMIT $3")
            .bind(source_claim_id).bind(as_of).bind(MAX_EDGE_SCAN+1).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
    }else{
        sqlx::query("SELECT r.id,r.subject_entity_id,subject.canonical_name AS subject_name,r.predicate,r.object_entity_id,object.canonical_name AS object_name,r.source_claim_id FROM knowledge_graph_relations r JOIN knowledge_graph_entities subject ON subject.id=r.subject_entity_id JOIN knowledge_graph_entities object ON object.id=r.object_entity_id JOIN knowledge_claims c ON c.id=r.source_claim_id WHERE r.source_claim_id<>? AND r.valid_from_unix<=? AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=?) AND c.validation_status IN ('verified','unverified','conflicted') ORDER BY r.id LIMIT ?")
            .bind(source_claim_id).bind(as_of).bind(as_of).bind(MAX_EDGE_SCAN+1).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?
    };
    let remaining_truncated = remaining_rows.len() as i64 > MAX_EDGE_SCAN;
    let remaining_edges = remaining_rows
        .into_iter()
        .take(MAX_EDGE_SCAN as usize)
        .map(|row| CounterfactualEdge {
            id: row.get("id"),
            subject_id: row.get("subject_entity_id"),
            subject_name: row.get("subject_name"),
            predicate: row.get("predicate"),
            object_id: row.get("object_entity_id"),
            object_name: row.get("object_name"),
            source_claim_id: row.get("source_claim_id"),
        })
        .collect::<Vec<_>>();
    let (paths, traversal_truncation_reasons) = build_counterfactual_impact_paths(
        &removed_edges,
        &remaining_edges,
        max_depth,
        MAX_NODES,
        MAX_PATHS,
    );
    let mut truncation_reasons = Vec::new();
    if removed_truncated {
        truncation_reasons.push("removed_relation_scan_limit");
    }
    if remaining_truncated {
        truncation_reasons.push("remaining_relation_scan_limit");
    }
    truncation_reasons.extend(traversal_truncation_reasons);
    let truncated = !truncation_reasons.is_empty();
    Ok(Json(json!({
        "format": "crai-counterfactual-dependency-impact-v1",
        "status": if truncated { "partial" } else { "complete" },
        "source_claim_id": source_claim_id,
        "as_of_unix": as_of,
        "removed_relation_count": removed_edges.len(),
        "remaining_relation_scan_count": remaining_edges.len(),
        "max_depth": max_depth,
        "max_nodes_per_removed_edge": MAX_NODES,
        "max_paths": MAX_PATHS,
        "impact_path_count": paths.len(),
        "impact_paths": paths,
        "truncated": truncated,
        "truncation_reasons": truncation_reasons,
        "semantics": "Each path starts with a relation backed by the selected source claim and continues through currently eligible directed relations. The result identifies dependency paths that would lose this evidence link if the selected claim were invalidated. It does not establish that downstream claims are false, nor does it prove causal dependence; alternate evidence paths may exist."
    })))
}

#[derive(Debug, Deserialize)]
pub struct GraphSearchQuery {
    pub q: String,
    pub as_of_unix: Option<i64>,
    pub limit: Option<usize>,
}

/// Exact-substring entity lookup with evidence-backed temporal relation expansion.
/// This is an explicit graph search API; it does not silently merge identities.
pub async fn search_graph(
    State(state): State<Arc<AppState>>,
    Query(query): Query<GraphSearchQuery>,
) -> ApiResult {
    if query.q.len() > 512 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Graph search query exceeds 512 bytes",
        ));
    }
    let needle = canonical_key(&query.q).replace(['%', '_'], "");
    if needle.chars().count() < 2 || needle.len() > 256 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Graph search query must contain 2..=256 normalized bytes",
        ));
    }
    let as_of = query.as_of_unix.unwrap_or_else(now_unix);
    let limit = query.limit.unwrap_or(100).clamp(1, 1000) as i64;
    let pattern=format!("%{needle}%");
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent;
        let rows=sqlx::query("SELECT e.id AS entity_id,e.entity_type,e.canonical_name,e.aliases_json::text AS aliases_json,r.id AS relation_id,r.predicate,r.confidence,r.extraction_confidence,r.source_claim_id,r.valid_from_unix,r.valid_to_unix,r.observed_at_unix,subject.canonical_name AS subject_name,object.canonical_name AS object_name,c.claim_text,c.evidence_reference,c.validation_status,source.canonical_url AS source_url,source.title AS source_title,version.content_sha256 AS source_sha256 FROM agent.knowledge_graph_entities e LEFT JOIN agent.knowledge_graph_relations r ON (r.subject_entity_id=e.id OR r.object_entity_id=e.id) AND r.valid_from_unix<=$1 AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=$2) AND EXISTS(SELECT 1 FROM knowledge.claims eligible WHERE eligible.id=r.source_claim_id AND eligible.validation_status IN ('verified','unverified','conflicted')) LEFT JOIN agent.knowledge_graph_entities subject ON subject.id=r.subject_entity_id LEFT JOIN agent.knowledge_graph_entities object ON object.id=r.object_entity_id LEFT JOIN knowledge.claims c ON c.id=r.source_claim_id LEFT JOIN knowledge.artifacts artifact ON artifact.id=c.artifact_id LEFT JOIN knowledge.source_versions version ON version.id=artifact.source_version_id LEFT JOIN knowledge.sources source ON source.id=version.source_id WHERE e.canonical_key LIKE $3 OR e.aliases_json::text LIKE $3 ORDER BY CASE c.validation_status WHEN 'verified' THEN 0 WHEN 'unverified' THEN 1 WHEN 'conflicted' THEN 2 ELSE 3 END,r.confidence DESC,e.canonical_key LIMIT $4")
            .bind(as_of).bind(as_of).bind(&pattern).bind(limit.saturating_add(1)).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let row_truncated=rows.len() as i64>limit;
        let mut grouped=std::collections::BTreeMap::<String,Value>::new();
        for row in rows.into_iter().take(limit as usize){
            let entity_id:String=row.get("entity_id");
            let entry=grouped.entry(entity_id.clone()).or_insert_with(||json!({"id":entity_id,"entity_type":row.get::<String,_>("entity_type"),"name":row.get::<String,_>("canonical_name"),"aliases":serde_json::from_str::<Value>(&row.get::<String,_>("aliases_json")).unwrap_or(json!([])),"relations":[]}));
            let relation_id:Option<String>=row.get("relation_id");
            if let Some(relation_id)=relation_id{
                let raw_evidence:Option<String>=row.get("evidence_reference");
                let relation=json!({"id":relation_id,"subject":row.get::<Option<String>,_>("subject_name"),"predicate":row.get::<Option<String>,_>("predicate"),"object":row.get::<Option<String>,_>("object_name"),"confidence":row.get::<Option<f64>,_>("confidence"),"extraction_confidence":row.get::<Option<f64>,_>("extraction_confidence"),"source_claim_id":row.get::<Option<String>,_>("source_claim_id"),"source_claim_text":row.get::<Option<String>,_>("claim_text"),"source_claim_status":row.get::<Option<String>,_>("validation_status"),"source_url":row.get::<Option<String>,_>("source_url"),"source_title":row.get::<Option<String>,_>("source_title"),"source_sha256":row.get::<Option<String>,_>("source_sha256"),"evidence_reference":raw_evidence.and_then(|raw|serde_json::from_str::<Value>(&raw).ok()),"valid_from_unix":row.get::<Option<i64>,_>("valid_from_unix"),"valid_to_unix":row.get::<Option<i64>,_>("valid_to_unix"),"observed_at_unix":row.get::<Option<i64>,_>("observed_at_unix")});
                if let Some(relations)=entry.get_mut("relations").and_then(Value::as_array_mut){relations.push(relation);}
            }
        }
        let matches:Vec<Value>=grouped.into_values().collect(); let match_count=matches.len();
        return Ok(Json(json!({"query":query.q,"normalized_query":needle,"as_of_unix":as_of,"matches":matches,"match_count":match_count,"row_limit":limit,"row_truncated":row_truncated,"storage":"postgresql","policy":"Only relations supported by non-rejected claims are returned. Claim status and evidence references remain visible; substring matching is lexical, not semantic."})));
    }
    let rows = sqlx::query(
        "SELECT e.id AS entity_id,e.entity_type,e.canonical_name,e.aliases_json,
                r.id AS relation_id,r.predicate,r.confidence,r.extraction_confidence,
                r.source_claim_id,r.valid_from_unix,r.valid_to_unix,r.observed_at_unix,
                subject.canonical_name AS subject_name,
                object.canonical_name AS object_name,
                c.claim_text,c.evidence_reference,c.validation_status,
                source.canonical_url AS source_url,source.title AS source_title,
                version.content_sha256 AS source_sha256
         FROM knowledge_graph_entities e
         LEFT JOIN knowledge_graph_relations r
           ON (r.subject_entity_id=e.id OR r.object_entity_id=e.id)
          AND r.valid_from_unix<=?
          AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=?)
          AND EXISTS(
              SELECT 1 FROM knowledge_claims eligible
              WHERE eligible.id=r.source_claim_id
                AND eligible.validation_status IN ('verified','unverified','conflicted')
          )
         LEFT JOIN knowledge_graph_entities subject ON subject.id=r.subject_entity_id
         LEFT JOIN knowledge_graph_entities object ON object.id=r.object_entity_id
         LEFT JOIN knowledge_claims c ON c.id=r.source_claim_id
         LEFT JOIN knowledge_artifacts artifact ON artifact.id=c.artifact_id
         LEFT JOIN knowledge_source_versions version ON version.id=artifact.source_version_id
         LEFT JOIN knowledge_sources source ON source.id=version.source_id
         WHERE e.canonical_key LIKE ? OR e.aliases_json LIKE ?
         ORDER BY CASE c.validation_status
                    WHEN 'verified' THEN 0
                    WHEN 'unverified' THEN 1
                    WHEN 'conflicted' THEN 2
                    ELSE 3
                  END,
                  r.confidence DESC,e.canonical_key
         LIMIT ?",
    )
    .bind(as_of)
    .bind(as_of)
    .bind(&pattern)
    .bind(&pattern)
    .bind(limit.saturating_add(1))
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let row_truncated = rows.len() as i64 > limit;

    let mut grouped = std::collections::BTreeMap::<String, Value>::new();
    for row in rows.into_iter().take(limit as usize) {
        let entity_id: String = row.get("entity_id");
        let entry = grouped.entry(entity_id.clone()).or_insert_with(|| json!({
            "id":entity_id,
            "entity_type":row.get::<String,_>("entity_type"),
            "name":row.get::<String,_>("canonical_name"),
            "aliases":serde_json::from_str::<Value>(&row.get::<String,_>("aliases_json")).unwrap_or(json!([])),
            "relations":[]
        }));
        let relation_id: Option<String> = row.get("relation_id");
        if let Some(relation_id) = relation_id {
            let relation = json!({
                "id":relation_id,
                "subject":row.get::<Option<String>,_>("subject_name"),
                "predicate":row.get::<Option<String>,_>("predicate"),
                "object":row.get::<Option<String>,_>("object_name"),
                "confidence":row.get::<Option<f64>,_>("confidence"),
                "extraction_confidence":row.get::<Option<f64>,_>("extraction_confidence"),
                "source_claim_id":row.get::<Option<String>,_>("source_claim_id"),
                "source_claim_text":row.get::<Option<String>,_>("claim_text"),
                "source_claim_status":row.get::<Option<String>,_>("validation_status"),
                "source_url":row.get::<Option<String>,_>("source_url"),
                "source_title":row.get::<Option<String>,_>("source_title"),
                "source_sha256":row.get::<Option<String>,_>("source_sha256"),
                "evidence_reference":row.get::<Option<String>,_>("evidence_reference")
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
                "valid_from_unix":row.get::<Option<i64>,_>("valid_from_unix"),
                "valid_to_unix":row.get::<Option<i64>,_>("valid_to_unix"),
                "observed_at_unix":row.get::<Option<i64>,_>("observed_at_unix")
            });
            if let Some(relations) = entry.get_mut("relations").and_then(Value::as_array_mut) {
                relations.push(relation);
            }
        }
    }
    let matches: Vec<Value> = grouped.into_values().collect();
    let match_count = matches.len();
    Ok(Json(json!({
        "query":query.q,
        "normalized_query":needle,
        "as_of_unix":as_of,
        "matches":matches,
        "match_count":match_count,
        "row_limit":limit,
        "row_truncated":row_truncated,
        "policy":"Only relations supported by non-rejected claims are returned. Claim status and evidence references remain visible; substring matching is lexical, not semantic."
    })))
}

#[derive(Debug, Deserialize)]
pub struct GraphTraverseQuery {
    pub q: String,
    pub as_of_unix: Option<i64>,
    pub depth: Option<usize>,
    pub limit: Option<usize>,
}

struct TraversalEdge {
    subject_id: String,
    subject_name: String,
    object_id: String,
    object_name: String,
    relation: Value,
}

fn build_traversal_paths(
    seeds: &[(String, String)],
    edges: &[TraversalEdge],
    depth: usize,
    limit: usize,
) -> Vec<Value> {
    let mut adjacency = BTreeMap::<String, Vec<usize>>::new();
    let mut entity_names = BTreeMap::<String, String>::new();
    for (id, name) in seeds {
        entity_names.insert(id.clone(), name.clone());
    }
    for (index, edge) in edges.iter().enumerate() {
        adjacency
            .entry(edge.subject_id.clone())
            .or_default()
            .push(index);
        adjacency
            .entry(edge.object_id.clone())
            .or_default()
            .push(index);
        entity_names
            .entry(edge.subject_id.clone())
            .or_insert_with(|| edge.subject_name.clone());
        entity_names
            .entry(edge.object_id.clone())
            .or_insert_with(|| edge.object_name.clone());
    }

    let mut paths = Vec::<Value>::new();
    for (seed_id, seed_name) in seeds {
        let mut visited = BTreeSet::from([seed_id.clone()]);
        let mut queue =
            VecDeque::from([(seed_id.clone(), vec![seed_id.clone()], Vec::<usize>::new())]);
        while let Some((current_id, node_ids, relation_indices)) = queue.pop_front() {
            if relation_indices.len() >= depth || paths.len() >= limit {
                continue;
            }
            let Some(incident) = adjacency.get(&current_id) else {
                continue;
            };
            for edge_index in incident {
                let edge = &edges[*edge_index];
                let next_id = if edge.subject_id == current_id {
                    edge.object_id.clone()
                } else {
                    edge.subject_id.clone()
                };
                if !visited.insert(next_id.clone()) {
                    continue;
                }
                let mut next_nodes = node_ids.clone();
                next_nodes.push(next_id.clone());
                let mut next_relations = relation_indices.clone();
                next_relations.push(*edge_index);
                let node_names = next_nodes
                    .iter()
                    .map(|id| entity_names.get(id).cloned().unwrap_or_else(|| id.clone()))
                    .collect::<Vec<_>>();
                let path_confidences = next_relations
                    .iter()
                    .map(|index| edges[*index].relation["confidence"].as_f64().unwrap_or(0.0))
                    .collect::<Vec<_>>();
                let confidence_bottleneck = path_confidences
                    .iter()
                    .copied()
                    .reduce(f64::min)
                    .unwrap_or(0.0);
                let mean_relation_confidence = if path_confidences.is_empty() {
                    0.0
                } else {
                    path_confidences.iter().sum::<f64>() / path_confidences.len() as f64
                };
                // Keep the bottleneck as the conservative confidence bound. The
                // geometric mean is a length-normalized ranking signal, not a
                // calibrated probability and must not replace source evidence.
                let confidence_geometric_mean = if path_confidences.is_empty() {
                    0.0
                } else {
                    path_confidences
                        .iter()
                        .map(|value| value.clamp(0.0, 1.0))
                        .product::<f64>()
                        .powf(1.0 / path_confidences.len() as f64)
                };
                paths.push(json!({
                    "seed_entity_id":seed_id,
                    "seed_entity":seed_name,
                    "target_entity_id":next_id,
                    "depth":next_relations.len(),
                    "nodes":node_names,
                    "confidence_bottleneck":confidence_bottleneck,
                    "mean_relation_confidence":mean_relation_confidence,
                    "confidence_geometric_mean":confidence_geometric_mean,
                    "confidence_aggregation":"heuristic_geometric_mean; source claim provenance remains authoritative",
                    "relations":next_relations.iter()
                        .map(|index| edges[*index].relation.clone())
                        .collect::<Vec<_>>()
                }));
                if next_relations.len() < depth && paths.len() < limit {
                    queue.push_back((next_id, next_nodes, next_relations));
                }
                if paths.len() >= limit {
                    break;
                }
            }
        }
        if paths.len() >= limit {
            break;
        }
    }
    paths
}

/// Bounded breadth-first traversal over evidence-backed, temporally valid edges.
/// Each seed returns at most one shortest path per reached entity; relation
/// direction is preserved in the evidence even though discovery is bidirectional.
pub async fn traverse_graph(
    State(state): State<Arc<AppState>>,
    Query(query): Query<GraphTraverseQuery>,
) -> ApiResult {
    if query.q.len() > 512 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Graph traversal query exceeds 512 bytes",
        ));
    }
    let needle = canonical_key(&query.q).replace(['%', '_'], "");
    if needle.chars().count() < 2 || needle.len() > 256 {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Graph traversal query must contain 2..=256 normalized bytes",
        ));
    }
    let depth = query.depth.unwrap_or(2);
    if !(1..=3).contains(&depth) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Graph traversal depth must be between 1 and 3",
        ));
    }
    const MAX_SEEDS: i64 = 50;
    const MAX_EDGE_SCAN: i64 = 5000;
    let limit = query.limit.unwrap_or(50).clamp(1, 100);
    let as_of = query.as_of_unix.unwrap_or_else(now_unix);
    let pattern=format!("%{needle}%");
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent;
        let seed_rows=sqlx::query("SELECT id,canonical_name FROM agent.knowledge_graph_entities WHERE canonical_key LIKE $1 OR aliases_json::text LIKE $1 ORDER BY canonical_key,id LIMIT $2")
            .bind(&pattern).bind(MAX_SEEDS+1).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let seeds_truncated=seed_rows.len() as i64>MAX_SEEDS;
        let seeds=seed_rows.into_iter().take(MAX_SEEDS as usize).map(|r|(r.get::<String,_>("id"),r.get::<String,_>("canonical_name"))).collect::<Vec<_>>();
        if seeds.is_empty(){return Ok(Json(json!({"query":query.q,"normalized_query":needle,"as_of_unix":as_of,"depth_limit":depth,"seed_count":0,"seed_limit":MAX_SEEDS,"seeds_truncated":false,"edge_scan_limit":MAX_EDGE_SCAN,"edge_scan_truncated":false,"path_limit":limit,"path_count":0,"paths":[],"policy":"No matching seed entity was found; no relation scan was performed."})));}
        let edge_rows=sqlx::query("SELECT r.id,r.subject_entity_id,r.object_entity_id,r.predicate,r.confidence,r.extraction_confidence,r.source_claim_id,r.valid_from_unix,r.valid_to_unix,r.observed_at_unix,subject.canonical_name AS subject_name,object.canonical_name AS object_name,c.claim_text,c.evidence_reference,c.validation_status,source.canonical_url AS source_url,source.title AS source_title,version.content_sha256 AS source_sha256 FROM agent.knowledge_graph_relations r JOIN agent.knowledge_graph_entities subject ON subject.id=r.subject_entity_id JOIN agent.knowledge_graph_entities object ON object.id=r.object_entity_id JOIN knowledge.claims c ON c.id=r.source_claim_id LEFT JOIN knowledge.artifacts artifact ON artifact.id=c.artifact_id LEFT JOIN knowledge.source_versions version ON version.id=artifact.source_version_id LEFT JOIN knowledge.sources source ON source.id=version.source_id WHERE r.valid_from_unix<=$1 AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=$2) AND c.validation_status IN ('verified','unverified','conflicted') ORDER BY CASE c.validation_status WHEN 'verified' THEN 0 WHEN 'unverified' THEN 1 WHEN 'conflicted' THEN 2 ELSE 3 END,r.confidence DESC,r.id LIMIT $3")
            .bind(as_of).bind(as_of).bind(MAX_EDGE_SCAN+1).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let edges_truncated=edge_rows.len() as i64>MAX_EDGE_SCAN;
        let edges=edge_rows.into_iter().take(MAX_EDGE_SCAN as usize).map(|r|{
            let subject_id:String=r.get("subject_entity_id"); let object_id:String=r.get("object_entity_id");
            let subject_name:String=r.get("subject_name"); let object_name:String=r.get("object_name");
            let raw_evidence:Option<String>=r.get("evidence_reference");
            let relation=json!({"id":r.get::<String,_>("id"),"subject_entity_id":subject_id.clone(),"subject":subject_name.clone(),"predicate":r.get::<String,_>("predicate"),"object_entity_id":object_id.clone(),"object":object_name.clone(),"confidence":r.get::<f64,_>("confidence"),"extraction_confidence":r.get::<f64,_>("extraction_confidence"),"source_claim_id":r.get::<String,_>("source_claim_id"),"source_claim_text":r.get::<String,_>("claim_text"),"source_claim_status":r.get::<String,_>("validation_status"),"source_url":r.get::<Option<String>,_>("source_url"),"source_title":r.get::<Option<String>,_>("source_title"),"source_sha256":r.get::<Option<String>,_>("source_sha256"),"evidence_reference":raw_evidence.and_then(|v|serde_json::from_str::<Value>(&v).ok()),"valid_from_unix":r.get::<i64,_>("valid_from_unix"),"valid_to_unix":r.get::<Option<i64>,_>("valid_to_unix"),"observed_at_unix":r.get::<i64,_>("observed_at_unix")});
            TraversalEdge{subject_id,subject_name,object_id,object_name,relation}
        }).collect::<Vec<_>>();
        let paths=build_traversal_paths(&seeds,&edges,depth,limit);
        return Ok(Json(json!({"query":query.q,"normalized_query":needle,"as_of_unix":as_of,"depth_limit":depth,"seed_count":seeds.len(),"seed_limit":MAX_SEEDS,"seeds_truncated":seeds_truncated,"edge_scan_limit":MAX_EDGE_SCAN,"edge_scan_truncated":edges_truncated,"path_limit":limit,"path_count":paths.len(),"paths":paths,"storage":"postgresql","policy":"Traversal is bidirectional for discovery but preserves relation direction and claim provenance. It returns one shortest path per reached entity and excludes rejected or temporally invalid claims."})));
    }

    let seed_rows = sqlx::query(
        "SELECT id,canonical_name FROM knowledge_graph_entities
         WHERE canonical_key LIKE ? OR aliases_json LIKE ?
         ORDER BY canonical_key,id LIMIT ?",
    )
    .bind(&pattern)
    .bind(&pattern)
    .bind(MAX_SEEDS + 1)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let seeds_truncated = seed_rows.len() as i64 > MAX_SEEDS;
    let seeds = seed_rows
        .into_iter()
        .take(MAX_SEEDS as usize)
        .map(|row| {
            (
                row.get::<String, _>("id"),
                row.get::<String, _>("canonical_name"),
            )
        })
        .collect::<Vec<_>>();
    if seeds.is_empty() {
        return Ok(Json(json!({
            "query":query.q,
            "normalized_query":needle,
            "as_of_unix":as_of,
            "depth_limit":depth,
            "seed_count":0,
            "seed_limit":MAX_SEEDS,
            "seeds_truncated":false,
            "edge_scan_limit":MAX_EDGE_SCAN,
            "edge_scan_truncated":false,
            "path_limit":limit,
            "path_count":0,
            "paths":[],
            "policy":"No matching seed entity was found; no relation scan was performed."
        })));
    }

    let edge_rows = sqlx::query(
        "SELECT r.id,r.subject_entity_id,r.object_entity_id,r.predicate,r.confidence,
                r.extraction_confidence,r.source_claim_id,r.valid_from_unix,r.valid_to_unix,
                r.observed_at_unix,subject.canonical_name AS subject_name,
                object.canonical_name AS object_name,c.claim_text,c.evidence_reference,
                c.validation_status,source.canonical_url AS source_url,
                source.title AS source_title,version.content_sha256 AS source_sha256
         FROM knowledge_graph_relations r
         JOIN knowledge_graph_entities subject ON subject.id=r.subject_entity_id
         JOIN knowledge_graph_entities object ON object.id=r.object_entity_id
         JOIN knowledge_claims c ON c.id=r.source_claim_id
         LEFT JOIN knowledge_artifacts artifact ON artifact.id=c.artifact_id
         LEFT JOIN knowledge_source_versions version ON version.id=artifact.source_version_id
         LEFT JOIN knowledge_sources source ON source.id=version.source_id
         WHERE r.valid_from_unix<=?
           AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=?)
           AND c.validation_status IN ('verified','unverified','conflicted')
         ORDER BY CASE c.validation_status
                    WHEN 'verified' THEN 0
                    WHEN 'unverified' THEN 1
                    WHEN 'conflicted' THEN 2
                    ELSE 3
                  END,r.confidence DESC,r.id
         LIMIT ?",
    )
    .bind(as_of)
    .bind(as_of)
    .bind(MAX_EDGE_SCAN + 1)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| err(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let edges_truncated = edge_rows.len() as i64 > MAX_EDGE_SCAN;
    let edges = edge_rows
        .into_iter()
        .take(MAX_EDGE_SCAN as usize)
        .map(|row| {
            let id: String = row.get("id");
            let subject_id: String = row.get("subject_entity_id");
            let object_id: String = row.get("object_entity_id");
            let subject_name: String = row.get("subject_name");
            let object_name: String = row.get("object_name");
            let relation = json!({
                "id":id,
                "subject_entity_id":subject_id.clone(),
                "subject":subject_name.clone(),
                "predicate":row.get::<String,_>("predicate"),
                "object_entity_id":object_id.clone(),
                "object":object_name.clone(),
                "confidence":row.get::<f64,_>("confidence"),
                "extraction_confidence":row.get::<f64,_>("extraction_confidence"),
                "source_claim_id":row.get::<String,_>("source_claim_id"),
                "source_claim_text":row.get::<String,_>("claim_text"),
                "source_claim_status":row.get::<String,_>("validation_status"),
                "source_url":row.get::<Option<String>,_>("source_url"),
                "source_title":row.get::<Option<String>,_>("source_title"),
                "source_sha256":row.get::<Option<String>,_>("source_sha256"),
                "evidence_reference":row.get::<Option<String>,_>("evidence_reference")
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
                "valid_from_unix":row.get::<i64,_>("valid_from_unix"),
                "valid_to_unix":row.get::<Option<i64>,_>("valid_to_unix"),
                "observed_at_unix":row.get::<i64,_>("observed_at_unix")
            });
            TraversalEdge {
                subject_id,
                subject_name,
                object_id,
                object_name,
                relation,
            }
        })
        .collect::<Vec<_>>();

    let paths = build_traversal_paths(&seeds, &edges, depth, limit);

    Ok(Json(json!({
        "query":query.q,
        "normalized_query":needle,
        "as_of_unix":as_of,
        "depth_limit":depth,
        "seed_count":seeds.len(),
        "seed_limit":MAX_SEEDS,
        "seeds_truncated":seeds_truncated,
        "edge_scan_limit":MAX_EDGE_SCAN,
        "edge_scan_truncated":edges_truncated,
        "path_limit":limit,
        "path_count":paths.len(),
        "paths":paths,
        "policy":"Traversal is bidirectional for discovery but preserves relation direction and claim provenance. It returns one shortest path per reached entity and excludes rejected or temporally invalid claims."
    })))
}

/// Retrieval-facing graph traversal used by chat context construction. Unlike
/// the interactive endpoint, terms are supplied by the query planner and the
/// caller decides whether historical valid-time intervals should be included.
pub(crate) async fn retrieve_graph_paths(
    pool: &SqlitePool,
    terms: &[String],
    include_temporal: bool,
    depth: usize,
    limit: usize,
) -> Result<Vec<Value>, sqlx::Error> {
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let normalized_terms = terms
        .iter()
        .take(12)
        .map(|term| term.replace(['%', '_'], ""))
        .filter(|term| term.chars().count() >= 2 && term.len() <= 256)
        .collect::<Vec<_>>();
    if normalized_terms.is_empty() {
        return Ok(Vec::new());
    }

    const MAX_SEEDS: i64 = 50;
    const MAX_EDGE_SCAN: i64 = 5000;
    let mut seed_builder = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
        "SELECT id,canonical_name FROM knowledge_graph_entities WHERE ",
    );
    for (index, term) in normalized_terms.iter().enumerate() {
        if index > 0 {
            seed_builder.push(" OR ");
        }
        let pattern = format!("%{term}%");
        seed_builder
            .push("(canonical_key LIKE ")
            .push_bind(pattern.clone())
            .push(" OR aliases_json LIKE ")
            .push_bind(pattern)
            .push(")");
    }
    seed_builder
        .push(" ORDER BY canonical_key,id LIMIT ")
        .push_bind(MAX_SEEDS);
    let seed_rows = seed_builder.build().fetch_all(pool).await?;
    let seeds = seed_rows
        .into_iter()
        .map(|row| {
            (
                row.get::<String, _>("id"),
                row.get::<String, _>("canonical_name"),
            )
        })
        .collect::<Vec<_>>();
    if seeds.is_empty() {
        return Ok(Vec::new());
    }

    let edge_rows = sqlx::query(
        "SELECT r.id,r.subject_entity_id,r.object_entity_id,r.predicate,r.confidence,
                r.extraction_confidence,r.source_claim_id,r.valid_from_unix,r.valid_to_unix,
                r.observed_at_unix,subject.canonical_name AS subject_name,
                object.canonical_name AS object_name,c.claim_text,c.evidence_reference,
                c.validation_status,source.canonical_url AS source_url,
                source.title AS source_title,version.content_sha256 AS source_sha256
         FROM knowledge_graph_relations r
         JOIN knowledge_graph_entities subject ON subject.id=r.subject_entity_id
         JOIN knowledge_graph_entities object ON object.id=r.object_entity_id
         JOIN knowledge_claims c ON c.id=r.source_claim_id
         LEFT JOIN knowledge_artifacts artifact ON artifact.id=c.artifact_id
         LEFT JOIN knowledge_source_versions version ON version.id=artifact.source_version_id
         LEFT JOIN knowledge_sources source ON source.id=version.source_id
         WHERE r.valid_from_unix<=CAST(strftime('%s','now') AS INTEGER)
           AND (?=1 OR r.valid_to_unix IS NULL
                OR r.valid_to_unix>=CAST(strftime('%s','now') AS INTEGER))
           AND c.validation_status='verified'
         ORDER BY r.valid_from_unix DESC,r.confidence DESC,r.observed_at_unix DESC,r.id
         LIMIT ?",
    )
    .bind(include_temporal as i64)
    .bind(MAX_EDGE_SCAN + 1)
    .fetch_all(pool)
    .await?;
    let edges = edge_rows
        .into_iter()
        .take(MAX_EDGE_SCAN as usize)
        .map(|row| {
            let id: String = row.get("id");
            let subject_id: String = row.get("subject_entity_id");
            let object_id: String = row.get("object_entity_id");
            let subject_name: String = row.get("subject_name");
            let object_name: String = row.get("object_name");
            let relation = json!({
                "id":id,
                "subject_entity_id":subject_id.clone(),
                "subject":subject_name.clone(),
                "predicate":row.get::<String,_>("predicate"),
                "object_entity_id":object_id.clone(),
                "object":object_name.clone(),
                "confidence":row.get::<f64,_>("confidence"),
                "extraction_confidence":row.get::<f64,_>("extraction_confidence"),
                "source_claim_id":row.get::<String,_>("source_claim_id"),
                "source_claim_text":row.get::<String,_>("claim_text"),
                "source_claim_status":row.get::<String,_>("validation_status"),
                "source_url":row.get::<Option<String>,_>("source_url"),
                "source_title":row.get::<Option<String>,_>("source_title"),
                "source_sha256":row.get::<Option<String>,_>("source_sha256"),
                "evidence_reference":row.get::<Option<String>,_>("evidence_reference")
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok()),
                "valid_from_unix":row.get::<i64,_>("valid_from_unix"),
                "valid_to_unix":row.get::<Option<i64>,_>("valid_to_unix"),
                "observed_at_unix":row.get::<i64,_>("observed_at_unix")
            });
            TraversalEdge {
                subject_id,
                subject_name,
                object_id,
                object_name,
                relation,
            }
        })
        .collect::<Vec<_>>();

    Ok(build_traversal_paths(
        &seeds,
        &edges,
        depth.clamp(1, 3),
        limit.clamp(1, 100),
    ))
}

#[derive(Debug, Deserialize)]
pub struct GraphQuery {
    pub entity_type: Option<String>,
    pub as_of_unix: Option<i64>,
    pub limit: Option<usize>,
}
pub async fn list_graph(
    State(state): State<Arc<AppState>>,
    Query(query): Query<GraphQuery>,
) -> ApiResult {
    if query
        .entity_type
        .as_deref()
        .is_some_and(|v| v.trim().is_empty() || v.len() > 64)
    {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "entity_type must be a bounded non-empty value",
        ));
    }
    let as_of = query.as_of_unix.unwrap_or_else(now_unix);
    let limit = query.limit.unwrap_or(500).clamp(1, 2000) as i64;
    let postgres_enabled=std::env::var("CRAI_POSTGRES_AGENT_WRITES").is_ok_and(|v|matches!(v.trim().to_ascii_lowercase().as_str(),"1"|"true"|"yes"|"on"));
    let (nodes,edges):(Vec<Value>,Vec<Value>)=if postgres_enabled {
        let pool=&state.postgres.as_ref().ok_or_else(||err(StatusCode::SERVICE_UNAVAILABLE,"PostgreSQL Knowledge Graph repository is unavailable"))?.agent;
        let entities=sqlx::query("SELECT id,entity_type,canonical_name,aliases_json::text AS aliases_json,created_at_unix,updated_at_unix FROM agent.knowledge_graph_entities WHERE ($1::text IS NULL OR entity_type=$1) ORDER BY entity_type,canonical_key LIMIT $2")
            .bind(query.entity_type.as_deref()).bind(limit).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let nodes=entities.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"entity_type":r.get::<String,_>("entity_type"),"name":r.get::<String,_>("canonical_name"),"aliases":serde_json::from_str::<Value>(&r.get::<String,_>("aliases_json")).unwrap_or(json!([])),"created_at_unix":r.get::<i64,_>("created_at_unix"),"updated_at_unix":r.get::<i64,_>("updated_at_unix")})).collect();
        let relations=sqlx::query("SELECT r.id,r.predicate,CASE c.validation_status WHEN 'verified' THEN r.extraction_confidence WHEN 'unverified' THEN r.extraction_confidence*0.5 WHEN 'conflicted' THEN r.extraction_confidence*0.25 ELSE 0.0 END AS confidence,r.confidence AS confidence_at_ingest,r.extraction_confidence,r.valid_from_unix,r.valid_to_unix,r.observed_at_unix,r.source_claim_id,c.validation_status AS source_claim_status,s.canonical_name AS subject,o.canonical_name AS object,s.entity_type AS subject_type,o.entity_type AS object_type FROM agent.knowledge_graph_relations r JOIN agent.knowledge_graph_entities s ON s.id=r.subject_entity_id JOIN agent.knowledge_graph_entities o ON o.id=r.object_entity_id JOIN knowledge.claims c ON c.id=r.source_claim_id WHERE c.validation_status IN ('verified','unverified','conflicted') AND r.valid_from_unix<=$1 AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=$2) AND ($3::text IS NULL OR s.entity_type=$3 OR o.entity_type=$3) ORDER BY r.confidence DESC,r.observed_at_unix DESC LIMIT $4")
            .bind(as_of).bind(as_of).bind(query.entity_type.as_deref()).bind(limit).fetch_all(pool).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let edges=relations.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"subject":r.get::<String,_>("subject"),"subject_type":r.get::<String,_>("subject_type"),"predicate":r.get::<String,_>("predicate"),"object":r.get::<String,_>("object"),"object_type":r.get::<String,_>("object_type"),"confidence":r.get::<f64,_>("confidence"),"confidence_at_ingest":r.get::<f64,_>("confidence_at_ingest"),"source_claim_status":r.get::<String,_>("source_claim_status"),"extraction_confidence":r.get::<f64,_>("extraction_confidence"),"source_claim_id":r.get::<String,_>("source_claim_id"),"valid_from_unix":r.get::<i64,_>("valid_from_unix"),"valid_to_unix":r.get::<Option<i64>,_>("valid_to_unix"),"observed_at_unix":r.get::<i64,_>("observed_at_unix")})).collect();
        (nodes,edges)
    }else{
        let entities=sqlx::query("SELECT id,entity_type,canonical_name,aliases_json,created_at_unix,updated_at_unix FROM knowledge_graph_entities WHERE (? IS NULL OR entity_type=?) ORDER BY entity_type,canonical_key LIMIT ?")
            .bind(query.entity_type.as_deref()).bind(query.entity_type.as_deref()).bind(limit).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let nodes=entities.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"entity_type":r.get::<String,_>("entity_type"),"name":r.get::<String,_>("canonical_name"),"aliases":serde_json::from_str::<Value>(&r.get::<String,_>("aliases_json")).unwrap_or(json!([])),"created_at_unix":r.get::<i64,_>("created_at_unix"),"updated_at_unix":r.get::<i64,_>("updated_at_unix")})).collect();
        let relations=sqlx::query("SELECT r.id,r.predicate,CASE c.validation_status WHEN 'verified' THEN r.extraction_confidence WHEN 'unverified' THEN r.extraction_confidence*0.5 WHEN 'conflicted' THEN r.extraction_confidence*0.25 ELSE 0.0 END AS confidence,r.confidence AS confidence_at_ingest,r.extraction_confidence,r.valid_from_unix,r.valid_to_unix,r.observed_at_unix,r.source_claim_id,c.validation_status AS source_claim_status,s.canonical_name AS subject,o.canonical_name AS object,s.entity_type AS subject_type,o.entity_type AS object_type FROM knowledge_graph_relations r JOIN knowledge_graph_entities s ON s.id=r.subject_entity_id JOIN knowledge_graph_entities o ON o.id=r.object_entity_id JOIN knowledge_claims c ON c.id=r.source_claim_id WHERE c.validation_status IN ('verified','unverified','conflicted') AND r.valid_from_unix<=? AND (r.valid_to_unix IS NULL OR r.valid_to_unix>=?) AND (? IS NULL OR s.entity_type=? OR o.entity_type=?) ORDER BY r.confidence DESC,r.observed_at_unix DESC LIMIT ?")
            .bind(as_of).bind(as_of).bind(query.entity_type.as_deref()).bind(query.entity_type.as_deref()).bind(query.entity_type.as_deref()).bind(limit).fetch_all(&state.agent_db).await.map_err(|e|err(StatusCode::INTERNAL_SERVER_ERROR,e))?;
        let edges=relations.into_iter().map(|r|json!({"id":r.get::<String,_>("id"),"subject":r.get::<String,_>("subject"),"subject_type":r.get::<String,_>("subject_type"),"predicate":r.get::<String,_>("predicate"),"object":r.get::<String,_>("object"),"object_type":r.get::<String,_>("object_type"),"confidence":r.get::<f64,_>("confidence"),"confidence_at_ingest":r.get::<f64,_>("confidence_at_ingest"),"source_claim_status":r.get::<String,_>("source_claim_status"),"extraction_confidence":r.get::<f64,_>("extraction_confidence"),"source_claim_id":r.get::<String,_>("source_claim_id"),"valid_from_unix":r.get::<i64,_>("valid_from_unix"),"valid_to_unix":r.get::<Option<i64>,_>("valid_to_unix"),"observed_at_unix":r.get::<i64,_>("observed_at_unix")})).collect();
        (nodes,edges)
    };
    let node_count = nodes.len();
    let edge_count = edges.len();
    Ok(Json(json!({
        "as_of_unix":as_of,"nodes":nodes,"edges":edges,
        "node_count":node_count,"edge_count":edge_count,
        "semantics":"Only relations supported by non-rejected claims are admitted; confidence is evidence-adjusted."
    })))
}

#[cfg(test)]
mod counterfactual_impact_tests {
    use super::*;

    fn edge(
        id: &str,
        subject_id: &str,
        subject_name: &str,
        predicate: &str,
        object_id: &str,
        object_name: &str,
        claim_id: &str,
    ) -> CounterfactualEdge {
        CounterfactualEdge {
            id: id.into(),
            subject_id: subject_id.into(),
            subject_name: subject_name.into(),
            predicate: predicate.into(),
            object_id: object_id.into(),
            object_name: object_name.into(),
            source_claim_id: claim_id.into(),
        }
    }

    #[test]
    fn impact_paths_start_at_invalidated_relation_and_follow_directed_edges() {
        let removed = vec![edge(
            "removed", "a", "Alpha", "owns", "b", "Beta", "claim-x",
        )];
        let remaining = vec![
            edge("r2", "b", "Beta", "hosts", "c", "Gamma", "claim-y"),
            edge("r3", "c", "Gamma", "uses", "d", "Delta", "claim-z"),
            edge(
                "reverse",
                "d",
                "Delta",
                "points_to",
                "a",
                "Alpha",
                "claim-q",
            ),
        ];
        let (paths, truncation_reasons) =
            build_counterfactual_impact_paths(&removed, &remaining, 3, 20, 20);
        assert_eq!(paths.len(), 2);
        assert!(truncation_reasons.is_empty());
        assert_eq!(paths[0]["invalidated_relation"]["relation_id"], "removed");
        assert_eq!(paths[0]["path_nodes"], json!(["Alpha", "Beta", "Gamma"]));
        assert_eq!(
            paths[1]["path_nodes"],
            json!(["Alpha", "Beta", "Gamma", "Delta"])
        );
        assert_eq!(paths[1]["remaining_path_edges"][1]["relation_id"], "r3");
    }

    #[test]
    fn impact_analysis_preserves_alternate_paths_to_the_same_downstream_node() {
        let removed = vec![edge(
            "removed", "a", "Alpha", "owns", "b", "Beta", "claim-x",
        )];
        let remaining = vec![
            edge("r2", "b", "Beta", "links", "c", "Gamma", "claim-y"),
            edge("r3", "b", "Beta", "links", "d", "Delta", "claim-z"),
            edge("r4", "c", "Gamma", "supports", "e", "Epsilon", "claim-q"),
            edge("r5", "d", "Delta", "supports", "e", "Epsilon", "claim-r"),
        ];
        let (paths, reasons) = build_counterfactual_impact_paths(&removed, &remaining, 3, 20, 20);
        let alternate_paths = paths
            .iter()
            .filter(|path| {
                path["path_nodes"]
                    .as_array()
                    .is_some_and(|nodes| nodes.last().and_then(Value::as_str) == Some("Epsilon"))
            })
            .count();
        assert_eq!(alternate_paths, 2);
        assert!(reasons.is_empty());
    }

    #[test]
    fn impact_paths_respect_depth_and_result_bounds() {
        let removed = vec![edge(
            "removed", "a", "Alpha", "owns", "b", "Beta", "claim-x",
        )];
        let remaining = vec![
            edge("r2", "b", "Beta", "hosts", "c", "Gamma", "claim-y"),
            edge("r3", "c", "Gamma", "uses", "d", "Delta", "claim-z"),
        ];
        let (depth_limited, depth_reasons) =
            build_counterfactual_impact_paths(&removed, &remaining, 1, 20, 20);
        assert_eq!(depth_limited.len(), 1);
        assert!(depth_reasons.is_empty());
        let (path_limited, path_reasons) =
            build_counterfactual_impact_paths(&removed, &remaining, 3, 20, 1);
        assert_eq!(path_limited.len(), 1);
        assert!(path_reasons.contains(&"max_paths"));
        let (node_limited, node_reasons) =
            build_counterfactual_impact_paths(&removed, &remaining, 3, 2, 20);
        assert_eq!(node_limited.len(), 0);
        assert!(node_reasons.contains(&"max_nodes_per_path"));
    }
}

#[cfg(test)]
mod knowledge_gap_classification_tests {
    use super::*;

    #[test]
    fn gap_classification_distinguishes_missing_unverified_supported_and_conflicted() {
        assert_eq!(classify_knowledge_gap(&[]), "missing");
        assert_eq!(
            classify_knowledge_gap(&[("object-a".into(), "unverified".into())]),
            "unverified"
        );
        assert_eq!(
            classify_knowledge_gap(&[
                ("object-a".into(), "unverified".into()),
                ("object-a".into(), "verified".into())
            ]),
            "supported"
        );
        assert_eq!(
            classify_knowledge_gap(&[
                ("object-a".into(), "verified".into()),
                ("object-b".into(), "verified".into())
            ]),
            "conflicted"
        );
        assert_eq!(
            classify_knowledge_gap(&[("object-a".into(), "conflicted".into())]),
            "conflicted"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_text_validation_rejects_control_characters_and_unbounded_values() {
        assert!(bounded_graph_text("Active Directory", 32));
        assert!(!bounded_graph_text("  ", 32));
        assert!(!bounded_graph_text("entity\nname", 32));
        assert!(!bounded_graph_text("identity", 4));
    }
    #[test]
    fn graph_traversal_returns_bounded_shortest_paths_with_entity_names() {
        let edges = vec![
            super::TraversalEdge {
                subject_id: "a".into(),
                subject_name: "Alpha".into(),
                object_id: "b".into(),
                object_name: "Beta".into(),
                relation: json!({"id":"r1","predicate":"owns","confidence":0.9,"source_claim_status":"verified"}),
            },
            super::TraversalEdge {
                subject_id: "b".into(),
                subject_name: "Beta".into(),
                object_id: "c".into(),
                object_name: "Gamma".into(),
                relation: json!({"id":"r2","predicate":"hosts","confidence":0.6,"source_claim_status":"verified"}),
            },
            super::TraversalEdge {
                subject_id: "c".into(),
                subject_name: "Gamma".into(),
                object_id: "d".into(),
                object_name: "Delta".into(),
                relation: json!({"id":"r3","predicate":"uses","confidence":0.5,"source_claim_status":"verified"}),
            },
            super::TraversalEdge {
                subject_id: "d".into(),
                subject_name: "Delta".into(),
                object_id: "c".into(),
                object_name: "Gamma".into(),
                relation: json!({"id":"r4","predicate":"loops_to","confidence":0.4,"source_claim_status":"verified"}),
            },
        ];
        let seeds = vec![("a".to_string(), "Alpha".to_string())];
        let paths = super::build_traversal_paths(&seeds, &edges, 2, 10);
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0]["nodes"], json!(["Alpha", "Beta"]));
        assert_eq!(paths[1]["nodes"], json!(["Alpha", "Beta", "Gamma"]));
        assert_eq!(paths[1]["relations"][1]["id"], "r2");
        assert_eq!(paths[1]["confidence_bottleneck"], 0.6);
        assert_eq!(paths[1]["mean_relation_confidence"], 0.75);
        assert!(
            (paths[1]["confidence_geometric_mean"].as_f64().unwrap() - (0.9_f64 * 0.6_f64).sqrt())
                .abs()
                < 1e-9
        );

        let depth_three = super::build_traversal_paths(&seeds, &edges, 3, 10);
        assert_eq!(depth_three.len(), 3);
        assert_eq!(
            depth_three[2]["nodes"],
            json!(["Alpha", "Beta", "Gamma", "Delta"])
        );
        let bounded = super::build_traversal_paths(&seeds, &edges, 3, 1);
        assert_eq!(bounded.len(), 1);
    }

    #[tokio::test]
    async fn retrieval_graph_paths_preserve_claim_provenance_across_multiple_hops() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"CREATE TABLE knowledge_graph_entities(
                id TEXT PRIMARY KEY,canonical_name TEXT NOT NULL,canonical_key TEXT NOT NULL,
                aliases_json TEXT NOT NULL
             );
             CREATE TABLE knowledge_graph_relations(
                id TEXT PRIMARY KEY,subject_entity_id TEXT NOT NULL,object_entity_id TEXT NOT NULL,
                predicate TEXT NOT NULL,confidence REAL NOT NULL,extraction_confidence REAL NOT NULL,
                source_claim_id TEXT NOT NULL,valid_from_unix INTEGER NOT NULL,
                valid_to_unix INTEGER,observed_at_unix INTEGER NOT NULL
             );
             CREATE TABLE knowledge_claims(
                id TEXT PRIMARY KEY,claim_text TEXT NOT NULL,evidence_reference TEXT,
                validation_status TEXT NOT NULL,artifact_id TEXT
             );
             CREATE TABLE knowledge_artifacts(id TEXT PRIMARY KEY,source_version_id TEXT);
             CREATE TABLE knowledge_source_versions(
                id TEXT PRIMARY KEY,content_sha256 TEXT,source_id TEXT
             );
             CREATE TABLE knowledge_sources(id TEXT PRIMARY KEY,canonical_url TEXT,title TEXT);
             INSERT INTO knowledge_graph_entities VALUES
                ('a','Alpha','alpha','[]'),('b','Beta','beta','[]'),('c','Gamma','gamma','[]');
             INSERT INTO knowledge_claims VALUES
                ('claim-1','Alpha owns Beta','{"kind":"document"}','verified','artifact-1'),
                ('claim-2','Beta hosts Gamma','{"kind":"document"}','verified','artifact-2');
             INSERT INTO knowledge_artifacts VALUES
                ('artifact-1','version-1'),('artifact-2','version-2');
             INSERT INTO knowledge_source_versions VALUES
                ('version-1','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','source-1'),
                ('version-2','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','source-2');
             INSERT INTO knowledge_sources VALUES
                ('source-1','https://example.test/alpha','Alpha source'),
                ('source-2','https://example.test/beta','Beta source');
             INSERT INTO knowledge_graph_relations VALUES
                ('r1','a','b','owns',0.9,0.9,'claim-1',1,NULL,10),
                ('r2','b','c','hosts',0.7,0.8,'claim-2',1,NULL,11),
                ('r3','a','c','future',0.95,0.95,'claim-1',9223372036854775807,NULL,12),
                ('r4','a','c','historical',0.6,0.6,'claim-1',1,2,13);"#,
        )
        .execute(&pool)
        .await
        .unwrap();

        let paths = super::retrieve_graph_paths(&pool, &["alpha".to_string()], false, 2, 10)
            .await
            .unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[1]["nodes"], json!(["Alpha", "Beta", "Gamma"]));
        assert_eq!(paths[1]["relations"][1]["source_claim_id"], "claim-2");
        assert_eq!(
            paths[1]["relations"][1]["evidence_reference"]["kind"],
            "document"
        );
        assert_eq!(
            paths[1]["relations"][1]["source_sha256"],
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
        );
        assert_eq!(paths[1]["confidence_bottleneck"], 0.7);

        let temporal_paths =
            super::retrieve_graph_paths(&pool, &["alpha".to_string()], true, 2, 10)
                .await
                .unwrap();
        assert!(
            temporal_paths.iter().any(|path| {
                path["relations"].as_array().is_some_and(|relations| {
                    relations.iter().any(|relation| relation["id"] == "r4")
                })
            }),
            "temporal retrieval should include expired historical relations"
        );
        assert!(
            !temporal_paths.iter().any(|path| {
                path["relations"].as_array().is_some_and(|relations| {
                    relations.iter().any(|relation| relation["id"] == "r3")
                })
            }),
            "temporal retrieval must never include future relations"
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn initialize_migrates_legacy_entity_identity_without_losing_rows() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE knowledge_claims(id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE knowledge_graph_entities(
                id TEXT PRIMARY KEY,entity_type TEXT NOT NULL,canonical_name TEXT NOT NULL,
                canonical_key TEXT NOT NULL,aliases_json TEXT NOT NULL DEFAULT '[]',
                created_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_graph_entities
             (id,entity_type,canonical_name,canonical_key,aliases_json,created_at_unix,updated_at_unix)
             VALUES('legacy-1','service','Domain Controller','domain controller','[]',1,1)"
        ).execute(&pool).await.unwrap();

        initialize(&pool).await.unwrap();

        let identity: String = sqlx::query_scalar(
            "SELECT identity_key FROM knowledge_graph_entities WHERE id='legacy-1'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(identity, "legacy:legacy-1");
        let index_exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name='idx_knowledge_graph_entities_identity'"
        ).fetch_one(&pool).await.unwrap();
        assert_eq!(index_exists, 1);
    }

    #[tokio::test]
    async fn initialize_backfills_normalized_alias_lookup_index() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE knowledge_claims(id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE knowledge_graph_entities(
                id TEXT PRIMARY KEY,entity_type TEXT NOT NULL,canonical_name TEXT NOT NULL,
                canonical_key TEXT NOT NULL,aliases_json TEXT NOT NULL DEFAULT '[]',
                created_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_graph_entities
             (id,entity_type,canonical_name,canonical_key,aliases_json,created_at_unix,updated_at_unix)
             VALUES('legacy-alias','service','Domain Controller','domain controller',
                    '[\"Active Directory Domain Services\"]',1,1)",
        ).execute(&pool).await.unwrap();

        initialize(&pool).await.unwrap();

        let indexed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_graph_entity_aliases
             WHERE entity_id='legacy-alias' AND entity_type='service'
               AND alias_key='active directory domain services'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(indexed, 1);
    }

    #[tokio::test]
    async fn exact_entity_and_alias_lookup_remain_available_after_two_thousand_rows() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE knowledge_claims(id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        initialize(&pool).await.unwrap();

        for index in 0..=2000 {
            let name = format!("Entity {index:04}");
            let alias = if index == 2000 {
                "[\"Late Alias\"]".to_string()
            } else {
                "[]".to_string()
            };
            sqlx::query(
                "INSERT INTO knowledge_graph_entities
                 (id,entity_type,canonical_name,canonical_key,identity_key,aliases_json,created_at_unix,updated_at_unix)
                 VALUES(?,?,?,?,?,?,1,1)",
            )
            .bind(format!("entity-{index:04}"))
            .bind("service")
            .bind(&name)
            .bind(canonical_key(&name))
            .bind(format!("identity-{index:04}"))
            .bind(alias)
            .execute(&pool).await.unwrap();
        }
        // Simulate legacy entities that predate the one-time alias-index migration.
        sqlx::query(
            "DELETE FROM knowledge_graph_migrations WHERE name='entity_alias_json_backfill_v1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        initialize(&pool).await.unwrap();

        let canonical_id: String = sqlx::query_scalar(
            "SELECT id FROM knowledge_graph_entities
             WHERE canonical_key=? AND entity_type=?",
        )
        .bind("entity 2000")
        .bind("service")
        .fetch_one(&pool)
        .await
        .unwrap();
        let alias_id: String = sqlx::query_scalar(
            "SELECT e.id FROM knowledge_graph_entity_aliases a
             JOIN knowledge_graph_entities e ON e.id=a.entity_id
             WHERE a.alias_key=? AND a.entity_type=?",
        )
        .bind("late alias")
        .bind("service")
        .fetch_one(&pool)
        .await
        .unwrap();

        assert_eq!(canonical_id, "entity-2000");
        assert_eq!(alias_id, "entity-2000");
    }

    #[test]
    fn confidence_calibration_reports_brier_log_loss_and_reliability_bins() {
        let report = super::calculate_confidence_calibration(
            &[(0.1, false), (0.9, true), (0.8, true), (0.2, false)],
            2,
        )
        .unwrap();
        assert!((report["brier_score"].as_f64().unwrap() - 0.025).abs() < 1e-12);
        assert_eq!(report["reliability_bins"][0]["count"], 2);
        assert_eq!(report["reliability_bins"][1]["count"], 2);
        assert!((report["expected_calibration_error"].as_f64().unwrap() - 0.15).abs() < 1e-12);
    }

    #[test]
    fn confidence_calibration_rejects_invalid_scores_and_bin_counts() {
        assert!(super::calculate_confidence_calibration(&[(1.1, true)], 10).is_err());
        assert!(super::calculate_confidence_calibration(&[(f64::NAN, true)], 10).is_err());
        assert!(super::calculate_confidence_calibration(&[(0.5, true)], 1).is_err());
        assert!(super::calculate_confidence_calibration(&[], 10).is_err());
    }

    #[test]
    fn graph_conflicts_require_exclusive_predicate_and_overlapping_valid_time() {
        let assertion = |id: &str, object: &str, from: i64, to: Option<i64>, predicate: &str| {
            super::GraphConflictAssertion {
                relation_id: id.into(),
                subject_id: "subject".into(),
                subject_name: "Subject".into(),
                predicate: predicate.into(),
                object_id: object.into(),
                object_name: object.into(),
                source_claim_id: format!("claim-{id}"),
                claim_validation_status: "verified".into(),
                valid_from_unix: from,
                valid_to_unix: to,
            }
        };
        let rows = vec![
            assertion("r1", "A", 10, Some(20), "primary_dc"),
            assertion("r2", "B", 15, Some(25), "primary_dc"),
            assertion("r3", "C", 26, Some(30), "primary_dc"),
            assertion("r4", "D", 10, Some(20), "has_role"),
            assertion("r5", "E", 10, Some(20), "has_role"),
            assertion("r6", "A", 31, Some(40), "primary_dc"),
        ];
        let exclusive = BTreeSet::from(["primary_dc".to_string()]);
        let conflicts = super::find_temporal_relation_conflicts(&rows, &exclusive);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0]["left"]["relation_id"], "r1");
        assert_eq!(conflicts[0]["right"]["relation_id"], "r2");
        assert_eq!(conflicts[0]["overlap"]["valid_from_unix"], 15);
        assert_eq!(conflicts[0]["overlap"]["valid_to_unix"], 20);
    }

    #[test]
    fn open_ended_relation_intervals_overlap_and_closed_boundaries_are_inclusive() {
        assert!(super::temporal_intervals_overlap(10, None, 100, Some(110)));
        assert!(super::temporal_intervals_overlap(
            10,
            Some(20),
            20,
            Some(30)
        ));
        assert!(!super::temporal_intervals_overlap(
            10,
            Some(19),
            20,
            Some(30)
        ));
    }

    #[test]
    fn canonical_key_collapses_whitespace_and_case_for_display_only() {
        assert_eq!(canonical_key("  Active   Directory "), "active directory");
    }

    #[test]
    fn fuzzy_similarity_ranks_typographical_candidates_without_identity_merge() {
        assert!(normalized_similarity("active directory", "active directroy") >= 0.82);
        assert!(normalized_similarity("active directory", "unrelated service") < 0.82);
        assert_eq!(normalized_similarity("", "entity"), 0.0);
    }
    #[test]
    fn rejected_claims_cannot_support_edges() {
        assert_eq!(evidence_factor("rejected"), None);
        assert_eq!(evidence_factor("verified"), Some(1.0));
        assert_eq!(evidence_factor("conflicted"), Some(0.25));
    }
    #[test]
    fn temporal_interval_must_be_ordered() {
        assert!(valid_temporal_interval(10, Some(10)));
        assert!(valid_temporal_interval(10, None));
        assert!(!valid_temporal_interval(11, Some(10)));
    }
}

#[cfg(test)]
mod writer_ingest_tests {
    use super::{
        GraphEntityInput, GraphIngestRequest, GraphRelationInput, IngestKnowledgeGraphCommand,
    };
    use crate::sqlite_writer::SqliteWriteQueue;
    use crate::workspace::workspace_writer_task;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn invalid_source_claim_rolls_back_entities_inserted_earlier_in_the_writer_transaction() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE knowledge_graph_entities(
                id TEXT PRIMARY KEY,entity_type TEXT NOT NULL,canonical_name TEXT NOT NULL,
                canonical_key TEXT NOT NULL,identity_key TEXT NOT NULL UNIQUE,aliases_json TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL
            )",
        ).execute(&pool).await.unwrap();
        sqlx::query(
            "CREATE TABLE knowledge_graph_entity_aliases(
                entity_id TEXT NOT NULL,entity_type TEXT NOT NULL,alias TEXT NOT NULL,
                alias_key TEXT NOT NULL,created_at_unix INTEGER NOT NULL,
                UNIQUE(entity_id,alias_key)
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE knowledge_claims(id TEXT PRIMARY KEY,validation_status TEXT NOT NULL)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TABLE knowledge_graph_relations(
                id TEXT PRIMARY KEY,subject_entity_id TEXT NOT NULL,predicate TEXT NOT NULL,
                object_entity_id TEXT NOT NULL,source_claim_id TEXT NOT NULL,
                extraction_confidence REAL NOT NULL,confidence REAL NOT NULL,
                valid_from_unix INTEGER NOT NULL,valid_to_unix INTEGER,observed_at_unix INTEGER NOT NULL,
                UNIQUE(subject_entity_id,predicate,object_entity_id,source_claim_id,valid_from_unix)
            )",
        ).execute(&pool).await.unwrap();

        let writer = SqliteWriteQueue::start(pool.clone(), "knowledge-graph-writer-test")
            .await
            .unwrap();
        let command = IngestKnowledgeGraphCommand {
            request: GraphIngestRequest {
                entities: vec![
                    GraphEntityInput {
                        name: "Active Directory".into(),
                        entity_type: "technology".into(),
                        identity_key: "technology:active-directory".into(),
                        aliases: vec!["AD".into()],
                    },
                    GraphEntityInput {
                        name: "Missing Dependency".into(),
                        entity_type: "technology".into(),
                        identity_key: "technology:missing".into(),
                        aliases: Vec::new(),
                    },
                ],
                relations: vec![GraphRelationInput {
                    subject_identity_key: "technology:active-directory".into(),
                    predicate: "depends_on".into(),
                    object_identity_key: "technology:missing".into(),
                    source_claim_id: "missing-claim".into(),
                    extraction_confidence: 0.9,
                    valid_from_unix: None,
                    valid_to_unix: None,
                }],
            },
            now_unix: 1_800_000_000,
        };
        let task = workspace_writer_task("knowledge_graph.ingest");
        let ticket = writer
            .submit_ingest_knowledge_graph_task(&task, command)
            .await
            .unwrap();
        let error = ticket.wait().await.unwrap_err();
        assert!(error.contains("Source claim not found"));
        let entities: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_graph_entities")
            .fetch_one(&pool)
            .await
            .unwrap();
        let aliases: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_graph_entity_aliases")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            entities, 0,
            "entity upsert must roll back with invalid relation input"
        );
        assert_eq!(
            aliases, 0,
            "alias upsert must roll back with invalid relation input"
        );
        writer.shutdown().await.unwrap();
    }
}
