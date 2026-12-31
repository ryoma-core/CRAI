use crate::{agent_control, AppState};
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use std::{collections::HashMap, sync::Arc};
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn err(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "error": message.to_string() })))
}

fn bounded_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max
}

#[derive(Debug, Deserialize)]
pub struct NativeTelemetryInput {
    pub runtime_instance_id: String,
    pub model_fingerprint: String,
    pub process_id: i64,
    pub observed_at_unix_ms: i64,
    pub kv_capacity_bytes: Option<i64>,
    pub kv_used_bytes: Option<i64>,
    pub kv_occupied_cells: Option<i64>,
    pub kv_total_cells: Option<i64>,
    pub kv_type_k: Option<String>,
    pub kv_type_v: Option<String>,
    pub moe_cache_capacity_bytes: Option<i64>,
    pub moe_cache_resident_bytes: Option<i64>,
    pub moe_cache_hits: Option<i64>,
    pub moe_cache_misses: Option<i64>,
    pub moe_cache_evictions: Option<i64>,
    pub moe_cpu_fallbacks: Option<i64>,
    pub moe_transfer_bytes: Option<i64>,
    pub moe_transfer_duration_us: Option<i64>,
    pub moe_prefetch_hits: Option<i64>,
    pub moe_prefetch_misses: Option<i64>,
    #[serde(default)]
    pub layers: Vec<NativeMoeLayerInput>,
}

#[derive(Debug, Deserialize)]
pub struct NativeMoeLayerInput {
    pub layer_index: i64,
    pub expert_count: i64,
    pub resident_expert_count: i64,
    pub invocation_count: i64,
    pub cache_hit_count: i64,
    pub cache_miss_count: i64,
    pub eviction_count: i64,
    pub transfer_bytes: i64,
    pub transfer_duration_us: i64,
    pub cpu_fallback_count: i64,
}

fn valid_nonnegative(values: &[Option<i64>]) -> bool {
    values.iter().flatten().all(|value| *value >= 0)
}

fn validate(input: &NativeTelemetryInput) -> bool {
    bounded_text(&input.runtime_instance_id, 128)
        && bounded_text(&input.model_fingerprint, 128)
        && input.process_id > 0
        && input.observed_at_unix_ms > 0
        && valid_nonnegative(&[
            input.kv_capacity_bytes,
            input.kv_used_bytes,
            input.kv_occupied_cells,
            input.kv_total_cells,
            input.moe_cache_capacity_bytes,
            input.moe_cache_resident_bytes,
            input.moe_cache_hits,
            input.moe_cache_misses,
            input.moe_cache_evictions,
            input.moe_cpu_fallbacks,
            input.moe_transfer_bytes,
            input.moe_transfer_duration_us,
            input.moe_prefetch_hits,
            input.moe_prefetch_misses,
        ])
        && input
            .kv_used_bytes
            .zip(input.kv_capacity_bytes)
            .is_none_or(|(used, capacity)| used <= capacity)
        && input
            .kv_occupied_cells
            .zip(input.kv_total_cells)
            .is_none_or(|(used, total)| used <= total)
        && input
            .moe_cache_resident_bytes
            .zip(input.moe_cache_capacity_bytes)
            .is_none_or(|(used, capacity)| used <= capacity)
        && input
            .kv_type_k
            .as_ref()
            .is_none_or(|value| bounded_text(value, 32))
        && input
            .kv_type_v
            .as_ref()
            .is_none_or(|value| bounded_text(value, 32))
        && input.layers.len() <= 256
        && {
            let mut indices = std::collections::HashSet::with_capacity(input.layers.len());
            input
                .layers
                .iter()
                .all(|layer| indices.insert(layer.layer_index))
        }
        && input.layers.iter().all(|layer| {
            layer.layer_index >= 0
                && layer.expert_count >= 0
                && layer.resident_expert_count >= 0
                && layer.resident_expert_count <= layer.expert_count
                && layer.invocation_count >= 0
                && layer.cache_hit_count >= 0
                && layer.cache_miss_count >= 0
                && layer.eviction_count >= 0
                && layer.transfer_bytes >= 0
                && layer.transfer_duration_us >= 0
                && layer.cpu_fallback_count >= 0
        })
}

