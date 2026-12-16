//! IPC dispatcher for execution-scoped Agent/LLM Task Workspace operations.
use crate::{
    agent_ipc,
    task_protocol::{TaskEnvelope, TaskError, TaskErrorCode},
    AppState,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};

#[cfg(windows)]
pub fn ipc_handler(state: Arc<AppState>) -> agent_ipc::windows::TaskHandler {
    Arc::new(move |request| {
        let state = state.clone();
        Box::pin(async move {
            let correlation_id = request.correlation_id.clone();
            let task_id = request.task.task_id.clone();
            let responder_id = request.task.target_id.clone();
            let response = match dispatch_task_workspace(&state, request.task).await {
                Ok(result) => agent_ipc::IpcResponse::success(correlation_id, result),
                Err(error) => agent_ipc::IpcResponse::failure(correlation_id, error),
            };
            response.with_task_metadata(task_id, responder_id)
        })
    })
}

#[cfg(windows)]
async fn dispatch_task_workspace(
    state: &AppState,
    request: TaskEnvelope,
) -> Result<Value, TaskError> {
    if request.task_type == "llm" {
        return dispatch_llm(state, &request).await;
    }
    if request.task_type == "sqlite_writer" {
        return dispatch_sqlite_writer(state, &request).await;
    }
    let agent_routing = request.task_type == "agent";
    if request.task_type != "task_workspace" && !agent_routing {
        return Err(TaskError::new(
            TaskErrorCode::UnsupportedProtocol,
            "IPC task_type must be agent, task_workspace, llm, or sqlite_writer",
            false,
        ));
    }
    let payload = request.payload.as_ref().ok_or_else(|| {
        TaskError::new(
            TaskErrorCode::InvalidEnvelope,
            "IPC task payload is required",
            false,
        )
    })?;
    let execution_id = required_string(payload, "execution_id")?;

    // Agent-routed operations may inspect or mutate only tasks created by the
    // authenticated IPC requester. The task's requester is immutable after enqueue.
    let task_id_for_auth = payload.get("task_id").and_then(Value::as_str);
    if agent_routing
        && matches!(
            request.operation.as_str(),
            "cancel" | "status" | "acknowledge"
        )
    {
        let task_id = task_id_for_auth.ok_or_else(|| {
            TaskError::new(
                TaskErrorCode::InvalidEnvelope,
                "IPC payload.task_id is required",
                false,
            )
        })?;
        let status = state
            .workspace_manager
            .task_status(execution_id, task_id)
            .await
            .map_err(|error| TaskError::new(TaskErrorCode::DependencyUnavailable, error, true))?
            .ok_or_else(|| TaskError::new(TaskErrorCode::NotFound, "Task does not exist", false))?;
        let owner = status
            .get("task")
            .and_then(|task| task.get("requester_id"))
            .and_then(Value::as_str);
        if owner != Some(request.requester_id.as_str()) {
            return Err(TaskError::new(
                TaskErrorCode::Conflict,
                "Agent task is owned by another IPC requester",
                false,
            ));
        }
    }

    match request.operation.as_str() {
        "enqueue" => {
            let task: TaskEnvelope =
                serde_json::from_value(payload.get("task").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "IPC payload.task is required",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("IPC task envelope is invalid: {error}"),
                        false,
                    )
                })?;
            if agent_routing && task.target_id.trim().is_empty() {
                return Err(TaskError::new(
                    TaskErrorCode::InvalidEnvelope,
                    "Agent task requires a target agent ID",
                    false,
                ));
            }
            if agent_routing && task.requester_id != request.requester_id {
                return Err(TaskError::new(
                    TaskErrorCode::InvalidEnvelope,
                    "Agent task requester must match the IPC requester",
                    false,
                ));
            }
            state
                .workspace_manager
                .enqueue_task(execution_id, &task)
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            Ok(json!({"accepted": true, "task_id": task.task_id}))
        }
        "claim" => {
            let worker_id = required_string(payload, "worker_id")?;
            if agent_routing && worker_id != request.requester_id {
                return Err(TaskError::new(
                    TaskErrorCode::InvalidEnvelope,
                    "Agent claim worker_id must match the IPC requester",
                    false,
                ));
            }
            let lease_secs = payload
                .get("lease_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(60)
                .clamp(1, 3600);
            let task = if agent_routing {
                state
                    .workspace_manager
                    .claim_task_for_target(
                        execution_id,
                        worker_id,
                        worker_id,
                        Duration::from_secs(lease_secs),
                    )
                    .await
            } else {
                state
                    .workspace_manager
                    .claim_task(execution_id, worker_id, Duration::from_secs(lease_secs))
                    .await
            }
            .map_err(|error| TaskError::new(TaskErrorCode::DependencyUnavailable, error, true))?;
            Ok(json!({"task": task}))
        }
        "finish" => {
            let task_id = required_string(payload, "task_id")?;
            let worker_id = required_string(payload, "worker_id")?;
            if agent_routing && worker_id != request.requester_id {
                return Err(TaskError::new(
                    TaskErrorCode::InvalidEnvelope,
                    "Agent finish worker_id must match the IPC requester",
                    false,
                ));
            }
            let result = if let Some(error) = payload.get("error").filter(|value| !value.is_null())
            {
                let error: TaskError = serde_json::from_value(error.clone()).map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("IPC task error is invalid: {error}"),
                        false,
                    )
                })?;
                Err(error)
            } else {
                Ok(payload.get("result").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "IPC finish requires result or error",
                        false,
                    )
                })?)
            };
            let updated = state
                .workspace_manager
                .finish_task(execution_id, task_id, worker_id, result)
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            if !updated {
                return Err(TaskError::new(
                    TaskErrorCode::LeaseExpired,
                    "Task lease is expired or owned by another worker",
                    true,
                ));
            }
            Ok(json!({"finished": true, "task_id": task_id}))
        }
        "cancel" => {
            let task_id = required_string(payload, "task_id")?;
            let updated = state
                .workspace_manager
                .request_task_cancellation(execution_id, task_id)
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            if !updated {
                return Err(TaskError::new(
                    TaskErrorCode::NotFound,
                    "Task does not exist or is already terminal",
                    false,
                ));
            }
            Ok(json!({"cancellation_requested": true, "task_id": task_id}))
        }
        "status" => {
            let task_id = required_string(payload, "task_id")?;
            let status = state
                .workspace_manager
                .task_status(execution_id, task_id)
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::DependencyUnavailable, error, true))?
                .ok_or_else(|| {
                    TaskError::new(TaskErrorCode::NotFound, "Task does not exist", false)
                })?;
            Ok(status)
        }
        "acknowledge" => {
            let task_id = required_string(payload, "task_id")?;
            let retention_secs = payload
                .get("retention_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(86_400)
                .clamp(0, 2_592_000);
            let updated = state
                .workspace_manager
                .acknowledge_task(execution_id, task_id, Duration::from_secs(retention_secs))
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            if !updated {
                return Err(TaskError::new(
                    TaskErrorCode::Conflict,
                    "Task is not terminal or does not exist",
                    false,
                ));
            }
            Ok(
                json!({"acknowledged": true, "task_id": task_id, "retention_seconds": retention_secs}),
            )
        }
        operation => Err(TaskError::new(
            TaskErrorCode::UnsupportedProtocol,
            format!("Unsupported Task Workspace operation: {operation}"),
            false,
        )),
    }
}

