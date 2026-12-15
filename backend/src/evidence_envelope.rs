use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

const ENVELOPE_SCHEMA: &str = "cr-evidence-envelope/1.0.0";
const MAX_ENVELOPE_BYTES: usize = 1024 * 1024;

/// Validate the persisted, versioned Evidence Envelope without depending on
/// mutable Knowledge indexes. All references are checked against the snapshot
/// carried by this envelope, so legacy conversations with no envelope remain valid.
pub fn validate_envelope(envelope: &Value) -> Result<(), String> {
    let serialized = serde_json::to_vec(envelope)
        .map_err(|error| format!("Evidence Envelope cannot be serialized: {error}"))?;
    if serialized.len() > MAX_ENVELOPE_BYTES {
        return Err(format!(
            "Evidence Envelope exceeds the {} byte persistence limit",
            MAX_ENVELOPE_BYTES
        ));
    }
    if envelope.get("schema").and_then(Value::as_str) != Some(ENVELOPE_SCHEMA) {
        return Err(format!(
            "Evidence Envelope schema must be {ENVELOPE_SCHEMA}"
        ));
    }
    for field in ["query_execution_id", "retrieval_run_id"] {
        let value = envelope
            .get(field)
            .and_then(Value::as_str)
            .unwrap_or_default();
        if value.trim().is_empty() || value.len() > 128 || value.contains('\0') {
            return Err(format!("Evidence Envelope {field} is missing or invalid"));
        }
    }
    // Parent correlation is additive so historical 1.0.0 envelopes remain
    // readable, while newly written envelopes validate the shared identity.
    if let Some(parent_execution_id) = envelope.get("parent_execution_id") {
        let value = parent_execution_id.as_str().unwrap_or_default();
        if value.trim().is_empty() || value.len() > 128 || value.contains('\0') {
            return Err("Evidence Envelope parent_execution_id is invalid".into());
        }
    }

    if let Some(parent_execution_id) = envelope.get("parent_execution_id").and_then(Value::as_str) {
        if let Some(cognitive_core) = envelope.get("cognitive_core") {
            let cognitive_parent = cognitive_core
                .get("parent_execution_id")
                .and_then(Value::as_str);
            if cognitive_parent != Some(parent_execution_id) {
                return Err("Evidence Envelope Cognitive Core Parent Execution ID mismatch".into());
            }
            if let Some(nested_parent) = cognitive_core
                .get("cognitive_core_parent_execution_id")
                .and_then(Value::as_str)
            {
                if nested_parent != parent_execution_id {
                    return Err(
                        "Evidence Envelope nested Cognitive Core Parent Execution ID mismatch"
                            .into(),
                    );
                }
            }
        }
        if let Some(hook_lifecycle) = envelope.get("hook_lifecycle") {
            let lifecycle_parent = hook_lifecycle
                .get("parent_execution_id")
                .and_then(Value::as_str);
            if lifecycle_parent != Some(parent_execution_id) {
                return Err("Evidence Envelope Hook Lifecycle Parent Execution ID mismatch".into());
            }
            for stage in ["request", "retrieval", "generation"] {
                if let Some(event) = hook_lifecycle.get(stage).filter(|event| !event.is_null()) {
                    validate_hook_lifecycle_event(event, parent_execution_id, stage)?;
                }
            }
        }
        if let Some(retrieval_run) = envelope
            .get("retrieval_run")
            .filter(|value| !value.is_null())
        {
            let retrieval_parent = retrieval_run
                .get("parent_execution_id")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty() && value.len() <= 128)
                .ok_or_else(|| {
                    "Evidence Envelope RetrievalRun Parent Execution ID is missing or invalid"
                        .to_owned()
                })?;
            if retrieval_parent != parent_execution_id {
                return Err("Evidence Envelope RetrievalRun Parent Execution ID mismatch".into());
            }
        }
    }

    let evidence = envelope
        .get("evidence_ids")
        .and_then(Value::as_array)
        .ok_or("Evidence Envelope evidence_ids must be an array")?;
    let mut evidence_ids = HashSet::with_capacity(evidence.len());
    for item in evidence {
        let id = item
            .as_str()
            .ok_or("Evidence Envelope evidence_ids must contain strings")?;
        if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("Evidence Envelope contains a malformed provenance ID".into());
        }
        if !evidence_ids.insert(id.to_ascii_lowercase()) {
            return Err("Evidence Envelope contains duplicate evidence IDs".into());
        }
    }

    let citation_map = envelope
        .get("citation_to_evidence")
        .and_then(Value::as_object)
        .ok_or("Evidence Envelope citation_to_evidence must be an object")?;
    let mut aliases = HashMap::with_capacity(citation_map.len());
    for (alias, value) in citation_map {
        let evidence_id = value
            .as_str()
            .ok_or("Citation mapping values must be evidence ID strings")?;
        if !alias.starts_with('K')
            || alias.len() < 2
            || !alias[1..].bytes().all(|b| b.is_ascii_digit())
        {
            return Err(format!("Invalid turn-local citation alias: {alias}"));
        }
        if !evidence_ids.contains(&evidence_id.to_ascii_lowercase()) {
            return Err(format!(
                "Citation {alias} references evidence absent from the envelope"
            ));
        }
        aliases.insert(alias.as_str(), evidence_id.to_ascii_lowercase());
    }

    let citations = envelope
        .get("citations")
        .and_then(Value::as_array)
        .ok_or("Evidence Envelope citations must be an array")?;
    let mut citation_aliases = HashSet::new();
    for citation in citations {
        let object = citation
            .as_object()
            .ok_or("Evidence citation must be an object")?;
        let alias = object
            .get("id")
            .and_then(Value::as_str)
            .ok_or("Evidence citation is missing its turn-local id")?;
        let evidence_id = object
            .get("evidence_id")
            .or_else(|| object.get("provenance_id"))
            .and_then(Value::as_str)
            .ok_or("Evidence citation is missing evidence_id")?;
        if aliases.get(alias).map(String::as_str) != Some(&evidence_id.to_ascii_lowercase()) {
            return Err(format!(
                "Evidence citation {alias} does not match citation_to_evidence"
            ));
        }
        if !citation_aliases.insert(alias) {
            return Err(format!("Duplicate evidence citation alias: {alias}"));
        }
    }
    if citation_aliases.len() != aliases.len() {
        return Err(
            "Evidence Envelope citation map and citation records have different membership".into(),
        );
    }

    let claims = envelope
        .get("claims")
        .and_then(Value::as_array)
        .ok_or("Evidence Envelope claims must be an array")?;
    let mut claim_ids = HashSet::with_capacity(claims.len());
    for claim in claims {
        let object = claim
            .as_object()
            .ok_or("Evidence claim must be an object")?;
        let claim_id = object
            .get("claim_id")
            .and_then(Value::as_str)
            .ok_or("Evidence claim is missing claim_id")?;
        if claim_id.trim().is_empty() || !claim_ids.insert(claim_id) {
            return Err(format!(
                "Evidence Envelope has an empty or duplicate claim ID: {claim_id}"
            ));
        }
        if let Some(ids) = object.get("evidence_ids") {
            let ids = ids
                .as_array()
                .ok_or("Claim evidence_ids must be an array")?;
            for id in ids {
                let id = id
                    .as_str()
                    .ok_or("Claim evidence_ids must contain strings")?;
                if !evidence_ids.contains(&id.to_ascii_lowercase()) {
                    return Err(format!("Claim {claim_id} references unknown evidence"));
                }
            }
        }
        if let Some(ids) = object.get("citation_ids") {
            let ids = ids
                .as_array()
                .ok_or("Claim citation_ids must be an array")?;
            for id in ids {
                let alias = id
                    .as_str()
                    .ok_or("Claim citation_ids must contain strings")?;
                if !aliases.contains_key(alias) {
                    return Err(format!(
                        "Claim {claim_id} references unknown citation {alias}"
                    ));
                }
            }
        }
    }

    // Reviewer output is nested below semantic_verification. Validate every
    // evidence/citation reference there as well, including atomic claims and
    // reviewed-claim summaries, rather than trusting nested model output.
    if let Some(review) = envelope.get("semantic_verification") {
        validate_nested_references(review, &evidence_ids, &aliases)?;
    }
    Ok(())
}