pub async fn initialize(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS native_runtime_telemetry (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            runtime_instance_id TEXT NOT NULL,
            model_fingerprint TEXT NOT NULL,
            process_id INTEGER NOT NULL CHECK(process_id > 0),
            observed_at_unix_ms INTEGER NOT NULL CHECK(observed_at_unix_ms > 0),
            kv_capacity_bytes INTEGER,
            kv_used_bytes INTEGER,
            kv_occupied_cells INTEGER,
            kv_total_cells INTEGER,
            kv_type_k TEXT,
            kv_type_v TEXT,
            moe_cache_capacity_bytes INTEGER,
            moe_cache_resident_bytes INTEGER,
            moe_cache_hits INTEGER,
            moe_cache_misses INTEGER,
            moe_cache_evictions INTEGER,
            moe_cpu_fallbacks INTEGER,
            moe_transfer_bytes INTEGER,
            moe_transfer_duration_us INTEGER,
            moe_prefetch_hits INTEGER,
            moe_prefetch_misses INTEGER,
            layer_count INTEGER NOT NULL DEFAULT 0,
            created_at_unix INTEGER NOT NULL,
            UNIQUE(project_id, runtime_instance_id, observed_at_unix_ms)
        )"#,
    )
    .execute(pool)
    .await?;
    let telemetry_columns = sqlx::query("PRAGMA table_info(native_runtime_telemetry)")
        .fetch_all(pool)
        .await?;
    let has_cpu_fallbacks = telemetry_columns
        .iter()
        .any(|row| row.get::<String, _>("name") == "moe_cpu_fallbacks");
    if !has_cpu_fallbacks {
        sqlx::query("ALTER TABLE native_runtime_telemetry ADD COLUMN moe_cpu_fallbacks INTEGER")
            .execute(pool)
            .await?;
    }
    sqlx::query(
        r#"CREATE TABLE IF NOT EXISTS native_moe_layer_telemetry (
            telemetry_id TEXT NOT NULL REFERENCES native_runtime_telemetry(id) ON DELETE CASCADE,
            layer_index INTEGER NOT NULL CHECK(layer_index >= 0),
            expert_count INTEGER NOT NULL CHECK(expert_count >= 0),
            resident_expert_count INTEGER NOT NULL CHECK(resident_expert_count BETWEEN 0 AND expert_count),
            invocation_count INTEGER NOT NULL CHECK(invocation_count >= 0),
            cache_hit_count INTEGER NOT NULL CHECK(cache_hit_count >= 0),
            cache_miss_count INTEGER NOT NULL CHECK(cache_miss_count >= 0),
            eviction_count INTEGER NOT NULL CHECK(eviction_count >= 0),
            transfer_bytes INTEGER NOT NULL CHECK(transfer_bytes >= 0),
            transfer_duration_us INTEGER NOT NULL CHECK(transfer_duration_us >= 0),
            cpu_fallback_count INTEGER NOT NULL CHECK(cpu_fallback_count >= 0),
            PRIMARY KEY(telemetry_id, layer_index)
        )"#,
    )
    .execute(pool)
    .await?;
    sqlx::query("CREATE INDEX IF NOT EXISTS idx_native_runtime_telemetry_history ON native_runtime_telemetry(project_id, observed_at_unix_ms DESC)")
        .execute(pool)
        .await?;
    Ok(())
}

