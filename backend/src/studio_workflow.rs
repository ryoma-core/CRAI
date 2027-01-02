use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgPool, Row, SqlitePool};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

use crate::{
    agent_control,
    workspace::{allowed_task_transitions, TASK_STATUSES},
    AppState,
};

async fn acquire_scheduler_connection(
    pool: SqlitePool,
) -> Result<sqlx::pool::PoolConnection<sqlx::Sqlite>, sqlx::Error> {
    pool.acquire().await
}

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn assert_send_future<F: std::future::Future + Send>(_: &F) {}

async fn cancel_on_lease_loss<F>(
    operation: F,
    lease_lost: tokio::sync::oneshot::Receiver<()>,
) -> Option<F::Output>
where
    F: std::future::Future + Send,
{
    tokio::select! {
        biased;
        _ = lease_lost => None,
        result = operation => Some(result),
    }
}

/// The Project Engineering DAG admits one live Agent Task across all projects.
const GLOBAL_MAX_PARALLEL_AGENT_TASKS: usize = 1;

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
        required: &[
            "project_discovery",
            "acceptance_criteria",
            "change_review",
            "smoke_verification",
        ],
        optional: &[
            "full_gdd",
            "adr",
            "cross_domain_review",
            "performance_profile",
        ],
    },
    WorkflowProfile {
        id: "standard",
        description: "Architecture-aware production workflow",
        required: &[
            "project_discovery",
            "acceptance_criteria",
            "architecture_notes",
            "dependency_plan",
            "code_review",
            "automated_tests",
            "runtime_evidence",
        ],
        optional: &[
            "cross_domain_review",
            "performance_profile",
            "security_review",
        ],
    },
    WorkflowProfile {
        id: "full",
        description: "Cross-domain workflow with evidence and release gates",
        required: &[
            "project_discovery",
            "acceptance_criteria",
            "architecture_notes",
            "adr",
            "dependency_plan",
            "cross_domain_review",
            "code_review",
            "automated_tests",
            "regression_evidence",
            "runtime_evidence",
            "release_review",
        ],
        optional: &[],
    },
];

const STAGES: &[WorkflowStage] = &[
    WorkflowStage {
        id: "discover",
        label: "Discover",
        outputs: &[
            "project_manifest",
            "repository_scan",
            "constraints",
            "open_questions",
        ],
    },
    WorkflowStage {
        id: "define",
        label: "Define",
        outputs: &["game_brief", "systems_map", "acceptance_criteria"],
    },
    WorkflowStage {
        id: "architect",
        label: "Architect",
        outputs: &[
            "architecture_notes",
            "architecture_decisions",
            "dependency_map",
        ],
    },
    WorkflowStage {
        id: "prepare",
        label: "Prepare",
        outputs: &["tasks", "dependencies", "test_plan", "asset_specs"],
    },
    WorkflowStage {
        id: "implement",
        label: "Implement",
        outputs: &["patch_proposals", "code_review"],
    },
    WorkflowStage {
        id: "verify",
        label: "Verify",
        outputs: &["test_results", "runtime_evidence", "regression_report"],
    },
    WorkflowStage {
        id: "release",
        label: "Release",
        outputs: &["release_checklist", "changelog", "rollback_plan"],
    },
];

const ROLE_GROUPS: &[(&str, &[&str])] = &[
    (
        "leadership",
        &["creative-director", "technical-director", "producer"],
    ),
    (
        "department_leads",
        &[
            "game-designer",
            "lead-programmer",
            "art-director",
            "audio-director",
            "narrative-director",
            "qa-lead",
            "release-manager",
            "localization-lead",
        ],
    ),
    (
        "engineering_specialists",
        &[
            "gameplay-programmer",
            "engine-programmer",
            "ai-programmer",
            "network-programmer",
            "tools-programmer",
            "ui-programmer",
            "systems-designer",
            "performance-analyst",
            "devops-engineer",
            "security-engineer",
            "accessibility-specialist",
            "technical-artist",
            "sound-designer",
            "level-designer",
            "world-builder",
            "prototyper",
        ],
    ),
    (
        "engine_families",
        &[
            "unreal-specialist",
            "ue-blueprint-specialist",
            "ue-gas-specialist",
            "ue-replication-specialist",
            "ue-umg-specialist",
            "unity-specialist",
            "unity-dots-specialist",
            "unity-shader-specialist",
            "unity-addressables-specialist",
            "unity-ui-specialist",
            "godot-specialist",
            "godot-gdscript-specialist",
            "godot-csharp-specialist",
            "godot-gdextension-specialist",
            "godot-shader-specialist",
        ],
    ),
    (
        "production_specialists",
        &[
            "ux-designer",
            "economy-designer",
            "live-ops-designer",
            "analytics-engineer",
            "community-manager",
            "writer",
            "qa-tester",
        ],
    ),
];

pub async fn catalog() -> Json<Value> {
    Json(json!({
        "schema_version": 1,
        "source_adaptation": "Donchitos/Claude-Code-Game-Studios",
        "roadmap": "CRAI Phase 0-18 remains unchanged",
        "profiles": PROFILES,
        "stages": STAGES,
        "role_groups": ROLE_GROUPS,
        "task_lifecycle": task_lifecycle_catalog(),
        "gate_verdicts": ["approved", "concerns", "rejected", "not_assessed"],
        "principles": [
            "A plan is not execution.",
            "Workspace changes use existing CRAI permission and Patch Batch approval flows.",
            "NOT_ASSESSED is never treated as approval.",
            "Generated claims require evidence before they are marked verified."
        ]
    }))
}

fn task_lifecycle_catalog() -> Value {
    json!({
        "statuses": TASK_STATUSES,
        "transitions": {
            "planned": allowed_task_transitions("planned"),
            "in_progress": allowed_task_transitions("in_progress"),
            "blocked": allowed_task_transitions("blocked"),
            "failed": allowed_task_transitions("failed"),
            "implemented": allowed_task_transitions("implemented"),
            "awaiting_user_verification": allowed_task_transitions("awaiting_user_verification"),
            "verified": allowed_task_transitions("verified"),
            "completed": allowed_task_transitions("completed"),
            "cancelled": allowed_task_transitions("cancelled")
        }
    })
}

fn bounded_detail_value(details: &Value, key: &str, max_bytes: usize) -> Value {
    let Some(value) = details.get(key) else {
        return Value::Null;
    };
    let encoded = serde_json::to_vec(value).unwrap_or_default();
    if encoded.len() <= max_bytes {
        value.clone()
    } else {
        json!({
            "omitted": true,
            "reason": "field_exceeds_work_package_limit",
            "serialized_bytes": encoded.len()
        })
    }
}

fn build_work_package(project_id: &str, project_name: &str, task: Option<&Value>) -> Value {
    let Some(task) = task else {
        return Value::Null;
    };
    let details = task.get("details").cloned().unwrap_or(Value::Null);
    let intent_key = if details.get("goal").is_some_and(|value| !value.is_null()) {
        "goal"
    } else {
        "description"
    };
    let intent = if details
        .get(intent_key)
        .is_some_and(|value| !value.is_null())
    {
        bounded_detail_value(&details, intent_key, 4096)
    } else {
        task.get("title").cloned().unwrap_or(Value::Null)
    };
    json!({
        "schema_version": 1,
        "project": {"id": project_id, "name": project_name},
        "task": {
            "id": task.get("id"),
            "title": task.get("title"),
            "status": task.get("status"),
            "priority": task.get("priority"),
            "depends_on": task.get("depends_on"),
            "unblocks_count": task.get("unblocks_count")
        },
        "intent": intent,
        "acceptance_criteria": bounded_detail_value(&details, "acceptance_criteria", 4096),
        "constraints": bounded_detail_value(&details, "constraints", 4096),
        "plan_steps": bounded_detail_value(&details, "plan_steps", 4096),
        "related_files": bounded_detail_value(
            &details,
            if details.get("related_files").is_some_and(|value| !value.is_null()) {
                "related_files"
            } else {
                "file_paths"
            },
            4096
        ),
        "test_plan": bounded_detail_value(&details, "test_plan", 4096),
        "execution_policy": {
            "workspace_writes": "patch_batch_only",
            "approval_required": true,
            "process_execution": "disabled",
            "verification": "user_evidence_required"
        }
    })
}

#[derive(Debug)]
struct TaskRecord {
    id: String,
    title: String,
    status: String,
    details: Value,
    details_parse_error: bool,
}

