use axum::{extract::{Path, Query, State}, http::StatusCode, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::{collections::BTreeSet, sync::Arc};

use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct ImpactQuery {
    pub symbol: String,
    pub limit: Option<usize>,
}

fn symbol_matches(candidate: &str, query: &str) -> bool {
    candidate == query || candidate.rsplit("::").next() == Some(query)
        || candidate.rsplit('.').next() == Some(query)
}

fn dependency_matches(target: &str, query: &str) -> bool {
    target == query || target.ends_with(&format!("::{query}"))
        || target.ends_with(&format!(".{query}"))
}


pub async fn analyze_dependencies(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let scan_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM workspace_scan_runs WHERE project_id = ? ORDER BY scanned_at_unix DESC, rowid DESC LIMIT 1"
    ).bind(&project_id).fetch_optional(&state.agent_db).await
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Could not load latest scan","details":e.to_string()}))))?;
    let scan_id = scan_id.ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({"error":"Project has no workspace scan"}))))?;
    let rows = sqlx::query(
        "SELECT path, analysis_json FROM workspace_semantic_files WHERE scan_id = ? AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000"
    ).bind(&scan_id).fetch_all(&state.agent_db).await
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Could not load semantic records","details":e.to_string()}))))?;
    let paths:BTreeSet<String> = rows.iter().map(|row|row.get::<String,_>("path")).collect();
    let mut by_kind=std::collections::BTreeMap::<String,usize>::new();
    let mut file_edges=Vec::<Value>::new();
    let mut unresolved=Vec::<Value>::new();
    let mut symbol_edges=0usize;
    let mut malformed=0usize;
    for row in &rows {
        let source:String=row.get("path");
        let raw:String=row.get("analysis_json");
        let Ok(analysis)=serde_json::from_str::<Value>(&raw) else {malformed+=1;continue};
        let Some(dependencies)=analysis.get("dependencies").and_then(Value::as_array) else {continue};
        for dep in dependencies {
            let kind=dep.get("dependency_kind").and_then(Value::as_str).unwrap_or("dependency");
            if kind=="system_include" {continue;}
            *by_kind.entry(kind.to_string()).or_default()+=1;
            let target=dep.get("target").and_then(Value::as_str).unwrap_or_default();
            if matches!(kind,"include"|"import"|"mod") {
                let normalized=target.replace('\\',"");
                let matched=paths.iter().find(|candidate| candidate.as_str()==normalized
                    || candidate.ends_with(&format!("/{normalized}"))
                    || (kind=="mod" && candidate.ends_with(&format!("/{normalized}.rs"))));
                if let Some(destination)=matched {
                    file_edges.push(json!({"source":source,"target":destination,"kind":kind}));
                } else {
                    unresolved.push(json!({"source":source,"target":target,"kind":kind}));
                }
            } else {
                symbol_edges+=1;
            }
        }
    }
    Ok(Json(json!({
        "project_id":project_id,"scan_id":scan_id,
        "summary":{"semantic_files":rows.len(),"file_edges":file_edges.len(),"symbol_references":symbol_edges,
            "unresolved_file_dependencies":unresolved.len(),"malformed_records":malformed},
        "dependency_kinds":by_kind,"file_edges":file_edges,"unresolved_file_dependencies":unresolved,
        "limitations":["File matching is a conservative path-suffix heuristic and may not honor compiler search paths or package aliases.",
            "Symbol references are counted but not compiler-resolved by this report."]
    })))
}