#[cfg(windows)]
async fn dispatch_sqlite_writer(
    state: &AppState,
    request: &TaskEnvelope,
) -> Result<Value, TaskError> {
    let writer = match request.target_id.as_str() {
        "sqlite_writer.user" => &state.user_writer,
        "sqlite_writer.agent" => &state.agent_writer,
        _ => {
            return Err(TaskError::new(
                TaskErrorCode::UnsupportedProtocol,
                "SQLite task target_id must be sqlite_writer.user or sqlite_writer.agent",
                false,
            ));
        }
    };
    let payload = request.payload.as_ref().ok_or_else(|| {
        TaskError::new(
            TaskErrorCode::InvalidEnvelope,
            "SQLite task payload is required",
            false,
        )
    })?;
    match request.operation.as_str() {
        "working_memory.release" if request.target_id == "sqlite_writer.user" => {
            let run_id = required_string(payload, "run_id")?;
            let ticket = writer
                .submit_task(
                    request,
                    vec![crate::sqlite_writer::WriteStatement::new(
                        "DELETE FROM working_memory_entries WHERE run_id = ?",
                        vec![crate::sqlite_writer::SqliteValue::Text(run_id.to_owned())],
                    )],
                )
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            Ok(json!({
                "request_id": result.request_id,
                "rows_affected": result.rows_affected,
                "statements_executed": result.statements_executed
            }))
        }
        "cross_system_ledger.append" if request.target_id == "sqlite_writer.agent" => {
            let project_id = required_string(payload, "project_id")?;
            let event: crate::cross_system_ledger::EventIngestRequest =
                serde_json::from_value(payload.get("event").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "SQLite ledger task requires payload.event",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("SQLite ledger event is invalid: {error}"),
                        false,
                    )
                })?;
            let received_at_unix = payload
                .get("received_at_unix")
                .and_then(Value::as_i64)
                .ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "SQLite ledger task requires received_at_unix",
                        false,
                    )
                })?;
            let ticket = writer
                .submit_ledger_event_task(request, project_id, event, received_at_unix)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            let event_result: Value = serde_json::from_str(
                result.returned_text.as_deref().unwrap_or("{}"),
            )
            .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))?;
            Ok(json!({
                "request_id": result.request_id,
                "rows_affected": result.rows_affected,
                "event": event_result
            }))
        }
        "cross_system_ledger.ingest" if request.target_id == "sqlite_writer.agent" => {
            let project_id = required_string(payload, "project_id")?;
            let event: crate::cross_system_ledger::EventIngestRequest =
                serde_json::from_value(payload.get("event").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "SQLite ledger ingest requires payload.event",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("SQLite ledger event is invalid: {error}"),
                        false,
                    )
                })?;
            let received_at_unix = payload
                .get("received_at_unix")
                .and_then(Value::as_i64)
                .ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "SQLite ledger ingest requires received_at_unix",
                        false,
                    )
                })?;
            let ticket = writer
                .submit_ledger_ingest_task(request, project_id, event, received_at_unix)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            let event_result: Value = serde_json::from_str(
                result.returned_text.as_deref().unwrap_or("{}"),
            )
            .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))?;
            let projection =
                match crate::cross_system_ledger::rebuild_project_projection_via_writer(
                    &state,
                    required_string(payload, "project_id")?,
                )
                .await
                {
                    Ok(report) => json!({"status":"applied","report":report}),
                    Err(error) => json!({"status":"pending","error":error}),
                };
            Ok(json!({
                "request_id": result.request_id,
                "event": event_result,
                "projection_consumer": projection
            }))
        }
        "workspace.patch_proposal.apply" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::workspace::PatchProposalApplyCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Patch apply requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Patch apply command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_patch_proposal_apply_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "workspace.patch_proposal.rollback" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::workspace::PatchProposalRollbackCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Patch rollback requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Patch rollback command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_patch_proposal_rollback_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "workspace.patch_batch.approve" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::workspace::PatchBatchApproveCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Patch batch approval requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Patch batch approval command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_patch_batch_approve_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "workspace.patch_batch.apply" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::workspace::PatchBatchApplyCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Patch batch apply requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Patch batch apply command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_patch_batch_apply_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "workspace.patch_batch.rollback" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::workspace::PatchBatchRollbackCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Patch batch rollback requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Patch batch rollback command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_patch_batch_rollback_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.job.cancel" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::CancelAssetJobCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset job cancellation requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset job cancellation command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_cancel_asset_job_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.job.priority.update" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::UpdateAssetJobPriorityCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset job priority update requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset job priority command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_update_asset_job_priority_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.job.approve" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::ApproveAssetJobCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset job approval requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset job approval command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_approve_asset_job_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.feedback.persist" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::PersistAgentRunFeedbackCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Run feedback persistence requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Run feedback command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_persist_agent_run_feedback_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.finalize" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::FinalizeAgentRunCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Run finalization requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Run finalization command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_finalize_agent_run_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.verification.attach" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::AttachAgentRunVerificationCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Run verification attachment requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Run verification command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_attach_agent_run_verification_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.round.progress.persist" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::UpdateAgentRoundProgressCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent round progress requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent round progress command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_update_agent_round_progress_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.dispatch.resume.reacquire" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::ReacquireAgentDispatchForResumeCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Resume dispatch reacquisition requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Resume dispatch command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_reacquire_agent_dispatch_for_resume_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.stale.recover" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::RecoverStaleAgentRunsCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Stale Agent Run recovery requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Stale Agent Run recovery command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_recover_stale_agent_runs_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.asset_job.create" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::CreateAgentRunAssetJobCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Run Asset Job creation requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Run Asset Job command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_create_agent_run_asset_job_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.create" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::CreateAgentRunCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Run creation requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Run creation command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_create_agent_run_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.span.link" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::LinkAgentRunSpanCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Run span link requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Run span link command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_link_agent_run_span_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.runtime_probe.health.persist" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::RecordRuntimeProbeHealthCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Runtime probe health persistence requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Runtime probe health command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_record_runtime_probe_health_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.runtime_probe.recovery.claim" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::ClaimRuntimeRecoveryProbeCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Runtime recovery probe claim requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Runtime recovery probe command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_claim_runtime_recovery_probe_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.experience.consolidation.refresh" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::RefreshProjectExperienceConsolidationCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Experience consolidation refresh requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Experience consolidation command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_refresh_project_experience_consolidation_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.experience.embedding_cache.persist"
            if request.target_id == "sqlite_writer.agent" =>
        {
            let command: crate::agent_execution::PersistExperienceEmbeddingConsolidationCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Experience embedding cache persistence requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Experience embedding cache command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_persist_experience_embedding_consolidation_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.arbitration.label.submit" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::SubmitAgentArbitrationLabelCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent arbitration label submission requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent arbitration label command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_agent_arbitration_label_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.action.experiences.persist" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::PersistAgentActionExperiencesCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Action experience persistence requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Action experience command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_persist_agent_action_experiences_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "navigation.catalog.sync" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::navigation::SynchronizeNavigationCatalogCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Navigation catalog synchronization requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Navigation catalog command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_synchronize_navigation_catalog_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "workspace.project.delete" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::workspace::DeleteProjectCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Project deletion requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Project deletion command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_delete_project_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "compiler.check.result.persist" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::compiler_check::PersistCompilerCheckResultCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Compiler Check result persistence requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Compiler Check result command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_persist_compiler_check_result_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "compiler.check.audit.append" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::compiler_check::AppendCompilerCheckAuditCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Compiler Check audit append requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Compiler Check audit command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_append_compiler_check_audit_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "compiler.check.authorize_start" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::compiler_check::AuthorizeCompilerCheckStartCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Compiler Check authorization requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Compiler Check authorization command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_authorize_compiler_check_start_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "knowledge_graph.ingest" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::knowledge_graph::IngestKnowledgeGraphCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Knowledge Graph ingest requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Knowledge Graph ingest command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_ingest_knowledge_graph_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "project.plan.replan" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::adaptive_replanning::ReplanProjectCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Project plan replanning requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Project replan command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_replan_project_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.resume_failure.cleanup" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::FailDispatchAfterResumeClaimMissCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Resume-failure cleanup requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Resume-failure cleanup command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_fail_dispatch_after_resume_claim_miss_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.resume.claim" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::ClaimAgentRunResumeCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Run resume claim requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Run resume command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_claim_agent_run_resume_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.run.cancel.request" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::RequestAgentRunCancelCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent Run cancellation requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent Run cancellation command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_request_agent_run_cancel_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.dispatch_lease.assert" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::AssertAgentDispatchLeaseCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent dispatch lease assertion requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent dispatch lease command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_assert_agent_dispatch_lease_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.repair.attempt.claim" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::ClaimAgentRepairAttemptCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent repair-attempt claim requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent repair-attempt command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_claim_agent_repair_attempt_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.repair.outcomes.record" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::RecordRepairStrategyOutcomesCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent repair outcome record requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent repair outcome command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_record_repair_strategy_outcomes_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.action_checkpoint.persist" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::PersistAgentActionCheckpointCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent action checkpoint requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent action checkpoint command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_persist_agent_action_checkpoint_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.round_plan.persist" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::PersistAgentRoundPlanCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent round-plan persistence requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent round-plan command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_persist_agent_round_plan_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.round_two_actions.append" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::AppendAgentRoundTwoActionsCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent round-two action append requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent round-two append command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_append_agent_round_two_actions_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.execution.stage.set" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::SetAgentExecutionStageCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent execution-stage update requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent execution-stage command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_set_agent_execution_stage_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "agent.role_state.persist" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::agent_execution::PersistAgentRoleStateCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Agent role-state persistence requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Agent role-state command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_persist_agent_role_state_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.job.result.report" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::ReportAssetJobResultCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset job result report requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset job result command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_report_asset_job_result_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.promotion.request" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::CreateOrRetryAssetPromotionCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset promotion request requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset promotion command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_create_or_retry_asset_promotion_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.artifact.upload" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::UploadAssetArtifactCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset artifact upload requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset artifact command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_upload_asset_artifact_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.job.create" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::CreateAssetJobCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset job creation requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset job command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_create_asset_job_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.revision.create" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::CreateAssetRevisionCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset revision creation requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset revision command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_create_asset_revision_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.agent.command.complete" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::CompleteAssetAgentCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset command completion requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset command completion command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_complete_asset_agent_command_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.agent.command.claim" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::ClaimAssetAgentCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset command claim requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset command claim command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_claim_asset_agent_command_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.agent.job.claim" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::ClaimAssetJobCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset Job claim requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset Job claim command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_claim_asset_job_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.agent.revoke" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::RevokeAssetAgentCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset Agent revoke requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset Agent revoke command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_revoke_asset_agent_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "asset.agent.enroll" if request.target_id == "sqlite_writer.agent" => {
            let command: crate::asset::EnrollAssetAgentCommand =
                serde_json::from_value(payload.get("command").cloned().ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        "Asset Agent enrollment requires payload.command",
                        false,
                    )
                })?)
                .map_err(|error| {
                    TaskError::new(
                        TaskErrorCode::InvalidEnvelope,
                        format!("Asset Agent enrollment command is invalid: {error}"),
                        false,
                    )
                })?;
            let ticket = writer
                .submit_enroll_asset_agent_task(request, command)
                .await
                .map_err(|error| {
                    TaskError::new(
                        if error.contains("deadline") {
                            TaskErrorCode::DeadlineExceeded
                        } else {
                            TaskErrorCode::QueueFull
                        },
                        error,
                        true,
                    )
                })?;
            let result = ticket
                .wait()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::from_str(result.returned_text.as_deref().unwrap_or("{}"))
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        "status" => {
            let request_id = required_string(payload, "request_id")?;
            let status = writer
                .status(request_id)
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            status
                .map(serde_json::to_value)
                .transpose()
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))?
                .ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::NotFound,
                        "SQLite write request was not found",
                        false,
                    )
                })
        }
        "metrics" => {
            let metrics = writer
                .metrics()
                .await
                .map_err(|error| TaskError::new(TaskErrorCode::PersistenceFailure, error, true))?;
            serde_json::to_value(metrics)
                .map_err(|error| TaskError::new(TaskErrorCode::Internal, error.to_string(), false))
        }
        operation => Err(TaskError::new(
            TaskErrorCode::UnsupportedProtocol,
            format!(
                "Unsupported SQLite Writer operation for {}: {operation}",
                request.target_id
            ),
            false,
        )),
    }
}