fn task_dependencies(details: &Value) -> Vec<String> {
    details
        .get("depends_on")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn task_priority(details: &Value) -> i64 {
    details
        .get("priority")
        .and_then(Value::as_i64)
        .filter(|priority| (1..=5).contains(priority))
        .unwrap_or(3)
}

fn is_dependency_satisfied(status: Option<&str>) -> bool {
    matches!(status, Some("verified" | "completed"))
}

fn task_priority_from_json(task: &Value) -> i64 {
    task["priority"].as_i64().unwrap_or(3)
}

/// Count direct pending dependents once for every task. This avoids reparsing
/// every candidate's dependency JSON from inside sort comparators.
fn task_unlock_impacts(tasks: &[TaskRecord]) -> BTreeMap<String, usize> {
    let mut impacts = BTreeMap::<String, usize>::new();
    for candidate in tasks
        .iter()
        .filter(|candidate| matches!(candidate.status.as_str(), "planned" | "in_progress"))
    {
        let mut counted_dependencies = BTreeSet::new();
        for dependency in task_dependencies(&candidate.details) {
            if dependency != candidate.id && counted_dependencies.insert(dependency.clone()) {
                *impacts.entry(dependency).or_default() += 1;
            }
        }
    }
    impacts
}

// Build a deterministic dependency graph and identify currently claimable tasks.
// The lease-backed scheduler below performs dispatch through the normal Agent Run
// and Patch Batch / Toolchain / Asset approval lifecycle.
fn scheduler_retry_backoff_seconds(attempt: i64) -> i64 {
    // Match the SQLite dispatch paths: 30s * 2^(attempt-1), capped at 900s.
    // Clamp before shifting so negative and adversarially large values are safe.
    let exponent = attempt.saturating_sub(1).clamp(0, 5) as u32;
    (30i64 << exponent).min(900)
}

/// Identify the actual members of dependency cycles among Kahn's residual nodes.
/// Downstream tasks blocked by a cycle are intentionally not classified as cycle members.
fn scheduler_cycle_members(
    tasks: &[TaskRecord],
    residual_ids: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut adjacency = BTreeMap::<String, Vec<String>>::new();
    for task in tasks.iter().filter(|task| residual_ids.contains(&task.id)) {
        let mut dependencies = task_dependencies(&task.details)
            .into_iter()
            .filter(|dependency| residual_ids.contains(dependency))
            .collect::<Vec<_>>();
        dependencies.sort();
        dependencies.dedup();
        adjacency.insert(task.id.clone(), dependencies);
    }

    // Use an explicit DFS frame stack. A project can contain a very deep
    // dependency chain, and recursive traversal would turn graph depth into
    // process call-stack usage (potentially aborting the backend).
    let mut colors = BTreeMap::<String, u8>::new();
    let mut path = Vec::<String>::new();
    let mut cycles = BTreeSet::new();

    for start in adjacency.keys() {
        if colors.get(start).copied().unwrap_or(0) != 0 {
            continue;
        }

        colors.insert(start.clone(), 1);
        path.push(start.clone());
        let neighbors = adjacency.get(start).cloned().unwrap_or_default();
        let mut frames = vec![(start.clone(), neighbors, 0usize)];

        while let Some((node, neighbors, next_index)) = frames.last_mut() {
            if *next_index >= neighbors.len() {
                let finished = node.clone();
                frames.pop();
                if path.last() == Some(&finished) {
                    path.pop();
                }
                colors.insert(finished, 2);
                continue;
            }

            let neighbor = neighbors[*next_index].clone();
            *next_index += 1;
            match colors.get(&neighbor).copied().unwrap_or(0) {
                0 => {
                    colors.insert(neighbor.clone(), 1);
                    path.push(neighbor.clone());
                    let next_neighbors = adjacency.get(&neighbor).cloned().unwrap_or_default();
                    frames.push((neighbor, next_neighbors, 0));
                }
                1 => {
                    if let Some(cycle_start) = path.iter().position(|item| item == &neighbor) {
                        cycles.extend(path[cycle_start..].iter().cloned());
                    }
                }
                _ => {}
            }
        }
    }
    cycles
}

fn scheduler_available_capacity(requested: usize, active: i64) -> usize {
    let active = usize::try_from(active.max(0)).unwrap_or(usize::MAX);
    requested.min(GLOBAL_MAX_PARALLEL_AGENT_TASKS.saturating_sub(active))
}

fn build_agent_task_dag(tasks: &[TaskRecord]) -> Value {
    let unlock_impacts = task_unlock_impacts(tasks);
    let by_id: BTreeMap<&str, &TaskRecord> =
        tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    let mut dependents = BTreeMap::<String, Vec<String>>::new();
    let mut edges = Vec::new();
    let mut invalid_nodes: std::collections::BTreeSet<String> = tasks
        .iter()
        .filter(|task| {
            let dependencies = task_dependencies(&task.details);
            let mut seen = std::collections::BTreeSet::new();
            task.details_parse_error
                || crate::agent_execution::AgentRole::scheduler_role(&task.details).is_none()
                || dependencies
                    .iter()
                    .any(|dependency| !seen.insert(dependency.clone()))
                || dependencies
                    .iter()
                    .any(|dependency| !by_id.contains_key(dependency.as_str()))
        })
        .map(|task| task.id.clone())
        .collect();

    // A task depending on malformed metadata cannot be scheduled either.
    loop {
        let newly_invalid: Vec<String> = tasks
            .iter()
            .filter(|task| !invalid_nodes.contains(&task.id))
            .filter(|task| {
                task_dependencies(&task.details)
                    .iter()
                    .any(|dependency| invalid_nodes.contains(dependency))
            })
            .map(|task| task.id.clone())
            .collect();
        if newly_invalid.is_empty() {
            break;
        }
        invalid_nodes.extend(newly_invalid);
    }

    let mut lifecycle_blocked_nodes: std::collections::BTreeSet<String> = tasks
        .iter()
        .filter(|task| !invalid_nodes.contains(&task.id))
        .filter(|task| {
            task_dependencies(&task.details).iter().any(|dependency| {
                by_id.get(dependency.as_str()).is_some_and(|record| {
                    !is_dependency_satisfied(Some(record.status.as_str()))
                        && !matches!(record.status.as_str(), "planned" | "in_progress")
                })
            })
        })
        .map(|task| task.id.clone())
        .collect();
    loop {
        let newly_blocked: Vec<String> = tasks
            .iter()
            .filter(|task| !invalid_nodes.contains(&task.id))
            .filter(|task| !lifecycle_blocked_nodes.contains(&task.id))
            .filter(|task| {
                task_dependencies(&task.details)
                    .iter()
                    .any(|dependency| lifecycle_blocked_nodes.contains(dependency))
            })
            .map(|task| task.id.clone())
            .collect();
        if newly_blocked.is_empty() {
            break;
        }
        lifecycle_blocked_nodes.extend(newly_blocked);
    }

    // A running dependency is not a completed prerequisite. Keep planned
    // descendants out of future topological waves until that active task reaches
    // a dependency-satisfying state; propagate the wait through planned chains.
    let mut active_dependency_blocked_nodes: BTreeSet<String> = tasks
        .iter()
        .filter(|task| task.status == "planned")
        .filter(|task| !invalid_nodes.contains(&task.id))
        .filter(|task| !lifecycle_blocked_nodes.contains(&task.id))
        .filter(|task| {
            task_dependencies(&task.details).iter().any(|dependency| {
                by_id
                    .get(dependency.as_str())
                    .is_some_and(|record| record.status == "in_progress")
            })
        })
        .map(|task| task.id.clone())
        .collect();
    loop {
        let newly_waiting: Vec<String> = tasks
            .iter()
            .filter(|task| task.status == "planned")
            .filter(|task| !invalid_nodes.contains(&task.id))
            .filter(|task| !lifecycle_blocked_nodes.contains(&task.id))
            .filter(|task| !active_dependency_blocked_nodes.contains(&task.id))
            .filter(|task| {
                task_dependencies(&task.details)
                    .iter()
                    .any(|dependency| active_dependency_blocked_nodes.contains(dependency))
            })
            .map(|task| task.id.clone())
            .collect();
        if newly_waiting.is_empty() {
            break;
        }
        active_dependency_blocked_nodes.extend(newly_waiting);
    }

    let mut indegree = BTreeMap::<String, usize>::new();
    for task in tasks {
        if !invalid_nodes.contains(&task.id)
            && !lifecycle_blocked_nodes.contains(&task.id)
            && !active_dependency_blocked_nodes.contains(&task.id)
        {
            indegree.insert(task.id.clone(), 0);
        }
    }
    for task in tasks {
        if invalid_nodes.contains(&task.id)
            || lifecycle_blocked_nodes.contains(&task.id)
            || active_dependency_blocked_nodes.contains(&task.id)
        {
            continue;
        }
        for dependency in task_dependencies(&task.details) {
            edges.push(json!({"from":dependency,"to":task.id}));
            *indegree.entry(task.id.clone()).or_default() += 1;
            dependents
                .entry(dependency)
                .or_default()
                .push(task.id.clone());
        }
    }

    let mut remaining = indegree.clone();
    let mut frontier: Vec<String> = remaining
        .iter()
        .filter_map(|(id, degree)| (*degree == 0).then_some(id.clone()))
        .collect();
    let mut waves = Vec::new();
    let mut ordered = Vec::new();
    while !frontier.is_empty() {
        frontier.sort();
        let current = std::mem::take(&mut frontier);
        let wave = current.iter().filter_map(|id| {
            let task = by_id.get(id.as_str())?;
            if task.status == "planned"
                && !task.details_parse_error
                && !lifecycle_blocked_nodes.contains(id)
            {
                Some(json!({
                    "task_id":id,
                    "title":task.title,
                    "status":task.status,
                    "priority":task_priority(&task.details),
                    "agent_role":crate::agent_execution::AgentRole::scheduler_role(&task.details).unwrap_or("Developer"),
                    "dispatch_policy":"approval_gated_patch_batch"
                }))
            } else {
                None
            }
        }).collect::<Vec<_>>();
        let mut wave = wave;
        wave.sort_by(|left, right| {
            let left_task = left["task_id"].as_str().and_then(|id| by_id.get(id));
            let right_task = right["task_id"].as_str().and_then(|id| by_id.get(id));
            right_task
                .map(|task| task_priority(&task.details))
                .unwrap_or(3)
                .cmp(
                    &left_task
                        .map(|task| task_priority(&task.details))
                        .unwrap_or(3),
                )
                .then_with(|| {
                    let left_id = left["task_id"].as_str().unwrap_or_default();
                    let right_id = right["task_id"].as_str().unwrap_or_default();
                    unlock_impacts
                        .get(right_id)
                        .copied()
                        .unwrap_or(0)
                        .cmp(&unlock_impacts.get(left_id).copied().unwrap_or(0))
                })
                .then_with(|| left["task_id"].as_str().cmp(&right["task_id"].as_str()))
        });
        if !wave.is_empty() {
            waves.push(Value::Array(wave));
        }
        for id in current {
            ordered.push(id.clone());
            if let Some(children) = dependents.get(&id) {
                for child in children {
                    if let Some(degree) = remaining.get_mut(child) {
                        *degree = degree.saturating_sub(1);
                        if *degree == 0 {
                            frontier.push(child.clone());
                        }
                    }
                }
            }
        }
    }

    let cycle_or_downstream: Vec<String> = remaining
        .into_iter()
        .filter_map(|(id, degree)| (degree > 0).then_some(id))
        .collect();
    let cycle_candidates: BTreeSet<String> = cycle_or_downstream.iter().cloned().collect();
    let cycle_members = scheduler_cycle_members(tasks, &cycle_candidates);
    let mut cycle_dependent_nodes = BTreeSet::new();
    loop {
        let newly_blocked: Vec<String> = tasks
            .iter()
            .filter(|task| cycle_candidates.contains(&task.id))
            .filter(|task| !cycle_members.contains(&task.id))
            .filter(|task| !cycle_dependent_nodes.contains(&task.id))
            .filter(|task| {
                task_dependencies(&task.details).iter().any(|dependency| {
                    cycle_members.contains(dependency) || cycle_dependent_nodes.contains(dependency)
                })
            })
            .map(|task| task.id.clone())
            .collect();
        if newly_blocked.is_empty() {
            break;
        }
        cycle_dependent_nodes.extend(newly_blocked);
    }

    let mut immediate_ready: Vec<Value> = tasks.iter()
        .filter(|task| task.status == "planned")
        .filter(|task| !invalid_nodes.contains(&task.id))
        .filter(|task| !lifecycle_blocked_nodes.contains(&task.id))
        .filter(|task| !task.details_parse_error)
        .filter(|task| {
            let dependencies = task_dependencies(&task.details);
            let unique: std::collections::BTreeSet<&str> =
                dependencies.iter().map(String::as_str).collect();
            unique.len() == dependencies.len()
                && dependencies.iter().all(|dependency| {
                    by_id.get(dependency.as_str())
                        .is_some_and(|record| is_dependency_satisfied(Some(record.status.as_str())))
                })
        })
        .map(|task| json!({
            "task_id":task.id,
            "priority":task_priority(&task.details),
            "unlock_impact":unlock_impacts.get(&task.id).copied().unwrap_or(0),
            "agent_role":crate::agent_execution::AgentRole::scheduler_role(&task.details).unwrap_or("Developer")
        }))
        .collect();

    // Prefer high-priority work, then work that unlocks more downstream tasks.
    immediate_ready.sort_by(|left, right| {
        right["priority"]
            .as_i64()
            .unwrap_or(3)
            .cmp(&left["priority"].as_i64().unwrap_or(3))
            .then_with(|| {
                right["unlock_impact"]
                    .as_u64()
                    .unwrap_or(0)
                    .cmp(&left["unlock_impact"].as_u64().unwrap_or(0))
            })
            .then_with(|| left["task_id"].as_str().cmp(&right["task_id"].as_str()))
    });

    json!({
        "schema_version":1,
        "mode":"lease_based_single_flight_execution",
        "nodes":tasks.iter().map(|task| json!({
            "task_id":task.id,
            "status":task.status,
            "agent_role":crate::agent_execution::AgentRole::scheduler_role(&task.details)
        })).collect::<Vec<_>>(),
        "edges":edges,
        "topological_waves":waves,
        "immediately_runnable_parallel_group":immediate_ready,
        "invalid_task_ids":invalid_nodes.into_iter().collect::<Vec<_>>(),
        "lifecycle_blocked_task_ids":lifecycle_blocked_nodes.into_iter().collect::<Vec<_>>(),
        "active_dependency_blocked_task_ids":active_dependency_blocked_nodes.into_iter().collect::<Vec<_>>(),
        "cycle_or_cycle_dependent_task_ids":cycle_or_downstream,
        "deadlock_task_ids":cycle_members.iter().cloned().collect::<Vec<_>>(),
        "deadlock_dependent_task_ids":cycle_dependent_nodes.iter().cloned().collect::<Vec<_>>(),
        "topological_order":ordered,
        "execution_policy":{
            "parallelism":"planning_only",
            "patch_application":"existing_user_approval_required",
            "task_completion":"verified_or_completed_only_unlocks_dependents"
        }
    })
}

fn analyze_tasks(tasks: &[TaskRecord]) -> Value {
    let states: BTreeMap<&str, &str> = tasks
        .iter()
        .map(|task| (task.id.as_str(), task.status.as_str()))
        .collect();

    let mut ready = Vec::new();
    let mut dependency_blocked = Vec::new();
    let mut blocked_status = Vec::new();
    let mut failed = Vec::new();
    let mut verification = Vec::new();
    let mut attention = Vec::new();
    let mut unknown_status = Vec::new();
    let mut dependency_errors = Vec::new();
    let mut counts = BTreeMap::<&str, usize>::new();
    let mut dependent_counts = BTreeMap::<String, usize>::new();

    // Count downstream tasks so the scheduler can prefer work that unlocks
    // more of the project, without allowing that heuristic to outrank active work.
    for task in tasks {
        if task.details_parse_error || !matches!(task.status.as_str(), "planned" | "in_progress") {
            continue;
        }
        let unique_dependencies: std::collections::BTreeSet<String> =
            task_dependencies(&task.details).into_iter().collect();
        for dependency in unique_dependencies {
            if !is_dependency_satisfied(states.get(dependency.as_str()).copied()) {
                *dependent_counts.entry(dependency).or_default() += 1;
            }
        }
    }

    for task in tasks {
        *counts.entry(task.status.as_str()).or_default() += 1;
        let dependencies = task_dependencies(&task.details);
        let mut seen_dependencies = std::collections::BTreeSet::new();
        let duplicate_dependencies: Vec<String> = dependencies
            .iter()
            .filter(|dependency| !seen_dependencies.insert(dependency.as_str()))
            .cloned()
            .collect();
        let missing_dependencies: Vec<String> = dependencies
            .iter()
            .filter(|dependency| !states.contains_key(dependency.as_str()))
            .cloned()
            .collect();
        let blocked_by: Vec<String> = dependencies
            .iter()
            .filter(|dependency| !is_dependency_satisfied(states.get(dependency.as_str()).copied()))
            .cloned()
            .collect();

        if task.details_parse_error
            || !missing_dependencies.is_empty()
            || !duplicate_dependencies.is_empty()
        {
            dependency_errors.push(json!({
                "task_id": task.id,
                "invalid_task_details": task.details_parse_error,
                "missing_dependencies": missing_dependencies,
                "duplicate_dependencies": duplicate_dependencies
            }));
        }

        let item = json!({
            "id": task.id,
            "title": task.title,
            "status": task.status,
            "priority": task_priority(&task.details),
            "depends_on": dependencies,
            "details": task.details,
            "details_parse_error": task.details_parse_error,
            "unblocks_count": dependent_counts.get(task.id.as_str()).copied().unwrap_or(0),
            "missing_dependencies": missing_dependencies,
            "duplicate_dependencies": duplicate_dependencies
        });

        match task.status.as_str() {
            "planned" | "in_progress" => {
                if task.details_parse_error {
                    let mut attention_item = item;
                    attention_item["attention_reason"] = json!("invalid_task_details");
                    attention.push(attention_item);
                } else if blocked_by.is_empty() {
                    ready.push(item);
                } else {
                    dependency_blocked.push(json!({
                        "task": item,
                        "blocked_by": blocked_by
                    }));
                    let mut attention_item = item.clone();
                    attention_item["attention_reason"] = json!("dependency_blocked");
                    attention_item["blocked_by"] = json!(blocked_by);
                    attention.push(attention_item);
                }
            }
            "blocked" => {
                blocked_status.push(item.clone());
                let mut attention_item = item;
                attention_item["attention_reason"] = json!("blocked_status");
                attention.push(attention_item);
            }
            "failed" => {
                failed.push(item.clone());
                let mut attention_item = item;
                attention_item["attention_reason"] = json!("failed");
                attention.push(attention_item);
            }
            "implemented" | "awaiting_user_verification" => {
                verification.push(item.clone());
                let mut attention_item = item;
                attention_item["attention_reason"] = json!("verification_required");
                attention.push(attention_item);
            }
            "verified" | "completed" | "cancelled" => {}
            _ => {
                unknown_status.push(item.clone());
                let mut attention_item = item;
                attention_item["attention_reason"] = json!("unknown_status");
                attention.push(attention_item);
            }
        }
    }

    ready.sort_by(|a, b| {
        let a_in_progress = a["status"] == "in_progress";
        let b_in_progress = b["status"] == "in_progress";
        b_in_progress
            .cmp(&a_in_progress)
            .then_with(|| {
                b["unblocks_count"]
                    .as_u64()
                    .cmp(&a["unblocks_count"].as_u64())
            })
            .then_with(|| task_priority_from_json(a).cmp(&task_priority_from_json(b)))
            .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
    });

    let planned_count = counts.get("planned").copied().unwrap_or(0);
    let in_progress_count = counts.get("in_progress").copied().unwrap_or(0);
    let blocked_status_count = blocked_status.len();
    let dependency_blocked_count = dependency_blocked.len();
    let blocked_count = blocked_status_count + dependency_blocked_count;
    let failed_count = failed.len();
    let verification_count = verification.len();
    let unknown_status_count = unknown_status.len();
    let known_status_count: usize = TASK_STATUSES
        .iter()
        .map(|status| counts.get(status).copied().unwrap_or(0))
        .sum();

    json!({
        "summary": {
            "task_count": tasks.len(),
            "planned_count": planned_count,
            "in_progress_count": in_progress_count,
            "ready_count": ready.len(),
            "blocked_count": blocked_count,
            "blocked_status_count": blocked_status_count,
            "dependency_blocked_count": dependency_blocked_count,
            "attention_count": attention.len(),
            "verification_count": verification_count,
            "completed_count": counts.get("completed").copied().unwrap_or(0),
            "verified_count": counts.get("verified").copied().unwrap_or(0),
            "implemented_count": counts.get("implemented").copied().unwrap_or(0),
            "awaiting_user_verification_count": counts.get("awaiting_user_verification").copied().unwrap_or(0),
            "failed_count": failed_count,
            "cancelled_count": counts.get("cancelled").copied().unwrap_or(0),
            "unknown_status_count": unknown_status_count,
            "known_status_count": known_status_count,
            "dependency_error_count": dependency_errors.len(),
            "status_counts": counts
        },
        "ready_tasks": ready.clone(),
        "blocked_tasks": dependency_blocked,
        "blocked_status_tasks": blocked_status,
        "failed_tasks": failed,
        "verification_tasks": verification,
        "unknown_status_tasks": unknown_status,
        "dependency_errors": dependency_errors,
        "execution_queue": ready,
        "attention_tasks": attention,
        "agent_task_dag": build_agent_task_dag(tasks)
    })
}

fn recommend_next(root_path: Option<&str>, scan: Option<&Value>, task_analysis: &Value) -> Value {
    if root_path.is_none_or(|path| path.trim().is_empty()) {
        return json!({"stage":"discover","action":"connect_project_directory","reason":"Project directory is not connected"});
    }
    let Some(scan) = scan else {
        return json!({"stage":"discover","action":"scan_project","reason":"No workspace scan is recorded"});
    };
    let scan_errors = scan["scan_errors"].as_i64().unwrap_or(0);
    let truncated = scan["truncated"].as_i64().unwrap_or(0) != 0;
    if truncated || scan_errors > 0 {
        return json!({
            "stage":"discover",
            "action":"review_incomplete_scan",
            "reason":"The latest workspace scan reports truncation or scan errors; inspect coverage before relying on project evidence"
        });
    }

    let summary = &task_analysis["summary"];
    if summary["unknown_status_count"].as_u64().unwrap_or(0) > 0 {
        return json!({"stage":"prepare","action":"review_unknown_task_statuses","reason":"One or more tasks use an unrecognized lifecycle status; reconcile them before making further progress recommendations"});
    }
    if summary["verification_count"].as_u64().unwrap_or(0) > 0 {
        return json!({"stage":"verify","action":"verify_implemented_tasks","reason":"Implemented tasks require user verification evidence before they can be considered verified"});
    }
    if summary["failed_count"].as_u64().unwrap_or(0) > 0 {
        return json!({"stage":"implement","action":"investigate_failed_tasks","reason":"One or more tasks are marked failed and need investigation before new work"});
    }
    if summary["blocked_status_count"].as_u64().unwrap_or(0) > 0 {
        return json!({"stage":"prepare","action":"resolve_explicitly_blocked_tasks","reason":"One or more tasks are explicitly blocked; resolve their recorded blockers or resume them using valid task transitions"});
    }
    if summary["dependency_error_count"].as_u64().unwrap_or(0) > 0 {
        return json!({"stage":"prepare","action":"repair_task_dependencies","reason":"One or more tasks reference missing or duplicate dependencies; repair the task graph before scheduling work"});
    }
    if summary["dependency_blocked_count"].as_u64().unwrap_or(0) > 0 {
        return json!({"stage":"prepare","action":"resolve_task_dependencies","reason":"Unfinished tasks are waiting on dependencies that are not yet verified or completed"});
    }
    if summary["in_progress_count"].as_u64().unwrap_or(0) > 0 {
        let active = task_analysis["ready_tasks"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["status"] == "in_progress"));
        return json!({
            "stage":"implement",
            "action":"continue_in_progress_task",
            "reason":"An existing task is already in progress; continue it before starting additional planned work",
            "task": active
        });
    }
    if summary["ready_count"].as_u64().unwrap_or(0) > 0 {
        let selected = task_analysis["ready_tasks"]
            .as_array()
            .and_then(|items| items.first());
        return json!({
            "stage":"implement",
            "action":"start_ready_task",
            "reason":"Selected by lifecycle state, priority, and downstream unlock impact",
            "task": selected
        });
    }
    json!({"stage":"verify","action":"review_completion_evidence","reason":"No actionable tasks remain; review verification evidence and completion state before release"})
}

#[cfg(test)]
async fn load_task_records(
    db: SqlitePool,
    project_id: String,
) -> Result<Vec<TaskRecord>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, title, status, details_json FROM project_tasks
             WHERE project_id = ? ORDER BY updated_at DESC, id",
    )
    .bind(project_id)
    .fetch_all(&db)
    .await?;

    Ok(rows
        .into_iter()
        .map(|row| {
            let raw: Option<String> = row.get("details_json");
            let (details, details_parse_error) = match raw {
                Some(value) => match serde_json::from_str::<Value>(&value) {
                    Ok(details) => (details, false),
                    Err(_) => (json!({}), true),
                },
                None => (json!({}), false),
            };
            TaskRecord {
                id: row.get("id"),
                title: row.get("title"),
                status: row.get("status"),
                details,
                details_parse_error,
            }
        })
        .collect())
}

#[cfg(test)]
async fn load_latest_scan(
    db: SqlitePool,
    project_id: String,
) -> Result<Option<Value>, sqlx::Error> {
    let scan = sqlx::query(
        "SELECT id, scanned_at_unix, total_files, total_bytes, scan_errors, truncated
             FROM workspace_scan_runs
             WHERE project_id = ?
             ORDER BY scanned_at_unix DESC, id DESC LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(&db)
    .await?;

    Ok(scan.map(|row| {
        let errors: i64 = row.get("scan_errors");
        let truncated: i64 = row.get("truncated");
        json!({
            "scan_id": row.get::<String,_>("id"),
            "scanned_at_unix": row.get::<i64,_>("scanned_at_unix"),
            "total_files": row.get::<i64,_>("total_files"),
            "total_bytes": row.get::<i64,_>("total_bytes"),
            "scan_errors": errors,
            "truncated": truncated != 0,
            "coverage_status": if truncated != 0 || errors > 0 { "partial" } else { "complete" }
        })
    }))
}

async fn load_task_records_postgres(
    pool: &PgPool,
    project_id: &str,
) -> Result<Vec<TaskRecord>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id,title,status,details_json
         FROM agent.project_tasks
         WHERE project_id=$1
         ORDER BY updated_at DESC,id",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await?;
    rows
        .into_iter()
        .map(|row| {
            let details: Option<Value> = row.try_get("details_json")?;
            Ok(TaskRecord {
                id: row.try_get("id")?,
                title: row.try_get("title")?,
                status: row.try_get("status")?,
                details: details.unwrap_or_else(|| json!({})),
                details_parse_error: false,
            })
        })
        .collect()
}