async fn postgres_history(pool: &sqlx::PgPool, project_id: &str) -> Result<Value, String> {
    let rows=sqlx::query("SELECT * FROM telemetry.native_runtime_telemetry WHERE project_id=$1 ORDER BY observed_at_unix_ms DESC,id DESC LIMIT 300")
  .bind(project_id).fetch_all(pool).await.map_err(|e|e.to_string())?;
    let ids = rows
        .iter()
        .map(|r| r.get::<String, _>("id"))
        .collect::<Vec<_>>();
    let mut layers_by_id = HashMap::<String, Vec<Value>>::new();
    for batch in ids.chunks(25) {
        if batch.is_empty() {
            continue;
        }
        let layer_rows=sqlx::query("SELECT telemetry_id,layer_index,expert_count,resident_expert_count,invocation_count,cache_hit_count,cache_miss_count,eviction_count,transfer_bytes,transfer_duration_us,cpu_fallback_count FROM telemetry.native_moe_layer_telemetry WHERE telemetry_id=ANY($1) ORDER BY telemetry_id,layer_index")
   .bind(batch).fetch_all(pool).await.map_err(|e|e.to_string())?;
        for l in layer_rows {
            let id: String = l.get("telemetry_id");
            layers_by_id.entry(id).or_default().push(json!({
    "layer_index":l.get::<i64,_>("layer_index"),"expert_count":l.get::<i64,_>("expert_count"),
    "resident_expert_count":l.get::<i64,_>("resident_expert_count"),"invocation_count":l.get::<i64,_>("invocation_count"),
    "cache_hit_count":l.get::<i64,_>("cache_hit_count"),"cache_miss_count":l.get::<i64,_>("cache_miss_count"),
    "eviction_count":l.get::<i64,_>("eviction_count"),"transfer_bytes":l.get::<i64,_>("transfer_bytes"),
    "transfer_duration_us":l.get::<i64,_>("transfer_duration_us"),"cpu_fallback_count":l.get::<i64,_>("cpu_fallback_count")
   }));
        }
    }
    let mut samples = Vec::with_capacity(rows.len());
    for r in rows {
        let id: String = r.get("id");
        samples.push(json!({
   "id":id,"runtime_instance_id":r.get::<String,_>("runtime_instance_id"),
   "model_fingerprint":r.get::<String,_>("model_fingerprint"),"process_id":r.get::<i64,_>("process_id"),
   "observed_at_unix_ms":r.get::<i64,_>("observed_at_unix_ms"),
   "kv":{"capacity_bytes":r.try_get::<Option<i64>,_>("kv_capacity_bytes").unwrap_or(None),
    "used_bytes":r.try_get::<Option<i64>,_>("kv_used_bytes").unwrap_or(None),
    "occupied_cells":r.try_get::<Option<i64>,_>("kv_occupied_cells").unwrap_or(None),
    "total_cells":r.try_get::<Option<i64>,_>("kv_total_cells").unwrap_or(None),
    "type_k":r.try_get::<Option<String>,_>("kv_type_k").unwrap_or(None),
    "type_v":r.try_get::<Option<String>,_>("kv_type_v").unwrap_or(None)},
   "moe":{"cache_capacity_bytes":r.try_get::<Option<i64>,_>("moe_cache_capacity_bytes").unwrap_or(None),
    "cache_resident_bytes":r.try_get::<Option<i64>,_>("moe_cache_resident_bytes").unwrap_or(None),
    "cache_hits":r.try_get::<Option<i64>,_>("moe_cache_hits").unwrap_or(None),
    "cache_misses":r.try_get::<Option<i64>,_>("moe_cache_misses").unwrap_or(None),
    "cache_evictions":r.try_get::<Option<i64>,_>("moe_cache_evictions").unwrap_or(None),
    "cpu_fallbacks":r.try_get::<Option<i64>,_>("moe_cpu_fallbacks").unwrap_or(None),
    "transfer_bytes":r.try_get::<Option<i64>,_>("moe_transfer_bytes").unwrap_or(None),
    "transfer_duration_us":r.try_get::<Option<i64>,_>("moe_transfer_duration_us").unwrap_or(None),
    "prefetch_hits":r.try_get::<Option<i64>,_>("moe_prefetch_hits").unwrap_or(None),
    "prefetch_misses":r.try_get::<Option<i64>,_>("moe_prefetch_misses").unwrap_or(None)},
   "layers":layers_by_id.remove(&id).unwrap_or_default()
  }));
    }
    samples.reverse();
    Ok(json!({"samples":samples,"count":samples.len()}))
}