/// Produce deterministic grounding diagnostics from the persisted evidence envelope.
/// This is an observational score, not a truth claim: it measures whether extracted
/// claims are connected to the evidence/citation graph carried by this execution.
pub fn evaluate_grounding(envelope: &Value) -> Value {
    let evidence_ids = envelope
        .get("evidence_ids")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_ascii_lowercase)
        .collect::<HashSet<_>>();
    let citation_map = envelope
        .get("citation_to_evidence")
        .and_then(Value::as_object);
    let claims = envelope
        .get("claims")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut grounded_claims = 0usize;
    let mut referenced_evidence = HashSet::new();
    let mut citation_references = 0usize;
    let mut valid_citation_references = 0usize;

    for claim in &claims {
        let mut claim_evidence = HashSet::new();
        if let Some(ids) = claim.get("evidence_ids").and_then(Value::as_array) {
            for id in ids.iter().filter_map(Value::as_str) {
                let normalized = id.to_ascii_lowercase();
                if evidence_ids.contains(&normalized) {
                    claim_evidence.insert(normalized);
                }
            }
        }
        if let Some(aliases) = claim.get("citation_ids").and_then(Value::as_array) {
            for alias in aliases.iter().filter_map(Value::as_str) {
                citation_references += 1;
                if let Some(id) = citation_map
                    .and_then(|mapping| mapping.get(alias))
                    .and_then(Value::as_str)
                {
                    let normalized = id.to_ascii_lowercase();
                    if evidence_ids.contains(&normalized) {
                        valid_citation_references += 1;
                        claim_evidence.insert(normalized);
                    }
                }
            }
        }
        if !claim_evidence.is_empty() {
            grounded_claims += 1;
            referenced_evidence.extend(claim_evidence);
        }
    }

    let claim_count = claims.len();
    let evidence_count = evidence_ids.len();
    let orphan_evidence_count = evidence_ids
        .iter()
        .filter(|id| !referenced_evidence.contains(*id))
        .count();
    let grounded_claim_ratio = if claim_count == 0 {
        0.0
    } else {
        grounded_claims as f64 / claim_count as f64
    };
    let citation_resolution_ratio = if citation_references == 0 {
        1.0
    } else {
        valid_citation_references as f64 / citation_references as f64
    };

    json!({
        "schema": "cr-grounding-evaluation/1.0.0",
        "status": if claim_count == 0 { "insufficient_data" } else if grounded_claims == claim_count && citation_resolution_ratio == 1.0 { "grounded" } else { "needs_review" },
        "claim_count": claim_count,
        "grounded_claim_count": grounded_claims,
        "ungrounded_claim_count": claim_count.saturating_sub(grounded_claims),
        "grounded_claim_ratio": grounded_claim_ratio,
        "evidence_count": evidence_count,
        "referenced_evidence_count": referenced_evidence.len(),
        "orphan_evidence_count": orphan_evidence_count,
        "citation_reference_count": citation_references,
        "resolved_citation_reference_count": valid_citation_references,
        "citation_resolution_ratio": citation_resolution_ratio,
        "interpretation": "Structural evidence linkage only; does not establish semantic entailment or factual correctness."
    })
}

