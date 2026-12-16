use crate::{agent_control, AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::Row;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ReplanRequest {
    pub expected_revision: i64,
    pub trigger_task_id: String,
    pub reason: String,
    #[serde(default)]
    pub updates: Vec<TaskPlanUpdate>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TaskPlanUpdate {
    pub task_id: String,
    pub priority: Option<i64>,
    pub depends_on: Option<Vec<String>>,
    pub acceptance_criteria: Option<Value>,
    pub plan_steps: Option<Value>,
    pub test_plan: Option<Value>,
    pub related_files: Option<Value>,
}

#[derive(Debug)]
struct TaskState {
    id: String,
    title: String,
    status: String,
    details: Value,
}

fn validate_dag(tasks: &BTreeMap<String, TaskState>) -> Result<(), String> {
    let mut indegree = BTreeMap::<String, usize>::new();
    let mut dependents = BTreeMap::<String, Vec<String>>::new();

    for (task_id, task) in tasks {
        indegree.insert(task_id.clone(), 0);
        let dependencies = task
            .details
            .get("depends_on")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut seen = BTreeSet::new();
        for dependency in dependencies {
            if dependency == *task_id {
                return Err(format!("Task {task_id} cannot depend on itself"));
            }
            if !seen.insert(dependency.clone()) {
                return Err(format!(
                    "Task {task_id} contains duplicate dependency {dependency}"
                ));
            }
            if !tasks.contains_key(&dependency) {
                return Err(format!(
                    "Task {task_id} references missing dependency {dependency}"
                ));
            }
            *indegree.get_mut(task_id).expect("task was inserted") += 1;
            dependents
                .entry(dependency)
                .or_default()
                .push(task_id.clone());
        }
    }

    let mut ready: VecDeque<String> = indegree
        .iter()
        .filter(|(_, degree)| **degree == 0)
        .map(|(id, _)| id.clone())
        .collect();
    let mut visited = 0usize;
    while let Some(task_id) = ready.pop_front() {
        visited += 1;
        if let Some(children) = dependents.get(&task_id) {
            for child in children {
                let degree = indegree.get_mut(child).expect("dependent task exists");
                *degree -= 1;
                if *degree == 0 {
                    ready.push_back(child.clone());
                }
            }
        }
    }

    if visited != tasks.len() {
        return Err("Task dependency cycle detected".to_string());
    }
    Ok(())
}

fn snapshot_tasks(tasks: &BTreeMap<String, TaskState>) -> Value {
    let items: Vec<Value> = tasks
        .values()
        .map(|task| {
            json!({
                "id": task.id,
                "title": task.title,
                "status": task.status,
                "details": task.details
            })
        })
        .collect();
    json!({"schema_version": 1, "tasks": items})
}

fn set_detail(details: &mut Value, key: &str, value: Value) {
    if !details.is_object() {
        *details = json!({"user_details": details.clone()});
    }
    if let Some(object) = details.as_object_mut() {
        object.insert(key.to_string(), value);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ReplanProjectCommand {
    pub project_id: String,
    pub payload: ReplanRequest,
}

pub(crate) async fn replan_project_in_writer_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: ReplanProjectCommand,
) -> Result<Value, String> {
    let project_id = command.project_id;
    let payload = command.payload;
    let reason = payload.reason.trim();
    let trigger_task_id = payload.trigger_task_id.trim();
    let project_exists = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
    if project_exists == 0 {
        return Err("NOT_FOUND: Project not found".into());
    }

    let current_revision = sqlx::query_scalar::<_, i64>(
        "SELECT COALESCE(MAX(revision), 0) FROM agent_project_plan_revisions WHERE project_id = ?",
    )
    .bind(&project_id)
    .fetch_one(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;

    if current_revision != payload.expected_revision {
        return Err(format!(
            "CONFLICT: Plan revision changed: expected {}, current {}",
            payload.expected_revision, current_revision
        ));
    }
    let new_revision = current_revision.checked_add(1).ok_or_else(|| {
        "CONFLICT: Plan revision counter is exhausted; refusing to wrap the revision".to_owned()
    })?;

    let rows = sqlx::query(
        "SELECT id,title,status,details_json FROM project_tasks WHERE project_id = ? ORDER BY id",
    )
    .bind(&project_id)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| error.to_string())?;

    let mut tasks = BTreeMap::<String, TaskState>::new();
    for row in rows {
        let id: String = row.get("id");
        let title: String = row.get("title");
        let status: String = row.get("status");
        let raw_details: Option<String> = row.get("details_json");
        let details = match raw_details {
            Some(raw) => serde_json::from_str::<Value>(&raw).map_err(|_| {
                format!("CONFLICT: Task {id} has malformed details_json; refusing to overwrite it")
            })?,
            None => json!({}),
        };
        tasks.insert(
            id.clone(),
            TaskState {
                id,
                title,
                status,
                details,
            },
        );
    }

    if !tasks.contains_key(trigger_task_id) {
        return Err("NOT_FOUND: Trigger task does not exist in this project".into());
    }

    for update in &payload.updates {
        let task = tasks.get_mut(&update.task_id).ok_or_else(|| {
            format!(
                "NOT_FOUND: Task {} does not exist in this project",
                update.task_id
            )
        })?;

        // Never rewrite active, implemented, verified, completed, or cancelled work.
        // A blocked task may be replanned, but its lifecycle status remains blocked
        // until the normal task lifecycle explicitly transitions it.
        if !matches!(task.status.as_str(), "planned" | "blocked") {
            return Err(format!("CONFLICT: Task {} is in protected lifecycle state {}; only planned or blocked tasks can be replanned", task.id, task.status));
        }

        let active_dispatches = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM agent_task_dispatches WHERE project_id = ? AND task_id = ? AND status IN ('claimed','running')",
        )
        .bind(&project_id)
        .bind(&task.id)
        .fetch_one(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
        if active_dispatches > 0 {
            return Err(format!(
                "CONFLICT: Task {} has an active dispatch lease and cannot be replanned",
                task.id
            ));
        }

        if let Some(priority) = update.priority {
            set_detail(&mut task.details, "priority", json!(priority));
        }
        if let Some(dependencies) = &update.depends_on {
            set_detail(&mut task.details, "depends_on", json!(dependencies));
        }
        if let Some(value) = &update.acceptance_criteria {
            set_detail(&mut task.details, "acceptance_criteria", value.clone());
        }
        if let Some(value) = &update.plan_steps {
            set_detail(&mut task.details, "plan_steps", value.clone());
        }
        if let Some(value) = &update.test_plan {
            set_detail(&mut task.details, "test_plan", value.clone());
        }
        if let Some(value) = &update.related_files {
            set_detail(&mut task.details, "related_files", value.clone());
        }
    }

    validate_dag(&tasks).map_err(|message| format!("CONFLICT: {message}"))?;

    for update in &payload.updates {
        let task = tasks
            .get(&update.task_id)
            .expect("validated update task exists");
        let result = sqlx::query(
            "UPDATE project_tasks SET details_json = ?, updated_at = CURRENT_TIMESTAMP
             WHERE id = ? AND project_id = ? AND status = ?",
        )
        .bind(task.details.to_string())
        .bind(&task.id)
        .bind(&project_id)
        .bind(&task.status)
        .execute(&mut *connection)
        .await
        .map_err(|error| error.to_string())?;
        if result.rows_affected() != 1 {
            return Err(format!(
                "CONFLICT: Task {} changed concurrently; reload before replanning",
                task.id
            ));
        }
    }

    let revision_id = Uuid::new_v4().to_string();
    let plan_snapshot = snapshot_tasks(&tasks);
    sqlx::query(
        "INSERT INTO agent_project_plan_revisions
         (id,project_id,revision,base_revision,trigger_task_id,reason,plan_json,created_at_unix)
         VALUES (?,?,?,?,?,?,?,?)",
    )
    .bind(&revision_id)
    .bind(&project_id)
    .bind(new_revision)
    .bind(current_revision)
    .bind(trigger_task_id)
    .bind(reason)
    .bind(plan_snapshot.to_string())
    .bind(now_unix())
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("CONFLICT: Could not persist plan revision: {error}"))?;

    agent_control::record_event_in_transaction_owned(
        connection,
        project_id.clone(),
        "project.plan_revised".to_owned(),
        Some(revision_id.clone()),
        json!({
            "revision": new_revision,
            "base_revision": current_revision,
            "trigger_task_id": trigger_task_id,
            "reason": reason,
            "updated_task_ids": payload.updates.iter().map(|item| item.task_id.as_str()).collect::<Vec<_>>(),
            "preserved_lifecycle_states": true
        }),
    )
    .await
    .map_err(|error| error.to_string())?;

    Ok(json!({
        "status": "replanned",
        "project_id": project_id,
        "revision_id": revision_id,
        "revision": new_revision,
        "base_revision": current_revision,
        "trigger_task_id": trigger_task_id,
        "updated_task_ids": payload.updates.iter().map(|item| item.task_id.as_str()).collect::<Vec<_>>(),
        "task_count": tasks.len(),
        "dag_valid": true,
        "completed_and_active_work_preserved": true,
        "scheduler_dispatch": "not_triggered; normal verification and lease-backed dispatch lifecycle remains authoritative"
    }))
}

async fn replan_project_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    project_id: String,
    payload: ReplanRequest,
) -> Result<Value, String> {
    let command = ReplanProjectCommand {
        project_id,
        payload,
    };
    let task = crate::workspace::workspace_writer_task("project.plan.replan");
    let ticket = writer.submit_replan_project_task(&task, command).await?;
    let result = ticket
        .wait()
        .await
        .map_err(|error| format!("Replan Project: {error}"))?;
    serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
        .map_err(|error| format!("Decode Project Replan result: {error}"))
}

pub async fn replan(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(payload): Json<ReplanRequest>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;

    let reason = payload.reason.trim();
    let trigger_task_id = payload.trigger_task_id.trim();
    if payload.expected_revision < 0
        || reason.is_empty()
        || reason.chars().count() > 4096
        || trigger_task_id.is_empty()
        || trigger_task_id.len() > 128
        || payload.updates.is_empty()
        || payload.updates.len() > 100
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "expected_revision must be non-negative; reason and trigger_task_id are required; updates must contain 1 to 100 entries",
        ));
    }

    let mut seen_updates = BTreeSet::new();
    for update in &payload.updates {
        if update.task_id.trim().is_empty()
            || update.task_id.len() > 128
            || !seen_updates.insert(update.task_id.clone())
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Task updates contain an invalid or duplicate task_id",
            ));
        }
        if update
            .priority
            .is_some_and(|priority| !(1..=5).contains(&priority))
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Task priority must be between 1 and 5",
            ));
        }
        if update.depends_on.as_ref().is_some_and(|items| {
            items.len() > 100
                || items
                    .iter()
                    .any(|item| item.trim().is_empty() || item.len() > 128)
        }) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "depends_on must contain at most 100 valid task IDs",
            ));
        }
        for (name, value) in [
            ("acceptance_criteria", update.acceptance_criteria.as_ref()),
            ("plan_steps", update.plan_steps.as_ref()),
            ("test_plan", update.test_plan.as_ref()),
            ("related_files", update.related_files.as_ref()),
        ] {
            if value.is_some_and(|item| item.to_string().len() > 16 * 1024) {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    format!("{name} must be 16 KiB or smaller"),
                ));
            }
        }
    }

    let result = replan_project_queued(&state.agent_writer, project_id, payload)
        .await
        .map_err(|error| {
            let (status, message) = if let Some(message) = error.strip_prefix("NOT_FOUND: ") {
                (StatusCode::NOT_FOUND, message.to_owned())
            } else if let Some(message) = error.strip_prefix("CONFLICT: ") {
                (StatusCode::CONFLICT, message.to_owned())
            } else {
                (StatusCode::INTERNAL_SERVER_ERROR, error)
            };
            api_error(status, message)
        })?;
    Ok(Json(result))
}

