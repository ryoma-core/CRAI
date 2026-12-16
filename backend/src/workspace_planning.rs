use crate::agent_control;
use crate::AppState;
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use uuid::Uuid;
type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;
fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error":message.to_string()})))
}
#[derive(Deserialize)]
pub struct GraphQuery {
    pub symbol: Option<String>,
    pub depth: Option<usize>,
    pub limit: Option<usize>,
}
pub async fn call_graph(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(query): Query<GraphQuery>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let scan_id:Option<String>=sqlx::query_scalar("SELECT id FROM workspace_scan_runs WHERE project_id=? ORDER BY scanned_at_unix DESC,rowid DESC LIMIT 1").bind(&project_id).fetch_optional(&state.agent_db).await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let scan_id =
        scan_id.ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project has no workspace scan"))?;
    let rows=sqlx::query("SELECT path,analysis_json FROM workspace_semantic_files WHERE scan_id=? AND analysis_json IS NOT NULL ORDER BY path LIMIT 5000").bind(&scan_id).fetch_all(&state.agent_db).await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let mut edges = Vec::new();
    let mut malformed = 0usize;
    let mut adjacency = BTreeMap::<String, Vec<String>>::new();
    for row in rows {
        let path: String = row.get("path");
        let raw: String = row.get("analysis_json");
        let analysis = match serde_json::from_str::<Value>(&raw) {
            Ok(v) => v,
            Err(_) => {
                malformed += 1;
                continue;
            }
        };
        if let Some(deps) = analysis.get("dependencies").and_then(Value::as_array) {
            for dep in deps {
                if dep.get("dependency_kind").and_then(Value::as_str) == Some("call") {
                    let caller = dep
                        .get("source_module")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let callee = dep.get("target").and_then(Value::as_str).unwrap_or("");
                    if !callee.is_empty() {
                        edges.push(json!({"file":path,"caller":caller,"callee":callee}));
                        adjacency
                            .entry(caller.to_string())
                            .or_default()
                            .push(callee.to_string());
                    }
                }
            }
        }
    }
    let limit = query.limit.unwrap_or(500).clamp(1, 2000);
    let symbol = query
        .symbol
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let filtered: Vec<Value> = edges
        .into_iter()
        .filter(|e| {
            symbol.is_none_or(|s| {
                let a = e["caller"].as_str().unwrap_or("");
                let b = e["callee"].as_str().unwrap_or("");
                a == s || a.ends_with(&format!("::{s}")) || b == s || b.ends_with(&format!("::{s}"))
            })
        })
        .take(limit)
        .collect();
    let mut reachable = Vec::new();
    if let Some(start) = symbol {
        let max_depth = query.depth.unwrap_or(2).clamp(1, 8);
        let mut queue = VecDeque::from([(start.to_string(), 0usize)]);
        let mut seen = BTreeSet::new();
        while let Some((node, depth)) = queue.pop_front() {
            if !seen.insert(node.clone()) {
                continue;
            }
            reachable.push(node.clone());
            if depth < max_depth {
                if let Some(next) = adjacency.get(&node) {
                    for item in next {
                        queue.push_back((item.clone(), depth + 1));
                    }
                }
            }
        }
    }
    Ok(Json(
        json!({"project_id":project_id,"scan_id":scan_id,"edges":filtered,"reachable":reachable,"summary":{"malformed_records":malformed},"limitations":["Call references are syntax-derived and are not compiler-resolved.","Overloads, receiver dispatch, macros, function pointers and dynamic calls may be missing."]}),
    ))
}
pub async fn project_manifest(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let root: Option<String> = sqlx::query_scalar("SELECT root_path FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_optional(&state.agent_db)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?
        .flatten();
    let root =
        root.ok_or_else(|| api_error(StatusCode::CONFLICT, "Project directory is not connected"))?;
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(|e| api_error(StatusCode::NOT_FOUND, e))?;

    let names = [
        "Cargo.toml",
        "Cargo.lock",
        "CMakeLists.txt",
        "CMakePresets.json",
        "Makefile",
        "package.json",
        "pnpm-workspace.yaml",
        "pyproject.toml",
        "requirements.txt",
        "go.mod",
        "Directory.Build.props",
        "Directory.Build.targets",
        "global.json",
    ];
    let mut manifests = Vec::new();
    for name in names {
        let path = root.join(name);
        let Ok(metadata) = tokio::fs::metadata(&path).await else {
            continue;
        };
        if !metadata.is_file() || metadata.len() > 1_048_576 {
            continue;
        }
        let content = match tokio::fs::read_to_string(&path).await {
            Ok(content) => content,
            Err(_) => {
                manifests.push(json!({"path":name,"size_bytes":metadata.len(),"parsed":false,"error":"not valid UTF-8 or unreadable"}));
                continue;
            }
        };
        let summary = if name == "Cargo.toml" {
            toml::from_str::<toml::Value>(&content).ok().map(|value| {
                let package = value.get("package");
                let workspace = value.get("workspace");
                let members = workspace.and_then(|item| item.get("members"))
                    .and_then(toml::Value::as_array)
                    .map(|items| items.iter().filter_map(toml::Value::as_str).collect::<Vec<_>>())
                    .unwrap_or_default();
                let default_members = workspace.and_then(|item| item.get("default-members"))
                    .and_then(toml::Value::as_array)
                    .map(|items| items.iter().filter_map(toml::Value::as_str).collect::<Vec<_>>())
                    .unwrap_or_default();
                let dependency_count = ["dependencies", "dev-dependencies", "build-dependencies"]
                    .iter().map(|key| value.get(key).and_then(toml::Value::as_table).map_or(0, |table| table.len())).sum::<usize>();
                json!({
                    "package": {
                        "name": package.and_then(|item| item.get("name")),
                        "version": package.and_then(|item| item.get("version")),
                        "edition": package.and_then(|item| item.get("edition")),
                        "build": package.and_then(|item| item.get("build")),
                    },
                    "workspace": {
                        "members": members,
                        "default_members": default_members,
                        "resolver": workspace.and_then(|item| item.get("resolver")),
                        "workspace_dependency_count": workspace.and_then(|item| item.get("dependencies"))
                            .and_then(toml::Value::as_table).map_or(0, |table| table.len()),
                        "member_patterns_require_expansion": members.iter().any(|member| member.contains('*') || member.contains('?')),
                    },
                    "dependency_count": dependency_count,
                    "feature_count": value.get("features").and_then(toml::Value::as_table).map_or(0, |table| table.len())
                })
            })
        } else if name == "package.json" {
            serde_json::from_str::<Value>(&content).ok().map(|value| {
                let workspaces = value.get("workspaces")
                    .and_then(|items| items.as_array().or_else(|| items.get("packages").and_then(Value::as_array)))
                    .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
                    .unwrap_or_default();
                json!({
                    "name": value.get("name"),
                    "version": value.get("version"),
                    "package_manager": value.get("packageManager"),
                    "scripts": value.get("scripts"),
                    "dependency_count": value.get("dependencies").and_then(Value::as_object).map_or(0, |items| items.len()),
                    "dev_dependency_count": value.get("devDependencies").and_then(Value::as_object).map_or(0, |items| items.len()),
                    "workspaces": workspaces
                })
            })
        } else if name.ends_with(".toml") {
            toml::from_str::<toml::Value>(&content).ok().map(|value| json!({
                "top_level_keys": value.as_table().map(|table| table.keys().cloned().collect::<Vec<_>>())
            }))
        } else if name.ends_with(".json") {
            serde_json::from_str::<Value>(&content).ok().map(|value| json!({
                "top_level_keys": value.as_object().map(|object| object.keys().cloned().collect::<Vec<_>>())
            }))
        } else {
            Some(json!({"line_count":content.lines().count()}))
        };
        manifests.push(json!({
            "path":name,
            "size_bytes":metadata.len(),
            "parsed":summary.is_some(),
            "summary":summary
        }));
    }

    Ok(Json(json!({
        "project_id":project_id,
        "root_path":root,
        "manifests":manifests,
        "limitations":[
            "Only known root-level manifest names are inspected; nested project manifests are not recursively discovered.",
            "Cargo workspace member patterns are reported but not expanded; Cargo metadata is not executed.",
            "CMake, Make, MSBuild, and pnpm files are inventoried structurally, not evaluated as complete build graphs."
        ]
    })))
}

#[derive(Deserialize)]
pub struct RememberRequest {
    pub memory_type: String,
    pub memory_key: String,
    pub content: Value,
}
pub async fn remember(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(payload): Json<RememberRequest>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let kind = payload.memory_type.trim();
    let key = payload.memory_key.trim();
    let content = payload.content.to_string();
    if kind.is_empty()
        || kind.len() > 64
        || key.is_empty()
        || key.len() > 256
        || content.len() > 65536
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Invalid memory type, key or content size",
        ));
    }
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id=?")
        .bind(&project_id)
        .fetch_one(&state.agent_db)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if exists == 0 {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    }
    let id = Uuid::new_v4().to_string();
    let write = state.agent_writer.execute(
        "workspace_planning.remember",
        vec![crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO project_memory(id,project_id,memory_type,memory_key,content_json) VALUES(?,?,?,?,?) ON CONFLICT(project_id,memory_type,memory_key) DO UPDATE SET content_json=excluded.content_json,updated_at=CURRENT_TIMESTAMP RETURNING id",
            vec![
                crate::sqlite_writer::SqliteValue::Text(id),
                crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(kind.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(key.to_owned()),
                crate::sqlite_writer::SqliteValue::Text(content),
            ],
        ).returning_text()],
    ).await.map_err(|e|api_error(StatusCode::INTERNAL_SERVER_ERROR,e))?;
    let memory_id = write.returned_text.ok_or_else(|| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "SQLite writer returned no memory ID",
        )
    })?;
    let audit_recorded = agent_control::record_event(
        &state,
        &project_id,
        "project_memory.saved",
        Some(key),
        json!({"memory_type":kind,"memory_id":memory_id}),
    )
    .await
    .is_ok();
    Ok(Json(
        json!({"id":memory_id,"project_id":project_id,"memory_type":kind,"memory_key":key,"saved":true,"audit_recorded":audit_recorded}),
    ))
}

