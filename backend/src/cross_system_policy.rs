//! Cross-system admission policy for producer events and execution requests.
//!
//! This module centralizes bounded event admission, Agent action allowlists,
//! durable Asset/Toolchain Job admission, and the explicit non-Job compiler
//! execution allowlist. These checks do not grant project permissions and do
//! not replace OS-level process, filesystem, or network isolation.


/// Central allowlist and approval-boundary check for Agent actions.
/// This is deliberately independent of project permission checks: callers must
/// still enforce the relevant workspace/process permission at the API boundary.

/// Global admission policy for durable external-work requests. This policy
/// verifies the class-specific allowlist and requires an explicit approval
/// state before any Asset/Toolchain job can be persisted for later execution.
pub fn evaluate_job_creation(
    job_class: &str,
    job_type: &str,
    approval_gate_present: bool,
    parameter_bytes: usize,
) -> Result<(), String> {
    const ASSET_JOBS: &[&str] = &[
        "static_prop", "humanoid_character", "image_to_3d", "modular_environment",
        "animation_authoring", "rig_retargeting", "facial_animation",
        "texture_atlas", "lod_generation", "bevy_reload_check",
        "asset_pipeline_e2e", "blender_interactive_review",
    ];
    const TOOLCHAIN_JOBS: &[&str] = &[
        "cargo_test", "cargo_build", "cargo_run", "game_e2e",
        "npm_build", "npm_lint", "npm_test", "python_test",
    ];
    let allowed = match job_class {
        "asset" => ASSET_JOBS.contains(&job_type),
        "toolchain" => TOOLCHAIN_JOBS.contains(&job_type),
        _ => return Err(format!("global policy GP-JOB-001 denied unknown job class: {job_class}")),
    };
    if !allowed {
        return Err(format!("global policy GP-JOB-002 denied job type {job_type} for class {job_class}"));
    }
    if !approval_gate_present {
        return Err(format!("global policy GP-JOB-003 requires explicit approval for {job_class} job {job_type}"));
    }
    if parameter_bytes > 16 * 1024 {
        return Err("global policy GP-JOB-004 denied job parameters larger than 16 KiB".into());
    }
    Ok(())
}

/// Global allowlist for execution surfaces that do not create durable jobs.
/// The caller must separately enforce a scoped process.execute permission grant.
pub fn evaluate_non_job_execution(
    surface: &str,
    operation: &str,
    process_permission_granted: bool,
) -> Result<(), String> {
    if surface != "compiler_check" {
        return Err(format!("global policy GP-EXEC-001 denied non-job execution surface: {surface}"));
    }
    if !matches!(operation, "cargo_check" | "cargo_test") {
        return Err(format!("global policy GP-EXEC-002 denied compiler operation: {operation}"));
    }
    if !process_permission_granted {
        return Err("global policy GP-EXEC-003 requires a scoped process.execute grant".into());
    }
    Ok(())
}

pub fn evaluate_agent_action(action: &str, approval_gate_present: bool) -> Result<(), String> {
    const ACTIONS: &[&str] = &[
        "inspect_project_file",
        "search_project",
        "search_project_symbols",
        "analyze_symbol_impact",
        "inspect_project_architecture",
        "run_compiler_check",
        "request_toolchain_job",
        "request_asset_job",
        "propose_patch_batch",
        "request_verification",
    ];
    if !ACTIONS.contains(&action) {
        return Err(format!("global policy GP-ACTION-001 denied unknown Agent action: {action}"));
    }
    let requires_approval = matches!(
        action,
        "request_toolchain_job" | "request_asset_job" | "propose_patch_batch"
    );
    if requires_approval && !approval_gate_present {
        return Err(format!(
            "global policy GP-ACTION-002 requires an approval-gated workflow for {action}"
        ));
    }
    Ok(())
}

const MAX_EVENT_BYTES: usize = 64 * 1024;
const MAX_EVIDENCE_REFS: usize = 64;

