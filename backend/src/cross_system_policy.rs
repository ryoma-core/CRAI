//! Cross-system admission policy for producer evidence events.
//!
//! This is the first global policy enforcement point: every external or trusted
//! producer event passes the same bounded admission rules before it can enter
//! the append-only ledger. It deliberately governs evidence ingestion only;
//! it does not authorize tool execution, filesystem access, or agent actions.

const MAX_EVENT_BYTES: usize = 64 * 1024;
const MAX_EVIDENCE_REFS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDecision {
    pub allowed: bool,
    pub rule_id: &'static str,
    pub reason: &'static str,
}

pub fn evaluate_event_ingest(
    source: &str,
    event_type: &str,
    encoded_bytes: usize,
    evidence_count: usize,
) -> Result<PolicyDecision, String> {
    const SOURCES: &[&str] = &[
        "blender", "game", "ui", "runtime", "asset", "agent", "knowledge", "policy",
    ];

    if !SOURCES.contains(&source) {
        return Err(format!("global policy GP-EVENT-001 denied unknown producer source: {source}"));
    }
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
        || event_type.starts_with("policy.")
        || event_type.starts_with("runtime.failover.");
    if requires_evidence && evidence_count == 0 {
        return Err(format!(
            "global policy GP-EVIDENCE-001 requires evidence references for {event_type}"
        ));
    }

    Ok(PolicyDecision {
        allowed: true,
        rule_id: if requires_evidence {
            "GP-EVIDENCE-001"
        } else {
            "GP-EVENT-ALLOW"
        },
        reason: "event satisfies global producer admission policy",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_known_bounded_producer_event() {
        let decision = evaluate_event_ingest("blender", "scene.export.completed", 1024, 1)
            .unwrap();
        assert!(decision.allowed);
        assert_eq!(decision.rule_id, "GP-EVENT-ALLOW");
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
            "runtime.failover.activated",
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
}