pub async fn forget_memory(
    State(state): State<Arc<AppState>>,
    Path((project_id, memory_id)): Path<(String, String)>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    if memory_id.trim().is_empty() || memory_id.len() > 128 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Invalid project memory id",
        ));
    }
    for _attempt in 0..16 {
        let audit_statement = agent_control::audit_event_write_statement(
            &state.agent_db,
            &project_id,
            "project_memory.deleted",
            Some(&memory_id),
            "local_user",
            json!({"memory_id":memory_id,"explicit_user_action":true}),
        )
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
        let result = state
            .agent_writer
            .execute(
                "workspace_planning.forget_memory",
                vec![
                    crate::sqlite_writer::WriteStatement::new(
                        "DELETE FROM project_memory WHERE id=? AND project_id=?",
                        vec![
                            crate::sqlite_writer::SqliteValue::Text(memory_id.clone()),
                            crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                        ],
                    )
                    .expect_rows_affected(1),
                    audit_statement,
                ],
            )
            .await;
        match result {
            Ok(_) => break,
            Err(error) if error.contains("expected 1 affected row(s), received 0") => {
                let still_exists: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM project_memory WHERE id=? AND project_id=?",
                )
                .bind(&memory_id)
                .bind(&project_id)
                .fetch_one(&state.agent_db)
                .await
                .map_err(|lookup| api_error(StatusCode::INTERNAL_SERVER_ERROR, lookup))?;
                if still_exists == 0 {
                    return Err(api_error(
                        StatusCode::NOT_FOUND,
                        "Project memory record not found",
                    ));
                }
                tokio::task::yield_now().await;
            }
            Err(error) => return Err(api_error(StatusCode::INTERNAL_SERVER_ERROR, error)),
        }
        if _attempt == 15 {
            return Err(api_error(
                StatusCode::CONFLICT,
                "Audit hash chain changed repeatedly while deleting memory",
            ));
        }
    }
    Ok(Json(
        json!({"id":memory_id,"project_id":project_id,"deleted":true}),
    ))
}
#[derive(Deserialize)]
pub struct PlanRequest {
    pub goal: String,
    pub steps: Vec<String>,
}
pub async fn create_plan(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(payload): Json<PlanRequest>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let goal = payload.goal.trim();
    if goal.is_empty()
        || goal.len() > 4096
        || payload.steps.is_empty()
        || payload.steps.len() > 50
        || payload
            .steps
            .iter()
            .any(|step| step.trim().is_empty() || step.chars().count() > 200)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Provide a goal and 1-50 bounded non-empty steps",
        ));
    }

    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_one(&state.agent_db)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if exists == 0 {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    }

    // Retrieve a small set of prior project experiences to inform the plan.
    let terms: Vec<String> = goal
        .split_whitespace()
        .map(str::to_lowercase)
        .take(12)
        .collect();
    let memory_rows = sqlx::query(
        "SELECT id, memory_type, memory_key, content_json FROM project_memory
         WHERE project_id = ? ORDER BY updated_at DESC, id LIMIT 500",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let mut memories = Vec::<(usize, String, Value)>::new();
    for row in memory_rows {
        let id: String = row.get("id");
        let kind: String = row.get("memory_type");
        let key: String = row.get("memory_key");
        let raw: String = row.get("content_json");
        let haystack = format!("{kind} {key} {raw}").to_lowercase();
        let score = terms
            .iter()
            .map(|term| haystack.matches(term.as_str()).count())
            .sum::<usize>();
        if score > 0 {
            let content = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
            memories.push((
                score,
                id.clone(),
                json!({"id":id,"memory_type":kind,"memory_key":key,"content":content}),
            ));
        }
    }
    memories.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let relevant_experience: Vec<Value> = memories
        .into_iter()
        .take(5)
        .map(|(score, _, mut item)| {
            item["relevance_score"] = json!(score);
            item
        })
        .collect();

    let plan_id = Uuid::new_v4().to_string();
    let task_ids: Vec<String> = (0..payload.steps.len())
        .map(|_| Uuid::new_v4().to_string())
        .collect();
    let mut tasks = Vec::new();
    let mut task_writes = Vec::with_capacity(payload.steps.len());
    for (index, step) in payload.steps.iter().enumerate() {
        let id = &task_ids[index];
        let dependencies = if index == 0 {
            Vec::<String>::new()
        } else {
            vec![task_ids[index - 1].clone()]
        };
        let details = json!({
            "plan_id":plan_id,"goal":goal,"sequence":index+1,
            "priority":3,"depends_on":dependencies,
            "file_changes_require_explicit_user_approval":true
        });
        task_writes.push(crate::sqlite_writer::WriteStatement::new(
            "INSERT INTO project_tasks(id,project_id,title,details_json) VALUES(?,?,?,?)",
            vec![
                crate::sqlite_writer::SqliteValue::Text(id.clone()),
                crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                crate::sqlite_writer::SqliteValue::Text(step.trim().to_owned()),
                crate::sqlite_writer::SqliteValue::Text(details.to_string()),
            ],
        ));
        tasks.push(json!({"id":id,"sequence":index+1,"title":step.trim(),"status":"planned",
            "priority":3,"depends_on":if index == 0 { Vec::<String>::new() } else { vec![task_ids[index-1].clone()] }}));
    }
    state
        .agent_writer
        .execute("workspace_planning.create_plan", task_writes)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let audit_recorded = agent_control::record_event(
        &state,
        &project_id,
        "project_plan.created",
        Some(&plan_id),
        json!({"goal":goal,"task_count":tasks.len()}),
    )
    .await
    .is_ok();
    Ok(Json(json!({
        "plan_id":plan_id,"project_id":project_id,"goal":goal,"status":"planned","audit_recorded":audit_recorded,
        "execution_started":false,"tasks":tasks,"relevant_experience":relevant_experience,
        "note":"Planning only. No commands are executed and no workspace files are changed."
    })))
}