/// Producer namespace contract. Each producer may emit only its own
/// event namespace; the two deliberate aliases mirror audit projection routing.
pub fn evaluate_producer_event_namespace(source: &str, event_type: &str) -> Result<(), String> {
    let allowed = match source {
        "blender" => event_type.starts_with("scene.") || event_type.starts_with("blender."),
        "game" => event_type.starts_with("game.") || event_type.starts_with("gameplay."),
        "ui" => event_type.starts_with("ui."),
        "runtime" => event_type.starts_with("runtime."),
        "asset" => event_type.starts_with("asset."),
        "agent" => event_type.starts_with("agent."),
        "knowledge" => event_type.starts_with("knowledge.") || event_type.starts_with("query."),
        "policy" => event_type.starts_with("policy.") || event_type.starts_with("permission."),
        _ => false,
    };
    if !allowed {
        return Err(format!(
            "global policy GP-PRODUCER-001 denied event namespace {event_type} for producer {source}"
        ));
    }
    Ok(())
}

pub fn evaluate_event_ingest(
    source: &str,
    event_type: &str,
    encoded_bytes: usize,
    evidence_count: usize,
) -> Result<(), String> {
    const SOURCES: &[&str] = &[
        "blender", "game", "ui", "runtime", "asset", "agent", "knowledge", "policy",
    ];

    if !SOURCES.contains(&source) {
        return Err(format!("global policy GP-EVENT-001 denied unknown producer source: {source}"));
    }
    evaluate_producer_event_namespace(source, event_type)?;
    if encoded_bytes > MAX_EVENT_BYTES {
        return Err(format!(
            "global policy GP-EVENT-002 denied event larger than {MAX_EVENT_BYTES} bytes"
        ));
    }
    if evidence_count > MAX_EVIDENCE_REFS {
        return Err(format!(
            "global policy GP-EVENT-003 denied more than {MAX_EVIDENCE_REFS} evidence references"
        ));
    }

    let requires_evidence = event_type.starts_with("security.")
        || event_type.starts_with("permission.")
        || event_type.starts_with("policy.");
    if requires_evidence && evidence_count == 0 {
        return Err(format!(
            "global policy GP-EVIDENCE-001 requires evidence references for {event_type}"
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn producer_event_namespaces_are_isolated() {
        assert!(evaluate_producer_event_namespace("blender", "scene.export.completed").is_ok());
        assert!(evaluate_producer_event_namespace("knowledge", "query.retrieval.completed").is_ok());
        assert!(evaluate_producer_event_namespace("policy", "policy.permission.granted").is_ok());
        assert!(evaluate_producer_event_namespace("ui", "ui.project_trace.filter_changed").is_ok());
        assert!(evaluate_producer_event_namespace("runtime", "policy.permission.granted").is_err());
        assert!(evaluate_producer_event_namespace("blender", "runtime.request.completed").is_err());
        assert!(evaluate_producer_event_namespace("unknown", "unknown.event").is_err());
    }

    #[test]
    fn allows_known_bounded_producer_event() {
        assert!(evaluate_event_ingest("blender", "scene.export.completed", 1024, 1).is_ok());
    }

    #[test]
    fn rejects_unknown_producer_source() {
        let error = evaluate_event_ingest("unknown", "asset.export.completed", 10, 1)
            .unwrap_err();
        assert!(error.contains("GP-EVENT-001"));
    }

    #[test]
    fn rejects_oversized_event_and_evidence_fanout() {
        assert!(evaluate_event_ingest("game", "game.frame", MAX_EVENT_BYTES + 1, 0)
            .unwrap_err().contains("GP-EVENT-002"));
        assert!(evaluate_event_ingest("game", "game.frame", 10, MAX_EVIDENCE_REFS + 1)
            .unwrap_err().contains("GP-EVENT-003"));
    }

    #[test]
    fn high_impact_events_require_evidence_references() {
        for event_type in [
            "security.permission.changed",
            "permission.grant.applied",
            "policy.decision.recorded",
        ] {
            assert!(evaluate_event_ingest("policy", event_type, 128, 0)
                .unwrap_err().contains("GP-EVIDENCE-001"));
            assert!(evaluate_event_ingest("policy", event_type, 128, 1).is_ok());
        }
    }

    #[test]
    fn ordinary_operational_events_do_not_require_evidence_refs() {
        assert!(evaluate_event_ingest("runtime", "runtime.request.completed", 128, 0).is_ok());
    }

    #[test]
    fn runtime_failover_audit_events_remain_compatible_with_trusted_internal_producers() {
        assert!(evaluate_event_ingest("runtime", "runtime.failover.activated", 512, 0).is_ok());
        assert!(evaluate_event_ingest("runtime", "runtime.failover.recovered", 512, 0).is_ok());
    }

    #[test]
    fn asset_and_toolchain_job_creation_requires_allowlist_and_approval() {
        assert!(evaluate_job_creation("asset", "static_prop", true, 128).is_ok());
        assert!(evaluate_job_creation("toolchain", "game_e2e", true, 128).is_ok());
        assert!(evaluate_job_creation("toolchain", "cargo_run", true, 128).is_ok());
        assert!(evaluate_job_creation("asset", "powershell", true, 128)
            .unwrap_err().contains("GP-JOB-002"));
        assert!(evaluate_job_creation("asset", "static_prop", false, 128)
            .unwrap_err().contains("GP-JOB-003"));
        assert!(evaluate_job_creation("toolchain", "cargo_test", true, 16 * 1024 + 1)
            .unwrap_err().contains("GP-JOB-004"));
    }

    #[test]
    fn asset_and_toolchain_job_classes_are_isolated_at_the_policy_boundary() {
        assert!(evaluate_job_creation("asset", "bevy_reload_check", true, 16 * 1024).is_ok());
        assert!(evaluate_job_creation("asset", "asset_pipeline_e2e", true, 16 * 1024).is_ok());
        assert!(evaluate_job_creation("toolchain", "npm_build", true, 16 * 1024).is_ok());
        assert!(evaluate_job_creation("toolchain", "humanoid_character", true, 128)
            .unwrap_err().contains("GP-JOB-002"));
        assert!(evaluate_job_creation("asset", "cargo_test", true, 128)
            .unwrap_err().contains("GP-JOB-002"));
        assert!(evaluate_job_creation("asset", "static_prop", true, 16 * 1024 + 1)
            .unwrap_err().contains("GP-JOB-004"));
    }

    #[test]
    fn non_job_execution_is_allowlisted_and_requires_process_permission() {
        assert!(evaluate_non_job_execution("compiler_check", "cargo_check", true).is_ok());
        assert!(evaluate_non_job_execution("compiler_check", "cargo_test", true).is_ok());
        assert!(evaluate_non_job_execution("shell", "powershell", true)
            .unwrap_err().contains("GP-EXEC-001"));
        assert!(evaluate_non_job_execution("compiler_check", "cargo_run", true)
            .unwrap_err().contains("GP-EXEC-002"));
        assert!(evaluate_non_job_execution("compiler_check", "cargo_check", false)
            .unwrap_err().contains("GP-EXEC-003"));
    }

    #[test]
    fn agent_execution_actions_are_allowlisted_and_approval_gated() {
        assert!(evaluate_agent_action("inspect_project_file", false).is_ok());
        assert!(evaluate_agent_action("request_toolchain_job", false)
            .unwrap_err().contains("GP-ACTION-002"));
        assert!(evaluate_agent_action("request_asset_job", true).is_ok());
        assert!(evaluate_agent_action("propose_patch_batch", true).is_ok());
        assert!(evaluate_agent_action("arbitrary_shell", true)
            .unwrap_err().contains("GP-ACTION-001"));
    }
}
