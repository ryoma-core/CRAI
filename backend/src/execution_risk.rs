use crate::{agent_control, AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde_json::{json, Value};
use sqlx::Row;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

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

fn has_content(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::String(value)) => !value.trim().is_empty(),
        Some(Value::Array(value)) => !value.is_empty(),
        Some(Value::Object(value)) => !value.is_empty(),
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(_)) => true,
    }
}

fn risk_level(score: i64) -> &'static str {
    match score {
        0..=24 => "low",
        25..=49 => "moderate",
        50..=74 => "high",
        _ => "critical",
    }
}

fn add_factor(
    score: &mut i64,
    factors: &mut Vec<Value>,
    code: &'static str,
    points: i64,
    reason: &'static str,
    evidence: Value,
) {
    *score = score.saturating_add(points);
    factors.push(json!({
        "code": code,
        "points": points,
        "reason": reason,
        "evidence": evidence
    }));
}

pub async fn assess_project(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<String>,
) -> ApiResult {
    agent_control::require_permission(&state, &project_id, "workspace.read", "project").await?;

    let exists = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM projects WHERE id = ?")
        .bind(&project_id)
        .fetch_one(&state.agent_db)
        .await
        .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;
    if exists == 0 {
        return Err(api_error(StatusCode::NOT_FOUND, "Project not found"));
    }

    let scan = sqlx::query(
        "SELECT id,scanned_at_unix,total_files,scan_errors,truncated
         FROM workspace_scan_runs
         WHERE project_id = ?
         ORDER BY scanned_at_unix DESC,id DESC LIMIT 1",
    )
    .bind(&project_id)
    .fetch_optional(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let scan_summary = scan.map(|row| {
        json!({
            "scan_id": row.get::<String,_>("id"),
            "scanned_at_unix": row.get::<i64,_>("scanned_at_unix"),
            "total_files": row.get::<i64,_>("total_files"),
            "scan_errors": row.get::<i64,_>("scan_errors"),
            "truncated": row.get::<i64,_>("truncated") != 0
        })
    });

    let failed_dispatch_rows = sqlx::query(
        "SELECT task_id,COUNT(*) AS failure_count,MAX(attempt) AS max_attempt
         FROM agent_task_dispatches
         WHERE project_id = ? AND status IN ('failed','expired')
         GROUP BY task_id",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let mut dispatch_failures = BTreeMap::<String, (i64, i64)>::new();
    for row in failed_dispatch_rows {
        let task_id: String = row.get("task_id");
        let failure_count: i64 = row.get("failure_count");
        let max_attempt: i64 = row.get("max_attempt");
        dispatch_failures.insert(task_id, (failure_count, max_attempt));
    }

    let task_rows = sqlx::query(
        "SELECT id,title,status,details_json
         FROM project_tasks WHERE project_id = ?
         ORDER BY updated_at DESC,id",
    )
    .bind(&project_id)
    .fetch_all(&state.agent_db)
    .await
    .map_err(|error| api_error(StatusCode::INTERNAL_SERVER_ERROR, error))?;

    let now = now_unix();
    let scan_age_seconds = scan_summary
        .as_ref()
        .and_then(|value| value.get("scanned_at_unix"))
        .and_then(Value::as_i64)
        .map(|timestamp| now.saturating_sub(timestamp).max(0));

    let scan_is_partial = scan_summary.as_ref().is_some_and(|value| {
        value.get("truncated").and_then(Value::as_bool) == Some(true)
            || value
                .get("scan_errors")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                > 0
    });

    let mut items = Vec::<Value>::with_capacity(task_rows.len());
    let mut total_score = 0_i64;
    let mut maximum_score = 0_i64;

    for row in task_rows {
        let task_id: String = row.get("id");
        let title: String = row.get("title");
        let status: String = row.get("status");
        let raw_details: Option<String> = row.get("details_json");
        let (details, details_parse_error) = match raw_details {
            Some(raw) => match serde_json::from_str::<Value>(&raw) {
                Ok(value) => (value, false),
                Err(_) => (json!({}), true),
            },
            None => (json!({}), false),
        };

        let mut score = 0_i64;
        let mut factors = Vec::<Value>::new();

        if details_parse_error {
            add_factor(
                &mut score,
                &mut factors,
                "malformed_task_details",
                20,
                "Task metadata could not be parsed; planning inputs are incomplete.",
                json!({"details_parse_error": true}),
            );
        }
        if !has_content(details.get("acceptance_criteria")) {
            add_factor(
                &mut score,
                &mut factors,
                "missing_acceptance_criteria",
                20,
                "No explicit acceptance criteria were found.",
                json!({"field": "acceptance_criteria"}),
            );
        }
        if !has_content(details.get("plan_steps")) {
            add_factor(
                &mut score,
                &mut factors,
                "missing_execution_plan",
                15,
                "No structured implementation steps were found.",
                json!({"field": "plan_steps"}),
            );
        }
        if !has_content(details.get("test_plan")) {
            add_factor(
                &mut score,
                &mut factors,
                "missing_test_plan",
                15,
                "No task-specific verification plan was found.",
                json!({"field": "test_plan"}),
            );
        }
        let has_related_files =
            has_content(details.get("related_files")) || has_content(details.get("file_paths"));
        if !has_related_files {
            add_factor(
                &mut score,
                &mut factors,
                "missing_file_scope",
                5,
                "No likely affected files were identified.",
                json!({"fields": ["related_files", "file_paths"]}),
            );
        }

        if let Some((failure_count, max_attempt)) = dispatch_failures.get(&task_id) {
            let points = (failure_count.saturating_mul(5)
                + max_attempt.saturating_sub(1).saturating_mul(3))
            .clamp(5, 20);
            add_factor(
                &mut score,
                &mut factors,
                "previous_dispatch_failures",
                points,
                "Prior task dispatches failed or expired; inspect the recorded run evidence.",
                json!({
                    "failed_or_expired_dispatches": failure_count,
                    "maximum_attempt": max_attempt
                }),
            );
        }

        if matches!(status.as_str(), "blocked" | "failed") {
            add_factor(
                &mut score,
                &mut factors,
                "non_runnable_task_state",
                10,
                "The task is currently blocked or failed.",
                json!({"status": status}),
            );
        }

        if scan_summary.is_none() {
            add_factor(
                &mut score,
                &mut factors,
                "missing_workspace_scan",
                15,
                "No workspace scan is available to ground project-specific planning.",
                json!({"scan_available": false}),
            );
        } else {
            if scan_is_partial {
                add_factor(
                    &mut score,
                    &mut factors,
                    "partial_workspace_scan",
                    10,
                    "The latest workspace scan is truncated or contains scan errors.",
                    scan_summary.clone().unwrap_or(Value::Null),
                );
            }
            if scan_age_seconds.is_some_and(|age| age > 7 * 24 * 60 * 60) {
                add_factor(
                    &mut score,
                    &mut factors,
                    "stale_workspace_scan",
                    5,
                    "The latest workspace scan is older than seven days.",
                    json!({"age_seconds": scan_age_seconds}),
                );
            }
        }

        score = score.clamp(0, 100);
        total_score = total_score.saturating_add(score);
        maximum_score = maximum_score.max(score);
        items.push(json!({
            "task_id": task_id,
            "title": title,
            "status": status,
            "risk_score": score,
            "risk_level": risk_level(score),
            "factors": factors
        }));
    }

    let task_count = items.len() as i64;
    let average_score = if task_count == 0 {
        0
    } else {
        total_score / task_count
    };

    Ok(Json(json!({
        "schema_version": 1,
        "project_id": project_id,
        "assessment": "deterministic_preflight",
        "predictive_model_used": false,
        "policy": "advisory_only_no_automatic_dispatch_block",
        "summary": {
            "task_count": task_count,
            "average_risk_score": average_score,
            "maximum_risk_score": maximum_score,
            "project_risk_level": risk_level(maximum_score)
        },
        "latest_workspace_scan": scan_summary,
        "items": items
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_metadata_is_not_treated_as_present() {
        assert!(!has_content(None));
        assert!(!has_content(Some(&Value::Null)));
        assert!(!has_content(Some(&json!("  "))));
        assert!(!has_content(Some(&json!([]))));
        assert!(!has_content(Some(&json!({}))));
        assert!(has_content(Some(&json!(["criterion"]))));
        assert!(has_content(Some(&json!({"criterion": "done"}))));
        assert!(has_content(Some(&json!(true))));
    }

    #[test]
    fn risk_levels_are_monotonic() {
        assert_eq!(risk_level(0), "low");
        assert_eq!(risk_level(24), "low");
        assert_eq!(risk_level(25), "moderate");
        assert_eq!(risk_level(50), "high");
        assert_eq!(risk_level(75), "critical");
    }

    #[test]
    fn score_is_capped_at_one_hundred() {
        let mut score = 0;
        let mut factors = Vec::new();
        for index in 0..8 {
            add_factor(
                &mut score,
                &mut factors,
                "test",
                20,
                "test factor",
                json!({"index": index}),
            );
        }
        assert_eq!(score.clamp(0, 100), 100);
    }
}
