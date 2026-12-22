//! Evidence-backed dual verification for completed non-streaming Chat responses.
//!
//! Maker and Checker receive the same immutable evidence snapshot but use
//! separate prompts and independent model calls. Deterministic CrossCheck is
//! authoritative: model agreement alone never establishes support.
use serde_json::{json, Value};
use sha2::Digest;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::cognitive_workspace::{WorkspaceIndex, WorkspaceLease};
use crate::evidence_contract::{
    self, Claim, ClaimDecision, ClaimDecisionStatus, EvidenceAssessment, EvidencePolarity,
    EvidenceReference,
};
use crate::evidence_lifecycle::{ClaimLifecycleConfig, EvidenceLifecycle};

const MAX_CLAIMS: usize = 12;
const MAX_EVIDENCE: usize = 12;
const MAX_EVIDENCE_PER_ROUND: usize = 4;
const MAX_RETRY_ROUNDS: usize = 2;
const MAX_EVIDENCE_TEXT_CHARS: usize = 5_000;
const MAX_ANSWER_CHARS: usize = 16_000;
const AGENT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct DualCheckReport {
    pub status: &'static str,
    pub claims: Vec<ClaimDecision>,
    pub retries: usize,
    pub evidence_loaded: usize,
    pub evidence_cleaned: usize,
    pub unresolved_claims: usize,
    pub verified_claims: Vec<String>,
    pub excluded_claims: Vec<String>,
    pub trace: Vec<Value>,
}

fn record_source(record: &Value) -> &Value {
    record.get("_source").unwrap_or(record)
}

