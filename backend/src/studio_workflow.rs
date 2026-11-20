use axum::{extract::{Path, State}, http::StatusCode, Json};
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::Row;
use std::sync::Arc;

use crate::{agent_control, AppState};

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

#[derive(Debug, Serialize)]
struct WorkflowProfile {
    id: &'static str,
    description: &'static str,
    required: &'static [&'static str],
    optional: &'static [&'static str],
}

#[derive(Debug, Serialize)]
struct WorkflowStage {
    id: &'static str,
    label: &'static str,
    outputs: &'static [&'static str],
}

const PROFILES: &[WorkflowProfile] = &[
    WorkflowProfile {
        id: "minimal",
        description: "Brief, next task, focused implementation and smoke verification",
        required: &["project_discovery", "acceptance_criteria", "change_review", "smoke_verification"],
        optional: &["full_gdd", "adr", "cross_domain_review", "performance_profile"],
    },
    WorkflowProfile {
        id: "standard",
        description: "Architecture-aware production workflow",
        required: &["project_discovery", "acceptance_criteria", "architecture_notes", "dependency_plan", "code_review", "automated_tests", "runtime_evidence"],
        optional: &["cross_domain_review", "performance_profile", "security_review"],
    },
    WorkflowProfile {
        id: "full",
        description: "Cross-domain workflow with evidence and release gates",
        required: &["project_discovery", "acceptance_criteria", "architecture_notes", "adr", "dependency_plan", "cross_domain_review", "code_review", "automated_tests", "regression_evidence", "runtime_evidence", "release_review"],
        optional: &[],
    },
];

const STAGES: &[WorkflowStage] = &[
    WorkflowStage { id: "discover", label: "Discover", outputs: &["project_manifest", "repository_scan", "constraints", "open_questions"] },
    WorkflowStage { id: "define", label: "Define", outputs: &["game_brief", "systems_map", "acceptance_criteria"] },
    WorkflowStage { id: "architect", label: "Architect", outputs: &["architecture_notes", "architecture_decisions", "dependency_map"] },
    WorkflowStage { id: "prepare", label: "Prepare", outputs: &["tasks", "dependencies", "test_plan", "asset_specs"] },
    WorkflowStage { id: "implement", label: "Implement", outputs: &["patch_proposals", "code_review"] },
    WorkflowStage { id: "verify", label: "Verify", outputs: &["test_results", "runtime_evidence", "regression_report"] },
    WorkflowStage { id: "release", label: "Release", outputs: &["release_checklist", "changelog", "rollback_plan"] },
];

const ROLE_GROUPS: &[(&str, &[&str])] = &[
    ("leadership", &["creative-director", "technical-director", "producer"]),
    ("department_leads", &["game-designer", "lead-programmer", "art-director", "audio-director", "narrative-director", "qa-lead", "release-manager", "localization-lead"]),
    ("engineering_specialists", &["gameplay-programmer", "engine-programmer", "ai-programmer", "network-programmer", "tools-programmer", "ui-programmer", "systems-designer", "performance-analyst", "devops-engineer", "security-engineer", "accessibility-specialist", "technical-artist", "sound-designer", "level-designer", "world-builder", "prototyper"]),
    ("engine_families", &["unreal-specialist", "ue-blueprint-specialist", "ue-gas-specialist", "ue-replication-specialist", "ue-umg-specialist", "unity-specialist", "unity-dots-specialist", "unity-shader-specialist", "unity-addressables-specialist", "unity-ui-specialist", "godot-specialist", "godot-gdscript-specialist", "godot-csharp-specialist", "godot-gdextension-specialist", "godot-shader-specialist"]),
    ("production_specialists", &["ux-designer", "accessibility-specialist", "economy-designer", "live-ops-designer", "analytics-engineer", "community-manager", "writer", "localization-lead", "qa-tester"]),
];

pub async fn catalog() -> Json<Value> {
    Json(json!({
        "schema_version": 1,
        "source_adaptation": "Donchitos/Claude-Code-Game-Studios",
        "roadmap": "CRAI Phase 0-18 remains unchanged",
        "profiles": PROFILES,
        "stages": STAGES,
        "role_groups": ROLE_GROUPS,
        "gate_verdicts": ["approved", "concerns", "rejected", "not_assessed"],
        "principles": [
            "A plan is not execution.",
            "Workspace changes use existing CRAI permission and Patch Batch approval flows.",
            "NOT_ASSESSED is never treated as approval.",
            "Generated claims require evidence before they are marked verified."
        ]
    }))
}