pub async fn record(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<NativeTelemetryInput>,
) -> ApiResult {
    agent_control::require_control_auth(&headers)?;
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if !validate(&input) {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "Invalid native runtime telemetry payload",
        ));
    }
    if let Some(postgres) = state.postgres.as_ref() {
        let telemetry_id = Uuid::new_v4().to_string();
        let snapshot = crate::postgres::PgNativeRuntimeTelemetry {
            id: telemetry_id.clone(),
            project_id: project_id.clone(),
            runtime_instance_id: input.runtime_instance_id.clone(),
            model_fingerprint: input.model_fingerprint.clone(),
            process_id: input.process_id,
            observed_at_unix_ms: input.observed_at_unix_ms,
            kv_capacity_bytes: input.kv_capacity_bytes,
            kv_used_bytes: input.kv_used_bytes,
            kv_occupied_cells: input.kv_occupied_cells,
            kv_total_cells: input.kv_total_cells,
            kv_type_k: input.kv_type_k.clone(),
            kv_type_v: input.kv_type_v.clone(),
            moe_cache_capacity_bytes: input.moe_cache_capacity_bytes,
            moe_cache_resident_bytes: input.moe_cache_resident_bytes,
            moe_cache_hits: input.moe_cache_hits,
            moe_cache_misses: input.moe_cache_misses,
            moe_cache_evictions: input.moe_cache_evictions,
            moe_cpu_fallbacks: input.moe_cpu_fallbacks,
            moe_transfer_bytes: input.moe_transfer_bytes,
            moe_transfer_duration_us: input.moe_transfer_duration_us,
            moe_prefetch_hits: input.moe_prefetch_hits,
            moe_prefetch_misses: input.moe_prefetch_misses,
            created_at_unix: chrono_unix(),
        };
        let layers = input
            .layers
            .iter()
            .map(|l| crate::postgres::PgNativeMoeLayerTelemetry {
                layer_index: l.layer_index,
                expert_count: l.expert_count,
                resident_expert_count: l.resident_expert_count,
                invocation_count: l.invocation_count,
                cache_hit_count: l.cache_hit_count,
                cache_miss_count: l.cache_miss_count,
                eviction_count: l.eviction_count,
                transfer_bytes: l.transfer_bytes,
                transfer_duration_us: l.transfer_duration_us,
                cpu_fallback_count: l.cpu_fallback_count,
            })
            .collect::<Vec<_>>();
        let inserted = crate::postgres::pg_record_native_runtime_telemetry(
            &postgres.telemetry,
            &snapshot,
            &layers,
        )
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        return Ok(Json(if inserted {
            json!({"success":true,"duplicate":false,"telemetry_id":telemetry_id,"layer_count":input.layers.len(),"storage":"postgresql"})
        } else {
            json!({"success":true,"duplicate":true,"runtime_instance_id":input.runtime_instance_id,"observed_at_unix_ms":input.observed_at_unix_ms,"storage":"postgresql"})
        }));
    }

    let telemetry_id = Uuid::new_v4().to_string();
    let now = chrono_unix();
    let mut statements = vec![crate::sqlite_writer::WriteStatement::new(
        r#"INSERT INTO native_runtime_telemetry (
            id, project_id, runtime_instance_id, model_fingerprint, process_id,
            observed_at_unix_ms, kv_capacity_bytes, kv_used_bytes, kv_occupied_cells,
            kv_total_cells, kv_type_k, kv_type_v, moe_cache_capacity_bytes,
            moe_cache_resident_bytes, moe_cache_hits, moe_cache_misses, moe_cache_evictions,
            moe_cpu_fallbacks, moe_transfer_bytes, moe_transfer_duration_us, moe_prefetch_hits,
            moe_prefetch_misses, layer_count, created_at_unix
        ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)
        ON CONFLICT(project_id, runtime_instance_id, observed_at_unix_ms) DO NOTHING"#,
        vec![
            crate::sqlite_writer::SqliteValue::Text(telemetry_id.clone()),
            crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
            crate::sqlite_writer::SqliteValue::Text(input.runtime_instance_id.clone()),
            crate::sqlite_writer::SqliteValue::Text(input.model_fingerprint.clone()),
            crate::sqlite_writer::SqliteValue::Integer(input.process_id),
            crate::sqlite_writer::SqliteValue::Integer(input.observed_at_unix_ms),
            input
                .kv_capacity_bytes
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .kv_used_bytes
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .kv_occupied_cells
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .kv_total_cells
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .kv_type_k
                .clone()
                .map(crate::sqlite_writer::SqliteValue::Text)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .kv_type_v
                .clone()
                .map(crate::sqlite_writer::SqliteValue::Text)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_cache_capacity_bytes
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_cache_resident_bytes
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_cache_hits
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_cache_misses
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_cache_evictions
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_cpu_fallbacks
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_transfer_bytes
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_transfer_duration_us
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_prefetch_hits
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            input
                .moe_prefetch_misses
                .map(crate::sqlite_writer::SqliteValue::Integer)
                .unwrap_or(crate::sqlite_writer::SqliteValue::Null),
            crate::sqlite_writer::SqliteValue::Integer(input.layers.len() as i64),
            crate::sqlite_writer::SqliteValue::Integer(now),
        ],
    )];
    for layer in &input.layers {
        statements.push(crate::sqlite_writer::WriteStatement::new(
            r#"INSERT INTO native_moe_layer_telemetry (
                telemetry_id,layer_index,expert_count,resident_expert_count,
                invocation_count,cache_hit_count,cache_miss_count,eviction_count,
                transfer_bytes,transfer_duration_us,cpu_fallback_count
            )
            SELECT ?,?,?,?,?,?,?,?,?,?,?
            WHERE EXISTS (SELECT 1 FROM native_runtime_telemetry WHERE id=?)"#,
            vec![
                crate::sqlite_writer::SqliteValue::Text(telemetry_id.clone()),
                crate::sqlite_writer::SqliteValue::Integer(layer.layer_index),
                crate::sqlite_writer::SqliteValue::Integer(layer.expert_count),
                crate::sqlite_writer::SqliteValue::Integer(layer.resident_expert_count),
                crate::sqlite_writer::SqliteValue::Integer(layer.invocation_count),
                crate::sqlite_writer::SqliteValue::Integer(layer.cache_hit_count),
                crate::sqlite_writer::SqliteValue::Integer(layer.cache_miss_count),
                crate::sqlite_writer::SqliteValue::Integer(layer.eviction_count),
                crate::sqlite_writer::SqliteValue::Integer(layer.transfer_bytes),
                crate::sqlite_writer::SqliteValue::Integer(layer.transfer_duration_us),
                crate::sqlite_writer::SqliteValue::Integer(layer.cpu_fallback_count),
                crate::sqlite_writer::SqliteValue::Text(telemetry_id.clone()),
            ],
        ));
    }
    state
        .agent_writer
        .execute("native-runtime-telemetry-persist", statements)
        .await
        .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let inserted: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM native_runtime_telemetry WHERE id=?")
            .bind(&telemetry_id)
            .fetch_one(&state.agent_db)
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if inserted == 0 {
        return Ok(Json(json!({
            "success": true,
            "duplicate": true,
            "runtime_instance_id": input.runtime_instance_id,
            "observed_at_unix_ms": input.observed_at_unix_ms
        })));
    }

    Ok(Json(json!({
        "success": true,
        "duplicate": false,
        "telemetry_id": telemetry_id,
        "layer_count": input.layers.len()
    })))
}