fn project_memory_relevance_score(
    terms: &[String],
    memory_type: &str,
    memory_key: &str,
    content: &str,
    age_days: f64,
) -> f64 {
    let memory_type = memory_type.to_lowercase();
    let memory_key = memory_key.to_lowercase();
    let content = content.to_lowercase();
    let mut score = 0.0;
    for term in terms {
        score += memory_type.matches(term.as_str()).count() as f64 * 1.5;
        score += memory_key.matches(term.as_str()).count() as f64 * 2.5;
        score += content.matches(term.as_str()).count() as f64;
    }
    if score <= 0.0 {
        return 0.0;
    }
    let age = if age_days.is_finite() {
        age_days.max(0.0)
    } else {
        3650.0
    };
    score / (1.0 + age / 90.0)
}

#[derive(Deserialize)]
pub struct MemorySearchQuery {
    pub q: String,
    pub limit: Option<usize>,
}

/// Searches project experience records without SQL LIKE patterns, so user
/// input cannot accidentally turn into wildcard matching semantics.
pub async fn search_memory(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Query(query): Query<MemorySearchQuery>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let terms: Vec<String> = query
        .q
        .split_whitespace()
        .map(|term| term.to_lowercase())
        .filter(|term| !term.is_empty())
        .take(16)
        .collect();
    if terms.is_empty() || query.q.len() > 512 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "q must contain 1-512 bytes of searchable text",
        ));
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_one(&state.agent_db)
        .await
        .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    if exists == 0 {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    }
    let rows = sqlx::query(
        "SELECT id, memory_type, memory_key, content_json, source_scan_id, created_at, updated_at,
                MAX(0.0, julianday('now') - julianday(updated_at)) AS age_days
         FROM project_memory WHERE project_id = ? ORDER BY updated_at DESC, id LIMIT 2000",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|e| api_error(StatusCode::INTERNAL_SERVER_ERROR, e))?;

    let mut ranked: Vec<(f64, String, Value)> = Vec::new();
    for row in rows {
        let id: String = row.get("id");
        let memory_type: String = row.get("memory_type");
        let memory_key: String = row.get("memory_key");
        let raw: String = row.get("content_json");
        let age_days: f64 = row.try_get("age_days").unwrap_or(3650.0);
        let score =
            project_memory_relevance_score(&terms, &memory_type, &memory_key, &raw, age_days);
        if score <= 0.0 {
            continue;
        }
        let content = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
        ranked.push((
            score,
            id.clone(),
            json!({
                "id": id,
                "memory_type": memory_type,
                "memory_key": memory_key,
                "content": content,
                "source_scan_id": row.get::<Option<String>, _>("source_scan_id"),
                "created_at": row.get::<String, _>("created_at"),
                "updated_at": row.get::<String, _>("updated_at")
            }),
        ));
    }
    ranked.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });
    let total = ranked.len();
    let items: Vec<Value> = ranked
        .into_iter()
        .take(limit)
        .map(|(score, _, mut item)| {
            item["relevance_score"] = json!(score);
            item
        })
        .collect();
    Ok(Json(json!({
        "project_id": project_id,
        "query": query.q,
        "items": items,
        "pagination": {"total_matches": total, "limit": limit, "candidate_limit": 2000},
        "ranking": "weighted memory-type/key/content lexical score with 90-day recency decay; bounded heuristic, not BM25"
    })))
}

#[cfg(test)]
mod memory_ranking_tests {
    use super::*;

    #[test]
    fn project_memory_search_prefers_matching_keys_and_recent_records() {
        let terms = vec!["repair".to_string(), "cargo".to_string()];
        let recent = project_memory_relevance_score(
            &terms,
            "failure",
            "cargo-build-repair",
            "cargo repair succeeded",
            1.0,
        );
        let old = project_memory_relevance_score(
            &terms,
            "failure",
            "cargo-build-repair",
            "cargo repair succeeded",
            365.0,
        );
        let weak =
            project_memory_relevance_score(&terms, "misc", "unrelated", "nothing relevant", 1.0);
        assert!(recent > old);
        assert!(recent > weak);
        assert_eq!(
            project_memory_relevance_score(&terms, "misc", "unrelated", "nothing relevant", 1.0),
            0.0
        );
    }
}