pub async fn next_step(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;

    let project = sqlx::query("SELECT name, root_path FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_optional(&state.agent_db)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?;

    let name: String = project.get("name");
    let root_path: Option<String> = project.get("root_path");

    let scan = sqlx::query(
        "SELECT id, status, scanned_at_unix FROM workspace_scan_runs
         WHERE project_id = ? ORDER BY scanned_at_unix DESC, rowid DESC LIMIT 1"
    )
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let task_rows = sqlx::query(
        "SELECT id, title, status, details_json FROM project_tasks
         WHERE project_id = ? ORDER BY updated_at DESC, id"
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let mut task_states = std::collections::BTreeMap::<String, String>::new();
    let mut tasks = Vec::new();
    for row in task_rows {
        let id: String = row.get("id");
        let title: String = row.get("title");
        let status: String = row.get("status");
        let raw: Option<String> = row.get("details_json");
        let details = raw.and_then(|value| serde_json::from_str::<Value>(&value).ok()).unwrap_or_else(|| json!({}));
        task_states.insert(id.clone(), status.clone());
        tasks.push((id, title, status, details));
    }

    let mut ready_tasks = Vec::new();
    let mut blocked_tasks = Vec::new();
    let mut completed_count = 0usize;
    for (id, title, status, details) in tasks {
        if status == "completed" || status == "verified" {
            completed_count += 1;
            continue;
        }
        if status != "planned" && status != "in_progress" { continue; }
        let dependencies: Vec<String> = details.get("depends_on").and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let blocked_by: Vec<String> = dependencies.iter().filter(|dependency| {
            task_states.get(*dependency).is_none_or(|value| value != "completed" && value != "verified")
        }).cloned().collect();
        let item = json!({"id":id,"title":title,"status":status,"priority":details.get("priority").and_then(Value::as_i64).unwrap_or(3),"depends_on":dependencies});
        if blocked_by.is_empty() {
            ready_tasks.push(item);
        } else {
            blocked_tasks.push(json!({"task":item,"blocked_by":blocked_by}));
        }
    }
    ready_tasks.sort_by(|a,b| a["priority"].as_i64().unwrap_or(3).cmp(&b["priority"].as_i64().unwrap_or(3)).then_with(|| a["id"].as_str().cmp(&b["id"].as_str())));

    let scan_present = scan.is_some();
    let next = if root_path.is_none() {
        json!({"stage":"discover","action":"connect_project_directory","reason":"Project directory is not connected"})
    } else if !scan_present {
        json!({"stage":"discover","action":"scan_project","reason":"No workspace scan is recorded"})
    } else if ready_tasks.is_empty() && !blocked_tasks.is_empty() {
        json!({"stage":"prepare","action":"resolve_task_dependencies","reason":"All unfinished tasks are blocked by dependencies"})
    } else if !ready_tasks.is_empty() {
        json!({"stage":"implement","action":"work_on_ready_task","reason":"Dependency-ready project tasks are available"})
    } else {
        json!({"stage":"verify","action":"review_completion_evidence","reason":"No unfinished dependency-ready tasks remain; inspect test and runtime evidence before release"})
    };

    let scan_summary = scan.map(|row| json!({
        "scan_id":row.get::<String,_>("id"),
        "status":row.get::<String,_>("status"),
        "scanned_at_unix":row.get::<i64,_>("scanned_at_unix")
    }));

    Ok(Json(json!({
        "project_id":project_id,
        "project_name":name,
        "profile":"standard",
        "roadmap_phase_policy":"Existing CRAI Phase 0-18 numbering is unchanged.",
        "next":next,
        "summary":{"task_count":ready_tasks.len()+blocked_tasks.len()+completed_count,"ready_count":ready_tasks.len(),"blocked_count":blocked_tasks.len(),"completed_count":completed_count},
        "ready_tasks":ready_tasks,
        "blocked_tasks":blocked_tasks,
        "latest_scan":scan_summary,
        "workflow_stages":STAGES,
        "limitations":[
            "This is a bounded heuristic based on project connection, latest scan and task dependencies; it does not evaluate game design quality.",
            "Task completion does not prove runtime correctness; verification evidence must still be reviewed.",
            "The endpoint recommends a next action only. It does not execute commands or modify files."
        ]
    })))
}

fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn catalog_preserves_roadmap_and_conservative_gate_states() {
        let Json(value) = catalog().await;
        assert_eq!(value["roadmap"], "CRAI Phase 0-18 remains unchanged");
        assert_eq!(value["gate_verdicts"].as_array().unwrap().len(), 4);
        assert!(value["gate_verdicts"].as_array().unwrap().iter().any(|v| v == "not_assessed"));
    }

    #[test]
    fn workflow_profiles_have_non_empty_required_checks() {
        assert!(PROFILES.iter().all(|profile| !profile.required.is_empty()));
        assert_eq!(PROFILES.iter().map(|profile| profile.id).collect::<Vec<_>>(), vec!["minimal", "standard", "full"]);
    }

    #[test]
    fn workflow_stage_order_is_stable() {
        assert_eq!(STAGES.first().unwrap().id, "discover");
        assert_eq!(STAGES.last().unwrap().id, "release");
        assert_eq!(STAGES.len(), 7);
    }
}