pub async fn list_revisions(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;

    let rows = sqlx::query(
        "SELECT id,revision,base_revision,trigger_task_id,reason,plan_json,created_at_unix
         FROM agent_project_plan_revisions WHERE project_id = ?
         ORDER BY revision DESC LIMIT 100",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let raw: String = row.get("plan_json");
            json!({
                "id": row.get::<String,_>("id"),
                "revision": row.get::<i64,_>("revision"),
                "base_revision": row.get::<i64,_>("base_revision"),
                "trigger_task_id": row.get::<Option<String>,_>("trigger_task_id"),
                "reason": row.get::<String,_>("reason"),
                "plan": serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null),
                "created_at_unix": row.get::<i64,_>("created_at_unix")
            })
        })
        .collect();

    Ok(Json(json!({
        "project_id": project_id,
        "current_revision": items.first().and_then(|item| item["revision"].as_i64()).unwrap_or(0),
        "items": items
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str, dependencies: &[&str]) -> TaskState {
        TaskState {
            id: id.to_string(),
            title: id.to_string(),
            status: "planned".to_string(),
            details: json!({"depends_on": dependencies}),
        }
    }

    #[test]
    fn accepts_valid_dependency_dag() {
        let tasks = BTreeMap::from([
            ("a".to_string(), task("a", &[])),
            ("b".to_string(), task("b", &["a"])),
            ("c".to_string(), task("c", &["a"])),
            ("d".to_string(), task("d", &["b", "c"])),
        ]);
        assert!(validate_dag(&tasks).is_ok());
    }

    #[test]
    fn rejects_dependency_cycles() {
        let tasks = BTreeMap::from([
            ("a".to_string(), task("a", &["c"])),
            ("b".to_string(), task("b", &["a"])),
            ("c".to_string(), task("c", &["b"])),
        ]);
        assert!(validate_dag(&tasks).unwrap_err().contains("cycle"));
    }

    #[test]
    fn rejects_missing_and_duplicate_dependencies() {
        let missing = BTreeMap::from([("a".to_string(), task("a", &["missing"]))]);
        assert!(validate_dag(&missing)
            .unwrap_err()
            .contains("missing dependency"));

        let duplicate = BTreeMap::from([
            ("a".to_string(), task("a", &["b", "b"])),
            ("b".to_string(), task("b", &[])),
        ]);
        assert!(validate_dag(&duplicate)
            .unwrap_err()
            .contains("duplicate dependency"));
    }
}

#[cfg(test)]
mod writer_replan_tests {
    use super::{ReplanProjectCommand, ReplanRequest};
    use crate::sqlite_writer::SqliteWriteQueue;
    use crate::workspace::workspace_writer_task;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn missing_project_replan_is_rejected_by_the_writer_operation() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE projects(id TEXT PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        let writer = SqliteWriteQueue::start(pool.clone(), "project-replan-writer-test")
            .await
            .unwrap();
        let command = ReplanProjectCommand {
            project_id: "missing-project".to_owned(),
            payload: ReplanRequest {
                expected_revision: 0,
                trigger_task_id: "task-1".to_owned(),
                reason: "test replan".to_owned(),
                updates: Vec::new(),
            },
        };
        let task = workspace_writer_task("project.plan.replan");
        let ticket = writer
            .submit_replan_project_task(&task, command)
            .await
            .unwrap();
        let error = ticket.wait().await.unwrap_err();
        assert!(error.contains("NOT_FOUND: Project not found"));
        writer.shutdown().await.unwrap();
    }
}
