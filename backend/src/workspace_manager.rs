use serde_json::{json, Value};
use sqlx::SqliteConnection;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn truncate_text(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

/// Parameters for the task-scoped shared Agent Workspace projection.
pub(crate) struct SharedAgentWorkspaceUpdate<'a> {
    pub(crate) project_id: String,
    pub(crate) task_id: String,
    pub(crate) role: String,
    pub(crate) stage: String,
    pub(crate) cycle: usize,
    pub(crate) status: String,
    pub(crate) output: Value,
    pub(crate) recipients: Vec<&'static str>,
    pub(crate) details: &'a mut Option<Value>,
}

/// Owns the only write path for the task-scoped shared Agent Workspace.
/// Callers must provide the caller's existing transaction so role-state,
/// message delivery, and workspace projection remain one atomic transition.
pub(crate) async fn persist_shared_agent_workspace(
    tx: &mut SqliteConnection,
    update: SharedAgentWorkspaceUpdate<'_>,
) -> Result<(), String> {
    let SharedAgentWorkspaceUpdate {
        project_id,
        task_id,
        role,
        stage,
        cycle,
        status,
        output,
        recipients,
        details,
    } = update;
    let mut document = details.take().unwrap_or_else(|| json!({}));
    let object = document
        .as_object_mut()
        .ok_or("Task details must be a JSON object to maintain the shared Agent Workspace")?;
    let workspace = object
        .entry("_agent_workspace".to_string())
        .or_insert_with(|| json!({"version":1,"revision":0,"sections":[]}));
    if !workspace.is_object() {
        return Err("Task _agent_workspace must be a JSON object".into());
    }
    if !workspace.get("sections").is_some_and(Value::is_array) {
        workspace["sections"] = json!([]);
    }

    let now = now_unix();
    let revision = workspace
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .saturating_add(1);
    let summary = output
        .get("summary")
        .and_then(Value::as_str)
        .or_else(|| output.get("error").and_then(Value::as_str))
        .or_else(|| output.get("reason").and_then(Value::as_str))
        .unwrap_or("No summary was recorded.");
    let evidence_refs = output
        .get("evidence_refs")
        .and_then(Value::as_array)
        .map(|items| Value::Array(items.iter().take(16).cloned().collect()))
        .unwrap_or_else(|| json!([]));
    let next_action = if status == "running" {
        "await_role_completion".to_string()
    } else {
        recipients
            .first()
            .copied()
            .map(str::to_string)
            .unwrap_or_else(|| {
                if status == "failed" {
                    "user_intervention_or_recovery".into()
                } else {
                    "none".into()
                }
            })
    };
    let section_id = format!("{}:{}:{}", role, stage, cycle);
    let section = json!({
        "section_id":section_id.clone(),
        "owner":role.as_str(),
        "stage":stage.as_str(),
        "cycle":cycle,
        "status":match status.as_str() {
            "completed" => "completed",
            "warning" => "review_required",
            "failed" => "blocked",
            other => other
        },
        "summary":truncate_text(summary, 2000),
        "evidence_refs":evidence_refs,
        "next_action":next_action,
        "revision":revision,
        "updated_at_unix":now
    });
    let sections = workspace
        .get_mut("sections")
        .and_then(Value::as_array_mut)
        .ok_or("Task _agent_workspace.sections must be an array")?;
    let existing_index = sections.iter().rposition(|item| {
        item.get("section_id").and_then(Value::as_str) == Some(section_id.as_str())
            || (item.get("owner").and_then(Value::as_str) == Some(role.as_str())
                && item.get("cycle").and_then(Value::as_u64) == Some(cycle as u64)
                && matches!(
                    item.get("status").and_then(Value::as_str),
                    Some("planned" | "pending" | "assigned" | "running")
                ))
    });
    if let Some(index) = existing_index {
        sections[index] = section;
    } else {
        sections.push(section);
    }

    if let Some(next_owner) = recipients.first().copied() {
        let handoff_id = format!("{}:handoff:{}", next_owner, cycle);
        let next_status = if status == "running" {
            "planned"
        } else {
            "pending"
        };
        let next_action = if status == "running" {
            "await_current_role_completion"
        } else {
            "await_assignment"
        };
        let next_section = json!({
            "section_id":handoff_id.clone(),
            "owner":next_owner,
            "stage":"handoff",
            "cycle":cycle,
            "status":next_status,
            "summary":if status == "running" {
                format!("Planned next after {}", role)
            } else {
                format!("Waiting for {} to complete its handoff", role)
            },
            "evidence_refs":[],
            "next_action":next_action,
            "revision":revision,
            "updated_at_unix":now
        });
        if let Some(existing) = sections.iter_mut().find(|item| {
            item.get("section_id").and_then(Value::as_str) == Some(handoff_id.as_str())
        }) {
            *existing = next_section;
        } else {
            sections.push(next_section);
        }
    }
    if sections.len() > 64 {
        let excess = sections.len() - 64;
        sections.drain(0..excess);
    }
    workspace["version"] = json!(1);
    workspace["revision"] = json!(revision);
    workspace["updated_at_unix"] = json!(now);

    let encoded = document.to_string();
    let updated =
        sqlx::query("UPDATE project_tasks SET details_json=? WHERE id=? AND project_id=?")
            .bind(encoded)
            .bind(task_id)
            .bind(project_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
    if updated.rows_affected() != 1 {
        return Err("Task disappeared while updating its shared Agent Workspace".into());
    }
    *details = Some(document);
    Ok(())
}