async fn load_latest_scan_postgres(
    pool: &PgPool,
    project_id: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let scan = sqlx::query(
        "SELECT id,scanned_at_unix,total_files,total_bytes,scan_errors,truncated
         FROM agent.workspace_scan_runs
         WHERE project_id=$1 AND persistence_status='complete'
         ORDER BY scanned_at_unix DESC,id DESC LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await?;
    Ok(scan.map(|row| {
        let errors: i64 = row.get("scan_errors");
        let truncated: bool = row.get("truncated");
        json!({
            "scan_id": row.get::<String,_>("id"),
            "scanned_at_unix": row.get::<i64,_>("scanned_at_unix"),
            "total_files": row.get::<i64,_>("total_files"),
            "total_bytes": row.get::<i64,_>("total_bytes"),
            "scan_errors": errors,
            "truncated": truncated,
            "coverage_status": if truncated || errors > 0 { "partial" } else { "complete" }
        })
    }))
}

pub(crate) async fn build_agent_work_context_postgres(
    pool: &PgPool,
    project_id: &str,
    project_name: &str,
    root_path: Option<&str>,
) -> Result<Value, sqlx::Error> {
    let scan_summary = load_latest_scan_postgres(pool, project_id).await?;
    let tasks = load_task_records_postgres(pool, project_id).await?;
    let analysis = analyze_tasks(&tasks);
    let next = recommend_next(root_path, scan_summary.as_ref(), &analysis);
    let selected_task = next.get("task").filter(|value| value.is_object()).cloned();
    let work_package = build_work_package(project_id, project_name, selected_task.as_ref());
    let queue: Vec<Value> = analysis["execution_queue"]
        .as_array()
        .into_iter()
        .flatten()
        .take(5)
        .map(|task| json!({
            "id": task["id"],
            "title": task["title"],
            "status": task["status"],
            "priority": task["priority"],
            "unblocks_count": task["unblocks_count"]
        }))
        .collect();
    Ok(json!({
        "schema_version": 1,
        "summary": analysis["summary"],
        "next": {
            "stage": next["stage"],
            "action": next["action"],
            "reason": next["reason"]
        },
        "work_package": work_package,
        "execution_queue": queue,
        "dependency_errors": analysis["dependency_errors"],
        "agent_task_dag": analysis["agent_task_dag"],
        "latest_scan": scan_summary,
        "task_lifecycle": task_lifecycle_catalog()
    }))
}

pub(crate) async fn build_task_work_package_postgres(
    pool: &PgPool,
    project_id: &str,
    project_name: &str,
    task_id: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let tasks = load_task_records_postgres(pool, project_id).await?;
    let Some(task) = tasks.iter().find(|task| task.id == task_id) else {
        return Ok(None);
    };
    let value = json!({
        "id": task.id,
        "title": task.title,
        "status": task.status,
        "priority": task_priority(&task.details),
        "depends_on": task_dependencies(&task.details),
        "details": task.details
    });
    Ok(Some(build_work_package(project_id, project_name, Some(&value))))
}

#[cfg(test)]
pub(crate) async fn build_task_work_package(
    db: SqlitePool,
    project_id: String,
    project_name: String,
    task_id: String,
) -> Result<Option<Value>, sqlx::Error> {
    let tasks = load_task_records(db, project_id.clone()).await?;
    let Some(task) = tasks.iter().find(|task| task.id == task_id) else {
        return Ok(None);
    };
    let value = json!({
        "id":task.id,"title":task.title,"status":task.status,
        "priority":task_priority(&task.details),
        "depends_on":task_dependencies(&task.details),
        "details":task.details
    });
    Ok(Some(build_work_package(
        &project_id,
        &project_name,
        Some(&value),
    )))
}

#[cfg(test)]
pub(crate) async fn build_agent_work_context(
    db: SqlitePool,
    project_id: String,
    project_name: String,
    root_path: Option<String>,
) -> Result<Value, sqlx::Error> {
    let scan_summary = load_latest_scan(db.clone(), project_id.clone()).await?;
    let tasks = load_task_records(db, project_id.clone()).await?;
    let analysis = analyze_tasks(&tasks);
    let next = recommend_next(root_path.as_deref(), scan_summary.as_ref(), &analysis);
    let selected_task = next.get("task").filter(|value| value.is_object()).cloned();
    let work_package = build_work_package(&project_id, &project_name, selected_task.as_ref());
    let queue: Vec<Value> = analysis["execution_queue"]
        .as_array()
        .into_iter()
        .flatten()
        .take(5)
        .map(|task| {
            json!({
                "id": task["id"],
                "title": task["title"],
                "status": task["status"],
                "priority": task["priority"],
                "unblocks_count": task["unblocks_count"]
            })
        })
        .collect();

    Ok(json!({
        "schema_version": 1,
        "summary": analysis["summary"],
        "next": {
            "stage": next["stage"],
            "action": next["action"],
            "reason": next["reason"]
        },
        "work_package": work_package,
        "execution_queue": queue,
        "dependency_errors": analysis["dependency_errors"],
        "agent_task_dag": analysis["agent_task_dag"],
        "latest_scan": scan_summary,
        "task_lifecycle": task_lifecycle_catalog()
    }))
}

#[cfg(test)]
async fn renew_dispatch_lease(
    pool: SqlitePool,
    dispatch_id: String,
    project_id: String,
    lease_owner: String,
    lease_epoch: i64,
    now: i64,
    renewed_until: i64,
) -> Result<bool, sqlx::Error> {
    let mut connection = acquire_scheduler_connection(pool.clone()).await?;
    let renewed = sqlx::query(
        "UPDATE agent_task_dispatches
         SET lease_expires_at_unix=MAX(lease_expires_at_unix,?),updated_at_unix=?
         WHERE id=? AND project_id=?
           AND status IN ('claimed','running')
           AND lease_owner=?
           AND lease_epoch=?
           AND lease_expires_at_unix>=?
           AND lease_expires_at_unix<9223372036854775807",
    )
    .bind(renewed_until)
    .bind(now)
    .bind(dispatch_id)
    .bind(project_id)
    .bind(lease_owner)
    .bind(lease_epoch)
    .bind(now)
    .execute(&mut *connection)
    .await?;
    Ok(renewed.rows_affected() == 1)
}

async fn renew_dispatch_lease_queued(
    writer: &crate::sqlite_writer::SqliteWriteQueue,
    dispatch_id: String,
    project_id: String,
    lease_owner: String,
    lease_epoch: i64,
    now: i64,
    renewed_until: i64,
) -> Result<bool, String> {
    let result = writer
        .execute(
            "agent-task-dispatch-renew-lease",
            vec![crate::sqlite_writer::WriteStatement::new(
                "UPDATE agent_task_dispatches
             SET lease_expires_at_unix=MAX(lease_expires_at_unix,?),updated_at_unix=?
             WHERE id=? AND project_id=? AND status IN ('claimed','running')
               AND lease_owner=? AND lease_epoch=? AND lease_expires_at_unix>=?
               AND lease_expires_at_unix<9223372036854775807",
                vec![
                    crate::sqlite_writer::SqliteValue::Integer(renewed_until),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                    crate::sqlite_writer::SqliteValue::Text(dispatch_id),
                    crate::sqlite_writer::SqliteValue::Text(project_id),
                    crate::sqlite_writer::SqliteValue::Text(lease_owner),
                    crate::sqlite_writer::SqliteValue::Integer(lease_epoch),
                    crate::sqlite_writer::SqliteValue::Integer(now),
                ],
            )],
        )
        .await?;
    Ok(result.rows_affected == 1)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryFailureCommand {
    pub dispatch_id: String,
    pub project_id: String,
    pub lease_owner: String,
    pub lease_epoch: i64,
    pub failed_at_unix: i64,
}

pub async fn fail_recovered_dispatch_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &RecoveryFailureCommand,
) -> Result<Value, String> {
    let dispatch_update = sqlx::query(
        "UPDATE agent_task_dispatches SET status='failed',lease_expires_at_unix=?,updated_at_unix=?,
         retry_after_unix=? + MIN(900,30 * (1 << MIN(MAX(attempt - 1,0),5)))
         WHERE id=? AND project_id=? AND lease_owner=? AND lease_epoch=?
           AND status IN ('claimed','running') AND lease_expires_at_unix>=?"
    )
    .bind(command.failed_at_unix)
    .bind(command.failed_at_unix)
    .bind(command.failed_at_unix)
    .bind(&command.dispatch_id)
    .bind(&command.project_id)
    .bind(&command.lease_owner)
    .bind(command.lease_epoch)
    .bind(command.failed_at_unix)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("DAG recovery dispatch failure update failed: {error}"))?;
    if dispatch_update.rows_affected() != 1 {
        return Ok(json!({ "updated": false, "stale_lease": true }));
    }
    sqlx::query(
        "UPDATE project_tasks SET status='failed',updated_at=CURRENT_TIMESTAMP
         WHERE id=(SELECT task_id FROM agent_task_dispatches WHERE id=? AND project_id=?)
           AND project_id=? AND status='in_progress'",
    )
    .bind(&command.dispatch_id)
    .bind(&command.project_id)
    .bind(&command.project_id)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("DAG recovery project task failure update failed: {error}"))?;
    Ok(json!({ "updated": true, "dispatch_id": command.dispatch_id }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchFailureCommand {
    pub dispatch_id: String,
    pub project_id: String,
    pub task_id: String,
    pub lease_owner: String,
    pub lease_epoch: i64,
    pub failed_at_unix: i64,
    pub http_status: u16,
    pub error: String,
}

pub async fn fail_dispatch_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &DispatchFailureCommand,
) -> Result<Value, String> {
    let updated = sqlx::query(
        "UPDATE agent_task_dispatches SET status='failed',updated_at_unix=?
         WHERE id=? AND project_id=? AND lease_owner=? AND lease_epoch=?
           AND status IN ('claimed','running') AND lease_expires_at_unix>=?",
    )
    .bind(command.failed_at_unix)
    .bind(&command.dispatch_id)
    .bind(&command.project_id)
    .bind(&command.lease_owner)
    .bind(command.lease_epoch)
    .bind(command.failed_at_unix)
    .execute(&mut *connection)
    .await
    .map_err(|error| format!("DAG dispatch failure update failed: {error}"))?;
    if updated.rows_affected() != 1 {
        return Ok(json!({ "updated": false, "stale_lease": true }));
    }
    let task_updated =
        mark_project_task_failed_in_transaction(connection, &command.project_id, &command.task_id)
            .await
            .map_err(|error| format!("DAG dispatch task failure update failed: {error}"))?;
    if !task_updated {
        return Err(
            "TASK_TRANSITION_CONFLICT: Project task was not in the expected in_progress state"
                .into(),
        );
    }
    agent_control::record_event_in_transaction_owned(
        connection,
        command.project_id.clone(),
        "agent_task.dispatch_failed".to_owned(),
        Some(command.task_id.clone()),
        json!({
            "dispatch_id":command.dispatch_id,
            "http_status":command.http_status,
            "error":command.error
        }),
    )
    .await
    .map_err(|error| format!("DAG dispatch failure audit append failed: {error}"))?;
    Ok(json!({ "updated": true, "dispatch_id": command.dispatch_id }))
}

fn dag_writer_task(operation: &str, timeout_ms: i64) -> crate::task_protocol::TaskEnvelope {
    let task_id = Uuid::new_v4().to_string();
    let created_at_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64;
    crate::task_protocol::TaskEnvelope {
        protocol_version: crate::task_protocol::TASK_PROTOCOL_VERSION.to_owned(),
        task_id: task_id.clone(),
        correlation_id: task_id,
        requester_id: "backend.studio_workflow".into(),
        target_id: "sqlite_writer.agent".into(),
        task_type: "sqlite_writer".into(),
        operation: operation.into(),
        payload: None,
        payload_ref: None,
        status: crate::task_protocol::TaskStatus::Pending,
        created_at_unix_ms,
        deadline_at_unix_ms: created_at_unix_ms.saturating_add(timeout_ms),
        attempt: 1,
        max_attempts: 3,
        lease_owner: None,
        lease_expires_at_unix_ms: None,
        error: None,
        cancel_requested_at_unix_ms: None,
        acknowledged_at_unix_ms: None,
    }
}

async fn mark_project_task_failed_in_transaction(
    tx: &mut sqlx::SqliteConnection,
    project_id: &str,
    task_id: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE project_tasks SET status='failed',updated_at=CURRENT_TIMESTAMP
         WHERE id=? AND project_id=? AND status='in_progress'",
    )
    .bind(task_id)
    .bind(project_id)
    .execute(&mut *tx)
    .await?;
    Ok(result.rows_affected() == 1)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DagClaimCommand {
    pub project_id: String,
    pub project_name: String,
    pub worker_id: String,
    pub requested: usize,
    pub resource_parallelism: usize,
    pub resource_decision: String,
    pub now: i64,
    pub expires: i64,
    pub enforce_user_permission: bool,
}

pub async fn claim_ready_tasks_in_transaction(
    connection: &mut sqlx::SqliteConnection,
    command: &DagClaimCommand,
) -> Result<Value, String> {
    let project_id = &command.project_id;
    let project_name = &command.project_name;
    let worker_id = &command.worker_id;
    let requested = command.requested;
    let resource_parallelism = command.resource_parallelism;
    let resource_decision = &command.resource_decision;
    let now = command.now;
    let expires = command.expires;
    let enforce_user_permission = command.enforce_user_permission;
    if !enforce_user_permission {
        let enabled: Option<i64> = sqlx::query_scalar(
            "SELECT enabled FROM agent_project_dag_schedulers WHERE project_id=?",
        )
        .bind(project_id.clone())
        .fetch_optional(&mut *connection)
        .await
        .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
        if enabled != Some(1) {
            return Ok(json!({
                "project_id":project_id,
                "scheduler":"durable_dag_sequential_agent_v1",
                "scheduler_enabled":false,
                "claimed_count":0,
                "launched_count":0,
                "claims":[],
                "message":"Project DAG scheduler was stopped before this dispatch cycle."
            }));
        }
    }
    if enforce_user_permission {
        sqlx::query(
            "INSERT INTO agent_project_dag_schedulers
             (project_id,enabled,max_parallelism,worker_id,created_at_unix,updated_at_unix)
             VALUES(?,1,?,?,?,?)
             ON CONFLICT(project_id) DO UPDATE SET
                enabled=1,max_parallelism=excluded.max_parallelism,
                worker_id=excluded.worker_id,updated_at_unix=excluded.updated_at_unix",
        )
        .bind(project_id.clone())
        .bind(GLOBAL_MAX_PARALLEL_AGENT_TASKS as i64)
        .bind(worker_id.clone())
        .bind(now)
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
    }

    // Expired leases are not silently replayed. Their task is returned to planned
    // only when it is still in_progress and the lease is the sole active owner.
    let expired_dispatches = sqlx::query(
        "SELECT id,attempt,lease_owner,lease_epoch,agent_run_id FROM agent_task_dispatches
         WHERE project_id=? AND status IN ('claimed','running') AND lease_expires_at_unix < ?
         ORDER BY created_at_unix,id",
    )
    .bind(project_id.clone())
    .bind(now)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
    for dispatch in &expired_dispatches {
        let dispatch_id: String = dispatch.get("id");
        let attempt: i64 = dispatch.get("attempt");
        let lease_owner: String = dispatch.get("lease_owner");
        let lease_epoch: i64 = dispatch.get("lease_epoch");
        let agent_run_id: Option<String> = dispatch.get("agent_run_id");
        let next_status = if agent_run_id.is_some() {
            "failed"
        } else {
            "expired"
        };
        let retry_after = now.saturating_add(scheduler_retry_backoff_seconds(attempt));
        sqlx::query(
            "UPDATE agent_task_dispatches SET status=?,
             retry_after_unix=?,updated_at_unix=?
             WHERE id=? AND project_id=? AND status IN ('claimed','running')
               AND lease_owner=? AND lease_epoch=? AND lease_expires_at_unix < ?",
        )
        .bind(next_status.to_owned())
        .bind(retry_after)
        .bind(now)
        .bind(dispatch_id.clone())
        .bind(project_id.clone())
        .bind(lease_owner.clone())
        .bind(lease_epoch)
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
    }
    if !expired_dispatches.is_empty() {
        // A claim that never reached Agent Run creation has no external side
        // effects and can be safely returned to planned, with a bounded attempt
        // count. Once an Agent Run exists, recovery must use its persisted
        // checkpointed resume path instead of replaying the task from scratch.
        sqlx::query(
            "UPDATE project_tasks SET status='planned',updated_at=CURRENT_TIMESTAMP
             WHERE project_id=? AND status='in_progress'
               AND id IN (
                 SELECT task_id FROM agent_task_dispatches
                 WHERE project_id=? AND status='expired'
                   AND agent_run_id IS NULL AND attempt<3 AND updated_at_unix=?
               )",
        )
        .bind(project_id.clone())
        .bind(project_id.clone())
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
        sqlx::query(
            "UPDATE project_tasks SET status='failed',updated_at=CURRENT_TIMESTAMP
             WHERE project_id=? AND status='in_progress'
               AND id IN (
                 SELECT task_id FROM agent_task_dispatches
                 WHERE project_id=? AND updated_at_unix=?
                   AND (status='failed' OR (status='expired' AND attempt>=3))
               )",
        )
        .bind(project_id.clone())
        .bind(project_id.clone())
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
    }

    // This is a global admission gate, not a per-project cap. BEGIN IMMEDIATE
    // makes the count-and-claim sequence linearizable across project schedulers.
    // Only live leases occupy the single slot; retry backoff and approval waits
    // are not active Agent executions.
    let active_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_task_dispatches
         WHERE status IN ('claimed','running')
           AND lease_expires_at_unix>=?
           AND lease_expires_at_unix<9223372036854775807",
    )
    .bind(now)
    .fetch_one(&mut *connection)
    .await
    .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
    let available_capacity =
        scheduler_available_capacity(GLOBAL_MAX_PARALLEL_AGENT_TASKS, active_count);
    let effective_parallelism =
        scheduler_available_capacity(requested.min(resource_parallelism), active_count);
    let rows = sqlx::query(
        "SELECT id,title,status,details_json FROM project_tasks
         WHERE project_id=?
           AND NOT EXISTS (
               SELECT 1 FROM agent_task_dispatches d
               WHERE d.project_id=project_tasks.project_id
                 AND d.task_id=project_tasks.id
                 AND d.status IN ('expired','failed')
                 AND d.retry_after_unix>?
           )
         ORDER BY updated_at,id",
    )
    .bind(project_id.clone())
    .bind(now)
    .fetch_all(&mut *connection)
    .await
    .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
    let tasks: Vec<TaskRecord> = rows
        .into_iter()
        .map(|row| {
            let raw: Option<String> = row.get("details_json");
            let (details, details_parse_error) = match raw {
                Some(value) => match serde_json::from_str::<Value>(&value) {
                    Ok(value) => (value, false),
                    Err(_) => (json!({}), true),
                },
                None => (json!({}), false),
            };
            TaskRecord {
                id: row.get("id"),
                title: row.get("title"),
                status: row.get("status"),
                details,
                details_parse_error,
            }
        })
        .collect();
    // Resolve ready-task identities in O(1) average time rather than rescanning
    // the complete project task list for every runnable DAG node.
    let tasks_by_id: std::collections::HashMap<String, usize> = tasks
        .iter()
        .enumerate()
        .map(|(index, task)| (task.id.clone(), index))
        .collect();
    let dag = build_agent_task_dag(&tasks);
    let ready = dag["immediately_runnable_parallel_group"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut claimed = Vec::new();
    for candidate in ready {
        if claimed.len() >= effective_parallelism {
            break;
        }
        let task_id = candidate["task_id"].as_str().unwrap_or_default().to_owned();
        let Some(task_index) = tasks_by_id.get(&task_id).copied() else {
            continue;
        };
        let Some(task) = tasks.get(task_index) else {
            continue;
        };
        // Copy task-owned values before any SQLx await. No reference into the
        // task snapshot is retained by the spawned scheduler future.
        let role = crate::agent_execution::AgentRole::scheduler_role(&task.details)
            .unwrap_or("Developer")
            .to_owned();
        let task_title = task.title.clone();
        let task_details = task.details.clone();
        let task_priority_value = task_priority(&task.details);
        let task_dependencies_value = task_dependencies(&task.details);
        // Unique per dispatch, even when a worker reuses its stable worker_id.
        let lease_owner = format!("{}:{}", worker_id, Uuid::new_v4());
        let updated = sqlx::query(
            "UPDATE project_tasks SET status='in_progress',updated_at=CURRENT_TIMESTAMP
             WHERE id=? AND project_id=? AND status='planned'",
        )
        .bind(task_id.to_owned())
        .bind(project_id.clone())
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
        if updated.rows_affected() != 1 {
            continue;
        }
        let prior_attempt: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(attempt),0) FROM agent_task_dispatches WHERE project_id=? AND task_id=?"
        ).bind(project_id.clone()).bind(task_id.to_owned()).fetch_one(&mut *connection).await
            .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
        let next_attempt = prior_attempt.checked_add(1).ok_or_else(|| {
            format!("TASK_ATTEMPT_EXHAUSTED: Task {task_id} exhausted its dispatch attempt counter")
        })?;
        let dispatch_id = Uuid::new_v4().to_string();
        let parent_execution_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO agent_task_dispatches(
                id,parent_execution_id,project_id,task_id,agent_role,status,attempt,lease_epoch,lease_owner,
                lease_expires_at_unix,agent_run_id,created_at_unix,updated_at_unix
             ) VALUES(?,?,?,?,?,'claimed',?,1,?,?,NULL,?,?)",
        )
        .bind(dispatch_id.clone())
        .bind(parent_execution_id.clone())
        .bind(project_id.clone())
        .bind(task_id.to_owned())
        .bind(role.to_owned())
        .bind(next_attempt)
        .bind(lease_owner.clone())
        .bind(expires)
        .bind(now)
        .bind(now)
        .execute(&mut *connection)
        .await
        .map_err(|error| format!("DAG claim transaction failed: {error}"))?;
        agent_control::record_event_in_transaction_owned(
            &mut *connection,
            command.project_id.clone(),
            "agent_task.dispatched".to_owned(),
            Some(task_id.clone()),
            json!({"dispatch_id":dispatch_id,"parent_execution_id":parent_execution_id,"agent_role":role,"attempt":next_attempt,"lease_expires_at_unix":expires})
        ).await.map_err(|error| format!("DAG claim transaction failed: {error}"))?;
        let task_value = json!({
            "id":task_id.clone(),"title":task_title,"status":"in_progress",
            "priority":task_priority_value,
            "depends_on":task_dependencies_value,
            "details":task_details
        });
        claimed.push(json!({
            "dispatch_id":dispatch_id,
            "parent_execution_id":parent_execution_id,
            "task_id":task_id,
            "agent_role":role,
            "attempt":next_attempt,
            "lease_epoch":1,
            "lease_owner":lease_owner,
            "lease_expires_at_unix":expires,
            "work_package":build_work_package(project_id, project_name, Some(&task_value))
        }));
    }

    Ok(json!({
        "scheduler_enabled":true,
        "active_count":active_count,
        "available_capacity":available_capacity,
        "effective_parallelism":effective_parallelism,
        "resource_decision":resource_decision,
        "claimed":claimed,
        "dag":dag
    }))
}

