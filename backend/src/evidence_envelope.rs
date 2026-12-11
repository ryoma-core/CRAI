use serde_json::Value;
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
