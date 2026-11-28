use crate::AppState;
use axum::{extract::{Path,Query,State},http::StatusCode,Json};
use serde::Deserialize;
use serde_json::{json,Value};
use sqlx::{Row,SqliteConnection};
use std::{sync::Arc,time::{SystemTime,UNIX_EPOCH}};
use uuid::Uuid;

type ApiResult=Result<Json<Value>,(StatusCode,Json<Value>)>;
fn api_error(status:StatusCode,message:impl ToString)->(StatusCode,Json<Value>){
    (status,Json(json!({"error":message.to_string()})))
}
fn now_unix()->i64{
    SystemTime::now().duration_since(UNIX_EPOCH).map(|v|v.as_secs() as i64).unwrap_or(0)
}

pub async fn record_in_transaction(
    tx:&mut SqliteConnection,project_id:&str,task_id:Option<&str>,batch_id:&str,
    event_type:&str,summary:&str,metadata:Value
)->Result<String,String>{
    if !matches!(event_type,"proposed"|"approved"|"applied"|"rolled_back"|"verification_attached"){
        return Err("Unsupported semantic repair lineage event".into());
    }
    if summary.trim().is_empty()||summary.len()>1200||metadata.to_string().len()>16*1024{
        return Err("Repair lineage summary or metadata exceeds its bound".into());
    }
    let effective_task_id:Option<String>=if let Some(task_id)=task_id {
        Some(task_id.to_string())
    } else {
        sqlx::query_scalar("SELECT task_id FROM project_patch_batches WHERE id=? AND project_id=?")
            .bind(batch_id).bind(project_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?
            .flatten()
    };
    // Task-scoped lineage connects successive Patch Batches for the same repair task.
    // Batches without a task remain independent repair lineages.
    let repair_id=effective_task_id.as_deref().unwrap_or(batch_id);
    let sequence:i64=sqlx::query_scalar(
        "INSERT INTO semantic_repair_lineage_cursors(project_id,repair_id,last_sequence)
         VALUES(?,?,1) ON CONFLICT(project_id,repair_id) DO UPDATE
         SET last_sequence=last_sequence+1 RETURNING last_sequence"
    ).bind(project_id).bind(repair_id).fetch_one(&mut *tx).await.map_err(|e|e.to_string())?;
    let parent:Option<String>=sqlx::query_scalar(
        "SELECT id FROM semantic_repair_lineage WHERE project_id=? AND repair_id=? ORDER BY sequence DESC LIMIT 1"
    ).bind(project_id).bind(repair_id).fetch_optional(&mut *tx).await.map_err(|e|e.to_string())?;
    let id=Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO semantic_repair_lineage
        (id,project_id,task_id,patch_batch_id,repair_id,parent_event_id,sequence,event_type,summary,metadata_json,created_at_unix)
        VALUES(?,?,?,?,?,?,?,?,?,?,?)")
        .bind(&id).bind(project_id).bind(&effective_task_id).bind(batch_id).bind(repair_id).bind(parent)
        .bind(sequence).bind(event_type).bind(summary).bind(metadata.to_string()).bind(now_unix())
        .execute(&mut *tx).await.map_err(|e|e.to_string())?;
    crate::agent_control::record_event_in_transaction(&mut *tx,project_id,
        "semantic_repair.lineage_recorded",Some(&id),
        json!({"repair_id":repair_id,"patch_batch_id":batch_id,"task_id":effective_task_id,"sequence":sequence,"event_type":event_type}))
        .await.map_err(|e|e.to_string())?;
    Ok(id)
}

#[derive(Deserialize)]
pub struct LineageQuery{pub task_id:Option<String>,pub repair_id:Option<String>,pub limit:Option<i64>}

pub async fn list_lineage(
    State(state):State<Arc<AppState>>,Path(project_id):Path<String>,Query(query):Query<LineageQuery>
)->ApiResult{
    crate::agent_control::require_permission(&state,&project_id,"workspace.read","project").await?;
    let limit=query.limit.unwrap_or(100).clamp(1,500);
    let rows=sqlx::query("SELECT id,task_id,patch_batch_id,repair_id,parent_event_id,sequence,event_type,summary,metadata_json,created_at_unix
        FROM semantic_repair_lineage WHERE project_id=? AND (? IS NULL OR task_id=?)
        AND (? IS NULL OR repair_id=?) ORDER BY repair_id ASC,sequence ASC LIMIT ?")
        .bind(&project_id).bind(&query.task_id).bind(&query.task_id).bind(&query.repair_id)
        .bind(&query.repair_id).bind(limit).fetch_all(&state.agent_db).await
        .map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let events:Vec<Value>=rows.into_iter().map(|row|{
        let metadata:String=row.get("metadata_json");
        json!({"id":row.get::<String,_>("id"),"task_id":row.get::<Option<String>,_>("task_id"),
            "patch_batch_id":row.get::<String,_>("patch_batch_id"),"repair_id":row.get::<String,_>("repair_id"),
            "parent_event_id":row.get::<Option<String>,_>("parent_event_id"),"sequence":row.get::<i64,_>("sequence"),
            "event_type":row.get::<String,_>("event_type"),"summary":row.get::<String,_>("summary"),
            "metadata":serde_json::from_str::<Value>(&metadata).unwrap_or(json!({})),
            "created_at_unix":row.get::<i64,_>("created_at_unix")})
    }).collect();
    Ok(Json(json!({"project_id":project_id,"events":events,"count":events.len(),
        "append_only":true,"deletion_semantics":"Lineage rows are immutable to UPDATE; deleting a project or Patch Batch cascades its lineage rows.","lineage_model":"patch_batch_repair"})))
}