async fn claim_ready_tasks_postgres(
    pool: &PgPool,
    project_id: &str,
    project_name: &str,
    worker_id: &str,
    requested: usize,
    now: i64,
    expires: i64,
    enable_scheduler: bool,
) -> Result<Value, String> {
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;

    // A single transaction-scoped advisory lock protects global single-flight
    // admission across every project and every backend instance.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('crai-agent-dag-global-admission',0))")
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("DAG global admission lock failed: {error}"))?;

    if enable_scheduler {
        sqlx::query(
            "INSERT INTO agent.project_dag_schedulers
             (project_id,enabled,max_parallelism,worker_id,created_at_unix,updated_at_unix)
             VALUES($1,TRUE,$2,$3,$4,$4)
             ON CONFLICT(project_id) DO UPDATE SET
                enabled=TRUE,max_parallelism=EXCLUDED.max_parallelism,
                worker_id=EXCLUDED.worker_id,updated_at_unix=EXCLUDED.updated_at_unix",
        )
        .bind(project_id)
        .bind(requested.min(GLOBAL_MAX_PARALLEL_AGENT_TASKS) as i64)
        .bind(worker_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(|error| format!("DAG scheduler activation failed: {error}"))?;
    } else {
        let enabled: bool = sqlx::query_scalar(
            "SELECT enabled FROM agent.project_dag_schedulers
             WHERE project_id=$1 FOR UPDATE",
        )
        .bind(project_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| format!("DAG scheduler state lookup failed: {error}"))?
        .unwrap_or(false);
        if !enabled {
            tx.commit().await.map_err(|error| error.to_string())?;
            return Ok(json!({
                "project_id":project_id,
                "scheduler_enabled":false,
                "claimed_count":0,
                "launched_count":0,
                "claims":[],
                "message":"Project DAG scheduler was stopped before this dispatch cycle."
            }));
        }
    }

    // Fence expired dispatches before calculating capacity. Dispatches with an
    // Agent Run are failed for checkpointed recovery; never replayed from scratch.
    let expired = sqlx::query(
        "UPDATE agent.agent_task_dispatches
         SET status=CASE WHEN agent_run_id IS NULL THEN 'expired' ELSE 'failed' END,
             retry_after_unix=$1 + LEAST(900,30 * (1::bigint << LEAST(GREATEST(attempt-1,0),5))),
             updated_at_unix=$1
         WHERE project_id=$2 AND status IN ('claimed','running')
           AND lease_expires_at_unix < $1
         RETURNING task_id,agent_run_id,attempt,status",
    )
    .bind(now)
    .bind(project_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| format!("DAG expired lease recovery failed: {error}"))?;
    for row in expired {
        let task_id: String = row.try_get("task_id").map_err(|e| e.to_string())?;
        let agent_run_id: Option<String> = row.try_get("agent_run_id").map_err(|e| e.to_string())?;
        let attempt: i64 = row.try_get("attempt").map_err(|e| e.to_string())?;
        let status: String = row.try_get("status").map_err(|e| e.to_string())?;
        if status == "expired" && agent_run_id.is_none() && attempt < 3 {
            sqlx::query(
                "UPDATE agent.project_tasks SET status='planned',updated_at=now()
                 WHERE id=$1 AND project_id=$2 AND status='in_progress'",
            )
            .bind(&task_id).bind(project_id).execute(&mut *tx).await
            .map_err(|e| format!("DAG expired task reset failed: {e}"))?;
        } else {
            sqlx::query(
                "UPDATE agent.project_tasks SET status='failed',updated_at=now()
                 WHERE id=$1 AND project_id=$2 AND status='in_progress'",
            )
            .bind(&task_id).bind(project_id).execute(&mut *tx).await
            .map_err(|e| format!("DAG exhausted task failure update failed: {e}"))?;
        }
    }

    let active_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent.agent_task_dispatches
         WHERE status IN ('claimed','running')
           AND lease_expires_at_unix >= $1
           AND lease_expires_at_unix < 9223372036854775807",
    )
    .bind(now)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| format!("DAG global active count failed: {error}"))?;
    let available_capacity = scheduler_available_capacity(GLOBAL_MAX_PARALLEL_AGENT_TASKS, active_count);
    let effective_parallelism = scheduler_available_capacity(requested, active_count);

    let rows = sqlx::query(
        "SELECT id,title,status,details_json FROM agent.project_tasks
         WHERE project_id=$1
           AND NOT EXISTS (
             SELECT 1 FROM agent.agent_task_dispatches d
             WHERE d.project_id=agent.project_tasks.project_id
               AND d.task_id=agent.project_tasks.id
               AND d.status IN ('expired','failed')
               AND d.retry_after_unix>$2
           )
         ORDER BY updated_at,id",
    )
    .bind(project_id)
    .bind(now)
    .fetch_all(&mut *tx)
    .await
    .map_err(|error| format!("DAG task snapshot failed: {error}"))?;
    let tasks = rows.into_iter().map(|row| {
        Ok(TaskRecord {
            id: row.try_get("id").map_err(|e: sqlx::Error| e.to_string())?,
            title: row.try_get("title").map_err(|e: sqlx::Error| e.to_string())?,
            status: row.try_get("status").map_err(|e: sqlx::Error| e.to_string())?,
            details: row.try_get::<Option<Value>,_>("details_json")
                .map_err(|e: sqlx::Error| e.to_string())?
                .unwrap_or_else(|| json!({})),
            details_parse_error: false,
        })
    }).collect::<Result<Vec<_>,String>>()?;

    let dag = build_agent_task_dag(&tasks);
    let ready = dag["immediately_runnable_parallel_group"].as_array().cloned().unwrap_or_default();
    let task_indexes: std::collections::HashMap<&str,usize> = tasks.iter().enumerate()
        .map(|(index,task)|(task.id.as_str(),index)).collect();
    let mut claimed = Vec::new();
    for candidate in ready {
        if claimed.len() >= effective_parallelism { break; }
        let task_id = candidate["task_id"].as_str().unwrap_or_default();
        let Some(index) = task_indexes.get(task_id).copied() else { continue; };
        let task = &tasks[index];
        if task.status != "planned" { continue; }
        let role = crate::agent_execution::AgentRole::scheduler_role(&task.details)
            .unwrap_or("Developer").to_owned();
        let lease_owner = format!("{worker_id}:{}",Uuid::new_v4());
        let dispatch_id = Uuid::new_v4().to_string();
        let parent_execution_id = Uuid::new_v4().to_string();
        let prior_attempt: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(attempt),0) FROM agent.agent_task_dispatches
             WHERE project_id=$1 AND task_id=$2",
        ).bind(project_id).bind(task_id).fetch_one(&mut *tx).await
          .map_err(|e|format!("DAG attempt lookup failed: {e}"))?;
        let next_attempt = prior_attempt.checked_add(1)
            .ok_or_else(||format!("TASK_ATTEMPT_EXHAUSTED: Task {task_id} exhausted its dispatch attempt counter"))?;
        let task_update = sqlx::query(
            "UPDATE agent.project_tasks SET status='in_progress',updated_at=now()
             WHERE id=$1 AND project_id=$2 AND status='planned'",
        ).bind(task_id).bind(project_id).execute(&mut *tx).await
          .map_err(|e|format!("DAG task claim failed: {e}"))?;
        if task_update.rows_affected()!=1 { continue; }
        sqlx::query(
            "INSERT INTO agent.agent_task_dispatches
             (id,parent_execution_id,project_id,task_id,agent_role,status,attempt,lease_epoch,
              lease_owner,lease_expires_at_unix,retry_after_unix,agent_run_id,created_at_unix,updated_at_unix)
             VALUES($1,$2,$3,$4,$5,'claimed',$6,1,$7,$8,0,NULL,$9,$9)",
        ).bind(&dispatch_id).bind(&parent_execution_id).bind(project_id).bind(task_id)
         .bind(&role).bind(next_attempt).bind(&lease_owner).bind(expires).bind(now)
         .execute(&mut *tx).await.map_err(|e|format!("DAG dispatch insert failed: {e}"))?;

        let event_id = Uuid::new_v4().to_string();
        let event_payload = json!({
            "dispatch_id":dispatch_id,
            "parent_execution_id":parent_execution_id,
            "task_id":task_id,
            "agent_role":role,
            "attempt":next_attempt,
            "lease_epoch":1,
            "lease_expires_at_unix":expires
        });
        crate::postgres::pg_enqueue_domain_outbox(
            &mut tx,&event_id,"agent","agent_task_dispatch",&dispatch_id,
            "agent_task.dispatched",&event_payload,
            &format!("agent_task.dispatched:{dispatch_id}"),1
        ).await.map_err(|e|format!("DAG dispatch Outbox insert failed: {e}"))?;

        let task_value=json!({
            "id":task_id,"title":task.title,"status":"in_progress",
            "priority":task_priority(&task.details),
            "depends_on":task_dependencies(&task.details),
            "details":task.details
        });
        claimed.push(json!({
            "dispatch_id":dispatch_id,"parent_execution_id":parent_execution_id,
            "task_id":task_id,"agent_role":role,"attempt":next_attempt,
            "lease_epoch":1,"lease_owner":lease_owner,
            "lease_expires_at_unix":expires,
            "work_package":build_work_package(project_id,project_name,Some(&task_value))
        }));
    }

    tx.commit().await.map_err(|error|format!("DAG claim transaction commit failed: {error}"))?;
    Ok(json!({
        "project_id":project_id,"scheduler_enabled":true,
        "active_count":active_count,"available_capacity":available_capacity,
        "effective_parallelism":effective_parallelism,
        "resource_decision":"postgres_global_single_flight",
        "claimed":claimed,"dag":dag
    }))
}

pub async fn claim_ready_tasks(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
    Json(payload): Json<Value>,
) -> ApiResult {
    claim_ready_tasks_impl(state, project_id, payload, true).await
}

async fn claim_ready_tasks_impl(
    state: Arc<AppState>,
    project_id: String,
    payload: Value,
    enforce_user_permission: bool,
) -> ApiResult {
    let agent_db = state.agent_db.clone();
    if enforce_user_permission {
        agent_control::require_permission(&state, &project_id, "workspace.write", "project")
            .await?;
    }
    let requested_raw = payload
        .get("max_parallelism")
        .and_then(Value::as_u64)
        .unwrap_or(3);
    if !(1..=4).contains(&requested_raw) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "max_parallelism must be between 1 and 4",
        ));
    }
    let requested = requested_raw as usize;
    let project_name: String = sqlx::query_scalar("SELECT name FROM projects WHERE id=?")
        .bind(project_id.clone())
        .fetch_optional(&agent_db)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?;
    let worker_id = payload
        .get("worker_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty() && value.len() <= 128)
        .unwrap_or("crai-project-engineering")
        .to_string();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    // Keep the pre-heartbeat claim window short: if the process exits after
    // committing a claim but before spawning its worker, another scheduler cycle
    // can recover it without waiting for the former two-hour lease to expire.
    const INITIAL_DISPATCH_LEASE_SECONDS: i64 = 20 * 60;
    let expires = now.saturating_add(INITIAL_DISPATCH_LEASE_SECONDS);
    let (resource_parallelism, resource_decision) =
        crate::engineering_intelligence::effective_parallelism(
            agent_db.clone(),
            project_id.clone(),
            requested,
            now,
        )
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    // Claim cycles read the current lease set before inserting new dispatches.
    // Reserve SQLite's writer slot up front so concurrent workers cannot both
    // build decisions from the same deferred read snapshot and fail on upgrade.
    let command = DagClaimCommand {
        project_id: project_id.clone(),
        project_name: project_name.clone(),
        worker_id: worker_id.clone(),
        requested,
        resource_parallelism,
        resource_decision: resource_decision.to_owned(),
        now,
        expires,
        enforce_user_permission,
    };
    let task = dag_writer_task("studio_workflow.claim_ready_tasks", 60_000);
    let ticket = state
        .agent_writer
        .submit_studio_dag_claim_task(&task, command)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let result = ticket
        .wait()
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let payload = result.returned_text.as_deref().ok_or_else(|| {
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "DAG claim Writer result is missing",
        )
    })?;
    let claim_result = serde_json::from_str::<Value>(payload)
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if claim_result
        .get("scheduler_enabled")
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Ok(Json(claim_result));
    }
    let active_count = claim_result
        .get("active_count")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let available_capacity = claim_result
        .get("available_capacity")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let effective_parallelism = claim_result
        .get("effective_parallelism")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let claimed: Vec<Value> = serde_json::from_value(
        claim_result
            .get("claimed")
            .cloned()
            .unwrap_or_else(|| json!([])),
    )
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let dag = claim_result.get("dag").cloned().unwrap_or(Value::Null);

    // Each ready task gets an independent /api/chat invocation and therefore its
    // own Agent Run, role-state history, action checkpoints and approval gates.
    // The scheduler only starts work after the explicit claim API call.
    let launched_count = claimed.len();
    if let Err(error) = crate::engineering_intelligence::record_scheduler_observation(
        &state.agent_writer,
        project_id.clone(),
        requested,
        effective_parallelism,
        resource_decision.to_owned(),
        launched_count,
        now,
    )
    .await
    {
        eprintln!(
            "Engineering scheduler telemetry could not be persisted for {project_id}: {error}"
        );
    }
    for claim in claimed.iter().cloned() {
        let task_id = claim["task_id"].as_str().unwrap_or_default().to_string();
        let dispatch_id = claim["dispatch_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let parent_execution_id = claim["parent_execution_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let task_role = claim["agent_role"]
            .as_str()
            .unwrap_or("Developer")
            .to_string();
        let lease_owner = claim["lease_owner"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let lease_epoch = claim["lease_epoch"].as_i64().unwrap_or(1);
        let task_title = claim
            .pointer("/work_package/task/title")
            .and_then(Value::as_str)
            .unwrap_or("Untitled task")
            .to_string();
        let task_intent = claim
            .pointer("/work_package/intent")
            .cloned()
            .unwrap_or(Value::Null);
        let acceptance = claim
            .pointer("/work_package/acceptance_criteria")
            .cloned()
            .unwrap_or(Value::Null);
        let constraints = claim
            .pointer("/work_package/constraints")
            .cloned()
            .unwrap_or(Value::Null);
        let state_for_task = state.clone();
        let project_for_task = project_id.clone();
        tokio::spawn(async move {
            let user_message = format!(
                "Execute this independently claimed CRAI Project Task.\nTask ID: {task_id}\nAssigned specialist role: {task_role}\nTitle: {task_title}\nIntent: {task_intent}\nAcceptance criteria: {acceptance}\nConstraints: {constraints}\n\nInspect the current project evidence before proposing changes. Stay within this task's scope. Use the existing Patch Batch approval flow for file changes and explicit approval for Toolchain/Asset Jobs. Do not claim verification without terminal evidence."
            );
            let request = json!({
                "project_id":project_for_task.clone(),
                "crai_task_dispatch_id":dispatch_id.clone(),
                "crai_parent_execution_id":parent_execution_id.clone(),
                "crai_task_id":task_id.clone(),
                "crai_task_lease_owner":lease_owner.clone(),
                "crai_task_lease_epoch":lease_epoch,
                "messages":[{"role":"user","content":user_message}],
                "temperature":0.2,
                "max_tokens":24576,
                "stream":false
            });
            // Keep the durable dispatch lease alive while the independent Agent Run
            // is actively executing. Without renewal, a valid long-running run could
            // be marked expired by another scheduler claim after the fixed lease.
            let heartbeat_state = state_for_task.clone();
            let heartbeat_dispatch = dispatch_id.clone();
            let heartbeat_project = project_for_task.clone();
            let heartbeat_owner = lease_owner.clone();
            let heartbeat_epoch = lease_epoch;
            let (lease_lost_tx, lease_lost_rx) = tokio::sync::oneshot::channel::<()>();
            let heartbeat = tokio::spawn(async move {
                let mut lease_lost_tx = Some(lease_lost_tx);
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64;
                    let renewed_until = now.saturating_add(2 * 60 * 60);
                    let renewal = match heartbeat_state.postgres.as_ref() {
                        Some(pools) => crate::postgres::pg_renew_agent_task_dispatch_lease(
                            &pools.agent,
                            &heartbeat_dispatch,
                            &heartbeat_project,
                            &heartbeat_owner,
                            heartbeat_epoch,
                            now,
                            renewed_until,
                        )
                        .await,
                        None => Err("PostgreSQL Agent pool is unavailable".to_owned()),
                    };
                    match renewal {
                        Ok(true) => {}
                        Ok(false) => {
                            // The fencing predicate no longer belongs to this worker.
                            if let Some(sender) = lease_lost_tx.take() {
                                let _ = sender.send(());
                            }
                            break;
                        }
                        Err(error) => {
                            eprintln!(
                                "PostgreSQL DAG dispatch lease renewal failed for {heartbeat_dispatch}: {error}"
                            );
                            if let Some(sender) = lease_lost_tx.take() {
                                let _ = sender.send(());
                            }
                            break;
                        }
                    }
                }
            });
            let chat_future = crate::chat(State(state_for_task.clone()), Json(request));
            assert_send_future(&chat_future);
            let chat_result = cancel_on_lease_loss(chat_future, lease_lost_rx).await;
            heartbeat.abort();
            let Some(chat_result) = chat_result else {
                return;
            };
            if let Err((status, Json(error))) = chat_result {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                let message = error
                    .get("error")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        "DAG task Agent Run failed before a terminal response".to_owned()
                    });
                let command = DispatchFailureCommand {
                    dispatch_id: dispatch_id.clone(),
                    project_id: project_for_task.clone(),
                    task_id: task_id.clone(),
                    lease_owner: lease_owner.clone(),
                    lease_epoch,
                    failed_at_unix: now,
                    http_status: status.as_u16(),
                    error: message,
                };
                let task = dag_writer_task("studio_workflow.dispatch_failure", 30_000);
                match state_for_task.agent_writer
                    .submit_studio_dispatch_failure_task(&task, command)
                    .await
                {
                    Ok(ticket) => match ticket.wait().await {
                        Ok(result) => {
                            if result.returned_text.as_deref()
                                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                                .and_then(|value| value.get("updated").and_then(Value::as_bool))
                                != Some(true)
                            {
                                eprintln!("DAG dispatch failure transition was fenced as stale: {dispatch_id}");
                            }
                        }
                        Err(error) => eprintln!(
                            "DAG dispatch failure Writer task failed for {dispatch_id}: {error}"
                        ),
                    },
                    Err(error) => eprintln!(
                        "DAG dispatch failure could not be submitted to Writer for {dispatch_id}: {error}"
                    ),
                }
            }
        });
    }
    Ok(Json(json!({
        "project_id":project_id,
        "scheduler":"durable_dag_sequential_agent_v1",
        "scheduler_enabled":true,
        "requested_parallelism":requested,
        "resource_parallelism":resource_parallelism,
        "resource_decision":resource_decision,
        "execution_policy":"global_single_flight",
        "cross_project_parallelism":false,
        "max_parallelism":GLOBAL_MAX_PARALLEL_AGENT_TASKS,
        "effective_parallelism":effective_parallelism,
        "active_count_before_claim":active_count,
        "available_capacity":available_capacity,
        "lease_seconds":INITIAL_DISPATCH_LEASE_SECONDS,
        "claimed_count":launched_count,
        "launched_count":launched_count,
        "claims":claimed,
        "dag":dag,
        "execution_note":"The DAG scheduler uses global single-flight admission: one live Agent Task across all projects, with no cross-project task concurrency. DAG dependencies gate the next task; Patch Batch approval and user verification remain completion gates."
    })))
}