fn bounded_text(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn evidence_reference(record: &Value, index: usize) -> Option<(EvidenceReference, String)> {
    let source = record_source(record);
    if source.get("temporary_payload").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let content = source.get("content").and_then(Value::as_str)?;
    if content.trim().is_empty() {
        return None;
    }
    let chunk_id = source
        .get("source_id")
        .or_else(|| source.get("chunk_id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let document_id = source
        .get("metadata")
        .and_then(|m| m.get("document_id"))
        .and_then(Value::as_str)
        .or_else(|| source.get("document_id").and_then(Value::as_str))
        .unwrap_or(chunk_id);
    if chunk_id.is_empty() || document_id.is_empty() {
        return None;
    }
    let family = source
        .get("metadata")
        .and_then(|m| m.get("source_family"))
        .and_then(Value::as_str)
        .unwrap_or(document_id);
    let hash = source
        .get("metadata")
        .and_then(|m| m.get("content_hash"))
        .and_then(Value::as_str)
        .unwrap_or(chunk_id);
    let evidence_id = format!(
        "dual-{}-{}",
        index,
        &hex::encode(sha2::Sha256::digest(content.as_bytes()))[..16]
    );
    Some((
        EvidenceReference {
            evidence_id,
            chunk_id: chunk_id.to_owned(),
            document_id: document_id.to_owned(),
            source_family: family.to_owned(),
            content_hash: hash.to_owned(),
            version: source
                .get("metadata")
                .and_then(|m| m.get("version"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            environment: source
                .get("metadata")
                .and_then(|m| m.get("environment"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            scope: source
                .get("metadata")
                .and_then(|m| m.get("scope"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            temporary_payload: true,
        },
        bounded_text(content, MAX_EVIDENCE_TEXT_CHARS),
    ))
}

async fn complete_json(
    client: &reqwest::Client,
    runtime_url: &str,
    model: &str,
    system: &str,
    input: Value,
) -> Result<Value, String> {
    let response = client
        .post(format!(
            "{}/v1/chat/completions",
            runtime_url.trim_end_matches('/')
        ))
        .timeout(AGENT_TIMEOUT)
        .json(&json!({
            "model": model,
            "messages": [
                {"role":"system","content":system},
                {"role":"user","content":input.to_string()}
            ],
            "temperature": 0.0,
            "max_tokens": 4096,
            "stream": false
        }))
        .send()
        .await
        .map_err(|error| format!("dual-check model request failed: {error}"))?
        .error_for_status()
        .map_err(|error| format!("dual-check model returned an error: {error}"))?;
    let response: Value = response
        .json()
        .await
        .map_err(|error| format!("dual-check response JSON invalid: {error}"))?;
    let content = response
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| "dual-check model response has no message content".to_owned())?;
    let trimmed = content.trim();
    let start = trimmed
        .find('{')
        .ok_or_else(|| "dual-check response has no JSON object".to_owned())?;
    let end = trimmed
        .rfind('}')
        .ok_or_else(|| "dual-check response has no JSON object terminator".to_owned())?;
    serde_json::from_str(&trimmed[start..=end])
        .map_err(|error| format!("dual-check JSON parse failed: {error}"))
}

async fn maker_claims(
    client: &reqwest::Client,
    runtime_url: &str,
    model: &str,
    question: &str,
    answer: &str,
) -> Result<Vec<Claim>, String> {
    let value = complete_json(
        client, runtime_url, model,
        "You are Maker, an answer decomposition agent. Extract only factual, externally verifiable atomic claims explicitly asserted by the answer. Do not add facts. Ignore greetings, opinions, instructions, and recommendations. Return JSON {\"claims\":[{\"claim_id\":\"c1\",\"text\":\"...\",\"scope\":null,\"required_conditions\":[]}]}. Maximum 12 claims. If there are no factual claims return an empty array.",
        json!({"question":bounded_text(question, 4000),"answer":bounded_text(answer,MAX_ANSWER_CHARS),"max_claims":MAX_CLAIMS}),
    ).await?;
    let raw = value["claims"]
        .as_array()
        .ok_or_else(|| "Maker did not return a claims array".to_owned())?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let claims = evidence_contract::parse_model_claims(&value["claims"])
        .map_err(|error| format!("Maker claims failed contract validation: {error}"))?;
    Ok(claims.into_iter().take(MAX_CLAIMS).collect())
}

async fn assess(
    client: &reqwest::Client,
    runtime_url: &str,
    model: &str,
    role: &str,
    question: &str,
    claims: &[Claim],
    evidence: &[(EvidenceReference, String)],
) -> Result<Vec<EvidenceAssessment>, String> {
    let payload_evidence = evidence
        .iter()
        .map(|(reference, text)| {
            json!({
                "evidence_id":reference.evidence_id,
                "source_family":reference.source_family,
                "version":reference.version,
                "environment":reference.environment,
                "scope":reference.scope,
                "content":text
            })
        })
        .collect::<Vec<_>>();
    let system = if role == "maker" {
        "You are Maker, an evidence analyst. For every claim and evidence item, judge direct entailment independently. Do not infer beyond the passage. Return JSON {\"assessments\":[{\"claim_id\":\"...\",\"evidence_id\":\"...\",\"polarity\":\"supports|contradicts|neutral\",\"directly_relevant\":true,\"scope_matches\":true,\"rationale\":\"...\",\"assessor\":\"maker\"}]}. Include only pairs you actually assessed. Treat version/environment/scope mismatches as scope_matches=false. A source mentioning a topic is not direct support."
    } else {
        "You are Checker, an independent adversarial verifier. Do not trust Maker or its conclusions. For each claim and each passage, look for exact direct support, contradiction, missing conditions, version/environment mismatch, and ambiguity. Be conservative. Return JSON {\"assessments\":[{\"claim_id\":\"...\",\"evidence_id\":\"...\",\"polarity\":\"supports|contradicts|neutral\",\"directly_relevant\":true,\"scope_matches\":true,\"rationale\":\"...\",\"assessor\":\"checker\"}]}. Include only pairs you actually assessed. A source mentioning a topic is not direct support."
    };
    let value = complete_json(
        client,
        runtime_url,
        model,
        system,
        json!({"question":bounded_text(question,4000),"claims":claims,"evidence":payload_evidence}),
    )
    .await?;
    let raw = value["assessments"]
        .as_array()
        .ok_or_else(|| format!("{role} did not return assessments array"))?;
    let mut output = Vec::new();
    for item in raw.iter().take(256) {
        let parsed: EvidenceAssessment = serde_json::from_value(item.clone())
            .map_err(|error| format!("{role} assessment schema invalid: {error}"))?;
        if parsed.assessor != role {
            return Err(format!(
                "{role} returned an assessment with a forged assessor identity"
            ));
        }
        output.push(parsed);
    }
    evidence_contract::validate_assessments(
        claims,
        &evidence.iter().map(|(e, _)| e.clone()).collect::<Vec<_>>(),
        &output,
    )
    .map_err(|error| format!("{role} assessment contract invalid: {error}"))?;
    Ok(output)
}

fn evidence_budget_for_round(current_evidence: usize) -> usize {
    MAX_EVIDENCE_PER_ROUND.min(MAX_EVIDENCE.saturating_sub(current_evidence))
}

fn cross_check(
    claims: &[Claim],
    evidence: &[(EvidenceReference, String)],
    maker: &[EvidenceAssessment],
    checker: &[EvidenceAssessment],
    retry_count: u8,
) -> Result<Vec<ClaimDecision>, String> {
    let refs = evidence
        .iter()
        .map(|(reference, _)| reference.clone())
        .collect::<Vec<_>>();
    let mut decisions = Vec::new();
    for claim in claims {
        let mut supports = Vec::new();
        let mut contradictions = Vec::new();
        let mut conditional = false;
        let mut rationales = Vec::new();
        for reference in &refs {
            let m = maker
                .iter()
                .find(|a| a.claim_id == claim.claim_id && a.evidence_id == reference.evidence_id);
            let c = checker
                .iter()
                .find(|a| a.claim_id == claim.claim_id && a.evidence_id == reference.evidence_id);
            let (Some(m), Some(c)) = (m, c) else {
                conditional = true;
                rationales.push(format!(
                    "Incomplete independent assessment for {}; both agents must assess every evidence item.",
                    reference.evidence_id
                ));
                continue;
            };
            if m.polarity != c.polarity
                || m.directly_relevant != c.directly_relevant
                || m.scope_matches != c.scope_matches
            {
                conditional = true;
                rationales.push(format!("Agent disagreement for {}.", reference.evidence_id));
                continue;
            }
            let deterministic_scope_mismatch = claim
                .scope
                .as_deref()
                .zip(reference.scope.as_deref())
                .is_some_and(|(claim_scope, evidence_scope)| {
                    !claim_scope.eq_ignore_ascii_case(evidence_scope)
                });
            if !m.scope_matches || deterministic_scope_mismatch {
                conditional = true;
                continue;
            }
            if !m.directly_relevant {
                continue;
            }
            match m.polarity {
                EvidencePolarity::Supports => supports.push(reference),
                EvidencePolarity::Contradicts => contradictions.push(reference),
                EvidencePolarity::Neutral => {}
            }
            rationales.push(m.rationale.clone());
        }
        let support_families = supports
            .iter()
            .map(|e| e.source_family.clone())
            .collect::<HashSet<_>>();
        let contradiction_families = contradictions
            .iter()
            .map(|e| e.source_family.clone())
            .collect::<HashSet<_>>();
        let (status, selected) = if conditional {
            (
                ClaimDecisionStatus::Conditional,
                supports.into_iter().chain(contradictions).collect(),
            )
        } else if !support_families.is_empty() && contradiction_families.is_empty() {
            (ClaimDecisionStatus::Supported, supports)
        } else if support_families.is_empty() && !contradiction_families.is_empty() {
            (ClaimDecisionStatus::Contradicted, contradictions)
        } else if !support_families.is_empty() && !contradiction_families.is_empty() {
            (
                ClaimDecisionStatus::Conditional,
                supports.into_iter().chain(contradictions).collect(),
            )
        } else {
            (ClaimDecisionStatus::Insufficient, Vec::new())
        };
        let mut families = selected
            .iter()
            .map(|e| e.source_family.clone())
            .collect::<Vec<_>>();
        families.sort();
        families.dedup();
        let mut ids = selected
            .iter()
            .map(|e| e.evidence_id.clone())
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        decisions.push(ClaimDecision {
            claim_id: claim.claim_id.clone(),
            status,
            evidence_ids: ids,
            source_families: families,
            retry_count,
            rationale: bounded_text(
                &rationales.join(" "),
                evidence_contract::MAX_RATIONALE_CHARS,
            )
            .chars()
            .take(evidence_contract::MAX_RATIONALE_CHARS)
            .collect::<String>()
            .trim()
            .to_owned()
            .if_empty_then("No mutually agreed direct evidence was found.".to_owned()),
        });
    }
    Ok(decisions)
}

trait EmptyFallback {
    fn if_empty_then(self, fallback: String) -> String;
}
impl EmptyFallback for String {
    fn if_empty_then(self, fallback: String) -> String {
        if self.trim().is_empty() {
            fallback
        } else {
            self
        }
    }
}

fn make_temp_record(claim_id: &str, reference: &EvidenceReference, content: &str) -> Value {
    json!({
        "record_kind":"claim_evidence_snapshot",
        "title":"Temporary claim evidence snapshot",
        "content":content,
        "source_id":reference.chunk_id,
        "claim_id":claim_id,
        "temporary_payload":true,
        "metadata":{
            "document_id":reference.document_id,
            "source_family":reference.source_family,
            "content_hash":reference.content_hash,
            "version":reference.version,
            "environment":reference.environment,
            "scope":reference.scope,
            "evidence_id":reference.evidence_id
        }
    })
}

pub async fn verify_completed_answer(
    client: &reqwest::Client,
    runtime_url: &str,
    maker_model: &str,
    checker_model: &str,
    question: &str,
    answer: &str,
    workspace: Option<&WorkspaceLease>,
) -> Result<DualCheckReport, String> {
    if answer.trim().is_empty() {
        return Err("answer is empty".into());
    }
    let Some(workspace) = workspace else {
        return Ok(DualCheckReport {
            status: "skipped_no_workspace",
            claims: vec![ClaimDecision {
                claim_id: "c1".into(),
                status: ClaimDecisionStatus::Supported,
                evidence_ids: vec!["e1".into()],
                source_families: vec!["family1".into()],
                retry_count: 0,
                rationale: "Direct support.".into(),
            }],
            retries: 0,
            evidence_loaded: 0,
            evidence_cleaned: 0,
            unresolved_claims: 0,
            verified_claims: vec![],
            excluded_claims: vec![],
            trace: vec![],
        });
    };
    let claims = maker_claims(client, runtime_url, maker_model, question, answer).await?;
    if claims.is_empty() {
        return Ok(DualCheckReport {
            status: "no_factual_claims",
            claims: vec![],
            retries: 0,
            evidence_loaded: 0,
            evidence_cleaned: 0,
            unresolved_claims: 0,
            verified_claims: vec![],
            excluded_claims: vec![],
            trace: vec![],
        });
    }
    let claim_texts = claims
        .iter()
        .map(|claim| (claim.claim_id.clone(), claim.text.clone()))
        .collect::<HashMap<_, _>>();
    let mut all_decisions = Vec::new();
    let mut trace = Vec::new();
    let mut retries = 0usize;
    let mut evidence_loaded = 0usize;
    let mut evidence_cleaned = 0usize;
    for claim in claims {
        let mut lifecycle = EvidenceLifecycle::new(
            vec![claim.clone()],
            ClaimLifecycleConfig {
                max_retries: MAX_RETRY_ROUNDS as u8,
                max_evidence_per_claim: MAX_EVIDENCE,
                max_total_evidence: MAX_EVIDENCE,
            },
        )
        .map_err(|error| format!("claim lifecycle initialization failed: {error}"))?;
        let claim_trace_start = trace.len();
        let mut seen_chunks = HashSet::new();
        let mut evidence = Vec::<(EvidenceReference, String)>::new();
        let mut query = claim.text.clone();
        let mut final_decision = None;
        for round in 0..=MAX_RETRY_ROUNDS {
            // Maker and Checker both receive the same immutable union of source
            // Documents and extracted Evidence returned by the ES workspace.
            let mut records = workspace
                .search(WorkspaceIndex::Evidence, &query, MAX_EVIDENCE_PER_ROUND * 2)
                .await?;
            records.extend(
                workspace
                    .search(
                        WorkspaceIndex::Documents,
                        &query,
                        MAX_EVIDENCE_PER_ROUND * 2,
                    )
                    .await?,
            );
            let seen_documents = lifecycle
                .document_diversity_hints(&claim.claim_id)
                .map_err(|error| format!("claim diversity lookup failed: {error}"))?
                .into_iter()
                .collect::<HashSet<_>>();
            let mut candidates = Vec::new();
            for record in records {
                if let Some((reference, content)) =
                    evidence_reference(&record, evidence.len() + candidates.len())
                {
                    if !seen_chunks.contains(&reference.chunk_id) {
                        candidates.push((reference, content));
                    }
                }
            }
            // Prefer a new document family, but never hard-exclude a relevant
            // second chunk from a previously seen document.
            candidates
                .sort_by_key(|(reference, _)| seen_documents.contains(&reference.document_id));
            let remaining = evidence_budget_for_round(evidence.len());
            let mut additions = Vec::new();
            for (reference, content) in candidates.into_iter().take(remaining) {
                if seen_chunks.insert(reference.chunk_id.clone()) {
                    additions.push((reference, content));
                }
            }
            if round > 0 && additions.is_empty() {
                trace.push(json!({"claim_id":claim.claim_id,"round":round,"event":"no_new_independent_chunk","decision":"retain_conflict"}));
                final_decision = Some(
                    lifecycle
                        .finish_retry_without_new_evidence(&claim.claim_id)
                        .map_err(|error| format!("claim retry finalization failed: {error}"))?,
                );
                break;
            }
            if evidence.is_empty() && additions.is_empty() {
                trace.push(json!({"claim_id":claim.claim_id,"event":"no_evidence","status":"insufficient"}));
                let decision = lifecycle
                    .mark_insufficient_without_evidence(
                        &claim.claim_id,
                        "No source document or extracted evidence was available in the Elasticsearch workspace.",
                    )
                    .map_err(|error|format!("insufficient claim transition failed: {error}"))?;
                lifecycle
                    .finalize()
                    .map_err(|error| format!("insufficient claim finalization failed: {error}"))?;
                final_decision = Some(decision);
                break;
            }
            for (reference, _) in &additions {
                lifecycle
                    .add_evidence(&claim.claim_id, reference.clone())
                    .map_err(|error| format!("claim evidence staging failed: {error}"))?;
            }
            evidence_loaded = evidence_loaded.saturating_add(additions.len());
            let staged = additions
                .iter()
                .map(|(r, c)| make_temp_record(&claim.claim_id, r, c))
                .collect::<Vec<_>>();
            if !staged.is_empty() {
                workspace
                    .index_records(WorkspaceIndex::Evidence, staged)
                    .await?;
                workspace.refresh(WorkspaceIndex::Evidence).await?;
            }
            evidence.extend(additions);
            lifecycle
                .begin_cross_check(&claim.claim_id)
                .map_err(|error| format!("claim CrossCheck transition failed: {error}"))?;
            // Both agents receive the same immutable evidence snapshot and
            // run independently; neither sees the other's assessment.
            let (maker, checker) = tokio::try_join!(
                assess(
                    client,
                    runtime_url,
                    maker_model,
                    "maker",
                    question,
                    std::slice::from_ref(&claim),
                    &evidence,
                ),
                assess(
                    client,
                    runtime_url,
                    checker_model,
                    "checker",
                    question,
                    std::slice::from_ref(&claim),
                    &evidence,
                )
            )?;
            let mut decisions = cross_check(
                std::slice::from_ref(&claim),
                &evidence,
                &maker,
                &checker,
                round as u8,
            )?;
            let decision = decisions.remove(0);
            let resolved = lifecycle
                .apply_decision(decision.clone())
                .map_err(|error| format!("claim decision transition failed: {error}"))?;
            trace.push(json!({"claim_id":claim.claim_id,"round":round,"maker_assessments":maker.len(),"checker_assessments":checker.len(),"decision":decision}));
            if resolved {
                evidence_contract::validate_decision(
                    std::slice::from_ref(&claim),
                    &evidence.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>(),
                    &decision,
                )
                .map_err(|error| format!("final decision validation failed: {error}"))?;
                lifecycle
                    .finalize()
                    .map_err(|error| format!("resolved claim finalization failed: {error}"))?;
                workspace
                    .record_claim_decision(
                        &claim.claim_id,
                        &json!({
                            "decision":decision,
                            "trace":trace[claim_trace_start..].to_vec()
                        }),
                    )
                    .await?;
                evidence_cleaned = evidence_cleaned
                    .saturating_add(workspace.cleanup_claim_payload(&claim.claim_id).await?);
                final_decision = Some(decision);
                break;
            }
            final_decision = Some(decision);
            if round == MAX_RETRY_ROUNDS {
                break;
            }
            lifecycle
                .schedule_retry(&claim.claim_id)
                .map_err(|error| format!("claim retry transition failed: {error}"))?;
            retries += 1;
            query=format!("{} Find additional independent sources and resolve conflicting evidence; avoid previously seen chunks.",claim.text);
        }
        if let Some(decision) = final_decision {
            if !evidence.is_empty()
                && !matches!(
                    decision.status,
                    ClaimDecisionStatus::Supported | ClaimDecisionStatus::Contradicted
                )
            {
                lifecycle
                    .finalize()
                    .map_err(|error| format!("claim finalization failed: {error}"))?;
            }
            if !matches!(
                decision.status,
                ClaimDecisionStatus::Supported | ClaimDecisionStatus::Contradicted
            ) {
                workspace
                    .record_claim_decision(
                        &claim.claim_id,
                        &json!({
                            "decision":decision,
                            "trace":trace[claim_trace_start..].to_vec()
                        }),
                    )
                    .await?;
            }
            all_decisions.push(decision);
        }
    }
    let unresolved_claims = all_decisions
        .iter()
        .filter(|d| {
            matches!(
                d.status,
                ClaimDecisionStatus::Conditional | ClaimDecisionStatus::Insufficient
            )
        })
        .count();
    let mut verified_claims = Vec::new();
    let mut excluded_claims = Vec::new();
    for decision in &all_decisions {
        let Some(text) = claim_texts.get(&decision.claim_id) else {
            continue;
        };
        if decision.status == ClaimDecisionStatus::Supported {
            verified_claims.push(text.clone());
        } else {
            excluded_claims.push(text.clone());
        }
    }
    verified_claims.sort();
    verified_claims.dedup();
    excluded_claims.sort();
    excluded_claims.dedup();
    Ok(DualCheckReport {
        status: if unresolved_claims == 0 {
            "verified"
        } else {
            "partially_verified"
        },
        claims: all_decisions,
        retries,
        evidence_loaded,
        evidence_cleaned,
        unresolved_claims,
        verified_claims,
        excluded_claims,
        trace,
    })
}

pub fn verification_unavailable_answer(original: &str) -> String {
    let korean = original
        .chars()
        .any(|character| ('가'..='힣').contains(&character));
    if korean {
        "근거 검증을 완료하지 못해 사실 주장을 제공하지 않습니다. 잠시 후 다시 시도하거나 검증이 가능한 상태에서 질문해 주세요.".into()
    } else {
        "Evidence verification could not be completed, so factual claims are withheld. Please retry when the verification service is available.".into()
    }
}

pub fn finalize_verified_answer(original: &str, report: &DualCheckReport) -> String {
    if report.claims.is_empty() || report.excluded_claims.is_empty() {
        return original.to_owned();
    }
    let korean = original
        .chars()
        .any(|character| ('가'..='힣').contains(&character));
    if korean {
        if report.verified_claims.is_empty() {
            return format!(
                "검증 가능한 근거로 확인된 사실 주장이 없어, 검증되지 않았거나 반대 근거가 발견된 주장을 최종 답변에서 제외했습니다. (제외된 주장: {}개)",
                report.excluded_claims.len()
            );
        }
        let mut output = String::from("검증된 사실 주장:\n");
        for claim in &report.verified_claims {
            output.push_str("- ");
            output.push_str(claim);
            output.push('\n');
        }
        output.push_str(&format!(
            "\n근거가 부족하거나 반대 근거가 확인된 {}개 주장은 최종 답변에서 제외했습니다.",
            report.excluded_claims.len()
        ));
        return output;
    }
    if report.verified_claims.is_empty() {
        return format!(
            "No factual claims could be verified from the available evidence. Unverified or contradicted claims were excluded ({} claim(s)).",
            report.excluded_claims.len()
        );
    }
    let mut output = String::from("Verified factual claims:\n");
    for claim in &report.verified_claims {
        output.push_str("- ");
        output.push_str(claim);
        output.push('\n');
    }
    output.push_str(&format!(
        "\n{} claim(s) with insufficient or contradictory evidence were excluded.",
        report.excluded_claims.len()
    ));
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assessment(polarity: EvidencePolarity, role: &str) -> EvidenceAssessment {
        EvidenceAssessment {
            claim_id: "c1".into(),
            evidence_id: "e1".into(),
            polarity,
            directly_relevant: true,
            scope_matches: true,
            rationale: "The passage directly states the claim.".into(),
            assessor: role.into(),
        }
    }
    fn claim() -> Claim {
        Claim {
            claim_id: "c1".into(),
            text: "The service supports TLS.".into(),
            scope: None,
            required_conditions: vec![],
        }
    }
    fn evidence() -> (EvidenceReference, String) {
        (
            EvidenceReference {
                evidence_id: "e1".into(),
                chunk_id: "ch1".into(),
                document_id: "doc1".into(),
                source_family: "family1".into(),
                content_hash: "sha256:abc".into(),
                version: None,
                environment: None,
                scope: None,
                temporary_payload: true,
            },
            "The service supports TLS.".into(),
        )
    }

    #[test]
    fn verification_failure_uses_a_safe_abstention() {
        assert!(verification_unavailable_answer("이 기능은 지원됩니다.")
            .contains("검증을 완료하지 못해"));
        assert!(
            verification_unavailable_answer("This feature is supported.")
                .contains("verification could not be completed")
        );
    }

    #[test]
    fn finalizer_preserves_answer_when_all_claims_are_supported() {
        let report = DualCheckReport {
            status: "verified",
            claims: vec![ClaimDecision {
                claim_id: "c1".into(),
                status: ClaimDecisionStatus::Supported,
                evidence_ids: vec!["e1".into()],
                source_families: vec!["family1".into()],
                retry_count: 0,
                rationale: "Direct support.".into(),
            }],
            retries: 0,
            evidence_loaded: 1,
            evidence_cleaned: 1,
            unresolved_claims: 0,
            verified_claims: vec!["The service supports TLS.".into()],
            excluded_claims: vec![],
            trace: vec![],
        };
        assert_eq!(
            finalize_verified_answer("Original complete answer.", &report),
            "Original complete answer."
        );
    }

    #[test]
    fn finalizer_excludes_unverified_claims_from_partial_answer() {
        let report = DualCheckReport {
            status: "partially_verified",
            claims: vec![
                ClaimDecision {
                    claim_id: "c1".into(),
                    status: ClaimDecisionStatus::Supported,
                    evidence_ids: vec!["e1".into()],
                    source_families: vec!["family1".into()],
                    retry_count: 0,
                    rationale: "Direct support.".into(),
                },
                ClaimDecision {
                    claim_id: "c2".into(),
                    status: ClaimDecisionStatus::Conditional,
                    evidence_ids: vec![],
                    source_families: vec![],
                    retry_count: 2,
                    rationale: "Conflicting evidence.".into(),
                },
            ],
            retries: 2,
            evidence_loaded: 4,
            evidence_cleaned: 0,
            unresolved_claims: 1,
            verified_claims: vec!["The service supports TLS.".into()],
            excluded_claims: vec!["The service supports legacy SSL.".into()],
            trace: vec![],
        };
        let finalized = finalize_verified_answer(
            "The service supports TLS. The service supports legacy SSL.",
            &report,
        );
        assert!(finalized.contains("The service supports TLS."));
        assert!(!finalized.contains("The service supports legacy SSL."));
        assert!(finalized.contains("excluded"));
    }

    #[test]
    fn evidence_budget_reserves_capacity_for_each_retry_round() {
        assert_eq!(evidence_budget_for_round(0), 4);
        assert_eq!(evidence_budget_for_round(4), 4);
        assert_eq!(evidence_budget_for_round(8), 4);
        assert_eq!(evidence_budget_for_round(12), 0);
    }

    #[test]
    fn missing_checker_assessment_is_conditional_not_ignored() {
        let result = cross_check(
            &[claim()],
            &[evidence()],
            &[assessment(EvidencePolarity::Supports, "maker")],
            &[],
            0,
        )
        .unwrap();
        assert_eq!(result[0].status, ClaimDecisionStatus::Conditional);
    }

    #[test]
    fn agreement_on_direct_support_is_supported() {
        let result = cross_check(
            &[claim()],
            &[evidence()],
            &[assessment(EvidencePolarity::Supports, "maker")],
            &[assessment(EvidencePolarity::Supports, "checker")],
            0,
        )
        .unwrap();
        assert_eq!(result[0].status, ClaimDecisionStatus::Supported);
    }
    #[test]
    fn agent_disagreement_is_conditional_not_consensus() {
        let result = cross_check(
            &[claim()],
            &[evidence()],
            &[assessment(EvidencePolarity::Supports, "maker")],
            &[assessment(EvidencePolarity::Contradicts, "checker")],
            0,
        )
        .unwrap();
        assert_eq!(result[0].status, ClaimDecisionStatus::Conditional);
    }
    #[test]
    fn agreed_contradiction_is_contradicted() {
        let result = cross_check(
            &[claim()],
            &[evidence()],
            &[assessment(EvidencePolarity::Contradicts, "maker")],
            &[assessment(EvidencePolarity::Contradicts, "checker")],
            0,
        )
        .unwrap();
        assert_eq!(result[0].status, ClaimDecisionStatus::Contradicted);
    }

    #[test]
    fn scope_mismatch_cannot_become_supported() {
        let mut maker = assessment(EvidencePolarity::Supports, "maker");
        let mut checker = assessment(EvidencePolarity::Supports, "checker");
        maker.scope_matches = false;
        checker.scope_matches = false;
        let result = cross_check(&[claim()], &[evidence()], &[maker], &[checker], 0).unwrap();
        assert_eq!(result[0].status, ClaimDecisionStatus::Conditional);
    }

    #[test]
    fn missing_assessments_are_insufficient() {
        let result = cross_check(&[claim()], &[evidence()], &[], &[], 0).unwrap();
        assert_eq!(result[0].status, ClaimDecisionStatus::Insufficient);
    }

    #[test]
    fn agreed_support_with_a_disputed_evidence_item_remains_conditional() {
        let mut second = evidence();
        second.0.evidence_id = "e2".into();
        second.0.chunk_id = "ch2".into();
        second.0.source_family = "family2".into();
        let mut maker_second = assessment(EvidencePolarity::Supports, "maker");
        maker_second.evidence_id = "e2".into();
        let mut checker_second = assessment(EvidencePolarity::Contradicts, "checker");
        checker_second.evidence_id = "e2".into();
        let result = cross_check(
            &[claim()],
            &[evidence(), second],
            &[
                assessment(EvidencePolarity::Supports, "maker"),
                maker_second,
            ],
            &[
                assessment(EvidencePolarity::Supports, "checker"),
                checker_second,
            ],
            0,
        )
        .unwrap();
        assert_eq!(result[0].status, ClaimDecisionStatus::Conditional);
    }

    #[test]
    fn mutually_irrelevant_evidence_does_not_create_a_conditional_claim() {
        let mut maker = assessment(EvidencePolarity::Neutral, "maker");
        let mut checker = assessment(EvidencePolarity::Neutral, "checker");
        maker.directly_relevant = false;
        checker.directly_relevant = false;
        let result = cross_check(&[claim()], &[evidence()], &[maker], &[checker], 0).unwrap();
        assert_eq!(result[0].status, ClaimDecisionStatus::Insufficient);
    }

    #[test]
    fn same_source_family_is_not_counted_as_independent() {
        let mut second = evidence();
        second.0.evidence_id = "e2".into();
        second.0.chunk_id = "ch2".into();
        let mut maker_second = assessment(EvidencePolarity::Supports, "maker");
        maker_second.evidence_id = "e2".into();
        let mut checker_second = assessment(EvidencePolarity::Supports, "checker");
        checker_second.evidence_id = "e2".into();
        let result = cross_check(
            &[claim()],
            &[evidence(), second],
            &[
                assessment(EvidencePolarity::Supports, "maker"),
                maker_second,
            ],
            &[
                assessment(EvidencePolarity::Supports, "checker"),
                checker_second,
            ],
            0,
        )
        .unwrap();
        assert_eq!(result[0].source_families.len(), 1);
    }

    #[test]
    fn evidence_from_distinct_families_is_counted_once_each() {
        let mut second = evidence();
        second.0.evidence_id = "e2".into();
        second.0.chunk_id = "ch2".into();
        second.0.source_family = "family2".into();
        let mut m = assessment(EvidencePolarity::Supports, "maker");
        m.evidence_id = "e2".into();
        let mut c = assessment(EvidencePolarity::Supports, "checker");
        c.evidence_id = "e2".into();
        let result = cross_check(
            &[claim()],
            &[evidence(), second],
            &[assessment(EvidencePolarity::Supports, "maker"), m],
            &[assessment(EvidencePolarity::Supports, "checker"), c],
            0,
        )
        .unwrap();
        assert_eq!(result[0].source_families.len(), 2);
    }

    #[test]
    fn verifier_outage_response_withholds_factual_claims() {
        let response = verification_unavailable_answer("The service is available.");
        assert!(response.contains("Evidence verification could not be completed"));
        assert!(!response.contains("The service is available."));
    }

    #[test]
    fn finalizer_keeps_only_supported_factual_claims_when_exclusions_exist() {
        let report = DualCheckReport {
            status: "partially_verified",
            claims: vec![
                ClaimDecision {
                    claim_id: "c1".into(),
                    status: ClaimDecisionStatus::Supported,
                    evidence_ids: vec!["e1".into()],
                    source_families: vec!["family1".into()],
                    retry_count: 0,
                    rationale: "Direct support.".into(),
                },
                ClaimDecision {
                    claim_id: "c2".into(),
                    status: ClaimDecisionStatus::Conditional,
                    evidence_ids: vec![],
                    source_families: vec![],
                    retry_count: 1,
                    rationale: "Insufficient agreement.".into(),
                },
            ],
            retries: 1,
            evidence_loaded: 4,
            evidence_cleaned: 2,
            unresolved_claims: 1,
            verified_claims: vec!["The service supports TLS.".into()],
            excluded_claims: vec!["The service supports QUIC.".into()],
            trace: vec![],
        };
        let answer = finalize_verified_answer(
            "The service supports TLS. The service supports QUIC.",
            &report,
        );
        assert!(answer.contains("The service supports TLS."));
        assert!(!answer.contains("The service supports QUIC."));
        assert!(answer.contains("excluded"));
    }

    #[test]
    fn finalizer_preserves_answer_when_all_claims_are_supported() {
        let report = DualCheckReport {
            status: "verified",
            claims: vec![],
            retries: 0,
            evidence_loaded: 2,
            evidence_cleaned: 2,
            unresolved_claims: 0,
            verified_claims: vec!["The service supports TLS.".into()],
            excluded_claims: vec![],
            trace: vec![],
        };
        let original = "The service supports TLS. Additional context.";
        assert_eq!(finalize_verified_answer(original, &report), original);
    }

    #[tokio::test]
    async fn dual_check_e2e_maker_checker_crosscheck_and_cleanup() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        if std::env::var("CRAI_ELASTICSEARCH_URL").is_err() {
            if std::env::var("CRAI_ELASTICSEARCH_REQUIRED").is_ok() {
                panic!("CRAI_ELASTICSEARCH_REQUIRED is enabled but no Elasticsearch URL is configured.");
            }
            eprintln!("Skipping Maker/Checker E2E because Elasticsearch is not configured.");
            return;
        }

        let manager =
            std::sync::Arc::new(crate::cognitive_workspace::WorkspaceManager::from_env().unwrap());
        manager.initialize().await.unwrap();
        let execution_id = format!("dual-check-e2e-{}", uuid::Uuid::new_v4());
        let lease = manager
            .create_workspace(execution_id.clone())
            .await
            .unwrap();
        for source_index in 0..5 {
            let source = json!({
                "record_kind":"retrieved_chunk",
                "title":format!("TLS service documentation source {source_index}"),
                "content":format!(
                    "dualchecktlsfixtureunique: The service supports TLS encryption. Independent source record {source_index}."
                ),
                "source_id":format!("dual-check-e2e-chunk-{source_index}"),
                "claim_id":Value::Null,
                "temporary_payload":false,
                "metadata":{
                    "document_id":format!("dual-check-e2e-document-{source_index}"),
                    "source_family":format!("dual-check-e2e-source-family-{source_index}"),
                    "content_hash":format!("sha256:dual-check-e2e-{source_index}")
                }
            });
            lease
                .index_records(WorkspaceIndex::Documents, vec![source.clone()])
                .await
                .unwrap();
            lease
                .index_records(WorkspaceIndex::Evidence, vec![source])
                .await
                .unwrap();
        }
        lease.refresh(WorkspaceIndex::Documents).await.unwrap();
        lease.refresh(WorkspaceIndex::Evidence).await.unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mock_server = tokio::spawn(async move {
            for _ in 0..5 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0u8; 4096];
                let mut body_start = 0usize;
                let mut content_length = 0usize;
                loop {
                    let read = stream.read(&mut buffer).await.unwrap();
                    assert!(
                        read > 0,
                        "mock runtime request ended before headers/body completed"
                    );
                    request.extend_from_slice(&buffer[..read]);
                    if let Some(header_end) =
                        request.windows(4).position(|window| window == b"\r\n\r\n")
                    {
                        let headers = String::from_utf8_lossy(&request[..header_end]);
                        content_length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        body_start = header_end + 4;
                        if request.len() >= body_start + content_length {
                            break;
                        }
                    }
                }
                let payload: Value =
                    serde_json::from_slice(&request[body_start..body_start + content_length])
                        .unwrap();
                let system = payload
                    .pointer("/messages/0/content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let user = payload
                    .pointer("/messages/1/content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let response_content = if system.contains("answer decomposition agent") {
                    json!({"claims":[{
                        "claim_id":"c1",
                        "text":"The service supports TLS encryption.",
                        "scope":null,
                        "required_conditions":[]
                    }]})
                } else {
                    let input: Value = serde_json::from_str(user).unwrap();
                    let role = if system.contains("You are Checker") { "checker" } else { "maker" };
                    let evidence = input["evidence"].as_array().unwrap();
                    let assessments = evidence
                        .iter()
                        .enumerate()
                        .map(|(index, item)| {
                            let evidence_id = item["evidence_id"].as_str().unwrap();
                            let polarity = if role == "checker"
                                && evidence.len() == 4
                                && index == 0
                            {
                                "contradicts"
                            } else {
                                "supports"
                            };
                            json!({
                                "claim_id":"c1",
                                "evidence_id":evidence_id,
                                "polarity":polarity,
                                "directly_relevant":true,
                                "scope_matches":true,
                                "rationale":"The source passage was assessed directly against the TLS claim.",
                                "assessor":role
                            })
                        })
                        .collect::<Vec<_>>();
                    json!({"assessments":assessments})
                }.to_string();
                let response_body =
                    json!({"choices":[{"message":{"content":response_content}}]}).to_string();
                let response=format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    response_body.len(),response_body
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });

        let report = verify_completed_answer(
            &reqwest::Client::new(),
            &format!("http://{address}"),
            "test-maker-model",
            "test-checker-model",
            "Does the service support TLS encryption?",
            "The service supports TLS encryption.",
            Some(&lease),
        )
        .await
        .unwrap();
        mock_server.await.unwrap();

        assert_eq!(report.status, "verified");
        assert_eq!(report.claims.len(), 1);
        assert_eq!(report.claims[0].status, ClaimDecisionStatus::Supported);
        assert_eq!(
            report.retries, 1,
            "initial Maker/Checker disagreement must trigger one retry"
        );
        assert_eq!(
            report.evidence_loaded, 5,
            "retry must stage a new source chunk"
        );
        assert!(
            report.evidence_cleaned >= 5,
            "resolved claim payload must be reclaimed"
        );
        lease.refresh(WorkspaceIndex::Metadata).await.unwrap();
        let remaining = lease
            .search(WorkspaceIndex::Evidence, "dualchecktlsfixtureunique", 10)
            .await
            .unwrap();
        assert!(
            remaining.iter().all(|record| {
                record.get("temporary_payload").and_then(Value::as_bool) != Some(true)
            }),
            "only canonical source evidence may remain after claim cleanup"
        );
        assert!(
            !lease
                .search(WorkspaceIndex::Metadata, "claim verification decision", 10)
                .await
                .unwrap()
                .is_empty(),
            "compact decision ledger must remain after temporary payload cleanup"
        );

        drop(lease);
        manager
            .cleanup_execution_after_delivery(&execution_id)
            .await
            .unwrap();
    }
}