pub async fn analyze_impact(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(query): Query<ImpactQuery>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let symbol = query.symbol.trim();
    if symbol.is_empty() || symbol.len() > 256 {
        return Err((StatusCode::BAD_REQUEST, Json(json!({"error":"symbol must contain 1 to 256 bytes"}))));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let scan_id: Option<String> = sqlx::query_scalar(
        "SELECT id FROM workspace_scan_runs WHERE project_id = ? ORDER BY scanned_at_unix DESC, rowid DESC LIMIT 1"
    ).bind(&project_id).fetch_optional(&state.agent_db).await
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Could not load latest scan","details":e.to_string()}))))?;
    let scan_id = scan_id.ok_or_else(|| (StatusCode::NOT_FOUND, Json(json!({"error":"Project has no workspace scan"}))))?;
    let rows = sqlx::query(
        "SELECT path, language, analysis_json FROM workspace_semantic_files WHERE scan_id = ? AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000"
    ).bind(&scan_id).fetch_all(&state.agent_db).await
      .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":"Could not load semantic records","details":e.to_string()}))))?;

    let mut definitions=Vec::<Value>::new();
    let mut definition_paths=BTreeSet::<String>::new();
    let mut parsed=0usize;
    let mut malformed=0usize;
    for row in &rows {
        let path:String=row.get("path");
        let language:String=row.get("language");
        let raw:String=row.get("analysis_json");
        let analysis:Value=match serde_json::from_str(&raw) { Ok(v)=>v, Err(_)=>{malformed+=1;continue;} };
        parsed+=1;
        if let Some(symbols)=analysis.get("symbols").and_then(Value::as_array) {
            for item in symbols {
                let name=item.get("name").and_then(Value::as_str).unwrap_or_default();
                let qualified=item.get("qualified_name").and_then(Value::as_str).unwrap_or(name);
                if symbol_matches(name,symbol)||symbol_matches(qualified,symbol) {
                    definition_paths.insert(path.clone());
                    definitions.push(json!({"path":path,"language":language,"name":name,"qualified_name":qualified,
                        "kind":item.get("kind").cloned().unwrap_or(Value::Null),
                        "public":item.get("public").and_then(Value::as_bool).unwrap_or(false)}));
                }
            }
        }
    }
    if definitions.is_empty() {
        return Err((StatusCode::NOT_FOUND,Json(json!({"error":"Symbol was not found in latest semantic index",
            "project_id":project_id,"scan_id":scan_id,"symbol":symbol,"parsed_files":parsed,"malformed_files":malformed}))));
    }

    let mut impacted=BTreeSet::<String>::new();
    let mut incoming=0usize;
    let mut unresolved=0usize;
    for row in &rows {
        let path:String=row.get("path");
        let raw:String=row.get("analysis_json");
        let Ok(analysis)=serde_json::from_str::<Value>(&raw) else {continue};
        if let Some(dependencies)=analysis.get("dependencies").and_then(Value::as_array) {
            for dependency in dependencies {
                let target=dependency.get("target").and_then(Value::as_str).unwrap_or_default();
                if dependency_matches(target,symbol) {
                    incoming+=1;
                    if !definition_paths.contains(&path) { impacted.insert(path.clone()); }
                    if dependency.get("source_module").and_then(Value::as_str).unwrap_or_default().is_empty() {unresolved+=1;}
                }
            }
        }
    }
    let files:Vec<Value>=impacted.iter().take(limit).map(|path|json!({"path":path})).collect();
    Ok(Json(json!({
        "project_id":project_id,"scan_id":scan_id,"query":symbol,
        "resolution":{"status":if definitions.len()==1 {"unique"} else {"ambiguous"},"definition_count":definitions.len(),"definitions":definitions},
        "impact":{"incoming_references":incoming,"impacted_file_count":impacted.len(),"returned_file_count":files.len(),"files":files,"unresolved_source_modules":unresolved},
        "index":{"semantic_files":rows.len(),"parsed_files":parsed,"malformed_files":malformed,"truncated":impacted.len()>limit},
        "limitations":["Static dependency extraction only; this is not compiler-grade name resolution.",
            "Dynamic dispatch, macro expansion, conditional compilation, and runtime-generated references may be absent.",
            "Short-name matches can be ambiguous; inspect all definitions before changing code."]
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_qualified_and_short_names() {
        assert!(symbol_matches("crate::audio::Mixer","Mixer"));
        assert!(symbol_matches("Mixer","Mixer"));
        assert!(!symbol_matches("MixerFactory","Mixer"));
    }
    #[test]
    fn dependency_matching_avoids_prefix_collisions() {
        assert!(dependency_matches("crate::audio::Mixer","Mixer"));
        assert!(!dependency_matches("MixerFactory","Mixer"));
    }
}