/// Starts the durable project DAG worker. It periodically discovers projects
/// with planned tasks and claims work through the same transactional lease path
/// used by the explicit API. Repeated scans are safe: task status transitions
/// and dispatch leases are committed atomically before any Agent Run is spawned.
pub fn spawn_persistent_dag_worker(state: Arc<AppState>) {
    if std::env::var("CRAI_DAG_WORKER_ENABLED")
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            )
        })
    {
        eprintln!("Persistent DAG worker disabled by CRAI_DAG_WORKER_ENABLED");
        return;
    }

    tokio::spawn(async move {
        let worker_db = state.agent_db.clone();
        let worker_id = format!("crai-dag-worker-{}", std::process::id());
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(15));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Keep a keyset cursor in memory. Updating second-resolution timestamps
        // cannot distinguish hundreds of projects scanned in one worker tick.
        let mut project_scan_cursor = String::new();

        loop {
            ticker.tick().await;
            let mut scan_connection = match acquire_scheduler_connection(worker_db.clone()).await {
                Ok(connection) => connection,
                Err(error) => {
                    eprintln!("Persistent DAG worker could not acquire scan connection: {error}");
                    continue;
                }
            };
            let deactivation_now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64;
            if let Err(error) = state.agent_writer.execute(
                "dag-worker-deactivate-idle-schedulers",
                vec![crate::sqlite_writer::WriteStatement::new(
                    "UPDATE agent_project_dag_schedulers SET enabled=0,updated_at_unix=?
                     WHERE enabled=1 AND NOT EXISTS (
                        SELECT 1 FROM project_tasks
                        WHERE project_tasks.project_id=agent_project_dag_schedulers.project_id
                          AND project_tasks.status IN ('planned','in_progress')
                     )
                     AND NOT EXISTS (
                        SELECT 1 FROM agent_task_dispatches
                        WHERE agent_task_dispatches.project_id=agent_project_dag_schedulers.project_id
                          AND agent_task_dispatches.status='failed'
                          AND agent_task_dispatches.agent_run_id IS NOT NULL
                          AND agent_task_dispatches.attempt<7
                     )",
                    vec![crate::sqlite_writer::SqliteValue::Integer(deactivation_now)],
                )],
            ).await {
                eprintln!("Persistent DAG worker could not deactivate idle schedulers: {error}");
            }
            let projects = sqlx::query_as::<_, (String, i64)>(
                "SELECT scheduler.project_id,scheduler.max_parallelism
                 FROM agent_project_dag_schedulers AS scheduler
                 WHERE scheduler.enabled=1 AND scheduler.project_id>?
                 ORDER BY scheduler.project_id LIMIT 256",
            )
            .bind(project_scan_cursor.clone())
            .fetch_all(&mut *scan_connection)
            .await;

            let mut projects = match projects {
                Ok(projects) => projects,
                Err(error) => {
                    eprintln!("Persistent DAG worker project scan failed: {error}");
                    continue;
                }
            };
            if projects.is_empty() && !project_scan_cursor.is_empty() {
                // Wrap immediately so the recovery scan still runs on this tick.
                project_scan_cursor.clear();
                projects = match sqlx::query_as::<_, (String, i64)>(
                    "SELECT scheduler.project_id,scheduler.max_parallelism
                     FROM agent_project_dag_schedulers AS scheduler
                     WHERE scheduler.enabled=1 AND scheduler.project_id>?
                     ORDER BY scheduler.project_id LIMIT 256",
                )
                .bind(project_scan_cursor.clone())
                .fetch_all(&mut *scan_connection)
                .await
                {
                    Ok(projects) => projects,
                    Err(error) => {
                        eprintln!("Persistent DAG worker wrapped project scan failed: {error}");
                        continue;
                    }
                };
            }
            drop(scan_connection);
            if let Some((last_project_id, _)) = projects.last() {
                project_scan_cursor = last_project_id.clone();
            }

            for (project_id, max_parallelism) in projects {
                if let Err(error) = crate::agent_execution::recover_stale_agent_runs_queued(
                    &state.agent_writer,
                    project_id.clone(),
                )
                .await
                {
                    eprintln!(
                        "Persistent DAG worker stale-run recovery failed for {project_id}: {error}"
                    );
                    continue;
                }
                let payload = json!({
                    "max_parallelism": max_parallelism,
                    "worker_id": worker_id
                });
                let claim_future =
                    claim_ready_tasks_impl(state.clone(), project_id.clone(), payload, false);
                assert_send_future(&claim_future);
                if let Err((status, Json(error))) = claim_future.await {
                    eprintln!(
                        "Persistent DAG worker could not dispatch project {}: HTTP {}: {}",
                        project_id,
                        status.as_u16(),
                        error
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error")
                    );
                }
            }

            // Recover stale Agent Runs only after their durable dispatch lease expires.
            // The resume path re-checks approval gates and persisted run state before
            // doing any more work; a pending user approval is never bypassed.
            let resumable = match acquire_scheduler_connection(worker_db.clone()).await {
                Ok(mut connection) => {
                    sqlx::query_as::<_, (String, String, i64)>(
                        "SELECT dispatch.id,dispatch.project_id,dispatch.attempt
                     FROM agent_task_dispatches AS dispatch
                     JOIN agent_project_dag_schedulers AS scheduler
                       ON scheduler.project_id=dispatch.project_id AND scheduler.enabled=1
                     WHERE dispatch.status='failed'
                       AND dispatch.agent_run_id IS NOT NULL
                       AND dispatch.attempt<7
                       AND dispatch.retry_after_unix<=?
                     ORDER BY dispatch.updated_at_unix LIMIT 16",
                    )
                    .bind(
                        SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs() as i64,
                    )
                    .fetch_all(&mut *connection)
                    .await
                }
                Err(error) => Err(error),
            };
            let resumable = match resumable {
                Ok(rows) => rows,
                Err(error) => {
                    eprintln!("Persistent DAG worker recovery scan failed: {error}");
                    continue;
                }
            };
            for (dispatch_id, project_id, attempt) in resumable {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                let active_count: i64 = match acquire_scheduler_connection(worker_db.clone()).await
                {
                    Ok(mut connection) => match sqlx::query_scalar(
                        "SELECT COUNT(*) FROM agent_task_dispatches
                         WHERE status IN ('claimed','running')
                           AND lease_expires_at_unix>=?
                           AND lease_expires_at_unix<9223372036854775807",
                    )
                    .bind(now)
                    .fetch_one(&mut *connection)
                    .await
                    {
                        Ok(count) => count,
                        Err(error) => {
                            eprintln!("Persistent DAG worker could not read active capacity for {project_id}: {error}");
                            continue;
                        }
                    },
                    Err(error) => {
                        eprintln!("Persistent DAG worker could not acquire capacity connection for {project_id}: {error}");
                        continue;
                    }
                };
                if active_count >= GLOBAL_MAX_PARALLEL_AGENT_TASKS as i64 {
                    continue;
                }
                let recovery_lease_owner = format!("{}:{}", worker_id, Uuid::new_v4());
                let claimed = state
                    .agent_writer
                    .execute(
                        "dag-worker-claim-recovery-dispatch",
                        vec![crate::sqlite_writer::WriteStatement::new(
                            "UPDATE agent_task_dispatches
                         SET status='claimed',attempt=attempt+1,lease_epoch=lease_epoch+1,
                             lease_owner=?,lease_expires_at_unix=?,updated_at_unix=?
                         WHERE id=? AND status='failed' AND attempt=? AND agent_run_id IS NOT NULL
                           AND retry_after_unix<=?
                           AND EXISTS (SELECT 1 FROM agent_project_dag_schedulers
                                       WHERE project_id=? AND enabled=1)
                           AND (
                             SELECT COUNT(*) FROM agent_task_dispatches AS active
                             WHERE active.status IN ('claimed','running')
                               AND active.lease_expires_at_unix>=?
                               AND active.lease_expires_at_unix<9223372036854775807
                           ) < ?",
                            vec![
                                crate::sqlite_writer::SqliteValue::Text(
                                    recovery_lease_owner.clone(),
                                ),
                                crate::sqlite_writer::SqliteValue::Integer(
                                    now.saturating_add(2 * 60 * 60),
                                ),
                                crate::sqlite_writer::SqliteValue::Integer(now),
                                crate::sqlite_writer::SqliteValue::Text(dispatch_id.clone()),
                                crate::sqlite_writer::SqliteValue::Integer(attempt),
                                crate::sqlite_writer::SqliteValue::Integer(now),
                                crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                                crate::sqlite_writer::SqliteValue::Integer(now),
                                crate::sqlite_writer::SqliteValue::Integer(
                                    GLOBAL_MAX_PARALLEL_AGENT_TASKS as i64,
                                ),
                            ],
                        )],
                    )
                    .await;
                match claimed {
                    Ok(result) if result.rows_affected == 1 => {}
                    Ok(_) => continue,
                    Err(error) => {
                        eprintln!("Persistent DAG worker could not claim recovery dispatch {dispatch_id}: {error}");
                        continue;
                    }
                }
                let recovery_epoch: i64 =
                    match acquire_scheduler_connection(worker_db.clone()).await {
                    Ok(mut connection) => match sqlx::query_scalar(
                        "SELECT lease_epoch FROM agent_task_dispatches WHERE id=? AND lease_owner=? AND status='claimed'"
                    ).bind(dispatch_id.clone()).bind(recovery_lease_owner.clone())
                     .fetch_optional(&mut *connection).await {
                        Ok(Some(epoch)) => epoch,
                        Ok(None) => continue,
                        Err(error) => {
                            eprintln!("Persistent DAG worker could not read recovery lease epoch for {dispatch_id}: {error}");
                            continue;
                        }
                    },
                    Err(error) => {
                        eprintln!("Persistent DAG worker could not acquire epoch connection for {dispatch_id}: {error}");
                        continue;
                    }
                };
                let run_id: String = match acquire_scheduler_connection(worker_db.clone()).await {
                    Ok(mut connection) => match sqlx::query_scalar::<_,String>(
                        "SELECT agent_run_id FROM agent_task_dispatches WHERE id=? AND agent_run_id IS NOT NULL AND lease_owner=? AND lease_epoch=? AND status='claimed'"
                    ).bind(dispatch_id.clone()).bind(recovery_lease_owner.clone()).bind(recovery_epoch)
                     .fetch_optional(&mut *connection).await {
                    Ok(Some(run_id)) => run_id,
                    Ok(None) => {
                        let reset_now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs() as i64;
                        let reset = state.agent_writer.execute(
                            "dag-worker-reset-missing-run",
                            vec![crate::sqlite_writer::WriteStatement::new(
                                "UPDATE agent_task_dispatches SET status='failed',lease_expires_at_unix=?,updated_at_unix=?,
                                 retry_after_unix=? + MIN(900,30 * (1 << MIN(MAX(attempt - 1,0),5)))
                                 WHERE id=? AND lease_owner=? AND lease_epoch=? AND status='claimed' AND lease_expires_at_unix>=?",
                                vec![
                                    crate::sqlite_writer::SqliteValue::Integer(reset_now),
                                    crate::sqlite_writer::SqliteValue::Integer(reset_now),
                                    crate::sqlite_writer::SqliteValue::Integer(reset_now),
                                    crate::sqlite_writer::SqliteValue::Text(dispatch_id.clone()),
                                    crate::sqlite_writer::SqliteValue::Text(recovery_lease_owner.clone()),
                                    crate::sqlite_writer::SqliteValue::Integer(recovery_epoch),
                                    crate::sqlite_writer::SqliteValue::Integer(reset_now),
                                ],
                            )],
                        ).await;
                        if let Err(error) = reset {
                            eprintln!("Persistent DAG worker could not reset dispatch {dispatch_id} without a resumable run: {error}");
                        }
                        continue;
                    }
                    Err(error) => {
                        // A database read failure is not evidence that the Agent Run
                        // is missing. Keep the recovery lease fenced and let a later
                        // scheduler tick retry the read instead of consuming an attempt.
                        eprintln!("Persistent DAG worker could not read Agent Run for recovery dispatch {dispatch_id}: {error}");
                        continue;
                    },
                },
                    Err(error) => {
                        eprintln!("Persistent DAG worker could not acquire run lookup connection for {dispatch_id}: {error}");
                        continue;
                    }
                };
                // Recovery resumes can be just as long-running as first attempts.
                // Keep the fenced lease alive while the persisted Agent Run continues,
                // otherwise another worker could reclaim it after the fixed two-hour TTL.
                let heartbeat_state = state.clone();
                let heartbeat_dispatch = dispatch_id.clone();
                let heartbeat_project = project_id.clone();
                let heartbeat_owner = recovery_lease_owner.clone();
                let heartbeat_epoch = recovery_epoch;
                let (lease_lost_tx, lease_lost_rx) = tokio::sync::oneshot::channel::<()>();
                let heartbeat = tokio::spawn(async move {
                    let mut lease_lost_tx = Some(lease_lost_tx);
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                        let now = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs() as i64;
                        let renewed_until = now.saturating_add(2 * 60 * 60);
                        match renew_dispatch_lease_queued(
                            &heartbeat_state.agent_writer,
                            heartbeat_dispatch.clone(),
                            heartbeat_project.clone(),
                            heartbeat_owner.clone(),
                            heartbeat_epoch,
                            now,
                            renewed_until,
                        )
                        .await
                        {
                            Ok(true) => {}
                            Ok(false) => {
                                if let Some(sender) = lease_lost_tx.take() {
                                    let _ = sender.send(());
                                }
                                break;
                            }
                            Err(error) => {
                                eprintln!(
                                    "Persistent DAG recovery lease renewal failed for {heartbeat_dispatch}: {error}"
                                );
                                if let Some(sender) = lease_lost_tx.take() {
                                    let _ = sender.send(());
                                }
                                break;
                            }
                        }
                    }
                });
                let resume_future = crate::agent_execution::resume_run_impl(
                    state.clone(),
                    project_id.clone(),
                    run_id,
                    false,
                    Some(recovery_lease_owner.clone()),
                );
                assert_send_future(&resume_future);
                let resume_result = cancel_on_lease_loss(resume_future, lease_lost_rx).await;
                heartbeat.abort();
                let Some(resume_result) = resume_result else {
                    eprintln!(
                        "Persistent DAG recovery stopped because dispatch lease was lost: {dispatch_id}"
                    );
                    continue;
                };
                if let Err((status, Json(error))) = resume_result {
                    let now = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs() as i64;
                    let command = RecoveryFailureCommand {
                        dispatch_id: dispatch_id.clone(),
                        project_id: project_id.clone(),
                        lease_owner: recovery_lease_owner.clone(),
                        lease_epoch: recovery_epoch,
                        failed_at_unix: now,
                    };
                    let task = dag_writer_task("studio_workflow.recovery_failure", 30_000);
                    let failed = match state
                        .agent_writer
                        .submit_studio_recovery_failure_task(&task, command)
                        .await
                    {
                        Ok(ticket) => match ticket.wait().await {
                            Ok(result) => result
                                .returned_text
                                .as_deref()
                                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                                .and_then(|value| value.get("updated").and_then(Value::as_bool))
                                .unwrap_or(false),
                            Err(error) => {
                                eprintln!("Persistent DAG recovery failure Writer task failed for {dispatch_id}: {error}");
                                false
                            }
                        },
                        Err(error) => {
                            eprintln!("Persistent DAG recovery failure could not be submitted for {dispatch_id}: {error}");
                            false
                        }
                    };
                    if !failed {
                        eprintln!(
                            "Persistent DAG resume failure was not applied because dispatch {dispatch_id} no longer has the recovery lease"
                        );
                    }
                    eprintln!(
                        "Persistent DAG worker could not resume dispatch {}: HTTP {}: {}",
                        dispatch_id,
                        status.as_u16(),
                        error
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error")
                    );
                }
            }
        }
    });
}