pub async fn history(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    if let Some(postgres) = state.postgres.as_ref() {
        let result = postgres_history(&postgres.telemetry, &project_id)
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        return Ok(Json(result));
    }
    let rows = sqlx::query(
        r#"SELECT * FROM (
            SELECT * FROM native_runtime_telemetry
            WHERE project_id=?
            ORDER BY observed_at_unix_ms DESC, id DESC LIMIT 300
        ) ORDER BY observed_at_unix_ms ASC, id ASC"#,
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    // Avoid one layer query per sample. Fetch layer rows in bounded groups so
    // history remains efficient without materializing all 300 x 256 possible
    // layer records in one unbounded result set.
    let telemetry_ids = rows
        .iter()
        .map(|row| row.get::<String, _>("id"))
        .collect::<Vec<_>>();
    let mut layers_by_telemetry = HashMap::<String, Vec<Value>>::with_capacity(rows.len());
    for id_batch in telemetry_ids.chunks(25) {
        let mut query = sqlx::QueryBuilder::<sqlx::Sqlite>::new(
            "SELECT telemetry_id, layer_index, expert_count, resident_expert_count, invocation_count, cache_hit_count, cache_miss_count, eviction_count, transfer_bytes, transfer_duration_us, cpu_fallback_count FROM native_moe_layer_telemetry WHERE telemetry_id IN (",
        );
        let mut separated = query.separated(",");
        for id in id_batch {
            separated.push_bind(id.as_str());
        }
        separated.push_unseparated(") ORDER BY telemetry_id, layer_index");
        let layer_rows = query
            .build()
            .fetch_all(&state.agent_db)
            .await
            .map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e))?;
        for layer in layer_rows {
            let telemetry_id: String = layer.get("telemetry_id");
            layers_by_telemetry
                .entry(telemetry_id)
                .or_default()
                .push(json!({
                    "layer_index": layer.get::<i64,_>("layer_index"),
                    "expert_count": layer.get::<i64,_>("expert_count"),
                    "resident_expert_count": layer.get::<i64,_>("resident_expert_count"),
                    "invocation_count": layer.get::<i64,_>("invocation_count"),
                    "cache_hit_count": layer.get::<i64,_>("cache_hit_count"),
                    "cache_miss_count": layer.get::<i64,_>("cache_miss_count"),
                    "eviction_count": layer.get::<i64,_>("eviction_count"),
                    "transfer_bytes": layer.get::<i64,_>("transfer_bytes"),
                    "transfer_duration_us": layer.get::<i64,_>("transfer_duration_us"),
                    "cpu_fallback_count": layer.get::<i64,_>("cpu_fallback_count")
                }));
        }
    }

    let mut samples = Vec::with_capacity(rows.len());
    for row in rows {
        let id: String = row.get("id");
        let layers = layers_by_telemetry.remove(&id).unwrap_or_default();
        samples.push(json!({
            "id": id,
            "runtime_instance_id": row.get::<String,_>("runtime_instance_id"),
            "model_fingerprint": row.get::<String,_>("model_fingerprint"),
            "process_id": row.get::<i64,_>("process_id"),
            "observed_at_unix_ms": row.get::<i64,_>("observed_at_unix_ms"),
            "kv": {
                "capacity_bytes": row.try_get::<Option<i64>,_>("kv_capacity_bytes").unwrap_or(None),
                "used_bytes": row.try_get::<Option<i64>,_>("kv_used_bytes").unwrap_or(None),
                "occupied_cells": row.try_get::<Option<i64>,_>("kv_occupied_cells").unwrap_or(None),
                "total_cells": row.try_get::<Option<i64>,_>("kv_total_cells").unwrap_or(None),
                "type_k": row.try_get::<Option<String>,_>("kv_type_k").unwrap_or(None),
                "type_v": row.try_get::<Option<String>,_>("kv_type_v").unwrap_or(None)
            },
            "moe": {
                "cache_capacity_bytes": row.try_get::<Option<i64>,_>("moe_cache_capacity_bytes").unwrap_or(None),
                "cache_resident_bytes": row.try_get::<Option<i64>,_>("moe_cache_resident_bytes").unwrap_or(None),
                "cache_hits": row.try_get::<Option<i64>,_>("moe_cache_hits").unwrap_or(None),
                "cache_misses": row.try_get::<Option<i64>,_>("moe_cache_misses").unwrap_or(None),
                "cache_evictions": row.try_get::<Option<i64>,_>("moe_cache_evictions").unwrap_or(None),
                "cpu_fallbacks": row.try_get::<Option<i64>,_>("moe_cpu_fallbacks").unwrap_or(None),
                "transfer_bytes": row.try_get::<Option<i64>,_>("moe_transfer_bytes").unwrap_or(None),
                "transfer_duration_us": row.try_get::<Option<i64>,_>("moe_transfer_duration_us").unwrap_or(None),
                "prefetch_hits": row.try_get::<Option<i64>,_>("moe_prefetch_hits").unwrap_or(None),
                "prefetch_misses": row.try_get::<Option<i64>,_>("moe_prefetch_misses").unwrap_or(None)
            },
            "layers": layers
        }));
    }
    Ok(Json(json!({ "samples": samples, "count": samples.len() })))
}