#[cfg(windows)]
async fn dispatch_llm(state: &AppState, request: &TaskEnvelope) -> Result<Value, TaskError> {
    if request.operation != "complete" {
        return Err(TaskError::new(
            TaskErrorCode::UnsupportedProtocol,
            "LLM IPC operation must be complete",
            false,
        ));
    }
    let payload = request.payload.as_ref().ok_or_else(|| {
        TaskError::new(
            TaskErrorCode::InvalidEnvelope,
            "LLM payload is required",
            false,
        )
    })?;
    if !payload.is_object() || !payload.get("messages").is_some_and(Value::is_array) {
        return Err(TaskError::new(
            TaskErrorCode::InvalidEnvelope,
            "LLM payload must contain a messages array",
            false,
        ));
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default();
    let remaining_ms = request.deadline_at_unix_ms.saturating_sub(now_ms);
    if remaining_ms <= 0 {
        return Err(TaskError::new(
            TaskErrorCode::DeadlineExceeded,
            "LLM task deadline expired",
            false,
        ));
    }
    let operation = async {
        let lease = state
            .runtime_manager
            .lease_for_request(
                crate::runtime_manager::RuntimeProfile::General,
                crate::runtime_manager::RuntimeRequestClass::AgentExecution,
            )
            .await
            .map_err(|error| TaskError::new(TaskErrorCode::WorkerUnavailable, error, true))?;
        let request_payload = state.runtime_manager.with_model(payload.clone(), &lease);
        let response = state
            .client
            .post(format!("{}/v1/chat/completions", state.runtime_url))
            .json(&request_payload)
            .send()
            .await
            .map_err(|error| {
                TaskError::new(
                    TaskErrorCode::DependencyUnavailable,
                    error.to_string(),
                    true,
                )
            })?;
        let status = response.status();
        if !status.is_success() {
            return Err(TaskError::new(
                TaskErrorCode::DependencyUnavailable,
                format!("LLM runtime returned HTTP {}", status.as_u16()),
                true,
            ));
        }
        if response
            .content_length()
            .is_some_and(|length| length > agent_ipc::MAX_FRAME_BYTES as u64)
        {
            return Err(TaskError::new(
                TaskErrorCode::ExecutionFailure,
                "LLM response exceeds the IPC frame limit",
                false,
            ));
        }
        let body = response.bytes().await.map_err(|error| {
            TaskError::new(
                TaskErrorCode::DependencyUnavailable,
                error.to_string(),
                true,
            )
        })?;
        if body.len() > agent_ipc::MAX_FRAME_BYTES {
            return Err(TaskError::new(
                TaskErrorCode::ExecutionFailure,
                "LLM response exceeds the IPC frame limit",
                false,
            ));
        }
        serde_json::from_slice(&body).map_err(|error| {
            TaskError::new(
                TaskErrorCode::ExecutionFailure,
                format!("LLM response JSON is invalid: {error}"),
                true,
            )
        })
    };
    tokio::time::timeout(Duration::from_millis(remaining_ms as u64), operation)
        .await
        .map_err(|_| {
            TaskError::new(
                TaskErrorCode::DeadlineExceeded,
                "LLM task deadline expired during execution",
                true,
            )
        })?
}

#[cfg(windows)]
fn required_string<'a>(payload: &'a Value, name: &str) -> Result<&'a str, TaskError> {
    payload
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            TaskError::new(
                TaskErrorCode::InvalidEnvelope,
                format!("IPC payload field {name} is required"),
                false,
            )
        })
}