pub async fn get_dag_scheduler_status(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let row = sqlx::query(
        "SELECT enabled,max_parallelism,worker_id,updated_at_unix
         FROM agent_project_dag_schedulers WHERE project_id=?",
    )
    .bind(project_id.clone())
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let active_dispatches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_task_dispatches
         WHERE project_id=? AND status IN ('claimed','running')
           AND lease_expires_at_unix>=? AND lease_expires_at_unix<9223372036854775807",
    )
    .bind(project_id.clone())
    .bind(now_unix)
    .fetch_one(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let global_active_dispatches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_task_dispatches
         WHERE status IN ('claimed','running')
           AND lease_expires_at_unix>=? AND lease_expires_at_unix<9223372036854775807",
    )
    .bind(now_unix)
    .fetch_one(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let planned_tasks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM project_tasks WHERE project_id=? AND status='planned'",
    )
    .bind(project_id.clone())
    .fetch_one(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(json!({
        "project_id":project_id,
        "enabled":row.as_ref().is_some_and(|row|row.get::<i64,_>("enabled")==1),
        "max_parallelism":GLOBAL_MAX_PARALLEL_AGENT_TASKS,
        "configured_max_parallelism":row.as_ref().map(|row|row.get::<i64,_>("max_parallelism")).unwrap_or(1),
        "worker_id":row.as_ref().map(|row|row.get::<String,_>("worker_id")).unwrap_or_default(),
        "updated_at_unix":row.as_ref().map(|row|row.get::<i64,_>("updated_at_unix")),
        "active_dispatches":active_dispatches,
        "global_active_dispatches":global_active_dispatches,
        "planned_tasks":planned_tasks
    })))
}

pub async fn stop_dag_scheduler(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.write", "project").await?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let updated = state
        .agent_writer
        .execute(
            "studio_workflow.stop_dag_scheduler",
            vec![crate::sqlite_writer::WriteStatement::new(
                "UPDATE agent_project_dag_schedulers SET enabled=0,updated_at_unix=?
                 WHERE project_id=?",
                vec![
                    crate::sqlite_writer::SqliteValue::Integer(now),
                    crate::sqlite_writer::SqliteValue::Text(project_id.clone()),
                ],
            )],
        )
        .await
        .map_err(|error| api_error(StatusCode::SERVICE_UNAVAILABLE, error))?;
    let active_dispatches: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agent_task_dispatches
         WHERE project_id=? AND status IN ('claimed','running')",
    )
    .bind(project_id.clone())
    .fetch_one(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    Ok(Json(json!({
        "project_id":project_id,
        "enabled":false,
        "stopped":updated.rows_affected > 0,
        "active_dispatches_continue":active_dispatches,
        "message":"No new tasks will be dispatched. Already running Agent Runs are not cancelled."
    })))
}

pub async fn next_step(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;
    let pool = &state
        .postgres
        .as_ref()
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "PostgreSQL Agent repository is required"))?
        .agent;
    let project = sqlx::query("SELECT name,root_path FROM agent.projects WHERE id=$1")
        .bind(&project_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Project not found"))?;
    let name: String = project.try_get("name")
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let root_path: Option<String> = project.try_get("root_path")
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let tasks = load_task_records_postgres(pool, &project_id)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let task_analysis = analyze_tasks(&tasks);
    let scan_summary = load_latest_scan_postgres(pool, &project_id)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    let next = recommend_next(root_path.as_deref(), scan_summary.as_ref(), &task_analysis);
    let mut response = task_analysis;
    let object = response.as_object_mut().expect("task analysis returns an object");
    object.insert("project_id".to_string(), json!(project_id));
    object.insert("project_name".to_string(), json!(name));
    object.insert("profile".to_string(), json!("standard"));
    object.insert(
        "roadmap_phase_policy".to_string(),
        json!("Existing CRAI Phase 0-18 numbering is unchanged."),
    );
    let selected_task = next.get("task").filter(|value| value.is_object()).cloned();
    let work_package = build_work_package(&project_id, &name, selected_task.as_ref());
    object.insert("next".to_string(), next);
    object.insert("latest_scan".to_string(), scan_summary.unwrap_or(Value::Null));
    object.insert("task_lifecycle".to_string(), task_lifecycle_catalog());
    object.insert("work_package".to_string(), work_package);
    object.insert("workflow_stages".to_string(), json!(STAGES));
    object.insert("limitations".to_string(), json!([
        "This recommendation uses project connection, scan coverage and task status/dependencies; it does not evaluate game design quality.",
        "Task completion does not prove runtime correctness; verification evidence must still be reviewed.",
        "The endpoint recommends a next action only. It does not execute commands or modify files."
    ]));
    Ok(Json(response))
}