fn chrono_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> NativeTelemetryInput {
        NativeTelemetryInput {
            runtime_instance_id: "runtime-1".into(),
            model_fingerprint: "sha256:abc".into(),
            process_id: 1234,
            observed_at_unix_ms: 1_800_000_000_000,
            kv_capacity_bytes: Some(1024),
            kv_used_bytes: Some(512),
            kv_occupied_cells: Some(10),
            kv_total_cells: Some(20),
            kv_type_k: Some("f16".into()),
            kv_type_v: Some("q8_0".into()),
            moe_cache_capacity_bytes: Some(4096),
            moe_cache_resident_bytes: Some(2048),
            moe_cache_hits: Some(5),
            moe_cache_misses: Some(2),
            moe_cache_evictions: Some(1),
            moe_cpu_fallbacks: Some(5),
            moe_transfer_bytes: Some(8192),
            moe_transfer_duration_us: Some(400),
            moe_prefetch_hits: Some(3),
            moe_prefetch_misses: Some(1),
            layers: vec![NativeMoeLayerInput {
                layer_index: 2,
                expert_count: 8,
                resident_expert_count: 4,
                invocation_count: 100,
                cache_hit_count: 50,
                cache_miss_count: 10,
                eviction_count: 2,
                transfer_bytes: 1024,
                transfer_duration_us: 80,
                cpu_fallback_count: 5,
            }],
        }
    }

    #[test]
    fn accepts_consistent_native_snapshot() {
        assert!(validate(&sample()));
    }

    #[test]
    fn rejects_kv_usage_above_allocator_capacity() {
        let mut input = sample();
        input.kv_used_bytes = Some(1025);
        assert!(!validate(&input));
    }

    #[test]
    fn rejects_invalid_expert_residency_and_negative_counters() {
        let mut input = sample();
        input.layers[0].resident_expert_count = 9;
        assert!(!validate(&input));
        let mut input = sample();
        input.moe_cache_hits = Some(-1);
        assert!(!validate(&input));
        let mut input = sample();
        input.moe_cpu_fallbacks = Some(-1);
        assert!(!validate(&input));
    }

    #[test]
    fn rejects_duplicate_layer_indices() {
        let mut input = sample();
        let duplicate = NativeMoeLayerInput {
            layer_index: 2,
            expert_count: 8,
            resident_expert_count: 4,
            invocation_count: 1,
            cache_hit_count: 1,
            cache_miss_count: 0,
            eviction_count: 0,
            transfer_bytes: 0,
            transfer_duration_us: 0,
            cpu_fallback_count: 0,
        };
        input.layers.push(duplicate);
        assert!(!validate(&input));
    }

    #[test]
    fn rejects_unbounded_layer_payload() {
        let mut input = sample();
        input.layers = (0..257)
            .map(|index| NativeMoeLayerInput {
                layer_index: index,
                expert_count: 0,
                resident_expert_count: 0,
                invocation_count: 0,
                cache_hit_count: 0,
                cache_miss_count: 0,
                eviction_count: 0,
                transfer_bytes: 0,
                transfer_duration_us: 0,
                cpu_fallback_count: 0,
            })
            .collect();
        assert!(!validate(&input));
    }
}