#[cfg(test)]
mod grounding_evaluation_tests {
    use super::*;

    #[test]
    fn grounding_metrics_measure_claim_coverage_and_orphan_evidence() {
        let envelope = json!({
            "evidence_ids": ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                             "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"],
            "citation_to_evidence": {
                "K1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            },
            "claims": [
                {"claim_id":"c1","citation_ids":["K1"]},
                {"claim_id":"c2","evidence_ids":[]}
            ]
        });
        let metrics = evaluate_grounding(&envelope);
        assert_eq!(metrics["status"], "needs_review");
        assert_eq!(metrics["claim_count"], 2);
        assert_eq!(metrics["grounded_claim_count"], 1);
        assert_eq!(metrics["orphan_evidence_count"], 1);
        assert_eq!(metrics["citation_resolution_ratio"], 1.0);
    }

    #[test]
    fn grounding_metrics_report_insufficient_data_without_claims() {
        let metrics = evaluate_grounding(&json!({
            "evidence_ids": [],
            "citation_to_evidence": {},
            "claims": []
        }));
        assert_eq!(metrics["status"], "insufficient_data");
        assert_eq!(metrics["grounded_claim_ratio"], 0.0);
    }
}

fn validate_hook_lifecycle_event(
    event: &Value,
    parent_execution_id: &str,
    stage: &str,
) -> Result<(), String> {
    let event_parent = event
        .get("request_id")
        .and_then(Value::as_str)
        .or_else(|| event.get("parent_execution_id").and_then(Value::as_str));
    if event_parent != Some(parent_execution_id) {
        return Err(format!(
            "Evidence Envelope {stage} Hook Lifecycle event Parent Execution ID mismatch"
        ));
    }
    if let Some(receipts) = event.get("receipts").and_then(Value::as_array) {
        for receipt in receipts {
            if let Some(receipt_parent) = receipt
                .pointer("/receipt/request_id")
                .and_then(Value::as_str)
            {
                if receipt_parent != parent_execution_id {
                    return Err(format!(
                        "Evidence Envelope {stage} Hook Lifecycle receipt Parent Execution ID mismatch"
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_nested_references(
    value: &Value,
    evidence_ids: &HashSet<String>,
    aliases: &HashMap<&str, String>,
) -> Result<(), String> {
    match value {
        Value::Array(items) => {
            for item in items {
                validate_nested_references(item, evidence_ids, aliases)?;
            }
        }
        Value::Object(object) => {
            for key in ["evidence_ids", "cited_evidence_ids"] {
                if let Some(ids) = object.get(key) {
                    let ids = ids
                        .as_array()
                        .ok_or_else(|| format!("Reviewer {key} must be an array"))?;
                    for id in ids {
                        let id = id
                            .as_str()
                            .ok_or_else(|| format!("Reviewer {key} must contain strings"))?;
                        if !evidence_ids.contains(&id.to_ascii_lowercase()) {
                            return Err(format!(
                                "Reviewer output references unknown evidence in {key}"
                            ));
                        }
                    }
                }
            }
            if let Some(ids) = object.get("citation_ids") {
                let ids = ids
                    .as_array()
                    .ok_or("Reviewer citation_ids must be an array")?;
                for id in ids {
                    let alias = id
                        .as_str()
                        .ok_or("Reviewer citation_ids must contain strings")?;
                    if !aliases.contains_key(alias) {
                        return Err(format!(
                            "Reviewer output references unknown citation {alias}"
                        ));
                    }
                }
            }
            for child in object.values() {
                validate_nested_references(child, evidence_ids, aliases)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn valid_envelope() -> Value {
        let id = "a".repeat(64);
        json!({
            "schema": ENVELOPE_SCHEMA,
            "query_execution_id": "qe-1",
            "retrieval_run_id": "rr-1",
            "evidence_ids": [id],
            "citation_to_evidence": {"K1": id},
            "citations": [{"id":"K1","evidence_id":id,"provenance_id":id}],
            "claims": [{"claim_id":"claim-1","evidence_ids":[id],"citation_ids":["K1"]}]
        })
    }

    #[test]
    fn accepts_well_formed_envelope() {
        assert!(validate_envelope(&valid_envelope()).is_ok());
    }

    #[test]
    fn accepts_consistent_cognitive_and_hook_lifecycle_correlation() {
        let mut value = valid_envelope();
        value["parent_execution_id"] = json!("parent-1");
        value["cognitive_core"] = json!({
            "parent_execution_id": "parent-1",
            "cognitive_core_parent_execution_id": "parent-1"
        });
        value["retrieval_run"] = json!({"parent_execution_id":"parent-1"});
        let event = json!({
            "request_id":"parent-1",
            "receipts":[{"receipt":{"request_id":"parent-1"}}]
        });
        value["hook_lifecycle"] = json!({
            "parent_execution_id":"parent-1",
            "request":event,
            "retrieval":event,
            "generation":event
        });
        assert!(validate_envelope(&value).is_ok());
    }

    #[test]
    fn rejects_retrieval_run_without_canonical_parent_execution_id() {
        let mut value = valid_envelope();
        value["parent_execution_id"] = json!("parent-1");
        value["retrieval_run"] = json!({"schema":"cr-retrieval-run/1.0.0"});
        assert!(validate_envelope(&value)
            .unwrap_err()
            .contains("RetrievalRun Parent Execution ID is missing or invalid"));

        value["retrieval_run"] = json!({"parent_execution_id":"other-parent"});
        assert!(validate_envelope(&value)
            .unwrap_err()
            .contains("RetrievalRun Parent Execution ID mismatch"));

        value["retrieval_run"] = json!({"parent_execution_id":"parent-1"});
        assert!(validate_envelope(&value).is_ok());
    }

    #[test]
    fn rejects_mismatched_cognitive_or_hook_lifecycle_correlation() {
        let mut value = valid_envelope();
        value["parent_execution_id"] = json!("parent-1");
        value["cognitive_core"] = json!({"parent_execution_id":"other-parent"});
        assert!(validate_envelope(&value).is_err());

        value["cognitive_core"] = json!({"parent_execution_id":"parent-1"});
        value["hook_lifecycle"] = json!({
            "parent_execution_id":"parent-1",
            "request":{"request_id":"parent-1"},
            "retrieval":{"request_id":"parent-1"},
            "generation":{"request_id":"other-parent"}
        });
        assert!(validate_envelope(&value).is_err());
    }

    #[test]
    fn rejects_oversized_and_unknown_schema_envelopes() {
        let mut value = valid_envelope();
        value["schema"] = json!("cr-evidence-envelope/9.9.9");
        assert!(validate_envelope(&value).is_err());
        let mut value = valid_envelope();
        value["large"] = json!("x".repeat(MAX_ENVELOPE_BYTES));
        assert!(validate_envelope(&value).is_err());
    }

    #[test]
    fn rejects_dangling_citation_and_claim_references() {
        let mut value = valid_envelope();
        value["citation_to_evidence"]["K1"] = json!("b".repeat(64));
        assert!(validate_envelope(&value).is_err());
        let mut value = valid_envelope();
        value["claims"][0]["citation_ids"] = json!(["K9"]);
        assert!(validate_envelope(&value).is_err());
    }

    #[test]
    fn rejects_duplicate_evidence_ids() {
        let mut value = valid_envelope();
        value["evidence_ids"] = json!(["a".repeat(64), "a".repeat(64)]);
        assert!(validate_envelope(&value).is_err());
    }

    #[test]
    fn rejects_dangling_reviewer_atomic_claim_references() {
        let mut value = valid_envelope();
        value["semantic_verification"] = json!({
            "status": "all_claims_supported",
            "atomic_decomposition": {
                "claims": [{
                    "claim_id": "claim-1.a1",
                    "citation_ids": ["K1"],
                    "evidence_ids": ["b".repeat(64)]
                }]
            }
        });
        assert!(validate_envelope(&value).is_err());
    }
}