fn api_error(status: StatusCode, message: impl ToString) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message.to_string()})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn dispatch_lease_loss_drops_the_in_flight_operation_future() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct DropFlag(Arc<AtomicBool>);

        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let dropped = Arc::new(AtomicBool::new(false));
        let future_dropped = dropped.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let operation = async move {
            let _drop_flag = DropFlag(future_dropped);
            let _ = started_tx.send(());
            std::future::pending::<()>().await;
        };
        let (lease_lost_tx, lease_lost_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(cancel_on_lease_loss(operation, lease_lost_rx));
        started_rx.await.unwrap();
        lease_lost_tx.send(()).unwrap();

        assert_eq!(task.await.unwrap(), None);
        assert!(dropped.load(Ordering::SeqCst));
    }

    fn task(id: &str, status: &str, depends_on: &[&str], priority: i64) -> TaskRecord {
        TaskRecord {
            id: id.to_string(),
            title: format!("Task {id}"),
            status: status.to_string(),
            details: json!({"depends_on":depends_on,"priority":priority}),
            details_parse_error: false,
        }
    }

    #[tokio::test]
    async fn dispatch_failure_rolls_back_when_project_task_transition_affects_no_row() {
        use sqlx::sqlite::SqlitePoolOptions;

        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                lease_expires_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL
             );
             CREATE TABLE project_tasks(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
             );
             INSERT INTO agent_task_dispatches VALUES
                ('dispatch-1','project-1','running','worker-1',3,500,10);
             INSERT INTO project_tasks(id,project_id,status)
                VALUES('task-1','project-1','completed');",
        )
        .execute(&db)
        .await
        .unwrap();

        let mut tx = db.begin().await.unwrap();
        let dispatch_update = sqlx::query(
            "UPDATE agent_task_dispatches SET status='failed',updated_at_unix=100
             WHERE id='dispatch-1' AND project_id='project-1'
               AND lease_owner='worker-1' AND lease_epoch=3
               AND status='running' AND lease_expires_at_unix>=100",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        assert_eq!(dispatch_update.rows_affected(), 1);
        assert!(
            !mark_project_task_failed_in_transaction(&mut tx, "project-1", "task-1")
                .await
                .unwrap()
        );
        tx.rollback().await.unwrap();

        let dispatch_status: String =
            sqlx::query_scalar("SELECT status FROM agent_task_dispatches WHERE id='dispatch-1'")
                .fetch_one(&db)
                .await
                .unwrap();
        let task_status: String =
            sqlx::query_scalar("SELECT status FROM project_tasks WHERE id='task-1'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(dispatch_status, "running");
        assert_eq!(task_status, "completed");
    }

    #[tokio::test]
    async fn dispatch_failure_rolls_back_when_project_task_update_is_rejected() {
        use sqlx::sqlite::SqlitePoolOptions;

        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                lease_expires_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL
             );
             CREATE TABLE project_tasks(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
             );
             INSERT INTO agent_task_dispatches VALUES
                ('dispatch-1','project-1','running','worker-1',3,500,10);
             INSERT INTO project_tasks(id,project_id,status)
                VALUES('task-1','project-1','in_progress');
             CREATE TRIGGER reject_task_failure BEFORE UPDATE ON project_tasks
             BEGIN SELECT RAISE(ABORT,'task store unavailable'); END;",
        )
        .execute(&db)
        .await
        .unwrap();

        let mut tx = db.begin().await.unwrap();
        let dispatch_update = sqlx::query(
            "UPDATE agent_task_dispatches SET status='failed',updated_at_unix=100
             WHERE id='dispatch-1' AND project_id='project-1'
               AND lease_owner='worker-1' AND lease_epoch=3
               AND status='running' AND lease_expires_at_unix>=100",
        )
        .execute(&mut *tx)
        .await
        .unwrap();
        assert_eq!(dispatch_update.rows_affected(), 1);
        assert!(
            mark_project_task_failed_in_transaction(&mut tx, "project-1", "task-1")
                .await
                .is_err()
        );
        tx.rollback().await.unwrap();

        let dispatch_status: String =
            sqlx::query_scalar("SELECT status FROM agent_task_dispatches WHERE id='dispatch-1'")
                .fetch_one(&db)
                .await
                .unwrap();
        let task_status: String =
            sqlx::query_scalar("SELECT status FROM project_tasks WHERE id='task-1'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(dispatch_status, "running");
        assert_eq!(task_status, "in_progress");
    }

    #[tokio::test]
    async fn dispatch_lease_renewal_is_fenced_and_never_shortens_a_lease() {
        use sqlx::sqlite::SqlitePoolOptions;

        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                lease_expires_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL
             );
             INSERT INTO agent_task_dispatches VALUES
                ('valid','p','running','owner-a',7,500,10),
                ('stale-owner','p','running','owner-b',7,500,10),
                ('stale-epoch','p','running','owner-a',8,500,10),
                ('expired','p','running','owner-a',7,99,10),
                ('terminal','p','completed','owner-a',7,500,10),
                ('longer','p','running','owner-a',7,9000,10);",
        )
        .execute(&db)
        .await
        .unwrap();

        assert!(renew_dispatch_lease(
            db.clone(),
            "valid".to_owned(),
            "p".to_owned(),
            "owner-a".to_owned(),
            7,
            100,
            300,
        )
        .await
        .unwrap());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT lease_expires_at_unix FROM agent_task_dispatches WHERE id='valid'",
            )
            .fetch_one(&db)
            .await
            .unwrap(),
            500,
            "renewal must never shorten an existing lease"
        );
        assert!(!renew_dispatch_lease(
            db.clone(),
            "stale-owner".to_owned(),
            "p".to_owned(),
            "owner-a".to_owned(),
            7,
            100,
            300,
        )
        .await
        .unwrap());
        assert!(!renew_dispatch_lease(
            db.clone(),
            "stale-epoch".to_owned(),
            "p".to_owned(),
            "owner-a".to_owned(),
            7,
            100,
            300,
        )
        .await
        .unwrap());
        assert!(!renew_dispatch_lease(
            db.clone(),
            "expired".to_owned(),
            "p".to_owned(),
            "owner-a".to_owned(),
            7,
            100,
            300,
        )
        .await
        .unwrap());
        assert!(!renew_dispatch_lease(
            db.clone(),
            "terminal".to_owned(),
            "p".to_owned(),
            "owner-a".to_owned(),
            7,
            100,
            300,
        )
        .await
        .unwrap());
        assert!(renew_dispatch_lease(
            db.clone(),
            "longer".to_owned(),
            "p".to_owned(),
            "owner-a".to_owned(),
            7,
            100,
            300,
        )
        .await
        .unwrap());
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT lease_expires_at_unix FROM agent_task_dispatches WHERE id='longer'",
            )
            .fetch_one(&db)
            .await
            .unwrap(),
            9000
        );
    }

    #[test]
    fn scheduler_distinguishes_cycle_members_from_downstream_blocked_tasks() {
        let tasks = vec![
            task("a", "planned", &["b"], 3),
            task("b", "planned", &["a"], 3),
            task("c", "planned", &["b"], 3),
            task("d", "planned", &["c"], 3),
            task("independent", "planned", &[], 3),
        ];
        let dag = build_agent_task_dag(&tasks);
        assert_eq!(dag["deadlock_task_ids"], json!(["a", "b"]));
        assert_eq!(dag["deadlock_dependent_task_ids"], json!(["c", "d"]));
        assert!(dag["immediately_runnable_parallel_group"]
            .as_array()
            .unwrap()
            .iter()
            .any(|task| task["task_id"] == "independent"));
    }

    #[test]
    fn scheduler_cycle_detection_handles_deep_dependency_graphs_iteratively() {
        let count = 10_000usize;
        let tasks = (0..count)
            .map(|index| {
                let id = format!("task-{index}");
                let next = if index + 1 == count {
                    "task-0".to_string()
                } else {
                    format!("task-{}", index + 1)
                };
                TaskRecord {
                    id,
                    title: format!("Task {index}"),
                    status: "planned".to_string(),
                    details: json!({"depends_on":[next]}),
                    details_parse_error: false,
                }
            })
            .collect::<Vec<_>>();
        let residual_ids = tasks.iter().map(|item| item.id.clone()).collect();
        let cycles = scheduler_cycle_members(&tasks, &residual_ids);
        assert_eq!(cycles.len(), count);
    }

    #[test]
    fn scheduler_orders_ready_tasks_by_priority_and_unlock_impact() {
        let tasks = vec![
            task("low", "planned", &[], 1),
            task("high", "planned", &[], 5),
            task("dependent-high", "planned", &["high"], 3),
            task("dependent-low", "planned", &["low"], 3),
        ];
        let dag = build_agent_task_dag(&tasks);
        let ready = dag["immediately_runnable_parallel_group"]
            .as_array()
            .unwrap();
        assert_eq!(ready[0]["task_id"], "high");
        assert_eq!(ready[0]["priority"], 5);
        assert_eq!(ready[0]["unlock_impact"], 1);
        assert_eq!(ready[1]["task_id"], "low");
    }

    #[test]
    fn scheduler_reports_cycle_members_and_downstream_dependents() {
        let dag = build_agent_task_dag(&[
            task("a", "planned", &["b"], 3),
            task("b", "planned", &["a"], 3),
            task("downstream", "planned", &["a"], 5),
            task("independent", "planned", &[], 3),
        ]);
        let blocked = dag["cycle_or_cycle_dependent_task_ids"].as_array().unwrap();
        assert_eq!(blocked.len(), 3);
        assert!(blocked.iter().any(|id| id == "a"));
        assert!(blocked.iter().any(|id| id == "b"));
        assert!(blocked.iter().any(|id| id == "downstream"));
        assert_eq!(
            dag["immediately_runnable_parallel_group"][0]["task_id"],
            "independent"
        );
    }

    #[tokio::test]
    async fn scheduler_recovery_claim_enforces_capacity_inside_the_atomic_update() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_project_dag_schedulers(project_id TEXT PRIMARY KEY,enabled INTEGER NOT NULL);
             CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                attempt INTEGER NOT NULL,agent_run_id TEXT,lease_owner TEXT,
                lease_expires_at_unix INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL,
                retry_after_unix INTEGER NOT NULL
             );
             INSERT INTO agent_project_dag_schedulers VALUES('p',1);
             INSERT INTO agent_task_dispatches VALUES
                ('active','p','running',1,'live','owner-a',500,100,0),
                ('recover-a','p','failed',1,'run-a','owner-old',0,90,0),
                ('recover-b','p','failed',1,'run-b','owner-old',0,90,0);"
        ).execute(&db).await.unwrap();

        let claim_sql = "UPDATE agent_task_dispatches
            SET status='claimed',attempt=attempt+1,lease_owner=?,lease_expires_at_unix=?,updated_at_unix=?
            WHERE id=? AND status='failed' AND attempt=? AND agent_run_id IS NOT NULL
              AND retry_after_unix<=?
              AND EXISTS (SELECT 1 FROM agent_project_dag_schedulers WHERE project_id=? AND enabled=1)
              AND (
                SELECT COUNT(*) FROM agent_task_dispatches AS active
                WHERE active.project_id=agent_task_dispatches.project_id
                  AND active.status IN ('claimed','running')
                  AND active.lease_expires_at_unix>=?
                  AND active.lease_expires_at_unix<9223372036854775807
              ) < ?";
        let blocked = sqlx::query(claim_sql)
            .bind("owner-b")
            .bind(500i64)
            .bind(300i64)
            .bind("recover-a")
            .bind(1i64)
            .bind(300i64)
            .bind("p")
            .bind(300i64)
            .bind(1i64)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            blocked.rows_affected(),
            0,
            "an existing active lease consumes the only slot"
        );

        sqlx::query("UPDATE agent_task_dispatches SET status='completed' WHERE id='active'")
            .execute(&db)
            .await
            .unwrap();
        let first = sqlx::query(claim_sql)
            .bind("owner-a")
            .bind(500i64)
            .bind(300i64)
            .bind("recover-a")
            .bind(1i64)
            .bind(300i64)
            .bind("p")
            .bind(300i64)
            .bind(1i64)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(first.rows_affected(), 1);
        let second = sqlx::query(claim_sql)
            .bind("owner-b")
            .bind(500i64)
            .bind(300i64)
            .bind("recover-b")
            .bind(1i64)
            .bind(300i64)
            .bind("p")
            .bind(300i64)
            .bind(1i64)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            second.rows_affected(),
            0,
            "the first recovery claim atomically consumes the slot"
        );
        db.close().await;
    }

    #[test]
    fn scheduler_retry_backoff_grows_exponentially_and_caps_at_fifteen_minutes() {
        assert_eq!(scheduler_retry_backoff_seconds(i64::MIN), 30);
        assert_eq!(scheduler_retry_backoff_seconds(0), 30);
        assert_eq!(scheduler_retry_backoff_seconds(1), 30);
        assert_eq!(scheduler_retry_backoff_seconds(2), 60);
        assert_eq!(scheduler_retry_backoff_seconds(3), 120);
        assert_eq!(scheduler_retry_backoff_seconds(4), 240);
        assert_eq!(scheduler_retry_backoff_seconds(5), 480);
        assert_eq!(scheduler_retry_backoff_seconds(6), 900);
        assert_eq!(scheduler_retry_backoff_seconds(99), 900);
        assert_eq!(scheduler_retry_backoff_seconds(i64::MAX), 900);
    }

    #[test]
    fn scheduler_capacity_enforces_one_global_agent_task() {
        assert_eq!(scheduler_available_capacity(3, 0), 1);
        assert_eq!(scheduler_available_capacity(4, 1), 0);
        assert_eq!(scheduler_available_capacity(4, 2), 0);
        assert_eq!(scheduler_available_capacity(2, 9), 0);
        assert_eq!(scheduler_available_capacity(4, i64::MAX), 0);
        assert_eq!(scheduler_available_capacity(4, -1), 1);
    }

    #[tokio::test]
    async fn scheduler_capacity_counts_live_leases_across_projects_and_excludes_approval_waits() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                project_id TEXT NOT NULL,status TEXT NOT NULL,lease_expires_at_unix INTEGER NOT NULL
             );
             INSERT INTO agent_task_dispatches VALUES
                ('p','claimed',200),
                ('p','running',250),
                ('p','running',9223372036854775807),
                ('p','running',99),
                ('p','claimed',9223372036854775807),
                ('other-project','claimed',300);",
        )
        .execute(&db)
        .await
        .unwrap();
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_task_dispatches
             WHERE status IN ('claimed','running')
               AND lease_expires_at_unix>=150
               AND lease_expires_at_unix<9223372036854775807",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(
            active, 3,
            "active work in another project occupies the global slot"
        );
        assert_eq!(scheduler_available_capacity(4, active), 0);
        db.close().await;
    }

    #[tokio::test]
    async fn scheduler_capacity_does_not_count_retry_backoff_as_active_execution() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                project_id TEXT,status TEXT,lease_expires_at_unix INTEGER,
                agent_run_id TEXT,attempt INTEGER,retry_after_unix INTEGER
             );
             INSERT INTO agent_task_dispatches VALUES
                ('p','running',200,'live-run',1,0),
                ('p','failed',0,'recover-1',1,0),
                ('p','failed',0,'recover-2',2,0),
                ('p','failed',0,'backoff-run',1,500),
                ('p','failed',0,'exhausted-run',7,0),
                ('p','running',9223372036854775807,'approval-wait',1,0);",
        )
        .execute(&db)
        .await
        .unwrap();
        let active: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_task_dispatches
             WHERE status IN ('claimed','running')
               AND lease_expires_at_unix>=100
               AND lease_expires_at_unix<9223372036854775807",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(active, 1, "only the live dispatch occupies the global slot");
        assert_eq!(scheduler_available_capacity(4, active), 0);
        db.close().await;
    }

    #[tokio::test]
    async fn active_dispatch_constraint_prevents_duplicate_task_claims() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,task_id TEXT NOT NULL,status TEXT NOT NULL
             );
             CREATE UNIQUE INDEX idx_active_task ON agent_task_dispatches(task_id)
             WHERE status IN ('claimed','running');",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_task_dispatches(id,task_id,status) VALUES('first','task-1','claimed')")
            .execute(&db).await.unwrap();
        let duplicate=sqlx::query(
            "INSERT INTO agent_task_dispatches(id,task_id,status) VALUES('second','task-1','claimed')"
        ).execute(&db).await;
        assert!(duplicate.is_err());
        sqlx::query("UPDATE agent_task_dispatches SET status='failed' WHERE id='first'")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO agent_task_dispatches(id,task_id,status) VALUES('second','task-1','claimed')")
            .execute(&db).await.unwrap();
        db.close().await;
    }

    #[tokio::test]
    async fn failed_dispatch_recovery_claim_is_compare_and_swap() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,status TEXT NOT NULL,attempt INTEGER NOT NULL,
                lease_owner TEXT NOT NULL,retry_after_unix INTEGER NOT NULL
             )",
        )
        .execute(&db)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_task_dispatches VALUES('d1','failed',1,'old-owner',0)")
            .execute(&db)
            .await
            .unwrap();
        let first=sqlx::query(
            "UPDATE agent_task_dispatches SET status='claimed',attempt=attempt+1,lease_owner='worker-a'
             WHERE id='d1' AND status='failed' AND attempt=1 AND retry_after_unix<=100"
        ).execute(&db).await.unwrap();
        let second=sqlx::query(
            "UPDATE agent_task_dispatches SET status='claimed',attempt=attempt+1,lease_owner='worker-b'
             WHERE id='d1' AND status='failed' AND attempt=1 AND retry_after_unix<=100"
        ).execute(&db).await.unwrap();
        assert_eq!(first.rows_affected(), 1);
        assert_eq!(second.rows_affected(), 0);
        let owner: String =
            sqlx::query_scalar("SELECT lease_owner FROM agent_task_dispatches WHERE id='d1'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(owner, "worker-a");
        db.close().await;
    }

    #[tokio::test]
    async fn failed_dispatch_recovery_claim_has_one_winner_across_independent_pools() {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::time::Duration;

        let path = std::env::temp_dir().join(format!(
            "crai-dag-recovery-contention-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let first_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        let second_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();

        sqlx::query(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,status TEXT NOT NULL,attempt INTEGER NOT NULL,
                agent_run_id TEXT,lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                retry_after_unix INTEGER NOT NULL
            )",
        )
        .execute(&first_pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_task_dispatches
             VALUES('dispatch-1','failed',2,'run-1','old-owner',7,0)",
        )
        .execute(&first_pool)
        .await
        .unwrap();

        async fn recover(pool: sqlx::SqlitePool, owner: &'static str) -> Result<u64, sqlx::Error> {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let result = sqlx::query(
                "UPDATE agent_task_dispatches
                 SET status='claimed',attempt=attempt+1,lease_owner=?,lease_epoch=lease_epoch+1
                 WHERE id='dispatch-1' AND status='failed' AND attempt=2
                   AND agent_run_id IS NOT NULL AND retry_after_unix<=100",
            )
            .bind(owner)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(result.rows_affected())
        }

        let (first, second) = tokio::join!(
            recover(first_pool.clone(), "worker-a"),
            recover(second_pool.clone(), "worker-b")
        );
        assert_eq!(first.unwrap() + second.unwrap(), 1);

        let row = sqlx::query(
            "SELECT status,attempt,lease_owner,lease_epoch FROM agent_task_dispatches WHERE id='dispatch-1'",
        )
        .fetch_one(&first_pool)
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>("status"), "claimed");
        assert_eq!(row.get::<i64, _>("attempt"), 3);
        assert_eq!(row.get::<i64, _>("lease_epoch"), 8);
        assert!(matches!(
            row.get::<String, _>("lease_owner").as_str(),
            "worker-a" | "worker-b"
        ));

        first_pool.close().await;
        second_pool.close().await;
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn injected_recovery_claim_write_failure_preserves_failed_dispatch_state() {
        use sqlx::sqlite::SqlitePoolOptions;

        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,status TEXT NOT NULL,attempt INTEGER NOT NULL,
                agent_run_id TEXT,lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                retry_after_unix INTEGER NOT NULL
            );
            INSERT INTO agent_task_dispatches
            VALUES('dispatch-1','failed',2,'run-1','old-owner',7,0);
            CREATE TRIGGER reject_recovery_claim
            BEFORE UPDATE ON agent_task_dispatches
            WHEN NEW.status='claimed'
            BEGIN SELECT RAISE(ABORT,'injected recovery write failure'); END;",
        )
        .execute(&db)
        .await
        .unwrap();

        let mut transaction = db.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let result = sqlx::query(
            "UPDATE agent_task_dispatches
             SET status='claimed',attempt=attempt+1,lease_owner='worker-new',
                 lease_epoch=lease_epoch+1
             WHERE id='dispatch-1' AND status='failed' AND attempt=2
               AND agent_run_id IS NOT NULL AND retry_after_unix<=100",
        )
        .execute(&mut *transaction)
        .await;
        assert!(result.is_err());
        transaction.rollback().await.unwrap();

        let row = sqlx::query(
            "SELECT status,attempt,lease_owner,lease_epoch FROM agent_task_dispatches WHERE id='dispatch-1'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>("status"), "failed");
        assert_eq!(row.get::<i64, _>("attempt"), 2);
        assert_eq!(row.get::<String, _>("lease_owner"), "old-owner");
        assert_eq!(row.get::<i64, _>("lease_epoch"), 7);
        db.close().await;
    }

    #[tokio::test]
    async fn dispatch_attempt_history_is_scoped_to_its_project() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                project_id TEXT NOT NULL, task_id TEXT NOT NULL, attempt INTEGER NOT NULL
             );
             INSERT INTO agent_task_dispatches VALUES
                ('project-a','shared-task-id',2),
                ('project-a','shared-task-id',3),
                ('project-b','shared-task-id',9);",
        )
        .execute(&db)
        .await
        .unwrap();

        let prior_attempt: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(attempt),0) FROM agent_task_dispatches
             WHERE project_id=? AND task_id=?",
        )
        .bind("project-a")
        .bind("shared-task-id")
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(
            prior_attempt, 3,
            "another project's dispatch history must not inflate this task's retry attempt"
        );
        db.close().await;
    }

    #[tokio::test]
    async fn dispatch_lease_renewal_only_extends_live_claims() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, status TEXT NOT NULL,
                lease_owner TEXT NOT NULL, lease_epoch INTEGER NOT NULL,
                lease_expires_at_unix INTEGER NOT NULL, updated_at_unix INTEGER NOT NULL
            );
             INSERT INTO agent_task_dispatches VALUES
                ('live','p1','running','worker-a',1,200,100),
                ('expired','p1','running','worker-a',1,99,90),
                ('paused','p1','running','worker-a',1,9223372036854775807,100),
                ('stolen','p1','running','worker-b',2,200,100);",
        )
        .execute(&db)
        .await
        .unwrap();

        assert!(renew_dispatch_lease(
            db.clone(),
            "live".to_owned(),
            "p1".to_owned(),
            "worker-a".to_owned(),
            1,
            150,
            900,
        )
        .await
        .unwrap());
        assert!(!renew_dispatch_lease(
            db.clone(),
            "expired".to_owned(),
            "p1".to_owned(),
            "worker-a".to_owned(),
            1,
            150,
            900,
        )
        .await
        .unwrap());
        assert!(!renew_dispatch_lease(
            db.clone(),
            "paused".to_owned(),
            "p1".to_owned(),
            "worker-a".to_owned(),
            1,
            150,
            900,
        )
        .await
        .unwrap());
        assert!(!renew_dispatch_lease(
            db.clone(),
            "stolen".to_owned(),
            "p1".to_owned(),
            "worker-a".to_owned(),
            1,
            150,
            900,
        )
        .await
        .unwrap());
        let renewed_until: i64 = sqlx::query_scalar(
            "SELECT lease_expires_at_unix FROM agent_task_dispatches WHERE id='live'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(renewed_until, 900);
        db.close().await;
    }

    #[tokio::test]
    async fn catalog_preserves_roadmap_and_conservative_gate_states() {
        let Json(value) = catalog().await;
        assert_eq!(value["roadmap"], "CRAI Phase 0-18 remains unchanged");
        assert_eq!(
            value["task_lifecycle"]["statuses"]
                .as_array()
                .unwrap()
                .len(),
            9
        );
        assert_eq!(
            value["task_lifecycle"]["transitions"]["planned"][0],
            "in_progress"
        );
        assert_eq!(
            value["task_lifecycle"]["transitions"]["completed"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert_eq!(value["gate_verdicts"].as_array().unwrap().len(), 4);
        assert!(value["gate_verdicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "not_assessed"));
    }

    #[tokio::test]
    async fn agent_context_uses_real_scan_and_task_sqlite_schema() {
        use sqlx::sqlite::SqlitePoolOptions;

        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();

        sqlx::query(
            "CREATE TABLE workspace_scan_runs (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                scanned_at_unix INTEGER NOT NULL,
                total_files INTEGER NOT NULL,
                total_bytes INTEGER NOT NULL,
                scan_errors INTEGER NOT NULL,
                truncated INTEGER NOT NULL
            )",
        )
        .execute(&db)
        .await
        .unwrap();

        sqlx::query(
            "CREATE TABLE project_tasks (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL,
                title TEXT NOT NULL,
                status TEXT NOT NULL,
                details_json TEXT,
                updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            )",
        )
        .execute(&db)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO workspace_scan_runs
             (id, project_id, scanned_at_unix, total_files, total_bytes, scan_errors, truncated)
             VALUES ('scan-1', 'project-1', 100, 12, 4096, 0, 0)",
        )
        .execute(&db)
        .await
        .unwrap();

        sqlx::query(
            "INSERT INTO project_tasks (id, project_id, title, status, details_json)
             VALUES ('task-1', 'project-1', 'Implement save system', 'planned',
                     '{\"goal\":\"Persist player progress\",\"acceptance_criteria\":[\"Save survives restart\"],\"priority\":2}')"
        ).execute(&db).await.unwrap();

        let context = build_agent_work_context(
            db.clone(),
            "project-1".to_string(),
            "Example Game".to_string(),
            Some("/project".to_string()),
        )
        .await
        .unwrap();

        assert_eq!(context["next"]["action"], "start_ready_task");
        assert_eq!(context["work_package"]["task"]["id"], "task-1");
        assert_eq!(context["work_package"]["intent"], "Persist player progress");
        assert_eq!(
            context["work_package"]["acceptance_criteria"][0],
            "Save survives restart"
        );
        assert_eq!(context["execution_queue"][0]["id"], "task-1");
        assert_eq!(
            context["agent_task_dag"]["mode"],
            "lease_based_single_flight_execution"
        );
        assert_eq!(
            context["agent_task_dag"]["immediately_runnable_parallel_group"][0]["task_id"],
            "task-1"
        );
        assert_eq!(context["latest_scan"]["coverage_status"], "complete");
    }

    #[test]
    fn work_package_bounds_large_task_context_fields() {
        let task = json!({
            "id":"large",
            "title":"Large task",
            "details":{"acceptance_criteria":"x".repeat(5000)}
        });
        let package = build_work_package("p", "Project", Some(&task));
        assert_eq!(package["acceptance_criteria"]["omitted"], true);
        assert_eq!(
            package["acceptance_criteria"]["reason"],
            "field_exceeds_work_package_limit"
        );
    }

    #[test]
    fn work_package_contains_task_intent_and_supervised_execution_policy() {
        let task = json!({
            "id":"task-1",
            "title":"Implement save system",
            "details":{
                "goal":"Persist player progress",
                "acceptance_criteria":["Save survives restart","Corrupt save is rejected"],
                "constraints":["Do not add runtime dependencies"],
                "plan_steps":["Define format","Implement serializer"],
                "related_files":["src/save.rs"]
            }
        });
        let package = build_work_package("project-1", "Game", Some(&task));
        assert_eq!(package["intent"], "Persist player progress");
        assert_eq!(package["acceptance_criteria"][0], "Save survives restart");
        assert_eq!(package["related_files"][0], "src/save.rs");
        assert_eq!(package["execution_policy"]["approval_required"], true);
        assert_eq!(package["execution_policy"]["process_execution"], "disabled");
        assert!(build_work_package("project-1", "Game", None).is_null());
    }

    #[test]
    fn workflow_profiles_have_non_empty_required_checks() {
        assert!(PROFILES.iter().all(|profile| !profile.required.is_empty()));
        assert_eq!(
            PROFILES
                .iter()
                .map(|profile| profile.id)
                .collect::<Vec<_>>(),
            vec!["minimal", "standard", "full"]
        );
    }

    #[test]
    fn workflow_stage_order_is_stable() {
        assert_eq!(STAGES.first().unwrap().id, "discover");
        assert_eq!(STAGES.last().unwrap().id, "release");
        assert_eq!(STAGES.len(), 7);
    }

    #[test]
    fn task_analysis_respects_dependencies_priority_and_terminal_states() {
        let tasks = vec![
            task("a", "planned", &[], 4),
            task("b", "planned", &["a"], 1),
            task("c", "completed", &[], 1),
            task("d", "cancelled", &[], 1),
        ];
        let analysis = analyze_tasks(&tasks);
        assert_eq!(analysis["summary"]["ready_count"], 1);
        assert_eq!(analysis["summary"]["blocked_count"], 1);
        assert_eq!(analysis["summary"]["completed_count"], 1);
        assert_eq!(analysis["summary"]["cancelled_count"], 1);
        assert_eq!(analysis["ready_tasks"][0]["id"], "a");
        assert_eq!(analysis["blocked_tasks"][0]["blocked_by"][0], "a");
    }

    #[test]
    fn task_analysis_exposes_verification_and_failure_work() {
        let tasks = vec![
            task("implemented", "implemented", &[], 2),
            task("awaiting", "awaiting_user_verification", &[], 2),
            task("failed", "failed", &[], 2),
            task("blocked", "blocked", &[], 2),
            task("verified", "verified", &[], 2),
        ];
        let analysis = analyze_tasks(&tasks);
        assert_eq!(analysis["summary"]["implemented_count"], 1);
        assert_eq!(analysis["summary"]["awaiting_user_verification_count"], 1);
        assert_eq!(analysis["summary"]["failed_count"], 1);
        assert_eq!(analysis["attention_tasks"].as_array().unwrap().len(), 4);
        assert_eq!(analysis["summary"]["verified_count"], 1);
    }

    #[test]
    fn next_step_requires_project_scan_and_respects_scan_quality() {
        let tasks = analyze_tasks(&[]);
        assert_eq!(
            recommend_next(None, None, &tasks)["action"],
            "connect_project_directory"
        );
        assert_eq!(
            recommend_next(Some("/project"), None, &tasks)["action"],
            "scan_project"
        );
        let partial = json!({"scan_errors":1,"truncated":false});
        assert_eq!(
            recommend_next(Some("/project"), Some(&partial), &tasks)["action"],
            "review_incomplete_scan"
        );
    }

    #[test]
    fn verification_precedes_new_implementation_work() {
        let tasks = analyze_tasks(&[
            task("new", "planned", &[], 1),
            task("done-code", "implemented", &[], 3),
        ]);
        let scan = json!({"scan_errors":0,"truncated":false});
        assert_eq!(
            recommend_next(Some("/project"), Some(&scan), &tasks)["action"],
            "verify_implemented_tasks"
        );
    }

    #[test]
    fn unknown_dependencies_are_never_treated_as_satisfied() {
        let analysis = analyze_tasks(&[task("a", "planned", &["missing"], 3)]);
        assert_eq!(analysis["summary"]["ready_count"], 0);
        assert_eq!(analysis["summary"]["blocked_count"], 1);
    }
    #[test]
    fn all_nine_task_lifecycle_states_are_counted_without_loss() {
        let tasks = vec![
            task("planned", "planned", &[], 3),
            task("progress", "in_progress", &[], 3),
            task("blocked", "blocked", &[], 3),
            task("failed", "failed", &[], 3),
            task("implemented", "implemented", &[], 3),
            task("awaiting", "awaiting_user_verification", &[], 3),
            task("verified", "verified", &[], 3),
            task("completed", "completed", &[], 3),
            task("cancelled", "cancelled", &[], 3),
        ];
        let analysis = analyze_tasks(&tasks);
        assert_eq!(TASK_STATUSES.len(), 9);
        assert_eq!(analysis["summary"]["known_status_count"], 9);
        assert_eq!(analysis["summary"]["task_count"], 9);
        assert_eq!(analysis["summary"]["unknown_status_count"], 0);
        assert_eq!(analysis["summary"]["in_progress_count"], 1);
        assert_eq!(analysis["summary"]["blocked_status_count"], 1);
        assert_eq!(analysis["summary"]["verification_count"], 2);
    }

    #[test]
    fn blocked_count_includes_explicit_and_dependency_blocked_tasks() {
        let analysis = analyze_tasks(&[
            task("explicit", "blocked", &[], 2),
            task("waiting", "planned", &["missing"], 2),
        ]);
        assert_eq!(analysis["summary"]["blocked_count"], 2);
        assert_eq!(analysis["summary"]["blocked_status_count"], 1);
        assert_eq!(analysis["summary"]["dependency_blocked_count"], 1);
        assert_eq!(analysis["summary"]["attention_count"], 2);
    }

    #[test]
    fn unknown_task_status_is_visible_and_prevents_false_completion() {
        let analysis = analyze_tasks(&[task("future", "queued_for_review", &[], 3)]);
        assert_eq!(analysis["summary"]["unknown_status_count"], 1);
        assert_eq!(analysis["summary"]["known_status_count"], 0);
        assert_eq!(
            analysis["unknown_status_tasks"][0]["status"],
            "queued_for_review"
        );
        let scan = json!({"scan_errors":0,"truncated":false});
        assert_eq!(
            recommend_next(Some("/project"), Some(&scan), &analysis)["action"],
            "review_unknown_task_statuses"
        );
    }

    #[test]
    fn existing_in_progress_task_is_recommended_before_new_planned_work() {
        let analysis = analyze_tasks(&[
            task("new", "planned", &[], 1),
            task("active", "in_progress", &[], 5),
        ]);
        let scan = json!({"scan_errors":0,"truncated":false});
        assert_eq!(
            recommend_next(Some("/project"), Some(&scan), &analysis)["action"],
            "continue_in_progress_task"
        );
    }

    #[test]
    fn malformed_task_details_never_enter_the_execution_queue() {
        let analysis = analyze_tasks(&[TaskRecord {
            id: "broken".to_string(),
            title: "Broken task metadata".to_string(),
            status: "planned".to_string(),
            details: json!({}),
            details_parse_error: true,
        }]);
        assert_eq!(analysis["summary"]["ready_count"], 0);
        assert_eq!(analysis["summary"]["dependency_error_count"], 1);
        assert_eq!(
            analysis["dependency_errors"][0]["invalid_task_details"],
            true
        );
        assert_eq!(
            analysis["attention_tasks"][0]["attention_reason"],
            "invalid_task_details"
        );
        assert_eq!(analysis["execution_queue"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn scheduler_prefers_active_work_then_priority_then_unblock_impact() {
        let analysis = analyze_tasks(&[
            task("low-impact", "planned", &[], 1),
            task("high-impact", "planned", &[], 3),
            task("active", "in_progress", &[], 5),
            task("downstream-a", "planned", &["high-impact"], 3),
            task("downstream-b", "planned", &["high-impact"], 3),
        ]);
        let queue = analysis["execution_queue"].as_array().unwrap();
        assert_eq!(queue[0]["id"], "active");
        assert_eq!(queue[1]["id"], "high-impact");
        assert_eq!(queue[1]["unblocks_count"], 2);
        assert_eq!(queue[2]["id"], "low-impact");
    }

    #[test]
    fn agent_task_dag_builds_parallel_waves_and_validates_role_assignments() {
        let tasks = vec![
            TaskRecord {
                id: "a".into(),
                title: "Architecture".into(),
                status: "planned".into(),
                details: json!({"depends_on":[],"agent_role":"Architect"}),
                details_parse_error: false,
            },
            TaskRecord {
                id: "b".into(),
                title: "Gameplay".into(),
                status: "planned".into(),
                details: json!({"depends_on":[],"agent_role":"Developer"}),
                details_parse_error: false,
            },
            TaskRecord {
                id: "c".into(),
                title: "Integration".into(),
                status: "planned".into(),
                details: json!({"depends_on":["a","b"],"agent_role":"UntrustedRole"}),
                details_parse_error: false,
            },
            TaskRecord {
                id: "d".into(),
                title: "Malformed role".into(),
                status: "planned".into(),
                details: json!({"depends_on":[],"agent_role":42}),
                details_parse_error: false,
            },
            task("e", "planned", &[], 3),
        ];
        let dag = build_agent_task_dag(&tasks);
        assert_eq!(dag["topological_waves"].as_array().unwrap().len(), 1);
        assert_eq!(dag["topological_waves"][0].as_array().unwrap().len(), 3);
        assert_eq!(dag["invalid_task_ids"], json!(["c", "d"]));
        let runnable = dag["immediately_runnable_parallel_group"]
            .as_array()
            .unwrap();
        assert_eq!(runnable.len(), 3);
        assert!(runnable
            .iter()
            .any(|task| { task["task_id"] == "e" && task["agent_role"] == "Developer" }));
        assert_eq!(dag["mode"], "lease_based_single_flight_execution");
    }

    #[test]
    fn agent_task_dag_does_not_unlock_dependents_of_failed_or_cancelled_tasks() {
        let tasks = vec![
            task("failed", "failed", &[], 3),
            task("cancelled", "cancelled", &[], 3),
            task("wait-failed", "planned", &["failed"], 3),
            task("wait-cancelled", "planned", &["cancelled"], 3),
            task("downstream", "planned", &["wait-failed"], 3),
            task("ready", "planned", &[], 3),
            task("already-running", "in_progress", &[], 3),
        ];
        let dag = build_agent_task_dag(&tasks);
        let blocked = dag["lifecycle_blocked_task_ids"].as_array().unwrap();
        assert_eq!(blocked.len(), 3);
        assert!(blocked.iter().any(|id| id == "wait-failed"));
        assert!(blocked.iter().any(|id| id == "wait-cancelled"));
        assert!(blocked.iter().any(|id| id == "downstream"));
        assert_eq!(
            dag["immediately_runnable_parallel_group"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            dag["immediately_runnable_parallel_group"][0]["task_id"],
            "ready"
        );
        assert!(!dag["immediately_runnable_parallel_group"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["task_id"] == "already-running"));
    }

    #[test]
    fn agent_task_dag_does_not_schedule_descendants_of_active_dependencies() {
        let tasks = vec![
            task("active", "in_progress", &[], 3),
            task("waiting", "planned", &["active"], 3),
            task("downstream", "planned", &["waiting"], 3),
            task("independent", "planned", &[], 3),
        ];
        let dag = build_agent_task_dag(&tasks);
        let waiting = dag["active_dependency_blocked_task_ids"]
            .as_array()
            .unwrap();
        assert_eq!(waiting.len(), 2);
        assert!(waiting.iter().any(|id| id == "waiting"));
        assert!(waiting.iter().any(|id| id == "downstream"));

        let waves = dag["topological_waves"].as_array().unwrap();
        assert_eq!(waves.len(), 1);
        assert_eq!(waves[0].as_array().unwrap().len(), 1);
        assert_eq!(waves[0][0]["task_id"], "independent");

        let ready = dag["immediately_runnable_parallel_group"]
            .as_array()
            .unwrap();
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0]["task_id"], "independent");
    }

    #[test]
    fn agent_task_dag_surfaces_cycles_and_missing_dependencies_without_dispatch() {
        let tasks = vec![
            task("a", "planned", &["b"], 3),
            task("b", "planned", &["a"], 3),
            task("c", "planned", &["missing"], 3),
            task("d", "planned", &["c"], 3),
        ];
        let dag = build_agent_task_dag(&tasks);
        assert_eq!(
            dag["cycle_or_cycle_dependent_task_ids"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(dag["invalid_task_ids"].as_array().unwrap().len(), 2);
        assert!(dag["invalid_task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "c"));
        assert!(dag["invalid_task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "d"));
        assert_eq!(
            dag["immediately_runnable_parallel_group"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
        assert_eq!(
            dag["execution_policy"]["patch_application"],
            "existing_user_approval_required"
        );
    }

    #[test]
    fn downstream_impact_ignores_terminal_and_non_runnable_dependents() {
        let analysis = analyze_tasks(&[
            task("candidate", "planned", &[], 3),
            task("active-dependent", "planned", &["candidate"], 3),
            task("finished-dependent", "completed", &["candidate"], 3),
            task("blocked-dependent", "blocked", &["candidate"], 3),
            task("failed-dependent", "failed", &["candidate"], 3),
        ]);
        let candidate = analysis["execution_queue"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "candidate")
            .unwrap();
        assert_eq!(candidate["unblocks_count"], 1);
    }

    #[test]
    fn malformed_dependency_metadata_is_reported_not_silently_ignored() {
        let analysis = analyze_tasks(&[TaskRecord {
            id: "task-a".to_string(),
            title: "Task A".to_string(),
            status: "planned".to_string(),
            details: json!({"depends_on":["missing","missing"]}),
            details_parse_error: false,
        }]);
        assert_eq!(analysis["summary"]["dependency_error_count"], 1);
        assert_eq!(
            analysis["dependency_errors"][0]["missing_dependencies"][0],
            "missing"
        );
        assert_eq!(
            analysis["dependency_errors"][0]["duplicate_dependencies"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn only_verified_or_completed_dependencies_unlock_tasks() {
        let analysis = analyze_tasks(&[
            task("implemented", "implemented", &[], 3),
            task("awaiting", "awaiting_user_verification", &[], 3),
            task("verified", "verified", &[], 3),
            task("completed", "completed", &[], 3),
            task("wait-implemented", "planned", &["implemented"], 3),
            task("wait-awaiting", "planned", &["awaiting"], 3),
            task("wait-verified", "planned", &["verified"], 3),
            task("wait-completed", "planned", &["completed"], 3),
        ]);
        assert_eq!(analysis["summary"]["ready_count"], 2);
        assert_eq!(analysis["summary"]["dependency_blocked_count"], 2);
    }

    #[tokio::test]
    async fn persistent_worker_scan_cursor_prevents_projects_beyond_limit_from_starving() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE agent_project_dag_schedulers(
                project_id TEXT PRIMARY KEY,enabled INTEGER NOT NULL,updated_at_unix INTEGER NOT NULL
            )",
        )
        .execute(&db)
        .await
        .unwrap();
        for index in 0..300 {
            sqlx::query("INSERT INTO agent_project_dag_schedulers VALUES(?,1,0)")
                .bind(format!("project-{index:03}"))
                .execute(&db)
                .await
                .unwrap();
        }

        let mut cursor = String::new();
        let first_batch: Vec<String> = sqlx::query_scalar(
            "SELECT project_id FROM agent_project_dag_schedulers
             WHERE enabled=1 AND project_id>? ORDER BY project_id LIMIT 256",
        )
        .bind(&cursor)
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(first_batch.len(), 256);
        cursor = first_batch.last().cloned().unwrap_or_default();

        let second_batch: Vec<String> = sqlx::query_scalar(
            "SELECT project_id FROM agent_project_dag_schedulers
             WHERE enabled=1 AND project_id>? ORDER BY project_id LIMIT 256",
        )
        .bind(&cursor)
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(second_batch.len(), 44);
        assert!(second_batch.iter().all(|id| !first_batch.contains(id)));
        cursor = second_batch.last().cloned().unwrap_or(cursor);

        let end_of_scan: Vec<String> = sqlx::query_scalar(
            "SELECT project_id FROM agent_project_dag_schedulers
             WHERE enabled=1 AND project_id>? ORDER BY project_id LIMIT 256",
        )
        .bind(&cursor)
        .fetch_all(&db)
        .await
        .unwrap();
        assert!(end_of_scan.is_empty());

        // The worker wraps to the beginning on the next tick instead of
        // repeatedly selecting the same first 256 rows after timestamp ties.
        cursor.clear();
        let wrapped_batch: Vec<String> = sqlx::query_scalar(
            "SELECT project_id FROM agent_project_dag_schedulers
             WHERE enabled=1 AND project_id>? ORDER BY project_id LIMIT 256",
        )
        .bind(&cursor)
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(wrapped_batch, first_batch);
        db.close().await;
    }

    #[tokio::test]
    async fn scheduler_lease_epoch_rejects_stale_worker_after_reclaim() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                lease_expires_at_unix INTEGER NOT NULL,agent_run_id TEXT
             );
             INSERT INTO agent_task_dispatches VALUES
                ('d1','p','running','worker-a:old',1,100,'run-1');",
        )
        .execute(&db)
        .await
        .unwrap();

        // Simulate expiry/reclaim: owner and epoch advance atomically.
        let reclaimed = sqlx::query(
            "UPDATE agent_task_dispatches
             SET lease_owner='worker-b:new',lease_epoch=lease_epoch+1,
                 lease_expires_at_unix=300
             WHERE id='d1' AND status='running'
               AND lease_owner='worker-a:old' AND lease_epoch=1
               AND lease_expires_at_unix<200",
        )
        .execute(&db)
        .await
        .unwrap();
        assert_eq!(reclaimed.rows_affected(), 1);

        // A delayed completion from the previous worker must be fenced out.
        let stale = sqlx::query(
            "UPDATE agent_task_dispatches SET status='completed'
             WHERE id='d1' AND project_id='p' AND status='running'
               AND lease_owner='worker-a:old' AND lease_epoch=1",
        )
        .execute(&db)
        .await
        .unwrap();
        assert_eq!(stale.rows_affected(), 0);

        let current = sqlx::query(
            "UPDATE agent_task_dispatches SET status='completed'
             WHERE id='d1' AND project_id='p' AND status='running'
               AND lease_owner='worker-b:new' AND lease_epoch=2",
        )
        .execute(&db)
        .await
        .unwrap();
        assert_eq!(current.rows_affected(), 1);
        let epoch: i64 =
            sqlx::query_scalar("SELECT lease_epoch FROM agent_task_dispatches WHERE id='d1'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(epoch, 2);
    }

    #[tokio::test]
    async fn expired_agent_run_lease_receives_retry_deadline_for_resume() {
        use sqlx::sqlite::SqlitePoolOptions;
        let db = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,project_id TEXT NOT NULL,status TEXT NOT NULL,
                attempt INTEGER NOT NULL,lease_owner TEXT NOT NULL,lease_epoch INTEGER NOT NULL,
                lease_expires_at_unix INTEGER NOT NULL,agent_run_id TEXT,
                retry_after_unix INTEGER,updated_at_unix INTEGER NOT NULL
             );
             INSERT INTO agent_task_dispatches VALUES
                ('dispatch-1','project-1','running',1,'worker-a:lease',4,99,'run-1',NULL,10);",
        )
        .execute(&db)
        .await
        .unwrap();

        let now = 100i64;
        let retry_after = now.saturating_add(scheduler_retry_backoff_seconds(1));
        let updated = sqlx::query(
            "UPDATE agent_task_dispatches SET status=?,
             retry_after_unix=?,updated_at_unix=?
             WHERE id=? AND project_id=? AND status IN ('claimed','running')
               AND lease_owner=? AND lease_epoch=? AND lease_expires_at_unix < ?",
        )
        .bind("failed")
        .bind(retry_after)
        .bind(now)
        .bind("dispatch-1")
        .bind("project-1")
        .bind("worker-a:lease")
        .bind(4i64)
        .bind(now)
        .execute(&db)
        .await
        .unwrap();
        assert_eq!(updated.rows_affected(), 1);

        let row = sqlx::query(
            "SELECT status,retry_after_unix,agent_run_id FROM agent_task_dispatches WHERE id='dispatch-1'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(row.get::<String, _>("status"), "failed");
        assert_eq!(row.get::<Option<i64>, _>("retry_after_unix"), Some(130));
        assert_eq!(
            row.get::<Option<String>, _>("agent_run_id").as_deref(),
            Some("run-1")
        );
        db.close().await;
    }

    #[tokio::test]
    async fn scheduler_claim_has_one_winner_across_independent_sqlite_pools() {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::time::Duration;

        let path = std::env::temp_dir().join(format!(
            "crai-dag-claim-contention-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let first_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .unwrap();
        let second_pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();

        sqlx::query(
            "CREATE TABLE agent_task_dispatches(
                id TEXT PRIMARY KEY,
                status TEXT NOT NULL,
                lease_owner TEXT NOT NULL
             )",
        )
        .execute(&first_pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_task_dispatches(id,status,lease_owner)
             VALUES('dispatch-1','pending','')",
        )
        .execute(&first_pool)
        .await
        .unwrap();

        async fn claim(pool: sqlx::SqlitePool, owner: &'static str) -> Result<u64, sqlx::Error> {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let result = sqlx::query(
                "UPDATE agent_task_dispatches
                 SET status='claimed',lease_owner=?
                 WHERE id='dispatch-1' AND status='pending'",
            )
            .bind(owner)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(result.rows_affected())
        }

        let (first, second) = tokio::join!(
            claim(first_pool.clone(), "worker-a"),
            claim(second_pool.clone(), "worker-b")
        );
        let first = first.unwrap();
        let second = second.unwrap();
        assert_eq!(
            first + second,
            1,
            "exactly one independent scheduler may claim the task"
        );

        let owner: String = sqlx::query_scalar(
            "SELECT lease_owner FROM agent_task_dispatches WHERE id='dispatch-1'",
        )
        .fetch_one(&first_pool)
        .await
        .unwrap();
        assert!(owner == "worker-a" || owner == "worker-b");

        first_pool.close().await;
        second_pool.close().await;
        let _ = std::fs::remove_file(path);
    }
}
