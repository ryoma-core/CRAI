//! Evidence-backed dual verification for completed non-streaming Chat responses.
//!
//! Maker and Checker receive the same immutable evidence snapshot but use
//! separate prompts and independent model calls. Deterministic CrossCheck is
//! authoritative: model agreement alone never establishes support.
use serde_json::{json, Value};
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
    pub trace: Vec<Value>,
}

fn record_source(record: &Value) -> &Value {
    record.get("_source").unwrap_or(record)
}

fn field_text<'a>(record: &'a Value, field: &str) -> Option<&'a str> {
    record_source(record).get(field).and_then(Value::as_str)
}

fn bounded_text(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn evidence_reference(record: &Value, index: usize) -> Option<(EvidenceReference, String)> {
    let source = record_source(record);
    let content = source.get("content").and_then(Value::as_str)?;
    if content.trim().is_empty() {
        return None;
    }
    let chunk_id = source.get("source_id")
        .or_else(|| source.get("chunk_id"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let document_id = source.get("metadata")
        .and_then(|m| m.get("document_id"))
        .and_then(Value::as_str)
        .or_else(|| source.get("document_id").and_then(Value::as_str))
        .unwrap_or(chunk_id);
    if chunk_id.is_empty() || document_id.is_empty() {
        return None;
    }
    let family = source.get("metadata")
        .and_then(|m| m.get("source_family"))
        .and_then(Value::as_str)
        .unwrap_or(document_id);
    let hash = source.get("metadata")
        .and_then(|m| m.get("content_hash"))
        .and_then(Value::as_str)
        .unwrap_or(chunk_id);
    let evidence_id = format!("dual-{}-{}", index, &hex::encode(sha2::Sha256::digest(content.as_bytes()))[..16]);
    Some((EvidenceReference {
        evidence_id,
        chunk_id: chunk_id.to_owned(),
        document_id: document_id.to_owned(),
        source_family: family.to_owned(),
        content_hash: hash.to_owned(),
        version: source.get("metadata").and_then(|m| m.get("version")).and_then(Value::as_str).map(str::to_owned),
        environment: source.get("metadata").and_then(|m| m.get("environment")).and_then(Value::as_str).map(str::to_owned),
        scope: source.get("metadata").and_then(|m| m.get("scope")).and_then(Value::as_str).map(str::to_owned),
        temporary_payload: true,
    }, bounded_text(content, MAX_EVIDENCE_TEXT_CHARS)))
}

async fn complete_json(
    client: &reqwest::Client,
    runtime_url: &str,
    model: &str,
    system: &str,
    input: Value,
) -> Result<Value, String> {
    let response = client
        .post(format!("{}/v1/chat/completions", runtime_url.trim_end_matches('/')))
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
    let response: Value = response.json().await
        .map_err(|error| format!("dual-check response JSON invalid: {error}"))?;
    let content = response.pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| "dual-check model response has no message content".to_owned())?;
    let trimmed = content.trim();
    let start = trimmed.find('{').ok_or_else(|| "dual-check response has no JSON object".to_owned())?;
    let end = trimmed.rfind('}').ok_or_else(|| "dual-check response has no JSON object terminator".to_owned())?;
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
    let payload_evidence = evidence.iter().map(|(reference, text)| json!({
        "evidence_id":reference.evidence_id,
        "source_family":reference.source_family,
        "version":reference.version,
        "environment":reference.environment,
        "scope":reference.scope,
        "content":text
    })).collect::<Vec<_>>();
    let system = if role == "maker" {
        "You are Maker, an evidence analyst. For every claim and evidence item, judge direct entailment independently. Do not infer beyond the passage. Return JSON {\"assessments\":[{\"claim_id\":\"...\",\"evidence_id\":\"...\",\"polarity\":\"supports|contradicts|neutral\",\"directly_supports\":true,\"scope_matches\":true,\"rationale\":\"...\",\"assessor\":\"maker\"}]}. Include only pairs you actually assessed. Treat version/environment/scope mismatches as scope_matches=false. A source mentioning a topic is not direct support."
    } else {
        "You are Checker, an independent adversarial verifier. Do not trust Maker or its conclusions. For each claim and each passage, look for exact direct support, contradiction, missing conditions, version/environment mismatch, and ambiguity. Be conservative. Return JSON {\"assessments\":[{\"claim_id\":\"...\",\"evidence_id\":\"...\",\"polarity\":\"supports|contradicts|neutral\",\"directly_supports\":true,\"scope_matches\":true,\"rationale\":\"...\",\"assessor\":\"checker\"}]}. Include only pairs you actually assessed. A source mentioning a topic is not direct support."
    };
    let value = complete_json(
        client, runtime_url, model, system,
        json!({"question":bounded_text(question,4000),"claims":claims,"evidence":payload_evidence}),
    ).await?;
    let raw = value["assessments"].as_array()
        .ok_or_else(|| format!("{role} did not return assessments array"))?;
    let mut output = Vec::new();
    for item in raw.iter().take(256) {
        let parsed: EvidenceAssessment = serde_json::from_value(item.clone())
            .map_err(|error| format!("{role} assessment schema invalid: {error}"))?;
        output.push(parsed);
    }
    evidence_contract::validate_assessments(claims, &evidence.iter().map(|(e,_)|e.clone()).collect::<Vec<_>>(), &output)
        .map_err(|error| format!("{role} assessment contract invalid: {error}"))?;
    Ok(output)
}

fn cross_check(
    claims: &[Claim],
    evidence: &[(EvidenceReference, String)],
    maker: &[EvidenceAssessment],
    checker: &[EvidenceAssessment],
    retry_count: u8,
) -> Result<Vec<ClaimDecision>, String> {
    let refs = evidence.iter().map(|(reference,_)|reference.clone()).collect::<Vec<_>>();
    let mut decisions = Vec::new();
    for claim in claims {
        let mut supports = Vec::new();
        let mut contradictions = Vec::new();
        let mut conditional = false;
        let mut rationales = Vec::new();
        for reference in &refs {
            let m = maker.iter().find(|a|a.claim_id==claim.claim_id&&a.evidence_id==reference.evidence_id);
            let c = checker.iter().find(|a|a.claim_id==claim.claim_id&&a.evidence_id==reference.evidence_id);
            let (Some(m),Some(c))=(m,c) else { continue };
            if m.polarity != c.polarity || m.directly_supports != c.directly_supports || m.scope_matches != c.scope_matches {
                conditional = true;
                rationales.push(format!("Agent disagreement for {}.",reference.evidence_id));
                continue;
            }
            if !m.scope_matches || !m.directly_supports {
                conditional = true;
                continue;
            }
            match m.polarity {
                EvidencePolarity::Supports => supports.push(reference),
                EvidencePolarity::Contradicts => contradictions.push(reference),
                EvidencePolarity::Neutral => {}
            }
            rationales.push(m.rationale.clone());
        }
        let support_families=supports.iter().map(|e|e.source_family.clone()).collect::<HashSet<_>>();
        let contradiction_families=contradictions.iter().map(|e|e.source_family.clone()).collect::<HashSet<_>>();
        let (status, selected) = if !support_families.is_empty() && contradiction_families.is_empty() {
            (ClaimDecisionStatus::Supported,supports)
        } else if support_families.is_empty() && !contradiction_families.is_empty() {
            (ClaimDecisionStatus::Contradicted,contradictions)
        } else if !support_families.is_empty() && !contradiction_families.is_empty() {
            conditional=true;
            (ClaimDecisionStatus::Conditional,supports.into_iter().chain(contradictions).collect())
        } else if conditional {
            (ClaimDecisionStatus::Conditional,Vec::new())
        } else {
            (ClaimDecisionStatus::Insufficient,Vec::new())
        };
        let mut families=selected.iter().map(|e|e.source_family.clone()).collect::<Vec<_>>();
        families.sort();families.dedup();
        let mut ids=selected.iter().map(|e|e.evidence_id.clone()).collect::<Vec<_>>();
        ids.sort();ids.dedup();
        decisions.push(ClaimDecision {
            claim_id:claim.claim_id.clone(),status,evidence_ids:ids,source_families:families,
            retry_count,rationale:bounded_text(&rationales.join(" "),evidence_contract::MAX_RATIONALE_CHARS).chars().take(evidence_contract::MAX_RATIONALE_CHARS).collect::<String>()
                .trim().to_owned().if_empty_then("No mutually agreed direct evidence was found.".to_owned()),
        });
    }
    Ok(decisions)
}

trait EmptyFallback { fn if_empty_then(self, fallback:String)->String; }
impl EmptyFallback for String {
    fn if_empty_then(self,fallback:String)->String { if self.trim().is_empty(){fallback}else{self} }
}

fn make_temp_record(claim_id:&str, reference:&EvidenceReference, content:&str)->Value {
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
    client:&reqwest::Client,
    runtime_url:&str,
    model:&str,
    question:&str,
    answer:&str,
    workspace:Option<&WorkspaceLease>,
)->Result<DualCheckReport,String>{
    if answer.trim().is_empty() { return Err("answer is empty".into()); }
    let Some(workspace)=workspace else {
        return Ok(DualCheckReport{status:"skipped_no_workspace",claims:vec![],retries:0,evidence_loaded:0,evidence_cleaned:0,unresolved_claims:0,trace:vec![]});
    };
    let claims=maker_claims(client,runtime_url,model,question,answer).await?;
    if claims.is_empty() {
        return Ok(DualCheckReport{status:"no_factual_claims",claims:vec![],retries:0,evidence_loaded:0,evidence_cleaned:0,unresolved_claims:0,trace:vec![]});
    }
    let mut all_decisions=Vec::new();
    let mut trace=Vec::new();
    let mut retries=0usize;
    let mut evidence_loaded=0usize;
    let mut evidence_cleaned=0usize;
    for claim in claims {
        let mut seen_chunks=HashSet::new();
        let mut evidence=Vec::<(EvidenceReference,String)>::new();
        let mut query=claim.text.clone();
        for round in 0..=MAX_RETRY_ROUNDS {
            let records=workspace.search(WorkspaceIndex::Evidence,&query,MAX_EVIDENCE*2).await?;
            let mut additions=Vec::new();
            for record in records {
                if let Some((reference,content))=evidence_reference(&record,evidence.len()) {
                    if seen_chunks.insert(reference.chunk_id.clone()) && evidence.len()<MAX_EVIDENCE {
                        additions.push((reference,content));
                    }
                }
                if evidence.len()+additions.len()>=MAX_EVIDENCE {break;}
            }
            if additions.is_empty() && evidence.is_empty() {
                let fallback=workspace.search(WorkspaceIndex::Documents,&query,MAX_EVIDENCE).await?;
                for record in fallback {
                    if let Some((reference,content))=evidence_reference(&record,evidence.len()) {
                        if seen_chunks.insert(reference.chunk_id.clone()) && evidence.len()<MAX_EVIDENCE {
                            additions.push((reference,content));
                        }
                    }
                }
            }
            evidence.extend(additions);
            if evidence.is_empty() { break; }
            evidence_loaded=evidence_loaded.saturating_add(evidence.len());
            let staged=evidence.iter().map(|(r,c)|make_temp_record(&claim.claim_id,r,c)).collect::<Vec<_>>();
            workspace.index_records(WorkspaceIndex::Evidence,staged).await?;
            workspace.refresh(WorkspaceIndex::Evidence).await?;
            let maker=assess(client,runtime_url,model,"maker",question,std::slice::from_ref(&claim),&evidence).await?;
            let checker=assess(client,runtime_url,model,"checker",question,std::slice::from_ref(&claim),&evidence).await?;
            let mut decisions=cross_check(std::slice::from_ref(&claim),&evidence,&maker,&checker,round as u8)?;
            let decision=decisions.remove(0);
            trace.push(json!({"claim_id":claim.claim_id,"round":round,"maker_assessments":maker.len(),"checker_assessments":checker.len(),"decision":decision}));
            if matches!(decision.status,ClaimDecisionStatus::Supported|ClaimDecisionStatus::Contradicted) {
                evidence_contract::validate_decision(std::slice::from_ref(&claim),&evidence.iter().map(|(r,_)|r.clone()).collect::<Vec<_>>(),&decision)
                    .map_err(|error|format!("final decision validation failed: {error}"))?;
                workspace.record_claim_decision(&claim.claim_id,&serde_json::to_value(&decision).map_err(|e|e.to_string())?).await?;
                evidence_cleaned=evidence_cleaned.saturating_add(workspace.cleanup_claim_payload(&claim.claim_id).await?);
                all_decisions.push(decision);
                break;
            }
            if round==MAX_RETRY_ROUNDS {
                workspace.record_claim_decision(&claim.claim_id,&serde_json::to_value(&decision).map_err(|e|e.to_string())?).await?;
                all_decisions.push(decision);
                break;
            }
            retries+=1;
            query=format!("{} Additional independent source, conflicting evidence, version and environment conditions.",claim.text);
            // The next round retains the current bounded conflict snapshot and
            // excludes already-seen chunk IDs. The ES result is merged, never replaced.
        }
    }
    let unresolved_claims=all_decisions.iter().filter(|d|matches!(d.status,ClaimDecisionStatus::Conditional|ClaimDecisionStatus::Insufficient)).count();
    Ok(DualCheckReport{
        status:if unresolved_claims==0{"verified"}else{"partially_verified"},
        claims:all_decisions,retries,evidence_loaded,evidence_cleaned,unresolved_claims,trace
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assessment(polarity:EvidencePolarity,role:&str)->EvidenceAssessment {
        EvidenceAssessment{claim_id:"c1".into(),evidence_id:"e1".into(),polarity,directly_supports:true,scope_matches:true,rationale:"The passage directly states the claim.".into(),assessor:role.into()}
    }
    fn claim()->Claim { Claim{claim_id:"c1".into(),text:"The service supports TLS.".into(),scope:None,required_conditions:vec![]} }
    fn evidence()->(EvidenceReference,String) { (EvidenceReference{evidence_id:"e1".into(),chunk_id:"ch1".into(),document_id:"doc1".into(),source_family:"family1".into(),content_hash:"sha256:abc".into(),version:None,environment:None,scope:None,temporary_payload:true},"The service supports TLS.".into()) }

    #[test]
    fn agreement_on_direct_support_is_supported() {
        let result=cross_check(&[claim()],&[evidence()],&[assessment(EvidencePolarity::Supports,"maker")],&[assessment(EvidencePolarity::Supports,"checker")],0).unwrap();
        assert_eq!(result[0].status,ClaimDecisionStatus::Supported);
    }
    #[test]
    fn agent_disagreement_is_conditional_not_consensus() {
        let result=cross_check(&[claim()],&[evidence()],&[assessment(EvidencePolarity::Supports,"maker")],&[assessment(EvidencePolarity::Contradicts,"checker")],0).unwrap();
        assert_eq!(result[0].status,ClaimDecisionStatus::Conditional);
    }
    #[test]
    fn evidence_from_distinct_families_is_counted_once_each() {
        let mut second=evidence();second.0.evidence_id="e2".into();second.0.chunk_id="ch2".into();second.0.source_family="family2".into();
        let mut m=assessment(EvidencePolarity::Supports,"maker");m.evidence_id="e2".into();
        let mut c=assessment(EvidencePolarity::Supports,"checker");c.evidence_id="e2".into();
        let result=cross_check(&[claim()],&[evidence(),second],&[assessment(EvidencePolarity::Supports,"maker"),m],&[assessment(EvidencePolarity::Supports,"checker"),c],0).unwrap();
        assert_eq!(result[0].source_families.len(),2);
    }
}
