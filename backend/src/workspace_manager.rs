use serde_json::Value;
use sqlx::SqliteConnection;

/// Legacy call-site shape retained while SQLite-backed Agent execution adapters
/// are being retired. Transient collaboration content is no longer projected
/// into project_tasks.details_json. Active execution content belongs in the
/// execution-scoped Elasticsearch workspace; PostgreSQL stores only bindings
/// and compact durable control state.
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

/// Compatibility shim for legacy SQLite call sites. Deliberately performs no
/// persistence: writing transient role summaries, handoffs, or evidence into
/// task details would violate the PostgreSQL/Elasticsearch storage boundary.
pub(crate) async fn persist_shared_agent_workspace(
    _tx: &mut SqliteConnection,
    update: SharedAgentWorkspaceUpdate<'_>,
) -> Result<(), String> {
    let _ = (
        update.project_id,
        update.task_id,
        update.role,
        update.stage,
        update.cycle,
        update.status,
        update.output,
        update.recipients,
        update.details,
    );
    Ok(())
}
